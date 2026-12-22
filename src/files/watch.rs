//! Watching open local files for changes made by others (design §5.6).
//!
//! Each file's directory is watched rather than the file itself, because programs that save
//! by renaming a new file over the old one replace the file a watch would follow. A file
//! reached through a symbolic link is also watched at its target, where the changes happen.
//! Events arrive on `notify`'s thread and are forwarded without blocking; the service
//! debounces them and reports each buffer at most once per burst. When the queue is full,
//! events are dropped and a flag records the loss, so that every file is checked.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};
use tokio::sync::mpsc;

use crate::core::buffer::BufferId;

/// How many events wait for the service; more are dropped, and every file is checked.
const EVENT_QUEUE: usize = 256;

/// What the watcher thread forwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activity {
    /// Something happened to these paths.
    Paths(Vec<PathBuf>),
    /// Events were lost: every watched file may have changed.
    Lost,
}

/// Hands `activity` to the service without blocking. If the queue is full, the loss is
/// recorded in `lost` first, then reported with [`Activity::Lost`] if there is room by then;
/// otherwise the service, which still has events to take, finds the flag after taking one.
pub(crate) fn forward(events: &mpsc::Sender<Activity>, lost: &AtomicBool, activity: Activity) {
    if events.try_send(activity).is_err() {
        lost.store(true, Ordering::SeqCst);
        let _ = events.try_send(Activity::Lost);
    }
}

/// The watched files of the open buffers.
#[derive(Debug)]
pub struct Watches {
    watcher: Option<RecommendedWatcher>,
    events: mpsc::Sender<Activity>,
    lost: Arc<AtomicBool>,
    /// Each buffer's file as given, then its target if it is reached through a link.
    files: HashMap<BufferId, Vec<PathBuf>>,
    dirs: HashMap<PathBuf, usize>,
    /// The directories the file tree shows expanded, each with its number of watches.
    trees: HashMap<PathBuf, usize>,
}

impl Watches {
    /// Creates an empty set, and the receiver of its activity.
    #[must_use]
    pub fn new() -> (Self, mpsc::Receiver<Activity>) {
        Self::with_queue(EVENT_QUEUE)
    }

    fn with_queue(queue: usize) -> (Self, mpsc::Receiver<Activity>) {
        let (events, rx) = mpsc::channel(queue);
        (
            Self {
                watcher: None,
                events,
                lost: Arc::new(AtomicBool::new(false)),
                files: HashMap::new(),
                dirs: HashMap::new(),
                trees: HashMap::new(),
            },
            rx,
        )
    }

    fn watcher(&mut self) -> Option<&mut RecommendedWatcher> {
        if self.watcher.is_none() {
            let events = self.events.clone();
            let lost = Arc::clone(&self.lost);
            let created =
                notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    let activity = match event {
                        Ok(event) => Activity::Paths(event.paths),
                        Err(_) => Activity::Lost,
                    };
                    forward(&events, &lost, activity);
                });
            match created {
                Ok(watcher) => self.watcher = Some(watcher),
                Err(error) => tracing::warn!(%error, "could not watch files for changes"),
            }
        }
        self.watcher.as_mut()
    }

    /// Adds a watch of `file`'s directory, returning `false` if it could not be watched.
    fn watch_dir_of(&mut self, file: &Path) -> bool {
        let Some(dir) = file.parent().map(Path::to_path_buf) else {
            return false;
        };
        self.watch_dir(dir)
    }

    /// Adds a watch of `dir`, returning `false` if it could not be watched.
    fn watch_dir(&mut self, dir: PathBuf) -> bool {
        let count = self.dirs.get(&dir).copied().unwrap_or(0);
        if count == 0 {
            let Some(watcher) = self.watcher() else {
                return false;
            };
            if let Err(error) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
                tracing::debug!(dir = %dir.display(), %error, "could not watch a directory");
                return false;
            }
        }
        self.dirs.insert(dir, count + 1);
        true
    }

    fn unwatch_dir_of(&mut self, file: &Path) {
        let Some(dir) = file.parent().map(Path::to_path_buf) else {
            return;
        };
        self.unwatch_dir(dir);
    }

    fn unwatch_dir(&mut self, dir: PathBuf) {
        match self.dirs.get(&dir).copied() {
            Some(1) => {
                self.dirs.remove(&dir);
                if let Some(watcher) = self.watcher.as_mut() {
                    let _ = watcher.unwatch(&dir);
                }
            }
            Some(n) => {
                self.dirs.insert(dir, n - 1);
            }
            None => {}
        }
    }

    /// Watches a buffer's file.
    pub fn watch(&mut self, buffer: BufferId, file: PathBuf) {
        self.unwatch(buffer);
        if self.watch_dir_of(&file) {
            self.files.insert(buffer, vec![file]);
        }
    }

    /// Also watches `target`, the file that the buffer's file `file` leads to through links,
    /// if the buffer still watches `file`.
    pub fn follow(&mut self, buffer: BufferId, file: &Path, target: PathBuf) {
        let still = self.files.get(&buffer).is_some_and(|paths| {
            paths.first().is_some_and(|p| p == file) && !paths.contains(&target)
        });
        if still
            && self.watch_dir_of(&target)
            && let Some(paths) = self.files.get_mut(&buffer)
        {
            paths.push(target);
        }
    }

    /// Stops watching a buffer's file.
    pub fn unwatch(&mut self, buffer: BufferId) {
        let Some(paths) = self.files.remove(&buffer) else {
            return;
        };
        for path in &paths {
            self.unwatch_dir_of(path);
        }
    }

    /// Watches a directory the file tree shows expanded; each call needs an
    /// [`Watches::unwatch_directory`].
    pub fn watch_directory(&mut self, dir: PathBuf) {
        if self.watch_dir(dir.clone()) {
            *self.trees.entry(dir).or_insert(0) += 1;
        }
    }

    /// Stops one watch of a directory of the file tree.
    pub fn unwatch_directory(&mut self, dir: &Path) {
        match self.trees.get(dir).copied() {
            Some(1) => {
                self.trees.remove(dir);
            }
            Some(n) => {
                self.trees.insert(dir.to_path_buf(), n - 1);
            }
            None => return,
        }
        self.unwatch_dir(dir.to_path_buf());
    }

    /// Returns the directories of the file tree whose entries `activity` concerns: those
    /// holding a changed path, and changed paths that are such directories themselves.
    #[must_use]
    pub fn affected_directories(&self, activity: &Activity) -> HashSet<PathBuf> {
        match activity {
            Activity::Lost => self.trees.keys().cloned().collect(),
            Activity::Paths(changed) => changed
                .iter()
                .flat_map(|path| [path.parent().map(Path::to_path_buf), Some(path.clone())])
                .flatten()
                .filter(|dir| self.trees.contains_key(dir))
                .collect(),
        }
    }

    /// Returns `true`, once, if events were dropped since the last call: every watched file
    /// may have changed.
    pub fn take_lost(&self) -> bool {
        self.lost.swap(false, Ordering::SeqCst)
    }

    /// Returns the buffers whose files `activity` concerns.
    #[must_use]
    pub fn affected(&self, activity: &Activity) -> HashSet<BufferId> {
        match activity {
            Activity::Lost => self.files.keys().copied().collect(),
            Activity::Paths(changed) => self
                .files
                .iter()
                .filter(|(_, paths)| changed.iter().any(|c| paths.contains(c)))
                .map(|(buffer, _)| *buffer)
                .collect(),
        }
    }
}

/// Returns the file that `file` leads to through symbolic links, if that is another path. A
/// file that does not exist yet is found through its directory.
pub async fn link_target(file: &Path) -> Option<PathBuf> {
    let target = match tokio::fs::canonicalize(file).await {
        Ok(target) => target,
        Err(_) => {
            let name = file.file_name()?;
            tokio::fs::canonicalize(file.parent()?)
                .await
                .ok()?
                .join(name)
        }
    };
    (target != file).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn a_file_replaced_by_rename_is_noticed() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let file = root.join("watched.txt");
        std::fs::write(&file, "one")?;
        let (mut watches, mut rx) = Watches::new();
        let buffer = BufferId::default();
        watches.watch(buffer, file.clone());
        let temp = root.join("new.tmp");
        std::fs::write(&temp, "two")?;
        std::fs::rename(&temp, &file)?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let activity = tokio::time::timeout_at(deadline, rx.recv())
                .await?
                .ok_or("the watcher stopped")?;
            if watches.affected(&activity).contains(&buffer) {
                break;
            }
        }
        // Other files in the directory do not concern the buffer.
        let unrelated = Activity::Paths(vec![root.join("other.txt")]);
        assert!(watches.affected(&unrelated).is_empty());
        watches.unwatch(buffer);
        assert!(watches.affected(&Activity::Lost).is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn a_file_created_in_a_watched_directory_is_reported()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let (mut watches, mut rx) = Watches::new();
        watches.watch_directory(root.clone());
        std::fs::write(root.join("new.txt"), "x")?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let activity = tokio::time::timeout_at(deadline, rx.recv())
                .await?
                .ok_or("the watcher stopped")?;
            if watches.affected_directories(&activity).contains(&root) {
                break;
            }
        }
        let unrelated = Activity::Paths(vec![PathBuf::from("/elsewhere/x")]);
        assert!(watches.affected_directories(&unrelated).is_empty());
        watches.unwatch_directory(&root);
        assert!(watches.affected_directories(&Activity::Lost).is_empty());
        assert!(watches.dirs.is_empty(), "the watch is gone");
        Ok(())
    }

    #[test]
    fn events_dropped_by_a_full_queue_are_reported_as_lost() {
        // Regression: when the queue was full, the `Lost` sent after a dropped event was
        // dropped too, and the change was never noticed.
        let (mut watches, mut rx) = Watches::with_queue(1);
        let buffer = BufferId::default();
        watches.files.insert(buffer, vec![PathBuf::from("/a/file")]);
        let events = watches.events.clone();
        forward(
            &events,
            &watches.lost,
            Activity::Paths(vec![PathBuf::from("/x")]),
        );
        forward(
            &events,
            &watches.lost,
            Activity::Paths(vec![PathBuf::from("/a/file")]),
        );
        let first = rx.try_recv().expect("the first event is queued");
        assert!(watches.affected(&first).is_empty());
        assert!(rx.try_recv().is_err(), "the second was dropped");
        assert!(watches.take_lost(), "the loss is recorded");
        assert!(!watches.take_lost(), "and taken once");
        // With room in the queue, the loss is also sent.
        forward(
            &events,
            &watches.lost,
            Activity::Paths(vec![PathBuf::from("/y")]),
        );
        forward(
            &events,
            &watches.lost,
            Activity::Paths(vec![PathBuf::from("/z")]),
        );
        assert!(rx.try_recv().is_ok());
        assert!(watches.take_lost());
        watches.files.clear();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_reached_through_a_link_is_watched_at_its_target()
    -> Result<(), Box<dyn std::error::Error>> {
        // Regression: only the link's directory was watched, so changes to the target in
        // another directory went unnoticed.
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        std::fs::create_dir(root.join("real"))?;
        std::fs::create_dir(root.join("links"))?;
        let target = root.join("real/notes.txt");
        std::fs::write(&target, "one")?;
        let link = root.join("links/notes.txt");
        std::os::unix::fs::symlink(&target, &link)?;
        assert_eq!(link_target(&link).await, Some(target.clone()));
        assert_eq!(link_target(&target).await, None, "not a link");
        let (mut watches, mut rx) = Watches::new();
        let buffer = BufferId::default();
        watches.watch(buffer, link.clone());
        watches.follow(buffer, &link, target.clone());
        std::fs::write(&target, "two")?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let activity = tokio::time::timeout_at(deadline, rx.recv())
                .await?
                .ok_or("the watcher stopped")?;
            if watches.affected(&activity).contains(&buffer) {
                break;
            }
        }
        // A target found after the buffer stopped watching the file is not followed.
        watches.unwatch(buffer);
        watches.follow(buffer, &link, target);
        assert!(watches.affected(&Activity::Lost).is_empty());
        assert!(
            watches.dirs.is_empty(),
            "every directory watch was released"
        );
        Ok(())
    }
}
