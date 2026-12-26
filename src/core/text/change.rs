//! Edits, transactions, and change sets (design §5.3).
//!
//! Every change to a buffer's text is a [`Transaction`]: sorted, disjoint [`Edit`]s, each
//! relative to the text before the transaction. Applying one with [`Text::apply`] returns a
//! [`ChangeSet`] that holds the inverse transaction (for undo), one [`ChangeRecord`] per edit in
//! the shape that tree-sitter's `InputEdit` and LSP incremental synchronization need, and a
//! position mapping that moves marks and cursors through the change.
//!
//! Transactions from outside the core (LSP workspace edits, agent writes) are validated and
//! converted with [`Transaction::from_external`], which returns an error for invalid input
//! instead of violating a contract (AGENTS.md §7.1).

use std::fmt;
use std::ops::Range;

use contracts::requires;
use serde::{Deserialize, Serialize};

use super::coords::{ByteIdx, Position};
use super::rope::{Text, TextError};
use crate::core::violation;

/// One replacement of a byte range with new text.
///
/// # Examples
///
/// ```
/// use guru::core::text::{ByteIdx, Edit};
///
/// let edit = Edit::insert(ByteIdx::new(3), "abc");
/// assert!(edit.range().is_empty());
/// assert_eq!(edit.replacement(), "abc");
/// ```
#[derive(Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Edit {
    range: Range<ByteIdx>,
    replacement: String,
}

impl fmt::Debug for Edit {
    /// Shows the range and the replacement's length only: buffer contents never go into logs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Edit")
            .field("range", &self.range)
            .field("replacement_bytes", &self.replacement.len())
            .finish()
    }
}

impl Edit {
    /// Creates an edit that replaces `range` with `replacement`.
    #[must_use]
    pub fn new(range: Range<ByteIdx>, replacement: impl Into<String>) -> Self {
        Self {
            range,
            replacement: replacement.into(),
        }
    }

    /// Creates an edit that inserts `text` at `at`.
    #[must_use]
    pub fn insert(at: ByteIdx, text: impl Into<String>) -> Self {
        Self::new(at..at, text)
    }

    /// Creates an edit that deletes `range`.
    #[must_use]
    pub fn delete(range: Range<ByteIdx>) -> Self {
        Self::new(range, String::new())
    }

    /// Returns the replaced range, relative to the text before the transaction.
    #[must_use]
    pub fn range(&self) -> Range<ByteIdx> {
        self.range.clone()
    }

    /// Returns the replacement text.
    #[must_use]
    pub fn replacement(&self) -> &str {
        &self.replacement
    }

    /// Returns `true` if the edit changes nothing: it deletes nothing and inserts nothing.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.range.is_empty() && self.replacement.is_empty()
    }
}

/// What is wrong with a malformed transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransactionFault {
    /// An edit's range ends before it starts.
    ReversedRange {
        /// The index of the edit.
        index: usize,
    },
    /// An edit starts before the previous one ends.
    Unsorted {
        /// The index of the edit.
        index: usize,
    },
    /// An edit reaches beyond the end of the text.
    OutOfBounds {
        /// The index of the edit.
        index: usize,
    },
    /// An end of an edit's range splits a UTF-8 character.
    NotCharBoundary {
        /// The index of the edit.
        index: usize,
    },
}

impl fmt::Display for TransactionFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReversedRange { index } => write!(f, "edit {index} ends before it starts"),
            Self::Unsorted { index } => {
                write!(f, "edit {index} starts before the previous edit ends")
            }
            Self::OutOfBounds { index } => {
                write!(f, "edit {index} reaches beyond the end of the text")
            }
            Self::NotCharBoundary { index } => write!(f, "edit {index} splits a character"),
        }
    }
}

/// Edits applied together as one change.
///
/// The edits are sorted and disjoint, and all are relative to the text before the
/// transaction. Two edits may touch (one ends where the next starts), and several insertions
/// may share a position; they are applied in order.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::text::{ByteIdx, Edit, Text, Transaction};
///
/// let mut text = Text::from("hello world");
/// let transaction = Transaction::new(vec![
///     Edit::new(ByteIdx::new(0)..ByteIdx::new(5), "goodbye"),
///     Edit::insert(ByteIdx::new(11), "!"),
/// ]);
/// assert!(transaction.is_well_formed(&text));
/// let change = text.apply(&transaction)?;
/// assert_eq!(text.contents(), "goodbye world!");
/// text.apply(change.inverse())?;
/// assert_eq!(text.contents(), "hello world");
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Transaction {
    edits: Vec<Edit>,
    cursor_before: Option<Position>,
    cursor_after: Option<Position>,
}

impl Transaction {
    /// Creates a transaction from edits, which must be sorted and disjoint (see
    /// [`Transaction::is_well_formed`]).
    #[must_use]
    pub fn new(edits: Vec<Edit>) -> Self {
        Self {
            edits,
            cursor_before: None,
            cursor_after: None,
        }
    }

    /// Creates a transaction with one edit.
    #[must_use]
    pub fn single(edit: Edit) -> Self {
        Self::new(vec![edit])
    }

    /// Records the cursor positions before and after the change.
    #[must_use]
    pub fn with_cursors(mut self, before: Option<Position>, after: Option<Position>) -> Self {
        self.cursor_before = before;
        self.cursor_after = after;
        self
    }

    /// Returns the edits.
    #[must_use]
    pub fn edits(&self) -> &[Edit] {
        &self.edits
    }

    /// Returns the cursor position before the change, if recorded.
    #[must_use]
    pub fn cursor_before(&self) -> Option<Position> {
        self.cursor_before
    }

    /// Returns the cursor position after the change, if recorded.
    #[must_use]
    pub fn cursor_after(&self) -> Option<Position> {
        self.cursor_after
    }

    /// Returns `true` if applying the transaction would change nothing.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.edits.iter().all(Edit::is_noop)
    }

    /// Returns `true` if the edits are sorted and disjoint, every range lies within `text`,
    /// and every range end is a UTF-8 character boundary of `text`.
    #[must_use]
    pub fn is_well_formed(&self, text: &Text) -> bool {
        self.validate(text).is_ok()
    }

    /// Checks the conditions of [`Transaction::is_well_formed`] and says which one fails.
    ///
    /// # Errors
    ///
    /// Returns the first fault found, in edit order.
    pub fn validate(&self, text: &Text) -> Result<(), TransactionFault> {
        let mut previous_end = ByteIdx::ZERO;
        for (index, edit) in self.edits.iter().enumerate() {
            let Range { start, end } = edit.range;
            if end < start {
                return Err(TransactionFault::ReversedRange { index });
            }
            if start < previous_end {
                return Err(TransactionFault::Unsorted { index });
            }
            if end.get() > text.len_bytes() {
                return Err(TransactionFault::OutOfBounds { index });
            }
            if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
                return Err(TransactionFault::NotCharBoundary { index });
            }
            previous_end = end;
        }
        Ok(())
    }

    /// Converts edits from outside the core (an LSP workspace edit, an agent write) into a
    /// transaction for `text`.
    ///
    /// The edits may come in any order; they are sorted by position, keeping the given order of
    /// insertions at the same position. Unlike [`Transaction::new`], every condition is checked
    /// and reported as an error, because the input is not under the program's control.
    ///
    /// # Errors
    ///
    /// Returns a [`ChangeError`] if an edit's position lies outside `text` or splits a
    /// character, if an edit ends before it starts, or if two edits overlap.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use guru::core::text::{ByteCol, ExternalEdit, LineIdx, Position, Text, Transaction};
    ///
    /// let mut text = Text::from("one\ntwo");
    /// let at = |line, col| Position::new(LineIdx::new(line), ByteCol::new(col));
    /// let transaction = Transaction::from_external(
    ///     &text,
    ///     vec![
    ///         ExternalEdit::new(at(1, 0), at(1, 3), "2"),
    ///         ExternalEdit::new(at(0, 0), at(0, 3), "1"),
    ///     ],
    /// )?;
    /// text.apply(&transaction)?;
    /// assert_eq!(text.contents(), "1\n2");
    /// # Ok(())
    /// # }
    /// ```
    pub fn from_external(text: &Text, edits: Vec<ExternalEdit>) -> Result<Self, ChangeError> {
        let mut converted = Vec::with_capacity(edits.len());
        for (index, edit) in edits.into_iter().enumerate() {
            let start = external_offset(text, index, edit.start)?;
            let end = external_offset(text, index, edit.end)?;
            if end < start {
                return Err(ChangeError::ReversedRange { index });
            }
            converted.push((index, Edit::new(start..end, edit.text)));
        }
        // A stable sort keeps insertions at one position in their given order.
        converted.sort_by_key(|(_, edit)| (edit.range.start, edit.range.end));
        for pair in converted.windows(2) {
            if let [(first, a), (second, b)] = pair
                && b.range.start < a.range.end
            {
                return Err(ChangeError::Overlapping {
                    first: *first.min(second),
                    second: *first.max(second),
                });
            }
        }
        Ok(Self::new(
            converted.into_iter().map(|(_, edit)| edit).collect(),
        ))
    }
}

fn external_offset(text: &Text, index: usize, pos: Position) -> Result<ByteIdx, ChangeError> {
    let offset = text
        .position_to_byte(pos)
        .map_err(|_| ChangeError::OutOfBounds {
            index,
            position: pos,
        })?;
    if !text.is_char_boundary(offset) {
        return Err(ChangeError::NotCharBoundary {
            index,
            position: pos,
        });
    }
    Ok(offset)
}

/// An edit from outside the core, in line and byte-column positions.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ExternalEdit {
    /// Where the replaced text starts.
    pub start: Position,
    /// Where the replaced text ends (exclusive).
    pub end: Position,
    /// The new text.
    pub text: String,
}

impl fmt::Debug for ExternalEdit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalEdit")
            .field("start", &self.start)
            .field("end", &self.end)
            .field("text_bytes", &self.text.len())
            .finish()
    }
}

impl ExternalEdit {
    /// Creates an external edit.
    #[must_use]
    pub fn new(start: Position, end: Position, text: impl Into<String>) -> Self {
        Self {
            start,
            end,
            text: text.into(),
        }
    }
}

/// Why an external edit could not be converted into a transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ChangeError {
    /// A position lies outside the text.
    #[error("edit {index}: position {position} is outside the text")]
    OutOfBounds {
        /// The index of the edit, in the order given.
        index: usize,
        /// The offending position.
        position: Position,
    },
    /// A position splits a character.
    #[error("edit {index}: position {position} splits a character")]
    NotCharBoundary {
        /// The index of the edit, in the order given.
        index: usize,
        /// The offending position.
        position: Position,
    },
    /// An edit ends before it starts.
    #[error("edit {index} ends before it starts")]
    ReversedRange {
        /// The index of the edit, in the order given.
        index: usize,
    },
    /// Two edits overlap.
    #[error("edits {first} and {second} overlap")]
    Overlapping {
        /// The index of one edit, in the order given.
        first: usize,
        /// The index of the other.
        second: usize,
    },
}

/// Which side of an insertion a mapped position stays on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Bias {
    /// Stay before text inserted at the position; move to the start of replaced text.
    #[default]
    Left,
    /// Move after text inserted at the position; move to the end of replacement text.
    Right,
}

/// One applied edit, in the coordinates of the text as it was when the edit was applied.
///
/// The records of a change set are in application order: each is relative to the text after
/// the records before it, which is the shape tree-sitter's `InputEdit` and LSP
/// `contentChanges` expect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChangeRecord {
    /// Where the change starts, as a byte offset.
    pub start_byte: ByteIdx,
    /// Where the replaced text ended, as a byte offset.
    pub old_end_byte: ByteIdx,
    /// Where the new text ends, as a byte offset.
    pub new_end_byte: ByteIdx,
    /// Where the change starts.
    pub start: Position,
    /// Where the replaced text ended.
    pub old_end: Position,
    /// Where the new text ends.
    pub new_end: Position,
}

/// The result of applying a [`Transaction`]: its inverse, its change records, and a position
/// mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeSet {
    transaction: Transaction,
    inverse: Transaction,
    records: Vec<ChangeRecord>,
}

impl ChangeSet {
    /// Returns the transaction that was applied.
    #[must_use]
    pub fn transaction(&self) -> &Transaction {
        &self.transaction
    }

    /// Returns the transaction that undoes the change; its cursors are swapped.
    #[must_use]
    pub fn inverse(&self) -> &Transaction {
        &self.inverse
    }

    /// Returns the change records, in application order.
    #[must_use]
    pub fn records(&self) -> &[ChangeRecord] {
        &self.records
    }

    /// Iterates over the change records with the text each inserted.
    pub fn changes(&self) -> impl Iterator<Item = (&ChangeRecord, &str)> {
        self.records
            .iter()
            .zip(self.transaction.edits.iter().map(Edit::replacement))
    }

    /// Returns the first and last lines of the new text that the change touched, or `None`
    /// if it changed nothing.
    #[must_use]
    pub fn line_span(&self) -> Option<(Position, Position)> {
        let first = self.records.first()?;
        let last = self.records.last()?;
        Some((first.start, last.new_end))
    }

    /// Maps an offset in the text before the change to the text after it.
    ///
    /// Offsets before an edit stay; offsets after it shift by the change in length. An offset
    /// inside replaced text, or at a position where text was inserted, goes to the start of
    /// the new text with [`Bias::Left`] and to its end with [`Bias::Right`].
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use guru::core::text::{Bias, ByteIdx, Edit, Text, Transaction};
    ///
    /// let mut text = Text::from("abcdef");
    /// let change = text.apply(&Transaction::single(Edit::insert(ByteIdx::new(2), "XY")))?;
    /// assert_eq!(change.map(ByteIdx::new(2), Bias::Left), ByteIdx::new(2));
    /// assert_eq!(change.map(ByteIdx::new(2), Bias::Right), ByteIdx::new(4));
    /// assert_eq!(change.map(ByteIdx::new(5), Bias::Left), ByteIdx::new(7));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn map(&self, offset: ByteIdx, bias: Bias) -> ByteIdx {
        let mut added = 0usize;
        let mut removed = 0usize;
        let p = offset.get();
        for edit in &self.transaction.edits {
            let start = edit.range.start.get();
            let end = edit.range.end.get();
            let inserted = edit.replacement.len();
            if p < start {
                break;
            }
            let inside = p < end || start == end && p == start;
            if inside {
                let new_start = start.saturating_add(added).saturating_sub(removed);
                return ByteIdx::new(match bias {
                    Bias::Left => new_start,
                    Bias::Right => new_start.saturating_add(inserted),
                });
            }
            added = added.saturating_add(inserted);
            removed = removed.saturating_add(end - start);
        }
        ByteIdx::new(p.saturating_add(added).saturating_sub(removed))
    }

    /// Maps a position in the text before the change to the text after it, with the same
    /// rules as [`ChangeSet::map`]. It needs neither text: the records carry the points.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use guru::core::text::{Bias, ByteCol, ByteIdx, Edit, LineIdx, Position, Text, Transaction};
    ///
    /// let mut text = Text::from("ab\ncd");
    /// let change = text.apply(&Transaction::single(Edit::insert(ByteIdx::new(1), "x\ny")))?;
    /// let old = Position::new(LineIdx::new(0), ByteCol::new(2));
    /// assert_eq!(
    ///     change.map_position(old, Bias::Left),
    ///     Position::new(LineIdx::new(1), ByteCol::new(2)),
    /// );
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn map_position(&self, position: Position, bias: Bias) -> Position {
        let mut p = position;
        for record in &self.records {
            if p < record.start {
                // Records are in ascending order of the text at each step, and every later
                // record starts at or after this one's new end.
                break;
            }
            let inside = p < record.old_end || record.start == record.old_end && p == record.start;
            if inside {
                return match bias {
                    Bias::Left => record.start,
                    Bias::Right => record.new_end,
                };
            }
            p = if p.line == record.old_end.line {
                Position::new(
                    record.new_end.line,
                    record
                        .new_end
                        .col
                        .saturating_add(p.col.get().saturating_sub(record.old_end.col.get())),
                )
            } else {
                Position::new(
                    p.line
                        .saturating_add(record.new_end.line.get())
                        .saturating_sub(record.old_end.line.get()),
                    p.col,
                )
            };
        }
        p
    }
}

impl Text {
    /// Applies `transaction` and returns the resulting change set.
    ///
    /// The change is atomic: if it fails, the text is unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`TextError::MalformedTransaction`] if the edits are unsorted, overlap, fall
    /// outside the text, or split a UTF-8 character.
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if the transaction is malformed (contract violation);
    /// release builds return the error instead.
    #[requires(
        transaction.is_well_formed(self),
        "edits are sorted, disjoint, in bounds, and on character boundaries"
    )]
    #[ensures(
        ret.as_ref().is_err() || ret.as_ref().is_ok_and(|c| c.inverse().is_well_formed(self)),
        "the inverse applies to the new text"
    )]
    pub fn apply(&mut self, transaction: &Transaction) -> Result<ChangeSet, TextError> {
        if let Err(fault) = transaction.validate(self) {
            violation::report(
                "Text::apply",
                "edits are sorted, disjoint, in bounds, and on character boundaries",
            );
            return Err(TextError::MalformedTransaction { fault });
        }
        // Edits are applied front to back to a copy (O(1) to make), so a failure part way
        // leaves `self` unchanged. Each edit's offsets shift by the length change of the edits
        // before it.
        let mut work = self.clone();
        let mut records = Vec::with_capacity(transaction.edits.len());
        let mut inverse = Vec::with_capacity(transaction.edits.len());
        let mut added = 0usize;
        let mut removed = 0usize;
        for edit in &transaction.edits {
            let old_len = edit.range.end.get() - edit.range.start.get();
            let start = ByteIdx::new(
                edit.range
                    .start
                    .get()
                    .saturating_add(added)
                    .saturating_sub(removed),
            );
            let old_end = start.saturating_add(old_len);
            let start_pos = work.byte_to_position(start)?;
            let old_end_pos = work.byte_to_position(old_end)?;
            let removed_text = work.slice_to_string(start..old_end)?;
            work.replace(start..old_end, &edit.replacement)?;
            let new_end = start.saturating_add(edit.replacement.len());
            let new_end_pos = work.byte_to_position(new_end)?;
            records.push(ChangeRecord {
                start_byte: start,
                old_end_byte: old_end,
                new_end_byte: new_end,
                start: start_pos,
                old_end: old_end_pos,
                new_end: new_end_pos,
            });
            inverse.push(Edit::new(start..new_end, removed_text));
            added = added.saturating_add(edit.replacement.len());
            removed = removed.saturating_add(old_len);
        }
        *self = work;
        Ok(ChangeSet {
            transaction: transaction.clone(),
            inverse: Transaction {
                edits: inverse,
                cursor_before: transaction.cursor_after,
                cursor_after: transaction.cursor_before,
            },
            records,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::text::{ByteCol, LineIdx};
    use proptest::prelude::*;

    fn b(n: usize) -> ByteIdx {
        ByteIdx::new(n)
    }

    fn at(line: usize, col: usize) -> Position {
        Position::new(LineIdx::new(line), ByteCol::new(col))
    }

    #[test]
    fn records_use_the_coordinates_of_the_text_at_each_step() {
        let mut text = Text::from("ab\ncd\nef");
        let change = text
            .apply(&Transaction::new(vec![
                Edit::new(b(0)..b(3), "X"),
                Edit::new(b(6)..b(7), "Y\nZ"),
            ]))
            .expect("well formed");
        assert_eq!(text.contents(), "Xcd\nY\nZf");
        let records = change.records();
        assert_eq!(records[0].start_byte, b(0));
        assert_eq!(records[0].old_end, at(1, 0));
        assert_eq!(records[0].new_end, at(0, 1));
        // The second edit started at byte 6 of the old text, which is byte 4 after the first.
        assert_eq!(records[1].start_byte, b(4));
        assert_eq!(records[1].start, at(1, 0));
        assert_eq!(records[1].old_end, at(1, 1));
        assert_eq!(records[1].new_end, at(2, 1));
    }

    #[test]
    fn validation_names_the_fault() {
        let text = Text::from("aé");
        let check = |edits: Vec<Edit>| Transaction::new(edits).validate(&text);
        assert_eq!(
            check(vec![Edit::new(b(2)..b(1), "")]),
            Err(TransactionFault::ReversedRange { index: 0 })
        );
        assert_eq!(
            check(vec![Edit::delete(b(1)..b(3)), Edit::delete(b(0)..b(1))]),
            Err(TransactionFault::Unsorted { index: 1 })
        );
        assert_eq!(
            check(vec![Edit::insert(b(4), "x")]),
            Err(TransactionFault::OutOfBounds { index: 0 })
        );
        assert_eq!(
            check(vec![Edit::insert(b(2), "x")]),
            Err(TransactionFault::NotCharBoundary { index: 0 })
        );
        assert_eq!(
            check(vec![Edit::insert(b(1), "x"), Edit::insert(b(1), "y")]),
            Ok(())
        );
    }

    #[test]
    fn insertions_at_one_position_apply_in_order() {
        let mut text = Text::from("ab");
        let change = text
            .apply(&Transaction::new(vec![
                Edit::insert(b(1), "1"),
                Edit::insert(b(1), "2"),
            ]))
            .expect("well formed");
        assert_eq!(text.contents(), "a12b");
        text.apply(change.inverse()).expect("inverse applies");
        assert_eq!(text.contents(), "ab");
    }

    #[test]
    fn the_inverse_swaps_the_cursors() {
        let mut text = Text::from("abc");
        let change = text
            .apply(
                &Transaction::single(Edit::delete(b(0)..b(1)))
                    .with_cursors(Some(at(0, 0)), Some(at(0, 1))),
            )
            .expect("well formed");
        assert_eq!(change.inverse().cursor_before(), Some(at(0, 1)));
        assert_eq!(change.inverse().cursor_after(), Some(at(0, 0)));
    }

    #[test]
    fn mapping_moves_positions_through_replacements() {
        let mut text = Text::from("0123456789");
        let change = text
            .apply(&Transaction::new(vec![
                Edit::new(b(2)..b(4), "abc"),
                Edit::delete(b(6)..b(8)),
            ]))
            .expect("well formed");
        assert_eq!(text.contents(), "01abc4589");
        assert_eq!(change.map(b(1), Bias::Left), b(1));
        assert_eq!(change.map(b(2), Bias::Left), b(2));
        assert_eq!(change.map(b(3), Bias::Right), b(5));
        assert_eq!(change.map(b(4), Bias::Left), b(5));
        assert_eq!(change.map(b(7), Bias::Left), b(7));
        assert_eq!(change.map(b(7), Bias::Right), b(7));
        assert_eq!(change.map(b(9), Bias::Left), b(8));
        assert_eq!(change.map(b(10), Bias::Left), b(9));
        assert_eq!(change.map_position(at(0, 9), Bias::Left), at(0, 8));
    }

    #[test]
    fn external_edits_are_sorted_and_checked() {
        let text = Text::from("héllo\nworld");
        let edit = |s: Position, e: Position| ExternalEdit::new(s, e, "x");
        assert_eq!(
            Transaction::from_external(&text, vec![edit(at(2, 0), at(2, 0))]),
            Err(ChangeError::OutOfBounds {
                index: 0,
                position: at(2, 0)
            })
        );
        assert_eq!(
            Transaction::from_external(&text, vec![edit(at(0, 2), at(0, 3))]),
            Err(ChangeError::NotCharBoundary {
                index: 0,
                position: at(0, 2)
            })
        );
        assert_eq!(
            Transaction::from_external(&text, vec![edit(at(1, 2), at(1, 1))]),
            Err(ChangeError::ReversedRange { index: 0 })
        );
        assert_eq!(
            Transaction::from_external(
                &text,
                vec![edit(at(1, 1), at(1, 4)), edit(at(1, 0), at(1, 2))]
            ),
            Err(ChangeError::Overlapping {
                first: 0,
                second: 1
            })
        );
        let ok = Transaction::from_external(
            &text,
            vec![
                ExternalEdit::new(at(1, 0), at(1, 0), "2"),
                ExternalEdit::new(at(0, 0), at(0, 0), "0"),
                ExternalEdit::new(at(1, 0), at(1, 0), "3"),
            ],
        )
        .expect("valid edits");
        let mut applied = text.clone();
        applied.apply(&ok).expect("well formed");
        assert_eq!(applied.contents(), "0héllo\n23world");
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "edits are sorted, disjoint, in bounds, and on character boundaries")]
    fn malformed_transactions_violate_the_contract() {
        let mut text = Text::from("abc");
        let _ = text.apply(&Transaction::new(vec![Edit::insert(b(9), "x")]));
    }

    /// Generates a text and a well-formed transaction for it.
    fn text_and_transaction() -> impl Strategy<Value = (String, Vec<(usize, usize, String)>)> {
        "[a-c\né界\n]{0,24}".prop_flat_map(|s| {
            let boundaries: Vec<usize> = s
                .char_indices()
                .map(|(i, _)| i)
                .chain(std::iter::once(s.len()))
                .collect();
            let n = boundaries.len();
            let edits = proptest::collection::vec((0..n, 0..n, "[xy\né]{0,4}"), 0..5);
            (Just(s), edits).prop_map(move |(s, raw)| {
                // Sort the endpoints and drop overlaps so the edits are well formed.
                let mut ranges: Vec<(usize, usize, String)> = raw
                    .into_iter()
                    .map(|(a, b, r)| {
                        let (lo, hi) = (a.min(b), a.max(b));
                        (boundaries[lo], boundaries[hi], r)
                    })
                    .collect();
                ranges.sort_by_key(|(lo, hi, _)| (*lo, *hi));
                let mut kept: Vec<(usize, usize, String)> = Vec::new();
                for range in ranges {
                    if kept.last().is_none_or(|last| range.0 >= last.1) {
                        kept.push(range);
                    }
                }
                (s, kept)
            })
        })
    }

    fn reference_apply(s: &str, edits: &[(usize, usize, String)]) -> String {
        let mut out = String::new();
        let mut pos = 0;
        for (start, end, replacement) in edits {
            out.push_str(&s[pos..*start]);
            out.push_str(replacement);
            pos = *end;
        }
        out.push_str(&s[pos..]);
        out
    }

    proptest! {
        #[test]
        fn applying_then_inverting_restores_the_text((s, raw) in text_and_transaction()) {
            let edits: Vec<Edit> = raw
                .iter()
                .map(|(a, e, r)| Edit::new(b(*a)..b(*e), r.clone()))
                .collect();
            let transaction = Transaction::new(edits);
            let mut text = Text::from(s.as_str());
            let change = text.apply(&transaction)?;
            prop_assert_eq!(text.contents(), reference_apply(&s, &raw));
            text.apply(change.inverse())?;
            prop_assert_eq!(text.contents(), s);
        }

        #[test]
        fn records_reproduce_the_new_text((s, raw) in text_and_transaction()) {
            let edits: Vec<Edit> = raw
                .iter()
                .map(|(a, e, r)| Edit::new(b(*a)..b(*e), r.clone()))
                .collect();
            let mut text = Text::from(s.as_str());
            let change = text.apply(&Transaction::new(edits))?;
            // Replaying the records one by one, each in the coordinates of the text so far,
            // gives the same result, and their points agree with their byte offsets.
            let mut replay = s.clone();
            for (record, inserted) in change.changes() {
                let before = Text::from(replay.as_str());
                prop_assert_eq!(before.byte_to_position(record.start_byte)?, record.start);
                prop_assert_eq!(before.byte_to_position(record.old_end_byte)?, record.old_end);
                replay.replace_range(
                    record.start_byte.get()..record.old_end_byte.get(),
                    inserted,
                );
                let after = Text::from(replay.as_str());
                prop_assert_eq!(after.byte_to_position(record.new_end_byte)?, record.new_end);
            }
            prop_assert_eq!(replay, text.contents());
        }

        #[test]
        fn mapping_is_monotonic_and_agrees_with_the_edits(
            (s, raw) in text_and_transaction()
        ) {
            let edits: Vec<Edit> = raw
                .iter()
                .map(|(a, e, r)| Edit::new(b(*a)..b(*e), r.clone()))
                .collect();
            let mut text = Text::from(s.as_str());
            let change = text.apply(&Transaction::new(edits))?;
            let new_len = text.len_bytes();
            for bias in [Bias::Left, Bias::Right] {
                let mut previous = ByteIdx::ZERO;
                for offset in 0..=s.len() {
                    let mapped = change.map(b(offset), bias);
                    prop_assert!(mapped >= previous);
                    prop_assert!(mapped.get() <= new_len);
                    previous = mapped;
                }
                for offset in s.char_indices().map(|(i, _)| i).chain(std::iter::once(s.len())) {
                    let old = Text::from(s.as_str()).byte_to_position(b(offset))?;
                    let mapped = text.byte_to_position(change.map(b(offset), bias))?;
                    prop_assert_eq!(change.map_position(old, bias), mapped);
                }
                // Text outside every edit keeps its content: the byte after an unchanged
                // offset is the same byte.
                for offset in 0..s.len() {
                    let untouched = raw.iter().all(|(a, e, _)| offset < *a || offset >= *e);
                    let strictly_outside = raw
                        .iter()
                        .all(|(a, e, _)| offset < *a || offset >= *e && !(a == e && offset == *a));
                    if untouched && strictly_outside {
                        let mapped = change.map(b(offset), bias);
                        prop_assert_eq!(text.byte(mapped), Some(s.as_bytes()[offset]));
                    }
                }
            }
        }
    }
}
