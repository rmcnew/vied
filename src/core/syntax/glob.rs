//! Shell-style glob patterns for file-type detection (design §9.1).
//!
//! `*` matches any run of characters, `/` included, as in Vim's file patterns
//! (`:help file-pattern`); `?` matches one character except `/`, and `[...]` one character of
//! a set (`[a-z]`, `[!0-9]` or `[^0-9]` for the complement); `\` makes the next character
//! literal. A pattern without a `/` is matched against a file's name, one with a `/` against
//! the end of its path, as Vim's `:autocmd` patterns are.

/// Returns `true` if `pattern` matches the file `path` (its name, if the pattern has no `/`).
///
/// # Examples
///
/// ```
/// use guru::core::syntax::glob_matches;
///
/// assert!(glob_matches("Dockerfile.*", "/src/app/Dockerfile.dev"));
/// assert!(glob_matches("*/.git/config", "/home/me/project/.git/config"));
/// assert!(!glob_matches("*.rs", "/src/main.rs.orig"));
/// ```
#[must_use]
pub fn glob_matches(pattern: &str, path: &str) -> bool {
    // Characters, not bytes: `?` and `[...]` take one character of the name, however many
    // bytes it has in UTF-8. File-type detection runs once per file, so the copies are cheap.
    let pattern: Vec<char> = pattern.chars().collect();
    if pattern.contains(&'/') {
        let text: Vec<char> = path.chars().collect();
        // A relative pattern matches the end of the path at a component boundary.
        if matches!(pattern.first(), Some('/' | '*')) {
            return matches(&pattern, &text);
        }
        return std::iter::once(0)
            .chain(
                text.iter()
                    .enumerate()
                    .filter(|&(_, &c)| c == '/')
                    .map(|(i, _)| i + 1),
            )
            .any(|start| {
                text.get(start..)
                    .is_some_and(|rest| matches(&pattern, rest))
            });
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let text: Vec<char> = name.chars().collect();
    matches(&pattern, &text)
}

/// Matches a whole text against a pattern, backtracking to the last star tried.
fn matches(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    // Where to resume after a failed match: the pattern after the last star, and the text
    // after what that star took.
    let mut resume: Option<(usize, usize)> = None;
    while let Some(&c) = text.get(t) {
        match pattern.get(p).copied() {
            Some('*') => {
                while pattern.get(p) == Some(&'*') {
                    p += 1;
                }
                resume = Some((p, t));
                continue;
            }
            Some('?') if c != '/' => {
                p += 1;
                t += 1;
                continue;
            }
            Some('[') => {
                if let Some((found, next)) = class(pattern, p, c)
                    && found
                    && c != '/'
                {
                    p = next;
                    t += 1;
                    continue;
                }
            }
            Some('\\') if pattern.get(p + 1) == Some(&c) => {
                p += 2;
                t += 1;
                continue;
            }
            Some(literal) if literal == c && literal != '\\' => {
                p += 1;
                t += 1;
                continue;
            }
            _ => {}
        }
        // A mismatch: let the last star take one more character.
        match resume {
            Some((rp, rt)) => {
                resume = Some((rp, rt + 1));
                p = rp;
                t = rt + 1;
            }
            None => return false,
        }
    }
    while pattern.get(p) == Some(&'*') {
        p += 1;
    }
    p == pattern.len()
}

/// Tests `c` against the character class that starts at `pattern[start]` (a `[`). Returns
/// whether it matched and where the pattern continues, or `None` for an unclosed class,
/// which then matches nothing. A `\` makes the next character literal, at either end of a
/// range.
fn class(pattern: &[char], start: usize, c: char) -> Option<(bool, usize)> {
    // The character at `i`, with a `\` before it taken off, and where the class goes on.
    let item = |i: usize| match *pattern.get(i)? {
        '\\' => pattern.get(i + 1).map(|&e| (e, i + 2)),
        other => Some((other, i + 1)),
    };
    let mut i = start + 1;
    let negated = matches!(pattern.get(i), Some('!' | '^'));
    if negated {
        i += 1;
    }
    let mut found = false;
    let mut first = true;
    loop {
        if *pattern.get(i)? == ']' && !first {
            return Some((found != negated, i + 1));
        }
        first = false;
        let (low, next) = item(i)?;
        if pattern.get(next) == Some(&'-') && pattern.get(next + 1).is_some_and(|&h| h != ']') {
            let (high, after) = item(next + 1)?;
            found |= (low..=high).contains(&c);
            i = after;
        } else {
            found |= low == c;
            i = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stars_question_marks_and_classes() {
        let cases: &[(&str, &str, bool)] = &[
            ("*.rs", "main.rs", true),
            ("*.rs", "main.rs~", false),
            ("*.rs", "dir/main.rs", true),
            ("Makefile", "/a/b/Makefile", true),
            ("Makefile", "/a/b/Makefile.in", false),
            ("Dockerfile.*", "Dockerfile.dev", true),
            ("Dockerfile.*", "Dockerfile", false),
            ("*.Dockerfile", "web.Dockerfile", true),
            ("?akefile", "makefile", true),
            ("?akefile", "Makefile", true),
            ("[Mm]akefile", "makefile", true),
            ("[!M]akefile", "Makefile", false),
            ("[^M]akefile", "makefile", true),
            ("file[0-9]", "file7", true),
            ("file[0-9]", "filex", false),
            ("a\\*b", "a*b", true),
            ("a\\*b", "axb", false),
            ("[abc", "a", false),
            ("*", "", true),
            ("", "", true),
            ("", "a", false),
            ("**", "x", true),
            ("*.rs", "a/b.rs", true),
        ];
        for &(pattern, path, expected) in cases {
            assert_eq!(glob_matches(pattern, path), expected, "{pattern} ~ {path}");
        }
    }

    #[test]
    fn patterns_with_a_slash_match_the_end_of_the_path() {
        assert!(glob_matches("*/.git/config", "/home/me/p/.git/config"));
        assert!(glob_matches(".git/config", "/home/me/p/.git/config"));
        assert!(!glob_matches(".git/config", "/home/me/p/x.git/config"));
        assert!(glob_matches("/etc/*.conf", "/etc/x.conf"));
        assert!(!glob_matches("/etc/*.conf", "/usr/etc/x.conf"));
        assert!(glob_matches(
            "**/systemd/*.service",
            "/usr/lib/systemd/a.service"
        ));
    }

    #[test]
    fn question_marks_and_classes_take_one_character_however_many_bytes_it_has() {
        // Regression (M3 review M-5): they took one byte, so that `?` never matched `ä`
        // (two bytes) and `[ä]` matched the first byte of `ö`.
        let cases: &[(&str, &str, bool)] = &[
            ("?.rs", "ä.rs", true),
            ("??.rs", "ä.rs", false),
            ("[ä]?.rs", "ö.rs", false),
            ("[ä].rs", "ä.rs", true),
            ("[ä].rs", "ö.rs", false),
            ("[!ä].rs", "ö.rs", true),
            ("[à-å].rs", "ä.rs", true),
            ("[à-å].rs", "ö.rs", false),
            ("?", "日", true),
            ("*本?", "日本語", true),
            ("\\日*", "日本", true),
            ("/home/?/x", "/home/é/x", true),
        ];
        for &(pattern, path, expected) in cases {
            assert_eq!(glob_matches(pattern, path), expected, "{pattern} ~ {path}");
        }
    }

    #[test]
    fn an_escaped_character_can_end_a_range() {
        // Regression (M3 review M-5): `[a-\-]` took `\` as the end of the range.
        assert!(glob_matches("x[+-\\-]", "x,"));
        assert!(glob_matches("x[+-\\-]", "x-"));
        assert!(!glob_matches("x[+-\\-]", "x\\"));
        assert!(!glob_matches("x[+-\\-]", "x]"));
        assert!(glob_matches("x[\\]-a]", "x^"));
        assert!(glob_matches("x[\\]]", "x]"));
        assert!(!glob_matches("x[\\]", "x\\"));
    }

    #[test]
    fn a_star_crosses_slashes_as_in_vim_and_a_question_mark_does_not() {
        assert!(glob_matches("/src/*", "/src/a/b"));
        assert!(glob_matches("/etc/*.conf", "/etc/a/x.conf"));
        assert!(!glob_matches("/s?c/a", "/s/c/a"));
    }
}
