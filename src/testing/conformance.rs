//! The environment conformance suite (design §10.1, AGENTS §7.2).
//!
//! Every [`Environment`](crate::env::Environment) implementation must pass these checks, so
//! that the editor behaves the same on the local machine, SSH hosts, and containers. The
//! caller supplies a [`FixtureWriter`] that creates fixtures (files, links, permissions)
//! without going through the environment under test.

use bytes::Bytes;
use futures::StreamExt;
use tokio::io::AsyncReadExt;

use crate::env::{
    ByteStream, CommandSpec, EnvError, EnvErrorKind, EnvHandle, EnvOp, EnvPath, FileKind,
    RemoveKind, StdioSpec, WriteMethod, WriteOptions,
};

/// A failed conformance check.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("conformance check `{check}` failed: {detail}")]
pub struct ConformanceError {
    /// The check that failed.
    pub check: &'static str,
    /// What went wrong.
    pub detail: String,
}

fn fail(check: &'static str, detail: impl Into<String>) -> ConformanceError {
    ConformanceError {
        check,
        detail: detail.into(),
    }
}

fn path(root: &EnvPath, name: &str, check: &'static str) -> Result<EnvPath, ConformanceError> {
    root.join(name.as_bytes())
        .map_err(|e| fail(check, e.to_string()))
}

/// Creates fixture files for the suite.
pub trait FixtureWriter {
    /// Creates or replaces a file, and its parent directories.
    ///
    /// # Errors
    ///
    /// Returns a description of the failure.
    fn write_file(&self, path: &EnvPath, data: &[u8]) -> Result<(), String>;

    /// Creates a symbolic link at `link` whose target is `target`.
    ///
    /// # Errors
    ///
    /// Returns a description of the failure.
    fn symlink(&self, link: &EnvPath, target: &[u8]) -> Result<(), String>;

    /// Creates `link` as a hard link to the file `existing`.
    ///
    /// # Errors
    ///
    /// Returns a description of the failure.
    fn hard_link(&self, existing: &EnvPath, link: &EnvPath) -> Result<(), String>;

    /// Sets a file's permission bits.
    ///
    /// # Errors
    ///
    /// Returns a description of the failure.
    fn set_mode(&self, path: &EnvPath, mode: u32) -> Result<(), String>;
}

async fn read_all(
    env: &EnvHandle,
    path: &EnvPath,
    check: &'static str,
) -> Result<Vec<u8>, ConformanceError> {
    env.read_to_end(path, 1 << 20)
        .await
        .map_err(|e| fail(check, e.to_string()))
}

async fn names(
    env: &EnvHandle,
    dir: &EnvPath,
    check: &'static str,
) -> Result<Vec<(String, FileKind)>, ConformanceError> {
    let mut names: Vec<(String, FileKind)> = env
        .read_dir(dir)
        .await
        .map_err(|e| fail(check, e.to_string()))?
        .into_iter()
        .map(|entry| {
            (
                String::from_utf8_lossy(&entry.name).into_owned(),
                entry.kind,
            )
        })
        .collect();
    names.sort();
    Ok(names)
}

fn fixture(check: &'static str, result: Result<(), String>) -> Result<(), ConformanceError> {
    result.map_err(|e| fail(check, format!("fixture: {e}")))
}

/// A stream that yields `first` and then fails, like an encoder or a connection that breaks.
fn failing_stream(first: &'static [u8], path: &EnvPath) -> ByteStream {
    let error = EnvError::new(
        EnvOp::Write,
        Some(path),
        EnvErrorKind::Other,
        "the data stopped",
    );
    futures::stream::iter([Ok(Bytes::from_static(first)), Err(error)]).boxed()
}

/// Runs the checks of [`crate::env::Environment::write_stream`] in an empty directory `root`.
///
/// # Errors
///
/// Returns the first failed check.
pub async fn check_writes(
    env: &EnvHandle,
    root: &EnvPath,
    fixtures: &dyn FixtureWriter,
) -> Result<(), ConformanceError> {
    let none = WriteOptions::default();

    let check = "a new file is created";
    let new = path(root, "new.txt", check)?;
    let report = env
        .write_bytes(&new, Bytes::from_static(b"hello\n"), &none)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    if !report.created || report.bytes != 6 || report.method != WriteMethod::Replaced {
        return Err(fail(check, format!("{report:?}")));
    }
    if read_all(env, &new, check).await? != b"hello\n" || report.stat.size != 6 {
        return Err(fail(check, "wrong contents"));
    }

    let check = "an existing file keeps its permissions";
    let kept = path(root, "kept.txt", check)?;
    fixture(check, fixtures.write_file(&kept, b"old"))?;
    fixture(check, fixtures.set_mode(&kept, 0o640))?;
    let report = env
        .write_bytes(&kept, Bytes::from_static(b"new"), &none)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    if report.created || report.stat.mode & 0o777 != 0o640 {
        return Err(fail(check, format!("{report:?}")));
    }
    if read_all(env, &kept, check).await? != b"new" {
        return Err(fail(check, "wrong contents"));
    }

    let check = "no temporary file is left";
    let listed = names(env, root, check).await?;
    let expected = [
        ("kept.txt".to_string(), FileKind::File),
        ("new.txt".to_string(), FileKind::File),
    ];
    if listed != expected {
        return Err(fail(check, format!("{listed:?}")));
    }

    let check = "a chain of symbolic links is written through";
    let real = path(root, "real.txt", check)?;
    let first = path(root, "link1", check)?;
    let second = path(root, "link2", check)?;
    fixture(check, fixtures.write_file(&real, b"old"))?;
    fixture(check, fixtures.symlink(&second, b"real.txt"))?;
    fixture(check, fixtures.symlink(&first, second.as_bytes()))?;
    let report = env
        .write_bytes(&first, Bytes::from_static(b"through"), &none)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    if report.target != real || read_all(env, &real, check).await? != b"through" {
        return Err(fail(check, format!("{report:?}")));
    }
    let listed = names(env, root, check).await?;
    let links_kept = listed.contains(&("link1".to_string(), FileKind::Symlink))
        && listed.contains(&("link2".to_string(), FileKind::Symlink));
    if !links_kept {
        return Err(fail(check, format!("links replaced: {listed:?}")));
    }

    let check = "a dangling symbolic link creates its target";
    let dangling = path(root, "dangling", check)?;
    let created = path(root, "created.txt", check)?;
    fixture(check, fixtures.symlink(&dangling, b"created.txt"))?;
    env.write_bytes(&dangling, Bytes::from_static(b"made"), &none)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    if read_all(env, &created, check).await? != b"made" {
        return Err(fail(check, "target not written"));
    }

    let check = "a loop of symbolic links is reported";
    let loop_a = path(root, "loop_a", check)?;
    let loop_b = path(root, "loop_b", check)?;
    fixture(check, fixtures.symlink(&loop_a, b"loop_b"))?;
    fixture(check, fixtures.symlink(&loop_b, b"loop_a"))?;
    match env
        .write_bytes(&loop_a, Bytes::from_static(b"x"), &none)
        .await
    {
        Err(e) if e.kind() == EnvErrorKind::SymlinkLoop => {}
        other => return Err(fail(check, format!("{other:?}"))),
    }

    let check = "a file with hard links is written in place";
    let backups = path(root, "backups", check)?;
    env.create_dir(&backups)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    let with_backups = WriteOptions {
        backup_dir: Some(backups.clone()),
    };
    let hard_a = path(root, "hard_a", check)?;
    let hard_b = path(root, "hard_b", check)?;
    fixture(check, fixtures.write_file(&hard_a, b"shared"))?;
    fixture(check, fixtures.hard_link(&hard_a, &hard_b))?;
    let report = env
        .write_bytes(&hard_a, Bytes::from_static(b"both"), &with_backups)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    if report.method != WriteMethod::InPlace || read_all(env, &hard_b, check).await? != b"both" {
        return Err(fail(check, format!("{report:?}")));
    }
    if !names(env, &backups, check).await?.is_empty() {
        return Err(fail(check, "the backup was not removed"));
    }

    let check = "an in-place write needs a backup directory";
    match env
        .write_bytes(&hard_a, Bytes::from_static(b"lost"), &none)
        .await
    {
        Err(_) if read_all(env, &hard_b, check).await? == b"both" => {}
        other => return Err(fail(check, format!("{other:?}"))),
    }

    let check = "a failed in-place write restores the original and keeps the backup";
    match env
        .write_stream(&hard_a, failing_stream(b"partial", &hard_a), &with_backups)
        .await
    {
        Err(e) if e.backup().is_some() => {
            if read_all(env, &hard_a, check).await? != b"both" {
                return Err(fail(check, "the original was not restored"));
            }
            let backup = e.backup().cloned().unwrap_or_else(|| backups.clone());
            if read_all(env, &backup, check).await? != b"both" {
                return Err(fail(check, "the backup does not hold the original"));
            }
            // A copy of a file that may be private (review M7 H-4).
            let check = "a backup is readable by its owner only";
            let stat = env
                .stat(&backup)
                .await
                .map_err(|e| fail(check, e.to_string()))?;
            if stat.mode & 0o077 != 0 {
                return Err(fail(check, format!("its mode is {:o}", stat.mode & 0o7777)));
            }
        }
        other => return Err(fail(check, format!("{other:?}"))),
    }

    let check = "a failed write leaves the target and no temporary file";
    let target = path(root, "target.txt", check)?;
    fixture(check, fixtures.write_file(&target, b"intact"))?;
    let before = names(env, root, check).await?;
    match env
        .write_stream(&target, failing_stream(b"partial", &target), &none)
        .await
    {
        Err(_) => {}
        Ok(report) => return Err(fail(check, format!("succeeded: {report:?}"))),
    }
    if read_all(env, &target, check).await? != b"intact" {
        return Err(fail(check, "the target changed"));
    }
    if names(env, root, check).await? != before {
        return Err(fail(check, "a temporary file was left"));
    }

    let check = "a directory is not written";
    match env
        .write_bytes(&backups, Bytes::from_static(b"x"), &none)
        .await
    {
        Err(e) if e.kind() == EnvErrorKind::IsADirectory => Ok(()),
        other => Err(fail(check, format!("{other:?}"))),
    }
}

/// Runs the file-system checks in an empty directory `root` of the environment.
///
/// # Errors
///
/// Returns the first failed check.
pub async fn check_files(
    env: &EnvHandle,
    root: &EnvPath,
    fixtures: &dyn FixtureWriter,
) -> Result<(), ConformanceError> {
    // Missing files report NotFound.
    let check = "missing files are not found";
    let missing = path(root, "missing", check)?;
    match env.read_stream(&missing).await {
        Err(e) if e.kind() == EnvErrorKind::NotFound => {}
        Err(e) => return Err(fail(check, format!("wrong error: {e}"))),
        Ok(_) => return Err(fail(check, "reading a missing file succeeded")),
    }
    match env.stat(&missing).await {
        Err(e) if e.kind() == EnvErrorKind::NotFound => {}
        other => return Err(fail(check, format!("stat gave {other:?}"))),
    }

    // A file's contents come back exactly, through the stream and through read_to_end.
    let check = "files read back exactly";
    let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    let file = path(root, "data.bin", check)?;
    fixtures
        .write_file(&file, &data)
        .map_err(|e| fail(check, e))?;
    let mut streamed = Vec::new();
    let mut stream = env
        .read_stream(&file)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    while let Some(chunk) = stream.next().await {
        streamed.extend_from_slice(&chunk.map_err(|e| fail(check, e.to_string()))?);
    }
    if streamed != data {
        return Err(fail(check, "streamed contents differ"));
    }
    let whole = env
        .read_to_end(&file, data.len())
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    if whole != data {
        return Err(fail(check, "read_to_end contents differ"));
    }

    let check = "read_to_end enforces its limit";
    match env.read_to_end(&file, data.len() - 1).await {
        Err(e) if e.kind() == EnvErrorKind::TooLarge => {}
        other => return Err(fail(check, format!("gave {:?}", other.map(|d| d.len())))),
    }

    let check = "stat reports type and size";
    let stat = env
        .stat(&file)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    if stat.kind != FileKind::File || stat.size != data.len() as u64 {
        return Err(fail(check, format!("{stat:?}")));
    }
    let stat = env
        .stat(root)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    if stat.kind != FileKind::Directory {
        return Err(fail(check, format!("root is {stat:?}")));
    }

    let check = "directories are created and listed";
    let dir = path(root, "sub", check)?;
    env.create_dir(&dir)
        .await
        .map_err(|e| fail(check, e.to_string()))?;

    // A directory is refused when opened, not when its first chunk is read (finding M0-3.4).
    let check = "directories are not read as files";
    match env.read_stream(&dir).await {
        Err(e) if e.kind() == EnvErrorKind::IsADirectory => {}
        Err(e) => return Err(fail(check, format!("wrong error: {e}"))),
        Ok(_) => return Err(fail(check, "opening a directory for reading succeeded")),
    }

    let check = "directories are created and listed";
    match env.create_dir(&dir).await {
        Err(e) if e.kind() == EnvErrorKind::AlreadyExists => {}
        other => return Err(fail(check, format!("second create gave {other:?}"))),
    }
    let mut names: Vec<(Vec<u8>, FileKind)> = env
        .read_dir(root)
        .await
        .map_err(|e| fail(check, e.to_string()))?
        .into_iter()
        .map(|entry| (entry.name, entry.kind))
        .collect();
    names.sort();
    let expected = vec![
        (b"data.bin".to_vec(), FileKind::File),
        (b"sub".to_vec(), FileKind::Directory),
    ];
    if names != expected {
        return Err(fail(check, format!("listed {names:?}")));
    }

    let check = "files are renamed";
    let renamed = path(root, "sub/moved.bin", check)?;
    env.rename(&file, &renamed)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    if env.stat(&file).await.is_ok() || env.stat(&renamed).await.is_err() {
        return Err(fail(check, "rename did not move the file"));
    }

    let check = "files and directories are removed";
    match env.remove(&dir, RemoveKind::EmptyDir).await {
        Err(_) => {}
        Ok(()) => return Err(fail(check, "removed a non-empty directory as empty")),
    }
    env.remove(&renamed, RemoveKind::File)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    env.remove(&dir, RemoveKind::EmptyDir)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    let tree = path(root, "tree/a/b.txt", check)?;
    fixtures
        .write_file(&tree, b"x")
        .map_err(|e| fail(check, e))?;
    let tree_root = path(root, "tree", check)?;
    env.remove(&tree_root, RemoveKind::Tree)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    if env.stat(&tree_root).await.is_ok() {
        return Err(fail(check, "tree still exists"));
    }

    let check = "canonical paths are stable";
    let resolved = env
        .canonicalize(root)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    let again = env
        .canonicalize(&resolved)
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    if resolved != again {
        return Err(fail(check, format!("{resolved} then {again}")));
    }
    Ok(())
}

/// The process [`check_processes`] runs; environments without a shell must script it.
#[must_use]
pub fn conformance_process() -> CommandSpec {
    CommandSpec::new("sh")
        .args(["-c", "printf out; printf err >&2; exit 3"])
        .stdout(StdioSpec::Piped)
        .stderr(StdioSpec::Piped)
}

/// Runs the process checks.
///
/// # Errors
///
/// Returns the first failed check.
pub async fn check_processes(env: &EnvHandle) -> Result<(), ConformanceError> {
    let check = "processes run with separate output streams";
    let mut child = env
        .spawn(&conformance_process())
        .await
        .map_err(|e| fail(check, e.to_string()))?;
    let mut out = String::new();
    let mut err = String::new();
    if let Some(mut stdout) = child.take_stdout() {
        stdout
            .read_to_string(&mut out)
            .await
            .map_err(|e| fail(check, e.to_string()))?;
    }
    if let Some(mut stderr) = child.take_stderr() {
        stderr
            .read_to_string(&mut err)
            .await
            .map_err(|e| fail(check, e.to_string()))?;
    }
    let status = child.wait().await.map_err(|e| fail(check, e.to_string()))?;
    if (out.as_str(), err.as_str(), status.code) != ("out", "err", Some(3)) {
        return Err(fail(check, format!("got {out:?}, {err:?}, {status:?}")));
    }

    let check = "missing programs are not found";
    match env
        .spawn(&CommandSpec::new("guru-no-such-program-for-conformance"))
        .await
    {
        Err(e) if e.kind() == EnvErrorKind::NotFound => Ok(()),
        Err(e) => Err(fail(check, format!("wrong error: {e}"))),
        Ok(_) => Err(fail(check, "a missing program started")),
    }
}
