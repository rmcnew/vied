# guru: Initial Design

| | |
|---|---|
| **Status** | Draft, revised after design review |
| **Date** | 2026-12-13; revised 2026-12-14, 2026-12-16 (see [Appendix D](#appendix-d-revision-history)) |
| **Covers** | Version 1.0 of the `guru` editor |
| **Related documents** | [AGENTS.md](../AGENTS.md), [rust-instructions.md](../rust-instructions.md) |

---

## Table of Contents

1. [Introduction](#1-introduction)
2. [Decision Summary](#2-decision-summary)
3. [Requirements](#3-requirements)
4. [Architecture](#4-architecture)
5. [Text Model](#5-text-model)
6. [Editing Engine](#6-editing-engine)
7. [Ex Commands, Search, and Substitute](#7-ex-commands-search-and-substitute)
8. [Windows, Tabs, and Rendering](#8-windows-tabs-and-rendering)
9. [Syntax Highlighting and Language Support](#9-syntax-highlighting-and-language-support)
10. [Environments: Local, SSH, and Devcontainers](#10-environments-local-ssh-and-devcontainers)
11. [Language Server Protocol Client](#11-language-server-protocol-client)
12. [Git Integration](#12-git-integration)
13. [Diff Mode](#13-diff-mode)
14. [File Browser and Fuzzy Finder](#14-file-browser-and-fuzzy-finder)
15. [Quickfix, :grep, and :make](#15-quickfix-grep-and-make)
16. [AI Agent Pane](#16-ai-agent-pane)
17. [Configuration](#17-configuration)
18. [Persistent State](#18-persistent-state)
19. [Logging and Diagnostics](#19-logging-and-diagnostics)
20. [Error Handling](#20-error-handling)
21. [Security Model](#21-security-model)
22. [Performance](#22-performance)
23. [Testing Strategy](#23-testing-strategy)
24. [Project Structure and Dependencies](#24-project-structure-and-dependencies)
25. [Roadmap](#25-roadmap)
26. [Risks](#26-risks)
27. [Open Questions](#27-open-questions)
28. [Appendix A: Default Key Bindings for guru Features](#appendix-a-default-key-bindings-for-guru-features)
29. [Appendix B: Example Configuration](#appendix-b-example-configuration)
30. [Appendix C: References](#appendix-c-references)
31. [Appendix D: Revision History](#appendix-d-revision-history)

---

## 1. Introduction

### 1.1 Purpose of this document

This document turns the project overview in [AGENTS.md](../AGENTS.md) into a concrete design for
version 1.0 of `guru`. It records the decisions made so far, defines the architecture,
subsystems, data models, and interfaces, and lays out a delivery plan.

It is the reference for implementation work. Where the implementation needs to diverge, update
this document or supersede it with a newer design document in `designs/`. The rules in
`AGENTS.md` and `rust-instructions.md` (zero warnings, no `unwrap`/`expect` in production code,
`thiserror` errors, Design by Contract, documentation requirements) apply to everything
described here; code sketches in this document are illustrative and follow those rules.

### 1.2 Product summary

`guru` is a terminal text editor for Linux and macOS, written in async Rust. It offers a
Vim-compatible editing experience (modes, operator/motion grammar, registers, macros, ex
commands, windows and tab pages, diff mode) and builds in the tooling that Vim users usually
assemble from plugins:

- a file tree sidebar and a fuzzy finder;
- Git status, change signs, hunk navigation, and line blame;
- a Language Server Protocol (LSP) client;
- transparent editing on remote hosts over SSH and inside development containers;
- an AI agent pane that hosts agents such as Google Antigravity and Anthropic's Claude through
  the Agent Client Protocol (ACP).

`guru` deliberately differs from Vim where Vim's design is a shortcoming: regular expressions
use Perl syntax, configuration is a TOML file rather than Vimscript, and safety features
(atomic saves, crash recovery, strict host-key checking, confirmation of agent actions) are on
by default.

### 1.3 Goals

| ID | Goal |
|----|------|
| G1 | **Vim fluency.** A Vim user is productive from the first minute; muscle memory for common editing works unchanged. |
| G2 | **Responsiveness.** Typing and rendering never wait on disk, network, language servers, Git, or agents. |
| G3 | **No data loss.** Saves are atomic; unsaved work survives crashes, disconnects, and terminal loss. |
| G4 | **Location transparency.** Local files, SSH hosts, and devcontainers support the same features. |
| G5 | **Batteries included.** LSP, Git, file browsing, fuzzy finding, and AI agents work out of the box, without a plugin ecosystem. |
| G6 | **Robustness.** A modular design with module boundaries guarded by contracts. |
| G7 | **Secure by default.** Untrusted content, remote hosts, external programs, and AI agents are treated as hostile. |

### 1.4 Scope of version 1.0

**In scope**

- Core Vim editing: Normal, Insert, Replace, Visual (character, line, block), and Command-line
  modes; counts, operators, motions, text objects; registers; dot repeat; macros; marks and
  jump lists; undo tree.
- Ex commands with ranges, including `:s`, `:g`, `:normal`, `:sort`, filters, and options.
- Windows, tab pages, buffers; Vimdiff mode.
- Syntax highlighting with tree-sitter; themes.
- File tree sidebar and fuzzy finder.
- Quickfix and location lists, `:grep`, `:make`.
- Persistent state: persistent undo, registers, marks, and history across sessions.
- LSP client: diagnostics, completion, hover, navigation, rename, code actions, formatting.
- Git: status, change signs, hunk preview/navigation/reset, current-line blame.
- Remote editing over SSH; devcontainer attach and start.
- AI agent pane as an ACP client.
- Crash recovery with an edit journal, atomic saves, external-change detection.
- Byte-exact editing of binary files with the `binary` option (`guru -b`).

**Deferred beyond 1.0**

| Feature | Notes |
|---------|-------|
| Folding | Diff mode collapses unchanged regions without general folding (see [§13](#13-diff-mode)). |
| Hex editing mode (`AGENTS.md` §2.3) | 1.0 makes binary files safe to edit with the `binary` option ([§5.6](#56-loading-and-saving-files)); the hex view and editing mode build on it in a 1.x release. |
| Embedded terminal (`:terminal`) | Requires a terminal-emulator component. |
| Plugin or scripting system | Internal command, event, and service APIs are kept clean so one can be added later. |
| Git staging and committing | 1.0 shows status and hunks; commits are made from a shell. |
| Spell checking, abbreviations, digraphs | Candidates for 1.x. |
| LSP semantic tokens, inlay hints, code lens, call hierarchy | Candidates for 1.x. |
| tree-sitter text objects and indentation queries | Candidates for 1.x. |
| EditorConfig support | Candidate for 1.x. |
| Windows as a host platform; non-POSIX remote hosts | Not planned for 1.x. |

**Permanently out of scope**

- Vimscript, Vim's regular expression dialect, and Vim plugin compatibility.

### 1.5 Terminology

| Term | Meaning |
|------|---------|
| Buffer | In-memory text, usually backed by a file. |
| Window | A view onto a buffer, with its own cursor and scroll position. |
| Tab page | A collection of windows arranged in a split layout. |
| Panel | A sidebar region (file tree, agent pane) shown alongside the tab page's windows. |
| Environment | Where files live and processes run: the local machine, an SSH host, or a container. |
| Location | A pair of an environment and an absolute path within it. |
| Revision | A per-buffer counter that increases with every change to the buffer's text. |
| Snapshot | An immutable, cheaply cloned copy of a buffer's text at a revision. |
| Transaction | A set of edits applied atomically to a buffer; the unit of change tracking. |
| Effect | A request from the editor core for the outside world to do something (read a file, notify a language server). |
| Service | A long-running async task that performs effects and reports results (LSP, Git, ACP, environments). |
| Core | The pure, synchronous part of the editor: text, editing engine, ex commands, layout model. |
| ACP | Agent Client Protocol: JSON-RPC over stdio between an editor (client) and an AI agent. |

---

## 2. Decision Summary

**Decided** items were confirmed by the maintainer (in `AGENTS.md` or during design reviews
on 2026-12-13, 2026-12-14, and 2026-12-16). **Proposed** items are recommendations made by this
document; they stand unless changed during review. Items still needing a decision are listed in
[§27](#27-open-questions).

| # | Area | Decision | Status |
|---|------|----------|--------|
| D1 | Async runtime | `tokio` | Decided |
| D2 | Terminal UI | `ratatui` with the crossterm backend | Decided |
| D3 | Regular expressions | `fancy-regex`, Perl-compatible subset only; `^`/`$` match at every line; `crlf(false)` on buffer text (D32); fancy-regex replacement syntax | Decided |
| D4 | Error types | `thiserror` | Decided |
| D5 | Module contracts | `contracts` crate (Design by Contract) | Decided |
| D6 | Platforms | Linux and macOS | Decided |
| D7 | Text buffer | `ropey` 1.6 rope | Decided |
| D8 | Syntax highlighting | tree-sitter | Decided |
| D9 | Process model | Single process; the core stays UI-independent | Decided |
| D10 | Configuration | TOML file | Decided |
| D11 | Plugins | None in 1.0; internal seams kept | Decided |
| D12 | SSH transport | System OpenSSH through the `openssh` crate, file I/O over SFTP | Decided |
| D13 | Devcontainers | Attach to running containers; start them with the `devcontainer` CLI | Decided |
| D14 | AI agents | ACP client only; agents supply models, auth, and tools; the protocol's types from `agent-client-protocol-schema`, carried by guru's own JSON-RPC transport with limits on every message | Decided (transport: M8) |
| D15 | Git scope | Status, change signs, hunks, current-line blame | Decided |
| D16 | File browser | Tree sidebar plus fuzzy finder | Decided |
| D17 | Extra Vim features in 1.0 | Quickfix/`:grep`/`:make`; persistent state | Decided |
| D18 | Git access | Run the `git` CLI inside the buffer's environment, in trusted projects only | Decided (M6) |
| D19 | LSP transport | `lsp-types` with guru's own JSON-RPC transport (`crate::lsp`), limits on every message; UTF-8 position encoding preferred | Decided (M5) |
| D20 | Grammars | Compiled into the binary, selected by Cargo features | Decided (M3) |
| D21 | Fuzzy matching | `nucleo` | Decided (M3) |
| D22 | Diff algorithm | `imara-diff` (histogram by default, a deviation from Vim's `myers`) | Decided (M6) |
| D23 | Clipboard | `arboard`, with OSC 52 for remote terminal sessions | Decided |
| D24 | Where agents run | In the same environment as the project, with the project root as working directory | Decided (M8) |
| D25 | Agent edits | Applied to the buffer and saved to disk once permitted; rejecting a turn restores buffer and disk from the pre-turn snapshot | Decided |
| D26 | Crash recovery | Per-buffer snapshot plus append-only edit journal, outside the edited file's directory | Decided |
| D27 | Option defaults | Vim semantics with modernized defaults (as Neovim chose), including `mouse=nvi` | Proposed (`mouse=nvi` decided) |
| D28 | guru-specific commands | Capitalized ex commands with subcommands (`:Lsp restart`, `:Git blame`) | Proposed |
| D29 | Project trust | One trust decision per project root gates language servers and project config; config approval is tied to the file's content hash | Decided |
| D30 | `:make` error formats | Regex patterns with named groups instead of Vim's `errorformat`, with optional continuation patterns for messages on several lines | Decided (M4) |
| D31 | Crate layout | One library crate plus a thin binary, per `AGENTS.md` §3 | Decided (M3, Q9) |
| D32 | Line endings in memory | LF is the only line break in buffer text; CRLF files get their CRs back on write; a stray `\r` is ordinary text | Decided |
| D33 | Binary files and hex mode | `binary` option in 1.0; hex editing mode in a 1.x release | Decided |
| D34 | Contracts in release builds | `contracts` is declared with `override_debug`: contracts panic in debug and test builds and are compiled out of every release build, however it is built; boundaries that could crash or corrupt data check in their bodies and fail safely | Decided (`AGENTS.md` §7.1) |
| D35 | Effect dispatch | The event loop never awaits a service: `watch` channels for latest-wins work, `try_send` with overflow policies for ordered streams | Proposed |
| D36 | Search execution | Searches that are part of a command run synchronously in the core; previews and counts run in background workers | Proposed |
| D37 | Stable hashing | BLAKE3 (`blake3` crate) for content fingerprints and persistent file names | Decided |
| D38 | Sensitive paths | A skip list (temporary and shared-memory directories) for undo files and history; recovery data for those paths stays in the runtime directory | Decided |
| D39 | Container engine | Podman by default; Docker configurable | Decided |
| D40 | Terminal multiplexers | Zellij is the primary multiplexer; tmux is also supported (OSC 52 clipboard output, [§6.5](#65-registers-and-clipboard)) | Decided |
| D41 | Matches spanning lines | A match that starts in a substitution's range may extend at most a bounded look-ahead (default 64 MiB) past it; the search cache is kept current in place and has a total memory limit | Decided |

---

## 3. Requirements

### 3.1 Functional requirements

| ID | Requirement |
|----|-------------|
| **Editing** | |
| FR-ED-1 | Normal, Insert, Replace, Visual (char/line/block), Operator-pending, and Command-line modes with Vim semantics. |
| FR-ED-2 | Operator/motion/text-object grammar with counts and registers, including Vim's motion-type rules (exclusive, inclusive, linewise, blockwise, and forced types). |
| FR-ED-3 | Registers: unnamed, numbered, named (with append), small delete, read-only, last search, black hole, and clipboard registers. |
| FR-ED-4 | Dot repeat; macro recording and playback; `:normal`. |
| FR-ED-5 | Undo tree with `u`, `<C-r>`, `U`, `g-`, `g+`, `:undolist`, `:earlier`, `:later`, and persistence across sessions. |
| FR-ED-6 | Marks (local, global, special), jump list, change list. |
| FR-ED-7 | Key mappings per mode, recursive and non-recursive, with timeouts. |
| **Ex commands** | |
| FR-EX-1 | Ex command line with ranges, `!` variants, `\|` chaining, history, and completion. |
| FR-EX-2 | Search (`/`, `?`, `n`, `N`, `*`, `#`) with incremental search and match highlighting. |
| FR-EX-3 | `:s`, `:g`, `:v`, `:sort`, `:normal`, filters (`:{range}!`), `:r !`, `:w !`. |
| FR-EX-4 | Options with `:set`, `:setlocal`, `:setglobal` and Vim value syntax. |
| **Files** | |
| FR-FI-1 | Open, edit, and save UTF-8 and other encodings; preserve line endings, BOM, and final newline. |
| FR-FI-2 | Atomic saves that preserve permissions; detect external changes and write conflicts. |
| FR-FI-3 | Crash recovery for every modified buffer, backed by an edit journal. |
| FR-FI-4 | Byte-exact editing of binary files (`binary` option). |
| **Layout** | |
| FR-LA-1 | Horizontal and vertical splits, tab pages, buffer list, alternate file. |
| FR-LA-2 | Status line, tab line, command line, message history. |
| FR-LA-3 | Diff mode for 2 to 4 buffers with diff navigation and `:diffget`/`:diffput`. |
| **Navigation** | |
| FR-NV-1 | File tree sidebar with Git status and file operations. |
| FR-NV-2 | Fuzzy finder for files, buffers, recent files, live grep, symbols, and commands. |
| FR-NV-3 | Quickfix and location lists; `:grep`, `:make`, LSP results feed them. |
| **Languages** | |
| FR-LG-1 | Language detection and tree-sitter highlighting with injections. |
| FR-LG-2 | LSP: diagnostics, completion, hover, signature help, go-to (definition, declaration, type, implementation), references, rename, code actions, formatting, document and workspace symbols. |
| **Git** | |
| FR-GT-1 | File status in the tree and status line; branch with ahead/behind counts. |
| FR-GT-2 | Change signs; hunk navigation, preview, and reset; current-line blame; diff against the index. |
| **Environments** | |
| FR-EN-1 | Open files on SSH hosts with full feature support (LSP, Git, grep, agents run remotely). |
| FR-EN-2 | Attach to running devcontainers; start devcontainers via the `devcontainer` CLI. |
| **AI agents** | |
| FR-AI-1 | Chat with ACP agents in a side pane; preset configurations for Google Antigravity and Claude. |
| FR-AI-2 | Agents read buffers (including unsaved changes); their edits are saved once permitted, can be reviewed in diff mode, and can be rejected, restoring buffer and disk; commands run only with permission. |
| **Persistence** | |
| FR-PS-1 | Persist undo history, registers, marks, last cursor positions, command and search history, and recent files. |

### 3.2 Non-functional requirements

| ID | Category | Requirement |
|----|----------|-------------|
| NFR-1 | Latency | Keystroke-to-frame time under 16 ms at the 99th percentile for files up to 1 million lines, excluding background work. |
| NFR-2 | Startup | First frame within 100 ms when opening a local file of 10,000 lines (no LSP wait). |
| NFR-3 | Large files | Open a 100 MiB local file within 2 seconds and remain editable; highlighting degrades gracefully. |
| NFR-4 | Memory | Base memory under 50 MiB; per-buffer overhead roughly proportional to text size (rope plus undo). |
| NFR-5 | Reliability | No loss of committed edits on panic, SIGTERM, SIGHUP, terminal loss, or network loss. On SIGKILL, at most the edits of the last few milliseconds not yet handed to the journal writer; on power loss or an OS crash, at most the edits since the last journal `fsync` (default 1 second). |
| NFR-6 | Round trip | Opening and saving an unmodified file produces byte-identical output (subject to `fixendofline`, which the `binary` option turns off; see [§5.6](#56-loading-and-saving-files)). |
| NFR-7 | Security | See [§21](#21-security-model). |
| NFR-8 | Portability | Linux (x86-64, aarch64) and macOS (aarch64, x86-64) hosts; POSIX remote hosts. |
| NFR-9 | Terminals | Works in any terminal with 16 colors; uses true color, Kitty keyboard protocol, and focus events when available. |
| NFR-10 | Privacy | No telemetry. Network access only to hosts the user opens and services the user configures (agents, language servers). |
| NFR-11 | Maintainability | All checks in `AGENTS.md` §15 pass; modules are independently testable. |

The latency, startup, and memory numbers are proposed targets, to be validated with benchmarks
during M1 to M3 ([§25](#25-roadmap)).

---

## 4. Architecture

### 4.1 System context

```mermaid
flowchart LR
    user([User]) <--> term[Terminal emulator]
    term <--> guru[guru process]
    guru <--> lfs[(Local file system)]
    guru <-->|ssh mux + SFTP| ssh[SSH hosts]
    guru <-->|podman or docker exec| ctr[Containers]
    guru <-->|devcontainer CLI| dcli[devcontainer up]
    guru <-->|JSON-RPC over stdio| lsp[Language servers]
    guru <-->|CLI| git[git]
    guru <-->|ACP over stdio| agents["ACP agents (agy acp, claude-agent-acp)"]
    agents <--> providers[(Model providers)]
```

Language servers, `git`, grep/make jobs, and ACP agents are child processes. Each runs in the
environment of the project it serves: locally, on the SSH host (through the multiplexed SSH
connection), or inside the container (through `podman exec`, or `docker exec` with the Docker
engine).

### 4.2 Layers

```mermaid
flowchart TB
    subgraph app_layer ["app: wiring and event loop"]
      evloop[Event loop]
    end
    subgraph ui_layer ["ui: ratatui"]
      render[Rendering]
      decode[Input decoding]
    end
    subgraph core_layer ["core: pure, synchronous editor logic"]
      text[Text and undo] --- edit[Editing engine]
      edit --- ex[Ex commands]
      ex --- layout[Layout model]
    end
    subgraph services_layer ["services: async tasks that own I/O"]
      env[Environments] --- lspS[LSP]
      lspS --- gitS[Git]
      gitS --- acpS[ACP]
      acpS --- jobs[Jobs]
      jobs --- workers[Syntax, search, diff, and picker workers]
    end
    evloop --> core_layer
    evloop --> ui_layer
    evloop --> services_layer
    ui_layer --> core_layer
```

| Layer | Contents | May depend on | Must not depend on |
|-------|----------|---------------|--------------------|
| `core` | Text model, undo, marks, registers, editing engine, keymaps, ex commands, search logic, layout model, options, quickfix model, diff model | Pure crates (`ropey`, `fancy-regex`, `unicode-*`, `imara-diff`) | `tokio`, `ratatui`, any I/O |
| `ui` | Terminal setup/teardown, input decoding, widgets, rendering | `core`, `ratatui` | `services` |
| `services` | Environments, file loading/saving, LSP, Git, ACP, jobs, background workers, persistence | `core` types, `tokio`, protocol crates | `ui` |
| `app` | Event loop, effect dispatch, startup and shutdown | Everything | |

This follows `AGENTS.md` §8.2: the core is pure and testable without a terminal; side effects
sit behind traits; services communicate with typed messages; input decoding is separate from
command execution. Keeping the core free of terminal types also keeps a future client/server
split possible (D9).

### 4.3 Event loop and state ownership

A single `Editor` value owns all editor state and lives on the main task. Nothing else mutates
it. Services and workers own their own state and talk to the editor only through messages.

```rust
/// Everything that can wake the main loop.
#[derive(Debug)]
pub enum Event {
    /// Keys, paste, resize, focus, and mouse events from the terminal.
    Terminal(TerminalEvent),
    /// Replies and notifications from services and workers.
    Service(ServiceMessage),
    /// A timer fired: key-mapping timeout, idle timer, or a debounce.
    Timer(TimerId),
    /// A termination signal was received.
    Shutdown(ShutdownReason),
}

/// A request from the core for the outside world to act.
#[derive(Debug)]
pub enum Effect {
    LoadFile { buffer: BufferId, location: Location },
    SaveFile { buffer: BufferId, snapshot: Snapshot, options: SaveOptions },
    Lsp(LspRequest),
    Git(GitRequest),
    Agent(AgentRequest),
    RunJob(JobSpec),
    Syntax(SyntaxRequest),
    Search(SearchRequest),
    SetTimer { id: TimerId, after: std::time::Duration },
    // ...
}
```

The loop:

1. Waits with `tokio::select!` on the terminal input channel (fed by the input task below),
   the service message channel, timers, and signals.
2. Drains the events that are already available, within a time budget, so a burst of keys or
   messages is handled as one batch without starving terminal input.
3. Feeds each event to the core, which mutates `Editor` and returns a list of `Effect`s.
4. Dispatches the effects without ever waiting on a service
   ([§4.7](#47-dispatch-and-backpressure)).
5. Publishes snapshots of modified buffers to the recovery registry
   ([§5.7](#57-crash-recovery)).
6. Renders one frame if anything visible changed.

**Terminal input task.** A dedicated task owns crossterm's `EventStream` and forwards
terminal events to the loop. When it reads `<C-c>`, it also sets a shared interrupt flag
immediately, so a long-running command can stop before the loop sees the event
([§4.8](#48-long-running-commands-and-interrupts)). Before guru hands the terminal to another
program, the loop stops this task ([§8.5](#85-terminal-features)).

```mermaid
sequenceDiagram
    participant T as Terminal
    participant L as Event loop
    participant C as Core (Editor)
    participant S as Services
    participant U as UI
    T->>L: Key event "x"
    L->>C: handle(Event::Terminal)
    C->>C: decode keys, run command, apply transaction
    C-->>L: effects [Lsp didChange, Syntax reparse, Git hunks]
    L->>S: dispatch effects
    L->>U: render(&Editor)
    U->>T: draw frame
    S-->>L: ServiceMessage (new syntax tree, rev 42)
    L->>C: handle(Event::Service)
    L->>U: render(&Editor)
```

### 4.4 Snapshots and revisions

- Every buffer has a `Revision` that increases with each applied transaction.
- `ropey::Rope` clones in O(1) and shares structure, so background work receives a
  `Snapshot { buffer, revision, text: Rope }` rather than a lock.
- Every background result carries the revision it was computed for. When it arrives, the core
  applies it only if it is still meaningful for the current revision (for example, a syntax
  tree can be edited forward; a stale completion list is dropped).
- Long-running work (search, parsing, diffing, fuzzy matching) is cancellable; a newer request
  of the same kind cancels the older one ("latest wins").

### 4.5 Module map

| Module | Layer | Responsibility |
|--------|-------|----------------|
| `app` | app | Event loop, effect dispatch, terminal input task, recovery registry, startup, shutdown, signal handling |
| `core::text` | core | Rope wrapper, coordinate newtypes, edits, transactions, change sets |
| `core::location` | core | Environment ids, environment paths, and locations: plain data that the core and services share |
| `core::clock` | core | The `Clock` trait through which the core reads time, and a manual clock for tests |
| `core::undo` | core | Undo tree and its serialization model |
| `core::marks` | core | Marks, jump list, change list, position mapping through edits |
| `core::registers` | core | Register store and register semantics |
| `core::edit` | core | Modes, command grammar, motions, text objects, operators, insert mode, dot repeat, macros |
| `core::keymap` | core | Key notation, mapping tries, timeout handling |
| `core::ex` | core | Ex parser, ranges, command registry, command implementations |
| `core::search` | core | Pattern validation (Perl subset), compilation, substitution logic |
| `core::options` | core | Option registry, scopes, `:set` parsing |
| `core::layout` | core | Tab pages, split trees, windows, panels |
| `core::quickfix` | core | Quickfix and location list models |
| `core::diff` | core | Diff model and diff-mode navigation |
| `env` | services | `Environment` trait; local, SSH, and container implementations |
| `files` | services | Loading, decoding, encoding, saving, external change detection, recovery snapshots and edit journals |
| `syntax` | services | Language registry, tree-sitter worker, highlight queries |
| `lsp` | services | Language server lifecycle, document sync, requests |
| `git` | services | Repository detection, status, hunks, blame |
| `acp` | services | ACP client, agent processes, session handling |
| `jobs` | services | External commands: `:grep`, `:make`, filters, `:!` |
| `picker` | services | Fuzzy finder sources and the matcher worker |
| `tree` | services | File tree loading and file operations |
| `persist` | services | Persistent state and undo files |
| `config` | services | Configuration loading, validation, project trust |
| `ui` | ui | Terminal lifecycle, input decoding, rendering, widgets, themes |

### 4.6 Startup and shutdown

**Startup**

1. Parse command-line arguments with `clap` (`guru [options] [files...]`, `-d` diff mode,
   `-R` read-only, `-o`/`-O`/`-p` splits/tabs, `+{N}` and `+/{pattern}`, `-r` recovery list,
   `--clean` to skip configuration).
2. Initialize logging ([§19](#19-logging-and-diagnostics)).
3. Load configuration. Errors do not abort startup: guru starts with defaults for the invalid
   parts and shows the errors after the first frame.
4. Install guru's panic hook, which writes final recovery snapshots from the recovery
   registry ([§5.7](#57-crash-recovery)) and a crash log, then call `ratatui::try_init()`,
   which adds its own hook that restores the terminal (`AGENTS.md` §8.4).
5. Start services lazily: open the requested files, draw the first frame, then start Git
   status, language servers, and other services in the background.

**Shutdown**

- `:q` refuses to quit with unsaved changes (Vim's E37/E162); `:q!` and `:qa!` discard them.
- On exit, guru sends LSP `shutdown`/`exit` (bounded wait), stops agent processes, flushes
  persistent state, removes the recovery data of saved buffers, and restores the terminal.
- On SIGTERM or SIGHUP, guru flushes the edit journals and writes recovery snapshots for all
  modified buffers before exiting (Vim preserves swap files on SIGHUP). The signal task does
  this from the recovery registry if the event loop is busy.
- `<C-z>` suspends: hand the terminal over as in [§8.5](#85-terminal-features), stop the
  process with SIGTSTP (via the `nix` crate's safe `raise`), and take the terminal back on
  SIGCONT.

### 4.7 Dispatch and backpressure

The event loop never waits on a service (D35). If it awaited space in a full channel while
that service was waiting to send a message back to the loop, both would stop, and the UI with
them.

| Kind of work | Channel | When the service falls behind |
|--------------|---------|-------------------------------|
| Latest-wins work: syntax reparse, incremental-search preview, match counting, Git hunk diff, diff-mode recompute, picker query | `tokio::sync::watch`, one slot per worker or buffer | Older requests are overwritten; only the newest is processed. |
| Ordered notifications: LSP `didOpen`/`didChange`/`didClose`, journal records | Bounded `mpsc`, sent with `try_send` | LSP: queued incremental changes are dropped and the document is marked for a full-text `didChange` once the queue drains. Journal: the buffer is marked for a fresh snapshot ([§5.7](#57-crash-recovery)). |
| User-initiated requests: hover, completion, rename, agent prompts, jobs | Bounded `mpsc`, sent with `try_send` | The command fails with a "busy" message; nothing blocks. |

Services send their results back over one bounded channel and may wait on it, because the
loop always drains it. The loop handles a budgeted number of service messages per iteration so
that terminal input stays responsive.

### 4.8 Long-running commands and interrupts

Some commands can run for a long time inside the synchronous core: macros with large counts
(`1000@q`), `:g` and `:normal` over many lines, `:s` over a large range, and searches in very
large buffers.

- **Replayed input is time-sliced.** Keys from macros, `:normal`, counted dot repeats, and
  mappings are queued as typeahead. The core consumes typeahead in slices limited by a time
  budget (default 8 ms) and returns to the loop between slices, so the loop can render progress
  and read input.
- **Interrupts.** `<C-c>` sets the shared interrupt flag
  ([§4.3](#43-event-loop-and-state-ownership)). The core checks it between typeahead keys and
  between lines or matches inside `:g`, `:s`, `:normal`, and `:sort`. On interrupt, pending
  typeahead is discarded and the command stops with "Interrupted", keeping the changes made so
  far as one undo step, as Vim does.
- **Single searches** cannot be interrupted inside the regex engine; their cost is bounded by
  one linear scan plus the backtrack limit ([§7.4](#74-search)).

---

## 5. Text Model

### 5.1 Buffers

```rust
/// In-memory text with its file metadata and editing history.
#[derive(Debug)]
pub struct Buffer {
    id: BufferId,
    text: ropey::Rope,
    revision: Revision,
    /// `None` for scratch buffers.
    location: Option<Location>,
    kind: BufferKind,
    file: FileMetadata,
    options: BufferOptions,
    undo: UndoTree,
    marks: BufferMarks,
    language: Option<LanguageId>,
}

/// What a buffer is used for; controls which commands apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferKind {
    File,
    Scratch,
    Help,
    Quickfix,
    AgentTranscript,
    AgentPrompt,
    DiffBase,
}

/// What was learned about the file when it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMetadata {
    encoding: Encoding,
    bom: bool,
    line_ending: LineEnding,
    end_of_line: bool,
    /// Size, modification time, and content hash at the last read or write.
    fingerprint: Option<Fingerprint>,
    read_only: bool,
}
```

Buffers live in a slot map keyed by `BufferId` (generational IDs, so stale IDs are detected).
The buffer's "modified" state is derived from the undo tree: it is modified when the current
undo state differs from the state that was last written.

### 5.2 Coordinates

Mixing coordinate systems is a classic source of editor bugs, so each has its own newtype
(`AGENTS.md` §6.4):

| Type | Meaning | Used by |
|------|---------|---------|
| `ByteIdx` | Byte offset into the buffer | Canonical storage for ranges, marks, cursors; tree-sitter; fancy-regex; LSP UTF-8 |
| `CharIdx` | Unicode scalar index | Boundary with `ropey`'s char-based API only |
| `LineIdx` | Zero-based line index | Internal; ex commands and the UI show one-based numbers |
| `ByteCol` | Byte offset within a line | Positions (`line`, `byte_col`) |
| `DisplayCol` | Screen column after tab expansion and character widths | Rendering, `curswant`, the `\|` motion, block selections |
| `Utf16Col` | UTF-16 code unit offset within a line | LSP servers that do not support UTF-8 positions |

Rules:

- The rope's only line break is `\n` (D32; see [§5.6](#56-loading-and-saving-files)).
- Every `ByteIdx` stored in a cursor, mark, range, or edit lies on a UTF-8 character boundary
  of the text it refers to.
- Cursors and marks always sit on grapheme-cluster boundaries (`unicode-segmentation`).
  Motions move by grapheme cluster where Vim moves by character.
- Display widths come from `unicode-width`; tabs expand to `tabstop`; control characters
  display as `^X` (two columns) and other non-printable characters as `<xx>` hex, so they are
  never sent raw to the terminal (`AGENTS.md` §11).
- Each window keeps `curswant` (the desired display column) for vertical motions, as Vim does.
- In Normal mode the cursor rests on a character (never past the end of a non-empty line); in
  Insert mode it may sit after the last character.

### 5.3 Edits, transactions, and change sets

```rust
/// One replacement of a byte range with new text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    range: std::ops::Range<ByteIdx>,
    replacement: String,
}

/// Edits applied together as one change.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Transaction {
    /// Sorted, non-overlapping, relative to the text before the transaction.
    edits: Vec<Edit>,
    cursor_before: Option<Position>,
    cursor_after: Option<Position>,
}
```

Applying a transaction produces a `ChangeSet` containing:

- the inverse transaction (for undo);
- per-edit change records with start, old end, and new end as both byte offsets and
  (row, byte column) points, which is exactly the shape that tree-sitter's `InputEdit` and LSP
  incremental synchronization need;
- a position-mapping function used to move marks, other windows' cursors, diagnostics, and
  highlights through the edit (with left/right bias).

Contracts guard the boundary:

```rust
use contracts::*;

impl Buffer {
    /// Applies `transaction` and returns the resulting change set.
    ///
    /// # Errors
    ///
    /// Returns [`TextError::MalformedTransaction`] if the edits are unsorted, overlap,
    /// fall outside the buffer, or split a UTF-8 character. The buffer is left unchanged.
    ///
    /// # Panics
    ///
    /// Panics in debug and test builds if the precondition is violated (contract
    /// violation); release builds do not check contracts and return the error instead.
    #[requires(
        transaction.is_well_formed(&self.text),
        "edits are sorted, disjoint, in bounds, and on character boundaries"
    )]
    #[ensures(
        ret.is_ok() -> self.revision > old(self.revision),
        "every applied transaction advances the revision"
    )]
    pub fn apply(&mut self, transaction: Transaction) -> Result<ChangeSet, TextError> {
        if !transaction.is_well_formed(&self.text) {
            return Err(TextError::MalformedTransaction);
        }
        // ...
    }
}
```

`Transaction::is_well_formed` checks that the edits are sorted and disjoint, that every range
lies within the text, and that every range endpoint is a UTF-8 character boundary of the rope.

**Release-resilient boundaries** (D34). Release builds do not check contracts
(`AGENTS.md` §7.1), so execution continues past a violated precondition. A function whose
violated precondition would otherwise panic inside a dependency (such as out-of-range indexing
in `ropey`) or corrupt data repeats the check in its body and fails safely, as `apply` does
above; the error is logged and, where it affects the user, reported ([§20](#20-error-handling)).
This applies only to cheap checks; expensive checks stay in `test_*` contracts.

A transaction that comes from outside the core (an LSP workspace edit, an agent write) is
validated and converted to a `Transaction` first; invalid input becomes an error, never a
contract violation (`AGENTS.md` §7.1).

### 5.4 Undo tree

`guru` implements Vim's undo tree:

- Nodes hold a transaction, its inverse, cursor positions, a sequence number, and a timestamp.
- `u` and `<C-r>` move along the current branch; `g-` and `g+` move chronologically across
  branches; `:undo {N}`, `:undolist`, `:earlier`, and `:later` (with counts, `s`/`m`/`h`/`d`/`f`
  units) are supported.
- `U` (undo all changes on the last changed line) is supported as in Vim.
- **Grouping:** one Normal-mode command is one undo step; an Insert-mode session (from entering
  Insert mode to leaving it) is one step, split by `<C-g>u`; a `:s` or `:g` command is one step;
  an applied agent change set is one step.
- `undolevels` (default 1000) limits history size.

**Persistent undo** (D17): when a file is written, its undo tree is saved to the state
directory ([§18](#18-persistent-state)) together with a BLAKE3 hash of the written content
(D37). When the file is read and the hash matches, the tree is restored; otherwise it is
discarded with a message, as Vim does. `undofile` defaults to on (a deliberate change from
Vim's default), except for files on the persistence skip list ([§18](#18-persistent-state)),
which may hold secrets. Undo files start with a magic number and a format version, so the
format can change later without losing users' history.

As built (M9.1): an undo file is `GURUUNDO`, a four-byte big-endian format version (1), then
JSON holding the location, the hash, and the tree (Q5). It is written by the persistence writer
after each successful write that the buffer did not change meanwhile, and only for a tree with
no pending group; a change the tree cannot record (a negative `undolevels`, an abandoned group,
sequence numbers used up) replaces the history with one origin, so a written tree always leads
to the text. A tree with nothing to undo removes the file, and so does the history of a buffer
that was on the skip list before `:file` renamed it. It is asked for when the file is first
read and is used only if the buffer is still unchanged when it arrives. Before use, the tree is
checked against the text read: links, reachability from the origin, sequence numbers that grow
from parent to child, and every edge replayed in both directions, each recorded inverse
compared with the one its transaction computes (`UndoTree::validate`). A file whose hash does
not match, or that is damaged, is removed with a message (`:help undo-persistence`); a file of
a later version is left for the newer guru. Undo files are 0600 in a 0700 directory that is
never a symbolic link; larger than 256 MiB they are not written, and one that large is removed
when read; `--clean` neither reads nor writes them. Node times are wall-clock time (the
session's start time plus the editor's clock), so `:earlier 10m` and the undo messages' ages
hold across sessions.

### 5.5 Marks, jump list, change list

| Kind | Scope | Persisted |
|------|-------|-----------|
| `a`-`z` | Buffer | Yes, per file |
| `A`-`Z` | Global (location and position) | Yes |
| `0`-`9` | Last positions on exit | Yes |
| `` ` `` `'` `"` `[` `]` `<` `>` `^` `.` | Special, as in Vim | `"` (last position) per file |
| Jump list | Window (100 entries) | Yes |
| Change list | Buffer | Yes |

Marks move with edits through the change set's position mapping. A lowercase mark on a deleted
line is removed, as in Vim.

### 5.6 Loading and saving files

File I/O runs in the `files` service through the buffer's environment
([§10](#10-environments-local-ssh-and-devcontainers)); the core only sees results.

**Decoding**

1. A byte-order mark selects UTF-8, UTF-16LE, or UTF-16BE.
2. Otherwise, valid UTF-8 is read as UTF-8.
3. Otherwise, the file is read as ISO-8859-1 (Latin-1), which maps each byte to one character
   and therefore round-trips any byte sequence exactly (Vim's `fileencodings` fallback). Note:
   `encoding_rs` follows the WHATWG standard, in which the `latin1` label means
   windows-1252, which does not round-trip bytes 0x80-0x9F; the fallback therefore uses a
   direct byte-to-character conversion.
4. `:e ++enc={name}` reads with any encoding supported by `encoding_rs`.

**Line endings** (D32) follow Vim's model. The rope's only line break is `\n`: `ropey` is
built without its default `cr_lines` and `unicode_lines` features, so CR, VT, FF, NEL, U+2028,
and U+2029 are ordinary characters. With
`fileformats=unix,dos`, a file in which every line ends with CRLF gets `fileformat=dos`: its
CRs are removed when reading and restored when writing. Otherwise the buffer uses `unix`, and
any `\r` characters are ordinary text (shown as `^M`) that patterns match with `\r`. Because
no line break in memory is ever `\r\n`, regular expressions always use `crlf(false)`
([§7.4](#74-search)). `endofline` records whether the file ended with a newline;
`fixendofline` (default on, as in Vim) adds one on write.

**Binary files** (D33). The buffer-local `binary` option (`guru -b`, `:set binary`) makes
editing byte-exact, as in Vim: the file is read as ISO-8859-1, line-ending detection is skipped
(`fileformat=unix`), and `fixendofline`, `expandtab`, and `textwidth` are turned off. Unlike
Vim, guru also sets `binary` automatically when the first 8 KiB of a file contain a NUL byte,
and says so in a message, so saving such a file never adds a newline. The hex editing mode
listed in `AGENTS.md` §2.3 builds on this option in a 1.x release.

**Large files** are read in the background as a stream of chunks
([§10.1](#101-the-environment-abstraction)) into a `RopeBuilder`, with a progress indicator in
the window. UTF-8 validation runs incrementally across chunks; if invalid UTF-8 appears after
the start, reading restarts with the ISO-8859-1 fallback. A file larger than
`[files] max_file_size_mib` (default 1024 MiB) is refused before it is read, and a file that
grows past the limit while being read is refused as soon as it does, so that no file can
exhaust memory.

**Which files are read.** Only regular files are read: a directory, FIFO, socket, or device
is refused before it is opened (opening a FIFO would wait for a writer), and checked again on
the open file. As in Vim, of the files named on the command line only the one a window shows
is read at startup; the others are read when they are first shown. A request the file
service's queue cannot take fails at once with a "busy" error for that buffer, which stays
unread rather than waiting for a read that will not happen.

**Read-only files** follow Vim's rule for `readonly`: a file is read-only if it has no write
permission bits (which also covers root, whom the system lets write any file), or if
`access(2)` denies the user write access, for example because of ownership, an ACL, or a
read-only file system.

**Saving** (`AGENTS.md` §11, "Write files safely"):

1. Encode the snapshot with the buffer's encoding, BOM, and line endings, chunk by chunk
   from the rope, and stream it to the environment without building one contiguous copy.
2. Write to a temporary file in the same directory, `fsync` it, apply the original file's
   permissions (and owner where permitted), and rename it over the original.
3. If the file has multiple hard links, or the directory is not writable, write in place
   instead, keeping a copy of the original in the state directory until the write succeeds
   (Vim's `backupcopy=auto` behavior).
4. Symbolic links are preserved: the link target is written.
5. Over SFTP, the rename uses OpenSSH's POSIX rename extension so it replaces the target
   atomically.

**External changes** are detected by comparing the stored fingerprint (size, modification time,
and a BLAKE3 content hash for files under a size limit) with the file on disk:

- before every write: if the file changed since it was read, the write fails with Vim's
  warning, and `:w!` overrides it;
- when the terminal regains focus, when entering a buffer, after shell commands, and through
  local file watching (`notify`) for open files;
- with `autoread` (default on), unmodified buffers reload silently; modified buffers prompt.

### 5.7 Crash recovery

`guru` keeps recovery data for every modified buffer that has a file name (D26): a snapshot plus
an append-only journal of the edits made since the snapshot. The data is written from the
buffer's first change, not when the file is opened.

- **Where:** `$XDG_STATE_HOME/guru/recovery/<id>/`, where `<id>` is the BLAKE3 hash of the
  location (D37), with mode 0700 for directories and 0600 for files, also for remote buffers
  (which are recovered locally). Files are opened without following symbolic links. Vim puts
  swap files next to the edited file; guru keeps repositories and remote hosts clean instead.
  Paths on the persistence skip list ([§18](#18-persistent-state)) keep their recovery data in
  `$XDG_RUNTIME_DIR/guru/recovery/` instead, which is private to the user and cleared on
  reboot, so secrets edited in `/tmp` or `/dev/shm` never reach persistent storage. The file
  service checks each file it reads or writes against the skip list (as given and in canonical
  form) and tells the core before the result, so the core knows before any of the file's text
  is journaled. Where no runtime directory exists (macOS), recovery is off for those paths, and
  a message says so once.
- **Ownership:** the instance that edits a buffer holds an advisory lock (`flock`) on the `lock`
  file of its recovery directory. The kernel releases it when the process dies, even by
  SIGKILL, so a reused process ID never makes abandoned data look owned (G8). A lock taken on a
  lock file that its owner removed meanwhile is retried.
- **Snapshot:** one line of JSON (format version, location, fingerprint of the file as read,
  owning process ID and host name, the sequence number of the last transaction included, and
  the text's length and BLAKE3 sum), then the text byte for byte, streamed from the rope's
  chunks into a temporary file that is synced and renamed into place.
- **Journal:** after each event, the core emits one journal record per transaction (sequence
  number, edits as byte ranges, checksum) to the journal writer, one batch per buffer. The
  writer is a thread of its own, because `write(2)`, `fsync`, and `flock` block; it appends
  each batch with one `write(2)` as soon as it arrives and calls `fsync` after one second
  without requests (`files.journal_sync_ms`, default 1000). A killed process therefore loses at
  most the records not yet handed to the writer (milliseconds); power loss loses at most the
  time since the last `fsync`. Records are newline-delimited JSON; each record's checksum
  covers its own bytes.
- **Compaction:** when a journal reaches 1 MiB or 10,000 records (Q14), after an overflow
  ([§4.7](#47-dispatch-and-backpressure)), after the file was read or written again (its
  fingerprint changed), or after a failed write, the writer writes a new snapshot from the
  batch's rope clone and empties the journal. Replay skips records the snapshot already
  includes, so a crash between the two steps loses nothing.
- **Failures:** if a write, `fsync`, or compaction fails, or another instance holds the lock,
  the buffer is marked `[unprotected]` in its status line and a warning appears, repeated at
  most once a minute, until a write succeeds again.
- **Recovery registry:** after every event batch, the loop publishes an O(1) snapshot clone
  and the journal sequence number of each modified buffer into a `RecoveryRegistry`
  (`Arc<std::sync::Mutex<...>>`), skipping the publish rather than waiting if the lock is held.
  The panic hook and the signal task cannot reach the `Editor` on the main task; they call
  `try_lock` on the registry (taking the data from a poisoned lock, and skipping the snapshots
  when the lock is held) and write final snapshots from it. After any exit other than a normal
  quit, shutdown writes them as well, once the writer has stopped, so they are written even when
  the loop ended (the terminal went away) before the signal task saw the signal. The writer
  renames a compacted snapshot under the same lock and never replaces a newer final snapshot.
- **Removal:** of this session's data on save, on discarding changes (`:e!`, or unloading a
  buffer when `hidden` is off), and on a normal quit. Data left by another session stays until
  the buffer's first change replaces it or the user deletes it.
- **On open:** if recovery data exists for the location:
  - and another instance holds its lock, guru reports that the file is being edited by another
    `guru` instance (E325) and offers: open read-only, edit anyway, or quit;
  - otherwise guru takes the lock, replays the journal onto the snapshot, stopping at the first
    record that is torn, fails its checksum, is out of sequence, or does not fit the text, and
    offers: open without recovering (the default), recover (one undo step), or delete the
    recovery data. The question states whether the replay was complete or how many records and
    bytes were lost, and warns when the file on disk no longer matches the snapshot's
    fingerprint. A fourth choice, "Show differences", opens the recovered text in a read-only
    `DiffBase` buffer beside the file, in diff mode, and keeps the data as the first does.
- `guru -r` lists recovery data; `guru -r {file}` and `:recover` restore it without asking
  (`:help :recover`).

---

## 6. Editing Engine

### 6.1 Modes

```mermaid
stateDiagram-v2
    [*] --> Normal
    Normal --> Insert: i a o I A O c s S C
    Normal --> Replace: R
    Normal --> Visual: v V Ctrl-V
    Normal --> OperatorPending: d c y > < = g~ gu gU gq !
    Normal --> CommandLine: colon slash question-mark
    OperatorPending --> Normal: motion / text object / Esc
    OperatorPending --> Insert: c + motion
    Visual --> Normal: Esc / operator
    Visual --> Insert: c s I A (block)
    Visual --> CommandLine: colon
    Insert --> Normal: Esc / Ctrl-C
    Insert --> InsertNormal: Ctrl-O
    InsertNormal --> Insert: after one command
    Replace --> Normal: Esc
    CommandLine --> Normal: Enter / Esc
```

```rust
/// The editor's current mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Normal,
    Insert,
    Replace,
    Visual(VisualKind),
    CommandLine(CommandLineKind),
    /// Insert mode suspended for one Normal-mode command (`<C-o>`).
    InsertNormal,
}
```

Operator-pending is a state of the command parser rather than a separate mode value.

### 6.2 Input pipeline

```mermaid
flowchart LR
    ct[crossterm Event] --> dec["ui: decode to KeyInput"]
    dec --> map["core::keymap: mapping trie"]
    map -- "complete mapping or no match" --> keys[resolved keys]
    map -- "ambiguous prefix" --> timer[wait timeoutlen]
    timer --> keys
    keys --> parser[command parser for current mode]
    parser --> cmd[Command value]
    cmd --> exec["execute: transactions, cursor moves, effects"]
```

- **Decoding.** crossterm key events become `KeyInput` values in Vim key notation
  (`<C-w>`, `<S-Tab>`, `<M-x>`, `<F5>`). When the terminal supports it, guru enables the Kitty
  keyboard enhancement flags so that keys such as `<C-i>` and `<Tab>`, or `<C-m>` and
  `<CR>`, can be told apart.
- **Paste.** Bracketed paste arrives as one event and is inserted as a single undo step without
  triggering mappings or auto-indent.
- **Mappings.** Each mode has a trie of mappings (configuration plus `:map` commands), kept
  as a sorted map from left-hand side to mapping, in which the mappings that start with some
  keys follow those keys. An ambiguous prefix waits `timeoutlen` (default 1000 ms) when
  `timeout` is set, and indefinitely otherwise. Configuration mappings are non-recursive
  unless marked `remap = true`; `:map` and `:noremap` behave as in Vim. Recursion stops at
  `maxmapdepth` (1000, Vim's E223). A mapping's right-hand side is either a key sequence or a
  named action from a registry that features fill in (`config.edit` and `config.reload` now;
  `picker.files` and others later). Keys are compared simplified, as Vim compares them on a
  terminal without keyboard enhancements (`<C-i>` is `<Tab>`), and keys that complete a
  command (the character after `f`, a register name, a key after `<C-v>`) are never mapped.
- **Recording.** Macro recording captures keys as typed (before mappings), as Vim does.

### 6.3 Command grammar

The Normal-mode parser is an explicit state machine that accumulates
`["x][count]operator[count](motion | text-object)` and produces a typed command:

```rust
/// A fully parsed Normal-mode command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NormalCommand {
    /// Move the cursor.
    Motion { motion: Motion, count: Count },
    /// Apply an operator to a motion, a text object, or whole lines (`dd`, `cc`).
    Operator {
        operator: Operator,
        register: Option<RegisterName>,
        target: Target,
        forced: Option<MotionKind>,
    },
    /// Commands that act directly (`x`, `p`, `J`, `r{char}`, `~`, `.`, `u`, ...).
    Action { action: Action, count: Count, register: Option<RegisterName> },
    /// Enter Insert, Replace, Visual, or Command-line mode.
    EnterMode { mode: Mode, count: Count },
}
```

Rules that must match Vim exactly, each with dedicated tests:

- counts multiply (`2d3w` deletes six words);
- motion types: exclusive, inclusive, linewise, blockwise, and the forced types `v`, `V`, and
  `<C-v>` after an operator;
- the special cases in `:help exclusive-linewise`, `cw` acting like `ce` on a non-blank, and
  `dw` on the last word of a line;
- operators on failed motions do nothing and abort a running macro.

### 6.4 Command catalog

**Motions**

| Group | Commands |
|-------|----------|
| Left/right | `h` `l` `0` `^` `$` `g_` `\|` `f` `F` `t` `T` `;` `,` `<BS>` `<Space>` |
| Up/down | `j` `k` `gj` `gk` `+` `-` `_` `G` `gg` `{count}%` `<CR>` |
| Words | `w` `b` `e` `ge` `W` `B` `E` `gE` |
| Text structure | `(` `)` `{` `}` `[[` `]]` `[]` `][` |
| Search | `/` `?` `n` `N` `*` `#` `g*` `g#` `gd` `gD` |
| Marks and jumps | `` ` `` (backtick) `'` ``` `` ``` (double backtick) `''` `<C-o>` `<C-i>` `g;` `g,` |
| Screen | `H` `M` `L` |
| Matching | `%`, `[(` `[{` `])` `]}` |

**Scrolling:** `<C-e>` `<C-y>` `<C-d>` `<C-u>` `<C-f>` `<C-b>` `zt` `zz` `zb` `z<CR>` `z.`
`z-` `zh` `zl` `zs` `ze`.

**Text objects:** `iw` `aw` `iW` `aW` `is` `as` `ip` `ap`, the bracket objects `i(` `a(`
`ib` `ab` `i[` `a[` `i{` `a{` `iB` `aB` `i<` `a<`, tags `it` `at`, and quotes `i"` `a"`
`i'` `a'` `` i` `` `` a` ``.

**Operators:** `d` `c` `y` `<` `>` `=` `g~` `gu` `gU` `g?` `gq` `gw` `!`. The `=` operator
uses LSP range formatting when available, else `equalprg`, else auto-indent. `gq` uses
`formatprg` when set, else `textwidth`-based formatting.

**Other Normal-mode commands:** `x` `X` `s` `S` `r` `R` `J` `gJ` `p` `P` `gp` `gP` `]p` `[p`
`~` `.` `u` `<C-r>` `U` `<C-a>` `<C-x>` (with `nrformats`), `q` `@` `@@` `&` `g&` `gi` `gv`
`ga` `g8` `<C-g>` `<C-^>` `ZZ` `ZQ` `K`.

**Insert mode:** `<C-r>{register}` (and `<C-r><C-r>`, `<C-r><C-o>`), `<C-w>` `<C-u>` `<C-h>`
`<C-t>` `<C-d>` `<C-o>` `<C-v>` `<C-a>` `<C-@>` `<C-e>` `<C-y>` `<C-n>` `<C-p>` (keyword
completion), `<C-x><C-o>` (LSP completion), `<C-x><C-f>` (file names), `<C-g>u`, `<Insert>`.

**Visual mode:** `o` `O` `gv` `I` `A` (block), `c` `s` `r` `J` `u` `U` `~` `>` `<` `p`, `$`
in block mode, and `:` (inserts `'<,'>`).

**Blockwise edits across tabs and wide characters.** Block selections are defined in
display columns, so a block edge can fall inside a tab or a double-width character. Blockwise
`I`, `A`, `c`, `d`, `r`, `<`, and `>` follow Vim's behavior for these cases (`:help v_b_I`,
`:help v_b_A`, `:help blockwise-operators`): a tab that straddles an edge is split into
spaces, and text is padded with spaces where needed. No edit ever splits a multi-byte
character, and every such case is covered by Vim differential tests
([§23](#23-testing-strategy)).

### 6.5 Registers and clipboard

| Register | Meaning |
|----------|---------|
| `"` | Unnamed: last delete or yank |
| `0` | Last yank |
| `1`-`9` | Delete history (linewise and multi-line deletes) |
| `a`-`z`, `A`-`Z` | Named; uppercase appends |
| `-` | Small (within-line) delete |
| `.` `:` `%` `#` `/` | Last inserted text, last command line, current file, alternate file, last search (read-only) |
| `_` | Black hole |
| `+`, `*` | System clipboard and primary selection |

Each register stores text plus a type (characterwise, linewise, blockwise with width).

**Clipboard** (D23): `+` and `*` use `arboard` (X11, Wayland, macOS). When guru runs inside an
SSH session (detected through `SSH_TTY`) or no clipboard is reachable, writes to `+`/`*` use
the OSC 52 terminal escape sequence, so the text lands on the user's local clipboard; reads fall
back to the last text written.

OSC 52 output follows the terminal-output rule in `AGENTS.md` §8.4: `core::registers` only
records the request; the UI layer queues the escape sequence and writes it through the ratatui
backend between frames. Payloads larger than a configurable limit (default 100,000 bytes after
base64 encoding, because many terminals and multiplexers drop larger ones) are not sent, and a
message says so. Inside Zellij (`ZELLIJ` set), guru sends the plain sequence, which needs no
configuration because Zellij accepts OSC 52 writes from programs in its panes. Inside tmux
(`TMUX` set), guru sends the plain sequence, which tmux forwards when its `set-clipboard` option
is `on`; configuration can instead wrap it in tmux's DCS passthrough for setups that use
`allow-passthrough`.

The `clipboard` option (`unnamed`, `unnamedplus`) works as in
Vim. The `=` expression register is not available, because guru has no expression language.

### 6.6 Repeat and macros

- **Dot repeat** stores the last change as the post-mapping key sequence that produced it,
  including inserted text, and replays it with mappings disabled, as Vim's redo buffer does.
  A count given to `.` replaces the original count.
- **Macros:** `q{register}` records typed keys into a register as text; `@{register}` feeds the
  register's contents as typed input (mappings apply); `@@` repeats; `:{range}normal` runs
  Normal-mode keys per line. Recursion depth is bounded, and any failing command aborts the
  macro, as in Vim.

### 6.7 Options

Options are typed (boolean, number, string, string list, flag list), validated, and scoped
(global, window-local, buffer-local) as in Vim. `:set` supports `opt`, `noopt`, `opt!`,
`opt?`, `opt=val`, `+=`, `-=`, `^=`, `opt&`, and `:setlocal`/`:setglobal`.

Defaults follow Vim semantics with modernized values where Vim's defaults exist only for vi
compatibility (D27):

| Option | Default | Notes |
|--------|---------|-------|
| `autoindent` | on | |
| `autoread` | on | |
| `backspace` | `indent,eol,start` | |
| `binary` | off | Set automatically for files containing NUL bytes ([§5.6](#56-loading-and-saving-files)) |
| `clipboard` | empty | |
| `cursorline` | off | |
| `diffopt` | `internal,filler,closeoff,algorithm:histogram` | |
| `expandtab`, `tabstop`, `shiftwidth`, `softtabstop` | off, 8, 8, 0 | Overridden per language |
| `fileformats` | `unix,dos` | |
| `fixendofline` | on | |
| `hlsearch`, `incsearch` | on, on | |
| `ignorecase`, `smartcase` | off, off | |
| `laststatus` | 2 | |
| `list`, `listchars` | off, `tab:> ,trail:-,nbsp:+` | |
| `modeline` | off | Security ([§21](#21-security-model)) |
| `mouse` | `nvi` | Decided |
| `number`, `relativenumber` | off, off | |
| `scrolloff`, `sidescrolloff` | 5, 0 | |
| `shiftround` | off | |
| `showcmd`, `showmode` | on, on | |
| `signcolumn` | `auto` | |
| `splitbelow`, `splitright` | off, off | |
| `textwidth` | 0 | |
| `timeout`, `timeoutlen`, `ttimeoutlen` | on, 1000, 50 | `ttimeoutlen` has no effect: crossterm decodes key codes |
| `maxmapdepth` | 1000 | |
| `undofile`, `undolevels` | on, 1000 | Except for paths on the persistence skip list ([§18](#18-persistent-state)) |
| `updatetime`, `updatecount` | 4000, 200 | |
| `wildmenu` | on | |
| `wrap`, `wrapscan` | on, on | |

### 6.8 Documented deviations from Vim

| Area | Vim | guru |
|------|-----|------|
| Regular expressions | Vim dialect | Perl-compatible subset of fancy-regex (`AGENTS.md` §10.1) |
| `^` and `$` | Match at line boundaries | Same, implemented as multi-line mode; `(?-m)` for whole-text anchors |
| `:s` replacement strings | `\1`, `&`, `~`, `\n` | fancy-regex `Expander` syntax (`$1`, `${name}`, `$0`, `$$`); validated before use |
| Configuration | vimrc / Vimscript | TOML ([§17](#17-configuration)) |
| Expressions | Vimscript (`:let`, `<C-r>=`, `=` register) | Not available |
| Swap files | Next to the edited file | Snapshot plus edit journal in the state directory ([§5.7](#57-crash-recovery)) |
| `undofile` | Off by default | On by default, except for temporary and shared-memory paths |
| `binary` | Set only with `-b` or `:set binary` | Also set automatically for files containing NUL bytes |
| Modelines | On (restricted) | Off by default |
| `K` and `gd` | `keywordprg` and local declaration search | LSP hover and definition when a server is attached; Vim behavior otherwise |
| `errorformat` | Scanf-like format strings | Regex patterns with named groups ([§15](#15-quickfix-grep-and-make)) |
| `%` in shell commands | Inserted unquoted | Inserted shell-quoted ([§7.6](#76-shell-commands-and-filters)) |
| Filters, `:r !`, `:w !` | Temporary files | Pipes, with an output size limit ([§7.6](#76-shell-commands-and-filters)) |
| History between sessions | viminfo file, `viminfo` option | `state.json`, merged by every instance; lines typed in skip-list buffers are not kept ([§18](#18-persistent-state)) |
| `:help` | Vim's documentation | guru's own documentation |
| Matches spanning lines in `:s` | Any length | At most `search.lookahead` bytes (default 64 MiB) past the end of the range ([§7.5](#75-substitute-and-global)) |
| `:grep` and `:make` output | Every byte of a line is parsed | Error formats read the first 64 KiB of a line; the job's buffer keeps it whole ([§15](#15-quickfix-grep-and-make)) |
| `:cdo` at a file that cannot be read | Runs the command in the empty buffer | Stops with the read error ([§15](#15-quickfix-grep-and-make)) |
| Folding | Available | Deferred beyond 1.0 |

Each deviation is documented in guru's user-facing help as it is implemented.

---

## 7. Ex Commands, Search, and Substitute

### 7.1 Parsing

The grammar is `:[range]command[!] [arguments] [| next-command]`.

- **Addresses:** `{N}`, `.`, `$`, `%`, `'{mark}`, `/{pattern}/`, `?{pattern}?`, `\/`, `\?`,
  `\&`, with `+{N}`/`-{N}` offsets, separated by `,` or `;` (which moves the cursor between
  addresses), plus `'<,'>` for the last Visual selection.
- **Command lookup** uses a registry of `CommandSpec { name, minimal_abbreviation,
  range_kind, accepts_bang, argument_kind, handler }`, so `:s`, `:su`, and `:substitute`
  resolve as in Vim.
- **`|` chaining** follows Vim's rules: commands such as `:normal`, `:g`, and `:!` take `|` as
  part of their argument.
- Errors use Vim's messages and numbers where an equivalent exists (for example
  `E492: Not an editor command`), which keeps them searchable and familiar.

### 7.2 Initial command set

| Category | Commands |
|----------|----------|
| Files and buffers | `:e[dit]` `:ene[w]` `:w[rite]` `:sav[eas]` `:up[date]` `:wa[ll]` `:r[ead]` `:q[uit]` `:qa[ll]` `:wq` `:x[it]` `:xa[ll]` `:ls` `:b[uffer]` `:bn[ext]` `:bp[revious]` `:bd[elete]` `:bw[ipeout]` `:bad[d]` `:f[ile]` `:checkt[ime]` `:recover` |
| Editing | `:d[elete]` `:y[ank]` `:pu[t]` `:m[ove]` `:t` `:co[py]` `:j[oin]` `:>` `:<` `:norm[al]` `:s[ubstitute]` `:&` `:&&` `:g[lobal]` `:v[global]` `:sor[t]` `:ret[ab]` `:le[ft]` `:ri[ght]` `:ce[nter]` |
| Undo | `:u[ndo]` `:red[o]` `:undol[ist]` `:earlier` `:later` |
| Search | `:noh[lsearch]` |
| Marks and registers | `:ma[rk]` `:k` `:marks` `:delm[arks]` `:reg[isters]` `:di[splay]` `:ju[mps]` `:changes` |
| Windows and tabs | `:sp[lit]` `:vs[plit]` `:new` `:vne[w]` `:on[ly]` `:clo[se]` `:res[ize]` `:vert[ical]` `:tabnew` `:tabe[dit]` `:tabc[lose]` `:tabo[nly]` `:tabn[ext]` `:tabp[revious]` `:tabm[ove]` `:cd` `:tcd` `:lcd` `:pw[d]` |
| Options and mappings | `:se[t]` `:setl[ocal]` `:setg[lobal]` `:map` `:nmap` `:vmap` `:xmap` `:omap` `:imap` `:cmap` and their `noremap`/`unmap` forms, `:colo[rscheme]` |
| Shell | `:!` `:r !` `:{range}!` `:w !` `:sh[ell]` |
| Diff | `:difft[his]` `:diffs[plit]` `:diffo[ff]` `:diffu[pdate]` `:diffg[et]` `:diffpu[t]` |
| Quickfix | `:gr[ep]` `:grepa[dd]` `:mak[e]` `:cope[n]` `:ccl[ose]` `:cw[indow]` `:cn[ext]` `:cp[revious]` `:cN[ext]` `:cfir[st]` `:cr[ewind]` `:cla[st]` `:cnf[ile]` `:cpf[ile]` `:cNf[ile]` `:cc` `:cl[ist]` `:col[der]` `:cnew[er]` `:cdo` `:cfdo` and the location-list equivalents (`:lgrep`, `:lopen`, `:lnext`, ...) |
| Information | `:mes[sages]` `:h[elp]` `:ve[rsion]` |
| guru features | `:Tree`, `:Pick`, `:Job`, `:Lsp`, `:Git`, `:Agent`, `:Remote`, `:Container`, `:Config`, `:Trust` (see [Appendix A](#appendix-a-default-key-bindings-for-guru-features)) |

guru-specific commands are capitalized and take subcommands (D28). Vim reserves capitalized
names for user-defined commands, so this avoids collisions with Vim's built-in commands and
their abbreviations (for example, Vim's `:files` is a synonym of `:ls`).

### 7.3 Command-line mode

- Editing keys: `<C-b>` `<C-e>` `<C-w>` `<C-u>` `<C-h>` `<C-r>{register}` `<C-r><C-w>`
  `<C-r><C-a>` `<C-v>`, cursor keys, `<Up>`/`<Down>` history filtered by the typed prefix.
- Two histories, as in Vim: one for `:` and one for search patterns, which `/` and `?` share
  (an entry remembers its separator, and is converted when recalled into the other prompt).
  Both are persisted ([§18](#18-persistent-state)).
- `<Tab>` completion with a wildmenu popup for commands, subcommands, options and their values,
  file paths (through the current environment), buffers, registers, help topics, color schemes,
  agent names, and SSH host aliases.

### 7.4 Search

Patterns follow `AGENTS.md` §10.1. The pipeline:

1. **Validate** the pattern against the Perl-compatible subset; reject constructs whose meaning
   differs from Perl or that are not Perl syntax.
2. **Build** with `RegexBuilder`: `multi_line(true)`, `crlf(false)` (buffer text is LF-only,
   D32), a `backtrack_limit`, and case-insensitivity from `ignorecase`/`smartcase`
   (smartcase: an uppercase letter in the pattern makes it case-sensitive). `(?i)` and `(?-i)`
   override per pattern.
3. **Cache** compiled patterns by text and flags.

**Execution** (D36, D41). fancy-regex searches contiguous text (`str` or bytes), but buffers
are ropes. Each buffer therefore has a search text cache: a contiguous copy of its text, built
lazily at the first search and then kept current in place from each change set (as a gap
buffer) instead of being rebuilt, so that commands that search after every edit (`:g`,
`:normal`, macros) take linear time. Building the cache is a memory copy that took about 60 ms
for a 100 MiB buffer in a measurement on the development container, so the first search in a
very large buffer can exceed the 16 ms frame budget of NFR-1; that is acceptable for an
explicit search command. Caches are dropped when idle, and all caches together stay under
`search.cache_limit` (default 256 MiB): the least recently used are dropped first, and a buffer
larger than the limit gets a cache only for the duration of one command.

- **Searches inside commands run synchronously in the core:** `/`, `?`, `n`, `N`, `*`, and `#`
  as motions and after operators (`d/foo<CR>`, `c3n`), pattern addresses in ranges
  (`:/start/,/end/d`), `:s`, `:g`, `:sort /pattern/`, and all of these inside macros. Each
  command therefore completes within one call, without continuation state in `core::edit` or
  `core::ex`. The cost is bounded by one linear scan of the cache plus the backtrack limit;
  `:s` and `:g` check for interrupts between lines
  ([§4.8](#48-long-running-commands-and-interrupts)).
- **Previews and counts run in background workers** with latest-wins cancellation:
  incremental-search previews, the match count shown as `[3/120]`, and live grep.
- **`hlsearch`** highlights only visible lines. It searches a slice made of the visible lines
  plus a margin (extended to end at a line break), never a copy of the whole buffer.

**Search offsets** (`/pat/e+1`, `/pat/;/next/`) are supported.

Matching errors (backtrack limit exceeded) and compile errors are reported as messages with the
pattern and position; they never panic.

### 7.5 Substitute and global

- `:[range]s/{pattern}/{replacement}/[flags]` with flags `g`, `c`, `i`, `I`, `n`, `e`, `&`,
  and the `gdefault` option. `:&`, `:&&`, `&`, and `g&` repeat substitutions.
- Replacement strings use fancy-regex's `Expander` syntax (`AGENTS.md` §10.1). Before any
  change is made, a pre-check rejects Perl-style forms with a hint (`$&` becomes `$0`,
  `$+{name}` becomes `${name}`, `\$` becomes `$$`). The pre-check matters most for `\$1`,
  which `Expander::default().check` accepts and would expand to a literal `\` followed by
  group 1. Then `Expander::default().check(template, &regex)` rejects references to unknown
  groups.
- Because patterns can span lines, a match that starts in the range may extend past its end,
  as in Vim, by up to `search.lookahead` bytes (default 64 MiB), which covers nearly every
  buffer; longer matches are not found (D41, a documented deviation,
  [§6.8](#68-documented-deviations-from-vim)). The bound keeps each substitution from scanning
  to the end of the buffer, and the substitutions of one command (such as `:g/pat/s/a/b/`) do
  not rescan text that an earlier one already searched, so they take linear time. Without `g`,
  only the first match starting on each line is replaced, matching Vim.
- **Confirm mode** (`c`) highlights each match and asks `y/n/a/q/l/<C-e>/<C-y>`.
- All replacements of one command form a single transaction and undo step.
- `:g/{pattern}/{command}` and `:v` first mark matching lines, then run the command (default
  `:p`) on each line still present, adjusting marks as lines change; the whole command is one
  undo step.
- `:g`, `:normal`, and `:cdo` can run inside each other, as in Vim. Vim runs them to the end
  before it takes the next key; in guru the core cannot wait for a file, a write, a job, a
  shell command, or the system clipboard in the middle of a call, so each running command is a
  frame, numbered in
  the order started, that stops where it is when a command inside it waits (`:g` before its
  next line, `:normal` with its keys not yet run, `:cdo` before its next entry). The rest of a
  command line after `|` is a frame too, once a command before it starts a write, a read of
  the window's file (a jump to another file), a job, or a shell command, or leaves a frame of
  its own waiting: `:make | cnext` and `:cfdo %s/a/b/ | update | bdelete` run as in Vim. When
  the answer comes, the core goes on with the innermost frame, then the next one out; a
  command that failed while it waited ends the rest of its line and the keys left of its
  `:normal`, as Vim's error does. Typed keys wait with them, except while a question
  (`:s///c`) waits for its answer, which the keys give, and changes made by others are not
  checked for until they have ended.
- `:sort` supports `!`, `i`, `n`, `f`, `x`, `o`, `b`, `u`, `r`, and a `/pattern/`.

### 7.6 Shell commands and filters

- The `shell` option defaults to `$SHELL` (falling back to `/bin/sh`) unless the
  configuration sets it; remote environments (M7) take it from the environment.
- `:!{cmd}` and `:sh` hand the terminal to the command ([§8.5](#85-terminal-features)), as
  Vim does. In a
  remote environment, they run through an interactive SSH session (`ssh -t` over the
  multiplexed connection) or the container engine's `exec -it` (`podman exec -it` by
  default).
- `:{range}!{filter}`, `:r !{cmd}`, and `:w !{cmd}` run without a terminal, as
  `({cmd}) 2>&1` with captured input and output, cancellable with `<C-c>`; filter output
  replaces the range in one undo step. Input is written and output read concurrently through
  pipes, not temporary files, and output beyond `shell.output_limit_mib` (default 64 MiB)
  fails the command without changing the text. Keys typed meanwhile wait, as they do while a
  file is read. A command whose buffer changed meanwhile fails rather than replace other text.
- The `!` operator, `=` with `equalprg`, and `gq` with `formatprg` start the command line
  with the range, as Vim's `op_colon()` does; `K` runs `keywordprg` (default `man`) with the
  terminal, or `:help` when it is a `:help` command.
- Inside `:g`, `:normal`, and `:cdo`, a shell command waits as the frames' other waits do
  ([§7.5](#75-substitute-and-global)): they stop where they are and go on once it has ended,
  and the changes of `:g` or `:normal` stay one undo step. As Vim's `wait_return()` does, the
  "Press ENTER" prompt after `:!` reads a key already queued before it waits for a typed one:
  a key of a mapping or a macro, one typed ahead, or inside `:normal` the next of its keys (and
  none there means no wait), so the core tells the app not to show it. `<CR>`, `<NL>`,
  `<Space>`, and `<C-c>` are used up; `b`, `k`, `u`, `g`, `<Up>`, and `<PageUp>`, which scroll
  back through Vim's messages, are ignored, at the app's prompt too; any other key is left for
  the next command. A `<C-c>` typed at the prompt ends the frames, as Vim's `got_int` does.
  "shell returned N" is a message, not an error, as in Vim, so a mapping, `:g`, or `:normal`
  goes on after a filter fails.
- Shell commands are the one place where guru runs text through a shell, because the user wrote
  that text as shell code. Special characters that guru expands into the command (`%`, `#`) are
  inserted shell-quoted, unlike Vim, so file names containing spaces or metacharacters cannot
  inject shell syntax.

---

## 8. Windows, Tabs, and Rendering

### 8.1 Layout model

```text
Editor
├── buffers: SlotMap<BufferId, Buffer>
├── window: the current Window
│     Window { buffer, alternate, cwd, cursor, curswant, top_line,
│              left_col, options, jump_list, tag_stack,
│              location_list, diff_group }
├── tab: the current TabPage, other_tabs: Vec<TabPage>
│     TabPage { layout: Layout (split tree of WindowId),
│               current, previous, windows: BTreeMap<WindowId, Window>,
│               cwd }
├── panels: file tree (left), agent pane (right); visible in every tab
├── overlays: picker, completion menu, hover, signature help,
│             hunk preview, confirmation prompts
└── command line and message area
```

- The split tree is made of frames, as in Vim: a frame is a window, or a row or column of
  frames that never holds a single child or a child split in its own direction, so the tree
  has the shape Vim's `winlayout()` shows. Frames have sizes in cells; `<C-w>=` equalizes, and
  a resized screen distributes the change as Vim does. The current window is kept outside its
  tab page's map, so that editing commands reach it without a lookup.
- Each tab page has a working directory that is a `Location`, so one tab can work on a local
  project and another on an SSH host (`:tcd`).
- The quickfix list, help, agent transcript, and agent prompt are ordinary buffers shown in
  windows, so Vim motions, search, and yank work in them.
- Panels contain windows too: the agent pane holds the transcript window and the prompt
  window; the file tree panel holds the tree view.

**Window and tab commands:** the `<C-w>` family (`s` `v` `n` `c` `o` `q` `w` `W` `h` `j` `k`
`l` `t` `b` `p` `x` `r` `R` `H` `J` `K` `L` `T` `=` `+` `-` `<` `>` `_` `|`), `gt`, `gT`,
`{N}gt`, `<C-^>`, and the ex commands in [§7.2](#72-initial-command-set).

### 8.2 Rendering pipeline

Rendering is a pure function of editor state (`AGENTS.md` §8.4). Each frame:

1. **Layout:** compute rectangles for panels, the split tree, status lines, the tab line, and
   the command line.
2. **View building:** for each visible window, walk only the visible lines of the buffer
   snapshot: expand tabs, apply wrapping (`wrap`, `linebreak`, `showbreak`), convert control
   characters to visible forms, and merge highlight layers.
3. **Drawing:** custom ratatui widgets write into the frame buffer; ratatui sends only the
   cells that changed.
4. **Cursor:** place the terminal cursor and set its shape per mode (block, bar, underline).

**Highlight layers** (later layers win where they set a property):

| Order | Layer |
|-------|-------|
| 1 | Base text (`Normal`) and `cursorline` background |
| 2 | Syntax (tree-sitter captures) |
| 3 | Diff mode and Git change backgrounds |
| 4 | Diagnostics underlines |
| 5 | Search matches (`hlsearch`), then the current incremental-search match |
| 6 | Matching bracket |
| 7 | Visual selection |

**Gutter:** sign column (diagnostic signs take priority over Git signs, which take priority
over marks), then line numbers (`number`, `relativenumber`, or both).

**Long lines:** only the visible part of a line is processed; highlighting stops
`synmaxcol` (default 3000) bytes into the line, as in Vim.

**Redraw policy:** state changes set dirty flags; the loop renders once per event batch, and
at most once per frame interval.

### 8.3 Status line, tab line, messages

- The default status line shows: mode, environment prefix (`[ssh:host]`, `[ctr:name]`), file
  name, modified and read-only flags, Git branch, diagnostic counts, language server status,
  file type, encoding and file format, and position. It is configurable from a fixed set of
  named components: `[statusline]` lists the `left` and `right` ones (`mode`, `env`, `file`,
  `flags`, `filetype`, `encoding`, `position`). The Git, diagnostics, and language server
  components join with those features.
- The tab line appears when there are two or more tab pages.
- Messages appear in the command-line area; long messages open a scrollable message view
  instead of Vim's "Press ENTER" prompt; `:messages` shows history. An error or warning wider
  than the screen, or any message of several lines, opens the view; a long note is cut at its
  end, as with Vim's `shortmess` `T`.

### 8.4 Themes

- Themes are TOML files mapping highlight group names to styles (`fg`, `bg`, `underline`,
  `bold`, `italic`, `reverse`).
- Group names follow Vim's (`Normal`, `Comment`, `LineNr`, `CursorLine`, `Search`,
  `Visual`, `DiffAdd`, `DiffChange`, `DiffDelete`, `DiffText`, ...), so existing color schemes
  translate easily.
- tree-sitter capture names (`@keyword.function`) map to styles with fallback by dotted prefix
  (`@keyword.function` → `@keyword`), the convention used by Neovim.
- A capture without a style of its own falls back to the Vim group it stands for (`@comment`
  → `Comment`, `@keyword` → `Statement`).
- Built-in themes: `dark`, `light`, and `ansi`, a 16-color theme that keeps the terminal's own
  palette. Color depth is detected (true color via `COLORTERM`, 256 colors when `TERM` says
  so, otherwise 16) and theme colors are downsampled; `dark` is the default with 256 colors or
  more, `ansi` otherwise.
- A theme file has a `[palette]` of named colors and a `[groups]` table of styles. Theme files
  in `themes/` beside the user configuration take precedence over built-in themes of the same
  name.
- `:colorscheme {name}` switches themes; configuration can override individual groups.

### 8.5 Terminal features

| Feature | Use |
|---------|-----|
| Alternate screen, raw mode | Full-screen UI; restored on exit, suspend, crash |
| Bracketed paste | Paste as one undoable insert |
| Focus events | Trigger external-change checks (`checktime`) |
| Mouse | Click to place the cursor or focus a window, drag to select or resize, wheel to scroll (`mouse`, default `nvi`; Shift+drag keeps terminal-native selection) |
| Kitty keyboard protocol | Distinguish ambiguous key combinations when supported (the "disambiguate escape codes" flag) |
| Cursor shape | Per-mode shapes |
| Terminal title | `title` option; the terminal's title is pushed onto its title stack and restored at exit. The text drops control characters (C0, DEL, C1) and is at most 256 columns wide |
| OSC 52 | Clipboard over SSH |

**Handing the terminal to another program** (`:!`, `:sh`, interactive SSH or container
(`podman exec -it`) sessions, agent authentication that needs the terminal, and `<C-z>`):

1. Stop the terminal input task, which drops crossterm's `EventStream`. Its background thread
   would otherwise keep reading the terminal and steal the child's input.
2. Restore the terminal (`ratatui::restore()`).
3. Run the child with the real terminal, or stop the process for `<C-z>`.
4. Re-initialize the terminal, discard input buffered while the child ran, restart the input
   task, and redraw the whole screen.

---

## 9. Syntax Highlighting and Language Support

### 9.1 Language registry

Each language definition includes: name, file name patterns and extensions, shebang
interpreters, tree-sitter grammar, queries, comment tokens, indentation defaults, language
servers, project root markers, and an optional formatter command. Built-in definitions can be
overridden or extended in configuration (`[languages.<name>]`).

**Detection order:** `:set filetype=` > configured patterns > built-in file names and globs >
extensions > shebang line > plain text. Modelines are not used for detection by default.

### 9.2 tree-sitter integration

- **Grammars are compiled into the binary** (D20) from grammar crates, each behind a Cargo
  feature, with a default set enabled. Loading grammars from shared libraries at runtime would
  require `unsafe` code, which `AGENTS.md` §6.3 prohibits without approval.
- **Grammar set** (confirmed in M3): Rust, C, C++, Python, JavaScript, TypeScript and TSX, Go,
  Java, Bash, JSON, TOML, YAML, Markdown (block and inline), HTML, CSS, Lua, Make, Dockerfile
  (including `Containerfile`, from `tree-sitter-containerfile`), diff, and Git commit
  messages. Each grammar has a `lang-*` Cargo feature, and the default `lang-all` enables them
  all; a build without a grammar still detects its file type and shows the file as plain text.
  Grammars are not loaded at runtime in 1.x (Q7).
- **Queries** (`highlights.scm`, `injections.scm`, `locals.scm`) come from the grammar crates
  where they ship them; otherwise they are vendored under `runtime/queries/<language>/` and
  embedded with `include_str!`. Every grammar of the set ships its highlight query; C++ and
  TypeScript (and TSX) concatenate the C and JavaScript queries they build on, as the grammars'
  own tooling does.
- **Incremental parsing** happens in a syntax worker. It receives snapshots plus the change
  records from [§5.3](#53-edits-transactions-and-change-sets), applies them to the previous tree
  with `Tree::edit`, and reparses by reading chunks directly from the rope. The new tree
  (cheap to clone) goes back to the core tagged with its revision. Each buffer has at most one
  pending parse, newest wins. A parse of a few changes stops when a newer job for its buffer
  arrives; a first parse runs to the end unless the buffer's grammar changes, and the core asks
  for no other parse of the buffer meanwhile: it brings the first tree up to date with the
  edits made since and then reparses only what changed, so that a long first parse is never
  wasted or repeated. Parses and highlight jobs run on separate lanes, so that a long parse
  never holds up the highlights a frame waits for.
- **Highlighting** runs highlight queries only over the visible lines of each window, while
  the core prepares a frame, with a match limit and a time budget (G13 of the implementation
  plan). Lines it has no time for keep their previous spans and go to the syntax worker, which
  keeps every range of lines asked for the newest text and tree of a buffer (windows on one
  buffer ask for different lines). A line that reaches the match limit keeps the captures
  found within it. Spans are cached per buffer and line for the revision and tree they were
  computed with. Where
  captures overlap, the last pattern in the query wins, as in tree-sitter's own highlighter;
  Neovim's `@spell`, `@nospell`, and `@conceal` captures are not highlights.
- **Injections** (code fences in Markdown, `<script>` in HTML) are parsed as additional layers
  for configured language pairs, at most three levels deep. The buffer's language says what
  its text injects, and an injected layer follows the built-in language of its grammar; an
  injected layer highlights only the ranges it parses. Injection queries have the same match
  limit as highlight queries and stop when the parse does.
- **Native code:** grammar crates compile C (and some C++) sources at build time, so
  building guru requires a C toolchain ([§24.2](#242-dependencies)).

### 9.3 Safeguards

- tree-sitter is disabled for files above a configurable size (default 10 MiB) or whose longest
  line exceeds a limit (default 20,000 bytes); those files display as plain text with a
  message. `[syntax]` sets the limits.
- Parses use tree-sitter's progress callback to stop work that exceeds a time budget (default
  10 s, after which the file shows as plain text) or has become stale.

### 9.4 Indentation

In 1.0: `autoindent` copies the previous line's indentation; `smartindent`-style rules indent
after an opening bracket; `=` and `gq` use LSP formatting or external programs
([§6.4](#64-command-catalog)). tree-sitter indentation queries are deferred.

---

## 10. Environments: Local, SSH, and Devcontainers

### 10.1 The environment abstraction

All file access and process creation goes through the `Environment` trait, even for local
files. Building on this from the first milestone keeps remote support from becoming a retrofit.

```rust
/// A place where files live and processes run.
///
/// Implementations exist for the local machine, SSH hosts, and containers.
pub trait Environment: Send + Sync + std::fmt::Debug {
    /// The identifier used in locations and the status line.
    fn id(&self) -> &EnvId;

    /// Opens a file for reading as a stream of chunks.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError`] if the file cannot be opened or the connection fails.
    fn read_stream<'a>(&'a self, path: &'a EnvPath)
        -> BoxFuture<'a, Result<ByteStream, EnvError>>;

    /// Writes a file atomically from a stream of chunks, preserving permissions (see §5.6).
    fn write_stream<'a>(&'a self, path: &'a EnvPath, data: ByteStream, options: WriteOptions)
        -> BoxFuture<'a, Result<FileStat, EnvError>>;

    fn stat<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<FileStat, EnvError>>;
    fn read_dir<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<Vec<DirEntry>, EnvError>>;
    fn create_dir<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<(), EnvError>>;
    fn rename<'a>(&'a self, from: &'a EnvPath, to: &'a EnvPath)
        -> BoxFuture<'a, Result<(), EnvError>>;
    fn remove<'a>(&'a self, path: &'a EnvPath, kind: RemoveKind)
        -> BoxFuture<'a, Result<(), EnvError>>;
    fn canonicalize<'a>(&'a self, path: &'a EnvPath) -> BoxFuture<'a, Result<EnvPath, EnvError>>;

    /// Starts a process from an argument vector (never through a shell).
    fn spawn(&self, command: CommandSpec) -> BoxFuture<'_, Result<Child, EnvError>>;
}
```

- The trait returns boxed futures (`futures::future::BoxFuture`) so it can be used as a trait
  object: the editor holds environments of different kinds at the same time.
- `Location { env: EnvId, path: EnvPath }` identifies every file. `EnvPath` is an absolute
  POSIX path in that environment. Remote paths must be valid UTF-8 (see
  [§26](#26-risks)).
- `CommandSpec` holds a program, arguments, working directory, environment variables, and
  stdio configuration. There is no shell string.
- `ByteStream` is a boxed stream of `bytes::Bytes` chunks, so large files are loaded and saved
  without one contiguous allocation and with progress reporting. Small reads (configuration,
  ignore files) use a `read_to_end` helper built on `read_stream`.
- Following `AGENTS.md` §7.2, the async trait carries no `#[contract_trait]`. Callers use
  environments through an `EnvHandle` facade whose boundary methods hold the contracts (for
  example, that every path is absolute), and every implementation passes a shared conformance
  test suite.
- An `EnvRegistry` in the `app` layer creates environments on demand, shares them between
  buffers, and disconnects idle remote environments after a timeout.

**Naming remote files** (decided in M7, Q3):

| Form | Example |
|------|---------|
| SSH URL | `guru ssh://alice@build-01:2222/home/alice/project/src/main.rs` |
| SSH, home-relative | `:e ssh://build-01/~/notes.md` |
| Container | `:e container://my-devcontainer/workspaces/project/README.md` |
| Relative to the tab's working location | `:e src/lib.rs` after `:tcd ssh://build-01/~/project` |

`:Remote ssh {host}` and `:Container attach {name}` open a new tab whose working location is
in that environment.

M7 settled the details. `EnvId` is `Local`, `Ssh(SshHost)` (user, host, port), or
`Container(ContainerName)`; its text forms are `local`, `ssh://[user@]host[:port]` (an IPv6
host in brackets), and `container://name`, and they are stored in recovery data. A path of
`/~` or starting with `/~/` is relative to the home directory, which the environment reports
when it connects; an absolute path starting with `//` names the path after the first `/`, so
that a directory `~` at the root can still be named. User, host, and container names that are
empty, start with `-`, or hold whitespace or control characters are refused (G24); container
names follow the engines' rule (`[A-Za-z0-9][A-Za-z0-9_.-]*`). The working directory is a
`Location`: with a remote one, relative, absolute, and `~/` names are in that environment,
shell commands and jobs run there with `sh -c` (the `shell` option names a local program),
and `:shell` starts the remote login shell. A name that needs a home or working directory not
yet known makes its command line wait: the core asks the registry to connect, and runs the
line again once the environment reports `Connected` (or drops it, with the reason, on
`Failed`); the commands after it on a command line wait with it. Names on guru's own command
line that need a connection make startup wait for it, holding typed keys, and are then opened
in their places before the windows are arranged and the `+` commands run. Host aliases of `~/.ssh/config` (its `Host` lines without patterns) complete after
`ssh://` and `:Remote ssh`. The status line's `env` component shows the environment and,
unless connected, its state.

The registry is created with a factory for remote ids; each environment reports its
connection's states through a status sink, and the app forwards them to the core in order.
The remote service carries out `:Remote reconnect` and `disconnect`, lists containers, runs
`devcontainer up`, closes connections idle for `[remote] idle_disconnect_minutes` (default
30; environments with running processes are never idle, nor those whose files a window in
any tab page shows, which the core reports with `RemoteCommand::Shown`), and closes all
connections at exit.

### 10.2 Local environment

- File operations use `tokio::fs`; processes use `tokio::process::Command`.
- `notify` watches open files and expanded directories of the file tree, with debouncing.

### 10.3 SSH environment

| Aspect | Design |
|--------|--------|
| Connection | The system `ssh` binary as a multiplexing master (`-M -f -N`, `ControlPersist=60`, `ServerAliveInterval=15`), which guru starts itself because the `openssh` crate's launcher always sets `BatchMode=yes`; the crate's native multiplexing client then attaches to the master's control socket (`Session::resume_mux`), reusing a master that still runs. Control sockets are named by a hash of the environment's id in a private directory (the runtime directory, `$XDG_STATE_HOME/guru/run`, or a private directory in the temporary directory when those paths are too long for a socket). Respects `~/.ssh/config`: host aliases, `ProxyJump`, identities, agents. |
| Host keys | `StrictHostKeyChecking=yes`: unknown or changed host keys fail with a message explaining how to verify the host with `ssh`. Verification is never disabled. |
| Authentication | Keys and agents work non-interactively. Interactive authentication (passwords, passphrases, one-time codes, confirmations, security-key notices) goes through guru's askpass helper (Q1, decided in M7): `ssh` runs with `SSH_ASKPASS` set to the guru binary and `SSH_ASKPASS_REQUIRE=force`; started with `GURU_ASKPASS_SOCKET` and `GURU_ASKPASS_TOKEN`, the binary relays the prompt to the editor over a Unix socket and prints the answer. Hardening (G23): the socket is in a private directory; the peer's user id must be guru's; each connection attempt has a 256-bit token, accepted only while that attempt runs; prompts name the host; a secret is typed on a hidden command line, never recorded in history or a macro, and held in `zeroize` buffers that are cleared once sent. Prompts queue until the editor is in Normal mode with no other question. Without the helper, `ssh` runs with `BatchMode=yes`. |
| File operations | SFTP over the multiplexed connection (`openssh-sftp-client`): read, write to a temporary file plus POSIX rename, stat, read directory, create, remove, resolve paths. |
| Processes | Commands run over the multiplexed connection. The `openssh` crate escapes each argument for the remote shell; guru never concatenates remote command strings. |
| Change detection | No remote file watching. Checks run on focus, on buffer entry, before writes, and on a slow timer for visible buffers (`[remote] poll_interval_seconds`, default 15). |
| Latency | Every operation is asynchronous with progress shown in the status line; directories in the file tree load lazily; the fuzzy finder streams results. |
| Disconnects | The environment is marked disconnected; buffers keep their text (modified buffers are already in their recovery journals). Operations reconnect with backoff (1 s, doubling to 60 s); `:Remote reconnect` forces it. Writes of files with several hard links copy the file beside itself first, since the local backup directory is out of reach. |
| Processes | A short POSIX wrapper, the same text every time, sets the working directory and variables from positional parameters and reports the process id, a missing program, or a missing directory before `exec`; killing a process kills that id on the host. `:!` and `:shell` get the terminal through `ssh -t` over the master. |
| Remote tools | Language servers, `git`, grep and make jobs, and ACP agents run on the remote host. |

### 10.4 Devcontainer environment

| Aspect | Design |
|--------|--------|
| Discovery | `.devcontainer/devcontainer.json`, `.devcontainer.json`, or `.devcontainer/<name>/devcontainer.json` in the project root (local projects in 1.0). |
| Starting | `:Container up` runs `devcontainer up --workspace-folder <dir> --docker-path <engine>` with the official Dev Containers CLI when it is installed, so that the CLI uses the configured engine; it streams its log to a progress view, in lines of bounded length, and reads the resulting JSON (container ID, remote user, remote workspace folder). It runs only in a trusted folder (§17.1), asking the trust question first in an undecided one, because `devcontainer.json` can run commands on the host (`initializeCommand`) and mount any host path. If the CLI is missing, guru shows how to install it; attaching still works. |
| Attaching | `:Container attach` lists running containers (devcontainers are recognized by the labels the CLI sets, such as `devcontainer.local_folder`) and opens a tab inside the chosen one. |
| Engine | The `podman` CLI by default (D39); `docker` configurable. Using the CLI respects the user's engine configuration (Podman connections, Docker contexts). |
| Processes | `podman exec -i [-u <user>] <container>` with the POSIX wrapper of §10.3 when the container has a shell; `podman exec -i [-u <user>] [-w <dir>] [-e K=V] <container> <argv...>` without one (the same with `docker`). The user is the devcontainer's `remoteUser` (from the `devcontainer.metadata` label), else the container's. `:!` and `:shell` use `exec -it`. |
| Files | Inside a bind mount (from `podman inspect`), guru reads through the host path, which is fast. On Linux, each mount is verified when guru connects: the directory at the destination in `/proc/<pid>/root` of the container's first process must be the mount's source here (the same device and inode), and that process must be in another mount namespace. Unverified mounts (remote engines, engines in a virtual machine as on macOS, a rootful engine that the user may not inspect, and files mounted on their own) go through the container, which writes a file that is itself a mount point in place. The host path is opened one component at a time from the mount's source with `openat` and `O_NOFOLLOW` (through `rustix`, G22); a path with a link anywhere goes through the container instead. It writes, makes directories, renames, and removes through the host path only when the container's user maps (through the container's user namespace) to the current user and the file's host owner is the current user; a replaced file keeps its group. Otherwise (for example with a `remoteUser` whose ID differs) it writes inside the container as the remote user, so ownership and permissions stay correct. Paths outside bind mounts use `exec` with POSIX tools (see below), passing paths as positional parameters (for example `sh -c 'cat > "$1"' sh <path>`), never interpolated into script text. |
| Path translation | Paths inside the container are the canonical paths for language servers, Git, and agents; host paths are used only for local I/O shortcuts. |

**Container requirements.** Bind-mounted paths need nothing in the container beyond what the
tools themselves (language servers, `git`) need. Paths outside bind mounts need a POSIX `sh`
and the utilities `cat`, `ls`, `mkdir`, `mv`, `rm`, `chmod`, and `test`, used only with
POSIX options, so BusyBox and Alpine images work. guru avoids `stat`, whose options differ
between GNU and BusyBox: sizes come from `ls -ln`, and change detection for these paths
compares BLAKE3 content hashes. Images without a shell (distroless) support bind-mounted
paths only; other paths fail with a clear error.

### 10.5 Process execution rules

- Processes are started from argument vectors. The only shell commands are those the user
  writes as shell code (`:!`, `shell`, `grepprg`, `makeprg`).
- Arguments that are file names are preceded by `--` where the program supports it.
- Child processes inherit the user's environment variables; guru adds variables only from
  configuration and never logs their values.

---

## 11. Language Server Protocol Client

### 11.1 Server lifecycle

- **Configuration:** `[language_servers.<name>]` sets the command, arguments, environment,
  initialization options, settings, file types, and root markers. Built-in presets cover common
  servers (rust-analyzer, clangd, gopls, basedpyright, typescript-language-server,
  lua-language-server, bash-language-server, taplo, yaml-language-server, marksman). Presets
  only name commands; guru installs nothing.
- **Instances** are keyed by (environment, server name, project root). The root is found by
  walking up from the file to the first root marker, else to `.git`, else it is the file's
  directory, through the environment. A server whose program is not on the environment's
  `PATH` is left out quietly (`:Lsp info` says why), so that no trust question is asked for a
  server that cannot run. Files on the persistence skip list get no server.
- **Spawning** happens through the environment, so remote and container servers run where the
  code is. Server stderr goes to the log.
- **Restart:** a crashed server restarts with exponential backoff up to a limit;
  `:Lsp info`, `:Lsp restart`, `:Lsp stop`, and `:Lsp log` manage servers.
- **Shutdown** sends `shutdown` and `exit`, then kills the process after a timeout.
- **Trust:** guru starts no language servers in a project root the user has not trusted
  ([§17.1](#171-files-and-precedence), D29), because servers can run project code (for
  example, rust-analyzer runs build scripts and procedural macros).

### 11.2 Transport and types

`lsp-types` (MIT) provides the protocol types; guru frames JSON-RPC itself (D19, decided in
M5). The M5.0 spike found that `async-lsp` 0.2 allocates whatever `Content-Length` a server
announces, reads header lines without a limit, queues without bounds, logs whole messages
(file contents) at trace level, and ties `lsp-types` to 0.95. guru's transport checks every
header line (at most 1 KiB, 32 headers) and every body against the server's
`message_limit_mib` (default 64) before allocating it (G28); a message over the limit ends the
connection, and the server restarts. Writes go through a bounded queue per server, and a
notification that cannot be queued is reported to the core, which sends the whole text next
(§4.7). Message contents never reach the log.

The LSP service (`crate::lsp`) is one tokio task that owns every server. Each server runs in a
process group of its own, spawned through the environment with the project root as its
working directory, with four small tasks: a writer, a reader that parses messages, one that
keeps the end of standard error (256 KiB) for `:Lsp log`, and one that waits for the process or
kills it; their events carry the server's generation, so that those of an earlier run are
ignored. The service matches responses to requests, fails a request after the server's
`request_timeout_ms` (default 10 s) with `$/cancelRequest`, answers `workspace/configuration`,
`client/registerCapability`, `window/workDoneProgress/create`, and `workspace/workspaceFolders`
itself, and parses responses into typed results off the event loop. A server that exits unasked
starts again after 1, 2, 4, 8, then 16 s; after five crashes in three minutes it stays down
until `:Lsp restart`. `shutdown` is followed by `exit`, and by a kill after 2 s.

### 11.3 Positions

- guru advertises `general.positionEncodings: ["utf-8", "utf-16"]` (LSP 3.17). With UTF-8,
  positions map directly to `(LineIdx, ByteCol)`.
- With UTF-16 (the protocol default), positions are converted through the line's text; the
  cost is proportional to line length.

### 11.4 Document synchronization

- `didOpen` when a buffer attaches; incremental `didChange` built from each change set, in
  order, with the buffer revision as the document version; `didSave` (with text if the server
  asks); `didClose`.
- Servers that only support full synchronization receive the full text, debounced.
- If the queue to a server is full, queued incremental changes are dropped and the next
  `didChange` sends the full text ([§4.7](#47-dispatch-and-backpressure)).
- Every request records the (buffer, revision) it was made for; responses for older revisions
  are dropped (hover, signature help, rename, formatting) or used as they are (places in
  other files). Diagnostics are converted against the server's copy of the text and moved
  through the edits not sent yet. Each attachment keeps a copy of the text as the server has
  it, against which UTF-16 columns are converted; past 1,024 edits since the last change, or
  after a wholesale replacement (a file read again), the whole text is sent. After a change
  that could not be queued, the whole text waits 200 ms, so that a full queue is not retried
  at once.

### 11.5 Features and default keys

Default keys follow Neovim's LSP defaults, which many Vim users already know.

| Feature | Default key / command |
|---------|-----------------------|
| Hover | `K` |
| Go to definition / declaration | `gd` / `gD` |
| Go to type definition | `grt` |
| Go to implementation | `gri` |
| References (to quickfix) | `grr` |
| Rename | `grn` |
| Code actions (picker) | `gra` |
| Document symbols (picker) | `gO` |
| Workspace symbols (picker) | `:Pick symbols` |
| Signature help | `<C-s>` in Insert mode |
| Completion | Automatic on trigger characters; `<C-x><C-o>` |
| Next / previous diagnostic | `]d` / `[d` |
| Diagnostic detail | `<C-w>d` |
| Diagnostics to location list | `:Lsp diagnostics` |
| Format buffer / range | `:Lsp format`, `gq`, `=` |

- **Completion:** a popup menu with kind, detail, and documentation (resolved lazily); snippets
  are inserted as plain text with placeholders removed in 1.0.
- **Rename and workspace edits:** applied to buffers (opening unloaded files as hidden
  buffers), one undo step per buffer, leaving files modified for the user to write with `:wa`.
- **Diagnostics:** sign-column markers, underlines, optional end-of-line text, a detail popup,
  and location lists. Pull diagnostics (3.17) are used when the server supports them.
- **Server-initiated requests:** `window/showMessage` and `window/showMessageRequest` (prompts),
  `workspace/applyEdit`, `workspace/configuration` (from config), `client/registerCapability`
  (including file watching for local environments), and `$/progress` (status line).
- **Robustness:** request timeouts, `$/cancelRequest` when a newer request supersedes an older
  one, and errors shown as messages.
- **Keys (G16):** the default keys are in a keymap of their own, consulted first in a buffer
  with a running server; a user's mapping of the same keys wins, as over guru's other default
  mappings. They are also named actions (`lsp.hover`, `lsp.rename`, `diagnostic.next`, ...).
- **Popups:** hover, signature help, a diagnostic's detail, and completion documentation show
  in a bordered popup by the cursor (beside the completion popup when that is open), rendered
  with the help pages' Markdown subset and sanitized; the next key closes it, and in Normal
  mode `<C-f>`, `<C-b>`, `<C-e>`, and `<C-y>` scroll it.
- **Edits (G12, G20, G29):** a workspace edit loads every file it names (hidden buffers for
  files without one), converts and checks every edit with `Result` (ranges in the text, in
  order, not overlapping, the versions the server named still current), and only then applies
  them, one undo step per buffer. The service resolves every target through the environment,
  following links, and rejects the whole edit if one is outside the project root or in
  `.git/`, `.guru/`, or `.devcontainer/`; a code action whose edit leaves the project is left
  out of the list. Resource operations are not advertised and are refused. Formatting applies
  only to the revision it was asked for; `format_on_save` formats before the write and writes
  unformatted, with a message, if the buffer changed or the server failed.
- **File watching:** for local projects, `workspace/didChangeWatchedFiles` registrations are
  served by watching the project's directories one by one (hidden and gitignored ones left
  out, at most 4,096), sending matching changes in batches every 100 ms.

---

## 12. Git Integration

### 12.1 Approach

guru runs the `git` command-line program in the buffer's environment (D18). This gives the same
behavior locally, over SSH, and in containers without a Git library on each side, and respects
the user's Git configuration, hooks, and file system monitors. If `git` is missing in an
environment, Git features are disabled there with a message.

| Need | Command |
|------|---------|
| Repository root, Git directory, common directory | `git rev-parse --show-toplevel --absolute-git-dir --git-common-dir` |
| Status, branch, ahead/behind | `git status --porcelain=v2 --branch -z` |
| Index version of a file | `git show :<repo-relative-path>` |
| Line blame (including unsaved edits) | `git blame --porcelain -L <n>,<n> --contents - -- <path>` with the buffer text on stdin |

### 12.2 Features

- **Status:** file tree decorations, buffer status in the status line, and branch with
  ahead/behind counts. Refreshed after writes, on focus, after shell commands, when `.git/index`,
  `HEAD`, or a ref changes (local), and on a slow timer (remote).
- **Change signs:** the index version of each open file is diffed against the buffer snapshot
  with `imara-diff` in the background, debounced after edits; added, changed, and deleted lines
  get signs.
- **Hunks:** `]h`/`[h` move between hunks; `:Git hunk preview` shows the hunk in a popup;
  `:Git hunk reset` restores the index version of the hunk into the buffer (undoable).
- **Blame:** `:Git blame` shows author, date, and summary for the current line; an option
  shows it automatically at the end of the cursor line.
- **Diff against the index:** `:Git diff` opens a diff-mode split with the index version in a
  read-only buffer.
- **Conflicts:** files with merge conflicts are marked in the tree, and conflict markers are
  highlighted in them.

Staging, committing, and history views are deferred (D15).

### 12.3 Implementation

- **Trust:** an untrusted project's repository is found by looking for `.git` through the
  environment, which runs nothing; `git` runs once the project is trusted, and stops running
  when trust is revoked (A12). The status line says `Git off: untrusted` meanwhile.
- **The service** (`crate::git`) runs `git` through `Environment::spawn`, without a shell, in
  a process group of its own, with `GIT_OPTIONAL_LOCKS=0` (so that `git status` never rewrites
  the index it watches) and `GIT_TERMINAL_PROMPT=0`; at most four at a time, each with a 10 s
  timeout. `git` works on the repository found and no other: the service removes the
  variables of `git rev-parse --local-env-vars` and the author and committer variables from
  its environment (`CommandSpec::env_remove`), sets `GIT_CEILING_DIRECTORIES` to the parent of
  the root, and refuses a repository whose top directory is not the root. Output is limited
  (64 MiB for the status, 1 MiB for blame, `max_file_size_mib` for an index version, whose size
  `git cat-file -s` gives first), and a failure's message is the first line of standard error
  without control characters. Local repositories are watched through `notify` (the Git
  directory for `index` and `HEAD`, the common directory for `packed-refs`, and its `refs/`
  and `reftable/`; access events and lock files are ignored), and a burst of changes is
  reported once; others are polled every 30 s, and a polled repository's index versions are
  read again when the index has new ones.
- **Paths and text:** files are named to `git` by their path in the repository through
  symbolic links (the canonical path). The index version is decoded in the buffer's encoding
  and line endings, and blame is given the buffer's text encoded as writing it would store it,
  so that both compare with the file as `git` sees it.
- **Signs:** the index version is compared with the buffer in the diff worker 100 ms after the
  last change. Signs are `+`, `~`, `_` (lines deleted below), and `‾` (deleted above the first
  line); diagnostics take precedence over them, and they over marks. `:Git diff` and the other
  diff integrations show the other text in a read-only `DiffBase` buffer, wiped out when its
  last window closes.
- **Blame** with the `[git] blame` option is asked for 300 ms after the cursor stops, once per
  line and revision; `:Git blame` has a request slot of its own, so that the automatic blame
  never replaces its answer.
- **Configuration:** `[git]` (`enabled`, `signs`, `blame`), read at startup from the user
  configuration only.

---

## 13. Diff Mode

- **Entry points:** `guru -d file1 file2 [file3 [file4]]`, `:diffthis`, `:diffsplit`,
  `:diffoff`, `:diffupdate`.
- **Algorithm:** `imara-diff` histogram line diff, plus a character-level diff within changed
  lines for `DiffText` highlighting. `diffopt` supports `iwhite`, `iwhiteall`, `icase`,
  `filler`, `context:{n}`, `algorithm:{myers|histogram}`, and Vim's other items that need no
  other algorithm; it defaults to `internal,filler,closeoff,algorithm:histogram` (D22).
  `algorithm:patience` and `minimal`, `linematch:`, and `inline:word` are refused. On Vim's
  fixtures the hunks are Vim's; on texts of a few repeated lines, about one diff in thirty
  places a change differently (spike S8, kept as `tests/diff_vim.rs`).
- **Groups:** each tab page has one diff group of two to four buffers (E96 beyond four);
  `closeoff` and `hiddenoff` take buffers out as in Vim.
- **Display:** filler lines keep corresponding lines aligned, drawn above the line they precede
  (a window's `top_fill` counts those above its top line, through which `CTRL-E` and `CTRL-Y`
  step); `scrollbind` (vertical only) and `cursorbind` keep windows in step; unchanged regions
  more than the context away from changes are collapsed into a single summary line, opened
  with `zo`, `zv`, `zR`, or by a cursor landing inside, and closed with `zc` and `zM`, per tab
  page. `j` and `k` step over a collapsed region. This is specific to diff mode and does not
  require general folding.
- **Commands:** `]c`/`[c` move between changes; `do`/`dp` and `:diffget`/`:diffput` move
  changes between buffers.
- **Updating:** the comparison runs in the diff worker 50 ms after the last change, the newest
  request per group winning, and at once, in the core, when a command needs it.

Diff mode is reused for reviewing agent changes ([§16](#16-ai-agent-pane)), comparing
recovered text with files on disk ([§5.7](#57-crash-recovery)), and comparing with the Git
index ([§12](#12-git-integration)).

---

## 14. File Browser and Fuzzy Finder

### 14.1 File tree sidebar

- Toggled with `:Tree` (or `:Tree toggle`); `:Tree reveal` expands to and selects the current
  file. Shown on the left, in every tab page, rooted at the tab's working location.
- Directories load lazily through the environment. `.gitignore` rules are applied with the
  `ignore` crate's gitignore matcher, built from the ignore files' contents (read through the
  environment, so it works remotely).
- Entries show Git status and, optionally, diagnostic counts (with M6 and M5).
- The tree is a window holding a read-only `[Tree]` buffer, so motions and search work in it.
  Each tab page has its own tree, opened 30 columns wide at the left edge; the tree is shown
  in every tab page or in none. Its window keeps its width when windows are made equal (Vim's
  `winfixwidth` rule, without the option), and `:q` in the last window beside it behaves as
  if it were not there. Expanded local directories are watched.
- The keys below act in Normal mode when nothing else has been typed, before mappings, as
  buffer-local mappings would.

| Key | Action |
|-----|--------|
| `<CR>`, `o` | Open file or toggle directory |
| `s`, `v`, `t` | Open in horizontal split, vertical split, new tab |
| `a` | Create a file or directory (a trailing `/` creates a directory) |
| `r` | Rename or move |
| `d` | Delete (with confirmation) |
| `c`, `p` | Copy, paste |
| `y` | Yank the path |
| `R` | Refresh |
| `H`, `I` | Toggle hidden files, toggle ignored files |
| `-`, `C` | Go to parent, make the directory under the cursor the root |

Rename and delete keep open buffers consistent: renamed files keep their buffers; deleting a
file with an open modified buffer asks first.

### 14.2 Fuzzy finder

- An overlay with an input line, a result list with match highlights, and a preview pane
  (syntax highlighted, read through the environment).
- Matching uses `nucleo` (D21). It matches on its own `rayon` thread pool, limited to a few
  threads; the picker worker feeds items through nucleo's injector, calls `tick()` when nucleo
  signals new results, and publishes snapshots of the top results to the core. Results stream
  in as sources produce them. The worker runs on a thread of its own, because `tick()` blocks,
  and it publishes at most 500 results.
- Previews of files loaded in buffers come from the buffers; others read at most 1 MiB through
  the environment, and binary files are not previewed.
- Keys typed into the picker are never mapped.

| Source | Command | Notes |
|--------|---------|-------|
| Files | `:Pick files` | Local: parallel walk with the `ignore` crate. Remote: `git ls-files` (in trusted projects only), else `rg --files`, else `find`, run in the environment. At most 300,000 files. |
| Buffers | `:Pick buffers` | |
| Recent files | `:Pick recent` | From persistent state |
| Live grep | `:Pick grep` | Runs `rg`, else `grep`, on each query change, latest wins. The query is fixed text (`--fixed-strings`, smart case), so that no second pattern dialect sits beside the Perl syntax of [§7.4](#74-search); it follows `-e`, and `--` comes before the paths. At most 10,000 lines. |
| Document / workspace symbols | `:Pick symbols` | LSP |
| Commands | `:Pick commands` | Ex commands and guru actions |
| Quickfix | `:Pick quickfix` | |
| Help topics | `:Pick help` | |

`<CR>` opens the selection; `<C-s>`, `<C-v>`, and `<C-t>` open it in a split, vertical split,
or tab; `<C-q>` sends all results to the quickfix list.

---

## 15. Quickfix, :grep, and :make

- **Lists:** one quickfix list per editor and one location list per window, each with a stack
  of up to 10 previous lists (`:colder`, `:cnewer`). The list model is pure core code
  (`core::quickfix`). A split copies the window's location lists. When a window closes, its
  location list stays while a window shows it (its location list window, or a job's output),
  and the window that `<CR>` there goes to takes the list if it has none, as in Vim's
  `qf_goto_win_with_ll_file()`; once no window shows it, it is forgotten and its jobs stop.
- **Entries:** location, line, column, end position (optional), type (error, warning, info,
  note), and text; lines and byte columns count from 1, with 0 for none, as in Vim. A line of
  output that no format recognizes is an entry with only text, as in Vim. The quickfix window
  is a read-only `[Quickfix List]` buffer, highlighted as Vim's `qf.vim` syntax highlights
  it, which opens below the last window, 10 lines high, with the global values of the window
  options, as in Vim 9.1. List and job buffers stay when their window closes, as Vim's
  quickfix buffer does ('bufhidden' "hide"), and an unloaded list buffer is filled again when
  it is shown. `CTRL-W T` moves a window's location list with it.
- **`:grep`** runs `grepprg` in the current environment. Default: `rg --vimgrep --smart-case`;
  with that default, where `rg` cannot be started, `grep -rnIH -D skip` with the same
  arguments, and `.` when they name no file (the options that take a value and a pattern
  given with `-e` or `-f` are counted as such). Whether `rg` runs is checked once per
  environment.
- **`:make`** runs `makeprg` (default `make`) in the current environment.
- **Running:** both run as `{shell} -c ({command}) 2>&1` in a process group of its own, with
  standard input closed and the output limited (G28, `output_limit_mib`, 64 MiB by default).
  The output streams into a `[Job N]` buffer shown in the list's window at the bottom of the
  screen, and is parsed line by line, so the list fills as it comes. Each line is decoded by
  itself (UTF-8, else ISO-8859-1), and the error formats read only its first 64 KiB, so that
  one huge line never holds up the core; the buffer keeps it whole (a documented deviation).
  Stopping a job kills it at once, whether or not the editor has taken its output, and the
  editor waits for its task as it exits. When the job ends with
  valid entries, the window shows the list; without, it keeps the output. guru jumps to the
  first entry (unless `!`) only if no key, paste, or mouse event came after the command, so
  that a finished job never moves the cursor from under the user; this deviation from Vim is
  documented in `runtime/doc/differences.md`. Inside `:g`, `:normal`, or `:cdo` the commands
  and typed keys wait for the job, as Vim's do, and it jumps when it ends
  ([§7.5](#75-substitute-and-global)). A new job for the same list stops the previous one.
- **Error formats** (D30): instead of Vim's scanf-like `errorformat`, formats are regex
  patterns (validated like search patterns) with named groups `file`, `line`, `col`,
  `end_line`, `end_col`, `type`, and `message`. A format may have a continuation pattern
  (G7): following lines that it matches are added to the entry, their `message` (or the whole
  line) on a line of its own, and their other groups fill what the entry lacks. Built-in
  formats: `vimgrep` (`file:line:col:text`), `grep` (`file:line:text`), `gcc` (GCC/Clang),
  `rustc` (rustc/cargo `--message-format=short`), `go`, `python` (tracebacks, with a
  continuation pattern), and `typescript`. `:grep` uses `vimgrep` and `grep`; `:make` the
  others. Users choose formats and add their own in `[grep]` and `[make]` ([§17.2](#172-structure)).
- **Jobs** run asynchronously, can be cancelled (`:Job stop` or `<C-c>` in the job view), and
  never block the UI. `:Job list` lists the running jobs and the 10 newest that ended,
  `:Job stop [N]` stops one, and `:Job view [N]` shows its output again (G6).
- **`:cdo` and `:cfdo`** follow Vim's `ex_listdo()`: without `!`, a current buffer that
  cannot be abandoned stops them first (E37); they go to the first entry of the range, run
  the command, and then go on as `:cnext` (`:cnfile`) would in the list current then, until
  they have run it once for each valid entry (or file) of the range when they started. A
  failing command does not end the run; failing to go to the next entry does, and so does an
  entry whose file could not be read, where Vim runs the command in the empty buffer (a
  documented deviation). Each entry waits for the file to be read and
  for the command to finish: its writes, its questions, its jobs and shell commands, and the
  commands it runs ([§7.5](#75-substitute-and-global)).
- `:Pick quickfix` picks from the list, and the picker's `<C-q>` makes a list of its matches
  ([§14](#14-file-browser-and-fuzzy-finder)).
- LSP references and diagnostics can populate lists.

---

## 16. AI Agent Pane

### 16.1 Model

`guru` is an ACP client (D14). It speaks the stable ACP protocol version 1 over JSON-RPC on the
agent's stdin and stdout: one message per line, with the protocol's types from the
`agent-client-protocol-schema` crate (Apache-2.0, without its `schemars` feature), the schema
of the official Rust SDK. The messages travel over guru's own JSON-RPC code (`crate::lsp`'s
messages, [§11.2](#112-transport-and-types)) with a size limit on each line
(`message_limit_mib`, 64 MiB by default; a longer line stops the agent), bounded queues, and
timeouts on every request but `session/prompt`. M8's spike found that the SDK itself, the
`agent-client-protocol` crate, reads lines without a size limit and queues messages in
unbounded channels, the two problems that ruled out `async-lsp` in M5 (D19). Agents bring their
own models, authentication, and tools; guru provides the user interface, file access
(including unsaved buffer contents), terminals, and permission prompts.

The `acp` service (`src/acp/`) owns the agents' processes and their connections; the core
sends it `AgentCommand`s and gets `AgentEvent`s back (`core::agent::protocol`), including the
agent's requests, which the core answers. Every path an agent sends is resolved by the service
through the environment, following symbolic links, and classified as inside the project,
outside it, or in a protected directory (G20) before the core sees the request.

**Presets** (each can be overridden or extended in configuration):

| Agent | Command | Requirements | Authentication |
|-------|---------|--------------|----------------|
| Google Antigravity | `agy acp` | Antigravity CLI | Google account; sign in once with `agy` |
| Claude (Anthropic) | `claude-agent-acp` | npm package `@agentclientprotocol/claude-agent-acp`, Node.js 22 or newer | Handled by the adapter (for example, an Anthropic API key) |

Any other ACP agent can be added with `[agents.<name>]` in configuration.

Antigravity's terms for third-party clients were checked on 2026-12-24 ([§26](#26-risks)):
section 6 permits wrapping the unmodified agent "with a third-party user interface (e.g., via
agent client protocol)", and forbids using Antigravity's OAuth tokens directly in third-party
software, which guru never does: `agy` signs itself in.

### 16.2 Where agents run

An agent runs in the same environment as the project it works on (D24): locally, on the SSH
host, or inside the container, launched through `Environment::spawn` with the project root as
its working directory. This matters because agents also use their own tools (searching,
reading files, running programs) in the directory they are given; an agent running locally
against a remote project would see the wrong file system. As a consequence, the agent and its
credentials must be available in that environment (Q2): agents are installed and signed in
wherever they run. guru forwards none of its own environment variables to an agent in another
environment; `[agents.<name>] environment` sets variables for an agent, as
`[language_servers.<name>] environment` does for a server. Its values never go on a command
line that other users of the machine can read: in a container they reach the agent through
the engine's environment (`-e NAME`), and a terminal sign-in on an SSH host, where `ssh -t`
could carry them only on its command line, goes without them. The project root is the working
directory of the tab page where `:Agent new` runs.

### 16.3 Protocol usage

| ACP message | guru behavior |
|-------------|---------------|
| `initialize` | Advertise client capabilities: `fs.readTextFile`, `fs.writeTextFile`, `terminal`. |
| `authenticate` | When `session/new` fails with "authentication required", offer the agent's methods. An ordinary method is sent with `authenticate`; a terminal method (ACP's `terminal-auth`) runs the agent's program with its arguments and environment with the terminal handed over, like a shell command, and the session is then opened again without `authenticate`. |
| `session/new` | Working directory is the project root in the agent's environment. |
| `session/load`, `session/resume` | Used when the agent advertises support, to continue earlier sessions. The conversation `session/load` replays is not shown again: the transcript holds it. |
| `session/prompt` | Text plus context attachments: a file's or a selection's text, from its buffer, as an embedded resource when the agent supports them (`promptCapabilities.embeddedContext`) and otherwise as text in a code block, after its URI; diagnostics as text. |
| `session/update` | Render message chunks, thoughts, plans, tool calls and their updates, diffs, available commands, and mode changes. |
| `session/request_permission` | Show the agent's options as a one-key prompt, numbered after guru's "Reject" (which picks the agent's "reject once" option, or else its "reject always"), each named with what it does. Allowing an edit, delete, or move call also allows the turn's writes in the project, or the session's for an "allow always" option; allowing an execute call lets one command run without asking; other calls allow only themselves. The call's kind comes from its notifications when the request leaves it out. |
| `session/cancel` | Sent by `<C-c>` in the pane or `:Agent cancel`. |
| `session/set_mode` | `:Agent mode {mode}` when the agent offers modes. |
| `fs/read_text_file` | Serve the buffer's current text (including unsaved changes) if the file is open; otherwise read through the environment, decoded as buffers are, only as far as the lines asked for and within `message_limit_mib`. Honors `line` and `limit`. |
| `fs/write_text_file` | Apply to the buffer and save to disk once permitted ([§16.5](#165-reviewing-agent-changes)). Refused outside a turn. |
| `terminal/create`, `terminal/output`, `terminal/wait_for_exit`, `terminal/kill`, `terminal/release` | Run the command in the project environment from an argument vector, stream output into the pane, enforce the output byte limit. Requires confirmation unless allowed for the session, or allowed once by the execute call it belongs to. After the command exits, guru checks project buffers for external changes (`checktime`). |

Requests of an agent's (permissions, reads, writes, commands) are served only during a turn,
and at most 256 of them, across agents, wait for the user at a time; more are refused at once.
The service's command queue keeps room for answers, stops, cancels, and sign-ins, and an agent
that stops reading its input is stopped rather than losing a message it waits for.

### 16.4 Pane layout and interaction

```text
┌────────────────────────────────────────────────────────────┐
│ ## You (1)                                                 │
│ Explain why parse_count fails on "0".                      │
│                                                            │
│ ## Agent                                                   │
│ The precondition count > 0 is violated...                  │
│                                                            │
│ ▸ Read src/grammar.rs  [completed]                         │
│                                                            │
│ ▸ Edit src/grammar.rs  [completed]                         │
│   diff /p/src/grammar.rs  +3 -1                            │
│ claude #2 [default]: ● waiting for you                     │ ← transcript's status line
├────────────────────────────────────────────────────────────┤
│ Now add a regression test._                                │
│                                                            │
│ Context: src/grammar.rs:10-42                              │ ← prompt's status line
└────────────────────────────────────────────────────────────┘
Agent claude (session 2) wants to run cargo test grammar in /p
[R]efuse, (A)llow once, (S)ession:
```

- The pane is a right-hand panel with a **transcript** (a read-only buffer: Vim motions,
  search, and yank all work) and a **prompt** (an editable buffer with full Vim editing). The
  panel is two fifths of the screen wide, from 30 to 80 columns; the prompt is 6 lines high.
  Both are ordinary windows of the tab page, so window commands work in them; their buffers
  are unlisted and have no file, and the prompt never counts as modified.
- The **header** is the transcript window's status line: the agent, the session's number, the
  agent's mode, and the state (`starting`, `signing in`, `ready`, `● working`,
  `● waiting for you`, `failed`, `ended`). The prompt window's status line shows the context
  attached to the next prompt, or `Prompt (<CR> sends)`.
- `<CR>` in Normal mode in the prompt (or `:Agent send`) sends; Insert-mode `<CR>` inserts a
  newline. Sending empties the prompt as one undoable change. `<C-c>` in Normal mode in either
  buffer cancels the turn.
- **Context:** `:Agent add` attaches the current buffer; `:'<,'>Agent add` attaches a
  selection; `:Agent add diagnostics` attaches the buffer's diagnostics. Attachments are
  listed in the prompt's status line and in the transcript under the prompt they went with.
- **Sessions:** `:Agent new [agent]`, `:Agent sessions` (picker), `:Agent show`,
  `:Agent cancel`, `:Agent stop`, `:Agent restart`, `:Agent log`. Several agents can run; the
  pane shows one session at a time. Sessions end when guru exits.
- **Questions:** permission requests, writes and reads that need confirmation, commands, sign-in
  methods, and the review at the end of a turn are guru's one-key prompts (Vim's
  `confirm()`), in the message area, the safe answer first. They wait until guru is in Normal
  mode with no keys pending, and come one at a time, so keys typed for something else never
  answer them.
- **Rendering:** a Markdown buffer that tree-sitter highlights (headings, emphasis, lists,
  block quotes, code blocks with syntax highlighting), tool call cards with status, files, and
  diff summaries, plan checklists, and command output in code blocks. After each event, only
  the entries that changed are rendered again, from the first of them to the end. All agent
  text is sanitized: control characters are shown visibly, never sent to the terminal; titles
  stay on one line, and code blocks an entry leaves open are closed.

### 16.5 Reviewing agent changes

Agents expect their edits to be on disk: they run builds and tests and use their own tools
(search, `git diff`) right after editing. guru therefore saves agent edits immediately and keeps
them reversible (D25).

```mermaid
sequenceDiagram
    participant A as Agent
    participant V as guru (ACP client)
    participant D as Buffer and disk
    participant U as User
    A->>V: session/request_permission (edit src/lib.rs)
    V->>U: prompt in pane
    U-->>V: allow once
    V-->>A: selected option
    A->>V: fs/write_text_file (src/lib.rs, new content)
    V->>V: record pre-turn snapshot (first write this turn)
    V->>D: apply as one transaction, then save atomically
    V-->>A: success
    A->>V: terminal/create (cargo test)
    V->>U: confirm command
    V-->>A: output and exit status
    V->>D: checktime project buffers
    U->>V: review turn (gr)
    V->>U: diff mode: pre-turn snapshot vs current
    U->>V: accept, or reject (restores buffer and disk)
```

- **Permission.** A write is accepted when the user granted permission for an edit, delete,
  or move call in the current turn (`session/request_permission`), or for writes in the
  session. Otherwise guru asks before writing, showing the file and a summary of the change
  (lines added and removed). Per-agent configuration (`allow_writes`) can allow writes for a
  whole session. No permission covers a write outside the project or to `.git/`, `.guru/`, or
  `.devcontainer/` (G20), including through a link to a file that does not exist yet: each
  asks, naming the risk. Writes outside a turn are refused.
- **Clean start.** When the user sends a prompt while project buffers have unsaved changes, guru
  offers to save them first. An agent write to a file that still has unsaved user changes,
  from before or during the turn, asks which version to keep, so an agent's save never writes
  the user's unreviewed edits.
- **Pre-turn snapshot.** On the first write to a file in a turn, guru records the file's
  content before the turn, or that the file did not exist.
- **Write path.** Each write becomes one transaction in the file's buffer (loading the file as
  a buffer if needed), tagged with the agent turn, and the buffer is then saved atomically
  ([§5.6](#56-loading-and-saving-files)), in the file's own format and line endings, without
  format-on-save, making the directories a new file needs. The agent hears that the write
  succeeded once the file is saved, or why it failed; a failed save leaves the change the
  agent's. Agent saves wait in a queue of their own, so they never overlap the user's writes.
  The user's own changes, saved before a prompt (clean start), are formatted as `:w` formats
  them.
- **Review.** `gr` on a turn in the transcript, or `:Agent review`, opens a tab page per file
  in diff mode, comparing each pre-turn snapshot (a scratch buffer, `[before turn N] {file}`)
  with the current buffer; `do` and `dp` move individual hunks.
- **Accept and reject.** Accepting drops the snapshots. Rejecting restores every file the
  agent wrote in that turn, in the buffer and on disk, as one undo step per file, and deletes
  files the agent created (with their buffers), or drops them if they were never saved. A
  file that changed since the agent's last write in the turn asks first; a file whose restore
  fails keeps its snapshot, so the reject can be retried. With
  `review = "always"` (the default), guru asks for a decision when the turn ends; with
  `review = "on-demand"`, changes stay until the user reviews them.
- **Limits.** Rejecting covers only writes made through ACP. Files changed by commands the
  agent ran (formatters, code generators) or by the agent's own tools are picked up by
  `checktime` when the command exits but are not part of the snapshot; Git shows those
  changes.

### 16.6 Failure handling

- Missing agent program: a message names the command and how to install it (the presets'
  hints).
- Protocol version mismatch: reported with both versions.
- Agent process exit: the session is marked ended, its stderr tail is shown, and
  `:Agent restart` (which stops a running agent first) starts a new process (and loads or resumes the session if the agent supports
  it, else starts a new one and says so). The agent's stderr is kept in a ring buffer of
  256 KiB for `:Agent log`.
- Limits: a line longer than `message_limit_mib` stops the agent; invalid messages are logged
  and skipped; requests other than `session/prompt` time out after `request_timeout_ms`, and
  `authenticate` after 10 minutes, since it may wait for the user in a browser. Questions whose
  request is gone (the agent stopped or cancelled the turn) are dropped.
- Hung requests: cancellable from the pane; guru never blocks the editor waiting for an agent.

---

## 17. Configuration

### 17.1 Files and precedence

| Priority (low to high) | Source |
|------------------------|--------|
| 1 | Built-in defaults |
| 2 | User configuration: `$XDG_CONFIG_HOME/guru/config.toml` (default `~/.config/guru/config.toml` on Linux and macOS) |
| 3 | Project configuration: `.guru/config.toml` in the project root, only when the project is trusted |
| 4 | Command-line options |
| 5 | Runtime changes with `:set` and `:map` |

Base directories follow the XDG Base Directory rules on both Linux and macOS
(`$XDG_CONFIG_HOME`, `$XDG_STATE_HOME`, `$XDG_CACHE_HOME`, and `$XDG_RUNTIME_DIR`, with the
standard defaults under `$HOME`). guru resolves them itself from an injected environment
lookup, so that tests can supply the environment.

**Project trust** (D29). Language servers can run project code when they start (for example,
rust-analyzer runs build scripts and procedural macros), and a project configuration can set
language server, agent, and `make` commands. guru therefore asks once per project root, the
first time a language server would start there or a `.guru/config.toml` exists, whether to
trust the project.

- **Untrusted** projects get editing, highlighting, Git, and search, but no language servers
  and no project configuration. `:Trust` changes the decision later.
- **Trusted** projects record the environment and project root for language servers and,
  separately, the BLAKE3 hash of `.guru/config.toml` at approval time, along with a copy of the
  approved file. If the configuration file changes (for example after `git pull` or checking
  out a branch), guru ignores it until the user approves it again: `:Trust` then shows the
  differences from the approved copy and asks. The differences are shown as a unified diff in
  the output view, before the question, which is modal; without the copy, the whole file is
  shown with why.
- Trust records live in persistent state ([§18](#18-persistent-state)); `:Trust show` lists
  them and `:Trust revoke` removes them. A record names the environment and the root as a
  `file:` URI, so any path's bytes are kept, and covers the root and everything under it; the
  record of the nearest root wins. The question's default, "Not now", keeps the project
  untrusted for the session; "Trust" and "Don't trust" are written at once. Records merge by
  time when instances save the state file, and a revocation is a record of its own, so that
  another instance's older copy cannot bring the trust back. The approved copy of
  `.guru/config.toml` is kept as `trust/<hash>.toml` in the state directory (mode 0600).
- The project configuration is found from the working directory upwards when guru starts. It
  may not set the persistence skip list, the log level, `[container]`, or the shell options,
  nor `[files]`, `[git]`, `[remote]`, `[search]`, and `[shell]`, which apply only at startup
  (G21); such keys are
  reported and ignored. The trust question lists every command it configures (the `*prg`
  options, `[grep]` and `[make]` programs, language servers, and every mapping, since a
  mapping can run any command) and shows the whole file. No language server starts before
  the project configuration has been looked for, and read if approved. It is
  checked on its own, so that its errors name it, then merged over the user's file table by
  table, `[editor]` options compared by their full names.

### 17.2 Structure

| Section | Contents |
|---------|----------|
| `[editor]` | Option defaults by Vim name (`tabstop`, `number`, `ignorecase`, ...) |
| `[keymap.<mode>]` | Mappings per mode (`normal`, `insert`, `visual`, `select`, `operator`, `command`), Vim key notation; values are key sequences (not mapped again), `{ keys = "...", remap = true }`, or `{ action = "..." }` |
| `leader` | The `<Leader>` key (default `\`, as in Vim) |
| `[theme]` | Theme name and highlight group overrides |
| `[languages.<name>]` | File names, patterns, extensions, and shebangs; grammar and injections; indentation; comment tokens; servers and formatter (M5) |
| `[syntax]` | Highlighting limits: file size, line length, parse time ([§9.3](#93-safeguards)) |
| `[statusline]` | The status line's `left` and `right` components ([§8.3](#83-status-line-tab-line-messages)) |
| `[language_servers.<name>]` | `command`, `args`, `environment`, `initialization_options`, `settings`, `root_markers`, `message_limit_mib`, `request_timeout_ms`; `language_servers` and `format_on_save` go in `[languages.<name>]` |
| `[agents.<name>]` | `command`, `args`, `environment`, `review` (`"always"` or `"on-demand"`), `confirm_commands`, `allow_writes`, `message_limit_mib`, `request_timeout_ms`, `output_limit_mib`; a preset is changed field by field; user configuration only, since an agent's command runs with the user's credentials |
| `[git]` | Enable signs, blame display |
| `[grep]`, `[make]` | The program (`program`, which sets `grepprg` or `makeprg`), the error formats in order (`error_formats`), formats of the user's own (`[[make.custom_formats]]`: `name`, `pattern`, optional `continuation`), and the output limit (`output_limit_mib`) ([§15](#15-quickfix-grep-and-make)) |
| `[search]` | Total search-cache memory (`cache_limit`), look-ahead for matches that span lines (`lookahead`) |
| `[remote]` | Idle disconnect timeout (`idle_disconnect_minutes`, default 30, 0 for never), polling interval for visible remote files (`poll_interval_seconds`, default 15) |
| `[container]` | Engine (`engine`: `podman`, the default, or `docker`), `devcontainer` CLI path (`devcontainer`) |
| `[files]` | Maximum file size (`max_file_size_mib`), recovery journal sync interval, binary detection |
| `[persist]` | Persistence skip list, register persistence |
| `[log]` | Log level |

[Appendix B](#appendix-b-example-configuration) has a complete example.

### 17.3 Validation

Configuration is parsed in two stages, so one mistake does not discard the rest of the file:

1. The file is parsed into a `toml` table that keeps source spans. A TOML syntax error stops
   here: guru uses the defaults for the whole file and reports the error.
2. Each section is deserialized on its own into a `serde` struct that rejects unknown keys
   (`deny_unknown_fields`). A section with an error falls back to its defaults. Entries in
   `[editor]` and `[keymap.*]` are validated one by one through the option registry and the
   key-notation parser, so only the faulty entry is skipped.

- Errors include the file, line, column, and key path, and appear as messages after startup.
- `:Config edit` opens the user configuration; `:Config reload` reads it again and applies
  `[editor]` (as `:set` does), `leader`, `[keymap.*]`, whose mappings replace the ones the
  configuration gave before, `[languages]`, `[syntax]`, `[theme]`, and `[statusline]`. New
  languages or `[syntax]` limits parse every buffer again, and a buffer with no file type
  gets the one a new rule gives it. The other sections apply when guru starts.

---

## 18. Persistent State

| Data | Location | Format |
|------|----------|--------|
| Registers (except `+`, `*`), global and file marks, last positions, jump lists, change lists, command and search history, recent files, trust records | `$XDG_STATE_HOME/guru/state.json` | Versioned JSON |
| Approved project configurations | `$XDG_STATE_HOME/guru/trust/` | Copies of approved files |
| Undo trees | `$XDG_STATE_HOME/guru/undo/<BLAKE3 hash of location>` | Magic number and format version, then JSON (Q5, [§5.4](#54-undo-tree)) |
| Recovery data | `$XDG_STATE_HOME/guru/recovery/`; `$XDG_RUNTIME_DIR/guru/recovery/` for skip-list paths | Snapshot plus append-only journal ([§5.7](#57-crash-recovery)) |
| Logs | `$XDG_STATE_HOME/guru/log/` | Text |
| Caches | `$XDG_CACHE_HOME/guru/` | Implementation-defined |

- **Stable names and hashes** (D37): file names and content fingerprints use BLAKE3, never
  Rust's `DefaultHasher`, whose output is not stable across processes or Rust versions.
- **Concurrency:** several guru instances can run at once. On write, each instance takes an
  advisory lock on `state.lock` (waiting at most two seconds), re-reads the state file, merges
  entries by timestamp (as Vim's viminfo and Neovim's shada do), and writes atomically: a
  temporary file of mode 0600 is synced and renamed over the old one. The file is read in the
  background at startup, so it never delays the first frame, and written at exit; `--clean`
  does neither.
- **Versions and damage:** the file is `{"version": 1, ...}`. A file with a later version is
  left untouched, and the instance keeps its state in memory and says so. A file that cannot
  be parsed, or is larger than 64 MiB, is moved aside to `state.json.corrupt-<seconds>` (a
  hard link that fails rather than replace an earlier backup, then removing the old name), and
  a new file is started, with a message. A file that cannot be read at all (a symbolic link,
  another user's) is never replaced.
- **Contents:** command-line and search history (M2.11); up to 100 recent files (M3.8),
  recorded when a file is opened: local paths that are valid UTF-8, never those on the skip
  list; trust records (M5.1); and (M9.2) the registers `a`–`z`, `0`–`9`, and `-` of at most
  50 lines and 10 KiB (blocks at most 10240 columns wide), the global marks `A`–`Z`, the last
  ten exits (`'0`–`'9`), the current window's jump list (100 entries), and for up to 100
  files their marks `a`–`z`, last position (`'"`), and change list (100 entries). Files are
  named by their location's text (`ssh://`, `container://` for remote ones). Each entry
  carries a time: one this session left as it found it keeps the earlier session's time, one
  it changed gets the time of the save, so the merge keeps the newest. The state arrives after
  startup; registers fill only empty ones, marks only unset ones, and a file read before it
  arrives gets its marks then, and its cursor if the cursor has not moved. A mark or jump to a
  file without a buffer gets an unlisted buffer, read when it is used. Positions are fitted to
  the text when the file is read; a line past the end is reported (E19) when used.
- **Skip list** (D38): `persist.skip` lists path patterns whose files get no undo file, marks,
  last position, or recent-file entry, and whose recovery data stays in the runtime directory
  ([§5.7](#57-crash-recovery)). Command lines and search patterns typed while such a file is
  being edited are not saved (G26). The default list is `/tmp/*`, `/var/tmp/*`, `/private/tmp/*`,
  `/private/var/tmp/*`, `$TMPDIR/*`, `/dev/shm/*`, and `/run/user/*`, matched against local and
  remote paths. It covers the temporary files that tools such as `pass`, `sudoedit`,
  `crontab -e`, and `kubectl edit` hand to an editor. `:setlocal noundofile` excludes any
  other file.
- **Privacy:** state files are created with mode 0600; registers can contain secrets.
  `persist.registers = false` disables saving registers. Clipboard registers are never saved.
- **Limits:** history and register sizes are bounded (Vim's `history` and `shada`-style limits).

---

## 19. Logging and Diagnostics

- Logs go to `$XDG_STATE_HOME/guru/log/guru.log`, created with mode 0600 and rotated by size
  at startup (three old files are kept). `tracing-subscriber` formats them, and
  `tracing-appender`'s non-blocking writer keeps writes off the event loop. The level comes
  from `--log-level`, then the `GURU_LOG` environment variable, then configuration (default
  `warn`).
- The state directory and its `log` and `crash` directories have mode 0700. guru refuses to
  use any of them, or the log file, if it is a symbolic link or of the wrong kind, and sets
  modes through an open handle checked to be the object the path names.
- Log records, crash reports, and messages written to standard error quote file names and
  other outside text, and users print them to terminals, so they show control characters in
  visible form, as the screen does ([§21](#21-security-model)); only line breaks are kept.
- Contracts panic in debug builds and are compiled out of release builds (D34), so contract
  violations do not reach the log; a boundary that detects a violated precondition in its body
  logs it with `core::violation::report`, at error level under the `guru::contract` target
  ([§5.3](#53-edits-transactions-and-change-sets)).
- User-facing messages go to the message area and `:messages`, not the log, and vice versa.
- Logs never contain file contents, credentials, or agent conversation text at default levels;
  traces that include them require the `trace` level.
- On panic, guru's hook writes final recovery snapshots from the recovery registry
  ([§5.7](#57-crash-recovery)) and a crash report (backtrace, version, recent log lines, each
  cut to 1 KiB) to the state directory; ratatui's hook restores the terminal. The report's
  contents are gathered only after the terminal is reset, because gathering them allocates.
- `:Lsp log` and `:Agent log` show the captured stderr of language servers and agents.

---

## 20. Error Handling

- Each module defines an error enum with `thiserror`; the crate-level `Error` aggregates them
  with `#[from]` conversions (`AGENTS.md` §6.1).
- Errors become user messages at the boundary between services and the core. A failed effect
  never crashes the editor or discards buffers.
- Messages follow Vim's style and numbers where an equivalent exists (`E37: No write since
  last change`), and otherwise use a `guru:` prefix with the failing operation, its target, and
  the cause.
- Contract violations are bugs. In debug and test builds they panic, and the panic hook
  writes recovery data first ([§5.7](#57-crash-recovery)). Release builds compile contracts out
  (D34), so a violation never crashes the editor; module boundaries where a violated
  precondition could otherwise crash the editor or corrupt data check it in their bodies and
  fail safely ([§5.3](#53-edits-transactions-and-change-sets)).

---

## 21. Security Model

| Threat | Mitigation |
|--------|------------|
| Terminal escape sequences in file contents, file names, Git/LSP output, agent text | Control characters are displayed visibly; all output goes through ratatui ([§5.2](#52-coordinates), `AGENTS.md` §8.4). |
| Code execution from opened files and projects | Modelines are off by default; untrusted projects start no language servers and ignore project configuration ([§17.1](#171-files-and-precedence)). |
| Malicious change to a trusted project's configuration (`git pull`, branch checkout) | Approval is tied to the file's content hash; a changed file is ignored until approved again ([§17.1](#171-files-and-precedence)). |
| Shell injection through file names | Processes start from argument vectors; `--` before file names; shell commands quote expanded names ([§7.6](#76-shell-commands-and-filters), [§10.5](#105-process-execution-rules)). |
| Man-in-the-middle on SSH | Strict host-key checking; never disabled ([§10.3](#103-ssh-environment)). |
| Agents modifying files or running commands without consent | Permission prompts; writes not covered by a granted permission are confirmed; every agent write can be rejected, restoring buffer and disk; commands require confirmation ([§16](#16-ai-agent-pane)). |
| Prompt injection through files an agent reads | Agents cannot act without the user's permission flow; guru does not auto-approve on the agent's behalf. |
| Credential leakage | guru never stores provider credentials (agents do); environment variable values and conversation text are excluded from logs; state files are 0600. |
| Secrets persisted in undo files, history, or recovery data | Skip list for temporary and shared-memory paths; their recovery data stays in the runtime directory; state files are 0600 ([§18](#18-persistent-state)). |
| Data loss from failed writes | Atomic save with temporary file and rename; in-place writes keep a backup until success ([§5.6](#56-loading-and-saving-files)). |
| Pathological regular expressions | Backtrack limit; searches run off the UI thread and are cancellable. |
| Vulnerable dependencies | `cargo audit` in the pre-commit hook and CI. |
| Vulnerability disclosure | Private reporting per `SECURITY.md`. |

---

## 22. Performance

| Technique | Where |
|-----------|-------|
| O(1) rope clones for snapshots | Background parsing, search, diff, Git hunks, recovery writes |
| Viewport-only work | Rendering, highlight queries, `hlsearch` |
| Incremental parsing and LSP sync | tree-sitter edits; `didChange` ranges |
| Latest-wins cancellation | Incremental search, fuzzy matching, completion, live grep |
| Debouncing | Git hunks (after edits), diff updates, full-sync LSP servers |
| Event batching | One render per batch of events |
| Non-blocking dispatch | The event loop never waits on a service ([§4.7](#47-dispatch-and-backpressure)) |
| Time-sliced typeahead | Macros, `:normal`, `:g` ([§4.8](#48-long-running-commands-and-interrupts)) |
| Streaming I/O | Loading and saving large files ([§10.1](#101-the-environment-abstraction)) |
| Bounded channels | Backpressure between services and the core |
| Lazy start | Services start after the first frame |
| Size safeguards | Large files skip tree-sitter; long lines stop at `synmaxcol` |

**Benchmarks** (added in M1-M3, with `divan` in `benches/`): rope editing and undo, rendering a
full screen of highlighted text, loading large files, memory use, journal records and
snapshots, and search over large buffers. Startup time, keystroke-to-frame latency, and
resident memory are measured with a scripted terminal session (an ignored test in
`tests/pty.rs`). The M1 baseline is recorded in the implementation plan (M1 status).

---

## 23. Testing Strategy

| Level | Approach |
|-------|----------|
| Unit tests | In each module, per `AGENTS.md` §13. |
| Editing tests | A table-driven harness: initial text with a cursor marker, keys, expected text and cursor (`"hello \|world" + "dw" => "hello \|"`). Covers every command in [§6.4](#64-command-catalog), counts, registers, and motion-type edge cases. |
| Vim differential tests | The same cases replayed in real Vim (`vim -Nu NONE -es` driving keys), comparing results. Run when `vim` is installed (always in CI); intentional deviations are listed explicitly. |
| Property tests (`proptest`) | Undo after any transaction sequence restores the original; applying a change set and mapping positions is consistent; encode/decode round-trips bytes; ex parser never panics. |
| Contract tests | Each important contract has a `#[should_panic]` test (`AGENTS.md` §7.5). |
| Rendering tests | Draw into ratatui's `TestBackend` and compare with snapshots (`insta`). |
| Service tests | Fake environments (in-memory file system, scripted processes), a fake language server, and a fake ACP agent built with the ACP SDK's agent role. |
| Remote integration tests | An SSH server and a container started in CI; tests run the real SSH and container environments. |
| Fuzzing | Every parser of outside input: the ex parser, pattern validator, key notation, file decoders, Git's porcelain output, error formats, undo files, recovery data, the state file, JSON-RPC messages, and configuration. Property tests over arbitrary and damaged input (`tests/fuzz.rs`), and undo and state files fed through the editor; the scheduled `fuzz` job runs them with many more cases (`designs/security_review_2026-12-25.md` §4). |
| Benchmarks | See [§22](#22-performance). |

All tests are hermetic and deterministic: no real network, API keys, or terminal; time-based
behavior uses paused tokio time.

---

## 24. Project Structure and Dependencies

### 24.1 Source layout

Following `AGENTS.md` §3 (D31):

```text
guru/
├── Cargo.toml
├── src/
│   ├── main.rs            # arguments, runtime, terminal; calls into the library
│   ├── lib.rs             # crate root, crate-level Error
│   ├── app/               # event loop, effect dispatch, startup, shutdown
│   ├── core/
│   │   ├── text/          # rope wrapper, coordinates, transactions
│   │   ├── undo/
│   │   ├── marks/
│   │   ├── registers/
│   │   ├── edit/          # modes, grammar, motions, text objects, operators
│   │   ├── keymap/
│   │   ├── ex/            # parser, ranges, commands
│   │   ├── search/        # pattern validation, substitution
│   │   ├── options/
│   │   ├── layout/
│   │   ├── syntax/        # languages, grammars, trees, highlight queries (pure)
│   │   ├── theme/
│   │   ├── tree.rs        # the file tree's model
│   │   ├── picker.rs      # the picker's state, items, and previews
│   │   ├── quickfix/
│   │   ├── agent/         # agent configuration, messages, the transcript (pure)
│   │   └── diff/
│   ├── env/               # Environment trait, local, ssh, container
│   ├── files/             # decode, encode, save, recovery, the tree's file operations
│   ├── lsp/
│   ├── git/
│   ├── acp/               # the ACP service: agent processes, path checks, terminals
│   ├── jobs/
│   ├── picker/            # the picker service: nucleo, sources, previews
│   ├── persist/
│   ├── config/
│   └── ui/                # terminal, input decoding, widgets, themes
├── runtime/
│   ├── queries/           # vendored tree-sitter queries, when a grammar crate lacks them
│   ├── themes/            # built-in themes
│   └── doc/               # :help documentation
├── tests/                 # integration tests
├── benches/
└── designs/
```

The syntax worker runs in `app/` (`app::syntax`) over the pure code of `core/syntax/`. If
compile times or boundary enforcement become a problem, the modules map directly onto a
Cargo workspace of crates (`guru-core`, `guru-services`, `guru-ui`, `guru`). M3 kept one
crate (Q9): a clean build of the grammars takes about 80 s (debug) on four cores, once.

### 24.2 Dependencies

The core stack (`AGENTS.md` §8.3) is approved. Crates marked **proposed** need approval under
`AGENTS.md` §12 when first added. Versions are those current on 2026-12-13.

| Crate | Version | License | Purpose | Status |
|-------|---------|---------|---------|--------|
| `tokio` | 1.x | MIT | Async runtime | Approved |
| `ratatui` | 0.30.x | MIT | Terminal UI | Approved |
| `fancy-regex` | 0.21.x | MIT | Regular expressions | Approved |
| `thiserror` | 2.x | MIT / Apache-2.0 | Error types | Approved |
| `contracts` | 0.6.x | MPL-2.0 | Design by Contract | Approved |
| `ropey` | 1.6.x | MIT | Text rope | Approved (D7) |
| `tree-sitter` | 0.27.x | MIT | Parsing | Approved (D8) |
| grammar crates: `tree-sitter-bash`, `-c`, `-containerfile`, `-cpp`, `-css`, `-diff`, `-gitcommit`, `-go`, `-html`, `-java`, `-javascript`, `-json`, `-lua`, `-make`, `-md`, `-python`, `-rust`, `-toml-ng`, `-typescript`, `-yaml` | various | MIT; WTFPL for `tree-sitter-gitcommit` | Language grammars, each behind a `lang-*` feature | Approved (D8) for the languages in [§9.2](#92-tree-sitter-integration); others need approval |
| `openssh` | 0.11.x | MIT / Apache-2.0 | SSH via system OpenSSH | Approved (D12) |
| `openssh-sftp-client` | 0.15.x | MIT | SFTP file operations | Approved (D12) |
| `agent-client-protocol-schema` (no default features) | 1.26.x | Apache-2.0 | ACP's types, carried by guru's own JSON-RPC transport; brings `derive_more`, `indexmap`, `serde_with`, `strum`, and `anyhow` (used only inside it), and turns on `serde_json`'s `preserve_order` | Approved (D14, M8, in place of the `agent-client-protocol` SDK) |
| `serde`, `toml` | 1.x | MIT / Apache-2.0 | Configuration | Approved (D10) |
| `crossterm` (feature `event-stream`) | same as ratatui | MIT | Async terminal input | Approved (B1) |
| `lsp-types` | 0.97.x | MIT | LSP types | Approved (B5) |
| `imara-diff` | 0.2.x | Apache-2.0 | Diff algorithm | Proposed |
| `nucleo` | 0.5.x | MPL-2.0 | Fuzzy matching (runs its own `rayon` pool) | Approved (B4) |
| `ignore` | 0.4.x | Unlicense / MIT | Directory walking, gitignore | Approved (B4) |
| `notify` | 9.x | CC0-1.0 | Local file watching | Approved (B2) |
| `unicode-segmentation` | 1.x | MIT / Apache-2.0 | Grapheme clusters | Approved (B1) |
| `unicode-width` | 0.2.x | MIT / Apache-2.0 | Display widths | Approved (B1) |
| `encoding_rs` | 0.8.x | (Apache-2.0 / MIT) and BSD-3-Clause | Non-UTF-8 encodings | Approved (B2) |
| `arboard` (no default features) | 3.x | MIT / Apache-2.0 | System clipboard | Approved (B2) |
| `serde_json` | 1.x | MIT / Apache-2.0 | State and recovery data | Approved (B2) |
| `clap` | 4.x | MIT / Apache-2.0 | Command-line arguments | Approved (B1) |
| `tracing`, `tracing-appender`, `tracing-subscriber` (features `fmt`, `registry`, `tracing-log`) | 0.1.x / 0.2.x / 0.3.x | MIT | Logging, written on a background thread; forwards records from crates that use `log` | Approved (B1) |
| `futures` | 0.3.x | MIT / Apache-2.0 | `BoxFuture`, stream utilities | Approved (B1) |
| `bytes` | 1.x | MIT | Chunks in environment streams | Approved (B1) |
| `blake3` | 1.x | CC0-1.0 / Apache-2.0 | Stable content hashes and file names (D37) | Approved (B2) |
| `tokio-util` | 0.7.x | MIT | Cancellation tokens, codecs | Approved (B1) |
| `slotmap` | 1.x | Zlib | Generational IDs for buffers and windows | Approved (B1) |
| `rustix` (features `std`, `fs`, `process`, `system`) | 1.x | Apache-2.0 with LLVM exception / Apache-2.0 / MIT | `access(2)`, `geteuid(2)`, advisory locks, `O_NOFOLLOW`, the host name, and `kill(2)` to suspend | Approved (B2, in place of `nix`) |
| `shlex` | 2.x | MIT / Apache-2.0 | Quoting file names inserted into shell commands ([§7.6](#76-shell-commands-and-filters)) | Approved (M2.10) |
| `tempfile` (dev) | 3.x | MIT / Apache-2.0 | Tests | Approved (B1) |
| `proptest` (dev) | 1.x | MIT / Apache-2.0 | Property tests | Approved (B1) |
| `insta` (dev) | 1.x | Apache-2.0 | Snapshot tests | Approved (B1) |
| `portable-pty` (dev) | 0.9.x | MIT | End-to-end tests of the binary in a pseudo-terminal | Approved (B1) |
| `divan` (dev, no default features) | 0.1.x | MIT / Apache-2.0 | Benchmarks | Approved (B2) |

All licenses listed are compatible with AGPL-3.0; the WTFPL is a permissive license that
places no conditions on use. The Claude ACP adapter (Apache-2.0) and the
Antigravity CLI are separate programs that guru launches, not linked dependencies.

**Native code.** tree-sitter and the grammar crates compile C (and some C++) sources with the
`cc` crate, so building guru requires a C/C++ toolchain in development, CI, and release builds.
These C sources are outside `cargo audit`'s RustSec coverage; grammar versions are pinned in
`Cargo.lock` and updated deliberately, with their changes reviewed (`AGENTS.md` §16).

---

## 25. Roadmap

Each milestone ends with all `AGENTS.md` §15 checks passing and documentation updated.

| Milestone | Deliverables | Exit criteria |
|-----------|--------------|---------------|
| **M0: Foundations** | Library/binary split; event loop; `Environment` trait with the local implementation; terminal lifecycle with `try_init`/`restore`; configuration loading; logging; panic hook; read-only file display. | Opens and scrolls a file; quits cleanly; a forced panic restores the terminal. |
| **M1: Core editing** | Buffer, transactions, undo tree; Normal/Insert/Replace/Visual modes; motions, text objects, operators, counts; registers and clipboard; dot repeat; macros with interrupts; marks and jump list; loading and saving with encodings, line endings, and the `binary` option; atomic save; external change detection; recovery snapshots, edit journal, and recovery registry. | Editing test suite and Vim differential tests pass for core commands; byte-exact round-trip tests pass, including binary files; the journal recovers all edits after `kill -9`. |
| **M2: Ex commands and layout** | Ex parser and core commands; search, `:s`, `:g`, `:sort` with the Perl-subset validation; options and `:set`; key mappings from configuration; command-line history and completion; windows, splits, tab pages, buffer list; shell commands and filters. | Ex and search test suites pass; documented deviations listed in help. |
| **M3: Presentation and navigation** | tree-sitter highlighting with injections; themes; status line and tab line; file tree sidebar; fuzzy finder; mouse support. | Highlighting meets NFR-1 on large files; picker returns first results in under 50 ms on a 100,000-file repository. |
| **M4: Quickfix and jobs** | Quickfix and location lists, `:grep`, `:make`, error formats, job management. | Built-in error formats parse fixture outputs. |
| **M5: LSP** | Server lifecycle, document sync, diagnostics, completion, hover, navigation, rename, code actions, formatting, symbols. | Works with rust-analyzer, clangd, and gopls in integration tests. |
| **M6: Git and diff mode** | Diff mode; Git status, signs, hunks, blame, index diff. | Diff mode matches Vim on fixture files; Git features work on test repositories. |
| **Checkpoint: self-hosting** | Maintainers use guru for their daily work on guru itself (local editing, LSP, Git, diff mode); defects found are fixed before M7. | Two weeks of daily use without data loss or blocking defects. |
| **M7: Remote environments** | SSH environment; devcontainer attach and start; remote LSP, Git, grep. | Full feature set works against an SSH server and a devcontainer in CI. |
| **M8: AI agent pane** | ACP client; pane UI; permissions; agent edits saved with pre-turn snapshots, review in diff mode, and reject; terminals with `checktime`; presets for Antigravity and Claude. | End-to-end tests with a fake ACP agent, including reject after an agent-run command; manual verification with both presets. |
| **M9: Persistence and 1.0** | Persistent undo and state; trust management; help documentation; performance tuning against NFRs; packaging. | All NFR targets met or revised; 1.0 release. |

M5 to M8 depend on M0 to M2 but are largely independent of each other and can be reordered.
The hex editing mode (D33) follows in a 1.x release.

---

## 26. Risks

| Risk | Impact | Mitigation |
|------|--------|------------|
| Vim compatibility is large and subtle | Users hit surprising differences | Vim differential tests from M1; documented deviations; prioritize the most-used commands. |
| Searching requires contiguous text (fancy-regex has no rope input) | Memory for one extra copy of each recently searched buffer; the first search in a large buffer copies the text (about 60 ms for 100 MiB) | Cache kept current in place and capped in total size (D41); viewport-only `hlsearch` ([§7.4](#74-search)); revisit if a chunked regex input becomes available. |
| tree-sitter grammar crates lag behind tree-sitter releases | Some languages unavailable | Pin tree-sitter to the version most grammars support; vendor grammars when needed. |
| Agents bypass ACP file access and use their own tools | Agents may read stale disk contents or write files directly | Run agents in the project environment (D24); document that agent-side tools act on disk; review buffer changes; prefer agents that use client file access. |
| Antigravity terms of service for third-party clients | Preset may be disallowed | Terms checked on 2026-12-24: they permit ACP clients ([§16.1](#161-model)); presets are configuration and can be changed without code changes. |
| ACP is evolving | Changes in the protocol's types | Use stable protocol v1 only; isolate ACP in the `acp` module; pin the schema crate's version in `Cargo.lock`; unknown session updates are skipped. |
| SSH interactive authentication | Hosts needing passwords or 2FA unusable at first | Key/agent authentication first; askpass support (open question). |
| Remote non-UTF-8 file names | Some remote files cannot be opened | Clear error; revisit with a byte-based remote path type if needed. |
| Clipboard over SSH (OSC 52) not supported by every terminal, and size-limited | Copy to the local clipboard fails | Size cap with a message ([§6.5](#65-registers-and-clipboard)); registers still work; document supported terminals. |
| `devcontainer` CLI requires Node.js | Starting devcontainers unavailable without it | Attach works without it; clear installation guidance. |
| Single crate grows large | Slow builds, blurred boundaries | Layered module rules; split into a workspace if needed. |
| Native code in grammar crates | A C toolchain is required; C code is outside `cargo audit` | Pin and review grammar updates ([§24.2](#242-dependencies)). |
| Agent changes outside ACP writes | Rejecting a turn cannot undo changes made by agent commands or the agent's own tools | `checktime` after commands; Git; documented limits ([§16.5](#165-reviewing-agent-changes)). |
| Size of 1.0 | A long time until the first usable release | Self-hosting checkpoint after M6; M5 to M8 can be reordered or trimmed ([§25](#25-roadmap)). |

---

## 27. Open Questions

| # | Question | Proposed answer |
|---|----------|-----------------|
| Q10 | Should LSP snippets be expanded with tab stops? | Plain-text insertion in 1.0; snippet navigation in 1.x. |
| Q11 | Should Vim's `:source` run files of ex commands? | Deferred; configuration covers startup needs. |
| Q13 | Is the default persistence skip list right? | As listed in [§18](#18-persistent-state); extend it with paths found during the self-hosting checkpoint. |
| Q14 | Which journal sync interval and compaction limits? | `fsync` after 1 second of idle time; compact at 1 MiB of journal or 10,000 records. Kept after the M1 benchmarks: an `fsync` costs about 4 ms, a compaction snapshot of a 10,000-line buffer about 1 ms (of 1,000,000 lines, about 90 ms, on the writer thread), and replaying 10,000 records about 70 ms. |

**Resolved during design review (2026-12-14)**

| # | Resolution |
|---|------------|
| Q4 | Untrusted projects ignore project configuration entirely and start no language servers (D29). |
| Q8 | Agent edits are saved to disk once permitted and can be rejected (D25). |

**Resolved in M3 (2026-12-22)**

| # | Resolution |
|---|------------|
| Q7 | The grammar set of [§9.2](#92-tree-sitter-integration), with `tree-sitter-containerfile` for Dockerfiles; no runtime grammar loading in 1.x. |
| Q9 | A single crate: the grammars' build time does not call for a workspace ([§24.1](#241-source-layout)). |

**Resolved in M8 (2026-12-24)**

| # | Resolution |
|---|------------|
| Q2 | Agents are installed and signed in in the environment where they run; guru forwards no environment variables of its own to them, and `[agents.<name>] environment` sets variables for an agent ([§16.2](#162-where-agents-run)). |
| Q12 | The Claude preset requires Node.js 22 or newer: the official Claude ACP adapter is an npm package. A native Anthropic Messages API client was considered and not chosen (D14). |


**Resolved in M9 (2026-12-25)**

| # | Resolution |
|---|------------|
| Q5 | Versioned JSON behind a magic number and format version, as proposed ([§5.4](#54-undo-tree)). |
| Q6 | The defaults of [§6.7](#67-options) as built, with `undofile` on. |

---

## Appendix A: Default Key Bindings for guru Features

Vim's own bindings are unchanged except where noted in [§6.8](#68-documented-deviations-from-vim).
`<Leader>` defaults to `\`.

| Keys | Command | Action |
|------|---------|--------|
| `<Leader>e` | `:Tree toggle` | Toggle the file tree |
| `<Leader>E` | `:Tree reveal` | Show the current file in the tree |
| `<Leader>f` | `:Pick files` | Find files |
| `<Leader>b` | `:Pick buffers` | Switch buffers |
| `<Leader>r` | `:Pick recent` | Recent files |
| `<Leader>/` | `:Pick grep` | Live grep |
| `<Leader>s` | `:Pick symbols` | Symbols |
| `<Leader>:` | `:Pick commands` | Commands |
| `K`, `gd`, `gD`, `grn`, `gra`, `grr`, `gri`, `grt`, `gO`, `]d`, `[d`, `<C-w>d`, `<C-s>` | `:Lsp ...` | See [§11.5](#115-features-and-default-keys) |
| `]h`, `[h` | | Next / previous Git hunk |
| `<Leader>hp` | `:Git hunk preview` | Preview hunk |
| `<Leader>hr` | `:Git hunk reset` | Reset hunk to the index |
| `<Leader>hb` | `:Git blame` | Blame the current line |
| `<Leader>hd` | `:Git diff` | Diff against the index |
| `<Leader>aa` | `:Agent toggle` | Toggle the agent pane |
| `<Leader>an` | `:Agent new` | New agent session |
| `<Leader>ac` | `:Agent add` | Add buffer or selection as context |
| `gr` (in the agent transcript) | `:Agent review` | Review the changes of the turn under the cursor |
| | `:Remote ssh {host}` | Open a tab on an SSH host |
| | `:Container up`, `:Container attach` | Start or attach to a devcontainer |
| | `:Lsp info`, `:Lsp restart` | Language server status and control |
| | `:Trust`, `:Trust show`, `:Trust revoke` | Trust or distrust the project (language servers and project configuration); list trust records |

## Appendix B: Example Configuration

```toml
# ~/.config/guru/config.toml
leader = " "

[editor]
number = true
relativenumber = true
expandtab = true
shiftwidth = 4
tabstop = 4
ignorecase = true
smartcase = true
scrolloff = 8
clipboard = "unnamedplus"

[keymap.normal]
"<C-p>" = { action = "picker.files" }
"<Leader>w" = ":w<CR>"
"Y" = "y$"

[keymap.insert]
"jk" = "<Esc>"

[theme]
name = "dark"
[theme.overrides]
Comment = { fg = "#7f8c98", italic = true }

[languages.rust]
language_servers = ["rust-analyzer"]
formatter = { command = "rustfmt", args = ["--edition", "2024"] }
format_on_save = true

[languages.python]
shiftwidth = 4
language_servers = ["basedpyright"]

[language_servers.rust-analyzer]
command = "rust-analyzer"
[language_servers.rust-analyzer.settings]
check = { command = "clippy" }

[agents.antigravity]
command = "agy"
args = ["acp"]

[agents.claude]
command = "claude-agent-acp"
review = "always"          # or "on-demand"; edits are saved to disk either way
confirm_commands = true

[agents.mine]               # any other ACP agent
command = "my-agent"
args = ["--acp"]
environment = { MY_AGENT_TOKEN = "..." }

[grep]
program = "rg --vimgrep --smart-case"

[make]
program = "cargo build --message-format=short"
error_formats = ["rustc", "mytool"]

[[make.custom_formats]]
name = "mytool"
pattern = '^(?<file>[^:]+):(?<line>\d+): (?<type>error|warning): (?<message>.*)$'

[container]
engine = "docker"          # default: "podman"

[remote]
idle_disconnect_minutes = 30

[files]
max_file_size_mib = 4096   # default: 1024
```

## Appendix C: References

- Vim documentation (`:help`), the specification for Vim-compatible behavior:
  <https://vimhelp.org/>
- Agent Client Protocol: <https://agentclientprotocol.com/>
- ACP Rust SDK: <https://github.com/agentclientprotocol/rust-sdk>
- Antigravity CLI ACP server: <https://antigravity.google/docs/cli/acp.md>
- Claude ACP adapter: <https://www.npmjs.com/package/@agentclientprotocol/claude-agent-acp>
- Language Server Protocol 3.17:
  <https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/>
- Development Containers specification and CLI: <https://containers.dev/>
- tree-sitter: <https://tree-sitter.github.io/tree-sitter/>
- ropey: <https://docs.rs/ropey>
- fancy-regex syntax: <https://docs.rs/fancy-regex>
- openssh crate: <https://docs.rs/openssh>
- ratatui: <https://ratatui.rs/>

## Appendix D: Revision History

| Date | Changes |
|------|---------|
| 2026-12-13 | Initial draft. |
| 2026-12-14 | Revised after design review. Decided: LF-only buffer text with `crlf(false)` searches (D32); `binary` option in 1.0, hex mode in 1.x (D33); agent edits saved to disk and rejectable (D25, [§16.5](#165-reviewing-agent-changes)); edit journal for crash recovery (D26, [§5.7](#57-crash-recovery)); one trust decision per project covering language servers, with config approval tied to its hash (D29, [§17.1](#171-files-and-precedence)); `mouse=nvi`. Added: release-mode contracts and fail-safe boundaries (D34, [§5.3](#53-edits-transactions-and-change-sets)); non-blocking dispatch and interruptible long-running commands ([§4.7](#47-dispatch-and-backpressure), [§4.8](#48-long-running-commands-and-interrupts)); synchronous command searches (D36, [§7.4](#74-search)); recovery registry for the panic hook; terminal handoff that stops the input reader ([§8.5](#85-terminal-features)); streaming environment I/O and container requirements ([§10.1](#101-the-environment-abstraction), [§10.4](#104-devcontainer-environment)); two-stage configuration validation ([§17.3](#173-validation)); persistence skip list (D38, [§18](#18-persistent-state)); OSC 52 output rules ([§6.5](#65-registers-and-clipboard)); character-boundary checks and blockwise edits across wide characters ([§5.3](#53-edits-transactions-and-change-sets), [§6.4](#64-command-catalog)); `log`, `bytes`, and `blake3` dependencies; self-hosting checkpoint ([§25](#25-roadmap)). |
| 2026-12-16 | Renamed project from `via` to `vied` (including config/state paths and `VIED_LOG`). Decided: Podman as the default container engine, with Docker configurable (D39, [§10.4](#104-devcontainer-environment)); Zellij as the primary terminal multiplexer, with tmux still supported (D40, [§6.5](#65-registers-and-clipboard)). Revised D34: `contracts` is declared with `override_debug`, so contracts panic in debug and test builds and are compiled out of every release build, replacing `override_log`; removed the `log` dependency. Decided D41: a bounded look-ahead for matches that span lines, and a search cache kept current in place with a total memory limit ([§7.4](#74-search), [§7.5](#75-substitute-and-global)). M0 implementation: `EnvId`, `EnvPath`, and `Location` live in `core::location` and the core's clock in `core::clock` ([§4.5](#45-module-map)); base directories are resolved without `etcetera`, which cannot take an injected environment ([§17.1](#171-files-and-precedence)); log files are opened with mode 0600 and rotated by size ([§19](#19-logging-and-diagnostics)). M0 review: LF-only `ropey` features, a maximum file size, regular files only, and lazy loading of the files named on the command line ([§5.6](#56-loading-and-saving-files), [§17.2](#172-structure)); private state directories, sanitized logs, crash reports, and standard error, and violation logging ([§19](#19-logging-and-diagnostics)); Vim's read-only rule through `access(2)` ([§5.6](#56-loading-and-saving-files)). |
| 2026-12-22 | M3 implementation. Decided D20, D21, and D31, and resolved Q7 and Q9 ([§27](#27-open-questions)). Confirmed the grammar set, with `tree-sitter-containerfile` for Dockerfiles, and recorded the syntax worker's job handling, highlighting within a frame's budget, and the `[syntax]` limits ([§9.2](#92-tree-sitter-integration), [§9.3](#93-safeguards)); the status line components, message view, themes, and terminal title ([§8.3](#83-status-line-tab-line-messages)–[§8.5](#85-terminal-features)); the file tree as a window and the picker's worker, sources, and limits, with live grep on fixed text ([§14](#14-file-browser-and-fuzzy-finder)); `[syntax]` and `[statusline]` ([§17.2](#172-structure)); recent files in the state file ([§18](#18-persistent-state)); the source layout and the approved `nucleo` and `ignore` ([§24](#24-project-structure-and-dependencies)). |
| 2026-12-22 | M4 implementation. Decided D30 with continuation patterns (G7), and added `:Job list`, `:Job stop`, and `:Job view` (G6, [§7.2](#72-initial-command-set)). Recorded the list model, the quickfix window, the `rg` fallback, how jobs run, stream, and are limited, the jump that waits for no typed key (a Vim deviation), the built-in formats, and `:cdo`'s waits ([§15](#15-quickfix-grep-and-make)); the keys of `[grep]` and `[make]` ([§17.2](#172-structure)). Then, as in Vim: location lists that stay while a window shows them, `:cdo` as `ex_listdo()`, and `:g`, `:normal`, and `:cdo` inside each other, waiting for jobs, files, and questions as frames ([§7.5](#75-substitute-and-global), [§7.6](#76-shell-commands-and-filters), [§15](#15-quickfix-grep-and-make)); shell commands inside `:g` and `:normal`, the "Press ENTER" prompt reading queued keys and ignoring the keys that scroll back, and "shell returned N" as a message ([§7.6](#76-shell-commands-and-filters)). |
| 2026-12-23 | M4 review. The rest of a command line after `|` waits for writes, reads, jobs, and shell commands as a frame, and a command that failed while it waited ends its line and its `:normal` keys; no check for changes made by others while frames wait ([§7.5](#75-substitute-and-global)). `:cdo` stops at a file that could not be read, and error formats read the first 64 KiB of a line (documented deviations); jobs decode each line by itself, are killed at once when stopped, and are waited for at exit; the `grep` fallback skips devices and counts its operands; list and job buffers stay when their window closes ([§15](#15-quickfix-grep-and-make)). |
| 2026-12-23 | M5 implementation. Decided D19 differently: `lsp-types` with guru's own JSON-RPC transport, after the spike found `async-lsp` without message limits and bounded queues (§11.2); recorded the service's lifecycle, limits, and restart policy (§11.2), root detection, document synchronization, the LSP keys (G16), popups, edits (G12, G20, G29), and file watching (§11.1, §11.4, §11.5); trust records, the project configuration's restrictions (G21), and the approved copy (§17.1); the keys of `[language_servers.<name>]` (§17.2). |
| 2026-12-23 | M5 review. The trust question lists every mapping of the project configuration and shows the whole file, no server starts before the project configuration has been looked for and read, and trust decisions cover directories by whole path components ([§17.1](#171-files-and-precedence)). A changed server configuration restarts the server (§11.2). Workspace edits prefer `documentChanges`, apply each document's edits in turn, and are refused for versions a server no longer has or buffers changed while files were read (G20); completion filters as the user types, each item replacing its own range, and an item's other edits join the Insert undo step (§11.5); the LSP keys give way to longer and `<nowait>` mappings of the user's (G16); file watching walks directories on blocking threads and leaves out hidden and ignored new ones (§11.5). |
| 2026-12-23 | M6 implementation. Decided D18 (in trusted projects only) and D22 (histogram by default); recorded diff groups, filler lines, collapsed regions, the background comparison, and the refused 'diffopt' items ([§13](#13-diff-mode)); the Git service's environment, limits, watching, and polling, the signs, blame, and `[git]` ([§12.3](#123-implementation)); "Show differences" in the recovery prompt (§5.7) and the `:Trust` diff (§17.1). |
| 2026-12-24 | M7 implementation. Resolved Q1 (the askpass helper, hardened as G23) and Q3 (the names as proposed, with `//` for a root directory `~`), and recorded the remote naming, the working directory as a location, command lines that wait for a connection, and the registry's factory, states, and idle disconnect ([§10.1](#101-the-environment-abstraction)); the SSH master guru starts itself, control sockets, the POSIX process wrapper, and backups beside remote files ([§10.3](#103-ssh-environment)); container users, the shell-less mode, and `openat` host paths (G22, [§10.4](#104-devcontainer-environment)); `[remote]` and `[container]` ([§17.2](#172-structure)). The integration tests start their own `sshd` instead of an SSH server container. |
| 2026-12-24 | M7 review. Bind mounts are verified before their host paths are used, and host writes need the container's user to be guru's ([§10.4](#104-devcontainer-environment)); `:Container up` needs a trusted folder; startup waits for the connections its names need; connections whose files are shown stay open ([§10.1](#101-the-environment-abstraction)). |
| 2026-12-24 | M8 implementation. Decided D14's transport (`agent-client-protocol-schema` with guru's own JSON-RPC transport, after the spike found the SDK without message limits and bounded queues) and D24, resolved Q2 and Q12, and recorded the check of Antigravity's terms ([§16.1](#161-model), [§16.2](#162-where-agents-run), [§26](#26-risks)); the service and the core's messages, sign-in through a terminal, and prompts with context ([§16.3](#163-protocol-usage)); the pane as two windows with the header in the transcript's status line and questions as one-key prompts ([§16.4](#164-pane-layout-and-interaction)); write permissions, saves, review tab pages, and retried rejects ([§16.5](#165-reviewing-agent-changes)); limits and timeouts ([§16.6](#166-failure-handling)); the keys of `[agents.<name>]` ([§17.2](#172-structure)). |
| 2026-12-25 | M8 review. Agents' requests are served only during a turn, at most 256 wait for the user, and the command queue keeps room for answers; permissions allow writes for edit calls and one command for execute calls; `session/load`'s replay is not shown again ([§16.3](#163-protocol-usage)); links to nothing count as outside the project, failed saves stay the agent's, new files get their directories, and clean starts are formatted ([§16.5](#165-reviewing-agent-changes)); environment values stay off command lines ([§16.2](#162-where-agents-run)). |
| 2026-12-25 | M9 implementation. Resolved Q5 (versioned JSON) and Q6 (`undofile` on); recorded the undo file format, when undo files are written and read, their validation, and wall-clock undo times ([§5.4](#54-undo-tree)); the registers, marks, and lists in the state file, with their limits, times, and restoring ([§18](#18-persistent-state)). The M9.5 review of the security model is `designs/security_review_2026-12-25.md`. |
| 2026-12-25 | Renamed the project from `vied` to `guru`: the crate and its binary, the configuration, state, cache, and runtime directories (`$XDG_CONFIG_HOME/guru` and the others), a project's `.guru/` directory, the environment variables (`GURU_LOG`, `GURU_ASKPASS_SOCKET`, `GURU_ASKPASS_TOKEN`), and the undo files' magic number (`GURUUNDO`). Nothing was released under the old name, so nothing reads the old directories. |
