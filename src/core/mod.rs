//! The pure, synchronous editor core (design §4.2).
//!
//! The core holds the text, the editing engine, ex commands, and the layout model. It performs
//! no I/O, never waits, and reads time only through [`clock::Clock`], so it is deterministic
//! and testable without a terminal. `tests/layering.rs` enforces these rules.

pub mod agent;
pub mod buffer;
pub mod clock;
pub mod diff;
pub mod edit;
pub mod editor;
pub mod event;
pub mod ex;
pub mod git;
pub mod help;
pub mod keymap;
pub mod layout;
pub mod location;
pub mod lsp;
pub mod marks;
pub mod options;
pub mod picker;
pub mod presentation;
pub mod quickfix;
pub mod registers;
pub mod remote;
pub mod search;
pub mod state;
pub mod syntax;
pub mod text;
pub mod theme;
pub mod tree;
pub mod trust;
pub mod undo;
pub mod violation;
