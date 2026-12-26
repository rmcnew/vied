//! Work for the background search worker (design §7.4, D36): match counts (`[3/120]`) and
//! incremental-search previews, computed over a snapshot so that the editor never waits. The
//! worker runs [`run_job`]; the newest job replaces older ones, which stop between matches.

use std::ops::Range;
use std::sync::Arc;

use super::{LineMatches, Pattern, Search, search};
use crate::core::buffer::Snapshot;

/// A search for the background worker.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchJob {
    /// Identifies the job; the editor ignores the result of an older one.
    pub id: u64,
    /// The text to search.
    pub snapshot: Snapshot,
    /// The pattern.
    pub pattern: Arc<Pattern>,
    /// The cursor, as a byte offset.
    pub cursor: usize,
    /// What to find.
    pub kind: SearchJobKind,
}

/// What a [`SearchJob`] finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchJobKind {
    /// The number of matches and which of them the cursor is at, counting at most `limit`.
    Count {
        /// The most matches counted.
        limit: usize,
    },
    /// The match a search typed so far would go to (`:help 'incsearch'`).
    Preview {
        /// `/` rather than `?`.
        forward: bool,
        /// 'wrapscan'.
        wrap: bool,
    },
}

/// The result of a [`SearchJob`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SearchOutcome {
    /// The count of matches.
    Count {
        /// The match the cursor is at or after, from 1; 0 if it is before the first.
        current: usize,
        /// The number of matches counted.
        total: usize,
        /// `false` if counting stopped at the limit.
        complete: bool,
    },
    /// The match an incremental search goes to, as a byte range, if any.
    Preview {
        /// The match.
        found: Option<Range<usize>>,
    },
    /// The search failed (it reached the backtrack limit).
    Failed,
}

/// Runs `job`; returns `None` if `cancelled` became `true` before it finished. `cancelled` is
/// checked between matches.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use guru::core::buffer::{BufferId, Revision, Snapshot};
/// use guru::core::search::{CaseRule, Pattern, SearchJob, SearchJobKind, SearchOutcome, run_job};
/// use guru::core::text::Text;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let job = SearchJob {
///     id: 1,
///     snapshot: Snapshot {
///         buffer: BufferId::default(),
///         revision: Revision::default(),
///         text: Text::from("a b a"),
///     },
///     pattern: Arc::new(Pattern::new("a", CaseRule::default())?),
///     cursor: 4,
///     kind: SearchJobKind::Count { limit: 100 },
/// };
/// let outcome = run_job(&job, &|| false);
/// assert_eq!(outcome, Some(SearchOutcome::Count { current: 2, total: 2, complete: true }));
/// # Ok(())
/// # }
/// ```
pub fn run_job(job: &SearchJob, cancelled: &dyn Fn() -> bool) -> Option<SearchOutcome> {
    let mut text = String::with_capacity(job.snapshot.text.len_bytes());
    for chunk in job.snapshot.text.chunks() {
        text.push_str(chunk);
    }
    if cancelled() {
        return None;
    }
    match job.kind {
        SearchJobKind::Count { limit } => {
            let mut current = 0;
            let mut total = 0;
            for found in LineMatches::new(&job.pattern, &text, 0) {
                if cancelled() {
                    return None;
                }
                let Ok(found) = found else {
                    return Some(SearchOutcome::Failed);
                };
                total += 1;
                if found.start <= job.cursor {
                    current = total;
                }
                if total >= limit {
                    return Some(SearchOutcome::Count {
                        current,
                        total,
                        complete: false,
                    });
                }
            }
            Some(SearchOutcome::Count {
                current,
                total,
                complete: true,
            })
        }
        SearchJobKind::Preview { forward, wrap } => {
            let request = Search {
                forward,
                from: job.cursor,
                match_end: false,
                accept_at_start: false,
                wrap,
            };
            match search(&job.pattern, &text, request) {
                Ok(found) => Some(SearchOutcome::Preview {
                    found: found.map(|f| f.range),
                }),
                Err(_) => Some(SearchOutcome::Failed),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::{BufferId, Revision};
    use crate::core::search::CaseRule;
    use crate::core::text::Text;
    use std::cell::Cell;

    fn job(text: &str, pattern: &str, cursor: usize, kind: SearchJobKind) -> SearchJob {
        SearchJob {
            id: 7,
            snapshot: Snapshot {
                buffer: BufferId::default(),
                revision: Revision::default(),
                text: Text::from(text),
            },
            pattern: Arc::new(Pattern::new(pattern, CaseRule::default()).expect("valid")),
            cursor,
            kind,
        }
    }

    #[test]
    fn counts_stop_at_the_limit() {
        let j = job("a a a a", "a", 2, SearchJobKind::Count { limit: 3 });
        assert_eq!(
            run_job(&j, &|| false),
            Some(SearchOutcome::Count {
                current: 2,
                total: 3,
                complete: false
            })
        );
    }

    #[test]
    fn a_newer_job_cancels_between_matches() {
        let j = job("a a a a", "a", 0, SearchJobKind::Count { limit: 100 });
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            checks.get() > 2
        };
        assert_eq!(run_job(&j, &cancelled), None);
    }

    #[test]
    fn previews_find_the_next_match() {
        let preview = SearchJobKind::Preview {
            forward: true,
            wrap: true,
        };
        let j = job("ab ab", "ab", 0, preview);
        assert_eq!(
            run_job(&j, &|| false),
            Some(SearchOutcome::Preview { found: Some(3..5) })
        );
        let j = job("ab ab", "zz", 0, preview);
        assert_eq!(
            run_job(&j, &|| false),
            Some(SearchOutcome::Preview { found: None })
        );
    }
}
