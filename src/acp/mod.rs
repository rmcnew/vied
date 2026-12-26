//! The ACP service (design §16, plan M8.1): runs AI agents in the project's environment and
//! carries the Agent Client Protocol between them and the core.
//!
//! guru has its own transport (design D14): [`transport`] reads one JSON-RPC message per line
//! with a limit on its length (design G28), so that no agent can make guru allocate or keep
//! more than the limit. The protocol's types come from `agent-client-protocol-schema` and stay
//! in this module: the core sees its own types, `core::agent::protocol`.

mod convert;
mod place;
mod service;
pub mod transport;

pub use place::normalize;
pub use service::{AcpService, COMMAND_QUEUE};

#[cfg(test)]
mod tests;
