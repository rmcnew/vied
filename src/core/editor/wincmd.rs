//! Window and tab page commands: `CTRL-W` (`:help CTRL-W`), `:split` and its relatives,
//! `:close`, `:only`, `:resize`, the tab page commands (`:help tab-page-commands`), and the
//! current directory (`:help :cd`).

use crate::core::edit::{Count, Side, SizeChange, WindowCommand};
use crate::core::event::{DirectoryCheck, Effect};
use crate::core::ex::{CommandId, ExError};
use crate::core::layout::{Direction, WindowId};
use crate::core::location::{EnvId, Location};
use crate::core::options::OptionId;
use crate::core::text::display_col_of;

use super::Editor;
use super::buflist::ReturnColumn;
use super::excmd::ExCall;
use super::windows::Leave;

/// The size a window asks for to be as big as it can be (Vim's 9999).
const AS_BIG_AS_POSSIBLE: usize = 9999;

/// Which tab page to go to (Vim's `goto_tabpage()` argument).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabTarget {
    /// The next one, wrapping around (`gt`).
    Next,
    /// `n` back, wrapping around (`gT`).
    Back(usize),
    /// The last one.
    Last,
    /// Tab page `n`, from 1.
    Number(usize),
}

/// Whose directory a directory command changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DirScope {
    /// `:cd`.
    Global,
    /// `:tcd`.
    Tab,
    /// `:lcd`.
    Window,
}

/// Returns `true` if the range before a command's name ends in `-` and digits, as in
/// `:-tabmove` and `:-2tabmove` (Vim's get_tabpage_arg() looks back the same way).
fn minus_before_name(source: &str) -> bool {
    let name = source
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(source.len());
    source
        .get(..name)
        .unwrap_or("")
        .trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ' || c == '\t')
        .ends_with('-')
}

impl Editor {
    // ---------------------------------------------------------------------------------------
    // CTRL-W.
    // ---------------------------------------------------------------------------------------

    /// Runs a `CTRL-W` command (`:help CTRL-W`).
    pub(super) fn window_command(&mut self, command: WindowCommand, count: Option<Count>) {
        let n = count.map(Count::get);
        match command {
            WindowCommand::Split => self.split_command(Direction::Column, n, None, false),
            WindowCommand::VerticalSplit => self.split_command(Direction::Row, n, None, false),
            WindowCommand::New => self.split_command(Direction::Column, n, None, true),
            WindowCommand::SplitAlternate => self.split_alternate(n),
            WindowCommand::Quit => self.quit(false),
            WindowCommand::Close => self.close_command(None, false, false),
            WindowCommand::Only => self.only_command(None, false),
            WindowCommand::Go(side) => self.go_to_side(side, n.unwrap_or(1)),
            WindowCommand::Next | WindowCommand::Previous => {
                let ids = self.window_ids();
                let current = self.window_number() - 1;
                let index = match n {
                    Some(n) => n.min(ids.len()) - 1,
                    None if command == WindowCommand::Next => (current + 1) % ids.len(),
                    None => (current + ids.len() - 1) % ids.len(),
                };
                if let Some(&id) = ids.get(index) {
                    self.enter_window(id);
                }
            }
            WindowCommand::Top | WindowCommand::Bottom => {
                let ids = self.window_ids();
                let id = if command == WindowCommand::Top {
                    ids.first()
                } else {
                    ids.last()
                };
                if let Some(&id) = id {
                    self.enter_window(id);
                }
            }
            WindowCommand::LastAccessed => match self.tab.previous {
                Some(id) if self.tab.layout.contains(id) => {
                    self.enter_window(id);
                }
                _ => self.fail(),
            },
            WindowCommand::Rotate { downwards } => {
                let current = self.window_id();
                let status = self.status_lines();
                let count = n.unwrap_or(1);
                if let Err(error) = self.tab.layout.rotate(current, downwards, count, status) {
                    self.error(error.to_string());
                }
                self.layout();
            }
            WindowCommand::Exchange => {
                let current = self.window_id();
                match self.tab.layout.exchange(current, n, self.status_lines()) {
                    Some(other) => {
                        self.enter_window(other);
                        self.layout();
                    }
                    None => self.fail(),
                }
            }
            WindowCommand::MoveToEdge(side) => self.move_to_edge(side),
            WindowCommand::MoveToTab => self.move_to_tab(n),
            WindowCommand::Equalize => {
                let sizes = self.size_options();
                self.tab.layout.equalize(None, self.tab.current, sizes);
                self.layout();
            }
            WindowCommand::Height(change) => self.resize_window(Direction::Column, change, n),
            WindowCommand::Width(change) => self.resize_window(Direction::Row, change, n),
            WindowCommand::ClosePreview => {}
            WindowCommand::CommandLine => self.enter_command_line(count),
        }
    }

    /// `CTRL-W h`, `j`, `k`, `l`: the window `count` steps away on `side`, at the cursor's
    /// screen row or column (Vim's `win_goto_ver()` and `win_goto_hor()`).
    fn go_to_side(&mut self, side: Side, count: usize) {
        let current = self.window_id();
        let Some(area) = self.tab.layout.area(current, self.status_lines()) else {
            return;
        };
        let (row, col) = self.cursor_offset();
        let (direction, forward, at) = match side {
            Side::Top => (Direction::Column, false, area.x + col),
            Side::Bottom => (Direction::Column, true, area.x + col),
            Side::Left => (Direction::Row, false, area.y + row),
            Side::Right => (Direction::Row, true, area.y + row),
        };
        let target = self
            .tab
            .layout
            .neighbor(current, direction, forward, count, at);
        self.enter_window(target);
    }

    /// The cursor's row and column in the current window's text area.
    fn cursor_offset(&self) -> (usize, usize) {
        let Some(geometry) = self.geometry() else {
            return (0, 0);
        };
        let cursor = self.window.cursor();
        let top = self.window.top_line().get();
        let line = cursor.line.get();
        let above: usize = if line > top {
            geometry.rows_from(top).take(line - top).sum()
        } else {
            0
        };
        let column = self
            .text()
            .and_then(|t| t.line(cursor.line))
            .map_or(0, |l| display_col_of(l, cursor.col, geometry.tabstop).get());
        let (row, col) = if geometry.wrap {
            let width = geometry.width.max(1);
            (above + column / width, column % width)
        } else {
            (above, column.saturating_sub(self.window.left_col().get()))
        };
        (
            row.min(geometry.height.saturating_sub(1)),
            col.min(geometry.width.saturating_sub(1)),
        )
    }

    /// `CTRL-W K`, `J`, `H`, `L`: moves the current window to a side of the screen, the
    /// whole width or height (Vim's `win_totop()`).
    fn move_to_edge(&mut self, side: Side) {
        if self.tab.layout.len() == 1 {
            self.fail();
            return;
        }
        let current = self.window_id();
        let height = self.window.height();
        let prefer = crate::core::layout::ClosePreference {
            below: self.flag_option(OptionId::SplitBelow),
            right: self.flag_option(OptionId::SplitRight),
        };
        let sizes = self.size_options();
        let Ok(removed) = self.tab.layout.remove(current, prefer, sizes.status) else {
            return;
        };
        let (direction, at_end) = match side {
            Side::Top => (Direction::Column, false),
            Side::Bottom => (Direction::Column, true),
            Side::Left => (Direction::Row, false),
            Side::Right => (Direction::Row, true),
        };
        let edge = self
            .tab
            .layout
            .split_edge(current, direction, at_end, None, sizes.status);
        if let Err(error) = edge {
            // The window was removed from the tree: put it back anywhere rather than lose it.
            self.error(error.to_string());
            let anchor = self.tab.layout.first_window();
            if let Some(anchor) = anchor {
                let request = crate::core::layout::SplitRequest {
                    direction,
                    after: at_end,
                    size: None,
                    equalize: true,
                    sizes,
                };
                let _ = self.tab.layout.split(anchor, current, request);
            }
        } else {
            // Vim equalizes whatever 'equalalways' says: both ways if the window left a row
            // to go to the top or bottom, or left a column to go to a side.
            let along = (removed.direction == direction).then_some(direction);
            self.tab.layout.equalize_around(along, current, sizes);
            if direction == Direction::Column {
                let status = self.status_lines();
                let _ = self
                    .tab
                    .layout
                    .set_size(current, Direction::Column, height, status);
                if self.flag_option(OptionId::EqualAlways) {
                    self.tab
                        .layout
                        .equalize_around(Some(Direction::Column), current, sizes);
                }
            }
        }
        self.layout();
    }

    /// `CTRL-W T`: moves the current window to a new tab page, after the current one or as
    /// tab page `count`.
    fn move_to_tab(&mut self, count: Option<usize>) {
        if self.tab.layout.len() == 1 {
            self.info("Already only one window");
            return;
        }
        let index = match count {
            Some(n) => n.saturating_sub(1),
            None => self.tab_index + 1,
        };
        let window = self.window.clone();
        let current = self.window_id();
        // Closing the window leaves its buffer to the new tab page's copy, and its location
        // list, with the jobs that fill it, to the window it becomes.
        self.close_window(current, Leave::Hide);
        self.new_tab(index);
        let moved = self.window_id();
        self.adopt_location_list(current, moved);
        self.window = window;
        self.entered_window();
        self.layout();
    }

    /// `CTRL-W +`, `-`, `_`, `>`, `<`, `|` and `:resize`.
    pub(super) fn resize_window(
        &mut self,
        direction: Direction,
        change: SizeChange,
        n: Option<usize>,
    ) {
        let current = self.window_id();
        let size = match direction {
            Direction::Column => self.window.height(),
            Direction::Row => self.window.width(),
        };
        let text = match change {
            SizeChange::Increase => size.saturating_add(n.unwrap_or(1)),
            SizeChange::Decrease => size.saturating_sub(n.unwrap_or(1)),
            SizeChange::Set => n.unwrap_or(AS_BIG_AS_POSSIBLE),
        };
        let status = self.status_lines();
        let _ = self
            .tab
            .layout
            .set_size(current, direction, text.max(1), status);
        self.layout();
    }

    // ---------------------------------------------------------------------------------------
    // Splitting.
    // ---------------------------------------------------------------------------------------

    /// `:split`, `:vsplit`, `:new`, `:vnew`, `CTRL-W s`, `CTRL-W v`, `CTRL-W n`: splits the
    /// current window, then edits `file` in the new window, or an empty buffer if `new`.
    fn split_command(
        &mut self,
        direction: Direction,
        size: Option<usize>,
        file: Option<&ExCall>,
        new: bool,
    ) {
        // Arguments that are not valid fail before the window is split, as in Vim, which
        // checks the command line before running it (finding M-9).
        if let Some(call) = file
            && (self.ex_file_arg(call).is_err() || self.read_options_of(call).is_err())
        {
            return;
        }
        if !self.split_window(direction, size, None) {
            return;
        }
        match file {
            Some(call) => self.ex_edit(call),
            None if new => {
                self.set_pcmark();
                let next = self.add_buffer(None, None);
                self.show_buffer(next, Leave::Hide, ReturnColumn::FirstNonBlank);
            }
            None => {}
        }
    }

    /// `CTRL-W ^`: splits and edits the alternate file, or buffer `number`.
    fn split_alternate(&mut self, number: Option<usize>) {
        let target = match number {
            Some(n) => match self.buffer_by_number(n) {
                Some(buffer) => buffer,
                None => {
                    self.error(format!("E86: Buffer {n} does not exist"));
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
        if !self.split_window(Direction::Column, None, None) {
            return;
        }
        self.set_pcmark();
        self.show_buffer(target, Leave::Hide, ReturnColumn::FirstNonBlank);
    }

    /// `:[N]sp[lit] [file]`, `:vs[plit]`, `:new`, `:vne[w]` (`:help :split`).
    pub(super) fn ex_split(&mut self, call: &ExCall) {
        let vertical = matches!(call.id(), Some(CommandId::Vsplit | CommandId::Vnew));
        let new = matches!(call.id(), Some(CommandId::New | CommandId::Vnew));
        let direction = if vertical || self.vertical {
            Direction::Row
        } else {
            Direction::Column
        };
        let size = (call.addr_count > 0)
            .then_some(call.line2)
            .filter(|&n| n > 0);
        let file = (!call.command.args.is_empty()).then_some(call);
        self.split_command(direction, size, file, new);
    }

    /// `:vert[ical] {cmd}`: runs `cmd`, splitting vertically (`:help :vertical`).
    pub(super) fn ex_vertical(&mut self, call: &ExCall) {
        let outer = std::mem::replace(&mut self.vertical, true);
        self.run_ex(&call.command.args);
        self.vertical = outer;
    }

    /// `:[N]winc[md] {arg}`: as `CTRL-W {arg}` (`:help :wincmd`).
    pub(super) fn ex_wincmd(&mut self, call: &ExCall) {
        let args = call.command.args.as_str();
        let mut chars = args.chars();
        let Some(key) = chars.next() else {
            self.ex_error(&ExError::ArgumentRequired);
            return;
        };
        let rest = chars.as_str().trim_start();
        let next = match rest.strip_prefix('|') {
            Some(next) => Some(next),
            None if rest.is_empty() => None,
            None => {
                self.ex_error(&ExError::TrailingCharacters {
                    args: rest.to_string(),
                });
                return;
            }
        };
        let Some(command) = WindowCommand::from_key(key) else {
            self.ex_error(&ExError::InvalidArgument);
            return;
        };
        let count = (call.addr_count > 0)
            .then_some(call.line2)
            .and_then(Count::new);
        self.window_command(command, count);
        if let Some(next) = next
            && !self.failed
        {
            self.run_ex(next);
        }
    }

    // ---------------------------------------------------------------------------------------
    // Closing.
    // ---------------------------------------------------------------------------------------

    /// The window with number `number` in the current tab page, or the last window if there
    /// are fewer (Vim's ADDR_WINDOWS addresses).
    fn window_numbered(&self, number: usize) -> Option<WindowId> {
        let ids = self.window_ids();
        let index = number.clamp(1, ids.len().max(1)) - 1;
        ids.get(index).copied()
    }

    /// `:[N]clo[se][!]` and `:[N]hid[e]` (`:help :close`, `:help :hide`): closes the window,
    /// keeping its buffer if it has changes no other window shows, which needs 'hidden' or
    /// `!` for `:close` (Vim's `ex_win_close()`).
    fn close_command(&mut self, number: Option<usize>, force: bool, hide: bool) {
        let id = match number {
            Some(n) => match self.window_numbered(n) {
                Some(id) => id,
                None => return,
            },
            None => self.window_id(),
        };
        let Some(buffer) = self
            .window_by_id(id)
            .map(crate::core::layout::Window::buffer)
        else {
            return;
        };
        let hidden = hide || self.flag_option(OptionId::Hidden);
        let need_hide = self.needs_hiding(buffer);
        if need_hide && !hidden && !force {
            self.error("E37: No write since last change (add ! to override)");
            return;
        }
        let leave = if !need_hide && !hidden {
            Leave::Unload
        } else {
            Leave::Hide
        };
        if !self.close_window(id, leave) {
            self.error("E444: Cannot close last window");
        }
    }

    /// `:close` and `:hide`.
    pub(super) fn ex_close(&mut self, call: &ExCall) {
        let number = (call.addr_count > 0).then_some(call.line2);
        let hide = call.id() == Some(CommandId::Hide);
        self.close_command(number, call.command.bang, hide);
    }

    /// `:[N]on[ly][!]`, `CTRL-W o` (`:help :only`): closes the other windows of the tab page.
    /// A window whose buffer has changes that no other window shows stays, unless 'hidden'
    /// or `!` lets it hide the buffer (Vim's `close_others()`).
    fn only_command(&mut self, number: Option<usize>, force: bool) {
        if let Some(n) = number
            && let Some(id) = self.window_numbered(n)
        {
            self.enter_window(id);
        }
        if self.tab.layout.len() == 1 {
            self.info("Already only one window");
            return;
        }
        let hidden = self.flag_option(OptionId::Hidden);
        let current = self.window_id();
        for id in self.window_ids() {
            if id == current {
                continue;
            }
            let Some(buffer) = self
                .window_by_id(id)
                .map(crate::core::layout::Window::buffer)
            else {
                continue;
            };
            let modified = self.buffers.get(buffer).is_some_and(|b| b.is_modified());
            let abandon = hidden || !modified || self.windows_showing(buffer) > 1 || force;
            if !abandon {
                continue;
            }
            let leave = if !hidden && !modified {
                Leave::Unload
            } else {
                Leave::Hide
            };
            self.close_window(id, leave);
        }
        if self.tab.layout.len() > 1 {
            self.error("E445: Other window contains changes");
        }
    }

    /// `:only`.
    pub(super) fn ex_only(&mut self, call: &ExCall) {
        let number = (call.addr_count > 0).then_some(call.line2);
        self.only_command(number, call.command.bang);
    }

    /// `:[N]res[ize] [+-]n` (`:help :resize`); with `:vertical`, the width.
    pub(super) fn ex_resize(&mut self, call: &ExCall) {
        if call.addr_count > 0
            && let Some(id) = self.window_numbered(call.line2)
        {
            let current = self.window_id();
            let args = call.command.args.clone();
            let vertical = self.vertical;
            self.enter_window(id);
            self.resize_args(&args, vertical);
            self.enter_window(current);
            return;
        }
        let args = call.command.args.clone();
        self.resize_args(&args, self.vertical);
    }

    fn resize_args(&mut self, args: &str, vertical: bool) {
        let direction = if vertical {
            Direction::Row
        } else {
            Direction::Column
        };
        let args = args.trim();
        let (change, digits) = if let Some(rest) = args.strip_prefix('+') {
            (SizeChange::Increase, rest)
        } else if let Some(rest) = args.strip_prefix('-') {
            (SizeChange::Decrease, rest)
        } else {
            (SizeChange::Set, args)
        };
        // As Vim's atol(): leading digits count, the rest is ignored, and a number too large
        // gives the largest.
        let end = digits
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(digits.len());
        let n = digits
            .get(..end)
            .filter(|d| !d.is_empty())
            .map(|d| d.parse::<usize>().unwrap_or(usize::MAX));
        let n = match (change, n) {
            (SizeChange::Set, None) if args.is_empty() => None,
            (SizeChange::Set, None) => Some(1),
            (_, n) => Some(n.unwrap_or(0)),
        };
        self.resize_window(direction, change, n);
    }

    // ---------------------------------------------------------------------------------------
    // Tab pages.
    // ---------------------------------------------------------------------------------------

    /// Goes to a tab page (Vim's `goto_tabpage()`).
    fn goto_tabpage(&mut self, target: TabTarget) {
        let count = self.tab_count();
        if count == 1 {
            if matches!(target, TabTarget::Number(n) if n > 1) {
                self.fail();
            }
            return;
        }
        let index = match target {
            TabTarget::Next => (self.tab_index + 1) % count,
            TabTarget::Back(n) => (self.tab_index + count - n % count) % count,
            TabTarget::Last => count - 1,
            TabTarget::Number(n) if (1..=count).contains(&n) => n - 1,
            TabTarget::Number(_) => {
                self.fail();
                return;
            }
        };
        self.goto_tab(index);
    }

    /// `gt` and `gT` (`:help gt`).
    pub(super) fn tab_key(&mut self, next: bool, count: Option<Count>) {
        let target = match (next, count) {
            (true, None) => TabTarget::Next,
            (true, Some(n)) => TabTarget::Number(n.get()),
            (false, n) => TabTarget::Back(n.map_or(1, Count::get)),
        };
        self.goto_tabpage(target);
    }

    /// The tab page a tab command's argument or count names (Vim's `get_tabpage_arg()`), from
    /// 1; 0 for `:tabmove` means before the first. `None` after an error.
    fn tab_argument(&mut self, call: &ExCall) -> Option<usize> {
        let tabmove = call.id() == Some(CommandId::Tabmove);
        let lowest = usize::from(!tabmove);
        let last = self.tab_count();
        let current = self.tab_number();
        let args = call.command.args.trim();
        let invalid = |editor: &mut Self| {
            editor.ex_error(&ExError::InvalidArgumentValue {
                arg: args.to_string(),
            });
            None
        };
        if !args.is_empty() {
            let (relative, rest) = if let Some(rest) = args.strip_prefix('-') {
                (-1, rest)
            } else if let Some(rest) = args.strip_prefix('+') {
                (1, rest)
            } else {
                (0, args)
            };
            let number = if relative == 0 {
                if rest == "$" {
                    last
                } else {
                    match rest.parse::<usize>() {
                        Ok(n) if rest.bytes().all(|b| b.is_ascii_digit()) && n <= last => n,
                        _ => return invalid(self),
                    }
                }
            } else {
                let n = if rest.is_empty() {
                    1
                } else {
                    match rest.parse::<usize>() {
                        Ok(n) if n > 0 && rest.bytes().all(|b| b.is_ascii_digit()) => n,
                        _ => return invalid(self),
                    }
                };
                let moved = if relative > 0 {
                    current.checked_add(n)
                } else {
                    current
                        .checked_sub(n)
                        .and_then(|m| if tabmove { m.checked_sub(1) } else { Some(m) })
                };
                match moved {
                    Some(m) => m,
                    None => return invalid(self),
                }
            };
            if number < lowest || number > last {
                return invalid(self);
            }
            return Some(number);
        }
        if call.addr_count > 0 {
            if lowest == 1 && call.line2 == 0 {
                self.ex_error(&ExError::InvalidRange);
                return None;
            }
            let mut number = call.line2;
            if tabmove && minus_before_name(&call.source) {
                // `:-tabmove` moves one to the left (Vim's get_tabpage_arg()).
                number = match number.checked_sub(1) {
                    Some(n) => n,
                    None => {
                        self.ex_error(&ExError::InvalidRange);
                        return None;
                    }
                };
            }
            return Some(number);
        }
        Some(match call.id() {
            Some(CommandId::Tabnext) => {
                if current + 1 > last {
                    1
                } else {
                    current + 1
                }
            }
            Some(CommandId::Tabmove) => last,
            _ => current,
        })
    }

    /// `:tabn[ext] [N]`, `:tabp[revious] [N]`, `:tabN[ext] [N]`, `:tabfir[st]`, `:tabr[ewind]`,
    /// `:tabl[ast]` (`:help :tabnext`).
    pub(super) fn ex_tabnext(&mut self, call: &ExCall) {
        match call.id() {
            Some(CommandId::Tabfirst) => self.goto_tabpage(TabTarget::Number(1)),
            Some(CommandId::Tablast) => self.goto_tabpage(TabTarget::Last),
            Some(CommandId::Tabprevious) => {
                let args = call.command.args.trim();
                let n = if !args.is_empty() {
                    match args.parse::<usize>() {
                        Ok(n) if n > 0 && args.bytes().all(|b| b.is_ascii_digit()) => n,
                        _ => {
                            self.ex_error(&ExError::InvalidArgumentValue {
                                arg: args.to_string(),
                            });
                            return;
                        }
                    }
                } else if call.addr_count == 0 {
                    1
                } else if call.line2 < 1 {
                    self.ex_error(&ExError::InvalidRange);
                    return;
                } else {
                    call.line2
                };
                self.goto_tabpage(TabTarget::Back(n));
            }
            _ => {
                if let Some(n) = self.tab_argument(call) {
                    self.goto_tabpage(TabTarget::Number(n));
                }
            }
        }
    }

    /// `:[N]tabe[dit] [file]`, `:[N]tabnew [file]` (`:help :tabedit`): a new tab page after
    /// the current one or after tab page N (0 puts it first), editing `file` or an empty
    /// buffer.
    pub(super) fn ex_tabedit(&mut self, call: &ExCall) {
        let index = if call.addr_count == 0 {
            self.tab_index + 1
        } else {
            call.line2.min(self.tab_count())
        };
        self.new_tab(index);
        if call.command.args.is_empty() {
            self.set_pcmark();
            let next = self.add_buffer(None, None);
            self.show_buffer(next, Leave::Hide, ReturnColumn::FirstNonBlank);
        } else {
            self.ex_edit(call);
        }
    }

    /// `:tabc[lose][!] [N]` (`:help :tabclose`).
    pub(super) fn ex_tabclose(&mut self, call: &ExCall) {
        if self.tab_count() == 1 {
            self.error("E784: Cannot close last tab page");
            return;
        }
        let Some(number) = self.tab_argument(call) else {
            return;
        };
        self.close_tab(number - 1, call.command.bang);
    }

    /// Closes tab page `index` (from 0): its windows one by one, as `:close` would. A window
    /// whose buffer has changes it cannot hide stays, and so does the tab page.
    fn close_tab(&mut self, index: usize, force: bool) {
        let here = self.tab_index;
        self.goto_tab(index);
        if self.tab_index != index {
            return;
        }
        let tabs = self.tab_count();
        // Close the other windows first, then the last one, which closes the tab page.
        if self.tab.layout.len() > 1 {
            self.only_command(None, force);
        }
        if self.tab.layout.len() == 1 {
            self.close_command(None, force, false);
        }
        let closed = self.tab_count() < tabs;
        if closed && index != here {
            // Go back to the tab page that was current.
            let back = if here > index { here - 1 } else { here };
            self.goto_tab(back);
        }
    }

    /// `:tabo[nly][!] [N]` (`:help :tabonly`).
    pub(super) fn ex_tabonly(&mut self, call: &ExCall) {
        if self.tab_count() == 1 {
            self.info("Already only one tab page");
            return;
        }
        let Some(number) = self.tab_argument(call) else {
            return;
        };
        self.goto_tabpage(TabTarget::Number(number));
        let keep = self.tab_index;
        let force = call.command.bang;
        let mut index = 0;
        while index < self.tab_count() && self.tab_count() > 1 {
            if index == keep.min(self.tab_count() - 1) && index == self.tab_index {
                index += 1;
                continue;
            }
            let before = self.tab_count();
            let current = self.tab_index;
            self.close_tab(index, force);
            if self.tab_count() == before {
                // A window could not be closed: stop, as Vim does.
                self.goto_tab(current.min(self.tab_count() - 1));
                break;
            }
        }
    }

    /// `:[N]tabm[ove] [N]` (`:help :tabmove`): moves the current tab page after tab page N,
    /// counted before the move, or first for 0.
    pub(super) fn ex_tabmove(&mut self, call: &ExCall) {
        let Some(after) = self.tab_argument(call) else {
            return;
        };
        let current = self.tab_number();
        if after == current || after + 1 == current {
            return;
        }
        let index = if after >= current { after - 1 } else { after };
        self.move_tab(index);
    }

    /// `:tabs` (`:help :tabs`): lists the tab pages and their windows.
    pub(super) fn ex_tabs(&mut self) {
        let mut lines = Vec::new();
        let mut others = self.other_tabs.iter();
        for index in 0..self.tab_count() {
            lines.push(format!("Tab page {}", index + 1));
            let windows: Vec<(bool, crate::core::buffer::BufferId)> = if index == self.tab_index {
                self.window_ids()
                    .into_iter()
                    .filter_map(|id| {
                        let window = self.window_by_id(id)?;
                        Some((id == self.window_id(), window.buffer()))
                    })
                    .collect()
            } else {
                let Some(tab) = others.next() else {
                    break;
                };
                tab.layout
                    .windows()
                    .into_iter()
                    .filter_map(|id| Some((false, tab.windows.get(&id)?.buffer())))
                    .collect()
            };
            for (current, buffer) in windows {
                let buf = self.buffers.get(buffer);
                let modified = buf.is_some_and(|b| b.is_modified());
                let name = buf.map_or_else(|| "[No Name]".to_string(), |b| self.buffer_name(b));
                lines.push(format!(
                    "{} {} {name}",
                    if current { '>' } else { ' ' },
                    if modified { '+' } else { ' ' },
                ));
            }
        }
        self.show_output(lines);
    }

    // ---------------------------------------------------------------------------------------
    // The current directory.
    // ---------------------------------------------------------------------------------------

    /// `:cd`, `:tcd`, `:lcd` (`:help :cd`). The directory applies at once; the file service
    /// checks that it exists, and a directory that does not is taken back with E344.
    pub(super) fn ex_cd(&mut self, call: &ExCall) {
        let scope = match call.id() {
            Some(CommandId::Tcd) => DirScope::Tab,
            Some(CommandId::Lcd) => DirScope::Window,
            _ => DirScope::Global,
        };
        let Ok(arg) = self.ex_file_arg(call) else {
            return;
        };
        let previous = self.current_dir().cloned();
        let target = match arg.as_deref() {
            // Vim's `:cd` alone goes home; in a remote directory, to that environment's home.
            None => {
                let env = previous.as_ref().map_or(EnvId::Local, |d| d.env.clone());
                match self.env_home(&env).cloned() {
                    Some(home) => Location::new(env, home),
                    None => {
                        self.error("E472: Command failed");
                        return;
                    }
                }
            }
            Some("-") => match self.previous_cwd.clone() {
                Some(dir) => dir,
                None => {
                    self.error("E186: No previous directory");
                    return;
                }
            },
            Some(name) => match self.resolve_file(name) {
                Some(location) => location,
                None => return,
            },
        };
        self.previous_cwd = previous;
        self.set_dir(scope, target.clone());
        self.effects
            .push(Effect::CheckDirectory { location: target });
        self.update_file_registers();
        self.redraw = true;
    }

    /// Sets the directory of `scope`, clearing the narrower ones of the current tab page and
    /// window (Vim's `post_chdir()`).
    pub(super) fn set_dir(&mut self, scope: DirScope, dir: Location) {
        match scope {
            DirScope::Global => {
                self.tab.cwd = None;
                self.window.set_cwd(None);
                self.cwd = Some(dir);
            }
            DirScope::Tab => {
                self.window.set_cwd(None);
                self.tab.cwd = Some(dir);
            }
            DirScope::Window => self.window.set_cwd(Some(dir)),
        }
    }

    /// The file service's answer to [`Effect::CheckDirectory`]: a directory that exists takes
    /// its canonical name; one that does not is taken back wherever it is still current.
    pub(super) fn directory_checked(&mut self, location: &Location, check: DirectoryCheck) {
        let replace = |dir: &mut Option<Location>, with: Option<Location>| {
            if dir.as_ref() == Some(location) {
                *dir = with;
            }
        };
        let canonical = match &check {
            DirectoryCheck::Directory(canonical) => Some(location.with_path(canonical.clone())),
            DirectoryCheck::Missing | DirectoryCheck::NotADirectory => None,
        };
        let restore = if canonical.is_some() {
            canonical.clone()
        } else {
            self.previous_cwd.clone().filter(|p| p != location)
        };
        replace(&mut self.cwd, restore);
        let local = canonical.clone();
        replace(&mut self.tab.cwd, local.clone());
        for tab in &mut self.other_tabs {
            replace(&mut tab.cwd, local.clone());
        }
        let mut window_dir = self.window.cwd().cloned();
        replace(&mut window_dir, local.clone());
        self.window.set_cwd(window_dir);
        for tab in std::iter::once(&mut self.tab).chain(self.other_tabs.iter_mut()) {
            for window in tab.windows.values_mut() {
                let mut dir = window.cwd().cloned();
                replace(&mut dir, local.clone());
                window.set_cwd(dir);
            }
        }
        if canonical.is_none() {
            // Vim names the directory as typed; under the directory left, that is the part of
            // the name after it.
            let full = location.to_string();
            let name = self
                .previous_cwd
                .as_ref()
                .map(|dir| format!("{}/", dir.to_string().trim_end_matches('/')))
                .and_then(|dir| full.strip_prefix(&dir).map(str::to_string))
                .unwrap_or(full);
            self.error(format!("E344: Can't find directory \"{name}\" in cdpath"));
            self.error("E472: Command failed");
        }
        self.update_file_registers();
        self.redraw = true;
    }

    /// `:pw[d]` (`:help :pwd`).
    pub(super) fn ex_pwd(&mut self) {
        match self.current_dir() {
            Some(dir) => {
                let text = dir.to_string();
                self.info(text);
            }
            None => self.error("E187: Unknown"),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::core::editor::tests::{
        current_name, editor_with_files, files_config, keys, message_text, printed, run,
        with_option,
    };
    use crate::core::editor::{Editor, EditorConfig};
    use crate::core::event::{DirectoryCheck, Effect, Event, ServiceMessage};
    use crate::core::location::{EnvPath, Location};
    use crate::core::options::{OptionId, OptionValue};

    // Messages and buffer flags were checked against Vim 9.1.

    fn nohidden() -> EditorConfig {
        with_option(files_config(), OptionId::Hidden, OptionValue::Bool(false))
    }

    fn windows(editor: &Editor) -> usize {
        editor.window_ids().len()
    }

    fn modified(editor: &Editor) -> bool {
        editor.current_buffer().is_some_and(|b| b.is_modified())
    }

    fn exits(effects: &[Effect]) -> bool {
        effects.iter().any(|e| matches!(e, Effect::Exit(_)))
    }

    #[test]
    fn split_with_an_argument_that_is_not_valid_does_not_split() {
        // Finding M-9: the window was split before the argument was found wrong.
        for (command, error) in [
            (":sp ++enc=bogus other.txt<CR>", "E474"),
            (":vsp ++bad other.txt<CR>", "E474"),
            (":sp #<CR>", "E194"),
        ] {
            let mut editor = editor_with_files(files_config(), &["a.txt"]);
            run(&mut editor, command);
            assert_eq!(windows(&editor), 1, "{command}");
            let message = message_text(&editor);
            assert!(message.starts_with(error), "{command}: {message}");
        }
        // As in Vim, `++opt` without a file name is not used: the window is split.
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        run(&mut editor, ":sp ++enc=latin1<CR>");
        assert_eq!(windows(&editor), 2);
    }

    #[test]
    fn the_rightmost_window_can_be_one_column_wide() {
        // Its frame has no separator column, so one column of text is all it needs. The
        // widths are those of Vim 9.1 with 'columns' 80.
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let widths = |editor: &Editor| -> Vec<usize> {
            let layout = editor.layout_tree();
            layout
                .areas(editor.status_lines())
                .iter()
                .map(|a| a.width)
                .collect()
        };
        run(&mut editor, ":vsp<CR><C-w>l:vertical resize 1<CR>");
        assert_eq!(widths(&editor), vec![78, 1]);
        run(&mut editor, ":vertical resize 0<CR>");
        assert_eq!(widths(&editor), vec![78, 1]);
        run(&mut editor, "<C-w>h:vertical resize 999<CR>");
        assert_eq!(widths(&editor), vec![78, 1]);
        // Entering it makes it 'winwidth' columns wide.
        run(&mut editor, "<C-w>l");
        assert_eq!(widths(&editor), vec![59, 20]);
        // A column at the right edge: each of its windows can be one column wide.
        run(&mut editor, ":split<CR>:vertical resize 1<CR>");
        assert_eq!(widths(&editor), vec![78, 1, 1]);
    }

    #[test]
    fn resize_takes_any_number_and_counts_text_lines_without_a_status_line() {
        // Regression (review C-2): the size overflowed when added to the status line.
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        run(&mut editor, ":sp<CR>:resize<CR>");
        let biggest = editor.window().height();
        run(&mut editor, ":resize 1<CR>:resize 18446744073709551615<CR>");
        assert_eq!(editor.window().height(), biggest);
        run(&mut editor, ":resize 99999999999999999999999<CR>");
        assert_eq!(editor.window().height(), biggest);
        // Regression (review M-10): with 'laststatus' 0 the bottom window has no status line,
        // which `:resize` counted as text.
        run(&mut editor, ":set ls=0<CR><C-w>j:resize 3<CR>");
        assert_eq!(editor.window().height(), 3);
        run(&mut editor, "<C-w>+");
        assert_eq!(editor.window().height(), 4);
    }

    #[test]
    fn q_closes_a_window_whose_changes_another_window_shows() {
        let mut editor = editor_with_files(nohidden(), &["a.txt"]);
        run(&mut editor, ":sp<CR>x:q<CR>");
        assert_eq!(windows(&editor), 1);
        assert!(modified(&editor));
    }

    #[test]
    fn q_needs_bang_or_hidden_for_changes_no_other_window_shows() {
        let mut editor = editor_with_files(nohidden(), &["a.txt"]);
        run(&mut editor, ":new<CR>ix<Esc>:q<CR>");
        assert_eq!(
            message_text(&editor),
            "E37: No write since last change (add ! to override)"
        );
        assert_eq!(windows(&editor), 2);
        run(&mut editor, ":q!<CR>");
        assert_eq!(windows(&editor), 1);
        assert_eq!(current_name(&editor), "a.txt");

        // With 'hidden' the buffer stays, and a cursor on its first line is not remembered.
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        run(&mut editor, ":new<CR>ix<Esc>:q<CR>");
        assert_eq!(windows(&editor), 1);
        assert_eq!(
            printed(&mut editor, "ls"),
            [
                "  1 %a   \"a.txt\"                        line 1",
                "  2  h + \"[No Name]\"                    line 0",
            ]
        );
        run(&mut editor, ":new<CR>ix<CR>y<Esc>:q<CR>");
        assert_eq!(
            printed(&mut editor, "ls").last().map(String::as_str),
            Some("  3  h + \"[No Name]\"                    line 2")
        );
    }

    #[test]
    fn close_and_only_keep_the_last_window_and_changes() {
        let mut editor = editor_with_files(nohidden(), &["a.txt"]);
        run(&mut editor, ":close<CR>");
        assert_eq!(message_text(&editor), "E444: Cannot close last window");
        run(&mut editor, ":only<CR>");
        assert_eq!(message_text(&editor), "Already only one window");
        run(&mut editor, ":new<CR>ix<Esc><C-w>p:only<CR>");
        assert_eq!(message_text(&editor), "E445: Other window contains changes");
        assert_eq!(windows(&editor), 2);
        run(&mut editor, "<C-w>p:close<CR>");
        assert_eq!(
            message_text(&editor),
            "E37: No write since last change (add ! to override)"
        );
        run(&mut editor, "<C-w>p:only!<CR>");
        assert_eq!(windows(&editor), 1);
        assert_eq!(current_name(&editor), "a.txt");
    }

    #[test]
    fn qa_and_q_go_to_a_changed_buffer_instead_of_exiting() {
        let mut editor = editor_with_files(files_config(), &["a.txt", "b.txt"]);
        run(&mut editor, "x:bn<CR>");
        let effects = keys(&mut editor, ":qa<CR>");
        assert!(!exits(&effects));
        assert_eq!(current_name(&editor), "a.txt");
        assert_eq!(
            printed(&mut editor, "messages")
                .iter()
                .rev()
                .take(2)
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [
                "E162: No write since last change for buffer \"a.txt\"",
                "E37: No write since last change",
            ]
        );
        // `:q!` in the last window discards the current buffer's changes but not those of a
        // buffer no window shows: it goes there, unloading the buffer it leaves.
        run(&mut editor, ":bn<CR>x:q!<CR>");
        assert_eq!(current_name(&editor), "a.txt");
        assert_eq!(
            message_text(&editor),
            "E162: No write since last change for buffer \"a.txt\""
        );
        assert_eq!(
            printed(&mut editor, "ls"),
            [
                "  1 %a + \"a.txt\"                        line 1",
                "  2 #    \"b.txt\"                        line 1",
            ]
        );
        assert!(exits(&keys(&mut editor, ":qa!<CR>")));
    }

    #[test]
    fn q_in_the_last_window_needs_bang_for_its_changes_without_hidden() {
        let mut editor = editor_with_files(nohidden(), &["a.txt"]);
        let effects = keys(&mut editor, "x:q<CR>");
        assert!(!exits(&effects));
        assert_eq!(
            message_text(&editor),
            "E37: No write since last change (add ! to override)"
        );
        assert!(exits(&keys(&mut editor, ":q!<CR>")));
    }

    fn check(editor: &mut Editor, path: &str, check: DirectoryCheck) {
        let location = Location::local(EnvPath::new(path).expect("path"));
        let _ = editor.handle(Event::Service(ServiceMessage::DirectoryChecked {
            location,
            check,
        }));
    }

    fn directory(path: &str) -> DirectoryCheck {
        DirectoryCheck::Directory(EnvPath::new(path).expect("path"))
    }

    #[test]
    fn cd_changes_the_directory_that_the_file_service_then_checks() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        run(&mut editor, ":cd -<CR>");
        assert_eq!(message_text(&editor), "E186: No previous directory");
        let effects = keys(&mut editor, ":cd sub<CR>");
        let sub = Location::local(EnvPath::new("/test/sub").expect("path"));
        assert!(effects.contains(&Effect::CheckDirectory { location: sub }));
        assert_eq!(printed(&mut editor, "pwd"), ["/test/sub"]);
        assert_eq!(current_name(&editor), "/test/a.txt");
        // The directory takes the name the file service found for it.
        check(&mut editor, "/test/sub", directory("/test/real"));
        assert_eq!(printed(&mut editor, "pwd"), ["/test/real"]);
        run(&mut editor, ":cd -<CR>");
        assert_eq!(printed(&mut editor, "pwd"), ["/test"]);
        assert_eq!(current_name(&editor), "a.txt");

        for answer in [DirectoryCheck::Missing, DirectoryCheck::NotADirectory] {
            run(&mut editor, ":cd nope<CR>");
            check(&mut editor, "/test/nope", answer);
            assert_eq!(
                printed(&mut editor, "messages")
                    .iter()
                    .rev()
                    .take(2)
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                [
                    "E472: Command failed",
                    "E344: Can't find directory \"nope\" in cdpath",
                ]
            );
            assert_eq!(printed(&mut editor, "pwd"), ["/test"]);
        }
    }

    #[test]
    fn tcd_and_lcd_set_narrower_directories_that_cd_clears() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        run(&mut editor, ":tcd sub<CR>");
        assert_eq!(printed(&mut editor, "pwd"), ["/test/sub"]);
        // A new tab page starts in the tab page's directory; `:cd` clears its own.
        run(&mut editor, ":tabnew<CR>");
        assert_eq!(printed(&mut editor, "pwd"), ["/test/sub"]);
        run(&mut editor, ":cd /test<CR>");
        assert_eq!(printed(&mut editor, "pwd"), ["/test"]);
        run(&mut editor, ":tabnext 1<CR>");
        assert_eq!(printed(&mut editor, "pwd"), ["/test/sub"]);
        // New windows and tab pages start in the window's directory.
        run(&mut editor, ":lcd /<CR>");
        assert_eq!(printed(&mut editor, "pwd"), ["/"]);
        run(&mut editor, ":sp<CR><C-w>j");
        assert_eq!(printed(&mut editor, "pwd"), ["/"]);
        run(&mut editor, ":new<CR>");
        assert_eq!(printed(&mut editor, "pwd"), ["/"]);
        run(&mut editor, ":tabnew<CR>");
        assert_eq!(printed(&mut editor, "pwd"), ["/"]);
        run(&mut editor, ":cd /test<CR>");
        assert_eq!(printed(&mut editor, "pwd"), ["/test"]);
    }
}
