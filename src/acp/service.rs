//! The ACP service's manager (design §16, plan M8.1, M8.3).
//!
//! One task owns every agent. For each it starts a process through the project's environment,
//! in the project root and a process group of its own, and four small tasks: one writes
//! messages from a bounded queue to the agent's input, one reads and parses its output, one
//! keeps the end of its standard error for `:Agent log`, and one waits for the process to exit
//! or kills it. They report to the manager over one channel, each event tagged with the run's
//! generation, so that events of an earlier run of a restarted session are ignored.
//!
//! The manager initializes the agent and opens its session, matches responses to requests,
//! fails requests other than prompts that time out, resolves the paths of file requests
//! before the core sees them (design G20), reads files that no buffer holds, and runs the
//! commands of the agent's terminals once the core has allowed them, answering the agent's
//! questions about them itself.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

use agent_client_protocol_schema::ProtocolVersion;
use agent_client_protocol_schema::v1 as acp;
use futures::StreamExt;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tokio_util::time::DelayQueue;

use super::convert;
use super::place::{normalize, place};
use super::transport::{frame, read_line};
use crate::core::agent::config::{AgentConfig, LOG_LIMIT};
use crate::core::agent::protocol::{
    AgentCommand, AgentEvent, AgentInfo, AgentMode, AgentRequest, Reply, RequestId, SessionId,
    StartRequest, StopReason, TerminalSpec, select_lines,
};
use crate::core::event::ServiceMessage;
use crate::core::location::{EnvId, EnvPath};
use crate::env::{
    ChildOutput, ChildStdin, CommandSpec, EnvErrorKind, EnvHandle, EnvResolver, ProcessGroup,
    ProcessStatus, StdioSpec,
};
use crate::lsp::jsonrpc::{INVALID_PARAMS, METHOD_NOT_FOUND, Message, ResponseError};

/// How many commands from the core wait for the service.
pub const COMMAND_QUEUE: usize = 1024;

/// How many requests of the agents may wait for the core's answer at once, all agents
/// together; more are refused at once, so that an agent cannot fill the user's questions.
pub(super) const MAX_FORWARDED: usize = 256;

/// The room in the command queue kept for the commands that answer an agent's request, or stop,
/// cancel, or sign in one (review M8 H-5): the answers fit, as at most [`MAX_FORWARDED`]
/// requests wait for them, and the user's own commands have the rest.
pub(super) const RESERVED: usize = MAX_FORWARDED + 64;

/// How many messages wait to be written to one agent.
const WRITE_QUEUE: usize = 512;

/// How long signing in through the agent (`authenticate`) may take: it may wait for the user
/// in a browser.
const AUTH_TIMEOUT: Duration = Duration::from_secs(600);

/// How long agents and commands have to exit when guru stops.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// How much of a process's output one read takes.
const CHUNK: usize = 8 * 1024;

/// How much of the end of an agent's standard error is shown when it exits.
const STDERR_SHOWN: usize = 2048;

/// The JSON-RPC error code of ACP for "authentication required".
const AUTH_REQUIRED: i64 = -32000;

/// The JSON-RPC error code of an internal error, for requests guru could not carry out.
const INTERNAL_ERROR: i64 = -32603;

/// The handle the dispatcher sends commands through.
#[derive(Debug, Clone)]
pub struct AcpService {
    commands: mpsc::Sender<AgentCommand>,
}

impl AcpService {
    /// Starts the service; it stops when `cancel` fires, after it has stopped its agents.
    #[must_use]
    pub fn start(
        envs: Arc<dyn EnvResolver>,
        services: mpsc::Sender<ServiceMessage>,
        cancel: CancellationToken,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        let (commands, receiver) = mpsc::channel(COMMAND_QUEUE);
        let (internal_tx, internal_rx) = mpsc::channel(COMMAND_QUEUE);
        let manager = Manager {
            envs,
            services,
            internal_tx,
            internal_rx,
            timers: DelayQueue::new(),
            agents: HashMap::new(),
            generation: 0,
            helpers: JoinSet::new(),
            tasks: JoinSet::new(),
        };
        let handle = tokio::spawn(manager.run(receiver, cancel));
        (Self { commands }, handle)
    }

    /// Queues a command without waiting; gives it back if the queue is full or the service
    /// has stopped. Room is kept for the commands that answer an agent's request or stop,
    /// cancel, or sign in an agent, so that they are queued while others are refused; all
    /// keep their order.
    ///
    /// # Errors
    ///
    /// Returns the command if it could not be queued.
    pub fn send(&self, command: AgentCommand) -> Result<(), Box<AgentCommand>> {
        if !urgent(&command) && self.commands.capacity() <= RESERVED {
            return Err(Box::new(command));
        }
        self.commands
            .try_send(command)
            .map_err(|e| Box::new(e.into_inner()))
    }
}

/// Whether a command answers an agent's request, which waits for it, or stops, cancels, or
/// signs in an agent.
fn urgent(command: &AgentCommand) -> bool {
    matches!(
        command,
        AgentCommand::Reply { .. }
            | AgentCommand::ReadFile { .. }
            | AgentCommand::RunTerminal { .. }
            | AgentCommand::Cancel { .. }
            | AgentCommand::Stop { .. }
            | AgentCommand::Authenticate { .. }
    )
}

/// The end of a stream of bytes, at most `limit` of them.
#[derive(Debug)]
struct Tail {
    bytes: VecDeque<u8>,
    limit: usize,
    dropped: bool,
}

impl Tail {
    fn new(limit: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            limit,
            dropped: false,
        }
    }

    fn push(&mut self, data: &[u8]) {
        self.bytes.extend(data);
        let excess = self.bytes.len().saturating_sub(self.limit);
        if excess > 0 {
            self.dropped = true;
            self.bytes.drain(..excess);
        }
    }

    /// The text, decoded; a character cut at the start is left out.
    fn text(&self) -> String {
        let (a, b) = self.bytes.as_slices();
        let mut all = Vec::with_capacity(self.bytes.len());
        all.extend_from_slice(a);
        all.extend_from_slice(b);
        let start = if self.dropped {
            all.iter()
                .position(|&b| (b as i8) >= -0x40)
                .unwrap_or(all.len())
        } else {
            0
        };
        String::from_utf8_lossy(all.get(start..).unwrap_or_default()).into_owned()
    }

    /// The last `n` bytes or fewer, decoded.
    fn end(&self, n: usize) -> String {
        let mut tail = Tail::new(n);
        let (a, b) = self.bytes.as_slices();
        tail.push(a);
        tail.push(b);
        tail.dropped |= self.dropped;
        tail.text()
    }
}

/// Decodes a chunk of output that may end inside a character: the bytes of an unfinished
/// character are kept in `carry` for the next chunk.
fn decode(carry: &mut Vec<u8>, data: &[u8]) -> String {
    carry.extend_from_slice(data);
    let valid = match std::str::from_utf8(carry) {
        Ok(_) => carry.len(),
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        Err(_) => carry.len(),
    };
    let rest = carry.split_off(valid);
    let text = String::from_utf8_lossy(carry).into_owned();
    *carry = rest;
    text
}

/// Where an agent is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Its process is being started.
    Spawning,
    /// It was asked `initialize`.
    Initializing,
    /// Its session is being opened.
    Opening,
    /// It wants the user to sign in.
    NeedsAuth,
    /// It was asked `authenticate`.
    Authenticating,
    /// Its session is open.
    Ready,
    /// Its process is gone.
    Down,
}

/// A request to an agent, waiting for its response.
#[derive(Debug)]
enum Pending {
    Initialize,
    Open { method: &'static str },
    Authenticate,
    Prompt { turn: u64 },
    SetMode { mode: String },
}

/// One of an agent's terminals: a command, and its output.
#[derive(Debug)]
struct Terminal {
    output: Tail,
    carry: Vec<u8>,
    exit: Option<(Option<u32>, Option<String>)>,
    kill: Option<oneshot::Sender<()>>,
    waiters: Vec<RequestId>,
}

impl Terminal {
    fn exit_status(&self) -> Option<acp::TerminalExitStatus> {
        self.exit.as_ref().map(|(code, signal)| {
            acp::TerminalExitStatus::new()
                .exit_code(*code)
                .signal(signal.clone())
        })
    }
}

#[derive(Debug)]
struct Agent {
    config: Arc<AgentConfig>,
    env: EnvId,
    root: EnvPath,
    resume: Option<String>,
    generation: u64,
    phase: Phase,
    writer: Option<mpsc::Sender<Vec<u8>>>,
    kill: Option<CancellationToken>,
    /// The agent stopped reading its input, so that a message to it could not be queued; it
    /// is stopped (review M8 L-3).
    stalled: std::sync::atomic::AtomicBool,
    next_id: i64,
    pending: HashMap<i64, Pending>,
    /// Requests from the agent that the core answers.
    forwarded: HashSet<RequestId>,
    session: Option<acp::SessionId>,
    init: Option<acp::InitializeResponse>,
    log: Tail,
    terminals: HashMap<String, Terminal>,
    next_terminal: u64,
    /// Why the connection failed or the start did, for the message when it exits.
    failure: Option<String>,
    started: bool,
    stopping: bool,
}

impl Agent {
    fn new(start: &StartRequest, generation: u64) -> Self {
        Self {
            config: Arc::clone(&start.config),
            env: start.env.clone(),
            root: normalize(&start.root),
            resume: start.resume.clone(),
            generation,
            phase: Phase::Spawning,
            writer: None,
            kill: None,
            stalled: std::sync::atomic::AtomicBool::new(false),
            next_id: 0,
            pending: HashMap::new(),
            forwarded: HashSet::new(),
            session: None,
            init: None,
            log: Tail::new(LOG_LIMIT),
            terminals: HashMap::new(),
            next_terminal: 0,
            failure: None,
            started: false,
            stopping: false,
        }
    }

    /// Queues a message for the agent; `false` if the queue is full or the agent gone. An
    /// agent whose queue is full does not read its input, and a message lost to it, such as an
    /// answer it waits for, would leave it waiting: it is stopped.
    fn write(&self, message: &Message) -> bool {
        let Some(writer) = self.writer.as_ref() else {
            return false;
        };
        match writer.try_send(frame(message)) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!(agent = %self.config.name, "the agent does not read its input");
                self.stalled
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                if let Some(kill) = &self.kill {
                    kill.cancel();
                }
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    fn respond(&self, id: RequestId, result: Result<Value, ResponseError>) {
        self.write(&Message::Response {
            id: Some(id),
            result,
        });
    }

    fn next_id(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id
    }

    fn embedded_context(&self) -> bool {
        self.init
            .as_ref()
            .is_some_and(|i| i.agent_capabilities.prompt_capabilities.embedded_context)
    }

    fn kill_terminals(&mut self) {
        for terminal in self.terminals.values_mut() {
            if let Some(kill) = terminal.kill.take() {
                let _ = kill.send(());
            }
        }
    }
}

/// What the tasks of an agent and the helper tasks tell the manager.
enum Internal {
    Spawned {
        session: SessionId,
        generation: u64,
        writer: mpsc::Sender<Vec<u8>>,
        kill: CancellationToken,
    },
    SpawnFailed {
        session: SessionId,
        generation: u64,
        error: String,
    },
    Message {
        session: SessionId,
        generation: u64,
        message: Message,
    },
    ReadFailed {
        session: SessionId,
        generation: u64,
        error: String,
    },
    Stderr {
        session: SessionId,
        generation: u64,
        data: Vec<u8>,
    },
    Exited {
        session: SessionId,
        generation: u64,
        status: String,
    },
    /// A request whose paths are resolved, for the core.
    Forward {
        session: SessionId,
        generation: u64,
        id: RequestId,
        request: Box<AgentRequest>,
    },
    /// The answer to a request from the agent, found by a helper task.
    Answer {
        session: SessionId,
        generation: u64,
        id: RequestId,
        result: Result<Value, ResponseError>,
    },
    TerminalSpawned {
        session: SessionId,
        generation: u64,
        terminal: String,
        id: RequestId,
        kill: oneshot::Sender<()>,
        command: String,
    },
    TerminalFailed {
        session: SessionId,
        generation: u64,
        terminal: String,
        id: RequestId,
        error: String,
    },
    TerminalOutput {
        session: SessionId,
        generation: u64,
        terminal: String,
        data: Vec<u8>,
    },
    TerminalExited {
        session: SessionId,
        generation: u64,
        terminal: String,
        status: Result<ProcessStatus, String>,
    },
}

/// A request that may time out.
#[derive(Debug, Clone, Copy)]
struct Timer {
    session: SessionId,
    generation: u64,
    id: i64,
}

struct Manager {
    envs: Arc<dyn EnvResolver>,
    services: mpsc::Sender<ServiceMessage>,
    internal_tx: mpsc::Sender<Internal>,
    internal_rx: mpsc::Receiver<Internal>,
    timers: DelayQueue<Timer>,
    agents: HashMap<SessionId, Agent>,
    generation: u64,
    /// Path checks and file reads.
    helpers: JoinSet<()>,
    /// The tasks of the agents' and terminals' processes.
    tasks: JoinSet<()>,
}

/// The value of a response, as JSON.
fn to_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or_default()
}

/// An error for a response.
fn error(code: i64, message: impl Into<String>) -> ResponseError {
    ResponseError {
        code,
        message: message.into(),
        data: None,
    }
}

/// The parameters of a request, read as `T`.
fn params<T: DeserializeOwned>(params: Value) -> Result<T, ResponseError> {
    serde_json::from_value(params)
        .map_err(|e| error(INVALID_PARAMS, format!("invalid parameters: {e}")))
}

/// How a process ended, for messages.
fn describe(status: ProcessStatus) -> String {
    match (status.code, status.signal) {
        (Some(code), _) => format!("exited with code {code}"),
        (None, Some(signal)) => format!("killed by signal {signal}"),
        (None, None) => "exited".to_string(),
    }
}

/// An absolute path an agent sent, with `.` and `..` taken out.
fn agent_path(path: &std::path::Path) -> Result<EnvPath, ResponseError> {
    EnvPath::from_local(path)
        .map(|p| normalize(&p))
        .map_err(|_| error(INVALID_PARAMS, "the path is not absolute"))
}

impl Manager {
    async fn run(mut self, mut commands: mpsc::Receiver<AgentCommand>, cancel: CancellationToken) {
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

    async fn emit(&self, event: AgentEvent) {
        // The editor is gone if this fails, and nothing waits for the event then.
        let _ = self
            .services
            .send(ServiceMessage::Agent(Box::new(event)))
            .await;
    }

    fn env_of(&self, session: SessionId) -> Option<EnvHandle> {
        let agent = self.agents.get(&session)?;
        self.envs.resolve(agent.env.clone())
    }

    async fn command(&mut self, command: AgentCommand) {
        let session = command.session();
        match command {
            AgentCommand::Start { start, .. } => self.start(session, &start).await,
            AgentCommand::Authenticate { method, .. } => self.authenticate(session, method).await,
            AgentCommand::Prompt { turn, blocks, .. } => {
                let Some(agent) = self.agents.get_mut(&session) else {
                    let result = Err("the agent is not running".to_string());
                    self.emit(AgentEvent::TurnEnded {
                        session,
                        turn,
                        result,
                    })
                    .await;
                    return;
                };
                let busy = agent
                    .pending
                    .values()
                    .any(|p| matches!(p, Pending::Prompt { .. }));
                let refusal = match (&agent.session, agent.phase, busy) {
                    (_, _, true) => Some("a turn is already running"),
                    (Some(_), Phase::Ready, false) => None,
                    _ => Some("the agent is not ready"),
                };
                if let Some(refusal) = refusal {
                    let result = Err(refusal.to_string());
                    self.emit(AgentEvent::TurnEnded {
                        session,
                        turn,
                        result,
                    })
                    .await;
                    return;
                }
                let blocks = convert::prompt(&blocks, agent.embedded_context());
                let Some(session_id) = agent.session.clone() else {
                    return;
                };
                let request = acp::PromptRequest::new(session_id, blocks);
                let sent = self.request(session, "session/prompt", to_value(&request), None);
                match sent {
                    Some(id) => {
                        if let Some(agent) = self.agents.get_mut(&session) {
                            agent.pending.insert(id, Pending::Prompt { turn });
                        }
                    }
                    None => {
                        let result = Err("the agent is not reading its input".to_string());
                        self.emit(AgentEvent::TurnEnded {
                            session,
                            turn,
                            result,
                        })
                        .await;
                    }
                }
            }
            AgentCommand::Cancel { .. } => {
                if let Some(agent) = self.agents.get(&session)
                    && let Some(session_id) = agent.session.clone()
                {
                    agent.write(&Message::Notification {
                        method: "session/cancel".into(),
                        params: to_value(&acp::CancelNotification::new(session_id)),
                    });
                }
            }
            AgentCommand::SetMode { mode, .. } => {
                let Some(session_id) = self
                    .agents
                    .get(&session)
                    .filter(|a| a.phase == Phase::Ready)
                    .and_then(|a| a.session.clone())
                else {
                    let text = "the agent is not ready".to_string();
                    self.emit(AgentEvent::Notice { session, text }).await;
                    return;
                };
                let request = acp::SetSessionModeRequest::new(session_id, mode.clone());
                let timeout = self.agents.get(&session).map(|a| a.config.request_timeout);
                if let Some(id) =
                    self.request(session, "session/set_mode", to_value(&request), timeout)
                    && let Some(agent) = self.agents.get_mut(&session)
                {
                    agent.pending.insert(id, Pending::SetMode { mode });
                }
            }
            AgentCommand::Reply { id, reply, .. } => {
                let Some(agent) = self.agents.get_mut(&session) else {
                    return;
                };
                if !agent.forwarded.remove(&id) {
                    return;
                }
                let result = match reply {
                    Reply::Permission(Some(option)) => {
                        Ok(to_value(&acp::RequestPermissionResponse::new(
                            acp::RequestPermissionOutcome::Selected(
                                acp::SelectedPermissionOutcome::new(option),
                            ),
                        )))
                    }
                    Reply::Permission(None) => Ok(to_value(&acp::RequestPermissionResponse::new(
                        acp::RequestPermissionOutcome::Cancelled,
                    ))),
                    Reply::Content(text) => Ok(to_value(&acp::ReadTextFileResponse::new(text))),
                    Reply::Written => Ok(to_value(&acp::WriteTextFileResponse::new())),
                    Reply::Error(message) => Err(error(INTERNAL_ERROR, message)),
                };
                agent.respond(id, result);
            }
            AgentCommand::ReadFile {
                id,
                path,
                line,
                limit,
                ..
            } => self.read_file(session, id, path, line, limit),
            AgentCommand::RunTerminal { id, terminal, .. } => {
                self.run_terminal(session, id, *terminal);
            }
            AgentCommand::Stop { .. } => {
                if let Some(agent) = self.agents.get_mut(&session) {
                    agent.stopping = true;
                    agent.kill_terminals();
                    if let Some(kill) = agent.kill.take() {
                        kill.cancel();
                    }
                }
            }
            AgentCommand::ReadLog { .. } => {
                let text = self
                    .agents
                    .get(&session)
                    .map(|a| a.log.text())
                    .unwrap_or_default();
                self.emit(AgentEvent::Log { session, text }).await;
            }
        }
    }

    /// Sends a request to an agent, with a timeout if one is given; its id, or `None` if it
    /// could not be queued.
    fn request(
        &mut self,
        session: SessionId,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Option<i64> {
        let agent = self.agents.get_mut(&session)?;
        let id = agent.next_id();
        let written = agent.write(&Message::Request {
            id: RequestId::Number(id),
            method: method.to_string(),
            params,
        });
        if !written {
            return None;
        }
        if let Some(timeout) = timeout {
            let generation = agent.generation;
            self.timers.insert(
                Timer {
                    session,
                    generation,
                    id,
                },
                timeout,
            );
        }
        Some(id)
    }

    /// Starts an agent's process for a session; an earlier run of the session must have
    /// ended.
    async fn start(&mut self, session: SessionId, start: &StartRequest) {
        // A run being stopped (`:Agent restart`) is replaced: its events, of an older
        // generation, are ignored from now on.
        if self
            .agents
            .get(&session)
            .is_some_and(|a| a.phase != Phase::Down && !a.stopping)
        {
            let text = "the agent is already running".to_string();
            self.emit(AgentEvent::Notice { session, text }).await;
            return;
        }
        self.generation += 1;
        let generation = self.generation;
        let agent = Agent::new(start, generation);
        let config = Arc::clone(&agent.config);
        let root = agent.root.clone();
        let env_id = agent.env.clone();
        self.agents.insert(session, agent);
        let envs = Arc::clone(&self.envs);
        let internal = self.internal_tx.clone();
        self.tasks.spawn(async move {
            let Some(env) = envs.resolve(env_id) else {
                let _ = internal
                    .send(Internal::SpawnFailed {
                        session,
                        generation,
                        error: "the project's environment is not available".into(),
                    })
                    .await;
                return;
            };
            run_agent(&env, &config, root, session, generation, internal).await;
        });
    }

    async fn authenticate(&mut self, session: SessionId, method: String) {
        let Some(agent) = self.agents.get_mut(&session) else {
            return;
        };
        if agent.phase != Phase::NeedsAuth {
            return;
        }
        let terminal = agent.init.as_ref().is_some_and(|init| {
            init.auth_methods.iter().any(|m| match m {
                acp::AuthMethod::Terminal(t) => *t.id.0 == *method,
                _ => false,
            })
        });
        if terminal {
            // The method ran in a terminal, the agent's own program signing in (ACP terminal
            // authentication): the session is opened again.
            self.open_session(session).await;
            return;
        }
        agent.phase = Phase::Authenticating;
        let request = acp::AuthenticateRequest::new(method);
        match self.request(
            session,
            "authenticate",
            to_value(&request),
            Some(AUTH_TIMEOUT),
        ) {
            Some(id) => {
                if let Some(agent) = self.agents.get_mut(&session) {
                    agent.pending.insert(id, Pending::Authenticate);
                }
            }
            None => {
                self.fail_start(session, "the agent is not reading its input")
                    .await
            }
        }
    }

    /// Opens the agent's session: continues the one to resume if the agent can, else starts
    /// a new one.
    async fn open_session(&mut self, session: SessionId) {
        let Some(agent) = self.agents.get_mut(&session) else {
            return;
        };
        agent.phase = Phase::Opening;
        let cwd = agent.root.to_local();
        let caps = agent.init.as_ref().map(|i| &i.agent_capabilities);
        let load = caps.is_some_and(|c| c.load_session);
        let resume = caps.is_some_and(|c| c.session_capabilities.resume.is_some());
        let timeout = Some(agent.config.request_timeout);
        let (method, params) = match agent.resume.clone() {
            Some(id) if load => (
                "session/load",
                to_value(&acp::LoadSessionRequest::new(id, cwd)),
            ),
            Some(id) if resume => (
                "session/resume",
                to_value(&acp::ResumeSessionRequest::new(id, cwd)),
            ),
            _ => ("session/new", to_value(&acp::NewSessionRequest::new(cwd))),
        };
        match self.request(session, method, params, timeout) {
            Some(id) => {
                if let Some(agent) = self.agents.get_mut(&session) {
                    if method != "session/new" {
                        // A loaded session's updates name it before it answers.
                        agent.session = agent.resume.clone().map(acp::SessionId::new);
                    }
                    agent.pending.insert(id, Pending::Open { method });
                }
            }
            None => {
                self.fail_start(session, "the agent is not reading its input")
                    .await
            }
        }
    }

    /// Reports that an agent could not start, and stops it.
    async fn fail_start(&mut self, session: SessionId, error: &str) {
        if let Some(agent) = self.agents.get_mut(&session) {
            agent.failure = Some(error.to_string());
            if let Some(kill) = agent.kill.take() {
                kill.cancel();
            }
        }
        self.emit(AgentEvent::StartFailed {
            session,
            error: error.to_string(),
        })
        .await;
    }

    fn read_file(
        &mut self,
        session: SessionId,
        id: RequestId,
        path: EnvPath,
        line: Option<u32>,
        limit: Option<u32>,
    ) {
        let Some(agent) = self.agents.get(&session) else {
            return;
        };
        if !agent.forwarded.contains(&id) {
            return;
        }
        let generation = agent.generation;
        let max = agent.config.message_limit;
        let env = self.env_of(session);
        let internal = self.internal_tx.clone();
        self.helpers.spawn(async move {
            let result = match env {
                None => Err(error(INTERNAL_ERROR, "the environment is not available")),
                Some(env) => read_lines(&env, &path, line, limit, max.max(1))
                    .await
                    .map(|text| to_value(&acp::ReadTextFileResponse::new(text))),
            };
            let _ = internal
                .send(Internal::Answer {
                    session,
                    generation,
                    id,
                    result,
                })
                .await;
        });
    }

    fn run_terminal(&mut self, session: SessionId, id: RequestId, spec: TerminalSpec) {
        let env = self.env_of(session);
        let Some(agent) = self.agents.get_mut(&session) else {
            return;
        };
        if !agent.forwarded.remove(&id) {
            return;
        }
        agent.next_terminal += 1;
        let terminal = format!("term-{}", agent.next_terminal);
        agent.terminals.insert(
            terminal.clone(),
            Terminal {
                output: Tail::new(spec.output_limit),
                carry: Vec::new(),
                exit: None,
                kill: None,
                waiters: Vec::new(),
            },
        );
        let generation = agent.generation;
        let internal = self.internal_tx.clone();
        self.tasks.spawn(async move {
            let Some(env) = env else {
                let _ = internal
                    .send(Internal::TerminalFailed {
                        session,
                        generation,
                        terminal,
                        id,
                        error: "the environment is not available".into(),
                    })
                    .await;
                return;
            };
            run_terminal(&env, spec, session, generation, terminal, id, internal).await;
        });
    }

    async fn internal(&mut self, event: Internal) {
        match event {
            Internal::Spawned {
                session,
                generation,
                writer,
                kill,
            } => {
                let Some(agent) = self.current(session, generation) else {
                    kill.cancel();
                    return;
                };
                agent.writer = Some(writer);
                agent.kill = Some(kill);
                if agent.stopping {
                    if let Some(kill) = agent.kill.take() {
                        kill.cancel();
                    }
                    return;
                }
                agent.phase = Phase::Initializing;
                let timeout = Some(agent.config.request_timeout);
                let capabilities = acp::ClientCapabilities::new()
                    .fs(acp::FileSystemCapabilities::new()
                        .read_text_file(true)
                        .write_text_file(true))
                    .terminal(true)
                    .auth(acp::AuthCapabilities::new().terminal(true));
                let request = acp::InitializeRequest::new(ProtocolVersion::V1)
                    .client_capabilities(capabilities)
                    .client_info(
                        acp::Implementation::new("guru", env!("CARGO_PKG_VERSION")).title("guru"),
                    );
                match self.request(session, "initialize", to_value(&request), timeout) {
                    Some(id) => {
                        if let Some(agent) = self.agents.get_mut(&session) {
                            agent.pending.insert(id, Pending::Initialize);
                        }
                    }
                    None => {
                        self.fail_start(session, "the agent is not reading its input")
                            .await
                    }
                }
            }
            Internal::SpawnFailed {
                session,
                generation,
                error,
            } => {
                let Some(agent) = self.current(session, generation) else {
                    return;
                };
                agent.phase = Phase::Down;
                agent.failure = Some(error.clone());
                self.emit(AgentEvent::StartFailed { session, error }).await;
            }
            Internal::Message {
                session,
                generation,
                message,
            } => {
                if self.current(session, generation).is_some() {
                    self.message(session, message).await;
                }
            }
            Internal::ReadFailed {
                session,
                generation,
                error,
            } => {
                // The connection cannot go on (design G28): the agent is stopped.
                let Some(agent) = self.current(session, generation) else {
                    return;
                };
                tracing::info!(agent = %agent.config.name, %error, "the agent's output is invalid");
                agent.failure = Some(error);
                if let Some(kill) = agent.kill.take() {
                    kill.cancel();
                }
            }
            Internal::Stderr {
                session,
                generation,
                data,
            } => {
                if let Some(agent) = self.current(session, generation) {
                    agent.log.push(&data);
                }
            }
            Internal::Exited {
                session,
                generation,
                status,
            } => self.exited(session, generation, status).await,
            Internal::Forward {
                session,
                generation,
                id,
                request,
            } => {
                let forwarded = self
                    .current(session, generation)
                    .is_some_and(|a| a.forwarded.contains(&id));
                if forwarded {
                    self.emit(AgentEvent::Request {
                        session,
                        id,
                        request,
                    })
                    .await;
                }
            }
            Internal::Answer {
                session,
                generation,
                id,
                result,
            } => {
                if let Some(agent) = self.current(session, generation)
                    && agent.forwarded.remove(&id)
                {
                    agent.respond(id, result);
                }
            }
            Internal::TerminalSpawned {
                session,
                generation,
                terminal,
                id,
                kill,
                command,
            } => {
                let Some(agent) = self.current(session, generation) else {
                    let _ = kill.send(());
                    return;
                };
                let Some(entry) = agent.terminals.get_mut(&terminal) else {
                    let _ = kill.send(());
                    return;
                };
                if entry.exit.is_none() {
                    entry.kill = Some(kill);
                }
                agent.respond(
                    id,
                    Ok(to_value(&acp::CreateTerminalResponse::new(
                        terminal.clone(),
                    ))),
                );
                self.emit(AgentEvent::TerminalStarted {
                    session,
                    terminal,
                    command,
                })
                .await;
            }
            Internal::TerminalFailed {
                session,
                generation,
                terminal,
                id,
                error: message,
            } => {
                let Some(agent) = self.current(session, generation) else {
                    return;
                };
                agent.terminals.remove(&terminal);
                agent.respond(id, Err(error(INTERNAL_ERROR, message.clone())));
                self.emit(AgentEvent::Notice {
                    session,
                    text: message,
                })
                .await;
            }
            Internal::TerminalOutput {
                session,
                generation,
                terminal,
                data,
            } => {
                let Some(entry) = self
                    .current(session, generation)
                    .and_then(|a| a.terminals.get_mut(&terminal))
                else {
                    return;
                };
                entry.output.push(&data);
                let text = decode(&mut entry.carry, &data);
                if !text.is_empty() {
                    self.emit(AgentEvent::TerminalOutput {
                        session,
                        terminal,
                        text,
                    })
                    .await;
                }
            }
            Internal::TerminalExited {
                session,
                generation,
                terminal,
                status,
            } => {
                let Some(agent) = self.current(session, generation) else {
                    return;
                };
                let Some(entry) = agent.terminals.get_mut(&terminal) else {
                    return;
                };
                let (code, signal, shown) = match status {
                    Ok(status) => (
                        status.code.and_then(|c| u32::try_from(c).ok()),
                        status.signal.map(|s| format!("signal {s}")),
                        describe(status),
                    ),
                    Err(message) => (None, None, message),
                };
                entry.exit = Some((code, signal));
                entry.kill = None;
                let truncated = entry.output.dropped;
                let waiters = std::mem::take(&mut entry.waiters);
                if let Some(status) = entry.exit_status() {
                    for waiter in waiters {
                        let response = acp::WaitForTerminalExitResponse::new(status.clone());
                        agent.respond(waiter, Ok(to_value(&response)));
                    }
                }
                self.emit(AgentEvent::TerminalExited {
                    session,
                    terminal,
                    status: shown,
                    truncated,
                })
                .await;
            }
        }
    }

    /// The session's agent, if `generation` is its current run.
    fn current(&mut self, session: SessionId, generation: u64) -> Option<&mut Agent> {
        self.agents
            .get_mut(&session)
            .filter(|a| a.generation == generation)
    }

    async fn exited(&mut self, session: SessionId, generation: u64, status: String) {
        let Some(agent) = self.current(session, generation) else {
            return;
        };
        let was = agent.phase;
        agent.phase = Phase::Down;
        agent.writer = None;
        agent.kill = None;
        agent.kill_terminals();
        let gone: Vec<RequestId> = agent.forwarded.drain().collect();
        let turns: Vec<u64> = agent
            .pending
            .drain()
            .filter_map(|(_, p)| match p {
                Pending::Prompt { turn } => Some(turn),
                _ => None,
            })
            .collect();
        let stderr = agent.log.end(STDERR_SHOWN);
        let status = match (agent.stopping, &agent.failure) {
            (true, _) => "stopped".to_string(),
            (false, Some(failure)) => format!("{status}: {failure}"),
            (false, None) if agent.stalled.load(std::sync::atomic::Ordering::Relaxed) => {
                format!("{status}: it did not read its input")
            }
            (false, None) => status,
        };
        let failed_start = !agent.started && agent.failure.is_none() && !agent.stopping;
        for id in gone {
            self.emit(AgentEvent::RequestGone { session, id }).await;
        }
        for turn in turns {
            let result = Err("the agent exited".to_string());
            self.emit(AgentEvent::TurnEnded {
                session,
                turn,
                result,
            })
            .await;
        }
        if failed_start && was != Phase::Down {
            let error = format!("the agent {status} before its session opened");
            self.emit(AgentEvent::StartFailed { session, error }).await;
        }
        self.emit(AgentEvent::Exited {
            session,
            status,
            stderr,
        })
        .await;
    }

    async fn message(&mut self, session: SessionId, message: Message) {
        match message {
            Message::Response {
                id: Some(RequestId::Number(id)),
                result,
            } => {
                let pending = self
                    .agents
                    .get_mut(&session)
                    .and_then(|a| a.pending.remove(&id));
                if let Some(pending) = pending {
                    self.response(session, pending, result).await;
                }
            }
            Message::Response { .. } => {}
            Message::Request { id, method, params } => {
                self.agent_request(session, id, &method, params).await;
            }
            Message::Notification { method, params } => {
                if method != "session/update" {
                    return;
                }
                let notification: acp::SessionNotification = match serde_json::from_value(params) {
                    Ok(n) => n,
                    Err(error) => {
                        // An update of a kind this version does not know is skipped.
                        tracing::debug!(%error, "skipped a session update");
                        return;
                    }
                };
                let Some(agent) = self.agents.get(&session) else {
                    return;
                };
                let ours = agent
                    .session
                    .as_ref()
                    .is_some_and(|s| *s == notification.session_id);
                // A session that `session/load` continues replays its conversation before it
                // answers; the core still has it, and would show it twice (review M8 H-4).
                if !ours || agent.phase == Phase::Opening {
                    return;
                }
                if let Some(update) = convert::session_update(&notification.update) {
                    self.emit(AgentEvent::Update {
                        session,
                        update: Box::new(update),
                    })
                    .await;
                }
            }
        }
    }

    async fn response(
        &mut self,
        session: SessionId,
        pending: Pending,
        result: Result<Value, ResponseError>,
    ) {
        match pending {
            Pending::Initialize => {
                let response = match result {
                    Ok(value) => serde_json::from_value::<acp::InitializeResponse>(value),
                    Err(e) => {
                        let error = format!("initialize failed: {}", e.detail());
                        self.fail_start(session, &error).await;
                        return;
                    }
                };
                let response = match response {
                    Ok(response) => response,
                    Err(e) => {
                        let error = format!("the agent's answer to initialize is invalid: {e}");
                        self.fail_start(session, &error).await;
                        return;
                    }
                };
                if response.protocol_version != ProtocolVersion::V1 {
                    let error = format!(
                        "the agent speaks ACP version {}; guru speaks version 1",
                        response.protocol_version.as_u16()
                    );
                    self.fail_start(session, &error).await;
                    return;
                }
                if let Some(agent) = self.agents.get_mut(&session) {
                    agent.init = Some(response);
                }
                self.open_session(session).await;
            }
            Pending::Open { method } => self.opened(session, method, result).await,
            Pending::Authenticate => match result {
                Ok(_) => self.open_session(session).await,
                Err(e) => {
                    let text = format!("signing in failed: {}", e.detail());
                    self.emit(AgentEvent::Notice { session, text }).await;
                    self.need_auth(session, None).await;
                }
            },
            Pending::Prompt { turn } => {
                let result = match result {
                    Ok(value) => serde_json::from_value::<acp::PromptResponse>(value)
                        .map(|r| match r.stop_reason {
                            acp::StopReason::MaxTokens => StopReason::MaxTokens,
                            acp::StopReason::MaxTurnRequests => StopReason::MaxTurnRequests,
                            acp::StopReason::Refusal => StopReason::Refusal,
                            acp::StopReason::Cancelled => StopReason::Cancelled,
                            _ => StopReason::EndTurn,
                        })
                        .map_err(|e| format!("the agent's answer is invalid: {e}")),
                    Err(e) => Err(e.detail()),
                };
                self.emit(AgentEvent::TurnEnded {
                    session,
                    turn,
                    result,
                })
                .await;
            }
            Pending::SetMode { mode } => match result {
                Ok(_) => self.emit(AgentEvent::ModeSet { session, mode }).await,
                Err(e) => {
                    let text = format!("the agent did not change its mode: {}", e.detail());
                    self.emit(AgentEvent::Notice { session, text }).await;
                }
            },
        }
    }

    /// The answer to `session/new`, `session/load`, or `session/resume`.
    async fn opened(
        &mut self,
        session: SessionId,
        method: &'static str,
        result: Result<Value, ResponseError>,
    ) {
        let value = match result {
            Ok(value) => value,
            Err(e) if e.code == AUTH_REQUIRED => {
                self.need_auth(session, Some(e.detail())).await;
                return;
            }
            Err(e) if method != "session/new" => {
                // The earlier session cannot be continued: a new one starts.
                let text = format!(
                    "could not continue the session ({}); a new one starts",
                    e.detail()
                );
                self.emit(AgentEvent::Notice { session, text }).await;
                if let Some(agent) = self.agents.get_mut(&session) {
                    agent.resume = None;
                    agent.session = None;
                }
                self.open_session(session).await;
                return;
            }
            Err(e) => {
                let error = format!("{method} failed: {}", e.detail());
                self.fail_start(session, &error).await;
                return;
            }
        };
        let (session_id, modes) = if method == "session/new" {
            match serde_json::from_value::<acp::NewSessionResponse>(value) {
                Ok(r) => (Some(r.session_id), r.modes),
                Err(e) => {
                    let error = format!("the agent's answer to {method} is invalid: {e}");
                    self.fail_start(session, &error).await;
                    return;
                }
            }
        } else {
            let modes = value
                .get("modes")
                .cloned()
                .and_then(|m| serde_json::from_value::<acp::SessionModeState>(m).ok());
            (None, modes)
        };
        let Some(agent) = self.agents.get_mut(&session) else {
            return;
        };
        if let Some(id) = session_id {
            agent.session = Some(id);
        }
        let Some(id) = agent.session.clone() else {
            return;
        };
        agent.phase = Phase::Ready;
        agent.started = true;
        let caps = agent.init.as_ref().map(|i| &i.agent_capabilities);
        let info = AgentInfo {
            name: agent
                .init
                .as_ref()
                .and_then(|i| i.agent_info.as_ref())
                .map(|i| {
                    let name = i.title.clone().unwrap_or_else(|| i.name.clone());
                    format!("{name} {}", i.version)
                }),
            session_id: id.0.to_string(),
            modes: modes
                .as_ref()
                .map(|m| {
                    m.available_modes
                        .iter()
                        .map(|mode| AgentMode {
                            id: mode.id.0.to_string(),
                            name: mode.name.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            current_mode: modes.as_ref().map(|m| m.current_mode_id.0.to_string()),
            load_session: caps.is_some_and(|c| c.load_session),
            resume_session: caps.is_some_and(|c| c.session_capabilities.resume.is_some()),
            embedded_context: caps.is_some_and(|c| c.prompt_capabilities.embedded_context),
            resumed: method != "session/new",
        };
        self.emit(AgentEvent::Started {
            session,
            info: Box::new(info),
        })
        .await;
    }

    /// Asks the core to have the user sign in, with the agent's methods.
    async fn need_auth(&mut self, session: SessionId, detail: Option<String>) {
        let Some(agent) = self.agents.get_mut(&session) else {
            return;
        };
        let methods = agent
            .init
            .as_ref()
            .map(|i| convert::auth_methods(&i.auth_methods))
            .unwrap_or_default();
        if methods.is_empty() {
            let error = format!(
                "the agent needs a sign-in but offers no way to sign in{}",
                detail.map(|d| format!(": {d}")).unwrap_or_default()
            );
            self.fail_start(session, &error).await;
            return;
        }
        agent.phase = Phase::NeedsAuth;
        let command = std::iter::once(agent.config.command.clone())
            .chain(agent.config.args.iter().cloned())
            .collect();
        self.emit(AgentEvent::AuthRequired {
            session,
            methods,
            command,
        })
        .await;
    }

    async fn agent_request(
        &mut self,
        session: SessionId,
        id: RequestId,
        method: &str,
        value: Value,
    ) {
        let result = self.serve(session, id.clone(), method, value).await;
        if let Err(e) = result
            && let Some(agent) = self.agents.get(&session)
        {
            agent.respond(id, Err(e));
        }
    }

    /// Takes a request from the agent: answers it, forwards it to the core, or fails.
    async fn serve(
        &mut self,
        session: SessionId,
        id: RequestId,
        method: &str,
        value: Value,
    ) -> Result<(), ResponseError> {
        let forwards = matches!(
            method,
            "session/request_permission"
                | "fs/read_text_file"
                | "fs/write_text_file"
                | "terminal/create"
        );
        let waiting: usize = self.agents.values().map(|a| a.forwarded.len()).sum();
        if forwards && waiting >= MAX_FORWARDED {
            return Err(error(
                INTERNAL_ERROR,
                "too many requests wait for the user; try again later",
            ));
        }
        let Some(agent) = self.agents.get(&session) else {
            return Ok(());
        };
        let ours = agent.session.clone();
        let check = |sid: &acp::SessionId| -> Result<(), ResponseError> {
            match &ours {
                Some(s) if s == sid => Ok(()),
                _ => Err(error(INVALID_PARAMS, "unknown session")),
            }
        };
        match method {
            "session/request_permission" => {
                let request: acp::RequestPermissionRequest = params(value)?;
                check(&request.session_id)?;
                let forwarded = AgentRequest::Permission {
                    tool_call: convert::tool_patch(&request.tool_call),
                    options: convert::permission_options(&request.options),
                };
                self.forward(session, id, forwarded).await;
            }
            "fs/read_text_file" => {
                let request: acp::ReadTextFileRequest = params(value)?;
                check(&request.session_id)?;
                let path = agent_path(&request.path)?;
                let (line, limit) = (request.line, request.limit);
                self.forward_placed(session, id, path, move |path, place| {
                    AgentRequest::ReadFile {
                        path,
                        place,
                        line,
                        limit,
                    }
                });
            }
            "fs/write_text_file" => {
                let request: acp::WriteTextFileRequest = params(value)?;
                check(&request.session_id)?;
                let path = agent_path(&request.path)?;
                let content = request.content;
                self.forward_placed(session, id, path, move |path, place| {
                    AgentRequest::WriteFile {
                        path,
                        place,
                        content,
                    }
                });
            }
            "terminal/create" => {
                let request: acp::CreateTerminalRequest = params(value)?;
                check(&request.session_id)?;
                let cwd = request.cwd.as_deref().map(agent_path).transpose()?;
                let forwarded = AgentRequest::CreateTerminal {
                    command: request.command,
                    args: request.args,
                    env: request.env.into_iter().map(|v| (v.name, v.value)).collect(),
                    cwd,
                    output_limit: request.output_byte_limit,
                };
                self.forward(session, id, forwarded).await;
            }
            "terminal/output" => {
                let request: acp::TerminalOutputRequest = params(value)?;
                check(&request.session_id)?;
                let terminal = agent
                    .terminals
                    .get(&*request.terminal_id.0)
                    .ok_or_else(|| error(INVALID_PARAMS, "unknown terminal"))?;
                let response = acp::TerminalOutputResponse::new(
                    terminal.output.text(),
                    terminal.output.dropped,
                )
                .exit_status(terminal.exit_status());
                agent.respond(id, Ok(to_value(&response)));
            }
            "terminal/wait_for_exit" => {
                let request: acp::WaitForTerminalExitRequest = params(value)?;
                check(&request.session_id)?;
                let Some(agent) = self.agents.get_mut(&session) else {
                    return Ok(());
                };
                let terminal = agent
                    .terminals
                    .get_mut(&*request.terminal_id.0)
                    .ok_or_else(|| error(INVALID_PARAMS, "unknown terminal"))?;
                match terminal.exit_status() {
                    Some(status) => {
                        let response = acp::WaitForTerminalExitResponse::new(status);
                        agent.respond(id, Ok(to_value(&response)));
                    }
                    None => terminal.waiters.push(id),
                }
            }
            "terminal/kill" => {
                let request: acp::KillTerminalRequest = params(value)?;
                check(&request.session_id)?;
                let Some(agent) = self.agents.get_mut(&session) else {
                    return Ok(());
                };
                let terminal = agent
                    .terminals
                    .get_mut(&*request.terminal_id.0)
                    .ok_or_else(|| error(INVALID_PARAMS, "unknown terminal"))?;
                if let Some(kill) = terminal.kill.take() {
                    let _ = kill.send(());
                }
                agent.respond(id, Ok(to_value(&acp::KillTerminalResponse::new())));
            }
            "terminal/release" => {
                let request: acp::ReleaseTerminalRequest = params(value)?;
                check(&request.session_id)?;
                let Some(agent) = self.agents.get_mut(&session) else {
                    return Ok(());
                };
                let mut terminal = agent
                    .terminals
                    .remove(&*request.terminal_id.0)
                    .ok_or_else(|| error(INVALID_PARAMS, "unknown terminal"))?;
                if let Some(kill) = terminal.kill.take() {
                    let _ = kill.send(());
                }
                for waiter in terminal.waiters {
                    agent.respond(
                        waiter,
                        Err(error(INVALID_PARAMS, "the terminal was released")),
                    );
                }
                agent.respond(id, Ok(to_value(&acp::ReleaseTerminalResponse::new())));
            }
            _ => {
                return Err(error(
                    METHOD_NOT_FOUND,
                    format!("guru does not support {method}"),
                ));
            }
        }
        Ok(())
    }

    async fn forward(&mut self, session: SessionId, id: RequestId, request: AgentRequest) {
        let Some(agent) = self.agents.get_mut(&session) else {
            return;
        };
        agent.forwarded.insert(id.clone());
        self.emit(AgentEvent::Request {
            session,
            id,
            request: Box::new(request),
        })
        .await;
    }

    /// Resolves where a path lies, then forwards the request made with it.
    fn forward_placed<F>(&mut self, session: SessionId, id: RequestId, path: EnvPath, make: F)
    where
        F: FnOnce(EnvPath, crate::core::agent::protocol::Place) -> AgentRequest + Send + 'static,
    {
        let env = self.env_of(session);
        let Some(agent) = self.agents.get_mut(&session) else {
            return;
        };
        agent.forwarded.insert(id.clone());
        let generation = agent.generation;
        let root = agent.root.clone();
        let internal = self.internal_tx.clone();
        self.helpers.spawn(async move {
            let place = match env {
                Some(env) => place(&env, &root, &path).await,
                None => crate::core::agent::protocol::Place::Outside,
            };
            let request = Box::new(make(path, place));
            let _ = internal
                .send(Internal::Forward {
                    session,
                    generation,
                    id,
                    request,
                })
                .await;
        });
    }

    async fn timer(&mut self, timer: Timer) {
        let Timer {
            session,
            generation,
            id,
        } = timer;
        let Some(agent) = self.current(session, generation) else {
            return;
        };
        let timeout = agent.config.request_timeout;
        let Some(pending) = agent.pending.remove(&id) else {
            return;
        };
        let seconds = timeout.as_secs_f64();
        match pending {
            Pending::Initialize => {
                let error = format!("the agent did not answer initialize within {seconds} s");
                self.fail_start(session, &error).await;
            }
            Pending::Open { method } => {
                let error = format!("the agent did not answer {method} within {seconds} s");
                self.fail_start(session, &error).await;
            }
            Pending::Authenticate => {
                let text = "signing in took too long".to_string();
                self.emit(AgentEvent::Notice { session, text }).await;
                self.need_auth(session, None).await;
            }
            Pending::SetMode { .. } => {
                let text = format!("the agent did not change its mode within {seconds} s");
                self.emit(AgentEvent::Notice { session, text }).await;
            }
            Pending::Prompt { .. } => {}
        }
    }

    /// Stops every agent and command, killing those still running after the timeout.
    async fn shut_down(&mut self) {
        for agent in self.agents.values_mut() {
            agent.stopping = true;
            agent.kill_terminals();
            if let Some(kill) = agent.kill.take() {
                kill.cancel();
            }
        }
        self.helpers.abort_all();
        let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, async {
            while self.tasks.join_next().await.is_some() {}
        })
        .await;
        self.tasks.abort_all();
    }
}

/// Reads lines of a file for `fs/read_text_file`: `limit` lines from line `line` (counted from
/// 1), or all from there. The file is decoded as buffers are, in any encoding they read
/// (review M8 M-3), and read only as far as the lines asked for go; at most `max` bytes are
/// read, so that no more is held than one message to the agent can carry.
pub(super) async fn read_lines(
    env: &EnvHandle,
    path: &EnvPath,
    line: Option<u32>,
    limit: Option<u32>,
    max: usize,
) -> Result<String, ResponseError> {
    let failed = |e: crate::env::EnvError| {
        if e.kind() == EnvErrorKind::NotFound {
            error(-32002, format!("{path} does not exist"))
        } else {
            error(INTERNAL_ERROR, format!("cannot read {path}: {e}"))
        }
    };
    // The lines end at this line break; without a limit, at the end of the file.
    let first = usize::try_from(line.unwrap_or(1).max(1)).unwrap_or(usize::MAX);
    let wanted = limit.map(|n| {
        first
            .saturating_sub(1)
            .saturating_add(usize::try_from(n).unwrap_or(usize::MAX))
    });
    let too_large = || {
        error(
            INTERNAL_ERROR,
            format!(
                "{path}: the lines asked for are not within its first {} MiB, the most one \
                 message carries",
                max >> 20
            ),
        )
    };
    let mut options = crate::files::DecodeOptions::default();
    let mut early = true;
    // A read that stopped in the middle of a UTF-16 character is done again to the end; a
    // file whose byte-order mark names UTF-16 but is not decodes without the mark, as the
    // file service reads it.
    for _ in 0..3 {
        let mut stream = env.read_stream(path).await.map_err(failed)?;
        let mut decoder = crate::files::Decoder::with_options(options);
        let mut read = 0usize;
        let mut complete = true;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(failed)?;
            read = read.saturating_add(chunk.len());
            if read > max {
                return Err(too_large());
            }
            decoder.push(&chunk);
            if early && wanted.is_some_and(|w| decoder.line_breaks() >= w) {
                complete = false;
                break;
            }
        }
        match decoder.finish() {
            Ok(decoded) => {
                let mut text = decoded.text.contents();
                if decoded.metadata.end_of_line || !complete {
                    text.push('\n');
                }
                return Ok(select_lines(&text, line, limit));
            }
            Err(crate::files::DecodeError::MalformedUtf16) if !complete => early = false,
            Err(crate::files::DecodeError::MalformedUtf16) if !options.ignore_bom => {
                options.ignore_bom = true;
            }
            Err(e) => return Err(error(INTERNAL_ERROR, format!("cannot read {path}: {e}"))),
        }
    }
    Err(error(INTERNAL_ERROR, format!("cannot read {path}")))
}

/// Runs an agent's process until it exits or is killed, reporting to the manager.
async fn run_agent(
    env: &EnvHandle,
    config: &AgentConfig,
    root: EnvPath,
    session: SessionId,
    generation: u64,
    internal: mpsc::Sender<Internal>,
) {
    let mut spec = CommandSpec::new(&config.command)
        .args(&config.args)
        .current_dir(root)
        .stdin(StdioSpec::Piped)
        .stdout(StdioSpec::Piped)
        .stderr(StdioSpec::Piped)
        .process_group(ProcessGroup::Own);
    for (name, value) in &config.environment {
        spec = spec.env(OsString::from(name), OsString::from(value));
    }
    let mut child = match env.spawn(&spec).await {
        Ok(child) => child,
        Err(e) => {
            let error = if e.kind() == EnvErrorKind::NotFound {
                match &config.install_hint {
                    Some(hint) => format!("{} is not installed: {hint}", config.command),
                    None => format!("{} is not installed", config.command),
                }
            } else {
                format!("cannot start {}: {e}", config.command)
            };
            let _ = internal
                .send(Internal::SpawnFailed {
                    session,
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
    let kill = CancellationToken::new();
    let killed = kill.clone();
    let spawned = Internal::Spawned {
        session,
        generation,
        writer,
        kill,
    };
    if internal.send(spawned).await.is_err() {
        let _ = child.kill().await;
        return;
    }
    let reader = read_messages(stdout, session, generation, config.message_limit, &internal);
    let errors = read_stderr(stderr, session, generation, &internal);
    let writes = write_messages(stdin, queue);
    let process = async {
        let status = tokio::select! {
            status = child.wait() => match status {
                Ok(status) => describe(status),
                Err(error) => format!("waiting for it failed: {error}"),
            },
            () = killed.cancelled() => {
                let _ = child.kill().await;
                "killed".to_string()
            }
        };
        let _ = internal
            .send(Internal::Exited {
                session,
                generation,
                status,
            })
            .await;
    };
    tokio::join!(reader, errors, writes, process);
}

/// Reads and parses an agent's output, reporting each message, until it ends or fails.
async fn read_messages(
    stdout: ChildOutput,
    session: SessionId,
    generation: u64,
    limit: usize,
    internal: &mpsc::Sender<Internal>,
) {
    let mut reader = BufReader::new(stdout);
    loop {
        let event = match read_line(&mut reader, limit).await {
            Ok(Some(line)) => match Message::parse(&line) {
                Ok(message) => Internal::Message {
                    session,
                    generation,
                    message,
                },
                Err(error) => {
                    // One bad message is skipped; the connection goes on.
                    tracing::debug!(%error, "skipped an invalid message from an agent");
                    continue;
                }
            },
            Ok(None) => return,
            Err(error) => Internal::ReadFailed {
                session,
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

/// Reads an agent's standard error and passes it on in chunks, for `:Agent log`.
async fn read_stderr(
    mut stderr: ChildOutput,
    session: SessionId,
    generation: u64,
    internal: &mpsc::Sender<Internal>,
) {
    let mut chunk = vec![0u8; CHUNK];
    loop {
        let read = match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        let data = chunk.get(..read).unwrap_or_default().to_vec();
        let event = Internal::Stderr {
            session,
            generation,
            data,
        };
        if internal.send(event).await.is_err() {
            return;
        }
    }
}

/// Writes lines to an agent until its queue closes or the write fails.
async fn write_messages(mut stdin: ChildStdin, mut queue: mpsc::Receiver<Vec<u8>>) {
    while let Some(line) = queue.recv().await {
        if stdin.write_all(&line).await.is_err() || stdin.flush().await.is_err() {
            return;
        }
    }
    let _ = stdin.shutdown().await;
}

/// Runs a terminal's command until it exits or is killed, passing its output on.
async fn run_terminal(
    env: &EnvHandle,
    spec: TerminalSpec,
    session: SessionId,
    generation: u64,
    terminal: String,
    id: RequestId,
    internal: mpsc::Sender<Internal>,
) {
    let command = spec.command_line();
    let mut command_spec = CommandSpec::new(&spec.command)
        .args(&spec.args)
        .current_dir(spec.cwd.clone())
        .stdin(StdioSpec::Null)
        .stdout(StdioSpec::Piped)
        .stderr(StdioSpec::Piped)
        .process_group(ProcessGroup::Own);
    for (name, value) in &spec.env {
        command_spec = command_spec.env(OsString::from(name), OsString::from(value));
    }
    let mut child = match env.spawn(&command_spec).await {
        Ok(child) => child,
        Err(e) => {
            let error = if e.kind() == EnvErrorKind::NotFound {
                format!("{} is not installed", spec.command)
            } else {
                format!("cannot run {command}: {e}")
            };
            let _ = internal
                .send(Internal::TerminalFailed {
                    session,
                    generation,
                    terminal,
                    id,
                    error,
                })
                .await;
            return;
        }
    };
    let (kill, killed) = oneshot::channel();
    let spawned = Internal::TerminalSpawned {
        session,
        generation,
        terminal: terminal.clone(),
        id,
        kill,
        command,
    };
    if internal.send(spawned).await.is_err() {
        let _ = child.kill().await;
        return;
    }
    let out = child.take_stdout();
    let err = child.take_stderr();
    let pump = |stream: Option<ChildOutput>| {
        let internal = internal.clone();
        let terminal = terminal.clone();
        async move {
            let Some(mut stream) = stream else {
                return;
            };
            let mut chunk = vec![0u8; CHUNK];
            loop {
                let read = match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => read,
                };
                let data = chunk.get(..read).unwrap_or_default().to_vec();
                let event = Internal::TerminalOutput {
                    session,
                    generation,
                    terminal: terminal.clone(),
                    data,
                };
                if internal.send(event).await.is_err() {
                    return;
                }
            }
        }
    };
    let output = async { tokio::join!(pump(out), pump(err)) };
    let process = async {
        tokio::select! {
            status = child.wait() => status.map_err(|e| format!("waiting for it failed: {e}")),
            _ = killed => {
                let _ = child.kill().await;
                Ok(child.wait().await.unwrap_or(ProcessStatus { code: None, signal: Some(9) }))
            }
        }
    };
    // The output is read to its end before the exit is reported, so that the agent's
    // `terminal/output` after `wait_for_exit` has all of it.
    let ((), status) = async {
        let (_, status) = tokio::join!(output, process);
        ((), status)
    }
    .await;
    let _ = internal
        .send(Internal::TerminalExited {
            session,
            generation,
            terminal,
            status,
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_that_does_not_read_its_input_is_stopped() {
        // Review M8 H-5: a message that did not fit in the queue was lost, an answer the
        // agent waited for among them, and the agent waited for good.
        let start = StartRequest {
            config: Arc::new(AgentConfig::new("fake", "fake-agent", &["acp"])),
            env: EnvId::Local,
            root: EnvPath::new("/p").expect("absolute"),
            resume: None,
        };
        let mut agent = Agent::new(&start, 1);
        let (writer, _queue) = mpsc::channel(1);
        let kill = CancellationToken::new();
        agent.writer = Some(writer);
        agent.kill = Some(kill.clone());
        let message = Message::Notification {
            method: "x".into(),
            params: Value::Null,
        };
        assert!(agent.write(&message));
        assert!(!kill.is_cancelled());
        assert!(!agent.write(&message));
        assert!(kill.is_cancelled());
        assert!(agent.stalled.load(std::sync::atomic::Ordering::Relaxed));
    }
}
