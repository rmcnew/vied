//! Marks, the jump list, and the change list (design §5.5, `:help mark-motions`).
//!
//! Marks move with edits as Vim's `mark_adjust()` moves them: by whole lines when lines are
//! inserted or deleted, and by column only where a line is split or joined. A change within a
//! line leaves marks on that line where they are, as in Vim. A lowercase mark on a deleted
//! line is removed.

use contracts::*;
use serde::{Deserialize, Serialize};

use crate::core::text::{ByteCol, ChangeRecord, ChangeSet, LineIdx, Position};

/// The most entries a jump list keeps (`:help jumplist`).
pub const JUMP_LIST_SIZE: usize = 100;
/// The most entries a change list keeps (`:help changelist`).
pub const CHANGE_LIST_SIZE: usize = 100;
/// The most entries a tag stack keeps (`:help tagstack`).
pub const TAG_STACK_SIZE: usize = 20;

/// Where a mark went through a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkMove {
    /// The mark is at this position now.
    Moved(Position),
    /// The mark's line was deleted.
    Deleted(Position),
}

/// Moves `pos` through `change` as Vim moves marks.
#[must_use]
pub fn map_mark(pos: Position, change: &ChangeSet) -> MarkMove {
    let mut p = pos;
    let mut deleted = false;
    for record in change.records() {
        match map_through(p, record) {
            MarkMove::Moved(next) => p = next,
            MarkMove::Deleted(next) => {
                p = next;
                deleted = true;
            }
        }
    }
    if deleted {
        MarkMove::Deleted(p)
    } else {
        MarkMove::Moved(p)
    }
}

fn map_through(p: Position, r: &ChangeRecord) -> MarkMove {
    let old_lines = r.old_end.line.get() - r.start.line.get();
    let new_lines = r.new_end.line.get() - r.start.line.get();
    if p.line < r.start.line {
        return MarkMove::Moved(p);
    }
    if p.line > r.old_end.line {
        let line = p.line.saturating_add(new_lines).saturating_sub(old_lines);
        return MarkMove::Moved(Position::new(line, p.col));
    }
    if old_lines == 0 && new_lines == 0 {
        // A change within one line: Vim keeps the mark's column.
        return MarkMove::Moved(p);
    }
    let whole_lines_removed = old_lines > 0 && r.start.col.get() == 0 && r.old_end.col.get() == 0;
    let whole_lines_added = new_lines > 0 && r.start.col.get() == 0 && r.new_end.col.get() == 0;
    if whole_lines_removed || whole_lines_added {
        // Lines were deleted or inserted as a whole (`dd`, `p` of lines, `o`).
        if p.line < r.old_end.line {
            // On a deleted line.
            return MarkMove::Deleted(Position::new(r.start.line, ByteCol::ZERO));
        }
        let line = p.line.saturating_add(new_lines).saturating_sub(old_lines);
        return MarkMove::Moved(Position::new(line, p.col));
    }
    // A line was split or joined: marks after the change point move with the text.
    if p.line == r.start.line && p.col < r.start.col {
        return MarkMove::Moved(p);
    }
    if p.line == r.old_end.line && p.col >= r.old_end.col {
        let col = r
            .new_end
            .col
            .saturating_add(p.col.get().saturating_sub(r.old_end.col.get()));
        return MarkMove::Moved(Position::new(r.new_end.line, col));
    }
    if p.line > r.start.line && p.line < r.old_end.line {
        return MarkMove::Deleted(r.start);
    }
    MarkMove::Moved(r.start)
}

/// The marks of one buffer.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BufferMarks {
    lower: [Option<Position>; 26],
    /// `'[`: the start of the last changed or yanked text.
    pub change_start: Option<Position>,
    /// `']`: its end.
    pub change_end: Option<Position>,
    /// `'<`: the start of the last Visual selection.
    pub visual_start: Option<Position>,
    /// `'>`: its end.
    pub visual_end: Option<Position>,
    /// `'.`: where the last change was made.
    pub last_change: Option<Position>,
    /// `'^`: where Insert mode was last stopped.
    pub last_insert: Option<Position>,
    /// `'"`: the cursor when the buffer was last left.
    pub last_exit: Option<Position>,
    changes: Vec<Position>,
    /// Where `g;` and `g,` are in the change list; `None` past the newest entry.
    change_index: Option<usize>,
}

impl BufferMarks {
    /// Returns a lowercase mark.
    #[must_use]
    pub fn get(&self, letter: char) -> Option<Position> {
        index(letter).and_then(|i| self.lower.get(i).copied().flatten())
    }

    /// Sets a lowercase mark.
    pub fn set(&mut self, letter: char, pos: Position) {
        if let Some(slot) = index(letter).and_then(|i| self.lower.get_mut(i)) {
            *slot = Some(pos);
        }
    }

    /// Removes a lowercase mark.
    pub fn remove(&mut self, letter: char) {
        if let Some(slot) = index(letter).and_then(|i| self.lower.get_mut(i)) {
            *slot = None;
        }
    }

    /// Returns the change list, oldest first (`:help changelist`).
    #[must_use]
    pub fn changes(&self) -> &[Position] {
        &self.changes
    }

    /// Returns where `g;` and `g,` are in the change list; `None` past the newest entry.
    #[must_use]
    pub fn change_index(&self) -> Option<usize> {
        self.change_index
    }

    /// Puts the change list an earlier session kept (design §18) before this session's
    /// changes, keeping the newest [`CHANGE_LIST_SIZE`].
    #[ensures(self.changes.len() <= CHANGE_LIST_SIZE, "the change list stays within its size")]
    #[ensures(self.change_index.is_none(), "g; starts from the newest change")]
    pub fn restore_changes(&mut self, older: &[Position]) {
        let mut changes = older.to_vec();
        changes.append(&mut self.changes);
        let extra = changes.len().saturating_sub(CHANGE_LIST_SIZE);
        changes.drain(..extra);
        self.changes = changes;
        self.change_index = None;
    }

    /// Records a change at `pos` for `'.` and the change list. As in Vim, a change on the same
    /// line as the newest entry and close to it replaces that entry.
    pub fn record_change(&mut self, pos: Position, textwidth: usize) {
        self.last_change = Some(pos);
        let close = |a: Position| {
            a.line == pos.line && a.col.get().abs_diff(pos.col.get()) < textwidth.max(79)
        };
        match self.changes.last_mut() {
            Some(last) if close(*last) => *last = pos,
            _ => {
                self.changes.push(pos);
                if self.changes.len() > CHANGE_LIST_SIZE {
                    self.changes.remove(0);
                }
            }
        }
        self.change_index = None;
    }

    /// Moves `count` entries back (`g;`) or forward (`g,`) in the change list.
    ///
    /// # Errors
    ///
    /// Returns [`ChangeListError`] when there is no change list or no entry in that direction.
    pub fn step_change(&mut self, count: usize, older: bool) -> Result<Position, ChangeListError> {
        if self.changes.is_empty() {
            return Err(ChangeListError::Empty);
        }
        let len = self.changes.len();
        let current = self.change_index.unwrap_or(len);
        let target = if older {
            if current == 0 {
                return Err(ChangeListError::AtStart);
            }
            current.saturating_sub(count)
        } else {
            if current + 1 >= len {
                return Err(ChangeListError::AtEnd);
            }
            (current + count).min(len - 1)
        };
        self.change_index = Some(target);
        self.changes
            .get(target)
            .copied()
            .ok_or(ChangeListError::Empty)
    }

    /// Moves every mark through `change`. Lowercase marks on deleted lines are removed.
    pub fn map(&mut self, change: &ChangeSet) {
        for slot in &mut self.lower {
            if let Some(pos) = *slot {
                *slot = match map_mark(pos, change) {
                    MarkMove::Moved(p) => Some(p),
                    MarkMove::Deleted(_) => None,
                };
            }
        }
        let keep = |slot: &mut Option<Position>| {
            if let Some(pos) = *slot {
                *slot = Some(match map_mark(pos, change) {
                    MarkMove::Moved(p) | MarkMove::Deleted(p) => p,
                });
            }
        };
        keep(&mut self.change_start);
        keep(&mut self.change_end);
        keep(&mut self.visual_start);
        keep(&mut self.visual_end);
        keep(&mut self.last_change);
        keep(&mut self.last_insert);
        keep(&mut self.last_exit);
        for pos in &mut self.changes {
            *pos = match map_mark(*pos, change) {
                MarkMove::Moved(p) | MarkMove::Deleted(p) => p,
            };
        }
    }
}

fn index(letter: char) -> Option<usize> {
    letter
        .is_ascii_lowercase()
        .then(|| (u32::from(letter) - u32::from('a')) as usize)
}

/// Why a mark could not be used (`:help mark-motions`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MarkError {
    /// E20: the mark is not set, or is in another buffer.
    #[error("E20: Mark not set")]
    NotSet,
    /// E78: no mark has this name.
    #[error("E78: Unknown mark")]
    Unknown,
    /// E19: the mark is on a line that no longer exists.
    #[error("E19: Mark has invalid line number")]
    InvalidLine,
}

/// Why the change list could not move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ChangeListError {
    /// E664: there are no changes yet.
    #[error("E664: changelist is empty")]
    Empty,
    /// E662: at the oldest change.
    #[error("E662: At start of changelist")]
    AtStart,
    /// E663: at the newest change.
    #[error("E663: At end of changelist")]
    AtEnd,
}

/// One entry of a jump list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Jump {
    /// The buffer.
    pub buffer: crate::core::buffer::BufferId,
    /// The position.
    pub pos: Position,
}

/// A window's jump list (`:help jumplist`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JumpList {
    entries: Vec<Jump>,
    /// The current index; equal to the length when past the newest entry.
    index: usize,
}

impl JumpList {
    /// Records a jump from `from` (Vim's `setpcmark()`): an existing entry for the same line is
    /// removed, and the list is past its newest entry afterwards.
    pub fn push(&mut self, from: Jump) {
        self.entries
            .retain(|j| !(j.buffer == from.buffer && j.pos.line == from.pos.line));
        self.entries.push(from);
        if self.entries.len() > JUMP_LIST_SIZE {
            self.entries.remove(0);
        }
        self.index = self.entries.len();
    }

    /// Puts the jumps an earlier session kept (design §18) before this window's: an older jump
    /// to a line this list has already is dropped, and the newest [`JUMP_LIST_SIZE`] are kept.
    /// The list is past its newest entry afterwards.
    #[ensures(self.entries.len() <= JUMP_LIST_SIZE, "the jump list stays within its size")]
    #[ensures(self.index == self.entries.len(), "the list is past its newest entry")]
    pub fn restore(&mut self, older: &[Jump]) {
        let mut entries: Vec<Jump> = Vec::with_capacity(older.len() + self.entries.len());
        for jump in older.iter().chain(&self.entries).rev() {
            if !entries
                .iter()
                .any(|j| j.buffer == jump.buffer && j.pos.line == jump.pos.line)
            {
                entries.push(*jump);
            }
        }
        entries.truncate(JUMP_LIST_SIZE);
        entries.reverse();
        self.entries = entries;
        self.index = self.entries.len();
    }

    /// Moves `count` entries back (`<C-o>`); `current` is recorded first when leaving the end
    /// of the list, so that `<C-i>` can come back.
    pub fn older(&mut self, count: usize, current: Jump) -> Option<Jump> {
        if self.index == self.entries.len() {
            // Vim removes duplicate lines before it records the current position here
            // (`movemark()`), so an entry on the cursor line stays: `*<C-o>` returns to where
            // `*` started on the same line.
            self.entries.push(current);
            if self.entries.len() > JUMP_LIST_SIZE {
                self.entries.remove(0);
            }
            self.index = self.entries.len() - 1;
        }
        let target = self.index.checked_sub(count)?;
        self.index = target;
        self.entries.get(target).copied()
    }

    /// Moves `count` entries forward (`<C-i>`).
    pub fn newer(&mut self, count: usize) -> Option<Jump> {
        let target = self.index.checked_add(count)?;
        if target >= self.entries.len() {
            return None;
        }
        self.index = target;
        self.entries.get(target).copied()
    }

    /// Moves the entries of `buffer` through `change`; entries on deleted lines move to the
    /// start of the deletion.
    pub fn map(&mut self, buffer: crate::core::buffer::BufferId, change: &ChangeSet) {
        for jump in self.entries.iter_mut().filter(|j| j.buffer == buffer) {
            jump.pos = match map_mark(jump.pos, change) {
                MarkMove::Moved(p) | MarkMove::Deleted(p) => p,
            };
        }
    }

    /// Returns the entries, oldest first.
    #[must_use]
    pub fn entries(&self) -> &[Jump] {
        &self.entries
    }

    /// Returns the current index into [`JumpList::entries`]; equal to their number when past
    /// the newest entry.
    #[must_use]
    pub fn index(&self) -> usize {
        self.index
    }
}

/// One entry of a tag stack: a tag jumped to, and where the jump came from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TagEntry {
    /// The tag.
    pub tag: String,
    /// Where the cursor was before the jump.
    pub from: Jump,
}

/// Why `CTRL-T` cannot go back (`:help E73`, `:help E555`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TagStackError {
    /// No tag was ever jumped to.
    #[error("E73: Tag stack empty")]
    Empty,
    /// Every jump has been gone back from already.
    #[error("E555: At bottom of tag stack")]
    AtBottom,
}

/// A window's tag stack (`:help tagstack`): the tags jumped to with `:help` and `CTRL-]`,
/// and where each jump came from, for `CTRL-T`.
///
/// As in Vim, going back keeps the entries above the current one, until a new jump replaces
/// them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TagStack {
    entries: Vec<TagEntry>,
    /// The number of entries not gone back from: the next jump goes here.
    index: usize,
}

impl TagStack {
    /// Records a jump to `tag` from `from`; the entries gone back from are dropped, and the
    /// oldest entry when the stack is full.
    pub fn push(&mut self, tag: &str, from: Jump) {
        self.entries.truncate(self.index);
        self.entries.push(TagEntry {
            tag: tag.to_string(),
            from,
        });
        if self.entries.len() > TAG_STACK_SIZE {
            self.entries.remove(0);
        }
        self.index = self.entries.len();
    }

    /// Goes back `count` entries (`CTRL-T`) and returns where the oldest of them came from.
    /// Going back further than the bottom goes to the bottom, and also returns
    /// [`TagStackError::AtBottom`] for the message (Vim's `do_tag()`).
    ///
    /// # Errors
    ///
    /// Returns [`TagStackError::Empty`] if there are no entries and
    /// [`TagStackError::AtBottom`] if all of them have been gone back from.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use guru::core::buffer::BufferId;
    /// use guru::core::marks::{Jump, TagStack, TagStackError};
    /// use guru::core::text::Position;
    ///
    /// let mut stack = TagStack::default();
    /// assert_eq!(stack.pop(1), Err(TagStackError::Empty));
    /// let from = Jump { buffer: BufferId::default(), pos: Position::default() };
    /// stack.push("help", from);
    /// let (back, _) = stack.pop(1)?;
    /// assert_eq!(back.tag, "help");
    /// assert_eq!(stack.pop(1), Err(TagStackError::AtBottom));
    /// # Ok(())
    /// # }
    /// ```
    pub fn pop(
        &mut self,
        count: usize,
    ) -> Result<(TagEntry, Option<TagStackError>), TagStackError> {
        if self.entries.is_empty() {
            return Err(TagStackError::Empty);
        }
        if self.index == 0 {
            return Err(TagStackError::AtBottom);
        }
        let short = count > self.index;
        self.index = self.index.saturating_sub(count.max(1));
        let entry = self
            .entries
            .get(self.index)
            .cloned()
            .ok_or(TagStackError::AtBottom)?;
        Ok((entry, short.then_some(TagStackError::AtBottom)))
    }

    /// Moves the positions of `buffer` through `change`, as marks move.
    pub fn map(&mut self, buffer: crate::core::buffer::BufferId, change: &ChangeSet) {
        for entry in self.entries.iter_mut().filter(|e| e.from.buffer == buffer) {
            entry.from.pos = match map_mark(entry.from.pos, change) {
                MarkMove::Moved(p) | MarkMove::Deleted(p) => p,
            };
        }
    }

    /// Returns the entries, oldest first.
    #[must_use]
    pub fn entries(&self) -> &[TagEntry] {
        &self.entries
    }
}

/// Converts a line to a position at its start.
#[must_use]
pub fn line_start(line: LineIdx) -> Position {
    Position::new(line, ByteCol::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::text::{ByteIdx, Edit, Text, Transaction};

    fn at(line: usize, col: usize) -> Position {
        Position::new(LineIdx::new(line), ByteCol::new(col))
    }

    fn change(text: &str, edits: Vec<Edit>) -> ChangeSet {
        let mut t = Text::from(text);
        t.apply(&Transaction::new(edits)).expect("well formed")
    }

    #[test]
    fn marks_on_deleted_lines_are_removed_and_later_lines_shift() {
        // `dd` on line 1 of "a\nb\nc".
        let c = change(
            "a\nb\nc",
            vec![Edit::delete(ByteIdx::new(2)..ByteIdx::new(4))],
        );
        let mut marks = BufferMarks::default();
        marks.set('a', at(1, 0));
        marks.set('b', at(2, 0));
        marks.set('c', at(0, 0));
        marks.map(&c);
        assert_eq!(marks.get('a'), None);
        assert_eq!(marks.get('b'), Some(at(1, 0)));
        assert_eq!(marks.get('c'), Some(at(0, 0)));
    }

    #[test]
    fn changes_within_a_line_keep_the_column() {
        let c = change(
            "abcdef",
            vec![Edit::delete(ByteIdx::new(0)..ByteIdx::new(2))],
        );
        assert_eq!(map_mark(at(0, 4), &c), MarkMove::Moved(at(0, 4)));
    }

    #[test]
    fn splitting_and_joining_lines_move_columns() {
        // Split "abcdef" after "abc".
        let c = change("abcdef", vec![Edit::insert(ByteIdx::new(3), "\n")]);
        assert_eq!(map_mark(at(0, 4), &c), MarkMove::Moved(at(1, 1)));
        assert_eq!(map_mark(at(0, 1), &c), MarkMove::Moved(at(0, 1)));
        // Join "ab\ncd" with a space.
        let c = change(
            "ab\ncd",
            vec![Edit::new(ByteIdx::new(2)..ByteIdx::new(3), " ")],
        );
        assert_eq!(map_mark(at(1, 1), &c), MarkMove::Moved(at(0, 4)));
    }

    #[test]
    fn the_jump_list_goes_back_and_forth() {
        let buffer = crate::core::buffer::BufferId::default();
        let mut list = JumpList::default();
        let j = |line| Jump {
            buffer,
            pos: at(line, 0),
        };
        list.push(j(1));
        list.push(j(5));
        assert_eq!(list.older(1, j(9)), Some(j(5)));
        assert_eq!(list.older(1, j(9)), Some(j(1)));
        assert_eq!(list.older(1, j(9)), None);
        assert_eq!(list.newer(2), Some(j(9)));
        // The same line again replaces the old entry.
        list.push(j(1));
        assert_eq!(list.entries().len(), 3);
    }

    #[test]
    fn the_change_list_steps_through_changes() {
        let mut marks = BufferMarks::default();
        assert_eq!(marks.step_change(1, true), Err(ChangeListError::Empty));
        marks.record_change(at(1, 0), 0);
        marks.record_change(at(5, 0), 0);
        assert_eq!(marks.step_change(1, true), Ok(at(5, 0)));
        assert_eq!(marks.step_change(1, true), Ok(at(1, 0)));
        assert_eq!(marks.step_change(1, true), Err(ChangeListError::AtStart));
        assert_eq!(marks.step_change(1, false), Ok(at(5, 0)));
        assert_eq!(marks.step_change(1, false), Err(ChangeListError::AtEnd));
    }
}
