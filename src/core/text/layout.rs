//! Lays out one line of text as display cells, and maps between byte and display columns.
//!
//! Every screen position of buffer text comes from [`LineCells`]: rendering draws its cells,
//! and cursor movement uses [`display_col_of`] and [`byte_col_at`] to keep `curswant` (the
//! desired display column, as in Vim) while moving between lines.

use ropey::RopeSlice;

use super::coords::{ByteCol, DisplayCol};
use super::display::{CellContent, DisplayCell, layout_grapheme};
use super::grapheme::Graphemes;

/// Iterates over the display cells of one line (without its line break).
///
/// # Examples
///
/// ```
/// use ropey::Rope;
/// use vied::core::text::{CellContent, LineCells};
///
/// let rope = Rope::from_str("a\tb\u{1b}");
/// let cells: Vec<(usize, usize)> = LineCells::new(rope.slice(..), 4)
///     .map(|cell| (cell.col.get(), cell.width))
///     .collect();
/// assert_eq!(cells, [(0, 1), (1, 3), (4, 1), (5, 2)]);
/// ```
#[derive(Debug, Clone)]
pub struct LineCells<'a> {
    graphemes: Graphemes<'a>,
    col: DisplayCol,
    tabstop: usize,
}

impl<'a> LineCells<'a> {
    /// Lays out `line` with the given `tabstop`.
    #[must_use]
    pub fn new(line: RopeSlice<'a>, tabstop: usize) -> Self {
        Self {
            graphemes: Graphemes::new(line),
            col: DisplayCol::ZERO,
            tabstop,
        }
    }
}

impl<'a> Iterator for LineCells<'a> {
    type Item = DisplayCell<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let (offset, grapheme) = self.graphemes.next()?;
        let len = grapheme.len();
        let col = self.col;
        let (width, content) = match grapheme {
            std::borrow::Cow::Borrowed(g) => layout_grapheme(g, col, self.tabstop),
            std::borrow::Cow::Owned(g) => {
                let (width, content) = layout_grapheme(&g, col, self.tabstop);
                (width, content.into_owned_content())
            }
        };
        self.col = col.saturating_add(width);
        Some(DisplayCell {
            byte: ByteCol::new(offset),
            len,
            col,
            width,
            content,
        })
    }
}

/// Returns the display width of a whole line.
#[must_use]
pub fn line_width(line: RopeSlice<'_>, tabstop: usize) -> usize {
    LineCells::new(line, tabstop)
        .last()
        .map_or(0, |cell| cell.col.get() + cell.width)
}

/// Returns the number of screen rows `line` takes when wrapped at `width` columns, counting
/// at most `max_rows` (at least one).
///
/// The rules match what the UI draws, as in Vim: a wide character that does not fit at the end
/// of a row moves to the next row, while tabs and visible forms of non-printable characters
/// are split across rows. An empty line takes one row. Layout stops once the line is known to
/// need more than `max_rows` rows, so a very long line costs no more than the rows a window can
/// show: callers pass one more than the window height.
///
/// # Examples
///
/// ```
/// use ropey::Rope;
/// use vied::core::text::wrapped_rows;
///
/// let rope = Rope::from_str("abcdefghij");
/// assert_eq!(wrapped_rows(rope.slice(..), 8, 4, 100), 3);
/// assert_eq!(wrapped_rows(rope.slice(..), 8, 4, 2), 2);
/// ```
#[must_use]
pub fn wrapped_rows(line: RopeSlice<'_>, tabstop: usize, width: usize, max_rows: usize) -> usize {
    let width = width.max(1);
    let max_rows = max_rows.max(1);
    // Printable ASCII, the most common text, takes one cell a byte: no need to lay it out.
    let printable = line
        .chunks()
        .all(|chunk| chunk.bytes().all(|b| (0x20..0x7f).contains(&b)));
    if printable {
        let len = line.len_bytes();
        let rows = if len == 0 { 1 } else { (len - 1) / width + 1 };
        return rows.min(max_rows);
    }
    laid_out_rows(line, tabstop, width, max_rows)
}

/// [`wrapped_rows`] by laying out every cell.
fn laid_out_rows(line: RopeSlice<'_>, tabstop: usize, width: usize, max_rows: usize) -> usize {
    // `row` counts the rows before the current one, so the line has `row + 1` rows so far.
    let mut row = 0;
    let mut x = 0;
    for cell in LineCells::new(line, tabstop) {
        match cell.content {
            CellContent::Text(_) => {
                let w = cell.width.min(width);
                if x + w > width {
                    row += 1;
                    x = 0;
                }
                x += w;
            }
            CellContent::Tab | CellContent::Visible(_) => {
                let mut remaining = cell.width;
                while remaining > 0 {
                    if x == width {
                        row += 1;
                        x = 0;
                    }
                    let take = remaining.min(width - x);
                    x += take;
                    remaining -= take;
                }
            }
        }
        if row >= max_rows {
            return max_rows;
        }
    }
    row + 1
}

/// Returns the display cell that contains byte `col` of `line`, or `None` at or past its end.
///
/// # Examples
///
/// ```
/// use ropey::Rope;
/// use vied::core::text::{ByteCol, CellContent, cell_at};
///
/// let rope = Rope::from_str("a\tb");
/// let cell = cell_at(rope.slice(..), ByteCol::new(1), 4).ok_or("no cell")?;
/// assert_eq!((cell.col.get(), cell.width, cell.content), (1, 3, CellContent::Tab));
/// assert!(cell_at(rope.slice(..), ByteCol::new(3), 4).is_none());
/// # Ok::<(), &str>(())
/// ```
#[must_use]
pub fn cell_at(line: RopeSlice<'_>, col: ByteCol, tabstop: usize) -> Option<DisplayCell<'_>> {
    LineCells::new(line, tabstop).find(|cell| cell.byte.get() + cell.len > col.get())
}

/// Returns the display column where the grapheme containing byte `col` starts.
///
/// A column at or past the end of the line maps to the line's width.
#[must_use]
pub fn display_col_of(line: RopeSlice<'_>, col: ByteCol, tabstop: usize) -> DisplayCol {
    let mut end = DisplayCol::ZERO;
    for cell in LineCells::new(line, tabstop) {
        if cell.byte.get() + cell.len > col.get() {
            return cell.col;
        }
        end = cell.col.saturating_add(cell.width);
    }
    end
}

/// Returns the byte column of the grapheme that covers display column `want`.
///
/// If `want` lies beyond the end of the line, returns the last grapheme (Normal mode never puts
/// the cursor past the end of a non-empty line); an empty line gives column zero.
#[must_use]
pub fn byte_col_at(line: RopeSlice<'_>, want: DisplayCol, tabstop: usize) -> ByteCol {
    let mut last = ByteCol::ZERO;
    for cell in LineCells::new(line, tabstop) {
        if cell.col.get() + cell.width > want.get() {
            return cell.byte;
        }
        last = cell.byte;
    }
    last
}

/// Where a point of a window lands in a line (for the mouse): the byte column of the cell
/// shown there, and whether the point is past the text of its screen row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellHit {
    /// The cell's first byte; past the text, the last cell before the point.
    pub col: ByteCol,
    /// The point is right of the row's last cell, or below the line's last row.
    pub past_end: bool,
}

/// Finds the cell of `line` shown at `row` and display column `col`, laid out as the screen
/// shows it: wrapped at `width` columns, a wide character that does not fit moving to the
/// next row, or with `width` `None` on one row from column zero.
///
/// # Examples
///
/// ```
/// use ropey::Rope;
/// use vied::core::text::{ByteCol, CellHit, cell_hit};
///
/// let rope = Rope::from_str("abcdef");
/// let hit = cell_hit(rope.slice(..), 8, Some(4), 1, 1);
/// assert_eq!(hit, CellHit { col: ByteCol::new(5), past_end: false });
/// let hit = cell_hit(rope.slice(..), 8, Some(4), 1, 3);
/// assert_eq!(hit, CellHit { col: ByteCol::new(5), past_end: true });
/// ```
#[must_use]
pub fn cell_hit(
    line: RopeSlice<'_>,
    tabstop: usize,
    width: Option<usize>,
    row: usize,
    col: usize,
) -> CellHit {
    let width = width.map(|w| w.max(1));
    let (mut at_row, mut x) = (0, 0);
    let mut last = None;
    for cell in LineCells::new(line, tabstop) {
        let cell_width = cell.width.max(1);
        if let (Some(width), CellContent::Text(_)) = (width, &cell.content)
            && x + cell_width.min(width) > width
        {
            at_row += 1;
            x = 0;
        }
        if at_row > row {
            break;
        }
        // The rows and columns the cell covers: a tab or a control character's visible form
        // may go on in the next row.
        let mut remaining = cell_width;
        let (mut r, mut cx) = (at_row, x);
        while remaining > 0 {
            if let Some(width) = width
                && cx >= width
            {
                r += 1;
                cx = 0;
            }
            let take = width.map_or(remaining, |w| remaining.min(w - cx));
            if r == row && (cx..cx + take).contains(&col) {
                return CellHit {
                    col: cell.byte,
                    past_end: false,
                };
            }
            cx += take;
            remaining -= take;
        }
        if r > row {
            // The cell started on the row asked for and went on past it.
            return CellHit {
                col: cell.byte,
                past_end: false,
            };
        }
        last = Some(cell.byte);
        at_row = r;
        x = cx;
    }
    CellHit {
        col: last.unwrap_or(ByteCol::ZERO),
        past_end: true,
    }
}

/// Returns the byte column of the first character that is not a space or a tab, or the last
/// grapheme if the line is all blanks (Vim's `^`).
#[must_use]
pub fn first_non_blank(line: RopeSlice<'_>) -> ByteCol {
    let mut last = ByteCol::ZERO;
    for (offset, grapheme) in Graphemes::new(line) {
        if grapheme != " " && grapheme != "\t" {
            return ByteCol::new(offset);
        }
        last = ByteCol::new(offset);
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;
    use ropey::Rope;

    proptest::proptest! {
        /// The shortcut for printable ASCII counts the rows that laying the line out does.
        #[test]
        fn printable_ascii_rows_match_the_layout(
            line in "[ -~]{0,300}",
            width in 1..100usize,
            max_rows in 1..20usize,
        ) {
            let rope = Rope::from_str(&line);
            proptest::prop_assert_eq!(
                wrapped_rows(rope.slice(..), 8, width, max_rows),
                laid_out_rows(rope.slice(..), 8, width, max_rows)
            );
        }
    }

    #[test]
    fn tabs_and_wide_characters_take_their_columns() {
        let rope = Rope::from_str("\t界x");
        let cells: Vec<_> = LineCells::new(rope.slice(..), 8).collect();
        assert_eq!(cells.len(), 3);
        assert_eq!((cells[0].col.get(), cells[0].width), (0, 8));
        assert_eq!(cells[0].content, CellContent::Tab);
        assert_eq!((cells[1].col.get(), cells[1].width), (8, 2));
        assert_eq!(cells[2].col.get(), 10);
        assert_eq!(line_width(rope.slice(..), 8), 11);
    }

    #[test]
    fn byte_and_display_columns_map_both_ways() {
        let rope = Rope::from_str("a\tbc");
        let line = rope.slice(..);
        assert_eq!(display_col_of(line, ByteCol::new(1), 4), DisplayCol::new(1));
        assert_eq!(display_col_of(line, ByteCol::new(2), 4), DisplayCol::new(4));
        // Every display column inside the tab maps back to the tab.
        for want in 1..4 {
            assert_eq!(byte_col_at(line, DisplayCol::new(want), 4), ByteCol::new(1));
        }
        assert_eq!(byte_col_at(line, DisplayCol::new(50), 4), ByteCol::new(3));
        assert_eq!(
            byte_col_at(Rope::new().slice(..), DisplayCol::new(5), 4),
            ByteCol::ZERO
        );
    }

    #[test]
    fn wrapping_moves_wide_characters_and_splits_tabs() {
        let rope = Rope::from_str("abc界");
        assert_eq!(wrapped_rows(rope.slice(..), 8, 4, 100), 2); // 界 moves to the second row
        let rope = Rope::from_str("ab\t");
        assert_eq!(wrapped_rows(rope.slice(..), 8, 4, 100), 2); // the tab splits: 2 + 6 columns
        assert_eq!(wrapped_rows(Rope::new().slice(..), 8, 4, 100), 1);
        let rope = Rope::from_str("abcd");
        assert_eq!(wrapped_rows(rope.slice(..), 8, 4, 100), 1);
    }

    #[test]
    fn row_counts_stop_at_the_limit() {
        // A line far longer than any window: the count stops at the limit (finding M0-1.5).
        let rope = Rope::from_str(&"x".repeat(1_000_000));
        assert_eq!(wrapped_rows(rope.slice(..), 8, 80, 25), 25);
        assert_eq!(wrapped_rows(rope.slice(..), 8, 80, 0), 1);
    }

    proptest::proptest! {
        #[test]
        fn capped_row_counts_are_the_full_count_or_the_limit(
            s in "[a\t界\u{1b}]{0,60}",
            width in 1usize..12,
            max_rows in 1usize..12,
        ) {
            let rope = Rope::from_str(&s);
            let full = wrapped_rows(rope.slice(..), 4, width, usize::MAX);
            proptest::prop_assert_eq!(
                wrapped_rows(rope.slice(..), 4, width, max_rows),
                full.min(max_rows)
            );
        }
    }

    #[test]
    fn first_non_blank_skips_spaces_and_tabs() {
        assert_eq!(
            first_non_blank(Rope::from_str(" \t x").slice(..)),
            ByteCol::new(3)
        );
        assert_eq!(
            first_non_blank(Rope::from_str("   ").slice(..)),
            ByteCol::new(2)
        );
        assert_eq!(first_non_blank(Rope::new().slice(..)), ByteCol::ZERO);
    }
}
