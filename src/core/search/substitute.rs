//! Finding what a substitution replaces and which lines `:g` marks (Vim's `do_sub()` and
//! `ex_global()`, design §7.5, D41).
//!
//! Both sweep the contiguous search text forward once. A search from a position finds the
//! first match that starts at or after it, so lines between that position and the match have
//! no match of their own, and the sweep jumps to the match's line: each part of the text is
//! searched once.
//!
//! A substitution follows Vim's rules: each line of the range is searched from its start; a
//! match must start in the range and may extend at most a look-ahead past its end (D41).
//! Without `g`, only the first match starting on each line is replaced, but after a match that
//! spans lines the search goes on in the line it joined, as long as that line is in the range,
//! so `:%s/\n//` joins every line. An empty match where the previous match ended does not
//! count, which also ends the search of a line at its end.
//!
//! A [`ScanMemo`] remembers the result of the last search. The editor keeps it while the text
//! does not change, so that the substitutions `:g` runs line by line, or a macro, do not search
//! again text that an earlier one searched without finding a match.

use std::ops::Range;

use fancy_regex::Captures;

use crate::core::text::{ByteIdx, LineIdx, Text};

use super::{Pattern, PatternError, Replacement};

/// The lines a substitution works on and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubstituteScope {
    /// The first line of the range.
    pub first: LineIdx,
    /// The last line of the range.
    pub last: LineIdx,
    /// Replace every match on a line (`g`), not only the first.
    pub all: bool,
    /// How far past the end of the range a match may extend, in bytes (D41).
    pub lookahead: usize,
}

/// One match a substitution replaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Substitution {
    /// The matched bytes.
    pub range: Range<usize>,
    /// The text that replaces them; empty when only counting.
    pub text: String,
    /// The line whose search found the match, which a match that spans lines joins to it.
    pub line: LineIdx,
}

/// What a substitution would do.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubstitutePlan {
    /// The matches to replace, in order.
    pub substitutions: Vec<Substitution>,
    /// The number of lines with a substitution (Vim's `sub_nlines`).
    pub lines: usize,
    /// The sweep stopped early because the user interrupted it.
    pub interrupted: bool,
    /// The line of the last substitution, counted after all of them are made: where Vim
    /// leaves the cursor.
    pub last_line: Option<LineIdx>,
}

/// The result of the last search, for searches of the same text with the same pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanMemo {
    from: usize,
    end: usize,
    found: Option<Range<usize>>,
}

impl ScanMemo {
    /// The first match at or after `pos` that ends by `end`, if this memo knows it.
    fn lookup(&self, pos: usize, end: usize) -> Option<Option<Range<usize>>> {
        if pos < self.from {
            return None;
        }
        match &self.found {
            // A larger bound found nothing, so a smaller one finds nothing either.
            None if end <= self.end => Some(None),
            Some(found) if end == self.end && pos <= found.start => Some(Some(found.clone())),
            _ => None,
        }
    }
}

/// A match: its range, and its groups when the replacement needs them.
/// The text a substitution or `:g` searches: the buffer's text from a byte offset, the
/// start of a line, to its end (see [`SearchTexts::get_from`]).
///
/// [`SearchTexts::get_from`]: super::SearchTexts::get_from
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Haystack<'t> {
    text: &'t str,
    base: usize,
}

impl<'t> Haystack<'t> {
    /// The whole text.
    #[must_use]
    pub fn whole(text: &'t str) -> Self {
        Self { text, base: 0 }
    }

    /// `text` is the buffer's text from byte `base` to its end.
    #[must_use]
    pub fn from_offset(text: &'t str, base: usize) -> Self {
        Self { text, base }
    }

    /// The byte offset in the buffer where the text starts.
    #[must_use]
    pub fn base(&self) -> usize {
        self.base
    }

    /// The text, from [`Haystack::base`] to the end of the buffer's text.
    #[must_use]
    pub fn text(&self) -> &'t str {
        self.text
    }

    /// The length of the buffer's text.
    #[must_use]
    pub fn len(&self) -> usize {
        self.base + self.text.len()
    }

    /// Returns `true` if the buffer's text is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The text at buffer offsets `range`, if it is here.
    fn get(&self, range: Range<usize>) -> Option<&'t str> {
        let start = range.start.checked_sub(self.base)?;
        let end = range.end.checked_sub(self.base)?;
        self.text.get(start..end)
    }

    /// The buffer offset after the character at `pos`.
    fn next_char(&self, pos: usize) -> usize {
        pos.checked_sub(self.base)
            .map_or(pos + 1, |p| next_char(self.text, p) + self.base)
    }
}

type Found<'t> = (Range<usize>, Option<Captures<'t, str>>);

/// Searches with a memo; finds captures when the replacement needs them.
struct Scanner<'t, 'p> {
    text: Haystack<'t>,
    pattern: &'p Pattern,
    end: usize,
    captures: bool,
    memo: &'p mut Option<ScanMemo>,
}

impl<'t> Scanner<'t, '_> {
    fn find(&mut self, pos: usize) -> Result<Option<Found<'t>>, PatternError> {
        let base = self.text.base;
        // `\G` depends on where a search starts, so its results cannot be reused.
        let reusable = !self.pattern.info().anchors_text;
        let known = self
            .memo
            .as_ref()
            .filter(|_| reusable)
            .and_then(|memo| memo.lookup(pos, self.end));
        let range = match known {
            Some(None) => return Ok(None),
            Some(Some(range)) => range,
            None if self.captures => {
                let captures = self.captures_within(pos)?;
                let range = captures
                    .as_ref()
                    .and_then(|c| c.get(0))
                    .map(|m| m.start() + base..m.end() + base);
                self.remember(pos, range.clone());
                return Ok(range.map(|r| (r, captures)));
            }
            None => {
                let range = self
                    .pattern
                    .find_within(self.text.text, pos.saturating_sub(base), self.end - base)?
                    .map(|r| r.start + base..r.end + base);
                self.remember(pos, range.clone());
                match range {
                    Some(range) => range,
                    None => return Ok(None),
                }
            }
        };
        let captures = if self.captures {
            self.captures_within(range.start)?
        } else {
            None
        };
        Ok(Some((range, captures)))
    }

    /// The captures of the first match at or after buffer offset `pos`.
    fn captures_within(&self, pos: usize) -> Result<Option<Captures<'t, str>>, PatternError> {
        let base = self.text.base;
        self.pattern
            .captures_within(self.text.text, pos.saturating_sub(base), self.end - base)
    }

    fn remember(&mut self, from: usize, found: Option<Range<usize>>) {
        *self.memo = Some(ScanMemo {
            from,
            end: self.end,
            found,
        });
    }
}

/// Line positions in the text, through the rope.
struct Lines<'a> {
    rope: &'a Text,
    len: usize,
    last: usize,
}

impl Lines<'_> {
    fn start(&self, line: usize) -> usize {
        self.rope
            .line_to_byte(LineIdx::new(line))
            .map_or(self.len, ByteIdx::get)
    }

    /// The end of a line's text, before its line break.
    fn end(&self, line: usize) -> usize {
        if line >= self.last {
            self.len
        } else {
            self.start(line + 1).saturating_sub(1)
        }
    }

    fn of(&self, byte: usize) -> usize {
        self.rope
            .byte_to_line(ByteIdx::new(byte.min(self.len)))
            .map_or(self.last, LineIdx::get)
    }
}

/// Finds the matches a substitution replaces in `text`, the contiguous copy of `rope`, and
/// expands the replacement for each; with no replacement it only counts them (`:s///n`).
/// `interrupted` is asked between lines; an interrupted sweep returns what it found so far.
///
/// # Errors
///
/// Returns [`PatternError::Failed`] if a search reaches the backtrack limit.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::search::{
///     CaseRule, Haystack, Pattern, Replacement, SubstituteScope, plan_substitution,
/// };
/// use vied::core::text::{LineIdx, Text};
///
/// let text = "a-b-c\nd-e";
/// let pattern = Pattern::new("-", CaseRule::default())?;
/// let replacement = Replacement::new("+", &pattern)?;
/// let scope = SubstituteScope {
///     first: LineIdx::new(0),
///     last: LineIdx::new(1),
///     all: false,
///     lookahead: 1024,
/// };
/// let mut memo = None;
/// let plan = plan_substitution(
///     Haystack::whole(text), &Text::from(text), &pattern, Some(&replacement), &scope, &mut memo, &|| false,
/// )?;
/// let ranges: Vec<_> = plan.substitutions.iter().map(|s| s.range.clone()).collect();
/// assert_eq!(ranges, [1..2, 7..8]);
/// assert_eq!(plan.lines, 2);
/// # Ok(())
/// # }
/// ```
pub fn plan_substitution(
    text: Haystack<'_>,
    rope: &Text,
    pattern: &Pattern,
    replacement: Option<&Replacement>,
    scope: &SubstituteScope,
    memo: &mut Option<ScanMemo>,
    interrupted: &dyn Fn() -> bool,
) -> Result<SubstitutePlan, PatternError> {
    let lines = Lines {
        rope,
        len: text.len(),
        last: rope.last_line().get(),
    };
    let first = scope.first.get();
    let last = scope.last.get().min(lines.last);
    let mut plan = SubstitutePlan::default();
    if first > last || lines.start(first) < text.base {
        return Ok(plan);
    }
    // A pattern that cannot match a line break is searched in the range only.
    let range_end = lines.end(last);
    let end = if pattern.info().is_line_local() {
        range_end
    } else {
        range_end.saturating_add(scope.lookahead).min(text.len())
    };
    let mut scanner = Scanner {
        text,
        pattern,
        end,
        captures: replacement.is_some_and(Replacement::needs_captures),
        memo,
    };
    // `line` is where the search is, and `search` the line whose search it is: a match that
    // spans lines moves `line` to the line it joined, but the search goes on.
    let mut line = first;
    let mut search = first;
    let mut counted = None;
    let mut pos = lines.start(first);
    let mut previous_end = None;
    // How many lines the substitutions so far add (or remove, when negative), and how many
    // those before the current search's line do.
    let mut shift: isize = 0;
    let mut shift_before_search: isize = 0;
    while let Some((found, captures)) = scanner.find(pos)? {
        let found_line = lines.of(found.start);
        if found_line > line {
            if found_line > last {
                break;
            }
            if interrupted() {
                plan.interrupted = true;
                break;
            }
            line = found_line;
            search = line;
            previous_end = None;
        }
        if found.is_empty() && previous_end == Some(found.start) {
            // Vim: an empty match where the previous one ended does not count.
            if found.start >= lines.end(line) {
                line += 1;
                search = line;
                if line > last {
                    break;
                }
                pos = lines.start(line);
                previous_end = None;
            } else {
                pos = text.next_char(found.start);
                if pos >= lines.end(line) && !pattern.info().may_match_line_break {
                    // Vim: once at the end of the line, a pattern that cannot match a line
                    // break has nothing more to match there.
                    line += 1;
                    search = line;
                    if line > last {
                        break;
                    }
                    pos = lines.start(line);
                    previous_end = None;
                }
            }
            continue;
        }
        let mut replaced = String::new();
        if let Some(replacement) = replacement {
            replacement.expand(captures.as_ref(), &mut replaced);
        }
        if counted != Some(search) {
            plan.lines += 1;
            counted = Some(search);
            shift_before_search = shift;
        }
        let removed = text
            .get(found.clone())
            .map_or(0, |m| m.matches('\n').count());
        shift += line_count(&replaced) - line_count_of(removed);
        let after = isize::try_from(search).unwrap_or(isize::MAX) + shift_before_search;
        plan.last_line = Some(LineIdx::new(usize::try_from(after).unwrap_or(0)));
        let end_line = lines.of(found.end);
        plan.substitutions.push(Substitution {
            range: found.clone(),
            text: replaced,
            line: LineIdx::new(search),
        });
        if end_line > line {
            // The match joins lines: go on in the joined line while it is in the range.
            if end_line > last {
                break;
            }
            line = end_line;
            pos = found.end;
            previous_end = Some(found.end);
            continue;
        }
        let at_line_end = found.end >= lines.end(line);
        if scope.all && !(at_line_end && !pattern.info().may_match_line_break) {
            pos = found.end;
            previous_end = Some(found.end);
            continue;
        }
        line += 1;
        search = line;
        if line > last {
            break;
        }
        if interrupted() {
            plan.interrupted = true;
            break;
        }
        pos = lines.start(line);
        previous_end = None;
    }
    Ok(plan)
}

/// Returns the lines from `first` to `last` on which a match of `pattern` starts, or, with
/// `invert`, those on which none does (`:g` and `:v`), and whether the user interrupted the
/// sweep.
///
/// # Errors
///
/// Returns [`PatternError::Failed`] if a search reaches the backtrack limit.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::search::{CaseRule, Pattern, matching_lines};
/// use vied::core::text::{LineIdx, Text};
///
/// let text = "ax\nb\ncx";
/// let pattern = Pattern::new("x", CaseRule::default())?;
/// let rope = Text::from(text);
/// let (lines, _) = matching_lines(text, &rope, &pattern, LineIdx::new(0), LineIdx::new(2), false, &|| false)?;
/// assert_eq!(lines, [LineIdx::new(0), LineIdx::new(2)]);
/// let (lines, _) = matching_lines(text, &rope, &pattern, LineIdx::new(0), LineIdx::new(2), true, &|| false)?;
/// assert_eq!(lines, [LineIdx::new(1)]);
/// # Ok(())
/// # }
/// ```
pub fn matching_lines(
    text: &str,
    rope: &Text,
    pattern: &Pattern,
    first: LineIdx,
    last: LineIdx,
    invert: bool,
    interrupted: &dyn Fn() -> bool,
) -> Result<(Vec<LineIdx>, bool), PatternError> {
    let lines = Lines {
        rope,
        len: text.len(),
        last: rope.last_line().get(),
    };
    let first = first.get();
    let last = last.get().min(lines.last);
    let mut marked = Vec::new();
    if first > last {
        return Ok((marked, false));
    }
    let mut line = first;
    while line <= last {
        if interrupted() {
            return Ok((marked, true));
        }
        let found = pattern
            .find_at(text, lines.start(line))?
            .map(|m| lines.of(m.start));
        let next = found.unwrap_or(usize::MAX);
        if invert {
            let stop = next.min(last.saturating_add(1));
            marked.extend((line..stop).map(LineIdx::new));
            if next > last {
                break;
            }
        } else if next <= last {
            marked.push(LineIdx::new(next));
        } else {
            break;
        }
        line = next + 1;
    }
    Ok((marked, false))
}

/// The number of line breaks in `text`, as a signed count.
fn line_count(text: &str) -> isize {
    line_count_of(text.matches('\n').count())
}

fn line_count_of(breaks: usize) -> isize {
    isize::try_from(breaks).unwrap_or(isize::MAX)
}

/// The offset after the character at `pos`.
fn next_char(text: &str, pos: usize) -> usize {
    text.get(pos..)
        .and_then(|rest| rest.chars().next())
        .map_or(pos + 1, |c| pos + c.len_utf8())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::search::CaseRule;

    fn plan(text: &str, pat: &str, rep: &str, all: bool, lines: (usize, usize)) -> Vec<String> {
        plan_with(text, pat, rep, all, lines, 1 << 20)
            .substitutions
            .iter()
            .map(|s| format!("{}..{}={}", s.range.start, s.range.end, s.text))
            .collect()
    }

    fn plan_with(
        text: &str,
        pat: &str,
        rep: &str,
        all: bool,
        (first, last): (usize, usize),
        lookahead: usize,
    ) -> SubstitutePlan {
        let pattern = Pattern::new(pat, CaseRule::default()).expect("valid pattern");
        let replacement = Replacement::new(rep, &pattern).expect("valid replacement");
        let scope = SubstituteScope {
            first: LineIdx::new(first),
            last: LineIdx::new(last),
            all,
            lookahead,
        };
        let mut memo = None;
        plan_substitution(
            Haystack::whole(text),
            &Text::from(text),
            &pattern,
            Some(&replacement),
            &scope,
            &mut memo,
            &|| false,
        )
        .expect("no backtrack limit")
    }

    /// Applies a plan, as the editor does.
    fn apply(text: &str, plan: &SubstitutePlan) -> String {
        let mut out = String::new();
        let mut at = 0;
        for sub in &plan.substitutions {
            out.push_str(text.get(at..sub.range.start).unwrap_or(""));
            out.push_str(&sub.text);
            at = sub.range.end;
        }
        out.push_str(text.get(at..).unwrap_or(""));
        out
    }

    fn substitute(text: &str, pat: &str, rep: &str, all: bool) -> String {
        let last = text.matches('\n').count();
        apply(text, &plan_with(text, pat, rep, all, (0, last), 1 << 20))
    }

    #[test]
    fn without_g_only_the_first_match_of_each_line_is_replaced() {
        assert_eq!(substitute("aXa\naa\nb", "a", "-", false), "-Xa\n-a\nb");
        assert_eq!(substitute("aXa\naa\nb", "a", "-", true), "-X-\n--\nb");
        assert_eq!(plan("a\na\na", "a", "b", false, (1, 1)), ["2..3=b"]);
    }

    #[test]
    fn a_haystack_from_the_first_line_gives_the_same_plan() {
        let text = "ab c\nb  \nxb\n b\n";
        let rope = Text::from(text);
        for pat in ["b", r"\s+$", "^b", r"b\n", r"\bb", "(?<=x)b", r"(?<=\s)b"] {
            let pattern = Pattern::new(pat, CaseRule::default()).expect("valid pattern");
            if !pattern.info().searches_from_line() {
                continue;
            }
            let replacement = Replacement::new("Z", &pattern).expect("valid replacement");
            for first in 0..4 {
                let scope = SubstituteScope {
                    first: LineIdx::new(first),
                    last: LineIdx::new(3),
                    all: true,
                    lookahead: 1 << 20,
                };
                let base = rope.line_to_byte(LineIdx::new(first)).expect("line").get();
                let plan = |haystack| {
                    plan_substitution(
                        haystack,
                        &rope,
                        &pattern,
                        Some(&replacement),
                        &scope,
                        &mut None,
                        &|| false,
                    )
                    .expect("no limit")
                };
                assert_eq!(
                    plan(Haystack::from_offset(&text[base..], base)),
                    plan(Haystack::whole(text)),
                    "{pat:?} from line {first}"
                );
            }
        }
    }

    #[test]
    fn empty_matches_follow_vim() {
        // `:s/x*/-/g` and the others as in Vim 9.1 (not Perl's "-a-b-c-" for the first).
        assert_eq!(substitute("abc\nzz", "x*", "-", true), "-a-b-c\n-z-z");
        assert_eq!(substitute("abxc", "x*", "-", true), "-a-b-c");
        assert_eq!(substitute("abc", "b*", "-", true), "-a-c");
        assert_eq!(substitute("abc", "c*", "-", true), "-a-b-");
        assert_eq!(substitute("abc", "()", "-", true), "-a-b-c");
        assert_eq!(substitute("aaa", "a*", "-", true), "-");
        assert_eq!(substitute("abc", "$", "-", true), "abc-");
        assert_eq!(substitute("ab\n\ncd", "^", ">", true), ">ab\n>\n>cd");
        assert_eq!(substitute("ab\ncd", "$", "<", true), "ab<\ncd<");
    }

    #[test]
    fn a_match_that_joins_lines_goes_on_in_the_joined_line() {
        // `:%s/\n//` joins every line, with or without `g`.
        assert_eq!(substitute("a\nb\nc\nd", "\\n", "", false), "abcd");
        // Only lines in the range are joined.
        let text = "a\nb\nc\nd";
        assert_eq!(
            apply(text, &plan_with(text, "\\n", "", false, (0, 1), 64)),
            "abc\nd"
        );
        // Without `g`, the joined line gets one more substitution only for a match that
        // joins again.
        assert_eq!(substitute("ab\nab\nab", "b\\na", "-", false), "a--b");
        // Finding H-7: `\b` in a class is a backspace, so this range holds `\n`; the pattern
        // was thought never to match a line break, and was searched in the range only.
        let text = "a\tb\nc";
        assert_eq!(
            apply(text, &plan_with(text, r"[\b-\r]", "X", true, (0, 0), 64)),
            "aXbXc"
        );
    }

    #[test]
    fn matches_must_start_in_the_range_and_may_end_within_the_lookahead() {
        let text = "x\na\nbbbb\nc";
        // The match starts on line 1 (the range) and ends on line 2: 4 bytes past the range.
        let long = plan_with(text, "a\\nb+", "-", false, (1, 1), 8);
        assert_eq!(apply(text, &long), "x\n-\nc");
        let just_inside = plan_with(text, "a\\nb+", "-", false, (1, 1), 5);
        assert_eq!(apply(text, &just_inside), "x\n-\nc");
        // With less look-ahead, `b+` matches fewer.
        let shorter = plan_with(text, "a\\nb+", "-", false, (1, 1), 3);
        assert_eq!(apply(text, &shorter), "x\n-bb\nc");
        // A match that cannot end within the look-ahead is not found.
        let beyond = plan_with(text, "a\\nbbbb", "-", false, (1, 1), 4);
        assert!(beyond.substitutions.is_empty());
        let inside = plan_with(text, "a\\nbbbb", "-", false, (1, 1), 5);
        assert_eq!(inside.substitutions.len(), 1);
        // `$` at the look-ahead's end is not the end of a line.
        let dollar = plan_with(text, "a\\nb+$", "-", false, (1, 1), 4);
        assert!(dollar.substitutions.is_empty());
        // A match that starts after the range is not replaced.
        assert!(
            plan_with(text, "b", "-", false, (0, 1), 64)
                .substitutions
                .is_empty()
        );
    }

    #[test]
    fn lines_count_the_searches_that_substituted() {
        let p = plan_with("a a\nb\na\na", "a", "x", true, (0, 3), 64);
        assert_eq!((p.substitutions.len(), p.lines), (4, 3));
        let joined = plan_with("ab\nab\nab", "b\\na", "-", false, (0, 2), 64);
        assert_eq!((joined.substitutions.len(), joined.lines), (2, 1));
        assert_eq!(joined.last_line, Some(LineIdx::new(0)));
        // Earlier substitutions that join or split lines move the last one's line.
        let p = plan_with("a\nb\nc\nd", "\\n", "", false, (0, 0), 64);
        assert_eq!(p.last_line, Some(LineIdx::new(0)));
        let p = plan_with("a\nb\nc\nb", "b", "x\ny", false, (0, 3), 64);
        assert_eq!(p.last_line, Some(LineIdx::new(4)));
        let p = plan_with("ab\nab\nab\nb", "b\\na", "-", true, (0, 3), 64);
        assert_eq!(p.last_line, Some(LineIdx::new(0)));
        let p = plan_with("x\nab\nb\nb", "b\\n", "", false, (0, 3), 64);
        assert_eq!((p.lines, p.last_line), (1, Some(LineIdx::new(1))));
    }

    #[test]
    fn the_memo_answers_a_later_search_of_the_same_text() {
        let text = "a\nb\nc\nd x";
        let pattern = Pattern::new("x", CaseRule::default()).expect("valid");
        let replacement = Replacement::new("y", &pattern).expect("valid");
        let rope = Text::from(text);
        let mut memo = None;
        let scope = |line: usize| SubstituteScope {
            first: LineIdx::new(line),
            last: LineIdx::new(line),
            all: false,
            lookahead: 1 << 20,
        };
        // A pattern that cannot match a line break searches only the range.
        let p = plan_substitution(
            Haystack::whole(text),
            &rope,
            &pattern,
            Some(&replacement),
            &scope(0),
            &mut memo,
            &|| false,
        )
        .expect("no limit");
        assert!(p.substitutions.is_empty());
        assert_eq!(
            memo,
            Some(ScanMemo {
                from: 0,
                end: 1,
                found: None
            })
        );
        let pattern = Pattern::new("\\sx", CaseRule::default()).expect("valid");
        memo = None;
        let _ = plan_substitution(
            Haystack::whole(text),
            &rope,
            &pattern,
            Some(&replacement),
            &scope(0),
            &mut memo,
            &|| false,
        );
        assert_eq!(
            memo,
            Some(ScanMemo {
                from: 0,
                end: text.len(),
                found: Some(7..9)
            })
        );
        // Line 1 lies before the match: the memo answers without a search.
        let known = memo.as_ref().and_then(|m| m.lookup(2, text.len()));
        assert_eq!(known, Some(Some(7..9)));
        assert_eq!(memo.as_ref().and_then(|m| m.lookup(8, text.len())), None);
    }

    #[test]
    fn global_marks_lines_with_a_match_starting_on_them() {
        let text = "ab\ncd\n\nab";
        let rope = Text::from(text);
        let marked = |pat: &str, invert: bool| {
            let pattern = Pattern::new(pat, CaseRule::default()).expect("valid");
            matching_lines(
                text,
                &rope,
                &pattern,
                LineIdx::new(0),
                LineIdx::new(3),
                invert,
                &|| false,
            )
            .expect("no limit")
            .0
            .into_iter()
            .map(LineIdx::get)
            .collect::<Vec<_>>()
        };
        assert_eq!(marked("b", false), [0, 3]);
        assert_eq!(marked("b", true), [1, 2]);
        assert_eq!(marked("^", false), [0, 1, 2, 3]);
        assert_eq!(marked("^$", false), [2]);
        // A match that spans lines marks the line it starts on.
        assert_eq!(marked("b\\nc", false), [0]);
        assert_eq!(marked("zzz", true), [0, 1, 2, 3]);
    }
}
