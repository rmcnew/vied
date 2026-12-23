//! `:g`, `:v`, and `:normal` (`:help :global`, `:help :normal`, design §7.5).
//!
//! `:g` follows Vim's `ex_global()`: it first marks the lines on which a match of its
//! pattern starts (or, for `:v`, those on which none does), then runs its command on each
//! marked line that is still there. The marks move with the changes the commands make, as
//! Vim's line marks do: a deleted line, or one joined to the line above, loses its mark, and
//! new lines have none. The changes of the whole command form one undo step, messages wait
//! until it ends, and it stops at the first error.
//!
//! A command that waits for an answer (`:s///c`), for the system clipboard, for a shell
//! command (a filter), for a job (`:grep`), or for a `:cdo` that waits for a file pauses
//! `:g`, which goes on once the command has finished.
//!
//! # Commands that run commands
//!
//! `:g`, `:normal`, and `:cdo` run other commands, and each can run inside another, as in
//! Vim. Vim runs them to the end before it takes the next key; vied cannot, because reading
//! a file, writing one, running a job, and reading the system clipboard are done by the app
//! and answered later. So each running command is kept as a frame, numbered in the order
//! started (`frame_seq`): the innermost is the one with the highest number. When a command
//! waits, every frame stops where it is: `:g` before its next line, `:normal` with the keys
//! not run yet, `:cdo` before its next entry. Typed keys wait with them, except while a
//! question waits for its answer. When the wait ends, `resume_commands` goes on with the
//! innermost frame, then the one outside it once it ends, and so on. A frame whose code is
//! running further up the stack (`executing`) is left to that code.

use std::collections::VecDeque;

use crate::core::buffer::BufferId;
use crate::core::ex::substitute::{PatternSource, parse_global};
use crate::core::ex::{CommandId, ExError};
use crate::core::search::matching_lines;
use crate::core::text::{ByteCol, ChangeRecord, ChangeSet, LineIdx, Position};

use super::Editor;
use super::cmdhistory::HistoryKind;
use super::excmd::ExCall;
use super::repeat::{Stuffed, decode_keys, queue_keys};
use crate::core::keymap::KeyInput;

/// The deepest nesting of `:normal` commands (E192).
pub const MAX_NORMAL_DEPTH: usize = 100;

/// A `:normal` that is running its keys, or waits in them.
#[derive(Debug, Clone)]
pub(super) struct NormalRun {
    /// Its number among the commands that run commands (see the module documentation).
    seq: u64,
    /// Its code is running.
    executing: bool,
    keys: Vec<KeyInput>,
    remap: bool,
    /// The lines of the range still to come, `next..=last` (1-based), or `None` without a
    /// range: the keys run once where the cursor is.
    lines: Option<(usize, usize)>,
    /// The keys run once without a range.
    ran: bool,
    /// The keys of the current line not run yet: a command waits.
    rest: VecDeque<Stuffed>,
}

/// A `:g` that is running its command.
#[derive(Debug, Clone)]
pub(super) struct GlobalRun {
    /// Its number among the commands that run commands (see the module documentation).
    seq: u64,
    /// Its code is running.
    executing: bool,
    buffer: BufferId,
    /// The marked lines not visited yet, in ascending order, each stored as its line minus
    /// `offset`: a change before all of them moves them by changing `offset` alone, so that
    /// a command that changes its own line costs nothing here.
    marks: VecDeque<usize>,
    offset: isize,
    /// The command to run on each line (`:p` when empty).
    command: String,
    /// The number of lines before the command ran, for the message about lines added or
    /// removed.
    line_count: usize,
    /// A substitution moved the cursor: it goes to the first non-blank at the end.
    pub(super) need_beginline: bool,
    /// The lines the commands printed, shown together at the end.
    pub(super) output: Vec<String>,
}

impl GlobalRun {
    fn line(&self, stored: usize) -> usize {
        stored.saturating_add_signed(self.offset)
    }

    fn stored(&self, line: usize) -> usize {
        line.saturating_add_signed(-self.offset)
    }

    /// Takes the next marked line.
    fn next(&mut self) -> Option<LineIdx> {
        let stored = self.marks.pop_front()?;
        Some(LineIdx::new(self.line(stored)))
    }

    /// Moves the marks through a change of `buffer`.
    pub(super) fn map(&mut self, buffer: BufferId, change: &ChangeSet) {
        if buffer != self.buffer {
            return;
        }
        for record in change.records() {
            self.map_record(record);
        }
    }

    fn map_record(&mut self, record: &ChangeRecord) {
        let (Some(&front), Some(&back)) = (self.marks.front(), self.marks.back()) else {
            return;
        };
        let (front, back) = (self.line(front), self.line(back));
        let start = record.start.line.get();
        let old_end = record.old_end.line.get();
        let delta = signed(record.new_end.line.get()) - signed(old_end);
        if back < start {
            // Every mark lies before the change.
            return;
        }
        if front > old_end {
            // Every mark lies after the change: they all move alike.
            self.offset += delta;
            return;
        }
        if front >= start {
            // The change touches the first marks: map those, and move the rest alike.
            let mut touched = Vec::new();
            while let Some(&stored) = self.marks.front() {
                let line = self.line(stored);
                if line > old_end {
                    break;
                }
                self.marks.pop_front();
                touched.extend(map_marked_line(line, record));
            }
            self.offset += delta;
            for line in touched.into_iter().rev() {
                let stored = self.stored(line);
                self.marks.push_front(stored);
            }
            return;
        }
        // A change between marks: map each of them.
        let lines: Vec<usize> = self.marks.iter().map(|&s| self.line(s)).collect();
        self.offset = 0;
        self.marks = lines
            .into_iter()
            .filter_map(|line| map_marked_line(line, record))
            .collect();
    }
}

/// Moves the mark of `line` through one change, as Vim's line marks move: `None` if the line
/// was deleted or joined to the line above it.
fn map_marked_line(line: usize, record: &ChangeRecord) -> Option<usize> {
    let p = Position::new(LineIdx::new(line), ByteCol::ZERO);
    let (start, old_end, new_end) = (record.start, record.old_end, record.new_end);
    if p < start {
        return Some(line);
    }
    if p > old_end {
        let delta = signed(new_end.line.get()) - signed(old_end.line.get());
        return Some(line.saturating_add_signed(delta));
    }
    if start == old_end {
        // Text inserted at the start of the line, which keeps its mark.
        return Some(new_end.line.get());
    }
    if p == old_end {
        // The change ends where the line starts: the line survives if a line break still
        // comes before it.
        return (new_end.col == ByteCol::ZERO).then_some(new_end.line.get());
    }
    if p == start {
        // The change starts at the start of the line: only deleting whole lines removes it.
        let deleted = old_end.col == ByteCol::ZERO && new_end == start;
        return (!deleted).then_some(line);
    }
    // The line break before the line was replaced.
    None
}

fn signed(n: usize) -> isize {
    isize::try_from(n).unwrap_or(isize::MAX)
}

impl Editor {
    /// `:g`, `:g!`, and `:v`.
    pub(super) fn ex_global(&mut self, call: &ExCall) {
        let invert = call.id() == Some(CommandId::Vglobal) || call.command.bang;
        if self.global.is_some() && (call.line1 != 1 || call.line2 != self.line_count()) {
            self.ex_error(&ExError::GlobalRecursive);
            return;
        }
        let args = match parse_global(&call.command.args) {
            Ok(args) => args,
            Err(error) => {
                self.ex_error(&error);
                return;
            }
        };
        // A typed pattern goes into the search history (Vim's search_regcomp()).
        let typed = matches!(&args.pattern, PatternSource::Typed(p) if !p.is_empty());
        let found = match args.pattern {
            PatternSource::Typed(pattern) if !pattern.is_empty() => Some((pattern, false)),
            PatternSource::Typed(_) => self
                .search
                .last
                .as_ref()
                .map(|l| (l.pattern.clone(), l.no_smartcase)),
            PatternSource::LastSearch => self.search.search_pattern.clone(),
            PatternSource::LastSubstitute => {
                self.search.last_substitute.clone().map(|p| (p, false))
            }
        };
        let Some((pattern_text, no_smartcase)) = found else {
            self.ex_error(&ExError::NoPreviousPattern);
            return;
        };
        if typed {
            self.add_history(HistoryKind::Search, &pattern_text, None);
        }
        self.use_substitute_pattern(&pattern_text, no_smartcase, true);
        let pattern = match self
            .search
            .patterns
            .get(&pattern_text, self.case_rule(no_smartcase))
        {
            Ok(pattern) => pattern,
            Err(error) => {
                self.ex_error(&ExError::from(error));
                return;
            }
        };
        let first = call.first();
        let last = call.last();
        let id = self.window.buffer();
        let flag = self.interrupt.clone();
        let interrupted = move || {
            flag.as_ref()
                .is_some_and(|f| f.swap(false, std::sync::atomic::Ordering::SeqCst))
        };
        let Some(buf) = self.buffers.get(id) else {
            return;
        };
        let rope = buf.text();
        let text = self.search.texts.get(id, buf.revision(), rope);
        let (first, last) = if self.global.is_some() {
            // Inside `:g`, a `:g` without a range looks at the cursor line only.
            let line = self.window.cursor().line;
            (line, line)
        } else {
            (first, last)
        };
        let marked = matching_lines(text, rope, &pattern, first, last, invert, &interrupted);
        let (lines, interrupted) = match marked {
            Ok(marked) => marked,
            Err(error) => {
                self.ex_error(&ExError::from(error));
                return;
            }
        };
        let command = args.command;
        if self.global.is_some() {
            if !lines.is_empty() {
                self.run_global_command(&command, first);
            }
            return;
        }
        if interrupted {
            self.info("Interrupted");
            return;
        }
        if lines.is_empty() {
            self.info(if invert {
                format!("Pattern found in every line: {pattern_text}")
            } else {
                format!("Pattern not found: {pattern_text}")
            });
            return;
        }
        self.set_pcmark();
        self.search.totals = super::substitute::SubTotals::default();
        let seq = self.next_frame_seq();
        self.global = Some(Box::new(GlobalRun {
            seq,
            executing: false,
            buffer: id,
            marks: lines.into_iter().map(LineIdx::get).collect(),
            offset: 0,
            command,
            line_count: self.line_count(),
            need_beginline: false,
            output: Vec::new(),
        }));
        self.continue_global();
    }

    /// Runs the command of `:g` on the marked lines, until none is left, a command fails, or
    /// one waits; in that case it goes on once the command has finished.
    pub(super) fn continue_global(&mut self) {
        let Some(seq) = self.global.as_mut().map(|run| {
            run.executing = true;
            run.seq
        }) else {
            return;
        };
        self.run_global_lines(seq);
        if let Some(run) = self.global.as_mut().filter(|run| run.seq == seq) {
            run.executing = false;
        }
    }

    fn run_global_lines(&mut self, seq: u64) {
        loop {
            if self.global.as_ref().is_none_or(|run| run.seq != seq) {
                return;
            }
            if self.frames_wait() || self.innermost_frame().is_some_and(|f| f.seq != seq) {
                return;
            }
            if self.failed || self.exit.is_some() {
                self.end_global();
                return;
            }
            if self.take_interrupt() {
                self.search.totals.interrupted = true;
                self.end_global();
                return;
            }
            let buffer = self.window.buffer();
            let Some(run) = self.global.as_mut() else {
                return;
            };
            if run.buffer != buffer {
                // The command went to another buffer, whose lines are not marked.
                self.end_global();
                return;
            }
            let Some(line) = run.next() else {
                self.end_global();
                return;
            };
            let command = run.command.clone();
            self.run_global_command(&command, line);
        }
    }

    /// Runs a command of `:g` on `line` (Vim's `global_exe_one()`).
    fn run_global_command(&mut self, command: &str, line: LineIdx) {
        let line = line.min(LineIdx::new(self.line_count() - 1));
        self.window
            .set_cursor_keep_curswant(Position::new(line, ByteCol::ZERO));
        let command = if command.trim().is_empty() {
            "p"
        } else {
            command
        };
        self.run_ex(command);
    }

    /// Ends `:g`: the cursor, the lines printed, and the message about the substitutions
    /// made or the lines added or removed (Vim's `global_exe()`).
    pub(super) fn end_global(&mut self) {
        let Some(run) = self.global.take() else {
            return;
        };
        if run.need_beginline {
            let line = self.window.cursor().line;
            self.put_cursor_on_line(line, true);
        }
        self.clamp_cursor();
        let failed = self.failed;
        self.show_output(run.output);
        if !self.substitute_message(false) && self.window.buffer() == run.buffer {
            let now = self.line_count();
            if now >= run.line_count {
                self.report_lines(now - run.line_count, "more line", "more lines");
            } else {
                self.report_lines(run.line_count - now, "line less", "fewer lines");
            }
        }
        if self.search.totals.interrupted && !failed {
            self.error("Interrupted");
        }
        self.failed |= failed;
        self.scroll_to_cursor();
        self.redraw = true;
    }

    // ---------------------------------------------------------------------------------------
    // `:normal`.
    // ---------------------------------------------------------------------------------------

    /// `:norm[al][!] {commands}`: runs the keys as Normal-mode commands, on each line of the
    /// range if one is given, with mappings unless `!` is given (`:help :normal`).
    pub(super) fn ex_normal(&mut self, call: &ExCall) {
        let args = &call.command.args;
        if args.is_empty() {
            self.ex_error(&ExError::ArgumentRequired);
            return;
        }
        if self.normal_depth >= MAX_NORMAL_DEPTH {
            self.error("E192: Recursive use of :normal too deep");
            return;
        }
        let seq = self.next_frame_seq();
        self.normal_runs.push(NormalRun {
            seq,
            executing: false,
            keys: decode_keys(args),
            // `:normal!` does not use mappings.
            remap: !call.command.bang,
            lines: (call.addr_count > 0).then_some((call.line1.max(1), call.line2)),
            ran: false,
            rest: VecDeque::new(),
        });
        self.continue_normal();
    }

    /// Runs the innermost `:normal` command until it has run on every line of its range or
    /// a command in it waits (for the clipboard, a file, or a job); then it goes on once the
    /// wait is over (finding M-5), with the keys of the line that waited, before any key
    /// queued after the command. A failure inside `:normal` ends its own keys, not the
    /// command.
    pub(super) fn continue_normal(&mut self) {
        let Some(seq) = self.normal_runs.last_mut().map(|run| {
            run.executing = true;
            run.seq
        }) else {
            return;
        };
        self.run_normal_lines(seq);
        if let Some(run) = self.normal_runs.iter_mut().find(|run| run.seq == seq) {
            run.executing = false;
        }
    }

    fn run_normal_lines(&mut self, seq: u64) {
        loop {
            if self.normal_blocked() || self.innermost_frame().is_some_and(|f| f.seq != seq) {
                return;
            }
            let Some(top) = self.normal_runs.iter().rposition(|run| run.seq == seq) else {
                return;
            };
            let ranged = self.normal_runs.get(top).is_some_and(|r| r.lines.is_some());
            let stop = self.exit.is_some() || (ranged && self.take_interrupt());
            let depth = self.typeahead.depth;
            // A command that waited failed: as an error does in Vim, it drops the keys of
            // its line that are left, and the next line goes on.
            let failed = std::mem::take(&mut self.failed);
            let Some(run) = self.normal_runs.get_mut(top) else {
                return;
            };
            if failed {
                run.rest.clear();
            }
            let (queued, line) = if !run.rest.is_empty() {
                (std::mem::take(&mut run.rest), None)
            } else {
                let line = match &mut run.lines {
                    _ if stop => None,
                    None if run.ran => None,
                    None => Some(None),
                    Some((next, last)) if *next <= *last => {
                        *next += 1;
                        Some(Some(*next - 1))
                    }
                    Some(_) => None,
                };
                run.ran = true;
                let Some(line) = line else {
                    self.normal_runs.remove(top);
                    return;
                };
                (queue_keys(&run.keys, depth, run.remap), line)
            };
            if let Some(line) = line {
                // The lines are those of the range as given, as in Vim, kept on the text.
                let line = LineIdx::new(line.min(self.line_count()) - 1);
                self.window
                    .set_cursor_keep_curswant(Position::new(line, ByteCol::ZERO));
            }
            let rest = self.run_queued_now(queued);
            self.failed = false;
            if self.exit.is_none() && self.normal_blocked() {
                if let Some(run) = self.normal_runs.iter_mut().find(|run| run.seq == seq) {
                    run.rest = rest;
                }
                return;
            }
            // vied exits: what is left goes back, as with any key not run.
            self.typeahead.unrun(rest);
        }
    }

    // ---------------------------------------------------------------------------------------
    // Commands that run commands (see the module documentation).
    // ---------------------------------------------------------------------------------------

    /// Numbers a new `:g`, `:normal`, `:cdo`, or rest of a line.
    pub(super) fn next_frame_seq(&mut self) -> u64 {
        self.frame_seq = self.frame_seq.wrapping_add(1);
        self.frame_seq
    }

    /// The innermost `:g`, `:normal`, or `:cdo` that runs: the one started last.
    pub(super) fn innermost_frame(&self) -> Option<Frame> {
        let global = self.global.as_deref().map(|run| Frame {
            kind: FrameKind::Global,
            seq: run.seq,
            executing: run.executing,
        });
        let normal = self.normal_runs.last().map(|run| Frame {
            kind: FrameKind::Normal,
            seq: run.seq,
            executing: run.executing,
        });
        let list = self.list_runs.last().map(|run| Frame {
            kind: FrameKind::List,
            seq: run.seq,
            executing: run.executing,
        });
        let line = self.line_runs.last().map(|run| Frame {
            kind: FrameKind::Line,
            seq: run.seq,
            executing: false,
        });
        [global, normal, list, line]
            .into_iter()
            .flatten()
            .max_by_key(|frame| frame.seq)
    }

    /// Returns `true` while a `:g`, `:normal`, `:cdo`, or rest of a line runs.
    pub(super) fn in_frame(&self) -> bool {
        self.global.is_some()
            || self.normal_depth > 0
            || !self.normal_runs.is_empty()
            || !self.list_runs.is_empty()
            || !self.line_runs.is_empty()
    }

    /// Returns `true` while a command waits for something other than the next command: an
    /// answer, the clipboard, a shell command, or a job.
    pub(super) fn command_waits(&self) -> bool {
        self.prompt.is_some()
            || self.confirm.is_some()
            || self.clipboard_wait.is_some()
            || self.shell_running()
            || self.waiting_job.is_some()
    }

    /// Returns `true` while the commands of a frame cannot go on: a command waits
    /// ([`Editor::command_waits`]), or a file is being written, or the window's file read.
    /// Vim does both before it runs the next command.
    pub(super) fn frames_wait(&self) -> bool {
        self.command_waits() || self.pending_write.is_some() || self.reading_window_file()
    }

    /// Returns `true` while commands that run commands wait for a job, a write, or a read:
    /// typed keys wait with them.
    pub(super) fn commands_hold_input(&self) -> bool {
        self.waiting_job.is_some()
            || self.list_run_waiting()
            || (self.in_frame() && (self.pending_write.is_some() || self.reading_window_file()))
    }

    /// Returns `true` while the keys of a `:normal` must wait: a command in them waits for
    /// the clipboard, a shell command, a job, a write, or a read. A question does not stop
    /// them: the keys that follow answer it, as in Vim.
    pub(super) fn normal_blocked(&self) -> bool {
        self.clipboard_wait.is_some() || self.shell_running() || self.commands_hold_input()
    }

    /// Goes on with the `:g`, `:normal`, `:cdo`, and rests of lines that waited, the
    /// innermost first, until one waits again or none is left.
    pub(super) fn resume_commands(&mut self) {
        while self.exit.is_none() && !self.frames_wait() {
            let Some(frame) = self.innermost_frame() else {
                return;
            };
            if frame.executing {
                return;
            }
            match frame.kind {
                FrameKind::Global => self.continue_global(),
                FrameKind::Normal => self.continue_normal(),
                FrameKind::List => self.continue_list_run(),
                FrameKind::Line => self.continue_line(),
            }
            if self.innermost_frame().is_some_and(|f| f.seq == frame.seq) {
                return;
            }
        }
    }

    /// After a wait that ended outside a key: a command that failed ends the macro or
    /// mapping that ran it, and the keys typed meanwhile run.
    pub(super) fn after_commands_resumed(&mut self) {
        if self.failed && self.typeahead.has_stuffed() {
            self.typeahead.clear_stuffed();
            self.parser.reset();
        }
        if !self.holds_input() {
            self.run_typeahead();
        }
    }

    /// Runs the rest of the innermost line whose command waited, unless that command
    /// failed: an error ends the line, as in Vim.
    fn continue_line(&mut self) {
        let Some(run) = self.line_runs.pop() else {
            return;
        };
        if !self.failed {
            self.run_ex(&run.rest);
        }
    }

    /// After a command of a line ran: if it started a write, a read of the window's file, a
    /// job, or commands that wait, the rest of the line waits for them as a frame, and the
    /// job is one that commands wait for. Returns `true` if it does.
    pub(super) fn line_waits(&mut self, before: LineMarks, rest: &str) -> bool {
        let job = self.started_job.take();
        let waits = (!before.writing && self.pending_write.is_some())
            || (!before.reading && self.reading_window_file())
            || job.is_some()
            || self.shell_running()
            || self.innermost_frame().is_some_and(|f| f.seq > before.seq);
        if !waits {
            return false;
        }
        if self.waiting_job.is_none() {
            self.waiting_job = job;
        }
        let seq = self.next_frame_seq();
        self.line_runs.push(LineRun {
            seq,
            rest: rest.to_string(),
        });
        true
    }

    /// What may start while a command of a line runs, before it runs (see
    /// [`Editor::line_waits`]).
    pub(super) fn line_marks(&mut self) -> LineMarks {
        self.started_job = None;
        LineMarks {
            writing: self.pending_write.is_some(),
            reading: self.reading_window_file(),
            seq: self.frame_seq,
        }
    }

    /// Drops every `:g`, `:normal`, `:cdo`, and rest of a line that runs (`CTRL-C`).
    pub(super) fn abandon_commands(&mut self) {
        self.list_runs.clear();
        self.normal_runs.clear();
        self.line_runs.clear();
        if self.global.is_some() {
            self.search.totals.interrupted = true;
            self.end_global();
        }
    }

    /// A typed `CTRL-C` that a command read as an answer (at an `:s///c` question or after
    /// `:!`) ends every `:g`, `:normal`, and `:cdo` that runs, as Vim's `got_int` does.
    pub(super) fn interrupt_frames(&mut self) {
        if self.in_frame() {
            let global = self.global.is_some();
            self.abandon_commands();
            if !global {
                // `:g` says so as it ends.
                self.error("Interrupted");
            }
        }
    }

    /// `CTRL-C` while commands wait for a job, a file, or a write: the job is stopped, the
    /// commands are dropped, and so are the keys typed meanwhile.
    pub(super) fn interrupt_commands(&mut self) {
        if let Some(id) = self.waiting_job.take() {
            self.stop_waited_job(id);
        }
        self.abandon_commands();
        self.typeahead.clear();
        self.parser.reset();
        self.info("Interrupted");
    }
}

/// What kind of command a frame is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FrameKind {
    Global,
    Normal,
    List,
    /// The rest of a command line.
    Line,
}

/// The rest of a command line, after `|`, whose command waits for a write, a read, a job,
/// or commands that wait: Vim runs the next command only once the one before has finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LineRun {
    /// Its number among the frames (see the module documentation).
    seq: u64,
    rest: String,
}

/// What was going on before a command of a line ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LineMarks {
    writing: bool,
    reading: bool,
    seq: u64,
}

/// A `:g`, `:normal`, or `:cdo` that runs (see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Frame {
    pub(super) kind: FrameKind,
    pub(super) seq: u64,
    pub(super) executing: bool,
}

#[cfg(test)]
mod tests {
    use super::super::tests::{editor_with, keys, message_text};
    use super::*;
    use crate::core::buffer::Fingerprint;
    use crate::core::editor::{ClipboardAccess, EditorConfig, Effect};
    use crate::core::event::{
        ClipboardSelection, ClipboardText, Event, ServiceMessage, WriteFailure, WriteRequest,
        WrittenFile,
    };
    use crate::core::text::{ByteIdx, Edit, Text, Transaction};

    fn write_request(effects: &[Effect]) -> Option<WriteRequest> {
        effects.iter().find_map(|e| match e {
            Effect::WriteFile(request) => Some((**request).clone()),
            _ => None,
        })
    }

    fn written(
        editor: &mut Editor,
        request: &WriteRequest,
        result: Result<WrittenFile, WriteFailure>,
    ) -> Vec<Effect> {
        editor.handle(Event::Service(ServiceMessage::FileWritten {
            buffer: request.buffer,
            revision: request.revision,
            location: request.location.clone(),
            result,
        }))
    }

    fn ok_write() -> Result<WrittenFile, WriteFailure> {
        Ok(WrittenFile {
            fingerprint: Fingerprint::default(),
            bytes: 1,
            created: false,
            read_only: false,
        })
    }

    #[test]
    fn the_rest_of_a_line_waits_for_a_write() {
        // Review finding H-1: `:w | q` quit before the write had ended (E37), and the
        // commands after a write ran while it was being written.
        let (mut editor, _) = editor_with("a\nb", 80, 24);
        keys(&mut editor, "x");
        let effects = keys(&mut editor, ":w | 2s/b/B/ | q<CR>");
        let request = write_request(&effects).expect("a write");
        assert_eq!(contents(&editor), "\nb", ":s waits");
        assert!(
            editor.holds_input(),
            "typed keys wait with the rest of the line"
        );
        let _ = written(&mut editor, &request, ok_write());
        assert_eq!(contents(&editor), "\nB", ":s ran once the write had ended");
        assert!(message_text(&editor).contains("No write since last change"));
        assert!(
            editor.exit.is_none(),
            "the change made after the write stops :q"
        );
        // Without a change after the write, the line quits.
        let (mut editor, _) = editor_with("a\nb", 80, 24);
        keys(&mut editor, "x");
        let effects = keys(&mut editor, ":w | q<CR>");
        let request = write_request(&effects).expect("a write");
        assert!(editor.exit.is_none(), ":q waits for the write");
        let _ = written(&mut editor, &request, ok_write());
        assert!(editor.exit.is_some(), ":q ran once the write had ended");
    }

    #[test]
    fn a_failed_write_drops_the_rest_of_its_line() {
        let (mut editor, _) = editor_with("a\nb", 80, 24);
        keys(&mut editor, "x");
        let effects = keys(&mut editor, ":w | q<CR>");
        let request = write_request(&effects).expect("a write");
        let failure = Err(WriteFailure::StorageFull {
            detail: "disk full".to_string(),
        });
        let _ = written(&mut editor, &request, failure);
        assert!(editor.exit.is_none(), "an error ends the line");
        assert!(editor.line_runs.is_empty() && !editor.holds_input());
    }

    fn contents(editor: &Editor) -> String {
        editor
            .current_buffer()
            .map(|b| b.text().contents())
            .unwrap_or_default()
    }

    /// Applies one edit to `text` and returns its change record.
    fn record(text: &str, range: std::ops::Range<usize>, new: &str) -> ChangeRecord {
        let mut rope = Text::from(text);
        let edit = Edit::new(ByteIdx::new(range.start)..ByteIdx::new(range.end), new);
        let change = rope
            .apply(&Transaction::single(edit))
            .expect("a valid edit");
        *change.records().first().expect("one record")
    }

    #[test]
    fn marks_move_as_vim_line_marks_do() {
        let text = "aa\nbb\ncc\ndd";
        // Deleting line 2 as a whole: its mark goes, the lines after move up.
        let r = record(text, 3..6, "");
        assert_eq!(map_marked_line(0, &r), Some(0));
        assert_eq!(map_marked_line(1, &r), None);
        assert_eq!(map_marked_line(2, &r), Some(1));
        assert_eq!(map_marked_line(3, &r), Some(2));
        // Joining lines 1 and 2: line 2 goes; line 1 keeps its mark.
        let r = record(text, 2..3, " ");
        assert_eq!(map_marked_line(0, &r), Some(0));
        assert_eq!(map_marked_line(1, &r), None);
        assert_eq!(map_marked_line(2, &r), Some(1));
        // Splitting line 1: the new line has no mark; the lines after move down.
        let r = record(text, 1..1, "\n");
        assert_eq!(map_marked_line(0, &r), Some(0));
        assert_eq!(map_marked_line(1, &r), Some(2));
        // Lines inserted above a line move it.
        let r = record(text, 3..3, "new\n");
        assert_eq!(map_marked_line(1, &r), Some(2));
        // A change inside a line keeps every mark.
        let r = record(text, 4..5, "xyz");
        assert_eq!(map_marked_line(1, &r), Some(1));
        assert_eq!(map_marked_line(3, &r), Some(3));
    }

    #[test]
    fn a_run_moves_its_marks_through_changes() {
        let (editor, buffer) = editor_with("a\nb\nc\nd\ne", 40, 10);
        let mut run = GlobalRun {
            seq: 1,
            executing: false,
            buffer,
            marks: [1, 2, 4].into_iter().collect(),
            offset: 0,
            command: String::new(),
            line_count: 5,
            need_beginline: false,
            output: Vec::new(),
        };
        drop(editor);
        // Deleting line 0 moves every mark up by changing the offset alone.
        run.map_record(&record("a\nb\nc\nd\ne", 0..2, ""));
        assert_eq!(run.offset, -1);
        assert_eq!(run.next(), Some(LineIdx::new(0)));
        // Deleting the next marked line (now line 1) drops its mark.
        run.map_record(&record("b\nc\nd\ne", 2..4, ""));
        assert_eq!(run.next(), Some(LineIdx::new(2)));
        assert_eq!(run.next(), None);
    }

    #[test]
    fn a_change_between_marks_maps_each() {
        let (_, buffer) = editor_with("", 40, 10);
        let mut run = GlobalRun {
            seq: 1,
            executing: false,
            buffer,
            marks: [0, 2, 4].into_iter().collect(),
            offset: 0,
            command: String::new(),
            line_count: 5,
            need_beginline: false,
            output: Vec::new(),
        };
        // Two lines inserted before line 3.
        run.map_record(&record("a\nb\nc\nd\ne", 6..6, "x\ny\n"));
        let lines: Vec<usize> = std::iter::from_fn(|| run.next().map(LineIdx::get)).collect();
        assert_eq!(lines, [0, 2, 6]);
    }

    #[test]
    fn printed_lines_are_shown_together() {
        let (mut editor, _) = editor_with("xa\nb\nxc\nxd", 40, 10);
        let _ = keys(&mut editor, ":g/x/p<CR>");
        let output = editor.output().expect("the lines are listed");
        assert_eq!(output.lines().collect::<Vec<_>>(), ["xa", "xc", "xd"]);
    }

    #[test]
    fn g_reports_lines_removed_once() {
        let (mut editor, _) = editor_with("x\nx\nx\na", 40, 10);
        let _ = keys(&mut editor, ":g/x/d<CR>");
        assert_eq!(contents(&editor), "a");
        assert_eq!(
            editor.message().map(|m| m.text().to_string()).as_deref(),
            Some("3 fewer lines")
        );
    }

    #[test]
    fn nested_normal_stops_at_its_depth_limit() {
        let (mut editor, _) = editor_with("a", 40, 10);
        // Register q runs `:normal @q` again: each level nests one deeper.
        let q = crate::core::registers::RegisterName::from_char('q').expect("a register");
        editor.registers.set_recording(q, ":normal @q\r", false);
        editor.run_ex("normal @q");
        assert_eq!(editor.normal_depth, 0, "every level ended");
        assert!(
            editor
                .message_history
                .texts()
                .any(|m| m == "E192: Recursive use of :normal too deep")
        );
    }

    fn clipboard_editor(text: &str) -> Editor {
        let config = EditorConfig {
            clipboard: ClipboardAccess::ReadWrite,
            ..EditorConfig::default()
        };
        super::super::tests::editor_with_config(text, config).0
    }

    fn clipboard_text(editor: &mut Editor, request: u64, text: &str) {
        let _ = editor.handle(Event::Service(ServiceMessage::ClipboardText {
            selection: ClipboardSelection::Clipboard,
            request,
            text: Some(ClipboardText::new(text.to_string())),
        }));
    }

    #[test]
    fn normal_keys_wait_for_the_clipboard_and_go_on() {
        // `"+p` waits for the text: the rest of the keys stay queued behind it.
        let mut editor = clipboard_editor("abc");
        editor.run_ex("normal \"+px");
        assert_eq!(contents(&editor), "abc");
        clipboard_text(&mut editor, 1, "XY");
        assert_eq!(contents(&editor), "aXbc", "the put, then the x");
    }

    #[test]
    fn a_normal_range_goes_on_after_the_clipboard_in_order() {
        // Finding M-5: the lines after the one that waited were dropped.
        let mut editor = clipboard_editor("ab\ncd\nef");
        editor.run_ex("1,2normal \"+pA!");
        assert_eq!(contents(&editor), "ab\ncd\nef");
        clipboard_text(&mut editor, 1, "X");
        assert_eq!(contents(&editor), "aXb!\ncXd!\nef");
        assert!(editor.normal_runs.is_empty());

        // Keys after the command, here those of the mapping, wait for every line.
        let mut editor = clipboard_editor("ab\ncd\nef");
        editor.run_ex("nnoremap Q :1,2normal \"+pA!<CR>ggdd");
        let _ = keys(&mut editor, "Q");
        clipboard_text(&mut editor, 1, "X");
        assert_eq!(contents(&editor), "cXd!\nef");

        // `:g` goes on once `:normal` has run all its keys on the line.
        let mut editor = clipboard_editor("xa\nb\nxc");
        let _ = keys(&mut editor, ":g/x/normal \"+pA!<CR>");
        clipboard_text(&mut editor, 1, "X");
        assert_eq!(contents(&editor), "xXa!\nb\nxXc!");

        // `CTRL-C` drops the rest.
        let mut editor = clipboard_editor("ab\ncd");
        editor.run_ex("%normal \"+pA!");
        let _ = keys(&mut editor, "<C-c>");
        assert!(editor.normal_runs.is_empty());
        clipboard_text(&mut editor, 1, "X");
        assert_eq!(contents(&editor), "ab\ncd");
    }

    #[test]
    fn global_waits_for_the_clipboard_and_goes_on() {
        let mut editor = clipboard_editor("xa\nb\nxc");
        let _ = keys(&mut editor, ":g/x/put +<CR>");
        assert!(editor.global.is_some());
        clipboard_text(&mut editor, 1, "P");
        // The clipboard is read once for the whole command.
        assert_eq!(contents(&editor), "xa\nP\nb\nxc\nP");
        assert!(editor.global.is_none());
        let _ = keys(&mut editor, "u");
        assert_eq!(contents(&editor), "xa\nb\nxc", "one undo step");
    }
}
