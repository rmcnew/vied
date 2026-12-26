//! Completion from language servers (design §11.5, Q10, plan M5.6).
//!
//! `<C-x><C-o>` asks the current buffer's server for completions at the cursor and selects the
//! first, as Vim's omni completion does; typing one of the server's trigger characters asks
//! too, and shows the popup without selecting anything, so that typing goes on undisturbed.
//! Each item replaces its own part of the line: the server's range where it gives one, or
//! the word before the cursor. Matches are filtered by what is typed of each, and while
//! nothing is selected, typing a printable character narrows them and `<BS>` widens them
//! (`:help popupmenu-keys`); for a list the server calls incomplete, typing asks again.
//! `<C-n>`, `<C-p>`, `<C-y>`, and `<C-e>` work as for keyword completion. The popup shows
//! each item's label, kind, and detail; the selected item's documentation is fetched when
//! needed (`completionItem/resolve`) and shown beside it. Snippets are inserted as plain
//! text, their placeholders replaced by their default text (Q10). An accepted item's edits
//! elsewhere (`additionalTextEdits`) are part of the Insert session's undo step.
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
use crate::core::lsp::position::{PositionEncoding, Utf16Col};
use crate::core::lsp::protocol::{ClientRequest, ServerKey};
use crate::core::text::{Bias, ByteCol, ByteIdx, Edit, LineIdx};

/// The most items the popup offers.
const MAX_ITEMS: usize = 200;

/// A language server's item, with what it inserts and the part of the line it replaces.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct LspItem {
    pub(super) item: CompletionItem,
    /// The text it inserts, as plain text.
    text: String,
    /// What the popup shows for it.
    label: String,
    /// Its filter text, in lower case.
    filter: String,
    /// Where its edit starts on the line: the start of the server's range, or the word's.
    start: ByteCol,
    /// How many bytes after the cursor its edit replaces as well.
    after: usize,
}

/// A language server's completions, kept with the matches they gave.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct LspCompletion {
    pub(super) key: ServerKey,
    pub(super) serial: u64,
    /// The line completed.
    line: LineIdx,
    /// Every item the server gave, sorted.
    items: Vec<LspItem>,
    /// The index in `items` of each match, in their order.
    shown: Vec<usize>,
    /// The text after the cursor when the items arrived, as far as any of them replaces it.
    following: String,
    /// The server said the list is incomplete: typing asks again.
    incomplete: bool,
}

impl LspCompletion {
    /// The index in all the items of match `shown`.
    fn index(&self, shown: usize) -> Option<usize> {
        self.shown.get(shown).copied()
    }

    /// What accepting match `shown` does besides inserting it.
    pub(super) fn accepted(&self, shown: usize) -> Option<LspAccepted> {
        let item = self.items.get(self.index(shown)?)?;
        Some(LspAccepted {
            key: self.key.clone(),
            following: self.following.get(..item.after).unwrap_or("").to_string(),
            edits: item.item.additional_text_edits.clone().unwrap_or_default(),
        })
    }
}

/// What an accepted server match changes besides the word.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct LspAccepted {
    key: ServerKey,
    /// The text after the cursor that its edit replaces.
    following: String,
    /// Its edits elsewhere (`additionalTextEdits`), such as an import.
    edits: Vec<TextEdit>,
}

/// Why completions are asked for (`CompletionTriggerKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    /// `<C-x><C-o>`.
    Invoked,
    /// One of the server's trigger characters was typed.
    Character(char),
    /// Typing went on after an incomplete list.
    Incomplete,
}

/// A completion request in flight.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct CompletionWait {
    serial: u64,
    request: u64,
    /// The buffer, line, and the word's start the request was made at.
    buffer: crate::core::buffer::BufferId,
    line: LineIdx,
    start: ByteCol,
    /// The cursor's column when it was made.
    col: ByteCol,
    /// Select the first match (`<C-x><C-o>`), or none (a trigger character).
    select: bool,
}

/// The byte column of `character` in `line`, counted in `encoding`.
fn byte_col(line: &str, character: u32, encoding: PositionEncoding) -> usize {
    match encoding {
        PositionEncoding::Utf8 => {
            let col = usize::try_from(character)
                .unwrap_or(usize::MAX)
                .min(line.len());
            (0..=col)
                .rev()
                .find(|&c| line.is_char_boundary(c))
                .unwrap_or(0)
        }
        PositionEncoding::Utf16 => Utf16Col::new(character).to_byte_col(line),
    }
}

/// The part of the line an item's edit replaces: where it starts, and how many bytes after
/// the request's cursor it reaches. `line` is the line as it was when the request was made,
/// with the cursor at `col`; a range on another line, or not around the cursor, counts as
/// the word's.
fn span_of(
    item: &CompletionItem,
    wait: &CompletionWait,
    line: Option<&str>,
    encoding: PositionEncoding,
) -> (ByteCol, usize) {
    let range = match &item.text_edit {
        Some(CompletionTextEdit::Edit(TextEdit { range, .. })) => *range,
        Some(CompletionTextEdit::InsertAndReplace(e)) => e.insert,
        None => return (wait.start, 0),
    };
    let on_line = |p: lsp_types::Position| {
        let line = line?;
        (usize::try_from(p.line).ok()? == wait.line.get())
            .then(|| byte_col(line, p.character, encoding))
    };
    let start = on_line(range.start)
        .filter(|&s| s <= wait.col.get())
        .map_or(wait.start, ByteCol::new);
    let after = on_line(range.end)
        .and_then(|e| e.checked_sub(wait.col.get()))
        .unwrap_or(0);
    (start, after)
}

/// The items whose filter text begins with what is typed of them, the line from the item's
/// start to the cursor, as indexes into `items`.
fn matching(items: &[LspItem], line: &str, cursor: ByteCol) -> Vec<usize> {
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.start <= cursor
                && line
                    .get(item.start.get()..cursor.get())
                    .is_some_and(|typed| item.filter.starts_with(&typed.to_lowercase()))
        })
        .map(|(i, _)| i)
        .take(MAX_ITEMS)
        .collect()
}

/// The completion that shows `shown` of `items`: the text from the earliest start to the
/// cursor is replaced by each match, which keeps the text before its own item's start.
fn shown_completion(
    items: &[LspItem],
    shown: &[usize],
    line: &str,
    cursor: ByteCol,
) -> Option<(ByteCol, String, Vec<String>, Vec<String>)> {
    let start = shown
        .iter()
        .filter_map(|&i| items.get(i))
        .map(|item| item.start)
        .min()?;
    let original = line.get(start.get()..cursor.get())?.to_string();
    let mut matches = Vec::with_capacity(shown.len());
    let mut labels = Vec::with_capacity(shown.len());
    for item in shown.iter().filter_map(|&i| items.get(i)) {
        let kept = line.get(start.get()..item.start.get()).unwrap_or("");
        matches.push(format!("{kept}{}", item.text));
        labels.push(item.label.clone());
    }
    Some((start, original, matches, labels))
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
        self.start_lsp_completion_with(manual, Trigger::Invoked);
    }

    fn start_lsp_completion_with(&mut self, manual: bool, trigger: Trigger) {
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
        let context = match trigger {
            Trigger::Invoked => CompletionContext {
                trigger_kind: CompletionTriggerKind::INVOKED,
                trigger_character: None,
            },
            Trigger::Character(c) => CompletionContext {
                trigger_kind: CompletionTriggerKind::TRIGGER_CHARACTER,
                trigger_character: Some(String::from(c)),
            },
            Trigger::Incomplete => CompletionContext {
                trigger_kind: CompletionTriggerKind::TRIGGER_FOR_INCOMPLETE_COMPLETIONS,
                trigger_character: None,
            },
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
            col: cursor.col,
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
            self.start_lsp_completion_with(false, Trigger::Character(c));
        }
    }

    /// Returns `true` if a server's popup shows with no match selected: typing narrows its
    /// matches rather than ending completion (`:help popupmenu-keys`).
    pub(super) fn lsp_filtering(&self) -> bool {
        self.insert
            .as_ref()
            .and_then(|s| s.completion.as_ref())
            .is_some_and(|c| c.lsp.is_some() && c.selected.is_none())
    }

    /// The word before the cursor changed while a server's popup showed with no match
    /// selected: filters the items again by what is typed of each, or, for an incomplete
    /// list, asks the server again. Closes the popup when nothing matches or the cursor left
    /// the line or went before the items' starts; returns `false` then.
    pub(super) fn lsp_refilter(&mut self) -> bool {
        let cursor = self.window.cursor();
        let line = self
            .text()
            .and_then(|t| t.line(cursor.line))
            .map(|l| l.to_string())
            .unwrap_or_default();
        let Some(completion) = self.insert.as_mut().and_then(|s| s.completion.as_mut()) else {
            return false;
        };
        let Some(lsp) = completion.lsp.as_mut() else {
            return false;
        };
        let shown = if lsp.line == cursor.line {
            matching(&lsp.items, &line, cursor.col)
        } else {
            Vec::new()
        };
        let incomplete = lsp.incomplete;
        let updated = shown_completion(&lsp.items, &shown, &line, cursor.col);
        let open = match updated {
            Some((start, original, matches, labels)) => {
                lsp.shown = shown;
                completion.start = start;
                completion.original = original;
                completion.matches = matches;
                completion.labels = labels;
                true
            }
            None => false,
        };
        self.popup = None;
        self.redraw = true;
        if !open {
            // Nothing was selected, so the text is as typed: there is nothing to undo.
            if let Some(session) = self.insert.as_mut() {
                session.completion = None;
            }
        }
        if incomplete && (open || lsp_line_has_word(&line, cursor.col, &self.keywords())) {
            self.start_lsp_completion_with(false, Trigger::Incomplete);
        }
        open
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
        // A server's popup with nothing selected gives way to the answer for the word typed
        // since; any other completion is kept.
        let other =
            self.insert.as_ref().is_some_and(|s| s.completion.is_some()) && !self.lsp_filtering();
        let stale = wait.serial != serial
            || self.mode != Mode::Insert
            || self.window.buffer() != wait.buffer
            || cursor.line != wait.line
            || cursor.col < wait.start
            || other;
        if stale {
            if wait.serial != serial {
                self.lsp_completion_wait = Some(wait);
            }
            return;
        }
        let (items, incomplete) = match response {
            Some(CompletionResponse::Array(items)) => (items, false),
            Some(CompletionResponse::List(list)) => (list.items, list.is_incomplete),
            None => (Vec::new(), false),
        };
        let encoding = self.lsp_encoding(&pending.key);
        let Some(line) = self
            .text()
            .and_then(|t| t.line(cursor.line))
            .map(|l| l.to_string())
        else {
            return;
        };
        // The line as it was when the request was made: what was typed since sits before
        // the cursor, after the request's column.
        let then = (cursor.col >= wait.col)
            .then(|| {
                let before = line.get(..wait.col.get())?;
                let after = line.get(cursor.col.get()..)?;
                Some(format!("{before}{after}"))
            })
            .flatten();
        let mut items: Vec<LspItem> = items
            .into_iter()
            .map(|item| {
                let (start, after) = span_of(&item, &wait, then.as_deref(), encoding);
                let filter = item
                    .filter_text
                    .as_deref()
                    .unwrap_or(&item.label)
                    .to_lowercase();
                LspItem {
                    text: insert_text(&item),
                    label: label_of(&item),
                    filter,
                    start,
                    after,
                    item,
                }
            })
            .collect();
        items.sort_by(|a, b| {
            let key = |i: &LspItem| {
                i.item
                    .sort_text
                    .clone()
                    .unwrap_or_else(|| i.item.label.clone())
            };
            key(a).cmp(&key(b))
        });
        let shown = matching(&items, &line, cursor.col);
        let Some((start, original, matches, labels)) =
            shown_completion(&items, &shown, &line, cursor.col)
        else {
            if wait.select {
                self.error("-- Omni completion (^O^N^P) Pattern not found");
            }
            if let Some(session) = self.insert.as_mut() {
                session.completion = None;
            }
            self.popup = None;
            self.redraw = true;
            return;
        };
        let reach = items.iter().map(|i| i.after).max().unwrap_or(0);
        let following = line
            .get(cursor.col.get()..)
            .map(|rest| {
                let end = (0..=reach.min(rest.len()))
                    .rev()
                    .find(|&e| rest.is_char_boundary(e))
                    .unwrap_or(0);
                rest.get(..end).unwrap_or("").to_string()
            })
            .unwrap_or_default();
        if let Some(session) = self.insert.as_mut() {
            session.completion = Some(Completion {
                start,
                original,
                matches,
                labels,
                selected: None,
                backward: false,
                lsp: Some(LspCompletion {
                    key: pending.key.clone(),
                    serial,
                    line: cursor.line,
                    items,
                    shown,
                    following,
                    incomplete,
                }),
            });
        }
        self.popup = None;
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
                let index = lsp.index(selected?)?;
                Some((
                    lsp.key.clone(),
                    lsp.serial,
                    (index, lsp.items.get(index)?.item.clone()),
                ))
            })
        else {
            return;
        };
        let (index, item) = item;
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
        let showing = selected.and_then(|s| lsp.index(s)) == Some(index);
        if let Some(slot) = lsp.items.get_mut(index).map(|i| &mut i.item) {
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
        if showing {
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

    /// A server's match was accepted: the text after the cursor that its edit replaces goes,
    /// and its edits elsewhere (an import, say) are made, all in the Insert session's undo
    /// step. Their positions are in the text the server was asked about; text typed since
    /// is at the cursor, after them.
    pub(super) fn lsp_accept(&mut self, accepted: LspAccepted) {
        let cursor = self.window.cursor();
        if !accepted.following.is_empty() {
            let here = self.text().and_then(|t| {
                let at = t.position_to_byte(cursor).ok()?;
                let end = ByteIdx::new(at.get() + accepted.following.len());
                let line = t.line(cursor.line)?.to_string();
                let rest = line.get(cursor.col.get()..)?;
                rest.starts_with(&accepted.following).then_some(at..end)
            });
            if let Some(range) = here
                && self.apply_edits(vec![Edit::new(range, "")]).is_some()
            {
                self.set_cursor_position(cursor);
                if let Some(session) = self.insert.as_mut() {
                    // `.` deletes the same characters.
                    let deleted = accepted.following.chars().count();
                    session.keys.extend(
                        std::iter::repeat_n(crate::core::keymap::Key::Delete, deleted)
                            .map(crate::core::keymap::KeyInput::key),
                    );
                }
            }
        }
        if accepted.edits.is_empty() {
            return;
        }
        let encoding = self.lsp_encoding(&accepted.key);
        let converted = self
            .text()
            .map(|text| super::lsp_edit::convert_edits(text, &accepted.edits, encoding));
        match converted {
            Some(Ok(converted)) if !converted.is_empty() => {
                let cursor = self.window.cursor();
                if let Some(change) = self.apply_edits(converted) {
                    // Text put at the cursor goes before it, as if typed.
                    self.set_cursor_position(change.map_position(cursor, Bias::Right));
                    self.map_insert_session(&change);
                }
            }
            Some(Err(reason)) => {
                self.error(format!(
                    "guru: the completion's other edits cannot be made: {reason}"
                ));
            }
            _ => {}
        }
    }
}

/// Returns `true` if a keyword character comes just before `col` in `line`.
fn lsp_line_has_word(
    line: &str,
    col: ByteCol,
    keywords: &crate::core::edit::word::Keywords,
) -> bool {
    line.get(..col.get())
        .and_then(|before| before.chars().next_back())
        .is_some_and(|c| keywords.contains(c))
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
