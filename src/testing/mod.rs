//! Test fakes and shared test suites (AGENTS §13).
//!
//! This module is compiled for the crate's own tests and with the `test-util` feature, for
//! integration tests. It is not part of guru's API. Because `--all-features` builds it as
//! library code, it follows the production rules: no `unwrap` or `expect`, and only the
//! library's own dependencies.

pub mod conformance;
mod fake_agent;
mod fake_lsp;
mod memory_env;

pub use fake_agent::{FAKE_SESSION, FakeAgent, TurnStep};
pub use fake_lsp::{FakeReply, FakeServer};
pub use memory_env::{MemoryEnv, ProcessHandler, ProcessIo, ScriptedProcess, WriteStep};
