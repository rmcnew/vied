//! Coordinate newtypes (design §5.2).
//!
//! Mixing coordinate systems is a classic source of editor bugs, so each has its own type:
//! byte offsets into the buffer, character indices (used only at `ropey`'s API boundary), line
//! indices, byte columns within a line, and display columns on screen.

use std::fmt;

macro_rules! index_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(
            Debug,
            Clone,
            Copy,
            PartialEq,
            Eq,
            PartialOrd,
            Ord,
            Hash,
            Default,
            serde::Serialize,
            serde::Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(usize);

        impl $name {
            /// The zero value.
            pub const ZERO: Self = Self(0);

            /// Wraps a raw index.
            #[must_use]
            pub const fn new(value: usize) -> Self {
                Self(value)
            }

            /// Returns the raw index.
            #[must_use]
            pub const fn get(self) -> usize {
                self.0
            }

            /// Adds `n`, returning `None` on overflow.
            #[must_use]
            pub const fn checked_add(self, n: usize) -> Option<Self> {
                match self.0.checked_add(n) {
                    Some(v) => Some(Self(v)),
                    None => None,
                }
            }

            /// Subtracts `n`, returning `None` if the result would be negative.
            #[must_use]
            pub const fn checked_sub(self, n: usize) -> Option<Self> {
                match self.0.checked_sub(n) {
                    Some(v) => Some(Self(v)),
                    None => None,
                }
            }

            /// Adds `n`, saturating at `usize::MAX`.
            #[must_use]
            pub const fn saturating_add(self, n: usize) -> Self {
                Self(self.0.saturating_add(n))
            }

            /// Subtracts `n`, saturating at zero.
            #[must_use]
            pub const fn saturating_sub(self, n: usize) -> Self {
                Self(self.0.saturating_sub(n))
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

index_type!(
    /// A byte offset into the whole buffer: the canonical way to store positions.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::text::ByteIdx;
    ///
    /// let idx = ByteIdx::new(4);
    /// assert_eq!(idx.checked_add(2), Some(ByteIdx::new(6)));
    /// assert_eq!(idx.checked_sub(5), None);
    /// ```
    ByteIdx
);

index_type!(
    /// A Unicode scalar index; used only at the boundary with `ropey`'s char-based API.
    CharIdx
);

index_type!(
    /// A zero-based line index. The UI and ex commands show one-based numbers.
    LineIdx
);

index_type!(
    /// A byte offset within one line.
    ByteCol
);

index_type!(
    /// A screen column within one line, after tab expansion and character widths.
    DisplayCol
);

/// A position in a buffer: a line and a byte column within it.
///
/// # Examples
///
/// ```
/// use guru::core::text::{ByteCol, LineIdx, Position};
///
/// let pos = Position::new(LineIdx::new(2), ByteCol::new(5));
/// assert_eq!(pos.line.get(), 2);
/// assert_eq!(pos.to_string(), "3:6");
/// ```
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct Position {
    /// The line.
    pub line: LineIdx,
    /// The byte column within the line.
    pub col: ByteCol,
}

impl Position {
    /// Creates a position.
    #[must_use]
    pub const fn new(line: LineIdx, col: ByteCol) -> Self {
        Self { line, col }
    }
}

impl fmt::Display for Position {
    /// Shows the position one-based, as `line:column`. The largest index saturates.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}",
            self.line.0.saturating_add(1),
            self.col.0.saturating_add(1)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displaying_the_largest_position_does_not_overflow() {
        let pos = Position::new(LineIdx::new(usize::MAX), ByteCol::new(usize::MAX));
        assert_eq!(pos.to_string(), format!("{}:{}", usize::MAX, usize::MAX));
        assert_eq!(
            Position::new(LineIdx::ZERO, ByteCol::ZERO).to_string(),
            "1:1"
        );
    }

    #[test]
    fn arithmetic_is_checked_and_saturating() {
        assert_eq!(LineIdx::new(usize::MAX).checked_add(1), None);
        assert_eq!(
            LineIdx::new(usize::MAX).saturating_add(1),
            LineIdx::new(usize::MAX)
        );
        assert_eq!(DisplayCol::new(0).saturating_sub(3), DisplayCol::ZERO);
        assert_eq!(ByteCol::new(3).checked_sub(3), Some(ByteCol::ZERO));
    }

    #[test]
    fn positions_order_by_line_then_column() {
        let a = Position::new(LineIdx::new(1), ByteCol::new(9));
        let b = Position::new(LineIdx::new(2), ByteCol::new(0));
        assert!(a < b);
    }
}
