//! SSH hosts as an [`Environment`] (design §10.3, D12, plan M7.2).
//!
//! guru runs the system `ssh` as a multiplexing master itself, so that the user's
//! `~/.ssh/config` (aliases, `ProxyJump`, identities, agents) applies and interactive
//! authentication can go through guru's askpass helper (design Q1): the `openssh` crate's own
//! launcher always passes `BatchMode=yes`. Host keys are checked strictly
//! (`StrictHostKeyChecking=yes`, never weakened): an unknown or changed key fails with a message
//! that says how to verify the host with `ssh`. Once the master runs, the `openssh` crate
//! attaches to its control socket with its native multiplexing client, and files go over SFTP
//! in the same connection.
//!
//! - **Files:** SFTP reads, `stat`, directory listings, creation, removal, and path
//!   resolution. Writes go to a temporary file in the target's directory that replaces the
//!   target with the POSIX rename extension; a file with more than one hard link (counted with
//!   `ls -lnd`, which SFTP cannot) is written in place after a backup copy, as locally. Remote
//!   paths must be UTF-8 (design §10.1).
//! - **Processes:** started through the POSIX wrapper (`env::posix`), each argument escaped by
//!   the `openssh` crate for the remote shell; never `raw_arg` with untrusted text. Stopping a
//!   process kills it by its remote process id and closes its channel.
//! - **Connections:** made on the first operation, or on [`Environment::connect`]. A lost
//!   connection is reported as [`EnvState::Disconnected`], and the next operation reconnects,
//!   waiting longer after each failure (from one second up to a minute); buffers keep their
//!   text meanwhile. Each change of state goes to the [`StatusSink`].

use std::ffi::OsString;
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};
use openssh::Session;
use openssh_sftp_client::error::SftpErrorKind;
use openssh_sftp_client::metadata::{MetaData, Permissions};
use openssh_sftp_client::{Sftp, SftpOptions};
use tokio::io::AsyncReadExt;

use super::posix;
use super::{
    ByteStream, Child, ChildControl, CommandSpec, DirEntry, EnvError, EnvErrorKind, EnvId, EnvInfo,
    EnvOp, EnvPath, EnvState, Environment, FileKind, FileStat, MAX_SYMLINKS, ProcessStatus,
    RemoveKind, StatusSink, StdioSpec, WriteMethod, WriteOptions, WriteReport,
};
use crate::core::location::SshHost;

/// The most bytes asked for in one SFTP read.
const READ_CHUNK: u32 = 64 * 1024;

/// The first wait before reconnecting after a failure; it doubles up to [`MAX_BACKOFF`].
const FIRST_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// How long the master connection lives without clients after guru is gone: it ends soon
/// after guru exits or crashes, and guru keeps an SFTP channel open while it runs.
const CONTROL_PERSIST: &str = "60";

/// The longest control socket path: macOS allows 104 bytes for a socket's path, and `ssh`
/// adds a random suffix of 17 bytes while it creates the socket.
pub const MAX_CONTROL_PATH: usize = 104 - 18;

/// Relays prompts from `ssh` to the user while a connection is made (design Q1, G23).
pub trait Askpass: Send + Sync + fmt::Debug {
    /// Opens the window in which prompts for connecting `env` are accepted, and returns the
    /// variables to give that `ssh` process, which point `SSH_ASKPASS` at guru's helper and
    /// carry a token for this connection only. The window closes when the ticket is dropped.
    /// `None` if prompts cannot be relayed: `ssh` then runs with `BatchMode=yes`.
    fn begin(&self, env: &EnvId) -> Option<AskpassTicket>;
}

/// The variables of one connection's askpass window; dropping it closes the window.
pub struct AskpassTicket {
    vars: Vec<(OsString, OsString)>,
    _window: Box<dyn Send + Sync>,
}

impl AskpassTicket {
    /// Creates a ticket from its variables and the guard that closes its window when dropped.
    #[must_use]
    pub fn new(vars: Vec<(OsString, OsString)>, window: Box<dyn Send + Sync>) -> Self {
        Self {
            vars,
            _window: window,
        }
    }

    /// The variables to give `ssh`; they hold the connection's token.
    #[must_use]
    pub fn vars(&self) -> &[(OsString, OsString)] {
        &self.vars
    }
}

impl fmt::Debug for AskpassTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The token is a secret.
        f.debug_struct("AskpassTicket").finish_non_exhaustive()
    }
}

/// How guru connects to SSH hosts.
#[derive(Clone)]
pub struct SshOptions {
    /// The `ssh` program.
    pub program: PathBuf,
    /// An `ssh_config` file read instead of the user's (`ssh -F`); tests use one.
    pub config_file: Option<PathBuf>,
    /// A private directory (mode 0700) for control sockets and the masters' logs.
    pub control_dir: PathBuf,
    /// `ConnectTimeout`: how long the TCP connection may take.
    pub connect_timeout: Duration,
    /// How long connecting may take in all, including typing passwords.
    pub auth_timeout: Duration,
    /// Relays interactive prompts, if any.
    pub askpass: Option<Arc<dyn Askpass>>,
    /// Where changes of the connection are reported.
    pub status: Option<StatusSink>,
}

impl SshOptions {
    /// Options with the system `ssh` and control sockets in `control_dir`.
    #[must_use]
    pub fn new(control_dir: PathBuf) -> Self {
        Self {
            program: PathBuf::from("ssh"),
            config_file: None,
            control_dir,
            connect_timeout: Duration::from_secs(15),
            auth_timeout: Duration::from_secs(300),
            askpass: None,
            status: None,
        }
    }
}

impl fmt::Debug for SshOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshOptions")
            .field("program", &self.program)
            .field("config_file", &self.config_file)
            .field("control_dir", &self.control_dir)
            .field("askpass", &self.askpass.is_some())
            .finish_non_exhaustive()
    }
}

/// An open connection: the master's control socket, a session attached to it, and SFTP.
struct Connection {
    session: Arc<Session>,
    sftp: Sftp,
    info: EnvInfo,
    control: PathBuf,
    posix_rename: bool,
    fsync: bool,
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection")
            .field("control", &self.control)
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

/// The state of the connection, behind an async lock that connecting holds, so that
/// operations wait for one attempt instead of each making its own.
#[derive(Debug, Default)]
struct ConnState {
    current: Option<Arc<Connection>>,
    failures: u32,
    retry_at: Option<Instant>,
    last_error: Option<String>,
}

/// When the environment was last used and how many of its processes run, for the
/// registry's idle disconnect (design §10.1).
#[derive(Debug)]
struct Usage {
    last: Mutex<Instant>,
    children: AtomicUsize,
    connected: AtomicBool,
}

/// An SSH host.
#[derive(Debug)]
pub struct SshEnv {
    id: EnvId,
    host: SshHost,
    options: SshOptions,
    /// Shared with the file streams this environment hands out, which report a lost
    /// connection after the call that made them has returned (review M7 H-5).
    state: Arc<tokio::sync::Mutex<ConnState>>,
    usage: Arc<Usage>,
}

/// `ssh`'s process group while it starts a master (review M7 L-2): if the start is
/// abandoned, timed out or cancelled, the whole group is killed, with any `ProxyCommand` or
/// askpass helper it started; `kill_on_drop` would stop only `ssh` itself.
struct LaunchGroup(Option<rustix::process::Pid>);

impl Drop for LaunchGroup {
    fn drop(&mut self) {
        if let Some(group) = self.0.take() {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }
}

/// What reports a lost connection: the environment, and each stream it hands out.
#[derive(Clone)]
struct LossReport {
    id: EnvId,
    state: Arc<tokio::sync::Mutex<ConnState>>,
    usage: Arc<Usage>,
    status: Option<StatusSink>,
}

impl LossReport {
    /// `conn` broke: unless a newer connection replaced it, the next operation connects
    /// again, and the status line says so.
    async fn lost(&self, conn: &Arc<Connection>, reason: &str) {
        let mut state = self.state.lock().await;
        if state.current.as_ref().is_some_and(|c| Arc::ptr_eq(c, conn)) {
            state.current = None;
            self.usage.connected.store(false, Ordering::Release);
            tracing::warn!(env = %self.id, reason, "connection lost");
            if let Some(sink) = &self.status {
                sink(EnvState::Disconnected {
                    reason: reason.to_owned(),
                });
            }
        }
    }

    /// Maps an SFTP error, noting a lost connection.
    async fn fail(
        &self,
        conn: &Arc<Connection>,
        op: EnvOp,
        path: Option<&EnvPath>,
        error: &openssh_sftp_client::Error,
    ) -> EnvError {
        let (error, lost) = sftp_error(op, path, error);
        if lost {
            self.lost(conn, "the connection was lost").await;
        }
        error
    }
}

/// Numbers temporary and backup files.
static UNIQUE: AtomicU64 = AtomicU64::new(0);

fn unique_suffix() -> String {
    format!(
        "{}.{}",
        std::process::id(),
        UNIQUE.fetch_add(1, Ordering::Relaxed)
    )
}

/// A path as SFTP and remote commands take it: UTF-8 only (design §10.1).
fn remote_path(op: EnvOp, path: &EnvPath) -> Result<&str, EnvError> {
    std::str::from_utf8(path.as_bytes()).map_err(|_| {
        EnvError::new(
            op,
            Some(path),
            EnvErrorKind::InvalidInput,
            "remote paths must be UTF-8",
        )
    })
}

/// A path that SFTP returned, which must be absolute and UTF-8.
fn env_path(op: EnvOp, path: &Path) -> Result<EnvPath, EnvError> {
    let bytes = path.as_os_str().as_bytes();
    if std::str::from_utf8(bytes).is_err() {
        return Err(EnvError::new(
            op,
            None,
            EnvErrorKind::InvalidInput,
            "the host returned a path that is not UTF-8",
        ));
    }
    EnvPath::new(bytes)
        .map_err(|e| EnvError::new(op, None, EnvErrorKind::InvalidInput, &e.to_string()))
}

/// An SFTP failure: the error to return, and whether the connection is lost.
fn sftp_error(
    op: EnvOp,
    path: Option<&EnvPath>,
    error: &openssh_sftp_client::Error,
) -> (EnvError, bool) {
    use openssh_sftp_client::Error as E;
    let (kind, lost) = match error {
        E::SftpError(SftpErrorKind::NoSuchFile, _) => (EnvErrorKind::NotFound, false),
        E::SftpError(SftpErrorKind::PermDenied, _) => (EnvErrorKind::PermissionDenied, false),
        E::SftpError(_, _) | E::UnsupportedExtension(_) => (EnvErrorKind::Other, false),
        _ => (EnvErrorKind::Disconnected, true),
    };
    (EnvError::new(op, path, kind, &error.to_string()), lost)
}

/// The kind of file SFTP metadata describes.
fn kind_of(meta: &MetaData) -> FileKind {
    match meta.file_type() {
        Some(t) if t.is_file() => FileKind::File,
        Some(t) if t.is_dir() => FileKind::Directory,
        Some(t) if t.is_symlink() => FileKind::Symlink,
        _ => FileKind::Other,
    }
}

fn mode_of(meta: &MetaData) -> u32 {
    meta.permissions().map_or(0o644, |p| p.as_raw().bits())
}

/// Returns `true` when `actual` preserves the owner, group, and permission bits of `expected`.
fn sftp_attrs_match(expected: &MetaData, actual: &MetaData) -> bool {
    expected.uid().is_none_or(|uid| actual.uid() == Some(uid))
        && expected.gid().is_none_or(|gid| actual.gid() == Some(gid))
        && (mode_of(expected) & 0o7777) == (mode_of(actual) & 0o7777)
}

/// File metadata from SFTP. Without `access(2)` on the host, 'readonly' follows the
/// permission bits alone.
fn stat_of(meta: &MetaData) -> FileStat {
    let mode = mode_of(meta);
    FileStat {
        kind: kind_of(meta),
        size: meta.len().unwrap_or(0),
        modified: meta.modified().map(|t| t.as_system_time()),
        mode,
        read_only: mode & 0o222 == 0,
    }
}

/// The last line of the master's log, which says why it failed, with advice for host keys.
fn failure_message(log: &str, host: &SshHost) -> String {
    let last = log
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("ssh failed")
        .to_owned();
    let host_key = log.contains("Host key verification failed")
        || log.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
        || log.contains("host key is known")
        || log.contains("No matching host key");
    if host_key {
        format!(
            "{last}; the host key of {} is not known or has changed: verify it by connecting \
             once with `ssh {}` in a terminal",
            host.host(),
            host.destination()
        )
    } else {
        last
    }
}

impl SshEnv {
    /// Creates the environment for `host`; it connects on its first operation.
    #[must_use]
    pub fn new(host: SshHost, options: SshOptions) -> Self {
        Self {
            id: EnvId::Ssh(host.clone()),
            host,
            options,
            state: Arc::new(tokio::sync::Mutex::new(ConnState::default())),
            usage: Arc::new(Usage {
                last: Mutex::new(Instant::now()),
                children: AtomicUsize::new(0),
                connected: AtomicBool::new(false),
            }),
        }
    }

    fn report(&self, state: EnvState) {
        if let Some(sink) = &self.options.status {
            sink(state);
        }
    }

    fn touch(&self) {
        *self
            .usage
            .last
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    /// The name of this host's control socket and log: a hash of its id, short enough for
    /// the socket-path limit.
    fn control_paths(&self) -> (PathBuf, PathBuf) {
        let hash = blake3::hash(self.id.to_string().as_bytes()).to_hex();
        let short = hash.get(..16).unwrap_or_default();
        (
            self.options.control_dir.join(format!("c-{short}")),
            self.options.control_dir.join(format!("l-{short}")),
        )
    }

    /// The options every `ssh` command guru runs for this host shares.
    fn common_args(&self, cmd: &mut Vec<OsString>) {
        if let Some(config) = &self.options.config_file {
            cmd.push("-F".into());
            cmd.push(config.into());
        }
        if let Some(port) = self.host.port() {
            cmd.push("-p".into());
            cmd.push(port.to_string().into());
        }
        if let Some(user) = self.host.user() {
            cmd.push("-l".into());
            cmd.push(user.into());
        }
    }

    /// The open connection, connecting first if there is none.
    async fn connection(&self) -> Result<Arc<Connection>, EnvError> {
        self.connection_or_wait(false).await
    }

    /// The open connection, connecting first if there is none. While the environment waits
    /// before trying again, it fails at once; with `report_wait`, for one who asked to connect
    /// and waits for the outcome, that failure is reported as [`EnvState::Failed`] too.
    async fn connection_or_wait(&self, report_wait: bool) -> Result<Arc<Connection>, EnvError> {
        self.touch();
        let mut state = self.state.lock().await;
        if let Some(conn) = &state.current {
            return Ok(Arc::clone(conn));
        }
        let now = Instant::now();
        if let Some(at) = state.retry_at.filter(|at| now < *at) {
            let wait = at.saturating_duration_since(now).as_secs().max(1);
            let message = format!(
                "{}; trying again in {wait} s (:Remote reconnect tries now)",
                state.last_error.as_deref().unwrap_or("not connected")
            );
            if report_wait {
                self.report(EnvState::Failed {
                    message: message.clone(),
                });
            }
            return Err(EnvError::new(
                EnvOp::Connect,
                None,
                EnvErrorKind::Disconnected,
                &message,
            ));
        }
        self.report(EnvState::Connecting);
        match self.open().await {
            Ok(conn) => {
                let conn = Arc::new(conn);
                state.failures = 0;
                state.retry_at = None;
                state.last_error = None;
                state.current = Some(Arc::clone(&conn));
                self.usage.connected.store(true, Ordering::Release);
                tracing::info!(env = %self.id, "connected");
                self.report(EnvState::Connected(conn.info.clone()));
                Ok(conn)
            }
            Err(message) => {
                state.failures = state.failures.saturating_add(1);
                let backoff = FIRST_BACKOFF
                    .saturating_mul(1 << state.failures.saturating_sub(1).min(6))
                    .min(MAX_BACKOFF);
                state.retry_at = Some(Instant::now() + backoff);
                state.last_error = Some(message.clone());
                tracing::warn!(env = %self.id, %message, "could not connect");
                self.report(EnvState::Failed {
                    message: message.clone(),
                });
                Err(EnvError::new(
                    EnvOp::Connect,
                    None,
                    EnvErrorKind::Disconnected,
                    &message,
                ))
            }
        }
    }

    /// Starts or reuses the master, attaches to it, and opens SFTP.
    async fn open(&self) -> Result<Connection, String> {
        let (control, log) = self.control_paths();
        if control.as_os_str().len() > MAX_CONTROL_PATH {
            return Err(format!(
                "the control socket path {} is too long",
                control.display()
            ));
        }
        let session = Session::resume_mux(
            control.clone().into_boxed_path(),
            Some(log.clone().into_boxed_path()),
        );
        let session = if session.check().await.is_ok() {
            // A master from before (an idle disconnect, or another guru) still runs.
            session
        } else {
            drop(session);
            let _ = tokio::fs::remove_file(&control).await;
            self.launch_master(&control, &log).await?;
            let session = Session::resume_mux(
                control.clone().into_boxed_path(),
                Some(log.into_boxed_path()),
            );
            session
                .check()
                .await
                .map_err(|e| format!("the connection did not start: {e}"))?;
            session
        };
        let session = Arc::new(session);
        let sftp = Sftp::from_clonable_session(Arc::clone(&session), SftpOptions::new())
            .await
            .map_err(|e| format!("SFTP did not start: {e}"))?;
        let home = sftp
            .fs()
            .canonicalize(".")
            .await
            .map_err(|e| format!("the home directory is not known: {e}"))?;
        let home = env_path(EnvOp::Connect, &home).map_err(|e| e.to_string())?;
        Ok(Connection {
            posix_rename: sftp.support_posix_rename(),
            fsync: sftp.support_fsync(),
            session,
            sftp,
            info: EnvInfo {
                home: Some(home.clone()),
                workdir: Some(home),
            },
            control,
        })
    }

    /// Runs `ssh -M -f -N`, which authenticates (asking through the askpass helper) and then
    /// stays in the background as the master.
    async fn launch_master(&self, control: &Path, log: &Path) -> Result<(), String> {
        let _ = tokio::fs::remove_file(log).await;
        let mut args: Vec<OsString> = vec![
            "-E".into(),
            log.into(),
            "-S".into(),
            control.into(),
            "-M".into(),
            "-f".into(),
            "-N".into(),
            "-o".into(),
            format!("ControlPersist={CONTROL_PERSIST}").into(),
            // Host keys are always checked (design §10.3); never weakened.
            "-o".into(),
            "StrictHostKeyChecking=yes".into(),
            "-o".into(),
            format!(
                "ConnectTimeout={}",
                self.options.connect_timeout.as_secs().max(1)
            )
            .into(),
            "-o".into(),
            "ServerAliveInterval=15".into(),
            "-o".into(),
            "ServerAliveCountMax=3".into(),
        ];
        self.common_args(&mut args);
        let ticket = self
            .options
            .askpass
            .as_ref()
            .and_then(|askpass| askpass.begin(&self.id));
        if ticket.is_none() {
            args.push("-o".into());
            args.push("BatchMode=yes".into());
        }
        // The name was checked when the location was parsed (G24); `--` keeps it from being
        // read as an option all the same.
        args.push("--".into());
        args.push(self.host.host().into());
        let mut cmd = tokio::process::Command::new(&self.options.program);
        cmd.args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        if let Some(ticket) = &ticket {
            cmd.envs(ticket.vars.iter().map(|(k, v)| (k, v)));
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("{} could not start: {e}", self.options.program.display()))?;
        let mut group = LaunchGroup(
            child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .and_then(rustix::process::Pid::from_raw),
        );
        let mut stderr = child.stderr.take();
        let status = tokio::time::timeout(self.options.auth_timeout, child.wait()).await;
        if matches!(status, Ok(Ok(_))) {
            // `ssh` ended: the master it left in the background is in its group, on purpose.
            group.0 = None;
        }
        drop(group);
        drop(ticket);
        let mut early = String::new();
        if let Some(stderr) = stderr.as_mut() {
            // Errors before `-E` applies, such as a bad option, go to standard error.
            let _ = tokio::time::timeout(
                Duration::from_millis(200),
                stderr.take(64 * 1024).read_to_string(&mut early),
            )
            .await;
        }
        match status {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(_)) => {
                let logged = tokio::fs::read(log).await.unwrap_or_default();
                let text = format!("{early}\n{}", String::from_utf8_lossy(&logged));
                Err(failure_message(&text, &self.host))
            }
            Ok(Err(e)) => Err(format!("ssh failed: {e}")),
            Err(_) => Err("connecting took too long".to_owned()),
        }
    }

    /// The connection was lost during an operation: it is dropped and reported, and the next
    /// operation reconnects.
    async fn lost(&self, conn: &Arc<Connection>, reason: &str) {
        self.loss_report().lost(conn, reason).await;
    }

    /// What reports a lost connection, for a stream that outlives the call making it.
    fn loss_report(&self) -> LossReport {
        LossReport {
            id: self.id.clone(),
            state: Arc::clone(&self.state),
            usage: Arc::clone(&self.usage),
            status: self.options.status.clone(),
        }
    }

    /// Maps an SFTP error, noting a lost connection.
    async fn fail(
        &self,
        conn: &Arc<Connection>,
        op: EnvOp,
        path: Option<&EnvPath>,
        error: &openssh_sftp_client::Error,
    ) -> EnvError {
        self.loss_report().fail(conn, op, path, error).await
    }

    /// An SFTP result, its error mapped and a lost connection noted.
    async fn sftp<T>(
        &self,
        conn: &Arc<Connection>,
        op: EnvOp,
        path: Option<&EnvPath>,
        result: Result<T, openssh_sftp_client::Error>,
    ) -> Result<T, EnvError> {
        match result {
            Ok(value) => Ok(value),
            Err(e) => Err(self.fail(conn, op, path, &e).await),
        }
    }

    /// Ends the master: `ssh -O exit` over its control socket.
    async fn stop_master(&self, control: &Path) {
        let mut args: Vec<OsString> = vec!["-S".into(), control.into(), "-O".into(), "exit".into()];
        self.common_args(&mut args);
        args.push("--".into());
        args.push(self.host.host().into());
        let run = tokio::process::Command::new(&self.options.program)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .status();
        let _ = tokio::time::timeout(Duration::from_secs(5), run).await;
    }

    async fn metadata(
        &self,
        conn: &Arc<Connection>,
        op: EnvOp,
        path: &EnvPath,
        follow: bool,
    ) -> Result<MetaData, EnvError> {
        let remote = remote_path(op, path)?;
        let mut fs = conn.sftp.fs();
        let result = if follow {
            fs.metadata(remote).await
        } else {
            fs.symlink_metadata(remote).await
        };
        match result {
            Ok(meta) => Ok(meta),
            Err(e) => Err(self.fail(conn, op, Some(path), &e).await),
        }
    }

    /// Follows the symbolic links from `path` to the file a write replaces (at most
    /// [`MAX_SYMLINKS`]), as the local write does.
    async fn resolve_links(
        &self,
        conn: &Arc<Connection>,
        path: &EnvPath,
    ) -> Result<EnvPath, EnvError> {
        let mut current = path.clone();
        for _ in 0..=MAX_SYMLINKS {
            let meta = match self.metadata(conn, EnvOp::Write, &current, false).await {
                Ok(meta) => meta,
                Err(e) if e.kind() == EnvErrorKind::NotFound => return Ok(current),
                Err(e) => return Err(e),
            };
            if kind_of(&meta) != FileKind::Symlink {
                return Ok(current);
            }
            let remote = remote_path(EnvOp::Write, &current)?;
            let target = match conn.sftp.fs().read_link(remote).await {
                Ok(target) => target,
                Err(e) => return Err(self.fail(conn, EnvOp::Write, Some(&current), &e).await),
            };
            let bytes = target.as_os_str().as_bytes();
            current = if bytes.starts_with(b"/") {
                EnvPath::new(bytes)
            } else {
                current
                    .parent()
                    .unwrap_or_else(|| current.clone())
                    .join(bytes)
            }
            .map_err(|e| {
                EnvError::new(
                    EnvOp::Write,
                    Some(path),
                    EnvErrorKind::InvalidInput,
                    &e.to_string(),
                )
            })?;
        }
        Err(EnvError::new(
            EnvOp::Write,
            Some(path),
            EnvErrorKind::SymlinkLoop,
            "too many levels of symbolic links",
        ))
    }

    /// The number of hard links of a file, from `ls -lnd` (SFTP does not report it); 1 if it
    /// cannot be told.
    async fn link_count(&self, path: &EnvPath) -> u64 {
        let Ok(remote) = remote_path(EnvOp::Write, path) else {
            return 1;
        };
        let spec = CommandSpec::new("ls")
            .args(["-lnd", "--", remote])
            .stdout(StdioSpec::Piped);
        let Ok(mut child) = self.spawn_process(&spec).await else {
            return 1;
        };
        let mut out = String::new();
        if let Some(stdout) = child.take_stdout() {
            let _ = stdout.take(4096).read_to_string(&mut out).await;
        }
        let _ = child.wait().await;
        out.split_whitespace()
            .nth(1)
            .and_then(|n| n.parse().ok())
            .unwrap_or(1)
    }

    /// Writes a file as [`Environment::write_stream`] describes.
    async fn write(
        &self,
        path: &EnvPath,
        data: ByteStream,
        options: &WriteOptions,
    ) -> Result<WriteReport, EnvError> {
        let conn = self.connection().await?;
        let target = self.resolve_links(&conn, path).await?;
        let existing = match self.metadata(&conn, EnvOp::Write, &target, true).await {
            Ok(meta) => Some(meta),
            Err(e) if e.kind() == EnvErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        match existing.as_ref().map(kind_of) {
            Some(FileKind::Directory) => {
                return Err(EnvError::new(
                    EnvOp::Write,
                    Some(&target),
                    EnvErrorKind::IsADirectory,
                    "it is a directory",
                ));
            }
            Some(FileKind::File) | None => {}
            Some(_) => {
                return Err(EnvError::new(
                    EnvOp::Write,
                    Some(&target),
                    EnvErrorKind::InvalidInput,
                    "not a regular file",
                ));
            }
        }
        let hard_linked = existing.is_some() && self.link_count(&target).await > 1;
        let (method, bytes) = if hard_linked || !conn.posix_rename {
            let existing = existing.as_ref();
            let bytes = self
                .write_in_place(&conn, &target, existing, data, options)
                .await?;
            (WriteMethod::InPlace, bytes)
        } else {
            match self.replace(&conn, &target, existing.as_ref(), data).await {
                Ok(bytes) => (WriteMethod::Replaced, bytes),
                Err(Replace::Failed(e)) => return Err(e),
                Err(Replace::WriteInPlace(data)) => {
                    let bytes = self
                        .write_in_place(&conn, &target, existing.as_ref(), data, options)
                        .await?;
                    (WriteMethod::InPlace, bytes)
                }
            }
        };
        let meta = self.metadata(&conn, EnvOp::Write, &target, true).await?;
        Ok(WriteReport {
            target,
            method,
            created: existing.is_none(),
            bytes,
            stat: stat_of(&meta),
        })
    }

    /// Writes to a new temporary file in the target's directory and renames it over the
    /// target.
    async fn replace(
        &self,
        conn: &Arc<Connection>,
        target: &EnvPath,
        existing: Option<&MetaData>,
        mut data: ByteStream,
    ) -> Result<u64, Replace> {
        let dir = target.parent().unwrap_or_else(|| target.clone());
        let name = String::from_utf8_lossy(target.file_name().unwrap_or_default()).into_owned();
        let temp = dir
            .join(fitted_name(".", &name, &format!(".guru-{}.tmp", unique_suffix())).as_bytes())
            .map_err(|e| {
                Replace::Failed(EnvError::new(
                    EnvOp::Write,
                    Some(target),
                    EnvErrorKind::InvalidInput,
                    &e.to_string(),
                ))
            })?;
        let temp_remote = remote_path(EnvOp::Write, &temp)
            .map_err(Replace::Failed)?
            .to_owned();
        let mut file = match conn
            .sftp
            .options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&temp_remote)
            .await
        {
            Ok(file) => file,
            Err(e) => {
                let error = self.fail(conn, EnvOp::Write, Some(target), &e).await;
                // A directory the user cannot write: an existing file is written in place.
                if error.kind() == EnvErrorKind::PermissionDenied && existing.is_some() {
                    return Err(Replace::WriteInPlace(data));
                }
                return Err(Replace::Failed(error));
            }
        };
        let mut guard = TempGuard::new(Arc::clone(conn), temp_remote.clone());
        if let Some(meta) = existing {
            // Private until the original's mode is copied at the end.
            let _ = file.set_permissions(Permissions::from(0o600)).await;
            // Probe whether the temporary file can take the original's owner, group, and
            // mode before consuming the stream.
            if let (Some(uid), Some(gid)) = (meta.uid(), meta.gid()) {
                let mut builder = openssh_sftp_client::metadata::MetaDataBuilder::new();
                builder.id((uid, gid));
                let _ = file.set_metadata(builder.create()).await;
            }
            let orig_mode = u16::try_from(mode_of(meta) & 0o7777).unwrap_or(0o644);
            let _ = file.set_permissions(Permissions::from(orig_mode)).await;
            let probed = self
                .sftp(conn, EnvOp::Write, Some(target), file.metadata().await)
                .await
                .map_err(Replace::Failed)?;
            let _ = file.set_permissions(Permissions::from(0o600)).await;
            if !sftp_attrs_match(meta, &probed) {
                let _ = file.close().await;
                let _ = conn.sftp.fs().remove_file(&temp_remote).await;
                guard.disarm();
                return Err(Replace::WriteInPlace(data));
            }
        }
        let mut bytes = 0u64;
        while let Some(chunk) = data.next().await {
            let chunk = chunk.map_err(Replace::Failed)?;
            if let Err(e) = file.write_all(&chunk).await {
                return Err(Replace::Failed(
                    self.fail(conn, EnvOp::Write, Some(target), &e).await,
                ));
            }
            bytes = bytes.saturating_add(chunk.len() as u64);
        }
        let write = (EnvOp::Write, Some(target));
        if conn.fsync {
            let synced = file.sync_all().await;
            self.sftp(conn, write.0, write.1, synced)
                .await
                .map_err(Replace::Failed)?;
        }
        if let Some(meta) = existing {
            let mode = u16::try_from(mode_of(meta) & 0o7777).unwrap_or(0o644);
            let set = file.set_permissions(Permissions::from(mode)).await;
            self.sftp(conn, write.0, write.1, set)
                .await
                .map_err(Replace::Failed)?;
        }
        let closed = file.close().await;
        self.sftp(conn, write.0, write.1, closed)
            .await
            .map_err(Replace::Failed)?;
        let target_remote = remote_path(EnvOp::Write, target).map_err(Replace::Failed)?;
        if let Err(e) = conn.sftp.fs().rename(&temp_remote, target_remote).await {
            return Err(Replace::Failed(
                self.fail(conn, EnvOp::Write, Some(target), &e).await,
            ));
        }
        guard.disarm();
        Ok(bytes)
    }

    /// Overwrites the target in place, after copying it to the backup directory; a failure
    /// copies the original back and keeps the backup.
    async fn write_in_place(
        &self,
        conn: &Arc<Connection>,
        target: &EnvPath,
        existing: Option<&MetaData>,
        mut data: ByteStream,
        options: &WriteOptions,
    ) -> Result<u64, EnvError> {
        let Some(backup_dir) = &options.backup_dir else {
            return Err(EnvError::new(
                EnvOp::Write,
                Some(target),
                EnvErrorKind::PermissionDenied,
                "it must be written in place and there is no backup directory",
            ));
        };
        let target_remote = remote_path(EnvOp::Write, target)?.to_owned();
        let backup = if existing.is_some() {
            let first = self
                .backup_copy(conn, target, &target_remote, backup_dir)
                .await;
            // A folder the user cannot write (the reason the file is written in place): the
            // copy goes to the remote home instead (review M7 H-4).
            let backup = match (first, conn.info.home.as_ref()) {
                (Err(e), Some(home))
                    if e.kind() == EnvErrorKind::PermissionDenied && home != backup_dir =>
                {
                    self.backup_copy(conn, target, &target_remote, home).await
                }
                (result, _) => result,
            }
            .map_err(|e| {
                EnvError::new(
                    EnvOp::Write,
                    Some(target),
                    e.kind(),
                    &format!("the backup failed: {e}"),
                )
            })?;
            Some(backup)
        } else {
            None
        };
        let mut guard = InPlaceGuard::new(
            Arc::clone(conn),
            target_remote.clone(),
            backup
                .as_ref()
                .and_then(|b| remote_path(EnvOp::Write, b).ok())
                .map(str::to_owned),
        );
        let result: Result<u64, EnvError> = async {
            let (op, at) = (EnvOp::Write, Some(target));
            let opened = conn
                .sftp
                .options()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&target_remote)
                .await;
            let mut file = self.sftp(conn, op, at, opened).await?;
            let mut bytes = 0u64;
            while let Some(chunk) = data.next().await {
                let chunk = chunk?;
                let written = file.write_all(&chunk).await;
                self.sftp(conn, op, at, written).await?;
                bytes = bytes.saturating_add(chunk.len() as u64);
            }
            if conn.fsync {
                let synced = file.sync_all().await;
                self.sftp(conn, op, at, synced).await?;
            }
            let closed = file.close().await;
            self.sftp(conn, op, at, closed).await?;
            Ok(bytes)
        }
        .await;
        match (result, backup) {
            (Ok(bytes), backup) => {
                guard.disarm();
                if let Some(backup) = backup
                    && let Ok(remote) = remote_path(EnvOp::Write, &backup)
                {
                    let _ = conn.sftp.fs().remove_file(remote).await;
                }
                Ok(bytes)
            }
            (Err(error), Some(backup)) => {
                guard.disarm();
                let restored = match remote_path(EnvOp::Write, &backup) {
                    Ok(remote) => self
                        .copy_file(conn, remote, &target_remote, false)
                        .await
                        .is_ok(),
                    Err(_) => false,
                };
                if !restored {
                    tracing::error!(target = %target, backup = %backup, "could not restore the original");
                }
                Err(error.with_backup(backup))
            }
            (Err(error), None) => Err(error),
        }
    }

    /// Copies `target` to a new file in `dir`, readable by its owner only, and returns its
    /// path.
    async fn backup_copy(
        &self,
        conn: &Arc<Connection>,
        target: &EnvPath,
        target_remote: &str,
        dir: &EnvPath,
    ) -> Result<EnvPath, EnvError> {
        let name = String::from_utf8_lossy(target.file_name().unwrap_or_default()).into_owned();
        let backup = dir
            .join(fitted_name("", &name, &format!(".{}.bak", unique_suffix())).as_bytes())
            .map_err(|e| {
                EnvError::new(
                    EnvOp::Write,
                    Some(target),
                    EnvErrorKind::InvalidInput,
                    &e.to_string(),
                )
            })?;
        self.copy_file(
            conn,
            target_remote,
            remote_path(EnvOp::Write, &backup)?,
            true,
        )
        .await?;
        Ok(backup)
    }

    /// Copies a remote file over SFTP; `new` refuses an existing destination and makes the
    /// copy readable by its owner only, before any of the text is in it: it is a copy of a
    /// file that may be private (review M7 H-4).
    async fn copy_file(
        &self,
        conn: &Arc<Connection>,
        from: &str,
        to: &str,
        new: bool,
    ) -> Result<(), EnvError> {
        let (read, write) = (EnvOp::Read, EnvOp::Write);
        let opened = conn.sftp.open(from).await;
        let mut source = self.sftp(conn, read, None, opened).await?;
        let mut options = conn.sftp.options();
        options.write(true);
        if new {
            options.create_new(true);
        } else {
            options.create(true).truncate(true);
        }
        let opened = options.open(to).await;
        let mut dest = self.sftp(conn, write, None, opened).await?;
        if new {
            let set = dest.set_permissions(Permissions::from(0o600)).await;
            if let Err(error) = self.sftp(conn, write, None, set).await {
                drop(dest);
                let _ = conn.sftp.fs().remove_file(to).await;
                return Err(error);
            }
        }
        loop {
            let chunk = source.read(READ_CHUNK, BytesMut::new()).await;
            let Some(chunk) = self.sftp(conn, read, None, chunk).await? else {
                break;
            };
            let written = dest.write_all(&chunk).await;
            self.sftp(conn, write, None, written).await?;
        }
        if conn.fsync {
            let synced = dest.sync_all().await;
            self.sftp(conn, write, None, synced).await?;
        }
        let closed = dest.close().await;
        self.sftp(conn, write, None, closed).await
    }

    /// Removes a directory and everything in it, over SFTP, without following links.
    fn remove_tree<'a>(
        &'a self,
        conn: &'a Arc<Connection>,
        path: &'a EnvPath,
    ) -> BoxFuture<'a, Result<(), EnvError>> {
        async move {
            let meta = self.metadata(conn, EnvOp::Remove, path, false).await?;
            let remote = remote_path(EnvOp::Remove, path)?;
            if kind_of(&meta) == FileKind::Directory {
                for entry in self.list(conn, path).await? {
                    let child = path.join(&entry.name).map_err(|e| {
                        EnvError::new(
                            EnvOp::Remove,
                            Some(path),
                            EnvErrorKind::InvalidInput,
                            &e.to_string(),
                        )
                    })?;
                    self.remove_tree(conn, &child).await?;
                }
                if let Err(e) = conn.sftp.fs().remove_dir(remote).await {
                    return Err(self.fail(conn, EnvOp::Remove, Some(path), &e).await);
                }
            } else if let Err(e) = conn.sftp.fs().remove_file(remote).await {
                return Err(self.fail(conn, EnvOp::Remove, Some(path), &e).await);
            }
            Ok(())
        }
        .boxed()
    }

    /// Lists a directory; names that are not UTF-8 are left out (design §10.1).
    async fn list(
        &self,
        conn: &Arc<Connection>,
        path: &EnvPath,
    ) -> Result<Vec<DirEntry>, EnvError> {
        let remote = remote_path(EnvOp::ListDir, path)?;
        let dir = match conn.sftp.fs().open_dir(remote).await {
            Ok(dir) => dir,
            Err(e) => return Err(self.fail(conn, EnvOp::ListDir, Some(path), &e).await),
        };
        let entries = dir.read_dir();
        futures::pin_mut!(entries);
        let mut out = Vec::new();
        while let Some(entry) = entries.next().await {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => return Err(self.fail(conn, EnvOp::ListDir, Some(path), &e).await),
            };
            let name = entry.filename().as_os_str().as_bytes();
            if name == b"." || name == b".." {
                continue;
            }
            if std::str::from_utf8(name).is_err() {
                tracing::warn!(dir = %path, "left out a file name that is not UTF-8");
                continue;
            }
            out.push(DirEntry {
                name: name.to_vec(),
                kind: kind_of(&entry.metadata()),
            });
        }
        Ok(out)
    }

    /// Starts a process through the wrapper.
    async fn spawn_process(&self, command: &CommandSpec) -> Result<Child, EnvError> {
        let conn = self.connection().await?;
        let argv = posix::wrapped(command)?;
        let (stdin, stdout, stderr) = command.stdio();
        let mut cmd = Arc::clone(&conn.session).arc_command("sh");
        cmd.args(argv.iter().skip(1));
        cmd.stdin(stdio(stdin));
        // The marker comes first on standard output, which is read here.
        cmd.stdout(openssh::Stdio::piped());
        cmd.stderr(stdio(stderr));
        let mut child = match cmd.spawn().await {
            Ok(child) => child,
            Err(e) => {
                self.lost(&conn, &format!("a command could not start: {e}"))
                    .await;
                return Err(EnvError::new(
                    EnvOp::Spawn,
                    command.working_dir(),
                    EnvErrorKind::Disconnected,
                    &e.to_string(),
                ));
            }
        };
        let mut out = child.stdout().take();
        let pid = match out.as_mut() {
            Some(out) => posix::read_marker(out, command).await?,
            None => None,
        };
        let out: Option<super::ChildOutput> = match (stdout, out) {
            (StdioSpec::Piped, Some(out)) => Some(Box::new(out)),
            (_, Some(mut out)) => {
                // Output nobody reads is drained, so that the program never blocks on it.
                tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut out, &mut tokio::io::sink()).await;
                });
                None
            }
            (_, None) => None,
        };
        let input = child
            .stdin()
            .take()
            .map(|s| Box::new(s) as super::ChildStdin);
        let err = child
            .stderr()
            .take()
            .map(|s| Box::new(s) as super::ChildOutput);
        self.usage.children.fetch_add(1, Ordering::AcqRel);
        self.touch();
        Ok(Child::new(
            input,
            out,
            err,
            Box::new(SshChild {
                child: Some(child),
                status: None,
                pid,
                conn,
                usage: Arc::clone(&self.usage),
            }),
        ))
    }
}

/// How a replacing write failed.
enum Replace {
    /// The directory cannot be written or the temporary file cannot match the original's
    /// owner, group, or mode: the data, untouched, is written in place instead.
    WriteInPlace(ByteStream),
    Failed(EnvError),
}

/// Builds `{prefix}{name}{suffix}` within 255 bytes, as the local write does.
fn fitted_name(prefix: &str, name: &str, suffix: &str) -> String {
    let room = 255usize.saturating_sub(prefix.len().saturating_add(suffix.len()));
    let mut end = name.len().min(room);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{prefix}{}{suffix}", name.get(..end).unwrap_or_default())
}

fn stdio(spec: StdioSpec) -> openssh::Stdio {
    match spec {
        StdioSpec::Null => openssh::Stdio::null(),
        StdioSpec::Piped => openssh::Stdio::piped(),
        StdioSpec::Inherit => openssh::Stdio::inherit(),
    }
}

/// Removes a temporary file unless disarmed, also when the write is cancelled.
struct TempGuard {
    conn: Arc<Connection>,
    path: String,
    armed: bool,
}

impl TempGuard {
    fn new(conn: Arc<Connection>, path: String) -> Self {
        Self {
            conn,
            path,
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
        let (conn, path) = (Arc::clone(&self.conn), std::mem::take(&mut self.path));
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = conn.sftp.fs().remove_file(&path).await;
            });
        }
    }
}

/// Copies the backup back over the target unless disarmed, when an in-place write is
/// cancelled.
struct InPlaceGuard {
    conn: Arc<Connection>,
    target: String,
    backup: Option<String>,
    armed: bool,
}

impl InPlaceGuard {
    fn new(conn: Arc<Connection>, target: String, backup: Option<String>) -> Self {
        Self {
            conn,
            target,
            backup,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for InPlaceGuard {
    fn drop(&mut self) {
        let Some(backup) = self.backup.take().filter(|_| self.armed) else {
            return;
        };
        let (conn, target) = (Arc::clone(&self.conn), std::mem::take(&mut self.target));
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let copied = async {
                    let mut source = conn.sftp.open(&backup).await?;
                    let mut dest = conn
                        .sftp
                        .options()
                        .write(true)
                        .truncate(true)
                        .open(&target)
                        .await?;
                    while let Some(chunk) = source.read(READ_CHUNK, BytesMut::new()).await? {
                        dest.write_all(&chunk).await?;
                    }
                    dest.close().await
                }
                .await;
                if copied.is_err() {
                    tracing::error!(%target, %backup, "could not restore after a cancelled write");
                }
            });
        }
    }
}

/// A process on an SSH host.
struct SshChild {
    child: Option<openssh::Child<Arc<Session>>>,
    status: Option<ProcessStatus>,
    pid: Option<u32>,
    conn: Arc<Connection>,
    usage: Arc<Usage>,
}

impl fmt::Debug for SshChild {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshChild")
            .field("pid", &self.pid)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl Drop for SshChild {
    fn drop(&mut self) {
        self.usage.children.fetch_sub(1, Ordering::AcqRel);
        // Dropped while it runs (its task was cancelled): closing the channel alone leaves
        // the program running until it next reads or writes, so it is killed, as a local
        // child is (review M7 H-4).
        if self.status.is_none()
            && let Some(pid) = self.pid.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let session = Arc::clone(&self.conn.session);
            let child = self.child.take();
            runtime.spawn(async move {
                kill_remote(session, pid).await;
                if let Some(child) = child {
                    let _ = child.disconnect().await;
                }
            });
        }
    }
}

/// Kills a remote program by the id the wrapper reported.
async fn kill_remote(session: Arc<Session>, pid: u32) {
    let mut cmd = session.arc_command("kill");
    cmd.args(["-s", "KILL", &pid.to_string()]);
    cmd.stdin(openssh::Stdio::null())
        .stdout(openssh::Stdio::null())
        .stderr(openssh::Stdio::null());
    let _ = tokio::time::timeout(Duration::from_secs(5), cmd.status()).await;
}

impl ChildControl for SshChild {
    fn wait(&mut self) -> BoxFuture<'_, Result<ProcessStatus, EnvError>> {
        async move {
            if let Some(status) = self.status {
                return Ok(status);
            }
            let Some(child) = self.child.take() else {
                return Ok(ProcessStatus {
                    code: None,
                    signal: None,
                });
            };
            let status = match child.wait().await {
                Ok(status) => {
                    use std::os::unix::process::ExitStatusExt;
                    ProcessStatus {
                        code: status.code(),
                        signal: status.signal(),
                    }
                }
                // The multiplexing protocol cannot tell a killed process from a lost
                // connection.
                Err(openssh::Error::RemoteProcessTerminated) => ProcessStatus {
                    code: None,
                    signal: None,
                },
                Err(e) => {
                    return Err(EnvError::new(
                        EnvOp::Process,
                        None,
                        EnvErrorKind::Disconnected,
                        &e.to_string(),
                    ));
                }
            };
            self.status = Some(status);
            self.pid = None;
            Ok(status)
        }
        .boxed()
    }

    fn kill(&mut self) -> BoxFuture<'_, Result<(), EnvError>> {
        async move {
            if self.status.is_some() {
                return Ok(());
            }
            if let Some(pid) = self.pid.take() {
                // `kill` by the id the wrapper reported: closing the channel alone leaves the
                // program running until it next reads or writes.
                kill_remote(Arc::clone(&self.conn.session), pid).await;
            }
            if let Some(child) = self.child.take() {
                let _ = child.disconnect().await;
            }
            self.status = Some(ProcessStatus {
                code: None,
                signal: Some(9),
            });
            Ok(())
        }
        .boxed()
    }

    fn id(&self) -> Option<u32> {
        self.pid
    }
}

impl Environment for SshEnv {
    fn id(&self) -> EnvId {
        self.id.clone()
    }

    fn read_stream<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<ByteStream, EnvError>> {
        async move {
            let conn = self.connection().await?;
            let meta = self.metadata(&conn, EnvOp::Read, path, true).await?;
            match kind_of(&meta) {
                FileKind::File => {}
                FileKind::Directory => {
                    return Err(EnvError::new(
                        EnvOp::Read,
                        Some(path),
                        EnvErrorKind::IsADirectory,
                        "it is a directory",
                    ));
                }
                _ => {
                    return Err(EnvError::new(
                        EnvOp::Read,
                        Some(path),
                        EnvErrorKind::InvalidInput,
                        "not a regular file",
                    ));
                }
            }
            let remote = remote_path(EnvOp::Read, path)?;
            let file = match conn.sftp.open(remote).await {
                Ok(file) => file,
                Err(e) => return Err(self.fail(&conn, EnvOp::Read, Some(path), &e).await),
            };
            let owned = path.clone();
            let loss = self.loss_report();
            let stream = futures::stream::unfold(Some((file, conn)), move |state| {
                let owned = owned.clone();
                let loss = loss.clone();
                async move {
                    let (mut file, conn) = state?;
                    match file.read(READ_CHUNK, BytesMut::new()).await {
                        Ok(Some(chunk)) => Some((Ok(Bytes::from(chunk)), Some((file, conn)))),
                        Ok(None) => None,
                        // A connection lost while the file is read is reported, as by every
                        // other operation (review M7 H-5).
                        Err(e) => {
                            let error = loss.fail(&conn, EnvOp::Read, Some(&owned), &e).await;
                            Some((Err(error), None))
                        }
                    }
                }
            });
            Ok(stream.boxed())
        }
        .boxed()
    }

    fn stat<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<FileStat, EnvError>> {
        async move {
            let conn = self.connection().await?;
            let meta = self.metadata(&conn, EnvOp::Stat, path, true).await?;
            Ok(stat_of(&meta))
        }
        .boxed()
    }

    fn read_dir<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<Vec<DirEntry>, EnvError>> {
        async move {
            let conn = self.connection().await?;
            self.list(&conn, path).await
        }
        .boxed()
    }

    fn create_dir<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<(), EnvError>> {
        async move {
            let conn = self.connection().await?;
            let remote = remote_path(EnvOp::CreateDir, path)?;
            match conn.sftp.fs().create_dir(remote).await {
                Ok(()) => Ok(()),
                Err(e) => {
                    let error = self.fail(&conn, EnvOp::CreateDir, Some(path), &e).await;
                    // SFTP reports an existing name only as a failure.
                    if error.kind() == EnvErrorKind::Other
                        && self
                            .metadata(&conn, EnvOp::CreateDir, path, false)
                            .await
                            .is_ok()
                    {
                        return Err(EnvError::new(
                            EnvOp::CreateDir,
                            Some(path),
                            EnvErrorKind::AlreadyExists,
                            "it already exists",
                        ));
                    }
                    Err(error)
                }
            }
        }
        .boxed()
    }

    fn rename<'a>(
        &'a self,
        from: &'a EnvPath,
        to: &'a EnvPath,
    ) -> BoxFuture<'a, Result<(), EnvError>> {
        async move {
            let conn = self.connection().await?;
            let (source, target) = (
                remote_path(EnvOp::Rename, from)?,
                remote_path(EnvOp::Rename, to)?,
            );
            match conn.sftp.fs().rename(source, target).await {
                Ok(()) => Ok(()),
                Err(e) => Err(self.fail(&conn, EnvOp::Rename, Some(from), &e).await),
            }
        }
        .boxed()
    }

    fn remove<'a>(
        &'a self,
        path: &'a EnvPath,
        kind: RemoveKind,
    ) -> BoxFuture<'a, Result<(), EnvError>> {
        async move {
            let conn = self.connection().await?;
            let remote = remote_path(EnvOp::Remove, path)?;
            let result = match kind {
                RemoveKind::File => conn.sftp.fs().remove_file(remote).await,
                RemoveKind::EmptyDir => conn.sftp.fs().remove_dir(remote).await,
                RemoveKind::Tree => return self.remove_tree(&conn, path).await,
            };
            match result {
                Ok(()) => Ok(()),
                Err(e) => Err(self.fail(&conn, EnvOp::Remove, Some(path), &e).await),
            }
        }
        .boxed()
    }

    fn write_stream<'a>(
        &'a self,
        path: &'a EnvPath,
        data: ByteStream,
        options: &'a WriteOptions,
    ) -> BoxFuture<'a, Result<WriteReport, EnvError>> {
        self.write(path, data, options).boxed()
    }

    fn canonicalize<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<EnvPath, EnvError>> {
        async move {
            let conn = self.connection().await?;
            let remote = remote_path(EnvOp::Canonicalize, path)?;
            match conn.sftp.fs().canonicalize(remote).await {
                Ok(resolved) => env_path(EnvOp::Canonicalize, &resolved),
                Err(e) => Err(self.fail(&conn, EnvOp::Canonicalize, Some(path), &e).await),
            }
        }
        .boxed()
    }

    fn spawn<'a>(&'a self, command: &'a CommandSpec) -> BoxFuture<'a, Result<Child, EnvError>> {
        self.spawn_process(command).boxed()
    }

    fn connect(&self) -> BoxFuture<'_, Result<EnvInfo, EnvError>> {
        async move { Ok(self.connection_or_wait(true).await?.info.clone()) }.boxed()
    }

    fn disconnect(&self) -> BoxFuture<'_, ()> {
        async move {
            let conn = {
                let mut state = self.state.lock().await;
                // `:Remote reconnect` tries at once, whatever failed before.
                state.retry_at = None;
                state.failures = 0;
                state.current.take()
            };
            self.usage.connected.store(false, Ordering::Release);
            if let Some(conn) = conn {
                self.stop_master(&conn.control).await;
                self.report(EnvState::Disconnected {
                    reason: "closed".to_owned(),
                });
            }
        }
        .boxed()
    }

    fn idle_for(&self, now: Instant) -> Option<Duration> {
        if !self.usage.connected.load(Ordering::Acquire)
            || self.usage.children.load(Ordering::Acquire) > 0
        {
            return None;
        }
        let last = *self
            .usage
            .last
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Some(now.saturating_duration_since(last))
    }

    fn terminal_command(&self, command: &CommandSpec) -> Result<CommandSpec, EnvError> {
        let (control, _) = self.control_paths();
        let mut words = posix::terminal_wrapped(command)?;
        // `ssh` joins its command's words with spaces for the remote shell: each is quoted.
        let line = posix::command_line(&std::mem::take(&mut words));
        let mut args: Vec<OsString> = vec![
            "-t".into(),
            "-S".into(),
            control.into(),
            "-o".into(),
            "ControlMaster=no".into(),
            "-o".into(),
            "StrictHostKeyChecking=yes".into(),
        ];
        self.common_args(&mut args);
        args.push("--".into());
        args.push(self.host.host().into());
        args.push(line.into());
        Ok(CommandSpec::new(self.options.program.as_os_str())
            .args(args)
            .stdin(StdioSpec::Inherit)
            .stdout(StdioSpec::Inherit)
            .stderr(StdioSpec::Inherit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> SshHost {
        SshHost::new(Some("alice"), "build-01", Some(2222)).expect("host")
    }

    /// Regression: a `connect` while the environment waited to try again failed without a
    /// report, so command lines waiting for the connection waited forever.
    #[tokio::test]
    async fn a_connect_while_waiting_to_try_again_reports_its_failure() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let reports = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&reports);
        let mut options = SshOptions::new(dir.path().to_path_buf());
        options.program = dir.path().join("no-such-ssh");
        options.status = Some(Arc::new(move |state| {
            sink.lock().expect("reports").push(state);
        }));
        let env = SshEnv::new(host(), options);
        let failed = |reports: &Mutex<Vec<EnvState>>| -> Vec<String> {
            reports
                .lock()
                .expect("reports")
                .iter()
                .filter_map(|state| match state {
                    EnvState::Failed { message } => Some(message.clone()),
                    _ => None,
                })
                .collect()
        };

        assert!(env.connect().await.is_err());
        assert_eq!(failed(&reports).len(), 1);
        // However slow the test runs, the next attempt is still far off.
        env.state.lock().await.retry_at = Some(Instant::now() + Duration::from_secs(3600));

        let path = EnvPath::new("/home/alice/notes").expect("path");
        assert!(env.stat(&path).await.is_err());
        assert_eq!(
            failed(&reports).len(),
            1,
            "other operations do not report the wait"
        );

        assert!(env.connect().await.is_err());
        let messages = failed(&reports);
        assert_eq!(messages.len(), 2);
        assert!(
            messages
                .get(1)
                .is_some_and(|m| m.contains("trying again in")),
            "{messages:?}"
        );
    }

    /// Whether the process `pid` has ended: it is gone, or a zombie no one has reaped.
    fn ended(pid: i32) -> bool {
        let Some(pid) = rustix::process::Pid::from_raw(pid) else {
            return true;
        };
        rustix::process::test_kill_process(pid).is_err()
            || std::fs::read_to_string(format!("/proc/{}/stat", pid.as_raw_nonzero())).is_ok_and(
                |stat| {
                    stat.rsplit_once(')')
                        .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
                },
            )
    }

    /// Starts a connection with an `ssh` that starts a helper and hangs, until `give_up`
    /// abandons it, and returns the helper's process id.
    async fn hung_launch(
        give_up: impl FnOnce(SshEnv) -> futures::future::BoxFuture<'static, ()>,
        auth_timeout: Duration,
    ) -> i32 {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("temporary directory");
        let ssh = dir.path().join("ssh");
        let script = "#!/bin/sh\nsleep 600 &\necho $! > \"$(dirname \"$0\")/helper\"\nwait\n";
        std::fs::write(&ssh, script).expect("write");
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut options = SshOptions::new(dir.path().to_path_buf());
        options.program = ssh;
        options.auth_timeout = auth_timeout;
        give_up(SshEnv::new(host(), options)).await;
        let pid = std::fs::read_to_string(dir.path().join("helper")).expect("the helper ran");
        pid.trim().parse().expect("a process id")
    }

    /// Regression (review M7 L-2): a hung `ProxyCommand` or askpass helper outlived a
    /// connection attempt that timed out or was cancelled.
    #[tokio::test]
    async fn an_abandoned_master_start_stops_what_ssh_started() {
        let timed_out = hung_launch(
            |env| {
                Box::pin(async move {
                    let error = env.connect().await.expect_err("it fails");
                    assert!(error.to_string().contains("too long"), "{error}");
                })
            },
            Duration::from_secs(1),
        )
        .await;
        let cancelled = hung_launch(
            |env| {
                Box::pin(async move {
                    let attempt = tokio::time::timeout(Duration::from_secs(1), env.connect());
                    assert!(attempt.await.is_err(), "still waiting");
                })
            },
            Duration::from_secs(600),
        )
        .await;
        for pid in [timed_out, cancelled] {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !ended(pid) && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(ended(pid), "the helper {pid} still runs");
        }
    }

    #[test]
    fn host_key_failures_say_how_to_verify_the_host() {
        let log = "debug\nHost key verification failed.\n";
        let message = failure_message(log, &host());
        assert!(
            message.starts_with("Host key verification failed."),
            "{message}"
        );
        assert!(message.contains("`ssh alice@build-01`"), "{message}");
    }

    #[test]
    fn control_paths_are_short_and_differ_by_host() {
        let options = SshOptions::new(PathBuf::from("/run/user/1000/guru/ssh"));
        let one = SshEnv::new(host(), options.clone());
        let other = SshEnv::new(SshHost::new(None, "build-01", None).expect("host"), options);
        let (a, _) = one.control_paths();
        let (b, _) = other.control_paths();
        assert_ne!(a, b);
        assert!(a.as_os_str().len() <= MAX_CONTROL_PATH);
    }

    #[test]
    fn terminal_commands_go_through_the_connection_without_a_new_login() {
        let options = SshOptions::new(PathBuf::from("/run/guru/ssh"));
        let env = SshEnv::new(host(), options);
        let spec = CommandSpec::new("sh")
            .args(["-c", "ls 'a b'"])
            .current_dir(EnvPath::new("/home/alice").expect("path"));
        let local = env.terminal_command(&spec).expect("a command");
        let args: Vec<String> = local
            .arguments()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(local.program(), "ssh");
        assert!(args.contains(&"ControlMaster=no".to_owned()), "{args:?}");
        assert!(
            args.contains(&"StrictHostKeyChecking=yes".to_owned()),
            "{args:?}"
        );
        let dashes = args.iter().position(|a| a == "--").expect("--");
        assert_eq!(args.get(dashes + 1).map(String::as_str), Some("build-01"));
        let line = args.last().expect("a command line");
        assert!(line.contains("'ls '\\''a b'\\'''"), "{line}");
        assert!(line.contains("'/home/alice'"), "{line}");
    }

    #[test]
    fn ssh_options_hide_their_askpass() {
        let text = format!("{:?}", SshOptions::new(PathBuf::from("/x")));
        assert!(text.contains("askpass: false"), "{text}");
    }

    #[test]
    fn sftp_replace_requires_matching_owner_group_and_mode() {
        use openssh_sftp_client::metadata::MetaDataBuilder;
        let expected = MetaDataBuilder::new()
            .id((1000, 2000))
            .permissions(Permissions::from(0o664))
            .create();
        let matching = MetaDataBuilder::new()
            .id((1000, 2000))
            .permissions(Permissions::from(0o664))
            .create();
        assert!(sftp_attrs_match(&expected, &matching));

        let wrong_uid = MetaDataBuilder::new()
            .id((1001, 2000))
            .permissions(Permissions::from(0o664))
            .create();
        assert!(!sftp_attrs_match(&expected, &wrong_uid));

        let wrong_gid = MetaDataBuilder::new()
            .id((1000, 2001))
            .permissions(Permissions::from(0o664))
            .create();
        assert!(!sftp_attrs_match(&expected, &wrong_gid));

        let wrong_mode = MetaDataBuilder::new()
            .id((1000, 2000))
            .permissions(Permissions::from(0o644))
            .create();
        assert!(!sftp_attrs_match(&expected, &wrong_mode));

        let no_ids = MetaDataBuilder::new()
            .permissions(Permissions::from(0o664))
            .create();
        assert!(sftp_attrs_match(&no_ids, &matching));
        assert!(!sftp_attrs_match(&expected, &no_ids));
    }
}
