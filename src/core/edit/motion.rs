//! Text motions (`:help motion.txt`, design §6.4).
//!
//! Each motion is a pure function of the text and the cursor. The algorithms follow Vim's
//! (`fwd_word()`, `bck_word()`, `end_word()`, `findsent()`, `findpar()`, `searchc()`, and
//! friends) step by step, because Vim's behavior is the specification and the differential
//! tests compare the two. Where Vim moves by character, these move by grapheme cluster
//! (design §5.2).
//!
//! Motions that depend on the window (`H`, `M`, `L`, `gj`, `gk`) or on marks are resolved by
//! the editor.

use ropey::RopeSlice;

use super::word::{self, Keywords};
use super::{Count, FindKind, Motion, MotionKind, Operator};
use crate::core::text::{
    ByteCol, DisplayCol, LineIdx, Position, Text, byte_col_at, first_non_blank, line_width,
    next_grapheme_boundary, prev_grapheme_boundary,
};

/// How a motion changes the desired column (`curswant`) used by vertical motions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Curswant {
    /// Keep it (vertical motions).
    Keep,
    /// Set it from the cursor's new column.
    Update,
    /// The end of the line (`$`).
    End,
    /// A given display column, which may lie beyond the line (`|`).
    Column(DisplayCol),
}

/// The result of a motion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MotionOutcome {
    /// Where the cursor goes. With an operator it may lie on the end of a line.
    pub pos: Position,
    /// The motion's type.
    pub kind: MotionKind,
    /// How `curswant` changes.
    pub curswant: Curswant,
    /// The operator's end must not be moved back over a line break (`<BS>` across a line,
    /// Vim's `CA_NO_ADJ_OP_END`).
    pub keep_end: bool,
}

impl MotionOutcome {
    fn new(pos: Position, kind: MotionKind, curswant: Curswant) -> Self {
        Self {
            pos,
            kind,
            curswant,
            keep_end: false,
        }
    }
}

/// Why a motion failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum MotionError {
    /// The motion could not move (Vim beeps).
    #[error("the motion failed")]
    Failed,
    /// The motion needs the window or the marks, which the editor resolves.
    #[error("the motion is resolved by the editor")]
    NotTextMotion,
}

/// Which keys may move across line breaks (`whichwrap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct WhichWrap {
    /// `b`: `<BS>`.
    pub backspace: bool,
    /// `s`: `<Space>`.
    pub space: bool,
    /// `h`.
    pub h: bool,
    /// `l`.
    pub l: bool,
}

impl WhichWrap {
    /// Parses the `whichwrap` items.
    #[must_use]
    pub fn from_items<'a>(items: impl IntoIterator<Item = &'a str>) -> Self {
        let mut ww = Self::default();
        for item in items {
            match item {
                "b" => ww.backspace = true,
                "s" => ww.space = true,
                "h" => ww.h = true,
                "l" => ww.l = true,
                _ => {}
            }
        }
        ww
    }
}

/// What a motion needs besides the text and the cursor.
#[derive(Debug, Clone, Copy)]
pub struct MotionContext<'a> {
    /// The buffer's text.
    pub text: &'a Text,
    /// `iskeyword`.
    pub keywords: &'a Keywords,
    /// `tabstop`.
    pub tabstop: usize,
    /// `whichwrap`.
    pub whichwrap: WhichWrap,
    /// `matchpairs`, as (open, close) pairs.
    pub matchpairs: &'a [(char, char)],
    /// The pending operator, if any.
    pub operator: Option<Operator>,
    /// Visual mode is active, so the cursor may move onto the end of a line.
    pub visual: bool,
    /// `startofline`.
    pub startofline: bool,
    /// The desired column for vertical motions; `None` is the end of the line.
    pub curswant: Option<DisplayCol>,
    /// The last `f`, `F`, `t`, or `T` search, for `;` and `,`.
    pub last_find: Option<(FindKind, char)>,
}

/// What Vim's `inc()` and `dec()` report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Moved within the line.
    Same,
    /// Crossed a line break.
    NewLine,
    /// Moved onto the end of the line.
    OntoEnd,
    /// Could not move: the start or end of the text.
    Stop,
}

/// A position that moves by grapheme cluster across lines, like Vim's `pos_T` with `inc()`
/// and `dec()`. The end of a line (column equal to its length) is a position, as Vim's NUL is.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Walker<'a> {
    text: &'a Text,
    pub(crate) pos: Position,
    line: RopeSlice<'a>,
}

impl<'a> Walker<'a> {
    pub(crate) fn new(text: &'a Text, pos: Position) -> Self {
        let line = text
            .line(pos.line)
            .unwrap_or_else(|| text.as_slice().slice(0..0));
        Self { text, pos, line }
    }

    fn set_line(&mut self, line: LineIdx, col: usize) {
        self.line = self
            .text
            .line(line)
            .unwrap_or_else(|| self.text.as_slice().slice(0..0));
        self.pos = Position::new(line, ByteCol::new(col));
    }

    pub(crate) fn line_len(&self) -> usize {
        self.line.len_bytes()
    }

    pub(crate) fn line_empty(&self) -> bool {
        self.line_len() == 0
    }

    /// The character under the position (the first of its grapheme cluster), or `None` at
    /// the end of the line.
    pub(crate) fn gchar(&self) -> Option<char> {
        let col = self.pos.col.get();
        if col >= self.line_len() {
            return None;
        }
        let index = self.line.try_byte_to_char(col).ok()?;
        self.line.get_char(index)
    }

    /// Vim's `inc()`.
    pub(crate) fn inc(&mut self) -> Step {
        let col = self.pos.col.get();
        let len = self.line_len();
        if col < len {
            let next = next_grapheme_boundary(self.line, col).unwrap_or(len);
            self.pos.col = ByteCol::new(next);
            return if next < len {
                Step::Same
            } else {
                Step::OntoEnd
            };
        }
        if self.pos.line < self.text.last_line() {
            self.set_line(self.pos.line.saturating_add(1), 0);
            return Step::NewLine;
        }
        Step::Stop
    }

    /// Vim's `dec()`: from the start of a line it goes to the end of the previous line.
    pub(crate) fn dec(&mut self) -> Step {
        let col = self.pos.col.get();
        if col > 0 {
            let prev = prev_grapheme_boundary(self.line, col.min(self.line_len())).unwrap_or(0);
            self.pos.col = ByteCol::new(prev);
            return Step::Same;
        }
        if self.pos.line.get() > 0 {
            let line = self.pos.line.saturating_sub(1);
            let len = self.text.line_len(line).unwrap_or(0);
            self.set_line(line, len);
            return Step::NewLine;
        }
        Step::Stop
    }

    /// Vim's `incl()`: `inc()` that skips the end of non-empty lines.
    pub(crate) fn incl(&mut self) -> Step {
        let r = self.inc();
        if matches!(r, Step::NewLine | Step::OntoEnd) && self.pos.col.get() > 0 {
            return self.inc();
        }
        r
    }

    /// Vim's `decl()`: `dec()` that skips the end of non-empty lines.
    pub(crate) fn decl(&mut self) -> Step {
        let r = self.dec();
        if r == Step::NewLine && self.pos.col.get() > 0 {
            return self.dec();
        }
        r
    }

    /// The character class under the position (Vim's `cls()`).
    pub(crate) fn class(&self, big: bool, keywords: &Keywords) -> u32 {
        word::class(self.gchar(), big, keywords)
    }

    pub(crate) fn last_line(&self) -> LineIdx {
        self.text.last_line()
    }
}

/// Resolves a text motion.
///
/// # Errors
///
/// Returns [`MotionError::Failed`] if the motion cannot move (Vim beeps), and
/// [`MotionError::NotTextMotion`] for motions the editor resolves (`H`, `M`, `L`, `gj`, `gk`,
/// and marks).
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::edit::motion::{MotionContext, WhichWrap, apply};
/// use guru::core::edit::word::Keywords;
/// use guru::core::edit::Motion;
/// use guru::core::text::{ByteCol, LineIdx, Position, Text};
///
/// let text = Text::from("one two");
/// let keywords = Keywords::default();
/// let context = MotionContext {
///     text: &text,
///     keywords: &keywords,
///     tabstop: 8,
///     whichwrap: WhichWrap::default(),
///     matchpairs: &[('(', ')')],
///     operator: None,
///     visual: false,
///     startofline: true,
///     curswant: None,
///     last_find: None,
/// };
/// let start = Position::new(LineIdx::new(0), ByteCol::new(0));
/// let moved = apply(&context, start, Motion::WordForward { big: false }, None)?;
/// assert_eq!(moved.pos.col.get(), 4);
/// # Ok(())
/// # }
/// ```
pub fn apply(
    ctx: &MotionContext<'_>,
    cursor: Position,
    motion: Motion,
    count: Option<Count>,
) -> Result<MotionOutcome, MotionError> {
    let n = count.map_or(1, Count::get);
    match motion {
        Motion::Left => left(ctx, cursor, n, ctx.whichwrap.h),
        Motion::BackspaceLeft => left(ctx, cursor, n, ctx.whichwrap.backspace),
        Motion::Right => right(ctx, cursor, n, ctx.whichwrap.l),
        Motion::SpaceRight => right(ctx, cursor, n, ctx.whichwrap.space),
        Motion::LineStart => Ok(MotionOutcome::new(
            Position::new(cursor.line, ByteCol::ZERO),
            MotionKind::Exclusive,
            Curswant::Update,
        )),
        Motion::FirstNonBlank => {
            let line = line_of(ctx.text, cursor.line);
            Ok(MotionOutcome::new(
                Position::new(cursor.line, first_non_blank(line)),
                MotionKind::Exclusive,
                Curswant::Update,
            ))
        }
        Motion::LineEnd => {
            let line = down_lines(ctx.text, cursor.line, n - 1)?;
            let col = end_col(ctx, line);
            Ok(MotionOutcome::new(
                Position::new(line, col),
                MotionKind::Inclusive,
                Curswant::End,
            ))
        }
        Motion::LastNonBlank => {
            let line = down_lines(ctx.text, cursor.line, n - 1)?;
            let slice = line_of(ctx.text, line);
            Ok(MotionOutcome::new(
                Position::new(line, last_non_blank(slice)),
                MotionKind::Inclusive,
                Curswant::Update,
            ))
        }
        Motion::Column => {
            let want = DisplayCol::new(n - 1);
            let slice = line_of(ctx.text, cursor.line);
            let col = col_for(slice, Some(want), ctx.tabstop, ctx.visual);
            Ok(MotionOutcome {
                pos: Position::new(cursor.line, col),
                kind: MotionKind::Exclusive,
                // `|` remembers the column asked for, not the one reached (Vim's nv_pipe()).
                curswant: Curswant::Column(want),
                keep_end: false,
            })
        }
        Motion::Find { kind, ch } => find(ctx, cursor, kind, ch, n, false),
        Motion::RepeatFind | Motion::RepeatFindReverse => {
            let (kind, ch) = ctx.last_find.ok_or(MotionError::Failed)?;
            let kind = if motion == Motion::RepeatFindReverse {
                kind.reversed()
            } else {
                kind
            };
            find(ctx, cursor, kind, ch, n, true)
        }
        Motion::Down => {
            let line = down_lines(ctx.text, cursor.line, n).and_then(|l| {
                if l == cursor.line {
                    Err(MotionError::Failed)
                } else {
                    Ok(l)
                }
            })?;
            Ok(vertical(ctx, line))
        }
        Motion::Up => {
            if cursor.line.get() == 0 {
                return Err(MotionError::Failed);
            }
            Ok(vertical(ctx, cursor.line.saturating_sub(n)))
        }
        Motion::NextLine => {
            if cursor.line >= ctx.text.last_line() {
                return Err(MotionError::Failed);
            }
            let line = down_lines(ctx.text, cursor.line, n)?;
            Ok(linewise_first_non_blank(ctx, line))
        }
        Motion::PrevLine => {
            if cursor.line.get() == 0 {
                return Err(MotionError::Failed);
            }
            Ok(linewise_first_non_blank(ctx, cursor.line.saturating_sub(n)))
        }
        Motion::CurrentLine => {
            let line = down_lines(ctx.text, cursor.line, n - 1)?;
            Ok(linewise_first_non_blank(ctx, line))
        }
        Motion::GotoLine | Motion::FirstLine => {
            let last = ctx.text.last_line().get();
            let line = match (count, motion) {
                (Some(c), _) => c.get() - 1,
                (None, Motion::GotoLine) => last,
                (None, _) => 0,
            };
            Ok(start_of_line_motion(ctx, LineIdx::new(line.min(last))))
        }
        Motion::Percent => {
            if n > 100 {
                return Err(MotionError::Failed);
            }
            let lines = ctx.text.len_lines();
            let line = (lines.saturating_mul(n).saturating_add(99) / 100).max(1) - 1;
            Ok(start_of_line_motion(ctx, LineIdx::new(line)))
        }
        Motion::WordForward { big } => word_forward(ctx, cursor, n, big),
        Motion::WordBackward { big } => {
            let mut w = Walker::new(ctx.text, cursor);
            if !bck_word(&mut w, n, big, false, ctx.keywords) {
                return Err(MotionError::Failed);
            }
            Ok(MotionOutcome::new(
                w.pos,
                MotionKind::Exclusive,
                Curswant::Update,
            ))
        }
        Motion::WordEnd { big } => {
            let mut w = Walker::new(ctx.text, cursor);
            let ok = end_word(&mut w, n, big, false, false, ctx.keywords);
            if !ok && ctx.operator.is_none() {
                return Err(MotionError::Failed);
            }
            let mut outcome = MotionOutcome::new(w.pos, MotionKind::Inclusive, Curswant::Update);
            if w.pos > cursor {
                adjust_cursor(ctx, &mut outcome);
            }
            Ok(outcome)
        }
        Motion::WordEndBackward { big } => {
            let mut w = Walker::new(ctx.text, cursor);
            if !bckend_word(&mut w, n, big, false, ctx.keywords) {
                return Err(MotionError::Failed);
            }
            Ok(MotionOutcome::new(
                w.pos,
                MotionKind::Inclusive,
                Curswant::Update,
            ))
        }
        Motion::SentenceForward | Motion::SentenceBackward => {
            let forward = motion == Motion::SentenceForward;
            let pos = find_sentence(ctx.text, cursor, forward, n).ok_or(MotionError::Failed)?;
            let mut outcome = MotionOutcome::new(pos, MotionKind::Exclusive, Curswant::Update);
            adjust_cursor(ctx, &mut outcome);
            Ok(outcome)
        }
        Motion::ParagraphForward | Motion::ParagraphBackward => {
            let forward = motion == Motion::ParagraphForward;
            let (pos, inclusive) = find_paragraph(ctx.text, cursor.line, forward, n, None, false)
                .ok_or(MotionError::Failed)?;
            Ok(MotionOutcome::new(
                pos,
                if inclusive {
                    MotionKind::Inclusive
                } else {
                    MotionKind::Exclusive
                },
                Curswant::Update,
            ))
        }
        Motion::SectionForward
        | Motion::SectionBackward
        | Motion::SectionEndForward
        | Motion::SectionEndBackward => section(ctx, cursor, motion, n),
        Motion::MatchPair => {
            let pos = match_pair(ctx, cursor).ok_or(MotionError::Failed)?;
            Ok(MotionOutcome::new(
                pos,
                MotionKind::Inclusive,
                Curswant::Update,
            ))
        }
        Motion::Unmatched { bracket } => {
            let pos = unmatched(ctx.text, cursor, bracket, n).ok_or(MotionError::Failed)?;
            Ok(MotionOutcome::new(
                pos,
                MotionKind::Exclusive,
                Curswant::Update,
            ))
        }
        Motion::ScreenDown
        | Motion::ScreenUp
        | Motion::ScreenTop
        | Motion::ScreenMiddle
        | Motion::ScreenBottom
        | Motion::Mark { .. }
        | Motion::Search { .. }
        | Motion::SearchNext { .. }
        | Motion::SearchWord { .. }
        | Motion::Declaration { .. }
        | Motion::DiffChange { .. }
        | Motion::GitHunk { .. } => Err(MotionError::NotTextMotion),
    }
}

fn line_of(text: &Text, line: LineIdx) -> RopeSlice<'_> {
    text.line(line)
        .unwrap_or_else(|| text.as_slice().slice(0..0))
}

/// Vim's `cursor_down()`: `n` lines down, stopping at the last line; fails only if the cursor
/// is already there and `n` is not zero.
fn down_lines(text: &Text, line: LineIdx, n: usize) -> Result<LineIdx, MotionError> {
    if n == 0 {
        return Ok(line);
    }
    let last = text.last_line();
    if line >= last {
        return Err(MotionError::Failed);
    }
    Ok(line.saturating_add(n).min(last))
}

/// The column of the last character, or the end of the line in Visual mode (Vim's
/// `coladvance(MAXCOL)`).
fn end_col(ctx: &MotionContext<'_>, line: LineIdx) -> ByteCol {
    let slice = line_of(ctx.text, line);
    let len = slice.len_bytes();
    if ctx.visual || len == 0 {
        ByteCol::new(len)
    } else {
        ByteCol::new(prev_grapheme_boundary(slice, len).unwrap_or(0))
    }
}

/// The column that covers `want` (Vim's `coladvance()`); `None` is the end of the line. In
/// Visual mode a column past the end of the line gives the end of the line.
pub(crate) fn col_for(
    line: RopeSlice<'_>,
    want: Option<DisplayCol>,
    tabstop: usize,
    past_end: bool,
) -> ByteCol {
    let len = line.len_bytes();
    match want {
        None if past_end => ByteCol::new(len),
        None => ByteCol::new(prev_grapheme_boundary(line, len).unwrap_or(0)),
        Some(want) => {
            if past_end && want.get() >= line_width(line, tabstop) {
                ByteCol::new(len)
            } else {
                byte_col_at(line, want, tabstop)
            }
        }
    }
}

fn last_non_blank(line: RopeSlice<'_>) -> ByteCol {
    let len = line.len_bytes();
    if len == 0 {
        return ByteCol::ZERO;
    }
    let mut col = prev_grapheme_boundary(line, len).unwrap_or(0);
    while col > 0 && matches!(line.get_byte(col), Some(b' ' | b'\t')) {
        col = prev_grapheme_boundary(line, col).unwrap_or(0);
    }
    ByteCol::new(col)
}

fn vertical(ctx: &MotionContext<'_>, line: LineIdx) -> MotionOutcome {
    let slice = line_of(ctx.text, line);
    let col = col_for(slice, ctx.curswant, ctx.tabstop, ctx.visual);
    MotionOutcome::new(
        Position::new(line, col),
        MotionKind::Linewise,
        Curswant::Keep,
    )
}

fn linewise_first_non_blank(ctx: &MotionContext<'_>, line: LineIdx) -> MotionOutcome {
    let slice = line_of(ctx.text, line);
    MotionOutcome::new(
        Position::new(line, first_non_blank(slice)),
        MotionKind::Linewise,
        Curswant::Update,
    )
}

/// `G`, `gg`, and `{count}%`: the first non-blank with `startofline`, otherwise the column of
/// `curswant` (Vim's `beginline(BL_SOL | BL_FIX)`).
fn start_of_line_motion(ctx: &MotionContext<'_>, line: LineIdx) -> MotionOutcome {
    if ctx.startofline {
        linewise_first_non_blank(ctx, line)
    } else {
        vertical(ctx, line)
    }
}

fn left(
    ctx: &MotionContext<'_>,
    cursor: Position,
    n: usize,
    wrap: bool,
) -> Result<MotionOutcome, MotionError> {
    let mut pos = cursor;
    let mut keep_end = false;
    for i in 0..n {
        let slice = line_of(ctx.text, pos.line);
        if pos.col.get() > 0 {
            let prev = prev_grapheme_boundary(slice, pos.col.get().min(slice.len_bytes()));
            pos.col = ByteCol::new(prev.unwrap_or(0));
            continue;
        }
        if wrap && pos.line.get() > 0 {
            pos.line = pos.line.saturating_sub(1);
            let prev = line_of(ctx.text, pos.line);
            let len = prev.len_bytes();
            pos.col = ByteCol::new(prev_grapheme_boundary(prev, len).unwrap_or(0));
            // To delete the line break before the first character, the operator ends on the
            // end of the previous line (Vim's special case in `nv_left()`).
            if matches!(ctx.operator, Some(Operator::Delete | Operator::Change)) && len > 0 {
                pos.col = ByteCol::new(len);
                keep_end = true;
            }
            continue;
        }
        if ctx.operator.is_none() && i == 0 {
            return Err(MotionError::Failed);
        }
        break;
    }
    Ok(MotionOutcome {
        pos,
        kind: MotionKind::Exclusive,
        curswant: Curswant::Update,
        keep_end,
    })
}

fn right(
    ctx: &MotionContext<'_>,
    cursor: Position,
    n: usize,
    wrap: bool,
) -> Result<MotionOutcome, MotionError> {
    let mut pos = cursor;
    let mut inclusive = false;
    for i in 0..n {
        let slice = line_of(ctx.text, pos.line);
        let len = slice.len_bytes();
        let col = pos.col.get();
        let next = next_grapheme_boundary(slice, col);
        // Vim's `oneright()` fails on the last character; in Visual mode the cursor may move
        // onto the end of the line (`PAST_LINE`).
        let can_move = if ctx.visual {
            col < len
        } else {
            next.is_some_and(|next| next < len)
        };
        if can_move {
            pos.col = ByteCol::new(next.unwrap_or(len));
            continue;
        }
        if wrap && pos.line < ctx.text.last_line() {
            if ctx.operator.is_some() && !inclusive && len > 0 {
                // An operator first includes the last character, then the line break.
                inclusive = true;
            } else {
                pos = Position::new(pos.line.saturating_add(1), ByteCol::ZERO);
                inclusive = false;
            }
            continue;
        }
        if ctx.operator.is_none() {
            if i == 0 {
                return Err(MotionError::Failed);
            }
        } else if len > 0 {
            inclusive = true;
        }
        break;
    }
    Ok(MotionOutcome::new(
        pos,
        if inclusive {
            MotionKind::Inclusive
        } else {
            MotionKind::Exclusive
        },
        Curswant::Update,
    ))
}

/// `f`, `F`, `t`, and `T` (Vim's `searchc()`).
fn find(
    ctx: &MotionContext<'_>,
    cursor: Position,
    kind: FindKind,
    ch: char,
    n: usize,
    repeat: bool,
) -> Result<MotionOutcome, MotionError> {
    let slice = line_of(ctx.text, cursor.line);
    let len = slice.len_bytes();
    let forward = kind.is_forward();
    // `;` after `t` must move even when the character is next to the cursor
    // (`:help cpo-;`, which is not in the default 'cpoptions').
    let mut stop = !(repeat && n == 1 && kind.is_till());
    let mut col = cursor.col.get();
    let char_at = |col: usize| -> Option<char> {
        let index = slice.try_byte_to_char(col).ok()?;
        slice.get_char(index)
    };
    for _ in 0..n {
        loop {
            if forward {
                col = next_grapheme_boundary(slice, col).unwrap_or(len);
                if col >= len {
                    return Err(MotionError::Failed);
                }
            } else {
                if col == 0 {
                    return Err(MotionError::Failed);
                }
                col = prev_grapheme_boundary(slice, col).unwrap_or(0);
            }
            if char_at(col) == Some(ch) && stop {
                break;
            }
            stop = true;
        }
    }
    if kind.is_till() {
        col = if forward {
            prev_grapheme_boundary(slice, col).unwrap_or(0)
        } else {
            next_grapheme_boundary(slice, col).unwrap_or(len)
        };
    }
    Ok(MotionOutcome::new(
        Position::new(cursor.line, ByteCol::new(col)),
        if forward {
            MotionKind::Inclusive
        } else {
            MotionKind::Exclusive
        },
        Curswant::Update,
    ))
}

/// `w` and `W`, with the special cases of `cw` and of an operator on the last word of a line
/// (`:help w`, `:help cw`).
fn word_forward(
    ctx: &MotionContext<'_>,
    cursor: Position,
    n: usize,
    big: bool,
) -> Result<MotionOutcome, MotionError> {
    let mut w = Walker::new(ctx.text, cursor);
    let mut kind = MotionKind::Exclusive;
    let mut word_end = false;
    let mut flag = false;
    if ctx.operator == Some(Operator::Change) {
        let c = w.gchar();
        if c.is_some_and(|c| c != ' ' && c != '\t') {
            // "cw" on a non-blank acts like "ce", except that on the last character of a
            // word it changes just that character.
            kind = MotionKind::Inclusive;
            word_end = true;
            flag = true;
        }
    }
    let ok = if word_end {
        end_word(&mut w, n, big, flag, false, ctx.keywords)
    } else {
        fwd_word(&mut w, n, big, ctx.operator.is_some(), ctx.keywords)
    };
    let mut outcome = MotionOutcome::new(w.pos, kind, Curswant::Update);
    if w.pos > cursor {
        adjust_cursor(ctx, &mut outcome);
    }
    if !ok && ctx.operator.is_none() {
        return Err(MotionError::Failed);
    }
    Ok(outcome)
}

/// Vim's `adjust_cursor()`: the cursor may not stay on the end of a non-empty line outside
/// Visual mode; it moves onto the last character and the motion becomes inclusive.
fn adjust_cursor(ctx: &MotionContext<'_>, outcome: &mut MotionOutcome) {
    if ctx.visual {
        return;
    }
    let slice = line_of(ctx.text, outcome.pos.line);
    let len = slice.len_bytes();
    if outcome.pos.col.get() > 0 && outcome.pos.col.get() >= len {
        outcome.pos.col = ByteCol::new(prev_grapheme_boundary(slice, len).unwrap_or(0));
        outcome.kind = MotionKind::Inclusive;
    }
}

/// Vim's `fwd_word()`. With `eol`, the last word stops at the end of its line (for operators).
/// Returns `false` where Vim returns `FAIL`.
pub(crate) fn fwd_word(
    w: &mut Walker<'_>,
    count: usize,
    big: bool,
    eol: bool,
    keywords: &Keywords,
) -> bool {
    for remaining in (0..count).rev() {
        let sclass = w.class(big, keywords);
        // We always move at least one character, unless on the last character of the text.
        let last_line = w.pos.line >= w.last_line();
        let i = w.inc();
        if i == Step::Stop || (i != Step::Same && last_line) {
            return false;
        }
        if i != Step::Same && eol && remaining == 0 {
            return true;
        }
        // Go one character past the end of the current word, if any.
        if sclass != word::BLANK {
            while w.class(big, keywords) == sclass {
                let i = w.inc();
                if i == Step::Stop || (i != Step::Same && eol && remaining == 0) {
                    return true;
                }
            }
        }
        // Go to the next non-blank, stopping on an empty line.
        while w.class(big, keywords) == word::BLANK {
            if w.pos.col.get() == 0 && w.line_empty() {
                break;
            }
            let i = w.inc();
            if i == Step::Stop || (i != Step::Same && eol && remaining == 0) {
                return true;
            }
        }
    }
    true
}

/// Vim's `bck_word()`. With `stop`, a word the cursor is inside counts as one (text objects).
pub(crate) fn bck_word(
    w: &mut Walker<'_>,
    count: usize,
    big: bool,
    stop: bool,
    keywords: &Keywords,
) -> bool {
    let mut stop = stop;
    for _ in 0..count {
        let sclass = w.class(big, keywords);
        if w.dec() == Step::Stop {
            return false;
        }
        let mut finished = false;
        if !stop || sclass == w.class(big, keywords) || sclass == word::BLANK {
            // Skip the blanks before the word, stopping on an empty line.
            while w.class(big, keywords) == word::BLANK {
                if w.pos.col.get() == 0 && w.line_empty() {
                    finished = true;
                    break;
                }
                if w.dec() == Step::Stop {
                    return true;
                }
            }
            if !finished {
                // Move back to the start of this word.
                let class = w.class(big, keywords);
                while w.class(big, keywords) == class {
                    if w.dec() == Step::Stop {
                        return true;
                    }
                }
            }
        }
        if !finished {
            // Overshot: one character forward.
            w.inc();
        }
        stop = false;
    }
    true
}

/// Vim's `end_word()`. With `stop`, the end of the current word counts (for `cw`); with
/// `empty`, an empty line stops the motion (for text objects).
pub(crate) fn end_word(
    w: &mut Walker<'_>,
    count: usize,
    big: bool,
    stop: bool,
    empty: bool,
    keywords: &Keywords,
) -> bool {
    let mut stop = stop;
    for _ in 0..count {
        let sclass = w.class(big, keywords);
        if w.inc() == Step::Stop {
            return false;
        }
        let mut finished = false;
        if w.class(big, keywords) == sclass && sclass != word::BLANK {
            // In the middle of a word: move to its end.
            while w.class(big, keywords) == sclass {
                if w.inc() == Step::Stop {
                    return false;
                }
            }
        } else if !stop || sclass == word::BLANK {
            // At the end of a word: go to the end of the next one, skipping blanks first.
            while w.class(big, keywords) == word::BLANK {
                if w.pos.col.get() == 0 && w.line_empty() && empty {
                    finished = true;
                    break;
                }
                if w.inc() == Step::Stop {
                    return false;
                }
            }
            if !finished {
                let class = w.class(big, keywords);
                while w.class(big, keywords) == class {
                    if w.inc() == Step::Stop {
                        return false;
                    }
                }
            }
        }
        if !finished {
            // Overshot: one character back.
            w.dec();
        }
        stop = false;
    }
    true
}

/// Vim's `bckend_word()` (`ge`).
fn bckend_word(
    w: &mut Walker<'_>,
    count: usize,
    big: bool,
    eol: bool,
    keywords: &Keywords,
) -> bool {
    for _ in 0..count {
        let sclass = w.class(big, keywords);
        let i = w.dec();
        if i == Step::Stop {
            return false;
        }
        if eol && i == Step::NewLine {
            return true;
        }
        // Move back to before the start of this word.
        if sclass != word::BLANK {
            while w.class(big, keywords) == sclass {
                let i = w.dec();
                if i == Step::Stop || (eol && i == Step::NewLine) {
                    return true;
                }
            }
        }
        // Move back to the end of the previous word.
        while w.class(big, keywords) == word::BLANK {
            if w.pos.col.get() == 0 && w.line_empty() {
                break;
            }
            let i = w.dec();
            if i == Step::Stop || (eol && i == Step::NewLine) {
                return true;
            }
        }
    }
    true
}

/// The nroff macros that start paragraphs and sections (`:help 'paragraphs'`,
/// `:help 'sections'`), at their Vim defaults.
const PARAGRAPH_MACROS: &str = "IPLPPPQPP TPHPLIPpLpItpplpipbp";
const SECTION_MACROS: &str = "SHNHH HUnhsh";

fn in_macros(macros: &str, line: RopeSlice<'_>) -> bool {
    let mut chars = line.chars().skip(1);
    let a = chars.next();
    let b = chars.next();
    let bytes = macros.as_bytes();
    bytes.chunks(2).any(|pair| {
        let first = pair.first().map(|b| char::from(*b));
        let second = pair.get(1).map(|b| char::from(*b));
        // A macro of one letter is followed by a space in the option.
        first == a && (second == b || second == Some(' ') && (b.is_none() || b == Some(' ')))
    })
}

/// Vim's `startPS()`: does `line` start a paragraph or section? `para` is `None` for
/// paragraphs, `Some('{')` or `Some('}')` for sections; `both` also stops at `}`.
fn starts_paragraph(text: &Text, line: LineIdx, para: Option<char>, both: bool) -> bool {
    let slice = line_of(text, line);
    let first = slice.chars().next();
    if first == para || first == Some('\u{c}') || (both && first == Some('}')) {
        return true;
    }
    first == Some('.')
        && (in_macros(SECTION_MACROS, slice)
            || (para.is_none() && in_macros(PARAGRAPH_MACROS, slice)))
}

/// Vim's `findpar()`. Returns the new position and whether the motion is inclusive.
fn find_paragraph(
    text: &Text,
    start: LineIdx,
    forward: bool,
    count: usize,
    what: Option<char>,
    both: bool,
) -> Option<(Position, bool)> {
    let last = text.last_line().get();
    let mut curr = start.get();
    for remaining in (0..count).rev() {
        let mut did_skip = false;
        let mut first = true;
        loop {
            if text.line_len(LineIdx::new(curr)).unwrap_or(0) != 0 {
                did_skip = true;
            }
            if !first && did_skip && starts_paragraph(text, LineIdx::new(curr), what, both) {
                break;
            }
            first = false;
            let next = if forward {
                curr.checked_add(1).filter(|n| *n <= last)
            } else {
                curr.checked_sub(1)
            };
            match next {
                Some(next) => curr = next,
                None => {
                    if remaining > 0 {
                        return None;
                    }
                    break;
                }
            }
        }
    }
    if both && line_of(text, LineIdx::new(curr)).chars().next() == Some('}') {
        curr = (curr + 1).min(last);
    }
    let line = LineIdx::new(curr);
    if curr == last && what != Some('}') && forward {
        // The last line: put the cursor on its last character, inclusive.
        let slice = line_of(text, line);
        let len = slice.len_bytes();
        if len != 0 {
            let col = prev_grapheme_boundary(slice, len).unwrap_or(0);
            return Some((Position::new(line, ByteCol::new(col)), true));
        }
    }
    Some((Position::new(line, ByteCol::ZERO), false))
}

/// `]]`, `[[`, `][`, and `[]`.
fn section(
    ctx: &MotionContext<'_>,
    cursor: Position,
    motion: Motion,
    n: usize,
) -> Result<MotionOutcome, MotionError> {
    let (forward, what) = match motion {
        Motion::SectionForward => (true, '{'),
        Motion::SectionBackward => (false, '{'),
        Motion::SectionEndForward => (true, '}'),
        _ => (false, '}'),
    };
    // Vi compatible: "]]" with an operator also stops at '}'.
    let both = ctx.operator.is_some() && forward && what == '{';
    let (mut pos, inclusive) = find_paragraph(ctx.text, cursor.line, forward, n, Some(what), both)
        .ok_or(MotionError::Failed)?;
    if ctx.operator.is_none() {
        pos.col = first_non_blank(line_of(ctx.text, pos.line));
    }
    Ok(MotionOutcome::new(
        pos,
        if inclusive {
            MotionKind::Inclusive
        } else {
            MotionKind::Exclusive
        },
        Curswant::Update,
    ))
}

/// Vim's `findsent()`: the start of the `count`th next or previous sentence.
pub(crate) fn find_sentence(
    text: &Text,
    cursor: Position,
    forward: bool,
    count: usize,
) -> Option<Position> {
    let mut w = Walker::new(text, cursor);
    let step = |w: &mut Walker<'_>| if forward { w.incl() } else { w.decl() };
    for remaining in (0..count).rev() {
        // Each step depends only on the position, so a step that leaves it in place (at the
        // end or start of the text) would do so for the rest of the count.
        let before = w.pos;
        let mut noskip = false;
        let mut found = false;
        if w.gchar().is_none() {
            // On an empty line (or at the end of one), skip to a non-empty line.
            loop {
                if step(&mut w) == Step::Stop {
                    break;
                }
                if w.gchar().is_some() {
                    break;
                }
            }
            if forward {
                found = true;
            }
        } else if forward && w.pos.col.get() == 0 && starts_paragraph(text, w.pos.line, None, false)
        {
            // On the start of a paragraph, going forward: the next line.
            if w.pos.line >= text.last_line() {
                return None;
            }
            w = Walker::new(
                text,
                Position::new(w.pos.line.saturating_add(1), ByteCol::ZERO),
            );
            found = true;
        } else if !forward {
            w.decl();
        }
        if !found {
            // Go back to the previous non-white, non-punctuation character.
            let mut found_dot = false;
            while let Some(c) = w
                .gchar()
                .filter(|c| matches!(c, ' ' | '\t' | '.' | '!' | '?' | ')' | ']' | '"' | '\''))
            {
                let mut t = w;
                if t.decl() == Step::Stop || (t.line_empty() && forward) {
                    break;
                }
                if found_dot {
                    break;
                }
                if matches!(c, '.' | '!' | '?') {
                    found_dot = true;
                }
                if matches!(c, ')' | ']' | '"' | '\'')
                    && !t
                        .gchar()
                        .is_some_and(|tc| matches!(tc, '.' | '!' | '?' | ')' | ']' | '"' | '\''))
                {
                    break;
                }
                w.decl();
            }
            // Find the end of the sentence.
            let start_line = w.pos.line;
            loop {
                let c = w.gchar();
                if c.is_none()
                    || (w.pos.col.get() == 0 && starts_paragraph(text, w.pos.line, None, false))
                {
                    if !forward && w.pos.line != start_line {
                        w = Walker::new(
                            text,
                            Position::new(w.pos.line.saturating_add(1), ByteCol::ZERO),
                        );
                    }
                    break;
                }
                if matches!(c, Some('.' | '!' | '?')) {
                    let mut t = w;
                    let mut at_end = false;
                    loop {
                        if t.inc() == Step::Stop {
                            at_end = true;
                            break;
                        }
                        if !t
                            .gchar()
                            .is_some_and(|tc| matches!(tc, ')' | ']' | '"' | '\''))
                        {
                            break;
                        }
                    }
                    let tc = t.gchar();
                    if at_end || tc.is_none() || matches!(tc, Some(' ' | '\t')) {
                        w = t;
                        if w.gchar().is_none() {
                            // Skip the end of the line.
                            w.inc();
                        }
                        break;
                    }
                }
                if step(&mut w) == Step::Stop {
                    if remaining > 0 {
                        return None;
                    }
                    noskip = true;
                    break;
                }
            }
        }
        // Skip white space.
        while !noskip && matches!(w.gchar(), Some(' ' | '\t')) {
            if w.incl() == Step::Stop {
                break;
            }
        }
        if w.pos == before {
            break;
        }
    }
    Some(w.pos)
}

/// `%`: find the next bracket on the line at or after the cursor and jump to its match
/// (`:help %`). Brackets come from `matchpairs`; C comments `/* */` match too.
fn match_pair(ctx: &MotionContext<'_>, cursor: Position) -> Option<Position> {
    let slice = line_of(ctx.text, cursor.line);
    let mut col = cursor.col.get();
    let len = slice.len_bytes();
    let char_at = |col: usize| -> Option<char> {
        let index = slice.try_byte_to_char(col).ok()?;
        slice.get_char(index)
    };
    // C comments: with the cursor on "/*" or "*/".
    if let Some(pos) = comment_match(ctx.text, cursor) {
        return Some(pos);
    }
    while col < len {
        let c = char_at(col)?;
        if let Some((open, close)) = ctx.matchpairs.iter().find(|(o, cl)| *o == c || *cl == c) {
            let forward = *open == c;
            return find_match(
                ctx.text,
                Position::new(cursor.line, ByteCol::new(col)),
                *open,
                *close,
                forward,
                1,
            );
        }
        col = next_grapheme_boundary(slice, col).unwrap_or(len);
    }
    None
}

/// With the cursor on `/*` or `*/`, the other end of the comment.
fn comment_match(text: &Text, cursor: Position) -> Option<Position> {
    let offset = text.position_to_byte(cursor).ok()?.get();
    let at = |i: usize| text.byte(crate::core::text::ByteIdx::new(i));
    let c = at(offset)?;
    let next = at(offset + 1);
    let prev = offset.checked_sub(1).and_then(at);
    let whole = text.as_slice();
    let to_pos = |i: usize| {
        text.byte_to_position(crate::core::text::ByteIdx::new(i))
            .ok()
    };
    match (c, next, prev) {
        (b'/', Some(b'*'), _) | (b'*', _, Some(b'/')) => {
            let from = if c == b'/' { offset + 2 } else { offset + 1 };
            let rest = whole.get_byte_slice(from..)?.to_string();
            to_pos(rest.find("*/")? + from + 1)
        }
        (b'*', Some(b'/'), _) | (b'/', _, Some(b'*')) => {
            let upto = if c == b'*' { offset } else { offset - 1 };
            let before = whole.get_byte_slice(..upto)?.to_string();
            to_pos(before.rfind("/*")?)
        }
        _ => None,
    }
}

/// Searches from `from` (on a bracket, which is skipped) for the `count`th unmatched
/// `close` going forward or `open` going backward, counting nesting.
fn find_match(
    text: &Text,
    from: Position,
    open: char,
    close: char,
    forward: bool,
    count: usize,
) -> Option<Position> {
    let mut w = Walker::new(text, from);
    let mut depth = 0usize;
    let mut remaining = count;
    loop {
        let step = if forward { w.inc() } else { w.dec() };
        if step == Step::Stop {
            return None;
        }
        let Some(c) = w.gchar() else { continue };
        let (same, target) = if forward {
            (open, close)
        } else {
            (close, open)
        };
        if c == same && same != target {
            depth += 1;
        } else if c == target {
            if depth == 0 {
                remaining -= 1;
                if remaining == 0 {
                    return Some(w.pos);
                }
            } else {
                depth -= 1;
            }
        }
    }
}

/// `[(`, `[{`, `])`, `]}`: the `count`th unmatched bracket.
fn unmatched(text: &Text, cursor: Position, bracket: char, count: usize) -> Option<Position> {
    let (open, close, forward) = match bracket {
        '(' => ('(', ')', false),
        '{' => ('{', '}', false),
        ')' => ('(', ')', true),
        _ => ('{', '}', true),
    };
    find_match(text, cursor, open, close, forward, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx<'a>(text: &'a Text, keywords: &'a Keywords) -> MotionContext<'a> {
        MotionContext {
            text,
            keywords,
            tabstop: 8,
            whichwrap: WhichWrap {
                backspace: true,
                space: true,
                h: false,
                l: false,
            },
            matchpairs: &[('(', ')'), ('{', '}'), ('[', ']')],
            operator: None,
            visual: false,
            startofline: true,
            curswant: Some(DisplayCol::ZERO),
            last_find: None,
        }
    }

    fn at(line: usize, col: usize) -> Position {
        Position::new(LineIdx::new(line), ByteCol::new(col))
    }

    fn run(s: &str, from: Position, motion: Motion, count: usize) -> Result<Position, MotionError> {
        let text = Text::from(s);
        let keywords = Keywords::default();
        apply(&ctx(&text, &keywords), from, motion, Count::new(count)).map(|o| o.pos)
    }

    #[test]
    fn word_motions_follow_classes() {
        let w = Motion::WordForward { big: false };
        assert_eq!(run("foo.bar baz", at(0, 0), w, 1), Ok(at(0, 3)));
        assert_eq!(run("foo.bar baz", at(0, 0), w, 3), Ok(at(0, 8)));
        assert_eq!(
            run(
                "foo.bar baz",
                at(0, 0),
                Motion::WordForward { big: true },
                1
            ),
            Ok(at(0, 8))
        );
        // `w` stops on an empty line.
        assert_eq!(run("a\n\nb", at(0, 0), w, 1), Ok(at(1, 0)));
        // On the last word of the text `w` goes to its last character; on the last character
        // it fails.
        assert_eq!(run("one two", at(0, 4), w, 1), Ok(at(0, 6)));
        assert_eq!(run("one two", at(0, 6), w, 1), Err(MotionError::Failed));
        assert_eq!(
            run("one two", at(0, 6), Motion::WordBackward { big: false }, 1),
            Ok(at(0, 4))
        );
        assert_eq!(
            run("one two", at(0, 0), Motion::WordEnd { big: false }, 1),
            Ok(at(0, 2))
        );
        assert_eq!(
            run(
                "one two",
                at(0, 5),
                Motion::WordEndBackward { big: false },
                1
            ),
            Ok(at(0, 2))
        );
        assert_eq!(run("漢字かな", at(0, 0), w, 1), Ok(at(0, 6)));
    }

    #[test]
    fn find_and_till_stay_on_the_line() {
        let f = |kind, ch| Motion::Find { kind, ch };
        assert_eq!(
            run("a,b,c", at(0, 0), f(FindKind::Forward, ','), 2),
            Ok(at(0, 3))
        );
        assert_eq!(
            run("a,b,c", at(0, 0), f(FindKind::TillForward, 'c'), 1),
            Ok(at(0, 3))
        );
        assert_eq!(
            run("a,b,c", at(0, 4), f(FindKind::Backward, 'a'), 1),
            Ok(at(0, 0))
        );
        assert_eq!(
            run("a,b,c", at(0, 4), f(FindKind::TillBackward, 'a'), 1),
            Ok(at(0, 1))
        );
        assert_eq!(
            run("a,b,c", at(0, 0), f(FindKind::Forward, 'z'), 1),
            Err(MotionError::Failed)
        );
        assert_eq!(
            run("aé,b", at(0, 0), f(FindKind::Forward, ','), 1),
            Ok(at(0, 3))
        );
    }

    #[test]
    fn paragraphs_and_sentences() {
        let text = "a\nb\n\nc\nd";
        assert_eq!(
            run(text, at(0, 0), Motion::ParagraphForward, 1),
            Ok(at(2, 0))
        );
        assert_eq!(
            run(text, at(0, 0), Motion::ParagraphForward, 2),
            Ok(at(4, 0))
        );
        assert_eq!(
            run(text, at(4, 0), Motion::ParagraphBackward, 1),
            Ok(at(2, 0))
        );
        let s = "One. Two!  Three";
        assert_eq!(run(s, at(0, 0), Motion::SentenceForward, 1), Ok(at(0, 5)));
        assert_eq!(run(s, at(0, 5), Motion::SentenceForward, 1), Ok(at(0, 11)));
        assert_eq!(run(s, at(0, 11), Motion::SentenceBackward, 1), Ok(at(0, 5)));
    }

    #[test]
    fn brackets_match_with_nesting() {
        assert_eq!(
            run("f(a(b)c)", at(0, 0), Motion::MatchPair, 1),
            Ok(at(0, 7))
        );
        assert_eq!(
            run("f(a(b)c)", at(0, 7), Motion::MatchPair, 1),
            Ok(at(0, 1))
        );
        assert_eq!(
            run("{\n(x)\n}", at(1, 1), Motion::Unmatched { bracket: '{' }, 1),
            Ok(at(0, 0))
        );
        assert_eq!(
            run("{\n(x)\n}", at(1, 1), Motion::Unmatched { bracket: ')' }, 1),
            Ok(at(1, 2))
        );
        assert_eq!(
            run("no brackets", at(0, 0), Motion::MatchPair, 1),
            Err(MotionError::Failed)
        );
        assert_eq!(
            run("/* a */ b", at(0, 0), Motion::MatchPair, 1),
            Ok(at(0, 6))
        );
    }

    #[test]
    fn vertical_motions_keep_the_column_and_stop_at_the_ends() {
        assert_eq!(run("abc\nd\nefg", at(0, 2), Motion::Down, 5), Ok(at(2, 0)));
        assert_eq!(
            run("abc", at(0, 0), Motion::Down, 1),
            Err(MotionError::Failed)
        );
        assert_eq!(run("a\n  b", at(0, 0), Motion::NextLine, 1), Ok(at(1, 2)));
        assert_eq!(run("a\nb\nc", at(0, 0), Motion::GotoLine, 1), Ok(at(0, 0)));
        assert_eq!(run("a\nb\nc", at(0, 0), Motion::GotoLine, 9), Ok(at(2, 0)));
        assert_eq!(
            run("a\nb\nc\nd", at(0, 0), Motion::Percent, 50),
            Ok(at(1, 0))
        );
    }

    #[test]
    fn line_end_motions() {
        assert_eq!(run("abc  ", at(0, 0), Motion::LineEnd, 1), Ok(at(0, 4)));
        assert_eq!(
            run("abc  ", at(0, 0), Motion::LastNonBlank, 1),
            Ok(at(0, 2))
        );
        assert_eq!(
            run("  abc", at(0, 4), Motion::FirstNonBlank, 1),
            Ok(at(0, 2))
        );
        assert_eq!(run("a\tb", at(0, 0), Motion::Column, 5), Ok(at(0, 1)));
        assert_eq!(
            run("ab", at(0, 0), Motion::LineEnd, 2),
            Err(MotionError::Failed)
        );
    }

    #[test]
    fn space_and_backspace_wrap() {
        assert_eq!(run("ab\ncd", at(0, 1), Motion::SpaceRight, 1), Ok(at(1, 0)));
        assert_eq!(
            run("ab\ncd", at(1, 0), Motion::BackspaceLeft, 1),
            Ok(at(0, 1))
        );
        assert_eq!(
            run("ab\ncd", at(1, 0), Motion::Left, 1),
            Err(MotionError::Failed)
        );
    }
}
