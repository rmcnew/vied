//! The arguments of `:s`, `:&`, `:~`, and `:g` (Vim's `do_sub()` and `ex_global()`,
//! `:help :s`, `:help :g`).

use crate::core::search::find_delimiter;

use super::ExError;

/// Where the pattern of a substitution or of `:g` comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatternSource {
    /// Typed in the command; empty means the last pattern used, by a search or a
    /// substitution.
    Typed(String),
    /// `\/` or `\?`: the last search pattern.
    LastSearch,
    /// `\&`: the last substitute pattern.
    LastSubstitute,
}

/// The arguments of `:s`, `:&`, or `:~`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubstituteArgs {
    /// The pattern and the replacement; `None` repeats the last substitution.
    pub new: Option<(PatternSource, String)>,
    /// `&` came first among the flags: the flags of the last substitution are kept.
    pub keep_flags: bool,
    /// The flags after `&`, in order: `g c e i I n p # l r`.
    pub flags: String,
    /// The count after the flags: the substitution covers this many lines from the last
    /// line of the range.
    pub count: Option<usize>,
}

/// The flags of `:s`.
const FLAGS: &str = "gceiInp#lr";

/// Parses the arguments of `:s` (with `pattern`), or of `:&` and `:~` (without).
///
/// # Errors
///
/// Returns E146 for a letter as the delimiter, E10 for `\` followed by something other than
/// `/`, `?`, or `&`, E939 for a zero count, and E488 for anything after the count.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::ex::substitute::{PatternSource, parse_substitute};
///
/// let args = parse_substitute(r"#a\#b#c\#d#g 3", true)?;
/// let pattern = PatternSource::Typed(r"a\#b".to_string());
/// assert_eq!(args.new, Some((pattern, "c#d".to_string())));
/// assert_eq!((args.flags.as_str(), args.count), ("g", Some(3)));
/// assert!(parse_substitute("&", false)?.keep_flags);
/// # Ok(())
/// # }
/// ```
pub fn parse_substitute(args: &str, pattern: bool) -> Result<SubstituteArgs, ExError> {
    let mut parsed = SubstituteArgs::default();
    let mut rest = args;
    if pattern
        && let Some(first) = rest.chars().next()
        && !first.is_whitespace()
        && !"0123456789cegriIp|\"".contains(first)
    {
        if first.is_ascii_alphanumeric() {
            return Err(ExError::LetterDelimiter);
        }
        let (source, delimiter, after) = if first == '\\' {
            let mut chars = rest.chars();
            chars.next();
            let source = match chars.next() {
                Some('/' | '?') => PatternSource::LastSearch,
                Some('&') => PatternSource::LastSubstitute,
                _ => return Err(ExError::BackslashAddress),
            };
            let delimiter = rest.get(1..2).and_then(|d| d.chars().next()).unwrap_or('/');
            (source, delimiter, rest.get(2..).unwrap_or(""))
        } else {
            let body = rest.get(first.len_utf8()..).unwrap_or("");
            let (pattern, after) = match find_delimiter(body, first) {
                Some(end) => (
                    body.get(..end).unwrap_or(""),
                    body.get(end + first.len_utf8()..).unwrap_or(""),
                ),
                None => (body, ""),
            };
            (PatternSource::Typed(pattern.to_owned()), first, after)
        };
        let (replacement, after) = take_replacement(after, delimiter);
        parsed.new = Some((source, replacement));
        rest = after;
    }
    if let Some(after) = rest.strip_prefix('&') {
        parsed.keep_flags = true;
        rest = after;
    }
    let flags_end = rest
        .find(|c: char| !FLAGS.contains(c))
        .unwrap_or(rest.len());
    parsed.flags = rest.get(..flags_end).unwrap_or("").to_owned();
    rest = rest.get(flags_end..).unwrap_or("").trim_start();
    let digits = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if digits > 0 {
        let count = rest
            .get(..digits)
            .and_then(|d| d.parse::<usize>().ok())
            .unwrap_or(usize::MAX);
        if count == 0 {
            return Err(ExError::PositiveCountRequired);
        }
        parsed.count = Some(count);
        rest = rest.get(digits..).unwrap_or("").trim_start();
    }
    if !rest.is_empty() && !rest.starts_with('"') {
        return Err(ExError::TrailingCharacters {
            args: rest.to_owned(),
        });
    }
    Ok(parsed)
}

/// Takes the replacement up to the next `delimiter` not escaped with a backslash, as Perl
/// finds the end of a delimited string: a backslash before the delimiter is removed, and
/// every other backslash stays with the character after it, so that `\\` before the
/// delimiter is a pair and the delimiter ends the replacement. The replacement then reads
/// `\\` as one `\` (AGENTS.md §10.1).
fn take_replacement(text: &str, delimiter: char) -> (String, &str) {
    let mut replacement = String::new();
    let mut chars = text.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == delimiter {
            return (
                replacement,
                text.get(i + delimiter.len_utf8()..).unwrap_or(""),
            );
        }
        if c == '\\'
            && let Some((_, next)) = chars.next()
        {
            if next != delimiter {
                replacement.push('\\');
            }
            replacement.push(next);
            continue;
        }
        replacement.push(c);
    }
    (replacement, "")
}

/// The arguments of `:g` and `:v`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalArgs {
    /// The pattern.
    pub pattern: PatternSource,
    /// The command to run on each line; empty means `:p`.
    pub command: String,
}

/// Parses the arguments of `:g` and `:v`: a delimited pattern and a command.
///
/// # Errors
///
/// Returns E148 if the pattern is missing, E146 for a letter as the delimiter, and E10 for
/// `\` followed by something other than `/`, `?`, or `&`.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::ex::substitute::{PatternSource, parse_global};
///
/// let args = parse_global("/a[/]b/s/x/y/")?;
/// assert_eq!(args.pattern, PatternSource::Typed("a[/]b".to_string()));
/// assert_eq!(args.command, "s/x/y/");
/// # Ok(())
/// # }
/// ```
pub fn parse_global(args: &str) -> Result<GlobalArgs, ExError> {
    let mut chars = args.chars();
    let Some(first) = chars.next() else {
        return Err(ExError::GlobalPatternMissing);
    };
    if first == '\\' {
        let pattern = match chars.next() {
            Some('/' | '?') => PatternSource::LastSearch,
            Some('&') => PatternSource::LastSubstitute,
            _ => return Err(ExError::BackslashAddress),
        };
        return Ok(GlobalArgs {
            pattern,
            command: args.get(2..).unwrap_or("").to_owned(),
        });
    }
    if first.is_ascii_alphabetic() {
        return Err(ExError::LetterDelimiter);
    }
    let body = args.get(first.len_utf8()..).unwrap_or("");
    let (pattern, command) = match find_delimiter(body, first) {
        Some(end) => (
            body.get(..end).unwrap_or(""),
            body.get(end + first.len_utf8()..).unwrap_or(""),
        ),
        None => (body, ""),
    };
    Ok(GlobalArgs {
        pattern: PatternSource::Typed(pattern.to_owned()),
        command: command.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(pattern: &str, replacement: &str) -> Option<(PatternSource, String)> {
        Some((PatternSource::Typed(pattern.into()), replacement.into()))
    }

    #[test]
    fn pattern_replacement_flags_and_count() {
        let args = parse_substitute("/a/b/gc 2", true).expect("valid");
        assert_eq!(args.new, typed("a", "b"));
        assert_eq!(
            (args.flags.as_str(), args.count, args.keep_flags),
            ("gc", Some(2), false)
        );
        let args = parse_substitute("/a/b/&g", true).expect("valid");
        assert!(args.keep_flags);
        assert_eq!(args.flags, "g");
        // Without a final delimiter the replacement runs to the end, blanks included.
        assert_eq!(
            parse_substitute("/a/b ", true).expect("valid").new,
            typed("a", "b ")
        );
        assert_eq!(
            parse_substitute("/a", true).expect("valid").new,
            typed("a", "")
        );
        assert_eq!(
            parse_substitute("//x/", true).expect("valid").new,
            typed("", "x")
        );
    }

    #[test]
    fn delimiters_and_backslashes() {
        // A delimiter inside a class does not end the pattern.
        assert_eq!(
            parse_substitute("/[/]/x/", true).expect("valid").new,
            typed("[/]", "x")
        );
        // `\` before the delimiter is removed from the replacement; other backslashes stay.
        let args = parse_substitute(r"/a/x\/y\n\\/", true).expect("valid");
        assert_eq!(args.new, typed("a", r"x/y\n\\"));
        let args = parse_substitute("&a&b&", true).expect("valid");
        assert_eq!(args.new, typed("a", "b"));
        let args = parse_substitute(r"\/x/", true).expect("valid");
        assert_eq!(args.new, Some((PatternSource::LastSearch, "x".into())));
        let args = parse_substitute(r"\&x&g", true).expect("valid");
        assert_eq!(args.new, Some((PatternSource::LastSubstitute, "x".into())));
        assert_eq!(
            parse_substitute(r"\x", true),
            Err(ExError::BackslashAddress)
        );
    }

    #[test]
    fn repeat_forms_take_flags_and_a_count() {
        let args = parse_substitute("g", true).expect("valid");
        assert_eq!((args.new, args.flags.as_str()), (None, "g"));
        let args = parse_substitute("3", true).expect("valid");
        assert_eq!((args.new, args.count), (None, Some(3)));
        // `:&&` gives `:&` the argument `&`.
        let args = parse_substitute("&", false).expect("valid");
        assert!(args.keep_flags);
        assert!(args.flags.is_empty());
        assert_eq!(
            parse_substitute("", false).expect("valid"),
            SubstituteArgs::default()
        );
    }

    #[test]
    fn errors() {
        assert_eq!(
            parse_substitute("/a/b/ 0", true),
            Err(ExError::PositiveCountRequired)
        );
        assert_eq!(
            parse_substitute("/a/b/gx", true),
            Err(ExError::TrailingCharacters { args: "x".into() })
        );
        assert!(parse_substitute("/a/b/ \"comment", true).is_ok());
        assert_eq!(parse_global("xax"), Err(ExError::LetterDelimiter));
        assert_eq!(parse_global(""), Err(ExError::GlobalPatternMissing));
    }

    #[test]
    fn global_patterns_and_commands() {
        let args = parse_global("#a#d").expect("valid");
        assert_eq!(args.pattern, PatternSource::Typed("a".into()));
        assert_eq!(args.command, "d");
        let args = parse_global("/a").expect("valid");
        assert_eq!(
            (args.pattern, args.command.as_str()),
            (PatternSource::Typed("a".into()), "")
        );
        let args = parse_global(r"\&p").expect("valid");
        assert_eq!(
            (args.pattern, args.command.as_str()),
            (PatternSource::LastSubstitute, "p")
        );
        let args = parse_global("1a1d").expect("valid");
        assert_eq!(args.command, "d");
    }
}
