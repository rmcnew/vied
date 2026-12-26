//! The recovery registry (design §5.7).
//!
//! The panic hook and the signal task cannot reach the editor, which lives on the event loop's
//! task. After every batch of events the loop publishes each changed buffer's text (an O(1)
//! rope clone) and journal sequence number here, and the journal writer records where each
//! buffer's recovery data lives. On a crash or a termination signal, final snapshots are
//! written from the registry.
//!
//! The lock is a `std::sync::Mutex`, held only for a publish, for the writer's rename of a
//! snapshot, or while final snapshots are written. Final snapshots only try the lock: a lock
//! that is held is not waited for (the journals cover what the snapshots would have), and a
//! poisoned one still gives its data.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};

use super::format::SnapshotInfo;
use super::store;
use crate::core::buffer::BufferId;
use crate::core::text::Text;

#[derive(Debug)]
struct Entry {
    text: Text,
    seq: u64,
    /// Where the buffer's recovery data lives, once the writer has written a snapshot.
    owner: Option<Owner>,
    /// The sequence number of the snapshot on disk.
    disk_seq: u64,
}

#[derive(Debug)]
struct Owner {
    dir: PathBuf,
    info: SnapshotInfo,
}

type Entries = HashMap<BufferId, Entry>;

/// What [`RecoveryRegistry::write_final_snapshots`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FinalSnapshots {
    /// Snapshots written.
    pub written: usize,
    /// Snapshots that could not be written.
    pub failed: usize,
    /// The registry was locked, so nothing was written.
    pub busy: bool,
}

/// The latest text of each buffer with recovery data, shared with the panic hook and the
/// signal task.
///
/// # Examples
///
/// ```
/// use guru::core::buffer::BufferId;
/// use guru::core::text::Text;
/// use guru::persist::RecoveryRegistry;
///
/// let registry = RecoveryRegistry::new();
/// registry.publish(BufferId::default(), &Text::from("draft"), 1);
/// // No recovery data was written for the buffer yet, so there is nothing to snapshot.
/// assert_eq!(registry.write_final_snapshots().written, 0);
/// ```
#[derive(Debug, Clone, Default)]
pub struct RecoveryRegistry {
    inner: Arc<Mutex<Entries>>,
}

impl RecoveryRegistry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Waits for the lock; a poisoned lock still gives its data. Only the journal writer
    /// waits, and only for a publish or another short critical section.
    fn lock(&self) -> MutexGuard<'_, Entries> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records a buffer's latest text, after the transactions up to `seq`. Never waits: if the
    /// lock is held, the update is skipped, and a final snapshot then holds an older text that
    /// the journal completes.
    pub fn publish(&self, buffer: BufferId, text: &Text, seq: u64) {
        let mut entries = match self.inner.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return,
        };
        let entry = entries.entry(buffer).or_insert_with(|| Entry {
            text: text.clone(),
            seq,
            owner: None,
            disk_seq: 0,
        });
        if seq >= entry.seq {
            entry.text = text.clone();
            entry.seq = seq;
        }
    }

    /// Renames a snapshot of the transactions up to `seq` into place in `dir` with `rename`,
    /// unless a newer final snapshot is already there, and records `dir` as the buffer's
    /// recovery directory. Returns `false` if the snapshot was not needed.
    ///
    /// # Errors
    ///
    /// Returns the error of `rename`.
    pub(crate) fn commit(
        &self,
        buffer: BufferId,
        dir: &Path,
        info: &SnapshotInfo,
        (seq, text): (u64, &Text),
        rename: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<bool> {
        let mut entries = self.lock();
        let entry = entries.entry(buffer).or_insert_with(|| Entry {
            text: text.clone(),
            seq,
            owner: None,
            disk_seq: 0,
        });
        let same_dir = entry.owner.as_ref().is_some_and(|owner| owner.dir == dir);
        if same_dir && entry.disk_seq > seq {
            return Ok(false);
        }
        rename()?;
        entry.disk_seq = seq;
        entry.owner = Some(Owner {
            dir: dir.to_path_buf(),
            info: info.clone(),
        });
        if seq >= entry.seq {
            entry.text = text.clone();
            entry.seq = seq;
        }
        Ok(true)
    }

    /// Forgets a buffer: its recovery data is being removed.
    pub(crate) fn disown(&self, buffer: BufferId) {
        self.lock().remove(&buffer);
    }

    /// Writes a final snapshot for every buffer whose latest text is newer than its snapshot
    /// on disk. Never waits for the lock, and never panics; I/O errors are counted, not
    /// reported, because this runs in the panic hook and on termination signals.
    #[must_use]
    pub fn write_final_snapshots(&self) -> FinalSnapshots {
        let mut entries = match self.inner.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                return FinalSnapshots {
                    busy: true,
                    ..FinalSnapshots::default()
                };
            }
        };
        let mut outcome = FinalSnapshots::default();
        for entry in entries.values_mut() {
            let Some(owner) = &entry.owner else {
                continue;
            };
            if entry.seq <= entry.disk_seq {
                continue;
            }
            let written = store::write_snapshot(
                &owner.dir,
                store::FINAL_TMP,
                &owner.info,
                entry.seq,
                &entry.text,
            )
            .and_then(|tmp| store::commit_snapshot(&owner.dir, &tmp))
            .and_then(|()| store::sync_dir(&owner.dir));
            match written {
                Ok(()) => {
                    entry.disk_seq = entry.seq;
                    outcome.written += 1;
                }
                Err(_) => outcome.failed += 1,
            }
        }
        outcome
    }

    /// Holds the lock, for tests of a busy registry.
    #[cfg(test)]
    fn hold(&self) -> MutexGuard<'_, Entries> {
        self.lock()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::location::{EnvPath, Location};
    use crate::persist::format::read_snapshot;

    fn info() -> SnapshotInfo {
        SnapshotInfo {
            location: Location::local(EnvPath::new("/home/a/notes").expect("path")),
            fingerprint: None,
            pid: 1,
            host: "box".to_string(),
        }
    }

    /// A registry whose buffer owns `dir`, with a snapshot of "v1" (seq 1) on disk and "v2"
    /// (seq 2) published.
    fn owned(dir: &Path) -> io::Result<RecoveryRegistry> {
        let registry = RecoveryRegistry::new();
        let buffer = BufferId::default();
        let _lock = store::lock(dir)?;
        let text = Text::from("v1");
        let tmp = store::write_snapshot(dir, store::SNAPSHOT_TMP, &info(), 1, &text)?;
        registry.commit(buffer, dir, &info(), (1, &text), || {
            store::commit_snapshot(dir, &tmp)
        })?;
        registry.publish(buffer, &Text::from("v2"), 2);
        Ok(registry)
    }

    fn on_disk(dir: &Path) -> Result<(u64, String), Box<dyn std::error::Error>> {
        let (header, text) = read_snapshot(&store::read(&dir.join(store::SNAPSHOT), u64::MAX)?)?;
        Ok((header.seq, text.contents()))
    }

    #[test]
    fn final_snapshots_hold_the_latest_published_text() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("data");
        let registry = owned(&dir)?;
        let outcome = registry.write_final_snapshots();
        assert_eq!((outcome.written, outcome.failed), (1, 0));
        assert_eq!(on_disk(&dir)?, (2, "v2".to_string()));
        // Nothing newer: nothing written.
        assert_eq!(registry.write_final_snapshots().written, 0);
        Ok(())
    }

    #[test]
    fn a_poisoned_lock_still_gives_its_data() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("data");
        let registry = owned(&dir)?;
        let shared = registry.clone();
        let poisoner = std::thread::spawn(move || {
            let _guard = shared.hold();
            panic!("poison the registry");
        });
        assert!(poisoner.join().is_err());
        assert!(registry.inner.is_poisoned());
        assert_eq!(registry.write_final_snapshots().written, 1);
        assert_eq!(on_disk(&dir)?, (2, "v2".to_string()));
        Ok(())
    }

    #[test]
    fn a_held_lock_is_not_waited_for() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("data");
        let registry = owned(&dir)?;
        let guard = registry.hold();
        let outcome = registry.write_final_snapshots();
        assert!(outcome.busy);
        assert_eq!(outcome.written, 0);
        // Publishing does not wait either.
        registry.publish(BufferId::default(), &Text::from("v3"), 3);
        drop(guard);
        assert_eq!(on_disk(&dir)?, (1, "v1".to_string()));
        assert_eq!(registry.write_final_snapshots().written, 1);
        assert_eq!(on_disk(&dir)?, (2, "v2".to_string()));
        Ok(())
    }

    #[test]
    fn an_older_snapshot_never_replaces_a_newer_final_one() -> Result<(), Box<dyn std::error::Error>>
    {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("data");
        let registry = owned(&dir)?;
        assert_eq!(registry.write_final_snapshots().written, 1);
        // The writer was compacting at seq 1 meanwhile; its rename is refused.
        let stale =
            store::write_snapshot(&dir, store::SNAPSHOT_TMP, &info(), 1, &Text::from("v1"))?;
        let committed = registry.commit(
            BufferId::default(),
            &dir,
            &info(),
            (1, &Text::from("v1")),
            || store::commit_snapshot(&dir, &stale),
        )?;
        assert!(!committed);
        assert_eq!(on_disk(&dir)?, (2, "v2".to_string()));
        Ok(())
    }
}
