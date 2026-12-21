//! Output of listing commands (`:ls`, `:marks`, `:g/pat/p`) and the message history.
//!
//! Instead of Vim's "Press ENTER" and "-- More --" prompts, output longer than one line opens
//! a scrollable view at the bottom of the screen (design §8.3). One line is shown as a
//! message. While the view is open, `j`, `k`, `<Space>`, `b`, `d`, `u`, `g`, and `G` scroll
//! it; `q`, `<Esc>`, and `<CR>` at the end close it; `:` closes it and starts a command line,
//! and any other key closes it and is then used as typed, as at Vim's hit-enter prompt.

use std::collections::VecDeque;

use crate::core::keymap::{Key, KeyInput};

use super::{Editor, MessageKind};

/// The most messages `:messages` keeps, as in Vim.
pub const MESSAGE_HISTORY: usize = 200;

/// Lines of output being shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    lines: Vec<String>,
    top: usize,
}

impl Output {
    /// Creates output showing `lines` from the first.
    pub(super) fn new(lines: Vec<String>) -> Self {
        Self { lines, top: 0 }
    }

    /// Returns every line.
    #[must_use]
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// Returns the index of the first line shown.
    #[must_use]
    pub fn top(&self) -> usize {
        self.top
    }

    /// Returns the lines shown in `rows` rows.
    #[must_use]
    pub fn visible(&self, rows: usize) -> &[String] {
        let end = self.top.saturating_add(rows).min(self.lines.len());
        self.lines.get(self.top..end).unwrap_or(&[])
    }

    /// Returns `true` if the last line is shown in `rows` rows.
    #[must_use]
    pub fn at_end(&self, rows: usize) -> bool {
        self.top.saturating_add(rows) >= self.lines.len()
    }

    fn max_top(&self, rows: usize) -> usize {
        self.lines.len().saturating_sub(rows.max(1))
    }

    fn scroll(&mut self, delta: isize, rows: usize) {
        let top = self.top.saturating_add_signed(delta);
        self.top = top.min(self.max_top(rows));
    }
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

    pub(super) fn texts(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(_, text)| text.as_str())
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
            _ => {
                self.output = Some(Output::new(lines));
                self.redraw = true;
            }
        }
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
    use super::*;

    #[test]
    fn scrolling_stays_within_the_lines() {
        let mut output = Output {
            lines: (0..10).map(|i| i.to_string()).collect(),
            top: 0,
        };
        output.scroll(100, 4);
        assert_eq!(output.top(), 6);
        assert!(output.at_end(4));
        assert_eq!(output.visible(4), ["6", "7", "8", "9"]);
        output.scroll(-100, 4);
        assert_eq!(output.top(), 0);
        assert!(!output.at_end(4));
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
