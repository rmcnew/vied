//! The Language Server Protocol client's side in the editor (design §11, plan M5.2–M5.4).
//!
//! A buffer gets language servers once it holds a file whose language has some
//! (`language_servers`). The editor asks the LSP service where each server's project starts
//! and whether its program is installed; a server whose project is trusted (design D29)
//! starts, or is reused, and the buffer attaches to it. Until the project's trust is decided,
//! the buffer waits for the user's answer.
//!
//! Each attachment keeps the version the server last got, a copy of the text as the server
//! has it, and the transactions applied since. At the end of every event the editor sends
//! what changed: incremental changes to servers that take them, the whole text, at most every
//! [`FULL_SYNC_DELAY`], to servers that take only that. A wholesale replacement of the text
//! (a file read again) or a change that could not be queued sends the whole text next. When
//! the buffer is unloaded, renamed, wiped out, or changes its language, the server is told
//! the document closed.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use lsp_types::{
    DiagnosticServerCapabilities, DocumentDiagnosticParams, DocumentDiagnosticReport,
    DocumentDiagnosticReportResult, ProgressParamsValue, ServerCapabilities,
    TextDocumentIdentifier, TextDocumentSyncCapability, TextDocumentSyncKind,
    TextDocumentSyncSaveOptions, Uri, WorkDoneProgress,
};

use super::{Editor, MessageKind};
use crate::core::buffer::{BufferId, BufferKind, LoadState};
use crate::core::event::{Effect, TimerId};
use crate::core::location::{EnvId, EnvPath, Location};
use crate::core::lsp::config::{LspConfig, ServerConfig, language_id};
use crate::core::lsp::diagnostics::{BufferDiagnostics, Diagnostic, Report};
use crate::core::lsp::position::PositionEncoding;
use crate::core::lsp::protocol::{
    ClientNotification, ClientRequest, ClientResponse, ContentChange, FoundRoot, LspCommand,
    LspEvent, RootQuery, ServerKey, ServerNotification, ServerRequest, StartedServer,
};
use crate::core::lsp::sync::{MAX_INCREMENTAL_EDITS, changes, edit_count};
use crate::core::lsp::uri::path_to_uri;
use crate::core::options::{OptionId, OptionValue};
use crate::core::text::{ChangeSet, Text, Transaction};

/// How long after a change the whole text goes to a server that takes only whole texts.
pub(super) const FULL_SYNC_DELAY: Duration = Duration::from_millis(200);

/// The timer that sends whole texts once [`FULL_SYNC_DELAY`] has passed.
pub(super) const LSP_SYNC_TIMER: TimerId = TimerId(40);

/// How a server takes changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncKind {
    /// It does not want them.
    None,
    /// The whole text each time.
    Full,
    /// Ranges.
    Incremental,
}

/// Where a server is, as the editor knows it.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum ServerStatus {
    /// Asked to start.
    Starting,
    /// Running.
    Running(Box<StartedServer>),
    /// Exited unasked; it starts again after a wait, if it is given.
    Exited {
        reason: String,
        restart_in: Option<Duration>,
    },
    /// It could not start.
    Failed(String),
    /// Asked to stop.
    Stopping {
        /// Start it again once it has stopped (`:Lsp restart`).
        restart: bool,
    },
}

/// A server the editor uses.
#[derive(Debug, Clone)]
pub(super) struct ServerState {
    pub(super) config: Arc<ServerConfig>,
    pub(super) status: ServerStatus,
}

impl ServerState {
    /// The server's capabilities and encoding, while it runs.
    pub(super) fn running(&self) -> Option<&StartedServer> {
        match &self.status {
            ServerStatus::Running(started) => Some(started),
            _ => None,
        }
    }
}

/// A buffer's document at one server.
#[derive(Debug, Clone)]
pub(super) struct Attachment {
    pub(super) key: ServerKey,
    /// The document's URI, from the file's path when the buffer attached.
    pub(super) uri: Uri,
    /// The file, to notice a rename.
    location: Location,
    /// The language, to notice a change.
    language: String,
    /// Whether `didOpen` was sent to the server's current run.
    pub(super) opened: bool,
    /// The buffer's revision when the server last got its text.
    revision: u64,
    /// The version the server has.
    pub(super) version: i32,
    /// The text as the server has it.
    pub(super) copy: Text,
    /// The transactions applied since the last change sent.
    log: Vec<Transaction>,
    /// The next change sends the whole text.
    full: bool,
    /// When the first unsent change was made, for servers that take whole texts.
    dirty_since: Option<Duration>,
    /// A change could not be queued: the whole text waits [`FULL_SYNC_DELAY`] before it is
    /// sent, so that a full queue is not tried again at once.
    backoff: bool,
    /// The server takes requests for diagnostics and has a text it has not been asked about.
    pull: bool,
    /// The request for diagnostics waiting for its answer; a newer one cancels it.
    pull_request: Option<u64>,
    /// The id of the server's last full report, sent with the next request.
    result_id: Option<String>,
}

/// Why a buffer has no server, for `:Lsp info`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Unattached {
    /// Its program is not installed.
    NotInstalled { server: String, command: String },
    /// Its project is not trusted.
    NotTrusted { server: String, root: EnvPath },
    /// Its project's trust is being asked about.
    Asking { server: String, root: EnvPath },
}

/// The LSP side of one buffer.
#[derive(Debug, Clone, Default)]
pub(super) struct BufferLsp {
    /// The language and file the roots were asked for.
    asked: Option<(String, Location)>,
    pub(super) attachments: Vec<Attachment>,
    pub(super) unattached: Vec<Unattached>,
}

impl BufferLsp {
    /// Makes the buffer's servers be looked for again, as the configuration or trust
    /// changed.
    pub(super) fn forget_roots(&mut self) {
        self.asked = None;
    }
}

/// A request waiting for its response, with what it was for.
#[derive(Debug, Clone)]
pub(super) struct PendingRequest {
    pub(super) key: ServerKey,
    pub(super) buffer: BufferId,
    /// The buffer's revision when the request was sent.
    pub(super) revision: u64,
    pub(super) purpose: super::lsp_features::RequestPurpose,
}

/// Progress a server reports (`$/progress`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Progress {
    title: String,
    message: Option<String>,
    percentage: Option<u32>,
}

/// The editor's LSP state.
#[derive(Debug, Default)]
pub(super) struct LspState {
    pub(super) config: LspConfig,
    /// The servers, by key.
    pub(super) servers: HashMap<ServerKey, ServerState>,
    /// Each buffer's attachments.
    pub(super) buffers: HashMap<BufferId, BufferLsp>,
    /// Diagnostics, by buffer.
    pub(super) diagnostics: HashMap<BufferId, BufferDiagnostics>,
    /// Requests waiting for responses, by the editor's id.
    pub(super) pending: HashMap<u64, PendingRequest>,
    next_request: u64,
    /// Progress, by server and token.
    progress: BTreeMap<(ServerKey, String), Progress>,
    /// Buffers and servers waiting for a project's trust to be decided.
    pub(super) waiting: HashMap<(EnvId, EnvPath), Vec<(BufferId, ServerKey)>>,
    /// Roots whose trust has been asked about in this session but not answered.
    pub(super) asking: HashSet<(EnvId, EnvPath)>,
    /// Whether the sync timer is set.
    sync_timer: bool,
    /// Whether the state file was read, so that trust decisions are known.
    pub(super) trust_known: bool,
}

/// The LSP keys (design §11.5, G16): Neovim's defaults, which apply in buffers with a running
/// language server; elsewhere `K`, `gd`, and `gD` keep Vim's meaning.
pub(super) const LSP_MAPPINGS: &[(
    &str,
    crate::core::keymap::MapMode,
    crate::core::keymap::NamedAction,
)] = {
    use crate::core::keymap::MapMode::{Insert, Normal, Visual};
    use crate::core::keymap::NamedAction as A;
    &[
        ("K", Normal, A::LspHover),
        ("gd", Normal, A::LspDefinition),
        ("gD", Normal, A::LspDeclaration),
        ("grt", Normal, A::LspTypeDefinition),
        ("gri", Normal, A::LspImplementation),
        ("grr", Normal, A::LspReferences),
        ("grn", Normal, A::LspRename),
        ("gra", Normal, A::LspCodeAction),
        ("gra", Visual, A::LspCodeAction),
        ("gO", Normal, A::LspDocumentSymbols),
        ("]d", Normal, A::DiagnosticNext),
        ("[d", Normal, A::DiagnosticPrevious),
        ("<C-w>d", Normal, A::DiagnosticShow),
        ("<C-w><C-d>", Normal, A::DiagnosticShow),
        ("<C-s>", Insert, A::LspSignatureHelp),
    ]
};

/// The keymaps of the LSP keys.
pub(super) fn default_lsp_keymaps() -> crate::core::keymap::Keymaps {
    use crate::core::keymap::{
        Keymaps, MapDefinition, MapOrigin, MapRhs, ModeSet, NotationContext, parse_keys,
    };
    let mut keymaps = Keymaps::default();
    for &(lhs, mode, action) in LSP_MAPPINGS {
        let Ok(lhs) = parse_keys(lhs, NotationContext::default()) else {
            continue;
        };
        let _ = keymaps.define(MapDefinition {
            modes: ModeSet::of(mode),
            lhs,
            rhs: MapRhs::Action(action),
            remap: false,
            nowait: false,
            unique: false,
            origin: MapOrigin::Default,
        });
    }
    keymaps
}

impl LspState {
    /// The state of an editor that has seen no server yet.
    pub(super) fn new(config: LspConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }
}

/// The filetype of a buffer, if it has one.
fn filetype(options: &crate::core::options::LocalOptions) -> Option<String> {
    match options.get(OptionId::FileType) {
        Some(OptionValue::String(name)) if !name.is_empty() => Some(name.clone()),
        _ => None,
    }
}

/// How a server takes changes, and whether it wants the text with `didSave`.
fn sync_of(capabilities: &ServerCapabilities) -> (SyncKind, bool, bool) {
    let kind = |k: TextDocumentSyncKind| match k {
        TextDocumentSyncKind::FULL => SyncKind::Full,
        TextDocumentSyncKind::INCREMENTAL => SyncKind::Incremental,
        _ => SyncKind::None,
    };
    match &capabilities.text_document_sync {
        None => (SyncKind::None, false, false),
        Some(TextDocumentSyncCapability::Kind(k)) => (kind(*k), true, false),
        Some(TextDocumentSyncCapability::Options(options)) => {
            let save_text = match &options.save {
                Some(TextDocumentSyncSaveOptions::SaveOptions(save)) => {
                    save.include_text.unwrap_or(false)
                }
                _ => false,
            };
            let open_close = options.open_close.unwrap_or(false)
                || options
                    .change
                    .is_some_and(|k| k != TextDocumentSyncKind::NONE);
            (
                options.change.map_or(SyncKind::None, kind),
                open_close,
                save_text,
            )
        }
    }
}

/// The version of a document: the buffer's revision, as the protocol's 32-bit number.
/// The identifier a server gives its diagnostics, sent back when asking for them.
fn pull_identifier(capabilities: &ServerCapabilities) -> Option<String> {
    match capabilities.diagnostic_provider.as_ref()? {
        DiagnosticServerCapabilities::Options(options) => options.identifier.clone(),
        DiagnosticServerCapabilities::RegistrationOptions(options) => {
            options.diagnostic_options.identifier.clone()
        }
    }
}

fn version_of(revision: u64) -> i32 {
    i32::try_from(revision).unwrap_or(i32::MAX)
}

impl Editor {
    /// Takes news from the LSP service.
    pub(super) fn lsp_event(&mut self, event: LspEvent) {
        match event {
            LspEvent::RootsFound { buffer, roots } => self.lsp_roots_found(buffer, roots),
            LspEvent::Started(started) => {
                let key = started.key.clone();
                if let Some(server) = self.lsp.servers.get_mut(&key) {
                    server.status = ServerStatus::Running(started);
                }
                // The documents of the server's earlier run, if any, are opened again.
                for state in self.lsp.buffers.values_mut() {
                    for attachment in state.attachments.iter_mut().filter(|a| a.key == key) {
                        attachment.opened = false;
                    }
                }
                self.redraw = true;
            }
            LspEvent::StartFailed { key, error } => {
                if let Some(server) = self.lsp.servers.get_mut(&key) {
                    server.status = ServerStatus::Failed(error.clone());
                }
                self.error(format!("guru: {} could not start: {error}", key.name));
            }
            LspEvent::Exited {
                key,
                reason,
                restart_in,
            } => self.lsp_exited(key, reason, restart_in),
            LspEvent::Stopped { key } => self.lsp_stopped(key),
            LspEvent::Response { key, id, result } => self.lsp_response(&key, id, result),
            LspEvent::Notification { key, notification } => {
                self.lsp_notification(&key, notification);
            }
            LspEvent::Request { key, id, request } => match request {
                ServerRequest::ShowMessageRequest(params) => {
                    self.lsp_message_request(key, id, params);
                }
                ServerRequest::ApplyEdit(params) => self.lsp_apply_edit_request(key, id, params),
            },
            LspEvent::Log { key, text } => {
                let mut lines = vec![format!("{key}:")];
                if text.is_empty() {
                    lines.push("(no output)".to_string());
                } else {
                    lines.extend(text.lines().map(str::to_string));
                }
                self.show_output(lines);
            }
            LspEvent::Overflow { key, uri } => {
                let now = self.clock.now();
                for state in self.lsp.buffers.values_mut() {
                    for attachment in &mut state.attachments {
                        if attachment.key == key
                            && uri.as_ref().is_none_or(|u| *u == attachment.uri)
                        {
                            attachment.full = true;
                            attachment.backoff = true;
                            attachment.dirty_since = Some(now);
                        }
                    }
                }
            }
        }
    }

    fn lsp_exited(&mut self, key: ServerKey, reason: String, restart_in: Option<Duration>) {
        if let Some(server) = self.lsp.servers.get_mut(&key) {
            server.status = ServerStatus::Exited {
                reason: reason.clone(),
                restart_in,
            };
        }
        self.forget_server_state(&key);
        match restart_in {
            Some(wait) => self.warn(format!(
                "guru: {} exited ({reason}); starting it again in {} s",
                key.name,
                wait.as_secs()
            )),
            None => self.error(format!(
                "guru: {} exited ({reason}) and crashed too often to start again; \
                 :Lsp restart starts it",
                key.name
            )),
        }
    }

    fn lsp_stopped(&mut self, key: ServerKey) {
        let status = self.lsp.servers.get(&key).map(|s| s.status.clone());
        self.forget_server_state(&key);
        if status == Some(ServerStatus::Starting) {
            // Started again after the stop was asked for: the service starts it once the old
            // process is gone, and its documents open then.
            return;
        }
        let restart = matches!(status, Some(ServerStatus::Stopping { restart: true }));
        if restart {
            if let Some(server) = self.lsp.servers.get_mut(&key) {
                server.status = ServerStatus::Starting;
                let config = Arc::clone(&server.config);
                self.effects
                    .push(Effect::Lsp(Box::new(LspCommand::Start { key, config })));
            }
        } else {
            self.lsp.servers.remove(&key);
            for state in self.lsp.buffers.values_mut() {
                state.attachments.retain(|a| a.key != key);
            }
            self.redraw = true;
        }
    }

    /// Forgets what a server that is gone had: its documents' openness, diagnostics,
    /// progress, and the requests waiting for it.
    fn forget_server_state(&mut self, key: &ServerKey) {
        for state in self.lsp.buffers.values_mut() {
            for attachment in state.attachments.iter_mut().filter(|a| a.key == *key) {
                attachment.opened = false;
            }
        }
        for diagnostics in self.lsp.diagnostics.values_mut() {
            diagnostics.clear(key);
        }
        self.lsp.progress.retain(|(server, _), _| server != key);
        let mut dropped = Vec::new();
        self.lsp.pending.retain(|_, p| {
            let keep = p.key != *key;
            if !keep {
                dropped.push(p.clone());
            }
            keep
        });
        // No answer comes now: a write waiting for its formatting goes on without it.
        for p in dropped {
            if let super::lsp_features::RequestPurpose::Format { before_write: true } = p.purpose {
                self.format_before_write_failed(p.buffer, "the server stopped");
            }
        }
        self.redraw = true;
    }

    /// The service found the roots of a buffer's servers.
    fn lsp_roots_found(&mut self, buffer: BufferId, roots: Vec<FoundRoot>) {
        let Some(location) = self.buffers.get(buffer).and_then(|b| b.location()).cloned() else {
            return;
        };
        let decisions: Vec<Option<bool>> = roots
            .iter()
            .map(|found| self.trust_of(location.env.clone(), &found.root))
            .collect();
        let state = self.lsp.buffers.entry(buffer).or_default();
        state.unattached.clear();
        let mut attach = Vec::new();
        let mut ask = Vec::new();
        for (found, decision) in roots.into_iter().zip(decisions) {
            let Some(config) = self.lsp.config.server(&found.server) else {
                continue;
            };
            if !found.installed {
                state.unattached.push(Unattached::NotInstalled {
                    server: found.server.clone(),
                    command: config.command.clone(),
                });
                continue;
            }
            let key = ServerKey {
                env: location.env.clone(),
                name: found.server.clone(),
                root: found.root.clone(),
            };
            match decision {
                Some(true) => attach.push(key),
                Some(false) => state.unattached.push(Unattached::NotTrusted {
                    server: found.server,
                    root: found.root,
                }),
                None => {
                    state.unattached.push(Unattached::Asking {
                        server: found.server,
                        root: found.root.clone(),
                    });
                    ask.push(key);
                }
            }
        }
        // Servers the buffer had that it no longer gets (the configuration changed, or the
        // project is no longer trusted) close its document.
        let mut closed = Vec::new();
        let mut dropped = Vec::new();
        state.attachments.retain(|a| {
            let keep = attach.contains(&a.key);
            if !keep {
                if a.opened {
                    closed.push(LspCommand::Notify {
                        key: a.key.clone(),
                        notification: ClientNotification::DidClose { uri: a.uri.clone() },
                    });
                }
                if let Some(diagnostics) = self.lsp.diagnostics.get_mut(&buffer) {
                    diagnostics.clear(&a.key);
                }
                dropped.push(a.key.clone());
            }
            keep
        });
        self.effects
            .extend(closed.into_iter().map(|c| Effect::Lsp(Box::new(c))));
        // A server no buffer uses any more stops: the configuration no longer gives it to
        // any of them.
        for key in dropped {
            let used = self
                .lsp
                .buffers
                .values()
                .any(|s| s.attachments.iter().any(|a| a.key == key));
            if let Some(server) = self.lsp.servers.get_mut(&key)
                && !used
                && !matches!(server.status, ServerStatus::Stopping { .. })
            {
                server.status = ServerStatus::Stopping { restart: false };
                self.effects
                    .push(Effect::Lsp(Box::new(LspCommand::Stop { key })));
            }
        }
        for key in attach {
            self.lsp_attach(buffer, key);
        }
        for key in ask {
            let root = (key.env.clone(), key.root.clone());
            self.lsp
                .waiting
                .entry(root.clone())
                .or_default()
                .push((buffer, key));
            if self.lsp.asking.insert(root.clone()) {
                self.ask_trust(root.0, &root.1);
            }
        }
    }

    /// Attaches a buffer to a server, starting the server if it does not run.
    pub(super) fn lsp_attach(&mut self, buffer: BufferId, key: ServerKey) {
        let Some(buf) = self.buffers.get(buffer) else {
            return;
        };
        let (Some(location), Some(language)) = (buf.location().cloned(), filetype(buf.options()))
        else {
            return;
        };
        let Some(uri) = path_to_uri(&location.path) else {
            return;
        };
        let Some(config) = self.lsp.config.server(&key.name).cloned() else {
            return;
        };
        // A server that is stopping, because its configuration changed or it was stopped,
        // starts again, as configured now, once it has stopped.
        if let Some(server) = self.lsp.servers.get_mut(&key)
            && let ServerStatus::Stopping { restart } = &mut server.status
        {
            *restart = true;
            server.config = Arc::new(config.clone());
        }
        let state = self.lsp.buffers.entry(buffer).or_default();
        if state.attachments.iter().any(|a| a.key == key) {
            return;
        }
        state.unattached.retain(|u| match u {
            Unattached::Asking { server, .. } | Unattached::NotTrusted { server, .. } => {
                *server != key.name
            }
            Unattached::NotInstalled { .. } => true,
        });
        state.attachments.push(Attachment {
            key: key.clone(),
            uri,
            location,
            language,
            opened: false,
            revision: 0,
            version: 0,
            copy: Text::new(),
            log: Vec::new(),
            full: true,
            dirty_since: None,
            backoff: false,
            pull: false,
            pull_request: None,
            result_id: None,
        });
        if !self.lsp.servers.contains_key(&key) {
            let config = Arc::new(config);
            self.lsp.servers.insert(
                key.clone(),
                ServerState {
                    config: Arc::clone(&config),
                    status: ServerStatus::Starting,
                },
            );
            self.effects
                .push(Effect::Lsp(Box::new(LspCommand::Start { key, config })));
        }
    }

    /// A change was applied to a buffer: its diagnostics move, and its servers get the change
    /// with the next sync.
    pub(super) fn lsp_changed(&mut self, buffer: BufferId, change: &ChangeSet) {
        if let Some(diagnostics) = self.lsp.diagnostics.get_mut(&buffer) {
            diagnostics.map(change);
        }
        let Some(state) = self.lsp.buffers.get_mut(&buffer) else {
            return;
        };
        let now = self.clock.now();
        for attachment in state.attachments.iter_mut().filter(|a| a.opened) {
            attachment.log.push(change.transaction().clone());
            attachment.dirty_since.get_or_insert(now);
        }
    }

    /// A buffer was written: its servers are told (`didSave`).
    pub(super) fn lsp_saved(&mut self, buffer: BufferId) {
        self.lsp_flush(buffer);
        let Some(state) = self.lsp.buffers.get(&buffer) else {
            return;
        };
        let text = self.buffers.get(buffer).map(|b| b.text().clone());
        let mut out = Vec::new();
        for attachment in state.attachments.iter().filter(|a| a.opened) {
            let Some(started) = self
                .lsp
                .servers
                .get(&attachment.key)
                .and_then(ServerState::running)
            else {
                continue;
            };
            let (_, _, save_text) = sync_of(&started.capabilities);
            out.push(LspCommand::Notify {
                key: attachment.key.clone(),
                notification: ClientNotification::DidSave {
                    uri: attachment.uri.clone(),
                    text: if save_text { text.clone() } else { None },
                },
            });
        }
        self.effects
            .extend(out.into_iter().map(|c| Effect::Lsp(Box::new(c))));
    }

    /// Sends a buffer's unsent changes now, whatever the delay for whole texts: before a
    /// request, so that the server answers about the text the user sees.
    pub(super) fn lsp_flush(&mut self, buffer: BufferId) {
        self.lsp_sync(Some(buffer), true);
    }

    /// At the end of each event: asks for the roots of buffers that need them, closes the
    /// documents of buffers that changed or went away, opens documents at servers that run,
    /// and sends changes.
    pub(super) fn collect_lsp(&mut self) {
        // Servers wait for the trust decisions, and for the project's configuration, which
        // may configure them differently.
        if !self.lsp.trust_known || self.trust.project_pending {
            return;
        }
        self.lsp_find_roots();
        self.lsp_close_stale();
        self.lsp_sync(None, false);
        self.lsp_pull_diagnostics();
    }

    fn lsp_find_roots(&mut self) {
        let mut queries = Vec::new();
        let mut serverless = Vec::new();
        for (id, buf) in &self.buffers {
            if buf.kind() != BufferKind::File
                || !matches!(buf.load_state(), LoadState::Loaded | LoadState::New)
                || !buf.is_classified()
                || buf.is_skip_listed()
            {
                continue;
            }
            let (Some(location), Some(language)) = (buf.location(), filetype(buf.options())) else {
                continue;
            };
            let servers: Vec<RootQuery> = self
                .lsp
                .config
                .servers_for(&language)
                .map(|s| RootQuery {
                    server: s.name.clone(),
                    command: s.command.clone(),
                    markers: s.root_markers.clone(),
                })
                .collect();
            if servers.is_empty() {
                // The configuration gives the language no server now: any the buffer had go.
                if let Some(state) = self.lsp.buffers.get_mut(&id)
                    && !state.attachments.is_empty()
                {
                    state.asked = Some((language, location.clone()));
                    serverless.push(id);
                }
                continue;
            }
            let state = self.lsp.buffers.entry(id).or_default();
            let asked = (language, location.clone());
            if state.asked.as_ref() == Some(&asked) {
                continue;
            }
            state.asked = Some(asked);
            queries.push(LspCommand::FindRoots {
                buffer: id,
                location: location.clone(),
                servers,
            });
        }
        self.effects
            .extend(queries.into_iter().map(|c| Effect::Lsp(Box::new(c))));
        for buffer in serverless {
            self.lsp_roots_found(buffer, Vec::new());
        }
    }

    /// Closes the documents of buffers that were wiped out, unloaded, renamed, or given
    /// another language.
    fn lsp_close_stale(&mut self) {
        let mut closed = Vec::new();
        let mut gone = Vec::new();
        for (buffer, state) in &mut self.lsp.buffers {
            let buf = self.buffers.get(*buffer);
            let current = buf.filter(|b| {
                matches!(b.load_state(), LoadState::Loaded | LoadState::New)
                    && b.kind() == BufferKind::File
            });
            let location = current.and_then(|b| b.location());
            let language = current.and_then(|b| filetype(b.options()));
            state.attachments.retain(|a| {
                let keep =
                    location == Some(&a.location) && language.as_deref() == Some(&a.language);
                if !keep && a.opened {
                    closed.push(LspCommand::Notify {
                        key: a.key.clone(),
                        notification: ClientNotification::DidClose { uri: a.uri.clone() },
                    });
                }
                keep
            });
            // An unloaded buffer is asked about again once it is loaded; a renamed one or
            // one with another language, at once (the question differs).
            if current.is_none() {
                state.asked = None;
            }
            if buf.is_none() {
                gone.push(*buffer);
            }
        }
        for buffer in &gone {
            self.lsp.buffers.remove(buffer);
            self.lsp.diagnostics.remove(buffer);
        }
        self.effects
            .extend(closed.into_iter().map(|c| Effect::Lsp(Box::new(c))));
    }

    /// Opens documents at servers that run and sends changes; with `only`, for that buffer
    /// alone, and with `now`, whole texts too without waiting.
    fn lsp_sync(&mut self, only: Option<BufferId>, now: bool) {
        let time = self.clock.now();
        let mut out = Vec::new();
        let mut waiting = false;
        for (buffer, state) in &mut self.lsp.buffers {
            if only.is_some_and(|b| b != *buffer) {
                continue;
            }
            let Some(buf) = self.buffers.get(*buffer) else {
                continue;
            };
            let revision = buf.revision().get();
            for attachment in &mut state.attachments {
                let Some(started) = self
                    .lsp
                    .servers
                    .get(&attachment.key)
                    .and_then(ServerState::running)
                else {
                    continue;
                };
                let (kind, open_close, _) = sync_of(&started.capabilities);
                let pulls = started.capabilities.diagnostic_provider.is_some();
                if !attachment.opened {
                    attachment.opened = true;
                    attachment.revision = revision;
                    attachment.version = version_of(revision);
                    attachment.copy = buf.text().clone();
                    attachment.log.clear();
                    attachment.full = false;
                    attachment.dirty_since = None;
                    attachment.result_id = None;
                    if open_close || kind != SyncKind::None {
                        attachment.pull = pulls;
                        out.push(LspCommand::Notify {
                            key: attachment.key.clone(),
                            notification: ClientNotification::DidOpen {
                                uri: attachment.uri.clone(),
                                language_id: language_id(&attachment.language).to_string(),
                                version: attachment.version,
                                text: buf.text().clone(),
                            },
                        });
                    }
                    continue;
                }
                let expected = attachment.revision + attachment.log.len() as u64;
                if revision == attachment.revision && !attachment.full {
                    continue;
                }
                let delayed = attachment
                    .dirty_since
                    .is_some_and(|since| time.saturating_sub(since) < FULL_SYNC_DELAY);
                if attachment.backoff && delayed && !now {
                    waiting = true;
                    continue;
                }
                // A text replaced without a change set (read again) goes whole.
                let replaced = revision != expected;
                let change = match kind {
                    SyncKind::None => {
                        attachment.log.clear();
                        attachment.revision = revision;
                        attachment.copy = buf.text().clone();
                        attachment.full = false;
                        attachment.dirty_since = None;
                        continue;
                    }
                    SyncKind::Full => {
                        let due = now
                            || attachment
                                .dirty_since
                                .is_none_or(|since| time.saturating_sub(since) >= FULL_SYNC_DELAY);
                        if !due {
                            waiting = true;
                            continue;
                        }
                        vec![ContentChange::Full(buf.text().clone())]
                    }
                    SyncKind::Incremental => {
                        let incremental = !replaced
                            && !attachment.full
                            && edit_count(&attachment.log) <= MAX_INCREMENTAL_EDITS;
                        let built = if incremental {
                            changes(&mut attachment.copy, &attachment.log, started.encoding).ok()
                        } else {
                            None
                        };
                        built.unwrap_or_else(|| vec![ContentChange::Full(buf.text().clone())])
                    }
                };
                attachment.log.clear();
                attachment.revision = revision;
                attachment.version = version_of(revision);
                attachment.copy = buf.text().clone();
                attachment.full = false;
                attachment.backoff = false;
                attachment.dirty_since = None;
                attachment.pull = pulls;
                out.push(LspCommand::Notify {
                    key: attachment.key.clone(),
                    notification: ClientNotification::DidChange {
                        uri: attachment.uri.clone(),
                        version: attachment.version,
                        changes: change,
                    },
                });
            }
        }
        self.effects
            .extend(out.into_iter().map(|c| Effect::Lsp(Box::new(c))));
        if waiting && !self.lsp.sync_timer {
            self.lsp.sync_timer = true;
            self.effects.push(Effect::SetTimer {
                id: LSP_SYNC_TIMER,
                after: FULL_SYNC_DELAY,
            });
        }
    }

    /// The sync timer fired: whole texts that waited go out with this event's sync.
    pub(super) fn lsp_sync_timer(&mut self) {
        self.lsp.sync_timer = false;
    }

    /// Asks servers that take requests for diagnostics about the documents whose text they
    /// were just sent, or whose diagnostics they said changed. A newer request cancels the one
    /// still waiting, so at most one is waiting for each document (latest wins).
    fn lsp_pull_diagnostics(&mut self) {
        let mut due = Vec::new();
        for (buffer, state) in &mut self.lsp.buffers {
            for attachment in state.attachments.iter_mut().filter(|a| a.pull) {
                attachment.pull = false;
                let Some(started) = self
                    .lsp
                    .servers
                    .get(&attachment.key)
                    .and_then(ServerState::running)
                else {
                    continue;
                };
                if !attachment.opened {
                    continue;
                }
                let params = DocumentDiagnosticParams {
                    text_document: TextDocumentIdentifier {
                        uri: attachment.uri.clone(),
                    },
                    identifier: pull_identifier(&started.capabilities),
                    previous_result_id: attachment.result_id.clone(),
                    work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
                    partial_result_params: lsp_types::PartialResultParams::default(),
                };
                let purpose = super::lsp_features::RequestPurpose::PullDiagnostics {
                    revision: attachment.revision,
                };
                let previous = attachment.pull_request.take();
                due.push((*buffer, attachment.key.clone(), previous, params, purpose));
            }
        }
        for (buffer, key, previous, params, purpose) in due {
            if let Some(previous) = previous {
                self.lsp_cancel(previous);
            }
            let id = self.lsp_request(buffer, &key, ClientRequest::Diagnostic(params), purpose);
            if let Some(attachment) = self.lsp_attachment_mut(buffer, &key) {
                attachment.pull_request = Some(id);
            }
        }
    }

    /// A buffer's document at a server.
    fn lsp_attachment_mut(&mut self, buffer: BufferId, key: &ServerKey) -> Option<&mut Attachment> {
        self.lsp
            .buffers
            .get_mut(&buffer)?
            .attachments
            .iter_mut()
            .find(|a| a.key == *key)
    }

    /// Takes the diagnostics a server gave when asked about a document, if the server still
    /// has the text it was asked about; otherwise a newer request is already waiting.
    pub(super) fn lsp_pull_answered(
        &mut self,
        pending: &PendingRequest,
        revision: u64,
        report: DocumentDiagnosticReportResult,
    ) {
        let Some(attachment) = self.lsp_attachment_mut(pending.buffer, &pending.key) else {
            return;
        };
        attachment.pull_request = None;
        if !attachment.opened || attachment.revision != revision {
            return;
        }
        let items = match report {
            DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(full)) => {
                let full = full.full_document_diagnostic_report;
                attachment.result_id = full.result_id;
                full.items
            }
            DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Unchanged(same)) => {
                // What the server reported last still holds, moved through the edits since.
                attachment.result_id = Some(same.unchanged_document_diagnostic_report.result_id);
                return;
            }
            // Partial results come only for a partial result token, which guru never sends.
            DocumentDiagnosticReportResult::Partial(_) => return,
        };
        self.lsp_set_diagnostics(pending.buffer, &pending.key, Report::Pulled, &items);
    }

    /// Sends a request to a server for a buffer, after the buffer's unsent changes; returns
    /// its id, or `None` if the buffer has no running server that `wants` the request.
    pub(super) fn lsp_send(
        &mut self,
        buffer: BufferId,
        key: &ServerKey,
        request: ClientRequest,
        purpose: super::lsp_features::RequestPurpose,
    ) -> u64 {
        self.lsp_flush(buffer);
        self.lsp_request(buffer, key, request, purpose)
    }

    /// Sends a request to a server for a buffer as things are, without sending the buffer's
    /// changes first; returns its id.
    fn lsp_request(
        &mut self,
        buffer: BufferId,
        key: &ServerKey,
        request: ClientRequest,
        purpose: super::lsp_features::RequestPurpose,
    ) -> u64 {
        self.lsp.next_request += 1;
        let id = self.lsp.next_request;
        let revision = self.buffers.get(buffer).map_or(0, |b| b.revision().get());
        self.lsp.pending.insert(
            id,
            PendingRequest {
                key: key.clone(),
                buffer,
                revision,
                purpose,
            },
        );
        self.effects.push(Effect::Lsp(Box::new(LspCommand::Request {
            key: key.clone(),
            id,
            request,
        })));
        id
    }

    /// Cancels a request whose answer is no longer wanted.
    pub(super) fn lsp_cancel(&mut self, id: u64) {
        if let Some(pending) = self.lsp.pending.remove(&id) {
            self.effects.push(Effect::Lsp(Box::new(LspCommand::Cancel {
                key: pending.key,
                id,
            })));
        }
    }

    /// The attachments of a buffer to running servers, with each server's capabilities and
    /// encoding, the first one first.
    pub(super) fn lsp_running(&self, buffer: BufferId) -> Vec<(&Attachment, &StartedServer)> {
        let Some(state) = self.lsp.buffers.get(&buffer) else {
            return Vec::new();
        };
        state
            .attachments
            .iter()
            .filter(|a| a.opened)
            .filter_map(|a| {
                self.lsp
                    .servers
                    .get(&a.key)
                    .and_then(ServerState::running)
                    .map(|s| (a, s))
            })
            .collect()
    }

    /// Returns `true` if `version` is the version of the buffer's text that a server has
    /// and the buffer's text is still that text: no change since was made or is waiting to be
    /// sent. A server that does not have the document read the file, so its version counts
    /// only while the buffer is unmodified.
    pub(super) fn lsp_has_version(&self, buffer: BufferId, key: &ServerKey, version: i32) -> bool {
        let Some(buf) = self.buffers.get(buffer) else {
            return false;
        };
        let attachment = self
            .lsp
            .buffers
            .get(&buffer)
            .and_then(|s| s.attachments.iter().find(|a| a.key == *key && a.opened));
        match attachment {
            Some(a) => {
                a.version == version && a.log.is_empty() && a.revision == buf.revision().get()
            }
            None => !buf.is_modified(),
        }
    }

    /// Returns `true` if the current buffer has a running language server: its LSP keys
    /// apply (design G16).
    #[must_use]
    pub fn has_language_server(&self) -> bool {
        !self.lsp_running(self.window.buffer()).is_empty()
    }

    fn lsp_response(&mut self, key: &ServerKey, id: u64, result: Result<ClientResponse, String>) {
        let Some(pending) = self.lsp.pending.remove(&id) else {
            return;
        };
        if pending.key != *key {
            return;
        }
        self.lsp_answered(pending, result);
    }

    fn lsp_notification(&mut self, key: &ServerKey, notification: ServerNotification) {
        match notification {
            ServerNotification::PublishDiagnostics(params) => {
                self.lsp_publish_diagnostics(key, &params.uri, &params.diagnostics);
            }
            ServerNotification::DiagnosticRefresh => {
                let pulls = self
                    .lsp
                    .servers
                    .get(key)
                    .and_then(ServerState::running)
                    .is_some_and(|s| s.capabilities.diagnostic_provider.is_some());
                if pulls {
                    for state in self.lsp.buffers.values_mut() {
                        for attachment in state.attachments.iter_mut() {
                            if attachment.key == *key && attachment.opened {
                                attachment.pull = true;
                            }
                        }
                    }
                }
            }
            ServerNotification::ShowMessage(params) => {
                let kind = match params.typ {
                    lsp_types::MessageType::ERROR => MessageKind::Error,
                    lsp_types::MessageType::WARNING => MessageKind::Warning,
                    _ => MessageKind::Info,
                };
                self.set_message(kind, format!("{}: {}", key.name, params.message));
            }
            ServerNotification::Progress(params) => {
                let token = match params.token {
                    lsp_types::NumberOrString::Number(n) => n.to_string(),
                    lsp_types::NumberOrString::String(s) => s,
                };
                let slot = (key.clone(), token);
                let ProgressParamsValue::WorkDone(value) = params.value;
                match value {
                    WorkDoneProgress::Begin(begin) => {
                        self.lsp.progress.insert(
                            slot,
                            Progress {
                                title: begin.title,
                                message: begin.message,
                                percentage: begin.percentage,
                            },
                        );
                    }
                    WorkDoneProgress::Report(report) => {
                        if let Some(progress) = self.lsp.progress.get_mut(&slot) {
                            if report.message.is_some() {
                                progress.message = report.message;
                            }
                            if report.percentage.is_some() {
                                progress.percentage = report.percentage;
                            }
                        }
                    }
                    WorkDoneProgress::End(_) => {
                        self.lsp.progress.remove(&slot);
                    }
                }
                self.redraw = true;
            }
        }
    }

    /// Takes diagnostics a server published for a document.
    fn lsp_publish_diagnostics(
        &mut self,
        key: &ServerKey,
        uri: &Uri,
        diagnostics: &[lsp_types::Diagnostic],
    ) {
        let found = self.lsp.buffers.iter().find_map(|(buffer, state)| {
            state
                .attachments
                .iter()
                .any(|a| a.key == *key && a.uri == *uri && a.opened)
                .then_some(*buffer)
        });
        if let Some(buffer) = found {
            self.lsp_set_diagnostics(buffer, key, Report::Pushed, diagnostics);
        }
    }

    /// Replaces what a server reported for a buffer in one way, converting the positions
    /// from the text the server has.
    fn lsp_set_diagnostics(
        &mut self,
        buffer: BufferId,
        key: &ServerKey,
        report: Report,
        diagnostics: &[lsp_types::Diagnostic],
    ) {
        let Some(attachment) = self
            .lsp
            .buffers
            .get(&buffer)
            .and_then(|state| state.attachments.iter().find(|a| a.key == *key && a.opened))
        else {
            return;
        };
        let Some(encoding) = self
            .lsp
            .servers
            .get(key)
            .and_then(ServerState::running)
            .map(|s| s.encoding)
        else {
            return;
        };
        // The positions are in the text the server has; changes not sent yet move them.
        let converted: Vec<Diagnostic> = diagnostics
            .iter()
            .map(|d| Diagnostic::from_lsp(d, &attachment.copy, encoding))
            .collect();
        let converted = match self.buffers.get(buffer) {
            Some(buf) if !attachment.log.is_empty() => {
                map_through_log(converted, &attachment.copy, &attachment.log, buf.text())
            }
            _ => converted,
        };
        self.lsp
            .diagnostics
            .entry(buffer)
            .or_default()
            .set(key, report, converted);
        if self.is_shown(buffer) {
            self.redraw = true;
        }
    }

    /// The diagnostics of a buffer, for drawing.
    #[must_use]
    pub fn diagnostics(&self, buffer: BufferId) -> Option<&BufferDiagnostics> {
        self.lsp.diagnostics.get(&buffer).filter(|d| !d.is_empty())
    }

    /// What the status line shows for language servers: the progress a server of the
    /// current buffer reports, else that of any server, else nothing.
    #[must_use]
    pub fn lsp_status(&self) -> Option<String> {
        let buffer = self.window.buffer();
        let own = |key: &ServerKey| {
            self.lsp
                .buffers
                .get(&buffer)
                .is_some_and(|b| b.attachments.iter().any(|a| a.key == *key))
        };
        let ((server, _), progress) = self
            .lsp
            .progress
            .iter()
            .find(|((key, _), _)| own(key))
            .or_else(|| self.lsp.progress.iter().next())?;
        let mut text = format!("{}: {}", server.name, progress.title);
        if let Some(message) = &progress.message {
            text.push(' ');
            text.push_str(message);
        }
        if let Some(percentage) = progress.percentage {
            text.push_str(&format!(" ({percentage}%)"));
        }
        Some(text)
    }

    /// The language-server configuration changed (`:Config reload`, or the project's
    /// configuration applied or not): servers whose configuration changed, or that are no
    /// longer configured, stop, and every buffer's servers are looked for again, so that each
    /// buffer gets the servers the configuration now gives it. A server still wanted starts
    /// again with its new configuration.
    pub(super) fn lsp_reconfigured(&mut self) {
        let changed: Vec<ServerKey> = self
            .lsp
            .servers
            .iter()
            .filter(|(key, server)| {
                self.lsp
                    .config
                    .server(&key.name)
                    .is_none_or(|now| *now != *server.config)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in changed {
            let Some(server) = self.lsp.servers.get_mut(&key) else {
                continue;
            };
            if let ServerStatus::Stopping { restart } = &mut server.status {
                *restart = false;
                continue;
            }
            server.status = ServerStatus::Stopping { restart: false };
            self.effects
                .push(Effect::Lsp(Box::new(LspCommand::Stop { key })));
        }
        for state in self.lsp.buffers.values_mut() {
            state.asked = None;
        }
    }

    /// Stops every server and forgets every attachment, as the language-server
    /// configuration changed or the project's trust was revoked; documents attach again as
    /// the rules then say.
    pub(super) fn lsp_detach_root(&mut self, env: EnvId, root: &EnvPath) {
        let keys: Vec<ServerKey> = self
            .lsp
            .servers
            .keys()
            .filter(|k| k.env == env && crate::core::trust::covers(root, &k.root))
            .cloned()
            .collect();
        for key in keys {
            self.effects
                .push(Effect::Lsp(Box::new(LspCommand::Stop { key: key.clone() })));
            if let Some(server) = self.lsp.servers.get_mut(&key) {
                server.status = ServerStatus::Stopping { restart: false };
            }
        }
        for state in self.lsp.buffers.values_mut() {
            state.asked = None;
        }
    }

    // ---------------------------------------------------------------------------------------
    // :Lsp
    // ---------------------------------------------------------------------------------------

    /// `:Lsp [info]`, `:Lsp restart`, `:Lsp stop`, `:Lsp log`, `:Lsp diagnostics`,
    /// `:Lsp format` (design §11.1, §11.5).
    pub(super) fn ex_lsp(&mut self, args: &str) {
        let mut words = args.split_whitespace();
        let action = words.next().unwrap_or("info");
        let rest: Vec<&str> = words.collect();
        match (action, rest.as_slice()) {
            ("info", []) => self.lsp_info(),
            ("restart", names) => self.lsp_restart(names),
            ("stop", names) => self.lsp_stop(names),
            ("log", names) => match self.lsp_pick_server(names) {
                Some(key) => self
                    .effects
                    .push(Effect::Lsp(Box::new(LspCommand::ReadLog { key }))),
                None => self.error("guru: no language server runs for this buffer"),
            },
            ("diagnostics", []) => self.lsp_diagnostics_to_loclist(),
            ("format", []) => {
                self.lsp_format_buffer(None);
            }
            (_, _)
                if !matches!(
                    action,
                    "info" | "restart" | "stop" | "log" | "diagnostics" | "format"
                ) =>
            {
                self.error(format!("guru: unknown :Lsp action \"{action}\""));
            }
            (_, [extra, ..]) => self.error(format!("E488: Trailing characters: {extra}")),
            (_, []) => {}
        }
    }

    /// The servers of the current buffer, or those named.
    fn lsp_servers_of(&self, names: &[&str]) -> Vec<ServerKey> {
        let buffer = self.window.buffer();
        let keys: Vec<ServerKey> = self
            .lsp
            .buffers
            .get(&buffer)
            .map(|s| s.attachments.iter().map(|a| a.key.clone()).collect())
            .unwrap_or_default();
        if names.is_empty() {
            keys
        } else {
            self.lsp
                .servers
                .keys()
                .filter(|k| names.contains(&k.name.as_str()))
                .filter(|k| {
                    keys.is_empty() || keys.contains(k) || !keys.iter().any(|o| o.name == k.name)
                })
                .cloned()
                .collect()
        }
    }

    fn lsp_pick_server(&self, names: &[&str]) -> Option<ServerKey> {
        self.lsp_servers_of(names).into_iter().next()
    }

    fn lsp_restart(&mut self, names: &[&str]) {
        let keys = self.lsp_servers_of(names);
        if keys.is_empty() {
            self.error("guru: no language server is attached to this buffer");
            return;
        }
        for key in keys {
            let Some(server) = self.lsp.servers.get_mut(&key) else {
                continue;
            };
            match server.status {
                ServerStatus::Running(_) | ServerStatus::Starting => {
                    server.status = ServerStatus::Stopping { restart: true };
                    self.effects
                        .push(Effect::Lsp(Box::new(LspCommand::Stop { key })));
                }
                ServerStatus::Stopping { .. } => {
                    server.status = ServerStatus::Stopping { restart: true };
                }
                ServerStatus::Exited { .. } | ServerStatus::Failed(_) => {
                    server.status = ServerStatus::Starting;
                    let config = Arc::clone(&server.config);
                    self.effects
                        .push(Effect::Lsp(Box::new(LspCommand::Start { key, config })));
                }
            }
        }
    }

    fn lsp_stop(&mut self, names: &[&str]) {
        let keys = self.lsp_servers_of(names);
        if keys.is_empty() {
            self.error("guru: no language server is attached to this buffer");
            return;
        }
        for key in keys {
            if let Some(server) = self.lsp.servers.get_mut(&key) {
                server.status = ServerStatus::Stopping { restart: false };
            }
            self.effects
                .push(Effect::Lsp(Box::new(LspCommand::Stop { key })));
        }
    }

    /// `:Lsp info`: the current buffer's servers and every server that runs.
    fn lsp_info(&mut self) {
        let buffer = self.window.buffer();
        let mut lines = Vec::new();
        let language = self.buffers.get(buffer).and_then(|b| filetype(b.options()));
        match &language {
            Some(language) => {
                let names: Vec<String> = self
                    .lsp
                    .config
                    .servers_for(language)
                    .map(|s| s.name.clone())
                    .collect();
                if names.is_empty() {
                    lines.push(format!("This buffer ({language}) has no language servers."));
                } else {
                    lines.push(format!(
                        "This buffer ({language}) uses: {}",
                        names.join(", ")
                    ));
                }
            }
            None => lines.push("This buffer has no language.".to_string()),
        }
        if let Some(state) = self.lsp.buffers.get(&buffer) {
            for missing in &state.unattached {
                lines.push(match missing {
                    Unattached::NotInstalled { server, command } => {
                        format!("  {server}: not installed ({command} is not on PATH)")
                    }
                    Unattached::NotTrusted { server, root } => {
                        format!("  {server}: off, the project {root} is not trusted (:Trust)")
                    }
                    Unattached::Asking { server, root } => {
                        format!("  {server}: waiting for the decision on trusting {root}")
                    }
                });
            }
        }
        let mut keys: Vec<&ServerKey> = self.lsp.servers.keys().collect();
        keys.sort_by(|a, b| (&a.name, a.root.as_bytes()).cmp(&(&b.name, b.root.as_bytes())));
        if keys.is_empty() {
            lines.push("No language server runs.".to_string());
        }
        for key in keys {
            let Some(server) = self.lsp.servers.get(key) else {
                continue;
            };
            let status = match &server.status {
                ServerStatus::Starting => "starting".to_string(),
                ServerStatus::Running(started) => {
                    let pid = started
                        .pid
                        .map(|p| format!(", pid {p}"))
                        .unwrap_or_default();
                    let version = started
                        .info
                        .as_ref()
                        .and_then(|i| i.version.clone())
                        .map(|v| format!(", version {v}"))
                        .unwrap_or_default();
                    format!(
                        "running{pid}{version}, positions in {}",
                        started.encoding.name()
                    )
                }
                ServerStatus::Exited { reason, restart_in } => match restart_in {
                    Some(wait) => {
                        format!("exited ({reason}), starting again in {} s", wait.as_secs())
                    }
                    None => format!("exited ({reason}), not started again"),
                },
                ServerStatus::Failed(error) => format!("failed: {error}"),
                ServerStatus::Stopping { .. } => "stopping".to_string(),
            };
            let documents = self
                .lsp
                .buffers
                .values()
                .flat_map(|s| s.attachments.iter())
                .filter(|a| a.key == *key)
                .count();
            lines.push(format!("{}  {status}", key.name));
            lines.push(format!("    root: {}", key.root));
            lines.push(format!("    command: {}", server.config.command_line()));
            lines.push(format!("    documents: {documents}"));
        }
        self.show_output(lines);
    }

    /// The position encoding of a running server.
    pub(super) fn lsp_encoding(&self, key: &ServerKey) -> PositionEncoding {
        self.lsp
            .servers
            .get(key)
            .and_then(ServerState::running)
            .map_or(PositionEncoding::Utf16, |s| s.encoding)
    }
}

/// Moves an offset through the transactions applied since, as [`ChangeSet::map_position`]
/// does: an offset inside replaced text goes to the start of the new text, or with `right` to
/// its end, and one at an insertion point stays before the inserted text, or with `right`
/// goes after it.
fn map_offset(mut offset: usize, log: &[Transaction], right: bool) -> usize {
    for transaction in log {
        let mut delta: isize = 0;
        let mut inside = None;
        // The edits are sorted and in the coordinates of the text before the transaction.
        for edit in transaction.edits() {
            let range = edit.range();
            let (start, end) = (range.start.get(), range.end.get());
            let len = isize::try_from(edit.replacement().len()).unwrap_or(isize::MAX);
            let width = isize::try_from(end - start).unwrap_or(isize::MAX);
            let before = if start == end {
                start < offset || (start == offset && right)
            } else {
                end <= offset
            };
            if before {
                delta = delta.saturating_add(len - width);
                continue;
            }
            if start >= offset {
                break;
            }
            let base = isize::try_from(start)
                .unwrap_or(isize::MAX)
                .saturating_add(delta);
            inside = Some(if right {
                base.saturating_add(len)
            } else {
                base
            });
            break;
        }
        let moved = inside.unwrap_or_else(|| {
            isize::try_from(offset)
                .unwrap_or(isize::MAX)
                .saturating_add(delta)
        });
        offset = usize::try_from(moved.max(0)).unwrap_or(0);
    }
    offset
}

/// Moves diagnostics converted against `copy` (the server's text) through the transactions
/// applied since, to the buffer's text `now`.
fn map_through_log(
    diagnostics: Vec<Diagnostic>,
    copy: &Text,
    log: &[Transaction],
    now: &Text,
) -> Vec<Diagnostic> {
    let map = |pos: crate::core::text::Position, right: bool| {
        let offset = copy.position_to_byte(pos).map_or(0, |b| b.get());
        let mut offset = map_offset(offset, log, right).min(now.len_bytes());
        while offset > 0 && !now.is_char_boundary(crate::core::text::ByteIdx::new(offset)) {
            offset -= 1;
        }
        now.byte_to_position(crate::core::text::ByteIdx::new(offset))
            .unwrap_or_default()
    };
    diagnostics
        .into_iter()
        .map(|mut d| {
            d.start = map(d.start, false);
            d.end = map(d.end, true).max(d.start);
            d
        })
        .collect()
}
