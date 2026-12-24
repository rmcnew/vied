//! Workspace edits stay in their project (design G20, G29, plan M5.7).
//!
//! A server is a program from outside vied, and a hostile or confused one could ask to edit
//! shell startup files, SSH keys, or `.git/hooks/` and gain code execution. So every document
//! a workspace edit touches is resolved through the environment, following symbolic links,
//! and must lie under the project root (also resolved), outside `.git/`, `.vied/`, and
//! `.devcontainer/`; otherwise the whole edit is rejected. vied advertises no resource
//! operations, and an edit that creates, renames, or deletes files is rejected too.

use lsp_types::{DocumentChangeOperation, DocumentChanges, Uri, WorkspaceEdit};

use crate::core::location::EnvPath;
use crate::core::lsp::uri::uri_to_path;
use crate::env::EnvHandle;

/// Directories inside a project that no workspace edit may touch: their files run code (Git
/// hooks, vied's project configuration, the development container's definition).
pub(crate) const PROTECTED: &[&[u8]] = &[b".git", b".vied", b".devcontainer"];

/// The documents an edit touches, or why it is rejected before any path is looked at. Both
/// `changes` and `documentChanges` are checked, although the editor applies only the second
/// when both are given: whatever a server sends must stay in the project.
fn documents(edit: &WorkspaceEdit) -> Result<Vec<&Uri>, String> {
    let mut uris: Vec<&Uri> = edit.changes.iter().flat_map(|c| c.keys()).collect();
    match &edit.document_changes {
        None => {}
        Some(DocumentChanges::Edits(edits)) => {
            uris.extend(edits.iter().map(|e| &e.text_document.uri));
        }
        Some(DocumentChanges::Operations(operations)) => {
            for operation in operations {
                match operation {
                    DocumentChangeOperation::Edit(e) => uris.push(&e.text_document.uri),
                    DocumentChangeOperation::Op(_) => {
                        return Err("vied does not create, rename, or delete files for a \
                                    language server"
                            .to_string());
                    }
                }
            }
        }
    }
    Ok(uris)
}

/// Returns the part of `path` under `root`, or `None` if it is not under it.
pub(crate) fn under<'a>(root: &EnvPath, path: &'a EnvPath) -> Option<&'a [u8]> {
    let rest = path.as_bytes().strip_prefix(root.as_bytes())?;
    if root.as_bytes().ends_with(b"/") {
        return Some(rest);
    }
    match rest.first() {
        None => Some(rest),
        Some(b'/') => rest.get(1..),
        Some(_) => None,
    }
}

/// Checks one path: under the root and in no protected directory. The names are compared
/// without regard to ASCII case, because on a case-insensitive file system (macOS, or a
/// container's mount of one) `.GIT` is `.git`.
fn check(root: &EnvPath, path: &EnvPath) -> Result<(), String> {
    let Some(rest) = under(root, path) else {
        return Err(format!("{path} is outside the project {root}"));
    };
    if protected_dir(rest).is_some() {
        return Err(format!("{path} is in a protected directory of the project"));
    }
    Ok(())
}

/// The protected directory a path relative to a project root lies in, if any, as named in
/// [`PROTECTED`]. Names are compared without regard to ASCII case, because on a
/// case-insensitive file system `.GIT` is `.git`.
pub(crate) fn protected_dir(relative: &[u8]) -> Option<&'static [u8]> {
    relative.split(|&b| b == b'/').find_map(|component| {
        PROTECTED
            .iter()
            .copied()
            .find(|protected| component.eq_ignore_ascii_case(protected))
    })
}

/// Checks that `edit` touches only files of the project at `root`.
///
/// # Errors
///
/// Returns why the edit is rejected: a resource operation, a URI that is not a local file, a
/// file that cannot be resolved (such as one that does not exist), or a file outside the
/// project or in a protected directory, also when a symbolic link leads there.
pub async fn confine(env: &EnvHandle, root: &EnvPath, edit: &WorkspaceEdit) -> Result<(), String> {
    let uris = documents(edit)?;
    if uris.is_empty() {
        return Ok(());
    }
    let resolved_root = env
        .canonicalize(root)
        .await
        .map_err(|e| format!("cannot resolve the project {root}: {e}"))?;
    for uri in uris {
        let path = uri_to_path(uri)
            .ok_or_else(|| format!("{} does not name a local file", uri.as_str()))?;
        // The path as given, and where its links lead.
        check(root, &path)?;
        let resolved = env
            .canonicalize(&path)
            .await
            .map_err(|e| format!("cannot resolve {path}: {e}"))?;
        check(&resolved_root, &resolved)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;
    use std::sync::Arc;

    use super::*;
    use crate::testing::MemoryEnv;
    use lsp_types::{
        CreateFile, OptionalVersionedTextDocumentIdentifier, ResourceOp, TextDocumentEdit,
    };

    fn path(p: &str) -> EnvPath {
        EnvPath::new(p).expect("absolute")
    }

    fn uri(p: &str) -> Uri {
        Uri::from_str(&format!("file://{p}")).expect("a URI")
    }

    fn edit(paths: &[&str]) -> WorkspaceEdit {
        WorkspaceEdit {
            changes: Some(paths.iter().map(|p| (uri(p), Vec::new())).collect()),
            ..WorkspaceEdit::default()
        }
    }

    fn env() -> EnvHandle {
        let memory = MemoryEnv::new();
        memory.add_file(&path("/p/src/a.rs"), "");
        memory.add_file(&path("/p/.git/hooks/pre-commit"), "");
        memory.add_file(&path("/p/.vied/config.toml"), "");
        // On a case-insensitive file system these are the protected directories.
        memory.add_file(&path("/p/.GIT/hooks/pre-commit"), "");
        memory.add_file(&path("/p/.Vied/config.toml"), "");
        memory.add_file(&path("/p/.DevContainer/devcontainer.json"), "");
        memory.add_file(&path("/home/u/.bashrc"), "");
        memory.add_symlink(&path("/p/src/link.rs"), b"/home/u/.bashrc");
        memory.add_symlink(&path("/p/hooks"), b"/p/.git/hooks");
        EnvHandle::new(Arc::new(memory))
    }

    #[tokio::test]
    async fn edits_inside_the_project_pass() {
        assert_eq!(
            confine(&env(), &path("/p"), &edit(&["/p/src/a.rs"])).await,
            Ok(())
        );
        assert_eq!(confine(&env(), &path("/p"), &edit(&[])).await, Ok(()));
    }

    #[tokio::test]
    async fn edits_outside_the_project_or_in_protected_directories_are_rejected() {
        let env = env();
        for target in [
            "/home/u/.bashrc",
            "/p/.git/hooks/pre-commit",
            "/p/.vied/config.toml",
            // Review M5 H-2: whatever the case of the protected names.
            "/p/.GIT/hooks/pre-commit",
            "/p/.Vied/config.toml",
            "/p/.DevContainer/devcontainer.json",
            // Symbolic links inside the project that lead out of it or into `.git/`.
            "/p/src/link.rs",
            "/p/hooks/pre-commit",
            // A file that does not exist cannot be edited.
            "/p/src/new.rs",
        ] {
            let result = confine(&env, &path("/p"), &edit(&["/p/src/a.rs", target])).await;
            assert!(result.is_err(), "{target}");
        }
        // A sibling whose name starts like the root's.
        let result = confine(&env, &path("/p/src"), &edit(&["/p/srcx/a.rs"])).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn resource_operations_are_rejected() {
        let edit = WorkspaceEdit {
            document_changes: Some(DocumentChanges::Operations(vec![
                DocumentChangeOperation::Edit(TextDocumentEdit {
                    text_document: OptionalVersionedTextDocumentIdentifier {
                        uri: uri("/p/src/a.rs"),
                        version: None,
                    },
                    edits: Vec::new(),
                }),
                DocumentChangeOperation::Op(ResourceOp::Create(CreateFile {
                    uri: uri("/p/src/b.rs"),
                    options: None,
                    annotation_id: None,
                })),
            ])),
            ..WorkspaceEdit::default()
        };
        let result = confine(&env(), &path("/p"), &edit).await;
        assert!(result.is_err_and(|e| e.contains("create, rename, or delete")));
    }
}
