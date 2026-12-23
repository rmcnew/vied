//! Insert and Replace modes (`:help insert.txt`, `:help ins-special-keys`).
//!
//! An Insert session lasts from the command that starts it to `<Esc>`. It forms one undo step
//! (split by `<C-g>u` and by cursor keys), records its keys for `.`, and on `<Esc>` repeats
//! its text for a count and copies it to the other lines of a block insert.

use std::num::NonZeroUsize;

use crate::core::buffer::{BufferId, Revision};
use crate::core::edit::word::{BLANK, class};
use crate::core::edit::{Action, InsertEntry, Mode, NormalCommand, PutStyle};
use crate::core::event::ListedEntry;
use crate::core::keymap::{Key, KeyInput};
use crate::core::options::OptionId;
use crate::core::registers::{RegisterKind, RegisterName};
use crate::core::text::{
    Bias, ByteCol, ByteIdx, ChangeSet, DisplayCol, Edit, Graphemes, LineIdx, Position, byte_col_at,
    display_col_of, first_non_blank, next_grapheme_boundary, prev_grapheme_boundary,
};

use super::cmdcomplete::{FileQuery, ListingTarget};
use super::operator::{indent_of, make_indent};
use super::visual::{insert_point, str_width};
use super::{END_OF_LINE, Editor};

/// The most candidates keyword completion collects.
const MAX_COMPLETIONS: usize = 1_000;

/// An Insert or Replace session.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct InsertSession {
    /// The buffer typed in.
    buffer: BufferId,
    entry: InsertEntry,
    count: usize,
    /// Where typing started: `backspace=start` allows deleting before it.
    start: Position,
    /// The text typed, for `".` and counted inserts.
    typed: String,
    /// In Replace mode, the text each typed character replaced (`None` past the end of the
    /// line), so that `<BS>` restores it.
    replaced: Vec<Option<String>>,
    pending: Pending,
    block: Option<BlockInsert>,
    /// The keys typed, for `.`.
    pub(super) keys: Vec<KeyInput>,
    pub(super) completion: Option<Completion>,
    /// The line holds only indent inserted by 'autoindent' (Vim's `did_ai`), which is removed
    /// if nothing else is typed on it.
    auto_indent: Option<LineIdx>,
    /// The line on which `<C-o>` was typed with the cursor past its end; the cursor returns
    /// there if the command leaves it on that line.
    eol_before_command: Option<LineIdx>,
    /// The session is in Replace mode.
    replace: bool,
    /// A space was typed, and no `<Tab>` since (Vim's `inserted_space`): `<BS>` then deletes
    /// one space rather than back to the previous 'softtabstop' stop.
    inserted_space: bool,
}

/// A key that waits for another.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum Pending {
    #[default]
    None,
    /// `<C-r>`, and how the register is inserted.
    Register(RegisterInsert),
    /// `<C-v>`, collecting digits of a character code.
    Literal {
        radix: u32,
        digits: String,
        max: usize,
    },
    /// `<C-g>`.
    CtrlG,
    /// `<C-x>` (`:help i_CTRL-X`).
    CtrlX,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RegisterInsert {
    /// As if typed (`<C-r>`).
    Typed,
    /// Literally (`<C-r><C-r>`, `<C-r><C-p>`).
    Literal,
    /// Literally and linewise text above the line (`<C-r><C-o>`).
    Original,
}

/// A blockwise insert or append (`:help v_b_I`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BlockInsert {
    first: LineIdx,
    last: LineIdx,
    /// The display column the text goes in at, or `None` to append at each line's end.
    vcol: Option<usize>,
    append: bool,
    /// The first line's length before typing.
    line_len: usize,
    /// Where typing started on the first line.
    col: ByteCol,
    /// For Visual `I` and `A`: the block's first display column, where the cursor goes
    /// afterwards (Vim's op_insert()).
    return_to: Option<usize>,
}

/// Keyword, file name, and language-server completion (`:help i_CTRL-N`).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Completion {
    pub(super) start: ByteCol,
    pub(super) original: String,
    /// The matches in the order they are shown: as found for `<C-n>`, reversed for `<C-p>`,
    /// so that the nearest match is always next to the original text.
    pub(super) matches: Vec<String>,
    /// What the popup shows for each match: the match, or for a language server's items the
    /// label with its kind and detail.
    pub(super) labels: Vec<String>,
    pub(super) selected: Option<usize>,
    /// Started with `<C-p>`: matches are numbered from the end of the list.
    pub(super) backward: bool,
    /// The items of a language server, when it gave the matches.
    pub(super) lsp: Option<super::lsp_complete::LspCompletion>,
}

/// A `<C-x><C-f>` waiting for its directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileCompletionWait {
    buffer: BufferId,
    revision: Revision,
    cursor: Position,
    /// Where the file name starts.
    start: ByteCol,
    original: String,
    query: FileQuery,
}

/// The message when `<C-x><C-f>` finds nothing.
const FILE_COMPLETION_FAILED: &str = "-- File name completion (^F^N^P) Pattern not found";

/// Returns `true` for a character of a file name, as the default Unix 'isfname' has it.
fn is_file_name_char(c: char) -> bool {
    c.is_alphanumeric() || "/.-_+,#$%~=".contains(c)
}

/// The completion popup, for drawing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletionMenu<'a> {
    /// The candidates.
    pub items: &'a [String],
    /// The selected candidate, if any.
    pub selected: Option<usize>,
    /// Where the completed word starts.
    pub anchor: Position,
}

impl Editor {
    /// Returns `true` if mappings apply to `key` in Insert mode: not to the key after
    /// `<C-v>`, `<C-r>`, or `<C-g>`, nor to the keys of the `<C-x>` submodes after `<C-x>`
    /// (Vim's `at_ins_compl_key()`).
    pub(super) fn insert_maps_key(&self, key: KeyInput) -> bool {
        let Some(session) = self.insert.as_ref() else {
            return true;
        };
        match session.pending {
            Pending::None => true,
            Pending::CtrlX => !is_ctrl_x_key(key),
            Pending::Register(_) | Pending::Literal { .. } | Pending::CtrlG => false,
        }
    }

    /// Returns the completion popup, while keyword completion is active.
    #[must_use]
    pub fn completion_menu(&self) -> Option<CompletionMenu<'_>> {
        let session = self.insert.as_ref()?;
        let completion = session.completion.as_ref()?;
        Some(CompletionMenu {
            items: &completion.labels,
            selected: completion.selected,
            anchor: Position::new(self.window.cursor().line, completion.start),
        })
    }

    /// `i a I A gI o O gi R` (`:help inserting`).
    pub(super) fn start_insert(&mut self, entry: InsertEntry, count: Option<NonZeroUsize>) {
        if !self.check_modifiable() {
            return;
        }
        let n = count.map_or(1, NonZeroUsize::get);
        let cursor = self.window.cursor();
        self.mode = Mode::Insert;
        let Some(text) = self.text() else {
            return;
        };
        let len = text.line_len(cursor.line).unwrap_or(0);
        let line = text.line(cursor.line);
        let target = match entry {
            InsertEntry::Before | InsertEntry::Replace => None,
            InsertEntry::After => line
                .filter(|_| len > 0)
                .map(|l| next_grapheme_boundary(l, cursor.col.get()).unwrap_or(len)),
            InsertEntry::LineStart => line.map(|l| {
                // On a line of blanks, `I` goes to its end.
                if l.to_string().trim().is_empty() {
                    len
                } else {
                    first_non_blank(l).get()
                }
            }),
            InsertEntry::Column0 => Some(0),
            InsertEntry::LineEnd => {
                self.window
                    .set_cursor(Position::new(cursor.line, ByteCol::new(len)), END_OF_LINE);
                None
            }
            InsertEntry::LastInsert => {
                let mark = self.current_buffer().and_then(|b| b.marks().last_insert);
                if let Some(pos) = mark {
                    let pos = self.clamped(pos);
                    self.set_cursor(pos);
                }
                None
            }
            InsertEntry::OpenBelow | InsertEntry::OpenAbove => {
                if !self.open_line(entry == InsertEntry::OpenAbove) {
                    self.mode = Mode::Normal;
                    return;
                }
                None
            }
        };
        if let Some(col) = target {
            self.set_cursor(Position::new(cursor.line, ByteCol::new(col)));
        }
        self.begin_insert(entry, n, entry == InsertEntry::Replace);
    }

    /// Opens a new line below or above the cursor line, indented with 'autoindent', and puts
    /// the cursor on it.
    fn open_line(&mut self, above: bool) -> bool {
        let cursor = self.window.cursor();
        let indent = self.autoindent_for(cursor.line);
        let Some(text) = self.text() else {
            return false;
        };
        let indent_len = indent.len();
        let (edit, line) = if above {
            let Ok(at) = text.line_to_byte(cursor.line) else {
                return false;
            };
            (Edit::insert(at, format!("{indent}\n")), cursor.line)
        } else {
            let len = text.line_len(cursor.line).unwrap_or(0);
            let Ok(at) = text.position_to_byte(Position::new(cursor.line, ByteCol::new(len)))
            else {
                return false;
            };
            (
                Edit::insert(at, format!("\n{indent}")),
                LineIdx::new(cursor.line.get() + 1),
            )
        };
        if self.apply_edits(vec![edit]).is_none() {
            return false;
        }
        self.set_cursor(Position::new(line, ByteCol::new(indent_len)));
        if indent_len > 0
            && let Some(session) = self.insert.as_mut()
        {
            session.auto_indent = Some(line);
        }
        self.pending_auto_indent = (indent_len > 0).then_some(line);
        true
    }

    /// Starts an Insert or Replace session at the cursor.
    pub(super) fn begin_insert(&mut self, entry: InsertEntry, count: usize, replace: bool) {
        // Vim warns when Insert mode starts in a read-only buffer, before anything is typed.
        self.warn_if_readonly();
        self.mode = if replace { Mode::Replace } else { Mode::Insert };
        let start = self.window.cursor();
        self.insert = Some(InsertSession {
            buffer: self.window.buffer(),
            entry,
            count,
            start,
            typed: String::new(),
            replaced: Vec::new(),
            pending: Pending::None,
            block: None,
            keys: Vec::new(),
            completion: None,
            auto_indent: self.pending_auto_indent.take(),
            eol_before_command: None,
            replace,
            inserted_space: false,
        });
        self.redraw = true;
    }

    /// Starts a blockwise insert (`I`, or after `c`) or append (`A`) at display column `vcol`
    /// of lines `first` to `last`; the cursor is already on the first line. With `return_to`,
    /// the cursor ends at that display column of the first line.
    pub(super) fn begin_block_insert(
        &mut self,
        first: LineIdx,
        last: LineIdx,
        vcol: usize,
        append: bool,
        return_to: Option<usize>,
    ) {
        if self.insert.is_none() {
            self.begin_insert(InsertEntry::Before, 1, false);
        }
        let cursor = self.window.cursor();
        let line_len = self.text().and_then(|t| t.line_len(first)).unwrap_or(0);
        if let Some(session) = self.insert.as_mut() {
            session.block = Some(BlockInsert {
                first,
                last,
                vcol: Some(vcol),
                append,
                line_len,
                col: cursor.col,
                return_to,
            });
        }
    }

    /// `A` on a block made with `$`: appends at the end of every line. The cursor ends at
    /// display column `return_to` of the first line.
    pub(super) fn begin_block_append_to_end(
        &mut self,
        first: LineIdx,
        last: LineIdx,
        return_to: usize,
    ) {
        let len = self.text().and_then(|t| t.line_len(first)).unwrap_or(0);
        self.mode = Mode::Insert;
        self.window
            .set_cursor(Position::new(first, ByteCol::new(len)), END_OF_LINE);
        self.begin_insert(InsertEntry::Before, 1, false);
        if let Some(session) = self.insert.as_mut() {
            session.block = Some(BlockInsert {
                first,
                last,
                vcol: None,
                append: true,
                line_len: len,
                col: ByteCol::new(len),
                return_to: Some(return_to),
            });
        }
    }

    /// Handles one key in Insert or Replace mode.
    pub(super) fn insert_key(&mut self, key: KeyInput) {
        if self.insert.is_none() {
            self.begin_insert(InsertEntry::Before, 1, self.mode == Mode::Replace);
        }
        if !self.settle_insert_session() {
            self.error("E21: Cannot make changes, 'modifiable' is off");
            return;
        }
        let pending = self
            .insert
            .as_mut()
            .map(|s| std::mem::take(&mut s.pending))
            .unwrap_or_default();
        match pending {
            Pending::None => {}
            Pending::Register(how) => {
                self.record_insert_key(key);
                self.insert_register_key(key, how);
                return;
            }
            Pending::Literal { radix, digits, max } => {
                self.record_insert_key(key);
                self.literal_key(key, radix, digits, max);
                return;
            }
            Pending::CtrlG => {
                self.record_insert_key(key);
                match key.plain_char() {
                    Some('u') => self.commit_undo(),
                    Some('j') => self.insert_vertical(true),
                    Some('k') => self.insert_vertical(false),
                    _ => {}
                }
                return;
            }
            // `<C-x><C-f>` completes file names; `<C-x><C-n>` and `<C-x><C-p>` complete
            // keywords as `<C-n>` and `<C-p>` do. Any other key ends the submode and is
            // handled as usual.
            Pending::CtrlX => {
                if key == KeyInput::ctrl('f') {
                    self.record_insert_key(key);
                    self.end_completion();
                    self.start_file_completion();
                    return;
                }
                if key == KeyInput::ctrl('o') {
                    self.record_insert_key(key);
                    self.end_completion();
                    self.start_lsp_completion(true);
                    return;
                }
            }
        }
        if self.completion_key(key) {
            return;
        }
        let ctrl = key.modifiers().ctrl;
        match key.code() {
            Key::Esc => {
                self.leave_insert(true);
                return;
            }
            Key::Char('[') if ctrl => {
                self.leave_insert(true);
                return;
            }
            Key::Char('c') if ctrl => {
                self.leave_insert(false);
                return;
            }
            _ => {}
        }
        self.record_insert_key(key);
        match key.code() {
            Key::Char(c) if !ctrl && !key.modifiers().alt && !key.modifiers().super_key => {
                if c == ' '
                    && let Some(session) = self.insert.as_mut()
                {
                    session.inserted_space = true;
                }
                self.insert_char(c);
                self.lsp_maybe_trigger(c);
            }
            Key::Enter => self.insert_newline(),
            Key::Char('m' | 'j') if ctrl => self.insert_newline(),
            Key::Tab => self.insert_tab(),
            Key::Char('i') if ctrl => self.insert_tab(),
            Key::Backspace => self.insert_backspace(),
            Key::Char('h') if ctrl => self.insert_backspace(),
            Key::Delete => self.insert_delete(),
            Key::Char('w') if ctrl => self.delete_word_before(),
            Key::Char('u') if ctrl => self.delete_line_before(),
            Key::Char('t') if ctrl => self.shift_current_line(false),
            Key::Char('d') if ctrl => self.shift_current_line(true),
            Key::Char('v' | 'q') if ctrl => self.set_pending(Pending::Literal {
                radix: 0,
                digits: String::new(),
                max: 0,
            }),
            Key::Char('r') if ctrl => self.set_pending(Pending::Register(RegisterInsert::Typed)),
            Key::Char('g') if ctrl => self.set_pending(Pending::CtrlG),
            Key::Char('x') if ctrl => {
                self.set_pending(Pending::CtrlX);
                self.info("-- ^X mode (^F^N^P)");
            }
            Key::Char('a') if ctrl => self.insert_last_inserted(false),
            Key::Char('@') if ctrl => self.insert_last_inserted(true),
            Key::Char(' ') if ctrl => self.insert_last_inserted(true),
            Key::Char('e') if ctrl => self.insert_from_line(true),
            Key::Char('y') if ctrl => self.insert_from_line(false),
            Key::Char('o') if ctrl => self.insert_normal_command(),
            Key::Insert => {
                let replace = self.mode != Mode::Replace;
                self.mode = if replace { Mode::Replace } else { Mode::Insert };
                if let Some(session) = self.insert.as_mut() {
                    session.replace = replace;
                }
            }
            Key::Left | Key::Right | Key::Up | Key::Down | Key::Home | Key::End => {
                self.insert_cursor_key(key);
            }
            Key::PageUp | Key::PageDown => {
                let scroll = if key.code() == Key::PageUp {
                    crate::core::edit::Scroll::PageUp
                } else {
                    crate::core::edit::Scroll::PageDown
                };
                self.break_insert();
                self.scroll(scroll, None);
            }
            _ => {}
        }
    }

    fn set_pending(&mut self, pending: Pending) {
        if let Some(session) = self.insert.as_mut() {
            session.pending = pending;
        }
    }

    fn record_insert_key(&mut self, key: KeyInput) {
        if let Some(session) = self.insert.as_mut() {
            session.keys.push(key);
        }
    }

    // ---------------------------------------------------------------------------------------
    // Typing.
    // ---------------------------------------------------------------------------------------

    /// Inserts `text` at the cursor (or over the text in Replace mode) and moves after it.
    fn insert_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let cursor = self.window.cursor();
        let replace = self.mode == Mode::Replace;
        let Some(buffer_text) = self.text() else {
            return;
        };
        let Ok(at) = buffer_text.position_to_byte(cursor) else {
            return;
        };
        let line = buffer_text.line(cursor.line);
        let mut end = at;
        let mut replaced = Vec::new();
        if replace && let Some(line) = line {
            let len = line.len_bytes();
            let mut col = cursor.col.get();
            for (_, grapheme) in Graphemes::new(ropey::RopeSlice::from(text)) {
                if grapheme.contains('\n') {
                    // A line break typed in Replace mode replaces nothing: the rest of the line
                    // moves down (`:help Replace-mode`).
                    replaced.push(None);
                } else if col < len {
                    let next = next_grapheme_boundary(line, col).unwrap_or(len);
                    replaced.push(Some(line.byte_slice(col..next).to_string()));
                    col = next;
                } else {
                    replaced.push(None);
                }
            }
            end = ByteIdx::new(at.get() + (col - cursor.col.get()));
        }
        if self
            .apply_edits(vec![Edit::new(at..end, text.to_string())])
            .is_none()
        {
            return;
        }
        let breaks = text.matches('\n').count();
        let new_pos = if breaks == 0 {
            Position::new(cursor.line, ByteCol::new(cursor.col.get() + text.len()))
        } else {
            let tail = text.rsplit('\n').next().map_or(0, str::len);
            Position::new(LineIdx::new(cursor.line.get() + breaks), ByteCol::new(tail))
        };
        self.set_cursor(new_pos);
        if let Some(session) = self.insert.as_mut() {
            session.typed.push_str(text);
            session.replaced.extend(replaced);
            if session.auto_indent == Some(cursor.line) && !text.trim().is_empty() {
                session.auto_indent = None;
            }
        }
        self.set_change_marks_for_insert();
    }

    fn set_change_marks_for_insert(&mut self) {
        let cursor = self.window.cursor();
        if let Some(start) = self.insert.as_ref().map(|s| s.start)
            && let Some(buf) = self.buffers.get_mut(self.window.buffer())
        {
            let marks = buf.marks_mut();
            marks.change_start = Some(start.min(cursor));
            marks.change_end = Some(cursor);
        }
    }

    fn insert_char(&mut self, c: char) {
        let mut buf = [0; 4];
        self.insert_text(c.encode_utf8(&mut buf));
        if c != ' ' && c != '\t' {
            self.auto_wrap();
        }
    }

    /// Breaks the line at a blank when it grows past 'textwidth' (`:help fo-t`).
    fn auto_wrap(&mut self) {
        let tw = self.number_option(OptionId::TextWidth);
        if tw == 0 {
            return;
        }
        let tabstop = self.tabstop();
        let cursor = self.window.cursor();
        let Some(line) = self.text().and_then(|t| t.line(cursor.line)) else {
            return;
        };
        let line_text = line.to_string();
        let cursor_vcol = display_col_of(line, cursor.col, tabstop).get();
        if cursor_vcol <= tw {
            return;
        }
        // The last blank run before the cursor that leaves the text before it within
        // 'textwidth'; the first one past the indent if none does.
        let indent_end = line_text.len() - line_text.trim_start_matches([' ', '\t']).len();
        let mut best: Option<(usize, usize)> = None;
        let bytes = line_text.as_bytes();
        let mut i = cursor.col.get().min(bytes.len());
        while i > indent_end {
            let b = bytes.get(i - 1).copied().unwrap_or(0);
            if b == b' ' || b == b'\t' {
                let end = i;
                let mut start = i - 1;
                while start > indent_end && matches!(bytes.get(start - 1), Some(b' ' | b'\t')) {
                    start -= 1;
                }
                if start <= indent_end {
                    break;
                }
                let before = display_col_of(line, ByteCol::new(start), tabstop).get();
                best = Some((start, end));
                if before <= tw {
                    break;
                }
                i = start;
            } else {
                i -= 1;
            }
        }
        let Some((start, end)) = best else {
            return;
        };
        let indent = self.autoindent_for(cursor.line);
        let Ok(base) = self
            .text()
            .map_or(Err(()), |t| t.line_to_byte(cursor.line).map_err(|_| ()))
        else {
            return;
        };
        let replacement = format!("\n{indent}");
        let indent_len = indent.len();
        if self
            .apply_edits(vec![Edit::new(
                ByteIdx::new(base.get() + start)..ByteIdx::new(base.get() + end),
                replacement,
            )])
            .is_some()
        {
            let col = cursor.col.get() - end + indent_len;
            self.set_cursor(Position::new(
                LineIdx::new(cursor.line.get() + 1),
                ByteCol::new(col),
            ));
        }
    }

    fn insert_newline(&mut self) {
        let cursor = self.window.cursor();
        let indent = self.autoindent_for(cursor.line);
        let Some(text) = self.text() else {
            return;
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let line_text = line.to_string();
        let Ok(at) = text.position_to_byte(cursor) else {
            return;
        };
        // Blanks after the cursor are dropped when 'autoindent' indents the new line, and a
        // line left holding only autoindent loses it (Vim's `did_ai`).
        let after = line_text.get(cursor.col.get()..).unwrap_or("");
        let ai = self.flag_option(OptionId::AutoIndent);
        let skip_after = if ai {
            after.len() - after.trim_start_matches([' ', '\t']).len()
        } else {
            0
        };
        let only_ai = self
            .insert
            .as_ref()
            .is_some_and(|s| s.auto_indent == Some(cursor.line));
        let (from, indent) = if only_ai
            && line_text
                .get(..cursor.col.get())
                .is_some_and(|b| b.trim().is_empty())
        {
            let base = ByteIdx::new(at.get() - cursor.col.get());
            (base, indent)
        } else {
            (at, indent)
        };
        let replace_end = if self.mode == Mode::Replace {
            at
        } else {
            ByteIdx::new(at.get() + skip_after)
        };
        let indent_len = indent.len();
        // Autoindent removed from the line left behind (its blanks are single bytes).
        let removed_ai = at.get() - from.get();
        let edit = Edit::new(from..replace_end, format!("\n{indent}"));
        if self.apply_edits(vec![edit]).is_none() {
            return;
        }
        let line = LineIdx::new(cursor.line.get() + 1);
        self.set_cursor(Position::new(line, ByteCol::new(indent_len)));
        if let Some(session) = self.insert.as_mut() {
            session.typed.push('\n');
            // As in Vim's open_line(), the line break and every blank of the new indent
            // replaced nothing, so `<BS>` in Replace mode deletes them; the entries of the
            // indent removed from the line above go with it.
            let kept = session.replaced.len().saturating_sub(removed_ai);
            session.replaced.truncate(kept);
            session.replaced.push(None);
            session
                .replaced
                .extend(std::iter::repeat_n(None, indent_len));
            session.auto_indent = (indent_len > 0).then_some(line);
        }
        self.set_change_marks_for_insert();
    }

    fn insert_tab(&mut self) {
        if let Some(session) = self.insert.as_mut() {
            session.inserted_space = false;
        }
        let expandtab = self.flag_option(OptionId::ExpandTab);
        let sts = self.softtabstop();
        if !expandtab && sts == 0 {
            self.insert_text("\t");
            return;
        }
        let tabstop = self.tabstop();
        let cursor = self.window.cursor();
        let Some(line) = self.text().and_then(|t| t.line(cursor.line)) else {
            return;
        };
        let vcol = display_col_of(line, cursor.col, tabstop).get();
        let step = if sts > 0 { sts } else { tabstop };
        let target = (vcol / step + 1) * step;
        if self.mode == Mode::Replace {
            self.replace_tab(target - vcol, expandtab);
            return;
        }
        if expandtab {
            self.insert_text(&" ".repeat(target - vcol));
            return;
        }
        // 'softtabstop' without 'expandtab': spaces and tabs that reach the next stop,
        // merging blanks before the cursor into tabs.
        let line_text = line.to_string();
        let before = line_text.get(..cursor.col.get()).unwrap_or("");
        let blanks = before.len() - before.trim_end_matches(' ').len();
        let start_col = cursor.col.get() - blanks;
        let start_vcol = display_col_of(line, ByteCol::new(start_col), tabstop).get();
        let mut fill = String::new();
        let mut col = start_vcol;
        while col + (tabstop - col % tabstop) <= target {
            fill.push('\t');
            col += tabstop - col % tabstop;
        }
        fill.push_str(&" ".repeat(target - col));
        let Some(text) = self.text() else {
            return;
        };
        let Ok(at) = text.position_to_byte(cursor) else {
            return;
        };
        let from = ByteIdx::new(at.get() - blanks);
        let fill_len = fill.len();
        if self.apply_edits(vec![Edit::new(from..at, fill)]).is_some() {
            self.set_cursor(Position::new(
                cursor.line,
                ByteCol::new(start_col + fill_len),
            ));
            if let Some(session) = self.insert.as_mut() {
                session.typed.push('\t');
            }
        }
    }

    /// `<Tab>` in Replace mode with 'softtabstop' or 'expandtab' (Vim's ins_tab()): the first
    /// of the `spaces` replaces a character and the others are inserted; without
    /// 'expandtab', the blanks typed before the cursor then become tabs where they can.
    fn replace_tab(&mut self, spaces: usize, expandtab: bool) {
        let cursor = self.window.cursor();
        let Some(text) = self.text() else {
            return;
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let Ok(at) = text.position_to_byte(cursor) else {
            return;
        };
        let len = line.len_bytes();
        let col = cursor.col.get();
        let (end, first) = if col < len {
            let next = next_grapheme_boundary(line, col).unwrap_or(len);
            (next, Some(line.byte_slice(col..next).to_string()))
        } else {
            (col, None)
        };
        let fill = " ".repeat(spaces);
        let range = at..ByteIdx::new(at.get() + (end - col));
        if self
            .apply_edits(vec![Edit::new(range, fill.clone())])
            .is_none()
        {
            return;
        }
        self.set_cursor(Position::new(cursor.line, ByteCol::new(col + spaces)));
        if let Some(session) = self.insert.as_mut() {
            session.typed.push_str(&fill);
            session.replaced.push(first);
            session
                .replaced
                .extend(std::iter::repeat_n(None, spaces.saturating_sub(1)));
        }
        if !expandtab {
            self.replace_retab();
        }
        self.set_change_marks_for_insert();
    }

    /// Turns the blanks typed before the cursor in Replace mode into tabs where a tab reaches
    /// no further than the cursor, then keeps the spaces still needed (Vim's ins_tab()).
    /// Characters before the insert point stay. What the deleted blanks replaced goes to the
    /// last tab, and the spaces kept keep what the last blanks replaced, so that `<BS>`
    /// restores the text column by column.
    fn replace_retab(&mut self) {
        let tabstop = self.tabstop();
        let cursor = self.window.cursor();
        let Some(session) = self.insert.as_ref() else {
            return;
        };
        let Some(line) = self.text().and_then(|t| t.line(cursor.line)) else {
            return;
        };
        let line_text = line.to_string();
        let col = cursor.col.get();
        let blank = |i: usize| matches!(line_text.as_bytes().get(i), Some(b' ' | b'\t'));
        let mut ws = col;
        while ws > 0 && blank(ws - 1) {
            ws -= 1;
        }
        if session.start.line == cursor.line {
            ws = ws.max(session.start.col.get());
        }
        // Only typed characters have entries to move.
        ws = ws.max(col.saturating_sub(session.replaced.len()));
        let Some(run) = line_text.get(ws..col).filter(|r| !r.is_empty()) else {
            return;
        };
        let want = display_col_of(line, cursor.col, tabstop).get();
        let mut vcol = display_col_of(line, ByteCol::new(ws), tabstop).get();
        let (mut tabs, mut changed) = (0, false);
        for byte in run.bytes() {
            let width = tabstop - vcol % tabstop;
            if vcol + width > want {
                break;
            }
            changed |= byte != b'\t';
            tabs += 1;
            vcol += width;
        }
        if !changed {
            return;
        }
        let mut kept = 0;
        while vcol < want && run.as_bytes().get(tabs + kept) == Some(&b' ') {
            vcol += 1;
            kept += 1;
        }
        let new_run = format!("{}{}", "\t".repeat(tabs), " ".repeat(kept));
        let deleted = run.len() - tabs - kept;
        let old_run = run.to_string();
        let Some(text) = self.text() else {
            return;
        };
        let Ok(base) = text.line_to_byte(cursor.line) else {
            return;
        };
        let range = ByteIdx::new(base.get() + ws)..ByteIdx::new(base.get() + col);
        if self
            .apply_edits(vec![Edit::new(range, new_run.clone())])
            .is_none()
        {
            return;
        }
        self.set_cursor(Position::new(cursor.line, ByteCol::new(ws + new_run.len())));
        if let Some(session) = self.insert.as_mut() {
            let split = session.replaced.len() - old_run.len();
            let mut entries = session.replaced.split_off(split).into_iter();
            let mut moved: Vec<Option<String>> = entries.by_ref().take(tabs - 1).collect();
            moved.push(entries.by_ref().take(1 + deleted).fold(
                None,
                |all: Option<String>, entry| match (all, entry) {
                    (Some(mut all), Some(entry)) => {
                        all.push_str(&entry);
                        Some(all)
                    }
                    (all, entry) => all.or(entry),
                },
            ));
            moved.extend(entries);
            session.replaced.extend(moved);
            if let Some(kept_typed) = session.typed.strip_suffix(&old_run) {
                let len = kept_typed.len();
                session.typed.truncate(len);
                session.typed.push_str(&new_run);
            }
        }
    }

    /// `<BS>` after a tab, or after a space not typed as one, with 'softtabstop' (Vim's
    /// ins_bs()): deletes blanks back to the previous stop, then inserts spaces up to it. In
    /// Replace mode the deleted characters are restored, and characters before the insert
    /// point are passed over. Returns `false` if this does not apply.
    fn softtab_backspace(&mut self) -> bool {
        let sts = self.softtabstop();
        let cursor = self.window.cursor();
        let col = cursor.col.get();
        let Some(session) = self.insert.as_ref() else {
            return false;
        };
        if sts == 0 || col == 0 {
            return false;
        }
        let tabstop = self.tabstop();
        let Some(text) = self.text() else {
            return false;
        };
        let Some(line) = text.line(cursor.line) else {
            return false;
        };
        let line_text = line.to_string();
        let bytes = line_text.as_bytes();
        match bytes.get(col - 1) {
            Some(b'\t') => {}
            Some(b' ') if !session.inserted_space => {}
            _ => return false,
        }
        let start_vcol = display_col_of(line, cursor.col, tabstop).get();
        // The last column of the character before the cursor, rounded down to a stop.
        let want = (start_vcol - 1) / sts * sts;
        let mut from = col;
        let mut vcol = start_vcol;
        while vcol > want && from > 0 && matches!(bytes.get(from - 1), Some(b' ' | b'\t')) {
            from -= 1;
            vcol = display_col_of(line, ByteCol::new(from), tabstop).get();
        }
        let replace = self.mode == Mode::Replace;
        let restore_from = if replace {
            let mut first = from.max(col.saturating_sub(session.replaced.len()));
            if session.start.line == cursor.line {
                first = first.max(session.start.col.get().min(col));
            }
            first
        } else {
            from
        };
        let kept = line_text.get(from..restore_from).unwrap_or_default();
        let deleted = line_text
            .get(restore_from..col)
            .unwrap_or_default()
            .to_string();
        let entries = if replace {
            session
                .replaced
                .get(session.replaced.len() - (col - restore_from)..)
                .unwrap_or_default()
        } else {
            &[]
        };
        let restored: String = entries.iter().flatten().map(String::as_str).collect();
        let spaces = " ".repeat(want.saturating_sub(vcol));
        let Ok(base) = text.line_to_byte(cursor.line) else {
            return false;
        };
        let range = ByteIdx::new(base.get() + from)..ByteIdx::new(base.get() + col);
        let new_text = format!("{spaces}{kept}{restored}");
        if self.apply_edits(vec![Edit::new(range, new_text)]).is_none() {
            return true;
        }
        self.set_cursor(Position::new(
            cursor.line,
            ByteCol::new(from + spaces.len()),
        ));
        self.pop_typed(&deleted);
        if let Some(session) = self.insert.as_mut() {
            if replace {
                let keep = session.replaced.len() - (col - restore_from);
                session.replaced.truncate(keep);
                session
                    .replaced
                    .extend(std::iter::repeat_n(None, spaces.len()));
            }
            session.typed.push_str(&spaces);
        }
        true
    }

    fn softtabstop(&self) -> usize {
        let sts = self
            .options
            .number(OptionId::SoftTabStop, self.option_context());
        if sts < 0 {
            self.shiftwidth()
        } else {
            usize::try_from(sts).unwrap_or(0)
        }
    }

    /// What 'backspace' allows; `nostop` allows what `start` does.
    fn backspace_allows(&self, item: &str) -> bool {
        self.list_option(OptionId::Backspace).iter().any(|i| {
            i == item
                || (i == "2" || i == "3") && matches!(item, "indent" | "eol" | "start")
                || i == "nostop" && item == "start"
        })
    }

    /// Whether `<C-w>` and `<C-u>` stop once at the start of the insert: unless 'backspace'
    /// holds `nostop` (`:help 'backspace'`).
    fn stops_at_insert_start(&self) -> bool {
        !self
            .list_option(OptionId::Backspace)
            .iter()
            .any(|i| i == "nostop")
    }

    fn insert_backspace(&mut self) {
        let cursor = self.window.cursor();
        let Some(session) = self.insert.clone() else {
            return;
        };
        if self.mode == Mode::Replace {
            self.replace_backspace(&session);
            return;
        }
        let before_start = cursor <= session.start;
        if before_start && !self.backspace_allows("start") {
            self.fail();
            return;
        }
        if cursor.col.get() == 0 {
            if cursor.line.get() == 0 || !self.backspace_allows("eol") {
                self.fail();
                return;
            }
            let Some(text) = self.text() else {
                return;
            };
            let prev = LineIdx::new(cursor.line.get() - 1);
            let prev_len = text.line_len(prev).unwrap_or(0);
            let Ok(at) = text.line_to_byte(cursor.line) else {
                return;
            };
            if self
                .apply_edits(vec![Edit::delete(ByteIdx::new(at.get() - 1)..at)])
                .is_some()
            {
                self.set_cursor(Position::new(prev, ByteCol::new(prev_len)));
                self.pop_typed("\n");
            }
            return;
        }
        let Some(text) = self.text() else {
            return;
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let line_text = line.to_string();
        let in_indent = line_text
            .get(..cursor.col.get())
            .is_some_and(|b| b.chars().all(|c| c == ' ' || c == '\t'));
        if in_indent && !self.backspace_allows("indent") && session.auto_indent == Some(cursor.line)
        {
            self.fail();
            return;
        }
        if self.softtab_backspace() {
            return;
        }
        let Some(text) = self.text() else {
            return;
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let from = prev_grapheme_boundary(line, cursor.col.get()).unwrap_or(0);
        let Ok(base) = text.line_to_byte(cursor.line) else {
            return;
        };
        let range = ByteIdx::new(base.get() + from)..ByteIdx::new(base.get() + cursor.col.get());
        let deleted = line_text
            .get(from..cursor.col.get())
            .unwrap_or("")
            .to_string();
        if self.apply_edits(vec![Edit::delete(range)]).is_some() {
            self.set_cursor(Position::new(cursor.line, ByteCol::new(from)));
            self.pop_typed(&deleted);
        }
    }

    /// `<BS>` in Replace mode restores what the typed character replaced.
    fn replace_backspace(&mut self, session: &InsertSession) {
        let cursor = self.window.cursor();
        if cursor <= session.start {
            // Before the replaced text, `<BS>` only moves the cursor.
            if cursor.col.get() > 0
                && let Some(line) = self.text().and_then(|t| t.line(cursor.line))
            {
                let col = prev_grapheme_boundary(line, cursor.col.get()).unwrap_or(0);
                self.set_cursor(Position::new(cursor.line, ByteCol::new(col)));
            } else {
                self.fail();
            }
            return;
        }
        if self.softtab_backspace() {
            return;
        }
        let restore = self
            .insert
            .as_mut()
            .and_then(|s| s.replaced.pop())
            .unwrap_or(None);
        let Some(text) = self.text() else {
            return;
        };
        if cursor.col.get() == 0 {
            // Undo a line break typed in Replace mode.
            let prev = LineIdx::new(cursor.line.get().saturating_sub(1));
            let prev_len = text.line_len(prev).unwrap_or(0);
            let Ok(at) = text.line_to_byte(cursor.line) else {
                return;
            };
            let range = ByteIdx::new(at.get() - 1)..at;
            if self.apply_edits(vec![Edit::delete(range)]).is_some() {
                self.set_cursor(Position::new(prev, ByteCol::new(prev_len)));
            }
            return;
        }
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let from = prev_grapheme_boundary(line, cursor.col.get()).unwrap_or(0);
        let Ok(base) = text.line_to_byte(cursor.line) else {
            return;
        };
        let range = ByteIdx::new(base.get() + from)..ByteIdx::new(base.get() + cursor.col.get());
        let deleted = line.byte_slice(from..cursor.col.get()).to_string();
        let replacement = restore.unwrap_or_default();
        if self
            .apply_edits(vec![Edit::new(range, replacement)])
            .is_some()
        {
            self.set_cursor(Position::new(cursor.line, ByteCol::new(from)));
            self.pop_typed(&deleted);
        }
    }

    /// Takes `deleted`, the text just deleted before the cursor, off the end of the text
    /// typed in this session: a character may take several bytes, and a grapheme several
    /// characters.
    fn pop_typed(&mut self, deleted: &str) {
        if let Some(session) = self.insert.as_mut() {
            match session.typed.strip_suffix(deleted) {
                Some(kept) => {
                    let len = kept.len();
                    session.typed.truncate(len);
                }
                None => {
                    for _ in deleted.chars() {
                        session.typed.pop();
                    }
                }
            }
        }
    }

    fn insert_delete(&mut self) {
        let cursor = self.window.cursor();
        let Some(text) = self.text() else {
            return;
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let len = line.len_bytes();
        let Ok(at) = text.position_to_byte(cursor) else {
            return;
        };
        if cursor.col.get() >= len {
            if cursor.line >= text.last_line() || !self.backspace_allows("eol") {
                self.fail();
                return;
            }
            self.apply_edits(vec![Edit::delete(at..ByteIdx::new(at.get() + 1))]);
            return;
        }
        let next = next_grapheme_boundary(line, cursor.col.get()).unwrap_or(len);
        self.apply_edits(vec![Edit::delete(
            at..ByteIdx::new(at.get() + next - cursor.col.get()),
        )]);
        self.set_cursor(cursor);
    }

    /// `<C-w>` (`:help i_CTRL-W`): deletes the word before the cursor.
    fn delete_word_before(&mut self) {
        let cursor = self.window.cursor();
        let Some(session) = self.insert.clone() else {
            return;
        };
        if cursor.col.get() == 0 {
            self.insert_backspace();
            return;
        }
        let keywords = self.keywords();
        let Some(text) = self.text() else {
            return;
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let line_text = line.to_string();
        let mut col = cursor.col.get();
        let class_at = |c: usize| {
            let ch = line_text.get(..c).and_then(|s| s.chars().next_back());
            class(ch, false, &keywords)
        };
        while col > 0 && class_at(col) == BLANK {
            col = prev_grapheme_boundary(line, col).unwrap_or(0);
        }
        if col > 0 {
            let cls = class_at(col);
            while col > 0 && class_at(col) == cls {
                col = prev_grapheme_boundary(line, col).unwrap_or(0);
            }
        }
        // Stop at the start of the insert first, unless already there.
        if self.stops_at_insert_start()
            && session.start.line == cursor.line
            && cursor.col > session.start.col
            && col < session.start.col.get()
        {
            col = session.start.col.get();
        } else if cursor <= session.start && !self.backspace_allows("start") {
            self.fail();
            return;
        }
        self.delete_back_to(col);
    }

    /// `<C-u>` (`:help i_CTRL-U`): deletes the text typed before the cursor in the line, or
    /// back to the indent, or the indent.
    fn delete_line_before(&mut self) {
        let cursor = self.window.cursor();
        let Some(session) = self.insert.clone() else {
            return;
        };
        let Some(line) = self.text().and_then(|t| t.line(cursor.line)) else {
            return;
        };
        let indent = first_non_blank(line).get();
        let indent = if line.to_string().trim().is_empty() {
            line.len_bytes()
        } else {
            indent
        };
        let col = if self.stops_at_insert_start()
            && session.start.line == cursor.line
            && cursor.col > session.start.col
        {
            session.start.col.get()
        } else if cursor.col.get() > indent {
            if cursor <= session.start && !self.backspace_allows("start") {
                self.fail();
                return;
            }
            indent
        } else {
            0
        };
        if col == cursor.col.get() {
            if cursor.col.get() == 0 {
                self.insert_backspace();
            }
            return;
        }
        self.delete_back_to(col);
    }

    fn delete_back_to(&mut self, col: usize) {
        let cursor = self.window.cursor();
        let Some(text) = self.text() else {
            return;
        };
        let Ok(base) = text.line_to_byte(cursor.line) else {
            return;
        };
        let deleted = text
            .line(cursor.line)
            .map(|line| line.byte_slice(col..cursor.col.get()).to_string())
            .unwrap_or_default();
        let range = ByteIdx::new(base.get() + col)..ByteIdx::new(base.get() + cursor.col.get());
        if self.apply_edits(vec![Edit::delete(range)]).is_some() {
            self.set_cursor(Position::new(cursor.line, ByteCol::new(col)));
            self.pop_typed(&deleted);
            if let Some(session) = self.insert.as_mut()
                && session.start.line == cursor.line
                && session.start.col.get() > col
            {
                session.start.col = ByteCol::new(col);
            }
        }
    }

    /// `<C-t>` and `<C-d>`: one 'shiftwidth' more or less indent; `0<C-d>` removes it all.
    fn shift_current_line(&mut self, left: bool) {
        let cursor = self.window.cursor();
        let tabstop = self.tabstop();
        let sw = self.shiftwidth();
        let expandtab = self.flag_option(OptionId::ExpandTab);
        let Some(line) = self.text().and_then(|t| t.line(cursor.line)) else {
            return;
        };
        let mut line_text = line.to_string();
        let mut cursor_col = cursor.col.get();
        let mut remove_all = false;
        // `0<C-d>` and `^<C-d>`: the typed character goes, and so does all indent.
        if left
            && cursor_col > 0
            && matches!(line_text.as_bytes().get(cursor_col - 1), Some(b'0' | b'^'))
            && line_text
                .get(..cursor_col - 1)
                .is_some_and(|b| b.chars().all(|c| c == ' ' || c == '\t'))
        {
            line_text.remove(cursor_col - 1);
            cursor_col -= 1;
            remove_all = true;
        }
        let current = indent_of(&line_text, tabstop);
        // `:help i_CTRL-T`: the indent is always rounded to a 'shiftwidth'.
        let sw = sw.max(1);
        let width = if remove_all {
            0
        } else if left {
            current.div_ceil(sw).saturating_sub(1) * sw
        } else {
            (current / sw + 1) * sw
        };
        let old_indent_len = line_text.len() - line_text.trim_start_matches([' ', '\t']).len();
        let new_indent = make_indent(width, expandtab, tabstop);
        let new_line = format!(
            "{new_indent}{}",
            line_text.get(old_indent_len..).unwrap_or("")
        );
        let new_col = if cursor_col >= old_indent_len {
            cursor_col - old_indent_len + new_indent.len()
        } else {
            new_indent.len()
        };
        let Some(text) = self.text() else {
            return;
        };
        let Ok(base) = text.line_to_byte(cursor.line) else {
            return;
        };
        let len = line.len_bytes();
        if self
            .apply_edits(vec![Edit::new(
                base..ByteIdx::new(base.get() + len),
                new_line,
            )])
            .is_some()
        {
            self.set_cursor(Position::new(cursor.line, ByteCol::new(new_col)));
        }
    }

    /// `<C-v>`: the next key is inserted literally, or a character code is read
    /// (`:help i_CTRL-V_digit`).
    fn literal_key(&mut self, key: KeyInput, radix: u32, digits: String, max: usize) {
        match literal_step(key, radix, digits, max) {
            LiteralStep::More { radix, digits, max } => {
                self.set_pending(Pending::Literal { radix, digits, max });
            }
            LiteralStep::Done(text, then) => {
                if !text.is_empty() {
                    self.insert_text(&text);
                }
                if let Some(key) = then {
                    self.insert_key(key);
                }
            }
        }
    }

    /// `<C-r>{register}` and its forms (`:help i_CTRL-R`).
    fn insert_register_key(&mut self, key: KeyInput, how: RegisterInsert) {
        if key.modifiers().ctrl {
            let next = match key.code() {
                Key::Char('r' | 'p') => Some(RegisterInsert::Literal),
                Key::Char('o') => Some(RegisterInsert::Original),
                _ => None,
            };
            if let Some(next) = next {
                self.set_pending(Pending::Register(next));
                return;
            }
        }
        let Some(name) = key.plain_char().and_then(RegisterName::from_char) else {
            return;
        };
        self.insert_register(name, how);
    }

    pub(super) fn insert_register(&mut self, name: RegisterName, how: RegisterInsert) {
        let resume = super::repeat::Resume::InsertRegister(name, how);
        if self.needs_clipboard(name, resume) {
            return;
        }
        let Some(value) = self.registers.get(name) else {
            return;
        };
        if how == RegisterInsert::Original && value.kind() == RegisterKind::Linewise {
            // Above the line, like `P`, with the cursor kept.
            let cursor = self.window.cursor();
            let lines = value.lines().len();
            self.put_value(
                &value,
                1,
                PutStyle {
                    before: true,
                    ..PutStyle::default()
                },
            );
            self.set_cursor(Position::new(
                LineIdx::new(cursor.line.get() + lines),
                cursor.col,
            ));
            return;
        }
        let mut text = value.text();
        if value.kind() != RegisterKind::Charwise && !text.ends_with('\n') {
            text.push('\n');
        }
        match how {
            RegisterInsert::Typed => {
                for c in text.chars() {
                    if c == '\n' {
                        self.insert_newline();
                    } else {
                        self.insert_char(c);
                    }
                }
            }
            RegisterInsert::Literal | RegisterInsert::Original => self.insert_text(&text),
        }
    }

    /// `<C-a>` and `<C-@>`: inserts the text inserted last; `<C-@>` then stops inserting.
    fn insert_last_inserted(&mut self, stop: bool) {
        match self.registers.get(RegisterName::LastInserted) {
            Some(value) => {
                let text = value.text();
                self.insert_text(&text);
            }
            None => self.error("E29: No inserted text yet"),
        }
        if stop {
            self.leave_insert(true);
        }
    }

    /// `<C-e>` and `<C-y>`: inserts the character below or above the cursor.
    fn insert_from_line(&mut self, below: bool) {
        let cursor = self.window.cursor();
        let tabstop = self.tabstop();
        let Some(text) = self.text() else {
            return;
        };
        let other = if below {
            if cursor.line >= text.last_line() {
                self.fail();
                return;
            }
            LineIdx::new(cursor.line.get() + 1)
        } else {
            if cursor.line.get() == 0 {
                self.fail();
                return;
            }
            LineIdx::new(cursor.line.get() - 1)
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let vcol = display_col_of(line, cursor.col, tabstop);
        let Some(other_line) = text.line(other) else {
            return;
        };
        let col = byte_col_at(other_line, vcol, tabstop);
        if display_col_of(other_line, col, tabstop) != vcol || col.get() >= other_line.len_bytes() {
            self.fail();
            return;
        }
        let end = next_grapheme_boundary(other_line, col.get()).unwrap_or(other_line.len_bytes());
        let piece = other_line.byte_slice(col.get()..end).to_string();
        self.insert_text(&piece);
    }

    /// `<C-o>`: runs one Normal-mode command (`:help i_CTRL-O`).
    fn insert_normal_command(&mut self) {
        let cursor = self.window.cursor();
        let len = self
            .text()
            .and_then(|t| t.line_len(cursor.line))
            .unwrap_or(0);
        let at_eol = len > 0 && cursor.col.get() >= len;
        if let Some(session) = self.insert.as_mut() {
            session.eol_before_command = at_eol.then_some(cursor.line);
        }
        self.mode = Mode::InsertNormal;
        self.clamp_cursor();
    }

    /// Fits the Insert-mode session to the current window, whose buffer a command may have
    /// changed (`<C-o>:e other`, `<C-o><C-w>w`, a pick). In another buffer typing goes on,
    /// as in Vim, but what belongs to the old buffer's text (a count, a block, the start of
    /// the insert, autoindent, replaced text) is dropped. A buffer that cannot be changed ends
    /// the session, without touching the text of either buffer, and the editor is in Normal
    /// mode; returns `false` then.
    fn settle_insert_session(&mut self) -> bool {
        let buffer = self.window.buffer();
        let cursor = self.window.cursor();
        if !self.flag_option(OptionId::Modifiable) {
            if let Some(session) = self.insert.take()
                && let Some(record) = self.redo_pending.as_mut()
            {
                record.inserted = session.keys;
            }
            self.mode = Mode::Normal;
            self.after_command();
            self.redraw = true;
            return false;
        }
        if let Some(session) = self.insert.as_mut()
            && session.buffer != buffer
        {
            session.buffer = buffer;
            session.count = 1;
            session.start = cursor;
            session.replaced.clear();
            session.block = None;
            session.completion = None;
            session.auto_indent = None;
            session.eol_before_command = None;
        }
        true
    }

    /// Returns to Insert mode after a `<C-o>` command, unless the command went to a buffer
    /// that cannot be changed (the file tree, help), which ends Insert mode.
    pub(super) fn resume_insert(&mut self) {
        if !self.settle_insert_session() {
            return;
        }
        self.mode = if self.insert.as_ref().is_some_and(|s| s.replace) {
            Mode::Replace
        } else {
            Mode::Insert
        };
        // Vim's edit() on restart: the cursor goes past the end of the line when it is on the
        // last character and either was past the end on this line before the command, or
        // 'curswant' lies beyond it (`<C-o>$`, `<C-o>80|`).
        let cursor = self.window.cursor();
        let at_eol = self
            .insert
            .as_ref()
            .is_some_and(|s| s.eol_before_command == Some(cursor.line));
        let tabstop = self.tabstop();
        if let Some(line) = self.text().and_then(|t| t.line(cursor.line)) {
            let len = line.len_bytes();
            let on_last = cursor.col.get() < len
                && next_grapheme_boundary(line, cursor.col.get()) == Some(len);
            let beyond = self.window.curswant() > display_col_of(line, cursor.col, tabstop);
            if on_last && (at_eol || beyond) {
                self.window
                    .set_cursor_keep_curswant(Position::new(cursor.line, ByteCol::new(len)));
            }
        }
        if let Some(session) = self.insert.as_mut() {
            session.eol_before_command = None;
        }
    }

    /// Cursor keys in Insert mode start a new insert for `.` and a new undo step
    /// (`:help ins-special-special`).
    fn insert_cursor_key(&mut self, key: KeyInput) {
        self.break_insert();
        let cursor = self.window.cursor();
        let Some(text) = self.text() else {
            return;
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let len = line.len_bytes();
        let shift_or_ctrl = key.modifiers().ctrl || key.modifiers().shift;
        match key.code() {
            Key::Left if shift_or_ctrl => {
                self.insert_word_motion(false);
            }
            Key::Right if shift_or_ctrl => {
                self.insert_word_motion(true);
            }
            Key::Left => {
                if cursor.col.get() == 0 {
                    self.fail();
                } else {
                    let col = prev_grapheme_boundary(line, cursor.col.get()).unwrap_or(0);
                    self.set_cursor(Position::new(cursor.line, ByteCol::new(col)));
                }
            }
            Key::Right => {
                if cursor.col.get() >= len {
                    self.fail();
                } else {
                    let col = next_grapheme_boundary(line, cursor.col.get()).unwrap_or(len);
                    self.set_cursor(Position::new(cursor.line, ByteCol::new(col)));
                }
            }
            Key::Home if key.modifiers().ctrl => {
                self.set_cursor(Position::new(LineIdx::ZERO, ByteCol::ZERO));
            }
            Key::End if key.modifiers().ctrl => {
                let last = text.last_line();
                let len = text.line_len(last).unwrap_or(0);
                self.window
                    .set_cursor(Position::new(last, ByteCol::new(len)), END_OF_LINE);
            }
            Key::Home => self.set_cursor(Position::new(cursor.line, ByteCol::ZERO)),
            Key::End => {
                self.window
                    .set_cursor(Position::new(cursor.line, ByteCol::new(len)), END_OF_LINE);
            }
            Key::Up => self.insert_vertical(false),
            Key::Down => self.insert_vertical(true),
            _ => {}
        }
        if let Some(session) = self.insert.as_mut() {
            session.start = self.window.cursor();
        }
    }

    fn insert_word_motion(&mut self, forward: bool) {
        let motion = if forward {
            crate::core::edit::Motion::WordForward { big: false }
        } else {
            crate::core::edit::Motion::WordBackward { big: false }
        };
        if let Some(outcome) = self.resolve_motion(motion, None, None) {
            self.set_cursor(outcome.pos);
        } else {
            self.fail();
        }
    }

    /// Up and down in Insert mode keep the desired column, and may stop past the end of a
    /// line.
    fn insert_vertical(&mut self, down: bool) {
        let cursor = self.window.cursor();
        let tabstop = self.tabstop();
        let Some(text) = self.text() else {
            return;
        };
        let line = if down {
            if cursor.line >= text.last_line() {
                self.fail();
                return;
            }
            LineIdx::new(cursor.line.get() + 1)
        } else {
            if cursor.line.get() == 0 {
                self.fail();
                return;
            }
            LineIdx::new(cursor.line.get() - 1)
        };
        let Some(slice) = text.line(line) else {
            return;
        };
        let want = self.window.curswant();
        let col = byte_col_at(slice, want, tabstop);
        // Past the last character when the desired column lies beyond it.
        let col = if col.get() < slice.len_bytes()
            && display_col_of(slice, col, tabstop).get()
                + str_width(
                    &slice
                        .byte_slice(
                            col.get()
                                ..next_grapheme_boundary(slice, col.get())
                                    .unwrap_or(slice.len_bytes()),
                        )
                        .to_string(),
                    tabstop,
                )
                <= want.get()
        {
            ByteCol::new(slice.len_bytes())
        } else {
            col
        };
        self.window
            .set_cursor_keep_curswant(Position::new(line, col));
    }

    /// Moves the cursor in Insert mode as a cursor key does, for the mouse: a new insert
    /// starts there for `.` and undo.
    pub(super) fn insert_moved_to(&mut self, position: Position, curswant: DisplayCol) {
        self.break_insert();
        self.window.set_cursor(position, curswant);
        if let Some(session) = self.insert.as_mut() {
            session.start = position;
        }
    }

    /// Ends the current insert for `.` and undo, and starts a new one at the cursor.
    fn break_insert(&mut self) {
        self.commit_undo();
        if let Some(session) = self.insert.as_mut() {
            session.keys.clear();
            session.typed.clear();
            session.replaced.clear();
            session.count = 1;
            session.block = None;
        }
        if !self.repeating {
            // `.` now repeats only what is typed after this key, as an `i` command.
            self.redo_pending = Some(super::repeat::RedoRecord::new(NormalCommand::Action {
                action: Action::Insert(InsertEntry::Before),
                count: None,
                register: None,
            }));
        }
    }

    /// Inserts pasted text as one undo step, without automatic indentation.
    pub(super) fn paste_insert(&mut self, text: &str) {
        self.commit_undo();
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let mode = self.mode;
        self.mode = Mode::Insert;
        self.insert_text(&normalized);
        self.mode = mode;
        if let Some(session) = self.insert.as_mut() {
            for c in normalized.chars() {
                session.keys.push(literal_key_for(c));
            }
        }
        self.commit_undo();
        self.scroll_to_cursor();
    }

    // ---------------------------------------------------------------------------------------
    // Leaving Insert mode.
    // ---------------------------------------------------------------------------------------

    /// `<Esc>` (`repeat`) or `<C-c>`: repeats the text for a count, copies it to a block,
    /// and returns to Normal mode.
    pub(super) fn leave_insert(&mut self, repeat: bool) {
        let Some(session) = self.insert.take() else {
            self.mode = Mode::Normal;
            return;
        };
        if repeat && session.count > 1 && !session.typed.is_empty() {
            self.repeat_insert(&session);
        }
        let return_to = if repeat && let Some(block) = session.block {
            self.finish_block_insert(block);
            block.return_to.map(|vcol| (block.first, vcol))
        } else {
            None
        };
        // A line holding only autoindent loses it.
        let cursor = self.window.cursor();
        if session.auto_indent == Some(cursor.line)
            && let Some(line) = self.text().and_then(|t| t.line(cursor.line))
            && line.to_string().trim().is_empty()
            && line.len_bytes() > 0
            && let Some(base) = self.text().and_then(|t| t.line_to_byte(cursor.line).ok())
        {
            let len = line.len_bytes();
            if self
                .apply_edits(vec![Edit::delete(base..ByteIdx::new(base.get() + len))])
                .is_some()
            {
                self.set_cursor(Position::new(cursor.line, ByteCol::ZERO));
            }
        }
        let cursor = self.window.cursor();
        if let Some(buf) = self.buffers.get_mut(self.window.buffer()) {
            buf.marks_mut().last_insert = Some(cursor);
        }
        if !session.typed.is_empty() || !self.repeating {
            let sensitive = self.in_skip_listed_buffer();
            self.registers.set_last_inserted(&session.typed, sensitive);
        }
        if let Some(record) = self.redo_pending.as_mut() {
            record.inserted = session.keys.clone();
        }
        self.mode = Mode::Normal;
        // The cursor moves back onto the last character typed.
        if cursor.col.get() > 0
            && let Some(line) = self.text().and_then(|t| t.line(cursor.line))
        {
            let col = prev_grapheme_boundary(line, cursor.col.get()).unwrap_or(0);
            self.set_cursor(Position::new(cursor.line, ByteCol::new(col)));
        }
        if let Some((line, vcol)) = return_to
            && let Some(slice) = self.text().and_then(|t| t.line(line))
        {
            let col = byte_col_at(slice, DisplayCol::new(vcol), self.tabstop());
            self.set_cursor(Position::new(line, col));
        }
        self.after_command();
    }

    /// Inserts the text typed `count - 1` more times, as one change: Vim types it again for
    /// each repetition, which gives the same text.
    fn repeat_insert(&mut self, session: &InsertSession) {
        let repeats = session.count.saturating_sub(1);
        let typed = session.typed.as_str();
        if repeats == 0 || typed.is_empty() {
            return;
        }
        let opens = matches!(
            session.entry,
            InsertEntry::OpenBelow | InsertEntry::OpenAbove
        );
        if !opens {
            if self.check_repeated_size(typed.len(), repeats) {
                self.insert_text(&typed.repeat(repeats));
            }
            return;
        }
        // Each repetition opens a line below the last one, indented like it with 'autoindent'
        // (Vim's open_line()), and inserts the typed text after the indent.
        if !self.check_repeated_size(typed.len() + 1, repeats) {
            return;
        }
        let cursor = self.window.cursor();
        let ai = self.flag_option(OptionId::AutoIndent);
        let Some(text) = self.text() else {
            return;
        };
        let line_len = text.line_len(cursor.line).unwrap_or(0);
        let Ok(at) = text.position_to_byte(Position::new(cursor.line, ByteCol::new(line_len)))
        else {
            return;
        };
        let mut last_line = text
            .line(cursor.line)
            .map(|l| l.to_string())
            .unwrap_or_default();
        let tail = typed.rsplit('\n').next().unwrap_or(typed);
        let mut inserted = String::new();
        for _ in 0..repeats {
            let indent = if ai {
                let blanks = last_line.len() - last_line.trim_start_matches([' ', '\t']).len();
                last_line.get(..blanks).unwrap_or("").to_string()
            } else {
                String::new()
            };
            inserted.push('\n');
            inserted.push_str(&indent);
            inserted.push_str(typed);
            last_line = if typed.contains('\n') {
                tail.to_string()
            } else {
                format!("{indent}{typed}")
            };
            // Typed blanks make each indent longer than the last.
            if inserted.len() > super::MAX_REPEATED_BYTES {
                self.text_too_long();
                return;
            }
        }
        let lines = inserted.matches('\n').count();
        if self.apply_edits(vec![Edit::insert(at, inserted)]).is_some() {
            let line = LineIdx::new(cursor.line.get() + lines);
            self.set_cursor(Position::new(line, ByteCol::new(last_line.len())));
        }
    }

    /// Copies the text typed on the first line of a block insert to the other lines.
    fn finish_block_insert(&mut self, block: BlockInsert) {
        let tabstop = self.tabstop();
        let Some(text) = self.text() else {
            return;
        };
        let Some(first) = text.line(block.first) else {
            return;
        };
        let cursor = self.window.cursor();
        if cursor.line != block.first {
            return;
        }
        let added = first.len_bytes().saturating_sub(block.line_len);
        let start = block.col.get();
        let Some(inserted) = first
            .to_string()
            .get(start..start + added)
            .map(str::to_string)
        else {
            return;
        };
        if inserted.is_empty() || inserted.contains('\n') {
            return;
        }
        let mut edits = Vec::new();
        for l in block.first.get() + 1..=block.last.get() {
            let line = LineIdx::new(l);
            let Some(slice) = text.line(line) else {
                continue;
            };
            let Ok(base) = text.line_to_byte(line) else {
                continue;
            };
            match block.vcol {
                None => {
                    let len = slice.len_bytes();
                    edits.push(Edit::insert(
                        ByteIdx::new(base.get() + len),
                        inserted.clone(),
                    ));
                }
                Some(vcol) => {
                    let width = crate::core::text::line_width(slice, tabstop);
                    if !block.append && width < vcol {
                        // `I` skips lines that end before the block.
                        continue;
                    }
                    let point = insert_point(slice, vcol, tabstop);
                    let replacement = format!("{}{inserted}{}", point.before, point.after);
                    edits.push(Edit::new(
                        ByteIdx::new(base.get() + point.range.start)
                            ..ByteIdx::new(base.get() + point.range.end),
                        replacement,
                    ));
                }
            }
        }
        if !edits.is_empty() {
            self.apply_edits(edits);
        }
    }

    // ---------------------------------------------------------------------------------------
    // Keyword completion.
    // ---------------------------------------------------------------------------------------

    /// Handles a key while completion may be active. Returns `true` if the key was used.
    fn completion_key(&mut self, key: KeyInput) -> bool {
        let ctrl = key.modifiers().ctrl;
        let next = match key.code() {
            Key::Char('n') if ctrl => Some(true),
            Key::Char('p') if ctrl => Some(false),
            _ => None,
        };
        let active = self.insert.as_ref().is_some_and(|s| s.completion.is_some());
        if let Some(forward) = next {
            self.record_insert_key(key);
            if active {
                self.cycle_completion(forward);
            } else {
                self.start_completion(forward);
            }
            return true;
        }
        if !active {
            return false;
        }
        match key.code() {
            Key::Char('e') if ctrl => {
                self.record_insert_key(key);
                self.set_completion(None);
                self.end_completion();
                true
            }
            Key::Char('y') if ctrl => {
                self.record_insert_key(key);
                self.end_completion();
                true
            }
            _ if self.lsp_filtering() => self.lsp_filter_key(key),
            _ => {
                self.end_completion();
                false
            }
        }
    }

    /// A key typed while a server's popup shows with no match selected
    /// (`:help popupmenu-keys`): a printable character other than a blank is inserted and
    /// narrows the matches, and `<BS>` deletes one and widens them; any other key ends
    /// completion and is handled as usual. Returns `true` if the key was used.
    fn lsp_filter_key(&mut self, key: KeyInput) -> bool {
        let m = key.modifiers();
        let plain = !m.ctrl && !m.alt && !m.super_key;
        match key.code() {
            Key::Char(c) if plain && !c.is_whitespace() => {
                self.record_insert_key(key);
                self.insert_char(c);
                if !self.lsp_refilter() {
                    self.lsp_maybe_trigger(c);
                }
                true
            }
            Key::Backspace => {
                self.record_insert_key(key);
                self.insert_backspace();
                self.lsp_refilter();
                true
            }
            Key::Char('h') if m.ctrl => {
                self.record_insert_key(key);
                self.insert_backspace();
                self.lsp_refilter();
                true
            }
            _ => {
                self.end_completion();
                false
            }
        }
    }

    /// Moves the Insert session's positions after `change`, made elsewhere in its buffer.
    pub(super) fn map_insert_session(&mut self, change: &ChangeSet) {
        let Some(session) = self.insert.as_mut() else {
            return;
        };
        session.start = change.map_position(session.start, Bias::Left);
        if let Some(line) = session.auto_indent {
            let moved = change.map_position(Position::new(line, ByteCol::new(0)), Bias::Left);
            session.auto_indent = Some(moved.line);
        }
    }

    fn start_completion(&mut self, forward: bool) {
        let cursor = self.window.cursor();
        let keywords = self.keywords();
        let Some(text) = self.text() else {
            return;
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let line_text = line.to_string();
        let before = line_text.get(..cursor.col.get()).unwrap_or("");
        let start = before
            .char_indices()
            .rev()
            .take_while(|&(_, c)| keywords.contains(c))
            .last()
            .map_or(before.len(), |(i, _)| i);
        let prefix = before.get(start..).unwrap_or("").to_string();
        let mut matches = collect_completions(text, cursor, &prefix, forward, &keywords);
        if matches.is_empty() {
            self.error("-- Keyword completion (^N^P) Pattern not found");
            return;
        }
        if !forward {
            matches.reverse();
        }
        let first = if forward { 0 } else { matches.len() - 1 };
        if let Some(session) = self.insert.as_mut() {
            session.completion = Some(Completion {
                start: ByteCol::new(start),
                original: prefix,
                labels: matches.clone(),
                matches,
                selected: None,
                backward: !forward,
                lsp: None,
            });
        }
        self.set_completion(Some(first));
    }

    fn cycle_completion(&mut self, forward: bool) {
        let Some(completion) = self.insert.as_ref().and_then(|s| s.completion.as_ref()) else {
            return;
        };
        let n = completion.matches.len();
        // The original text sits between the last match and the first.
        let next = match (completion.selected, forward) {
            (None, true) => Some(0),
            (None, false) => n.checked_sub(1),
            (Some(i), true) => (i + 1 < n).then_some(i + 1),
            (Some(i), false) => i.checked_sub(1),
        };
        self.set_completion(next);
    }

    /// Replaces the completed word with the selected match, or the original text.
    pub(super) fn set_completion(&mut self, selected: Option<usize>) {
        let cursor = self.window.cursor();
        let Some(completion) = self.insert.as_mut().and_then(|s| s.completion.as_mut()) else {
            return;
        };
        completion.selected = selected;
        let word = selected
            .and_then(|i| completion.matches.get(i))
            .unwrap_or(&completion.original)
            .clone();
        let start = completion.start;
        let total = completion.matches.len();
        let backward = completion.backward;
        let from_server = completion.lsp.is_some();
        let Some(text) = self.text() else {
            return;
        };
        let Ok(base) = text.line_to_byte(cursor.line) else {
            return;
        };
        let range =
            ByteIdx::new(base.get() + start.get())..ByteIdx::new(base.get() + cursor.col.get());
        let word_len = word.len();
        if self.apply_edits(vec![Edit::new(range, word)]).is_some() {
            self.set_cursor(Position::new(
                cursor.line,
                ByteCol::new(start.get() + word_len),
            ));
        }
        if from_server {
            self.lsp_completion_selected(selected);
            return;
        }
        match selected {
            // Matches are numbered in the order they were found.
            Some(i) => {
                let number = if backward { total - i } else { i + 1 };
                self.info(format!("match {number} of {total}"));
            }
            None => self.info("Back at original"),
        }
    }

    fn end_completion(&mut self) {
        let cursor = self.window.cursor();
        let Some(session) = self.insert.as_mut() else {
            return;
        };
        let Some(completion) = session.completion.take() else {
            return;
        };
        self.popup = None;
        let accepted = completion
            .lsp
            .as_ref()
            .zip(completion.selected)
            .and_then(|(lsp, selected)| lsp.accepted(selected));
        // `.` repeats the completed word as typed text.
        let typed_len = completion.original.chars().count();
        let line = self
            .text()
            .and_then(|t| t.line(cursor.line))
            .map(|l| l.to_string());
        let word = line
            .as_deref()
            .and_then(|l| l.get(completion.start.get()..cursor.col.get()))
            .unwrap_or("")
            .to_string();
        if let Some(session) = self.insert.as_mut() {
            // Drop the completion keys recorded and replay the word instead.
            while session.keys.last().is_some_and(|k| {
                k.modifiers().ctrl
                    && matches!(k.code(), Key::Char('n' | 'p' | 'e' | 'y' | 'x' | 'f' | 'o'))
            }) {
                session.keys.pop();
            }
            for _ in 0..typed_len {
                session.keys.push(KeyInput::key(Key::Backspace));
            }
            session.keys.extend(word.chars().map(literal_key_for));
            for _ in 0..typed_len {
                session.typed.pop();
            }
            session.typed.push_str(&word);
        }
        self.redraw = true;
        if let Some(accepted) = accepted {
            self.lsp_accept(accepted);
        }
    }

    /// `<C-x><C-f>` (`:help i_CTRL-X_CTRL-F`): completes the file name before the cursor,
    /// relative to the current directory, once the file service has listed its directory.
    fn start_file_completion(&mut self) {
        let cursor = self.window.cursor();
        let Some(buf) = self.current_buffer() else {
            return;
        };
        let (buffer, revision) = (buf.id(), buf.revision());
        let Some(line) = buf.text().line(cursor.line).map(|l| l.to_string()) else {
            return;
        };
        let before = line.get(..cursor.col.get()).unwrap_or("");
        let start = before
            .char_indices()
            .rev()
            .take_while(|&(_, c)| is_file_name_char(c))
            .last()
            .map_or(before.len(), |(i, _)| i);
        let original = before.get(start..).unwrap_or("").to_string();
        let query = FileQuery::new(&original, false);
        let dir = if query.dir.is_empty() {
            "."
        } else {
            query.dir.as_str()
        };
        let Ok(location) = self.locate(dir) else {
            self.error(FILE_COMPLETION_FAILED);
            return;
        };
        let wait = FileCompletionWait {
            buffer,
            revision,
            cursor,
            start: ByteCol::new(start),
            original,
            query,
        };
        self.request_listing(location, ListingTarget::Insert(wait));
    }

    /// The listing for `<C-x><C-f>` arrived: its matches replace the file name, if the
    /// buffer and the cursor did not change since it was asked for.
    pub(super) fn file_completion_listed(
        &mut self,
        wait: FileCompletionWait,
        entries: Option<Vec<ListedEntry>>,
    ) {
        let unchanged = self.mode.is_insert()
            && self.insert.as_ref().is_some_and(|s| s.completion.is_none())
            && self.window.buffer() == wait.buffer
            && self.window.cursor() == wait.cursor
            && self.current_buffer().map(|b| b.revision()) == Some(wait.revision);
        if !unchanged {
            return;
        }
        let names = entries.map(|e| wait.query.matches(&e)).unwrap_or_default();
        if names.is_empty() {
            self.error(FILE_COMPLETION_FAILED);
            return;
        }
        let matches: Vec<String> = names
            .iter()
            .map(|name| format!("{}{name}", wait.query.dir))
            .collect();
        if let Some(session) = self.insert.as_mut() {
            session.completion = Some(Completion {
                start: wait.start,
                original: wait.original,
                labels: matches.clone(),
                matches,
                selected: None,
                backward: false,
                lsp: None,
            });
        }
        self.set_completion(Some(0));
        self.redraw = true;
    }
}

/// Collects keywords that start with `prefix`, nearest first in the search direction, without
/// duplicates and without the word being completed.
fn collect_completions(
    text: &crate::core::text::Text,
    cursor: Position,
    prefix: &str,
    forward: bool,
    keywords: &crate::core::edit::word::Keywords,
) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut matches = Vec::new();
    let lines = text.len_lines();
    let start = cursor.line.get();
    for step in 0..=lines {
        let l = if forward {
            (start + step) % lines.max(1)
        } else {
            (start + lines - step % lines.max(1)) % lines.max(1)
        };
        let Some(line) = text.line(LineIdx::new(l)).map(|s| s.to_string()) else {
            continue;
        };
        let mut words: Vec<(usize, &str)> = Vec::new();
        let mut word_start = None;
        for (i, c) in line.char_indices() {
            if keywords.contains(c) {
                word_start.get_or_insert(i);
            } else if let Some(s) = word_start.take() {
                words.push((s, line.get(s..i).unwrap_or("")));
            }
        }
        if let Some(s) = word_start {
            words.push((s, line.get(s..).unwrap_or("")));
        }
        if !forward {
            words.reverse();
        }
        for (pos, word) in words {
            let is_current = l == start && pos + prefix.len() == cursor.col.get();
            if step == 0 && forward && pos < cursor.col.get() {
                continue;
            }
            if step == 0 && !forward && pos >= cursor.col.get() {
                continue;
            }
            if is_current || !word.starts_with(prefix) || word == prefix {
                continue;
            }
            if seen.insert(word.to_string()) {
                matches.push(word.to_string());
                if matches.len() >= MAX_COMPLETIONS {
                    return matches;
                }
            }
        }
    }
    matches
}

/// What a key typed after `<C-v>` does, in Insert mode and on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LiteralStep {
    /// More digits of a character code may follow.
    More {
        radix: u32,
        digits: String,
        max: usize,
    },
    /// The text to insert, and then a key to handle as a key of its own: the non-digit that
    /// ended a code.
    Done(String, Option<KeyInput>),
}

/// Takes the key after `<C-v>` (`radix` 0) or a key after some digits of a code
/// (`:help i_CTRL-V_digit`): up to three decimal digits up to 255, `x` and two hex digits,
/// `u` and four, `U` and eight, or `o` and three octal digits; any other key goes in
/// literally.
pub(super) fn literal_step(
    key: KeyInput,
    radix: u32,
    mut digits: String,
    max: usize,
) -> LiteralStep {
    if radix == 0 {
        let (radix, max) = match key.plain_char() {
            Some('x' | 'X') => (16, 2),
            Some('u') => (16, 4),
            Some('U') => (16, 8),
            Some('o' | 'O') => (8, 3),
            Some(c) if c.is_ascii_digit() => {
                return LiteralStep::More {
                    radix: 10,
                    digits: c.to_string(),
                    max: 3,
                };
            }
            _ => return LiteralStep::Done(literal_text(key), None),
        };
        return LiteralStep::More {
            radix,
            digits: String::new(),
            max,
        };
    }
    let digit = key.plain_char().filter(|c| c.is_digit(radix));
    if let Some(d) = digit {
        digits.push(d);
        let value = u32::from_str_radix(&digits, radix).unwrap_or(0);
        let full = digits.len() >= max || (radix == 10 && value * 10 > 255);
        if !full {
            return LiteralStep::More { radix, digits, max };
        }
        let text = char::from_u32(value).map(String::from).unwrap_or_default();
        return LiteralStep::Done(text, None);
    }
    // A non-digit ends the code; it is then handled as a key of its own.
    let mut text = String::new();
    if !digits.is_empty()
        && let Some(c) = u32::from_str_radix(&digits, radix)
            .ok()
            .and_then(char::from_u32)
    {
        text.push(c);
    }
    if digits.is_empty() && radix != 10 {
        // `<C-v>x` with no digits inserts the letter.
        text.push_str(match (radix, max) {
            (16, 2) => "x",
            (16, 4) => "u",
            (16, 8) => "U",
            _ => "o",
        });
    }
    LiteralStep::Done(text, Some(key))
}

/// The text a key stands for when it is inserted literally (`:help i_CTRL-V`).
pub(super) fn literal_text(key: KeyInput) -> String {
    let ctrl = key.modifiers().ctrl;
    match key.code() {
        Key::Char(c) if ctrl => {
            let upper = c.to_ascii_uppercase();
            match upper {
                '@'..='_' => char::from(u8::try_from(upper).unwrap_or(b'@') - b'@').to_string(),
                '?' => "\x7f".to_string(),
                _ => c.to_string(),
            }
        }
        Key::Char(c) => c.to_string(),
        Key::Enter => "\r".to_string(),
        Key::Tab => "\t".to_string(),
        Key::Esc => "\x1b".to_string(),
        Key::Backspace => "\x08".to_string(),
        Key::Delete => "\x7f".to_string(),
        _ => crate::core::keymap::format_keys(&[key]),
    }
}

/// The key that inserts `c` literally when replayed.
fn literal_key_for(c: char) -> KeyInput {
    match c {
        '\n' => KeyInput::key(Key::Enter),
        '\t' => KeyInput::key(Key::Tab),
        c => KeyInput::char(c),
    }
}

/// Returns `true` for the keys that `<C-x>` gives a meaning (Vim's `vim_is_ctrl_x_key()` for
/// `CTRL_X_NOT_DEFINED_YET`).
fn is_ctrl_x_key(key: KeyInput) -> bool {
    let key = key.simplified();
    if key == KeyInput::key(Key::Tab) || key == KeyInput::char('s') {
        return true;
    }
    key.modifiers() == crate::core::keymap::Modifiers::CTRL
        && matches!(key.code(), Key::Char(c) if "xyelf]idpntvquoskz".contains(c))
}

#[cfg(test)]
mod completion_tests {
    use super::*;
    use crate::core::edit::word::Keywords;
    use crate::core::text::Text;

    #[test]
    fn completion_collects_nearest_words_first() {
        let text = Text::from("alpha beta\nal\nalbum alpha alps");
        let keywords = Keywords::default();
        let cursor = Position::new(LineIdx::new(1), ByteCol::new(2));
        let forward = collect_completions(&text, cursor, "al", true, &keywords);
        assert_eq!(forward, ["album", "alpha", "alps"]);
        let backward = collect_completions(&text, cursor, "al", false, &keywords);
        assert_eq!(backward, ["alpha", "alps", "album"]);
    }

    #[test]
    fn literal_text_of_control_keys() {
        assert_eq!(literal_text(KeyInput::ctrl('a')), "\x01");
        assert_eq!(literal_text(KeyInput::key(Key::Esc)), "\x1b");
        assert_eq!(literal_text(KeyInput::key(Key::Up)), "<Up>");
    }
}
