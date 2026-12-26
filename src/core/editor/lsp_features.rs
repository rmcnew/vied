//! Language-server features in the editor (design §11.5, plan M5.4, M5.5): hover, signature
//! help, go-to, references, symbols, and diagnostics.
//!
//! A request goes to the first running server of the current buffer that offers the feature,
//! after the buffer's unsent changes. Answers for a buffer that changed since the request was
//! made are dropped where they would show or go to stale places (hover, signature help);
//! places in other files and lists are kept. Popups (hover, signature help, a diagnostic's
//! detail) close at the next key, except the keys that scroll them.

use lsp_types::{
    GotoDefinitionParams, HoverContents, MarkedString, MarkupContent, PartialResultParams,
    ReferenceContext, ReferenceParams, ServerCapabilities, SignatureHelpParams,
    TextDocumentIdentifier, TextDocumentPositionParams, WorkDoneProgressParams,
};

use super::Editor;
use super::lsp::PendingRequest;
use crate::core::buffer::BufferId;
use crate::core::keymap::KeyInput;
use crate::core::location::{EnvId, Location};
use crate::core::lsp::diagnostics::Diagnostic;
use crate::core::lsp::position::{PositionEncoding, from_lsp_clamped, to_lsp};
use crate::core::lsp::protocol::{ClientRequest, ClientResponse, ServerKey};
use crate::core::lsp::uri::uri_to_path;
use crate::core::quickfix::{ColumnUnits, Entry, EntryKind};
use crate::core::text::{ByteCol, LineIdx, Position, Text};

/// The rows a popup shows at most.
pub const POPUP_ROWS: usize = 20;

/// What a request was for.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum RequestPurpose {
    /// `K`.
    Hover,
    /// `<C-s>` in Insert mode.
    SignatureHelp,
    /// `gd`, `gD`, `grt`, `gri`.
    Goto(GotoKind),
    /// `grr`.
    References,
    /// `gO`.
    DocumentSymbols,
    /// `:Pick symbols`, for picker `picker` and its query then.
    WorkspaceSymbols { picker: u64, serial: u64 },
    /// Completion, for the session with this serial.
    Completion { serial: u64 },
    /// The documentation of a completion item.
    CompletionResolve { serial: u64, index: usize },
    /// `grn`.
    Rename,
    /// `gra`.
    CodeActions,
    /// A code action whose edit or command must be fetched.
    CodeActionResolve,
    /// `workspace/executeCommand`.
    ExecuteCommand,
    /// `:Lsp format`, or formatting before a write.
    Format { before_write: bool },
    /// `gq` or `=` over lines.
    RangeFormat,
    /// The diagnostics of a document (`textDocument/diagnostic`), asked about the text the
    /// server had at the buffer's revision `revision`.
    PullDiagnostics { revision: u64 },
}

/// Which go-to request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GotoKind {
    Definition,
    Declaration,
    TypeDefinition,
    Implementation,
}

impl GotoKind {
    fn name(self) -> &'static str {
        match self {
            GotoKind::Definition => "definition",
            GotoKind::Declaration => "declaration",
            GotoKind::TypeDefinition => "type definition",
            GotoKind::Implementation => "implementation",
        }
    }

    fn offered(self, c: &ServerCapabilities) -> bool {
        match self {
            GotoKind::Definition => c.definition_provider.is_some(),
            GotoKind::Declaration => c.declaration_provider.is_some(),
            GotoKind::TypeDefinition => c.type_definition_provider.is_some(),
            GotoKind::Implementation => c.implementation_provider.is_some(),
        }
    }
}

/// A floating window of text next to the cursor: hover information, signature help, or a
/// diagnostic's detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Popup {
    /// The lines, as written (control characters are made visible when drawn).
    pub lines: Vec<String>,
    /// The place in the buffer it belongs to.
    pub anchor: Position,
    /// The first line shown.
    pub top: usize,
}

/// Where a request is sent: the buffer, the server, its encoding, the document, and the cursor
/// in the server's coordinates.
pub(super) struct Target {
    pub(super) buffer: BufferId,
    pub(super) key: ServerKey,
    pub(super) encoding: PositionEncoding,
    pub(super) document: TextDocumentIdentifier,
    pub(super) position: lsp_types::Position,
}

/// The text of hover contents, as Markdown.
fn hover_text(contents: HoverContents) -> String {
    let marked = |m: MarkedString| match m {
        MarkedString::String(s) => s,
        MarkedString::LanguageString(l) => format!("```{}\n{}\n```", l.language, l.value),
    };
    match contents {
        HoverContents::Scalar(m) => marked(m),
        HoverContents::Array(items) => items
            .into_iter()
            .map(marked)
            .collect::<Vec<_>>()
            .join("\n\n"),
        HoverContents::Markup(MarkupContent { value, .. }) => value,
    }
}

/// Markdown as display lines, by the renderer help pages use; plain text comes out as written.
pub(super) fn markdown_lines(markdown: &str) -> Vec<String> {
    let page = crate::core::help::HelpPage::render("lsp", markdown);
    let mut lines: Vec<String> = page.lines().map(|l| l.trim_end().to_string()).collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    while lines.first().is_some_and(String::is_empty) {
        lines.remove(0);
    }
    lines
}

impl Editor {
    /// The current buffer's first running server that offers a feature, with the cursor in its
    /// coordinates; `None`, with a message, if there is none.
    pub(super) fn lsp_target(
        &mut self,
        feature: &str,
        offered: impl Fn(&ServerCapabilities) -> bool,
    ) -> Option<Target> {
        let buffer = self.window.buffer();
        self.lsp_flush(buffer);
        let found = self
            .lsp_running(buffer)
            .into_iter()
            .find(|(_, s)| offered(&s.capabilities))
            .map(|(a, s)| (a.key.clone(), a.uri.clone(), s.encoding));
        let Some((key, uri, encoding)) = found else {
            self.error(format!(
                "guru: no language server of this buffer offers {feature}"
            ));
            return None;
        };
        let text = self.text()?;
        let position = to_lsp(text, self.window.cursor(), encoding);
        Some(Target {
            buffer,
            key,
            encoding,
            document: TextDocumentIdentifier { uri },
            position,
        })
    }

    /// Takes the answer to a request.
    pub(super) fn lsp_answered(
        &mut self,
        pending: PendingRequest,
        result: Result<ClientResponse, String>,
    ) {
        let response = match result {
            Ok(response) => response,
            // A write waiting for its formatting goes on whatever the answer.
            Err(error)
                if matches!(
                    pending.purpose,
                    RequestPurpose::Format { before_write: true }
                ) =>
            {
                self.format_before_write_failed(pending.buffer, &error);
                return;
            }
            Err(error) if error == "cancelled" => return,
            Err(error) => {
                // A busy server refuses requests it was not asked for by the user, such as
                // rust-analyzer's diagnostics while it loads the project; it asks again later.
                if matches!(
                    pending.purpose,
                    RequestPurpose::Completion { .. }
                        | RequestPurpose::CompletionResolve { .. }
                        | RequestPurpose::PullDiagnostics { .. }
                ) {
                    return;
                }
                self.error(format!("guru: {}: {error}", pending.key.name));
                return;
            }
        };
        let current = self
            .buffers
            .get(pending.buffer)
            .is_some_and(|b| b.revision().get() == pending.revision);
        match (pending.purpose.clone(), response) {
            (RequestPurpose::Hover, ClientResponse::Hover(hover)) => {
                if current && pending.buffer == self.window.buffer() {
                    self.show_hover(hover);
                }
            }
            (RequestPurpose::SignatureHelp, ClientResponse::SignatureHelp(help)) => {
                if current && pending.buffer == self.window.buffer() {
                    self.show_signature_help(help);
                }
            }
            (RequestPurpose::Goto(kind), ClientResponse::Locations(locations)) => {
                self.goto_locations(&pending, kind, locations);
            }
            (RequestPurpose::References, ClientResponse::Locations(locations)) => {
                self.references_to_quickfix(&pending, locations);
            }
            (RequestPurpose::DocumentSymbols, ClientResponse::DocumentSymbols(symbols)) => {
                self.pick_document_symbols(&pending, symbols);
            }
            (
                RequestPurpose::WorkspaceSymbols { picker, serial },
                ClientResponse::WorkspaceSymbols(s),
            ) => {
                self.workspace_symbols_answered(picker, serial, pending.key.env, s);
            }
            (purpose @ RequestPurpose::Completion { .. }, ClientResponse::Completion(c)) => {
                self.completion_answered(&pending, purpose, c);
            }
            (
                RequestPurpose::CompletionResolve { serial, index },
                ClientResponse::CompletionItem(item),
            ) => self.completion_resolved(serial, index, *item),
            (RequestPurpose::Rename, ClientResponse::Edit(edit)) => {
                self.rename_answered(&pending, edit);
            }
            (RequestPurpose::CodeActions, ClientResponse::CodeActions(actions)) => {
                self.code_actions_answered(&pending, actions);
            }
            (RequestPurpose::CodeActionResolve, ClientResponse::CodeAction(action)) => {
                self.run_code_action(&pending.key, *action, false);
            }
            (RequestPurpose::ExecuteCommand, ClientResponse::Value(_)) => {}
            (RequestPurpose::Format { before_write }, ClientResponse::TextEdits(edits)) => {
                self.format_answered(&pending, edits, before_write);
            }
            (RequestPurpose::RangeFormat, ClientResponse::TextEdits(edits)) => {
                self.format_answered(&pending, edits, false);
            }
            (RequestPurpose::PullDiagnostics { revision }, ClientResponse::Diagnostics(report)) => {
                self.lsp_pull_answered(&pending, revision, *report);
            }
            (_, _) => {}
        }
    }

    // ---------------------------------------------------------------------------------------
    // Popups.
    // ---------------------------------------------------------------------------------------

    /// Returns the popup, for drawing.
    #[must_use]
    pub fn popup(&self) -> Option<&Popup> {
        self.popup.as_ref()
    }

    /// Shows a popup at the cursor.
    pub(super) fn open_popup(&mut self, lines: Vec<String>) {
        if lines.is_empty() {
            return;
        }
        self.popup = Some(Popup {
            lines,
            anchor: self.window.cursor(),
            top: 0,
        });
        self.redraw = true;
    }

    /// Handles a key while a popup is open: `<C-f>`, `<C-b>`, `<C-e>`, and `<C-y>` scroll it;
    /// any other key closes it and is handled as usual. Returns `true` if the key was taken.
    pub(super) fn popup_key(&mut self, key: KeyInput) -> bool {
        let normal = self.mode == crate::core::edit::Mode::Normal;
        let Some(popup) = self.popup.as_mut() else {
            return false;
        };
        if !normal {
            // In Insert mode the keys mean what they always do there.
            self.popup = None;
            self.redraw = true;
            return false;
        }
        let last_top = popup.lines.len().saturating_sub(POPUP_ROWS);
        let step = match key {
            k if k == KeyInput::ctrl('f') => POPUP_ROWS as isize,
            k if k == KeyInput::ctrl('b') => -(POPUP_ROWS as isize),
            k if k == KeyInput::ctrl('e') => 1,
            k if k == KeyInput::ctrl('y') => -1,
            _ => {
                self.popup = None;
                self.redraw = true;
                return false;
            }
        };
        let top = popup.top as isize + step;
        popup.top = usize::try_from(top.max(0)).unwrap_or(0).min(last_top);
        self.redraw = true;
        true
    }

    // ---------------------------------------------------------------------------------------
    // Hover and signature help.
    // ---------------------------------------------------------------------------------------

    /// `K` with a language server: hover information in a popup.
    pub(super) fn lsp_hover(&mut self) {
        let Some(t) = self.lsp_target("hover", |c| c.hover_provider.is_some()) else {
            return;
        };
        let params = lsp_types::HoverParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: t.document,
                position: t.position,
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        self.lsp_send(
            t.buffer,
            &t.key,
            ClientRequest::Hover(params),
            RequestPurpose::Hover,
        );
    }

    fn show_hover(&mut self, hover: Option<lsp_types::Hover>) {
        let lines = hover
            .map(|h| markdown_lines(&hover_text(h.contents)))
            .unwrap_or_default();
        if lines.is_empty() {
            self.info("guru: no information here");
            return;
        }
        self.open_popup(lines);
    }

    /// `<C-s>` in Insert mode: the signature of the call around the cursor.
    pub(super) fn lsp_signature_help(&mut self) {
        let Some(t) = self.lsp_target("signature help", |c| c.signature_help_provider.is_some())
        else {
            return;
        };
        let params = SignatureHelpParams {
            context: None,
            text_document_position_params: TextDocumentPositionParams {
                text_document: t.document,
                position: t.position,
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        self.lsp_send(
            t.buffer,
            &t.key,
            ClientRequest::SignatureHelp(params),
            RequestPurpose::SignatureHelp,
        );
    }

    fn show_signature_help(&mut self, help: Option<lsp_types::SignatureHelp>) {
        let Some(help) = help.filter(|h| !h.signatures.is_empty()) else {
            self.info("guru: no signature here");
            return;
        };
        let active = help
            .active_signature
            .and_then(|i| usize::try_from(i).ok())
            .unwrap_or(0)
            .min(help.signatures.len().saturating_sub(1));
        let mut lines = Vec::new();
        for (i, signature) in help.signatures.iter().enumerate() {
            let marker = if i == active { "> " } else { "  " };
            lines.push(format!("{marker}{}", signature.label));
        }
        if let Some(signature) = help.signatures.get(active) {
            let parameter = signature
                .active_parameter
                .or(help.active_parameter)
                .and_then(|p| usize::try_from(p).ok());
            if let Some(p) = parameter.and_then(|p| signature.parameters.as_ref()?.get(p)) {
                let label = match &p.label {
                    lsp_types::ParameterLabel::Simple(s) => s.clone(),
                    lsp_types::ParameterLabel::LabelOffsets([start, end]) => {
                        let units: Vec<u16> = signature.label.encode_utf16().collect();
                        let from = usize::try_from(*start).unwrap_or(0).min(units.len());
                        let to = usize::try_from(*end).unwrap_or(0).clamp(from, units.len());
                        String::from_utf16_lossy(units.get(from..to).unwrap_or_default())
                    }
                };
                lines.push(String::new());
                lines.push(format!("parameter: {label}"));
                if let Some(doc) = &p.documentation {
                    lines.extend(markdown_lines(&documentation_text(doc)));
                }
            }
            if let Some(doc) = &signature.documentation {
                lines.push(String::new());
                lines.extend(markdown_lines(&documentation_text(doc)));
            }
        }
        self.open_popup(lines);
    }

    // ---------------------------------------------------------------------------------------
    // Navigation.
    // ---------------------------------------------------------------------------------------

    /// `gd`, `gD`, `grt`, `gri` with a language server.
    pub(super) fn lsp_goto(&mut self, kind: GotoKind) {
        let Some(t) = self.lsp_target(kind.name(), |c| kind.offered(c)) else {
            return;
        };
        let params = GotoDefinitionParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: t.document,
                position: t.position,
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        };
        let request = match kind {
            GotoKind::Definition => ClientRequest::Definition(params),
            GotoKind::Declaration => ClientRequest::Declaration(params),
            GotoKind::TypeDefinition => ClientRequest::TypeDefinition(params),
            GotoKind::Implementation => ClientRequest::Implementation(params),
        };
        self.lsp_send(t.buffer, &t.key, request, RequestPurpose::Goto(kind));
    }

    /// The place an LSP location names, in the server's environment `env`: in buffer
    /// positions when the file has a loaded buffer, else with the server's column, and what
    /// that counts, to be turned into a byte column once the file is read.
    pub(super) fn lsp_place(
        &self,
        location: &lsp_types::Location,
        env: EnvId,
        encoding: PositionEncoding,
    ) -> Option<(Location, Position, ColumnUnits)> {
        let (target, raw) = server_place(location, env)?;
        let loaded = self.buffers.values().find(|b| {
            b.location() == Some(&target)
                && matches!(
                    b.load_state(),
                    crate::core::buffer::LoadState::Loaded | crate::core::buffer::LoadState::New
                )
        });
        Some(match loaded {
            Some(buf) => (
                target,
                from_lsp_clamped(buf.text(), location.range.start, encoding),
                ColumnUnits::Bytes,
            ),
            None => (target, raw, units_of(encoding)),
        })
    }

    fn goto_locations(
        &mut self,
        pending: &PendingRequest,
        kind: GotoKind,
        locations: Vec<lsp_types::Location>,
    ) {
        let encoding = self.lsp_encoding(&pending.key);
        match locations.as_slice() {
            [] => self.error(format!("guru: no {} found", kind.name())),
            [one] => {
                let Some((location, position, units)) =
                    self.lsp_place(one, pending.key.env.clone(), encoding)
                else {
                    self.error("guru: the server named a place that is not a local file");
                    return;
                };
                self.jump_to(location, position, units);
            }
            many => {
                let title = format!(":Lsp {}", kind.name());
                self.locations_to_quickfix(&title, many, pending.key.env.clone(), encoding);
            }
        }
    }

    /// Goes to a place in a file, as a jump (`''` comes back); the column counts `units`.
    pub(super) fn jump_to(&mut self, location: Location, position: Position, units: ColumnUnits) {
        let here = self.current_buffer().and_then(|b| b.location()) == Some(&location);
        self.set_pcmark();
        if !here && !self.open_location(location) {
            return;
        }
        let buffer = self.window.buffer();
        let loading = self.buffers.get(buffer).is_some_and(|b| {
            matches!(
                b.load_state(),
                crate::core::buffer::LoadState::Loading { .. }
                    | crate::core::buffer::LoadState::NotLoaded
            )
        });
        if loading {
            self.picked_position = Some((buffer, position, units));
        } else {
            let col = self.byte_column(position.line, position.col.get(), units);
            let position = Position::new(position.line, ByteCol::new(col));
            let position = self.text().map_or(position, |t| clamp(t, position));
            self.set_cursor_position(position);
        }
    }

    /// `grr`: references to the quickfix list.
    pub(super) fn lsp_references(&mut self) {
        let Some(t) = self.lsp_target("references", |c| c.references_provider.is_some()) else {
            return;
        };
        let params = ReferenceParams {
            text_document_position: TextDocumentPositionParams {
                text_document: t.document,
                position: t.position,
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: ReferenceContext {
                include_declaration: true,
            },
        };
        self.lsp_send(
            t.buffer,
            &t.key,
            ClientRequest::References(params),
            RequestPurpose::References,
        );
    }

    fn references_to_quickfix(
        &mut self,
        pending: &PendingRequest,
        locations: Vec<lsp_types::Location>,
    ) {
        if locations.is_empty() {
            self.error("guru: no references found");
            return;
        }
        let encoding = self.lsp_encoding(&pending.key);
        self.locations_to_quickfix(
            ":Lsp references",
            &locations,
            pending.key.env.clone(),
            encoding,
        );
    }

    /// Makes a quickfix list of places, with the text of their lines, and opens its window.
    fn locations_to_quickfix(
        &mut self,
        title: &str,
        locations: &[lsp_types::Location],
        env: EnvId,
        encoding: PositionEncoding,
    ) {
        let entries: Vec<Entry> = locations
            .iter()
            .filter_map(|l| self.lsp_place(l, env.clone(), encoding))
            .map(|(location, position, units)| {
                let text = self
                    .buffers
                    .values()
                    .find(|b| b.location() == Some(&location))
                    .and_then(|b| b.text().line(position.line))
                    .map(|l| l.to_string().trim().to_string())
                    .unwrap_or_default();
                Entry {
                    location: Some(location),
                    line: position.line.get() + 1,
                    col: position.col.get() + 1,
                    units,
                    text,
                    valid: true,
                    ..Entry::default()
                }
            })
            .collect();
        let count = entries.len();
        self.set_quickfix_list(title, entries);
        let buffer = self.list_buffer(super::quickfix::ListTarget::Quickfix);
        let _ = self.open_list_window(super::quickfix::ListTarget::Quickfix, buffer, None);
        self.info(format!("{title}: {count} places"));
    }

    // ---------------------------------------------------------------------------------------
    // Diagnostics.
    // ---------------------------------------------------------------------------------------

    /// `]d` and `[d`: the next or previous diagnostic of the buffer, going round.
    pub(super) fn diagnostic_jump(&mut self, forward: bool) {
        let buffer = self.window.buffer();
        let cursor = self.window.cursor();
        let target = self.lsp.diagnostics.get(&buffer).and_then(|all| {
            if forward {
                all.next_after(cursor)
            } else {
                all.previous_before(cursor)
            }
            .map(|d| (d.start, d.summary(), d.severity))
        });
        let Some((start, summary, severity)) = target else {
            self.error("guru: no diagnostics");
            return;
        };
        self.set_pcmark();
        let position = self.text().map_or(start, |t| clamp(t, start));
        self.set_cursor_position(position);
        self.info(format!("{}: {summary}", severity.word()));
    }

    /// `<C-w>d`: the diagnostics on the cursor's line, in full, in a popup.
    pub(super) fn diagnostic_detail(&mut self) {
        let buffer = self.window.buffer();
        let line = self.window.cursor().line;
        let lines: Vec<String> = self
            .lsp
            .diagnostics
            .get(&buffer)
            .map(|all| {
                all.on_line(line)
                    .into_iter()
                    .flat_map(diagnostic_lines)
                    .collect()
            })
            .unwrap_or_default();
        if lines.is_empty() {
            self.info("guru: no diagnostics on this line");
            return;
        }
        self.open_popup(lines);
    }

    /// `:Lsp diagnostics`: the buffer's diagnostics to the window's location list.
    pub(super) fn lsp_diagnostics_to_loclist(&mut self) {
        let buffer = self.window.buffer();
        let location = self.current_buffer().and_then(|b| b.location()).cloned();
        let entries: Vec<Entry> = self
            .lsp
            .diagnostics
            .get(&buffer)
            .map(|all| {
                all.all()
                    .into_iter()
                    .map(|d| Entry {
                        location: location.clone(),
                        line: d.start.line.get() + 1,
                        col: d.start.col.get() + 1,
                        end_line: d.end.line.get() + 1,
                        end_col: d.end.col.get() + 1,
                        kind: match d.severity {
                            crate::core::lsp::diagnostics::Severity::Error => EntryKind::Error,
                            crate::core::lsp::diagnostics::Severity::Warning => EntryKind::Warning,
                            crate::core::lsp::diagnostics::Severity::Info => EntryKind::Info,
                            crate::core::lsp::diagnostics::Severity::Hint => EntryKind::Note,
                        },
                        text: d.summary(),
                        valid: location.is_some(),
                        ..Entry::default()
                    })
                    .collect()
            })
            .unwrap_or_default();
        if entries.is_empty() {
            self.info("guru: no diagnostics");
            return;
        }
        self.set_location_list(":Lsp diagnostics", entries);
        let window = self.window_id();
        let buffer = self.list_buffer(super::quickfix::ListTarget::Location(window));
        let _ = self.open_list_window(super::quickfix::ListTarget::Location(window), buffer, None);
    }

    // ---------------------------------------------------------------------------------------
    // Symbols.
    // ---------------------------------------------------------------------------------------

    /// `gO`: the buffer's symbols in the picker.
    pub(super) fn lsp_document_symbols(&mut self) {
        let Some(t) = self.lsp_target("document symbols", |c| c.document_symbol_provider.is_some())
        else {
            return;
        };
        let params = lsp_types::DocumentSymbolParams {
            text_document: t.document,
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        };
        self.lsp_send(
            t.buffer,
            &t.key,
            ClientRequest::DocumentSymbol(params),
            RequestPurpose::DocumentSymbols,
        );
    }

    fn pick_document_symbols(
        &mut self,
        pending: &PendingRequest,
        symbols: Option<lsp_types::DocumentSymbolResponse>,
    ) {
        let encoding = self.lsp_encoding(&pending.key);
        let Some(location) = self
            .buffers
            .get(pending.buffer)
            .and_then(|b| b.location())
            .cloned()
        else {
            return;
        };
        let mut flat: Vec<(String, lsp_types::SymbolKind, lsp_types::Position)> = Vec::new();
        match symbols {
            None => {}
            Some(lsp_types::DocumentSymbolResponse::Flat(list)) => {
                flat.extend(
                    list.into_iter()
                        .map(|s| (s.name, s.kind, s.location.range.start)),
                );
            }
            Some(lsp_types::DocumentSymbolResponse::Nested(list)) => {
                fn walk(
                    out: &mut Vec<(String, lsp_types::SymbolKind, lsp_types::Position)>,
                    symbols: Vec<lsp_types::DocumentSymbol>,
                    prefix: &str,
                ) {
                    for s in symbols {
                        let name = if prefix.is_empty() {
                            s.name.clone()
                        } else {
                            format!("{prefix}::{}", s.name)
                        };
                        out.push((name.clone(), s.kind, s.selection_range.start));
                        if let Some(children) = s.children {
                            walk(out, children, &name);
                        }
                    }
                }
                walk(&mut flat, list, "");
            }
        }
        if flat.is_empty() {
            self.error("guru: no symbols in this buffer");
            return;
        }
        let Some(text) = self.buffers.get(pending.buffer).map(|b| b.text().clone()) else {
            return;
        };
        let items = flat
            .into_iter()
            .map(|(name, kind, start)| {
                let position = from_lsp_clamped(&text, start, encoding);
                crate::core::picker::PickerItem {
                    text: format!("{name}  {}", symbol_kind(kind)),
                    target: crate::core::picker::PickTarget::File {
                        location: location.clone(),
                        line: Some(position.line.get()),
                        col: Some(position.col.get()),
                    },
                }
            })
            .collect();
        self.open_items_picker(crate::core::picker::PickerSource::Outline, items);
    }

    /// `:Pick symbols`: asks the current buffer's server for the workspace symbols that match
    /// the picker's query, again as the query changes.
    /// The server workspace symbols come from: the current buffer's, else any that runs.
    pub(super) fn lsp_symbols_server(&self) -> Option<ServerKey> {
        let buffer = self.window.buffer();
        self.lsp_running(buffer)
            .into_iter()
            .find(|(_, s)| s.capabilities.workspace_symbol_provider.is_some())
            .map(|(a, _)| a.key.clone())
            .or_else(|| {
                self.lsp
                    .servers
                    .iter()
                    .find(|(_, s)| {
                        s.running()
                            .is_some_and(|r| r.capabilities.workspace_symbol_provider.is_some())
                    })
                    .map(|(k, _)| k.clone())
            })
    }

    /// Asks for the workspace symbols that match `query`, for picker `picker`: the request
    /// for an earlier query is cancelled, and its answer, if it comes, is dropped.
    pub(super) fn lsp_workspace_symbols(&mut self, picker: u64, query: String) {
        let buffer = self.window.buffer();
        let found = self.lsp_symbols_server();
        let Some(key) = found else {
            self.error("guru: no running language server offers workspace symbols");
            return;
        };
        let serial = match self.lsp_symbol_search.take() {
            Some(old) => {
                if let Some(request) = old.request {
                    self.lsp_cancel(request);
                }
                old.serial.wrapping_add(1)
            }
            None => 0,
        };
        let params = lsp_types::WorkspaceSymbolParams {
            query,
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        };
        let units = units_of(self.lsp_encoding(&key));
        let request = self.lsp_send(
            buffer,
            &key,
            ClientRequest::WorkspaceSymbol(params),
            RequestPurpose::WorkspaceSymbols { picker, serial },
        );
        self.lsp_symbol_search = Some(SymbolSearch {
            picker,
            serial,
            request: Some(request),
            units,
        });
    }

    /// The picker with `picker` closed: its symbol request, if one is in flight, is
    /// cancelled.
    pub(super) fn lsp_symbols_closed(&mut self, picker: u64) {
        if let Some(search) = self.lsp_symbol_search.take_if(|s| s.picker == picker)
            && let Some(request) = search.request
        {
            self.lsp_cancel(request);
        }
    }

    /// Returns `true` if picker `picker` shows workspace symbols, which are asked for again
    /// as its query changes.
    pub(super) fn lsp_searches_symbols(&self, picker: u64) -> bool {
        self.lsp_symbol_search
            .as_ref()
            .is_some_and(|s| s.picker == picker)
    }

    /// What the columns of picker `picker`'s items count: the server's units for workspace
    /// symbols, else bytes.
    pub(super) fn picker_column_units(&self, picker: u64) -> ColumnUnits {
        self.lsp_symbol_search
            .as_ref()
            .filter(|s| s.picker == picker)
            .map_or(ColumnUnits::Bytes, |s| s.units)
    }

    fn workspace_symbols_answered(
        &mut self,
        picker: u64,
        serial: u64,
        env: EnvId,
        symbols: Option<lsp_types::WorkspaceSymbolResponse>,
    ) {
        let Some(search) = self
            .lsp_symbol_search
            .as_mut()
            .filter(|s| s.picker == picker && s.serial == serial)
        else {
            return;
        };
        search.request = None;
        let mut found: Vec<(String, lsp_types::SymbolKind, Option<lsp_types::Location>)> =
            Vec::new();
        match symbols {
            None => {}
            Some(lsp_types::WorkspaceSymbolResponse::Flat(list)) => {
                found.extend(list.into_iter().map(|s| (s.name, s.kind, Some(s.location))));
            }
            Some(lsp_types::WorkspaceSymbolResponse::Nested(list)) => {
                found.extend(list.into_iter().map(|s| {
                    let location = match s.location {
                        lsp_types::OneOf::Left(l) => Some(l),
                        lsp_types::OneOf::Right(w) => Some(lsp_types::Location {
                            uri: w.uri,
                            range: lsp_types::Range::default(),
                        }),
                    };
                    (s.name, s.kind, location)
                }));
            }
        }
        // The columns stay the server's, turned into bytes when one is picked
        // ([`Editor::picker_column_units`]).
        let items: Vec<crate::core::picker::PickerItem> = found
            .into_iter()
            .filter_map(|(name, kind, location)| {
                let (target, position) = server_place(&location?, env.clone())?;
                let shown = self.location_name(&target);
                Some(crate::core::picker::PickerItem {
                    text: format!("{name}  {}  {shown}", symbol_kind(kind)),
                    target: crate::core::picker::PickTarget::File {
                        location: target,
                        line: Some(position.line.get()),
                        col: Some(position.col.get()),
                    },
                })
            })
            .collect();
        self.symbols_arrived(picker, items);
    }
}

/// The workspace symbols `:Pick symbols` asks for: the latest query's request, so that a
/// request for an earlier one is cancelled and its answer dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SymbolSearch {
    /// The picker they are for.
    picker: u64,
    /// The latest query's number.
    serial: u64,
    /// Its request, until it is answered.
    request: Option<u64>,
    /// What the columns of the server's answers count.
    units: ColumnUnits,
}

/// What a server's columns count.
fn units_of(encoding: PositionEncoding) -> ColumnUnits {
    match encoding {
        PositionEncoding::Utf8 => ColumnUnits::Bytes,
        PositionEncoding::Utf16 => ColumnUnits::Utf16,
    }
}

/// The file and position an LSP location names, in the server's environment, with the
/// server's line and column as they are.
fn server_place(location: &lsp_types::Location, env: EnvId) -> Option<(Location, Position)> {
    let path = uri_to_path(&location.uri)?;
    let start = location.range.start;
    Some((
        Location { env, path },
        Position::new(
            LineIdx::new(usize::try_from(start.line).unwrap_or(0)),
            ByteCol::new(usize::try_from(start.character).unwrap_or(0)),
        ),
    ))
}

/// A diagnostic in full, for the detail popup.
fn diagnostic_lines(d: &Diagnostic) -> Vec<String> {
    let mut tag = String::new();
    if let Some(source) = &d.source {
        tag.push_str(source);
    }
    if let Some(code) = &d.code {
        if !tag.is_empty() {
            tag.push(' ');
        }
        tag.push_str(code);
    }
    let mut lines = Vec::new();
    for (i, line) in d.message.lines().enumerate() {
        if i == 0 {
            let tag = if tag.is_empty() {
                String::new()
            } else {
                format!(" [{tag}]")
            };
            lines.push(format!("{}: {line}{tag}", d.severity.word()));
        } else {
            lines.push(format!("  {line}"));
        }
    }
    lines
}

/// The text of documentation, as Markdown.
pub(super) fn documentation_text(doc: &lsp_types::Documentation) -> String {
    match doc {
        lsp_types::Documentation::String(s) => s.clone(),
        lsp_types::Documentation::MarkupContent(m) => m.value.clone(),
    }
}

/// The word for a symbol's kind.
fn symbol_kind(kind: lsp_types::SymbolKind) -> &'static str {
    use lsp_types::SymbolKind as K;
    match kind {
        K::FILE => "file",
        K::MODULE => "module",
        K::NAMESPACE => "namespace",
        K::PACKAGE => "package",
        K::CLASS => "class",
        K::METHOD => "method",
        K::PROPERTY => "property",
        K::FIELD => "field",
        K::CONSTRUCTOR => "constructor",
        K::ENUM => "enum",
        K::INTERFACE => "interface",
        K::FUNCTION => "function",
        K::VARIABLE => "variable",
        K::CONSTANT => "constant",
        K::STRING => "string",
        K::NUMBER => "number",
        K::BOOLEAN => "boolean",
        K::ARRAY => "array",
        K::OBJECT => "object",
        K::KEY => "key",
        K::NULL => "null",
        K::ENUM_MEMBER => "variant",
        K::STRUCT => "struct",
        K::EVENT => "event",
        K::OPERATOR => "operator",
        K::TYPE_PARAMETER => "type parameter",
        _ => "symbol",
    }
}

/// A position moved inside `text`: a server's place may be past the end after edits.
fn clamp(text: &Text, position: Position) -> Position {
    let last = text.last_line();
    let line = position.line.min(last);
    let len = text.line_len(line).unwrap_or(0);
    let mut col = position.col.get().min(len);
    let start = text.line_to_byte(line).map_or(0, |b| b.get());
    while col > 0 && !text.is_char_boundary(crate::core::text::ByteIdx::new(start + col)) {
        col -= 1;
    }
    Position::new(line, ByteCol::new(col))
}
