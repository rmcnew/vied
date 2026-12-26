//! Compiling validated patterns (design §7.4): `multi_line(true)`, `crlf(false)`, a backtrack
//! limit, and case sensitivity from 'ignorecase' and 'smartcase'; compiled patterns are cached
//! by text and case rule.

use std::collections::VecDeque;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use fancy_regex::{Captures, Regex, RegexBuilder, RegexInput};

use super::validate::{PatternInfo, validate};

/// The most backtracking steps one search may take before it fails with an error rather than
/// hang (AGENTS.md §10.1).
pub const BACKTRACK_LIMIT: usize = 1_000_000;

/// How many compiled patterns [`PatternCache`] keeps.
pub const PATTERN_CACHE_SIZE: usize = 16;

/// An error from fancy-regex, compared by its message.
#[derive(Debug, Clone)]
pub struct RegexError(fancy_regex::Error);

impl RegexError {
    /// Returns `true` if a search stopped because it reached [`BACKTRACK_LIMIT`].
    #[must_use]
    pub fn is_backtrack_limit(&self) -> bool {
        matches!(
            self.0,
            fancy_regex::Error::RuntimeError(fancy_regex::RuntimeError::BacktrackLimitExceeded)
        )
    }
}

impl fmt::Display for RegexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // fancy-regex capitalizes its messages; guru's messages are lowercase.
        let message = self.0.to_string();
        let mut chars = message.chars();
        if let Some(first) = chars.next() {
            write!(f, "{}{}", first.to_lowercase(), chars.as_str())
        } else {
            Ok(())
        }
    }
}

impl std::error::Error for RegexError {}

impl PartialEq for RegexError {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_string() == other.0.to_string()
    }
}

impl Eq for RegexError {}

/// An error in a search pattern, or in a search with one.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PatternError {
    /// The pattern uses a construct outside the Perl-compatible subset (AGENTS.md §10.1).
    #[error("guru: {construct} (at position {position} in {pattern})")]
    Unsupported {
        /// The pattern.
        pattern: String,
        /// The byte offset of the construct in the pattern.
        position: usize,
        /// The construct.
        construct: super::validate::Construct,
    },
    /// fancy-regex could not compile the pattern.
    #[error("guru: invalid pattern {pattern}: {source}")]
    Invalid {
        /// The pattern.
        pattern: String,
        /// fancy-regex's error, which gives the position where it has one.
        #[source]
        source: RegexError,
    },
    /// A search failed, for example by reaching the backtrack limit.
    #[error("guru: search for {pattern} failed: {source}")]
    Failed {
        /// The pattern.
        pattern: String,
        /// fancy-regex's error.
        #[source]
        source: RegexError,
    },
}

/// How a pattern treats case (`:help 'ignorecase'`, `:help 'smartcase'`). `(?i)` and `(?-i)`
/// in a pattern override it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct CaseRule {
    /// 'ignorecase'.
    pub ignore_case: bool,
    /// 'smartcase': an uppercase letter in the pattern makes it case-sensitive.
    pub smart_case: bool,
}

impl CaseRule {
    /// Returns `true` if a pattern with `info` ignores case.
    #[must_use]
    pub fn ignores_case(self, info: PatternInfo) -> bool {
        self.ignore_case && !(self.smart_case && info.has_uppercase)
    }
}

/// A validated, compiled pattern.
#[derive(Debug, Clone)]
pub struct Pattern {
    text: String,
    regex: Regex,
    info: PatternInfo,
    rule: CaseRule,
}

/// Patterns are equal when they were compiled from the same text with the same case rule.
impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text && self.rule == other.rule
    }
}

impl Pattern {
    /// Validates and compiles `text`.
    ///
    /// # Errors
    ///
    /// Returns [`PatternError::Unsupported`] for a construct outside the subset and
    /// [`PatternError::Invalid`] if fancy-regex cannot compile the pattern.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::search::{CaseRule, Pattern};
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let rule = CaseRule { ignore_case: true, smart_case: true };
    /// let pattern = Pattern::new("^b.r$", rule)?;
    /// assert_eq!(pattern.find_at("foo\nBAR\n", 0)?, Some(4..7));
    /// let pattern = Pattern::new("Bar", rule)?;
    /// assert_eq!(pattern.find_at("bar\nBar", 0)?, Some(4..7));
    /// # Ok(())
    /// # }
    /// ```
    pub fn new(text: &str, rule: CaseRule) -> Result<Self, PatternError> {
        let info = validate(text)?;
        let regex = RegexBuilder::new(text)
            .multi_line(true)
            .crlf(false)
            .case_insensitive(rule.ignores_case(info))
            .oniguruma_mode(false)
            .backtrack_limit(BACKTRACK_LIMIT)
            .build()
            .map_err(|source| PatternError::Invalid {
                pattern: text.to_owned(),
                source: RegexError(source),
            })?;
        Ok(Self {
            text: text.to_owned(),
            regex,
            info,
            rule,
        })
    }

    /// Returns the pattern as typed.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Returns what validation found out about the pattern.
    #[must_use]
    pub fn info(&self) -> PatternInfo {
        self.info
    }

    /// Returns the case rule the pattern was compiled with.
    #[must_use]
    pub fn rule(&self) -> CaseRule {
        self.rule
    }

    /// Returns the compiled regular expression, for captures and replacements.
    #[must_use]
    pub fn regex(&self) -> &Regex {
        &self.regex
    }

    /// Returns the byte range of the first match in `text` that starts at or after `pos`.
    /// Text before `pos` is still seen by look-behind, `^`, and `\b`.
    ///
    /// # Errors
    ///
    /// Returns [`PatternError::Failed`] if the search reaches the backtrack limit.
    pub fn find_at(&self, text: &str, pos: usize) -> Result<Option<Range<usize>>, PatternError> {
        if pos > text.len() {
            return Ok(None);
        }
        match self.regex.find_from_pos(text, pos) {
            Ok(found) => Ok(found.map(|m| m.start()..m.end())),
            Err(source) => Err(self.failed(source)),
        }
    }

    /// Returns the byte range of the first match in `text` that starts at or after `pos` and
    /// ends at or before `end`. Unlike a search of a slice, anchors and look-around still see
    /// the text after `end`, so `$` does not match there unless a line ends there.
    ///
    /// # Errors
    ///
    /// Returns [`PatternError::Failed`] if the search reaches the backtrack limit.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use guru::core::search::{CaseRule, Pattern};
    ///
    /// let pattern = Pattern::new("b+$", CaseRule::default())?;
    /// assert_eq!(pattern.find_within("abbb\nb", 0, 4)?, Some(1..4));
    /// assert_eq!(pattern.find_within("abbb\nb", 0, 3)?, None);
    /// # Ok(())
    /// # }
    /// ```
    pub fn find_within(
        &self,
        text: &str,
        pos: usize,
        end: usize,
    ) -> Result<Option<Range<usize>>, PatternError> {
        let Some(input) = bounded_input(text, pos, end) else {
            return Ok(None);
        };
        match self.regex.find_input(input) {
            Ok(found) => Ok(found.map(|m| m.start()..m.end())),
            Err(source) => Err(self.failed(source)),
        }
    }

    /// Returns the groups of the first match that [`Pattern::find_within`] would find.
    ///
    /// # Errors
    ///
    /// Returns [`PatternError::Failed`] if the search reaches the backtrack limit.
    pub fn captures_within<'t>(
        &self,
        text: &'t str,
        pos: usize,
        end: usize,
    ) -> Result<Option<Captures<'t, str>>, PatternError> {
        let Some(input) = bounded_input(text, pos, end) else {
            return Ok(None);
        };
        self.regex
            .captures_input(input)
            .map_err(|source| self.failed(source))
    }

    fn failed(&self, source: fancy_regex::Error) -> PatternError {
        PatternError::Failed {
            pattern: self.text.clone(),
            source: RegexError(source),
        }
    }
}

/// A search of `text` from `pos` for a match that ends at or before `end` (clamped to the
/// text and to a character boundary), or `None` if `pos` is past that end.
fn bounded_input(text: &str, pos: usize, end: usize) -> Option<RegexInput<'_, str>> {
    let end = text.floor_char_boundary(end.min(text.len()));
    (pos <= end).then(|| RegexInput::new(text).from_pos(pos).range(0..end))
}

/// The most recently used compiled patterns, by text and case rule.
#[derive(Debug, Clone, Default)]
pub struct PatternCache {
    entries: VecDeque<Arc<Pattern>>,
}

impl PatternCache {
    /// Returns the compiled `text`, compiling it if it is not cached.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Pattern::new`].
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::search::{CaseRule, PatternCache};
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let mut cache = PatternCache::default();
    /// let first = cache.get("a+", CaseRule::default())?;
    /// let again = cache.get("a+", CaseRule::default())?;
    /// assert!(std::sync::Arc::ptr_eq(&first, &again));
    /// # Ok(())
    /// # }
    /// ```
    pub fn get(&mut self, text: &str, rule: CaseRule) -> Result<Arc<Pattern>, PatternError> {
        if let Some(index) = self
            .entries
            .iter()
            .position(|p| p.text == text && p.rule == rule)
            && let Some(pattern) = self.entries.remove(index)
        {
            self.entries.push_front(Arc::clone(&pattern));
            return Ok(pattern);
        }
        let pattern = Arc::new(Pattern::new(text, rule)?);
        self.entries.push_front(Arc::clone(&pattern));
        self.entries.truncate(PATTERN_CACHE_SIZE);
        Ok(pattern)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(text: &str) -> Pattern {
        Pattern::new(text, CaseRule::default()).expect("valid pattern")
    }

    /// Every match, as (start, end) pairs.
    fn find_all(p: &Pattern, text: &str) -> Vec<(usize, usize)> {
        let mut found = Vec::new();
        let mut pos = 0;
        while let Some(m) = p.find_at(text, pos).expect("search") {
            pos = if m.end > m.start { m.end } else { m.end + 1 };
            found.push((m.start, m.end));
        }
        found
    }

    // AGENTS.md §10.1: anchors on LF and CRLF files (whose CRs are removed on reading), with a
    // stray `\r`, empty lines, and a missing final newline. Buffer text has no line break after
    // its last line.

    #[test]
    fn line_anchors_match_at_every_line() {
        let text = "one\ntwo\n\nfour";
        assert_eq!(
            find_all(&pattern("^"), text),
            [(0, 0), (4, 4), (8, 8), (9, 9)]
        );
        assert_eq!(
            find_all(&pattern("$"), text),
            [(3, 3), (7, 7), (8, 8), (13, 13)]
        );
        assert_eq!(find_all(&pattern("^$"), text), [(8, 8)]);
    }

    #[test]
    fn a_stray_carriage_return_is_ordinary_text() {
        // A CRLF file reads as LF lines; a CR left in a line is text.
        let text = "a\r\nb";
        assert_eq!(find_all(&pattern(r"\r$"), text), [(1, 2)]);
        assert_eq!(find_all(&pattern("a.$"), text), [(0, 2)]);
        assert_eq!(find_all(&pattern("a$"), text), Vec::<(usize, usize)>::new());
    }

    #[test]
    fn text_anchors_refer_to_the_whole_text() {
        let text = "a\nb";
        assert_eq!(find_all(&pattern(r"\A."), text), [(0, 1)]);
        assert_eq!(find_all(&pattern(r".\z"), text), [(2, 3)]);
        assert_eq!(find_all(&pattern("(?-m)^."), text), [(0, 1)]);
        assert_eq!(find_all(&pattern("(?-m).$"), text), [(2, 3)]);
    }

    #[test]
    fn dot_does_not_match_a_line_break_unless_s_is_given() {
        assert_eq!(
            find_all(&pattern("a.b"), "a\nb"),
            Vec::<(usize, usize)>::new()
        );
        assert_eq!(find_all(&pattern("(?s)a.b"), "a\nb"), [(0, 3)]);
    }

    #[test]
    fn pathological_patterns_fail_instead_of_hanging() {
        let p = pattern(r"(a*)*\1b");
        let text = "a".repeat(64);
        match p.find_at(&text, 0) {
            Err(PatternError::Failed { source, .. }) => assert!(source.is_backtrack_limit()),
            other => panic!("expected the backtrack limit: {other:?}"),
        }
    }

    #[test]
    fn smartcase_makes_patterns_with_uppercase_case_sensitive() {
        let rule = CaseRule {
            ignore_case: true,
            smart_case: true,
        };
        let lower = Pattern::new("foo", rule).expect("valid");
        assert_eq!(lower.find_at("FOO", 0), Ok(Some(0..3)));
        let upper = Pattern::new("Foo", rule).expect("valid");
        assert_eq!(upper.find_at("FOO", 0), Ok(None));
        // Letters of escapes do not count.
        let escape = Pattern::new(r"\Sfoo", rule).expect("valid");
        assert_eq!(escape.find_at("xFOO", 0), Ok(Some(0..4)));
        // (?-i) overrides 'ignorecase'.
        let flagged = Pattern::new("(?-i)foo", rule).expect("valid");
        assert_eq!(flagged.find_at("FOO", 0), Ok(None));
        // Without 'smartcase', uppercase letters ignore case too.
        let plain = CaseRule {
            ignore_case: true,
            smart_case: false,
        };
        let upper = Pattern::new("Foo", plain).expect("valid");
        assert_eq!(upper.find_at("FOO", 0), Ok(Some(0..3)));
    }

    #[test]
    fn compile_errors_name_the_pattern_and_position() {
        let error = Pattern::new("(a", CaseRule::default()).err();
        let message = error.map(|e| e.to_string()).unwrap_or_default();
        assert!(
            message.starts_with("guru: invalid pattern (a: "),
            "{message}"
        );
        assert!(message.contains("position"), "{message}");
    }

    #[test]
    fn the_cache_keeps_the_most_recent_patterns() {
        let mut cache = PatternCache::default();
        let first = cache.get("x0", CaseRule::default()).expect("valid");
        for i in 1..PATTERN_CACHE_SIZE {
            cache
                .get(&format!("x{i}"), CaseRule::default())
                .expect("valid");
        }
        let again = cache.get("x0", CaseRule::default()).expect("valid");
        assert!(Arc::ptr_eq(&first, &again));
        let ignoring = CaseRule {
            ignore_case: true,
            smart_case: false,
        };
        let other = cache.get("x0", ignoring).expect("valid");
        assert!(!Arc::ptr_eq(&first, &other));
        assert!(cache.get("(?P<n>x)", ignoring).is_err());
    }
}
