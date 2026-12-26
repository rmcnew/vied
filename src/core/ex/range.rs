//! Ex ranges (`:help cmdline-ranges`).
//!
//! A range is parsed into [`Range`], a list of items separated by `,` or `;`, and evaluated
//! against an [`AddressContext`] that supplies the cursor line, the buffer's length, marks,
//! and searches. Evaluation follows Vim's `parse_cmd_range()` and `get_address()`: each item
//! may have offsets (`.+3`, `'a-`), a number right after an address is an offset (`:.5` is
//! `:.+5`), a pattern may follow another address and searches from there (`/a//b/`), and
//! after `;` the cursor moves to the address before the next one is read. Line numbers are
//! 1-based, as in Vim; 0 means "before the first line".

use crate::core::search::find_delimiter;

use super::ExError;

/// The start of an address (`:help :range`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Base {
    /// `{number}`.
    Number(u64),
    /// `.`: the cursor line.
    Current,
    /// `$`: the last line.
    Last,
    /// `'x`: the line of a mark.
    Mark(char),
    /// `/{pattern}/` or `?{pattern}?`; an empty pattern stands for the last search pattern.
    Search {
        /// The pattern, as typed.
        pattern: String,
        /// `/`: the next matching line; `?`: the previous one.
        forward: bool,
    },
    /// `\/` and `\?`: the next or previous line where the last search pattern matches.
    LastSearch {
        /// `\/`.
        forward: bool,
    },
    /// `\&`: the next line where the last substitute pattern matches.
    LastSubstitute,
}

/// One step of an address: an optional base and the sum of its offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressPart {
    /// Where the step starts; `None` continues from the previous step or the cursor line.
    pub base: Option<Base>,
    /// The sum of the `+`/`-` offsets, if any were given.
    pub offset: Option<i64>,
}

/// One item of a range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeItem {
    /// No address before a separator or the command (`:,5d` has one empty item first).
    Empty,
    /// An address: a base with offsets, possibly followed by patterns (`/a//b/+1`).
    Address(Vec<AddressPart>),
    /// `%`: the whole buffer.
    Whole,
    /// `*`: the last Visual area, as `'<,'>` (`:help :star`).
    Visual,
}

/// What follows a range item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Separator {
    /// `,`.
    Comma,
    /// `;`: the cursor moves to the address before the next one is read.
    Semicolon,
}

/// A parsed range: items, each followed by a separator except the last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Range {
    items: Vec<(RangeItem, Option<Separator>)>,
}

impl Default for Range {
    fn default() -> Self {
        Self {
            items: vec![(RangeItem::Empty, None)],
        }
    }
}

/// What a range needs from the editor.
pub trait AddressContext {
    /// Returns the number of lines in the buffer (at least 1).
    fn line_count(&self) -> usize;

    /// Returns the line of a mark.
    ///
    /// # Errors
    ///
    /// Returns an error if the mark is not set or is in another buffer (E20).
    fn mark_line(&mut self, name: char) -> Result<usize, ExError>;

    /// Returns the next line after `from` (or the previous line before it, when `forward` is
    /// `false`) where `pattern` matches, wrapping around the buffer with 'wrapscan'. `None`
    /// stands for the last search pattern. A forward search from line 0 also finds line 1.
    ///
    /// # Errors
    ///
    /// Returns an error if the pattern is invalid or does not match (E486), or if there is no
    /// previous pattern (E35).
    fn search_line(
        &mut self,
        pattern: Option<&str>,
        forward: bool,
        from: usize,
    ) -> Result<usize, ExError>;

    /// Returns the next line after `from` where the last substitute pattern matches.
    ///
    /// # Errors
    ///
    /// Returns an error if there is no previous substitute pattern (E35) or it does not match.
    fn substitute_line(&mut self, from: usize) -> Result<usize, ExError>;

    /// Returns the first and last lines of the last Visual area (`'<` and `'>`).
    ///
    /// # Errors
    ///
    /// Returns an error if there has been no Visual area in the buffer (E20).
    fn visual_lines(&mut self) -> Result<(usize, usize), ExError>;
}

/// An evaluated range, in 1-based lines, as Vim's `line1`, `line2`, and `addr_count`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineRange {
    /// The first line; may be 0 ("before the first line"), negative, or past the end until
    /// the command checks it.
    pub line1: i64,
    /// The last line.
    pub line2: i64,
    /// How many addresses were given: 0, 1, or 2 (more count as 2).
    pub count: usize,
    /// The line the cursor moved to with `;`, if any.
    pub cursor: Option<usize>,
}

impl Range {
    /// Returns `true` if no address was given.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        matches!(self.items.as_slice(), [(RangeItem::Empty, None)])
    }

    /// Returns the items and their separators.
    #[must_use]
    pub fn items(&self) -> &[(RangeItem, Option<Separator>)] {
        &self.items
    }

    /// Parses a range from the start of `text` and returns it with the rest of the text.
    ///
    /// # Errors
    ///
    /// Returns [`ExError::InvalidAddress`] for a `'` without a mark name,
    /// [`ExError::BackslashAddress`] for a `\` not followed by `/`, `?`, or `&`, and
    /// [`ExError::LineNumberOutOfRange`] for a number too large to be a line number.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use guru::core::ex::range::{Range, RangeItem};
    ///
    /// let (range, rest) = Range::parse("'a,.+2d")?;
    /// assert_eq!(range.items().len(), 2);
    /// assert_eq!(rest, "d");
    /// let (range, rest) = Range::parse("%s/a/b/")?;
    /// assert_eq!(range.items()[0].0, RangeItem::Whole);
    /// assert_eq!(rest, "s/a/b/");
    /// # Ok(())
    /// # }
    /// ```
    pub fn parse(text: &str) -> Result<(Range, &str), ExError> {
        let mut items = Vec::new();
        let mut rest = text;
        loop {
            rest = rest.trim_start_matches(is_blank);
            let (item, after) = parse_item(rest)?;
            rest = after;
            let separator = match rest.chars().next() {
                Some(',') => Some(Separator::Comma),
                Some(';') => Some(Separator::Semicolon),
                _ => None,
            };
            items.push((item, separator));
            match separator {
                Some(_) => rest = rest.get(1..).unwrap_or(""),
                None => break,
            }
        }
        Ok((Range { items }, rest))
    }

    /// Evaluates the range with the cursor on `cursor_line` (1-based).
    ///
    /// Without addresses, both lines are the cursor line and the count is 0. Line numbers are
    /// not checked here: the command decides whether 0, negative, or too large lines are
    /// errors.
    ///
    /// # Errors
    ///
    /// Returns the context's errors for marks and searches.
    pub fn evaluate(
        &self,
        cursor_line: usize,
        context: &mut dyn AddressContext,
    ) -> Result<LineRange, ExError> {
        let mut cursor = to_i64(cursor_line);
        let mut moved = None;
        let mut line1 = cursor;
        let mut line2 = cursor;
        let mut count = 0usize;
        let mut last_was_empty = true;
        for (item, separator) in &self.items {
            line1 = line2;
            line2 = cursor;
            last_was_empty = false;
            match item {
                RangeItem::Empty => last_was_empty = true,
                RangeItem::Whole => {
                    line1 = 1;
                    line2 = to_i64(context.line_count());
                    count = count.saturating_add(1);
                }
                RangeItem::Visual => {
                    let (start, end) = context.visual_lines()?;
                    line1 = to_i64(start);
                    line2 = to_i64(end);
                    count = count.saturating_add(1);
                }
                RangeItem::Address(parts) => {
                    line2 = evaluate_address(parts, cursor, context)?;
                }
            }
            count = count.saturating_add(1);
            if *separator == Some(Separator::Semicolon) {
                // Vim's check_cursor(): a line past the end moves to the last line; line 0
                // stays, so that `0;/pat/` also finds the first line.
                let last = to_i64(context.line_count());
                cursor = if line2 > 0 { line2.min(last) } else { 0 };
                moved = Some(usize::try_from(cursor.max(1)).unwrap_or(1));
            }
        }
        if count == 1 {
            line1 = line2;
            if last_was_empty {
                count = 0;
            }
        }
        Ok(LineRange {
            line1,
            line2,
            count: count.min(2),
            cursor: moved,
        })
    }
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn to_i64(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Returns `text` from where Vim's `skip_range()` finds the command after the range at its
/// start: past every character that can be part of a range, a pattern and its escaped
/// delimiters, `\/`, `\?`, and `\&`, a mark at the start or after `,` or `;`, and then any
/// `:` and blanks and a `*`. This can go past the end of the range that [`Range::parse`]
/// reads: as in Vim, which looks up the command here but evaluates only the range it reads,
/// what lies between is ignored (`:2.d` and `:/a/\/d` delete line 2).
pub(super) fn skip_range(text: &str) -> &str {
    const RANGE_CHARS: &str = " \t0123456789.$%'/?-+,;\\";
    let mut chars = text.char_indices().peekable();
    let mut end = text.len();
    while let Some(&(i, c)) = chars.peek() {
        if !RANGE_CHARS.contains(c) {
            end = i;
            break;
        }
        chars.next();
        match c {
            '\\' => match chars.peek() {
                Some((_, '/' | '?' | '&')) => {}
                _ => {
                    end = i;
                    break;
                }
            },
            '\'' => {
                // A mark is only taken at the start or after a separator.
                let before = text.get(..i).unwrap_or("").trim_end_matches([' ', '\t']);
                if !before.is_empty() && !before.ends_with([',', ';']) {
                    end = i;
                    break;
                }
            }
            '/' | '?' => {
                // The pattern, up to its delimiter, which a backslash escapes.
                while let Some(&(_, p)) = chars.peek() {
                    if p == c {
                        break;
                    }
                    chars.next();
                    if p == '\\' {
                        chars.next();
                    }
                }
            }
            _ => continue,
        }
        // The character after a `\`, the mark's name, or the closing delimiter.
        chars.next();
    }
    let mut rest = text.get(end..).unwrap_or("");
    while let Some(after) = rest.strip_prefix(':') {
        rest = after.trim_start_matches([' ', '\t']);
    }
    if let Some(after) = rest.strip_prefix('*') {
        rest = after.trim_start_matches([' ', '\t']);
    }
    rest
}

/// Parses one item: `%`, `*`, an address, or nothing.
fn parse_item(text: &str) -> Result<(RangeItem, &str), ExError> {
    let mut parts = Vec::new();
    let mut rest = text;
    let mut first = true;
    loop {
        let (base, after) = if first {
            parse_base(rest)?
        } else {
            // After the first step, only a pattern continues the address (`/a//b/`).
            match rest.chars().next() {
                Some('/' | '?') => parse_base(rest)?,
                _ => break,
            }
        };
        if first && base.is_none() {
            // `%` and `*` stand alone, without offsets (as in Vim).
            if let Some(after) = rest.strip_prefix('%') {
                return Ok((RangeItem::Whole, after));
            }
            if let Some(after) = rest.strip_prefix('*') {
                return Ok((RangeItem::Visual, after));
            }
        }
        first = false;
        rest = after;
        let (offset, after) = parse_offsets(rest)?;
        rest = after;
        if base.is_none() && offset.is_none() {
            break;
        }
        parts.push(AddressPart { base, offset });
        if !matches!(rest.chars().next(), Some('/' | '?')) {
            break;
        }
    }
    if parts.is_empty() {
        Ok((RangeItem::Empty, rest))
    } else {
        Ok((RangeItem::Address(parts), rest))
    }
}

/// Parses the base of an address, if one starts `text`.
fn parse_base(text: &str) -> Result<(Option<Base>, &str), ExError> {
    let mut chars = text.chars();
    let Some(c) = chars.next() else {
        return Ok((None, text));
    };
    let after = chars.as_str();
    match c {
        '.' => Ok((Some(Base::Current), after)),
        '$' => Ok((Some(Base::Last), after)),
        '\'' => match after.chars().next() {
            Some(name) if name != '\n' => {
                let rest = after.get(name.len_utf8()..).unwrap_or("");
                Ok((Some(Base::Mark(name)), rest))
            }
            _ => Err(ExError::InvalidAddress),
        },
        '/' | '?' => {
            let forward = c == '/';
            let (pattern, rest) = match find_delimiter(after, c) {
                Some(end) => (
                    after.get(..end).unwrap_or(""),
                    after.get(end + 1..).unwrap_or(""),
                ),
                // The closing delimiter may be left out at the end of the line.
                None => (after, ""),
            };
            Ok((
                Some(Base::Search {
                    pattern: pattern.to_string(),
                    forward,
                }),
                rest,
            ))
        }
        '\\' => match after.chars().next() {
            Some('/') => Ok((
                Some(Base::LastSearch { forward: true }),
                after.get(1..).unwrap_or(""),
            )),
            Some('?') => Ok((
                Some(Base::LastSearch { forward: false }),
                after.get(1..).unwrap_or(""),
            )),
            Some('&') => Ok((Some(Base::LastSubstitute), after.get(1..).unwrap_or(""))),
            _ => Err(ExError::BackslashAddress),
        },
        c if c.is_ascii_digit() => {
            let (n, rest) = parse_number(text)?;
            Ok((Some(Base::Number(n)), rest))
        }
        _ => Ok((None, text)),
    }
}

/// Parses `+`, `-`, `+{N}`, `-{N}`, and `{N}` offsets after an address, with blanks between
/// them, and returns their sum.
fn parse_offsets(text: &str) -> Result<(Option<i64>, &str), ExError> {
    let mut rest = text;
    let mut total: Option<i64> = None;
    loop {
        // Blanks may separate offsets, and are skipped after the last one, as in Vim.
        rest = rest.trim_start_matches(is_blank);
        let Some(c) = rest.chars().next() else {
            break;
        };
        let (sign, after) = match c {
            '+' => (1i64, rest.get(1..).unwrap_or("")),
            '-' => (-1i64, rest.get(1..).unwrap_or("")),
            // A number right after an address is added to it.
            c if c.is_ascii_digit() => (1i64, rest),
            _ => break,
        };
        let (n, after) = if after.starts_with(|c: char| c.is_ascii_digit()) {
            parse_number(after)?
        } else {
            (1, after)
        };
        let n = i64::try_from(n).map_err(|_| ExError::LineNumberOutOfRange)?;
        total = Some(
            total
                .unwrap_or(0)
                .checked_add(sign.saturating_mul(n))
                .ok_or(ExError::LineNumberOutOfRange)?,
        );
        rest = after;
    }
    Ok((total, rest))
}

/// Parses a run of digits.
fn parse_number(text: &str) -> Result<(u64, &str), ExError> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let digits = text.get(..end).unwrap_or("");
    let n = digits
        .parse::<u64>()
        .map_err(|_| ExError::LineNumberOutOfRange)?;
    if i64::try_from(n).is_err() {
        return Err(ExError::LineNumberOutOfRange);
    }
    Ok((n, text.get(end..).unwrap_or("")))
}

/// Evaluates an address from the cursor line `cursor`.
fn evaluate_address(
    parts: &[AddressPart],
    cursor: i64,
    context: &mut dyn AddressContext,
) -> Result<i64, ExError> {
    let mut line: Option<i64> = None;
    for part in parts {
        if let Some(base) = &part.base {
            line = Some(match base {
                Base::Number(n) => i64::try_from(*n).unwrap_or(i64::MAX),
                Base::Current => cursor,
                Base::Last => to_i64(context.line_count()),
                Base::Mark(name) => to_i64(context.mark_line(*name)?),
                Base::Search { pattern, forward } => {
                    let from = search_start(line, cursor, context);
                    let pattern = (!pattern.is_empty()).then_some(pattern.as_str());
                    to_i64(context.search_line(pattern, *forward, from)?)
                }
                Base::LastSearch { forward } => {
                    let from = search_start(line, cursor, context);
                    to_i64(context.search_line(None, *forward, from)?)
                }
                Base::LastSubstitute => {
                    let from = search_start(line, cursor, context);
                    to_i64(context.substitute_line(from)?)
                }
            });
        }
        if let Some(offset) = part.offset {
            let base = line.unwrap_or(cursor);
            line = Some(
                base.checked_add(offset)
                    .ok_or(ExError::LineNumberOutOfRange)?,
            );
        }
    }
    Ok(line.unwrap_or(cursor))
}

/// Where a pattern address starts searching: after another address before it, else the
/// cursor line.
fn search_start(line: Option<i64>, cursor: i64, context: &dyn AddressContext) -> usize {
    let from = match line {
        Some(line) if line > 0 => line.min(to_i64(context.line_count())),
        _ => cursor,
    };
    usize::try_from(from.max(0)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buffer of `lines` lines in which `pattern` "matches" the listed lines.
    struct Fake {
        lines: usize,
        matches: Vec<usize>,
        marks: Vec<(char, usize)>,
    }

    impl AddressContext for Fake {
        fn line_count(&self) -> usize {
            self.lines
        }

        fn mark_line(&mut self, name: char) -> Result<usize, ExError> {
            self.marks
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, l)| *l)
                .ok_or(ExError::Mark(crate::core::marks::MarkError::NotSet))
        }

        fn search_line(
            &mut self,
            _pattern: Option<&str>,
            forward: bool,
            from: usize,
        ) -> Result<usize, ExError> {
            let found = if forward {
                self.matches
                    .iter()
                    .copied()
                    .find(|l| *l > from)
                    .or_else(|| self.matches.first().copied())
            } else {
                self.matches
                    .iter()
                    .rev()
                    .copied()
                    .find(|l| *l < from)
                    .or_else(|| self.matches.last().copied())
            };
            found.ok_or(ExError::PatternNotFound {
                pattern: String::new(),
            })
        }

        fn substitute_line(&mut self, from: usize) -> Result<usize, ExError> {
            self.search_line(None, true, from)
        }

        fn visual_lines(&mut self) -> Result<(usize, usize), ExError> {
            Ok((2, 4))
        }
    }

    fn fake() -> Fake {
        Fake {
            lines: 10,
            matches: vec![3, 7],
            marks: vec![('a', 5)],
        }
    }

    fn eval(text: &str, cursor: usize) -> Result<(i64, i64, usize, String), ExError> {
        let (range, rest) = Range::parse(text)?;
        let r = range.evaluate(cursor, &mut fake())?;
        Ok((r.line1, r.line2, r.count, rest.to_string()))
    }

    #[test]
    fn single_addresses_and_offsets() -> Result<(), ExError> {
        assert_eq!(eval("d", 4)?, (4, 4, 0, "d".into()));
        assert_eq!(eval("5d", 4)?, (5, 5, 1, "d".into()));
        assert_eq!(eval(".d", 4)?, (4, 4, 1, "d".into()));
        assert_eq!(eval("$d", 4)?, (10, 10, 1, "d".into()));
        assert_eq!(eval(".+3", 4)?, (7, 7, 1, String::new()));
        assert_eq!(eval("+", 4)?, (5, 5, 1, String::new()));
        assert_eq!(eval("++", 4)?, (6, 6, 1, String::new()));
        assert_eq!(eval("-2", 4)?, (2, 2, 1, String::new()));
        assert_eq!(eval(".5", 4)?, (9, 9, 1, String::new()));
        assert_eq!(eval("'a+1", 4)?, (6, 6, 1, String::new()));
        // A `+` followed by a blank counts 1, and the digit after it adds again, as in Vim.
        assert_eq!(eval("$-1 + 1", 4)?, (11, 11, 1, String::new()));
        Ok(())
    }

    #[test]
    fn two_addresses_and_separators() -> Result<(), ExError> {
        assert_eq!(eval("2,5d", 4)?, (2, 5, 2, "d".into()));
        assert_eq!(eval("%d", 4)?, (1, 10, 2, "d".into()));
        assert_eq!(eval("*d", 1)?, (2, 4, 2, "d".into()));
        assert_eq!(eval(",5", 4)?, (4, 5, 2, String::new()));
        assert_eq!(eval("2,", 4)?, (2, 4, 2, String::new()));
        // `:help :,`: more addresses than needed; the leftmost are ignored.
        assert_eq!(eval("1,2,3", 6)?, (2, 3, 2, String::new()));
        // With `;`, the cursor moves before the next address is read.
        assert_eq!(eval("2;+2", 6)?, (2, 4, 2, String::new()));
        assert_eq!(eval("2,+2", 6)?, (2, 8, 2, String::new()));
        let (range, _) = Range::parse("2;+2y")?;
        assert_eq!(range.evaluate(6, &mut fake())?.cursor, Some(2));
        Ok(())
    }

    #[test]
    fn pattern_addresses_search_from_the_address_before_them() -> Result<(), ExError> {
        assert_eq!(eval("/x/d", 1)?, (3, 3, 1, "d".into()));
        assert_eq!(eval("/x", 4)?, (7, 7, 1, String::new()));
        assert_eq!(eval("?x?", 4)?, (3, 3, 1, String::new()));
        // `/pat1//pat2/` searches for the second from the first's line.
        assert_eq!(eval("/x//x/", 1)?, (7, 7, 1, String::new()));
        assert_eq!(eval("/x/+1", 1)?, (4, 4, 1, String::new()));
        assert_eq!(eval("\\/", 4)?, (7, 7, 1, String::new()));
        assert_eq!(eval("\\?", 4)?, (3, 3, 1, String::new()));
        assert_eq!(eval("\\&", 4)?, (7, 7, 1, String::new()));
        // `0;/pat/` can find a match on line 1.
        let mut first = Fake {
            lines: 5,
            matches: vec![1, 4],
            marks: Vec::new(),
        };
        let (range, _) = Range::parse("0;/x/")?;
        let r = range.evaluate(3, &mut first)?;
        assert_eq!((r.line1, r.line2), (0, 1));
        Ok(())
    }

    #[test]
    fn pattern_delimiters_inside_classes_and_escapes_do_not_end_the_pattern() -> Result<(), ExError>
    {
        let (range, rest) = Range::parse("/a[/]b\\/c/d")?;
        let Some((RangeItem::Address(parts), _)) = range.items().first() else {
            panic!("an address");
        };
        assert_eq!(
            parts.first().and_then(|p| p.base.clone()),
            Some(Base::Search {
                pattern: "a[/]b\\/c".into(),
                forward: true
            })
        );
        assert_eq!(rest, "d");
        Ok(())
    }

    #[test]
    fn malformed_addresses_are_errors() {
        assert_eq!(Range::parse("'").map(|_| ()), Err(ExError::InvalidAddress));
        assert_eq!(
            Range::parse("\\x").map(|_| ()),
            Err(ExError::BackslashAddress)
        );
        assert_eq!(
            Range::parse("99999999999999999999").map(|_| ()),
            Err(ExError::LineNumberOutOfRange)
        );
        assert_eq!(
            eval("'b", 1).map(|_| ()),
            Err(ExError::Mark(crate::core::marks::MarkError::NotSet))
        );
    }

    #[test]
    fn skip_range_stops_where_vim_looks_for_the_command() {
        // Vim 9.1's skip_range(), for review finding L-4.
        for (text, rest) in [
            ("2.d", "d"),
            ("/foo/\\/d", "d"),
            ("/a\\/b/,\\?\\&$-1;'a+2 : :*p", "p"),
            ("2\\?x", "x"),
            ("'<,'>s/a/b/", "s/a/b/"),
            ("2, 'a,3d", "d"),
            // A mark after an address without a separator, blanks or not, is not part of the
            // range.
            ("2'ad", "'ad"),
            ("2 'ad", "'ad"),
            ("\\xd", "\\xd"),
            ("2\\/", ""),
            ("/unclosed", ""),
            ("'", ""),
            // A mark's name can be any character.
            ("'é,.d", "d"),
            ("g/x/d", "g/x/d"),
        ] {
            assert_eq!(skip_range(text), rest, "{text}");
        }
    }
}
