//! The syntax worker (design §9.2, §9.3, plan M3.2, M3.3): parses buffers and highlights lines
//! off the event loop.
//!
//! Parses and highlight jobs run on two lanes of their own, so that a long parse of one
//! buffer never holds up the highlights a frame waits for. Each buffer has at most one pending
//! parse; a newer one replaces it. A parse that only reparses what changed stops when a newer
//! job for its buffer arrives, since starting again costs little; a first parse runs to the
//! end, and the core brings its tree up to date with the edits made since, unless the buffer's
//! grammar changed. Every parse stops when it takes longer than its job allows, and the buffer
//! then shows as plain text. Highlight jobs wait in the order they came, every range of lines
//! the core asked for (windows on one buffer ask for different lines); a job for a newer text
//! or tree drops, and stops, those of its buffer for older ones.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;

use crate::core::buffer::{BufferId, Revision};
use crate::core::event::ServiceMessage;
use crate::core::syntax::{
    HighlightJob, HighlightResult, ParseError, ParseFailure, ParseJob, Parsers, SyntaxResult,
    highlight_lines, parse_with_injections,
};
use crate::core::text::LineIdx;

/// The parse that runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RunningParse {
    buffer: BufferId,
    generation: u64,
    incremental: bool,
}

/// The text and tree a highlight job is for: its generation, revision, and tree version.
type HighlightKey = (u64, Revision, u64);

fn highlight_key(job: &HighlightJob) -> HighlightKey {
    (job.generation, job.revision, job.version)
}

/// Jobs waiting for the worker.
#[derive(Debug, Default)]
struct Pending {
    parses: HashMap<BufferId, ParseJob>,
    highlights: VecDeque<HighlightJob>,
    /// The parse that runs, if one does.
    parsing: Option<RunningParse>,
    /// The buffer whose highlight job runs, and what the job is for.
    highlighting: Option<(BufferId, HighlightKey)>,
    /// The worker's handle was dropped.
    closed: bool,
}

/// What the event loop and the worker share.
#[derive(Debug, Default)]
struct Shared {
    pending: Mutex<Pending>,
    /// Wakes the parse lane.
    wake_parses: Notify,
    /// Wakes the highlight lane.
    wake_highlights: Notify,
    /// The parse that runs is no longer wanted.
    parse_replaced: AtomicBool,
    /// The highlight job that runs is for an older text or tree than a newer job.
    highlight_replaced: AtomicBool,
    /// The worker's handle was dropped: every job stops.
    closing: AtomicBool,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Pending> {
        // A panic while holding the lock leaves plain data behind; carry on with it.
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The event loop's side of the worker.
#[derive(Debug)]
pub struct SyntaxWorker {
    shared: Arc<Shared>,
}

impl SyntaxWorker {
    /// Starts the worker, which sends its results to `services`. It stops when the returned
    /// [`SyntaxWorker`] is dropped.
    #[must_use]
    pub fn spawn(services: mpsc::Sender<ServiceMessage>) -> (Self, JoinHandle<()>) {
        let shared = Arc::new(Shared::default());
        let handle = tokio::spawn(run(Arc::clone(&shared), services));
        (Self { shared }, handle)
    }

    /// Hands a parse to the worker without waiting; it replaces the buffer's pending parse,
    /// and stops the buffer's running parse if that only reparses what changed or is for a
    /// grammar set before.
    pub fn parse(&self, job: ParseJob) {
        {
            let mut pending = self.shared.lock();
            if let Some(running) = pending.parsing
                && running.buffer == job.buffer
                && (running.incremental || running.generation != job.generation)
            {
                self.shared.parse_replaced.store(true, Ordering::Relaxed);
            }
            pending.parses.insert(job.buffer, job);
        }
        self.shared.wake_parses.notify_one();
    }

    /// Hands a highlight job to the worker without waiting. The buffer's jobs for an older
    /// text or tree are dropped, and the running one stops; jobs for other lines of the same
    /// text and tree stay.
    pub fn highlight(&self, job: HighlightJob) {
        {
            let mut pending = self.shared.lock();
            let key = highlight_key(&job);
            if let Some((buffer, running)) = pending.highlighting
                && buffer == job.buffer
                && running != key
            {
                self.shared
                    .highlight_replaced
                    .store(true, Ordering::Relaxed);
            }
            pending
                .highlights
                .retain(|p| p.buffer != job.buffer || highlight_key(p) == key);
            let queued = pending
                .highlights
                .iter()
                .any(|p| p.buffer == job.buffer && p.lines == job.lines);
            if !queued {
                pending.highlights.push_back(job);
            }
        }
        self.shared.wake_highlights.notify_one();
    }
}

impl Drop for SyntaxWorker {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.closing.store(true, Ordering::Relaxed);
        self.shared
            .highlight_replaced
            .store(true, Ordering::Relaxed);
        self.shared.wake_parses.notify_one();
        self.shared.wake_highlights.notify_one();
    }
}

/// Takes the next parse: `None` once the worker is closed, `Some(None)` when none waits.
fn next_parse(shared: &Shared) -> Option<Option<ParseJob>> {
    let mut pending = shared.lock();
    if pending.closed {
        return None;
    }
    let Some(&buffer) = pending.parses.keys().next() else {
        return Some(None);
    };
    let job = pending.parses.remove(&buffer);
    if let Some(job) = &job {
        pending.parsing = Some(RunningParse {
            buffer,
            generation: job.generation,
            incremental: job.is_incremental(),
        });
        shared.parse_replaced.store(false, Ordering::Relaxed);
    }
    Some(job)
}

/// Takes the next highlight job, the oldest: `None` once the worker is closed, `Some(None)`
/// when none waits.
fn next_highlight(shared: &Shared) -> Option<Option<HighlightJob>> {
    let mut pending = shared.lock();
    if pending.closed {
        return None;
    }
    let job = pending.highlights.pop_front();
    if let Some(job) = &job {
        pending.highlighting = Some((job.buffer, highlight_key(job)));
        shared.highlight_replaced.store(false, Ordering::Relaxed);
    }
    Some(job)
}

async fn run(shared: Arc<Shared>, services: mpsc::Sender<ServiceMessage>) {
    tokio::join!(
        parse_lane(Arc::clone(&shared), services.clone()),
        highlight_lane(shared, services),
    );
}

/// Runs parses one after another.
async fn parse_lane(shared: Arc<Shared>, services: mpsc::Sender<ServiceMessage>) {
    let mut parsers = Parsers::default();
    loop {
        let job = match next_parse(&shared) {
            None => break,
            Some(None) => {
                shared.wake_parses.notified().await;
                continue;
            }
            Some(Some(job)) => job,
        };
        let worker = Arc::clone(&shared);
        let done = tokio::task::spawn_blocking(move || {
            let message = run_parse(&mut parsers, &job, &worker);
            (parsers, message)
        })
        .await;
        shared.lock().parsing = None;
        let message = match done {
            Ok((returned, message)) => {
                parsers = returned;
                message
            }
            Err(error) => {
                tracing::warn!(%error, "a parse failed");
                parsers = Parsers::default();
                continue;
            }
        };
        if let Some(message) = message
            && services.send(message).await.is_err()
        {
            break;
        }
    }
}

/// Runs highlight jobs one after another, beside the parses.
async fn highlight_lane(shared: Arc<Shared>, services: mpsc::Sender<ServiceMessage>) {
    loop {
        let job = match next_highlight(&shared) {
            None => break,
            Some(None) => {
                shared.wake_highlights.notified().await;
                continue;
            }
            Some(Some(job)) => job,
        };
        let worker = Arc::clone(&shared);
        let done = tokio::task::spawn_blocking(move || run_highlight(job, &worker)).await;
        shared.lock().highlighting = None;
        let message = match done {
            Ok(message) => message,
            Err(error) => {
                tracing::warn!(%error, "a highlight job failed");
                continue;
            }
        };
        if let Some(message) = message
            && services.send(message).await.is_err()
        {
            break;
        }
    }
}

/// Parses a buffer; the result is `None` when a newer job replaced this one.
fn run_parse(parsers: &mut Parsers, job: &ParseJob, shared: &Shared) -> Option<ServiceMessage> {
    let started = Instant::now();
    let mut timed_out = false;
    let mut stop = || {
        if shared.closing.load(Ordering::Relaxed) || shared.parse_replaced.load(Ordering::Relaxed) {
            return true;
        }
        timed_out = started.elapsed() > job.timeout;
        timed_out
    };
    let tree = match parse_with_injections(
        parsers,
        &job.text,
        job.grammar,
        &job.injections,
        job.tree.as_ref(),
        &job.languages,
        &mut stop,
    ) {
        Ok(tree) => Ok(tree),
        Err(ParseError::Stopped) if timed_out => {
            tracing::info!(
                grammar = job.grammar.name(),
                bytes = job.text.len_bytes(),
                "parsing took too long; highlighting is off for the buffer"
            );
            Err(ParseFailure::TimedOut)
        }
        Err(ParseError::Stopped) => return None,
        Err(ParseError::Grammar(error)) => Err(ParseFailure::Grammar(error)),
    };
    Some(ServiceMessage::Parsed(Box::new(SyntaxResult {
        buffer: job.buffer,
        generation: job.generation,
        revision: job.revision,
        tree,
    })))
}

/// Highlights lines; the result is `None` when a newer job replaced this one.
fn run_highlight(job: HighlightJob, shared: &Shared) -> Option<ServiceMessage> {
    let mut stop = || shared.highlight_replaced.load(Ordering::Relaxed);
    let lines = LineIdx::new(job.lines.start)..LineIdx::new(job.lines.end);
    let highlights = highlight_lines(&job.tree, &job.text, lines, &mut stop);
    if !highlights.complete && shared.highlight_replaced.load(Ordering::Relaxed) {
        return None;
    }
    Some(ServiceMessage::Highlighted(Box::new(HighlightResult {
        buffer: job.buffer,
        generation: job.generation,
        revision: job.revision,
        version: job.version,
        highlights,
    })))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::core::buffer::Revision;
    use crate::core::syntax::{Grammar, Injections, Languages};
    use crate::core::text::Text;

    fn job(text: &str) -> ParseJob {
        ParseJob {
            buffer: BufferId::default(),
            generation: 1,
            revision: Revision::default(),
            grammar: Grammar::Rust,
            injections: Injections::None,
            text: Text::from(text),
            tree: None,
            languages: Arc::new(Languages::default()),
            timeout: Duration::from_secs(10),
        }
    }

    #[tokio::test]
    async fn parses_and_highlights_come_back_as_service_messages() {
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let (tx, mut rx) = mpsc::channel(4);
        let (worker, handle) = SyntaxWorker::spawn(tx);
        worker.parse(job("fn main() {}\n"));
        let Some(ServiceMessage::Parsed(result)) = rx.recv().await else {
            panic!("a parse result");
        };
        let tree = result.tree.expect("a tree");
        assert_eq!(tree.grammar(), Some(Grammar::Rust));

        worker.highlight(HighlightJob {
            buffer: BufferId::default(),
            generation: 1,
            revision: Revision::default(),
            version: 7,
            tree,
            text: Text::from("fn main() {}\n"),
            lines: 0..1,
        });
        let Some(ServiceMessage::Highlighted(result)) = rx.recv().await else {
            panic!("highlights");
        };
        assert_eq!(result.version, 7);
        assert!(result.highlights.complete);
        assert!(!result.highlights.lines.is_empty());
        drop(worker);
        handle.await.expect("the worker stops");
    }

    #[tokio::test]
    async fn a_parse_over_its_time_is_reported() {
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let (tx, mut rx) = mpsc::channel(4);
        let (worker, handle) = SyntaxWorker::spawn(tx);
        let source = "fn f() { let x = [1, 2, 3]; }\n".repeat(20_000);
        worker.parse(ParseJob {
            timeout: Duration::ZERO,
            ..job(&source)
        });
        let Some(ServiceMessage::Parsed(result)) = rx.recv().await else {
            panic!("a parse result");
        };
        assert_eq!(result.tree.err(), Some(ParseFailure::TimedOut));
        drop(worker);
        handle.await.expect("the worker stops");
    }

    #[test]
    fn a_newer_parse_replaces_the_pending_one_and_stops_only_a_parse_it_makes_useless() {
        let worker = SyntaxWorker {
            shared: Arc::new(Shared::default()),
        };
        worker.parse(job("a"));
        worker.parse(ParseJob {
            revision: Revision::default().next(),
            ..job("b")
        });
        let Some(Some(taken)) = next_parse(&worker.shared) else {
            panic!("a parse");
        };
        assert_eq!(taken.revision, Revision::default().next());
        assert!(matches!(next_parse(&worker.shared), Some(None)));
        // A first parse runs to its end: the core brings its tree up to date.
        worker.parse(job("c"));
        assert!(!worker.shared.parse_replaced.load(Ordering::Relaxed));
        // Regression (M3 review H-3): a first parse for a grammar set before ran to its end,
        // and held up the parse for the new one.
        worker.parse(ParseJob {
            generation: 2,
            ..job("d")
        });
        assert!(worker.shared.parse_replaced.load(Ordering::Relaxed));
        // A parse that only reparses what changed stops for any newer job.
        worker.shared.lock().parsing = Some(RunningParse {
            buffer: BufferId::default(),
            generation: 2,
            incremental: true,
        });
        worker.shared.parse_replaced.store(false, Ordering::Relaxed);
        worker.parse(ParseJob {
            generation: 2,
            ..job("e")
        });
        assert!(worker.shared.parse_replaced.load(Ordering::Relaxed));
    }

    #[test]
    fn highlight_jobs_for_other_lines_of_one_tree_all_wait_and_newer_trees_drop_older_ones() {
        // Regression (M3 review H-3): one job waited per buffer, so that a second window on
        // the buffer took the first window's job, whose lines the core never asked for
        // again.
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let text = Text::from("fn main() {}\n");
        let tree = crate::core::syntax::parse(
            &mut Parsers::default(),
            &text,
            Grammar::Rust,
            None,
            &Languages::default(),
            &mut || false,
        )
        .expect("parses");
        let mut ids = slotmap::SlotMap::<BufferId, ()>::with_key();
        let (first, other) = (ids.insert(()), ids.insert(()));
        let job = |buffer, version, lines: std::ops::Range<usize>| HighlightJob {
            buffer,
            generation: 1,
            revision: Revision::default(),
            version,
            tree: tree.clone(),
            text: text.clone(),
            lines,
        };
        let worker = SyntaxWorker {
            shared: Arc::new(Shared::default()),
        };
        let waiting = |worker: &SyntaxWorker| -> Vec<(BufferId, u64, usize)> {
            worker
                .shared
                .lock()
                .highlights
                .iter()
                .map(|j| (j.buffer, j.version, j.lines.start))
                .collect()
        };
        worker.highlight(job(first, 7, 0..30));
        worker.highlight(job(first, 7, 500..530));
        worker.highlight(job(first, 7, 0..30));
        worker.highlight(job(other, 3, 0..10));
        assert_eq!(
            waiting(&worker),
            [(first, 7, 0), (first, 7, 500), (other, 3, 0)]
        );
        let Some(Some(taken)) = next_highlight(&worker.shared) else {
            panic!("a highlight job");
        };
        assert_eq!(taken.lines, 0..30);
        // Other lines of the same tree leave the running job alone.
        worker.highlight(job(first, 7, 40..50));
        assert!(!worker.shared.highlight_replaced.load(Ordering::Relaxed));
        // A newer tree stops it and drops the waiting jobs for the older one.
        worker.highlight(job(first, 8, 0..30));
        assert!(worker.shared.highlight_replaced.load(Ordering::Relaxed));
        assert_eq!(waiting(&worker), [(other, 3, 0), (first, 8, 0)]);
    }

    #[tokio::test]
    async fn highlights_never_wait_for_a_parse() {
        // Regression (M3 review H-3): one lane ran both, so that a long first parse held up
        // every highlight job.
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let (tx, mut rx) = mpsc::channel(4);
        let (worker, handle) = SyntaxWorker::spawn(tx);
        let text = Text::from("fn main() {}\n");
        let tree = crate::core::syntax::parse(
            &mut Parsers::default(),
            &text,
            Grammar::Rust,
            None,
            &Languages::default(),
            &mut || false,
        )
        .expect("parses");
        // A parse that runs until the worker stops: far over its time, with no time limit.
        let source = "fn f() { let x = [1, 2, 3]; }\n".repeat(200_000);
        worker.parse(ParseJob {
            timeout: Duration::MAX,
            ..job(&source)
        });
        // The parse lane takes it before the highlight job comes.
        tokio::time::timeout(Duration::from_secs(30), async {
            while worker.shared.lock().parsing.is_none() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the parse starts");
        worker.highlight(HighlightJob {
            buffer: BufferId::default(),
            generation: 1,
            revision: Revision::default(),
            version: 1,
            tree,
            text,
            lines: 0..1,
        });
        let message = tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("the highlights come before the parse ends");
        assert!(
            matches!(message, Some(ServiceMessage::Highlighted(_))),
            "{message:?}"
        );
        drop(worker);
        handle.await.expect("the worker stops");
    }
}
