//! Search commands as typed after `/` and `?`: a pattern, an offset, and more searches after
//! `;` (`:help search-offset`, `:help //;`).

use std::fmt;

use super::find_delimiter;

/// Where the cursor goes relative to a match (`:help search-offset`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchOffset {
    /// `s[+num]`, `b[+num]`, or no offset: characters from the start of the match. The motion
    /// is exclusive.
    Start(i64),
    /// `e[+num]`: characters from the last character of the match. The motion is inclusive.
    End(i64),
    /// `[num]`, `+[num]`, `-[num]`: lines from the match, in column 1. The motion is linewise.
    Lines(i64),
}

impl Default for SearchOffset {
    fn default() -> Self {
        SearchOffset::Start(0)
    }
}

impl fmt::Display for SearchOffset {
    /// Writes the offset as typed after the pattern's delimiter, empty for no offset.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            SearchOffset::Start(0) => Ok(()),
            SearchOffset::Start(n) => write!(f, "s{n:+}"),
            SearchOffset::End(0) => f.write_str("e"),
            SearchOffset::End(n) => write!(f, "e{n:+}"),
            SearchOffset::Lines(n) => write!(f, "{n:+}"),
        }
    }
}

/// One search of a search command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchSpec {
    /// `/`: forward; `?`: backward.
    pub forward: bool,
    /// The pattern; `None` when it is empty, which stands for the last search pattern.
    pub pattern: Option<String>,
    /// The offset; `None` when nothing was typed at all (`/<CR>`), so that the last offset is
    /// used again. A pattern without an offset clears it, as in Vim's `do_search()`.
    pub offset: Option<SearchOffset>,
}

/// Parses what was typed after `/` (`forward`) or `?`: `pattern`, `pattern/offset`, and further
/// searches after `;`.
///
/// # Examples
///
/// ```
/// use guru::core::search::{SearchOffset, parse_search};
///
/// let specs = parse_search("foo/e+1;?bar", true);
/// assert_eq!(specs.len(), 2);
/// assert_eq!(specs[0].pattern.as_deref(), Some("foo"));
/// assert_eq!(specs[0].offset, Some(SearchOffset::End(1)));
/// assert!(!specs[1].forward);
/// assert_eq!(specs[1].offset, Some(SearchOffset::Start(0)));
/// ```
#[must_use]
pub fn parse_search(input: &str, forward: bool) -> Vec<SearchSpec> {
    let mut specs = Vec::new();
    let mut rest = input;
    let mut forward = forward;
    loop {
        let delimiter = if forward { '/' } else { '?' };
        let (pattern, after) = match find_delimiter(rest, delimiter) {
            Some(end) => (
                rest.get(..end).unwrap_or(""),
                Some(rest.get(end + 1..).unwrap_or("")),
            ),
            None => (rest, None),
        };
        let pattern = (!pattern.is_empty()).then(|| pattern.to_owned());
        let Some(after) = after else {
            let offset = pattern.is_some().then(SearchOffset::default);
            specs.push(SearchSpec {
                forward,
                pattern,
                offset,
            });
            return specs;
        };
        let (offset, after) = parse_offset(after);
        specs.push(SearchSpec {
            forward,
            pattern,
            offset: Some(offset),
        });
        // `;` followed by `/` or `?` starts another search; anything else ends the command.
        match after.strip_prefix(';') {
            Some(next) if next.starts_with('/') || next.starts_with('?') => {
                forward = next.starts_with('/');
                rest = next.get(1..).unwrap_or("");
            }
            _ => return specs,
        }
    }
}

/// Parses an offset at the start of `text`, as Vim's `do_search()` does, and returns it with
/// the rest of the text.
fn parse_offset(text: &str) -> (SearchOffset, &str) {
    let mut rest = text;
    let kind = match rest.chars().next() {
        Some('e') => {
            rest = rest.get(1..).unwrap_or("");
            OffsetKind::End
        }
        Some('s' | 'b') => {
            rest = rest.get(1..).unwrap_or("");
            OffsetKind::Start
        }
        Some('+' | '-' | '0'..='9') => OffsetKind::Lines,
        _ => OffsetKind::Start,
    };
    let (amount, rest) = parse_amount(rest);
    let offset = match kind {
        OffsetKind::Start => SearchOffset::Start(amount.unwrap_or(0)),
        OffsetKind::End => SearchOffset::End(amount.unwrap_or(0)),
        OffsetKind::Lines => SearchOffset::Lines(amount.unwrap_or(0)),
    };
    (offset, rest)
}

#[derive(Debug, Clone, Copy)]
enum OffsetKind {
    Start,
    End,
    Lines,
}

/// Parses `[+-]digits`, a lone `+` (1), or a lone `-` (-1).
fn parse_amount(text: &str) -> (Option<i64>, &str) {
    let (sign, digits_from) = match text.chars().next() {
        Some('+') => (1, 1),
        Some('-') => (-1, 1),
        Some('0'..='9') => (1, 0),
        _ => return (None, text),
    };
    let digits = text.get(digits_from..).unwrap_or("");
    let len = digits.bytes().take_while(u8::is_ascii_digit).count();
    let rest = digits.get(len..).unwrap_or("");
    if len == 0 {
        return (Some(sign), rest);
    }
    // Vim saturates very large offsets; so does guru.
    let value = digits
        .get(..len)
        .and_then(|d| d.parse::<i64>().ok())
        .unwrap_or(i64::MAX);
    (Some(sign * value), rest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// Parsing a search never panics.
        #[test]
        fn parsing_never_panics(input in "([/?;\\\\esb+0-9a-z-]|\\PC){0,24}") {
            let _ = parse_search(&input, true);
            let _ = parse_search(&input, false);
        }
    }

    fn one(input: &str) -> SearchSpec {
        let mut specs = parse_search(input, true);
        assert_eq!(specs.len(), 1, "{input:?}");
        specs.remove(0)
    }

    #[test]
    fn offsets_parse_as_vim_reads_them() {
        assert_eq!(one("a").offset, Some(SearchOffset::Start(0)));
        assert_eq!(one("a/").offset, Some(SearchOffset::Start(0)));
        assert_eq!(one("a/e").offset, Some(SearchOffset::End(0)));
        assert_eq!(one("a/e-").offset, Some(SearchOffset::End(-1)));
        assert_eq!(one("a/e+2").offset, Some(SearchOffset::End(2)));
        assert_eq!(one("a/s-1").offset, Some(SearchOffset::Start(-1)));
        assert_eq!(one("a/b+3").offset, Some(SearchOffset::Start(3)));
        assert_eq!(one("a/+").offset, Some(SearchOffset::Lines(1)));
        assert_eq!(one("a/-").offset, Some(SearchOffset::Lines(-1)));
        assert_eq!(one("a/3").offset, Some(SearchOffset::Lines(3)));
        assert_eq!(one("a/-2").offset, Some(SearchOffset::Lines(-2)));
    }

    #[test]
    fn empty_patterns_and_offsets_stand_for_the_last_ones() {
        assert_eq!(one("").pattern, None);
        assert_eq!(one("").offset, None);
        assert_eq!(one("/e").pattern, None);
        assert_eq!(one("/e").offset, Some(SearchOffset::End(0)));
        // `//` clears the offset.
        assert_eq!(one("/").offset, Some(SearchOffset::Start(0)));
    }

    #[test]
    fn delimiters_in_classes_and_escapes_do_not_end_the_pattern() {
        assert_eq!(one(r"a\/b/e").pattern.as_deref(), Some(r"a\/b"));
        assert_eq!(one("[/]x/e").pattern.as_deref(), Some("[/]x"));
        let back = parse_search(r"a\?b?e", false);
        assert_eq!(back[0].pattern.as_deref(), Some(r"a\?b"));
        assert_eq!(back[0].offset, Some(SearchOffset::End(0)));
    }

    #[test]
    fn searches_chain_after_a_semicolon() {
        let specs = parse_search("a/;/b/e;?c", true);
        assert_eq!(specs.len(), 3);
        assert_eq!(specs[1].pattern.as_deref(), Some("b"));
        assert_eq!(specs[1].offset, Some(SearchOffset::End(0)));
        assert!(!specs[2].forward);
        // Anything else after an offset ends the command.
        assert_eq!(parse_search("a/e;x", true).len(), 1);
    }

    #[test]
    fn offsets_display_as_typed() {
        assert_eq!(SearchOffset::Start(0).to_string(), "");
        assert_eq!(SearchOffset::End(0).to_string(), "e");
        assert_eq!(SearchOffset::End(-1).to_string(), "e-1");
        assert_eq!(SearchOffset::Start(2).to_string(), "s+2");
        assert_eq!(SearchOffset::Lines(1).to_string(), "+1");
    }
}
