//! The background diff worker (design §13): compares the buffers of diff mode and finds the
//! hunks of Git's change signs off the event loop. Each job has a key (a diff group or a
//! buffer's signs); a newer job for a key replaces one that has not started, so a burst of
//! changes costs one diff. Jobs run one at a time on the blocking thread pool.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::core::diff::{DiffJob, DiffKey, run_job};
use crate::core::event::ServiceMessage;

/// The jobs waiting, by key.
type Waiting = Arc<Mutex<BTreeMap<DiffKey, DiffJob>>>;

/// The event loop's side of the worker.
#[derive(Debug)]
pub struct DiffWorker {
    waiting: Waiting,
    /// Wakes the worker; it stops when this is dropped.
    wake: mpsc::Sender<()>,
}

impl DiffWorker {
    /// Starts the worker, which sends its results to `services`. It stops when the returned
    /// [`DiffWorker`] is dropped.
    #[must_use]
    pub fn spawn(services: mpsc::Sender<ServiceMessage>) -> (Self, JoinHandle<()>) {
        let waiting = Waiting::default();
        let (wake, woken) = mpsc::channel(1);
        let handle = tokio::spawn(run(Arc::clone(&waiting), woken, services));
        (Self { waiting, wake }, handle)
    }

    /// Hands `job` to the worker without waiting; it replaces a job for the same key that
    /// has not started.
    pub fn submit(&self, job: DiffJob) {
        self.waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(job.key, job);
        // A full channel means the worker is already woken and will see the job.
        let _ = self.wake.try_send(());
    }
}

/// Takes the next job waiting.
fn next_job(waiting: &Waiting) -> Option<DiffJob> {
    waiting
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pop_first()
        .map(|(_, job)| job)
}

async fn run(
    waiting: Waiting,
    mut woken: mpsc::Receiver<()>,
    services: mpsc::Sender<ServiceMessage>,
) {
    while woken.recv().await.is_some() {
        while let Some(job) = next_job(&waiting) {
            let done = match tokio::task::spawn_blocking(move || run_job(&job)).await {
                Ok(done) => done,
                Err(error) => {
                    tracing::warn!(%error, "a diff job failed");
                    continue;
                }
            };
            if services
                .send(ServiceMessage::DiffDone(Box::new(done)))
                .await
                .is_err()
            {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::diff::{DiffJobKind, DiffOptions, DiffOutcome, Hunk};
    use crate::core::text::Text;

    fn job(key: DiffKey, serial: u64, base: &str, text: &str) -> DiffJob {
        DiffJob {
            key,
            serial,
            options: DiffOptions::default(),
            kind: DiffJobKind::Hunks {
                base: Text::from(base),
                text: Text::from(text),
            },
        }
    }

    #[tokio::test]
    async fn results_come_back_as_service_messages() {
        let (tx, mut rx) = mpsc::channel(4);
        let (worker, handle) = DiffWorker::spawn(tx);
        worker.submit(job(DiffKey::Group(1), 7, "a\nb\n", "a\nc\n"));
        let message = rx.recv().await.expect("a result");
        let ServiceMessage::DiffDone(done) = message else {
            panic!("expected a diff result, got {message:?}");
        };
        assert_eq!(done.serial, 7);
        assert_eq!(
            done.outcome,
            Ok(DiffOutcome::Hunks(vec![Hunk {
                before: 1..2,
                after: 1..2
            }]))
        );
        drop(worker);
        handle.await.expect("the worker stops");
    }

    #[test]
    fn a_newer_job_replaces_one_waiting_for_the_same_key() {
        let waiting = Waiting::default();
        let (wake, _woken) = mpsc::channel(1);
        let worker = DiffWorker {
            waiting: Arc::clone(&waiting),
            wake,
        };
        worker.submit(job(DiffKey::Group(1), 1, "a", "b"));
        worker.submit(job(DiffKey::Group(1), 2, "a", "c"));
        worker.submit(job(DiffKey::Group(2), 3, "a", "d"));
        let serials: Vec<u64> = std::iter::from_fn(|| next_job(&waiting))
            .map(|j| j.serial)
            .collect();
        assert_eq!(serials, vec![2, 3]);
    }
}
