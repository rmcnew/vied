//! Text storage, coordinates, edits, and display rules (design §5.1–§5.3).

mod change;
mod coords;
mod display;
mod grapheme;
mod layout;
mod rope;

pub use change::{
    Bias, ChangeError, ChangeRecord, ChangeSet, Edit, ExternalEdit, Transaction, TransactionFault,
};
pub use coords::{ByteCol, ByteIdx, CharIdx, DisplayCol, LineIdx, Position};
pub use display::{
    CellContent, DisplayCell, is_unprintable, layout_grapheme, make_visible, tab_width,
    visible_form, visible_width,
};
pub use grapheme::{
    Graphemes, is_grapheme_boundary, next_grapheme_boundary, prev_grapheme_boundary,
};
pub use layout::{
    CellHit, LineCells, byte_col_at, cell_at, cell_hit, display_col_of, first_non_blank,
    line_width, wrapped_rows,
};
pub use rope::{Text, TextError};
