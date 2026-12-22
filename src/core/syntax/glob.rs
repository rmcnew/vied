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
/// use vied::core::syntax::glob_matches;
///
/// assert!(glob_matches("Dockerfile.*", "/src/app/Dockerfile.dev"));
/// assert!(glob_matches("*/.git/config", "/home/me/project/.git/config"));
/// assert!(!glob_matches("*.rs", "/src/main.rs.orig"));
/// ```
#[must_use]
pub fn glob_matches(pattern: &str, path: &str) -> bool {
    if pattern.contains('/') {
        // A relative pattern matches the end of the path at a component boundary.
        if pattern.starts_with('/') || pattern.starts_with('*') {
            return matches(pattern.as_bytes(), path.as_bytes());
        }
        let bytes = path.as_bytes();
        return std::iter::once(0)
            .chain(
                bytes
                    .iter()
                    .enumerate()
                    .filter(|&(_, &b)| b == b'/')
                    .map(|(i, _)| i + 1),
            )
            .any(|start| {
                bytes
                    .get(start..)
                    .is_some_and(|rest| matches(pattern.as_bytes(), rest))
            });
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    matches(pattern.as_bytes(), name.as_bytes())
}

/// Matches a whole text against a pattern, backtracking to the last star tried.
fn matches(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    // Where to resume after a failed match: the pattern after the last star, and the text
    // after what that star took.
    let mut resume: Option<(usize, usize)> = None;
    while t < text.len() {
        let c = text.get(t).copied().unwrap_or(0);
        match pattern.get(p).copied() {
            Some(b'*') => {
                while pattern.get(p) == Some(&b'*') {
                    p += 1;
                }
                resume = Some((p, t));
                continue;
            }
            Some(b'?') if c != b'/' => {
                p += 1;
                t += 1;
                continue;
            }
            Some(b'[') => {
                if let Some((found, next)) = class(pattern, p, c)
                    && found
                    && c != b'/'
                {
                    p = next;
                    t += 1;
                    continue;
                }
            }
            Some(b'\\') if pattern.get(p + 1) == Some(&c) => {
                p += 2;
                t += 1;
                continue;
            }
            Some(literal) if literal == c && literal != b'\\' => {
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
    while pattern.get(p) == Some(&b'*') {
        p += 1;
    }
    p == pattern.len()
}

/// Tests `c` against the character class that starts at `pattern[start]` (a `[`). Returns
/// whether it matched and where the pattern continues, or `None` for an unclosed class,
/// which then matches nothing.
fn class(pattern: &[u8], start: usize, c: u8) -> Option<(bool, usize)> {
    let mut i = start + 1;
    let negated = matches!(pattern.get(i), Some(b'!' | b'^'));
    if negated {
        i += 1;
    }
    let mut found = false;
    let mut first = true;
    loop {
        let b = *pattern.get(i)?;
        if b == b']' && !first {
            return Some((found != negated, i + 1));
        }
        first = false;
        let low = if b == b'\\' {
            i += 1;
            *pattern.get(i)?
        } else {
            b
        };
        if pattern.get(i + 1) == Some(&b'-') && pattern.get(i + 2).is_some_and(|&h| h != b']') {
            let high = *pattern.get(i + 2)?;
            found |= (low..=high).contains(&c);
            i += 3;
        } else {
            found |= low == c;
            i += 1;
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
    fn a_star_crosses_slashes_as_in_vim_and_a_question_mark_does_not() {
        assert!(glob_matches("/src/*", "/src/a/b"));
        assert!(glob_matches("/etc/*.conf", "/etc/a/x.conf"));
        assert!(!glob_matches("/s?c/a", "/s/c/a"));
    }
}
