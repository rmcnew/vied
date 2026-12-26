# Agent Guide for guru

This document is the entry point for AI coding agents and automated tools working in the `guru`
repository. It describes the project, the mandatory rules every change must follow, the
conventions that keep the codebase consistent, and the verification steps required before a
task is reported as complete.

**How to use this guide**

1. Read this file in full at the start of every task.
2. Read [`rust-instructions.md`](rust-instructions.md) before writing, modifying, or reviewing
   any Rust code. It is mandatory (see [Section 1](#1-mandatory-rules)).
3. When the two documents overlap, the more specific rule wins: project-specific rules in this
   file refine the general Rust conventions in `rust-instructions.md`.
4. Direct instructions from the user take precedence over both documents. If a user request
   conflicts with a rule here, point out the conflict before proceeding.

---

## Table of Contents

1. [Mandatory Rules](#1-mandatory-rules)
2. [Project Overview](#2-project-overview)
3. [Repository Layout](#3-repository-layout)
4. [Development Environment](#4-development-environment)
5. [Agent Workflow](#5-agent-workflow)
6. [Rust Coding Standards](#6-rust-coding-standards)
7. [Design by Contract](#7-design-by-contract)
8. [Architecture Principles](#8-architecture-principles)
9. [Async and Concurrency](#9-async-and-concurrency)
10. [Vim Compatibility](#10-vim-compatibility)
11. [Security](#11-security)
12. [Dependencies and Licensing](#12-dependencies-and-licensing)
13. [Testing](#13-testing)
14. [Documentation](#14-documentation)
15. [Verification Commands](#15-verification-commands)
16. [Git, Commits, and Pull Requests](#16-git-commits-and-pull-requests)
17. [Pre-Submission Checklist](#17-pre-submission-checklist)
18. [Maintaining This Guide](#18-maintaining-this-guide)

---

## 1. Mandatory Rules

> [!IMPORTANT]
> **All Rust code written, modified, refactored, or reviewed in this repository MUST comply
> with [`rust-instructions.md`](rust-instructions.md) and with this guide.**

These rules apply to every change. Each one is explained in more detail later in this guide.

| # | Rule | Details |
|---|------|---------|
| 1 | **Zero warnings.** Code compiles cleanly; clippy runs with `-D warnings`. | [§6](#6-rust-coding-standards), [§15](#15-verification-commands) |
| 2 | **No `.unwrap()` / `.expect()` in production code.** Propagate errors with `?`, `match`, `if let`, or combinators (enforced by clippy). | [§6.1](#61-error-handling), [§15](#15-verification-commands) |
| 3 | **No panics in library code.** Return `Result<T, E>`. Contract violations panic only in debug and test builds; the `contracts` dependency enables `override_debug`, so every release build compiles contracts out and never panics on a violation. | [§6.1](#61-error-handling), [§7](#7-design-by-contract) |
| 4 | **Custom errors use `thiserror`.** | [§6.1](#61-error-handling) |
| 5 | **Borrow before cloning; keep iterators lazy; minimize allocations.** | [§6.2](#62-ownership-borrowing-and-performance) |
| 6 | **No `unsafe`** unless absolutely necessary, and then only with a `// SAFETY:` comment and explicit user approval. | [§6.3](#63-unsafe-code) |
| 7 | **All public items have `///` rustdoc** with examples that use `?`, not `unwrap()`. | [§14](#14-documentation) |
| 8 | **All public types implement `Debug`**, plus `Clone`, `PartialEq`, `Default`, `Display` where applicable. | [§6.4](#64-types-and-traits) |
| 9 | **Module boundaries are guarded by contracts** using the `contracts` crate. | [§7](#7-design-by-contract) |
| 10 | **The UI never blocks on I/O.** | [§9](#9-async-and-concurrency) |
| 11 | **Every verification command passes** before a task is reported complete. | [§15](#15-verification-commands) |
| 12 | **Ask before** adding dependencies, introducing `unsafe`, changing public APIs across module boundaries, or making architectural decisions. | [§5.2](#52-when-to-ask-the-user) |

---

## 2. Project Overview

### 2.1 Purpose

`guru` is a modern terminal text editor with `vim` key bindings and grammar, written in async
Rust. It provides a lean and efficient, mostly `vim`-compatible editing experience, adds
features `vim` lacks, and changes behavior where the maintainers consider `vim`'s design a
shortcoming.

### 2.2 Vim compatibility goals

- Most Vim keybindings
- Vim editing grammar (operators, motions, text objects, counts)
- Vim-style macros and registers
- Ex commands (`:` commands) like Vim, with Perl regular expression syntax in place of Vim's
  regex dialect (see [§10.1](#101-regular-expressions))
- Vimdiff mode
- View (read-only) mode
- Vim-style tabs to edit multiple files or buffers simultaneously
- Syntax highlighting for various file types

### 2.3 New features beyond Vim

- Full-featured file browser / file selector pane
- Integrated hex editing mode similar to using Vim with `xxd`
- Git integration showing the current status of files
- Language Server Protocol (LSP) support
- Development Container (devcontainer) support
- Remote editing over SSH, similar to Emacs TRAMP mode
- An AI agent chat pane supporting multiple providers:
  - Google Antigravity's Gemini models
  - Anthropic's Claude and later models

### 2.4 Project status

Milestones M0 (foundations), M1 (core editing), M2 (ex
commands and layout), M3 (presentation and navigation), M4 (quickfix and jobs), M5 (language
server protocol), M6 (Git and diff mode), M7 (remote environments), M8 (AI agent pane), and M9
(persistence and 1.0) of the [implementation plan](plans/implementation_plan_2026-12-16.md) are
done, and the crate's version is 1.0.0: the library and a
thin binary; the environment abstraction, file loading, and configuration; the terminal UI and
the event loop; an editor with Vim's modes, operator/motion grammar, registers (with the system
clipboard), macros, marks, an undo tree, safe saves in any supported encoding, external-change
detection, and crash recovery; ex commands with ranges, Perl-syntax search and substitute,
`:set`, key mappings, windows, tab pages, the buffer list, shell commands and filters, `:help`,
and command-line history kept between sessions; and tree-sitter syntax highlighting for twenty
languages, themes, the status line and gutter, the mouse, the file tree, and the fuzzy finder
(the picker); and quickfix and location lists, filled by `:grep` and `:make`, which run as
background jobs and read their output with regex error formats; and a Language Server Protocol
client over guru's own JSON-RPC transport, with project trust and project configuration; and
Vim's diff mode, and Git integration through the `git` program (the status, change signs,
hunks, blame, and conflicts) in trusted projects; and remote environments: SSH hosts through
the system `ssh` (with an askpass helper for interactive authentication) and containers through
the Podman or Docker CLI, with `ssh://` and `container://` names, `:Remote`, and `:Container`;
and an AI agent pane, an Agent Client Protocol client whose agents run in the project's
environment, with permissions, confined paths, commands, and reviewable, rejectable edits
(`:Agent`); and persistent undo (undo files checked against the file's hash) and the
registers, marks, jump and change lists, and last positions kept in the state file, with a
security review of the whole design
([`designs/security_review_2026-12-25.md`](designs/security_review_2026-12-25.md)). Of the
features above beyond Vim's core, the file browser, the fuzzy finder, LSP
support, Git integration, devcontainer support, remote editing over SSH, and the AI agent pane
are implemented; the others are planned. The core technology stack is decided (see
[§8.3](#83-core-technology-stack)); the remaining crates are added to `Cargo.toml` when the
first code that needs them is written.
Consequences for agents:

- Expect to establish patterns, not just follow them. When a change introduces the first
  instance of something (the first error type, the first module, the first integration test),
  choose carefully, explain the choice to the user, and record the resulting convention in this
  guide (see [§18](#18-maintaining-this-guide)).
- Do not assume a subsystem exists because it is listed above. Check the source tree.

---

## 3. Repository Layout

| Path | Purpose |
|------|---------|
| [`README.md`](README.md) | The project's introduction: features, installation, and use. |
| [`AGENTS.md`](AGENTS.md) | This guide. |
| [`rust-instructions.md`](rust-instructions.md) | Mandatory Rust coding conventions. |
| [`Cargo.toml`](Cargo.toml) / [`Cargo.lock`](Cargo.lock) | Crate manifest and locked dependency graph (edition 2024). `Cargo.lock` is committed. |
| [`clippy.toml`](clippy.toml) | Clippy configuration (allows `.unwrap()` / `.expect()` in tests while banning them in production code). |
| [`src/`](src/) | The library ([`src/lib.rs`](src/lib.rs), one module per subsystem) and the thin binary ([`src/main.rs`](src/main.rs)). Rendering snapshots live in [`src/ui/snapshots/`](src/ui/snapshots/). |
| [`runtime/`](runtime/) | Files built into the binary: the help pages in [`runtime/doc/`](runtime/doc/), Markdown with `{#tag}` targets, which `:help` shows, and the built-in themes in [`runtime/themes/`](runtime/themes/). |
| [`tests/`](tests/) | Integration tests: layer rules, error-type coverage, environment conformance, release-mode contracts, the binary's command-line output, editing cases checked against Vim ([`tests/editing/`](tests/editing/)), the line diff checked against Vim's ([`tests/diff_vim.rs`](tests/diff_vim.rs), with fixtures in [`tests/diff/`](tests/diff/)), file-change scenarios, the remote feature matrix, end-to-end tests in a pseudo-terminal, the fuzz targets ([`tests/fuzz.rs`](tests/fuzz.rs)), and tests against real language servers and remote environments (an `sshd` the test starts, and Podman), ignored by default. |
| [`proptest-regressions/`](proptest-regressions/) | Inputs that once failed a property test; `proptest` runs them again before new cases. Committed. |
| [`benches/`](benches/) | Benchmarks (`divan`): the performance baseline in [`benches/baseline.rs`](benches/baseline.rs). |
| [`.devcontainer/`](.devcontainer/) | Development container: its definition (`devcontainer.json`), image (`Containerfile`), and configuration for Podman inside it (`containers.conf`). |
| [`git-hooks/`](git-hooks/) | Version-controlled git hooks and the script that installs them. |
| [`designs/`](designs/) | Design documents, named `<topic>_<YYYY-MM-DD>.md`. The current architecture is in [`initial_design_2026-12-13.md`](designs/initial_design_2026-12-13.md); the 1.0 security review, which ties each threat to its tests, is [`security_review_2026-12-25.md`](designs/security_review_2026-12-25.md). |
| [`.github/workflows/`](.github/workflows/) | CI (`build-and-test.yml`), the weekly fuzzing job (`fuzz.yml`), the release binaries built from a version tag into a draft GitHub release (`release.yml`), and publishing to crates.io (`publish.yml`). |
| [`code_reviews/`](code_reviews/) | Code reviews of milestone branches, named `<branch>.md`, with their findings. |
| [`plans/`](plans/) | Implementation plans, named `<topic>_<YYYY-MM-DD>.md`. The current plan is [`implementation_plan_2026-12-16.md`](plans/implementation_plan_2026-12-16.md). |
| [`SECURITY.md`](SECURITY.md) | Vulnerability reporting policy. |
| [`CODEOWNERS`](CODEOWNERS) | Required reviewers for all paths. |
| [`LICENSE`](LICENSE) | GNU Affero General Public License v3.0 (AGPL-3.0). |

The layout follows `rust-instructions.md` and design §24.1:

- `src/lib.rs`: the library crate root, holding all editor logic; its documentation lists each
  dependency and its purpose.
- `src/main.rs`: a thin binary that parses arguments, starts the runtime, and calls
  `guru::app::run`, which sets up and restores the terminal.
- `src/<module>/mod.rs`: one module per subsystem (see [§8](#8-architecture-principles)):
  `core/` (pure editor logic, including syntax highlighting in `core/syntax/` and the line
  diff in `core/diff/`), `ui/`, `env/`, `files/`, `config/`, `clipboard/`, `persist/`,
  `picker/`, `lsp/` (the LSP service: the JSON-RPC transport and the language servers'
  processes), `git/` (the Git service, which runs `git`), `acp/` (the ACP service: the
  agents' processes and connections, the paths they send, resolved and classified, and the
  commands they run), and `app/`. SSH hosts and
  containers are environments in `env/` (`env/ssh.rs`, `env/container.rs`, with the shared
  POSIX wrapper in `env/posix.rs` and the bind-mount host paths in `env/hostpath.rs`); the
  registry that makes them on demand, the remote service, and the askpass helper's server
  are in `app/` (`app/registry.rs`, `app/remote.rs`, `app/askpass.rs`), and the pure side
  (connection states and messages) is `core/remote.rs`. The pure side of LSP
  (positions, document synchronization, diagnostics, server configuration, and the messages
  between core and service) is `core/lsp/`, and project trust is `core/trust.rs`; likewise the
  pure side of Git (the parsers of `git`'s output and the messages) is `core/git/`, and the
  pure side of the agent pane (agent configuration, the messages, and the transcript) is
  `core/agent/`, with the pane itself in `core/editor/agent.rs` and `agent_edit.rs`. The
  persistence service (`persist/`) writes the state file, recovery data, and undo files
  (`persist/undo.rs`); the core's side is the state's data (`core/state.rs`), what is restored
  and kept (`core/editor/persisted.rs`), and when undo files are asked for and written
  (`core/editor/undofile.rs`). Workers
  that run pure core code in the background, such as the syntax worker (`app/syntax.rs`) and
  the diff worker (`app/diff.rs`), live in `app/`.
  Modules are created when first needed.
- `src/testing/`: test fakes and shared test suites (see [§13](#13-testing)).
- `tests/`: integration tests with descriptive file names.
- `benches/`: benchmarks (see [§13](#13-testing)); `examples/`: added as needed.

Update the table above whenever a top-level file or directory is added.

---

## 4. Development Environment

### 4.1 Toolchain

- Development happens inside the devcontainer defined in
  [`.devcontainer/devcontainer.json`](.devcontainer/devcontainer.json) (Ubuntu 26.04 with
  Rust 1.97).
- The project uses **Podman** as its container engine and **Zellij** as its terminal
  multiplexer. Build and run the devcontainer with Podman (in VS Code, set
  `dev.containers.dockerPath` to `podman`).
- The devcontainer image ([`.devcontainer/Containerfile`](.devcontainer/Containerfile)) also
  provides the programs that integration tests and manual checks use: a C and C++ compiler,
  Git, ripgrep, Podman, an OpenSSH server and client, Vim (for the differential editing
  tests), rust-analyzer, clangd, gopls with Go, Node.js with the Dev Containers CLI, and
  Zellij. It names every package the tests need, including those the base image already has.
  Downloaded tools are pinned by version and SHA-256 hash; update both together.
- The devcontainer runs privileged so that Podman can run containers inside it. Their images
  and containers live in the `guru-podman-storage` volume. A privileged container is not an
  isolation boundary: code run inside it (builds, tests, language servers, agents) has about
  the same access to the host as the user who runs the container engine.
- The crate uses **Rust edition 2024**.
- Required cargo tools: `clippy`, `rustfmt`, and `cargo-audit` (all present in the
  devcontainer).
- A C and C++ compiler: the tree-sitter grammar crates compile C (and some C++) sources at
  build time. A clean build of the grammars takes a minute or two; later builds reuse it.
- If a tool is missing, report it to the user instead of skipping the check that needs it.

### 4.2 Git hooks

The repository keeps its git hooks in [`git-hooks/`](git-hooks/). Install them once per clone:

```bash
./git-hooks/setup-hooks.sh
```

The `pre-commit` hook rejects non-ASCII file names, checks for a second copy of `crossterm`,
and runs tests, doctests, clippy, rustfmt, rustdoc, and `cargo audit`. **Never bypass it**
with `git commit --no-verify`. If the hook fails, fix the cause.

---

## 5. Agent Workflow

### 5.1 Standard task loop

1. **Understand.** Read the relevant source, tests, and docs. Confirm which subsystems the
   task touches and which contracts they expose.
2. **Plan.** For non-trivial changes, outline the approach (types, module boundaries,
   contracts, tests) before writing code. Prefer the smallest change that fully solves the
   problem.
3. **Test first where practical.** For bug fixes, write a failing regression test before the
   fix. For new behavior, write tests alongside the implementation.
4. **Implement** in accordance with [§6](#6-rust-coding-standards) through
   [§12](#12-dependencies-and-licensing).
5. **Verify** by running every command in [§15](#15-verification-commands).
6. **Report** what changed, why, how it was verified, and anything left unresolved. If a check
   failed or was skipped, say so explicitly and include the relevant output.

### 5.2 When to ask the user

Stop and ask before:

- Adding, removing, or upgrading a dependency, other than adding a crate from the core stack
  (see [§12](#12-dependencies-and-licensing)).
- Making a foundational design decision not already settled in
  [§8.3](#83-core-technology-stack) or in the design documents in `designs/` (for example,
  anything listed in a design document's open questions).
- Introducing any `unsafe` code.
- Changing a public API or contract that other modules depend on.
- Intentionally deviating from Vim behavior (see [§10](#10-vim-compatibility)).
- Weakening or relaxing any rule, lint, check, or hook in this repository.
- Committing, pushing, or opening a pull request, unless the user has asked for it.

When a decision is reversible and low-impact, pick the conventional option, state the choice
in the report, and continue.

### 5.3 Scope discipline

- Change only what the task requires. Do not reformat, rename, or refactor unrelated code in
  the same change; propose it separately instead.
- Do not leave `todo!()`, `unimplemented!()`, commented-out code, or debugging output
  (`println!`, `dbg!`) in submitted code.
- Do not suppress lints with `#[allow(...)]` to make checks pass. If an `allow` is genuinely
  justified, scope it as narrowly as possible and add a comment explaining why.

---

## 6. Rust Coding Standards

This section summarizes the most important rules from `rust-instructions.md` and adds
project-specific detail. It does not replace that document.

### 6.1 Error handling

- Return `Result<T, E>` from every fallible operation. Propagate with `?`.
- Do **not** call `.unwrap()` or `.expect()` outside of tests. This includes `Mutex::lock()`,
  `parse()`, indexing helpers, and channel operations. Handle the error or propagate it. This
  rule is enforced automatically by Clippy (`-D clippy::unwrap_used -D clippy::expect_used`,
  with [`clippy.toml`](clippy.toml) allowing them in tests).
- Do **not** use `panic!`, `unreachable!`, `todo!`, or unchecked indexing (`slice[i]`) in
  paths where the input could be out of range. Prefer `.get(i)` and return an error.
- Define error types with [`thiserror`](https://docs.rs/thiserror) (version 2). Each module
  that can fail exposes its own error enum; the crate-level error type, `guru::Error` in
  [`src/error.rs`](src/error.rs), aggregates them with `#[from]` conversions.
  [`tests/error_types.rs`](tests/error_types.rs) fails if a `thiserror` type outside
  `src/testing/` is neither a variant of `guru::Error` nor listed there as carried inside
  another error.
  - Give every variant an `#[error("...")]` message, and keep the underlying cause with
    `#[source]` or `#[from]` so that the error chain is preserved.
  - Make variants carry structured data (paths, line numbers, command names), not
    pre-formatted strings.
  - Use typed `thiserror` errors throughout the library. Do not introduce `anyhow`,
    `eyre`, or `Box<dyn Error>` as return types in library code; `Box<dyn Error>` is
    acceptable only in doc examples.
- Error messages are lowercase, carry no trailing punctuation, and include the context needed
  to act on them (for example, the file path or the offending command).
- An editor must never lose user data. Errors in I/O, LSP, Git, SSH, or AI subsystems are
  reported in the UI (status line or message area) and must not crash the editor or discard
  unsaved buffers.
- The binary entry point may convert errors into a process exit code, but it still restores
  the terminal state before exiting.

### 6.2 Ownership, borrowing, and performance

- Take `&str`, `&[T]`, and `&Path` parameters when ownership is not needed.
- Clone only when ownership transfer is required; explain non-obvious clones with a comment.
- Keep iterator chains lazy; `.collect()` only when a collection is needed.
- Prefer zero-copy operations. Text-buffer and rendering code runs on every keystroke and
  every frame, so avoid per-character or per-line allocations there.
- Measure before optimizing. Performance-motivated complexity needs a benchmark or a clear
  justification in a comment.

### 6.3 Unsafe code

- `unsafe` is prohibited unless there is no safe alternative. Get the user's approval first.
- Every `unsafe` block carries a `// SAFETY:` comment explaining why each invariant holds.
- Every `unsafe fn` documents its requirements in a `# Safety` rustdoc section.
- Prefer a well-maintained crate that encapsulates the unsafe operation over writing it here.

### 6.4 Types and traits

- All public types derive or implement `Debug`. Implement `Clone`, `PartialEq`, `Eq`, `Hash`,
  `Default`, and `Display` where they make sense.
- Prefer enums over boolean flags and stringly-typed state (editor modes, pending operators,
  register names, and similar are enums).
- Use newtypes to distinguish values with the same representation but different meanings (for
  example, a line index vs. a byte offset vs. a character column).
- Keep struct fields private; expose behavior through methods.
- Use builders for objects with many optional parameters.
- Use the standard conversion traits (`From`, `TryFrom`, `AsRef`) instead of ad-hoc
  conversion functions.

### 6.5 Style

- Format with `rustfmt` (default configuration). Keep lines under 100 characters where
  possible.
- Follow [RFC 430](https://github.com/rust-lang/rfcs/blob/master/text/0430-finalizing-naming-conventions.md)
  naming conventions.
- Keep functions small and focused; extract helpers rather than nesting deeply.
- Comment on *why*, not *what*. Algorithms (text layout, diffing, regex translation, motion
  resolution) include a short explanation of the approach.

---

## 7. Design by Contract

`guru` uses Design by Contract to define and enforce the agreements between modules. Contracts
are written with the [`contracts`](https://docs.rs/contracts) crate.

### 7.1 Contracts vs. error handling

Contracts and `Result` serve different purposes:

| Situation | Use |
|-----------|-----|
| The caller violated the documented API (a programming bug) | A contract (`requires`) |
| The function broke its own promise (a programming bug) | A contract (`ensures`, `invariant`) |
| Input from outside the program: files, keystrokes, config, ex commands, LSP/SSH/network/AI responses, environment | `Result` with a descriptive error. **Never** a contract. |
| An expected runtime condition: file not found, permission denied, server unavailable | `Result` |

In debug and test builds, a contract violation panics so programming bugs fail loudly during
development and CI. **Release builds never check contracts**: `Cargo.toml` declares the
`contracts` dependency with its `override_debug` feature
(see [§7.3](#73-choosing-the-contract-mode)), so every release build compiles the checks out,
however it is built (`cargo build --release`, `cargo install`, packaging), and a contract
violation can never crash the editor or discard unsaved buffers. Because a violated contract
goes unnoticed in release builds, a function whose body would then panic or corrupt data (for
example, by indexing out of range) repeats the cheap check in its body, logs the violation with
`crate::core::violation::report` (passing the function's name and the contract's message), and
returns an error or clamps. Contracts represent programming bugs only: never use them to
validate untrusted external input, and always return `Result` for anything that can happen at
runtime in a correct program.

### 7.2 Where to apply contracts

- **Public functions and methods at module boundaries.** State preconditions on arguments and
  postconditions on results.
- **Types with internal consistency rules.** Use `#[invariant(...)]` on the `impl` block (for
  example: a cursor position always lies within its buffer, or a selection's start never
  follows its end).
- **Traits that define subsystem interfaces.** Use `#[contract_trait]` on both the trait and
  every implementation so that all implementors honor the same contract.
  - **Async trait limitation and fallback:** `#[contract_trait]` does not reliably support
    `async fn` in traits (return-position `impl Trait` / RPITIT or `#[async_trait]`) or
    `impl Trait` return types. For async subsystem traits (such as file access, process
    execution, LSP, SSH, or AI backends), do **not** put `#[contract_trait]` on the trait
    itself. Instead, use one of these explicit fallbacks:
    1. **Contract-guarded wrapper type:** Wrap the trait object or generic backend in a
       facade struct whose boundary methods enforce preconditions/postconditions (or delegate
       to contract-guarded validation helpers), keeping the trait methods unadorned.
    2. **Synchronous contract helpers + conformance tests:** Factor argument and state
       invariants into pure synchronous helper functions or newtypes guarded by `#[requires]`
       / `#[ensures]` / `#[invariant]` that every async trait method calls at its boundary,
       paired with shared trait conformance tests run against every implementation.

### 7.3 Choosing the contract mode

| Attribute | Checked in | Use for |
|-----------|-----------|---------|
| `requires` / `ensures` / `invariant` | Debug and test builds, where a violation panics; compiled out of release builds | Checks at module boundaries, including hot paths, that cost no more than the function they guard |
| `test_requires` / `test_ensures` / `test_invariant` | `cfg(test)` only | Expensive checks, such as comparing against a slow but obviously correct reference implementation |

`Cargo.toml` declares `contracts` with its `override_debug` feature, which turns every
non-`test_*` contract into a `debug_assert!`. The `debug_*` attributes therefore behave exactly
like the plain ones; use the plain forms. Keep `override_debug` in `Cargo.toml` rather than in
build commands, so that no release build can panic on a contract violation whatever flags it
uses; adding `override_log` would have no effect, because `override_debug` takes precedence.

The macro evaluates `old(...)` expressions in every build, including release builds, even when
the contract itself is compiled out. Keep them cheap, or wrap a contract whose `old(...)` is
costly in `cfg_attr`: `#[cfg_attr(debug_assertions, ensures(...))]`, or
`#[cfg_attr(test, test_ensures(...))]` for a test-only contract. A helper function used only
inside a wrapped contract carries the same `cfg`, or it is dead code in other builds.

Import the attributes with `use contracts::*;`.

For a free function with both pre- and postconditions, prefer the combined
`#[contract(requires(...), ensures(...))]` attribute; it avoids attribute-ordering issues.

> [!WARNING]
> Inside an `impl` block that carries an `invariant` attribute, write method contracts as
> separate `#[requires(...)]` / `#[ensures(...)]` attributes, **not** `#[contract(...)]`. With
> `contracts` 0.6.11, that combination emits a label-shadowing compiler warning, which breaks
> the zero-warning rule. The impl-level invariant processes the separate attributes correctly.

### 7.4 Writing contracts

- Contract expressions are side-effect free and cheap relative to the function they guard.
- Always include a message string describing the condition in plain language.
- Use `old(expr)` in `ensures` to compare against values from before the call, and `ret` to
  refer to the return value.
- Use the `->` implication operator for conditional guarantees; wrap complex operands in
  parentheses.
- Document each precondition in the item's rustdoc `# Panics` section (a violation panics in
  debug and test builds), so that callers can see it without reading the attributes.
- Contracts complement tests; they do not replace them.

```rust
use contracts::*;

/// A cursor's line position within a buffer of known length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LineCursor {
    line: usize,
    last_line: usize,
}

#[invariant(self.line <= self.last_line, "cursor line is within the buffer")]
impl LineCursor {
    /// Moves the cursor down by `count` lines, stopping at the last line.
    ///
    /// # Panics
    ///
    /// Panics in debug and test builds if `count` is zero (contract violation).
    #[requires(count > 0, "a motion count is at least 1")]
    #[ensures(self.line >= old(self.line), "moving down never moves up")]
    pub fn move_down(&mut self, count: usize) {
        self.line = self.line.saturating_add(count).min(self.last_line);
    }
}
```

### 7.5 Testing contracts

Write a test for each important contract that proves a violation is detected:

```rust
#[test]
#[cfg_attr(not(debug_assertions), ignore = "contracts are checked only with debug assertions")]
#[should_panic(expected = "a motion count is at least 1")]
fn move_down_rejects_zero_count() {
    let mut cursor = LineCursor::default();
    cursor.move_down(0);
}
```

Contracts are checked only when debug assertions are on, so contract tests run under the
default (debug) test profile. The `ignore` attribute makes `cargo test --release` skip them
instead of reporting failures.

---

## 8. Architecture Principles

These principles guide how subsystems are built and how they relate to each other.

### 8.1 Expected subsystems

The feature list implies the following subsystems. Each is a separate module with a narrow,
contract-guarded public interface. Create them as they are needed, not in advance.

| Subsystem | Responsibility |
|-----------|----------------|
| Text buffer | Storage and editing of text, undo/redo history, marks |
| Editing engine | Modes, the operator/motion/text-object grammar, counts, registers, macros |
| Ex commands | Parsing and executing `:` commands, including regex search and substitute |
| Rendering / UI | Terminal setup and teardown, layout of windows, tabs, and panes, drawing, input decoding |
| Syntax highlighting | Language detection and highlighting |
| Diff | Vimdiff-style comparison views |
| File browser | Directory navigation and file selection pane |
| Git | Repository status and file state |
| LSP | Language server lifecycle and protocol |
| Remote | SSH-backed file access and devcontainer integration |
| AI agent | Chat pane and provider integrations |
| Configuration | Loading and validating user settings |

### 8.2 Principles

- **Keep the core pure.** The text buffer, editing engine, and ex-command logic contain no
  terminal, file-system, or network I/O. They take input and return new state or actions.
  This makes them fast, deterministic, and testable without a terminal.
- **Abstract side effects behind traits.** File access, process execution, the clock, and
  network clients are reached through traits, so that local and remote (SSH, devcontainer)
  backends can share code and tests can substitute fakes.
- **Communicate with messages.** Long-running services (LSP, Git, SSH, AI providers) run as
  async tasks and exchange typed messages with the editor core through channels. They never
  mutate editor state directly.
- **Separate input decoding from command execution.** Raw terminal events are translated into
  editor commands, and commands are executed by the engine. Key mappings stay data, not code.
- **Keep `main.rs` thin.** All logic lives in the library crate so it can be tested and
  documented.
- **Layer rules are enforced.** [`tests/layering.rs`](tests/layering.rs) fails if code under
  `src/core/` uses `tokio`, `ratatui`, `crossterm`, `std::fs`, `std::process`, `std::net`,
  `std::env`, `std::time::Instant`, `std::time::SystemTime`, `crate::ui`, `crate::app`, or a
  service module; if `src/ui/` uses a service module or `crate::app`; or if a service module
  (`env`, `files`, `config`, `clipboard`, `persist`, `picker`, `lsp`, `git`, `acp`, `testing`)
  uses `crate::ui`, `crate::app`, `ratatui`, or `crossterm`. The core reads time only through
  `core::clock::Clock`. Plain data that both layers need, such as `EnvId`, `EnvPath`, and
  `Location`, lives in the core (`core::location`).

### 8.3 Core technology stack

These choices are settled. Use them rather than alternatives, and do not propose replacing
them without a strong reason.

| Concern | Crate | Notes |
|---------|-------|-------|
| Async runtime | [`tokio`](https://docs.rs/tokio) (1.x) | Rules in [§9](#9-async-and-concurrency) |
| Terminal UI | [`ratatui`](https://docs.rs/ratatui) (0.30.x), crossterm backend | Rules in [§8.4](#84-terminal-ui-with-ratatui) |
| Regular expressions | [`fancy-regex`](https://docs.rs/fancy-regex) (0.21.x), Perl-compatible subset only | Rules in [§10.1](#101-regular-expressions) |
| Error types | [`thiserror`](https://docs.rs/thiserror) (2.x) | Rules in [§6.1](#61-error-handling) |
| Design by Contract | [`contracts`](https://docs.rs/contracts) (0.6.x) | Rules in [§7](#7-design-by-contract) |
| Text buffer | [`ropey`](https://docs.rs/ropey) (1.6.x) | Built with `default-features = false` (only `simd`), so that `\n` is its only line break (design D32). Store ranges, marks, and cursors as byte offsets; convert to `ropey`'s char indices only at its API boundary. Hand rope clones (O(1)) to background work instead of sharing locks. Design: §5 |
| Syntax highlighting | [`tree-sitter`](https://docs.rs/tree-sitter) (0.27.x) plus per-language grammar crates | Grammars are compiled in, each behind a `lang-*` Cargo feature (the default `lang-all` enables them all); loading grammars at runtime would need `unsafe` ([§6.3](#63-unsafe-code)). Grammar crates for the languages listed in design §9.2 may be added; others need approval, and updates are reviewed ([§16](#16-git-commits-and-pull-requests)). Queries come from the grammar crates. Parse in the syntax worker (`app::syntax`); the core runs highlight queries for a frame within a match limit and a time budget. Design: §9 |
| Configuration | [`serde`](https://docs.rs/serde) (1.x) with [`toml`](https://docs.rs/toml) (1.x) | TOML files only; reject unknown keys (`deny_unknown_fields`) and report errors with file, line, and key path. Design: §17 |
| SSH | [`openssh`](https://docs.rs/openssh) (0.11.x) with [`openssh-sftp-client`](https://docs.rs/openssh-sftp-client) (0.15.x) | Uses the system `ssh` with native multiplexing (`native-mux` only); guru starts the master itself with `StrictHostKeyChecking=yes`, because the crate's launcher always sets `BatchMode=yes`, and attaches with `Session::resume_mux`; file I/O over SFTP. Build remote commands with `arg` (shell-escaped), never `raw_arg` with untrusted text; values reach remote shells as positional parameters (`env/posix.rs`). `openssh-mux-client` is held at 0.17.9 in `Cargo.lock`, whose `typed-builder` builds with Rust 1.97. Design: §10.3 |
| AI agents | [`agent-client-protocol-schema`](https://docs.rs/agent-client-protocol-schema) (1.26.x) | `guru` is an ACP client only, on stable protocol v1. Built with `default-features = false` (no `schemars`). The schema crate gives the protocol's types; guru carries them over its own JSON-RPC code (`crate::lsp::jsonrpc`, one message per line, `crate::acp::transport`) with a size limit on every message and bounded queues, because the SDK (`agent-client-protocol`) has neither (D14). It turns on `serde_json`'s `preserve_order` for the whole build, so JSON keys keep the order they were written in. Agents run in the project's environment, with the project root as working directory. Design: §16 |

"Design" refers to the sections of
[`designs/initial_design_2026-12-13.md`](designs/initial_design_2026-12-13.md).

Licenses: MIT or MIT/Apache-2.0 for most crates, Apache-2.0 for `agent-client-protocol-schema`,
MPL-2.0 for `contracts`, and the WTFPL for `tree-sitter-gitcommit`; all are compatible with
AGPL-3.0. Versions listed are those current
when the decision was made; use the version in `Cargo.lock` once the crate is added.

### 8.4 Terminal UI with ratatui

- **Rendering is a pure function of state.** ratatui is immediate-mode: each frame is drawn
  from scratch inside `terminal.draw(|frame| ...)`. Rendering code reads editor state and
  never mutates it, performs I/O, or awaits.
- **Keep widgets in the UI layer.** ratatui types (`Frame`, `Buffer`, `Rect`, widgets) stay
  in the rendering module. The text buffer, editing engine, and ex commands do not depend on
  ratatui.
- **Initialize with `ratatui::try_init()`**, not `ratatui::init()`, because `init()` panics on
  failure. Call it after any other panic hooks are installed (ratatui installs a hook that
  restores the terminal), and call `ratatui::restore()` on every exit path.
- **Keep one crossterm.** guru depends on `crossterm` directly for its `event-stream`
  feature, at the version ratatui uses. CI and the `pre-commit` hook fail if
  `cargo tree --duplicates` shows a second copy; update both crates together.
- **Redraw on demand.** Redraw when state changes or the terminal is resized, rather than on
  a fixed fast timer.
- **Show control characters visibly.** ratatui's string-drawing helpers silently drop control
  characters. Convert them to a visible form (for example, Vim-style `^[`) before drawing, so
  that file content is shown faithfully.
- **Never write to stdout directly** while the TUI is active (no `println!`). All output goes
  through ratatui; diagnostics go to a log file. The one exception is `ui::chrome`, whose
  escape sequences (the terminal title, the cursor shape, mouse reporting, and the keyboard
  protocol) are written between frames; the title's text drops control characters and is
  length-limited, because it is not drawn in ratatui's cells.

---

## 9. Async and Concurrency

`guru` uses [`tokio`](https://docs.rs/tokio) as its async runtime.

- **The UI never blocks.** The input-and-render loop must not wait on disk, network, child
  processes, or other slow operations. Offload them to tokio tasks and deliver results through
  messages.
- **Drive the main loop with `tokio::select!`** over terminal input events, messages from
  background services, and shutdown signals.
- **Use tokio's async APIs, not blocking ones.** Use `tokio::fs`, `tokio::process::Command`,
  `tokio::time::sleep`, and `tokio::net` instead of their `std` equivalents. Run unavoidable
  blocking calls and CPU-heavy background work (diffing big files, search previews and match
  counts) with `tokio::task::spawn_blocking`. Searches that are part of a command run
  synchronously in the core instead (see [§10.1](#101-regular-expressions)).
- **Communicate through channels.** Use `tokio::sync::mpsc` for commands and events,
  `oneshot` for request/response, `watch` for latest-value state, and `broadcast` for fan-out.
  Prefer bounded channels so that a slow consumer applies backpressure.
- **Avoid shared mutable state.** Never hold a `std::sync::Mutex` guard across an `.await`.
  Use `tokio::sync::Mutex` only when a lock must span an `.await`; otherwise prefer message
  passing, or a `std::sync::Mutex` held for a short, non-async critical section.
- **Start the runtime only in the binary.** Only `main.rs` uses `#[tokio::main]`. Library
  code receives a runtime context; it never builds its own runtime or calls `block_on`.
- **Enable only the tokio features you need** rather than `full`.
- Every spawned task has an owner responsible for shutting it down. Background tasks stop
  cleanly when the editor exits; the terminal is always restored.
- Make operations that can be interrupted by the user (search, LSP requests, AI responses)
  cancellable and cancellation-safe.
- Put timeouts (`tokio::time::timeout`) on all network and inter-process requests.
- A service whose every call blocks and whose requests must stay in order (the system
  clipboard, the crash-recovery journal writer) runs on a named `std::thread` of its own. It
  takes requests from a bounded `std::sync::mpsc::sync_channel` (the loop uses `try_send`) and
  replies on the loop's tokio channel with `blocking_send`. It never runs inside the runtime.
  The picker service (`src/picker/`) runs the same way, because `nucleo`'s `tick()` blocks; it
  starts its asynchronous work (listing files through the environment, previews) on a runtime
  `Handle` it is given, and keeps every task it starts cancellable.
- Keep CPU-bound data parallelism off the async executor threads (`spawn_blocking`, or
  `rayon` if it is approved as a dependency).

---

## 10. Vim Compatibility

- **Vim's documentation is the specification.** When implementing a Vim feature, match the
  behavior described in Vim's `:help` (for example, `:help motion.txt`,
  `:help text-objects`, `:help registers`). Cite the relevant help tag in a code comment or
  test name.
- **Edge cases matter.** Test counts, empty buffers, the first and last lines, empty lines,
  multi-byte and wide characters, tabs, and line endings.
- **Deviations are deliberate and documented.** Where `guru` intentionally differs from Vim,
  get the user's agreement, document the difference in user-facing documentation, and add a
  test that pins the new behavior.
- **Unicode correctness.** Cursor movement and rendering operate on grapheme clusters and
  display width, not bytes or `char`s. Never slice a `str` at a byte offset that has not been
  validated as a character boundary.

### 10.1 Regular expressions

Search (`/`, `?`), substitute (`:s`), and every other pattern-taking command use **Perl
regular expression syntax**, restricted to the subset that
[`fancy-regex`](https://docs.rs/fancy-regex) supports with the same meaning as Perl. This is a
deliberate, settled deviation from Vim.

- **Use Perl syntax only.** Do not implement Vim's regex dialect, "magic"/"very magic" modes,
  or any translation layer from Vim patterns to Perl patterns.
- **Supported syntax** is every construct that both Perl and fancy-regex accept *with the same
  meaning*, including:
  - literals, `.`, character classes (`[...]`, `[[:alpha:]]`), `\d \w \s \D \W \S`, Unicode
    properties (`\p{L}`), and escapes such as `\t`, `\n`, `\e`, and `\x{263A}`;
  - greedy, lazy (`*?`), and possessive (`*+`) quantifiers, plus `{n,m}`;
  - anchors and assertions `^`, `$`, `\A`, `\z`, `\Z`, `\b`, `\B`, `\G`, and `\K`;
  - capturing, non-capturing (`(?:...)`), named (`(?<name>...)`), and atomic (`(?>...)`)
    groups;
  - backreferences `\1`, `\g1`, and `\k<name>`;
  - look-ahead and look-behind (`(?=...)`, `(?!...)`, `(?<=...)`, `(?<!...)`);
  - conditionals (`(?(1)yes|no)`), `(*FAIL)`, `\R`, `\N`, and inline flags (`(?i)`, `(?m)`,
    `(?s)`, `(?x)`).
- **Reject constructs whose meaning differs from Perl.** fancy-regex accepts the following
  but gives them a different meaning than Perl does. Patterns containing them must fail
  validation with a clear error message rather than silently behaving differently:

  | Construct | fancy-regex meaning | Perl meaning |
  |-----------|---------------------|--------------|
  | `\h`, `\H` | hex digit / non-hex digit | horizontal whitespace / not horizontal whitespace |
  | `\v` | vertical tab (`\x0B`) only | any vertical whitespace |
  | `\<`, `\>` | start / end of word | literal `<` / `>` |
  | `\u`, `\U` | Unicode code point escapes (`\u00E9`, `\U0001F600`) | case modifiers |
  | `(?R)` | inline CRLF flag (`regex-syntax` flag `R`, if accepted by the parser) | recursive match of the whole pattern |
  | `&&`, `--`, `~~` inside `[...]` | character class intersection, difference, symmetric difference | literal characters (Perl requires `(?[ ... ])`) |

- **Reject fancy-regex-only syntax.** Constructs that are not Perl syntax are outside the
  supported subset and fail validation: `(?P<name>...)`, `(?P=name)`, `\g<name>` / `\g<1>`
  (subroutine calls), `(?~...)` (absent repeater), `\O`, non-Perl inline flags `(?U)` (swap
  greediness) and `(?-u)` (disable Unicode; Perl uses `(?a)` / `(?d)` / `(?l)` instead), the
  `regex`-crate word-boundary forms (`\b{start}`, `\b{end}`, `\b{start-half}`,
  `\b{end-half}`), and anything enabled only by fancy-regex's Oniguruma mode (which stays
  disabled).
- **Perl constructs that fancy-regex lacks** (such as `\Q...\E`, `(?1)`, `(?&name)`, `\g{N}`,
  `\k{name}`, `\V`, `\b{wb}`-style boundary types, and branch reset `(?|...)`) are already
  rejected by the fancy-regex parser. Turn those parser errors into clear user-facing messages
  that name the construct.
- **Validate before compiling.** Put the subset checks in one validation function that every
  pattern-taking command goes through. Test each rejected construct, and test that escaped
  forms (such as `\\h`) and the same characters inside character classes are handled
  correctly.
- **Line anchors follow the Vim convention: `^` and `$` match at every line of the buffer.**
  This is Perl's `/m` behavior, enabled by default.
  - Build every pattern with `RegexBuilder::multi_line(true)` and `crlf(false)`. Buffer text
    uses `\n` as its only line break: files with CRLF line endings have their CRs removed on
    read and restored on write, as in Vim. A stray `\r` in a buffer is ordinary text that
    patterns match with `\r`. Never enable `crlf(true)` on buffer text: it would make `^` and
    `$` treat a stray `\r` as a line break, stop `.` from matching it, and make `\r$` match
    nothing.
  - `\A` and `\z` still anchor to the start and end of the whole buffer, and `\Z` to the end
    before a final line break. Users who want whole-text `^`/`$` can write `(?-m)`.
  - `.` does not match a line break (as in Vim and in Perl without `/s`). Users can opt in
    with `(?s)`.
  - Test anchors on buffers read from LF and CRLF files, with stray `\r` characters, empty
    lines, and a missing final newline.
- **Handle matching errors.** `find`, `is_match`, `captures`, and related methods return
  `Result` because backtracking patterns can exceed the backtrack limit. Report these errors
  to the user; never unwrap them.
- **Bound backtracking.** Build user-supplied patterns with `RegexBuilder` and an explicit
  `backtrack_limit`, so that a pathological pattern fails with an error instead of hanging.
- **Report compile errors** as user-facing messages that include the pattern and the position
  of the error.
- **Keep the UI responsive.** Incremental-search previews, match counts, and live grep run off
  the UI thread and are cancellable (see [§9](#9-async-and-concurrency)). Searches that are part
  of a command (motions, ranges, `:s`, `:g`) run synchronously in the core over a cached
  contiguous copy of the buffer; one search costs at most a linear scan plus the backtrack
  limit, and `:s` and `:g` check for interrupts between lines. `hlsearch` searches only the
  visible lines.

#### Replacement strings

Replacement strings in `:s` use the syntax of fancy-regex's default `Expander` (the same
syntax as the `regex` crate), with Perl's handling of backslashes. Find the end of a delimited
replacement as Perl does: a `\` before the delimiter makes the delimiter part of the
replacement (the `\` is removed), and every other `\` stays with the character after it, so
`\\` before the delimiter does not escape it. Then make each `\\` one `\`, as Perl does, and
pass the rest to the expander as written; do not translate other Perl replacement syntax.

| Purpose | guru (fancy-regex) | Perl |
|---------|--------------------|------|
| Numbered group | `$1`, `${1}` | `$1`, `${1}` |
| Numbered group followed by a letter or `_` | `${1}x` only (`$1x` means a group named `1x`) | `${1}x` or `$1x` |
| Numbered group followed by a digit | `${1}0` only (`$10` means group `10`) | `${1}0` only (`$10` means group `10`) |
| Named group | `$name`, `${name}` | `$+{name}` |
| Whole match | `$0`, `${0}` | `$&` |
| Literal `$` | `$$` | `\$` |
| Literal `\` | `\\` | `\\` |
| The delimiter | `\` before it (`\/`) | `\` before it (`\/`) |
| Other backslash escapes (`\n`, `\t`) | none: `\` is copied literally | interpreted |
| Numbered reference (other than `$0`) when the pattern has named groups | error (use the name; `$0` is still allowed) | allowed |
| Reference to a nonexistent group | error (see below) | empty string |

- **Validate replacement strings before substituting.** The expander silently expands an
  invalid or unknown group reference to an empty string. Call
  `Expander::default().check(template, &regex)` first and report any error to the user, so
  that a typo never deletes text.
- **Check separately for Perl-style replacement constructs.** `Expander::default().check`
  rejects `$&`, `$+{name}`, and a bare `\$`, but only with a generic parse error, and it
  **accepts** `\$1`, which expands to a literal `\` followed by group 1 (`\` is literal in
  `Expander::default()`). Run a dedicated pre-check on the replacement template, as written
  and reading `\\` as one pair, to detect Perl-style constructs (`$&`, `$+{name}`, `\$`) and
  point users to the right form (for example, "use `$0` for the whole match" or "use `$$` for
  a literal `$`"); users write `$$` whenever they want a literal `$`, and `\\$$` for a `\`
  followed by a `$`.
- **Keep these differences documented.** The table above is the source of truth. Reproduce it
  in the rustdoc of the substitute implementation and in the user-facing help for `:s`, and
  keep all copies in sync when behavior changes.
- **Test every row of the table**, including the error cases.

---

## 11. Security

`guru` opens untrusted files, runs external programs, talks to remote hosts, and sends data to
AI providers. Treat every boundary as hostile.

- **Sanitize terminal output.** File contents, file names, Git output, LSP messages, and AI
  responses can contain terminal escape sequences. Never write them to the terminal raw. All
  output goes through ratatui, and control characters are converted to a visible form first
  (see [§8.4](#84-terminal-ui-with-ratatui)).
- **Run processes without a shell.** Invoke `git`, `ssh`, language servers, and other tools
  with argument lists (`Command::new(program).args(...)`), never by building a string for
  `sh -c`. Treat file names that begin with `-` as hostile (use `--` where the tool supports
  it).
- **Protect secrets.** API keys and credentials come from the environment or a user
  configuration file, never from source code. Never log, display, or include them in error
  messages, test fixtures, or commits.
- **Verify remote hosts.** SSH connections verify host keys; never disable verification.
- **Keep the AI agent supervised.** Actions proposed by the AI agent pane that modify files,
  run commands, or send data elsewhere require explicit user confirmation.
- **Disable code execution from file content by default.** Any modeline-like or
  project-local configuration that can execute code must be opt-in.
- **Write files safely.** Save via a temporary file and atomic rename, and preserve file
  permissions, so that a crash or full disk never corrupts the user's file.
- **Report vulnerabilities privately.** Follow [`SECURITY.md`](SECURITY.md). Do not describe
  an unfixed vulnerability in a public issue, commit message, or pull request.
- **Audit dependencies.** `cargo audit` must pass (see [§15](#15-verification-commands)).

---

## 12. Dependencies and Licensing

- **Prefer mature crates to custom code.** Before writing a utility, check whether a
  well-maintained crate already provides it (see [blessed.rs](https://blessed.rs/crates)).
- **The core stack is pre-approved.** The crates in [§8.3](#83-core-technology-stack) can be
  added when the first code that needs them is written.
- **Ask before adding any other dependency.** Explain what it is for, why it is preferable to
  the alternatives, and its license. Record the purpose of each dependency in the crate's
  documentation.
- **Licenses must be compatible with AGPL-3.0.** Permissive licenses (MIT, Apache-2.0,
  BSD, ISC, Zlib, MPL-2.0) are acceptable. Flag anything else to the user.
- **Keep the dependency tree lean.** Disable default features you do not need; avoid crates
  that pull in large dependency trees for small gains.
- **Respect the lock file.** All checks run with `--locked`. Change `Cargo.lock` only as a
  deliberate result of a `Cargo.toml` change or an explicit `cargo update`, and commit it with
  that change.
- **Feature flags** gate optional, heavyweight functionality (for example, individual AI
  providers or remote backends). Code behind a feature must build and pass tests with
  `--all-features`.

---

## 13. Testing

- **Unit tests** live in a `#[cfg(test)] mod tests` block at the bottom of the file they test.
- **Integration tests** live in `tests/` with descriptive file names, and exercise the public
  library API.
- **Doctests** cover every public item's example (see [§14](#14-documentation)).
- **Regression tests** accompany every bug fix and fail without the fix.
- **Contract tests** verify that important contract violations are detected
  (see [§7.5](#75-testing-contracts)).
- **Tests are deterministic and hermetic.** They need no real terminal, network, SSH host,
  language server, or API key. Use fakes behind the traits described in
  [§8.2](#82-principles) and temporary directories for file-system tests.
- **Rendering tests** draw into ratatui's `TestBackend` and compare the screen with `insta`
  snapshots in `src/ui/snapshots/`; they never need a real terminal. Review every new or
  changed snapshot before committing it; CI fails on unreviewed snapshots
  (`INSTA_UPDATE=no`). Call `Editor::prepare_draw` before drawing, as the event loop does, so
  that highlights and other per-frame state are current. Each built-in grammar has a snapshot
  of a sample file (`syntax_<language>`).
- **Test fakes** (`MemoryEnv`, scripted processes, served processes
  (`MemoryEnv::serve_process`, a handler connected to the process's pipes), the fake
  language server `FakeServer`, which keeps its own copy of each document, and the fake ACP
  agent `FakeAgent`, a served process that plays scripted turns (`TurnStep`) and records what
  it received) live in [`src/testing/`](src/testing/), compiled for the crate's own tests and
  with the non-default `test-util` feature, and hidden from the documentation. Because
  `--all-features` builds them as library code, they follow the production rules (no `unwrap`
  or `expect`) and use only the library's own dependencies; helpers that need a
  dev-dependency go in `tests/support/`. Integration tests that use them declare
  `required-features = ["test-util"]` in `Cargo.toml`.
- **Editing cases.** [`tests/editing.rs`](tests/editing.rs) runs the table-driven cases in
  [`tests/editing/`](tests/editing/) in guru's core and, where `vim` is installed, in Vim,
  which must agree unless `tests/editing/vim_deviations.toml` lists the case. Cases that Vim
  cannot run (`vim = false`) say why in a comment. A case can load a quickfix or location
  list (`quickfix`, `loclist`), which guru sets directly and Vim through `setqflist()` and
  `setloclist()`, and check the current entries (`qfidx`, `llidx`). A case can compare the
  file with a second one in diff mode (`other`, checked afterwards with `other_after`), which
  both open with `:vert diffsplit`. Captured shell commands
  (filters, `:r !`, `:w !`) run with `sh -c` on both sides, so cases use only commands every
  system has, such as `tr`; `:!` is not run, and `vim -es` shows no "Press ENTER" prompt.
  Without `vim`, local runs skip the
  comparison with a notice; CI fails instead. Behavior checked against interactive Vim by
  hand, where `vim -es` differs, gets a comment naming the Vim version.
- **Diff and Git against the real programs.** [`tests/diff_vim.rs`](tests/diff_vim.rs)
  compares the line diff with Vim's on the fixtures in [`tests/diff/`](tests/diff/) and on
  generated texts. The Git service's tests (`src/git/tests.rs`) run the real `git` in
  temporary repositories, isolated from the user's and the system's configuration through
  `GitConfig::env` (`GIT_CONFIG_NOSYSTEM`, `GIT_CONFIG_GLOBAL`, `HOME`), and from the
  `GIT_*` variables that a Git hook running the tests passes on: the service removes them
  from `git`'s environment with `CommandSpec::env_remove`, and the tests' own `git` commands
  do the same. A test reruns the module in a child process with such variables set. Without
  `vim` or `git`, local runs skip them with a notice; CI fails instead.
- **Environment conformance.** Every `Environment` implementation passes the shared suite in
  `src/testing/conformance.rs`, run by [`tests/env_conformance.rs`](tests/env_conformance.rs)
  for the local and memory environments, and by [`tests/remote.rs`](tests/remote.rs) for SSH
  and containers.
  For writes, `MemoryEnv::fail_write_at` injects a failure at each step of a safe write; the
  original file must survive with no temporary file left.
- **Remote environments.** [`tests/remote.rs`](tests/remote.rs) starts an `sshd` of its own
  on a free local port, with a generated host key, user key, `known_hosts`, and an
  `ssh_config` passed with `-F`, so the user's SSH configuration is never read; it checks
  conformance, reconnecting, refused host keys, and a key passphrase relayed through the
  askpass helper (the real binary, `CARGO_BIN_EXE_guru`), a lost connection, and remote
  processes killed when dropped. Its container tests run Alpine and a shell-less image
  (`registry.k8s.io/pause`) with Podman, check that links in a bind mount never reach host
  files, that mounts are verified (a single-file mount, a container user other than guru's),
  and run `:Container up` with the Dev Containers CLI. All are ignored by default (plan A8).
  In the default suite, `env::container`'s unit tests use a fake engine, a shell script whose
  `exec` runs commands on this machine and whose `inspect` prints a JSON file, and `env::ssh`'s
  a fake `ssh` script. [`tests/remote_matrix.rs`](tests/remote_matrix.rs), in the default
  suite, runs the same scenarios on the local machine, an SSH host, and a container, each a
  `MemoryEnv` that the registry hands out, the remote ones slowed with
  `MemoryEnv::set_latency`, with the harness answering the core's `Connect`. In the core, a
  remote environment is just an `EnvId`; `MemoryEnv::with_id` stands for one in service
  tests, `MemoryEnv::set_timeless` reports no modification times, as a container's files
  outside its mounts do, and `MemoryEnv::set_idle` makes it idle for the idle disconnect.
- **File scenarios.** [`tests/file_changes.rs`](tests/file_changes.rs) runs the editor core
  with the real file service over `MemoryEnv`: writes, reloads, and changes made by others. It
  also runs the picker service, with scripted `rg` processes for the files and grep sources.
- **End-to-end tests** in [`tests/pty.rs`](tests/pty.rs) run the real binary in a
  pseudo-terminal (`portable-pty`) with a temporary home and XDG directories. They check what is
  on screen through the harness's screen model, because ratatui writes only the cells that
  change. Test-only hooks in the binary, such as `:DebugPanic`, exist only with the `test-util`
  feature and run only when `GURU_TEST_HOOKS=1` is set. The harness also sets `XDG_RUNTIME_DIR`,
  because test files under the system's temporary directory are on the persistence skip list. A
  test can give guru a `PATH` of its own (`Guru::start_with_path`), so that the fallback for a
  program that is not installed (`grep` for `rg`) runs on every machine, not only on those
  without the program. The agent pane's tests run a fake ACP agent written in POSIX `sh`, set as
  `[agents.fake]` in the test's configuration, which reads guru's messages one line at a time
  and finds their ids with `sed` (JSON keys keep the order they were written in, so `"jsonrpc"`
  comes first). Crash-recovery tests kill guru (SIGKILL, SIGTERM, SIGHUP), restart it on the
  same home, and recover; they wait for the recovery data by replaying it with
  `guru::persist::format`. Esc goes to the terminal alone, because Esc followed by a key in the
  same read is decoded as Alt and that key.
- **No process-global state in tests.** Code reads environment variables through an injected
  lookup (`app::paths::EnvLookup`), so tests never call `std::env::set_var`, which is `unsafe`
  in edition 2024. The core reads time through `core::clock::Clock`; tests use
  `ManualClock`.
- **Release-mode contracts.** [`tests/release_contracts.rs`](tests/release_contracts.rs)
  compiles only without debug assertions; CI runs it with
  `cargo test --release --test release_contracts` to check that every violated precondition
  returns an error or a safe value instead of panicking, and is logged (see
  [§7.1](#71-contracts-vs-error-handling)). A new `requires` contract gets a case there.
- **Command-line output.** [`tests/cli.rs`](tests/cli.rs) runs the binary with hostile
  arguments and environment values and checks that standard error shows control characters
  visibly.
- **Async tests** use `#[tokio::test]`. Tests involving timeouts or delays use paused time
  (`#[tokio::test(start_paused = true)]`, which requires the `test-util` feature in
  `[dev-dependencies]`) instead of real sleeps.
- **Benchmarks** live in [`benches/`](benches/) and use `divan` (`harness = false` in
  `Cargo.toml`); run them with `cargo bench --locked --bench baseline`. `cargo test
  --all-targets` runs each benchmark once as a test, in a debug build, where the ex-command
  benchmarks run on buffers a tenth of their release size (`EX_LINES`). Like integration-test
  helpers, they follow the production rules (no `unwrap` or `expect`). Startup time,
  keystroke-to-frame latency, and resident memory are measured through the pseudo-terminal by
  an ignored test, `measure_startup_latency_and_memory` in [`tests/pty.rs`](tests/pty.rs); run
  it in release mode with `--ignored --nocapture`. The baseline is recorded in the
  implementation plan, with the M3 measurements of highlighting, typing in a highlighted
  1,000,000-line file, and the picker's first results from 100,000 files.
- **Fuzz targets.** Every parser of input from outside guru has a fuzz target in
  [`tests/fuzz.rs`](tests/fuzz.rs): a property test over arbitrary bytes, text made of the
  parser's special characters, and valid inputs damaged at random. Files guru reads back from
  earlier sessions are also fed through the whole editor (`a_tampered_undo_file_never_breaks_undo`,
  `a_hostile_state_file_never_breaks_the_editor`). They run with 256 cases in the default suite.
  The weekly `fuzz` CI job runs them with many more, set with `PROPTEST_CASES`. A new parser of
  outside input gets a target there. Cases that once failed are kept in
  `proptest-regressions/` (and `tests/fuzz.txt`), where proptest replays them first.
- **Regex tests** cover pathological patterns, and check that hitting the backtrack limit
  produces an error rather than a hang.
- **Test names describe behavior**, for example `dw_at_end_of_line_deletes_to_newline`.
- `.unwrap()` and `.expect()` are permitted in test code. Prefer `.expect("reason")` so that
  failures are self-explanatory, or return `Result` from the test function.

---

## 14. Documentation

- Every public struct, enum, trait, function, method, constant, and module has a `///` (or
  `//!` for modules) rustdoc comment.
- Rustdoc comments include, where applicable:
  - a one-line summary, followed by details;
  - `# Errors`, describing each error the function can return;
  - `# Panics`, describing contract preconditions that panic on violation;
  - `# Safety`, for `unsafe fn`;
  - `# Examples`, with runnable code.
- Examples use `?`, never `unwrap()`. Use a hidden `main` that returns `Result`:

  ```rust
  /// Parses a count prefix such as `3` in `3dw`.
  ///
  /// # Errors
  ///
  /// Returns [`ParseError::InvalidCount`] if `input` is not a positive integer.
  ///
  /// # Examples
  ///
  /// ```
  /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
  /// let count = guru::grammar::parse_count("3")?;
  /// assert_eq!(count, 3);
  /// # Ok(())
  /// # }
  /// ```
  pub fn parse_count(input: &str) -> Result<usize, ParseError> {
      // ...
  }
  ```

- Use `#[doc(hidden)]` for implementation details that must be public for technical reasons.
- Every statement in documentation must be accurate for the current state of the system.
  Describe what the system does; avoid statements about what it does not do.
- When a change affects behavior described in [`README.md`](README.md), this guide, or user
  documentation, update that documentation in the same change.

---

## 15. Verification Commands

Run **all** of the following from the repository root before reporting a task as complete.
Every command must succeed with no warnings.

```bash
# 1. Unit and integration tests, across all features
cargo test --locked --all-targets --all-features

# 2. Doctests (`--all-targets` does not run them). Applies once `src/lib.rs` exists;
#    until then this command reports "no library targets found".
cargo test --locked --doc --all-features

# 3. Clippy, with warnings and unwrap/expect in production code treated as errors
cargo clippy --locked --all-targets --all-features -- -D warnings -D clippy::unwrap_used -D clippy::expect_used

# 4. Formatting
cargo fmt -- --check

# 5. Documentation, with rustdoc warnings (such as broken links) treated as errors
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features

# 6. Dependency security audit
cargo audit
```

Notes:

- Run `cargo fmt` (without `--check`) to fix formatting, then re-run the check.
- If a command fails for reasons unrelated to the change (for example, a new advisory for an
  existing dependency, or no network access for `cargo audit`), report it to the user with the
  output. Do not silence it.
- The `pre-commit` hook runs the same checks; passing them locally keeps commits from being
  rejected.
- Tests of real external programs are marked `#[ignore = "requires <program>"]` (plan A8):
  `tests/lsp_servers.rs` runs rust-analyzer, clangd, and gopls on fixture projects with
  `cargo test --locked --all-features --test lsp_servers -- --ignored`, in the `lsp-servers`
  CI job and in the devcontainer, which has the servers; `tests/remote.rs` runs `sshd`,
  Podman, and the Dev Containers CLI with
  `cargo test --locked --all-features --test remote -- --ignored`, in the `remote` CI job and
  in the devcontainer.
- CI also runs on macOS, installs Vim for the differential editing tests, fails if a second
  copy of `crossterm` appears, and builds in release mode, where it runs
  `cargo test --release --locked --test release_contracts`; that file also checks that the
  release binary holds no contract checks (design D34).
- The weekly `fuzz` workflow runs the fuzz targets with many cases (see
  [§13](#13-testing)). A version tag (`v*`) starts `release.yml`, which builds the binaries for
  Linux (x86-64, aarch64) and macOS (aarch64, x86-64) into a draft GitHub release, and
  `publish.yml`, which publishes the crate; only the maintainer pushes tags.

---

## 16. Git, Commits, and Pull Requests

- `main` is the default branch. Work on a topic branch for anything that will become a pull
  request.
- Commit or push only when the user asks.
- Write commit messages with a short imperative summary line (72 characters or fewer, for
  example `Add word motions to the editing engine`), a blank line, and a body explaining what
  changed and why.
- Keep each commit focused on one logical change, and ensure it passes the verification
  commands.
- Never commit secrets, credentials, build output (`/target`), or editor-specific files.
- File names must be ASCII (the `pre-commit` hook enforces this).
- All changes are reviewed by the code owners listed in [`CODEOWNERS`](CODEOWNERS).
- Pull request descriptions summarize the change, explain the motivation, list how it was
  verified, and call out any intentional Vim deviations, new dependencies, or contract changes.
- A change that updates a tree-sitter grammar crate gets its own review of the grammar's
  changes: its C sources are compiled into guru but are outside `cargo audit`'s coverage
  (design §24.2), and a changed query changes how that language is highlighted (check its
  rendering snapshot).
- Contributions are licensed under AGPL-3.0 (see [`LICENSE`](LICENSE)). Do not copy code from
  sources with incompatible licenses.

---

## 17. Pre-Submission Checklist

- [ ] Read [`rust-instructions.md`](rust-instructions.md) and this guide.
- [ ] No `.unwrap()`, `.expect()`, `panic!`, `todo!`, or unchecked indexing in production paths.
- [ ] Errors use `thiserror` types and are propagated, not swallowed.
- [ ] No `unsafe`, or the user approved it and it carries `// SAFETY:` comments.
- [ ] Module-boundary functions and stateful types have contracts, with tests for important
      violations.
- [ ] External input is validated with `Result`, never with contracts.
- [ ] No blocking calls on the UI or async executor threads.
- [ ] All public items have rustdoc comments with `# Errors` / `# Panics` sections where
      applicable and examples that use `?`.
- [ ] All public types implement `Debug` and the other applicable standard traits.
- [ ] New behavior has tests; bug fixes have regression tests.
- [ ] Uses the core stack in [§8.3](#83-core-technology-stack) rather than alternatives;
      fancy-regex match `Result`s are handled.
- [ ] Patterns go through the Perl-subset validation in
      [§10.1](#101-regular-expressions); no Vim regex syntax is introduced.
- [ ] Patterns are built with `multi_line(true)` and `crlf(false)`;
      replacement strings are validated with `Expander::default().check` and checked for
      Perl-style constructs before substituting.
- [ ] No new dependency outside the core stack without user approval; licenses are AGPL-3.0
      compatible.
- [ ] Updated tree-sitter grammar crates had their changes reviewed
      ([§16](#16-git-commits-and-pull-requests)).
- [ ] Documentation (README, this guide) reflects the change.
- [ ] All six commands in [§15](#15-verification-commands) pass with no warnings.

---

## 18. Maintaining This Guide

This guide is part of the codebase. Keep it accurate:

- When a change establishes a new convention (the location of the crate-level error type,
  the module layout, a testing helper), record it in the relevant section.
- When a core crate is added to `Cargo.toml` or upgraded across a minor version, update the
  versions in [§8.3](#83-core-technology-stack).
- When a top-level file or directory is added, update [§3](#3-repository-layout).
- When a verification step, hook, or tool changes, update [§4](#4-development-environment) and
  [§15](#15-verification-commands) together.
- Keep this guide and [`rust-instructions.md`](rust-instructions.md) consistent. If they
  disagree, raise it with the user rather than silently choosing one.
