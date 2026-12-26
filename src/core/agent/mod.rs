//! The pure side of the AI agent pane (design §16, plan M8): the agents' configuration, the
//! messages between the core and the ACP service, and the transcript.
//!
//! guru is a client of the Agent Client Protocol: an agent is a program that runs in the
//! project's environment (design D24) and talks to guru over its standard input and output.
//! The ACP service (`crate::acp`) speaks the protocol; the core decides what the user sees
//! and what the agent may do.

pub mod config;
pub mod protocol;
pub mod transcript;
