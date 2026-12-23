//! Operators and their regions (`:help operator`, `:help exclusive`, `:help linewise`).
//!
//! An operator command first becomes a [`Region`]: the motion's or text object's span with
//! its type after forcing (`:help o_v`) and Vim's adjustments for exclusive motions. The
//! operator then acts on the region's lines, characters, or block.

use std::ops::Range;

use crate::core::edit::textobj::{self, ObjectContext};
use crate::core::edit::{Count, InsertEntry, Motion, MotionKind, Operator, Target, TextObject};
use crate::core::options::OptionId;
use crate::core::registers::{RegisterKind, RegisterName, RegisterValue, WriteReason};
use crate::core::text::{
    ByteCol, ByteIdx, DisplayCol, Edit, LineIdx, Position, Text, display_col_of, first_non_blank,
    next_grapheme_boundary,
};

use super::normal::{to_lower, to_upper, toggle_case};
use super::visual::{BlockSpan, block_span};
use super::{END_OF_LINE, Editor};

/// The text an operator acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Region {
    /// The start; never after `end`.
    pub(super) start: Position,
    /// The end: included for inclusive regions, excluded for exclusive ones.
    pub(super) end: Position,
    pub(super) kind: MotionKind,
    /// For blockwise regions: the display columns, inclusive.
    pub(super) block: Option<BlockColumns>,
    /// The motion always uses register 1 for deletes (`:help quote1`).
    pub(super) register_one: bool,
    /// The exclusive adjustment moved the end back a line (Vim's `end_adjusted`).
    pub(super) end_adjusted: bool,
    /// Where the cursor goes for a yank: the start of the operated text as the command
    /// reached it, which for linewise motions keeps its column.
    pub(super) cursor: Position,
}

/// The columns of a blockwise region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BlockColumns {
    /// The first display column.
    pub(super) left: usize,
    /// The last display column, inclusive.
    pub(super) right: usize,
    /// The block extends to the end of every line (`$`).
    pub(super) to_end: bool,
}

impl Editor {
    pub(super) fn run_operator(
        &mut self,
        operator: Operator,
        register: Option<RegisterName>,
        count: Option<Count>,
        target: Target,
        force: Option<MotionKind>,
    ) {
        if operator.changes_text() && !self.check_modifiable() {
            return;
        }
        let region = match target {
            Target::Motion(motion) => self.motion_region(operator, motion, count, force),
            Target::TextObject(object) => self.object_region(object, count, force),
            Target::Lines => self.lines_region(count, operator),
            Target::Selection => {
                // A blockwise force on a block extends it to the end of every line (`v_b_D`,
                // `v_b_C`), as `$` would; a linewise one selects whole lines (`v_D`).
                if force == Some(MotionKind::Blockwise) {
                    let cursor = self.window.cursor();
                    self.window.set_cursor(cursor, END_OF_LINE);
                }
                if force == Some(MotionKind::Linewise) {
                    self.selection_region().map(|mut region| {
                        region.kind = MotionKind::Linewise;
                        region.block = None;
                        region.cursor = Position::new(region.start.line, ByteCol::ZERO);
                        region
                    })
                } else {
                    self.operator_selection_region()
                }
            }
        };
        let Some(mut region) = region else {
            self.fail();
            return;
        };
        if matches!(target, Target::Selection) {
            self.leave_visual_quietly();
        }
        // `:help d`: a characterwise delete across lines with only blanks around it becomes
        // linewise (not for a Visual selection).
        if operator == Operator::Delete
            && force.is_none()
            && !matches!(target, Target::Selection)
            && region.kind != MotionKind::Linewise
            && region.kind != MotionKind::Blockwise
            && region.start.line != region.end.line
            && self.only_blanks_around(&region)
        {
            region.kind = MotionKind::Linewise;
        }
        let amount = match target {
            Target::Selection => count.map_or(1, Count::get),
            _ => 1,
        };
        match operator {
            Operator::Delete => {
                self.op_delete(&region, register, false);
            }
            Operator::Change => self.op_change(&region, register),
            Operator::Yank => self.op_yank(&region, register, true),
            Operator::ShiftLeft | Operator::ShiftRight => {
                self.op_shift(&region, operator == Operator::ShiftLeft, amount);
            }
            Operator::Indent | Operator::Format | Operator::Filter
                if self.filters_lines(operator) =>
            {
                self.op_colon(&region, matches!(target, Target::Selection), operator);
            }
            // A language server that formats ranges does `=` and `gq` where 'equalprg' and
            // 'formatprg' are empty (design §11.5).
            Operator::Indent | Operator::Format
                if self.lsp_format_lines(region.start.line, region.end.line) => {}
            Operator::Indent => self.op_indent(&region),
            Operator::ToggleCase | Operator::Lowercase | Operator::Uppercase | Operator::Rot13 => {
                self.op_case(&region, operator);
            }
            Operator::Format | Operator::FormatKeepCursor | Operator::Filter => {
                self.op_format(&region, operator == Operator::FormatKeepCursor);
            }
        }
    }

    fn motion_region(
        &mut self,
        operator: Operator,
        motion: Motion,
        count: Option<Count>,
        force: Option<MotionKind>,
    ) -> Option<Region> {
        let cursor = self.window.cursor();
        let outcome = self.resolve_motion(motion, count, Some(operator))?;
        if motion.is_jump() {
            self.set_pcmark();
        }
        let (start, end) = if outcome.pos < cursor {
            (outcome.pos, cursor)
        } else {
            (cursor, outcome.pos)
        };
        let register_one = matches!(
            motion,
            Motion::MatchPair
                | Motion::Percent
                | Motion::SentenceForward
                | Motion::SentenceBackward
                | Motion::ParagraphForward
                | Motion::ParagraphBackward
                | Motion::Mark {
                    linewise: false,
                    ..
                }
                | Motion::Search { .. }
                | Motion::SearchNext { .. }
                | Motion::SearchWord { .. }
        );
        let mut region = Region {
            start,
            end,
            kind: outcome.kind,
            block: None,
            register_one,
            end_adjusted: false,
            cursor: start,
        };
        if force.is_some() {
            self.force_region(&mut region, force);
        } else if region.kind == MotionKind::Exclusive && !outcome.keep_end {
            self.adjust_exclusive(&mut region);
        }
        if region.kind == MotionKind::Linewise {
            region.cursor = if outcome.pos < cursor {
                outcome.pos
            } else {
                cursor
            };
        }
        Some(region)
    }

    fn object_region(
        &mut self,
        object: TextObject,
        count: Option<Count>,
        force: Option<MotionKind>,
    ) -> Option<Region> {
        let cursor = self.window.cursor();
        let keywords = self.keywords();
        let text = self.text()?;
        let context = ObjectContext {
            text,
            keywords: &keywords,
            anchor: None,
        };
        let selected = textobj::select(&context, cursor, object, count).ok()?;
        let (start, end) = if selected.end < selected.start {
            (selected.end, selected.start)
        } else {
            (selected.start, selected.end)
        };
        let mut region = Region {
            start,
            end,
            kind: selected.kind,
            block: None,
            register_one: false,
            end_adjusted: false,
            cursor: start,
        };
        if force.is_some() {
            self.force_region(&mut region, force);
        }
        Some(region)
    }

    /// `dd`, `cc`, `yy`, `>>`, and the other doubled operators: `count` lines.
    fn lines_region(&mut self, count: Option<Count>, operator: Operator) -> Option<Region> {
        let cursor = self.window.cursor();
        let text = self.text()?;
        let last = text.last_line().get();
        let n = count.map_or(1, Count::get);
        // Vim's cursor_down() fails only when a count asks to go below the last line from it.
        if n > 1 && cursor.line.get() >= last {
            return None;
        }
        let end_line = LineIdx::new(cursor.line.get().saturating_add(n - 1).min(last));
        // The doubled operator moves to the first non-blank of the last line, except for a
        // yank (Vim's nv_lineop), and the operator starts at the earlier position.
        let moved = match operator {
            Operator::Yank => cursor,
            _ => Position::new(
                end_line,
                text.line(end_line).map_or(ByteCol::ZERO, first_non_blank),
            ),
        };
        Some(Region {
            start: cursor,
            end: Position::new(end_line, ByteCol::ZERO),
            kind: MotionKind::Linewise,
            block: None,
            register_one: false,
            end_adjusted: false,
            cursor: cursor.min(moved),
        })
    }

    /// Applies `o_v`, `o_V`, or `o_CTRL-V` to a region.
    fn force_region(&self, region: &mut Region, force: Option<MotionKind>) {
        match force {
            Some(MotionKind::Exclusive) => {
                region.kind = match region.kind {
                    MotionKind::Linewise | MotionKind::Inclusive => MotionKind::Exclusive,
                    MotionKind::Exclusive => MotionKind::Inclusive,
                    MotionKind::Blockwise => MotionKind::Blockwise,
                };
            }
            Some(MotionKind::Linewise) => region.kind = MotionKind::Linewise,
            Some(MotionKind::Blockwise) => {
                let tabstop = self.tabstop();
                let Some(text) = self.text() else {
                    return;
                };
                let vcol = |p: Position| {
                    text.line(p.line)
                        .map_or(0, |l| display_col_of(l, p.col, tabstop).get())
                };
                let (a, b) = (vcol(region.start), vcol(region.end));
                region.block = Some(BlockColumns {
                    left: a.min(b),
                    right: a.max(b),
                    to_end: false,
                });
                region.kind = MotionKind::Blockwise;
            }
            Some(MotionKind::Inclusive) | None => {}
        }
    }

    /// Vim's rules for an exclusive motion that ends in column 0 of a later line
    /// (`:help exclusive`): the end moves to the end of the line before, and the motion
    /// becomes inclusive, or linewise if it started at or before the first non-blank.
    fn adjust_exclusive(&self, region: &mut Region) {
        if region.end.col.get() != 0 || region.end.line <= region.start.line {
            return;
        }
        let Some(text) = self.text() else {
            return;
        };
        let end_line = LineIdx::new(region.end.line.get() - 1);
        region.end_adjusted = true;
        let in_indent = text
            .line(region.start.line)
            .is_some_and(|l| region.start.col <= first_non_blank(l) || l.len_bytes() == 0);
        if in_indent {
            region.kind = MotionKind::Linewise;
            region.end = Position::new(end_line, ByteCol::ZERO);
            return;
        }
        let len = text.line_len(end_line).unwrap_or(0);
        if len == 0 {
            // An empty line: the region stays exclusive and ends at the line break.
            region.end = Position::new(end_line, ByteCol::ZERO);
            region.kind = MotionKind::Exclusive;
            return;
        }
        let last = text
            .line(end_line)
            .and_then(|l| crate::core::text::prev_grapheme_boundary(l, len))
            .unwrap_or(0);
        region.end = Position::new(end_line, ByteCol::new(last));
        region.kind = MotionKind::Inclusive;
    }

    /// Only blanks before the region's start and after its end on their lines.
    fn only_blanks_around(&self, region: &Region) -> bool {
        let Some(text) = self.text() else {
            return false;
        };
        let blank = |s: &str| s.chars().all(|c| c == ' ' || c == '\t');
        let Some(first) = text.line(region.start.line).map(|l| l.to_string()) else {
            return false;
        };
        let Some(last) = text.line(region.end.line).map(|l| l.to_string()) else {
            return false;
        };
        let after_end = match region.kind {
            MotionKind::Inclusive => next_grapheme_boundary_str(&last, region.end.col.get()),
            _ => region.end.col.get(),
        };
        blank(first.get(..region.start.col.get()).unwrap_or(""))
            && blank(last.get(after_end.min(last.len())..).unwrap_or(""))
    }

    /// The byte range of a characterwise or linewise region, for deleting.
    pub(super) fn region_range(&self, region: &Region) -> Option<Range<ByteIdx>> {
        let text = self.text()?;
        match region.kind {
            MotionKind::Linewise => {
                let last = text.last_line();
                let start = text.line_to_byte(region.start.line).ok()?;
                if region.end.line >= last {
                    // The last line has no line break of its own: take the one before.
                    let start = if region.start.line.get() > 0 {
                        ByteIdx::new(start.get() - 1)
                    } else {
                        start
                    };
                    Some(start..ByteIdx::new(text.len_bytes()))
                } else {
                    let end = text
                        .line_to_byte(LineIdx::new(region.end.line.get() + 1))
                        .ok()?;
                    Some(start..end)
                }
            }
            MotionKind::Inclusive => {
                let start = text.position_to_byte(region.start).ok()?;
                let end = inclusive_end(text, region.end)?;
                Some(start..end.max(start))
            }
            MotionKind::Exclusive | MotionKind::Blockwise => {
                let start = text.position_to_byte(region.start).ok()?;
                let end = text.position_to_byte(region.end).ok()?;
                Some(start..end.max(start))
            }
        }
    }

    /// The text of a region, as a register value.
    pub(super) fn region_value(&self, region: &Region) -> Option<RegisterValue> {
        let text = self.text()?;
        match region.kind {
            MotionKind::Linewise => {
                let lines = (region.start.line.get()..=region.end.line.get())
                    .filter_map(|l| text.line(LineIdx::new(l)).map(|s| s.to_string()))
                    .collect();
                Some(RegisterValue::new(lines, RegisterKind::Linewise))
            }
            MotionKind::Blockwise => {
                let block = region.block?;
                let tabstop = self.tabstop();
                let mut lines = Vec::new();
                let mut width = block.right + 1 - block.left;
                for l in region.start.line.get()..=region.end.line.get() {
                    let slice = text.line(LineIdx::new(l))?;
                    let span = block_span(slice, block, tabstop);
                    let line_text = slice.to_string();
                    let inner = line_text.get(span.bytes.clone()).unwrap_or("");
                    let piece = format!(
                        "{}{inner}{}",
                        " ".repeat(span.pad_start),
                        " ".repeat(span.pad_end)
                    );
                    if block.to_end {
                        width = width.max(crate::core::text::visible_width(&piece));
                    }
                    lines.push(piece);
                }
                Some(RegisterValue::new(lines, RegisterKind::Blockwise { width }))
            }
            MotionKind::Inclusive | MotionKind::Exclusive => {
                let range = self.region_range(region)?;
                let content = text.slice_to_string(range).ok()?;
                Some(RegisterValue::charwise(&content))
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // d, c, y.
    // ---------------------------------------------------------------------------------------

    /// Deletes a region and stores it in a register. With `for_change`, a linewise region
    /// keeps its first line, emptied to its indent with 'autoindent' (`:help cc`).
    pub(super) fn op_delete(
        &mut self,
        region: &Region,
        register: Option<RegisterName>,
        for_change: bool,
    ) -> bool {
        let Some(value) = self.region_value(region) else {
            return false;
        };
        let lines_before = self.text().map_or(0, Text::len_lines);
        // Vim's op_delete(): register 1 takes any delete of more than one line, blockwise
        // ones included.
        let multiline = region.kind == MotionKind::Linewise || region.start.line != region.end.line;
        self.store_register(
            register,
            value,
            WriteReason::Delete {
                uses_register_one: multiline || region.register_one,
            },
        );
        match region.kind {
            MotionKind::Blockwise => {
                if !self.delete_block(region) {
                    return false;
                }
            }
            MotionKind::Linewise if for_change => {
                if !self.change_lines(region) {
                    return false;
                }
            }
            MotionKind::Linewise => {
                let Some(range) = self.region_range(region) else {
                    return false;
                };
                if self.apply_edits(vec![Edit::delete(range)]).is_none() {
                    return false;
                }
                let last = self.text().map_or(LineIdx::ZERO, Text::last_line);
                let line = region.start.line.min(last);
                if let Some(slice) = self.text().and_then(|t| t.line(line)) {
                    let col = first_non_blank(slice);
                    self.set_cursor(Position::new(line, col));
                }
                let start = Position::new(line, ByteCol::ZERO);
                self.set_change_marks(start, start);
            }
            MotionKind::Inclusive | MotionKind::Exclusive => {
                let Some(range) = self.region_range(region) else {
                    return false;
                };
                if !range.is_empty() && self.apply_edits(vec![Edit::delete(range)]).is_none() {
                    return false;
                }
                self.set_cursor(region.start);
                self.set_change_marks(region.start, region.start);
            }
        }
        let lines_after = self.text().map_or(0, Text::len_lines);
        let removed = lines_before.saturating_sub(lines_after);
        self.report_lines(removed, "fewer line", "fewer lines");
        true
    }

    /// `cc`: deletes all but the first line and empties it, keeping its indent with
    /// 'autoindent'.
    fn change_lines(&mut self, region: &Region) -> bool {
        let indent = self.autoindent_text(region.start.line);
        let Some(text) = self.text() else {
            return false;
        };
        let Ok(start) = text.line_to_byte(region.start.line) else {
            return false;
        };
        let end_len = text.line_len(region.end.line).unwrap_or(0);
        let Ok(end) = text.position_to_byte(Position::new(region.end.line, ByteCol::new(end_len)))
        else {
            return false;
        };
        let indent_len = indent.len();
        self.apply_edits(vec![Edit::new(start..end, indent)]);
        self.set_change_marks(
            Position::new(region.start.line, ByteCol::ZERO),
            Position::new(region.start.line, ByteCol::new(indent_len)),
        );
        self.mode = crate::core::edit::Mode::Insert;
        self.set_cursor(Position::new(region.start.line, ByteCol::new(indent_len)));
        true
    }

    /// The leading blanks of `line` when 'autoindent' is set, else nothing.
    fn autoindent_text(&self, line: LineIdx) -> String {
        if !self.flag_option(OptionId::AutoIndent) {
            return String::new();
        }
        self.text()
            .and_then(|t| t.line(line))
            .map(|l| {
                let s = l.to_string();
                let n = s.len() - s.trim_start_matches([' ', '\t']).len();
                s.get(..n).unwrap_or("").to_string()
            })
            .unwrap_or_default()
    }

    fn op_change(&mut self, region: &Region, register: Option<RegisterName>) {
        match region.kind {
            MotionKind::Linewise => {
                if self.op_delete(region, register, true) {
                    self.begin_insert(InsertEntry::Before, 1, false);
                }
            }
            MotionKind::Blockwise => {
                if self.op_delete(region, register, false)
                    && let Some(block) = region.block
                {
                    if block.to_end {
                        // The first line now ends where the block began: the insert starts
                        // there, past the last character (`:help v_b_C`).
                        let line = region.start.line;
                        let len = self.text().and_then(|t| t.line_len(line)).unwrap_or(0);
                        self.mode = crate::core::edit::Mode::Insert;
                        self.window
                            .set_cursor_keep_curswant(Position::new(line, ByteCol::new(len)));
                    }
                    self.begin_block_insert(
                        region.start.line,
                        region.end.line,
                        block.left,
                        false,
                        None,
                    );
                }
            }
            MotionKind::Inclusive | MotionKind::Exclusive => {
                if self.op_delete(region, register, false) {
                    self.mode = crate::core::edit::Mode::Insert;
                    self.window.set_cursor_keep_curswant(region.start);
                    self.set_cursor(region.start);
                    self.begin_insert(InsertEntry::Before, 1, false);
                }
            }
        }
    }

    pub(super) fn op_yank(
        &mut self,
        region: &Region,
        register: Option<RegisterName>,
        move_cursor: bool,
    ) {
        let Some(value) = self.region_value(region) else {
            return;
        };
        let lines = value.lines().len();
        let block = matches!(value.kind(), RegisterKind::Blockwise { .. });
        let charwise_one_line = value.kind() == RegisterKind::Charwise && lines == 1;
        self.store_register(register, value, WriteReason::Yank);
        let end = match region.kind {
            MotionKind::Linewise => {
                let len = self
                    .text()
                    .and_then(|t| t.line_len(region.end.line))
                    .unwrap_or(0);
                Position::new(region.end.line, ByteCol::new(len.saturating_sub(1)))
            }
            MotionKind::Exclusive => {
                let col = region.end.col.get().saturating_sub(1);
                Position::new(region.end.line, ByteCol::new(col))
            }
            MotionKind::Inclusive | MotionKind::Blockwise => region.end,
        };
        let start = match region.kind {
            MotionKind::Linewise => Position::new(region.start.line, ByteCol::ZERO),
            _ => region.start,
        };
        self.set_change_marks(start, end);
        if move_cursor {
            let pos = match region.kind {
                MotionKind::Linewise => region.cursor,
                MotionKind::Blockwise => self.block_start(region),
                _ => region.start,
            };
            let pos = self.clamped(pos);
            if region.kind == MotionKind::Linewise && pos.line == self.window.cursor().line {
                self.window.set_cursor_keep_curswant(pos);
            } else {
                self.set_cursor(pos);
            }
        }
        if !charwise_one_line && lines > self.number_option(OptionId::Report) {
            let noun = if lines == 1 { "line" } else { "lines" };
            let into = match register {
                Some(name) if name != RegisterName::Unnamed => {
                    format!(" into \"{}", name.to_char())
                }
                _ => String::new(),
            };
            let block = if block { "block of " } else { "" };
            self.info(format!("{block}{lines} {noun} yanked{into}"));
        }
    }

    /// The top-left corner of a block region.
    fn block_start(&self, region: &Region) -> Position {
        let tabstop = self.tabstop();
        let Some(block) = region.block else {
            return region.start;
        };
        let line = region.start.line;
        let col = self
            .text()
            .and_then(|t| t.line(line))
            .map_or(ByteCol::ZERO, |l| {
                crate::core::text::byte_col_at(l, DisplayCol::new(block.left), tabstop)
            });
        Position::new(line, col)
    }

    /// Deletes the block of a region, splitting tabs and wide characters that cross its
    /// edges into spaces (`:help blockwise-operators`).
    fn delete_block(&mut self, region: &Region) -> bool {
        let Some(block) = region.block else {
            return false;
        };
        let tabstop = self.tabstop();
        let Some(text) = self.text() else {
            return false;
        };
        let mut edits = Vec::new();
        for l in region.start.line.get()..=region.end.line.get() {
            let line = LineIdx::new(l);
            let Some(slice) = text.line(line) else {
                continue;
            };
            let span: BlockSpan = block_span(slice, block, tabstop);
            if span.bytes.is_empty() && span.pad_start == 0 && span.pad_end == 0 {
                continue;
            }
            let Ok(base) = text.line_to_byte(line) else {
                continue;
            };
            let outer = span.outer.clone();
            let replacement = " ".repeat(span.keep_before + span.keep_after);
            edits.push(Edit::new(
                ByteIdx::new(base.get() + outer.start)..ByteIdx::new(base.get() + outer.end),
                replacement,
            ));
        }
        if !edits.is_empty() && self.apply_edits(edits).is_none() {
            return false;
        }
        let start = self.block_start(region);
        let start = self.clamped(start);
        self.set_cursor(start);
        self.set_change_marks(start, start);
        true
    }

    // ---------------------------------------------------------------------------------------
    // < > =.
    // ---------------------------------------------------------------------------------------

    pub(super) fn op_shift(&mut self, region: &Region, left: bool, amount: usize) {
        // `999999999>` in Visual mode would indent every line by billions of columns.
        let lines = region.end.line.get() - region.start.line.get() + 1;
        if !left && !self.check_repeated_size(self.shiftwidth().saturating_mul(amount), lines) {
            return;
        }
        if region.kind == MotionKind::Blockwise {
            self.shift_block(region, left, amount);
            return;
        }
        let tabstop = self.tabstop();
        let sw = self.shiftwidth();
        let round = self.flag_option(OptionId::ShiftRound);
        let expandtab = self.flag_option(OptionId::ExpandTab);
        let Some(text) = self.text() else {
            return;
        };
        let mut edits = Vec::new();
        for l in region.start.line.get()..=region.end.line.get() {
            let line = LineIdx::new(l);
            let Some(slice) = text.line(line) else {
                continue;
            };
            let s = slice.to_string();
            if s.is_empty() {
                continue;
            }
            let current = indent_of(&s, tabstop);
            let width = shifted_indent(current, sw, amount, left, round);
            if let Some(edit) = set_indent_edit(text, line, &s, width, expandtab, tabstop) {
                edits.push(edit);
            }
        }
        if !edits.is_empty() && self.apply_edits(edits).is_none() {
            return;
        }
        self.finish_line_operator(region);
        let n = region.end.line.get() - region.start.line.get() + 1;
        if n > self.number_option(OptionId::Report) {
            let noun = if n == 1 { "line" } else { "lines" };
            let op = if left { "<" } else { ">" };
            let times = if amount == 1 { "time" } else { "times" };
            self.info(format!("{n} {noun} {op}ed {amount} {times}"));
        }
    }

    /// Puts the cursor on the first line of a line operator, on its first non-blank with
    /// 'startofline', and sets the change marks to the lines.
    fn finish_line_operator(&mut self, region: &Region) {
        let end_len = self
            .text()
            .and_then(|t| t.line_len(region.end.line))
            .unwrap_or(0);
        self.set_change_marks(
            Position::new(region.start.line, ByteCol::ZERO),
            Position::new(region.end.line, ByteCol::new(end_len.saturating_sub(1))),
        );
        let sol = self.startofline();
        self.put_cursor_on_line(region.start.line, sol);
    }

    /// `>` and `<` on a block: whitespace is inserted at, or removed from, the block's left
    /// edge (Vim's `shift_block()`).
    fn shift_block(&mut self, region: &Region, left: bool, amount: usize) {
        let Some(block) = region.block else {
            return;
        };
        let tabstop = self.tabstop();
        let total = self.shiftwidth().saturating_mul(amount);
        let expandtab = self.flag_option(OptionId::ExpandTab);
        let Some(text) = self.text() else {
            return;
        };
        let mut edits = Vec::new();
        for l in region.start.line.get()..=region.end.line.get() {
            let line = LineIdx::new(l);
            let Some(slice) = text.line(line) else {
                continue;
            };
            let s = slice.to_string();
            let Ok(base) = text.line_to_byte(line) else {
                continue;
            };
            let span = block_span(slice, block, tabstop);
            if span.outer.start >= s.len() && span.pad_start == 0 {
                // The line ends before the block.
                continue;
            }
            // The whitespace run that starts at the block's left edge.
            let ws_start = span.outer.start;
            let rest = s.get(ws_start..).unwrap_or("");
            let ws_len = rest.len() - rest.trim_start_matches([' ', '\t']).len();
            let start_vcol = display_col_of(slice, ByteCol::new(ws_start), tabstop).get();
            let ws_end_vcol = display_col_of(slice, ByteCol::new(ws_start + ws_len), tabstop).get();
            let ws_width = ws_end_vcol - start_vcol;
            let new_width = if left {
                ws_width.saturating_sub(total)
            } else {
                ws_width.saturating_add(total)
            };
            if left && ws_width == 0 {
                continue;
            }
            let ws = fill_whitespace(start_vcol, new_width, expandtab, tabstop);
            edits.push(Edit::new(
                ByteIdx::new(base.get() + ws_start)..ByteIdx::new(base.get() + ws_start + ws_len),
                ws,
            ));
        }
        if !edits.is_empty() && self.apply_edits(edits).is_none() {
            return;
        }
        let start = self.clamped(self.block_start(region));
        self.set_cursor(start);
    }

    /// `=`: each line gets the indent of the line above the region, as 'autoindent' would
    /// give it (plan M1.6; 'equalprg' and 'indentexpr' arrive in M2.10).
    fn op_indent(&mut self, region: &Region) {
        let tabstop = self.tabstop();
        let expandtab = self.flag_option(OptionId::ExpandTab);
        let Some(text) = self.text() else {
            return;
        };
        let mut width = 0;
        for l in (0..region.start.line.get()).rev() {
            if let Some(s) = text.line(LineIdx::new(l)).map(|s| s.to_string())
                && !s.trim().is_empty()
            {
                width = indent_of(&s, tabstop);
                break;
            }
        }
        let mut edits = Vec::new();
        for l in region.start.line.get()..=region.end.line.get() {
            let line = LineIdx::new(l);
            let Some(s) = text.line(line).map(|s| s.to_string()) else {
                continue;
            };
            let target = if s.trim().is_empty() { 0 } else { width };
            if let Some(edit) = set_indent_edit(text, line, &s, target, expandtab, tabstop) {
                edits.push(edit);
            }
        }
        if !edits.is_empty() && self.apply_edits(edits).is_none() {
            return;
        }
        self.finish_line_operator(region);
        let n = region.end.line.get() - region.start.line.get() + 1;
        if n > self.number_option(OptionId::Report) {
            let noun = if n == 1 { "line" } else { "lines" };
            self.info(format!("{n} {noun} indented "));
        }
    }

    // ---------------------------------------------------------------------------------------
    // g~ gu gU g?.
    // ---------------------------------------------------------------------------------------

    fn op_case(&mut self, region: &Region, operator: Operator) {
        let map = |c: char| -> String {
            match operator {
                Operator::ToggleCase => toggle_case(c).to_string(),
                Operator::Lowercase => to_lower(c).to_string(),
                Operator::Uppercase => to_upper(c).to_string(),
                _ => rot13(c).to_string(),
            }
        };
        let tabstop = self.tabstop();
        let Some(text) = self.text() else {
            return;
        };
        let mut edits = Vec::new();
        let mut changed_lines = 0;
        let mut push = |range: Range<ByteIdx>, old: String| {
            let new: String = old.chars().map(map).collect();
            if new != old {
                edits.push(Edit::new(range, new));
            }
        };
        match region.kind {
            MotionKind::Blockwise => {
                let Some(block) = region.block else {
                    return;
                };
                for l in region.start.line.get()..=region.end.line.get() {
                    let line = LineIdx::new(l);
                    let Some(slice) = text.line(line) else {
                        continue;
                    };
                    let Ok(base) = text.line_to_byte(line) else {
                        continue;
                    };
                    let span = block_span(slice, block, tabstop);
                    let s = slice.to_string();
                    let old = s.get(span.bytes.clone()).unwrap_or("").to_string();
                    push(
                        ByteIdx::new(base.get() + span.bytes.start)
                            ..ByteIdx::new(base.get() + span.bytes.end),
                        old,
                    );
                    changed_lines += 1;
                }
            }
            _ => {
                let Some(range) = self.region_range(region) else {
                    return;
                };
                // A linewise region's text without the extra line break of the last line.
                let Ok(old) = text.slice_to_string(range.clone()) else {
                    return;
                };
                push(range, old);
                changed_lines = region.end.line.get() - region.start.line.get() + 1;
            }
        }
        if !edits.is_empty() && self.apply_edits(edits).is_none() {
            return;
        }
        let (start, cursor) = match region.kind {
            MotionKind::Linewise => {
                let start = Position::new(region.start.line, ByteCol::ZERO);
                (start, self.clamped(region.cursor))
            }
            MotionKind::Blockwise => {
                let start = self.block_start(region);
                (start, start)
            }
            _ => (region.start, region.start),
        };
        self.set_change_marks(start, region.end);
        let cursor = self.clamped(cursor);
        self.set_cursor(cursor);
        if changed_lines > self.number_option(OptionId::Report) {
            let noun = if changed_lines == 1 { "line" } else { "lines" };
            self.info(format!("{changed_lines} {noun} changed"));
        }
    }

    // ---------------------------------------------------------------------------------------
    // gq and gw.
    // ---------------------------------------------------------------------------------------

    /// Formats the region's lines to 'textwidth' (79 when it is zero): each paragraph's words
    /// are joined and broken at blanks, with the first line's indent (`:help gq`).
    fn op_format(&mut self, region: &Region, keep_cursor: bool) {
        let tw = match self.number_option(OptionId::TextWidth) {
            0 => 79.min(self.window.width().saturating_sub(1)).max(1),
            n => n,
        };
        let tabstop = self.tabstop();
        let joinspaces = self.flag_option(OptionId::JoinSpaces);
        let cursor = self.window.cursor();
        let Some(text) = self.text() else {
            return;
        };
        let first = region.start.line.get();
        let last = region.end.line.get();
        let lines: Vec<String> = (first..=last)
            .filter_map(|l| text.line(LineIdx::new(l)).map(|s| s.to_string()))
            .collect();
        let mut out: Vec<String> = Vec::new();
        let mut paragraph: Vec<&str> = Vec::new();
        let flush = |paragraph: &mut Vec<&str>, out: &mut Vec<String>| {
            if paragraph.is_empty() {
                return;
            }
            let indent_str = {
                let first = paragraph.first().copied().unwrap_or("");
                let n = first.len() - first.trim_start_matches([' ', '\t']).len();
                first.get(..n).unwrap_or("").to_string()
            };
            let indent_width = indent_of(&indent_str, tabstop);
            let mut current = indent_str.clone();
            let mut width = indent_width;
            let mut has_word = false;
            for line in paragraph.iter() {
                for word in line.split([' ', '\t']).filter(|w| !w.is_empty()) {
                    let w = crate::core::text::visible_width(word);
                    let sep = if !has_word {
                        0
                    } else if joinspaces && current.ends_with(['.', '?', '!']) {
                        2
                    } else {
                        1
                    };
                    if has_word && width + sep + w > tw {
                        out.push(std::mem::take(&mut current));
                        current = indent_str.clone();
                        width = indent_width;
                        has_word = false;
                    }
                    if has_word {
                        current.push_str(&" ".repeat(sep));
                        width += sep;
                    }
                    current.push_str(word);
                    width += w;
                    has_word = true;
                }
            }
            out.push(current);
            paragraph.clear();
        };
        for line in &lines {
            if line.trim().is_empty() {
                flush(&mut paragraph, &mut out);
                out.push(String::new());
            } else {
                paragraph.push(line);
            }
        }
        flush(&mut paragraph, &mut out);
        let Ok(start) = text.line_to_byte(region.start.line) else {
            return;
        };
        let end_len = text.line_len(region.end.line).unwrap_or(0);
        let Ok(end) = text.position_to_byte(Position::new(region.end.line, ByteCol::new(end_len)))
        else {
            return;
        };
        let new_text = out.join("\n");
        let new_lines = out.len();
        if text.slice_to_string(start..end).ok().as_deref() != Some(new_text.as_str())
            && self
                .apply_edits(vec![Edit::new(start..end, new_text)])
                .is_none()
        {
            return;
        }
        let last_line = LineIdx::new(first + new_lines.saturating_sub(1));
        let last_len = self.text().and_then(|t| t.line_len(last_line)).unwrap_or(0);
        self.set_change_marks(
            Position::new(region.start.line, ByteCol::ZERO),
            Position::new(last_line, ByteCol::new(last_len.saturating_sub(1))),
        );
        if keep_cursor {
            let pos = self.clamped(cursor);
            self.set_cursor(pos);
        } else {
            // `gq` leaves the cursor on the first non-blank of the last formatted line, or of
            // the line after it when the motion's end was moved back a line (`gq}`), so that
            // `.` formats the next lines (Vim's op_format()).
            let below = LineIdx::new(last_line.get() + 1);
            let last = self.text().map_or(last_line, Text::last_line);
            let target = if region.end_adjusted && below <= last {
                below
            } else {
                last_line
            };
            self.put_cursor_on_line(target, true);
        }
    }
}

/// The display width of a line's leading blanks.
pub(super) fn indent_of(line: &str, tabstop: usize) -> usize {
    let mut width = 0;
    for c in line.chars() {
        match c {
            ' ' => width += 1,
            '\t' => width += tabstop - width % tabstop.max(1),
            _ => break,
        }
    }
    width
}

/// Blanks that indent to `width`: tabs and then spaces, or only spaces with 'expandtab'.
pub(super) fn make_indent(width: usize, expandtab: bool, tabstop: usize) -> String {
    fill_whitespace(0, width, expandtab, tabstop)
}

/// Blanks that fill `width` display columns starting at column `start`.
fn fill_whitespace(start: usize, width: usize, expandtab: bool, tabstop: usize) -> String {
    let tabstop = tabstop.max(1);
    if expandtab {
        return " ".repeat(width);
    }
    let end = start + width;
    let mut out = String::new();
    let mut col = start;
    loop {
        let next_tab = col + (tabstop - col % tabstop);
        if next_tab > end || next_tab == col {
            break;
        }
        out.push('\t');
        col = next_tab;
    }
    out.push_str(&" ".repeat(end - col));
    out
}

/// The new indent after shifting (Vim's `shift_line()`).
fn shifted_indent(current: usize, sw: usize, amount: usize, left: bool, round: bool) -> usize {
    let sw = sw.max(1);
    if round {
        let mut steps = current / sw;
        let partial = !current.is_multiple_of(sw);
        let mut amount = amount;
        if partial && left {
            amount -= 1;
            steps += 1;
            steps -= 1;
            return (steps.saturating_sub(amount)) * sw;
        }
        steps = if left {
            steps.saturating_sub(amount)
        } else {
            steps.saturating_add(amount)
        };
        steps.saturating_mul(sw)
    } else if left {
        current.saturating_sub(sw.saturating_mul(amount))
    } else {
        current.saturating_add(sw.saturating_mul(amount))
    }
}

/// An edit that gives `line` an indent of `width` columns, or `None` if it has it already.
fn set_indent_edit(
    text: &Text,
    line: LineIdx,
    content: &str,
    width: usize,
    expandtab: bool,
    tabstop: usize,
) -> Option<Edit> {
    let old_len = content.len() - content.trim_start_matches([' ', '\t']).len();
    let new = make_indent(width, expandtab, tabstop);
    if content.get(..old_len) == Some(new.as_str()) {
        return None;
    }
    let base = text.line_to_byte(line).ok()?;
    Some(Edit::new(base..ByteIdx::new(base.get() + old_len), new))
}

/// The byte just after the character at `end`, or after its line break at the end of a line.
fn inclusive_end(text: &Text, end: Position) -> Option<ByteIdx> {
    let line = text.line(end.line)?;
    let len = line.len_bytes();
    let base = text.line_to_byte(end.line).ok()?;
    if end.col.get() >= len {
        // On the line break, which an inclusive motion never takes (Vim's del_bytes() fails
        // there); a Visual selection takes it with an exclusive end instead.
        return Some(ByteIdx::new(base.get() + len));
    }
    let next = next_grapheme_boundary(line, end.col.get()).unwrap_or(len);
    Some(ByteIdx::new(base.get() + next))
}

fn next_grapheme_boundary_str(s: &str, col: usize) -> usize {
    if col >= s.len() {
        return s.len();
    }
    let rope = ropey::Rope::from_str(s);
    next_grapheme_boundary(rope.slice(..), col).unwrap_or(s.len())
}

fn rot13(c: char) -> char {
    match c {
        'a'..='z' => char::from(b'a' + (u8::try_from(c).unwrap_or(b'a') - b'a' + 13) % 26),
        'A'..='Z' => char::from(b'A' + (u8::try_from(c).unwrap_or(b'A') - b'A' + 13) % 26),
        _ => c,
    }
}

#[cfg(test)]
mod indent_tests {
    use super::*;

    #[test]
    fn indents_use_tabs_unless_expandtab() {
        assert_eq!(make_indent(10, false, 8), "\t  ");
        assert_eq!(make_indent(10, true, 8), "          ");
        assert_eq!(indent_of("\t  x", 8), 10);
        assert_eq!(fill_whitespace(3, 6, false, 8), "\t ");
    }

    #[test]
    fn shiftround_rounds_to_a_multiple_of_shiftwidth() {
        assert_eq!(shifted_indent(3, 4, 1, false, true), 4);
        assert_eq!(shifted_indent(5, 4, 1, true, true), 4);
        assert_eq!(shifted_indent(8, 4, 1, true, true), 4);
        assert_eq!(shifted_indent(3, 4, 1, false, false), 7);
        assert_eq!(shifted_indent(3, 4, 1, true, false), 0);
    }

    #[test]
    fn rot13_rotates_ascii_letters_only() {
        assert_eq!(
            "Hello, é!".chars().map(rot13).collect::<String>(),
            "Uryyb, é!"
        );
    }
}
