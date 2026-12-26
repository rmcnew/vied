//! The AI agent pane (design §16, plan M8.1–M8.3): agent sessions, the transcript and the
//! prompt, `:Agent`, and the requests of agents that the user decides.
//!
//! Each session is one agent process, started by the ACP service in the project's
//! environment (design D24) with the tab page's working directory as the project root. The
//! pane is a right-hand panel of two windows: the transcript, a read-only Markdown buffer that
//! guru renders from the session's [`Transcript`], and the prompt below it, an ordinary buffer
//! edited with every Vim command. The transcript window's status line is the session's header,
//! and the prompt window's lists the context attached to the next prompt.
//!
//! Agents ask before they act, and guru asks the user: permission requests, commands, and
//! reads and writes that leave the project wait in a queue and are asked one at a time in
//! Normal mode, when no typed key can answer them by accident, with the safe answer first.

use std::collections::HashMap;
use std::sync::Arc;

use crate::core::agent::config::{AgentConfig, DEFAULT_AGENT, ReviewPolicy};
use crate::core::agent::protocol::{
    AgentCommand, AgentEvent, AgentInfo, AgentRequest, AuthMethod, PermissionKind,
    PermissionOption, Place, PromptBlock, Reply, RequestId, SessionId, SessionUpdate, TerminalSpec,
    ToolCallPatch, ToolKind, select_lines,
};
use crate::core::agent::transcript::{Entry, Speaker, Transcript};
use crate::core::buffer::{BufferId, BufferKind, LoadState};
use crate::core::event::Effect;
use crate::core::keymap::{Key, KeyInput};
use crate::core::layout::Direction;
use crate::core::location::{EnvId, EnvPath, Location};
use crate::core::options::{OptionId, OptionValue};
use crate::core::picker::{PickTarget, PickerItem, PickerSource};
use crate::core::text::{ByteCol, LineIdx, Position, Text};

use super::Editor;
use super::buflist::ReturnColumn;
use super::files::{Prompt, PromptChoice, PromptPurpose};
use super::windows::Leave;

/// The subcommands of `:Agent`, in the order completion offers them.
pub(super) const SUBCOMMANDS: [&str; 15] = [
    "toggle", "new", "send", "cancel", "add", "review", "accept", "reject", "mode", "sessions",
    "show", "stop", "restart", "log", "help",
];

/// The narrowest and widest the pane is, in columns; it takes two fifths of the screen
/// between them.
const PANE_WIDTH: (usize, usize) = (30, 80);

/// The height of the prompt window, in lines.
const PROMPT_HEIGHT: usize = 6;

/// How many lines of an agent's standard error the transcript shows when the agent exits.
const STDERR_LINES: usize = 10;

/// Where a session is in its life.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SessionState {
    /// The agent is starting.
    Starting,
    /// The agent waits for the user to sign in.
    SigningIn,
    /// The session is open.
    Ready,
    /// The agent could not start.
    Failed(String),
    /// The agent's process ended.
    Ended(String),
}

/// What is attached to the next prompt (design §16.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Attachment {
    /// A file, or some of its lines (1-based, inclusive).
    File {
        location: Location,
        lines: Option<(usize, usize)>,
    },
    /// A buffer's diagnostics, as text.
    Diagnostics { location: Location, text: String },
}

impl Attachment {
    /// The attachment as the prompt window and the transcript name it.
    fn label(&self, root: &EnvPath) -> String {
        match self {
            Attachment::File { location, lines } => {
                let name = relative(root, &location.path);
                match lines {
                    Some((first, last)) => format!("{name}:{first}-{last}"),
                    None => name,
                }
            }
            Attachment::Diagnostics { location, .. } => {
                format!("{} (diagnostics)", relative(root, &location.path))
            }
        }
    }
}

/// `path` relative to `root`, if it is under it; otherwise whole.
pub(super) fn relative(root: &EnvPath, path: &EnvPath) -> String {
    let root = root.as_bytes();
    let rest = path
        .as_bytes()
        .strip_prefix(root)
        .and_then(|r| r.strip_prefix(b"/").or((root.ends_with(b"/")).then_some(r)));
    match rest {
        Some(rest) if !rest.is_empty() => String::from_utf8_lossy(rest).into_owned(),
        _ => path.to_string(),
    }
}

/// One agent session.
#[derive(Debug)]
pub(super) struct Session {
    pub(super) id: SessionId,
    pub(super) config: Arc<AgentConfig>,
    pub(super) env: EnvId,
    pub(super) root: EnvPath,
    pub(super) state: SessionState,
    pub(super) info: Option<AgentInfo>,
    pub(super) mode: Option<String>,
    pub(super) transcript: Transcript,
    pub(super) transcript_buffer: BufferId,
    pub(super) prompt_buffer: BufferId,
    /// The turn that runs.
    pub(super) turn: Option<u64>,
    /// The last turn sent.
    pub(super) last_turn: u64,
    /// The user allowed writes for the turn that runs (design §16.5).
    pub(super) turn_writes: bool,
    /// Commands the user allowed in the turn that runs by allowing a tool call that runs one:
    /// each lets one command run without asking again (review M8 C-2).
    pub(super) command_permits: u32,
    /// The user allowed writes, or commands, for the whole session.
    pub(super) session_writes: bool,
    pub(super) session_commands: bool,
    pub(super) attachments: Vec<Attachment>,
    /// The terminals of the session, with the turn each belongs to.
    pub(super) terminals: HashMap<String, u64>,
    /// The turns whose writes can be reviewed.
    pub(super) turns: Vec<super::agent_edit::TurnRecord>,
}

impl Session {
    /// The turn updates belong to: the one that runs, or else the last.
    fn current_turn(&self) -> u64 {
        self.turn.unwrap_or(self.last_turn)
    }

    fn name(&self) -> &str {
        &self.config.name
    }

    fn reset_turn(&mut self) {
        self.turn = None;
        self.turn_writes = false;
        self.command_permits = 0;
    }
}

/// A question about an agent's request, or an answer the user is asked for.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Question {
    /// `session/request_permission`.
    Permission {
        session: SessionId,
        id: RequestId,
        tool: ToolCallPatch,
        /// The call's kind, from the request or else from the call's notifications.
        kind: ToolKind,
        options: Vec<PermissionOption>,
    },
    /// A read outside the project, or in a protected directory.
    Read {
        session: SessionId,
        id: RequestId,
        path: EnvPath,
        place: Place,
        line: Option<u32>,
        limit: Option<u32>,
    },
    /// A write without permission, outside the project, or in a protected directory.
    Write {
        session: SessionId,
        id: RequestId,
        path: EnvPath,
        place: Place,
        content: String,
    },
    /// A write to a file with unsaved changes of the user's: which version to keep.
    Keep {
        session: SessionId,
        id: RequestId,
        path: EnvPath,
        content: String,
    },
    /// A command to run in a terminal.
    Command {
        session: SessionId,
        id: RequestId,
        spec: TerminalSpec,
    },
    /// The agent needs the user to sign in.
    SignIn {
        session: SessionId,
        methods: Vec<AuthMethod>,
        command: Vec<String>,
    },
    /// A turn wrote files: review, accept, or reject them (`review = "always"`).
    TurnEnded { session: SessionId, turn: u64 },
    /// Project buffers have unsaved changes as a prompt is sent (design §16.5).
    CleanStart {
        session: SessionId,
        buffers: Vec<BufferId>,
    },
    /// A file written in a turn being rejected changed after the agent wrote it.
    RestoreChanged {
        session: SessionId,
        turn: u64,
        path: EnvPath,
    },
}

impl Question {
    pub(super) fn session(&self) -> SessionId {
        match self {
            Question::Permission { session, .. }
            | Question::Read { session, .. }
            | Question::Write { session, .. }
            | Question::Keep { session, .. }
            | Question::Command { session, .. }
            | Question::SignIn { session, .. }
            | Question::TurnEnded { session, .. }
            | Question::CleanStart { session, .. }
            | Question::RestoreChanged { session, .. } => *session,
        }
    }

    /// The agent's request the question answers, if it answers one.
    pub(super) fn request(&self) -> Option<&RequestId> {
        match self {
            Question::Permission { id, .. }
            | Question::Read { id, .. }
            | Question::Write { id, .. }
            | Question::Keep { id, .. }
            | Question::Command { id, .. } => Some(id),
            _ => None,
        }
    }

    /// The answer the agent gets when the question goes away unanswered.
    fn dropped_reply(&self) -> Option<Reply> {
        match self {
            Question::Permission { .. } => Some(Reply::Permission(None)),
            Question::Read { .. }
            | Question::Write { .. }
            | Question::Keep { .. }
            | Question::Command { .. } => Some(Reply::Error("the turn was cancelled".into())),
            _ => None,
        }
    }
}

/// The agent pane's state.
#[derive(Debug, Default)]
pub(super) struct AgentState {
    pub(super) config: crate::core::agent::config::AgentsConfig,
    pub(super) sessions: Vec<Session>,
    next_session: u64,
    /// The session the pane shows.
    pub(super) shown: Option<SessionId>,
    /// Questions waiting to be asked, the first next.
    pub(super) questions: std::collections::VecDeque<Question>,
    /// The writes, reviews, and restores in progress (see `agent_edit`).
    pub(super) edits: super::agent_edit::EditState,
}

impl AgentState {
    pub(super) fn new(config: crate::core::agent::config::AgentsConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    pub(super) fn session(&self, id: SessionId) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    pub(super) fn session_mut(&mut self, id: SessionId) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }

    /// The session whose transcript or prompt `buffer` is.
    pub(super) fn session_of_buffer(&self, buffer: BufferId) -> Option<SessionId> {
        self.sessions
            .iter()
            .find(|s| s.transcript_buffer == buffer || s.prompt_buffer == buffer)
            .map(|s| s.id)
    }
}

/// How a state is shown in the header.
fn state_word(session: &Session, asking: bool) -> String {
    match &session.state {
        SessionState::Starting => "starting".into(),
        SessionState::SigningIn => "signing in".into(),
        SessionState::Ready if asking => "● waiting for you".into(),
        SessionState::Ready if session.turn.is_some() => "● working".into(),
        SessionState::Ready => "ready".into(),
        SessionState::Failed(_) => "failed".into(),
        SessionState::Ended(_) => "ended".into(),
    }
}

impl Editor {
    // ---------------------------------------------------------------------------------------
    // Sessions.
    // ---------------------------------------------------------------------------------------

    /// The session `:Agent` commands act on: the one whose pane buffer is current, or else
    /// the one the pane shows.
    fn agent_target(&self) -> Option<SessionId> {
        self.agents
            .session_of_buffer(self.window.buffer())
            .or(self.agents.shown)
            .filter(|id| self.agents.session(*id).is_some())
    }

    /// Starts a session of agent `name` in the tab page's working directory, and shows it.
    fn agent_new(&mut self, name: Option<&str>) {
        let name = name
            .map(str::to_string)
            .or_else(|| {
                self.agent_target()
                    .and_then(|id| self.agents.session(id))
                    .map(|s| s.config.name.clone())
            })
            .unwrap_or_else(|| DEFAULT_AGENT.to_string());
        let Some(config) = self.agents.config.get(&name).cloned() else {
            self.error(format!(
                "guru: no agent named {name}; agents: {}",
                self.agents.config.names().join(", ")
            ));
            return;
        };
        let Some(root) = self.current_dir().cloned() else {
            self.error("guru: the working directory is not known");
            return;
        };
        self.agents.next_session += 1;
        let id = SessionId(self.agents.next_session);
        let transcript_buffer = self.new_transcript_buffer();
        let prompt_buffer = self.new_prompt_buffer();
        let mut transcript = Transcript::new();
        transcript.push(Entry::Note {
            turn: 0,
            text: format!(
                "starting {} ({}) in {}",
                config.name,
                config.command_line(),
                root
            ),
        });
        self.agents.sessions.push(Session {
            id,
            config: Arc::clone(&config),
            env: root.env.clone(),
            root: root.path.clone(),
            state: SessionState::Starting,
            info: None,
            mode: None,
            transcript,
            transcript_buffer,
            prompt_buffer,
            turn: None,
            last_turn: 0,
            turn_writes: false,
            command_permits: 0,
            session_writes: false,
            session_commands: false,
            attachments: Vec::new(),
            terminals: HashMap::new(),
            turns: Vec::new(),
        });
        self.effects
            .push(Effect::Agent(Box::new(AgentCommand::Start {
                session: id,
                start: Box::new(crate::core::agent::protocol::StartRequest {
                    config,
                    env: root.env,
                    root: root.path,
                    resume: None,
                }),
            })));
        self.agent_show(id, true);
    }

    /// Makes a buffer for a transcript: read-only Markdown, filled by `collect_agent`.
    fn new_transcript_buffer(&mut self) -> BufferId {
        let buffer = self.add_buffer(None, None);
        if let Some(buf) = self.buffers.get_mut(buffer) {
            buf.set_listing(BufferKind::AgentTranscript, "Agent", Text::new());
            let _ = buf
                .options_mut()
                .set(OptionId::ReadOnly, OptionValue::Bool(true));
            let _ = buf
                .options_mut()
                .set(OptionId::FileType, OptionValue::String("markdown".into()));
        }
        self.filetype_changed(buffer);
        buffer
    }

    /// Makes a buffer for a prompt.
    fn new_prompt_buffer(&mut self) -> BufferId {
        let buffer = self.add_buffer(None, None);
        if let Some(buf) = self.buffers.get_mut(buffer) {
            buf.set_agent_prompt("Prompt");
            let _ = buf
                .options_mut()
                .set(OptionId::FileType, OptionValue::String("markdown".into()));
        }
        self.filetype_changed(buffer);
        buffer
    }

    /// Makes the buffers of a session again that `:bwipeout` took away (review M8 H-1): its
    /// transcript is rendered into the new one whole.
    fn ensure_agent_buffers(&mut self, id: SessionId) {
        let Some((transcript, prompt)) = self
            .agents
            .session(id)
            .map(|s| (s.transcript_buffer, s.prompt_buffer))
        else {
            return;
        };
        let mut made = false;
        if !self.buffers.contains_key(transcript) {
            let buffer = self.new_transcript_buffer();
            if let Some(session) = self.agents.session_mut(id) {
                session.transcript_buffer = buffer;
                session.transcript.invalidate();
            }
            made = true;
        }
        if !self.buffers.contains_key(prompt) {
            let buffer = self.new_prompt_buffer();
            if let Some(session) = self.agents.session_mut(id) {
                session.prompt_buffer = buffer;
            }
            made = true;
        }
        if made {
            self.agent_header(id);
        }
    }

    /// A buffer was unloaded (`:bdelete`, `:bunload`): a transcript's text went with it, and
    /// is rendered again whole (review M8 H-1).
    pub(super) fn agent_buffer_unloaded(&mut self, buffer: BufferId) {
        for session in &mut self.agents.sessions {
            if session.transcript_buffer == buffer {
                session.transcript.invalidate();
            }
        }
    }

    /// Starts the agent of an ended session again, continuing its conversation if the agent
    /// can (`:Agent restart`).
    fn agent_restart(&mut self, id: SessionId) {
        let Some(session) = self.agents.session_mut(id) else {
            return;
        };
        if matches!(
            session.state,
            SessionState::Starting | SessionState::Ready | SessionState::SigningIn
        ) {
            self.effects
                .push(Effect::Agent(Box::new(AgentCommand::Stop { session: id })));
        }
        let resume = session.info.as_ref().map(|i| i.session_id.clone());
        session.state = SessionState::Starting;
        session.reset_turn();
        session.transcript.push(Entry::Note {
            turn: session.last_turn,
            text: format!("restarting {}", session.config.name),
        });
        let start = crate::core::agent::protocol::StartRequest {
            config: Arc::clone(&session.config),
            env: session.env.clone(),
            root: session.root.clone(),
            resume,
        };
        self.drop_agent_questions(id);
        self.effects
            .push(Effect::Agent(Box::new(AgentCommand::Start {
                session: id,
                start: Box::new(start),
            })));
        self.agent_header(id);
    }

    /// Answers the questions of a session's that wait, as the agent's requests go away, and
    /// closes the one asked.
    fn drop_agent_questions(&mut self, id: SessionId) {
        let mut kept = std::collections::VecDeque::new();
        let questions = std::mem::take(&mut self.agents.questions);
        for question in questions {
            if question.session() == id && question.request().is_some() {
                self.reply_dropped(&question);
            } else if question.session() == id && matches!(question, Question::SignIn { .. }) {
                // Signing in is moot once the agent is gone.
            } else {
                kept.push_back(question);
            }
        }
        self.agents.questions = kept;
        let asked = matches!(
            &self.prompt,
            Some((_, PromptPurpose::Agent(q))) if q.session() == id && q.request().is_some()
        );
        if asked && let Some((_, PromptPurpose::Agent(question))) = self.prompt.take() {
            self.reply_dropped(&question);
            self.redraw = true;
        }
    }

    fn reply_dropped(&mut self, question: &Question) {
        if let (Some(id), Some(reply)) = (question.request(), question.dropped_reply()) {
            self.agent_reply(question.session(), id.clone(), reply);
        }
    }

    pub(super) fn agent_reply(&mut self, session: SessionId, id: RequestId, reply: Reply) {
        self.effects
            .push(Effect::Agent(Box::new(AgentCommand::Reply {
                session,
                id,
                reply,
            })));
    }

    /// Adds a note of guru's to a session's transcript.
    pub(super) fn agent_note(&mut self, id: SessionId, text: impl Into<String>) {
        if let Some(session) = self.agents.session_mut(id) {
            let turn = session.current_turn();
            session.transcript.push(Entry::Note {
                turn,
                text: text.into(),
            });
        }
    }

    // ---------------------------------------------------------------------------------------
    // News from the ACP service.
    // ---------------------------------------------------------------------------------------

    /// Takes news from the ACP service.
    pub(super) fn agent_event(&mut self, event: AgentEvent) {
        let id = event.session();
        if self.agents.session(id).is_none() {
            return;
        }
        match event {
            AgentEvent::Started { info, .. } => {
                if let Some(session) = self.agents.session_mut(id) {
                    session.state = SessionState::Ready;
                    session.mode.clone_from(&info.current_mode);
                    let mut text = format!(
                        "{} is ready",
                        info.name
                            .clone()
                            .unwrap_or_else(|| session.config.name.clone())
                    );
                    if info.resumed {
                        text.push_str("; the earlier conversation continues");
                    }
                    if !info.modes.is_empty() {
                        let modes: Vec<&str> = info.modes.iter().map(|m| m.id.as_str()).collect();
                        text.push_str(&format!("; modes: {}", modes.join(", ")));
                    }
                    session.info = Some(*info);
                    session.transcript.push(Entry::Note { turn: 0, text });
                }
            }
            AgentEvent::StartFailed { error, .. } => {
                if let Some(session) = self.agents.session_mut(id) {
                    session.state = SessionState::Failed(error.clone());
                    session.reset_turn();
                }
                self.agent_note(id, format!("could not start: {error}"));
                let name = self.agent_name(id);
                self.error(format!("guru: agent {name}: {error}"));
            }
            AgentEvent::AuthRequired {
                methods, command, ..
            } => {
                if let Some(session) = self.agents.session_mut(id) {
                    session.state = SessionState::SigningIn;
                }
                self.agent_note(id, "the agent needs you to sign in");
                self.agents.questions.push_back(Question::SignIn {
                    session: id,
                    methods,
                    command,
                });
            }
            AgentEvent::Update { update, .. } => self.agent_update(id, *update),
            AgentEvent::Request {
                id: rid, request, ..
            } => self.agent_request(id, rid, *request),
            AgentEvent::RequestGone { id: rid, .. } => {
                self.agents
                    .questions
                    .retain(|q| !(q.session() == id && q.request() == Some(&rid)));
                let asked = matches!(
                    &self.prompt,
                    Some((_, PromptPurpose::Agent(q))) if q.session() == id && q.request() == Some(&rid)
                );
                if asked {
                    self.prompt = None;
                    self.redraw = true;
                }
                self.agent_request_gone(id, &rid);
            }
            AgentEvent::TurnEnded { turn, result, .. } => self.agent_turn_ended(id, turn, result),
            AgentEvent::Notice { text, .. } => {
                self.agent_note(id, text.clone());
                let name = self.agent_name(id);
                self.info(format!("agent {name}: {text}"));
            }
            AgentEvent::ModeSet { mode, .. } => {
                if let Some(session) = self.agents.session_mut(id) {
                    session.mode = Some(mode.clone());
                }
                self.agent_note(id, format!("mode: {mode}"));
            }
            AgentEvent::TerminalStarted {
                terminal, command, ..
            } => {
                if let Some(session) = self.agents.session_mut(id) {
                    let turn = session.current_turn();
                    session.terminals.insert(terminal.clone(), turn);
                    session.transcript.add_terminal(turn, &terminal, &command);
                }
            }
            AgentEvent::TerminalOutput { terminal, text, .. } => {
                if let Some(session) = self.agents.session_mut(id) {
                    let limit = session.config.output_limit;
                    session
                        .transcript
                        .add_terminal_output(&terminal, &text, limit);
                }
            }
            AgentEvent::TerminalExited {
                terminal,
                status,
                truncated,
                ..
            } => {
                if let Some(session) = self.agents.session_mut(id) {
                    let status = if truncated {
                        format!("{status} (only the end of the output is kept)")
                    } else {
                        status
                    };
                    session.transcript.end_terminal(&terminal, &status);
                }
                // The command may have changed files (design §16.3).
                self.agent_checktime(id);
            }
            AgentEvent::Exited { status, stderr, .. } => {
                let mut turn_ended = false;
                if let Some(session) = self.agents.session_mut(id) {
                    turn_ended = session.turn.is_some();
                    if !matches!(session.state, SessionState::Failed(_)) {
                        session.state = SessionState::Ended(status.clone());
                    }
                    session.reset_turn();
                    session.terminals.clear();
                }
                let tail: Vec<&str> = stderr.lines().collect();
                let tail = tail
                    .get(tail.len().saturating_sub(STDERR_LINES)..)
                    .unwrap_or_default()
                    .join(" | ");
                let mut text = format!("the agent {status}");
                if !tail.is_empty() {
                    text.push_str(&format!("; its last output: {tail}"));
                }
                text.push_str("; :Agent restart starts it again");
                self.agent_note(id, text);
                self.drop_agent_questions(id);
                self.agent_edits_dropped(id);
                if turn_ended {
                    self.agent_checktime(id);
                }
            }
            AgentEvent::Log { text, .. } => {
                let name = self.agent_name(id);
                let mut lines = vec![format!("agent {name} (session {id}):")];
                if text.is_empty() {
                    lines.push("(no output)".to_string());
                } else {
                    lines.extend(text.lines().map(str::to_string));
                }
                self.show_output(lines);
            }
        }
        self.agent_header(id);
        self.redraw = true;
    }

    fn agent_name(&self, id: SessionId) -> String {
        self.agents
            .session(id)
            .map(|s| s.name().to_string())
            .unwrap_or_default()
    }

    fn agent_update(&mut self, id: SessionId, update: SessionUpdate) {
        let Some(session) = self.agents.session_mut(id) else {
            return;
        };
        let turn = session.current_turn();
        let transcript = &mut session.transcript;
        match update {
            SessionUpdate::UserText(text) => transcript.add_text(turn, Speaker::User, &text),
            SessionUpdate::AgentText(text) => transcript.add_text(turn, Speaker::Agent, &text),
            SessionUpdate::Thought(text) => transcript.add_text(turn, Speaker::Thought, &text),
            SessionUpdate::ToolCall(call) => transcript.add_tool(turn, call),
            SessionUpdate::ToolCallUpdate(patch) => transcript.patch_tool(turn, patch),
            SessionUpdate::Plan(entries) => transcript.set_plan(turn, entries),
            SessionUpdate::Mode(mode) => session.mode = Some(mode),
            SessionUpdate::Commands(_) => {}
        }
    }

    fn agent_turn_ended(
        &mut self,
        id: SessionId,
        turn: u64,
        result: Result<crate::core::agent::protocol::StopReason, String>,
    ) {
        let Some(session) = self.agents.session_mut(id) else {
            return;
        };
        if session.turn == Some(turn) {
            session.reset_turn();
        }
        let text = match &result {
            Ok(reason) => format!("turn {turn}: {reason}"),
            Err(error) => format!("turn {turn} failed: {error}"),
        };
        session.transcript.push(Entry::Note { turn, text });
        let review = session.config.review;
        let wrote = session.turns.iter().any(|t| t.turn == turn && t.is_open());
        // Questions about the turn's requests are moot now.
        self.drop_agent_questions(id);
        if let Err(error) = &result {
            let name = self.agent_name(id);
            self.error(format!("guru: agent {name}: {error}"));
        }
        if wrote {
            match review {
                ReviewPolicy::Always => self
                    .agents
                    .questions
                    .push_back(Question::TurnEnded { session: id, turn }),
                ReviewPolicy::OnDemand => {
                    self.agent_note(id, format!("turn {turn} changed files; gr reviews them"));
                }
            }
        }
    }

    /// Checks the loaded buffers of a session's environment for changes a command made
    /// (`:checktime`, design §16.3).
    fn agent_checktime(&mut self, id: SessionId) {
        let Some(env) = self.agents.session(id).map(|s| s.env.clone()) else {
            return;
        };
        let buffers: Vec<BufferId> = self.buffers.keys().collect();
        for buffer in buffers {
            let Some(buf) = self.buffers.get(buffer) else {
                continue;
            };
            let Some(location) = buf.location().filter(|l| l.env == env) else {
                continue;
            };
            if buf.load_state() != LoadState::Loaded
                || self.is_writing(buffer)
                || self.reloading.contains(&buffer)
            {
                continue;
            }
            if let Some(expected) = buf.seen_fingerprint() {
                self.effects.push(Effect::CheckFile {
                    buffer,
                    location: location.clone(),
                    expected,
                });
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // Requests.
    // ---------------------------------------------------------------------------------------

    fn agent_request(&mut self, id: SessionId, rid: RequestId, request: AgentRequest) {
        let Some(session) = self.agents.session(id) else {
            return;
        };
        let running = session.turn.is_some();
        // An agent acts only in a turn the user started (review M8 M-3): outside one, nothing
        // could cancel its questions, and nobody asked it to read anything.
        if !running {
            self.agent_reply(id, rid, Reply::Error("no turn is running".into()));
            return;
        }
        match request {
            AgentRequest::Permission { tool_call, options } => {
                let mut kind = tool_call.kind.unwrap_or_default();
                if let Some(session) = self.agents.session_mut(id) {
                    let turn = session.current_turn();
                    session.transcript.patch_tool(turn, tool_call.clone());
                    session
                        .transcript
                        .set_tool_note(&tool_call.id, Some("awaiting permission".into()));
                    // A patch may leave out the kind its call was announced with (review M8
                    // C-2).
                    kind = session.transcript.tool_kind(&tool_call.id).unwrap_or(kind);
                }
                self.agents.questions.push_back(Question::Permission {
                    session: id,
                    id: rid,
                    tool: tool_call,
                    kind,
                    options,
                });
            }
            AgentRequest::ReadFile {
                path,
                place,
                line,
                limit,
            } => {
                if place == Place::Inside {
                    self.agent_serve_read(id, rid, &path, line, limit);
                } else {
                    self.agents.questions.push_back(Question::Read {
                        session: id,
                        id: rid,
                        path,
                        place,
                        line,
                        limit,
                    });
                }
            }
            AgentRequest::WriteFile {
                path,
                place,
                content,
            } => {
                let allowed =
                    session.turn_writes || session.session_writes || session.config.allow_writes;
                if place == Place::Inside && allowed {
                    self.agent_write(id, rid, path, content);
                } else {
                    self.agents.questions.push_back(Question::Write {
                        session: id,
                        id: rid,
                        path,
                        place,
                        content,
                    });
                }
            }
            AgentRequest::CreateTerminal {
                command,
                args,
                env,
                cwd,
                output_limit,
            } => {
                let limit = output_limit
                    .and_then(|l| usize::try_from(l).ok())
                    .map_or(session.config.output_limit, |l| {
                        l.min(session.config.output_limit)
                    });
                let spec = TerminalSpec {
                    command,
                    args,
                    env,
                    cwd: cwd.unwrap_or_else(|| session.root.clone()),
                    output_limit: limit.max(1),
                };
                let allowed = !session.config.confirm_commands || session.session_commands;
                let permitted = !allowed && session.command_permits > 0;
                if permitted && let Some(session) = self.agents.session_mut(id) {
                    // The tool call the user allowed runs its command.
                    session.command_permits -= 1;
                    let note = format!(
                        "running {} under the permission you gave",
                        spec.command_line()
                    );
                    self.agent_note(id, note);
                }
                if allowed || permitted {
                    self.agent_run(id, rid, spec);
                } else {
                    self.agents.questions.push_back(Question::Command {
                        session: id,
                        id: rid,
                        spec,
                    });
                }
            }
        }
    }

    /// Serves `fs/read_text_file`: a buffer's text, unsaved changes included, if a buffer
    /// holds the file; otherwise the ACP service reads it.
    fn agent_serve_read(
        &mut self,
        id: SessionId,
        rid: RequestId,
        path: &EnvPath,
        line: Option<u32>,
        limit: Option<u32>,
    ) {
        let Some(env) = self.agents.session(id).map(|s| s.env.clone()) else {
            return;
        };
        let location = Location::new(env, path.clone());
        if let Some(content) = self.buffer_content(&location) {
            let text = select_lines(&content, line, limit);
            self.agent_reply(id, rid, Reply::Content(text));
        } else {
            self.effects
                .push(Effect::Agent(Box::new(AgentCommand::ReadFile {
                    session: id,
                    id: rid,
                    path: path.clone(),
                    line,
                    limit,
                })));
        }
    }

    /// The text of the loaded or new buffer that holds `location`, as its file would be
    /// written: with a final line break where the buffer writes one.
    pub(super) fn buffer_content(&self, location: &Location) -> Option<String> {
        let (buffer, buf) = self
            .buffers
            .iter()
            .find(|(_, b)| b.location() == Some(location))?;
        if !matches!(buf.load_state(), LoadState::Loaded | LoadState::New) {
            return None;
        }
        let mut content = buf.text().contents();
        // The format decides also for empty text: a file that is one line break reads as no
        // text and writes as a line break (review M8 H-4).
        let final_newline = self
            .save_format(buffer, None)
            .is_some_and(|f| f.final_newline);
        if final_newline {
            content.push('\n');
        }
        Some(content)
    }

    /// Runs a command the user allowed (or that needs no confirmation).
    fn agent_run(&mut self, id: SessionId, rid: RequestId, spec: TerminalSpec) {
        self.effects
            .push(Effect::Agent(Box::new(AgentCommand::RunTerminal {
                session: id,
                id: rid,
                terminal: Box::new(spec),
            })));
    }

    // ---------------------------------------------------------------------------------------
    // Questions.
    // ---------------------------------------------------------------------------------------

    /// Asks the next agent question, when no typed key can answer it by accident.
    pub(super) fn next_agent_question(&mut self) {
        if self.agents.questions.is_empty() || self.input.is_some() || !self.ready_for_check() {
            return;
        }
        let Some(question) = self.agents.questions.pop_front() else {
            return;
        };
        let Some(prompt) = self.agent_prompt_for(&question) else {
            return;
        };
        let id = question.session();
        self.ask(prompt, PromptPurpose::Agent(Box::new(question)));
        self.agent_header(id);
    }

    /// The prompt that asks `question`.
    fn agent_prompt_for(&self, question: &Question) -> Option<Prompt> {
        let session = self.agents.session(question.session())?;
        let who = format!("Agent {} (session {})", session.name(), session.id);
        let choice = |label: &str| PromptChoice {
            label: label.to_string(),
            key: label
                .chars()
                .next()
                .and_then(|c| c.to_lowercase().next())
                .unwrap_or(' '),
        };
        let (message, choices) = match question {
            Question::Permission {
                tool,
                kind,
                options,
                ..
            } => {
                let title = tool.title.clone().unwrap_or_else(|| "a tool call".into());
                let mut message = format!("{who} asks permission: {title} ({kind:?})");
                if let Some(locations) = tool.locations.as_ref().filter(|l| !l.is_empty()) {
                    message.push_str(&format!("\nFiles: {}", locations.join(", ")));
                }
                // Each of the agent's answers has a key of its own, so that the user sees
                // which one a key picks (review M8 M-2).
                let mut choices = vec![choice("Reject")];
                for (i, option) in options.iter().take(9).enumerate() {
                    let key =
                        char::from_digit(u32::try_from(i + 1).unwrap_or(9), 10).unwrap_or('9');
                    let how = match option.kind {
                        PermissionKind::AllowOnce => "allows this call",
                        PermissionKind::AllowAlways => "allows such calls from now on",
                        PermissionKind::RejectOnce => "rejects this call",
                        PermissionKind::RejectAlways => "rejects such calls from now on",
                    };
                    message.push_str(&format!("\n{key}: {} ({how})", option.name));
                    choices.push(PromptChoice {
                        label: format!("{key} {}", option.name),
                        key,
                    });
                }
                if kind.writes() {
                    message.push_str(
                        "\nAllowing it also allows the agent's writes in the project for the \
                         turn; allowing such calls, for the session.",
                    );
                } else if kind.runs() {
                    message.push_str(
                        "\nAllowing it lets the agent run one command without asking again.",
                    );
                }
                (message, choices)
            }
            Question::Read { path, place, .. } => {
                let mut message = format!("{who} wants to read {path}");
                message.push_str(&place_risk(place, &session.root));
                (message, vec![choice("Refuse"), choice("Allow once")])
            }
            Question::Write {
                path,
                place,
                content,
                ..
            } => {
                let mut message = format!("{who} wants to write {path}");
                let location = Location::new(session.env.clone(), path.clone());
                let lines = content.lines().count();
                match self.buffer_content(&location) {
                    Some(old) => {
                        let (added, removed) = super::agent_edit::line_change(&old, content);
                        message.push_str(&format!(" (+{added} -{removed} lines)"));
                    }
                    None => message.push_str(&format!(" ({lines} lines)")),
                }
                message.push_str(&place_risk(place, &session.root));
                let mut choices = vec![choice("Refuse"), choice("Allow once")];
                if *place == Place::Inside {
                    message.push_str("\nSession allows its writes in the project for the session.");
                    choices.push(choice("Session"));
                }
                (message, choices)
            }
            Question::Keep { path, .. } => (
                format!(
                    "{who} wrote {path}, which has unsaved changes of yours.\nKeep yours \
                     (the agent's write fails), or take the agent's (your changes are lost)?"
                ),
                vec![choice("Yours"), choice("Agent's")],
            ),
            Question::Command { spec, .. } => {
                let message = format!(
                    "{who} wants to run: {}\nin {}\nSession allows its commands for the session.",
                    spec.command_line(),
                    spec.cwd
                );
                (
                    message,
                    vec![choice("Refuse"), choice("Allow once"), choice("Session")],
                )
            }
            Question::SignIn { methods, .. } => {
                let mut message = format!("{who} needs you to sign in. How?");
                let mut choices = vec![choice("Later")];
                for (i, method) in methods.iter().take(9).enumerate() {
                    let key =
                        char::from_digit(u32::try_from(i + 1).unwrap_or(9), 10).unwrap_or('9');
                    let kind = if method.terminal_args.is_some() {
                        " (in the terminal)"
                    } else {
                        ""
                    };
                    message.push_str(&format!("\n{key}: {}{kind}", method.name));
                    if let Some(description) = &method.description {
                        message.push_str(&format!(" — {description}"));
                    }
                    choices.push(PromptChoice {
                        label: format!("{key} {}", method.name),
                        key,
                    });
                }
                (message, choices)
            }
            Question::TurnEnded { turn, .. } => {
                let files = session
                    .turns
                    .iter()
                    .find(|t| t.turn == *turn)
                    .map_or(0, |t| t.files.len());
                (
                    format!("{who} changed {files} file(s) in turn {turn}."),
                    vec![
                        choice("Later"),
                        choice("View changes"),
                        choice("Accept"),
                        choice("Reject"),
                    ],
                )
            }
            Question::CleanStart { buffers, .. } => {
                let names: Vec<String> = buffers
                    .iter()
                    .filter_map(|b| self.buffers.get(*b))
                    .map(|b| b.display_name())
                    .collect();
                (
                    format!(
                        "These buffers have unsaved changes, which the agent's edits would \
                         mix with: {}",
                        names.join(", ")
                    ),
                    vec![
                        choice("Cancel"),
                        choice("Save and send"),
                        choice("Ignore and send"),
                    ],
                )
            }
            Question::RestoreChanged { path, turn, .. } => (
                format!(
                    "{path} changed after the agent wrote it in turn {turn}. Restore the \
                     version from before the turn anyway?"
                ),
                vec![choice("Keep it"), choice("Restore")],
            ),
        };
        Some(Prompt { message, choices })
    }

    /// The user answered an agent question with choice `picked` (0 is the first, safe one).
    pub(super) fn agent_answered(&mut self, question: Question, picked: usize) {
        let id = question.session();
        match question {
            Question::Permission {
                session,
                id: rid,
                tool,
                kind,
                options,
            } => {
                // Reject picks the agent's answer that rejects this call, or else the one that
                // rejects such calls: ACP keeps "cancelled" for a cancelled turn (review M8
                // M-2).
                let option = match picked.checked_sub(1) {
                    Some(i) => options.get(i),
                    None => options
                        .iter()
                        .find(|o| o.kind == PermissionKind::RejectOnce)
                        .or_else(|| {
                            options
                                .iter()
                                .find(|o| o.kind == PermissionKind::RejectAlways)
                        }),
                };
                let allowed = option.is_some_and(|o| o.kind.allows());
                if let Some(s) = self.agents.session_mut(session) {
                    if allowed {
                        let always = option.is_some_and(|o| o.kind == PermissionKind::AllowAlways);
                        if kind.writes() {
                            s.turn_writes = true;
                            s.session_writes |= always;
                        }
                        if kind.runs() {
                            // One command, the call's own: later ones are asked about (review
                            // M8 C-2).
                            s.command_permits = s.command_permits.saturating_add(1);
                        }
                    }
                    let note = match option {
                        Some(o) => format!("you chose: {}", o.name),
                        None => "you rejected it".to_string(),
                    };
                    s.transcript.set_tool_note(&tool.id, Some(note));
                }
                let reply = Reply::Permission(option.map(|o| o.id.clone()));
                self.agent_reply(session, rid, reply);
            }
            Question::Read {
                session,
                id: rid,
                path,
                line,
                limit,
                ..
            } => {
                if picked == 1 {
                    self.agent_note(session, format!("you allowed reading {path}"));
                    self.agent_serve_read(session, rid, &path, line, limit);
                } else {
                    self.agent_note(session, format!("you refused reading {path}"));
                    self.agent_reply(
                        session,
                        rid,
                        Reply::Error("the user refused the read".into()),
                    );
                }
            }
            Question::Write {
                session,
                id: rid,
                path,
                content,
                ..
            } => match picked {
                1 | 2 => {
                    if picked == 2
                        && let Some(s) = self.agents.session_mut(session)
                    {
                        s.session_writes = true;
                    }
                    self.agent_write(session, rid, path, content);
                }
                _ => {
                    self.agent_note(session, format!("you refused writing {path}"));
                    self.agent_reply(
                        session,
                        rid,
                        Reply::Error("the user refused the write".into()),
                    );
                }
            },
            Question::Keep {
                session,
                id: rid,
                path,
                content,
            } => {
                if picked == 1 {
                    self.agent_write_over(session, rid, path, content);
                } else {
                    self.agent_note(session, format!("you kept your unsaved changes of {path}"));
                    self.agent_reply(
                        session,
                        rid,
                        Reply::Error(
                            "the file has unsaved changes the user kept; read it again".into(),
                        ),
                    );
                }
            }
            Question::Command {
                session,
                id: rid,
                spec,
            } => match picked {
                1 | 2 => {
                    // "Allow once" runs this command only (review M8 C-2).
                    if picked == 2
                        && let Some(s) = self.agents.session_mut(session)
                    {
                        s.session_commands = true;
                    }
                    self.agent_run(session, rid, spec);
                }
                _ => {
                    self.agent_note(session, format!("you refused: {}", spec.command_line()));
                    self.agent_reply(
                        session,
                        rid,
                        Reply::Error("the user refused the command".into()),
                    );
                }
            },
            Question::SignIn {
                session,
                methods,
                command,
            } => {
                let Some(method) = picked.checked_sub(1).and_then(|i| methods.get(i)) else {
                    self.agent_note(session, "not signed in; :Agent restart asks again");
                    return;
                };
                self.agent_sign_in(session, method, &command);
            }
            Question::TurnEnded { session, turn } => match picked {
                1 => self.agent_review(session, Some(turn)),
                2 => self.agent_accept(session, Some(turn)),
                3 => self.agent_reject(session, Some(turn)),
                _ => self.agent_note(session, format!("turn {turn}: gr or :Agent review later")),
            },
            Question::CleanStart { session, buffers } => match picked {
                1 => self.agent_save_then_send(session, buffers),
                2 => self.agent_send_now(session),
                _ => self.info("guru: not sent"),
            },
            Question::RestoreChanged {
                session,
                turn,
                path,
            } => self.agent_restore_answered(session, turn, &path, picked == 1),
        }
        self.agent_header(id);
    }

    /// Signs in with `method`: a method that runs in the terminal runs the agent's own
    /// program with the terminal handed over, then the session opens again.
    fn agent_sign_in(&mut self, id: SessionId, method: &AuthMethod, command: &[String]) {
        match &method.terminal_args {
            None => {
                self.agent_note(id, format!("signing in: {}", method.name));
                self.effects
                    .push(Effect::Agent(Box::new(AgentCommand::Authenticate {
                        session: id,
                        method: method.id.clone(),
                    })));
            }
            Some(args) => {
                let Some(session) = self.agents.session(id) else {
                    return;
                };
                // The values go in the command's environment, never on its command line,
                // where others could read them. `ssh -t` can carry them only on its command
                // line, so on an SSH host the agent's sign-in gets only the variables the
                // agent names for it (review M8 H-5).
                let ssh = matches!(session.env, EnvId::Ssh(_));
                let withheld = ssh && !session.config.environment.is_empty();
                let environment: Vec<(String, String)> = session
                    .config
                    .environment
                    .iter()
                    .filter(|_| !ssh)
                    .cloned()
                    .chain(method.terminal_env.iter().cloned())
                    .collect();
                let line = command
                    .iter()
                    .chain(args)
                    .map(|w| shell_word(w))
                    .collect::<Vec<_>>()
                    .join(" ");
                let place = Location::new(session.env.clone(), session.root.clone());
                if withheld {
                    let name = session.config.name.clone();
                    self.agent_note(
                        id,
                        format!(
                            "the environment of [agents.{name}] stays off the sign-in on an SSH \
                             host, where ssh would show it to every user; set it on the host"
                        ),
                    );
                }
                self.agent_note(id, format!("signing in in the terminal: {line}"));
                self.start_agent_shell(line, environment, place, id, method.id.clone());
            }
        }
    }

    /// A sign-in that ran in the terminal ended: the session opens again.
    pub(super) fn agent_signed_in(&mut self, id: SessionId, method: String) {
        self.effects
            .push(Effect::Agent(Box::new(AgentCommand::Authenticate {
                session: id,
                method,
            })));
    }

    // ---------------------------------------------------------------------------------------
    // The pane.
    // ---------------------------------------------------------------------------------------

    /// The windows of the current tab page that show an agent's transcript and prompt.
    fn agent_pane_windows(
        &self,
    ) -> (
        Option<crate::core::layout::WindowId>,
        Option<crate::core::layout::WindowId>,
    ) {
        let mut transcript = None;
        let mut prompt = None;
        for id in self.window_ids() {
            let Some(buffer) = self.window_by_id(id).map(|w| w.buffer()) else {
                continue;
            };
            match self.buffers.get(buffer).map(|b| b.kind()) {
                Some(BufferKind::AgentTranscript) => transcript = transcript.or(Some(id)),
                Some(BufferKind::AgentPrompt) => prompt = prompt.or(Some(id)),
                _ => {}
            }
        }
        (transcript, prompt)
    }

    /// Shows session `id` in the pane of the current tab page, opening the pane if needed;
    /// `focus` goes to the prompt.
    fn agent_show(&mut self, id: SessionId, focus: bool) {
        self.ensure_agent_buffers(id);
        let Some((transcript, prompt)) = self
            .agents
            .session(id)
            .map(|s| (s.transcript_buffer, s.prompt_buffer))
        else {
            return;
        };
        self.agents.shown = Some(id);
        let previous = self.window_id();
        let (t_window, p_window) = self.agent_pane_windows();
        let t_window = match t_window {
            Some(window) => {
                let _ = self.with_window(window, |editor| {
                    editor.show_buffer(transcript, Leave::Hide, ReturnColumn::LineStart);
                });
                window
            }
            None => {
                let width =
                    (usize::from(self.screen_width) * 2 / 5).clamp(PANE_WIDTH.0, PANE_WIDTH.1);
                if !self.split_window(Direction::Row, Some(width), Some(true)) {
                    return;
                }
                self.show_buffer(transcript, Leave::Hide, ReturnColumn::LineStart);
                self.agent_window_options();
                let window = self.window_id();
                self.tab.layout.set_fixed_width(window, true);
                window
            }
        };
        let p_window = match p_window {
            Some(window) => {
                let _ = self.with_window(window, |editor| {
                    editor.show_buffer(prompt, Leave::Hide, ReturnColumn::LineStart);
                });
                window
            }
            None => {
                self.enter_window(t_window);
                if !self.split_window_at(Direction::Column, Some(PROMPT_HEIGHT), None, Some(true)) {
                    return;
                }
                self.show_buffer(prompt, Leave::Hide, ReturnColumn::LineStart);
                self.agent_window_options();
                let window = self.window_id();
                self.tab.layout.set_fixed_width(window, true);
                window
            }
        };
        self.agent_follow_end(transcript);
        self.agent_header(id);
        self.layout();
        if focus {
            self.enter_window(p_window);
        } else if self.window_by_id(previous).is_some() {
            self.enter_window(previous);
        }
        self.redraw = true;
    }

    /// Sets the options of a pane window: text wraps, and no gutter takes room.
    fn agent_window_options(&mut self) {
        for (id, value) in [
            (OptionId::Number, OptionValue::Bool(false)),
            (OptionId::RelativeNumber, OptionValue::Bool(false)),
            (OptionId::List, OptionValue::Bool(false)),
            (OptionId::Wrap, OptionValue::Bool(true)),
            (OptionId::SignColumn, OptionValue::String("no".into())),
            (OptionId::CursorLine, OptionValue::Bool(false)),
        ] {
            let _ = self.window.options_mut().set(id, value);
        }
    }

    /// Closes the pane's windows in the current tab page.
    fn agent_hide(&mut self) {
        let (transcript, prompt) = self.agent_pane_windows();
        for window in [prompt, transcript].into_iter().flatten() {
            let _ = self.close_window(window, Leave::Hide);
        }
        self.redraw = true;
    }

    /// Moves the cursor of windows showing a transcript to its end, so that it follows new
    /// text.
    fn agent_follow_end(&mut self, buffer: BufferId) {
        let Some(last) = self.buffers.get(buffer).map(|b| b.text().last_line()) else {
            return;
        };
        let windows: Vec<_> = self
            .window_ids()
            .into_iter()
            .filter(|&id| self.window_by_id(id).is_some_and(|w| w.buffer() == buffer))
            .collect();
        for id in windows {
            let _ = self.with_window(id, |editor| {
                editor.set_cursor_position(Position::new(last, ByteCol::ZERO));
            });
        }
    }

    /// Renders the transcripts that changed into their buffers, keeping windows that showed
    /// the end at the end, and starts the agent saves that wait.
    pub(super) fn collect_agent(&mut self) {
        let ids: Vec<SessionId> = self.agents.sessions.iter().map(|s| s.id).collect();
        for id in ids {
            self.ensure_agent_buffers(id);
        }
        let mut changed = Vec::new();
        for session in &mut self.agents.sessions {
            if let Some(rendered) = session.transcript.render() {
                changed.push((session.transcript_buffer, rendered));
            }
        }
        for (buffer, rendered) in changed {
            let Some(last) = self.buffers.get(buffer).map(|b| b.text().last_line()) else {
                continue;
            };
            // Windows at the end follow the text; the others stay where the user scrolled
            // them, current or not (review M8 M-1).
            let following: Vec<_> = self
                .window_ids()
                .into_iter()
                .filter(|&id| {
                    self.window_by_id(id)
                        .is_some_and(|w| w.buffer() == buffer && w.cursor().line == last)
                })
                .collect();
            if let Some(buf) = self.buffers.get_mut(buffer) {
                buf.replace_listing_end(rendered.from, &rendered.text);
            }
            self.search.texts.remove(buffer);
            let Some(last) = self.buffers.get(buffer).map(|b| b.text().last_line()) else {
                continue;
            };
            for id in following {
                let _ = self.with_window(id, |editor| {
                    editor.set_cursor_position(Position::new(last, ByteCol::ZERO));
                });
            }
            self.clamp_other_windows(buffer);
            if self.window.buffer() == buffer {
                let cursor = super::clamp_position(
                    self.buffers
                        .get(buffer)
                        .map(|b| b.text())
                        .unwrap_or(&Text::new()),
                    self.window.cursor(),
                    false,
                );
                self.set_cursor_position(cursor);
            }
            self.redraw = true;
        }
        self.next_agent_save();
    }

    /// Writes a session's header into its transcript's name, which the status line shows,
    /// and its context into its prompt's.
    pub(super) fn agent_header(&mut self, id: SessionId) {
        let asking = self.agents.questions.iter().any(|q| q.session() == id)
            || matches!(&self.prompt, Some((_, PromptPurpose::Agent(q))) if q.session() == id);
        let Some(session) = self.agents.session(id) else {
            return;
        };
        // Short, so that the agent's name fits a narrow pane's status line.
        let mut header = format!("{} #{}", session.name(), session.id);
        if let Some(mode) = &session.mode {
            header.push_str(&format!(" [{mode}]"));
        }
        header.push_str(&format!(": {}", state_word(session, asking)));
        let context = if session.attachments.is_empty() {
            "Prompt (<CR> sends)".to_string()
        } else {
            let labels: Vec<String> = session
                .attachments
                .iter()
                .map(|a| a.label(&session.root))
                .collect();
            format!("Context: {}", labels.join(", "))
        };
        let (transcript, prompt) = (session.transcript_buffer, session.prompt_buffer);
        if let Some(buf) = self.buffers.get_mut(transcript) {
            buf.set_listing_name(&header);
        }
        if let Some(buf) = self.buffers.get_mut(prompt) {
            buf.set_listing_name(&context);
        }
        self.redraw = true;
    }

    // ---------------------------------------------------------------------------------------
    // Keys.
    // ---------------------------------------------------------------------------------------

    /// Returns `true` for the pane's own keys in Normal mode: `<CR>` in the prompt sends it,
    /// `<C-c>` in either window cancels the turn, and `gr` in the transcript reviews the turn
    /// under the cursor.
    pub(super) fn agent_takes_key(&self, key: KeyInput) -> bool {
        if self.mode != crate::core::edit::Mode::Normal || self.visual.is_some() {
            return false;
        }
        let kind = self.buffers.get(self.window.buffer()).map(|b| b.kind());
        let pending = self.parser.pending_keys();
        let modifiers = key.modifiers();
        let ctrl_c = key == KeyInput::ctrl('c');
        match kind {
            Some(BufferKind::AgentPrompt) => {
                pending.is_empty()
                    && ((key.code() == Key::Enter && !modifiers.ctrl && !modifiers.alt) || ctrl_c)
            }
            Some(BufferKind::AgentTranscript) => {
                (pending.is_empty() && ctrl_c) || (pending == "g" && key == KeyInput::char('r'))
            }
            _ => false,
        }
    }

    /// Runs a key that [`Editor::agent_takes_key`] accepted.
    pub(super) fn agent_key(&mut self, key: KeyInput) {
        self.parser.reset();
        if key == KeyInput::ctrl('c') {
            self.ex_agent("cancel", None);
        } else if key.code() == Key::Enter {
            self.ex_agent("send", None);
        } else {
            let line = self.window.cursor().line.get();
            let id = self.agents.session_of_buffer(self.window.buffer());
            // The turn under the cursor, if it changed files; else the last that did.
            let turn = id.and_then(|id| self.agents.session(id)).and_then(|s| {
                let turn = s.transcript.turn_at_line(line)?;
                s.turns
                    .iter()
                    .any(|t| t.turn == turn && t.is_open())
                    .then_some(turn)
            });
            match (id, turn) {
                (Some(id), Some(turn)) => self.agent_review(id, Some(turn)),
                (Some(id), None) => self.agent_review(id, None),
                _ => {}
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // `:Agent`.
    // ---------------------------------------------------------------------------------------

    /// `:[range]Agent {subcommand}` (design §16.4).
    pub(super) fn ex_agent(&mut self, args: &str, lines: Option<(LineIdx, LineIdx)>) {
        let mut words = args.split_whitespace();
        let action = words.next().unwrap_or("toggle");
        let rest: Vec<&str> = words.collect();
        let target = self.agent_target();
        let need = |editor: &mut Self| -> Option<SessionId> {
            if target.is_none() {
                editor.error("guru: no agent session; :Agent new starts one");
            }
            target
        };
        match (action, rest.as_slice()) {
            ("new", []) => self.agent_new(None),
            ("new", [name]) => self.agent_new(Some(name)),
            ("toggle", []) => {
                let (transcript, _) = self.agent_pane_windows();
                if transcript.is_some() {
                    self.agent_hide();
                } else if let Some(id) = target {
                    self.agent_show(id, true);
                } else {
                    self.agent_new(None);
                }
            }
            ("sessions", []) => self.agent_sessions(),
            ("show", [n]) => match n.parse::<u64>().map(SessionId) {
                Ok(id) if self.agents.session(id).is_some() => self.agent_show(id, true),
                _ => self.error(format!("guru: no agent session {n}")),
            },
            ("send", []) => {
                if let Some(id) = need(self) {
                    self.agent_send(id);
                }
            }
            ("cancel", []) => {
                if let Some(id) = need(self) {
                    self.agent_cancel(id);
                }
            }
            ("stop", []) => {
                if let Some(id) = need(self) {
                    self.agent_stop(id);
                }
            }
            ("restart", []) => {
                if let Some(id) = need(self) {
                    self.agent_restart(id);
                }
            }
            ("log", []) => {
                if let Some(id) = need(self) {
                    self.effects
                        .push(Effect::Agent(Box::new(AgentCommand::ReadLog {
                            session: id,
                        })));
                }
            }
            ("mode", modes) => {
                if let Some(id) = need(self) {
                    self.agent_mode(id, modes.first().copied());
                }
            }
            ("add", []) => {
                if let Some(id) = need(self) {
                    self.agent_add(id, lines, false);
                }
            }
            ("add", ["diagnostics"]) => {
                if let Some(id) = need(self) {
                    self.agent_add(id, None, true);
                }
            }
            ("review" | "accept" | "reject", turns) => {
                let Some(id) = need(self) else {
                    return;
                };
                let turn = match turns {
                    [] => None,
                    [n] => match n.parse::<u64>() {
                        Ok(turn) => Some(turn),
                        Err(_) => {
                            self.error(format!("guru: not a turn number: {n}"));
                            return;
                        }
                    },
                    _ => {
                        self.error(format!("E488: Trailing characters: {}", turns.join(" ")));
                        return;
                    }
                };
                match action {
                    "review" => self.agent_review(id, turn),
                    "accept" => self.agent_accept(id, turn),
                    _ => self.agent_reject(id, turn),
                }
            }
            ("help", []) => {
                let _ = self.help("agent");
            }
            _ => self.error(format!("guru: unknown :Agent command: {}", args.trim())),
        }
    }

    /// `:Agent sessions`: picks a session to show.
    fn agent_sessions(&mut self) {
        if self.agents.sessions.is_empty() {
            self.error("guru: no agent session; :Agent new starts one");
            return;
        }
        let items: Vec<PickerItem> = self
            .agents
            .sessions
            .iter()
            .map(|s| PickerItem {
                text: format!(
                    "{}: {} ({}) in {}",
                    s.id,
                    s.name(),
                    state_word(s, false),
                    Location::new(s.env.clone(), s.root.clone())
                ),
                target: PickTarget::AgentSession(s.id.0),
            })
            .collect();
        self.open_items_picker(PickerSource::AgentSessions, items);
    }

    /// A session was picked.
    pub(super) fn agent_session_picked(&mut self, id: u64) {
        self.agent_show(SessionId(id), true);
    }

    fn agent_cancel(&mut self, id: SessionId) {
        let running = self.agents.session(id).is_some_and(|s| s.turn.is_some());
        if !running {
            self.info("guru: no turn is running");
            return;
        }
        self.effects
            .push(Effect::Agent(Box::new(AgentCommand::Cancel {
                session: id,
            })));
        // Questions about the turn are answered "cancelled", as ACP asks of clients.
        self.drop_agent_questions(id);
        self.agent_note(id, "cancelling the turn");
    }

    fn agent_stop(&mut self, id: SessionId) {
        self.drop_agent_questions(id);
        self.effects
            .push(Effect::Agent(Box::new(AgentCommand::Stop { session: id })));
        if let Some(session) = self.agents.session_mut(id)
            && matches!(
                session.state,
                SessionState::Starting | SessionState::SigningIn
            )
        {
            session.state = SessionState::Ended("stopped".into());
        }
        self.agent_note(id, "stopping the agent");
        self.agent_header(id);
    }

    fn agent_mode(&mut self, id: SessionId, mode: Option<&str>) {
        let Some(session) = self.agents.session(id) else {
            return;
        };
        let modes: Vec<String> = session
            .info
            .as_ref()
            .map(|i| i.modes.iter().map(|m| m.id.clone()).collect())
            .unwrap_or_default();
        match mode {
            None if modes.is_empty() => self.info("guru: the agent offers no modes"),
            None => {
                let current = session.mode.clone().unwrap_or_default();
                let shown: Vec<String> = modes
                    .iter()
                    .map(|m| {
                        if *m == current {
                            format!("[{m}]")
                        } else {
                            m.clone()
                        }
                    })
                    .collect();
                self.info(format!("modes: {}", shown.join(" ")));
            }
            Some(mode) if !modes.iter().any(|m| m == mode) => {
                self.error(format!("guru: the agent offers no mode {mode}"));
            }
            Some(mode) => self
                .effects
                .push(Effect::Agent(Box::new(AgentCommand::SetMode {
                    session: id,
                    mode: mode.to_string(),
                }))),
        }
    }

    /// The modes of the session `:Agent` acts on that start with `word`.
    pub(super) fn agent_mode_names(&self, word: &str) -> Vec<String> {
        self.agent_target()
            .and_then(|id| self.agents.session(id))
            .and_then(|s| s.info.as_ref())
            .map(|info| {
                info.modes
                    .iter()
                    .map(|m| m.id.clone())
                    .filter(|m| m.starts_with(word))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `:[range]Agent add [diagnostics]`: attaches the current buffer, some of its lines, or
    /// its diagnostics to the next prompt.
    fn agent_add(&mut self, id: SessionId, lines: Option<(LineIdx, LineIdx)>, diagnostics: bool) {
        let buffer = self.window.buffer();
        let Some(location) = self.buffers.get(buffer).and_then(|b| b.location()).cloned() else {
            self.error("guru: :Agent add attaches a file's buffer");
            return;
        };
        let attachment = if diagnostics {
            let list: Vec<String> = self
                .lsp
                .diagnostics
                .get(&buffer)
                .map(|d| {
                    d.all()
                        .into_iter()
                        .map(|d| {
                            format!(
                                "{}:{}: {}: {}",
                                location.path,
                                d.start.line.get() + 1,
                                d.severity.word(),
                                d.summary()
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            if list.is_empty() {
                self.info("guru: the buffer has no diagnostics");
                return;
            }
            Attachment::Diagnostics {
                location,
                text: list.join("\n"),
            }
        } else {
            Attachment::File {
                location,
                lines: lines.map(|(a, b)| (a.get() + 1, b.get() + 1)),
            }
        };
        let Some(session) = self.agents.session_mut(id) else {
            return;
        };
        let label = attachment.label(&session.root);
        if !session.attachments.contains(&attachment) {
            session.attachments.push(attachment);
        }
        self.info(format!("guru: attached {label}"));
        self.agent_header(id);
    }

    // ---------------------------------------------------------------------------------------
    // Sending.
    // ---------------------------------------------------------------------------------------

    /// `:Agent send`: sends the prompt, once project buffers with unsaved changes are saved
    /// or the user chose to send anyway (design §16.5).
    fn agent_send(&mut self, id: SessionId) {
        let Some(session) = self.agents.session(id) else {
            return;
        };
        match &session.state {
            SessionState::Ready => {}
            SessionState::Starting | SessionState::SigningIn => {
                self.error("guru: the agent is not ready yet");
                return;
            }
            SessionState::Failed(_) | SessionState::Ended(_) => {
                self.error("guru: the agent is not running; :Agent restart starts it again");
                return;
            }
        }
        if session.turn.is_some() {
            self.error("guru: the agent is working; :Agent cancel stops it");
            return;
        }
        let empty = self
            .buffers
            .get(session.prompt_buffer)
            .is_none_or(|b| b.text().contents().trim().is_empty());
        if empty && session.attachments.is_empty() {
            self.error("guru: the prompt is empty");
            return;
        }
        let (env, root) = (session.env.clone(), session.root.clone());
        let unsaved: Vec<BufferId> = self
            .buffers
            .iter()
            .filter(|(_, b)| {
                b.is_modified()
                    && b.location().is_some_and(|l| {
                        l.env == env && crate::core::tree::is_within(&l.path, &root)
                    })
            })
            .map(|(id, _)| id)
            .collect();
        if unsaved.is_empty() {
            self.agent_send_now(id);
        } else {
            self.agents.questions.push_front(Question::CleanStart {
                session: id,
                buffers: unsaved,
            });
        }
    }

    /// Sends the prompt as it is.
    pub(super) fn agent_send_now(&mut self, id: SessionId) {
        let Some(session) = self.agents.session(id) else {
            return;
        };
        if session.state != SessionState::Ready || session.turn.is_some() {
            return;
        }
        let prompt_buffer = session.prompt_buffer;
        let text = self
            .buffers
            .get(prompt_buffer)
            .map(|b| b.text().contents())
            .unwrap_or_default();
        let attachments = session.attachments.clone();
        let root = session.root.clone();
        let mut blocks = Vec::new();
        if !text.trim().is_empty() {
            blocks.push(PromptBlock::Text(text.clone()));
        }
        let mut labels = Vec::new();
        for attachment in &attachments {
            labels.push(attachment.label(&root));
            match attachment {
                Attachment::File { location, lines } => {
                    let content = self.buffer_content(location);
                    match content {
                        Some(content) => {
                            let text = match lines {
                                Some((first, last)) => select_lines(
                                    &content,
                                    u32::try_from(*first).ok(),
                                    u32::try_from(last.saturating_sub(*first) + 1).ok(),
                                ),
                                None => content,
                            };
                            blocks.push(PromptBlock::Resource {
                                path: location.path.clone(),
                                lines: *lines,
                                text,
                            });
                        }
                        None => blocks.push(PromptBlock::Link {
                            path: location.path.clone(),
                            name: relative(&root, &location.path),
                        }),
                    }
                }
                Attachment::Diagnostics { location, text } => {
                    blocks.push(PromptBlock::Text(format!(
                        "Diagnostics of {}:\n{text}",
                        relative(&root, &location.path)
                    )));
                }
            }
        }
        let Some(session) = self.agents.session_mut(id) else {
            return;
        };
        session.last_turn += 1;
        let turn = session.last_turn;
        session.turn = Some(turn);
        session.turn_writes = false;
        session.command_permits = 0;
        session.attachments.clear();
        session.transcript.push(Entry::Message {
            turn,
            speaker: Speaker::User,
            text: text.trim_end().to_string(),
            attachments: labels,
        });
        self.effects
            .push(Effect::Agent(Box::new(AgentCommand::Prompt {
                session: id,
                turn,
                blocks,
            })));
        self.agent_clear_prompt(prompt_buffer);
        self.agent_header(id);
    }

    /// Empties the prompt as one undoable change, so that `u` brings the text back.
    fn agent_clear_prompt(&mut self, buffer: BufferId) {
        let Some(len) = self.buffers.get(buffer).map(|b| b.text().len_bytes()) else {
            return;
        };
        if len == 0 {
            return;
        }
        let edit = crate::core::text::Edit::delete(
            crate::core::text::ByteIdx::new(0)..crate::core::text::ByteIdx::new(len),
        );
        let _ = self.apply_transactions(
            buffer,
            vec![crate::core::text::Transaction::new(vec![edit])],
            crate::core::text::Bias::Left,
        );
    }
}

/// Why a path is risky, for the question about it.
fn place_risk(place: &Place, root: &EnvPath) -> String {
    match place {
        Place::Inside => String::new(),
        Place::Outside => format!(
            ", outside the project {root}. No permission covers files outside the project: they \
             may hold keys, or shell startup files that run code."
        ),
        Place::Protected(dir) => {
            let why = match dir.as_str() {
                ".git" => "Git's hooks and configuration run code",
                ".guru" => "guru's project configuration can run commands",
                ".devcontainer" => "the development container's definition runs commands",
                _ => "its files can run code",
            };
            format!(", in {dir}/ of the project: {why}. No permission covers it.")
        }
    }
}

/// A word quoted for a POSIX shell if it needs it.
fn shell_word(word: &str) -> String {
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
