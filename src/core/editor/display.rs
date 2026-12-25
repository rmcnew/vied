//! What the screen shows besides the text (design §8.2, §8.3, §8.5, plan M3.5, M3.6): the
//! gutter with its signs and line numbers, the bracket matching the cursor's, the terminal's
//! title, and the cursor's shape.

use crate::core::theme::Group;
use std::borrow::Cow;

use crate::core::buffer::BufferId;
use crate::core::edit::{Mode, VisualKind};
use crate::core::layout::Window;
use crate::core::options::{OptionId, OptionValue};
use crate::core::text::{ByteCol, LineIdx, Position, cell_at, display_col_of};

use super::{END_OF_LINE, Editor};

/// Width of the sign column (`:help 'signcolumn'`).
pub const SIGN_WIDTH: usize = 2;

/// The widest title written to the terminal, whatever 'titlelen' allows (design G25).
const TITLE_MAX_WIDTH: usize = 256;

/// The most bytes searched for a matching bracket, so that a huge line never slows a frame.
const MATCH_PAREN_BYTES: usize = 100_000;

/// The columns at the left of a window's text (`:help 'number'`, `:help 'signcolumn'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Gutter {
    /// Width of the sign column: 0 or [`SIGN_WIDTH`].
    pub signs: usize,
    /// Width of the number column, with the space after the number; 0 without one.
    pub numbers: usize,
    /// 'number' is set: lines show their numbers.
    pub absolute: bool,
    /// 'relativenumber' is set: lines show their distance from the cursor's.
    pub relative: bool,
    /// Signs are shown in the number column ('signcolumn' is `number`).
    pub signs_in_numbers: bool,
}

impl Gutter {
    /// The whole width.
    #[must_use]
    pub fn width(&self) -> usize {
        self.signs + self.numbers
    }

    /// The label of `line` in the number column, as Vim shows it: its number, its distance
    /// from the cursor's line, or with both options the cursor's line's number at the left
    /// and the distances of the others; `None` without a number column.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::editor::Gutter;
    /// use vied::core::text::LineIdx;
    ///
    /// let gutter = Gutter { numbers: 4, absolute: true, relative: true, ..Gutter::default() };
    /// assert_eq!(gutter.label(LineIdx::new(9), LineIdx::new(9)).as_deref(), Some("10  "));
    /// assert_eq!(gutter.label(LineIdx::new(7), LineIdx::new(9)).as_deref(), Some("  2 "));
    /// ```
    #[must_use]
    pub fn label(&self, line: LineIdx, cursor: LineIdx) -> Option<String> {
        if self.numbers == 0 {
            return None;
        }
        let digits = self.numbers - 1;
        let distance = line.get().abs_diff(cursor.get());
        Some(match (self.absolute, self.relative) {
            (true, true) if distance == 0 => format!("{:<digits$} ", line.get() + 1),
            (_, true) => format!("{distance:>digits$} "),
            _ => format!("{:>digits$} ", line.get() + 1),
        })
    }
}

/// The characters list mode shows (`:help 'listchars'`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListChars {
    /// After the end of each line.
    pub eol: Option<char>,
    /// For a tab: the first character, the fill, and an optional last one; `None` shows a
    /// tab as `^I`.
    pub tab: Option<(char, char, Option<char>)>,
    /// For a space.
    pub space: Option<char>,
    /// Cycled through for two or more spaces in a row.
    pub multispace: Vec<char>,
    /// For leading spaces.
    pub lead: Option<char>,
    /// Cycled through for leading spaces.
    pub leadmultispace: Vec<char>,
    /// For trailing spaces.
    pub trail: Option<char>,
    /// At the right edge when the line goes on ('nowrap').
    pub extends: Option<char>,
    /// At the left edge when the line starts before it ('nowrap').
    pub precedes: Option<char>,
    /// For a non-breaking space.
    pub nbsp: Option<char>,
}

impl ListChars {
    /// Reads the items of 'listchars', which its validation has checked; an item that does
    /// not parse is skipped.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::editor::ListChars;
    ///
    /// let chars = ListChars::parse(&["tab:>-".to_string(), "trail:~".to_string()]);
    /// assert_eq!(chars.tab, Some(('>', '-', None)));
    /// assert_eq!(chars.trail, Some('~'));
    /// assert_eq!(chars.eol, None);
    /// ```
    #[must_use]
    pub fn parse(items: &[String]) -> ListChars {
        let mut chars = ListChars::default();
        for item in items {
            let Some((key, value)) = item.split_once(':') else {
                continue;
            };
            let value: Vec<char> = value.chars().collect();
            let one = value.first().copied().filter(|_| value.len() == 1);
            match key {
                "eol" => chars.eol = one,
                "space" => chars.space = one,
                "lead" => chars.lead = one,
                "trail" => chars.trail = one,
                "extends" => chars.extends = one,
                "precedes" => chars.precedes = one,
                "nbsp" => chars.nbsp = one,
                "multispace" => chars.multispace = value,
                "leadmultispace" => chars.leadmultispace = value,
                "tab" => {
                    chars.tab = match value.as_slice() {
                        [x, y] => Some((*x, *y, None)),
                        [x, y, z] => Some((*x, *y, Some(*z))),
                        _ => None,
                    };
                }
                _ => {}
            }
        }
        chars
    }

    /// The characters a tab `width` columns wide shows (`:help lcs-tab`).
    #[must_use]
    pub fn tab_cells(&self, width: usize) -> Option<impl Iterator<Item = char> + '_> {
        let (x, y, z) = self.tab?;
        Some((0..width).map(move |i| match z {
            Some(z) if i + 1 == width => z,
            _ if i == 0 => x,
            _ => y,
        }))
    }
}

/// The shape of the terminal cursor (design §8.5): Neovim's defaults for each mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CursorShape {
    /// A block: Normal, Visual, and Command-line modes.
    #[default]
    Block,
    /// A vertical bar: Insert mode.
    Bar,
    /// An underline: Replace mode and a pending `r`.
    Underline,
}

impl Editor {
    /// The characters list mode shows in `window`, or `None` when 'list' is off.
    #[must_use]
    pub fn list_chars(&self, window: &Window) -> Option<ListChars> {
        let context = self.window_option_context(window);
        if !self.options.flag(OptionId::List, context) {
            return None;
        }
        match self.options.get(OptionId::ListChars, context) {
            OptionValue::StringList(items) => Some(ListChars::parse(&items)),
            _ => Some(ListChars::default()),
        }
    }

    /// The gutter of `window` (`:help 'number'`, `:help 'relativenumber'`,
    /// `:help 'signcolumn'`).
    #[must_use]
    pub fn gutter(&self, window: &Window) -> Gutter {
        let context = self.window_option_context(window);
        let absolute = self.options.flag(OptionId::Number, context);
        let relative = self.options.flag(OptionId::RelativeNumber, context);
        let numbers = if absolute || relative {
            // Vim's number_width(): room for the largest number shown and a space.
            let largest = if absolute {
                self.buffers
                    .get(window.buffer())
                    .map_or(1, |b| b.text().len_lines())
            } else {
                window.height()
            };
            let width =
                usize::try_from(self.options.number(OptionId::NumberWidth, context)).unwrap_or(4);
            (largest.to_string().len() + 1).max(width)
        } else {
            0
        };
        let signcolumn = match self.options.get(OptionId::SignColumn, context) {
            OptionValue::String(value) => value,
            _ => String::new(),
        };
        let has_signs = || self.has_signs(window.buffer());
        let (signs, signs_in_numbers) = match signcolumn.as_str() {
            "yes" => (SIGN_WIDTH, false),
            "no" => (0, false),
            "number" if numbers > 0 => (0, true),
            _ if has_signs() => (SIGN_WIDTH, false),
            _ => (0, false),
        };
        Gutter {
            signs,
            numbers,
            absolute,
            relative,
            signs_in_numbers,
        }
    }

    /// Returns `true` if `buffer` has signs: lowercase marks, or uppercase marks in it.
    fn has_signs(&self, buffer: BufferId) -> bool {
        let Some(buf) = self.buffers.get(buffer) else {
            return false;
        };
        ('a'..='z').any(|letter| buf.marks().get(letter).is_some())
            || self
                .file_marks
                .iter()
                .take(26)
                .flatten()
                .any(|(b, _)| *b == buffer)
            || self.diagnostics(buffer).is_some()
            || self.has_git_signs(buffer)
    }

    /// The group of the sign of the worst diagnostic on `line`, if it has one.
    #[must_use]
    pub fn diagnostic_sign_group(&self, buffer: BufferId, line: LineIdx) -> Option<Group> {
        use crate::core::lsp::diagnostics::Severity;
        Some(match self.diagnostics(buffer)?.worst_on(line)? {
            Severity::Error => Group::DiagnosticError,
            Severity::Warning => Group::DiagnosticWarn,
            Severity::Info => Group::DiagnosticInfo,
            Severity::Hint => Group::DiagnosticHint,
        })
    }

    /// The most serious diagnostic that starts on `line`, as 'diagnostictext' shows it: its
    /// summary, and the group of its sign.
    #[must_use]
    pub fn diagnostic_text(&self, buffer: BufferId, line: LineIdx) -> Option<(String, Group)> {
        let all = self.diagnostics(buffer)?;
        let worst = all
            .on_line(line)
            .into_iter()
            .filter(|d| d.start.line == line)
            .min_by_key(|d| d.severity)?;
        let group = self.diagnostic_sign_group(buffer, line)?;
        Some((worst.summary(), group))
    }

    /// The parts of `line` (byte ranges, its length `len`) that diagnostics are about, with
    /// the group that underlines each; an empty range becomes the character at it. `out` is
    /// cleared first, so that one vector serves every line drawn.
    pub fn diagnostic_spans(
        &self,
        buffer: BufferId,
        line: LineIdx,
        len: usize,
        out: &mut Vec<(usize, usize, Group)>,
    ) {
        use crate::core::lsp::diagnostics::Severity;
        out.clear();
        let Some(all) = self.diagnostics(buffer) else {
            return;
        };
        for d in all.on_line(line) {
            let start = if d.start.line == line {
                d.start.col.get()
            } else {
                0
            };
            let end = if d.end.line == line {
                d.end.col.get()
            } else {
                len
            };
            let end = if end <= start {
                (start + 1).min(len.max(start + 1))
            } else {
                end
            };
            let group = match d.severity {
                Severity::Error => Group::DiagnosticUnderlineError,
                Severity::Warning => Group::DiagnosticUnderlineWarn,
                Severity::Info => Group::DiagnosticUnderlineInfo,
                Severity::Hint => Group::DiagnosticUnderlineHint,
            };
            out.push((start, end, group));
        }
    }

    /// The signs on the lines `first..=last` of `buffer`, for the sign column (design §8.2):
    /// the worst diagnostic on a line, else its change against the Git index (`+`, `~`, `_`,
    /// `‾`), else its marks, at most two, letters before capitals.
    #[must_use]
    pub fn signs(&self, buffer: BufferId, first: LineIdx, last: LineIdx) -> Vec<(LineIdx, String)> {
        let Some(buf) = self.buffers.get(buffer) else {
            return Vec::new();
        };
        let lower = ('a'..='z').filter_map(|letter| Some((buf.marks().get(letter)?, letter)));
        let upper = self
            .file_marks
            .iter()
            .zip('A'..='Z')
            .filter_map(|(mark, letter)| match mark {
                Some((b, pos)) if *b == buffer => Some((*pos, letter)),
                _ => None,
            });
        let diagnosed: Vec<(LineIdx, char)> = self
            .diagnostics(buffer)
            .map(|all| {
                let mut lines: Vec<(LineIdx, char)> = all
                    .all()
                    .into_iter()
                    .filter(|d| d.start.line >= first && d.start.line <= last)
                    .map(|d| (d.start.line, d.severity.letter()))
                    .collect();
                // The worst first on each line: errors sort before warnings.
                lines.sort_by_key(|&(line, letter)| (line, "EWIH".find(letter).unwrap_or(4)));
                lines.dedup_by_key(|(line, _)| *line);
                lines
            })
            .unwrap_or_default();
        let changed: Vec<(LineIdx, char)> = self
            .git_signs(buffer, first, last)
            .into_iter()
            .filter(|(line, _)| !diagnosed.iter().any(|(l, _)| l == line))
            .collect();
        let mut marks: Vec<(LineIdx, char)> = lower
            .chain(upper)
            .map(|(pos, letter)| (pos.line, letter))
            .filter(|(line, _)| *line >= first && *line <= last)
            .filter(|(line, _)| !diagnosed.iter().any(|(l, _)| l == line))
            .filter(|(line, _)| !changed.iter().any(|(l, _)| l == line))
            .collect();
        marks.sort_by_key(|&(line, letter)| (line, letter.is_ascii_uppercase(), letter));
        let mut signs: Vec<(LineIdx, String)> = Vec::new();
        for (line, letter) in marks {
            match signs.last_mut() {
                Some((last_line, text)) if *last_line == line => {
                    if text.chars().count() < SIGN_WIDTH {
                        text.push(letter);
                    }
                }
                _ => signs.push((line, letter.to_string())),
            }
        }
        // Diagnostics, then Git changes, take the lines they are on, before marks (design
        // §8.2).
        signs.extend(
            diagnosed
                .into_iter()
                .chain(changed)
                .map(|(line, letter)| (line, letter.to_string())),
        );
        signs.sort_by_key(|(line, _)| *line);
        signs
    }

    /// The bracket under the cursor and the one matching it, for highlighting in the current
    /// window (Vim's `matchparen`): only when the match is in the lines `first..=last` the
    /// window shows. In Insert mode the bracket before the cursor counts too.
    #[must_use]
    pub fn match_paren(&self, first: LineIdx, last: LineIdx) -> Option<(Position, Position)> {
        if !self.matchparen
            || !matches!(
                self.mode,
                Mode::Normal | Mode::Insert | Mode::Replace | Mode::InsertNormal
            )
        {
            return None;
        }
        let text = self.text()?;
        let cursor = self.window.cursor();
        let pairs = self.matchpairs();
        let line = text.line(cursor.line)?;
        let at = |col: usize| -> Option<char> {
            (col < line.len_bytes())
                .then(|| line.byte_slice(col..).chars().next())
                .flatten()
        };
        let bracket = |c: char| {
            pairs.iter().find_map(|&(open, close)| {
                if c == open {
                    Some((open, close, true))
                } else if c == close {
                    Some((open, close, false))
                } else {
                    None
                }
            })
        };
        let col = cursor.col.get();
        let mut found = at(col)
            .and_then(|c| bracket(c).map(|b| (col, b)))
            .filter(|_| col < line.len_bytes());
        if found.is_none() && self.mode.is_insert() && col > 0 {
            let before = line.byte_slice(..col).chars().last();
            found = before.and_then(|c| bracket(c).map(|b| (col - c.len_utf8(), b)));
        }
        let (col, (open, close, forward)) = found?;
        let start = Position::new(cursor.line, ByteCol::new(col));
        let target = find_match(text, start, open, close, forward, first, last)?;
        Some((start, target))
    }

    /// The terminal's title for the 'title' option, or `None` when it is off: the file name,
    /// `+` when it has changes, its directory, and the program's name, as Vim's default title
    /// has it. It is cut to 'titlelen' percent of the columns.
    #[must_use]
    pub fn title(&self) -> Option<String> {
        if !self.options.flag(OptionId::Title, Default::default()) {
            return None;
        }
        let buffer = self.current_buffer()?;
        let mut title = match buffer.location() {
            Some(location) => {
                let path = location.path.to_string();
                let (dir, name) = match path.rfind('/') {
                    Some(0) => ("/".to_string(), path.get(1..).unwrap_or("").to_string()),
                    Some(i) => (
                        path.get(..i).unwrap_or("").to_string(),
                        path.get(i + 1..).unwrap_or("").to_string(),
                    ),
                    None => (String::new(), path.clone()),
                };
                let dir = self.shorten_home(&dir);
                let modified = if buffer.is_modified() { " +" } else { "" };
                format!("{name}{modified} ({dir}) - vied")
            }
            None => {
                let modified = if buffer.is_modified() { " +" } else { "" };
                format!("{}{modified} - vied", buffer.display_name())
            }
        };
        // Control characters (C0, DEL, C1) would let a file name write escape sequences to
        // the terminal, and bidirectional and other format characters would let it show a
        // name other than its own (design G15, G25).
        title.retain(|c| !c.is_control() && !crate::core::text::is_unprintable(c));
        let percent = usize::try_from(self.options.number(OptionId::TitleLen, Default::default()))
            .unwrap_or(0);
        let mut limit = TITLE_MAX_WIDTH;
        if percent > 0 {
            limit = limit.min((usize::from(self.screen_width) * percent / 100).max(1));
        }
        Some(truncate_middle(&title, limit))
    }

    /// The directory with the home directory shown as `~`.
    fn shorten_home(&self, dir: &str) -> String {
        match &self.home {
            Some(home) => {
                let home = home.to_string();
                match dir.strip_prefix(home.as_str()) {
                    Some("") => "~".to_string(),
                    Some(rest) if rest.starts_with('/') => format!("~{rest}"),
                    _ => dir.to_string(),
                }
            }
            None => dir.to_string(),
        }
    }

    /// The shape the terminal cursor takes in the current mode.
    #[must_use]
    pub fn cursor_shape(&self) -> CursorShape {
        match self.mode {
            Mode::Insert => CursorShape::Bar,
            Mode::Replace => CursorShape::Underline,
            _ if self.parser.replacing_char() => CursorShape::Underline,
            Mode::Normal | Mode::Visual(_) | Mode::CommandLine | Mode::InsertNormal => {
                CursorShape::Block
            }
        }
    }

    /// The text of the showcmd area at the right of the last line, or `None` when
    /// 'showcmd' is off (`:help 'showcmd'`): the keys of a command being typed, or in Visual
    /// mode the size of the selection. A characterwise selection within one line shows its
    /// characters, and its bytes after a `-` when they differ; one over several lines, or a
    /// linewise one, its lines; a block, its lines and columns as `{lines}x{columns}`.
    #[must_use]
    pub fn showcmd(&self) -> Option<Cow<'_, str>> {
        if !self.options.flag(OptionId::ShowCmd, Default::default()) {
            return None;
        }
        let pending = self.pending_keys();
        if !pending.is_empty() || self.mode == Mode::CommandLine {
            return Some(pending);
        }
        let (Some(state), Some(buffer)) = (self.visual, self.current_buffer()) else {
            return Some(pending);
        };
        let text = buffer.text();
        let cursor = self.window.cursor();
        let (start, end) = if state.anchor <= cursor {
            (state.anchor, cursor)
        } else {
            (cursor, state.anchor)
        };
        let lines = end.line.get() - start.line.get() + 1;
        let size = match state.kind {
            VisualKind::Block => {
                // The columns between the two corners, as Vim's `getvcols()` gives them.
                let tabstop = self.tabstop();
                let cells = |p: Position| -> (usize, usize) {
                    text.line(p.line)
                        .map_or((0, 0), |line| match cell_at(line, p.col, tabstop) {
                            Some(cell) => (cell.col.get(), cell.col.get() + cell.width.max(1) - 1),
                            None => {
                                let col = display_col_of(line, p.col, tabstop).get();
                                (col, col)
                            }
                        })
                };
                let (a, b) = (cells(state.anchor), cells(cursor));
                let columns = a.1.max(b.1) - a.0.min(b.0) + 1;
                format!("{lines}x{columns}")
            }
            VisualKind::Line => lines.to_string(),
            VisualKind::Char if start.line != end.line => lines.to_string(),
            VisualKind::Char => {
                let line = text.line(start.line);
                let len = line.map_or(0, |l| l.len_bytes());
                let first = start.col.get().min(len);
                // After `$` the selection takes the line break (Vim puts the cursor on it).
                let last = if end == cursor && self.window.curswant() == END_OF_LINE {
                    len
                } else {
                    end.col.get()
                };
                let (mut chars, mut bytes) = (0, 0);
                if let Some(line) = line {
                    let mut at = first;
                    for c in line.byte_slice(first..).chars() {
                        if at > last {
                            break;
                        }
                        chars += 1;
                        bytes += c.len_utf8();
                        at += c.len_utf8();
                    }
                }
                // The line break counts as one character and one byte, as in Vim.
                if last >= len {
                    chars += 1;
                    bytes += 1;
                }
                if chars == bytes {
                    chars.to_string()
                } else {
                    format!("{chars}-{bytes}")
                }
            }
        };
        Some(Cow::Owned(size))
    }

    /// Returns `true` if the mouse is used in the current mode (`:help 'mouse'`): `n` for
    /// Normal mode, `v` Visual, `i` Insert and Replace, `c` Command-line, `r` a prompt to
    /// continue, `h` all of them in a help buffer, and `a` all of them. When it is not, the
    /// terminal keeps the mouse for selecting text. It is not used either where the editor
    /// does nothing with it: in Command-line mode, at a prompt, in the picker, and in output
    /// that waits for a key.
    #[must_use]
    pub fn mouse_active(&self) -> bool {
        // The terminal keeps the mouse where the editor would drop every event.
        if self.output.is_some()
            || self.prompt.is_some()
            || self.confirm.is_some()
            || self.picker.is_some()
            || self.mode == Mode::CommandLine
        {
            return false;
        }
        let OptionValue::FlagList(flags) = self.options.get(OptionId::Mouse, Default::default())
        else {
            return false;
        };
        if flags.contains('a') {
            return true;
        }
        let in_help = self
            .current_buffer()
            .is_some_and(|b| b.kind() == crate::core::buffer::BufferKind::Help);
        if in_help && flags.contains('h') {
            return true;
        }
        let flag = match self.mode {
            Mode::Normal | Mode::InsertNormal => 'n',
            Mode::Visual(_) => 'v',
            Mode::Insert | Mode::Replace => 'i',
            Mode::CommandLine => 'c',
        };
        flags.contains(flag)
    }

    /// `:NoMatchParen` stops highlighting matching brackets; `:DoMatchParen` starts again
    /// (`:help matchparen`).
    pub(super) fn set_matchparen(&mut self, on: bool) {
        self.matchparen = on;
        self.redraw = true;
    }

    /// Returns `true` if matching brackets are highlighted.
    #[must_use]
    pub fn matchparen(&self) -> bool {
        self.matchparen
    }
}

/// Shortens `text` to `room` columns by putting `...` in place of its middle, as Vim's
/// `trunc_string()` does for the title: the start takes up to half of the room left after
/// the dots, the end the rest. It cuts between grapheme clusters, so that no combining mark
/// or joined emoji is split; with less than 3 columns of room only dots are left.
fn truncate_middle(text: &str, room: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    if text.width() <= room {
        return text.to_string();
    }
    if room < 3 {
        return ".".repeat(room);
    }
    let room = room - 3;
    let half = room / 2;
    let mut used = 0;
    let mut fits = |g: &&str| {
        let fits = used + g.width() <= half;
        if fits {
            used += g.width();
        }
        fits
    };
    let head_end: usize = text
        .graphemes(true)
        .take_while(|g| fits(g))
        .map(str::len)
        .sum();
    let mut fits = |g: &&str| {
        let fits = used + g.width() <= room;
        if fits {
            used += g.width();
        }
        fits
    };
    let tail_len: usize = text
        .get(head_end..)
        .unwrap_or("")
        .graphemes(true)
        .rev()
        .take_while(|g| fits(g))
        .map(str::len)
        .sum();
    let mut shown = String::with_capacity(head_end + 3 + tail_len);
    shown.push_str(text.get(..head_end).unwrap_or(""));
    shown.push_str("...");
    shown.push_str(
        text.get(text.len().saturating_sub(tail_len)..)
            .unwrap_or(""),
    );
    shown
}

/// Finds the bracket matching the one at `start`, counting nested pairs, within the lines
/// `first..=last` and [`MATCH_PAREN_BYTES`] of text.
fn find_match(
    text: &crate::core::text::Text,
    start: Position,
    open: char,
    close: char,
    forward: bool,
    first: LineIdx,
    last: LineIdx,
) -> Option<Position> {
    let mut depth = 0usize;
    let mut budget = MATCH_PAREN_BYTES;
    let mut line = start.line;
    loop {
        let content = text.line(line)?;
        let len = content.len_bytes();
        budget = budget.checked_sub(len.max(1))?;
        let mut offset = 0;
        let chars: Vec<(usize, char)> = content
            .chars()
            .map(|c| {
                let at = offset;
                offset += c.len_utf8();
                (at, c)
            })
            .collect();
        let (own, other) = if forward {
            (open, close)
        } else {
            (close, open)
        };
        let mut check = |(col, c): (usize, char)| -> Option<Position> {
            if line == start.line
                && ((forward && col <= start.col.get()) || (!forward && col >= start.col.get()))
            {
                if col == start.col.get() {
                    depth = 1;
                }
                return None;
            }
            if c == own {
                depth += 1;
            } else if c == other {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(Position::new(line, ByteCol::new(col)));
                }
            }
            None
        };
        let hit = if forward {
            chars.iter().copied().find_map(&mut check)
        } else {
            chars.iter().rev().copied().find_map(&mut check)
        };
        if hit.is_some() {
            return hit;
        }
        if forward {
            if line >= last {
                return None;
            }
            line = line.saturating_add(1);
        } else {
            if line <= first || line == LineIdx::ZERO {
                return None;
            }
            line = LineIdx::new(line.get() - 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::clock::ManualClock;
    use crate::core::editor::EditorConfig;
    use crate::core::editor::tests::{editor_with, editor_with_config, keys, with_option};
    use crate::core::location::{EnvPath, Location};
    use crate::core::text::LineIdx;
    use std::sync::Arc;

    fn line(n: usize) -> LineIdx {
        LineIdx::new(n)
    }

    fn numbered(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}\n")).collect()
    }

    #[test]
    fn the_number_column_fits_the_largest_number_and_numberwidth() {
        let (mut editor, _) = editor_with(&numbered(5), 40, 10);
        assert_eq!(editor.gutter(editor.window()).width(), 0);
        keys(&mut editor, ":set nu<CR>");
        let gutter = editor.gutter(editor.window());
        assert_eq!((gutter.numbers, gutter.signs), (4, 0));
        assert_eq!(gutter.label(line(0), line(0)).as_deref(), Some("  1 "));
        // 'numberwidth' is a minimum; 12345 lines need six columns with the space.
        let (mut editor, _) = editor_with(&numbered(12_345), 40, 10);
        keys(&mut editor, ":set nu nuw=1<CR>");
        assert_eq!(editor.gutter(editor.window()).numbers, 6);
        keys(&mut editor, ":set nuw=9<CR>");
        assert_eq!(editor.gutter(editor.window()).numbers, 9);
    }

    #[test]
    fn relativenumber_counts_from_the_cursor_and_with_number_shows_its_line() {
        let (mut editor, _) = editor_with(&numbered(1000), 40, 10);
        keys(&mut editor, ":set rnu<CR>5G");
        // With only 'relativenumber', the width is that of the window's height.
        let gutter = editor.gutter(editor.window());
        assert_eq!(gutter.numbers, 4);
        assert_eq!(gutter.label(line(4), line(4)).as_deref(), Some("  0 "));
        assert_eq!(gutter.label(line(1), line(4)).as_deref(), Some("  3 "));
        keys(&mut editor, ":set nu<CR>");
        let gutter = editor.gutter(editor.window());
        assert_eq!(gutter.numbers, 5);
        assert_eq!(gutter.label(line(4), line(4)).as_deref(), Some("5    "));
        assert_eq!(gutter.label(line(6), line(4)).as_deref(), Some("   2 "));
    }

    #[test]
    fn the_sign_column_shows_marks_when_signcolumn_allows() {
        let (mut editor, buffer) = editor_with(&numbered(5), 40, 10);
        assert_eq!(editor.gutter(editor.window()).signs, 0);
        keys(&mut editor, "2Gmb3GmAmajmc");
        // `auto` shows the column once there are marks.
        assert_eq!(editor.gutter(editor.window()).signs, SIGN_WIDTH);
        let signs = editor.signs(buffer, line(0), line(4));
        assert_eq!(
            signs,
            vec![
                (line(1), "b".to_string()),
                (line(2), "aA".to_string()),
                (line(3), "c".to_string()),
            ]
        );
        assert_eq!(editor.signs(buffer, line(3), line(4)).len(), 1);
        keys(&mut editor, ":set scl=no<CR>");
        assert_eq!(editor.gutter(editor.window()).signs, 0);
        // `number` without a number column is `auto`.
        keys(&mut editor, ":set scl=number<CR>");
        assert_eq!(editor.gutter(editor.window()).signs, SIGN_WIDTH);
        assert!(!editor.gutter(editor.window()).signs_in_numbers);
        keys(&mut editor, ":set nu<CR>");
        assert!(editor.gutter(editor.window()).signs_in_numbers);
        keys(
            &mut editor,
            ":delmarks!<CR>:delmarks A<CR>:set scl=auto<CR>",
        );
        assert_eq!(editor.gutter(editor.window()).signs, 0);
        keys(&mut editor, ":set scl=yes<CR>");
        assert_eq!(editor.gutter(editor.window()).signs, SIGN_WIDTH);
    }

    #[test]
    fn the_window_text_is_narrowed_by_the_gutter() {
        let (mut editor, _) = editor_with(&numbered(5), 40, 10);
        assert_eq!(editor.window().width(), 40);
        keys(&mut editor, ":set nu<CR>");
        assert_eq!(editor.window().width(), 36);
        keys(&mut editor, ":set nonu<CR>");
        assert_eq!(editor.window().width(), 40);
    }

    #[test]
    fn list_chars_are_read_from_the_option_only_in_list_mode() {
        let (mut editor, _) = editor_with("a\tb", 40, 10);
        assert_eq!(editor.list_chars(editor.window()), None);
        keys(&mut editor, ":set list lcs=tab:<->,eol:$,space:.<CR>");
        let chars = editor.list_chars(editor.window()).expect("list mode");
        assert_eq!(chars.eol, Some('$'));
        assert_eq!(chars.space, Some('.'));
        let tab: Vec<String> = (1..=4)
            .map(|width| {
                chars
                    .tab_cells(width)
                    .map(Iterator::collect)
                    .unwrap_or_default()
            })
            .collect();
        // `:help lcs-tab`: the last character always shows, then the first, then the fill.
        assert_eq!(tab, [">", "<>", "<->", "<-->"].map(String::from));
        let none = ListChars::parse(&["eol:$".to_string()]);
        assert!(none.tab_cells(4).is_none());
    }

    #[test]
    fn the_bracket_under_the_cursor_and_its_match_are_found() {
        let (mut editor, _) = editor_with("f(a, (b))\n{\n  x[1]\n}", 40, 10);
        keys(&mut editor, "f(");
        let first = (line(0), line(3));
        let pos = |l: usize, c: usize| Position::new(line(l), ByteCol::new(c));
        assert_eq!(
            editor.match_paren(first.0, first.1),
            Some((pos(0, 1), pos(0, 8)))
        );
        keys(&mut editor, "$");
        assert_eq!(
            editor.match_paren(first.0, first.1),
            Some((pos(0, 8), pos(0, 1)))
        );
        keys(&mut editor, "j");
        assert_eq!(
            editor.match_paren(first.0, first.1),
            Some((pos(1, 0), pos(3, 0)))
        );
        // Not when the match is outside the lines shown.
        assert_eq!(editor.match_paren(line(0), line(2)), None);
        // Not on a character that is no bracket.
        keys(&mut editor, "j^");
        assert_eq!(editor.match_paren(first.0, first.1), None);
        // In Insert mode, the bracket before the cursor counts too.
        keys(&mut editor, "f]a");
        assert_eq!(
            editor.match_paren(first.0, first.1),
            Some((pos(2, 5), pos(2, 3)))
        );
        keys(&mut editor, "<Esc>:NoMatchParen<CR>");
        assert!(!editor.matchparen());
        assert_eq!(editor.match_paren(first.0, first.1), None);
        keys(&mut editor, ":DoMatchParen<CR>");
        assert!(editor.matchparen());
        assert_eq!(
            editor.match_paren(first.0, first.1),
            Some((pos(2, 5), pos(2, 3)))
        );
    }

    #[test]
    fn matchpairs_decides_the_brackets() {
        let (mut editor, _) = editor_with("<a>", 40, 10);
        assert_eq!(editor.match_paren(line(0), line(0)), None);
        keys(&mut editor, ":set mps+=<:><CR>");
        assert!(editor.match_paren(line(0), line(0)).is_some());
    }

    #[test]
    fn the_title_names_the_file_its_changes_and_its_directory() {
        let config = EditorConfig {
            width: 80,
            height: 10,
            home: Some(crate::core::location::EnvPath::new("/test").expect("path")),
            ..EditorConfig::default()
        };
        let (mut editor, _) = editor_with_config("text", config);
        assert_eq!(editor.title(), None);
        keys(&mut editor, ":set title<CR>");
        assert_eq!(editor.title().as_deref(), Some("file.txt (~) - vied"));
        keys(&mut editor, "x");
        assert_eq!(editor.title().as_deref(), Some("file.txt + (~) - vied"));
        // Cut in the middle to 'titlelen' percent of the columns.
        keys(&mut editor, ":set titlelen=20<CR>");
        assert_eq!(editor.title().as_deref(), Some("file.t... - vied"));
        keys(&mut editor, ":set titlelen=0<CR>");
        assert_eq!(editor.title().as_deref(), Some("file.txt + (~) - vied"));
    }

    #[test]
    fn a_hostile_file_name_cannot_put_control_characters_or_any_length_in_the_title() {
        let config = EditorConfig {
            width: 80,
            height: 10,
            ..EditorConfig::default()
        };
        let config = with_option(config, OptionId::Title, OptionValue::Bool(true));
        // With no 'titlelen' limit, the title is still at most TITLE_MAX_WIDTH wide.
        let config = with_option(config, OptionId::TitleLen, OptionValue::Number(0));
        let mut editor = Editor::new(config, Arc::new(ManualClock::default()));
        let name = format!(
            "/tmp/a\u{1b}]0;pwned\u{7}\u{9b}31m\u{7f}{}.txt",
            "x".repeat(1000)
        );
        let path = EnvPath::new(name).expect("absolute path");
        let _ = editor.open(vec![Location::local(path)]);
        let title = editor.title().expect("'title' is on");
        assert!(!title.chars().any(char::is_control), "{title:?}");
        assert!(title.starts_with("a]0;pwned31m"), "{title:?}");
        assert_eq!(title.chars().count(), TITLE_MAX_WIDTH, "{title:?}");
        assert!(title.contains("..."));
    }

    #[test]
    fn a_file_name_cannot_reorder_or_hide_text_in_the_title() {
        // Regression (M3 review M-1): bidirectional controls reached the terminal's title.
        let config = with_option(
            EditorConfig::default(),
            OptionId::Title,
            OptionValue::Bool(true),
        );
        let mut editor = Editor::new(config, Arc::new(ManualClock::default()));
        let name = "/tmp/invoice\u{202e}txt.sh\u{2067}\u{2069}\u{200b}\u{e0041}";
        let path = EnvPath::new(name).expect("absolute path");
        let _ = editor.open(vec![Location::local(path)]);
        let title = editor.title().expect("'title' is on");
        assert_eq!(title, "invoicetxt.sh (/tmp) - vied");
    }

    #[test]
    fn the_title_is_cut_between_grapheme_clusters_and_never_wider_than_its_room() {
        // Regression (M3 review M-1): it cut between a letter and its combining mark, and
        // with less than 3 columns gave `...`.
        use unicode_width::UnicodeWidthStr;
        let text = "e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}";
        assert_eq!(truncate_middle(text, 6), text);
        assert_eq!(truncate_middle(text, 5), "e\u{301}...e\u{301}");
        assert_eq!(truncate_middle(text, 4), "...e\u{301}");
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        let text = format!("{family}abcdef{family}");
        let cut = truncate_middle(&text, 7);
        assert!(cut.width() <= 7, "{cut:?}");
        assert!(cut.starts_with(family), "{cut:?}");
        assert!(cut.ends_with(family), "{cut:?}");
        for room in 0..3 {
            assert_eq!(truncate_middle("abcdef", room), ".".repeat(room));
        }
        assert_eq!(truncate_middle("abcdef", 3), "...");
        assert_eq!(truncate_middle("abcdef", 5), "a...f");
        // Wide characters are never cut in half: a 2-column character that does not fit
        // leaves its column empty.
        let cut = truncate_middle("日本語の文書", 8);
        assert!(cut.width() <= 8, "{cut:?}");
        assert_eq!(cut, "日...書");
    }

    #[test]
    fn the_cursor_shape_follows_the_mode() {
        let (mut editor, _) = editor_with("text", 40, 10);
        assert_eq!(editor.cursor_shape(), CursorShape::Block);
        keys(&mut editor, "i");
        assert_eq!(editor.cursor_shape(), CursorShape::Bar);
        keys(&mut editor, "<Esc>R");
        assert_eq!(editor.cursor_shape(), CursorShape::Underline);
        keys(&mut editor, "<Esc>r");
        assert_eq!(editor.cursor_shape(), CursorShape::Underline);
        keys(&mut editor, "<Esc>v");
        assert_eq!(editor.cursor_shape(), CursorShape::Block);
        keys(&mut editor, "<Esc>:");
        assert_eq!(editor.cursor_shape(), CursorShape::Block);
    }

    #[test]
    fn showcmd_shows_the_size_of_the_visual_selection() {
        let config = with_option(
            EditorConfig::default(),
            OptionId::TabStop,
            OptionValue::Number(4),
        );
        let (mut editor, _) = editor_with_config("abcdef\n\u{e9}t\u{e9}\n\tx\nlast", config);
        let shown = |editor: &Editor| editor.showcmd().map(|s| s.into_owned());
        assert_eq!(shown(&editor).as_deref(), Some(""));
        keys(&mut editor, "2\"a");
        assert_eq!(shown(&editor).as_deref(), Some("2\"a"));
        keys(&mut editor, "<Esc>vll");
        assert_eq!(shown(&editor).as_deref(), Some("3"));
        // The line break counts as a character and a byte.
        keys(&mut editor, "$");
        assert_eq!(shown(&editor).as_deref(), Some("7"));
        // Characters and bytes differ for multi-byte characters.
        keys(&mut editor, "<Esc>j0vll");
        assert_eq!(shown(&editor).as_deref(), Some("3-5"));
        keys(&mut editor, "j");
        assert_eq!(shown(&editor).as_deref(), Some("2"));
        keys(&mut editor, "<Esc>V");
        assert_eq!(shown(&editor).as_deref(), Some("1"));
        // A block counts display columns: the tab is four wide.
        keys(&mut editor, "<Esc>gg<C-v>jj");
        assert_eq!(shown(&editor).as_deref(), Some("3x4"));
        // Typed keys take the place of the size.
        keys(&mut editor, "\"");
        assert_eq!(shown(&editor).as_deref(), Some("\""));
        keys(&mut editor, "<Esc><Esc>:set nosc<CR>v");
        assert_eq!(shown(&editor), None);
    }
}
