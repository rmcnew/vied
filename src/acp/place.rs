//! Where the paths an agent sends lie (design G20, plan M8.3, M8.4).
//!
//! An agent is a program from outside guru, and a hostile or confused one could ask to read
//! SSH keys or write shell startup files or `.git/hooks/`. Every path it sends for a read or a
//! write is therefore resolved through the environment, following symbolic links, and
//! compared with the project root, also resolved: the core asks the user each time for a path
//! outside the project or in one of its protected directories, which no permission covers.
//!
//! A path is checked twice, as given (after `.` and `..` are taken out) and resolved, and
//! counts as outside if either is. A file that does not exist yet resolves through its
//! nearest existing ancestor, once the listings of the directories on the way show that none
//! of the missing components is there after all: a symbolic link whose target does not exist
//! fails to resolve as a missing file does, and a write through it would create its target,
//! wherever that is (review M8 C-1). Such a path counts as outside.

use contracts::*;

use crate::core::agent::protocol::Place;
use crate::core::location::EnvPath;
use crate::env::{EnvErrorKind, EnvHandle, FileKind};
use crate::lsp::confine::{protected_dir, under};

/// The path with `.` components and repeated slashes taken out and each `..` applied to the
/// component before it, without looking at the file system; `..` at the root stays there.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::acp::normalize;
/// use guru::core::location::EnvPath;
///
/// let path = normalize(&EnvPath::new("/p//src/./../../etc/passwd")?);
/// assert_eq!(path.to_string(), "/etc/passwd");
/// # Ok(())
/// # }
/// ```
#[must_use]
#[ensures(
    ret.as_bytes().split(|&b| b == b'/').all(|c| c != b"." && c != b".."),
    "a normalized path has no . or .. component"
)]
pub fn normalize(path: &EnvPath) -> EnvPath {
    let mut parts: Vec<&[u8]> = Vec::new();
    for component in path.as_bytes().split(|&b| b == b'/') {
        match component {
            b"" | b"." => {}
            b".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    let mut bytes = Vec::with_capacity(path.as_bytes().len());
    for part in &parts {
        bytes.push(b'/');
        bytes.extend_from_slice(part);
    }
    if bytes.is_empty() {
        bytes.push(b'/');
    }
    // Every component came from a valid path: it has no NUL, and the result is absolute.
    EnvPath::new(bytes).unwrap_or_else(|_| path.clone())
}

/// Where `path`, relative to nothing, lies with respect to a project root.
fn place_of(root: &EnvPath, path: &EnvPath) -> Place {
    match under(root, path) {
        None => Place::Outside,
        Some(rest) => match protected_dir(rest) {
            Some(dir) => Place::Protected(String::from_utf8_lossy(dir).into_owned()),
            None => Place::Inside,
        },
    }
}

/// The more cautious of two places: outside before protected before inside.
fn worse(a: Place, b: Place) -> Place {
    match (a, b) {
        (Place::Outside, _) | (_, Place::Outside) => Place::Outside,
        (p @ Place::Protected(_), _) | (_, p @ Place::Protected(_)) => p,
        _ => Place::Inside,
    }
}

/// Resolves `path` through the environment, following symbolic links; a path that does not
/// exist resolves through its nearest existing ancestor. `None` if nothing can be resolved,
/// and for a path through a symbolic link whose target does not exist.
async fn resolve(env: &EnvHandle, path: &EnvPath) -> Option<EnvPath> {
    let mut missing: Vec<Vec<u8>> = Vec::new();
    let mut current = path.clone();
    loop {
        match env.canonicalize(&current).await {
            Ok(resolved) => {
                // Of the names that did not resolve, only the first can be there at all: the
                // others are in a directory that does not exist. If it is there, it is a link
                // to nothing, and the path counts as outside (review M8 C-1).
                if let Some(first) = missing.last()
                    && listed(env, &resolved, first).await?
                {
                    return None;
                }
                let mut out = resolved;
                for part in missing.iter().rev() {
                    out = out.join(part).ok()?;
                }
                return Some(out);
            }
            Err(e) if e.kind() == EnvErrorKind::NotFound => {
                missing.push(current.file_name()?.to_vec());
                current = current.parent()?;
            }
            Err(_) => return None,
        }
    }
}

/// Whether directory `dir` (resolved) lists an entry named `name`, without following links;
/// `None` if it cannot be listed. A symbolic link whose name differs from `name` only in ASCII
/// case counts too, so that a link to nothing is found on a file system that ignores case; on
/// one that does not, such a match only makes the path count as outside.
async fn listed(env: &EnvHandle, dir: &EnvPath, name: &[u8]) -> Option<bool> {
    let entries = env.read_dir(dir).await.ok()?;
    Some(entries.iter().any(|e| {
        e.name == name || (e.kind == FileKind::Symlink && e.name.eq_ignore_ascii_case(name))
    }))
}

/// Where `path` lies with respect to the project at `root` (both normalized beforehand), after
/// symbolic links. A path that cannot be resolved counts as outside.
pub async fn place(env: &EnvHandle, root: &EnvPath, path: &EnvPath) -> Place {
    let given = place_of(root, path);
    if given == Place::Outside {
        return given;
    }
    let (Some(resolved_root), Some(resolved)) =
        (resolve(env, root).await, resolve(env, path).await)
    else {
        return Place::Outside;
    };
    worse(given, place_of(&resolved_root, &resolved))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::env::{EnvHandle, Environment};
    use crate::testing::MemoryEnv;

    fn path(p: &str) -> EnvPath {
        EnvPath::new(p).expect("absolute")
    }

    fn env() -> EnvHandle {
        let memory = MemoryEnv::new();
        memory.add_file(&path("/p/src/lib.rs"), &b"x"[..]);
        memory.add_file(&path("/p/.git/hooks/README"), &b"x"[..]);
        memory.add_file(&path("/home/me/.profile"), &b"x"[..]);
        memory.add_symlink(&path("/p/out"), b"/home/me");
        memory.add_symlink(&path("/p/hooks"), b"/p/.git/hooks");
        // Links whose targets do not exist yet.
        memory.add_symlink(&path("/p/keys"), b"/home/me/.ssh/authorized_keys");
        memory.add_file(&path("/home/me/.ssh/known_hosts"), &b"x"[..]);
        memory.add_symlink(&path("/p/hook"), b".git/hooks/pre-commit");
        memory.add_symlink(&path("/p/src/gone"), b"/nowhere/at/all");
        memory.add_symlink(&path("/p/.git/hooks/post-merge"), b"/nowhere/else");
        let env: Arc<dyn Environment> = Arc::new(memory);
        EnvHandle::new(env)
    }

    #[tokio::test]
    async fn links_to_files_that_do_not_exist_are_outside() {
        // Review M8 C-1: they failed to resolve as missing files do, and counted as inside, so
        // that a write allowed for the turn would have created their targets unasked.
        let env = env();
        let root = path("/p");
        for link in [
            "/p/keys",
            "/p/hook",
            "/p/KEYS",
            "/p/src/gone",
            "/p/src/gone/x",
            // Reached through a link to a directory.
            "/p/hooks/post-merge",
        ] {
            assert_eq!(
                place(&env, &root, &path(link)).await,
                Place::Outside,
                "{link}"
            );
        }
        // A new file beside them is still inside.
        assert_eq!(
            place(&env, &root, &path("/p/src/new.rs")).await,
            Place::Inside
        );
    }

    #[tokio::test]
    async fn paths_in_the_project_are_inside_also_when_new() {
        let env = env();
        let root = path("/p");
        assert_eq!(
            place(&env, &root, &path("/p/src/lib.rs")).await,
            Place::Inside
        );
        assert_eq!(
            place(&env, &root, &path("/p/src/new/x.rs")).await,
            Place::Inside
        );
    }

    #[tokio::test]
    async fn links_that_leave_the_project_are_outside() {
        let env = env();
        let root = path("/p");
        assert_eq!(
            place(&env, &root, &path("/p/out/.bashrc")).await,
            Place::Outside
        );
        assert_eq!(
            place(&env, &root, &path("/etc/passwd")).await,
            Place::Outside
        );
        assert_eq!(
            place(&env, &root, &normalize(&path("/p/src/../../etc/passwd"))).await,
            Place::Outside
        );
    }

    #[tokio::test]
    async fn protected_directories_are_found_also_through_links_and_case() {
        let env = env();
        let root = path("/p");
        let git = Place::Protected(".git".into());
        assert_eq!(
            place(&env, &root, &path("/p/.git/hooks/pre-commit")).await,
            git
        );
        assert_eq!(place(&env, &root, &path("/p/hooks/pre-commit")).await, git);
        assert_eq!(place(&env, &root, &path("/p/.GIT/config")).await, git);
        assert_eq!(
            place(&env, &root, &path("/p/.guru/config.toml")).await,
            Place::Protected(".guru".into())
        );
    }
}
