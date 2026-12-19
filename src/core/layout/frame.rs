//! The split tree of a tab page (design §8.1, `:help windows`).
//!
//! As in Vim, the tree is made of frames: a frame is either a window or a list of frames
//! side by side (a row, made by `:vsplit`) or stacked (a column, made by `:split`). A frame
//! never holds a single child, and a child never splits in its parent's direction, so the
//! tree has the shape that Vim's `winlayout()` shows.
//!
//! Every frame has a width and a height in cells. A window's frame includes the status line
//! below its text and the separator column at its right; whether it has them depends on where
//! it is (see [`Layout::areas`]). The sizes of the children of a frame add up to the size of
//! the frame along its direction, and equal it across.

use std::fmt;

use contracts::*;

/// Identifies a window for the life of the editor (Vim's window ID, `:help win_getid()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct WindowId(u32);

impl WindowId {
    /// Creates a window ID from its number.
    #[must_use]
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    /// Returns the number of the ID.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for WindowId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// How the children of a frame are placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Stacked from top to bottom (Vim's `col`): what `:split` makes.
    Column,
    /// Side by side from left to right (Vim's `row`): what `:vsplit` makes.
    Row,
}

impl Direction {
    /// The other direction.
    #[must_use]
    pub fn other(self) -> Self {
        match self {
            Self::Column => Self::Row,
            Self::Row => Self::Column,
        }
    }
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Column => "col",
            Self::Row => "row",
        })
    }
}

/// When the windows at the bottom of the screen have a status line (`:help 'laststatus'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusLines {
    /// Never (`laststatus=0`).
    Never,
    /// Only when there are two or more windows (`laststatus=1`).
    #[default]
    Multiple,
    /// Always (`laststatus=2`).
    Always,
}

impl StatusLines {
    /// The value for a `laststatus` number; numbers above 2 mean always.
    #[must_use]
    pub fn from_laststatus(value: i64) -> Self {
        match value {
            i64::MIN..=0 => Self::Never,
            1 => Self::Multiple,
            _ => Self::Always,
        }
    }
}

/// Where a window is on the screen, relative to the top left of the layout's area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WindowArea {
    /// The window.
    pub window: WindowId,
    /// The column of its first cell.
    pub x: usize,
    /// The row of its first line of text.
    pub y: usize,
    /// The width of its text, without the separator.
    pub width: usize,
    /// The height of its text, without the status line.
    pub height: usize,
    /// It has a status line below its text.
    pub status_line: bool,
    /// It has a separator column at its right.
    pub separator: bool,
    /// Its status line goes on into the status line of the window to its right, so the cell
    /// below its separator belongs to the status line, not the separator (Vim's
    /// `stl_connected()`).
    pub status_connected: bool,
}

/// A window's place and size before the status line and separator are taken from it.
#[derive(Debug, Clone, Copy)]
struct RawArea {
    window: WindowId,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    connected: bool,
}

/// What can go wrong when changing a layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    /// The window is too small to split (Vim's E36).
    #[error("E36: Not enough room")]
    NoRoom,
    /// The window is not in this layout.
    #[error("vied: window {0} is not in this tab page")]
    UnknownWindow(WindowId),
    /// The window is already in this layout.
    #[error("vied: window {0} is already in this tab page")]
    DuplicateWindow(WindowId),
    /// The last window cannot be closed this way (Vim's E444).
    #[error("E444: Cannot close last window")]
    LastWindow,
    /// Windows can be rotated only among windows that are not split (Vim's E443).
    #[error("E443: Cannot rotate when another window is split")]
    CannotRotate,
}

/// The smallest frame: one line of text and a status line, or one column and a separator.
const MIN_EXTENT: usize = 2;

/// What [`Frame::equalize`] makes the same size, and around which window (the arguments of
/// Vim's `win_equal()`).
#[derive(Debug, Clone, Copy)]
struct Equalizing {
    /// The window that is or becomes current.
    current: WindowId,
    /// Only the frames holding `current` change size across the area.
    only_current: bool,
    heights: bool,
    widths: bool,
}

impl Equalizing {
    fn new(direction: Option<Direction>, current: WindowId, only_current: bool) -> Self {
        Self {
            current,
            only_current,
            heights: direction != Some(Direction::Row),
            widths: direction != Some(Direction::Column),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Node {
    Leaf(WindowId),
    Split(Direction, Vec<Frame>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Frame {
    node: Node,
    width: usize,
    height: usize,
}

impl Frame {
    fn leaf(window: WindowId, width: usize, height: usize) -> Self {
        Self {
            node: Node::Leaf(window),
            width,
            height,
        }
    }

    fn extent(&self, direction: Direction) -> usize {
        match direction {
            Direction::Column => self.height,
            Direction::Row => self.width,
        }
    }

    fn window(&self) -> Option<WindowId> {
        match self.node {
            Node::Leaf(window) => Some(window),
            Node::Split(..) => None,
        }
    }

    fn collect(&self, out: &mut Vec<WindowId>) {
        match &self.node {
            Node::Leaf(window) => out.push(*window),
            Node::Split(_, children) => children.iter().for_each(|c| c.collect(out)),
        }
    }

    fn first_window(&self) -> Option<WindowId> {
        match &self.node {
            Node::Leaf(window) => Some(*window),
            Node::Split(_, children) => children.first().and_then(Frame::first_window),
        }
    }

    /// The smallest this frame can be along `direction`.
    fn min_extent(&self, direction: Direction) -> usize {
        match &self.node {
            Node::Leaf(_) => MIN_EXTENT,
            Node::Split(d, children) if *d == direction => {
                children.iter().map(|c| c.min_extent(direction)).sum()
            }
            Node::Split(_, children) => children
                .iter()
                .map(|c| c.min_extent(direction))
                .max()
                .unwrap_or(MIN_EXTENT),
        }
    }

    fn contains(&self, window: WindowId) -> bool {
        match &self.node {
            Node::Leaf(w) => *w == window,
            Node::Split(_, children) => children.iter().any(|c| c.contains(window)),
        }
    }

    /// The smallest this frame can be along `direction` while `current` gets 'winheight' or
    /// 'winwidth' and every other window 'winminheight' or 'winminwidth' (Vim's
    /// `frame_minheight()` and `frame_minwidth()`). `at_end` says the frame reaches the right
    /// edge of the area, where a window has no separator.
    fn min_size(&self, direction: Direction, current: Option<WindowId>, at_end: bool) -> isize {
        match &self.node {
            Node::Leaf(window) => {
                let (wanted, least) = window_minimums(direction);
                let text = if Some(*window) == current {
                    wanted
                } else {
                    least
                };
                let border = match direction {
                    Direction::Column => 1,
                    Direction::Row => isize::from(!at_end),
                };
                text + border
            }
            Node::Split(split, children) => {
                let last = children.len().saturating_sub(1);
                let sizes = children.iter().enumerate().map(|(i, c)| {
                    c.min_size(direction, current, child_at_end(*split, i, last, at_end))
                });
                if *split == direction {
                    sizes.sum()
                } else {
                    sizes.max().unwrap_or(0)
                }
            }
        }
    }

    /// Changes the size of the frame, sharing the change among its children in proportion to
    /// their sizes, as far as their minimum sizes allow.
    fn resize(&mut self, width: usize, height: usize) {
        self.width = width;
        self.height = height;
        if let Node::Split(direction, children) = &mut self.node {
            let direction = *direction;
            let sizes: Vec<usize> = children.iter().map(|c| c.extent(direction)).collect();
            let mins: Vec<usize> = children.iter().map(|c| c.min_extent(direction)).collect();
            let shares = distribute(&sizes, &mins, along(direction, width, height));
            for (child, share) in children.iter_mut().zip(shares) {
                match direction {
                    Direction::Column => child.resize(width, share),
                    Direction::Row => child.resize(share, height),
                }
            }
        }
    }

    /// Gives the frame `width` by `height` cells and makes its windows the same size (Vim's
    /// `win_equal_rec()`).
    ///
    /// Along a split that is being equalized, the frame holding the current window gets its
    /// share rounded up, then each other frame gets the room left in proportion to the windows
    /// it stacks that way, rounded to the nearest cell, and the last frame takes what remains.
    /// Along a split that is not, the frames keep their sizes but the last. With
    /// `only_current`, a frame across the whole area that keeps its size and does not hold the
    /// current window is left as it is.
    fn equalize(&mut self, how: Equalizing, top: bool, at_end: bool, width: usize, height: usize) {
        self.width = width;
        self.height = height;
        let Node::Split(direction, children) = &mut self.node else {
            return;
        };
        let direction = *direction;
        let (wanted, least) = window_minimums(direction);
        let equalizing = match direction {
            Direction::Column => how.heights,
            Direction::Row => how.widths,
        };
        let last = children.len().saturating_sub(1);
        let mut total_windows = 0;
        let mut room = 0;
        let mut current_size = 0;
        let mut has_current = false;
        if equalizing {
            // The right-most window has no separator, so it counts one more cell.
            let extra = isize::from(at_end && direction == Direction::Row);
            let mins = children.iter().enumerate().map(|(i, c)| {
                let end = child_at_end(direction, i, last, at_end);
                (
                    c.min_size(direction, None, end),
                    c.min_size(direction, Some(how.current), end),
                )
            });
            let (least_total, wanted_total) =
                mins.fold((0, 0), |(n, m), (cn, cm)| (n + cn, m + cm));
            total_windows = (least_total + extra) / (least + 1);
            has_current = children.iter().any(|c| c.contains(how.current));
            room = signed(along(direction, width, height)) - wanted_total;
            if room < 0 {
                current_size = wanted + room;
                room = 0;
            } else if !has_current {
                current_size = 0;
            } else if total_windows > 1 && (room + total_windows - 2) / (total_windows - 1) > wanted
            {
                current_size = (room + wanted + (total_windows - 1) * (least + 1)) / total_windows;
                room -= current_size - wanted;
            } else {
                current_size = wanted;
            }
            if has_current {
                total_windows -= 1;
            }
        }
        let mut remaining = signed(along(direction, width, height));
        for (i, child) in children.iter_mut().enumerate() {
            let end = child_at_end(direction, i, last, at_end);
            let mut windows = 1;
            let size = if i == last {
                remaining
            } else if !equalizing {
                signed(child.extent(direction))
            } else {
                let n = child.min_size(direction, None, end);
                let m = child.min_size(direction, Some(how.current), end);
                windows = n / (least + 1);
                let holds_current = has_current && child.contains(how.current);
                if holds_current {
                    windows -= 1;
                }
                let mut size = if total_windows == 0 {
                    room
                } else {
                    (windows * room + total_windows / 2) / total_windows
                };
                if holds_current {
                    current_size = (current_size - (wanted - (m - n))).max(0);
                    size += current_size;
                    room -= size - current_size;
                } else {
                    room -= size;
                }
                size + n
            };
            let size = size.clamp(0, remaining.max(0));
            let keep = how.only_current
                && !equalizing
                && top
                && size == signed(child.extent(direction))
                && !child.contains(how.current);
            if !keep {
                let size = unsigned(size);
                match direction {
                    Direction::Column => child.equalize(how, false, end, width, size),
                    Direction::Row => child.equalize(how, false, end, size, height),
                }
            }
            remaining -= size;
            total_windows -= windows;
        }
    }

    /// Collects each window's place, size, and whether its status line connects to the right:
    /// decided by the nearest frame up the tree that is followed by a sibling, which connects
    /// in a row and does not in a column.
    fn areas(&self, x: usize, y: usize, connected: bool, out: &mut Vec<RawArea>) {
        match &self.node {
            Node::Leaf(window) => out.push(RawArea {
                window: *window,
                x,
                y,
                width: self.width,
                height: self.height,
                connected,
            }),
            Node::Split(direction, children) => {
                let (mut cx, mut cy) = (x, y);
                let last = children.len().saturating_sub(1);
                for (i, child) in children.iter().enumerate() {
                    let connected = if i < last {
                        *direction == Direction::Row
                    } else {
                        connected
                    };
                    child.areas(cx, cy, connected, out);
                    match direction {
                        Direction::Column => cy += child.height,
                        Direction::Row => cx += child.width,
                    }
                }
            }
        }
    }

    fn is_valid(&self) -> bool {
        match &self.node {
            Node::Leaf(_) => true,
            Node::Split(direction, children) => {
                children.len() >= 2
                    && children.iter().all(|c| {
                        c.is_valid()
                            && !matches!(&c.node, Node::Split(d, _) if d == direction)
                            && c.extent(direction.other()) == self.extent(direction.other())
                    })
                    && children.iter().map(|c| c.extent(*direction)).sum::<usize>()
                        == self.extent(*direction)
            }
        }
    }

    fn describe(&self, numbers: &[WindowId], out: &mut String) {
        match &self.node {
            Node::Leaf(window) => {
                let number = numbers
                    .iter()
                    .position(|w| w == window)
                    .map_or(0, |n| n + 1);
                out.push_str(&number.to_string());
            }
            Node::Split(direction, children) => {
                out.push_str(&direction.to_string());
                out.push('(');
                for (i, child) in children.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    child.describe(numbers, out);
                }
                out.push(')');
            }
        }
    }
}

/// The extent of a `width` by `height` area along `direction`.
fn along(direction: Direction, width: usize, height: usize) -> usize {
    match direction {
        Direction::Column => height,
        Direction::Row => width,
    }
}

/// Whether child `index` of a frame split along `split` reaches the right edge of the area,
/// given whether the frame does: every child of a column does, only the last of a row.
fn child_at_end(split: Direction, index: usize, last: usize, at_end: bool) -> bool {
    at_end && (split == Direction::Column || index == last)
}

/// The text size the current window wants along `direction` and the least any window has:
/// Vim's defaults for 'winheight' and 'winminheight', or 'winwidth' and 'winminwidth'.
fn window_minimums(direction: Direction) -> (isize, isize) {
    match direction {
        Direction::Column => (1, 1),
        Direction::Row => (20, 1),
    }
}

fn signed(size: usize) -> isize {
    isize::try_from(size).unwrap_or(isize::MAX)
}

fn unsigned(size: isize) -> usize {
    usize::try_from(size).unwrap_or(0)
}

/// Shares `total` among frames now `sizes` big, in proportion to their sizes, giving each at
/// least its minimum while the total allows. The shares add up to `total`.
fn distribute(sizes: &[usize], mins: &[usize], total: usize) -> Vec<usize> {
    let sum: usize = sizes.iter().sum();
    let mut shares: Vec<usize> = if sum == 0 {
        let each = total / sizes.len().max(1);
        vec![each; sizes.len()]
    } else {
        sizes
            .iter()
            .map(|&s| {
                let share = u128::try_from(s).unwrap_or(0) * u128::try_from(total).unwrap_or(0)
                    / u128::try_from(sum).unwrap_or(1);
                usize::try_from(share).unwrap_or(0)
            })
            .collect()
    };
    // Rounding left a few cells over: they go to the last frames, as Vim gives a change in
    // the screen size to the last windows.
    let given: usize = shares.iter().sum();
    let mut left = total.saturating_sub(given);
    for share in shares.iter_mut().rev() {
        if left == 0 {
            break;
        }
        *share += 1;
        left -= 1;
    }
    if let Some(last) = shares.last_mut() {
        *last += left;
    }
    // Frames below their minimum take cells from the largest frames that can spare them.
    for i in 0..shares.len() {
        let min = mins.get(i).copied().unwrap_or(MIN_EXTENT);
        while shares.get(i).copied().unwrap_or(0) < min {
            let donor = (0..shares.len())
                .filter(|&j| j != i)
                .filter(|&j| {
                    shares.get(j).copied().unwrap_or(0) > mins.get(j).copied().unwrap_or(0)
                })
                .max_by_key(|&j| shares.get(j).copied().unwrap_or(0));
            let Some(donor) = donor else { break };
            if let Some(d) = shares.get_mut(donor) {
                *d -= 1;
            }
            if let Some(s) = shares.get_mut(i) {
                *s += 1;
            }
        }
    }
    shares
}

/// How to split a window (`:help :split`, `:help :vsplit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitRequest {
    /// [`Direction::Column`] puts the new window above or below, [`Direction::Row`] beside.
    pub direction: Direction,
    /// The new window goes below or to the right ('splitbelow', 'splitright').
    pub after: bool,
    /// The height or width of the new window's text; half the window's by default.
    pub size: Option<usize>,
    /// Make the windows the same size when the new ones are smaller than others
    /// ('equalalways').
    pub equalize: bool,
}

/// Which frame takes the room of a closed window, when it has neighbors on both sides: the
/// one before it ('splitbelow' in a column, 'splitright' in a row) or after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClosePreference {
    /// 'splitbelow': in a column, the window above takes the room.
    pub below: bool,
    /// 'splitright': in a row, the window to the left takes the room.
    pub right: bool,
}

/// What closing a window did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    /// The window that becomes current if the closed window was.
    pub next: WindowId,
    /// The direction in which the room was given.
    pub direction: Direction,
    /// The windows left side by side with the closed one, in the same column or row, if that
    /// column or row is still there. Vim equalizes only around the current window when it is
    /// one of them ([`Layout::equalize_around`]).
    pub siblings: Vec<WindowId>,
}

/// The split tree of one tab page.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::layout::{Direction, Layout, SplitRequest, StatusLines, WindowId};
///
/// let (one, two) = (WindowId::new(1000), WindowId::new(1001));
/// let mut layout = Layout::new(one, 80, 23);
/// let request = SplitRequest { direction: Direction::Column, after: false, size: None, equalize: true };
/// layout.split(one, two, request)?;
/// assert_eq!(layout.describe(), "col(1, 2)");
/// let areas = layout.areas(StatusLines::Always);
/// assert_eq!((areas[0].window, areas[0].height), (two, 11));
/// assert_eq!((areas[1].window, areas[1].height), (one, 10));
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    root: Frame,
}

#[invariant(self.is_valid(), "the frames of a layout fit together")]
impl Layout {
    /// Creates a layout holding one window in an area of `width` by `height` cells.
    #[must_use]
    pub fn new(window: WindowId, width: usize, height: usize) -> Self {
        Self {
            root: Frame::leaf(window, width, height),
        }
    }

    /// Returns the width of the area.
    #[must_use]
    pub fn width(&self) -> usize {
        self.root.width
    }

    /// Returns the height of the area.
    #[must_use]
    pub fn height(&self) -> usize {
        self.root.height
    }

    /// Returns the windows in Vim's window-number order: from the top left to the bottom
    /// right, depth first (`:help winnr()`).
    #[must_use]
    pub fn windows(&self) -> Vec<WindowId> {
        let mut out = Vec::new();
        self.root.collect(&mut out);
        out
    }

    /// Returns the number of windows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.windows().len()
    }

    /// Returns `true` if the layout holds no window; never the case.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Returns `true` if `window` is in the layout.
    #[must_use]
    pub fn contains(&self, window: WindowId) -> bool {
        self.path(window).is_some()
    }

    /// Describes the tree as Vim's `winlayout()` does, with window numbers: `col(1, row(2,
    /// 3))`.
    #[must_use]
    pub fn describe(&self) -> String {
        let numbers = self.windows();
        let mut out = String::new();
        self.root.describe(&numbers, &mut out);
        out
    }

    /// Returns where each window is, in window-number order.
    #[must_use]
    pub fn areas(&self, status: StatusLines) -> Vec<WindowArea> {
        let mut raw = Vec::new();
        self.root.areas(0, 0, false, &mut raw);
        let many = raw.len() > 1;
        raw.into_iter()
            .map(|area| {
                let RawArea {
                    window,
                    x,
                    y,
                    width,
                    height,
                    connected,
                } = area;
                let bottom = y + height >= self.root.height;
                let status_line = !bottom
                    || match status {
                        StatusLines::Never => false,
                        StatusLines::Multiple => many,
                        StatusLines::Always => true,
                    };
                let separator = x + width < self.root.width;
                WindowArea {
                    window,
                    x,
                    y,
                    width: width.saturating_sub(usize::from(separator)),
                    height: height.saturating_sub(usize::from(status_line)),
                    status_line,
                    separator,
                    status_connected: connected,
                }
            })
            .collect()
    }

    /// Returns where `window` is.
    #[must_use]
    pub fn area(&self, window: WindowId, status: StatusLines) -> Option<WindowArea> {
        self.areas(status).into_iter().find(|a| a.window == window)
    }

    /// Changes the size of the area, sharing the change among the windows in proportion to
    /// their sizes.
    pub fn resize(&mut self, width: usize, height: usize) {
        self.root.resize(width, height);
    }

    /// Makes all windows the same size along `direction`, or both ways (`:help CTRL-W_=`).
    /// Where the cells do not share out evenly, `current` gets one more.
    pub fn equalize(&mut self, direction: Option<Direction>, current: WindowId) {
        self.equalize_with(Equalizing::new(direction, current, false));
    }

    /// Makes the windows the same size along `direction`, or both ways, after `current` was
    /// split off or took the room of a closed window: as [`Layout::equalize`], but a column or
    /// row across the whole area that does not hold `current` keeps its windows' sizes.
    pub fn equalize_around(&mut self, direction: Option<Direction>, current: WindowId) {
        self.equalize_with(Equalizing::new(direction, current, true));
    }

    /// Makes the windows the same size along the direction in which a closed window's room
    /// was given, as Vim does with 'equalalways'; `current` is the window that is current
    /// now. Only around it ([`Layout::equalize_around`]) if it was beside the closed window.
    pub fn equalize_after_close(&mut self, removed: &Removed, current: WindowId) {
        let only_current = removed.siblings.contains(&current);
        self.equalize_with(Equalizing::new(
            Some(removed.direction),
            current,
            only_current,
        ));
    }

    fn equalize_with(&mut self, how: Equalizing) {
        let (width, height) = (self.root.width, self.root.height);
        self.root.equalize(how, true, true, width, height);
    }

    /// Splits `window`, putting `new` above, below, or beside it (Vim's `win_split()`). The
    /// new window gets half of the window's text, or `size` lines or columns. With
    /// `equalize`, the windows are made the same size afterwards if another window in the
    /// same column or row is bigger than either half, as Vim does with 'equalalways'.
    ///
    /// # Errors
    ///
    /// [`LayoutError::NoRoom`] if the window is too small to split,
    /// [`LayoutError::UnknownWindow`] if it is not in the layout, and
    /// [`LayoutError::DuplicateWindow`] if `new` already is.
    pub fn split(
        &mut self,
        window: WindowId,
        new: WindowId,
        request: SplitRequest,
    ) -> Result<(), LayoutError> {
        if self.contains(new) {
            return Err(LayoutError::DuplicateWindow(new));
        }
        let path = self
            .path(window)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let direction = request.direction;
        let area = self
            .area(window, StatusLines::Always)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let frame = self
            .frame(&path)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let extent = frame.extent(direction);
        let (cross_w, cross_h) = (frame.width, frame.height);
        // The text the window has along the split, and the border cells around it: the
        // status line or the separator column.
        let (text, border) = match direction {
            Direction::Column => (extent.saturating_sub(1), 1),
            Direction::Row => (area.width, usize::from(area.separator)),
        };
        if text < 3 {
            return Err(LayoutError::NoRoom);
        }
        let half = match direction {
            Direction::Column => text / 2,
            Direction::Row => text.div_ceil(2),
        };
        let new_text = request.size.unwrap_or(half).clamp(1, text - 2);
        let old_text = text - new_text - 1;
        // The window placed first gets the border between the two; the second keeps the
        // window's own border.
        let new_extent = new_text + if request.after { border } else { 1 };
        let old_extent = extent - new_extent;
        let new_frame = match direction {
            Direction::Column => Frame::leaf(new, cross_w, new_extent),
            Direction::Row => Frame::leaf(new, new_extent, cross_h),
        };
        let parent_path = path.split_last().map(|(_, rest)| rest.to_vec());
        let in_parent = parent_path.as_ref().and_then(|p| {
            let parent = self.frame(p)?;
            match &parent.node {
                Node::Split(d, _) if *d == direction => Some(p.clone()),
                _ => None,
            }
        });
        if let (Some(parent_path), Some(&index)) = (in_parent, path.last()) {
            let parent = self
                .frame_mut(&parent_path)
                .ok_or(LayoutError::UnknownWindow(window))?;
            if let Node::Split(_, children) = &mut parent.node {
                if let Some(old) = children.get_mut(index) {
                    set_extent(old, direction, old_extent);
                }
                let at = if request.after { index + 1 } else { index };
                children.insert(at.min(children.len()), new_frame);
            }
        } else {
            let frame = self
                .frame_mut(&path)
                .ok_or(LayoutError::UnknownWindow(window))?;
            let mut old = frame.clone();
            set_extent(&mut old, direction, old_extent);
            let children = if request.after {
                vec![old, new_frame]
            } else {
                vec![new_frame, old]
            };
            frame.node = Node::Split(direction, children);
        }
        if request.equalize
            && request.size.is_none()
            && self.needs_equalizing(window, new, direction, new_text.min(old_text))
        {
            self.equalize_around(Some(direction), new);
        }
        Ok(())
    }

    /// Puts `new` along a whole edge of the area: at the top or bottom ([`Direction::Column`])
    /// or the left or right ([`Direction::Row`]), as `:topleft` and `:botright` do. It gets
    /// half of the area's text that way, or `size`.
    ///
    /// # Errors
    ///
    /// [`LayoutError::NoRoom`] if the area is too small, and
    /// [`LayoutError::DuplicateWindow`] if `new` is already in the layout.
    pub fn split_edge(
        &mut self,
        new: WindowId,
        direction: Direction,
        at_end: bool,
        size: Option<usize>,
    ) -> Result<(), LayoutError> {
        if self.contains(new) {
            return Err(LayoutError::DuplicateWindow(new));
        }
        let (width, height) = (self.root.width, self.root.height);
        let extent = self.root.extent(direction);
        let text = extent.saturating_sub(1);
        let min = self.root.min_extent(direction);
        if extent < min + MIN_EXTENT {
            return Err(LayoutError::NoRoom);
        }
        let half = match direction {
            Direction::Column => text / 2,
            Direction::Row => text.div_ceil(2),
        };
        let new_extent = (request_size(size, half) + 1).clamp(MIN_EXTENT, extent - min);
        let rest = extent - new_extent;
        let mut old = self.root.clone();
        match direction {
            Direction::Column => old.resize(width, rest),
            Direction::Row => old.resize(rest, height),
        }
        let new_frame = match direction {
            Direction::Column => Frame::leaf(new, width, new_extent),
            Direction::Row => Frame::leaf(new, new_extent, height),
        };
        let mut children = match old.node {
            Node::Split(d, children) if d == direction => children,
            _ => vec![old],
        };
        if at_end {
            children.push(new_frame);
        } else {
            children.insert(0, new_frame);
        }
        self.root = Frame {
            node: Node::Split(direction, children),
            width,
            height,
        };
        Ok(())
    }

    /// Removes `window`; a neighbor takes its room (Vim's `winframe_remove()`).
    ///
    /// # Errors
    ///
    /// [`LayoutError::LastWindow`] if it is the only window, and
    /// [`LayoutError::UnknownWindow`] if it is not in the layout.
    pub fn remove(
        &mut self,
        window: WindowId,
        prefer: ClosePreference,
    ) -> Result<Removed, LayoutError> {
        let path = self
            .path(window)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let Some((&index, parent_path)) = path.split_last() else {
            return Err(LayoutError::LastWindow);
        };
        let parent = self
            .frame_mut(parent_path)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let (pw, ph) = (parent.width, parent.height);
        let Node::Split(direction, children) = &mut parent.node else {
            return Err(LayoutError::UnknownWindow(window));
        };
        let direction = *direction;
        if index >= children.len() {
            return Err(LayoutError::UnknownWindow(window));
        }
        let closed = children.remove(index);
        // Vim's win_altframe(): the frame after takes the room, unless the window was last,
        // or 'splitbelow' or 'splitright' prefers the one before.
        let prefer_before = match direction {
            Direction::Column => prefer.below,
            Direction::Row => prefer.right,
        };
        let receiver = if index == 0 {
            0
        } else if index >= children.len() || prefer_before {
            index - 1
        } else {
            index
        };
        let mut next = None;
        if let Some(frame) = children.get_mut(receiver) {
            let grown = frame.extent(direction) + closed.extent(direction);
            match direction {
                Direction::Column => frame.resize(pw, grown),
                Direction::Row => frame.resize(grown, ph),
            }
            // The window that becomes current: the one in the receiving frame nearest to
            // the closed window, as Vim's frame2win() of the frame that got the room.
            next = nearest_window(frame, direction, receiver >= index);
        }
        let mut siblings = Vec::new();
        if children.len() == 1
            && let Some(only) = children.pop()
        {
            // The column or row takes over its last child: its windows if it splits, which
            // stay there unless they merge into the frame above.
            parent.node = only.node;
            if !self.merge(parent_path.to_vec()) {
                siblings = self.child_windows(parent_path);
            }
        } else {
            siblings = children.iter().filter_map(Frame::window).collect();
        }
        let next = next.ok_or(LayoutError::UnknownWindow(window))?;
        Ok(Removed {
            next,
            direction,
            siblings,
        })
    }

    /// Sets the height ([`Direction::Column`]) or width ([`Direction::Row`]) of `window`'s
    /// text, taking room from the windows after it and then before it, or giving room to the
    /// window after it (Vim's `frame_setheight()` and `frame_setwidth()`). The size is
    /// limited by the room there is.
    ///
    /// # Errors
    ///
    /// [`LayoutError::UnknownWindow`] if the window is not in the layout.
    pub fn set_size(
        &mut self,
        window: WindowId,
        direction: Direction,
        text: usize,
    ) -> Result<(), LayoutError> {
        let mut path = self
            .path(window)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let border = match self.area(window, StatusLines::Always) {
            Some(area) => match direction {
                Direction::Column => 1,
                Direction::Row => usize::from(area.separator),
            },
            None => 1,
        };
        let wanted = text.max(1) + border;
        // The nearest frame, from the window up, whose parent splits this way.
        loop {
            let Some((&index, parent_path)) = path.split_last() else {
                // No frame splits this way: the window already has the whole extent.
                return Ok(());
            };
            let parent_path = parent_path.to_vec();
            let Some(parent) = self.frame_mut(&parent_path) else {
                return Ok(());
            };
            let (pw, ph) = (parent.width, parent.height);
            match &mut parent.node {
                Node::Split(d, children) if *d == direction => {
                    resize_child(children, index, direction, wanted, (pw, ph));
                    return Ok(());
                }
                _ => path = parent_path,
            }
        }
    }

    /// Changes `window`'s height or width by `delta` lines or columns.
    ///
    /// # Errors
    ///
    /// [`LayoutError::UnknownWindow`] if the window is not in the layout.
    pub fn change_size(
        &mut self,
        window: WindowId,
        direction: Direction,
        delta: isize,
    ) -> Result<(), LayoutError> {
        let area = self
            .area(window, StatusLines::Always)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let now = match direction {
            Direction::Column => area.height,
            Direction::Row => area.width,
        };
        let size = now.saturating_add_signed(delta).max(1);
        self.set_size(window, direction, size)
    }

    /// Exchanges `window` with the next window in its column or row, or the previous one if it
    /// is last, or with the `count`th window there (`:help CTRL-W_x`). Returns the window now
    /// where `window` was, which becomes current, or `None` if the other is not a window but
    /// a frame that splits further, or there is none (nothing happens then).
    pub fn exchange(&mut self, window: WindowId, count: Option<usize>) -> Option<WindowId> {
        let path = self.path(window)?;
        let (&index, parent_path) = path.split_last()?;
        let parent = self.frame_mut(parent_path)?;
        let Node::Split(_, children) = &mut parent.node else {
            return None;
        };
        let other = match count {
            Some(n) => n.checked_sub(1)?,
            None if index + 1 < children.len() => index + 1,
            None => index.checked_sub(1)?,
        };
        let other_window = children.get(other)?.window()?;
        if other == index {
            return None;
        }
        if let Some(Frame {
            node: Node::Leaf(w),
            ..
        }) = children.get_mut(index)
        {
            *w = other_window;
        }
        if let Some(Frame {
            node: Node::Leaf(w),
            ..
        }) = children.get_mut(other)
        {
            *w = window;
        }
        Some(other_window)
    }

    /// Rotates the windows of `window`'s column or row `count` times, downwards or to the
    /// right, or the other way (`:help CTRL-W_r`, `:help CTRL-W_R`). Each window keeps its
    /// size.
    ///
    /// # Errors
    ///
    /// [`LayoutError::CannotRotate`] if a frame there splits further (Vim's E443), and
    /// [`LayoutError::UnknownWindow`] if the window is not in the layout.
    pub fn rotate(
        &mut self,
        window: WindowId,
        downwards: bool,
        count: usize,
    ) -> Result<(), LayoutError> {
        let path = self
            .path(window)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let Some((_, parent_path)) = path.split_last() else {
            return Ok(());
        };
        let parent = self
            .frame_mut(parent_path)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let Node::Split(_, children) = &mut parent.node else {
            return Ok(());
        };
        if children.iter().any(|c| c.window().is_none()) {
            return Err(LayoutError::CannotRotate);
        }
        let len = children.len();
        let steps = count % len.max(1);
        if downwards {
            children.rotate_right(steps);
        } else {
            children.rotate_left(steps);
        }
        Ok(())
    }

    /// The window `count` steps from `window` in a direction (`:help CTRL-W_j` and the
    /// others), as Vim's `win_vert_neighbor()` and `win_horz_neighbor()` find it: up the tree
    /// to a frame with a neighbor that way, then down into it to the window at the cursor's
    /// screen row or column (`at`, relative to the area). Stops at the edge.
    #[must_use]
    pub fn neighbor(
        &self,
        window: WindowId,
        direction: Direction,
        forward: bool,
        count: usize,
        at: usize,
    ) -> WindowId {
        let mut current = window;
        for _ in 0..count.max(1) {
            match self.step(current, direction, forward, at) {
                Some(next) => current = next,
                None => break,
            }
        }
        current
    }

    /// The first window of the frame that holds `window` and the windows beside it, or
    /// `window` itself: where `:sp` puts nothing, but used to tell siblings apart in tests.
    #[must_use]
    pub fn first_window(&self) -> Option<WindowId> {
        self.root.first_window()
    }
}

impl Layout {
    /// Returns `true` if the frames fit together: no frame holds a single child or a child
    /// that splits its way, and the sizes of the children add up.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.root.is_valid()
    }

    /// The child indexes that lead from the root to `window`'s frame.
    fn path(&self, window: WindowId) -> Option<Vec<usize>> {
        fn find(frame: &Frame, window: WindowId, path: &mut Vec<usize>) -> bool {
            match &frame.node {
                Node::Leaf(w) => *w == window,
                Node::Split(_, children) => {
                    for (i, child) in children.iter().enumerate() {
                        path.push(i);
                        if find(child, window, path) {
                            return true;
                        }
                        path.pop();
                    }
                    false
                }
            }
        }
        let mut path = Vec::new();
        find(&self.root, window, &mut path).then_some(path)
    }

    fn frame_mut(&mut self, path: &[usize]) -> Option<&mut Frame> {
        let mut frame = &mut self.root;
        for &i in path {
            frame = match &mut frame.node {
                Node::Split(_, children) => children.get_mut(i)?,
                Node::Leaf(_) => return None,
            };
        }
        Some(frame)
    }

    fn frame(&self, path: &[usize]) -> Option<&Frame> {
        let mut frame = &self.root;
        for &i in path {
            frame = match &frame.node {
                Node::Split(_, children) => children.get(i)?,
                Node::Leaf(_) => return None,
            };
        }
        Some(frame)
    }

    /// Vim's rule for 'equalalways' after a split: equalize when another window in the same
    /// column or row (not a frame that splits further) is bigger than the smaller half.
    fn needs_equalizing(
        &self,
        old: WindowId,
        new: WindowId,
        direction: Direction,
        smaller: usize,
    ) -> bool {
        let Some(path) = self.path(new) else {
            return false;
        };
        let Some((_, parent_path)) = path.split_last() else {
            return false;
        };
        let Some(Frame {
            node: Node::Split(_, children),
            ..
        }) = self.frame(parent_path)
        else {
            return false;
        };
        let areas = self.areas(StatusLines::Always);
        children
            .iter()
            .filter_map(Frame::window)
            .filter(|&w| w != old && w != new)
            .filter_map(|w| areas.iter().find(|a| a.window == w))
            .any(|a| {
                let text = match direction {
                    Direction::Column => a.height,
                    Direction::Row => a.width,
                };
                text > smaller
            })
    }

    /// The windows that are direct children of the frame at `path`.
    fn child_windows(&self, path: &[usize]) -> Vec<WindowId> {
        match self.frame(path).map(|f| &f.node) {
            Some(Node::Split(_, children)) => children.iter().filter_map(Frame::window).collect(),
            _ => Vec::new(),
        }
    }

    /// After a frame took over its only child's contents, splices the child's children into
    /// the frame's parent if they split the same way. Returns whether it did.
    fn merge(&mut self, path: Vec<usize>) -> bool {
        let Some((&index, parent_path)) = path.split_last() else {
            return false;
        };
        let Some(parent) = self.frame_mut(parent_path) else {
            return false;
        };
        let Node::Split(direction, children) = &mut parent.node else {
            return false;
        };
        let same = matches!(
            children.get(index).map(|c| &c.node),
            Some(Node::Split(d, _)) if d == direction
        );
        if same {
            let child = children.remove(index);
            if let Node::Split(_, grandchildren) = child.node {
                for (offset, grandchild) in grandchildren.into_iter().enumerate() {
                    children.insert(index + offset, grandchild);
                }
            }
        }
        same
    }

    fn step(
        &self,
        window: WindowId,
        direction: Direction,
        forward: bool,
        at: usize,
    ) -> Option<WindowId> {
        let mut path = self.path(window)?;
        // Up to the nearest frame splitting `direction` with a sibling on the wanted side.
        let (sibling_path, mut origin) = loop {
            let (&index, parent_path) = path.split_last()?;
            let parent = self.frame(parent_path)?;
            if let Node::Split(d, children) = &parent.node
                && *d == direction
            {
                let next = if forward {
                    index.checked_add(1).filter(|&i| i < children.len())
                } else {
                    index.checked_sub(1)
                };
                if let Some(next) = next {
                    let mut p = parent_path.to_vec();
                    p.push(next);
                    let origin = self.offset(&p);
                    break (p, origin);
                }
            }
            path = parent_path.to_vec();
        };
        // Down into the sibling: across `direction`, the child at `at`; along it, the child
        // nearest to where we came from.
        let mut frame = self.frame(&sibling_path)?;
        loop {
            match &frame.node {
                Node::Leaf(w) => return Some(*w),
                Node::Split(d, children) if *d == direction => {
                    frame = if forward {
                        children.first()?
                    } else {
                        let last = children.last()?;
                        let skipped: usize = children
                            .iter()
                            .take(children.len() - 1)
                            .map(|c| c.extent(direction))
                            .sum();
                        match direction {
                            Direction::Column => origin.1 += skipped,
                            Direction::Row => origin.0 += skipped,
                        }
                        last
                    };
                }
                Node::Split(d, children) => {
                    let mut start = match d {
                        Direction::Column => origin.1,
                        Direction::Row => origin.0,
                    };
                    let mut chosen = children.last()?;
                    let mut chosen_start = start;
                    for child in children {
                        let end = start + child.extent(*d);
                        if at < end {
                            chosen = child;
                            chosen_start = start;
                            break;
                        }
                        chosen_start = start;
                        start = end;
                    }
                    match d {
                        Direction::Column => origin.1 = chosen_start,
                        Direction::Row => origin.0 = chosen_start,
                    }
                    frame = chosen;
                }
            }
        }
    }

    /// The top left corner of the frame at `path`.
    fn offset(&self, path: &[usize]) -> (usize, usize) {
        let (mut x, mut y) = (0, 0);
        let mut frame = &self.root;
        for &i in path {
            let Node::Split(direction, children) = &frame.node else {
                break;
            };
            for child in children.iter().take(i) {
                match direction {
                    Direction::Column => y += child.height,
                    Direction::Row => x += child.width,
                }
            }
            let Some(child) = children.get(i) else { break };
            frame = child;
        }
        (x, y)
    }
}

/// The size asked for, or `default`.
fn request_size(size: Option<usize>, default: usize) -> usize {
    size.unwrap_or(default).max(1)
}

/// Sets a frame's extent along `direction`, resizing its children to fit.
fn set_extent(frame: &mut Frame, direction: Direction, extent: usize) {
    let (w, h) = match direction {
        Direction::Column => (frame.width, extent),
        Direction::Row => (extent, frame.height),
    };
    frame.resize(w, h);
}

/// The window in `frame` nearest to a closed neighbor along `direction`: its first window if
/// the neighbor was before it, else its last.
fn nearest_window(frame: &Frame, direction: Direction, neighbor_before: bool) -> Option<WindowId> {
    match &frame.node {
        Node::Leaf(w) => Some(*w),
        Node::Split(d, children) => {
            let child = if *d == direction && !neighbor_before {
                children.last()?
            } else {
                children.first()?
            };
            nearest_window(child, direction, neighbor_before)
        }
    }
}

/// Gives the child at `index` the extent `wanted`, as far as the others' minimums allow:
/// growing takes room from the children after it, then before it; shrinking gives the room to
/// the child after it, or before it if it is last.
fn resize_child(
    children: &mut [Frame],
    index: usize,
    direction: Direction,
    wanted: usize,
    (pw, ph): (usize, usize),
) {
    let total = along(direction, pw, ph);
    let others_min: usize = children
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != index)
        .map(|(_, c)| c.min_extent(direction))
        .sum();
    let Some(current) = children.get(index).map(|c| c.extent(direction)) else {
        return;
    };
    let own_min = children
        .get(index)
        .map_or(MIN_EXTENT, |c| c.min_extent(direction));
    let wanted = wanted.clamp(own_min, total.saturating_sub(others_min).max(own_min));
    let mut sizes: Vec<usize> = children.iter().map(|c| c.extent(direction)).collect();
    let mins: Vec<usize> = children.iter().map(|c| c.min_extent(direction)).collect();
    if wanted > current {
        let mut need = wanted - current;
        let order: Vec<usize> = (index + 1..children.len())
            .chain((0..index).rev())
            .collect();
        for i in order {
            if need == 0 {
                break;
            }
            let spare = sizes
                .get(i)
                .copied()
                .unwrap_or(0)
                .saturating_sub(mins.get(i).copied().unwrap_or(0));
            let take = spare.min(need);
            if let Some(s) = sizes.get_mut(i) {
                *s -= take;
            }
            need -= take;
        }
        if let Some(s) = sizes.get_mut(index) {
            *s = wanted - need;
        }
    } else {
        let give = current - wanted;
        let receiver = if index + 1 < children.len() {
            index + 1
        } else {
            index.saturating_sub(1)
        };
        if receiver != index {
            if let Some(s) = sizes.get_mut(receiver) {
                *s += give;
            }
            if let Some(s) = sizes.get_mut(index) {
                *s = wanted;
            }
        }
    }
    for (child, size) in children.iter_mut().zip(sizes) {
        set_extent(child, direction, size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn w(n: u32) -> WindowId {
        WindowId::new(n)
    }

    fn split(direction: Direction) -> SplitRequest {
        SplitRequest {
            direction,
            after: false,
            size: None,
            equalize: true,
        }
    }

    fn heights(layout: &Layout) -> Vec<usize> {
        layout
            .areas(StatusLines::Always)
            .iter()
            .map(|a| a.height)
            .collect()
    }

    fn widths(layout: &Layout) -> Vec<usize> {
        layout
            .areas(StatusLines::Always)
            .iter()
            .map(|a| a.width)
            .collect()
    }

    #[test]
    fn splits_halve_the_window_as_vim_does() {
        // Vim 9.1 in 80x24 with laststatus=2: `:sp`, `:vs`, `<C-w>j<C-w>s` give heights
        // [11, 11, 5, 4] and widths [40, 39, 80, 80].
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(2), w(3), split(Direction::Row)).unwrap();
        layout.split(w(1), w(4), split(Direction::Column)).unwrap();
        assert_eq!(layout.describe(), "col(row(1, 2), 3, 4)");
        assert_eq!(layout.windows(), vec![w(3), w(2), w(4), w(1)]);
        assert_eq!(heights(&layout), vec![11, 11, 5, 4]);
        assert_eq!(widths(&layout), vec![40, 39, 80, 80]);
    }

    #[test]
    fn a_third_window_equalizes_when_a_sibling_is_bigger() {
        // `:sp` twice: the second split leaves a sibling of 11 lines, more than either half.
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(2), w(3), split(Direction::Column)).unwrap();
        assert_eq!(heights(&layout), vec![7, 7, 6]);
        let mut fixed = Layout::new(w(1), 80, 23);
        let no_equalize = SplitRequest {
            equalize: false,
            ..split(Direction::Column)
        };
        fixed.split(w(1), w(2), no_equalize).unwrap();
        fixed.split(w(2), w(3), no_equalize).unwrap();
        assert_eq!(heights(&fixed), vec![5, 5, 10]);
    }

    #[test]
    fn splitbelow_and_splitright_put_the_new_window_after() {
        let mut layout = Layout::new(w(1), 80, 23);
        let below = SplitRequest {
            after: true,
            ..split(Direction::Column)
        };
        layout.split(w(1), w(2), below).unwrap();
        assert_eq!(layout.windows(), vec![w(1), w(2)]);
        assert_eq!(heights(&layout), vec![10, 11]);
        let right = SplitRequest {
            after: true,
            ..split(Direction::Row)
        };
        layout.split(w(2), w(3), right).unwrap();
        assert_eq!(layout.describe(), "col(1, row(2, 3))");
        assert_eq!(widths(&layout), vec![80, 39, 40]);
    }

    #[test]
    fn a_small_window_cannot_be_split() {
        let mut layout = Layout::new(w(1), 80, 3);
        assert_eq!(
            layout.split(w(1), w(2), split(Direction::Column)),
            Err(LayoutError::NoRoom)
        );
        assert_eq!(
            layout.split(w(1), w(1), split(Direction::Row)),
            Err(LayoutError::DuplicateWindow(w(1)))
        );
        assert_eq!(
            layout.split(w(9), w(2), split(Direction::Row)),
            Err(LayoutError::UnknownWindow(w(9)))
        );
    }

    #[test]
    fn closing_gives_the_room_to_the_next_window_and_merges_frames() {
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(2), w(3), split(Direction::Row)).unwrap();
        // col(row(3, 2), 1): closing 3 leaves 2 alone in the row, which becomes a window of
        // the column again.
        let removed = layout.remove(w(3), ClosePreference::default()).unwrap();
        assert_eq!(removed.next, w(2));
        assert_eq!(removed.direction, Direction::Row);
        assert_eq!(layout.describe(), "col(1, 2)");
        let removed = layout.remove(w(2), ClosePreference::default()).unwrap();
        assert_eq!(removed.next, w(1));
        assert_eq!(layout.describe(), "1");
        assert_eq!(heights(&layout), vec![22]);
        assert_eq!(
            layout.remove(w(1), ClosePreference::default()),
            Err(LayoutError::LastWindow)
        );
    }

    #[test]
    fn splitbelow_gives_a_closed_window_s_room_to_the_one_above() {
        let mut layout = Layout::new(w(1), 80, 23);
        let no_equalize = SplitRequest {
            equalize: false,
            ..split(Direction::Column)
        };
        layout.split(w(1), w(2), no_equalize).unwrap();
        layout.split(w(1), w(3), no_equalize).unwrap();
        // col(2, 3, 1) with heights 11, 5, 4.
        let prefer = ClosePreference {
            below: true,
            right: false,
        };
        let removed = layout.remove(w(3), prefer).unwrap();
        assert_eq!(removed.next, w(2));
        assert_eq!(heights(&layout), vec![17, 4]);
    }

    #[test]
    fn a_nested_split_merges_into_its_grandparent() {
        // col(1, row(2, col(3, 4))): closing 2 leaves col(3, 4) alone in the row, and its
        // windows join the outer column.
        let mut layout = Layout::new(w(1), 80, 23);
        let below = SplitRequest {
            after: true,
            ..split(Direction::Column)
        };
        let right = SplitRequest {
            after: true,
            ..split(Direction::Row)
        };
        layout.split(w(1), w(2), below).unwrap();
        layout.split(w(2), w(3), right).unwrap();
        layout.split(w(3), w(4), below).unwrap();
        assert_eq!(layout.describe(), "col(1, row(2, col(3, 4)))");
        layout.remove(w(2), ClosePreference::default()).unwrap();
        assert_eq!(layout.describe(), "col(1, 2, 3)");
        assert!(layout.is_valid());
    }

    #[test]
    fn equalize_gives_the_current_window_the_rows_left_over() {
        let mut layout = Layout::new(w(1), 80, 23);
        let no_equalize = SplitRequest {
            equalize: false,
            ..split(Direction::Column)
        };
        layout.split(w(1), w(2), no_equalize).unwrap();
        layout.split(w(1), w(3), no_equalize).unwrap();
        layout.split(w(2), w(4), split(Direction::Row)).unwrap();
        layout.equalize(None, w(1));
        assert_eq!(layout.windows(), vec![w(4), w(2), w(3), w(1)]);
        assert_eq!(heights(&layout), vec![7, 7, 6, 7]);
        assert_eq!(widths(&layout), vec![40, 39, 80, 80]);
        layout.equalize(None, w(2));
        assert_eq!(heights(&layout), vec![7, 7, 7, 6]);
        assert_eq!(widths(&layout), vec![39, 40, 80, 80]);
    }

    #[test]
    fn removed_names_the_windows_left_beside_the_closed_one() {
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(1), w(3), split(Direction::Column)).unwrap();
        layout.split(w(2), w(4), split(Direction::Row)).unwrap();
        assert_eq!(layout.describe(), "col(row(1, 2), 3, 4)");
        let removed = layout.remove(w(3), ClosePreference::default()).unwrap();
        assert_eq!(removed.siblings, vec![w(1)]);
        // A row of two that loses one becomes a window: it has no siblings left.
        let removed = layout.remove(w(4), ClosePreference::default()).unwrap();
        assert_eq!(removed.siblings, Vec::new());
        assert_eq!(layout.describe(), "col(1, 2)");
        // A frame left with one split takes over its windows.
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Row)).unwrap();
        layout.split(w(1), w(3), split(Direction::Column)).unwrap();
        assert_eq!(layout.describe(), "row(1, col(2, 3))");
        assert_eq!(layout.windows(), vec![w(2), w(3), w(1)]);
        let removed = layout.remove(w(2), ClosePreference::default()).unwrap();
        assert_eq!(removed.siblings, vec![w(3), w(1)]);
        assert_eq!(layout.describe(), "col(1, 2)");
    }

    #[test]
    fn set_size_takes_room_from_the_windows_after_then_before() {
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(1), w(3), split(Direction::Column)).unwrap();
        assert_eq!(layout.windows(), vec![w(2), w(3), w(1)]);
        layout.set_size(w(3), Direction::Column, 10).unwrap();
        assert_eq!(heights(&layout), vec![7, 10, 3]);
        layout.set_size(w(3), Direction::Column, 100).unwrap();
        assert_eq!(heights(&layout), vec![1, 18, 1]);
        layout.set_size(w(3), Direction::Column, 2).unwrap();
        assert_eq!(heights(&layout), vec![1, 2, 17]);
        layout.change_size(w(1), Direction::Column, -3).unwrap();
        assert_eq!(heights(&layout), vec![1, 5, 14]);
    }

    #[test]
    fn set_size_in_a_nested_frame_resizes_the_frame_that_splits_that_way() {
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(2), w(3), split(Direction::Row)).unwrap();
        // col(row(3, 2), 1): the height of 3 is the height of the row.
        layout.set_size(w(3), Direction::Column, 15).unwrap();
        assert_eq!(heights(&layout), vec![15, 15, 6]);
    }

    #[test]
    fn exchange_and_rotate_follow_vim() {
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(2), w(3), split(Direction::Column)).unwrap();
        assert_eq!(layout.windows(), vec![w(3), w(2), w(1)]);
        assert_eq!(layout.exchange(w(3), None), Some(w(2)));
        assert_eq!(layout.windows(), vec![w(2), w(3), w(1)]);
        assert_eq!(layout.exchange(w(1), None), Some(w(3)));
        assert_eq!(layout.windows(), vec![w(2), w(1), w(3)]);
        assert_eq!(layout.exchange(w(2), Some(3)), Some(w(3)));
        assert_eq!(layout.windows(), vec![w(3), w(1), w(2)]);
        layout.rotate(w(1), true, 1).unwrap();
        assert_eq!(layout.windows(), vec![w(2), w(3), w(1)]);
        layout.rotate(w(1), false, 2).unwrap();
        assert_eq!(layout.windows(), vec![w(1), w(2), w(3)]);
        layout.split(w(2), w(4), split(Direction::Row)).unwrap();
        assert_eq!(layout.rotate(w(1), true, 1), Err(LayoutError::CannotRotate));
        // The next frame splits further: nothing is exchanged.
        assert_eq!(layout.exchange(w(1), None), None);
    }

    #[test]
    fn neighbors_follow_the_cursor_column() {
        // row(col(1, 2), 3) on the left of... : col(row(1, 2), 3)
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(2), w(3), split(Direction::Row)).unwrap();
        // col(row(3, 2), 1): from 1, up goes to 3 or 2 by the cursor column.
        assert_eq!(layout.neighbor(w(1), Direction::Column, false, 1, 10), w(3));
        assert_eq!(layout.neighbor(w(1), Direction::Column, false, 1, 50), w(2));
        assert_eq!(layout.neighbor(w(3), Direction::Row, true, 1, 0), w(2));
        assert_eq!(layout.neighbor(w(2), Direction::Row, true, 1, 0), w(2));
        assert_eq!(layout.neighbor(w(2), Direction::Column, true, 5, 0), w(1));
        assert_eq!(layout.neighbor(w(3), Direction::Row, false, 1, 0), w(3));
    }

    #[test]
    fn edges_take_a_whole_side() {
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Row)).unwrap();
        layout
            .split_edge(w(3), Direction::Column, true, None)
            .unwrap();
        assert_eq!(layout.describe(), "col(row(1, 2), 3)");
        layout
            .split_edge(w(4), Direction::Row, false, None)
            .unwrap();
        assert_eq!(layout.describe(), "row(1, col(row(2, 3), 4))");
        assert!(layout.is_valid());
    }

    #[test]
    fn laststatus_decides_the_status_line_of_the_bottom_windows() {
        let mut layout = Layout::new(w(1), 80, 23);
        assert!(!layout.areas(StatusLines::Multiple)[0].status_line);
        assert_eq!(layout.areas(StatusLines::Multiple)[0].height, 23);
        layout.split(w(1), w(2), split(Direction::Row)).unwrap();
        let areas = layout.areas(StatusLines::Never);
        assert!(areas.iter().all(|a| !a.status_line));
        assert!(areas[0].separator && !areas[1].separator);
        assert!(
            layout
                .areas(StatusLines::Multiple)
                .iter()
                .all(|a| a.status_line)
        );
    }

    #[test]
    fn resizing_the_area_keeps_the_proportions() {
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.resize(40, 47);
        assert_eq!(heights(&layout), vec![23, 22]);
        assert_eq!(widths(&layout), vec![40, 40]);
        layout.resize(10, 3);
        assert!(layout.is_valid());
    }

    #[derive(Debug, Clone)]
    enum Op {
        Split(usize, bool, bool, Option<usize>),
        Edge(bool, bool),
        Close(usize, bool),
        Resize(usize, usize),
        SetSize(usize, bool, usize),
        Equalize,
        Exchange(usize),
        Rotate(usize, bool),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            (
                0..8usize,
                any::<bool>(),
                any::<bool>(),
                proptest::option::of(0..30usize)
            )
                .prop_map(|(i, v, a, s)| Op::Split(i, v, a, s)),
            (any::<bool>(), any::<bool>()).prop_map(|(v, e)| Op::Edge(v, e)),
            (0..8usize, any::<bool>()).prop_map(|(i, p)| Op::Close(i, p)),
            (1..200usize, 1..80usize).prop_map(|(w, h)| Op::Resize(w, h)),
            (0..8usize, any::<bool>(), 0..60usize).prop_map(|(i, v, s)| Op::SetSize(i, v, s)),
            Just(Op::Equalize),
            (0..8usize).prop_map(Op::Exchange),
            (0..8usize, any::<bool>()).prop_map(|(i, d)| Op::Rotate(i, d)),
        ]
    }

    proptest! {
        /// Whatever happens to a layout, its frames fit together, its windows tile the area
        /// without overlapping, and no window is lost or duplicated.
        #[test]
        fn layouts_stay_valid(ops in proptest::collection::vec(op(), 1..40)) {
            let mut layout = Layout::new(w(1), 80, 23);
            let mut next = 2;
            let mut alive = vec![w(1)];
            for op in ops {
                let pick = |i: usize, alive: &[WindowId]| alive[i % alive.len()];
                match op {
                    Op::Split(i, vertical, after, size) => {
                        let target = pick(i, &alive);
                        let direction = if vertical { Direction::Row } else { Direction::Column };
                        let request = SplitRequest { direction, after, size, equalize: true };
                        if layout.split(target, w(next), request).is_ok() {
                            alive.push(w(next));
                        }
                        next += 1;
                    }
                    Op::Edge(vertical, at_end) => {
                        let direction = if vertical { Direction::Row } else { Direction::Column };
                        if layout.split_edge(w(next), direction, at_end, None).is_ok() {
                            alive.push(w(next));
                        }
                        next += 1;
                    }
                    Op::Close(i, prefer) => {
                        let target = pick(i, &alive);
                        let preference = ClosePreference { below: prefer, right: prefer };
                        if let Ok(removed) = layout.remove(target, preference) {
                            alive.retain(|&x| x != target);
                            prop_assert!(alive.contains(&removed.next));
                        } else {
                            prop_assert_eq!(alive.len(), 1);
                        }
                    }
                    Op::Resize(width, height) => layout.resize(width, height),
                    Op::SetSize(i, vertical, size) => {
                        let direction = if vertical { Direction::Row } else { Direction::Column };
                        layout.set_size(pick(i, &alive), direction, size).unwrap();
                    }
                    Op::Equalize => layout.equalize(None, alive[0]),
                    Op::Exchange(i) => {
                        let _ = layout.exchange(pick(i, &alive), None);
                    }
                    Op::Rotate(i, down) => {
                        let _ = layout.rotate(pick(i, &alive), down, 1);
                    }
                }
                prop_assert!(layout.is_valid());
                let mut windows = layout.windows();
                windows.sort();
                let mut expected = alive.clone();
                expected.sort();
                prop_assert_eq!(windows, expected);
            }
        }
    }
}
