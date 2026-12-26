//! File watching for language servers (design §11.5, plan M5.7): what a server registers
//! with `client/registerCapability` for `workspace/didChangeWatchedFiles`, on the local
//! machine.
//!
//! The project's directories are watched one by one, as a walk finds them: hidden directories
//! (`.git` among them) and what `.gitignore` files exclude are left out, and at most
//! [`MAX_DIRECTORIES`] are watched, so that a large build directory cannot use up the system's
//! watches. A directory created later is watched too, with those inside it, unless the same
//! rules leave it out. The walks run on blocking threads, off the async ones. Changes whose
//! paths match the server's glob patterns go to it in batches, at most every [`BATCH_DELAY`].

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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

/// The most file-change events queued between the watcher thread and the batching task.
pub const EVENT_QUEUE: usize = 4096;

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

/// A glob pattern of a watcher, as a line of an [`Override`] for paths under `root`: a
/// string, or a relative pattern with a base under the root. An absolute pattern, or one
/// with a base, matches only from where it starts; one under no part of the root is left
/// out, as is one that would match nothing.
fn glob_of(pattern: &Value, root: &Path) -> Option<String> {
    match pattern {
        Value::String(glob) if glob.starts_with('/') => {
            let root_text = root.to_str()?;
            let rest = glob.strip_prefix(root_text)?;
            // "/project/x" is not under "/p": the root ends at a separator.
            let rest = if root_text.ends_with('/') {
                rest
            } else {
                rest.strip_prefix('/')?
            };
            anchored(rest)
        }
        Value::String(glob) if glob.is_empty() => None,
        // An override line starting with '!' or '#' is a negation or a comment; the
        // pattern means the character itself.
        Value::String(glob) if glob.starts_with(['!', '#']) => Some(format!("\\{glob}")),
        Value::String(glob) => Some(glob.clone()),
        Value::Object(relative) => {
            let base = match relative.get("baseUri")? {
                Value::String(uri) => uri.clone(),
                Value::Object(folder) => folder.get("uri")?.as_str()?.to_string(),
                _ => return None,
            };
            let base = crate::core::lsp::uri::uri_to_path(&base.parse().ok()?)?;
            let base = base.to_local();
            let under = base.strip_prefix(root).ok()?.to_str()?;
            let pattern = relative.get("pattern")?.as_str()?;
            if pattern.starts_with('/') {
                return None;
            }
            if under.is_empty() {
                anchored(pattern)
            } else {
                anchored(&format!("{under}/{pattern}"))
            }
        }
        _ => None,
    }
}

/// `rest`, a pattern relative to the root, as a line that matches only from the root.
fn anchored(rest: &str) -> Option<String> {
    (!rest.is_empty()).then(|| format!("/{rest}"))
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
    start_with_queue(root, patterns, EVENT_QUEUE, send)
}

fn start_with_queue(
    root: &EnvPath,
    patterns: &Patterns,
    queue_capacity: usize,
    send: impl Fn(Vec<FileEvent>) + Send + 'static,
) -> Result<Watch, String> {
    let root = root.to_local();
    let matcher = patterns
        .matcher(&root)
        .ok_or("the watched patterns are invalid")?;
    // The handler runs on the watcher's own thread, where watching another directory could
    // wait for that same thread; new directories are watched from the batching task instead.
    let (tx, mut rx) = mpsc::channel::<(PathBuf, FileChangeType, bool)>(queue_capacity.max(1));
    let overflow = Arc::new(AtomicBool::new(false));
    let watcher: Arc<Mutex<Option<RecommendedWatcher>>> = Arc::new(Mutex::new(None));
    let watched = Arc::new(Mutex::new(HashSet::new()));
    let handler_root = root.clone();
    let handler_matcher = matcher.clone();
    let handler_overflow = Arc::clone(&overflow);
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
            if !folder
                && (path.strip_prefix(&handler_root).is_err()
                    || (!handler_matcher.matched(&path, false).is_whitelist()
                        && !handler_matcher.matched(&path, true).is_whitelist()))
            {
                continue;
            }
            if let Err(mpsc::error::TrySendError::Full(_)) = tx.try_send((path, change, folder)) {
                handler_overflow.store(true, Ordering::Release);
            }
        }
    };
    let created = notify::recommended_watcher(handler).map_err(|e| e.to_string())?;
    *watcher.lock().unwrap_or_else(PoisonError::into_inner) = Some(created);
    // Walking a large project takes a while, so it runs off the async threads; it stops
    // early when the watch is dropped.
    let walk = (Arc::downgrade(&watcher), Arc::clone(&watched), root.clone());
    drop(tokio::task::spawn_blocking(move || {
        let (watcher, watched, root) = walk;
        add_dirs(&watcher, &watched, directories(&root));
    }));
    let batch_root = root.clone();
    let root_uri = EnvPath::from_local(&batch_root)
        .ok()
        .and_then(|p| path_to_uri(&p));
    let weak = Arc::downgrade(&watcher);
    let batcher = tokio::spawn(async move {
        let add_new = |path: &Path, folder: bool| {
            if folder {
                let (watcher, watched, path) =
                    (weak.clone(), Arc::clone(&watched), path.to_owned());
                drop(tokio::task::spawn_blocking(move || {
                    add_dirs(&watcher, &watched, created_directories(&path).into_iter());
                }));
            }
        };
        loop {
            let first = rx.recv().await;
            let Some((path, change, folder)) = first else {
                break;
            };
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
            let dropped = overflow.swap(false, Ordering::AcqRel);
            if dropped {
                let (watcher, watched, root) =
                    (weak.clone(), Arc::clone(&watched), batch_root.clone());
                drop(tokio::task::spawn_blocking(move || {
                    add_dirs(&watcher, &watched, directories(&root));
                }));
            }
            let mut events =
                build_batch_events(changes, &batch_root, &matcher, dropped, root_uri.as_ref());
            if !events.is_empty() {
                send(std::mem::take(&mut events));
            }
        }
    });
    Ok(Watch {
        _watcher: watcher,
        _batcher: batcher,
    })
}

/// Converts a batch of raw paths into LSP events, adding a coarse root change when events
/// were dropped because the bounded queue filled up.
fn build_batch_events(
    changes: BTreeMap<PathBuf, FileChangeType>,
    batch_root: &Path,
    matcher: &Override,
    dropped: bool,
    root_uri: Option<&lsp_types::Uri>,
) -> Vec<FileEvent> {
    let mut events: Vec<FileEvent> = changes
        .into_iter()
        .filter(|(path, _)| {
            path.strip_prefix(batch_root).is_ok()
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
    if dropped
        && let Some(uri) = root_uri
        && events.iter().all(|e| &e.uri != uri)
    {
        events.push(FileEvent {
            uri: uri.clone(),
            typ: FileChangeType::CHANGED,
        });
    }
    events
}

/// The directories of the tree at `dir` that are watched: those a walk finds, leaving out
/// hidden directories and what `.gitignore` files exclude.
fn directories(dir: &Path) -> impl Iterator<Item = PathBuf> {
    ignore::WalkBuilder::new(dir)
        .build()
        .flatten()
        .filter(|entry| entry.file_type().is_some_and(|t| t.is_dir()))
        .map(ignore::DirEntry::into_path)
}

/// The directories to watch now that `dir` was created: none if the walk of its parent
/// leaves it out (it is hidden or ignored), else those of its tree, since `mkdir -p` makes
/// more of them before the watch sees the first.
fn created_directories(dir: &Path) -> Vec<PathBuf> {
    let Some(parent) = dir.parent() else {
        return Vec::new();
    };
    let found = ignore::WalkBuilder::new(parent)
        .max_depth(Some(1))
        .build()
        .flatten()
        .any(|entry| entry.depth() == 1 && entry.path() == dir);
    if found {
        directories(dir).take(MAX_DIRECTORIES).collect()
    } else {
        Vec::new()
    }
}

/// Watches each of `dirs` while the watch lasts and the limit allows.
fn add_dirs(
    watcher: &std::sync::Weak<Mutex<Option<RecommendedWatcher>>>,
    watched: &Mutex<HashSet<PathBuf>>,
    dirs: impl Iterator<Item = PathBuf>,
) {
    for dir in dirs {
        if watched.lock().unwrap_or_else(PoisonError::into_inner).len() >= MAX_DIRECTORIES {
            return;
        }
        let Some(watcher) = watcher.upgrade() else {
            return;
        };
        add_dir(&watcher, watched, &dir);
    }
}

/// Watches one more directory, if not already watched and the limit allows.
fn add_dir(
    watcher: &Mutex<Option<RecommendedWatcher>>,
    watched: &Mutex<HashSet<PathBuf>>,
    dir: &Path,
) {
    let mut watched = watched.lock().unwrap_or_else(PoisonError::into_inner);
    if watched.len() >= MAX_DIRECTORIES || watched.contains(dir) {
        return;
    }
    if let Some(watcher) = watcher
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
        && watcher.watch(dir, RecursiveMode::NonRecursive).is_ok()
    {
        watched.insert(dir.to_path_buf());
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
        let events = written_until_seen(&mut rx, &[dir.path().join("src/a.rs")]).await;
        std::fs::write(dir.path().join("src/b.txt"), "x").expect("written");
        assert!(
            events.iter().all(|e| e.uri.as_str().ends_with("src/a.rs")),
            "{events:?}"
        );
        drop(watch);
    }

    /// Writes `files` again and again, since the directories are watched in the background,
    /// until a batch of events arrives; returns it.
    async fn written_until_seen(
        rx: &mut mpsc::UnboundedReceiver<Vec<FileEvent>>,
        files: &[PathBuf],
    ) -> Vec<FileEvent> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            for file in files {
                std::fs::write(file, "x").expect("written");
            }
            if let Ok(Some(events)) =
                tokio::time::timeout(Duration::from_millis(100), rx.recv()).await
            {
                return events;
            }
            assert!(tokio::time::Instant::now() < deadline, "no events in time");
        }
    }

    #[test]
    fn absolute_patterns_count_only_under_the_root_as_a_whole_component() {
        let root = Path::new("/p");
        assert_eq!(glob_of(&json!("/project/*.rs"), root), None, "a sibling");
        assert_eq!(glob_of(&json!("/etc/*.conf"), root), None, "elsewhere");
        assert_eq!(glob_of(&json!("/p"), root), None, "the root itself");
        assert_eq!(
            glob_of(&json!("/p/src/*.rs"), root).as_deref(),
            Some("/src/*.rs")
        );
        assert_eq!(
            glob_of(&json!("/etc/x"), Path::new("/")).as_deref(),
            Some("/etc/x"),
            "everything is under '/'"
        );
    }

    #[test]
    fn a_leading_bang_or_hash_is_part_of_the_name() {
        let root = Path::new("/p");
        let mut patterns = Patterns::default();
        patterns.register(
            &json!({ "registrations": [{ "id": "w", "method": "workspace/didChangeWatchedFiles",
                "registerOptions": { "watchers": [
                    { "globPattern": "!x.rs" }, { "globPattern": "#y.rs" },
                ] } }] }),
            root,
        );
        let matcher = patterns.matcher(root).expect("valid patterns");
        assert!(matcher.matched("/p/!x.rs", false).is_whitelist());
        assert!(matcher.matched("/p/#y.rs", false).is_whitelist());
        assert!(
            !matcher.matched("/p/z.rs", false).is_whitelist(),
            "not a negation"
        );
    }

    #[test]
    fn a_pattern_with_a_base_matches_only_from_its_base() {
        let root = Path::new("/p");
        let mut patterns = Patterns::default();
        patterns.register(
            &json!({ "registrations": [{ "id": "w", "method": "workspace/didChangeWatchedFiles",
                "registerOptions": { "watchers": [
                    { "globPattern": { "baseUri": "file:///p", "pattern": "*.toml" } },
                    { "globPattern": { "baseUri": "file:///p", "pattern": "/etc/*" } },
                ] } }] }),
            root,
        );
        let matcher = patterns.matcher(root).expect("valid patterns");
        assert!(matcher.matched("/p/Cargo.toml", false).is_whitelist());
        assert!(!matcher.matched("/p/sub/Cargo.toml", false).is_whitelist());
        assert!(!matcher.matched("/p/etc/x", false).is_whitelist());
    }

    #[test]
    fn created_directories_leave_out_hidden_and_ignored_ones_and_take_those_inside() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let root = dir.path();
        // `.gitignore` files count in a git repository.
        std::fs::create_dir(root.join(".git")).expect("a directory");
        std::fs::write(root.join(".gitignore"), "target/\n").expect("written");
        std::fs::create_dir_all(root.join("target/debug")).expect("directories");
        std::fs::create_dir_all(root.join(".cache/x")).expect("directories");
        std::fs::create_dir_all(root.join("src/a/b")).expect("directories");
        assert_eq!(
            created_directories(&root.join("target")),
            Vec::<PathBuf>::new()
        );
        assert_eq!(
            created_directories(&root.join(".cache")),
            Vec::<PathBuf>::new()
        );
        let mut made = created_directories(&root.join("src/a"));
        made.sort();
        assert_eq!(made, [root.join("src/a"), root.join("src/a/b")]);
    }

    #[tokio::test]
    async fn a_directory_tree_made_at_once_is_watched_whole() {
        let dir = tempfile::tempdir().expect("temporary directory");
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
        // The root is watched once a file in it is seen.
        let _ = written_until_seen(&mut rx, &[dir.path().join("a.rs")]).await;
        std::fs::create_dir_all(dir.path().join("x/y/z")).expect("directories");
        let deep = dir.path().join("x/y/z/b.rs");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let events = written_until_seen(&mut rx, std::slice::from_ref(&deep)).await;
            if events
                .iter()
                .any(|e| e.uri.as_str().ends_with("x/y/z/b.rs"))
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the deepest is watched"
            );
        }
        drop(watch);
    }

    #[tokio::test]
    async fn unmatched_events_are_filtered_before_the_queue() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let root = EnvPath::from_local(dir.path()).expect("a path");
        let root_uri = path_to_uri(&root).expect("uri");
        let mut patterns = Patterns::default();
        patterns.register(
            &json!({ "registrations": [{ "id": "w", "method": "workspace/didChangeWatchedFiles",
                "registerOptions": { "watchers": [{ "globPattern": "**/*.rs" }] } }] }),
            dir.path(),
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        // A queue much smaller than the burst of non-matching files below: if `.txt` events
        // entered the queue before filtering, it would overflow and emit the root URI.
        let watch = start_with_queue(&root, &patterns, 8, move |events| {
            let _ = tx.send(events);
        })
        .expect("a watch");
        // Establish that the watcher is running and let any extra events for warm.rs drain.
        let _ = written_until_seen(&mut rx, &[dir.path().join("warm.rs")]).await;
        tokio::time::sleep(BATCH_DELAY * 2).await;
        while rx.try_recv().is_ok() {}
        for i in 0..50 {
            std::fs::write(dir.path().join(format!("noise-{i}.txt")), "x").expect("written");
        }
        std::fs::write(dir.path().join("real.rs"), "x").expect("written");
        let events = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("events in time")
            .expect("channel open");
        assert!(events.iter().all(|e| e.uri != root_uri), "{events:?}");
        assert!(
            events.iter().any(|e| e.uri.as_str().ends_with("real.rs")),
            "{events:?}"
        );
        drop(watch);
    }

    #[test]
    fn a_full_event_queue_sends_a_coarse_root_change() {
        let root = Path::new("/p");
        let root_uri = path_to_uri(&EnvPath::from_local(root).expect("a path")).expect("uri");
        let mut patterns = Patterns::default();
        patterns.register(
            &json!({ "registrations": [{ "id": "w", "method": "workspace/didChangeWatchedFiles",
                "registerOptions": { "watchers": [{ "globPattern": "**/*.rs" }] } }] }),
            root,
        );
        let matcher = patterns.matcher(root).expect("valid patterns");
        let events = build_batch_events(BTreeMap::new(), root, &matcher, true, Some(&root_uri));
        assert_eq!(
            events,
            vec![FileEvent {
                uri: root_uri,
                typ: FileChangeType::CHANGED,
            }]
        );
    }
}
