//! Drawing the editor (design §8.2, AGENTS §8.4).
//!
//! Rendering is a pure function of the editor state: it reads [`Editor`] and writes ratatui
//! cells, and never mutates state, performs I/O, or waits. Buffer text is laid out with
//! `core::text::LineCells`, which turns non-printable characters into visible forms, and every
//! other text goes through [`sanitize`](super::sanitize), so nothing from a file or another
//! program reaches the terminal raw.
//!
//! Colors come from the theme's highlight groups. Each cell of a window's text gets the
//! layers of design §8.2 in order ([`Layers`]): the text and the cursor line, syntax
//! highlighting (up to 'synmaxcol'), search matches, the matching bracket, and the Visual
//! selection.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position as ScreenPos, Rect};
use ratatui::style::{Color, Modifier, Style};

use super::sanitize::{sanitize, sanitize_tail, sanitize_to_width, wrap_to_width};
use crate::core::buffer::{BufferKind, LoadState};
use crate::core::diff::{DiffView, LineStatus};
use crate::core::edit::{Mode, VisualKind};
use crate::core::editor::{
    Editor, Gutter, ListChars, MessageKind, Output, Prompt, ScreenWindow, Selection, TabLabel,
};
use crate::core::git::conflict_marker;
use crate::core::options::{OptionId, OptionValue};
use crate::core::presentation::StatusComponent;
use crate::core::search::{LineMatches, Pattern};
use crate::core::text::{
    ByteCol, CellContent, DisplayCell, DisplayCol, LineCells, LineIdx, Position, Text,
    display_col_of, line_width, tab_width,
};
use crate::core::theme::{self, Attributes, Group, HighlightLayer, Layers, Theme};
use unicode_segmentation::UnicodeSegmentation;

/// Lines searched for 'hlsearch' matches above and below the window, so that matches that
/// start there and reach into it are found (design §7.4).
const HLSEARCH_MARGIN: usize = 50;
/// The most text searched for 'hlsearch' matches in one frame.
const HLSEARCH_MAX_BYTES: usize = 1024 * 1024;
/// The narrowest completion popup (Vim's default 'pumwidth').
const PMENU_MIN_WIDTH: usize = 15;

/// Width of the `showcmd` area at the right of the command line, as in Vim.
const SHOWCMD_WIDTH: u16 = 11;

/// The theme's styles for a frame: every group on top of `Normal`, so that a group without a
/// background shows the text's.
pub(super) struct Look<'a> {
    pub(super) theme: &'a Theme,
    pub(super) normal: theme::Style,
}

impl<'a> Look<'a> {
    fn new(theme: &'a Theme) -> Self {
        Look {
            theme,
            normal: theme.group(Group::Normal),
        }
    }

    /// A group's style on top of `Normal`, for merging.
    pub(super) fn group(&self, group: Group) -> theme::Style {
        self.normal.patch(self.theme.group(group))
    }

    /// A group's style on top of `Normal`, for drawing.
    pub(super) fn style(&self, group: Group) -> Style {
        tui(self.group(group))
    }
}

/// Converts a theme style to a ratatui style that sets every color and attribute, so that
/// nothing from a cell's earlier style shows through.
pub(super) fn tui(style: theme::Style) -> Style {
    let mut add = Modifier::empty();
    for (attribute, modifier) in [
        (Attributes::BOLD, Modifier::BOLD),
        (Attributes::ITALIC, Modifier::ITALIC),
        (Attributes::UNDERLINE, Modifier::UNDERLINED),
        (Attributes::STRIKETHROUGH, Modifier::CROSSED_OUT),
        (Attributes::REVERSE, Modifier::REVERSED),
        (Attributes::DIM, Modifier::DIM),
    ] {
        if style.attributes.contains(attribute) {
            add |= modifier;
        }
    }
    Style::new()
        .fg(tui_color(style.fg))
        .bg(tui_color(style.bg))
        .add_modifier(add)
        .remove_modifier(Modifier::all().difference(add))
}

/// Converts a theme color; the 16 ANSI colors become ratatui's named ones, which terminals
/// draw from their own palette.
fn tui_color(color: Option<theme::Color>) -> Color {
    match color {
        None | Some(theme::Color::Reset) => Color::Reset,
        Some(theme::Color::Indexed(index)) => match index {
            0 => Color::Black,
            1 => Color::Red,
            2 => Color::Green,
            3 => Color::Yellow,
            4 => Color::Blue,
            5 => Color::Magenta,
            6 => Color::Cyan,
            7 => Color::Gray,
            8 => Color::DarkGray,
            9 => Color::LightRed,
            10 => Color::LightGreen,
            11 => Color::LightYellow,
            12 => Color::LightBlue,
            13 => Color::LightMagenta,
            14 => Color::LightCyan,
            15 => Color::White,
            n => Color::Indexed(n),
        },
        Some(theme::Color::Rgb(r, g, b)) => Color::Rgb(r, g, b),
    }
}

/// What drawing the window found out, for the status line and the cursor.
#[derive(Debug, Clone, Copy, Default)]
struct WindowView {
    cursor: Option<ScreenPos>,
    /// The last buffer line shown completely.
    bottom_line: Option<usize>,
}

/// Draws the editor into a frame: the tab line, each window of the current tab page with its
/// separator and status line, the command line, and the picker over them when it is open.
pub fn draw(frame: &mut Frame<'_>, editor: &Editor) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    let look = Look::new(editor.theme());
    let command_row = area.bottom() - 1;
    let buf = frame.buffer_mut();
    if let Some(labels) = editor.tab_labels() {
        draw_tab_line(
            buf,
            Rect::new(area.x, area.y, area.width, 1),
            &labels,
            &look,
        );
    }
    let mut view = WindowView::default();
    let mut text_bottom = command_row;
    let vert_split = look.style(Group::VertSplit);
    for window in editor.screen_windows() {
        let a = window.area;
        let rect = screen_rect(area, a.x, a.y, a.width, a.height);
        let drawn = draw_window(buf, rect, editor, &window, &look);
        if a.separator {
            let x = screen_rect(area, a.x + a.width, a.y, 1, a.height);
            for y in x.top()..x.bottom() {
                put(buf, x.x, y, "|", vert_split);
            }
        }
        if a.status_line {
            let status = screen_rect(area, a.x, a.y + a.height, a.width, 1);
            draw_status_line(buf, status, editor, &window, &drawn, &look);
            if a.separator {
                let corner = screen_rect(area, a.x + a.width, a.y + a.height, 1, 1);
                if a.status_connected {
                    put(
                        buf,
                        corner.x,
                        corner.y,
                        " ",
                        status_style(&look, window.current),
                    );
                } else {
                    put(buf, corner.x, corner.y, "|", vert_split);
                }
            }
        }
        if window.current {
            view = drawn;
            text_bottom = rect.bottom();
        }
    }
    let command_cursor = draw_command_line(
        buf,
        Rect::new(area.x, command_row, area.width, 1),
        editor,
        &look,
    );
    draw_command_menu(buf, area, editor, &look);
    let cursor = match editor.mode() {
        _ if editor.substitute_question().is_some() => Some(command_cursor),
        Mode::CommandLine => Some(command_cursor),
        Mode::Normal | Mode::Insert | Mode::Replace | Mode::Visual(_) | Mode::InsertNormal => {
            view.cursor
        }
    };
    if let Some(cursor) = view.cursor {
        let text_rows = text_bottom.saturating_sub(area.y);
        let menu = draw_completion(frame.buffer_mut(), area, text_rows, editor, cursor, &look);
        draw_popup(
            frame.buffer_mut(),
            area,
            text_rows,
            editor,
            cursor,
            menu,
            &look,
        );
    }
    let picker_cursor = super::picker::draw_picker(frame.buffer_mut(), area, editor, &look);
    // The command line asks over the picker only for a password (the picker has its own
    // query line), and the cursor goes where the answer is typed.
    let cursor = if editor.mode() == Mode::CommandLine {
        cursor
    } else {
        picker_cursor.or(cursor)
    };
    let cursor = match editor.output() {
        Some(output) => draw_output(
            frame.buffer_mut(),
            area,
            output,
            editor.output_rows(),
            &look,
        ),
        None => cursor,
    };
    let cursor = match editor.prompt() {
        Some(prompt) => draw_prompt(frame.buffer_mut(), area, prompt, &look),
        None => cursor,
    };
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

/// The part of `area` at column `x` and row `y` of it, `width` by `height` cells, cut to fit.
pub(super) fn screen_rect(area: Rect, x: usize, y: usize, width: usize, height: usize) -> Rect {
    let x = area.x.saturating_add(u16::try_from(x).unwrap_or(u16::MAX));
    let y = area.y.saturating_add(u16::try_from(y).unwrap_or(u16::MAX));
    let width = u16::try_from(width).unwrap_or(u16::MAX);
    let height = u16::try_from(height).unwrap_or(u16::MAX);
    Rect::new(x, y, width, height).intersection(area)
}

/// The style of a window's status line: `StatusLine` for the current window, `StatusLineNC`
/// for the others.
fn status_style(look: &Look<'_>, current: bool) -> Style {
    look.style(if current {
        Group::StatusLine
    } else {
        Group::StatusLineNC
    })
}

/// Draws the tab line as Vim's default one (`draw_tabline()`): a label per tab page, each at
/// most an equal share of the width, then `X` at the right edge.
fn draw_tab_line(buf: &mut Buffer, rect: Rect, labels: &[TabLabel], look: &Look<'_>) {
    let columns = usize::from(rect.width);
    let count = labels.len().max(1);
    let tab_width = ((columns.saturating_sub(1) + count / 2) / count).max(6);
    let tab_line = look.group(Group::TabLine);
    let tab_line_sel = look.group(Group::TabLineSel);
    let title = look.theme.group(Group::Title);
    let mut x = 0usize;
    for label in labels {
        if x + 4 >= columns {
            break;
        }
        let start = x;
        let style = if label.current {
            tab_line_sel
        } else {
            tab_line
        };
        let mut cell = |x: &mut usize, text: &str, style: theme::Style| {
            if let Some(sx) = col(rect, *x) {
                put_str(buf, sx, rect.y, text, tui(style));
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
                cell(&mut x, &windows, style.patch(title));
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
    let fill_style = look.style(Group::TabLineFill);
    for fill_x in x..columns {
        if let Some(sx) = col(rect, fill_x) {
            put(buf, sx, rect.y, " ", fill_style);
        }
    }
    if labels.len() > 1
        && let Some(sx) = col(rect, columns.saturating_sub(1))
    {
        put(buf, sx, rect.y, "X", tui(tab_line));
    }
}

pub(super) fn put(buf: &mut Buffer, x: u16, y: u16, symbol: &str, style: Style) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_symbol(symbol).set_style(style);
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
    /// Finds the matches on the runs of lines a window shows, each `(top, rows)`: `rows`
    /// lines from `top`, searching a slice of the text made of those lines and a margin
    /// around them (design §7.4). Diff mode's collapsed regions lie between runs and are not
    /// searched (review M6 M-5); the bytes searched are bounded over all runs together.
    fn find(editor: &Editor, text: &Text, runs: &[(LineIdx, usize)], current: bool) -> Self {
        // An incremental search shows its match in the current window only.
        let preview = editor.search_preview().filter(|_| current);
        let mut ranges = Vec::new();
        if let Some(pattern) = editor.search_highlight() {
            let mut budget = HLSEARCH_MAX_BYTES;
            for (i, &(top, rows)) in runs.iter().enumerate() {
                // Only the first run looks above itself, for a match that starts above the
                // window; the others start below the region before them, so that the ranges
                // stay in order.
                let margin = if i == 0 { HLSEARCH_MARGIN } else { 0 };
                search_run(pattern, text, (top, rows), margin, &mut budget, &mut ranges);
                if budget == 0 {
                    break;
                }
            }
        }
        Self { ranges, preview }
    }

    /// Returns the layer of the cell at `byte` of `line`, if it is in a match.
    fn layer(&self, line: LineIdx, byte: ByteCol) -> Option<HighlightLayer> {
        let here = Position::new(line, byte);
        if self
            .preview
            .is_some_and(|(start, end)| start <= here && here < end)
        {
            return Some(HighlightLayer::IncSearch);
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
            .then_some(HighlightLayer::Search)
    }
}

pub(super) fn put_str(buf: &mut Buffer, x: u16, y: u16, text: &str, style: Style) {
    // `text` is already sanitized and fits; set_string also skips control characters.
    buf.set_string(x, y, text, style);
}

pub(super) fn fill(buf: &mut Buffer, rect: Rect, style: Style) {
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

/// Draws a grapheme that may be wider than one column.
fn draw_grapheme(
    buf: &mut Buffer,
    (x, y): (u16, u16),
    grapheme: &str,
    (width, room): (usize, usize),
    style: Style,
    marker: Style,
) {
    if width > room {
        // Only possible in a window narrower than the character.
        put(buf, x, y, ">", marker);
        return;
    }
    put(buf, x, y, grapheme, style);
    for i in 1..width {
        if let Some(cell) = u16::try_from(i).ok().and_then(|i| buf.cell_mut((x + i, y))) {
            cell.reset();
            cell.set_style(style);
        }
    }
}

/// The syntax highlights of one line, walked from left to right.
struct LineSpans<'a> {
    spans: &'a [(usize, usize, theme::Style)],
    index: usize,
}

impl LineSpans<'_> {
    /// The style of the byte at `byte`; bytes come in increasing order.
    fn at(&mut self, byte: usize) -> Option<theme::Style> {
        while self
            .spans
            .get(self.index)
            .is_some_and(|&(_, end, _)| end <= byte)
        {
            self.index += 1;
        }
        self.spans
            .get(self.index)
            .filter(|&&(start, _, _)| start <= byte)
            .map(|&(_, _, style)| style)
    }
}

/// What list mode shows for a space at `byte` of a line whose text runs from `first` to
/// `end` (bytes, without leading and trailing spaces), with spaces from `run_start` to
/// `run_end` around it (`:help lcs-space`, `lcs-trail`, `lcs-lead`, `lcs-multispace`).
fn space_char(
    chars: &ListChars,
    byte: usize,
    (first, end): (usize, usize),
    run: (usize, usize),
) -> Option<char> {
    let (run_start, run_end) = run;
    let multi = run_end - run_start > 1;
    let cycle = |list: &[char]| {
        (!list.is_empty())
            .then(|| list.get((byte - run_start) % list.len()).copied())
            .flatten()
    };
    if byte >= end
        && let Some(trail) = chars.trail
    {
        return Some(trail);
    }
    if byte < first {
        if let Some(c) = cycle(&chars.leadmultispace) {
            return Some(c);
        }
        if let Some(lead) = chars.lead {
            return Some(lead);
        }
    }
    if multi && let Some(c) = cycle(&chars.multispace) {
        return Some(c);
    }
    chars.space
}

/// What one window shows besides its text, gathered before its lines are drawn.
struct WindowLook<'a> {
    look: &'a Look<'a>,
    /// `Normal`, and on the cursor line `CursorLine` on top.
    normal: theme::Style,
    cursor_line: Option<(LineIdx, theme::Style)>,
    /// Bytes of a line highlighted by syntax: 'synmaxcol', 0 for all.
    synmaxcol: usize,
    list: Option<ListChars>,
    paren: Option<(Position, Position)>,
}

impl WindowLook<'_> {
    /// The base of `line`'s cells: `Normal`, with `CursorLine` on the cursor's line.
    fn base(&self, line: LineIdx) -> theme::Style {
        match self.cursor_line {
            Some((cursor, style)) if cursor == line => style,
            _ => self.normal,
        }
    }
}

/// The highlights of one cell of a window's text.
#[derive(Debug, Clone, Copy, Default)]
struct CellMarks {
    /// A group shown instead of syntax: `SpecialKey`, `Whitespace`, `NonText`.
    special: Option<Group>,
    /// The underline of a diagnostic the cell is in.
    diagnostic: Option<Group>,
    /// Diff mode's background of the line, or `DiffText` on changed text.
    diff: Option<Group>,
    search: Option<HighlightLayer>,
    paren: bool,
    selected: bool,
}

impl WindowLook<'_> {
    /// Merges the layers of a cell (design §8.2).
    fn cell(&self, line: LineIdx, syntax: Option<theme::Style>, marks: CellMarks) -> Style {
        let theme = self.look.theme;
        let mut layers = Layers::new(self.base(line));
        if let Some(style) = syntax {
            layers.set(HighlightLayer::Syntax, style);
        }
        if let Some(group) = marks.special {
            layers.set(HighlightLayer::Syntax, theme.group(group));
        }
        if let Some(group) = marks.diff {
            layers.set(HighlightLayer::Diff, theme.group(group));
        }
        if let Some(group) = marks.diagnostic {
            layers.set(HighlightLayer::Diagnostics, theme.group(group));
        }
        if let Some(layer) = marks.search {
            let group = match layer {
                HighlightLayer::IncSearch => Group::IncSearch,
                _ => Group::Search,
            };
            layers.set(layer, theme.group(group));
        }
        if marks.paren {
            layers.set(HighlightLayer::MatchParen, theme.group(Group::MatchParen));
        }
        if marks.selected {
            layers.set(HighlightLayer::Visual, theme.group(Group::Visual));
        }
        tui(layers.resolve())
    }
}

/// Whether a line is a merge conflict marker, read from its first eight bytes.
fn is_conflict_marker(slice: ropey::RopeSlice<'_>) -> bool {
    let mut head = [0; 8];
    let mut len = 0;
    for (cell, byte) in head.iter_mut().zip(slice.bytes()) {
        *cell = byte;
        len += 1;
    }
    head.get(..len).and_then(conflict_marker).is_some()
}

/// What is drawn after the end of line `line`: a file tree's Git mark, the most serious
/// diagnostic with 'diagnostictext', or the blame of the cursor line with `[git] blame`.
fn eol_text(
    editor: &Editor,
    buffer: crate::core::buffer::BufferId,
    line: LineIdx,
    diagnostic_text: bool,
) -> Option<(String, Group)> {
    if let Some((mark, group)) = editor.tree_git_mark(buffer, line.get()) {
        return Some((mark.to_string(), group));
    }
    if diagnostic_text && let Some((text, group)) = editor.diagnostic_text(buffer, line) {
        return Some((format!("■ {text}"), group));
    }
    editor
        .line_blame(buffer, line)
        .map(|text| (text.to_string(), Group::GitBlame))
}

/// Draws [`eol_text`] two cells after column `x` of row `y`, cut at the window's edge.
fn draw_eol_text(
    buf: &mut Buffer,
    editor: &Editor,
    (buffer, line, diagnostic_text): (crate::core::buffer::BufferId, LineIdx, bool),
    (rect, x, y): (Rect, usize, u16),
    look: &Look<'_>,
) {
    let Some((text, group)) = eol_text(editor, buffer, line, diagnostic_text) else {
        return;
    };
    let start = x + 2;
    let width = usize::from(rect.width);
    if start >= width || y >= rect.bottom() {
        return;
    }
    let shown = sanitize_to_width(&text, width - start);
    put_str(
        buf,
        rect.x + u16::try_from(start).unwrap_or(0),
        y,
        &shown,
        look.style(group),
    );
}

/// Draws the gutter of a line's first row: its signs and its number.
fn draw_gutter(
    buf: &mut Buffer,
    rect: Rect,
    y: u16,
    gutter: &Gutter,
    (line, cursor): (LineIdx, LineIdx),
    sign: Option<&str>,
    styles: (Style, Style, Style),
) {
    let (sign_style, number_style, cursor_number_style) = styles;
    let mut x = rect.x;
    if gutter.signs > 0 {
        let text = sign.map_or_else(String::new, |s| sanitize_to_width(s, gutter.signs));
        put_str(
            buf,
            x,
            y,
            &format!("{text:<width$}", width = gutter.signs),
            sign_style,
        );
        x += u16::try_from(gutter.signs).unwrap_or(0);
    }
    if gutter.numbers > 0 {
        let style = if line == cursor {
            cursor_number_style
        } else {
            number_style
        };
        let label = match sign.filter(|_| gutter.signs_in_numbers) {
            Some(sign) => format!(
                "{:>width$} ",
                sanitize_to_width(sign, gutter.numbers - 1),
                width = gutter.numbers - 1
            ),
            None => gutter.label(line, cursor).unwrap_or_default(),
        };
        let room = usize::from(rect.right().saturating_sub(x));
        put_str(buf, x, y, &sanitize_to_width(&label, room), style);
    }
}

/// Fills the gutter of a row that continues a wrapped line.
fn blank_gutter(buf: &mut Buffer, rect: Rect, y: u16, gutter: &Gutter, styles: (Style, Style)) {
    let (sign_style, number_style) = styles;
    let signs = u16::try_from(gutter.signs).unwrap_or(0).min(rect.width);
    for x in rect.x..rect.right() {
        let style = if x < rect.x + signs {
            sign_style
        } else {
            number_style
        };
        put(buf, x, y, " ", style);
    }
}

/// Diff mode's group for byte `byte` of a line with `status`: `DiffAdd`, `DiffChange`, or
/// `DiffText` on the text that differs.
fn diff_group(status: &LineStatus<'_>, byte: usize) -> Option<Group> {
    match status {
        LineStatus::Same => None,
        LineStatus::Added => Some(Group::DiffAdd),
        LineStatus::Changed(ranges) => Some(if ranges.iter().any(|r| r.contains(&byte)) {
            Group::DiffText
        } else {
            Group::DiffChange
        }),
    }
}

/// Draws one of diff mode's filler rows, which stand for lines other buffers have: `-` across
/// the window in `DiffDelete` ('fillchars' `diff:-`).
fn draw_filler_row(
    buf: &mut Buffer,
    (gutter_rect, rect): (Rect, Rect),
    y: u16,
    gutter: &Gutter,
    styles: (Style, Style),
    look: &Look<'_>,
) {
    if gutter_rect.width > 0 {
        blank_gutter(buf, gutter_rect, y, gutter, styles);
    }
    let style = look.style(Group::DiffDelete);
    for x in rect.x..rect.right() {
        put(buf, x, y, "-", style);
    }
}

/// The summary line of `count` collapsed lines starting with `first` (Vim's `foldtext()`):
/// `+-- 12 lines: ` and the first line without its indent, filled with `-` ('fillchars'
/// `fold:-`) to `width`.
fn summary_text(first: &str, count: usize, width: usize) -> String {
    let label = if count == 1 { "line" } else { "lines" };
    let head = format!("+--{count:>3} {label}: {}", first.trim_start());
    let mut shown = sanitize_to_width(&head, width);
    let used = unicode_width::UnicodeWidthStr::width(shown.as_str());
    shown.extend(std::iter::repeat_n('-', width.saturating_sub(used)));
    shown
}

/// Adds the matches on `rows` lines from `top` to `ranges`, searching those lines, `margin`
/// lines above them, and [`HLSEARCH_MARGIN`] lines below, at most `budget` bytes, which it
/// lowers by the bytes it searched.
fn search_run(
    pattern: &Pattern,
    text: &Text,
    (top, rows): (LineIdx, usize),
    margin: usize,
    budget: &mut usize,
    ranges: &mut Vec<(LineIdx, usize, usize)>,
) {
    let first = top.get().saturating_sub(margin);
    let last = top
        .get()
        .saturating_add(rows)
        .saturating_add(HLSEARCH_MARGIN)
        .min(text.last_line().get());
    let mut slice = String::new();
    let mut line_starts = Vec::new();
    for line in first..=last {
        if slice.len() > *budget {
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
    *budget = budget.saturating_sub(slice.len());
    // Matches come in order: one that starts below the run's last line, and every later
    // one, is not shown. The text below stays in the slice for matches that start in the
    // run and end below it.
    let below = top
        .get()
        .saturating_add(rows)
        .checked_sub(first)
        .and_then(|i| line_starts.get(i))
        .copied()
        .unwrap_or(usize::MAX);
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
}

/// The runs of lines a window shows from `top` to `last`, each `(first line, lines)`: one
/// run, or in diff mode the lines between collapsed regions, whose text is not shown.
fn shown_runs(diff: Option<&DiffView<'_>>, top: usize, last: usize) -> Vec<(LineIdx, usize)> {
    let Some(view) = diff.filter(|v| v.has_closed()) else {
        return vec![(LineIdx::new(top), last.saturating_sub(top) + 1)];
    };
    let mut runs = Vec::new();
    let mut start = None;
    let mut line = top;
    while line <= last {
        match view.closed_region(line) {
            Some(region) => {
                if let Some(from) = start.take() {
                    runs.push((LineIdx::new(from), line - from));
                }
                line = region.end.max(line + 1);
            }
            None => {
                start.get_or_insert(line);
                line += 1;
            }
        }
    }
    if let Some(from) = start {
        runs.push((LineIdx::new(from), last + 1 - from));
    }
    runs
}

/// The last line a window starting at `top` shows on `rows` rows when diff mode collapsed
/// some lines, each region taking one row; a bound, as wrapped lines and filler rows take
/// more.
fn last_shown_line(diff: Option<&DiffView<'_>>, top: usize, rows: usize, last: usize) -> usize {
    let Some(view) = diff.filter(|v| v.has_closed()) else {
        return top.saturating_add(rows.saturating_sub(1)).min(last);
    };
    let mut line = top;
    for _ in 1..rows {
        let next = view.closed_region(line).map_or(line + 1, |r| r.end);
        if next > last {
            break;
        }
        line = next;
    }
    view.closed_region(line)
        .map_or(line, |r| r.end - 1)
        .min(last)
}

fn draw_window(
    buf: &mut Buffer,
    rect: Rect,
    editor: &Editor,
    shown: &ScreenWindow<'_>,
    look: &Look<'_>,
) -> WindowView {
    let mut view = WindowView::default();
    if rect.height == 0 || rect.width == 0 {
        return view;
    }
    fill(buf, rect, tui(look.normal));
    let window = shown.window;
    let Some(buffer) = editor.buffer(window.buffer()) else {
        return view;
    };
    let gutter = editor.gutter(window);
    let gutter_width = u16::try_from(gutter.width())
        .unwrap_or(u16::MAX)
        .min(rect.width.saturating_sub(1));
    let gutter_rect = Rect::new(rect.x, rect.y, gutter_width, rect.height);
    let rect = Rect::new(
        rect.x + gutter_width,
        rect.y,
        rect.width - gutter_width,
        rect.height,
    );
    let context = editor.window_option_context(window);
    let options = editor.options();
    let tabstop = usize::try_from(options.number(OptionId::TabStop, context)).unwrap_or(8);
    let wrap = options.flag(OptionId::Wrap, context);
    let text = buffer.text();
    let cursor = window.cursor();
    let width = usize::from(rect.width);
    let mut y = rect.y;
    let mut line = window.top_line();
    let diff = editor.diff_view(window);
    let last_shown = LineIdx::new(last_shown_line(
        diff.as_ref(),
        line.get(),
        usize::from(rect.height),
        text.last_line().get(),
    ));
    let runs = shown_runs(diff.as_ref(), line.get(), last_shown.get());
    let matches = SearchMatches::find(editor, text, &runs, shown.current);
    let signs = editor.signs(window.buffer(), line, last_shown);
    let cursor_line = options
        .flag(OptionId::CursorLine, context)
        .then(|| (cursor.line, look.group(Group::CursorLine)));
    let window_look = WindowLook {
        look,
        normal: look.normal,
        cursor_line,
        synmaxcol: usize::try_from(options.number(OptionId::SynMaxCol, context)).unwrap_or(0),
        list: editor.list_chars(window),
        paren: shown
            .current
            .then(|| editor.match_paren(line, last_shown))
            .flatten(),
    };
    let diagnostic_text = options.flag(OptionId::DiagnosticText, context);
    let conflicted = editor.has_conflicts(window.buffer());
    let sign_style = look.style(Group::SignColumn);
    let number_style = look.style(Group::LineNr);
    let cursor_number_style = if cursor_line.is_some() {
        look.style(Group::CursorLineNr)
    } else {
        number_style
    };
    let non_text = look.style(Group::NonText);
    let gutter_styles = (sign_style, number_style);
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
    let paren_at = |line: LineIdx, byte: ByteCol| {
        window_look
            .paren
            .is_some_and(|(a, b)| a == Position::new(line, byte) || b == Position::new(line, byte))
    };
    // Reused for every line, so that drawing allocates once per window.
    let mut line_spans: Vec<(usize, usize, theme::Style)> = Vec::new();
    let mut diagnostic_spans: Vec<(usize, usize, Group)> = Vec::new();
    let mut sign_index = 0;

    while y < rect.bottom() {
        let Some(slice) = text.line(line) else { break };
        let mut status = LineStatus::Same;
        if let Some(diff) = &diff {
            // The filler rows above the line; above the top line, those not scrolled off.
            let mut fill = diff.filler_above(line.get());
            if line == window.top_line() {
                fill = fill.min(window.top_fill());
            }
            for _ in 0..fill {
                if y >= rect.bottom() {
                    break;
                }
                draw_filler_row(buf, (gutter_rect, rect), y, &gutter, gutter_styles, look);
                y += 1;
            }
            if y >= rect.bottom() {
                break;
            }
            if let Some(region) = diff.closed_region(line.get()) {
                let first = LineIdx::new(region.start);
                if gutter_width > 0 {
                    draw_gutter(
                        buf,
                        gutter_rect,
                        y,
                        &gutter,
                        (first, cursor.line),
                        None,
                        (sign_style, number_style, cursor_number_style),
                    );
                }
                let first_text = text.line(first).map(|l| l.to_string()).unwrap_or_default();
                let summary = summary_text(&first_text, region.len(), width);
                put_str(buf, rect.x, y, &summary, look.style(Group::Folded));
                if region.contains(&cursor.line.get()) {
                    view.cursor = Some(ScreenPos::new(rect.x, y));
                }
                view.bottom_line = Some(region.end - 1);
                y += 1;
                line = LineIdx::new(region.end);
                continue;
            }
            status = diff.status(line.get());
        }
        let cursor_col = (line == cursor.line).then_some(cursor.col);
        let len = slice.len_bytes();
        if gutter_width > 0 {
            while signs.get(sign_index).is_some_and(|(l, _)| *l < line) {
                sign_index += 1;
            }
            let sign = signs
                .get(sign_index)
                .filter(|(l, _)| *l == line)
                .map(|(_, s)| s.as_str());
            let line_sign_style = editor
                .diagnostic_sign_group(window.buffer(), line)
                .or_else(|| editor.git_sign_group(window.buffer(), line))
                .map_or(sign_style, |group| look.style(group));
            draw_gutter(
                buf,
                gutter_rect,
                y,
                &gutter,
                (line, cursor.line),
                sign,
                (line_sign_style, number_style, cursor_number_style),
            );
        }
        line_spans.clear();
        editor.diagnostic_spans(window.buffer(), line, len, &mut diagnostic_spans);
        // Syntax highlighting stops 'synmaxcol' bytes into the line, as in Vim.
        let highlighted = match window_look.synmaxcol {
            0 => len,
            limit => len.min(limit),
        };
        if let Some(spans) = buffer.syntax().spans(line.get()) {
            line_spans.extend(
                spans
                    .iter()
                    .filter(|span| span.start < highlighted)
                    .map(|span| {
                        (
                            span.start,
                            span.end.min(highlighted),
                            editor.capture_style(span.key),
                        )
                    }),
            );
        }
        if let Some((start, group)) = editor.tree_line_style(shown.window.buffer(), line.get())
            && start < len
        {
            line_spans.push((start, len, look.theme.group(group)));
        }
        for (start, end, group) in editor
            .list_line_styles(shown.window.buffer(), line.get())
            .into_iter()
            .flatten()
        {
            line_spans.push((start, end.min(len), look.theme.group(group)));
        }
        // A merge conflict's markers stand out from the text around them (design §12.2).
        if conflicted && is_conflict_marker(slice) {
            line_spans.clear();
            line_spans.push((0, len, look.theme.group(Group::ConflictMarker)));
        }
        let mut syntax = LineSpans {
            spans: &line_spans,
            index: 0,
        };
        // The cursor line's background reaches the right edge.
        if let Some((cursor_row, style)) = window_look.cursor_line
            && cursor_row == line
        {
            let rows = if wrap {
                usize::from(rect.bottom() - y)
                    .min(crate::core::text::wrapped_rows(slice, tabstop, width, usize::MAX).max(1))
            } else {
                1
            };
            let rows = u16::try_from(rows).unwrap_or(u16::MAX);
            fill(
                buf,
                Rect::new(rect.x, y, rect.width, rows.min(rect.bottom() - y)),
                tui(style),
            );
        }
        // Diff mode's background reaches the right edge too.
        if let Some(group) = diff_group(&status, usize::MAX) {
            let rows = if wrap {
                usize::from(rect.bottom() - y)
                    .min(crate::core::text::wrapped_rows(slice, tabstop, width, usize::MAX).max(1))
            } else {
                1
            };
            let rows = u16::try_from(rows).unwrap_or(u16::MAX);
            let marks = CellMarks {
                diff: Some(group),
                ..CellMarks::default()
            };
            fill(
                buf,
                Rect::new(rect.x, y, rect.width, rows.min(rect.bottom() - y)),
                window_look.cell(line, None, marks),
            );
        }
        // Where the line's text starts and ends, without leading and trailing spaces, for
        // list mode.
        let (text_start, text_end, mut run) = match &window_look.list {
            Some(_) => {
                let bytes: Vec<u8> = slice.bytes().collect();
                let start = bytes.iter().position(|&b| b != b' ').unwrap_or(len);
                let end = bytes.iter().rposition(|&b| b != b' ').map_or(0, |i| i + 1);
                (start, end, (0, 0))
            }
            None => (0, len, (0, 0)),
        };
        // What a cell shows in list mode instead of its text, with its group.
        let mut list_form = |cell: &DisplayCell<'_>| -> Option<(String, Group)> {
            let chars = window_look.list.as_ref()?;
            match &cell.content {
                CellContent::Text(g) if g == " " => {
                    let byte = cell.byte.get();
                    if byte >= run.1 {
                        let mut end = byte;
                        while slice.get_byte(end) == Some(b' ') {
                            end += 1;
                        }
                        run = (byte, end);
                    }
                    space_char(chars, byte, (text_start, text_end), run)
                        .map(|c| (c.to_string(), Group::Whitespace))
                }
                CellContent::Text(g) if g == "\u{a0}" || g == "\u{202f}" => {
                    chars.nbsp.map(|c| (c.to_string(), Group::Whitespace))
                }
                CellContent::Tab => match chars.tab_cells(cell.width) {
                    Some(cells) => Some((cells.collect(), Group::Whitespace)),
                    // Without a `tab:` item a tab shows as `^I`, padded to its width.
                    None => Some((format!("{:<w$}", "^I", w = cell.width), Group::SpecialKey)),
                },
                _ => None,
            }
        };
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
        let eol_char = window_look.list.as_ref().and_then(|chars| chars.eol);
        // Draws the cell after the end of the line: the selected line break, or `eol:`.
        let draw_eol = |buf: &mut Buffer, x: usize, y: u16| {
            let Some(sx) = col(rect, x) else { return };
            let marks = CellMarks {
                special: eol_char.map(|_| Group::NonText),
                selected: eol_selected,
                ..CellMarks::default()
            };
            let style = window_look.cell(line, None, marks);
            let symbol = eol_char.map_or_else(
                || " ".to_string(),
                |c| sanitize(&c.to_string()).into_owned(),
            );
            put(buf, sx, y, &symbol, style);
        };
        if cursor_col.is_some() && len == 0 {
            view.cursor = Some(ScreenPos::new(rect.x, y));
        }
        let mut fully_drawn = true;
        if wrap {
            let mut x = 0usize;
            for cell in LineCells::new(slice, tabstop) {
                let is_cursor = cursor_col == Some(cell.byte);
                let span = syntax.at(cell.byte.get());
                let form = list_form(&cell);
                let marks = |at: usize| CellMarks {
                    special: match (&form, &cell.content) {
                        (Some((_, group)), _) => Some(*group),
                        (None, CellContent::Visible(_)) => Some(Group::SpecialKey),
                        _ => None,
                    },
                    diagnostic: diagnostic_spans
                        .iter()
                        .filter(|(start, end, _)| (*start..*end).contains(&cell.byte.get()))
                        .map(|(_, _, group)| *group)
                        .min_by_key(|g| *g as u8),
                    diff: diff_group(&status, cell.byte.get()),
                    search: matches.layer(line, cell.byte),
                    paren: paren_at(line, cell.byte),
                    selected: selected(line, &cell, at),
                };
                match &cell.content {
                    CellContent::Text(grapheme) => {
                        let w = cell.width.min(width);
                        if x + w > width {
                            // A wide character that does not fit moves to the next row.
                            if let Some(sx) = col(rect, x) {
                                put(buf, sx, y, ">", non_text);
                            }
                            y += 1;
                            x = 0;
                            if y >= rect.bottom() {
                                fully_drawn = false;
                                break;
                            }
                            if gutter_width > 0 {
                                blank_gutter(buf, gutter_rect, y, &gutter, gutter_styles);
                            }
                        }
                        if let Some(sx) = col(rect, x) {
                            let style = window_look.cell(line, span, marks(cell.col.get()));
                            let shown =
                                form.as_ref().map_or(grapheme.as_ref(), |(s, _)| s.as_str());
                            let shown = sanitize(shown);
                            draw_grapheme(
                                buf,
                                (sx, y),
                                &shown,
                                (cell.width, width - x),
                                style,
                                non_text,
                            );
                            if is_cursor {
                                view.cursor = Some(ScreenPos::new(sx, y));
                            }
                        }
                        x += w;
                    }
                    CellContent::Tab | CellContent::Visible(_) => {
                        let pieces: Vec<char> = match (&form, &cell.content) {
                            (Some((s, _)), _) => s.chars().collect(),
                            (None, CellContent::Visible(v)) => v.chars().collect(),
                            _ => Vec::new(),
                        };
                        for index in 0..cell.width {
                            if x == width {
                                y += 1;
                                x = 0;
                                if y >= rect.bottom() {
                                    fully_drawn = false;
                                    break;
                                }
                                if gutter_width > 0 {
                                    blank_gutter(buf, gutter_rect, y, &gutter, gutter_styles);
                                }
                            }
                            if let Some(sx) = col(rect, x) {
                                let at = cell.col.get() + index;
                                let style = window_look.cell(line, span, marks(at));
                                let piece = pieces.get(index).map_or_else(
                                    || " ".to_string(),
                                    |c| sanitize(&c.to_string()).into_owned(),
                                );
                                put(buf, sx, y, &piece, style);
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
            let at_eol = cursor_col == Some(ByteCol::new(len));
            if fully_drawn && (len > 0 && (at_eol || eol_selected) || eol_char.is_some()) {
                // Past the end of the line: the next column, or the next row when full.
                let (ex, ey) = if x >= width { (0, y + 1) } else { (x, y) };
                if ey < rect.bottom() {
                    if at_eol && len > 0 {
                        view.cursor = col(rect, ex).map(|sx| ScreenPos::new(sx, ey));
                    }
                    if eol_selected || eol_char.is_some() {
                        if ey > y && gutter_width > 0 {
                            blank_gutter(buf, gutter_rect, ey, &gutter, gutter_styles);
                        }
                        draw_eol(buf, ex, ey);
                        if ey > y {
                            y = ey;
                        }
                    }
                }
            }
            if len == 0 && eol_selected && eol_char.is_none() {
                draw_eol(buf, 0, y);
            }
            if fully_drawn {
                draw_eol_text(
                    buf,
                    editor,
                    (window.buffer(), line, diagnostic_text),
                    (rect, x, y),
                    look,
                );
            }
        } else {
            let left = window.left_col().get();
            for cell in LineCells::new(slice, tabstop) {
                let start = cell.col.get();
                let end = start + cell.width;
                let span = syntax.at(cell.byte.get());
                let form = list_form(&cell);
                if end <= left {
                    continue;
                }
                if start >= left + width {
                    break;
                }
                let is_cursor = cursor_col == Some(cell.byte);
                let (first, last) = (start.max(left), end.min(left + width));
                let marks = |at: usize| CellMarks {
                    special: match (&form, &cell.content) {
                        (Some((_, group)), _) => Some(*group),
                        (None, CellContent::Visible(_)) => Some(Group::SpecialKey),
                        _ => None,
                    },
                    diagnostic: diagnostic_spans
                        .iter()
                        .filter(|(start, end, _)| (*start..*end).contains(&cell.byte.get()))
                        .map(|(_, _, group)| *group)
                        .min_by_key(|g| *g as u8),
                    diff: diff_group(&status, cell.byte.get()),
                    search: matches.layer(line, cell.byte),
                    paren: paren_at(line, cell.byte),
                    selected: selected(line, &cell, at),
                };
                match &cell.content {
                    CellContent::Text(grapheme) if start >= left && end <= left + width => {
                        if let Some(sx) = col(rect, start - left) {
                            let style = window_look.cell(line, span, marks(start));
                            let shown =
                                form.as_ref().map_or(grapheme.as_ref(), |(s, _)| s.as_str());
                            let shown = sanitize(shown);
                            draw_grapheme(
                                buf,
                                (sx, y),
                                &shown,
                                (cell.width, width - (start - left)),
                                style,
                                non_text,
                            );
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
                                let style = window_look.cell(
                                    line,
                                    None,
                                    CellMarks {
                                        special: Some(Group::NonText),
                                        ..marks(c)
                                    },
                                );
                                put(buf, sx, y, marker, style);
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
                        let pieces: Vec<char> = match (&form, &cell.content) {
                            (Some((s, _)), _) => s.chars().collect(),
                            (None, CellContent::Visible(v)) => v.chars().collect(),
                            _ => Vec::new(),
                        };
                        for c in first..last {
                            if let Some(sx) = col(rect, c - left) {
                                let style = window_look.cell(line, span, marks(c));
                                let piece = pieces.get(c - start).map_or_else(
                                    || " ".to_string(),
                                    |p| sanitize(&p.to_string()).into_owned(),
                                );
                                put(buf, sx, y, &piece, style);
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
            }
            let eol = line_width(slice, tabstop);
            let at_eol = cursor_col == Some(ByteCol::new(len)) && len > 0;
            if eol >= left && (at_eol || eol_selected || eol_char.is_some()) {
                if at_eol {
                    view.cursor = col(rect, eol - left).map(|sx| ScreenPos::new(sx, y));
                }
                if eol_selected || eol_char.is_some() {
                    draw_eol(buf, eol - left, y);
                }
            }
            if eol >= left {
                draw_eol_text(
                    buf,
                    editor,
                    (window.buffer(), line, diagnostic_text),
                    (rect, eol - left, y),
                    look,
                );
            }
            if let Some(chars) = &window_look.list {
                // 'listchars' precedes and extends mark a line that goes on past an edge.
                if let Some(c) = chars.precedes
                    && left > 0
                    && eol > 0
                    && let Some(sx) = col(rect, 0)
                {
                    put(buf, sx, y, &sanitize(&c.to_string()), non_text);
                }
                if let Some(c) = chars.extends
                    && eol > left + width
                    && let Some(sx) = col(rect, width - 1)
                {
                    put(buf, sx, y, &sanitize(&c.to_string()), non_text);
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
    // Diff mode's filler rows after the last line.
    if let Some(diff) = &diff
        && line.get() > text.last_line().get()
    {
        let mut fill = diff.filler_above(line.get());
        if line == window.top_line() {
            fill = fill.min(window.top_fill());
        }
        for _ in 0..fill {
            if y >= rect.bottom() {
                break;
            }
            draw_filler_row(buf, (gutter_rect, rect), y, &gutter, gutter_styles, look);
            y += 1;
        }
    }
    // The `~` lines after the end of the buffer start after the sign column (Vim's
    // win_draw_end()).
    let tilde_x = gutter_rect.x + u16::try_from(gutter.signs).unwrap_or(0).min(gutter_width);
    let end_of_buffer = look.style(Group::EndOfBuffer);
    while y < rect.bottom() {
        if gutter.signs > 0 {
            blank_gutter(
                buf,
                Rect::new(gutter_rect.x, y, tilde_x - gutter_rect.x, 1),
                y,
                &gutter,
                gutter_styles,
            );
        }
        put(buf, tilde_x, y, "~", end_of_buffer);
        y += 1;
    }
    view
}

/// The text of a status line component, or `None` when it shows nothing.
fn status_component(
    component: StatusComponent,
    editor: &Editor,
    shown: &ScreenWindow<'_>,
    view: &WindowView,
    width: usize,
) -> Option<String> {
    let window = shown.window;
    let buffer = editor.buffer(window.buffer())?;
    let context = editor.window_option_context(window);
    let option = |id: OptionId| match editor.options().get(id, context) {
        OptionValue::String(value) => value,
        other => other.to_string(),
    };
    match component {
        StatusComponent::Mode => {
            if !shown.current {
                return None;
            }
            Some(
                match editor.mode() {
                    Mode::Normal => "NORMAL",
                    Mode::Insert => "INSERT",
                    Mode::Replace => "REPLACE",
                    Mode::InsertNormal => "(insert)",
                    Mode::Visual(VisualKind::Char) => "VISUAL",
                    Mode::Visual(VisualKind::Line) => "V-LINE",
                    Mode::Visual(VisualKind::Block) => "V-BLOCK",
                    Mode::CommandLine => "COMMAND",
                }
                .to_string(),
            )
        }
        // A remote environment, with its connection's state unless it is connected.
        StatusComponent::Env => buffer.location().and_then(|l| editor.env_label(&l.env)),
        StatusComponent::File => Some(editor.buffer_name(buffer)),
        StatusComponent::Flags => {
            let mut flags = Vec::new();
            if buffer.is_modified() {
                flags.push("[+]");
            }
            if buffer.kind() == BufferKind::Help {
                flags.push("[Help]");
            }
            if buffer.file().read_only || buffer.kind() == BufferKind::Help {
                flags.push("[RO]");
            }
            if buffer.load_state() == LoadState::New {
                flags.push("[New]");
            }
            if buffer.is_unprotected() {
                // Edits that a crash would lose (design §5.7).
                flags.push("[unprotected]");
            }
            (!flags.is_empty()).then(|| flags.join(" "))
        }
        StatusComponent::FileType => Some(option(OptionId::FileType)).filter(|t| !t.is_empty()),
        StatusComponent::Encoding => {
            let encoding = option(OptionId::FileEncoding);
            let encoding = if encoding.is_empty() {
                "utf-8".to_string()
            } else {
                encoding
            };
            Some(format!("{encoding}[{}]", option(OptionId::FileFormat)))
        }
        StatusComponent::Position => Some(position(editor, shown, view, width)),
        StatusComponent::Diagnostics => {
            let counts = editor.diagnostics(window.buffer())?.counts();
            let parts: Vec<String> = ["E", "W", "I", "H"]
                .iter()
                .zip(counts)
                .filter(|(_, n)| *n > 0)
                .map(|(letter, n)| format!("{letter}{n}"))
                .collect();
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        StatusComponent::Lsp => editor.lsp_status().filter(|_| shown.current),
        StatusComponent::Git => editor.git_status_line(window.buffer()),
    }
}

/// The cursor's line and column and where the window is in the buffer, as Vim's ruler shows
/// them: `12,5-9` and `All`, `Top`, `Bot`, or a percentage.
fn position(editor: &Editor, shown: &ScreenWindow<'_>, view: &WindowView, width: usize) -> String {
    let window = shown.window;
    let Some(buffer) = editor.buffer(window.buffer()) else {
        return String::new();
    };
    let text = buffer.text();
    let cursor = window.cursor();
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
    let place = match (top == 0, bottom >= last) {
        (true, true) => "All".to_string(),
        (true, false) => "Top".to_string(),
        (false, true) => "Bot".to_string(),
        (false, false) => {
            let below = last - bottom;
            format!("{}%", top * 100 / (top + below))
        }
    };
    // Vim's default ruler pads the position to 14 columns; narrow windows get a compact form.
    let padded = format!("{ruler:<14} {place}");
    if (padded.len() + 1) * 2 <= width {
        padded
    } else {
        format!("{ruler} {place}")
    }
}

fn draw_status_line(
    buf: &mut Buffer,
    rect: Rect,
    editor: &Editor,
    shown: &ScreenWindow<'_>,
    view: &WindowView,
    look: &Look<'_>,
) {
    let style = status_style(look, shown.current);
    fill(buf, rect, style);
    let width = usize::from(rect.width);
    let layout = editor.status_line_layout();
    let text_width = |s: &str| unicode_width::UnicodeWidthStr::width(sanitize(s).as_ref());
    // A window too narrow for everything drops the encoding first, then the file type, then
    // the mode, so that the file name and the position stay.
    let mut dropped: Vec<StatusComponent> = Vec::new();
    let (left, right) = loop {
        let side = |components: &[StatusComponent]| -> Vec<String> {
            components
                .iter()
                .filter(|c| !dropped.contains(c))
                .filter_map(|&c| status_component(c, editor, shown, view, width))
                .collect()
        };
        let left = side(&layout.left);
        let mut right = side(&layout.right).join("  ");
        if !right.is_empty() {
            right.push(' ');
        }
        let left = format!(" {}", left.join(" "));
        let fits = text_width(&left) + text_width(&right) < width;
        let next = [
            StatusComponent::Encoding,
            StatusComponent::FileType,
            StatusComponent::Git,
            StatusComponent::Mode,
        ]
        .into_iter()
        .find(|c| !dropped.contains(c));
        match next {
            Some(component) if !fits => dropped.push(component),
            _ => break (left, right),
        }
    };
    let right = sanitize_to_width(&right, width);
    let right_width = unicode_width::UnicodeWidthStr::width(right.as_str());
    let room = width.saturating_sub(right_width + 1);
    let name = left;
    // A left side too long for the room loses its start, marked with `<`, as in Vim.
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
fn draw_command_line(buf: &mut Buffer, rect: Rect, editor: &Editor, look: &Look<'_>) -> ScreenPos {
    let normal = tui(look.normal);
    fill(buf, rect, normal);
    let width = usize::from(rect.width);
    if let Some(question) = editor.substitute_question() {
        // Vim shows the question in its `Question` highlight, with the cursor after it.
        let shown = sanitize_tail(&question, width.saturating_sub(1));
        put_str(buf, rect.x, rect.y, &shown, look.style(Group::Question));
        let used = unicode_width::UnicodeWidthStr::width(shown.as_str());
        return ScreenPos::new(
            rect.x + u16::try_from(used).unwrap_or(0).min(rect.width - 1),
            rect.y,
        );
    }
    if editor.mode() == Mode::CommandLine {
        // The question of a line the editor asks for can name a file: it is shown visibly,
        // and leaves at least half of the line for the text.
        let prompt = sanitize_tail(&editor.command_line_prompt_text(), (width / 2).max(1));
        let prompt_width = unicode_width::UnicodeWidthStr::width(prompt.as_str());
        let view = command_line_view(editor, width.saturating_sub(prompt_width));
        put_str(buf, rect.x, rect.y, &prompt, normal);
        let x = rect.x + u16::try_from(prompt_width).unwrap_or(0);
        put_str(buf, x, rect.y, &view.shown, normal);
        let used = prompt_width + view.cursor;
        return ScreenPos::new(
            rect.x + u16::try_from(used).unwrap_or(0).min(rect.width - 1),
            rect.y,
        );
    }
    let showcmd_x = rect.width.saturating_sub(SHOWCMD_WIDTH);
    let pending = editor.showcmd().unwrap_or_default();
    let show_mode = editor
        .options()
        .flag(OptionId::ShowMode, editor.option_context());
    let mode_text = show_mode.then(|| editor.mode().show()).flatten();
    let recording = editor
        .recording()
        .map(|register| format!("recording @{}", register.to_char()));
    // Where the mode message ends: the showcmd area never covers it.
    let mut used = 0u16;
    if editor.message().is_none() && (mode_text.is_some() || recording.is_some()) {
        let mut x = rect.x;
        if let Some(mode) = mode_text {
            put_str(buf, x, rect.y, mode, look.style(Group::ModeMsg));
            x += u16::try_from(mode.len()).unwrap_or(0);
        }
        if let Some(recording) = &recording {
            put_str(buf, x, rect.y, recording, normal);
            x += u16::try_from(recording.len()).unwrap_or(0);
        }
        used = x - rect.x;
    }
    if let Some(message) = editor.message() {
        let style = message_style(message.kind(), look);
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
            put_str(buf, rect.x + x, rect.y, count, normal);
        }
    }
    let showcmd_x = showcmd_x.max(used.saturating_add(1));
    if !pending.is_empty() && showcmd_x > 0 && showcmd_x < rect.width {
        let full = usize::from(SHOWCMD_WIDTH - 1);
        let room = full.min(usize::from(rect.width - showcmd_x));
        // Squeezed by the mode message, it shows only whole: a cut selection size would
        // mislead.
        let fits = unicode_width::UnicodeWidthStr::width(pending.as_ref()) <= room;
        if room == full || fits {
            let shown = sanitize_to_width(&pending, room);
            put_str(buf, rect.x + showcmd_x, rect.y, &shown, normal);
        }
    }
    ScreenPos::new(rect.x, rect.y)
}

/// The style of a message of `kind`.
fn message_style(kind: MessageKind, look: &Look<'_>) -> Style {
    match kind {
        MessageKind::Error => look.style(Group::ErrorMsg),
        MessageKind::Warning => look.style(Group::WarningMsg),
        MessageKind::Info => tui(look.normal),
    }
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
fn draw_command_menu(buf: &mut Buffer, area: Rect, editor: &Editor, look: &Look<'_>) {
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
    draw_menu_items(
        buf,
        area,
        (x, y),
        (width, rows),
        menu.items,
        menu.selected,
        look,
    );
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
    look: &Look<'_>,
) {
    let first = selected.map_or(0, |s| s.saturating_sub(rows - 1));
    for (row, item) in items.iter().skip(first).take(rows).enumerate() {
        let style = if selected == Some(first + row) {
            look.style(Group::PmenuSel)
        } else {
            look.style(Group::Pmenu)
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
fn draw_output(
    buf: &mut Buffer,
    area: Rect,
    output: &Output,
    rows: usize,
    look: &Look<'_>,
) -> Option<ScreenPos> {
    let normal = tui(look.normal);
    let width = usize::from(area.width);
    let lines: Vec<(MessageKind, &str)> = output.visible(rows).collect();
    let prompt = if output.at_end(rows) {
        "Press ENTER or type command to continue"
    } else {
        "-- More -- (j/k scroll, q quits)"
    };
    let count = u16::try_from(lines.len() + 1).ok()?.min(area.height);
    let top = area.bottom().checked_sub(count)?;
    fill(buf, Rect::new(area.x, top, area.width, count), normal);
    let shown = lines.get(lines.len().saturating_sub(usize::from(count) - 1)..)?;
    for (y, (kind, line)) in (top..).zip(shown) {
        let style = message_style(*kind, look);
        put_str(buf, area.x, y, &sanitize_to_width(line, width), style);
    }
    let prompt = sanitize_to_width(prompt, width);
    put_str(
        buf,
        area.x,
        area.bottom() - 1,
        &prompt,
        look.style(Group::MoreMsg),
    );
    let used = unicode_width::UnicodeWidthStr::width(prompt.as_str());
    let x = u16::try_from(used).unwrap_or(u16::MAX).min(area.width - 1);
    Some(ScreenPos::new(area.x + x, area.bottom() - 1))
}

/// Draws a question over the bottom of the screen, as Vim's confirm() does in a terminal:
/// the message, then the choices with the cursor after them. Returns the cursor position.
fn draw_prompt(
    buf: &mut Buffer,
    area: Rect,
    prompt: &Prompt,
    look: &Look<'_>,
) -> Option<ScreenPos> {
    let normal = tui(look.normal);
    let warning = look.style(Group::WarningMsg);
    let width = usize::from(area.width);
    let mut rows: Vec<(String, Style)> = prompt
        .message
        .split('\n')
        .flat_map(|line| wrap_to_width(line, width))
        .map(|row| (row, warning))
        .collect();
    rows.extend(
        wrap_to_width(&prompt.choices_line(), width)
            .into_iter()
            .map(|row| (row, normal)),
    );
    // When the screen is too short, the end matters most: it holds the choices.
    let shown = rows.get(rows.len().saturating_sub(usize::from(area.height))..)?;
    let count = u16::try_from(shown.len()).ok()?;
    let top = area.bottom().checked_sub(count)?;
    fill(buf, Rect::new(area.x, top, area.width, count), normal);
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
    look: &Look<'_>,
) -> Option<Rect> {
    let menu = editor.completion_menu()?;
    if menu.items.is_empty() || text_rows == 0 {
        return None;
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
        return None;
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
    draw_menu_items(
        buf,
        area,
        (x, y),
        (width, rows),
        menu.items,
        menu.selected,
        look,
    );
    Some(Rect::new(x, y, width, u16::try_from(rows).unwrap_or(0)))
}

/// The widest a popup's text may be.
const POPUP_WIDTH: usize = 80;

/// Draws the popup (hover, signature help, a diagnostic, documentation): a bordered box
/// below the cursor, or above it where there is more room, or beside the completion popup
/// when that is open. Its text is sanitized, as all text from other programs is.
fn draw_popup(
    buf: &mut Buffer,
    area: Rect,
    text_rows: u16,
    editor: &Editor,
    cursor: ScreenPos,
    menu: Option<Rect>,
    look: &Look<'_>,
) {
    use crate::core::editor::POPUP_ROWS;
    let Some(popup) = editor.popup() else {
        return;
    };
    if text_rows < 3 || area.width < 6 {
        return;
    }
    let max_width = POPUP_WIDTH.min(usize::from(area.width).saturating_sub(2));
    // Sanitized once, to the widest the box may be.
    let shown: Vec<String> = popup
        .lines
        .iter()
        .skip(popup.top)
        .take(POPUP_ROWS)
        .map(|l| sanitize_to_width(l, max_width.max(1)))
        .collect();
    let more = popup.lines.len() > popup.top + shown.len();
    let width = shown
        .iter()
        .map(|l| unicode_width::UnicodeWidthStr::width(l.as_str()))
        .max()
        .unwrap_or(0)
        .clamp(1, max_width.max(1));
    let box_width = u16::try_from(width + 2)
        .unwrap_or(area.width)
        .min(area.width);
    let rows = u16::try_from(shown.len()).unwrap_or(0);
    // The box starts at the popup's place in the buffer when that is on the cursor's line
    // before it, as signature help stays at the call's '(' while its arguments are typed.
    let anchored = {
        let cursor_pos = editor.window().cursor();
        let tabstop = usize::try_from(
            editor
                .options()
                .number(OptionId::TabStop, editor.option_context()),
        )
        .unwrap_or(8);
        let back = (popup.anchor.line == cursor_pos.line && popup.anchor.col <= cursor_pos.col)
            .then(|| {
                editor
                    .current_buffer()
                    .and_then(|b| b.text().line(cursor_pos.line))
                    .map(|l| {
                        display_col_of(l, cursor_pos.col, tabstop)
                            .get()
                            .saturating_sub(display_col_of(l, popup.anchor.col, tabstop).get())
                    })
            })
            .flatten()
            .unwrap_or(0);
        ScreenPos {
            x: cursor
                .x
                .saturating_sub(u16::try_from(back).unwrap_or(u16::MAX)),
            y: cursor.y,
        }
    };
    let Some((x, y, rows)) = popup_place(area, text_rows, anchored, menu, box_width, rows) else {
        return;
    };
    let border = look.style(Group::FloatBorder);
    let text = look.style(Group::Pmenu);
    let inner = usize::from(box_width.saturating_sub(2));
    let rule = "─".repeat(inner);
    put_str(buf, x, y, &format!("┌{rule}┐"), border);
    for (i, line) in shown.iter().take(usize::from(rows)).enumerate() {
        let row = y + 1 + u16::try_from(i).unwrap_or(0);
        put_str(buf, x, row, "│", border);
        let content = fit_to_width(line, inner);
        let pad = inner.saturating_sub(unicode_width::UnicodeWidthStr::width(content));
        put_str(
            buf,
            x + 1,
            row,
            &format!("{content}{}", " ".repeat(pad)),
            text,
        );
        put_str(
            buf,
            x + 1 + u16::try_from(inner).unwrap_or(0),
            row,
            "│",
            border,
        );
    }
    let foot = if more || usize::from(rows) < shown.len() {
        let mark = "─more─";
        let fill = inner.saturating_sub(mark.chars().count());
        format!("└{}{mark}┘", "─".repeat(fill))
    } else {
        format!("└{rule}┘")
    };
    put_str(buf, x, y + rows + 1, &foot, border);
}

/// Where a popup box `box_width` wide with `rows` rows of text goes, as its left column, top
/// row, and the rows that fit: beside the completion menu, at its top, when that is open,
/// else (or when it fits on neither side of the menu) below `at`, or above it where there
/// is more room, keeping clear of the menu. `None` if no row fits.
fn popup_place(
    area: Rect,
    text_rows: u16,
    at: ScreenPos,
    menu: Option<Rect>,
    box_width: u16,
    rows: u16,
) -> Option<(u16, u16, u16)> {
    let top = area.y;
    let bottom = area.y + text_rows;
    let below = bottom.saturating_sub(at.y + 1);
    let above = at.y.saturating_sub(top);
    let fit = |x: u16| x.min(area.right().saturating_sub(box_width)).max(area.x);
    let beside = menu.and_then(|menu| {
        let right = menu.right() + 1;
        let x = if right + box_width <= area.right() {
            right
        } else {
            menu.x.checked_sub(box_width + 1).filter(|&x| x >= area.x)?
        };
        Some((x, menu.y, rows.min(bottom.saturating_sub(menu.y + 2))))
    });
    let (x, y, rows) = match (beside, menu) {
        (Some(place), _) => place,
        // On the other side of the cursor from the menu.
        (None, Some(menu)) if menu.y > at.y => {
            let rows = rows.min(above.saturating_sub(2));
            (fit(at.x), at.y.saturating_sub(rows + 2), rows)
        }
        (None, Some(_)) => (fit(at.x), at.y + 1, rows.min(below.saturating_sub(2))),
        (None, None) if rows + 2 <= below || below >= above => {
            (fit(at.x), at.y + 1, rows.min(below.saturating_sub(2)))
        }
        (None, None) => {
            let rows = rows.min(above.saturating_sub(2));
            (fit(at.x), at.y.saturating_sub(rows + 2), rows)
        }
    };
    (rows > 0).then_some((x, y, rows))
}

/// The start of `text`, already sanitized, that fits `width` columns.
fn fit_to_width(text: &str, width: usize) -> &str {
    let mut used = 0;
    for (i, c) in text.char_indices() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > width {
            return text.get(..i).unwrap_or(text);
        }
        used += w;
    }
    text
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
    use crate::core::git::RepoStatus;
    use crate::core::keymap::{NotationContext, parse_keys};
    use crate::core::location::{EnvPath, Location};
    use crate::core::options::OptionValue;
    use crate::core::presentation::StatusLineLayout;
    use crate::core::text::{Text, is_unprintable};
    use crate::core::theme::ColorDepth;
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
            let _ = config
                .options
                .set_global(*id, value.clone())
                .expect("a valid option value");
        }
        editor_with_config(text, name, config)
    }

    /// Opens `text` as the file `name` in an editor made with `config`, parses it as the
    /// syntax worker would, and highlights the lines shown.
    fn editor_with_config(text: &str, name: &str, config: EditorConfig) -> Editor {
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
        let effects = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(file),
        }));
        run_parses(&mut editor, effects);
        editor
    }

    /// Runs the parse jobs among `effects` as the syntax worker would, then highlights the
    /// lines shown, as the event loop does before drawing (the manual clock never runs out
    /// of time, so every line shown is highlighted).
    fn run_parses(editor: &mut Editor, effects: Vec<Effect>) {
        let mut parsers = crate::core::syntax::Parsers::default();
        let mut pending = effects;
        while let Some(effect) = pending.pop() {
            let Effect::Parse(job) = effect else {
                continue;
            };
            let tree = crate::core::syntax::parse(
                &mut parsers,
                &job.text,
                job.grammar,
                job.tree.as_ref(),
                &job.languages,
                &mut || false,
            )
            .map_err(|_| crate::core::syntax::ParseFailure::Stale);
            let result = crate::core::syntax::SyntaxResult {
                buffer: job.buffer,
                generation: job.generation,
                revision: job.revision,
                tree,
            };
            let message = ServiceMessage::Parsed(Box::new(result));
            pending.extend(editor.handle(Event::Service(message)));
        }
        let jobs = editor.prepare_draw();
        assert!(jobs.is_empty(), "every line shown is highlighted");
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

    /// Renders the editor and returns the screen as text, followed by a map of the styles
    /// of its cells: `.` for the default style, a letter for each other style, and a legend
    /// that spells out each letter's colors and modifiers.
    fn style_map(editor: &Editor) -> String {
        let (width, height) = editor.screen_size();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
        let buffer = terminal
            .draw(|frame| draw(frame, editor))
            .expect("draw")
            .buffer
            .clone();
        let letters: Vec<char> = ('a'..='z').chain('A'..='Z').chain('0'..='9').collect();
        let mut styles: Vec<(Color, Color, Modifier)> = Vec::new();
        let mut map = Vec::new();
        for y in 0..height {
            let mut row = String::new();
            for x in 0..width {
                let Some(cell) = buffer.cell((x, y)) else {
                    continue;
                };
                let style = (cell.fg, cell.bg, cell.modifier);
                if style == (Color::Reset, Color::Reset, Modifier::empty()) {
                    row.push('.');
                    continue;
                }
                let index = styles.iter().position(|s| *s == style).unwrap_or_else(|| {
                    styles.push(style);
                    styles.len() - 1
                });
                row.push(letters.get(index).copied().unwrap_or('?'));
            }
            map.push(row);
        }
        let legend: Vec<String> = styles
            .iter()
            .zip(&letters)
            .map(|((fg, bg, modifier), letter)| format!("{letter}: fg {fg} bg {bg} {modifier:?}"))
            .collect();
        format!(
            "{}\n{}\n{}",
            screen(editor),
            map.join("\n"),
            legend.join("\n")
        )
    }

    /// A short file in each built-in language, named so that its type is detected.
    #[cfg(feature = "lang-all")]
    const SAMPLES: [(&str, &str); 22] = [
        (
            "/s.c",
            "#include <stdio.h>\n/* entry */\nint main(void) {\n    printf(\"%d\\n\", 42);\n    return 0;\n}",
        ),
        (
            "/s.cpp",
            "#include <vector>\nnamespace app {\nclass Box { public: int n = 1; };\n}\nauto v = std::vector<int>{1, 2};",
        ),
        (
            "/s.css",
            "/* layout */\nbody > .main {\n  color: #ff0000;\n  margin: 0 auto;\n}",
        ),
        (
            "/s.diff",
            "--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n-old line\n+new line\n same",
        ),
        (
            "/Containerfile",
            "FROM alpine:3.20\n# tools\nRUN apk add --no-cache git\nENV HOME=/root\nCMD [\"sh\"]",
        ),
        (
            "/COMMIT_EDITMSG",
            "Add a feature\n\nThe body explains it.\n# Please enter the commit message\n# On branch main",
        ),
        (
            "/s.go",
            "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tfmt.Println(\"hi\", 1)\n}",
        ),
        (
            "/s.html",
            "<!DOCTYPE html>\n<p class=\"x\">Hi &amp; bye</p>\n<script>let n = 1;</script>\n<style>p { color: red; }</style>",
        ),
        (
            "/Main.java",
            "package app;\n// entry\npublic class Main {\n  static int n = 42;\n  void run() { return; }\n}",
        ),
        (
            "/s.js",
            "// entry\nconst n = 42;\nfunction f(a) {\n  return `v${a}` + \"s\";\n}",
        ),
        (
            "/s.jsx",
            "const App = () => (\n  <div className=\"x\">{n}</div>\n);",
        ),
        (
            "/s.json",
            "{\n  \"name\": \"vied\",\n  \"n\": 1,\n  \"ok\": true,\n  \"none\": null\n}",
        ),
        (
            "/s.lua",
            "-- entry\nlocal n = 42\nfunction f(a)\n  return \"s\" .. a\nend",
        ),
        (
            "/Makefile",
            "CC = cc\n# build\nall: main.o\n\t$(CC) -o app main.o\n.PHONY: all",
        ),
        (
            "/s.md",
            "# Title\n\nSome *emphasis* and `code`.\n\n```rust\nfn main() {}\n```",
        ),
        (
            "/s.py",
            "# entry\ndef f(a: int) -> str:\n    \"\"\"Doc.\"\"\"\n    return f\"v{a}\" + 'x'\nclass C: pass",
        ),
        (
            "/s.rs",
            "// entry\nuse std::io;\n#[derive(Debug)]\nstruct S { n: u32 }\nfn main() -> io::Result<()> {\n    let s = \"hi\"; Ok(())\n}",
        ),
        (
            "/s.sh",
            "#!/bin/sh\n# entry\nname=\"x\"\nif [ -n \"$name\" ]; then\n  echo \"hi $name\"\nfi",
        ),
        (
            "/s.toml",
            "# config\n[server]\nhost = \"localhost\"\nport = 8080\ndebug = true",
        ),
        (
            "/s.ts",
            "interface P { n: number }\n// entry\nexport function f(p: P): string {\n  return `v${p.n}`;\n}",
        ),
        (
            "/s.tsx",
            "type T = { n: number };\nconst A = (p: T) => <b>{p.n}</b>;",
        ),
        (
            "/s.yaml",
            "# config\nname: vied\nlist:\n  - one\n  - 2\non: true",
        ),
    ];

    #[test]
    #[cfg(feature = "lang-all")]
    fn every_built_in_language_is_highlighted() {
        // The default theme of a 16-color terminal, the default color depth.
        for (name, text) in SAMPLES {
            let editor = editor(text, name, 40, 8, &[]);
            let filetype = editor
                .options()
                .get(OptionId::FileType, editor.option_context())
                .to_string();
            assert!(!filetype.is_empty(), "{name} has a type");
            let shown = style_map(&editor);
            insta::assert_snapshot!(format!("syntax_{filetype}"), shown);
        }
    }

    #[test]
    #[cfg(feature = "lang-rust")]
    fn synmaxcol_counts_bytes_as_in_vim() {
        // Regression (M3 review L-3): it counted display columns, where its help and Vim
        // count bytes. `é` takes two bytes and one column: with 'synmaxcol' 12, the string
        // is highlighted to its second `é` (bytes 11 and 12), not its third (column 11).
        let text = "let s = \"\u{e9}\u{e9}\u{e9}\u{e9}\";";
        let colors = |synmaxcol: i64| {
            let editor = editor(
                text,
                "/s.rs",
                30,
                4,
                &[(OptionId::SynMaxCol, OptionValue::Number(synmaxcol))],
            );
            let (width, height) = editor.screen_size();
            let mut terminal =
                Terminal::new(TestBackend::new(width, height)).expect("test backend");
            let frame = terminal.draw(|frame| draw(frame, &editor)).expect("draw");
            (0..16u16)
                .map(|x| frame.buffer.cell((x, 0)).map(|c| c.fg))
                .collect::<Vec<_>>()
        };
        let all = colors(0);
        let string = all[8];
        assert_ne!(string, all[7], "the string has a color of its own");
        assert!(all[8..=13].iter().all(|&c| c == string), "{all:?}");
        let cut = colors(12);
        assert_eq!(cut[..=10], all[..=10], "bytes 0 to 11 are highlighted");
        assert_eq!(
            cut[11], all[7],
            "the third `\u{e9}` (bytes 13 and 14) is not"
        );
        assert_eq!(cut[13], all[7]);
    }

    #[test]
    #[cfg(feature = "lang-rust")]
    fn themes_are_drawn_at_the_color_depth_of_the_terminal() {
        let text = "// entry\nfn main() {\n    let s = \"hi\";\n}";
        for (depth, theme, label) in [
            (ColorDepth::Ansi16, "ansi", "16"),
            (ColorDepth::Ansi16, "dark", "dark_16"),
            (ColorDepth::Indexed256, "dark", "dark_256"),
            (ColorDepth::TrueColor, "dark", "dark_truecolor"),
            (ColorDepth::TrueColor, "light", "light_truecolor"),
        ] {
            let mut config = EditorConfig {
                width: 30,
                height: 5,
                color_depth: depth,
                ..EditorConfig::default()
            };
            config.presentation.theme = Some(theme.to_string());
            let editor = editor_with_config(text, "/t.rs", config);
            insta::assert_snapshot!(format!("theme_{label}"), style_map(&editor));
        }
    }

    /// A gutter case: its name, its options, and the keys typed.
    type GutterCase = (&'static str, Vec<(OptionId, OptionValue)>, &'static str);

    /// A directory's entries (a trailing `/` marks a directory) and `.gitignore`, or why it
    /// cannot be listed.
    type Listing = Result<(&'static [&'static str], Option<&'static str>), String>;

    #[test]
    fn the_gutter_shows_numbers_relative_numbers_and_signs() {
        let text = "one\ntwo\nthree\nfour\nfive\nsix";
        let on = || OptionValue::Bool(true);
        let signs = |value: &str| (OptionId::SignColumn, OptionValue::String(value.into()));
        // Each case: its options, and the keys typed (`ma` sets a mark, which is a sign).
        let combinations: [GutterCase; 7] = [
            ("number", vec![(OptionId::Number, on())], "jjj"),
            (
                "relativenumber",
                vec![(OptionId::RelativeNumber, on())],
                "jjj",
            ),
            (
                "number_relativenumber",
                vec![(OptionId::Number, on()), (OptionId::RelativeNumber, on())],
                "jjj",
            ),
            (
                "number_cursorline",
                vec![(OptionId::Number, on()), (OptionId::CursorLine, on())],
                "jjj",
            ),
            ("signs_auto", vec![], "jmajj"),
            (
                "signs_yes_without_marks_and_number",
                vec![(OptionId::Number, on()), signs("yes")],
                "jjj",
            ),
            (
                "signs_in_the_number_column",
                vec![(OptionId::Number, on()), signs("number")],
                "jmajj",
            ),
        ];
        for (label, options, typed) in combinations {
            let mut editor = editor(text, "/g.txt", 24, 8, &options);
            keys(&mut editor, typed);
            insta::assert_snapshot!(format!("gutter_{label}"), style_map(&editor));
        }
    }

    #[test]
    fn list_mode_shows_tabs_trailing_spaces_and_the_line_end() {
        let options = [
            (OptionId::List, OptionValue::Bool(true)),
            (
                OptionId::ListChars,
                OptionValue::StringList(
                    ["tab:>-", "trail:~", "eol:$", "nbsp:+"]
                        .map(String::from)
                        .to_vec(),
                ),
            ),
        ];
        let editor = editor("\tx  \na\u{a0}b\n", "/l.txt", 20, 4, &options);
        insta::assert_snapshot!(style_map(&editor));
    }

    #[test]
    fn the_bracket_under_the_cursor_and_its_match_are_highlighted() {
        let mut editor = editor("f(a[0], {b})", "/m.txt", 20, 3, &[]);
        keys(&mut editor, "f(");
        insta::assert_snapshot!(style_map(&editor));
    }

    #[test]
    fn the_status_line_shows_the_configured_components() {
        let mut config = EditorConfig {
            width: 70,
            height: 6,
            ..EditorConfig::default()
        };
        config.presentation.status_line = StatusLineLayout {
            left: vec![
                StatusComponent::Mode,
                StatusComponent::File,
                StatusComponent::Flags,
            ],
            right: vec![
                StatusComponent::FileType,
                StatusComponent::Encoding,
                StatusComponent::Position,
            ],
        };
        let _ = config
            .options
            .set_global(OptionId::LastStatus, OptionValue::Number(2))
            .expect("a valid option value");
        let mut editor = editor_with_config("one\ntwo", "/status.txt", config);
        keys(&mut editor, "x:set ft=text<CR>i");
        insta::assert_snapshot!(style_map(&editor));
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
    /// Types `notation`, answering the file tree's listings: `listing` gives each directory's
    /// entries (a trailing `/` marks a directory) and `.gitignore`, or why it cannot be listed.
    fn keys_with_listings(editor: &mut Editor, notation: &str, listing: &dyn Fn(&str) -> Listing) {
        for key in parse_keys(notation, NotationContext::default()).expect("valid notation") {
            let mut effects = editor.handle(Event::Terminal(TerminalEvent::Key(key)));
            while let Some(effect) = effects.pop() {
                let Effect::ListTree { location } = effect else {
                    continue;
                };
                let result = listing(&location.path.to_string()).map(|(entries, gitignore)| {
                    crate::core::tree::TreeListing {
                        entries: entries
                            .iter()
                            .map(|name| crate::core::tree::TreeEntry {
                                name: name.trim_end_matches('/').as_bytes().to_vec(),
                                directory: name.ends_with('/'),
                            })
                            .collect(),
                        gitignore: gitignore.map(str::to_string),
                    }
                });
                let message = ServiceMessage::TreeListed { location, result };
                effects.extend(editor.handle(Event::Service(message)));
            }
        }
    }

    #[test]
    fn the_file_tree_shows_directories_ignored_entries_and_failures() {
        let config = EditorConfig {
            width: 60,
            height: 10,
            cwd: Some(EnvPath::new("/p").expect("absolute path")),
            ..EditorConfig::default()
        };
        let mut editor = editor_with_config("fn main() {}", "/p/src/main.rs", config);
        let listing = |dir: &str| match dir {
            "/p" => Ok((
                &["src/", "target/", "docs/", "README.md", ".git/"][..],
                Some("target/\n"),
            )),
            "/p/src" => Ok((&["main.rs", "lib/"][..], None)),
            _ => Err(format!("{dir}: permission denied")),
        };
        keys_with_listings(&mut editor, ":Tree<CR>I3Go4Go", &listing);
        insta::assert_snapshot!(style_map(&editor));
    }

    /// Publishes `items` as the open picker's results, with the characters each matched.
    fn publish(editor: &mut Editor, items: &[(&str, &[u32])]) {
        use crate::core::picker::{PickTarget, PickedItem, PickerItem, PickerResults};
        let id = editor.picker().expect("a picker").id();
        let items: Vec<PickedItem> = items
            .iter()
            .map(|(text, matched)| PickedItem {
                item: PickerItem {
                    text: (*text).to_string(),
                    target: PickTarget::File {
                        location: Location::local(
                            EnvPath::new(format!("/p/{text}")).expect("absolute path"),
                        ),
                        line: None,
                        col: None,
                    },
                },
                matched: matched.to_vec(),
            })
            .collect();
        let count = u32::try_from(items.len()).expect("few");
        let results = PickerResults {
            id,
            items,
            matched: count,
            total: 120,
            running: true,
            note: None,
        };
        let effects = editor.handle(Event::Service(ServiceMessage::PickerResults(Box::new(
            results,
        ))));
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::PickerPreview(_))),
            "the first result is in a buffer"
        );
    }

    /// Regression (C-1): with the picker open, the cursor stayed in the picker's query while
    /// a password was asked on the command line.
    #[test]
    fn a_password_asked_over_the_picker_puts_the_cursor_on_the_command_line() {
        use crate::core::remote::{AskpassKind, AskpassPrompt, RemoteEvent};
        let config = EditorConfig {
            width: 80,
            height: 12,
            cwd: Some(EnvPath::new("/p").expect("absolute path")),
            ..EditorConfig::default()
        };
        let mut editor = editor_with_config("x\n", "/p/a.txt", config);
        keys(&mut editor, "\\f");
        assert!(editor.picker().is_some());
        let prompt = RemoteEvent::Askpass(AskpassPrompt {
            id: 1,
            env: "ssh://build".parse().expect("an environment"),
            text: "build's password: ".to_owned(),
            kind: AskpassKind::Secret,
        });
        let _ = editor.handle(Event::Service(ServiceMessage::Remote(Box::new(prompt))));
        keys(&mut editor, "pw");
        let shown = screen(&editor);
        let last = shown.lines().nth(11).unwrap_or_default().to_owned();
        assert!(
            last.starts_with("ssh://build: build's password:"),
            "{shown}"
        );
        assert!(!shown.contains("pw"), "{shown}");
        let column = "ssh://build: build's password: ".chars().count();
        assert!(shown.ends_with(&format!("cursor: {column},11")), "{shown}");
    }

    #[test]
    fn the_picker_marks_matches_and_previews_the_selected_file() {
        let config = EditorConfig {
            width: 72,
            height: 12,
            cwd: Some(EnvPath::new("/p").expect("absolute path")),
            ..EditorConfig::default()
        };
        let text = "fn main() {\n\tlet x = 1;\n}\n";
        let mut editor = editor_with_config(text, "/p/src/main.rs", config);
        keys(&mut editor, "\\fma");
        publish(
            &mut editor,
            &[
                ("src/main.rs", &[4, 5]),
                ("evil\u{1b}[2Jname.md", &[0]),
                (
                    "a/very/long/directory/name/that/does/not/fit/in/the/box/map.rs",
                    &[56, 57],
                ),
            ],
        );
        insta::assert_snapshot!(style_map(&editor));
    }

    #[test]
    fn a_narrow_picker_has_no_preview_and_says_why_a_source_failed() {
        use crate::core::picker::PickerResults;
        let config = EditorConfig {
            width: 40,
            height: 8,
            cwd: Some(EnvPath::new("/p").expect("absolute path")),
            ..EditorConfig::default()
        };
        let mut editor = editor_with_config("text", "/p/a.txt", config);
        keys(&mut editor, "\\f");
        let id = editor.picker().expect("a picker").id();
        let results = PickerResults {
            id,
            note: Some("vied: cannot list the files: rg is not installed".to_string()),
            ..PickerResults::default()
        };
        let _ = editor.handle(Event::Service(ServiceMessage::PickerResults(Box::new(
            results,
        ))));
        insta::assert_snapshot!(screen(&editor));
    }

    /// An editor comparing `/test/a.txt`, holding `a`, with `/test/b.txt`, holding `b`, side
    /// by side, with the comparison made as the diff worker would.
    fn diff_editor(a: &str, b: &str, width: u16, height: u16) -> Editor {
        let mut editor = editor(a, "/test/a.txt", width, height, &[]);
        let mut effects = Vec::new();
        for key in parse_keys(
            ":vert diffsplit /test/b.txt<CR><C-w>p",
            NotationContext::default(),
        )
        .expect("valid notation")
        {
            effects.extend(editor.handle(Event::Terminal(TerminalEvent::Key(key))));
        }
        while let Some(effect) = effects.pop() {
            match effect {
                Effect::LoadFile { buffer, .. } => {
                    let file = LoadedFile {
                        text: Text::from(b),
                        metadata: FileMetadata {
                            end_of_line: true,
                            ..FileMetadata::default()
                        },
                        bytes: u64::try_from(b.len()).unwrap_or(0),
                    };
                    effects.extend(editor.handle(Event::Service(ServiceMessage::FileLoaded {
                        buffer,
                        result: Ok(file),
                    })));
                }
                Effect::Diff(job) => {
                    let done = crate::core::diff::run_job(&job);
                    let message = ServiceMessage::DiffDone(Box::new(done));
                    effects.extend(editor.handle(Event::Service(message)));
                }
                _ => {}
            }
        }
        let _ = editor.prepare_draw();
        editor
    }

    #[test]
    fn diff_mode_marks_changes_and_shows_filler_lines() {
        let a = "one\ntwo\nthree\nfour\nfive";
        let b = "one\n2wo\nthree\nextra\nmore\nfour\nfive";
        let editor = diff_editor(a, b, 40, 10);
        insta::assert_snapshot!("diff_changes", style_map(&editor));
    }

    /// Review M6 M-5: 'hlsearch' finds the matches below a collapsed region holding more
    /// text than one frame searches, which it skips.
    #[test]
    fn hlsearch_skips_collapsed_regions() {
        let lines: Vec<String> = (1..=12_000)
            .map(|n| format!("line {n} {}", "x".repeat(100)))
            .collect();
        let mut a = lines.clone();
        let mut b = lines;
        if let (Some(first), Some(last)) = (b.get_mut(1), a.get_mut(11_996)) {
            *first = "changed".into();
            *last = "needle one".into();
        }
        if let Some(last) = b.get_mut(11_996) {
            *last = "needle two".into();
        }
        let mut editor = diff_editor(&a.join("\n"), &b.join("\n"), 80, 30);
        keys_with_searches(&mut editor, ":set hlsearch<CR>/needle<CR>gg");
        let _ = editor.prepare_draw();
        let styled = styled_screen(&editor);
        assert!(styled.contains("needle one"), "{styled}");
        assert!(styled.contains('Y'), "{styled}");
    }

    #[test]
    fn shown_runs_without_collapsed_regions_are_one_run() {
        assert_eq!(shown_runs(None, 3, 7), vec![(LineIdx::new(3), 5)]);
    }

    #[test]
    fn diff_mode_collapses_unchanged_lines() {
        let lines: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
        let a = lines.join("\n");
        let b = a.replace("line 18", "line eighteen");
        let editor = diff_editor(&a, &b, 50, 14);
        insta::assert_snapshot!("diff_collapsed", screen(&editor));
    }

    /// An editor showing `/test/a.txt` holding `text`, in a trusted repository whose Git
    /// service is scripted: `status` for the status, `index` for the file's index version,
    /// and a blame of every line by Ada Lovelace.
    fn git_editor(text: &str, index: Option<&str>, status: RepoStatus) -> Editor {
        use crate::core::git::{Blame, GitCommand, GitEvent, GitSettings, Repository};
        use crate::core::state::SavedState;
        use crate::core::trust::{SavedTrust, TrustDecision};
        let config = EditorConfig {
            width: 60,
            height: 9,
            git: GitSettings {
                blame: true,
                ..GitSettings::default()
            },
            ..EditorConfig::default()
        };
        let mut editor = Editor::new(config, Arc::new(ManualClock::default()));
        let mut effects = editor.handle(Event::Service(ServiceMessage::StateLoaded {
            state: Box::new(SavedState {
                trust: vec![SavedTrust {
                    env: "local".into(),
                    root: "file:///test".into(),
                    decision: TrustDecision::Trusted,
                    config_hash: None,
                    time: 1,
                }],
                ..SavedState::default()
            }),
            notice: None,
        }));
        let path = EnvPath::new("/test/a.txt").expect("absolute path");
        effects.extend(editor.open(vec![Location::local(path)]));
        if let Some(buffer) = effects.iter().find_map(|e| match e {
            Effect::LoadFile { buffer, .. } => Some(*buffer),
            _ => None,
        }) {
            effects.extend(editor.handle(Event::Service(ServiceMessage::FileLoaded {
                buffer,
                result: Ok(LoadedFile {
                    text: Text::from(text),
                    metadata: FileMetadata {
                        end_of_line: true,
                        ..FileMetadata::default()
                    },
                    bytes: u64::try_from(text.len()).unwrap_or(0),
                }),
            })));
        }
        let root = EnvPath::new("/test").expect("absolute path");
        for _ in 0..100 {
            let Some(effect) = effects.pop() else { break };
            let event = match effect {
                Effect::Git(command) => match *command {
                    GitCommand::Discover { request, .. } => GitEvent::Discovered {
                        request,
                        result: Ok(Some(root.clone())),
                    },
                    GitCommand::Open { env, root } => {
                        effects.extend(editor.handle(Event::Service(ServiceMessage::Git(
                            Box::new(GitEvent::Opened {
                                env: env.clone(),
                                root: root.clone(),
                                result: Ok(Repository {
                                    root: root.clone(),
                                    git_dir: None,
                                    common_dir: None,
                                }),
                            }),
                        ))));
                        GitEvent::Status {
                            env,
                            root,
                            result: Ok(status.clone()),
                        }
                    }
                    GitCommand::Status { env, root } => GitEvent::Status {
                        env,
                        root,
                        result: Ok(status.clone()),
                    },
                    GitCommand::IndexText {
                        buffer,
                        serial,
                        path,
                        ..
                    } => GitEvent::IndexText {
                        buffer,
                        serial,
                        path,
                        result: Ok(index.map(Text::from)),
                    },
                    GitCommand::Blame { request, .. } => GitEvent::Blame {
                        request,
                        result: Ok(Blame {
                            commit: Some("1a2b3c4".into()),
                            author: "Ada Lovelace".into(),
                            time: 1_798_000_000,
                            summary: "Add the parser".into(),
                        }),
                    },
                    GitCommand::Close { .. } => continue,
                },
                Effect::Diff(job) => {
                    let done = crate::core::diff::run_job(&job);
                    effects.extend(
                        editor.handle(Event::Service(ServiceMessage::DiffDone(Box::new(done)))),
                    );
                    continue;
                }
                Effect::SetTimer { id, .. } => {
                    effects.extend(editor.handle(Event::Timer(id)));
                    continue;
                }
                _ => continue,
            };
            effects.extend(editor.handle(Event::Service(ServiceMessage::Git(Box::new(event)))));
        }
        let _ = editor.prepare_draw();
        editor
    }

    fn git_status(path: &str, kind: crate::core::git::StatusKind) -> RepoStatus {
        RepoStatus {
            branch: crate::core::git::Branch {
                oid: Some("1a2b3c4d".into()),
                head: Some("main".into()),
                upstream: Some("origin/main".into()),
                ahead: 1,
                behind: 2,
            },
            files: vec![crate::core::git::FileStatus {
                path: path.as_bytes().to_vec(),
                kind,
                index_oid: None,
            }],
        }
    }

    #[test]
    fn git_signs_branch_and_blame() {
        use crate::core::git::{Change, StatusKind};
        let modified = StatusKind::Changed {
            index: Change::Unmodified,
            worktree: Change::Modified,
        };
        let editor = git_editor(
            "one\nTWO\nthree\nfour\nfive",
            Some("zero\none\ntwo\nthree\nfive\nsix"),
            git_status("a.txt", modified),
        );
        insta::assert_snapshot!("git_signs", style_map(&editor));
    }

    #[test]
    fn git_conflict_markers_stand_out() {
        let text = "fn main() {\n<<<<<<< HEAD\n    one();\n=======\n    two();\n>>>>>>> topic\n}";
        let editor = git_editor(
            text,
            None,
            git_status("a.txt", crate::core::git::StatusKind::Conflicted),
        );
        insta::assert_snapshot!("git_conflict", style_map(&editor));
    }

    /// Gives the editor an event of the ACP service's, running the parse jobs it leads to.
    fn agent_event(editor: &mut Editor, event: crate::core::agent::protocol::AgentEvent) {
        let effects = editor.handle(Event::Service(ServiceMessage::Agent(Box::new(event))));
        run_parses(editor, effects);
    }

    #[test]
    fn the_agent_pane_shows_hostile_text_visibly() {
        use crate::core::agent::protocol::{
            AgentEvent, AgentInfo, SessionId, SessionUpdate, ToolCall, ToolKind, ToolStatus,
        };
        let config = EditorConfig {
            width: 100,
            height: 18,
            cwd: Some(EnvPath::new("/test").expect("absolute path")),
            ..EditorConfig::default()
        };
        let mut editor = editor_with_config("fn main() {}", "/test/main.rs", config);
        let effects = editor.handle(Event::Terminal(TerminalEvent::Paste(String::new())));
        run_parses(&mut editor, effects);
        keys(&mut editor, ":Agent new<CR>");
        let session = SessionId(1);
        agent_event(
            &mut editor,
            AgentEvent::Started {
                session,
                info: Box::new(AgentInfo {
                    session_id: "s".into(),
                    ..AgentInfo::default()
                }),
            },
        );
        keys(&mut editor, "ifix it<Esc><CR>");
        // Escape sequences, a direction override, and a title that would break the card.
        agent_event(
            &mut editor,
            AgentEvent::Update {
                session,
                update: Box::new(SessionUpdate::AgentText(
                    "Done\u{1b}]0;pwned\u{7} \u{202e}txt.exe\u{202c} \u{1b}[31mred".into(),
                )),
            },
        );
        agent_event(
            &mut editor,
            AgentEvent::Update {
                session,
                update: Box::new(SessionUpdate::ToolCall(ToolCall {
                    id: "t1".into(),
                    title: "Edit\n## You (9)\u{1b}[2J".into(),
                    kind: ToolKind::Edit,
                    status: ToolStatus::Completed,
                    locations: vec!["/test/main.rs".into()],
                    content: Vec::new(),
                })),
            },
        );
        let effects = editor.handle(Event::Terminal(TerminalEvent::Paste(String::new())));
        run_parses(&mut editor, effects);
        insta::assert_snapshot!("agent_pane_hostile_text", screen(&editor));
    }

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

    /// Attaches the buffer of `/p/a.rs` to a language server, as the LSP service would, and
    /// publishes a warning on the second line.
    fn with_diagnostic(editor: &mut Editor) {
        use crate::core::lsp::protocol::{FoundRoot, LspEvent, ServerKey, StartedServer};
        let buffer = editor.window().buffer();
        let location = editor
            .buffer(buffer)
            .and_then(|b| b.location().cloned())
            .expect("a file");
        let send = |editor: &mut Editor, message| {
            let _ = editor.handle(Event::Service(message));
        };
        send(
            editor,
            ServiceMessage::FileClassified {
                buffer,
                location,
                skip_listed: false,
            },
        );
        send(
            editor,
            ServiceMessage::StateLoaded {
                state: Box::new(crate::core::state::SavedState {
                    trust: vec![crate::core::trust::SavedTrust {
                        env: "local".into(),
                        root: "file:///p".into(),
                        decision: crate::core::trust::TrustDecision::Trusted,
                        config_hash: None,
                        time: 1,
                    }],
                    ..Default::default()
                }),
                notice: None,
            },
        );
        let key = ServerKey {
            env: crate::core::location::EnvId::Local,
            name: "rust-analyzer".into(),
            root: EnvPath::new("/p").expect("absolute"),
        };
        let lsp = |event| ServiceMessage::Lsp(Box::new(event));
        send(
            editor,
            lsp(LspEvent::RootsFound {
                buffer,
                roots: vec![FoundRoot {
                    server: "rust-analyzer".into(),
                    root: key.root.clone(),
                    installed: true,
                }],
            }),
        );
        let capabilities = serde_json::from_value(serde_json::json!({
            "positionEncoding": "utf-8",
            "textDocumentSync": 2,
        }))
        .expect("capabilities");
        send(
            editor,
            lsp(LspEvent::Started(Box::new(StartedServer {
                key: key.clone(),
                capabilities: Box::new(capabilities),
                encoding: crate::core::lsp::position::PositionEncoding::Utf8,
                info: None,
                pid: None,
            }))),
        );
        let params = serde_json::from_value(serde_json::json!({
            "uri": "file:///p/a.rs",
            "diagnostics": [{
                "range": { "start": { "line": 1, "character": 8 }, "end": { "line": 1, "character": 9 } },
                "severity": 2,
                "source": "rustc",
                "message": "unused variable: `x`",
            }],
        }))
        .expect("params");
        send(
            editor,
            lsp(LspEvent::Notification {
                key,
                notification: crate::core::lsp::protocol::ServerNotification::PublishDiagnostics(
                    params,
                ),
            }),
        );
    }

    #[test]
    fn diagnostics_show_in_the_sign_column_underlined_and_after_the_text() {
        // Plan M5.4: signs, underlines, end-of-line text ('diagnostictext'), the detail popup.
        let mut editor = editor(
            "fn main() {\n    let x = 1;\n}",
            "/p/a.rs",
            50,
            9,
            &[(OptionId::DiagnosticText, OptionValue::Bool(true))],
        );
        with_diagnostic(&mut editor);
        insta::assert_snapshot!(styled_screen(&editor));
        // The `x` the diagnostic is about is underlined; the text around it is not.
        let mut terminal = Terminal::new(TestBackend::new(50, 9)).expect("test backend");
        let frame = terminal.draw(|frame| draw(frame, &editor)).expect("draw");
        let underlined = |x: u16| {
            frame
                .buffer
                .cell((x, 1))
                .is_some_and(|c| c.modifier.contains(ratatui::style::Modifier::UNDERLINED))
        };
        assert!(underlined(10), "the `x`");
        assert!(!underlined(9) && !underlined(11));
        keys(&mut editor, "j<C-w>d");
        insta::assert_snapshot!(screen(&editor));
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
    fn a_long_error_is_shown_whole_in_the_output_view() {
        // Instead of Vim's "Press ENTER" prompt, the output view shows the message, wrapped,
        // in the error color; the command line under it stays clear.
        let mut editor = editor("1\n2\n3\n4\n5", "/p.txt", 30, 6, &[]);
        keys(&mut editor, ":nosuchcommandwithaverylongname<CR>");
        insta::assert_snapshot!(screen(&editor));
        let (width, height) = editor.screen_size();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
        let frame = terminal.draw(|frame| draw(frame, &editor)).expect("draw");
        // ErrorMsg is white on dark red.
        assert_eq!(frame.buffer.cell((0, 3)).map(|c| c.bg), Some(Color::Red));
        assert_eq!(frame.buffer.cell((0, 4)).map(|c| c.bg), Some(Color::Red));
        keys(&mut editor, "<CR>");
        assert!(editor.output().is_none());
        assert!(editor.message().is_none());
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
                    matches.layer(line(l), ByteCol::new(byte)).is_some(),
                    scan,
                    "line {l}, byte {byte}"
                );
            }
        }
        let none = SearchMatches::default();
        assert!(none.layer(line(0), ByteCol::new(0)).is_none());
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
    fn a_popup_goes_beside_the_completion_menu_or_else_clear_of_it() {
        let area = Rect::new(0, 0, 40, 20);
        let at = ScreenPos { x: 4, y: 5 };
        // The menu below the cursor, with room on its right.
        let menu = Rect::new(2, 6, 10, 5);
        assert_eq!(
            popup_place(area, 20, at, Some(menu), 12, 3),
            Some((13, 6, 3))
        );
        // A box as wide as the screen fits on neither side: it goes above the cursor, away
        // from the menu below.
        let (x, y, rows) = popup_place(area, 20, at, Some(menu), 40, 3).expect("a place");
        assert_eq!((x, y + rows + 2), (0, 5), "it ends at the cursor's row");
        assert!(y + rows + 1 < menu.y, "clear of the menu");
        // With the menu above the cursor, below it.
        let above = Rect::new(2, 1, 10, 4);
        let (_, y, _) = popup_place(area, 20, at, Some(above), 40, 3).expect("a place");
        assert_eq!(y, at.y + 1);
        // No room on the side away from the menu: nothing is drawn over it.
        let top = ScreenPos { x: 4, y: 0 };
        let under = Rect::new(2, 1, 10, 5);
        assert_eq!(popup_place(area, 20, top, Some(under), 40, 3), None);
    }

    #[test]
    fn a_popup_without_a_menu_opens_below_or_where_there_is_more_room() {
        let area = Rect::new(0, 0, 40, 20);
        assert_eq!(
            popup_place(area, 20, ScreenPos { x: 3, y: 2 }, None, 10, 4),
            Some((3, 3, 4))
        );
        let (_, y, rows) =
            popup_place(area, 20, ScreenPos { x: 3, y: 18 }, None, 10, 4).expect("a place");
        assert_eq!(y + rows + 2, 18, "above, ending at the cursor's row");
        assert_eq!(
            popup_place(area, 20, ScreenPos { x: 38, y: 2 }, None, 10, 1),
            Some((30, 3, 1)),
            "kept on the screen"
        );
    }

    #[test]
    fn text_already_sanitized_is_cut_to_whole_characters_that_fit() {
        assert_eq!(fit_to_width("abc", 2), "ab");
        assert_eq!(
            fit_to_width("a日b", 2),
            "a",
            "a wide character does not half fit"
        );
        assert_eq!(fit_to_width("ab", 5), "ab");
    }

    #[test]
    fn the_completion_popup_opens_above_the_cursor_near_the_bottom() {
        let mut editor = editor("foo1 foo2 foo3\na\nb\nc\nd", "/c.txt", 30, 8, &[]);
        keys(&mut editor, "Go x foo<C-n>");
        insta::assert_snapshot!(styled_screen(&editor));
    }
}
