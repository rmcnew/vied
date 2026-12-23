//! The state kept between sessions (plan M2.11, M3.8, design §18): the command-line and
//! search histories (design §7.3), and the files opened recently, for the picker (design
//! §14.2).
//!
//! This is plain data; the persistence service reads and writes it. Several vied instances
//! can run at once, so each write merges what is on disk with what the instance has, by
//! timestamp, as Vim's viminfo and Neovim's shada do ([`merge_history`]).

use std::collections::HashSet;

use contracts::*;
use serde::{Deserialize, Serialize};

/// The format version of the state file. A file with a later version is left untouched.
pub const STATE_VERSION: u32 = 1;

/// What is kept between sessions.
///
/// # Examples
///
/// ```
/// use vied::core::state::{SavedHistoryEntry, SavedState};
///
/// let entry = |text: &str, time| SavedHistoryEntry {
///     text: text.to_string(),
///     separator: None,
///     time,
/// };
/// let mut mine = SavedState {
///     command_history: vec![entry("w", 10), entry("q", 30)],
///     ..SavedState::default()
/// };
/// let theirs = SavedState {
///     command_history: vec![entry("set nu", 20), entry("w", 40)],
///     ..SavedState::default()
/// };
/// mine.merge(&theirs, 10);
/// let texts: Vec<&str> = mine.command_history.iter().map(|e| e.text.as_str()).collect();
/// assert_eq!(texts, ["set nu", "q", "w"]);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedState {
    /// The `:` history, oldest first.
    pub command_history: Vec<SavedHistoryEntry>,
    /// The search history, oldest first.
    pub search_history: Vec<SavedHistoryEntry>,
    /// The files opened recently, oldest first; at most [`RECENT_FILES_LIMIT`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recent_files: Vec<SavedRecentFile>,
    /// The projects the user decided to trust or not (design §17.1, D29).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trust: Vec<crate::core::trust::SavedTrust>,
}

impl SavedState {
    /// Merges `other` into this state, keeping at most `limit` entries in each history (see
    /// [`merge_history`]).
    pub fn merge(&mut self, other: &SavedState, limit: usize) {
        self.command_history = merge_history(&self.command_history, &other.command_history, limit);
        self.search_history = merge_history(&self.search_history, &other.search_history, limit);
        self.recent_files = merge_recent(&self.recent_files, &other.recent_files);
        self.trust = crate::core::trust::merge_trust(&self.trust, &other.trust);
    }

    /// Returns `true` if there is nothing to keep.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.command_history.is_empty()
            && self.search_history.is_empty()
            && self.recent_files.is_empty()
            && self.trust.is_empty()
    }
}

/// The most recent files kept.
pub const RECENT_FILES_LIMIT: usize = 100;

/// A file opened recently.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SavedRecentFile {
    /// Its absolute path on the local machine.
    pub path: String,
    /// When it was last opened, in seconds since the Unix epoch.
    pub time: u64,
}

/// One history entry kept between sessions.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SavedHistoryEntry {
    /// The line.
    pub text: String,
    /// The separator a search pattern was typed with (`/` or `?`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub separator: Option<char>,
    /// When it was entered or last used, in seconds since the Unix epoch.
    pub time: u64,
}

/// Merges two histories by timestamp: the result holds each line (with its separator) once,
/// at the latest time either history used it, oldest first, and at most `limit` entries, the
/// newest. Entries used in the same second keep their order, `newer`'s after `older`'s.
///
/// # Examples
///
/// ```
/// use vied::core::state::{SavedHistoryEntry, merge_history};
///
/// let entry = |text: &str, time| SavedHistoryEntry {
///     text: text.to_string(),
///     separator: None,
///     time,
/// };
/// let merged = merge_history(&[entry("a", 1), entry("b", 2)], &[entry("a", 3)], 10);
/// assert_eq!(merged, [entry("b", 2), entry("a", 3)]);
/// ```
#[ensures(ret.len() <= limit, "at most `limit` entries are kept")]
pub fn merge_history(
    older: &[SavedHistoryEntry],
    newer: &[SavedHistoryEntry],
    limit: usize,
) -> Vec<SavedHistoryEntry> {
    merge_by_time(
        older,
        newer,
        limit,
        |e| (e.text.as_str(), e.separator),
        |e| e.time,
    )
}

/// Merges two lists of recent files as [`merge_history`] merges histories: each path once, at
/// its latest time, oldest first, and at most [`RECENT_FILES_LIMIT`] of them, the newest.
///
/// # Examples
///
/// ```
/// use vied::core::state::{SavedRecentFile, merge_recent};
///
/// let file = |path: &str, time| SavedRecentFile { path: path.to_string(), time };
/// let merged = merge_recent(&[file("/a", 1), file("/b", 2)], &[file("/a", 3)]);
/// assert_eq!(merged, [file("/b", 2), file("/a", 3)]);
/// ```
#[ensures(ret.len() <= RECENT_FILES_LIMIT, "at most the limit of recent files is kept")]
pub fn merge_recent(older: &[SavedRecentFile], newer: &[SavedRecentFile]) -> Vec<SavedRecentFile> {
    merge_by_time(
        older,
        newer,
        RECENT_FILES_LIMIT,
        |f| f.path.as_str(),
        |f| f.time,
    )
}

/// Keeps the newest entry of each key, at most `limit` of them, oldest first; entries of the
/// same time keep their order, `newer`'s after `older`'s.
fn merge_by_time<'a, T: Clone, K: Eq + std::hash::Hash>(
    older: &'a [T],
    newer: &'a [T],
    limit: usize,
    key: impl Fn(&'a T) -> K,
    time: impl Fn(&T) -> u64,
) -> Vec<T> {
    let mut all: Vec<&T> = older.iter().chain(newer).collect();
    // Stable: entries of the same second keep their order.
    all.sort_by_key(|e| time(e));
    let mut seen: HashSet<K> = HashSet::new();
    let mut kept: Vec<T> = Vec::new();
    for entry in all.into_iter().rev() {
        if kept.len() >= limit {
            break;
        }
        if seen.insert(key(entry)) {
            kept.push(entry.clone());
        }
    }
    kept.reverse();
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn entry(text: &str, time: u64) -> SavedHistoryEntry {
        SavedHistoryEntry {
            text: text.to_string(),
            separator: None,
            time,
        }
    }

    #[test]
    fn a_line_appears_once_at_its_latest_time() {
        let merged = merge_history(&[entry("a", 5), entry("b", 6)], &[entry("a", 7)], 10);
        assert_eq!(merged, [entry("b", 6), entry("a", 7)]);
        let merged = merge_history(&[entry("a", 9)], &[entry("a", 7), entry("c", 8)], 10);
        assert_eq!(merged, [entry("c", 8), entry("a", 9)]);
    }

    #[test]
    fn search_patterns_with_other_separators_are_other_entries() {
        let slash = SavedHistoryEntry {
            separator: Some('/'),
            ..entry("x", 1)
        };
        let question = SavedHistoryEntry {
            separator: Some('?'),
            ..entry("x", 2)
        };
        let merged = merge_history(
            std::slice::from_ref(&slash),
            std::slice::from_ref(&question),
            10,
        );
        assert_eq!(merged, [slash, question]);
    }

    #[test]
    fn recent_files_keep_each_path_once_and_the_newest_hundred() {
        let file = |i: u64| SavedRecentFile {
            path: format!("/f{}", i % 150),
            time: i,
        };
        let older: Vec<_> = (0..200).map(file).collect();
        let merged = merge_recent(&older, &[file(10)]);
        assert_eq!(merged.len(), RECENT_FILES_LIMIT);
        assert_eq!(merged.last(), Some(&file(199)));
        assert!(merged.iter().all(|f| f.time >= 100));
    }

    #[test]
    fn the_newest_entries_are_kept() {
        let older: Vec<_> = (0..5).map(|i| entry(&i.to_string(), i)).collect();
        let merged = merge_history(&older, &[], 2);
        assert_eq!(merged, [entry("3", 3), entry("4", 4)]);
        assert!(merge_history(&older, &older, 0).is_empty());
    }

    #[test]
    fn the_file_format_is_stable() -> Result<(), serde_json::Error> {
        let state = SavedState {
            command_history: vec![entry("w", 1)],
            search_history: vec![SavedHistoryEntry {
                separator: Some('/'),
                ..entry("foo", 2)
            }],
            recent_files: Vec::new(),
            trust: Vec::new(),
        };
        let json = serde_json::to_string(&state)?;
        assert_eq!(
            json,
            r#"{"command_history":[{"text":"w","time":1}],"search_history":[{"text":"foo","separator":"/","time":2}]}"#
        );
        assert_eq!(serde_json::from_str::<SavedState>(&json)?, state);
        let state = SavedState {
            recent_files: vec![SavedRecentFile {
                path: "/a.rs".to_string(),
                time: 3,
            }],
            ..state
        };
        let json = serde_json::to_string(&state)?;
        assert!(json.ends_with(r#","recent_files":[{"path":"/a.rs","time":3}]}"#));
        assert_eq!(serde_json::from_str::<SavedState>(&json)?, state);
        assert_eq!(
            serde_json::from_str::<SavedState>("{}")?,
            SavedState::default()
        );
        Ok(())
    }

    proptest! {
        /// Merging is order-independent in content: both instances end with the same lines.
        #[test]
        fn merging_keeps_every_line_once(
            a in proptest::collection::vec(("[a-c]", 0u64..20), 0..12),
            b in proptest::collection::vec(("[a-c]", 0u64..20), 0..12),
        ) {
            let to_entries = |v: &[(String, u64)]| -> Vec<SavedHistoryEntry> {
                v.iter().map(|(t, time)| entry(t, *time)).collect()
            };
            let (a, b) = (to_entries(&a), to_entries(&b));
            let merged = merge_history(&a, &b, 100);
            let mut lines: Vec<&str> = merged.iter().map(|e| e.text.as_str()).collect();
            let unique = lines.len();
            lines.sort_unstable();
            lines.dedup();
            prop_assert_eq!(lines.len(), unique);
            let mut expected: Vec<&str> = a.iter().chain(&b).map(|e| e.text.as_str()).collect();
            expected.sort_unstable();
            expected.dedup();
            prop_assert_eq!(lines, expected);
            prop_assert!(merged.windows(2).all(|w| w[0].time <= w[1].time));
        }
    }
}
