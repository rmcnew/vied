//! Diff mode's comparison of buffers (design §13, D22, `:help diff`).
//!
//! Two to four buffers are compared as Vim compares them: each buffer after the first is
//! diffed against the first, line by line, with `imara-diff`; overlapping or touching changes
//! (in the first buffer's lines) merge into one [`Block`], which gives every buffer's range of
//! lines in it. Between blocks, the buffers have runs of equal lines of the same length, so a
//! line outside the blocks corresponds to the line at the same offset in every other buffer.
//!
//! From the blocks come everything the display needs, as Vim's `diff_check()`,
//! `diff_find_change()`, and `diff_infold()` compute it: whether a line is changed or added,
//! the filler lines that keep corresponding lines aligned, the changed text within a changed
//! line (a character diff), and the unchanged regions far enough from a change to collapse.

mod options;

use std::borrow::Cow;
use std::ops::Range;

use contracts::*;
use imara_diff::{Diff, IndentHeuristic, IndentLevel, InternedInput};

use crate::core::buffer::BufferId;
use crate::core::text::{LineIdx, Text};

pub use options::{
    Algorithm, DEFAULT_CONTEXT, DiffOptError, DiffOptReason, DiffOptions, ITEMS, Inline,
};

/// The most buffers a diff compares (plan M6.1: groups of two to four).
pub const MAX_BUFFERS: usize = 4;

/// Lines longer than this, in bytes, get one `DiffText` span from the first difference to the
/// last instead of a character diff, which would cost too much on every change.
const INLINE_LIMIT: usize = 4_096;

/// `imara-diff` takes fewer tokens than `i32::MAX`.
const MAX_TOKENS: usize = i32::MAX as usize - 1;

/// A change between two sequences of lines: the lines `before` of the first were replaced
/// by the lines `after` of the second. Either range may be empty; an empty range starts at
/// the index of the line after the change.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Hunk {
    /// The lines of the first sequence.
    pub before: Range<usize>,
    /// The lines of the second sequence.
    pub after: Range<usize>,
}

/// A comparison that could not be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DiffError {
    /// A text has more lines than the diff library takes.
    #[error("too many lines to compare: {lines}")]
    TooLarge {
        /// The number of lines.
        lines: usize,
    },
}

/// The number of lines diff mode compares in `text`: an empty buffer has none, as in Vim.
#[must_use]
pub fn line_count(text: &Text) -> usize {
    if text.is_empty() { 0 } else { text.len_lines() }
}

/// The lines of `text` as diff mode compares them, without their line breaks.
fn text_lines(text: &Text) -> Vec<Cow<'_, str>> {
    text.lines_from(LineIdx::ZERO)
        .take(line_count(text))
        .map(|slice| match slice.as_str() {
            Some(s) => Cow::Borrowed(s),
            None => Cow::Owned(slice.to_string()),
        })
        .collect()
}

/// Diffs two lists of lines.
///
/// # Errors
///
/// Returns [`DiffError::TooLarge`] if a list has more lines than the diff library takes.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::diff::{DiffOptions, Hunk, diff_lines};
///
/// let hunks = diff_lines(&["a", "b", "c"], &["a", "B", "c", "d"], &DiffOptions::default())?;
/// assert_eq!(hunks, [Hunk { before: 1..2, after: 1..2 }, Hunk { before: 3..3, after: 3..4 }]);
/// # Ok(())
/// # }
/// ```
#[test_ensures(ret.as_ref().is_ok_and(|hunks| hunks_fit(hunks, before.len(), after.len())),
    "the hunks are ordered and within the lines")]
pub fn diff_lines<S: AsRef<str>>(
    before: &[S],
    after: &[S],
    options: &DiffOptions,
) -> Result<Vec<Hunk>, DiffError> {
    let lines = before.len().max(after.len());
    if lines > MAX_TOKENS {
        return Err(DiffError::TooLarge { lines });
    }
    let mut input: InternedInput<Cow<'_, str>> = InternedInput::default();
    input.reserve(token_count(before.len()), token_count(after.len()));
    input.update_before(before.iter().map(|l| normalize(l.as_ref(), options)));
    input.update_after(after.iter().map(|l| normalize(l.as_ref(), options)));
    let algorithm = match options.algorithm {
        Algorithm::Histogram => imara_diff::Algorithm::Histogram,
        Algorithm::Myers => imara_diff::Algorithm::Myers,
    };
    let mut diff = Diff::compute(algorithm, &input);
    if options.indent_heuristic {
        let interner = &input.interner;
        diff.postprocess_with_heuristic(
            &input,
            IndentHeuristic::new(|token| {
                IndentLevel::for_ascii_line(interner[token].as_bytes().iter().copied(), 8)
            }),
        );
    } else {
        // Without a heuristic, changes slide as far down as they can, as in Vim's xdiff.
        diff.postprocess_no_heuristic(&input);
    }
    let blank = |line: &S| is_blank(line.as_ref(), options);
    Ok(diff
        .hunks()
        .map(|h| Hunk {
            before: index(h.before.start)..index(h.before.end),
            after: index(h.after.start)..index(h.after.end),
        })
        .filter(|h| {
            // `iblank`: a change of blank lines only is no change (xdiff's
            // XDF_IGNORE_BLANK_LINES).
            !options.ignore_blank
                || !(before
                    .get(h.before.clone())
                    .is_some_and(|l| l.iter().all(blank))
                    && after
                        .get(h.after.clone())
                        .is_some_and(|l| l.iter().all(blank)))
        })
        .collect())
}

/// Diffs two texts line by line.
///
/// # Errors
///
/// Returns [`DiffError::TooLarge`] if a text has more lines than the diff library takes.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::diff::{DiffOptions, diff_texts};
/// use guru::core::text::Text;
///
/// let hunks = diff_texts(&Text::from("a\nb"), &Text::from("a\nc"), &DiffOptions::default())?;
/// assert_eq!(hunks.len(), 1);
/// assert_eq!(hunks[0].before, 1..2);
/// # Ok(())
/// # }
/// ```
pub fn diff_texts(
    before: &Text,
    after: &Text,
    options: &DiffOptions,
) -> Result<Vec<Hunk>, DiffError> {
    diff_lines(&text_lines(before), &text_lines(after), options)
}

/// Whether hunks are in order, apart, and within sequences of `before` and `after` lines.
#[cfg(test)]
fn hunks_fit(hunks: &[Hunk], before: usize, after: usize) -> bool {
    hunks.windows(2).all(|pair| match pair {
        [a, b] => a.before.end < b.before.start && a.after.end < b.after.start,
        _ => true,
    }) && hunks.iter().all(|h| {
        h.before.start <= h.before.end
            && h.after.start <= h.after.end
            && h.before.end <= before
            && h.after.end <= after
            && !(h.before.is_empty() && h.after.is_empty())
    })
}

fn token_count(lines: usize) -> u32 {
    u32::try_from(lines).unwrap_or(u32::MAX)
}

fn index(token: u32) -> usize {
    usize::try_from(token).unwrap_or(usize::MAX)
}

/// White space as xdiff's `XDL_ISSPACE` has it.
fn is_white(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// A line as the ignore items of 'diffopt' compare it.
fn normalize<'a>(line: &'a str, options: &DiffOptions) -> Cow<'a, str> {
    if !options.ignores_any() {
        return Cow::Borrowed(line);
    }
    let line = if options.ignore_white || options.ignore_white_eol {
        line.trim_end_matches(is_white)
    } else {
        line
    };
    let mut out = String::with_capacity(line.len());
    let mut in_white = false;
    for c in line.chars() {
        if is_white(c) && (options.ignore_white_all || options.ignore_white) {
            // `iwhite`: a run of white space equals any other run.
            if !options.ignore_white_all && !in_white {
                out.push(' ');
            }
            in_white = true;
            continue;
        }
        in_white = false;
        if options.ignore_case {
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Whether a line is blank for `iblank`: empty, or only white space when white space is
/// ignored (xdiff's `xdl_blankline()`).
fn is_blank(line: &str, options: &DiffOptions) -> bool {
    if options.ignore_white || options.ignore_white_all || options.ignore_white_eol {
        line.chars().all(is_white)
    } else {
        line.is_empty()
    }
}

/// How one buffer's lines in a block compare with the other buffers' (Vim's `diff_check()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SideKind {
    /// The lines differ from another buffer's.
    Changed,
    /// Another buffer has no lines here, and the buffers that have lines agree.
    Added,
    /// The lines equal every other buffer's that has lines here (a third buffer changed).
    #[default]
    Same,
}

/// What diff mode shows for a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineStatus<'a> {
    /// The line is outside every change, or equal to the other buffers' lines.
    Same,
    /// No other buffer has a line here (`DiffAdd`).
    Added,
    /// The line differs from another buffer's (`DiffChange`), with the byte ranges of the
    /// text that differs (`DiffText`).
    Changed(&'a [Range<usize>]),
}

/// One buffer's part of a [`Block`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Side {
    start: usize,
    count: usize,
    kind: SideKind,
    /// For each line of the side: `None` for a line no other buffer has at its offset, or the
    /// byte ranges that differ.
    marks: Vec<Option<Vec<Range<usize>>>>,
}

impl Side {
    /// The first line; for a side with no lines, the line after the change.
    #[must_use]
    pub fn start(&self) -> usize {
        self.start
    }

    /// The number of lines.
    #[must_use]
    pub fn count(&self) -> usize {
        self.count
    }

    /// The lines.
    #[must_use]
    pub fn lines(&self) -> Range<usize> {
        self.start..self.start + self.count
    }

    /// How the lines compare with the other buffers'.
    #[must_use]
    pub fn kind(&self) -> SideKind {
        self.kind
    }
}

/// A change: for each buffer, the lines that differ between the buffers (Vim's `diff_T`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Block {
    sides: Vec<Side>,
}

impl Block {
    /// The part of buffer `index` (in the order the buffers were given).
    #[must_use]
    pub fn side(&self, index: usize) -> Option<&Side> {
        self.sides.get(index)
    }

    /// The most lines any buffer has in the block: the rows it takes on the screen.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.sides.iter().map(|s| s.count).max().unwrap_or(0)
    }
}

/// An unchanged region far enough from every change to collapse into one summary line.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Region {
    /// The region's first line in the first buffer, which names it in every buffer.
    pub key: usize,
    /// The region's lines in the buffer asked about.
    pub lines: Range<usize>,
}

/// The comparison of two to four buffers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Comparison {
    blocks: Vec<Block>,
    /// The number of lines of each buffer.
    lines: Vec<usize>,
    filler: bool,
    context: usize,
}

/// Compares texts; the first is the one the others are diffed against, as in Vim.
///
/// # Errors
///
/// Returns [`DiffError::TooLarge`] if a text has more lines than the diff library takes.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::diff::{DiffOptions, LineStatus, compare};
/// use guru::core::text::Text;
///
/// let a = Text::from("one\ntwo\nthree");
/// let b = Text::from("one\nTWO\nthree\nfour");
/// let comparison = compare(&[&a, &b], &DiffOptions::default())?;
/// assert_eq!(comparison.status(0, 0), LineStatus::Same);
/// assert!(matches!(comparison.status(0, 1), LineStatus::Changed(_)));
/// assert_eq!(comparison.status(1, 3), LineStatus::Added);
/// // The line after the end of `a` has a filler line above it, for "four".
/// assert_eq!(comparison.filler_above(0, 3), 1);
/// # Ok(())
/// # }
/// ```
#[test_ensures(ret.as_ref().is_ok_and(|c| c.is_consistent()), "blocks align every buffer")]
pub fn compare(texts: &[&Text], options: &DiffOptions) -> Result<Comparison, DiffError> {
    let lines: Vec<Vec<Cow<'_, str>>> = texts.iter().map(|t| text_lines(t)).collect();
    compare_lines(&lines, options)
}

/// [`compare`] on lists of lines.
///
/// # Errors
///
/// Returns [`DiffError::TooLarge`] if a list has more lines than the diff library takes.
#[test_ensures(ret.as_ref().is_ok_and(|c| c.is_consistent()), "blocks align every buffer")]
pub fn compare_lines<S: AsRef<str>>(
    buffers: &[Vec<S>],
    options: &DiffOptions,
) -> Result<Comparison, DiffError> {
    let mut comparison = Comparison {
        blocks: Vec::new(),
        lines: buffers.iter().map(Vec::len).collect(),
        filler: options.filler,
        context: options.context,
    };
    let Some((first, others)) = buffers.split_first() else {
        return Ok(comparison);
    };
    if others.is_empty() {
        return Ok(comparison);
    }
    let hunks = others
        .iter()
        .map(|other| diff_lines(first, other, options))
        .collect::<Result<Vec<_>, _>>()?;
    comparison.blocks = merge(&hunks);
    for block in &mut comparison.blocks {
        mark_block(block, buffers, options);
    }
    Ok(comparison)
}

/// Merges the hunks of each buffer against the first into blocks, in the first buffer's
/// lines: hunks that overlap or touch there become one block (Vim's `diff_read()`).
fn merge(hunks: &[Vec<Hunk>]) -> Vec<Block> {
    // The first buffer's lines of every hunk, in order.
    let mut spans: Vec<Range<usize>> = hunks.iter().flatten().map(|h| h.before.clone()).collect();
    spans.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::new();
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
    }
    // For each other buffer: the next hunk to place, and how many more lines it has than the
    // first buffer up to there.
    let mut next = vec![0usize; hunks.len()];
    let mut delta = vec![0isize; hunks.len()];
    merged
        .into_iter()
        .map(|span| {
            let mut sides = Vec::with_capacity(hunks.len() + 1);
            sides.push(Side {
                start: span.start,
                count: span.end - span.start,
                ..Side::default()
            });
            for (j, buffer_hunks) in hunks.iter().enumerate() {
                let (Some(at), Some(offset)) = (next.get_mut(j), delta.get_mut(j)) else {
                    continue;
                };
                let first = *at;
                while buffer_hunks
                    .get(*at)
                    .is_some_and(|h| h.before.start >= span.start && h.before.end <= span.end)
                {
                    *at += 1;
                }
                let inside = buffer_hunks.get(first..*at).unwrap_or_default();
                let range = match (inside.first(), inside.last()) {
                    (Some(a), Some(z)) => {
                        // Lines outside the hunks but inside the block correspond one to one.
                        let start = a.after.start - (a.before.start - span.start);
                        let end = z.after.end + (span.end - z.before.end);
                        for h in inside {
                            *offset += signed(h.after.len()) - signed(h.before.len());
                        }
                        start..end
                    }
                    _ => shift(span.start, *offset)..shift(span.end, *offset),
                };
                sides.push(Side {
                    start: range.start,
                    count: range.end.saturating_sub(range.start),
                    ..Side::default()
                });
            }
            Block { sides }
        })
        .collect()
}

fn signed(n: usize) -> isize {
    isize::try_from(n).unwrap_or(isize::MAX)
}

fn shift(line: usize, offset: isize) -> usize {
    line.checked_add_signed(offset).unwrap_or(0)
}

/// Decides how each side of a block compares (Vim's `diff_check()`), and the changed text of
/// each changed line (Vim's `diff_find_change()`).
fn mark_block<S: AsRef<str>>(block: &mut Block, buffers: &[Vec<S>], options: &DiffOptions) {
    let lines_of = |side: &Side, buffer: usize| -> Vec<&str> {
        buffers
            .get(buffer)
            .and_then(|b| b.get(side.lines()))
            .map(|l| l.iter().map(AsRef::as_ref).collect())
            .unwrap_or_default()
    };
    let all: Vec<Vec<&str>> = block
        .sides
        .iter()
        .enumerate()
        .map(|(i, side)| lines_of(side, i))
        .collect();
    let counts: Vec<usize> = block.sides.iter().map(|s| s.count).collect();
    for (idx, side) in block.sides.iter_mut().enumerate() {
        if side.count == 0 {
            continue;
        }
        let mut zero = false;
        let mut changed = false;
        for (i, &count) in counts.iter().enumerate() {
            if i == idx {
                continue;
            }
            if count == 0 {
                zero = true;
            } else if count != side.count {
                changed = true;
            }
        }
        if !changed {
            let mine = all.get(idx);
            changed = all.iter().enumerate().any(|(i, theirs)| {
                i != idx
                    && !theirs.is_empty()
                    && mine.is_some_and(|mine| {
                        mine.iter()
                            .zip(theirs)
                            .any(|(a, b)| normalize(a, options) != normalize(b, options))
                    })
            });
        }
        side.kind = if changed {
            SideKind::Changed
        } else if zero {
            SideKind::Added
        } else {
            SideKind::Same
        };
        if side.kind != SideKind::Changed {
            continue;
        }
        let mine = all.get(idx).map(Vec::as_slice).unwrap_or_default();
        side.marks = mine
            .iter()
            .enumerate()
            .map(|(off, line)| {
                let others: Vec<&str> = all
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != idx)
                    .filter_map(|(_, theirs)| theirs.get(off).copied())
                    .collect();
                if others.is_empty() {
                    // No other buffer has a line at this offset: shown as added.
                    return None;
                }
                let mut spans: Vec<Range<usize>> = others
                    .iter()
                    .flat_map(|other| inline_changes(line, other, options))
                    .collect();
                spans.sort_by_key(|r| (r.start, r.end));
                let mut merged: Vec<Range<usize>> = Vec::with_capacity(spans.len());
                for span in spans {
                    match merged.last_mut() {
                        Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
                        _ => merged.push(span),
                    }
                }
                Some(merged)
            })
            .collect();
    }
}

/// A character of a line as the inline diff compares it: its bytes in the line and what it
/// is compared as. With `icase` a character whose lowercase form is several characters
/// (`İ` is `i` and a combining dot) is one piece for each of them, all with its bytes, so
/// that the pieces compare as [`normalize`] compares the line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Piece {
    bytes: Range<usize>,
    value: char,
}

/// The characters of a line as the ignore items of 'diffopt' compare them: with `iwhiteall`
/// white space is left out, with `iwhite` a run of it is one space, and with `iwhite` or
/// `iwhiteeol` white space at the end is left out.
fn pieces(line: &str, options: &DiffOptions) -> Vec<Piece> {
    let end = if options.ignore_white || options.ignore_white_eol {
        line.trim_end_matches(is_white).len()
    } else {
        line.len()
    };
    let mut out: Vec<Piece> = Vec::with_capacity(end);
    for (at, c) in line.get(..end).unwrap_or(line).char_indices() {
        let bytes = at..at + c.len_utf8();
        if is_white(c) && options.ignore_white_all {
            continue;
        }
        if is_white(c) && options.ignore_white {
            if let Some(last) = out
                .last_mut()
                .filter(|p| p.value == ' ' && p.bytes.end == at)
            {
                last.bytes.end = bytes.end;
                continue;
            }
            out.push(Piece { bytes, value: ' ' });
            continue;
        }
        if options.ignore_case {
            out.extend(c.to_lowercase().map(|value| Piece {
                bytes: bytes.clone(),
                value,
            }));
        } else {
            out.push(Piece { bytes, value: c });
        }
    }
    out
}

/// The byte ranges of `line` that differ from `other`, as 'diffopt' `inline:` asks.
///
/// # Examples
///
/// ```
/// use guru::core::diff::{DiffOptions, Inline, inline_changes};
///
/// let options = DiffOptions::default();
/// assert_eq!(inline_changes("let x = 1;", "let y = 1;", &options), [4..5]);
/// let simple = DiffOptions { inline: Inline::Simple, ..DiffOptions::default() };
/// assert_eq!(inline_changes("a1b2c", "a9b9c", &simple), [1..4]);
/// ```
#[must_use]
#[test_ensures(ret.iter().all(|r| r.start < r.end && r.end <= line.len()
    && line.is_char_boundary(r.start) && line.is_char_boundary(r.end)),
    "the ranges are whole characters of the line")]
pub fn inline_changes(line: &str, other: &str, options: &DiffOptions) -> Vec<Range<usize>> {
    let mine = pieces(line, options);
    let theirs = pieces(other, options);
    let simple =
        options.inline == Inline::Simple || line.len() > INLINE_LIMIT || other.len() > INLINE_LIMIT;
    match options.inline {
        Inline::None => Vec::new(),
        _ if simple => simple_change(&mine, &theirs).into_iter().collect(),
        _ => char_changes(&mine, &theirs),
    }
}

/// From the first piece that differs to the last (Vim's classic `DiffText`).
fn simple_change(mine: &[Piece], theirs: &[Piece]) -> Option<Range<usize>> {
    let prefix = mine
        .iter()
        .zip(theirs)
        .take_while(|(a, b)| a.value == b.value)
        .count();
    let room = mine.len().min(theirs.len()) - prefix;
    let suffix = mine
        .iter()
        .rev()
        .zip(theirs.iter().rev())
        .take(room)
        .take_while(|(a, b)| a.value == b.value)
        .count();
    let changed = mine.get(prefix..mine.len() - suffix)?;
    let (first, last) = (changed.first()?, changed.last()?);
    Some(first.bytes.start..last.bytes.end)
}

/// The runs of pieces a character diff finds changed.
fn char_changes(mine: &[Piece], theirs: &[Piece]) -> Vec<Range<usize>> {
    let mut input: InternedInput<char> = InternedInput::default();
    input.reserve(token_count(mine.len()), token_count(theirs.len()));
    input.update_before(mine.iter().map(|p| p.value));
    input.update_after(theirs.iter().map(|p| p.value));
    // The histogram algorithm does not suit a small alphabet such as characters.
    let mut diff = Diff::compute(imara_diff::Algorithm::Myers, &input);
    diff.postprocess_no_heuristic(&input);
    diff.hunks()
        .filter_map(|h| {
            let changed = mine.get(index(h.before.start)..index(h.before.end))?;
            Some(changed.first()?.bytes.start..changed.last()?.bytes.end)
        })
        .collect()
}

impl Comparison {
    /// The number of buffers compared.
    #[must_use]
    pub fn buffers(&self) -> usize {
        self.lines.len()
    }

    /// The changes, in order.
    #[must_use]
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// Whether the buffers differ.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.blocks.is_empty()
    }

    /// The index of the first block that ends after `line` of buffer `index`, or that holds
    /// no lines of it there: the block holding `line`, or the next one.
    fn block_from(&self, index: usize, line: usize) -> usize {
        self.blocks.partition_point(|b| {
            b.side(index)
                .is_some_and(|s| s.start + s.count <= line && !(s.count == 0 && s.start == line))
        })
    }

    /// The block holding `line` of buffer `index`, if any.
    #[must_use]
    pub fn block_at(&self, index: usize, line: usize) -> Option<(usize, &Block)> {
        let at = self.block_from(index, line);
        let block = self.blocks.get(at)?;
        block
            .side(index)
            .is_some_and(|s| s.lines().contains(&line))
            .then_some((at, block))
    }

    /// How `line` of buffer `index` compares with the other buffers.
    #[must_use]
    pub fn status(&self, index: usize, line: usize) -> LineStatus<'_> {
        let Some((_, block)) = self.block_at(index, line) else {
            return LineStatus::Same;
        };
        let Some(side) = block.side(index) else {
            return LineStatus::Same;
        };
        match side.kind {
            SideKind::Same => LineStatus::Same,
            SideKind::Added => LineStatus::Added,
            SideKind::Changed => match side.marks.get(line - side.start) {
                Some(Some(spans)) => LineStatus::Changed(spans),
                Some(None) => LineStatus::Added,
                None => LineStatus::Changed(&[]),
            },
        }
    }

    /// The filler lines shown above `line` of buffer `index` (Vim's `diff_check_fill()`):
    /// below a change where another buffer has more lines. `line` may be one past the last
    /// line, for the filler lines at the end.
    #[must_use]
    pub fn filler_above(&self, index: usize, line: usize) -> usize {
        if !self.filler {
            return 0;
        }
        // The block that ends just above `line`, if any: blocks are at least a line apart.
        let at = self
            .blocks
            .partition_point(|b| b.side(index).is_some_and(|s| s.start + s.count < line));
        self.blocks
            .get(at)
            .and_then(|block| {
                let side = block.side(index)?;
                (side.start + side.count == line).then(|| block.rows() - side.count)
            })
            .unwrap_or(0)
    }

    /// The unchanged regions of buffer `index` that are more than 'diffopt' `context:` lines
    /// away from every change and at least two lines long (Vim's `diff_infold()`, with
    /// 'foldminlines' 1). With fewer than two buffers there are none.
    #[must_use]
    pub fn regions(&self, index: usize) -> Vec<Region> {
        let Some(&lines) = self.lines.get(index) else {
            return Vec::new();
        };
        if self.buffers() < 2 {
            return Vec::new();
        }
        let mut regions = Vec::new();
        // The unchanged runs: before the first block, between blocks, and after the last;
        // each starts at the same offset in the first buffer's run, which names it.
        let (mut run_start, mut run_start_first) = (0usize, 0usize);
        for i in 0..=self.blocks.len() {
            let block = self.blocks.get(i);
            let run_end = block.and_then(|b| b.side(index)).map_or(lines, Side::start);
            let lo = run_start + if i > 0 { self.context } else { 0 };
            let hi = run_end.saturating_sub(if block.is_some() { self.context } else { 0 });
            if hi >= lo + 2 {
                regions.push(Region {
                    key: run_start_first + (lo - run_start),
                    lines: lo..hi,
                });
            }
            if let Some(block) = block {
                run_start = block.side(index).map_or(run_start, |s| s.start + s.count);
                run_start_first = block.side(0).map_or(run_start_first, |s| s.start + s.count);
            }
        }
        regions
    }

    /// The line of buffer `to` that corresponds to `line` of buffer `from` (Vim's
    /// `diff_get_corresponding_line()`): in a change, the line at the same offset, or the line
    /// after the change where `to` has fewer lines.
    ///
    /// # Panics
    ///
    /// Panics in debug and test builds if `from` or `to` is not a buffer of the comparison
    /// (contract violation); release builds log it and return `line`, clamped to `to`.
    #[must_use]
    #[requires(from < self.buffers() && to < self.buffers(), "both buffers are compared")]
    pub fn corresponding(&self, from: usize, line: usize, to: usize) -> usize {
        let last = self.lines.get(to).copied().unwrap_or(0).saturating_sub(1);
        if from >= self.buffers() || to >= self.buffers() {
            crate::core::violation::report(
                "Comparison::corresponding",
                "both buffers are compared",
            );
            return line.min(last);
        }
        let (line, _) = self.line_at_row(to, self.aligned_row(from, line));
        line.min(last)
    }

    /// Where `line` of buffer `index` is among the aligned rows of all buffers: the rows of
    /// unchanged lines and of each block's lines and filler lines.
    fn aligned_row(&self, index: usize, line: usize) -> usize {
        // The blocks above the line, including one with no lines of this buffer just above
        // it, each add the rows where this buffer has filler lines.
        let at = self
            .blocks
            .partition_point(|b| b.side(index).is_some_and(|s| s.start + s.count <= line));
        let extra: usize = self
            .blocks
            .get(..at)
            .unwrap_or_default()
            .iter()
            .map(|b| b.rows() - b.side(index).map_or(0, |s| s.count))
            .sum();
        line + extra
    }

    /// The line of buffer `index` at aligned row `row`, and how many filler rows above that
    /// line come at or after the row (0 when the row is the line itself).
    fn line_at_row(&self, index: usize, row: usize) -> (usize, usize) {
        let mut extra = 0usize;
        for block in &self.blocks {
            let Some(side) = block.side(index) else { break };
            let block_row = side.start + extra;
            if row < block_row {
                break;
            }
            let rows = block.rows();
            if row < block_row + rows {
                let off = row - block_row;
                if off < side.count {
                    return (side.start + off, 0);
                }
                let end = side.start + side.count;
                return (end, rows - off);
            }
            extra += rows - side.count;
        }
        let line = row.saturating_sub(extra);
        (line, 0)
    }

    /// The top line and the filler lines shown above it for buffer `to`, given those of
    /// buffer `from`, so that both windows show the same aligned rows (Vim's
    /// `diff_set_topline()`).
    ///
    /// # Panics
    ///
    /// Panics in debug and test builds if `from` or `to` is not a buffer of the comparison
    /// (contract violation); release builds log it and return `top` with no filler lines.
    #[must_use]
    #[requires(from < self.buffers() && to < self.buffers(), "both buffers are compared")]
    pub fn align_top(&self, from: usize, top: usize, top_fill: usize, to: usize) -> (usize, usize) {
        if from >= self.buffers() || to >= self.buffers() {
            crate::core::violation::report("Comparison::align_top", "both buffers are compared");
            return (top, 0);
        }
        let row = self
            .aligned_row(from, top)
            .saturating_sub(top_fill.min(self.filler_above(from, top)));
        let (line, fill) = self.line_at_row(to, row);
        let lines = self.lines.get(to).copied().unwrap_or(0);
        if line >= lines {
            // Past the end: the last line, which a window can show at its top.
            return (lines.saturating_sub(1), 0);
        }
        (line, fill)
    }

    /// Whether the blocks give every buffer the same runs of unchanged lines between them, in
    /// order and within the buffers.
    #[must_use]
    pub fn is_consistent(&self) -> bool {
        let n = self.buffers();
        if self.blocks.iter().any(|b| b.sides.len() != n) {
            return false;
        }
        let mut previous_end = vec![0usize; n];
        let mut gaps: Vec<usize> = Vec::new();
        for block in &self.blocks {
            gaps.clear();
            for (i, side) in block.sides.iter().enumerate() {
                let Some(prev) = previous_end.get_mut(i) else {
                    return false;
                };
                if side.start < *prev {
                    return false;
                }
                gaps.push(side.start - *prev);
                *prev = side.start + side.count;
            }
            if gaps.windows(2).any(|g| g.first() != g.last()) {
                return false;
            }
        }
        let tails: Vec<Option<usize>> = previous_end
            .iter()
            .zip(&self.lines)
            .map(|(end, lines)| lines.checked_sub(*end))
            .collect();
        tails.iter().all(Option::is_some) && tails.windows(2).all(|t| t.first() == t.last())
    }
}

/// What a background diff names its result by: the newest job for a key replaces older ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DiffKey {
    /// The diff mode of a tab page, by the id of its group.
    Group(u64),
    /// A buffer's Git change signs: the buffer against its index version.
    Signs(BufferId),
}

/// What a background diff compares.
#[derive(Debug, Clone, PartialEq)]
pub enum DiffJobKind {
    /// The buffers of a diff mode group, the first the one the others are diffed against.
    Compare(Vec<Text>),
    /// A buffer's text against the version it changed from.
    Hunks {
        /// The version before.
        base: Text,
        /// The buffer's text.
        text: Text,
    },
}

/// A diff for the background worker (design §13: diffs recompute in the background).
#[derive(Debug, Clone, PartialEq)]
pub struct DiffJob {
    /// What the result is for.
    pub key: DiffKey,
    /// The number of the job, which the result repeats; a later job has a higher one.
    pub serial: u64,
    /// 'diffopt'.
    pub options: DiffOptions,
    /// What to compare.
    pub kind: DiffJobKind,
}

/// The result of a [`DiffJob`].
#[derive(Debug, Clone, PartialEq)]
pub enum DiffOutcome {
    /// For [`DiffJobKind::Compare`].
    Comparison(Comparison),
    /// For [`DiffJobKind::Hunks`].
    Hunks(Vec<Hunk>),
}

/// The answer to a [`DiffJob`].
#[derive(Debug, Clone, PartialEq)]
pub struct DiffDone {
    /// The job's key.
    pub key: DiffKey,
    /// The job's serial.
    pub serial: u64,
    /// The result.
    pub outcome: Result<DiffOutcome, DiffError>,
}

/// Runs a diff job; for the background worker.
///
/// # Examples
///
/// ```
/// use guru::core::diff::{DiffJob, DiffJobKind, DiffKey, DiffOptions, DiffOutcome, run_job};
/// use guru::core::text::Text;
///
/// let job = DiffJob {
///     key: DiffKey::Group(1),
///     serial: 7,
///     options: DiffOptions::default(),
///     kind: DiffJobKind::Hunks { base: Text::from("a\nb"), text: Text::from("a\nc") },
/// };
/// let done = run_job(&job);
/// assert_eq!(done.serial, 7);
/// assert!(matches!(done.outcome, Ok(DiffOutcome::Hunks(h)) if h.len() == 1));
/// ```
#[must_use]
pub fn run_job(job: &DiffJob) -> DiffDone {
    let outcome = match &job.kind {
        DiffJobKind::Compare(texts) => {
            let texts: Vec<&Text> = texts.iter().collect();
            compare(&texts, &job.options).map(DiffOutcome::Comparison)
        }
        DiffJobKind::Hunks { base, text } => {
            diff_texts(base, text, &job.options).map(DiffOutcome::Hunks)
        }
    };
    DiffDone {
        key: job.key,
        serial: job.serial,
        outcome,
    }
}

/// What a window in diff mode shows of a comparison: its buffer's filler lines, changes, and
/// collapsed regions.
#[derive(Debug, Clone, PartialEq)]
pub struct DiffView<'a> {
    comparison: &'a Comparison,
    index: usize,
    /// The collapsed regions of the buffer, in order.
    closed: Vec<Range<usize>>,
}

impl<'a> DiffView<'a> {
    /// The view of buffer `index` of `comparison`, with the regions `closed` collapsed.
    ///
    /// # Panics
    ///
    /// Panics in debug and test builds if `index` is not a buffer of the comparison
    /// (contract violation); in release builds the violation is logged and the view shows
    /// every line as unchanged.
    #[must_use]
    #[requires(index < comparison.buffers(), "the buffer is compared")]
    pub fn new(comparison: &'a Comparison, index: usize, closed: Vec<Range<usize>>) -> Self {
        if index >= comparison.buffers() {
            crate::core::violation::report("DiffView::new", "the buffer is compared");
        }
        Self {
            comparison,
            index,
            closed,
        }
    }

    /// The comparison shown.
    #[must_use]
    pub fn comparison(&self) -> &'a Comparison {
        self.comparison
    }

    /// The buffer's index in the comparison.
    #[must_use]
    pub fn index(&self) -> usize {
        self.index
    }

    /// The filler lines shown above `line`; `line` may be one past the last line.
    #[must_use]
    pub fn filler_above(&self, line: usize) -> usize {
        self.comparison.filler_above(self.index, line)
    }

    /// How `line` compares with the other buffers.
    #[must_use]
    pub fn status(&self, line: usize) -> LineStatus<'a> {
        self.comparison.status(self.index, line)
    }

    /// The collapsed region holding `line`, if any.
    #[must_use]
    pub fn closed_region(&self, line: usize) -> Option<Range<usize>> {
        let at = self.closed.partition_point(|r| r.end <= line);
        self.closed.get(at).filter(|r| r.start <= line).cloned()
    }

    /// Whether any region is collapsed.
    #[must_use]
    pub fn has_closed(&self) -> bool {
        !self.closed.is_empty()
    }
}

#[cfg(test)]
mod tests;
