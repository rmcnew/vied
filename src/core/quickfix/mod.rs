//! Quickfix and location lists (design §15, plan M4.1, `:help quickfix`).
//!
//! A list holds entries: a place in a file (or none), a kind, and text. The editor keeps one
//! [`ListStack`] for the quickfix list and one for each window's location list; a stack holds
//! up to [`STACK_SIZE`] lists, of which one is current (`:colder`, `:cnewer`). Navigation
//! follows Vim's `qf_get_entry()`: `:cnext` and `:cprevious` step over entries that are not
//! valid (unless no entry is), stop at the ends with E553 only when not a single step could be
//! taken, and `:cc` takes any entry, clamped to the list. The texts the quickfix window,
//! `:clist`, and the jump message show are formatted as Vim formats them.
//!
//! Error formats, which turn the output of `:grep` and `:make` into entries, are in
//! [`format`](mod@format).

pub mod format;

use std::fmt;

use contracts::*;

use crate::core::location::Location;

/// The most lists a stack holds (`:help quickfix-error-lists`); a new list beyond them drops
/// the oldest.
pub const STACK_SIZE: usize = 10;

/// Which list a command uses: the quickfix list, or the current window's location list
/// (`:help location-list`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListKind {
    /// The quickfix list (`:c` commands).
    Quickfix,
    /// The window's location list (`:l` commands).
    Location,
}

/// What kind of message an entry is (Vim's entry type).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EntryKind {
    /// No kind.
    #[default]
    None,
    /// An error.
    Error,
    /// A warning.
    Warning,
    /// Information.
    Info,
    /// A note.
    Note,
}

impl EntryKind {
    /// The kind an error format's `type` group names: by its first letter, as Vim reads `%t`
    /// (`e`, `w`, `i`, `n`), with `fatal error` an error and `help` a note. Anything else has
    /// no kind.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::quickfix::EntryKind;
    ///
    /// assert_eq!(EntryKind::from_type("warning"), EntryKind::Warning);
    /// assert_eq!(EntryKind::from_type("E"), EntryKind::Error);
    /// assert_eq!(EntryKind::from_type("fatal error"), EntryKind::Error);
    /// assert_eq!(EntryKind::from_type("remark"), EntryKind::None);
    /// ```
    #[must_use]
    pub fn from_type(text: &str) -> Self {
        let text = text.trim();
        match text.chars().next().map(|c| c.to_ascii_lowercase()) {
            Some('e') => EntryKind::Error,
            Some('w') => EntryKind::Warning,
            Some('i') => EntryKind::Info,
            Some('n' | 'h') => EntryKind::Note,
            Some('f') if text.to_ascii_lowercase().contains("error") => EntryKind::Error,
            _ => EntryKind::None,
        }
    }

    /// The word Vim shows for the kind, after a space (`qf_types()`), or nothing.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            EntryKind::None => "",
            EntryKind::Error => " error",
            EntryKind::Warning => " warning",
            EntryKind::Info => " info",
            EntryKind::Note => " note",
        }
    }
}

impl fmt::Display for EntryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label().trim_start())
    }
}

/// What an entry's columns count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColumnUnits {
    /// Bytes, as Vim's do.
    #[default]
    Bytes,
    /// UTF-16 code units, as a language server counts them in a file that was not loaded
    /// when the entry was made; turned into bytes when the cursor goes there.
    Utf16,
}

/// One entry of a quickfix or location list (`:help getqflist()`).
///
/// Lines and columns count from 1, with 0 for "none"; columns count bytes, as Vim's do,
/// unless [`Entry::units`] says otherwise. The text may come from another program; it is
/// shown only through the UI's sanitizer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Entry {
    /// The file, if the entry names one.
    pub location: Option<Location>,
    /// The line, from 1; 0 if none.
    pub line: usize,
    /// The column, from 1; 0 if none.
    pub col: usize,
    /// What [`Entry::col`] counts.
    pub units: ColumnUnits,
    /// The last line, from 1; 0 if none.
    pub end_line: usize,
    /// The last column in bytes, from 1; 0 if none.
    pub end_col: usize,
    /// What kind of message it is.
    pub kind: EntryKind,
    /// The message.
    pub text: String,
    /// The entry is a place to go to: an error format recognized it (`:help quickfix-valid`).
    /// `:cnext` and the others skip entries that are not.
    pub valid: bool,
}

impl Entry {
    /// An entry that is only text: a line of output that no error format recognized.
    #[must_use]
    pub fn text_only(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// The line and column part of the entry's line in the quickfix window and in `:clist`
    /// (Vim's `qf_range_text()`): `3`, `3-5`, `3 col 7`, `3 col 7-9`.
    #[must_use]
    pub fn range_text(&self) -> String {
        let mut out = self.line.to_string();
        if self.end_line > 0 && self.end_line != self.line {
            out.push_str(&format!("-{}", self.end_line));
        }
        if self.col > 0 {
            out.push_str(&format!(" col {}", self.col));
            if self.end_col > 0 && self.end_col != self.col {
                out.push_str(&format!("-{}", self.end_col));
            }
        }
        out
    }

    /// The entry's line in the quickfix window (Vim's `qf_buf_add_line()`):
    /// `{file}|{range}{kind}| {text}`, where `file` is the name shown for its file. The text
    /// of an entry without a file or line keeps its indent, which a compiler may use to mark
    /// a column with `^^^`.
    #[must_use]
    pub fn window_line(&self, file: &str) -> String {
        let mut out = String::with_capacity(file.len() + self.text.len() + 16);
        out.push_str(file);
        out.push('|');
        if self.line > 0 {
            out.push_str(&self.range_text());
            out.push_str(self.kind.label());
        }
        out.push_str("| ");
        let keep_indent = self.location.is_none() && self.line == 0;
        push_message(&mut out, &self.text, !keep_indent);
        out
    }

    /// The entry's line in `:clist` (Vim's `qf_list_entry()`): `{number} {file}:{range}{kind}:
    /// {text}`, with the number right-aligned in two columns.
    #[must_use]
    pub fn list_line(&self, number: usize, file: Option<&str>) -> String {
        let mut out = match file {
            Some(file) => format!("{number:2} {file}"),
            None => format!("{number:2}"),
        };
        if self.line > 0 {
            out.push(':');
            out.push_str(&self.range_text());
        }
        out.push_str(self.kind.label());
        out.push_str(": ");
        push_message(&mut out, &self.text, file.is_some() || self.line > 0);
        out
    }
}

/// Appends `text` to `out` as Vim's `qf_fmt_text()` does: each line break, with the
/// whitespace after it, becomes one space; with `skip_indent`, leading whitespace is dropped
/// first.
fn push_message(out: &mut String, text: &str, skip_indent: bool) {
    let text = if skip_indent {
        text.trim_start_matches([' ', '\t'])
    } else {
        text
    };
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\n' {
            out.push(' ');
            while chars.next_if(|c| matches!(c, ' ' | '\t' | '\n')).is_some() {}
        } else {
            out.push(c);
        }
    }
}

/// The message shown after a jump to entry `number` of `count` (Vim's `qf_jump_print()`):
/// `(2 of 5) error: text`.
///
/// # Examples
///
/// ```
/// use vied::core::quickfix::{Entry, EntryKind, jump_message};
///
/// let entry = Entry { kind: EntryKind::Warning, text: "unused\n  variable".into(), ..Entry::default() };
/// assert_eq!(jump_message(2, 5, &entry), "(2 of 5) warning: unused variable");
/// ```
#[must_use]
pub fn jump_message(number: usize, count: usize, entry: &Entry) -> String {
    let mut out = format!("({number} of {count}){}: ", entry.kind.label());
    push_message(&mut out, &entry.text, true);
    out
}

/// Why a quickfix command could not do what it was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum QuickfixError {
    /// The list is empty, or there is none.
    #[error("E42: No Errors")]
    NoErrors,
    /// There is no entry that way.
    #[error("E553: No more items")]
    NoMoreItems,
    /// There is no older list.
    #[error("E380: At bottom of quickfix stack")]
    AtBottom,
    /// There is no newer list.
    #[error("E381: At top of quickfix stack")]
    AtTop,
    /// The window has no location list.
    #[error("E776: No location list")]
    NoLocationList,
}

/// Which way `:cnext` and its relatives move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// `:cnext`: the next valid entry.
    Next,
    /// `:cprevious`: the previous valid entry.
    Previous,
    /// `:cnfile`: the first valid entry in the next file.
    NextFile,
    /// `:cpfile`: the last valid entry in the previous file.
    PreviousFile,
}

/// A quickfix or location list (`:help quickfix-error-lists`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickfixList {
    id: u64,
    title: String,
    entries: Vec<Entry>,
    /// The current entry, from 0; 0 in an empty list.
    index: usize,
}

#[invariant(
    self.index == 0 || self.index < self.entries.len(),
    "the current entry is an entry of the list"
)]
impl QuickfixList {
    /// Returns the list's id, unique in its stack, which stays the same while other lists are
    /// added (a job fills the list it made).
    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Returns the title: the command that made the list, such as `:grep foo`.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Returns the entries.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Returns the number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the list has no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the number of valid entries.
    #[must_use]
    pub fn valid_count(&self) -> usize {
        self.entries.iter().filter(|e| e.valid).count()
    }

    /// Returns the current entry's index, from 0.
    #[must_use]
    pub fn index(&self) -> usize {
        self.index
    }

    /// Returns the current entry.
    #[must_use]
    pub fn current(&self) -> Option<&Entry> {
        self.entries.get(self.index)
    }

    /// Makes entry `index` (from 0) current, clamped to the list.
    pub fn set_index(&mut self, index: usize) {
        self.index = index.min(self.entries.len().saturating_sub(1));
    }

    /// Adds entries at the end; the current entry stays.
    #[ensures(self.index == old(self.index), "the current entry stays")]
    pub fn extend(&mut self, entries: impl IntoIterator<Item = Entry>) {
        self.entries.extend(entries);
    }

    /// The index of entry `number` (from 1) for `:cc`, `:cfirst`, and `:clast`, clamped to
    /// the list as Vim's `get_nth_entry()` clamps it; 0 means the current entry.
    ///
    /// # Errors
    ///
    /// Returns [`QuickfixError::NoErrors`] if the list is empty.
    #[ensures(
        ret.as_ref().map_or(true, |&i| i < self.entries.len()),
        "the entry is in the list"
    )]
    pub fn nth(&self, number: usize) -> Result<usize, QuickfixError> {
        if self.entries.is_empty() {
            return Err(QuickfixError::NoErrors);
        }
        Ok(match number {
            0 => self.index,
            n => (n - 1).min(self.entries.len() - 1),
        })
    }

    /// The index `count` steps from the current entry, the way `step` says, for `:cnext` and
    /// its relatives (Vim's `get_nth_valid_entry()`). Entries that are not valid are skipped
    /// unless no entry is valid. Past the end, it stops at the last entry reached.
    ///
    /// # Errors
    ///
    /// Returns [`QuickfixError::NoErrors`] if the list is empty, and
    /// [`QuickfixError::NoMoreItems`] if not one step could be taken.
    #[ensures(
        ret.as_ref().map_or(true, |&i| i < self.entries.len()),
        "the entry is in the list"
    )]
    pub fn step(&self, step: Step, count: usize) -> Result<usize, QuickfixError> {
        if self.entries.is_empty() {
            return Err(QuickfixError::NoErrors);
        }
        let any_valid = self.entries.iter().any(|e| e.valid);
        let usable = |i: usize| !any_valid || self.entries.get(i).is_some_and(|e| e.valid);
        let mut index = self.index;
        for taken in 0..count.max(1) {
            let start = self.entries.get(index).and_then(|e| e.location.as_ref());
            let next = match step {
                Step::Next | Step::NextFile => (index + 1..self.entries.len()).find(|&i| {
                    usable(i)
                        && (step == Step::Next
                            || self.entries.get(i).and_then(|e| e.location.as_ref()) != start)
                }),
                Step::Previous | Step::PreviousFile => (0..index).rev().find(|&i| {
                    usable(i)
                        && (step == Step::Previous
                            || self.entries.get(i).and_then(|e| e.location.as_ref()) != start)
                }),
            };
            match next {
                Some(i) => index = i,
                None if taken == 0 => return Err(QuickfixError::NoMoreItems),
                None => break,
            }
        }
        Ok(index)
    }
}

/// A stack of lists, of which one is current (`:help quickfix-error-lists`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListStack {
    lists: Vec<QuickfixList>,
    current: usize,
    next_id: u64,
}

#[invariant(self.lists.len() <= STACK_SIZE, "a stack holds at most STACK_SIZE lists")]
#[invariant(
    self.current == 0 || self.current < self.lists.len(),
    "the current list is in the stack"
)]
impl ListStack {
    /// Adds a list after the current one and makes it current, as Vim does for a new list:
    /// the lists that were newer than the current one are dropped, and past
    /// [`STACK_SIZE`] lists the oldest is. Returns the new list's id.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::quickfix::{Entry, ListStack, STACK_SIZE};
    ///
    /// let mut stack = ListStack::default();
    /// for n in 0..12 {
    ///     stack.push(format!(":grep {n}"), vec![Entry::text_only("x")]);
    /// }
    /// assert_eq!(stack.len(), STACK_SIZE);
    /// assert_eq!(stack.current().map(|l| l.title()), Some(":grep 11"));
    /// ```
    #[ensures(
        self.current().map(QuickfixList::id) == Some(ret),
        "the new list is the current list"
    )]
    pub fn push(&mut self, title: impl Into<String>, entries: Vec<Entry>) -> u64 {
        if !self.lists.is_empty() {
            self.lists.truncate(self.current + 1);
        }
        if self.lists.len() >= STACK_SIZE {
            self.lists.remove(0);
        }
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        self.lists.push(QuickfixList {
            id,
            title: title.into(),
            entries,
            index: 0,
        });
        self.current = self.lists.len() - 1;
        id
    }

    /// Returns the number of lists.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lists.len()
    }

    /// Returns `true` if the stack holds no list.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lists.is_empty()
    }

    /// Returns the current list's position, from 1.
    #[must_use]
    pub fn position(&self) -> usize {
        self.current + 1
    }

    /// Returns the current list.
    #[must_use]
    pub fn current(&self) -> Option<&QuickfixList> {
        self.lists.get(self.current)
    }

    /// Returns the list with id `id`, if it is still in the stack.
    #[must_use]
    pub fn by_id(&self, id: u64) -> Option<&QuickfixList> {
        self.lists.iter().find(|l| l.id == id)
    }

    /// Makes the list with id `id` current, if it is still in the stack.
    pub fn select(&mut self, id: u64) -> bool {
        match self.lists.iter().position(|l| l.id == id) {
            Some(index) => {
                self.current = index;
                true
            }
            None => false,
        }
    }

    /// `:colder` (`older`) and `:cnewer`: moves `count` lists back or forward, as far as
    /// there are lists (Vim's `qf_age()`).
    ///
    /// # Errors
    ///
    /// Returns [`QuickfixError::AtBottom`] or [`QuickfixError::AtTop`] if it could not move `count`
    /// lists; it moved as far as it could.
    pub fn age(&mut self, older: bool, count: usize) -> Result<(), QuickfixError> {
        for _ in 0..count.max(1) {
            if older {
                if self.current == 0 {
                    return Err(QuickfixError::AtBottom);
                }
                self.current -= 1;
            } else {
                if self.current + 1 >= self.lists.len() {
                    return Err(QuickfixError::AtTop);
                }
                self.current += 1;
            }
        }
        Ok(())
    }

    /// The message `:colder` and `:cnewer` show (Vim's `qf_msg()`): the list's position, its
    /// number of entries, and its title after padding to 34 columns.
    #[must_use]
    pub fn message(&self) -> String {
        let count = self.current().map_or(0, QuickfixList::len);
        let title = self.current().map_or("", QuickfixList::title);
        let head = format!(
            "error list {} of {}; {count} errors ",
            self.position(),
            self.lists.len()
        );
        format!("{head:<34}{title}")
    }
}

/// The accessors that lend out a list for changing. They are outside the impl block that
/// carries the stack's invariants, whose check after the call would conflict with the loan;
/// the lists they lend keep their own invariant.
impl ListStack {
    /// Returns the current list for changing.
    pub fn current_mut(&mut self) -> Option<&mut QuickfixList> {
        self.lists.get_mut(self.current)
    }

    /// Returns the list with id `id` for changing.
    pub fn by_id_mut(&mut self, id: u64) -> Option<&mut QuickfixList> {
        self.lists.iter_mut().find(|l| l.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::location::EnvPath;

    fn file(name: &str) -> Option<Location> {
        Some(Location::local(EnvPath::new(name).expect("a path")))
    }

    fn entry(name: &str, line: usize, valid: bool) -> Entry {
        Entry {
            location: valid.then(|| file(name)).flatten(),
            line,
            text: format!("{name}:{line}"),
            valid,
            ..Entry::default()
        }
    }

    fn list(entries: Vec<Entry>) -> QuickfixList {
        let mut stack = ListStack::default();
        stack.push(":test", entries);
        stack.current().cloned().expect("a list")
    }

    #[test]
    fn next_and_previous_skip_entries_that_are_not_valid() {
        // Vim (`:help :cnext`): the fixture of tests/editing/quickfix.toml.
        let mut l = list(vec![
            entry("/a", 2, true),
            entry("/a", 4, true),
            entry("", 0, false),
            entry("/a", 5, true),
        ]);
        assert_eq!(l.step(Step::Next, 1), Ok(1));
        l.set_index(1);
        assert_eq!(l.step(Step::Next, 1), Ok(3));
        l.set_index(3);
        assert_eq!(l.step(Step::Next, 1), Err(QuickfixError::NoMoreItems));
        assert_eq!(l.step(Step::Previous, 1), Ok(1));
        // A count past the end stops at the last entry reached.
        l.set_index(0);
        assert_eq!(l.step(Step::Next, 5), Ok(3));
        assert_eq!(l.step(Step::Previous, 1), Err(QuickfixError::NoMoreItems));
    }

    #[test]
    fn a_list_without_valid_entries_steps_through_all_of_them() {
        let mut l = list(vec![Entry::text_only("a"), Entry::text_only("b")]);
        assert_eq!(l.step(Step::Next, 1), Ok(1));
        l.set_index(1);
        assert_eq!(l.step(Step::Previous, 1), Ok(0));
    }

    #[test]
    fn file_steps_go_to_the_first_entry_of_the_next_file_and_the_last_of_the_previous() {
        let mut l = list(vec![
            entry("/a", 1, true),
            entry("/a", 2, true),
            entry("/b", 1, true),
            entry("/b", 2, true),
            entry("/c", 1, true),
        ]);
        assert_eq!(l.step(Step::NextFile, 1), Ok(2));
        assert_eq!(l.step(Step::NextFile, 2), Ok(4));
        l.set_index(4);
        assert_eq!(l.step(Step::PreviousFile, 1), Ok(3));
        assert_eq!(l.step(Step::NextFile, 1), Err(QuickfixError::NoMoreItems));
    }

    #[test]
    fn nth_clamps_to_the_list_and_zero_means_the_current_entry() {
        let mut l = list(vec![entry("/a", 1, true), entry("/a", 2, true)]);
        assert_eq!(l.nth(100), Ok(1));
        assert_eq!(l.nth(1), Ok(0));
        l.set_index(1);
        assert_eq!(l.nth(0), Ok(1));
        assert_eq!(list(Vec::new()).nth(1), Err(QuickfixError::NoErrors));
        assert_eq!(
            list(Vec::new()).step(Step::Next, 1),
            Err(QuickfixError::NoErrors)
        );
    }

    #[test]
    fn a_new_list_drops_the_newer_lists_and_the_oldest_beyond_ten() {
        let mut stack = ListStack::default();
        let first = stack.push(":one", Vec::new());
        stack.push(":two", Vec::new());
        stack.push(":three", Vec::new());
        assert_eq!(stack.age(true, 2), Ok(()));
        assert_eq!(stack.current().map(QuickfixList::id), Some(first));
        stack.push(":four", Vec::new());
        assert_eq!(stack.len(), 2);
        assert_eq!(stack.age(false, 1), Err(QuickfixError::AtTop));
        assert_eq!(stack.age(true, 3), Err(QuickfixError::AtBottom));
        assert_eq!(stack.position(), 1);
        for n in 0..20 {
            stack.push(format!(":{n}"), Vec::new());
        }
        assert_eq!(stack.len(), STACK_SIZE);
        assert!(stack.by_id(first).is_none());
    }

    #[test]
    fn the_stack_message_pads_the_head_to_34_columns_as_vim_does() {
        let mut stack = ListStack::default();
        stack.push(":setqflist()", vec![Entry::text_only("x"); 4]);
        assert_eq!(
            stack.message(),
            "error list 1 of 1; 4 errors       :setqflist()"
        );
    }

    #[test]
    fn window_and_list_lines_are_formatted_as_in_vim() {
        // Lines that Vim 9.1 shows for the same entries.
        let range = Entry {
            location: file("/t.txt"),
            line: 2,
            col: 3,
            end_line: 3,
            end_col: 5,
            text: "two\n  more".into(),
            valid: true,
            ..Entry::default()
        };
        assert_eq!(range.window_line("t.txt"), "t.txt|2-3 col 3-5| two more");
        let error = Entry {
            location: file("/t.txt"),
            line: 4,
            col: 1,
            kind: EntryKind::Error,
            text: "four".into(),
            valid: true,
            ..Entry::default()
        };
        assert_eq!(error.window_line("t.txt"), "t.txt|4 col 1 error| four");
        assert_eq!(
            Entry::text_only("  invalid").window_line(""),
            "||   invalid"
        );
        let beyond = Entry {
            location: file("/t.txt"),
            line: 9,
            col: 30,
            text: "beyond".into(),
            valid: true,
            ..Entry::default()
        };
        assert_eq!(
            beyond.list_line(1, Some("t.txt")),
            " 1 t.txt:9 col 30: beyond"
        );
        let note = Entry {
            location: file("/t.txt"),
            kind: EntryKind::Note,
            text: "noline".into(),
            ..Entry::default()
        };
        assert_eq!(note.list_line(3, Some("t.txt")), " 3 t.txt note: noline");
        assert_eq!(Entry::text_only("x").list_line(12, None), "12: x");
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "the current entry is an entry of the list")]
    fn a_current_entry_outside_the_list_is_caught() {
        let list = QuickfixList {
            id: 1,
            title: String::new(),
            entries: vec![Entry::text_only("x")],
            index: 3,
        };
        let _ = list.len();
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "the current list is in the stack")]
    fn a_current_list_outside_the_stack_is_caught() {
        let stack = ListStack {
            lists: Vec::new(),
            current: 2,
            next_id: 0,
        };
        let _ = stack.len();
    }

    #[test]
    fn kinds_come_from_the_first_letter_of_the_type() {
        assert_eq!(EntryKind::from_type("error"), EntryKind::Error);
        assert_eq!(EntryKind::from_type("Warning"), EntryKind::Warning);
        assert_eq!(EntryKind::from_type("info"), EntryKind::Info);
        assert_eq!(EntryKind::from_type("note"), EntryKind::Note);
        assert_eq!(EntryKind::from_type("help"), EntryKind::Note);
        assert_eq!(EntryKind::from_type(""), EntryKind::None);
        assert_eq!(EntryKind::Warning.to_string(), "warning");
    }
}
