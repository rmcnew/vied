//! Environments: where files live and processes run (design §10.1).
//!
//! All file access and process creation goes through the [`Environment`] trait, even for local
//! files, so that SSH hosts ([`SshEnv`]) and containers ([`ContainerEnv`]) slot in without
//! changes elsewhere. The trait is
//! async and returns boxed futures so it can be used as a trait object. Following AGENTS §7.2,
//! it carries no contracts itself: callers use the [`EnvHandle`] facade, whose boundary checks
//! are contract-guarded helpers, and every implementation passes the shared conformance suite
//! (`src/testing/conformance.rs`).

mod container;
mod hostpath;
mod local;
mod local_write;
mod posix;
pub(crate) use posix::FIND_PROGRAM;
mod ssh;

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use contracts::{ensures, requires};
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::core::violation;

pub use crate::core::location::{EnvId, EnvPath, Location, PathError};
pub use crate::core::remote::{EnvInfo, EnvState};
pub use container::{ContainerEnv, ContainerOptions};
pub use local::LocalEnv;
pub use ssh::{Askpass, AskpassTicket, MAX_CONTROL_PATH, SshEnv, SshOptions};

/// Where a remote environment reports changes of its connection; the registry forwards them
/// to the editor (design §10.3).
pub type StatusSink = Arc<dyn Fn(EnvState) + Send + Sync>;

/// What an environment operation was doing when it failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvOp {
    /// Reading a file.
    Read,
    /// Reading a file's metadata.
    Stat,
    /// Listing a directory.
    ListDir,
    /// Creating a directory.
    CreateDir,
    /// Renaming a file.
    Rename,
    /// Removing a file or directory.
    Remove,
    /// Resolving a path.
    Canonicalize,
    /// Starting a process.
    Spawn,
    /// Waiting for or stopping a process.
    Process,
    /// Writing a file.
    Write,
    /// Connecting to a remote environment.
    Connect,
}

impl fmt::Display for EnvOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            EnvOp::Read => "read",
            EnvOp::Stat => "inspect",
            EnvOp::ListDir => "list",
            EnvOp::CreateDir => "create directory",
            EnvOp::Rename => "rename",
            EnvOp::Remove => "remove",
            EnvOp::Canonicalize => "resolve",
            EnvOp::Spawn => "start",
            EnvOp::Process => "control process",
            EnvOp::Write => "write",
            EnvOp::Connect => "connect to",
        })
    }
}

/// The kind of an environment failure, independent of the operating system's error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvErrorKind {
    /// The file or directory does not exist.
    NotFound,
    /// The user may not perform the operation.
    PermissionDenied,
    /// The target already exists.
    AlreadyExists,
    /// A directory was found where a file was expected.
    IsADirectory,
    /// A file was found where a directory was expected.
    NotADirectory,
    /// The data is larger than the caller allows.
    TooLarge,
    /// The request was malformed.
    InvalidInput,
    /// A chain of symbolic links is a loop or too long (`ELOOP`).
    SymlinkLoop,
    /// The file system is full.
    StorageFull,
    /// A remote environment is not connected, or its connection was lost (design §10.3).
    Disconnected,
    /// Anything else.
    Other,
}

impl From<io::ErrorKind> for EnvErrorKind {
    fn from(kind: io::ErrorKind) -> Self {
        match kind {
            io::ErrorKind::NotFound => EnvErrorKind::NotFound,
            io::ErrorKind::PermissionDenied => EnvErrorKind::PermissionDenied,
            io::ErrorKind::AlreadyExists => EnvErrorKind::AlreadyExists,
            io::ErrorKind::IsADirectory => EnvErrorKind::IsADirectory,
            io::ErrorKind::NotADirectory => EnvErrorKind::NotADirectory,
            io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => EnvErrorKind::InvalidInput,
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => EnvErrorKind::StorageFull,
            _ => EnvErrorKind::Other,
        }
    }
}

/// A failed environment operation.
#[derive(Debug, thiserror::Error)]
#[error(
    "could not {op}{}: {source}{}",
    path_suffix(.path.as_ref()),
    backup_suffix(.backup.as_ref())
)]
pub struct EnvError {
    op: EnvOp,
    path: Option<EnvPath>,
    kind: EnvErrorKind,
    /// Where a copy of the original file was kept, after a failed in-place write.
    backup: Option<EnvPath>,
    #[source]
    source: io::Error,
}

fn path_suffix(path: Option<&EnvPath>) -> String {
    path.map(|p| format!(" \"{p}\"")).unwrap_or_default()
}

fn backup_suffix(backup: Option<&EnvPath>) -> String {
    backup
        .map(|p| format!("; the original file is kept in \"{p}\""))
        .unwrap_or_default()
}

impl EnvError {
    /// Creates an error from an I/O error.
    #[must_use]
    pub fn io(op: EnvOp, path: Option<&EnvPath>, source: io::Error) -> Self {
        Self {
            op,
            path: path.cloned(),
            kind: source.kind().into(),
            backup: None,
            source,
        }
    }

    /// Creates an error of a given kind with a description.
    #[must_use]
    pub fn new(op: EnvOp, path: Option<&EnvPath>, kind: EnvErrorKind, message: &str) -> Self {
        Self {
            op,
            path: path.cloned(),
            kind,
            backup: None,
            source: io::Error::other(message.to_string()),
        }
    }

    /// Records where a copy of the original file was kept.
    #[must_use]
    pub fn with_backup(mut self, backup: EnvPath) -> Self {
        self.backup = Some(backup);
        self
    }

    /// Returns where a copy of the original file was kept after a failed in-place write.
    #[must_use]
    pub fn backup(&self) -> Option<&EnvPath> {
        self.backup.as_ref()
    }

    /// Returns the operation that failed.
    #[must_use]
    pub fn op(&self) -> EnvOp {
        self.op
    }

    /// Returns the path involved, if any.
    #[must_use]
    pub fn path(&self) -> Option<&EnvPath> {
        self.path.as_ref()
    }

    /// Returns the kind of failure.
    #[must_use]
    pub fn kind(&self) -> EnvErrorKind {
        self.kind
    }
}

/// The type of a directory entry or file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FileKind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// A symbolic link (only reported by [`Environment::read_dir`], which does not follow
    /// links).
    Symlink,
    /// Anything else: devices, sockets, pipes.
    Other,
}

/// Metadata of a file, following symbolic links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStat {
    /// The file's type.
    pub kind: FileKind,
    /// Its size in bytes.
    pub size: u64,
    /// Its modification time, if the environment reports one.
    pub modified: Option<SystemTime>,
    /// Its POSIX permission bits.
    pub mode: u32,
    /// Whether the user may not write it, as Vim decides 'readonly': the file has no write
    /// permission bits, or the system denies the user write access. Environments without
    /// access checks use the permission bits alone.
    pub read_only: bool,
}

/// An entry of a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    /// The entry's name: bytes, because local names need not be UTF-8.
    pub name: Vec<u8>,
    /// The entry's type, without following symbolic links.
    pub kind: FileKind,
}

/// What [`Environment::remove`] removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveKind {
    /// A file.
    File,
    /// An empty directory.
    EmptyDir,
    /// A directory and everything in it.
    Tree,
}

/// A file's contents as a stream of chunks, so that large files are never held in one
/// allocation while being read.
pub type ByteStream = BoxStream<'static, Result<Bytes, EnvError>>;

/// What a child process's standard stream is connected to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StdioSpec {
    /// Nothing (`/dev/null`).
    #[default]
    Null,
    /// A pipe that guru reads or writes.
    Piped,
    /// guru's own stream.
    Inherit,
}

/// The process group a child process starts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ProcessGroup {
    /// guru's own, so that a process given the terminal can read it.
    #[default]
    Inherit,
    /// A new group, so that killing the process also kills the processes it started, such
    /// as the subshells and pipelines of a shell command. A process in it cannot read the
    /// terminal.
    Own,
}

/// A process to start: a program and an argument vector, never a shell string (design §10.5).
///
/// # Examples
///
/// ```
/// use guru::env::{CommandSpec, StdioSpec};
///
/// let spec = CommandSpec::new("git")
///     .arg("status")
///     .arg("--porcelain=v2")
///     .stdout(StdioSpec::Piped);
/// assert_eq!(spec.program(), "git");
/// assert_eq!(spec.arguments().len(), 2);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    program: OsString,
    args: Vec<OsString>,
    cwd: Option<EnvPath>,
    env: Vec<(OsString, OsString)>,
    env_removed: Vec<OsString>,
    stdin: StdioSpec,
    stdout: StdioSpec,
    stderr: StdioSpec,
    group: ProcessGroup,
}

impl CommandSpec {
    /// Starts describing a process that runs `program`.
    #[must_use]
    pub fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            env_removed: Vec::new(),
            stdin: StdioSpec::Null,
            stdout: StdioSpec::Null,
            stderr: StdioSpec::Null,
            group: ProcessGroup::Inherit,
        }
    }

    /// Adds an argument.
    #[must_use]
    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Adds arguments.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Sets the working directory.
    #[must_use]
    pub fn current_dir(mut self, dir: EnvPath) -> Self {
        self.cwd = Some(dir);
        self
    }

    /// Adds an environment variable for the process.
    #[must_use]
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Keeps a variable of guru's own environment from the process. Variables added with
    /// [`CommandSpec::env`] are set after the removals, so they are kept.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::env::CommandSpec;
    ///
    /// let spec = CommandSpec::new("git").env_remove("GIT_DIR");
    /// assert_eq!(spec.removed_env_vars(), ["GIT_DIR"]);
    /// ```
    #[must_use]
    pub fn env_remove(mut self, key: impl Into<OsString>) -> Self {
        self.env_removed.push(key.into());
        self
    }

    /// Connects standard input.
    #[must_use]
    pub fn stdin(mut self, spec: StdioSpec) -> Self {
        self.stdin = spec;
        self
    }

    /// Connects standard output.
    #[must_use]
    pub fn stdout(mut self, spec: StdioSpec) -> Self {
        self.stdout = spec;
        self
    }

    /// Connects standard error.
    #[must_use]
    pub fn stderr(mut self, spec: StdioSpec) -> Self {
        self.stderr = spec;
        self
    }

    /// Sets the process group the process starts in.
    #[must_use]
    pub fn process_group(mut self, group: ProcessGroup) -> Self {
        self.group = group;
        self
    }

    /// Returns the program.
    #[must_use]
    pub fn program(&self) -> &OsStr {
        &self.program
    }

    /// Returns the arguments.
    #[must_use]
    pub fn arguments(&self) -> &[OsString] {
        &self.args
    }

    /// Returns the working directory, if set.
    #[must_use]
    pub fn working_dir(&self) -> Option<&EnvPath> {
        self.cwd.as_ref()
    }

    /// Returns the added environment variables.
    #[must_use]
    pub fn env_vars(&self) -> &[(OsString, OsString)] {
        &self.env
    }

    /// Returns the variables of guru's environment kept from the process.
    #[must_use]
    pub fn removed_env_vars(&self) -> &[OsString] {
        &self.env_removed
    }

    /// Returns how (standard input, output, error) are connected.
    #[must_use]
    pub fn stdio(&self) -> (StdioSpec, StdioSpec, StdioSpec) {
        (self.stdin, self.stdout, self.stderr)
    }

    /// Returns the process group the process starts in.
    #[must_use]
    pub fn group(&self) -> ProcessGroup {
        self.group
    }
}

/// How a process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessStatus {
    /// The exit code, if it exited normally.
    pub code: Option<i32>,
    /// The signal that ended it, if any.
    pub signal: Option<i32>,
}

impl ProcessStatus {
    /// Returns `true` if the process exited with code 0.
    #[must_use]
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// Waits for and stops a child process; implemented by each environment.
pub trait ChildControl: Send + fmt::Debug {
    /// Waits for the process to exit.
    fn wait(&mut self) -> BoxFuture<'_, Result<ProcessStatus, EnvError>>;
    /// Stops the process, and the processes of its group if it was started in one of its own
    /// ([`ProcessGroup::Own`]), and waits for it to exit.
    fn kill(&mut self) -> BoxFuture<'_, Result<(), EnvError>>;
    /// Returns the process id, if the environment has one.
    fn id(&self) -> Option<u32>;
}

/// The standard input of a child process.
pub type ChildStdin = Box<dyn AsyncWrite + Send + Unpin>;
/// The standard output or error of a child process.
pub type ChildOutput = Box<dyn AsyncRead + Send + Unpin>;

/// A running process.
pub struct Child {
    stdin: Option<ChildStdin>,
    stdout: Option<ChildOutput>,
    stderr: Option<ChildOutput>,
    control: Box<dyn ChildControl>,
}

impl fmt::Debug for Child {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Child")
            .field("stdin", &self.stdin.is_some())
            .field("stdout", &self.stdout.is_some())
            .field("stderr", &self.stderr.is_some())
            .field("control", &self.control)
            .finish()
    }
}

impl Child {
    /// Assembles a child from its parts; used by environment implementations.
    #[must_use]
    pub fn new(
        stdin: Option<ChildStdin>,
        stdout: Option<ChildOutput>,
        stderr: Option<ChildOutput>,
        control: Box<dyn ChildControl>,
    ) -> Self {
        Self {
            stdin,
            stdout,
            stderr,
            control,
        }
    }

    /// Takes the standard input pipe, if it was piped.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.stdin.take()
    }

    /// Takes the standard output pipe, if it was piped.
    pub fn take_stdout(&mut self) -> Option<ChildOutput> {
        self.stdout.take()
    }

    /// Takes the standard error pipe, if it was piped.
    pub fn take_stderr(&mut self) -> Option<ChildOutput> {
        self.stderr.take()
    }

    /// Waits for the process to exit.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the environment cannot wait for the process.
    pub async fn wait(&mut self) -> Result<ProcessStatus, EnvError> {
        self.control.wait().await
    }

    /// Stops the process, and the processes of its group if it was started in one of its own
    /// ([`ProcessGroup::Own`]), and waits for it to exit.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the process cannot be stopped.
    pub async fn kill(&mut self) -> Result<(), EnvError> {
        self.control.kill().await
    }

    /// Returns the process id, if the environment has one.
    #[must_use]
    pub fn id(&self) -> Option<u32> {
        self.control.id()
    }
}

/// The most symbolic links followed when writing a file, as Linux's `MAXSYMLINKS`.
pub const MAX_SYMLINKS: usize = 40;

/// How [`Environment::write_stream`] wrote a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteMethod {
    /// A temporary file was renamed over the target.
    Replaced,
    /// The target was overwritten in place, keeping its hard links.
    InPlace,
}

/// Options for [`Environment::write_stream`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WriteOptions {
    /// The directory for the copy of the original made before an in-place write. Without
    /// one, a file that must be written in place is not written.
    pub backup_dir: Option<EnvPath>,
}

/// What [`Environment::write_stream`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteReport {
    /// The file written: the target of any symbolic links.
    pub target: EnvPath,
    /// How it was written.
    pub method: WriteMethod,
    /// Whether the file did not exist before.
    pub created: bool,
    /// The number of bytes written.
    pub bytes: u64,
    /// The file's metadata after the write.
    pub stat: FileStat,
}

/// A place where files live and processes run: the local machine, and later SSH hosts and
/// containers.
pub trait Environment: Send + Sync + fmt::Debug {
    /// The identifier used in locations and the status line.
    fn id(&self) -> EnvId;

    /// Opens a regular file for reading as a stream of chunks. A directory fails with
    /// [`EnvErrorKind::IsADirectory`] and other kinds of file (FIFOs, sockets, devices) with
    /// [`EnvErrorKind::InvalidInput`], without being read.
    fn read_stream<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<ByteStream, EnvError>>;

    /// Returns a file's metadata, following symbolic links.
    fn stat<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<FileStat, EnvError>>;

    /// Lists a directory.
    fn read_dir<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<Vec<DirEntry>, EnvError>>;

    /// Creates a directory (not its parents).
    fn create_dir<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<(), EnvError>>;

    /// Renames a file or directory, replacing the target if it exists.
    fn rename<'a>(
        &'a self,
        from: &'a EnvPath,
        to: &'a EnvPath,
    ) -> BoxFuture<'a, Result<(), EnvError>>;

    /// Removes a file or directory.
    fn remove<'a>(
        &'a self,
        path: &'a EnvPath,
        kind: RemoveKind,
    ) -> BoxFuture<'a, Result<(), EnvError>>;

    /// Writes a file from a stream of chunks, safely (design §5.6, AGENTS §11).
    ///
    /// Symbolic links are followed (at most [`MAX_SYMLINKS`] of them) so that the link is
    /// kept and its target written. Normally the data goes to a new temporary file in the
    /// target's directory, which is synced, given the original's permissions (and owner
    /// where permitted), and renamed over the target; the directory is synced afterwards.
    /// A file with more than one hard link, or in a directory that cannot be written, is
    /// written in place instead, after a copy of the original is made in
    /// [`WriteOptions::backup_dir`]; if that write fails, the original is restored from the
    /// copy, which is kept and named in the error. A failure at any step, and cancellation,
    /// leave the target as it was and remove the temporary file.
    fn write_stream<'a>(
        &'a self,
        path: &'a EnvPath,
        data: ByteStream,
        options: &'a WriteOptions,
    ) -> BoxFuture<'a, Result<WriteReport, EnvError>>;

    /// Resolves symbolic links and relative components.
    fn canonicalize<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<EnvPath, EnvError>>;

    /// Starts a process from an argument vector, never through a shell.
    fn spawn<'a>(&'a self, command: &'a CommandSpec) -> BoxFuture<'a, Result<Child, EnvError>>;

    /// Connects a remote environment if it is not connected, and describes it. Remote
    /// environments also connect on their first operation; the local machine is always
    /// connected and reports nothing. A remote environment reports every failure of this call
    /// to its status sink as [`EnvState::Failed`], also one that does not try because it waits
    /// before trying again, so that whoever waits for the connection hears the outcome.
    fn connect(&self) -> BoxFuture<'_, Result<EnvInfo, EnvError>> {
        Box::pin(async { Ok(EnvInfo::default()) })
    }

    /// Closes a remote environment's connection; its next operation connects again. Running
    /// processes lose their connection.
    fn disconnect(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    /// How long a remote environment has been connected without being used and without a
    /// running process, at `now`; `None` while it is in use or not connected, and always for
    /// the local machine.
    fn idle_for(&self, now: Instant) -> Option<Duration> {
        let _ = now;
        None
    }

    /// The local command that runs `command` in this environment with guru's terminal (design
    /// §7.6, §10.3): the command itself on the local machine, `ssh -t` over the connection for
    /// an SSH host, `podman exec -it` for a container.
    ///
    /// # Errors
    ///
    /// Returns an error if the environment is not connected or the command cannot be passed
    /// on (an argument that is not UTF-8).
    fn terminal_command(&self, command: &CommandSpec) -> Result<CommandSpec, EnvError> {
        Ok(command.clone())
    }
}

/// The facade through which the rest of guru uses an environment.
///
/// It holds the boundary checks (contracts for programming errors) and helpers such as
/// [`EnvHandle::read_to_end`]. Cloning is cheap.
#[derive(Debug, Clone)]
pub struct EnvHandle {
    env: Arc<dyn Environment>,
}

/// Checks a read limit at the facade boundary.
#[requires(limit > 0, "a read limit is at least one byte")]
fn check_read_limit(limit: usize) {
    let _ = limit;
}

/// Checks a process description at the facade boundary.
#[requires(!command.program().is_empty(), "a process has a program to run")]
fn check_command(command: &CommandSpec) {
    let _ = command;
}

/// Checks the result of a bounded read.
#[ensures(ret.as_ref().is_ok_and(|data| data.len() <= limit) || ret.is_err(), "a bounded read returns at most `limit` bytes")]
fn checked_read(result: Result<Vec<u8>, EnvError>, limit: usize) -> Result<Vec<u8>, EnvError> {
    result
}

/// Checks the result of a write.
#[ensures(
    ret.as_ref().is_err() || ret.as_ref().is_ok_and(|r| r.stat.kind == FileKind::File),
    "a written file is a regular file"
)]
fn checked_write(result: Result<WriteReport, EnvError>) -> Result<WriteReport, EnvError> {
    result
}

impl EnvHandle {
    /// Wraps an environment.
    #[must_use]
    pub fn new(env: Arc<dyn Environment>) -> Self {
        Self { env }
    }

    /// Returns the environment's id.
    #[must_use]
    pub fn id(&self) -> EnvId {
        self.env.id()
    }

    /// Opens a regular file as a stream of chunks.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the file cannot be opened, of kind
    /// [`EnvErrorKind::IsADirectory`] for a directory and [`EnvErrorKind::InvalidInput`] for
    /// other kinds of file that are not regular files.
    pub async fn read_stream(&self, path: &EnvPath) -> Result<ByteStream, EnvError> {
        self.env.read_stream(path).await
    }

    /// Reads a whole file of at most `limit` bytes, for small files such as configuration.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the file cannot be read, or one of kind
    /// [`EnvErrorKind::TooLarge`] if it is larger than `limit`. In release builds, where the
    /// contract below is not checked, a zero `limit` returns an error of kind
    /// [`EnvErrorKind::InvalidInput`].
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if `limit` is zero (contract violation).
    pub async fn read_to_end(&self, path: &EnvPath, limit: usize) -> Result<Vec<u8>, EnvError> {
        check_read_limit(limit);
        if limit == 0 {
            violation::report(
                "EnvHandle::read_to_end",
                "a read limit is at least one byte",
            );
            return Err(EnvError::new(
                EnvOp::Read,
                Some(path),
                EnvErrorKind::InvalidInput,
                "the read limit is zero",
            ));
        }
        let result = async {
            let mut stream = self.env.read_stream(path).await?;
            let mut data = Vec::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                // `data` never exceeds `limit`, so the room left cannot underflow, and unlike
                // `data.len() + chunk.len()` the comparison cannot overflow.
                if chunk.len() > limit.saturating_sub(data.len()) {
                    return Err(EnvError::new(
                        EnvOp::Read,
                        Some(path),
                        EnvErrorKind::TooLarge,
                        &format!("file is larger than {limit} bytes"),
                    ));
                }
                data.extend_from_slice(&chunk);
            }
            Ok(data)
        }
        .await;
        checked_read(result, limit)
    }

    /// Returns a file's metadata.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the file cannot be inspected.
    pub async fn stat(&self, path: &EnvPath) -> Result<FileStat, EnvError> {
        self.env.stat(path).await
    }

    /// Lists a directory.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the directory cannot be listed.
    pub async fn read_dir(&self, path: &EnvPath) -> Result<Vec<DirEntry>, EnvError> {
        self.env.read_dir(path).await
    }

    /// Creates a directory.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the directory cannot be created.
    pub async fn create_dir(&self, path: &EnvPath) -> Result<(), EnvError> {
        self.env.create_dir(path).await
    }

    /// Writes a file safely from a stream of chunks, as [`Environment::write_stream`]
    /// describes.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the file cannot be written; the target is then unchanged, and
    /// [`EnvError::backup`] names any copy of the original that was kept.
    pub async fn write_stream(
        &self,
        path: &EnvPath,
        data: ByteStream,
        options: &WriteOptions,
    ) -> Result<WriteReport, EnvError> {
        checked_write(self.env.write_stream(path, data, options).await)
    }

    /// Writes a whole file from one piece of data; see [`EnvHandle::write_stream`].
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the file cannot be written.
    pub async fn write_bytes(
        &self,
        path: &EnvPath,
        data: Bytes,
        options: &WriteOptions,
    ) -> Result<WriteReport, EnvError> {
        let stream = futures::stream::once(async move { Ok(data) }).boxed();
        self.write_stream(path, stream, options).await
    }

    /// Renames a file or directory.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the rename fails.
    pub async fn rename(&self, from: &EnvPath, to: &EnvPath) -> Result<(), EnvError> {
        self.env.rename(from, to).await
    }

    /// Removes a file or directory.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the removal fails.
    pub async fn remove(&self, path: &EnvPath, kind: RemoveKind) -> Result<(), EnvError> {
        self.env.remove(path, kind).await
    }

    /// Resolves symbolic links and relative components.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the path cannot be resolved.
    pub async fn canonicalize(&self, path: &EnvPath) -> Result<EnvPath, EnvError> {
        self.env.canonicalize(path).await
    }

    /// Starts a process.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the process cannot be started. In release builds, where the
    /// contract below is not checked, a command with no program returns an error of kind
    /// [`EnvErrorKind::InvalidInput`].
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if the command has no program (contract violation).
    pub async fn spawn(&self, command: &CommandSpec) -> Result<Child, EnvError> {
        check_command(command);
        if command.program().is_empty() {
            violation::report("EnvHandle::spawn", "a process has a program to run");
            return Err(EnvError::new(
                EnvOp::Spawn,
                None,
                EnvErrorKind::InvalidInput,
                "the command has no program",
            ));
        }
        self.env.spawn(command).await
    }

    /// Connects a remote environment if it is not connected, and describes it.
    ///
    /// # Errors
    ///
    /// Returns an error of kind [`EnvErrorKind::Disconnected`] or another kind if connecting
    /// fails.
    pub async fn connect(&self) -> Result<EnvInfo, EnvError> {
        self.env.connect().await
    }

    /// Closes a remote environment's connection.
    pub async fn disconnect(&self) {
        self.env.disconnect().await;
    }

    /// How long a remote environment has been idle; see [`Environment::idle_for`].
    #[must_use]
    pub fn idle_for(&self, now: Instant) -> Option<Duration> {
        self.env.idle_for(now)
    }

    /// The local command that runs `command` with guru's terminal in this environment; see
    /// [`Environment::terminal_command`].
    ///
    /// # Errors
    ///
    /// Returns an error if the command cannot run there with the terminal. In release builds,
    /// where the contract below is not checked, a command with no program returns an error of
    /// kind [`EnvErrorKind::InvalidInput`].
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if the command has no program (contract violation).
    pub fn terminal_command(&self, command: &CommandSpec) -> Result<CommandSpec, EnvError> {
        check_command(command);
        if command.program().is_empty() {
            violation::report(
                "EnvHandle::terminal_command",
                "a process has a program to run",
            );
            return Err(EnvError::new(
                EnvOp::Spawn,
                None,
                EnvErrorKind::InvalidInput,
                "the command has no program",
            ));
        }
        self.env.terminal_command(command)
    }
}

/// Finds the environment for an id; implemented by the application's registry.
pub trait EnvResolver: Send + Sync + fmt::Debug {
    /// Returns the environment, if it exists.
    fn resolve(&self, id: EnvId) -> Option<EnvHandle>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_name_the_operation_and_path() -> Result<(), PathError> {
        let path = EnvPath::new("/etc/shadow")?;
        let err = EnvError::io(
            EnvOp::Read,
            Some(&path),
            io::Error::from(io::ErrorKind::PermissionDenied),
        );
        assert_eq!(err.kind(), EnvErrorKind::PermissionDenied);
        assert!(
            err.to_string()
                .starts_with("could not read \"/etc/shadow\": ")
        );
        Ok(())
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "a process has a program to run")]
    fn spawning_nothing_violates_the_contract() {
        check_command(&CommandSpec::new(""));
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "a process has a program to run")]
    fn giving_the_terminal_nothing_violates_the_contract() {
        let env = EnvHandle::new(std::sync::Arc::new(LocalEnv::new()));
        let _ = env.terminal_command(&CommandSpec::new(""));
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "a read limit is at least one byte")]
    fn a_zero_read_limit_violates_the_contract() {
        check_read_limit(0);
    }
}
