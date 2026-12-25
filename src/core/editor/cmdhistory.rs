//! The command-line histories (`:help cmdline-history`) and `:history` (`:help :history`).
//!
//! As in Vim, there is one history for `:` commands and one for search patterns, which `/`
//! and `?` share; a search entry remembers the separator it was typed with, and recalling it
//! into the other prompt swaps the separators (Vim's `cmdline_browse_history()`).

use std::collections::VecDeque;
use std::time::Duration;

use crate::core::ex::ExError;
use crate::core::options::OptionId;
use crate::core::state::{SavedHistoryEntry, SavedState, merge_history, merge_recent};

use super::Editor;

/// Which history a line belongs to (`:help hist-names`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HistoryKind {
    /// `:` commands.
    Command,
    /// Search patterns, from `/`, `?`, `:s`, `:g`, `*`, and `#`.
    Search,
}

/// One remembered line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HistoryEntry {
    pub(super) text: String,
    /// The separator a search pattern was typed with (`/` or `?`); `None` for patterns from
    /// commands and for `:` commands.
    pub(super) separator: Option<char>,
    /// The entry's number, shown by `:history`.
    pub(super) number: u64,
    /// When the entry was added or last used, in seconds since the Unix epoch.
    pub(super) time: u64,
    /// The line was typed while a skip-listed file was being edited.
    pub(super) sensitive: bool,
}

/// One history, oldest entry first.
#[derive(Debug, Clone, Default)]
pub(super) struct History {
    entries: VecDeque<HistoryEntry>,
    /// The number the newest entry got.
    last_number: u64,
}

impl History {
    /// Adds a line as the newest entry; the same line already there moves to the newest
    /// place (Vim's `in_history()`). At most `limit` entries are kept.
    ///
    /// A line typed while a skip-listed file was edited stays `sensitive` when it is used
    /// again elsewhere: it is never saved (G26).
    pub(super) fn add(
        &mut self,
        text: &str,
        separator: Option<char>,
        time: u64,
        sensitive: bool,
        limit: usize,
    ) {
        if text.is_empty() || limit == 0 {
            self.trim(limit);
            return;
        }
        self.last_number = self.last_number.saturating_add(1);
        // The newest entry again, as `:g` with `:s` gives it on every line: no scan.
        if let Some(newest) = self
            .entries
            .back_mut()
            .filter(|e| e.text == text && e.separator == separator)
        {
            newest.number = self.last_number;
            newest.time = time;
            newest.sensitive |= sensitive;
            self.trim(limit);
            return;
        }
        let old = self
            .entries
            .iter()
            .position(|e| e.text == text && e.separator == separator);
        let was_sensitive = old
            .and_then(|i| self.entries.remove(i))
            .is_some_and(|e| e.sensitive);
        self.entries.push_back(HistoryEntry {
            text: text.to_string(),
            separator,
            number: self.last_number,
            time,
            sensitive: sensitive || was_sensitive,
        });
        self.trim(limit);
    }

    /// Adds the entries of an earlier session, merged by time with this session's (see
    /// [`merge_history`]), and numbers them again from 1.
    pub(super) fn absorb(&mut self, saved: &[SavedHistoryEntry], limit: usize) {
        let mine: Vec<SavedHistoryEntry> = self.entries.iter().map(saved_entry).collect();
        let merged = merge_history(saved, &mine, limit);
        // Lines of this session keep whether they are sensitive.
        let sensitive: std::collections::HashSet<(&str, Option<char>)> = self
            .entries
            .iter()
            .filter(|e| e.sensitive)
            .map(|e| (e.text.as_str(), e.separator))
            .collect();
        let entries: VecDeque<HistoryEntry> = merged
            .into_iter()
            .zip(1u64..)
            .map(|(e, number)| HistoryEntry {
                sensitive: sensitive.contains(&(e.text.as_str(), e.separator)),
                text: e.text,
                separator: e.separator,
                number,
                time: e.time,
            })
            .collect();
        self.last_number = entries.back().map_or(0, |e| e.number);
        self.entries = entries;
    }

    /// The entries to keep between sessions: all but those typed while a skip-listed file
    /// was edited (G26).
    pub(super) fn saved(&self) -> Vec<SavedHistoryEntry> {
        self.entries
            .iter()
            .filter(|e| !e.sensitive)
            .map(saved_entry)
            .collect()
    }

    /// Drops the oldest entries beyond `limit`.
    pub(super) fn trim(&mut self, limit: usize) {
        while self.entries.len() > limit {
            self.entries.pop_front();
        }
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn get(&self, index: usize) -> Option<&HistoryEntry> {
        self.entries.get(index)
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = &HistoryEntry> {
        self.entries.iter()
    }

    /// Where `<Up>` (`older`) or `<Down>` goes from entry `at` (`None`: the line being
    /// typed), skipping entries that do not start with `prefix` when one is given. Returns
    /// `None` if nothing changes: there is no older entry, or the line being typed is shown
    /// and `<Down>` is pressed. `<Down>` from the newest matching entry returns to the line
    /// being typed (`Some(None)`).
    pub(super) fn step(
        &self,
        at: Option<usize>,
        older: bool,
        prefix: Option<&str>,
    ) -> Option<Option<usize>> {
        let fits = |i: &usize| {
            prefix.is_none_or(|p| self.entries.get(*i).is_some_and(|e| e.text.starts_with(p)))
        };
        if older {
            let from = at.unwrap_or(self.entries.len()).min(self.entries.len());
            (0..from).rev().find(fits).map(Some)
        } else {
            let from = at?;
            Some((from + 1..self.entries.len()).find(fits))
        }
    }
}

fn saved_entry(entry: &HistoryEntry) -> SavedHistoryEntry {
    SavedHistoryEntry {
        text: entry.text.clone(),
        separator: entry.separator,
        time: entry.time,
    }
}

/// The histories.
#[derive(Debug, Clone, Default)]
pub(super) struct Histories {
    pub(super) command: History,
    pub(super) search: History,
}

impl Histories {
    pub(super) fn get(&self, kind: HistoryKind) -> &History {
        match kind {
            HistoryKind::Command => &self.command,
            HistoryKind::Search => &self.search,
        }
    }

    fn get_mut(&mut self, kind: HistoryKind) -> &mut History {
        match kind {
            HistoryKind::Command => &mut self.command,
            HistoryKind::Search => &mut self.search,
        }
    }
}

/// The names `:history` takes, in Vim's order (`:help hist-names`); vied keeps no history
/// of expressions, input lines, or debug commands, so those are always empty.
const HISTORY_NAMES: [&str; 5] = ["cmd", "search", "expr", "input", "debug"];

/// The history `name` stands for in `:history`: a full name, an abbreviation of one, or one
/// of the characters `: / ? = @ >` (Vim's `get_histtype()`). Returns its index in
/// [`HISTORY_NAMES`].
fn history_type(name: &str) -> Option<usize> {
    match name {
        "" | ":" => return Some(0),
        "/" | "?" => return Some(1),
        "=" => return Some(2),
        "@" => return Some(3),
        ">" => return Some(4),
        _ => {}
    }
    let lower = name.to_ascii_lowercase();
    HISTORY_NAMES.iter().position(|n| n.starts_with(&lower))
}

/// Swaps the separator of a search pattern recalled into the other prompt: the old
/// separator, where it is not escaped, becomes the new one, and the new one is escaped where
/// it is not already (Vim's `cmdline_browse_history()`). Unlike Vim, a separator after an
/// escaped backslash (`\\?`) counts as not escaped.
pub(super) fn convert_separator(text: &str, old: Option<char>, new: char) -> String {
    if old == Some(new) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 2);
    let mut escaped = false;
    for c in text.chars() {
        if Some(c) == old && !escaped {
            out.push(new);
        } else {
            if c == new && !escaped {
                out.push('\\');
            }
            out.push(c);
        }
        escaped = c == '\\' && !escaped;
    }
    out
}

/// Parses `{first}[, [{last}]]` as Vim's `get_list_range()` does: returns the numbers
/// given and the text after them.
fn list_range(text: &str) -> Option<(Option<i64>, Option<i64>, &str)> {
    fn number(text: &str) -> Option<(i64, &str)> {
        let digits = text
            .strip_prefix('-')
            .unwrap_or(text)
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        let len = digits + usize::from(text.starts_with('-'));
        if digits == 0 {
            return None;
        }
        let value = text.get(..len)?.parse::<i64>().ok()?;
        Some((value, text.get(len..).unwrap_or("")))
    }
    let mut rest = text.trim_start();
    let mut first = None;
    if let Some((n, after)) = number(rest) {
        first = Some(n);
        rest = after;
    }
    rest = rest.trim_start();
    let mut last = first;
    if let Some(after) = rest.strip_prefix(',') {
        rest = after.trim_start();
        match number(rest) {
            Some((n, after)) => {
                last = Some(n);
                rest = after.trim_start();
            }
            None if first.is_none() => return None,
            None => last = None,
        }
    }
    Some((first, last, rest))
}

impl Editor {
    /// Returns the most entries each history keeps ('history'), which also bounds what is
    /// saved between sessions.
    #[must_use]
    pub fn history_limit(&self) -> usize {
        usize::try_from(
            self.options
                .number(OptionId::History, self.option_context())
                .max(0),
        )
        .unwrap_or(usize::MAX)
    }

    /// Seconds since the Unix epoch, for history entries.
    pub(super) fn wall_time(&self) -> u64 {
        self.start_time.saturating_add(self.clock.now().as_secs())
    }

    /// The time undo states are stamped with: the wall-clock time since the Unix epoch, as
    /// the editor's clock measures it from its start, so that the states of an undo file
    /// written by an earlier session compare with this session's (plan M9.1).
    pub(super) fn undo_clock(&self) -> Duration {
        Duration::from_secs(self.start_time).saturating_add(self.clock.now())
    }

    /// Returns what is kept between sessions (design §18): the histories, without the lines
    /// typed while a skip-listed file was edited (G26), the files opened recently, the trust
    /// decisions, and the registers, marks, and lists (plan M9.2). [`Editor::exit_state`] adds
    /// where the cursor is at exit.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    /// use vied::core::clock::ManualClock;
    /// use vied::core::editor::{Editor, EditorConfig};
    /// use vied::core::event::{Event, TerminalEvent};
    /// use vied::core::keymap::{Key, KeyInput};
    ///
    /// let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
    /// for c in ":set ts=4".chars() {
    ///     editor.handle(Event::Terminal(TerminalEvent::Key(KeyInput::char(c))));
    /// }
    /// editor.handle(Event::Terminal(TerminalEvent::Key(KeyInput::key(Key::Enter))));
    /// let state = editor.saved_state();
    /// assert_eq!(state.command_history.len(), 1);
    /// assert_eq!(state.command_history[0].text, "set ts=4");
    /// assert!(state.command_history.len() <= editor.history_limit());
    /// ```
    #[must_use]
    pub fn saved_state(&self) -> SavedState {
        let mut state = SavedState {
            command_history: self.histories.command.saved(),
            search_history: self.histories.search.saved(),
            recent_files: self.recent_files.clone(),
            trust: self.trust_records(),
            ..SavedState::default()
        };
        self.add_persisted(&mut state);
        state
    }

    /// The state of earlier sessions was read: it is merged into the histories, and a notice
    /// about the file is shown.
    pub(super) fn state_loaded(&mut self, state: &SavedState, notice: Option<String>) {
        let limit = self.history_limit();
        self.histories.command.absorb(&state.command_history, limit);
        self.histories.search.absorb(&state.search_history, limit);
        // This session's files are newer than those of earlier ones.
        self.recent_files = merge_recent(&state.recent_files, &self.recent_files);
        // The entry being browsed may have moved.
        self.cmdline.stop_browsing();
        self.restore_persisted(state);
        if let Some(notice) = notice {
            self.set_message(super::MessageKind::Error, notice);
        }
    }

    /// Adds a line to a history.
    pub(super) fn add_history(&mut self, kind: HistoryKind, text: &str, separator: Option<char>) {
        let limit = self.history_limit();
        let time = self.wall_time();
        let sensitive = self.in_skip_listed_buffer();
        self.histories
            .get_mut(kind)
            .add(text, separator, time, sensitive, limit);
    }

    /// Keeps each history within 'history', after the option changed.
    pub(super) fn trim_histories(&mut self) {
        let limit = self.history_limit();
        self.histories.command.trim(limit);
        self.histories.search.trim(limit);
    }

    /// `:his[tory] [{name}] [{first}][, [{last}]]` (`:help :history`): lists a history, or
    /// all of them; negative numbers count back from the newest entry, and `>` marks it.
    pub(super) fn ex_history(&mut self, args: &str) {
        let args = args.trim();
        let (types, rest) =
            if args.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == ',') {
                (0..=0, args)
            } else {
                let end = args
                    .find(|c: char| !(c.is_ascii_alphabetic() || ":=@>/?".contains(c)))
                    .unwrap_or(args.len());
                let (name, rest) = args.split_at(end);
                match history_type(name) {
                    Some(t) => (t..=t, rest),
                    None if !name.is_empty() && "all".starts_with(&name.to_ascii_lowercase()) => {
                        (0..=HISTORY_NAMES.len() - 1, rest)
                    }
                    None => {
                        self.ex_error(&ExError::TrailingCharacters {
                            args: args.to_string(),
                        });
                        return;
                    }
                }
            };
        let Some((first, last, trailing)) = list_range(rest) else {
            self.ex_error(&ExError::InvalidArgumentValue {
                arg: rest.trim().to_string(),
            });
            return;
        };
        if !trailing.is_empty() {
            self.ex_error(&ExError::TrailingCharacters {
                args: trailing.to_string(),
            });
            return;
        }
        let (first, last) = (first.unwrap_or(1), last.unwrap_or(-1));
        self.trim_histories();
        let width = usize::from(self.screen_width);
        let mut lines = Vec::new();
        for t in types {
            let name = HISTORY_NAMES.get(t).copied().unwrap_or("cmd");
            lines.push(format!("      #  {name} history"));
            let history = match t {
                0 => self.histories.get(HistoryKind::Command),
                1 => self.histories.get(HistoryKind::Search),
                _ => continue,
            };
            // A negative number is an entry counted back from the newest; one beyond the
            // oldest stands for 0, as an empty slot does in Vim.
            let number = |n: i64| -> u64 {
                if n >= 0 {
                    return n.unsigned_abs();
                }
                let back = usize::try_from(n.unsigned_abs()).unwrap_or(usize::MAX);
                history
                    .len()
                    .checked_sub(back)
                    .and_then(|i| history.get(i))
                    .map_or(0, |e| e.number)
            };
            let (low, high) = (number(first), number(last));
            if low > high {
                continue;
            }
            let newest = history.len().checked_sub(1);
            for (i, entry) in history.entries().enumerate() {
                if entry.number < low || entry.number > high {
                    continue;
                }
                let mark = if Some(i) == newest { '>' } else { ' ' };
                let text = shorten_middle(&entry.text, width.saturating_sub(10));
                lines.push(format!("{mark}{:>6}  {text}", entry.number));
            }
        }
        self.show_output(lines);
    }
}

/// Cuts the middle out of a line too long for `room` columns, as Vim's `trunc_string()`
/// does, leaving `...` in its place.
fn shorten_middle(text: &str, room: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= room || room < 4 {
        return text.to_string();
    }
    let half = (room - 3) / 2;
    let head: String = chars.iter().take(room - 3 - half).collect();
    let tail: String = chars.iter().skip(chars.len() - half).collect();
    format!("{head}...{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::editor::tests::{editor_with, keys, message_text, printed};

    fn history(lines: &[&str]) -> History {
        let mut history = History::default();
        for line in lines {
            history.add(line, None, 0, false, 100);
        }
        history
    }

    #[test]
    fn adding_a_line_again_moves_it_to_the_newest_place_with_a_new_number() {
        let mut h = history(&["a", "b", "c"]);
        h.add("a", None, 0, false, 100);
        let texts: Vec<_> = h.entries().map(|e| (e.text.as_str(), e.number)).collect();
        assert_eq!(texts, [("b", 2), ("c", 3), ("a", 4)]);
        // A search pattern typed with another separator is another entry.
        h.add("a", Some('/'), 0, false, 100);
        assert_eq!(h.len(), 4);
    }

    #[test]
    fn the_oldest_entries_go_beyond_the_limit() {
        let mut h = history(&["a", "b", "c"]);
        h.add("d", None, 0, false, 2);
        let texts: Vec<_> = h.entries().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["c", "d"]);
        h.add("e", None, 0, false, 0);
        assert_eq!(h.len(), 0);
    }

    #[test]
    fn stepping_skips_entries_without_the_prefix() {
        let h = history(&["set ts=4", "e x", "set sw=2", "w"]);
        assert_eq!(h.step(None, true, Some("se")), Some(Some(2)));
        assert_eq!(h.step(Some(2), true, Some("se")), Some(Some(0)));
        assert_eq!(h.step(Some(0), true, Some("se")), None);
        assert_eq!(h.step(Some(0), false, Some("se")), Some(Some(2)));
        assert_eq!(h.step(Some(2), false, Some("se")), Some(None));
        assert_eq!(h.step(None, false, Some("se")), None);
        assert_eq!(h.step(Some(2), true, None), Some(Some(1)));
    }

    #[test]
    fn separators_are_swapped_for_the_other_prompt() {
        assert_eq!(convert_separator("a/b?e", Some('?'), '/'), r"a\/b/e");
        assert_eq!(convert_separator(r"a\?b", Some('?'), '/'), r"a\?b");
        assert_eq!(convert_separator(r"a\/b", None, '/'), r"a\/b");
        assert_eq!(convert_separator("a/b", None, '?'), "a/b");
        assert_eq!(convert_separator("a/b", Some('/'), '/'), "a/b");
        // Finding M-4: after an escaped backslash, a separator is not escaped. Vim 9.1 looks
        // only at the character before, and makes `?a\\?b`, a search for `a\\`.
        assert_eq!(convert_separator(r"a\\?b", Some('/'), '?'), r"a\\\?b");
        assert_eq!(convert_separator(r"a\\/b", Some('?'), '/'), r"a\\\/b");
        assert_eq!(convert_separator(r"a\\\?b", Some('?'), '/'), r"a\\\?b");
        assert_eq!(convert_separator(r"a\\?b", Some('?'), '/'), r"a\\/b");
    }

    #[test]
    fn history_names_and_ranges_parse_as_in_vim() {
        assert_eq!(history_type(""), Some(0));
        assert_eq!(history_type("s"), Some(1));
        assert_eq!(history_type("?"), Some(1));
        assert_eq!(history_type("CMD"), Some(0));
        assert_eq!(history_type("x"), None);
        assert_eq!(list_range(""), Some((None, None, "")));
        assert_eq!(list_range("3"), Some((Some(3), Some(3), "")));
        assert_eq!(list_range(" -2 ,"), Some((Some(-2), None, "")));
        assert_eq!(list_range(",5"), Some((None, Some(5), "")));
        assert_eq!(list_range(",x"), None);
        assert_eq!(list_range("1 x"), Some((Some(1), Some(1), "x")));
    }

    #[test]
    fn long_lines_lose_their_middle() {
        assert_eq!(shorten_middle("abcdefghij", 7), "ab...ij");
        assert_eq!(shorten_middle("abc", 7), "abc");
    }

    #[test]
    fn history_lists_entries_as_vim_does() {
        let (mut ed, _) = editor_with("x\nfoo", 80, 24);
        let _ = keys(&mut ed, ":set ts=4<CR>:set sw=2<CR>/foo<CR>:set ts=4<CR>");
        // `:history` is in the history when it runs, as the newest entry.
        assert_eq!(
            printed(&mut ed, "history"),
            [
                "      #  cmd history",
                "      2  set sw=2",
                "      3  set ts=4",
                ">     4  history",
            ]
        );
        assert_eq!(
            printed(&mut ed, "his all -2"),
            [
                "      #  cmd history",
                "      4  history",
                "      #  search history",
                "      #  expr history",
                "      #  input history",
                "      #  debug history",
            ]
        );
        assert_eq!(
            printed(&mut ed, "his / 1,"),
            ["      #  search history", ">     1  foo"]
        );
        assert_eq!(
            printed(&mut ed, "his ,2"),
            ["      #  cmd history", "      2  set sw=2"]
        );
        assert_eq!(printed(&mut ed, "his x"), ["E488: Trailing characters: x"]);
        assert_eq!(
            printed(&mut ed, "his 1 2"),
            ["E488: Trailing characters: 2"]
        );
    }

    #[test]
    fn patterns_of_commands_and_star_go_into_the_search_history() {
        let (mut ed, _) = editor_with("foo bar\nbaz", 80, 24);
        let _ = keys(&mut ed, ":s/o/0/<CR>:g/a/<CR>:/baz/<CR>gg*:s//x/<CR>");
        let texts: Vec<_> = ed
            .histories
            .search
            .entries()
            .map(|e| (e.text.as_str(), e.separator))
            .collect();
        assert_eq!(
            texts,
            [("o", None), ("a", None), ("baz", None), (r"\bf0o\b", None)]
        );
    }

    #[test]
    fn the_history_keeps_at_most_history_entries() {
        let (mut ed, _) = editor_with("x", 80, 24);
        let _ = keys(&mut ed, ":set hi=2<CR>:a1<Esc>:a2<Esc>:a3<Esc>");
        let texts: Vec<_> = ed
            .histories
            .command
            .entries()
            .map(|e| e.text.clone())
            .collect();
        assert_eq!(texts, ["a2", "a3"]);
    }

    fn saved(text: &str, separator: Option<char>, time: u64) -> SavedHistoryEntry {
        SavedHistoryEntry {
            text: text.to_string(),
            separator,
            time,
        }
    }

    #[test]
    fn lines_typed_in_a_skip_listed_file_are_not_saved() {
        // G26: what is typed while a skip-listed file is edited stays in this session.
        let mut h = History::default();
        h.add("w", None, 1, false, 100);
        h.add("s/secret/x/", None, 2, true, 100);
        h.add("q", None, 3, false, 100);
        assert_eq!(h.saved(), [saved("w", None, 1), saved("q", None, 3)]);
    }

    #[test]
    fn a_sensitive_line_used_again_outside_the_skip_listed_file_stays_unsaved() {
        // Finding H-5: using the line again in another buffer made it saveable.
        let mut h = History::default();
        h.add("s/secret/x/", None, 1, true, 100);
        // The newest entry again.
        h.add("s/secret/x/", None, 2, false, 100);
        assert!(h.saved().is_empty());
        // An older entry again.
        h.add("w", None, 3, false, 100);
        h.add("s/secret/x/", None, 4, false, 100);
        assert_eq!(h.saved(), [saved("w", None, 3)]);
        assert_eq!(h.entries().last().map(|e| e.sensitive), Some(true));
    }

    #[test]
    fn saved_entries_are_merged_by_time_and_numbered_again() {
        let mut h = History::default();
        h.add("b", None, 20, false, 100);
        h.add("secret", None, 30, true, 100);
        h.absorb(
            &[
                saved("a", None, 10),
                saved("secret", None, 5),
                saved("c", None, 40),
            ],
            100,
        );
        let entries: Vec<_> = h
            .entries()
            .map(|e| (e.text.as_str(), e.number, e.time, e.sensitive))
            .collect();
        // The line used again in this session keeps its newer time and stays sensitive.
        assert_eq!(
            entries,
            [
                ("a", 1, 10, false),
                ("b", 2, 20, false),
                ("secret", 3, 30, true),
                ("c", 4, 40, false),
            ]
        );
        // The next line gets the next number.
        h.add("d", None, 50, false, 100);
        assert_eq!(h.entries().last().map(|e| e.number), Some(5));
        // The limit keeps the newest entries.
        h.absorb(&[], 2);
        let texts: Vec<_> = h.entries().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["c", "d"]);
    }

    #[test]
    fn the_saved_state_holds_both_histories_without_sensitive_lines() {
        let (mut ed, _) = editor_with("foo", 80, 24);
        let _ = keys(&mut ed, ":set ts=4<CR>?foo<CR>");
        let state = ed.saved_state();
        let commands: Vec<_> = state
            .command_history
            .iter()
            .map(|e| e.text.as_str())
            .collect();
        assert_eq!(commands, ["set ts=4"]);
        let searches: Vec<_> = state
            .search_history
            .iter()
            .map(|e| (e.text.as_str(), e.separator))
            .collect();
        assert_eq!(searches, [("foo", Some('?'))]);
    }

    #[test]
    fn loaded_state_joins_the_histories_and_shows_its_notice() {
        let (mut ed, _) = editor_with("foo", 80, 24);
        let _ = keys(&mut ed, ":set ts=4<CR>");
        let state = SavedState {
            command_history: vec![saved("set sw=2", None, 0)],
            search_history: vec![saved("bar", Some('/'), 0)],
            ..SavedState::default()
        };
        let _ = ed.handle(crate::core::event::Event::Service(
            crate::core::event::ServiceMessage::StateLoaded {
                state: Box::new(state),
                notice: Some("vied: state.json: unreadable".to_string()),
            },
        ));
        assert_eq!(message_text(&ed), "vied: state.json: unreadable");
        assert_eq!(
            printed(&mut ed, "history"),
            [
                "      #  cmd history",
                "      1  set sw=2",
                "      2  set ts=4",
                ">     3  history",
            ]
        );
        // `<Up>` on an empty line recalls the newest entry, `:history`.
        let _ = keys(&mut ed, "/<Up>");
        assert_eq!(ed.command_line, "bar");
    }
}
