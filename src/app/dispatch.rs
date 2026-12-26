//! Effect dispatch (design §4.7, D35).
//!
//! The event loop never waits for a service. Requests go out with `try_send` on bounded
//! channels; when a queue is full the request fails at once instead of blocking, and the core
//! is told so: a file that could not be queued for reading gets a [`LoadFailureKind::Busy`]
//! result, so its buffer never waits for a read that will not happen, and a request the user
//! waits for, such as `:Config reload` or the check after `:cd`, is answered with a message
//! that the service is busy. Latest-wins work (syntax, search previews, picker queries,
//! arriving with M2 and M3) goes through a [`LatestSlot`], where a newer request replaces an
//! older one.
//!
//! Journal batches that cannot be queued are not retried: the buffer is marked for a resync,
//! its next batch makes the journal writer start a new snapshot from that batch's text, and
//! meanwhile the editor shows the buffer as unprotected. Requests to find or remove recovery
//! data must not be lost or reordered, so they wait in a backlog that is sent first.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::{mpsc, watch};
use tokio_util::time::DelayQueue;
use tokio_util::time::delay_queue::Key;

use crate::clipboard::ClipboardRequest;
use crate::core::buffer::BufferId;
use crate::core::event::{
    Effect, Event, ExitStatus, JournalBatch, LoadFailure, LoadFailureKind, ServiceMessage,
    ServiceName, ShellMode, TimerId, UndoLoad, UndoRead, WriteFailure,
};
use crate::core::location::Location;
use crate::core::picker::PickerResults;
use crate::files::FileRequest;
use crate::persist::{PersistRequest, RecoveryRegistry};
use crate::picker::PickerRequest;

/// Keeps a copy of an approved project configuration in the state directory's `trust/`,
/// named by its hash, private to the user (design §17.1), for the `:Trust` configuration
/// diff that comes with diff mode (plan A7). A symbolic link, or anything but a file of the
/// user's, in its place is left alone and reported.
fn keep_approved_copy(
    store: &crate::persist::StateStore,
    approved: &crate::core::trust::ProjectConfigFile,
) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    let state_file = store.path();
    let state_dir = state_file
        .parent()
        .ok_or_else(|| std::io::Error::other("the state file has no directory"))?;
    crate::app::paths::make_private_dir(state_dir)?;
    let dir = state_dir.join("trust");
    crate::persist::store::create_dir(&dir)?;
    // The hash is hex digits only, so the name is safe.
    if approved.hash.is_empty() || !approved.hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(std::io::Error::other("the hash is not hex"));
    }
    let name = format!("{}.toml", approved.hash);
    let path = dir.join(&name);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata)
            if !metadata.is_file() || metadata.uid() != rustix::process::geteuid().as_raw() =>
        {
            return Err(std::io::Error::other(
                "the approved copy's place holds something else",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    crate::persist::store::write_private(&dir, &name, approved.text.as_bytes())
}

/// The answer the core gets when the Git service cannot take a command, so that it does not
/// wait for one forever.
fn git_busy(command: crate::core::git::GitCommand) -> Option<crate::core::git::GitEvent> {
    use crate::core::git::{GitCommand, GitError, GitEvent};
    let busy = || GitError::Env {
        message: "the Git service is busy".to_string(),
    };
    Some(match command {
        GitCommand::Discover { request, .. } => GitEvent::Discovered {
            request,
            result: Err(busy()),
        },
        GitCommand::Open { env, root } => GitEvent::Opened {
            env,
            root,
            result: Err(busy()),
        },
        GitCommand::Status { env, root } => GitEvent::Status {
            env,
            root,
            result: Err(busy()),
        },
        GitCommand::IndexText {
            buffer,
            serial,
            path,
            ..
        } => GitEvent::IndexText {
            buffer,
            serial,
            path,
            result: Err(busy()),
        },
        GitCommand::Blame { request, .. } => GitEvent::Blame {
            request,
            result: Err(busy()),
        },
        GitCommand::Close { .. } => return None,
    })
}

/// What the core learns when an agent command cannot be queued (design §4.7): a start or a
/// prompt fails, and a mode change or an answer to the agent is reported as not made; the
/// others are dropped. The ACP service keeps room in its queue for the answers to the agents'
/// requests, which it bounds, and for stopping, cancelling, and signing in, so that those are
/// queued while it runs.
fn agent_busy(
    command: crate::core::agent::protocol::AgentCommand,
) -> Option<crate::core::agent::protocol::AgentEvent> {
    use crate::core::agent::protocol::{AgentCommand, AgentEvent};
    const BUSY: &str = "the agent service is busy";
    match command {
        AgentCommand::Start { session, .. } | AgentCommand::Authenticate { session, .. } => {
            Some(AgentEvent::StartFailed {
                session,
                error: BUSY.into(),
            })
        }
        AgentCommand::Prompt { session, turn, .. } => Some(AgentEvent::TurnEnded {
            session,
            turn,
            result: Err(BUSY.into()),
        }),
        AgentCommand::Reply { session, .. }
        | AgentCommand::ReadFile { session, .. }
        | AgentCommand::RunTerminal { session, .. }
        | AgentCommand::SetMode { session, .. } => Some(AgentEvent::Notice {
            session,
            text: BUSY.into(),
        }),
        AgentCommand::Cancel { .. } | AgentCommand::Stop { .. } | AgentCommand::ReadLog { .. } => {
            None
        }
    }
}

/// What the core learns when an LSP command cannot be queued (design §4.7): a document
/// change makes the document go whole with its next change, a request fails as busy, and a
/// start fails; the others are dropped.
fn lsp_busy(
    command: crate::core::lsp::protocol::LspCommand,
) -> Option<crate::core::lsp::protocol::LspEvent> {
    use crate::core::lsp::protocol::{LspCommand, LspEvent};
    match command {
        LspCommand::Notify { key, notification } => Some(LspEvent::Overflow {
            key,
            uri: notification.uri().cloned(),
        }),
        LspCommand::Request { key, id, .. } => Some(LspEvent::Response {
            key,
            id,
            result: Err("the language server service is busy".into()),
        }),
        LspCommand::Start { key, .. } => Some(LspEvent::StartFailed {
            key,
            error: "the language server service is busy".into(),
        }),
        LspCommand::FindRoots { buffer, .. } => Some(LspEvent::RootsFound {
            buffer,
            roots: Vec::new(),
        }),
        LspCommand::Cancel { .. }
        | LspCommand::Reply { .. }
        | LspCommand::Stop { .. }
        | LspCommand::ReadLog { .. } => None,
    }
}

/// What the core learns when a remote command cannot be queued, so that nothing waits for an
/// answer that will not come. `running` says whether there is a remote service at all.
fn remote_busy(
    command: crate::core::remote::RemoteCommand,
    running: bool,
) -> Option<crate::core::remote::RemoteEvent> {
    use crate::core::remote::{EnvState, RemoteCommand, RemoteEvent};
    let message = if running {
        "the remote service is busy"
    } else {
        "remote environments cannot be used here"
    }
    .to_string();
    match command {
        RemoteCommand::Connect(env) | RemoteCommand::Reconnect(env) => Some(RemoteEvent::Status {
            env,
            state: EnvState::Failed { message },
        }),
        RemoteCommand::ListContainers => Some(RemoteEvent::Containers(Err(message))),
        RemoteCommand::ContainerUp { .. } => Some(RemoteEvent::ContainerUpDone(Err(message))),
        RemoteCommand::Disconnect(_)
        | RemoteCommand::AskpassAnswer { .. }
        | RemoteCommand::Shown(_) => None,
    }
}

/// A one-slot channel where each new value replaces the previous one: a worker always sees the
/// newest request, and older ones are dropped unprocessed.
///
/// # Examples
///
/// ```
/// use guru::app::dispatch::LatestSlot;
///
/// let (slot, receiver) = LatestSlot::new();
/// slot.publish(1);
/// slot.publish(2);
/// assert_eq!(*receiver.borrow(), Some(2));
/// ```
#[derive(Debug)]
pub struct LatestSlot<T> {
    sender: watch::Sender<Option<T>>,
}

impl<T> LatestSlot<T> {
    /// Creates a slot and the worker's receiver.
    #[must_use]
    pub fn new() -> (Self, watch::Receiver<Option<T>>) {
        let (sender, receiver) = watch::channel(None);
        (Self { sender }, receiver)
    }

    /// Replaces the pending value; never waits.
    pub fn publish(&self, value: T) {
        self.sender.send_replace(Some(value));
    }
}

/// The most requests that wait for room in the journal writer's queue before undo file
/// requests are dropped (review M9 M-5).
pub const BACKLOG_LIMIT: usize = crate::persist::QUEUE;

/// How long the event loop waits before it tries again to send what waits for the journal
/// writer, when nothing else happens.
pub const BACKLOG_RETRY: Duration = Duration::from_millis(50);

/// The answer to an undo file request that is not sent: there is no undo file.
fn no_undo_file(load: &UndoLoad) -> Event {
    Event::Service(ServiceMessage::UndoRead {
        buffer: load.buffer,
        revision: load.revision,
        result: UndoRead::None,
    })
}

/// Carries out the core's effects.
#[derive(Debug)]
pub struct Dispatcher {
    files: mpsc::Sender<FileRequest>,
    clipboard: Option<std_mpsc::SyncSender<ClipboardRequest>>,
    timers: DelayQueue<TimerId>,
    timer_keys: HashMap<TimerId, Key>,
    /// Escape sequences for the terminal (OSC 52), written between frames.
    terminal_writes: Vec<String>,
    persist: Option<std_mpsc::SyncSender<PersistRequest>>,
    registry: Option<RecoveryRegistry>,
    /// Buffers whose journal batches were lost to a full queue.
    resync: HashSet<BufferId>,
    /// Find and remove requests waiting for room in the writer's queue, in order.
    backlog: VecDeque<PersistRequest>,
    /// The background search worker.
    search: Option<super::search::SearchWorker>,
    /// The syntax worker.
    syntax: Option<super::syntax::SyntaxWorker>,
    /// The diff worker.
    diff: Option<super::diff::DiffWorker>,
    /// The Git service.
    git: Option<crate::git::GitService>,
    /// Runs captured shell commands.
    jobs: Option<super::jobs::JobRunner>,
    /// Runs background jobs.
    background: Option<super::jobs::BackgroundJobs>,
    /// The picker service.
    picker: Option<std_mpsc::SyncSender<PickerRequest>>,
    /// The LSP service.
    lsp: Option<crate::lsp::LspService>,
    /// The ACP service.
    acp: Option<crate::acp::AcpService>,
    /// The remote service.
    remote: Option<super::remote::RemoteService>,
    /// The state file, for writes before exit (trust decisions).
    state: Option<crate::persist::StateStore>,
    /// The latest write of the state file. Each write waits for the one before, so that
    /// they reach the file in the order they were made.
    state_write: Option<tokio::task::JoinHandle<()>>,
    /// Reports background state-save failures back to the editor.
    services: Option<mpsc::Sender<ServiceMessage>>,
}

impl Dispatcher {
    /// Creates a dispatcher that sends file requests to `files`.
    #[must_use]
    pub fn new(files: mpsc::Sender<FileRequest>) -> Self {
        Self {
            files,
            clipboard: None,
            timers: DelayQueue::new(),
            timer_keys: HashMap::new(),
            terminal_writes: Vec::new(),
            persist: None,
            registry: None,
            resync: HashSet::new(),
            backlog: VecDeque::new(),
            search: None,
            syntax: None,
            diff: None,
            git: None,
            jobs: None,
            background: None,
            picker: None,
            lsp: None,
            acp: None,
            remote: None,
            state: None,
            state_write: None,
            services: None,
        }
    }

    /// Reports background state-save errors back to the editor through `services`.
    #[must_use]
    pub fn with_services(mut self, services: mpsc::Sender<ServiceMessage>) -> Self {
        self.services = Some(services);
        self
    }

    /// Runs background jobs (`:grep`, `:make`) with `jobs`.
    #[must_use]
    pub fn with_background_jobs(mut self, jobs: super::jobs::BackgroundJobs) -> Self {
        self.background = Some(jobs);
        self
    }

    /// Stops the shell commands and background jobs that run, and returns their tasks, for
    /// the editor to wait for as it exits.
    pub fn stop_jobs(&mut self) -> Vec<tokio::task::JoinHandle<()>> {
        let mut tasks = self
            .jobs
            .as_mut()
            .map(super::jobs::JobRunner::stop_all)
            .unwrap_or_default();
        if let Some(background) = self.background.as_mut() {
            tasks.extend(background.stop_all());
        }
        tasks
    }

    /// Runs captured shell commands with `jobs`.
    #[must_use]
    pub fn with_jobs(mut self, jobs: super::jobs::JobRunner) -> Self {
        self.jobs = Some(jobs);
        self
    }

    /// Sends search jobs to the background search worker.
    #[must_use]
    pub fn with_search(mut self, worker: super::search::SearchWorker) -> Self {
        self.search = Some(worker);
        self
    }

    /// Sends Git's commands to the Git service.
    #[must_use]
    pub fn with_git(mut self, service: crate::git::GitService) -> Self {
        self.git = Some(service);
        self
    }

    /// Sends diff mode's comparisons and Git's change signs to the diff worker.
    #[must_use]
    pub fn with_diff(mut self, worker: super::diff::DiffWorker) -> Self {
        self.diff = Some(worker);
        self
    }

    /// Sends parses and highlight jobs to the syntax worker.
    #[must_use]
    pub fn with_syntax(mut self, worker: super::syntax::SyntaxWorker) -> Self {
        self.syntax = Some(worker);
        self
    }

    /// Sends recovery requests to the journal writer, and publishes each journal batch's text
    /// in `registry` for final snapshots.
    #[must_use]
    pub fn with_persist(
        mut self,
        persist: std_mpsc::SyncSender<PersistRequest>,
        registry: RecoveryRegistry,
    ) -> Self {
        self.persist = Some(persist);
        self.registry = Some(registry);
        self
    }

    /// Asks the journal writer to stop; a clean exit removes this session's recovery data.
    /// Never waits: if the writer's queue is full, it stops when the queue closes and keeps
    /// the data.
    pub fn stop_persist(&mut self, clean: bool) {
        if self.flush_backlog()
            && let Some(persist) = &self.persist
            && persist
                .try_send(PersistRequest::Shutdown { clean })
                .is_err()
        {
            tracing::warn!("could not ask the journal writer to stop");
        }
        self.persist = None;
    }

    /// Sends the backlog of recovery requests; returns `true` once it is empty.
    fn flush_backlog(&mut self) -> bool {
        let Some(persist) = &self.persist else {
            self.backlog.clear();
            return true;
        };
        while let Some(request) = self.backlog.pop_front() {
            match persist.try_send(request) {
                Ok(()) => {}
                Err(std_mpsc::TrySendError::Full(request)) => {
                    self.backlog.push_front(request);
                    return false;
                }
                Err(std_mpsc::TrySendError::Disconnected(_)) => {
                    tracing::warn!("the journal writer has stopped");
                    self.backlog.clear();
                    return true;
                }
            }
        }
        true
    }

    fn journal(&mut self, mut batch: Box<JournalBatch>, feedback: &mut Vec<Event>) {
        if let Some(registry) = &self.registry {
            registry.publish(batch.buffer, &batch.text, batch.seq);
        }
        let buffer = batch.buffer;
        if self.resync.contains(&buffer) {
            batch.resync = true;
        }
        let problem = if self.persist.is_none() {
            None
        } else if !self.flush_backlog() {
            Some("the journal writer is busy")
        } else {
            match self
                .persist
                .as_ref()
                .map(|persist| persist.try_send(PersistRequest::Journal(batch)))
            {
                Some(Ok(())) | None => {
                    self.resync.remove(&buffer);
                    None
                }
                Some(Err(std_mpsc::TrySendError::Full(_))) => Some("the journal writer is busy"),
                Some(Err(std_mpsc::TrySendError::Disconnected(_))) => {
                    Some("the journal writer has stopped")
                }
            }
        };
        if let Some(problem) = problem {
            self.resync.insert(buffer);
            feedback.push(Event::Service(ServiceMessage::RecoveryStatus {
                buffer,
                problem: Some(problem.to_string()),
            }));
        }
    }

    /// Queues a find, remove, or undo file request behind any backlog.
    ///
    /// The backlog is bounded (review M9 M-5): an undo file written while an older write of the
    /// same file still waits replaces that write, and past [`BACKLOG_LIMIT`] requests an undo
    /// file is not written (the file itself was) and an undo file asked for is answered as
    /// missing. Finds and removes are never dropped: they are small, and their order matters.
    fn persist_in_order(&mut self, request: PersistRequest, feedback: &mut Vec<Event>) {
        if self.persist.is_none() {
            match request {
                PersistRequest::Find {
                    buffer,
                    explicit: true,
                    ..
                } => feedback.push(Event::Service(ServiceMessage::RecoveryFound {
                    buffer,
                    explicit: true,
                    found: None,
                })),
                PersistRequest::LoadUndo(load) => feedback.push(no_undo_file(&load)),
                _ => {}
            }
            return;
        }
        let request = match request {
            PersistRequest::SaveUndo(save) => match self.superseded_save(&save.location) {
                Some(waiting) => {
                    *waiting = PersistRequest::SaveUndo(save);
                    let _ = self.flush_backlog();
                    return;
                }
                None => PersistRequest::SaveUndo(save),
            },
            other => other,
        };
        if self.backlog.len() >= BACKLOG_LIMIT {
            match request {
                PersistRequest::SaveUndo(save) => {
                    tracing::warn!(
                        path = %save.location,
                        "the journal writer is busy; undo file not written"
                    );
                    return;
                }
                PersistRequest::LoadUndo(load) => {
                    tracing::warn!(
                        path = %load.location,
                        "the journal writer is busy; undo file not read"
                    );
                    feedback.push(no_undo_file(&load));
                    return;
                }
                other => self.backlog.push_back(other),
            }
        } else {
            self.backlog.push_back(request);
        }
        let _ = self.flush_backlog();
    }

    /// The waiting write of `location`'s undo file that a newer write replaces: the backlog's
    /// last request about that undo file, if it is a write.
    fn superseded_save(&mut self, location: &Location) -> Option<&mut PersistRequest> {
        self.backlog
            .iter_mut()
            .rev()
            .find(|request| match request {
                PersistRequest::SaveUndo(save) => save.location == *location,
                PersistRequest::LoadUndo(load) => load.location == *location,
                _ => false,
            })
            .filter(|request| matches!(request, PersistRequest::SaveUndo(_)))
    }

    /// Sends what waits for room in the journal writer's queue (review M9 M-5). The event loop
    /// calls it as it goes round, and again after [`BACKLOG_RETRY`] while anything waits.
    pub fn flush_persist_backlog(&mut self) {
        if !self.backlog.is_empty() {
            let _ = self.flush_backlog();
        }
    }

    /// Returns `true` while requests wait for room in the journal writer's queue.
    #[must_use]
    pub fn has_persist_backlog(&self) -> bool {
        !self.backlog.is_empty()
    }

    /// Waits for the state file's writes to finish, so that the last write at exit comes
    /// after them.
    pub async fn finish_state_writes(&mut self) {
        if let Some(write) = self.state_write.take() {
            let _ = write.await;
        }
    }

    /// Writes the state file with `store` when the core asks to.
    #[must_use]
    pub fn with_state(mut self, store: crate::persist::StateStore) -> Self {
        self.state = Some(store);
        self
    }

    /// Sends LSP commands to the LSP service.
    #[must_use]
    pub fn with_lsp(mut self, lsp: crate::lsp::LspService) -> Self {
        self.lsp = Some(lsp);
        self
    }

    /// Sends agent commands to the ACP service.
    #[must_use]
    pub fn with_acp(mut self, acp: crate::acp::AcpService) -> Self {
        self.acp = Some(acp);
        self
    }

    /// Sends remote commands (`:Remote`, `:Container`, connections) to the remote service.
    #[must_use]
    pub fn with_remote(mut self, remote: super::remote::RemoteService) -> Self {
        self.remote = Some(remote);
        self
    }

    /// Sends picker requests to the picker service.
    #[must_use]
    pub fn with_picker(mut self, picker: std_mpsc::SyncSender<PickerRequest>) -> Self {
        self.picker = Some(picker);
        self
    }

    /// Sends a request to the picker service without waiting; returns `false` if it could
    /// not be sent.
    fn to_picker(&self, request: PickerRequest) -> bool {
        let Some(picker) = &self.picker else {
            return false;
        };
        match picker.try_send(request) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, "could not send a request to the picker service");
                false
            }
        }
    }

    /// Sends clipboard requests to the clipboard service.
    #[must_use]
    pub fn with_clipboard(mut self, clipboard: std_mpsc::SyncSender<ClipboardRequest>) -> Self {
        self.clipboard = Some(clipboard);
        self
    }

    /// Takes the escape sequences waiting to be written to the terminal.
    pub fn take_terminal_writes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.terminal_writes)
    }

    /// Carries out one effect without waiting. Events the core must see in reply (such as a
    /// failed request) are appended to `feedback`. Returns the exit status for
    /// [`Effect::Exit`].
    pub fn dispatch(&mut self, effect: Effect, feedback: &mut Vec<Event>) -> Option<ExitStatus> {
        match effect {
            Effect::LoadFile {
                buffer,
                location,
                binary,
                encoding,
            } => {
                let request = FileRequest::Load {
                    buffer,
                    location,
                    binary,
                    encoding,
                };
                if let Err(error) = self.files.try_send(request) {
                    tracing::warn!(%error, "could not queue a file to read");
                    let (kind, detail) = match error {
                        mpsc::error::TrySendError::Full(_) => {
                            (LoadFailureKind::Busy, "the file service is busy")
                        }
                        mpsc::error::TrySendError::Closed(_) => {
                            (LoadFailureKind::Other, "the file service has stopped")
                        }
                    };
                    feedback.push(Event::Service(ServiceMessage::FileLoaded {
                        buffer,
                        result: Err(LoadFailure {
                            kind,
                            detail: detail.to_string(),
                        }),
                    }));
                }
                None
            }
            Effect::WriteFile(request) => {
                let reply = (request.buffer, request.revision, request.location.clone());
                if let Err(error) = self.files.try_send(FileRequest::Write(request)) {
                    tracing::warn!(%error, "could not queue a file to write");
                    let (buffer, revision, location) = reply;
                    feedback.push(Event::Service(ServiceMessage::FileWritten {
                        buffer,
                        revision,
                        location,
                        result: Err(WriteFailure::Busy),
                    }));
                }
                None
            }
            Effect::CheckFile {
                buffer,
                location,
                expected,
            } => {
                // A check that cannot be queued is skipped; the next one catches up.
                let _ = self.files.try_send(FileRequest::Check {
                    buffer,
                    location,
                    expected,
                });
                None
            }
            Effect::WatchFile { buffer, location } => {
                if self
                    .files
                    .try_send(FileRequest::Watch { buffer, location })
                    .is_err()
                {
                    tracing::warn!("could not queue a file to watch");
                }
                None
            }
            Effect::UnwatchFile { buffer } => {
                let _ = self.files.try_send(FileRequest::Unwatch { buffer });
                None
            }
            Effect::ClassifyFile { buffer, location } => {
                // Unanswered, the buffer counts as on the skip list and is not journaled
                // until its file is read or written; report that, rather than wait silently.
                if self
                    .files
                    .try_send(FileRequest::Classify { buffer, location })
                    .is_err()
                {
                    feedback.push(Event::Service(ServiceMessage::Busy {
                        service: ServiceName::Files,
                    }));
                }
                None
            }
            Effect::ListDirectory { id, location } => {
                // A listing that cannot be queued fails the completion at once, as one of a
                // directory that cannot be read does, rather than leave it waiting (finding
                // M-11).
                if self
                    .files
                    .try_send(FileRequest::ListDirectory { id, location })
                    .is_err()
                {
                    tracing::warn!("could not queue a directory listing");
                    feedback.push(Event::Service(ServiceMessage::DirectoryListed {
                        id,
                        entries: None,
                    }));
                }
                None
            }
            Effect::ListTree { location } => {
                // A listing that cannot be queued shows as a failure in the tree, which `R`
                // asks for again.
                if self
                    .files
                    .try_send(FileRequest::ListTree {
                        location: location.clone(),
                    })
                    .is_err()
                {
                    feedback.push(Event::Service(ServiceMessage::TreeListed {
                        location,
                        result: Err("the file service is busy".to_string()),
                    }));
                }
                None
            }
            Effect::TreeOperation(operation) => {
                if let Err(error) = self.files.try_send(FileRequest::TreeOperation(operation)) {
                    let FileRequest::TreeOperation(operation) = error.into_inner() else {
                        return None;
                    };
                    feedback.push(Event::Service(ServiceMessage::TreeOperationDone {
                        operation,
                        result: Err("the file service is busy; try again".to_string()),
                    }));
                }
                None
            }
            Effect::WatchDirectory { location } => {
                // A watch that cannot be queued only means changes are not seen until `R`.
                if self
                    .files
                    .try_send(FileRequest::WatchDirectory { location })
                    .is_err()
                {
                    tracing::warn!("could not queue a directory watch");
                }
                None
            }
            Effect::UnwatchDirectory { location } => {
                if self
                    .files
                    .try_send(FileRequest::UnwatchDirectory { location })
                    .is_err()
                {
                    tracing::warn!("could not queue the end of a directory watch");
                }
                None
            }
            Effect::LoadConfig { path, project } => {
                // The user asked for it (`:Config reload`): say that it did not happen.
                if self
                    .files
                    .try_send(FileRequest::LoadConfig { path, project })
                    .is_err()
                {
                    tracing::warn!("could not queue reading the configuration");
                    feedback.push(Event::Service(ServiceMessage::Busy {
                        service: ServiceName::Files,
                    }));
                }
                None
            }
            Effect::LoadTheme { name, path } => {
                // The user asked for it (`:colorscheme`): say that it did not happen.
                if self
                    .files
                    .try_send(FileRequest::LoadTheme { name, path })
                    .is_err()
                {
                    tracing::warn!("could not queue reading a theme");
                    feedback.push(Event::Service(ServiceMessage::Busy {
                        service: ServiceName::Files,
                    }));
                }
                None
            }
            Effect::CheckDirectory { location } => {
                // A check that cannot be queued leaves the directory as set, unchecked: say
                // so, so that the user can run `:cd` again.
                if self
                    .files
                    .try_send(FileRequest::CheckDirectory { location })
                    .is_err()
                {
                    tracing::warn!("could not queue a directory check");
                    feedback.push(Event::Service(ServiceMessage::Busy {
                        service: ServiceName::Files,
                    }));
                }
                None
            }
            Effect::SetTimer { id, after } => {
                if let Some(key) = self.timer_keys.remove(&id) {
                    self.timers.remove(&key);
                }
                let key = self.timers.insert(id, after);
                self.timer_keys.insert(id, key);
                None
            }
            Effect::CancelTimer { id } => {
                if let Some(key) = self.timer_keys.remove(&id) {
                    self.timers.remove(&key);
                }
                None
            }
            Effect::SetClipboard {
                selection,
                text,
                terminal: true,
            } => {
                // The core checked the size limit; a sequence is always built.
                if let Some(sequence) = crate::ui::osc52::sequence(selection, text.as_str()) {
                    self.terminal_writes.push(sequence);
                }
                None
            }
            Effect::SetClipboard {
                selection,
                text,
                terminal: false,
            } => {
                let request = ClipboardRequest::Set { selection, text };
                let failed = match &self.clipboard {
                    Some(clipboard) => match clipboard.try_send(request) {
                        Ok(()) => None,
                        Err(
                            std_mpsc::TrySendError::Full(request)
                            | std_mpsc::TrySendError::Disconnected(request),
                        ) => Some(request),
                    },
                    None => Some(request),
                };
                if let Some(ClipboardRequest::Set { selection, text }) = failed {
                    tracing::warn!("could not queue a clipboard write");
                    feedback.push(Event::Service(ServiceMessage::ClipboardWriteFailed {
                        selection,
                        text,
                    }));
                }
                None
            }
            Effect::ReadClipboard { selection, request } => {
                let sent = self.clipboard.as_ref().is_some_and(|c| {
                    c.try_send(ClipboardRequest::Get { selection, request })
                        .is_ok()
                });
                if !sent {
                    feedback.push(Event::Service(ServiceMessage::ClipboardText {
                        selection,
                        request,
                        text: None,
                    }));
                }
                None
            }
            Effect::Journal(batch) => {
                self.journal(batch, feedback);
                None
            }
            Effect::FindRecovery {
                buffer,
                location,
                explicit,
                skip_listed,
            } => {
                let request = PersistRequest::Find {
                    buffer,
                    location,
                    explicit,
                    skip_listed,
                };
                self.persist_in_order(request, feedback);
                None
            }
            Effect::SaveUndo(save) => {
                self.persist_in_order(PersistRequest::SaveUndo(save), feedback);
                None
            }
            Effect::LoadUndo(load) => {
                self.persist_in_order(PersistRequest::LoadUndo(load), feedback);
                None
            }
            Effect::RemoveRecovery { buffer, found } => {
                self.persist_in_order(PersistRequest::Remove { buffer, found }, feedback);
                None
            }
            Effect::Search(job) => {
                // Without a worker (in tests), counts and previews are not shown.
                if let Some(worker) = &self.search {
                    worker.submit(*job);
                }
                None
            }
            // Without a worker (in tests), buffers show as plain text.
            Effect::Parse(job) => {
                if let Some(worker) = &self.syntax {
                    worker.parse(*job);
                }
                None
            }
            Effect::Highlight(job) => {
                if let Some(worker) = &self.syntax {
                    worker.highlight(*job);
                }
                None
            }
            Effect::Git(command) => {
                let refused = match &self.git {
                    Some(git) => git.send(*command).err(),
                    None => Some(command),
                };
                if let Some(command) = refused
                    && let Some(event) = git_busy(*command)
                {
                    feedback.push(Event::Service(ServiceMessage::Git(Box::new(event))));
                }
                None
            }
            // Without a worker (in tests), the comparison is made when a command needs it.
            Effect::Diff(job) => {
                if let Some(worker) = &self.diff {
                    worker.submit(*job);
                }
                None
            }
            Effect::RunShell(job) => {
                match (&mut self.jobs, &job.mode) {
                    (Some(jobs), ShellMode::Captured { .. }) => jobs.start(*job),
                    _ => feedback.push(Event::Service(ServiceMessage::ShellDone {
                        id: job.id,
                        result: Err("guru: shell commands cannot run here".to_string()),
                    })),
                }
                None
            }
            Effect::CancelShell { id } => {
                if let Some(jobs) = &mut self.jobs {
                    jobs.cancel(id);
                }
                None
            }
            Effect::StartJob(job) => {
                match &mut self.background {
                    Some(jobs) => jobs.start(*job),
                    None => feedback.push(Event::Service(ServiceMessage::JobDone {
                        id: job.id,
                        result: Err("guru: jobs cannot run here".to_string()),
                    })),
                }
                None
            }
            Effect::StopJob { id } => {
                if let Some(jobs) = &mut self.background {
                    jobs.stop(id);
                }
                None
            }
            Effect::PickerOpen { id, feed } => {
                if !self.to_picker(PickerRequest::Open { id, feed }) {
                    feedback.push(Event::Service(ServiceMessage::PickerResults(Box::new(
                        PickerResults {
                            id,
                            note: Some("guru: the picker service is not available".to_string()),
                            ..PickerResults::default()
                        },
                    ))));
                }
                None
            }
            // A lost query or close leaves the picker service with an older query, or with a
            // picker the next one replaces; a lost preview is not shown.
            Effect::PickerQuery { id, query } => {
                let _ = self.to_picker(PickerRequest::Query { id, query });
                None
            }
            Effect::PickerClose { id } => {
                let _ = self.to_picker(PickerRequest::Close { id });
                None
            }
            Effect::PickerExport { id } => {
                if !self.to_picker(PickerRequest::Export { id }) {
                    feedback.push(Event::Service(ServiceMessage::PickerExported {
                        id,
                        items: Vec::new(),
                        more: false,
                    }));
                }
                None
            }
            Effect::PickerPreview(request) => {
                let _ = self.to_picker(PickerRequest::Preview(request));
                None
            }
            // The event loop suspends; a dispatcher has no terminal.
            Effect::Suspend => {
                feedback.push(Event::Service(ServiceMessage::Resumed));
                None
            }
            Effect::ReadApprovedConfig { hash } => {
                if let Err(error) = self
                    .files
                    .try_send(FileRequest::ReadApprovedConfig { hash: hash.clone() })
                {
                    tracing::warn!(%error, "could not queue reading the approved configuration");
                    feedback.push(Event::Service(ServiceMessage::ApprovedConfigRead {
                        hash,
                        result: Err("the file service is busy".to_string()),
                    }));
                }
                None
            }
            Effect::FindProjectConfig { dir } => {
                if self
                    .files
                    .try_send(FileRequest::FindProjectConfig { dir })
                    .is_err()
                {
                    tracing::warn!("could not queue looking for the project configuration");
                }
                None
            }
            Effect::SaveState {
                state,
                limit,
                approved,
            } => {
                if let Some(store) = self.state.clone() {
                    // Written in the background, after the writes before; the write at exit
                    // waits for them and merges again.
                    let before = self.state_write.take();
                    let services = self.services.clone();
                    self.state_write = Some(tokio::spawn(async move {
                        if let Some(before) = before {
                            let _ = before.await;
                        }
                        let write = tokio::task::spawn_blocking(move || {
                            let mut errors = Vec::new();
                            if let Err(error) = store.save(&state, limit) {
                                tracing::warn!(%error, "the state file was not written");
                                errors.push(format!(
                                    "guru: the state file was not written: {}",
                                    crate::core::text::make_visible(&error.to_string())
                                ));
                            }
                            if let Some(approved) = approved
                                && let Err(error) = keep_approved_copy(&store, &approved)
                            {
                                tracing::warn!(
                                    %error,
                                    "the approved project configuration was not kept"
                                );
                                errors.push(format!(
                                    "guru: the approved project configuration was not kept: {}",
                                    crate::core::text::make_visible(&error.to_string())
                                ));
                            }
                            errors
                        });
                        if let Ok(errors) = write.await
                            && let Some(services) = services
                        {
                            for message in errors {
                                let _ =
                                    services.try_send(ServiceMessage::StateSaveFailed { message });
                            }
                        }
                    }));
                }
                None
            }
            Effect::Lsp(command) => {
                let refused = match &self.lsp {
                    Some(lsp) => lsp.send(*command).err(),
                    None => Some(command),
                };
                if let Some(command) = refused
                    && let Some(event) = lsp_busy(*command)
                {
                    feedback.push(Event::Service(ServiceMessage::Lsp(Box::new(event))));
                }
                None
            }
            Effect::Agent(command) => {
                let refused = match &self.acp {
                    Some(acp) => acp.send(*command).err(),
                    None => Some(command),
                };
                if let Some(command) = refused
                    && let Some(event) = agent_busy(*command)
                {
                    feedback.push(Event::Service(ServiceMessage::Agent(Box::new(event))));
                }
                None
            }
            Effect::Remote(command) => {
                let refused = match &self.remote {
                    Some(remote) => remote.send(*command).err(),
                    None => Some(command),
                };
                if let Some(command) = refused
                    && let Some(event) = remote_busy(*command, self.remote.is_some())
                {
                    feedback.push(Event::Service(ServiceMessage::Remote(Box::new(event))));
                }
                None
            }
            #[cfg(feature = "test-util")]
            Effect::DebugPanicTask => {
                drop(tokio::spawn(async {
                    panic!("DebugPanic: background task crash requested by a test");
                }));
                None
            }
            Effect::Exit(status) => Some(status),
        }
    }

    /// Returns `true` if any timer is pending.
    #[must_use]
    pub fn has_timers(&self) -> bool {
        !self.timers.is_empty()
    }

    /// Waits for the next timer; only call when [`Dispatcher::has_timers`] is `true`.
    pub async fn next_timer(&mut self) -> Option<TimerId> {
        let expired = self.timers.next().await?;
        let id = expired.into_inner();
        self.timer_keys.remove(&id);
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approved_project_configuration_is_kept_privately_by_its_hash()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir()?;
        let store = crate::persist::StateStore::new(dir.path());
        let approved = crate::core::trust::ProjectConfigFile {
            root: EnvPath::new("/p")?,
            path: EnvPath::new("/p/.guru/config.toml")?,
            text: "[editor]\ntabstop = 4\n".into(),
            hash: "abc123".into(),
            commands: Vec::new(),
        };
        keep_approved_copy(&store, &approved)?;
        let copy = dir.path().join("trust/abc123.toml");
        assert_eq!(std::fs::read_to_string(&copy)?, approved.text);
        assert_eq!(
            std::fs::metadata(&copy)?.permissions().mode() & 0o777,
            0o600
        );
        let bad = crate::core::trust::ProjectConfigFile {
            hash: "../x".into(),
            ..approved
        };
        assert!(keep_approved_copy(&store, &bad).is_err());
        Ok(())
    }

    #[test]
    fn an_approved_copy_is_not_written_through_a_symbolic_link()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = crate::persist::StateStore::new(dir.path());
        std::fs::create_dir(dir.path().join("trust"))?;
        let elsewhere = dir.path().join("elsewhere");
        std::fs::write(&elsewhere, "kept")?;
        std::os::unix::fs::symlink(&elsewhere, dir.path().join("trust/abc.toml"))?;
        let approved = crate::core::trust::ProjectConfigFile {
            root: EnvPath::new("/p")?,
            path: EnvPath::new("/p/.guru/config.toml")?,
            text: "[editor]\n".into(),
            hash: "abc".into(),
            commands: Vec::new(),
        };
        assert!(keep_approved_copy(&store, &approved).is_err());
        assert_eq!(std::fs::read_to_string(&elsewhere)?, "kept");
        Ok(())
    }

    #[tokio::test]
    async fn a_linked_trust_directory_is_refused_and_existing_copies_are_replaced_whole()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir()?;
        let store = crate::persist::StateStore::new(dir.path());
        let first = crate::core::trust::ProjectConfigFile {
            root: EnvPath::new("/p")?,
            path: EnvPath::new("/p/.guru/config.toml")?,
            text: "[editor]\ntabstop = 2\n".into(),
            hash: "abc123".into(),
            commands: Vec::new(),
        };
        keep_approved_copy(&store, &first)?;
        let updated = crate::core::trust::ProjectConfigFile {
            text: "[editor]\ntabstop = 8\n".into(),
            ..first
        };
        keep_approved_copy(&store, &updated)?;
        let trust_dir = dir.path().join("trust");
        let copy = trust_dir.join("abc123.toml");
        assert_eq!(std::fs::read_to_string(&copy)?, updated.text);
        assert_eq!(
            std::fs::metadata(&copy)?.permissions().mode() & 0o777,
            0o600
        );
        let entries: Vec<_> = std::fs::read_dir(&trust_dir)?
            .map(|e| e.map(|entry| entry.file_name()))
            .collect::<Result<_, _>>()?;
        assert_eq!(entries, ["abc123.toml"], "no temporary file should remain");

        let linked_root = tempfile::tempdir()?;
        let elsewhere = linked_root.path().join("elsewhere");
        std::fs::create_dir(&elsewhere)?;
        std::os::unix::fs::symlink(&elsewhere, linked_root.path().join("trust"))?;
        let linked_store = crate::persist::StateStore::new(linked_root.path());
        assert!(keep_approved_copy(&linked_store, &updated).is_err());

        let (tx, _rx) = mpsc::channel(1);
        let (service_tx, mut service_rx) = mpsc::channel(4);
        let mut dispatcher = Dispatcher::new(tx)
            .with_state(linked_store)
            .with_services(service_tx);
        let mut feedback = Vec::new();
        let _ = dispatcher.dispatch(
            Effect::SaveState {
                state: Box::default(),
                limit: 100,
                approved: Some(Box::new(updated)),
            },
            &mut feedback,
        );
        dispatcher.finish_state_writes().await;
        let msg = service_rx.try_recv()?;
        assert!(
            matches!(&msg, ServiceMessage::StateSaveFailed { message } if message.contains("approved project configuration")),
            "expected StateSaveFailed, got {msg:?}"
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn state_writes_reach_the_file_in_the_order_they_were_made()
    -> Result<(), Box<dyn std::error::Error>> {
        // Decisions in one second tie, and the later write wins a tie: written out of order,
        // an earlier decision would replace a later one.
        let dir = tempfile::tempdir()?;
        let store = crate::persist::StateStore::new(dir.path());
        let (tx, _rx) = mpsc::channel(1);
        let mut dispatcher = Dispatcher::new(tx).with_state(store.clone());
        // Another instance holds the lock while the writes are made, so that writes not kept
        // in order would all wait for it and race when it is let go.
        let other = std::fs::File::create(dir.path().join(crate::persist::STATE_LOCK))?;
        other.lock()?;
        let decision = |i: usize| {
            if i.is_multiple_of(2) {
                crate::core::trust::TrustDecision::Trusted
            } else {
                crate::core::trust::TrustDecision::Revoked
            }
        };
        let last = 41;
        for i in 0..=last {
            let state = crate::core::state::SavedState {
                trust: vec![crate::core::trust::SavedTrust {
                    env: "local".into(),
                    root: "file:///p".into(),
                    decision: decision(i),
                    config_hash: None,
                    time: 100,
                }],
                ..crate::core::state::SavedState::default()
            };
            let mut feedback = Vec::new();
            let _ = dispatcher.dispatch(
                Effect::SaveState {
                    state: Box::new(state),
                    limit: 100,
                    approved: None,
                },
                &mut feedback,
            );
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        other.unlock()?;
        tokio::time::timeout(Duration::from_secs(30), dispatcher.finish_state_writes()).await?;
        let loaded = store.load(100);
        assert_eq!(
            loaded.state.trust.first().map(|t| t.decision),
            Some(decision(last))
        );
        Ok(())
    }
    use crate::core::location::{EnvPath, Location};
    use std::time::Duration;

    fn load_effect() -> Effect {
        Effect::LoadFile {
            buffer: BufferId::default(),
            location: Location::local(EnvPath::new("/f").expect("absolute path")),
            binary: false,
            encoding: None,
        }
    }

    fn failure(feedback: &[Event]) -> Option<(BufferId, LoadFailureKind)> {
        match feedback {
            [
                Event::Service(ServiceMessage::FileLoaded {
                    buffer,
                    result: Err(failure),
                }),
            ] => Some((*buffer, failure.kind)),
            _ => None,
        }
    }

    #[tokio::test]
    async fn a_full_queue_fails_the_load_instead_of_blocking() {
        let (tx, _rx) = mpsc::channel(1);
        let mut dispatcher = Dispatcher::new(tx);
        let mut feedback = Vec::new();
        assert_eq!(dispatcher.dispatch(load_effect(), &mut feedback), None);
        assert!(feedback.is_empty());
        assert_eq!(dispatcher.dispatch(load_effect(), &mut feedback), None);
        // The buffer is told its file will not be read, so it never waits in Loading
        // (finding M0-1.2).
        assert_eq!(
            failure(&feedback),
            Some((BufferId::default(), LoadFailureKind::Busy))
        );
    }

    #[tokio::test]
    async fn a_stopped_file_service_fails_the_load() {
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        let mut dispatcher = Dispatcher::new(tx);
        let mut feedback = Vec::new();
        assert_eq!(dispatcher.dispatch(load_effect(), &mut feedback), None);
        assert_eq!(
            failure(&feedback),
            Some((BufferId::default(), LoadFailureKind::Other))
        );
    }

    #[tokio::test]
    async fn requests_the_user_waits_for_are_answered_when_the_queue_is_full() {
        // Finding M-11: `:Config reload`, `:cd`, and file name completion were dropped
        // without a word when the file service's queue was full.
        let (tx, _rx) = mpsc::channel(1);
        let mut dispatcher = Dispatcher::new(tx);
        let mut feedback = Vec::new();
        let _ = dispatcher.dispatch(load_effect(), &mut feedback);
        assert!(feedback.is_empty());
        let dir = || Location::local(EnvPath::new("/d").expect("absolute path"));
        let files_busy = |feedback: &[Event]| {
            matches!(
                feedback,
                [Event::Service(ServiceMessage::Busy {
                    service: ServiceName::Files
                })]
            )
        };
        let path = EnvPath::new("/config.toml").expect("absolute path");
        let _ = dispatcher.dispatch(
            Effect::LoadConfig {
                path,
                project: None,
            },
            &mut feedback,
        );
        assert!(files_busy(&feedback), "{feedback:?}");
        feedback.clear();
        let _ = dispatcher.dispatch(Effect::CheckDirectory { location: dir() }, &mut feedback);
        assert!(files_busy(&feedback), "{feedback:?}");
        feedback.clear();
        let listing = Effect::ListDirectory {
            id: 7,
            location: dir(),
        };
        let _ = dispatcher.dispatch(listing, &mut feedback);
        assert!(
            matches!(
                feedback.as_slice(),
                [Event::Service(ServiceMessage::DirectoryListed {
                    id: 7,
                    entries: None
                })]
            ),
            "{feedback:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn timers_fire_and_can_be_replaced_or_cancelled() {
        let (tx, _rx) = mpsc::channel(1);
        let mut dispatcher = Dispatcher::new(tx);
        let mut feedback = Vec::new();
        let _ = dispatcher.dispatch(
            Effect::SetTimer {
                id: TimerId(1),
                after: Duration::from_secs(5),
            },
            &mut feedback,
        );
        let _ = dispatcher.dispatch(
            Effect::SetTimer {
                id: TimerId(2),
                after: Duration::from_secs(1),
            },
            &mut feedback,
        );
        let _ = dispatcher.dispatch(
            Effect::SetTimer {
                id: TimerId(1),
                after: Duration::from_secs(2),
            },
            &mut feedback,
        );
        assert_eq!(dispatcher.next_timer().await, Some(TimerId(2)));
        assert_eq!(dispatcher.next_timer().await, Some(TimerId(1)));
        assert!(!dispatcher.has_timers());
        let _ = dispatcher.dispatch(
            Effect::SetTimer {
                id: TimerId(3),
                after: Duration::from_secs(1),
            },
            &mut feedback,
        );
        let _ = dispatcher.dispatch(Effect::CancelTimer { id: TimerId(3) }, &mut feedback);
        assert!(!dispatcher.has_timers());
    }

    fn journal_effect(seq: u64) -> Effect {
        Effect::Journal(Box::new(JournalBatch {
            buffer: BufferId::default(),
            location: Location::local(EnvPath::new("/f").expect("absolute path")),
            fingerprint: None,
            records: Vec::new(),
            text: crate::core::text::Text::from("x"),
            seq,
            resync: false,
            skip_listed: false,
        }))
    }

    fn sent(requests: &std_mpsc::Receiver<PersistRequest>) -> Option<String> {
        requests.try_recv().ok().map(|request| match request {
            PersistRequest::Journal(batch) => {
                format!(
                    "journal {}{}",
                    batch.seq,
                    if batch.resync { " resync" } else { "" }
                )
            }
            PersistRequest::Find { .. } => "find".to_string(),
            PersistRequest::SaveUndo(_) => "save undo".to_string(),
            PersistRequest::LoadUndo(_) => "load undo".to_string(),
            PersistRequest::Remove { .. } => "remove".to_string(),
            PersistRequest::Shutdown { clean } => format!("shutdown {clean}"),
        })
    }

    fn busy(feedback: &[Event]) -> bool {
        matches!(
            feedback,
            [Event::Service(ServiceMessage::RecoveryStatus { problem: Some(p), .. })]
                if p.contains("busy")
        )
    }

    #[tokio::test]
    async fn a_full_journal_queue_marks_the_buffer_for_a_resync() {
        let (tx, _rx) = mpsc::channel(1);
        let (persist, requests) = std_mpsc::sync_channel(1);
        let registry = RecoveryRegistry::new();
        let mut dispatcher = Dispatcher::new(tx).with_persist(persist, registry);
        let mut feedback = Vec::new();
        let _ = dispatcher.dispatch(journal_effect(1), &mut feedback);
        assert!(feedback.is_empty());
        // The queue is full: the batch is dropped and the buffer reported unprotected.
        let _ = dispatcher.dispatch(journal_effect(2), &mut feedback);
        assert!(busy(&feedback), "{feedback:?}");
        feedback.clear();
        assert_eq!(sent(&requests).as_deref(), Some("journal 1"));
        // The next batch starts the journal again from its text.
        let _ = dispatcher.dispatch(journal_effect(3), &mut feedback);
        assert!(feedback.is_empty());
        assert_eq!(sent(&requests).as_deref(), Some("journal 3 resync"));
        let _ = dispatcher.dispatch(journal_effect(4), &mut feedback);
        assert_eq!(sent(&requests).as_deref(), Some("journal 4"));
    }

    #[tokio::test]
    async fn find_and_remove_requests_are_never_lost_or_reordered() {
        let (tx, _rx) = mpsc::channel(1);
        let (persist, requests) = std_mpsc::sync_channel(1);
        let mut dispatcher = Dispatcher::new(tx).with_persist(persist, RecoveryRegistry::new());
        let mut feedback = Vec::new();
        let location = Location::local(EnvPath::new("/f").expect("absolute path"));
        let buffer = BufferId::default();
        let _ = dispatcher.dispatch(journal_effect(1), &mut feedback);
        let remove = Effect::RemoveRecovery {
            buffer,
            found: false,
        };
        let _ = dispatcher.dispatch(remove, &mut feedback);
        let find = Effect::FindRecovery {
            buffer,
            location,
            explicit: false,
            skip_listed: false,
        };
        let _ = dispatcher.dispatch(find, &mut feedback);
        assert!(feedback.is_empty(), "they wait in the backlog");
        assert_eq!(sent(&requests).as_deref(), Some("journal 1"));
        // A batch never overtakes the backlog.
        let _ = dispatcher.dispatch(journal_effect(2), &mut feedback);
        assert!(busy(&feedback));
        assert_eq!(sent(&requests).as_deref(), Some("remove"));
        let _ = dispatcher.dispatch(journal_effect(3), &mut feedback);
        assert_eq!(sent(&requests).as_deref(), Some("find"));
        let _ = dispatcher.dispatch(journal_effect(4), &mut feedback);
        assert_eq!(sent(&requests).as_deref(), Some("journal 4 resync"));
        dispatcher.stop_persist(true);
        assert_eq!(sent(&requests).as_deref(), Some("shutdown true"));
    }

    fn undo_save(path: &str, nodes: usize) -> Effect {
        let mut tree = crate::core::undo::UndoTree::default();
        let mut text = crate::core::text::Text::from("");
        for i in 0..nodes {
            let edit = crate::core::text::Edit::insert(crate::core::text::ByteIdx::new(i), "x");
            let change = text
                .apply(&crate::core::text::Transaction::single(edit))
                .expect("applies");
            tree.record(
                &change,
                crate::core::text::Position::default(),
                Duration::ZERO,
            );
            tree.commit(1000);
        }
        Effect::SaveUndo(Box::new(crate::core::event::UndoSave {
            location: Location::local(EnvPath::new(path).expect("absolute path")),
            hash: [0; 32],
            tree,
        }))
    }

    fn undo_load(path: &str) -> Effect {
        Effect::LoadUndo(Box::new(crate::core::event::UndoLoad {
            buffer: BufferId::default(),
            revision: crate::core::buffer::Revision::default(),
            location: Location::local(EnvPath::new(path).expect("absolute path")),
            hash: [0; 32],
            text: crate::core::text::Text::from(""),
        }))
    }

    #[tokio::test]
    async fn a_newer_undo_file_write_replaces_one_that_waits() {
        // Regression (review M9 M-5): every write waited with its own copy of the tree.
        let (tx, _rx) = mpsc::channel(1);
        let (persist, requests) = std_mpsc::sync_channel(1);
        let mut dispatcher = Dispatcher::new(tx).with_persist(persist, RecoveryRegistry::new());
        let mut feedback = Vec::new();
        let _ = dispatcher.dispatch(journal_effect(1), &mut feedback);
        for nodes in 1..=3 {
            let _ = dispatcher.dispatch(undo_save("/a", nodes), &mut feedback);
        }
        let _ = dispatcher.dispatch(undo_save("/b", 1), &mut feedback);
        // A read of /a's undo file comes between: the write after it is a write of its own.
        let _ = dispatcher.dispatch(undo_load("/a"), &mut feedback);
        let _ = dispatcher.dispatch(undo_save("/a", 5), &mut feedback);
        assert!(feedback.is_empty());
        assert!(dispatcher.has_persist_backlog());
        let mut sent_in_order = Vec::new();
        while let Ok(request) = requests.recv_timeout(Duration::from_millis(100)) {
            sent_in_order.push(match request {
                PersistRequest::Journal(_) => "journal".to_string(),
                PersistRequest::SaveUndo(save) => {
                    format!("save {} {}", save.location, save.tree.len())
                }
                PersistRequest::LoadUndo(load) => format!("load {}", load.location),
                _ => "other".to_string(),
            });
            dispatcher.flush_persist_backlog();
        }
        assert_eq!(
            sent_in_order,
            ["journal", "save /a 4", "save /b 2", "load /a", "save /a 6"]
        );
        assert!(!dispatcher.has_persist_backlog());
    }

    #[tokio::test]
    async fn past_the_limit_undo_requests_are_answered_or_dropped_but_finds_wait() {
        let (tx, _rx) = mpsc::channel(1);
        let (persist, requests) = std_mpsc::sync_channel(1);
        let mut dispatcher = Dispatcher::new(tx).with_persist(persist, RecoveryRegistry::new());
        let mut feedback = Vec::new();
        let _ = dispatcher.dispatch(journal_effect(1), &mut feedback);
        for i in 0..BACKLOG_LIMIT {
            let _ = dispatcher.dispatch(undo_save(&format!("/f{i}"), 1), &mut feedback);
        }
        assert!(feedback.is_empty());
        let _ = dispatcher.dispatch(undo_save("/over", 1), &mut feedback);
        assert!(feedback.is_empty(), "a write is dropped");
        let _ = dispatcher.dispatch(undo_load("/over"), &mut feedback);
        assert!(matches!(
            feedback.as_slice(),
            [Event::Service(ServiceMessage::UndoRead {
                result: UndoRead::None,
                ..
            })]
        ));
        let find = Effect::FindRecovery {
            buffer: BufferId::default(),
            location: Location::local(EnvPath::new("/f").expect("absolute path")),
            explicit: false,
            skip_listed: false,
        };
        let _ = dispatcher.dispatch(find, &mut feedback);
        let mut finds = 0;
        let mut sent = 0;
        while let Ok(request) = requests.recv_timeout(Duration::from_millis(100)) {
            sent += 1;
            finds += usize::from(matches!(request, PersistRequest::Find { .. }));
            dispatcher.flush_persist_backlog();
        }
        assert_eq!((sent, finds), (BACKLOG_LIMIT + 2, 1));
    }

    #[tokio::test]
    async fn without_a_journal_writer_an_undo_file_is_answered_as_missing() {
        let (tx, _rx) = mpsc::channel(1);
        let mut dispatcher = Dispatcher::new(tx);
        let mut feedback = Vec::new();
        let _ = dispatcher.dispatch(undo_load("/a"), &mut feedback);
        assert!(matches!(
            feedback.as_slice(),
            [Event::Service(ServiceMessage::UndoRead {
                result: UndoRead::None,
                ..
            })]
        ));
    }

    #[tokio::test]
    async fn without_a_journal_writer_an_explicit_find_finds_nothing() {
        let (tx, _rx) = mpsc::channel(1);
        let mut dispatcher = Dispatcher::new(tx);
        let mut feedback = Vec::new();
        let _ = dispatcher.dispatch(journal_effect(1), &mut feedback);
        assert!(feedback.is_empty());
        let find = Effect::FindRecovery {
            buffer: BufferId::default(),
            location: Location::local(EnvPath::new("/f").expect("absolute path")),
            explicit: true,
            skip_listed: false,
        };
        let _ = dispatcher.dispatch(find, &mut feedback);
        assert!(matches!(
            feedback.as_slice(),
            [Event::Service(ServiceMessage::RecoveryFound {
                found: None,
                ..
            })]
        ));
    }

    #[tokio::test]
    async fn the_latest_slot_keeps_only_the_newest_value() {
        let (slot, mut receiver) = LatestSlot::new();
        for i in 0..10 {
            slot.publish(i);
        }
        assert!(receiver.changed().await.is_ok());
        assert_eq!(*receiver.borrow_and_update(), Some(9));
    }
}
