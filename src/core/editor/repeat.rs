//! Dot repeat, macros, and typeahead (`:help .`, `:help q`, `:help @`, design §4.8, §6.6).
//!
//! Keys from macros and repeats are queued as typeahead and run in slices of at most
//! [`TYPEAHEAD_SLICE`](super::TYPEAHEAD_SLICE) by the editor's clock; between slices the
//! editor returns to the event loop, which draws the screen and reads input. The input task's
//! interrupt flag is checked between queued keys, and a failing command discards them.

use std::collections::VecDeque;
use std::time::Duration;

use crate::core::edit::{Action, Count, Mode, NormalCommand, Target};
use crate::core::event::{ClipboardSelection, Effect};
use crate::core::keymap::{Key, KeyInput, NotationContext, format_keys, parse_keys};
use crate::core::registers::{RegisterKind, RegisterName};

use super::insert::RegisterInsert;
use super::mappings::Input;
use super::visual::VisualSize;
use super::{Editor, TYPEAHEAD_SLICE, TYPEAHEAD_TIMER};

/// The deepest nesting of macros that run macros (Vim's E169 for recursive commands).
pub const MAX_MACRO_DEPTH: u8 = 100;

/// The most keys queued at once; a larger macro fails rather than exhausting memory.
pub const MAX_TYPEAHEAD: usize = 10_000_000;

/// Marks the start and end of a key in key notation inside register text: keys that have no
/// character of their own (`<Up>`, `<F1>`, `<M-x>`). Both are Unicode noncharacters, which
/// never appear in interchanged text.
const KEY_START: char = '\u{FDD0}';
const KEY_END: char = '\u{FDD1}';

/// Something typed while queued keys were waiting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Typed {
    Key(KeyInput),
    Paste(String),
}

/// What the typeahead gives next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Next {
    Typed(Typed),
    Stuffed(KeyInput, u8),
}

/// Whether queued keys may be mapped (Vim's `noremap` argument of `ins_typebuf()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Remap {
    /// Every key may be mapped: macros, `:normal`, and recursive mappings.
    Yes,
    /// No key may be mapped: `:normal!` and `:noremap` mappings.
    No,
    /// All but the first key: a recursive mapping whose keys start with its own left-hand
    /// side (`:help recursive_mapping`).
    SkipFirst,
}

/// A queued key from a macro, a repeat, `:normal`, or a mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stuffed {
    key: KeyInput,
    /// The macro nesting depth.
    depth: u8,
    /// Mappings may apply to it.
    remap: bool,
}

/// `keys` queued at macro depth `depth`, for [`Editor::run_queued_now`].
pub(super) fn queue_keys(keys: &[KeyInput], depth: u8, remap: bool) -> VecDeque<Stuffed> {
    let mut queue = Typeahead::default();
    let remap = if remap { Remap::Yes } else { Remap::No };
    queue.stuff_front(keys, depth, remap);
    queue.stuffed
}

/// Queued keys: from macros, repeats, and mappings (with their nesting depth), then typed
/// ones.
#[derive(Debug, Clone, Default)]
pub(super) struct Typeahead {
    stuffed: VecDeque<Stuffed>,
    typed: VecDeque<Typed>,
    /// The nesting depth of the key being run.
    pub(super) depth: u8,
}

impl Typeahead {
    pub(super) fn push_typed(&mut self, key: KeyInput) {
        self.typed.push_back(Typed::Key(key));
    }

    pub(super) fn hold_paste(&mut self, text: String) {
        self.typed.push_back(Typed::Paste(text));
    }

    pub(super) fn has_stuffed(&self) -> bool {
        !self.stuffed.is_empty()
    }

    pub(super) fn clear_stuffed(&mut self) {
        self.stuffed.clear();
    }

    /// Drops every queued key and paste, as an interrupt does in Vim (flush_buffers()).
    pub(super) fn clear(&mut self) {
        self.stuffed.clear();
        self.typed.clear();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.stuffed.is_empty() && self.typed.is_empty()
    }

    /// The key that comes next, unless a paste does or nothing is queued.
    pub(super) fn peek_key(&self) -> Option<KeyInput> {
        match (self.stuffed.front(), self.typed.front()) {
            (Some(stuffed), _) => Some(stuffed.key),
            (None, Some(Typed::Key(key))) => Some(*key),
            (None, _) => None,
        }
    }

    /// The number of keys queued by macros, repeats, and mappings.
    pub(super) fn stuffed_len(&self) -> usize {
        self.stuffed.len()
    }

    pub(super) fn next(&mut self) -> Option<Next> {
        if let Some(Stuffed { key, depth, .. }) = self.stuffed.pop_front() {
            return Some(Next::Stuffed(key, depth));
        }
        self.typed.pop_front().map(Next::Typed)
    }

    /// Queues `keys` to run before the other queued keys.
    /// Puts queued keys that were taken but not run back in front.
    pub(super) fn unrun(&mut self, rest: VecDeque<Stuffed>) {
        for stuffed in rest.into_iter().rev() {
            self.stuffed.push_front(stuffed);
        }
    }

    pub(super) fn stuff_front(&mut self, keys: &[KeyInput], depth: u8, remap: Remap) {
        for (i, key) in keys.iter().enumerate().rev() {
            let remap = match remap {
                Remap::Yes => true,
                Remap::No => false,
                Remap::SkipFirst => i > 0,
            };
            self.stuffed.push_front(Stuffed {
                key: *key,
                depth,
                remap,
            });
        }
    }

    /// The first queued keys that mappings may apply to, [canonical](KeyInput::canonical), at
    /// most `max` of them;
    /// and whether something other than the end of the queue stopped them (a key that may
    /// not be mapped, a paste, or `max`), so that no more keys can follow them.
    pub(super) fn mappable_keys(&self, max: usize) -> (Vec<KeyInput>, bool) {
        let mut keys = Vec::new();
        for stuffed in &self.stuffed {
            if keys.len() >= max || !stuffed.remap {
                return (keys, true);
            }
            keys.push(stuffed.key.canonical());
        }
        for typed in &self.typed {
            match typed {
                Typed::Key(key) if keys.len() < max => keys.push(key.canonical()),
                _ => return (keys, true),
            }
        }
        (keys, false)
    }

    /// The keys that wait for a mapping to be decided, for `showcmd`.
    pub(super) fn front_keys(&self, n: usize) -> Vec<KeyInput> {
        let stuffed = self.stuffed.iter().map(|s| s.key);
        let typed = self.typed.iter().map_while(|t| match t {
            Typed::Key(key) => Some(*key),
            Typed::Paste(_) => None,
        });
        stuffed.chain(typed).take(n).collect()
    }
}

/// A macro being recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Recording {
    register: RegisterName,
    keys: Vec<KeyInput>,
    /// How many keys the last typed command added: the keys of the `q` that stops the
    /// recording, which may be a mapping's left-hand side (Vim's `last_recorded_len`).
    last_len: usize,
    /// A key was typed in a buffer on the persistence skip list (G26).
    sensitive: bool,
}

impl Recording {
    pub(super) fn register(&self) -> RegisterName {
        self.register
    }
}

/// The last change, for `.`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RedoRecord {
    pub(super) command: NormalCommand,
    /// The keys typed in the Insert session the command started, without the `<Esc>`.
    pub(super) inserted: Vec<KeyInput>,
    /// For a Visual-mode command, the size of the selection.
    pub(super) visual: Option<VisualSize>,
    /// For a command with a typed search (`d/foo<CR>`), what was typed at the prompt.
    pub(super) search: Option<String>,
}

impl RedoRecord {
    pub(super) fn new(command: NormalCommand) -> Self {
        Self {
            command,
            inserted: Vec::new(),
            visual: None,
            search: None,
        }
    }
}

/// A command waiting for the clipboard, run once the text has arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Resume {
    Command(NormalCommand),
    InsertRegister(RegisterName, RegisterInsert),
    /// `.`, with its count, once every clipboard selection it reads has been read.
    Repeat(Option<Count>),
    /// An ex command line, from the command that waited.
    Ex(String),
    /// `<C-r>{register}` on the command line; literally if `true`.
    CommandLineRegister(RegisterName, bool),
}

impl Editor {
    /// Runs queued keys until none are left, a command waits for the clipboard, or the time
    /// slice is used up; then asks the loop to resume later.
    pub(super) fn run_typeahead(&mut self) {
        let start = self.clock.now();
        loop {
            // Keys held or stuffed before an authentication prompt never reach it; those
            // typed at it while it waited for the clipboard do.
            if self.askpass_input_active() {
                self.run_askpass_held();
                return;
            }
            if self.holds_input() || self.exit.is_some() {
                return;
            }
            if self.typeahead.has_stuffed() && self.take_interrupt() {
                self.typeahead.clear_stuffed();
                self.parser.reset();
                self.error("Interrupted");
                continue;
            }
            self.failed = false;
            match self.next_input(false) {
                Input::None | Input::Wait => return,
                Input::Typed(key) => {
                    self.use_typed_keys(&[key]);
                    self.process_key(key);
                }
                Input::Paste(text) => self.handle_paste(&text),
                Input::Stuffed(key, depth) => {
                    self.typeahead.depth = depth;
                    self.key_typed = false;
                    self.process_key(key);
                }
                Input::Mapped => {}
            }
            if self.failed && self.typeahead.has_stuffed() {
                // A failing command ends the macro or mapping (`:help @`).
                self.typeahead.clear_stuffed();
                self.parser.reset();
            }
            self.after_key();
            if !self.typeahead.is_empty()
                && self.clock.now().saturating_sub(start) >= TYPEAHEAD_SLICE
            {
                self.effects.push(Effect::SetTimer {
                    id: TYPEAHEAD_TIMER,
                    after: Duration::ZERO,
                });
                return;
            }
        }
    }

    /// Does what Vim does when it takes typed keys from the typeahead (`gotchars()`): they
    /// are recorded into a macro, and outside Insert and Command-line modes they end the
    /// undo step.
    pub(super) fn use_typed_keys(&mut self, keys: &[KeyInput]) {
        if !self.typeahead.has_stuffed() {
            // A `<C-c>` typed now set the flag; it interrupts nothing later.
            let _ = self.take_interrupt();
        }
        self.error_unseen = false;
        self.typeahead.depth = 0;
        self.key_typed = true;
        // Vim's may_sync_undo(): a typed key outside Insert and Command-line mode ends the
        // undo step, so that a macro or a `.` makes one step and an Insert session ends at
        // the next typed key. The answers to `:s///c` leave its substitutions in one step.
        if !self.mode.is_insert() && self.mode != Mode::CommandLine && self.confirm.is_none() {
            self.commit_undo();
        }
        self.record_macro_keys(keys);
    }

    /// Work done after each key.
    pub(super) fn after_key(&mut self) {
        self.redraw = true;
        self.trim_search_texts();
    }

    /// Runs queued keys (from [`queue_keys`]) at once, as `:normal` does (Vim's
    /// `exec_normal_cmd()`): the keys queued before wait, the keys are not recorded or
    /// counted as typed, and a failing command drops the rest of them only. Mappings apply
    /// to those queued with `remap`, and the end of the keys decides a mapping that waits for
    /// more. When they run out, `<Esc>` ends a command that waits for more: Insert mode, the
    /// command line, a pending operator, or a question. Returns the keys not run because a
    /// command waits (for the clipboard, a file, or a job), to run once the wait is over, or
    /// because vied exits.
    pub(super) fn run_queued_now(&mut self, queued: VecDeque<Stuffed>) -> VecDeque<Stuffed> {
        let depth = self.typeahead.depth;
        let outer = std::mem::take(&mut self.typeahead);
        self.typeahead.stuffed = queued;
        self.normal_depth += 1;
        let typed = std::mem::replace(&mut self.key_typed, false);
        let mut escapes = 0;
        while self.exit.is_none() && !self.normal_blocked() {
            self.failed = false;
            let key = match self.next_input(true) {
                Input::Stuffed(key, depth) => {
                    self.typeahead.depth = depth;
                    key
                }
                Input::Mapped => {
                    self.after_mapping_key();
                    continue;
                }
                Input::Typed(_) | Input::Paste(_) => continue,
                // The end of the keys decides every mapping, so this does not happen.
                Input::Wait => break,
                // The command line is abandoned with `<C-c>`: an `<Esc>` that is not typed
                // would run it (Vim's vgetorpeek()).
                Input::None if self.waits_for_keys() && escapes < 3 => {
                    escapes += 1;
                    if self.mode == Mode::CommandLine {
                        KeyInput::ctrl('c')
                    } else {
                        KeyInput::key(Key::Esc)
                    }
                }
                Input::None => break,
            };
            self.process_key(key);
            self.after_mapping_key();
        }
        let rest = std::mem::replace(&mut self.typeahead, outer);
        self.typeahead.depth = depth;
        self.key_typed = typed;
        self.normal_depth -= 1;
        rest.stuffed
    }

    /// Ends a key run by [`Editor::run_queued_now`]: a failing command drops the keys left.
    fn after_mapping_key(&mut self) {
        if self.failed {
            self.typeahead.clear_stuffed();
            self.parser.reset();
        }
        self.after_key();
    }

    /// Returns `true` if a command waits for more keys.
    fn waits_for_keys(&self) -> bool {
        self.mode.is_insert()
            || matches!(self.mode, Mode::CommandLine | Mode::InsertNormal)
            || self.parser.is_pending()
            || self.prompt.is_some()
            || self.confirm.is_some()
    }

    pub(super) fn run_resume(&mut self, resume: Resume) {
        match resume {
            Resume::Command(command) => self.run_command(command),
            Resume::InsertRegister(name, how) => self.insert_register(name, how),
            Resume::Repeat(count) => self.repeat_last(count),
            Resume::Ex(line) => {
                self.run_ex(&line);
                self.after_command();
            }
            Resume::CommandLineRegister(name, literal) => {
                self.command_line_register(name, literal);
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // Dot repeat.
    // ---------------------------------------------------------------------------------------

    /// The record for `.` of a command about to run.
    pub(super) fn redo_record(&self, command: NormalCommand) -> RedoRecord {
        let visual = match command {
            NormalCommand::Operator {
                target: Target::Selection,
                ..
            }
            | NormalCommand::Action {
                action:
                    Action::VisualInsert
                    | Action::VisualAppend
                    | Action::VisualReplace(_)
                    | Action::VisualJoin { .. }
                    | Action::VisualPut { .. },
                ..
            } => self.visual_size(),
            _ => None,
        };
        RedoRecord {
            command,
            inserted: Vec::new(),
            visual,
            search: super::search::typed_search(&command).and_then(|_| self.search.typed.clone()),
        }
    }

    /// The clipboard selections that repeating `record` reads: the register a put uses, and
    /// registers inserted with `<C-r>` (`<C-r><C-r>`, `<C-r><C-o>`, `<C-r><C-p>`).
    fn clipboard_reads(&self, record: &RedoRecord) -> Vec<ClipboardSelection> {
        let mut reads = Vec::new();
        if let NormalCommand::Action {
            action: Action::Put(_) | Action::VisualPut { .. },
            register,
            ..
        } = record.command
            && let Some(selection) = super::clipboard_selection(self.put_register(register))
        {
            reads.push(selection);
        }
        let is_ctrl = |key: &KeyInput, c: char| key.modifiers().ctrl && key.code() == Key::Char(c);
        let mut keys = record.inserted.iter();
        while let Some(key) = keys.next() {
            if !is_ctrl(key, 'r') {
                continue;
            }
            let mut name = keys.next();
            while name.is_some_and(|k| is_ctrl(k, 'r') || is_ctrl(k, 'o') || is_ctrl(k, 'p')) {
                name = keys.next();
            }
            if let Some(selection) = name
                .and_then(|k| k.plain_char())
                .and_then(RegisterName::from_char)
                .and_then(super::clipboard_selection)
                && !reads.contains(&selection)
            {
                reads.push(selection);
            }
        }
        reads
    }

    /// `.` (`:help .`): repeats the last change; a count replaces the original one.
    pub(super) fn repeat_last(&mut self, count: Option<Count>) {
        let Some(mut record) = self.redo.clone() else {
            self.fail();
            return;
        };
        if self.repeating {
            // `.` inside a repeated change would repeat forever.
            self.fail();
            return;
        }
        // The keys of a change are run at once, so the clipboard text they read must be
        // there before they start (gap G5).
        for selection in self.clipboard_reads(&record) {
            if self.wait_for_clipboard(selection, Resume::Repeat(count)) {
                return;
            }
        }
        let mut command = record.command;
        if let Some(count) = count {
            command = with_count(command, count);
            record.command = command;
        }
        // `"1p...` puts "1, "2, "3 (`:help redo-register`).
        if let Some(next) = next_numbered(command) {
            command = next;
            record.command = next;
        }
        self.redo = Some(record.clone());
        self.repeating = true;
        if let Some(size) = record.visual {
            self.select_size(size);
        }
        self.search.typed.clone_from(&record.search);
        self.run_command(command);
        self.search.typed = None;
        if self.mode.is_insert() {
            for key in &record.inserted {
                self.insert_key(*key);
            }
            if self.mode.is_insert() {
                self.leave_insert(true);
            }
        }
        self.repeating = false;
    }

    // ---------------------------------------------------------------------------------------
    // Macros.
    // ---------------------------------------------------------------------------------------

    /// `q{register}`: starts recording typed keys.
    pub(super) fn start_recording(&mut self, register: RegisterName) {
        if !register.is_recordable() {
            self.fail();
            return;
        }
        self.recording = Some(Recording {
            register,
            keys: Vec::new(),
            last_len: 0,
            sensitive: false,
        });
        self.redraw = true;
    }

    /// `q` while recording: stores the keys typed, without the `q` itself.
    pub(super) fn stop_recording(&mut self) {
        let Some(mut recording) = self.recording.take() else {
            return;
        };
        let kept = recording
            .keys
            .len()
            .saturating_sub(recording.last_len.max(1));
        recording.keys.truncate(kept);
        let text = encode_keys(&recording.keys);
        self.registers
            .set_recording(recording.register, &text, recording.sensitive);
        self.redraw = true;
    }

    fn record_macro_keys(&mut self, keys: &[KeyInput]) {
        // What is typed at a hidden prompt (a password for `ssh`) never goes into a register.
        if self.command_line_hidden() {
            return;
        }
        let sensitive = self.in_skip_listed_buffer();
        if let Some(recording) = self.recording.as_mut() {
            recording.keys.extend_from_slice(keys);
            recording.last_len = keys.len();
            recording.sensitive |= sensitive;
        }
    }

    /// `@{register}` and `@@` (`:help @`): runs a register's text as typed keys.
    pub(super) fn execute_register(&mut self, register: Option<RegisterName>, count: usize) {
        let Some(name) = register.or(self.last_executed) else {
            self.error("E748: No previously used register");
            return;
        };
        let keys = if name == RegisterName::LastCommand {
            // `@:` repeats the last command line.
            let Some(value) = self.registers.get(name) else {
                self.error("E30: No previous command line");
                return;
            };
            let mut keys = vec![KeyInput::char(':')];
            keys.extend(value.text().chars().map(KeyInput::char));
            keys.push(KeyInput::key(Key::Enter));
            keys
        } else {
            let Some(value) = self.registers.get(name) else {
                self.fail();
                return;
            };
            let mut text = String::new();
            let n = value.lines().len();
            for (i, line) in value.lines().iter().enumerate() {
                text.push_str(line);
                if value.kind() == RegisterKind::Linewise || i + 1 < n {
                    text.push('\n');
                }
            }
            decode_keys(&text)
        };
        self.last_executed = Some(name);
        if keys.is_empty() {
            return;
        }
        // A macro that ends by running a macro reuses its depth, so that a recursive macro
        // that runs until a command fails is not cut short.
        let depth = self.typeahead.depth;
        let tail = self
            .typeahead
            .stuffed
            .front()
            .is_none_or(|s| s.depth < depth || depth == 0);
        let depth = if tail && depth > 0 {
            depth
        } else {
            depth.saturating_add(1)
        };
        if depth > MAX_MACRO_DEPTH {
            self.typeahead.clear_stuffed();
            self.error("E169: Command too recursive");
            return;
        }
        let total = keys.len().saturating_mul(count);
        if total.saturating_add(self.typeahead.stuffed.len()) > MAX_TYPEAHEAD {
            self.typeahead.clear_stuffed();
            self.error("E223: Recursive mapping");
            return;
        }
        // `@:` runs the command line as it was; a register's keys are mapped (Vim's
        // do_execreg()).
        let remap = if name == RegisterName::LastCommand {
            Remap::No
        } else {
            Remap::Yes
        };
        for _ in 0..count {
            self.typeahead.stuff_front(&keys, depth, remap);
        }
    }
}

fn with_count(command: NormalCommand, count: Count) -> NormalCommand {
    let count = Some(count);
    match command {
        NormalCommand::Operator {
            operator,
            register,
            target,
            force,
            ..
        } => NormalCommand::Operator {
            operator,
            register,
            count,
            target,
            force,
        },
        NormalCommand::Action {
            action, register, ..
        } => NormalCommand::Action {
            action,
            count,
            register,
        },
        NormalCommand::Motion { motion, .. } => NormalCommand::Motion { motion, count },
        NormalCommand::Scroll { scroll, .. } => NormalCommand::Scroll { scroll, count },
        NormalCommand::SelectObject { object, .. } => NormalCommand::SelectObject { object, count },
    }
}

/// The same command with the next numbered register, for `"1p` repeated with `.`.
fn next_numbered(command: NormalCommand) -> Option<NormalCommand> {
    match command {
        NormalCommand::Action {
            action: action @ Action::Put(_),
            count,
            register: Some(RegisterName::Numbered(n)),
        } if (1..9).contains(&n) => Some(NormalCommand::Action {
            action,
            count,
            register: Some(RegisterName::Numbered(n + 1)),
        }),
        _ => None,
    }
}

/// Encodes keys as register text, as Vim stores a recorded macro: characters as
/// themselves, control keys as control characters, and other keys in key notation between
/// noncharacter markers.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::editor::{decode_keys, encode_keys};
/// use vied::core::keymap::{parse_keys, NotationContext};
///
/// let keys = parse_keys("ihi<Esc><Up><C-a>", NotationContext::default())?;
/// let text = encode_keys(&keys);
/// assert!(text.starts_with("ihi\u{1b}"));
/// assert_eq!(decode_keys(&text), keys);
/// # Ok(())
/// # }
/// ```
#[must_use]
pub fn encode_keys(keys: &[KeyInput]) -> String {
    let mut text = String::new();
    for &key in keys {
        let m = key.modifiers();
        let plain = !m.alt && !m.super_key;
        match key.code() {
            Key::Char(c) if plain && !m.ctrl && c != KEY_START && c != KEY_END => text.push(c),
            Key::Char(c) if plain && m.ctrl => match control_char(c) {
                Some(code) => text.push(code),
                None => push_notation(&mut text, key),
            },
            Key::Enter if m.is_empty() => text.push('\r'),
            Key::Tab if m.is_empty() => text.push('\t'),
            Key::Esc if m.is_empty() => text.push('\x1b'),
            _ => push_notation(&mut text, key),
        }
    }
    text
}

fn push_notation(text: &mut String, key: KeyInput) {
    text.push(KEY_START);
    text.push_str(&format_keys(&[key]));
    text.push(KEY_END);
}

/// The control character for `<C-c>`, if it has one.
fn control_char(c: char) -> Option<char> {
    let upper = c.to_ascii_uppercase();
    match upper {
        '@'..='_' => Some(char::from(u8::try_from(upper).ok()? - b'@')),
        '?' => Some('\x7f'),
        _ => None,
    }
}

/// Decodes register text into keys (the inverse of [`encode_keys`]).
#[must_use]
pub fn decode_keys(text: &str) -> Vec<KeyInput> {
    let mut keys = Vec::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            KEY_START => {
                let notation: String = chars.by_ref().take_while(|&c| c != KEY_END).collect();
                if let Ok(parsed) = parse_keys(&notation, NotationContext::default()) {
                    keys.extend(parsed);
                }
            }
            '\r' => keys.push(KeyInput::key(Key::Enter)),
            '\t' => keys.push(KeyInput::key(Key::Tab)),
            '\x1b' => keys.push(KeyInput::key(Key::Esc)),
            '\x7f' => keys.push(KeyInput::ctrl('?')),
            '\0'..='\x1f' => {
                let letter = char::from(u8::try_from(u32::from(c)).unwrap_or(0) + b'@');
                keys.push(KeyInput::ctrl(letter.to_ascii_lowercase()));
            }
            c => keys.push(KeyInput::char(c)),
        }
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip_through_register_text() {
        let keys = parse_keys(
            "qa<C-a><C-v><Tab><CR><Esc><BS><Del><Up><F5><M-x><C-Left>\u{FDD0}x",
            NotationContext::default(),
        )
        .expect("valid notation");
        assert_eq!(decode_keys(&encode_keys(&keys)), keys);
    }

    #[test]
    fn control_keys_are_stored_as_control_characters() {
        let keys = parse_keys("dd<C-a><Esc><CR>", NotationContext::default()).expect("valid");
        assert_eq!(encode_keys(&keys), "dd\x01\x1b\r");
        // A line break in register text is <C-j>, as in Vim.
        assert_eq!(
            decode_keys("j\n"),
            vec![KeyInput::char('j'), KeyInput::ctrl('j')]
        );
    }
}
