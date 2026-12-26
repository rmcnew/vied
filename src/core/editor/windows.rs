//! Windows and tab pages (`:help windows`, `:help tab-page`, design §8.1).
//!
//! The current window is [`Editor::window`]; the other windows of the current tab page are in
//! [`TabPage::windows`], with the split tree in [`TabPage::layout`]. The current tab page is
//! [`Editor::tab`]; the others are in `other_tabs`, in order, the current one belonging at
//! `tab_index`. Keeping the current window and tab page in fields of their own lets the rest of
//! the editor use them directly; switching moves them in and out of the maps.

use std::collections::BTreeMap;

use crate::core::buffer::{Buffer, BufferId, BufferKind, LoadState};
use crate::core::edit::Mode;
use crate::core::event::Effect;
use crate::core::layout::{
    ClosePreference, Direction, Layout, SizeOptions, SplitRequest, StatusLines, Window, WindowArea,
    WindowId,
};
use crate::core::location::{EnvPath, Location};
use crate::core::options::{OptionContext, OptionId};
use crate::core::text::{Bias, ByteCol, ChangeSet, LineIdx, Position};

use super::Editor;

/// The ID of the first window, as in Vim.
pub(super) const FIRST_WINDOW: WindowId = WindowId::new(1000);

/// A tab page: a split tree of windows (`:help tab-page`).
#[derive(Debug, Clone)]
pub(super) struct TabPage {
    pub(super) layout: Layout,
    /// The window that is current in the tab page.
    pub(super) current: WindowId,
    /// The window that was current before it (`:help CTRL-W_p`).
    pub(super) previous: Option<WindowId>,
    /// The windows of the tab page, except the editor's current window while the tab page is
    /// the current one.
    pub(super) windows: BTreeMap<WindowId, Window>,
    /// The tab page's own working directory (`:help :tcd`).
    pub(super) cwd: Option<Location>,
    /// The buffer of the tab page's file tree, once it has one.
    pub(super) tree: Option<BufferId>,
    /// The tab page's diff mode (`:help diff`: each tab page has its own).
    pub(super) diff: super::diff::DiffGroup,
}

impl TabPage {
    pub(super) fn new(window: WindowId, width: usize, height: usize) -> Self {
        Self {
            layout: Layout::new(window, width, height),
            current: window,
            previous: None,
            windows: BTreeMap::new(),
            cwd: None,
            tree: None,
            diff: super::diff::DiffGroup::default(),
        }
    }
}

/// A window as the screen shows it.
#[derive(Debug, Clone, Copy)]
pub struct ScreenWindow<'a> {
    /// Where it is on the screen: rows count from the top of the screen.
    pub area: WindowArea,
    /// The window.
    pub window: &'a Window,
    /// It is the current window.
    pub current: bool,
}

/// What the tab line shows for a tab page (`:help tabline`), as Vim's default tab line has
/// it: the number of windows when there is more than one, `+` when a buffer in the tab page
/// has changes, and the name of the current window's buffer with its directories shortened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabLabel {
    /// The number of windows in the tab page.
    pub windows: usize,
    /// A buffer shown in the tab page has changes.
    pub modified: bool,
    /// The name of the buffer in the tab page's current window.
    pub name: String,
    /// It is the current tab page.
    pub current: bool,
}

/// How the files given at startup are shown (`vim -o`, `-O`, `-p`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Arrangement {
    /// One window per file, stacked from top to bottom (`-o`).
    Stacked,
    /// One window per file, side by side from left to right (`-O`).
    SideBySide,
    /// One tab page per file (`-p`).
    TabPages,
}

/// The most tab pages `-p` opens (Vim's default 'tabpagemax').
pub const MAX_STARTUP_TABS: usize = 10;

/// How a closed window leaves its buffer (Vim's `win_close()` argument).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Leave {
    /// The buffer stays loaded, hidden, if no other window shows it.
    Hide,
    /// The buffer is unloaded, its changes discarded, if no other window shows it.
    Unload,
}

/// Remembers where a closed window's cursor was in its buffer. As in Vim, where
/// `close_buffer()` passes line 0 for a cursor on the first line and `buflist_setfpos()`
/// ignores line 0, a cursor on the first line keeps the position remembered before; a buffer
/// never left elsewhere then has none, which `:ls` shows as line 0.
fn remember_closed_cursor(buffer: Option<&mut Buffer>, cursor: Position) {
    if cursor.line.get() > 0
        && let Some(buffer) = buffer
    {
        buffer.set_last_cursor(cursor);
    }
}

/// Shortens each directory in a file name to its first character, as Vim's tab line does
/// (`shorten_dir()`): `src/core/mod.rs` becomes `s/c/mod.rs`.
fn shorten_dirs(name: &str) -> String {
    let Some((dirs, file)) = name.rsplit_once('/') else {
        return name.to_string();
    };
    let mut short = String::with_capacity(name.len());
    for dir in dirs.split('/') {
        // Keep a leading dot, so that hidden directories stay recognizable.
        let take = if dir.starts_with('.') { 2 } else { 1 };
        short.extend(dir.chars().take(take));
        short.push('/');
    }
    short.push_str(file);
    short
}

impl Editor {
    // ---------------------------------------------------------------------------------------
    // Finding windows.
    // ---------------------------------------------------------------------------------------

    /// Returns the ID of the current window.
    #[must_use]
    pub fn window_id(&self) -> WindowId {
        self.tab.current
    }

    /// Returns a window of the current tab page.
    #[must_use]
    pub fn window_by_id(&self, id: WindowId) -> Option<&Window> {
        if id == self.tab.current {
            Some(&self.window)
        } else {
            self.tab.windows.get(&id)
        }
    }

    /// Returns the windows of the current tab page in window-number order (`:help winnr()`).
    #[must_use]
    pub fn window_ids(&self) -> Vec<WindowId> {
        self.tab.layout.windows()
    }

    /// Returns the number of the current window, counting from 1 (`:help winnr()`).
    #[must_use]
    pub fn window_number(&self) -> usize {
        self.window_ids()
            .iter()
            .position(|&w| w == self.tab.current)
            .map_or(1, |n| n + 1)
    }

    /// Returns the split tree of the current tab page.
    #[must_use]
    pub fn layout_tree(&self) -> &Layout {
        &self.tab.layout
    }

    /// Returns the number of tab pages.
    #[must_use]
    pub fn tab_count(&self) -> usize {
        self.other_tabs.len() + 1
    }

    /// Returns the number of the current tab page, counting from 1 (`:help tabpagenr()`).
    #[must_use]
    pub fn tab_number(&self) -> usize {
        self.tab_index + 1
    }

    /// The current directory (`:help current-directory`): the window's own (`:lcd`), the tab
    /// page's (`:tcd`), or the global one (`:cd`).
    pub(super) fn current_dir(&self) -> Option<&Location> {
        self.window
            .cwd()
            .or(self.tab.cwd.as_ref())
            .or(self.cwd.as_ref())
    }

    /// A buffer's name as `:ls` and the tab line show it: relative to the current directory
    /// if the file is in it, with `~` for the home directory otherwise (Vim's
    /// `home_replace()`), or `[No Name]`.
    #[must_use]
    pub fn buffer_name(&self, buffer: &Buffer) -> String {
        match buffer.location() {
            Some(location) => self.location_name(location),
            None => buffer.display_name(),
        }
    }

    /// A file's name as [`Editor::buffer_name`] shows it.
    #[must_use]
    pub fn location_name(&self, location: &Location) -> String {
        let path = location.path.as_bytes();
        let under = |dir: Option<&EnvPath>| {
            let dir = dir?.as_bytes();
            let dir = dir.strip_suffix(b"/").unwrap_or(dir);
            path.strip_prefix(dir)?.strip_prefix(b"/")
        };
        let cwd = self
            .current_dir()
            .filter(|dir| dir.env == location.env)
            .map(|dir| &dir.path);
        if let Some(rest) = under(cwd).filter(|r| !r.is_empty()) {
            return String::from_utf8_lossy(rest).into_owned();
        }
        if let Some(rest) = under(self.env_home(&location.env)) {
            let rest = String::from_utf8_lossy(rest);
            return if location.env.is_local() {
                format!("~/{rest}")
            } else {
                format!("{}/~/{rest}", location.env)
            };
        }
        location.to_string()
    }

    /// The local options of `window` and its buffer.
    #[must_use]
    pub fn window_option_context<'a>(&'a self, window: &'a Window) -> OptionContext<'a> {
        OptionContext {
            window: Some(window.options()),
            buffer: self.buffers.get(window.buffer()).map(|b| b.options()),
        }
    }

    /// Every window in every tab page except the current one.
    fn other_windows_mut(&mut self) -> impl Iterator<Item = &mut Window> {
        self.tab.windows.values_mut().chain(
            self.other_tabs
                .iter_mut()
                .flat_map(|tab| tab.windows.values_mut()),
        )
    }

    /// Every window in every tab page, to change.
    pub(super) fn all_windows_mut(&mut self) -> impl Iterator<Item = &mut Window> {
        std::iter::once(&mut self.window)
            .chain(self.tab.windows.values_mut())
            .chain(
                self.other_tabs
                    .iter_mut()
                    .flat_map(|tab| tab.windows.values_mut()),
            )
    }

    /// Every window in every tab page.
    pub(super) fn all_windows(&self) -> impl Iterator<Item = &Window> {
        std::iter::once(&self.window)
            .chain(self.tab.windows.values())
            .chain(self.other_tabs.iter().flat_map(|tab| tab.windows.values()))
    }

    /// The number of windows, in all tab pages, that show `buffer`.
    pub(super) fn windows_showing(&self, buffer: BufferId) -> usize {
        self.all_windows().filter(|w| w.buffer() == buffer).count()
    }

    /// The total number of windows in all tab pages.
    pub(super) fn window_total(&self) -> usize {
        1 + self.tab.windows.len()
            + self
                .other_tabs
                .iter()
                .map(|tab| tab.windows.len())
                .sum::<usize>()
    }

    // ---------------------------------------------------------------------------------------
    // Screen layout.
    // ---------------------------------------------------------------------------------------

    /// When the windows at the bottom have a status line ('laststatus').
    pub(super) fn status_lines(&self) -> StatusLines {
        StatusLines::from_laststatus(
            self.options
                .number(OptionId::LastStatus, OptionContext::default()),
        )
    }

    /// The options that decide the sizes of windows: 'laststatus', 'winheight', 'winwidth'.
    pub(super) fn size_options(&self) -> SizeOptions {
        SizeOptions {
            status: self.status_lines(),
            height: self.number_option(OptionId::WinHeight),
            width: self.number_option(OptionId::WinWidth),
        }
    }

    /// Returns `true` if the tab line is shown ('showtabline').
    #[must_use]
    pub fn shows_tab_line(&self) -> bool {
        match self
            .options
            .number(OptionId::ShowTabLine, OptionContext::default())
        {
            i64::MIN..=0 => false,
            1 => self.tab_count() > 1,
            _ => true,
        }
    }

    /// The rows above the windows: the tab line, if it is shown.
    fn top_rows(&self) -> usize {
        usize::from(self.shows_tab_line() && self.screen_height > 2)
    }

    /// The size of the area the windows share: the screen without the tab line and the
    /// command line.
    fn window_area(&self) -> (usize, usize) {
        let height = usize::from(self.screen_height)
            .saturating_sub(1 + self.top_rows())
            .max(1);
        (usize::from(self.screen_width).max(1), height)
    }

    /// Fits the current tab page to the screen and every window to its area, then scrolls
    /// each window to its cursor.
    pub(super) fn layout(&mut self) {
        let (width, height) = self.window_area();
        let status = self.status_lines();
        if (self.tab.layout.width(), self.tab.layout.height()) != (width, height) {
            self.tab.layout.resize(width, height, status);
        }
        // Status lines that 'laststatus' gave back while this tab page was not current, or
        // that a window left without text needs; [`Editor::option_changed`] reports it when
        // there is no room.
        let _ = self.tab.layout.fit_status_lines(status);
        for area in self.tab.layout.areas(status) {
            let id = area.window;
            self.with_window(id, |editor| {
                // The text gets what the gutter leaves, but at least one column.
                let gutter = editor.gutter(&editor.window).width();
                let width = area.width.saturating_sub(gutter).max(1);
                editor.window.resize(width, area.height);
                editor.clamp_cursor_of_window();
                editor.scroll_to_cursor();
            });
        }
        self.redraw = true;
    }

    /// Lays the windows out again when a gutter changed width: the number column grows with
    /// the number of lines, and the sign column comes and goes with the signs.
    pub(super) fn fit_gutters(&mut self) {
        let status = self.status_lines();
        let changed = self.tab.layout.areas(status).into_iter().any(|area| {
            self.window_by_id(area.window).is_some_and(|window| {
                let gutter = self.gutter(window).width();
                window.width() != area.width.saturating_sub(gutter).max(1)
            })
        });
        if changed {
            self.layout();
        }
    }

    /// Returns the windows of the current tab page as the screen shows them.
    #[must_use]
    pub fn screen_windows(&self) -> Vec<ScreenWindow<'_>> {
        let top = self.top_rows();
        self.tab
            .layout
            .areas(self.status_lines())
            .into_iter()
            .filter_map(|mut area| {
                let window = self.window_by_id(area.window)?;
                area.y += top;
                Some(ScreenWindow {
                    area,
                    window,
                    current: area.window == self.tab.current,
                })
            })
            .collect()
    }

    /// Returns the labels of the tab line, or `None` when it is not shown.
    #[must_use]
    pub fn tab_labels(&self) -> Option<Vec<TabLabel>> {
        if self.top_rows() == 0 {
            return None;
        }
        let mut labels = Vec::with_capacity(self.tab_count());
        let mut others = self.other_tabs.iter();
        for index in 0..self.tab_count() {
            let current = index == self.tab_index;
            let (windows, buffer): (Vec<&Window>, BufferId) = if current {
                (
                    std::iter::once(&self.window)
                        .chain(self.tab.windows.values())
                        .collect(),
                    self.window.buffer(),
                )
            } else {
                let Some(tab) = others.next() else { break };
                let buffer = tab
                    .windows
                    .get(&tab.current)
                    .map_or(self.window.buffer(), Window::buffer);
                (tab.windows.values().collect(), buffer)
            };
            let modified = windows.iter().any(|w| {
                self.buffers
                    .get(w.buffer())
                    .is_some_and(|b| b.is_modified())
            });
            let name = self.buffers.get(buffer).map_or_else(
                || "[No Name]".to_string(),
                |b| shorten_dirs(&self.buffer_name(b)),
            );
            labels.push(TabLabel {
                windows: windows.len(),
                modified,
                name,
                current,
            });
        }
        Some(labels)
    }

    /// Shows the buffers [`Editor::open`] made in windows or tab pages, `count` of them or one
    /// per buffer (`vim -o[N]`, `-O[N]`, `-p[N]`), and returns the effects that read their
    /// files. With more windows than files, the others show empty buffers; windows that do
    /// not fit on the screen, or tab pages beyond [`MAX_STARTUP_TABS`], are left out. The
    /// first window stays current.
    pub fn arrange(&mut self, arrangement: Arrangement, count: Option<usize>) -> Vec<Effect> {
        let mut buffers: Vec<BufferId> = self
            .buffers
            .iter()
            .filter(|(_, b)| b.is_listed() && b.number() != 0)
            .map(|(id, b)| (b.number(), id))
            .collect::<std::collections::BTreeMap<_, _>>()
            .into_values()
            .collect();
        let wanted = count.unwrap_or(buffers.len()).max(1);
        // As Vim's `make_windows()`: each window needs a line and a status line, or a column
        // and a separator, and the current one 'winheight' lines or 'winwidth' columns; two
        // always fit.
        let sizes = self.size_options();
        let fits = match arrangement {
            Arrangement::Stacked => {
                let extra = sizes.height.saturating_sub(1);
                (self.tab.layout.height().saturating_sub(extra) / 2).max(2)
            }
            Arrangement::SideBySide => {
                let extra = sizes.width.saturating_sub(1);
                (self.tab.layout.width().saturating_sub(extra) / 2).max(2)
            }
            Arrangement::TabPages => MAX_STARTUP_TABS,
        };
        let wanted = wanted.min(fits);
        while buffers.len() < wanted {
            buffers.push(self.add_buffer(None, None));
        }
        let first = self.window_id();
        for &buffer in buffers.iter().take(wanted).skip(1) {
            match arrangement {
                Arrangement::TabPages => {
                    self.new_tab(self.tab_count());
                    self.window.set_buffer(buffer);
                }
                Arrangement::Stacked | Arrangement::SideBySide => {
                    let direction = if arrangement == Arrangement::Stacked {
                        Direction::Column
                    } else {
                        Direction::Row
                    };
                    let id = self.new_window_id();
                    if self
                        .tab
                        .layout
                        .split_edge(id, direction, true, None, sizes.status)
                        .is_err()
                    {
                        break;
                    }
                    let mut window = self.window.clone();
                    window.set_buffer(buffer);
                    self.tab.windows.insert(id, window);
                }
            }
        }
        if arrangement == Arrangement::TabPages {
            self.goto_tab(0);
        } else {
            self.tab.layout.equalize(None, first, sizes);
        }
        self.enter_window(first);
        self.layout();
        let mut effects = Vec::new();
        for buffer in buffers.into_iter().take(wanted).skip(1) {
            if let Some(effect) = self.start_load(buffer) {
                effects.push(effect);
            }
        }
        effects.extend(std::mem::take(&mut self.effects));
        effects
    }

    // ---------------------------------------------------------------------------------------
    // Entering windows.
    // ---------------------------------------------------------------------------------------

    /// Runs `f` with window `id` of the current tab page as the current window, then makes
    /// the current window current again. Returns `None` if there is no such window.
    pub(super) fn with_window<R>(
        &mut self,
        id: WindowId,
        f: impl FnOnce(&mut Self) -> R,
    ) -> Option<R> {
        if id == self.tab.current {
            return Some(f(self));
        }
        let mut other = self.tab.windows.remove(&id)?;
        std::mem::swap(&mut self.window, &mut other);
        let result = f(self);
        std::mem::swap(&mut self.window, &mut other);
        self.tab.windows.insert(id, other);
        Some(result)
    }

    /// Keeps the current window's cursor and top line inside its buffer, whatever the mode:
    /// for windows that are not current, whose cursors edits elsewhere may have left at the
    /// end of a line.
    pub(super) fn clamp_cursor_of_window(&mut self) {
        let last = self.text().map_or(0, |t| t.last_line().get());
        if self.window.top_line().get() > last {
            self.window.set_top_line(LineIdx::new(last));
        }
        if self.mode.is_insert() && self.window.buffer() == self.insert_buffer() {
            return;
        }
        self.clamp_cursor();
    }

    /// The buffer an Insert session edits, if one runs.
    fn insert_buffer(&self) -> BufferId {
        if self.insert.is_some() {
            self.window.buffer()
        } else {
            BufferId::default()
        }
    }

    /// What leaving the current window ends: Visual mode, an Insert session, the undo step.
    fn leave_window(&mut self) {
        self.settle_window();
        let cursor = self.window.cursor();
        // A cursor in a file not read yet says nothing about where to go back to; kept, it
        // would stop the file's last position from being restored (`-p` leaves each tab
        // page's window before its file is read, review M9 M-4).
        if let Some(buf) = self.buffers.get_mut(self.window.buffer())
            && !matches!(
                buf.load_state(),
                LoadState::Loading { .. } | LoadState::NotLoaded
            )
        {
            buf.set_last_cursor(cursor);
        }
    }

    /// Leaves the current window to close it.
    fn leave_closing_window(&mut self) {
        self.settle_window();
        remember_closed_cursor(
            self.buffers.get_mut(self.window.buffer()),
            self.window.cursor(),
        );
    }

    /// Ends what the current window was doing: undo steps, Visual mode, Insert mode.
    fn settle_window(&mut self) {
        self.commit_undo();
        self.leave_visual_quietly();
        if self.insert.is_some() || self.mode != Mode::Normal {
            self.insert = None;
            self.mode = Mode::Normal;
        }
        self.line_undo = None;
    }

    /// Makes window `id` of the current tab page the current window. Returns `false` if there
    /// is no such window.
    pub(super) fn enter_window(&mut self, id: WindowId) -> bool {
        self.enter_window_given(id, None)
    }

    /// Makes window `id` the current window, as [`Editor::enter_window`]; `given` is the size
    /// asked for a window just split off, which it keeps instead of growing to 'winheight' or
    /// 'winwidth' that way, as in Vim's `win_split_ins()`.
    fn enter_window_given(&mut self, id: WindowId, given: Option<(Direction, usize)>) -> bool {
        if id == self.tab.current {
            return true;
        }
        if !self.tab.windows.contains_key(&id) {
            return false;
        }
        self.leave_window();
        let Some(mut next) = self.tab.windows.remove(&id) else {
            return false;
        };
        let pcmark = std::mem::replace(&mut self.pcmark, next.take_pcmark());
        let mut old = std::mem::replace(&mut self.window, next);
        old.store_pcmark(pcmark);
        let old_id = self.tab.current;
        self.tab.windows.insert(old_id, old);
        self.tab.previous = Some(old_id);
        self.tab.current = id;
        self.fit_current_window(given);
        self.start_current_window();
        true
    }

    /// What entering a window does: it grows to 'winheight' and 'winwidth', and its buffer's
    /// file is read if it has not been, or checked for changes made by others.
    pub(super) fn entered_window(&mut self) {
        self.fit_current_window(None);
        self.start_current_window();
    }

    /// Makes the current window at least 'winheight' lines high and 'winwidth' columns wide,
    /// as far as there is room, taking the lines and columns from the other windows (Vim's
    /// `win_enter_ext()`). `given` takes the place of the option along its direction.
    fn fit_current_window(&mut self, given: Option<(Direction, usize)>) {
        let wanted = |direction: Direction, option: OptionId| match given {
            Some((d, size)) if d == direction && size > 0 => size,
            _ => self.number_option(option),
        };
        let height = wanted(Direction::Column, OptionId::WinHeight);
        let width = wanted(Direction::Row, OptionId::WinWidth);
        let grew = self.grow_current_window(Direction::Column, height);
        if self.grow_current_window(Direction::Row, width) || grew {
            self.layout();
        }
    }

    /// Makes the current window's text at least `size` lines high ([`Direction::Column`]) or
    /// columns wide, as far as there is room; a window alone in its tab page has all the
    /// room there is. Returns whether its size changed; the caller lays the windows out.
    pub(super) fn grow_current_window(&mut self, direction: Direction, size: usize) -> bool {
        if self.tab.layout.len() < 2 {
            return false;
        }
        let status = self.status_lines();
        let current = self.tab.current;
        let Some(area) = self.tab.layout.area(current, status) else {
            return false;
        };
        let now = match direction {
            Direction::Column => area.height,
            Direction::Row => area.width,
        };
        if now >= size.max(1) {
            return false;
        }
        let _ = self.tab.layout.set_size(current, direction, size, status);
        self.tab.layout.area(current, status) != Some(area)
    }

    /// What making a window current starts: reading its buffer's file if it has not been
    /// read, or checking it for changes made by others.
    fn start_current_window(&mut self) {
        self.clamp_cursor_of_window();
        self.scroll_to_cursor();
        self.update_file_registers();
        let buffer = self.window.buffer();
        let unasked = self
            .buffers
            .get_mut(buffer)
            .is_some_and(Buffer::take_recovery_unasked);
        match self.start_load(buffer) {
            // Reading the file asks for its recovery data again.
            Some(effect) => self.effects.push(effect),
            None => {
                self.check_current_file();
                if unasked {
                    self.find_recovery(buffer);
                }
            }
        }
        self.redraw = true;
    }

    /// Makes a window showing `buffer` current: in the current tab page if one there shows it,
    /// else in the first tab page with one. Returns `false` if no window shows it.
    pub(super) fn go_to_buffer_window(&mut self, buffer: BufferId) -> bool {
        if self.window.buffer() == buffer {
            return true;
        }
        let here = self
            .window_ids()
            .into_iter()
            .find(|&id| self.window_by_id(id).is_some_and(|w| w.buffer() == buffer));
        if let Some(id) = here {
            return self.enter_window(id);
        }
        let there = self.other_tabs.iter().enumerate().find_map(|(i, tab)| {
            let window = tab
                .layout
                .windows()
                .into_iter()
                .find(|id| tab.windows.get(id).is_some_and(|w| w.buffer() == buffer))?;
            Some((if i < self.tab_index { i } else { i + 1 }, window))
        });
        let Some((index, window)) = there else {
            return false;
        };
        self.goto_tab(index);
        self.enter_window(window)
    }

    fn new_window_id(&mut self) -> WindowId {
        let id = WindowId::new(self.next_window);
        self.next_window = self.next_window.saturating_add(1);
        id
    }

    // ---------------------------------------------------------------------------------------
    // Splitting and closing.
    // ---------------------------------------------------------------------------------------

    /// Splits the current window (`:help :split`): the new window shows the same buffer and
    /// becomes current. `edge` puts it along a whole side of the screen instead, at the end
    /// (`true`) or the start. Returns `false` if there is no room (E36).
    pub(super) fn split_window(
        &mut self,
        direction: Direction,
        size: Option<usize>,
        edge: Option<bool>,
    ) -> bool {
        self.split_window_at(direction, size, edge, None)
    }

    /// Splits the current window as [`Editor::split_window`] does; `after` puts the new
    /// window below or to the right (`true`), or above or to the left, whatever
    /// 'splitbelow' and 'splitright' say.
    pub(super) fn split_window_at(
        &mut self,
        direction: Direction,
        size: Option<usize>,
        edge: Option<bool>,
        after: Option<bool>,
    ) -> bool {
        let id = self.new_window_id();
        let after = after.unwrap_or_else(|| match direction {
            Direction::Column => self.flag_option(OptionId::SplitBelow),
            Direction::Row => self.flag_option(OptionId::SplitRight),
        });
        let sizes = self.size_options();
        let request = SplitRequest {
            direction,
            after,
            size,
            equalize: self.flag_option(OptionId::EqualAlways),
            sizes,
        };
        let result = match edge {
            None => self.tab.layout.split(self.tab.current, id, request),
            Some(at_end) => {
                let result = self
                    .tab
                    .layout
                    .split_edge(id, direction, at_end, size, sizes.status);
                // A size given keeps the others as they are (Vim's win_split_ins()).
                if result.is_ok() && request.equalize && size.is_none() {
                    self.tab.layout.equalize_around(Some(direction), id, sizes);
                }
                result
            }
        };
        if let Err(error) = result {
            self.error(error.to_string());
            return false;
        }
        let mut copy = self.window.clone();
        copy.store_pcmark(self.pcmark);
        self.tab.windows.insert(id, copy);
        self.copy_location_list(self.tab.current, id);
        self.enter_window_given(id, size.map(|size| (direction, size)));
        self.layout();
        true
    }

    /// Closes window `id` of the current tab page; its buffer is left as `leave` says. The
    /// last window of a tab page closes the tab page. Returns `false`, closing nothing, if it
    /// is the last window of the last tab page.
    pub(super) fn close_window(&mut self, id: WindowId, leave: Leave) -> bool {
        // Closing the file tree's window hides the tree in every tab page.
        let closes_tree =
            self.tab.tree.is_some() && self.window_by_id(id).map(Window::buffer) == self.tab.tree;
        if self.tab.layout.len() == 1 {
            if self.other_tabs.is_empty() {
                return false;
            }
            if closes_tree {
                self.tree_shown = false;
            }
            let buffer = self.window.buffer();
            self.leave_closing_window();
            self.remove_current_tab();
            self.abandon_buffer(buffer, leave);
            return true;
        }
        let prefer = ClosePreference {
            below: self.flag_option(OptionId::SplitBelow),
            right: self.flag_option(OptionId::SplitRight),
        };
        let sizes = self.size_options();
        let Ok(removed) = self.tab.layout.remove(id, prefer, sizes.status) else {
            return false;
        };
        if closes_tree {
            self.tree_shown = false;
        }
        let closed_current = id == self.tab.current;
        let buffer = if closed_current {
            self.leave_closing_window();
            let Some(mut next) = self.tab.windows.remove(&removed.next) else {
                return false;
            };
            self.pcmark = next.take_pcmark();
            let old = std::mem::replace(&mut self.window, next);
            self.tab.current = removed.next;
            if self.tab.previous == Some(removed.next) {
                self.tab.previous = None;
            }
            old.buffer()
        } else {
            let Some(old) = self.tab.windows.remove(&id) else {
                return false;
            };
            remember_closed_cursor(self.buffers.get_mut(old.buffer()), old.cursor());
            old.buffer()
        };
        if self.tab.previous == Some(id) {
            self.tab.previous = None;
        }
        if self.flag_option(OptionId::EqualAlways) {
            self.tab
                .layout
                .equalize_after_close(&removed, self.tab.current, sizes);
        }
        self.abandon_buffer(buffer, leave);
        self.layout();
        // Vim enters a window only when the current one closed.
        if closed_current {
            self.entered_window();
        } else {
            self.start_current_window();
        }
        true
    }

    /// Closes window `id` of the tab page at `index` in `other_tabs`, keeping its buffer.
    /// Returns `true` if that was the tab page's last window, which closes the tab page.
    pub(super) fn close_window_in_other_tab(&mut self, index: usize, id: WindowId) -> bool {
        let prefer = ClosePreference {
            below: self.flag_option(OptionId::SplitBelow),
            right: self.flag_option(OptionId::SplitRight),
        };
        let equalize = self.flag_option(OptionId::EqualAlways);
        let sizes = self.size_options();
        let Some(tab) = self.other_tabs.get_mut(index) else {
            return false;
        };
        if tab.layout.len() == 1 {
            let removed = self.other_tabs.remove(index);
            if index < self.tab_index {
                self.tab_index -= 1;
            }
            for window in removed.windows.values() {
                remember_closed_cursor(self.buffers.get_mut(window.buffer()), window.cursor());
            }
            self.redraw = true;
            return true;
        }
        let Ok(removed) = tab.layout.remove(id, prefer, sizes.status) else {
            return false;
        };
        let old = tab.windows.remove(&id);
        if tab.current == id {
            tab.current = removed.next;
        }
        if equalize {
            tab.layout
                .equalize_after_close(&removed, tab.current, sizes);
        }
        if tab.previous == Some(id) || tab.previous == Some(tab.current) {
            tab.previous = None;
        }
        if let Some(old) = old {
            remember_closed_cursor(self.buffers.get_mut(old.buffer()), old.cursor());
        }
        false
    }

    /// What happens to a buffer that a window stopped showing: nothing while another window
    /// shows it; otherwise it stays loaded and hidden, or is unloaded (a buffer without a
    /// file is removed). A list buffer, or the buffer of a job that `:Job` keeps, always
    /// stays, as Vim's quickfix buffer does ('bufhidden' is "hide"), so that a job's output is
    /// never lost.
    pub(super) fn abandon_buffer(&mut self, buffer: BufferId, leave: Leave) {
        // The other text of a diff (`:Git diff`, "Show differences") is made anew each time;
        // hidden, it would stay in the diff of the tab page (review M6 H-3).
        let scratch = self
            .buffers
            .get(buffer)
            .is_some_and(|b| b.kind() == BufferKind::DiffBase);
        // A session keeps its transcript and prompt for when the pane opens again (review M8
        // H-1).
        if self.windows_showing(buffer) > 0
            || (leave == Leave::Hide && !scratch)
            || self.keeps_list_buffer(buffer)
            || self.agents.session_of_buffer(buffer).is_some()
        {
            return;
        }
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        if buf.location().is_some() {
            if buf.load_state() != LoadState::NotLoaded {
                self.unload_buffer(buffer);
            }
        } else {
            self.buffers.remove(buffer);
            self.search.texts.remove(buffer);
        }
    }

    /// Whether leaving `buffer` needs it hidden: it has changes no other window shows.
    pub(super) fn needs_hiding(&self, buffer: BufferId) -> bool {
        self.buffers.get(buffer).is_some_and(|b| b.is_modified())
            && self.windows_showing(buffer) <= 1
    }

    /// Keeps the cursors and top lines of the windows that are not current inside a buffer
    /// whose text was replaced without a change set (a file read again).
    pub(super) fn clamp_other_windows(&mut self, buffer: BufferId) {
        // A clone of a rope is cheap, and frees `self` for the windows.
        let Some(text) = self.buffers.get(buffer).map(|b| b.text().clone()) else {
            return;
        };
        let last = text.last_line();
        for window in self.other_windows_mut() {
            if window.buffer() != buffer {
                continue;
            }
            let cursor = super::clamp_position(&text, window.cursor(), false);
            if cursor != window.cursor() {
                window.set_cursor_keep_curswant(cursor);
            }
            if window.top_line() > last {
                window.set_top_line(last);
            }
        }
    }

    /// Keeps the cursors and top lines of the windows that are not current inside a buffer
    /// that changed, moving them with the text as Vim's `mark_adjust()` does.
    pub(super) fn map_other_windows(&mut self, buffer: BufferId, change: &ChangeSet) {
        for window in self.other_windows_mut() {
            window.jumps_mut().map(buffer, change);
            window.tags_mut().map(buffer, change);
            if window.buffer() != buffer {
                continue;
            }
            let cursor = change.map_position(window.cursor(), Bias::Left);
            window.set_cursor_keep_curswant(cursor);
            let top = Position::new(window.top_line(), ByteCol::ZERO);
            window.set_top_line(change.map_position(top, Bias::Left).line);
            if let Some(pcmark) = window.take_pcmark() {
                window.store_pcmark(Some(super::map_kept(pcmark, change)));
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // Tab pages.
    // ---------------------------------------------------------------------------------------

    /// Makes tab page `index` (from 0) current.
    pub(super) fn goto_tab(&mut self, index: usize) {
        let count = self.tab_count();
        if index >= count || index == self.tab_index {
            return;
        }
        self.leave_window();
        let old_index = self.tab_index;
        let at = if index < old_index { index } else { index - 1 };
        if at >= self.other_tabs.len() {
            return;
        }
        let mut target = self.other_tabs.remove(at);
        let Some(mut next) = target.windows.remove(&target.current) else {
            // A tab page always holds its current window; put it back untouched.
            self.other_tabs.insert(at, target);
            return;
        };
        let pcmark = std::mem::replace(&mut self.pcmark, next.take_pcmark());
        let mut window = std::mem::replace(&mut self.window, next);
        window.store_pcmark(pcmark);
        let mut old = std::mem::replace(&mut self.tab, target);
        old.windows.insert(old.current, window);
        let back = if old_index < index {
            old_index
        } else {
            old_index - 1
        };
        self.other_tabs.insert(back.min(self.other_tabs.len()), old);
        self.tab_index = index;
        self.layout();
        self.entered_window();
        self.sync_tree_panel();
    }

    /// Opens a new tab page at `index` (from 0) with one window, a copy of the current one
    /// (`:help :tabnew`), and makes it current.
    pub(super) fn new_tab(&mut self, index: usize) {
        self.leave_window();
        let index = index.min(self.tab_count());
        let id = self.new_window_id();
        let (width, height) = self.window_area();
        let window = self.window.clone();
        let pcmark = self.pcmark.take();
        let mut old_window = std::mem::replace(&mut self.window, window);
        old_window.store_pcmark(pcmark);
        let mut old = std::mem::replace(&mut self.tab, TabPage::new(id, width, height));
        // The new tab page starts in the old one's directory (Vim's `win_new_tabpage()`).
        self.tab.cwd.clone_from(&old.cwd);
        old.windows.insert(old.current, old_window);
        // The old tab page joins the others where it was; the new one belongs at `index`.
        self.other_tabs
            .insert(self.tab_index.min(self.other_tabs.len()), old);
        self.tab_index = index;
        self.layout();
        self.sync_tree_panel();
    }

    /// Takes the current tab page away and makes another current: the one after it, or the
    /// one before it if it was last (Vim's default 'tabclose'). Its windows' buffers are not
    /// abandoned here.
    pub(super) fn remove_current_tab(&mut self) -> Vec<BufferId> {
        if self.other_tabs.is_empty() {
            return Vec::new();
        }
        let index = self.tab_index.min(self.other_tabs.len() - 1);
        let mut next = self.other_tabs.remove(index);
        let Some(window) = next.windows.remove(&next.current) else {
            return Vec::new();
        };
        self.pcmark = None;
        let mut buffers = vec![self.window.buffer()];
        let old_window = std::mem::replace(&mut self.window, window);
        let old = std::mem::replace(&mut self.tab, next);
        buffers.extend(old.windows.values().map(Window::buffer));
        remember_closed_cursor(
            self.buffers.get_mut(old_window.buffer()),
            old_window.cursor(),
        );
        self.pcmark = self.window.take_pcmark();
        self.tab_index = index;
        self.layout();
        self.entered_window();
        self.sync_tree_panel();
        buffers
    }

    /// Moves the current tab page to `index` (from 0) among the tab pages.
    pub(super) fn move_tab(&mut self, index: usize) {
        self.tab_index = index.min(self.other_tabs.len());
        self.redraw = true;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::core::clock::ManualClock;
    use crate::core::editor::tests::{
        answer_reads, editor_with, files_config, message_text, printed, run, with_option,
    };
    use crate::core::location::Location;
    use crate::core::options::OptionValue;

    // Window counts were checked against Vim 9.1 (`vim -o30`, `-O30`, `-p30` on 80x24).

    fn started(names: &[&str], arrangement: Arrangement, count: Option<usize>) -> Editor {
        let mut editor = Editor::new(files_config(), Arc::new(ManualClock::default()));
        let locations = names
            .iter()
            .map(|name| Location::local(EnvPath::new(format!("/test/{name}")).expect("path")))
            .collect();
        let effects = editor.open(locations);
        answer_reads(&mut editor, effects);
        let effects = editor.arrange(arrangement, count);
        answer_reads(&mut editor, effects);
        editor
    }

    /// The names of the buffers the windows of the current tab page show, in order.
    fn shown(editor: &Editor) -> Vec<String> {
        editor
            .screen_windows()
            .iter()
            .map(|w| {
                editor
                    .buffer(w.window.buffer())
                    .map(|b| editor.buffer_name(b))
                    .unwrap_or_default()
            })
            .collect()
    }

    fn heights(editor: &Editor) -> Vec<usize> {
        editor
            .screen_windows()
            .iter()
            .map(|w| w.area.height)
            .collect()
    }

    #[test]
    fn o_stacks_a_window_per_file_and_the_first_stays_current() {
        let editor = started(&["a.txt", "b.txt", "c.txt"], Arrangement::Stacked, None);
        assert_eq!(editor.layout_tree().describe(), "col(1, 2, 3)");
        assert_eq!(editor.window_number(), 1);
        assert_eq!(shown(&editor), ["a.txt", "b.txt", "c.txt"]);
        assert_eq!(heights(&editor), [7, 7, 6]);
        // Every file was read.
        assert!(
            ["a.txt", "b.txt", "c.txt"]
                .iter()
                .all(|name| editor.buffers.iter().any(|(_, b)| {
                    editor.buffer_name(b) == *name && b.load_state() == LoadState::Loaded
                }))
        );
    }

    #[test]
    fn a_count_makes_that_many_windows_with_empty_buffers_or_leaves_files_out() {
        let mut editor = started(
            &["a.txt", "b.txt", "c.txt"],
            Arrangement::SideBySide,
            Some(2),
        );
        assert_eq!(editor.layout_tree().describe(), "row(1, 2)");
        assert_eq!(shown(&editor), ["a.txt", "b.txt"]);
        assert_eq!(printed(&mut editor, "ls").len(), 3);
        let editor = started(&["a.txt"], Arrangement::Stacked, Some(3));
        assert_eq!(shown(&editor), ["a.txt", "[No Name]", "[No Name]"]);
    }

    #[test]
    fn windows_that_do_not_fit_are_left_out() {
        let editor = started(&["a.txt"], Arrangement::Stacked, Some(30));
        assert_eq!(editor.window_ids().len(), 11);
        let editor = started(&["a.txt"], Arrangement::SideBySide, Some(30));
        assert_eq!(editor.window_ids().len(), 30);
        let editor = started(&["a.txt"], Arrangement::TabPages, Some(30));
        assert_eq!(editor.tab_count(), MAX_STARTUP_TABS);
    }

    #[test]
    fn p_opens_a_tab_page_per_file_labelled_with_its_name() {
        let mut editor = started(&["a.txt", "sub/deep/c.md"], Arrangement::TabPages, None);
        assert_eq!(editor.tab_count(), 2);
        assert_eq!(editor.tab_number(), 1);
        assert_eq!(shown(&editor), ["a.txt"]);
        let label = |windows, modified, name: &str, current| TabLabel {
            windows,
            modified,
            name: name.to_string(),
            current,
        };
        assert_eq!(
            editor.tab_labels(),
            Some(vec![
                label(1, false, "a.txt", true),
                label(1, false, "s/d/c.md", false),
            ])
        );
        run(&mut editor, ":sp<CR>:new<CR>ix<Esc>");
        assert_eq!(
            editor.tab_labels(),
            Some(vec![
                label(3, true, "[No Name]", true),
                label(1, false, "s/d/c.md", false),
            ])
        );
    }

    #[test]
    fn showtabline_says_when_the_tab_line_is_shown() {
        let mut editor = started(&["a.txt"], Arrangement::Stacked, None);
        assert!(!editor.shows_tab_line());
        assert_eq!(editor.tab_labels(), None);
        run(&mut editor, ":tabnew<CR>");
        assert!(editor.shows_tab_line());
        assert_eq!(editor.screen_windows().first().map(|w| w.area.y), Some(1));
        run(&mut editor, ":set showtabline=0<CR>");
        assert!(!editor.shows_tab_line());
        assert_eq!(editor.screen_windows().first().map(|w| w.area.y), Some(0));
        run(&mut editor, ":set stal=2<CR>:tabonly<CR>");
        assert!(editor.shows_tab_line());
        let config = with_option(
            files_config(),
            OptionId::ShowTabLine,
            OptionValue::Number(2),
        );
        let editor = Editor::new(config, Arc::new(ManualClock::default()));
        assert!(editor.shows_tab_line());
    }

    #[test]
    fn tab_commands_number_and_move_tab_pages() {
        let mut editor = started(&["a.txt", "b.txt", "c.txt"], Arrangement::TabPages, None);
        run(&mut editor, ":tablast<CR>");
        assert_eq!(editor.tab_number(), 3);
        run(&mut editor, ":tabmove 0<CR>");
        assert_eq!(editor.tab_number(), 1);
        run(&mut editor, ":tabfirst<CR>:tabnext<CR>");
        assert_eq!(editor.tab_number(), 2);
        assert_eq!(shown(&editor), ["a.txt"]);
        run(&mut editor, ":tabnext 9<CR>");
        assert_eq!(message_text(&editor), "E475: Invalid argument: 9");
        assert_eq!(
            printed(&mut editor, "tabs"),
            [
                "Tab page 1",
                "    c.txt",
                "Tab page 2",
                ">   a.txt",
                "Tab page 3",
                "    b.txt",
            ]
        );
        run(&mut editor, ":tabclose<CR>");
        assert_eq!((editor.tab_number(), editor.tab_count()), (2, 2));
        assert_eq!(shown(&editor), ["b.txt"]);
    }

    #[test]
    fn status_lines_without_room_give_e36_and_keep_the_option() {
        // Vim 9.1 with 'lines' 4: `:set ls=0`, `:split` gives two windows of one line each;
        // `:set ls=2` then fails with E36 but keeps the value.
        let (mut editor, _) = editor_with("a\nb\nc", 80, 4);
        run(&mut editor, ":set ls=0<CR>:split<CR>");
        assert_eq!(heights(&editor), vec![1, 1]);
        run(&mut editor, ":set ls=2<CR>");
        assert_eq!(message_text(&editor), "E36: Not enough room");
        assert_eq!(
            editor
                .options()
                .number(OptionId::LastStatus, OptionContext::default()),
            2
        );
        // The bottom window is left without a line of text, which the editor survives.
        assert_eq!(heights(&editor), vec![1, 0]);
        run(&mut editor, "<C-w>jjk<C-w>k");
        assert!(editor.cursor_is_valid());
        run(&mut editor, ":set ls=0<CR>");
        assert_eq!(heights(&editor), vec![1, 1]);
    }

    #[test]
    fn a_window_alone_in_its_tab_page_ignores_winheight_and_winwidth() {
        let (mut editor, _) = editor_with("a", 80, 24);
        run(&mut editor, ":set wh=999 wiw=999<CR>");
        assert_eq!(heights(&editor), vec![22]);
        assert_eq!(editor.window().width(), 80);
        run(&mut editor, ":split<CR>");
        assert_eq!(heights(&editor), vec![20, 1]);
    }
}
