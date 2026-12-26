//! Shell commands and filters (plan M2.10, design §7.6, `:help :!`, `:help filter`).
//!
//! The core describes a command as a [`ShellJob`] and the app runs it: with the terminal
//! handed over (`:!`, `:shell`, `K`), or with its input and output captured (filters, `:r !`,
//! `:w !`). While a command runs, typed keys wait, as they do in Vim, which runs it before it
//! takes another key; `CTRL-C` stops a captured command. Afterwards guru checks whether files
//! changed (`:checktime`). Inside `:g`, `:normal`, and `:cdo`, the command waits as any
//! command does that the app answers (see the `global` module), and they go on once it has
//! ended.
//!
//! `%` and `#` in a command are replaced by file names quoted for the shell (design §6.8): a
//! name with spaces or shell characters stays one word and cannot run anything. Vim inserts
//! them as they are.

use crate::core::buffer::{BufferId, Revision};
use crate::core::edit::{Count, Operator};
use crate::core::event::{Effect, ShellJob, ShellMode, ShellOutcome, prompt_ignores};
use crate::core::keymap::{Key, KeyInput};
use crate::core::location::{EnvId, EnvPath, Location};
use crate::core::options::{OptionId, OptionValue};
use crate::core::text::{ByteCol, ByteIdx, Edit, LineIdx, Position, Text};

use super::excmd::ExCall;
use super::operator::Region;
use super::repeat::Remap;
use super::{Editor, MessageKind};

/// The default limit on the output of a captured command (design G28), in bytes.
pub const DEFAULT_OUTPUT_LIMIT: usize = 64 << 20;

/// A shell command that is running; keys wait until it ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ShellWait {
    id: u64,
    purpose: ShellPurpose,
    /// `CTRL-C` stopped it: its output is not used.
    cancelled: bool,
}

/// What the output of a shell command is for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ShellPurpose {
    /// `:!`, `:shell`, `K`: the command had the terminal.
    Terminal,
    /// `:{range}!`: the output replaces lines `first..=last` (1-based).
    Filter {
        buffer: BufferId,
        first: usize,
        last: usize,
        revision: Revision,
    },
    /// `:r !`: the output goes below line `below` (1-based; 0 is above the first).
    Read {
        buffer: BufferId,
        below: usize,
        revision: Revision,
    },
    /// `:w !`: the output is shown.
    Write,
    /// An agent's sign-in in the terminal (design §16.2): the session opens again once it
    /// has ended.
    AgentAuth {
        session: crate::core::agent::protocol::SessionId,
        method: String,
    },
}

/// What `:shell` runs on a remote machine, with `sh -c`: the user's login shell.
pub(super) const REMOTE_LOGIN_SHELL: &str = "exec \"${SHELL:-sh}\" -l";

impl Editor {
    /// Where shell commands and jobs run: in the working directory, in its environment, which
    /// may be remote (design §10.1); without one, in the environment of the current buffer's
    /// file.
    pub(super) fn command_place(&self) -> (EnvId, Option<EnvPath>) {
        match self.current_dir() {
            Some(dir) => (dir.env.clone(), Some(dir.path.clone())),
            None => (
                self.current_buffer()
                    .and_then(|b| b.location())
                    .map_or(EnvId::Local, |l| l.env.clone()),
                None,
            ),
        }
    }

    /// The shell that runs commands in `env`: 'shell' on the local machine; `sh` elsewhere,
    /// since 'shell' names a local program and every POSIX system has `sh` (design §10.1).
    pub(super) fn shell_for(&self, env: &EnvId) -> String {
        if env.is_local() {
            self.string_option(OptionId::Shell)
        } else {
            "sh".to_string()
        }
    }

    /// Returns `true` while a shell command runs.
    pub(super) fn shell_running(&self) -> bool {
        self.shell_job.is_some()
    }

    /// The value of a string option in the current window and buffer.
    pub(super) fn string_option(&self, id: OptionId) -> String {
        match self.options.get(id, self.option_context()) {
            OptionValue::String(s) => s,
            other => other.to_string(),
        }
    }

    /// Asks the app to run `command` with 'shell' (or the shell itself), connected as `mode`.
    fn start_shell(&mut self, command: Option<String>, mode: ShellMode, purpose: ShellPurpose) {
        if self.shell_job.is_some() {
            self.error("guru: a shell command is already running");
            return;
        }
        let mode = match mode {
            ShellMode::Terminal { prompt: true } if self.queued_key_answers_prompt() => {
                ShellMode::Terminal { prompt: false }
            }
            mode => mode,
        };
        let id = self.next_shell_id;
        self.next_shell_id = self.next_shell_id.wrapping_add(1);
        let (env, cwd) = self.command_place();
        // `:shell` on a remote machine starts the user's login shell there.
        let command = match command {
            None if !env.is_local() => Some(REMOTE_LOGIN_SHELL.to_string()),
            command => command,
        };
        let job = ShellJob {
            id,
            shell: self.shell_for(&env),
            env,
            cwd,
            command,
            mode,
            environment: Vec::new(),
        };
        self.effects.push(Effect::RunShell(Box::new(job)));
        self.shell_job = Some(ShellWait {
            id,
            purpose,
            cancelled: false,
        });
        self.redraw = true;
    }

    /// Vim's "Press ENTER" prompt (`wait_return()`) reads the next key queued, and waits for
    /// a typed one only when none is: a key from a macro or a mapping, or typed ahead; inside
    /// `:normal`, the next of its keys, or the `<Esc>` that ends them when none is left, so
    /// that it never waits there. The keys that the prompt ignores ([`prompt_ignores`]) are
    /// used up and do nothing, and a key that ends the prompt ([`ends_prompt`]) is used up,
    /// as the prompt would use them; any other key is left for the next command. Returns
    /// `true` if a queued key answers the prompt, which the app then does not show.
    fn queued_key_answers_prompt(&mut self) -> bool {
        while self.typeahead.peek_key().is_some_and(prompt_ignores) {
            let _ = self.typeahead.next();
        }
        if self.typeahead.is_empty() {
            // The `<Esc>` that Vim gives the prompt is then run by `:normal`, which ends.
            return self.normal_depth > 0;
        }
        if self.typeahead.peek_key().is_some_and(ends_prompt) {
            let _ = self.typeahead.next();
        }
        true
    }

    /// A captured command: standard error goes with standard output, as Vim's 'shellredir'
    /// sends it, and `input` (if any) is its standard input.
    fn captured(&self, command: &str, input: Option<String>) -> (String, ShellMode) {
        (
            format!("({command}) 2>&1"),
            ShellMode::Captured {
                input,
                limit: self.shell_output_limit,
            },
        )
    }

    /// The command of `:!`, `:r !`, and `:w !`, as Vim's `do_bang()` builds it: `%` and `#`
    /// are file names quoted for the shell, `!` is the previous command (`:!!` starts with
    /// it), and `\%`, `\#`, and `\!` are the characters themselves. The result becomes the
    /// previous command.
    pub(super) fn bang_command(&mut self, args: &str, bang: bool) -> Result<String, ()> {
        let expanded = self.expand_special(args, true)?;
        let mut out = String::with_capacity(expanded.len());
        if bang {
            out.push_str(self.previous_bang()?.as_str());
        }
        let mut chars = expanded.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' if chars.peek() == Some(&'!') => {
                    out.push('!');
                    chars.next();
                }
                '!' => out.push_str(self.previous_bang()?.as_str()),
                c => out.push(c),
            }
        }
        self.last_bang = Some(out.clone());
        Ok(out)
    }

    fn previous_bang(&mut self) -> Result<String, ()> {
        match &self.last_bang {
            Some(previous) => Ok(previous.clone()),
            None => {
                self.error("E34: No previous command");
                Err(())
            }
        }
    }

    /// `:!{cmd}` and `:{range}!{filter}` (`:help :!`, `:help :range!`).
    pub(super) fn ex_bang(&mut self, call: &ExCall) {
        let Ok(command) = self.bang_command(&call.command.args, call.command.bang) else {
            return;
        };
        if call.addr_count == 0 {
            self.start_shell(
                Some(command),
                ShellMode::Terminal { prompt: true },
                ShellPurpose::Terminal,
            );
            return;
        }
        let first = call.line1.max(1);
        let last = call.line2.max(first);
        self.filter_lines(first, last, &command);
    }

    /// Runs lines `first..=last` (1-based) through `command`.
    pub(super) fn filter_lines(&mut self, first: usize, last: usize, command: &str) {
        if !self.check_modifiable() {
            return;
        }
        let Some(buf) = self.current_buffer() else {
            return;
        };
        let (buffer, revision) = (self.window.buffer(), buf.revision());
        let input = self.lines_text(first, last);
        let (command, mode) = self.captured(command, Some(input));
        self.start_shell(
            Some(command),
            mode,
            ShellPurpose::Filter {
                buffer,
                first,
                last,
                revision,
            },
        );
    }

    /// Lines `first..=last` (1-based), each followed by a line break.
    fn lines_text(&self, first: usize, last: usize) -> String {
        let mut input = String::new();
        if let Some(text) = self.text() {
            for line in first..=last {
                if let Some(slice) = text.line(LineIdx::new(line - 1)) {
                    input.extend(slice.chunks());
                    input.push('\n');
                }
            }
        }
        input
    }

    /// `:r !{cmd}` (`:help :r!`).
    pub(super) fn ex_read_command(&mut self, call: &ExCall) {
        if !self.check_modifiable() {
            return;
        }
        let Ok(command) = self.bang_command(&call.command.args, false) else {
            return;
        };
        let Some(buf) = self.current_buffer() else {
            return;
        };
        let (buffer, revision) = (self.window.buffer(), buf.revision());
        let below = call.line2;
        let (command, mode) = self.captured(&command, None);
        self.start_shell(
            Some(command),
            mode,
            ShellPurpose::Read {
                buffer,
                below,
                revision,
            },
        );
    }

    /// `:[range]w !{cmd}` (`:help :w_c`): the lines are the command's input, and its output
    /// is shown.
    pub(super) fn ex_write_command(&mut self, call: &ExCall) {
        let Ok(command) = self.bang_command(&call.command.args, false) else {
            return;
        };
        let first = call.line1.max(1);
        let last = call.line2.max(first);
        let input = self.lines_text(first, last);
        let (command, mode) = self.captured(&command, Some(input));
        self.start_shell(Some(command), mode, ShellPurpose::Write);
    }

    /// `:sh[ell]` (`:help :shell`).
    pub(super) fn ex_shell(&mut self) {
        self.start_shell(
            None,
            ShellMode::Terminal { prompt: false },
            ShellPurpose::Terminal,
        );
    }

    /// `[count]K` (`:help K`): runs 'keywordprg' with the word under the cursor, an ex
    /// command when it starts with `:` (`:help` when it is empty). For `man` and `man -s`, a
    /// count is the section.
    pub(super) fn keyword_lookup(&mut self, count: Option<Count>) {
        // Vim's nv_ident() with FIND_IDENT: an identifier, not any non-blank text.
        let Some((_, word, _)) = self.ident_under_cursor(false) else {
            self.ex_error(&crate::core::ex::ExError::NoIdentifierUnderCursor);
            return;
        };
        let program = self.string_option(OptionId::KeywordPrg);
        let program = if program.is_empty() {
            ":help".to_string()
        } else {
            program
        };
        if let Some(command) = program.strip_prefix(':') {
            let name = command.trim_start().split([' ', '!']).next().unwrap_or("");
            if crate::core::ex::find_command(name).map(|spec| spec.id())
                == Some(crate::core::ex::CommandId::Help)
            {
                // Looked up directly: `:help` has its own rule for `|`, which no escape
                // changes.
                self.help(&word);
                return;
            }
            // The word comes from the text: `\|` and `\"` keep a `|` or `"` in it from
            // ending the command.
            let mut escaped = String::with_capacity(word.len());
            for c in word.chars() {
                if matches!(c, '|' | '"') {
                    escaped.push('\\');
                }
                escaped.push(c);
            }
            self.run_ex(&format!("{command} {escaped}"));
            return;
        }
        let Ok(quoted) = shlex::try_quote(&word) else {
            return;
        };
        let section = match count {
            Some(n) if program == "man" || program == "man -s" => format!(" {}", n.get()),
            _ => String::new(),
        };
        self.start_shell(
            Some(format!("{program}{section} {quoted}")),
            ShellMode::Terminal { prompt: true },
            ShellPurpose::Terminal,
        );
    }

    /// Returns `true` if `operator` runs its lines through a program: always for `!`; for `=`
    /// and `gq` when 'equalprg' or 'formatprg' names one.
    pub(super) fn filters_lines(&self, operator: Operator) -> bool {
        match operator {
            Operator::Filter => true,
            Operator::Indent => !self.string_option(OptionId::EqualPrg).is_empty(),
            Operator::Format => !self.string_option(OptionId::FormatPrg).is_empty(),
            _ => false,
        }
    }

    /// The `!` operator, and `=` and `gq` with a program (Vim's `op_colon()`): types `:`, the
    /// range of the region's lines, and `!`. After `!` the user types the command; for `=` and
    /// `gq` the program follows and runs, and after `gq` the cursor goes to the last line
    /// filtered (`']`).
    pub(super) fn op_colon(&mut self, region: &Region, visual: bool, operator: Operator) {
        let (start, end) = (region.start.line, region.end.line);
        let mut typed = String::from(":");
        if visual {
            typed.push_str("'<,'>");
        } else {
            // The cursor goes to the start, so that the range reads `.`, `.,.+N`, or `.,$`.
            self.move_to_line(start, false);
            typed.push('.');
            if end != start {
                if end.get() + 1 == self.line_count() {
                    typed.push_str(",$");
                } else {
                    typed.push_str(&format!(",.+{}", end.get() - start.get()));
                }
            }
        }
        typed.push('!');
        let mut keys: Vec<KeyInput> = typed.chars().map(KeyInput::char).collect();
        let program = match operator {
            Operator::Indent => Some(self.string_option(OptionId::EqualPrg)),
            Operator::Format => Some(self.string_option(OptionId::FormatPrg)),
            _ => None,
        };
        if let Some(program) = program {
            keys.extend(program.chars().map(KeyInput::char));
            keys.push(KeyInput::key(Key::Enter));
            if operator == Operator::Format {
                keys.extend("']".chars().map(KeyInput::char));
            }
        }
        // Typed as Vim's stuffReadbuff() types them: before other keys, and not mapped.
        self.typeahead
            .stuff_front(&keys, self.typeahead.depth, Remap::No);
    }

    /// `CTRL-Z` (`:help CTRL-Z`): suspends guru.
    pub(super) fn suspend(&mut self) {
        self.effects.push(Effect::Suspend);
    }

    /// guru was resumed after `CTRL-Z`: the screen is drawn again and files are checked.
    pub(super) fn resumed(&mut self) {
        self.redraw = true;
        self.ex_checktime();
    }

    /// `CTRL-C` while a shell command runs: a captured command is stopped, its output is not
    /// used, and the keys typed meanwhile are dropped, as with any interrupt.
    pub(super) fn interrupt_shell(&mut self) {
        if let Some(wait) = &mut self.shell_job {
            wait.cancelled = true;
            self.effects.push(Effect::CancelShell { id: wait.id });
            self.typeahead.clear();
            self.parser.reset();
        }
    }

    /// A shell command ended (or could not be started): its output is used as its purpose
    /// says, files are checked, and the keys typed meanwhile run.
    /// Hands the terminal to an agent's sign-in (design §16.2): `command`, shell code that
    /// guru built with every word quoted, runs with `environment` in `place`, and the session
    /// opens again once it has ended.
    pub(super) fn start_agent_shell(
        &mut self,
        command: String,
        environment: Vec<(String, String)>,
        place: Location,
        session: crate::core::agent::protocol::SessionId,
        method: String,
    ) {
        if self.shell_job.is_some() {
            self.error("guru: a shell command is already running");
            return;
        }
        let id = self.next_shell_id;
        self.next_shell_id = self.next_shell_id.wrapping_add(1);
        let job = ShellJob {
            id,
            shell: self.shell_for(&place.env),
            env: place.env,
            cwd: Some(place.path),
            command: Some(command),
            mode: ShellMode::Terminal { prompt: true },
            environment,
        };
        self.effects.push(Effect::RunShell(Box::new(job)));
        self.shell_job = Some(ShellWait {
            id,
            purpose: ShellPurpose::AgentAuth { session, method },
            cancelled: false,
        });
        self.redraw = true;
    }

    pub(super) fn shell_done(&mut self, id: u64, result: Result<ShellOutcome, String>) {
        if self.shell_job.as_ref().is_none_or(|w| w.id != id) {
            return;
        }
        let Some(wait) = self.shell_job.take() else {
            return;
        };
        let frames = self.in_frame();
        self.redraw = true;
        if let ShellPurpose::AgentAuth { session, .. } = &wait.purpose
            && (wait.cancelled || result.is_err())
        {
            self.agent_note(
                *session,
                "the sign-in did not run; :Agent restart tries again",
            );
        }
        match result {
            _ if wait.cancelled => self.error("Interrupted"),
            Err(message) => {
                self.error(message);
                self.typeahead.clear();
            }
            Ok(outcome) => self.use_shell_outcome(wait.purpose, outcome),
        }
        self.ex_checktime();
        if frames {
            // A `:cdo` waited for it.
            self.resume_commands();
            self.after_commands_resumed();
        } else if !self.holds_input() {
            self.run_typeahead();
        }
    }

    fn use_shell_outcome(&mut self, purpose: ShellPurpose, outcome: ShellOutcome) {
        if outcome.over_limit {
            self.error(format!(
                "guru: the command's output is over the limit of {} MiB; nothing was changed",
                self.shell_output_limit >> 20
            ));
            return;
        }
        match purpose {
            ShellPurpose::Terminal => {
                // "Press ENTER or type command to continue": a key that does not end the
                // prompt is used as typed. A typed `CTRL-C` interrupts, as Vim's `got_int`
                // does: the keys queued are dropped, and so are the `:g`, `:normal`, and
                // `:cdo` that ran the command.
                match outcome.key {
                    Some(key) if key.simplified() == KeyInput::ctrl('c') => {
                        self.typeahead.clear();
                        self.parser.reset();
                        self.interrupt_frames();
                    }
                    Some(key) if !ends_prompt(key) => self.typeahead.push_typed(key),
                    _ => {}
                }
            }
            ShellPurpose::Filter {
                buffer,
                first,
                last,
                revision,
            } => {
                if self.same_text(buffer, revision) {
                    self.replace_with_output(first, last, &outcome.output);
                }
                self.report_status(&outcome);
            }
            ShellPurpose::Read {
                buffer,
                below,
                revision,
            } => {
                if self.same_text(buffer, revision) {
                    self.insert_output(below, &outcome.output);
                }
                self.report_status(&outcome);
            }
            ShellPurpose::AgentAuth { session, method } => {
                if let Some(key) = outcome.key
                    && key.simplified() == KeyInput::ctrl('c')
                {
                    self.typeahead.clear();
                    self.parser.reset();
                }
                self.agent_signed_in(session, method);
            }
            ShellPurpose::Write => {
                let lines: Vec<String> = output_lines(&outcome.output)
                    .into_iter()
                    .map(str::to_string)
                    .collect();
                self.show_output(lines);
                self.report_status(&outcome);
            }
        }
    }

    /// Returns `true` if the window still shows `buffer` with the text the command was given;
    /// otherwise says that the output was not used.
    fn same_text(&mut self, buffer: BufferId, revision: Revision) -> bool {
        let same = self.window.buffer() == buffer
            && self
                .current_buffer()
                .is_some_and(|b| b.revision() == revision);
        if !same {
            self.error("guru: the text changed while the command ran; its output was not used");
        }
        same
    }

    /// Says that a command failed, as Vim does: "shell returned N", or "Command terminated"
    /// when a signal ended it. In Vim this is not an error message, so the command that ran
    /// it has not failed: a mapping, `:g`, or `:normal` goes on. It is shown as an error, so
    /// that it stays until seen.
    fn report_status(&mut self, outcome: &ShellOutcome) {
        let text = match (outcome.code, outcome.signal) {
            (Some(code), _) if code != 0 => format!("shell returned {code}"),
            (None, Some(_)) => "Command terminated".to_string(),
            _ => return,
        };
        self.set_message(MessageKind::Error, text);
    }

    /// Replaces lines `first..=last` (1-based) with `output`, in one undo step. As in Vim's
    /// `do_filter()`, the cursor goes to the first non-blank of the first filtered line, and
    /// `'[` and `']` mark the new lines.
    fn replace_with_output(&mut self, first: usize, last: usize, output: &str) {
        let Some(text) = self.text() else {
            return;
        };
        let new = output_lines(output);
        let Some(edit) = replace_lines_edit(text, first - 1, last - 1, &new) else {
            return;
        };
        self.commit_undo();
        if self.apply_edits(vec![edit]).is_none() {
            return;
        }
        self.commit_undo();
        let start = LineIdx::new((first - 1).min(self.line_count() - 1));
        if !new.is_empty() {
            self.set_change_marks(
                Position::new(start, ByteCol::ZERO),
                Position::new(LineIdx::new(first - 1 + new.len() - 1), ByteCol::ZERO),
            );
        }
        self.move_to_line(start, true);
        self.report_lines(last - first + 1, "line filtered", "lines filtered");
    }

    /// Puts `output` below line `below` (1-based), in one undo step. As in Vim's
    /// `do_filter()`, the cursor goes to the first non-blank of the last new line, and `'[`
    /// and `']` mark the new lines.
    fn insert_output(&mut self, below: usize, output: &str) {
        let new = output_lines(output);
        if new.is_empty() {
            return;
        }
        let Some(edit) = self.text().and_then(|t| insert_lines_edit(t, below, &new)) else {
            return;
        };
        self.commit_undo();
        if self.apply_edits(vec![edit]).is_none() {
            return;
        }
        self.commit_undo();
        let end = LineIdx::new(below + new.len() - 1);
        self.set_change_marks(
            Position::new(LineIdx::new(below), ByteCol::ZERO),
            Position::new(end, ByteCol::ZERO),
        );
        self.move_to_line(end, true);
        self.report_lines(new.len(), "more line", "more lines");
    }
}

/// Returns `true` for the keys that end Vim's "Press ENTER" prompt without being used as a
/// command: `<CR>`, `<NL>`, `<Space>`, and `CTRL-C`.
fn ends_prompt(key: KeyInput) -> bool {
    let key = key.simplified();
    key == KeyInput::key(Key::Enter)
        || key == KeyInput::ctrl('j')
        || key == KeyInput::char(' ')
        || key == KeyInput::ctrl('c')
}

/// The lines of a command's output: split at line breaks, without the break that ends the
/// last line; no output is no lines.
fn output_lines(output: &str) -> Vec<&str> {
    if output.is_empty() {
        return Vec::new();
    }
    output
        .strip_suffix('\n')
        .unwrap_or(output)
        .split('\n')
        .collect()
}

/// An edit that replaces lines `first..=last` (0-based) with `lines`; with no lines, the old
/// ones are deleted with their line breaks.
fn replace_lines_edit(text: &Text, first: usize, last: usize, lines: &[&str]) -> Option<Edit> {
    let start = text.line_to_byte(LineIdx::new(first)).ok()?;
    let last_start = text.line_to_byte(LineIdx::new(last)).ok()?;
    let end = ByteIdx::new(last_start.get() + text.line_len(LineIdx::new(last))?);
    if !lines.is_empty() {
        return Some(Edit::new(start..end, lines.join("\n")));
    }
    let is_last = last + 1 >= text.len_lines();
    if !is_last {
        // The line break after the last line goes too.
        return Some(Edit::delete(start..ByteIdx::new(end.get() + 1)));
    }
    if first == 0 {
        return Some(Edit::delete(start..end));
    }
    // The last lines: the line break before them goes.
    Some(Edit::delete(ByteIdx::new(start.get() - 1)..end))
}

/// An edit that puts `lines` below line `below` (1-based; 0 is above the first line).
fn insert_lines_edit(text: &Text, below: usize, lines: &[&str]) -> Option<Edit> {
    let block = lines.join("\n");
    if below >= text.len_lines() {
        return Some(Edit::insert(
            ByteIdx::new(text.len_bytes()),
            format!("\n{block}"),
        ));
    }
    let at = text.line_to_byte(LineIdx::new(below)).ok()?;
    Some(Edit::insert(at, format!("{block}\n")))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{editor_with, keys, message_text};
    use super::*;
    use crate::core::edit::Mode;
    use crate::core::event::{Event, ServiceMessage};

    /// Types `notation` and returns the shell job it asked for.
    fn shell_job(editor: &mut Editor, notation: &str) -> ShellJob {
        keys(editor, notation)
            .into_iter()
            .find_map(|e| match e {
                Effect::RunShell(job) => Some(*job),
                _ => None,
            })
            .expect("a shell job")
    }

    /// Answers job `id` as the app would.
    fn finish(editor: &mut Editor, id: u64, outcome: ShellOutcome) -> Vec<Effect> {
        editor.handle(Event::Service(ServiceMessage::ShellDone {
            id,
            result: Ok(outcome),
        }))
    }

    fn output(text: &str, code: i32) -> ShellOutcome {
        ShellOutcome {
            code: Some(code),
            output: text.to_string(),
            ..ShellOutcome::default()
        }
    }

    fn text(editor: &Editor) -> String {
        editor.text().map(Text::contents).unwrap_or_default()
    }

    #[test]
    fn a_filter_replaces_the_lines_with_the_output_in_one_undo_step() {
        let (mut editor, _) = editor_with("c\nb\na\nz", 80, 24);
        let job = shell_job(&mut editor, ":1,3!sort<CR>");
        assert_eq!(job.command.as_deref(), Some("(sort) 2>&1"));
        assert!(matches!(
            job.mode,
            ShellMode::Captured { input: Some(ref i), .. } if i == "c\nb\na\n"
        ));
        finish(&mut editor, job.id, output("a\nb\nc\n", 0));
        assert_eq!(text(&editor), "a\nb\nc\nz");
        assert_eq!(message_text(&editor), "3 lines filtered");
        assert_eq!(editor.window.cursor().line, LineIdx::new(0));
        keys(&mut editor, "u");
        assert_eq!(text(&editor), "c\nb\na\nz");
    }

    #[test]
    fn no_output_deletes_the_lines() {
        let (mut editor, _) = editor_with("a\nb\nc", 80, 24);
        let job = shell_job(&mut editor, ":2,3!true<CR>");
        finish(&mut editor, job.id, output("", 0));
        assert_eq!(text(&editor), "a");
    }

    #[test]
    fn keys_wait_while_a_command_runs() {
        let (mut editor, _) = editor_with("b\na", 80, 24);
        let job = shell_job(&mut editor, ":%!sort<CR>");
        keys(&mut editor, "dd");
        assert_eq!(text(&editor), "b\na", "dd waits");
        finish(&mut editor, job.id, output("a\nb\n", 0));
        // The filter leaves the cursor on its first line, where `dd` runs.
        assert_eq!(text(&editor), "b");
    }

    #[test]
    fn ctrl_c_stops_a_captured_command_and_its_output_is_not_used() {
        let (mut editor, _) = editor_with("b\na", 80, 24);
        let job = shell_job(&mut editor, ":%!sort<CR>");
        let effects = keys(&mut editor, "dd<C-c>");
        assert!(effects.contains(&Effect::CancelShell { id: job.id }));
        finish(&mut editor, job.id, output("a\nb\n", 0));
        assert_eq!(text(&editor), "b\na", "neither the output nor dd is used");
        assert_eq!(message_text(&editor), "Interrupted");
    }

    #[test]
    fn read_puts_the_output_below_the_line() {
        let (mut editor, _) = editor_with("a\nb", 80, 24);
        let job = shell_job(&mut editor, ":1r !echo x<CR>");
        assert!(matches!(job.mode, ShellMode::Captured { input: None, .. }));
        finish(&mut editor, job.id, output("x\ny\n", 0));
        assert_eq!(text(&editor), "a\nx\ny\nb");
        assert_eq!(editor.window.cursor().line, LineIdx::new(2));
        let top = shell_job(&mut editor, ":0r !echo top<CR>");
        finish(&mut editor, top.id, output("top\n", 0));
        assert_eq!(text(&editor), "top\na\nx\ny\nb");
        let end = shell_job(&mut editor, ":$r !echo end<CR>");
        finish(&mut editor, end.id, output("end", 0));
        assert_eq!(text(&editor), "top\na\nx\ny\nb\nend");
    }

    #[test]
    fn write_gives_the_lines_to_the_command() {
        let (mut editor, _) = editor_with("a\nb\nc", 80, 24);
        let job = shell_job(&mut editor, ":2,3w !cat<CR>");
        assert!(matches!(
            job.mode,
            ShellMode::Captured { input: Some(ref i), .. } if i == "b\nc\n"
        ));
        finish(&mut editor, job.id, output("", 1));
        assert_eq!(message_text(&editor), "shell returned 1");
        assert_eq!(text(&editor), "a\nb\nc");
    }

    #[test]
    fn bang_repeats_the_previous_command() {
        let (mut editor, _) = editor_with("a", 80, 24);
        keys(&mut editor, ":!!<CR>");
        assert_eq!(message_text(&editor), "E34: No previous command");
        let first = shell_job(&mut editor, ":!echo a\\!b<CR>");
        assert_eq!(first.command.as_deref(), Some("echo a!b"));
        assert!(matches!(first.mode, ShellMode::Terminal { prompt: true }));
        finish(&mut editor, first.id, ShellOutcome::default());
        let second = shell_job(&mut editor, ":!! c<CR>");
        // As in Vim 9.1, the blank after `:!!` is not part of the command.
        assert_eq!(second.command.as_deref(), Some("echo a!bc"));
        finish(&mut editor, second.id, ShellOutcome::default());
        let third = shell_job(&mut editor, ":!x ! y<CR>");
        assert_eq!(third.command.as_deref(), Some("x echo a!bc y"));
    }

    #[test]
    fn file_names_are_quoted_for_the_shell() {
        let (mut editor, _) = editor_with("a", 80, 24);
        keys(&mut editor, ":file /test/my\\ file!x.txt<CR>");
        let job = shell_job(&mut editor, ":!cat % \\%<CR>");
        assert_eq!(
            job.command.as_deref(),
            Some("cat '/test/my file!x.txt' %"),
            "the name is one word, and its ! is not the previous command"
        );
    }

    #[test]
    fn output_over_the_limit_changes_nothing() {
        let (mut editor, _) = editor_with("a", 80, 24);
        let job = shell_job(&mut editor, ":%!yes<CR>");
        let mut outcome = output("", 0);
        outcome.over_limit = true;
        finish(&mut editor, job.id, outcome);
        assert_eq!(text(&editor), "a");
        assert!(message_text(&editor).contains("over the limit"));
    }

    #[test]
    fn the_filter_operator_types_the_range() {
        let (mut editor, _) = editor_with("a\nb\nc\nd", 80, 24);
        keys(&mut editor, "!j");
        assert_eq!(editor.command_line(), ".,.+1!");
        keys(&mut editor, "<Esc>G!gg");
        assert_eq!(editor.command_line(), ".,$!");
        assert_eq!(editor.window.cursor().line, LineIdx::new(0));
        keys(&mut editor, "<Esc>j2!!");
        assert_eq!(editor.command_line(), ".,.+1!");
        keys(&mut editor, "<Esc>!!");
        assert_eq!(editor.command_line(), ".!");
        keys(&mut editor, "<Esc>Vj!");
        assert_eq!(editor.command_line(), "'<,'>!");
    }

    #[test]
    fn equalprg_and_formatprg_filter_the_lines() {
        let (mut editor, _) = editor_with("b\na\nc", 80, 24);
        keys(&mut editor, ":set equalprg=sort<CR>");
        let equal = shell_job(&mut editor, "=j");
        assert_eq!(equal.command.as_deref(), Some("(sort) 2>&1"));
        finish(&mut editor, equal.id, output("a\nb\n", 0));
        assert_eq!(text(&editor), "a\nb\nc");
        keys(&mut editor, ":set formatprg=fmt<CR>gg");
        let format = shell_job(&mut editor, "gqj");
        assert_eq!(format.command.as_deref(), Some("(fmt) 2>&1"));
        finish(&mut editor, format.id, output("a b\n", 0));
        assert_eq!(text(&editor), "a b\nc");
        assert_eq!(editor.mode, Mode::Normal);
    }

    #[test]
    fn a_key_typed_at_the_prompt_is_used() {
        let (mut editor, _) = editor_with("a", 80, 24);
        let job = shell_job(&mut editor, ":!true<CR>");
        let mut outcome = output("", 0);
        outcome.key = Some(KeyInput::char(':'));
        finish(&mut editor, job.id, outcome);
        assert_eq!(editor.mode, Mode::CommandLine);
    }

    #[test]
    fn k_runs_keywordprg_with_the_word() {
        let (mut editor, _) = editor_with("printf zzqq", 80, 24);
        let job = shell_job(&mut editor, "3K");
        assert_eq!(job.command.as_deref(), Some("man 3 printf"));
        finish(&mut editor, job.id, ShellOutcome::default());
        keys(&mut editor, ":set keywordprg=:help<CR>w");
        keys(&mut editor, "K");
        assert_eq!(message_text(&editor), "E149: Sorry, no help for zzqq");
    }

    #[test]
    fn k_keeps_a_bar_in_the_word_from_starting_another_command() {
        let (mut editor, _) = editor_with("a|bdelete", 80, 24);
        keys(&mut editor, ":set iskeyword+=124 keywordprg=:help<CR>");
        keys(&mut editor, "K");
        assert_eq!(message_text(&editor), "E149: Sorry, no help for a|bdelete");
        assert_eq!(editor.buffers.len(), 1, "no :bdelete ran");
    }

    #[test]
    fn k_needs_an_identifier() {
        let (mut editor, _) = editor_with("+++", 80, 24);
        keys(&mut editor, "K");
        assert_eq!(message_text(&editor), "E349: No identifier under cursor");
    }

    #[test]
    fn a_command_ended_by_a_signal_says_so() {
        let (mut editor, _) = editor_with("a", 80, 24);
        let job = shell_job(&mut editor, ":w !kill -9 $$<CR>");
        finish(
            &mut editor,
            job.id,
            ShellOutcome {
                signal: Some(9),
                ..ShellOutcome::default()
            },
        );
        assert_eq!(message_text(&editor), "Command terminated");
    }

    /// The shell job among `effects`, if one was asked for.
    fn next_job(effects: Vec<Effect>) -> Option<ShellJob> {
        effects.into_iter().find_map(|e| match e {
            Effect::RunShell(job) => Some(*job),
            _ => None,
        })
    }

    fn with_key(key: KeyInput) -> ShellOutcome {
        ShellOutcome {
            key: Some(key),
            ..ShellOutcome::default()
        }
    }

    fn input(job: &ShellJob) -> Option<&str> {
        match &job.mode {
            ShellMode::Captured { input, .. } => input.as_deref(),
            ShellMode::Terminal { .. } => None,
        }
    }

    #[test]
    fn shell_commands_run_inside_normal_whose_keys_answer_the_prompt() {
        // Vim's wait_return() reads the next key of `:normal`: `<CR>` is used up.
        let (mut editor, _) = editor_with("ab\ncd", 80, 24);
        let job = shell_job(&mut editor, ":normal :!true<C-v><CR><C-v><CR>x<CR>");
        assert!(matches!(job.mode, ShellMode::Terminal { prompt: false }));
        assert_eq!(text(&editor), "ab\ncd", "the keys after it wait for it");
        finish(&mut editor, job.id, ShellOutcome::default());
        assert_eq!(text(&editor), "b\ncd", "x ran on the first line");
        // Any other key is left for the next command.
        let job = shell_job(&mut editor, ":normal :!true<C-v><CR>x<CR>");
        assert!(matches!(job.mode, ShellMode::Terminal { prompt: false }));
        finish(&mut editor, job.id, ShellOutcome::default());
        assert_eq!(text(&editor), "\ncd");
        // With no key left, the `<Esc>` that ends the keys answers it.
        let job = shell_job(&mut editor, ":normal :!true<C-v><CR><CR>");
        assert!(matches!(job.mode, ShellMode::Terminal { prompt: false }));
        finish(&mut editor, job.id, ShellOutcome::default());
        assert!(editor.normal_runs.is_empty());
    }

    #[test]
    fn the_prompt_ignores_queued_keys_that_scroll_back_through_messages() {
        // Checked against interactive Vim 9.1: `k` does nothing there, and `x` answers it.
        let (mut editor, _) = editor_with("ab\ncd", 80, 24);
        let job = shell_job(&mut editor, ":2normal :!true<C-v><CR>kx<CR>");
        assert!(matches!(job.mode, ShellMode::Terminal { prompt: false }));
        finish(&mut editor, job.id, ShellOutcome::default());
        assert_eq!(text(&editor), "ab\nd", "x ran on line 2");
        // `j` does not scroll back: it is left for the next command.
        let (mut editor, _) = editor_with("ab\ncd", 80, 24);
        let job = shell_job(&mut editor, ":normal :!true<C-v><CR>jx<CR>");
        finish(&mut editor, job.id, ShellOutcome::default());
        assert_eq!(text(&editor), "ab\nd");
        // After them, with no key left, the prompt waits for a typed one.
        keys(&mut editor, ":nnoremap X :!true<lt>CR>gu<CR>");
        let job = shell_job(&mut editor, "X");
        assert!(matches!(job.mode, ShellMode::Terminal { prompt: true }));
    }

    #[test]
    fn the_keys_of_a_mapping_answer_the_prompt() {
        let (mut editor, _) = editor_with("ab\ncd", 80, 24);
        keys(&mut editor, ":nnoremap X :!true<lt>CR><lt>CR>x<CR>");
        let job = shell_job(&mut editor, "X");
        assert!(matches!(job.mode, ShellMode::Terminal { prompt: false }));
        finish(&mut editor, job.id, ShellOutcome::default());
        assert_eq!(text(&editor), "b\ncd");
        let typed = shell_job(&mut editor, ":!true<CR>");
        assert!(matches!(typed.mode, ShellMode::Terminal { prompt: true }));
    }

    #[test]
    fn filters_run_inside_global_one_line_at_a_time_in_one_undo_step() {
        let (mut editor, _) = editor_with("a\nb\nc", 80, 24);
        let first = shell_job(&mut editor, ":g/[ab]/.!tr a-z A-Z<CR>");
        assert_eq!(input(&first), Some("a\n"));
        // As in Vim, where "shell returned 1" is not an error message, `:g` goes on.
        let second = next_job(finish(&mut editor, first.id, output("A\n", 1))).expect("next");
        assert_eq!(input(&second), Some("b\n"));
        assert!(next_job(finish(&mut editor, second.id, output("B\n", 0))).is_none());
        assert_eq!(text(&editor), "A\nB\nc");
        assert!(editor.global.is_none());
        assert_eq!(message_text(&editor), "shell returned 1");
        keys(&mut editor, "u");
        assert_eq!(text(&editor), "a\nb\nc", "one undo step");
    }

    #[test]
    fn a_filter_inside_normal_is_in_the_undo_step_of_its_other_changes() {
        let (mut editor, _) = editor_with("abc", 80, 24);
        let job = shell_job(&mut editor, ":normal x:.!tr a-z A-Z<C-v><CR><CR>");
        assert_eq!(input(&job), Some("bc\n"));
        finish(&mut editor, job.id, output("BC\n", 0));
        assert_eq!(text(&editor), "BC");
        keys(&mut editor, "u");
        assert_eq!(text(&editor), "abc");
    }

    #[test]
    fn a_key_typed_at_a_prompt_inside_global_answers_the_next_ones() {
        // Checked against interactive Vim 9.1: the key is put back, the next prompts read it,
        // and it runs after `:g`.
        let (mut editor, _) = editor_with("a\nb\nc", 80, 24);
        let first = shell_job(&mut editor, ":g/^/!echo<CR>");
        assert!(matches!(first.mode, ShellMode::Terminal { prompt: true }));
        let effects = finish(&mut editor, first.id, with_key(KeyInput::char('?')));
        let second = next_job(effects).expect("the command on line 2");
        assert!(matches!(second.mode, ShellMode::Terminal { prompt: false }));
        let effects = finish(&mut editor, second.id, ShellOutcome::default());
        let third = next_job(effects).expect("the command on line 3");
        assert!(matches!(third.mode, ShellMode::Terminal { prompt: false }));
        finish(&mut editor, third.id, ShellOutcome::default());
        assert!(editor.global.is_none());
        assert_eq!(
            editor.mode,
            Mode::CommandLine,
            "? started a search after :g"
        );
        keys(&mut editor, "a<CR>");
        assert_eq!(editor.window.cursor().line, LineIdx::new(0));
    }

    #[test]
    fn ctrl_c_ends_global_at_the_prompt_and_normal_while_its_filter_runs() {
        let (mut editor, _) = editor_with("a\nb\nc", 80, 24);
        let first = shell_job(&mut editor, ":g/^/!echo<CR>");
        let effects = finish(&mut editor, first.id, with_key(KeyInput::ctrl('c')));
        assert!(next_job(effects).is_none());
        assert!(editor.global.is_none());
        assert_eq!(message_text(&editor), "Interrupted");
        // Inside `:normal` the prompt reads its keys, so `CTRL-C` is typed while one runs.
        let first = shell_job(&mut editor, ":%normal :.!tr a-z A-Z<C-v><CR><CR>");
        let effects = finish(&mut editor, first.id, output("A\n", 0));
        let second = next_job(effects).expect("the keys on line 2");
        assert!(keys(&mut editor, "<C-c>").contains(&Effect::CancelShell { id: second.id }));
        let effects = finish(&mut editor, second.id, output("B\n", 0));
        assert!(next_job(effects).is_none());
        assert!(editor.normal_runs.is_empty());
        assert_eq!(text(&editor), "A\nb\nc", "line 3 was not visited");
        assert_eq!(message_text(&editor), "Interrupted");
    }

    #[test]
    fn nl_and_ctrl_c_typed_at_the_prompt_are_not_used() {
        let (mut editor, _) = editor_with("a\nb", 80, 24);
        for key in [
            KeyInput::ctrl('j'),
            KeyInput::char('\n'),
            KeyInput::ctrl('c'),
        ] {
            let job = shell_job(&mut editor, ":!true<CR>");
            finish(&mut editor, job.id, with_key(key));
            assert_eq!(editor.window.cursor().line, LineIdx::new(0), "{key:?}");
            assert_eq!(editor.mode, Mode::Normal);
        }
    }

    #[test]
    fn ctrl_z_and_suspend_ask_the_app_to_suspend() {
        let (mut editor, _) = editor_with("a", 80, 24);
        assert!(keys(&mut editor, "<C-z>").contains(&Effect::Suspend));
        assert!(keys(&mut editor, ":sus<CR>").contains(&Effect::Suspend));
        assert!(keys(&mut editor, ":st!<CR>").contains(&Effect::Suspend));
        let _ = editor.handle(Event::Service(ServiceMessage::Resumed));
        assert!(editor.take_redraw());
    }
}
