//! Recovery directories on disk (design §5.7, G8).
//!
//! Each file's recovery data lives in a directory of its own, named by
//! [`location_key`](super::format::location_key), with mode 0700; its files have mode 0600 and
//! are opened without following symbolic links. A directory or file that already exists must
//! belong to the user, and is given those modes again if it has others; reads stop at a size
//! limit. The owner holds an advisory lock (`flock`) on
//! the directory's `lock` file. The kernel releases it when the process dies, even by SIGKILL,
//! so a reused process ID never makes abandoned data look owned.
//!
//! These functions block; the journal writer runs them on its own thread, and the panic hook
//! and signal task call them only to write final snapshots.

use std::fs::{self, DirBuilder, File, TryLockError};
use std::io::{self, BufWriter, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rustix::fs::{Mode, OFlags};

use super::format::{self, SnapshotHeader, SnapshotInfo};
use crate::core::text::Text;

/// The snapshot.
pub const SNAPSHOT: &str = "snapshot";
/// The journal.
pub const JOURNAL: &str = "journal";
/// The lock file.
pub const LOCK: &str = "lock";
/// Where the journal writer prepares a snapshot.
pub const SNAPSHOT_TMP: &str = "snapshot.tmp";
/// Where the panic hook and the signal task prepare a final snapshot.
pub const FINAL_TMP: &str = "snapshot.final";

/// How often taking the lock is retried when its file is replaced meanwhile.
const LOCK_ATTEMPTS: usize = 8;
/// The most bytes read to find a snapshot's header.
const HEADER_LIMIT: u64 = 64 * 1024;

/// An exclusive lock on a recovery directory, released when dropped or when the process ends.
#[derive(Debug)]
pub struct DirLock {
    _file: File,
}

fn unsafe_entry(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{what} is not a regular file or directory"),
    )
}

/// Opens `path` without following a symbolic link in its last component.
fn open(path: &Path, flags: OFlags) -> io::Result<File> {
    let fd = rustix::fs::open(
        path,
        flags | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?;
    Ok(File::from(fd))
}

/// Checks that an open recovery directory or file belongs to the user, and gives it `mode`
/// if it has another, so that data another user planted is never used and data a looser
/// umask exposed is made private again.
fn check_private(file: &File, mode: u32) -> io::Result<()> {
    let metadata = file.metadata()?;
    if metadata.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the recovery data belongs to another user",
        ));
    }
    if metadata.mode() & 0o7777 != mode {
        file.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

/// Opens a regular file of the user's for reading; never a symbolic link, FIFO, or device.
fn open_regular(path: &Path) -> io::Result<File> {
    // Non-blocking, so that a FIFO planted in its place cannot stall the open.
    let file = open(path, OFlags::RDONLY | OFlags::NONBLOCK)?;
    if !file.metadata()?.is_file() {
        return Err(unsafe_entry("the recovery file"));
    }
    check_private(&file, 0o600)?;
    Ok(file)
}

/// Creates a recovery directory with mode 0700 (its parent must exist), or checks that an
/// existing one is a directory of the user's and not a symbolic link, and gives it mode 0700.
///
/// # Errors
///
/// Returns the I/O error if the directory cannot be created or changed, one of kind
/// [`io::ErrorKind::InvalidInput`] if the path is something else, and one of kind
/// [`io::ErrorKind::PermissionDenied`] if it belongs to another user.
pub fn create_dir(dir: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if !fs::symlink_metadata(dir)?.is_dir() {
                return Err(unsafe_entry("the recovery directory"));
            }
        }
        Err(error) => return Err(error),
    }
    // Checked through a handle, so that a directory swapped for a link meanwhile is refused.
    let opened = open(dir, OFlags::RDONLY | OFlags::DIRECTORY)?;
    check_private(&opened, 0o700)
}

/// Checks a private directory that may not exist yet: if it exists, it must be a directory of
/// the user's and not a symbolic link, and it is given mode 0700. Returns `false` if it does
/// not exist. Nothing is created.
///
/// # Errors
///
/// Returns the I/O error if the directory cannot be opened or changed (a symbolic link in its
/// place cannot be opened), and one of kind [`io::ErrorKind::PermissionDenied`] if it belongs
/// to another user.
pub fn check_dir(dir: &Path) -> io::Result<bool> {
    match open(dir, OFlags::RDONLY | OFlags::DIRECTORY) {
        Ok(opened) => check_private(&opened, 0o700).map(|()| true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Takes the lock on a recovery directory, creating the directory and its lock file if needed.
/// Returns `None` if another process holds it.
///
/// # Errors
///
/// Returns the I/O error if the directory or lock file cannot be created or locked.
pub fn lock(dir: &Path) -> io::Result<Option<DirLock>> {
    let path = dir.join(LOCK);
    for _ in 0..LOCK_ATTEMPTS {
        create_dir(dir)?;
        let file = match open(&path, OFlags::RDWR | OFlags::CREATE) {
            Ok(file) => file,
            // The owner removed the directory meanwhile.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        check_private(&file, 0o600)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error),
        }
        // An owner removes the lock file with the rest of its data while it holds the lock. A
        // lock on a file that was removed meanwhile protects nothing, so try again.
        let opened = file.metadata()?;
        match fs::symlink_metadata(&path) {
            Ok(named) if (named.dev(), named.ino()) == (opened.dev(), opened.ino()) => {
                return Ok(Some(DirLock { _file: file }));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("the lock file keeps being replaced"))
}

/// Returns `true` if another process holds the lock on `dir`. Takes the lock for a moment
/// when it is free, and never creates anything.
#[must_use]
pub fn is_locked(dir: &Path) -> bool {
    match open(&dir.join(LOCK), OFlags::RDWR) {
        Ok(file) => matches!(file.try_lock(), Err(TryLockError::WouldBlock)),
        Err(_) => false,
    }
}

/// Opens (or creates) a directory's journal for appending.
///
/// # Errors
///
/// Returns the I/O error if the journal cannot be opened, or is not a regular file.
pub fn open_journal(dir: &Path) -> io::Result<File> {
    let file = open(
        &dir.join(JOURNAL),
        OFlags::WRONLY | OFlags::APPEND | OFlags::CREATE,
    )?;
    if !file.metadata()?.is_file() {
        return Err(unsafe_entry("the journal"));
    }
    check_private(&file, 0o600)?;
    Ok(file)
}

/// Writes a snapshot to `dir/tmp_name` and flushes it to disk; returns its path. The caller
/// renames it into place with [`commit_snapshot`].
///
/// # Errors
///
/// Returns the I/O error if the snapshot cannot be written.
pub fn write_snapshot(
    dir: &Path,
    tmp_name: &str,
    info: &SnapshotInfo,
    seq: u64,
    text: &Text,
) -> io::Result<PathBuf> {
    let tmp = dir.join(tmp_name);
    match fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let file = open(&tmp, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL)?;
    check_private(&file, 0o600)?;
    let mut writer = BufWriter::with_capacity(64 * 1024, file);
    format::write_snapshot(&mut writer, info, seq, text)?;
    writer.flush()?;
    let file = writer
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    file.sync_all()?;
    Ok(tmp)
}

/// Writes `bytes` to the file `name` in the private directory `dir`, with mode 0600: to a
/// temporary file named for this process, synced, then renamed into place and the directory
/// synced, so that a crash never leaves a partial file and two processes never write the
/// same temporary file.
///
/// # Errors
///
/// Returns the I/O error if the file cannot be written or renamed.
pub fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    match fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let written = (|| {
        let mut file = open(&tmp, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL)?;
        check_private(&file, 0o600)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, dir.join(name))
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written?;
    sync_dir(dir)
}

/// Renames a prepared snapshot into place.
///
/// # Errors
///
/// Returns the I/O error if the rename fails.
pub fn commit_snapshot(dir: &Path, tmp: &Path) -> io::Result<()> {
    fs::rename(tmp, dir.join(SNAPSHOT))
}

/// Flushes a directory's entries to disk, so that a rename survives a power loss.
///
/// # Errors
///
/// Returns the I/O error if the directory cannot be opened or flushed.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    open(dir, OFlags::RDONLY | OFlags::DIRECTORY)?.sync_all()
}

/// Removes a recovery directory and the files guru puts in it. A directory that holds other
/// files is left in place.
///
/// # Errors
///
/// Returns the first I/O error other than a missing file.
pub fn remove(dir: &Path) -> io::Result<()> {
    let ignore_missing = |result: io::Result<()>| match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    };
    for name in [SNAPSHOT, JOURNAL, SNAPSHOT_TMP, FINAL_TMP, LOCK] {
        ignore_missing(fs::remove_file(dir.join(name)))?;
    }
    match fs::remove_dir(dir) {
        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
        other => ignore_missing(other),
    }
}

/// Reads a whole recovery file of at most `limit` bytes.
///
/// # Errors
///
/// Returns the I/O error if the file cannot be read, is not a regular file, or belongs to
/// another user; one of kind [`io::ErrorKind::FileTooLarge`] if it holds more than `limit`
/// bytes, and one of kind [`io::ErrorKind::OutOfMemory`] if there is no memory for it.
pub fn read(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let too_large = || {
        io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("it is larger than {limit} bytes"),
        )
    };
    let file = open_regular(path)?;
    let size = file.metadata()?.len();
    if size > limit {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    usize::try_from(size)
        .ok()
        .and_then(|size| bytes.try_reserve_exact(size).ok())
        .ok_or_else(|| io::Error::from(io::ErrorKind::OutOfMemory))?;
    // A journal can grow while it is read; never past the limit.
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_or(true, |len| len > limit) {
        return Err(too_large());
    }
    Ok(bytes)
}

/// Reads the header of a directory's snapshot.
///
/// # Errors
///
/// Returns an error message if the snapshot cannot be read or its header is damaged.
pub fn read_header(dir: &Path) -> Result<SnapshotHeader, String> {
    let mut bytes = Vec::new();
    open_regular(&dir.join(SNAPSHOT))
        .and_then(|file| file.take(HEADER_LIMIT).read_to_end(&mut bytes))
        .map_err(|error| error.to_string())?;
    format::read_header(&bytes).map_err(|error| error.to_string())
}

/// Returns `true` if `dir` holds a snapshot.
#[must_use]
pub fn has_snapshot(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join(SNAPSHOT)).is_ok_and(|m| m.is_file())
}

/// Recovery data found on disk, for `guru -r`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryListing {
    /// Its directory.
    pub dir: PathBuf,
    /// The snapshot's header, or why it cannot be read.
    pub header: Result<SnapshotHeader, String>,
    /// Another process holds its lock.
    pub in_use: bool,
    /// When it was last written.
    pub modified: Option<SystemTime>,
}

/// Lists the recovery data under `root`, most recently written first. A missing root holds
/// none.
///
/// # Errors
///
/// Returns the I/O error if `root` cannot be read.
pub fn list(root: &Path) -> io::Result<Vec<RecoveryListing>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let dir = entry.path();
        if !has_snapshot(&dir) {
            continue;
        }
        let modified = [SNAPSHOT, JOURNAL]
            .iter()
            .filter_map(|name| fs::symlink_metadata(dir.join(name)).ok()?.modified().ok())
            .max();
        found.push(RecoveryListing {
            header: read_header(&dir),
            in_use: is_locked(&dir),
            modified,
            dir,
        });
    }
    found.sort_by_key(|listing| std::cmp::Reverse(listing.modified));
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::location::{EnvPath, Location};
    use std::os::unix::fs::PermissionsExt;

    fn info() -> SnapshotInfo {
        SnapshotInfo {
            location: Location::local(EnvPath::new("/home/a/notes").expect("path")),
            fingerprint: None,
            pid: 7,
            host: "box".to_string(),
        }
    }

    #[test]
    fn a_held_lock_is_seen_by_another_open_file() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("data");
        let held = lock(&dir)?.expect("free");
        // flock locks belong to the open file, so a second open in this process stands for
        // another process.
        assert!(lock(&dir)?.is_none());
        assert!(is_locked(&dir));
        drop(held);
        assert!(!is_locked(&dir));
        assert!(lock(&dir)?.is_some());
        Ok(())
    }

    #[test]
    fn files_and_directories_are_private() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("data");
        let _lock = lock(&dir)?.expect("free");
        let snapshot = write_snapshot(&dir, SNAPSHOT_TMP, &info(), 1, &Text::from("x"))?;
        commit_snapshot(&dir, &snapshot)?;
        drop(open_journal(&dir)?);
        assert_eq!(fs::metadata(&dir)?.permissions().mode() & 0o777, 0o700);
        for name in [SNAPSHOT, JOURNAL, LOCK] {
            let mode = fs::metadata(dir.join(name))?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{name}");
        }
        Ok(())
    }

    #[test]
    fn existing_directories_and_files_are_made_private_again() -> io::Result<()> {
        // Regression: data left with looser modes (another umask, a copy) stayed readable.
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("data");
        fs::create_dir(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
        for name in [JOURNAL, LOCK, SNAPSHOT] {
            fs::write(dir.join(name), "")?;
            fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o644))?;
        }
        let _lock = lock(&dir)?.expect("free");
        drop(open_journal(&dir)?);
        let _ = read(&dir.join(SNAPSHOT), 1024)?;
        assert_eq!(fs::metadata(&dir)?.permissions().mode() & 0o777, 0o700);
        for name in [JOURNAL, LOCK, SNAPSHOT] {
            let mode = fs::metadata(dir.join(name))?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{name}");
        }
        Ok(())
    }

    #[test]
    fn recovery_data_must_belong_to_the_user() -> io::Result<()> {
        // Data of another user cannot be made here without privileges; this checks that the
        // owner compared is the effective user, who owns what this process creates.
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("data");
        create_dir(&dir)?;
        assert_eq!(
            fs::metadata(&dir)?.uid(),
            rustix::process::geteuid().as_raw()
        );
        let file = File::open(&dir)?;
        assert!(check_private(&file, 0o700).is_ok());
        Ok(())
    }

    #[test]
    fn reads_stop_at_the_limit() -> io::Result<()> {
        // Regression: a huge or growing recovery file was read whole into memory.
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join(JOURNAL);
        fs::write(&path, "0123456789")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        assert_eq!(read(&path, 10)?, b"0123456789");
        let error = read(&path, 9).expect_err("too large");
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        Ok(())
    }

    #[test]
    fn symbolic_links_are_never_followed() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("data");
        create_dir(&dir)?;
        let target = tmp.path().join("elsewhere");
        fs::write(&target, "keep")?;
        std::os::unix::fs::symlink(&target, dir.join(JOURNAL))?;
        std::os::unix::fs::symlink(&target, dir.join(SNAPSHOT))?;
        assert!(open_journal(&dir).is_err());
        assert!(read(&dir.join(SNAPSHOT), u64::MAX).is_err());
        assert!(!has_snapshot(&dir));
        let linked = tmp.path().join("linked");
        std::os::unix::fs::symlink(&dir, &linked)?;
        assert!(create_dir(&linked).is_err());
        assert!(check_dir(&linked).is_err());
        assert_eq!(fs::read_to_string(&target)?, "keep");
        Ok(())
    }

    #[test]
    fn checking_a_directory_creates_nothing_and_makes_it_private() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("undo");
        assert!(!check_dir(&dir)?);
        assert!(!dir.exists());
        fs::create_dir(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
        assert!(check_dir(&dir)?);
        assert_eq!(fs::metadata(&dir)?.permissions().mode() & 0o777, 0o700);
        let file = tmp.path().join("file");
        fs::write(&file, "")?;
        assert!(check_dir(&file).is_err());
        Ok(())
    }

    #[test]
    fn removing_leaves_foreign_files_and_lists_the_rest() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let dir = root.join("a");
        let _lock = lock(&dir)?.expect("free");
        let snapshot = write_snapshot(&dir, SNAPSHOT_TMP, &info(), 3, &Text::from("x"))?;
        commit_snapshot(&dir, &snapshot)?;
        create_dir(&root.join("empty"))?;
        let listed = list(root)?;
        assert_eq!(listed.len(), 1);
        let first = listed.first().expect("one");
        assert!(first.in_use);
        assert_eq!(first.header.as_ref().map(|h| h.seq), Ok(3));
        fs::write(dir.join("stray"), "")?;
        remove(&dir)?;
        assert!(dir.join("stray").exists());
        assert!(!has_snapshot(&dir));
        fs::remove_file(dir.join("stray"))?;
        remove(&dir)?;
        assert!(!dir.exists());
        assert!(list(&root.join("missing"))?.is_empty());
        Ok(())
    }
}
