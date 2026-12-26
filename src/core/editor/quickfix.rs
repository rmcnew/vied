//! Quickfix and location lists in the editor (plan M4.1, design §15, `:help quickfix`).
//!
//! The editor keeps one [`ListStack`] for the quickfix list and one for each window that has
//! a location list; a window split from one gets a copy, as in Vim. When a window closes, its
//! location list stays while a window still shows it (its location list window, or the output
//! of a job that fills it); from that window, the window an entry opens in takes the list if
//! it has none, as in Vim's `qf_goto_win_with_ll_file()`. The list commands
//! (`:cc`, `:cnext`, `:colder`, `:clist`, ...) work on the current list of a stack, the way
//! Vim's `qf_jump()` and its relatives do.
//!
//! A list is shown in a buffer of kind [`BufferKind::Quickfix`], one per list target, whose
//! lines are the entries as Vim's quickfix window shows them; it is brought up to date when
//! the list changes, by adding lines while a job adds entries. The window that shows it opens
//! below the last window (the quickfix list) or below the current window (a location list),
//! ten lines high. That window is the list's "slot": the output of a job that fills the list
//! is shown there while it runs (see `jobs`), and `:cclose` closes it whichever it shows.
//!
//! `:cdo` and `:cfdo` go to the first entry of their range and run a command there, then go
//! on as `:cnext` (or `:cnfile`) would in the list that is current then, as Vim's
//! `ex_listdo()` does, until they have run the command as many times as the list had entries
//! when they started; failing to go to an entry ends the run, a failing command does not.
//! Going to an entry whose file has not been read waits for it, and the next entry waits for
//! the command to finish: a write it starts (`:update`), a question it asks (`:s///c`), a job
//! (`:grep`), or a command that runs commands. Typed keys wait for files, writes, and jobs,
//! and `CTRL-C` stops the run. Each run is a frame of the commands that run commands (see
//! `global`), so that `:cdo` can run inside `:g`, `:normal`, or another `:cdo`.

use std::collections::HashSet;

use crate::core::buffer::{Buffer, BufferId, BufferKind, LoadState};
use crate::core::edit::Mode;
use crate::core::event::Effect;
use crate::core::ex::{ExError, ListJump, ListKind};
use crate::core::keymap::{Key, KeyInput};
use crate::core::layout::{Direction, WindowId};
use crate::core::location::Location;
use crate::core::options::LocalOptions;
use crate::core::quickfix::{
    ColumnUnits, Entry, EntryKind, ListStack, QuickfixError, QuickfixList, Step, jump_message,
};
use crate::core::text::{ByteCol, LineIdx, Position, Text};
use crate::core::theme::Group;

use super::Editor;
use super::buflist::ReturnColumn;
use super::excmd::ExCall;
use super::windows::Leave;

/// The height of a list window opened without one (`:help :copen`).
pub(super) const LIST_HEIGHT: usize = 10;

/// The list that a command, a list window, or a job uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum ListTarget {
    /// The quickfix list.
    Quickfix,
    /// The location list of a window.
    Location(WindowId),
}

/// What a list buffer shows of its list, so that it can be brought up to date by adding
/// lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ListBuffer {
    /// The list it shows.
    pub(super) target: ListTarget,
    /// The id of the list whose entries it shows, if there is one.
    list: Option<u64>,
    /// How many of the list's entries it shows.
    shown: usize,
    /// The current entry when the cursors were last put on it.
    index: usize,
}

/// A `:cdo` or `:cfdo` that runs (Vim's `ex_listdo()`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ListRun {
    /// Its number among the commands that run commands (see `global`).
    pub(super) seq: u64,
    /// Its code is running.
    pub(super) executing: bool,
    /// `:cdo` or `:ldo`: each step uses the current list of that kind in the current window.
    kind: ListKind,
    /// `:cfdo`: it goes to the first valid entry of each file.
    files: bool,
    /// The number of valid entries (or files) its list had when it started.
    size: usize,
    /// The last of them in its range, from 1.
    last: usize,
    /// How far it has got, from 1: the first of its range, less one, plus the number of
    /// times it has run the command (Vim's `i`).
    count: usize,
    /// The command to run at each.
    command: String,
    /// `:cdo!`: going to an entry may abandon a buffer with changes.
    force: bool,
    /// A command it ran failed.
    failed: bool,
    phase: RunPhase,
}

/// What a `:cdo` does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunPhase {
    /// Go to this entry of the current list.
    Jump(usize),
    /// Wait for the file of the entry gone to, then run the command.
    Load(BufferId),
    /// Run the command at the entry gone to.
    Command,
    /// Wait for the command to finish, then go to the next entry.
    After,
}

/// Where the cursor goes in a buffer gone to from a list, once its file has been read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EntryPosition {
    buffer: BufferId,
    line: usize,
    col: usize,
    units: ColumnUnits,
    /// The message of the jump, shown after the file's.
    message: String,
}

impl Editor {
    // ---------------------------------------------------------------------------------------
    // Lists.
    // ---------------------------------------------------------------------------------------

    /// Returns the current quickfix list.
    #[must_use]
    pub fn quickfix_list(&self) -> Option<&QuickfixList> {
        self.quickfix.current()
    }

    /// Returns the quickfix stack (`:help quickfix-error-lists`).
    #[must_use]
    pub fn quickfix_stack(&self) -> &ListStack {
        &self.quickfix
    }

    /// Returns the current location list of the current window: its own, or, in a location
    /// list window, the list it shows.
    #[must_use]
    pub fn location_list(&self) -> Option<&QuickfixList> {
        self.list_stack(self.list_target(ListKind::Location))
            .and_then(ListStack::current)
    }

    /// Adds a list of `entries` titled `title` to the quickfix stack, as Vim's `setqflist()`
    /// with action `' '` does: it becomes the current list, its first entry current, and the
    /// cursor stays where it is. The quickfix window, if open, shows it.
    pub fn set_quickfix_list(&mut self, title: &str, entries: Vec<Entry>) {
        self.set_list(ListTarget::Quickfix, title, entries);
    }

    /// Adds a list to the current window's location list stack, as
    /// [`Editor::set_quickfix_list`] adds one to the quickfix stack; the window gets a
    /// location list if it has none.
    pub fn set_location_list(&mut self, title: &str, entries: Vec<Entry>) {
        let target = self.list_target(ListKind::Location);
        self.set_list(target, title, entries);
    }

    /// Adds a list to a stack, making the stack if it is a window's first location list.
    /// Returns the list's id.
    pub(super) fn set_list(&mut self, target: ListTarget, title: &str, entries: Vec<Entry>) -> u64 {
        let stack = match target {
            ListTarget::Quickfix => &mut self.quickfix,
            ListTarget::Location(id) => self.location_lists.entry(id).or_default(),
        };
        let id = stack.push(title, entries);
        self.sync_list_buffers(target);
        self.redraw = true;
        id
    }

    /// The list `kind` names in the current window: the quickfix list, or the window's
    /// location list; in a location list window (or the window of a job that fills one),
    /// the list it shows.
    pub(super) fn list_target(&self, kind: ListKind) -> ListTarget {
        match kind {
            ListKind::Quickfix => ListTarget::Quickfix,
            ListKind::Location => match self.buffer_list_target(self.window.buffer()) {
                Some(target @ ListTarget::Location(_)) => target,
                _ => ListTarget::Location(self.window_id()),
            },
        }
    }

    /// The list a buffer shows: a list buffer's, or the one the job whose output it shows
    /// fills.
    pub(super) fn buffer_list_target(&self, buffer: BufferId) -> Option<ListTarget> {
        self.list_buffers
            .get(&buffer)
            .map(|b| b.target)
            .or_else(|| self.job_of_buffer(buffer).map(|job| job.target))
    }

    /// Returns a list stack; a window without a location list has none.
    pub(super) fn list_stack(&self, target: ListTarget) -> Option<&ListStack> {
        match target {
            ListTarget::Quickfix => Some(&self.quickfix),
            ListTarget::Location(id) => self.location_lists.get(&id),
        }
    }

    /// Returns a list stack for changing.
    pub(super) fn list_stack_mut(&mut self, target: ListTarget) -> Option<&mut ListStack> {
        match target {
            ListTarget::Quickfix => Some(&mut self.quickfix),
            ListTarget::Location(id) => self.location_lists.get_mut(&id),
        }
    }

    /// The list a command of kind `kind` uses, or `None` with E776 for a window without a
    /// location list.
    fn command_target(&mut self, kind: ListKind) -> Option<ListTarget> {
        let target = self.list_target(kind);
        if self.list_stack(target).is_none() {
            self.error(QuickfixError::NoLocationList.to_string());
            return None;
        }
        Some(target)
    }

    /// The current list of `target`, if it has entries; otherwise `None`, with E42.
    fn nonempty_list(&mut self, target: ListTarget) -> Option<&QuickfixList> {
        if self
            .list_stack(target)
            .and_then(ListStack::current)
            .is_none_or(QuickfixList::is_empty)
        {
            self.error(QuickfixError::NoErrors.to_string());
            return None;
        }
        self.list_stack(target).and_then(ListStack::current)
    }

    /// Returns `true` if the current list of `target` has entries; otherwise shows E42.
    fn has_entries(&mut self, target: ListTarget) -> bool {
        self.nonempty_list(target).is_some()
    }

    /// The addresses of a list command's range, as (current, last): the entries of `:cc`
    /// (`ADDR_QUICKFIX`), or for `:cdo` the valid entries or, with `files`, the files with
    /// valid entries (`ADDR_QUICKFIX_VALID`).
    pub(super) fn list_addresses(
        &self,
        kind: ListKind,
        valid_only: Option<bool>,
    ) -> (usize, usize) {
        let Some(list) = self
            .list_stack(self.list_target(kind))
            .and_then(ListStack::current)
        else {
            return (0, 0);
        };
        match valid_only {
            None => (list.index() + 1, list.len()),
            Some(files) => {
                let items = run_items(list, files);
                let current = items
                    .iter()
                    .rposition(|&i| i <= list.index())
                    .map_or(1, |n| n + 1);
                (current, items.len())
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // Commands.
    // ---------------------------------------------------------------------------------------

    /// `:cc`, `:cnext`, `:cfirst`, and their relatives (`:help :cc`).
    pub(super) fn ex_list_jump(&mut self, call: &ExCall, kind: ListKind, jump: ListJump) {
        let Some(target) = self.command_target(kind) else {
            return;
        };
        let count = (call.addr_count > 0).then_some(call.line2);
        if jump == ListJump::Nth && count == Some(0) {
            self.ex_error(&ExError::InvalidRange);
            return;
        }
        let Some(list) = self.nonempty_list(target) else {
            return;
        };
        let index = match jump {
            ListJump::Nth => list.nth(count.unwrap_or(0)),
            ListJump::First => list.nth(count.unwrap_or(1)),
            ListJump::Last => list.nth(count.unwrap_or(list.len())),
            ListJump::Next => list.step(Step::Next, count.unwrap_or(1)),
            ListJump::Previous => list.step(Step::Previous, count.unwrap_or(1)),
            ListJump::NextFile => list.step(Step::NextFile, count.unwrap_or(1)),
            ListJump::PreviousFile => list.step(Step::PreviousFile, count.unwrap_or(1)),
        };
        match index {
            Ok(index) => {
                let _ = self.go_to_entry(target, index, call.command.bang);
            }
            Err(error) => self.error(error.to_string()),
        }
    }

    /// `:copen [height]` and `:lopen` (`:help :copen`): opens the list's window, or goes to
    /// it, with the cursor on the current entry.
    pub(super) fn ex_list_open(&mut self, call: &ExCall, kind: ListKind) {
        let Some(target) = self.command_target(kind) else {
            return;
        };
        let height = (call.addr_count > 0).then_some(call.line2.max(1));
        let buffer = self.list_buffer(target);
        let previous = self.window_id();
        let Some(id) = self.open_list_window(target, buffer, height) else {
            return;
        };
        self.enter_window(id);
        if previous != id {
            // `CTRL-W p` goes back to where `:copen` was typed (Vim's qf_open_new_cwindow()).
            self.tab.previous = Some(previous);
        }
        self.place_list_cursors(buffer);
    }

    /// `:cclose` and `:lclose`: closes the list's window in this tab page, whether it shows
    /// the list or a job's output.
    pub(super) fn ex_list_close(&mut self, kind: ListKind) {
        let target = self.list_target(kind);
        if let Some(id) = self.list_window(target) {
            let _ = self.close_window(id, Leave::Hide);
        }
    }

    /// `:cwindow` and `:lwindow` (`:help :cwindow`): opens the list's window when the list
    /// has valid entries, and closes it when it has none.
    pub(super) fn ex_list_window(&mut self, call: &ExCall, kind: ListKind) {
        let Some(target) = self.command_target(kind) else {
            return;
        };
        let valid = self
            .list_stack(target)
            .and_then(ListStack::current)
            .is_some_and(|l| l.entries().iter().any(|e| e.valid));
        match (valid, self.list_window(target)) {
            (true, None) => self.ex_list_open(call, kind),
            (true, Some(id)) => self.show_list_in(id, target),
            (false, Some(id)) => {
                let _ = self.close_window(id, Leave::Hide);
            }
            (false, None) => {}
        }
    }

    /// `:colder` and `:cnewer` (`:help :colder`).
    pub(super) fn ex_list_age(&mut self, call: &ExCall, kind: ListKind, older: bool) {
        let Some(target) = self.command_target(kind) else {
            return;
        };
        let count = if call.addr_count > 0 { call.line2 } else { 1 };
        let result = self
            .list_stack_mut(target)
            .map(|stack| stack.age(older, count));
        self.sync_list_buffers(target);
        match result {
            Some(Err(error)) => self.error(error.to_string()),
            _ => {
                let message = self.list_stack(target).map(ListStack::message);
                if let Some(message) = message {
                    self.info(message);
                }
            }
        }
    }

    /// `:clist [from] [, [to]]`, `:clist +{count}`, and `:clist!` (`:help :clist`): lists the
    /// valid entries, or all of them with `!`.
    pub(super) fn ex_list_show(&mut self, call: &ExCall, kind: ListKind) {
        let Some(target) = self.command_target(kind) else {
            return;
        };
        if !self.has_entries(target) {
            return;
        }
        let Some(list) = self.list_stack(target).and_then(ListStack::current) else {
            return;
        };
        let args = call.command.args.trim();
        let Some((from, to)) = list_range(args, list.len(), list.index() + 1) else {
            self.ex_error(&ExError::TrailingCharacters {
                args: args.to_string(),
            });
            return;
        };
        let all = call.command.bang;
        let lines = list
            .entries()
            .iter()
            .enumerate()
            .filter(|&(i, entry)| (entry.valid || all) && (from..=to).contains(&(i + 1)))
            .map(|(i, entry)| {
                let file = entry.location.as_ref().map(|l| self.location_name(l));
                entry.list_line(i + 1, file.as_deref())
            })
            .collect();
        self.show_output(lines);
    }

    /// `:cdo {cmd}` and `:cfdo {cmd}` (`:help :cdo`): goes to each valid entry, or to the
    /// first valid entry of each file, in the range, and runs `{cmd}` there, as Vim's
    /// `ex_listdo()` does. Without `!`, the current buffer must be one that can be left
    /// (E37). Without a list, or without valid entries, it does nothing.
    pub(super) fn ex_list_do(&mut self, call: &ExCall, kind: ListKind, files: bool) {
        let force = call.command.bang;
        if !self.can_abandon(force) {
            self.error("E37: No write since last change (add ! to override)");
            return;
        }
        let Some(list) = self
            .list_stack(self.list_target(kind))
            .and_then(ListStack::current)
        else {
            return;
        };
        let items = run_items(list, files);
        let first = if call.addr_count == 0 {
            1
        } else {
            call.line1.max(1)
        };
        let Some(&index) = items.get(first - 1) else {
            return;
        };
        let size = items.len();
        let seq = self.next_frame_seq();
        self.list_runs.push(ListRun {
            seq,
            executing: false,
            kind,
            files,
            size,
            last: if call.addr_count == 0 {
                size
            } else {
                call.line2
            },
            count: first - 1,
            command: call.command.args.clone(),
            force,
            failed: false,
            phase: RunPhase::Jump(index),
        });
        self.continue_list_run();
    }

    // ---------------------------------------------------------------------------------------
    // Going to entries.
    // ---------------------------------------------------------------------------------------

    /// Goes to entry `index` of the current list of `target`, as Vim's `qf_jump()` does: makes
    /// it current, opens its file (from a list window, in another window), and puts the
    /// cursor on its line and column. Returns `false` if its file could not be opened.
    pub(super) fn go_to_entry(&mut self, target: ListTarget, index: usize, force: bool) -> bool {
        let Some(list) = self.list_stack(target).and_then(ListStack::current) else {
            return false;
        };
        let count = list.len();
        let Some(entry) = list.entries().get(index).cloned() else {
            return false;
        };
        let target = if self.in_list_window() {
            match self.window_for_entry(target, entry.location.as_ref()) {
                Some(target) => target,
                None => return false,
            }
        } else {
            target
        };
        let here = entry.location.is_none()
            || self.current_buffer().and_then(Buffer::location) == entry.location.as_ref();
        if here {
            self.set_pcmark();
        } else if let Some(location) = entry.location.clone()
            && !self.open_location_with(location, force)
        {
            return false;
        }
        if let Some(list) = self.list_stack_mut(target).and_then(ListStack::current_mut) {
            list.set_index(index);
        }
        self.sync_list_buffers(target);
        let message = jump_message(index + 1, count, &entry);
        let buffer = self.window.buffer();
        if self.buffer_unread(buffer) {
            self.entry_position = Some(EntryPosition {
                buffer,
                line: entry.line,
                col: entry.col,
                units: entry.units,
                message,
            });
        } else {
            self.go_to_entry_line(entry.line, entry.col, entry.units);
            self.info(message);
        }
        self.redraw = true;
        true
    }

    /// Returns `true` while a buffer's file is being read.
    fn buffer_loading(&self, buffer: BufferId) -> bool {
        self.buffers
            .get(buffer)
            .is_some_and(|b| matches!(b.load_state(), LoadState::Loading { .. }))
    }

    /// Returns `true` if a buffer's file is being read or has yet to be.
    fn buffer_unread(&self, buffer: BufferId) -> bool {
        self.buffers.get(buffer).is_some_and(|b| {
            matches!(
                b.load_state(),
                LoadState::Loading { .. } | LoadState::NotLoaded
            )
        })
    }

    /// Puts the cursor where an entry says (Vim's `qf_jump_goto_line()`): on its line, or the
    /// last line if the file is shorter, or the same line without one; on its column, or the
    /// first non-blank without one.
    fn go_to_entry_line(&mut self, line: usize, col: usize, units: ColumnUnits) {
        let last = self.line_count();
        let line = if line > 0 {
            LineIdx::new(line.min(last) - 1)
        } else {
            self.window.cursor().line
        };
        if col > 0 {
            let col = self.byte_column(line, col - 1, units);
            self.set_cursor_position(Position::new(line, ByteCol::new(col)));
        } else {
            self.move_to_line(line, true);
        }
    }

    /// The byte column of column `col` (from 0) on `line` of the current buffer, which
    /// counts `units`.
    pub(super) fn byte_column(&self, line: LineIdx, col: usize, units: ColumnUnits) -> usize {
        match units {
            ColumnUnits::Bytes => col,
            ColumnUnits::Utf16 => self.text().and_then(|t| t.line(line)).map_or(col, |l| {
                crate::core::lsp::position::Utf16Col::new(u32::try_from(col).unwrap_or(u32::MAX))
                    .to_byte_col(&l.to_string())
            }),
        }
    }

    /// A file gone to from a list was read: the cursor goes to the entry's place, and the
    /// jump's message is shown again after the file's.
    pub(super) fn go_to_entry_position(&mut self, buffer: BufferId) {
        let Some(position) = self.entry_position.take_if(|p| p.buffer == buffer) else {
            return;
        };
        if self.window.buffer() == buffer {
            self.go_to_entry_line(position.line, position.col, position.units);
            self.cursor_placed();
            self.info(position.message);
        }
    }

    /// The file of `buffer` could not be read: the place an entry gave for it is forgotten.
    pub(super) fn forget_entry_position(&mut self, buffer: BufferId) {
        self.entry_position.take_if(|p| p.buffer == buffer);
    }

    /// Returns `true` if the current window shows a list or a job's output.
    pub(super) fn in_list_window(&self) -> bool {
        self.is_list_window(self.window.buffer())
    }

    /// Returns `true` if `buffer` is a list buffer or the output of a job that `:Job` keeps.
    pub(super) fn keeps_list_buffer(&self, buffer: BufferId) -> bool {
        self.list_buffers.contains_key(&buffer) || self.jobs.iter().any(|job| job.buffer == buffer)
    }

    /// Returns `true` if `buffer` is a list buffer or shows a job's output.
    fn is_list_window(&self, buffer: BufferId) -> bool {
        self.list_buffers.contains_key(&buffer)
            || self
                .buffers
                .get(buffer)
                .is_some_and(|b| b.kind() == BufferKind::Job)
    }

    /// From a list window, makes the window that an entry opens in current, as Vim's
    /// `qf_jump_open_window()` chooses it: for a location list, the window it belongs to (see
    /// [`Editor::window_for_orphan_entry`] when that window is not in this tab page);
    /// otherwise the nearest window before the list window that shows the entry's file, or
    /// else the nearest one that shows a file or no file, or else a new window above the list
    /// window. Returns the list to use from there (a window may have taken it), or `None` if
    /// no window could be made.
    fn window_for_entry(
        &mut self,
        target: ListTarget,
        location: Option<&Location>,
    ) -> Option<ListTarget> {
        let ids = self.window_ids();
        if let ListTarget::Location(owner) = target {
            if ids.contains(&owner) {
                return self.enter_window(owner).then_some(target);
            }
            return self.window_for_orphan_entry(owner, location);
        }
        let current = self.window_id();
        let pos = ids.iter().position(|&id| id == current).unwrap_or(0);
        let n = ids.len();
        let mut usable = None;
        for step in 1..n {
            let Some(&id) = ids.get((pos + n - step) % n) else {
                continue;
            };
            let Some(buffer) = self
                .window_by_id(id)
                .and_then(|w| self.buffers.get(w.buffer()))
            else {
                continue;
            };
            if location.is_some() && buffer.location() == location {
                return self.enter_window(id).then_some(target);
            }
            if usable.is_none() && matches!(buffer.kind(), BufferKind::File | BufferKind::Scratch) {
                usable = Some(id);
            }
        }
        let entered = match usable {
            Some(id) => self.enter_window(id),
            None => self.split_window_at(Direction::Column, None, None, Some(false)),
        };
        entered.then_some(target)
    }

    /// The nearest window before the current one, going round from the last, that shows a
    /// file or no file.
    pub(super) fn usable_window_before(&self) -> Option<WindowId> {
        let ids = self.window_ids();
        let current = self.window_id();
        let pos = ids.iter().position(|&id| id == current).unwrap_or(0);
        let n = ids.len();
        (1..n)
            .filter_map(|step| ids.get((pos + n - step) % n).copied())
            .find(|&id| {
                self.window_by_id(id)
                    .and_then(|w| self.buffers.get(w.buffer()))
                    .is_some_and(|b| matches!(b.kind(), BufferKind::File | BufferKind::Scratch))
            })
    }

    /// From the window of a location list whose window `owner` is gone (or is in another tab
    /// page), makes the window an entry opens in current, as Vim's
    /// `qf_jump_to_usable_window()` and `qf_goto_win_with_ll_file()` choose it: a new window
    /// above the list window when no window of this tab page shows a file or no file, or the
    /// list window is the only one; otherwise the first window that shows the entry's file,
    /// or else the nearest window before the list window, going round from the last, that
    /// shows a file or no file. That window takes the list as its location list if it has
    /// none of its own. Returns the list to use from there, or `None` if no window could be
    /// made.
    fn window_for_orphan_entry(
        &mut self,
        owner: WindowId,
        location: Option<&Location>,
    ) -> Option<ListTarget> {
        let ids = self.window_ids();
        let usable = |editor: &Self, id: WindowId| {
            editor
                .window_by_id(id)
                .and_then(|w| editor.buffers.get(w.buffer()))
                .is_some_and(|b| matches!(b.kind(), BufferKind::File | BufferKind::Scratch))
        };
        let chosen = if ids.len() == 1 || !ids.iter().any(|&id| usable(self, id)) {
            None
        } else {
            let showing = location.and_then(|location| {
                ids.iter().copied().find(|&id| {
                    self.window_by_id(id)
                        .and_then(|w| self.buffers.get(w.buffer()))
                        .is_some_and(|b| b.location() == Some(location))
                })
            });
            showing.or_else(|| {
                let current = self.window_id();
                let pos = ids.iter().position(|&id| id == current).unwrap_or(0);
                let n = ids.len();
                (1..n)
                    .filter_map(|step| ids.get((pos + n - step) % n).copied())
                    .find(|&id| usable(self, id))
            })
        };
        let entered = match chosen {
            Some(id) => self.enter_window(id),
            None => self.split_window_at(Direction::Column, None, None, Some(false)),
        };
        if !entered {
            return None;
        }
        let window = self.window_id();
        if !self.location_lists.contains_key(&window) && !self.window_exists(owner) {
            self.adopt_location_list(owner, window);
            return Some(ListTarget::Location(window));
        }
        Some(ListTarget::Location(owner))
    }

    /// Makes the location list of window `from`, which is gone, the location list of window
    /// `to`, with the buffers that show it and the jobs that fill it (Vim's
    /// `win_set_loclist()`).
    pub(super) fn adopt_location_list(&mut self, from: WindowId, to: WindowId) {
        let Some(stack) = self.location_lists.remove(&from) else {
            return;
        };
        self.location_lists.insert(to, stack);
        let (old, new) = (ListTarget::Location(from), ListTarget::Location(to));
        for state in self.list_buffers.values_mut() {
            if state.target == old {
                state.target = new;
            }
        }
        for job in &mut self.jobs {
            if job.target == old {
                job.target = new;
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // List windows and buffers.
    // ---------------------------------------------------------------------------------------

    /// The window of the current tab page that shows `target`'s list, or the output of a
    /// job that fills it.
    pub(super) fn list_window(&self, target: ListTarget) -> Option<WindowId> {
        self.window_ids().into_iter().find(|&id| {
            self.window_by_id(id)
                .is_some_and(|w| self.buffer_list_target(w.buffer()) == Some(target))
        })
    }

    /// Returns the buffer that shows `target`'s list, making it if there is none.
    pub(super) fn list_buffer(&mut self, target: ListTarget) -> BufferId {
        let existing = self
            .list_buffers
            .iter()
            .find(|(id, b)| b.target == target && self.buffers.contains_key(**id))
            .map(|(id, _)| *id);
        if let Some(buffer) = existing {
            // Its lines are made again if it was unloaded (`:bdelete`).
            self.sync_list_buffer(buffer, false);
            return buffer;
        }
        let buffer = self.add_buffer(None, None);
        self.list_buffers.insert(
            buffer,
            ListBuffer {
                target,
                list: None,
                shown: 0,
                index: 0,
            },
        );
        self.sync_list_buffer(buffer, true);
        buffer
    }

    /// Opens a window for `target` that shows `buffer` (its list, or a job's output), or
    /// shows `buffer` in the window it has in this tab page already; `height` resizes it.
    /// The quickfix window opens below the last window and a location list window below the
    /// current one (Vim's `qf_open_new_cwindow()`). The current window stays current unless
    /// the window is opened from it. Returns the window.
    pub(super) fn open_list_window(
        &mut self,
        target: ListTarget,
        buffer: BufferId,
        height: Option<usize>,
    ) -> Option<WindowId> {
        if let Some(id) = self.list_window(target) {
            let _ = self.with_window(id, |editor| {
                if editor.window.buffer() != buffer {
                    editor.show_buffer(buffer, Leave::Hide, ReturnColumn::LineStart);
                }
                if let Some(height) = height {
                    let status = editor.status_lines();
                    let _ = editor
                        .tab
                        .layout
                        .set_size(id, Direction::Column, height, status);
                }
            });
            self.layout();
            return Some(id);
        }
        let previous = self.window_id();
        if target == ListTarget::Quickfix
            && let Some(&last) = self.window_ids().last()
        {
            self.enter_window(last);
        }
        let height = height.unwrap_or(LIST_HEIGHT);
        if !self.split_window_at(Direction::Column, Some(height), None, Some(true)) {
            self.enter_window(previous);
            return None;
        }
        let id = self.window_id();
        // The split gave the new window a copy of the location list; the list window shows
        // the one it belongs to instead.
        self.location_lists.remove(&id);
        // Nor does it keep the local option values of the window it was split from: as in
        // Vim, where a buffer new to a window gets the global values ('list', 'number', and
        // the rest that `:setlocal` set stay with the file's window).
        *self.window.options_mut() = LocalOptions::default();
        self.show_buffer(buffer, Leave::Hide, ReturnColumn::LineStart);
        self.enter_window(previous);
        self.layout();
        Some(id)
    }

    /// Makes window `id`, the slot of `target`, show the list rather than a job's output.
    pub(super) fn show_list_in(&mut self, id: WindowId, target: ListTarget) {
        let buffer = self.list_buffer(target);
        let shown = self.window_by_id(id).map(|w| w.buffer());
        if shown != Some(buffer) {
            let _ = self.with_window(id, |editor| {
                editor.show_buffer(buffer, Leave::Hide, ReturnColumn::LineStart);
            });
            self.place_list_cursors(buffer);
        }
    }

    /// Brings every buffer that shows `target`'s list up to date.
    pub(super) fn sync_list_buffers(&mut self, target: ListTarget) {
        let buffers: Vec<BufferId> = self
            .list_buffers
            .iter()
            .filter(|(_, b)| b.target == target)
            .map(|(id, _)| *id)
            .collect();
        for buffer in buffers {
            self.sync_list_buffer(buffer, false);
        }
    }

    /// A list buffer was unloaded and its lines are gone: the next update makes them again
    /// (Vim fills the buffer again when its window opens).
    pub(super) fn list_buffer_unloaded(&mut self, buffer: BufferId) {
        if let Some(state) = self.list_buffers.get_mut(&buffer) {
            state.list = None;
            state.shown = 0;
        }
    }

    /// Brings a list buffer up to date with its list: its lines are made again for another
    /// list (or with `rebuild`), and lines are added for entries added since. The cursors of
    /// the windows that show it go to the current entry when it changed.
    fn sync_list_buffer(&mut self, buffer: BufferId, rebuild: bool) {
        let Some(state) = self.list_buffers.get(&buffer).copied() else {
            return;
        };
        let list = self.list_stack(state.target).and_then(ListStack::current);
        let id = list.map(QuickfixList::id);
        let len = list.map_or(0, QuickfixList::len);
        let index = list.map_or(0, QuickfixList::index);
        let prefix = match state.target {
            ListTarget::Quickfix => "[Quickfix List]",
            ListTarget::Location(_) => "[Location List]",
        };
        let name = match list.map(QuickfixList::title) {
            Some(title) if !title.is_empty() => format!("{prefix} {title}"),
            _ => prefix.to_string(),
        };
        let rebuild = rebuild || id != state.list || len < state.shown;
        let from = if rebuild { 0 } else { state.shown };
        let mut text = String::new();
        if let Some(list) = list {
            for entry in list.entries().get(from..).unwrap_or_default() {
                if from > 0 || !text.is_empty() {
                    text.push('\n');
                }
                let file = entry
                    .location
                    .as_ref()
                    .map(|l| self.location_name(l))
                    .unwrap_or_default();
                text.push_str(&entry.window_line(&file));
            }
        }
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        if rebuild {
            buf.set_listing(BufferKind::Quickfix, &name, Text::from(text.as_str()));
        } else {
            buf.append_listing(&text);
            buf.set_listing_name(&name);
        }
        self.list_buffers.insert(
            buffer,
            ListBuffer {
                list: id,
                shown: len,
                index,
                ..state
            },
        );
        if rebuild {
            // The windows of every tab page that show the buffer stay inside its new lines.
            self.clamp_other_windows(buffer);
        }
        if rebuild || index != state.index {
            self.place_list_cursors(buffer);
        }
        self.redraw = true;
    }

    /// Puts the cursor of every window that shows a list buffer on the list's current entry
    /// (Vim's `qf_win_pos_update()`), in every tab page.
    fn place_list_cursors(&mut self, buffer: BufferId) {
        let Some(index) = self.list_buffers.get(&buffer).map(|b| b.index) else {
            return;
        };
        let line = LineIdx::new(index);
        for id in self.window_ids() {
            if self.window_by_id(id).is_some_and(|w| w.buffer() == buffer) {
                let _ = self.with_window(id, |editor| {
                    editor.set_cursor_position(Position::new(line, ByteCol::ZERO));
                });
            }
        }
        // The windows of other tab pages are drawn as they are when their tab page is shown,
        // so each scrolls just enough to show the entry.
        let others = self
            .other_tabs
            .iter_mut()
            .flat_map(|tab| tab.windows.values_mut());
        for window in others.filter(|w| w.buffer() == buffer) {
            window.set_cursor_keep_curswant(Position::new(line, ByteCol::ZERO));
            let height = window.height().max(1);
            let top = window.top_line().get();
            if index < top {
                window.set_top_line(line);
            } else if index >= top + height {
                window.set_top_line(LineIdx::new(index + 1 - height));
            }
        }
    }

    /// The highlights of line `line` of a list buffer, as Vim's `qf.vim` syntax gives them:
    /// the file name (`Directory`), the line and column (`LineNr`), and the kind (`ErrorMsg`
    /// or `WarningMsg`). Each is a byte range of the line; they are in order.
    #[must_use]
    pub fn list_line_styles(
        &self,
        buffer: BufferId,
        line: usize,
    ) -> [Option<(usize, usize, Group)>; 3] {
        let mut styles = [None; 3];
        let Some(state) = self.list_buffers.get(&buffer) else {
            return styles;
        };
        let Some(entry) = self
            .list_stack(state.target)
            .and_then(ListStack::current)
            .filter(|l| Some(l.id()) == state.list)
            .and_then(|l| l.entries().get(line))
        else {
            return styles;
        };
        let Some(text) = self
            .buffers
            .get(buffer)
            .and_then(|b| b.text().line(LineIdx::new(line)))
        else {
            return styles;
        };
        // The first bar follows the file name, which may hold bars of its own; the second is
        // the next one after it.
        let first = entry
            .location
            .as_ref()
            .map_or(0, |l| self.location_name(l).len());
        let mut after = text.bytes().skip(first);
        if after.next() != Some(b'|') {
            return styles;
        }
        let Some(second) = after.position(|b| b == b'|').map(|i| first + 1 + i) else {
            return styles;
        };
        styles[0] = (first > 0).then_some((0, first, Group::Directory));
        let group = match entry.kind {
            EntryKind::Error => Some(Group::ErrorMsg),
            EntryKind::Warning => Some(Group::WarningMsg),
            EntryKind::None | EntryKind::Info | EntryKind::Note => None,
        };
        let label = entry.kind.label().len();
        let numbers_end = match group {
            Some(group) if entry.line > 0 && second > first + label => {
                styles[2] = Some((second + 1 - label, second, group));
                second - label
            }
            _ => second,
        };
        styles[1] = (numbers_end > first + 1).then_some((first + 1, numbers_end, Group::LineNr));
        styles
    }

    /// Returns `true` if `key` is a key a list window takes in Normal mode with no command
    /// pending: `<CR>` in a list window goes to the entry under the cursor, and `CTRL-C` in
    /// a job's window stops the job.
    pub(super) fn list_takes_key(&self, key: KeyInput) -> bool {
        if self.mode != Mode::Normal
            || self.visual.is_some()
            || !self.parser.pending_keys().is_empty()
        {
            return false;
        }
        let buffer = self.window.buffer();
        let modifiers = key.modifiers();
        let enter = key.code() == Key::Enter && !modifiers.ctrl && !modifiers.alt;
        (enter && self.list_buffers.contains_key(&buffer))
            || (key == KeyInput::ctrl('c')
                && self.job_of_buffer(buffer).is_some_and(|j| j.running()))
    }

    /// Runs a key that [`Editor::list_takes_key`] accepted.
    pub(super) fn list_key(&mut self, key: KeyInput) {
        let buffer = self.window.buffer();
        if key == KeyInput::ctrl('c') {
            if let Some(id) = self.job_of_buffer(buffer).map(|j| j.id) {
                self.stop_job(id);
            }
            return;
        }
        let Some(target) = self.list_buffers.get(&buffer).map(|b| b.target) else {
            return;
        };
        let line = self.window.cursor().line.get();
        if self
            .list_stack(target)
            .and_then(ListStack::current)
            .is_some_and(|l| line < l.len())
        {
            let _ = self.go_to_entry(target, line, false);
        }
    }

    /// After a split of the current window into window `id`: the new window gets a copy of
    /// the current window's location list (`:help location-list`).
    pub(super) fn copy_location_list(&mut self, from: WindowId, to: WindowId) {
        if let Some(stack) = self.location_lists.get(&from).cloned() {
            self.location_lists.insert(to, stack);
        }
    }

    /// Forgets the list buffers that were wiped out, and the location lists of windows that
    /// are gone unless a window in some tab page still shows the list (its location list
    /// window, or the output of a job that fills it), as Vim keeps a location list while a
    /// window refers to it. The jobs that fill a list forgotten are stopped, and its buffers
    /// are wiped out.
    pub(super) fn tidy_lists(&mut self) {
        if self.location_lists.is_empty() && self.list_buffers.is_empty() {
            return;
        }
        let buffers = &self.buffers;
        self.list_buffers.retain(|id, _| buffers.contains_key(*id));
        let shown: HashSet<ListTarget> = self
            .all_windows()
            .filter_map(|w| self.buffer_list_target(w.buffer()))
            .collect();
        let gone: Vec<WindowId> = self
            .location_lists
            .keys()
            .copied()
            .filter(|&id| !self.window_exists(id) && !shown.contains(&ListTarget::Location(id)))
            .collect();
        for id in gone {
            self.location_lists.remove(&id);
            let target = ListTarget::Location(id);
            let running: Vec<u64> = self
                .jobs
                .iter_mut()
                .filter(|job| job.target == target && job.running())
                .map(|job| {
                    job.superseded = true;
                    job.id
                })
                .collect();
            for job in running {
                self.effects.push(Effect::StopJob { id: job });
            }
        }
        let orphans: Vec<BufferId> = self
            .list_buffers
            .iter()
            .filter(|(_, b)| self.list_stack(b.target).is_none())
            .map(|(id, _)| *id)
            .collect();
        for buffer in orphans {
            if self.windows_showing(buffer) == 0 {
                self.list_buffers.remove(&buffer);
                self.buffers.remove(buffer);
                self.search.texts.remove(buffer);
            }
        }
    }

    /// Returns `true` if a window with id `id` is in any tab page.
    fn window_exists(&self, id: WindowId) -> bool {
        id == self.tab.current
            || self.tab.windows.contains_key(&id)
            || self
                .other_tabs
                .iter()
                .any(|tab| tab.windows.contains_key(&id))
    }

    // ---------------------------------------------------------------------------------------
    // `:cdo` and `:cfdo`.
    // ---------------------------------------------------------------------------------------

    /// Returns `true` while a `:cdo` waits for a file to be read or written; typed keys
    /// wait with it.
    pub(super) fn list_run_waiting(&self) -> bool {
        self.list_runs.iter().any(|run| match run.phase {
            RunPhase::Load(buffer) => self.buffer_loading(buffer),
            RunPhase::After => self.writing(),
            RunPhase::Jump(_) | RunPhase::Command => false,
        })
    }

    /// Carries the innermost `:cdo` on until it waits or ends.
    pub(super) fn continue_list_run(&mut self) {
        let Some(seq) = self.list_runs.last_mut().map(|run| {
            run.executing = true;
            run.seq
        }) else {
            return;
        };
        while let Some(phase) = self
            .list_runs
            .last()
            .filter(|run| run.seq == seq)
            .map(|run| run.phase)
        {
            match phase {
                RunPhase::Jump(index) => self.list_run_jump(index),
                RunPhase::Load(buffer) => {
                    if self.buffer_loading(buffer) {
                        break;
                    }
                    self.list_run_reached(buffer);
                }
                RunPhase::Command => self.list_run_command(),
                RunPhase::After => {
                    if !self.list_run_next() {
                        break;
                    }
                }
            }
        }
        if let Some(run) = self.list_runs.iter_mut().find(|run| run.seq == seq) {
            run.executing = false;
        }
    }

    fn set_run_phase(&mut self, phase: RunPhase) {
        if let Some(run) = self.list_runs.last_mut() {
            run.phase = phase;
        }
    }

    /// Ends the innermost `:cdo`; a command of it that failed makes it fail.
    fn end_list_run(&mut self) {
        if let Some(run) = self.list_runs.pop() {
            self.failed |= run.failed;
        }
    }

    /// Goes to entry `index` of the current list for a `:cdo`; failing to ends the run.
    fn list_run_jump(&mut self, index: usize) {
        let Some((kind, force)) = self.list_runs.last().map(|run| (run.kind, run.force)) else {
            return;
        };
        let target = self.list_target(kind);
        if !self.go_to_entry(target, index, force) {
            self.end_list_run();
            self.fail();
            return;
        }
        let buffer = self.window.buffer();
        if self.buffer_loading(buffer) {
            self.set_run_phase(RunPhase::Load(buffer));
        } else {
            self.list_run_reached(buffer);
        }
    }

    /// A `:cdo` has gone to an entry in `buffer`, whose file is not being read: its command
    /// runs there, unless the file could not be read. Then the run ends with the read's
    /// error, a deliberate difference from Vim, which runs the command in the empty buffer:
    /// a command there changes nothing that is in the file, and could write the empty text
    /// over it.
    fn list_run_reached(&mut self, buffer: BufferId) {
        let unread = self
            .buffers
            .get(buffer)
            .filter(|b| matches!(b.load_state(), LoadState::Failed | LoadState::NotLoaded))
            .map(Buffer::display_name);
        let Some(name) = unread else {
            self.set_run_phase(RunPhase::Command);
            return;
        };
        self.end_list_run();
        if self.error_unseen {
            // The read's own error is shown.
            self.fail();
        } else {
            self.error(format!("guru: \"{name}\" could not be read"));
        }
    }

    /// Runs a `:cdo`'s command at the entry gone to.
    fn list_run_command(&mut self) {
        let Some(run) = self.list_runs.last_mut() else {
            return;
        };
        run.count += 1;
        run.phase = RunPhase::After;
        let command = run.command.clone();
        self.failed = false;
        self.run_ex(&command);
    }

    /// Once a `:cdo`'s command has finished, goes on as Vim's `ex_listdo()` does: the run
    /// ends after as many commands as its list had entries (or the end of its range);
    /// otherwise it goes to the next entry as `:cnext` (`:cnfile` for `:cfdo`) would, in the
    /// list that is current now, and ends with that command's error if it fails. A failing
    /// command does not end the run (`:help :cdo`). Returns `false` while the command has
    /// not finished: it asks a question, writes, runs a job or a shell command, or runs
    /// commands that wait.
    fn list_run_next(&mut self) -> bool {
        let Some(seq) = self.list_runs.last().map(|run| run.seq) else {
            return false;
        };
        if self.frames_wait() || self.innermost_frame().is_some_and(|frame| frame.seq != seq) {
            return false;
        }
        let failed = std::mem::take(&mut self.failed);
        let Some(run) = self.list_runs.last_mut() else {
            return false;
        };
        run.failed |= failed;
        let (count, size, last, kind, files) = (run.count, run.size, run.last, run.kind, run.files);
        if count >= size || count >= last || self.exit.is_some() {
            self.end_list_run();
            return true;
        }
        if self.take_interrupt() {
            self.end_list_run();
            self.error("Interrupted");
            return true;
        }
        let step = match self.list_stack(self.list_target(kind)) {
            None => Err(QuickfixError::NoLocationList),
            Some(stack) => match stack.current() {
                Some(list) if !list.is_empty() => {
                    list.step(if files { Step::NextFile } else { Step::Next }, 1)
                }
                _ => Err(QuickfixError::NoErrors),
            },
        };
        match step {
            Ok(index) => self.set_run_phase(RunPhase::Jump(index)),
            Err(error) => {
                self.end_list_run();
                self.error(error.to_string());
            }
        }
        true
    }
}

/// The entries `:cdo` goes to: the valid ones, or with `files` the first valid entry of
/// each file (a file counts again after entries of another file, as in Vim's
/// `qf_get_valid_size()`).
fn run_items(list: &QuickfixList, files: bool) -> Vec<usize> {
    let mut items = Vec::new();
    let mut last: Option<Option<&Location>> = None;
    for (i, entry) in list.entries().iter().enumerate() {
        if !entry.valid {
            continue;
        }
        let file = entry.location.as_ref();
        if files && last == Some(file) {
            continue;
        }
        last = Some(file);
        items.push(i);
    }
    items
}

/// The entries `:clist` lists, from 1: `[from] [, [to]]`, where a negative number counts
/// back from the last entry (Vim's `get_list_range()`), or `+{count}`, the current entry
/// and `count` more. Returns `None` if `args` is not one of these.
fn list_range(args: &str, len: usize, current: usize) -> Option<(usize, usize)> {
    let len_i = i64::try_from(len).unwrap_or(i64::MAX);
    if let Some(count) = args.strip_prefix('+') {
        let count: usize = if count.is_empty() {
            1
        } else {
            count.trim().parse().ok()?
        };
        return Some((current, current.saturating_add(count)));
    }
    let number = |text: &str| -> Option<(Option<i64>, usize)> {
        let text_start = text.len() - text.trim_start().len();
        let rest = text.get(text_start..)?;
        let digits = rest
            .char_indices()
            .take_while(|&(i, c)| c.is_ascii_digit() || (i == 0 && c == '-'))
            .count();
        if digits == 0 || (digits == 1 && rest.starts_with('-')) {
            return Some((None, text_start));
        }
        Some((rest.get(..digits)?.parse().ok(), text_start + digits))
    };
    let (mut from, mut to) = (1_i64, -1_i64);
    let (first, used) = number(args)?;
    let mut rest = args.get(used..)?.trim_start();
    if let Some(n) = first {
        from = n;
    }
    if let Some(after) = rest.strip_prefix(',') {
        let (second, used) = number(after)?;
        match second {
            Some(n) => to = n,
            None if first.is_none() => return None,
            None => {}
        }
        rest = after.get(used..)?.trim_start();
    } else if let Some(n) = first {
        to = n;
    }
    if !rest.is_empty() {
        return None;
    }
    let resolve = |n: i64| -> usize {
        let n = if n < 0 {
            if -n > len_i { 0 } else { n + len_i + 1 }
        } else {
            n
        };
        usize::try_from(n).unwrap_or(0)
    };
    Some((resolve(from), resolve(to)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::list_range;
    use crate::core::buffer::{BufferKind, FileMetadata, Fingerprint};
    use crate::core::clock::ManualClock;
    use crate::core::editor::tests::{classify, files_config, keys, message_text, printed};
    use crate::core::editor::{Editor, Effect, MessageKind};
    use crate::core::event::{
        Event, LoadFailure, LoadFailureKind, LoadedFile, ServiceMessage, ShellOutcome, WrittenFile,
    };
    use crate::core::location::{EnvPath, Location};
    use crate::core::quickfix::{Entry, EntryKind};
    use crate::core::text::{ByteCol, LineIdx, Position, Text};
    use crate::core::theme::Group;

    /// The text of the test files: each line names its file and number.
    fn file_text(name: &str) -> String {
        (1..=6)
            .map(|n| format!("  {name} line {n} q"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Answers the reads among `effects`, and those they lead to, with [`file_text`].
    fn answer(editor: &mut Editor, effects: Vec<Effect>) -> Vec<Effect> {
        let mut pending = effects;
        let mut others = Vec::new();
        while !pending.is_empty() {
            let mut next = Vec::new();
            for effect in pending {
                let Effect::LoadFile {
                    buffer, location, ..
                } = effect
                else {
                    others.push(effect);
                    continue;
                };
                let name = String::from_utf8_lossy(location.path.file_name().unwrap_or_default())
                    .into_owned();
                let text = file_text(&name);
                let file = LoadedFile {
                    bytes: u64::try_from(text.len()).unwrap_or(0),
                    text: Text::from(text.as_str()),
                    metadata: FileMetadata {
                        end_of_line: true,
                        ..FileMetadata::default()
                    },
                };
                classify(editor, buffer);
                next.extend(editor.handle(Event::Service(ServiceMessage::FileLoaded {
                    buffer,
                    result: Ok(file),
                })));
            }
            pending = next;
        }
        others
    }

    /// Types `notation`, answering the reads it leads to; returns the other effects.
    fn press(editor: &mut Editor, notation: &str) -> Vec<Effect> {
        let effects = keys(editor, notation);
        answer(editor, effects)
    }

    fn location(name: &str) -> Location {
        Location::local(EnvPath::new(format!("/test/{name}")).expect("absolute path"))
    }

    fn entry(name: &str, line: usize, col: usize, text: &str) -> Entry {
        Entry {
            location: Some(location(name)),
            line,
            col,
            kind: EntryKind::None,
            text: text.to_string(),
            valid: true,
            ..Entry::default()
        }
    }

    /// An editor in `/test` editing `a.txt`.
    fn started() -> Editor {
        let mut editor = Editor::new(files_config(), Arc::new(ManualClock::default()));
        let effects = editor.open(vec![location("a.txt")]);
        let _ = answer(&mut editor, effects);
        editor
    }

    /// The entries of the tests: two in `a.txt`, one that is only text, two in `b.txt`.
    fn entries() -> Vec<Entry> {
        vec![
            entry("a.txt", 2, 5, "first"),
            entry("a.txt", 4, 0, "second"),
            Entry::text_only("   not a place"),
            Entry {
                kind: EntryKind::Error,
                ..entry("b.txt", 3, 7, "third")
            },
            Entry {
                kind: EntryKind::Warning,
                ..entry("b.txt", 5, 1, "fourth")
            },
        ]
    }

    fn cursor(editor: &Editor) -> (usize, usize) {
        let pos = editor.window().cursor();
        (pos.line.get() + 1, pos.col.get() + 1)
    }

    fn current_file(editor: &Editor) -> String {
        editor
            .current_buffer()
            .and_then(|b| b.location())
            .map(ToString::to_string)
            .unwrap_or_default()
    }

    fn current_kind(editor: &Editor) -> Option<BufferKind> {
        editor.current_buffer().map(|b| b.kind())
    }

    fn lines(editor: &Editor) -> Vec<String> {
        editor
            .text()
            .map(Text::contents)
            .unwrap_or_default()
            .split('\n')
            .map(str::to_string)
            .collect()
    }

    fn index(editor: &Editor) -> usize {
        editor.quickfix_list().map_or(0, |l| l.index() + 1)
    }

    #[test]
    fn cnext_and_cprevious_skip_entries_that_are_not_places() {
        // `:help :cnext`: "skip entries that are not valid".
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        // Nothing jumps when a list is set, and the first entry is current.
        assert_eq!(cursor(&editor), (1, 3));
        assert_eq!(index(&editor), 1);
        let _ = press(&mut editor, ":cnext<CR>");
        assert_eq!(cursor(&editor), (4, 3), "col 0 goes to the first non-blank");
        assert_eq!(message_text(&editor), "(2 of 5): second");
        let _ = press(&mut editor, ":cnext<CR>");
        assert_eq!(index(&editor), 4, "the entry that is only text is skipped");
        assert_eq!(current_file(&editor), "/test/b.txt");
        assert_eq!(cursor(&editor), (3, 7));
        assert_eq!(message_text(&editor), "(4 of 5) error: third");
        let _ = press(&mut editor, ":5cnext<CR>");
        assert_eq!(
            index(&editor),
            5,
            "a count past the end stops at the last entry"
        );
        assert_eq!(message_text(&editor), "(5 of 5) warning: fourth");
        let _ = press(&mut editor, ":cnext<CR>");
        assert_eq!(message_text(&editor), "E553: No more items");
        assert_eq!(index(&editor), 5);
        let _ = press(&mut editor, ":cprev<CR>");
        assert_eq!(index(&editor), 4);
        let _ = press(&mut editor, ":cNext 9<CR>");
        assert_eq!(index(&editor), 1);
        assert_eq!(current_file(&editor), "/test/a.txt");
        assert_eq!(cursor(&editor), (2, 5));
    }

    #[test]
    fn cc_goes_to_any_entry_clamped_to_the_list() {
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(&mut editor, ":cc 3<CR>");
        assert_eq!(index(&editor), 3, ":cc goes to entries that are not places");
        assert_eq!(message_text(&editor), "(3 of 5): not a place");
        let _ = press(&mut editor, ":99cc<CR>");
        assert_eq!(index(&editor), 5);
        let _ = press(&mut editor, ":0cc<CR>");
        assert_eq!(message_text(&editor), "E16: Invalid range");
        let _ = press(&mut editor, ":cfirst<CR>");
        assert_eq!(index(&editor), 1);
        let _ = press(&mut editor, ":$cc<CR>");
        assert_eq!(index(&editor), 5, "$ is the last entry");
        let _ = press(&mut editor, ":crewind 2<CR>");
        assert_eq!(index(&editor), 2);
        let _ = press(&mut editor, ":clast<CR>");
        assert_eq!(index(&editor), 5);
        let _ = press(&mut editor, ":cfirst 0<CR>");
        assert_eq!(message_text(&editor), "E939: Positive count required");
    }

    #[test]
    fn a_jump_in_the_same_file_is_a_jump_and_another_file_waits_for_its_read() {
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(&mut editor, ":cc 2<CR>");
        let _ = press(&mut editor, "``");
        assert_eq!(
            cursor(&editor),
            (1, 3),
            "`` returns to where the jump started"
        );
        // The file of entry 4 is read before the cursor goes to the entry.
        let effects = keys(&mut editor, ":cc 4<CR>");
        assert!(
            effects.iter().any(|e| matches!(e, Effect::LoadFile { .. })),
            "the file is read"
        );
        let _ = answer(&mut editor, effects);
        assert_eq!(cursor(&editor), (3, 7));
        assert_eq!(message_text(&editor), "(4 of 5) error: third");
    }

    #[test]
    fn list_commands_without_a_list_say_so() {
        let mut editor = started();
        let _ = press(&mut editor, ":cnext<CR>");
        assert_eq!(message_text(&editor), "E42: No Errors");
        let _ = press(&mut editor, ":lnext<CR>");
        assert_eq!(message_text(&editor), "E776: No location list");
        let _ = press(&mut editor, ":lopen<CR>");
        assert_eq!(message_text(&editor), "E776: No location list");
        editor.set_quickfix_list("empty", Vec::new());
        let _ = press(&mut editor, ":cc<CR>");
        assert_eq!(message_text(&editor), "E42: No Errors");
    }

    #[test]
    fn copen_opens_the_list_below_the_last_window_and_enter_goes_to_an_entry() {
        let mut editor = started();
        let _ = press(&mut editor, ":vsplit<CR>");
        let first = editor.window_id();
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(&mut editor, ":copen<CR>");
        assert_eq!(current_kind(&editor), Some(BufferKind::Quickfix));
        assert_eq!(editor.window().height(), 10);
        assert_eq!(
            editor.window_ids().last(),
            Some(&editor.window_id()),
            "below the last window"
        );
        assert_eq!(
            lines(&editor),
            [
                "a.txt|2 col 5| first",
                "a.txt|4| second",
                "||    not a place",
                "b.txt|3 col 7 error| third",
                "b.txt|5 col 1 warning| fourth",
            ]
        );
        assert_eq!(
            editor
                .current_buffer()
                .map(|b| editor.buffer_name(b))
                .unwrap_or_default(),
            "[Quickfix List] :setqflist()"
        );
        // `CTRL-W p` goes back to where `:copen` was typed.
        let list_window = editor.window_id();
        let _ = press(&mut editor, "<C-w>p");
        assert_eq!(editor.window_id(), first);
        let _ = press(&mut editor, ":copen<CR>");
        assert_eq!(
            editor.window_id(),
            list_window,
            ":copen goes to the open window"
        );
        let _ = press(&mut editor, "4j<CR>");
        assert_eq!(current_file(&editor), "/test/b.txt");
        assert_eq!(cursor(&editor), (5, 1));
        assert_eq!(index(&editor), 5);
        assert_ne!(
            editor.window_id(),
            list_window,
            "the file opens in another window"
        );
        // The list window's cursor follows the current entry.
        let _ = press(&mut editor, ":cfirst<CR>");
        let list_cursor = editor
            .window_by_id(list_window)
            .map(|w| w.cursor().line.get());
        assert_eq!(list_cursor, Some(0));
        let _ = press(&mut editor, ":cclose<CR>");
        assert!(editor.window_by_id(list_window).is_none());
        let _ = press(&mut editor, ":copen 4<CR>");
        assert_eq!(editor.window().height(), 4, ":copen takes a height");
    }

    #[test]
    fn a_list_window_alone_opens_entries_in_a_window_above() {
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(&mut editor, ":copen<CR>:only<CR>");
        assert_eq!(editor.window_ids().len(), 1);
        let _ = press(&mut editor, "<CR>");
        assert_eq!(editor.window_ids().len(), 2);
        assert_eq!(current_file(&editor), "/test/a.txt");
        assert_eq!(
            editor.window_number(),
            1,
            "the new window is above the list"
        );
    }

    #[test]
    fn cwindow_opens_with_valid_entries_and_closes_without() {
        let mut editor = started();
        editor.set_quickfix_list("none valid", vec![Entry::text_only("x")]);
        let _ = press(&mut editor, ":cwindow<CR>");
        assert_eq!(editor.window_ids().len(), 1);
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(&mut editor, ":cwindow<CR>");
        assert_eq!(editor.window_ids().len(), 2);
        assert_eq!(current_kind(&editor), Some(BufferKind::Quickfix));
        let _ = press(&mut editor, ":colder<CR>:cwindow<CR>");
        assert_eq!(editor.window_ids().len(), 1);
    }

    #[test]
    fn a_list_buffer_that_was_unloaded_is_filled_again() {
        // Review finding H-4: `:bdelete` emptied the quickfix buffer for good.
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(&mut editor, ":copen<CR>");
        let shown = lines(&editor);
        assert_eq!(shown.len(), 5);
        let _ = press(&mut editor, ":bdelete<CR>");
        assert_eq!(editor.window_ids().len(), 1);
        assert_eq!(current_file(&editor), "/test/a.txt");
        let _ = press(&mut editor, ":copen<CR>");
        assert_eq!(current_kind(&editor), Some(BufferKind::Quickfix));
        assert_eq!(lines(&editor), shown);
        // Entries added to the list go after its lines.
        let _ = press(&mut editor, ":bdelete<CR>:cwindow<CR>");
        assert_eq!(lines(&editor), shown);
    }

    #[test]
    fn closing_a_list_window_without_hidden_keeps_its_buffer() {
        // Review finding H-4: as Vim's quickfix buffer ('bufhidden' is "hide"), it stays.
        let mut editor = started();
        let _ = press(&mut editor, ":set nohidden<CR>");
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(&mut editor, ":copen<CR>");
        let buffer = editor.window().buffer();
        let _ = press(&mut editor, ":close<CR>");
        assert_eq!(editor.window_ids().len(), 1);
        assert!(editor.buffers.contains_key(buffer), "the list buffer stays");
        let _ = press(&mut editor, ":copen<CR>");
        assert_eq!(editor.window().buffer(), buffer);
        assert_eq!(lines(&editor).len(), 5);
    }

    #[test]
    fn a_list_window_gets_the_global_values_of_window_options() {
        // Review finding L-2. Checked against Vim 9.1 with `vim -es`: after `:setlocal list
        // number`, the quickfix window has 'nolist' and 'nonumber'.
        use crate::core::options::OptionId;
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(
            &mut editor,
            ":set cursorline<CR>:setlocal list number<CR>:copen<CR>",
        );
        assert_eq!(current_kind(&editor), Some(BufferKind::Quickfix));
        assert!(!editor.flag_option(OptionId::List));
        assert!(!editor.flag_option(OptionId::Number));
        assert!(
            editor.flag_option(OptionId::CursorLine),
            "a global value applies"
        );
        let _ = press(&mut editor, "<C-w>k");
        assert!(
            editor.flag_option(OptionId::List),
            "the file's window keeps its own"
        );
    }

    #[test]
    fn a_window_moved_to_a_tab_page_keeps_its_location_list() {
        // Review finding H-4: CTRL-W T gave the window a new id, and the location list of the
        // old one was dropped.
        let mut editor = started();
        let _ = press(&mut editor, ":split<CR>");
        editor.set_location_list("loc", entries());
        let _ = press(&mut editor, "<C-w>T");
        assert_eq!(editor.tab_count(), 2);
        assert_eq!(editor.location_list().map(|l| l.title()), Some("loc"));
        let _ = press(&mut editor, ":lnext<CR>");
        assert_eq!(editor.location_list().map(|l| l.index()), Some(1));
        assert_eq!(cursor(&editor).0, 4);
    }

    #[test]
    fn list_windows_in_other_tab_pages_stay_inside_a_new_list() {
        // Review finding M-4: only the windows of the current tab page followed a list that
        // was made again, so a window in another one was left past its end.
        let mut editor = started();
        let many: Vec<Entry> = (1..=30).map(|n| entry("a.txt", n, 1, "x")).collect();
        editor.set_quickfix_list("many", many);
        let _ = press(&mut editor, ":tabnew<CR>:copen<CR>G<C-w>kgT");
        let list_window = |editor: &Editor| {
            editor
                .other_tabs
                .iter()
                .flat_map(|tab| tab.windows.values())
                .find(|w| {
                    editor
                        .buffer(w.buffer())
                        .is_some_and(|b| b.kind() == BufferKind::Quickfix)
                })
                .map(|w| (w.cursor().line.get(), w.top_line().get()))
        };
        let (line, top) = list_window(&editor).expect("a list window in the other tab page");
        assert_eq!(line, 29);
        assert!(top > 1, "it scrolled: {top}");
        editor.set_quickfix_list(
            "few",
            vec![entry("a.txt", 1, 1, "y"), entry("a.txt", 2, 1, "z")],
        );
        assert_eq!(list_window(&editor), Some((0, 0)));
        let _ = press(&mut editor, ":cnext<CR>");
        assert_eq!(
            list_window(&editor),
            Some((1, 0)),
            "it follows the current entry"
        );
    }

    #[test]
    fn colder_and_cnewer_move_through_the_stack() {
        // `:help :colder`; the messages are Vim 9.1's.
        let mut editor = started();
        editor.set_quickfix_list("one", vec![entry("a.txt", 1, 0, "x")]);
        editor.set_quickfix_list("two", entries());
        let _ = press(&mut editor, ":colder<CR>");
        assert_eq!(
            message_text(&editor),
            "error list 1 of 2; 1 errors       one"
        );
        let _ = press(&mut editor, ":colder<CR>");
        assert_eq!(message_text(&editor), "E380: At bottom of quickfix stack");
        let _ = press(&mut editor, ":cnewer 5<CR>");
        assert_eq!(message_text(&editor), "E381: At top of quickfix stack");
        assert_eq!(editor.quickfix_list().map(|l| l.title()), Some("two"));
        // A new list drops the lists newer than the current one.
        let _ = press(&mut editor, ":colder<CR>");
        editor.set_quickfix_list("three", Vec::new());
        assert_eq!(editor.quickfix_stack().len(), 2);
    }

    #[test]
    fn clist_lists_the_valid_entries_and_with_bang_all() {
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        assert_eq!(
            printed(&mut editor, "clist"),
            [
                " 1 a.txt:2 col 5: first",
                " 2 a.txt:4: second",
                " 4 b.txt:3 col 7 error: third",
                " 5 b.txt:5 col 1 warning: fourth",
            ]
        );
        assert_eq!(
            printed(&mut editor, "clist! 2,3"),
            [" 2 a.txt:4: second", " 3:    not a place"]
        );
        assert_eq!(
            printed(&mut editor, "clist -1"),
            [" 5 b.txt:5 col 1 warning: fourth"]
        );
        assert_eq!(
            printed(&mut editor, "clist x"),
            ["E488: Trailing characters: x"]
        );
    }

    #[test]
    fn location_lists_belong_to_windows_and_are_copied_by_splits() {
        // `:help location-list`.
        let mut editor = started();
        let owner = editor.window_id();
        editor.set_location_list("loc", entries());
        assert!(
            editor.quickfix_list().is_none(),
            "the quickfix list is apart"
        );
        let _ = press(&mut editor, ":lnext<CR>");
        assert_eq!(cursor(&editor), (4, 3));
        let _ = press(&mut editor, ":split<CR>");
        assert_eq!(editor.location_list().map(|l| l.index()), Some(1), "copied");
        let _ = press(&mut editor, ":lfirst<CR>");
        let _ = press(&mut editor, "<C-w>j");
        assert_eq!(editor.window_id(), owner);
        assert_eq!(
            editor.location_list().map(|l| l.index()),
            Some(1),
            "the copy is apart"
        );
        let _ = press(&mut editor, ":lopen<CR>");
        assert_eq!(current_kind(&editor), Some(BufferKind::Quickfix));
        assert_eq!(
            editor
                .current_buffer()
                .map(|b| editor.buffer_name(b))
                .unwrap_or_default(),
            "[Location List] loc"
        );
        // In the location list window, `:l` commands use the list it shows.
        let _ = press(&mut editor, ":lnext<CR>");
        assert_eq!(
            editor.window_id(),
            owner,
            "entries open in the owner's window"
        );
        assert_eq!(editor.location_list().map(|l| l.index()), Some(3));
    }

    #[test]
    fn a_location_list_stays_while_its_window_shows_it() {
        // `:help location-list-window`; Vim keeps a location list while a window refers to
        // it, and qf_goto_win_with_ll_file() chooses where its entries open.
        let mut editor = started();
        let owner = editor.window_id();
        editor.set_location_list("loc", entries());
        let _ = press(&mut editor, ":split<CR>");
        let split = editor.window_id();
        let _ = press(&mut editor, "<C-w>j:lopen<CR><C-w>k");
        assert_eq!(editor.window_id(), owner);
        let _ = press(&mut editor, ":close<CR>");
        assert_eq!(editor.window_ids().len(), 2, "the list window stays");
        assert!(editor.location_lists.contains_key(&owner));
        let list_window = editor.window_ids().last().copied().expect("two windows");
        assert!(editor.enter_window(list_window));
        assert_eq!(current_kind(&editor), Some(BufferKind::Quickfix));
        // The entry opens in the window before it that shows a file, which keeps the location
        // list of its own.
        let _ = press(&mut editor, "5G<CR>");
        assert_eq!(editor.window_id(), split);
        assert_eq!(current_file(&editor), "/test/b.txt");
        assert_eq!(cursor(&editor), (5, 1));
        assert_eq!(editor.location_list().map(|l| l.index()), Some(0));
        assert_eq!(
            editor
                .location_lists
                .get(&owner)
                .and_then(|s| s.current())
                .map(|l| l.index()),
            Some(4),
            "the list window's list went to the entry"
        );
        // Alone, the list window opens entries in a new window above it, which takes the list.
        let _ = press(&mut editor, ":close<CR>");
        assert_eq!(editor.window_ids(), [list_window]);
        let _ = press(&mut editor, "1G<CR>");
        let adopter = editor.window_id();
        assert_eq!(editor.window_ids(), [adopter, list_window]);
        assert_eq!(current_file(&editor), "/test/a.txt");
        assert_eq!(cursor(&editor), (2, 5));
        assert_eq!(editor.location_list().map(|l| l.index()), Some(0));
        assert!(!editor.location_lists.contains_key(&owner));
        // The list window now shows that window's location list.
        assert!(editor.enter_window(list_window));
        let _ = press(&mut editor, ":lnext<CR>");
        assert_eq!(editor.window_id(), adopter);
        assert_eq!(editor.location_list().map(|l| l.index()), Some(1));
    }

    #[test]
    fn an_orphaned_location_list_goes_with_its_last_window() {
        let mut editor = started();
        let owner = editor.window_id();
        editor.set_location_list("loc", entries());
        let _ = press(&mut editor, ":split<CR><C-w>j:lopen<CR><C-w>k:close<CR>");
        assert!(editor.location_lists.contains_key(&owner));
        let list_window = editor.window_ids().last().copied().expect("two windows");
        assert!(editor.enter_window(list_window));
        let _ = press(&mut editor, ":lclose<CR>");
        assert_eq!(editor.window_ids().len(), 1);
        assert!(!editor.location_lists.contains_key(&owner), "forgotten");
        assert!(
            editor.buffers().all(|b| b.kind() != BufferKind::Quickfix),
            "its buffer is wiped out"
        );
    }

    #[test]
    fn cdo_runs_the_command_at_each_valid_entry_waiting_for_reads() {
        // `:help :cdo`.
        // 'hidden' is on by default: the changed buffers are left behind.
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let effects = keys(&mut editor, ":cdo s/q/Q/<CR>");
        assert!(!editor.list_runs.is_empty(), "it waits for b.txt");
        // Keys typed meanwhile wait.
        let _ = keys(&mut editor, "gg");
        let _ = answer(&mut editor, effects);
        assert!(editor.list_runs.is_empty());
        let text = |editor: &Editor, name: &str| {
            editor
                .buffers()
                .find(|b| b.location() == Some(&location(name)))
                .map(|b| b.text().contents())
                .unwrap_or_default()
        };
        let a = text(&editor, "a.txt");
        assert!(a.contains("a.txt line 2 Q") && a.contains("a.txt line 4 Q"));
        assert!(a.contains("a.txt line 1 q"));
        let b = text(&editor, "b.txt");
        assert!(b.contains("b.txt line 3 Q") && b.contains("b.txt line 5 Q"));
        assert_eq!(
            cursor(&editor),
            (1, 3),
            "the keys typed meanwhile ran after it"
        );
        // `:cfdo` goes to the first valid entry of each file.
        let _ = press(&mut editor, ":cfdo s/line/LINE/<CR>");
        let b = text(&editor, "b.txt");
        assert!(b.contains("b.txt LINE 3") && b.contains("b.txt line 5"));
        let a = text(&editor, "a.txt");
        assert!(a.contains("a.txt LINE 2") && a.contains("a.txt line 4"));
    }

    #[test]
    fn cdo_stops_when_an_entry_cannot_be_gone_to_and_at_ctrl_c() {
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(&mut editor, ":set nohidden<CR>:cdo s/q/Q/<CR>");
        // Without 'hidden' a changed buffer cannot be left (E37): the run stops there.
        assert!(editor.list_runs.is_empty());
        assert_eq!(index(&editor), 2);
        assert!(message_text(&editor).starts_with("E37"));
        let _ = press(&mut editor, ":e!<CR>");
        let effects = keys(&mut editor, ":3,4cdo! s/line/L/<CR>");
        assert!(!editor.list_runs.is_empty());
        let _ = keys(&mut editor, "<C-c>");
        assert!(editor.list_runs.is_empty(), "CTRL-C stops it");
        let _ = answer(&mut editor, effects);
        let b = editor
            .current_buffer()
            .map(|b| b.text().contents())
            .unwrap_or_default();
        assert!(!b.contains(" L "), "the command did not run in b.txt");
    }

    /// The text of the buffer of file `name`.
    fn file_contents(editor: &Editor, name: &str) -> String {
        editor
            .buffers()
            .find(|b| b.location() == Some(&location(name)))
            .map(|b| b.text().contents())
            .unwrap_or_default()
    }

    #[test]
    fn cdo_inside_cdo_goes_through_the_list_then_the_outer_one_cannot_go_on() {
        // As in Vim: the outer run's `:cnext` after the inner run fails (E553).
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(&mut editor, ":cdo cdo s/$/@/<CR>");
        assert!(editor.list_runs.is_empty());
        assert_eq!(message_text(&editor), "E553: No more items");
        let a = file_contents(&editor, "a.txt");
        assert!(a.contains("line 2 q@\n") && a.contains("line 4 q@\n") && !a.contains("@@"));
        let b = file_contents(&editor, "b.txt");
        assert!(b.contains("line 3 q@\n") && b.contains("line 5 q@\n") && !b.contains("@@"));
    }

    #[test]
    fn cdo_without_valid_entries_does_nothing_and_checks_for_changes_first() {
        // Vim's ex_listdo(): E37 first; then a list without valid entries, or no location
        // list, is nothing to do.
        let mut editor = started();
        let _ = press(&mut editor, ":cdo s/q/Q/<CR>");
        assert!(!message_text(&editor).starts_with('E'));
        let _ = press(&mut editor, ":ldo s/q/Q/<CR>");
        assert!(!message_text(&editor).starts_with('E'), "no E776");
        editor.set_quickfix_list("text", vec![Entry::text_only("only text")]);
        let _ = press(&mut editor, ":cdo s/q/Q/<CR>");
        assert!(!message_text(&editor).starts_with('E'));
        assert!(!file_contents(&editor, "a.txt").contains('Q'));
        editor.set_quickfix_list("a", vec![entry("a.txt", 1, 1, "x")]);
        let _ = press(&mut editor, ":set nohidden<CR>Ax<Esc>:cdo s/q/Q/<CR>");
        assert!(message_text(&editor).starts_with("E37"));
        assert!(
            !file_contents(&editor, "a.txt").contains('Q'),
            "even for an entry in the buffer"
        );
        let _ = press(&mut editor, ":cdo! s/q/Q/<CR>");
        assert!(file_contents(&editor, "a.txt").contains("line 1 Q"));
    }

    #[test]
    fn cdo_goes_on_in_the_list_that_is_current_after_each_command() {
        // Vim's ex_listdo() runs `:cnext` in the list current after each command.
        let mut editor = started();
        let lines = |from: usize| {
            (from..from + 3)
                .map(|n| entry("a.txt", n, 1, "x"))
                .collect::<Vec<_>>()
        };
        editor.set_quickfix_list("one", lines(1));
        editor.set_quickfix_list("four", lines(4));
        let _ = press(&mut editor, ":colder<CR>:cdo s/$/#/ | cnewer<CR>");
        let marked: Vec<usize> = lines_of(&editor)
            .iter()
            .enumerate()
            .filter(|(_, l)| l.ends_with('#'))
            .map(|(i, _)| i + 1)
            .collect();
        assert_eq!(marked, [1, 5, 6]);
        assert!(editor.list_runs.is_empty());
    }

    fn lines_of(editor: &Editor) -> Vec<String> {
        file_contents(editor, "a.txt")
            .split('\n')
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn cdo_waits_for_the_answers_of_s_c() {
        // In Vim the questions of `:s///c` are answered before `:cdo` goes on.
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(&mut editor, ":cdo s/q/Q/c<CR>");
        assert!(editor.confirm.is_some());
        let _ = press(&mut editor, "y");
        assert!(editor.confirm.is_some(), "the next entry asks");
        let _ = press(&mut editor, "n");
        assert_eq!(
            current_file(&editor),
            "/test/b.txt",
            "after the read of b.txt"
        );
        assert!(editor.confirm.is_some());
        let _ = press(&mut editor, "y");
        let _ = press(&mut editor, "q");
        assert!(editor.confirm.is_none() && editor.list_runs.is_empty());
        let a = file_contents(&editor, "a.txt");
        assert!(a.contains("line 2 Q") && a.contains("line 4 q"));
        let b = file_contents(&editor, "b.txt");
        assert!(b.contains("line 3 Q") && b.contains("line 5 q"));
    }

    #[test]
    fn a_typed_ctrl_c_at_a_question_ends_the_run() {
        // Vim's got_int: `CTRL-C` typed at a question of `:s///c` ends the `:cdo` too.
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(&mut editor, ":cdo s/q/Q/c<CR>y");
        assert!(editor.confirm.is_some(), "a.txt:4 asks");
        let _ = press(&mut editor, "<C-c>");
        assert!(editor.confirm.is_none() && editor.list_runs.is_empty());
        assert_eq!(message_text(&editor), "Interrupted");
        assert_eq!(current_file(&editor), "/test/a.txt", "b.txt is not gone to");
        let a = file_contents(&editor, "a.txt");
        assert!(a.contains("line 2 Q") && a.contains("line 4 q"));
        // `q` ends only the substitution: the run asks at the next entry.
        let _ = press(&mut editor, ":cdo s/q/Q/c<CR>q");
        assert!(editor.confirm.is_some() && !editor.list_runs.is_empty());
        let _ = press(&mut editor, "<Esc>q");
        assert!(editor.confirm.is_none() && editor.list_runs.is_empty());
    }

    #[test]
    fn cdo_waits_for_a_shell_command() {
        // Vim runs a shell command to its end before `:cdo` goes on; typed keys wait.
        let mut editor = started();
        let entries = vec![entry("a.txt", 2, 1, "x"), entry("a.txt", 4, 1, "y")];
        editor.set_quickfix_list("two", entries);
        let mut effects = press(&mut editor, ":cdo .!tr q Q<CR>");
        for line in [2, 4] {
            let id = effects
                .iter()
                .find_map(|e| match e {
                    Effect::RunShell(job) => Some(job.id),
                    _ => None,
                })
                .expect("a shell command");
            assert!(editor.holds_input());
            assert_eq!(cursor(&editor).0, line);
            effects = editor.handle(Event::Service(ServiceMessage::ShellDone {
                id,
                result: Ok(ShellOutcome {
                    code: Some(0),
                    output: format!("  a.txt line {line} Q\n"),
                    ..ShellOutcome::default()
                }),
            }));
        }
        assert!(editor.list_runs.is_empty() && !editor.holds_input());
        let a = file_contents(&editor, "a.txt");
        assert!(a.contains("line 2 Q") && a.contains("line 3 q") && a.contains("line 4 Q"));
    }

    #[test]
    fn cdo_runs_inside_normal_and_global_waiting_for_reads() {
        // `:normal` waits for the run, whose reads it cannot go on without, and runs its
        // keys after it; `:g` stops once its command has gone to another buffer (Vim).
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let effects = keys(&mut editor, ":normal :cdo s/$/@/<C-v><CR>$<CR>");
        assert_eq!(editor.list_runs.len(), 1, "it waits for b.txt");
        assert_eq!(editor.normal_runs.len(), 1);
        assert!(editor.holds_input());
        let _ = answer(&mut editor, effects);
        assert!(editor.list_runs.is_empty() && editor.normal_runs.is_empty());
        assert_eq!(current_file(&editor), "/test/b.txt");
        assert_eq!(cursor(&editor), (5, 17), "`$` ran after the run");
        let _ = press(&mut editor, ":b a.txt<CR>:g/line 1/cdo s/$/!/<CR>");
        assert!(editor.global.is_none() && editor.list_runs.is_empty());
        assert!(file_contents(&editor, "a.txt").contains("line 1 q\n"));
        assert!(file_contents(&editor, "a.txt").contains("line 2 q@!"));
        assert!(file_contents(&editor, "b.txt").contains("line 5 q@!"));
    }

    /// Answers the reads among `effects` with failures of `kind`; returns the other effects.
    fn fail_reads(editor: &mut Editor, effects: Vec<Effect>, kind: LoadFailureKind) -> Vec<Effect> {
        let mut others = Vec::new();
        for effect in effects {
            match effect {
                Effect::LoadFile { buffer, .. } => {
                    classify(editor, buffer);
                    others.extend(editor.handle(Event::Service(ServiceMessage::FileLoaded {
                        buffer,
                        result: Err(LoadFailure {
                            kind,
                            detail: "it failed".to_string(),
                        }),
                    })));
                }
                other => others.push(other),
            }
        }
        others
    }

    #[test]
    fn cdo_stops_at_a_file_that_could_not_be_read() {
        // A deliberate difference from Vim 9.1, which runs the command in the empty buffer
        // (review finding C-1): `w!` there would write the empty text over the file.
        for kind in [
            LoadFailureKind::TooLarge,
            LoadFailureKind::PermissionDenied,
            LoadFailureKind::Busy,
        ] {
            let mut editor = started();
            let list = vec![entry("big.txt", 2, 3, "x"), entry("b.txt", 3, 1, "y")];
            editor.set_quickfix_list(":setqflist()", list);
            let effects = keys(&mut editor, ":cdo s/^/X/ | w!<CR>");
            assert_eq!(editor.list_runs.len(), 1, "{kind:?}: it waits for big.txt");
            let others = fail_reads(&mut editor, effects, kind);
            assert!(editor.list_runs.is_empty(), "{kind:?}: the run ends");
            assert!(
                !editor.holds_input(),
                "{kind:?}: typed keys are taken again"
            );
            assert!(
                !others
                    .iter()
                    .any(|e| matches!(e, Effect::WriteFile(_) | Effect::LoadFile { .. })),
                "{kind:?}: nothing is written, and b.txt is not gone to"
            );
            assert_eq!(current_file(&editor), "/test/big.txt");
            assert_eq!(lines(&editor), vec![String::new()], "{kind:?}: nothing ran");
            assert_eq!(editor.message().map(|m| m.kind()), Some(MessageKind::Error));
            if kind == LoadFailureKind::Busy {
                // Read again later, the file does not send the cursor to the entry.
                let _ = press(&mut editor, ":e<CR>");
                assert_eq!(cursor(&editor), (1, 3), "{kind:?}");
                assert!(!message_text(&editor).contains("of 2"), "{kind:?}");
            } else {
                // Gone to again, the buffer says why the run stops.
                let _ = press(&mut editor, ":cdo s/^/X/<CR>");
                assert!(editor.list_runs.is_empty());
                assert_eq!(
                    message_text(&editor),
                    "guru: \"/test/big.txt\" could not be read",
                    "{kind:?}"
                );
            }
        }
    }

    #[test]
    fn the_rest_of_a_line_waits_for_the_file_a_jump_reads() {
        // Review finding H-1: `:s` ran while b.txt was still being read.
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let effects = keys(&mut editor, ":cc 4 | s/^/X/<CR>");
        assert_eq!(editor.line_runs.len(), 1, "the rest waits for b.txt");
        let _ = answer(&mut editor, effects);
        assert!(editor.line_runs.is_empty());
        assert_eq!(current_file(&editor), "/test/b.txt");
        assert_eq!(
            lines(&editor).get(2).map(String::as_str),
            Some("X  b.txt line 3 q")
        );
    }

    /// Answers the writes among `effects`, and the reads and writes they lead to; returns
    /// the files written, in order.
    fn finish_writes(editor: &mut Editor, effects: Vec<Effect>) -> Vec<String> {
        let mut written = Vec::new();
        let mut pending = answer(editor, effects);
        while let Some(request) = pending.iter().find_map(|e| match e {
            Effect::WriteFile(request) => Some((**request).clone()),
            _ => None,
        }) {
            written.push(request.location.to_string());
            let effects = editor.handle(Event::Service(ServiceMessage::FileWritten {
                buffer: request.buffer,
                revision: request.revision,
                location: request.location.clone(),
                result: Ok(WrittenFile {
                    fingerprint: Fingerprint::default(),
                    bytes: 1,
                    created: false,
                    read_only: false,
                }),
            }));
            pending = answer(editor, effects);
        }
        written
    }

    #[test]
    fn cfdo_with_update_and_bdelete_waits_for_each_write() {
        // Review finding H-1: `bdelete` ran before the write had ended, and failed (E89).
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let effects = keys(&mut editor, ":cfdo %s/q/Q/ | update | bdelete<CR>");
        let written = finish_writes(&mut editor, effects);
        assert_eq!(written, ["/test/a.txt", "/test/b.txt"]);
        assert!(
            !message_text(&editor).contains("E89"),
            "{}",
            message_text(&editor)
        );
        let listed: Vec<String> = editor
            .numbered_buffers(false)
            .into_iter()
            .filter_map(|b| {
                editor
                    .buffer(b)
                    .and_then(|b| b.location())
                    .map(ToString::to_string)
            })
            .collect();
        assert!(listed.is_empty(), "both were deleted: {listed:?}");
        assert!(editor.list_runs.is_empty() && editor.line_runs.is_empty());
        assert!(!editor.holds_input());
    }

    #[test]
    fn cdo_waits_for_a_write_before_the_next_entry() {
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let effects = press(&mut editor, ":cdo s/q/Q/ | update<CR>");
        let request = effects
            .iter()
            .find_map(|e| match e {
                Effect::WriteFile(request) => Some((**request).clone()),
                _ => None,
            })
            .expect("a.txt is written");
        assert!(!editor.list_runs.is_empty());
        assert_eq!(index(&editor), 1);
        let effects = editor.handle(Event::Service(ServiceMessage::FileWritten {
            buffer: request.buffer,
            revision: request.revision,
            location: request.location.clone(),
            result: Ok(WrittenFile {
                fingerprint: Fingerprint::default(),
                bytes: 1,
                created: false,
                read_only: false,
            }),
        }));
        assert_eq!(index(&editor), 2, "the next entry once the write is done");
        assert!(
            effects.iter().any(|e| matches!(e, Effect::WriteFile(_))),
            "the second entry is written"
        );
    }

    #[test]
    fn list_lines_are_highlighted_as_vims_qf_syntax() {
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(&mut editor, ":copen<CR>");
        let buffer = editor.window().buffer();
        // "b.txt|3 col 7 error| third"
        assert_eq!(
            editor.list_line_styles(buffer, 3),
            [
                Some((0, 5, Group::Directory)),
                Some((6, 13, Group::LineNr)),
                Some((14, 19, Group::ErrorMsg)),
            ]
        );
        // "a.txt|4| second"
        assert_eq!(
            editor.list_line_styles(buffer, 1),
            [
                Some((0, 5, Group::Directory)),
                Some((6, 7, Group::LineNr)),
                None
            ]
        );
        assert_eq!(editor.list_line_styles(buffer, 2), [None; 3]);
    }

    #[test]
    fn a_file_name_with_bars_is_highlighted_whole() {
        // Review finding M-5: the first bar in the file name was taken for the end of it.
        let mut editor = started();
        let named = Entry {
            kind: EntryKind::Error,
            ..entry("a|\u{e9}|b.txt", 3, 5, "msg")
        };
        editor.set_quickfix_list(":setqflist()", vec![named]);
        let _ = press(&mut editor, ":copen<CR>");
        let buffer = editor.window().buffer();
        assert_eq!(lines(&editor), ["a|\u{e9}|b.txt|3 col 5 error| msg"]);
        assert_eq!(
            editor.list_line_styles(buffer, 0),
            [
                Some((0, 10, Group::Directory)),
                Some((11, 18, Group::LineNr)),
                Some((19, 24, Group::ErrorMsg)),
            ]
        );
    }

    #[test]
    fn a_list_window_cannot_be_changed() {
        let mut editor = started();
        editor.set_quickfix_list(":setqflist()", entries());
        let _ = press(&mut editor, ":copen<CR>dd");
        assert_eq!(lines(&editor).len(), 5);
        assert!(message_text(&editor).contains("E21"));
        let _ = press(&mut editor, ":cc 2<CR>");
        let cursor = editor.window().cursor();
        assert_eq!(cursor, Position::new(LineIdx::new(3), ByteCol::new(2)));
    }

    #[test]
    fn clist_ranges_read_as_in_vim() {
        assert_eq!(list_range("", 5, 1), Some((1, 5)));
        assert_eq!(list_range("3", 5, 1), Some((3, 3)));
        assert_eq!(list_range("2,4", 5, 1), Some((2, 4)));
        assert_eq!(list_range("2,", 5, 1), Some((2, 5)));
        assert_eq!(list_range(",3", 5, 1), Some((1, 3)));
        assert_eq!(list_range("-2,", 5, 1), Some((4, 5)));
        assert_eq!(list_range("-9", 5, 1), Some((0, 0)));
        assert_eq!(list_range("+2", 5, 2), Some((2, 4)));
        assert_eq!(list_range("+", 5, 2), Some((2, 3)));
        assert_eq!(list_range("x", 5, 1), None);
        assert_eq!(list_range("2 x", 5, 1), None);
        assert_eq!(list_range(",", 5, 1), None);
    }
}
