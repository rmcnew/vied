//! Searching contiguous text the way Vim's `searchit()` does (`:help search-commands`).
//!
//! Vim searches each line from its start and, with the default 'cpoptions' flag `c`, takes
//! successive matches after the end of the previous one; a match that ends on a later line is
//! the last on its line, and the next line is searched from its own start. [`LineMatches`]
//! yields exactly those matches, in text order, from one pass over the text. A forward search
//! takes the first that lies after the cursor; a backward search the last that lies before
//! it. Patterns that cannot see a line break ([`PatternInfo::is_line_local`]) are searched
//! backward one line at a time, so that the cost is linear in the distance searched.
//!
//! [`PatternInfo::is_line_local`]: super::PatternInfo::is_line_local

use std::ops::Range;

use super::{Pattern, PatternError};

/// A search from a position in the text (`:help search-commands`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Search {
    /// Forward (`/`, `n`) or backward (`?`, `N`).
    pub forward: bool,
    /// The byte offset the search starts from: the cursor.
    pub from: usize,
    /// Compare the last character of a match with `from`, not its start (the `e` offset).
    pub match_end: bool,
    /// A match at `from` counts (Vim's `SEARCH_START`).
    pub accept_at_start: bool,
    /// Continue at the other end of the text ('wrapscan').
    pub wrap: bool,
}

/// A match a search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The byte range of the match.
    pub range: Range<usize>,
    /// The search continued at the other end of the text.
    pub wrapped: bool,
}

/// Returns the start of the line that holds byte `pos`.
fn line_start(text: &str, pos: usize) -> usize {
    text.get(..pos)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |i| i + 1)
}

/// Returns the end of the line that holds byte `pos`, before its line break.
fn line_end(text: &str, pos: usize) -> usize {
    text.get(pos..)
        .and_then(|after| after.find('\n'))
        .map_or(text.len(), |i| pos + i)
}

/// Returns the length of the character at `pos`, or 1 at the end of a line or of the text.
fn char_len(text: &str, pos: usize) -> usize {
    match text.get(pos..).and_then(|rest| rest.chars().next()) {
        Some('\n') | None => 1,
        Some(c) => c.len_utf8(),
    }
}

/// Returns the offset of the last character of `range`, or its start if it is empty.
fn last_char(text: &str, range: &Range<usize>) -> usize {
    if range.end <= range.start {
        return range.start;
    }
    text.get(range.start..range.end)
        .and_then(|matched| matched.char_indices().last())
        .map_or(range.start, |(i, _)| range.start + i)
}

/// The matches Vim's searches consider, in text order (see the module documentation).
#[derive(Debug)]
pub struct LineMatches<'a> {
    pattern: &'a Pattern,
    text: &'a str,
    /// Where the next search starts.
    pos: usize,
    /// The end of the line being searched, once a match on it was found.
    line_end: Option<usize>,
    done: bool,
}

impl<'a> LineMatches<'a> {
    /// Iterates over the matches from the line that holds byte `from`, starting at that line's
    /// start.
    #[must_use]
    pub fn new(pattern: &'a Pattern, text: &'a str, from: usize) -> Self {
        Self {
            pattern,
            text,
            pos: line_start(text, from.min(text.len())),
            line_end: None,
            done: false,
        }
    }
}

impl Iterator for LineMatches<'_> {
    type Item = Result<Range<usize>, PatternError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let found = match self.pattern.find_at(self.text, self.pos) {
            Ok(Some(found)) => found,
            Ok(None) => {
                self.done = true;
                return None;
            }
            Err(error) => {
                self.done = true;
                return Some(Err(error));
            }
        };
        let end_of_line = match self.line_end {
            Some(end) if found.start <= end => end,
            _ => line_end(self.text, found.start),
        };
        if found.end > end_of_line {
            // The match ends on a later line: the next line is searched from its start.
            self.pos = end_of_line + 1;
            self.line_end = None;
        } else {
            let mut next = found.end;
            if found.end == found.start {
                next += char_len(self.text, found.start);
            }
            if next > end_of_line {
                self.pos = end_of_line + 1;
                self.line_end = None;
            } else {
                self.pos = next;
                self.line_end = Some(end_of_line);
            }
        }
        if self.pos > self.text.len() {
            self.done = true;
        }
        Some(Ok(found))
    }
}

/// Searches `text` for `pattern` as Vim's `searchit()` does with a count of one.
///
/// # Errors
///
/// Returns [`PatternError::Failed`] if the search reaches the backtrack limit.
///
/// # Examples
///
/// ```
/// use guru::core::search::{CaseRule, Pattern, Search, search};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let pattern = Pattern::new("ab", CaseRule::default())?;
/// let text = "ab ab\nab";
/// let next = Search { forward: true, from: 0, match_end: false, accept_at_start: false, wrap: true };
/// assert_eq!(search(&pattern, text, next)?.map(|f| f.range), Some(3..5));
/// let back = Search { forward: false, ..next };
/// let found = search(&pattern, text, back)?;
/// assert_eq!(found.as_ref().map(|f| f.range.clone()), Some(6..8));
/// assert!(found.is_some_and(|f| f.wrapped));
/// # Ok(())
/// # }
/// ```
pub fn search(
    pattern: &Pattern,
    text: &str,
    search: Search,
) -> Result<Option<Found>, PatternError> {
    let from = search.from.min(text.len());
    let key = |range: &Range<usize>| {
        if search.match_end {
            last_char(text, range)
        } else {
            range.start
        }
    };
    if search.forward {
        // Vim's `extra_col`: a match at the cursor counts only with `accept_at_start`.
        let limit = if search.accept_at_start {
            from
        } else {
            from + char_len(text, from)
        };
        let cursor_line_end = line_end(text, from);
        for found in LineMatches::new(pattern, text, from) {
            let found = found?;
            // A match at the end of a line counts as one at its last character, so that `/$`
            // on the last character goes on to the next line (Vim's `searchit()`).
            let at_end = !search.match_end && found.start == line_end(text, found.start);
            if found.start > cursor_line_end || key(&found) >= limit + usize::from(at_end) {
                return Ok(Some(Found {
                    range: found,
                    wrapped: false,
                }));
            }
        }
        if !search.wrap {
            return Ok(None);
        }
        let first = LineMatches::new(pattern, text, 0).next().transpose()?;
        return Ok(first.map(|range| Found {
            range,
            wrapped: true,
        }));
    }
    let limit = if search.accept_at_start {
        from + char_len(text, from)
    } else {
        from
    };
    if let Some(range) = last_before(pattern, text, from, |r| key(r) < limit)? {
        return Ok(Some(Found {
            range,
            wrapped: false,
        }));
    }
    if !search.wrap {
        return Ok(None);
    }
    let last = last_before(pattern, text, text.len(), |_| true)?;
    Ok(last.map(|range| Found {
        range,
        wrapped: true,
    }))
}

/// Returns the last match, in Vim's order, that starts on the line of `from` and passes
/// `accept`, or failing that the last match on an earlier line.
fn last_before(
    pattern: &Pattern,
    text: &str,
    from: usize,
    accept: impl Fn(&Range<usize>) -> bool,
) -> Result<Option<Range<usize>>, PatternError> {
    let cursor_line = line_start(text, from);
    if pattern.info().is_line_local() {
        // Each line on its own, from the cursor line back: only the lines searched are read.
        let mut start = cursor_line;
        let mut first = true;
        loop {
            let end = line_end(text, start);
            let line = text.get(..end).unwrap_or(text);
            let mut last = None;
            for found in LineMatches::new(pattern, line, start) {
                let found = found?;
                if first && !accept(&found) {
                    break;
                }
                last = Some(found);
            }
            if last.is_some() {
                return Ok(last);
            }
            if start == 0 {
                return Ok(None);
            }
            start = line_start(text, start - 1);
            first = false;
        }
    }
    // One pass from the start of the text.
    let cursor_line_end = line_end(text, from);
    let mut last = None;
    for found in LineMatches::new(pattern, text, 0) {
        let found = found?;
        if found.start > cursor_line_end {
            break;
        }
        if found.start >= cursor_line && !accept(&found) {
            break;
        }
        last = Some(found);
    }
    Ok(last)
}

/// Counts the matches Vim's searches consider, and returns which of them the cursor is at or
/// after (`[3/120]`, `:help shortmess` `S`). Counting stops after `limit` matches.
///
/// # Errors
///
/// Returns [`PatternError::Failed`] if a search reaches the backtrack limit.
///
/// # Examples
///
/// ```
/// use guru::core::search::{CaseRule, Pattern, count_matches};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let pattern = Pattern::new("a", CaseRule::default())?;
/// assert_eq!(count_matches(&pattern, "a a\na", 2, 100)?, (2, 3));
/// # Ok(())
/// # }
/// ```
pub fn count_matches(
    pattern: &Pattern,
    text: &str,
    cursor: usize,
    limit: usize,
) -> Result<(usize, usize), PatternError> {
    let mut current = 0;
    let mut total = 0;
    for found in LineMatches::new(pattern, text, 0) {
        let found = found?;
        total += 1;
        if found.start <= cursor {
            current = total;
        }
        if total >= limit {
            break;
        }
    }
    Ok((current, total))
}

/// Returns the start of the next line after the line that holds `pos` that has a match, or,
/// with `wrap`, the first such line from the start of the text; for a forward pattern address
/// (`:help :/`). Matches are those Vim considers; a match counts for the line it starts on.
///
/// # Errors
///
/// Returns [`PatternError::Failed`] if a search reaches the backtrack limit.
pub fn next_matching_line(
    pattern: &Pattern,
    text: &str,
    pos: usize,
    wrap: bool,
) -> Result<Option<(usize, bool)>, PatternError> {
    let next_line = line_end(text, pos.min(text.len())) + 1;
    if next_line <= text.len()
        && let Some(found) = LineMatches::new(pattern, text, next_line)
            .next()
            .transpose()?
    {
        return Ok(Some((found.start, false)));
    }
    if !wrap {
        return Ok(None);
    }
    let first = LineMatches::new(pattern, text, 0).next().transpose()?;
    Ok(first.map(|found| (found.start, true)))
}

/// Returns a match on the nearest line before the line that holds `pos`, or, with `wrap`, on
/// the nearest line from the end of the text back to that line; for a backward pattern
/// address (`:help :?`).
///
/// # Errors
///
/// Returns [`PatternError::Failed`] if a search reaches the backtrack limit.
pub fn previous_matching_line(
    pattern: &Pattern,
    text: &str,
    pos: usize,
    wrap: bool,
) -> Result<Option<(usize, bool)>, PatternError> {
    let start = line_start(text, pos.min(text.len()));
    if let Some(found) = last_before(pattern, text, start, |_| false)? {
        return Ok(Some((found.start, false)));
    }
    if !wrap {
        return Ok(None);
    }
    let last = last_before(pattern, text, text.len(), |_| true)?;
    Ok(last.map(|found| (found.start, true)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::search::CaseRule;

    fn pattern(text: &str) -> Pattern {
        Pattern::new(text, CaseRule::default()).expect("valid pattern")
    }

    fn find(p: &str, text: &str, forward: bool, from: usize) -> Option<(Range<usize>, bool)> {
        let s = Search {
            forward,
            from,
            match_end: false,
            accept_at_start: false,
            wrap: true,
        };
        search(&pattern(p), text, s)
            .expect("search")
            .map(|f| (f.range, f.wrapped))
    }

    fn all(p: &str, text: &str) -> Vec<Range<usize>> {
        LineMatches::new(&pattern(p), text, 0)
            .map(|r| r.expect("search"))
            .collect()
    }

    #[test]
    fn matches_restart_at_each_line_after_a_multi_line_match() {
        // "b\nc" starts on line 0 and ends on line 1; line 1 is still searched from its
        // start, so the "c" inside that match is found again.
        assert_eq!(all(r"b\nc|c", "ab\ncd"), [1..4, 3..4]);
        assert_eq!(all(r"b\nc|d", "ab\ncd"), [1..4, 4..5]);
        assert_eq!(all("aa", "aaa\naaaa"), [0..2, 4..6, 6..8]);
        assert_eq!(all("x*", "ab"), [0..0, 1..1, 2..2]);
    }

    #[test]
    fn forward_search_skips_overlapping_matches_at_the_cursor() {
        // cpo-c: the match at the cursor ends where the next search starts.
        assert_eq!(find("aa", "aaa", true, 0), Some((0..2, true)));
        assert_eq!(find("aa", "aaaa", true, 1), Some((2..4, false)));
        assert_eq!(find("b", "ab\nb", true, 1), Some((3..4, false)));
    }

    #[test]
    fn forward_search_from_an_empty_line_skips_its_match() {
        assert_eq!(find("^$", "a\n\nb\n\nc", true, 2), Some((5..5, false)));
    }

    #[test]
    fn a_match_at_the_end_of_the_cursor_line_is_skipped_from_its_last_character() {
        assert_eq!(find("$", "abc\nde", true, 2), Some((6..6, false)));
        assert_eq!(find("$", "abc\nde", true, 1), Some((3..3, false)));
    }

    #[test]
    fn backward_search_takes_the_last_match_before_the_cursor() {
        assert_eq!(find("a", "a a a", false, 4), Some((2..3, false)));
        assert_eq!(find("a", "a\nb\nc", false, 4), Some((0..1, false)));
        assert_eq!(find("c", "a\nb\nc", false, 0), Some((4..5, true)));
        // A multi-line pattern is searched in one pass.
        assert_eq!(find(r"a\n", "a\na\nb", false, 4), Some((2..4, false)));
    }

    #[test]
    fn no_wrap_stops_at_the_end() {
        let s = Search {
            forward: true,
            from: 2,
            match_end: false,
            accept_at_start: false,
            wrap: false,
        };
        assert_eq!(search(&pattern("a"), "a b", s), Ok(None));
    }

    #[test]
    fn end_offsets_compare_the_last_character() {
        let s = Search {
            forward: true,
            from: 0,
            match_end: true,
            accept_at_start: false,
            wrap: true,
        };
        // The match "abc" at 0 ends after the cursor, so it is found.
        assert_eq!(
            search(&pattern("abc"), "abc abc", s).map(|f| f.map(|f| f.range)),
            Ok(Some(0..3))
        );
    }

    #[test]
    fn pattern_addresses_find_lines() {
        let p = pattern("x");
        let text = "x\na\nx\nb";
        assert_eq!(next_matching_line(&p, text, 0, true), Ok(Some((4, false))));
        assert_eq!(next_matching_line(&p, text, 4, true), Ok(Some((0, true))));
        assert_eq!(next_matching_line(&p, text, 4, false), Ok(None));
        assert_eq!(
            previous_matching_line(&p, text, 4, true),
            Ok(Some((0, false)))
        );
        assert_eq!(
            previous_matching_line(&p, text, 0, true),
            Ok(Some((4, true)))
        );
    }

    #[test]
    fn counts_include_the_match_at_the_cursor() {
        let p = pattern("a");
        assert_eq!(count_matches(&p, "a a a", 0, 100), Ok((1, 3)));
        assert_eq!(count_matches(&p, "a a a", 3, 100), Ok((2, 3)));
        assert_eq!(count_matches(&p, "a a a", 3, 2), Ok((2, 2)));
    }
}
