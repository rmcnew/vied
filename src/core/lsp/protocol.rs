//! What the core and the LSP service (`crate::lsp`) say to each other (design §11, §4.7).
//!
//! The core decides what to send and when: it tracks each document's version, converts
//! positions to the server's encoding, and builds the requests. The service starts and stops
//! servers, frames messages, matches responses to requests, enforces timeouts, answers the
//! server requests that need no user (`workspace/configuration`,
//! `client/registerCapability`, `window/workDoneProgress/create`), confines the paths of
//! workspace edits to the project (design G20), and parses responses into the types the core
//! uses, so that large responses are parsed off the event loop.
//!
//! Message contents are file contents, so the `Debug` output of these types shows methods,
//! servers, and documents only.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use lsp_types::request::Request as _;
use lsp_types::{ServerCapabilities, Uri};
use serde_json::Value;

use super::config::ServerConfig;
use super::position::PositionEncoding;
use crate::core::buffer::BufferId;
use crate::core::location::{EnvId, EnvPath, Location};
use crate::core::text::Text;

/// One running language server: its environment, name, and project root (design §11.1).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ServerKey {
    /// The environment it runs in.
    pub env: EnvId,
    /// Its name.
    pub name: String,
    /// The project root it serves.
    pub root: EnvPath,
}

impl fmt::Display for ServerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.name, self.root)
    }
}

/// A server whose root the service should look for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootQuery {
    /// The server's name.
    pub server: String,
    /// Its program, looked for on the environment's `PATH`.
    pub command: String,
    /// Its root markers.
    pub markers: Vec<String>,
}

/// Where a server's project starts, for one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundRoot {
    /// The server's name.
    pub server: String,
    /// The project root: the nearest directory with one of the server's markers, else the
    /// nearest with `.git`, else the file's directory.
    pub root: EnvPath,
    /// Whether the server's program was found.
    pub installed: bool,
}

/// A change to a document, in the server's coordinates.
#[derive(Clone, PartialEq)]
pub enum ContentChange {
    /// Replace a range.
    Range {
        /// The range, in the text after the changes before this one.
        range: lsp_types::Range,
        /// The new text.
        text: String,
    },
    /// Replace the whole text.
    Full(Text),
}

/// A notification from the client to a server.
#[derive(Clone, PartialEq)]
pub enum ClientNotification {
    /// `textDocument/didOpen`.
    DidOpen {
        /// The document.
        uri: Uri,
        /// Its `languageId`.
        language_id: String,
        /// Its version.
        version: i32,
        /// Its text.
        text: Text,
    },
    /// `textDocument/didChange`.
    DidChange {
        /// The document.
        uri: Uri,
        /// Its new version.
        version: i32,
        /// The changes, in order.
        changes: Vec<ContentChange>,
    },
    /// `textDocument/didSave`.
    DidSave {
        /// The document.
        uri: Uri,
        /// Its text, when the server asks for it.
        text: Option<Text>,
    },
    /// `textDocument/didClose`.
    DidClose {
        /// The document.
        uri: Uri,
    },
    /// `workspace/didChangeConfiguration`.
    DidChangeConfiguration {
        /// The settings.
        settings: Value,
    },
    /// `workspace/didChangeWatchedFiles`.
    DidChangeWatchedFiles {
        /// The changes.
        changes: Vec<lsp_types::FileEvent>,
    },
}

impl ClientNotification {
    /// The method.
    #[must_use]
    pub fn method(&self) -> &'static str {
        match self {
            ClientNotification::DidOpen { .. } => "textDocument/didOpen",
            ClientNotification::DidChange { .. } => "textDocument/didChange",
            ClientNotification::DidSave { .. } => "textDocument/didSave",
            ClientNotification::DidClose { .. } => "textDocument/didClose",
            ClientNotification::DidChangeConfiguration { .. } => "workspace/didChangeConfiguration",
            ClientNotification::DidChangeWatchedFiles { .. } => "workspace/didChangeWatchedFiles",
        }
    }

    /// The parameters, as JSON; the texts are copied out of their ropes here, in the service.
    #[must_use]
    pub fn params(&self) -> Value {
        use serde_json::json;
        match self {
            ClientNotification::DidOpen {
                uri,
                language_id,
                version,
                text,
            } => json!({
                "textDocument": {
                    "uri": uri.as_str(),
                    "languageId": language_id,
                    "version": version,
                    "text": text.contents(),
                }
            }),
            ClientNotification::DidChange {
                uri,
                version,
                changes,
            } => {
                let changes: Vec<Value> = changes
                    .iter()
                    .map(|change| match change {
                        ContentChange::Range { range, text } => {
                            json!({ "range": range, "text": text })
                        }
                        ContentChange::Full(text) => json!({ "text": text.contents() }),
                    })
                    .collect();
                json!({
                    "textDocument": { "uri": uri.as_str(), "version": version },
                    "contentChanges": changes,
                })
            }
            ClientNotification::DidSave { uri, text } => {
                let mut params = json!({ "textDocument": { "uri": uri.as_str() } });
                if let (Some(text), Some(object)) = (text, params.as_object_mut()) {
                    object.insert("text".into(), json!(text.contents()));
                }
                params
            }
            ClientNotification::DidClose { uri } => {
                json!({ "textDocument": { "uri": uri.as_str() } })
            }
            ClientNotification::DidChangeConfiguration { settings } => {
                json!({ "settings": settings })
            }
            ClientNotification::DidChangeWatchedFiles { changes } => {
                json!({ "changes": changes })
            }
        }
    }

    /// The document it is about, if any.
    #[must_use]
    pub fn uri(&self) -> Option<&Uri> {
        match self {
            ClientNotification::DidOpen { uri, .. }
            | ClientNotification::DidChange { uri, .. }
            | ClientNotification::DidSave { uri, .. }
            | ClientNotification::DidClose { uri } => Some(uri),
            _ => None,
        }
    }
}

impl fmt::Debug for ClientNotification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientNotification")
            .field("method", &self.method())
            .field("uri", &self.uri().map(|uri| uri.as_str()))
            .finish_non_exhaustive()
    }
}

/// A request from the client to a server, with its parameters.
#[derive(Clone, PartialEq)]
pub enum ClientRequest {
    /// `textDocument/hover`.
    Hover(lsp_types::HoverParams),
    /// `textDocument/signatureHelp`.
    SignatureHelp(lsp_types::SignatureHelpParams),
    /// `textDocument/definition`.
    Definition(lsp_types::GotoDefinitionParams),
    /// `textDocument/declaration`.
    Declaration(lsp_types::GotoDefinitionParams),
    /// `textDocument/typeDefinition`.
    TypeDefinition(lsp_types::GotoDefinitionParams),
    /// `textDocument/implementation`.
    Implementation(lsp_types::GotoDefinitionParams),
    /// `textDocument/references`.
    References(lsp_types::ReferenceParams),
    /// `textDocument/documentSymbol`.
    DocumentSymbol(lsp_types::DocumentSymbolParams),
    /// `workspace/symbol`.
    WorkspaceSymbol(lsp_types::WorkspaceSymbolParams),
    /// `textDocument/completion`.
    Completion(lsp_types::CompletionParams),
    /// `completionItem/resolve`.
    CompletionResolve(Box<lsp_types::CompletionItem>),
    /// `textDocument/rename`.
    Rename(lsp_types::RenameParams),
    /// `textDocument/codeAction`.
    CodeAction(lsp_types::CodeActionParams),
    /// `codeAction/resolve`.
    CodeActionResolve(Box<lsp_types::CodeAction>),
    /// `workspace/executeCommand`.
    ExecuteCommand(lsp_types::ExecuteCommandParams),
    /// `textDocument/formatting`.
    Formatting(lsp_types::DocumentFormattingParams),
    /// `textDocument/rangeFormatting`.
    RangeFormatting(lsp_types::DocumentRangeFormattingParams),
    /// `textDocument/diagnostic`.
    Diagnostic(lsp_types::DocumentDiagnosticParams),
}

impl fmt::Debug for ClientRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ClientRequest")
            .field(&self.method())
            .finish()
    }
}

/// Serializes parameters; they are plain data, so this cannot fail in practice, and a failure
/// sends `null`, which the server answers with an error.
fn to_value<T: serde::Serialize>(params: &T) -> Value {
    serde_json::to_value(params).unwrap_or(Value::Null)
}

/// Parses a result as the type request `R` answers with.
fn parse<R: lsp_types::request::Request>(value: Value) -> Result<R::Result, String> {
    serde_json::from_value(value).map_err(|e| format!("invalid {} response: {e}", R::METHOD))
}

impl ClientRequest {
    /// The method.
    #[must_use]
    pub fn method(&self) -> &'static str {
        use lsp_types::request as r;
        match self {
            ClientRequest::Hover(_) => r::HoverRequest::METHOD,
            ClientRequest::SignatureHelp(_) => r::SignatureHelpRequest::METHOD,
            ClientRequest::Definition(_) => r::GotoDefinition::METHOD,
            ClientRequest::Declaration(_) => r::GotoDeclaration::METHOD,
            ClientRequest::TypeDefinition(_) => r::GotoTypeDefinition::METHOD,
            ClientRequest::Implementation(_) => r::GotoImplementation::METHOD,
            ClientRequest::References(_) => r::References::METHOD,
            ClientRequest::DocumentSymbol(_) => r::DocumentSymbolRequest::METHOD,
            ClientRequest::WorkspaceSymbol(_) => r::WorkspaceSymbolRequest::METHOD,
            ClientRequest::Completion(_) => r::Completion::METHOD,
            ClientRequest::CompletionResolve(_) => r::ResolveCompletionItem::METHOD,
            ClientRequest::Rename(_) => r::Rename::METHOD,
            ClientRequest::CodeAction(_) => r::CodeActionRequest::METHOD,
            ClientRequest::CodeActionResolve(_) => r::CodeActionResolveRequest::METHOD,
            ClientRequest::ExecuteCommand(_) => r::ExecuteCommand::METHOD,
            ClientRequest::Formatting(_) => r::Formatting::METHOD,
            ClientRequest::RangeFormatting(_) => r::RangeFormatting::METHOD,
            ClientRequest::Diagnostic(_) => r::DocumentDiagnosticRequest::METHOD,
        }
    }

    /// The parameters, as JSON.
    #[must_use]
    pub fn params(&self) -> Value {
        match self {
            ClientRequest::Hover(p) => to_value(p),
            ClientRequest::SignatureHelp(p) => to_value(p),
            ClientRequest::Definition(p)
            | ClientRequest::Declaration(p)
            | ClientRequest::TypeDefinition(p)
            | ClientRequest::Implementation(p) => to_value(p),
            ClientRequest::References(p) => to_value(p),
            ClientRequest::DocumentSymbol(p) => to_value(p),
            ClientRequest::WorkspaceSymbol(p) => to_value(p),
            ClientRequest::Completion(p) => to_value(p),
            ClientRequest::CompletionResolve(p) => to_value(p),
            ClientRequest::Rename(p) => to_value(p),
            ClientRequest::CodeAction(p) => to_value(p),
            ClientRequest::CodeActionResolve(p) => to_value(p),
            ClientRequest::ExecuteCommand(p) => to_value(p),
            ClientRequest::Formatting(p) => to_value(p),
            ClientRequest::RangeFormatting(p) => to_value(p),
            ClientRequest::Diagnostic(p) => to_value(p),
        }
    }

    /// Parses the result a server sent for this request.
    ///
    /// # Errors
    ///
    /// Returns a message if the result does not have the type the method answers with.
    pub fn parse_response(&self, value: Value) -> Result<ClientResponse, String> {
        use lsp_types::request as r;
        Ok(match self {
            ClientRequest::Hover(_) => ClientResponse::Hover(parse::<r::HoverRequest>(value)?),
            ClientRequest::SignatureHelp(_) => {
                ClientResponse::SignatureHelp(parse::<r::SignatureHelpRequest>(value)?)
            }
            ClientRequest::Definition(_)
            | ClientRequest::Declaration(_)
            | ClientRequest::TypeDefinition(_)
            | ClientRequest::Implementation(_) => {
                ClientResponse::Locations(locations(parse::<r::GotoDefinition>(value)?))
            }
            ClientRequest::References(_) => {
                ClientResponse::Locations(parse::<r::References>(value)?.unwrap_or_default())
            }
            ClientRequest::DocumentSymbol(_) => {
                ClientResponse::DocumentSymbols(parse::<r::DocumentSymbolRequest>(value)?)
            }
            ClientRequest::WorkspaceSymbol(_) => {
                ClientResponse::WorkspaceSymbols(parse::<r::WorkspaceSymbolRequest>(value)?)
            }
            ClientRequest::Completion(_) => {
                ClientResponse::Completion(parse::<r::Completion>(value)?)
            }
            ClientRequest::CompletionResolve(_) => {
                ClientResponse::CompletionItem(Box::new(parse::<r::ResolveCompletionItem>(value)?))
            }
            ClientRequest::Rename(_) => ClientResponse::Edit(parse::<r::Rename>(value)?),
            ClientRequest::CodeAction(_) => ClientResponse::CodeActions(
                parse::<r::CodeActionRequest>(value)?.unwrap_or_default(),
            ),
            ClientRequest::CodeActionResolve(_) => {
                ClientResponse::CodeAction(Box::new(parse::<r::CodeActionResolveRequest>(value)?))
            }
            ClientRequest::ExecuteCommand(_) => ClientResponse::Value(value),
            ClientRequest::Formatting(_) => {
                ClientResponse::TextEdits(parse::<r::Formatting>(value)?.unwrap_or_default())
            }
            ClientRequest::RangeFormatting(_) => {
                ClientResponse::TextEdits(parse::<r::RangeFormatting>(value)?.unwrap_or_default())
            }
            ClientRequest::Diagnostic(_) => {
                ClientResponse::Diagnostics(Box::new(parse::<r::DocumentDiagnosticRequest>(value)?))
            }
        })
    }
}

/// The locations a go-to request answered with, as plain locations.
fn locations(response: Option<lsp_types::GotoDefinitionResponse>) -> Vec<lsp_types::Location> {
    use lsp_types::GotoDefinitionResponse as G;
    match response {
        None => Vec::new(),
        Some(G::Scalar(location)) => vec![location],
        Some(G::Array(locations)) => locations,
        Some(G::Link(links)) => links
            .into_iter()
            .map(|link| lsp_types::Location {
                uri: link.target_uri,
                range: link.target_selection_range,
            })
            .collect(),
    }
}

/// A server's answer to a [`ClientRequest`].
#[derive(Clone, PartialEq)]
pub enum ClientResponse {
    /// Hover information.
    Hover(Option<lsp_types::Hover>),
    /// Signature help.
    SignatureHelp(Option<lsp_types::SignatureHelp>),
    /// Locations: definitions, declarations, type definitions, implementations, references.
    Locations(Vec<lsp_types::Location>),
    /// Document symbols.
    DocumentSymbols(Option<lsp_types::DocumentSymbolResponse>),
    /// Workspace symbols.
    WorkspaceSymbols(Option<lsp_types::WorkspaceSymbolResponse>),
    /// Completions.
    Completion(Option<lsp_types::CompletionResponse>),
    /// A resolved completion item.
    CompletionItem(Box<lsp_types::CompletionItem>),
    /// A workspace edit (rename).
    Edit(Option<lsp_types::WorkspaceEdit>),
    /// Code actions and commands.
    CodeActions(Vec<lsp_types::CodeActionOrCommand>),
    /// A resolved code action.
    CodeAction(Box<lsp_types::CodeAction>),
    /// Any result (`workspace/executeCommand`).
    Value(Value),
    /// Text edits (formatting).
    TextEdits(Vec<lsp_types::TextEdit>),
    /// Pulled diagnostics.
    Diagnostics(Box<lsp_types::DocumentDiagnosticReportResult>),
}

impl fmt::Debug for ClientResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            ClientResponse::Hover(_) => "Hover",
            ClientResponse::SignatureHelp(_) => "SignatureHelp",
            ClientResponse::Locations(l) => return write!(f, "Locations({})", l.len()),
            ClientResponse::DocumentSymbols(_) => "DocumentSymbols",
            ClientResponse::WorkspaceSymbols(_) => "WorkspaceSymbols",
            ClientResponse::Completion(_) => "Completion",
            ClientResponse::CompletionItem(_) => "CompletionItem",
            ClientResponse::Edit(_) => "Edit",
            ClientResponse::CodeActions(a) => return write!(f, "CodeActions({})", a.len()),
            ClientResponse::CodeAction(_) => "CodeAction",
            ClientResponse::Value(_) => "Value",
            ClientResponse::TextEdits(e) => return write!(f, "TextEdits({})", e.len()),
            ClientResponse::Diagnostics(_) => "Diagnostics",
        };
        f.write_str(kind)
    }
}

/// The id of a JSON-RPC request: a number or a string, as JSON-RPC allows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RequestId {
    /// A number.
    Number(i64),
    /// A string.
    String(String),
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RequestId::Number(n) => write!(f, "{n}"),
            RequestId::String(s) => write!(f, "{s:?}"),
        }
    }
}

/// The id of a request a server sent.
pub type ServerRequestId = RequestId;

/// A command from the core to the LSP service.
#[derive(Clone, PartialEq)]
pub enum LspCommand {
    /// Find, for a file, each server's root and whether its program is installed.
    FindRoots {
        /// The buffer the answer is for.
        buffer: BufferId,
        /// Its file.
        location: Location,
        /// The servers.
        servers: Vec<RootQuery>,
    },
    /// Start a server, if it does not run; answered by [`LspEvent::Started`] or
    /// [`LspEvent::StartFailed`].
    Start {
        /// The server.
        key: ServerKey,
        /// How to start it.
        config: Arc<ServerConfig>,
    },
    /// Send a notification.
    Notify {
        /// The server.
        key: ServerKey,
        /// The notification.
        notification: ClientNotification,
    },
    /// Send a request; answered by [`LspEvent::Response`].
    Request {
        /// The server.
        key: ServerKey,
        /// The core's id for it.
        id: u64,
        /// The request.
        request: ClientRequest,
    },
    /// Cancel a request (`$/cancelRequest`); it still answers, with an error.
    Cancel {
        /// The server.
        key: ServerKey,
        /// The core's id for the request.
        id: u64,
    },
    /// Answer a request the server sent.
    Reply {
        /// The server.
        key: ServerKey,
        /// The server's id for the request.
        id: ServerRequestId,
        /// The result, or an error message.
        result: Result<Value, String>,
    },
    /// Stop a server: `shutdown` and `exit`, then kill it after a timeout.
    Stop {
        /// The server.
        key: ServerKey,
    },
    /// Send the server's standard error, as kept for `:Lsp log`.
    ReadLog {
        /// The server.
        key: ServerKey,
    },
}

impl fmt::Debug for LspCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LspCommand::FindRoots { buffer, .. } => write!(f, "FindRoots({buffer:?})"),
            LspCommand::Start { key, .. } => write!(f, "Start({key})"),
            LspCommand::Notify { key, notification } => {
                write!(f, "Notify({key}, {notification:?})")
            }
            LspCommand::Request { key, id, request } => {
                write!(f, "Request({key}, {id}, {request:?})")
            }
            LspCommand::Cancel { key, id } => write!(f, "Cancel({key}, {id})"),
            LspCommand::Reply { key, id, result } => {
                write!(f, "Reply({key}, {id}, ok: {})", result.is_ok())
            }
            LspCommand::Stop { key } => write!(f, "Stop({key})"),
            LspCommand::ReadLog { key } => write!(f, "ReadLog({key})"),
        }
    }
}

/// A notification from a server that the core handles.
#[derive(Clone, PartialEq)]
pub enum ServerNotification {
    /// `textDocument/publishDiagnostics`.
    PublishDiagnostics(lsp_types::PublishDiagnosticsParams),
    /// `window/showMessage`.
    ShowMessage(lsp_types::ShowMessageParams),
    /// `$/progress`.
    Progress(lsp_types::ProgressParams),
    /// `workspace/diagnostic/refresh`, a request the service has answered: the server's
    /// diagnostics changed, so the editor asks for those of its open documents again.
    DiagnosticRefresh,
}

impl fmt::Debug for ServerNotification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ServerNotification::PublishDiagnostics(_) => "PublishDiagnostics",
            ServerNotification::ShowMessage(_) => "ShowMessage",
            ServerNotification::Progress(_) => "Progress",
            ServerNotification::DiagnosticRefresh => "DiagnosticRefresh",
        })
    }
}

/// A request from a server that the core answers.
#[derive(Clone, PartialEq)]
pub enum ServerRequest {
    /// `window/showMessageRequest`: a question with choices.
    ShowMessageRequest(lsp_types::ShowMessageRequestParams),
    /// `workspace/applyEdit`, its paths already confined to the project.
    ApplyEdit(lsp_types::ApplyWorkspaceEditParams),
}

impl fmt::Debug for ServerRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ServerRequest::ShowMessageRequest(_) => "ShowMessageRequest",
            ServerRequest::ApplyEdit(_) => "ApplyEdit",
        })
    }
}

/// A server that started.
#[derive(Clone, PartialEq)]
pub struct StartedServer {
    /// The server.
    pub key: ServerKey,
    /// What it can do.
    pub capabilities: Box<ServerCapabilities>,
    /// How it counts columns.
    pub encoding: PositionEncoding,
    /// Its name and version, as it gave them.
    pub info: Option<lsp_types::ServerInfo>,
    /// Its process id, if the environment has one.
    pub pid: Option<u32>,
}

impl fmt::Debug for StartedServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StartedServer")
            .field("key", &self.key)
            .field("encoding", &self.encoding)
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

/// News from the LSP service.
#[derive(Clone, PartialEq)]
pub enum LspEvent {
    /// The answer to [`LspCommand::FindRoots`].
    RootsFound {
        /// The buffer.
        buffer: BufferId,
        /// The roots, one for each server asked about, in order.
        roots: Vec<FoundRoot>,
    },
    /// A server started and answered `initialize`.
    Started(Box<StartedServer>),
    /// A server could not start.
    StartFailed {
        /// The server.
        key: ServerKey,
        /// Why.
        error: String,
    },
    /// A server exited without being asked to; it starts again after `restart_in`, if given.
    Exited {
        /// The server.
        key: ServerKey,
        /// How it ended.
        reason: String,
        /// When it starts again; `None` once it has failed too often.
        restart_in: Option<Duration>,
    },
    /// A server stopped as asked.
    Stopped {
        /// The server.
        key: ServerKey,
    },
    /// The answer to [`LspCommand::Request`].
    Response {
        /// The server.
        key: ServerKey,
        /// The core's id for the request.
        id: u64,
        /// The result, or why there is none (an error from the server, a timeout, a
        /// cancellation, or an edit outside the project).
        result: Result<ClientResponse, String>,
    },
    /// A notification from a server.
    Notification {
        /// The server.
        key: ServerKey,
        /// The notification.
        notification: ServerNotification,
    },
    /// A request from a server; the core answers with [`LspCommand::Reply`].
    Request {
        /// The server.
        key: ServerKey,
        /// The server's id for it.
        id: ServerRequestId,
        /// The request.
        request: ServerRequest,
    },
    /// The answer to [`LspCommand::ReadLog`].
    Log {
        /// The server.
        key: ServerKey,
        /// Its standard error, the end of it if there was more than the limit.
        text: String,
    },
    /// A notification for a server could not be queued; the document it was about is sent
    /// whole with its next change.
    Overflow {
        /// The server.
        key: ServerKey,
        /// The document.
        uri: Option<Uri>,
    },
}

impl fmt::Debug for LspEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LspEvent::RootsFound { buffer, roots } => {
                write!(f, "RootsFound({buffer:?}, {})", roots.len())
            }
            LspEvent::Started(started) => write!(f, "Started({})", started.key),
            LspEvent::StartFailed { key, .. } => write!(f, "StartFailed({key})"),
            LspEvent::Exited {
                key, restart_in, ..
            } => {
                write!(f, "Exited({key}, restart: {restart_in:?})")
            }
            LspEvent::Stopped { key } => write!(f, "Stopped({key})"),
            LspEvent::Response { key, id, result } => {
                write!(
                    f,
                    "Response({key}, {id}, {:?})",
                    result.as_ref().map(|_| ())
                )
            }
            LspEvent::Notification { key, notification } => {
                write!(f, "Notification({key}, {notification:?})")
            }
            LspEvent::Request { key, id, request } => {
                write!(f, "Request({key}, {id}, {request:?})")
            }
            LspEvent::Log { key, text } => write!(f, "Log({key}, {} bytes)", text.len()),
            LspEvent::Overflow { key, .. } => write!(f, "Overflow({key})"),
        }
    }
}
