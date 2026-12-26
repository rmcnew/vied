//! Text objects (`:help text-objects`, design §6.4).
//!
//! The algorithms follow Vim's `current_word()`, `current_sent()`, `current_par()`,
//! `current_block()`, and `current_quote()`. In Visual mode an object extends a selection that
//! is larger than one character; otherwise it selects the object under the cursor.

use super::motion::{Step, Walker, bck_word, end_word, find_sentence, fwd_word};
use super::word::{self, Keywords};
use super::{Count, MotionKind, TextObject, TextObjectKind, VisualKind};
use crate::core::text::{ByteCol, LineIdx, Position, Text, next_grapheme_boundary};

/// The text a text object selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjectSelection {
    /// The start: the operator's start, or the new Visual anchor.
    pub start: Position,
    /// The end: where the cursor goes.
    pub end: Position,
    /// Inclusive, exclusive, or linewise.
    pub kind: MotionKind,
    /// The Visual mode the selection switches to, if it changes.
    pub visual: Option<VisualKind>,
}

/// What a text object needs besides the text and the cursor.
#[derive(Debug, Clone, Copy)]
pub struct ObjectContext<'a> {
    /// The buffer's text.
    pub text: &'a Text,
    /// `iskeyword`.
    pub keywords: &'a Keywords,
    /// The Visual anchor, in Visual mode.
    pub anchor: Option<Position>,
}

/// Why a text object could not be selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("no such text object here")]
pub struct ObjectError;

/// Selects `object` around `cursor`.
///
/// # Errors
///
/// Returns [`ObjectError`] if there is no such object at the cursor.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::edit::textobj::{ObjectContext, select};
/// use guru::core::edit::word::Keywords;
/// use guru::core::edit::{TextObject, TextObjectKind};
/// use guru::core::text::{ByteCol, LineIdx, Position, Text};
///
/// let text = Text::from("call(a, b)");
/// let keywords = Keywords::default();
/// let context = ObjectContext { text: &text, keywords: &keywords, anchor: None };
/// let object = TextObject { kind: TextObjectKind::Bracket { open: '(' }, inner: true };
/// let cursor = Position::new(LineIdx::new(0), ByteCol::new(6));
/// let selected = select(&context, cursor, object, None)?;
/// assert_eq!((selected.start.col.get(), selected.end.col.get()), (5, 8));
/// # Ok(())
/// # }
/// ```
pub fn select(
    ctx: &ObjectContext<'_>,
    cursor: Position,
    object: TextObject,
    count: Option<Count>,
) -> Result<ObjectSelection, ObjectError> {
    let n = count.map_or(1, Count::get);
    let include = !object.inner;
    match object.kind {
        TextObjectKind::Word { big } => current_word(ctx, cursor, n, include, big),
        TextObjectKind::Sentence => current_sentence(ctx, cursor, n, include),
        TextObjectKind::Paragraph => current_paragraph(ctx, cursor, n, include),
        TextObjectKind::Bracket { open } => {
            let close = match open {
                '(' => ')',
                '[' => ']',
                '{' => '}',
                _ => '>',
            };
            current_block(ctx, cursor, n, include, open, close)
        }
        TextObjectKind::Quote { quote } => current_quote(ctx, cursor, n, include, quote),
        TextObjectKind::Tag => current_tag(ctx, cursor, n, include),
    }
}

fn visual_active(ctx: &ObjectContext<'_>, cursor: Position) -> Option<Position> {
    ctx.anchor.filter(|anchor| *anchor != cursor)
}

/// Vim's `back_in_line()`: back to the start of the word or blanks under the position.
fn back_in_line(w: &mut Walker<'_>, big: bool, keywords: &Keywords) {
    let sclass = w.class(big, keywords);
    loop {
        if w.pos.col.get() == 0 {
            break;
        }
        w.dec();
        if w.class(big, keywords) != sclass {
            w.inc();
            break;
        }
    }
}

/// Vim's `oneleft()` on a walker: fails at the start of a line.
fn one_left(w: &mut Walker<'_>) -> bool {
    if w.pos.col.get() == 0 {
        return false;
    }
    w.dec();
    true
}

/// `iw`, `aw`, `iW`, `aW` (Vim's `current_word()`).
fn current_word(
    ctx: &ObjectContext<'_>,
    cursor: Position,
    count: usize,
    include: bool,
    big: bool,
) -> Result<ObjectSelection, ObjectError> {
    let k = ctx.keywords;
    let mut w = Walker::new(ctx.text, cursor);
    let mut count = count;
    let mut inclusive = true;
    let mut include_white = false;
    let mut start = ctx.anchor.unwrap_or(cursor);
    let visual = visual_active(ctx, cursor);
    if visual.is_none() {
        back_in_line(&mut w, big, k);
        start = w.pos;
        if (w.class(big, k) == word::BLANK) == include {
            if !end_word(&mut w, 1, big, true, true, k) {
                return Err(ObjectError);
            }
        } else {
            fwd_word(&mut w, 1, big, true, k);
            if w.pos.col.get() == 0 {
                w.decl();
            } else {
                one_left(&mut w);
            }
            if include {
                include_white = true;
            }
        }
        count -= 1;
    }
    while count > 0 {
        inclusive = true;
        if visual.is_some_and(|anchor| w.pos < anchor) {
            // The cursor is at the start of the selection: move it back.
            if w.decl() == Step::Stop {
                return Err(ObjectError);
            }
            if include != (w.class(big, k) != word::BLANK) {
                if !bck_word(&mut w, 1, big, true, k) {
                    return Err(ObjectError);
                }
            } else {
                if !bckend_word_stop(&mut w, big, k) {
                    return Err(ObjectError);
                }
                w.incl();
            }
        } else {
            if w.incl() == Step::Stop {
                return Err(ObjectError);
            }
            if include != (w.class(big, k) == word::BLANK) {
                if !fwd_word(&mut w, 1, big, true, k) && count > 1 {
                    return Err(ObjectError);
                }
                // If the end is just past a line break, do not include the first character
                // of the next line.
                if !one_left(&mut w) {
                    inclusive = false;
                }
            } else if !end_word(&mut w, 1, big, true, true, k) {
                return Err(ObjectError);
            }
        }
        count -= 1;
    }
    if include_white && (w.class(big, k) != word::BLANK || (w.pos.col.get() == 0 && !inclusive)) {
        // No white space after the word: include the white space before it, but not an indent.
        let mut s = Walker::new(ctx.text, start);
        if one_left(&mut s) {
            back_in_line(&mut s, big, k);
            if s.class(big, k) == word::BLANK && s.pos.col.get() > 0 {
                start = s.pos;
            }
        }
    }
    let kind = if inclusive {
        MotionKind::Inclusive
    } else {
        MotionKind::Exclusive
    };
    Ok(ObjectSelection {
        start,
        end: w.pos,
        kind,
        visual: ctx.anchor.is_some().then_some(VisualKind::Char),
    })
}

/// `bckend_word(1, big, TRUE)`: back to the end of the previous word, stopping at a line
/// break.
fn bckend_word_stop(w: &mut Walker<'_>, big: bool, k: &Keywords) -> bool {
    let sclass = w.class(big, k);
    let i = w.dec();
    if i == Step::Stop {
        return false;
    }
    if i == Step::NewLine {
        return true;
    }
    if sclass != word::BLANK {
        while w.class(big, k) == sclass {
            let i = w.dec();
            if i == Step::Stop || i == Step::NewLine {
                return true;
            }
        }
    }
    while w.class(big, k) == word::BLANK {
        if w.pos.col.get() == 0 && w.line_empty() {
            break;
        }
        let i = w.dec();
        if i == Step::Stop || i == Step::NewLine {
            return true;
        }
    }
    true
}

fn is_white(c: Option<char>) -> bool {
    matches!(c, Some(' ' | '\t'))
}

/// Vim's `find_first_blank()`: back to the first of the blanks before `pos`.
fn find_first_blank(text: &Text, pos: Position) -> Position {
    let mut w = Walker::new(text, pos);
    while w.decl() != Step::Stop {
        if !is_white(w.gchar()) {
            w.incl();
            break;
        }
    }
    w.pos
}

fn sentence(text: &Text, from: Position, forward: bool) -> Position {
    find_sentence(text, from, forward, 1).unwrap_or(from)
}

/// Runs `count` steps of a loop whose state is a position and a flag that flips each step, as
/// the sentence objects' loops are (Vim's `current_sent()`). Once two steps bring the state
/// back to where it was, as at the end of the text, the rest of the count would only repeat
/// them, so only whether an odd step is left matters; a count of 999999999 then costs as
/// little as the text is long.
fn alternate(
    mut cur: Position,
    mut flag: bool,
    count: usize,
    mut step: impl FnMut(Position, bool) -> Position,
) -> (Position, bool) {
    let mut left = count;
    let mut cycle_start: Option<(Position, bool)> = None;
    while left > 0 {
        if flag {
            if cycle_start == Some((cur, flag)) {
                left %= 2;
                if left == 0 {
                    break;
                }
            }
            cycle_start = Some((cur, flag));
        }
        cur = step(cur, flag);
        flag = !flag;
        left -= 1;
    }
    (cur, flag)
}

/// `is`, `as` (Vim's `current_sent()`).
fn current_sentence(
    ctx: &ObjectContext<'_>,
    cursor: Position,
    count: usize,
    include: bool,
) -> Result<ObjectSelection, ObjectError> {
    let text = ctx.text;
    let mut start_pos = cursor;
    let mut pos = start_pos;
    let mut cur = sentence(text, cursor, true);
    if let Some(anchor) = visual_active(ctx, cursor) {
        return Ok(extend_sentence(ctx, cursor, anchor, count, include));
    }
    while is_white(Walker::new(text, pos).gchar()) {
        let mut w = Walker::new(text, pos);
        if w.incl() == Step::Stop {
            break;
        }
        pos = w.pos;
    }
    let start_blank = if pos == cur {
        start_pos = find_first_blank(text, start_pos);
        true
    } else {
        cur = sentence(text, cur, false);
        start_pos = cur;
        false
    };
    let ncount = if include {
        count.saturating_mul(2)
    } else if start_blank {
        count - 1
    } else {
        count
    };
    if ncount > 0 {
        // Vim's `findsent_forward(ncount, TRUE)`: every step but the last moves back one
        // character after finding the start of a sentence; the last always does.
        let back = |pos: Position| {
            let mut w = Walker::new(text, pos);
            w.decl();
            w.pos
        };
        let (before_last, at_start) = alternate(cur, true, ncount - 1, |cur, at_start| {
            let next = sentence(text, cur, true);
            if at_start {
                back(find_first_blank(text, next))
            } else {
                next
            }
        });
        cur = sentence(text, before_last, true);
        if at_start {
            cur = find_first_blank(text, cur);
        }
        cur = back(cur);
    } else {
        let mut w = Walker::new(text, cur);
        w.decl();
        cur = w.pos;
    }
    if include {
        if start_blank {
            cur = find_first_blank(text, cur);
            if is_white(Walker::new(text, cur).gchar()) {
                let mut w = Walker::new(text, cur);
                w.decl();
                cur = w.pos;
            }
        } else if !is_white(Walker::new(text, cur).gchar()) {
            start_pos = find_first_blank(text, start_pos);
        }
    }
    if ctx.anchor.is_some() {
        if start_pos == cur {
            return Ok(extend_sentence(ctx, cur, start_pos, count, include));
        }
        return Ok(ObjectSelection {
            start: start_pos,
            end: cur,
            kind: MotionKind::Inclusive,
            visual: Some(VisualKind::Char),
        });
    }
    // Include a line break after the sentence, if there is one.
    let mut w = Walker::new(text, cur);
    let kind = if w.incl() == Step::Stop {
        MotionKind::Inclusive
    } else {
        cur = w.pos;
        MotionKind::Exclusive
    };
    Ok(ObjectSelection {
        start: start_pos,
        end: cur,
        kind,
        visual: None,
    })
}

/// The Visual-mode extension of `current_sent()`.
fn extend_sentence(
    ctx: &ObjectContext<'_>,
    cursor: Position,
    anchor: Position,
    count: usize,
    include: bool,
) -> ObjectSelection {
    let text = ctx.text;
    let start_pos = cursor;
    let mut pos = start_pos;
    let mut cur = sentence(text, cursor, true);
    let count = if include {
        count.saturating_mul(2)
    } else {
        count
    };
    if start_pos < anchor {
        let mut at_start = true;
        while pos < cur {
            if !is_white(Walker::new(text, pos).gchar()) {
                at_start = false;
                break;
            }
            let mut w = Walker::new(text, pos);
            w.incl();
            pos = w.pos;
        }
        if !at_start {
            cur = sentence(text, cur, false);
            if cur == start_pos {
                at_start = true;
            } else {
                cur = sentence(text, cur, true);
            }
        }
        (cur, _) = alternate(cur, at_start, count, |mut cur, at_start| {
            if at_start {
                cur = find_first_blank(text, cur);
            }
            let c = Walker::new(text, cur).gchar();
            if !at_start || (!include && !is_white(c)) {
                cur = sentence(text, cur, false);
            }
            cur
        });
    } else {
        let mut w = Walker::new(text, pos);
        w.incl();
        pos = w.pos;
        let mut at_start = true;
        if pos != cur {
            at_start = false;
            while pos < cur {
                if !is_white(Walker::new(text, pos).gchar()) {
                    at_start = true;
                    break;
                }
                let mut w = Walker::new(text, pos);
                w.incl();
                pos = w.pos;
            }
            cur = if at_start {
                sentence(text, cur, false)
            } else {
                start_pos
            };
        }
        (cur, _) = alternate(cur, at_start, count, |cur, at_start| {
            let cur = find_first_blank(text, cur);
            let c = Walker::new(text, cur).gchar();
            if !at_start || (!include && !is_white(c)) {
                sentence(text, cur, true)
            } else {
                cur
            }
        });
    }
    ObjectSelection {
        start: anchor,
        end: cur,
        kind: MotionKind::Inclusive,
        visual: None,
    }
}

fn line_white(text: &Text, line: usize) -> bool {
    text.line(LineIdx::new(line))
        .is_none_or(|slice| slice.chars().all(|c| c == ' ' || c == '\t'))
}

fn starts_paragraph(text: &Text, line: usize) -> bool {
    // A form feed in column 0, or an nroff paragraph or section macro.
    let Some(slice) = text.line(LineIdx::new(line)) else {
        return false;
    };
    let first = slice.chars().next();
    first == Some('\u{c}')
}

/// `ip`, `ap` (Vim's `current_par()`); linewise.
fn current_paragraph(
    ctx: &ObjectContext<'_>,
    cursor: Position,
    count: usize,
    include: bool,
) -> Result<ObjectSelection, ObjectError> {
    let text = ctx.text;
    let last = text.last_line().get();
    let line = |l: usize| Position::new(LineIdx::new(l), ByteCol::ZERO);
    let extend = |from: usize, anchor: Position| -> Result<ObjectSelection, ObjectError> {
        let mut start = from;
        let backward = from < anchor.line.get();
        let mut failed = false;
        for _ in 0..count {
            if start == (if backward { 0 } else { last }) {
                failed = true;
                break;
            }
            let mut prev_white: Option<bool> = None;
            for _ in 0..2 {
                start = if backward { start - 1 } else { start + 1 };
                let is_white = line_white(text, start);
                if prev_white == Some(is_white) {
                    start = if backward { start + 1 } else { start - 1 };
                    break;
                }
                loop {
                    if start == (if backward { 0 } else { last }) {
                        break;
                    }
                    let next = if backward { start - 1 } else { start + 1 };
                    if is_white != line_white(text, next)
                        || (!is_white
                            && starts_paragraph(text, if backward { start } else { next }))
                    {
                        break;
                    }
                    start = next;
                }
                if !include || start == (if backward { 0 } else { last }) {
                    break;
                }
                prev_white = Some(is_white);
            }
        }
        if failed && start == from {
            return Err(ObjectError);
        }
        Ok(ObjectSelection {
            start: anchor,
            end: line(start),
            kind: MotionKind::Linewise,
            visual: None,
        })
    };
    if let Some(anchor) = ctx.anchor
        && anchor.line != cursor.line
    {
        return extend(cursor.line.get(), anchor);
    }
    let mut start = cursor.line.get();
    let white_in_front = line_white(text, start);
    while start > 0 {
        if white_in_front {
            if !line_white(text, start - 1) {
                break;
            }
        } else if line_white(text, start - 1) || starts_paragraph(text, start) {
            break;
        }
        start -= 1;
    }
    let mut end = start;
    while end <= last && line_white(text, end) {
        end += 1;
    }
    // One before the first non-white line; `usize::MAX` stands for the line before the
    // first, as Vim's line 0 does.
    let end = end.wrapping_sub(1);
    let mut i = count;
    if !include && white_in_front {
        i -= 1;
    }
    let mut end_line = end;
    while i > 0 {
        i -= 1;
        if end_line == last {
            return Err(ObjectError);
        }
        let do_white = !include && line_white(text, end_line.wrapping_add(1));
        if include || !do_white {
            end_line = end_line.wrapping_add(1);
            while end_line < last
                && !line_white(text, end_line + 1)
                && !starts_paragraph(text, end_line + 1)
            {
                end_line += 1;
            }
        }
        if i == 0 && white_in_front && include {
            break;
        }
        if include || do_white {
            while end_line < last && line_white(text, end_line + 1) {
                end_line += 1;
            }
        }
    }
    if end_line == usize::MAX {
        end_line = start;
    }
    if !white_in_front && !line_white(text, end_line) && include {
        while start > 0 && line_white(text, start - 1) {
            start -= 1;
        }
    }
    if let Some(anchor) = ctx.anchor {
        if anchor.line.get() == start && cursor.line.get() == end_line {
            return extend(cursor.line.get(), anchor);
        }
        let anchor = if anchor.line.get() != start {
            line(start)
        } else {
            anchor
        };
        return Ok(ObjectSelection {
            start: anchor,
            end: line(end_line),
            kind: MotionKind::Linewise,
            visual: Some(VisualKind::Line),
        });
    }
    Ok(ObjectSelection {
        start: line(start),
        end: line(end_line),
        kind: MotionKind::Linewise,
        visual: None,
    })
}

/// Searches backward from `from` (not counting it) for an unmatched `open`, or forward for
/// an unmatched `close`.
fn find_unmatched(
    text: &Text,
    from: Position,
    open: char,
    close: char,
    forward: bool,
) -> Option<Position> {
    let mut w = Walker::new(text, from);
    let mut depth = 0usize;
    loop {
        let step = if forward { w.inc() } else { w.dec() };
        if step == Step::Stop {
            return None;
        }
        let Some(c) = w.gchar() else { continue };
        let (nest, target) = if forward {
            (open, close)
        } else {
            (close, open)
        };
        if c == nest {
            depth += 1;
        } else if c == target {
            if depth == 0 {
                return Some(w.pos);
            }
            depth -= 1;
        }
    }
}

/// Vim's `inindent(1)`: the position is a blank within the line's indent.
fn in_indent(text: &Text, pos: Position) -> bool {
    let Some(slice) = text.line(pos.line) else {
        return false;
    };
    let indent = slice
        .bytes()
        .take_while(|b| *b == b' ' || *b == b'\t')
        .count();
    indent > pos.col.get()
}

/// The bracket objects (Vim's `current_block()`).
fn current_block(
    ctx: &ObjectContext<'_>,
    cursor: Position,
    count: usize,
    include: bool,
    open: char,
    close: char,
) -> Result<ObjectSelection, ObjectError> {
    let text = ctx.text;
    let mut cur = cursor;
    let mut old_start = cursor;
    let mut old_end = cursor;
    match visual_active(ctx, cursor) {
        None => {
            if open == '{' {
                let mut w = Walker::new(text, cur);
                while in_indent(text, w.pos) {
                    if w.inc() != Step::Same {
                        break;
                    }
                }
                cur = w.pos;
            }
            if Walker::new(text, cur).gchar() == Some(open) {
                // On the opening bracket: search from just after it.
                let slice = text.line(cur.line);
                if let Some(next) = slice.and_then(|s| next_grapheme_boundary(s, cur.col.get())) {
                    cur.col = ByteCol::new(next);
                }
            }
        }
        Some(anchor) if anchor < cursor => {
            old_start = anchor;
            cur = anchor;
        }
        Some(anchor) => old_end = anchor,
    }
    let mut start = None;
    for _ in 0..count {
        match find_unmatched(text, cur, open, close, false) {
            Some(pos) => {
                cur = pos;
                start = Some(pos);
            }
            None => break,
        }
    }
    let mut start = start.ok_or(ObjectError)?;
    let mut end = find_unmatched(text, start, open, close, true).ok_or(ObjectError)?;
    let mut sol = false;
    // Repeats only to grow a Visual area that would not get bigger.
    if !include {
        loop {
            let mut s = Walker::new(text, start);
            s.incl();
            start = s.pos;
            sol = end.col.get() == 0;
            let mut e = Walker::new(text, end);
            e.decl();
            while in_indent(text, e.pos) {
                sol = true;
                if e.decl() != Step::Same {
                    break;
                }
            }
            end = e.pos;
            // In Visual mode, when the area is not bigger than before, extend to the next block.
            if ctx.anchor.is_some() && start >= old_start && old_end >= end && start != end {
                let mut w = Walker::new(text, old_start);
                w.decl();
                start = find_unmatched(text, w.pos, open, close, false).ok_or(ObjectError)?;
                end = find_unmatched(text, start, open, close, true).ok_or(ObjectError)?;
                old_start = start;
                old_end = end;
            } else {
                break;
            }
        }
    }
    if ctx.anchor.is_some() {
        if sol && Walker::new(text, end).gchar().is_some() {
            let mut w = Walker::new(text, end);
            w.inc();
            end = w.pos;
        }
        return Ok(ObjectSelection {
            start,
            end,
            kind: MotionKind::Inclusive,
            visual: Some(VisualKind::Char),
        });
    }
    let kind;
    if sol {
        let mut w = Walker::new(text, end);
        w.incl();
        end = w.pos;
        kind = MotionKind::Exclusive;
    } else if start <= end {
        kind = MotionKind::Inclusive;
    } else {
        // Nothing between the brackets: operate on no text.
        end = start;
        kind = MotionKind::Exclusive;
    }
    Ok(ObjectSelection {
        start,
        end,
        kind,
        visual: None,
    })
}

/// The quote objects (Vim's `current_quote()`), within one line; `\` escapes a quote.
fn current_quote(
    ctx: &ObjectContext<'_>,
    cursor: Position,
    count: usize,
    include: bool,
    quote: char,
) -> Result<ObjectSelection, ObjectError> {
    let text = ctx.text;
    let line: Vec<(usize, char)> = text
        .line(cursor.line)
        .map(|s| {
            let mut out = Vec::new();
            let mut offset = 0;
            for c in s.chars() {
                out.push((offset, c));
                offset += c.len_utf8();
            }
            out
        })
        .unwrap_or_default();
    let idx_of = |col: usize| {
        line.iter()
            .position(|(o, _)| *o >= col)
            .unwrap_or(line.len())
    };
    let at = |i: usize| line.get(i).map(|(_, c)| *c);
    let next_quote = |from: usize, escape: bool| -> Option<usize> {
        let mut i = from;
        loop {
            let c = at(i)?;
            if escape && c == '\\' {
                i += 1;
                at(i)?;
            } else if c == quote {
                return Some(i);
            }
            i += 1;
        }
    };
    let prev_quote = |from: usize, escape: bool| -> usize {
        let mut i = from;
        while i > 0 {
            i -= 1;
            let mut n = 0;
            if escape {
                while i > n && at(i - n - 1) == Some('\\') {
                    n += 1;
                }
            }
            if n % 2 == 1 {
                i -= n;
            } else if at(i) == Some(quote) {
                break;
            }
        }
        i
    };
    let visual = ctx.anchor;
    if visual.is_some_and(|a| a.line != cursor.line) {
        return Err(ObjectError);
    }
    let cursor_i = idx_of(cursor.col.get());
    let vis_empty = visual.is_none_or(|a| a == cursor);
    let anchor_i = visual.map_or(cursor_i, |a| idx_of(a.col.get()));
    let vis_before = visual.is_some_and(|a| a < cursor);
    let mut inside_quotes = false;
    let mut selected_quote = false;
    if !vis_empty {
        let (lo, hi) = if vis_before {
            inside_quotes =
                anchor_i > 0 && at(anchor_i - 1) == Some(quote) && at(cursor_i + 1) == Some(quote);
            (anchor_i, cursor_i)
        } else {
            inside_quotes =
                cursor_i > 0 && at(cursor_i - 1) == Some(quote) && at(anchor_i + 1) == Some(quote);
            (cursor_i, anchor_i)
        };
        selected_quote = (lo..=hi).any(|i| at(i) == Some(quote));
    }
    let mut start;
    let mut end;
    if !vis_empty && at(cursor_i) == Some(quote) {
        if vis_before {
            start = next_quote(cursor_i + 1, false).ok_or(ObjectError)?;
            match next_quote(start + 1, true) {
                Some(e) => end = e,
                None => {
                    end = start;
                    start = cursor_i;
                }
            }
        } else {
            end = prev_quote(cursor_i, false);
            if at(end) != Some(quote) {
                return Err(ObjectError);
            }
            start = prev_quote(end, true);
            if at(start) != Some(quote) {
                start = end;
                end = cursor_i;
            }
        }
    } else if at(cursor_i) == Some(quote) || !vis_empty {
        let first = if vis_empty {
            cursor_i
        } else if vis_before {
            next_quote(cursor_i, false).ok_or(ObjectError)?
        } else {
            prev_quote(cursor_i, false)
        };
        // The cursor is on a quote: search from the start of the line to learn whether it
        // opens or closes a string.
        start = 0;
        loop {
            start = next_quote(start, false).ok_or(ObjectError)?;
            if start > first {
                return Err(ObjectError);
            }
            end = next_quote(start + 1, true).ok_or(ObjectError)?;
            if start <= first && first <= end {
                break;
            }
            start = end + 1;
        }
    } else {
        start = prev_quote(cursor_i, true);
        if at(start) != Some(quote) {
            start = next_quote(start, false).ok_or(ObjectError)?;
        }
        end = next_quote(start + 1, true).ok_or(ObjectError)?;
    }
    if include {
        if is_white(at(end + 1)) {
            while is_white(at(end + 1)) {
                end += 1;
            }
        } else {
            while start > 0 && is_white(at(start - 1)) {
                start -= 1;
            }
        }
    }
    if !include && count < 2 && (vis_empty || !inside_quotes) {
        start += 1;
    }
    let col = |i: usize| {
        ByteCol::new(line.get(i).map_or_else(
            || line.last().map_or(0, |(o, c)| o + c.len_utf8()),
            |(o, _)| *o,
        ))
    };
    let start_pos = Position::new(cursor.line, col(start));
    let mut anchor = start_pos;
    if let Some(a) = visual
        && !(vis_empty
            || (vis_before
                && !selected_quote
                && (inside_quotes
                    || (at(anchor_i) != Some(quote)
                        && (anchor_i == 0 || at(anchor_i - 1) != Some(quote))))))
    {
        anchor = a;
    }
    let mut end_i = end;
    let mut inclusive = false;
    if include || count > 1 || (!vis_empty && inside_quotes) {
        end_i += 1;
        if end_i >= line.len() {
            inclusive = true;
        }
    }
    if visual.is_some() {
        if vis_empty || vis_before {
            end_i = end_i.saturating_sub(1);
        }
        return Ok(ObjectSelection {
            start: anchor,
            end: Position::new(cursor.line, col(end_i)),
            kind: MotionKind::Inclusive,
            visual: Some(VisualKind::Char),
        });
    }
    let end_pos = if inclusive {
        Position::new(cursor.line, col(line.len().saturating_sub(1)))
    } else {
        Position::new(cursor.line, col(end_i))
    };
    Ok(ObjectSelection {
        start: start_pos,
        end: end_pos,
        kind: if inclusive {
            MotionKind::Inclusive
        } else {
            MotionKind::Exclusive
        },
        visual: None,
    })
}

/// One tag found in the text.
#[derive(Debug, Clone)]
struct Tag {
    start: usize,
    end: usize,
    name: String,
    closing: bool,
}

/// Collects the tags of the text: `<name ...>` and `</name>`, skipping `<!...>`, `<?...>`, and
/// self-closing `<name/>`.
fn scan_tags(s: &str) -> Vec<Tag> {
    let mut tags = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while let Some(off) = s.get(i..).and_then(|rest| rest.find('<')) {
        let start = i + off;
        let Some(close) = s.get(start..).and_then(|rest| rest.find('>')) else {
            break;
        };
        let end = start + close;
        let inner = &s[start + 1..end];
        i = start + 1;
        if inner.starts_with('!') || inner.starts_with('?') || inner.ends_with('/') {
            continue;
        }
        let (closing, body) = match inner.strip_prefix('/') {
            Some(rest) => (true, rest),
            None => (false, inner),
        };
        let name: String = body
            .chars()
            .take_while(|c| !c.is_whitespace() && *c != '>')
            .collect();
        if name.is_empty()
            || bytes
                .get(start + 1)
                .is_some_and(|b| b.is_ascii_whitespace())
        {
            continue;
        }
        tags.push(Tag {
            start,
            end: end + 1,
            name,
            closing,
        });
        i = end + 1;
    }
    tags
}

/// `it`, `at`: the tag block around the cursor, the `count`th from the innermost.
fn current_tag(
    ctx: &ObjectContext<'_>,
    cursor: Position,
    count: usize,
    include: bool,
) -> Result<ObjectSelection, ObjectError> {
    let text = ctx.text;
    let whole = text.contents();
    let lo = text
        .position_to_byte(cursor)
        .map_err(|_| ObjectError)?
        .get();
    let hi = match visual_active(ctx, cursor) {
        Some(anchor) => {
            let a = text
                .position_to_byte(anchor)
                .map_err(|_| ObjectError)?
                .get();
            a.max(lo)
        }
        None => lo,
    };
    let lo = match visual_active(ctx, cursor) {
        Some(anchor) => text
            .position_to_byte(anchor)
            .map_err(|_| ObjectError)?
            .get()
            .min(lo),
        None => lo,
    };
    // Pair the tags with a stack, then pick the enclosing pairs, innermost first.
    let tags = scan_tags(&whole);
    let mut stack: Vec<&Tag> = Vec::new();
    let mut pairs: Vec<(usize, usize, usize, usize)> = Vec::new();
    for tag in &tags {
        if !tag.closing {
            stack.push(tag);
        } else if let Some(pos) = stack.iter().rposition(|open| open.name == tag.name) {
            let open = stack[pos];
            stack.truncate(pos);
            pairs.push((open.start, open.end, tag.start, tag.end));
        }
    }
    let mut enclosing: Vec<&(usize, usize, usize, usize)> = pairs
        .iter()
        .filter(|(os, _, _, ce)| *os <= lo && hi < *ce)
        .collect();
    enclosing.sort_by_key(|(os, _, _, ce)| ce - os);
    // In Visual mode a selection that already covers a block selects the next one out.
    let already = |p: &&(usize, usize, usize, usize)| {
        let (os, oe, cs, ce) = **p;
        visual_active(ctx, cursor).is_some()
            && if include {
                lo <= os && hi + 1 >= ce
            } else {
                lo <= oe && hi + 1 >= cs
            }
    };
    let mut candidates = enclosing.into_iter().filter(|p| !already(p));
    let mut chosen = None;
    for _ in 0..count {
        match candidates.next() {
            Some(candidate) => chosen = Some(candidate),
            None => break,
        }
    }
    let (os, oe, cs, ce) = *chosen.ok_or(ObjectError)?;
    let (start, end) = if include { (os, ce) } else { (oe, cs) };
    let to_pos = |b: usize| {
        text.byte_to_position(crate::core::text::ByteIdx::new(b))
            .map_err(|_| ObjectError)
    };
    if start == end {
        // An empty tag body: operate on no text (or select the position in Visual mode).
        let pos = to_pos(start)?;
        return Ok(ObjectSelection {
            start: pos,
            end: pos,
            kind: MotionKind::Exclusive,
            visual: ctx.anchor.map(|_| VisualKind::Char),
        });
    }
    let start = to_pos(start)?;
    let end_excl = to_pos(end)?;
    if ctx.anchor.is_some() {
        let mut w = Walker::new(text, end_excl);
        w.dec();
        return Ok(ObjectSelection {
            start,
            end: w.pos,
            kind: MotionKind::Inclusive,
            visual: Some(VisualKind::Char),
        });
    }
    Ok(ObjectSelection {
        start,
        end: end_excl,
        kind: MotionKind::Exclusive,
        visual: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel(
        s: &str,
        col: usize,
        kind: TextObjectKind,
        inner: bool,
    ) -> Option<(usize, usize, MotionKind)> {
        let text = Text::from(s);
        let keywords = Keywords::default();
        let ctx = ObjectContext {
            text: &text,
            keywords: &keywords,
            anchor: None,
        };
        let cursor = Position::new(LineIdx::ZERO, ByteCol::new(col));
        select(&ctx, cursor, TextObject { kind, inner }, None)
            .ok()
            .map(|o| (o.start.col.get(), o.end.col.get(), o.kind))
    }

    #[test]
    fn words_with_and_without_white_space() {
        let w = TextObjectKind::Word { big: false };
        assert_eq!(
            sel("one two three", 5, w, true),
            Some((4, 6, MotionKind::Inclusive))
        );
        assert_eq!(
            sel("one two three", 5, w, false),
            Some((4, 7, MotionKind::Inclusive))
        );
        // The last word takes the white space before it.
        assert_eq!(
            sel("one two", 5, w, false),
            Some((3, 6, MotionKind::Inclusive))
        );
    }

    #[test]
    fn brackets_and_quotes() {
        let b = TextObjectKind::Bracket { open: '(' };
        assert_eq!(
            sel("f(a, b)", 3, b, true),
            Some((2, 5, MotionKind::Inclusive))
        );
        assert_eq!(
            sel("f(a, b)", 3, b, false),
            Some((1, 6, MotionKind::Inclusive))
        );
        assert_eq!(sel("f()", 1, b, true), Some((2, 2, MotionKind::Exclusive)));
        let q = TextObjectKind::Quote { quote: '"' };
        assert_eq!(
            sel("x \"ab\" y", 3, q, true),
            Some((3, 5, MotionKind::Exclusive))
        );
        assert_eq!(
            sel("x \"ab\" y", 3, q, false),
            Some((2, 7, MotionKind::Exclusive))
        );
        assert_eq!(
            sel("x \"a\\\"b\" y", 3, q, true),
            Some((3, 7, MotionKind::Exclusive))
        );
    }

    #[test]
    fn tags_nest() {
        assert_eq!(
            sel("<a><b>x</b></a>", 6, TextObjectKind::Tag, true),
            Some((6, 7, MotionKind::Exclusive))
        );
        assert_eq!(
            sel("<a><b>x</b></a>", 6, TextObjectKind::Tag, false),
            Some((3, 11, MotionKind::Exclusive))
        );
    }

    #[test]
    fn paragraphs_are_linewise() {
        let text = Text::from("a\nb\n\nc");
        let keywords = Keywords::default();
        let ctx = ObjectContext {
            text: &text,
            keywords: &keywords,
            anchor: None,
        };
        let o = select(
            &ctx,
            Position::new(LineIdx::ZERO, ByteCol::ZERO),
            TextObject {
                kind: TextObjectKind::Paragraph,
                inner: false,
            },
            None,
        )
        .expect("a paragraph");
        assert_eq!((o.start.line.get(), o.end.line.get()), (0, 2));
        assert_eq!(o.kind, MotionKind::Linewise);
    }
}
