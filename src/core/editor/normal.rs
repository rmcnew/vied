//! Normal-mode commands: motions, marks, jumps, and the actions that are not operators
//! (`:help motion.txt`, `:help mark-motions`, `:help change.txt`).

use crate::core::buffer::{Buffer, BufferKind, LoadState};
use crate::core::edit::motion::{self, Curswant, MotionContext, MotionOutcome, WhichWrap};
use crate::core::edit::word::Keywords;
use crate::core::edit::{
    Action, Count, Mode, Motion, MotionKind, NormalCommand, Operator, ParseContext, ParseStep,
    PutStyle,
};
use crate::core::keymap::KeyInput;
use crate::core::marks::{Jump, MarkError};
use crate::core::options::OptionId;
use crate::core::registers::{RegisterKind, RegisterName, RegisterValue};
use crate::core::text::{
    ByteCol, ByteIdx, DisplayCol, Edit, LineIdx, Position, Text, display_col_of, first_non_blank,
    next_grapheme_boundary, prev_grapheme_boundary,
};

use super::buflist::ReturnColumn;
use super::operator::{indent_of, make_indent};
use super::view::ScreenLine;
use super::visual::insert_point;
use super::windows::Leave;
use super::{END_OF_LINE, Editor};

impl Editor {
    /// Feeds one key to the Normal-mode parser and runs the command it completes.
    pub(super) fn normal_key(&mut self, key: KeyInput) {
        if self.tree_takes_key(key) {
            self.tree_key(key);
            return;
        }
        if self.list_takes_key(key) {
            self.list_key(key);
            return;
        }
        if self.agent_takes_key(key) {
            self.agent_key(key);
            return;
        }
        let context = ParseContext {
            visual: self.visual_kind(),
            recording: self.recording.is_some(),
        };
        match self.parser.feed(key, context) {
            ParseStep::Complete(command) => self.run_command(command),
            ParseStep::Pending => return,
            ParseStep::Cancelled => {}
            ParseStep::Invalid => self.fail(),
        }
        // A command waiting for the clipboard returns to Insert mode once it has run.
        if self.mode == Mode::InsertNormal && self.clipboard_wait.is_none() {
            self.resume_insert();
        }
    }

    /// Runs one Normal-mode command as one undo step (plan M1.6).
    pub(super) fn run_command(&mut self, command: NormalCommand) {
        // A search typed at the prompt runs once it has been entered.
        if let Some(forward) = super::search::typed_search(&command)
            && self.search.typed.is_none()
        {
            self.open_search_prompt(command, forward);
            return;
        }
        if self.records_redo(command) && !self.repeating {
            self.redo_pending = Some(self.redo_record(command));
        }
        match command {
            NormalCommand::Motion { motion, count } => self.run_motion(motion, count),
            NormalCommand::Scroll { scroll, count } => {
                if !self.scroll(scroll, count) {
                    self.fail();
                }
            }
            NormalCommand::SelectObject { object, count } => {
                self.visual_select_object(object, count);
            }
            NormalCommand::Operator {
                operator,
                register,
                count,
                target,
                force,
            } => self.run_operator(operator, register, count, target, force),
            NormalCommand::Action {
                action,
                count,
                register,
            } => self.run_action(action, count, register),
        }
        self.after_command();
    }

    /// Ends a command: unless an Insert session continues it, the record for `.` is
    /// complete. The undo step ends at the next typed key (see `run_typeahead`).
    pub(super) fn after_command(&mut self) {
        if self.mode.is_insert() {
            self.clamp_cursor();
            self.scroll_to_cursor();
            return;
        }
        if let Some(record) = self.redo_pending.take()
            && !self.failed
        {
            self.redo = Some(record);
        }
        self.clamp_cursor();
        self.scroll_to_cursor();
    }

    /// Returns `true` if `command` changes text, so that `.` repeats it.
    fn records_redo(&self, command: NormalCommand) -> bool {
        match command {
            NormalCommand::Operator { operator, .. } => operator.changes_text(),
            NormalCommand::Action { action, .. } => matches!(
                action,
                Action::Insert(_)
                    | Action::ReplaceChar(_)
                    | Action::Join { .. }
                    | Action::Put(_)
                    | Action::ToggleCaseChar
                    | Action::Increment { .. }
                    | Action::VisualInsert
                    | Action::VisualAppend
                    | Action::VisualReplace(_)
                    | Action::VisualJoin { .. }
                    | Action::VisualPut { .. }
            ),
            NormalCommand::Motion { .. }
            | NormalCommand::Scroll { .. }
            | NormalCommand::SelectObject { .. } => false,
        }
    }

    // ---------------------------------------------------------------------------------------
    // Motions.
    // ---------------------------------------------------------------------------------------

    fn run_motion(&mut self, motion: Motion, count: Option<Count>) {
        let switched = match motion {
            Motion::Mark { name, .. } if self.visual.is_none() => {
                match self.enter_file_mark_buffer(name) {
                    Ok(switched) => switched,
                    Err(()) => {
                        self.fail();
                        return;
                    }
                }
            }
            _ => false,
        };
        if switched
            && self.current_buffer().is_some_and(|b| {
                matches!(
                    b.load_state(),
                    LoadState::NotLoaded | LoadState::Loading { .. }
                )
            })
        {
            // The cursor goes to the mark's line when the file has been read.
            return;
        }
        let Some(outcome) = self.resolve_motion(motion, count, None) else {
            self.fail();
            return;
        };
        if motion.is_jump() && !switched {
            self.set_pcmark();
        }
        self.move_cursor(outcome);
    }

    /// `'A` to `'Z` and `` `A `` to `` `Z `` without an operator edit the mark's buffer when
    /// it is another one (Vim's `getmark()` with `changefile`), as `CTRL-^` would: the
    /// previous context mark is set first, and the buffer left must be hidden or unchanged
    /// (E37). Returns whether the window now shows another buffer, at the mark's line.
    fn enter_file_mark_buffer(&mut self, name: char) -> Result<bool, ()> {
        let Some(index) = super::persisted::file_mark_index(name) else {
            return Ok(false);
        };
        let Some((buffer, pos)) = self.file_marks.get(index).copied().flatten() else {
            return Ok(false);
        };
        if buffer == self.window.buffer() || !self.buffers.contains_key(buffer) {
            return Ok(false);
        }
        if !self.leave_tree_window() {
            return Err(());
        }
        if buffer == self.window.buffer() {
            return Ok(false);
        }
        let hidden = self.flag_option(OptionId::Hidden);
        if !hidden && self.needs_hiding(self.window.buffer()) {
            self.error("E37: No write since last change (add ! to override)");
            return Err(());
        }
        self.set_pcmark();
        if let Some(buf) = self.buffers.get_mut(buffer) {
            buf.set_last_cursor(pos);
            if buf.kind() == BufferKind::File {
                buf.set_listed(true);
            }
        }
        let leave = if hidden { Leave::Hide } else { Leave::Unload };
        self.show_buffer(buffer, leave, ReturnColumn::FirstNonBlank);
        Ok(true)
    }

    /// Moves the cursor to a motion's result, updating `curswant` as the motion says.
    pub(super) fn move_cursor(&mut self, outcome: MotionOutcome) {
        match outcome.curswant {
            Curswant::Keep => self.window.set_cursor_keep_curswant(outcome.pos),
            Curswant::Update => self.set_cursor(outcome.pos),
            Curswant::End => self.window.set_cursor(outcome.pos, END_OF_LINE),
            Curswant::Column(want) => self.window.set_cursor(outcome.pos, want),
        }
        self.clamp_cursor();
    }

    /// Finds where a motion goes from the cursor, or `None` if it fails.
    pub(super) fn resolve_motion(
        &mut self,
        motion: Motion,
        count: Option<Count>,
        operator: Option<Operator>,
    ) -> Option<MotionOutcome> {
        let cursor = self.window.cursor();
        let (motion, count) = self.over_collapsed(motion, count)?;
        match motion {
            Motion::ScreenTop | Motion::ScreenMiddle | Motion::ScreenBottom => {
                let which = match motion {
                    Motion::ScreenTop => ScreenLine::Top,
                    Motion::ScreenMiddle => ScreenLine::Middle,
                    _ => ScreenLine::Bottom,
                };
                let line = self.screen_line(which, count, operator.is_some())?;
                Some(self.line_outcome(line))
            }
            Motion::ScreenDown | Motion::ScreenUp => {
                let pos = self.screen_row_motion(motion == Motion::ScreenDown, count)?;
                Some(MotionOutcome {
                    pos,
                    kind: MotionKind::Exclusive,
                    curswant: Curswant::Keep,
                    keep_end: false,
                })
            }
            Motion::Mark { name, linewise } => self.mark_motion(name, linewise),
            Motion::DiffChange { forward } => self.diff_change_motion(forward, count),
            Motion::GitHunk { forward } => self.git_hunk_motion(forward, count),
            _ if motion.is_search() => self.search_motion(motion, count),
            _ => {
                if let Motion::Find { kind, ch } = motion {
                    self.last_find = Some((kind, ch));
                }
                let keywords = self.keywords();
                let pairs = self.matchpairs();
                let text = self.text()?;
                let context = self.motion_context(text, &keywords, &pairs, operator);
                motion::apply(&context, cursor, motion, count).ok()
            }
        }
    }

    /// `j`, `k`, `+`, and `-` count a region that diff mode collapsed as one line and reach
    /// it at its first line (as Vim's `cursor_down()` counts a closed fold): the motion
    /// with the count of buffer lines that does that. Returns `None` if the cursor cannot
    /// move.
    fn over_collapsed(
        &self,
        motion: Motion,
        count: Option<Count>,
    ) -> Option<(Motion, Option<Count>)> {
        let down = match motion {
            Motion::Down | Motion::NextLine => true,
            Motion::Up | Motion::PrevLine => false,
            _ => return Some((motion, count)),
        };
        let line = self.window.cursor().line.get();
        let n = count.map_or(1, Count::get);
        let Some(target) = self.fold_line_step(line, n, down) else {
            return Some((motion, count));
        };
        let steps = Count::new(target.abs_diff(line))?;
        let motion = match (motion, target > line) {
            (Motion::Down | Motion::Up, true) => Motion::Down,
            (Motion::Down | Motion::Up, false) => Motion::Up,
            (_, true) => Motion::NextLine,
            (_, false) => Motion::PrevLine,
        };
        Some((motion, Some(steps)))
    }

    /// A linewise outcome on `line`: its first non-blank with 'startofline', else the
    /// column of `curswant`.
    fn line_outcome(&self, line: LineIdx) -> MotionOutcome {
        let tabstop = self.tabstop();
        let sol = self.startofline();
        let slice = self.text().and_then(|t| t.line(line));
        let (col, curswant) = match slice {
            Some(slice) if sol => (first_non_blank(slice), Curswant::Update),
            Some(slice) => (
                crate::core::text::byte_col_at(slice, self.window.curswant(), tabstop),
                Curswant::Keep,
            ),
            None => (ByteCol::ZERO, Curswant::Update),
        };
        MotionOutcome {
            pos: Position::new(line, col),
            kind: MotionKind::Linewise,
            curswant,
            keep_end: false,
        }
    }

    pub(super) fn motion_context<'a>(
        &self,
        text: &'a Text,
        keywords: &'a Keywords,
        pairs: &'a [(char, char)],
        operator: Option<Operator>,
    ) -> MotionContext<'a> {
        let whichwrap = self.list_option(OptionId::WhichWrap);
        let curswant = self.window.curswant();
        MotionContext {
            text,
            keywords,
            tabstop: self.tabstop(),
            whichwrap: WhichWrap::from_items(whichwrap.iter().map(String::as_str)),
            matchpairs: pairs,
            operator,
            visual: self.visual.is_some(),
            startofline: self.startofline(),
            curswant: (curswant != END_OF_LINE).then_some(curswant),
            last_find: self.last_find,
        }
    }

    pub(super) fn matchpairs(&self) -> Vec<(char, char)> {
        self.list_option(OptionId::MatchPairs)
            .iter()
            .filter_map(|item| {
                let mut chars = item.chars();
                let open = chars.next()?;
                (chars.next()? == ':').then_some(())?;
                let close = chars.next()?;
                Some((open, close))
            })
            .collect()
    }

    // ---------------------------------------------------------------------------------------
    // Marks and jumps (`:help mark-motions`, `:help jumplist`).
    // ---------------------------------------------------------------------------------------

    /// Records the cursor as the previous context mark and in the jump list (Vim's
    /// `setpcmark()`).
    pub(super) fn set_pcmark(&mut self) {
        // `:g` sets the mark once, before it runs its command (Vim's setpcmark()).
        if self.global.is_some() {
            return;
        }
        let pos = self.window.cursor();
        self.pcmark = Some(pos);
        let buffer = self.window.buffer();
        self.window.jumps_mut().push(Jump { buffer, pos });
    }

    /// Returns a mark's position in the window's buffer.
    pub(super) fn mark_position(&mut self, name: char) -> Result<Position, MarkError> {
        let buffer = self.window.buffer();
        let marks = self
            .current_buffer()
            .map(Buffer::marks)
            .ok_or(MarkError::NotSet)?;
        let pos = match name {
            'a'..='z' => marks.get(name),
            'A'..='Z' | '0'..='9' => {
                let index = super::persisted::file_mark_index(name).unwrap_or(0);
                match self.file_marks.get(index).copied().flatten() {
                    Some((b, pos)) if b == buffer => Some(pos),
                    // A motion without an operator has gone to the mark's buffer first
                    // (`enter_file_mark_buffer`); operators and ranges stay in theirs.
                    Some(_) => return Err(MarkError::NotSet),
                    None => None,
                }
            }
            '\'' | '`' => Some(
                self.pcmark
                    .unwrap_or(Position::new(LineIdx::ZERO, ByteCol::ZERO)),
            ),
            '[' => marks.change_start,
            ']' => marks.change_end,
            '<' => marks.visual_start,
            '>' => marks.visual_end,
            '.' => marks.last_change,
            '^' => marks.last_insert,
            '"' => Some(
                marks
                    .last_exit
                    .unwrap_or(Position::new(LineIdx::ZERO, ByteCol::ZERO)),
            ),
            _ => return Err(MarkError::Unknown),
        };
        let pos = pos.ok_or(MarkError::NotSet)?;
        let text = self.text().ok_or(MarkError::NotSet)?;
        if pos.line > text.last_line() {
            return Err(MarkError::InvalidLine);
        }
        Ok(pos)
    }

    fn mark_motion(&mut self, name: char, linewise: bool) -> Option<MotionOutcome> {
        let pos = match self.mark_position(name) {
            Ok(pos) => pos,
            Err(error) => {
                self.error(error.to_string());
                return None;
            }
        };
        if linewise {
            let slice = self.text()?.line(pos.line)?;
            return Some(MotionOutcome {
                pos: Position::new(pos.line, first_non_blank(slice)),
                kind: MotionKind::Linewise,
                curswant: Curswant::Update,
                keep_end: false,
            });
        }
        let len = self.text()?.line_len(pos.line)?;
        let col = pos.col.min(ByteCol::new(len));
        Some(MotionOutcome {
            pos: Position::new(pos.line, col),
            kind: MotionKind::Exclusive,
            curswant: Curswant::Update,
            keep_end: false,
        })
    }

    pub(super) fn set_mark(&mut self, name: char) {
        let pos = self.window.cursor();
        let buffer = self.window.buffer();
        match name {
            'a'..='z' => {
                if let Some(buf) = self.buffers.get_mut(buffer) {
                    buf.marks_mut().set(name, pos);
                }
            }
            'A'..='Z' => {
                let index = usize::from(u8::try_from(name).unwrap_or(b'A') - b'A');
                if let Some(slot) = self.file_marks.get_mut(index) {
                    *slot = Some((buffer, pos));
                }
            }
            '\'' | '`' => self.set_pcmark(),
            '[' | ']' | '<' | '>' => {
                if let Some(buf) = self.buffers.get_mut(buffer) {
                    let marks = buf.marks_mut();
                    let slot = match name {
                        '[' => &mut marks.change_start,
                        ']' => &mut marks.change_end,
                        '<' => &mut marks.visual_start,
                        _ => &mut marks.visual_end,
                    };
                    *slot = Some(pos);
                }
            }
            _ => self.fail(),
        }
    }

    fn jump_older(&mut self, count: usize) {
        let current = Jump {
            buffer: self.window.buffer(),
            pos: self.window.cursor(),
        };
        match self.window.jumps_mut().older(count, current) {
            Some(jump) => self.go_to_jump(jump),
            None => self.fail(),
        }
    }

    fn jump_newer(&mut self, count: usize) {
        match self.window.jumps_mut().newer(count) {
            Some(jump) => self.go_to_jump(jump),
            None => self.fail(),
        }
    }

    /// Goes to a place in the jump list; one in another buffer edits that buffer, as Vim's
    /// `buflist_getfile()` does, so the buffer left must be hidden or unchanged (E37).
    fn go_to_jump(&mut self, jump: Jump) {
        // The tree's window shows only the tree.
        if jump.buffer != self.window.buffer()
            && (!self.buffers.contains_key(jump.buffer) || !self.leave_tree_window())
        {
            self.fail();
            return;
        }
        if jump.buffer != self.window.buffer() {
            let hidden = self.flag_option(OptionId::Hidden);
            if !hidden && self.needs_hiding(self.window.buffer()) {
                self.error("E37: No write since last change (add ! to override)");
                self.fail();
                return;
            }
            if let Some(buf) = self.buffers.get_mut(jump.buffer) {
                buf.set_last_cursor(jump.pos);
                // As Vim's do_ecmd(): a file's buffer that is edited is listed, such as one
                // made for a jump of an earlier session.
                if buf.kind() == BufferKind::File {
                    buf.set_listed(true);
                }
            }
            let leave = if hidden { Leave::Hide } else { Leave::Unload };
            self.show_buffer(jump.buffer, leave, ReturnColumn::LineStart);
            if self.current_buffer().is_some_and(|b| {
                matches!(
                    b.load_state(),
                    LoadState::NotLoaded | LoadState::Loading { .. }
                )
            }) {
                return;
            }
        } else {
            self.pcmark = Some(self.window.cursor());
        }
        let pos = self.clamped(jump.pos);
        self.set_cursor(pos);
    }

    fn change_list(&mut self, count: usize, older: bool) {
        let result = self
            .buffers
            .get_mut(self.window.buffer())
            .map(|b| b.marks_mut().step_change(count, older));
        match result {
            Some(Ok(pos)) => {
                let pos = self.clamped(pos);
                self.set_cursor(pos);
            }
            Some(Err(error)) => self.error(error.to_string()),
            None => self.fail(),
        }
    }

    /// Clamps a stored position to the text: an existing line, a column within it.
    pub(super) fn clamped(&self, pos: Position) -> Position {
        let Some(text) = self.text() else {
            return pos;
        };
        let line = pos.line.min(text.last_line());
        let len = text.line_len(line).unwrap_or(0);
        Position::new(line, pos.col.min(ByteCol::new(len)))
    }

    // ---------------------------------------------------------------------------------------
    // Actions.
    // ---------------------------------------------------------------------------------------

    fn run_action(&mut self, action: Action, count: Option<Count>, register: Option<RegisterName>) {
        let n = count.map_or(1, Count::get);
        match action {
            Action::Insert(entry) => self.start_insert(entry, count),
            Action::ReplaceChar(c) => self.replace_chars(c, n),
            Action::Join { spaces } => self.join_command(count, spaces),
            Action::Put(style) => self.put(register, n, style),
            Action::ToggleCaseChar => self.toggle_case_chars(n),
            Action::Undo => self.undo(n),
            Action::Redo => self.redo(n),
            Action::UndoLine => self.undo_line(),
            Action::UndoOlder => self.undo_chronological(n, true),
            Action::UndoNewer => self.undo_chronological(n, false),
            Action::Increment { negative } => self.increment(n, negative),
            Action::ShowAscii => self.show_ascii(),
            Action::ShowUtf8 => self.show_utf8(),
            Action::FileInfo => self.file_info(),
            Action::Visual(kind) => self.start_visual(kind, count),
            Action::Reselect => self.reselect(),
            Action::SelectionOtherEnd => self.visual_other_end(false),
            Action::SelectionOtherCorner => self.visual_other_end(true),
            Action::VisualInsert => self.visual_insert(false),
            Action::VisualAppend => self.visual_insert(true),
            Action::VisualReplace(c) => self.visual_replace(c),
            Action::VisualJoin { spaces } => self.visual_join(spaces),
            Action::VisualPut { keep_register } => self.visual_put(register, n, keep_register),
            Action::ExitVisual => self.exit_visual(),
            Action::CommandLine => self.enter_command_line(count),
            Action::Repeat => self.repeat_last(count),
            Action::Record(name) => self.start_recording(name),
            Action::StopRecording => self.stop_recording(),
            Action::Execute(name) => self.execute_register(name, n),
            Action::SetMark(name) => self.set_mark(name),
            Action::JumpOlder => self.jump_older(n),
            Action::JumpNewer => self.jump_newer(n),
            Action::ChangeOlder => self.change_list(n, true),
            Action::ChangeNewer => self.change_list(n, false),
            Action::WriteQuit => self.write_quit(),
            Action::QuitDiscard => self.quit(true),
            Action::Redraw => {
                self.redraw = true;
                self.clear_message();
            }
            Action::SubstituteRepeat => self.substitute_repeat(count),
            Action::SubstituteAll => self.substitute_all(),
            Action::Alternate => self.edit_alternate(count),
            Action::JumpToTag => self.jump_to_tag(),
            Action::PopTag => self.pop_tag(n),
            Action::Help => self.help_key(),
            Action::Keyword => self.keyword_lookup(count),
            Action::Suspend => self.suspend(),
            Action::TabNext => self.tab_key(true, count),
            Action::TabPrevious => self.tab_key(false, count),
            Action::Window(command) => self.window_command(command, count),
            Action::DiffGet => self.diff_get_put_key(false, count),
            Action::DiffPut => self.diff_get_put_key(true, count),
            Action::Fold(command) => self.fold_command(command),
        }
    }

    /// `r`: replaces `n` characters with `c`; `r<CR>` replaces them with one line break
    /// (`:help r`).
    fn replace_chars(&mut self, c: char, n: usize) {
        let cursor = self.window.cursor();
        let Some(text) = self.text() else {
            return;
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let len = line.len_bytes();
        let mut end = cursor.col.get();
        for _ in 0..n {
            if end >= len {
                self.fail();
                return;
            }
            end = next_grapheme_boundary(line, end).unwrap_or(len);
        }
        let Ok(start) = text.position_to_byte(cursor) else {
            return;
        };
        let end_byte = ByteIdx::new(start.get() + (end - cursor.col.get()));
        if c == '\n' {
            // Vim types the line break in Insert mode and then <Esc> (`:help r`): with
            // 'autoindent' the new line takes the indent and the blanks that followed the
            // replaced characters are dropped; an indent left alone on its line is removed
            // again, and <Esc> moves the cursor one left.
            let mut indent = self.autoindent_for(cursor.line);
            let line_text = line.to_string();
            let after = line_text.get(end..).unwrap_or("");
            let skipped = if indent.is_empty() && !self.flag_option(OptionId::AutoIndent) {
                0
            } else {
                after.len() - after.trim_start_matches([' ', '\t']).len()
            };
            if after.len() == skipped {
                indent.clear();
            }
            let to = ByteIdx::new(end_byte.get() + skipped);
            let replacement = format!("\n{indent}");
            if self
                .apply_edits(vec![Edit::new(start..to, replacement)])
                .is_some()
            {
                let line = LineIdx::new(cursor.line.get() + 1);
                let col = ByteCol::new(indent.len().saturating_sub(1));
                self.set_cursor(Position::new(line, col));
                self.set_change_marks(Position::new(line, ByteCol::ZERO), self.window.cursor());
            }
            return;
        }
        let replacement: String = std::iter::repeat_n(c, n).collect();
        if self
            .apply_edits(vec![Edit::new(start..end_byte, replacement)])
            .is_some()
        {
            let last = cursor.col.get() + c.len_utf8() * (n - 1);
            let pos = Position::new(cursor.line, ByteCol::new(last));
            self.set_cursor(pos);
            self.set_change_marks(cursor, pos);
        }
    }

    /// The indent a new line below `line` gets: its indent with 'autoindent', else none.
    pub(super) fn autoindent_for(&self, line: LineIdx) -> String {
        if !self.flag_option(OptionId::AutoIndent) {
            return String::new();
        }
        let Some(slice) = self.text().and_then(|t| t.line(line)) else {
            return String::new();
        };
        let line_text = slice.to_string();
        let indent_len = line_text.len() - line_text.trim_start_matches([' ', '\t']).len();
        line_text.get(..indent_len).unwrap_or("").to_string()
    }

    /// `J` and `gJ` (`:help J`): join `count` lines (at least two).
    fn join_command(&mut self, count: Option<Count>, spaces: bool) {
        let mut n = count.map_or(2, |c| c.get().max(2));
        let line = self.window.cursor().line.get();
        let last = self.text().map_or(0, |t| t.last_line().get());
        if line + n - 1 > last {
            if n <= 2 {
                self.fail();
                return;
            }
            n = last - line + 1;
        }
        self.join_lines(LineIdx::new(line), n, spaces);
    }

    /// Joins `n` lines starting at `first` (Vim's `do_join()`), and puts the cursor where the
    /// last line was joined.
    pub(super) fn join_lines(&mut self, first: LineIdx, n: usize, spaces: bool) -> bool {
        if n < 2 {
            return true;
        }
        let joinspaces = self.flag_option(OptionId::JoinSpaces);
        let Some(text) = self.text() else {
            return false;
        };
        let mut edits = Vec::new();
        let Some(first_line) = text.line(first) else {
            return false;
        };
        let mut joined = first_line.to_string();
        let mut cursor_col = 0;
        for offset in 1..n {
            let line = LineIdx::new(first.get() + offset);
            let Some(slice) = text.line(line) else {
                break;
            };
            let Ok(break_at) = text.line_to_byte(line) else {
                break;
            };
            // The line break before `line` is at `break_at - 1`.
            let next = slice.to_string();
            let removed_white = if spaces {
                next.len() - next.trim_start_matches([' ', '\t']).len()
            } else {
                0
            };
            let rest = next.get(removed_white..).unwrap_or("");
            let mut insert = String::new();
            if spaces && !rest.is_empty() && !rest.starts_with(')') && !joined.is_empty() {
                let mut end1 = joined.chars().next_back();
                let end2 = joined.chars().rev().nth(1);
                if end1 == Some(' ') {
                    end1 = end2;
                } else if end1 != Some('\t') {
                    insert.push(' ');
                }
                if end1 != Some('\t') && joinspaces && matches!(end1, Some('.' | '?' | '!')) {
                    insert.push(' ');
                }
            }
            let from = ByteIdx::new(break_at.get() - 1);
            let to = ByteIdx::new(break_at.get() + removed_white);
            cursor_col = joined.len();
            edits.push(Edit::new(from..to, insert.clone()));
            joined.push_str(&insert);
            joined.push_str(rest);
        }
        let end_line_len = joined.len();
        if self.apply_edits(edits).is_none() {
            return false;
        }
        let start = Position::new(first, ByteCol::ZERO);
        let end = Position::new(first, ByteCol::new(end_line_len));
        self.set_change_marks(start, end);
        let pos = self.clamped(Position::new(first, ByteCol::new(cursor_col)));
        self.set_cursor(pos);
        self.clamp_cursor();
        true
    }

    /// Sets the `'[` and `']` marks.
    pub(super) fn set_change_marks(&mut self, start: Position, end: Position) {
        if let Some(buf) = self.buffers.get_mut(self.window.buffer()) {
            buf.marks_mut().change_start = Some(start);
            buf.marks_mut().change_end = Some(end);
        }
    }

    /// `~` without 'tildeop': switches the case of `n` characters and moves right.
    fn toggle_case_chars(&mut self, n: usize) {
        let cursor = self.window.cursor();
        let Some(text) = self.text() else {
            return;
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let len = line.len_bytes();
        if len == 0 {
            self.fail();
            return;
        }
        let mut end = cursor.col.get();
        for _ in 0..n {
            if end >= len {
                break;
            }
            end = next_grapheme_boundary(line, end).unwrap_or(len);
        }
        let line_text = line.to_string();
        let old = line_text.get(cursor.col.get()..end).unwrap_or("");
        let new: String = old.chars().map(toggle_case).collect();
        let Ok(start) = text.position_to_byte(cursor) else {
            return;
        };
        let range = start..ByteIdx::new(start.get() + old.len());
        let new_len = new.len();
        if new != old {
            if self.apply_edits(vec![Edit::new(range, new)]).is_none() {
                return;
            }
            let last = Position::new(cursor.line, ByteCol::new(cursor.col.get() + new_len));
            self.set_change_marks(cursor, last);
        }
        let pos = Position::new(cursor.line, ByteCol::new(cursor.col.get() + new_len));
        self.set_cursor(pos);
        self.clamp_cursor();
    }

    /// `ga` (`:help ga`).
    fn show_ascii(&mut self) {
        let cursor = self.window.cursor();
        let Some(line) = self.text().and_then(|t| t.line(cursor.line)) else {
            return;
        };
        let line_text = line.to_string();
        let end = next_grapheme_boundary(line, cursor.col.get()).unwrap_or(line_text.len());
        let cluster = line_text.get(cursor.col.get()..end).unwrap_or("");
        let mut parts = Vec::new();
        for (i, c) in cluster.chars().enumerate() {
            let code = u32::from(c);
            let shown = match c {
                '\0'..='\x1f' => format!("^{}", char::from_u32(code + 64).unwrap_or('?')),
                '\x7f' => "^?".to_string(),
                _ => c.to_string(),
            };
            let part = if code < 0x80 {
                format!("<{shown}>  {code},  Hex {code:02x},  Octal {code:03o}")
            } else if code < 0x10000 {
                format!("<{shown}> {code}, Hex {code:04x}, Octal {code:o}")
            } else {
                format!("<{shown}> {code}, Hex {code:08x}, Octal {code:o}")
            };
            parts.push(if i == 0 {
                part
            } else {
                format!(" < {}", &part[1..])
            });
        }
        if parts.is_empty() {
            self.info("NUL");
        } else {
            self.info(parts.concat());
        }
    }

    /// `g8` (`:help g8`).
    fn show_utf8(&mut self) {
        let cursor = self.window.cursor();
        let Some(line) = self.text().and_then(|t| t.line(cursor.line)) else {
            return;
        };
        let line_text = line.to_string();
        let end = next_grapheme_boundary(line, cursor.col.get()).unwrap_or(line_text.len());
        let cluster = line_text.get(cursor.col.get()..end).unwrap_or("");
        if cluster.is_empty() {
            self.info("NUL");
            return;
        }
        let shown: Vec<String> = cluster
            .chars()
            .map(|c| {
                let mut buf = [0; 4];
                c.encode_utf8(&mut buf)
                    .bytes()
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        self.info(shown.join(" + "));
    }

    /// `<C-g>` (`:help CTRL-G`), in the form Vim uses with 'ruler'.
    pub(super) fn file_info(&mut self) {
        let Some(buf) = self.current_buffer() else {
            return;
        };
        let mut text = format!("\"{}\"", buf.display_name());
        let modified = buf.is_modified();
        let read_only = self.flag_option(OptionId::ReadOnly);
        let not_edited = buf.is_not_edited();
        text.push_str(if modified { " [Modified]" } else { " " });
        if not_edited {
            text.push_str("[Not edited]");
        }
        if read_only {
            text.push_str("[readonly]");
        }
        if modified || not_edited || read_only {
            text.push(' ');
        }
        let buf_text = buf.text();
        if buf_text.is_empty() {
            text.push_str("--No lines in buffer--");
        } else {
            let lines = buf_text.len_lines();
            let line = self.window.cursor().line.get() + 1;
            let percent = line * 100 / lines.max(1);
            let noun = if lines == 1 { "line" } else { "lines" };
            text.push_str(&format!("{lines} {noun} --{percent}%--"));
        }
        self.info(text);
    }

    /// Pasted text in Normal mode goes in before the cursor, like `P`, as one undo step.
    pub(super) fn paste_normal(&mut self, text: &str) {
        if matches!(self.mode, crate::core::edit::Mode::Visual(_)) {
            self.leave_visual_quietly();
        }
        let value = RegisterValue::charwise(&text.replace("\r\n", "\n").replace('\r', "\n"));
        self.put_value(
            &value,
            1,
            PutStyle {
                before: true,
                cursor_after: false,
                indent: false,
            },
        );
        self.commit_undo();
        self.clamp_cursor();
        self.scroll_to_cursor();
    }

    // ---------------------------------------------------------------------------------------
    // Put (`:help p`).
    // ---------------------------------------------------------------------------------------

    fn put(&mut self, register: Option<RegisterName>, count: usize, style: PutStyle) {
        let name = self.put_register(register);
        let resume = super::repeat::Resume::Command(NormalCommand::Action {
            action: Action::Put(style),
            count: std::num::NonZeroUsize::new(count),
            register,
        });
        if self.needs_clipboard(name, resume) {
            return;
        }
        let Some(value) = self.registers.get(name) else {
            self.error(format!("E353: Nothing in register {}", name.to_char()));
            return;
        };
        self.put_value(&value, count, style);
    }

    /// Puts `value` `count` times at the cursor.
    pub(super) fn put_value(&mut self, value: &RegisterValue, count: usize, style: PutStyle) {
        if !self.check_repeated_size(put_size(value), count) {
            return;
        }
        match value.kind() {
            RegisterKind::Linewise => self.put_lines(value.lines(), count, style),
            RegisterKind::Charwise => self.put_chars(value.lines(), count, style),
            RegisterKind::Blockwise { width } => self.put_block(value.lines(), width, count, style),
        }
    }

    fn put_lines(&mut self, lines: &[String], count: usize, style: PutStyle) {
        let cursor = self.window.cursor();
        let Some(text) = self.text() else {
            return;
        };
        let mut lines: Vec<String> = lines.to_vec();
        if style.indent {
            // ]p and [p: shift the lines so the first has the cursor line's indent.
            let tabstop = self.tabstop();
            let target = text
                .line(cursor.line)
                .map_or(0, |l| indent_of(&l.to_string(), tabstop));
            let first = lines.first().map_or(0, |l| indent_of(l, tabstop));
            let expandtab = self.flag_option(OptionId::ExpandTab);
            for line in &mut lines {
                let current = indent_of(line, tabstop);
                let width = (current + target).saturating_sub(first);
                let rest = line.trim_start_matches([' ', '\t']).to_string();
                *line = format!("{}{rest}", make_indent(width, expandtab, tabstop));
            }
        }
        let mut block = String::new();
        for _ in 0..count {
            for line in &lines {
                block.push_str(line);
                block.push('\n');
            }
        }
        let total = lines.len() * count;
        let last = text.last_line();
        let (insert_line, edit) = if style.before {
            let Ok(at) = text.line_to_byte(cursor.line) else {
                return;
            };
            (cursor.line, Edit::insert(at, block))
        } else if cursor.line == last {
            // After the last line, which has no line break of its own.
            let at = ByteIdx::new(text.len_bytes());
            let mut joined = String::from("\n");
            joined.push_str(block.strip_suffix('\n').unwrap_or(&block));
            (LineIdx::new(last.get() + 1), Edit::insert(at, joined))
        } else {
            let next = LineIdx::new(cursor.line.get() + 1);
            let Ok(at) = text.line_to_byte(next) else {
                return;
            };
            (next, Edit::insert(at, block))
        };
        if self.apply_edits(vec![edit]).is_none() {
            return;
        }
        let end_line = LineIdx::new(insert_line.get() + total - 1);
        let end_len = self.text().and_then(|t| t.line_len(end_line)).unwrap_or(0);
        self.set_change_marks(
            Position::new(insert_line, ByteCol::ZERO),
            Position::new(end_line, ByteCol::new(end_len.saturating_sub(1))),
        );
        if style.cursor_after {
            let after = LineIdx::new(end_line.get() + 1);
            let last = self.text().map_or(after, Text::last_line);
            self.set_cursor(Position::new(after.min(last), ByteCol::ZERO));
            if after > last {
                // Vim puts the cursor below the last line, which is not a line; the last
                // line's start is the nearest place.
                self.set_cursor(Position::new(last, ByteCol::ZERO));
            }
        } else {
            self.put_cursor_on_line(insert_line, true);
        }
        self.report_lines(total, "more line", "more lines");
    }

    fn put_chars(&mut self, lines: &[String], count: usize, style: PutStyle) {
        let cursor = self.window.cursor();
        let Some(text) = self.text() else {
            return;
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let len = line.len_bytes();
        let col = if style.before || len == 0 {
            cursor.col.get()
        } else {
            next_grapheme_boundary(line, cursor.col.get()).unwrap_or(len)
        };
        let piece = lines.join("\n");
        let inserted = piece.repeat(count);
        let Ok(at) = text.position_to_byte(Position::new(cursor.line, ByteCol::new(col))) else {
            return;
        };
        let start = Position::new(cursor.line, ByteCol::new(col));
        let line_breaks = inserted.matches('\n').count();
        let tail_len = inserted.rsplit('\n').next().map_or(0, str::len);
        let inserted_len = inserted.len();
        if inserted.is_empty() {
            return;
        }
        if self.apply_edits(vec![Edit::insert(at, inserted)]).is_none() {
            return;
        }
        let end_line = LineIdx::new(cursor.line.get() + line_breaks);
        let end_col = if line_breaks == 0 {
            col + inserted_len
        } else {
            tail_len
        };
        let after = Position::new(end_line, ByteCol::new(end_col));
        let last_char = self
            .text()
            .and_then(|t| t.line(end_line))
            .and_then(|l| prev_grapheme_boundary(l, end_col))
            .unwrap_or(0);
        self.set_change_marks(start, Position::new(end_line, ByteCol::new(last_char)));
        if style.cursor_after {
            self.set_cursor(after);
        } else if line_breaks == 0 {
            self.set_cursor(Position::new(end_line, ByteCol::new(last_char)));
        } else {
            self.set_cursor(start);
        }
    }

    fn put_block(&mut self, lines: &[String], width: usize, count: usize, style: PutStyle) {
        let cursor = self.window.cursor();
        let tabstop = self.tabstop();
        let Some(text) = self.text() else {
            return;
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let len = line.len_bytes();
        let col = if style.before || len == 0 {
            cursor.col.get()
        } else {
            next_grapheme_boundary(line, cursor.col.get()).unwrap_or(len)
        };
        let start_vcol = display_col_of(line, ByteCol::new(col), tabstop);
        let mut edits = Vec::new();
        let mut appended_lines = String::new();
        let last = text.last_line().get();
        for (i, piece) in lines.iter().enumerate() {
            let piece_width = crate::core::text::visible_width(piece);
            let mut row = String::new();
            for c in 0..count {
                row.push_str(piece);
                if c + 1 < count {
                    row.push_str(&" ".repeat(width.saturating_sub(piece_width)));
                }
            }
            let line_idx = cursor.line.get() + i;
            if line_idx > last {
                // Past the end of the text: new lines padded to the column.
                appended_lines.push('\n');
                appended_lines.push_str(&" ".repeat(start_vcol.get()));
                appended_lines.push_str(&row);
                continue;
            }
            let Some(slice) = text.line(LineIdx::new(line_idx)) else {
                continue;
            };
            let point = insert_point(slice, start_vcol.get(), tabstop);
            // Only a tab is split into spaces; another straddling character moves after the
            // block, as in Vim.
            let splits_tab = slice.get_byte(point.range.start) == Some(b'\t');
            let (at, after) = if point.after.is_empty() || splits_tab {
                (point.range, point.after)
            } else {
                (point.range.start..point.range.start, String::new())
            };
            let pad = point.before;
            let Ok(base) = text.line_to_byte(LineIdx::new(line_idx)) else {
                continue;
            };
            let at_end = at.end == slice.len_bytes() && at.start == at.end;
            // Text after the block is padded so that later columns stay aligned.
            let trailing = if at_end {
                String::new()
            } else {
                " ".repeat((width * count).saturating_sub(crate::core::text::visible_width(&row)))
            };
            let replacement = format!("{pad}{row}{trailing}{after}");
            edits.push(Edit::new(
                ByteIdx::new(base.get() + at.start)..ByteIdx::new(base.get() + at.end),
                replacement,
            ));
        }
        if !appended_lines.is_empty() {
            edits.push(Edit::insert(ByteIdx::new(text.len_bytes()), appended_lines));
        }
        if self.apply_edits(edits).is_none() {
            return;
        }
        let start = self.clamped(Position::new(cursor.line, ByteCol::new(col)));
        let end_line = LineIdx::new(cursor.line.get() + lines.len().saturating_sub(1));
        self.set_change_marks(
            start,
            self.clamped(Position::new(end_line, ByteCol::new(col))),
        );
        if style.cursor_after {
            let end_vcol = DisplayCol::new(start_vcol.get() + width * count);
            let tabstop = self.tabstop();
            let after_line = end_line;
            if let Some(slice) = self.text().and_then(|t| t.line(after_line)) {
                let col = crate::core::text::byte_col_at(slice, end_vcol, tabstop);
                self.set_cursor(Position::new(after_line, col));
            }
        } else {
            self.set_cursor(start);
        }
    }

    /// Shows "N more lines" and similar when more than 'report' lines changed.
    pub(super) fn report_lines(&mut self, n: usize, one: &str, many: &str) {
        // `:g` reports once, when it ends (Vim's msgmore()).
        if n > self.number_option(OptionId::Report) && self.global.is_none() {
            let noun = if n == 1 { one } else { many };
            self.info(format!("{n} {noun}"));
        }
    }

    // ---------------------------------------------------------------------------------------
    // CTRL-A and CTRL-X (`:help CTRL-A`).
    // ---------------------------------------------------------------------------------------

    fn increment(&mut self, n: usize, negative: bool) {
        let cursor = self.window.cursor();
        let formats = self.list_option(OptionId::NrFormats);
        let Some(text) = self.text() else {
            return;
        };
        let Some(line) = text.line(cursor.line) else {
            return;
        };
        let line_text = line.to_string();
        let Some(found) = find_number(&line_text, cursor.col.get(), &formats) else {
            self.fail();
            return;
        };
        let delta = i128::try_from(n).unwrap_or(i128::MAX);
        let delta = if negative { -delta } else { delta };
        let replacement = found.apply(delta);
        let Ok(base) = text.line_to_byte(cursor.line) else {
            return;
        };
        let range = ByteIdx::new(base.get() + found.start)..ByteIdx::new(base.get() + found.end);
        let start = found.start;
        let new_len = replacement.len();
        if self
            .apply_edits(vec![Edit::new(range, replacement)])
            .is_none()
        {
            return;
        }
        let end = Position::new(cursor.line, ByteCol::new(start + new_len.saturating_sub(1)));
        self.set_change_marks(Position::new(cursor.line, ByteCol::new(start)), end);
        self.set_cursor(end);
    }
}

/// Switches the case of one character; characters whose case change is longer stay.
/// Vim's `~` for one character: a character with a lowercase form becomes it, else one with
/// an uppercase form becomes that (Vim's swapchar()).
/// The most bytes one copy of `value` adds when put: its lines with their line breaks, and
/// for a block the padding that keeps the copies aligned.
pub(super) fn put_size(value: &RegisterValue) -> usize {
    let lines = value.lines();
    let text = lines
        .iter()
        .fold(0usize, |sum, line| sum.saturating_add(line.len() + 1));
    match value.kind() {
        RegisterKind::Blockwise { width } => text.saturating_add(lines.len().saturating_mul(width)),
        RegisterKind::Charwise | RegisterKind::Linewise => text,
    }
}

pub(super) fn toggle_case(c: char) -> char {
    let lower = to_lower(c);
    if lower == c { to_upper(c) } else { lower }
}

/// Vim's one-character uppercase mapping (utf_toupper()): Unicode's simple mapping, which
/// keeps characters whose uppercase form is longer (`ﬁ`, `ŉ`), with `ß` → `ẞ` as in Vim's
/// table.
pub(super) fn to_upper(c: char) -> char {
    match c {
        'ß' => 'ẞ',
        // Greek with ypogegrammeni: the simple mapping is the titlecase letter, where the
        // full mapping has two characters.
        '\u{1F80}'..='\u{1F87}' | '\u{1F90}'..='\u{1F97}' | '\u{1FA0}'..='\u{1FA7}' => {
            char::from_u32(u32::from(c) + 8).unwrap_or(c)
        }
        '\u{1FB3}' => '\u{1FBC}',
        '\u{1FC3}' => '\u{1FCC}',
        '\u{1FF3}' => '\u{1FFC}',
        _ => single(c.to_uppercase()).unwrap_or(c),
    }
}

/// Vim's one-character lowercase mapping (utf_tolower()): Unicode's simple mapping, except
/// that Vim's table keeps the Latin titlecase digraphs.
pub(super) fn to_lower(c: char) -> char {
    match c {
        '\u{130}' => 'i',
        '\u{1C5}' | '\u{1C8}' | '\u{1CB}' | '\u{1F2}' => c,
        _ => single(c.to_lowercase()).unwrap_or(c),
    }
}

fn single(mut chars: impl Iterator<Item = char>) -> Option<char> {
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}

/// A number found for `<C-a>` and `<C-x>`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FoundNumber {
    /// Byte range of the text to replace, including a minus sign.
    start: usize,
    end: usize,
    kind: NumberKind,
    /// The digits, without prefix and sign.
    digits: String,
    negative: bool,
    /// The prefix (`0x`, `0B`, or `0` for octal).
    prefix: String,
    unsigned: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NumberKind {
    Decimal,
    Hex,
    Octal,
    Binary,
    Alpha,
}

impl FoundNumber {
    fn apply(&self, delta: i128) -> String {
        match self.kind {
            NumberKind::Alpha => {
                let c = self.digits.chars().next().unwrap_or('a');
                let base = if c.is_ascii_uppercase() { b'A' } else { b'a' };
                let offset = i128::from(u8::try_from(c).unwrap_or(base) - base);
                let new = (offset + delta).clamp(0, 25);
                let new = u8::try_from(new).unwrap_or(0);
                char::from(base + new).to_string()
            }
            NumberKind::Decimal => {
                let (magnitude, negative) = self.add(10, delta);
                let magnitude = magnitude.to_string();
                // Leading zeros keep the width (`:help nrformats`, when octal does not
                // apply).
                let width = if self.digits.starts_with('0') && self.digits.len() > 1 {
                    self.digits.len()
                } else {
                    0
                };
                let sign = if negative { "-" } else { "" };
                format!("{sign}{magnitude:0>width$}")
            }
            NumberKind::Hex | NumberKind::Octal | NumberKind::Binary => {
                let radix = match self.kind {
                    NumberKind::Hex => 16,
                    NumberKind::Octal => 8,
                    _ => 2,
                };
                let (new, _) = self.add(radix, delta);
                let width = self.digits.len();
                let digits = match self.kind {
                    NumberKind::Hex => {
                        let upper = self
                            .digits
                            .chars()
                            .rev()
                            .find(char::is_ascii_alphabetic)
                            .is_some_and(|c| c.is_ascii_uppercase());
                        if upper {
                            format!("{new:0width$X}")
                        } else {
                            format!("{new:0width$x}")
                        }
                    }
                    NumberKind::Octal => format!("{new:0width$o}"),
                    _ => format!("{new:0width$b}"),
                };
                format!("{}{digits}", self.prefix)
            }
        }
    }

    /// Adds `delta` to the number as Vim's do_addsub() does, returning the new magnitude and
    /// whether it is negative. The arithmetic is unsigned 64-bit: a number too big for it
    /// sticks at 2^64 - 1 and is not changed (vim_str2nr()); a decimal number that wraps
    /// around changes its sign; with "unsigned" it sticks at 0 or 2^64 - 1 instead.
    fn add(&self, radix: u32, delta: i128) -> (u64, bool) {
        let (old, overflow) = parse_saturating(&self.digits, radix);
        let amount = u64::try_from(delta.unsigned_abs()).unwrap_or(u64::MAX);
        let subtract = (delta < 0) != self.negative;
        let mut negative = self.negative;
        let mut n = old;
        if !overflow {
            n = if subtract {
                n.wrapping_sub(amount)
            } else {
                n.wrapping_add(amount)
            };
        }
        if radix == 10 {
            if subtract && n > old {
                n = (!n).wrapping_add(1);
                negative = !negative;
            } else if !subtract && n < old {
                n = !n;
                negative = !negative;
            }
            if n == 0 {
                negative = false;
            }
        }
        if self.unsigned && negative {
            n = if subtract { 0 } else { u64::MAX };
            negative = false;
        }
        (n, negative)
    }
}

/// Parses `digits` in `radix` as Vim's vim_str2nr() does: a value too big for 64 bits sticks
/// at 2^64 - 1, and the second value is `true`.
fn parse_saturating(digits: &str, radix: u32) -> (u64, bool) {
    let mut n: u64 = 0;
    for digit in digits.chars().filter_map(|c| c.to_digit(radix)) {
        match n
            .checked_mul(u64::from(radix))
            .and_then(|n| n.checked_add(u64::from(digit)))
        {
            Some(next) => n = next,
            None => return (u64::MAX, true),
        }
    }
    (n, false)
}

/// Finds the number at or after `col` (Vim's `do_addsub()`).
fn find_number(line: &str, col: usize, formats: &[String]) -> Option<FoundNumber> {
    let has = |f: &str| formats.iter().any(|x| x == f);
    let (hex, octal, binary, alpha, unsigned, blank) = (
        has("hex"),
        has("octal"),
        has("bin"),
        has("alpha"),
        has("unsigned"),
        has("blank"),
    );
    let bytes = line.as_bytes();
    let at = |i: usize| bytes.get(i).copied().unwrap_or(0);
    let mut col = col.min(bytes.len());

    // A hexadecimal or binary number under the cursor: go back to its prefix.
    if hex || binary {
        let mut start = col;
        while start > 0 && at(start).is_ascii_hexdigit() {
            start -= 1;
        }
        let prefixed = |s: usize, letters: &[u8], ok: fn(u8) -> bool| {
            s > 0 && letters.contains(&at(s)) && at(s - 1) == b'0' && ok(at(s + 1))
        };
        if (hex && prefixed(start, b"xX", |b| b.is_ascii_hexdigit()))
            || (binary && prefixed(start, b"bB", |b| b == b'0' || b == b'1'))
        {
            col = start - 1;
        } else if (hex || binary) && at(col) == b'0' && (b"xXbB".contains(&at(col + 1))) {
            // On the leading zero of the prefix.
        } else if (hex && b"xX".contains(&at(col)) && col > 0 && at(col - 1) == b'0')
            || (binary && b"bB".contains(&at(col)) && col > 0 && at(col - 1) == b'0')
        {
            col -= 1;
        } else {
            // A decimal number under the cursor: go back to its first digit.
            while col > 0 && at(col).is_ascii_digit() && at(col - 1).is_ascii_digit() {
                col -= 1;
            }
        }
    } else {
        while col > 0 && at(col).is_ascii_digit() && at(col - 1).is_ascii_digit() {
            col -= 1;
        }
    }

    // Search forward for the first digit (or letter with "alpha").
    let mut start = col;
    loop {
        let b = at(start);
        if start >= bytes.len() {
            return None;
        }
        if b.is_ascii_digit() || (alpha && b.is_ascii_alphabetic()) {
            break;
        }
        start += 1;
    }
    if alpha && at(start).is_ascii_alphabetic() {
        return Some(FoundNumber {
            start,
            end: start + 1,
            kind: NumberKind::Alpha,
            digits: char::from(at(start)).to_string(),
            negative: false,
            prefix: String::new(),
            unsigned: false,
        });
    }
    let run_end = |from: usize, ok: fn(u8) -> bool| {
        let mut end = from;
        while end < bytes.len() && ok(at(end)) {
            end += 1;
        }
        end
    };
    let c1 = at(start + 1);
    let c2 = at(start + 2);
    if at(start) == b'0' && hex && (c1 == b'x' || c1 == b'X') && c2.is_ascii_hexdigit() {
        let end = run_end(start + 2, |b| b.is_ascii_hexdigit());
        return Some(FoundNumber {
            start,
            end,
            kind: NumberKind::Hex,
            digits: line.get(start + 2..end)?.to_string(),
            negative: false,
            prefix: line.get(start..start + 2)?.to_string(),
            unsigned,
        });
    }
    if at(start) == b'0' && binary && (c1 == b'b' || c1 == b'B') && (c2 == b'0' || c2 == b'1') {
        let end = run_end(start + 2, |b| b == b'0' || b == b'1');
        return Some(FoundNumber {
            start,
            end,
            kind: NumberKind::Binary,
            digits: line.get(start + 2..end)?.to_string(),
            negative: false,
            prefix: line.get(start..start + 2)?.to_string(),
            unsigned,
        });
    }
    let end = run_end(start, |b| b.is_ascii_digit());
    let digits = line.get(start..end)?;
    let is_octal = octal
        && digits.len() > 1
        && digits.starts_with('0')
        && digits.bytes().all(|b| (b'0'..=b'7').contains(&b));
    if is_octal {
        return Some(FoundNumber {
            start,
            end,
            kind: NumberKind::Octal,
            digits: digits.get(1..)?.to_string(),
            negative: false,
            prefix: "0".to_string(),
            unsigned,
        });
    }
    // A minus sign before a decimal number makes it negative, unless "unsigned"; with
    // "blank", only when a blank or the start of the line comes before the sign.
    let negative = !unsigned
        && start > 0
        && at(start - 1) == b'-'
        && (!blank || start < 2 || at(start - 2) == b' ' || at(start - 2) == b'\t');
    Some(FoundNumber {
        start: if negative { start - 1 } else { start },
        end,
        kind: NumberKind::Decimal,
        digits: digits.to_string(),
        negative,
        prefix: String::new(),
        unsigned,
    })
}

#[cfg(test)]
mod number_tests {
    use super::*;

    fn bump(line: &str, col: usize, delta: i128) -> Option<String> {
        let formats: Vec<String> = ["bin", "octal", "hex"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let found = find_number(line, col, &formats)?;
        let mut out = line.to_string();
        out.replace_range(found.start..found.end, &found.apply(delta));
        Some(out)
    }

    #[test]
    fn ctrl_a_finds_numbers_at_or_after_the_cursor() {
        assert_eq!(bump("x 41 y", 0, 1).as_deref(), Some("x 42 y"));
        assert_eq!(bump("x 41 y", 3, 1).as_deref(), Some("x 42 y"));
        assert_eq!(bump("x -1 y", 0, 2).as_deref(), Some("x 1 y"));
        assert_eq!(bump("x 1 y", 0, -2).as_deref(), Some("x -1 y"));
        assert_eq!(bump("no digits", 0, 1), None);
    }

    #[test]
    fn ctrl_a_keeps_hex_case_and_width() {
        assert_eq!(bump("0x0ff", 0, 1).as_deref(), Some("0x100"));
        assert_eq!(bump("0xFE", 3, 1).as_deref(), Some("0xFF"));
        assert_eq!(bump("0x00ff", 0, 1).as_deref(), Some("0x0100"));
        assert_eq!(bump("0b101", 0, 1).as_deref(), Some("0b110"));
        assert_eq!(bump("007", 0, 1).as_deref(), Some("010"));
        assert_eq!(bump("0x0", 0, -1).as_deref(), Some("0xffffffffffffffff"));
    }

    #[test]
    fn toggle_case_keeps_characters_with_longer_forms() {
        assert_eq!(toggle_case('a'), 'A');
        assert_eq!(toggle_case('É'), 'é');
        assert_eq!(toggle_case('ß'), 'ẞ');
        assert_eq!(toggle_case('ẞ'), 'ß');
        assert_eq!(toggle_case('ﬁ'), 'ﬁ');
        assert_eq!(toggle_case('ǅ'), 'Ǆ');
        assert_eq!(toggle_case('ᾈ'), 'ᾀ');
        assert_eq!(toggle_case('ᾀ'), 'ᾈ');
        assert_eq!(toggle_case('İ'), 'i');
        assert_eq!(toggle_case('1'), '1');
        assert_eq!(to_lower('ǅ'), 'ǅ');
        assert_eq!(to_upper('ǰ'), 'ǰ');
    }
}
