//! [`Text`]: the rope that holds a buffer's contents.
//!
//! `Text` wraps `ropey::Rope` and is the only code that calls ropey's char-indexed API: the rest
//! of the editor works with byte offsets ([`ByteIdx`]) and converts here. Every conversion
//! checks its bounds and returns an error instead of panicking, because ropey panics on
//! out-of-range indices and release builds do not check contracts (design §5.3, D34).
//!
//! Lines are joined by `\n` with no terminator after the last line: a file's final newline is
//! recorded in its metadata (`endofline`), as in Vim, so an empty buffer has one empty line.

use std::fmt;
use std::ops::Range;

use contracts::requires;
use ropey::{Rope, RopeSlice};

use super::change::TransactionFault;
use super::coords::{ByteCol, ByteIdx, CharIdx, LineIdx, Position};
use crate::core::violation;

/// An error from a text coordinate conversion.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TextError {
    /// A byte offset lies beyond the end of the text.
    #[error("byte offset {offset} is beyond the end of the text ({len} bytes)")]
    ByteOutOfBounds {
        /// The offending offset.
        offset: usize,
        /// The length of the text in bytes.
        len: usize,
    },
    /// A byte offset splits a UTF-8 character.
    #[error("byte offset {offset} is not on a character boundary")]
    NotCharBoundary {
        /// The offending offset.
        offset: usize,
    },
    /// A character index lies beyond the end of the text.
    #[error("character index {index} is beyond the end of the text ({len} characters)")]
    CharOutOfBounds {
        /// The offending index.
        index: usize,
        /// The length of the text in characters.
        len: usize,
    },
    /// A line index lies beyond the last line.
    #[error("line {line} is beyond the last line ({count} lines)")]
    LineOutOfBounds {
        /// The offending zero-based line index.
        line: usize,
        /// The number of lines.
        count: usize,
    },
    /// A column lies beyond the end of its line.
    #[error("column {col} is beyond the end of line {line} ({len} bytes)")]
    ColumnOutOfBounds {
        /// The zero-based line index.
        line: usize,
        /// The offending byte column.
        col: usize,
        /// The length of the line in bytes.
        len: usize,
    },
    /// A transaction's edits are unsorted, overlap, fall outside the text, or split a
    /// character; the text is left unchanged.
    #[error("malformed transaction: {fault}")]
    MalformedTransaction {
        /// What is wrong with it.
        fault: TransactionFault,
    },
    /// A byte range ends before it starts.
    #[error("byte range {start}..{end} ends before it starts")]
    ReversedRange {
        /// The start of the range.
        start: usize,
        /// The end of the range.
        end: usize,
    },
}

/// The contents of a buffer.
///
/// Cloning is O(1) and shares structure, so background work receives clones instead of locks
/// (design §4.4).
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::text::{ByteIdx, LineIdx, Text};
///
/// let text = Text::from("héllo\nworld");
/// assert_eq!(text.len_lines(), 2);
/// assert_eq!(text.line_to_byte(LineIdx::new(1))?, ByteIdx::new(7));
/// assert!(!text.is_char_boundary(ByteIdx::new(2))); // inside 'é'
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Default, PartialEq)]
pub struct Text {
    rope: Rope,
}

impl fmt::Debug for Text {
    /// Shows only the size: buffer contents never go into logs or debug output.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Text")
            .field("bytes", &self.rope.len_bytes())
            .field("lines", &self.rope.len_lines())
            .finish()
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Self {
        Self {
            rope: Rope::from_str(text),
        }
    }
}

impl From<Rope> for Text {
    fn from(rope: Rope) -> Self {
        Self { rope }
    }
}

impl Text {
    /// Creates an empty text: one empty line.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes everything from byte `at` on.
    ///
    /// # Errors
    ///
    /// Returns a [`TextError`] if `at` is past the end or not at a character boundary.
    pub(crate) fn truncate(&mut self, at: ByteIdx) -> Result<(), TextError> {
        let end = ByteIdx::new(self.len_bytes());
        self.replace(at..end, "")
    }

    /// Adds `text` at the end.
    pub(crate) fn push_str(&mut self, text: &str) {
        let end = self.rope.len_chars();
        self.rope.insert(end, text);
    }

    /// Returns the whole text as one string.
    ///
    /// `Text` has no `Display` implementation on purpose, so that buffer contents cannot end up
    /// in logs or messages by accident; call this where a copy is really wanted.
    #[must_use]
    pub fn contents(&self) -> String {
        self.rope.to_string()
    }

    /// Returns the length in bytes.
    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    /// Returns `true` if the text has no characters (a single empty line).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rope.len_bytes() == 0
    }

    /// Returns the number of lines; at least one.
    #[must_use]
    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }

    /// Returns the index of the last line.
    #[must_use]
    pub fn last_line(&self) -> LineIdx {
        LineIdx::new(self.rope.len_lines().saturating_sub(1))
    }

    /// Iterates over the text's chunks without copying.
    pub fn chunks(&self) -> impl Iterator<Item = &str> {
        self.rope.chunks()
    }

    /// Returns the bytes from `offset` to the end of the chunk that holds it, without copying;
    /// empty at or past the end of the text. Readers such as tree-sitter's parser call it
    /// again with the offset after what they got.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::text::Text;
    ///
    /// let text = Text::from("hello");
    /// assert_eq!(text.bytes_from(1), b"ello");
    /// assert!(text.bytes_from(5).is_empty());
    /// ```
    #[must_use]
    pub fn bytes_from(&self, offset: usize) -> &[u8] {
        if offset >= self.rope.len_bytes() {
            return &[];
        }
        let (chunk, start, _, _) = self.rope.chunk_at_byte(offset);
        chunk
            .as_bytes()
            .get(offset.saturating_sub(start)..)
            .unwrap_or_default()
    }

    /// Returns `true` if `offset` lies on a UTF-8 character boundary within the text (the end
    /// of the text counts as a boundary).
    #[must_use]
    pub fn is_char_boundary(&self, offset: ByteIdx) -> bool {
        let Ok(char_idx) = self.rope.try_byte_to_char(offset.get()) else {
            return false;
        };
        self.rope.try_char_to_byte(char_idx).ok() == Some(offset.get())
    }

    /// Converts a byte offset to a character index.
    ///
    /// # Errors
    ///
    /// Returns [`TextError::ByteOutOfBounds`] if `offset` is beyond the end of the text, and
    /// [`TextError::NotCharBoundary`] if it splits a character.
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if `offset` is beyond the end of the text (contract
    /// violation).
    #[requires(offset.get() <= self.len_bytes(), "byte offset is within the text")]
    pub fn byte_to_char(&self, offset: ByteIdx) -> Result<CharIdx, TextError> {
        let len = self.len_bytes();
        if offset.get() > len {
            violation::report("Text::byte_to_char", "byte offset is within the text");
            return Err(TextError::ByteOutOfBounds {
                offset: offset.get(),
                len,
            });
        }
        let index =
            self.rope
                .try_byte_to_char(offset.get())
                .map_err(|_| TextError::ByteOutOfBounds {
                    offset: offset.get(),
                    len,
                })?;
        if self.rope.try_char_to_byte(index).ok() != Some(offset.get()) {
            return Err(TextError::NotCharBoundary {
                offset: offset.get(),
            });
        }
        Ok(CharIdx::new(index))
    }

    /// Converts a character index to a byte offset.
    ///
    /// # Errors
    ///
    /// Returns [`TextError::CharOutOfBounds`] if `index` is beyond the end of the text.
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if `index` is beyond the end of the text (contract
    /// violation).
    #[requires(index.get() <= self.rope.len_chars(), "char index is within the text")]
    pub fn char_to_byte(&self, index: CharIdx) -> Result<ByteIdx, TextError> {
        if index.get() > self.rope.len_chars() {
            violation::report("Text::char_to_byte", "char index is within the text");
            return Err(TextError::CharOutOfBounds {
                index: index.get(),
                len: self.rope.len_chars(),
            });
        }
        self.rope
            .try_char_to_byte(index.get())
            .map(ByteIdx::new)
            .map_err(|_| TextError::CharOutOfBounds {
                index: index.get(),
                len: self.rope.len_chars(),
            })
    }

    /// Returns the line that contains byte `offset`.
    ///
    /// # Errors
    ///
    /// Returns [`TextError::ByteOutOfBounds`] if `offset` is beyond the end of the text.
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if `offset` is beyond the end of the text (contract
    /// violation).
    #[requires(offset.get() <= self.len_bytes(), "byte offset is within the text")]
    pub fn byte_to_line(&self, offset: ByteIdx) -> Result<LineIdx, TextError> {
        if offset.get() > self.len_bytes() {
            violation::report("Text::byte_to_line", "byte offset is within the text");
            return Err(TextError::ByteOutOfBounds {
                offset: offset.get(),
                len: self.len_bytes(),
            });
        }
        self.rope
            .try_byte_to_line(offset.get())
            .map(LineIdx::new)
            .map_err(|_| TextError::ByteOutOfBounds {
                offset: offset.get(),
                len: self.len_bytes(),
            })
    }

    /// Returns the byte offset where `line` starts.
    ///
    /// # Errors
    ///
    /// Returns [`TextError::LineOutOfBounds`] if `line` is beyond the last line.
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if `line` is beyond the last line (contract violation).
    #[requires(line.get() < self.len_lines(), "line is within the text")]
    pub fn line_to_byte(&self, line: LineIdx) -> Result<ByteIdx, TextError> {
        if line.get() >= self.len_lines() {
            violation::report("Text::line_to_byte", "line is within the text");
            return Err(self.line_out_of_bounds(line));
        }
        self.rope
            .try_line_to_byte(line.get())
            .map(ByteIdx::new)
            .map_err(|_| self.line_out_of_bounds(line))
    }

    /// Returns `line` without its line break, or `None` if it is beyond the last line.
    #[must_use]
    pub fn line(&self, line: LineIdx) -> Option<RopeSlice<'_>> {
        let slice = self.rope.get_line(line.get())?;
        let len = slice.len_bytes();
        if len > 0 && slice.get_byte(len - 1) == Some(b'\n') {
            slice.get_byte_slice(..len - 1)
        } else {
            Some(slice)
        }
    }

    /// Returns the lines from `line` to the end, each without its line break; nothing if
    /// `line` is beyond the last line. Cheaper than calling [`Text::line`] for each.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::text::{LineIdx, Text};
    ///
    /// let text = Text::from("one\ntwo\n");
    /// let lines: Vec<String> = text.lines_from(LineIdx::new(1)).map(|l| l.to_string()).collect();
    /// assert_eq!(lines, ["two", ""]);
    /// ```
    pub fn lines_from(&self, line: LineIdx) -> impl Iterator<Item = RopeSlice<'_>> {
        let start = line.get().min(self.len_lines());
        self.rope.lines_at(start).map(|slice| {
            let len = slice.len_bytes();
            if len > 0 && slice.get_byte(len - 1) == Some(b'\n') {
                slice.byte_slice(..len - 1)
            } else {
                slice
            }
        })
    }

    /// Returns the length of `line` in bytes, without its line break.
    #[must_use]
    pub fn line_len(&self, line: LineIdx) -> Option<usize> {
        self.line(line).map(|slice| slice.len_bytes())
    }

    /// Converts a position to a byte offset.
    ///
    /// # Errors
    ///
    /// Returns [`TextError::LineOutOfBounds`] or [`TextError::ColumnOutOfBounds`] if the
    /// position is outside the text.
    pub fn position_to_byte(&self, pos: Position) -> Result<ByteIdx, TextError> {
        let len = self
            .line_len(pos.line)
            .ok_or_else(|| self.line_out_of_bounds(pos.line))?;
        if pos.col.get() > len {
            return Err(TextError::ColumnOutOfBounds {
                line: pos.line.get(),
                col: pos.col.get(),
                len,
            });
        }
        let start = self.line_to_byte(pos.line)?;
        Ok(start.saturating_add(pos.col.get()))
    }

    /// Converts a byte offset to a position.
    ///
    /// # Errors
    ///
    /// Returns [`TextError::ByteOutOfBounds`] if `offset` is beyond the end of the text, and
    /// [`TextError::NotCharBoundary`] if it splits a character.
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if `offset` is beyond the end of the text (contract
    /// violation).
    #[requires(offset.get() <= self.len_bytes(), "byte offset is within the text")]
    pub fn byte_to_position(&self, offset: ByteIdx) -> Result<Position, TextError> {
        if offset.get() > self.len_bytes() {
            violation::report("Text::byte_to_position", "byte offset is within the text");
            return Err(TextError::ByteOutOfBounds {
                offset: offset.get(),
                len: self.len_bytes(),
            });
        }
        if !self.is_char_boundary(offset) {
            return Err(TextError::NotCharBoundary {
                offset: offset.get(),
            });
        }
        let line = self.byte_to_line(offset)?;
        let start = self.line_to_byte(line)?;
        Ok(Position::new(
            line,
            ByteCol::new(offset.get().saturating_sub(start.get())),
        ))
    }

    /// Returns `true` if `pos` is a position within the text on a character boundary.
    #[must_use]
    pub fn is_valid_position(&self, pos: Position) -> bool {
        self.position_to_byte(pos)
            .is_ok_and(|offset| self.is_char_boundary(offset))
    }

    /// Returns the byte at `offset`, or `None` at or past the end of the text.
    #[must_use]
    pub fn byte(&self, offset: ByteIdx) -> Option<u8> {
        self.rope.get_byte(offset.get())
    }

    /// Returns the character that starts at `offset`, or `None` if `offset` is at or past the
    /// end of the text or not on a character boundary.
    #[must_use]
    pub fn char_at(&self, offset: ByteIdx) -> Option<char> {
        if !self.is_char_boundary(offset) {
            return None;
        }
        let index = self.rope.try_byte_to_char(offset.get()).ok()?;
        self.rope.get_char(index)
    }

    /// Returns the text in `range` as a rope slice, without copying.
    ///
    /// # Errors
    ///
    /// Returns [`TextError::ReversedRange`] if the range ends before it starts,
    /// [`TextError::ByteOutOfBounds`] if it ends beyond the text, and
    /// [`TextError::NotCharBoundary`] if an end splits a character.
    pub fn slice(&self, range: Range<ByteIdx>) -> Result<RopeSlice<'_>, TextError> {
        self.check_range(&range)?;
        self.rope
            .get_byte_slice(range.start.get()..range.end.get())
            .ok_or(TextError::ByteOutOfBounds {
                offset: range.end.get(),
                len: self.len_bytes(),
            })
    }

    /// Returns a copy of the text in `range`.
    ///
    /// # Errors
    ///
    /// As [`Text::slice`].
    pub fn slice_to_string(&self, range: Range<ByteIdx>) -> Result<String, TextError> {
        self.slice(range).map(|slice| slice.to_string())
    }

    /// Returns the whole text as a rope slice.
    #[must_use]
    pub fn as_slice(&self) -> RopeSlice<'_> {
        self.rope.slice(..)
    }

    /// Replaces `range` with `replacement`.
    ///
    /// Only [`Text::apply`](crate::core::text::Text::apply) calls this, after it has checked
    /// the whole transaction; the checks here repeat that cheaply so that the rope is never
    /// indexed out of range.
    pub(super) fn replace(
        &mut self,
        range: Range<ByteIdx>,
        replacement: &str,
    ) -> Result<(), TextError> {
        self.check_range(&range)?;
        let start = self.byte_to_char(range.start)?;
        let end = self.byte_to_char(range.end)?;
        if end > start {
            self.rope.try_remove(start.get()..end.get()).map_err(|_| {
                TextError::CharOutOfBounds {
                    index: end.get(),
                    len: self.rope.len_chars(),
                }
            })?;
        }
        if !replacement.is_empty() {
            self.rope
                .try_insert(start.get(), replacement)
                .map_err(|_| TextError::CharOutOfBounds {
                    index: start.get(),
                    len: self.rope.len_chars(),
                })?;
        }
        Ok(())
    }

    fn check_range(&self, range: &Range<ByteIdx>) -> Result<(), TextError> {
        if range.end < range.start {
            return Err(TextError::ReversedRange {
                start: range.start.get(),
                end: range.end.get(),
            });
        }
        if range.end.get() > self.len_bytes() {
            return Err(TextError::ByteOutOfBounds {
                offset: range.end.get(),
                len: self.len_bytes(),
            });
        }
        for end in [range.start, range.end] {
            if !self.is_char_boundary(end) {
                return Err(TextError::NotCharBoundary { offset: end.get() });
            }
        }
        Ok(())
    }

    fn line_out_of_bounds(&self, line: LineIdx) -> TextError {
        TextError::LineOutOfBounds {
            line: line.get(),
            count: self.len_lines(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn empty_text_has_one_empty_line() {
        let text = Text::new();
        assert_eq!(text.len_lines(), 1);
        assert_eq!(text.line(LineIdx::ZERO).map(|l| l.len_bytes()), Some(0));
        assert!(text.line(LineIdx::new(1)).is_none());
    }

    #[test]
    fn lines_exclude_their_line_break() {
        let text = Text::from("ab\ncd\n\nlast");
        let lines: Vec<String> = (0..text.len_lines())
            .filter_map(|i| text.line(LineIdx::new(i)))
            .map(|l| l.to_string())
            .collect();
        assert_eq!(lines, ["ab", "cd", "", "last"]);
    }

    /// LF is the only line break in buffer text (design D32): CR, VT, FF, NEL, and the Unicode
    /// line and paragraph separators are ordinary characters.
    #[test]
    fn only_lf_breaks_lines() {
        for s in [
            "stray\rcr",
            "a\u{b}b",
            "a\u{c}b",
            "a\u{85}b",
            "a\u{2028}b",
            "a\u{2029}b",
        ] {
            let text = Text::from(s);
            assert_eq!(text.len_lines(), 1, "{s:?}");
            assert_eq!(
                text.line(LineIdx::ZERO).map(|l| l.to_string()).as_deref(),
                Some(s)
            );
        }
        let text = Text::from("a\rb");
        let end = Position::new(LineIdx::ZERO, ByteCol::new(2));
        assert_eq!(text.position_to_byte(end), Ok(ByteIdx::new(2)));
        assert_eq!(text.byte_to_position(ByteIdx::new(2)), Ok(end));
    }

    #[test]
    fn body_checks_return_errors_for_bad_offsets() {
        let text = Text::from("é");
        // Called directly on the rope check, not through the contract, which fires first in
        // debug builds.
        assert!(!text.is_char_boundary(ByteIdx::new(1)));
        assert!(!text.is_char_boundary(ByteIdx::new(9)));
        assert!(text.is_char_boundary(ByteIdx::new(2)));
        assert_eq!(
            text.position_to_byte(Position::new(LineIdx::ZERO, ByteCol::new(3))),
            Err(TextError::ColumnOutOfBounds {
                line: 0,
                col: 3,
                len: 2
            })
        );
        assert_eq!(
            text.position_to_byte(Position::new(LineIdx::new(4), ByteCol::ZERO)),
            Err(TextError::LineOutOfBounds { line: 4, count: 1 })
        );
    }

    #[test]
    fn inner_offsets_of_a_character_are_rejected() {
        let text = Text::from("aé");
        assert_eq!(
            text.byte_to_char(ByteIdx::new(2)),
            Err(TextError::NotCharBoundary { offset: 2 })
        );
        assert_eq!(
            text.byte_to_position(ByteIdx::new(2)),
            Err(TextError::NotCharBoundary { offset: 2 })
        );
        assert_eq!(
            text.byte_to_position(ByteIdx::new(3)),
            Ok(Position::new(LineIdx::ZERO, ByteCol::new(3)))
        );
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "char index is within the text")]
    fn out_of_range_char_indices_violate_the_contract() {
        let _ = Text::from("abc").char_to_byte(CharIdx::new(4));
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "byte offset is within the text")]
    fn out_of_range_offsets_have_no_line() {
        let _ = Text::from("abc").byte_to_line(ByteIdx::new(4));
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "byte offset is within the text")]
    fn out_of_range_offsets_have_no_position() {
        let _ = Text::from("abc").byte_to_position(ByteIdx::new(4));
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "byte offset is within the text")]
    fn out_of_range_byte_offsets_violate_the_contract() {
        let _ = Text::from("abc").byte_to_char(ByteIdx::new(4));
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "line is within the text")]
    fn out_of_range_lines_violate_the_contract() {
        let _ = Text::from("abc").line_to_byte(LineIdx::new(1));
    }

    #[test]
    fn debug_output_hides_contents() {
        let text = Text::from("secret password");
        assert!(!format!("{text:?}").contains("secret"));
    }

    proptest! {
        #[test]
        fn byte_char_conversions_round_trip(s in "(\\PC|\r|\n|\t|\u{301}|\u{200d}|界|👍🏽){0,64}") {
            let text = Text::from(s.as_str());
            for (offset, _) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
                let byte = ByteIdx::new(offset);
                prop_assert!(text.is_char_boundary(byte));
                let ch = text.byte_to_char(byte)?;
                prop_assert_eq!(text.char_to_byte(ch)?, byte);
                let pos = text.byte_to_position(byte)?;
                prop_assert_eq!(text.position_to_byte(pos)?, byte);
            }
        }

        #[test]
        fn line_starts_follow_line_breaks(
            s in "[a-c\n\r\u{b}\u{c}\u{85}\u{2028}\u{2029}]{0,40}"
        ) {
            let text = Text::from(s.as_str());
            prop_assert_eq!(text.len_lines(), s.matches('\n').count() + 1);
            let mut expected = 0;
            for (i, line) in s.split('\n').enumerate() {
                prop_assert_eq!(text.line_to_byte(LineIdx::new(i))?, ByteIdx::new(expected));
                prop_assert_eq!(text.line_len(LineIdx::new(i)), Some(line.len()));
                expected += line.len() + 1;
            }
        }
    }
}
