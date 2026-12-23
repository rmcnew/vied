//! The pure side of the Language Server Protocol client (design §11, plan M5): positions,
//! document synchronization, diagnostics, the configuration of servers, and what the core and
//! the LSP service (`crate::lsp`) say to each other.
//!
//! The core decides what each server is told; the service runs the servers and carries the
//! messages. Nothing here performs I/O.

pub mod config;
pub mod diagnostics;
pub mod position;
pub mod protocol;
pub mod sync;
pub mod uri;
