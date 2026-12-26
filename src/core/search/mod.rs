//! Search patterns and searching (design §7.4, AGENTS.md §10.1).
//!
//! Patterns use the Perl-compatible subset of fancy-regex: [`validate`] rejects every other
//! construct, [`Pattern`] compiles a validated pattern with `multi_line(true)`, `crlf(false)`,
//! and a backtrack limit, and [`search`] finds matches the way Vim's searches do. The module
//! also finds where a pattern ends inside a command (`/pat/e`, `:s/pat/rep/`), so that a
//! delimiter inside a character class or after a backslash does not end it, parses search
//! offsets, and keeps the contiguous copies of buffer texts that searches run over.

mod cache;
mod find;
mod job;
mod offset;
mod pattern;
mod replace;
mod substitute;
mod validate;

pub use cache::{DEFAULT_CACHE_LIMIT, DEFAULT_LOOKAHEAD, SearchTexts};
pub use find::{
    Found, LineMatches, Search, count_matches, next_matching_line, previous_matching_line, search,
};
pub use job::{SearchJob, SearchJobKind, SearchOutcome, run_job};
pub use offset::{SearchOffset, SearchSpec, parse_search};
pub use pattern::{
    BACKTRACK_LIMIT, CaseRule, PATTERN_CACHE_SIZE, Pattern, PatternCache, PatternError, RegexError,
};
pub use replace::{Replacement, ReplacementError};
pub use substitute::{
    Haystack, ScanMemo, SubstitutePlan, SubstituteScope, Substitution, matching_lines,
    plan_substitution,
};
pub use validate::{Construct, PatternInfo, validate};

/// Returns the byte offset of the first `delimiter` in `text` that ends a pattern: one that is
/// not escaped with a backslash and not inside a character class (`[...]`, with Perl's rules:
/// a `]` right after `[` or `[^` is literal, and `[:alpha:]` names a POSIX class).
///
/// # Examples
///
/// ```
/// use guru::core::search::find_delimiter;
///
/// assert_eq!(find_delimiter("ab/c", '/'), Some(2));
/// assert_eq!(find_delimiter(r"a\/b/c", '/'), Some(4));
/// assert_eq!(find_delimiter("[/]/", '/'), Some(3));
/// assert_eq!(find_delimiter("[]/]x/", '/'), Some(5));
/// assert_eq!(find_delimiter("abc", '/'), None);
/// ```
#[must_use]
pub fn find_delimiter(text: &str, delimiter: char) -> Option<usize> {
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '[' => {
                let end = class_end(text, i)?;
                while chars.peek().is_some_and(|&(j, _)| j < end) {
                    chars.next();
                }
            }
            c if c == delimiter => return Some(i),
            _ => {}
        }
    }
    None
}

/// Returns the byte offset just past the `]` that closes the class starting at `start` (a `[`),
/// or `None` if the class is not closed.
pub(crate) fn class_end(text: &str, start: usize) -> Option<usize> {
    let body = text.get(start + 1..)?;
    let mut i = 0;
    if body.starts_with('^') {
        i += 1;
    }
    // A `]` first in the class is literal.
    if body.get(i..)?.starts_with(']') {
        i += 1;
    }
    while let Some(c) = body.get(i..)?.chars().next() {
        match c {
            '\\' => {
                i += 1;
                let next = body.get(i..)?.chars().next()?;
                i += next.len_utf8();
            }
            '[' => {
                if let Some(len) = posix_class_len(body.get(i..)?) {
                    i += len;
                } else {
                    i += 1;
                }
            }
            ']' => return Some(start + 1 + i + 1),
            c => i += c.len_utf8(),
        }
    }
    None
}

/// Returns the length of a POSIX class (`[:alpha:]`, `[:^digit:]`) at the start of `text`.
pub(crate) fn posix_class_len(text: &str) -> Option<usize> {
    let rest = text.strip_prefix("[:")?;
    let end = rest.find(":]")?;
    let name = rest.get(..end)?;
    let name = name.strip_prefix('^').unwrap_or(name);
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase()) {
        Some(2 + end + 2)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delimiters_in_classes_and_escapes_are_skipped() {
        assert_eq!(find_delimiter("[[:alpha:]/]/", '/'), Some(12));
        assert_eq!(find_delimiter("[^]/]/", '/'), Some(5));
        assert_eq!(find_delimiter(r"[\]/]/", '/'), Some(5));
        assert_eq!(find_delimiter("a?b", '?'), Some(1));
        assert_eq!(find_delimiter(r"a\?b?", '?'), Some(4));
        // An unclosed class runs to the end of the text.
        assert_eq!(find_delimiter("[/", '/'), None);
        assert_eq!(find_delimiter("é/", '/'), Some(2));
    }
}
