//! The picker service (design §14.2, plan M3.8): gathers the items of the open picker,
//! matches them against its query with `nucleo`, publishes the best, and reads previews.
//!
//! The service runs on a thread of its own and takes requests from a bounded channel.
//! `nucleo` matches on a small pool of threads of its own. While items come or the matcher
//! works, the thread ticks it and publishes what changed, at most once every [`TICK`], and
//! more often until a source's first items are published, so that they show at once;
//! otherwise it sleeps until the next request. Items come from:
//!
//! - the editor (buffers, recent files, commands, help tags), all at once;
//! - for files on the local machine, a parallel walk of its file system (the `ignore`
//!   crate), which skips hidden files and what `.gitignore` files exclude, as `rg --files`
//!   does;
//! - for files elsewhere, `git ls-files` in a trusted project only (design A12), else
//!   `rg --files`, else `find`, run through the environment;
//! - for live grep, `rg`, else `grep`, run again for each query after the previous search
//!   is stopped, so the latest query wins. The query is passed as one argument after `-e`,
//!   and the path after `--`, never through a shell (design A13). It is searched for as
//!   text, not as a pattern, so the Perl syntax of guru's own patterns (AGENTS §10.1) is
//!   never read in another dialect.
//!
//! Previews are read through the environment, at most [`PREVIEW_BYTES`] of a file. They are
//! highlighted on the runtime's blocking threads, and a newer request stops an older one.

use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ignore::{WalkBuilder, WalkState};
use nucleo::pattern::{CaseMatching, Normalization};
use nucleo::{Config, Injector, Matcher, Nucleo, Utf32String};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::core::event::ServiceMessage;
use crate::core::location::{EnvId, EnvPath, Location};
use crate::core::picker::{
    GrepLine, MAX_GREP_RESULTS, MAX_PICKER_EXPORT, MAX_PICKER_FILES, MAX_PICKER_RESULTS,
    PREVIEW_BYTES, PickTarget, PickedItem, PickerFeed, PickerItem, PickerResults, Preview,
    PreviewRequest, occurrences, parse_grep_line, preview_range,
};
use crate::core::syntax::{Parsers, highlight_lines, parse};
use crate::core::text::{LineIdx, Text};
use crate::env::{CommandSpec, EnvErrorKind, EnvHandle, EnvResolver, ProcessGroup, StdioSpec};

/// How many requests may wait.
pub const QUEUE: usize = 64;

/// How often the results are published while they change.
pub const TICK: Duration = Duration::from_millis(16);

/// How often the results are looked at until the first items come.
const FIRST_POLL: Duration = Duration::from_millis(2);

/// How long after a source starts the results are looked at every [`FIRST_POLL`].
const FIRST_POLL_SPAN: Duration = Duration::from_millis(100);

/// How long one tick waits for the matcher, in milliseconds.
const MATCH_WAIT_MS: u64 = 4;

/// How many ticks an export waits for the matcher to finish matching the query: a second.
const EXPORT_TICKS: u32 = 250;

/// The longest record read from a command's output; the rest of a longer one is skipped.
const MAX_RECORD: usize = 64 * 1024;

/// The most characters of a matching line that live grep keeps.
const MAX_GREP_TEXT: usize = 1000;

/// How much of a file is looked at for NUL bytes to tell it is binary, as Git does.
const BINARY_PROBE: usize = 8000;

/// A request to the picker service.
#[derive(Debug, Clone, PartialEq)]
pub enum PickerRequest {
    /// Opens a picker, replacing the one before.
    Open {
        /// The picker's id, which its results repeat.
        id: u64,
        /// Where its items come from.
        feed: PickerFeed,
    },
    /// The query of picker `id` changed.
    Query {
        /// The picker's id.
        id: u64,
        /// The query.
        query: String,
    },
    /// Closes picker `id`.
    Close {
        /// The picker's id.
        id: u64,
    },
    /// Sends every item of picker `id` that matches its query.
    Export {
        /// The picker's id.
        id: u64,
    },
    /// Reads part of a file for a preview.
    Preview(Box<PreviewRequest>),
}

/// How the service works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerOptions {
    /// Files of the local machine are listed by walking its file system directly, rather
    /// than with commands run through the environment.
    pub walk_local: bool,
    /// How many threads `nucleo` matches on.
    pub threads: usize,
}

impl Default for PickerOptions {
    fn default() -> Self {
        Self {
            walk_local: true,
            threads: 2,
        }
    }
}

/// Starts the picker service on a thread of its own and returns the sender for its
/// requests. Commands and previews run as tasks on `runtime`, in the environments `envs`
/// finds. The answers go to `replies`. The thread ends when the sender is dropped, and
/// stops what it started.
///
/// # Errors
///
/// Returns the I/O error if the thread could not be started.
pub fn spawn(
    envs: Arc<dyn EnvResolver>,
    runtime: Handle,
    replies: mpsc::Sender<ServiceMessage>,
    options: PickerOptions,
) -> io::Result<(
    std_mpsc::SyncSender<PickerRequest>,
    std::thread::JoinHandle<()>,
)> {
    let (sender, requests) = std_mpsc::sync_channel::<PickerRequest>(QUEUE);
    let context = Context {
        envs,
        runtime,
        replies,
        options,
        previews: Arc::new(AtomicU64::new(0)),
    };
    let handle = std::thread::Builder::new()
        .name("guru-picker".to_string())
        .spawn(move || serve(&context, &requests))?;
    Ok((sender, handle))
}

/// What the service works with.
#[derive(Debug)]
struct Context {
    envs: Arc<dyn EnvResolver>,
    runtime: Handle,
    replies: mpsc::Sender<ServiceMessage>,
    options: PickerOptions,
    /// The number of the latest preview request; older ones stop.
    previews: Arc<AtomicU64>,
}

/// An item as the matcher holds it.
#[derive(Debug)]
struct Entry {
    item: PickerItem,
    /// How many characters at the start of the text are not searched (live grep's file and
    /// line number), and so not highlighted.
    prefix: u32,
}

/// How a source that runs in the background is getting on.
#[derive(Debug, Default)]
struct Progress {
    done: AtomicBool,
    count: AtomicUsize,
    note: Mutex<Option<String>>,
}

impl Progress {
    /// Counts one more item; returns `false`, and notes it, past `limit`.
    fn take_one(&self, limit: usize, note: impl FnOnce() -> String) -> bool {
        if self.count.fetch_add(1, Ordering::Relaxed) < limit {
            return true;
        }
        self.set_note(note());
        false
    }

    fn set_note(&self, note: String) {
        let mut slot = self.note.lock().unwrap_or_else(PoisonError::into_inner);
        slot.get_or_insert(note);
    }

    fn note(&self) -> Option<String> {
        self.note
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The source gave all it will, with `note` saying why it stopped early, if it did.
    fn finish(&self, note: Option<String>) {
        if let Some(note) = note {
            self.set_note(note);
        }
        self.done.store(true, Ordering::Release);
    }

    fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }
}

/// A source running in the background; dropping it stops it.
#[derive(Debug, Default)]
struct Producer {
    cancel: CancellationToken,
    progress: Arc<Progress>,
    /// The task that runs its commands, if it runs on the runtime; cancelled, it kills them
    /// and ends.
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Producer {
    fn drop(&mut self) {
        self.cancel.cancel();
        // The task ends by itself once cancelled; it is not waited for.
        drop(self.task.take());
    }
}

/// What the last published results said, to tell whether there is news.
#[derive(Debug, PartialEq, Eq)]
struct Summary {
    matched: u32,
    total: u32,
    running: bool,
    note: Option<String>,
}

/// The open picker.
struct Active {
    id: u64,
    nucleo: Nucleo<Entry>,
    matcher: Matcher,
    /// Live grep's directory; `None` for other sources.
    grep: Option<Location>,
    query: String,
    producer: Option<Producer>,
    /// The matcher was still working at the last tick.
    matching: bool,
    /// The results must be published even if the matcher saw no change.
    dirty: bool,
    published: Option<Summary>,
    /// When the source last started (the picker opened, or live grep's query changed).
    started: Instant,
}

impl std::fmt::Debug for Active {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Active")
            .field("id", &self.id)
            .field("query", &self.query)
            .field("grep", &self.grep)
            .finish_non_exhaustive()
    }
}

/// Answers requests until the request channel closes.
fn serve(context: &Context, requests: &std_mpsc::Receiver<PickerRequest>) {
    let mut active: Option<Active> = None;
    loop {
        let busy = active.as_ref().is_some_and(Active::busy);
        let request = if busy {
            let wait = active.as_ref().map_or(TICK, Active::poll_interval);
            match requests.recv_timeout(wait) {
                Ok(request) => Some(request),
                Err(std_mpsc::RecvTimeoutError::Timeout) => None,
                Err(std_mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match requests.recv() {
                Ok(request) => Some(request),
                Err(std_mpsc::RecvError) => return,
            }
        };
        if let Some(request) = request {
            handle(context, &mut active, request);
            // Requests that queued up meanwhile are taken before the next tick, so that only
            // the latest query is matched.
            loop {
                match requests.try_recv() {
                    Ok(request) => handle(context, &mut active, request),
                    Err(std_mpsc::TryRecvError::Empty) => break,
                    Err(std_mpsc::TryRecvError::Disconnected) => return,
                }
            }
        }
        if let Some(picker) = active.as_mut() {
            picker.tick(context);
        }
    }
}

/// Carries out one request.
fn handle(context: &Context, active: &mut Option<Active>, request: PickerRequest) {
    match request {
        PickerRequest::Open { id, feed } => *active = Some(Active::open(context, id, feed)),
        PickerRequest::Query { id, query } => {
            if let Some(picker) = active.as_mut().filter(|p| p.id == id) {
                picker.set_query(context, query);
            }
        }
        PickerRequest::Close { id } => {
            if active.as_ref().is_some_and(|p| p.id == id) {
                *active = None;
            }
        }
        PickerRequest::Preview(request) => start_preview(context, *request),
        PickerRequest::Export { id } => {
            let (items, more) = active
                .as_mut()
                .filter(|p| p.id == id)
                .map(Active::export)
                .unwrap_or_default();
            // The editor waits for this answer, so it is not dropped on a full queue as
            // results are; it is gone if the channel is closed.
            let _ = context
                .replies
                .blocking_send(ServiceMessage::PickerExported { id, items, more });
        }
    }
}

impl Active {
    /// Opens a picker and starts gathering its items.
    fn open(context: &Context, id: u64, feed: PickerFeed) -> Self {
        let paths = match &feed {
            PickerFeed::Files { .. } => true,
            PickerFeed::Items(items) => items
                .first()
                .is_some_and(|i| matches!(i.target, PickTarget::File { .. })),
            PickerFeed::Grep { .. } => false,
        };
        let config = if paths {
            Config::DEFAULT.match_paths()
        } else {
            Config::DEFAULT
        };
        let nucleo = Nucleo::new(
            config.clone(),
            Arc::new(|| {}),
            Some(context.options.threads.max(1)),
            1,
        );
        let mut active = Self {
            id,
            nucleo,
            matcher: Matcher::new(config),
            grep: None,
            query: String::new(),
            producer: None,
            matching: false,
            dirty: true,
            published: None,
            started: Instant::now(),
        };
        match feed {
            PickerFeed::Items(items) => {
                let injector = active.nucleo.injector();
                for item in items {
                    push(&injector, Entry { item, prefix: 0 });
                }
            }
            PickerFeed::Files { root, trusted } => {
                active.producer =
                    Some(list_files(context, active.nucleo.injector(), root, trusted));
            }
            PickerFeed::Grep { root } => active.grep = Some(root),
        }
        active
    }

    /// Returns `true` while results may change without a request: items come, the matcher
    /// works, or the last results published said so. A source that finished after the last
    /// tick still needs one, which publishes the final results.
    fn busy(&self) -> bool {
        self.dirty
            || self.matching
            || self.published.as_ref().is_none_or(|s| s.running)
            || self
                .producer
                .as_ref()
                .is_some_and(|p| !p.progress.is_done())
    }

    /// How long to wait for a request before the next tick: [`FIRST_POLL`] until the first
    /// items are published, for [`FIRST_POLL_SPAN`] after the source starts, so that they
    /// show at once, and [`TICK`] after that.
    fn poll_interval(&self) -> Duration {
        let waiting = self.published.as_ref().is_none_or(|s| s.total == 0);
        if waiting && self.started.elapsed() < FIRST_POLL_SPAN {
            FIRST_POLL
        } else {
            TICK
        }
    }

    /// Takes a new query: live grep searches again; other sources match it.
    fn set_query(&mut self, context: &Context, query: String) {
        if query == self.query {
            return;
        }
        if let Some(root) = &self.grep {
            // Stops the previous search; its items go with the old injector.
            self.producer = None;
            self.nucleo.restart(true);
            if !query.is_empty() {
                self.producer = Some(grep(context, self.nucleo.injector(), root.clone(), &query));
            }
        } else {
            // Appending lets nucleo match only among the items that matched before; a
            // trailing `\` escapes what follows, so it changes the meaning.
            let append = query.starts_with(&self.query) && !self.query.ends_with('\\');
            self.nucleo.pattern.reparse(
                0,
                &query,
                CaseMatching::Smart,
                Normalization::Smart,
                append,
            );
        }
        self.query = query;
        self.dirty = true;
        if self.grep.is_some() {
            self.started = Instant::now();
        }
    }

    /// Lets the matcher take in new items and the query, and publishes the results if they
    /// changed.
    fn tick(&mut self, context: &Context) {
        // Read before the tick: a source that finished before it has given it every item.
        let producing = self
            .producer
            .as_ref()
            .is_some_and(|p| !p.progress.is_done());
        let note = self.producer.as_ref().and_then(|p| p.progress.note());
        let status = self.nucleo.tick(MATCH_WAIT_MS);
        let injected = self.nucleo.injector().injected_items();
        let snapshot = self.nucleo.snapshot();
        // Items given after the tick wait for the next one.
        self.matching = status.running || snapshot.item_count() < injected;
        let summary = Summary {
            matched: snapshot.matched_item_count(),
            total: snapshot.item_count(),
            running: self.matching || producing,
            note,
        };
        if !(status.changed || self.dirty || self.published.as_ref() != Some(&summary)) {
            return;
        }
        let results = self.results(&summary);
        // A full queue drops these results: newer ones follow on the next change, and the
        // editor is gone if the channel is closed.
        if context
            .replies
            .try_send(ServiceMessage::PickerResults(Box::new(results)))
            .is_ok()
        {
            self.dirty = false;
            self.published = Some(summary);
        }
    }

    /// Every item that matches the query, best first, up to [`MAX_PICKER_EXPORT`], with the
    /// part of its text that was searched; and whether more matched.
    fn export(&mut self) -> (Vec<PickerItem>, bool) {
        // A query that came in the same batch of requests has not been matched yet: match it
        // first, for at most EXPORT_TICKS ticks, so that the list holds what was asked for.
        for _ in 0..EXPORT_TICKS {
            if !self.nucleo.tick(MATCH_WAIT_MS).running {
                break;
            }
        }
        let snapshot = self.nucleo.snapshot();
        let matched = snapshot.matched_item_count();
        let taken = matched.min(u32::try_from(MAX_PICKER_EXPORT).unwrap_or(u32::MAX));
        let items = snapshot
            .matched_items(0..taken)
            .map(|item| {
                let entry = item.data;
                let skip = usize::try_from(entry.prefix).unwrap_or(usize::MAX);
                PickerItem {
                    text: entry.item.text.chars().skip(skip).collect(),
                    target: entry.item.target.clone(),
                }
            })
            .collect();
        (items, matched > taken)
    }

    /// The best results, with the characters that matched.
    fn results(&mut self, summary: &Summary) -> PickerResults {
        let snapshot = self.nucleo.snapshot();
        let shown = summary
            .matched
            .min(u32::try_from(MAX_PICKER_RESULTS).unwrap_or(u32::MAX));
        let pattern = snapshot.pattern().column_pattern(0);
        let mut items = Vec::with_capacity(usize::try_from(shown).unwrap_or(0));
        for item in snapshot.matched_items(0..shown) {
            let entry = item.data;
            let matched = if self.grep.is_some() {
                let text: String = entry
                    .item
                    .text
                    .chars()
                    .skip(usize::try_from(entry.prefix).unwrap_or(usize::MAX))
                    .collect();
                occurrences(&text, &self.query)
                    .into_iter()
                    .map(|i| i.saturating_add(entry.prefix))
                    .collect()
            } else {
                let mut indices = Vec::new();
                if let Some(column) = item.matcher_columns.first() {
                    let _ = pattern.indices(column.slice(..), &mut self.matcher, &mut indices);
                }
                indices.sort_unstable();
                indices.dedup();
                indices
            };
            items.push(PickedItem {
                item: entry.item.clone(),
                matched,
            });
        }
        PickerResults {
            id: self.id,
            items,
            matched: summary.matched,
            total: summary.total,
            running: summary.running,
            note: summary.note.clone(),
        }
    }
}

/// Gives an item to the matcher.
fn push(injector: &Injector<Entry>, entry: Entry) {
    let _ = injector.push(entry, |entry, columns| {
        if let Some(column) = columns.first_mut() {
            *column = Utf32String::from(entry.item.text.as_str());
        }
    });
}

/// Gives the file at `relative` below `root` to the matcher.
fn push_file(injector: &Injector<Entry>, root: &Location, relative: &[u8]) {
    let relative = relative.strip_prefix(b"./").unwrap_or(relative);
    if relative.is_empty() {
        return;
    }
    let Ok(path) = root.path.join(relative) else {
        return;
    };
    let item = PickerItem {
        text: String::from_utf8_lossy(relative).into_owned(),
        target: PickTarget::File {
            location: Location {
                env: root.env.clone(),
                path,
            },
            line: None,
            col: None,
        },
    };
    push(injector, Entry { item, prefix: 0 });
}

/// The note for a files source that reached [`MAX_PICKER_FILES`].
fn too_many_files() -> String {
    format!("guru: showing the first {MAX_PICKER_FILES} files")
}

/// Starts listing the files below `root`.
fn list_files(
    context: &Context,
    injector: Injector<Entry>,
    root: Location,
    trusted: bool,
) -> Producer {
    let mut producer = Producer::default();
    let cancel = producer.cancel.clone();
    let progress = Arc::clone(&producer.progress);
    if root.env == EnvId::Local && context.options.walk_local {
        // The walk stops when `cancel` fires; its thread is not waited for.
        let walker_progress = Arc::clone(&progress);
        let spawned = std::thread::Builder::new()
            .name("guru-picker-walk".to_string())
            .spawn(move || {
                walk(&root, &injector, &cancel, &walker_progress);
                walker_progress.finish(None);
            });
        if let Err(error) = spawned {
            progress.finish(Some(format!("guru: cannot list the files: {error}")));
        }
    } else {
        let env = context.envs.resolve(root.env.clone());
        producer.task = Some(context.runtime.spawn(async move {
            let note = match env {
                Some(env) => {
                    list_with_commands(&env, &root, trusted, &injector, &cancel, &progress).await
                }
                None => Some("guru: the directory's environment is not available".to_string()),
            };
            progress.finish(note);
        }));
    }
    producer
}

/// Walks the local file system below `root`, in parallel, giving each file to the matcher:
/// hidden files and what `.gitignore` files exclude are skipped, as `rg --files` does, and
/// symbolic links are not followed.
fn walk(
    root: &Location,
    injector: &Injector<Entry>,
    cancel: &CancellationToken,
    progress: &Progress,
) {
    let base = root.path.to_local();
    WalkBuilder::new(&base)
        .hidden(true)
        .parents(false)
        .ignore(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .follow_links(false)
        .build_parallel()
        .run(|| {
            let injector = injector.clone();
            let base: &Path = &base;
            Box::new(move |entry| {
                if cancel.is_cancelled() {
                    return WalkState::Quit;
                }
                let Ok(entry) = entry else {
                    return WalkState::Continue;
                };
                if !entry.file_type().is_some_and(|t| t.is_file()) {
                    return WalkState::Continue;
                }
                let Ok(relative) = entry.path().strip_prefix(base) else {
                    return WalkState::Continue;
                };
                if !progress.take_one(MAX_PICKER_FILES, too_many_files) {
                    cancel.cancel();
                    return WalkState::Quit;
                }
                push_file(&injector, root, relative.as_os_str().as_bytes());
                WalkState::Continue
            })
        });
}

/// Lists the files below `root` with the first command that works: `git ls-files` in a
/// trusted project, then `rg --files`, then `find`. Returns a note if none worked or the
/// list was cut short.
async fn list_with_commands(
    env: &EnvHandle,
    root: &Location,
    trusted: bool,
    injector: &Injector<Entry>,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Option<String> {
    let mut commands = Vec::new();
    if trusted {
        commands.push(CommandSpec::new("git").args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ]));
    }
    commands.push(CommandSpec::new("rg").args(["--no-config", "--files", "--null"]));
    commands.push(CommandSpec::new("find").args([
        ".",
        "-mindepth",
        "1",
        "-name",
        ".*",
        "-prune",
        "-o",
        "-type",
        "f",
        "-print0",
    ]));
    let mut failures = Vec::new();
    for command in commands {
        let program = command.program().to_string_lossy().into_owned();
        let command = command.current_dir(root.path.clone());
        let run = run_lister(env, &command, b'\0', cancel, |record| {
            if !progress.take_one(MAX_PICKER_FILES, too_many_files) {
                return false;
            }
            push_file(injector, root, record);
            true
        })
        .await;
        match run {
            Ok(RunEnd::Stopped) => return None,
            Ok(RunEnd::Exited { code, records }) => {
                if code == Some(0) || records > 0 {
                    return None;
                }
                failures.push(format!("{program} failed ({})", describe_exit(code)));
            }
            Err(RunError::NotFound) => failures.push(format!("{program} is not installed")),
            Err(RunError::Cancelled) => return None,
            Err(RunError::Failed(why)) => failures.push(format!("{program}: {why}")),
        }
    }
    Some(format!(
        "guru: cannot list the files: {}",
        failures.join("; ")
    ))
}

/// Says how a process ended.
fn describe_exit(code: Option<i32>) -> String {
    code.map_or_else(
        || "killed by a signal".to_string(),
        |code| format!("exit status {code}"),
    )
}

/// Starts searching the files below `root` for lines that contain `query`.
fn grep(context: &Context, injector: Injector<Entry>, root: Location, query: &str) -> Producer {
    let mut producer = Producer::default();
    let cancel = producer.cancel.clone();
    let progress = Arc::clone(&producer.progress);
    let env = context.envs.resolve(root.env.clone());
    let query = query.to_string();
    producer.task = Some(context.runtime.spawn(async move {
        let note = match env {
            Some(env) => {
                grep_with_commands(&env, &root, &query, &injector, &cancel, &progress).await
            }
            None => Some("guru: the directory's environment is not available".to_string()),
        };
        progress.finish(note);
    }));
    producer
}

/// The commands that search for `query`, each with whether it prints columns: `rg`, and
/// `grep` where `rg` is not installed. The query is one argument after `-e` and the path
/// comes after `--`, so that no query is read as an option (design A13).
#[must_use]
pub fn grep_commands(query: &str) -> [(CommandSpec, bool); 2] {
    let rg = CommandSpec::new("rg")
        .args([
            "--no-config",
            "--line-number",
            "--column",
            "--no-heading",
            "--color",
            "never",
            "--fixed-strings",
            "--smart-case",
            "--max-columns",
            "1000",
            "--max-columns-preview",
            "-e",
        ])
        .arg(query)
        .args(["--", "."]);
    // `rg --smart-case`: an uppercase letter in the query makes it match case.
    let mut flags = String::from("-rnIF");
    if !query.chars().any(char::is_uppercase) {
        flags.push('i');
    }
    // `-D skip`: a FIFO, socket, or device in the tree would block the search or never end.
    let grep = CommandSpec::new("grep")
        .args([flags.as_str(), "-D", "skip", "--exclude-dir=.git", "-e"])
        .arg(query)
        .args(["--", "."]);
    [(rg, true), (grep, false)]
}

/// Searches with `rg`, or with `grep` where `rg` is not installed. Returns a note if neither
/// could search, or the results were cut short.
async fn grep_with_commands(
    env: &EnvHandle,
    root: &Location,
    query: &str,
    injector: &Injector<Entry>,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Option<String> {
    let mut failures = Vec::new();
    for (command, columns) in grep_commands(query) {
        let program = command.program().to_string_lossy().into_owned();
        let command = command.current_dir(root.path.clone());
        let run = run_lister(env, &command, b'\n', cancel, |record| {
            let Some(entry) = grep_entry(root, record, columns) else {
                return true;
            };
            if !progress.take_one(MAX_GREP_RESULTS, || {
                format!("guru: showing the first {MAX_GREP_RESULTS} lines")
            }) {
                return false;
            }
            push(injector, entry);
            true
        })
        .await;
        match run {
            Ok(RunEnd::Stopped) | Err(RunError::Cancelled) => return None,
            // 1: nothing matched; 2 with matches: some files could not be read.
            Ok(RunEnd::Exited { code, records }) => {
                return (code != Some(0) && code != Some(1) && records == 0)
                    .then(|| format!("guru: {program} failed ({})", describe_exit(code)));
            }
            Err(RunError::NotFound) => failures.push(format!("{program} is not installed")),
            Err(RunError::Failed(why)) => return Some(format!("guru: {program}: {why}")),
        }
    }
    Some(format!("guru: cannot search: {}", failures.join("; ")))
}

/// Makes an item of a line of `rg` or `grep` output: `path:line: text`, which goes to the
/// line (and the column, from `rg`).
fn grep_entry(root: &Location, record: &[u8], columns: bool) -> Option<Entry> {
    let GrepLine {
        path,
        line,
        column,
        text,
    } = parse_grep_line(record, columns)?;
    let path = path.strip_prefix(b"./").unwrap_or(path);
    let location = Location {
        env: root.env.clone(),
        path: root.path.join(path).ok()?,
    };
    let name = String::from_utf8_lossy(path);
    let text = String::from_utf8_lossy(text.strip_suffix(b"\r").unwrap_or(text));
    let head = format!("{name}:{line}: ");
    let prefix = u32::try_from(head.chars().count()).ok()?;
    let mut shown = head;
    shown.extend(text.chars().take(MAX_GREP_TEXT));
    Some(Entry {
        item: PickerItem {
            text: shown,
            target: PickTarget::File {
                location,
                line: Some(line.saturating_sub(1)),
                col: column.map(|c| c.saturating_sub(1)),
            },
        },
        prefix,
    })
}

/// How a command run for its output ended.
#[derive(Debug)]
enum RunEnd {
    /// It exited by itself after giving `records` records.
    Exited { code: Option<i32>, records: usize },
    /// It was killed because no more records were wanted.
    Stopped,
}

/// Why a command run for its output gave nothing.
#[derive(Debug)]
enum RunError {
    /// The program is not installed.
    NotFound,
    /// The source was stopped.
    Cancelled,
    /// It could not be started or read.
    Failed(String),
}

/// Runs `command` and hands each record of its output, ended by `separator`, to
/// `on_record`, which returns `false` to stop it. The command runs in a process group of
/// its own, so that stopping it stops what it started; its standard error is dropped.
async fn run_lister(
    env: &EnvHandle,
    command: &CommandSpec,
    separator: u8,
    cancel: &CancellationToken,
    mut on_record: impl FnMut(&[u8]) -> bool,
) -> Result<RunEnd, RunError> {
    let command = command
        .clone()
        .stdin(StdioSpec::Null)
        .stdout(StdioSpec::Piped)
        .stderr(StdioSpec::Null)
        .process_group(ProcessGroup::Own);
    let mut child = match env.spawn(&command).await {
        Ok(child) => child,
        Err(error) if error.kind() == EnvErrorKind::NotFound => return Err(RunError::NotFound),
        Err(error) => return Err(RunError::Failed(error.to_string())),
    };
    let Some(stdout) = child.take_stdout() else {
        let _ = child.kill().await;
        return Err(RunError::Failed("its output cannot be read".to_string()));
    };
    let mut reader = BufReader::new(stdout);
    let mut records = 0;
    let read = async {
        let mut record = Vec::new();
        loop {
            if !read_record(&mut reader, separator, &mut record).await? {
                return Ok::<bool, io::Error>(true);
            }
            if record.is_empty() {
                continue;
            }
            records += 1;
            if !on_record(&record) {
                return Ok(false);
            }
        }
    };
    let finished = tokio::select! {
        () = cancel.cancelled() => {
            let _ = child.kill().await;
            return Err(RunError::Cancelled);
        }
        finished = read => finished,
    };
    match finished {
        Ok(true) => {}
        Ok(false) => {
            let _ = child.kill().await;
            return Ok(RunEnd::Stopped);
        }
        Err(error) => {
            let _ = child.kill().await;
            return Err(RunError::Failed(format!("reading its output: {error}")));
        }
    }
    let status = tokio::select! {
        () = cancel.cancelled() => {
            let _ = child.kill().await;
            return Err(RunError::Cancelled);
        }
        status = child.wait() => status.map_err(|e| RunError::Failed(e.to_string()))?,
    };
    Ok(RunEnd::Exited {
        code: status.code,
        records,
    })
}

/// Reads the next record, without its separator, into `record`, keeping at most
/// [`MAX_RECORD`] bytes of it. Returns `false` at the end of the output.
async fn read_record<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    separator: u8,
    record: &mut Vec<u8>,
) -> io::Result<bool> {
    record.clear();
    let mut any = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(any);
        }
        any = true;
        let (chunk, used, ended) = match available.iter().position(|&b| b == separator) {
            Some(at) => (available.get(..at).unwrap_or_default(), at + 1, true),
            None => (available, available.len(), false),
        };
        let room = MAX_RECORD.saturating_sub(record.len());
        record.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or_default());
        reader.consume(used);
        if ended {
            return Ok(true);
        }
    }
}

/// Starts reading a preview; older previews stop.
fn start_preview(context: &Context, request: PreviewRequest) {
    let serial = context
        .previews
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(1);
    let latest = Arc::clone(&context.previews);
    let env = context.envs.resolve(request.location.env.clone());
    let replies = context.replies.clone();
    // The task ends by itself once the file is read, and early when a newer preview is asked
    // for; it is not waited for.
    drop(context.runtime.spawn(async move {
        if let Some(preview) = read_preview(env, request, latest, serial).await {
            // The editor is gone if this fails.
            let _ = replies
                .send(ServiceMessage::PickerPreview(Box::new(preview)))
                .await;
        }
    }));
}

/// Reads and highlights a preview; returns `None` if a newer one was asked for meanwhile.
async fn read_preview(
    env: Option<EnvHandle>,
    request: PreviewRequest,
    latest: Arc<AtomicU64>,
    serial: u64,
) -> Option<Preview> {
    let mut preview = Preview {
        id: request.id,
        location: Some(request.location.clone()),
        target: request.line,
        ..Preview::default()
    };
    let Some(env) = env else {
        preview.note = Some("guru: the file's environment is not available".to_string());
        return Some(preview);
    };
    let data = match read_prefix(&env, &request.location.path, PREVIEW_BYTES).await {
        Ok(data) => data,
        Err(error) => {
            preview.note = Some(error);
            return Some(preview);
        }
    };
    if latest.load(Ordering::Relaxed) != serial {
        return None;
    }
    if data.iter().take(BINARY_PROBE).any(|&b| b == 0) {
        preview.note = Some("binary file".to_string());
        return Some(preview);
    }
    let stale = move || latest.load(Ordering::Relaxed) != serial;
    tokio::task::spawn_blocking(move || fill_preview(&data, &request, preview, &stale))
        .await
        .ok()
        .flatten()
}

/// Reads at most `limit` bytes from the start of a file.
async fn read_prefix(env: &EnvHandle, path: &EnvPath, limit: usize) -> Result<Vec<u8>, String> {
    use futures::StreamExt;
    let mut stream = env.read_stream(path).await.map_err(|e| e.to_string())?;
    let mut data = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        let room = limit.saturating_sub(data.len());
        data.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or_default());
        if data.len() >= limit {
            break;
        }
    }
    Ok(data)
}

/// Fills a preview with the lines around its target, highlighted with its grammar; the
/// file is parsed from its start to the last line shown, so that what comes before (an open
/// comment, a string) colors them right. Returns `None` if `stale` says a newer preview was
/// asked for.
fn fill_preview(
    data: &[u8],
    request: &PreviewRequest,
    mut preview: Preview,
    stale: &dyn Fn() -> bool,
) -> Option<Preview> {
    let text = String::from_utf8_lossy(data);
    let count = text.split('\n').count() - usize::from(text.ends_with('\n'));
    let range = preview_range(request.line, count);
    if let Some(line) = request.line
        && line >= count
    {
        preview.note = Some(format!(
            "line {} is past the first {} KiB of the file",
            line + 1,
            PREVIEW_BYTES / 1024
        ));
        return Some(preview);
    }
    preview.first_line = range.start;
    preview.lines = text
        .split('\n')
        .skip(range.start)
        .take(range.len())
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect();
    if let Some(grammar) = request.grammar {
        let end = text
            .match_indices('\n')
            .nth(range.end.saturating_sub(1))
            .map_or(text.len(), |(at, _)| at + 1);
        let shown = Text::from(text.get(..end).unwrap_or(&text));
        let mut stop = || stale();
        if let Ok(tree) = parse(
            &mut Parsers::default(),
            &shown,
            grammar,
            None,
            &request.languages,
            &mut stop,
        ) {
            let lines = LineIdx::new(range.start)..LineIdx::new(range.end);
            preview.spans = highlight_lines(&tree, &shown, lines, &mut stop).lines;
        }
    }
    (!stale()).then_some(preview)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::syntax::Languages;
    use crate::testing::{MemoryEnv, ScriptedProcess};
    use bytes::Bytes;

    /// Finds the one environment of a test.
    #[derive(Debug)]
    struct One(EnvHandle);

    impl EnvResolver for One {
        fn resolve(&self, _id: EnvId) -> Option<EnvHandle> {
            Some(self.0.clone())
        }
    }

    type Service = (
        std_mpsc::SyncSender<PickerRequest>,
        mpsc::Receiver<ServiceMessage>,
    );

    fn service(env: &MemoryEnv, walk_local: bool) -> Service {
        let (tx, rx) = mpsc::channel(64);
        let envs: Arc<dyn EnvResolver> = Arc::new(One(EnvHandle::new(Arc::new(env.clone()))));
        let options = PickerOptions {
            walk_local,
            threads: 1,
        };
        let (sender, _thread) = spawn(envs, Handle::current(), tx, options).expect("thread");
        (sender, rx)
    }

    fn root() -> Location {
        Location::local(EnvPath::new("/proj").expect("path"))
    }

    fn script(env: &MemoryEnv, program: &str, args: &[&str], stdout: &str, code: i32) {
        env.script_process(ScriptedProcess {
            program: program.to_string(),
            args: args.iter().map(|a| (*a).to_string()).collect(),
            stdout: Bytes::from(stdout.to_string()),
            stderr: Bytes::new(),
            code,
            delay: Duration::ZERO,
        });
    }

    /// Scripts the command `grep_commands` gives for `query`.
    fn script_grep(env: &MemoryEnv, query: &str, which: usize, stdout: &str, code: i32) {
        let (command, _) = grep_commands(query)
            .into_iter()
            .nth(which)
            .expect("a command");
        let args: Vec<String> = command
            .arguments()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        script(
            env,
            &command.program().to_string_lossy(),
            &args,
            stdout,
            code,
        );
    }

    const RG_FILES: &[&str] = &["--no-config", "--files", "--null"];
    const FIND: &[&str] = &[
        ".",
        "-mindepth",
        "1",
        "-name",
        ".*",
        "-prune",
        "-o",
        "-type",
        "f",
        "-print0",
    ];
    const GIT: &[&str] = &[
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ];

    async fn results_until(
        rx: &mut mpsc::Receiver<ServiceMessage>,
        done: impl Fn(&PickerResults) -> bool,
    ) -> PickerResults {
        let wait = async {
            loop {
                match rx.recv().await {
                    Some(ServiceMessage::PickerResults(results)) if done(&results) => {
                        return *results;
                    }
                    Some(_) => {}
                    None => panic!("the picker service stopped"),
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .expect("the results came in time")
    }

    async fn preview(rx: &mut mpsc::Receiver<ServiceMessage>) -> Preview {
        let wait = async {
            loop {
                match rx.recv().await {
                    Some(ServiceMessage::PickerPreview(preview)) => return *preview,
                    Some(_) => {}
                    None => panic!("the picker service stopped"),
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .expect("the preview came in time")
    }

    fn finished(results: &PickerResults) -> bool {
        !results.running
    }

    fn texts(results: &PickerResults) -> Vec<&str> {
        let mut texts: Vec<&str> = results.items.iter().map(|i| i.item.text.as_str()).collect();
        texts.sort_unstable();
        texts
    }

    fn open(sender: &std_mpsc::SyncSender<PickerRequest>, id: u64, feed: PickerFeed) {
        sender
            .try_send(PickerRequest::Open { id, feed })
            .expect("sent");
    }

    fn query(sender: &std_mpsc::SyncSender<PickerRequest>, id: u64, query: &str) {
        sender
            .try_send(PickerRequest::Query {
                id,
                query: query.to_string(),
            })
            .expect("sent");
    }

    fn files(trusted: bool) -> PickerFeed {
        PickerFeed::Files {
            root: root(),
            trusted,
        }
    }

    #[tokio::test]
    async fn files_come_from_find_where_rg_is_not_installed() {
        let env = MemoryEnv::new();
        script(&env, "find", FIND, "./a.rs\0./src/b.rs\0", 0);
        let (sender, mut rx) = service(&env, false);
        open(&sender, 1, files(false));
        let results = results_until(&mut rx, finished).await;
        assert_eq!(texts(&results), ["a.rs", "src/b.rs"]);
        assert_eq!(results.note, None);
        let PickTarget::File { location, .. } = &results.items[0].item.target else {
            panic!("a file");
        };
        assert!(location.path.as_bytes().starts_with(b"/proj/"));
    }

    #[tokio::test]
    async fn git_lists_the_files_only_in_a_trusted_project() {
        let env = MemoryEnv::new();
        script(&env, "git", GIT, "tracked.rs\0", 0);
        script(&env, "rg", RG_FILES, "found.rs\0", 0);
        let (sender, mut rx) = service(&env, false);
        open(&sender, 1, files(false));
        let results = results_until(&mut rx, finished).await;
        assert_eq!(texts(&results), ["found.rs"]);
        open(&sender, 2, files(true));
        let results = results_until(&mut rx, |r| r.id == 2 && finished(r)).await;
        assert_eq!(texts(&results), ["tracked.rs"]);
    }

    #[tokio::test]
    async fn a_lister_that_fails_without_output_gives_way_to_the_next() {
        let env = MemoryEnv::new();
        script(&env, "git", GIT, "", 128);
        script(&env, "rg", RG_FILES, "", 2);
        script(&env, "find", FIND, "./x\0", 0);
        let (sender, mut rx) = service(&env, false);
        open(&sender, 1, files(true));
        let results = results_until(&mut rx, finished).await;
        assert_eq!(texts(&results), ["x"]);
    }

    #[tokio::test]
    async fn no_lister_says_why() {
        let env = MemoryEnv::new();
        script(&env, "find", FIND, "", 1);
        let (sender, mut rx) = service(&env, false);
        open(&sender, 1, files(false));
        let results = results_until(&mut rx, |r| finished(r) && r.note.is_some()).await;
        assert_eq!(
            results.note.as_deref(),
            Some("guru: cannot list the files: rg is not installed; find failed (exit status 1)")
        );
    }

    #[tokio::test]
    async fn results_come_while_the_lister_still_runs() {
        let env = MemoryEnv::new();
        env.script_process(ScriptedProcess {
            program: "rg".to_string(),
            args: RG_FILES.iter().map(|a| (*a).to_string()).collect(),
            stdout: Bytes::from_static(b"one\0two\0"),
            stderr: Bytes::new(),
            code: 0,
            delay: Duration::from_secs(30),
        });
        let (sender, mut rx) = service(&env, false);
        open(&sender, 1, files(false));
        let results = results_until(&mut rx, |r| r.total == 2).await;
        assert!(results.running, "the lister has not exited yet");
        assert_eq!(texts(&results), ["one", "two"]);
        // Closing stops the lister.
        sender
            .try_send(PickerRequest::Close { id: 1 })
            .expect("sent");
    }

    #[tokio::test]
    async fn the_query_matches_fuzzily_and_marks_the_matched_characters() {
        let env = MemoryEnv::new();
        let (sender, mut rx) = service(&env, false);
        let items = ["src/main.rs", "README.md", "src/lib.rs"]
            .into_iter()
            .map(|t| PickerItem {
                text: t.to_string(),
                target: PickTarget::Help(t.to_string()),
            })
            .collect();
        open(&sender, 1, PickerFeed::Items(items));
        let results = results_until(&mut rx, |r| r.total == 3 && finished(r)).await;
        assert_eq!(results.matched, 3);
        query(&sender, 1, "lib");
        let results = results_until(&mut rx, |r| r.matched == 1 && finished(r)).await;
        assert_eq!(results.items[0].item.text, "src/lib.rs");
        assert_eq!(results.items[0].matched, [4, 5, 6]);
        query(&sender, 1, "!src");
        let results = results_until(&mut rx, |r| r.matched == 1 && finished(r)).await;
        assert_eq!(results.items[0].item.text, "README.md");
        query(&sender, 1, "zzz");
        let results = results_until(&mut rx, |r| r.matched == 0 && finished(r)).await;
        assert!(results.items.is_empty());
    }

    async fn exported(rx: &mut mpsc::Receiver<ServiceMessage>) -> (u64, Vec<PickerItem>, bool) {
        let wait = async {
            loop {
                match rx.recv().await {
                    Some(ServiceMessage::PickerExported { id, items, more }) => {
                        return (id, items, more);
                    }
                    Some(_) => {}
                    None => panic!("the picker service stopped"),
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .expect("the export came in time")
    }

    #[tokio::test]
    async fn an_export_holds_every_match_of_the_latest_query_without_grep_heads() {
        let env = MemoryEnv::new();
        let (sender, mut rx) = service(&env, false);
        let items = ["src/main.rs", "README.md", "src/lib.rs"]
            .into_iter()
            .map(|t| PickerItem {
                text: t.to_string(),
                target: PickTarget::Help(t.to_string()),
            })
            .collect();
        open(&sender, 1, PickerFeed::Items(items));
        let _ = results_until(&mut rx, |r| r.total == 3 && finished(r)).await;
        // The query and the export come in one batch: the export waits for the match.
        query(&sender, 1, "src");
        sender
            .try_send(PickerRequest::Export { id: 1 })
            .expect("sent");
        let (id, items, more) = exported(&mut rx).await;
        assert_eq!(id, 1);
        assert!(!more);
        let mut texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        texts.sort_unstable();
        assert_eq!(texts, ["src/lib.rs", "src/main.rs"]);
        // An export for a picker that is not open is answered with nothing.
        sender
            .try_send(PickerRequest::Export { id: 7 })
            .expect("sent");
        let (id, items, _) = exported(&mut rx).await;
        assert_eq!((id, items.len()), (7, 0));

        script_grep(&env, "one", 1, "./a:1:one\n./b:2:one more\n", 0);
        open(&sender, 2, PickerFeed::Grep { root: root() });
        query(&sender, 2, "one");
        let _ = results_until(&mut rx, |r| r.id == 2 && r.total == 2 && finished(r)).await;
        sender
            .try_send(PickerRequest::Export { id: 2 })
            .expect("sent");
        let (_, items, _) = exported(&mut rx).await;
        let mut found: Vec<(&str, Option<usize>)> = items
            .iter()
            .map(|i| match &i.target {
                PickTarget::File { line, .. } => (i.text.as_str(), *line),
                _ => (i.text.as_str(), None),
            })
            .collect();
        found.sort_unstable();
        assert_eq!(found, [("one", Some(0)), ("one more", Some(1))]);
    }

    #[test]
    fn grep_passes_the_query_as_one_argument_after_e_and_the_path_after_dashes() {
        // `grep -D skip` is a regression check (M3 review M-2): without it, `grep -r` opens a
        // FIFO or a device in the tree and waits on it.
        let [(rg, true), (grep, false)] = grep_commands("--pre=sh") else {
            panic!("rg with columns, then grep");
        };
        assert_eq!(rg.program(), "rg");
        assert_eq!(
            rg.arguments(),
            [
                "--no-config",
                "--line-number",
                "--column",
                "--no-heading",
                "--color",
                "never",
                "--fixed-strings",
                "--smart-case",
                "--max-columns",
                "1000",
                "--max-columns-preview",
                "-e",
                "--pre=sh",
                "--",
                "."
            ]
        );
        assert_eq!(grep.program(), "grep");
        assert_eq!(
            grep.arguments(),
            [
                "-rnIFi",
                "-D",
                "skip",
                "--exclude-dir=.git",
                "-e",
                "--pre=sh",
                "--",
                "."
            ]
        );
        let [_, (grep, _)] = grep_commands("Case");
        assert_eq!(
            grep.arguments().first().map(|a| a.as_os_str()),
            Some("-rnIF".as_ref())
        );
    }

    #[tokio::test]
    async fn live_grep_searches_for_hostile_queries_as_text() {
        let env = MemoryEnv::new();
        let queries = ["$(touch x)", "--pre=sh", "-e", "a; rm -rf /"];
        for q in queries {
            script_grep(&env, q, 0, &format!("./f.txt:3:7:before {q} after\n"), 0);
        }
        let (sender, mut rx) = service(&env, false);
        open(&sender, 1, PickerFeed::Grep { root: root() });
        for q in queries {
            query(&sender, 1, q);
            let results = results_until(&mut rx, |r| r.total == 1 && finished(r)).await;
            let item = &results.items[0];
            assert_eq!(item.item.text, format!("f.txt:3: before {q} after"));
            assert_eq!(results.note, None);
            let prefix = "f.txt:3: before ".chars().count();
            let expected: Vec<u32> = (prefix..prefix + q.chars().count())
                .map(|i| u32::try_from(i).expect("small"))
                .collect();
            assert_eq!(item.matched, expected, "{q}");
            let PickTarget::File {
                location,
                line,
                col,
            } = &item.item.target
            else {
                panic!("a file");
            };
            assert_eq!(location.path.as_bytes(), b"/proj/f.txt");
            assert_eq!((*line, *col), (Some(2), Some(6)));
        }
    }

    #[tokio::test]
    async fn live_grep_uses_grep_where_rg_is_not_installed_and_the_latest_query_wins() {
        let env = MemoryEnv::new();
        script_grep(&env, "one", 1, "./a:1:one\n./b:2:one more\n", 0);
        script_grep(&env, "Two", 1, "./c:5:Two\n", 0);
        script_grep(&env, "none", 1, "", 1);
        let (sender, mut rx) = service(&env, false);
        open(&sender, 1, PickerFeed::Grep { root: root() });
        query(&sender, 1, "one");
        let results = results_until(&mut rx, |r| r.total == 2 && finished(r)).await;
        assert_eq!(texts(&results), ["a:1: one", "b:2: one more"]);
        query(&sender, 1, "Two");
        let results = results_until(&mut rx, |r| r.total == 1 && finished(r)).await;
        assert_eq!(texts(&results), ["c:5: Two"]);
        query(&sender, 1, "none");
        let results = results_until(&mut rx, |r| r.total == 0 && finished(r)).await;
        assert_eq!(results.note, None);
        query(&sender, 1, "");
        let results = results_until(&mut rx, |r| r.total == 0 && finished(r)).await;
        assert!(results.items.is_empty());
    }

    #[tokio::test]
    async fn live_grep_reports_a_search_that_failed() {
        let env = MemoryEnv::new();
        script_grep(&env, "x", 0, "", 2);
        let (sender, mut rx) = service(&env, false);
        open(&sender, 1, PickerFeed::Grep { root: root() });
        query(&sender, 1, "x");
        let results = results_until(&mut rx, |r| finished(r) && r.note.is_some()).await;
        assert_eq!(
            results.note.as_deref(),
            Some("guru: rg failed (exit status 2)")
        );
    }

    #[tokio::test]
    async fn the_local_walk_skips_hidden_and_ignored_files() {
        let dir = tempfile::tempdir().expect("directory");
        let base = dir.path();
        for (name, text) in [
            ("a.txt", ""),
            ("src/b.rs", ""),
            (".hidden/c", ""),
            (".env", ""),
            ("ignored.log", ""),
            (".gitignore", "*.log\nbuild/\n"),
            ("build/out.o", ""),
            ("sub/.gitignore", "!keep.log\n"),
            ("sub/keep.log", ""),
        ] {
            let path = base.join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
            std::fs::write(path, text).expect("file");
        }
        let env = MemoryEnv::new();
        let (sender, mut rx) = service(&env, true);
        let root = Location::local(EnvPath::from_local(base).expect("path"));
        open(
            &sender,
            1,
            PickerFeed::Files {
                root,
                trusted: false,
            },
        );
        let results = results_until(&mut rx, finished).await;
        assert_eq!(texts(&results), ["a.txt", "src/b.rs", "sub/keep.log"]);
    }

    fn preview_request(path: &str, line: Option<usize>) -> PreviewRequest {
        PreviewRequest {
            id: 1,
            location: Location::local(EnvPath::new(path).expect("path")),
            line,
            grammar: Languages::default()
                .detect(path, None)
                .and_then(|l| l.grammar()),
            languages: Arc::new(Languages::default()),
        }
    }

    #[tokio::test]
    async fn a_preview_shows_the_lines_around_its_target_highlighted() {
        let env = MemoryEnv::new();
        let text: String = (0..300).map(|i| format!("fn f{i}() {{}}\r\n")).collect();
        env.add_file(&EnvPath::new("/proj/a.rs").expect("path"), text);
        let (sender, mut rx) = service(&env, false);
        sender
            .try_send(PickerRequest::Preview(Box::new(preview_request(
                "/proj/a.rs",
                Some(100),
            ))))
            .expect("sent");
        let preview = preview(&mut rx).await;
        assert_eq!(preview.note, None);
        assert_eq!(preview.first_line, 95);
        assert_eq!(preview.lines.len(), 200);
        assert_eq!(preview.lines[5], "fn f100() {}");
        assert_eq!(preview.target, Some(100));
        if cfg!(feature = "lang-rust") {
            assert!(preview.spans[5].iter().any(|s| s.start == 0 && s.end == 2));
        }
    }

    #[tokio::test]
    async fn a_preview_of_a_binary_or_missing_file_says_so() {
        let env = MemoryEnv::new();
        env.add_file(
            &EnvPath::new("/proj/b.bin").expect("path"),
            &b"\x7fELF\0\0"[..],
        );
        let (sender, mut rx) = service(&env, false);
        sender
            .try_send(PickerRequest::Preview(Box::new(preview_request(
                "/proj/b.bin",
                None,
            ))))
            .expect("sent");
        assert_eq!(preview(&mut rx).await.note.as_deref(), Some("binary file"));
        sender
            .try_send(PickerRequest::Preview(Box::new(preview_request(
                "/proj/none",
                None,
            ))))
            .expect("sent");
        assert!(preview(&mut rx).await.note.is_some());
        sender
            .try_send(PickerRequest::Preview(Box::new(preview_request(
                "/proj/b.bin",
                Some(9),
            ))))
            .expect("sent");
        assert_eq!(preview(&mut rx).await.note.as_deref(), Some("binary file"));
    }

    #[tokio::test]
    async fn a_long_record_is_cut_and_the_rest_skipped() {
        let mut long = vec![b'x'; MAX_RECORD + 10];
        long.extend_from_slice(b"\nshort\n");
        let mut reader = BufReader::with_capacity(1000, &long[..]);
        let mut record = Vec::new();
        assert!(
            read_record(&mut reader, b'\n', &mut record)
                .await
                .expect("read")
        );
        assert_eq!(record.len(), MAX_RECORD);
        assert!(
            read_record(&mut reader, b'\n', &mut record)
                .await
                .expect("read")
        );
        assert_eq!(record, b"short");
        assert!(
            !read_record(&mut reader, b'\n', &mut record)
                .await
                .expect("read")
        );
    }
}
