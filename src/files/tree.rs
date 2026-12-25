//! The file tree's requests to the file service (design §14.1, plan M3.7): listing a
//! directory with its `.gitignore`, and creating, renaming, removing, and copying files and
//! directories, all through the environment, so that they work wherever the files are.

use bytes::Bytes;

use crate::core::location::{EnvPath, Location};
use crate::core::tree::{TreeEntry, TreeListing, TreeOperation};
use crate::env::{EnvError, EnvErrorKind, EnvHandle, FileKind, RemoveKind, WriteOptions};

/// The most entries of one directory the tree shows.
pub const MAX_TREE_ENTRIES: usize = 50_000;

/// The largest `.gitignore` read; a larger one is not used.
pub const MAX_GITIGNORE_BYTES: usize = 1024 * 1024;

/// The most files and directories one copy creates.
pub const MAX_COPY_ENTRIES: usize = 100_000;

/// Lists `dir` for the tree: its entries, a symbolic link counting as a directory when it
/// leads to one, and the contents of its `.gitignore`.
///
/// # Errors
///
/// Returns the reason, for the tree to show, if the directory cannot be listed.
pub async fn list_tree(env: &EnvHandle, dir: &EnvPath) -> Result<TreeListing, String> {
    let listed = env.read_dir(dir).await.map_err(|e| reason(&e))?;
    let mut entries = Vec::with_capacity(listed.len().min(MAX_TREE_ENTRIES));
    for entry in listed.into_iter().take(MAX_TREE_ENTRIES) {
        let directory = match entry.kind {
            FileKind::Directory => true,
            FileKind::Symlink => match dir.join(&entry.name) {
                Ok(target) => env
                    .stat(&target)
                    .await
                    .is_ok_and(|stat| stat.kind == FileKind::Directory),
                Err(_) => false,
            },
            FileKind::File | FileKind::Other => false,
        };
        entries.push(TreeEntry {
            name: entry.name,
            directory,
        });
    }
    let gitignore = match dir.join(b".gitignore") {
        Ok(path) => env
            .read_to_end(&path, MAX_GITIGNORE_BYTES)
            .await
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
        Err(_) => None,
    };
    Ok(TreeListing { entries, gitignore })
}

/// Carries out `operation`.
///
/// # Errors
///
/// Returns the reason, for a message, if it fails: what was done before the failure stays
/// done.
pub async fn run_operation(env: &EnvHandle, operation: &TreeOperation) -> Result<(), String> {
    match operation {
        TreeOperation::Create {
            location,
            directory,
        } => create(env, &location.path, *directory).await,
        TreeOperation::Rename { from, to } => {
            nothing_at(env, to).await?;
            if let Some(parent) = to.path.parent() {
                create_dirs(env, &parent).await?;
            }
            env.rename(&from.path, &to.path)
                .await
                .map_err(|e| reason(&e))
        }
        TreeOperation::Remove {
            location,
            directory,
        } => {
            // A link to a directory goes alone: what it leads to stays.
            let kind = if *directory && !is_link(env, &location.path).await {
                RemoveKind::Tree
            } else {
                RemoveKind::File
            };
            env.remove(&location.path, kind)
                .await
                .map_err(|e| reason(&e))
        }
        TreeOperation::Copy { from, to } => {
            nothing_at(env, to).await?;
            if let Some(parent) = to.path.parent() {
                create_dirs(env, &parent).await?;
            }
            copy(env, &from.path, &to.path).await
        }
    }
}

/// Returns `true` if `path` is a symbolic link, as the listing of its directory says.
async fn is_link(env: &EnvHandle, path: &EnvPath) -> bool {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    env.read_dir(&parent).await.is_ok_and(|entries| {
        entries
            .iter()
            .any(|e| e.name == name && e.kind == FileKind::Symlink)
    })
}

/// Fails if something is at `location`.
async fn nothing_at(env: &EnvHandle, location: &Location) -> Result<(), String> {
    match env.stat(&location.path).await {
        Ok(_) => Err(format!("{} already exists", location.path)),
        Err(e) if e.kind() == EnvErrorKind::NotFound => Ok(()),
        Err(e) => Err(reason(&e)),
    }
}

/// Creates `path` as a file or a directory, with the directories missing on the way.
async fn create(env: &EnvHandle, path: &EnvPath, directory: bool) -> Result<(), String> {
    nothing_at(
        env,
        &Location {
            env: env.id(),
            path: path.clone(),
        },
    )
    .await?;
    if directory {
        return create_dirs(env, path).await;
    }
    if let Some(parent) = path.parent() {
        create_dirs(env, &parent).await?;
    }
    env.write_bytes(path, Bytes::new(), &WriteOptions::default())
        .await
        .map(|_| ())
        .map_err(|e| reason(&e))
}

/// Creates directory `path` and those missing above it.
pub(super) async fn create_dirs(env: &EnvHandle, path: &EnvPath) -> Result<(), String> {
    let mut missing = Vec::new();
    let mut current = Some(path.clone());
    while let Some(dir) = current {
        match env.stat(&dir).await {
            Ok(stat) if stat.kind == FileKind::Directory => break,
            Ok(_) => return Err(format!("{dir} is not a directory")),
            Err(e) if e.kind() == EnvErrorKind::NotFound => {
                current = dir.parent();
                missing.push(dir);
            }
            Err(e) => return Err(reason(&e)),
        }
    }
    for dir in missing.into_iter().rev() {
        match env.create_dir(&dir).await {
            Ok(()) => {}
            Err(e) if e.kind() == EnvErrorKind::AlreadyExists => {}
            Err(e) => return Err(reason(&e)),
        }
    }
    Ok(())
}

/// Copies a file, or a directory with what it holds. Symbolic links to files are copied as
/// the files they lead to; links to directories are left out, so that a loop of links
/// cannot make the copy endless.
async fn copy(env: &EnvHandle, from: &EnvPath, to: &EnvPath) -> Result<(), String> {
    let stat = env.stat(from).await.map_err(|e| reason(&e))?;
    if stat.kind != FileKind::Directory {
        return copy_file(env, from, to).await;
    }
    let mut created = 0usize;
    let mut pending = vec![(from.clone(), to.clone())];
    while let Some((source, target)) = pending.pop() {
        env.create_dir(&target).await.map_err(|e| reason(&e))?;
        created += 1;
        for entry in env.read_dir(&source).await.map_err(|e| reason(&e))? {
            if created >= MAX_COPY_ENTRIES {
                return Err(format!(
                    "the copy stopped after {MAX_COPY_ENTRIES} files and directories"
                ));
            }
            let (Ok(inner_source), Ok(inner_target)) =
                (source.join(&entry.name), target.join(&entry.name))
            else {
                continue;
            };
            match entry.kind {
                FileKind::Directory => pending.push((inner_source, inner_target)),
                FileKind::File => {
                    copy_file(env, &inner_source, &inner_target).await?;
                    created += 1;
                }
                FileKind::Symlink => {
                    let followed = env.stat(&inner_source).await;
                    if followed.is_ok_and(|s| s.kind == FileKind::File) {
                        copy_file(env, &inner_source, &inner_target).await?;
                        created += 1;
                    }
                }
                FileKind::Other => {}
            }
        }
    }
    Ok(())
}

/// Copies one file's contents to a new file.
async fn copy_file(env: &EnvHandle, from: &EnvPath, to: &EnvPath) -> Result<(), String> {
    let data = env.read_stream(from).await.map_err(|e| reason(&e))?;
    env.write_stream(to, data, &WriteOptions::default())
        .await
        .map(|_| ())
        .map_err(|e| reason(&e))
}

/// The message for an error of the environment.
fn reason(error: &EnvError) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::MemoryEnv;
    use std::sync::Arc;

    fn path(p: &str) -> EnvPath {
        EnvPath::new(p).expect("absolute")
    }

    fn local(p: &str) -> Location {
        Location::local(path(p))
    }

    async fn env_with(files: &[(&str, &str)]) -> EnvHandle {
        let memory = MemoryEnv::new();
        for (name, text) in files {
            memory.add_file(&path(name), text.to_string());
        }
        EnvHandle::new(Arc::new(memory))
    }

    async fn text(env: &EnvHandle, p: &str) -> Option<String> {
        env.read_to_end(&path(p), 1024)
            .await
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    #[tokio::test]
    async fn a_listing_carries_the_gitignore_and_follows_links_to_directories() {
        let env = env_with(&[
            ("/p/.gitignore", "*.log\n"),
            ("/p/src/main.rs", "fn main() {}"),
            ("/p/a.log", ""),
        ])
        .await;
        let listing = list_tree(&env, &path("/p")).await.expect("listed");
        assert_eq!(listing.gitignore.as_deref(), Some("*.log\n"));
        let mut names: Vec<(String, bool)> = listing
            .entries
            .iter()
            .map(|e| (String::from_utf8_lossy(&e.name).into_owned(), e.directory))
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                (".gitignore".to_string(), false),
                ("a.log".to_string(), false),
                ("src".to_string(), true)
            ]
        );
        let missing = list_tree(&env, &path("/nowhere")).await;
        assert!(missing.is_err());
    }

    #[tokio::test]
    async fn create_makes_the_missing_directories_and_never_overwrites() {
        let env = env_with(&[("/p/old.txt", "keep")]).await;
        let create = |p: &str, directory| TreeOperation::Create {
            location: local(p),
            directory,
        };
        run_operation(&env, &create("/p/a/b/new.rs", false))
            .await
            .expect("created");
        assert_eq!(text(&env, "/p/a/b/new.rs").await.as_deref(), Some(""));
        run_operation(&env, &create("/p/dir/sub", true))
            .await
            .expect("created");
        assert!(list_tree(&env, &path("/p/dir/sub")).await.is_ok());
        let error = run_operation(&env, &create("/p/old.txt", false))
            .await
            .expect_err("something is there");
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(text(&env, "/p/old.txt").await.as_deref(), Some("keep"));
    }

    #[tokio::test]
    async fn rename_moves_into_new_directories_but_never_over_a_file() {
        let env = env_with(&[("/p/a.txt", "a"), ("/p/b.txt", "b")]).await;
        let rename = |from: &str, to: &str| TreeOperation::Rename {
            from: local(from),
            to: local(to),
        };
        let error = run_operation(&env, &rename("/p/a.txt", "/p/b.txt"))
            .await
            .expect_err("b.txt is there");
        assert!(error.contains("already exists"), "{error}");
        run_operation(&env, &rename("/p/a.txt", "/p/sub/c.txt"))
            .await
            .expect("moved");
        assert_eq!(text(&env, "/p/sub/c.txt").await.as_deref(), Some("a"));
        assert_eq!(text(&env, "/p/a.txt").await, None);
    }

    #[tokio::test]
    async fn copy_copies_directories_whole() {
        let env = env_with(&[("/p/d/x.txt", "x"), ("/p/d/e/y.txt", "y")]).await;
        let copy = TreeOperation::Copy {
            from: local("/p/d"),
            to: local("/p/d2"),
        };
        run_operation(&env, &copy).await.expect("copied");
        assert_eq!(text(&env, "/p/d2/x.txt").await.as_deref(), Some("x"));
        assert_eq!(text(&env, "/p/d2/e/y.txt").await.as_deref(), Some("y"));
        let again = run_operation(&env, &copy).await;
        assert!(again.is_err(), "the copy's name is taken");
        let file = TreeOperation::Copy {
            from: local("/p/d/x.txt"),
            to: local("/p/x2.txt"),
        };
        run_operation(&env, &file).await.expect("copied");
        assert_eq!(text(&env, "/p/x2.txt").await.as_deref(), Some("x"));
    }

    #[tokio::test]
    async fn remove_takes_directories_with_their_contents() {
        let env = env_with(&[("/p/d/x.txt", "x"), ("/p/f.txt", "f")]).await;
        let remove = |p: &str, directory| TreeOperation::Remove {
            location: local(p),
            directory,
        };
        run_operation(&env, &remove("/p/d", true))
            .await
            .expect("removed");
        assert!(list_tree(&env, &path("/p/d")).await.is_err());
        run_operation(&env, &remove("/p/f.txt", false))
            .await
            .expect("removed");
        assert_eq!(text(&env, "/p/f.txt").await, None);
    }

    #[tokio::test]
    async fn removing_a_link_to_a_directory_keeps_what_it_leads_to() {
        let memory = MemoryEnv::new();
        memory.add_file(&path("/p/real/x.txt"), "x");
        memory.add_symlink(&path("/p/link"), b"/p/real");
        let env = EnvHandle::new(Arc::new(memory));
        let listing = list_tree(&env, &path("/p")).await.expect("listed");
        assert!(
            listing.entries.iter().all(|e| e.directory),
            "the link counts as one"
        );
        let remove = TreeOperation::Remove {
            location: local("/p/link"),
            directory: true,
        };
        run_operation(&env, &remove).await.expect("removed");
        assert!(env.stat(&path("/p/link")).await.is_err());
        assert_eq!(text(&env, "/p/real/x.txt").await.as_deref(), Some("x"));
    }

    #[test]
    fn changed_directories_are_both_ends_of_a_move() {
        let rename = TreeOperation::Rename {
            from: local("/p/a/x"),
            to: local("/p/b/x"),
        };
        assert_eq!(rename.changed_directories(), [path("/p/a"), path("/p/b")]);
        let create = TreeOperation::Create {
            location: local("/p/a/x"),
            directory: false,
        };
        assert_eq!(create.changed_directories(), [path("/p/a")]);
    }
}
