//! Replacement strings of `:s` (design §7.5, AGENTS.md §10.1).
//!
//! Replacements use the syntax of fancy-regex's default [`Expander`], the same as the `regex`
//! crate's: the user's text is passed to the expander as written, except that `\\` becomes
//! one `\`, as in Perl, so that a replacement can end with a backslash before the closing
//! delimiter (`:s#/#\\#g`). The delimited command has already taken the `\` out of an
//! escaped delimiter (`\/`), as Perl does. This table is the reference; AGENTS.md §10.1 and
//! the help page of `:s` (`:help :s`) reproduce it, and all three are kept in step.
//!
//! | Purpose | guru (fancy-regex) | Perl |
//! |---------|--------------------|------|
//! | Numbered group | `$1`, `${1}` | `$1`, `${1}` |
//! | Numbered group followed by a letter or `_` | `${1}x` only (`$1x` means a group named `1x`) | `${1}x` or `$1x` |
//! | Numbered group followed by a digit | `${1}0` only (`$10` means group `10`) | `${1}0` only (`$10` means group `10`) |
//! | Named group | `$name`, `${name}` | `$+{name}` |
//! | Whole match | `$0`, `${0}` | `$&` |
//! | Literal `$` | `$$` | `\$` |
//! | Literal `\` | `\\` | `\\` |
//! | The delimiter | `\` before it (`\/`) | `\` before it (`\/`) |
//! | Other backslash escapes (`\n`, `\t`) | none: `\` is copied literally | interpreted |
//! | Numbered reference (other than `$0`) when the pattern has named groups | error (use the name; `$0` is still allowed) | allowed |
//! | Reference to a nonexistent group | error | empty string |
//!
//! The expander itself expands a reference to a group that does not exist to nothing, and it
//! reads `\$1` as a literal `\` followed by group 1. [`Replacement::new`] therefore first
//! rejects Perl-style forms with a hint, and then runs `Expander::default().check`, so that a
//! typo never deletes text. A `\` and a `$` are written `\\$$`.

use fancy_regex::{Captures, CompileError, Expander};

use super::Pattern;

/// A replacement string that cannot be used with a pattern.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReplacementError {
    /// The replacement uses Perl syntax that the expander reads differently or not at all.
    #[error("guru: {construct} in the replacement {template} is Perl syntax; {hint}")]
    PerlSyntax {
        /// The replacement string.
        template: String,
        /// The Perl construct.
        construct: String,
        /// What to write instead.
        hint: &'static str,
    },
    /// A `$` is followed by neither a group nor another `$`.
    #[error(
        "guru: the replacement {template} has a $ without a group; write $1 or ${{name}} for a \
         group, or $$ for a literal $"
    )]
    LoneDollar {
        /// The replacement string.
        template: String,
    },
    /// The replacement refers to a group that the pattern does not have.
    #[error(
        "guru: the replacement {template} refers to group {group}, which the pattern does not have"
    )]
    UnknownGroup {
        /// The replacement string.
        template: String,
        /// The group's number or name.
        group: String,
    },
    /// `$1x` names a group `1x`; `${1}x` is group 1 followed by `x`.
    #[error(
        "guru: the replacement {template} refers to a group named {group}; write \
         ${{{number}}}{rest} for group {number} followed by {rest}"
    )]
    NumberedName {
        /// The replacement string.
        template: String,
        /// The name as written (`1x`).
        group: String,
        /// Its leading digits (`1`).
        number: String,
        /// The rest of it (`x`).
        rest: String,
    },
    /// The pattern names its groups, so they cannot be referred to by number.
    #[error(
        "guru: the replacement {template} refers to group {group} by number, but the pattern \
         names its groups; use the name"
    )]
    NamedGroupsOnly {
        /// The replacement string.
        template: String,
        /// The group number.
        group: usize,
    },
}

/// A replacement string checked against the pattern whose matches it replaces.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Replacement {
    /// The replacement string as written.
    written: String,
    /// What the expander is given: `written` with each `\\` made one `\`.
    template: String,
    /// The template refers to groups, so matches need their captures.
    has_references: bool,
}

impl Replacement {
    /// Checks `template` for use with `pattern`: Perl-style forms are rejected with a hint
    /// first, and then references to groups that the pattern does not have. `\\` stands for
    /// one `\`, as in Perl; any other `\` is copied as it is.
    ///
    /// # Errors
    ///
    /// Returns [`ReplacementError`] if the template uses Perl syntax (`$&`, `$+{name}`, `\$`,
    /// `` $` ``, `$'`, `$+`), has a `$` without a group, or refers to a group that `pattern`
    /// does not have, or by number to a group of a pattern whose groups are named.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use guru::core::search::{CaseRule, Pattern, Replacement};
    ///
    /// let pattern = Pattern::new(r"(\w+)@(\w+)", CaseRule::default())?;
    /// let replacement = Replacement::new("$2 at ${1}x", &pattern)?;
    /// let captures = pattern.captures_within("me@home", 0, 7)?.ok_or("a match")?;
    /// let mut out = String::new();
    /// replacement.expand(Some(&captures), &mut out);
    /// assert_eq!(out, "home at mex");
    /// assert!(Replacement::new("$3", &pattern).is_err());
    /// assert!(Replacement::new(r"\$1", &pattern).is_err());
    /// let backslash = Replacement::new(r"\\$1", &pattern)?;
    /// out.clear();
    /// backslash.expand(Some(&captures), &mut out);
    /// assert_eq!(out, r"\me");
    /// # Ok(())
    /// # }
    /// ```
    pub fn new(template: &str, pattern: &Pattern) -> Result<Self, ReplacementError> {
        perl_check(template)?;
        let expanded = unescape_backslashes(template);
        if let Err(error) = Expander::default().check(&expanded, pattern.regex()) {
            return Err(check_error(template, &error));
        }
        Ok(Self {
            written: template.to_owned(),
            has_references: expanded.contains('$'),
            template: expanded,
        })
    }

    /// Returns the replacement string as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.written
    }

    /// Returns `true` if expanding the replacement needs the groups of the match.
    #[must_use]
    pub fn needs_captures(&self) -> bool {
        self.has_references
    }

    /// Appends the expansion for a match with groups `captures` to `out`. Without captures,
    /// which a replacement that [does not need them](Replacement::needs_captures) is given,
    /// the template is copied as it is.
    pub fn expand(&self, captures: Option<&Captures<'_, str>>, out: &mut String) {
        match captures {
            Some(captures) if self.has_references => {
                Expander::default().append_expansion(out, &self.template, captures);
            }
            _ => out.push_str(&self.template),
        }
    }
}

/// Rejects Perl-style forms, and a `$` that the expander would read as nothing.
fn perl_check(template: &str) -> Result<(), ReplacementError> {
    let perl = |construct: &str, hint: &'static str| ReplacementError::PerlSyntax {
        template: template.to_owned(),
        construct: construct.to_owned(),
        hint,
    };
    let lone = || ReplacementError::LoneDollar {
        template: template.to_owned(),
    };
    let mut chars = template.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            // In Perl a backslash escapes the next character; `\\` is one pair, a `\`.
            '\\' => {
                if let Some((_, next)) = chars.next()
                    && next == '$'
                {
                    return Err(perl("\\$", "write $$ for a literal $"));
                }
            }
            '$' => {
                let rest = template.get(i + 1..).unwrap_or("");
                let mut after = rest.chars();
                match after.next() {
                    Some('$') => {
                        chars.next();
                    }
                    Some('&') => return Err(perl("$&", "write $0 for the whole match")),
                    Some('+') if after.next() == Some('{') => {
                        return Err(perl("$+{name}", "write ${name} for a named group"));
                    }
                    Some('+') => {
                        return Err(perl("$+", "refer to the group by its number or name"));
                    }
                    Some('`') => return Err(perl("$`", "the text before the match has no form")),
                    Some('\'') => return Err(perl("$'", "the text after the match has no form")),
                    Some('{') => {
                        let name = rest.get(1..).and_then(|r| r.split_once('}'));
                        match name {
                            Some((name, _)) if !name.is_empty() && name.chars().all(is_id) => {}
                            _ => return Err(lone()),
                        }
                    }
                    Some(c) if is_id(c) => {}
                    _ => return Err(lone()),
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// `template` with each `\\` made one `\`, as Perl reads it; any other `\` stays, for the
/// expander copies it literally. `\\\\` is two backslashes, and `\\$1` a backslash and group 1.
fn unescape_backslashes(template: &str) -> String {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '\\' {
            match chars.next() {
                Some('\\') | None => {}
                Some(next) => out.push(next),
            }
        }
    }
    out
}

/// The characters of a group name, as the expander reads them.
fn is_id(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Turns an error of `Expander::check` into a message that names the reference.
fn check_error(template: &str, error: &fancy_regex::Error) -> ReplacementError {
    let template = template.to_owned();
    match error {
        fancy_regex::Error::CompileError(compile) => match compile.as_ref() {
            CompileError::InvalidBackref(group) => ReplacementError::UnknownGroup {
                template,
                group: group.to_string(),
            },
            CompileError::NamedBackrefOnly => {
                let group = first_numbered_reference(&template).unwrap_or(1);
                ReplacementError::NamedGroupsOnly { template, group }
            }
            CompileError::InvalidGroupNameBackref(name) => {
                let digits = name.chars().take_while(char::is_ascii_digit).count();
                match (name.get(..digits), name.get(digits..)) {
                    (Some(number), Some(rest)) if digits > 0 && !rest.is_empty() => {
                        ReplacementError::NumberedName {
                            group: name.clone(),
                            number: number.to_owned(),
                            rest: rest.to_owned(),
                            template,
                        }
                    }
                    _ => ReplacementError::UnknownGroup {
                        template,
                        group: name.clone(),
                    },
                }
            }
            _ => ReplacementError::LoneDollar { template },
        },
        _ => ReplacementError::LoneDollar { template },
    }
}

/// The first reference by number other than `$0`, for the message about named groups.
fn first_numbered_reference(template: &str) -> Option<usize> {
    let mut rest = template;
    while let Some(i) = rest.find('$') {
        let after = rest.get(i + 1..).unwrap_or("");
        if let Some(tail) = after.strip_prefix('$') {
            rest = tail;
            continue;
        }
        let body = after.strip_prefix('{').unwrap_or(after);
        let digits: String = body.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = digits.parse::<usize>()
            && n > 0
        {
            return Some(n);
        }
        rest = after;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::search::CaseRule;

    fn pattern(text: &str) -> Pattern {
        Pattern::new(text, CaseRule::default()).expect("valid pattern")
    }

    /// Replaces the first match of `pat` in `text` with `template`.
    fn substitute(pat: &str, template: &str, text: &str) -> Result<String, ReplacementError> {
        let pattern = pattern(pat);
        let replacement = Replacement::new(template, &pattern)?;
        let captures = pattern
            .captures_within(text, 0, text.len())
            .expect("no backtrack limit")
            .expect("a match");
        let whole = captures.get(0).expect("group 0");
        let mut out = text.get(..whole.start()).unwrap_or("").to_owned();
        replacement.expand(Some(&captures), &mut out);
        out.push_str(text.get(whole.end()..).unwrap_or(""));
        Ok(out)
    }

    // One test per row of the table in the module documentation (AGENTS.md §10.1).

    #[test]
    fn numbered_groups_with_and_without_braces() {
        assert_eq!(substitute("(a)(b)", "$2$1", "ab"), Ok("ba".into()));
        assert_eq!(substitute("(a)(b)", "${2}${1}", "ab"), Ok("ba".into()));
    }

    #[test]
    fn a_group_followed_by_a_letter_needs_braces() {
        assert_eq!(substitute("(a)", "${1}x", "a"), Ok("ax".into()));
        assert_eq!(
            substitute("(a)", "$1x", "a"),
            Err(ReplacementError::NumberedName {
                template: "$1x".into(),
                group: "1x".into(),
                number: "1".into(),
                rest: "x".into(),
            })
        );
        assert_eq!(substitute("(a)", "${1}_", "a"), Ok("a_".into()));
    }

    #[test]
    fn a_group_followed_by_a_digit_needs_braces() {
        assert_eq!(substitute("(a)", "${1}0", "a"), Ok("a0".into()));
        assert_eq!(
            substitute("(a)", "$10", "a"),
            Err(ReplacementError::UnknownGroup {
                template: "$10".into(),
                group: "10".into(),
            })
        );
        let ten = "(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)";
        assert_eq!(substitute(ten, "$10", "abcdefghij"), Ok("j".into()));
    }

    #[test]
    fn named_groups_with_and_without_braces() {
        assert_eq!(substitute("(?<w>a)", "$w-${w}", "a"), Ok("a-a".into()));
        assert_eq!(
            substitute("(?<w>a)", "$+{w}", "a"),
            Err(ReplacementError::PerlSyntax {
                template: "$+{w}".into(),
                construct: "$+{name}".into(),
                hint: "write ${name} for a named group",
            })
        );
    }

    #[test]
    fn the_whole_match_is_group_zero() {
        assert_eq!(
            substitute("b+", "<$0|${0}>", "abbc"),
            Ok("a<bb|bb>c".into())
        );
        assert_eq!(
            substitute("b", "[$&]", "b"),
            Err(ReplacementError::PerlSyntax {
                template: "[$&]".into(),
                construct: "$&".into(),
                hint: "write $0 for the whole match",
            })
        );
    }

    #[test]
    fn a_literal_dollar_is_written_twice() {
        assert_eq!(substitute("x", "$$5", "x"), Ok("$5".into()));
        for template in ["\\$", "\\$1", "a\\$b"] {
            assert!(
                matches!(
                    substitute("(x)", template, "x"),
                    Err(ReplacementError::PerlSyntax {
                        hint: "write $$ for a literal $",
                        ..
                    })
                ),
                "{template}"
            );
        }
        // `\\` is one pair in Perl, so `\\$1` is a backslash and group 1, and `\\$$` a
        // backslash and a literal `$` (finding M-3). `\$$` is Perl's `\$` and another `$`.
        assert_eq!(substitute("(x)", r"\\$1", "x"), Ok(r"\x".into()));
        assert_eq!(substitute("x", r"\\$$", "x"), Ok(r"\$".into()));
        assert_eq!(substitute("(x)", r"\\$$$1", "x"), Ok(r"\$x".into()));
        for template in [r"\$$", r"\\\$$"] {
            assert!(
                matches!(
                    substitute("x", template, "x"),
                    Err(ReplacementError::PerlSyntax { .. })
                ),
                "{template}"
            );
        }
        assert!(substitute("x", r"\\$$$", "x").is_err(), "a lone $ after it");
    }

    #[test]
    fn two_backslashes_are_one_and_other_backslashes_are_copied_literally() {
        // Finding M-3: as in Perl, so that `:s#/#\\#g` puts one backslash before the flags.
        assert_eq!(substitute("x", r"\\", "x"), Ok(r"\".into()));
        assert_eq!(substitute("x", r"a\\\\b", "x"), Ok(r"a\\b".into()));
        assert_eq!(substitute("x", r"\\\", "x"), Ok(r"\\".into()));
        assert_eq!(substitute("x", r"a\tb\n\", "x"), Ok(r"a\tb\n\".into()));
        assert_eq!(substitute("x", r"a\tb\n\\", "x"), Ok(r"a\tb\n\".into()));
        // Without groups the template is copied, `\\` made one `\` all the same.
        let pattern = pattern("x");
        let replacement = Replacement::new(r"a\\b", &pattern).expect("valid");
        assert!(!replacement.needs_captures());
        assert_eq!(replacement.as_str(), r"a\\b");
        let mut out = String::new();
        replacement.expand(None, &mut out);
        assert_eq!(out, r"a\b");
    }

    #[test]
    fn numbered_references_are_errors_when_groups_are_named() {
        assert_eq!(
            substitute("(?<w>a)(?<v>b)", "$2", "ab"),
            Err(ReplacementError::NamedGroupsOnly {
                template: "$2".into(),
                group: 2,
            })
        );
        assert_eq!(substitute("(?<w>a)", "$0$0", "a"), Ok("aa".into()));
    }

    #[test]
    fn references_to_missing_groups_are_errors() {
        assert_eq!(
            substitute("(a)", "$2", "a"),
            Err(ReplacementError::UnknownGroup {
                template: "$2".into(),
                group: "2".into(),
            })
        );
        assert_eq!(
            substitute("(a)", "${name}", "a"),
            Err(ReplacementError::UnknownGroup {
                template: "${name}".into(),
                group: "name".into(),
            })
        );
    }

    #[test]
    fn a_dollar_without_a_group_is_an_error() {
        for template in ["$", "a$", "$ x", "${", "${}", "${a b}", "$-"] {
            assert_eq!(
                substitute("x", template, "x"),
                Err(ReplacementError::LoneDollar {
                    template: template.into(),
                }),
                "{template}"
            );
        }
        for (template, construct) in [("$`", "$`"), ("$'", "$'"), ("$+", "$+")] {
            assert!(
                matches!(
                    substitute("(x)", template, "x"),
                    Err(ReplacementError::PerlSyntax { construct: c, .. }) if c == construct
                ),
                "{template}"
            );
        }
    }

    #[test]
    fn messages_name_the_replacement_and_the_fix() {
        let error = substitute("(a)", "$1x", "a").expect_err("a named group 1x");
        assert_eq!(
            error.to_string(),
            "guru: the replacement $1x refers to a group named 1x; write ${1}x for group 1 \
             followed by x"
        );
        let error = substitute("a", "\\$", "a").expect_err("Perl syntax");
        assert_eq!(
            error.to_string(),
            "guru: \\$ in the replacement \\$ is Perl syntax; write $$ for a literal $"
        );
    }
}
