//! Where a server's project starts, and whether its program is installed (design §11.1).
//!
//! A root is the nearest directory at or above the file that holds one of the server's root
//! markers, else the nearest that holds `.git`, else the file's own directory. Directories are
//! examined through the environment, so the same rules hold for remote files. A program is
//! installed when it names an executable file, or when one of the `PATH` directories holds an
//! executable file of that name: vied's own `PATH` on the local machine, and the one the
//! remote machine's `sh` has elsewhere (looked through by a script, as `exec` looks).

use std::time::Duration;

use crate::core::location::{EnvPath, Location};
use crate::core::lsp::protocol::{FoundRoot, RootQuery};
use crate::env::{CommandSpec, EnvHandle, FileKind, StdioSpec};

/// How long asking a remote shell for a program may take.
const REMOTE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);

/// The marker tried after a server's own.
const GIT: &str = ".git";

/// Returns `true` if `dir` holds an entry named `name`.
async fn holds(env: &EnvHandle, dir: &EnvPath, name: &str) -> bool {
    match dir.join(name.as_bytes()) {
        Ok(path) => env.stat(&path).await.is_ok(),
        Err(_) => false,
    }
}

/// The nearest directory at or above `start` that holds one of `markers`.
async fn nearest(env: &EnvHandle, start: &EnvPath, markers: &[&str]) -> Option<EnvPath> {
    let mut dir = Some(start.clone());
    while let Some(current) = dir {
        for marker in markers {
            if holds(env, &current, marker).await {
                return Some(current);
            }
        }
        dir = current.parent().filter(|p| p != &current);
    }
    None
}

/// Returns `true` if `program` is installed in the environment, looking in `path` (the `PATH`
/// directories) for a name without a `/`.
pub async fn is_installed(env: &EnvHandle, program: &str, path: &[EnvPath]) -> bool {
    let executable = |stat: Result<crate::env::FileStat, _>| {
        stat.is_ok_and(|s: crate::env::FileStat| s.kind == FileKind::File && s.mode & 0o111 != 0)
    };
    if program.contains('/') {
        return match EnvPath::new(program) {
            Ok(path) => executable(env.stat(&path).await),
            Err(_) => false,
        };
    }
    if !env.id().is_local() {
        return remote_installed(env, program).await;
    }
    for dir in path {
        if let Ok(candidate) = dir.join(program.as_bytes())
            && executable(env.stat(&candidate).await)
        {
            return true;
        }
    }
    false
}

/// Asks the remote machine's `sh` whether `program`, passed as a positional parameter and never
/// inside the script, is a program on its `PATH`: not a shell builtin or keyword, which
/// `command -v` would find too (review M7 M-3).
async fn remote_installed(env: &EnvHandle, program: &str) -> bool {
    let spec = CommandSpec::new("sh")
        .args(["-c", crate::env::FIND_PROGRAM, "sh", program])
        .stdin(StdioSpec::Null)
        .stdout(StdioSpec::Null)
        .stderr(StdioSpec::Null);
    let Ok(mut child) = env.spawn(&spec).await else {
        return false;
    };
    match tokio::time::timeout(REMOTE_LOOKUP_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) => status.success(),
        _ => {
            let _ = child.kill().await;
            false
        }
    }
}

/// Finds the root of each server for the file at `location`, and whether its program is
/// installed.
pub async fn find_roots(
    env: &EnvHandle,
    location: &Location,
    queries: &[RootQuery],
    path: &[EnvPath],
) -> Vec<FoundRoot> {
    let dir = location
        .path
        .parent()
        .unwrap_or_else(|| location.path.clone());
    let git = nearest(env, &dir, &[GIT]).await;
    let mut found = Vec::with_capacity(queries.len());
    for query in queries {
        let markers: Vec<&str> = query.markers.iter().map(String::as_str).collect();
        let root = match nearest(env, &dir, &markers).await {
            Some(root) => root,
            None => git.clone().unwrap_or_else(|| dir.clone()),
        };
        found.push(FoundRoot {
            server: query.server.clone(),
            root,
            installed: is_installed(env, &query.command, path).await,
        });
    }
    found
}

/// The directories of a `PATH` value, the absolute ones only.
#[must_use]
pub fn path_dirs(value: &[u8]) -> Vec<EnvPath> {
    value
        .split(|&b| b == b':')
        .filter(|dir| dir.starts_with(b"/"))
        .filter_map(|dir| EnvPath::new(dir.to_vec()).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::testing::MemoryEnv;

    fn path(p: &str) -> EnvPath {
        EnvPath::new(p).expect("absolute")
    }

    fn query(server: &str, command: &str, markers: &[&str]) -> RootQuery {
        RootQuery {
            server: server.into(),
            command: command.into(),
            markers: markers.iter().map(|m| (*m).to_string()).collect(),
        }
    }

    #[tokio::test]
    async fn the_nearest_marker_then_git_then_the_files_directory() {
        let memory = MemoryEnv::new();
        memory.add_file(&path("/w/.git/HEAD"), "ref");
        memory.add_file(&path("/w/crates/a/Cargo.toml"), "");
        memory.add_file(&path("/w/crates/a/src/lib.rs"), "");
        memory.add_file(&path("/w/docs/x.md"), "");
        memory.add_file(&path("/bin/ra"), "");
        memory.set_mode(&path("/bin/ra"), 0o755);
        memory.add_file(&path("/bin/nx"), "");
        memory.set_mode(&path("/bin/nx"), 0o644);
        memory.add_file(&path("/tmp/loose.rs"), "");
        let env = EnvHandle::new(Arc::new(memory));
        let dirs = path_dirs(b"/bin:relative:/usr/bin");
        assert_eq!(dirs, [path("/bin"), path("/usr/bin")]);
        let found = find_roots(
            &env,
            &Location::local(path("/w/crates/a/src/lib.rs")),
            &[
                query("ra", "ra", &["Cargo.toml"]),
                query("md", "nx", &[".marksman.toml"]),
                query("abs", "/bin/ra", &[]),
            ],
            &dirs,
        )
        .await;
        assert_eq!(
            found,
            [
                FoundRoot {
                    server: "ra".into(),
                    root: path("/w/crates/a"),
                    installed: true
                },
                FoundRoot {
                    server: "md".into(),
                    root: path("/w"),
                    installed: false
                },
                FoundRoot {
                    server: "abs".into(),
                    root: path("/w"),
                    installed: true
                },
            ]
        );
        let loose = find_roots(
            &env,
            &Location::local(path("/tmp/loose.rs")),
            &[query("ra", "ra", &["Cargo.toml"])],
            &dirs,
        )
        .await;
        assert_eq!(loose[0].root, path("/tmp"));
    }
}
