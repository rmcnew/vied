//! Writing local files safely (design §5.6, AGENTS §11, plan M1.11).
//!
//! The usual path writes a temporary file next to the target, syncs it, copies the original's
//! permissions and owner, renames it over the target, and syncs the directory (G14), so that
//! a crash or a full disk leaves either the old or the new file. A file with more than one
//! hard link, or in a directory that cannot be written, is written in place after a copy of
//! the original is made; a failed in-place write restores the original from that copy. An
//! in-place write opens the target once, without following a symbolic link, checks that it is
//! the file examined before, and does everything else through that handle, so that a path
//! swapped meanwhile is never written. Guards undo a half-finished write when the future is
//! dropped (cancellation), at once, because work handed to the runtime then may never run.
//! A step still running on the blocking pool when the write fails or is cancelled must not
//! land after the clean-up: the guards share a lock with the steps that make the temporary
//! file and that write in place, and take what those steps work on out of it.

use std::fs::Permissions;
use std::io::{self, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::StreamExt;
use tokio::io::AsyncWriteExt;

use super::{
    ByteStream, EnvError, EnvErrorKind, EnvOp, EnvPath, FileStat, MAX_SYMLINKS, WriteMethod,
    WriteOptions, WriteReport,
};

/// Makes temporary and backup names unique within the process.
static UNIQUE: AtomicU64 = AtomicU64::new(0);

fn unique_suffix() -> String {
    let n = UNIQUE.fetch_add(1, Ordering::Relaxed);
    format!("{}.{n}", std::process::id())
}

/// The longest file name that Linux and macOS file systems allow, in bytes (`NAME_MAX`).
const NAME_MAX: usize = 255;

/// Builds `{prefix}{name}{suffix}`, shortening `name` at a character boundary so that the
/// result fits in [`NAME_MAX`] bytes: temporary and backup names stay valid for a target whose
/// own name is as long as allowed.
fn fitted_name(prefix: &str, name: &str, suffix: &str) -> String {
    let room = NAME_MAX.saturating_sub(prefix.len().saturating_add(suffix.len()));
    let mut end = name.len().min(room);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{prefix}{}{suffix}", name.get(..end).unwrap_or_default())
}

/// Runs blocking file-system work off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|join| Err(io::Error::other(join.to_string())))
}

/// Why the links from a path could not be followed.
#[derive(Debug)]
enum ResolveError {
    /// The chain of links is a loop or longer than [`MAX_SYMLINKS`].
    Loop,
    /// A link or a directory on the way could not be read.
    Io(io::Error),
}

impl ResolveError {
    fn into_env_error(self, path: &EnvPath) -> EnvError {
        match self {
            ResolveError::Loop => EnvError::new(
                EnvOp::Write,
                Some(path),
                EnvErrorKind::SymlinkLoop,
                "too many levels of symbolic links",
            ),
            ResolveError::Io(error) => EnvError::io(EnvOp::Write, Some(path), error),
        }
    }
}

/// Follows symbolic links from `path` to the file they name, which need not exist.
async fn resolve_links(path: &Path) -> Result<PathBuf, ResolveError> {
    let mut current = path.to_path_buf();
    for _ in 0..=MAX_SYMLINKS {
        match tokio::fs::symlink_metadata(&current).await {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = tokio::fs::read_link(&current)
                    .await
                    .map_err(ResolveError::Io)?;
                current = match current.parent() {
                    Some(dir) if target.is_relative() => dir.join(target),
                    _ => target,
                };
            }
            Ok(_) => return Ok(current),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(e) => return Err(ResolveError::Io(e)),
        }
    }
    Err(ResolveError::Loop)
}

/// Where the temporary file of a write stands, shared by the step that makes it and the guard
/// that removes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TempState {
    /// Not made yet.
    Pending,
    /// Made: the guard removes it if the write does not finish.
    Made,
    /// The write was given up, so the file is not made.
    Abandoned,
}

/// Removes a temporary file if the write does not finish, including on cancellation, and also
/// when the write is cancelled while the file is being made.
struct TempGuard {
    path: PathBuf,
    state: Arc<Mutex<TempState>>,
    armed: bool,
}

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            state: Arc::new(Mutex::new(TempState::Pending)),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // At once: work spawned while the runtime shuts down may never run. The lock waits
        // for a file being made, which is then removed too.
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if *state == TempState::Made {
            let _ = std::fs::remove_file(&self.path);
        }
        *state = TempState::Abandoned;
    }
}

/// Makes the temporary file `path`, unless its write was given up meanwhile.
fn make_temp(path: &Path, mode: u32, state: &Mutex<TempState>) -> io::Result<std::fs::File> {
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    if *state == TempState::Abandoned {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "the write was given up",
        ));
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)?;
    *state = TempState::Made;
    Ok(file)
}

/// The target of an in-place write, shared by the steps that write it on the blocking pool and
/// the restore. The restore takes the file out, so that a step still on its way when the write
/// fails or is cancelled finds nothing to write.
type SharedTarget = Arc<Mutex<Option<std::fs::File>>>;

/// Runs `work` on the blocking pool with the target of an in-place write, unless the original
/// was restored meanwhile.
async fn with_target<T: Send + 'static>(
    target: &SharedTarget,
    work: impl FnOnce(&std::fs::File) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let target = Arc::clone(target);
    blocking(move || {
        let file = target.lock().unwrap_or_else(PoisonError::into_inner);
        match file.as_ref() {
            Some(file) => work(file),
            None => Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "the write was given up",
            )),
        }
    })
    .await
}

/// Takes the target of an in-place write, once any step writing it is done, and restores the
/// original into it from `backup`.
fn restore_target(backup: &Path, target: &SharedTarget) -> io::Result<()> {
    let file = target.lock().unwrap_or_else(PoisonError::into_inner).take();
    file.map_or(Ok(()), |file| restore(backup, &file))
}

/// Restores the original from the backup through the target's open handle if an in-place
/// write does not finish.
struct InPlaceGuard(Option<(SharedTarget, PathBuf)>);

impl InPlaceGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for InPlaceGuard {
    fn drop(&mut self) {
        if let Some((target, backup)) = self.0.take() {
            // At once, although it blocks: work spawned while the runtime shuts down may
            // never run, and the user's file must not be left half written.
            if let Err(error) = restore_target(&backup, &target) {
                tracing::error!(
                    backup = %backup.display(),
                    %error,
                    "could not restore a file after a cancelled write"
                );
            }
        }
    }
}

/// Copies `backup` over the open target in place and syncs it.
fn restore(backup: &Path, target: &std::fs::File) -> io::Result<()> {
    let mut from = std::fs::File::open(backup)?;
    let mut to = target;
    to.set_len(0)?;
    to.seek(SeekFrom::Start(0))?;
    io::copy(&mut from, &mut to)?;
    to.sync_all()
}

/// Opens the target of an in-place write for reading and writing, without following a
/// symbolic link, and checks that it is still the regular file `expected` describes.
fn open_target(path: &Path, expected: &std::fs::Metadata) -> io::Result<std::fs::File> {
    use rustix::fs::{Mode, OFlags};
    // Non-blocking, so that a FIFO swapped in cannot stall the open.
    let fd = rustix::fs::open(
        path,
        OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let file = std::fs::File::from(fd);
    let opened = file.metadata()?;
    if !opened.is_file() || (opened.dev(), opened.ino()) != (expected.dev(), expected.ino()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the file was replaced while it was being written",
        ));
    }
    Ok(file)
}

fn stat_of(meta: &std::fs::Metadata, writable: bool) -> FileStat {
    let mode = meta.permissions().mode();
    FileStat {
        kind: super::local::kind_of(meta.file_type()),
        size: meta.len(),
        modified: meta.modified().ok(),
        mode,
        read_only: super::local::is_read_only(mode, writable),
    }
}

/// Writes every chunk of `data` to `file`, returning the number of bytes written.
async fn write_chunks(
    file: &mut tokio::fs::File,
    mut data: ByteStream,
    path: &EnvPath,
) -> Result<u64, EnvError> {
    let mut bytes = 0u64;
    while let Some(chunk) = data.next().await {
        let chunk = chunk?;
        file.write_all(&chunk)
            .await
            .map_err(|e| EnvError::io(EnvOp::Write, Some(path), e))?;
        bytes = bytes.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
    }
    file.flush()
        .await
        .map_err(|e| EnvError::io(EnvOp::Write, Some(path), e))?;
    Ok(bytes)
}

/// Writes `path` from `data` as [`super::Environment::write_stream`] describes.
/// Ownership and permission bits that a replacing write must preserve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileAttrs {
    uid: u32,
    gid: u32,
    mode: u32,
}

impl FileAttrs {
    fn of(meta: &std::fs::Metadata) -> Self {
        Self {
            uid: meta.uid(),
            gid: meta.gid(),
            mode: meta.permissions().mode() & 0o7777,
        }
    }
}

/// Whether an existing file must be written in place without trying a temporary file.
fn must_write_in_place(attrs: FileAttrs, nlink: u64, dir_writable: bool, euid: u32) -> bool {
    nlink > 1 || !dir_writable || attrs.uid != euid
}

/// How a replacing write failed.
enum Replace {
    /// The temporary file could not be given the original's owner, group, or mode;
    /// the untouched stream must be written in place instead.
    WriteInPlace(ByteStream),
    Failed(EnvError),
}

/// Tests on a newly created, empty, mode-0600 temporary file whether it can be given
/// `expected`'s owner, group, and mode before any data is written to it. Restores mode 0600
/// before returning so the data is written privately.
fn probe_temp_attrs(file: &std::fs::File, expected: FileAttrs) -> io::Result<bool> {
    let _ = std::os::unix::fs::fchown(file, Some(expected.uid), Some(expected.gid));
    let _ = file.set_permissions(Permissions::from_mode(expected.mode));
    let probed = FileAttrs::of(&file.metadata()?);
    file.set_permissions(Permissions::from_mode(0o600))?;
    Ok(probed == expected)
}

pub(super) async fn write(
    path: &EnvPath,
    data: ByteStream,
    options: &WriteOptions,
) -> Result<WriteReport, EnvError> {
    let io_err = |p: &EnvPath| {
        let p = p.clone();
        move |e: io::Error| EnvError::io(EnvOp::Write, Some(&p), e)
    };
    let target_local = resolve_links(&path.to_local())
        .await
        .map_err(|error| error.into_env_error(path))?;
    let target = EnvPath::from_local(&target_local).map_err(|e| {
        EnvError::new(
            EnvOp::Write,
            Some(path),
            EnvErrorKind::InvalidInput,
            &e.to_string(),
        )
    })?;
    let existing = match tokio::fs::metadata(&target_local).await {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(io_err(&target)(e)),
    };
    if let Some(meta) = &existing
        && !meta.is_file()
    {
        let kind = if meta.is_dir() {
            io::ErrorKind::IsADirectory
        } else {
            io::ErrorKind::InvalidInput
        };
        return Err(io_err(&target)(io::Error::from(kind)));
    }
    let dir = target_local
        .parent()
        .map_or_else(|| PathBuf::from("/"), Path::to_path_buf);
    let dir_for_access = dir.clone();
    let dir_writable = blocking(move || {
        Ok(rustix::fs::access(&dir_for_access, rustix::fs::Access::WRITE_OK).is_ok())
    })
    .await
    .unwrap_or(false);
    let euid = rustix::process::geteuid().as_raw();
    let in_place = existing
        .as_ref()
        .filter(|meta| must_write_in_place(FileAttrs::of(meta), meta.nlink(), dir_writable, euid));
    let (method, bytes) = if let Some(meta) = in_place {
        let bytes = write_in_place(&target, &target_local, meta, data, options).await?;
        (WriteMethod::InPlace, bytes)
    } else {
        let expected = existing.as_ref().map(FileAttrs::of);
        match replace_with_expected(&target, &target_local, &dir, data, expected).await {
            Ok(bytes) => (WriteMethod::Replaced, bytes),
            Err(Replace::Failed(error)) => return Err(error),
            Err(Replace::WriteInPlace(data)) => {
                let Some(meta) = existing.as_ref() else {
                    return Err(EnvError::new(
                        EnvOp::Write,
                        Some(&target),
                        EnvErrorKind::PermissionDenied,
                        "could not preserve file ownership or permissions",
                    ));
                };
                let bytes = write_in_place(&target, &target_local, meta, data, options).await?;
                (WriteMethod::InPlace, bytes)
            }
        }
    };
    let written = tokio::fs::metadata(&target_local)
        .await
        .map_err(io_err(&target))?;
    let check = target_local.clone();
    let writable =
        blocking(move || Ok(rustix::fs::access(&check, rustix::fs::Access::WRITE_OK).is_ok()))
            .await
            .unwrap_or(false);
    Ok(WriteReport {
        target,
        method,
        created: existing.is_none(),
        bytes,
        stat: stat_of(&written, writable),
    })
}

/// Writes a temporary file and renames it over the target, returning
/// [`Replace::WriteInPlace`] with the untouched `data` if `expected` attributes cannot be
/// applied to the temporary file.
async fn replace_with_expected(
    target: &EnvPath,
    target_local: &Path,
    dir: &Path,
    data: ByteStream,
    expected: Option<FileAttrs>,
) -> Result<u64, Replace> {
    let io_err = |e: io::Error| Replace::Failed(EnvError::io(EnvOp::Write, Some(target), e));
    let name = target_local
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = dir.join(fitted_name(
        ".",
        &name,
        &format!(".guru-{}.tmp", unique_suffix()),
    ));
    // A new file gets the usual 0666 less the umask; an existing file's mode is copied after
    // the data is written, so the temporary file starts private.
    let mode = if expected.is_some() { 0o600 } else { 0o666 };
    // The guard comes first: a write cancelled while the file is being made removes it too.
    let mut guard = TempGuard::new(temp.clone());
    let (path, state) = (temp.clone(), Arc::clone(&guard.state));
    let file = blocking(move || make_temp(&path, mode, &state))
        .await
        .map_err(io_err)?;
    if let Some(expected) = expected {
        let (file, matched) = blocking(move || {
            let matched = probe_temp_attrs(&file, expected)?;
            Ok((file, matched))
        })
        .await
        .map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            guard.disarm();
            io_err(e)
        })?;
        if !matched {
            drop(file);
            let _ = tokio::fs::remove_file(&temp).await;
            guard.disarm();
            return Err(Replace::WriteInPlace(data));
        }
        let file = tokio::fs::File::from_std(file);
        return finish_replace(
            target,
            target_local,
            dir,
            &mut guard,
            file,
            data,
            Some(expected),
        )
        .await;
    }
    let file = tokio::fs::File::from_std(file);
    finish_replace(target, target_local, dir, &mut guard, file, data, None).await
}

async fn finish_replace(
    target: &EnvPath,
    target_local: &Path,
    dir: &Path,
    guard: &mut TempGuard,
    mut file: tokio::fs::File,
    data: ByteStream,
    expected: Option<FileAttrs>,
) -> Result<u64, Replace> {
    let io_err = |e: io::Error| EnvError::io(EnvOp::Write, Some(target), e);
    let temp = guard.path.clone();
    let result = async {
        let bytes = write_chunks(&mut file, data, target).await?;
        let std_file = file.into_std().await;
        blocking(move || {
            std_file.sync_all()?;
            if let Some(expected) = expected {
                let _ =
                    std::os::unix::fs::fchown(&std_file, Some(expected.uid), Some(expected.gid));
                std_file.set_permissions(Permissions::from_mode(expected.mode))?;
                if FileAttrs::of(&std_file.metadata()?) != expected {
                    return Err(io::Error::from(io::ErrorKind::PermissionDenied));
                }
            }
            Ok(())
        })
        .await
        .map_err(io_err)?;
        tokio::fs::rename(&temp, target_local)
            .await
            .map_err(io_err)?;
        Ok::<u64, EnvError>(bytes)
    }
    .await;
    match result {
        Ok(bytes) => {
            guard.disarm();
            let dir = dir.to_path_buf();
            blocking(move || std::fs::File::open(dir)?.sync_all())
                .await
                .map_err(|e| Replace::Failed(io_err(e)))?;
            Ok(bytes)
        }
        Err(error) => {
            let _ = tokio::fs::remove_file(&guard.path).await;
            guard.disarm();
            Err(Replace::Failed(error))
        }
    }
}

/// Copies the original to the backup directory, then overwrites the target in place. The
/// target is opened once and checked to be the file `existing` describes; the copy, the write,
/// and a restore all go through that handle.
async fn write_in_place(
    target: &EnvPath,
    target_local: &Path,
    existing: &std::fs::Metadata,
    data: ByteStream,
    options: &WriteOptions,
) -> Result<u64, EnvError> {
    let io_err = |e: io::Error| EnvError::io(EnvOp::Write, Some(target), e);
    let Some(backup_dir) = &options.backup_dir else {
        return Err(EnvError::new(
            EnvOp::Write,
            Some(target),
            EnvErrorKind::PermissionDenied,
            "it must be written in place and there is no backup directory",
        ));
    };
    let name = target_local
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let backup_local =
        backup_dir
            .to_local()
            .join(fitted_name("", &name, &format!(".{}.bak", unique_suffix())));
    let backup = EnvPath::from_local(&backup_local).map_err(|e| {
        EnvError::new(
            EnvOp::Write,
            Some(target),
            EnvErrorKind::InvalidInput,
            &e.to_string(),
        )
    })?;
    let (path, expected) = (target_local.to_path_buf(), existing.clone());
    let file = blocking(move || open_target(&path, &expected))
        .await
        .map_err(io_err)?;
    let (source, to) = (file.try_clone().map_err(io_err)?, backup_local.clone());
    let copied = blocking(move || {
        let mut source = &source;
        source.seek(SeekFrom::Start(0))?;
        let mut copy = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&to)?;
        let result = io::copy(&mut source, &mut copy).and_then(|_| copy.sync_all());
        if result.is_err() {
            let _ = std::fs::remove_file(&to);
        }
        result
    })
    .await;
    copied.map_err(|e| EnvError::io(EnvOp::Write, Some(&backup), e))?;

    let file: SharedTarget = Arc::new(Mutex::new(Some(file)));
    let mut guard = InPlaceGuard(Some((Arc::clone(&file), backup_local.clone())));
    // Each step is awaited on the blocking pool, unlike `tokio::fs::File`, whose writes may
    // still be on their way when it returns: none is left running when the data fails.
    let result = async {
        with_target(&file, |mut file| {
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0)).map(drop)
        })
        .await
        .map_err(io_err)?;
        let mut data = data;
        let mut bytes = 0u64;
        while let Some(chunk) = data.next().await {
            let chunk = chunk?;
            let size = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
            with_target(&file, move |mut file| file.write_all(&chunk))
                .await
                .map_err(io_err)?;
            bytes = bytes.saturating_add(size);
        }
        with_target(&file, std::fs::File::sync_all)
            .await
            .map_err(io_err)?;
        Ok::<u64, EnvError>(bytes)
    }
    .await;
    guard.disarm();
    match result {
        Ok(bytes) => {
            let _ = tokio::fs::remove_file(&backup_local).await;
            Ok(bytes)
        }
        Err(error) => {
            let from = backup_local.clone();
            if let Err(restore_error) = blocking(move || restore_target(&from, &file)).await {
                tracing::error!(%restore_error, "could not restore a file after a failed write");
            }
            Err(error.with_backup(backup))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use futures::{FutureExt, stream};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn stream_of(parts: Vec<Result<&'static str, ()>>) -> ByteStream {
        stream::iter(parts.into_iter().map(|part| {
            part.map(Bytes::from_static_str).map_err(|()| {
                EnvError::new(EnvOp::Write, None, EnvErrorKind::Other, "the data failed")
            })
        }))
        .boxed()
    }

    trait FromStaticStr {
        fn from_static_str(text: &'static str) -> Self;
    }

    impl FromStaticStr for Bytes {
        fn from_static_str(text: &'static str) -> Self {
            Bytes::from_static(text.as_bytes())
        }
    }

    fn env_path(path: &Path) -> Result<EnvPath, Box<dyn std::error::Error>> {
        Ok(EnvPath::from_local(path)?)
    }

    fn options(backups: &Path) -> Result<WriteOptions, Box<dyn std::error::Error>> {
        Ok(WriteOptions {
            backup_dir: Some(env_path(backups)?),
        })
    }

    #[test]
    fn fitted_names_stay_within_name_max_at_a_character_boundary() {
        let long = "é".repeat(200);
        let name = fitted_name(".", &long, ".guru-123.4.tmp");
        assert!(name.len() <= NAME_MAX, "{}", name.len());
        assert!(name.starts_with(".é") && name.ends_with(".guru-123.4.tmp"));
        assert_eq!(fitted_name("", "short", ".bak"), "short.bak");
    }

    #[tokio::test]
    async fn files_with_the_longest_names_are_written_both_ways() -> TestResult {
        // Regression: the temporary and backup names were longer than NAME_MAX.
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let backups = root.join("backups");
        std::fs::create_dir(&backups)?;
        let file = root.join("x".repeat(NAME_MAX));
        std::fs::write(&file, "old")?;
        let report = write(
            &env_path(&file)?,
            stream_of(vec![Ok("new")]),
            &options(&backups)?,
        )
        .await?;
        assert_eq!(report.method, WriteMethod::Replaced);
        assert_eq!(std::fs::read_to_string(&file)?, "new");
        // A second hard link makes the write go in place, through a backup.
        std::fs::hard_link(&file, root.join("link"))?;
        let report = write(
            &env_path(&file)?,
            stream_of(vec![Ok("newer")]),
            &options(&backups)?,
        )
        .await?;
        assert_eq!(report.method, WriteMethod::InPlace);
        assert_eq!(std::fs::read_to_string(root.join("link"))?, "newer");
        assert_eq!(
            std::fs::read_dir(&backups)?.count(),
            0,
            "the backup is removed"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_in_place_write_restores_the_original() -> TestResult {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let backups = root.join("backups");
        std::fs::create_dir(&backups)?;
        let file = root.join("shared.txt");
        std::fs::write(&file, "original")?;
        std::fs::hard_link(&file, root.join("other-name"))?;
        let error = write(
            &env_path(&file)?,
            stream_of(vec![Ok("half"), Err(())]),
            &options(&backups)?,
        )
        .await
        .expect_err("the data failed");
        assert!(error.backup().is_some());
        assert_eq!(std::fs::read_to_string(&file)?, "original");
        assert_eq!(
            std::fs::read_to_string(root.join("other-name"))?,
            "original"
        );
        Ok(())
    }

    /// A chunk big enough that writing it takes a while.
    static BIG: [u8; 1 << 20] = [b'x'; 1 << 20];

    /// A file named `name` with a second hard link, so that it is written in place, and the
    /// directory for its backups.
    fn shared_file(
        root: &Path,
        name: &str,
    ) -> Result<(PathBuf, WriteOptions), Box<dyn std::error::Error>> {
        let backups = root.join(format!("{name}.backups"));
        std::fs::create_dir(&backups)?;
        let file = root.join(name);
        std::fs::write(&file, "original")?;
        std::fs::hard_link(&file, root.join(format!("{name}.link")))?;
        Ok((file, options(&backups)?))
    }

    /// Checks that `file` holds its original text, without showing megabytes when it does not.
    fn assert_original(file: &Path) -> TestResult {
        let text = std::fs::read(file)?;
        assert!(
            text == b"original",
            "{} bytes, starting {:?}",
            text.len(),
            String::from_utf8_lossy(text.get(..20).unwrap_or(&text))
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_in_place_write_restores_the_original_after_its_last_chunk() -> TestResult {
        // Regression: a chunk was still being written when the data failed, and it landed
        // after the original was restored. Writers side by side make that likely.
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let mut writers = tokio::task::JoinSet::new();
        for n in 0..8 {
            let (file, options) = shared_file(&root, &format!("shared{n}.txt"))?;
            let path = env_path(&file)?;
            writers.spawn(async move {
                for _ in 0..25 {
                    let data = stream::iter([
                        Ok(Bytes::from_static(&BIG)),
                        Ok(Bytes::from_static(b"half")),
                        Err(EnvError::new(
                            EnvOp::Write,
                            None,
                            EnvErrorKind::Other,
                            "the data failed",
                        )),
                    ])
                    .boxed();
                    let error = write(&path, data, &options)
                        .await
                        .expect_err("the data failed");
                    assert!(error.backup().is_some());
                    assert_original(&file).map_err(|e| e.to_string())?;
                }
                Ok::<(), String>(())
            });
        }
        while let Some(done) = writers.join_next().await {
            done??;
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_in_place_write_restores_the_original_after_its_last_chunk() -> TestResult {
        // Regression: a chunk was still being written when the write was cancelled, and it
        // landed after the guard restored the original.
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let (file, options) = shared_file(&root, "shared.txt")?;
        for _ in 0..10 {
            let endless = stream::repeat_with(|| Ok(Bytes::from_static(&BIG))).boxed();
            let cancelled = tokio::time::timeout(
                std::time::Duration::from_millis(20),
                write(&env_path(&file)?, endless, &options),
            )
            .await;
            assert!(cancelled.is_err(), "the write cannot finish");
            assert_original(&file)?;
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_write_cancelled_at_any_point_leaves_no_temporary_file() -> TestResult {
        // Regression: a write cancelled while its temporary file was being created left the
        // file, because the guard that removes it was made only once it was created.
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let file = root.join("f.txt");
        std::fs::write(&file, "original")?;
        let path = env_path(&file)?;
        let none = WriteOptions::default();
        for polls in 0..400 {
            let stalled = stream_of(vec![Ok("partial")])
                .chain(stream::pending())
                .boxed();
            let mut writing = std::pin::pin!(write(&path, stalled, &none));
            for _ in 0..polls {
                assert!(
                    (&mut writing).now_or_never().is_none(),
                    "the write cannot finish"
                );
                tokio::task::yield_now().await;
            }
        }
        // A file created after its write was cancelled would show up meanwhile.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let names: Vec<_> = std::fs::read_dir(&root)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<Result<_, _>>()?;
        assert_eq!(names, ["f.txt"]);
        assert_eq!(std::fs::read(&file)?, b"original");
        Ok(())
    }

    #[test]
    fn an_in_place_target_swapped_meanwhile_is_not_opened() -> TestResult {
        // Regression: the target was opened again by path for the copy and the write, so a
        // symbolic link swapped in meanwhile was followed.
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let file = root.join("target.txt");
        std::fs::write(&file, "mine")?;
        // A second link, as for an in-place write; it also keeps the inode from being reused.
        std::fs::hard_link(&file, root.join("second-link"))?;
        let examined = std::fs::metadata(&file)?;
        assert!(open_target(&file, &examined).is_ok());
        let victim = root.join("victim.txt");
        std::fs::write(&victim, "keep")?;
        std::fs::remove_file(&file)?;
        std::os::unix::fs::symlink(&victim, &file)?;
        assert!(
            open_target(&file, &examined).is_err(),
            "a link is not followed"
        );
        std::fs::remove_file(&file)?;
        std::fs::write(&file, "another file")?;
        let error = open_target(&file, &examined).expect_err("another file");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(std::fs::read_to_string(&victim)?, "keep");
        Ok(())
    }

    #[tokio::test]
    async fn only_a_loop_of_links_is_reported_as_one() -> TestResult {
        // Regression: any error of kind Other was reported as a loop of links.
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        std::os::unix::fs::symlink(root.join("b"), root.join("a"))?;
        std::os::unix::fs::symlink(root.join("a"), root.join("b"))?;
        let error = write(
            &env_path(&root.join("a"))?,
            stream_of(vec![Ok("x")]),
            &WriteOptions::default(),
        )
        .await
        .expect_err("a loop");
        assert_eq!(error.kind(), EnvErrorKind::SymlinkLoop);
        let path = env_path(&root.join("a"))?;
        let other = ResolveError::Io(io::Error::other("strange")).into_env_error(&path);
        assert_eq!(other.kind(), EnvErrorKind::Other);
        Ok(())
    }

    #[test]
    fn a_temporary_file_is_removed_only_when_its_write_made_it() -> TestResult {
        let dir = tempfile::tempdir()?;
        // A guard that ran before the file was made: the file is not made.
        let late = dir.path().join(".late.tmp");
        let guard = TempGuard::new(late.clone());
        let state = Arc::clone(&guard.state);
        drop(guard);
        let error = make_temp(&late, 0o600, &state).expect_err("the write was given up");
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(!late.exists());
        // A file of the same name that the write did not make stays.
        let other = dir.path().join(".other.tmp");
        std::fs::write(&other, "someone else's")?;
        let guard = TempGuard::new(other.clone());
        assert!(make_temp(&other, 0o600, &guard.state).is_err());
        drop(guard);
        assert_eq!(std::fs::read_to_string(&other)?, "someone else's");
        Ok(())
    }

    #[test]
    fn guards_clean_up_when_the_runtime_shuts_down() -> TestResult {
        // Regression: clean-up handed to the blocking pool during shutdown could never run.
        let dir = tempfile::tempdir()?;
        let temp = dir.path().join(".file.guru-1.1.tmp");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .build()?;
        let (started_tx, started) = tokio::sync::oneshot::channel();
        let path = temp.clone();
        runtime.spawn(async move {
            let guard = TempGuard::new(path);
            let made = make_temp(&guard.path, 0o600, &guard.state).is_ok();
            let _ = started_tx.send(made);
            std::future::pending::<()>().await;
        });
        assert!(runtime.block_on(started)?, "the temporary file is made");
        assert!(temp.exists());
        drop(runtime);
        assert!(!temp.exists(), "the temporary file is removed");
        Ok(())
    }

    #[tokio::test]
    async fn files_whose_owner_or_group_differs_choose_in_place_writes() -> TestResult {
        let attrs = FileAttrs {
            uid: 1000,
            gid: 1000,
            mode: 0o644,
        };
        assert!(!must_write_in_place(attrs, 1, true, 1000));
        assert!(must_write_in_place(attrs, 2, true, 1000));
        assert!(must_write_in_place(attrs, 1, false, 1000));
        assert!(must_write_in_place(attrs, 1, true, 1001));

        // Passing u32::MAX as uid makes fchown a no-op so probing detects a mismatch even as
        // root: the temp file is removed and the stream is returned untouched.
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let file = root.join("owned.txt");
        std::fs::write(&file, "original")?;
        let target = env_path(&file)?;
        let expected = FileAttrs {
            uid: u32::MAX,
            gid: FileAttrs::of(&std::fs::metadata(&file)?).gid,
            mode: 0o644,
        };
        let result = replace_with_expected(
            &target,
            &file,
            &root,
            stream_of(vec![Ok("replacement")]),
            Some(expected),
        )
        .await;
        let Err(Replace::WriteInPlace(mut untouched)) = result else {
            return Err("expected Replace::WriteInPlace fallback".into());
        };
        let first = untouched
            .next()
            .await
            .ok_or("stream should be untouched")??;
        assert_eq!(first.as_ref(), b"replacement");
        assert_eq!(std::fs::read_to_string(&file)?, "original");
        let names: Vec<_> = std::fs::read_dir(&root)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<Result<_, _>>()?;
        assert_eq!(names, ["owned.txt"], "no temporary file should remain");
        Ok(())
    }
}
