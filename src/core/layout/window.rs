//! Windows: views onto buffers (design §8.1, `:help windows`).

use crate::core::buffer::BufferId;
use crate::core::location::Location;
use crate::core::marks::{JumpList, TagStack};
use crate::core::options::LocalOptions;
use crate::core::text::{DisplayCol, LineIdx, Position};

/// A view onto a buffer, with its own cursor and scroll position.
///
/// Splitting a window copies it (`:help :split`): the new window shows the same buffer at the
/// same place, with the same local options, jump list, tag stack, and alternate file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    buffer: BufferId,
    /// The alternate file (`:help alternate-file`), which `<C-^>` edits.
    alternate: Option<BufferId>,
    /// The window's own working directory (`:help :lcd`).
    cwd: Option<Location>,
    /// The previous context mark (`:help ''`), kept here while another window is current.
    pcmark: Option<Position>,
    cursor: Position,
    curswant: DisplayCol,
    top_line: LineIdx,
    left_col: DisplayCol,
    width: usize,
    height: usize,
    options: LocalOptions,
    jumps: JumpList,
    tags: TagStack,
    /// The filler lines of diff mode shown above the top line (Vim's `w_topfill`).
    top_fill: usize,
    /// The window-local values diff mode replaced, which `:diffoff` restores.
    diff_saved: Option<DiffSaved>,
}

/// The window-local option values that diff mode sets, as they were before (Vim's
/// `w_p_scb_save` and the like, `:help :diffoff`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DiffSaved {
    /// 'scrollbind'.
    pub scrollbind: bool,
    /// 'cursorbind'.
    pub cursorbind: bool,
    /// 'wrap'.
    pub wrap: bool,
}

impl Window {
    /// Creates a window showing `buffer` in an area of `width` by `height` cells.
    #[must_use]
    pub fn new(buffer: BufferId, width: usize, height: usize) -> Self {
        Self {
            buffer,
            alternate: None,
            cwd: None,
            pcmark: None,
            cursor: Position::default(),
            curswant: DisplayCol::ZERO,
            top_line: LineIdx::ZERO,
            left_col: DisplayCol::ZERO,
            width: width.max(1),
            height: height.max(1),
            options: LocalOptions::default(),
            jumps: JumpList::default(),
            tags: TagStack::default(),
            top_fill: 0,
            diff_saved: None,
        }
    }

    /// Returns the buffer shown.
    #[must_use]
    pub fn buffer(&self) -> BufferId {
        self.buffer
    }

    /// Returns the alternate file (`:help alternate-file`), if there is one.
    #[must_use]
    pub fn alternate(&self) -> Option<BufferId> {
        self.alternate
    }

    /// Returns the window's own working directory, set with `:lcd`.
    #[must_use]
    pub fn cwd(&self) -> Option<&Location> {
        self.cwd.as_ref()
    }

    /// Returns the cursor position.
    #[must_use]
    pub fn cursor(&self) -> Position {
        self.cursor
    }

    /// Returns the display column the cursor tries to keep when moving vertically.
    #[must_use]
    pub fn curswant(&self) -> DisplayCol {
        self.curswant
    }

    /// Returns the first buffer line shown.
    #[must_use]
    pub fn top_line(&self) -> LineIdx {
        self.top_line
    }

    /// Returns the number of diff mode's filler lines shown above the top line.
    #[must_use]
    pub fn top_fill(&self) -> usize {
        self.top_fill
    }

    /// Returns the option values diff mode replaced, while the window is in diff mode.
    #[must_use]
    pub fn diff_saved(&self) -> Option<DiffSaved> {
        self.diff_saved
    }

    /// Returns the first display column shown when lines do not wrap.
    #[must_use]
    pub fn left_col(&self) -> DisplayCol {
        self.left_col
    }

    /// Returns the width of the text area in cells; at least one.
    #[must_use]
    pub fn width(&self) -> usize {
        self.width
    }

    /// Returns the height of the text area in rows; at least one.
    #[must_use]
    pub fn height(&self) -> usize {
        self.height
    }

    /// Returns the window-local option values.
    #[must_use]
    pub fn options(&self) -> &LocalOptions {
        &self.options
    }

    /// Returns the window-local option values for changing.
    pub(crate) fn options_mut(&mut self) -> &mut LocalOptions {
        &mut self.options
    }

    /// Returns the jump list.
    #[must_use]
    pub fn jumps(&self) -> &JumpList {
        &self.jumps
    }

    /// Returns the jump list for changing.
    pub(crate) fn jumps_mut(&mut self) -> &mut JumpList {
        &mut self.jumps
    }

    /// Returns the tag stack (`:help tagstack`).
    #[must_use]
    pub fn tags(&self) -> &TagStack {
        &self.tags
    }

    /// Returns the tag stack for changing.
    pub(crate) fn tags_mut(&mut self) -> &mut TagStack {
        &mut self.tags
    }

    /// Sets the alternate file.
    pub(crate) fn set_alternate(&mut self, alternate: Option<BufferId>) {
        self.alternate = alternate;
    }

    /// Takes the stored previous context mark.
    pub(crate) fn take_pcmark(&mut self) -> Option<Position> {
        self.pcmark.take()
    }

    /// Stores the previous context mark while another window is current.
    pub(crate) fn store_pcmark(&mut self, pcmark: Option<Position>) {
        self.pcmark = pcmark;
    }

    /// Sets the window's own working directory.
    pub(crate) fn set_cwd(&mut self, cwd: Option<Location>) {
        self.cwd = cwd;
    }

    /// Shows another buffer, resetting the cursor and scroll position. The buffer shown
    /// before becomes the alternate file.
    pub(crate) fn set_buffer(&mut self, buffer: BufferId) {
        if buffer != self.buffer {
            self.alternate = Some(self.buffer);
        }
        self.buffer = buffer;
        self.cursor = Position::default();
        self.curswant = DisplayCol::ZERO;
        self.top_line = LineIdx::ZERO;
        self.top_fill = 0;
        self.left_col = DisplayCol::ZERO;
    }

    /// Moves the cursor and records the display column to keep (`curswant`).
    pub(crate) fn set_cursor(&mut self, cursor: Position, curswant: DisplayCol) {
        self.cursor = cursor;
        self.curswant = curswant;
    }

    /// Moves the cursor without changing `curswant` (vertical motions).
    pub(crate) fn set_cursor_keep_curswant(&mut self, cursor: Position) {
        self.cursor = cursor;
    }

    /// Sets the first buffer line shown.
    pub(crate) fn set_top_line(&mut self, top: LineIdx) {
        self.top_line = top;
    }

    /// Sets the number of filler lines shown above the top line.
    pub(crate) fn set_top_fill(&mut self, fill: usize) {
        self.top_fill = fill;
    }

    /// Records or forgets the option values diff mode replaced.
    pub(crate) fn set_diff_saved(&mut self, saved: Option<DiffSaved>) {
        self.diff_saved = saved;
    }

    /// Sets the first display column shown.
    pub(crate) fn set_left_col(&mut self, left: DisplayCol) {
        self.left_col = left;
    }

    /// Changes the size of the text area.
    pub(crate) fn resize(&mut self, width: usize, height: usize) {
        self.width = width.max(1);
        self.height = height.max(1);
    }
}
