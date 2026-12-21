//! `:sort` (Vim's `ex_sort()`, `:help :sort`): its arguments and the order it gives lines.
//!
//! Each line gets a key: the whole line, or with a pattern the text after its first match
//! (with `r`, the match itself), or nothing when the pattern does not match. Keys are compared
//! as text (bytes, or with `i` ignoring ASCII case, as Vim's `STRICMP` does), or as the first
//! number in them. The sort is stable, and `!` reverses the whole result, so lines with equal
//! keys come out in reverse order too, as in Vim.

use std::cmp::Ordering;

use crate::core::search::{Pattern, PatternError, find_delimiter};

use super::ExError;

/// How `:sort` compares keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortKey {
    /// As text.
    #[default]
    Text,
    /// On the first integer in the key, in this radix (`n`, `x`, `o`, `b`).
    Number(Radix),
    /// On the floating-point number in the key (`f`).
    Float,
}

/// The radix of the numbers `:sort` compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Radix {
    /// `n`: decimal.
    Decimal,
    /// `x`: hexadecimal, with an optional `0x`.
    Hex,
    /// `o`: octal, with an optional `0o`.
    Octal,
    /// `b`: binary, with an optional `0b`.
    Binary,
}

/// The arguments of `:sort`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SortArgs {
    /// `i`: ignore case.
    pub ignore_case: bool,
    /// What keys are compared as.
    pub key: SortKey,
    /// `u`: keep only the first of a run of equal lines.
    pub unique: bool,
    /// `r`: the key is what the pattern matches, not what follows it.
    pub use_match: bool,
    /// The pattern; empty means the last search pattern.
    pub pattern: Option<String>,
}

/// Parses the arguments of `:sort`: letters, blanks, and one delimited pattern.
///
/// # Errors
///
/// Returns E474 for more than one of `n f x o b`, E475 for an unknown letter or a second
/// pattern, and E654 for a pattern without its closing delimiter.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::ex::sort::{SortKey, Radix, parse_sort};
///
/// let args = parse_sort("n u /x=/ r")?;
/// assert_eq!(args.key, SortKey::Number(Radix::Decimal));
/// assert!(args.unique && args.use_match);
/// assert_eq!(args.pattern.as_deref(), Some("x="));
/// # Ok(())
/// # }
/// ```
pub fn parse_sort(args: &str) -> Result<SortArgs, ExError> {
    let mut parsed = SortArgs::default();
    let mut formats = 0;
    let mut rest = args;
    while let Some(c) = rest.chars().next() {
        let after = rest.get(c.len_utf8()..).unwrap_or("");
        match c {
            ' ' | '\t' => {}
            '"' => break,
            'i' => parsed.ignore_case = true,
            // vied has no collation locale other than "C", where strcoll() is strcmp().
            'l' => {}
            'r' => parsed.use_match = true,
            'u' => parsed.unique = true,
            'n' | 'f' | 'x' | 'o' | 'b' => {
                formats += 1;
                parsed.key = match c {
                    'n' => SortKey::Number(Radix::Decimal),
                    'x' => SortKey::Number(Radix::Hex),
                    'o' => SortKey::Number(Radix::Octal),
                    'b' => SortKey::Number(Radix::Binary),
                    _ => SortKey::Float,
                };
            }
            c if !c.is_ascii_alphabetic() && parsed.pattern.is_none() => {
                let Some(end) = find_delimiter(after, c) else {
                    return Err(ExError::MissingDelimiter {
                        pattern: after.to_owned(),
                    });
                };
                parsed.pattern = Some(after.get(..end).unwrap_or("").to_owned());
                rest = after.get(end + c.len_utf8()..).unwrap_or("");
                continue;
            }
            _ => {
                return Err(ExError::InvalidArgumentValue {
                    arg: rest.to_owned(),
                });
            }
        }
        rest = after;
    }
    if formats > 1 {
        return Err(ExError::InvalidArgument);
    }
    Ok(parsed)
}

/// A line's key, worked out once.
#[derive(Debug, Clone, PartialEq)]
enum Key<'a> {
    Text(&'a str),
    /// `None` for a line without a number, which sorts before every number.
    Number(Option<i64>),
    Float(f64),
}

/// Returns the order of `lines` after `:sort`: indices into `lines`, without the lines that
/// `u` drops. `pattern` is the compiled pattern of `args`, if it has one; `reverse` is `!`.
///
/// # Errors
///
/// Returns [`PatternError::Failed`] if matching a line reaches the backtrack limit.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::ex::sort::{parse_sort, sort_order};
///
/// let lines = ["b2", "a10", "c1"];
/// assert_eq!(sort_order(&lines, &parse_sort("")?, None, false)?, [1, 0, 2]);
/// assert_eq!(sort_order(&lines, &parse_sort("n")?, None, true)?, [1, 0, 2]);
/// # Ok(())
/// # }
/// ```
pub fn sort_order<S: AsRef<str>>(
    lines: &[S],
    args: &SortArgs,
    pattern: Option<&Pattern>,
    reverse: bool,
) -> Result<Vec<usize>, PatternError> {
    let mut keys = Vec::with_capacity(lines.len());
    for line in lines {
        let line = line.as_ref();
        let (start, end) = match pattern {
            Some(pattern) => match pattern.find_at(line, 0)? {
                Some(found) if args.use_match => (found.start, found.end),
                Some(found) => (found.end, line.len()),
                None => (0, 0),
            },
            None => (0, line.len()),
        };
        let text = line.get(start..end).unwrap_or("");
        keys.push(match args.key {
            SortKey::Text => Key::Text(text),
            SortKey::Number(radix) => Key::Number(number_in(text, radix)),
            SortKey::Float => Key::Float(float_in(text)),
        });
    }
    let mut order: Vec<usize> = (0..lines.len()).collect();
    // A stable sort keeps lines with equal keys in their order, as Vim's tie-break does.
    order.sort_by(|&a, &b| match (keys.get(a), keys.get(b)) {
        (Some(x), Some(y)) => compare(x, y, args.ignore_case),
        _ => Ordering::Equal,
    });
    if reverse {
        order.reverse();
    }
    if args.unique {
        let line = |i: usize| lines.get(i).map_or("", AsRef::as_ref);
        let mut kept: Vec<usize> = Vec::with_capacity(order.len());
        for i in order {
            let same = kept
                .last()
                .is_some_and(|&prev| compare_text(line(prev), line(i), args.ignore_case).is_eq());
            if !same {
                kept.push(i);
            }
        }
        order = kept;
    }
    Ok(order)
}

fn compare(a: &Key<'_>, b: &Key<'_>, ignore_case: bool) -> Ordering {
    match (a, b) {
        (Key::Text(a), Key::Text(b)) => compare_text(a, b, ignore_case),
        (Key::Number(a), Key::Number(b)) => a.cmp(b),
        (Key::Float(a), Key::Float(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
        _ => Ordering::Equal,
    }
}

/// Compares bytes, ignoring ASCII case with `ignore_case`, as Vim's `STRCMP` and `STRICMP`.
fn compare_text(a: &str, b: &str, ignore_case: bool) -> Ordering {
    if ignore_case {
        a.bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
    } else {
        a.cmp(b)
    }
}

/// The first number in `text`, as Vim's `ex_sort()` reads it with `skiptodigit()` and
/// `vim_str2nr()`: one `-` right before it counts (a `-` at the end alone is 0), a `0x` or
/// `0b` prefix is skipped, and an overflow saturates.
fn number_in(text: &str, radix: Radix) -> Option<i64> {
    let (base, prefix, starts): (u32, char, fn(char) -> bool) = match radix {
        Radix::Decimal => (10, '\0', |c| c.is_ascii_digit()),
        Radix::Hex => (16, 'x', |c| c.is_ascii_hexdigit()),
        Radix::Octal => (8, '\0', |c| c.is_ascii_digit()),
        Radix::Binary => (2, 'b', |c| c == '0' || c == '1'),
    };
    let mut start = text.find(starts).unwrap_or(text.len());
    if start > 0 && text.as_bytes().get(start - 1) == Some(&b'-') {
        start -= 1;
    }
    let mut digits = text.get(start..).filter(|d| !d.is_empty())?;
    let negative = digits.starts_with('-');
    digits = digits.trim_start_matches('-');
    if prefix != '\0' {
        let mut chars = digits.chars();
        if chars.next() == Some('0')
            && chars
                .next()
                .is_some_and(|c| c.eq_ignore_ascii_case(&prefix))
            && chars.next().is_some_and(|c| c.is_digit(base))
        {
            digits = digits.get(2..).unwrap_or("");
        }
    }
    let mut value: u64 = 0;
    for c in digits.chars() {
        let Some(d) = c.to_digit(base) else { break };
        value = value
            .checked_mul(u64::from(base))
            .and_then(|v| v.checked_add(u64::from(d)))
            .unwrap_or(u64::MAX);
    }
    let value = i64::try_from(value).unwrap_or(i64::MAX);
    Some(if negative {
        value.saturating_neg()
    } else {
        value
    })
}

/// The number at the start of `text`, as Vim reads it for `f`: blanks and one `+` are
/// skipped, an empty key sorts before every number, and text that is not a number counts as
/// zero (C's `strtod()`).
fn float_in(text: &str) -> f64 {
    let mut rest = text.trim_start_matches([' ', '\t']);
    if let Some(after) = rest.strip_prefix('+') {
        rest = after.trim_start_matches([' ', '\t']);
    }
    if rest.is_empty() {
        return f64::MIN;
    }
    strtod_prefix(rest)
}

/// The longest prefix of `text` that is a decimal floating-point number, an infinity, or a
/// NaN, parsed; 0 if there is none.
fn strtod_prefix(text: &str) -> f64 {
    let bytes = text.as_bytes();
    let mut i = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let lower = text.get(i..).unwrap_or("").to_ascii_lowercase();
    let negative = bytes.first() == Some(&b'-');
    if lower.starts_with("inf") {
        return if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if lower.starts_with("nan") {
        return f64::NAN;
    }
    let digits_from = |mut j: usize| {
        while bytes.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        j
    };
    let int_end = digits_from(i);
    let mut end = int_end;
    if bytes.get(end) == Some(&b'.') {
        end = digits_from(end + 1);
    }
    if end == i || (end == i + 1 && bytes.get(i) == Some(&b'.')) {
        return 0.0;
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let mut j = end + 1;
        if matches!(bytes.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        let exp_end = digits_from(j);
        if exp_end > j {
            end = exp_end;
        }
    }
    i = end;
    text.get(..i).and_then(|t| t.parse().ok()).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::search::CaseRule;

    fn sorted(lines: &[&str], args: &str, reverse: bool) -> Vec<String> {
        let args = parse_sort(args).expect("valid arguments");
        let pattern = args
            .pattern
            .as_deref()
            .map(|p| Pattern::new(p, CaseRule::default()).expect("valid pattern"));
        sort_order(lines, &args, pattern.as_ref(), reverse)
            .expect("no backtrack limit")
            .into_iter()
            .map(|i| lines[i].to_string())
            .collect()
    }

    // Each expectation below was checked against Vim 9.1.

    #[test]
    fn unique_compares_whole_lines_with_the_last_one_kept() {
        assert_eq!(
            sorted(&["1a", "1b", "2", "1a"], "n u", false),
            ["1a", "1b", "1a", "2"]
        );
        assert_eq!(sorted(&["b", "A", "a", "B", "a"], "i u", false), ["A", "b"]);
    }

    #[test]
    fn reverse_turns_the_whole_order_around() {
        assert_eq!(
            sorted(&["x3", "y", "-2", "z", "10", "y"], "n", true),
            ["10", "x3", "-2", "y", "z", "y"]
        );
    }

    #[test]
    fn numbers_in_every_radix() {
        assert_eq!(
            sorted(&["a2", "b1", "c", "d0x1F", "0x10", "-0x3"], "x", false),
            ["-0x3", "c", "0x10", "a2", "b1", "d0x1F"]
        );
        // Octal reads no `0o` prefix, and digits past 7 end a number.
        assert_eq!(
            sorted(&["x9", "0o7", "10", "8"], "o", false),
            ["x9", "0o7", "8", "10"]
        );
        assert_eq!(
            sorted(&["0b11", "x10", "2"], "b", false),
            ["2", "x10", "0b11"]
        );
        assert_eq!(
            number_in("99999999999999999999", Radix::Decimal),
            Some(i64::MAX)
        );
        // A `-` before the number counts; a `-` at the end alone is the number 0.
        assert_eq!(
            sorted(&["a-5", "b-x3", "c 3-", "-", "none"], "n", false),
            ["none", "a-5", "-", "b-x3", "c 3-"]
        );
    }

    #[test]
    fn floats_read_like_strtod() {
        assert_eq!(
            sorted(&["1.5e1", "abc", "-3", "+2.5", "", "inf"], "f", false),
            ["", "-3", "abc", "+2.5", "1.5e1", "inf"]
        );
        assert!((strtod_prefix("2.5e") - 2.5).abs() < f64::EPSILON);
        assert!((strtod_prefix(".5x") - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn patterns_choose_the_key() {
        let lines = ["k=b", "nokey", "k=a", "other"];
        assert_eq!(
            sorted(&lines, "/k=/", false),
            ["nokey", "other", "k=a", "k=b"]
        );
        assert_eq!(
            sorted(&lines, "/k=/", true),
            ["k=b", "k=a", "other", "nokey"]
        );
        let lines = ["abc3", "abd1", "abc2"];
        assert_eq!(
            sorted(&lines, r"/[a-z]{3}/ r", false),
            ["abc3", "abc2", "abd1"]
        );
    }

    #[test]
    fn argument_errors() {
        assert_eq!(parse_sort("n x"), Err(ExError::InvalidArgument));
        assert_eq!(
            parse_sort("n q"),
            Err(ExError::InvalidArgumentValue { arg: "q".into() })
        );
        assert!(matches!(
            parse_sort("/abc"),
            Err(ExError::MissingDelimiter { .. })
        ));
        assert_eq!(
            parse_sort("/a/ /b/"),
            Err(ExError::InvalidArgumentValue { arg: "/b/".into() })
        );
        assert_eq!(parse_sort("u \" comment").map(|a| a.unique), Ok(true));
    }
}
