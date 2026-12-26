//! Undo and redo (`:help undo.txt`): `u`, `<C-r>`, `U`, `g-`, and `g+`.

use crate::core::buffer::BufferId;
use crate::core::text::{ByteCol, ByteIdx, ChangeSet, Edit, LineIdx, Position, Text, Transaction};
use crate::core::undo::{TimeStep, UndoPlan};

use super::Editor;

/// What `U` restores: the line where the latest changes were made, as it was before them
/// (`:help U`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LineUndo {
    buffer: BufferId,
    line: LineIdx,
    text: String,
    col: ByteCol,
}

/// What moving through the undo tree changed, for the cursor and the message.
#[derive(Debug, Clone, Copy, Default)]
struct Moved {
    top: Option<usize>,
    bottom: usize,
    changed_lines: usize,
}

impl Editor {
    pub(super) fn undo(&mut self, count: usize) {
        self.end_undo_step();
        let Some(plan) = self.undo_plan(|tree| tree.undo(count)) else {
            return;
        };
        if plan.is_empty() {
            self.info("Already at oldest change");
            self.fail();
            return;
        }
        self.apply_plan(&plan, false);
    }

    pub(super) fn redo(&mut self, count: usize) {
        self.end_undo_step();
        let Some(plan) = self.undo_plan(|tree| tree.redo(count)) else {
            return;
        };
        if plan.is_empty() {
            self.info("Already at newest change");
            self.fail();
            return;
        }
        self.apply_plan(&plan, false);
    }

    /// `g-` and `g+`: moves through the states in the order they were made.
    pub(super) fn undo_chronological(&mut self, count: usize, older: bool) {
        self.end_undo_step();
        let n = u64::try_from(count).unwrap_or(u64::MAX);
        let Some(plan) = self.undo_plan(|tree| {
            if older {
                tree.earlier(TimeStep::Changes(n))
            } else {
                tree.later(TimeStep::Changes(n))
            }
        }) else {
            return;
        };
        if plan.is_empty() {
            self.info(if older {
                "Already at oldest change"
            } else {
                "Already at newest change"
            });
            self.fail();
            return;
        }
        self.apply_plan(&plan, true);
    }

    /// `:undo {N}`: goes to the state after change N, across branches (E830 if there is no
    /// such state).
    pub(super) fn undo_to(&mut self, seq: crate::core::undo::UndoSeq) {
        self.end_undo_step();
        let Some(plan) = self.undo_plan(|tree| tree.goto(seq).unwrap_or_default()) else {
            return;
        };
        let exists = self
            .current_buffer()
            .is_some_and(|b| b.undo_tree().current() == seq);
        if plan.is_empty() {
            if !exists {
                self.error(format!("E830: Undo number {} not found", seq.get()));
            }
            return;
        }
        self.apply_plan(&plan, true);
    }

    /// `:earlier` and `:later`.
    pub(super) fn undo_time(&mut self, step: TimeStep, back: bool) {
        self.end_undo_step();
        let Some(plan) = self.undo_plan(|tree| {
            if back {
                tree.earlier(step)
            } else {
                tree.later(step)
            }
        }) else {
            return;
        };
        if plan.is_empty() {
            self.info(if back {
                "Already at oldest change"
            } else {
                "Already at newest change"
            });
            return;
        }
        self.apply_plan(&plan, true);
    }

    fn undo_plan(
        &mut self,
        plan: impl FnOnce(&mut crate::core::undo::UndoTree) -> UndoPlan,
    ) -> Option<UndoPlan> {
        if !self.check_modifiable() {
            return None;
        }
        let buf = self.buffers.get_mut(self.window.buffer())?;
        Some(plan(buf.undo_tree_mut()))
    }

    /// Applies the transactions of an undo plan and places the cursor as Vim's
    /// `u_undoredo()` does: on the cursor position saved with the change if it lies in or
    /// next to the changed lines, else on the first changed line.
    fn apply_plan(&mut self, plan: &UndoPlan, absolute: bool) {
        let id = self.window.buffer();
        let lines_before = self.text().map_or(0, Text::len_lines);
        let mut cursor = None;
        let mut changed_lines = 0;
        for step in &plan.steps {
            let mut moved = Moved::default();
            for transaction in &step.transactions {
                let Some(change) = self.apply_unrecorded(id, transaction) else {
                    return;
                };
                for record in change.records() {
                    let top = moved
                        .top
                        .map_or(record.start.line.get(), |t| t.min(record.start.line.get()));
                    moved.top = Some(top);
                    moved.bottom = moved.bottom.max(record.new_end.line.get());
                    moved.changed_lines += record.new_end.line.get() - record.start.line.get() + 1;
                }
            }
            changed_lines += moved.changed_lines;
            if let Some(top) = moved.top {
                cursor = Some(self.undo_cursor(step.cursor, top, moved.bottom));
            }
        }
        if let Some((pos, keep_col)) = cursor {
            let pos = self.clamped(pos);
            if keep_col {
                self.set_cursor(pos);
            } else {
                let sol = self.startofline();
                self.put_cursor_on_line(pos.line, sol);
            }
            self.clamp_cursor();
        }
        self.line_undo = None;
        let lines_after = self.text().map_or(0, Text::len_lines);
        let last = plan.steps.last();
        let message = undo_message(lines_before, lines_after, changed_lines);
        let current = self
            .current_buffer()
            .map_or(0, |b| b.undo_tree().current().get());
        let (word, seq) = match last {
            Some(_) if absolute && current != 0 => ("after", current),
            Some(step) if step.undo => ("before", step.seq.get()),
            Some(step) => ("after", step.seq.get()),
            None => ("after", current),
        };
        let ago = last.map_or(String::new(), |step| {
            let seconds = self.undo_clock().saturating_sub(step.time).as_secs();
            let unit = if seconds == 1 { "second" } else { "seconds" };
            format!("  {seconds} {unit} ago")
        });
        self.info(format!("{message}; {word} #{seq}{ago}"));
    }

    /// Applies a transaction from the undo tree, which records nothing new.
    fn apply_unrecorded(&mut self, id: BufferId, transaction: &Transaction) -> Option<ChangeSet> {
        let buf = self.buffers.get_mut(id)?;
        if let Err(fault) = transaction.validate(buf.text()) {
            crate::core::violation::report("Editor::apply_unrecorded", super::WELL_FORMED);
            self.error(format!("guru: internal error: {fault}"));
            return None;
        }
        match buf.apply(transaction) {
            Ok(change) => {
                self.after_change(id, &change, false);
                Some(change)
            }
            Err(error) => {
                self.error(format!("guru: internal error: {error}"));
                None
            }
        }
    }

    /// The cursor after undoing or redoing a step whose changes span lines `top` to
    /// `bottom`, and whether its column is kept.
    fn undo_cursor(&self, saved: Position, top: usize, bottom: usize) -> (Position, bool) {
        // The saved cursor can come from an undo file, so it may be any number: saturate.
        let line = saved.line.get();
        if line.saturating_add(1) >= top && line <= bottom.saturating_add(1) {
            return (saved, true);
        }
        // The first changed line; one line below the saved cursor counts as its line (`o`).
        if line.saturating_add(1) == top && top > 0 {
            return (saved, true);
        }
        let pos = Position::new(LineIdx::new(top), ByteCol::ZERO);
        (pos, false)
    }

    // ---------------------------------------------------------------------------------------
    // U.
    // ---------------------------------------------------------------------------------------

    /// Before a change: if it stays within one line, remembers that line as it was, for `U`;
    /// a change across lines forgets it.
    pub(super) fn note_line_undo(&mut self, transaction: &Transaction) {
        let id = self.window.buffer();
        let cursor = self.window.cursor();
        let Some(text) = self.text() else {
            return;
        };
        let mut line = None;
        let mut one_line = true;
        for edit in transaction.edits() {
            let range = edit.range();
            let (Ok(start), Ok(end)) =
                (text.byte_to_line(range.start), text.byte_to_line(range.end))
            else {
                one_line = false;
                break;
            };
            if start != end || edit.replacement().contains('\n') || line.is_some_and(|l| l != start)
            {
                one_line = false;
                break;
            }
            line = Some(start);
        }
        let Some(line) = line.filter(|_| one_line) else {
            self.line_undo = None;
            return;
        };
        let same = self
            .line_undo
            .as_ref()
            .is_some_and(|u| u.buffer == id && u.line == line);
        if !same {
            let saved = text.line(line).map(|l| l.to_string()).unwrap_or_default();
            let col = if cursor.line == line {
                cursor.col
            } else {
                ByteCol::ZERO
            };
            self.line_undo = Some(LineUndo {
                buffer: id,
                line,
                text: saved,
                col,
            });
        }
    }

    /// Keeps the `U` line in step with a change.
    pub(super) fn map_line_undo(&mut self, buffer: BufferId, change: &ChangeSet) {
        if let Some(undo) = self.line_undo.as_mut()
            && undo.buffer == buffer
        {
            let pos = change.map_position(
                Position::new(undo.line, ByteCol::ZERO),
                crate::core::text::Bias::Left,
            );
            undo.line = pos.line;
        }
    }

    /// `U`: restores the line of the latest changes; `U` again restores them.
    pub(super) fn undo_line(&mut self) {
        self.end_undo_step();
        let id = self.window.buffer();
        let Some(undo) = self.line_undo.clone().filter(|u| u.buffer == id) else {
            self.fail();
            return;
        };
        let Some(text) = self.text() else {
            return;
        };
        let Some(current) = text.line(undo.line).map(|l| l.to_string()) else {
            self.line_undo = None;
            self.fail();
            return;
        };
        let Ok(base) = text.line_to_byte(undo.line) else {
            return;
        };
        let range = base..ByteIdx::new(base.get() + current.len());
        let cursor_col = self.window.cursor().col;
        if self
            .apply_edits(vec![Edit::new(range, undo.text.clone())])
            .is_none()
        {
            return;
        }
        let pos = self.clamped(Position::new(undo.line, undo.col));
        self.line_undo = Some(LineUndo {
            buffer: id,
            line: undo.line,
            text: current,
            col: if self.window.cursor().line == undo.line {
                cursor_col
            } else {
                undo.col
            },
        });
        self.set_cursor(pos);
    }
}

/// Vim's undo message: the change in the number of lines, or the number of changed lines.
fn undo_message(before: usize, after: usize, changed: usize) -> String {
    use std::cmp::Ordering;
    match after.cmp(&before) {
        Ordering::Greater => {
            let n = after - before;
            if n == 1 {
                "1 more line".to_string()
            } else {
                format!("{n} more lines")
            }
        }
        Ordering::Less => {
            let n = before - after;
            if n == 1 {
                "1 line less".to_string()
            } else {
                format!("{n} fewer lines")
            }
        }
        Ordering::Equal => {
            if changed == 1 {
                "1 change".to_string()
            } else {
                format!("{changed} changes")
            }
        }
    }
}
