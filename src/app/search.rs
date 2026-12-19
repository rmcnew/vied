//! The background search worker (design §7.4, D36): counts matches and finds incremental-search
//! previews off the event loop. The newest job replaces any that has not started, and a running
//! job stops between matches when a newer one arrives.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use super::dispatch::LatestSlot;
use crate::core::event::ServiceMessage;
use crate::core::search::{SearchJob, run_job};

/// The event loop's side of the worker.
#[derive(Debug)]
pub struct SearchWorker {
    slot: LatestSlot<Arc<SearchJob>>,
    /// The id of the newest job, which a running job compares with its own.
    latest: Arc<AtomicU64>,
}

impl SearchWorker {
    /// Starts the worker, which sends its results to `services`. It stops when the returned
    /// [`SearchWorker`] is dropped.
    #[must_use]
    pub fn spawn(services: mpsc::Sender<ServiceMessage>) -> (Self, JoinHandle<()>) {
        let (slot, receiver) = LatestSlot::new();
        let latest = Arc::new(AtomicU64::new(0));
        let handle = tokio::spawn(run(receiver, Arc::clone(&latest), services));
        (Self { slot, latest }, handle)
    }

    /// Hands `job` to the worker without waiting; it replaces any job not yet finished.
    pub fn submit(&self, job: SearchJob) {
        self.latest.store(job.id, Ordering::Relaxed);
        self.slot.publish(Arc::new(job));
    }
}

async fn run(
    mut receiver: watch::Receiver<Option<Arc<SearchJob>>>,
    latest: Arc<AtomicU64>,
    services: mpsc::Sender<ServiceMessage>,
) {
    while receiver.changed().await.is_ok() {
        let Some(job) = receiver.borrow_and_update().clone() else {
            continue;
        };
        let id = job.id;
        let newest = Arc::clone(&latest);
        let outcome = tokio::task::spawn_blocking(move || {
            run_job(&job, &|| newest.load(Ordering::Relaxed) != id)
        })
        .await;
        let outcome = match outcome {
            Ok(Some(outcome)) => outcome,
            // Replaced by a newer job.
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(%error, "a search job failed");
                continue;
            }
        };
        if services
            .send(ServiceMessage::SearchDone { id, outcome })
            .await
            .is_err()
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::{BufferId, Revision, Snapshot};
    use crate::core::search::{CaseRule, Pattern, SearchJobKind, SearchOutcome};
    use crate::core::text::Text;

    fn job(id: u64, text: &str) -> SearchJob {
        SearchJob {
            id,
            snapshot: Snapshot {
                buffer: BufferId::default(),
                revision: Revision::default(),
                text: Text::from(text),
            },
            pattern: Arc::new(Pattern::new("x", CaseRule::default()).expect("valid")),
            cursor: 0,
            kind: SearchJobKind::Count { limit: 100 },
        }
    }

    #[tokio::test]
    async fn results_come_back_as_service_messages() {
        let (tx, mut rx) = mpsc::channel(4);
        let (worker, handle) = SearchWorker::spawn(tx);
        worker.submit(job(3, "x x"));
        let message = rx.recv().await.expect("a result");
        assert_eq!(
            message,
            ServiceMessage::SearchDone {
                id: 3,
                outcome: SearchOutcome::Count {
                    current: 1,
                    total: 2,
                    complete: true
                }
            }
        );
        drop(worker);
        handle.await.expect("the worker stops");
    }
}
