//! The command line (`:help cmdline.txt`) and the ex commands that end the editor; ex
//! commands are run by `excmd`, and the file commands are in `files`.

use crate::core::buffer::{Buffer, BufferId};
use crate::core::edit::{Count, Mode};
use crate::core::event::{Effect, ExitStatus};
use crate::core::layout::Window;
use crate::core::options::OptionId;

use super::Editor;
use super::buflist::ReturnColumn;
use super::windows::Leave;

impl Editor {
    /// `:` (`:help :`); a count enters a range of that many lines.
    pub(super) fn enter_command_line(&mut self, count: Option<Count>) {
        self.command_line.clear();
        if self.visual.is_some() {
            // The command applies to the lines of the selection (`:help v_:`).
            self.leave_visual_quietly();
            self.command_line.push_str("'<,'>");
        } else if let Some(count) = count {
            if count.get() == 1 {
                self.command_line.push('.');
            } else {
                self.command_line
                    .push_str(&format!(".,.+{}", count.get() - 1));
            }
        }
        self.mode = Mode::CommandLine;
        self.begin_command_line();
        self.redraw = true;
    }

    /// Runs the command line that was entered.
    pub(super) fn run_command_line(&mut self) {
        let line = std::mem::take(&mut self.command_line);
        self.mode = Mode::Normal;
        if !line.trim().is_empty() {
            let sensitive = self.in_skip_listed_buffer();
            self.registers.set_last_command(&line, sensitive);
        }
        self.run_ex(&line);
        self.return_to_insert();
        self.after_command();
    }

    /// Pastes the first line of `text` into the command line at the cursor. A paste that
    /// would make the command line longer than `MAX_COMMAND_LINE` is refused whole, so that
    /// a cut-off command is never run.
    pub(super) fn paste_command_line(&mut self, text: &str) {
        let first_line = text.split(['\n', '\r']).next().unwrap_or("");
        self.cmdline.completion = None;
        self.insert_command_text(first_line);
    }

    pub(super) fn leave_command_line(&mut self) {
        self.command_line.clear();
        self.mode = Mode::Normal;
        self.return_to_insert();
    }

    /// A command line entered with `<C-o>:` returns to Insert mode (`:help i_CTRL-O`).
    fn return_to_insert(&mut self) {
        if self.mode == Mode::Normal && self.insert.is_some() && self.exit.is_none() {
            self.resume_insert();
        }
    }

    /// `:q`, `:q!` (`:help :quit`): closes the current window, or exits if it is the last
    /// one. Closing a window whose buffer has changes that no other window shows needs `!` or
    /// 'hidden' (E37); with `!` those changes are discarded. Exiting needs `!` while the
    /// current buffer has changes and 'hidden' is off (E37), and stops while any buffer has
    /// changes (E37 and E162), even with `!` for a buffer no window shows, as in Vim's
    /// `ex_quit()`.
    pub(super) fn quit(&mut self, force: bool) {
        let buffer = self.window.buffer();
        let hidden = self.flag_option(OptionId::Hidden);
        // The file tree is a panel, not a window to keep: quitting the last other window of
        // a tab page closes the tab page, or quits guru, as if the tree were not there.
        let trees_alone = self.window_total() > 1 && self.only_trees_besides_current();
        if trees_alone && self.tab_count() > 1 && (force || hidden || !self.needs_hiding(buffer)) {
            self.close_tree_windows_here();
        }
        if self.window_total() > 1 && !(trees_alone && self.tab_count() == 1) {
            if !force && !hidden && self.needs_hiding(buffer) {
                self.error("E37: No write since last change (add ! to override)");
                return;
            }
            let leave = if force || !hidden {
                Leave::Unload
            } else {
                Leave::Hide
            };
            self.close_window(self.window_id(), leave);
            return;
        }
        let modified = self.buffers.get(buffer).is_some_and(Buffer::is_modified);
        if !force && !hidden && modified {
            self.error("E37: No write since last change (add ! to override)");
            return;
        }
        if self.check_changed_any(force, true) {
            return;
        }
        self.exit = Some(ExitStatus::SUCCESS);
        self.effects.push(Effect::Exit(ExitStatus::SUCCESS));
    }

    /// `:{N}q[uit][!]` (`:help :quit`): closes window N of the tab page, or exits if it is
    /// the last window, with the same checks as `:q`.
    pub(super) fn quit_window(&mut self, number: usize, force: bool) {
        let ids = self.window_ids();
        let Some(&id) = ids.get(number.clamp(1, ids.len().max(1)) - 1) else {
            return;
        };
        if id == self.window_id() || self.window_total() == 1 {
            self.quit(force);
            return;
        }
        let Some(buffer) = self.window_by_id(id).map(Window::buffer) else {
            return;
        };
        let hidden = self.flag_option(OptionId::Hidden);
        if !force && !hidden && self.needs_hiding(buffer) {
            self.error("E37: No write since last change (add ! to override)");
            return;
        }
        let leave = if force || !hidden {
            Leave::Unload
        } else {
            Leave::Hide
        };
        self.close_window(id, leave);
    }

    /// Shows E37 and E162 if a buffer has changes, and makes it current, as Vim's
    /// `check_changed_any()` does. The current buffer comes first, then the buffers of the
    /// current tab page's windows, of the other tab pages' windows, and then the rest; with
    /// `only_hidden`, only buffers no window shows count. A window showing the buffer becomes
    /// current, or else the current window shows it, unloading the buffer it showed if
    /// `unload` is given (discarding its changes) or 'hidden' would.
    fn check_changed_any(&mut self, only_hidden: bool, unload: bool) -> bool {
        let changed = |editor: &Self, b: BufferId| {
            editor.buffers.get(b).is_some_and(Buffer::is_modified)
                && (!only_hidden || editor.windows_showing(b) == 0)
        };
        let current = self.window.buffer();
        let in_windows = self.all_windows().map(Window::buffer).collect::<Vec<_>>();
        let found = std::iter::once(current)
            .chain(in_windows)
            .chain(self.buffers.iter().map(|(id, _)| id))
            .find(|&b| changed(self, b));
        let Some(buffer) = found else {
            return false;
        };
        // The tree's window shows only the tree.
        if !self.go_to_buffer_window(buffer) && self.leave_tree_window() {
            let current = self.window.buffer();
            let leave = if unload
                || !(self.flag_option(OptionId::Hidden)
                    || self.buffers.get(current).is_some_and(Buffer::is_modified))
            {
                Leave::Unload
            } else {
                Leave::Hide
            };
            self.show_buffer(buffer, leave, ReturnColumn::LineStart);
        }
        let name = self
            .buffers
            .get(buffer)
            .map(|b| self.buffer_name(b))
            .unwrap_or_default();
        self.error("E37: No write since last change");
        self.error(format!(
            "E162: No write since last change for buffer \"{name}\""
        ));
        true
    }

    /// `:qa`, `:qa!` (`:help :qall`): exits, unless a buffer has changes and `force` is not
    /// given (E37 and E162).
    pub(super) fn quit_all(&mut self, force: bool) {
        if !force && self.check_changed_any(false, false) {
            return;
        }
        self.exit = Some(ExitStatus::SUCCESS);
        self.effects.push(Effect::Exit(ExitStatus::SUCCESS));
    }

    /// `ZZ`: writes the buffer if it changed, then exits (`:help ZZ`).
    pub(super) fn write_quit(&mut self) {
        self.run_ex("xit");
    }
}
