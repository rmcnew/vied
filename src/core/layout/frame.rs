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

use std::collections::BTreeSet;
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
    #[error("guru: window {0} is not in this tab page")]
    UnknownWindow(WindowId),
    /// The window is already in this layout.
    #[error("guru: window {0} is already in this tab page")]
    DuplicateWindow(WindowId),
    /// The last window cannot be closed this way (Vim's E444).
    #[error("E444: Cannot close last window")]
    LastWindow,
    /// Windows can be rotated only among windows that are not split (Vim's E443).
    #[error("E443: Cannot rotate when another window is split")]
    CannotRotate,
}

impl StatusLines {
    /// Whether the windows at the bottom of a layout of `windows` windows have a status line.
    fn at_bottom(self, windows: usize) -> bool {
        match self {
            Self::Never => false,
            Self::Multiple => windows > 1,
            Self::Always => true,
        }
    }
}

/// The options that decide the sizes of windows: which windows have a status line
/// ('laststatus'), and the least height and width the current window gets where there is
/// room ('winheight' and 'winwidth').
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeOptions {
    /// When the windows at the bottom have a status line.
    pub status: StatusLines,
    /// The least height of the current window's text ('winheight').
    pub height: usize,
    /// The least width of the current window's text ('winwidth').
    pub width: usize,
}

impl Default for SizeOptions {
    /// Vim's defaults: 'laststatus' 1, 'winheight' 1, and 'winwidth' 20.
    fn default() -> Self {
        Self {
            status: StatusLines::default(),
            height: 1,
            width: 20,
        }
    }
}

/// The smallest frame: one line of text and a status line, or one column and a separator.
/// A window at the right edge of the area has no separator, and one at the bottom has no
/// status line with 'laststatus' 0, so its frame can be one cell wide or high ([`Ends`]).
const MIN_EXTENT: usize = 2;

/// The edges of the area that a frame reaches where its windows have no border: the right
/// edge, where they have no separator, and the bottom when the windows there have no status
/// line. There a window's frame can be one cell wide or high, as in Vim, whose
/// `frame_minwidth()` and `frame_minheight()` count only the borders a window has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ends {
    /// The frame reaches the right edge.
    right: bool,
    /// The frame reaches the bottom, and the windows there have no status line.
    bottom: bool,
}

impl Ends {
    /// The edges the area itself reaches: the right edge, and the bottom if the windows
    /// there have no status line.
    fn area(bottom_status: bool) -> Self {
        Self {
            right: true,
            bottom: !bottom_status,
        }
    }

    /// The edges that child `index` of a frame split along `split` reaches: in a column
    /// every child reaches the column's right edge and only the last its bottom, and the
    /// other way round in a row.
    fn child(self, split: Direction, index: usize, last: usize) -> Self {
        let is_last = index == last;
        match split {
            Direction::Column => Self {
                right: self.right,
                bottom: self.bottom && is_last,
            },
            Direction::Row => Self {
                right: self.right && is_last,
                bottom: self.bottom,
            },
        }
    }

    /// The edges the frame still reaches once a new frame goes after it along `direction`.
    fn before_new(self, direction: Direction, after: bool) -> Self {
        Self {
            right: self.right && !(after && direction == Direction::Row),
            bottom: self.bottom && !(after && direction == Direction::Column),
        }
    }

    /// Whether the frame's windows have no border along `direction`: no separator at their
    /// right ([`Direction::Row`]) or no status line below them ([`Direction::Column`]).
    fn open(self, direction: Direction) -> bool {
        match direction {
            Direction::Column => self.bottom,
            Direction::Row => self.right,
        }
    }
}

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
    /// The text height and width `current` gets where there is room ('winheight' and
    /// 'winwidth').
    wanted_height: isize,
    wanted_width: isize,
    /// Which windows have a status line.
    status: StatusLines,
}

impl Equalizing {
    fn new(
        direction: Option<Direction>,
        current: WindowId,
        only_current: bool,
        sizes: SizeOptions,
    ) -> Self {
        Self {
            current,
            only_current,
            heights: direction != Some(Direction::Row),
            widths: direction != Some(Direction::Column),
            wanted_height: signed(sizes.height.clamp(1, MAX_EXTENT)),
            wanted_width: signed(sizes.width.clamp(1, MAX_EXTENT)),
            status: sizes.status,
        }
    }

    /// The text size the current window wants along `direction` and the least any window
    /// has: 'winheight' and Vim's default 'winminheight', or 'winwidth' and 'winminwidth'.
    fn minimums(&self, direction: Direction) -> (isize, isize) {
        match direction {
            Direction::Column => (self.wanted_height, 1),
            Direction::Row => (self.wanted_width, 1),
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

    /// The smallest this frame can be along `direction`: one cell of text for each window,
    /// and its border where it has one; `ends` says where it has none.
    fn min_extent(&self, direction: Direction, ends: Ends) -> usize {
        match &self.node {
            Node::Leaf(_) if ends.open(direction) => 1,
            Node::Leaf(_) => MIN_EXTENT,
            Node::Split(d, children) => {
                let last = children.len().saturating_sub(1);
                let mins = children
                    .iter()
                    .enumerate()
                    .map(|(i, c)| c.min_extent(direction, ends.child(*d, i, last)));
                if *d == direction {
                    mins.sum()
                } else {
                    mins.max().unwrap_or(MIN_EXTENT)
                }
            }
        }
    }

    fn contains(&self, window: WindowId) -> bool {
        match &self.node {
            Node::Leaf(w) => *w == window,
            Node::Split(_, children) => children.iter().any(|c| c.contains(window)),
        }
    }

    /// Whether the frame keeps its width when windows are made the same size (Vim's
    /// `frame_fixed_width()`): a window in `fixed`, a row with one, or a column of them.
    fn fixed_width(&self, fixed: &BTreeSet<WindowId>) -> bool {
        match &self.node {
            Node::Leaf(w) => fixed.contains(w),
            Node::Split(Direction::Row, children) => children.iter().any(|c| c.fixed_width(fixed)),
            Node::Split(Direction::Column, children) => {
                children.iter().all(|c| c.fixed_width(fixed))
            }
        }
    }

    /// The smallest this frame can be along `direction` while `current` gets 'winheight' or
    /// 'winwidth' and every other window 'winminheight' or 'winminwidth' (Vim's
    /// `frame_minheight()` and `frame_minwidth()`). `ends` says where its windows have no
    /// border.
    fn min_size(
        &self,
        direction: Direction,
        current: Option<WindowId>,
        how: &Equalizing,
        ends: Ends,
    ) -> isize {
        match &self.node {
            Node::Leaf(window) => {
                let (wanted, least) = how.minimums(direction);
                let text = if Some(*window) == current {
                    wanted
                } else {
                    least
                };
                text + isize::from(!ends.open(direction))
            }
            Node::Split(split, children) => {
                let last = children.len().saturating_sub(1);
                let sizes = children
                    .iter()
                    .enumerate()
                    .map(|(i, c)| c.min_size(direction, current, how, ends.child(*split, i, last)));
                if *split == direction {
                    sizes.sum()
                } else {
                    sizes.max().unwrap_or(0)
                }
            }
        }
    }

    /// Changes the size of the frame, sharing the change among its children in proportion to
    /// their sizes, as far as their minimum sizes allow. `ends` says where its windows have
    /// no border.
    fn resize(&mut self, width: usize, height: usize, ends: Ends) {
        self.width = width;
        self.height = height;
        if let Node::Split(direction, children) = &mut self.node {
            let direction = *direction;
            let last = children.len().saturating_sub(1);
            let child_ends = |i| ends.child(direction, i, last);
            let sizes: Vec<usize> = children.iter().map(|c| c.extent(direction)).collect();
            let mins: Vec<usize> = children
                .iter()
                .enumerate()
                .map(|(i, c)| c.min_extent(direction, child_ends(i)))
                .collect();
            let shares = distribute(&sizes, &mins, along(direction, width, height));
            for (i, (child, share)) in children.iter_mut().zip(shares).enumerate() {
                match direction {
                    Direction::Column => child.resize(width, share, child_ends(i)),
                    Direction::Row => child.resize(share, height, child_ends(i)),
                }
            }
        }
    }

    /// Takes one line from the frame, from its last windows first, as Vim's
    /// `frame_new_height()` takes lines from the bottom of a column. The frame is not at the
    /// bottom of the area, so its windows have status lines. Returns `false`, changing
    /// nothing, if every window is as small as it can be.
    fn take_line(&mut self) -> bool {
        let closed = Ends {
            right: false,
            bottom: false,
        };
        if self.height <= self.min_extent(Direction::Column, closed) {
            return false;
        }
        let taken = match &mut self.node {
            Node::Leaf(_) => true,
            Node::Split(Direction::Column, children) => {
                children.iter_mut().rev().any(Frame::take_line)
            }
            // Each frame of the row is as high as the row, so each has a line to spare; every
            // one gives it.
            Node::Split(Direction::Row, children) => {
                let mut taken = true;
                for child in children.iter_mut() {
                    taken &= child.take_line();
                }
                taken
            }
        };
        if taken {
            self.height -= 1;
        }
        taken
    }

    /// Gives the frame one more line at its bottom: to its last window, or to each window
    /// along the bottom of a row.
    fn give_line(&mut self) {
        match &mut self.node {
            Node::Leaf(_) => {}
            Node::Split(Direction::Column, children) => {
                if let Some(last) = children.last_mut() {
                    last.give_line();
                }
            }
            Node::Split(Direction::Row, children) => children.iter_mut().for_each(Frame::give_line),
        }
        self.height += 1;
    }

    /// Gives the frame `width` by `height` cells and makes its windows the same size (Vim's
    /// `win_equal_rec()`).
    ///
    /// Along a split that is being equalized, the frame holding the current window gets its
    /// share rounded up, then each other frame gets the room left in proportion to the windows
    /// it stacks that way, rounded to the nearest cell, and the last frame takes what remains.
    /// Along a split that is not, the frames keep their sizes but the last. With
    /// `only_current`, a frame across the whole area that keeps its size and does not hold the
    /// current window is left as it is. Across a row, a frame of `fixed` windows keeps its
    /// width as far as there is room, and takes no share of the rest (Vim's 'winfixwidth').
    fn equalize(
        &mut self,
        how: Equalizing,
        fixed: &BTreeSet<WindowId>,
        top: bool,
        ends: Ends,
        width: usize,
        height: usize,
    ) {
        self.width = width;
        self.height = height;
        let Node::Split(direction, children) = &mut self.node else {
            return;
        };
        let direction = *direction;
        let (wanted, least) = how.minimums(direction);
        let equalizing = match direction {
            Direction::Column => how.heights,
            Direction::Row => how.widths,
        };
        let last = children.len().saturating_sub(1);
        let mut total_windows = 0;
        let mut room = 0;
        let mut current_size = 0;
        let mut has_current = false;
        let mut fixed_sizes: Vec<Option<isize>> = vec![None; children.len()];
        if equalizing {
            // The last window has no border where the frame reaches an open edge (no
            // separator at the right, no status line at the bottom with 'laststatus' 0), so
            // it counts one more cell.
            let extra = isize::from(ends.open(direction));
            let mins = children.iter().enumerate().map(|(i, c)| {
                let end = ends.child(direction, i, last);
                (
                    c.min_size(direction, None, &how, end),
                    c.min_size(direction, Some(how.current), &how, end),
                )
            });
            let (least_total, wanted_total) =
                mins.fold((0, 0), |(n, m), (cn, cm)| (n + cn, m + cm));
            total_windows = (least_total + extra) / (least + 1);
            has_current = children.iter().any(|c| c.contains(how.current));
            room = signed(along(direction, width, height)) - wanted_total;
            let mut current_decided = false;
            if room < 0 {
                current_size = wanted + room;
                room = 0;
                current_decided = true;
            } else if direction == Direction::Row {
                for (i, child) in children.iter().enumerate() {
                    if !child.fixed_width(fixed) {
                        continue;
                    }
                    let end = ends.child(direction, i, last);
                    let n = child.min_size(direction, None, &how, end);
                    let mut size = signed(child.extent(direction));
                    if child.contains(how.current) {
                        room += wanted - least;
                        current_size = 0;
                        current_decided = true;
                        // As in Vim's `win_equal_rec()`, the frame's width, separator
                        // included, is held to 'winwidth', and a fixed frame holding the
                        // current window takes no windows from the count but the current
                        // one; `CTRL-W =` then sizes windows as Vim does.
                        size = size.max(wanted);
                    } else {
                        // Its windows take no share of the room.
                        let open = if i == last { extra } else { 0 };
                        total_windows -= (n + open) / (least + 1);
                    }
                    room -= size - n;
                    if room < 0 {
                        size += room;
                        room = 0;
                    }
                    if let Some(slot) = fixed_sizes.get_mut(i) {
                        *slot = Some(size);
                    }
                }
            }
            if !current_decided {
                current_size = if !has_current {
                    0
                } else if total_windows > 1
                    && (room + total_windows - 2) / (total_windows - 1) > wanted
                {
                    let size = (room + wanted + (total_windows - 1) * (least + 1)) / total_windows;
                    room -= size - wanted;
                    size
                } else {
                    wanted
                };
            }
            if has_current {
                total_windows -= 1;
            }
        }
        let mut remaining = signed(along(direction, width, height));
        for (i, child) in children.iter_mut().enumerate() {
            let end = ends.child(direction, i, last);
            let mut windows = 1;
            let fixed_size = fixed_sizes.get(i).copied().flatten();
            let size = if i == last {
                remaining
            } else if !equalizing {
                signed(child.extent(direction))
            } else if let Some(size) = fixed_size {
                windows = 0;
                size
            } else {
                let n = child.min_size(direction, None, &how, end);
                let m = child.min_size(direction, Some(how.current), &how, end);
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
                    Direction::Column => child.equalize(how, fixed, false, end, width, size),
                    Direction::Row => child.equalize(how, fixed, false, end, size, height),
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

/// The largest width or height of a layout: a terminal's size is a `u16`. Keeping sizes this
/// small keeps every sum of them far from overflowing, also as `isize` when windows are made
/// the same size.
pub const MAX_EXTENT: usize = u16::MAX as usize;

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
    /// Which windows have a status line, and the size the new window, which becomes
    /// current, gets when the windows are made the same size.
    pub sizes: SizeOptions,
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
/// use guru::core::layout::{
///     Direction, Layout, SizeOptions, SplitRequest, StatusLines, WindowId,
/// };
///
/// let (one, two) = (WindowId::new(1000), WindowId::new(1001));
/// let mut layout = Layout::new(one, 80, 23);
/// let sizes = SizeOptions { status: StatusLines::Always, ..SizeOptions::default() };
/// let request =
///     SplitRequest { direction: Direction::Column, after: false, size: None, equalize: true, sizes };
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
    /// The windows that keep their width when windows are made the same size, as with
    /// Vim's 'winfixwidth'.
    fixed_width: BTreeSet<WindowId>,
}

#[invariant(self.is_valid(), "the frames of a layout fit together")]
impl Layout {
    /// Creates a layout holding one window in an area of `width` by `height` cells, each at
    /// most [`MAX_EXTENT`].
    #[must_use]
    pub fn new(window: WindowId, width: usize, height: usize) -> Self {
        Self {
            root: Frame::leaf(window, width.min(MAX_EXTENT), height.min(MAX_EXTENT)),
            fixed_width: BTreeSet::new(),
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
        let bottom_status = status.at_bottom(raw.len());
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
                let status_line = !bottom || bottom_status;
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
    /// their sizes. Each size is at most [`MAX_EXTENT`]. `status` says which windows have a
    /// status line.
    pub fn resize(&mut self, width: usize, height: usize, status: StatusLines) {
        let ends = self.area_ends(status);
        self.root
            .resize(width.min(MAX_EXTENT), height.min(MAX_EXTENT), ends);
    }

    /// Makes all windows the same size along `direction`, or both ways (`:help CTRL-W_=`),
    /// except that `current` gets at least the height and width `sizes` gives it, where there
    /// is room. Where the cells do not share out evenly, `current` gets one more.
    pub fn equalize(
        &mut self,
        direction: Option<Direction>,
        current: WindowId,
        sizes: SizeOptions,
    ) {
        self.equalize_with(Equalizing::new(direction, current, false, sizes));
    }

    /// Makes the windows the same size along `direction`, or both ways, after `current` was
    /// split off or took the room of a closed window: as [`Layout::equalize`], but a column or
    /// row across the whole area that does not hold `current` keeps its windows' sizes.
    pub fn equalize_around(
        &mut self,
        direction: Option<Direction>,
        current: WindowId,
        sizes: SizeOptions,
    ) {
        self.equalize_with(Equalizing::new(direction, current, true, sizes));
    }

    /// Makes the windows the same size along the direction in which a closed window's room
    /// was given, as Vim does with 'equalalways'; `current` is the window that is current
    /// now. Only around it ([`Layout::equalize_around`]) if it was beside the closed window.
    pub fn equalize_after_close(
        &mut self,
        removed: &Removed,
        current: WindowId,
        sizes: SizeOptions,
    ) {
        let only_current = removed.siblings.contains(&current);
        self.equalize_with(Equalizing::new(
            Some(removed.direction),
            current,
            only_current,
            sizes,
        ));
    }

    fn equalize_with(&mut self, how: Equalizing) {
        let (width, height) = (self.root.width, self.root.height);
        let ends = self.area_ends(how.status);
        self.root
            .equalize(how, &self.fixed_width, true, ends, width, height);
    }

    /// Makes `window` keep its width when windows are made the same size, or stops it, as
    /// Vim's 'winfixwidth' does.
    pub fn set_fixed_width(&mut self, window: WindowId, fixed: bool) {
        if fixed {
            self.fixed_width.insert(window);
        } else {
            self.fixed_width.remove(&window);
        }
    }

    /// Returns `true` if `window` keeps its width when windows are made the same size.
    #[must_use]
    pub fn has_fixed_width(&self, window: WindowId) -> bool {
        self.fixed_width.contains(&window)
    }

    /// Makes room for the status lines that `status` gives the windows at the bottom, which
    /// had none with 'laststatus' 0: a window there that would be left without a line of text
    /// takes one from the nearest frame above it that can spare one, as Vim's
    /// `last_status_rec()` does. Vim takes a line for each window of a row along the bottom,
    /// leaving lines unused; here the row takes one line for all of them.
    ///
    /// # Errors
    ///
    /// [`LayoutError::NoRoom`] if no frame above can spare a line (Vim's E36). The windows
    /// with room are fitted all the same.
    pub fn fit_status_lines(&mut self, status: StatusLines) -> Result<(), LayoutError> {
        let mut result = Ok(());
        let mut skipped = Vec::new();
        loop {
            let bare = self
                .areas(status)
                .into_iter()
                .find(|a| a.status_line && a.height == 0 && !skipped.contains(&a.window));
            let Some(area) = bare else {
                return result;
            };
            let fitted = self
                .path(area.window)
                .is_some_and(|path| self.take_line_above(path));
            if !fitted {
                skipped.push(area.window);
                result = Err(LayoutError::NoRoom);
            }
        }
    }

    /// Takes a line for the frame at `path` from the nearest frame above it that can spare one:
    /// up through the frames before it in a column, and on to the column's parent, as in Vim's
    /// `last_status_rec()`. The line goes to the bottom of the last frame of the column that
    /// gave it, which holds the frame at `path`. Returns `false` if no frame can spare one.
    fn take_line_above(&mut self, mut path: Vec<usize>) -> bool {
        loop {
            let Some((&index, parent_path)) = path.split_last() else {
                return false;
            };
            let parent_path = parent_path.to_vec();
            let Some(parent) = self.frame_mut(&parent_path) else {
                return false;
            };
            match &mut parent.node {
                Node::Split(Direction::Column, children) if index > 0 => {
                    if children.get_mut(index - 1).is_some_and(Frame::take_line) {
                        if let Some(last) = children.last_mut() {
                            last.give_line();
                        }
                        return true;
                    }
                    path = parent_path;
                    path.push(index - 1);
                }
                _ => path = parent_path,
            }
        }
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
        let frame = self
            .frame(&path)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let extent = frame.extent(direction);
        let (cross_w, cross_h) = (frame.width, frame.height);
        // Where the window has no border once there are two windows: a window at the bottom
        // gets a status line then unless 'laststatus' is 0, as Vim's `win_split_ins()` gives
        // it one ("need_status").
        let ends = self.ends_at(&path, Ends::area(request.sizes.status.at_bottom(2)));
        // The window leaves the right edge or the bottom when the new one goes after it.
        let old_ends = ends.before_new(direction, request.after);
        // The text the window has along the split, and the border cell after it: the status
        // line or the separator column.
        let border = usize::from(!ends.open(direction));
        let text = extent.saturating_sub(border);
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
                    set_extent(old, direction, old_extent, old_ends);
                }
                let at = if request.after { index + 1 } else { index };
                children.insert(at.min(children.len()), new_frame);
            }
        } else {
            let frame = self
                .frame_mut(&path)
                .ok_or(LayoutError::UnknownWindow(window))?;
            let mut old = frame.clone();
            set_extent(&mut old, direction, old_extent, old_ends);
            let children = if request.after {
                vec![old, new_frame]
            } else {
                vec![new_frame, old]
            };
            frame.node = Node::Split(direction, children);
        }
        if request.equalize
            && request.size.is_none()
            && self.needs_equalizing(
                window,
                new,
                direction,
                new_text.min(old_text),
                request.sizes.status,
            )
        {
            self.equalize_around(Some(direction), new, request.sizes);
        }
        Ok(())
    }

    /// Puts `new` along a whole edge of the area: at the top or bottom ([`Direction::Column`])
    /// or the left or right ([`Direction::Row`]), as `:topleft` and `:botright` do. It gets
    /// half of the area's text that way, or `size`. `status` says which windows have a
    /// status line.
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
        status: StatusLines,
    ) -> Result<(), LayoutError> {
        if self.contains(new) {
            return Err(LayoutError::DuplicateWindow(new));
        }
        let (width, height) = (self.root.width, self.root.height);
        let extent = self.root.extent(direction);
        let text = extent.saturating_sub(1);
        // The windows there now leave the right edge or the bottom when the new one goes
        // there.
        let old_ends = Ends::area(status.at_bottom(2)).before_new(direction, at_end);
        let min = self.root.min_extent(direction, old_ends);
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
            Direction::Column => old.resize(width, rest, old_ends),
            Direction::Row => old.resize(rest, height, old_ends),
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

    /// Removes `window`; a neighbor takes its room (Vim's `winframe_remove()`). `status` says
    /// which windows have a status line.
    ///
    /// # Errors
    ///
    /// [`LayoutError::LastWindow`] if it is the only window, and
    /// [`LayoutError::UnknownWindow`] if it is not in the layout.
    pub fn remove(
        &mut self,
        window: WindowId,
        prefer: ClosePreference,
        status: StatusLines,
    ) -> Result<Removed, LayoutError> {
        let path = self
            .path(window)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let Some((&index, parent_path)) = path.split_last() else {
            return Err(LayoutError::LastWindow);
        };
        let parent_ends = self.ends_at(parent_path, self.area_ends(status));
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
        let last = children.len().saturating_sub(1);
        let ends = parent_ends.child(direction, receiver, last);
        if let Some(frame) = children.get_mut(receiver) {
            let grown = frame.extent(direction) + closed.extent(direction);
            match direction {
                Direction::Column => frame.resize(pw, grown, ends),
                Direction::Row => frame.resize(grown, ph, ends),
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
        self.fixed_width.remove(&window);
        Ok(Removed {
            next,
            direction,
            siblings,
        })
    }

    /// Sets the height ([`Direction::Column`]) or width ([`Direction::Row`]) of `window`'s
    /// text, taking room from the windows after it and then before it, or giving room to the
    /// window after it (Vim's `frame_setheight()` and `frame_setwidth()`). The size is
    /// limited by the room there is; `status` says which windows have a status line, which
    /// is not part of the text.
    ///
    /// # Errors
    ///
    /// [`LayoutError::UnknownWindow`] if the window is not in the layout.
    pub fn set_size(
        &mut self,
        window: WindowId,
        direction: Direction,
        text: usize,
        status: StatusLines,
    ) -> Result<(), LayoutError> {
        let mut path = self
            .path(window)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let area = self
            .area(window, status)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let border = match direction {
            Direction::Column => usize::from(area.status_line),
            Direction::Row => usize::from(area.separator),
        };
        // Any number can be asked for (`:resize 99999999999`); there is never more room than
        // the area has.
        let wanted = text.clamp(1, MAX_EXTENT) + border;
        // The nearest frame, from the window up, whose parent splits this way.
        loop {
            let Some((&index, parent_path)) = path.split_last() else {
                // No frame splits this way: the window already has the whole extent.
                return Ok(());
            };
            let parent_path = parent_path.to_vec();
            let ends = self.ends_at(&parent_path, self.area_ends(status));
            let Some(parent) = self.frame_mut(&parent_path) else {
                return Ok(());
            };
            let (pw, ph) = (parent.width, parent.height);
            match &mut parent.node {
                Node::Split(d, children) if *d == direction => {
                    resize_child(children, index, direction, wanted, (pw, ph), ends);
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
        status: StatusLines,
    ) -> Result<(), LayoutError> {
        let area = self
            .area(window, status)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let now = match direction {
            Direction::Column => area.height,
            Direction::Row => area.width,
        };
        let size = now.saturating_add_signed(delta).max(1);
        self.set_size(window, direction, size, status)
    }

    /// Exchanges `window` with the next window in its column or row, or the previous one if it
    /// is last, or with the `count`th window there (`:help CTRL-W_x`). Returns the window now
    /// where `window` was, which becomes current, or `None` if the other is not a window but
    /// a frame that splits further, or there is none (nothing happens then). Each window keeps
    /// its size, as in Vim; `status` says which status lines there are.
    pub fn exchange(
        &mut self,
        window: WindowId,
        count: Option<usize>,
        status: StatusLines,
    ) -> Option<WindowId> {
        let path = self.path(window)?;
        let (&index, parent_path) = path.split_last()?;
        let Node::Split(_, children) = &self.frame(parent_path)?.node else {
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
        self.move_windows(parent_path, status, |children| children.swap(index, other));
        Some(other_window)
    }

    /// Rotates the windows of `window`'s column or row `count` times, downwards or to the
    /// right, or the other way (`:help CTRL-W_r`, `:help CTRL-W_R`). Each window keeps its
    /// size, as in Vim; `status` says which status lines there are.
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
        status: StatusLines,
    ) -> Result<(), LayoutError> {
        let path = self
            .path(window)
            .ok_or(LayoutError::UnknownWindow(window))?;
        let Some((_, parent_path)) = path.split_last() else {
            return Ok(());
        };
        let Some(Frame {
            node: Node::Split(_, children),
            ..
        }) = self.frame(parent_path)
        else {
            return Ok(());
        };
        if children.iter().any(|c| c.window().is_none()) {
            return Err(LayoutError::CannotRotate);
        }
        let steps = count % children.len().max(1);
        self.move_windows(parent_path, status, |children| {
            if downwards {
                children.rotate_right(steps);
            } else {
                children.rotate_left(steps);
            }
        });
        Ok(())
    }

    /// Reorders the frames of the split at `parent_path` with `reorder`, keeping the size of
    /// the text of each window among them. The border a frame has along the split, a status
    /// line or a separator, belongs to its place: the last frame of a column at the bottom
    /// has no status line with 'laststatus' 0, and the last of a row at the right edge has no
    /// separator. So, as Vim's `win_exchange()` and `win_rotate()` exchange `w_status_height`
    /// and `w_vsep_width`, a window that moves takes its text and the border of its new
    /// place (finding M-10). Frames that split further keep their sizes, as do all frames if a
    /// window has no text at all, which a frame without a border could not hold.
    fn move_windows(
        &mut self,
        parent_path: &[usize],
        status: StatusLines,
        reorder: impl FnOnce(&mut [Frame]),
    ) {
        let areas = self.areas(status);
        let Some(Frame {
            node: Node::Split(direction, children),
            ..
        }) = self.frame_mut(parent_path)
        else {
            return;
        };
        let direction = *direction;
        let text = |window: WindowId| {
            let area = areas.iter().find(|a| a.window == window)?;
            Some(match direction {
                Direction::Column => area.height,
                Direction::Row => area.width,
            })
        };
        // The border of each place before the move, and the text of each window.
        let borders: Vec<Option<usize>> = children
            .iter()
            .map(|c| {
                let text = text(c.window()?)?;
                Some(c.extent(direction).saturating_sub(text))
            })
            .collect();
        reorder(children);
        let sizes: Vec<Option<usize>> = children
            .iter()
            .zip(borders)
            .map(|(c, border)| Some(text(c.window()?)? + border?))
            .collect();
        if sizes.contains(&Some(0)) {
            return;
        }
        for (child, size) in children.iter_mut().zip(sizes) {
            if let Some(size) = size {
                match direction {
                    Direction::Column => child.height = size,
                    Direction::Row => child.width = size,
                }
            }
        }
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
        status: StatusLines,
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
        let areas = self.areas(status);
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

    /// The edges of the area where its windows have no border, with `status`.
    fn area_ends(&self, status: StatusLines) -> Ends {
        Ends::area(status.at_bottom(self.len()))
    }

    /// The edges of `area`, the area's own edges, that the frame at `path` reaches.
    fn ends_at(&self, path: &[usize], area: Ends) -> Ends {
        let Some(frame) = self.frame(path) else {
            return Ends {
                right: false,
                bottom: false,
            };
        };
        let (x, y) = self.offset(path);
        Ends {
            right: area.right && x + frame.width >= self.root.width,
            bottom: area.bottom && y + frame.height >= self.root.height,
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

/// Sets a frame's extent along `direction`, resizing its children to fit; `ends` says where
/// its windows have no border.
fn set_extent(frame: &mut Frame, direction: Direction, extent: usize, ends: Ends) {
    let (w, h) = match direction {
        Direction::Column => (frame.width, extent),
        Direction::Row => (extent, frame.height),
    };
    frame.resize(w, h, ends);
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
/// the child after it, or before it if it is last. `ends` says where the windows of the
/// frame split along `direction` have no border.
fn resize_child(
    children: &mut [Frame],
    index: usize,
    direction: Direction,
    wanted: usize,
    (pw, ph): (usize, usize),
    ends: Ends,
) {
    let total = along(direction, pw, ph);
    let last = children.len().saturating_sub(1);
    let child_ends = |i| ends.child(direction, i, last);
    let mins: Vec<usize> = children
        .iter()
        .enumerate()
        .map(|(i, c)| c.min_extent(direction, child_ends(i)))
        .collect();
    let others_min: usize = mins
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != index)
        .map(|(_, m)| m)
        .sum();
    let Some(current) = children.get(index).map(|c| c.extent(direction)) else {
        return;
    };
    let own_min = mins.get(index).copied().unwrap_or(MIN_EXTENT);
    let wanted = wanted.clamp(own_min, total.saturating_sub(others_min).max(own_min));
    let mut sizes: Vec<usize> = children.iter().map(|c| c.extent(direction)).collect();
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
    for (i, (child, size)) in children.iter_mut().zip(sizes).enumerate() {
        set_extent(child, direction, size, child_ends(i));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn w(n: u32) -> WindowId {
        WindowId::new(n)
    }

    /// 'laststatus' 2 and Vim's default 'winheight' and 'winwidth'.
    const ALWAYS: SizeOptions = SizeOptions {
        status: StatusLines::Always,
        height: 1,
        width: 20,
    };

    fn split(direction: Direction) -> SplitRequest {
        SplitRequest {
            direction,
            after: false,
            size: None,
            equalize: true,
            sizes: ALWAYS,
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
        let removed = layout
            .remove(w(3), ClosePreference::default(), StatusLines::Always)
            .unwrap();
        assert_eq!(removed.next, w(2));
        assert_eq!(removed.direction, Direction::Row);
        assert_eq!(layout.describe(), "col(1, 2)");
        let removed = layout
            .remove(w(2), ClosePreference::default(), StatusLines::Always)
            .unwrap();
        assert_eq!(removed.next, w(1));
        assert_eq!(layout.describe(), "1");
        assert_eq!(heights(&layout), vec![22]);
        assert_eq!(
            layout.remove(w(1), ClosePreference::default(), StatusLines::Always),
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
        let removed = layout.remove(w(3), prefer, StatusLines::Always).unwrap();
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
        layout
            .remove(w(2), ClosePreference::default(), StatusLines::Always)
            .unwrap();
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
        layout.equalize(None, w(1), ALWAYS);
        assert_eq!(layout.windows(), vec![w(4), w(2), w(3), w(1)]);
        assert_eq!(heights(&layout), vec![7, 7, 6, 7]);
        assert_eq!(widths(&layout), vec![40, 39, 80, 80]);
        layout.equalize(None, w(2), ALWAYS);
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
        let removed = layout
            .remove(w(3), ClosePreference::default(), StatusLines::Always)
            .unwrap();
        assert_eq!(removed.siblings, vec![w(1)]);
        // A row of two that loses one becomes a window: it has no siblings left.
        let removed = layout
            .remove(w(4), ClosePreference::default(), StatusLines::Always)
            .unwrap();
        assert_eq!(removed.siblings, Vec::new());
        assert_eq!(layout.describe(), "col(1, 2)");
        // A frame left with one split takes over its windows.
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Row)).unwrap();
        layout.split(w(1), w(3), split(Direction::Column)).unwrap();
        assert_eq!(layout.describe(), "row(1, col(2, 3))");
        assert_eq!(layout.windows(), vec![w(2), w(3), w(1)]);
        let removed = layout
            .remove(w(2), ClosePreference::default(), StatusLines::Always)
            .unwrap();
        assert_eq!(removed.siblings, vec![w(3), w(1)]);
        assert_eq!(layout.describe(), "col(1, 2)");
    }

    #[test]
    fn set_size_takes_room_from_the_windows_after_then_before() {
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(1), w(3), split(Direction::Column)).unwrap();
        assert_eq!(layout.windows(), vec![w(2), w(3), w(1)]);
        layout
            .set_size(w(3), Direction::Column, 10, StatusLines::Always)
            .unwrap();
        assert_eq!(heights(&layout), vec![7, 10, 3]);
        layout
            .set_size(w(3), Direction::Column, 100, StatusLines::Always)
            .unwrap();
        assert_eq!(heights(&layout), vec![1, 18, 1]);
        layout
            .set_size(w(3), Direction::Column, 2, StatusLines::Always)
            .unwrap();
        assert_eq!(heights(&layout), vec![1, 2, 17]);
        layout
            .change_size(w(1), Direction::Column, -3, StatusLines::Always)
            .unwrap();
        assert_eq!(heights(&layout), vec![1, 5, 14]);
    }

    #[test]
    fn set_size_takes_any_number_and_counts_only_text_lines() {
        // Regression (review C-2): `:resize 18446744073709551615` overflowed.
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout
            .set_size(w(1), Direction::Column, usize::MAX, StatusLines::Always)
            .unwrap();
        assert_eq!(heights(&layout), vec![1, 20]);
        layout
            .set_size(w(1), Direction::Row, usize::MAX, StatusLines::Always)
            .unwrap();
        // Regression (review M-10): without a status line below it, the last window's
        // height was one line more than asked for.
        let text_of =
            |layout: &Layout, window, status| layout.area(window, status).map(|a| a.height);
        layout
            .set_size(w(1), Direction::Column, 5, StatusLines::Never)
            .unwrap();
        assert_eq!(text_of(&layout, w(1), StatusLines::Never), Some(5));
        layout
            .change_size(w(1), Direction::Column, 2, StatusLines::Never)
            .unwrap();
        assert_eq!(text_of(&layout, w(1), StatusLines::Never), Some(7));
        layout
            .set_size(w(1), Direction::Column, 5, StatusLines::Always)
            .unwrap();
        assert_eq!(text_of(&layout, w(1), StatusLines::Always), Some(5));
        // An area larger than a terminal can be is limited.
        let huge = Layout::new(w(1), usize::MAX, usize::MAX);
        assert_eq!((huge.width(), huge.height()), (MAX_EXTENT, MAX_EXTENT));
    }

    #[test]
    fn set_size_in_a_nested_frame_resizes_the_frame_that_splits_that_way() {
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(2), w(3), split(Direction::Row)).unwrap();
        // col(row(3, 2), 1): the height of 3 is the height of the row.
        layout
            .set_size(w(3), Direction::Column, 15, StatusLines::Always)
            .unwrap();
        assert_eq!(heights(&layout), vec![15, 15, 6]);
    }

    #[test]
    fn exchange_and_rotate_follow_vim() {
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(2), w(3), split(Direction::Column)).unwrap();
        assert_eq!(layout.windows(), vec![w(3), w(2), w(1)]);
        let always = StatusLines::Always;
        assert_eq!(layout.exchange(w(3), None, always), Some(w(2)));
        assert_eq!(layout.windows(), vec![w(2), w(3), w(1)]);
        assert_eq!(layout.exchange(w(1), None, always), Some(w(3)));
        assert_eq!(layout.windows(), vec![w(2), w(1), w(3)]);
        assert_eq!(layout.exchange(w(2), Some(3), always), Some(w(3)));
        assert_eq!(layout.windows(), vec![w(3), w(1), w(2)]);
        layout.rotate(w(1), true, 1, always).unwrap();
        assert_eq!(layout.windows(), vec![w(2), w(3), w(1)]);
        layout.rotate(w(1), false, 2, always).unwrap();
        assert_eq!(layout.windows(), vec![w(1), w(2), w(3)]);
        layout.split(w(2), w(4), split(Direction::Row)).unwrap();
        assert_eq!(
            layout.rotate(w(1), true, 1, always),
            Err(LayoutError::CannotRotate)
        );
        // The next frame splits further: nothing is exchanged.
        assert_eq!(layout.exchange(w(1), None, always), None);
    }

    #[test]
    fn exchanged_and_rotated_windows_keep_their_sizes() {
        // Finding M-10: the window moved from the right edge kept the width of its frame,
        // which then held a separator, so a window one column wide was left with none. The
        // sizes are those Vim 9.1 gives with 'columns' 80 and 'lines' 24.
        let always = StatusLines::Always;
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Row)).unwrap();
        layout.split(w(2), w(3), split(Direction::Row)).unwrap();
        // row(3, 2, 1) as a, b, c.
        layout.set_size(w(3), Direction::Row, 26, always).unwrap();
        layout.set_size(w(1), Direction::Row, 1, always).unwrap();
        assert_eq!(widths(&layout), vec![26, 51, 1]);
        layout.rotate(w(3), true, 1, always).unwrap();
        assert_eq!(layout.windows(), vec![w(1), w(3), w(2)]);
        assert_eq!(widths(&layout), vec![1, 26, 51]);
        layout.rotate(w(3), false, 1, always).unwrap();
        assert_eq!(widths(&layout), vec![26, 51, 1]);
        assert_eq!(layout.exchange(w(1), None, always), Some(w(2)));
        assert_eq!(layout.windows(), vec![w(3), w(1), w(2)]);
        assert_eq!(widths(&layout), vec![26, 1, 51]);
        assert_eq!(layout.exchange(w(3), None, always), Some(w(1)));
        assert_eq!(widths(&layout), vec![1, 26, 51]);
        assert!(layout.is_valid());

        // The bottom window has no status line with 'laststatus' 0: it takes one when it
        // moves up, and the window that comes to the bottom gives its own up.
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(2), w(3), split(Direction::Column)).unwrap();
        layout.set_size(w(3), Direction::Column, 7, always).unwrap();
        layout.set_size(w(1), Direction::Column, 1, always).unwrap();
        assert_eq!(heights(&layout), vec![7, 12, 1]);
        layout.rotate(w(3), true, 1, always).unwrap();
        assert_eq!(heights(&layout), vec![1, 7, 12]);
        let never = StatusLines::Never;
        let text_heights = |layout: &Layout| -> Vec<usize> {
            layout.areas(never).iter().map(|a| a.height).collect()
        };
        assert_eq!(text_heights(&layout), vec![1, 7, 13]);
        layout.rotate(w(3), true, 1, never).unwrap();
        assert_eq!(layout.windows(), vec![w(2), w(1), w(3)]);
        assert_eq!(text_heights(&layout), vec![13, 1, 7]);
        assert_eq!(layout.exchange(w(3), None, never), Some(w(1)));
        assert_eq!(text_heights(&layout), vec![13, 7, 1]);
        assert!(layout.is_valid());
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
            .split_edge(w(3), Direction::Column, true, None, StatusLines::Always)
            .unwrap();
        assert_eq!(layout.describe(), "col(row(1, 2), 3)");
        layout
            .split_edge(w(4), Direction::Row, false, None, StatusLines::Always)
            .unwrap();
        assert_eq!(layout.describe(), "row(1, col(row(2, 3), 4))");
        assert!(layout.is_valid());
    }

    #[test]
    fn a_fixed_width_window_keeps_its_width_when_windows_are_made_equal() {
        // Vim 9.1 in 80x24: `:topleft vertical 30split`, `:setlocal winfixwidth`,
        // `<C-w>l:vsplit` gives widths [30, 24, 24], and `<C-w>=` keeps them.
        let mut layout = Layout::new(w(1), 80, 23);
        layout
            .split_edge(w(2), Direction::Row, false, Some(30), StatusLines::Always)
            .unwrap();
        assert_eq!(widths(&layout), vec![30, 49]);
        layout.set_fixed_width(w(2), true);
        assert!(layout.has_fixed_width(w(2)));
        layout.split(w(1), w(3), split(Direction::Row)).unwrap();
        assert_eq!(widths(&layout), vec![30, 24, 24]);
        layout.equalize(None, w(3), ALWAYS);
        assert_eq!(widths(&layout), vec![30, 24, 24]);
        // Without it, the window is made the same size as the others.
        layout.set_fixed_width(w(2), false);
        layout.equalize(None, w(3), ALWAYS);
        assert_eq!(widths(&layout), vec![26, 26, 26]);
        // A closed window is forgotten.
        layout.set_fixed_width(w(2), true);
        let prefer = ClosePreference::default();
        layout.remove(w(2), prefer, StatusLines::Always).unwrap();
        assert!(!layout.has_fixed_width(w(2)));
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

    fn heights_with(layout: &Layout, status: StatusLines) -> Vec<usize> {
        layout.areas(status).iter().map(|a| a.height).collect()
    }

    fn sizes(status: StatusLines, height: usize, width: usize) -> SizeOptions {
        SizeOptions {
            status,
            height,
            width,
        }
    }

    #[test]
    fn a_bottom_window_without_a_status_line_can_be_one_line_high() {
        // Vim 9.1 in 80x24: `:set ls=0`, `:sp`, `<C-w>j:resize 1` gives heights [21, 1];
        // `:set ls=2` takes the status line's row from the window above, [20, 1]; and
        // `:set ls=0` gives the row back to the bottom window, [20, 2].
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout
            .set_size(w(1), Direction::Column, 1, StatusLines::Never)
            .unwrap();
        assert_eq!(heights_with(&layout, StatusLines::Never), vec![21, 1]);
        // With status lines, the window would have no text: its frame is one line.
        assert_eq!(heights_with(&layout, StatusLines::Always), vec![21, 0]);
        layout.fit_status_lines(StatusLines::Always).unwrap();
        assert_eq!(heights_with(&layout, StatusLines::Always), vec![20, 1]);
        assert_eq!(heights_with(&layout, StatusLines::Never), vec![20, 2]);
        // With a status line at the bottom, the window keeps it.
        layout
            .set_size(w(1), Direction::Column, 1, StatusLines::Always)
            .unwrap();
        assert_eq!(heights_with(&layout, StatusLines::Always), vec![20, 1]);
    }

    #[test]
    fn fitting_status_lines_changes_nothing_when_every_window_has_text() {
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        let before = layout.clone();
        layout.fit_status_lines(StatusLines::Always).unwrap();
        layout.fit_status_lines(StatusLines::Never).unwrap();
        assert_eq!(layout, before);
    }

    #[test]
    fn a_row_at_the_bottom_takes_one_line_for_all_its_windows() {
        // Vim 9.1 gives [21, 1, 1] with 'laststatus' 0, as here, but then takes a line from
        // the top window for each window of the row, [19, 1, 1], leaving a screen line
        // unused. One line is all the row needs.
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(1), w(3), split(Direction::Row)).unwrap();
        layout
            .set_size(w(1), Direction::Column, 1, StatusLines::Never)
            .unwrap();
        assert_eq!(layout.describe(), "col(1, row(2, 3))");
        assert_eq!(heights_with(&layout, StatusLines::Never), vec![21, 1, 1]);
        layout.fit_status_lines(StatusLines::Always).unwrap();
        assert_eq!(heights_with(&layout, StatusLines::Always), vec![20, 1, 1]);
        assert!(layout.is_valid());
    }

    #[test]
    fn the_line_comes_from_the_nearest_window_above_with_one_to_spare() {
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(2), w(3), split(Direction::Column)).unwrap();
        // The top window as high as it can be leaves one line to each of the others.
        layout
            .set_size(w(3), Direction::Column, 999, StatusLines::Never)
            .unwrap();
        assert_eq!(heights_with(&layout, StatusLines::Never), vec![19, 1, 1]);
        layout.fit_status_lines(StatusLines::Always).unwrap();
        assert_eq!(heights_with(&layout, StatusLines::Always), vec![18, 1, 1]);
    }

    #[test]
    fn fitting_status_lines_fails_without_a_line_to_spare() {
        let mut layout = Layout::new(w(1), 80, 3);
        let request = SplitRequest {
            sizes: sizes(StatusLines::Never, 1, 20),
            ..split(Direction::Column)
        };
        layout.split(w(1), w(2), request).unwrap();
        assert_eq!(heights_with(&layout, StatusLines::Never), vec![1, 1]);
        let before = layout.clone();
        assert_eq!(
            layout.fit_status_lines(StatusLines::Always),
            Err(LayoutError::NoRoom)
        );
        assert_eq!(layout, before);
    }

    #[test]
    fn a_split_without_a_status_line_at_the_bottom_halves_all_its_lines() {
        // Vim 9.1 with 'laststatus' 0: `:sp` gives [12, 11] in 80x25 and [11, 11] in 80x24,
        // and with 'splitbelow' [11, 11] in 80x24.
        let never = SplitRequest {
            sizes: sizes(StatusLines::Never, 1, 20),
            ..split(Direction::Column)
        };
        let mut layout = Layout::new(w(1), 80, 24);
        layout.split(w(1), w(2), never).unwrap();
        assert_eq!(heights_with(&layout, StatusLines::Never), vec![12, 11]);
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), never).unwrap();
        assert_eq!(heights_with(&layout, StatusLines::Never), vec![11, 11]);
        let mut layout = Layout::new(w(1), 80, 23);
        let below = SplitRequest {
            after: true,
            ..never
        };
        layout.split(w(1), w(2), below).unwrap();
        assert_eq!(heights_with(&layout, StatusLines::Never), vec![11, 11]);
    }

    #[test]
    fn equalize_leaves_the_current_window_winheight_and_winwidth() {
        // Vim 9.1: in 80x25 with 'laststatus' 0 and 'winheight' 999, `CTRL-W =` in the top
        // of three windows gives [20, 1, 1]; in 80x24 with 'laststatus' 2 and 'winwidth' 30,
        // in the last of three windows side by side, widths [24, 24, 30].
        let mut layout = Layout::new(w(1), 80, 24);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.split(w(2), w(3), split(Direction::Column)).unwrap();
        layout.equalize(None, w(3), sizes(StatusLines::Never, 999, 20));
        assert_eq!(heights_with(&layout, StatusLines::Never), vec![20, 1, 1]);
        layout.equalize(None, w(3), sizes(StatusLines::Never, 1, 20));
        assert_eq!(heights_with(&layout, StatusLines::Never), vec![8, 7, 7]);

        let mut layout = Layout::new(w(1), 80, 22);
        layout.split(w(1), w(2), split(Direction::Row)).unwrap();
        layout.split(w(2), w(3), split(Direction::Row)).unwrap();
        layout.equalize(None, w(1), sizes(StatusLines::Always, 1, 30));
        assert_eq!(widths(&layout), vec![24, 24, 30]);
    }

    #[test]
    fn resizing_the_area_keeps_the_proportions() {
        let mut layout = Layout::new(w(1), 80, 23);
        layout.split(w(1), w(2), split(Direction::Column)).unwrap();
        layout.resize(40, 47, StatusLines::Always);
        assert_eq!(heights(&layout), vec![23, 22]);
        assert_eq!(widths(&layout), vec![40, 40]);
        layout.resize(10, 3, StatusLines::Always);
        assert!(layout.is_valid());
    }

    #[derive(Debug, Clone)]
    enum Op {
        Split(usize, bool, bool, Option<usize>, SizeOptions),
        Edge(bool, bool, StatusLines),
        Close(usize, bool, StatusLines),
        Resize(usize, usize, StatusLines),
        SetSize(usize, bool, usize, StatusLines),
        Equalize(usize, SizeOptions),
        Exchange(usize, StatusLines),
        Rotate(usize, bool, StatusLines),
        FitStatusLines(StatusLines),
    }

    /// The size of the text of each window, sorted by window.
    fn text_sizes(layout: &Layout, status: StatusLines) -> Vec<(WindowId, usize, usize)> {
        let mut sizes: Vec<_> = layout
            .areas(status)
            .iter()
            .map(|a| (a.window, a.width, a.height))
            .collect();
        sizes.sort_unstable_by_key(|s| s.0);
        sizes
    }

    /// Every window kept the size of its text, unless one had no text, where windows keep
    /// the size of their places instead.
    fn kept_sizes(before: &[(WindowId, usize, usize)], after: &[(WindowId, usize, usize)]) -> bool {
        before == after
            || before
                .iter()
                .any(|&(_, width, height)| width == 0 || height == 0)
    }

    fn status_lines() -> impl Strategy<Value = StatusLines> {
        prop_oneof![
            Just(StatusLines::Never),
            Just(StatusLines::Multiple),
            Just(StatusLines::Always)
        ]
    }

    fn size_options() -> impl Strategy<Value = SizeOptions> {
        (
            status_lines(),
            prop_oneof![1..30usize, Just(999), Just(usize::MAX)],
            prop_oneof![1..90usize, Just(999), Just(usize::MAX)],
        )
            .prop_map(|(status, height, width)| SizeOptions {
                status,
                height,
                width,
            })
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            (
                0..8usize,
                any::<bool>(),
                any::<bool>(),
                proptest::option::of(0..30usize),
                size_options(),
            )
                .prop_map(|(i, v, a, s, sizes)| Op::Split(i, v, a, s, sizes)),
            (any::<bool>(), any::<bool>(), status_lines()).prop_map(|(v, e, s)| Op::Edge(v, e, s)),
            (0..8usize, any::<bool>(), status_lines()).prop_map(|(i, p, s)| Op::Close(i, p, s)),
            (1..200usize, 1..80usize, status_lines()).prop_map(|(w, h, s)| Op::Resize(w, h, s)),
            (
                0..8usize,
                any::<bool>(),
                prop_oneof![0..60usize, Just(usize::MAX), any::<usize>()],
                status_lines(),
            )
                .prop_map(|(i, v, s, status)| Op::SetSize(i, v, s, status)),
            (0..8usize, size_options()).prop_map(|(i, sizes)| Op::Equalize(i, sizes)),
            (0..8usize, status_lines()).prop_map(|(i, s)| Op::Exchange(i, s)),
            (0..8usize, any::<bool>(), status_lines()).prop_map(|(i, d, s)| Op::Rotate(i, d, s)),
            status_lines().prop_map(Op::FitStatusLines),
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
                    Op::Split(i, vertical, after, size, sizes) => {
                        let target = pick(i, &alive);
                        let direction = if vertical { Direction::Row } else { Direction::Column };
                        let request =
                            SplitRequest { direction, after, size, equalize: true, sizes };
                        if layout.split(target, w(next), request).is_ok() {
                            alive.push(w(next));
                        }
                        next += 1;
                    }
                    Op::Edge(vertical, at_end, status) => {
                        let direction = if vertical { Direction::Row } else { Direction::Column };
                        if layout.split_edge(w(next), direction, at_end, None, status).is_ok() {
                            alive.push(w(next));
                        }
                        next += 1;
                    }
                    Op::Close(i, prefer, status) => {
                        let target = pick(i, &alive);
                        let preference = ClosePreference { below: prefer, right: prefer };
                        if let Ok(removed) = layout.remove(target, preference, status) {
                            alive.retain(|&x| x != target);
                            prop_assert!(alive.contains(&removed.next));
                        } else {
                            prop_assert_eq!(alive.len(), 1);
                        }
                    }
                    Op::Resize(width, height, status) => layout.resize(width, height, status),
                    Op::SetSize(i, vertical, size, status) => {
                        let direction = if vertical { Direction::Row } else { Direction::Column };
                        layout.set_size(pick(i, &alive), direction, size, status).unwrap();
                    }
                    Op::Equalize(i, sizes) => layout.equalize(None, pick(i, &alive), sizes),
                    Op::Exchange(i, status) => {
                        let before = text_sizes(&layout, status);
                        let _ = layout.exchange(pick(i, &alive), None, status);
                        prop_assert!(kept_sizes(&before, &text_sizes(&layout, status)));
                    }
                    Op::Rotate(i, down, status) => {
                        let before = text_sizes(&layout, status);
                        let _ = layout.rotate(pick(i, &alive), down, 1, status);
                        prop_assert!(kept_sizes(&before, &text_sizes(&layout, status)));
                    }
                    Op::FitStatusLines(status) => {
                        let before = layout.clone();
                        let fitted = layout.fit_status_lines(status);
                        // Windows left without text by their status line; a screen too small
                        // for the windows leaves others without text too.
                        let bare = |layout: &Layout| {
                            layout
                                .areas(status)
                                .iter()
                                .filter(|a| a.status_line && a.height == 0)
                                .count()
                        };
                        // Fitting takes a line only for a window that has none, and leaves
                        // none without one if it succeeds.
                        if fitted.is_ok() {
                            prop_assert_eq!(bare(&layout), 0);
                        }
                        let had_bare = bare(&before) > 0;
                        if !had_bare {
                            prop_assert_eq!(&layout, &before);
                        }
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
