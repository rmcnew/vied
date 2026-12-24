//! The LSP service's manager (design §11.1, §11.2, plan M5.2).
//!
//! One task owns every running server. For each server it starts a process through the
//! environment, in a process group of its own, and four small tasks: one writes framed
//! messages from a bounded queue to the server's input, one reads and parses its output, one
//! keeps its standard error for `:Lsp log` (the end of it, up to a byte limit) and the log
//! file, and one waits for the process to exit or kills it. They report to the manager over
//! one channel, each event tagged with the server's generation, so that events of an earlier
//! run of a restarted server are ignored.
//!
//! The manager matches responses to requests, fails requests that time out, answers the
//! server requests that need no user, confines workspace edits to the project before the
//! core sees them (design G20), and restarts a server that exits unasked, waiting 1, 2, 4, 8,
//! then 16 seconds; after five crashes in three minutes it gives up. Stopping a server sends
//! `shutdown` and `exit` and kills it if it has not exited after a timeout.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::time::DelayQueue;
use tokio_util::time::delay_queue::Key as TimerKey;

use super::confine::confine;
use super::jsonrpc::{
    INVALID_PARAMS, METHOD_NOT_FOUND, Message, REQUEST_CANCELLED, RequestId, ResponseError,
    read_body,
};
use super::roots::find_roots;
use crate::core::event::ServiceMessage;
use crate::core::location::EnvPath;
use crate::core::lsp::config::{DEFAULT_LOG_LIMIT, ServerConfig};
use crate::core::lsp::position::PositionEncoding;
use crate::core::lsp::protocol::{
    ClientRequest, ClientResponse, LspCommand, LspEvent, ServerKey, ServerNotification,
    ServerRequest, StartedServer,
};
use crate::core::lsp::uri::path_to_uri;
use crate::env::{
    ChildOutput, ChildStdin, CommandSpec, EnvErrorKind, EnvResolver, ProcessGroup, StdioSpec,
};

/// How many commands from the core wait for the service.
pub const COMMAND_QUEUE: usize = 1024;

/// How many messages wait to be written to one server.
const WRITE_QUEUE: usize = 512;

/// How long `initialize` may take.
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a server has to exit after `shutdown`, before it is killed.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// How many times a server may crash within [`RESTART_WINDOW`] and still be started again.
const MAX_RESTARTS: usize = 5;

/// The time over which crashes are counted.
const RESTART_WINDOW: Duration = Duration::from_secs(180);

/// The wait before the first restart; each restart in the window waits twice as long.
const FIRST_BACKOFF: Duration = Duration::from_secs(1);

/// How much of a server's standard error one read takes.
const STDERR_CHUNK: usize = 8 * 1024;

/// The handle the dispatcher sends commands through.
#[derive(Debug, Clone)]
pub struct LspService {
    commands: mpsc::Sender<LspCommand>,
}

impl LspService {
    /// Starts the service. `path` is the environment's `PATH` directories, where programs are
    /// looked for; it stops when `cancel` fires, after it has stopped its servers.
    #[must_use]
    pub fn start(
        envs: Arc<dyn EnvResolver>,
        services: mpsc::Sender<ServiceMessage>,
        path: Vec<EnvPath>,
        cancel: CancellationToken,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        let (commands, receiver) = mpsc::channel(COMMAND_QUEUE);
        let (internal_tx, internal_rx) = mpsc::channel(COMMAND_QUEUE);
        let manager = Manager {
            envs,
            services,
            path: Arc::new(path),
            internal_tx,
            internal_rx,
            timers: DelayQueue::new(),
            servers: HashMap::new(),
            helpers: JoinSet::new(),
            tasks: JoinSet::new(),
        };
        let handle = tokio::spawn(manager.run(receiver, cancel));
        (Self { commands }, handle)
    }

    /// Queues a command without waiting; gives it back if the queue is full or the service
    /// has stopped.
    ///
    /// # Errors
    ///
    /// Returns the command if it could not be queued.
    pub fn send(&self, command: LspCommand) -> Result<(), Box<LspCommand>> {
        self.commands
            .try_send(command)
            .map_err(|e| Box::new(e.into_inner()))
    }
}

/// The end of a server's standard error, kept for `:Lsp log`.
#[derive(Debug, Default)]
struct LogBuffer {
    bytes: VecDeque<u8>,
    limit: usize,
}

impl LogBuffer {
    fn push(&mut self, data: &[u8]) {
        self.bytes.extend(data);
        let excess = self.bytes.len().saturating_sub(self.limit);
        self.bytes.drain(..excess);
    }

    fn text(&self) -> String {
        let (a, b) = self.bytes.as_slices();
        let mut all = Vec::with_capacity(self.bytes.len());
        all.extend_from_slice(a);
        all.extend_from_slice(b);
        String::from_utf8_lossy(&all).into_owned()
    }
}

/// Where a server is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Its process is being started.
    Spawning,
    /// It was asked `initialize`.
    Initializing,
    /// It answered `initialize`.
    Running,
    /// It was asked to stop.
    Stopping,
    /// Its process is gone; it may start again after a wait.
    Down,
}

/// A request waiting for its response.
#[derive(Debug)]
enum Pending {
    Initialize(TimerKey),
    Shutdown,
    Core {
        id: u64,
        request: Box<ClientRequest>,
        timer: TimerKey,
    },
}

#[derive(Debug)]
struct Server {
    config: Arc<ServerConfig>,
    generation: u64,
    phase: Phase,
    writer: Option<mpsc::Sender<Vec<u8>>>,
    kill: Option<oneshot::Sender<()>>,
    pid: Option<u32>,
    next_id: i64,
    pending: HashMap<i64, Pending>,
    by_core: HashMap<u64, i64>,
    log: LogBuffer,
    crashes: VecDeque<Instant>,
    started: Option<Box<StartedServer>>,
    /// Why its connection failed, if it did, for the message when it exits.
    failure: Option<String>,
    /// The files it asked to be told about, and the watch that does (local projects).
    patterns: super::watch::Patterns,
    watch: Option<super::watch::Watch>,
    /// Asked to start while it stopped: it starts afresh, with this configuration, once the
    /// process being stopped has exited.
    start_after_stop: Option<Arc<ServerConfig>>,
}

impl Server {
    fn new(config: Arc<ServerConfig>) -> Self {
        Self {
            config,
            generation: 0,
            phase: Phase::Down,
            writer: None,
            kill: None,
            pid: None,
            next_id: 0,
            pending: HashMap::new(),
            by_core: HashMap::new(),
            log: LogBuffer {
                bytes: VecDeque::new(),
                limit: DEFAULT_LOG_LIMIT,
            },
            crashes: VecDeque::new(),
            started: None,
            failure: None,
            patterns: super::watch::Patterns::default(),
            watch: None,
            start_after_stop: None,
        }
    }

    /// Queues a message for the server; `false` if the queue is full or the server gone.
    fn write(&self, message: &Message) -> bool {
        self.writer
            .as_ref()
            .is_some_and(|writer| writer.try_send(message.frame()).is_ok())
    }

    fn next_id(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id
    }
}

/// What the tasks of a server and the helper tasks tell the manager.
enum Internal {
    Spawned {
        key: ServerKey,
        generation: u64,
        writer: mpsc::Sender<Vec<u8>>,
        kill: oneshot::Sender<()>,
        pid: Option<u32>,
    },
    SpawnFailed {
        key: ServerKey,
        generation: u64,
        error: String,
    },
    Message {
        key: ServerKey,
        generation: u64,
        message: Message,
    },
    ReadFailed {
        key: ServerKey,
        generation: u64,
        error: String,
    },
    Stderr {
        key: ServerKey,
        generation: u64,
        data: Vec<u8>,
    },
    Exited {
        key: ServerKey,
        generation: u64,
        status: String,
    },
    /// Watched files changed.
    FilesChanged {
        key: ServerKey,
        generation: u64,
        events: Vec<lsp_types::FileEvent>,
    },
    /// A confined edit request from the server is ready for the core, or rejected.
    EditChecked {
        key: ServerKey,
        id: RequestId,
        params: Box<lsp_types::ApplyWorkspaceEditParams>,
        result: Result<(), String>,
    },
}

/// What a timer is for.
#[derive(Debug, Clone)]
enum Timer {
    Request {
        key: ServerKey,
        generation: u64,
        id: i64,
    },
    Restart {
        key: ServerKey,
        generation: u64,
    },
    Kill {
        key: ServerKey,
        generation: u64,
    },
}

struct Manager {
    envs: Arc<dyn EnvResolver>,
    services: mpsc::Sender<ServiceMessage>,
    path: Arc<Vec<EnvPath>>,
    internal_tx: mpsc::Sender<Internal>,
    internal_rx: mpsc::Receiver<Internal>,
    timers: DelayQueue<Timer>,
    servers: HashMap<ServerKey, Server>,
    /// Root lookups and confinement checks.
    helpers: JoinSet<()>,
    /// The tasks of the servers' processes.
    tasks: JoinSet<()>,
}

impl Manager {
    async fn run(mut self, mut commands: mpsc::Receiver<LspCommand>, cancel: CancellationToken) {
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                command = commands.recv() => match command {
                    Some(command) => self.command(command).await,
                    None => break,
                },
                Some(event) = self.internal_rx.recv() => self.internal(event).await,
                Some(expired) = self.timers.next(), if !self.timers.is_empty() => {
                    self.timer(expired.into_inner()).await;
                }
                Some(_) = self.helpers.join_next(), if !self.helpers.is_empty() => {}
                Some(_) = self.tasks.join_next(), if !self.tasks.is_empty() => {}
            }
        }
        self.shut_down().await;
    }

    async fn emit(&self, event: LspEvent) {
        // The editor is gone if this fails, and nothing waits for the event then.
        let _ = self
            .services
            .send(ServiceMessage::Lsp(Box::new(event)))
            .await;
    }

    async fn command(&mut self, command: LspCommand) {
        match command {
            LspCommand::FindRoots {
                buffer,
                location,
                servers,
            } => {
                let envs = Arc::clone(&self.envs);
                let path = Arc::clone(&self.path);
                let out = self.services.clone();
                self.helpers.spawn(async move {
                    let roots = match envs.resolve(location.env.clone()) {
                        Some(env) => find_roots(&env, &location, &servers, &path).await,
                        None => Vec::new(),
                    };
                    let event = LspEvent::RootsFound { buffer, roots };
                    let _ = out.send(ServiceMessage::Lsp(Box::new(event))).await;
                });
            }
            LspCommand::Start { key, config } => self.start(key, config).await,
            LspCommand::Notify { key, notification } => {
                let running = self
                    .servers
                    .get(&key)
                    .is_some_and(|s| s.phase == Phase::Running);
                if !running {
                    return;
                }
                let message = Message::Notification {
                    method: notification.method().to_string(),
                    params: notification.params(),
                };
                let written = self.servers.get(&key).is_some_and(|s| s.write(&message));
                if !written {
                    let uri = notification.uri().cloned();
                    self.emit(LspEvent::Overflow { key, uri }).await;
                }
            }
            LspCommand::Request { key, id, request } => self.request(key, id, request).await,
            LspCommand::Cancel { key, id } => {
                if let Some(server) = self.servers.get(&key)
                    && let Some(&server_id) = server.by_core.get(&id)
                {
                    server.write(&Message::Notification {
                        method: "$/cancelRequest".into(),
                        params: json!({ "id": server_id }),
                    });
                }
            }
            LspCommand::Reply { key, id, result } => {
                if let Some(server) = self.servers.get(&key) {
                    let result = result.map_err(|message| ResponseError {
                        message,
                        ..ResponseError::default()
                    });
                    server.write(&Message::Response {
                        id: Some(id),
                        result,
                    });
                }
            }
            LspCommand::Stop { key } => self.stop(key).await,
            LspCommand::ReadLog { key } => {
                let text = self
                    .servers
                    .get(&key)
                    .map(|s| s.log.text())
                    .unwrap_or_default();
                self.emit(LspEvent::Log { key, text }).await;
            }
        }
    }

    /// Starts a server, or says again that it runs.
    async fn start(&mut self, key: ServerKey, config: Arc<ServerConfig>) {
        let server = self
            .servers
            .entry(key.clone())
            .or_insert_with(|| Server::new(Arc::clone(&config)));
        match server.phase {
            Phase::Running => {
                if let Some(started) = server.started.clone() {
                    self.emit(LspEvent::Started(started)).await;
                }
                return;
            }
            Phase::Spawning | Phase::Initializing => return,
            Phase::Stopping => {
                // The process being stopped still has its requests and watches: the new one
                // starts from nothing once it is gone.
                server.start_after_stop = Some(config);
                return;
            }
            Phase::Down => {}
        }
        server.config = config;
        server.crashes.clear();
        self.spawn(&key);
    }

    /// Starts a server's process, as a new generation.
    fn spawn(&mut self, key: &ServerKey) {
        let Some(server) = self.servers.get_mut(key) else {
            return;
        };
        server.generation += 1;
        server.phase = Phase::Spawning;
        server.failure = None;
        server.log.limit = DEFAULT_LOG_LIMIT;
        let generation = server.generation;
        let config = Arc::clone(&server.config);
        let envs = Arc::clone(&self.envs);
        let internal = self.internal_tx.clone();
        let key = key.clone();
        self.tasks.spawn(async move {
            let Some(env) = envs.resolve(key.env.clone()) else {
                let _ = internal
                    .send(Internal::SpawnFailed {
                        key,
                        generation,
                        error: "the environment is not available".into(),
                    })
                    .await;
                return;
            };
            let mut spec = CommandSpec::new(&config.command)
                .args(&config.args)
                .current_dir(key.root.clone())
                .stdin(StdioSpec::Piped)
                .stdout(StdioSpec::Piped)
                .stderr(StdioSpec::Piped)
                .process_group(ProcessGroup::Own);
            for (name, value) in &config.environment {
                spec = spec.env(OsString::from(name), OsString::from(value));
            }
            let mut child = match env.spawn(&spec).await {
                Ok(child) => child,
                Err(error) => {
                    let error = if error.kind() == EnvErrorKind::NotFound {
                        format!("{} is not installed", config.command)
                    } else {
                        format!("cannot start {}: {error}", config.command)
                    };
                    let _ = internal
                        .send(Internal::SpawnFailed {
                            key,
                            generation,
                            error,
                        })
                        .await;
                    return;
                }
            };
            let (Some(stdin), Some(stdout), Some(stderr)) =
                (child.take_stdin(), child.take_stdout(), child.take_stderr())
            else {
                let _ = child.kill().await;
                return;
            };
            let (writer, queue) = mpsc::channel(WRITE_QUEUE);
            let (kill, killed) = oneshot::channel();
            let pid = child.id();
            let spawned = Internal::Spawned {
                key: key.clone(),
                generation,
                writer,
                kill,
                pid,
            };
            if internal.send(spawned).await.is_err() {
                let _ = child.kill().await;
                return;
            }
            let reader = read_messages(
                stdout,
                key.clone(),
                generation,
                config.message_limit,
                internal.clone(),
            );
            let errors = read_stderr(stderr, key.clone(), generation, internal.clone());
            let writes = write_messages(stdin, queue);
            let process = async {
                let status = tokio::select! {
                    status = child.wait() => match status {
                        Ok(status) => describe(status),
                        Err(error) => format!("waiting for it failed: {error}"),
                    },
                    _ = killed => {
                        let _ = child.kill().await;
                        "killed".to_string()
                    }
                };
                let _ = internal
                    .send(Internal::Exited {
                        key: key.clone(),
                        generation,
                        status,
                    })
                    .await;
            };
            // The process's end is the server's end; the pipes may close before or after.
            tokio::join!(reader, errors, writes, process);
        });
    }

    async fn request(&mut self, key: ServerKey, id: u64, request: ClientRequest) {
        let Some(server) = self.servers.get_mut(&key) else {
            self.emit(LspEvent::Response {
                key,
                id,
                result: Err("the server is not running".into()),
            })
            .await;
            return;
        };
        if server.phase != Phase::Running {
            self.emit(LspEvent::Response {
                key,
                id,
                result: Err("the server is not running".into()),
            })
            .await;
            return;
        }
        let server_id = server.next_id();
        let message = Message::Request {
            id: RequestId::Number(server_id),
            method: request.method().to_string(),
            params: request.params(),
        };
        if !server.write(&message) {
            self.emit(LspEvent::Response {
                key,
                id,
                result: Err("the server is busy".into()),
            })
            .await;
            return;
        }
        let timeout = server.config.request_timeout;
        let generation = server.generation;
        let timer = self.timers.insert(
            Timer::Request {
                key: key.clone(),
                generation,
                id: server_id,
            },
            timeout,
        );
        if let Some(server) = self.servers.get_mut(&key) {
            server.pending.insert(
                server_id,
                Pending::Core {
                    id,
                    request: Box::new(request),
                    timer,
                },
            );
            server.by_core.insert(id, server_id);
        }
    }

    async fn stop(&mut self, key: ServerKey) {
        let Some(server) = self.servers.get_mut(&key) else {
            self.emit(LspEvent::Stopped { key }).await;
            return;
        };
        match server.phase {
            Phase::Running => {
                server.phase = Phase::Stopping;
                let id = server.next_id();
                server.pending.insert(id, Pending::Shutdown);
                server.write(&Message::Request {
                    id: RequestId::Number(id),
                    method: "shutdown".into(),
                    params: Value::Null,
                });
                let generation = server.generation;
                self.timers.insert(
                    Timer::Kill {
                        key: key.clone(),
                        generation,
                    },
                    SHUTDOWN_TIMEOUT,
                );
            }
            Phase::Spawning | Phase::Initializing => {
                server.phase = Phase::Stopping;
                if let Some(kill) = server.kill.take() {
                    let _ = kill.send(());
                }
            }
            // A start asked for meanwhile is called off.
            Phase::Stopping => server.start_after_stop = None,
            Phase::Down => {
                self.servers.remove(&key);
                self.emit(LspEvent::Stopped { key }).await;
            }
        }
    }

    async fn internal(&mut self, event: Internal) {
        match event {
            Internal::Spawned {
                key,
                generation,
                writer,
                kill,
                pid,
            } => {
                let Some(server) = self
                    .servers
                    .get_mut(&key)
                    .filter(|s| s.generation == generation)
                else {
                    let _ = kill.send(());
                    return;
                };
                server.writer = Some(writer);
                server.kill = Some(kill);
                server.pid = pid;
                if server.phase == Phase::Stopping {
                    if let Some(kill) = server.kill.take() {
                        let _ = kill.send(());
                    }
                    return;
                }
                server.phase = Phase::Initializing;
                let id = server.next_id();
                let params = initialize_params(&key, &server.config);
                server.write(&Message::Request {
                    id: RequestId::Number(id),
                    method: "initialize".into(),
                    params,
                });
                let timer = self.timers.insert(
                    Timer::Request {
                        key: key.clone(),
                        generation,
                        id,
                    },
                    INITIALIZE_TIMEOUT,
                );
                if let Some(server) = self.servers.get_mut(&key) {
                    server.pending.insert(id, Pending::Initialize(timer));
                }
            }
            Internal::SpawnFailed {
                key,
                generation,
                error,
            } => {
                let current = self
                    .servers
                    .get(&key)
                    .is_some_and(|s| s.generation == generation);
                if current {
                    self.servers.remove(&key);
                    self.emit(LspEvent::StartFailed { key, error }).await;
                }
            }
            Internal::Message {
                key,
                generation,
                message,
            } => {
                let current = self
                    .servers
                    .get(&key)
                    .is_some_and(|s| s.generation == generation);
                if current {
                    self.message(key, message).await;
                }
            }
            Internal::ReadFailed {
                key,
                generation,
                error,
            } => {
                if let Some(server) = self
                    .servers
                    .get_mut(&key)
                    .filter(|s| s.generation == generation)
                {
                    tracing::warn!(server = %key.name, %error, "the connection to a language server failed");
                    server.failure = Some(error);
                    if let Some(kill) = server.kill.take() {
                        let _ = kill.send(());
                    }
                }
            }
            Internal::Stderr {
                key,
                generation,
                data,
            } => {
                if let Some(server) = self
                    .servers
                    .get_mut(&key)
                    .filter(|s| s.generation == generation)
                {
                    server.log.push(&data);
                }
            }
            Internal::Exited {
                key,
                generation,
                status,
            } => self.exited(key, generation, status).await,
            Internal::FilesChanged {
                key,
                generation,
                events,
            } => {
                if let Some(server) = self
                    .servers
                    .get(&key)
                    .filter(|s| s.generation == generation && s.phase == Phase::Running)
                {
                    server.write(&Message::Notification {
                        method: "workspace/didChangeWatchedFiles".into(),
                        params: json!({ "changes": events }),
                    });
                }
            }
            Internal::EditChecked {
                key,
                id,
                params,
                result,
            } => match result {
                Ok(()) => {
                    self.emit(LspEvent::Request {
                        key,
                        id,
                        request: ServerRequest::ApplyEdit(*params),
                    })
                    .await;
                }
                Err(reason) => {
                    if let Some(server) = self.servers.get(&key) {
                        server.write(&Message::Response {
                            id: Some(id),
                            result: Ok(json!({ "applied": false, "failureReason": reason })),
                        });
                    }
                    let message = lsp_types::ShowMessageParams {
                        typ: lsp_types::MessageType::ERROR,
                        message: format!("vied rejected a workspace edit: {reason}"),
                    };
                    self.emit(LspEvent::Notification {
                        key,
                        notification: ServerNotification::ShowMessage(message),
                    })
                    .await;
                }
            },
        }
    }

    async fn exited(&mut self, key: ServerKey, generation: u64, status: String) {
        let Some(server) = self
            .servers
            .get_mut(&key)
            .filter(|s| s.generation == generation)
        else {
            return;
        };
        server.writer = None;
        server.kill = None;
        server.pid = None;
        server.started = None;
        // A server that starts again registers what it watches again.
        server.watch = None;
        server.patterns = super::watch::Patterns::default();
        let pending: Vec<(u64, TimerKey)> = server
            .pending
            .drain()
            .filter_map(|(_, p)| match p {
                Pending::Core { id, timer, .. } => Some((id, timer)),
                Pending::Initialize(timer) => {
                    // Its timer has no request left to fail.
                    Some((u64::MAX, timer))
                }
                Pending::Shutdown => None,
            })
            .collect();
        server.by_core.clear();
        let phase = server.phase;
        let reason = server.failure.take().unwrap_or(status);
        for (_, timer) in &pending {
            self.timers.try_remove(timer);
        }
        for (id, _) in pending {
            if id != u64::MAX {
                self.emit(LspEvent::Response {
                    key: key.clone(),
                    id,
                    result: Err(format!("the server exited: {reason}")),
                })
                .await;
            }
        }
        if phase == Phase::Stopping {
            let again = self
                .servers
                .remove(&key)
                .and_then(|mut s| s.start_after_stop.take());
            self.emit(LspEvent::Stopped { key: key.clone() }).await;
            if let Some(config) = again {
                self.servers.insert(key.clone(), Server::new(config));
                self.spawn(&key);
            }
            return;
        }
        if phase != Phase::Running {
            // It never finished starting.
            self.servers.remove(&key);
            self.emit(LspEvent::StartFailed {
                key,
                error: format!("it exited while starting: {reason}"),
            })
            .await;
            return;
        }
        let Some(server) = self.servers.get_mut(&key) else {
            return;
        };
        server.phase = Phase::Down;
        let now = Instant::now();
        while server
            .crashes
            .front()
            .is_some_and(|t| now.duration_since(*t) > RESTART_WINDOW)
        {
            server.crashes.pop_front();
        }
        server.crashes.push_back(now);
        let crashes = server.crashes.len();
        let restart_in = (crashes <= MAX_RESTARTS).then(|| {
            let doublings = u32::try_from(crashes.saturating_sub(1)).unwrap_or(u32::MAX);
            FIRST_BACKOFF.saturating_mul(2u32.saturating_pow(doublings))
        });
        if let Some(wait) = restart_in {
            let generation = server.generation;
            self.timers.insert(
                Timer::Restart {
                    key: key.clone(),
                    generation,
                },
                wait,
            );
        }
        self.emit(LspEvent::Exited {
            key,
            reason,
            restart_in,
        })
        .await;
    }

    async fn message(&mut self, key: ServerKey, message: Message) {
        match message {
            Message::Response { id, result } => {
                let Some(RequestId::Number(id)) = id else {
                    return;
                };
                let Some(pending) = self
                    .servers
                    .get_mut(&key)
                    .and_then(|s| s.pending.remove(&id))
                else {
                    return;
                };
                match pending {
                    Pending::Initialize(timer) => {
                        self.timers.try_remove(&timer);
                        self.initialized(key, result).await;
                    }
                    Pending::Shutdown => {
                        if let Some(server) = self.servers.get(&key) {
                            server.write(&Message::Notification {
                                method: "exit".into(),
                                params: Value::Null,
                            });
                        }
                    }
                    Pending::Core {
                        id: core_id,
                        request,
                        timer,
                    } => {
                        self.timers.try_remove(&timer);
                        if let Some(server) = self.servers.get_mut(&key) {
                            server.by_core.remove(&core_id);
                        }
                        self.respond(key, core_id, *request, result);
                    }
                }
            }
            Message::Request { id, method, params } => {
                self.server_request(key, id, &method, params).await;
            }
            Message::Notification { method, params } => {
                self.server_notification(key, &method, params).await;
            }
        }
    }

    /// The server answered `initialize`.
    async fn initialized(&mut self, key: ServerKey, result: Result<Value, ResponseError>) {
        let parsed = result.map_err(|e| e.message).and_then(|value| {
            serde_json::from_value::<lsp_types::InitializeResult>(value)
                .map_err(|e| format!("invalid initialize response: {e}"))
        });
        let Some(server) = self.servers.get_mut(&key) else {
            return;
        };
        let init = match parsed {
            Ok(init) => init,
            Err(error) => {
                server.phase = Phase::Stopping;
                if let Some(kill) = server.kill.take() {
                    let _ = kill.send(());
                }
                self.servers.remove(&key);
                self.emit(LspEvent::StartFailed { key, error }).await;
                return;
            }
        };
        server.write(&Message::Notification {
            method: "initialized".into(),
            params: json!({}),
        });
        if let Some(settings) = &server.config.settings {
            server.write(&Message::Notification {
                method: "workspace/didChangeConfiguration".into(),
                params: json!({ "settings": settings }),
            });
        }
        server.phase = Phase::Running;
        let encoding = PositionEncoding::from_kind(init.capabilities.position_encoding.as_ref());
        let started = Box::new(StartedServer {
            key: key.clone(),
            capabilities: Box::new(init.capabilities),
            encoding,
            info: init.server_info,
            pid: server.pid,
        });
        server.started = Some(started.clone());
        self.emit(LspEvent::Started(started)).await;
    }

    /// Delivers a response to the core; workspace edits are confined first.
    fn respond(
        &mut self,
        key: ServerKey,
        id: u64,
        request: ClientRequest,
        result: Result<Value, ResponseError>,
    ) {
        let out = self.services.clone();
        let envs = Arc::clone(&self.envs);
        self.helpers.spawn(async move {
            let result = match result {
                Ok(value) => request.parse_response(value),
                Err(e) if e.code == REQUEST_CANCELLED => Err("cancelled".to_string()),
                Err(e) => Err(e.detail()),
            };
            let result = match result {
                Ok(response) => confine_response(envs.as_ref(), &key, response).await,
                Err(error) => Err(error),
            };
            let event = LspEvent::Response { key, id, result };
            let _ = out.send(ServiceMessage::Lsp(Box::new(event))).await;
        });
    }

    async fn server_request(&mut self, key: ServerKey, id: RequestId, method: &str, params: Value) {
        let Some(server) = self.servers.get(&key) else {
            return;
        };
        let reply = |result: Result<Value, ResponseError>| Message::Response {
            id: Some(id.clone()),
            result,
        };
        match method {
            "workspace/configuration" => {
                let items = params
                    .get("items")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let values: Vec<Value> = items
                    .iter()
                    .map(|item| {
                        configuration(
                            server.config.settings.as_ref(),
                            &key.name,
                            item.get("section").and_then(Value::as_str),
                        )
                    })
                    .collect();
                server.write(&reply(Ok(Value::Array(values))));
            }
            "client/registerCapability" | "client/unregisterCapability" => {
                server.write(&reply(Ok(Value::Null)));
                self.watch_registered(&key, method == "client/registerCapability", &params);
            }
            "window/workDoneProgress/create"
            | "workspace/semanticTokens/refresh"
            | "workspace/inlayHint/refresh"
            | "workspace/codeLens/refresh" => {
                server.write(&reply(Ok(Value::Null)));
            }
            "workspace/diagnostic/refresh" => {
                server.write(&reply(Ok(Value::Null)));
                self.emit(LspEvent::Notification {
                    key,
                    notification: ServerNotification::DiagnosticRefresh,
                })
                .await;
            }
            "workspace/workspaceFolders" => {
                let folders = path_to_uri(&key.root)
                    .map(|uri| json!([{ "uri": uri.as_str(), "name": folder_name(&key.root) }]))
                    .unwrap_or(Value::Null);
                server.write(&reply(Ok(folders)));
            }
            "window/showMessageRequest" => {
                match serde_json::from_value::<lsp_types::ShowMessageRequestParams>(params) {
                    Ok(params) => {
                        self.emit(LspEvent::Request {
                            key,
                            id,
                            request: ServerRequest::ShowMessageRequest(params),
                        })
                        .await;
                    }
                    Err(e) => {
                        server.write(&reply(Err(ResponseError {
                            code: INVALID_PARAMS,
                            message: e.to_string(),
                            data: None,
                        })));
                    }
                }
            }
            "workspace/applyEdit" => {
                match serde_json::from_value::<lsp_types::ApplyWorkspaceEditParams>(params) {
                    Ok(params) => {
                        let envs = Arc::clone(&self.envs);
                        let internal = self.internal_tx.clone();
                        self.helpers.spawn(async move {
                            let result = match envs.resolve(key.env.clone()) {
                                Some(env) => confine(&env, &key.root, &params.edit).await,
                                None => Err("the environment is not available".into()),
                            };
                            let _ = internal
                                .send(Internal::EditChecked {
                                    key,
                                    id,
                                    params: Box::new(params),
                                    result,
                                })
                                .await;
                        });
                    }
                    Err(e) => {
                        server.write(&reply(Err(ResponseError {
                            code: INVALID_PARAMS,
                            message: e.to_string(),
                            data: None,
                        })));
                    }
                }
            }
            _ => {
                server.write(&reply(Err(ResponseError {
                    code: METHOD_NOT_FOUND,
                    message: format!("vied does not handle {method}"),
                    data: None,
                })));
            }
        }
    }

    /// A server registered or unregistered file watchers: its watch is made again, for
    /// local projects only.
    fn watch_registered(&mut self, key: &ServerKey, register: bool, params: &Value) {
        if key.env != crate::core::location::EnvId::Local {
            return;
        }
        let internal = self.internal_tx.clone();
        let Some(server) = self.servers.get_mut(key) else {
            return;
        };
        let root = key.root.to_local();
        let changed = if register {
            server.patterns.register(params, &root)
        } else {
            server.patterns.unregister(params)
        };
        if !changed {
            return;
        }
        server.watch = None;
        if server.patterns.is_empty() {
            return;
        }
        let generation = server.generation;
        let target = key.clone();
        let send = move |events: Vec<lsp_types::FileEvent>| {
            // A full queue drops the batch; the server learns of later changes.
            let _ = internal.try_send(Internal::FilesChanged {
                key: target.clone(),
                generation,
                events,
            });
        };
        match super::watch::start(&key.root, &server.patterns, send) {
            Ok(watch) => server.watch = Some(watch),
            Err(error) => tracing::warn!(server = %key.name, %error, "cannot watch files"),
        }
    }

    async fn server_notification(&mut self, key: ServerKey, method: &str, params: Value) {
        let notification = match method {
            "textDocument/publishDiagnostics" => serde_json::from_value(params)
                .ok()
                .map(ServerNotification::PublishDiagnostics),
            "window/showMessage" => serde_json::from_value(params)
                .ok()
                .map(ServerNotification::ShowMessage),
            "$/progress" => serde_json::from_value(params)
                .ok()
                .map(ServerNotification::Progress),
            "window/logMessage" => {
                if let (Some(server), Some(message)) = (
                    self.servers.get_mut(&key),
                    params.get("message").and_then(Value::as_str),
                ) {
                    server.log.push(message.as_bytes());
                    server.log.push(b"\n");
                }
                None
            }
            _ => None,
        };
        if let Some(notification) = notification {
            self.emit(LspEvent::Notification { key, notification })
                .await;
        }
    }

    async fn timer(&mut self, timer: Timer) {
        match timer {
            Timer::Request {
                key,
                generation,
                id,
            } => {
                let Some(server) = self
                    .servers
                    .get_mut(&key)
                    .filter(|s| s.generation == generation)
                else {
                    return;
                };
                match server.pending.remove(&id) {
                    Some(Pending::Core { id: core_id, .. }) => {
                        server.by_core.remove(&core_id);
                        server.write(&Message::Notification {
                            method: "$/cancelRequest".into(),
                            params: json!({ "id": id }),
                        });
                        let seconds = server.config.request_timeout.as_secs_f64();
                        self.emit(LspEvent::Response {
                            key,
                            id: core_id,
                            result: Err(format!("no response after {seconds} seconds")),
                        })
                        .await;
                    }
                    Some(Pending::Initialize(_)) => {
                        server.phase = Phase::Stopping;
                        server.failure = Some("it did not answer initialize in time".into());
                        if let Some(kill) = server.kill.take() {
                            let _ = kill.send(());
                        }
                    }
                    Some(Pending::Shutdown) | None => {}
                }
            }
            Timer::Restart { key, generation } => {
                let due = self
                    .servers
                    .get(&key)
                    .is_some_and(|s| s.generation == generation && s.phase == Phase::Down);
                if due {
                    self.spawn(&key);
                }
            }
            Timer::Kill { key, generation } => {
                if let Some(server) = self
                    .servers
                    .get_mut(&key)
                    .filter(|s| s.generation == generation)
                    && let Some(kill) = server.kill.take()
                {
                    let _ = kill.send(());
                }
            }
        }
    }

    /// Stops every server as vied exits: `shutdown` and `exit` at once, then a kill for those
    /// still running after the timeout.
    async fn shut_down(&mut self) {
        for server in self.servers.values_mut() {
            if server.phase == Phase::Running {
                let id = server.next_id();
                server.write(&Message::Request {
                    id: RequestId::Number(id),
                    method: "shutdown".into(),
                    params: Value::Null,
                });
                server.write(&Message::Notification {
                    method: "exit".into(),
                    params: Value::Null,
                });
            }
            server.phase = Phase::Stopping;
        }
        let deadline = tokio::time::sleep(SHUTDOWN_TIMEOUT);
        tokio::pin!(deadline);
        while self.servers.values().any(|s| s.kill.is_some()) {
            tokio::select! {
                () = &mut deadline => break,
                event = self.internal_rx.recv() => match event {
                    Some(Internal::Exited { key, generation, .. }) => {
                        if let Some(server) = self
                            .servers
                            .get_mut(&key)
                            .filter(|s| s.generation == generation)
                        {
                            server.kill = None;
                        }
                    }
                    Some(_) => {}
                    None => break,
                },
            }
        }
        for server in self.servers.values_mut() {
            if let Some(kill) = server.kill.take() {
                let _ = kill.send(());
            }
        }
        self.helpers.abort_all();
        // The process tasks kill their processes; give them a moment to do so.
        let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, async {
            while self.tasks.join_next().await.is_some() {}
        })
        .await;
        self.tasks.abort_all();
    }
}

/// The workspace edit a response carries, which must be confined before the core sees it.
/// Confines the edits a response carries to the server's project (design G20): a list of
/// code actions loses those whose edits leave it, and any other edit that leaves it fails the
/// request. An edit that cannot be checked, because the environment is gone, counts as one
/// that leaves.
async fn confine_response(
    envs: &dyn EnvResolver,
    key: &ServerKey,
    response: ClientResponse,
) -> Result<ClientResponse, String> {
    let env = envs.resolve(key.env.clone());
    match response {
        ClientResponse::CodeActions(actions) => {
            let mut kept = Vec::with_capacity(actions.len());
            for action in actions {
                let allowed = match &action {
                    lsp_types::CodeActionOrCommand::CodeAction(lsp_types::CodeAction {
                        edit: Some(edit),
                        ..
                    }) => match &env {
                        Some(env) => confine(env, &key.root, edit).await.is_ok(),
                        None => false,
                    },
                    _ => true,
                };
                if allowed {
                    kept.push(action);
                } else {
                    tracing::info!(server = %key.name, "left out a code action whose edit leaves the project");
                }
            }
            Ok(ClientResponse::CodeActions(kept))
        }
        response => {
            let Some(edit) = edit_of(&response) else {
                return Ok(response);
            };
            let checked = match &env {
                Some(env) => confine(env, &key.root, edit).await,
                None => Err("its environment is not available".to_string()),
            };
            match checked {
                Ok(()) => Ok(response),
                Err(reason) => Err(format!("vied rejected the edit: {reason}")),
            }
        }
    }
}

fn edit_of(response: &ClientResponse) -> Option<&lsp_types::WorkspaceEdit> {
    match response {
        ClientResponse::Edit(edit) => edit.as_ref(),
        ClientResponse::CodeAction(action) => action.edit.as_ref(),
        _ => None,
    }
}

/// How a process ended, for messages.
fn describe(status: crate::env::ProcessStatus) -> String {
    match (status.code, status.signal) {
        (Some(code), _) => format!("exited with code {code}"),
        (None, Some(signal)) => format!("killed by signal {signal}"),
        (None, None) => "exited".to_string(),
    }
}

/// The value of a `workspace/configuration` item: the settings at the section's dotted path,
/// or the whole settings for no section or for the server's own name when the settings do not
/// start with it.
fn configuration(settings: Option<&Value>, server: &str, section: Option<&str>) -> Value {
    let Some(settings) = settings else {
        return Value::Null;
    };
    let Some(section) = section.filter(|s| !s.is_empty()) else {
        return settings.clone();
    };
    let mut value = Some(settings);
    for part in section.split('.') {
        value = value.and_then(|v| v.get(part));
    }
    match value {
        Some(found) => found.clone(),
        None => {
            let first = section.split('.').next().unwrap_or(section);
            if first == server && settings.get(first).is_none() {
                let mut value = Some(settings);
                for part in section.split('.').skip(1) {
                    value = value.and_then(|v| v.get(part));
                }
                value.cloned().unwrap_or(Value::Null)
            } else {
                Value::Null
            }
        }
    }
}

/// The name of a workspace folder: the root's last component.
fn folder_name(root: &EnvPath) -> String {
    root.file_name()
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .unwrap_or_else(|| root.to_string())
}

/// The parameters of `initialize`: what vied can do (design §11.3–§11.5).
fn initialize_params(key: &ServerKey, config: &ServerConfig) -> Value {
    let root = path_to_uri(&key.root).map(|uri| uri.as_str().to_string());
    let folders = root.as_ref().map_or(
        Value::Null,
        |uri| json!([{ "uri": uri, "name": folder_name(&key.root) }]),
    );
    json!({
        "processId": std::process::id(),
        "clientInfo": { "name": "vied", "version": env!("CARGO_PKG_VERSION") },
        "rootUri": root,
        "rootPath": key.root.to_string(),
        "workspaceFolders": folders,
        "initializationOptions": config.initialization_options.clone(),
        "capabilities": {
            "general": { "positionEncodings": ["utf-8", "utf-16"] },
            "textDocument": {
                "synchronization": { "didSave": true, "willSave": false, "dynamicRegistration": false },
                "hover": { "contentFormat": ["markdown", "plaintext"] },
                "signatureHelp": {
                    "signatureInformation": {
                        "documentationFormat": ["markdown", "plaintext"],
                        "parameterInformation": { "labelOffsetSupport": true },
                        "activeParameterSupport": true,
                    },
                },
                "completion": {
                    "completionItem": {
                        "snippetSupport": false,
                        "documentationFormat": ["markdown", "plaintext"],
                        "resolveSupport": { "properties": ["documentation", "detail"] },
                        "labelDetailsSupport": true,
                    },
                    "contextSupport": true,
                },
                "definition": { "linkSupport": true },
                "declaration": { "linkSupport": true },
                "typeDefinition": { "linkSupport": true },
                "implementation": { "linkSupport": true },
                "references": {},
                "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
                "codeAction": {
                    "codeActionLiteralSupport": {
                        "codeActionKind": { "valueSet": [
                            "", "quickfix", "refactor", "refactor.extract", "refactor.inline",
                            "refactor.rewrite", "source", "source.organizeImports",
                        ] },
                    },
                    "resolveSupport": { "properties": ["edit"] },
                    "isPreferredSupport": true,
                },
                "formatting": {},
                "rangeFormatting": {},
                "rename": { "prepareSupport": false },
                "publishDiagnostics": { "relatedInformation": false, "versionSupport": true },
                "diagnostic": { "dynamicRegistration": false },
            },
            "workspace": {
                "applyEdit": true,
                "workspaceEdit": {
                    "documentChanges": true,
                    "resourceOperations": [],
                    "failureHandling": "abort",
                },
                "configuration": true,
                "didChangeConfiguration": { "dynamicRegistration": false },
                "didChangeWatchedFiles": {
                    "dynamicRegistration": key.env == crate::core::location::EnvId::Local,
                    "relativePatternSupport": true,
                },
                "symbol": {},
                "executeCommand": {},
                "workspaceFolders": true,
            },
            "window": {
                "workDoneProgress": true,
                "showMessage": { "messageActionItem": { "additionalPropertiesSupport": false } },
            },
        },
    })
}

/// Reads and parses a server's output, reporting each message, until it ends or fails.
async fn read_messages(
    stdout: ChildOutput,
    key: ServerKey,
    generation: u64,
    limit: usize,
    internal: mpsc::Sender<Internal>,
) {
    let mut reader = BufReader::new(stdout);
    loop {
        let event = match read_body(&mut reader, limit).await {
            Ok(Some(body)) => match Message::parse(&body) {
                Ok(message) => Internal::Message {
                    key: key.clone(),
                    generation,
                    message,
                },
                Err(error) => {
                    // One bad message is skipped; the connection goes on.
                    tracing::debug!(server = %key.name, %error, "skipped an invalid message");
                    continue;
                }
            },
            Ok(None) => return,
            Err(error) => Internal::ReadFailed {
                key: key.clone(),
                generation,
                error: error.to_string(),
            },
        };
        let failed = matches!(event, Internal::ReadFailed { .. });
        if internal.send(event).await.is_err() || failed {
            return;
        }
    }
}

/// Reads a server's standard error and passes it on in chunks, for the log buffer and the log
/// file.
async fn read_stderr(
    mut stderr: ChildOutput,
    key: ServerKey,
    generation: u64,
    internal: mpsc::Sender<Internal>,
) {
    let mut chunk = vec![0u8; STDERR_CHUNK];
    loop {
        let read = match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        let data = chunk.get(..read).unwrap_or_default().to_vec();
        tracing::debug!(server = %key.name, bytes = read, "language server standard error");
        let event = Internal::Stderr {
            key: key.clone(),
            generation,
            data,
        };
        if internal.send(event).await.is_err() {
            return;
        }
    }
}

/// Writes framed messages to a server until its queue closes or the write fails.
async fn write_messages(mut stdin: ChildStdin, mut queue: mpsc::Receiver<Vec<u8>>) {
    while let Some(frame) = queue.recv().await {
        if stdin.write_all(&frame).await.is_err() || stdin.flush().await.is_err() {
            return;
        }
    }
    let _ = stdin.shutdown().await;
}

#[cfg(test)]
mod tests;
