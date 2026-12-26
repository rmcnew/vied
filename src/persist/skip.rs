//! The persistence skip list (design §18, D38, G26).
//!
//! Files on the skip list are temporary files that tools such as `pass`, `sudoedit`,
//! `crontab -e`, and `kubectl edit` hand to an editor, and that often hold secrets. Their text
//! never reaches persistent storage: their recovery data and the backups made while writing
//! them stay in the runtime directory, which is private to the user and cleared on reboot.
//!
//! A pattern is a path in which `*` matches any sequence of bytes, `/` included, as in Vim's
//! file patterns (`:help file-pattern`); every other byte matches itself. A pattern that starts
//! with `$TMPDIR` stands for the temporary directory, without its trailing slashes. A file is
//! on the list if its path as given or its canonical path matches, because a path can reach a
//! listed directory through a symbolic link (on macOS, `/tmp` is a link to `/private/tmp`).

use crate::env::{EnvHandle, EnvPath};

/// The default skip list (D38, Q13).
pub const DEFAULT_SKIP: &[&str] = &[
    "/tmp/*",
    "/var/tmp/*",
    "/private/tmp/*",
    "/private/var/tmp/*",
    "$TMPDIR/*",
    "/dev/shm/*",
    "/run/user/*",
];

/// The variable a pattern may start with.
const TMPDIR: &str = "$TMPDIR";

/// The patterns of the persistence skip list (`[persist] skip`).
///
/// # Examples
///
/// ```
/// use guru::persist::SkipList;
///
/// let skip = SkipList::new(&["/tmp/*", "$TMPDIR/*"], &[b"/var/folders/x/T/".as_slice()]);
/// assert!(skip.is_skipped(b"/tmp/pass.abc/secret.txt"));
/// assert!(skip.is_skipped(b"/var/folders/x/T/crontab.1"));
/// assert!(!skip.is_skipped(b"/home/alice/notes.txt"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SkipList {
    patterns: Vec<Vec<u8>>,
}

impl SkipList {
    /// Builds a skip list from patterns. `$TMPDIR` at the start of a pattern is replaced by each
    /// of `tmpdirs` (for example the directory as given and its canonical form) without
    /// trailing slashes; a pattern that uses `$TMPDIR` is dropped when there is none. A
    /// temporary directory that is not absolute, or is the root, is ignored, so that it can
    /// never put every file on the list.
    #[must_use]
    pub fn new<S: AsRef<str>>(patterns: &[S], tmpdirs: &[&[u8]]) -> Self {
        let dirs: Vec<&[u8]> = tmpdirs
            .iter()
            .map(|dir| trim_trailing_slashes(dir))
            .filter(|dir| dir.len() > 1 && dir.starts_with(b"/"))
            .collect();
        let mut list = Vec::new();
        for pattern in patterns {
            let pattern = pattern.as_ref();
            match pattern.strip_prefix(TMPDIR) {
                Some(rest) => {
                    for dir in &dirs {
                        let mut expanded = dir.to_vec();
                        expanded.extend_from_slice(rest.as_bytes());
                        if !list.contains(&expanded) {
                            list.push(expanded);
                        }
                    }
                }
                None => {
                    let pattern = pattern.as_bytes().to_vec();
                    if !list.contains(&pattern) {
                        list.push(pattern);
                    }
                }
            }
        }
        Self { patterns: list }
    }

    /// Builds the default skip list ([`DEFAULT_SKIP`]).
    #[must_use]
    pub fn defaults(tmpdirs: &[&[u8]]) -> Self {
        Self::new(DEFAULT_SKIP, tmpdirs)
    }

    /// Returns the patterns after `$TMPDIR` was expanded.
    pub fn patterns(&self) -> impl Iterator<Item = &[u8]> {
        self.patterns.iter().map(Vec::as_slice)
    }

    /// Returns `true` if `path` matches a pattern. Only the path as given is matched; see
    /// [`SkipList::classify`] for the canonical path.
    #[must_use]
    pub fn is_skipped(&self, path: &[u8]) -> bool {
        self.patterns.iter().any(|pattern| glob(pattern, path))
    }

    /// Returns `true` if `path`, as given or in its canonical form, matches a pattern. A file
    /// that does not exist yet is checked through its directory's canonical form.
    pub async fn classify(&self, env: &EnvHandle, path: &EnvPath) -> bool {
        if self.patterns.is_empty() {
            return false;
        }
        if self.is_skipped(path.as_bytes()) {
            return true;
        }
        canonical(env, path)
            .await
            .is_some_and(|canonical| self.is_skipped(canonical.as_bytes()))
    }
}

/// The canonical form of `path`, or of its directory joined with its name when the file does
/// not exist.
async fn canonical(env: &EnvHandle, path: &EnvPath) -> Option<EnvPath> {
    match env.canonicalize(path).await {
        Ok(canonical) => Some(canonical),
        Err(_) => {
            let name = path.file_name()?;
            let parent = env.canonicalize(&path.parent()?).await.ok()?;
            parent.join(name).ok()
        }
    }
}

fn trim_trailing_slashes(dir: &[u8]) -> &[u8] {
    let mut end = dir.len();
    while end > 1 && dir.get(end - 1) == Some(&b'/') {
        end -= 1;
    }
    dir.get(..end).unwrap_or(dir)
}

/// Matches `text` against `pattern`, where `*` matches any sequence of bytes. The search keeps
/// only the most recent `*` to backtrack to, so it takes time proportional to the product of
/// the lengths at worst, and is linear for the usual one-star patterns.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while let Some(&byte) = text.get(t) {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&wanted) if wanted == byte => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((star_p, star_t)) => {
                    // Let the star take one more byte and try again after it.
                    p = star_p + 1;
                    t = star_t + 1;
                    star = Some((star_p, star_t + 1));
                }
                None => return false,
            },
        }
    }
    pattern
        .get(p..)
        .is_some_and(|rest| rest.iter().all(|&b| b == b'*'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::MemoryEnv;
    use std::sync::Arc;

    fn path(p: &str) -> EnvPath {
        EnvPath::new(p).expect("absolute path")
    }

    #[test]
    fn stars_match_any_bytes_including_slashes() {
        assert!(glob(b"/tmp/*", b"/tmp/a"));
        assert!(glob(b"/tmp/*", b"/tmp/a/b/c"));
        assert!(glob(b"/tmp/*", b"/tmp/"));
        assert!(!glob(b"/tmp/*", b"/tmp"));
        assert!(!glob(b"/tmp/*", b"/tmpfile"));
        assert!(!glob(b"/tmp/*", b"/home/tmp/x"));
        assert!(glob(b"*.gpg", b"/home/a/secret.gpg"));
        assert!(glob(b"/a/*/c*", b"/a/b/x/cd"));
        assert!(!glob(b"/a/*/c", b"/a/b/cd"));
        assert!(glob(b"**", b""));
        assert!(glob(b"", b""));
        assert!(!glob(b"", b"x"));
    }

    #[test]
    fn the_default_list_covers_temporary_and_shared_memory_directories() {
        let skip = SkipList::defaults(&[]);
        for listed in [
            "/tmp/x",
            "/var/tmp/x",
            "/private/tmp/x",
            "/private/var/tmp/x",
            "/dev/shm/x",
            "/run/user/1000/x",
        ] {
            assert!(skip.is_skipped(listed.as_bytes()), "{listed}");
        }
        assert!(!skip.is_skipped(b"/home/alice/tmp/x"));
        // Without a temporary directory, the `$TMPDIR` pattern is dropped, not kept literally.
        assert!(!skip.is_skipped(b"$TMPDIR/x"));
        assert_eq!(skip.patterns().count(), DEFAULT_SKIP.len() - 1);
    }

    #[test]
    fn tmpdir_is_expanded_without_its_trailing_slash() {
        // G26: macOS sets TMPDIR with a trailing slash; `$TMPDIR/*` must not become `T//*`.
        let skip = SkipList::defaults(&[
            b"/var/folders/ab/T/".as_slice(),
            b"/private/var/folders/ab/T",
        ]);
        assert!(skip.is_skipped(b"/var/folders/ab/T/pass.1/x"));
        assert!(skip.is_skipped(b"/private/var/folders/ab/T/pass.1/x"));
        assert!(!skip.is_skipped(b"/var/folders/ab/Tx"));
        // A root or relative TMPDIR would cover every file; it is ignored.
        let skip = SkipList::new(&["$TMPDIR/*"], &[b"/".as_slice(), b"///", b"relative/"]);
        assert_eq!(skip.patterns().count(), 0);
        assert!(!skip.is_skipped(b"/home/a"));
    }

    #[tokio::test]
    async fn canonical_paths_are_matched_too() {
        let env = MemoryEnv::new();
        env.add_symlink(&path("/tmp"), b"/private/tmp");
        env.add_file(&path("/private/tmp/secret"), "x");
        env.add_symlink(&path("/home/a/link"), b"/private/tmp/secret");
        let handle = EnvHandle::new(Arc::new(env));
        let skip = SkipList::new(&["/private/tmp/*"], &[]);
        // Through a link to the file, and through a link to its directory.
        assert!(skip.classify(&handle, &path("/home/a/link")).await);
        assert!(skip.classify(&handle, &path("/tmp/secret")).await);
        // A new file in a linked directory is matched through the directory.
        assert!(skip.classify(&handle, &path("/tmp/new-file")).await);
        assert!(!skip.classify(&handle, &path("/home/a/notes")).await);
        assert!(
            !SkipList::default()
                .classify(&handle, &path("/tmp/secret"))
                .await
        );
    }
}
