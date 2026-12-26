//! The registers, marks, and lists kept between sessions (plan M9.2, design §5.5, §18).
//!
//! The state of earlier sessions arrives after startup ([`Editor::restore_persisted`]),
//! possibly after the first files were read; what this session has set already wins. It
//! brings:
//!
//! - the registers `a`–`z`, `0`–`9`, and `-`, into the registers still empty;
//! - the global marks `A`–`Z`, and the numbered marks `'0`–`'9`, where earlier sessions
//!   exited (`'0` the latest);
//! - the jump list, before the current window's jumps;
//! - each file's marks `a`–`z`, its last position (`'"`), and its change list, given to the
//!   file's buffer when it is read; the cursor then goes to the last position, as Vim's
//!   `defaults.vim` makes it (`:help restore-cursor`), unless the file is a commit message.
//!
//! A file that a mark or jump names and that has no buffer gets an unlisted one, not read
//! until it is used, as Vim does for the jumps its shada file holds.
//!
//! At exit ([`Editor::exit_state`]) the session's values go back. Each carries a time: a value
//! that is what the earlier session left keeps that session's time, and one this session
//! changed gets the time of the save, so that merging with what other instances wrote keeps
//! the newest (design §18). Nothing from a file on the persistence skip list is kept, nor a
//! register holding text from one (G26), nor any register with `[persist] registers = false`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::Editor;
use crate::core::buffer::{BufferId, BufferKind, LoadState};
use crate::core::layout::{Window, WindowId};
use crate::core::marks::Jump;
use crate::core::options::{OptionContext, OptionId, OptionValue};
use crate::core::registers::{RegisterKind, RegisterName, RegisterValue};
use crate::core::state::{
    EXITS_LIMIT, SavedDeletion, SavedFile, SavedMark, SavedPlace, SavedPosition, SavedRegister,
    SavedRegisterKind, SavedState, is_kept_register, location_text, parse_location,
};
use crate::core::text::{ByteCol, ByteIdx, LineIdx, Position, Text};

/// The file marks: `A`–`Z`, then `0`–`9`.
pub(super) const FILE_MARKS: usize = 36;

/// The slot of file mark `name` (`A`–`Z`, then `0`–`9`).
pub(super) fn file_mark_index(name: char) -> Option<usize> {
    let byte = u8::try_from(name).ok()?;
    match name {
        'A'..='Z' => Some(usize::from(byte - b'A')),
        '0'..='9' => Some(26 + usize::from(byte - b'0')),
        _ => None,
    }
}

/// The name of the file mark in slot `index`.
pub(super) fn file_mark_name(index: usize) -> char {
    let letter = |base: u8, offset: usize| {
        char::from(base.saturating_add(u8::try_from(offset).unwrap_or(0)))
    };
    if index < 26 {
        letter(b'A', index)
    } else {
        letter(b'0', index - 26)
    }
}

/// What the state of earlier sessions held, kept to tell at exit what this session changed.
#[derive(Debug, Default)]
pub(super) struct Restored {
    /// The state has arrived.
    loaded: bool,
    registers: HashMap<char, SavedRegister>,
    marks: HashMap<char, SavedMark>,
    exits: Vec<SavedPlace>,
    /// The jumps by file and line, with their times, in the order of the jump list (oldest
    /// first).
    jumps: Vec<((String, u64), u64)>,
    /// What is kept of each file: from earlier sessions, or from this one for a buffer that
    /// was unloaded (review M9 M-2).
    files: BTreeMap<String, SavedFile>,
    /// The windows that showed a buffer read before the state arrived, and where the read put
    /// their cursors: a cursor still there goes to the file's last position. A startup
    /// command, the picker, or a list entry that places the cursor takes its window out.
    awaiting: Vec<(WindowId, BufferId, Position)>,
    /// The global marks this session deleted with `:delmarks`: they stay deleted in the state
    /// file unless set again (review M9 M-1).
    deleted_marks: BTreeSet<char>,
}

impl Editor {
    /// Takes in the registers, marks, and lists of earlier sessions.
    pub(super) fn restore_persisted(&mut self, state: &SavedState) {
        if self.restored.loaded {
            return;
        }
        self.restored.loaded = true;
        // What this session kept of a buffer it unloaded before the state arrived is newer.
        for file in &state.files {
            self.restored
                .files
                .entry(file.file.clone())
                .or_insert_with(|| file.clone());
        }
        if self.persist_registers {
            for saved in state.registers.iter().filter(|r| r.is_valid()) {
                let Some(name) = RegisterName::from_char(saved.name) else {
                    continue;
                };
                if self.registers.restore(name, register_value(saved)) {
                    self.restored.registers.insert(saved.name, saved.clone());
                }
            }
        }
        for mark in &state.marks {
            let Some(index) = file_mark_index(mark.name).filter(|_| mark.name.is_ascii_uppercase())
            else {
                continue;
            };
            // Set or deleted in this session before the state arrived: this session's wins.
            if self.file_marks.get(index).is_some_and(Option::is_some)
                || self.restored.deleted_marks.contains(&mark.name)
            {
                continue;
            }
            let Some(buffer) = self.buffer_for_saved(&mark.file) else {
                continue;
            };
            if let Some(slot) = self.file_marks.get_mut(index) {
                *slot = Some((buffer, Position::from(mark.pos)));
                self.restored.marks.insert(mark.name, mark.clone());
            }
        }
        self.restored.exits = state.exits.clone();
        for (i, exit) in state.exits.iter().rev().take(EXITS_LIMIT).enumerate() {
            if let Some(buffer) = self.buffer_for_saved(&exit.file)
                && let Some(slot) = self.file_marks.get_mut(26 + i)
            {
                *slot = Some((buffer, Position::from(exit.pos)));
            }
        }
        let mut jumps = Vec::new();
        for place in &state.jumps {
            let Some(buffer) = self.buffer_for_saved(&place.file) else {
                continue;
            };
            jumps.push(Jump {
                buffer,
                pos: Position::from(place.pos),
            });
            self.restored
                .jumps
                .push(((place.file.clone(), place.pos.line), place.time));
        }
        self.window.jumps_mut().restore(&jumps);
        // Files read before the state arrived.
        let awaiting = std::mem::take(&mut self.restored.awaiting);
        let loaded: Vec<BufferId> = self
            .buffers
            .iter()
            .filter(|(_, b)| b.load_state() == LoadState::Loaded)
            .map(|(id, _)| id)
            .collect();
        for buffer in loaded {
            // The windows whose cursors are still where the read put them.
            let unmoved: Vec<WindowId> = awaiting
                .iter()
                .filter(|(id, b, pos)| {
                    *b == buffer
                        && self
                            .window_anywhere(*id)
                            .is_some_and(|w| w.buffer() == buffer && w.cursor() == *pos)
                })
                .map(|(id, _, _)| *id)
                .collect();
            self.apply_saved_file(buffer, &unmoved);
        }
        self.redraw = true;
    }

    /// The cursor of the current window was placed on purpose (a startup command, the picker,
    /// a list entry): the state arriving later does not move it (review M9 M-4).
    pub(super) fn cursor_placed(&mut self) {
        let current = self.window_id();
        self.restored.awaiting.retain(|(id, _, _)| *id != current);
    }

    /// The window `id`, in any tab page.
    fn window_anywhere(&self, id: WindowId) -> Option<&Window> {
        if id == self.window_id() {
            return Some(&self.window);
        }
        self.tab
            .windows
            .get(&id)
            .or_else(|| self.other_tabs.iter().find_map(|tab| tab.windows.get(&id)))
    }

    /// The window `id`, in any tab page, other than the current window.
    fn other_window_anywhere_mut(&mut self, id: WindowId) -> Option<&mut Window> {
        if let Some(window) = self.tab.windows.get_mut(&id) {
            return Some(window);
        }
        self.other_tabs
            .iter_mut()
            .find_map(|tab| tab.windows.get_mut(&id))
    }

    /// The windows showing `buffer` whose cursors go to its file's last position when it has
    /// been read: the current window unless something placed its cursor (`placed`), and the
    /// other windows that showed it before it was read, as `-o`, `-O`, and `-p` open them.
    fn unplaced_windows(&self, buffer: BufferId, placed: bool) -> Vec<(WindowId, Position)> {
        let current = self.window_id();
        let mut windows = Vec::new();
        if placed {
            return windows;
        }
        if self.window.buffer() == buffer {
            windows.push((current, self.window.cursor()));
        }
        let others = self
            .tab
            .windows
            .iter()
            .chain(self.other_tabs.iter().flat_map(|tab| tab.windows.iter()));
        for (&id, window) in others {
            if id != current && window.buffer() == buffer {
                windows.push((id, window.cursor()));
            }
        }
        windows
    }

    /// Records that `:delmarks` deleted the global mark `name` (`A`–`Z`), so that the state
    /// file forgets it too, as Vim's viminfo does. A numbered mark deleted this way comes back
    /// from the places earlier sessions exited at, as in Vim (checked with Vim 9.1), whose
    /// viminfo fills a deleted `'0`–`'9` from its file.
    pub(super) fn global_mark_deleted(&mut self, name: char) {
        if name.is_ascii_uppercase() {
            self.restored.deleted_marks.insert(name);
        }
    }

    /// Gives a buffer whose file was just read what the state keeps for the file. Before the
    /// state has arrived, remembers where the cursor is, for when it does.
    /// The cursor stays where it was asked to go, by a mark or jump of another file
    /// (`'A`, `CTRL-O`) or by an earlier visit to the buffer, as in Vim, where `do_ecmd()`
    /// sets the line after the autocommands that restore the cursor.
    pub(super) fn restore_file_state(&mut self, buffer: BufferId, placed: bool) {
        let windows = self.unplaced_windows(buffer, placed);
        if self.restored.loaded {
            let ids: Vec<WindowId> = windows.iter().map(|(id, _)| *id).collect();
            self.apply_saved_file(buffer, &ids);
        } else {
            self.restored.awaiting.retain(|(_, b, _)| *b != buffer);
            self.restored
                .awaiting
                .extend(windows.into_iter().map(|(id, pos)| (id, buffer, pos)));
        }
    }

    /// Gives `buffer` the marks, change list, and last position kept for its file, each only
    /// where the buffer has none yet, and moves the cursors of the windows `jump` to the last
    /// position.
    fn apply_saved_file(&mut self, buffer: BufferId, jump: &[WindowId]) {
        let commit = self.is_commit_message(buffer);
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        let text = buf.text().clone();
        // Marks that earlier sessions left in the file, now that its text is known.
        for (b, pos) in self.file_marks.iter_mut().flatten() {
            if *b == buffer {
                *pos = fit_column(&text, *pos);
            }
        }
        let Some(saved) = buf
            .location()
            .and_then(location_text)
            .and_then(|key| self.restored.files.get(&key))
        else {
            return;
        };
        let marks = buf.marks_mut();
        for (&name, &pos) in &saved.marks {
            if name.is_ascii_lowercase() && marks.get(name).is_none() {
                marks.set(name, fit_column(&text, Position::from(pos)));
            }
        }
        if marks.changes().is_empty() {
            let changes: Vec<Position> = saved
                .changes
                .iter()
                .map(|&pos| fit_column(&text, Position::from(pos)))
                .collect();
            marks.restore_changes(&changes);
        }
        let last = saved.last.map(|pos| fit_column(&text, Position::from(pos)));
        if marks.last_exit.is_none() {
            marks.last_exit = last;
        }
        // `:help restore-cursor`: to the last position if it is in the file.
        let Some(pos) = last.filter(|pos| pos.line <= text.last_line() && !commit) else {
            return;
        };
        let current = self.window_id();
        for &id in jump {
            if id == current {
                self.set_cursor(pos);
                self.clamp_cursor();
                self.scroll_to_cursor();
            } else if let Some(window) = self.other_window_anywhere_mut(id) {
                // Drawn as it is when shown: it scrolls just enough to show the cursor.
                let pos = clamp_to_line(&text, pos);
                window.set_cursor_keep_curswant(pos);
                let (line, top, height) = (
                    pos.line.get(),
                    window.top_line().get(),
                    window.height().max(1),
                );
                if line < top {
                    window.set_top_line(pos.line);
                } else if line >= top.saturating_add(height) {
                    window.set_top_line(LineIdx::new(line + 1 - height));
                }
            }
        }
    }

    /// Returns `true` if the buffer's file type is a commit message, whose cursor stays on the
    /// first line (`defaults.vim` checks `&ft !~# 'commit'`).
    fn is_commit_message(&self, buffer: BufferId) -> bool {
        let Some(buf) = self.buffers.get(buffer) else {
            return false;
        };
        let context = OptionContext {
            window: None,
            buffer: Some(buf.options()),
        };
        matches!(
            self.options.get(OptionId::FileType, context),
            OptionValue::String(ft) if ft.contains("commit")
        )
    }

    /// The buffer of a file the state names: an existing one, or a new unlisted buffer that
    /// is read when it is first shown.
    fn buffer_for_saved(&mut self, file: &str) -> Option<BufferId> {
        let location = parse_location(file)?;
        let existing = self
            .buffers
            .iter()
            .find(|(_, b)| b.kind() == BufferKind::File && b.location() == Some(&location))
            .map(|(id, _)| id);
        if existing.is_some() {
            return existing;
        }
        let buffer = self.add_buffer(Some(location), None);
        if let Some(buf) = self.buffers.get_mut(buffer) {
            buf.set_listed(false);
        }
        Some(buffer)
    }

    /// The text the state keeps for a buffer's file, if anything of it may be kept: a file
    /// that is not on the skip list. A buffer not read in this session counts as classified:
    /// it came from the state, or was never read.
    fn persistable_file(&self, buffer: BufferId) -> Option<String> {
        let buf = self.buffers.get(buffer)?;
        let classified = buf.is_classified() || buf.load_state() == LoadState::NotLoaded;
        if buf.kind() != BufferKind::File || buf.is_skip_listed() || !classified {
            return None;
        }
        buf.location().and_then(location_text)
    }

    /// Adds this session's registers, marks, and lists to `state` (see the module
    /// documentation for their times).
    pub(super) fn add_persisted(&self, state: &mut SavedState) {
        let now = self.wall_time();
        if self.persist_registers {
            state.registers = self.saved_registers(now);
        }
        for (index, slot) in self.file_marks.iter().enumerate().take(26) {
            let Some((buffer, pos)) = slot else {
                continue;
            };
            let Some(file) = self.persistable_file(*buffer) else {
                continue;
            };
            let name = file_mark_name(index);
            let mut mark = SavedMark {
                name,
                file,
                pos: SavedPosition::from(*pos),
                time: now,
            };
            if let Some(old) = self.restored.marks.get(&name)
                && old.file == mark.file
                && old.pos == mark.pos
            {
                mark.time = old.time;
            }
            state.marks.push(mark);
        }
        for &name in &self.restored.deleted_marks {
            let unset = file_mark_index(name)
                .and_then(|index| self.file_marks.get(index))
                .is_some_and(Option::is_none);
            if unset {
                state.deleted_marks.push(SavedDeletion { name, time: now });
            }
        }
        state.exits.clone_from(&self.restored.exits);
        state.jumps = self.saved_jumps(now);
        // Before the state arrives, a file's record holds only this session's first places
        // and cannot be compared with what earlier sessions kept: it counts as the oldest, so
        // that it never replaces their record (review M9 M-2).
        state.files = self.saved_files(if self.restored.loaded { now } else { 0 });
    }

    /// The jump list, each jump with its time: the earlier session's for a jump it left that
    /// this session did not make again, the save's for the others (review M9 M-3).
    ///
    /// The restored jumps come first in the list, in their order; a jump made again moves to
    /// the end, after this session's. So the jumps that keep their time are those that match
    /// the restored ones in order, up to the first that does not: from there on, every jump is
    /// this session's.
    fn saved_jumps(&self, now: u64) -> Vec<SavedPlace> {
        let mut jumps = Vec::new();
        let mut restored = self.restored.jumps.iter();
        let mut fresh = false;
        for jump in self.window.jumps().entries() {
            let Some(file) = self.persistable_file(jump.buffer) else {
                continue;
            };
            let pos = SavedPosition::from(jump.pos);
            let earlier = if fresh {
                None
            } else {
                restored
                    .by_ref()
                    .find(|((f, line), _)| *f == file && *line == pos.line)
                    .map(|(_, time)| *time)
            };
            fresh |= earlier.is_none();
            jumps.push(SavedPlace {
                file,
                pos,
                time: earlier.unwrap_or(now),
            });
        }
        jumps
    }

    /// Keeps what the state keeps of a buffer's file when the buffer is unloaded: its marks,
    /// change list, and last position stay for the rest of the session, for when it is read
    /// again and for the state file (review M9 M-2).
    pub(super) fn keep_file_state(&mut self, buffer: BufferId) {
        let loaded = self
            .buffers
            .get(buffer)
            .is_some_and(|b| b.load_state() == LoadState::Loaded);
        if !loaded {
            return;
        }
        if let Some(record) = self.file_record(buffer, self.wall_time()) {
            self.restored.files.insert(record.file.clone(), record);
        }
    }

    /// What is kept at exit: [`Editor::saved_state`] and where the cursor is, which becomes
    /// `'0` (`:help '0`).
    #[must_use]
    pub fn exit_state(&self) -> SavedState {
        let mut state = self.saved_state();
        let buffer = self.window.buffer();
        let loaded = self
            .buffers
            .get(buffer)
            .is_some_and(|b| b.load_state() == LoadState::Loaded);
        if loaded && let Some(file) = self.persistable_file(buffer) {
            state.exits.push(SavedPlace {
                file,
                pos: SavedPosition::from(self.window.cursor()),
                time: self.wall_time(),
            });
        }
        state.merge(&SavedState::default(), self.history_limit());
        state
    }

    fn saved_registers(&self, now: u64) -> Vec<SavedRegister> {
        let names = ('a'..='z').chain('0'..='9').chain(['-']);
        let mut registers = Vec::new();
        for c in names.filter(|c| is_kept_register(*c)) {
            let Some(name) = RegisterName::from_char(c) else {
                continue;
            };
            if self.registers.is_sensitive(name) {
                continue;
            }
            let Some(value) = self.registers.get(name) else {
                continue;
            };
            let (kind, width) = match value.kind() {
                RegisterKind::Charwise => (SavedRegisterKind::Charwise, None),
                RegisterKind::Linewise => (SavedRegisterKind::Linewise, None),
                RegisterKind::Blockwise { width } => (SavedRegisterKind::Blockwise, Some(width)),
            };
            let mut saved = SavedRegister {
                name: c,
                kind,
                width,
                lines: value.lines().to_vec(),
                time: now,
            };
            if !saved.is_valid() {
                continue;
            }
            if let Some(old) = self.restored.registers.get(&c)
                && old.kind == saved.kind
                && old.width == saved.width
                && old.lines == saved.lines
            {
                saved.time = old.time;
            }
            registers.push(saved);
        }
        registers
    }

    /// What is kept of each file: the loaded buffers' records, then the records of earlier
    /// sessions and of buffers unloaded in this one, for files no loaded buffer has, unless a
    /// buffer of the file may not be kept (it is on the skip list).
    fn saved_files(&self, now: u64) -> Vec<SavedFile> {
        let mut files = Vec::new();
        let mut covered: HashSet<String> = HashSet::new();
        let mut excluded: HashSet<String> = HashSet::new();
        for (id, buf) in &self.buffers {
            if buf.kind() != BufferKind::File {
                continue;
            }
            let Some(key) = buf.location().and_then(location_text) else {
                continue;
            };
            if self.persistable_file(id).is_none() {
                excluded.insert(key);
                continue;
            }
            if buf.load_state() != LoadState::Loaded {
                continue;
            }
            covered.insert(key);
            if let Some(record) = self.file_record(id, now) {
                files.push(record);
            }
        }
        files.extend(
            self.restored
                .files
                .values()
                .filter(|f| !covered.contains(&f.file) && !excluded.contains(&f.file))
                .cloned(),
        );
        files
    }

    /// The record of a loaded buffer's file, stamped `now` unless it holds what the record
    /// kept for it did; `None` if nothing of it may be kept, or there is nothing to keep.
    fn file_record(&self, id: BufferId, now: u64) -> Option<SavedFile> {
        let file = self.persistable_file(id)?;
        let buf = self.buffers.get(id)?;
        let last = self
            .window_cursor(id)
            .or_else(|| buf.last_cursor())
            .or(buf.marks().last_exit);
        let marks = buf.marks();
        let mut record = SavedFile {
            file,
            time: now,
            last: last.map(SavedPosition::from),
            marks: ('a'..='z')
                .filter_map(|c| Some((c, SavedPosition::from(marks.get(c)?))))
                .collect(),
            changes: marks
                .changes()
                .iter()
                .map(|&p| SavedPosition::from(p))
                .collect(),
        };
        if let Some(old) = self.restored.files.get(&record.file)
            && old.same_places(&record)
        {
            record.time = old.time;
        }
        (!record.is_empty()).then_some(record)
    }

    /// The cursor of a window showing `buffer`: the current window first.
    fn window_cursor(&self, buffer: BufferId) -> Option<Position> {
        if self.window.buffer() == buffer {
            return Some(self.window.cursor());
        }
        self.all_windows()
            .find(|w| w.buffer() == buffer)
            .map(|w| w.cursor())
    }
}

/// The register value a kept register stands for.
fn register_value(saved: &SavedRegister) -> RegisterValue {
    let kind = match saved.kind {
        SavedRegisterKind::Charwise => RegisterKind::Charwise,
        SavedRegisterKind::Linewise => RegisterKind::Linewise,
        SavedRegisterKind::Blockwise => RegisterKind::Blockwise {
            width: saved.width.unwrap_or(0),
        },
    };
    RegisterValue::new(saved.lines.clone(), kind)
}

/// Keeps a position, on a character boundary of its line, off the line's end, as a Normal mode
/// cursor is: on the line's last character, or at 0 on an empty line.
fn clamp_to_line(text: &Text, pos: Position) -> Position {
    let len = text.line_len(pos.line).unwrap_or(0);
    let Ok(start) = text.line_to_byte(pos.line) else {
        return pos;
    };
    let mut col = pos.col.get().min(len.saturating_sub(1));
    while col > 0 && !text.is_char_boundary(ByteIdx::new(start.get().saturating_add(col))) {
        col -= 1;
    }
    Position::new(pos.line, ByteCol::new(col))
}

/// Moves a position read from the state file back onto a character boundary of its line,
/// which the file may no longer have where it had; a line past the end is left for the mark's
/// user to report (E19).
fn fit_column(text: &Text, pos: Position) -> Position {
    let Some(len) = text.line_len(pos.line) else {
        return pos;
    };
    let Ok(start) = text.line_to_byte(pos.line) else {
        return pos;
    };
    let mut col = pos.col.get().min(len);
    while col > 0 && !text.is_char_boundary(ByteIdx::new(start.get().saturating_add(col))) {
        col -= 1;
    }
    Position::new(pos.line, ByteCol::new(col))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::core::buffer::{FileMetadata, Fingerprint};
    use crate::core::clock::ManualClock;
    use crate::core::editor::tests::{classify, keys, printed};
    use crate::core::editor::{Arrangement, EditorConfig, Startup, StartupFile};
    use crate::core::event::{Effect, Event, LoadedFile, ServiceMessage};
    use crate::core::location::{EnvPath, Location};

    const TEXT: &str = "one\ntwo\nthree\nfour\nfive";

    fn location(path: &str) -> Location {
        Location::local(EnvPath::new(path).expect("path"))
    }

    fn editor(start_time: u64) -> Editor {
        let config = EditorConfig {
            start_time,
            ..EditorConfig::default()
        };
        Editor::new(config, Arc::new(ManualClock::default()))
    }

    /// Answers the reads that `effects` ask for: every file holds `TEXT`.
    fn read_files(editor: &mut Editor, effects: &[Effect]) {
        for effect in effects {
            let Effect::LoadFile { buffer, .. } = effect else {
                continue;
            };
            classify(editor, *buffer);
            let more = editor.handle(Event::Service(ServiceMessage::FileLoaded {
                buffer: *buffer,
                result: Ok(LoadedFile {
                    text: Text::from(TEXT),
                    metadata: FileMetadata {
                        end_of_line: true,
                        fingerprint: Some(Fingerprint::default()),
                        ..FileMetadata::default()
                    },
                    bytes: u64::try_from(TEXT.len()).expect("small"),
                }),
            }));
            read_files(editor, &more);
        }
    }

    fn open(editor: &mut Editor, path: &str) {
        let effects = editor.open(vec![location(path)]);
        read_files(editor, &effects);
    }

    fn run(editor: &mut Editor, notation: &str) {
        let effects = keys(editor, notation);
        read_files(editor, &effects);
    }

    fn give_state(editor: &mut Editor, state: SavedState) {
        let effects = editor.handle(Event::Service(ServiceMessage::StateLoaded {
            state: Box::new(state),
            notice: None,
        }));
        read_files(editor, &effects);
    }

    fn line(editor: &Editor) -> usize {
        editor.window().cursor().line.get() + 1
    }

    fn current_file(editor: &Editor) -> String {
        editor
            .current_buffer()
            .and_then(|b| b.location())
            .map(ToString::to_string)
            .unwrap_or_default()
    }

    #[test]
    fn registers_come_back_in_the_next_session() {
        let mut first = editor(1000);
        open(&mut first, "/a.txt");
        run(&mut first, "\"ayy");
        run(&mut first, "j\"byy");
        let state = first.exit_state();
        let names: Vec<char> = state.registers.iter().map(|r| r.name).collect();
        assert!(names.contains(&'a') && names.contains(&'b'), "{names:?}");
        let mut second = editor(2000);
        open(&mut second, "/b.txt");
        run(&mut second, "\"byy");
        give_state(&mut second, state);
        run(&mut second, "\"ap");
        assert_eq!(
            second.current_buffer().map(|b| b.text().contents()),
            Some("one\none\ntwo\nthree\nfour\nfive".to_string())
        );
        // This session's `b` wins over the earlier one's.
        let b = second
            .registers
            .get(RegisterName::from_char('b').expect("name"))
            .map(|v| v.text());
        assert_eq!(b.as_deref(), Some("one\n"));
    }

    #[test]
    fn registers_from_skip_listed_files_large_ones_and_with_registers_off_stay() {
        let mut first = editor(1000);
        let effects = first.open(vec![location("/tmp/secret")]);
        let buffer = effects
            .iter()
            .find_map(|e| match e {
                Effect::LoadFile { buffer, .. } => Some(*buffer),
                _ => None,
            })
            .expect("a read");
        first.handle(Event::Service(ServiceMessage::FileClassified {
            buffer,
            location: location("/tmp/secret"),
            skip_listed: true,
        }));
        first.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(LoadedFile {
                text: Text::from(TEXT),
                metadata: FileMetadata::default(),
                bytes: 24,
            }),
        }));
        run(&mut first, "\"ayy");
        let state = first.exit_state();
        assert!(state.registers.is_empty(), "{:?}", state.registers);
        assert!(state.files.is_empty() && state.exits.is_empty());
        // A register over the size limit is not kept.
        let mut big = editor(1000);
        open(&mut big, "/a.txt");
        big.registers.write(
            RegisterName::from_char('c'),
            RegisterValue::linewise(&"x\n".repeat(51)),
            crate::core::registers::WriteReason::Yank,
        );
        assert!(!big.exit_state().registers.iter().any(|r| r.name == 'c'));
        // `[persist] registers = false`.
        let config = EditorConfig {
            persist_registers: false,
            ..EditorConfig::default()
        };
        let mut off = Editor::new(config, Arc::new(ManualClock::default()));
        open(&mut off, "/a.txt");
        run(&mut off, "\"ayy");
        assert!(off.exit_state().registers.is_empty());
    }

    #[test]
    fn the_cursor_returns_to_the_last_position() {
        let mut first = editor(1000);
        open(&mut first, "/a.txt");
        run(&mut first, "3G");
        let state = first.exit_state();
        // The state arrives first.
        let mut second = editor(2000);
        give_state(&mut second, state.clone());
        open(&mut second, "/a.txt");
        assert_eq!(line(&second), 3);
        assert_eq!(
            second
                .current_buffer()
                .and_then(|b| b.marks().last_exit)
                .map(|p| p.line.get()),
            Some(2)
        );
        // The file is read first: the cursor moves if it has not been moved meanwhile.
        let mut third = editor(2000);
        open(&mut third, "/a.txt");
        give_state(&mut third, state.clone());
        assert_eq!(line(&third), 3);
        let mut moved = editor(2000);
        open(&mut moved, "/a.txt");
        run(&mut moved, "j");
        give_state(&mut moved, state);
        assert_eq!(line(&moved), 2);
    }

    #[test]
    fn commit_messages_start_on_the_first_line() {
        let mut first = editor(1000);
        open(&mut first, "/repo/.git/COMMIT_EDITMSG");
        run(&mut first, "3G");
        let state = first.exit_state();
        let mut second = editor(2000);
        give_state(&mut second, state);
        open(&mut second, "/repo/.git/COMMIT_EDITMSG");
        assert_eq!(line(&second), 1);
    }

    #[test]
    fn global_marks_and_exit_marks_go_to_their_files() {
        let mut first = editor(1000);
        open(&mut first, "/a.txt");
        run(&mut first, "2GmA4G");
        let state = first.exit_state();
        assert_eq!(state.marks.len(), 1);
        assert_eq!(state.exits.last().map(|e| e.pos.line), Some(4));
        let mut second = editor(2000);
        open(&mut second, "/b.txt");
        give_state(&mut second, state);
        // The files have unlisted buffers until they are used.
        assert!(
            printed(&mut second, "ls")
                .iter()
                .all(|l| !l.contains("a.txt"))
        );
        run(&mut second, "'A");
        assert_eq!(current_file(&second), "/a.txt");
        assert_eq!(line(&second), 2);
        // Editing it lists it.
        assert!(
            printed(&mut second, "ls")
                .iter()
                .any(|l| l.contains("a.txt"))
        );
        run(&mut second, ":b b.txt<CR>'0");
        assert_eq!(current_file(&second), "/a.txt");
        assert_eq!(line(&second), 4);
        let marks = printed(&mut second, "marks A0");
        assert_eq!(marks.len(), 3, "{marks:?}");
    }

    #[test]
    fn a_deleted_global_mark_stays_deleted_in_the_state_file() {
        // Regression (review M9 M-1): the merge with the file brought `'A` back.
        let mut first = editor(1000);
        open(&mut first, "/a.txt");
        run(&mut first, "2GmA3GmB");
        let earlier = first.exit_state();
        let mut second = editor(2000);
        give_state(&mut second, earlier.clone());
        open(&mut second, "/a.txt");
        run(&mut second, ":delmarks A<CR>");
        let state = second.exit_state();
        assert!(state.marks.iter().all(|m| m.name != 'A'));
        assert_eq!(
            state
                .deleted_marks
                .iter()
                .map(|d| d.name)
                .collect::<Vec<_>>(),
            ['A']
        );
        // What the state file holds after the write merges the two.
        let mut on_disk = earlier.clone();
        on_disk.merge(&state, 100);
        let names: Vec<char> = on_disk.marks.iter().map(|m| m.name).collect();
        assert_eq!(names, ['B']);
        // A mark deleted before the state arrives is not restored.
        let mut third = editor(3000);
        open(&mut third, "/a.txt");
        run(&mut third, ":delmarks A<CR>");
        give_state(&mut third, earlier);
        assert!(third.file_marks.first().is_some_and(Option::is_none));
        // Set again, it is kept, and the deletion is not.
        run(&mut third, "4GmA");
        let state = third.exit_state();
        assert!(state.marks.iter().any(|m| m.name == 'A'));
        assert!(state.deleted_marks.is_empty());
    }

    #[test]
    fn a_deleted_exit_mark_comes_back_in_the_next_session_as_in_vim() {
        // Vim 9.1 keeps `'0`-`'9` in the viminfo file when `:delmarks` deletes them, so a
        // deleted exit mark comes back in the next session; guru does the same (review M9 M-1).
        let mut first = editor(1000);
        open(&mut first, "/a.txt");
        run(&mut first, "4G");
        let earlier = first.exit_state();
        let mut second = editor(2000);
        give_state(&mut second, earlier);
        open(&mut second, "/a.txt");
        run(&mut second, ":delmarks 0<CR>");
        assert!(second.file_marks.get(26).is_some_and(Option::is_none));
        run(&mut second, "2G");
        let state = second.exit_state();
        assert!(state.deleted_marks.is_empty());
        let lines: Vec<u64> = state.exits.iter().map(|e| e.pos.line).collect();
        assert_eq!(lines, [4, 2]);
        let mut third = editor(3000);
        give_state(&mut third, state);
        open(&mut third, "/b.txt");
        run(&mut third, "'1");
        assert_eq!(current_file(&third), "/a.txt");
        assert_eq!(line(&third), 4);
        run(&mut third, "'0");
        assert_eq!(line(&third), 2);
    }

    #[test]
    fn the_jump_list_and_change_list_come_back() {
        let mut first = editor(1000);
        open(&mut first, "/a.txt");
        run(&mut first, "2Gx4GG");
        let state = first.exit_state();
        assert!(!state.jumps.is_empty());
        assert_eq!(
            state.files.first().map(|f| f.changes.clone()),
            Some(vec![SavedPosition { line: 2, col: 0 }])
        );
        let mut second = editor(2000);
        give_state(&mut second, state);
        open(&mut second, "/a.txt");
        run(&mut second, "gg");
        run(&mut second, "<C-o>");
        assert_eq!(line(&second), 5);
        run(&mut second, "g;");
        assert_eq!(line(&second), 2);
    }

    #[test]
    fn unchanged_values_keep_the_earlier_sessions_time() {
        let mut first = editor(1000);
        give_state(&mut first, SavedState::default());
        open(&mut first, "/a.txt");
        run(&mut first, "\"ayy2Gma");
        let state = first.exit_state();
        let mut second = editor(5000);
        give_state(&mut second, state);
        open(&mut second, "/a.txt");
        let again = second.exit_state();
        let a = again.registers.iter().find(|r| r.name == 'a');
        assert_eq!(a.map(|r| r.time), Some(1000));
        assert_eq!(again.files.first().map(|f| f.time), Some(1000));
        // A change gives the save's time.
        run(&mut second, "4Gma");
        let changed = second.exit_state();
        assert_eq!(changed.files.first().map(|f| f.time), Some(5000));
    }

    /// The earlier session's state: `/a.txt` with mark `a` on line 2 and its last position on
    /// line 3, made at 1000.
    fn earlier_marks() -> SavedState {
        let mut first = editor(1000);
        give_state(&mut first, SavedState::default());
        open(&mut first, "/a.txt");
        run(&mut first, "2Gma3G");
        first.exit_state()
    }

    fn mark_line(editor: &Editor, name: char) -> Option<usize> {
        editor
            .current_buffer()
            .and_then(|b| b.marks().get(name))
            .map(|p| p.line.get() + 1)
    }

    #[test]
    fn an_unloaded_buffer_keeps_this_sessions_marks() {
        // Regression (review M9 M-2): unloading a buffer lost the marks and last position set
        // in this session, at exit and when the file was read again.
        let mut editor = editor(2000);
        give_state(&mut editor, earlier_marks());
        open(&mut editor, "/a.txt");
        assert_eq!(mark_line(&editor, 'a'), Some(2));
        run(&mut editor, "4Gma5G");
        // 'nohidden': editing another file unloads this one.
        run(&mut editor, ":set nohidden<CR>:e /b.txt<CR>");
        let a = editor
            .buffers
            .iter()
            .find(|(_, b)| b.location() == Some(&location("/a.txt")))
            .map(|(_, b)| b.load_state());
        assert_eq!(a, Some(LoadState::NotLoaded));
        let state = editor.exit_state();
        let record = state.files.iter().find(|f| f.file == "/a.txt");
        assert_eq!(
            record.and_then(|f| f.marks.get(&'a')).map(|p| p.line),
            Some(4)
        );
        assert_eq!(record.and_then(|f| f.last).map(|p| p.line), Some(5));
        assert_eq!(record.map(|f| f.time), Some(2000));
        // Read again, it has this session's marks, not the earlier session's.
        run(&mut editor, ":e /a.txt<CR>");
        assert_eq!(current_file(&editor), "/a.txt");
        assert_eq!(mark_line(&editor, 'a'), Some(4));
    }

    #[test]
    fn a_state_saved_before_the_earlier_one_arrives_never_replaces_its_records() {
        // Regression (review M9 M-2): a write before the state arrived (a trust decision) put
        // a record of the first line and no marks over the file's record.
        let earlier = earlier_marks();
        let mut editor = editor(2000);
        open(&mut editor, "/a.txt");
        let early = editor.saved_state();
        assert!(early.files.iter().all(|f| f.time == 0), "{:?}", early.files);
        let mut on_disk = earlier.clone();
        on_disk.merge(&early, 100);
        assert_eq!(on_disk.files, earlier.files);
    }

    #[test]
    fn a_jump_made_again_gets_this_sessions_time_and_place() {
        // Regression (review M9 M-3): a jump made again from a line the earlier session's
        // list held kept that session's time, and sorting by time put it back among the old.
        let mut first = editor(1000);
        give_state(&mut first, SavedState::default());
        open(&mut first, "/a.txt");
        run(&mut first, "2G4GG");
        let state = first.exit_state();
        let lines = |s: &SavedState| s.jumps.iter().map(|j| j.pos.line).collect::<Vec<_>>();
        assert_eq!(lines(&state), [1, 2, 4]);
        let mut second = editor(5000);
        give_state(&mut second, state);
        open(&mut second, "/a.txt");
        assert_eq!(line(&second), 5);
        // A new jump from line 5, then from line 3, then again from line 1.
        run(&mut second, "3Ggg4G");
        let again = second.exit_state();
        assert_eq!(lines(&again), [2, 4, 5, 3, 1]);
        let times: Vec<u64> = again.jumps.iter().map(|j| j.time).collect();
        assert_eq!(times, [1000, 1000, 5000, 5000, 5000]);
    }

    /// Opens `/a.txt` and runs the startup `commands`, reading the file before the earlier
    /// sessions' state arrives.
    fn start_before_the_state(commands: &[&str]) -> Editor {
        let mut editor = editor(2000);
        let mut effects = editor.open(vec![location("/a.txt")]);
        effects.extend(
            editor.run_startup_commands(commands.iter().map(ToString::to_string).collect()),
        );
        read_files(&mut editor, &effects);
        editor
    }

    #[test]
    fn a_startup_command_keeps_its_cursor_when_the_state_arrives_late() {
        // Regression (review M9 M-4): `guru +1 file` went to the last position when the state
        // arrived after the file was read, as if the cursor had not been placed.
        let earlier = earlier_marks();
        let mut late = start_before_the_state(&["1"]);
        give_state(&mut late, earlier.clone());
        assert_eq!(line(&late), 1);
        // Without a command, the cursor goes to the last position.
        let mut late = start_before_the_state(&[]);
        give_state(&mut late, earlier.clone());
        assert_eq!(line(&late), 3);
        // The same when the state arrives first.
        let mut early = editor(2000);
        give_state(&mut early, earlier);
        let mut effects = early.open(vec![location("/a.txt")]);
        effects.extend(early.run_startup_commands(vec!["1".to_string()]));
        read_files(&mut early, &effects);
        assert_eq!(line(&early), 1);
    }

    /// The lines of the cursors of every window, in every tab page, by file.
    fn cursor_lines(editor: &Editor) -> Vec<(String, usize)> {
        let mut lines: Vec<(String, usize)> = editor
            .all_windows()
            .map(|w| {
                let file = editor
                    .buffer(w.buffer())
                    .and_then(|b| b.location())
                    .map(ToString::to_string)
                    .unwrap_or_default();
                (file, w.cursor().line.get() + 1)
            })
            .collect();
        lines.sort();
        lines
    }

    #[test]
    fn every_window_opened_at_startup_goes_to_its_files_last_position() {
        // Regression (review M9 M-4): with `-o`, `-O`, and `-p`, only the current window's
        // cursor went to the last position.
        let mut first = editor(1000);
        give_state(&mut first, SavedState::default());
        open(&mut first, "/a.txt");
        run(&mut first, "3G:e /b.txt<CR>4G");
        let earlier = first.exit_state();
        for arrangement in [
            Arrangement::Stacked,
            Arrangement::SideBySide,
            Arrangement::TabPages,
        ] {
            for early in [true, false] {
                let mut started = editor(2000);
                if early {
                    give_state(&mut started, earlier.clone());
                }
                let effects = started.start(Startup {
                    files: vec![
                        StartupFile::Located(location("/a.txt")),
                        StartupFile::Located(location("/b.txt")),
                    ],
                    arrangement: Some((arrangement, None)),
                    diff: false,
                    commands: Vec::new(),
                });
                read_files(&mut started, &effects);
                if !early {
                    give_state(&mut started, earlier.clone());
                }
                assert_eq!(
                    cursor_lines(&started),
                    [("/a.txt".to_string(), 3), ("/b.txt".to_string(), 4)],
                    "{arrangement:?}, state first: {early}"
                );
            }
        }
    }

    #[test]
    fn positions_from_the_state_land_on_character_boundaries() {
        let text = Text::from("aé\n");
        let fitted = fit_column(&text, Position::new(LineIdx::ZERO, ByteCol::new(2)));
        assert_eq!(fitted.col.get(), 1);
        let far = Position::new(LineIdx::new(9), ByteCol::new(3));
        assert_eq!(fit_column(&text, far), far);
    }

    mod fuzz {
        use proptest::prelude::*;

        use super::*;
        use crate::core::state::SavedRecentFile;

        /// Numbers a damaged or hostile state file could hold.
        fn number() -> impl Strategy<Value = u64> {
            prop_oneof![
                Just(0),
                Just(1),
                Just(2),
                Just(5),
                Just(6),
                Just(1000),
                Just(u64::from(u32::MAX)),
                Just(u64::MAX),
                any::<u64>(),
            ]
        }

        fn position() -> impl Strategy<Value = SavedPosition> {
            (number(), number()).prop_map(|(line, col)| SavedPosition { line, col })
        }

        fn file() -> impl Strategy<Value = String> {
            prop_oneof![
                Just("/a.txt".to_string()),
                Just("/b.txt".to_string()),
                Just("ssh://host/c.txt".to_string()),
                Just(String::new()),
                Just("relative".to_string()),
                Just("/".to_string()),
                ".{0,6}",
            ]
        }

        fn name() -> impl Strategy<Value = char> {
            prop_oneof![
                proptest::char::range('a', 'z'),
                proptest::char::range('A', 'Z'),
                proptest::char::range('0', '9'),
                proptest::sample::select(vec!['-', '"', '+', '*', '.', '^', '[', '\'', 'é']),
            ]
        }

        fn register() -> impl Strategy<Value = SavedRegister> {
            (
                name(),
                0usize..3,
                proptest::option::of(number()),
                // Line breaks inside a line are not a register's text (review M9 M-5).
                proptest::collection::vec("(.|\n){0,4}", 0..4),
                number(),
            )
                .prop_map(|(name, kind, width, lines, time)| SavedRegister {
                    name,
                    kind: match kind {
                        0 => SavedRegisterKind::Charwise,
                        1 => SavedRegisterKind::Linewise,
                        _ => SavedRegisterKind::Blockwise,
                    },
                    width: width.map(|w| usize::try_from(w).unwrap_or(usize::MAX)),
                    lines,
                    time,
                })
        }

        fn place() -> impl Strategy<Value = SavedPlace> {
            (file(), position(), number()).prop_map(|(file, pos, time)| SavedPlace {
                file,
                pos,
                time,
            })
        }

        fn saved_file() -> impl Strategy<Value = SavedFile> {
            (
                file(),
                number(),
                proptest::option::of(position()),
                proptest::collection::btree_map(name(), position(), 0..4),
                proptest::collection::vec(position(), 0..4),
            )
                .prop_map(|(file, time, last, marks, changes)| SavedFile {
                    file,
                    time,
                    last,
                    marks,
                    changes,
                })
        }

        fn state() -> impl Strategy<Value = SavedState> {
            (
                proptest::collection::vec(register(), 0..6),
                proptest::collection::vec(
                    (name(), file(), position(), number()).prop_map(|(name, file, pos, time)| {
                        SavedMark {
                            name,
                            file,
                            pos,
                            time,
                        }
                    }),
                    0..6,
                ),
                proptest::collection::vec(place(), 0..12),
                proptest::collection::vec(place(), 0..6),
                proptest::collection::vec(saved_file(), 0..4),
                proptest::collection::vec(
                    (file(), number()).prop_map(|(path, time)| SavedRecentFile { path, time }),
                    0..3,
                ),
            )
                .prop_map(|(registers, marks, exits, jumps, files, recent_files)| {
                    SavedState {
                        registers,
                        marks,
                        exits,
                        jumps,
                        files,
                        recent_files,
                        ..SavedState::default()
                    }
                })
        }

        proptest! {
            /// Whatever positions, names, and sizes a state file holds, restoring it and
            /// using its marks, registers, and lists never panics, and the state saved at
            /// exit is within its limits (plan M9.5). The state is given unfiltered, before
            /// or after the file is read.
            #[test]
            fn a_hostile_state_file_never_breaks_the_editor(
                state in state(),
                early in any::<bool>(),
                commands in proptest::collection::vec(proptest::sample::select(vec![
                    "'A", "`B", "'0", "`1", "'9", "'a", "`q", "'\"", "`\"", "g;", "3g,",
                    "<C-o>", "5<C-o>", "<C-i>", "\"ap", "\"0P", "\"-p", "\"zp", "\"9p",
                    ":marks<CR>", ":jumps<CR>", ":changes<CR>", ":registers<CR>",
                    ":delmarks A 0<CR>", ":delmarks!<CR>", ":e /b.txt<CR>", ":b1<CR>",
                    ":ls!<CR>", "mA", "ma", "Gx", "<C-^>",
                ]), 1..8),
            ) {
                let mut editor = editor(1000);
                if early {
                    give_state(&mut editor, state.clone());
                }
                open(&mut editor, "/a.txt");
                if !early {
                    give_state(&mut editor, state);
                }
                for command in commands {
                    run(&mut editor, command);
                    if editor.output().is_some() {
                        run(&mut editor, "<Esc>");
                    }
                }
                let saved = editor.exit_state();
                prop_assert!(saved.files.len() <= crate::core::state::FILES_LIMIT);
                prop_assert!(saved.exits.len() <= EXITS_LIMIT);
                prop_assert!(saved.registers.iter().all(SavedRegister::is_valid));
            }
        }
    }
}
