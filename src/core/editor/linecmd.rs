//! Ex commands that act on lines (`:help ex-edit-index`): `:d`, `:y`, `:pu`, `:m`, `:t`,
//! `:j`, `:>`, `:<`, `:le`, `:ri`, `:ce`, `:ret`, `:sor`, and `:k`.
//!
//! Each leaves the cursor where Vim's `ex_*()` function does; the comments name them.

use crate::core::edit::{MotionKind, PutStyle};
use crate::core::ex::sort::{parse_sort, sort_order};
use crate::core::ex::{CommandId, ExError, Range};
use crate::core::options::{OptionId, OptionValue};
use crate::core::registers::{RegisterKind, RegisterValue};
use crate::core::search::CaseRule;
use crate::core::text::{ByteCol, ByteIdx, Edit, LineIdx, Position, Text, line_width};
use ropey::RopeSlice;

use super::Editor;
use super::excmd::ExCall;
use super::operator::{Region, indent_of, make_indent};

impl Editor {
    /// A linewise region over the lines of a command.
    fn line_region(&self, call: &ExCall) -> Region {
        let start = Position::new(call.first(), ByteCol::ZERO);
        let end_len = self
            .text()
            .and_then(|t| t.line_len(call.last()))
            .unwrap_or(0);
        Region {
            start,
            end: Position::new(call.last(), ByteCol::new(end_len.saturating_sub(1))),
            kind: MotionKind::Linewise,
            block: None,
            register_one: false,
            end_adjusted: false,
            cursor: start,
        }
    }

    /// `:d` and `:y` (Vim's `ex_operators()`).
    pub(super) fn ex_delete_yank(&mut self, call: &ExCall) {
        let region = self.line_region(call);
        if call.id() == Some(CommandId::Yank) {
            self.op_yank(&region, call.command.register, false);
            return;
        }
        if !self.check_modifiable() {
            return;
        }
        self.set_pcmark();
        self.commit_undo();
        let _ = self.op_delete(&region, call.command.register, false);
    }

    /// `:>` and `:<` (Vim's `ex_operators()` and `op_shift()`): the cursor ends on the first
    /// non-blank of the last line.
    pub(super) fn ex_shift(&mut self, call: &ExCall) {
        if !self.check_modifiable() {
            return;
        }
        let region = self.line_region(call);
        let left = call.id() == Some(CommandId::ShiftLeft);
        self.commit_undo();
        self.op_shift(&region, left, call.command.amount);
        if !self.failed {
            self.move_to_line(call.last(), true);
        }
    }

    /// `:pu[t][!] [x]` (Vim's `ex_put()`): the register is put linewise below the line, or
    /// above it with `!`, and the cursor ends on the first non-blank of the last new line.
    pub(super) fn ex_put(&mut self, call: &ExCall) {
        if !self.check_modifiable() {
            return;
        }
        let name = self.put_register(call.command.register);
        let resume = super::repeat::Resume::Ex(call.source.clone());
        if self.needs_clipboard(name, resume) {
            return;
        }
        let Some(value) = self.registers.get(name) else {
            self.error(format!("E353: Nothing in register {}", name.to_char()));
            return;
        };
        // `:0put` works like `:1put!`.
        let (line, before) = if call.line2 == 0 {
            (LineIdx::ZERO, true)
        } else {
            (call.last(), call.command.bang)
        };
        let lines = match value.kind() {
            RegisterKind::Linewise => value.lines().to_vec(),
            RegisterKind::Charwise | RegisterKind::Blockwise { .. } => value.lines().to_vec(),
        };
        let total = lines.len();
        if !self.check_repeated_size(super::normal::put_size(&value), 1) {
            return;
        }
        self.put_cursor_on_line(line, false);
        self.commit_undo();
        let linewise = RegisterValue::new(lines, RegisterKind::Linewise);
        self.put_value(
            &linewise,
            1,
            PutStyle {
                before,
                cursor_after: false,
                indent: false,
            },
        );
        if self.failed {
            return;
        }
        // The cursor goes to the last new line (`PUT_CURSLINE`).
        let first = if before {
            line.get()
        } else {
            line.get().saturating_add(1)
        };
        let last = LineIdx::new(first.saturating_add(total).saturating_sub(1));
        self.move_to_line(last, true);
    }

    /// Evaluates the destination address of `:m` and `:t` (Vim's `ex_copymove()`): E14 if
    /// there is none or it is outside the buffer.
    fn destination(&mut self, args: &str) -> Result<usize, ExError> {
        let (range, rest) = Range::parse(args)?;
        if !rest.trim().is_empty() {
            return Err(ExError::TrailingCharacters {
                args: rest.trim().to_string(),
            });
        }
        if range.is_empty() {
            return Err(ExError::InvalidAddress);
        }
        let line = self.evaluate_range(&range)?.line2;
        let count = i64::try_from(self.line_count()).unwrap_or(i64::MAX);
        if !(0..=count).contains(&line) {
            return Err(ExError::InvalidAddress);
        }
        Ok(usize::try_from(line).unwrap_or(0))
    }

    /// `:m[ove] {address}` (Vim's `do_move()`).
    pub(super) fn ex_move(&mut self, call: &ExCall) {
        let dest = match self.destination(&call.command.args) {
            Ok(dest) => dest,
            Err(error) => return self.ex_error(&error),
        };
        let (line1, line2) = (call.line1.max(1), call.line2.max(1));
        if dest >= line1 && dest < line2 {
            self.error("E134: Cannot move a range of lines into itself");
            return;
        }
        let n = line2 - line1 + 1;
        // The cursor goes to the last moved line, even when nothing moves.
        let cursor = if dest >= line1 { dest } else { dest + n };
        if dest != line1 - 1 && dest != line2 {
            if !self.check_modifiable() {
                return;
            }
            self.commit_undo();
            if !self.move_lines(line1, line2, dest) {
                return;
            }
        }
        let sol = self.startofline();
        self.move_to_line(LineIdx::new(cursor - 1), sol);
        self.report_lines(n, "line moved", "lines moved");
    }

    /// Moves lines `line1..=line2` (1-based) below line `dest`, as one change, keeping the
    /// lowercase marks on the moved lines with them (Vim's `mark_adjust()`).
    fn move_lines(&mut self, line1: usize, line2: usize, dest: usize) -> bool {
        let Some(text) = self.text() else {
            return false;
        };
        // The span of lines that changes: the moved lines and those they pass.
        let (first, last) = if dest < line1 {
            (dest + 1, line2)
        } else {
            (line1, dest)
        };
        let lines: Vec<String> = (first..=last)
            .filter_map(|l| text.line(LineIdx::new(l - 1)).map(|s| s.to_string()))
            .collect();
        let n = line2 - line1 + 1;
        let new_line = |l: usize| -> usize {
            if (line1..=line2).contains(&l) {
                if dest < line1 {
                    l - line1 + dest + 1
                } else {
                    l + dest - line2
                }
            } else if dest < line1 {
                l + n
            } else {
                l - n
            }
        };
        let mut reordered = vec![String::new(); lines.len()];
        for (i, line) in lines.into_iter().enumerate() {
            let target = new_line(first + i) - first;
            if let Some(slot) = reordered.get_mut(target) {
                *slot = line;
            }
        }
        let Some(range) = line_span(text, first - 1, last - 1) else {
            return false;
        };
        let marks: Vec<(char, Position)> = self
            .current_buffer()
            .map(|b| {
                ('a'..='z')
                    .filter_map(|c| b.marks().get(c).map(|p| (c, p)))
                    .filter(|(_, p)| (first..=last).contains(&(p.line.get() + 1)))
                    .collect()
            })
            .unwrap_or_default();
        if self
            .apply_edits(vec![Edit::new(range, reordered.join("\n"))])
            .is_none()
        {
            return false;
        }
        if let Some(buf) = self.buffers.get_mut(self.window.buffer()) {
            for (c, pos) in marks {
                let line = LineIdx::new(new_line(pos.line.get() + 1) - 1);
                buf.marks_mut().set(c, Position::new(line, pos.col));
            }
        }
        let (start, end) = if dest < line1 {
            (dest + 1, dest + n)
        } else {
            (dest - n + 1, dest)
        };
        self.set_change_marks(
            Position::new(LineIdx::new(start - 1), ByteCol::ZERO),
            Position::new(LineIdx::new(end - 1), ByteCol::ZERO),
        );
        true
    }

    /// `:t` and `:co[py]` (Vim's `ex_copy()`): the cursor ends on the last copy.
    pub(super) fn ex_copy(&mut self, call: &ExCall) {
        let dest = match self.destination(&call.command.args) {
            Ok(dest) => dest,
            Err(error) => return self.ex_error(&error),
        };
        if !self.check_modifiable() {
            return;
        }
        let Some(text) = self.text() else {
            return;
        };
        let lines: Vec<String> = (call.line1.max(1)..=call.line2)
            .filter_map(|l| text.line(LineIdx::new(l - 1)).map(|s| s.to_string()))
            .collect();
        let n = lines.len();
        let Some(edit) = insert_lines_after(text, dest, &lines) else {
            return;
        };
        let bytes = lines.iter().map(|l| l.len() + 1).sum::<usize>();
        if !self.check_repeated_size(bytes, 1) {
            return;
        }
        self.commit_undo();
        if self.apply_edits(vec![edit]).is_none() {
            return;
        }
        self.set_change_marks(
            Position::new(LineIdx::new(dest), ByteCol::ZERO),
            Position::new(LineIdx::new(dest + n - 1), ByteCol::ZERO),
        );
        let sol = self.startofline();
        self.move_to_line(LineIdx::new(dest + n - 1), sol);
        self.report_lines(n, "more line", "more lines");
    }

    /// `:j[oin][!]` (Vim's `ex_join()`): the cursor ends on the first non-blank.
    pub(super) fn ex_join(&mut self, call: &ExCall) {
        let mut line2 = call.line2.max(1);
        let line1 = call.line1.max(1);
        if line1 == line2 {
            // `:2,2join` does nothing; `:join` on the last line fails.
            if call.addr_count >= 2 {
                return;
            }
            if line2 >= self.line_count() {
                self.fail();
                return;
            }
            line2 += 1;
        }
        if !self.check_modifiable() {
            return;
        }
        self.commit_undo();
        let first = LineIdx::new(line1 - 1);
        if self.join_lines(first, line2 - line1 + 1, !call.command.bang) {
            self.move_to_line(first, true);
        }
    }

    /// `:le[ft]`, `:ri[ght]`, and `:ce[nter]` (Vim's `ex_align()`): the cursor stays on its
    /// line, on the first non-blank.
    pub(super) fn ex_align(&mut self, call: &ExCall) {
        if !self.check_modifiable() {
            return;
        }
        let id = call.id();
        let arg = leading_number(&call.command.args);
        let left_indent = usize::try_from(arg.max(0)).unwrap_or(0);
        let width = if arg > 0 {
            usize::try_from(arg).unwrap_or(80)
        } else {
            match self.number_option(OptionId::TextWidth) {
                0 => {
                    let margin = self.number_option(OptionId::WrapMargin);
                    let width = self.window.width().saturating_sub(margin);
                    if margin > 0 && width > 0 { width } else { 80 }
                }
                tw => tw,
            }
        };
        let tabstop = self.tabstop();
        let expandtab = self.flag_option(OptionId::ExpandTab);
        let Some(text) = self.text() else {
            return;
        };
        let mut edits = Vec::new();
        for l in call.line1.max(1)..=call.line2 {
            let line = LineIdx::new(l - 1);
            let Some(slice) = text.line(line) else {
                continue;
            };
            let content = slice.to_string();
            let indent = if id == Some(CommandId::Left) {
                left_indent
            } else {
                let len =
                    trimmed_width(&content, tabstop).saturating_sub(indent_of(&content, tabstop));
                if len == 0 {
                    continue;
                }
                if id == Some(CommandId::Center) {
                    width.saturating_sub(len) / 2
                } else {
                    right_indent(&content, width, len, tabstop, expandtab)
                }
            };
            let new = make_indent(indent, expandtab, tabstop);
            let old_len = content.len() - content.trim_start_matches([' ', '\t']).len();
            if content.get(..old_len) == Some(new.as_str()) {
                continue;
            }
            let Ok(base) = text.line_to_byte(line) else {
                continue;
            };
            edits.push(Edit::new(base..ByteIdx::new(base.get() + old_len), new));
        }
        let cursor_line = self.window.cursor().line;
        if !edits.is_empty() {
            self.commit_undo();
            if self.apply_edits(edits).is_none() {
                return;
            }
        }
        self.move_to_line(cursor_line, true);
    }

    /// `:[range]ret[ab][!] [new_tabstop]` (Vim's `ex_retab()`): white space with tabs is
    /// laid out again for the new 'tabstop' (with `!`, runs of spaces too), and 'tabstop' is
    /// set.
    pub(super) fn ex_retab(&mut self, call: &ExCall) {
        let arg = call.command.args.trim();
        let old_ts = self.tabstop();
        let new_ts = if arg.is_empty() {
            old_ts
        } else {
            match arg.parse::<usize>() {
                Ok(0) => old_ts,
                Ok(n) if n <= 9999 => n,
                _ => {
                    self.ex_error(&ExError::InvalidArgumentValue {
                        arg: arg.to_string(),
                    });
                    return;
                }
            }
        };
        if !self.check_modifiable() {
            return;
        }
        let expandtab = self.flag_option(OptionId::ExpandTab);
        let Some(text) = self.text() else {
            return;
        };
        let mut edits = Vec::new();
        for l in call.line1.max(1)..=call.line2 {
            let line = LineIdx::new(l - 1);
            let Some(slice) = text.line(line) else {
                continue;
            };
            let Ok(base) = text.line_to_byte(line) else {
                continue;
            };
            let content = slice.to_string();
            for (start, end, replacement) in
                retab_line(&content, old_ts, new_ts, expandtab, call.command.bang)
            {
                edits.push(Edit::new(
                    ByteIdx::new(base.get() + start)..ByteIdx::new(base.get() + end),
                    replacement,
                ));
            }
        }
        if !edits.is_empty() {
            self.commit_undo();
            if self.apply_edits(edits).is_none() {
                return;
            }
        }
        if new_ts != old_ts
            && let Some(buf) = self.buffers.get_mut(self.window.buffer())
        {
            let ts = i64::try_from(new_ts).unwrap_or(8);
            let _ = buf
                .options_mut()
                .set(OptionId::TabStop, OptionValue::Number(ts));
        }
        // Vim's coladvance(curswant): the cursor keeps its screen column.
        let line = self.window.cursor().line;
        self.put_cursor_on_line(line, false);
        self.redraw = true;
    }

    /// `:[range]sor[t][!] [b][f][i][l][n][o][r][u][x] [/{pattern}/]` (Vim's `ex_sort()`):
    /// sorts the lines in place, changing only those that move, and leaves the cursor on the
    /// first non-blank of the first line.
    pub(super) fn ex_sort(&mut self, call: &ExCall) {
        let first = call.line1.max(1);
        if call.line2 <= first {
            // Sorting one line is quick (Vim does not even read the arguments).
            return;
        }
        let args = match parse_sort(&call.command.args) {
            Ok(args) => args,
            Err(error) => {
                self.ex_error(&error);
                return;
            }
        };
        if !self.check_modifiable() {
            return;
        }
        let pattern = match args.pattern.as_deref() {
            None => None,
            Some(text) => {
                // An empty pattern is the last one used; 'ignorecase' applies, 'smartcase'
                // does not.
                let text = if text.is_empty() {
                    match self.search.last.as_ref() {
                        Some(last) => last.pattern.clone(),
                        None => {
                            self.ex_error(&ExError::NoPreviousPattern);
                            return;
                        }
                    }
                } else {
                    text.to_owned()
                };
                let rule = CaseRule {
                    ignore_case: self.flag_option(OptionId::IgnoreCase),
                    smart_case: false,
                };
                match self.search.patterns.get(&text, rule) {
                    Ok(pattern) => Some(pattern),
                    Err(error) => {
                        self.ex_error(&ExError::from(error));
                        return;
                    }
                }
            }
        };
        let Some(text) = self.text() else {
            return;
        };
        let lines: Vec<String> = (first - 1..call.line2)
            .filter_map(|l| text.line(LineIdx::new(l)).map(|s| s.to_string()))
            .collect();
        let order = match sort_order(&lines, &args, pattern.as_deref(), call.command.bang) {
            Ok(order) => order,
            Err(error) => {
                self.ex_error(&ExError::from(error));
                return;
            }
        };
        let edits = sort_edits(text, first - 1, &lines, &order);
        if !edits.is_empty() && self.apply_edits(edits).is_none() {
            return;
        }
        let removed = lines.len() - order.len();
        self.report_lines(removed, "line less", "fewer lines");
        self.move_to_line(call.first(), true);
    }

    /// `:k{a-z}` and `:ma[rk] {a-z}` (Vim's `ex_mark()`): the mark goes on the first
    /// non-blank of the last line of the range.
    pub(super) fn ex_mark(&mut self, call: &ExCall) {
        let arg = call.command.args.trim();
        let mut chars = arg.chars();
        let Some(name) = chars.next() else {
            self.ex_error(&ExError::ArgumentRequired);
            return;
        };
        if chars.next().is_some() {
            self.ex_error(&ExError::TrailingCharacters {
                args: arg.to_string(),
            });
            return;
        }
        let line = call.last();
        let Some(slice) = self.text().and_then(|t| t.line(line)) else {
            return;
        };
        let col = crate::core::text::first_non_blank(slice);
        let saved = self.window.cursor();
        self.window
            .set_cursor_keep_curswant(Position::new(line, col));
        let valid = matches!(name, 'a'..='z' | 'A'..='Z' | '\'' | '`' | '[' | ']' | '<' | '>');
        if valid {
            self.set_mark(name);
        }
        self.window.set_cursor_keep_curswant(saved);
        if !valid {
            self.error("E191: Argument must be a letter or forward/backward quote");
        }
    }
}

/// The byte range of lines `first..=last` (0-based), without the line break after the last.
fn line_span(text: &Text, first: usize, last: usize) -> Option<std::ops::Range<ByteIdx>> {
    let start = text.line_to_byte(LineIdx::new(first)).ok()?;
    let end_start = text.line_to_byte(LineIdx::new(last)).ok()?;
    let end_len = text.line_len(LineIdx::new(last))?;
    Some(start..ByteIdx::new(end_start.get() + end_len))
}

/// An edit that inserts `lines` after line `dest` (1-based; 0 is before the first line).
fn insert_lines_after(text: &Text, dest: usize, lines: &[String]) -> Option<Edit> {
    let mut block = String::new();
    if dest >= text.len_lines() {
        // After the last line, which has no line break of its own.
        for line in lines {
            block.push('\n');
            block.push_str(line);
        }
        return Some(Edit::insert(ByteIdx::new(text.len_bytes()), block));
    }
    for line in lines {
        block.push_str(line);
        block.push('\n');
    }
    let at = text.line_to_byte(LineIdx::new(dest)).ok()?;
    Some(Edit::insert(at, block))
}

/// The number at the start of `text`, as C's `atoi()` reads it (0 if there is none).
fn leading_number(text: &str) -> i64 {
    let text = text.trim_start();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    let n = digits
        .get(..end)
        .and_then(|d| d.parse::<i64>().ok())
        .unwrap_or(0);
    if negative { -n } else { n }
}

/// The display width of a line without its trailing white space (Vim's `linelen()`).
fn trimmed_width(line: &str, tabstop: usize) -> usize {
    let trimmed = line.trim_end_matches([' ', '\t']);
    line_width(RopeSlice::from(trimmed), tabstop)
}

/// The indent that right-aligns a line at `width` (Vim's `ex_align()`): with tabs after the
/// indent, the widest indent that keeps the line within `width`.
fn right_indent(line: &str, width: usize, len: usize, tabstop: usize, expandtab: bool) -> usize {
    let rest = line.trim_start_matches([' ', '\t']);
    let mut indent = width.saturating_sub(len);
    if !rest.contains('\t') {
        return indent;
    }
    let width_with = |indent: usize| {
        let shifted = format!("{}{rest}", make_indent(indent, expandtab, tabstop));
        trimmed_width(&shifted, tabstop)
    };
    while indent > 0 {
        if width_with(indent) <= width {
            while width_with(indent + 1) <= width {
                indent += 1;
            }
            return indent;
        }
        indent -= 1;
    }
    0
}

/// The replacements `:retab` makes in one line: (start, end, new white space). Runs of white
/// space are measured with the old tabstop and laid out with the new one (Vim's
/// `ex_retab()`).
fn retab_line(
    line: &str,
    old_ts: usize,
    new_ts: usize,
    expandtab: bool,
    bang: bool,
) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut vcol = 0;
    let mut start = None::<(usize, usize)>;
    let mut got_tab = false;
    let mut spaces = 0;
    let mut chars = line.char_indices().peekable();
    loop {
        let next = chars.next();
        match next {
            Some((i, c)) if c == ' ' || c == '\t' => {
                if start.is_none() {
                    start = Some((i, vcol));
                }
                if c == ' ' {
                    spaces += 1;
                    vcol += 1;
                } else {
                    got_tab = true;
                    vcol += old_ts - vcol % old_ts;
                }
            }
            other => {
                let end = other.map_or(line.len(), |(i, _)| i);
                if let Some((start_col, start_vcol)) = start.take()
                    && (got_tab || (bang && spaces > 1))
                {
                    let len = vcol - start_vcol;
                    let (tabs, rest) = if expandtab {
                        (0, len)
                    } else {
                        tabs_and_spaces(start_vcol, vcol, new_ts)
                    };
                    if expandtab || got_tab || tabs + rest < len {
                        let new = format!("{}{}", "\t".repeat(tabs), " ".repeat(rest));
                        if line.get(start_col..end) != Some(new.as_str()) {
                            out.push((start_col, end, new));
                        }
                    }
                }
                start = None;
                got_tab = false;
                spaces = 0;
                let Some((_, c)) = other else {
                    break;
                };
                let mut buf = [0; 4];
                let s: &str = c.encode_utf8(&mut buf);
                vcol += line_width(RopeSlice::from(s), old_ts);
            }
        }
    }
    out
}

/// The tabs and spaces that span display columns `start..end` with tab stops every `ts`
/// columns (Vim's `tabstop_fromto()`).
fn tabs_and_spaces(start: usize, end: usize, ts: usize) -> (usize, usize) {
    let mut spaces = end - start;
    let mut tabs = 0;
    let first = ts - start % ts;
    if spaces >= first {
        spaces -= first;
        tabs += 1;
    }
    tabs += spaces / ts;
    spaces %= ts;
    (tabs, spaces)
}

/// The edits that put `lines`, which start at line `first`, in `order`: each line that
/// changes is replaced in place, so that marks keep their lines as in Vim, and the lines that
/// `:sort u` drops are deleted at the end.
fn sort_edits(text: &Text, first: usize, lines: &[String], order: &[usize]) -> Vec<Edit> {
    let mut edits = Vec::new();
    let line_range = |l: usize| {
        let line = LineIdx::new(first + l);
        let start = text.line_to_byte(line).ok()?;
        let len = text.line_len(line)?;
        Some(start..ByteIdx::new(start.get() + len))
    };
    for (i, &from) in order.iter().enumerate() {
        let (Some(new), Some(old)) = (lines.get(from), lines.get(i)) else {
            continue;
        };
        if new != old
            && let Some(range) = line_range(i)
        {
            edits.push(Edit::new(range, new.clone()));
        }
    }
    if order.len() < lines.len()
        && let (Some(kept), Some(last)) = (
            order.len().checked_sub(1).and_then(line_range),
            line_range(lines.len() - 1),
        )
    {
        edits.push(Edit::delete(kept.end..last.end));
    }
    edits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retab_lays_out_white_space_for_the_new_tabstop() {
        // Eight columns of indent with tabstop 4 become two tabs.
        assert_eq!(
            retab_line("\t\tx", 4, 4, false, false),
            Vec::<(usize, usize, String)>::new()
        );
        assert_eq!(
            retab_line("\tx", 8, 4, false, false),
            vec![(0, 1, "\t\t".to_string())]
        );
        assert_eq!(
            retab_line("\tx", 8, 8, true, false),
            vec![(0, 1, " ".repeat(8))]
        );
        // Runs of spaces change only with `!`.
        assert!(retab_line("        x", 8, 8, false, false).is_empty());
        assert_eq!(
            retab_line("        x", 8, 8, false, true),
            vec![(0, 8, "\t".to_string())]
        );
    }

    #[test]
    fn tab_and_space_counts_follow_tab_stops() {
        assert_eq!(tabs_and_spaces(0, 8, 8), (1, 0));
        assert_eq!(tabs_and_spaces(3, 10, 4), (2, 2));
        assert_eq!(tabs_and_spaces(1, 3, 8), (0, 2));
    }

    #[test]
    fn numbers_are_read_like_atoi() {
        assert_eq!(leading_number(" 42x"), 42);
        assert_eq!(leading_number("-3"), -3);
        assert_eq!(leading_number("x"), 0);
    }
}
