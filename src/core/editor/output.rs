//! Output of listing commands (`:ls`, `:marks`, `:g/pat/p`), long messages, and the message
//! history.
//!
//! Instead of Vim's "Press ENTER" and "-- More --" prompts, output longer than one line opens
//! a scrollable view at the bottom of the screen (design §8.3), its lines wrapped at the
//! screen's width. One line is shown as a message. A message with a line break, or an error
//! or warning wider than the screen, opens the view too; a wider note is cut to fit, as Vim
//! cuts it with its default 'shortmess'. While the view is open, `j`, `k`, `<Space>`, `b`, `d`, `u`, `g`, and `G` scroll
//! it; `q`, `<Esc>`, and `<CR>` at the end close it; `:` closes it and starts a command line,
//! and any other key closes it and is then used as typed, as at Vim's hit-enter prompt.

use std::collections::VecDeque;
use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::core::keymap::{Key, KeyInput};
use crate::core::text::visible_width;

use super::{Editor, MessageKind};

/// The most messages `:messages` keeps, as in Vim.
pub const MESSAGE_HISTORY: usize = 200;

/// Lines of output being shown, wrapped to the screen's width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// Each line and the kind of message it is, which gives its color.
    lines: Vec<(MessageKind, String)>,
    /// The screen rows: a line and the byte range of it each row shows.
    rows: Vec<(usize, Range<usize>)>,
    /// The width the lines are wrapped to.
    width: usize,
    /// The first row shown.
    top: usize,
}

impl Output {
    /// Creates output showing `lines`, wrapped to `width` columns, from the first row.
    pub(super) fn new(
        lines: impl IntoIterator<Item = (MessageKind, String)>,
        width: usize,
    ) -> Self {
        let mut output = Self {
            lines: Vec::new(),
            rows: Vec::new(),
            width: width.max(1),
            top: 0,
        };
        output.extend(lines);
        output
    }

    /// Adds `lines` after the others; a line break in one starts a new line.
    pub(super) fn extend(&mut self, lines: impl IntoIterator<Item = (MessageKind, String)>) {
        for (kind, text) in lines {
            for line in text.split('\n') {
                let index = self.lines.len();
                wrap_rows(line, self.width, |range| self.rows.push((index, range)));
                self.lines.push((kind, line.to_string()));
            }
        }
    }

    /// Wraps the lines again for a screen `width` columns wide, keeping the first line shown.
    pub(super) fn rewrap(&mut self, width: usize, rows: usize) {
        let width = width.max(1);
        if width == self.width {
            return;
        }
        let first = self.rows.get(self.top).map_or(0, |(line, _)| *line);
        self.width = width;
        self.rows.clear();
        for (index, (_, line)) in self.lines.iter().enumerate() {
            wrap_rows(line, width, |range| self.rows.push((index, range)));
        }
        let top = self.rows.iter().position(|(line, _)| *line == first);
        self.top = top.unwrap_or(0).min(self.max_top(rows));
    }

    /// Returns the text of every line, without its wrapping.
    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.lines.iter().map(|(_, line)| line.as_str())
    }

    /// Returns the number of screen rows the lines take.
    #[must_use]
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Returns the index of the first row shown.
    #[must_use]
    pub fn top(&self) -> usize {
        self.top
    }

    /// Returns the rows shown in `rows` screen rows, each with the kind of its message.
    pub fn visible(&self, rows: usize) -> impl Iterator<Item = (MessageKind, &str)> {
        let end = self.top.saturating_add(rows).min(self.rows.len());
        self.rows
            .get(self.top..end)
            .unwrap_or(&[])
            .iter()
            .filter_map(|(line, range)| {
                let (kind, text) = self.lines.get(*line)?;
                Some((*kind, text.get(range.clone())?))
            })
    }

    /// Returns `true` if the last row is shown in `rows` rows.
    #[must_use]
    pub fn at_end(&self, rows: usize) -> bool {
        self.top.saturating_add(rows) >= self.rows.len()
    }

    fn max_top(&self, rows: usize) -> usize {
        self.rows.len().saturating_sub(rows.max(1))
    }

    fn scroll(&mut self, delta: isize, rows: usize) {
        let top = self.top.saturating_add_signed(delta);
        self.top = top.min(self.max_top(rows));
    }
}

/// Splits `line` into rows at most `width` columns wide as the screen shows them, with
/// control characters in their visible forms, and calls `row` with each row's byte range.
/// An empty line is one empty row; a character wider than `width` gets a row of its own.
fn wrap_rows(line: &str, width: usize, mut row: impl FnMut(Range<usize>)) {
    let mut start = 0;
    let mut used = 0;
    for (at, grapheme) in line.grapheme_indices(true) {
        let cells = visible_width(grapheme);
        if used + cells > width && at > start {
            row(start..at);
            start = at;
            used = 0;
        }
        used += cells;
    }
    row(start..line.len());
}

/// The message history (`:help :messages`).
#[derive(Debug, Clone, Default)]
pub(super) struct MessageHistory {
    entries: VecDeque<(MessageKind, String)>,
}

impl MessageHistory {
    pub(super) fn push(&mut self, kind: MessageKind, text: &str) {
        if self.entries.len() >= MESSAGE_HISTORY {
            self.entries.pop_front();
        }
        self.entries.push_back((kind, text.to_string()));
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(super) fn texts(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(_, text)| text.as_str())
    }

    /// Returns the last `count` messages, oldest first, each with its kind.
    pub(super) fn latest(&self, count: usize) -> impl Iterator<Item = (MessageKind, &str)> {
        let skip = self.entries.len().saturating_sub(count);
        self.entries
            .iter()
            .skip(skip)
            .map(|(kind, text)| (*kind, text.as_str()))
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

impl Editor {
    /// Returns the output being shown, if any.
    #[must_use]
    pub fn output(&self) -> Option<&Output> {
        self.output.as_ref()
    }

    /// Returns the number of rows the output view uses for lines; the row below them holds
    /// the prompt.
    #[must_use]
    pub fn output_rows(&self) -> usize {
        usize::from(self.screen_height).saturating_sub(1).max(1)
    }

    /// Shows lines of output: none does nothing, one is a message, more open the view.
    pub(super) fn show_output(&mut self, lines: Vec<String>) {
        if let Some(run) = self.global.as_mut() {
            // `:g` shows what its commands print together when it ends.
            run.output.extend(lines);
            return;
        }
        match lines.len() {
            0 => {}
            1 => {
                let text = lines.into_iter().next().unwrap_or_default();
                self.info(text);
            }
            _ => self.open_output(lines.into_iter().map(|line| (MessageKind::Info, line))),
        }
    }

    /// Opens the output view on `lines`, or adds them to the output already shown, as Vim
    /// adds messages below those waiting at its hit-enter prompt.
    pub(super) fn open_output(&mut self, lines: impl IntoIterator<Item = (MessageKind, String)>) {
        match self.output.as_mut() {
            Some(output) => output.extend(lines),
            None => self.output = Some(Output::new(lines, usize::from(self.screen_width))),
        }
        self.redraw = true;
    }

    /// Returns `true` if `text` is a message too long for the command line, which the output
    /// view shows instead: one with a line break, or an error or warning wider than the
    /// screen. A wider note is cut to fit, as Vim cuts them with the `T` flag of its
    /// 'shortmess' (`:help hit-enter`).
    pub(super) fn message_needs_view(&self, kind: MessageKind, text: &str) -> bool {
        text.contains('\n')
            || (kind != MessageKind::Info && visible_width(text) > usize::from(self.screen_width))
    }

    /// Handles a key while output is shown; returns `true` if the key was used, `false` if
    /// the view closed and the key should be used as typed.
    pub(super) fn output_key(&mut self, key: KeyInput) -> bool {
        let rows = self.output_rows();
        let Some(output) = self.output.as_mut() else {
            return false;
        };
        self.redraw = true;
        let page = isize::try_from(rows).unwrap_or(isize::MAX);
        let half = page / 2;
        match output_key_action(key, output.at_end(rows)) {
            OutputKey::Scroll(Step::Line(n)) => output.scroll(n, rows),
            OutputKey::Scroll(Step::Page(n)) => output.scroll(n.saturating_mul(page), rows),
            OutputKey::Scroll(Step::Half(n)) => output.scroll(n.saturating_mul(half), rows),
            OutputKey::Top => output.top = 0,
            OutputKey::Bottom => output.top = output.max_top(rows),
            OutputKey::Close => self.output = None,
            OutputKey::Pass => {
                // As at Vim's hit-enter prompt, other keys close the view and are used.
                self.output = None;
                return false;
            }
        }
        true
    }

    /// Returns `true` if the output view uses `key` itself, so that mappings do not apply
    /// to it; other keys close the view and are used, mapped, as at Vim's hit-enter prompt.
    pub(super) fn output_takes_key(&self, key: KeyInput) -> bool {
        let rows = self.output_rows();
        self.output
            .as_ref()
            .is_some_and(|output| output_key_action(key, output.at_end(rows)) != OutputKey::Pass)
    }
}

/// How far a key scrolls the output view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Line(isize),
    Page(isize),
    Half(isize),
}

/// What a key does in the output view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputKey {
    Scroll(Step),
    Top,
    Bottom,
    Close,
    Pass,
}

/// What `key` does in the output view; `at_end` when its last line is shown.
fn output_key_action(key: KeyInput, at_end: bool) -> OutputKey {
    let ctrl = key.modifiers().ctrl;
    match (key.code(), ctrl) {
        (Key::Char('j') | Key::Down, false) if !at_end => OutputKey::Scroll(Step::Line(1)),
        (Key::Enter, false) if !at_end => OutputKey::Scroll(Step::Line(1)),
        (Key::Char('k') | Key::Up, false) => OutputKey::Scroll(Step::Line(-1)),
        (Key::Char(' ' | 'f') | Key::PageDown, false) if !at_end => {
            OutputKey::Scroll(Step::Page(1))
        }
        (Key::Char('f'), true) if !at_end => OutputKey::Scroll(Step::Page(1)),
        (Key::Char('b') | Key::PageUp, false) | (Key::Char('b'), true) => {
            OutputKey::Scroll(Step::Page(-1))
        }
        (Key::Char('d'), _) if !at_end => OutputKey::Scroll(Step::Half(1)),
        (Key::Char('u'), _) => OutputKey::Scroll(Step::Half(-1)),
        (Key::Char('g'), false) => OutputKey::Top,
        (Key::Char('G'), false) => OutputKey::Bottom,
        (Key::Char('q') | Key::Esc | Key::Enter | Key::Char(' '), false) => OutputKey::Close,
        (Key::Char('c'), true) => OutputKey::Close,
        _ => OutputKey::Pass,
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{editor_with, keys, printed};
    use super::*;
    use crate::core::event::{Event, TerminalEvent};

    fn info(lines: &[&str]) -> Vec<(MessageKind, String)> {
        lines
            .iter()
            .map(|line| (MessageKind::Info, (*line).to_string()))
            .collect()
    }

    fn shown(output: &Output, rows: usize) -> Vec<&str> {
        output.visible(rows).map(|(_, row)| row).collect()
    }

    #[test]
    fn scrolling_stays_within_the_lines() {
        let lines: Vec<String> = (0..10).map(|i| i.to_string()).collect();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut output = Output::new(info(&lines), 80);
        output.scroll(100, 4);
        assert_eq!(output.top(), 6);
        assert!(output.at_end(4));
        assert_eq!(shown(&output, 4), ["6", "7", "8", "9"]);
        output.scroll(-100, 4);
        assert_eq!(output.top(), 0);
        assert!(!output.at_end(4));
    }

    #[test]
    fn lines_wrap_at_the_width_as_shown() {
        // A control character takes the width of its visible form, `^[`; a wide character
        // moves whole to the next row; line breaks start new lines.
        let output = Output::new(info(&["abcdef", "a\u{1b}bc", "ab界", "", "x\ny"]), 3);
        assert_eq!(
            shown(&output, 20),
            ["abc", "def", "a\u{1b}", "bc", "ab", "界", "", "x", "y"]
        );
        assert_eq!(output.lines().count(), 6);
    }

    #[test]
    fn a_character_wider_than_the_screen_has_a_row_of_its_own() {
        let output = Output::new(info(&["a界b"]), 1);
        assert_eq!(shown(&output, 5), ["a", "界", "b"]);
    }

    #[test]
    fn rewrapping_keeps_the_first_line_shown() {
        let mut output = Output::new(info(&["aaaa", "bbbb", "cccc", "dddd"]), 2);
        output.scroll(2, 2);
        assert_eq!(shown(&output, 2), ["bb", "bb"]);
        output.rewrap(4, 2);
        assert_eq!(shown(&output, 2), ["bbbb", "cccc"]);
        output.rewrap(1, 2);
        assert_eq!(output.row_count(), 16);
        assert_eq!(shown(&output, 2), ["b", "b"]);
    }

    #[test]
    fn a_long_error_opens_the_view_instead_of_being_cut() {
        let (mut editor, _) = editor_with("a", 20, 6);
        let long = "E000: an error that does not fit";
        editor.error(long);
        assert!(editor.message().is_none());
        let output = editor.output().expect("the view shows the error");
        assert_eq!(output.lines().collect::<Vec<_>>(), [long]);
        assert_eq!(
            output.visible(5).collect::<Vec<_>>(),
            [
                (MessageKind::Error, "E000: an error that "),
                (MessageKind::Error, "does not fit"),
            ]
        );
        // It is in the history, and the next key closes the view as at a hit-enter prompt.
        let _ = keys(&mut editor, "<CR>");
        assert!(editor.output().is_none());
        assert_eq!(printed(&mut editor, "1messages"), [long]);
    }

    #[test]
    fn a_long_note_is_cut_but_a_message_with_line_breaks_is_shown_whole() {
        // Vim cuts long notes to fit ('shortmess' `T`): a file message must not wait for
        // a key.
        let (mut editor, _) = editor_with("a", 20, 6);
        editor.info("a note far too long for twenty columns");
        assert!(editor.output().is_none());
        assert!(editor.message().is_some());
        editor.info("first\nsecond");
        assert!(editor.message().is_none());
        let output = editor.output().expect("the view shows both lines");
        assert_eq!(output.lines().collect::<Vec<_>>(), ["first", "second"]);
        // A warning as wide as the screen still fits on the command line.
        let _ = keys(&mut editor, "q");
        editor.warn("W".repeat(20));
        assert!(editor.output().is_none());
        editor.warn("W".repeat(21));
        assert!(editor.output().is_some());
    }

    #[test]
    fn long_messages_of_one_command_are_shown_together() {
        let (mut editor, _) = editor_with("a", 20, 6);
        editor.error("E001: the first error, long");
        editor.error("E002: the second error, long");
        let output = editor.output().expect("the view is open");
        assert_eq!(output.lines().count(), 2);
        assert_eq!(output.row_count(), 4);
    }

    #[test]
    fn the_view_wraps_again_when_the_screen_is_resized() {
        let (mut editor, _) = editor_with("a", 20, 6);
        editor.error("E000: an error that does not fit");
        let resize = TerminalEvent::Resize {
            width: 40,
            height: 6,
        };
        let _ = editor.handle(Event::Terminal(resize));
        let output = editor.output().expect("the view stays open");
        assert_eq!(output.row_count(), 1);
    }

    #[test]
    fn messages_lists_errors_in_their_color() {
        let (mut editor, _) = editor_with("a", 40, 6);
        editor.info("a note");
        editor.error("E1: short");
        let _ = keys(&mut editor, ":2messages<CR>");
        let output = editor.output().expect("the history is listed");
        let kinds: Vec<MessageKind> = output.visible(5).map(|(kind, _)| kind).collect();
        assert_eq!(kinds, [MessageKind::Info, MessageKind::Error]);
    }

    #[test]
    fn the_history_keeps_the_latest_messages() {
        let mut history = MessageHistory::default();
        for i in 0..MESSAGE_HISTORY + 5 {
            history.push(MessageKind::Info, &i.to_string());
        }
        assert_eq!(history.len(), MESSAGE_HISTORY);
        assert_eq!(history.texts().next(), Some("5"));
    }
}
