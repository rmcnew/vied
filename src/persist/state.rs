//! The state file, `$XDG_STATE_HOME/guru/state.json` (design §18, plan M2.11).
//!
//! The file holds a [`SavedState`] as JSON, with a format version: `{"version":1, ...}`.
//! Several guru instances can run at once, so a write never just replaces the file. It takes
//! an advisory lock on `state.lock`, waiting a bounded time, re-reads the file, merges it with
//! the instance's state by timestamp ([`SavedState::merge`]), and replaces the file atomically:
//! the new contents go to a temporary file of mode 0600, which is synced and renamed over the
//! old one. Two instances that exit together therefore keep each other's entries.
//!
//! A file written by a newer guru (a later format version) is left untouched: the instance
//! keeps its state in memory and says so. A corrupt file is moved aside to
//! `state.json.corrupt-<seconds>` (with `-1`, `-2`, ... added if that name is taken, so an
//! earlier backup is never replaced) and a new file is started. A file that cannot be read at
//! all (not a regular file, or another user's) is never replaced.
//!
//! These functions block; the editor runs them on a blocking thread.

use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use contracts::*;
use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize};

use crate::core::state::{STATE_VERSION, SavedState};

/// The state file's name in the state directory.
pub const STATE_FILE: &str = "state.json";
/// The lock file's name; it is never removed, so that every instance locks the same file.
pub const STATE_LOCK: &str = "state.lock";
/// Where a write prepares the new file.
const STATE_TMP: &str = "state.json.tmp";
/// The largest state file read; a larger one is treated as corrupt.
pub const STATE_READ_LIMIT: u64 = 64 << 20;
/// How long a write waits for another instance's lock by default.
pub const DEFAULT_LOCK_WAIT: Duration = Duration::from_secs(2);
/// How often a waiting write tries the lock again.
const LOCK_POLL: Duration = Duration::from_millis(10);
/// How many numbered backup names are tried when `state.json.corrupt-<seconds>` is taken.
const BACKUP_NAMES: u32 = 1000;

/// Why the state file was not read or written.
#[derive(Debug, thiserror::Error)]
pub enum StateError {
    /// Another instance held the lock longer than the bounded wait.
    #[error("{path} is locked by another guru: gave up after {waited:?}")]
    Busy {
        /// The lock file.
        path: PathBuf,
        /// How long the write waited.
        waited: Duration,
    },
    /// The file was written by a newer guru; it is left untouched.
    #[error(
        "{path} was written by a newer guru (format {version}, this one reads {STATE_VERSION}); \
         it is left untouched and this session's state is not saved"
    )]
    Newer {
        /// The state file.
        path: PathBuf,
        /// The file's format version.
        version: u64,
    },
    /// The file could not be parsed; it was moved aside and a new one is started.
    #[error(
        "{path} could not be read ({reason}); it was moved to {backup} and a new one is started"
    )]
    Corrupt {
        /// The state file.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
        /// Where it was moved.
        backup: PathBuf,
    },
    /// The file could not be parsed, and it could not be moved aside (or, when loading, the
    /// lock needed to move it was not free); it is left in place until a write can move it.
    #[error("{path} could not be read ({reason}) and was left in place: {source}")]
    CorruptKept {
        /// The state file.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
        /// Why it could not be moved.
        #[source]
        source: io::Error,
    },
    /// Reading, locking, or writing failed.
    #[error("could not {action} {path}: {source}")]
    Io {
        /// What was being done.
        action: &'static str,
        /// The file.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },
}

/// What [`StateStore::load`] found: the state to start with, and something to tell the user
/// about the file, if anything.
#[derive(Debug, Default)]
pub struct LoadedState {
    /// The state of earlier sessions; empty if there is none or it could not be read.
    pub state: SavedState,
    /// Why the file was not used as it was: moved aside, left untouched, or unreadable.
    pub notice: Option<StateError>,
}

/// The file as written: the format version, then the state.
#[derive(Serialize)]
struct StateFileOut<'a> {
    version: u32,
    #[serde(flatten)]
    state: &'a SavedState,
}

/// The format version alone, read before the rest so that a newer format is recognized
/// whatever else changed.
#[derive(Deserialize)]
struct VersionProbe {
    version: u64,
}

/// The file as read, at the current format version.
#[derive(Deserialize)]
struct StateFileIn {
    #[serde(flatten)]
    state: SavedState,
}

/// What a read of the state file found.
#[derive(Debug)]
enum OnDisk {
    /// There is no file.
    Missing,
    /// A file in the current format.
    State(Box<SavedState>),
    /// A file in a later format.
    Newer(u64),
    /// A file that cannot be parsed, and why.
    Corrupt(String),
}

/// The state file in a directory.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::state::{SavedHistoryEntry, SavedState};
/// use guru::persist::StateStore;
///
/// let dir = tempfile::tempdir()?;
/// let store = StateStore::new(dir.path());
/// let state = SavedState {
///     command_history: vec![SavedHistoryEntry {
///         text: "w".to_string(),
///         separator: None,
///         time: 1,
///     }],
///     ..SavedState::default()
/// };
/// store.save(&state, 100)?;
/// let loaded = store.load(100);
/// assert_eq!(loaded.state, state);
/// assert!(loaded.notice.is_none());
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateStore {
    dir: PathBuf,
    lock_wait: Duration,
    /// Registers are kept (`[persist] registers`).
    registers: bool,
}

impl StateStore {
    /// The state file in `dir`, which must exist (guru's state directory, mode 0700).
    #[must_use]
    pub fn new(dir: &Path) -> Self {
        StateStore {
            dir: dir.to_path_buf(),
            lock_wait: DEFAULT_LOCK_WAIT,
            registers: true,
        }
    }

    /// Waits at most `wait` for another instance's lock.
    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.lock_wait = wait;
        self
    }

    /// Keeps registers in the file, or not (`[persist] registers = false`): without them,
    /// the registers earlier sessions kept are neither read nor kept, so that the next write
    /// removes them from the file (review M9 M-1).
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use guru::core::state::{SavedRegister, SavedState};
    /// use guru::persist::StateStore;
    ///
    /// let dir = tempfile::tempdir()?;
    /// let register = SavedRegister {
    ///     name: 'a',
    ///     lines: vec!["kept".to_string()],
    ///     time: 1,
    ///     ..SavedRegister::default()
    /// };
    /// let state = SavedState { registers: vec![register], ..SavedState::default() };
    /// StateStore::new(dir.path()).save(&state, 100)?;
    /// let off = StateStore::new(dir.path()).with_registers(false);
    /// assert!(off.load(100).state.registers.is_empty());
    /// off.save(&SavedState::default(), 100)?;
    /// assert!(StateStore::new(dir.path()).load(100).state.registers.is_empty());
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn with_registers(mut self, registers: bool) -> Self {
        self.registers = registers;
        self
    }

    /// The state file.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.dir.join(STATE_FILE)
    }

    /// Reads the state of earlier sessions, keeping at most `limit` entries in each history.
    ///
    /// A missing file gives an empty state. A corrupt file is moved aside, if the lock can
    /// be taken, and an empty state is returned with a notice; so is one written by a newer
    /// guru, which is left untouched, and one that cannot be read. Reading never waits for
    /// the lock longer than the bounded wait, and reads without it after that: a write
    /// replaces the file atomically, so a read never sees half of one.
    #[ensures(
        ret.state.command_history.len() <= limit && ret.state.search_history.len() <= limit,
        "at most `limit` entries are returned"
    )]
    pub fn load(&self, limit: usize) -> LoadedState {
        let lock = self.lock();
        if let Err(error) = &lock {
            tracing::warn!(%error, "reading the state file without its lock");
        }
        let path = self.path();
        let found = match read(&path) {
            Ok(found) => found,
            Err(source) => {
                return LoadedState {
                    state: SavedState::default(),
                    notice: Some(StateError::Io {
                        action: "read",
                        path,
                        source,
                    }),
                };
            }
        };
        match found {
            OnDisk::Missing => LoadedState::default(),
            OnDisk::State(mut state) => {
                state.merge(&SavedState::default(), limit);
                if !self.registers {
                    state.registers.clear();
                }
                LoadedState {
                    state: *state,
                    notice: None,
                }
            }
            OnDisk::Newer(version) => LoadedState {
                state: SavedState::default(),
                notice: Some(StateError::Newer { path, version }),
            },
            OnDisk::Corrupt(reason) => {
                // Moved only while holding the lock, so that a write in progress elsewhere
                // never loses its file; without the lock the next write moves it.
                let notice = match lock {
                    Ok(_) => move_aside(&path, reason, SystemTime::now()),
                    Err(error) => StateError::CorruptKept {
                        path,
                        reason,
                        source: io::Error::other(error.to_string()),
                    },
                };
                LoadedState {
                    state: SavedState::default(),
                    notice: Some(notice),
                }
            }
        }
    }

    /// Merges `state` into the file, keeping at most `limit` entries in each history.
    ///
    /// The file is re-read under the lock, so entries other instances saved meanwhile are
    /// kept. A corrupt file is moved aside first.
    ///
    /// # Errors
    ///
    /// Returns [`StateError::Busy`] if another instance holds the lock longer than the
    /// bounded wait, [`StateError::Newer`] if the file has a later format (it is left
    /// untouched), [`StateError::CorruptKept`] if a corrupt file cannot be moved aside, and
    /// [`StateError::Io`] if reading or writing fails; in each case the file is unchanged.
    pub fn save(&self, state: &SavedState, limit: usize) -> Result<(), StateError> {
        let _lock = self.lock()?;
        let path = self.path();
        let mut merged = match read(&path).map_err(|source| StateError::Io {
            action: "read",
            path: path.clone(),
            source,
        })? {
            OnDisk::Missing => SavedState::default(),
            OnDisk::State(on_disk) => *on_disk,
            OnDisk::Newer(version) => return Err(StateError::Newer { path, version }),
            OnDisk::Corrupt(reason) => match move_aside(&path, reason, SystemTime::now()) {
                error @ StateError::CorruptKept { .. } => return Err(error),
                moved => {
                    tracing::warn!(error = %moved, "the state file was corrupt");
                    SavedState::default()
                }
            },
        };
        // The file's entries are older than this instance's when they share a second.
        merged.merge(state, limit);
        if !self.registers {
            merged.registers.clear();
        }
        self.write(&merged).map_err(|source| StateError::Io {
            action: "write",
            path,
            source,
        })
    }

    /// Takes the lock, waiting at most the bounded time. The lock is released when the
    /// returned file is dropped, or when the process ends.
    fn lock(&self) -> Result<File, StateError> {
        let path = self.dir.join(STATE_LOCK);
        let io_error = |source| StateError::Io {
            action: "lock",
            path: path.clone(),
            source,
        };
        let file = open(&path, OFlags::RDWR | OFlags::CREATE).map_err(io_error)?;
        check_own_regular(&file).map_err(io_error)?;
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(source)) => return Err(io_error(source)),
            }
            let waited = start.elapsed();
            if waited >= self.lock_wait {
                return Err(StateError::Busy { path, waited });
            }
            std::thread::sleep(LOCK_POLL.min(self.lock_wait.saturating_sub(waited)));
        }
    }

    /// Replaces the state file atomically with `state`; the lock is held.
    fn write(&self, state: &SavedState) -> io::Result<()> {
        let json = serde_json::to_vec(&StateFileOut {
            version: STATE_VERSION,
            state,
        })
        .map_err(io::Error::other)?;
        let tmp = self.dir.join(STATE_TMP);
        // Left by an instance that died while writing; the lock is held, so nobody else is.
        match fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let result = (|| {
            let mut file = open(&tmp, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL)?;
            // Exactly 0600, whatever the umask.
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(&json)?;
            file.sync_all()?;
            fs::rename(&tmp, self.path())?;
            File::open(&self.dir)?.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}

/// Opens `path` without following a symbolic link in its last component; a file it creates
/// has mode 0600.
fn open(path: &Path, flags: OFlags) -> io::Result<File> {
    let fd = rustix::fs::open(
        path,
        flags | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?;
    Ok(File::from(fd))
}

/// Checks that an open file is a regular file of the user's, so that a FIFO, a device, or
/// another user's file planted in its place is never used.
fn check_own_regular(file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    if metadata.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the file belongs to another user",
        ));
    }
    Ok(())
}

/// Reads and parses the state file.
fn read(path: &Path) -> io::Result<OnDisk> {
    // Non-blocking, so that a FIFO planted in its place cannot stall the open.
    let file = match open(path, OFlags::RDONLY | OFlags::NONBLOCK) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(OnDisk::Missing),
        Err(error) => return Err(error),
    };
    check_own_regular(&file)?;
    let mut bytes = Vec::new();
    file.take(STATE_READ_LIMIT + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > STATE_READ_LIMIT {
        return Ok(OnDisk::Corrupt(format!(
            "it is larger than {} MiB",
            STATE_READ_LIMIT >> 20
        )));
    }
    Ok(parse(&bytes))
}

/// Parses the contents of a state file.
fn parse(bytes: &[u8]) -> OnDisk {
    let version = match serde_json::from_slice::<VersionProbe>(bytes) {
        Ok(probe) => probe.version,
        Err(error) => return OnDisk::Corrupt(error.to_string()),
    };
    if version > u64::from(STATE_VERSION) {
        return OnDisk::Newer(version);
    }
    if version < u64::from(STATE_VERSION) {
        return OnDisk::Corrupt(format!("unknown format version {version}"));
    }
    match serde_json::from_slice::<StateFileIn>(bytes) {
        Ok(file) => OnDisk::State(Box::new(file.state)),
        Err(error) => OnDisk::Corrupt(error.to_string()),
    }
}

/// Moves a corrupt state file to a backup name that no other file has, so that an earlier
/// backup is never replaced: a hard link fails rather than replace a file, and the original
/// name is removed only once the link exists. Returns the notice for the user.
fn move_aside(path: &Path, reason: String, now: SystemTime) -> StateError {
    let seconds = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let base = format!("{STATE_FILE}.corrupt-{seconds}");
    let mut last_error = io::Error::new(io::ErrorKind::AlreadyExists, "every backup name is taken");
    for n in 0..BACKUP_NAMES {
        let name = if n == 0 {
            base.clone()
        } else {
            format!("{base}-{n}")
        };
        let backup = path.with_file_name(name);
        match fs::hard_link(path, &backup) {
            Ok(()) => {
                return match fs::remove_file(path) {
                    Ok(()) => StateError::Corrupt {
                        path: path.to_path_buf(),
                        reason,
                        backup,
                    },
                    Err(source) => StateError::CorruptKept {
                        path: path.to_path_buf(),
                        reason,
                        source,
                    },
                };
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => last_error = error,
            Err(source) => {
                return StateError::CorruptKept {
                    path: path.to_path_buf(),
                    reason,
                    source,
                };
            }
        }
    }
    StateError::CorruptKept {
        path: path.to_path_buf(),
        reason,
        source: last_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::state::SavedHistoryEntry;

    fn entry(text: &str, time: u64) -> SavedHistoryEntry {
        SavedHistoryEntry {
            text: text.to_string(),
            separator: None,
            time,
        }
    }

    fn commands(entries: &[(&str, u64)]) -> SavedState {
        SavedState {
            command_history: entries.iter().map(|(t, time)| entry(t, *time)).collect(),
            ..SavedState::default()
        }
    }

    fn texts(state: &SavedState) -> Vec<&str> {
        state
            .command_history
            .iter()
            .map(|e| e.text.as_str())
            .collect()
    }

    fn backups(dir: &Path) -> io::Result<Vec<String>> {
        let mut names: Vec<String> = fs::read_dir(dir)?
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("state.json.corrupt-"))
            .collect();
        names.sort();
        Ok(names)
    }

    #[test]
    fn a_missing_file_gives_an_empty_state() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let loaded = StateStore::new(dir.path()).load(10);
        assert_eq!(loaded.state, SavedState::default());
        assert!(loaded.notice.is_none());
        Ok(())
    }

    #[test]
    fn the_file_is_versioned_json_with_mode_0600() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = StateStore::new(dir.path());
        store.save(&commands(&[("w", 1)]), 10)?;
        let text = fs::read_to_string(store.path())?;
        assert_eq!(
            text,
            r#"{"version":1,"command_history":[{"text":"w","time":1}],"search_history":[]}"#
        );
        let mode = fs::metadata(store.path())?.permissions().mode() & 0o7777;
        assert_eq!(mode, 0o600);
        let lock_mode = fs::metadata(dir.path().join(STATE_LOCK))?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(lock_mode & 0o077, 0, "the lock file is private");
        assert!(!dir.path().join(STATE_TMP).exists());
        Ok(())
    }

    #[test]
    fn interleaved_writes_of_two_instances_keep_each_others_entries()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let first = StateStore::new(dir.path());
        let second = StateStore::new(dir.path());
        // Both start from the same file, then each saves what it has.
        first.save(&commands(&[("old", 1)]), 10)?;
        let a = first.load(10).state;
        let b = second.load(10).state;
        let mut a_now = a.clone();
        a_now.merge(&commands(&[("from a", 3)]), 10);
        let mut b_now = b.clone();
        b_now.merge(&commands(&[("from b", 2), ("old", 4)]), 10);
        first.save(&a_now, 10)?;
        second.save(&b_now, 10)?;
        assert_eq!(texts(&first.load(10).state), ["from b", "from a", "old"]);
        // The limit keeps the newest.
        first.save(&SavedState::default(), 2)?;
        assert_eq!(texts(&first.load(10).state), ["from a", "old"]);
        Ok(())
    }

    #[test]
    fn two_instances_merge_their_marks_registers_and_files()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::core::state::{SavedFile, SavedPlace, SavedPosition, SavedRegister};
        let dir = tempfile::tempdir()?;
        let first = StateStore::new(dir.path());
        let second = StateStore::new(dir.path());
        let register = |name, text: &str, time| SavedRegister {
            name,
            lines: vec![text.to_string()],
            time,
            ..SavedRegister::default()
        };
        let file = |name: &str, time| SavedFile {
            file: name.to_string(),
            time,
            last: Some(SavedPosition { line: time, col: 0 }),
            ..SavedFile::default()
        };
        let jump = |line, time| SavedPlace {
            file: "/j".to_string(),
            pos: SavedPosition { line, col: 0 },
            time,
        };
        first.save(
            &SavedState {
                registers: vec![register('a', "first", 5), register('b', "first", 5)],
                files: vec![file("/shared", 5), file("/first", 5)],
                jumps: vec![jump(1, 5), jump(2, 5)],
                ..SavedState::default()
            },
            10,
        )?;
        second.save(
            &SavedState {
                registers: vec![register('a', "second", 9)],
                files: vec![file("/shared", 9)],
                jumps: vec![jump(2, 9), jump(3, 9)],
                ..SavedState::default()
            },
            10,
        )?;
        let state = first.load(10).state;
        let registers: Vec<(char, &str)> = state
            .registers
            .iter()
            .map(|r| (r.name, r.lines.first().map_or("", String::as_str)))
            .collect();
        assert_eq!(registers, [('b', "first"), ('a', "second")]);
        let files: Vec<(&str, u64)> = state
            .files
            .iter()
            .map(|f| (f.file.as_str(), f.time))
            .collect();
        assert_eq!(files, [("/first", 5), ("/shared", 9)]);
        let jumps: Vec<u64> = state.jumps.iter().map(|j| j.pos.line).collect();
        assert_eq!(jumps, [1, 2, 3]);
        let mode = fs::metadata(first.path())?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        Ok(())
    }

    #[test]
    fn with_registers_off_the_kept_registers_are_removed() -> Result<(), Box<dyn std::error::Error>>
    {
        // Regression (review M9 M-1): `[persist] registers = false` merged the registers
        // earlier sessions kept back into the file forever.
        use crate::core::state::SavedRegister;
        let dir = tempfile::tempdir()?;
        let register = SavedRegister {
            name: 'a',
            lines: vec!["secret".to_string()],
            time: 1,
            ..SavedRegister::default()
        };
        let with = SavedState {
            registers: vec![register],
            ..commands(&[("w", 1)])
        };
        StateStore::new(dir.path()).save(&with, 10)?;
        let off = StateStore::new(dir.path()).with_registers(false);
        let loaded = off.load(10).state;
        assert!(loaded.registers.is_empty());
        assert_eq!(texts(&loaded), ["w"]);
        off.save(&commands(&[("q", 2)]), 10)?;
        let raw = fs::read_to_string(off.path())?;
        assert!(!raw.contains("secret"), "{raw}");
        assert_eq!(
            texts(&StateStore::new(dir.path()).load(10).state),
            ["w", "q"]
        );
        Ok(())
    }

    #[test]
    fn simultaneous_writes_keep_every_entry() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let threads: Vec<_> = (0..8u64)
            .map(|i| {
                let store = StateStore::new(dir.path()).with_lock_wait(Duration::from_secs(30));
                std::thread::spawn(move || {
                    for j in 0..5u64 {
                        let state = commands(&[(&format!("{i}-{j}"), i * 10 + j)]);
                        store.save(&state, 1000)?;
                    }
                    Ok::<(), StateError>(())
                })
            })
            .collect();
        for thread in threads {
            thread.join().map_err(|_| "a writer panicked")??;
        }
        let loaded = StateStore::new(dir.path()).load(1000);
        assert!(loaded.notice.is_none());
        assert_eq!(loaded.state.command_history.len(), 40);
        Ok(())
    }

    #[test]
    fn a_write_gives_up_after_the_bounded_wait() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = StateStore::new(dir.path()).with_lock_wait(Duration::from_millis(30));
        let held = store.lock()?;
        let error = store.save(&commands(&[("w", 1)]), 10);
        assert!(matches!(error, Err(StateError::Busy { .. })), "{error:?}");
        assert!(!store.path().exists());
        // A read goes ahead without the lock.
        assert!(store.load(10).notice.is_none());
        drop(held);
        store.save(&commands(&[("w", 1)]), 10)?;
        Ok(())
    }

    #[test]
    fn a_corrupt_file_is_moved_aside_without_replacing_earlier_backups()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = StateStore::new(dir.path());
        fs::write(store.path(), "{not json")?;
        let loaded = store.load(10);
        assert_eq!(loaded.state, SavedState::default());
        let Some(StateError::Corrupt { backup, .. }) = &loaded.notice else {
            panic!("a corrupt file is reported: {:?}", loaded.notice);
        };
        assert_eq!(fs::read_to_string(backup)?, "{not json");
        assert!(!store.path().exists(), "a new file is started");
        // Another corrupt file, in the same second: a new backup name.
        fs::write(store.path(), r#"{"version":1,"command_history":7}"#)?;
        store.save(&commands(&[("w", 1)]), 10)?;
        let names = backups(dir.path())?;
        assert_eq!(names.len(), 2, "{names:?}");
        let contents: Vec<String> = names
            .iter()
            .map(|n| fs::read_to_string(dir.path().join(n)))
            .collect::<io::Result<_>>()?;
        assert!(contents.contains(&"{not json".to_string()));
        assert!(contents.contains(&r#"{"version":1,"command_history":7}"#.to_string()));
        assert_eq!(texts(&store.load(10).state), ["w"]);
        Ok(())
    }

    #[test]
    fn backup_names_get_a_number_when_taken() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(STATE_FILE);
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        for content in ["a", "b", "c"] {
            fs::write(&path, content)?;
            let notice = move_aside(&path, "bad".to_string(), now);
            assert!(matches!(notice, StateError::Corrupt { .. }), "{notice:?}");
        }
        assert_eq!(
            backups(dir.path())?,
            [
                "state.json.corrupt-1000",
                "state.json.corrupt-1000-1",
                "state.json.corrupt-1000-2"
            ]
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("state.json.corrupt-1000"))?,
            "a"
        );
        Ok(())
    }

    #[test]
    fn a_newer_file_is_left_untouched() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = StateStore::new(dir.path());
        let newer = r#"{"version":2,"anything":{"else":true}}"#;
        fs::write(store.path(), newer)?;
        let loaded = store.load(10);
        assert_eq!(loaded.state, SavedState::default());
        assert!(
            matches!(loaded.notice, Some(StateError::Newer { version: 2, .. })),
            "{:?}",
            loaded.notice
        );
        let error = store.save(&commands(&[("w", 1)]), 10);
        assert!(matches!(error, Err(StateError::Newer { .. })), "{error:?}");
        assert_eq!(fs::read_to_string(store.path())?, newer);
        assert!(backups(dir.path())?.is_empty());
        Ok(())
    }

    #[test]
    fn an_unreadable_file_is_never_replaced() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = StateStore::new(dir.path());
        let target = dir.path().join("elsewhere");
        fs::write(&target, "keep")?;
        std::os::unix::fs::symlink(&target, store.path())?;
        assert!(matches!(
            store.load(10).notice,
            Some(StateError::Io { action: "read", .. })
        ));
        assert!(store.save(&commands(&[("w", 1)]), 10).is_err());
        assert_eq!(fs::read_to_string(&target)?, "keep");
        assert!(fs::symlink_metadata(store.path())?.file_type().is_symlink());
        Ok(())
    }

    #[test]
    fn versions_and_formats_are_recognized() {
        assert!(matches!(parse(b"{\"version\":1}"), OnDisk::State(s) if s.is_empty()));
        assert!(matches!(parse(b"{\"version\":9}"), OnDisk::Newer(9)));
        assert!(matches!(parse(b"{\"version\":0}"), OnDisk::Corrupt(_)));
        assert!(matches!(parse(b"{}"), OnDisk::Corrupt(_)));
        assert!(matches!(parse(b"[1]"), OnDisk::Corrupt(_)));
        assert!(matches!(parse(b""), OnDisk::Corrupt(_)));
    }

    #[test]
    fn loading_keeps_the_newest_entries_within_the_limit() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let store = StateStore::new(dir.path());
        store.save(&commands(&[("a", 1), ("b", 2), ("c", 3)]), 10)?;
        assert_eq!(texts(&store.load(2).state), ["b", "c"]);
        Ok(())
    }
}
