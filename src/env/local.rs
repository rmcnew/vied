//! The local machine as an [`Environment`] (design §10.2).

use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};
use tokio_util::io::ReaderStream;

use super::{
    ByteStream, Child, ChildControl, CommandSpec, DirEntry, EnvError, EnvId, EnvOp, EnvPath,
    Environment, FileKind, FileStat, ProcessGroup, ProcessStatus, RemoveKind, StdioSpec,
    WriteOptions, WriteReport,
};

/// Size of the chunks a local file is read in.
const READ_CHUNK: usize = 64 * 1024;

/// The machine vied runs on: files through `tokio::fs`, processes through
/// `tokio::process::Command`.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalEnv;

impl LocalEnv {
    /// Creates the local environment.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

pub(super) fn kind_of(file_type: std::fs::FileType) -> FileKind {
    if file_type.is_file() {
        FileKind::File
    } else if file_type.is_dir() {
        FileKind::Directory
    } else if file_type.is_symlink() {
        FileKind::Symlink
    } else {
        FileKind::Other
    }
}

/// Vim's rule for 'readonly' (`readfile()` in Vim's `fileio.c`): a file is read-only if it has
/// no write permission bits, or if `access(2)` denies the user write access (ownership, ACLs, a
/// read-only file system). The permission bits matter for root, whom `access(2)` lets write
/// any file.
pub(super) fn is_read_only(mode: u32, writable: bool) -> bool {
    mode & 0o222 == 0 || !writable
}

/// Accepts regular files only: a directory is reported as such, and anything else (FIFOs,
/// sockets, devices) as invalid input.
fn check_regular(metadata: &std::fs::Metadata) -> std::io::Result<()> {
    if metadata.is_file() {
        Ok(())
    } else if metadata.is_dir() {
        Err(std::io::Error::from(std::io::ErrorKind::IsADirectory))
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ))
    }
}

fn stdio(spec: StdioSpec) -> Stdio {
    match spec {
        StdioSpec::Null => Stdio::null(),
        StdioSpec::Piped => Stdio::piped(),
        StdioSpec::Inherit => Stdio::inherit(),
    }
}

impl Environment for LocalEnv {
    fn id(&self) -> EnvId {
        EnvId::Local
    }

    fn read_stream<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<ByteStream, EnvError>> {
        async move {
            let local = path.to_local();
            let err = |e| EnvError::io(EnvOp::Read, Some(path), e);
            // Checked before opening, because opening a FIFO waits for a writer and opening a
            // device can have effects; and again on the open file, which may have been
            // replaced in between.
            let named = tokio::fs::metadata(&local).await.map_err(err)?;
            check_regular(&named).map_err(err)?;
            let file = tokio::fs::File::open(&local).await.map_err(err)?;
            let opened = file.metadata().await.map_err(err)?;
            check_regular(&opened).map_err(err)?;
            let owned = path.clone();
            let stream = ReaderStream::with_capacity(file, READ_CHUNK)
                .map(move |chunk| chunk.map_err(|e| EnvError::io(EnvOp::Read, Some(&owned), e)));
            Ok(stream.boxed())
        }
        .boxed()
    }

    fn stat<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<FileStat, EnvError>> {
        async move {
            let local = path.to_local();
            let (meta, writable) = tokio::task::spawn_blocking(move || {
                let meta = std::fs::metadata(&local)?;
                let writable = rustix::fs::access(&local, rustix::fs::Access::WRITE_OK).is_ok();
                Ok((meta, writable))
            })
            .await
            .unwrap_or_else(|join| Err(std::io::Error::other(join.to_string())))
            .map_err(|e| EnvError::io(EnvOp::Stat, Some(path), e))?;
            let mode = meta.permissions().mode();
            Ok(FileStat {
                kind: kind_of(meta.file_type()),
                size: meta.len(),
                modified: meta.modified().ok(),
                mode,
                read_only: is_read_only(mode, writable),
            })
        }
        .boxed()
    }

    fn read_dir<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<Vec<DirEntry>, EnvError>> {
        async move {
            let err = |e| EnvError::io(EnvOp::ListDir, Some(path), e);
            let mut entries = tokio::fs::read_dir(path.to_local()).await.map_err(err)?;
            let mut out = Vec::new();
            while let Some(entry) = entries.next_entry().await.map_err(err)? {
                let kind = entry.file_type().await.map_or(FileKind::Other, kind_of);
                out.push(DirEntry {
                    name: entry.file_name().as_bytes().to_vec(),
                    kind,
                });
            }
            Ok(out)
        }
        .boxed()
    }

    fn create_dir<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<(), EnvError>> {
        async move {
            tokio::fs::create_dir(path.to_local())
                .await
                .map_err(|e| EnvError::io(EnvOp::CreateDir, Some(path), e))
        }
        .boxed()
    }

    fn rename<'a>(
        &'a self,
        from: &'a EnvPath,
        to: &'a EnvPath,
    ) -> BoxFuture<'a, Result<(), EnvError>> {
        async move {
            tokio::fs::rename(from.to_local(), to.to_local())
                .await
                .map_err(|e| EnvError::io(EnvOp::Rename, Some(from), e))
        }
        .boxed()
    }

    fn remove<'a>(
        &'a self,
        path: &'a EnvPath,
        kind: RemoveKind,
    ) -> BoxFuture<'a, Result<(), EnvError>> {
        async move {
            let local = path.to_local();
            let result = match kind {
                RemoveKind::File => tokio::fs::remove_file(local).await,
                RemoveKind::EmptyDir => tokio::fs::remove_dir(local).await,
                RemoveKind::Tree => tokio::fs::remove_dir_all(local).await,
            };
            result.map_err(|e| EnvError::io(EnvOp::Remove, Some(path), e))
        }
        .boxed()
    }

    fn write_stream<'a>(
        &'a self,
        path: &'a EnvPath,
        data: ByteStream,
        options: &'a WriteOptions,
    ) -> BoxFuture<'a, Result<WriteReport, EnvError>> {
        super::local_write::write(path, data, options).boxed()
    }

    fn canonicalize<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<EnvPath, EnvError>> {
        async move {
            let resolved = tokio::fs::canonicalize(path.to_local())
                .await
                .map_err(|e| EnvError::io(EnvOp::Canonicalize, Some(path), e))?;
            EnvPath::from_local(&resolved).map_err(|e| {
                EnvError::new(
                    EnvOp::Canonicalize,
                    Some(path),
                    super::EnvErrorKind::InvalidInput,
                    &e.to_string(),
                )
            })
        }
        .boxed()
    }

    fn spawn<'a>(&'a self, command: &'a CommandSpec) -> BoxFuture<'a, Result<Child, EnvError>> {
        async move {
            let (stdin, stdout, stderr) = command.stdio();
            let mut cmd = tokio::process::Command::new(command.program());
            for key in command.removed_env_vars() {
                cmd.env_remove(key);
            }
            cmd.args(command.arguments())
                .envs(command.env_vars().iter().map(|(k, v)| (k, v)))
                .stdin(stdio(stdin))
                .stdout(stdio(stdout))
                .stderr(stdio(stderr))
                .kill_on_drop(true);
            if let Some(dir) = command.working_dir() {
                cmd.current_dir(dir.to_local());
            }
            if command.group() == ProcessGroup::Own {
                // Its process id becomes its group's id.
                cmd.process_group(0);
            }
            let mut child = cmd
                .spawn()
                .map_err(|e| EnvError::io(EnvOp::Spawn, command.working_dir(), e))?;
            let stdin = child.stdin.take().map(|s| Box::new(s) as super::ChildStdin);
            let stdout = child
                .stdout
                .take()
                .map(|s| Box::new(s) as super::ChildOutput);
            let stderr = child
                .stderr
                .take()
                .map(|s| Box::new(s) as super::ChildOutput);
            Ok(Child::new(
                stdin,
                stdout,
                stderr,
                Box::new(LocalChild {
                    child,
                    group: command.group(),
                }),
            ))
        }
        .boxed()
    }
}

/// A local child process.
#[derive(Debug)]
struct LocalChild {
    child: tokio::process::Child,
    group: ProcessGroup,
}

impl LocalChild {
    /// Kills the process's own group, while the process has not been waited for: until then
    /// its id, which is the group's, cannot have been reused.
    fn kill_group(&self) {
        if self.group != ProcessGroup::Own {
            return;
        }
        let Some(pid) = self
            .child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw)
        else {
            return;
        };
        // The group may be gone already, which is what was wanted.
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
}

impl Drop for LocalChild {
    fn drop(&mut self) {
        // `kill_on_drop` kills only the process itself.
        self.kill_group();
    }
}

impl ChildControl for LocalChild {
    fn wait(&mut self) -> BoxFuture<'_, Result<ProcessStatus, EnvError>> {
        async move {
            let status = self
                .child
                .wait()
                .await
                .map_err(|e| EnvError::io(EnvOp::Process, None, e))?;
            Ok(ProcessStatus {
                code: status.code(),
                signal: status.signal(),
            })
        }
        .boxed()
    }

    fn kill(&mut self) -> BoxFuture<'_, Result<(), EnvError>> {
        async move {
            self.kill_group();
            self.child
                .kill()
                .await
                .map_err(|e| EnvError::io(EnvOp::Process, None, e))
        }
        .boxed()
    }

    fn id(&self) -> Option<u32> {
        self.child.id()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_follows_vims_rule() {
        // Writable by the user and with write bits: not read-only.
        assert!(!is_read_only(0o644, true));
        // No write bits: read-only, even for root, whom access(2) lets write.
        assert!(is_read_only(0o444, true));
        // Write bits for someone else only (finding M0-1.6): read-only.
        assert!(is_read_only(0o644, false));
    }

    /// Review M6 H-1: the Git service keeps variables such as `GIT_DIR` from `git`.
    #[tokio::test]
    async fn removed_variables_are_kept_from_the_process_and_added_ones_win() {
        use tokio::io::AsyncReadExt as _;
        let spec = CommandSpec::new("/usr/bin/env")
            .env_remove("PATH")
            .env_remove("VIED_TEST_ADDED")
            .env("VIED_TEST_ADDED", "yes")
            .stdout(StdioSpec::Piped);
        let mut child = LocalEnv::new().spawn(&spec).await.expect("env runs");
        let mut out = Vec::new();
        child
            .take_stdout()
            .expect("piped")
            .read_to_end(&mut out)
            .await
            .expect("output");
        assert!(child.wait().await.expect("exits").success());
        let out = String::from_utf8_lossy(&out);
        assert!(!out.lines().any(|l| l.starts_with("PATH=")), "{out}");
        assert!(out.lines().any(|l| l == "VIED_TEST_ADDED=yes"), "{out}");
    }
}
