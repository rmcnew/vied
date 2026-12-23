//! File watching for language servers (design §11.5, plan M5.7): what a server registers
//! with `client/registerCapability` for `workspace/didChangeWatchedFiles`, on the local
//! machine.
//!
//! The project's directories are watched one by one, as a walk finds them: hidden directories
//! (`.git` among them) and what `.gitignore` files exclude are left out, and at most
//! [`MAX_DIRECTORIES`] are watched, so that a large build directory cannot use up the system's
//! watches. A directory created later is watched too. Changes whose paths match the server's
//! glob patterns go to it in batches, at most every [`BATCH_DELAY`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ignore::overrides::{Override, OverrideBuilder};
use lsp_types::{FileChangeType, FileEvent};
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::core::location::EnvPath;
use crate::core::lsp::uri::path_to_uri;

/// The most directories one server's watch covers.
pub const MAX_DIRECTORIES: usize = 4096;

/// How long changes gather before they go to the server.
pub const BATCH_DELAY: Duration = Duration::from_millis(100);

/// The glob patterns of a server's registrations, relative to the project root.
#[derive(Debug, Clone, Default)]
pub struct Patterns {
    /// By registration id.
    by_id: BTreeMap<String, Vec<String>>,
}

impl Patterns {
    /// Adds the patterns of a `client/registerCapability` request's registrations for
    /// `workspace/didChangeWatchedFiles`; returns `true` if any were added.
    pub fn register(&mut self, params: &Value, root: &Path) -> bool {
        let mut added = false;
        let registrations = params
            .get("registrations")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for registration in registrations {
            if registration.get("method").and_then(Value::as_str)
                != Some("workspace/didChangeWatchedFiles")
            {
                continue;
            }
            let id = registration
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let watchers = registration
                .pointer("/registerOptions/watchers")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let globs: Vec<String> = watchers
                .iter()
                .filter_map(|w| glob_of(w.get("globPattern")?, root))
                .collect();
            if !globs.is_empty() {
                self.by_id.insert(id, globs);
                added = true;
            }
        }
        added
    }

    /// Removes the registrations a `client/unregisterCapability` request names; returns `true`
    /// if any were removed.
    pub fn unregister(&mut self, params: &Value) -> bool {
        let gone = params
            .get("unregisterations")
            .or_else(|| params.get("unregistrations"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut removed = false;
        for item in gone {
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                removed |= self.by_id.remove(id).is_some();
            }
        }
        removed
    }

    /// Returns `true` if no pattern is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// The patterns as a matcher for paths under `root`.
    fn matcher(&self, root: &Path) -> Option<Override> {
        let mut builder = OverrideBuilder::new(root);
        for glob in self.by_id.values().flatten() {
            // A pattern that does not parse is left out.
            let _ = builder.add(glob);
        }
        builder.build().ok()
    }
}

/// A glob pattern of a watcher, relative to `root`: a string, or a relative pattern with a
/// base under the root. Patterns for other places are left out.
fn glob_of(pattern: &Value, root: &Path) -> Option<String> {
    match pattern {
        Value::String(glob) => {
            let root_text = root.to_str()?;
            let glob = glob
                .strip_prefix(root_text)
                .map_or(glob.as_str(), |rest| rest);
            Some(glob.trim_start_matches('/').to_string()).filter(|g| !g.is_empty())
        }
        Value::Object(relative) => {
            let base = match relative.get("baseUri")? {
                Value::String(uri) => uri.clone(),
                Value::Object(folder) => folder.get("uri")?.as_str()?.to_string(),
                _ => return None,
            };
            let base = crate::core::lsp::uri::uri_to_path(&base.parse().ok()?)?;
            let base = base.to_local();
            let under = base.strip_prefix(root).ok()?;
            let pattern = relative.get("pattern")?.as_str()?;
            let joined = under.join(pattern);
            Some(joined.to_string_lossy().into_owned())
        }
        _ => None,
    }
}

/// A running watch; dropping it stops it.
pub struct Watch {
    /// The watcher; its handler holds only a weak reference, so dropping this stops it.
    _watcher: Arc<Mutex<Option<RecommendedWatcher>>>,
    _batcher: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch").finish_non_exhaustive()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self._batcher.abort();
    }
}

/// Watches the project at `root` for changes that match `patterns`, giving each batch to
/// `send`.
///
/// # Errors
///
/// Returns a message if the system cannot watch files.
pub fn start(
    root: &EnvPath,
    patterns: &Patterns,
    send: impl Fn(Vec<FileEvent>) + Send + 'static,
) -> Result<Watch, String> {
    let root = root.to_local();
    let matcher = patterns
        .matcher(&root)
        .ok_or("the watched patterns are invalid")?;
    // The handler runs on the watcher's own thread, where watching another directory could
    // wait for that same thread; new directories are watched from the batching task instead.
    let (tx, mut rx) = mpsc::unbounded_channel::<(PathBuf, FileChangeType, bool)>();
    let watcher: Arc<Mutex<Option<RecommendedWatcher>>> = Arc::new(Mutex::new(None));
    let watched = Arc::new(Mutex::new(0usize));
    let handler = move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else {
            return;
        };
        let (change, folder) = match event.kind {
            notify::EventKind::Create(kind) => (
                FileChangeType::CREATED,
                kind == notify::event::CreateKind::Folder,
            ),
            notify::EventKind::Remove(_) => (FileChangeType::DELETED, false),
            notify::EventKind::Modify(_) => (FileChangeType::CHANGED, false),
            _ => return,
        };
        for path in event.paths {
            let _ = tx.send((path, change, folder));
        }
    };
    let created = notify::recommended_watcher(handler).map_err(|e| e.to_string())?;
    *watcher.lock().unwrap_or_else(PoisonError::into_inner) = Some(created);
    for entry in ignore::WalkBuilder::new(&root).build().flatten() {
        if entry.file_type().is_some_and(|t| t.is_dir()) {
            add_dir(&watcher, &watched, entry.path());
        }
        if *watched.lock().unwrap_or_else(PoisonError::into_inner) >= MAX_DIRECTORIES {
            break;
        }
    }
    let batch_root = root.clone();
    let weak = Arc::downgrade(&watcher);
    let batcher = tokio::spawn(async move {
        let add_new = |path: &Path, folder: bool| {
            if folder && let Some(watcher) = weak.upgrade() {
                add_dir(&watcher, &watched, path);
            }
        };
        while let Some((path, change, folder)) = rx.recv().await {
            add_new(&path, folder);
            let mut changes = BTreeMap::new();
            changes.insert(path, change);
            let deadline = tokio::time::sleep(BATCH_DELAY);
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    () = &mut deadline => break,
                    next = rx.recv() => match next {
                        Some((path, change, folder)) => {
                            add_new(&path, folder);
                            changes.insert(path, change);
                        }
                        None => break,
                    },
                }
            }
            let events: Vec<FileEvent> = changes
                .into_iter()
                .filter(|(path, _)| {
                    path.strip_prefix(&batch_root).is_ok()
                        && matcher.matched(path, path.is_dir()).is_whitelist()
                })
                .filter_map(|(path, typ)| {
                    let path = EnvPath::from_local(&path).ok()?;
                    Some(FileEvent {
                        uri: path_to_uri(&path)?,
                        typ,
                    })
                })
                .collect();
            if !events.is_empty() {
                send(events);
            }
        }
    });
    Ok(Watch {
        _watcher: watcher,
        _batcher: batcher,
    })
}

/// Watches one more directory, if the limit allows.
fn add_dir(watcher: &Mutex<Option<RecommendedWatcher>>, count: &Mutex<usize>, dir: &Path) {
    let mut count = count.lock().unwrap_or_else(PoisonError::into_inner);
    if *count >= MAX_DIRECTORIES {
        return;
    }
    if let Some(watcher) = watcher
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
        && watcher.watch(dir, RecursiveMode::NonRecursive).is_ok()
    {
        *count += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn registrations_give_patterns_relative_to_the_root() {
        let root = Path::new("/p");
        let mut patterns = Patterns::default();
        let added = patterns.register(
            &json!({ "registrations": [
                { "id": "1", "method": "workspace/didChangeWatchedFiles", "registerOptions": {
                    "watchers": [
                        { "globPattern": "**/*.rs" },
                        { "globPattern": "/p/Cargo.toml" },
                        { "globPattern": { "baseUri": "file:///p/crates", "pattern": "*.toml" } },
                        { "globPattern": { "baseUri": "file:///elsewhere", "pattern": "*" } },
                    ] } },
                { "id": "2", "method": "textDocument/formatting" },
            ] }),
            root,
        );
        assert!(added);
        let matcher = patterns.matcher(root).expect("valid patterns");
        assert!(matcher.matched("/p/src/a.rs", false).is_whitelist());
        assert!(matcher.matched("/p/Cargo.toml", false).is_whitelist());
        assert!(matcher.matched("/p/crates/x.toml", false).is_whitelist());
        assert!(!matcher.matched("/p/README.md", false).is_whitelist());
        assert!(patterns.unregister(&json!({ "unregisterations": [{ "id": "1" }] })));
        assert!(patterns.is_empty());
    }

    #[tokio::test]
    async fn changes_that_match_reach_the_server() {
        let dir = tempfile::tempdir().expect("temporary directory");
        std::fs::create_dir(dir.path().join("src")).expect("a directory");
        let root = EnvPath::from_local(dir.path()).expect("a path");
        let mut patterns = Patterns::default();
        patterns.register(
            &json!({ "registrations": [{ "id": "w", "method": "workspace/didChangeWatchedFiles",
                "registerOptions": { "watchers": [{ "globPattern": "**/*.rs" }] } }] }),
            dir.path(),
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        let watch = start(&root, &patterns, move |events| {
            let _ = tx.send(events);
        })
        .expect("a watch");
        std::fs::write(dir.path().join("src/a.rs"), "x").expect("written");
        std::fs::write(dir.path().join("src/b.txt"), "x").expect("written");
        let events = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("in time")
            .expect("events");
        assert!(
            events.iter().all(|e| e.uri.as_str().ends_with("src/a.rs")),
            "{events:?}"
        );
        drop(watch);
    }
}
