//! Editing the command line (`:help cmdline-editing`): the cursor and the editing keys,
//! inserting registers and literal characters, and recalling lines from the histories
//! (`:help cmdline-history`). Completion is in `cmdcomplete`.

use unicode_segmentation::UnicodeSegmentation;

use crate::core::edit::Mode;
use crate::core::edit::word::class;
use crate::core::keymap::{Key, KeyInput};
use crate::core::registers::{RegisterKind, RegisterName};

use super::cmdhistory::{HistoryKind, convert_separator};
use super::insert::{LiteralStep, literal_step};
use super::{Editor, MAX_COMMAND_LINE};

/// The state of the command line being typed, besides its text.
#[derive(Debug, Clone, Default)]
pub(super) struct CmdlineState {
    /// The cursor: a byte offset into the command line, on a grapheme boundary.
    pub(super) cursor: usize,
    /// A key that waits for the next one.
    pending: CmdPending,
    /// The history entry shown, while one is (Vim's `hiscnt`).
    browse: Option<usize>,
    /// The text before the cursor when browsing started, which `<Up>` and `<Down>` look for
    /// (Vim's `lookfor`).
    lookfor: Option<String>,
    /// Completion in progress.
    pub(super) completion: Option<super::cmdcomplete::CmdCompletion>,
    /// Counts changes of the text, so that a file listing that arrives after the text
    /// changed is dropped.
    pub(super) generation: u64,
    /// A key was typed (not run from a macro, a mapping, or `:normal`): a `:` line goes into
    /// the history (Vim's `some_key_typed`).
    typed: bool,
}

impl CmdlineState {
    /// Stops browsing the history, whose entries changed, so that the next `<Up>` starts
    /// from the newest entry again.
    pub(super) fn stop_browsing(&mut self) {
        self.browse = None;
        self.lookfor = None;
    }
}

/// A key that waits for the next one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum CmdPending {
    #[default]
    None,
    /// `<C-r>`; `literal` after `<C-r><C-r>`, `<C-r><C-o>`, or `<C-r><C-p>`.
    Register { literal: bool },
    /// `<C-v>`, collecting the digits of a character code.
    Literal {
        radix: u32,
        digits: String,
        max: usize,
    },
}

impl Editor {
    /// Starts editing a command line whose text is already set, with the cursor at its end.
    pub(super) fn begin_command_line(&mut self) {
        let generation = self.cmdline.generation.wrapping_add(1);
        self.cmdline = CmdlineState {
            cursor: self.command_line.len(),
            generation,
            ..CmdlineState::default()
        };
        self.listing_wait = None;
    }

    /// Returns `true` unless a key waits for the next one (`<C-r>`, `<C-v>`), whose key is
    /// never mapped.
    pub(super) fn command_line_maps_keys(&self) -> bool {
        self.cmdline.pending == CmdPending::None
    }

    /// Returns where the cursor is on the command line, as a byte offset.
    #[must_use]
    pub fn command_line_cursor(&self) -> usize {
        self.cmdline.cursor.min(self.command_line.len())
    }

    /// The history the command line being typed belongs to.
    fn command_line_history(&self) -> HistoryKind {
        if self.search.prompt.is_some() {
            HistoryKind::Search
        } else {
            HistoryKind::Command
        }
    }

    /// Handles one key in Command-line mode.
    pub(super) fn command_line_key(&mut self, key: KeyInput) {
        if self.key_typed {
            self.cmdline.typed = true;
        }
        let generation = self.cmdline.generation;
        self.command_line_key_inner(key);
        if self.mode == Mode::CommandLine
            && self.search.prompt.is_some()
            && self.cmdline.generation != generation
        {
            self.update_search_preview();
        }
    }

    fn command_line_key_inner(&mut self, key: KeyInput) {
        match std::mem::take(&mut self.cmdline.pending) {
            CmdPending::None => {}
            CmdPending::Register { literal } => {
                self.command_line_register_key(key, literal);
                return;
            }
            CmdPending::Literal { radix, digits, max } => {
                match literal_step(key, radix, digits, max) {
                    LiteralStep::More { radix, digits, max } => {
                        self.cmdline.pending = CmdPending::Literal { radix, digits, max };
                    }
                    LiteralStep::Done(text, then) => {
                        if !text.is_empty() {
                            self.insert_command_text(&text);
                        }
                        if let Some(key) = then {
                            self.command_line_key_inner(key);
                        }
                    }
                }
                return;
            }
        }
        if self.command_completion_key(key) {
            return;
        }
        let keep_lookfor = matches!(
            key.code(),
            Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Left | Key::Right
        ) || (key.modifiers().ctrl
            && matches!(key.code(), Key::Char('n' | 'p')));
        if !keep_lookfor {
            self.cmdline.lookfor = None;
        }
        let ctrl = key.modifiers().ctrl;
        let shift = key.modifiers().shift;
        let plain = !ctrl && !shift && !key.modifiers().alt && !key.modifiers().super_key;
        match key.code() {
            // An `<Esc>` that was not typed (from a macro or a mapping) runs the command line
            // (`:help c_<Esc>`).
            Key::Esc if plain && !self.key_typed => self.finish_command_line(true),
            Key::Esc if plain => self.finish_command_line(false),
            Key::Char('[') if ctrl => self.finish_command_line(!self.key_typed),
            Key::Char('c') if ctrl => self.finish_command_line(false),
            Key::Enter => self.finish_command_line(true),
            Key::Char('j' | 'm') if ctrl => self.finish_command_line(true),
            Key::Backspace | Key::Delete => self.command_line_erase(key.code() == Key::Delete),
            Key::Char('h') if ctrl => self.command_line_erase(false),
            Key::Char('w') if ctrl => self.command_line_erase_word(),
            Key::Char('u') if ctrl => {
                let cursor = self.command_line_cursor();
                self.replace_command_text(0, cursor, "");
            }
            Key::Char('b') if ctrl => self.cmdline.cursor = 0,
            Key::Char('e') if ctrl => self.cmdline.cursor = self.command_line.len(),
            Key::Home => self.cmdline.cursor = 0,
            Key::End => self.cmdline.cursor = self.command_line.len(),
            Key::Left if shift || ctrl => self.command_line_word_left(),
            Key::Right if shift || ctrl => self.command_line_word_right(),
            Key::Left => self.cmdline.cursor = self.command_line_prev(self.command_line_cursor()),
            Key::Right => self.cmdline.cursor = self.command_line_next(self.command_line_cursor()),
            Key::Up if shift => self.browse_history(true, false),
            Key::Down if shift => self.browse_history(false, false),
            Key::Up => self.browse_history(true, true),
            Key::Down => self.browse_history(false, true),
            Key::PageUp => self.browse_history(true, false),
            Key::PageDown => self.browse_history(false, false),
            Key::Char('p') if ctrl => self.browse_history(true, false),
            Key::Char('n') if ctrl => self.browse_history(false, false),
            Key::Char('v' | 'q') if ctrl => {
                self.cmdline.pending = CmdPending::Literal {
                    radix: 0,
                    digits: String::new(),
                    max: 0,
                };
            }
            Key::Char('r') if ctrl => {
                self.cmdline.pending = CmdPending::Register { literal: false };
            }
            // Alt and Super combinations have no meaning here (there are no mappings yet)
            // and type nothing, rather than inserting the plain character.
            Key::Char(_) if key.modifiers().alt || key.modifiers().super_key => {}
            // Other control characters go in as they are (Vim's getcmdline()).
            Key::Char(_) | Key::Tab => {
                let text = super::insert::literal_text(key);
                self.insert_command_text(&text);
            }
            _ => {}
        }
    }

    /// Ends the command line: runs it, or abandons it. Either way a line that is not empty
    /// goes into its history, a `:` line only if a key of it was typed (Vim's getcmdline()).
    fn finish_command_line(&mut self, run: bool) {
        self.cmdline.completion = None;
        if self.input.is_some() {
            self.finish_input(run);
            return;
        }
        let kind = self.command_line_history();
        if !self.command_line.is_empty() && (self.cmdline.typed || kind == HistoryKind::Search) {
            let line = self.command_line.clone();
            let separator = (kind == HistoryKind::Search).then(|| self.command_line_prompt());
            self.add_history(kind, &line, separator);
        }
        if self.search.prompt.is_some() {
            self.close_search_prompt(run);
        } else if run {
            self.run_command_line();
        } else {
            self.leave_command_line();
        }
    }

    // ---------------------------------------------------------------------------------------
    // Changing the text.
    // ---------------------------------------------------------------------------------------

    /// Puts `text` in place of bytes `start..end` of the command line and the cursor after
    /// it. A change that would make the command line longer than [`MAX_COMMAND_LINE`] is
    /// refused whole, so that a cut-off command is never run.
    pub(super) fn replace_command_text(&mut self, start: usize, end: usize, text: &str) -> bool {
        let len = self.command_line.len();
        let end = end.min(len);
        let start = start.min(end);
        if !self.command_line.is_char_boundary(start) || !self.command_line.is_char_boundary(end) {
            return false;
        }
        if len - (end - start) + text.len() > MAX_COMMAND_LINE {
            return false;
        }
        self.command_line.replace_range(start..end, text);
        self.cmdline.cursor = start + text.len();
        self.cmdline.generation = self.cmdline.generation.wrapping_add(1);
        self.redraw = true;
        true
    }

    /// Inserts `text` at the cursor.
    pub(super) fn insert_command_text(&mut self, text: &str) {
        let cursor = self.command_line_cursor();
        self.replace_command_text(cursor, cursor, text);
    }

    /// The grapheme boundary before `at`.
    fn command_line_prev(&self, at: usize) -> usize {
        self.command_line
            .get(..at)
            .and_then(|s| s.graphemes(true).next_back())
            .map_or(0, |g| at - g.len())
    }

    /// The grapheme boundary after `at`.
    fn command_line_next(&self, at: usize) -> usize {
        self.command_line
            .get(at..)
            .and_then(|s| s.graphemes(true).next())
            .map_or(at, |g| at + g.len())
    }

    /// `<BS>`, `<C-h>`, and `<Del>` (`:help c_<BS>`, `:help c_<Del>`): delete the character
    /// before the cursor, or for `<Del>` the one under it (before it at the end of the line).
    /// On an empty line they abandon it.
    fn command_line_erase(&mut self, delete: bool) {
        if self.command_line.is_empty() {
            self.finish_command_line(false);
            return;
        }
        let cursor = self.command_line_cursor();
        let (start, end) = if delete && cursor < self.command_line.len() {
            (cursor, self.command_line_next(cursor))
        } else {
            (self.command_line_prev(cursor), cursor)
        };
        if start < end {
            self.replace_command_text(start, end, "");
        }
    }

    /// `<C-w>` (`:help c_CTRL-W`): deletes the word before the cursor, and the blanks after
    /// it, as Vim's `cmdline_erase_chars()` does.
    fn command_line_erase_word(&mut self) {
        let cursor = self.command_line_cursor();
        let keywords = self.keywords();
        let before = self.command_line.get(..cursor).unwrap_or("");
        let mut chars = before.char_indices().rev().peekable();
        // Vim starts on the character before the cursor and backs over white space, stopping
        // at the first character of the line.
        let mut start = cursor;
        while let Some(&(i, c)) = chars.peek() {
            start = i;
            // Vim's vim_isspace(): a space or `\t` to `\r`.
            if i == 0 || !matches!(c, ' ' | '\t'..='\r') {
                break;
            }
            chars.next();
        }
        if let Some((i, c)) = chars.next() {
            let kind = class(Some(c), false, &keywords);
            start = i;
            for (j, d) in chars {
                if class(Some(d), false, &keywords) != kind {
                    break;
                }
                start = j;
            }
        }
        self.replace_command_text(start, cursor, "");
    }

    /// `<S-Left>` and `<C-Left>` (`:help c_<S-Left>`): one character left, then on to just
    /// after a space.
    fn command_line_word_left(&mut self) {
        let mut at = self.command_line_cursor();
        loop {
            if at == 0 {
                break;
            }
            at = self.command_line_prev(at);
            if at == 0
                || self
                    .command_line
                    .get(..at)
                    .is_some_and(|s| s.ends_with(' '))
            {
                break;
            }
        }
        self.cmdline.cursor = at;
    }

    /// `<S-Right>` and `<C-Right>` (`:help c_<S-Right>`): one character right, then on to
    /// the next space.
    fn command_line_word_right(&mut self) {
        let mut at = self.command_line_cursor();
        loop {
            if at >= self.command_line.len() {
                break;
            }
            at = self.command_line_next(at);
            if self
                .command_line
                .get(at..)
                .is_none_or(|s| s.starts_with(' '))
            {
                break;
            }
        }
        self.cmdline.cursor = at;
    }

    // ---------------------------------------------------------------------------------------
    // Registers.
    // ---------------------------------------------------------------------------------------

    /// The key after `<C-r>` (`:help c_CTRL-R`).
    fn command_line_register_key(&mut self, key: KeyInput, literal: bool) {
        if key.modifiers().ctrl {
            let object = match key.code() {
                Key::Char('r' | 'o' | 'p') if !literal => {
                    self.cmdline.pending = CmdPending::Register { literal: true };
                    return;
                }
                Key::Char('w') => self.ident_under_cursor(true).map(|(_, word, _)| word),
                Key::Char('a') => self.big_word_under_cursor(),
                Key::Char('l') => {
                    let line = self.window.cursor().line;
                    self.text()
                        .and_then(|t| t.line(line))
                        .map(|l| l.to_string())
                }
                _ => return,
            };
            match object {
                Some(text) => self.paste_into_command_line(&text, literal),
                None => self.fail(),
            }
            return;
        }
        let Some(name) = key.plain_char().and_then(RegisterName::from_char) else {
            return;
        };
        self.command_line_register(name, literal);
    }

    /// Inserts a register: its lines separated by `<CR>` characters, with one after the
    /// last line of linewise text.
    pub(super) fn command_line_register(&mut self, name: RegisterName, literal: bool) {
        let resume = super::repeat::Resume::CommandLineRegister(name, literal);
        if self.needs_clipboard(name, resume) {
            return;
        }
        let Some(value) = self.registers.get(name) else {
            return;
        };
        let mut text = value.text();
        let linewise = value.kind() == RegisterKind::Linewise;
        if linewise && text.ends_with('\n') {
            text.pop();
        }
        let mut text = text.replace('\n', "\r");
        if linewise {
            text.push('\r');
        }
        self.paste_into_command_line(&text, literal);
    }

    /// The WORD under or after the cursor, for `<C-r><C-a>`.
    fn big_word_under_cursor(&self) -> Option<String> {
        let cursor = self.window.cursor();
        let line = self.text()?.line(cursor.line)?.to_string();
        let at = cursor.col.get().min(line.len());
        let blank = |c: char| c == ' ' || c == '\t';
        let after = line.get(at..)?;
        let skip = after.find(|c: char| !blank(c))?;
        let start_after = at + skip;
        // Back to the start of the WORD, if the cursor is inside one.
        let start = if skip == 0 {
            line.get(..at)?
                .char_indices()
                .rev()
                .take_while(|&(_, c)| !blank(c))
                .last()
                .map_or(at, |(i, _)| i)
        } else {
            start_after
        };
        let end = line
            .get(start_after..)?
            .find(blank)
            .map_or(line.len(), |i| start_after + i);
        line.get(start..end).map(str::to_string)
    }

    /// Inserts text from a register or from the buffer. Literally, it goes in as it is;
    /// otherwise it goes in as if typed (Vim's `cmdline_paste_str()`): `<C-v>` quotes the next
    /// character, and backspace, `<C-w>`, `<C-u>`, `<C-b>`, and `<C-e>` edit.
    fn paste_into_command_line(&mut self, text: &str, literal: bool) {
        if literal {
            self.insert_command_text(text);
            return;
        }
        let mut chars = text.chars();
        let mut plain = String::new();
        while let Some(c) = chars.next() {
            let edit = match c {
                '\u{16}' => {
                    if let Some(next) = chars.next() {
                        plain.push(next);
                    }
                    continue;
                }
                '\x08' | '\x17' | '\x15' | '\x02' | '\x05' => c,
                c => {
                    plain.push(c);
                    continue;
                }
            };
            self.insert_command_text(&std::mem::take(&mut plain));
            match edit {
                '\x08' => {
                    let cursor = self.command_line_cursor();
                    let start = self.command_line_prev(cursor);
                    self.replace_command_text(start, cursor, "");
                }
                '\x17' => self.command_line_erase_word(),
                '\x15' => {
                    let cursor = self.command_line_cursor();
                    self.replace_command_text(0, cursor, "");
                }
                '\x02' => self.cmdline.cursor = 0,
                _ => self.cmdline.cursor = self.command_line.len(),
            }
        }
        self.insert_command_text(&plain);
    }

    // ---------------------------------------------------------------------------------------
    // The histories.
    // ---------------------------------------------------------------------------------------

    /// `<Up>`, `<Down>` and their unfiltered forms (`:help c_<Up>`), as Vim's
    /// `cmdline_browse_history()`: the filtered forms look for entries that start with the
    /// text that was before the cursor when browsing started; going down past the newest
    /// entry brings that text back.
    fn browse_history(&mut self, older: bool, filtered: bool) {
        // A line the editor asks for has no history.
        if self.input.is_some() {
            return;
        }
        let kind = self.command_line_history();
        self.trim_histories();
        let cursor = self.command_line_cursor();
        let lookfor = self
            .cmdline
            .lookfor
            .get_or_insert_with(|| self.command_line.get(..cursor).unwrap_or("").to_string())
            .clone();
        let history = self.histories.get(kind);
        let browse = self.cmdline.browse.filter(|&i| i < history.len());
        let prefix = filtered.then_some(lookfor.as_str());
        let Some(at) = history.step(browse, older, prefix) else {
            self.fail();
            return;
        };
        let text = match at.and_then(|i| history.get(i)) {
            Some(entry) if kind == HistoryKind::Search => {
                convert_separator(&entry.text, entry.separator, self.command_line_prompt())
            }
            Some(entry) => entry.text.clone(),
            None => lookfor,
        };
        self.cmdline.browse = at;
        let len = self.command_line.len();
        self.replace_command_text(0, len, &text);
    }
}

#[cfg(test)]
mod tests {
    use crate::core::edit::Mode;
    use crate::core::editor::Editor;
    use crate::core::editor::tests::editor_with;

    fn editor(text: &str) -> Editor {
        editor_with(text, 80, 24).0
    }

    fn keys(editor: &mut Editor, notation: &str) {
        let _ = crate::core::editor::tests::keys(editor, notation);
    }

    fn line_and_cursor(editor: &Editor) -> String {
        let mut line = editor.command_line().to_string();
        line.insert(editor.command_line_cursor(), '|');
        line
    }

    #[test]
    fn cursor_keys_move_and_typing_inserts_at_the_cursor() {
        let mut ed = editor("x");
        keys(&mut ed, ":abc def<Left><Left>X<Home>Y<End>Z<C-b><Right>W");
        assert_eq!(line_and_cursor(&ed), "YW|abc dXefZ");
        keys(&mut ed, "<C-e><S-Left>");
        assert_eq!(line_and_cursor(&ed), "YWabc |dXefZ");
        keys(&mut ed, "<S-Left>");
        assert_eq!(line_and_cursor(&ed), "|YWabc dXefZ");
        keys(&mut ed, "<C-Right>");
        assert_eq!(line_and_cursor(&ed), "YWabc| dXefZ");
        keys(&mut ed, "<S-Right>");
        assert_eq!(line_and_cursor(&ed), "YWabc dXefZ|");
    }

    #[test]
    fn deleting_keys_work_at_the_cursor() {
        let mut ed = editor("x");
        keys(&mut ed, ":foo.bar baz  <Left><BS>");
        assert_eq!(line_and_cursor(&ed), "foo.bar baz| ");
        keys(&mut ed, "<C-w>");
        assert_eq!(line_and_cursor(&ed), "foo.bar | ");
        keys(&mut ed, "<C-w>");
        assert_eq!(line_and_cursor(&ed), "foo.| ");
        keys(&mut ed, "<C-w>");
        assert_eq!(line_and_cursor(&ed), "foo| ");
        keys(&mut ed, "<Home><Del>");
        assert_eq!(line_and_cursor(&ed), "|oo ");
        keys(&mut ed, "<End><Del>");
        assert_eq!(line_and_cursor(&ed), "oo|");
        keys(&mut ed, "<Left><C-u>");
        assert_eq!(line_and_cursor(&ed), "|o");
        keys(&mut ed, "<BS>");
        assert_eq!(ed.mode(), Mode::CommandLine);
        keys(&mut ed, "<Del><Del>");
        assert_eq!(ed.mode(), Mode::Normal);
    }

    #[test]
    fn ctrl_v_inserts_characters_and_codes_literally() {
        let mut ed = editor("x");
        keys(
            &mut ed,
            ":<C-v><CR><C-v>065<C-v>u263a<C-v>x41<C-q><C-a><C-v>12<End>x",
        );
        assert_eq!(ed.command_line(), "\rA\u{263a}A\u{1}\u{c}x");
    }

    #[test]
    fn ctrl_r_inserts_registers_and_text_under_the_cursor() {
        let mut ed = editor("foo.bar baz\nsecond");
        keys(&mut ed, "\"ayiw");
        keys(&mut ed, ":<C-r>a <C-r><C-w> <C-r><C-a>");
        assert_eq!(ed.command_line(), "foo foo foo.bar");
        keys(&mut ed, "<Esc>\"byyj:<C-r>b<C-r><C-l>");
        assert_eq!(ed.command_line(), "foo.bar baz\rsecond");
        // Not literally, a backspace in the register edits; literally, it is kept.
        let mut ed = editor("ab\u{8}c");
        keys(&mut ed, "\"ay$:<C-r>a|<C-r><C-r>a");
        assert_eq!(ed.command_line(), "ac|ab\u{8}c");
    }

    #[test]
    fn up_and_down_recall_lines_that_start_with_the_typed_text() {
        let mut ed = editor("x");
        keys(&mut ed, ":set ts=4<CR>:echo<Esc>:set sw=2<CR>:se<Up>");
        assert_eq!(ed.command_line(), "set sw=2");
        keys(&mut ed, "<Up>");
        assert_eq!(ed.command_line(), "set ts=4");
        keys(&mut ed, "<Up>");
        assert_eq!(ed.command_line(), "set ts=4");
        keys(&mut ed, "<Down><Down>");
        assert_eq!(line_and_cursor(&ed), "se|");
        // Unfiltered keys go through every entry; an abandoned line was kept.
        keys(&mut ed, "<S-Up><S-Up>");
        assert_eq!(ed.command_line(), "echo");
        keys(&mut ed, "<C-n><C-n>");
        assert_eq!(ed.command_line(), "se");
    }

    #[test]
    fn search_lines_are_recalled_with_the_separator_of_the_prompt() {
        let mut ed = editor("a/b\na?b");
        keys(&mut ed, "/a\\/b/e<CR>?<Up>");
        assert_eq!(ed.command_line(), r"a\/b?e");
        keys(&mut ed, "<Esc>/a?b<CR>?<Up>");
        assert_eq!(ed.command_line(), r"a\?b");
        keys(&mut ed, "<Esc>:<Up>");
        assert_eq!(ed.command_line(), "");
    }

    #[test]
    fn a_command_line_run_from_a_macro_is_not_added_to_the_history() {
        let mut ed = editor("x");
        keys(&mut ed, "qq:let<Esc>q");
        assert_eq!(ed.histories.command.len(), 1);
        // Run from the macro, `<Esc>` runs the line, which is not added again.
        keys(&mut ed, ":call<Esc>@q");
        assert_eq!(ed.histories.command.len(), 2);
        assert!(ed.message().is_some_and(|m| m.text().contains("let")));
    }
}
