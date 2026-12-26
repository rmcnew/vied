//! The LSP service (design §11, plan M5.2): runs language servers through the environment and
//! carries the JSON-RPC messages between them and the core.
//!
//! guru has its own transport (design D19): [`jsonrpc`] frames messages with a limit on every
//! header and body (design G28), so that no server can make guru allocate or keep more than
//! the limit.

pub(crate) mod confine;
pub mod jsonrpc;
mod roots;
mod service;
mod watch;

pub use roots::path_dirs;
pub use service::{COMMAND_QUEUE, LspService};
