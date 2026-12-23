//! Completion from language servers (design §11.5, Q10, plan M5.6).
//!
//! `<C-x><C-o>` asks the current buffer's server for completions at the cursor and selects the
//! first, as Vim's omni completion does; typing one of the server's trigger characters asks
//! too, and shows the popup without selecting anything, so that typing goes on undisturbed.
//! Matches are filtered by the text typed since the word's start, and `<C-n>`, `<C-p>`,
//! `<C-y>`, and `<C-e>` work as for keyword completion. The popup shows each item's label,
//! kind, and detail; the selected item's documentation is fetched when needed
//! (`completionItem/resolve`) and shown beside it. Snippets are inserted as plain text, their
//! placeholders replaced by their default text (Q10).
//!
//! The latest request wins: a new one cancels the one before (`$/cancelRequest`), and an
//! answer for an earlier request, or for a cursor that has left the word, is dropped.

use lsp_types::{
    CompletionContext, CompletionItem, CompletionParams, CompletionResponse, CompletionTextEdit,
    CompletionTriggerKind, InsertTextFormat, PartialResultParams, TextDocumentPositionParams,
    TextEdit, WorkDoneProgressParams,
};

use super::Editor;
use super::insert::Completion;
use super::lsp::PendingRequest;
use super::lsp_features::{RequestPurpose, documentation_text, markdown_lines};
use crate::core::edit::Mode;
use crate::core::lsp::position::from_lsp;
use crate::core::lsp::protocol::{ClientRequest, ServerKey};
use crate::core::text::ByteCol;

/// The most items the popup offers.
const MAX_ITEMS: usize = 200;

/// A language server's completions, kept with the matches they gave.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct LspCompletion {
    pub(super) key: ServerKey,
    pub(super) serial: u64,
    /// The items, in the order of the matches.
    pub(super) items: Vec<CompletionItem>,
}

/// A completion request in flight.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct CompletionWait {
    serial: u64,
    request: u64,
    /// The buffer, line, and the word's start the request was made at.
    buffer: crate::core::buffer::BufferId,
    line: crate::core::text::LineIdx,
    start: ByteCol,
    /// Select the first match (`<C-x><C-o>`), or none (a trigger character).
    select: bool,
}

/// The text a snippet inserts: placeholders become their default text, tab stops nothing,
/// and escaped characters themselves (design Q10): `foo(${1:x}, $2)$0` inserts `foo(x, )`.
pub(super) fn plain_snippet(snippet: &str) -> String {
    let mut out = String::with_capacity(snippet.len());
    let mut chars = snippet.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '$' => match chars.peek() {
                Some(d) if d.is_ascii_digit() => {
                    while chars.peek().is_some_and(char::is_ascii_digit) {
                        chars.next();
                    }
                }
                Some('{') => {
                    chars.next();
                    // `${1}`, `${1:default}`, `${1|a,b|}`, or `${name:default}`.
                    while chars
                        .peek()
                        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
                    {
                        chars.next();
                    }
                    match chars.next() {
                        Some(':') => {
                            // The default, which may hold nested placeholders.
                            let mut depth = 1;
                            let mut inner = String::new();
                            for c in chars.by_ref() {
                                match c {
                                    '{' => depth += 1,
                                    '}' => {
                                        depth -= 1;
                                        if depth == 0 {
                                            break;
                                        }
                                    }
                                    _ => {}
                                }
                                inner.push(c);
                            }
                            out.push_str(&plain_snippet(&inner));
                        }
                        Some('|') => {
                            // A choice: its first option.
                            let mut first = String::new();
                            let mut taking = true;
                            for c in chars.by_ref() {
                                if c == '}' {
                                    break;
                                }
                                if c == ',' || c == '|' {
                                    taking = false;
                                } else if taking {
                                    first.push(c);
                                }
                            }
                            out.push_str(&first);
                        }
                        _ => {}
                    }
                }
                _ => out.push('$'),
            },
            other => out.push(other),
        }
    }
    out
}

/// The text an item inserts, as plain text.
fn insert_text(item: &CompletionItem) -> String {
    let text = match &item.text_edit {
        Some(CompletionTextEdit::Edit(e)) => e.new_text.clone(),
        Some(CompletionTextEdit::InsertAndReplace(e)) => e.new_text.clone(),
        None => item
            .insert_text
            .clone()
            .unwrap_or_else(|| item.label.clone()),
    };
    if item.insert_text_format == Some(InsertTextFormat::SNIPPET) {
        plain_snippet(&text)
    } else {
        text
    }
}

/// The word for an item's kind.
fn kind_word(kind: Option<lsp_types::CompletionItemKind>) -> &'static str {
    use lsp_types::CompletionItemKind as K;
    match kind {
        Some(K::METHOD) => "method",
        Some(K::FUNCTION) => "function",
        Some(K::CONSTRUCTOR) => "constructor",
        Some(K::FIELD) => "field",
        Some(K::VARIABLE) => "variable",
        Some(K::CLASS) => "class",
        Some(K::INTERFACE) => "interface",
        Some(K::MODULE) => "module",
        Some(K::PROPERTY) => "property",
        Some(K::UNIT) => "unit",
        Some(K::VALUE) => "value",
        Some(K::ENUM) => "enum",
        Some(K::KEYWORD) => "keyword",
        Some(K::SNIPPET) => "snippet",
        Some(K::COLOR) => "color",
        Some(K::FILE) => "file",
        Some(K::REFERENCE) => "reference",
        Some(K::FOLDER) => "folder",
        Some(K::ENUM_MEMBER) => "variant",
        Some(K::CONSTANT) => "constant",
        Some(K::STRUCT) => "struct",
        Some(K::EVENT) => "event",
        Some(K::OPERATOR) => "operator",
        Some(K::TYPE_PARAMETER) => "type parameter",
        _ => "",
    }
}

/// What the popup shows for an item: its label, kind, and detail.
fn label_of(item: &CompletionItem) -> String {
    let mut label = item.label.clone();
    let kind = kind_word(item.kind);
    if !kind.is_empty() {
        label.push_str("  ");
        label.push_str(kind);
    }
    if let Some(detail) = item.detail.as_ref().filter(|d| !d.is_empty()) {
        label.push_str("  ");
        label.push_str(detail.lines().next().unwrap_or(""));
    }
    label
}

impl Editor {
    /// Asks for completions at the cursor: `manual` for `<C-x><C-o>`.
    pub(super) fn start_lsp_completion(&mut self, manual: bool) {
        self.start_lsp_completion_with(manual, None);
    }

    fn start_lsp_completion_with(&mut self, manual: bool, trigger: Option<char>) {
        let buffer = self.window.buffer();
        let offered = self
            .lsp_running(buffer)
            .iter()
            .any(|(_, s)| s.capabilities.completion_provider.is_some());
        if !offered {
            if manual {
                self.error("-- Omni completion (^O^N^P) Pattern not found");
            }
            return;
        }
        let Some(t) = self.lsp_target("completion", |c| c.completion_provider.is_some()) else {
            return;
        };
        let cursor = self.window.cursor();
        let keywords = self.keywords();
        let start = self
            .text()
            .and_then(|text| text.line(cursor.line))
            .map(|line| {
                let line = line.to_string();
                let before = line.get(..cursor.col.get()).unwrap_or("").to_string();
                before
                    .char_indices()
                    .rev()
                    .take_while(|&(_, c)| keywords.contains(c))
                    .last()
                    .map_or(before.len(), |(i, _)| i)
            })
            .unwrap_or(cursor.col.get());
        if let Some(old) = self.lsp_completion_wait.take() {
            self.lsp_cancel(old.request);
        }
        self.lsp_completion_serial += 1;
        let serial = self.lsp_completion_serial;
        let context = CompletionContext {
            trigger_kind: if trigger.is_some() {
                CompletionTriggerKind::TRIGGER_CHARACTER
            } else {
                CompletionTriggerKind::INVOKED
            },
            trigger_character: trigger.map(String::from),
        };
        let params = CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: t.document,
                position: t.position,
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: Some(context),
        };
        let request = self.lsp_send(
            t.buffer,
            &t.key,
            ClientRequest::Completion(params),
            RequestPurpose::Completion { serial },
        );
        self.lsp_completion_wait = Some(CompletionWait {
            serial,
            request,
            buffer: t.buffer,
            line: cursor.line,
            start: ByteCol::new(start),
            select: manual,
        });
    }

    /// A character was typed in Insert mode: one of the server's trigger characters asks
    /// for completions.
    pub(super) fn lsp_maybe_trigger(&mut self, c: char) {
        let buffer = self.window.buffer();
        let completing = self.insert.as_ref().is_some_and(|s| s.completion.is_some());
        if completing {
            return;
        }
        let triggered = self.lsp_running(buffer).iter().any(|(_, s)| {
            s.capabilities
                .completion_provider
                .as_ref()
                .and_then(|p| p.trigger_characters.as_ref())
                .is_some_and(|chars| chars.iter().any(|t| t.chars().eq(std::iter::once(c))))
        });
        if triggered {
            self.start_lsp_completion_with(false, Some(c));
        }
    }

    /// Completions arrived.
    pub(super) fn completion_answered(
        &mut self,
        pending: &PendingRequest,
        purpose: RequestPurpose,
        response: Option<CompletionResponse>,
    ) {
        let RequestPurpose::Completion { serial } = purpose else {
            return;
        };
        let Some(wait) = self.lsp_completion_wait.take() else {
            return;
        };
        let cursor = self.window.cursor();
        let stale = wait.serial != serial
            || self.mode != Mode::Insert
            || self.window.buffer() != wait.buffer
            || cursor.line != wait.line
            || cursor.col < wait.start
            || self.insert.as_ref().is_some_and(|s| s.completion.is_some());
        if stale {
            if wait.serial != serial {
                self.lsp_completion_wait = Some(wait);
            }
            return;
        }
        let items = match response {
            Some(CompletionResponse::Array(items)) => items,
            Some(CompletionResponse::List(list)) => list.items,
            None => Vec::new(),
        };
        let encoding = self.lsp_encoding(&pending.key);
        let Some(text) = self.text().cloned() else {
            return;
        };
        // The word starts where the server's edits start, if they say.
        let start = items
            .iter()
            .find_map(|item| match &item.text_edit {
                Some(CompletionTextEdit::Edit(TextEdit { range, .. })) => Some(range.start),
                Some(CompletionTextEdit::InsertAndReplace(e)) => Some(e.insert.start),
                None => None,
            })
            .and_then(|p| from_lsp(&text, p, encoding).ok())
            .filter(|p| p.line == cursor.line && p.col <= cursor.col)
            .map_or(wait.start, |p| p.col);
        let typed = text
            .line(cursor.line)
            .map(|l| l.to_string())
            .and_then(|l| l.get(start.get()..cursor.col.get()).map(str::to_string))
            .unwrap_or_default();
        let lower = typed.to_lowercase();
        let mut kept: Vec<CompletionItem> = items
            .into_iter()
            .filter(|item| {
                let filter = item.filter_text.as_deref().unwrap_or(&item.label);
                filter.to_lowercase().starts_with(&lower)
            })
            .collect();
        kept.sort_by(|a, b| {
            let key = |i: &CompletionItem| i.sort_text.clone().unwrap_or_else(|| i.label.clone());
            key(a).cmp(&key(b))
        });
        kept.truncate(MAX_ITEMS);
        if kept.is_empty() {
            if wait.select {
                self.error("-- Omni completion (^O^N^P) Pattern not found");
            }
            return;
        }
        let matches: Vec<String> = kept.iter().map(insert_text).collect();
        let labels: Vec<String> = kept.iter().map(label_of).collect();
        if let Some(session) = self.insert.as_mut() {
            session.completion = Some(Completion {
                start,
                original: typed,
                matches,
                labels,
                selected: None,
                backward: false,
                lsp: Some(LspCompletion {
                    key: pending.key.clone(),
                    serial,
                    items: kept,
                }),
            });
        }
        if wait.select {
            self.set_completion(Some(0));
        }
        self.redraw = true;
    }

    /// A server's match was selected: its detail goes to the message line, and its
    /// documentation, fetched first if the server can, beside the popup.
    pub(super) fn lsp_completion_selected(&mut self, selected: Option<usize>) {
        self.popup = None;
        let Some((key, serial, item)) = self
            .insert
            .as_ref()
            .and_then(|s| s.completion.as_ref())
            .and_then(|c| {
                let lsp = c.lsp.as_ref()?;
                Some((
                    lsp.key.clone(),
                    lsp.serial,
                    lsp.items.get(selected?)?.clone(),
                ))
            })
        else {
            return;
        };
        let Some(index) = selected else {
            return;
        };
        if item.documentation.is_some() {
            self.show_completion_documentation(&item);
            return;
        }
        let resolvable = self
            .lsp
            .servers
            .get(&key)
            .and_then(super::lsp::ServerState::running)
            .is_some_and(|s| {
                s.capabilities
                    .completion_provider
                    .as_ref()
                    .and_then(|p| p.resolve_provider)
                    == Some(true)
            });
        if resolvable {
            let buffer = self.window.buffer();
            self.lsp_send(
                buffer,
                &key,
                ClientRequest::CompletionResolve(Box::new(item)),
                RequestPurpose::CompletionResolve { serial, index },
            );
        }
    }

    /// A completion item's documentation arrived.
    pub(super) fn completion_resolved(&mut self, serial: u64, index: usize, item: CompletionItem) {
        let Some(completion) = self.insert.as_mut().and_then(|s| s.completion.as_mut()) else {
            return;
        };
        let selected = completion.selected;
        let Some(lsp) = completion.lsp.as_mut().filter(|l| l.serial == serial) else {
            return;
        };
        if let Some(slot) = lsp.items.get_mut(index) {
            if item.documentation.is_some() {
                slot.documentation.clone_from(&item.documentation);
            }
            if item.detail.is_some() {
                slot.detail.clone_from(&item.detail);
            }
            if item.additional_text_edits.is_some() {
                slot.additional_text_edits
                    .clone_from(&item.additional_text_edits);
            }
        }
        if selected == Some(index) {
            self.show_completion_documentation(&item);
        }
    }

    fn show_completion_documentation(&mut self, item: &CompletionItem) {
        let mut lines = Vec::new();
        if let Some(detail) = item.detail.as_ref().filter(|d| !d.is_empty()) {
            lines.extend(detail.lines().map(str::to_string));
        }
        if let Some(doc) = &item.documentation {
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.extend(markdown_lines(&documentation_text(doc)));
        }
        if !lines.is_empty() {
            self.open_popup(lines);
        }
    }

    /// The edits an accepted completion adds elsewhere (an import, say).
    pub(super) fn lsp_additional_edits(&mut self, key: &ServerKey, edits: &[TextEdit]) {
        let encoding = self.lsp_encoding(key);
        let buffer = self.window.buffer();
        let converted = self
            .text()
            .map(|text| super::lsp_edit::convert_edits(text, edits, encoding));
        match converted {
            Some(Ok(converted)) if !converted.is_empty() => {
                let _ = self.apply_to_buffer(buffer, converted);
            }
            Some(Err(reason)) => {
                self.error(format!(
                    "vied: the completion's other edits cannot be made: {reason}"
                ));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::plain_snippet;

    #[test]
    fn snippets_become_plain_text() {
        // Design Q10: placeholders are removed, their default text kept.
        assert_eq!(plain_snippet("foo(${1:x}, $2)$0"), "foo(x, )");
        assert_eq!(
            plain_snippet("${1|one,two|} \\$ ${2:a ${3:b}}"),
            "one $ a b"
        );
        assert_eq!(plain_snippet("price: $"), "price: $");
        assert_eq!(plain_snippet("${TM_FILENAME:name}"), "name");
    }
}
