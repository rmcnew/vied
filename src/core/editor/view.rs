//! Scrolling and the motions that depend on the window (`:help scrolling`, `:help H`,
//! `:help gj`).

use crate::core::diff::DiffView;
use crate::core::edit::{Count, Scroll};
use crate::core::options::{OptionId, OptionValue};
use crate::core::text::{
    ByteCol, CellContent, DisplayCol, LineIdx, Position, Text, byte_col_at, cell_at,
    display_col_of, line_width, wrapped_rows,
};

use super::Editor;

impl Editor {
    pub(super) fn geometry(&self) -> Option<Geometry<'_>> {
        let buffer = self.current_buffer()?;
        let context = self.option_context();
        let tabstop = self.tabstop();
        let wrap = self.options.flag(OptionId::Wrap, context);
        let scrolloff =
            usize::try_from(self.options.number(OptionId::ScrollOff, context)).unwrap_or(0);
        let sidescrolloff =
            usize::try_from(self.options.number(OptionId::SideScrollOff, context)).unwrap_or(0);
        let height = self.window.height();
        let width = self.window.width();
        Some(Geometry {
            text: buffer.text(),
            tabstop,
            wrap,
            width,
            height,
            scrolloff: scrolloff.min(height.saturating_sub(1) / 2),
            sidescrolloff: sidescrolloff.min(width.saturating_sub(1) / 2),
            diff: self.diff_view(&self.window),
        })
    }

    /// Runs a scroll command. Returns `false` if it could not scroll (Vim beeps).
    pub(super) fn scroll(&mut self, scroll: Scroll, count: Option<Count>) -> bool {
        match scroll {
            Scroll::CursorTop { first_non_blank } => {
                self.scroll_cursor_to(count, first_non_blank, Placement::Top)
            }
            Scroll::CursorMiddle { first_non_blank } => {
                self.scroll_cursor_to(count, first_non_blank, Placement::Middle)
            }
            Scroll::CursorBottom { first_non_blank } => {
                self.scroll_cursor_to(count, first_non_blank, Placement::Bottom)
            }
            Scroll::ColumnsLeft
            | Scroll::ColumnsRight
            | Scroll::CursorStart
            | Scroll::CursorEnd => self.scroll_sideways(scroll, count),
            Scroll::LinesDown
            | Scroll::LinesUp
            | Scroll::HalfPageDown
            | Scroll::HalfPageUp
            | Scroll::PageDown
            | Scroll::PageUp => self.scroll_vertically(scroll, count),
        }
    }

    fn scroll_vertically(&mut self, scroll: Scroll, count: Option<Count>) -> bool {
        if matches!(scroll, Scroll::HalfPageDown | Scroll::HalfPageUp)
            && let Some(count) = count
        {
            // A count given to CTRL-D or CTRL-U sets 'scroll' (`:help CTRL-D`).
            let value = OptionValue::Number(i64::try_from(count.get()).unwrap_or(i64::MAX));
            let _ = self.window.options_mut().set(OptionId::Scroll, value);
        }
        let half_page = self.half_page();
        let sol = self.startofline();
        let Some(geometry) = self.geometry() else {
            return false;
        };
        let last = geometry.last();
        let top = self.window.top_line().get();
        let line = self.window.cursor().line.get();
        let n = count.map_or(1, Count::get);
        // Each command computes the new top line and where the cursor would go; the cursor is
        // then kept within the window and its 'scrolloff' margins, as Vim's cursor_correct()
        // does, so scrolling moves the cursor rather than the window moving back.
        if geometry.diff.is_some() && matches!(scroll, Scroll::LinesDown | Scroll::LinesUp) {
            let (new_top, fill) =
                geometry.scroll_rows(top, self.window.top_fill(), n, scroll == Scroll::LinesDown);
            let target = geometry.clamp_cursor(new_top, line);
            self.window.set_top_line(LineIdx::new(new_top));
            self.window.set_top_fill(fill);
            self.put_cursor_on_line(LineIdx::new(target), false);
            self.scroll_to_cursor();
            return true;
        }
        let (new_top, target, to_first_non_blank) = match scroll {
            Scroll::LinesDown => (top.saturating_add(n).min(last), line, false),
            Scroll::LinesUp => (top.saturating_sub(n), line, false),
            Scroll::HalfPageDown => {
                if line >= last {
                    return false;
                }
                let max_top = geometry.max_full_top().max(top);
                let new_top = top.saturating_add(half_page).min(max_top);
                (new_top, line.saturating_add(half_page).min(last), sol)
            }
            Scroll::HalfPageUp => {
                if line == 0 {
                    return false;
                }
                (
                    top.saturating_sub(half_page),
                    line.saturating_sub(half_page),
                    sol,
                )
            }
            Scroll::PageDown => {
                if top >= last {
                    return false;
                }
                let mut new_top = top;
                for _ in 0..n {
                    if new_top >= last {
                        break;
                    }
                    // Two lines of context: the second-to-last line shown becomes the top.
                    let bottom = geometry.bottom_line(new_top);
                    new_top = bottom.saturating_sub(1).max(new_top + 1).min(last);
                }
                (new_top, line, sol)
            }
            Scroll::PageUp => {
                if top == 0 {
                    return false;
                }
                let mut new_top = top;
                for _ in 0..n {
                    if new_top == 0 {
                        break;
                    }
                    // The line below the old top becomes the bottom line.
                    new_top = geometry
                        .top_for_bottom((new_top + 1).min(last))
                        .min(new_top - 1);
                }
                (new_top, line, sol)
            }
            _ => return false,
        };
        let target = geometry.clamp_cursor(new_top, target);
        self.window.set_top_line(LineIdx::new(new_top));
        self.put_cursor_on_line(LineIdx::new(target), to_first_non_blank);
        self.scroll_to_cursor();
        true
    }

    /// `zt`, `zz`, `zb` and their first-non-blank forms; a count first moves the cursor to
    /// that line (`:help zt`).
    fn scroll_cursor_to(
        &mut self,
        count: Option<Count>,
        first_non_blank: bool,
        placement: Placement,
    ) -> bool {
        if let Some(count) = count {
            let last = self.text().map_or(0, |t| t.last_line().get());
            let line = (count.get() - 1).min(last);
            self.put_cursor_on_line(LineIdx::new(line), first_non_blank);
        } else if first_non_blank {
            let line = self.window.cursor().line;
            self.put_cursor_on_line(line, true);
        }
        let Some(geometry) = self.geometry() else {
            return false;
        };
        let line = self.window.cursor().line.get();
        let so = geometry.scrolloff;
        let top = match placement {
            Placement::Top => line.saturating_sub(so),
            Placement::Bottom => geometry.top_for_bottom((line + so).min(geometry.last())),
            Placement::Middle => {
                // Put as many rows above the cursor line as below it.
                let rows = geometry.line_rows(line);
                let above = geometry.height.saturating_sub(rows) / 2;
                let mut top = line;
                let mut used = 0;
                while top > 0 {
                    let more = geometry.line_rows(top - 1);
                    if used + more > above {
                        break;
                    }
                    used += more;
                    top -= 1;
                }
                top
            }
        };
        self.window.set_top_line(LineIdx::new(top));
        self.scroll_to_cursor();
        true
    }

    /// `zh`, `zl`, `zs`, and `ze`, which only scroll when lines do not wrap. The cursor
    /// moves to the nearest character that stays in view.
    fn scroll_sideways(&mut self, scroll: Scroll, count: Option<Count>) -> bool {
        let n = count.map_or(1, Count::get);
        let cursor = self.window.cursor();
        let left = self.window.left_col().get();
        let Some(geometry) = self.geometry() else {
            return false;
        };
        if geometry.wrap {
            return true;
        }
        let tabstop = geometry.tabstop;
        let Some(slice) = geometry.text.line(cursor.line) else {
            return false;
        };
        let start = display_col_of(slice, cursor.col, tabstop).get();
        let end = cell_at(slice, cursor.col, tabstop).map_or(start + 1, |c| c.col.get() + c.width);
        let siso = geometry.sidescrolloff;
        let width = geometry.width.max(1);
        let new_left = match scroll {
            Scroll::ColumnsRight => left.saturating_add(n),
            Scroll::ColumnsLeft => left.saturating_sub(n),
            Scroll::CursorStart => start.saturating_sub(siso),
            Scroll::CursorEnd => (end + siso).saturating_sub(width),
            _ => left,
        };
        let lo = new_left + if new_left > 0 { siso } else { 0 };
        let hi = (new_left + width).saturating_sub(1 + siso).max(lo);
        let want = start.clamp(lo, hi);
        let mut moved = None;
        if want != start {
            let mut col = byte_col_at(slice, DisplayCol::new(want), tabstop);
            // The character covering `lo` may start left of it; take the next one.
            if display_col_of(slice, col, tabstop).get() < lo
                && let Some(next) = crate::core::text::next_grapheme_boundary(slice, col.get())
                && next < slice.len_bytes()
            {
                col = ByteCol::new(next);
            }
            moved = Some(Position::new(cursor.line, col));
        }
        self.window.set_left_col(DisplayCol::new(new_left));
        if let Some(pos) = moved {
            self.window.set_cursor(pos, DisplayCol::new(want));
        }
        self.redraw = true;
        true
    }

    fn half_page(&self) -> usize {
        let scroll = self.options.number(OptionId::Scroll, self.option_context());
        match usize::try_from(scroll) {
            Ok(0) | Err(_) => (self.window.height() / 2).max(1),
            Ok(n) => n,
        }
    }

    /// Adjusts the scroll position so that the cursor is visible, with `scrolloff` lines of
    /// context above and below and `sidescrolloff` columns beside it.
    pub(super) fn scroll_to_cursor(&mut self) {
        self.open_region_at_cursor();
        let Some(geometry) = self.geometry() else {
            return;
        };
        let cursor = self.window.cursor();
        let line = cursor.line.get();
        let so = geometry.scrolloff;
        let last = geometry.last();
        let old_top = geometry.shown_line(self.window.top_line().get().min(last));
        let mut top = old_top;
        // Vim's update_topline(): a cursor far outside the window goes to its middle; one
        // near it scrolls the window just enough.
        let bottom = geometry.bottom_line(top);
        let far = if top > 0 && line < top + so {
            let halfheight = (geometry.height / 2).saturating_sub(1).max(2);
            top + so - line >= halfheight
        } else if bottom < last && line + so > bottom {
            line + so - bottom > geometry.height + 1
        } else {
            false
        };
        if far {
            top = geometry.halfway_top(line);
        } else if line < top + so {
            top = geometry.shown_line(line.saturating_sub(so));
        }
        // Every line takes at least one row, so a top line more than a window's height above
        // the cursor can never work; starting there bounds the work below to one window.
        // Collapsed lines take none, but a cursor far below goes to the middle above.
        if !geometry.has_collapsed() {
            top = top.max((line + 1).saturating_sub(geometry.height));
        }
        // The filler rows above the top line that are scrolled off do not count.
        let hidden_fill = if top == old_top {
            geometry
                .fill_above(top)
                .saturating_sub(self.window.top_fill())
        } else {
            0
        };
        // The cursor line and `scrolloff` lines below it must fit, counting wrapped rows.
        let need = (line + so).min(last);
        let mut rows: usize = geometry
            .rows_from(top)
            .take(need + 1 - top.min(need + 1))
            .sum::<usize>()
            .saturating_sub(hidden_fill);
        let mut moved = false;
        while top < line && rows > geometry.height {
            let first = geometry.line_rows(top);
            rows -= if moved {
                first
            } else {
                first - hidden_fill.min(first)
            };
            top += 1;
            moved = true;
        }
        let insert = self.mode.is_insert();
        let left = geometry.left_col_for(cursor, self.window.left_col(), insert);
        let fill = geometry.fill_above(top);
        // A new top line shows all the filler rows above it.
        let mut top_fill = if top == self.window.top_line().get() {
            self.window.top_fill().min(fill)
        } else {
            fill
        };
        if top == line {
            // The cursor line, and the 'scrolloff' lines below it where they fit, must show:
            // the filler rows above it give way (Vim's check_topfill(); review M6 H-4).
            let below: usize = geometry
                .rows_from(line)
                .take(need + 1 - line.min(need + 1))
                .sum::<usize>()
                .saturating_sub(geometry.fill_above(line));
            top_fill = top_fill.min(geometry.height.saturating_sub(below));
        }
        self.window.set_top_fill(top_fill);
        self.window.set_top_line(LineIdx::new(top));
        self.window.set_left_col(left);
    }

    /// The line `H`, `M`, or `L` moves to (`:help H`). With an operator the 'scrolloff'
    /// margin does not apply.
    pub(super) fn screen_line(
        &self,
        which: ScreenLine,
        count: Option<Count>,
        operator: bool,
    ) -> Option<LineIdx> {
        let geometry = self.geometry()?;
        let top = self.window.top_line().get();
        let bottom = geometry.bottom_line(top);
        let last = geometry.last();
        let so = if operator { 0 } else { geometry.scrolloff };
        let n = count.map_or(1, Count::get) - 1;
        let line = match which {
            ScreenLine::Top => {
                let line = top.saturating_add(n).min(bottom);
                let min = if top == 0 { 0 } else { top + so };
                line.max(min.min(bottom))
            }
            ScreenLine::Bottom => {
                let line = bottom.saturating_sub(n).max(top);
                let max = if bottom >= last {
                    last
                } else {
                    bottom.saturating_sub(so)
                };
                line.min(max.max(top))
            }
            ScreenLine::Middle => {
                // Half the rows in use, counting only lines shown (Vim's nv_scroll()).
                let used_rows: usize = (top..=bottom).map(|l| geometry.line_rows(l)).sum();
                let half = used_rows.min(geometry.height).div_ceil(2);
                let mut used = 0;
                let mut n = 0;
                while top + n < last {
                    used += geometry.line_rows(top + n);
                    if used >= half {
                        break;
                    }
                    n += 1;
                }
                top + n
            }
        };
        Some(LineIdx::new(line.min(last)))
    }

    /// `gj` and `gk`: move by screen rows within wrapped lines (`:help gj`). Without
    /// wrapping they move by lines.
    pub(super) fn screen_row_motion(&self, down: bool, count: Option<Count>) -> Option<Position> {
        let geometry = self.geometry()?;
        let tabstop = geometry.tabstop;
        let cursor = self.window.cursor();
        let width = geometry.width.max(1);
        let text = geometry.text;
        let mut line = cursor.line.get();
        let slice = text.line(cursor.line)?;
        let col = display_col_of(slice, cursor.col, tabstop).get();
        let want = self.window.curswant().get();
        let wrap = geometry.wrap;
        let mut row = if wrap { col / width } else { 0 };
        let want_in_row = if wrap {
            want.min(usize::MAX - 1) % width
        } else {
            want
        };
        let rows_of = |l: usize| -> usize {
            if wrap {
                text.line(LineIdx::new(l))
                    .map_or(1, |s| line_width(s, tabstop).max(1).div_ceil(width))
            } else {
                1
            }
        };
        for _ in 0..count.map_or(1, Count::get) {
            if down {
                if row + 1 < rows_of(line) {
                    row += 1;
                } else if line < geometry.last() {
                    line += 1;
                    row = 0;
                } else {
                    return None;
                }
            } else if row > 0 {
                row -= 1;
            } else if line > 0 {
                line -= 1;
                row = rows_of(line) - 1;
            } else {
                return None;
            }
        }
        let slice = text.line(LineIdx::new(line))?;
        let target = if wrap {
            row * width + want_in_row
        } else {
            want
        };
        let mut col = byte_col_at(slice, DisplayCol::new(target), tabstop);
        // Stay within the screen row: a target past the row's text takes its last character.
        if wrap && display_col_of(slice, col, tabstop).get() / width > row {
            col = byte_col_at(
                slice,
                DisplayCol::new((row * width).saturating_sub(1)),
                tabstop,
            );
        }
        Some(Position::new(LineIdx::new(line), col))
    }
}

/// Where `zt`, `zz`, and `zb` put the cursor line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placement {
    Top,
    Middle,
    Bottom,
}

/// The window line `H`, `M`, or `L` moves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScreenLine {
    Top,
    Middle,
    Bottom,
}

/// The measurements that scrolling needs, for the window's buffer and options.
#[derive(Debug, Clone)]
pub(super) struct Geometry<'a> {
    pub(super) text: &'a Text,
    pub(super) tabstop: usize,
    pub(super) wrap: bool,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) scrolloff: usize,
    pub(super) sidescrolloff: usize,
    /// In diff mode, the filler lines and collapsed regions, which take rows of their own.
    pub(super) diff: Option<DiffView<'a>>,
}

impl Geometry<'_> {
    pub(super) fn last(&self) -> usize {
        self.text.last_line().get()
    }

    /// Diff mode's filler rows above `line` (none if it is collapsed).
    pub(super) fn fill_above(&self, line: usize) -> usize {
        match &self.diff {
            Some(view) if !view.closed_region(line).is_some_and(|r| r.start != line) => {
                view.filler_above(line)
            }
            _ => 0,
        }
    }

    /// Whether diff mode collapsed some lines.
    fn has_collapsed(&self) -> bool {
        self.diff.as_ref().is_some_and(DiffView::has_closed)
    }

    /// The line that shows `line`: the first line of the collapsed region holding it, or
    /// `line` itself.
    pub(super) fn shown_line(&self, line: usize) -> usize {
        self.diff
            .as_ref()
            .and_then(|view| view.closed_region(line))
            .map_or(line, |r| r.start)
    }

    /// Screen rows that `line` occupies, counting at most one more than the window height:
    /// every caller only compares row counts with the height, and the cap keeps a very long
    /// line from being laid out in full on every keystroke. In diff mode they include the
    /// filler rows above it; a collapsed region takes one row, on its first line.
    pub(super) fn line_rows(&self, line: usize) -> usize {
        match self.text.line(LineIdx::new(line)) {
            Some(slice) => self.rows_of(line, slice),
            None => 1,
        }
    }

    fn rows_of(&self, line: usize, slice: ropey::RopeSlice<'_>) -> usize {
        let fill = match &self.diff {
            None => 0,
            Some(view) => match view.closed_region(line) {
                Some(region) if region.start != line => return 0,
                Some(_) => return 1 + view.filler_above(line),
                None => view.filler_above(line),
            },
        };
        if !self.wrap {
            return 1 + fill;
        }
        let max_rows = self.height.saturating_add(1);
        wrapped_rows(slice, self.tabstop, self.width, max_rows) + fill
    }

    /// The screen rows of the lines from `top` on, as [`Geometry::line_rows`] counts them.
    pub(super) fn rows_from(&self, top: usize) -> impl Iterator<Item = usize> + '_ {
        self.text
            .lines_from(LineIdx::new(top))
            .enumerate()
            .map(move |(i, slice)| self.rows_of(top + i, slice))
    }

    /// The top line and filler rows above it after scrolling `n` rows down the text
    /// (`CTRL-E`, `down`) or up (`CTRL-Y`) in diff mode, where each filler row scrolls
    /// separately (Vim's `scrollup()` and `scrolldown()` with 'diff').
    fn scroll_rows(&self, top: usize, fill: usize, n: usize, down: bool) -> (usize, usize) {
        let last = self.last();
        let (mut top, mut fill) = (self.shown_line(top), fill.min(self.fill_above(top)));
        for _ in 0..n {
            if down {
                if fill > 0 {
                    fill -= 1;
                } else {
                    let next = self
                        .diff
                        .as_ref()
                        .and_then(|view| view.closed_region(top))
                        .map_or(top + 1, |r| r.end);
                    if next > last {
                        break;
                    }
                    top = next;
                    fill = self.fill_above(top);
                }
            } else if fill < self.fill_above(top) {
                fill += 1;
            } else if top > 0 {
                top = self.shown_line(top - 1);
                fill = 0;
            } else {
                break;
            }
        }
        (top, fill)
    }

    /// The last line that fits entirely when `top` is the first line shown (at least `top`).
    pub(super) fn bottom_line(&self, top: usize) -> usize {
        let mut rows = 0;
        let mut line = top;
        for line_rows in self.rows_from(top) {
            rows += line_rows;
            if rows > self.height && line > top {
                return line - 1;
            }
            if line >= self.last() {
                return line;
            }
            line += 1;
        }
        line.min(self.last())
    }

    /// The top line that puts `line` in the middle of the window (Vim's
    /// scroll_cursor_halfway()): lines are added below and above it in turn, and past the
    /// end of the text only lines above count, so the last line stays at the bottom.
    pub(super) fn halfway_top(&self, line: usize) -> usize {
        let last = self.last();
        let mut used = self.line_rows(line);
        let (mut above, mut below) = (0usize, 0usize);
        let (mut top, mut bot) = (line, line);
        while top > 0 {
            if below <= above {
                if bot < last {
                    bot += 1;
                    let rows = self.line_rows(bot);
                    used += rows;
                    if used > self.height {
                        break;
                    }
                    below += rows;
                } else {
                    below += 1;
                }
            }
            if below > above {
                let rows = self.line_rows(top - 1);
                used += rows;
                if used > self.height {
                    break;
                }
                above += rows;
                top -= 1;
            }
        }
        top
    }

    /// The top line for which `bottom` is the last line shown.
    fn top_for_bottom(&self, bottom: usize) -> usize {
        let mut rows = 0;
        let mut line = bottom;
        loop {
            rows += self.line_rows(line);
            if rows > self.height {
                return (line + 1).min(bottom);
            }
            if line == 0 {
                return 0;
            }
            line -= 1;
        }
    }

    /// The greatest top line that still fills the window: the last line at the bottom.
    fn max_full_top(&self) -> usize {
        self.top_for_bottom(self.last())
    }

    /// Keeps a cursor line within the window that starts at `top`, with 'scrolloff' margins
    /// where the buffer has lines to fill them.
    pub(super) fn clamp_cursor(&self, top: usize, line: usize) -> usize {
        let above = if top == 0 {
            0
        } else {
            (top + self.scrolloff).min(self.last())
        };
        let below = self.cursor_limit_below(top).max(above);
        line.max(above).min(below)
    }

    /// The lowest line the cursor may be on when `top` is the first line shown.
    fn cursor_limit_below(&self, top: usize) -> usize {
        let bottom = self.bottom_line(top);
        if bottom >= self.last() {
            bottom
        } else {
            bottom.saturating_sub(self.scrolloff).max(top)
        }
    }

    /// The first display column to show so that the cursor is visible when lines do not
    /// wrap. With `sidescroll=0`, as by default, a cursor that leaves the view is put in the
    /// middle of the window, as in Vim.
    ///
    /// The whole cell under the cursor must be visible, so that a wide character or a tab is
    /// never cut by the right edge with the cursor on it. In Normal mode the cursor sits on the
    /// last column of a tab, so a tab wider than the window keeps that column visible; in
    /// Insert mode it sits on the first.
    fn left_col_for(&self, cursor: Position, left: DisplayCol, insert: bool) -> DisplayCol {
        if self.wrap {
            return DisplayCol::ZERO;
        }
        let Some(slice) = self.text.line(cursor.line) else {
            return DisplayCol::ZERO;
        };
        let width = self.width.max(1);
        let (start, cell_width, is_tab) = match cell_at(slice, cursor.col, self.tabstop) {
            Some(cell) => (cell.col.get(), cell.width, cell.content == CellContent::Tab),
            None => (
                display_col_of(slice, cursor.col, self.tabstop).get(),
                1,
                false,
            ),
        };
        let end = start.saturating_add(cell_width);
        let cursor_col = if is_tab && !insert {
            end.saturating_sub(1)
        } else {
            start
        };
        let siso = self.sidescrolloff;
        let left = left.get();
        if start >= left.saturating_add(siso) && end.saturating_add(siso) <= left + width {
            return DisplayCol::new(left);
        }
        let centered = cursor_col.saturating_sub(width / 2);
        let left = if cell_width <= width {
            // Shift just enough that the whole cell fits.
            centered.max(end.saturating_sub(width)).min(start)
        } else {
            centered
                .min(cursor_col)
                .max((cursor_col + 1).saturating_sub(width))
        };
        DisplayCol::new(left)
    }
}
