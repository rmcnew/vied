//! The buffer list (`:help buffer-list`): buffer numbers, showing another buffer in a window,
//! and the commands that list and switch buffers.

use crate::core::buffer::{Buffer, BufferId, LoadState};
use crate::core::edit::Mode;
use crate::core::event::Effect;
use crate::core::ex::{CommandId, ExError};
use crate::core::layout::WindowId;
use crate::core::location::Location;
use crate::core::options::{OptionId, OptionValue};
use crate::core::text::{ByteCol, LineIdx, Position, Text};

use super::Editor;
use super::excmd::ExCall;
use super::windows::Leave;

/// Where the cursor goes on its line when a window shows a buffer again, with 'startofline'
/// set; without it the cursor goes back to its column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReturnColumn {
    /// The first non-blank character, as `:edit` and `CTRL-^` put it.
    FirstNonBlank,
    /// The start of the line, as `:buffer` puts it (Vim's buflist_getfpos()).
    LineStart,
}

impl Editor {
    /// Returns `true` if `buffer` can make way for the next buffer a command makes: it is
    /// empty, has no name and no changes, and no window but the current one shows it (Vim's
    /// `curbuf_reusable()`).
    fn reusable(&self, buffer: BufferId) -> bool {
        self.buffers.get(buffer).is_some_and(|b| {
            b.location().is_none() && !b.is_modified() && b.text().len_bytes() == 0
        }) && self.windows_showing(buffer) <= 1
            // An empty prompt belongs to its session (review M8 H-1).
            && self.agents.session_of_buffer(buffer).is_none()
    }

    /// Adds a buffer to the buffer list with the next buffer number. If `replacing` can make
    /// way for it, it is removed and the new buffer takes its number, as Vim reuses it.
    pub(super) fn add_buffer(
        &mut self,
        location: Option<Location>,
        replacing: Option<BufferId>,
    ) -> BufferId {
        let reused = replacing.filter(|&b| self.reusable(b)).and_then(|b| {
            let number = self.buffers.get(b).map(Buffer::number)?;
            self.buffers.remove(b);
            self.search.texts.remove(b);
            Some(number)
        });
        let number = reused.unwrap_or_else(|| {
            let number = self.next_buffer_number;
            self.next_buffer_number = self.next_buffer_number.saturating_add(1);
            number
        });
        self.buffers.insert_with_key(|id| {
            let mut buffer = Buffer::new(id, location);
            buffer.set_number(number);
            buffer
        })
    }

    /// Returns the buffer with number `number`.
    pub(super) fn buffer_by_number(&self, number: usize) -> Option<BufferId> {
        self.buffers
            .iter()
            .find(|(_, b)| b.number() == number && b.number() != 0)
            .map(|(id, _)| id)
    }

    /// The current window's alternate file (`:help alternate-file`), if it still exists.
    pub(super) fn alternate_buffer(&self) -> Option<BufferId> {
        self.window
            .alternate()
            .filter(|&b| self.buffers.contains_key(b) && b != self.window.buffer())
    }

    /// Shows `next` in the current window in place of its buffer, which is left as `leave`
    /// says; callers set the previous context mark first. The cursor goes back to where it
    /// was when a window last left `next`, and the buffer's file is read if it has not been.
    pub(super) fn show_buffer(&mut self, next: BufferId, leave: Leave, column: ReturnColumn) {
        let current = self.window.buffer();
        self.leave_visual_quietly();
        self.insert = None;
        self.mode = Mode::Normal;
        self.line_undo = None;
        self.pcmark = None;
        let cursor = self.window.cursor();
        if let Some(buf) = self.buffers.get_mut(current) {
            buf.set_last_cursor(cursor);
        }
        let alternate = self.window.alternate();
        self.window.set_buffer(next);
        if current != next {
            self.abandon_buffer(current, leave);
        }
        if !self.buffers.contains_key(current) {
            // The buffer is gone; the alternate file stays what it was.
            self.window.set_alternate(alternate);
        }
        self.update_file_registers();
        match self.start_load(next) {
            Some(effect) => self.effects.push(effect),
            None => {
                self.restore_cursor(column);
                self.check_current_file();
            }
        }
        self.scroll_to_cursor();
        self.redraw = true;
    }

    /// Puts the cursor where it was when a window last left the current buffer.
    pub(super) fn restore_cursor(&mut self, column: ReturnColumn) {
        let Some(pos) = self.current_buffer().and_then(Buffer::last_cursor) else {
            self.move_to_line(LineIdx::ZERO, true);
            return;
        };
        let last = self.text().map_or(LineIdx::ZERO, Text::last_line);
        let line = pos.line.min(last);
        if !self.startofline() {
            self.window
                .set_cursor_keep_curswant(Position::new(line, pos.col));
            self.clamp_cursor();
            let pos = self.window.cursor();
            self.set_cursor(pos);
        } else if column == ReturnColumn::FirstNonBlank {
            self.put_cursor_on_line(line, true);
        } else {
            self.set_cursor(Position::new(line, ByteCol::ZERO));
        }
    }
}

/// What `:bdelete` and `:bwipeout` do to a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Removal {
    /// `:bdelete`: unload it and take it out of the buffer list.
    Delete,
    /// `:bwipeout`: forget it altogether.
    Wipe,
}

impl Editor {
    /// The buffers in the buffer list, or all of them with `unlisted`, in number order.
    pub(super) fn numbered_buffers(&self, unlisted: bool) -> Vec<BufferId> {
        let mut list: Vec<(usize, BufferId)> = self
            .buffers
            .iter()
            .filter(|(_, b)| b.number() != 0 && (unlisted || b.is_listed()))
            .map(|(id, b)| (b.number(), id))
            .collect();
        list.sort_unstable();
        list.into_iter().map(|(_, id)| id).collect()
    }

    /// The highest buffer number, for `$` in a buffer address.
    pub(super) fn last_buffer_number(&self) -> usize {
        self.buffers.values().map(Buffer::number).max().unwrap_or(1)
    }

    /// Returns `true` if the buffer's text is in memory (Vim's `ml_mfp != NULL`).
    /// The buffer other than `except` whose file is `location`.
    pub(super) fn buffer_named(&self, location: &Location, except: BufferId) -> Option<BufferId> {
        self.buffers
            .iter()
            .find(|(id, b)| *id != except && b.location() == Some(location))
            .map(|(id, _)| id)
    }

    /// Lets `buffer` take the name `location` (Vim's `setfname()`): another buffer with that
    /// name keeps it if it is loaded or shown in a window, and `false` is returned; one that
    /// is neither is wiped, as Vim does, so that no two buffers share a file.
    pub(super) fn free_name(&mut self, buffer: BufferId, location: &Location) -> bool {
        let Some(other) = self.buffer_named(location, buffer) else {
            return true;
        };
        if self.buffer_in_use(other) {
            return false;
        }
        self.finish_removal(other, Removal::Wipe);
        true
    }

    /// Returns `true` if a buffer is loaded or shown in a window.
    pub(super) fn buffer_in_use(&self, buffer: BufferId) -> bool {
        self.is_loaded(buffer) || self.windows_showing(buffer) > 0
    }

    fn is_loaded(&self, buffer: BufferId) -> bool {
        self.buffers
            .get(buffer)
            .is_some_and(|b| b.load_state() != LoadState::NotLoaded)
    }

    /// Finds the buffer a `:buffer` argument names (Vim's `buflist_findpat()`): a number,
    /// `%`, `#`, or a file pattern (`*` and `?` are wildcards) that matches the whole name,
    /// its start, its end, or anywhere in it, tried in that order. Buffers in the list are
    /// tried first, then, with `unlisted`, the others.
    pub(super) fn find_buffer(&mut self, arg: &str, unlisted: bool) -> Option<BufferId> {
        if !arg.is_empty() && arg.bytes().all(|b| b.is_ascii_digit()) {
            let number = arg.parse::<usize>().unwrap_or(usize::MAX);
            return match self.buffer_by_number(number) {
                Some(buffer) => Some(buffer),
                None => {
                    self.error(format!("E86: Buffer {number} does not exist"));
                    None
                }
            };
        }
        match arg {
            "%" => return Some(self.window.buffer()),
            "#" => {
                let alternate = self.alternate_buffer();
                if alternate.is_none() {
                    self.error("E23: No alternate file");
                }
                return alternate;
            }
            _ => {}
        }
        let pattern = Glob::new(arg);
        for listed in [true, false] {
            if !listed && !unlisted {
                break;
            }
            let candidates: Vec<(BufferId, String, String)> = self
                .numbered_buffers(true)
                .into_iter()
                .filter(|&b| {
                    self.buffers
                        .get(b)
                        .is_some_and(|buf| buf.is_listed() == listed)
                })
                .filter_map(|b| {
                    let buf = self.buffers.get(b)?;
                    let full = buf.location()?.to_string();
                    Some((b, self.buffer_name(buf), full))
                })
                .collect();
            for (start, end) in [(true, true), (true, false), (false, true), (false, false)] {
                let found: Vec<BufferId> = candidates
                    .iter()
                    .filter(|(_, short, full)| {
                        pattern.matches(short, start, end) || pattern.matches(full, start, end)
                    })
                    .map(|(b, _, _)| *b)
                    .collect();
                match found.as_slice() {
                    [] => {}
                    [one] => return Some(*one),
                    _ => {
                        self.error(format!("E93: More than one match for {arg}"));
                        return None;
                    }
                }
            }
        }
        self.error(format!("E94: No matching buffer for {arg}"));
        None
    }

    /// `:ls`, `:buffers`, `:files` (`:help :ls`): one line per buffer, with Vim's flags.
    pub(super) fn ex_buffers(&mut self, call: &ExCall) {
        let filter = call.command.args.as_str();
        let has = |flag: char| filter.contains(flag);
        let current = self.window.buffer();
        let alternate = self.window.alternate();
        let mut lines = Vec::new();
        for id in self.numbered_buffers(true) {
            let Some(buf) = self.buffers.get(id) else {
                continue;
            };
            let loaded = self.is_loaded(id);
            let shown = self.windows_showing(id) > 0;
            let modified = buf.is_modified();
            let read_only = buf
                .options()
                .get(OptionId::ReadOnly)
                .is_some_and(|v| matches!(v, OptionValue::Bool(true)));
            let modifiable = !buf
                .options()
                .get(OptionId::Modifiable)
                .is_some_and(|v| matches!(v, OptionValue::Bool(false)));
            let read_error = buf.load_state() == LoadState::Failed;
            let skip = (!buf.is_listed() && !call.command.bang && !has('u'))
                || (has('u') && buf.is_listed())
                || (has('+') && (read_error || !modified))
                || (has('a') && (!loaded || !shown))
                || (has('h') && (!loaded || shown))
                || (has('-') && modifiable)
                || (has('=') && !read_only)
                || (has('x') && !read_error)
                || (has('%') && id != current)
                || (has('#') && (id == current || alternate != Some(id)));
            if skip {
                continue;
            }
            let mut line = format!(
                "{:>3}{}{}{}{}{} \"{}\"",
                buf.number(),
                if buf.is_listed() { ' ' } else { 'u' },
                if id == current {
                    '%'
                } else if alternate == Some(id) {
                    '#'
                } else {
                    ' '
                },
                match (loaded, shown) {
                    (false, _) => ' ',
                    (true, false) => 'h',
                    (true, true) => 'a',
                },
                if !modifiable {
                    '-'
                } else if read_only {
                    '='
                } else {
                    ' '
                },
                if read_error {
                    'x'
                } else if modified {
                    '+'
                } else {
                    ' '
                },
                self.buffer_name(buf),
            );
            // "line N" goes in column 40 or after the name (Vim's buflist_list()).
            let width = crate::core::text::visible_width(&line);
            let pad = 40usize.saturating_sub(width).max(1);
            line.extend(std::iter::repeat_n(' ', pad));
            let line_number = if id == current {
                self.window.cursor().line.get() + 1
            } else {
                buf.last_cursor().map_or(0, |p| p.line.get() + 1)
            };
            line.push_str(&format!("line {line_number}"));
            lines.push(line);
        }
        self.show_output(lines);
    }

    /// Whether the current buffer can be left for another (Vim's `can_abandon()`): it has no
    /// changes, another window shows it, 'hidden' is set, or `force`.
    pub(super) fn can_abandon(&self, force: bool) -> bool {
        let current = self.window.buffer();
        force || self.flag_option(OptionId::Hidden) || !self.needs_hiding(current)
    }

    /// Goes to `buffer` in the current window, as `:buffer` does (Vim's `set_curbuf()`): the
    /// buffer left behind is unloaded if it has no changes and 'hidden' is off.
    pub(super) fn goto_buffer(&mut self, buffer: BufferId, force: bool) {
        if buffer == self.window.buffer() {
            return;
        }
        // The tree's window shows only the tree.
        if !self.leave_tree_window() || buffer == self.window.buffer() {
            return;
        }
        if !self.can_abandon(force) {
            self.error("E37: No write since last change (add ! to override)");
            return;
        }
        let current = self.window.buffer();
        let hidden = self.flag_option(OptionId::Hidden);
        let modified = self.buffers.get(current).is_some_and(Buffer::is_modified);
        let leave = if !hidden && !modified {
            Leave::Unload
        } else {
            Leave::Hide
        };
        self.set_pcmark();
        self.show_buffer(buffer, leave, ReturnColumn::LineStart);
    }

    /// `:[N]b[uffer][!] [N|name]` (`:help :buffer`).
    pub(super) fn ex_buffer(&mut self, call: &ExCall) {
        let args = call.command.args.trim();
        let target = if !args.is_empty() {
            match self.find_buffer(args, true) {
                Some(buffer) => buffer,
                None => return,
            }
        } else if call.addr_count > 0 {
            match self.buffer_by_number(call.line2) {
                Some(buffer) => buffer,
                None => {
                    self.error(format!("E86: Buffer {} does not exist", call.line2));
                    return;
                }
            }
        } else {
            return;
        };
        self.goto_buffer(target, call.command.bang);
    }

    /// `:[N]bn[ext][!] [N]`, `:[N]bp[revious][!] [N]`, `:bN[ext]`, `:bf[irst]`, `:br[ewind]`,
    /// `:bl[ast]` (`:help :bnext`): steps through the buffer list, wrapping around.
    pub(super) fn ex_bnext(&mut self, call: &ExCall) {
        let listed = self.numbered_buffers(false);
        if listed.is_empty() {
            self.error("E85: There is no listed buffer");
            return;
        }
        let target = match call.id() {
            Some(CommandId::Bfirst) => listed.first().copied(),
            Some(CommandId::Blast) => listed.last().copied(),
            id => {
                let count = if call.addr_count > 0 { call.line2 } else { 1 };
                let forward = id == Some(CommandId::Bnext);
                let all = self.numbered_buffers(true);
                let current = self.window.buffer();
                let start = all.iter().position(|&b| b == current).unwrap_or(0);
                let len = all.len();
                let mut index = start;
                let mut left = count % listed.len().max(1);
                if left == 0 {
                    left = listed.len();
                }
                while left > 0 {
                    index = if forward {
                        (index + 1) % len
                    } else {
                        (index + len - 1) % len
                    };
                    if all
                        .get(index)
                        .is_some_and(|&b| self.buffers.get(b).is_some_and(Buffer::is_listed))
                    {
                        left -= 1;
                    }
                }
                all.get(index).copied()
            }
        };
        if let Some(target) = target {
            self.goto_buffer(target, call.command.bang);
        }
    }

    /// `:badd {file}` (`:help :badd`): adds a file to the buffer list without reading it.
    pub(super) fn ex_badd(&mut self, call: &ExCall) {
        let Ok(Some(name)) = self.ex_file_arg(call) else {
            return;
        };
        let Some(location) = self.resolve_file(&name) else {
            return;
        };
        let existing = self
            .buffers
            .iter()
            .find(|(_, b)| b.location() == Some(&location))
            .map(|(id, _)| id);
        match existing {
            Some(buffer) => {
                if let Some(buf) = self.buffers.get_mut(buffer) {
                    buf.set_listed(true);
                }
            }
            None => {
                self.add_buffer(Some(location), None);
            }
        }
    }

    /// `CTRL-^` (`:help CTRL-^`): edits the alternate file, or buffer N.
    pub(super) fn edit_alternate(&mut self, count: Option<crate::core::edit::Count>) {
        let target = match count {
            Some(n) => match self.buffer_by_number(n.get()) {
                Some(buffer) => buffer,
                None => {
                    self.error(format!("E92: Buffer {} not found", n.get()));
                    return;
                }
            },
            None => match self.alternate_buffer() {
                Some(buffer) => buffer,
                None => {
                    self.error("E23: No alternate file");
                    return;
                }
            },
        };
        if target == self.window.buffer() {
            return;
        }
        // The tree's window shows only the tree.
        if !self.leave_tree_window() || target == self.window.buffer() {
            return;
        }
        let hidden = self.flag_option(OptionId::Hidden);
        if !hidden && self.needs_hiding(self.window.buffer()) {
            self.error("E37: No write since last change (add ! to override)");
            return;
        }
        self.set_pcmark();
        let leave = if hidden { Leave::Hide } else { Leave::Unload };
        self.show_buffer(target, leave, ReturnColumn::FirstNonBlank);
    }

    /// `:[N]bd[elete][!] [N ...|name]`, `:N,Mbd`, and the same for `:bw[ipeout]`
    /// (`:help :bdelete`, `:help :bwipeout`).
    pub(super) fn ex_bdelete(&mut self, call: &ExCall) {
        let removal = if call.id() == Some(CommandId::Bwipeout) {
            Removal::Wipe
        } else {
            Removal::Delete
        };
        let force = call.command.bang;
        let args = call.command.args.trim();
        let mut targets: Vec<BufferId> = Vec::new();
        if call.addr_count == 2 {
            if !args.is_empty() {
                self.ex_error(&ExError::TrailingCharacters {
                    args: args.to_string(),
                });
                return;
            }
            targets.extend((call.line1..=call.line2).filter_map(|n| self.buffer_by_number(n)));
        } else {
            if call.addr_count == 1 {
                if let Some(buffer) = self.buffer_by_number(call.line2) {
                    targets.push(buffer);
                }
            } else if args.is_empty() {
                targets.push(self.window.buffer());
            }
            for word in args.split_whitespace() {
                if word.bytes().all(|b| b.is_ascii_digit()) {
                    if let Some(buffer) = word
                        .parse::<usize>()
                        .ok()
                        .and_then(|n| self.buffer_by_number(n))
                    {
                        targets.push(buffer);
                    }
                    continue;
                }
                match self.find_buffer(word, removal == Removal::Wipe) {
                    Some(buffer) => targets.push(buffer),
                    None => break,
                }
            }
        }
        // The current buffer goes last, so that the buffers shown instead are not deleted.
        let current = self.window.buffer();
        if let Some(i) = targets.iter().position(|&b| b == current) {
            let b = targets.remove(i);
            targets.push(b);
        }
        let several = call.addr_count > 0 || !args.is_empty();
        let mut removed = 0usize;
        for buffer in targets {
            if self.remove_buffer(buffer, removal, force) {
                removed += 1;
            } else if self.failed {
                break;
            }
        }
        if removed == 0 {
            if several && !self.failed {
                self.error(match removal {
                    Removal::Delete => "E516: No buffers were deleted",
                    Removal::Wipe => "E517: No buffers were wiped out",
                });
            }
        } else if removed >= 2 {
            let what = match removal {
                Removal::Delete => "deleted",
                Removal::Wipe => "wiped out",
            };
            self.info(format!("{removed} buffers {what}"));
        }
    }

    /// Deletes or wipes out a buffer (Vim's `do_buffer()` with DOBUF_DEL or DOBUF_WIPE): the
    /// windows showing it close, and a window that cannot close shows another buffer, or an
    /// empty one if no other buffer is listed. Returns `false` if the buffer was not removed.
    pub(super) fn remove_buffer(
        &mut self,
        buffer: BufferId,
        removal: Removal,
        force: bool,
    ) -> bool {
        let Some(buf) = self.buffers.get(buffer) else {
            return false;
        };
        if !force && buf.is_modified() {
            self.error(format!(
                "E89: No write since last change for buffer {} (add ! to override)",
                buf.number()
            ));
            return false;
        }
        if removal == Removal::Delete && !buf.is_listed() && !self.is_loaded(buffer) {
            return false;
        }
        let others_listed = self
            .buffers
            .iter()
            .any(|(id, b)| id != buffer && b.is_listed() && b.number() != 0);
        // Close the windows that show it, as long as one stays.
        while self.window.buffer() == buffer && self.window_total() > 1 {
            if !self.close_window(self.window_id(), Leave::Hide) {
                break;
            }
        }
        self.close_other_windows_showing(buffer);
        if self.window.buffer() == buffer {
            let next = if others_listed {
                self.buffer_after_removal(buffer)
            } else {
                None
            };
            let next = next.unwrap_or_else(|| self.add_buffer(None, None));
            self.show_buffer(next, Leave::Hide, ReturnColumn::LineStart);
        }
        if self.windows_showing(buffer) > 0 {
            return false;
        }
        self.finish_removal(buffer, removal);
        true
    }

    /// Closes the windows other than the current one that show `buffer`, in every tab page.
    fn close_other_windows_showing(&mut self, buffer: BufferId) {
        let current = self.window_id();
        for id in self.window_ids() {
            if id != current
                && self.window_by_id(id).is_some_and(|w| w.buffer() == buffer)
                && self.tab.layout.len() > 1
            {
                self.close_window(id, Leave::Hide);
            }
        }
        let mut index = 0;
        while index < self.other_tabs.len() {
            let ids: Vec<WindowId> = self
                .other_tabs
                .get(index)
                .map(|tab| {
                    tab.layout
                        .windows()
                        .into_iter()
                        .filter(|id| tab.windows.get(id).is_some_and(|w| w.buffer() == buffer))
                        .collect()
                })
                .unwrap_or_default();
            let mut tab_closed = false;
            for id in ids {
                if self.close_window_in_other_tab(index, id) {
                    tab_closed = true;
                    break;
                }
            }
            if !tab_closed {
                index += 1;
            }
        }
    }

    /// The buffer a window shows instead of one that is deleted (Vim's `do_buffer()`): the
    /// newest loaded buffer in the jump list, then the nearest loaded buffer after it or
    /// before it in the list, then an unloaded one, then any listed buffer.
    fn buffer_after_removal(&self, buffer: BufferId) -> Option<BufferId> {
        let usable =
            |b: BufferId| b != buffer && self.buffers.get(b).is_some_and(|buf| buf.is_listed());
        let mut unloaded = None;
        for jump in self.window.jumps().entries().iter().rev() {
            if !usable(jump.buffer) {
                continue;
            }
            if self.is_loaded(jump.buffer) {
                return Some(jump.buffer);
            }
            unloaded.get_or_insert(jump.buffer);
        }
        let all = self.numbered_buffers(true);
        let at = all.iter().position(|&b| b == buffer).unwrap_or(0);
        let after = all.iter().skip(at + 1);
        let before = all.iter().take(at).rev();
        for &b in after.chain(before) {
            if !usable(b) {
                continue;
            }
            if self.is_loaded(b) {
                return Some(b);
            }
            unloaded.get_or_insert(b);
        }
        unloaded.or_else(|| all.into_iter().find(|&b| usable(b)))
    }

    /// Unloads a buffer: with its text go the watch on its file, its recovery data, and the
    /// copy of its text kept for searching, which may hold a skip-listed file (G26).
    pub(super) fn unload_buffer(&mut self, buffer: BufferId) {
        self.keep_file_state(buffer);
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        buf.unload();
        if buf.location().is_some() {
            self.effects.push(Effect::UnwatchFile { buffer });
        }
        self.list_buffer_unloaded(buffer);
        self.agent_buffer_unloaded(buffer);
        self.reloading.retain(|b| *b != buffer);
        self.remove_recovery(buffer);
        self.search.texts.remove(buffer);
    }

    /// Unloads a buffer no window shows and takes it out of the list, or forgets it.
    fn finish_removal(&mut self, buffer: BufferId, removal: Removal) {
        if self.is_loaded(buffer) {
            self.unload_buffer(buffer);
        }
        match removal {
            Removal::Delete => {
                if let Some(buf) = self.buffers.get_mut(buffer) {
                    buf.set_listed(false);
                    // Vim forgets where the cursor was (`clear_wininfo()`): the buffer opens
                    // at its first line again, which `:ls!` shows as line 1.
                    buf.set_last_cursor(crate::core::text::Position::default());
                }
            }
            Removal::Wipe => {
                self.buffers.remove(buffer);
                self.search.texts.remove(buffer);
                for mark in &mut self.file_marks {
                    if mark.is_some_and(|(b, _)| b == buffer) {
                        *mark = None;
                    }
                }
            }
        }
        self.redraw = true;
    }
}

/// A file pattern for buffer names (`:help file-pattern`, as `:buffer` uses it): `*` matches
/// any text and `?` any one character; everything else matches itself.
#[derive(Debug, Clone)]
pub(super) struct Glob {
    chars: Vec<char>,
}

impl Glob {
    pub(super) fn new(pattern: &str) -> Self {
        Self {
            chars: pattern.chars().collect(),
        }
    }

    /// Returns `true` if the pattern matches `name`: at its start and its end when asked,
    /// anywhere in it otherwise.
    pub(super) fn matches(&self, name: &str, at_start: bool, at_end: bool) -> bool {
        let name: Vec<char> = name.chars().collect();
        let starts: Box<dyn Iterator<Item = usize>> = if at_start {
            Box::new(std::iter::once(0))
        } else {
            Box::new(0..=name.len())
        };
        let mut starts = starts;
        starts.any(|start| {
            name.get(start..)
                .is_some_and(|rest| glob_at(&self.chars, rest, at_end))
        })
    }
}

/// Matches `pattern` at the start of `name`; to its end if `to_end`. Backtracks over `*`,
/// whose cost is bounded by the lengths of a pattern and a file name.
fn glob_at(pattern: &[char], name: &[char], to_end: bool) -> bool {
    match pattern.split_first() {
        None => !to_end || name.is_empty(),
        Some(('*', rest)) => (0..=name.len()).any(|skip| {
            name.get(skip..)
                .is_some_and(|tail| glob_at(rest, tail, to_end))
        }),
        Some((&p, rest)) => match name.split_first() {
            Some((&c, tail)) if p == '?' || p == c => glob_at(rest, tail, to_end),
            _ => false,
        },
    }
}

#[cfg(test)]
mod tests {
    use crate::core::editor::tests::{
        current_name, editor_with_files, files_config, message_text, printed, run, with_option,
    };
    use crate::core::options::{OptionId, OptionValue};

    // Expected output was checked against Vim 9.1, whose Ex mode (`vim -es`) puts the cursor
    // on the last line of a file it reads, where guru, like interactive Vim, puts it on the
    // first.

    #[test]
    fn ls_shows_numbers_flags_names_and_cursor_lines() {
        let mut editor = editor_with_files(files_config(), &["a.txt", "b.txt"]);
        assert_eq!(
            printed(&mut editor, "ls"),
            [
                "  1 %a   \"a.txt\"                        line 1",
                "  2      \"b.txt\"                        line 0",
            ]
        );
        run(&mut editor, ":bn<CR>");
        assert_eq!(current_name(&editor), "b.txt");
        // 'hidden' is on by default: the buffer left behind stays loaded.
        assert_eq!(
            printed(&mut editor, "buffers"),
            [
                "  1 #h   \"a.txt\"                        line 1",
                "  2 %a   \"b.txt\"                        line 1",
            ]
        );
        run(&mut editor, "x");
        assert_eq!(
            printed(&mut editor, "ls +"),
            ["  2 %a + \"b.txt\"                        line 1"]
        );
        assert_eq!(
            printed(&mut editor, "files h"),
            ["  1 #h   \"a.txt\"                        line 1"]
        );
        assert_eq!(
            printed(&mut editor, "ls #"),
            ["  1 #h   \"a.txt\"                        line 1"]
        );
    }

    #[test]
    fn a_file_mark_in_another_buffer_edits_that_buffer() {
        let mut editor = editor_with_files(files_config(), &["a.txt", "b.txt"]);
        run(&mut editor, "mA:bn<CR>");
        assert_eq!(current_name(&editor), "b.txt");
        run(&mut editor, "'A");
        assert_eq!(current_name(&editor), "a.txt");
        run(&mut editor, "<C-o>");
        assert_eq!(current_name(&editor), "b.txt");
        // An operator does not leave its buffer (`:help E20`).
        run(&mut editor, "d'A");
        assert_eq!(message_text(&editor), "E20: Mark not set");
        assert_eq!(current_name(&editor), "b.txt");
    }

    #[test]
    fn ls_shows_help_buffers_as_unlisted_and_not_modifiable() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        run(&mut editor, ":help<CR>");
        assert_eq!(
            printed(&mut editor, "ls!"),
            [
                "  1 #a   \"a.txt\"                        line 1",
                "  2u%a-  \"help.md\"                      line 1",
            ]
        );
        assert_eq!(
            printed(&mut editor, "ls! -"),
            ["  2u%a-  \"help.md\"                      line 1"]
        );
        assert!(
            printed(&mut editor, "ls")
                .iter()
                .all(|l| !l.contains("help.md"))
        );
    }

    #[test]
    fn without_hidden_a_buffer_left_is_unloaded() {
        let config = with_option(files_config(), OptionId::Hidden, OptionValue::Bool(false));
        let mut editor = editor_with_files(config, &["a.txt", "b.txt"]);
        run(&mut editor, ":bn<CR>");
        assert_eq!(
            printed(&mut editor, "ls"),
            [
                "  1 #    \"a.txt\"                        line 1",
                "  2 %a   \"b.txt\"                        line 1",
            ]
        );
        run(&mut editor, "x:bp<CR>");
        assert_eq!(
            message_text(&editor),
            "E37: No write since last change (add ! to override)"
        );
        run(&mut editor, "1<C-^>");
        assert_eq!(
            message_text(&editor),
            "E37: No write since last change (add ! to override)"
        );
        assert_eq!(current_name(&editor), "b.txt");
    }

    #[test]
    fn buffer_finds_buffers_by_number_and_name_pattern() {
        let mut editor = editor_with_files(files_config(), &["a.txt", "b.txt", "sub/c.md"]);
        run(&mut editor, ":b nope<CR>");
        assert_eq!(message_text(&editor), "E94: No matching buffer for nope");
        run(&mut editor, ":b txt<CR>");
        assert_eq!(message_text(&editor), "E93: More than one match for txt");
        run(&mut editor, ":b b.t<CR>");
        assert_eq!(current_name(&editor), "b.txt");
        run(&mut editor, ":b *.md<CR>");
        assert_eq!(current_name(&editor), "sub/c.md");
        run(&mut editor, ":b 9<CR>");
        assert_eq!(message_text(&editor), "E86: Buffer 9 does not exist");
        run(&mut editor, ":b1<CR>");
        assert_eq!(current_name(&editor), "a.txt");
        run(&mut editor, ":2b<CR>");
        assert_eq!(current_name(&editor), "b.txt");
        run(&mut editor, ":blast<CR>");
        assert_eq!(current_name(&editor), "sub/c.md");
        run(&mut editor, ":bfirst<CR>");
        assert_eq!(current_name(&editor), "a.txt");
        run(&mut editor, ":2bnext<CR>");
        assert_eq!(current_name(&editor), "sub/c.md");
        run(&mut editor, ":bnext<CR>");
        assert_eq!(current_name(&editor), "a.txt");
    }

    #[test]
    fn ctrl_hat_edits_the_alternate_buffer_or_buffer_n() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        run(&mut editor, "<C-^>");
        assert_eq!(message_text(&editor), "E23: No alternate file");
        let mut editor = editor_with_files(files_config(), &["a.txt", "b.txt"]);
        run(&mut editor, "2<C-^>");
        assert_eq!(current_name(&editor), "b.txt");
        run(&mut editor, "<C-^>");
        assert_eq!(current_name(&editor), "a.txt");
        run(&mut editor, "7<C-^>");
        assert_eq!(message_text(&editor), "E92: Buffer 7 not found");
    }

    #[test]
    fn badd_bdelete_and_bwipeout() {
        let mut editor = editor_with_files(files_config(), &["a.txt", "b.txt"]);
        run(&mut editor, ":badd c.txt<CR>");
        assert_eq!(
            printed(&mut editor, "ls").last().map(String::as_str),
            Some("  3      \"c.txt\"                        line 0")
        );
        // A deleted buffer is unlisted and forgets where the cursor was.
        run(&mut editor, ":bd 3<CR>");
        assert_eq!(printed(&mut editor, "ls").len(), 2);
        assert_eq!(
            printed(&mut editor, "ls!").last().map(String::as_str),
            Some("  3u     \"c.txt\"                        line 1")
        );
        assert_eq!(
            printed(&mut editor, "ls u"),
            ["  3u     \"c.txt\"                        line 1"]
        );
        run(&mut editor, ":bw 3<CR>");
        assert_eq!(printed(&mut editor, "ls!").len(), 2);
        run(&mut editor, ":bd 9<CR>");
        assert_eq!(message_text(&editor), "E516: No buffers were deleted");
        run(&mut editor, ":bw 9<CR>");
        assert_eq!(message_text(&editor), "E517: No buffers were wiped out");
        run(&mut editor, ":2b<CR>x:bd<CR>");
        assert_eq!(
            message_text(&editor),
            "E89: No write since last change for buffer 2 (add ! to override)"
        );
        run(&mut editor, ":e c.txt<CR>:b2<CR>:bd! 1 2<CR>");
        assert_eq!(message_text(&editor), "2 buffers deleted");
        assert_eq!(current_name(&editor), "c.txt");
    }

    #[test]
    fn deleting_the_last_listed_buffer_shows_an_empty_one() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        run(&mut editor, ":bd<CR>");
        assert_eq!(current_name(&editor), "[No Name]");
        assert_eq!(
            printed(&mut editor, "ls!"),
            [
                "  1u#    \"a.txt\"                        line 1",
                "  2 %a   \"[No Name]\"                    line 1",
            ]
        );
    }
}
