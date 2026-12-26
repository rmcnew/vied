//! Time for the pure core (G4).
//!
//! The core never reads the system clock: it receives a [`Clock`], so that tests control time
//! and the core stays deterministic. The application layer provides the real clock.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// A monotonic clock.
pub trait Clock: Send + Sync + fmt::Debug {
    /// Returns the time elapsed since an arbitrary, fixed starting point.
    fn now(&self) -> Duration;
}

/// A clock that moves only when told to, for tests and deterministic replays.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use guru::core::clock::{Clock, ManualClock};
///
/// let clock = ManualClock::default();
/// clock.advance(Duration::from_millis(5));
/// assert_eq!(clock.now(), Duration::from_millis(5));
/// ```
#[derive(Debug, Default)]
pub struct ManualClock {
    nanos: AtomicU64,
}

impl ManualClock {
    /// Moves the clock forward by `by` (saturating at the maximum representable time).
    pub fn advance(&self, by: Duration) {
        let step = u64::try_from(by.as_nanos()).unwrap_or(u64::MAX);
        // `fetch_update` is deprecated in favor of `try_update`, which is not available at the
        // current MSRV (1.97.1). Convert this call to `try_update` and remove the `allow` when
        // the MSRV is updated to Rust 1.99.1 or later.
        #[allow(deprecated)]
        let _ = self
            .nanos
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                Some(n.saturating_add(step))
            });
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Duration {
        Duration::from_nanos(self.nanos.load(Ordering::SeqCst))
    }
}
