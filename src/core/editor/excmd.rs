//! Running ex commands (design §7.1, `:help cmdline-ranges`).
//!
//! A command line is run one command at a time: each is parsed by [`crate::core::ex`], its
//! range evaluated against the window's buffer as it is after the commands before it, checked
//! as Vim's `do_one_cmd()` checks it, and carried out by its [`CommandId`]. A failing command
//! stops the rest of the line, and a running macro.

use crate::core::buffer::Buffer;
use crate::core::ex::{
    self, AddressContext, CommandId, ExError, LineRange, ListJump, ListKind, ParsedCommand,
    commands::flags,
};
use crate::core::options::OptionId;
use crate::core::text::LineIdx;

use super::Editor;
use super::files::{AfterWrite, Prompt, PromptChoice, PromptPurpose};
use super::setcmd::SetScope;

/// A command with its range evaluated and checked: 1-based lines, as in Vim.
#[derive(Debug, Clone)]
pub(super) struct ExCall {
    pub(super) command: ParsedCommand,
    /// The first line; 0 only for commands that accept line 0 (`:0put`).
    pub(super) line1: usize,
    /// The last line.
    pub(super) line2: usize,
    /// How many addresses were given (0, 1, or 2), counting a count after the name.
    pub(super) addr_count: usize,
    /// The command line from this command on, to run again after waiting for the clipboard.
    pub(super) source: String,
}

impl ExCall {
    /// Returns the command's identifier.
    pub(super) fn id(&self) -> Option<CommandId> {
        self.command.id()
    }

    /// Returns the first line as a 0-based index (line 0 counts as the first line).
    pub(super) fn first(&self) -> LineIdx {
        LineIdx::new(self.line1.saturating_sub(1))
    }

    /// Returns the last line as a 0-based index.
    pub(super) fn last(&self) -> LineIdx {
        LineIdx::new(self.line2.saturating_sub(1))
    }
}

/// The editor as ranges see it: marks and searches in the window's buffer.
struct Addresses<'e> {
    editor: &'e mut Editor,
}

impl AddressContext for Addresses<'_> {
    fn line_count(&self) -> usize {
        self.editor.line_count()
    }

    fn mark_line(&mut self, name: char) -> Result<usize, ExError> {
        let pos = self.editor.mark_position(name)?;
        Ok(pos.line.get().saturating_add(1))
    }

    fn search_line(
        &mut self,
        pattern: Option<&str>,
        forward: bool,
        from: usize,
    ) -> Result<usize, ExError> {
        self.editor.range_search(pattern, forward, from)
    }

    fn substitute_line(&mut self, from: usize) -> Result<usize, ExError> {
        self.editor.range_substitute_search(from)
    }

    fn visual_lines(&mut self) -> Result<(usize, usize), ExError> {
        let start = self.editor.mark_position('<')?;
        let end = self.editor.mark_position('>')?;
        Ok((
            start.line.get().saturating_add(1),
            end.line.get().saturating_add(1),
        ))
    }
}

/// What a command's addresses count (Vim's `addr_type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddressKind {
    /// Lines of the buffer.
    Lines,
    /// Windows of the tab page (`:close`, `:only`, `:quit`, `:hide`).
    Windows,
    /// Tab pages (`:tabnext`, `:tabclose`, `:tabmove`, ...).
    Tabs,
    /// Buffer numbers (`:buffer`, `:bdelete`, `:bwipeout`).
    Buffers,
    /// Entries of a list (`:cc`, `:ll`): `.` is the current entry and `$` the last; a number
    /// past the last means the last (Vim's `ADDR_QUICKFIX`).
    Entries(ListKind),
    /// Valid entries of a list, or with `true` the files with valid entries (`:cdo`,
    /// `:cfdo`; Vim's `ADDR_QUICKFIX_VALID`).
    ValidEntries(ListKind, bool),
    /// Something else that the command reads itself, such as a size or a count.
    Other,
}

/// What the addresses of a command with [`flags::OTHER_ADDR`] count.
fn address_kind(id: CommandId) -> AddressKind {
    match id {
        CommandId::Close | CommandId::Hide | CommandId::Only | CommandId::Quit => {
            AddressKind::Windows
        }
        CommandId::Tabclose
        | CommandId::Tabedit
        | CommandId::Tabmove
        | CommandId::Tabnext
        | CommandId::Tabonly => AddressKind::Tabs,
        CommandId::Buffer | CommandId::Bdelete | CommandId::Bwipeout => AddressKind::Buffers,
        CommandId::ListJump(kind, ListJump::Nth) => AddressKind::Entries(kind),
        CommandId::ListDo(kind, files) => AddressKind::ValidEntries(kind, files),
        _ => AddressKind::Other,
    }
}

/// Addresses that count windows, tab pages, or buffers: numbers, `.`, `$`, `%`, and offsets.
/// Marks and patterns do not name any of these (E14).
struct CountedAddresses {
    last: usize,
}

impl AddressContext for CountedAddresses {
    fn line_count(&self) -> usize {
        self.last.max(1)
    }

    fn mark_line(&mut self, _name: char) -> Result<usize, ExError> {
        Err(ExError::InvalidAddress)
    }

    fn search_line(
        &mut self,
        _pattern: Option<&str>,
        _forward: bool,
        _from: usize,
    ) -> Result<usize, ExError> {
        Err(ExError::InvalidAddress)
    }

    fn substitute_line(&mut self, _from: usize) -> Result<usize, ExError> {
        Err(ExError::InvalidAddress)
    }

    fn visual_lines(&mut self) -> Result<(usize, usize), ExError> {
        Err(ExError::InvalidAddress)
    }
}

impl Editor {
    /// Returns the number of lines of the window's buffer (at least 1).
    pub(super) fn line_count(&self) -> usize {
        self.text()
            .map_or(1, |t| t.last_line().get().saturating_add(1))
    }

    /// Runs a command line: its commands one after another, until one fails.
    pub(super) fn run_ex(&mut self, line: &str) {
        let mut rest = Some(line.to_string());
        while let Some(text) = rest.take() {
            if self.exit.is_some() {
                return;
            }
            let (command, next) = match ex::parse_command(&text) {
                Ok(parsed) => parsed,
                Err(error) => {
                    self.ex_error(&error);
                    return;
                }
            };
            let next = next.map(str::to_string);
            let failed = std::mem::take(&mut self.failed);
            let marks = self.line_marks();
            let completed = self.execute_ex(command, &text, next.clone());
            if self.line_waits_for_env(&text) {
                // A file name needs a remote environment's home directory: the line runs
                // again from this command once it has connected.
                self.failed = failed;
                return;
            }
            let ok = completed && !self.failed;
            self.failed |= failed;
            if let Some(confirm) = self.confirm.as_mut() {
                // `:s///c` asks its questions first; the rest of the line runs after them.
                // The innermost line comes first: the rest of a `:g` command, say.
                if confirm.then.is_none() {
                    confirm.then = next;
                }
                return;
            }
            if !ok || self.prompt.is_some() || self.clipboard_wait.is_some() {
                return;
            }
            if let Some(next) = &next
                && self.line_waits(marks, next)
            {
                // The rest runs once the command has finished (see `global`).
                return;
            }
            rest = next;
        }
    }

    /// Evaluates a command's range, checks it, and runs the command. Returns `false` if the
    /// command failed or waits for an answer.
    fn execute_ex(&mut self, command: ParsedCommand, source: &str, next: Option<String>) -> bool {
        let kind = command.spec.map_or(AddressKind::Lines, |spec| {
            if spec.has(flags::OTHER_ADDR) {
                address_kind(spec.id())
            } else {
                AddressKind::Lines
            }
        });
        let evaluated = match kind {
            AddressKind::Lines | AddressKind::Other => self.evaluate_range(&command.range),
            kind => self.evaluate_counted_range(&command.range, kind),
        };
        let range = match evaluated {
            Ok(range) => range,
            Err(error) => {
                self.ex_error(&error);
                return false;
            }
        };
        if let Some(line) = range.cursor {
            // `;` left the cursor on the address before it (`:help :;`).
            let line = LineIdx::new(line.saturating_sub(1).min(self.line_count() - 1));
            self.put_cursor_on_line(line, false);
            self.clamp_cursor();
        }
        let Some(spec) = command.spec else {
            return self.goto_line(range);
        };
        let mut range = range;
        if range.count == 0 && spec.defaults_to_whole_buffer() {
            range.line1 = 1;
            range.line2 = i64::try_from(self.line_count()).unwrap_or(i64::MAX);
        }
        let lines = spec.accepts_range() && !spec.has(flags::OTHER_ADDR);
        if lines && range.line1 > range.line2 {
            if self.global.is_some() {
                self.ex_error(&ExError::InvalidRange);
                return false;
            }
            // E493: Vim asks whether to swap the addresses (`:help E493`).
            self.ask(
                Prompt {
                    message: "Backwards range given, OK to swap".to_string(),
                    // As in Vim's ask_yesno(), `<Esc>` answers no.
                    choices: vec![
                        PromptChoice {
                            label: "No".to_string(),
                            key: 'n',
                        },
                        PromptChoice {
                            label: "Yes".to_string(),
                            key: 'y',
                        },
                    ],
                },
                PromptPurpose::BackwardsRange {
                    command: Box::new(command),
                    range: LineRange {
                        line1: range.line2,
                        line2: range.line1,
                        ..range
                    },
                    source: source.to_string(),
                    next,
                },
            );
            return false;
        }
        self.run_checked(command, range, source)
    }

    /// Evaluates the range of a command whose addresses count windows, tab pages, or buffers,
    /// and checks it as Vim's `invalid_range()` does.
    fn evaluate_counted_range(
        &mut self,
        range: &ex::Range,
        kind: AddressKind,
    ) -> Result<LineRange, ExError> {
        let (current, last) = match kind {
            AddressKind::Windows => (self.window_number(), self.window_ids().len()),
            AddressKind::Tabs => (self.tab_number(), self.tab_count()),
            AddressKind::Buffers => (
                self.current_buffer().map_or(1, Buffer::number),
                self.last_buffer_number(),
            ),
            AddressKind::Entries(list) => self.list_addresses(list, None),
            AddressKind::ValidEntries(list, files) => self.list_addresses(list, Some(files)),
            AddressKind::Lines | AddressKind::Other => (1, 1),
        };
        let mut addresses = CountedAddresses { last };
        let mut evaluated = range.evaluate(current, &mut addresses)?;
        evaluated.cursor = None;
        let last = i64::try_from(last).unwrap_or(i64::MAX);
        // Vim's invalid_range(): a number past the last entry means the last one for `:cc`,
        // and `:cdo` accepts 1 in an empty list.
        let past_end = match kind {
            AddressKind::Entries(_) => evaluated.line2 <= 0,
            AddressKind::ValidEntries(..) => evaluated.line2 != 1 && evaluated.line2 > last,
            _ => evaluated.line2 > last,
        };
        if evaluated.count > 0
            && (evaluated.line1 < 0 || past_end || evaluated.line1 > evaluated.line2)
        {
            return Err(ExError::InvalidRange);
        }
        Ok(evaluated)
    }

    /// Evaluates a range from the cursor line.
    pub(super) fn evaluate_range(&mut self, range: &ex::Range) -> Result<LineRange, ExError> {
        let cursor_line = self.window.cursor().line.get().saturating_add(1);
        let mut addresses = Addresses { editor: self };
        range.evaluate(cursor_line, &mut addresses)
    }

    /// Checks an evaluated range the way Vim's `invalid_range()` and `correct_range()` do,
    /// applies a count after the name, and runs the command.
    pub(super) fn run_checked(
        &mut self,
        command: ParsedCommand,
        range: LineRange,
        source: &str,
    ) -> bool {
        let Some(spec) = command.spec else {
            return false;
        };
        let last = i64::try_from(self.line_count()).unwrap_or(i64::MAX);
        let lines = spec.accepts_range() && !spec.has(flags::OTHER_ADDR);
        let mut line1 = range.line1;
        let mut line2 = range.line2;
        let mut addr_count = range.count;
        if lines {
            if line1 < 0 || line2 < 0 || line1 > line2 || line2 > last {
                self.ex_error(&ExError::InvalidRange);
                return false;
            }
            if !spec.has(flags::ZEROR) {
                line1 = line1.max(1);
                line2 = line2.max(1);
            }
            if let Some(n) = command.count
                && spec.has(flags::COUNT)
            {
                // `:d 3` acts on three lines from the last address (`:help N:`).
                let n = i64::try_from(n).unwrap_or(i64::MAX);
                line1 = line2;
                line2 = line2.saturating_add(n.saturating_sub(1)).min(last);
                addr_count = addr_count.saturating_add(1).min(2);
            }
        }
        if !lines
            && spec.has(flags::COUNT)
            && let Some(n) = command.count
        {
            // A count after a command with other addresses is its address (`:undo 3`).
            line2 = i64::try_from(n).unwrap_or(i64::MAX);
            addr_count = addr_count.saturating_add(1).min(2);
        }
        let call = ExCall {
            command,
            line1: usize::try_from(line1.max(0)).unwrap_or(0),
            line2: usize::try_from(line2.max(0)).unwrap_or(0),
            addr_count,
            source: source.to_string(),
        };
        self.dispatch_ex(call)
    }

    /// The answer to E493: swap the addresses and run the command, then the rest of the line.
    pub(super) fn backwards_range_answered(
        &mut self,
        swap: bool,
        command: ParsedCommand,
        range: LineRange,
        source: &str,
        next: Option<String>,
    ) {
        if !swap {
            return;
        }
        let failed = std::mem::take(&mut self.failed);
        let ok = self.run_checked(command, range, source) && !self.failed;
        self.failed |= failed;
        if ok
            && self.prompt.is_none()
            && let Some(next) = next
        {
            self.run_ex(&next);
        }
        self.after_command();
    }

    /// A range without a command moves the cursor to its last line (`:help :range`), as a
    /// jump.
    fn goto_line(&mut self, range: LineRange) -> bool {
        if range.count == 0 {
            return true;
        }
        let last = i64::try_from(self.line_count()).unwrap_or(i64::MAX);
        let line = range.line2.min(last);
        if line < 0 {
            self.ex_error(&ExError::InvalidRange);
            return false;
        }
        let line = usize::try_from(line.max(1)).unwrap_or(1);
        self.set_pcmark();
        self.move_to_line(LineIdx::new(line - 1), self.startofline());
        true
    }

    /// Runs a checked command. Returns `false` if it failed.
    fn dispatch_ex(&mut self, call: ExCall) -> bool {
        let Some(id) = call.id() else {
            return false;
        };
        // No command runs a `+cmd` yet: it fails rather than being dropped (finding M-8).
        if let Some(command) = &call.command.command_arg {
            self.ex_error(&ExError::CommandArgument {
                command: command.clone(),
            });
            return true;
        }
        let bang = call.command.bang;
        match id {
            CommandId::Quit if call.addr_count > 0 => self.quit_window(call.line2, bang),
            CommandId::Quit => self.quit(bang),
            CommandId::QuitAll => self.quit_all(bang),
            CommandId::Write => self.ex_write_range(&call, AfterWrite::Nothing),
            CommandId::WriteQuit => self.ex_write_range(&call, AfterWrite::Quit { force: bang }),
            CommandId::Xit => {
                let file = self.ex_file_arg(&call);
                if let Ok(file) = file {
                    self.write_quit_command(bang, file.as_deref(), true);
                }
            }
            CommandId::Update => self.ex_update(&call),
            CommandId::Saveas => self.ex_saveas(&call),
            CommandId::Wall => self.ex_write_all(&call, false),
            CommandId::Wqall | CommandId::Xall => self.ex_write_all(&call, true),
            CommandId::Enew => self.ex_enew(&call),
            CommandId::Edit => self.ex_edit(&call),
            CommandId::Read => self.ex_read(&call),
            CommandId::File => self.ex_file(&call),
            CommandId::Checktime => self.ex_checktime(),
            CommandId::Config => self.ex_config(&call),
            CommandId::Tree => self.ex_tree(&call),
            CommandId::Pick => self.ex_pick(&call),
            CommandId::Colorscheme => self.ex_colorscheme(&call),
            CommandId::MatchParen(on) => self.set_matchparen(on),
            CommandId::ListJump(kind, jump) => self.ex_list_jump(&call, kind, jump),
            CommandId::ListOpen(kind) => self.ex_list_open(&call, kind),
            CommandId::ListClose(kind) => self.ex_list_close(kind),
            CommandId::ListWindow(kind) => self.ex_list_window(&call, kind),
            CommandId::ListAge(kind, older) => self.ex_list_age(&call, kind, older),
            CommandId::ListShow(kind) => self.ex_list_show(&call, kind),
            CommandId::ListDo(kind, files) => self.ex_list_do(&call, kind, files),
            CommandId::Grep(kind, add) => self.ex_grep(&call, kind, add),
            CommandId::Make(kind) => self.ex_make(&call, kind),
            CommandId::Job => self.ex_job(&call),
            CommandId::Lsp => self.ex_lsp(&call.command.args),
            CommandId::Trust => self.ex_trust(&call.command.args),
            CommandId::Git => self.ex_git(&call.command.args),
            CommandId::Remote => self.ex_remote(&call.command.args),
            CommandId::Container => self.ex_container(&call.command.args),
            CommandId::Agent => {
                let lines = (call.addr_count > 0).then(|| (call.first(), call.last()));
                self.ex_agent(&call.command.args, lines);
            }
            CommandId::Recover => {
                if let Ok(file) = self.ex_file_arg(&call) {
                    self.recover_command(bang, file.as_deref());
                }
            }
            CommandId::Print | CommandId::Number | CommandId::List => self.ex_print(&call),
            CommandId::Delete | CommandId::Yank => self.ex_delete_yank(&call),
            CommandId::ShiftLeft | CommandId::ShiftRight => self.ex_shift(&call),
            CommandId::Put => self.ex_put(&call),
            CommandId::Move => self.ex_move(&call),
            CommandId::Copy => self.ex_copy(&call),
            CommandId::Join => self.ex_join(&call),
            CommandId::Left | CommandId::Right | CommandId::Center => self.ex_align(&call),
            CommandId::Retab => self.ex_retab(&call),
            CommandId::Mark => self.ex_mark(&call),
            CommandId::Marks => self.ex_marks(&call),
            CommandId::Delmarks => self.ex_delmarks(&call),
            CommandId::DiffGet => self.ex_diffgetput(&call, false),
            CommandId::DiffPut => self.ex_diffgetput(&call, true),
            CommandId::DiffOff => self.ex_diffoff(call.command.bang),
            CommandId::DiffSplit => self.ex_diffsplit(&call),
            CommandId::DiffThis => self.ex_diffthis(),
            CommandId::DiffUpdate => self.ex_diffupdate(call.command.bang),
            CommandId::Registers => self.ex_registers(&call),
            CommandId::Jumps => self.ex_jumps(),
            CommandId::History => self.ex_history(&call.command.args),
            CommandId::Map(action, modes) => self.ex_map(&call, action, modes),
            CommandId::Changes => self.ex_changes(),
            CommandId::Messages => self.ex_messages(&call),
            CommandId::Version => self.ex_version(),
            CommandId::Nohlsearch => self.ex_nohlsearch(),
            CommandId::Undo => self.ex_undo(&call),
            CommandId::Redo => self.redo(1),
            CommandId::Undolist => self.ex_undolist(),
            CommandId::Earlier => self.ex_time_travel(&call, true),
            CommandId::Later => self.ex_time_travel(&call, false),
            CommandId::Set => self.ex_set(&call, SetScope::Both),
            CommandId::SetLocal => self.ex_set(&call, SetScope::Local),
            CommandId::SetGlobal => self.ex_set(&call, SetScope::Global),
            CommandId::Substitute
            | CommandId::SubstituteRepeat
            | CommandId::SubstituteRepeatLastPattern => self.ex_substitute(&call),
            CommandId::Global | CommandId::Vglobal => self.ex_global(&call),
            CommandId::Normal => self.ex_normal(&call),
            CommandId::Help => self.ex_help(&call),
            CommandId::Append => self.error("guru: :append is not supported"),
            CommandId::Bang => self.ex_bang(&call),
            CommandId::Shell => self.ex_shell(),
            CommandId::Suspend => self.suspend(),
            CommandId::Sort => self.ex_sort(&call),
            CommandId::Split | CommandId::Vsplit | CommandId::New | CommandId::Vnew => {
                self.ex_split(&call);
            }
            CommandId::Vertical => self.ex_vertical(&call),
            CommandId::Wincmd => self.ex_wincmd(&call),
            CommandId::Close | CommandId::Hide => self.ex_close(&call),
            CommandId::Only => self.ex_only(&call),
            CommandId::Resize => self.ex_resize(&call),
            CommandId::Tabedit => self.ex_tabedit(&call),
            CommandId::Tabclose => self.ex_tabclose(&call),
            CommandId::Tabonly => self.ex_tabonly(&call),
            CommandId::Tabnext
            | CommandId::Tabprevious
            | CommandId::Tabfirst
            | CommandId::Tablast => self.ex_tabnext(&call),
            CommandId::Tabmove => self.ex_tabmove(&call),
            CommandId::Tabs => self.ex_tabs(),
            CommandId::Cd | CommandId::Tcd | CommandId::Lcd => self.ex_cd(&call),
            CommandId::Pwd => self.ex_pwd(),
            CommandId::Buffers => self.ex_buffers(&call),
            CommandId::Buffer => self.ex_buffer(&call),
            CommandId::Bnext | CommandId::Bprevious | CommandId::Bfirst | CommandId::Blast => {
                self.ex_bnext(&call);
            }
            CommandId::Bdelete | CommandId::Bwipeout => self.ex_bdelete(&call),
            CommandId::Badd => self.ex_badd(&call),
            CommandId::LineNumber => {
                let line = if call.addr_count == 0 {
                    self.line_count()
                } else {
                    call.line2
                };
                self.info(line.to_string());
            }
            #[cfg(feature = "test-util")]
            CommandId::DebugPanic => {
                if self.test_hooks {
                    match call.command.args.trim() {
                        "" => {
                            // A deliberate crash for the forced-panic test (plan M0.8).
                            panic!("DebugPanic: crash requested by a test");
                        }
                        "task" => {
                            self.effects
                                .push(crate::core::event::Effect::DebugPanicTask);
                        }
                        _ => self.ex_error(&ExError::InvalidArgument),
                    }
                } else {
                    self.ex_error(&ExError::NotACommand {
                        line: "DebugPanic".to_string(),
                    });
                }
            }
        }
        !self.failed
    }

    /// The file name argument of a command, with an error message if there is more than one,
    /// and `%` and `#` replaced by file names (`:help cmdline-special`).
    pub(super) fn ex_file_arg(&mut self, call: &ExCall) -> Result<Option<String>, ()> {
        let name = ex::file_name(&call.command.args).map_err(|error| self.ex_error(&error))?;
        match name {
            Some(name) => self.expand_file_name(&name).map(Some),
            None => Ok(None),
        }
    }

    /// Replaces `%` with the current file name, `#` with the alternate file name, and `#N`
    /// with buffer N's name, each followed by any of the modifiers `:p`, `:h`, `:t`, `:r`,
    /// `:e`, `:~`, and `:.` (`:help filename-modifiers`); `\%` and `\#` stand for themselves.
    fn expand_file_name(&mut self, name: &str) -> Result<String, ()> {
        self.expand_special(name, false)
    }

    /// Expands `%` and `#` as [`expand_file_name`](Self::expand_file_name) does; with
    /// `quote`, for a shell command: each name is quoted for the shell, so that it stays one
    /// word and runs nothing, and a `!` in it becomes `\!`, which the `!` of `:!` leaves alone
    /// (design §6.8).
    pub(super) fn expand_special(&mut self, name: &str, quote: bool) -> Result<String, ()> {
        if !name.contains(['%', '#']) {
            return Ok(name.to_string());
        }
        let mut out = String::with_capacity(name.len());
        let mut rest = name;
        while let Some(i) = rest.find(['%', '#', '\\']) {
            out.push_str(rest.get(..i).unwrap_or(""));
            let special = rest.get(i..).unwrap_or("");
            if let Some(after) = special.strip_prefix('\\') {
                match after.chars().next() {
                    Some(c @ ('%' | '#')) => {
                        out.push(c);
                        rest = after.get(1..).unwrap_or("");
                    }
                    _ => {
                        out.push('\\');
                        rest = after;
                    }
                }
                continue;
            }
            let (buffer, after) = if let Some(after) = special.strip_prefix('%') {
                (Some(self.window.buffer()), after)
            } else {
                let after = special.get(1..).unwrap_or("");
                let digits = after
                    .find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(after.len());
                let buffer = if digits == 0 {
                    self.alternate_buffer()
                } else {
                    after
                        .get(..digits)
                        .and_then(|d| d.parse::<usize>().ok())
                        .and_then(|n| self.buffer_by_number(n))
                };
                if buffer.is_none() {
                    self.error("E194: No alternate file name to substitute for '#'");
                    return Err(());
                }
                (buffer, after.get(digits..).unwrap_or(""))
            };
            let Some(buf) = buffer.and_then(|b| self.buffers.get(b)) else {
                return Err(());
            };
            let Some(location) = buf.location() else {
                self.error("E499: Empty file name for '%' or '#', only works with \":p:h\"");
                return Err(());
            };
            let mut file = self.buffer_name(buf);
            let full = location.to_string();
            let mut after = after;
            // After `:e`, the name it took the extension from and where the extension starts:
            // another `:e` takes in one more extension (Vim's `modify_fname()`).
            let mut extension: Option<(String, usize)> = None;
            while let Some(modifier) = after.strip_prefix(':').and_then(|m| m.chars().next()) {
                if modifier == 'e'
                    && let Some((base, start)) = extension.take()
                {
                    let tail_start = base.rfind('/').map_or(0, |i| i + 1);
                    let dot = base
                        .get(..start.saturating_sub(1))
                        .and_then(|before| before.rfind('.'))
                        .filter(|&d| d > tail_start);
                    let start = dot.map_or(start, |d| d + 1);
                    file = base.get(start..).unwrap_or("").to_string();
                    extension = Some((base, start));
                    after = after.get(2..).unwrap_or("");
                    continue;
                }
                extension = None;
                file = match modifier {
                    'p' => full.clone(),
                    'h' => match file.trim_end_matches('/').rsplit_once('/') {
                        Some(("", _)) => "/".to_string(),
                        Some((head, _)) => head.to_string(),
                        None => ".".to_string(),
                    },
                    't' => file
                        .rsplit_once('/')
                        .map_or(file.clone(), |(_, tail)| tail.to_string()),
                    'r' | 'e' => {
                        let tail_start = file.rfind('/').map_or(0, |i| i + 1);
                        let tail = file.get(tail_start..).unwrap_or("");
                        let dot = tail.rfind('.').filter(|&d| d > 0);
                        match (modifier, dot) {
                            ('r', Some(d)) => file.get(..tail_start + d).unwrap_or("").to_string(),
                            ('r', None) => file.clone(),
                            (_, Some(d)) => {
                                let start = tail_start + d + 1;
                                let ext = file.get(start..).unwrap_or("").to_string();
                                extension = Some((file.clone(), start));
                                ext
                            }
                            (_, None) => String::new(),
                        }
                    }
                    '~' | '.' => {
                        let shown = self.buffer_name(buf);
                        if modifier == '.' {
                            shown
                        } else {
                            // A name outside the home directory stays as it is.
                            match self.home.as_ref().map(ToString::to_string) {
                                Some(home) => full
                                    .strip_prefix(&home)
                                    .filter(|r| r.starts_with('/'))
                                    .map_or(file.clone(), |r| format!("~{r}")),
                                None => file.clone(),
                            }
                        }
                    }
                    _ => break,
                };
                after = after.get(2..).unwrap_or("");
            }
            if quote {
                match shlex::try_quote(&file) {
                    Ok(quoted) => out.push_str(&quoted.replace('!', "\\!")),
                    Err(e) => {
                        self.error(format!("guru: cannot quote \"{file}\" for the shell: {e}"));
                        return Err(());
                    }
                }
            } else {
                out.push_str(&file);
            }
            rest = after;
        }
        out.push_str(rest);
        Ok(out)
    }

    /// `:p`, `:nu`, `:#`, and `:l` (`:help :print`): show lines, and move the cursor to the
    /// last one.
    fn ex_print(&mut self, call: &ExCall) {
        let numbered = call.id() == Some(CommandId::Number)
            || call.command.spec.is_some_and(|s| s.name() == "#");
        let list = call.id() == Some(CommandId::List);
        self.print_lines(call.line1.max(1), call.line2, numbered, list);
        self.move_to_line(call.last(), true);
    }

    /// Shows lines `first` to `last` (1-based) as `:print` does (Vim's `print_line()`): with
    /// their numbers if `numbered` or 'number' is set, and as `:list` shows them if `list` or
    /// 'list' is set.
    pub(super) fn print_lines(&mut self, first: usize, last: usize, numbered: bool, list: bool) {
        let numbered = numbered || self.flag_option(OptionId::Number);
        let list = list || self.flag_option(OptionId::List);
        let width = last.to_string().len().max(3);
        let mut lines = Vec::new();
        if let Some(text) = self.text() {
            for line in first.max(1)..=last {
                let Some(content) = text.line(LineIdx::new(line - 1)) else {
                    break;
                };
                let mut shown = String::new();
                if numbered {
                    shown.push_str(&format!("{line:>width$} "));
                }
                let content = content.to_string();
                if list {
                    shown.push_str(&list_line(&content));
                } else {
                    shown.push_str(&content);
                }
                lines.push(shown);
            }
        }
        self.show_output(lines);
    }

    pub(super) fn ex_error(&mut self, error: &ExError) {
        self.error(error.to_string());
    }

    /// Finds a line for a pattern address (`:help :/`).
    fn range_search(
        &mut self,
        pattern: Option<&str>,
        forward: bool,
        from: usize,
    ) -> Result<usize, ExError> {
        self.search_for_line(pattern, forward, from)
    }

    /// Finds a line for `\&` (`:help :\&`).
    fn range_substitute_search(&mut self, from: usize) -> Result<usize, ExError> {
        self.search_substitute_line(from)
    }
}

/// A line as `:list` shows it: tabs as `^I`, other control characters as `^X`, and `$` at
/// the end (`:help :list`).
fn list_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 1);
    for c in line.chars() {
        match c {
            '\u{0}'..='\u{1f}' => {
                out.push('^');
                out.push(char::from(u8::try_from(u32::from(c) + 64).unwrap_or(b'?')));
            }
            '\u{7f}' => out.push_str("^?"),
            c => out.push(c),
        }
    }
    out.push('$');
    out
}

#[cfg(test)]
mod tests {
    use super::super::tests::{editor_with, editor_with_files, files_config, message_text, run};
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// Running any command line never panics and leaves the cursor on a character of its
        /// buffer (M2.1): ranges, pattern addresses, marks, and the commands themselves.
        #[test]
        fn running_any_command_line_never_panics(
            line in "([0-9.$%,;'<>/?&+ !|#*=~^\\\\gpdjmkstcnulvyx-]|\\PC){0,24}"
        ) {
            let (mut editor, _) = editor_with("one\n\ttwo\n\nfour x\nfive", 40, 10);
            editor.run_ex(&line);
            prop_assert!(editor.cursor_is_valid(), "cursor off the text after {line:?}");
        }
    }

    #[test]
    fn percent_and_hash_expand_to_file_names_with_modifiers() {
        // Checked against Vim 9.1's expand() and `:e #9`.
        let mut editor = editor_with_files(files_config(), &["a.txt", "b.txt", "sub/c.tar.gz"]);
        let expand = |editor: &mut Editor, name: &str| editor.expand_file_name(name).ok();
        assert_eq!(
            expand(&mut editor, "%:h %:t %:r %:e %:t:r %:r:r %:e:e %:~ %:."),
            Some(". a.txt a txt a a txt a.txt a.txt".to_string())
        );
        assert_eq!(
            expand(&mut editor, "#2:h #3:t %:p:h:t %:p"),
            Some(". c.tar.gz test /test/a.txt".to_string())
        );
        run(&mut editor, ":b 3<CR>");
        assert_eq!(
            expand(
                &mut editor,
                "%:t:r %:e %:e:e %:e:e:e %:r:r %:t:r:r %:r %:h %:h:h"
            ),
            Some("c.tar gz tar.gz tar.gz sub/c c sub/c.tar sub .".to_string())
        );
        assert_eq!(expand(&mut editor, "#.bak"), Some("a.txt.bak".to_string()));
        assert_eq!(
            expand(&mut editor, r"\% \#x a\b"),
            Some(r"% #x a\b".to_string())
        );
        run(&mut editor, ":e /home/u/notes/x.txt<CR>");
        assert_eq!(
            expand(&mut editor, "%:~ %:~:h"),
            Some("~/notes/x.txt ~/notes".to_string())
        );

        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        for name in ["#", "#9"] {
            assert_eq!(expand(&mut editor, name), None);
            assert_eq!(
                message_text(&editor),
                "E194: No alternate file name to substitute for '#'"
            );
        }
        run(&mut editor, ":enew<CR>");
        assert_eq!(expand(&mut editor, "%"), None);
        assert_eq!(
            message_text(&editor),
            "E499: Empty file name for '%' or '#', only works with \":p:h\""
        );
    }

    #[test]
    fn list_shows_control_characters_and_the_line_end() {
        assert_eq!(list_line("a\tb\u{1b}"), "a^Ib^[$");
        assert_eq!(list_line(""), "$");
    }
}
