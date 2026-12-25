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

use std::collections::HashMap;

use super::Editor;
use crate::core::buffer::{BufferId, BufferKind, LoadState};
use crate::core::marks::Jump;
use crate::core::options::{OptionContext, OptionId, OptionValue};
use crate::core::registers::{RegisterKind, RegisterName, RegisterValue};
use crate::core::state::{
    EXITS_LIMIT, SavedFile, SavedMark, SavedPlace, SavedPosition, SavedRegister, SavedRegisterKind,
    SavedState, is_kept_register, location_text, parse_location,
};
use crate::core::text::{ByteCol, ByteIdx, Position, Text};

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
    /// The times of the jumps, by file and line.
    jumps: HashMap<(String, u64), u64>,
    files: HashMap<String, SavedFile>,
    /// A buffer read before the state arrived, and where the read put the cursor: if the
    /// cursor is still there, it goes to the file's last position.
    awaiting: Option<(BufferId, Position)>,
}

impl Editor {
    /// Takes in the registers, marks, and lists of earlier sessions.
    pub(super) fn restore_persisted(&mut self, state: &SavedState) {
        if self.restored.loaded {
            return;
        }
        self.restored.loaded = true;
        self.restored.files = state
            .files
            .iter()
            .map(|f| (f.file.clone(), f.clone()))
            .collect();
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
            if self.file_marks.get(index).is_some_and(Option::is_some) {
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
                .insert((place.file.clone(), place.pos.line), place.time);
        }
        self.window.jumps_mut().restore(&jumps);
        // Files read before the state arrived.
        let awaiting = self.restored.awaiting.take();
        let loaded: Vec<BufferId> = self
            .buffers
            .iter()
            .filter(|(_, b)| b.load_state() == LoadState::Loaded)
            .map(|(id, _)| id)
            .collect();
        for buffer in loaded {
            let unmoved = awaiting.is_some_and(|(b, pos)| {
                b == buffer && self.window.buffer() == buffer && self.window.cursor() == pos
            });
            self.apply_saved_file(buffer, unmoved);
        }
        self.redraw = true;
    }

    /// Gives a buffer whose file was just read what the state keeps for the file. Before the
    /// state has arrived, remembers where the cursor is, for when it does.
    /// The cursor stays where it was asked to go, by a mark or jump of another file
    /// (`'A`, `CTRL-O`) or by an earlier visit to the buffer, as in Vim, where `do_ecmd()`
    /// sets the line after the autocommands that restore the cursor.
    pub(super) fn restore_file_state(&mut self, buffer: BufferId, placed: bool) {
        let shown = buffer == self.window.buffer() && !placed;
        if self.restored.loaded {
            self.apply_saved_file(buffer, shown);
        } else if shown {
            self.restored.awaiting = Some((buffer, self.window.cursor()));
        }
    }

    /// Gives `buffer` the marks, change list, and last position kept for its file, each only
    /// where the buffer has none yet, and moves the cursor to the last position if `jump`.
    fn apply_saved_file(&mut self, buffer: BufferId, jump: bool) {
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
        if jump
            && !commit
            && let Some(pos) = last.filter(|pos| pos.line <= text.last_line())
        {
            self.set_cursor(pos);
            self.clamp_cursor();
            self.scroll_to_cursor();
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
        state.exits.clone_from(&self.restored.exits);
        for jump in self.window.jumps().entries() {
            let Some(file) = self.persistable_file(jump.buffer) else {
                continue;
            };
            let pos = SavedPosition::from(jump.pos);
            let time = self
                .restored
                .jumps
                .get(&(file.clone(), pos.line))
                .copied()
                .unwrap_or(now);
            state.jumps.push(SavedPlace { file, pos, time });
        }
        state.files = self.saved_files(now);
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

    fn saved_files(&self, now: u64) -> Vec<SavedFile> {
        let mut files = Vec::new();
        for (id, buf) in &self.buffers {
            if buf.load_state() != LoadState::Loaded {
                continue;
            }
            let Some(file) = self.persistable_file(id) else {
                continue;
            };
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
            if !record.is_empty() {
                files.push(record);
            }
        }
        files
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
    use crate::core::editor::EditorConfig;
    use crate::core::editor::tests::{classify, keys, printed};
    use crate::core::event::{Effect, Event, LoadedFile, ServiceMessage};
    use crate::core::location::{EnvPath, Location};
    use crate::core::text::LineIdx;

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
                proptest::collection::vec(".{0,4}", 0..4),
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
