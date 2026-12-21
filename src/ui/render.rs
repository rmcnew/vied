//! Drawing the editor (design §8.2, AGENTS §8.4).
//!
//! Rendering is a pure function of the editor state: it reads [`Editor`] and writes ratatui
//! cells, and never mutates state, performs I/O, or waits. Buffer text is laid out with
//! `core::text::LineCells`, which turns non-printable characters into visible forms, and every
//! other text goes through [`sanitize`](super::sanitize), so nothing from a file or another
//! program reaches the terminal raw.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position as ScreenPos, Rect};
use ratatui::style::{Color, Modifier, Style};

use super::sanitize::{sanitize, sanitize_tail, sanitize_to_width, wrap_to_width};
use crate::core::buffer::{BufferKind, LoadState};
use crate::core::edit::{Mode, VisualKind};
use crate::core::editor::{Editor, MessageKind, Output, Prompt, ScreenWindow, Selection, TabLabel};
use crate::core::options::OptionId;
use crate::core::search::LineMatches;
use crate::core::text::{
    ByteCol, CellContent, DisplayCell, DisplayCol, LineCells, LineIdx, Position, Text,
    display_col_of, line_width, tab_width,
};
use unicode_segmentation::UnicodeSegmentation;

/// Style of visible forms of non-printable characters (Vim's `SpecialKey`).
const SPECIAL: Style = Style::new().fg(Color::Blue);
/// Style of the `~` lines after the end of the buffer (Vim's `EndOfBuffer`).
const END_OF_BUFFER: Style = Style::new().fg(Color::Blue);
/// Style of the current window's status line (Vim's `StatusLine`).
const STATUS_LINE: Style = Style::new()
    .add_modifier(Modifier::REVERSED)
    .add_modifier(Modifier::BOLD);
/// Style of the other windows' status lines (Vim's `StatusLineNC`).
const STATUS_LINE_NC: Style = Style::new().add_modifier(Modifier::REVERSED);
/// Style of the separator between windows side by side (Vim's `VertSplit`).
const VERT_SPLIT: Style = Style::new().add_modifier(Modifier::REVERSED);
/// Style of the labels of the other tab pages (Vim's `TabLine`).
const TAB_LINE: Style = Style::new()
    .fg(Color::Black)
    .bg(Color::Gray)
    .add_modifier(Modifier::UNDERLINED);
/// Style of the current tab page's label (Vim's `TabLineSel`).
const TAB_LINE_SEL: Style = Style::new().add_modifier(Modifier::BOLD);
/// Style of the rest of the tab line (Vim's `TabLineFill`).
const TAB_LINE_FILL: Style = Style::new().add_modifier(Modifier::REVERSED);
/// Style of the window count in a tab label (Vim's `Title`).
const TITLE: Style = Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD);
/// Style of error messages (Vim's `ErrorMsg`).
const ERROR: Style = Style::new().fg(Color::White).bg(Color::Red);
/// Style added to the Visual selection (Vim's `Visual`).
const VISUAL: Style = Style::new().add_modifier(Modifier::REVERSED);
/// Style of matches of the last search pattern with 'hlsearch' (Vim's `Search`).
const SEARCH: Style = Style::new().fg(Color::Black).bg(Color::Yellow);
/// Style of the match an incremental search shows (Vim's `IncSearch`).
const INC_SEARCH: Style = Style::new().add_modifier(Modifier::REVERSED);
/// Lines searched for 'hlsearch' matches above and below the window, so that matches that
/// start there and reach into it are found (design §7.4).
const HLSEARCH_MARGIN: usize = 50;
/// The most text searched for 'hlsearch' matches in one frame.
const HLSEARCH_MAX_BYTES: usize = 1024 * 1024;
/// Style of warnings and questions (Vim's `WarningMsg`).
const WARNING: Style = Style::new().fg(Color::Red);
/// Style of the more-prompt and the hit-enter prompt (Vim's `MoreMsg` and `Question`).
const MORE_MSG: Style = Style::new().fg(Color::Green).add_modifier(Modifier::BOLD);
/// Style of the mode message (Vim's `ModeMsg`).
const MODE_MSG: Style = Style::new().add_modifier(Modifier::BOLD);
/// Style of the completion popup (Vim's `Pmenu`).
const PMENU: Style = Style::new().fg(Color::Black).bg(Color::Magenta);
/// Style of the selected completion (Vim's `PmenuSel`).
const PMENU_SEL: Style = Style::new().fg(Color::Black).bg(Color::Gray);
/// The narrowest completion popup (Vim's default 'pumwidth').
const PMENU_MIN_WIDTH: usize = 15;

/// Width of the `showcmd` area at the right of the command line, as in Vim.
const SHOWCMD_WIDTH: u16 = 11;

/// What drawing the window found out, for the status line and the cursor.
#[derive(Debug, Clone, Copy, Default)]
struct WindowView {
    cursor: Option<ScreenPos>,
    /// The last buffer line shown completely.
    bottom_line: Option<usize>,
}

/// Draws the editor into a frame: the tab line, each window of the current tab page with its
/// separator and status line, and the command line.
pub fn draw(frame: &mut Frame<'_>, editor: &Editor) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    let command_row = area.bottom() - 1;
    let buf = frame.buffer_mut();
    if let Some(labels) = editor.tab_labels() {
        draw_tab_line(buf, Rect::new(area.x, area.y, area.width, 1), &labels);
    }
    let mut view = WindowView::default();
    let mut text_bottom = command_row;
    for window in editor.screen_windows() {
        let a = window.area;
        let rect = screen_rect(area, a.x, a.y, a.width, a.height);
        let drawn = draw_window(buf, rect, editor, &window);
        if a.separator {
            let x = screen_rect(area, a.x + a.width, a.y, 1, a.height);
            for y in x.top()..x.bottom() {
                put(buf, x.x, y, "|", VERT_SPLIT);
            }
        }
        if a.status_line {
            let status = screen_rect(area, a.x, a.y + a.height, a.width, 1);
            draw_status_line(buf, status, editor, &window, &drawn);
            if a.separator {
                let corner = screen_rect(area, a.x + a.width, a.y + a.height, 1, 1);
                if a.status_connected {
                    put(buf, corner.x, corner.y, " ", status_style(window.current));
                } else {
                    put(buf, corner.x, corner.y, "|", VERT_SPLIT);
                }
            }
        }
        if window.current {
            view = drawn;
            text_bottom = rect.bottom();
        }
    }
    let command_cursor =
        draw_command_line(buf, Rect::new(area.x, command_row, area.width, 1), editor);
    draw_command_menu(buf, area, editor);
    let cursor = match editor.mode() {
        _ if editor.substitute_question().is_some() => Some(command_cursor),
        Mode::CommandLine => Some(command_cursor),
        Mode::Normal | Mode::Insert | Mode::Replace | Mode::Visual(_) | Mode::InsertNormal => {
            view.cursor
        }
    };
    if let Some(cursor) = view.cursor {
        let text_rows = text_bottom.saturating_sub(area.y);
        draw_completion(frame.buffer_mut(), area, text_rows, editor, cursor);
    }
    let cursor = match editor.output() {
        Some(output) => draw_output(frame.buffer_mut(), area, output, editor.output_rows()),
        None => cursor,
    };
    let cursor = match editor.prompt() {
        Some(prompt) => draw_prompt(frame.buffer_mut(), area, prompt),
        None => cursor,
    };
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

/// The part of `area` at column `x` and row `y` of it, `width` by `height` cells, cut to fit.
fn screen_rect(area: Rect, x: usize, y: usize, width: usize, height: usize) -> Rect {
    let x = area.x.saturating_add(u16::try_from(x).unwrap_or(u16::MAX));
    let y = area.y.saturating_add(u16::try_from(y).unwrap_or(u16::MAX));
    let width = u16::try_from(width).unwrap_or(u16::MAX);
    let height = u16::try_from(height).unwrap_or(u16::MAX);
    Rect::new(x, y, width, height).intersection(area)
}

/// The style of a window's status line: `StatusLine` for the current window, `StatusLineNC`
/// for the others.
fn status_style(current: bool) -> Style {
    if current { STATUS_LINE } else { STATUS_LINE_NC }
}

/// Draws the tab line as Vim's default one (`draw_tabline()`): a label per tab page, each at
/// most an equal share of the width, then `X` at the right edge.
fn draw_tab_line(buf: &mut Buffer, rect: Rect, labels: &[TabLabel]) {
    let columns = usize::from(rect.width);
    let count = labels.len().max(1);
    let tab_width = ((columns.saturating_sub(1) + count / 2) / count).max(6);
    let mut x = 0usize;
    for label in labels {
        if x + 4 >= columns {
            break;
        }
        let start = x;
        let style = if label.current {
            TAB_LINE_SEL
        } else {
            TAB_LINE
        };
        let mut cell = |x: &mut usize, text: &str, style: Style| {
            if let Some(sx) = col(rect, *x) {
                put_str(buf, sx, rect.y, text, style);
            }
            *x += unicode_width::UnicodeWidthStr::width(text);
        };
        cell(&mut x, " ", style);
        if label.windows > 1 || label.modified {
            if label.windows > 1 {
                let windows = label.windows.to_string();
                if x + windows.len() >= columns.saturating_sub(3) {
                    break;
                }
                cell(&mut x, &windows, style.patch(TITLE));
            }
            if label.modified {
                cell(&mut x, "+", style);
            }
            cell(&mut x, " ", style);
        }
        let room = (start + tab_width).saturating_sub(x + 1);
        let room = room.min(columns.saturating_sub(x + 1));
        if room > 0 {
            // A name too long for its share keeps its end, as in Vim.
            let name = sanitize_tail(&label.name, room);
            cell(&mut x, &name, style);
        }
        cell(&mut x, " ", style);
    }
    // The rest of the line is filled after the labels, as Vim's draw_tabline() does, so that
    // the labels do not take on the fill's style.
    for fill_x in x..columns {
        if let Some(sx) = col(rect, fill_x) {
            put(buf, sx, rect.y, " ", TAB_LINE_FILL);
        }
    }
    if labels.len() > 1
        && let Some(sx) = col(rect, columns.saturating_sub(1))
    {
        put(buf, sx, rect.y, "X", TAB_LINE);
    }
}

fn put(buf: &mut Buffer, x: u16, y: u16, symbol: &str, style: Style) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_symbol(symbol).set_style(style);
    }
}

/// Adds the Visual highlight to `width` cells starting at (`x`, `y`).
fn highlight(buf: &mut Buffer, rect: Rect, x: usize, y: u16, width: usize) {
    paint(buf, rect, x, y, width, VISUAL);
}

/// Adds `style` to `width` cells starting at (`x`, `y`).
fn paint(buf: &mut Buffer, rect: Rect, x: usize, y: u16, width: usize, style: Style) {
    for i in 0..width.max(1) {
        if let Some(sx) = col(rect, x + i)
            && let Some(cell) = buf.cell_mut((sx, y))
        {
            cell.set_style(style);
        }
    }
}

/// The matches 'hlsearch' highlights on the lines of a window: byte ranges per line.
#[derive(Debug, Default)]
struct SearchMatches {
    /// (line, start, end), in order.
    ranges: Vec<(LineIdx, usize, usize)>,
    /// The match an incremental search shows.
    preview: Option<(Position, Position)>,
}

impl SearchMatches {
    /// Finds the matches on `rows` lines from `top`, searching a slice of the text made of
    /// those lines and a margin around them (design §7.4).
    fn find(editor: &Editor, text: &Text, top: LineIdx, rows: usize, current: bool) -> Self {
        // An incremental search shows its match in the current window only.
        let preview = editor.search_preview().filter(|_| current);
        let Some(pattern) = editor.search_highlight() else {
            return Self {
                ranges: Vec::new(),
                preview,
            };
        };
        let first = top.get().saturating_sub(HLSEARCH_MARGIN);
        let last = top
            .get()
            .saturating_add(rows)
            .saturating_add(HLSEARCH_MARGIN)
            .min(text.last_line().get());
        let mut slice = String::new();
        let mut line_starts = Vec::new();
        for line in first..=last {
            if slice.len() > HLSEARCH_MAX_BYTES {
                break;
            }
            if line > first {
                slice.push('\n');
            }
            line_starts.push(slice.len());
            if let Some(content) = text.line(LineIdx::new(line)) {
                for chunk in content.chunks() {
                    slice.push_str(chunk);
                }
            }
        }
        // Matches come in order: one that starts below the window's last line, and every
        // later one, is not shown. The text below stays in the slice for matches that start
        // in the window and end below it.
        let below = top
            .get()
            .saturating_add(rows)
            .checked_sub(first)
            .and_then(|i| line_starts.get(i))
            .copied()
            .unwrap_or(usize::MAX);
        let mut ranges = Vec::new();
        for found in LineMatches::new(pattern, &slice, 0) {
            // A failed search (the backtrack limit) leaves the rest unhighlighted.
            let Ok(found) = found else { break };
            if found.start >= below {
                break;
            }
            if found.is_empty() {
                continue;
            }
            // A match may span lines: split it at each line break.
            let mut index = line_starts.partition_point(|&s| s <= found.start) - 1;
            let mut start = found.start;
            while start < found.end {
                let line_start = line_starts.get(index).copied().unwrap_or(0);
                let line_end = line_starts
                    .get(index + 1)
                    .map_or(slice.len(), |next| next - 1);
                let end = found.end.min(line_end);
                if end > start {
                    ranges.push((
                        LineIdx::new(first + index),
                        start - line_start,
                        end - line_start,
                    ));
                }
                index += 1;
                start = line_end + 1;
            }
        }
        Self { ranges, preview }
    }

    /// Returns the style of the cell at `byte` of `line`, if it is in a match.
    fn style(&self, line: LineIdx, byte: ByteCol) -> Option<Style> {
        let here = Position::new(line, byte);
        if self
            .preview
            .is_some_and(|(start, end)| start <= here && here < end)
        {
            return Some(INC_SEARCH);
        }
        // The ranges are in order and do not overlap: the one that may hold the cell is the
        // last that starts at or before it. Up to a million of them are drawn per frame, so a
        // scan per cell would freeze the screen (finding H-6).
        let byte = byte.get();
        let after = self
            .ranges
            .partition_point(|&(l, start, _)| (l, start) <= (line, byte));
        after
            .checked_sub(1)
            .and_then(|i| self.ranges.get(i))
            .is_some_and(|&(l, _, end)| l == line && byte < end)
            .then_some(SEARCH)
    }
}

fn put_str(buf: &mut Buffer, x: u16, y: u16, text: &str, style: Style) {
    // `text` is already sanitized and fits; set_string also skips control characters.
    buf.set_string(x, y, text, style);
}

fn fill(buf: &mut Buffer, rect: Rect, style: Style) {
    for y in rect.top()..rect.bottom() {
        for x in rect.left()..rect.right() {
            put(buf, x, y, " ", style);
        }
    }
}

/// Converts a column within a rectangle to a screen coordinate, if it is inside.
fn col(rect: Rect, x: usize) -> Option<u16> {
    u16::try_from(x)
        .ok()
        .filter(|&x| x < rect.width)
        .map(|x| rect.x + x)
}

/// Draws one column of a splittable cell (a tab or a visible form).
fn draw_piece(buf: &mut Buffer, x: u16, y: u16, cell: &DisplayCell<'_>, index: usize) {
    match &cell.content {
        CellContent::Tab => put(buf, x, y, " ", Style::default()),
        CellContent::Visible(form) => {
            let piece = form.get(index..=index).unwrap_or(" ");
            put(buf, x, y, piece, SPECIAL);
        }
        CellContent::Text(_) => {}
    }
}

/// Draws a grapheme that may be wider than one column.
fn draw_grapheme(buf: &mut Buffer, x: u16, y: u16, grapheme: &str, width: usize, room: usize) {
    if width > room {
        // Only possible in a window narrower than the character.
        put(buf, x, y, ">", SPECIAL);
        return;
    }
    put(buf, x, y, grapheme, Style::default());
    for i in 1..width {
        if let Some(cell) = u16::try_from(i).ok().and_then(|i| buf.cell_mut((x + i, y))) {
            cell.reset();
        }
    }
}

fn draw_window(
    buf: &mut Buffer,
    rect: Rect,
    editor: &Editor,
    shown: &ScreenWindow<'_>,
) -> WindowView {
    let mut view = WindowView::default();
    if rect.height == 0 || rect.width == 0 {
        return view;
    }
    fill(buf, rect, Style::default());
    let window = shown.window;
    let Some(buffer) = editor.buffer(window.buffer()) else {
        return view;
    };
    let context = editor.window_option_context(window);
    let options = editor.options();
    let tabstop = usize::try_from(options.number(OptionId::TabStop, context)).unwrap_or(8);
    let wrap = options.flag(OptionId::Wrap, context);
    let text = buffer.text();
    let cursor = window.cursor();
    let width = usize::from(rect.width);
    let mut y = rect.y;
    let mut line = window.top_line();
    let matches = SearchMatches::find(editor, text, line, usize::from(rect.height), shown.current);
    // The selection and Insert mode belong to the current window.
    let selection = editor.selection().filter(|_| shown.current);
    // In Insert mode the cursor sits on the first column of a tab, and may be past the end.
    let insert = shown.current && editor.mode().is_insert();
    // Whether display column `at` of `cell` is selected. A block selects the columns of a
    // tab or a visible form that it covers, and a character by its first column, as Vim's
    // win_line() does.
    let selected = |line: LineIdx, cell: &DisplayCell<'_>, at: usize| {
        selection.is_some_and(|s: Selection| match (&cell.content, s.kind) {
            (CellContent::Tab | CellContent::Visible(_), VisualKind::Block) => {
                s.contains(line, cell.byte, DisplayCol::new(at))
            }
            _ => s.contains(line, cell.byte, cell.col),
        })
    };

    while y < rect.bottom() {
        let Some(slice) = text.line(line) else { break };
        let cursor_col = (line == cursor.line).then_some(cursor.col);
        let len = slice.len_bytes();
        if cursor_col.is_some() && len == 0 {
            view.cursor = Some(ScreenPos::new(rect.x, y));
        }
        // A selected line break shows as one highlighted cell after the text; a block never
        // selects one (Vim's win_line()).
        let eol_selected = selection.is_some_and(|s| {
            line >= s.start.line
                && line <= s.end.line
                && match s.kind {
                    VisualKind::Line => true,
                    VisualKind::Block => false,
                    VisualKind::Char => {
                        let eol = Position::new(line, ByteCol::new(len));
                        eol >= s.start && eol <= s.end
                    }
                }
        });
        let mut fully_drawn = true;
        if wrap {
            let mut x = 0usize;
            for cell in LineCells::new(slice, tabstop) {
                let is_cursor = cursor_col == Some(cell.byte);
                match &cell.content {
                    CellContent::Text(grapheme) => {
                        let w = cell.width.min(width);
                        if x + w > width {
                            // A wide character that does not fit moves to the next row.
                            if let Some(sx) = col(rect, x) {
                                put(buf, sx, y, ">", SPECIAL);
                            }
                            y += 1;
                            x = 0;
                            if y >= rect.bottom() {
                                fully_drawn = false;
                                break;
                            }
                        }
                        if let Some(sx) = col(rect, x) {
                            draw_grapheme(buf, sx, y, grapheme, cell.width, width - x);
                            if is_cursor {
                                view.cursor = Some(ScreenPos::new(sx, y));
                            }
                            if let Some(style) = matches.style(line, cell.byte) {
                                paint(buf, rect, x, y, w, style);
                            }
                            if selected(line, &cell, cell.col.get()) {
                                highlight(buf, rect, x, y, w);
                            }
                        }
                        x += w;
                    }
                    CellContent::Tab | CellContent::Visible(_) => {
                        for index in 0..cell.width {
                            if x == width {
                                y += 1;
                                x = 0;
                                if y >= rect.bottom() {
                                    fully_drawn = false;
                                    break;
                                }
                            }
                            if let Some(sx) = col(rect, x) {
                                draw_piece(buf, sx, y, &cell, index);
                                if let Some(style) = matches.style(line, cell.byte) {
                                    paint(buf, rect, x, y, 1, style);
                                }
                                if selected(line, &cell, cell.col.get() + index) {
                                    highlight(buf, rect, x, y, 1);
                                }
                                // In Normal mode the cursor sits on the last column of a tab
                                // and on the first column of a visible form, as in Vim.
                                let cursor_here = match cell.content {
                                    CellContent::Tab if !insert => index + 1 == cell.width,
                                    _ => index == 0,
                                };
                                if is_cursor && cursor_here {
                                    view.cursor = Some(ScreenPos::new(sx, y));
                                }
                            }
                            x += 1;
                        }
                        if !fully_drawn {
                            break;
                        }
                    }
                }
            }
            if fully_drawn && len > 0 && (cursor_col == Some(ByteCol::new(len)) || eol_selected) {
                // Past the end of the line: the next column, or the next row when full.
                let (ex, ey) = if x >= width { (0, y + 1) } else { (x, y) };
                if ey < rect.bottom() {
                    if cursor_col == Some(ByteCol::new(len)) {
                        view.cursor = col(rect, ex).map(|sx| ScreenPos::new(sx, ey));
                    }
                    if eol_selected {
                        highlight(buf, rect, ex, ey, 1);
                    }
                }
            }
            if len == 0 && eol_selected {
                highlight(buf, rect, 0, y, 1);
            }
        } else {
            let left = window.left_col().get();
            for cell in LineCells::new(slice, tabstop) {
                let start = cell.col.get();
                let end = start + cell.width;
                if end <= left {
                    continue;
                }
                if start >= left + width {
                    break;
                }
                let is_cursor = cursor_col == Some(cell.byte);
                let (first, last) = (start.max(left), end.min(left + width));
                match &cell.content {
                    CellContent::Text(grapheme) if start >= left && end <= left + width => {
                        if let Some(sx) = col(rect, start - left) {
                            draw_grapheme(buf, sx, y, grapheme, cell.width, width - (start - left));
                            if is_cursor {
                                view.cursor = Some(ScreenPos::new(sx, y));
                            }
                        }
                    }
                    CellContent::Text(_) => {
                        // A wide character cut by an edge of the window: show its visible part
                        // as markers, as Vim does with 'listchars' precedes and extends.
                        let marker = if start < left { "<" } else { ">" };
                        for c in first..last {
                            if let Some(sx) = col(rect, c - left) {
                                put(buf, sx, y, marker, SPECIAL);
                            }
                        }
                        // The editor scrolls so that the cursor's cell is whole; should it be
                        // cut anyway (a window narrower than the character), the cursor stays
                        // on its first visible column rather than disappearing.
                        if is_cursor && let Some(sx) = col(rect, first - left) {
                            view.cursor = Some(ScreenPos::new(sx, y));
                        }
                    }
                    CellContent::Tab | CellContent::Visible(_) => {
                        for c in first..last {
                            if let Some(sx) = col(rect, c - left) {
                                draw_piece(buf, sx, y, &cell, c - start);
                            }
                        }
                        if is_cursor && first < last {
                            // In Normal mode the cursor sits on the last column of a tab and on
                            // the first column of a visible form, as in Vim; if that column is
                            // cut off, on the nearest one shown.
                            let want = match cell.content {
                                CellContent::Tab if !insert => end - 1,
                                _ => start,
                            };
                            if let Some(sx) = col(rect, want.clamp(first, last - 1) - left) {
                                view.cursor = Some(ScreenPos::new(sx, y));
                            }
                        }
                    }
                }
                for c in first..last {
                    if let Some(style) = matches.style(line, cell.byte) {
                        paint(buf, rect, c - left, y, 1, style);
                    }
                    if selected(line, &cell, c) {
                        highlight(buf, rect, c - left, y, 1);
                    }
                }
            }
        }
        if !wrap {
            let left = window.left_col().get();
            let eol = line_width(slice, tabstop);
            if eol >= left && (cursor_col == Some(ByteCol::new(len)) && len > 0 || eol_selected) {
                if cursor_col == Some(ByteCol::new(len)) && len > 0 {
                    view.cursor = col(rect, eol - left).map(|sx| ScreenPos::new(sx, y));
                }
                if eol_selected {
                    highlight(buf, rect, eol - left, y, 1);
                }
            }
        }
        if !fully_drawn {
            break;
        }
        view.bottom_line = Some(line.get());
        y += 1;
        line = line.saturating_add(1);
    }
    while y < rect.bottom() {
        put(buf, rect.x, y, "~", END_OF_BUFFER);
        y += 1;
    }
    view
}

fn draw_status_line(
    buf: &mut Buffer,
    rect: Rect,
    editor: &Editor,
    shown: &ScreenWindow<'_>,
    view: &WindowView,
) {
    let style = status_style(shown.current);
    fill(buf, rect, style);
    let window = shown.window;
    let Some(buffer) = editor.buffer(window.buffer()) else {
        return;
    };
    let text = buffer.text();
    let cursor = window.cursor();
    let mut name = format!(" {}", editor.buffer_name(buffer));
    if buffer.is_modified() {
        name.push_str(" [+]");
    }
    if buffer.kind() == BufferKind::Help {
        name.push_str(" [Help]");
    }
    if buffer.file().read_only || buffer.kind() == BufferKind::Help {
        name.push_str(" [RO]");
    }
    if buffer.load_state() == LoadState::New {
        name.push_str(" [New]");
    }
    if buffer.is_unprotected() {
        // Edits that a crash would lose (design §5.7).
        name.push_str(" [unprotected]");
    }

    let line_len = text.line_len(cursor.line).unwrap_or(0);
    let tabstop = usize::try_from(
        editor
            .options()
            .number(OptionId::TabStop, editor.window_option_context(window)),
    )
    .unwrap_or(8);
    let column = if line_len == 0 {
        "0-1".to_string()
    } else {
        let byte = cursor.col.get() + 1;
        // The cursor's screen column: in Normal mode the last column of a tab, in Insert
        // mode its first.
        let insert = shown.current && editor.mode().is_insert();
        let virtual_col = text.line(cursor.line).map_or(byte, |slice| {
            let start = display_col_of(slice, cursor.col, tabstop);
            let tab = slice.get_byte(cursor.col.get()) == Some(b'\t');
            let width = if tab && !insert {
                tab_width(start, tabstop)
            } else {
                1
            };
            start.get() + width
        });
        if virtual_col == byte {
            byte.to_string()
        } else {
            format!("{byte}-{virtual_col}")
        }
    };
    let ruler = format!("{},{column}", cursor.line.get() + 1);

    let last = text.last_line().get();
    let top = window.top_line().get();
    let bottom = view.bottom_line.unwrap_or(top);
    let position = match (top == 0, bottom >= last) {
        (true, true) => "All".to_string(),
        (true, false) => "Top".to_string(),
        (false, true) => "Bot".to_string(),
        (false, false) => {
            let below = last - bottom;
            format!("{}%", top * 100 / (top + below))
        }
    };
    let width = usize::from(rect.width);
    // Vim's default ruler pads the position to 14 columns; narrow windows get a compact form.
    let padded = format!("{ruler:<14} {position} ");
    let right = if padded.len() * 2 <= width {
        padded
    } else {
        format!("{ruler} {position} ")
    };
    let right_width = right.len().min(width);
    let room = width.saturating_sub(right_width + 1);
    // A name too long for the room loses its start, marked with `<`, as in Vim.
    let all = sanitize_to_width(&name, usize::MAX);
    let left = if unicode_width::UnicodeWidthStr::width(all.as_str()) <= room {
        all
    } else if room == 0 {
        String::new()
    } else {
        format!("<{}", sanitize_tail(&name, room - 1))
    };
    put_str(buf, rect.x, rect.y, &left, style);
    if let Some(x) = col(rect, width - right_width) {
        put_str(buf, x, rect.y, &right, style);
    }
}

/// Draws the command line and returns where its cursor goes in Command-line mode and while
/// `:s` asks for confirmation.
fn draw_command_line(buf: &mut Buffer, rect: Rect, editor: &Editor) -> ScreenPos {
    fill(buf, rect, Style::default());
    let width = usize::from(rect.width);
    if let Some(question) = editor.substitute_question() {
        // Vim shows the question in its `Question` highlight, with the cursor after it.
        let shown = sanitize_tail(&question, width.saturating_sub(1));
        put_str(buf, rect.x, rect.y, &shown, MORE_MSG);
        let used = unicode_width::UnicodeWidthStr::width(shown.as_str());
        return ScreenPos::new(
            rect.x + u16::try_from(used).unwrap_or(0).min(rect.width - 1),
            rect.y,
        );
    }
    if editor.mode() == Mode::CommandLine {
        let view = command_line_view(editor, width.saturating_sub(1));
        let prompt = editor.command_line_prompt().to_string();
        put_str(buf, rect.x, rect.y, &prompt, Style::default());
        put_str(buf, rect.x + 1, rect.y, &view.shown, Style::default());
        let used = 1 + view.cursor;
        return ScreenPos::new(
            rect.x + u16::try_from(used).unwrap_or(0).min(rect.width - 1),
            rect.y,
        );
    }
    let showcmd_x = rect.width.saturating_sub(SHOWCMD_WIDTH);
    let pending = editor.pending_keys();
    let show_mode = editor
        .options()
        .flag(OptionId::ShowMode, editor.option_context());
    let mode_text = show_mode.then(|| editor.mode().show()).flatten();
    let recording = editor
        .recording()
        .map(|register| format!("recording @{}", register.to_char()));
    if editor.message().is_none() && (mode_text.is_some() || recording.is_some()) {
        let mut x = rect.x;
        if let Some(mode) = mode_text {
            put_str(buf, x, rect.y, mode, MODE_MSG);
            x += u16::try_from(mode.len()).unwrap_or(0);
        }
        if let Some(recording) = recording {
            put_str(buf, x, rect.y, &recording, Style::default());
        }
    }
    if let Some(message) = editor.message() {
        let style = match message.kind() {
            MessageKind::Error => ERROR,
            MessageKind::Warning => WARNING,
            MessageKind::Info => Style::default(),
        };
        // The showcmd area is kept free only while a command is being typed.
        let room = if pending.is_empty() {
            width
        } else {
            usize::from(showcmd_x).saturating_sub(1)
        };
        // `[n/m]` after a search, at the right as in Vim (`:help shortmess` `S`).
        let count = editor.search_count().filter(|count| count.len() + 2 < room);
        let room = count.map_or(room, |count| room - count.len() - 1);
        let shown = sanitize_to_width(message.text(), room);
        put_str(buf, rect.x, rect.y, &shown, style);
        if let Some(count) = count
            && let Ok(x) = u16::try_from(room + 1)
        {
            put_str(buf, rect.x + x, rect.y, count, Style::default());
        }
    }
    if !pending.is_empty() && showcmd_x > 0 {
        let shown = sanitize_to_width(&pending, usize::from(SHOWCMD_WIDTH - 1));
        put_str(buf, rect.x + showcmd_x, rect.y, &shown, Style::default());
    }
    ScreenPos::new(rect.x, rect.y)
}

/// The part of the command line shown, and where its cursor is.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CommandLineView {
    /// The sanitized text shown.
    shown: String,
    /// The cursor's column in `shown`.
    cursor: usize,
    /// The columns of the sanitized command line scrolled off at the left.
    skipped: usize,
}

/// Fits the command line into `room` columns with its cursor in view: from its start while
/// the cursor fits, otherwise scrolled so that the cursor is in the last column. A wide
/// character cut at the left edge is shown as blanks.
fn command_line_view(editor: &Editor, room: usize) -> CommandLineView {
    let text = editor.command_line();
    let before = text.get(..editor.command_line_cursor()).unwrap_or(text);
    let cursor = unicode_width::UnicodeWidthStr::width(sanitize(before).as_ref());
    let skipped = (cursor + 1).saturating_sub(room);
    let mut shown = String::new();
    let (mut col, mut used) = (0, 0);
    for grapheme in sanitize(text).graphemes(true) {
        let w = unicode_width::UnicodeWidthStr::width(grapheme);
        if col < skipped {
            col += w;
            if col > skipped {
                shown.push_str(&" ".repeat(col - skipped));
                used += col - skipped;
            }
            continue;
        }
        if used + w > room {
            break;
        }
        shown.push_str(grapheme);
        used += w;
        col += w;
    }
    CommandLineView {
        shown,
        cursor: cursor - skipped,
        skipped,
    }
}

/// Draws the command-line completion menu ('wildmenu') above the command line, lined up
/// with the start of the completed text, as Vim's popup menu for the command line is.
fn draw_command_menu(buf: &mut Buffer, area: Rect, editor: &Editor) {
    let Some(menu) = editor.command_line_menu() else {
        return;
    };
    let command_row = area.bottom() - 1;
    let rows = menu
        .items
        .len()
        .min(usize::from(command_row.saturating_sub(area.y)));
    if rows == 0 {
        return;
    }
    let width = menu_width(menu.items, area.width);
    let view = command_line_view(editor, usize::from(area.width).saturating_sub(1));
    let text = editor.command_line();
    let start = unicode_width::UnicodeWidthStr::width(
        sanitize(text.get(..menu.start).unwrap_or(text)).as_ref(),
    )
    .saturating_sub(view.skipped);
    let x = area
        .x
        .saturating_add(1)
        .saturating_add(u16::try_from(start).unwrap_or(u16::MAX))
        .min(area.right().saturating_sub(width));
    let y = command_row - u16::try_from(rows).unwrap_or(0);
    draw_menu_items(buf, area, (x, y), (width, rows), menu.items, menu.selected);
}

/// The width of a popup menu: one column after the longest item, at least Vim's default
/// 'pumwidth', and at most `limit`.
fn menu_width(items: &[String], limit: u16) -> u16 {
    let item_width = items
        .iter()
        .map(|item| unicode_width::UnicodeWidthStr::width(sanitize(item).as_ref()))
        .max()
        .unwrap_or(1);
    u16::try_from((item_width + 1).max(PMENU_MIN_WIDTH))
        .unwrap_or(u16::MAX)
        .min(limit)
}

/// Draws `rows` items of a popup menu at `(x, y)`, `width` columns wide, scrolled so that the
/// selected item is shown, with a blank cell to their left when there is room for it.
fn draw_menu_items(
    buf: &mut Buffer,
    area: Rect,
    (x, y): (u16, u16),
    (width, rows): (u16, usize),
    items: &[String],
    selected: Option<usize>,
) {
    let first = selected.map_or(0, |s| s.saturating_sub(rows - 1));
    for (row, item) in items.iter().skip(first).take(rows).enumerate() {
        let style = if selected == Some(first + row) {
            PMENU_SEL
        } else {
            PMENU
        };
        let ry = y + u16::try_from(row).unwrap_or(0);
        let pad = u16::from(x > area.x);
        fill(buf, Rect::new(x - pad, ry, width + pad, 1), style);
        let shown = sanitize_to_width(item, usize::from(width));
        put_str(buf, x, ry, &shown, style);
    }
}

/// Draws the output of a listing command over the bottom of the screen, with a line that
/// says how to go on: Vim's more-prompt while lines remain below, else its hit-enter prompt
/// (design §8.3). Returns the cursor position, at the end of that line.
fn draw_output(buf: &mut Buffer, area: Rect, output: &Output, rows: usize) -> Option<ScreenPos> {
    let width = usize::from(area.width);
    let lines = output.visible(rows);
    let prompt = if output.at_end(rows) {
        "Press ENTER or type command to continue"
    } else {
        "-- More -- (j/k scroll, q quits)"
    };
    let count = u16::try_from(lines.len() + 1).ok()?.min(area.height);
    let top = area.bottom().checked_sub(count)?;
    fill(
        buf,
        Rect::new(area.x, top, area.width, count),
        Style::default(),
    );
    let shown = lines.get(lines.len().saturating_sub(usize::from(count) - 1)..)?;
    for (y, line) in (top..).zip(shown) {
        put_str(
            buf,
            area.x,
            y,
            &sanitize_to_width(line, width),
            Style::default(),
        );
    }
    let prompt = sanitize_to_width(prompt, width);
    put_str(buf, area.x, area.bottom() - 1, &prompt, MORE_MSG);
    let used = unicode_width::UnicodeWidthStr::width(prompt.as_str());
    let x = u16::try_from(used).unwrap_or(u16::MAX).min(area.width - 1);
    Some(ScreenPos::new(area.x + x, area.bottom() - 1))
}

/// Draws a question over the bottom of the screen, as Vim's confirm() does in a terminal:
/// the message, then the choices with the cursor after them. Returns the cursor position.
fn draw_prompt(buf: &mut Buffer, area: Rect, prompt: &Prompt) -> Option<ScreenPos> {
    let width = usize::from(area.width);
    let mut rows: Vec<(String, Style)> = prompt
        .message
        .split('\n')
        .flat_map(|line| wrap_to_width(line, width))
        .map(|row| (row, WARNING))
        .collect();
    rows.extend(
        wrap_to_width(&prompt.choices_line(), width)
            .into_iter()
            .map(|row| (row, Style::default())),
    );
    // When the screen is too short, the end matters most: it holds the choices.
    let shown = rows.get(rows.len().saturating_sub(usize::from(area.height))..)?;
    let count = u16::try_from(shown.len()).ok()?;
    let top = area.bottom().checked_sub(count)?;
    fill(
        buf,
        Rect::new(area.x, top, area.width, count),
        Style::default(),
    );
    for (y, (row, style)) in (top..).zip(shown) {
        put_str(buf, area.x, y, row, *style);
    }
    let (last, _) = shown.last()?;
    let used = unicode_width::UnicodeWidthStr::width(last.as_str());
    let x = u16::try_from(used).unwrap_or(u16::MAX).min(area.width - 1);
    Some(ScreenPos::new(area.x + x, area.bottom() - 1))
}

/// Draws the keyword-completion popup as Vim's pum_display() does: the items line up with
/// the start of the completed word, below the cursor, or above it when they do not fit below
/// and there is more room above.
fn draw_completion(
    buf: &mut Buffer,
    area: Rect,
    text_rows: u16,
    editor: &Editor,
    cursor: ScreenPos,
) {
    let Some(menu) = editor.completion_menu() else {
        return;
    };
    if menu.items.is_empty() || text_rows == 0 {
        return;
    }
    let count = menu.items.len();
    let below_room = usize::from((area.y + text_rows).saturating_sub(cursor.y + 1));
    let above_room = usize::from(cursor.y.saturating_sub(area.y));
    let (y, rows) = if count > below_room && above_room > below_room {
        let rows = count.min(above_room);
        (cursor.y - u16::try_from(rows).unwrap_or(0), rows)
    } else {
        (cursor.y + 1, count.min(below_room))
    };
    if rows == 0 {
        return;
    }
    let width = menu_width(menu.items, area.width);
    // The column of the completed word, moved left if the popup would not fit.
    let typed = {
        let cursor_pos = editor.window().cursor();
        let tabstop = usize::try_from(
            editor
                .options()
                .number(OptionId::TabStop, editor.option_context()),
        )
        .unwrap_or(8);
        editor
            .current_buffer()
            .and_then(|b| b.text().line(cursor_pos.line))
            .map_or(0, |l| {
                display_col_of(l, cursor_pos.col, tabstop)
                    .get()
                    .saturating_sub(display_col_of(l, menu.anchor.col, tabstop).get())
            })
    };
    let x = cursor
        .x
        .saturating_sub(u16::try_from(typed).unwrap_or(u16::MAX))
        .max(area.x)
        .min(area.right().saturating_sub(width));
    draw_menu_items(buf, area, (x, y), (width, rows), menu.items, menu.selected);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::FileMetadata;
    use crate::core::buffer::Fingerprint;
    use crate::core::clock::ManualClock;
    use crate::core::editor::EditorConfig;
    use crate::core::event::{
        Effect, Event, ExternalChange, LoadedFile, ServiceMessage, TerminalEvent,
    };
    use crate::core::keymap::{NotationContext, parse_keys};
    use crate::core::location::{EnvPath, Location};
    use crate::core::options::OptionValue;
    use crate::core::text::{Text, is_unprintable};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::sync::Arc;

    fn editor(
        text: &str,
        name: &str,
        width: u16,
        height: u16,
        options: &[(OptionId, OptionValue)],
    ) -> Editor {
        let mut config = EditorConfig {
            width,
            height,
            ..EditorConfig::default()
        };
        for (id, value) in options {
            let _ = config.options.set_global(*id, value.clone());
        }
        let mut editor = Editor::new(config, Arc::new(ManualClock::default()));
        let path = EnvPath::new(name).expect("absolute path");
        let effects = editor.open(vec![Location::local(path)]);
        let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
            panic!("opening a file asks to load it");
        };
        let file = LoadedFile {
            text: Text::from(text),
            metadata: FileMetadata {
                end_of_line: true,
                ..FileMetadata::default()
            },
            bytes: u64::try_from(text.len()).unwrap_or(0),
        };
        let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(file),
        }));
        editor
    }

    fn keys(editor: &mut Editor, notation: &str) {
        for key in parse_keys(notation, NotationContext::default()).expect("valid notation") {
            let _ = editor.handle(Event::Terminal(TerminalEvent::Key(key)));
        }
    }

    /// Types `notation`, running each search job the editor asks for as the background
    /// worker would and giving it the result.
    fn keys_with_searches(editor: &mut Editor, notation: &str) {
        for key in parse_keys(notation, NotationContext::default()).expect("valid notation") {
            let mut effects = editor.handle(Event::Terminal(TerminalEvent::Key(key)));
            while let Some(effect) = effects.pop() {
                if let Effect::Search(job) = effect
                    && let Some(outcome) = crate::core::search::run_job(&job, &|| false)
                {
                    let id = job.id;
                    let message = ServiceMessage::SearchDone { id, outcome };
                    effects.extend(editor.handle(Event::Service(message)));
                }
            }
        }
    }

    /// Renders the editor and returns the screen as text, with the cursor marked by `█` in a
    /// line below the screen.
    fn screen(editor: &Editor) -> String {
        let (width, height) = editor.screen_size();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
        let buffer = terminal
            .draw(|frame| draw(frame, editor))
            .expect("draw")
            .buffer
            .clone();
        let backend = terminal.backend();
        let cursor = backend.cursor_visible().then(|| {
            format!(
                "cursor: {},{}",
                backend.cursor_position().x,
                backend.cursor_position().y
            )
        });
        let mut lines: Vec<String> = (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer.cell((x, y)).map_or(" ", |c| c.symbol()).to_string())
                    .collect::<String>()
            })
            .collect();
        lines.push(cursor.unwrap_or_else(|| "cursor: hidden".into()));
        lines.join("\n")
    }

    fn cells(editor: &Editor) -> Vec<String> {
        let (width, height) = editor.screen_size();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
        let frame = terminal.draw(|frame| draw(frame, editor)).expect("draw");
        frame
            .buffer
            .content()
            .iter()
            .map(|c| c.symbol().to_string())
            .collect()
    }

    #[test]
    fn escape_sequences_in_file_content_are_shown_visibly() {
        let text = "safe\n\u{1b}[2J\u{1b}]0;pwned\u{7}\nC1:\u{9b}31m bidi:\u{202e}gnp.exe";
        let editor = editor(text, "/tmp/x.txt", 40, 6, &[]);
        insta::assert_snapshot!(screen(&editor));
    }

    /// The help window is above the file, and its status line says it holds help. (No
    /// snapshot: the help text changes with the documentation.)
    #[test]
    fn a_help_window_is_marked_in_its_status_line() {
        let mut editor = editor("text", "/f.txt", 80, 30, &[]);
        keys(&mut editor, ":help<CR>");
        let screen = screen(&editor);
        let lines: Vec<&str> = screen.lines().collect();
        let help_status = lines
            .iter()
            .position(|l| l.contains("help.md [Help] [RO]"))
            .expect("a help status line");
        let file_status = lines
            .iter()
            .position(|l| l.contains("f.txt"))
            .expect("the file's status line");
        assert!(help_status < file_status);
        assert!(lines.first().is_some_and(|l| l.contains("*help*")));
    }

    #[test]
    fn tabs_wide_characters_and_wrapping() {
        let text = "a\tb\tc\n界界界界界界\nwrapping line that is longer than the window";
        let editor = editor(text, "/w.txt", 12, 9, &[]);
        insta::assert_snapshot!(screen(&editor));
    }

    #[test]
    fn tabs_at_every_column() {
        let text = (0..8)
            .map(|i| format!("{}\tx", "-".repeat(i)))
            .collect::<Vec<_>>()
            .join("\n");
        let editor = editor(
            &text,
            "/t.txt",
            20,
            11,
            &[(OptionId::TabStop, OptionValue::Number(4))],
        );
        insta::assert_snapshot!(screen(&editor));
    }

    #[test]
    fn nowrap_cuts_a_wide_character_at_the_right_edge() {
        // Nine columns of x, then a wide character that would need columns 9 and 10.
        let text = format!("{}界end\nshort", "x".repeat(9));
        let editor = editor(
            &text,
            "/n.txt",
            10,
            5,
            &[(OptionId::Wrap, OptionValue::Bool(false))],
        );
        insta::assert_snapshot!(screen(&editor));
    }

    /// Renders the editor and returns the cursor position and the symbol under it, or `None`
    /// if the cursor is hidden.
    fn cursor_cell(editor: &Editor) -> Option<(u16, u16, String)> {
        let (width, height) = editor.screen_size();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
        let buffer = terminal
            .draw(|frame| draw(frame, editor))
            .expect("draw")
            .buffer
            .clone();
        let backend = terminal.backend();
        if !backend.cursor_visible() {
            return None;
        }
        let at = backend.cursor_position();
        let symbol = buffer.cell((at.x, at.y)).map(|c| c.symbol().to_string())?;
        Some((at.x, at.y, symbol))
    }

    fn nowrap() -> [(OptionId, OptionValue); 1] {
        [(OptionId::Wrap, OptionValue::Bool(false))]
    }

    #[test]
    fn nowrap_shows_the_cursor_on_a_wide_character_at_the_right_edge() {
        // Finding M0-1.5. The cursor starts on the first non-blank, 界, which would take
        // display columns 9 and 10 of a 10-column window.
        let editor = editor("         界x", "/n.txt", 10, 5, &nowrap());
        let (_, y, symbol) = cursor_cell(&editor).expect("the cursor is shown");
        assert_eq!((y, symbol.as_str()), (0, "界"));
    }

    #[test]
    fn nowrap_shows_the_cursor_on_a_tab_at_the_right_edge() {
        // The cursor starts on the tab (the line is blank), which takes display columns 8 to
        // 15; it sits on the tab's last column.
        let editor = editor("        \t", "/n.txt", 10, 5, &nowrap());
        let (x, y, _) = cursor_cell(&editor).expect("the cursor is shown");
        let left = editor.window().left_col().get();
        assert_eq!((usize::from(x) + left, y), (15, 0));
    }

    #[test]
    fn a_cut_cell_under_the_cursor_still_shows_the_cursor() {
        // A window narrower than the character cannot show it whole.
        let wide = editor("界", "/n.txt", 1, 5, &nowrap());
        assert_eq!(cursor_cell(&wide), Some((0, 0, ">".to_string())));
        // A tab wider than the window: the cursor goes to the nearest column shown.
        let options = [
            (OptionId::Wrap, OptionValue::Bool(false)),
            (OptionId::TabStop, OptionValue::Number(16)),
        ];
        let tab = editor("\t", "/n.txt", 4, 5, &options);
        assert!(cursor_cell(&tab).is_some());
    }

    #[test]
    fn pending_keys_show_in_the_showcmd_area() {
        let mut editor = editor("x", "/p.txt", 30, 4, &[]);
        keys(&mut editor, "12g");
        insta::assert_snapshot!(screen(&editor));
    }

    #[test]
    fn empty_buffer_and_very_long_lines() {
        let editor_empty = editor("", "/empty.txt", 20, 5, &[]);
        insta::assert_snapshot!("empty_buffer", screen(&editor_empty));
        let long = "y".repeat(10_000);
        let editor_long = editor(&long, "/long.txt", 20, 5, &[]);
        insta::assert_snapshot!("very_long_line", screen(&editor_long));
    }

    #[test]
    fn command_line_mode_shows_the_typed_command() {
        let mut editor = editor("x", "/c.txt", 20, 4, &[]);
        keys(&mut editor, ":qa");
        insta::assert_snapshot!(screen(&editor));
    }

    #[test]
    fn a_long_command_line_scrolls_to_keep_its_cursor_in_view() {
        let mut editor = editor("x", "/c.txt", 20, 3, &[]);
        keys(&mut editor, ":s/abcdefghij/klmnopqrst/g");
        insta::assert_snapshot!("long_command_line_end", screen(&editor));
        keys(&mut editor, "<Home><Right><Right>");
        insta::assert_snapshot!("long_command_line_start", screen(&editor));
        // A control character takes two columns, before the cursor as after it.
        keys(&mut editor, "<End><C-v><C-a>");
        insta::assert_snapshot!("long_command_line_control", screen(&editor));
    }

    #[test]
    fn command_line_completion_shows_a_menu_above_the_command_line() {
        let mut editor = editor("x", "/c.txt", 30, 8, &[]);
        keys(&mut editor, ":tabn<Tab><Tab>");
        insta::assert_snapshot!(screen(&editor));
    }

    #[test]
    fn no_widget_lets_hostile_text_through() {
        // Every C0 and C1 control, DEL, escape sequences, and bidirectional controls, in the
        // buffer, in the file name, in a message, and on the command line.
        let hostile: String = (0u32..0x20)
            .chain(0x7f..0xa0)
            .chain([0x061c, 0x200e, 0x200f, 0x202a, 0x202e, 0x2066, 0x2069])
            .filter_map(char::from_u32)
            .filter(|c| *c != '\n')
            .collect();
        let mut name = "/".to_string();
        name.push_str(&hostile.replace(['\0', '/'], "_"));
        let mut editor = editor(&format!("{hostile}\n{hostile}"), &name, 30, 8, &[]);
        let check = |editor: &Editor| {
            for symbol in cells(editor) {
                assert!(
                    !symbol.chars().any(|c| c.is_control() || is_unprintable(c)),
                    "unsafe cell {symbol:?}"
                );
            }
        };
        check(&editor);
        keys(&mut editor, ":");
        let _ = editor.handle(Event::Terminal(TerminalEvent::Paste(hostile.clone())));
        check(&editor);
        keys(&mut editor, "<CR>");
        check(&editor); // the E492 message repeats the hostile command
    }

    /// The screen as text, followed by a map of the cells that carry the Visual or the
    /// incremental-search highlight (`#`), of 'hlsearch' matches (`Y`), and of the
    /// completion popup (`P`, `S` for the selected item).
    fn styled_screen(editor: &Editor) -> String {
        let (width, height) = editor.screen_size();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
        let buffer = terminal
            .draw(|frame| draw(frame, editor))
            .expect("draw")
            .buffer
            .clone();
        let map: Vec<String> = (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| match buffer.cell((x, y)) {
                        Some(c) if c.bg == Color::Gray => 'S',
                        Some(c) if c.bg == Color::Magenta => 'P',
                        Some(c) if c.bg == Color::Yellow => 'Y',
                        Some(c) if c.modifier.contains(Modifier::REVERSED) => '#',
                        _ => '.',
                    })
                    .collect()
            })
            .collect();
        format!("{}\n{}", screen(editor), map.join("\n"))
    }

    #[test]
    fn stacked_windows_each_have_a_status_line() {
        let mut editor = editor("one\ntwo\nthree", "/s.txt", 30, 10, &[]);
        keys(&mut editor, ":sp<CR>jx");
        insta::assert_snapshot!(styled_screen(&editor));
    }

    #[test]
    fn windows_side_by_side_are_parted_by_a_separator_column() {
        let mut editor = editor("one\ntwo", "/v.txt", 30, 6, &[]);
        keys(&mut editor, "<C-w>v");
        insta::assert_snapshot!(styled_screen(&editor));
    }

    #[test]
    fn a_status_line_meets_the_one_to_its_right_only_at_the_bottom_of_a_column() {
        // Vim's stl_connected(): the corner below a separator belongs to the status line of
        // the window left of it if that window is the last of its column.
        let mut editor = editor("one\ntwo", "/c.txt", 30, 9, &[]);
        keys(&mut editor, "<C-w>v<C-w>s");
        insta::assert_snapshot!(styled_screen(&editor));
    }

    #[test]
    fn the_tab_line_labels_each_tab_page() {
        let mut editor = editor("one", "/t.txt", 40, 7, &[]);
        keys(&mut editor, ":tabnew<CR>:sp<CR>ix<Esc>:tabnew<CR>gt");
        insta::assert_snapshot!(styled_screen(&editor));
    }

    #[test]
    fn insert_mode_shows_the_mode_and_a_cursor_past_the_end() {
        let mut editor = editor("abc\n\tx", "/i.txt", 20, 5, &[]);
        keys(&mut editor, "A");
        insta::assert_snapshot!(screen(&editor));
    }

    #[test]
    fn the_insert_cursor_sits_on_the_first_column_of_a_tab() {
        let mut editor = editor("abc\n\tx", "/i.txt", 20, 5, &[]);
        keys(&mut editor, "ji");
        insta::assert_snapshot!(screen(&editor));
    }

    #[test]
    fn recording_is_shown_on_the_command_line() {
        let mut editor = editor("abc", "/r.txt", 30, 4, &[]);
        keys(&mut editor, "qai");
        insta::assert_snapshot!(screen(&editor));
    }

    #[test]
    fn a_characterwise_selection_is_highlighted_to_the_line_break() {
        let mut editor = editor("hello world\nsecond line\n\nlast", "/v.txt", 20, 7, &[]);
        keys(&mut editor, "wvjj");
        insta::assert_snapshot!(styled_screen(&editor));
    }

    #[test]
    fn a_linewise_selection_is_highlighted() {
        let mut editor = editor("one\n\nthree", "/v.txt", 12, 6, &[]);
        keys(&mut editor, "Vjj");
        insta::assert_snapshot!(styled_screen(&editor));
    }

    #[test]
    fn a_block_selection_is_highlighted_across_tabs_and_wide_characters() {
        let mut editor = editor("abcdefgh\n\txyz\n日本語abc", "/v.txt", 20, 6, &[]);
        keys(&mut editor, "l<C-v>jjll");
        insta::assert_snapshot!(styled_screen(&editor));
    }

    #[test]
    fn the_completion_popup_lists_matches_under_the_word() {
        let mut editor = editor("foobar foobaz fooqux", "/c.txt", 30, 8, &[]);
        keys(&mut editor, "o  foo<C-n><C-n>");
        insta::assert_snapshot!(styled_screen(&editor));
    }

    #[test]
    fn a_question_covers_the_bottom_of_the_screen_with_its_choices() {
        let mut editor = editor("one\ntwo\nthree\nfour", "/w.txt", 40, 7, &[]);
        keys(&mut editor, "x");
        let buffer = editor.window().buffer();
        let change = ExternalChange::Changed(Fingerprint::default());
        let _ = editor.handle(Event::Service(ServiceMessage::FileChanged {
            buffer,
            change,
        }));
        let screen = screen(&editor);
        insta::assert_snapshot!(screen);
        let (width, height) = editor.screen_size();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
        let frame = terminal.draw(|frame| draw(frame, &editor)).expect("draw");
        assert_eq!(frame.buffer.cell((0, 2)).map(|c| c.fg), Some(Color::Red));
        assert_eq!(frame.buffer.cell((0, 6)).map(|c| c.fg), Some(Color::Reset));
    }

    #[test]
    fn listing_output_covers_the_bottom_of_the_screen() {
        let mut editor = editor("1\n2\n3\n4\n5\n6\n7\n8", "/p.txt", 30, 6, &[]);
        keys(&mut editor, ":%p<CR>");
        insta::assert_snapshot!(screen(&editor));
        keys(&mut editor, "G");
        insta::assert_snapshot!("listing_output_at_the_end", screen(&editor));
        keys(&mut editor, "q");
        assert!(editor.output().is_none());
    }

    #[test]
    fn hlsearch_highlights_matches_across_lines_and_the_count_is_shown() {
        let text = "ab x ab\nnone\nxab\nab\ncd ab";
        let mut editor = editor(text, "/s.txt", 30, 7, &[]);
        keys_with_searches(&mut editor, "/ab<CR>");
        insta::assert_snapshot!(styled_screen(&editor));
        keys_with_searches(&mut editor, "/b\\n.*<CR>");
        insta::assert_snapshot!("hlsearch_match_spanning_lines", styled_screen(&editor));
        keys(&mut editor, ":noh<CR>");
        assert!(!styled_screen(&editor).contains('Y'));
    }

    #[test]
    fn a_cell_is_in_a_match_exactly_when_a_range_of_its_line_holds_it() {
        // Finding H-6: the lookup is a binary search; it must agree with a scan.
        let line = LineIdx::new;
        let matches = SearchMatches {
            ranges: vec![
                (line(0), 2, 4),
                (line(0), 4, 5),
                (line(0), 9, 12),
                (line(2), 0, 1),
                (line(5), 3, 1000),
            ],
            preview: None,
        };
        for l in 0..7 {
            for byte in 0..1100 {
                let scan = matches
                    .ranges
                    .iter()
                    .any(|&(rl, start, end)| rl == line(l) && start <= byte && byte < end);
                assert_eq!(
                    matches.style(line(l), ByteCol::new(byte)).is_some(),
                    scan,
                    "line {l}, byte {byte}"
                );
            }
        }
        let none = SearchMatches::default();
        assert!(none.style(line(0), ByteCol::new(0)).is_none());
    }

    #[test]
    fn incsearch_shows_the_match_it_would_go_to_and_the_typed_matches() {
        let mut editor = editor("one two\nthree two\ntwo", "/s.txt", 30, 6, &[]);
        keys_with_searches(&mut editor, "/tw");
        insta::assert_snapshot!(styled_screen(&editor));
        keys(&mut editor, "<Esc>");
        let screen = styled_screen(&editor);
        // The three buffer lines of the style map carry no highlight any more.
        let mut map = screen.lines().skip(7).take(3);
        assert!(map.all(|line| line.chars().all(|c| c == '.')));
    }

    #[test]
    fn substitute_confirm_highlights_the_match_and_asks_on_the_command_line() {
        let mut editor = editor("a cat\nthe cat sat", "/s.txt", 40, 5, &[]);
        keys(&mut editor, ":%s/cat/dog/c<CR>");
        insta::assert_snapshot!(styled_screen(&editor));
        let (width, height) = editor.screen_size();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
        let frame = terminal.draw(|frame| draw(frame, &editor)).expect("draw");
        assert_eq!(frame.buffer.cell((0, 4)).map(|c| c.fg), Some(Color::Green));
        keys(&mut editor, "y");
        insta::assert_snapshot!("substitute_confirm_second_match", styled_screen(&editor));
    }

    #[test]
    fn the_completion_popup_opens_above_the_cursor_near_the_bottom() {
        let mut editor = editor("foo1 foo2 foo3\na\nb\nc\nd", "/c.txt", 30, 8, &[]);
        keys(&mut editor, "Go x foo<C-n>");
        insta::assert_snapshot!(styled_screen(&editor));
    }
}
