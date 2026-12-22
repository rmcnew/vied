//! `:help`, `CTRL-]`, `CTRL-T`, and help buffers (plan M2.2, `:help online-help`).
//!
//! The help pages are compiled into vied ([`crate::core::help`]) and rendered the first time
//! help is asked for. Each page is shown in a buffer of its own, unlisted and not modifiable,
//! in the help window of the current tab page, as Vim's `ex_help()` does: the current window
//! if it shows help, else another window of the tab page that does, else a new window split
//! from the current one.

use crate::core::buffer::{Buffer, BufferId, BufferKind};
use crate::core::edit::SizeChange;
use crate::core::ex::ExError;
use crate::core::help::{HelpIndex, MAIN_TAG, TagTarget};
use crate::core::layout::Direction;
use crate::core::marks::Jump;
use crate::core::options::{OptionId, OptionValue};
use crate::core::text::{ByteCol, LineIdx, Position, Text};

use super::Editor;
use super::buflist::ReturnColumn;
use super::excmd::ExCall;
use super::windows::Leave;

/// Below this width a window counts as narrow: help then opens along the whole top (or
/// bottom) of the screen instead of above the window (Vim's `ex_help()`).
const NARROW: usize = 80;

/// The most help tags offered as completions, as in Vim (`TAG_MANY`).
const MAX_COMPLETIONS: usize = 300;

impl Editor {
    /// The help, rendered when first needed.
    pub(super) fn help_index(&mut self) -> &HelpIndex {
        self.help.get_or_insert_with(HelpIndex::new)
    }

    /// Returns `true` if the current window shows a help page.
    pub(super) fn in_help_buffer(&self) -> bool {
        self.current_buffer()
            .is_some_and(|b| b.kind() == BufferKind::Help)
    }

    /// `:h[elp][!] [{subject}]` (`:help :help`). As in Vim, the subject ends at a `|`
    /// followed by something other than a `|`, and the rest is the next command.
    pub(super) fn ex_help(&mut self, call: &ExCall) {
        let (arg, next) = split_help_argument(&call.command.args);
        let subject = trim_trailing_blanks(arg);
        if call.command.bang && subject.is_empty() && !self.in_help_buffer() {
            self.ex_error(&ExError::DontPanic);
            return;
        }
        let subject = if subject.is_empty() {
            MAIN_TAG
        } else {
            subject
        };
        if self.help(subject)
            && let Some(next) = next
        {
            self.run_ex(next);
        }
    }

    /// `<F1>`: as `:help` (`:help <F1>`).
    pub(super) fn help_key(&mut self) {
        self.help(MAIN_TAG);
    }

    /// Shows the help for `subject`, the best of the tags that contain it. Returns `false`,
    /// with a message, if there is none (E149).
    pub(super) fn help(&mut self, subject: &str) -> bool {
        let index = self.help_index();
        let found = index.search(subject).into_iter().next().and_then(|tag| {
            let target = index.tag(&tag)?;
            Some((tag, target))
        });
        let Some((tag, target)) = found else {
            self.ex_error(&ExError::NoHelp {
                topic: subject.to_string(),
            });
            return false;
        };
        self.jump_to_help_tag(&tag, target)
    }

    /// Goes to `tag`, at `target`, in the help window; the jump is recorded in the help
    /// window's tag stack and jump list.
    fn jump_to_help_tag(&mut self, tag: &str, target: TagTarget) -> bool {
        let from = Jump {
            buffer: self.window.buffer(),
            pos: self.window.cursor(),
        };
        if !self.open_help_window() {
            return false;
        }
        self.window.tags_mut().push(tag, from);
        let buffer = self.help_buffer(target.page);
        self.set_pcmark();
        if buffer != self.window.buffer() {
            self.show_buffer(buffer, Leave::Hide, ReturnColumn::FirstNonBlank);
        }
        for id in [OptionId::Number, OptionId::RelativeNumber, OptionId::List] {
            let _ = self.window.options_mut().set(id, OptionValue::Bool(false));
        }
        // As Vim's jumpto_tag(): the tag's line goes to the top of the window, as far as
        // 'scrolloff' lets it.
        let line = LineIdx::new(target.line);
        self.set_cursor(Position::new(line, ByteCol::new(target.col)));
        self.clamp_cursor();
        self.window.set_top_line(line);
        self.scroll_to_cursor();
        self.redraw = true;
        true
    }

    /// Makes the help window of the current tab page current, splitting one off if there is
    /// none. Returns `false` if there is no room for it.
    fn open_help_window(&mut self) -> bool {
        if self.in_help_buffer() {
            return true;
        }
        let current = self.window_id();
        let other = self.window_ids().into_iter().find(|&id| {
            id != current
                && self
                    .window_by_id(id)
                    .and_then(|w| self.buffers.get(w.buffer()))
                    .is_some_and(|b| b.kind() == BufferKind::Help)
        });
        if let Some(id) = other {
            self.enter_window(id);
            return true;
        }
        let width = self.window.width();
        let narrow = width < NARROW && width != usize::from(self.screen_width);
        let (direction, edge) = if self.vertical {
            (Direction::Row, None)
        } else if narrow {
            (
                Direction::Column,
                Some(self.flag_option(OptionId::SplitBelow)),
            )
        } else {
            (Direction::Column, None)
        };
        if !self.split_window(direction, None, edge) {
            return false;
        }
        let height = self.number_option(OptionId::HelpHeight);
        if self.window.height() < height {
            self.resize_window(Direction::Column, SizeChange::Set, Some(height));
        }
        true
    }

    /// The buffer that shows help page `page`, made if there is none yet, and given the
    /// page again if `:bdelete` unloaded it (finding M-6): no help page is empty.
    fn help_buffer(&mut self, page: usize) -> BufferId {
        let existing = self
            .buffers
            .iter()
            .find(|(_, b)| b.help_page() == Some(page))
            .map(|(id, b)| (id, b.text().is_empty()));
        if let Some((id, false)) = existing {
            return id;
        }
        let (name, text) = self
            .help_index()
            .page(page)
            .map(|p| (p.name().to_string(), Text::from(p.text())))
            .unwrap_or_default();
        let id = match existing {
            Some((id, _)) => id,
            None => self.add_buffer(None, None),
        };
        if let Some(buf) = self.buffers.get_mut(id) {
            buf.set_help(page, &name, text);
        }
        id
    }

    /// `CTRL-]` (`:help CTRL-]`). In a help buffer it follows the link under the cursor, or
    /// runs `:help` with the subject under the cursor, as Vim does; elsewhere it looks for a
    /// tag, and vied has no tags files.
    pub(super) fn jump_to_tag(&mut self) {
        let cursor = self.window.cursor();
        if self.in_help_buffer() {
            let page = self.current_buffer().and_then(Buffer::help_page);
            let link = page.and_then(|page| {
                let help = self.help.as_ref()?;
                let target = help
                    .page(page)?
                    .link_at(cursor.line.get(), cursor.col.get())?
                    .target()
                    .to_string();
                let found = help.tag(&target)?;
                Some((target, found))
            });
            if let Some((tag, target)) = link {
                self.jump_to_help_tag(&tag, target);
                return;
            }
        }
        let Some((_, subject, _)) = self.ident_under_cursor(true) else {
            self.ex_error(&ExError::NoStringUnderCursor);
            return;
        };
        if self.in_help_buffer() {
            self.help(&subject);
        } else {
            self.ex_error(&ExError::NoTagsFile);
            self.ex_error(&ExError::TagNotFound { tag: subject });
        }
    }

    /// `[count]CTRL-T` (`:help CTRL-T`): goes back to where the `count`th older tag jump of
    /// the window came from.
    pub(super) fn pop_tag(&mut self, count: usize) {
        let entry = match self.window.tags_mut().pop(count) {
            Ok((entry, warning)) => {
                if let Some(warning) = warning {
                    self.ex_error(&ExError::TagStack(warning));
                }
                entry
            }
            Err(error) => {
                self.ex_error(&ExError::TagStack(error));
                return;
            }
        };
        let Jump { buffer, pos } = entry.from;
        if !self.buffers.contains_key(buffer) {
            self.error("E92: Buffer not found");
            return;
        }
        if buffer != self.window.buffer() {
            let hidden = self.flag_option(OptionId::Hidden);
            if !hidden && self.needs_hiding(self.window.buffer()) {
                self.error("E37: No write since last change (add ! to override)");
                return;
            }
            self.set_pcmark();
            let leave = if hidden { Leave::Hide } else { Leave::Unload };
            self.show_buffer(buffer, leave, ReturnColumn::FirstNonBlank);
        } else {
            self.set_pcmark();
        }
        self.set_cursor(pos);
        self.clamp_cursor();
        self.scroll_to_cursor();
    }

    /// The help tags that complete `subject` on the command line, best first: the tags
    /// `:help` would choose from, at most [`MAX_COMPLETIONS`] of them.
    pub(super) fn help_completions(&mut self, subject: &str) -> Vec<String> {
        if subject.is_empty() {
            return Vec::new();
        }
        let mut tags = self.help_index().search(subject);
        tags.truncate(MAX_COMPLETIONS);
        tags
    }
}

/// Splits the argument of `:help` at the first `|` that is followed by something other than
/// a `|` (Vim's `ex_help()`), so that `:help |` and `:help ||` look up `|` and `||`.
fn split_help_argument(args: &str) -> (&str, Option<&str>) {
    let bytes = args.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        let next = bytes.get(i + 1);
        if matches!(b, b'\n' | b'\r') || (*b == b'|' && next.is_some_and(|&n| n != b'|')) {
            return (
                args.get(..i).unwrap_or(args),
                args.get(i + 1..).filter(|rest| !rest.is_empty()),
            );
        }
    }
    (args, None)
}

/// Removes trailing blanks, but not one escaped with a backslash (Vim's `ex_help()`).
fn trim_trailing_blanks(arg: &str) -> &str {
    let bytes = arg.as_bytes();
    let mut end = bytes.len();
    while end > 1
        && bytes
            .get(end - 1)
            .is_some_and(|b| matches!(b, b' ' | b'\t'))
        && bytes.get(end - 2) != Some(&b'\\')
    {
        end -= 1;
    }
    arg.get(..end).unwrap_or(arg)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{editor_with, message_text, run};
    use super::*;

    #[test]
    fn the_help_argument_ends_at_a_bar_followed_by_a_command() {
        assert_eq!(split_help_argument("a|b"), ("a", Some("b")));
        assert_eq!(split_help_argument("|"), ("|", None));
        assert_eq!(split_help_argument("||"), ("||", None));
        assert_eq!(split_help_argument(":s|echo"), (":s", Some("echo")));
        assert_eq!(trim_trailing_blanks("x  "), "x");
        assert_eq!(trim_trailing_blanks("x\\ "), "x\\ ");
    }

    fn current_line(editor: &Editor) -> String {
        let cursor = editor.window.cursor();
        editor
            .text()
            .and_then(|t| t.line(cursor.line))
            .map(|l| l.to_string())
            .unwrap_or_default()
    }

    #[test]
    fn help_opens_a_window_above_on_the_tag() {
        let (mut editor, _) = editor_with("text", 100, 40);
        run(&mut editor, ":help :substitute<CR>");
        assert!(editor.in_help_buffer());
        assert_eq!(editor.window_ids().len(), 2);
        assert_eq!(editor.window_number(), 1, "the help window is above");
        assert!(current_line(&editor).contains("*:substitute*"));
        let buffer = editor.current_buffer().expect("a help buffer");
        assert!(!buffer.is_listed());
        assert_eq!(buffer.display_name(), "pattern.md");
        // A second :help reuses the window.
        run(&mut editor, ":help gg<CR>");
        assert_eq!(editor.window_ids().len(), 2);
        assert!(current_line(&editor).contains("*gg*"));
    }

    #[test]
    fn help_without_a_subject_shows_the_main_page() {
        let (mut editor, _) = editor_with("text", 100, 40);
        run(&mut editor, ":help<CR>");
        assert_eq!(editor.window.cursor().line, LineIdx::ZERO);
        assert!(current_line(&editor).contains("*help*"));
    }

    #[test]
    fn help_shows_its_page_again_after_bdelete() {
        // Finding M-6: `:bdelete` emptied the help buffer, and `:help` showed it empty.
        let (mut editor, _) = editor_with("text", 100, 40);
        run(&mut editor, ":help :substitute<CR>");
        run(&mut editor, ":bdelete<CR>");
        assert!(!editor.in_help_buffer());
        run(&mut editor, ":help :substitute<CR>");
        assert!(editor.in_help_buffer());
        assert!(current_line(&editor).contains("*:substitute*"));
        assert!(!editor.text().is_some_and(Text::is_empty));
    }

    #[test]
    fn help_buffers_cannot_be_changed() {
        let (mut editor, _) = editor_with("text", 100, 40);
        run(&mut editor, ":help<CR>");
        run(&mut editor, "x");
        assert_eq!(
            message_text(&editor),
            "E21: Cannot make changes, 'modifiable' is off"
        );
        run(&mut editor, "ihello");
        assert!(!editor.mode.is_insert());
    }

    #[test]
    fn unknown_subjects_and_a_bang_alone_are_errors() {
        let (mut editor, _) = editor_with("text", 100, 40);
        run(&mut editor, ":help nonsense-subject-xyz<CR>");
        assert_eq!(
            message_text(&editor),
            "E149: Sorry, no help for nonsense-subject-xyz"
        );
        run(&mut editor, ":help!<CR>");
        assert_eq!(message_text(&editor), "E478: Don't panic!");
        assert_eq!(editor.window_ids().len(), 1);
    }

    #[test]
    fn ctrl_rsb_follows_the_subject_and_ctrl_t_goes_back() {
        let (mut editor, _) = editor_with("text", 100, 40);
        run(&mut editor, ":help help-pages<CR>");
        // Go to a link in the page table, then follow it.
        run(&mut editor, "/\\|options\\.md\\|<CR>");
        run(&mut editor, "<C-]>");
        assert!(current_line(&editor).contains("*options*"));
        run(&mut editor, "<C-t>");
        assert!(current_line(&editor).contains("|options.md|"));
        run(&mut editor, "<C-t>");
        assert!(
            !editor.in_help_buffer(),
            "back in the file, in the help window"
        );
        assert_eq!(current_line(&editor), "text");
        run(&mut editor, "<C-t>");
        assert_eq!(message_text(&editor), "E555: At bottom of tag stack");
    }

    #[test]
    fn ctrl_t_without_tag_jumps_is_an_error() {
        let (mut editor, _) = editor_with("text", 100, 40);
        run(&mut editor, "<C-t>");
        assert_eq!(message_text(&editor), "E73: Tag stack empty");
    }

    #[test]
    fn ctrl_rsb_outside_help_finds_no_tags() {
        let (mut editor, _) = editor_with("word", 100, 40);
        run(&mut editor, "<C-]>");
        assert_eq!(message_text(&editor), "E426: Tag not found: word");
    }

    #[test]
    fn help_subjects_complete_best_first() {
        let (mut editor, _) = editor_with("text", 100, 40);
        run(&mut editor, ":help :subs<Tab>");
        assert_eq!(editor.command_line(), "help :substitute");
    }

    #[test]
    fn f1_opens_the_help() {
        let (mut editor, _) = editor_with("text", 100, 40);
        run(&mut editor, "<F1>");
        assert!(editor.in_help_buffer());
    }

    #[test]
    fn vertical_help_splits_beside_the_window() {
        let (mut editor, _) = editor_with("text", 100, 40);
        run(&mut editor, ":vert help<CR>");
        assert!(editor.in_help_buffer());
        assert!(editor.window.width() < usize::from(editor.screen_width));
    }
}
