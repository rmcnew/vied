//! Edits from language servers (design §11.5, §5.3, plan M5.7): workspace edits (rename,
//! code actions, `workspace/applyEdit`), formatting, and the questions servers ask.
//!
//! A workspace edit is all or nothing. Every file it names is loaded first (a file without a
//! buffer gets a hidden one), then every edit is converted and checked with `Result`: ranges
//! in the file, in order, not overlapping, and the document version the server named, if any,
//! still current. Only when all of them pass do the buffers change, each in one undo step,
//! and the files are left modified for `:wa`. The service already rejected edits outside the
//! project, in `.git/`, `.vied/`, or `.devcontainer/`, and resource operations (design G20,
//! G29); the editor rejects resource operations again.
//!
//! Formatting applies only to the revision it was asked for: if the buffer changed while the
//! server worked, the edits are dropped, so that text typed meanwhile is never overwritten.

use std::collections::{HashMap, HashSet};

use lsp_types::{
    CodeActionContext, CodeActionOrCommand, CodeActionParams, DocumentChangeOperation,
    DocumentChanges, DocumentFormattingParams, DocumentRangeFormattingParams, ExecuteCommandParams,
    FormattingOptions, MessageActionItem, PartialResultParams, RenameParams,
    ShowMessageRequestParams, TextDocumentIdentifier, TextDocumentPositionParams, TextEdit, Uri,
    WorkDoneProgressParams, WorkspaceEdit,
};
use serde_json::json;

use super::Editor;
use super::files::{Prompt, PromptChoice, PromptPurpose};
use super::lsp::PendingRequest;
use super::lsp_features::RequestPurpose;
use crate::core::buffer::{BufferId, LoadState};
use crate::core::event::Effect;
use crate::core::location::Location;
use crate::core::lsp::position::{PositionEncoding, from_lsp, to_lsp};
use crate::core::lsp::protocol::{ClientRequest, LspCommand, ServerKey, ServerRequestId};
use crate::core::lsp::uri::uri_to_path;
use crate::core::options::{OptionId, OptionValue};
use crate::core::text::{ByteIdx, ChangeSet, Edit, LineIdx, Position, Text, Transaction};

/// Who asked for a workspace edit, to answer once it is applied or refused.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum EditOrigin {
    /// `grn`.
    Rename,
    /// A code action.
    CodeAction,
    /// `workspace/applyEdit`, which the server waits for an answer to.
    Request(ServerKey, ServerRequestId),
}

/// A workspace edit waiting for its files to be read.
#[derive(Debug, Clone)]
pub(super) struct PendingEdit {
    key: ServerKey,
    origin: EditOrigin,
    /// The edits of each document, with the version the server named.
    documents: Vec<(BufferId, Vec<TextEdit>, Option<i32>)>,
    /// The buffers still being read.
    waiting: HashSet<BufferId>,
    /// The revisions of the buffers that were read when the edit came: one changed while
    /// the others were read no longer has the text the server computed the edit for.
    revisions: Vec<(BufferId, u64)>,
}

/// A document a workspace edit changes: its URI, its edits, and the version the server
/// named, if any.
type DocumentEdits = (Uri, Vec<TextEdit>, Option<i32>);

/// The documents an edit changes, with their edits and the versions the server named, in
/// the order they apply. A client that takes `documentChanges` ignores `changes` when both
/// are given (LSP 3.17 `WorkspaceEdit`): servers send both for older clients.
fn document_edits(edit: WorkspaceEdit) -> Result<Vec<DocumentEdits>, String> {
    let mut out: Vec<DocumentEdits> = Vec::new();
    match edit.document_changes {
        None => {
            if let Some(changes) = edit.changes {
                let mut changes: Vec<_> = changes.into_iter().collect();
                changes.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
                out.extend(changes.into_iter().map(|(uri, edits)| (uri, edits, None)));
            }
        }
        Some(DocumentChanges::Edits(edits)) => {
            for e in edits {
                let edits = e.edits.into_iter().map(text_edit).collect();
                out.push((e.text_document.uri, edits, e.text_document.version));
            }
        }
        Some(DocumentChanges::Operations(operations)) => {
            for operation in operations {
                match operation {
                    DocumentChangeOperation::Edit(e) => {
                        let edits = e.edits.into_iter().map(text_edit).collect();
                        out.push((e.text_document.uri, edits, e.text_document.version));
                    }
                    DocumentChangeOperation::Op(_) => {
                        return Err("vied does not create, rename, or delete files for a \
                                    language server"
                            .into());
                    }
                }
            }
        }
    }
    Ok(out)
}

/// The text edit of an annotated one.
fn text_edit(edit: lsp_types::OneOf<TextEdit, lsp_types::AnnotatedTextEdit>) -> TextEdit {
    match edit {
        lsp_types::OneOf::Left(e) => e,
        lsp_types::OneOf::Right(a) => a.text_edit,
    }
}

/// Converts a server's edits of `text` to buffer edits, checking each: its range must be in
/// the text and the edits must not overlap.
///
/// # Errors
///
/// Returns a message naming the first edit that does not fit.
pub(super) fn convert_edits(
    text: &Text,
    edits: &[TextEdit],
    encoding: PositionEncoding,
) -> Result<Vec<Edit>, String> {
    let mut converted: Vec<(usize, usize, usize, &str)> = Vec::with_capacity(edits.len());
    for (i, edit) in edits.iter().enumerate() {
        let start = from_lsp(text, edit.range.start, encoding).map_err(|e| e.to_string())?;
        let end = from_lsp(text, edit.range.end, encoding).map_err(|e| e.to_string())?;
        if end < start {
            return Err(format!("edit {} ends before it starts", i + 1));
        }
        let start = text
            .position_to_byte(start)
            .map_err(|e| e.to_string())?
            .get();
        let end = text.position_to_byte(end).map_err(|e| e.to_string())?.get();
        converted.push((start, end, i, edit.new_text.as_str()));
    }
    // Edits at the same place keep the server's order (LSP: inserts at one place apply in
    // the order given).
    converted.sort_by_key(|&(start, end, i, _)| (start, end, i));
    let mut out: Vec<Edit> = Vec::with_capacity(converted.len());
    let mut last_end = 0usize;
    for (n, &(start, end, _, new_text)) in converted.iter().enumerate() {
        if n > 0 && start < last_end {
            return Err("two edits overlap".into());
        }
        last_end = end;
        out.push(Edit::new(ByteIdx::new(start)..ByteIdx::new(end), new_text));
    }
    // Insertions at the same offset as an earlier edit's end are merged with it, so that
    // the transaction's edits stay disjoint.
    let mut merged: Vec<Edit> = Vec::with_capacity(out.len());
    for edit in out {
        match merged.last_mut() {
            Some(prev) if prev.range().end == edit.range().start && edit.range().is_empty() => {
                let joined = format!("{}{}", prev.replacement(), edit.replacement());
                *prev = Edit::new(prev.range(), joined);
            }
            Some(prev) if prev.range().end == edit.range().start && prev.range().is_empty() => {
                let joined = format!("{}{}", prev.replacement(), edit.replacement());
                *prev = Edit::new(prev.range().start..edit.range().end, joined);
            }
            _ => merged.push(edit),
        }
    }
    Ok(merged)
}

impl Editor {
    /// Applies a workspace edit from a server, all or nothing, once its files are read.
    pub(super) fn apply_workspace_edit(
        &mut self,
        key: &ServerKey,
        edit: WorkspaceEdit,
        origin: EditOrigin,
    ) {
        let documents = match document_edits(edit) {
            Ok(documents) => documents,
            Err(reason) => {
                self.edit_refused(&origin, &reason);
                return;
            }
        };
        if documents.is_empty() {
            self.edit_done(&origin, 0);
            return;
        }
        let mut resolved = Vec::with_capacity(documents.len());
        let mut waiting = HashSet::new();
        let mut revisions = Vec::new();
        for (uri, edits, version) in documents {
            let Some(path) = uri_to_path(&uri) else {
                self.edit_refused(&origin, &format!("{} is not a local file", uri.as_str()));
                return;
            };
            // The file is in the server's environment.
            let location = Location {
                env: key.env.clone(),
                path,
            };
            let buffer = self.buffer_for_edit(location);
            match self.buffers.get(buffer) {
                Some(b)
                    if matches!(
                        b.load_state(),
                        LoadState::Loading { .. } | LoadState::NotLoaded
                    ) =>
                {
                    waiting.insert(buffer);
                }
                Some(b) if !revisions.iter().any(|(id, _)| *id == buffer) => {
                    revisions.push((buffer, b.revision().get()));
                }
                Some(_) | None => {}
            }
            resolved.push((buffer, edits, version));
        }
        let pending = PendingEdit {
            key: key.clone(),
            origin,
            documents: resolved,
            waiting,
            revisions,
        };
        if pending.waiting.is_empty() {
            self.finish_workspace_edit(pending);
        } else {
            self.lsp_pending_edits.push(pending);
        }
    }

    /// The buffer of a file an edit changes: one that exists, or a new hidden one, which is
    /// read.
    fn buffer_for_edit(&mut self, location: Location) -> BufferId {
        if let Some((id, _)) = self
            .buffers
            .iter()
            .find(|(_, b)| b.location() == Some(&location))
        {
            if let Some(effect) = self.start_load(id) {
                self.effects.push(effect);
            }
            return id;
        }
        let id = self.add_buffer(Some(location), None);
        if let Some(effect) = self.start_load(id) {
            self.effects.push(effect);
        }
        id
    }

    /// A buffer was read (or could not be): a workspace edit waiting for it may go on.
    pub(super) fn lsp_edit_buffer_read(&mut self, buffer: BufferId) {
        let failed = self
            .buffers
            .get(buffer)
            .is_none_or(|b| !matches!(b.load_state(), LoadState::Loaded | LoadState::New));
        let mut ready = Vec::new();
        let mut refused = Vec::new();
        let pending = std::mem::take(&mut self.lsp_pending_edits);
        for mut edit in pending {
            if edit.waiting.remove(&buffer) {
                if failed {
                    refused.push(edit);
                    continue;
                }
                if edit.waiting.is_empty() {
                    ready.push(edit);
                    continue;
                }
            }
            self.lsp_pending_edits.push(edit);
        }
        for edit in refused {
            let name = self
                .buffers
                .get(buffer)
                .map(|b| b.display_name())
                .unwrap_or_default();
            self.edit_refused(&edit.origin, &format!("{name} could not be read"));
        }
        for edit in ready {
            self.finish_workspace_edit(edit);
        }
    }

    /// Checks every edit of a workspace edit whose files are read, then applies them all, or
    /// none if any does not fit.
    fn finish_workspace_edit(&mut self, pending: PendingEdit) {
        match self.prepare_workspace_edit(&pending) {
            Ok(prepared) => {
                let mut changed = 0;
                for (buffer, transactions) in prepared {
                    if !self
                        .apply_transactions(buffer, transactions, crate::core::text::Bias::Left)
                        .is_empty()
                    {
                        changed += 1;
                    }
                }
                self.edit_done(&pending.origin, changed);
            }
            Err(reason) => self.edit_refused(&pending.origin, &reason),
        }
    }

    /// The transactions of each buffer a workspace edit changes, in order. A document may be
    /// edited more than once (`documentChanges` allows it, and two URIs may name one file),
    /// each time with positions in the text the edits before left; so each is checked
    /// against a copy of its buffer that takes the edits in turn.
    fn prepare_workspace_edit(
        &self,
        pending: &PendingEdit,
    ) -> Result<Vec<(BufferId, Vec<Transaction>)>, String> {
        let encoding = self.lsp_encoding(&pending.key);
        let mut copies: HashMap<BufferId, Text> = HashMap::new();
        let mut prepared: Vec<(BufferId, Vec<Transaction>)> = Vec::new();
        for (buffer, edits, version) in &pending.documents {
            let buf = self
                .buffers
                .get(*buffer)
                .ok_or("a buffer it changes is gone")?;
            let name = buf.display_name();
            let modifiable = match buf.options().get(OptionId::Modifiable) {
                Some(OptionValue::Bool(b)) => *b,
                _ => true,
            };
            if !modifiable {
                return Err(format!("{name} cannot be changed"));
            }
            let read_then = pending.revisions.iter().find(|(id, _)| id == buffer);
            if read_then.is_some_and(|(_, revision)| *revision != buf.revision().get()) {
                return Err(format!(
                    "{name} changed while the edit waited for other files"
                ));
            }
            if let Some(version) = version
                && !self.lsp_has_version(*buffer, &pending.key, *version)
            {
                return Err(format!("{name} changed since the server computed the edit"));
            }
            let copy = copies.entry(*buffer).or_insert_with(|| buf.text().clone());
            let converted = convert_edits(copy, edits, encoding)
                .map_err(|reason| format!("{name}: {reason}"))?;
            let transaction = Transaction::new(converted);
            transaction
                .validate(copy)
                .map_err(|fault| format!("{name}: {fault}"))?;
            copy.apply(&transaction)
                .map_err(|fault| format!("{name}: {fault}"))?;
            match prepared.iter_mut().find(|(id, _)| id == buffer) {
                Some((_, list)) => list.push(transaction),
                None => prepared.push((*buffer, vec![transaction])),
            }
        }
        Ok(prepared)
    }

    /// Applies `edits` to any buffer as one undo step, moving everything that tracks its
    /// positions; for edits from servers.
    pub(super) fn apply_to_buffer(
        &mut self,
        buffer: BufferId,
        edits: Vec<Edit>,
    ) -> Option<ChangeSet> {
        self.apply_transactions(
            buffer,
            vec![Transaction::new(edits)],
            crate::core::text::Bias::Left,
        )
        .pop()
    }

    /// Applies `transactions` in turn to any buffer as one undo step of its own, moving
    /// everything that tracks its positions, and the cursor with `bias`; returns their
    /// changes. Each must fit the text the ones before leave: one that does not, and those
    /// after it, are not applied.
    pub(super) fn apply_transactions(
        &mut self,
        buffer: BufferId,
        transactions: Vec<Transaction>,
        bias: crate::core::text::Bias,
    ) -> Vec<ChangeSet> {
        let transactions: Vec<Transaction> =
            transactions.into_iter().filter(|t| !t.is_noop()).collect();
        if transactions.is_empty() {
            return Vec::new();
        }
        let current = buffer == self.window.buffer();
        let levels = self
            .options
            .number(OptionId::UndoLevels, self.option_context());
        let now = self.undo_clock();
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return Vec::new();
        };
        let mut cursor = if current {
            self.window.cursor()
        } else {
            buf.last_cursor().unwrap_or_default()
        };
        // Edits of the server's are a step of their own.
        buf.undo_tree_mut().commit(levels);
        let mut changes = Vec::new();
        for transaction in transactions {
            let Some(buf) = self.buffers.get_mut(buffer) else {
                break;
            };
            if transaction.validate(buf.text()).is_err() {
                break;
            }
            let Ok(change) = buf.apply(&transaction) else {
                break;
            };
            buf.undo_tree_mut().record(&change, cursor, now);
            self.after_change(buffer, &change, true);
            cursor = change.map_position(cursor, bias);
            changes.push(change);
        }
        if let Some(buf) = self.buffers.get_mut(buffer) {
            buf.undo_tree_mut().commit(levels);
        }
        if current && !changes.is_empty() {
            let clamped = self.text().map_or(cursor, |t| {
                let line = cursor.line.min(t.last_line());
                let len = t.line_len(line).unwrap_or(0);
                Position::new(
                    line,
                    crate::core::text::ByteCol::new(cursor.col.get().min(len)),
                )
            });
            self.set_cursor_position(clamped);
        }
        self.redraw = true;
        changes
    }

    fn edit_refused(&mut self, origin: &EditOrigin, reason: &str) {
        match origin {
            EditOrigin::Request(key, id) => {
                self.effects.push(Effect::Lsp(Box::new(LspCommand::Reply {
                    key: key.clone(),
                    id: id.clone(),
                    result: Ok(json!({ "applied": false, "failureReason": reason })),
                })));
                self.error(format!(
                    "vied: {} asked for an edit that cannot be made: {reason}",
                    key.name
                ));
            }
            EditOrigin::Rename | EditOrigin::CodeAction => {
                self.error(format!("vied: the edit cannot be made: {reason}"));
            }
        }
    }

    fn edit_done(&mut self, origin: &EditOrigin, files: usize) {
        match origin {
            EditOrigin::Request(key, id) => {
                self.effects.push(Effect::Lsp(Box::new(LspCommand::Reply {
                    key: key.clone(),
                    id: id.clone(),
                    result: Ok(json!({ "applied": true })),
                })));
            }
            EditOrigin::Rename => {
                if files > 1 {
                    self.info(format!("vied: renamed in {files} files; :wa writes them"));
                }
            }
            EditOrigin::CodeAction => {}
        }
    }

    /// `workspace/applyEdit` from a server.
    pub(super) fn lsp_apply_edit_request(
        &mut self,
        key: ServerKey,
        id: ServerRequestId,
        params: lsp_types::ApplyWorkspaceEditParams,
    ) {
        let origin = EditOrigin::Request(key.clone(), id);
        self.apply_workspace_edit(&key, params.edit, origin);
    }

    /// `window/showMessageRequest`: the server's question, with its answers as choices.
    pub(super) fn lsp_message_request(
        &mut self,
        key: ServerKey,
        id: ServerRequestId,
        params: ShowMessageRequestParams,
    ) {
        let actions = params.actions.unwrap_or_default();
        let mut choices = vec![PromptChoice {
            label: "Dismiss".into(),
            key: '0',
        }];
        for (i, action) in actions.iter().take(9).enumerate() {
            let digit = char::from_digit(u32::try_from(i + 1).unwrap_or(9), 10).unwrap_or('9');
            choices.push(PromptChoice {
                label: action.title.clone(),
                key: digit,
            });
        }
        let message = format!("{}: {}", key.name, params.message);
        self.ask(
            Prompt { message, choices },
            PromptPurpose::LspMessage { key, id, actions },
        );
    }

    /// The user answered a server's question.
    pub(super) fn lsp_message_answered(
        &mut self,
        key: ServerKey,
        id: ServerRequestId,
        actions: Vec<MessageActionItem>,
        picked: usize,
    ) {
        let result = picked
            .checked_sub(1)
            .and_then(|i| actions.get(i))
            .map_or(serde_json::Value::Null, |a| json!({ "title": a.title }));
        self.effects.push(Effect::Lsp(Box::new(LspCommand::Reply {
            key,
            id,
            result: Ok(result),
        })));
    }

    // ---------------------------------------------------------------------------------------
    // Rename.
    // ---------------------------------------------------------------------------------------

    /// `grn`: asks for the new name of the symbol under the cursor.
    pub(super) fn lsp_rename_prompt(&mut self) {
        if self
            .lsp_running(self.window.buffer())
            .iter()
            .all(|(_, s)| s.capabilities.rename_provider.is_none())
        {
            self.error("vied: no language server of this buffer offers rename");
            return;
        }
        let word = self.word_under_cursor().unwrap_or_default();
        self.ask_input(
            "New name: ".into(),
            word,
            super::tree::InputPurpose::LspRename,
        );
    }

    /// The new name was typed: asks the server for the edit.
    pub(super) fn lsp_rename(&mut self, new_name: String) {
        let Some(t) = self.lsp_target("rename", |c| c.rename_provider.is_some()) else {
            return;
        };
        let params = RenameParams {
            text_document_position: TextDocumentPositionParams {
                text_document: t.document,
                position: t.position,
            },
            new_name,
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        self.lsp_send(
            t.buffer,
            &t.key,
            ClientRequest::Rename(params),
            RequestPurpose::Rename,
        );
    }

    pub(super) fn rename_answered(
        &mut self,
        pending: &PendingRequest,
        edit: Option<WorkspaceEdit>,
    ) {
        let Some(edit) = edit else {
            self.error("vied: nothing to rename here");
            return;
        };
        let current = self
            .buffers
            .get(pending.buffer)
            .is_some_and(|b| b.revision().get() == pending.revision);
        if !current {
            self.error("vied: the buffer changed while the server prepared the rename; try again");
            return;
        }
        self.apply_workspace_edit(&pending.key.clone(), edit, EditOrigin::Rename);
    }

    // ---------------------------------------------------------------------------------------
    // Code actions.
    // ---------------------------------------------------------------------------------------

    /// `gra`: asks for the code actions at the cursor, or for the lines `range` (from 0).
    pub(super) fn lsp_code_actions(&mut self, range: Option<(LineIdx, LineIdx)>) {
        let Some(t) = self.lsp_target("code actions", |c| c.code_action_provider.is_some()) else {
            return;
        };
        let Some(text) = self.text().cloned() else {
            return;
        };
        let lsp_range = match range {
            Some((first, last)) => {
                let end_col = text.line_len(last).unwrap_or(0);
                lsp_types::Range {
                    start: to_lsp(&text, Position::new(first, Default::default()), t.encoding),
                    end: to_lsp(
                        &text,
                        Position::new(last, crate::core::text::ByteCol::new(end_col)),
                        t.encoding,
                    ),
                }
            }
            None => lsp_types::Range {
                start: t.position,
                end: t.position,
            },
        };
        let (first, last) = range.unwrap_or((self.window.cursor().line, self.window.cursor().line));
        let diagnostics: Vec<lsp_types::Diagnostic> = self
            .lsp
            .diagnostics
            .get(&t.buffer)
            .map(|all| {
                all.all()
                    .into_iter()
                    .filter(|d| d.start.line <= last && d.end.line >= first)
                    .map(|d| lsp_types::Diagnostic {
                        range: lsp_types::Range {
                            start: to_lsp(&text, d.start, t.encoding),
                            end: to_lsp(&text, d.end, t.encoding),
                        },
                        severity: Some(match d.severity {
                            crate::core::lsp::diagnostics::Severity::Error => {
                                lsp_types::DiagnosticSeverity::ERROR
                            }
                            crate::core::lsp::diagnostics::Severity::Warning => {
                                lsp_types::DiagnosticSeverity::WARNING
                            }
                            crate::core::lsp::diagnostics::Severity::Info => {
                                lsp_types::DiagnosticSeverity::INFORMATION
                            }
                            crate::core::lsp::diagnostics::Severity::Hint => {
                                lsp_types::DiagnosticSeverity::HINT
                            }
                        }),
                        code: d.code.clone().map(lsp_types::NumberOrString::String),
                        source: d.source.clone(),
                        message: d.message.clone(),
                        ..lsp_types::Diagnostic::default()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let params = CodeActionParams {
            text_document: t.document,
            range: lsp_range,
            context: CodeActionContext {
                diagnostics,
                only: None,
                trigger_kind: Some(lsp_types::CodeActionTriggerKind::INVOKED),
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        };
        self.lsp_send(
            t.buffer,
            &t.key,
            ClientRequest::CodeAction(params),
            RequestPurpose::CodeActions,
        );
    }

    pub(super) fn code_actions_answered(
        &mut self,
        pending: &PendingRequest,
        actions: Vec<CodeActionOrCommand>,
    ) {
        if actions.is_empty() {
            self.info("vied: no code actions here");
            return;
        }
        let items = actions
            .iter()
            .enumerate()
            .map(|(i, action)| {
                let text = match action {
                    CodeActionOrCommand::Command(c) => c.title.clone(),
                    CodeActionOrCommand::CodeAction(a) => match &a.kind {
                        Some(kind) if !kind.as_str().is_empty() => {
                            format!("{}  ({})", a.title, kind.as_str())
                        }
                        _ => a.title.clone(),
                    },
                };
                crate::core::picker::PickerItem {
                    text,
                    target: crate::core::picker::PickTarget::CodeAction(i),
                }
            })
            .collect();
        self.lsp_code_actions = Some((pending.key.clone(), actions));
        self.open_items_picker(crate::core::picker::PickerSource::CodeActions, items);
    }

    /// A code action was picked.
    pub(super) fn code_action_picked(&mut self, index: usize) {
        let Some((key, actions)) = self.lsp_code_actions.take() else {
            return;
        };
        let Some(action) = actions.into_iter().nth(index) else {
            return;
        };
        match action {
            CodeActionOrCommand::Command(command) => self.lsp_execute(&key, command),
            CodeActionOrCommand::CodeAction(action) => self.run_code_action(&key, action, true),
        }
    }

    /// Runs a code action: its edit, then its command; one with neither is resolved first,
    /// if the server can.
    pub(super) fn run_code_action(
        &mut self,
        key: &ServerKey,
        action: lsp_types::CodeAction,
        may_resolve: bool,
    ) {
        if action.edit.is_none() && action.command.is_none() {
            let resolvable = self
                .lsp
                .servers
                .get(key)
                .and_then(super::lsp::ServerState::running)
                .is_some_and(|s| {
                    matches!(
                        &s.capabilities.code_action_provider,
                        Some(lsp_types::CodeActionProviderCapability::Options(o))
                            if o.resolve_provider == Some(true)
                    )
                });
            if may_resolve && resolvable {
                let buffer = self.window.buffer();
                self.lsp_send(
                    buffer,
                    key,
                    ClientRequest::CodeActionResolve(Box::new(action)),
                    RequestPurpose::CodeActionResolve,
                );
            } else {
                self.error("vied: the code action does nothing");
            }
            return;
        }
        if let Some(edit) = action.edit {
            self.apply_workspace_edit(key, edit, EditOrigin::CodeAction);
        }
        if let Some(command) = action.command {
            self.lsp_execute(key, command);
        }
    }

    fn lsp_execute(&mut self, key: &ServerKey, command: lsp_types::Command) {
        let params = ExecuteCommandParams {
            command: command.command,
            arguments: command.arguments.unwrap_or_default(),
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        let buffer = self.window.buffer();
        self.lsp_send(
            buffer,
            key,
            ClientRequest::ExecuteCommand(params),
            RequestPurpose::ExecuteCommand,
        );
    }

    // ---------------------------------------------------------------------------------------
    // Formatting.
    // ---------------------------------------------------------------------------------------

    /// The formatting options: 'shiftwidth' (or 'tabstop') and 'expandtab'.
    fn formatting_options(&self) -> FormattingOptions {
        let context = self.option_context();
        let shiftwidth = self.options.number(OptionId::ShiftWidth, context);
        let tabstop = self.options.number(OptionId::TabStop, context);
        let size = if shiftwidth > 0 { shiftwidth } else { tabstop };
        FormattingOptions {
            tab_size: u32::try_from(size).unwrap_or(8),
            insert_spaces: self.options.flag(OptionId::ExpandTab, context),
            ..FormattingOptions::default()
        }
    }

    /// `:Lsp format`: formats the buffer; `before_write` for a write that waits for it.
    /// Returns `false` if no server can.
    pub(super) fn lsp_format_buffer(&mut self, before_write: Option<BufferId>) -> bool {
        let buffer = before_write.unwrap_or_else(|| self.window.buffer());
        self.lsp_flush(buffer);
        let found = self
            .lsp_running(buffer)
            .into_iter()
            .find(|(_, s)| s.capabilities.document_formatting_provider.is_some())
            .map(|(a, _)| (a.key.clone(), a.uri.clone()));
        let Some((key, uri)) = found else {
            if before_write.is_none() {
                self.error("vied: no language server of this buffer offers formatting");
            }
            return false;
        };
        let params = DocumentFormattingParams {
            text_document: TextDocumentIdentifier { uri },
            options: self.formatting_options(),
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        self.lsp_send(
            buffer,
            &key,
            ClientRequest::Formatting(params),
            RequestPurpose::Format {
                before_write: before_write.is_some(),
            },
        );
        true
    }

    /// `gq` or `=` over lines with a server that formats ranges; returns `false` if none
    /// does, so that Vim's formatting applies.
    pub(super) fn lsp_format_lines(&mut self, first: LineIdx, last: LineIdx) -> bool {
        let buffer = self.window.buffer();
        self.lsp_flush(buffer);
        let found = self
            .lsp_running(buffer)
            .into_iter()
            .find(|(_, s)| s.capabilities.document_range_formatting_provider.is_some())
            .map(|(a, s)| (a.key.clone(), a.uri.clone(), s.encoding));
        let Some((key, uri, encoding)) = found else {
            return false;
        };
        let Some(text) = self.text().cloned() else {
            return false;
        };
        let end = Position::new(
            last,
            crate::core::text::ByteCol::new(text.line_len(last).unwrap_or(0)),
        );
        let params = DocumentRangeFormattingParams {
            text_document: TextDocumentIdentifier { uri },
            range: lsp_types::Range {
                start: to_lsp(&text, Position::new(first, Default::default()), encoding),
                end: to_lsp(&text, end, encoding),
            },
            options: self.formatting_options(),
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        self.lsp_send(
            buffer,
            &key,
            ClientRequest::RangeFormatting(params),
            RequestPurpose::RangeFormat,
        );
        true
    }

    /// Formatting edits arrived: they apply only to the revision they were made for.
    pub(super) fn format_answered(
        &mut self,
        pending: &PendingRequest,
        edits: Vec<TextEdit>,
        before_write: bool,
    ) {
        let current = self
            .buffers
            .get(pending.buffer)
            .is_some_and(|b| b.revision().get() == pending.revision);
        if !current {
            let message = "vied: the buffer changed while the server formatted it; it is not \
                           formatted";
            self.warn(message);
            if before_write {
                self.write_after_format(pending.buffer);
            }
            return;
        }
        let encoding = self.lsp_encoding(&pending.key);
        let converted = self
            .buffers
            .get(pending.buffer)
            .map(|b| convert_edits(b.text(), &edits, encoding));
        match converted {
            Some(Ok(converted)) => {
                let _ = self.apply_to_buffer(pending.buffer, converted);
            }
            Some(Err(reason)) => {
                self.error(format!("vied: the formatting cannot be applied: {reason}"))
            }
            None => {}
        }
        if before_write {
            self.write_after_format(pending.buffer);
        }
    }

    /// Formatting before a write failed: the buffer is written as it is.
    pub(super) fn format_before_write_failed(&mut self, buffer: BufferId, error: &str) {
        self.warn(format!(
            "vied: formatting failed ({error}); written unformatted"
        ));
        self.write_after_format(buffer);
    }

    /// The word under the cursor, for the rename prompt.
    fn word_under_cursor(&self) -> Option<String> {
        let text = self.text()?;
        let cursor = self.window.cursor();
        let line = text.line(cursor.line)?.to_string();
        let col = cursor.col.get().min(line.len());
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let start = line
            .get(..col)?
            .char_indices()
            .rev()
            .take_while(|(_, c)| is_word(*c))
            .last()
            .map_or(col, |(i, _)| i);
        let end = line
            .get(col..)?
            .char_indices()
            .find(|(_, c)| !is_word(*c))
            .map_or(line.len(), |(i, _)| col + i);
        line.get(start..end)
            .filter(|w| !w.is_empty())
            .map(str::to_string)
    }
}

/// A write that waits for its buffer to be formatted (`format_on_save`, design G12).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct FormatWrite {
    buffer: BufferId,
    force: bool,
    then: super::files::AfterWrite,
    encoding: Option<crate::core::buffer::Encoding>,
    /// The formatting is over: the next write of the buffer goes ahead.
    done: bool,
}

impl Editor {
    /// Returns `true` while a write is carried out or waits for formatting.
    pub(super) fn writing(&self) -> bool {
        self.pending_write.is_some() || self.format_write.as_ref().is_some_and(|f| !f.done)
    }

    /// Returns `true` while a write of `buffer` waits for it to be formatted.
    pub(super) fn formatting_before_write(&self, buffer: BufferId) -> bool {
        self.format_write
            .as_ref()
            .is_some_and(|f| !f.done && f.buffer == buffer)
    }

    /// Before a write of a buffer's whole own file: formats it first if its language says so
    /// and a server can. Returns `true` if the write waits for the formatting.
    pub(super) fn format_before_write(&mut self, spec: &super::files::WriteSpec<'_>) -> bool {
        if let Some(waiting) = &self.format_write {
            if waiting.done && waiting.buffer == spec.buffer {
                self.format_write = None;
                return false;
            }
            if !waiting.done {
                self.error("vied: a buffer is being formatted before it is written; try again");
                return true;
            }
            self.format_write = None;
        }
        // An agent's file is written as the agent wrote it (design §16.5).
        if spec.then == super::files::AfterWrite::Agent {
            return false;
        }
        let whole = spec.lines.is_none_or(|(first, last)| {
            first == LineIdx::ZERO
                && self
                    .buffers
                    .get(spec.buffer)
                    .is_some_and(|b| last >= b.text().last_line())
        });
        if spec.file.is_some() || !whole || spec.rename {
            return false;
        }
        let language =
            self.buffers
                .get(spec.buffer)
                .and_then(|b| match b.options().get(OptionId::FileType) {
                    Some(OptionValue::String(name)) if !name.is_empty() => Some(name.clone()),
                    _ => None,
                });
        let Some(language) = language.filter(|l| self.lsp.config.format_on_save(l)) else {
            return false;
        };
        let _ = language;
        if !self.lsp_format_buffer(Some(spec.buffer)) {
            return false;
        }
        self.format_write = Some(FormatWrite {
            buffer: spec.buffer,
            force: spec.force,
            then: spec.then,
            encoding: spec.encoding,
            done: false,
        });
        true
    }

    /// The formatting before a write is over (applied, dropped, or failed): the write goes on.
    pub(super) fn write_after_format(&mut self, buffer: BufferId) {
        let Some(waiting) = self.format_write.as_mut().filter(|w| w.buffer == buffer) else {
            return;
        };
        waiting.done = true;
        let spec = super::files::WriteSpec {
            buffer,
            force: waiting.force,
            file: None,
            lines: None,
            then: waiting.then,
            rename: false,
            encoding: waiting.encoding,
        };
        self.write_buffer(&spec);
        // The write started, or was refused with a message: either way nothing waits now.
        self.format_write = None;
        if spec.then.for_agent() && !self.is_writing(buffer) {
            // The agent queue hears of a refusal, as of a failed write.
            let reason = self.message.as_ref().map_or_else(
                || "vied could not write the file".to_string(),
                |m| m.text().to_string(),
            );
            self.agent_save_done(buffer, Err(reason));
        }
        if !self.writing() {
            // Refused: as when a write of `:wa` cannot start, the rest is not written.
            self.write_queue = None;
            if self.in_frame() {
                self.resume_commands();
            }
        }
    }
}
