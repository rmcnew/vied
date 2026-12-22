//! The syntax worker (design §9.2, §9.3, plan M3.2, M3.3): parses buffers and highlights lines
//! off the event loop.
//!
//! Each buffer has at most one pending parse and one pending highlight job; a newer job
//! replaces the pending one. Highlight jobs, which a frame waits for, run before parses. A
//! parse that only reparses what changed stops when a newer job for its buffer arrives, since
//! starting again costs little; a first parse runs to the end, and the core brings its older
//! tree up to date with the edits made since. Every parse stops when it takes longer than its
//! job allows, and the buffer then shows as plain text.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;

use crate::core::buffer::BufferId;
use crate::core::event::ServiceMessage;
use crate::core::syntax::{
    HighlightJob, HighlightResult, ParseError, ParseFailure, ParseJob, Parsers, SyntaxResult,
    highlight_lines, parse,
};
use crate::core::text::LineIdx;

/// Jobs waiting for the worker.
#[derive(Debug, Default)]
struct Pending {
    parses: HashMap<BufferId, ParseJob>,
    highlights: HashMap<BufferId, HighlightJob>,
    /// The buffer whose parse runs, if one does.
    parsing: Option<BufferId>,
    /// The buffer whose highlight job runs, if one does.
    highlighting: Option<BufferId>,
    /// The worker's handle was dropped.
    closed: bool,
}

/// What the event loop and the worker share.
#[derive(Debug, Default)]
struct Shared {
    pending: Mutex<Pending>,
    wake: Notify,
    /// A newer parse arrived for the buffer being parsed.
    parse_replaced: AtomicBool,
    /// A newer highlight job arrived for the buffer being highlighted.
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

    /// Hands a parse to the worker without waiting; it replaces the buffer's pending parse.
    pub fn parse(&self, job: ParseJob) {
        {
            let mut pending = self.shared.lock();
            if pending.parsing == Some(job.buffer) {
                self.shared.parse_replaced.store(true, Ordering::Relaxed);
            }
            pending.parses.insert(job.buffer, job);
        }
        self.shared.wake.notify_one();
    }

    /// Hands a highlight job to the worker without waiting; it replaces the buffer's pending
    /// one.
    pub fn highlight(&self, job: HighlightJob) {
        {
            let mut pending = self.shared.lock();
            if pending.highlighting == Some(job.buffer) {
                self.shared
                    .highlight_replaced
                    .store(true, Ordering::Relaxed);
            }
            pending.highlights.insert(job.buffer, job);
        }
        self.shared.wake.notify_one();
    }
}

impl Drop for SyntaxWorker {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.closing.store(true, Ordering::Relaxed);
        self.shared
            .highlight_replaced
            .store(true, Ordering::Relaxed);
        self.shared.wake.notify_one();
    }
}

/// A job the worker took.
enum Work {
    Parse(ParseJob),
    Highlight(HighlightJob),
}

/// Takes the next job: highlights first, then parses.
fn next_work(shared: &Shared) -> Option<Option<Work>> {
    let mut pending = shared.lock();
    if pending.closed {
        return None;
    }
    if let Some(&buffer) = pending.highlights.keys().next()
        && let Some(job) = pending.highlights.remove(&buffer)
    {
        pending.highlighting = Some(buffer);
        shared.highlight_replaced.store(false, Ordering::Relaxed);
        return Some(Some(Work::Highlight(job)));
    }
    if let Some(&buffer) = pending.parses.keys().next()
        && let Some(job) = pending.parses.remove(&buffer)
    {
        pending.parsing = Some(buffer);
        shared.parse_replaced.store(false, Ordering::Relaxed);
        return Some(Some(Work::Parse(job)));
    }
    Some(None)
}

async fn run(shared: Arc<Shared>, services: mpsc::Sender<ServiceMessage>) {
    let mut parsers = Parsers::default();
    loop {
        let work = match next_work(&shared) {
            None => break,
            Some(None) => {
                shared.wake.notified().await;
                continue;
            }
            Some(Some(work)) => work,
        };
        let worker = Arc::clone(&shared);
        let done = tokio::task::spawn_blocking(move || {
            let message = match work {
                Work::Parse(job) => run_parse(&mut parsers, &job, &worker),
                Work::Highlight(job) => run_highlight(job, &worker),
            };
            (parsers, message)
        })
        .await;
        {
            let mut pending = shared.lock();
            pending.parsing = None;
            pending.highlighting = None;
        }
        let message = match done {
            Ok((returned, message)) => {
                parsers = returned;
                message
            }
            Err(error) => {
                tracing::warn!(%error, "a syntax job failed");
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

/// Parses a buffer; the result is `None` when a newer job replaced this one.
fn run_parse(parsers: &mut Parsers, job: &ParseJob, shared: &Shared) -> Option<ServiceMessage> {
    let started = Instant::now();
    let incremental = job.is_incremental();
    let mut timed_out = false;
    let mut stop = || {
        if shared.closing.load(Ordering::Relaxed)
            || incremental && shared.parse_replaced.load(Ordering::Relaxed)
        {
            return true;
        }
        timed_out = started.elapsed() > job.timeout;
        timed_out
    };
    let tree = match parse(
        parsers,
        &job.text,
        job.grammar,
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
    use crate::core::syntax::{Grammar, Languages};
    use crate::core::text::Text;

    fn job(text: &str) -> ParseJob {
        ParseJob {
            buffer: BufferId::default(),
            generation: 1,
            revision: Revision::default(),
            grammar: Grammar::Rust,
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
    fn a_newer_parse_replaces_the_pending_one_and_stops_an_incremental_one() {
        let shared = Shared::default();
        let worker = SyntaxWorker {
            shared: Arc::new(shared),
        };
        worker.parse(job("a"));
        worker.parse(ParseJob {
            revision: Revision::default().next(),
            ..job("b")
        });
        let Some(Some(Work::Parse(taken))) = next_work(&worker.shared) else {
            panic!("a parse");
        };
        assert_eq!(taken.revision, Revision::default().next());
        assert!(matches!(next_work(&worker.shared), Some(None)));
        // While the buffer is parsed, a newer job for it asks the running one to stop.
        assert!(!worker.shared.parse_replaced.load(Ordering::Relaxed));
        worker.parse(job("c"));
        assert!(worker.shared.parse_replaced.load(Ordering::Relaxed));
    }
}
