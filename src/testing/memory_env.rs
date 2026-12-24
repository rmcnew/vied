//! An in-memory [`Environment`] for tests.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};

use crate::env::{
    ByteStream, Child, ChildControl, ChildOutput, ChildStdin, CommandSpec, DirEntry, EnvError,
    EnvErrorKind, EnvId, EnvInfo, EnvOp, EnvPath, Environment, FileKind, FileStat, MAX_SYMLINKS,
    ProcessStatus, RemoveKind, WriteMethod, WriteOptions, WriteReport,
};

/// A process that [`MemoryEnv`] pretends to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptedProcess {
    /// The program it answers to.
    pub program: String,
    /// The exact arguments it expects.
    pub args: Vec<String>,
    /// What it writes to standard output.
    pub stdout: Bytes,
    /// What it writes to standard error.
    pub stderr: Bytes,
    /// Its exit code.
    pub code: i32,
    /// How long it runs (in tokio time, so tests can pause it).
    pub delay: Duration,
}

/// The standard streams and command line of a process that [`MemoryEnv::serve_process`]
/// runs: the handler reads `stdin` and writes `stdout` and `stderr`.
#[derive(Debug)]
pub struct ProcessIo {
    /// The arguments it was started with.
    pub args: Vec<String>,
    /// Its working directory.
    pub cwd: Option<EnvPath>,
    /// What vied writes to it.
    pub stdin: tokio::io::DuplexStream,
    /// What it writes to vied.
    pub stdout: tokio::io::DuplexStream,
    /// Its standard error.
    pub stderr: tokio::io::DuplexStream,
}

/// The code of a served process: it runs until it returns its exit code, or until it is
/// killed.
pub type ProcessHandler = Arc<dyn Fn(ProcessIo) -> BoxFuture<'static, i32> + Send + Sync>;

#[derive(Clone)]
struct Served {
    program: String,
    handler: ProcessHandler,
}

impl std::fmt::Debug for Served {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Served")
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

/// How much a served process's pipes buffer.
const PIPE_CAPACITY: usize = 64 * 1024;

#[derive(Debug, Clone)]
enum Node {
    /// A name for the file with this inode number; several names make hard links.
    File(u64),
    Dir {
        writable: bool,
    },
    Symlink(Vec<u8>),
}

#[derive(Debug, Clone)]
struct Inode {
    data: Bytes,
    modified: u64,
    mode: u32,
}

/// A step of [`Environment::write_stream`] at which [`MemoryEnv::fail_write_at`] can make a
/// write fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteStep {
    /// Creating the temporary file.
    CreateTemp,
    /// Writing the data: the failure comes after half of it is written.
    Data,
    /// Syncing the written file.
    Sync,
    /// Giving the new file the original's permissions.
    Permissions,
    /// Renaming the temporary file over the target.
    Rename,
    /// Syncing the directory after the rename.
    SyncDir,
    /// Copying the original before an in-place write.
    Backup,
    /// Opening the target for an in-place write.
    OpenInPlace,
    /// Restoring the original after a failed in-place write.
    Restore,
}

#[derive(Debug, Default)]
struct State {
    nodes: BTreeMap<Vec<u8>, Node>,
    inodes: BTreeMap<u64, Inode>,
    next_inode: u64,
    tick: u64,
    chunk_size: Option<usize>,
    reads: BTreeMap<Vec<u8>, usize>,
    change_on_read: BTreeMap<Vec<u8>, usize>,
    grow_on_read: BTreeMap<Vec<u8>, Bytes>,
    failures: Vec<(EnvOp, EnvErrorKind)>,
    write_failures: Vec<(WriteStep, EnvErrorKind)>,
    processes: Vec<ScriptedProcess>,
    served: Vec<Served>,
    spawned: Vec<CommandSpec>,
    unique: u64,
    /// The id it reports: the local machine unless set.
    id: EnvId,
    /// What connecting reports.
    info: EnvInfo,
    /// Report no modification times, as for files inside a container outside its mounts.
    timeless: bool,
    /// How long each operation waits before it runs, as over a network.
    latency: Duration,
    /// What `idle_for` reports.
    idle: Option<Duration>,
    /// How many times `disconnect` was called.
    disconnects: usize,
}

impl State {
    fn new_inode(&mut self, data: Bytes, mode: u32) -> u64 {
        self.tick += 1;
        self.next_inode += 1;
        let inode = Inode {
            data,
            modified: self.tick,
            mode,
        };
        self.inodes.insert(self.next_inode, inode);
        self.next_inode
    }

    /// Drops inodes that no name refers to any more.
    fn collect(&mut self) {
        let used: std::collections::BTreeSet<u64> = self
            .nodes
            .values()
            .filter_map(|n| match n {
                Node::File(ino) => Some(*ino),
                _ => None,
            })
            .collect();
        self.inodes.retain(|ino, _| used.contains(ino));
    }

    fn links(&self, ino: u64) -> usize {
        self.nodes
            .values()
            .filter(|n| matches!(n, Node::File(i) if *i == ino))
            .count()
    }

    /// Follows symbolic links from `path`; the result need not exist.
    fn resolve(&self, path: &[u8]) -> Option<Vec<u8>> {
        let mut current = path.to_vec();
        for _ in 0..=MAX_SYMLINKS {
            match self.nodes.get(&current) {
                Some(Node::Symlink(target)) => {
                    current = if target.starts_with(b"/") {
                        target.clone()
                    } else {
                        let dir = parent_of(&current).unwrap_or(b"/");
                        if dir == b"/" {
                            [b"/", target.as_slice()].concat()
                        } else {
                            [dir, b"/", target.as_slice()].concat()
                        }
                    };
                }
                _ => return Some(current),
            }
        }
        None
    }

    fn file(&self, key: &[u8]) -> Option<(u64, &Inode)> {
        match self.nodes.get(key) {
            Some(Node::File(ino)) => self.inodes.get(ino).map(|inode| (*ino, inode)),
            _ => None,
        }
    }

    fn take_write_failure(&mut self, step: WriteStep) -> Option<EnvErrorKind> {
        let pos = self.write_failures.iter().position(|(s, _)| *s == step)?;
        Some(self.write_failures.remove(pos).1)
    }

    fn unique(&mut self) -> u64 {
        self.unique += 1;
        self.unique
    }
}

/// An in-memory file system with fault injection, read counting, and scripted processes.
///
/// Cloning shares the same file system.
#[derive(Debug, Clone, Default)]
pub struct MemoryEnv {
    state: Arc<Mutex<State>>,
}

fn parent_of(path: &[u8]) -> Option<&[u8]> {
    let cut = path.iter().rposition(|&b| b == b'/')?;
    Some(if cut == 0 { b"/" } else { path.get(..cut)? })
}

fn is_child_of(candidate: &[u8], dir: &[u8]) -> bool {
    let prefix: Vec<u8> = if dir == b"/" {
        b"/".to_vec()
    } else {
        [dir, b"/"].concat()
    };
    candidate.len() > prefix.len() && candidate.starts_with(&prefix)
}

fn file_stat(inode: &Inode, timeless: bool) -> FileStat {
    FileStat {
        kind: FileKind::File,
        size: u64::try_from(inode.data.len()).unwrap_or(u64::MAX),
        modified: if timeless {
            None
        } else {
            SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(inode.modified))
        },
        mode: inode.mode,
        read_only: inode.mode & 0o222 == 0,
    }
}

fn env_path(key: &[u8], op: EnvOp, fallback: &EnvPath) -> Result<EnvPath, EnvError> {
    EnvPath::new(key.to_vec()).map_err(|e| {
        EnvError::new(
            op,
            Some(fallback),
            EnvErrorKind::InvalidInput,
            &e.to_string(),
        )
    })
}

/// Removes a temporary file if a write does not finish, including on cancellation.
struct TempGuard {
    state: Arc<Mutex<State>>,
    key: Option<Vec<u8>>,
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.nodes.remove(&key);
            state.collect();
        }
    }
}

impl MemoryEnv {
    /// Creates an empty file system with only `/`.
    #[must_use]
    pub fn new() -> Self {
        let env = Self::default();
        env.lock()
            .nodes
            .insert(b"/".to_vec(), Node::Dir { writable: true });
        env
    }

    /// Creates an empty file system that stands for the environment `id`, such as an SSH
    /// host in tests of remote editing.
    #[must_use]
    pub fn with_id(id: EnvId) -> Self {
        let env = Self::new();
        env.lock().id = id;
        env
    }

    /// Makes `stat` report no modification times, as a container's files outside its bind
    /// mounts do, so that changes are found by their contents.
    pub fn set_timeless(&self, timeless: bool) {
        self.lock().timeless = timeless;
    }

    /// Makes every operation wait `latency` before it runs, as a remote environment's do.
    pub fn set_latency(&self, latency: Duration) {
        self.lock().latency = latency;
    }

    /// Makes [`Environment::idle_for`] report `idle`, as a remote environment unused for that
    /// long does.
    pub fn set_idle(&self, idle: Option<Duration>) {
        self.lock().idle = idle;
    }

    /// How many times [`Environment::disconnect`] has been called.
    #[must_use]
    pub fn disconnects(&self) -> usize {
        self.lock().disconnects
    }

    /// Waits for the latency set with [`MemoryEnv::set_latency`], if any.
    async fn delay(&self) {
        let latency = self.lock().latency;
        if !latency.is_zero() {
            tokio::time::sleep(latency).await;
        }
    }

    /// Sets what [`Environment::connect`] reports: the home and working directories.
    pub fn set_info(&self, info: EnvInfo) {
        self.lock().info = info;
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add_parents(state: &mut State, path: &[u8]) {
        let mut dir = parent_of(path).map(<[u8]>::to_vec);
        while let Some(d) = dir {
            state
                .nodes
                .entry(d.clone())
                .or_insert(Node::Dir { writable: true });
            dir = parent_of(&d)
                .filter(|p| *p != d.as_slice())
                .map(<[u8]>::to_vec);
        }
    }

    /// Adds or replaces a file, creating its parent directories. A file that exists keeps its
    /// hard links and mode.
    pub fn add_file(&self, path: &EnvPath, data: impl Into<Bytes>) {
        let mut state = self.lock();
        Self::add_parents(&mut state, path.as_bytes());
        let key = state
            .resolve(path.as_bytes())
            .unwrap_or_else(|| path.as_bytes().to_vec());
        let data = data.into();
        if let Some((ino, _)) = state.file(&key) {
            state.tick += 1;
            let tick = state.tick;
            if let Some(inode) = state.inodes.get_mut(&ino) {
                inode.data = data;
                inode.modified = tick;
            }
            return;
        }
        let ino = state.new_inode(data, 0o644);
        state.nodes.insert(key, Node::File(ino));
        state.collect();
    }

    /// Adds a symbolic link at `link` to `target`, creating the parent directories.
    pub fn add_symlink(&self, link: &EnvPath, target: &[u8]) {
        let mut state = self.lock();
        Self::add_parents(&mut state, link.as_bytes());
        state
            .nodes
            .insert(link.as_bytes().to_vec(), Node::Symlink(target.to_vec()));
        state.collect();
    }

    /// Adds `link` as another name (a hard link) for the file `existing`.
    pub fn add_hard_link(&self, existing: &EnvPath, link: &EnvPath) {
        let mut state = self.lock();
        if let Some((ino, _)) = state.file(existing.as_bytes()) {
            Self::add_parents(&mut state, link.as_bytes());
            state
                .nodes
                .insert(link.as_bytes().to_vec(), Node::File(ino));
            state.collect();
        }
    }

    /// Returns the number of names a file has.
    #[must_use]
    pub fn link_count(&self, path: &EnvPath) -> usize {
        let state = self.lock();
        state
            .file(path.as_bytes())
            .map_or(0, |(ino, _)| state.links(ino))
    }

    /// Makes a directory writable or not; files in a directory that is not writable are
    /// written in place.
    pub fn set_dir_writable(&self, path: &EnvPath, value: bool) {
        if let Some(Node::Dir { writable }) = self.lock().nodes.get_mut(path.as_bytes()) {
            *writable = value;
        }
    }

    /// Sets a file's permission bits.
    pub fn set_mode(&self, path: &EnvPath, new_mode: u32) {
        let mut state = self.lock();
        if let Some((ino, _)) = state.file(path.as_bytes())
            && let Some(inode) = state.inodes.get_mut(&ino)
        {
            inode.mode = new_mode;
        }
    }

    /// Makes reads deliver chunks of `size` bytes (the whole file by default).
    pub fn set_chunk_size(&self, size: usize) {
        self.lock().chunk_size = Some(size.max(1));
    }

    /// Returns how many times a file was opened for reading.
    #[must_use]
    pub fn read_count(&self, path: &EnvPath) -> usize {
        self.lock().reads.get(path.as_bytes()).copied().unwrap_or(0)
    }

    /// Makes the next `times` reads of `path` change the file while it is being read.
    pub fn change_on_read(&self, path: &EnvPath, times: usize) {
        self.lock()
            .change_on_read
            .insert(path.as_bytes().to_vec(), times);
    }

    /// Makes the next read of `path` find `extra` appended to the file, as if a writer added
    /// it after the file was measured.
    pub fn grow_on_read(&self, path: &EnvPath, extra: impl Into<Bytes>) {
        self.lock()
            .grow_on_read
            .insert(path.as_bytes().to_vec(), extra.into());
    }

    /// Makes the next operation of kind `op` fail with `kind`.
    pub fn fail_next(&self, op: EnvOp, kind: EnvErrorKind) {
        self.lock().failures.push((op, kind));
    }

    /// Makes the next write fail at `step` with `kind`.
    pub fn fail_write_at(&self, step: WriteStep, kind: EnvErrorKind) {
        self.lock().write_failures.push((step, kind));
    }

    /// Adds a process that [`Environment::spawn`] can start.
    pub fn script_process(&self, process: ScriptedProcess) {
        self.lock().processes.push(process);
    }

    /// Makes [`Environment::spawn`] run `handler` for `program`, with any arguments, as a
    /// task connected to the process's pipes; killing the process aborts the task.
    pub fn serve_process(&self, program: &str, handler: ProcessHandler) {
        self.lock().served.push(Served {
            program: program.to_string(),
            handler,
        });
    }

    /// The commands started so far, in order.
    #[must_use]
    pub fn spawned(&self) -> Vec<CommandSpec> {
        self.lock().spawned.clone()
    }

    fn injected(&self, op: EnvOp, path: Option<&EnvPath>) -> Result<(), EnvError> {
        let mut state = self.lock();
        if let Some(pos) = state.failures.iter().position(|(o, _)| *o == op) {
            let (_, kind) = state.failures.remove(pos);
            return Err(EnvError::new(op, path, kind, "injected failure"));
        }
        Ok(())
    }

    /// Takes an injected failure for `step`, as an error about `path`.
    fn step(&self, step: WriteStep, path: &EnvPath) -> Result<(), EnvError> {
        match self.lock().take_write_failure(step) {
            Some(kind) => Err(EnvError::new(
                EnvOp::Write,
                Some(path),
                kind,
                "injected failure",
            )),
            None => Ok(()),
        }
    }

    async fn write(
        &self,
        path: &EnvPath,
        mut data: ByteStream,
        options: &WriteOptions,
    ) -> Result<WriteReport, EnvError> {
        self.injected(EnvOp::Write, Some(path))?;
        let (target, existing, in_place) = {
            let state = self.lock();
            let key = state.resolve(path.as_bytes()).ok_or_else(|| {
                EnvError::new(
                    EnvOp::Write,
                    Some(path),
                    EnvErrorKind::SymlinkLoop,
                    "too many levels of symbolic links",
                )
            })?;
            let target = env_path(&key, EnvOp::Write, path)?;
            let dir_writable = match parent_of(&key).and_then(|p| state.nodes.get(p)) {
                Some(Node::Dir { writable }) => *writable,
                _ => return Err(not_found(EnvOp::Write, &target)),
            };
            let existing = match state.nodes.get(&key) {
                Some(Node::File(ino)) => Some(*ino),
                Some(Node::Dir { .. }) => {
                    return Err(EnvError::io(
                        EnvOp::Write,
                        Some(&target),
                        io::Error::from(io::ErrorKind::IsADirectory),
                    ));
                }
                Some(Node::Symlink(_)) | None => None,
            };
            let in_place = existing.is_some_and(|ino| state.links(ino) > 1 || !dir_writable);
            if existing.is_none() && !dir_writable {
                return Err(EnvError::io(
                    EnvOp::Write,
                    Some(&target),
                    io::Error::from(io::ErrorKind::PermissionDenied),
                ));
            }
            (target, existing, in_place)
        };
        let mut chunks = Vec::new();
        let (method, bytes) = if let Some(ino) = existing.filter(|_| in_place) {
            let backup = self.backup(&target, ino, options)?;
            let fail = |e: EnvError| e.with_backup(backup.clone());
            self.step(WriteStep::OpenInPlace, &target).map_err(fail)?;
            let mut received = Vec::new();
            let mut result = Ok(());
            while let Some(chunk) = data.next().await {
                match chunk {
                    Ok(chunk) => received.extend_from_slice(&chunk),
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                }
            }
            let result = result
                .and_then(|()| self.step(WriteStep::Data, &target))
                .and_then(|()| self.step(WriteStep::Sync, &target));
            match result {
                Ok(()) => {
                    let mut state = self.lock();
                    state.tick += 1;
                    let tick = state.tick;
                    if let Some(inode) = state.inodes.get_mut(&ino) {
                        inode.data = Bytes::from(received.clone());
                        inode.modified = tick;
                    }
                    state.nodes.remove(backup.as_bytes());
                    state.collect();
                }
                Err(error) => {
                    self.fail_in_place(ino, &received, &backup);
                    return Err(fail(error));
                }
            }
            (WriteMethod::InPlace, received.len())
        } else {
            let temp_key = {
                let mut state = self.lock();
                let name = target.file_name().unwrap_or_default().to_vec();
                let n = state.unique();
                let dir = parent_of(target.as_bytes()).unwrap_or(b"/").to_vec();
                let sep: &[u8] = if dir == b"/" { b"" } else { b"/" };
                [
                    dir.as_slice(),
                    sep,
                    b".",
                    &name,
                    format!(".vied-{n}.tmp").as_bytes(),
                ]
                .concat()
            };
            let temp = env_path(&temp_key, EnvOp::Write, &target)?;
            self.step(WriteStep::CreateTemp, &target)?;
            let mut guard = TempGuard {
                state: Arc::clone(&self.state),
                key: Some(temp_key.clone()),
            };
            {
                let mut state = self.lock();
                let ino = state.new_inode(Bytes::new(), 0o600);
                state.nodes.insert(temp_key.clone(), Node::File(ino));
            }
            while let Some(chunk) = data.next().await {
                chunks.extend_from_slice(&chunk?);
            }
            let set_temp = |data: &[u8]| {
                let mut state = self.lock();
                if let Some((ino, _)) = state.file(&temp_key)
                    && let Some(inode) = state.inodes.get_mut(&ino)
                {
                    inode.data = Bytes::from(data.to_vec());
                }
            };
            if let Err(error) = self.step(WriteStep::Data, &target) {
                set_temp(chunks.get(..chunks.len() / 2).unwrap_or_default());
                return Err(error);
            }
            set_temp(&chunks);
            self.step(WriteStep::Sync, &target)?;
            self.step(WriteStep::Permissions, &target)?;
            self.step(WriteStep::Rename, &target)?;
            {
                let mut state = self.lock();
                let mode = existing
                    .and_then(|ino| state.inodes.get(&ino))
                    .map_or(0o644, |inode| inode.mode);
                if let Some((ino, _)) = state.file(&temp_key) {
                    state.tick += 1;
                    let tick = state.tick;
                    if let Some(inode) = state.inodes.get_mut(&ino) {
                        inode.mode = mode;
                        inode.modified = tick;
                    }
                    state.nodes.remove(&temp_key);
                    state
                        .nodes
                        .insert(target.as_bytes().to_vec(), Node::File(ino));
                    state.collect();
                }
            }
            guard.key = None;
            drop(temp);
            self.step(WriteStep::SyncDir, &target)?;
            (WriteMethod::Replaced, chunks.len())
        };
        let state = self.lock();
        let stat = state
            .file(target.as_bytes())
            .map(|(_, inode)| file_stat(inode, state.timeless))
            .ok_or_else(|| not_found(EnvOp::Write, &target))?;
        Ok(WriteReport {
            target,
            method,
            created: existing.is_none(),
            bytes: u64::try_from(bytes).unwrap_or(u64::MAX),
            stat,
        })
    }

    /// Copies the file with inode `ino` into the backup directory.
    fn backup(
        &self,
        target: &EnvPath,
        ino: u64,
        options: &WriteOptions,
    ) -> Result<EnvPath, EnvError> {
        let Some(dir) = &options.backup_dir else {
            return Err(EnvError::new(
                EnvOp::Write,
                Some(target),
                EnvErrorKind::PermissionDenied,
                "it must be written in place and there is no backup directory",
            ));
        };
        self.step(WriteStep::Backup, target)?;
        let mut state = self.lock();
        if !matches!(state.nodes.get(dir.as_bytes()), Some(Node::Dir { .. })) {
            return Err(not_found(EnvOp::Write, dir));
        }
        let n = state.unique();
        let name = String::from_utf8_lossy(target.file_name().unwrap_or_default()).into_owned();
        let backup = dir
            .join(format!("{name}.{n}.bak").as_bytes())
            .map_err(|e| {
                EnvError::new(
                    EnvOp::Write,
                    Some(target),
                    EnvErrorKind::InvalidInput,
                    &e.to_string(),
                )
            })?;
        let data = state
            .inodes
            .get(&ino)
            .map(|inode| inode.data.clone())
            .unwrap_or_default();
        let copy = state.new_inode(data, 0o600);
        state
            .nodes
            .insert(backup.as_bytes().to_vec(), Node::File(copy));
        Ok(backup)
    }

    /// After a failed in-place write: the target holds part of the data, then the original
    /// is restored from the backup unless restoring fails too.
    fn fail_in_place(&self, ino: u64, received: &[u8], backup: &EnvPath) {
        let mut state = self.lock();
        let restore_fails = state.take_write_failure(WriteStep::Restore).is_some();
        let original = state.file(backup.as_bytes()).map(|(_, i)| i.data.clone());
        if let Some(inode) = state.inodes.get_mut(&ino) {
            inode.data = Bytes::from(
                received
                    .get(..received.len() / 2)
                    .unwrap_or_default()
                    .to_vec(),
            );
            if !restore_fails && let Some(original) = original {
                inode.data = original;
            }
        }
    }
}

fn not_found(op: EnvOp, path: &EnvPath) -> EnvError {
    EnvError::io(op, Some(path), io::Error::from(io::ErrorKind::NotFound))
}

impl Environment for MemoryEnv {
    fn id(&self) -> EnvId {
        self.lock().id.clone()
    }

    fn connect(&self) -> BoxFuture<'_, Result<EnvInfo, EnvError>> {
        let info = self.lock().info.clone();
        async move {
            self.delay().await;
            Ok(info)
        }
        .boxed()
    }

    fn disconnect(&self) -> BoxFuture<'_, ()> {
        self.lock().disconnects += 1;
        Box::pin(async {})
    }

    fn idle_for(&self, _now: Instant) -> Option<Duration> {
        self.lock().idle
    }

    fn read_stream<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<ByteStream, EnvError>> {
        async move {
            self.delay().await;
            self.injected(EnvOp::Read, Some(path))?;
            let mut state = self.lock();
            let key = path.as_bytes().to_vec();
            let resolved = state.resolve(&key).unwrap_or_else(|| key.clone());
            let ino = match state.nodes.get(&resolved) {
                Some(Node::File(ino)) => *ino,
                Some(Node::Dir { .. }) => {
                    return Err(EnvError::io(
                        EnvOp::Read,
                        Some(path),
                        io::Error::from(io::ErrorKind::IsADirectory),
                    ));
                }
                Some(Node::Symlink(_)) | None => return Err(not_found(EnvOp::Read, path)),
            };
            *state.reads.entry(key.clone()).or_insert(0) += 1;
            // Simulate a writer that changes the file while vied reads it.
            let change = match state.change_on_read.get_mut(&key) {
                Some(remaining) if *remaining > 0 => {
                    *remaining -= 1;
                    true
                }
                _ => false,
            };
            let grow = state.grow_on_read.remove(&key);
            state.tick += 1;
            let tick = state.tick;
            let Some(inode) = state.inodes.get_mut(&ino) else {
                return Err(not_found(EnvOp::Read, path));
            };
            if change {
                let mut changed = inode.data.to_vec();
                changed.push(b'!');
                inode.data = Bytes::from(changed);
                inode.modified = tick;
            }
            let mut data = inode.data.clone();
            if let Some(extra) = grow {
                inode.data = Bytes::from([inode.data.as_ref(), extra.as_ref()].concat());
                inode.modified = tick;
                data = inode.data.clone();
            }
            let size = state.chunk_size.unwrap_or(data.len().max(1));
            let chunks: Vec<Result<Bytes, EnvError>> = (0..data.len())
                .step_by(size)
                .map(|start| Ok(data.slice(start..(start + size).min(data.len()))))
                .collect();
            Ok(futures::stream::iter(chunks).boxed())
        }
        .boxed()
    }

    fn stat<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<FileStat, EnvError>> {
        async move {
            self.delay().await;
            self.injected(EnvOp::Stat, Some(path))?;
            let state = self.lock();
            let key = state
                .resolve(path.as_bytes())
                .unwrap_or_else(|| path.as_bytes().to_vec());
            match state.nodes.get(&key) {
                Some(Node::File(ino)) => state
                    .inodes
                    .get(ino)
                    .map(|inode| file_stat(inode, state.timeless))
                    .ok_or_else(|| not_found(EnvOp::Stat, path)),
                Some(Node::Dir { writable }) => Ok(FileStat {
                    kind: FileKind::Directory,
                    size: 0,
                    modified: None,
                    mode: if *writable { 0o755 } else { 0o555 },
                    read_only: !writable,
                }),
                Some(Node::Symlink(_)) | None => Err(not_found(EnvOp::Stat, path)),
            }
        }
        .boxed()
    }

    fn read_dir<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<Vec<DirEntry>, EnvError>> {
        async move {
            self.delay().await;
            self.injected(EnvOp::ListDir, Some(path))?;
            let state = self.lock();
            match state.nodes.get(path.as_bytes()) {
                Some(Node::Dir { .. }) => {}
                Some(Node::File(_) | Node::Symlink(_)) => {
                    return Err(EnvError::io(
                        EnvOp::ListDir,
                        Some(path),
                        io::Error::from(io::ErrorKind::NotADirectory),
                    ));
                }
                None => return Err(not_found(EnvOp::ListDir, path)),
            }
            let dir = path.as_bytes();
            Ok(state
                .nodes
                .iter()
                .filter(|(key, _)| is_child_of(key, dir) && parent_of(key) == Some(dir))
                .map(|(key, node)| DirEntry {
                    name: key
                        .rsplit(|&b| b == b'/')
                        .next()
                        .unwrap_or_default()
                        .to_vec(),
                    kind: match node {
                        Node::File(_) => FileKind::File,
                        Node::Dir { .. } => FileKind::Directory,
                        Node::Symlink(_) => FileKind::Symlink,
                    },
                })
                .collect())
        }
        .boxed()
    }

    fn create_dir<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<(), EnvError>> {
        async move {
            self.delay().await;
            self.injected(EnvOp::CreateDir, Some(path))?;
            let mut state = self.lock();
            let key = path.as_bytes().to_vec();
            if state.nodes.contains_key(&key) {
                return Err(EnvError::io(
                    EnvOp::CreateDir,
                    Some(path),
                    io::Error::from(io::ErrorKind::AlreadyExists),
                ));
            }
            match parent_of(&key).and_then(|p| state.nodes.get(p)) {
                Some(Node::Dir { .. }) => {
                    state.nodes.insert(key, Node::Dir { writable: true });
                    Ok(())
                }
                _ => Err(not_found(EnvOp::CreateDir, path)),
            }
        }
        .boxed()
    }

    fn rename<'a>(
        &'a self,
        from: &'a EnvPath,
        to: &'a EnvPath,
    ) -> BoxFuture<'a, Result<(), EnvError>> {
        async move {
            self.delay().await;
            self.injected(EnvOp::Rename, Some(from))?;
            let mut state = self.lock();
            let from_key = from.as_bytes().to_vec();
            let Some(node) = state.nodes.remove(&from_key) else {
                return Err(not_found(EnvOp::Rename, from));
            };
            let moved: Vec<(Vec<u8>, Node)> = state
                .nodes
                .iter()
                .filter(|(key, _)| is_child_of(key, &from_key))
                .map(|(key, node)| (key.clone(), node.clone()))
                .collect();
            for (key, child) in moved {
                state.nodes.remove(&key);
                let suffix = key.get(from_key.len()..).unwrap_or_default();
                state.nodes.insert([to.as_bytes(), suffix].concat(), child);
            }
            state.nodes.insert(to.as_bytes().to_vec(), node);
            state.collect();
            Ok(())
        }
        .boxed()
    }

    fn remove<'a>(
        &'a self,
        path: &'a EnvPath,
        kind: RemoveKind,
    ) -> BoxFuture<'a, Result<(), EnvError>> {
        async move {
            self.delay().await;
            self.injected(EnvOp::Remove, Some(path))?;
            let mut state = self.lock();
            let key = path.as_bytes().to_vec();
            let has_children = state.nodes.keys().any(|k| is_child_of(k, &key));
            let wrong = |kind| {
                Err(EnvError::io(
                    EnvOp::Remove,
                    Some(path),
                    io::Error::from(kind),
                ))
            };
            match (state.nodes.get(&key), kind) {
                (None, _) => return Err(not_found(EnvOp::Remove, path)),
                (Some(Node::File(_) | Node::Symlink(_)), RemoveKind::File)
                | (Some(Node::Dir { .. }), RemoveKind::Tree) => {}
                (Some(Node::Dir { .. }), RemoveKind::EmptyDir) if !has_children => {}
                (Some(Node::Dir { .. }), RemoveKind::EmptyDir) => {
                    return wrong(io::ErrorKind::DirectoryNotEmpty);
                }
                (Some(Node::Dir { .. }), RemoveKind::File) => {
                    return wrong(io::ErrorKind::IsADirectory);
                }
                (Some(Node::File(_) | Node::Symlink(_)), _) => {
                    return wrong(io::ErrorKind::NotADirectory);
                }
            }
            state
                .nodes
                .retain(|k, _| *k != key && !is_child_of(k, &key));
            state.collect();
            Ok(())
        }
        .boxed()
    }

    fn canonicalize<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<EnvPath, EnvError>> {
        async move {
            self.delay().await;
            self.injected(EnvOp::Canonicalize, Some(path))?;
            let state = self.lock();
            match state.resolve(path.as_bytes()) {
                Some(key) if state.nodes.contains_key(&key) => {
                    env_path(&key, EnvOp::Canonicalize, path)
                }
                _ => Err(not_found(EnvOp::Canonicalize, path)),
            }
        }
        .boxed()
    }

    fn write_stream<'a>(
        &'a self,
        path: &'a EnvPath,
        data: ByteStream,
        options: &'a WriteOptions,
    ) -> BoxFuture<'a, Result<WriteReport, EnvError>> {
        async move {
            self.delay().await;
            self.write(path, data, options).await
        }
        .boxed()
    }

    fn spawn<'a>(&'a self, command: &'a CommandSpec) -> BoxFuture<'a, Result<Child, EnvError>> {
        async move {
            self.delay().await;
            self.injected(EnvOp::Spawn, None)?;
            let program = command.program().to_string_lossy().into_owned();
            let args: Vec<String> = command
                .arguments()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let served = {
                let mut state = self.lock();
                state.spawned.push(command.clone());
                state.served.iter().find(|p| p.program == program).cloned()
            };
            if let Some(served) = served {
                let (stdin, child_stdin) = tokio::io::duplex(PIPE_CAPACITY);
                let (child_stdout, stdout) = tokio::io::duplex(PIPE_CAPACITY);
                let (child_stderr, stderr) = tokio::io::duplex(PIPE_CAPACITY);
                let io = ProcessIo {
                    args,
                    cwd: command.working_dir().cloned(),
                    stdin: child_stdin,
                    stdout: child_stdout,
                    stderr: child_stderr,
                };
                let task = tokio::spawn((served.handler)(io));
                return Ok(Child::new(
                    Some(Box::new(stdin)),
                    Some(Box::new(stdout)),
                    Some(Box::new(stderr)),
                    Box::new(ServedChild {
                        task: Some(task),
                        status: None,
                    }),
                ));
            }
            let script = self
                .lock()
                .processes
                .iter()
                .find(|p| p.program == program && p.args == args)
                .cloned()
                .ok_or_else(|| {
                    EnvError::io(EnvOp::Spawn, None, io::Error::from(io::ErrorKind::NotFound))
                })?;
            let stdout: ChildOutput = Box::new(std::io::Cursor::new(script.stdout.clone()));
            let stderr: ChildOutput = Box::new(std::io::Cursor::new(script.stderr.clone()));
            let stdin: ChildStdin = Box::new(tokio::io::sink());
            Ok(Child::new(
                Some(stdin),
                Some(stdout),
                Some(stderr),
                Box::new(ScriptedChild {
                    script,
                    killed: false,
                }),
            ))
        }
        .boxed()
    }
}

/// A process that a handler runs as a task.
#[derive(Debug)]
struct ServedChild {
    task: Option<tokio::task::JoinHandle<i32>>,
    status: Option<ProcessStatus>,
}

impl ChildControl for ServedChild {
    fn wait(&mut self) -> BoxFuture<'_, Result<ProcessStatus, EnvError>> {
        async move {
            if let Some(status) = self.status {
                return Ok(status);
            }
            let status = match self.task.take() {
                Some(task) => match task.await {
                    Ok(code) => ProcessStatus {
                        code: Some(code),
                        signal: None,
                    },
                    Err(_) => ProcessStatus {
                        code: None,
                        signal: Some(SIGKILL),
                    },
                },
                None => ProcessStatus {
                    code: None,
                    signal: Some(SIGKILL),
                },
            };
            self.status = Some(status);
            Ok(status)
        }
        .boxed()
    }

    fn kill(&mut self) -> BoxFuture<'_, Result<(), EnvError>> {
        async move {
            if let Some(task) = self.task.take() {
                task.abort();
                let _ = task.await;
                self.status.get_or_insert(ProcessStatus {
                    code: None,
                    signal: Some(SIGKILL),
                });
            }
            Ok(())
        }
        .boxed()
    }

    fn id(&self) -> Option<u32> {
        None
    }
}

#[derive(Debug)]
struct ScriptedChild {
    script: ScriptedProcess,
    killed: bool,
}

/// The signal number of SIGKILL, reported for killed scripted processes.
const SIGKILL: i32 = 9;

impl ChildControl for ScriptedChild {
    fn wait(&mut self) -> BoxFuture<'_, Result<ProcessStatus, EnvError>> {
        async move {
            if self.killed {
                return Ok(ProcessStatus {
                    code: None,
                    signal: Some(SIGKILL),
                });
            }
            tokio::time::sleep(self.script.delay).await;
            Ok(ProcessStatus {
                code: Some(self.script.code),
                signal: None,
            })
        }
        .boxed()
    }

    fn kill(&mut self) -> BoxFuture<'_, Result<(), EnvError>> {
        self.killed = true;
        async { Ok(()) }.boxed()
    }

    fn id(&self) -> Option<u32> {
        None
    }
}
