//! The state kept between sessions (plan M2.11, M3.8, M9.2, design §18): the command-line and
//! search histories (design §7.3), the files opened recently, for the picker (design §14.2),
//! the registers, the global and numbered marks, the jump list, and each file's marks, last
//! position, and change list (design §5.5).
//!
//! Sizes are bounded as Neovim's shada bounds them by default (`'100,<50,s10`): the marks of
//! at most [`FILES_LIMIT`] files, registers of at most [`REGISTER_LINES_LIMIT`] lines and
//! [`REGISTER_BYTES_LIMIT`] bytes, and at most [`JUMPS_LIMIT`] jumps and [`CHANGES_LIMIT`]
//! changes per file. Files on the persistence skip list never appear (D38, G26); the editor
//! leaves them out.
//!
//! This is plain data; the persistence service reads and writes it. Several guru instances
//! can run at once, so each write merges what is on disk with what the instance has, by
//! timestamp, as Vim's viminfo and Neovim's shada do ([`merge_history`]).

use std::collections::{BTreeMap, HashSet};

use contracts::*;
use serde::{Deserialize, Serialize};

use crate::core::location::{EnvPath, Location, RemoteName, RemotePath};
use crate::core::text::{ByteCol, LineIdx, Position};

/// The format version of the state file. A file with a later version is left untouched.
pub const STATE_VERSION: u32 = 1;

/// What is kept between sessions.
///
/// # Examples
///
/// ```
/// use guru::core::state::{SavedHistoryEntry, SavedState};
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
    /// The registers `a`–`z`, `0`–`9`, and `-`, never the clipboard's, nor text taken from a
    /// file on the skip list (G26).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub registers: Vec<SavedRegister>,
    /// The global marks `A`–`Z`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<SavedMark>,
    /// The global marks deleted with `:delmarks`, each with when it was deleted, so that a
    /// mark set before that time, in the file or by another instance, is not brought back by
    /// merging (as Vim's viminfo keeps the time a mark was deleted).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deleted_marks: Vec<SavedDeletion>,
    /// Where the cursor was when guru exited, oldest first: the newest is `'0`, the one
    /// before it `'1`, up to `'9`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exits: Vec<SavedPlace>,
    /// The jump list, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub jumps: Vec<SavedPlace>,
    /// Each file's marks, last position, and change list, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<SavedFile>,
}

impl SavedState {
    /// Merges `other` into this state, keeping at most `limit` entries in each history (see
    /// [`merge_history`]), and the other lists within their limits.
    #[ensures(
        self.command_history.len() <= limit && self.search_history.len() <= limit,
        "at most `limit` entries are kept in each history"
    )]
    #[ensures(
        self.files.len() <= FILES_LIMIT
            && self.exits.len() <= EXITS_LIMIT
            && self.jumps.len() <= JUMPS_LIMIT
            && self.files.iter().all(|f| f.changes.len() <= CHANGES_LIMIT),
        "the files, exits, jumps, and change lists are within their limits"
    )]
    #[ensures(
        self.registers.iter().all(SavedRegister::is_valid)
            && self.marks.iter().all(|m| m.name.is_ascii_uppercase()),
        "only registers and marks that may be kept are kept"
    )]
    pub fn merge(&mut self, other: &SavedState, limit: usize) {
        self.command_history = merge_history(&self.command_history, &other.command_history, limit);
        self.search_history = merge_history(&self.search_history, &other.search_history, limit);
        self.recent_files = merge_recent(&self.recent_files, &other.recent_files);
        self.trust = crate::core::trust::merge_trust(&self.trust, &other.trust);
        let registers = |r: &&SavedRegister| r.is_valid();
        self.registers = merge_by_time(
            &filtered(&self.registers, registers),
            &filtered(&other.registers, registers),
            usize::MAX,
            |r| r.name,
            |r| r.time,
        );
        let marks = |m: &&SavedMark| m.name.is_ascii_uppercase();
        self.marks = merge_by_time(
            &filtered(&self.marks, marks),
            &filtered(&other.marks, marks),
            usize::MAX,
            |m| m.name,
            |m| m.time,
        );
        let deleted = |d: &&SavedDeletion| d.name.is_ascii_uppercase();
        let deletions = merge_by_time(
            &filtered(&self.deleted_marks, deleted),
            &filtered(&other.deleted_marks, deleted),
            usize::MAX,
            |d| d.name,
            |d| d.time,
        );
        // A deletion removes the mark of its name set before it, or in the same second; a
        // mark set after it leaves nothing to remember about the deletion.
        self.marks.retain(|m| {
            !deletions
                .iter()
                .any(|d| d.name == m.name && d.time >= m.time)
        });
        self.deleted_marks = deletions
            .into_iter()
            .filter(|d| !self.marks.iter().any(|m| m.name == d.name))
            .collect();
        let place = |p: &SavedPlace| (p.file.clone(), p.pos.line);
        self.exits = merge_by_time(&self.exits, &other.exits, EXITS_LIMIT, place, |p| p.time);
        self.jumps = merge_by_time(&self.jumps, &other.jumps, JUMPS_LIMIT, place, |p| p.time);
        self.files = merge_by_time(
            &self.files,
            &other.files,
            FILES_LIMIT,
            |f| f.file.clone(),
            |f| f.time,
        );
        for file in &mut self.files {
            file.normalize();
        }
    }

    /// Returns `true` if there is nothing to keep.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.command_history.is_empty()
            && self.search_history.is_empty()
            && self.recent_files.is_empty()
            && self.trust.is_empty()
            && self.registers.is_empty()
            && self.marks.is_empty()
            && self.deleted_marks.is_empty()
            && self.exits.is_empty()
            && self.jumps.is_empty()
            && self.files.is_empty()
    }
}

/// The most files whose marks are kept (shada's `'100`).
pub const FILES_LIMIT: usize = 100;
/// The most jumps kept, as many as a window's jump list holds.
pub const JUMPS_LIMIT: usize = crate::core::marks::JUMP_LIST_SIZE;
/// The most changes kept per file, as many as a buffer's change list holds.
pub const CHANGES_LIMIT: usize = crate::core::marks::CHANGE_LIST_SIZE;
/// The places guru exited at that are kept: `'0` to `'9`.
pub const EXITS_LIMIT: usize = 10;
/// The most lines of a register kept (shada's `<50`); a longer register is not kept.
pub const REGISTER_LINES_LIMIT: usize = 50;
/// The most bytes of a register kept (shada's `s10`); a larger register is not kept.
pub const REGISTER_BYTES_LIMIT: usize = 10 * 1024;

/// The registers kept between sessions: `a`–`z`, `0`–`9`, and `-` (`:help shada-<`).
#[must_use]
pub fn is_kept_register(name: char) -> bool {
    name.is_ascii_lowercase() || name.is_ascii_digit() || name == '-'
}

/// A position in a file as the state file keeps it: a line counted from 1 and a byte column
/// counted from 0, as Vim's `getpos()` and shada count them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct SavedPosition {
    /// The line, from 1.
    pub line: u64,
    /// The byte column, from 0.
    pub col: u64,
}

impl From<Position> for SavedPosition {
    fn from(pos: Position) -> Self {
        Self {
            line: u64::try_from(pos.line.get())
                .unwrap_or(u64::MAX)
                .saturating_add(1),
            col: u64::try_from(pos.col.get()).unwrap_or(u64::MAX),
        }
    }
}

impl From<SavedPosition> for Position {
    /// Converts back; the result may lie outside the text, which the editor checks.
    fn from(pos: SavedPosition) -> Self {
        let line = usize::try_from(pos.line.saturating_sub(1)).unwrap_or(usize::MAX);
        let col = usize::try_from(pos.col).unwrap_or(usize::MAX);
        Position::new(LineIdx::new(line), ByteCol::new(col))
    }
}

/// A register kept between sessions.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SavedRegister {
    /// Its name (see [`is_kept_register`]).
    pub name: char,
    /// How it is put.
    pub kind: SavedRegisterKind,
    /// The width of a blockwise register, in display columns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<usize>,
    /// Its lines.
    pub lines: Vec<String>,
    /// When it was set, in seconds since the Unix epoch.
    pub time: u64,
}

impl std::fmt::Debug for SavedRegister {
    /// Shows the shape only: register contents never go into logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedRegister")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("lines", &self.lines.len())
            .field("time", &self.time)
            .finish()
    }
}

impl SavedRegister {
    /// Returns `true` if the register may be kept: a kept name, at least one line and at
    /// most [`REGISTER_LINES_LIMIT`], no line break inside a line (a register's lines carry
    /// none), at most [`REGISTER_BYTES_LIMIT`] bytes, and a block no wider than
    /// [`REGISTER_BYTES_LIMIT`] columns.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        is_kept_register(self.name)
            && !self.lines.is_empty()
            && self.lines.len() <= REGISTER_LINES_LIMIT
            && self.lines.iter().all(|line| !line.contains('\n'))
            && self
                .lines
                .iter()
                .map(|l| l.len().saturating_add(1))
                .sum::<usize>()
                <= REGISTER_BYTES_LIMIT.saturating_add(1)
            && self.width.is_none_or(|width| width <= REGISTER_BYTES_LIMIT)
    }
}

/// How a kept register is put.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SavedRegisterKind {
    /// Inside a line.
    #[default]
    Charwise,
    /// As whole lines.
    Linewise,
    /// As a block.
    Blockwise,
}

/// A global mark kept between sessions.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SavedMark {
    /// Its name, `A`–`Z`.
    pub name: char,
    /// The file (see [`location_text`]).
    pub file: String,
    /// Where it is.
    #[serde(flatten)]
    pub pos: SavedPosition,
    /// When it was set, in seconds since the Unix epoch.
    pub time: u64,
}

/// A global mark deleted with `:delmarks` (see [`SavedState::deleted_marks`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct SavedDeletion {
    /// The mark's name, `A`–`Z`.
    pub name: char,
    /// When it was deleted, in seconds since the Unix epoch.
    pub time: u64,
}

/// A place in a file: an entry of the jump list, or where guru exited.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SavedPlace {
    /// The file (see [`location_text`]).
    pub file: String,
    /// The place.
    #[serde(flatten)]
    pub pos: SavedPosition,
    /// When it was made, in seconds since the Unix epoch.
    pub time: u64,
}

/// What is kept of one file: its marks `a`–`z`, where the cursor was when it was last left
/// (`'"`), and its change list.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SavedFile {
    /// The file (see [`location_text`]).
    pub file: String,
    /// When the record last changed, in seconds since the Unix epoch.
    pub time: u64,
    /// `'"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<SavedPosition>,
    /// The marks `a`–`z`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub marks: BTreeMap<char, SavedPosition>,
    /// The change list, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<SavedPosition>,
}

impl SavedFile {
    /// Returns `true` if the record holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.last.is_none() && self.marks.is_empty() && self.changes.is_empty()
    }

    /// Returns `true` if `other` holds the same marks and places, whatever their times.
    #[must_use]
    pub fn same_places(&self, other: &SavedFile) -> bool {
        self.file == other.file
            && self.last == other.last
            && self.marks == other.marks
            && self.changes == other.changes
    }

    /// Drops what a file read from disk may hold beyond the limits: marks other than
    /// `a`–`z`, and changes beyond [`CHANGES_LIMIT`] (the newest are kept).
    fn normalize(&mut self) {
        self.marks.retain(|name, _| name.is_ascii_lowercase());
        let extra = self.changes.len().saturating_sub(CHANGES_LIMIT);
        self.changes.drain(..extra);
    }
}

/// The text the state file keeps for a location: the path of a local file and the remote
/// name of another (`ssh://host/path`), or `None` for a path that is not UTF-8.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::location::{EnvPath, Location};
/// use guru::core::state::{location_text, parse_location};
///
/// let local = Location::local(EnvPath::new("/home/a/notes.txt")?);
/// assert_eq!(location_text(&local).as_deref(), Some("/home/a/notes.txt"));
/// let remote = parse_location("ssh://build-01/srv/app.rs").ok_or("a location")?;
/// assert_eq!(location_text(&remote).as_deref(), Some("ssh://build-01/srv/app.rs"));
/// assert_eq!(parse_location("notes.txt"), None);
/// # Ok(())
/// # }
/// ```
#[must_use]
pub fn location_text(location: &Location) -> Option<String> {
    std::str::from_utf8(location.path.as_bytes()).ok()?;
    Some(location.to_string())
}

/// Reads back what [`location_text`] wrote; `None` for anything else.
#[must_use]
pub fn parse_location(text: &str) -> Option<Location> {
    if text.starts_with('/') {
        return EnvPath::new(text).ok().map(Location::local);
    }
    match RemoteName::parse(text) {
        Ok(Some(RemoteName {
            env,
            path: RemotePath::Absolute(path),
        })) => Some(Location::new(env, path)),
        _ => None,
    }
}

/// Clones the entries `keep` accepts.
fn filtered<T: Clone>(entries: &[T], keep: impl Fn(&&T) -> bool) -> Vec<T> {
    entries.iter().filter(keep).cloned().collect()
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
/// use guru::core::state::{SavedHistoryEntry, merge_history};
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
/// use guru::core::state::{SavedRecentFile, merge_recent};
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
    if limit == 0 {
        return Vec::new();
    }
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
            ..SavedState::default()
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

    fn place(file: &str, line: u64, time: u64) -> SavedPlace {
        SavedPlace {
            file: file.to_string(),
            pos: SavedPosition { line, col: 0 },
            time,
        }
    }

    fn register(name: char, text: &str, time: u64) -> SavedRegister {
        SavedRegister {
            name,
            lines: vec![text.to_string()],
            time,
            ..SavedRegister::default()
        }
    }

    #[test]
    fn marks_registers_and_files_round_trip() -> Result<(), serde_json::Error> {
        let state = SavedState {
            registers: vec![SavedRegister {
                kind: SavedRegisterKind::Blockwise,
                width: Some(3),
                ..register('a', "abc", 5)
            }],
            marks: vec![SavedMark {
                name: 'A',
                file: "/a.rs".to_string(),
                pos: SavedPosition { line: 3, col: 1 },
                time: 6,
            }],
            exits: vec![place("/a.rs", 4, 7)],
            jumps: vec![place("ssh://host/b.rs", 9, 8)],
            files: vec![SavedFile {
                file: "/a.rs".to_string(),
                time: 9,
                last: Some(SavedPosition { line: 2, col: 0 }),
                marks: BTreeMap::from([('q', SavedPosition { line: 1, col: 2 })]),
                changes: vec![SavedPosition { line: 5, col: 0 }],
            }],
            ..SavedState::default()
        };
        let json = serde_json::to_string(&state)?;
        assert_eq!(
            json,
            r#"{"command_history":[],"search_history":[],"registers":[{"name":"a","kind":"blockwise","width":3,"lines":["abc"],"time":5}],"marks":[{"name":"A","file":"/a.rs","line":3,"col":1,"time":6}],"exits":[{"file":"/a.rs","line":4,"col":0,"time":7}],"jumps":[{"file":"ssh://host/b.rs","line":9,"col":0,"time":8}],"files":[{"file":"/a.rs","time":9,"last":{"line":2,"col":0},"marks":{"q":{"line":1,"col":2}},"changes":[{"line":5,"col":0}]}]}"#
        );
        assert_eq!(serde_json::from_str::<SavedState>(&json)?, state);
        Ok(())
    }

    #[test]
    fn instances_merge_marks_and_registers_by_time() {
        let mut mine = SavedState {
            registers: vec![register('a', "mine", 10), register('b', "old", 1)],
            marks: vec![SavedMark {
                name: 'A',
                file: "/mine".to_string(),
                time: 10,
                ..SavedMark::default()
            }],
            ..SavedState::default()
        };
        let theirs = SavedState {
            registers: vec![register('a', "theirs", 5), register('b', "new", 20)],
            marks: vec![SavedMark {
                name: 'A',
                file: "/theirs".to_string(),
                time: 5,
                ..SavedMark::default()
            }],
            ..SavedState::default()
        };
        mine.merge(&theirs, 10);
        let text = |name: char| {
            mine.registers
                .iter()
                .find(|r| r.name == name)
                .and_then(|r| r.lines.first().cloned())
        };
        assert_eq!(text('a').as_deref(), Some("mine"));
        assert_eq!(text('b').as_deref(), Some("new"));
        assert_eq!(mine.marks.len(), 1);
        assert_eq!(mine.marks.first().map(|m| m.file.as_str()), Some("/mine"));
    }

    #[test]
    fn sizes_are_bounded_and_invalid_entries_dropped() {
        let files: Vec<SavedFile> = (0..150)
            .map(|i| SavedFile {
                file: format!("/f{i}"),
                time: i,
                changes: vec![SavedPosition::default(); 120],
                marks: BTreeMap::from([
                    ('a', SavedPosition::default()),
                    ('A', SavedPosition::default()),
                ]),
                ..SavedFile::default()
            })
            .collect();
        let exits: Vec<SavedPlace> = (0..20).map(|i| place("/x", i % 15, i)).collect();
        let jumps: Vec<SavedPlace> = (0..300).map(|i| place("/x", i, i)).collect();
        let mut state = SavedState {
            files,
            exits,
            jumps,
            registers: vec![
                register('+', "clipboard", 1),
                register('*', "selection", 1),
                register('a', &"x".repeat(REGISTER_BYTES_LIMIT + 1), 1),
                SavedRegister {
                    lines: vec![String::new(); REGISTER_LINES_LIMIT + 1],
                    ..register('b', "", 1)
                },
                register('c', "kept", 1),
                SavedRegister {
                    kind: SavedRegisterKind::Blockwise,
                    width: Some(REGISTER_BYTES_LIMIT + 1),
                    ..register('d', "wide", 1)
                },
            ],
            marks: vec![SavedMark {
                name: 'a',
                ..SavedMark::default()
            }],
            ..SavedState::default()
        };
        state.merge(&SavedState::default(), 10);
        assert_eq!(state.files.len(), FILES_LIMIT);
        assert_eq!(state.files.first().map(|f| f.time), Some(50));
        assert!(state.files.iter().all(|f| f.changes.len() == CHANGES_LIMIT));
        assert!(state.files.iter().all(|f| f.marks.keys().eq(['a'].iter())));
        assert_eq!(state.exits.len(), EXITS_LIMIT);
        assert_eq!(state.exits.last().map(|p| p.time), Some(19));
        assert_eq!(state.jumps.len(), JUMPS_LIMIT);
        let names: Vec<char> = state.registers.iter().map(|r| r.name).collect();
        assert_eq!(names, ['c']);
        assert!(state.marks.is_empty());
    }

    #[test]
    fn registers_with_line_breaks_inside_lines_or_no_lines_are_dropped() {
        // Regression (review M9 M-5): a hostile state file's register put line breaks inside
        // a line, which every put and `:registers` assume never happens.
        let mut state = SavedState {
            registers: vec![
                register('a', "one\ntwo", 1),
                SavedRegister {
                    lines: Vec::new(),
                    ..register('b', "", 1)
                },
                register('c', "kept", 1),
                register('d', "", 1),
            ],
            ..SavedState::default()
        };
        state.merge(&SavedState::default(), 10);
        let names: Vec<char> = state.registers.iter().map(|r| r.name).collect();
        assert_eq!(names, ['c', 'd']);
    }

    fn mark(name: char, file: &str, time: u64) -> SavedMark {
        SavedMark {
            name,
            file: file.to_string(),
            time,
            ..SavedMark::default()
        }
    }

    #[test]
    fn a_deleted_mark_stays_deleted_until_set_again() {
        // Regression (review M9 M-1): merging with the file brought back a mark deleted with
        // `:delmarks`.
        let deletion = |name, time| SavedDeletion { name, time };
        let mut on_disk = SavedState {
            marks: vec![mark('A', "/old", 10), mark('B', "/b", 10)],
            ..SavedState::default()
        };
        let mine = SavedState {
            deleted_marks: vec![deletion('A', 20)],
            ..SavedState::default()
        };
        on_disk.merge(&mine, 10);
        let names: Vec<char> = on_disk.marks.iter().map(|m| m.name).collect();
        assert_eq!(names, ['B']);
        assert_eq!(on_disk.deleted_marks, [deletion('A', 20)]);
        // Another instance that still has the old mark does not bring it back.
        let theirs = SavedState {
            marks: vec![mark('A', "/old", 10)],
            ..SavedState::default()
        };
        on_disk.merge(&theirs, 10);
        assert!(on_disk.marks.iter().all(|m| m.name != 'A'));
        // A mark set after the deletion wins, and the deletion is forgotten.
        let later = SavedState {
            marks: vec![mark('A', "/new", 30)],
            ..SavedState::default()
        };
        on_disk.merge(&later, 10);
        let a = on_disk.marks.iter().find(|m| m.name == 'A');
        assert_eq!(a.map(|m| m.file.as_str()), Some("/new"));
        assert!(on_disk.deleted_marks.is_empty());
        // Deletions of names that are not global marks are dropped.
        let mut odd = SavedState {
            deleted_marks: vec![deletion('a', 1), deletion('0', 1)],
            ..SavedState::default()
        };
        odd.merge(&SavedState::default(), 10);
        assert!(odd.deleted_marks.is_empty());
    }

    #[test]
    fn locations_round_trip_through_their_text() {
        for text in [
            "/a/b.txt",
            "ssh://alice@host:2222/srv/x",
            "container://dev/w/y",
        ] {
            let location = parse_location(text).expect("a location");
            assert_eq!(location_text(&location).as_deref(), Some(text));
        }
        assert_eq!(parse_location("relative"), None);
        assert_eq!(parse_location("ssh://host/~/x"), None);
        let bytes = Location::local(EnvPath::new(b"/a\xff".to_vec()).expect("path"));
        assert_eq!(location_text(&bytes), None);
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
