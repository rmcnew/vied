//! `vied`: a terminal text editor with Vim key bindings, written in async Rust.
//!
//! # Layers (design §4.2)
//!
//! | Module | Layer | Contents |
//! |--------|-------|----------|
//! | [`core`] | core | Pure, synchronous editor logic: text, editing engine, ex commands, options |
//! | [`ui`] | ui | Terminal lifecycle, input decoding, rendering |
//! | [`env`](mod@env), [`files`], [`config`], [`clipboard`], [`persist`] | services | Environments, file loading, configuration, the system clipboard, crash recovery |
//! | [`app`] | app | Startup, the event loop, effect dispatch, shutdown |
//!
//! The core performs no I/O and never waits; the UI never talks to services; services never
//! touch the UI. `tests/layering.rs` enforces these rules.
//!
//! # Dependencies
//!
//! | Crate | Purpose |
//! |-------|---------|
//! | `arboard` | The system clipboard (`"+` and `"*`) |
//! | `blake3` | Content hashes in file fingerprints (design D37), names and checksums of recovery data |
//! | `bytes` | Chunks of file data in environment streams |
//! | `clap` | Command-line arguments |
//! | `contracts` | Design by Contract at module boundaries (checked in debug and test builds) |
//! | `crossterm` | Terminal input as an async stream (same version as ratatui's) |
//! | `encoding_rs` | UTF-16 and other encodings of files (design §5.6) |
//! | `fancy-regex` | Perl-compatible patterns for search, `:s`, `:g`, and `:sort` (design §7.4) |
//! | `futures` | Boxed futures and streams for the `Environment` trait |
//! | `notify` | Watching open local files for changes made by other programs |
//! | `ratatui` | Terminal UI |
//! | `ropey` | The rope that stores buffer text |
//! | `rustix` | `access(2)`, to tell whether the user may write a file (Vim's `readonly`); `open(2)` without following links, for recovery data, the state file, and in-place writes; `geteuid(2)`, to check that recovery data and the state file belong to the user, and the host name, for recovery data; `kill(2)`, to suspend with `CTRL-Z` and to stop a shell command with the processes it started |
//! | `serde`, `toml` | Configuration files |
//! | `serde_json` | Recovery snapshots' headers and journal records (design §5.7); the state file, `state.json`, that keeps command-line history between sessions |
//! | `shlex` | Quoting file names for the shell in `:!` commands (design §7.6) |
//! | `slotmap` | Generational ids for buffers |
//! | `thiserror` | Error types |
//! | `tokio`, `tokio-util` | Async runtime, channels, timers, cancellation |
//! | `tracing`, `tracing-subscriber`, `tracing-appender` | Logging to a file on a background thread |
//! | `unicode-segmentation`, `unicode-width` | Grapheme clusters and display widths |

pub mod app;
pub mod clipboard;
pub mod config;
pub mod core;
pub mod env;
mod error;
pub mod files;
pub mod persist;
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub mod testing;
pub mod ui;

pub use error::Error;
