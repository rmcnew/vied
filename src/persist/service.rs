//! The journal writer (design §5.7, Q14).
//!
//! One thread writes the recovery data of every buffer. It runs on a thread of its own because
//! everything it does blocks (`write(2)`, `fsync`, `flock`), and so that the order of requests
//! is the order of edits. For each buffer it:
//!
//! - writes a snapshot of the text on the buffer's first journal batch, after which it holds
//!   the lock on the buffer's recovery directory (G8);
//! - appends each batch's records to the journal with one `write(2)` as soon as it arrives,
//!   and `fsync`s the journals after `journal_sync_ms` without requests;
//! - compacts (writes a new snapshot and empties the journal) when the journal reaches its size
//!   or record limit, when records were lost to a full queue, when the file was read or written
//!   again, or after a failed write;
//! - answers requests to find recovery data, replaying the journal onto the snapshot;
//! - removes the data when the buffer is saved or its changes are discarded, and removes all of
//!   its own data on a clean exit.
//!
//! A failure is reported as a [`ServiceMessage::RecoveryStatus`] problem, and success after it
//! as a status without one, so the editor can mark the buffer unprotected meanwhile.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use super::format::{self, SnapshotInfo, location_key, read_snapshot, replay};
use super::registry::RecoveryRegistry;
use super::store::{self, DirLock};
use crate::core::buffer::{BufferId, Fingerprint};
use crate::core::event::{FoundRecovery, JournalBatch, ServiceMessage, UndoLoad, UndoSave};
use crate::core::location::Location;

/// How many requests may wait for the writer.
pub const QUEUE: usize = 1024;

/// A request for the journal writer.
#[derive(Debug, Clone, PartialEq)]
pub enum PersistRequest {
    /// Journal a buffer's transactions.
    Journal(Box<JournalBatch>),
    /// Look for recovery data; the answer is [`ServiceMessage::RecoveryFound`].
    Find {
        /// The buffer.
        buffer: BufferId,
        /// Its file.
        location: Location,
        /// The user asked for recovery.
        explicit: bool,
        /// The file is on the persistence skip list.
        skip_listed: bool,
    },
    /// Write a file's undo file (plan M9.1).
    SaveUndo(Box<UndoSave>),
    /// Read a file's undo file; the answer is [`ServiceMessage::UndoRead`].
    LoadUndo(Box<UndoLoad>),
    /// Remove a buffer's recovery data.
    Remove {
        /// The buffer.
        buffer: BufferId,
        /// Also remove data found from another session.
        found: bool,
    },
    /// Flush the journals and stop. A clean exit removes this session's recovery data.
    Shutdown {
        /// guru is exiting normally.
        clean: bool,
    },
}

/// Where the journal writer keeps recovery data and when it syncs and compacts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistConfig {
    /// `$XDG_STATE_HOME/guru/recovery`, if it could be created.
    pub recovery_dir: Option<PathBuf>,
    /// `$XDG_STATE_HOME/guru/undo`, for undo files (plan M9.1); `None` turns them off, as
    /// `--clean` does. Created when the first undo file is written.
    pub undo_dir: Option<PathBuf>,
    /// `$XDG_RUNTIME_DIR/guru/recovery`, for files on the skip list; `None` where there is no
    /// runtime directory, which turns recovery off for those files.
    pub runtime_recovery_dir: Option<PathBuf>,
    /// How long the writer waits without requests before it `fsync`s the journals
    /// (`[files] journal_sync_ms`).
    pub sync_after: Duration,
    /// The journal size that triggers compaction.
    pub compact_bytes: u64,
    /// The number of journal records that triggers compaction.
    pub compact_records: u64,
    /// This process's ID, stored in snapshots.
    pub pid: u32,
    /// This host's name, stored in snapshots.
    pub host: String,
    /// The largest snapshot or journal read, in bytes; larger recovery data is reported
    /// rather than read.
    pub max_read: u64,
}

/// The default `[files] journal_sync_ms` (Q14).
pub const DEFAULT_SYNC_MS: u64 = 1000;
/// The default journal size that triggers compaction (Q14).
pub const DEFAULT_COMPACT_BYTES: u64 = 1024 * 1024;
/// The default number of records that triggers compaction (Q14).
pub const DEFAULT_COMPACT_RECORDS: u64 = 10_000;
/// The default largest recovery file read: four times the default largest file guru reads,
/// which leaves room for text that grew or was converted from a smaller encoding.
pub const DEFAULT_MAX_READ: u64 = crate::files::DEFAULT_MAX_FILE_SIZE.saturating_mul(4);

impl Default for PersistConfig {
    fn default() -> Self {
        Self {
            recovery_dir: None,
            undo_dir: None,
            runtime_recovery_dir: None,
            sync_after: Duration::from_millis(DEFAULT_SYNC_MS),
            compact_bytes: DEFAULT_COMPACT_BYTES,
            compact_records: DEFAULT_COMPACT_RECORDS,
            pid: std::process::id(),
            host: host_name(),
            max_read: DEFAULT_MAX_READ,
        }
    }
}

/// This machine's host name.
#[must_use]
pub fn host_name() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}

/// Why a buffer's edits are not protected.
#[derive(Debug, thiserror::Error)]
pub enum PersistError {
    /// The state directory's recovery directory could not be created.
    #[error("there is no directory for recovery data")]
    NoRecoveryDir,
    /// The file is on the skip list and the system has no runtime directory.
    #[error(
        "recovery is off for files in temporary directories, because there is no runtime \
         directory"
    )]
    NoRuntimeDir,
    /// Another guru holds the lock on the recovery data.
    #[error("another guru ({owner}) is editing the file")]
    InUse {
        /// The other process, as its snapshot names it.
        owner: String,
    },
    /// Reading or writing failed.
    #[error("could not {action}: {source}")]
    Io {
        /// What was being done.
        action: &'static str,
        /// The cause.
        #[source]
        source: io::Error,
    },
    /// A record could not be encoded.
    #[error(transparent)]
    Format(#[from] format::FormatError),
}

impl PersistError {
    /// Returns `false` for a lasting condition that is reported once, not after every batch.
    fn repeats(&self) -> bool {
        !matches!(self, Self::NoRuntimeDir | Self::NoRecoveryDir)
    }
}

fn io_error(action: &'static str) -> impl FnOnce(io::Error) -> PersistError {
    move |source| PersistError::Io { action, source }
}

/// Starts the journal writer on a thread of its own. Returns the sender for its requests and a
/// receiver that resolves when the thread has finished.
///
/// # Errors
///
/// Returns the I/O error if the thread could not be started.
pub fn spawn(
    config: PersistConfig,
    registry: RecoveryRegistry,
    replies: mpsc::Sender<ServiceMessage>,
) -> io::Result<(std_mpsc::SyncSender<PersistRequest>, oneshot::Receiver<()>)> {
    let (sender, requests) = std_mpsc::sync_channel(QUEUE);
    let (done_tx, done) = oneshot::channel();
    std::thread::Builder::new()
        .name("guru-journal".to_string())
        .spawn(move || {
            Writer::new(config, registry, replies).run(&requests);
            let _ = done_tx.send(());
        })?;
    Ok((sender, done))
}

/// A buffer's recovery directory, while this process holds its lock.
#[derive(Debug)]
struct Data {
    dir: PathBuf,
    _lock: DirLock,
    /// This session's journal; `None` while the directory holds data found from another
    /// session, which the buffer's first change replaces.
    journal: Option<Journal>,
}

#[derive(Debug)]
struct Journal {
    file: File,
    /// The sequence number of the last record on disk.
    seq: u64,
    bytes: u64,
    records: u64,
    /// Appended to since the last `fsync`.
    dirty: bool,
    /// A write failed, so the journal may end in a torn record: the next batch starts a new
    /// snapshot.
    broken: bool,
    location: Location,
    fingerprint: Option<Fingerprint>,
}

struct Writer {
    config: PersistConfig,
    registry: RecoveryRegistry,
    replies: mpsc::Sender<ServiceMessage>,
    data: HashMap<BufferId, Data>,
    /// Buffers whose last batch failed.
    problems: HashSet<BufferId>,
}

impl Writer {
    fn new(
        config: PersistConfig,
        registry: RecoveryRegistry,
        replies: mpsc::Sender<ServiceMessage>,
    ) -> Self {
        Self {
            config,
            registry,
            replies,
            data: HashMap::new(),
            problems: HashSet::new(),
        }
    }

    fn run(mut self, requests: &std_mpsc::Receiver<PersistRequest>) {
        loop {
            let dirty = self
                .data
                .values()
                .any(|d| d.journal.as_ref().is_some_and(|j| j.dirty));
            let request = if dirty {
                match requests.recv_timeout(self.config.sync_after) {
                    Ok(request) => request,
                    Err(std_mpsc::RecvTimeoutError::Timeout) => {
                        self.sync();
                        continue;
                    }
                    Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match requests.recv() {
                    Ok(request) => request,
                    Err(_) => break,
                }
            };
            match request {
                PersistRequest::Journal(batch) => self.journal(&batch),
                PersistRequest::Find {
                    buffer,
                    location,
                    explicit,
                    skip_listed,
                } => {
                    let found = self.find(buffer, &location, skip_listed).map(Box::new);
                    self.reply(ServiceMessage::RecoveryFound {
                        buffer,
                        explicit,
                        found,
                    });
                }
                PersistRequest::SaveUndo(save) => self.save_undo(&save),
                PersistRequest::LoadUndo(load) => self.load_undo(&load),
                PersistRequest::Remove { buffer, found } => self.remove(buffer, found),
                PersistRequest::Shutdown { clean } => {
                    self.shutdown(clean);
                    return;
                }
            }
        }
        // The editor stopped without saying how: keep the data.
        self.shutdown(false);
    }

    fn reply(&self, message: ServiceMessage) {
        // The event loop always drains its channel; once it is gone nobody is listening.
        let _ = self.replies.blocking_send(message);
    }

    fn save_undo(&self, save: &UndoSave) {
        let Some(dir) = &self.config.undo_dir else {
            return;
        };
        if let Err(error) = super::undo::save(dir, save, super::undo::UNDO_FILE_LIMIT) {
            // The file itself was written; only its history is not kept.
            tracing::warn!(path = %save.location, %error, "could not write an undo file");
        }
    }

    fn load_undo(&self, load: &UndoLoad) {
        let result = match &self.config.undo_dir {
            Some(dir) => super::undo::load(dir, load, super::undo::UNDO_FILE_LIMIT),
            None => crate::core::event::UndoRead::None,
        };
        self.reply(ServiceMessage::UndoRead {
            buffer: load.buffer,
            revision: load.revision,
            result,
        });
    }

    fn root(&self, skip_listed: bool) -> Result<&Path, PersistError> {
        if skip_listed {
            self.config
                .runtime_recovery_dir
                .as_deref()
                .ok_or(PersistError::NoRuntimeDir)
        } else {
            self.config
                .recovery_dir
                .as_deref()
                .ok_or(PersistError::NoRecoveryDir)
        }
    }

    fn journal(&mut self, batch: &JournalBatch) {
        match self.append(batch) {
            Ok(()) => {
                if self.problems.remove(&batch.buffer) || batch.resync {
                    self.reply(ServiceMessage::RecoveryStatus {
                        buffer: batch.buffer,
                        problem: None,
                    });
                }
            }
            Err(error) => {
                tracing::warn!(buffer = ?batch.buffer, %error, "could not journal edits");
                let first = self.problems.insert(batch.buffer);
                if first || error.repeats() {
                    self.reply(ServiceMessage::RecoveryStatus {
                        buffer: batch.buffer,
                        problem: Some(error.to_string()),
                    });
                }
            }
        }
    }

    /// Appends a batch's records, or writes a new snapshot when the journal cannot continue.
    fn append(&mut self, batch: &JournalBatch) -> Result<(), PersistError> {
        let config = &self.config;
        let journal = self
            .data
            .get_mut(&batch.buffer)
            .and_then(|data| data.journal.as_mut())
            .filter(|journal| {
                !journal.broken
                    && !batch.resync
                    && journal.location == batch.location
                    && journal.fingerprint == batch.fingerprint
                    && batch
                        .records
                        .first()
                        .is_none_or(|first| first.seq <= journal.seq.saturating_add(1))
            });
        let Some(journal) = journal else {
            return self.snapshot(batch);
        };
        let mut out = Vec::new();
        let mut count = 0u64;
        for record in batch.records.iter().filter(|r| r.seq > journal.seq) {
            format::encode_record(&mut out, record)?;
            count += 1;
        }
        if let Err(error) = journal.file.write_all(&out) {
            journal.broken = true;
            return Err(io_error("append to the journal")(error));
        }
        journal.bytes = journal
            .bytes
            .saturating_add(u64::try_from(out.len()).unwrap_or(u64::MAX));
        journal.records = journal.records.saturating_add(count);
        journal.seq = journal.seq.max(batch.seq);
        journal.dirty = true;
        if journal.bytes >= config.compact_bytes || journal.records >= config.compact_records {
            return self.snapshot(batch);
        }
        Ok(())
    }

    /// Takes the lock on `dir` for `buffer`, first letting go of data elsewhere (the buffer's
    /// file was renamed).
    fn claim(&mut self, buffer: BufferId, dir: &Path) -> Result<&mut Data, PersistError> {
        if self.data.get(&buffer).is_some_and(|data| data.dir != dir) {
            self.forget(buffer, false);
        }
        match self.data.entry(buffer) {
            std::collections::hash_map::Entry::Occupied(entry) => Ok(entry.into_mut()),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let lock = store::lock(dir)
                    .map_err(io_error("lock the recovery data"))?
                    .ok_or_else(|| in_use(dir))?;
                Ok(entry.insert(Data {
                    dir: dir.to_path_buf(),
                    _lock: lock,
                    journal: None,
                }))
            }
        }
    }

    /// Writes a snapshot of the batch's text and starts an empty journal after it.
    fn snapshot(&mut self, batch: &JournalBatch) -> Result<(), PersistError> {
        let dir = self
            .root(batch.skip_listed)?
            .join(location_key(&batch.location));
        let info = SnapshotInfo {
            location: batch.location.clone(),
            fingerprint: batch.fingerprint,
            pid: self.config.pid,
            host: self.config.host.clone(),
        };
        let registry = self.registry.clone();
        let data = self.claim(batch.buffer, &dir)?;
        let journal = match &mut data.journal {
            Some(journal) => journal,
            None => {
                // Data from another session: its records may have any sequence numbers, so its
                // journal is emptied, durably, before the new snapshot appears.
                let file = store::open_journal(&dir).map_err(io_error("open the journal"))?;
                file.set_len(0)
                    .and_then(|()| file.sync_all())
                    .map_err(io_error("empty the journal"))?;
                data.journal.insert(Journal {
                    file,
                    seq: 0,
                    bytes: 0,
                    records: 0,
                    dirty: false,
                    broken: true,
                    location: batch.location.clone(),
                    fingerprint: batch.fingerprint,
                })
            }
        };
        // Until the new snapshot is in place, the journal on disk does not match it.
        journal.broken = true;
        let tmp = store::write_snapshot(&dir, store::SNAPSHOT_TMP, &info, batch.seq, &batch.text)
            .map_err(io_error("write a snapshot"))?;
        registry
            .commit(batch.buffer, &dir, &info, (batch.seq, &batch.text), || {
                store::commit_snapshot(&dir, &tmp)
            })
            .map_err(io_error("write a snapshot"))?;
        // The journal's records are all in the snapshot now; any left by a crash before this
        // point are skipped on replay because their sequence numbers are not newer.
        journal
            .file
            .set_len(0)
            .map_err(io_error("empty the journal"))?;
        store::sync_dir(&dir).map_err(io_error("write a snapshot"))?;
        journal.seq = batch.seq;
        journal.bytes = 0;
        journal.records = 0;
        journal.dirty = false;
        journal.broken = false;
        journal.location = batch.location.clone();
        journal.fingerprint = batch.fingerprint;
        Ok(())
    }

    /// `fsync`s every journal written since the last sync.
    fn sync(&mut self) {
        let mut failed = Vec::new();
        for (buffer, data) in &mut self.data {
            let Some(journal) = data.journal.as_mut().filter(|j| j.dirty) else {
                continue;
            };
            journal.dirty = false;
            if let Err(error) = journal.file.sync_data() {
                tracing::warn!(%error, "could not flush a journal");
                journal.broken = true;
                failed.push((*buffer, io_error("flush the journal")(error)));
            }
        }
        for (buffer, error) in failed {
            self.problems.insert(buffer);
            self.reply(ServiceMessage::RecoveryStatus {
                buffer,
                problem: Some(error.to_string()),
            });
        }
    }

    /// Answers a request for recovery data. Abandoned data is locked for this buffer, so that
    /// another instance sees it in use and the buffer's first change replaces it.
    fn find(
        &mut self,
        buffer: BufferId,
        location: &Location,
        skip_listed: bool,
    ) -> Option<FoundRecovery> {
        let dir = self.root(skip_listed).ok()?.join(location_key(location));
        let held = self.data.get(&buffer).filter(|data| data.dir == dir);
        if held.is_some_and(|data| data.journal.is_some()) {
            // This session's own data.
            return None;
        }
        if !store::has_snapshot(&dir) {
            return None;
        }
        // A lock this buffer already holds is kept: a second `flock` from this process would
        // see the data as in use.
        if held.is_none()
            && let Err(answer) = self.lock_found(buffer, &dir)
        {
            return Some(*answer);
        }
        let snapshot = match store::read(&dir.join(store::SNAPSHOT), self.config.max_read) {
            Ok(bytes) => bytes,
            Err(error) => return Some(problem(format!("could not read it: {error}"))),
        };
        let (header, text) = match read_snapshot(&snapshot) {
            Ok(read) => read,
            Err(error) => return Some(problem(error.to_string())),
        };
        if header.location().as_ref() != Some(location) {
            return Some(problem("it belongs to another file".to_string()));
        }
        let journal = match store::read(&dir.join(store::JOURNAL), self.config.max_read) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Some(problem(format!("could not read its journal: {error}"))),
        };
        let replayed = replay(text, header.seq, &journal);
        Some(FoundRecovery {
            pid: header.pid,
            host: header.host,
            in_use: false,
            text: Some(replayed.text),
            fingerprint: header.fingerprint.map(|f| f.to_fingerprint()),
            lost: replayed.lost,
            problem: None,
        })
    }

    /// Takes the lock on abandoned data for `buffer`. Returns what to answer instead when the
    /// data is in use or cannot be locked.
    fn lock_found(&mut self, buffer: BufferId, dir: &Path) -> Result<(), Box<FoundRecovery>> {
        let lock = match store::lock(dir) {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                let header = store::read_header(dir).ok();
                return Err(Box::new(FoundRecovery {
                    pid: header.as_ref().map_or(0, |h| h.pid),
                    host: header.as_ref().map_or_else(String::new, |h| h.host.clone()),
                    in_use: true,
                    text: None,
                    fingerprint: header
                        .and_then(|h| h.fingerprint)
                        .map(|f| f.to_fingerprint()),
                    lost: None,
                    problem: None,
                }));
            }
            Err(error) => return Err(Box::new(problem(format!("could not lock it: {error}")))),
        };
        if self.data.contains_key(&buffer) {
            self.forget(buffer, false);
        }
        self.data.insert(
            buffer,
            Data {
                dir: dir.to_path_buf(),
                _lock: lock,
                journal: None,
            },
        );
        Ok(())
    }

    fn remove(&mut self, buffer: BufferId, found: bool) {
        let ours = self
            .data
            .get(&buffer)
            .is_some_and(|data| data.journal.is_some());
        if ours || found {
            self.forget(buffer, true);
        }
        self.registry.disown(buffer);
        if self.problems.remove(&buffer) {
            self.reply(ServiceMessage::RecoveryStatus {
                buffer,
                problem: None,
            });
        }
    }

    /// Lets go of a buffer's data, removing it from disk if `delete` is set or it is this
    /// session's own.
    fn forget(&mut self, buffer: BufferId, delete: bool) {
        let Some(data) = self.data.remove(&buffer) else {
            return;
        };
        if delete || data.journal.is_some() {
            // Forgotten first, so that no final snapshot recreates what is being removed.
            self.registry.disown(buffer);
            if let Err(error) = store::remove(&data.dir) {
                tracing::warn!(%error, "could not remove recovery data");
            }
        }
    }

    fn shutdown(&mut self, clean: bool) {
        self.sync();
        if clean {
            let buffers: Vec<BufferId> = self.data.keys().copied().collect();
            for buffer in buffers {
                // Data found from another session and never replaced stays.
                self.forget(buffer, false);
            }
        }
        // Dropping the data releases the locks.
        self.data.clear();
    }
}

fn in_use(dir: &Path) -> PersistError {
    let owner = store::read_header(dir).map_or_else(
        |_| "another process".to_string(),
        |header| format!("process {} on host {}", header.pid, header.host),
    );
    PersistError::InUse { owner }
}

fn problem(problem: String) -> FoundRecovery {
    FoundRecovery {
        pid: 0,
        host: String::new(),
        in_use: false,
        text: None,
        fingerprint: None,
        lost: None,
        problem: Some(problem),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::event::JournalRecord;
    use crate::core::location::EnvPath;
    use crate::core::text::{ByteIdx, Edit, Text, Transaction};
    use crate::persist::format::read_header;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn location(name: &str) -> Location {
        Location::local(EnvPath::new(format!("/home/a/{name}")).expect("path"))
    }

    fn config(root: &Path) -> PersistConfig {
        PersistConfig {
            recovery_dir: Some(root.join("state")),
            runtime_recovery_dir: Some(root.join("runtime")),
            sync_after: Duration::from_millis(5),
            pid: 4242,
            host: "here".to_string(),
            ..PersistConfig::default()
        }
    }

    /// One running journal writer.
    struct Session {
        requests: std_mpsc::SyncSender<PersistRequest>,
        replies: mpsc::Receiver<ServiceMessage>,
        done: oneshot::Receiver<()>,
    }

    impl Session {
        fn start(config: PersistConfig) -> Self {
            for dir in [&config.recovery_dir, &config.runtime_recovery_dir]
                .into_iter()
                .flatten()
            {
                let _ = std::fs::create_dir_all(dir);
            }
            let (replies_tx, replies) = mpsc::channel(64);
            let (requests, done) =
                spawn(config, RecoveryRegistry::new(), replies_tx).expect("thread starts");
            Self {
                requests,
                replies,
                done,
            }
        }

        fn send(&self, request: PersistRequest) {
            self.requests.send(request).expect("writer runs");
        }

        /// Asks for recovery data and returns the answer; every earlier request has been
        /// handled by then. Status messages on the way are collected in `statuses`.
        fn find(
            &mut self,
            buffer: BufferId,
            name: &str,
            skip_listed: bool,
            statuses: &mut Vec<Option<String>>,
        ) -> Option<Box<FoundRecovery>> {
            self.send(PersistRequest::Find {
                buffer,
                location: location(name),
                explicit: false,
                skip_listed,
            });
            loop {
                match self.replies.blocking_recv().expect("a reply") {
                    ServiceMessage::RecoveryFound { found, .. } => return found,
                    ServiceMessage::RecoveryStatus { problem, .. } => statuses.push(problem),
                    other => panic!("unexpected {other:?}"),
                }
            }
        }

        /// Ends the session: cleanly, or as a crash would (the queue closes unannounced).
        fn end(self, clean: Option<bool>) {
            if let Some(clean) = clean {
                self.send(PersistRequest::Shutdown { clean });
            }
            drop(self.requests);
            let _ = self.done.blocking_recv();
        }
    }

    /// A buffer being edited: each call applies one transaction and returns its batch.
    struct Editing {
        buffer: BufferId,
        name: &'static str,
        text: Text,
        seq: u64,
        skip_listed: bool,
    }

    impl Editing {
        fn new(name: &'static str, text: &str) -> Self {
            Self {
                buffer: BufferId::default(),
                name,
                text: Text::from(text),
                seq: 0,
                skip_listed: false,
            }
        }

        fn append(&mut self, insert: &str) -> PersistRequest {
            let at = ByteIdx::new(self.text.len_bytes());
            let transaction = Transaction::single(Edit::insert(at, insert));
            self.text.apply(&transaction).expect("applies");
            self.seq += 1;
            PersistRequest::Journal(Box::new(JournalBatch {
                buffer: self.buffer,
                location: location(self.name),
                fingerprint: None,
                records: vec![JournalRecord {
                    seq: self.seq,
                    transaction,
                }],
                text: self.text.clone(),
                seq: self.seq,
                resync: false,
                skip_listed: self.skip_listed,
            }))
        }
    }

    fn data_dir(root: &Path, name: &str) -> PathBuf {
        root.join(location_key(&location(name)))
    }

    fn recovered(found: Option<Box<FoundRecovery>>) -> Option<String> {
        found?.text.map(|text| text.contents())
    }

    #[test]
    fn recovery_data_larger_than_the_limit_is_reported_rather_than_read() -> TestResult {
        // Regression: recovery files were read whole, whatever their size.
        let tmp = tempfile::tempdir()?;
        let session = Session::start(config(tmp.path()));
        let mut editing = Editing::new("a.txt", "");
        session.send(editing.append(&"x".repeat(100)));
        session.end(None);
        let mut next = Session::start(PersistConfig {
            max_read: 16,
            ..config(tmp.path())
        });
        let found = next
            .find(BufferId::default(), "a.txt", false, &mut Vec::new())
            .expect("data is found");
        assert!(found.text.is_none());
        let problem = found.problem.unwrap_or_default();
        assert!(problem.contains("larger than 16 bytes"), "{problem}");
        next.end(Some(true));
        Ok(())
    }

    #[test]
    fn journaled_edits_are_found_by_the_next_session() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let mut session = Session::start(config(tmp.path()));
        let mut editing = Editing::new("a.txt", "start");
        for word in [" one", " two", " three"] {
            session.send(editing.append(word));
        }
        let mut statuses = Vec::new();
        // The session's own data is not offered back to it.
        assert!(
            session
                .find(editing.buffer, "a.txt", false, &mut statuses)
                .is_none()
        );
        session.end(None);

        let mut next = Session::start(config(tmp.path()));
        let found = next
            .find(BufferId::default(), "a.txt", false, &mut statuses)
            .ok_or("data found")?;
        assert!(!found.in_use);
        assert_eq!((found.pid, found.host.as_str()), (4242, "here"));
        assert_eq!(found.lost, None);
        assert_eq!(
            recovered(Some(found)).as_deref(),
            Some("start one two three")
        );
        assert!(statuses.is_empty(), "{statuses:?}");
        next.end(Some(true));
        // Data found from another session and not replaced survives a clean exit.
        assert!(store::has_snapshot(&data_dir(
            &tmp.path().join("state"),
            "a.txt"
        )));
        Ok(())
    }

    #[test]
    fn a_clean_exit_removes_the_sessions_own_data() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let session = Session::start(config(tmp.path()));
        let mut editing = Editing::new("a.txt", "");
        session.send(editing.append("x"));
        session.end(Some(true));
        assert!(!data_dir(&tmp.path().join("state"), "a.txt").exists());
        Ok(())
    }

    #[test]
    fn compaction_writes_a_new_snapshot_and_empties_the_journal() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let mut session = Session::start(PersistConfig {
            compact_records: 3,
            ..config(tmp.path())
        });
        let mut editing = Editing::new("a.txt", "");
        for n in 0..5 {
            session.send(editing.append(&n.to_string()));
        }
        let _ = session.find(BufferId::default(), "a.txt", false, &mut Vec::new());
        let dir = data_dir(&tmp.path().join("state"), "a.txt");
        // Batch 1 wrote the first snapshot, batch 4 the record that reached the limit.
        let header = read_header(&store::read(&dir.join(store::SNAPSHOT), u64::MAX)?)?;
        assert_eq!(header.seq, 4);
        let journal = store::read(&dir.join(store::JOURNAL), u64::MAX)?;
        assert_eq!(journal.iter().filter(|&&b| b == b'\n').count(), 1);
        session.end(None);
        let mut next = Session::start(config(tmp.path()));
        let found = next.find(BufferId::default(), "a.txt", false, &mut Vec::new());
        assert_eq!(recovered(found).as_deref(), Some("01234"));
        Ok(())
    }

    #[test]
    fn failing_writes_mark_the_buffer_unprotected_until_one_succeeds() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let config = config(tmp.path());
        let state = config.recovery_dir.clone().ok_or("configured")?;
        let mut session = Session::start(config.clone());
        // A file where the recovery directory should be makes every write fail, even for
        // root, who may write anywhere.
        std::fs::remove_dir(&state)?;
        std::fs::write(&state, "")?;
        let mut editing = Editing::new("a.txt", "");
        session.send(editing.append("a"));
        session.send(editing.append("b"));
        let mut statuses = Vec::new();
        let _ = session.find(BufferId::default(), "a.txt", false, &mut statuses);
        assert_eq!(statuses.len(), 2, "every failure is reported: {statuses:?}");
        assert!(
            statuses.iter().all(|s| s
                .as_deref()
                .is_some_and(|s| s.starts_with("could not lock"))),
            "{statuses:?}"
        );
        std::fs::remove_file(&state)?;
        std::fs::create_dir(&state)?;
        session.send(editing.append("c"));
        statuses.clear();
        let _ = session.find(BufferId::default(), "other", false, &mut statuses);
        assert_eq!(statuses, [None], "success after a failure is reported");
        session.end(None);
        // The new snapshot holds the edits whose records were never written.
        let mut next = Session::start(config);
        let found = next.find(BufferId::default(), "a.txt", false, &mut Vec::new());
        assert_eq!(recovered(found).as_deref(), Some("abc"));
        Ok(())
    }

    #[test]
    fn skip_listed_files_keep_their_data_in_the_runtime_directory() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let mut session = Session::start(config(tmp.path()));
        let mut editing = Editing::new("secret", "");
        editing.skip_listed = true;
        session.send(editing.append("pw"));
        let _ = session.find(BufferId::default(), "x", false, &mut Vec::new());
        assert!(store::has_snapshot(&data_dir(
            &tmp.path().join("runtime"),
            "secret"
        )));
        assert!(
            std::fs::read_dir(tmp.path().join("state"))?
                .next()
                .is_none()
        );
        session.end(None);

        // Without a runtime directory, recovery is off for them, and that is said once.
        let mut session = Session::start(PersistConfig {
            runtime_recovery_dir: None,
            ..config(tmp.path())
        });
        let mut editing = Editing::new("other-secret", "");
        editing.skip_listed = true;
        session.send(editing.append("a"));
        session.send(editing.append("b"));
        let mut statuses = Vec::new();
        let _ = session.find(BufferId::default(), "x", false, &mut statuses);
        assert_eq!(statuses.len(), 1, "{statuses:?}");
        assert!(
            statuses
                .first()
                .and_then(Option::as_deref)
                .is_some_and(|s| s.contains("no runtime directory")),
            "{statuses:?}"
        );
        assert!(
            std::fs::read_dir(tmp.path().join("state"))?
                .next()
                .is_none()
        );
        session.end(None);
        Ok(())
    }

    #[test]
    fn data_another_process_holds_is_in_use() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let dir = data_dir(&tmp.path().join("state"), "a.txt");
        std::fs::create_dir_all(tmp.path().join("state"))?;
        // Another instance: its own open lock file, and its snapshot.
        let held = store::lock(&dir)?.ok_or("free")?;
        let other = SnapshotInfo {
            location: location("a.txt"),
            fingerprint: None,
            pid: 99,
            host: "there".to_string(),
        };
        let tmp_snapshot =
            store::write_snapshot(&dir, store::SNAPSHOT_TMP, &other, 1, &Text::from("theirs"))?;
        store::commit_snapshot(&dir, &tmp_snapshot)?;

        let mut session = Session::start(config(tmp.path()));
        let mut statuses = Vec::new();
        let found = session
            .find(BufferId::default(), "a.txt", false, &mut statuses)
            .ok_or("found")?;
        assert!(found.in_use);
        assert_eq!((found.pid, found.host.as_str()), (99, "there"));
        assert_eq!(found.text, None);
        // Editing anyway leaves the other instance's data alone and says so.
        let mut editing = Editing::new("a.txt", "");
        session.send(editing.append("mine"));
        let _ = session.find(BufferId::default(), "x", false, &mut statuses);
        assert_eq!(
            statuses,
            [Some(
                "another guru (process 99 on host there) is editing the file".to_string()
            )]
        );
        session.end(Some(true));
        drop(held);
        let (header, text) = read_snapshot(&store::read(&dir.join(store::SNAPSHOT), u64::MAX)?)?;
        assert_eq!((header.pid, text.contents()), (99, "theirs".to_string()));
        Ok(())
    }

    #[test]
    fn found_data_is_removed_only_when_the_user_deletes_it_or_a_change_replaces_it() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let state = tmp.path().join("state");
        let session = Session::start(config(tmp.path()));
        let mut editing = Editing::new("a.txt", "");
        session.send(editing.append("old"));
        session.end(None);

        let mut session = Session::start(config(tmp.path()));
        let buffer = BufferId::default();
        assert!(
            session
                .find(buffer, "a.txt", false, &mut Vec::new())
                .is_some()
        );
        // Saving the file, which removes this session's data, keeps the data found.
        session.send(PersistRequest::Remove {
            buffer,
            found: false,
        });
        let _ = session.find(buffer, "x", false, &mut Vec::new());
        assert!(store::has_snapshot(&data_dir(&state, "a.txt")));
        // A change replaces it.
        let mut editing = Editing::new("a.txt", "new");
        session.send(editing.append("!"));
        let _ = session.find(buffer, "x", false, &mut Vec::new());
        let (header, text) = read_snapshot(&store::read(
            &data_dir(&state, "a.txt").join(store::SNAPSHOT),
            u64::MAX,
        )?)?;
        assert_eq!((header.pid, text.contents()), (4242, "new!".to_string()));
        // The user deletes it.
        session.send(PersistRequest::Remove {
            buffer,
            found: true,
        });
        let _ = session.find(buffer, "x", false, &mut Vec::new());
        assert!(!data_dir(&state, "a.txt").exists());
        session.end(Some(true));
        Ok(())
    }

    #[test]
    fn a_damaged_journal_record_reports_what_was_lost() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let session = Session::start(config(tmp.path()));
        let mut editing = Editing::new("a.txt", "");
        for word in ["a", "b", "c", "d"] {
            session.send(editing.append(word));
        }
        session.end(None);
        let journal = data_dir(&tmp.path().join("state"), "a.txt").join(store::JOURNAL);
        let mut bytes = std::fs::read(&journal)?;
        // The journal holds b, c, and d (the first snapshot holds a); damage c.
        let second = bytes.iter().position(|&b| b == b'\n').ok_or("records")? + 1;
        if let Some(byte) = bytes.get_mut(second + 2) {
            *byte = b'X';
        }
        let lost_bytes = bytes.len() - second;
        std::fs::write(&journal, &bytes)?;
        let mut next = Session::start(config(tmp.path()));
        let found = next
            .find(BufferId::default(), "a.txt", false, &mut Vec::new())
            .ok_or("found")?;
        assert_eq!(
            found.lost,
            Some(crate::core::event::LostEdits {
                records: 2,
                bytes: u64::try_from(lost_bytes)?,
            })
        );
        assert_eq!(recovered(Some(found)).as_deref(), Some("ab"));
        Ok(())
    }
}
