//! Positions in LSP messages (design §11.3): a line and a column counted in the encoding the
//! server chose, UTF-8 (bytes, as guru counts) or UTF-16 (code units, the protocol's default).
//!
//! guru advertises both and prefers UTF-8, where a column is a byte column. In UTF-16, a
//! column is converted through its line's text, at a cost proportional to the line's length.
//! A column from a server inside a character, or past the end of its line, is moved to the
//! start of the character or the end of the line, as the protocol says for the latter; a line
//! past the end of the text is an error in strict conversions (edits) and the end of the text
//! otherwise.

use contracts::*;
use lsp_types::Position as LspPosition;

use crate::core::text::{ByteCol, LineIdx, Position, Text};

/// How a server counts columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PositionEncoding {
    /// Bytes of UTF-8, as guru's byte columns.
    Utf8,
    /// UTF-16 code units, the protocol's default.
    #[default]
    Utf16,
}

impl PositionEncoding {
    /// The encoding a server chose in its `positionEncoding` capability; anything but
    /// `utf-8` (guru advertises only UTF-8 and UTF-16) is UTF-16.
    #[must_use]
    pub fn from_kind(kind: Option<&lsp_types::PositionEncodingKind>) -> Self {
        match kind {
            Some(kind) if kind.as_str() == "utf-8" => PositionEncoding::Utf8,
            _ => PositionEncoding::Utf16,
        }
    }

    /// The name of the encoding, as `:Lsp info` shows it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            PositionEncoding::Utf8 => "utf-8",
            PositionEncoding::Utf16 => "utf-16",
        }
    }
}

/// A column counted in UTF-16 code units.
///
/// # Examples
///
/// ```
/// use guru::core::lsp::position::Utf16Col;
///
/// // "é" is one UTF-16 unit and two bytes; "😀" is two units and four bytes.
/// assert_eq!(Utf16Col::of("é😀x", 6), Some(Utf16Col::new(3)));
/// assert_eq!(Utf16Col::new(3).to_byte_col("é😀x"), 6);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Utf16Col(u32);

impl Utf16Col {
    /// A column of `units` code units.
    #[must_use]
    pub fn new(units: u32) -> Self {
        Self(units)
    }

    /// The number of code units.
    #[must_use]
    pub fn get(self) -> u32 {
        self.0
    }

    /// The column of byte column `byte` in `line`, or `None` if `byte` is not a character
    /// boundary of `line` or lies past its end.
    #[must_use]
    pub fn of(line: &str, byte: usize) -> Option<Self> {
        let before = line.get(..byte)?;
        let units: usize = before.chars().map(char::len_utf16).sum();
        Some(Self(u32::try_from(units).unwrap_or(u32::MAX)))
    }

    /// The byte column of this column in `line`: inside a character (between the two units
    /// of a surrogate pair), the start of that character; past the end, the end of the line.
    #[must_use]
    pub fn to_byte_col(self, line: &str) -> usize {
        let mut units = 0u32;
        for (byte, c) in line.char_indices() {
            let width = u32::try_from(c.len_utf16()).unwrap_or(2);
            if units + width > self.0 {
                return byte;
            }
            units += width;
        }
        line.len()
    }
}

/// Why a position from a server does not fit the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PositionError {
    /// The line is past the end of the text.
    #[error("line {line} is past the end of the text ({lines} lines)")]
    LineOutOfRange {
        /// The line, counted from 0.
        line: u32,
        /// The number of lines.
        lines: usize,
    },
}

/// The text of `line` as a string; long lines are copied, which only conversions of UTF-16
/// columns need.
fn line_string(text: &Text, line: LineIdx) -> String {
    text.line(line).map(|l| l.to_string()).unwrap_or_default()
}

/// Converts a position in `text` to the server's encoding.
///
/// # Panics
///
/// Panics in debug and test builds if `pos` is not a position of `text` (contract violation).
///
/// # Examples
///
/// ```
/// use guru::core::lsp::position::{PositionEncoding, to_lsp};
/// use guru::core::text::{ByteCol, LineIdx, Position, Text};
///
/// let text = Text::from("a\nµx\n");
/// let pos = Position::new(LineIdx::new(1), ByteCol::new(2));
/// assert_eq!(to_lsp(&text, pos, PositionEncoding::Utf8).character, 2);
/// assert_eq!(to_lsp(&text, pos, PositionEncoding::Utf16).character, 1);
/// ```
#[requires(text.is_valid_position(pos), "the position lies in the text")]
#[must_use]
pub fn to_lsp(text: &Text, pos: Position, encoding: PositionEncoding) -> LspPosition {
    // Release builds do not check the contract: an invalid position is clamped to the text.
    let pos = if text.is_valid_position(pos) {
        pos
    } else {
        crate::core::violation::report("to_lsp", "the position lies in the text");
        let line = pos.line.min(text.last_line());
        let len = text.line_len(line).unwrap_or(0);
        Position::new(line, ByteCol::new(pos.col.get().min(len)))
    };
    let line = u32::try_from(pos.line.get()).unwrap_or(u32::MAX);
    let col = pos.col.get();
    let character = match encoding {
        PositionEncoding::Utf8 => u32::try_from(col).unwrap_or(u32::MAX),
        PositionEncoding::Utf16 => {
            let text = line_string(text, pos.line);
            // An invalid position (release builds) counts as the end of its line.
            let col = col.min(text.len());
            let col = (0..=col)
                .rev()
                .find(|&c| text.is_char_boundary(c))
                .unwrap_or(0);
            Utf16Col::of(&text, col).map_or(0, Utf16Col::get)
        }
    };
    LspPosition { line, character }
}

/// Converts a position from a server to a position of `text`. A line past the end is an
/// error; a column past the end of its line is the end of the line, and one inside a
/// character the start of the character.
///
/// # Errors
///
/// Returns [`PositionError::LineOutOfRange`] if the line is past the end of the text. The
/// line just past the last one, at column 0, is the end of the text, as servers write the
/// end of a document that ends with a line break.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use lsp_types::Position as LspPosition;
/// use guru::core::lsp::position::{PositionEncoding, from_lsp};
/// use guru::core::text::{ByteCol, LineIdx, Text};
///
/// let text = Text::from("µx");
/// let pos = from_lsp(&text, LspPosition::new(0, 1), PositionEncoding::Utf16)?;
/// assert_eq!(pos.col, ByteCol::new(2));
/// assert!(from_lsp(&text, LspPosition::new(5, 0), PositionEncoding::Utf8).is_err());
/// # Ok(())
/// # }
/// ```
pub fn from_lsp(
    text: &Text,
    pos: LspPosition,
    encoding: PositionEncoding,
) -> Result<Position, PositionError> {
    let lines = text.len_lines();
    let line = usize::try_from(pos.line).unwrap_or(usize::MAX);
    if line >= lines {
        let last = text.last_line();
        let end = Position::new(last, ByteCol::new(text.line_len(last).unwrap_or(0)));
        // `{line: lines, character: 0}` is how servers write "the end of the document".
        if line == lines && pos.character == 0 {
            return Ok(end);
        }
        return Err(PositionError::LineOutOfRange {
            line: pos.line,
            lines,
        });
    }
    let line_idx = LineIdx::new(line);
    let col = match encoding {
        PositionEncoding::Utf8 => {
            let len = text.line_len(line_idx).unwrap_or(0);
            let col = usize::try_from(pos.character)
                .unwrap_or(usize::MAX)
                .min(len);
            let start = text.line_to_byte(line_idx).map_or(0, |b| b.get());
            (0..=col)
                .rev()
                .find(|&c| text.is_char_boundary(crate::core::text::ByteIdx::new(start + c)))
                .unwrap_or(0)
        }
        PositionEncoding::Utf16 => {
            Utf16Col::new(pos.character).to_byte_col(&line_string(text, line_idx))
        }
    };
    Ok(Position::new(line_idx, ByteCol::new(col)))
}

/// Converts a position from a server as [`from_lsp`] does, but a line past the end is the end
/// of the text; for positions that only show where something is, such as diagnostics.
#[must_use]
pub fn from_lsp_clamped(text: &Text, pos: LspPosition, encoding: PositionEncoding) -> Position {
    from_lsp(text, pos, encoding).unwrap_or_else(|_| {
        let last = text.last_line();
        Position::new(last, ByteCol::new(text.line_len(last).unwrap_or(0)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn pos(line: usize, col: usize) -> Position {
        Position::new(LineIdx::new(line), ByteCol::new(col))
    }

    #[test]
    fn utf8_columns_are_byte_columns() {
        let text = Text::from("aé😀b\nx");
        for col in [0, 1, 3, 7, 8] {
            let lsp = to_lsp(&text, pos(0, col), PositionEncoding::Utf8);
            assert_eq!(lsp.character as usize, col);
            assert_eq!(
                from_lsp(&text, lsp, PositionEncoding::Utf8).expect("in range"),
                pos(0, col)
            );
        }
    }

    #[test]
    fn utf16_columns_count_surrogate_pairs_as_two() {
        let text = Text::from("aé😀b");
        let expected = [(0, 0), (1, 1), (3, 2), (7, 4), (8, 5)];
        for (byte, units) in expected {
            assert_eq!(
                to_lsp(&text, pos(0, byte), PositionEncoding::Utf16).character,
                units
            );
            assert_eq!(
                from_lsp(&text, LspPosition::new(0, units), PositionEncoding::Utf16)
                    .expect("in range"),
                pos(0, byte)
            );
        }
        // Between the two units of the emoji: the emoji's start.
        assert_eq!(
            from_lsp(&text, LspPosition::new(0, 3), PositionEncoding::Utf16).expect("in range"),
            pos(0, 3)
        );
    }

    #[test]
    fn columns_past_the_end_of_a_line_are_its_end() {
        let text = Text::from("ab\ncd");
        for encoding in [PositionEncoding::Utf8, PositionEncoding::Utf16] {
            assert_eq!(
                from_lsp(&text, LspPosition::new(0, 99), encoding).expect("in range"),
                pos(0, 2)
            );
        }
        // Inside a UTF-8 character: its start.
        let text = Text::from("é");
        assert_eq!(
            from_lsp(&text, LspPosition::new(0, 1), PositionEncoding::Utf8).expect("in range"),
            pos(0, 0)
        );
    }

    #[test]
    fn lines_past_the_end_are_errors_except_the_end_of_the_document() {
        let text = Text::from("ab\ncd\n");
        // Three lines: "ab", "cd", and the empty one after the last line break.
        assert_eq!(
            from_lsp(&text, LspPosition::new(3, 0), PositionEncoding::Utf8),
            Ok(pos(2, 0))
        );
        assert_eq!(
            from_lsp(&text, LspPosition::new(3, 1), PositionEncoding::Utf8),
            Err(PositionError::LineOutOfRange { line: 3, lines: 3 })
        );
        assert_eq!(
            from_lsp_clamped(&text, LspPosition::new(9, 9), PositionEncoding::Utf16),
            pos(2, 0)
        );
    }

    #[test]
    fn the_encoding_follows_the_servers_choice() {
        use lsp_types::PositionEncodingKind;
        assert_eq!(
            PositionEncoding::from_kind(Some(&PositionEncodingKind::UTF8)),
            PositionEncoding::Utf8
        );
        assert_eq!(
            PositionEncoding::from_kind(Some(&PositionEncodingKind::UTF32)),
            PositionEncoding::Utf16
        );
        assert_eq!(PositionEncoding::from_kind(None), PositionEncoding::Utf16);
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "the position lies in the text")]
    fn to_lsp_rejects_a_position_outside_the_text() {
        let _ = to_lsp(&Text::from("a"), pos(3, 0), PositionEncoding::Utf8);
    }

    proptest! {
        #[test]
        fn every_character_boundary_converts_back(line in "[aé😀\\t ]{0,12}") {
            let text = Text::from(line.as_str());
            for (byte, _) in line.char_indices().chain([(line.len(), ' ')]) {
                for encoding in [PositionEncoding::Utf8, PositionEncoding::Utf16] {
                    let lsp = to_lsp(&text, pos(0, byte), encoding);
                    prop_assert_eq!(from_lsp(&text, lsp, encoding), Ok(pos(0, byte)));
                }
            }
        }
    }
}
