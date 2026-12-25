//! What the core and the ACP service (`crate::acp`) say to each other (design §16, §4.7).
//!
//! The service speaks the Agent Client Protocol: it starts agents, frames and parses
//! messages, matches responses to requests, enforces timeouts and limits, runs the commands
//! of agents' terminals, reads files that no buffer holds, and resolves every path an agent
//! sends to say where it lies (design G20). The core decides everything the user sees or
//! allows: it keeps the transcript, asks for permission, serves buffer text, applies and
//! saves writes, and reviews turns. These types are vied's own, so that the protocol's types
//! stay in the service (design §26).
//!
//! Messages carry conversation text and file contents, which are never logged (design §21):
//! the `Debug` output of these types leaves them out.

use std::fmt;
use std::sync::Arc;

use contracts::*;

use super::config::AgentConfig;
use crate::core::location::{EnvId, EnvPath};

pub use crate::core::lsp::protocol::RequestId;

/// One agent session of vied's: one agent process and the ACP session in it. Numbered from 1,
/// as `:Agent sessions` shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(pub u64);

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// How to start an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartRequest {
    /// The agent.
    pub config: Arc<AgentConfig>,
    /// The environment it runs in: the project's (design D24).
    pub env: EnvId,
    /// The project root: the agent's working directory and its session's `cwd`.
    pub root: EnvPath,
    /// The ACP session to continue (`:Agent restart`), with `session/load` or
    /// `session/resume` if the agent offers either; otherwise a new session starts.
    pub resume: Option<String>,
}

/// One part of a prompt (design §16.3: text plus context attachments).
#[derive(Clone, PartialEq, Eq)]
pub enum PromptBlock {
    /// Text.
    Text(String),
    /// A file, as a link the agent reads itself.
    Link {
        /// The file.
        path: EnvPath,
        /// What the link shows, such as the file name.
        name: String,
    },
    /// A file or some of its lines, with the text embedded.
    Resource {
        /// The file.
        path: EnvPath,
        /// Its lines, from 1, if only some are sent.
        lines: Option<(usize, usize)>,
        /// The text.
        text: String,
    },
}

impl fmt::Debug for PromptBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PromptBlock::Text(text) => write!(f, "Text({} bytes)", text.len()),
            PromptBlock::Link { path, .. } => write!(f, "Link({path})"),
            PromptBlock::Resource { path, lines, text } => {
                write!(f, "Resource({path}, {lines:?}, {} bytes)", text.len())
            }
        }
    }
}

/// The core's answer to a request from an agent.
#[derive(Clone, PartialEq, Eq)]
pub enum Reply {
    /// `session/request_permission`: the option picked, or `None` for "cancelled".
    Permission(Option<String>),
    /// `fs/read_text_file`: the text.
    Content(String),
    /// `fs/write_text_file`: written.
    Written,
    /// An error, with a message for the agent.
    Error(String),
}

impl fmt::Debug for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reply::Permission(option) => write!(f, "Permission({option:?})"),
            Reply::Content(text) => write!(f, "Content({} bytes)", text.len()),
            Reply::Written => f.write_str("Written"),
            Reply::Error(_) => f.write_str("Error"),
        }
    }
}

/// A command an agent asked to run in a terminal, as the user allowed it.
#[derive(Clone, PartialEq, Eq)]
pub struct TerminalSpec {
    /// The program.
    pub command: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Environment variables the agent set for it.
    pub env: Vec<(String, String)>,
    /// Its working directory.
    pub cwd: EnvPath,
    /// The most output kept, in bytes: the smaller of the agent's limit and the
    /// configuration's.
    pub output_limit: usize,
}

impl fmt::Debug for TerminalSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TerminalSpec")
            .field("command", &self.command)
            .field("args", &self.args.len())
            .field("cwd", &self.cwd)
            .field("output_limit", &self.output_limit)
            .finish_non_exhaustive()
    }
}

impl TerminalSpec {
    /// The command line, as the confirmation and the transcript show it: each word quoted
    /// if it would otherwise read differently.
    #[must_use]
    pub fn command_line(&self) -> String {
        std::iter::once(&self.command)
            .chain(&self.args)
            .map(|word| shown_word(word))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// A word of a command line as it is shown: quoted for a POSIX shell if it is empty or has
/// characters a shell would read specially.
fn shown_word(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./=:,+@%".contains(&b));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// The lines of `text` that `fs/read_text_file` asks for: from line `line` (1-based; the first
/// if `None`), at most `limit` of them (all if `None`), each with its line break.
///
/// # Examples
///
/// ```
/// use vied::core::agent::protocol::select_lines;
///
/// assert_eq!(select_lines("a\nb\nc\n", Some(2), Some(1)), "b\n");
/// assert_eq!(select_lines("a\nb", Some(2), None), "b");
/// assert_eq!(select_lines("a\n", Some(9), None), "");
/// ```
#[must_use]
#[ensures(ret.len() <= text.len(), "the lines selected are part of the text")]
pub fn select_lines(text: &str, line: Option<u32>, limit: Option<u32>) -> String {
    if line.is_none_or(|l| l <= 1) && limit.is_none() {
        return text.to_string();
    }
    let skip = line.map_or(0, |l| l.saturating_sub(1)) as usize;
    let take = limit.map_or(usize::MAX, |l| l as usize);
    text.split_inclusive('\n').skip(skip).take(take).collect()
}

/// A command from the core to the ACP service.
#[derive(Clone, PartialEq, Eq)]
pub enum AgentCommand {
    /// Start an agent and its session; answered by [`AgentEvent::Started`],
    /// [`AgentEvent::AuthRequired`], or [`AgentEvent::StartFailed`].
    Start {
        /// The session.
        session: SessionId,
        /// How.
        start: Box<StartRequest>,
    },
    /// Sign in with one of the agent's methods (`authenticate`), then start the session.
    /// A method that runs in a terminal has already run.
    Authenticate {
        /// The session.
        session: SessionId,
        /// The method's id.
        method: String,
    },
    /// Send a prompt (`session/prompt`); answered by [`AgentEvent::TurnEnded`].
    Prompt {
        /// The session.
        session: SessionId,
        /// The core's number for the turn.
        turn: u64,
        /// The prompt.
        blocks: Vec<PromptBlock>,
    },
    /// Cancel the turn (`session/cancel`).
    Cancel {
        /// The session.
        session: SessionId,
    },
    /// Change the session's mode (`session/set_mode`).
    SetMode {
        /// The session.
        session: SessionId,
        /// The mode's id.
        mode: String,
    },
    /// Answer a request of the agent's.
    Reply {
        /// The session.
        session: SessionId,
        /// The agent's id for the request.
        id: RequestId,
        /// The answer.
        reply: Reply,
    },
    /// Answer `fs/read_text_file` from the file itself: no buffer holds it.
    ReadFile {
        /// The session.
        session: SessionId,
        /// The agent's id for the request.
        id: RequestId,
        /// The file.
        path: EnvPath,
        /// The first line to send, from 1.
        line: Option<u32>,
        /// The most lines to send.
        limit: Option<u32>,
    },
    /// Answer `terminal/create` by running the command, as the user allowed.
    RunTerminal {
        /// The session.
        session: SessionId,
        /// The agent's id for the request.
        id: RequestId,
        /// The command.
        terminal: Box<TerminalSpec>,
    },
    /// Stop the agent: its process and its terminals' commands.
    Stop {
        /// The session.
        session: SessionId,
    },
    /// Send the agent's standard error, as kept for `:Agent log`.
    ReadLog {
        /// The session.
        session: SessionId,
    },
}

impl AgentCommand {
    /// The session the command is for.
    #[must_use]
    pub fn session(&self) -> SessionId {
        match self {
            AgentCommand::Start { session, .. }
            | AgentCommand::Authenticate { session, .. }
            | AgentCommand::Prompt { session, .. }
            | AgentCommand::Cancel { session }
            | AgentCommand::SetMode { session, .. }
            | AgentCommand::Reply { session, .. }
            | AgentCommand::ReadFile { session, .. }
            | AgentCommand::RunTerminal { session, .. }
            | AgentCommand::Stop { session }
            | AgentCommand::ReadLog { session } => *session,
        }
    }
}

impl fmt::Debug for AgentCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let session = self.session();
        match self {
            AgentCommand::Start { start, .. } => {
                write!(f, "Start({session}, {})", start.config.name)
            }
            AgentCommand::Authenticate { method, .. } => {
                write!(f, "Authenticate({session}, {method})")
            }
            AgentCommand::Prompt { turn, blocks, .. } => {
                write!(f, "Prompt({session}, turn {turn}, {blocks:?})")
            }
            AgentCommand::Cancel { .. } => write!(f, "Cancel({session})"),
            AgentCommand::SetMode { mode, .. } => write!(f, "SetMode({session}, {mode})"),
            AgentCommand::Reply { id, reply, .. } => {
                write!(f, "Reply({session}, {id:?}, {reply:?})")
            }
            AgentCommand::ReadFile { id, path, .. } => {
                write!(f, "ReadFile({session}, {id:?}, {path})")
            }
            AgentCommand::RunTerminal { id, terminal, .. } => {
                write!(f, "RunTerminal({session}, {id:?}, {terminal:?})")
            }
            AgentCommand::Stop { .. } => write!(f, "Stop({session})"),
            AgentCommand::ReadLog { .. } => write!(f, "ReadLog({session})"),
        }
    }
}

/// A mode an agent offers (design §16.3, `session/set_mode`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMode {
    /// Its id.
    pub id: String,
    /// Its name.
    pub name: String,
}

/// What an agent said about itself and its session when it started.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentInfo {
    /// Its name and version, as it gave them.
    pub name: Option<String>,
    /// The ACP session's id.
    pub session_id: String,
    /// The modes it offers.
    pub modes: Vec<AgentMode>,
    /// The current mode.
    pub current_mode: Option<String>,
    /// It can load earlier sessions (`session/load`).
    pub load_session: bool,
    /// It can resume earlier sessions (`session/resume`).
    pub resume_session: bool,
    /// It takes embedded resources in prompts.
    pub embedded_context: bool,
    /// The session continued an earlier one.
    pub resumed: bool,
}

/// A way to sign in to an agent (`authMethods` of `initialize`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthMethod {
    /// Its id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// What it does, if the agent said.
    pub description: Option<String>,
    /// For a method that runs in a terminal (ACP terminal authentication): the agent's own
    /// command, with these arguments added, runs with the terminal handed over.
    pub terminal_args: Option<Vec<String>>,
    /// Environment variables for that command.
    pub terminal_env: Vec<(String, String)>,
}

/// What kind of thing a tool call does (ACP `ToolKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolKind {
    /// Reads files or data.
    Read,
    /// Edits files.
    Edit,
    /// Deletes files.
    Delete,
    /// Moves or renames files.
    Move,
    /// Searches.
    Search,
    /// Runs commands.
    Execute,
    /// Thinks.
    Think,
    /// Fetches data from outside.
    Fetch,
    /// Changes the session's mode.
    SwitchMode,
    /// Anything else.
    #[default]
    Other,
}

impl ToolKind {
    /// A permission for this kind of tool call allows writing files. A call of no known kind
    /// allows nothing more than itself (review M8 C-2).
    #[must_use]
    pub fn writes(self) -> bool {
        matches!(self, ToolKind::Edit | ToolKind::Delete | ToolKind::Move)
    }

    /// A permission for this kind of tool call allows running a command.
    #[must_use]
    pub fn runs(self) -> bool {
        matches!(self, ToolKind::Execute)
    }
}

/// Where a tool call is (ACP `ToolCallStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolStatus {
    /// Not started; it may wait for permission.
    #[default]
    Pending,
    /// Running.
    InProgress,
    /// Done.
    Completed,
    /// Failed.
    Failed,
}

impl fmt::Display for ToolStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ToolStatus::Pending => "pending",
            ToolStatus::InProgress => "running",
            ToolStatus::Completed => "completed",
            ToolStatus::Failed => "failed",
        })
    }
}

/// Something a tool call produced.
#[derive(Clone, PartialEq, Eq)]
pub enum ToolContent {
    /// Text.
    Text(String),
    /// A change to a file the agent proposes or made: its path, and how many lines it
    /// adds and removes.
    Diff {
        /// The file.
        path: String,
        /// Lines added.
        added: usize,
        /// Lines removed.
        removed: usize,
    },
    /// The output of one of the session's terminals.
    Terminal(String),
}

impl fmt::Debug for ToolContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ToolContent::Text(text) => write!(f, "Text({} bytes)", text.len()),
            ToolContent::Diff {
                path,
                added,
                removed,
            } => write!(f, "Diff({path}, +{added}, -{removed})"),
            ToolContent::Terminal(id) => write!(f, "Terminal({id})"),
        }
    }
}

/// A tool call, as the agent reported it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToolCall {
    /// Its id in the session.
    pub id: String,
    /// What it does, in the agent's words.
    pub title: String,
    /// Its kind.
    pub kind: ToolKind,
    /// Its status.
    pub status: ToolStatus,
    /// The files it works on.
    pub locations: Vec<String>,
    /// What it produced.
    pub content: Vec<ToolContent>,
}

/// A change to a tool call: the fields the agent sent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToolCallPatch {
    /// The tool call's id.
    pub id: String,
    /// A new title.
    pub title: Option<String>,
    /// A new kind.
    pub kind: Option<ToolKind>,
    /// A new status.
    pub status: Option<ToolStatus>,
    /// New locations, in place of the old.
    pub locations: Option<Vec<String>>,
    /// New content, in place of the old.
    pub content: Option<Vec<ToolContent>>,
}

impl ToolCall {
    /// Applies a patch.
    pub fn apply(&mut self, patch: ToolCallPatch) {
        if let Some(title) = patch.title {
            self.title = title;
        }
        if let Some(kind) = patch.kind {
            self.kind = kind;
        }
        if let Some(status) = patch.status {
            self.status = status;
        }
        if let Some(locations) = patch.locations {
            self.locations = locations;
        }
        if let Some(content) = patch.content {
            self.content = content;
        }
    }
}

/// Where an entry of a plan is (ACP `PlanEntryStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStatus {
    /// Not started.
    Pending,
    /// Being worked on.
    InProgress,
    /// Done.
    Completed,
}

/// An entry of an agent's plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanEntry {
    /// What it is.
    pub content: String,
    /// Where it is.
    pub status: PlanStatus,
}

/// A command the agent offers (ACP `AvailableCommand`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCommandInfo {
    /// Its name, without the `/`.
    pub name: String,
    /// What it does.
    pub description: String,
}

/// News about a session (`session/update`).
#[derive(Clone, PartialEq, Eq)]
pub enum SessionUpdate {
    /// A piece of a message of the user's, as `session/load` replays them.
    UserText(String),
    /// A piece of the agent's message.
    AgentText(String),
    /// A piece of the agent's reasoning.
    Thought(String),
    /// A new tool call.
    ToolCall(ToolCall),
    /// A change to a tool call.
    ToolCallUpdate(ToolCallPatch),
    /// The agent's plan, whole.
    Plan(Vec<PlanEntry>),
    /// The session's mode changed.
    Mode(String),
    /// The commands the agent offers.
    Commands(Vec<AgentCommandInfo>),
}

impl fmt::Debug for SessionUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionUpdate::UserText(text) => write!(f, "UserText({} bytes)", text.len()),
            SessionUpdate::AgentText(text) => write!(f, "AgentText({} bytes)", text.len()),
            SessionUpdate::Thought(text) => write!(f, "Thought({} bytes)", text.len()),
            SessionUpdate::ToolCall(call) => write!(f, "ToolCall({})", call.id),
            SessionUpdate::ToolCallUpdate(patch) => write!(f, "ToolCallUpdate({})", patch.id),
            SessionUpdate::Plan(entries) => write!(f, "Plan({} entries)", entries.len()),
            SessionUpdate::Mode(mode) => write!(f, "Mode({mode})"),
            SessionUpdate::Commands(commands) => write!(f, "Commands({})", commands.len()),
        }
    }
}

/// How a permission option decides (ACP `PermissionOptionKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionKind {
    /// Allow this time.
    AllowOnce,
    /// Allow this and later calls like it.
    AllowAlways,
    /// Reject this time.
    RejectOnce,
    /// Reject this and later calls like it.
    RejectAlways,
}

impl PermissionKind {
    /// The option allows.
    #[must_use]
    pub fn allows(self) -> bool {
        matches!(
            self,
            PermissionKind::AllowOnce | PermissionKind::AllowAlways
        )
    }
}

/// One answer the agent offers to a permission request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionOption {
    /// Its id.
    pub id: String,
    /// Its name, in the agent's words.
    pub name: String,
    /// How it decides.
    pub kind: PermissionKind,
}

/// Where a path an agent sent lies, after symbolic links (design G20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// Inside the project root, in no protected directory.
    Inside,
    /// Outside the project root; no permission covers it.
    Outside,
    /// In `.git/`, `.vied/`, or `.devcontainer/` of the project, whose files can run code;
    /// no permission covers it.
    Protected(String),
}

/// A request from an agent that the core answers.
#[derive(Clone, PartialEq, Eq)]
pub enum AgentRequest {
    /// `session/request_permission`.
    Permission {
        /// The tool call it is for.
        tool_call: ToolCallPatch,
        /// The answers.
        options: Vec<PermissionOption>,
    },
    /// `fs/read_text_file`.
    ReadFile {
        /// The file, as the agent named it.
        path: EnvPath,
        /// Where it lies.
        place: Place,
        /// The first line to send, from 1.
        line: Option<u32>,
        /// The most lines to send.
        limit: Option<u32>,
    },
    /// `fs/write_text_file`.
    WriteFile {
        /// The file, as the agent named it.
        path: EnvPath,
        /// Where it lies.
        place: Place,
        /// The new text, whole.
        content: String,
    },
    /// `terminal/create`.
    CreateTerminal {
        /// The program.
        command: String,
        /// Its arguments.
        args: Vec<String>,
        /// Environment variables for it.
        env: Vec<(String, String)>,
        /// Its working directory, if the agent named one; otherwise the project root.
        cwd: Option<EnvPath>,
        /// The most output the agent wants kept, in bytes.
        output_limit: Option<u64>,
    },
}

impl fmt::Debug for AgentRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgentRequest::Permission { tool_call, options } => {
                write!(f, "Permission({}, {} options)", tool_call.id, options.len())
            }
            AgentRequest::ReadFile { path, place, .. } => {
                write!(f, "ReadFile({path}, {place:?})")
            }
            AgentRequest::WriteFile {
                path,
                place,
                content,
            } => write!(f, "WriteFile({path}, {place:?}, {} bytes)", content.len()),
            AgentRequest::CreateTerminal { command, .. } => {
                write!(f, "CreateTerminal({command})")
            }
        }
    }
}

/// Why a turn ended (ACP `StopReason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The agent finished.
    EndTurn,
    /// The model's token limit.
    MaxTokens,
    /// The agent's limit on requests in a turn.
    MaxTurnRequests,
    /// The model refused.
    Refusal,
    /// The user cancelled.
    Cancelled,
}

impl fmt::Display for StopReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            StopReason::EndTurn => "done",
            StopReason::MaxTokens => "stopped at the token limit",
            StopReason::MaxTurnRequests => "stopped at the request limit",
            StopReason::Refusal => "refused",
            StopReason::Cancelled => "cancelled",
        })
    }
}

/// News from the ACP service.
#[derive(Clone, PartialEq, Eq)]
pub enum AgentEvent {
    /// The agent started and its session is ready.
    Started {
        /// The session.
        session: SessionId,
        /// What the agent said.
        info: Box<AgentInfo>,
    },
    /// The agent could not start, or its session could not.
    StartFailed {
        /// The session.
        session: SessionId,
        /// Why, with what to do about it.
        error: String,
    },
    /// The agent wants the user to sign in first.
    AuthRequired {
        /// The session.
        session: SessionId,
        /// How the user can.
        methods: Vec<AuthMethod>,
        /// The agent's program and arguments, for methods that run in a terminal.
        command: Vec<String>,
    },
    /// News about the session.
    Update {
        /// The session.
        session: SessionId,
        /// The news.
        update: Box<SessionUpdate>,
    },
    /// A request for the core to answer with [`AgentCommand::Reply`] (or
    /// [`AgentCommand::ReadFile`], [`AgentCommand::RunTerminal`]).
    Request {
        /// The session.
        session: SessionId,
        /// The agent's id for it.
        id: RequestId,
        /// The request.
        request: Box<AgentRequest>,
    },
    /// The agent stopped waiting for an answer: the request is gone (its turn was
    /// cancelled, or the agent exited).
    RequestGone {
        /// The session.
        session: SessionId,
        /// The agent's id for it.
        id: RequestId,
    },
    /// A turn ended.
    TurnEnded {
        /// The session.
        session: SessionId,
        /// The core's number for the turn.
        turn: u64,
        /// Why, or the error the prompt failed with.
        result: Result<StopReason, String>,
    },
    /// Something the user should know: a request that failed, such as `session/set_mode`.
    Notice {
        /// The session.
        session: SessionId,
        /// What.
        text: String,
    },
    /// The session's mode changed, as asked.
    ModeSet {
        /// The session.
        session: SessionId,
        /// The mode's id.
        mode: String,
    },
    /// A terminal's command started.
    TerminalStarted {
        /// The session.
        session: SessionId,
        /// The terminal's id.
        terminal: String,
        /// The command line.
        command: String,
    },
    /// Output of a terminal's command.
    TerminalOutput {
        /// The session.
        session: SessionId,
        /// The terminal's id.
        terminal: String,
        /// The output, decoded.
        text: String,
    },
    /// A terminal's command ended.
    TerminalExited {
        /// The session.
        session: SessionId,
        /// The terminal's id.
        terminal: String,
        /// How it ended.
        status: String,
        /// Its output went over the limit, and its start was dropped.
        truncated: bool,
    },
    /// The agent's process ended.
    Exited {
        /// The session.
        session: SessionId,
        /// How it ended.
        status: String,
        /// The end of its standard error.
        stderr: String,
    },
    /// The agent's standard error, for `:Agent log`.
    Log {
        /// The session.
        session: SessionId,
        /// The text.
        text: String,
    },
}

impl AgentEvent {
    /// The session the event is about.
    #[must_use]
    pub fn session(&self) -> SessionId {
        match self {
            AgentEvent::Started { session, .. }
            | AgentEvent::StartFailed { session, .. }
            | AgentEvent::AuthRequired { session, .. }
            | AgentEvent::Update { session, .. }
            | AgentEvent::Request { session, .. }
            | AgentEvent::RequestGone { session, .. }
            | AgentEvent::TurnEnded { session, .. }
            | AgentEvent::Notice { session, .. }
            | AgentEvent::ModeSet { session, .. }
            | AgentEvent::TerminalStarted { session, .. }
            | AgentEvent::TerminalOutput { session, .. }
            | AgentEvent::TerminalExited { session, .. }
            | AgentEvent::Exited { session, .. }
            | AgentEvent::Log { session, .. } => *session,
        }
    }
}

impl fmt::Debug for AgentEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let session = self.session();
        match self {
            AgentEvent::Started { .. } => write!(f, "Started({session})"),
            AgentEvent::StartFailed { .. } => write!(f, "StartFailed({session})"),
            AgentEvent::AuthRequired { methods, .. } => {
                write!(f, "AuthRequired({session}, {} methods)", methods.len())
            }
            AgentEvent::Update { update, .. } => write!(f, "Update({session}, {update:?})"),
            AgentEvent::Request { id, request, .. } => {
                write!(f, "Request({session}, {id:?}, {request:?})")
            }
            AgentEvent::RequestGone { id, .. } => write!(f, "RequestGone({session}, {id:?})"),
            AgentEvent::TurnEnded { turn, result, .. } => write!(
                f,
                "TurnEnded({session}, turn {turn}, {:?})",
                result.as_ref().map_err(|_| "error")
            ),
            AgentEvent::Notice { .. } => write!(f, "Notice({session})"),
            AgentEvent::ModeSet { mode, .. } => write!(f, "ModeSet({session}, {mode})"),
            AgentEvent::TerminalStarted { terminal, .. } => {
                write!(f, "TerminalStarted({session}, {terminal})")
            }
            AgentEvent::TerminalOutput { terminal, text, .. } => {
                write!(
                    f,
                    "TerminalOutput({session}, {terminal}, {} bytes)",
                    text.len()
                )
            }
            AgentEvent::TerminalExited { terminal, .. } => {
                write!(f, "TerminalExited({session}, {terminal})")
            }
            AgentEvent::Exited { status, .. } => write!(f, "Exited({session}, {status})"),
            AgentEvent::Log { .. } => write!(f, "Log({session})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_leaves_out_conversation_text_and_file_contents() {
        let path = EnvPath::new("/p/a.rs").expect("a path");
        let shown = format!(
            "{:?} {:?} {:?} {:?}",
            AgentCommand::Prompt {
                session: SessionId(1),
                turn: 2,
                blocks: vec![PromptBlock::Text("my secret plan".into())],
            },
            AgentCommand::Reply {
                session: SessionId(1),
                id: RequestId::Number(3),
                reply: Reply::Content("file contents".into()),
            },
            AgentEvent::Update {
                session: SessionId(1),
                update: Box::new(SessionUpdate::AgentText("the answer".into())),
            },
            AgentEvent::Request {
                session: SessionId(1),
                id: RequestId::Number(4),
                request: Box::new(AgentRequest::WriteFile {
                    path,
                    place: Place::Inside,
                    content: "new contents".into(),
                }),
            },
        );
        for private in ["secret", "file contents", "answer", "new contents"] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
        assert!(shown.contains("/p/a.rs"));
    }

    #[test]
    fn command_lines_quote_words_a_shell_would_read_differently() {
        let spec = TerminalSpec {
            command: "cargo".into(),
            args: vec!["test".into(), "a b".into(), "it's".into(), String::new()],
            env: Vec::new(),
            cwd: EnvPath::new("/p").expect("a path"),
            output_limit: 1,
        };
        assert_eq!(spec.command_line(), "cargo test 'a b' 'it'\\''s' ''");
    }

    #[test]
    fn a_patch_changes_only_the_fields_it_has() {
        let mut call = ToolCall {
            id: "t".into(),
            title: "Read a.rs".into(),
            kind: ToolKind::Read,
            ..ToolCall::default()
        };
        call.apply(ToolCallPatch {
            id: "t".into(),
            status: Some(ToolStatus::Completed),
            ..ToolCallPatch::default()
        });
        assert_eq!(call.title, "Read a.rs");
        assert_eq!(call.status, ToolStatus::Completed);
    }
}
