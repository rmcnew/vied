//! `guru`: a terminal text editor with Vim key bindings, written in async Rust.
//!
//! # Layers (design §4.2)
//!
//! | Module | Layer | Contents |
//! |--------|-------|----------|
//! | [`core`] | core | Pure, synchronous editor logic: text, editing engine, ex commands, options |
//! | [`ui`] | ui | Terminal lifecycle, input decoding, rendering |
//! | [`env`](mod@env), [`files`], [`config`], [`clipboard`], [`persist`], [`picker`], [`lsp`], [`git`], [`acp`] | services | Environments (the local machine, SSH hosts, containers), file loading, configuration, the system clipboard, persistence (crash recovery, the state file, and undo files), the fuzzy finder's matching, language servers, the `git` program, AI agents |
//! | [`app`] | app | Startup, the event loop, effect dispatch, the environment registry and remote service, the askpass helper, shutdown |
//!
//! The core performs no I/O and never waits; the UI never talks to services; services never
//! touch the UI. `tests/layering.rs` enforces these rules.
//!
//! # Dependencies
//!
//! | Crate | Purpose |
//! |-------|---------|
//! | `agent-client-protocol-schema` | The types of the Agent Client Protocol, which guru's own JSON-RPC transport carries to AI agents (design §16.1, D14) |
//! | `arboard` | The system clipboard (`"+` and `"*`) |
//! | `blake3` | Content hashes in file fingerprints (design D37), names and checksums of recovery data, the names of undo files and the file hash each is checked against (design §5.4, D17), and the hash of an approved project configuration (design D29) |
//! | `bytes` | Chunks of file data in environment streams |
//! | `clap` | Command-line arguments |
//! | `contracts` | Design by Contract at module boundaries (checked in debug and test builds) |
//! | `crossterm` | Terminal input as an async stream (same version as ratatui's) |
//! | `encoding_rs` | UTF-16 and other encodings of files (design §5.6) |
//! | `fancy-regex` | Perl-compatible patterns for search, `:s`, `:g`, and `:sort` (design §7.4), and the error formats that read the output of `:grep` and `:make` (design §15) |
//! | `futures` | Boxed futures and streams for the `Environment` trait |
//! | `imara-diff` | Line and character diffs for diff mode and Git's change signs (design §13, D22): the histogram and Myers algorithms |
//! | `ignore` | `.gitignore` rules in the file tree, the picker's walk of local files (design §14), and the directories and glob patterns of language servers' file watches |
//! | `lsp-types` | The types of the Language Server Protocol, which guru's own JSON-RPC transport carries (design §11.2, D19) |
//! | `notify` | Watching open local files for changes made by other programs, the files language servers register to be told about, and the index and `HEAD` of Git repositories |
//! | `nucleo` | Fuzzy matching for the picker, on a small thread pool of its own (design D21) |
//! | `openssh`, `openssh-sftp-client` | SSH environments (design §10.3, D12): commands over the system `ssh`'s multiplexed connection, and files over SFTP in the same connection |
//! | `ratatui` | Terminal UI |
//! | `ropey` | The rope that stores buffer text |
//! | `rustix` | `access(2)`, to tell whether the user may write a file (Vim's `readonly`); `open(2)` without following links, for recovery data, the state file, and in-place writes; `openat(2)` one path component at a time without following links, for the files of a container's bind mounts (design G22); `geteuid(2)`, to check that recovery data and the state file belong to the user, that the askpass helper's peer is the user, and who owns a mounted file, and the host name, for recovery data; `kill(2)`, to suspend with `CTRL-Z` and to stop a shell command with the processes it started |
//! | `serde`, `toml` | Configuration files |
//! | `serde_json` | Recovery snapshots' headers and journal records (design §5.7); the state file, `state.json`, that keeps command-line history, recent files, registers, marks, the jump and change lists, last positions, and trust decisions between sessions (design §18); undo files (design §5.4); the container engine's `inspect` and `ps` output, the Dev Containers CLI's result, and the askpass helper's requests |
//! | `shlex` | Quoting file names for the shell in `:!`, `:grep`, and `:make` commands (design §7.6), and splitting the arguments of `:grep` where it falls back to `grep` |
//! | `slotmap` | Generational ids for buffers |
//! | `thiserror` | Error types |
//! | `tokio`, `tokio-util` | Async runtime, channels, timers, cancellation |
//! | `tracing`, `tracing-subscriber`, `tracing-appender` | Logging to a file on a background thread |
//! | `tree-sitter`, `tree-sitter-*` | Incremental parsing and highlight queries (design §9.2); each grammar crate is built in behind its `lang-*` feature |
//! | `unicode-segmentation`, `unicode-width` | Grapheme clusters and display widths |
//! | `zeroize` | Clears passwords and passphrases typed for `ssh` from memory once sent (design G23) |

pub mod acp;
pub mod app;
pub mod clipboard;
pub mod config;
pub mod core;
pub mod env;
mod error;
pub mod files;
pub mod git;
pub mod lsp;
pub mod persist;
pub mod picker;
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub mod testing;
pub mod ui;

pub use error::Error;
