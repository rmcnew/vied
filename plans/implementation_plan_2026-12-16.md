# guru: Implementation Plan

| | |
|---|---|
| **Status** | Draft for maintainer review |
| **Date** | 2026-12-16 |
| **Implements** | [guru: Initial Design](../designs/initial_design_2026-12-13.md), revision of 2026-12-16 |
| **Related documents** | [AGENTS.md](../AGENTS.md), [rust-instructions.md](../rust-instructions.md) |

This plan breaks the roadmap in design §25 into ordered phases that can each be reviewed on
their own. For each phase it lists the work, the tests that prove the work is done, and the
decisions and dependency approvals needed first. It also proposes changes to what each
milestone contains and to some behavior that the design and `AGENTS.md` state
([§2.3](#23-proposed-changes-to-the-design-and-agentsmd)), and lists gaps in the design that
need an answer before the phase that depends on them
([§17](#17-design-gaps-and-proposed-resolutions)).

---

## Table of Contents

1. [How to Use This Plan](#1-how-to-use-this-plan)
2. [Plan Summary](#2-plan-summary)
3. [Rules for Every Phase](#3-rules-for-every-phase)
4. [M0: Foundations](#4-m0-foundations)
5. [M1: Core Editing](#5-m1-core-editing)
6. [M2: Ex Commands and Layout](#6-m2-ex-commands-and-layout)
7. [M3: Presentation and Navigation](#7-m3-presentation-and-navigation)
8. [M4: Quickfix and Jobs](#8-m4-quickfix-and-jobs)
9. [M5: Language Server Protocol](#9-m5-language-server-protocol)
10. [M6: Git and Diff Mode](#10-m6-git-and-diff-mode)
11. [Checkpoint: Self-Hosting](#11-checkpoint-self-hosting)
12. [M7: Remote Environments](#12-m7-remote-environments)
13. [M8: AI Agent Pane](#13-m8-ai-agent-pane)
14. [M9: Persistence and 1.0](#14-m9-persistence-and-10)
15. [Requirements Traceability](#15-requirements-traceability)
16. [Risk Spikes](#16-risk-spikes)
17. [Design Gaps and Proposed Resolutions](#17-design-gaps-and-proposed-resolutions)
18. [Revision History](#18-revision-history)

---

## 1. How to Use This Plan

- **The design is the specification.** This plan decides order, granularity, and verification.
  Where the plan needs the design (or `AGENTS.md`) to change, the change is listed in
  [§2.3](#23-proposed-changes-to-the-design-and-agentsmd) or
  [§17](#17-design-gaps-and-proposed-resolutions); once the maintainer accepts it, the document
  is updated (design §1.1).
- **References.** "Design §5.7" is a section of the design document and "AGENTS §7" a section of
  `AGENTS.md`. D*n* and Q*n* are the design's decisions (design §2) and open questions
  (design §27). A*n*, B*n*, G*n*, and S*n* are this plan's proposed design changes, dependency
  batches, design gaps, and risk spikes.
- **Phases.** Each milestone is split into phases with stable IDs such as M1.6. A phase is
  reviewed as one pull request or a short series of them and ends with every check passing. Use
  the phase ID in branch names, pull request titles, and commit message bodies.
- **Phase entries** name the design sections and prerequisite phases, then list the work and
  its verification: tests, contracts, and the condition that ends the phase.
- **Sizes** are relative, not calendar estimates: **S** is one focused pull request, **M** a few,
  **L** a series, and **XL** a milestone to split further when it starts.
- **Tracking.** Track progress with one issue per phase. This document changes only when scope,
  order, or decisions change.

---

## 2. Plan Summary

### 2.1 Milestones

| Milestone | Phases | Size | Requires | Outcome |
|-----------|--------|------|----------|---------|
| M0 Foundations | M0.1–M0.9 | L | — | Every layer exists in thin form: a local file opens, displays safely, and scrolls; the editor exits cleanly and restores the terminal after a panic. |
| M1 Core editing | M1.1–M1.13 | XL | M0 | A single-window, Vim-compatible editor with registers, macros, safe saves, and crash recovery. |
| M2 Ex commands and layout | M2.1–M2.11 | XL | M1 | Ex commands, Perl-syntax search and substitute, mappings, windows and tab pages, shell filters, help, persistent history. |
| M3 Presentation and navigation | M3.0–M3.8 | L | M2 | tree-sitter highlighting, themes, gutter and status line, mouse, file tree, fuzzy finder. |
| M4 Quickfix and jobs | M4.1–M4.3 | M | M2, M3.8 | Quickfix and location lists, `:grep`, `:make`, error formats, cancellable jobs. |
| M5 LSP | M5.0–M5.8 | XL | M3, M4 | Project trust and the LSP feature set. |
| M6 Git and diff mode | M6.1–M6.5 | L | M3 | Diff mode; Git status, signs, hunks, and blame. |
| Checkpoint | — | — | M5, M6 | Two weeks of daily use of guru on guru. |
| M7 Remote environments | M7.0–M7.6 | L | M4 (M5, M6 for full verification) | SSH hosts and devcontainers with the full feature set. |
| M8 AI agent pane | M8.0–M8.5 | L | M3, M6 | ACP client with permissions and reviewable, rejectable edits. |
| M9 Persistence and 1.0 | M9.1–M9.6 | L | All | Persistent undo and state, documentation, NFR targets, release. |

### 2.2 Dependencies and ordering

```mermaid
flowchart LR
    M0[M0 Foundations] --> M1[M1 Core editing]
    M1 --> M2[M2 Ex commands and layout]
    M2 --> M3[M3 Presentation and navigation]
    M2 --> M4[M4 Quickfix and jobs]
    M3 -. picker .-> M4
    M3 --> M5[M5 LSP]
    M4 --> M5
    M3 --> M6[M6 Git and diff mode]
    M5 --> CP{{Self-hosting checkpoint}}
    M6 --> CP
    CP --> M7[M7 Remote environments]
    CP --> M8[M8 AI agent pane]
    M6 -- diff review --> M8
    M7 --> M9[M9 Persistence and 1.0]
    M8 --> M9
```

Design §25 says that M5 to M8 depend only on M0 to M2. In practice there are more links:

- M5 uses the picker (M3.8) for code actions and symbols, the sign column (M3.5), and quickfix
  and location lists (M4.1) for references and diagnostics.
- M6 uses the sign column (M3.5) and the file tree (M3.7).
- M8 reviews agent changes in diff mode (M6.2) and renders Markdown with highlighting (M3.3).
- M7 can start any time after M4. Its exit criterion (the full feature set works remotely)
  covers whatever exists by then, so it stays after the checkpoint, as in the design.

M5 and M6 can therefore swap, and M7 can move earlier; M8 must follow M6.

**Parallel work.** With several contributors, these streams are largely independent after M0:

1. Core editing: M1.1–M1.10, then M2.1–M2.9. Pure `core` code, tested without a terminal.
2. Files and safety: M1.11 and M1.12 (once M1.4 exists), then M2.11 (`files`, `persist`,
   `env`).
3. Presentation: M3.3–M3.6, once M2.9 has settled the layout model.
4. Risk spikes S4 to S7 ([§16](#16-risk-spikes)), as time-boxed explorations ahead of their
   milestones.

### 2.3 Proposed changes to the design and AGENTS.md

A1 to A9 keep the design's architecture but move work between milestones or add test
infrastructure; once accepted, they are reflected in design §25, and A8 and A9 also in design
§23. A10 to A13 change rules or behavior that `AGENTS.md` or the design states, because the plan
review showed that behavior to be wrong for the tools in use or unsafe; once accepted, they are
reflected in the sections they name. Each change needs the maintainer's agreement.

| # | Change | Reason |
|---|--------|--------|
| A1 | The option registry (without `:set`) moves from M2 to M0.4. | Rendering and editing need `tabstop`, `wrap`, `scrolloff`, `shiftwidth`, and `iskeyword` before M2, and configuration validates `[editor]` entries through the registry (design §17.3). |
| A2 | The ex command registry ships in M0.8 with `:q` and gains `:w`, `:e`, `:wq`, and `:x` in M1.11; M2.1 adds ranges, the full grammar, and the remaining commands. | The M0 and M1 exit criteria need quitting and saving. Building on the final `CommandSpec` registry avoids throwaway code. |
| A3 | The persistence skip-list matcher moves to M1.12. | Recovery data for skip-list paths goes to the runtime directory (D38), and recovery is in M1. |
| A4 | The persistent state store (`state.json`) moves to M2.11 and first persists command-line and search history. Recent files join in M3.8 and trust records in M5.1; M9.2 adds registers, marks, jump and change lists, and last positions. | History persistence is part of design §7.3, `:Pick recent` (M3) reads recent files from persistent state, and trust records (M5) live there. |
| A5 | Project trust and project configuration move from M9 to M5.1. | No language server may start in an untrusted project (design §11.1, D29), so trust must exist before the first server starts. |
| A6 | `:help` and `runtime/doc/` move to M2.2; M9.3 completes the documentation. | The M2 exit criterion lists deviations in help. With help available early, every later phase documents its own features. |
| A7 | Features that need diff mode before M6 ship without it and are connected in M6.5: "show differences" in the recovery prompt (design §5.7) and the `:Trust` configuration diff (design §17.1). | Diff mode arrives in M6. |
| A8 | Tests that need real external programs (language servers in M5.8, an SSH server and containers in M7.6) are marked `#[ignore = "requires ..."]` and run with `cargo test -- --ignored`, in dedicated CI jobs and in the devcontainer, which has these programs. | AGENTS §13 requires hermetic tests, while design §23 and the M5 and M7 exit criteria require real servers. This keeps the default suite hermetic and still runs the real-server tests in CI. |
| A9 | A pseudo-terminal harness (M0.8) runs the real binary in end-to-end tests. | It proves that a panic restores the terminal (M0) and that `kill -9` loses no journaled edits (M1), and it measures keystroke-to-frame latency (design §22). It needs a dev-dependency approval ([§3.3](#33-dependency-approvals)). |
| A10 | Contracts whose `old()` expressions are costly are wrapped in `cfg_attr`: `#[cfg_attr(debug_assertions, ensures(...))]`, or `#[cfg_attr(test, test_ensures(...))]` for test-only contracts; helpers used only inside them carry the same `cfg`. Recorded in AGENTS §7.3 on 2026-12-16, together with D34. | Verified with `contracts` 0.6.11: `old()` expressions are evaluated in every build, including release builds in which the contract itself is compiled out, and even for `test_*` contracts. The wrapped forms add no warnings in debug or release builds, and contract tests still panic (also verified). |
| A11 | File loading never reads a file twice to settle its encoding or line endings: when invalid UTF-8 or a bare LF appears late, the text read so far is converted in memory (valid UTF-8 maps back to exactly the bytes read, and the removed CRs stood before every line break so far). Changes design §5.6. | Design §5.6 restarts the read, which streams a large file twice (over SSH in M7) and can mix two versions of a file that changes during the read. |
| A12 | Untrusted projects run no `git` automatically: no status, signs, blame, or `git ls-files`. The repository is detected by looking for `.git`, and Git features start once the project is trusted. Changes design §12 and §17.1. | Verified with git 2.53: in a repository the user owns, `git status` runs the `core.fsmonitor` command and the filter drivers configured in `.git/config`, so opening a file from an unpacked archive would run its code. `-c core.fsmonitor=false` does not stop the filter drivers. |
| A13 | Live grep (`:Pick grep`) runs an argument vector (configurable; default `rg --vimgrep --smart-case`, else `grep -rn`) with the query after `-e` and `--` before the paths, never `grepprg` through a shell. Changes design §14.2. | Live grep runs on each keystroke of text the user means as a pattern, not as shell code. Through a shell, a query such as `$(...)` would run commands; without `-e`, a query such as `--pre=sh` would become an `rg` option. |

---

## 3. Rules for Every Phase

### 3.1 Definition of done

A phase is done when all of the following hold:

1. All six commands in AGENTS §15 pass with no warnings, locally and in CI.
2. Every new public item has rustdoc with `# Errors` and `# Panics` sections where applicable,
   and examples that use `?` (AGENTS §14).
3. New module boundaries carry contracts, and important contracts have `#[should_panic]` tests
   (AGENTS §7.5). Input from outside the program is validated with `Result`, never with a
   contract. Release builds compile contracts out (D34), so where the body would then panic or
   corrupt data (for example by indexing a rope or slot map out of range), it repeats the cheap
   check, logs the violation, and returns an error or clamps (design §5.3). Contracts with
   costly `old()` expressions are wrapped as A10 describes, and contract tests carry the
   `ignore` attribute of AGENTS §7.5.
4. Vim behavior is tested, with the relevant `:help` tag in the test name or a comment. From
   M1.3 on, new Normal, Visual, Insert, and ex behavior has Vim differential cases, and every
   intentional difference is in the deviation list.
5. New options, ex commands, key bindings, and configuration keys are in the option registry,
   command registry, default keymaps, and configuration validation. From M2.2 on, they also have
   help pages.
6. `AGENTS.md` is updated as AGENTS §18 requires: new conventions
   ([§3.2](#32-conventions-to-establish)), core crate versions (AGENTS §8.3), new top-level paths
   (AGENTS §3), and new verification steps (AGENTS §4 and §15, and `git-hooks/pre-commit`).
7. If the implementation diverges from the design, the design document is updated in the same
   pull request.
8. Nothing is stubbed: no `todo!()` or `unimplemented!()`. Trait methods, commands, and options
   are added in the phase that implements them.
9. The security rules of design §21 hold for the new code: text from outside the program
   reaches the terminal only through the sanitizer (M0.7), including the terminal title; every
   message, log, or output stream read from another process or connection has a byte limit
   (G28); paths that language servers and agents send are confined (G20); and nothing runs
   automatically because of the content of an untrusted project (A12).

### 3.2 Conventions to establish

| Convention | Phase | Record in |
|------------|-------|-----------|
| Crate-level `Error` in `src/error.rs`, re-exported as `guru::Error`; one error enum per module, joined with `#[from]` | M0.1 | AGENTS §6.1 |
| Module layout of design §24.1, with each module created when first needed | M0.1 | AGENTS §3 |
| `tests/layering.rs` enforces the layer rules of design §4.2 | M0.1 | AGENTS §8.2 |
| Contracts with costly `old()` expressions are wrapped in `cfg_attr` (A10); contract tests are skipped without debug assertions | Recorded 2026-12-16 | AGENTS §7.3, §7.5 |
| Environment variables are read through an injected lookup, so tests never call `std::env::set_var` (which is `unsafe` in edition 2024) | M0.2 | AGENTS §13 |
| Test fakes (`MemoryEnv`, scripted processes, fake language server, fake ACP agent) live in `src/testing/`, compiled under `#[cfg(any(test, feature = "test-util"))]` and marked `#[doc(hidden)]`. `--all-features` builds them as library code, so they follow production rules (no `unwrap` or `expect`) and use only the library's own dependencies; helpers that need a dev-dependency live in `tests/support/`. Integration tests that use them declare `required-features = ["test-util"]`. | M0.5 | AGENTS §13 |
| One conformance suite that every `Environment` implementation passes | M0.5 | AGENTS §13 |
| Rendering snapshot tests with `insta` (CI already sets `INSTA_UPDATE=no`) | M0.7 | AGENTS §13 |
| One sanitizer (`ui::sanitize`) for all text from outside the program, used by every widget and the terminal title | M0.7 | AGENTS §8.4 |
| The core reads time only through an injected `Clock` trait (G4) | M0.8 | AGENTS §8.2 |
| Pseudo-terminal end-to-end tests (A9) | M0.8 | AGENTS §13 |
| Test-only hooks in the binary (`:DebugPanic`) need both the `test-util` feature and `GURU_TEST_HOOKS=1` | M0.8 | AGENTS §13 |
| Each subsystem adds its configuration section in the phase that introduces it | M0.9 | AGENTS §8 |
| Editing test harness format, Vim differential runner, and deviation list | M1.3 | AGENTS §10, §13 |
| One confirmation-prompt overlay for every choice the editor asks the user to make | M1.11 | AGENTS §8.4 |
| Benchmarks in `benches/`, using the approved benchmark crate | M1.13 | AGENTS §13 |
| Help pages in `runtime/doc/`; a test requires help for every option and ex command | M2.2 | AGENTS §14 |
| Tests of real external programs use `#[ignore]` and run in dedicated CI jobs (A8) | M5.8 | AGENTS §13, §15 |

### 3.3 Dependency approvals

Core-stack crates (AGENTS §8.3) are added without approval in the phase that first uses them,
and their versions are then recorded in AGENTS §8.3. Other crates need approval (AGENTS §12).
Asking for each batch before its milestone starts keeps phases from stalling.

| Batch | Before | Crates | Notes |
|-------|--------|--------|-------|
| B1 | M0.2 | `clap`, `tracing`, `tracing-subscriber`, `tracing-appender`, `etcetera`, `futures`, `bytes`, `tokio-util`, `slotmap`, `unicode-segmentation`, `unicode-width`, `crossterm` (feature `event-stream`, ratatui's version); dev: `tempfile`, `insta`, `proptest`, a pseudo-terminal crate | Approved 2026-12-16, with `portable-pty` as the pseudo-terminal crate. `etcetera` turned out not to be needed: it reads the process environment directly, so `app::paths` resolves the XDG directories from an injected lookup instead. |
| B2 | M1.1 | `encoding_rs`, `blake3`, `serde_json`, `notify`, `arboard`, `nix`; dev: a benchmark crate | Approved 2026-12-17 with `rustix` in place of `nix` and `divan` as the benchmark crate; `arboard` is built without default features. Besides suspend, `nix` would have provided advisory locks (G8, M2.11), `openat` with `O_NOFOLLOW` (G22), and peer credentials (G23); `rustix` covers the first two. |
| B3 | M2.10 | A shell-quoting crate, such as `shlex` | Not in design §24.2 (G11); a small, well-tested function is the alternative. Approved in M2.10 with `shlex`. |
| B4 | M3.0 | `nucleo`, `ignore`, and any grammar crate beyond design §9.2's list | Grammar crates for the design §9.2 languages are approved. Approved 2026-12-22 with `nucleo` 0.5, `ignore` 0.4, and `tree-sitter-gitcommit` under the WTFPL; `tree-sitter-containerfile` covers Dockerfiles, because `tree-sitter-dockerfile` needs tree-sitter 0.20. |
| B5 | M5.0 | `lsp-types`, `async-lsp` | Approved 2026-12-23 with `lsp-types` 0.97 alone: the spike found `async-lsp` without message limits or bounded queues, and guru frames JSON-RPC itself (D19). |
| B6 | M6.1 | `imara-diff` | Approved 2026-12-23: `imara-diff` 0.2 (Apache-2.0), default features off; it brings `hashbrown` and `memchr`. |
| B7 | M7.3 | `zeroize` | Clears typed passwords and passphrases from memory (G23). Approved 2026-12-24 with `zeroize` 1.9 (Apache-2.0 OR MIT), `alloc` only. |
| B8 | M8.0 | `agent-client-protocol-schema` in place of the `agent-client-protocol` SDK | Approved 2026-12-24 with version 1.26 (Apache-2.0), default features off (no `schemars`): the spike (S7) found the SDK reading lines without a size limit and queueing messages in unbounded channels, so guru carries the schema's types over its own JSON-RPC code, as M5 did with `lsp-types` (D14). It brings `derive_more`, `indexmap`, `serde_with`, `strum`, and `anyhow` (inside it only), and turns on `serde_json`'s `preserve_order` for the whole build. `Cargo.lock` also lists optional dependencies of `serde_with` that are never built (Cargo records them for its weak dependency features), among them `chrono`, for which `cargo audit` warns that it is unmaintained (RUSTSEC-2026-0543); `cargo tree -i chrono` finds no use of it. |
| — | M0 review | `rustix` (features `std`, `fs`) | Approved 2026-12-16 for `access(2)` (read-only detection). It was already in the tree through crossterm, at the same version. It also wraps `openat` with `O_NOFOLLOW` and `flock`, so B2 should check which of `nix`'s uses remain. |

`openssh` and `openssh-sftp-client` (M7) and `agent-client-protocol` (M8) were core-stack crates;
M8 uses `agent-client-protocol-schema` in place of the latter (B8).

### 3.4 Decisions by phase

| Before | Decision | Source | Proposed answer |
|--------|----------|--------|-----------------|
| M0.1 | Accept this plan's changes to the design and `AGENTS.md` | A1–A9, A11–A13 | — (A10 is recorded) |
| M0.1 | Single crate with a thin binary | D31, Q9 | Yes; revisit in M3.0 |
| M0.2 | Log-level precedence | G17 | `--log-level`, then `GURU_LOG`, then `[log] level`, then `warn` |
| M0.3 | Display of bidirectional control characters | G15 | Hex, like other non-printable characters |
| M0.4 | Option defaults, including `hidden` and `history` | D27, Q6, G1, G2 | Design §6.7; `hidden` on and `history=10000`, as in Neovim |
| M0.5 | `EnvPath` for non-UTF-8 local paths | G3 | Bytes for local paths; validated UTF-8 for remote paths |
| M0.8 | Effect dispatch; time in the core | D35, G4 | As designed; injected `Clock` |
| M1.5 | Clipboard; clipboard reads from the synchronous core | D23, G5 | As designed; the text is read before the command runs, with input held meanwhile |
| M1.11 | Content hashing; directory `fsync`; characters the encoding cannot represent | D37, G14, G27 | BLAKE3; `fsync` the directory after the rename; fail the write with E513 |
| M1.12 | Skip list and its gaps; journal tuning; owner check | D38, Q13, Q14, G26, G8 | As designed and extended by G26; an advisory lock on the recovery data |
| M2.1 | Capitalized guru commands | D28 | As designed |
| M2.2 | Help page format | G18 | Markdown subset with explicit tags |
| M2.4 | Synchronous command searches | D36 | As designed |
| M2.10 | Shell-quoting crate; limits on process output | B3, G28 | `shlex`; configurable byte limits |
| M3.0 | Grammar set; runtime grammar loading; crate layout | D20, Q7, Q9 | As designed; no runtime loading in 1.x; decide from measured build times |
| M3.3 | Where highlight queries run | G13 | While building the view, with limits; move to the worker if NFR-1 fails |
| M3.5 | Terminal title text | G25 | Sanitized and length-limited |
| M3.8 | Fuzzy matcher | D21 | `nucleo` |
| M4.2 | Regex error formats; multi-line formats | D30, G7 | As designed; continuation patterns |
| M4.3 | `:Job` command | G6 | `:Job list`, `:Job stop`, and `:Job view` |
| M5.0 | LSP transport; tests of real servers | D19, A8 | As designed; `#[ignore]` plus a CI job |
| M5.1 | Limits on project configuration; trust prompt | G21 | Sensitive keys ignored; the prompt lists every command |
| M5.5 | Scope of LSP default mappings | G16 | Buffer-local, added when a server attaches |
| M5.6 | Snippets | Q10 | Plain text in 1.0 |
| M5.7 | `format_on_save`; edit confinement; resource operations | G12, G20, G29 | See G12, G20, and G29 |
| M6.1 | Diff library | D22 | `imara-diff` |
| M6.3 | Git access | D18, A12 | `git` CLI, in trusted projects only |
| M7.0 | SSH interactive authentication; remote naming; askpass hardening; name validation; container links | Q1, Q3, G22, G23, G24 | The askpass helper (Q1, G23); the names as proposed (Q3, G24); G22 with `rustix`'s `openat` in place of `nix` |
| M8.0 | Where agents run; agent credentials; Node.js for Claude; Antigravity terms; path confinement; ACP transport | D24, Q2, Q12, design §26, G20, D14 | As proposed in design §27 and in G20; decided 2026-12-24 as proposed, with the Antigravity preset kept (its terms permit ACP clients) and the schema crate with guru's own transport (B8) |
| M9.1 | Undo file format | Q5 | Versioned JSON; decided 2026-12-25 as proposed, with `undofile` on (Q6) |

Q11 (`:source`) stays deferred. Decided on 2026-12-16 for M0, as proposed: A1–A9, D31, D35, G1,
G2, G3, G4, G15, and G17. Also decided on 2026-12-16: G9 (design D34: contracts are compiled
out of every release build) and G19 (design D41: bounded look-ahead for matches that span
lines). Decided on 2026-12-17 for M1, as proposed: D23 (OSC 52 inside SSH sessions), D37, D38,
Q13, Q14, G5 (100 ms timeout), G8 (`flock`), G14, G26, and G27. Decided on 2026-12-22 for M3,
as proposed: D20, D21, Q7 (no runtime grammar loading in 1.x), Q9 (a single crate, after the
build times of M3.0), G13 (queries while building the view, with a match limit and a time
budget, cached per revision), and G25. Decided on 2026-12-22 for M4: D30 and G7 as proposed
(regex error formats with continuation patterns), and G6 with `:Job view` added; `:make` and
`:grep` show their output in a window at the bottom and go to the first entry only if no key
was typed meanwhile (a Vim deviation, see the M4 notes). Decided on 2026-12-23 for M5: D19 with
guru's own transport over `lsp-types` (see the M5 notes), and A8, G12, G16, G20, G21, G29, and
Q10 as proposed. Decided on 2026-12-23 for M6, as proposed: D18 (the `git` program, in the
buffer's environment, in trusted projects only) and D22 (`imara-diff`, histogram by default,
a documented deviation from Vim's `myers`).

### 3.5 CI evolution

| Phase | Change to `.github/workflows/` (and to `git-hooks/pre-commit` where it applies) |
|-------|-------------------------------------------------------------------------------|
| M0.1 | Add `cargo test --locked --doc --all-features` (AGENTS §15 step 2; the workflow does not run doctests today). Run the job on macOS as well as Ubuntu (NFR-8). Add a release build: `cargo build --release --locked`. |
| M0.7 | Fail if `cargo tree --locked --duplicates` lists `crossterm` (AGENTS §8.4). |
| M0.8 | Release-mode smoke test: `cargo test --release --locked --test release_contracts`. The test calls functions guarded by `#[requires]` with input that violates their contracts and checks that their own checks return errors instead of panicking (contracts are compiled out of release builds, D34). It needs no `test-util` feature; in debug builds the file compiles to no tests. |
| M1.3 | Install `vim`; the Vim differential tests fail in CI when `vim` is missing. |
| M1.13 | Optional scheduled benchmark job (`--all-targets` already builds the benchmarks). |
| M3.0 | Confirm the C/C++ toolchain on both runners; cache grammar builds. |
| M5.8 | `lsp-servers` job: installs rust-analyzer, clangd, and gopls and runs the ignored LSP tests. |
| M7.6 | `remote` job: SSH server container, Podman, devcontainer CLI; runs the ignored remote tests. |
| M9.5 | Optional fuzzing job (nightly toolchain, `cargo-fuzz`). Done as `fuzz.yml`: the property-test fuzz targets with many cases, weekly, on the stable toolchain (`cargo-fuzz` needs a dependency that is not approved). |
| M9.6 | Release workflow that builds binaries for the NFR-8 platforms. Done as `release.yml`. |

---

## 4. M0: Foundations

**Goal.** A thin but correct version of every layer: the binary starts a tokio runtime, loads
configuration, reads a local file through the `Environment` abstraction, displays it safely,
scrolls, and exits cleanly, restoring the terminal even after a panic.

**Before starting:** batch B1 approved; A1–A9 accepted or rejected; D31 confirmed.

**Status:** done on 2026-12-16. Notes on the implementation, recorded in the design where they
change it:

- `EnvId`, `EnvPath`, and `Location` live in `core::location`, and the `Clock` in
  `core::clock`, because the core needs them and may not depend on services (design §4.5).
- The XDG directories are resolved by `app::paths` rather than `etcetera` (see B1).
- The log file is opened by guru with mode 0600 and rotated by size at startup;
  `tracing-appender` provides only the non-blocking writer, because its rolling appender cannot
  set file modes (design §19).
- The cursor rule of M0.3 is a postcondition of `Editor::handle`, the core's entry point,
  rather than an invariant on the window type, which does not hold the text.
- Scrolling commands keep the cursor within the window and its `scrolloff` margins instead of
  scrolling back to the cursor, as Vim's `cursor_correct()` does; the exact behavior near the
  ends of the buffer is pinned against real Vim by the differential tests in M1.3.
- An error message stays visible until a key is pressed, so that configuration errors found
  at startup are not replaced at once by the file's load message.
- The pseudo-terminal harness rebuilds the screen from the output stream (ratatui writes only
  changed cells), and tests check what is on screen.
- After the M0 code review: `ropey` is built without its default features, so LF is the only
  line break; only the file the window shows is read at startup, as in Vim, and a request the
  file queue cannot take fails that buffer's load with a "busy" error instead of leaving it in
  Loading; files over `[files] max_file_size_mib` (default 1024 MiB) are refused; only regular
  files are opened; `..` after a symbolic link is kept, as Vim's `simplify()` does; the event
  loop holds at most 1024 queued events and the command line at most 64 KiB; duplicate option
  names in `[editor]` are reported; fail-safe branches log violations through
  `core::violation`; the state directories are private and refuse symbolic links; and logs,
  crash reports, and standard error are sanitized (design §5.6, §19). A file is read-only by
  Vim's rule: it has no write permission bits, or `access(2)` (through `rustix`) denies the
  user write access.

| Phase | Title | Size | Requires |
|-------|-------|------|----------|
| M0.1 | Crate skeleton, conventions, and CI baseline | S | — |
| M0.2 | Command line, paths, logging, and panic hook | M | M0.1 |
| M0.3 | Text foundations | M | M0.1 |
| M0.4 | Option registry | S | M0.1 |
| M0.5 | Environment abstraction and local environment | M | M0.1 |
| M0.6 | File loading | M | M0.3, M0.5 |
| M0.7 | Terminal, input decoding, and rendering | L | M0.3, M0.4 |
| M0.8 | Event loop and application wiring | L | M0.2, M0.6, M0.7 |
| M0.9 | Configuration loading | M | M0.2, M0.4, M0.8 |

### M0.1 Crate skeleton, conventions, and CI baseline (S)

*Design:* §4.2, §4.5, §24.1, D31, D34.

- Create `src/lib.rs` with crate documentation that lists each dependency and its purpose
  (AGENTS §12). Reduce `src/main.rs` to: parse arguments, build the runtime, call
  `guru::app::run`, restore the terminal, and map the result to an exit code. Remove the
  placeholder `println!`.
- Create `src/error.rs` with the crate-level `Error` (`thiserror`), re-exported as
  `guru::Error`. Module error enums join it with `#[from]` as modules appear.
- Create only the modules that M0 needs (`app`, `core`, `ui`, `env`, `files`, `config`), laid out
  as in design §24.1.
- Add `tests/layering.rs`, which checks the layer rules of design §4.2 on source text with
  comments and string literals removed. It fails if a file under `src/core/` refers to `tokio`,
  `ratatui`, `crossterm`, `std::fs`, `std::process`, `std::net`, `std::env`,
  `std::time::Instant`, `std::time::SystemTime`, or a service module (`std::env` and the clocks
  enforce M0.2's injected environment lookup and G4's `Clock`); if a file under `src/ui/` refers
  to a service module; or if a service module refers to `crate::ui`, `ratatui`, or `crossterm`.
- `Cargo.toml` already declares `contracts` with `override_debug` (D34), and AGENTS §7 already
  records the contract rules, including A10.
- Apply the M0.1 CI changes in [§3.5](#35-ci-evolution).
- Record the conventions of this phase in `AGENTS.md`.

*Verification:* the layering scanner has unit tests with offending and acceptable samples,
including forbidden names inside comments and strings, which must not count; all checks pass on
Ubuntu and macOS; the release job builds.

### M0.2 Command line, paths, logging, and panic hook (M)

*Design:* §4.6 steps 1–4, §18, §19.

- Command-line arguments with `clap`: `[files...]`, `--clean`, `--log-level`, `--version`, and
  `--help`. Other options arrive with their features: `-b` and `-R` (M1.11), `-r` (M1.12),
  `+{N}` (M2.1), `+/{pattern}` (M2.4), `-o`, `-O`, and `-p` (M2.9), and `-d` (M6.2).
- `app::paths`: base directories from `etcetera`'s XDG strategy on Linux and macOS (config,
  state, cache, and runtime, where the runtime directory may be absent). guru's directories
  are created with mode 0700 when first needed, and the files guru writes there (logs, crash
  reports) with mode 0600. Path and log-level resolution take the
  environment as an argument (an injected lookup), so tests never set process variables.
- Logging: `tracing-subscriber` with `tracing-appender` writing rotating files to
  `$XDG_STATE_HOME/guru/log/`, initialized with `try_init()`, which also forwards records from
  dependencies that use the `log` crate. Level precedence as in G17. Logging starts before
  configuration is read, so the configured level is applied later through a reload handle.
- A small tracing layer keeps the most recent log lines in memory for crash reports.
- Panic hook, installed before `ratatui::try_init()` (design §4.6 step 4). A panic inside the
  hook aborts the process, so the hook does the most important work first and the riskiest
  last: recovery snapshots (added in M1.12), then the crash report (message, location, version,
  recent log lines) in the state directory, then the backtrace, which allocates and reads debug
  information. It takes locks only with `try_lock`, ignores every I/O error, and finally calls
  the previous hook. Allocation failure aborts without running any hook; the edit journal
  (M1.12) covers that case.

*Verification:* tests for path resolution with and without XDG variables (through the injected
lookup) and for log-level precedence; the crash-report writer is tested against a temporary
directory by calling it directly, including a failing write that must not stop the later
steps; log and crash-report files have mode 0600.

### M0.3 Text foundations (M)

*Design:* §4.4, §5.1, §5.2. *Spike:* S3.

- `core::text` coordinate newtypes `ByteIdx`, `CharIdx`, `LineIdx`, `ByteCol`, and `DisplayCol`
  with checked arithmetic, and `Position { line, col }`. `Utf16Col` arrives in M5.3.
- `Text`, a wrapper around `ropey::Rope` and the only code that calls ropey's char-indexed API:
  conversions between bytes, characters, and lines; character-boundary checks; chunk
  iteration; line access without allocation.
- `Revision` and `Snapshot { buffer, revision, text }` (an O(1) clone).
- Grapheme-cluster navigation across rope chunks (`unicode-segmentation`'s `GraphemeCursor`
  supports chunked text).
- Display helpers: widths from `unicode-width`, tab expansion to `tabstop`, `^X` for C0 control
  characters and DEL, and hex (`<xx>`) for other non-printable characters: the C1 controls
  U+0080–U+009F (which the ISO-8859-1 fallback produces from bytes such as 0x9B, the C1 form of
  CSI), bidirectional controls (G15), and the rest. A per-line mapping between `ByteCol` and
  `DisplayCol` serves `curswant`, the `|` motion, and block selections.
- `Buffer` with the fields of design §5.1 that M0 needs (id, text, revision, location, kind,
  file metadata, options); `BufferId` from `slotmap`; `Editor` owns the slot map.
- Contracts: an `invariant` that stored byte indices lie on character boundaries; `requires`
  for in-bounds arguments to conversion helpers. Release builds do not check contracts (D34)
  and ropey panics on out-of-range indices, so the helpers also check bounds in their bodies
  and return an error or clamp; a violated precondition cannot crash a release build.

*Verification:* property tests (`proptest`) for conversion round trips and grapheme stepping on
arbitrary Unicode, including combining marks, emoji ZWJ sequences, wide CJK characters, and
`\r`; display-width tests for tabs at every column and for each kind of non-printable
character, including every C0 and C1 control and DEL; tests of the in-body bounds checks.

### M0.4 Option registry (S)

*Design:* §6.7, D27. *Change:* A1.

- `core::options`: typed values (boolean, number, string, string list, flag list), scopes
  (global, window-local, buffer-local, global-local), full and short names (`tabstop`, `ts`),
  validators, and defaults: the design §6.7 table (plus G1 and G2) and Vim's defaults for every
  other option the editor uses (`iskeyword`, `matchpairs`, `nrformats`, `whichwrap`, ...).
- Lookup of the effective value for a window and buffer; change notifications, so dependent
  state (layout, caches) can be invalidated.
- The registry's metadata (description, type, scope, default) is the single source for `:set`
  (M2.3), configuration (M0.9), completion (M2.7), and help (M2.2).

*Verification:* a test pins every default to design §6.7, so changing one is deliberate;
validators reject bad values with `Result`.

### M0.5 Environment abstraction and local environment (M)

*Design:* §10.1, §10.2, §10.5.

- Types: `EnvId`; `EnvPath`, an absolute POSIX path (G3); `Location`; `CommandSpec` (program,
  arguments, working directory, environment variables, stdio); `FileStat`; `DirEntry`;
  `RemoveKind`; `ByteStream` (a boxed stream of `bytes::Bytes`); `Child` (async stdio handles,
  wait, kill); and `EnvError` with structured fields (operation, path, cause).
- The `Environment` trait with boxed futures (design §10.1) and without `#[contract_trait]`
  (AGENTS §7.2). Methods arrive when first implemented: `read_stream`, `stat`, `read_dir`,
  `create_dir`, `rename`, `remove`, `canonicalize`, and `spawn` now; `write_stream` in M1.11.
- The `EnvHandle` facade holds the contracts (absolute paths, non-empty argument vectors) and
  the `read_to_end` helper.
- `LocalEnv` on `tokio::fs` and `tokio::process::Command`, with `kill_on_drop` and no shell.
- `MemoryEnv` in `src/testing/`, following the test-fake convention of
  [§3.2](#32-conventions-to-establish): an in-memory file system with fault injection, and
  scripted processes (expected command, stdout, stderr, exit status, delay).
- The environment conformance suite: shared async test functions run against `LocalEnv` (in a
  `tempfile` directory) and `MemoryEnv`, and later against the SSH and container environments
  (M7.6).
- `EnvRegistry` in `app`, holding the local environment.

*Verification:* conformance suite; contract tests for relative paths; process tests through
`MemoryEnv` with paused time.

### M0.6 File loading (M)

*Design:* §5.6 (decoding, line endings, large files), D32. *Change:* A11.

- `files::load` streams chunks from the environment through a bounded channel to a blocking
  thread that fills a `ropey::RopeBuilder`, so decoding never runs on executor threads.
  Progress messages go to the window; closing the buffer cancels the load.
- Decoding in M0: UTF-8, validated incrementally across chunk boundaries. At the first invalid
  sequence the file is read as ISO-8859-1 with the direct byte-to-character mapping, and the
  text read so far is converted in memory, because valid UTF-8 maps back to exactly the bytes
  read (A11). Byte-order marks, UTF-16, `++enc`, and `binary` arrive in M1.11.
- Line endings with `fileformats=unix,dos`: CRs are removed while every line so far ends in
  CRLF. At the first bare LF the file is `unix`, and a CR is restored, in memory, before every
  line break read so far (A11). `endofline` records whether the file ended with a newline.
- A file is never read twice to settle its format. Its `FileStat` is taken before and after the
  read; if it changed meanwhile, the load is retried once, and otherwise fails with a message
  that the file kept changing.
- `FileMetadata` (encoding, line ending, `endofline`, read-only). Fingerprints arrive in M1.11.

*Verification:* fixtures for LF, CRLF, mixed line endings, a stray `\r`, a missing final newline,
an empty file, and invalid UTF-8 split across a chunk boundary or appearing late in the file;
property tests vary the chunk size; `MemoryEnv` counts reads, to show that every fallback reads
the file once; a file that changes during the read is retried once.

### M0.7 Terminal, input decoding, and rendering (L)

*Design:* §6.2 (decoding), §8.2, §8.5; AGENTS §8.4. *Spike:* S1.

- `ui::terminal`: `ratatui::try_init()` and `ratatui::restore()` on every exit path; bracketed
  paste and focus events enabled. Mouse capture and the Kitty keyboard flags arrive in M3.6.
- `crossterm` with `event-stream`, pinned to ratatui's crossterm version (CI check in
  [§3.5](#35-ci-evolution)).
- The terminal input task owns `EventStream`, forwards events over a bounded channel, sets a
  shared `AtomicBool` interrupt flag when it reads `<C-c>`, and can be stopped and restarted
  (for the terminal handoff in M2.10).
- `core::keymap` key types: `KeyInput` and a parser and formatter for Vim key notation
  (`<C-w>`, `<S-Tab>`, `<M-x>`, `<F5>`, `<lt>`, `<Bslash>`, `<Leader>`). The editing test harness
  (M1.3) and the keymap configuration (M2.8) use the same parser.
- `ui::input` converts crossterm events into `KeyInput`, paste, resize, and focus events.
- Rendering as a pure function of `&Editor`: layout of one window, its status line, and the
  command line; view building over visible lines only; tab expansion; `wrap` and `nowrap` with a
  left column; wide characters at the edges; visible forms for control characters (M0.3); cursor
  placement; dirty flags.
- `ui::sanitize`, the one path by which text from outside the program reaches the screen. Every
  widget uses it: the status line and messages now, and later the tab line, file tree, picker,
  popups, agent pane, and terminal title (M3.5).

*Verification:* `TestBackend` snapshot tests (`insta`) for escape sequences in file content
(shown visibly, never sent raw), tabs at every column, wide characters at wrap points and edges,
an empty buffer, and very long lines; a test that draws hostile text (every C0 and C1 control,
DEL, escape sequences, bidirectional controls) through each widget and finds none of it in the
backend's cells; a key-notation round-trip property test.

### M0.8 Event loop and application wiring (L)

*Design:* §4.3, §4.4, §4.6, §4.7, D35. *Change:* A2, A9.

- Types `Event`, `Effect`, `ServiceMessage`, `TimerId`, and `ShutdownReason`.
  `Editor::handle(Event)`, which returns effects, is the core's single entry point. The core
  reads time only through an injected `Clock` (G4).
- The loop waits with `tokio::select!` on terminal input, service messages, timers (`tokio-util`
  `DelayQueue`), and signals (`tokio::signal::unix`: SIGTERM, SIGHUP); drains ready events
  within a time budget; and renders at most once per batch and frame interval.
- Effect dispatch framework: a `watch` slot per latest-wins worker; bounded `mpsc` channels
  used with `try_send` and an overflow policy per kind of work ("busy" message, or a marker
  requesting a resync); one bounded channel for results, which the loop always drains within a
  per-iteration budget.
- Task ownership: every spawned task has an owner and a `CancellationToken`; shutdown cancels
  them, restores the terminal, and returns the exit code. Startup follows design §4.6, drawing
  the first frame before services start.
- On SIGHUP the terminal is usually gone, so errors such as `EIO` and `ENOTTY` from
  `ratatui::restore()` are ignored and shutdown (and, from M1.12, the recovery flush) still
  completes.
- First real commands, built on the final types: `NormalCommand` with counts for `j`, `k`, `gg`,
  `G`, `<C-e>`, `<C-y>`, `<C-d>`, `<C-u>`, `<C-f>`, and `<C-b>`; Command-line mode input; and the
  `core::ex` `CommandSpec` registry with `:q`, `:q!`, `:qa`, and `:qa!`.
- `:DebugPanic`, for the forced-panic test. It exists only with the `test-util` feature and
  works only when `GURU_TEST_HOOKS=1` is set, so a binary built with `--all-features` cannot be
  crashed through it by accident. The pseudo-terminal tests that use it declare
  `required-features = ["test-util"]`.
- The pseudo-terminal harness in `tests/`, running the built binary (`CARGO_BIN_EXE_guru`).
- The release-mode smoke test of [§3.5](#35-ci-evolution).

*Verification:* loop tests with fake channels and paused time (batching, budgets, and a full
worker queue that produces a "busy" message instead of blocking); pseudo-terminal tests: open a
file, scroll, `:q` exits with status 0 and leaves the alternate screen, `:DebugPanic` restores
the terminal and writes a crash report, SIGTERM exits cleanly.

### M0.9 Configuration loading (M)

*Design:* §17.1–§17.3, Appendix B.

- `config` reads `$XDG_CONFIG_HOME/guru/config.toml`; `--clean` skips it. Project
  configuration waits for trust (M5.1).
- Stage 1 parses into a `toml` table that keeps source spans; a syntax error makes guru use the
  defaults for the whole file and report the error.
- Stage 2 deserializes each section separately with `deny_unknown_fields`; a failing section
  falls back to its defaults. `[editor]` entries are validated one at a time through the option
  registry. This phase covers `[editor]`, `leader`, and `[log]`.
- `ConfigError` carries the file, line, column, and key path; errors appear as messages after
  the first frame.

*Verification:* error positions; one bad `[editor]` entry skipped while the others apply;
unknown sections and keys; syntax errors; `--clean`.

### M0 exit criteria

- Opens and scrolls a file; quits cleanly; a forced panic restores the terminal (design §25).
- Control characters and escape sequences in file content are shown visibly (snapshot tests).
- Configuration errors are reported with file, line, and key path, and never stop startup.
- All checks pass on Ubuntu and macOS, and the release build builds and passes its smoke test.

---

## 5. M1: Core Editing

**Goal.** A single-window editor that a Vim user can work in: the operator/motion grammar,
Insert, Replace, and Visual modes, registers, undo tree, dot repeat, macros, marks, safe saves
in any supported encoding, external-change detection, and crash recovery.

**Before starting:** batch B2 approved; D23, D37, D38, Q13, Q14, G5, G8, and G14 decided.

**Status:** done on 2026-12-17. Notes on the implementation, recorded in the design where they
change it:

- B2 was approved with `rustix` in place of `nix` and `divan` as the benchmark crate (design
  §24.2).
- The system clipboard and the journal writer each run on a thread of their own, because every
  call they make blocks and their requests must stay in order (AGENTS §9).
- Recovery data is kept only for buffers with a file name and is written from a buffer's first
  change. Data left by another session stays until the buffer's first change replaces it or
  the user deletes it, so "open without recovering" loses nothing. After any exit other than a
  normal quit, shutdown also writes final snapshots, so they are written when the terminal went
  away before the signal task saw the signal (design §5.7).
- The file service checks every file it reads or writes against the skip list, as given and in
  canonical form, and tells the core before the result, so no text of a skip-list file is
  journaled outside the runtime directory (design §5.7).
- Intentional differences from Vim are listed in the README ("Differences from Vim") and pinned
  by unit tests. Every editing case that Vim can run agrees with Vim, so
  `tests/editing/vim_deviations.toml` has no entries.
- Still open: without a runtime directory (macOS), a skip-list file that must be written in
  place is refused with an error rather than written after a question (G26). The
  pseudo-terminal tests send SIGHUP while the terminal is still open, because the harness keeps
  its side of the terminal open. A vanished terminal is covered in parts: the event-loop tests
  check that closed input ends the loop with a failure status, and the SIGTERM and SIGHUP tests
  run the shutdown step that then writes final snapshots.

Baseline (M1.13), release build, Intel Core i5-5300U, Linux. The benchmarks run with
`cargo bench --locked --bench baseline`, the end-to-end measurement with
`cargo test --release --locked --all-features --test pty measure -- --ignored --nocapture`.

| Measurement | Result | Target |
|-------------|--------|--------|
| Keystroke to frame, 1,000,000 lines, 400 keys (`j`, `x`, `u`) | median 1.0 ms, p95 2.4 ms, p99 4.6 ms, max 17 ms | NFR-1: p99 under 16 ms |
| First frame, 10,000-line file, from process start | 24 ms | NFR-2: 100 ms |
| Opening a 100 MiB file, from process start to the read message | 311 ms (loading alone: 200 ms) | NFR-3: 2 s |
| Resident memory: 10,000 lines; 1,000,000 lines (55 MB); 100 MiB file | 12 MiB; 71 MiB; 127 MiB | NFR-4: base under 50 MiB |
| Heap of an empty editor; a buffer of 10,000 lines; of 1,000,000 lines | 9 KB; 613 KB; 60 MB | NFR-4: proportional to text |
| Full screen of text, 80×24; 200×60 | 0.34 ms; 1.3 ms | |
| One `j` or `k` through the core, 1,000,000 lines | 0.37 ms | |
| Inserting a character in the rope, 10,000; 1,000,000 lines | 6.1 µs; 4.8 µs | |
| Recording and undoing a change, 10,000; 1,000,000 lines | 7.6 µs; 12 µs | |
| Journal record for a keystroke: encoding; appending; appending with `fsync` | 1.2 µs; 1.3 µs; 3.7 ms | |
| Snapshot of 10,000; 1,000,000 lines | 1.3 ms; 86 ms | |
| Replaying 10,000 journal records | 67 ms | |

Q14 is kept as decided: `fsync` after 1 s without requests costs one 4 ms call per pause, and
compacting at 1 MiB or 10,000 records bounds replay to well under a second while a compaction
snapshot of even a 1,000,000-line buffer takes under 0.1 s on the writer thread.

| Phase | Title | Size | Requires |
|-------|-------|------|----------|
| M1.1 | Transactions and change sets | M | M0 |
| M1.2 | Undo tree | M | M1.1 |
| M1.3 | Editing test harness and Vim differential runner | M | M0.8 |
| M1.4 | Normal-mode grammar and motions | L | M1.1, M1.3 |
| M1.5 | Registers and clipboard | M | M1.4 |
| M1.6 | Operators, text objects, and actions | L | M1.2, M1.5 |
| M1.7 | Insert and Replace modes | L | M1.6 |
| M1.8 | Visual modes | M | M1.6 |
| M1.9 | Dot repeat, macros, typeahead, and interrupts | M | M1.7, M1.8 |
| M1.10 | Marks, jump list, and change list | M | M1.4 |
| M1.11 | Saving, full decoding, binary files, and external changes | L | M1.2, M1.4 |
| M1.12 | Crash recovery | L | M1.11 |
| M1.13 | Performance baseline | S | M1.12 |

### M1.1 Transactions and change sets (M)

*Design:* §5.3, D34.

- `Edit`, `Transaction` (sorted, disjoint edits relative to the text before the transaction),
  and `Transaction::is_well_formed`: sorted, disjoint, in bounds, and on character boundaries.
- `Buffer::apply` with the contracts of design §5.3 and the fail-safe check repeated in its
  body, returning a `ChangeSet`: the inverse transaction; change records with start, old end,
  and new end as byte offsets and as (row, byte column) points; and position mapping with
  left or right bias.
- One post-apply hook in `Editor` that passes each change set to everything that tracks
  positions or text: other windows' cursors now, then marks (M1.10), the journal (M1.12), the
  search cache (M2.4), syntax (M3.2), LSP (M5.3), Git signs (M6.4), and diff mode (M6.1). A
  single hook means no dependent can be forgotten.
- Conversion of external edits into transactions, with validation that returns `Result`. Tested
  now with synthetic input; used by LSP workspace edits (M5.7) and agent writes (M8.4).

*Verification:* property tests: applying a transaction and then its inverse restores the text;
position mapping is monotonic and agrees with the edits; change records reproduce the new text.
Contract tests for malformed transactions. The fail-safe path is tested through the validation
function, because the contract fires first in test builds.

### M1.2 Undo tree (M)

*Design:* §5.4.

- Nodes holding a transaction, its inverse, cursor positions, a sequence number, and a
  timestamp from the `Clock`; branches; the current position; save points, from which the
  buffer's modified state is derived (design §5.1); pruning at `undolevels`.
- Operations for undo and redo along a branch, chronological moves (`g-`, `g+`), jumping to a
  sequence number, time travel with `s`, `m`, `h`, `d`, and `f` units, and `U` (line undo, which
  is itself undoable, `:help U`). Keys are connected in M1.6 and ex commands in M2.6.
- A grouping API: one Normal-mode command, one Insert session (split by `<C-g>u`), one `:s` or
  `:g`, or one agent change set each form a single step.
- A serializable model (`serde`), following Q5; nothing is written to disk until M9.1.

*Verification:* property tests: undoing every transaction of a random sequence restores the
original text; redo after undo restores the latest text; chronological traversal visits every
state. Vim differential cases for branches once M1.3 exists (`:help undo-branches`).

### M1.3 Editing test harness and Vim differential runner (M)

*Design:* §23. *Spike:* S2.

- A table-driven harness over the pure core, with no tokio and no terminal. A case gives the
  initial text with a cursor marker (`hello |world`), keys in Vim notation, and the expected
  text and cursor, with optional expected mode, registers, and message. Cases live in data files
  under `tests/editing/` so that both engines read the same cases.
- A Vim differential runner: for each case it writes a script for
  `vim -Nu NONE -i NONE -n -es` that loads the text, places the cursor, runs the keys with
  `:execute "normal! ..."` (keys translated to Vim's `"\<...>"` notation), and writes the text,
  cursor, and requested registers to a file. Cases end with `<Esc>` where a mode would remain
  pending, because `:normal` aborts incomplete commands.
- A deviation list (`tests/editing/vim_deviations.toml`) records each intentional difference
  with its reason and design or help reference. A listed case must actually differ from Vim, so
  the list stays accurate.
- The runner reports the Vim version. Without `vim`, local runs skip the differential tests with
  a visible notice; in CI they fail.

*Verification:* the harness runs the M0.8 commands and the first M1.4 motions in both engines.

### M1.4 Normal-mode grammar and motions (L)

*Design:* §6.3, §6.4 (motions and scrolling).

- A parser state machine for `["x][count]operator[count](motion | text-object)` that produces
  `NormalCommand`: counts multiply, a register prefix, an operator-pending state (not a mode,
  design §6.1), and `showcmd` text for the status line.
- Motion types: exclusive, inclusive, linewise, and blockwise; forced types `v`, `V`, and
  `<C-v>` (`:help o_v`); and the special cases of `:help exclusive-linewise`, `:help cw`, and
  `dw` on the last word of a line (`:help w`). M1.6 tests them with operators.
- Motions: `h l 0 ^ $ g_ | f F t T ; , <BS> <Space>`; `j k gj gk + - _ G gg {count}% <CR>`;
  `w b e ge W B E gE` with `iskeyword` and Vim's Unicode character classes (`:help word`);
  `( ) { } [[ ]] [] ][`; `H M L` with `scrolloff`; and `%` with `matchpairs`, `[( [{ ]) ]}`.
  Search motions arrive in M2.4 and mark motions in M1.10.
- Scrolling: `<C-e> <C-y> <C-d> <C-u> <C-f> <C-b> zt zz zb z<CR> z. z- zh zl zs ze`.
- `curswant` and grapheme-cluster movement (design §5.2); in Normal mode the cursor never rests
  past the end of a non-empty line.
- A failed motion returns an error, which aborts a running macro (M1.9).

*Verification:* harness and Vim differential cases for every motion, with counts, in an empty
buffer, on the first and last lines, on empty lines, and with multi-byte characters, wide
characters, and tabs.

### M1.5 Registers and clipboard (M)

*Design:* §6.5, D23. *Gaps:* G5, G26.

- `core::registers`: values with a type (characterwise, linewise, or blockwise with a width) and
  Vim's rules for the unnamed register, `0`, the shifting `1`–`9` (`:help quote_number`,
  including the motions that always use `1`), the small-delete register `-`, named registers
  with uppercase append, the read-only `.` `:` `%` `#` `/`, and the black hole `_`. The
  `clipboard` option (`unnamed`, `unnamedplus`).
- Clipboard writes to `+` and `*` become effects. A clipboard service runs `arboard` on a
  blocking thread.
- Clipboard reads follow G5. A command that reads `+` or `*` (`"+p`; `<C-r>+` in Insert and
  Command-line mode; `:put +`; and the same inside macros, dot repeat, `:normal`, and `:g`) does
  not start until the text has arrived. Meanwhile the loop holds every terminal event except
  `<C-c>` behind the paused typeahead and defers service messages that change buffers (reloads,
  LSP and agent edits), so nothing changes under a half-run command. The read times out after
  100 ms (configurable), and then the last text written is used, with a message. One command
  reads the clipboard at most once and reuses the text.
- Registers record whether their text came from a skip-list buffer (G26); such text is never
  persisted (M9.2).
- OSC 52: used inside SSH sessions (`SSH_TTY`) or when no clipboard is reachable. The core
  records the request; the UI queues the escape sequence and writes it through the ratatui
  backend between frames (AGENTS §8.4), with the payload limit, the message, and the Zellij
  and tmux handling of design §6.5.

*Verification:* register tests with Vim differential cases (`:help registers`); OSC 52 encoding,
size limit, and the Zellij and tmux forms; clipboard reads and timeouts with a fake clipboard
service, including keys, a mouse click, and a file reload that arrive during a read and must
wait until the command completes, and `<C-c>`, which cancels it.

### M1.6 Operators, text objects, and actions (L)

*Design:* §6.3, §6.4 (operators, text objects, other commands).

- Operators `d c y < > = g~ gu gU g? gq gw` with the motion-type rules. For now `=` indents as
  `autoindent` does; `equalprg` and `formatprg` arrive in M2.10 and LSP formatting in M5.7.
  `gq` and `gw` format to `textwidth`.
- Text objects `iw aw iW aW is as ip ap`, the bracket objects `i( a( ib ab i[ a[ i{ a{ iB aB
  i< a<`, tags `it at`, and quotes ``i" a" i' a' i` a` ``, with counts and Vim's whitespace
  rules (`:help text-objects`).
- Actions `x X s S r J gJ p P gp gP ]p [p ~ u <C-r> U <C-a> <C-x>` (with `nrformats`), and `ga`,
  `g8`, and `<C-g>`. Other commands arrive with their phases: `.` and `q`/`@` (M1.9), `gi`
  (M1.10), `ZZ` and `ZQ` (M1.11), `&` and `g&` (M2.5), `<C-^>` (M2.9), and `K` (M2.10).
- One Normal-mode command forms one undo step.

*Verification:* Vim differential cases for every operator with representative motions and text
objects, counts, registers, and edge cases (empty buffer, `dd` on the last line, `J` with
counts).

### M1.7 Insert and Replace modes (L)

*Design:* §6.1, §6.2 (paste), §6.4 (Insert mode), §9.4.

- Entering Insert mode with `i a o I A O c s S C gI`, with counts; each Insert session is one
  undo step, split by `<C-g>u`; `backspace=indent,eol,start`; `autoindent` and the
  bracket rule of design §9.4; `expandtab`, `softtabstop`, `shiftround`; and automatic wrapping
  at `textwidth`.
- Keys: `<C-r>{register}`, `<C-r><C-r>`, `<C-r><C-o>`, `<C-w> <C-u> <C-h> <C-t> <C-d> <C-v>
  <C-a> <C-@> <C-e> <C-y> <Insert>`, `<C-o>` (InsertNormal), and `<C-n>`/`<C-p>` keyword
  completion in a popup menu. The popup is reused by LSP completion (M5.6). `<C-x><C-f>` arrives
  in M2.7 and `<C-x><C-o>` in M5.6.
- Replace mode (`R`), where backspace restores the original characters.
- Bracketed paste inserted as one undo step, without mappings or automatic indentation.

*Verification:* Vim differential cases for every key (`:help ins-special-keys`), counted
inserts, and indentation; paste as a single undo step.

### M1.8 Visual modes (M)

*Design:* §6.4 (Visual mode; blockwise edits across tabs and wide characters).

- Characterwise, linewise, and blockwise selections; `o O gv`; operators and `c s r J u U ~ > <
  p` on selections; blockwise `I`, `A`, `c`, and `$`. `:` in Visual mode is connected in M2.1,
  when ranges exist.
- Block selections are defined in display columns: tabs that straddle an edge are split into
  spaces, text is padded where needed, and no edit splits a multi-byte character
  (`:help v_b_I`, `:help v_b_A`, `:help blockwise-operators`).
- The Visual selection highlight layer (design §8.2, layer 7).

*Verification:* Vim differential cases for each Visual command and for every blockwise case of
design §6.4 across tabs and wide characters; rendering snapshots.

### M1.9 Dot repeat, macros, typeahead, and interrupts (M)

*Design:* §4.8, §6.6.

- The redo buffer stores the post-mapping keys of the last change, including inserted text,
  and `.` replays them with mappings disabled; a count given to `.` replaces the original count.
- Typeahead: keys from macros, counted dot repeats, and (in M2) `:normal` and mappings are
  queued and consumed in slices limited by a time budget (default 8 ms), measured with the
  `Clock`. Between slices the core returns to the loop, which renders and reads input.
- Macros: `q{register}` records keys as typed (before mappings), `@{register}` replays them as
  typed input, `@@` repeats; recursion depth is bounded; any failing command aborts the macro and
  discards the typeahead.
- Interrupts: the input task's flag is checked between typeahead keys. On interrupt, typeahead
  is discarded and the message is "Interrupted"; changes made so far stay as one undo step.

*Verification:* `1000@q` with a manual clock yields to the loop and can be interrupted; a failing
motion aborts a macro; Vim differential cases for `.` after `cw`, after counted inserts, and
after Visual operators (`:help .`, `:help q`, `:help @`).

### M1.10 Marks, jump list, and change list (M)

*Design:* §5.5.

- The marks of design §5.5, moved through edits by change-set mapping; lowercase marks on
  deleted lines are removed; uppercase marks store a location.
- Mark motions `` ` `` and `'`, ``` `` ``` and `''`; the jump list (`<C-o>`, `<C-i>`, 100
  entries per window, `:help jumplist`); the change list (`g;`, `g,`, `:help changelist`); `gi`;
  and the special marks `[ ] < > . ^ "`.

*Verification:* Vim differential cases for marks after edits, jumps, and change-list moves
(`:help mark-motions`).

### M1.11 Saving, full decoding, binary files, and external changes (L)

*Design:* §5.6, D33, D37; AGENTS §11. *Change:* A2. *Gaps:* G14, G26, G27.

- Decoding: byte-order marks select UTF-8, UTF-16LE, or UTF-16BE (`encoding_rs`); decoding with
  a named encoding for `++enc` (the ex argument arrives in M2.6). Encoding on save mirrors it,
  chunk by chunk from the rope.
- The `binary` option and `-b` (design §5.6), set automatically when the first 8 KiB contain a
  NUL byte, with a message.
- `Environment::write_stream`. `LocalEnv` first resolves symbolic links, with a bound on the
  chain (reporting `ELOOP`), so the link is preserved and the temporary file is created in the
  directory of the resolved target; one next to the link could be on another file system, where
  the rename fails with `EXDEV`. It then writes the temporary file (created exclusively),
  `fsync`s it, copies permissions (and the owner where permitted), renames it over the target,
  and `fsync`s the directory (G14). Every failure (full disk, I/O error, encoding error, lost
  connection, cancellation) removes the temporary file; a guard covers cancellation.
- With multiple hard links or an unwritable directory, `LocalEnv` writes in place. It first
  copies the original to a backup (in the state directory, or the runtime directory for
  skip-list paths, G26), and does not touch the target if the backup fails. If the write fails,
  it restores the original from the backup. The backup is deleted only after a successful
  write; after a failure, its path is reported to the user.
- `MemoryEnv` follows the same rules and can inject a failure at every step.
- Every character is checked before the target is touched: if one cannot be represented in the
  file's encoding (or in ISO-8859-1, for `binary` and the fallback), the write fails with Vim's
  E513 and the line number, suggesting `:w ++enc=utf-8` (G27).
- Fingerprints: size, modification time, and a BLAKE3 hash for files under a size limit
  (`[files]` configuration).
- External changes are checked before writes (Vim's warning; `:w!` overrides), when the terminal
  regains focus, on buffer entry, after shell commands (used in M2.10), and through `notify` for
  open local files, debounced in the service. With `autoread`, unmodified buffers reload; for
  modified buffers the user is asked (`:help timestamp`).
- The confirmation-prompt overlay used for every choice the editor asks the user to make
  (here, reloading; later recovery, trust, and agent permissions).
- Commands on the M0.8 registry: `:w`, `:w!`, `:w {file}`, `:wq`, `:x`, `ZZ`, `ZQ`, `:e {file}`,
  and `:e!`. `-R` sets `readonly` (E45 on write). Quitting with modified buffers fails with E37 or
  E162.

*Verification:* byte-exact round-trip property tests (arbitrary bytes through ISO-8859-1 and
`binary`; UTF-8; UTF-16 with a BOM; LF, CRLF, and mixed line endings; with and without a final
newline) and NFR-6 fixtures. Conformance tests for `write_stream`: permissions kept; chains of
symbolic links written through, loops reported, and targets on another file system; hard links
kept; after a failure injected at each step, the original file intact and no temporary file
left; in-place failures restore the original and report the backup; unencodable characters
fail before the target changes. External-change scenarios with `MemoryEnv`.

### M1.12 Crash recovery (L)

*Design:* §5.7, §4.6 (signals), §19 (panic hook), D26, D38. *Change:* A3. *Gaps:* G8, G26.

- The skip-list matcher in `persist`: `persist.skip` with the default list and `$TMPDIR`
  expanded without a trailing slash, matched against both the path as given and its canonical
  form (on macOS, `/tmp` is a link to `/private/tmp`), for local and remote paths (G26).
- Recovery data per location (named by the BLAKE3 hash of the location) under
  `$XDG_STATE_HOME/guru/recovery/`, or `$XDG_RUNTIME_DIR/guru/recovery/` for skip-list paths.
  Where there is no runtime directory (macOS), recovery is off for those paths, with a message.
  Directories have mode 0700 and files 0600.
- The snapshot (location, fingerprint of the file as read, full text, owner process ID, and host
  name), written atomically and streamed from the rope's chunks.
- One journal-writer task for all buffers. Records (sequence number, edits, BLAKE3 checksum) are
  newline-delimited JSON, appended with `write(2)` as soon as they arrive, and `fsync`ed after
  `files.journal_sync_ms` (default 1000) of idle time. Compaction at 1 MiB or 10,000 records
  (Q14) or after an overflow writes a fresh snapshot from a rope clone (design §4.7). If a
  write, `fsync`, or compaction fails, the buffer is marked unprotected in its status line and
  a warning appears, repeated at most once a minute, until a write succeeds again: edits never
  go unprotected without the user knowing.
- The core emits one journal record per transaction after each batch; the loop publishes
  snapshot clones and sequence numbers into the `RecoveryRegistry`
  (`Arc<std::sync::Mutex<...>>`).
- The panic hook and the signal task (SIGTERM, SIGHUP) write final snapshots from the registry
  first, streaming each rope's chunks rather than building one string. `try_lock` on a poisoned
  lock takes the data (`into_inner`); on a lock that is held (`WouldBlock`) it does not wait,
  skips the final snapshots, and leaves recovery to the journals. The crash report follows
  (M0.2).
- Recovery data is removed on save, on discarding changes (`:e!`, `:q!`), and on clean exit.
- Ownership (G8): while an instance edits a buffer, it holds an advisory lock (`flock`) on a
  lock file in the buffer's recovery directory. The kernel releases it when the process dies,
  even by SIGKILL, so a reused process ID cannot make abandoned data look owned. The process ID
  and host name stay in the snapshot as information.
- On open: if the lock is held, offer read-only, edit anyway, or quit. Otherwise replay the
  journal up to the first damaged record and offer recover, delete, or open without
  recovering. The offer states whether the replay was complete, or how many records and bytes
  after a damaged record were lost, and warns when the file on disk no longer matches the
  snapshot's fingerprint, so recovering cannot silently overwrite newer changes. "Show
  differences" is added in M6.5.
- `guru -r` lists recovery data; `:recover` restores it.

*Verification:* property test: random transaction sequences, journaled and replayed, reproduce
the final text. Tests for a torn final record; a damaged record in the middle (the offer
reports what was lost); compaction; failing journal writes (the warning appears and the buffer
is marked unprotected); a poisoned and a held registry lock; a file changed on disk after the
snapshot; and skip-list routing, including canonical paths and a `$TMPDIR` with a trailing
slash. Pseudo-terminal tests: type edits, wait until the journal has been written, send
SIGKILL, restart, and recover every edit (the lock is free after SIGKILL); SIGTERM and SIGHUP
write final snapshots, also when the terminal is already gone.

### M1.13 Performance baseline (S)

*Design:* §3.2, §22.

- Add the approved benchmark crate. Benchmarks: rope editing and undo; rendering a full screen
  of text; loading 10,000-line and 100 MiB files (NFR-2, NFR-3); memory of an empty editor and
  per-buffer overhead (NFR-4).
- A keystroke-to-frame latency measurement through the pseudo-terminal harness (NFR-1),
  recorded but not yet enforced.
- Tune the journal parameters (Q14) from measurements.

*Verification:* baseline numbers are recorded in the pull request.

### M1 exit criteria

- The editing test suite and the Vim differential tests pass for core commands (design §25).
- Byte-exact round-trip tests pass, including binary files (design §25).
- The journal recovers all edits after `kill -9` (design §25).
- Every intentional difference from Vim is in the deviation list; baseline benchmarks are
  recorded.

---

## 6. M2: Ex Commands and Layout

**Goal.** The ex command line with ranges; search and substitute with the Perl-compatible
subset; options, mappings, windows, tab pages, and buffers; shell commands and filters; the help
system; and persistent history.

**Before starting:** D28 and D36 confirmed; G18 decided; batch B3 approved before M2.10.

**Status:** done on 2026-12-19. Notes on the implementation, recorded in the design where they
change it:

- B3 was approved with `shlex`, and `rustix` gained its `process` feature for `kill(2)`, which
  CTRL-Z uses (design §24.2).
- Help pages are Markdown with `{#tag}` targets in `runtime/doc/`, built into the binary (G18).
  Tests require a tag for every ex command and option, and `:help guru-differences` lists the
  documented deviations from Vim.
- `/` and `?` share one history, as in Vim; an entry remembers its separator (design §7.3).
- The split tree is Vim's frame tree, and the current window is kept outside its tab page's
  map (design §8.1).
- Filters, `:r !`, and `:w !` run through pipes with a configurable output limit,
  `[shell] output_limit_mib` (G28). Shell commands could not run inside `:g` or `:normal`,
  whose commands ran in one call of the core; M4's frames made them wait there, as in Vim
  (design §7.5, §7.6).
- While a shell command or a stopped guru has the terminal (design §8.5), the event loop waits
  for it, as Vim does; background messages queue until it returns.
- `state.json` holds the command-line and search histories, locked, merged, and replaced
  atomically on exit; newer and corrupt files are handled as design §18 describes.
- Every editing case that Vim can run agrees with Vim except one, listed in
  `tests/editing/vim_deviations.toml`: `\n` does not match after the last line, because the
  buffer text has no line break there.
- Still open: `:append`, `:w >>`, `:e +{command}`, `:hide {command}`, `<buffer>`, `<expr>`,
  and `<script>` mappings, `:lmap`, abbreviations, Select mode, and `{Visual}K` are not
  supported; the command line is one screen line; options marked *Reserved* in
  `:help option-list` change nothing yet. These are listed in `:help guru-differences`.

| Phase | Title | Size | Requires |
|-------|-------|------|----------|
| M2.1 | Ex parser, ranges, and command registry | L | M1 |
| M2.2 | Help system | M | M2.1 |
| M2.3 | Options and `:set` | S | M2.1 |
| M2.4 | Search | L | M2.1 |
| M2.5 | Substitute, global, sort, and `:normal` | L | M2.4 |
| M2.6 | Remaining ex commands | M | M2.1 |
| M2.7 | Command-line mode | M | M2.1 |
| M2.8 | Key mappings | M | M2.7 |
| M2.9 | Windows, tab pages, and the buffer list | L | M2.1 |
| M2.10 | Shell commands, filters, terminal handoff, and suspend | M | M2.9 |
| M2.11 | Persistent state foundation | M | M2.7 |

### M2.1 Ex parser, ranges, and command registry (L)

*Design:* §7.1, D28.

- The grammar `:[range]command[!] [arguments] [| next-command]` (`:help cmdline-ranges`):
  addresses `{N} . $ % '{mark}` with `+{N}`/`-{N}` offsets, separated by `,` or `;`, and `'<,'>`
  (connecting `:` in Visual mode). Pattern addresses (`/pat/`, `?pat?`, `\/`, `\?`, `\&`) join in
  M2.4.
- The full `CommandSpec` registry (name, minimal abbreviation, range kind, `!`, argument kind,
  handler) with Vim's abbreviation rules; `|` handling per command (`:help :bar`); Vim's error
  messages and numbers (`E492`, `E16`, ...) and `guru:` messages otherwise (design §20).
- Capitalized guru commands with subcommands (D28); `:Tree`, `:Pick`, and the others register
  in their phases.
- The `+{N}` command-line argument.

*Verification:* a property test that the parser never panics; range evaluation compared with
Vim through the differential runner; an optional fuzz target.

### M2.2 Help system (M)

*Design:* §6.8, §7.2 (`:help`), §24.1. *Change:* A6. *Gap:* G18.

- Help buffers (`BufferKind::Help`, read-only) showing pages from `runtime/doc/`, embedded with
  `include_str!`; a tag index; `:h[elp] {topic}` with tag lookup and completion; links between
  pages, followed with `<C-]>` as in Vim's help.
- First pages: the documented deviations (design §6.8) implemented so far; an options reference
  generated from, or checked against, the option registry; key notation; recovery (`guru -r`,
  `:recover`); binary files; and the commands of M0 and M1.

*Verification:* a test fails if a registered option or ex command has no help tag, which keeps
the documentation complete as later phases add features.

### M2.3 Options and `:set` (S)

*Design:* §6.7.

- `:se[t]`, `:setl[ocal]`, and `:setg[lobal]` with `opt`, `noopt`, `invopt`, `opt!`, `opt?`,
  `opt=val`, `opt:val`, `+=`, `-=`, `^=`, and `opt&`; local-option semantics
  (`:help local-options`), such as new windows copying window-local values.

*Verification:* Vim differential cases that run `:set` sequences and compare the resulting
values.

### M2.4 Search (L)

*Design:* §7.4, D3, D36, D41; AGENTS §10.1. *Spikes:* S9, S10.

- `core::search::validate`, the one validation function for every pattern-taking command: a
  scanner that understands escapes and character classes (including POSIX classes and nested
  brackets) and rejects the constructs of AGENTS §10.1, both those whose meaning differs from
  Perl and those that are not Perl syntax. Parser errors for Perl constructs that fancy-regex
  lacks (`\Q...\E`, `(?1)`, `(?&name)`, `\g{N}`, `\k{name}`, `\V`, `\b{wb}`, `(?|...)`) become
  messages that name the construct. The scanner also reports, conservatively, whether a pattern
  may match a line break (through `\n`, `\s`, `\R`, a negated class or escape, `(?s)` with `.`,
  and the like); M2.5 searches only the range for patterns that cannot (D41).
- Compilation with `RegexBuilder`: `multi_line(true)`, `crlf(false)`, a backtrack limit, and
  case sensitivity from `ignorecase` and `smartcase`. For `smartcase`, letters that belong to
  escapes and inline flags (`\S`, `\p{Lu}`, `(?i)`) do not count as uppercase. Compiled patterns
  are cached by text and flags.
- The search text cache per buffer (D41): a contiguous copy built lazily at the first search,
  then kept current in place from each change set through the M1.1 hook (as a gap buffer)
  instead of being rebuilt, and dropped when idle. All caches together stay under
  `search.cache_limit` (default 256 MiB): the least recently used are dropped first, and a
  buffer larger than the limit gets a cache only for the duration of one command. This phase
  adds the `[search]` configuration section (`cache_limit`, `lookahead`).
- `/ ? n N * # g* g#` as motions and after operators; search offsets (`/pat/e+1`, `;`);
  `wrapscan` messages; `E486` and `E35`; pattern addresses in ranges; the `+/{pattern}`
  argument; the `/` register; `:noh`; and `gd`/`gD` (Vim's local declaration search, used when
  no language server is attached).
- A background search worker (`spawn_blocking`, latest wins through `watch`) computes
  incremental-search previews and the `[n/m]` match count, and stops between matches when a
  newer request arrives.
- `hlsearch` over the visible lines plus a margin (design §7.4), drawn as highlight layer 5.

*Verification:* a test for each rejected construct, for its escaped form (`\\h`), and for the
same characters inside character classes; anchors on buffers read from LF and CRLF files, with
stray `\r`, empty lines, and a missing final newline; pathological patterns that hit the
backtrack limit and return an error rather than hang; `smartcase` cases. Vim differential cases
for search motions use patterns with the same meaning in both dialects (such as literals).

### M2.5 Substitute, global, sort, and :normal (L)

*Design:* §7.5, D41; AGENTS §10.1 (replacement strings).

- `:s` with the flags `g c i I n e &` and the `gdefault` option (`:help :s_flags`). Before any
  change, a pre-check rejects Perl-style replacements (`$&`, `$+{name}`, `\$`, `\$1`) with a
  hint, and then `Expander::default().check` rejects unknown groups. A match must start in the
  range and may extend at most `search.lookahead` bytes (default 64 MiB) past its end (D41),
  which matches Vim for nearly every buffer; longer matches are not found, a documented
  deviation. The substitution searches the cache directly, without copying text, and a pattern
  that cannot match a line break searches only the range. Without `g`, it replaces the first
  match starting on each line. All replacements form one transaction and one undo step;
  interrupts are checked between lines.
- Confirm mode (`y n a q l <C-e> <C-y>`) with the current match highlighted.
- `:&`, `:&&`, `&`, and `g&`.
- `:g` and `:v`: mark matching lines (marks move with edits), then run the command (default `:p`)
  on each line still present; one undo step; interrupts checked between lines. The cache is
  kept current in place (M2.4), so the commands that `:g` runs never rebuild it, and the
  substitutions of one command do not rescan text that an earlier one already searched without
  finding a match: `:g/pat/s/a/b/` takes linear time (D41).
- `:sort` with `! i n f x o b u r` and `/pattern/` (`:help :sort`).
- `:norm[al][!]` over ranges, through typeahead (M1.9).
- The rustdoc of the substitute implementation and the `:s` help page both reproduce the
  replacement-string table of AGENTS §10.1.

*Verification:* a test for every row of the replacement-string table, including the error rows;
`:g` with commands that delete lines; Vim differential cases for `:sort` options and `:normal`
with ranges. Benchmarks on a large buffer show linear time for `:g/pat/s/a/b/`, for a pattern
that can match line breaks (`\s+$`), for a pathological one (`[^#]*#` on text without `#`),
and for a macro that runs `:s` on each line. Tests cover matches that end just inside and just
beyond the look-ahead.

### M2.6 Remaining ex commands (M)

*Design:* §7.2.

- Editing: `:d :y :pu :m :t :co :j :> :< :ret :le :ri :ce`.
- Files: `:e ++enc={name}`, `:ene :sav :up :wa :r {file} :qa :xa :f :checkt`.
- Undo: `:u :red :undol :earlier :later` (`:help :undolist`, `:help :earlier`).
- Marks and registers: `:ma :k :marks :delm :reg :di :ju :changes`.
- Information: `:mes :ve`; and `:Config edit`, which opens the user configuration.

*Verification:* Vim differential cases for the editing commands; listing commands follow Vim's
output format.

### M2.7 Command-line mode (M)

*Design:* §7.3.

- Editing keys `<C-b> <C-e> <C-w> <C-u> <C-h> <C-r>{register} <C-r><C-w> <C-r><C-a> <C-v>` and
  the cursor keys; separate histories for `:`, `/`, and `?`, with `<Up>`/`<Down>` filtered by the
  typed prefix; the `:` register and `@:`.
- `<Tab>` completion with a wildmenu popup for commands, subcommands, options and their values,
  buffers, registers, and help tags. File-path completion runs asynchronously through the
  current environment and is applied only if the command line has not changed since. Color
  schemes (M3.4), SSH host aliases (M7.1), and agent names (M8.1) join later.
- Insert-mode `<C-x><C-f>` reuses path completion.

*Verification:* harness cases for editing keys and history; completion tests with `MemoryEnv`,
including results that arrive after the command line changed.

### M2.8 Key mappings (M)

*Design:* §6.2, §17.2 (`[keymap.<mode>]`, `leader`).

- A mapping trie per mode (normal, visual, select, operator-pending, insert, command-line);
  recursive and non-recursive mappings; `maxmapdepth`; `timeoutlen` and `ttimeoutlen` driven by
  loop timers; `<Leader>`. A mapping's right-hand side is keys or a named action from an action
  registry that features fill in (`picker.files`, ...).
- Macro recording still captures keys before mappings, and dot repeat still stores keys after
  mappings.
- `:map :nmap :vmap :xmap :omap :imap :cmap` with their `noremap` and `unmap` forms, and listing
  output (`:help map-overview`).
- The `[keymap.<mode>]` and `leader` configuration, validated entry by entry; `:Config reload`,
  which reapplies options and mappings and reports errors.

*Verification:* ambiguous-prefix timeouts with paused time; recursion limits; Vim differential
cases for `:map` against `:noremap`.

### M2.9 Windows, tab pages, and the buffer list (L)

*Design:* §8.1, §8.3 (tab line), §7.2.

- `core::layout`: a binary split tree with size ratios; windows with their own cursor,
  `curswant`, scroll position, options, and jump list; tab pages with focus and a working
  `Location`. Panels arrive in M3.7 and M8.2.
- The `<C-w>` family (`s v n c o q w W h j k l t b p x r R H J K L T = + - < > _ |`), `gt`,
  `gT`, `{N}gt`, `<C-^>`, and the alternate file.
- `:sp :vs :new :vne :on :clo :res :vert :tabnew :tabe :tabc :tabo :tabn :tabp :tabm :cd :tcd
  :lcd :pw`, and the buffer commands `:ls :b :bn :bp :bd :bw :bad`, with Vim's rules for quitting
  with several windows and for hidden buffers (G1).
- The `-o`, `-O`, and `-p` arguments.
- Rendering of the split tree, window separators, one status line per window, and the tab line
  when there are two or more tab pages.

*Verification:* property tests on the layout model (closing windows keeps the tree valid; sizes
add up to the available area); Vim differential cases that compare `winlayout()` after window
commands; rendering snapshots.

### M2.10 Shell commands, filters, terminal handoff, and suspend (M)

*Design:* §7.6, §8.5 (handoff), §4.6 (`<C-z>`), §10.5.

- The terminal handoff of design §8.5: stop the input task, restore the terminal, run the child
  with the real terminal, initialize the terminal again, discard input typed meanwhile, restart
  the input task, and redraw.
- `:!{cmd}` and `:sh` (remote forms in M7.3), with the `shell` option defaulting to `$SHELL` in
  the buffer's environment, then `/bin/sh`.
- The `jobs` module, for commands with captured input and output: `:{range}!{filter}` (one undo
  step), `:r !{cmd}`, `:w !{cmd}`, the `!` operator, `=` with `equalprg`, and `gq` with
  `formatprg`. `<C-c>` cancels by killing the child. Output is decoded as UTF-8 with the
  ISO-8859-1 fallback and has a configurable byte limit (G28); a filter whose output exceeds it
  fails and leaves the range unchanged.
- `%` and `#` are inserted shell-quoted (a documented deviation, design §6.8; quoting from B3).
- `K` without a language server runs `keywordprg` with the handoff.
- After shell commands, `checktime` runs (M1.11).
- `<C-z>`: hand over the terminal, stop the process with `nix`'s `raise(SIGTSTP)`, and take the
  terminal back on SIGCONT.

*Verification:* quoting property tests that pass quoted names through a local `sh` and compare;
filter tests with scripted processes; pseudo-terminal tests for `:!` (the child receives typed
input, not guru's input task) and for `<C-z>` with resume.

### M2.11 Persistent state foundation (M)

*Design:* §18. *Change:* A4. *Gap:* G26.

- `persist::StateStore` for `$XDG_STATE_HOME/guru/state.json`: versioned JSON, mode 0600. Each
  write takes an advisory lock on a lock file (waiting a bounded time), re-reads the file,
  merges entries by timestamp, writes atomically, and releases the lock, so two instances that
  exit together keep each other's entries. Sizes are bounded (`history`, G2). The file is loaded
  in the background, so it never delays the first frame.
- First data: command-line and search history (design §7.3). Entries made while a skip-list
  buffer is current are not persisted (G26).
- A file with a newer format version is left untouched: the instance keeps its state in memory
  and says so. A corrupt file is moved to a backup with a timestamped name, which never replaces
  an earlier backup, and a new file is started, with a message.

*Verification:* merges between two instances with interleaved and simultaneous writes; corrupt
files (earlier backups kept) and newer-version files (left untouched); history entered in a
skip-list buffer is not saved; file permissions.

### M2 exit criteria

- The ex and search test suites pass; documented deviations are listed in help (design §25).
- Every rejected regex construct and every row of the replacement-string table has a test.
- The help coverage test passes for every option and ex command.

---

## 7. M3: Presentation and Navigation

**Goal.** Syntax highlighting, themes, a complete status line and gutter, mouse support, the
file tree, and the fuzzy finder.

**Before starting:** batch B4 approved; D20, D21, Q7, Q9, and G13 decided (M3.0).

**Status:** done on 2026-12-22. Notes on the implementation, recorded in the design where they
change it:

- B4 was approved with `nucleo` 0.5 and `ignore` 0.4 (design §24.2). Every language of design
  §9.2 has a grammar crate that works with tree-sitter 0.27. Dockerfiles and Containerfiles use
  `tree-sitter-containerfile`, because `tree-sitter-dockerfile` needs tree-sitter 0.20;
  `tree-sitter-gitcommit` is under the WTFPL. Each grammar has a `lang-*` feature, and the
  default `lang-all` enables them all; a build without a grammar still detects its file type
  and shows the file as plain text.
- All queries come from the grammar crates: C++ and TypeScript (and TSX) concatenate the C and
  JavaScript queries they build on, so `runtime/queries/` is not needed (design §9.2).
- M3.0 measurements: a clean build of the grammars takes about 80 s (debug) and 120 s
  (release) on four cores, which keeps guru one crate (Q9). The release binary grew from
  11.4 MiB to 26.8 MiB (23.7 MiB stripped); tree-sitter with the twenty grammars alone
  measured 16.6 MiB. The CI runners' C and C++ compilers build the grammars, and Rust Cache
  keeps them with the other dependencies; the workflow prints the compilers' versions.
- The syntax code is pure and lives in `core::syntax`; its worker is `app::syntax`, not a
  top-level `syntax/` (design §24.1). The worker keeps at most one pending parse and one
  pending highlight job per buffer, newest wins, behind a mutex and a `Notify` rather than one
  `watch` channel. An incremental parse stops when a newer job for its buffer arrives; a first
  parse runs to the end, and the core brings its older tree up to date with the edits made
  since (design §9.2).
- G13, as decided: the core runs the highlight queries over the lines the windows show while
  it prepares a frame, with a match limit of 256 and a 4 ms budget. Lines it has no time for
  keep their previous spans and go to the worker. Highlights are cached per buffer, line,
  revision, and tree. Where captures overlap, the last pattern in the query wins, as in
  tree-sitter's own highlighter; `@spell`, `@nospell`, and `@conceal` are not highlights.
- `[syntax]` sets the limits of design §9.3: 10 MiB, lines of 20,000 bytes, and a 10 s parse.
- The built-in themes are `dark`, `light`, and `ansi` (the 16-color theme, which keeps the
  terminal's own palette); `dark` is the default on terminals with 256 colors or more. Theme
  files in `themes/` beside the configuration file take precedence over built-in themes of the
  same name. A capture without a style falls back by dotted prefix, then to its Vim group.
- `[statusline]` lists the `left` and `right` components: `mode`, `env`, `file`, `flags`,
  `filetype`, `encoding`, and `position`. The Git (M6.3), diagnostics (M5.4), and language
  server (M5.2) components, and the Git and diagnostic signs, arrive with those phases; until
  then the sign column shows marks only.
- Long errors and warnings, and messages of several lines, open the output view; long notes
  are cut at the end, as with Vim's `shortmess` `T`. The terminal title (OSC 2) is pushed onto
  the terminal's title stack and popped at exit; it drops control characters and is at most
  256 columns wide (G25).
- The file tree is a window at the left edge holding a `[Tree]` buffer, one per tab page. It
  keeps its width when windows are made equal, by Vim's `winfixwidth` rule without the option,
  and `:q` beside it behaves as if it were not there. Its keys act only in Normal mode with
  nothing pending, and come before mappings, as buffer-local mappings would.
- The `<Leader>` defaults of design Appendix A are named actions with a default origin: a user
  mapping of the same keys replaces them, and `:Config reload` defines them again for a new
  leader.
- The picker service runs on its own thread, `guru-picker`, because `nucleo`'s `tick()` blocks.
  It polls every 2 ms until the first results, then every 16 ms while matching. It shows at
  most 500 results, lists at most 300,000 files, and keeps at most 10,000 grep lines. Live grep
  searches for the query as fixed text (`rg --fixed-strings --smart-case`, else `grep -rnIF`),
  so no second pattern dialect sits beside AGENTS §10.1. Outside the local environment,
  `git ls-files` runs only in trusted projects, so it waits for M5.1; `rg --files` and `find`
  run until then. Previews come from the buffer when the file is loaded, else from at most
  1 MiB read through the environment, and binary files are not previewed. Picker keys are never
  mapped, and the mouse is ignored while the picker is open.
- `state.json` keeps up to 100 recent files: local paths that are valid UTF-8 and are not on
  the skip list (design §18).
- Still open: `:Pick symbols` (M5.5), and the tree's Git decorations (M6.3) and diagnostic
  counts (M5.4). `:Pick quickfix` and `<C-q>` arrived with M4.3.

Measurements, release build, on the machine of the M1 baseline. The benchmarks run with
`cargo bench --locked --bench baseline`.

| Measurement | Result | Target |
|-------------|--------|--------|
| Highlight queries over a screen of Rust, 24; 60 lines | 106 µs; 258 µs | |
| Drawing a screen of highlighted text, 80×24; 200×60 | 137 µs; 588 µs | |
| Typing `x` and `<BS>` in a 1,000,000-line Rust file, with highlighting and drawing | 1.64 ms for both keys | NFR-1: under 16 ms per key |
| Incremental reparse of that file after a keystroke, in the syntax worker | 197 ms | |
| Picker: first results from 100,000 files | median 9.5 ms, slowest 31 ms | Exit criterion: under 50 ms |

| Phase | Title | Size | Requires |
|-------|-------|------|----------|
| M3.0 | Decisions and spike: grammars and crate layout | S | M2 |
| M3.1 | Language registry and detection | S | M3.0 |
| M3.2 | Syntax worker and incremental parsing | L | M3.1 |
| M3.3 | Highlighting and injections | M | M3.2 |
| M3.4 | Themes and color depth | M | M3.3 |
| M3.5 | Status line, tab line, gutter, and messages | M | M3.4 |
| M3.6 | Mouse and terminal features | M | M2.9 |
| M3.7 | File tree sidebar | L | M2.9 |
| M3.8 | Fuzzy finder | L | M2.11, M3.3 |

### M3.0 Decisions and spike: grammars and crate layout (S)

*Design:* §9.2, §24.2, D20, Q7, Q9. *Spike:* S4.

- Confirm which grammar crates for the design §9.2 languages work with tree-sitter 0.27, which
  ship queries, and what they cost in binary size and build time. Decide Q7 and the Cargo
  feature names and default set.
- Decide Q9 (single crate or workspace) from the build times measured in M0 to M2.
- Confirm the C/C++ toolchain on the CI runners, and add a review step for grammar updates to
  the pull request checklist (design §24.2, native code).

### M3.1 Language registry and detection (S)

*Design:* §9.1.

- Language definitions with built-ins and `[languages.<name>]` overrides; detection in the
  design §9.1 order; the `filetype` option; per-language defaults (indentation, comment tokens).

*Verification:* a detection table covering every rule.

### M3.2 Syntax worker and incremental parsing (L)

*Design:* §9.2, §9.3, §4.4.

- A `syntax` worker service, latest wins through `watch`. It receives snapshots and the M1.1
  change records, applies them to the previous tree as `InputEdit`s, reparses by reading rope
  chunks, and returns the new tree tagged with its revision.
- Until a newer tree arrives, the core keeps its tree aligned with the text by applying edits
  to it.
- The progress callback stops parses that are stale or over budget; files above the size or
  line-length limits are shown as plain text, with a message.

*Verification:* property test: incremental parsing after random edits gives the same tree as a
fresh parse; stale results are dropped; size limits.

### M3.3 Highlighting and injections (M)

*Design:* §8.2 (highlight layers), §9.2. *Gap:* G13.

- Highlight queries over the visible byte ranges of each window, cached per window and
  revision; capture names mapped to styles with fallback by dotted prefix; injections for the
  configured language pairs (Markdown code fences, `<script>` and `<style>` in HTML);
  `synmaxcol`. Query execution has a match limit and a time budget (the query cursor's limit
  and progress callback); when either runs out, the rest of the frame uses the previous spans
  or plain text, and the syntax worker finishes the work.
- The general highlight-layer merge of design §8.2, which diagnostics, Git, and diff layers use
  later.
- Queries vendored under `runtime/queries/` where the crates do not ship them.

*Verification:* rendering snapshots for a sample file per grammar; benchmarks for a full screen
of highlighted text and for typing in a 1,000,000-line file (NFR-1).

### M3.4 Themes and color depth (M)

*Design:* §8.4.

- Theme files in TOML using Vim group names and tree-sitter capture names; built-in dark,
  light, and 16-color themes under `runtime/themes/`; `[theme]` with overrides; `:colo[rscheme]`
  with completion.
- Color depth detection (true color through `COLORTERM`, else 256 or 16 colors) and
  downsampling (NFR-9).

*Verification:* theme errors reported with positions; downsampling tables; snapshots in 16-color
mode.

### M3.5 Status line, tab line, gutter, and messages (M)

*Design:* §8.2, §8.3. *Gap:* G25.

- Status line components from the fixed set of design §8.3; components for Git, diagnostics,
  and language servers appear when those features land.
- The gutter: a sign column with priorities (diagnostics, then Git, then marks) and
  `signcolumn=auto`; `number` and `relativenumber`.
- `cursorline`, `list` and `listchars`, matching-bracket highlight (layer 6), `showcmd`,
  `showmode`, and `title`. The terminal title is written outside ratatui's cells (OSC 2), so its
  text goes through the sanitizer, which drops C0, DEL, and C1 controls, and is length-limited
  (G25).
- A scrollable message view for long messages instead of Vim's "Press ENTER" prompt.

*Verification:* rendering snapshots for each component and gutter combination; a title built
from hostile file, branch, and host names contains no control characters.

### M3.6 Mouse and terminal features (M)

*Design:* §8.5, NFR-9.

- `mouse=nvi`: clicking places the cursor or focuses a window, dragging selects or resizes
  splits, and the wheel scrolls; Shift with drag keeps the terminal's own selection.
- Kitty keyboard enhancement flags when the terminal supports them (`<C-i>` against `<Tab>`,
  `<C-m>` against `<CR>`); a cursor shape per mode.

*Verification:* decoding tests for mouse and Kitty events; hit-testing tests on the layout.

### M3.7 File tree sidebar (L)

*Design:* §14.1.

- Panels in the layout model: a left panel shown in every tab page and rooted at the tab's
  working location.
- Directories load lazily through the environment. Ignore rules use the `ignore` crate's
  gitignore matcher, built from the contents of ignore files read through the environment, so
  that it works remotely.
- The keys of design §14.1 and file operations through the environment (create, rename or move,
  delete with confirmation, copy and paste, yank path, refresh, hidden and ignored toggles,
  parent, new root), keeping open buffers consistent.
- Expanded local directories are watched with `notify`.
- `:Tree`, `:Tree toggle`, `:Tree reveal`, `<Leader>e`, and `<Leader>E`. Git decorations arrive
  in M6.3 and diagnostic counts in M5.4.

*Verification:* `MemoryEnv` tests for lazy loading, ignore rules (nested `.gitignore` files and
negations), operations, and buffer consistency; rendering snapshots.

### M3.8 Fuzzy finder (L)

*Design:* §14.2, D21. *Changes:* A4, A12, A13.

- The picker overlay: input line, results with match highlights, and a preview pane
  (highlighted, read through the environment, size-limited).
- A matcher worker on `nucleo`: items fed through its injector, `tick()` called when it signals
  new results, and the top results published to the core; its thread pool limited to a few
  threads.
- Sources: files (a parallel `ignore` walk locally; elsewhere `git ls-files` in trusted
  projects (A12), then `rg --files`, then `find`, run through the environment, so M7 needs no
  changes); buffers; recent files, recorded on open in the state store and honoring the skip
  list; live grep, latest wins, which runs an argument vector with the query after `-e` and `--`
  before the paths, never a shell (A13); commands; help tags. Symbols (M5.5) and quickfix (M4.3)
  join later.
- `<CR>`, `<C-s>`, `<C-v>`, `<C-t>`; `<C-q>` arrives with quickfix (M4.3). `:Pick {source}` and
  the `<Leader>` defaults of design Appendix A.

*Verification:* source fallback order with scripted processes; streaming results; live-grep
queries such as `$(touch x)`, `--pre=sh`, and `-e` are searched for as text; a benchmark for
first results on a generated tree of 100,000 files.

### M3 exit criteria

- Highlighting meets NFR-1 on large files (design §25).
- The picker returns first results in under 50 ms on a 100,000-file repository (design §25).

---

## 8. M4: Quickfix and Jobs

**Goal.** Quickfix and location lists filled by `:grep`, `:make`, and (in M5) LSP results;
asynchronous, cancellable jobs.

**Before starting:** D30, G6, and G7 decided.

**Status:** done on 2026-12-22. Notes on the implementation, recorded in the design where they
change it:

- D30 and G7 were decided as proposed, and G6 with `:Job view` added (design §7.2, §15).
- The lists are pure core code (`core::quickfix`): entries count lines and byte columns from 1,
  with 0 for none, as Vim's do, and each stack keeps 10 lists. The quickfix list belongs to the
  editor and location lists to windows; a split copies the window's location lists. As in
  Vim, a location list stays while a window shows it after its own window closes, and the
  window that `<CR>` there goes to takes it if it has none (`qf_goto_win_with_ll_file()`).
- The list window holds a `BufferKind::Quickfix` buffer named `[Quickfix List] {title}` (or
  `[Location List]`), which cannot be changed and is highlighted as Vim's `qf.vim` syntax
  highlights it. `:copen` opens it below the last window, 10 lines high, as Vim 9.1's
  `qf_open_new_cwindow()` does; `<CR>` chooses the window for an entry as `qf_jump()` does.
- 40 differential cases in `tests/editing/quickfix.toml` check navigation, the window, `:cdo`,
  and location lists against Vim 9.1. The harness loads the same lists into Vim with
  `setqflist()` and `setloclist()` (case fields `quickfix`, `loclist`, `qfidx`, and `llidx`).
- `:cdo` and `:cfdo` follow Vim's `ex_listdo()`: E37 first, nothing to do without valid
  entries, and after each command `:cnext` in the list current then, as many times as the
  list had valid entries; they go on after a failing command. `:g`, `:normal`, and `:cdo`
  run inside each other, as in Vim: each is a frame that stops where it is while a command
  inside it waits (for a file, a write, a question, a job, a shell command, or the
  clipboard) and goes on, innermost first, when the wait ends (design §7.5). `:grep` and
  `:make` inside them make the commands and typed keys wait for the job.
- Shell commands run inside `:g` and `:normal` too, which wait for them (design §7.6). The
  "Press ENTER" prompt after `:!` reads a queued key first, as Vim's `wait_return()` does,
  and ignores the keys that scroll back through Vim's messages; "shell returned N" no longer
  fails the command. The prompt was checked against interactive Vim 9.1 in a pseudo-terminal,
  because `vim -es` shows none. The editing harness runs captured shell commands with
  `sh -c`, so 8 cases in `global.toml` and `normal.toml` compare filters and `:r !` inside
  `:g` and `:normal` with Vim.
- Built-in formats: `vimgrep`, `grep`, `gcc`, `rustc`, `go`, `python` (with a continuation
  pattern), and `typescript`. `:grep` uses `vimgrep` and `grep`; `:make` the other five.
  `[grep]` and `[make]` set `program` ('grepprg', 'makeprg'), `error_formats`,
  `custom_formats`, and `output_limit_mib` (default 64). A line that no format recognizes is an
  entry with only text, as in Vim, so that the window shows all of the output.
- Background jobs run in `app::jobs::BackgroundJobs`, several at a time, through the
  environment's `spawn`: `{shell} -c ({command}) 2>&1` in a process group of its own, with
  standard input closed. The output reaches the core in whole lines (`JobOutput`); past the
  limit, or at `:Job stop`, the process group is killed. With the default 'grepprg', guru tries
  to start `rg`, and where it cannot runs `grep -rnIH -D skip` with the `grep` format instead.
- While a job runs, its output goes to a `[Job N]` buffer that the list's window shows at the
  bottom of the screen; `<C-c>` there stops it. When it ends with valid entries, the window
  shows the list, as `:cwindow` would; without them, it keeps the output. guru goes to the
  first entry only if no key, paste, or mouse event came after the command and nothing else
  waits for an answer (a Vim deviation, in `runtime/doc/differences.md`, pinned by
  `a_key_typed_while_the_job_runs_keeps_the_cursor_where_it_is`); a job that commands wait
  for always jumps. A new job for the same list
  stops the one before. `:Job` keeps the running jobs and the 10 newest that ended.
- `:Pick quickfix` lists the valid entries of the quickfix list. The picker's `<C-q>` asks
  the picker service for every match of the current query (at most 100,000, matched again
  first so that a query typed just before counts), and makes a quickfix list titled
  `:Pick {source} {query}`; commands and help tags stay in the picker.
- Exit criteria: each built-in format parses fixture output from its tool
  (`core::quickfix::format` tests), and stopping a job only cancels its task, which kills the
  process group (`stopping_a_background_job_kills_the_processes_it_started`).
- The code review (`code_reviews/m4-quickfix-and-jobs.md`, 2026-12-23) led to these changes,
  each with regression tests:
  - The rest of a command line after `|` is a frame (`global::LineRun`) once a command before
    it starts a write, a read of the window's file, a job, or a shell command: `:make | cnext`
    and `:cfdo %s/a/b/ | update | bdelete` run as in Vim. A command that failed while it
    waited ends its line and the keys left of its `:normal`; `:normal` waits for reads and
    writes too; no question about changes made by others is asked while frames wait.
  - `:cdo` stops at a file that could not be read, with the read error, where Vim 9.1 runs the
    command in the empty buffer (checked with `vim -es`; a deviation agreed with the user and
    documented in `runtime/doc/differences.md`). The review's claim that Vim stops there was
    wrong. A buffer whose read failed can still be changed, as in Vim.
  - Jobs decode each line by itself, drop a character that the limit split, and are killed at
    once when stopped, even while the editor takes no output. Error formats read the first 64
    KiB of a line (`format::MAX_PARSED_LINE`), and the `[Job N]` buffer keeps the whole line (a
    deviation agreed with the user). The editor waits for the jobs' tasks as it exits.
  - The `grep` fallback is `grep -rnIH -D skip`, adding `.` only when the arguments name no
    file (it knows the options that take a value, `-e`, `-f`, and `--`); whether `rg` runs is
    checked once per environment, and a stop during the check ends the job at once. `-H`
    came from CI, which has no `rg`: `grep` names no file when it searches one, so
    `:grep zebra f.txt` found nothing. A pseudo-terminal test now runs the fallback with a
    `PATH` that has no `rg`.
  - `:grepadd` that makes a list goes to its first valid entry, and one that adds to a list
    keeps its current entry, as Vim 9.1 does (checked with `vim -es`).
  - `<C-q>` from `:Pick quickfix` copies the entries whole (`PickTarget::Entry` carries the
    list's id), and an empty export opens no window; a file picked from a list or job window
    opens where an entry would.
  - List and job buffers stay when their window closes, even with 'nohidden'; an unloaded list
    buffer is filled again; `CTRL-W T` moves the window's location list; list windows in other
    tab pages follow their list; a new list window has the global window option values, as in
    Vim 9.1; the file name of an entry may contain `|`.
  - Each section's custom formats come first for its `error_formats`; `:Job` completes its
    actions and job numbers.

| Phase | Title | Size | Requires |
|-------|-------|------|----------|
| M4.1 | Quickfix and location lists | M | M2 |
| M4.2 | Error formats | M | M2.4 |
| M4.3 | `:grep`, `:make`, and job management | M | M4.1, M4.2, M3.8 |

### M4.1 Quickfix and location lists (M)

*Design:* §15.

- Lists of entries (location, line, column, optional end, type, text) with a stack of 10; one
  quickfix list per editor and one location list per window.
- The quickfix window, a `BufferKind::Quickfix` buffer with its own syntax, where `<CR>` jumps
  to the entry.
- `:cope :ccl :cn :cp :cfir :cla :cc :col :cnew :cdo :cfdo` and the location-list equivalents
  (`:help quickfix`).

*Verification:* Vim differential cases for navigation, with the same fixture lists loaded into
Vim through `setqflist()`.

### M4.2 Error formats (M)

*Design:* §15, D30. *Gap:* G7.

- Regex error formats with the named groups `file`, `line`, `col`, `end_line`, `end_col`,
  `type`, and `message`, validated like search patterns (M2.4).
- Built-in formats: vimgrep (`file:line:col:text`), GCC and Clang, rustc and cargo
  (`--message-format=short`), Go, Python tracebacks (multi-line, G7), and TypeScript.
- The `[grep]` and `[make]` sections, including `error_formats` and `[[make.custom_formats]]`.

*Verification:* fixture outputs from each tool.

### M4.3 :grep, :make, and job management (M)

*Design:* §15, §10.5. *Gap:* G6.

- `:gr[ep]` and `:lgr[ep]` with `grepprg` (default `rg --vimgrep --smart-case` when `rg` exists
  in the environment, else `grep -rnIH -D skip`); `:mak[e]` and `:lmak[e]` with `makeprg`. They run
  through the environment with the M2.10 `jobs` module.
- Output streams into a job view buffer, up to a byte limit (G28), and is parsed incrementally
  or at the end; jobs are
  cancelled with `:Job stop` (G6) or `<C-c>` in the job view, and never block the UI.
- `:Pick quickfix` and the picker's `<C-q>`.

*Verification:* scripted-process tests for streaming, cancellation, and large outputs.

### M4 exit criteria

- The built-in error formats parse fixture outputs (design §25).
- Cancelling a running job never blocks the UI.

---

## 9. M5: Language Server Protocol

**Goal.** Project trust, then the LSP client of design §11, tested against a fake server in the
default suite and against real servers in CI.

**Before starting:** batch B5 approved; D19, A8, Q10, G12, and G16 decided.

**Status:** done on 2026-12-23. Notes on the implementation, recorded in the design where they
change it:

- The spike (S5) found that `async-lsp` 0.2.4 allocates whatever `Content-Length` a server
  announces, reads header lines without a limit, queues without bounds, logs whole messages at
  trace level, and requires `lsp-types` 0.95. B5 was approved with `lsp-types` 0.97 alone, and
  D19 decided for guru's own JSON-RPC transport (`crate::lsp::jsonrpc`), which checks headers
  (1 KiB a line, 32 lines) and bodies (`message_limit_mib`, default 64) before allocating
  (design §11.2). Servers run in `crate::lsp::service`, one task owning all of them, through
  `Environment::spawn` with tokio pipes; no adapter was needed. Position encodings, measured
  in M5.8: rust-analyzer 1.97.1 and clangd 21 choose UTF-8, gopls v0.16.1 UTF-16.
- Trust (M5.1): records in the state file, merged by time, revocations kept as records; a
  record covers its root and everything under it. The question's default is "Not now" (this
  session only); "Trust" and "Don't trust" are written at once (`Effect::SaveState`), with a
  copy of an approved `.guru/config.toml` as `trust/<hash>.toml`. With `--clean` no decision is
  kept. The project configuration is looked for from the working directory upwards, checked on
  its own (errors name it), stripped of the restricted sections and options (G21), and merged
  over the user's file. A server whose program is not on `PATH` is left out before any trust
  question, so that a missing server never asks.
- Lifecycle (M5.2): presets for the ten servers of design §11.1; roots by markers, then `.git`,
  then the file's directory; restarts after 1, 2, 4, 8, and 16 s, up to five crashes in three
  minutes; `shutdown`, `exit`, and a kill after 2 s; standard error kept for `:Lsp log` (256
  KiB); `$/progress` in the new `lsp` status line component. The fake server
  (`testing::FakeServer`) runs as a served process (`MemoryEnv::serve_process`), applies the
  changes it receives to its own copies, and replies from a script.
- Synchronization (M5.3): each attachment keeps the server's copy of the text and the
  transactions since the last change; each transaction's edits go out last first, converted
  against the copy. Past 1,024 edits, or after a wholesale replacement, the whole text goes;
  servers that take only whole texts get them 200 ms after a change; a change that could not
  be queued makes the whole text go after 200 ms. The property test of the design (the
  server's copy always equals the buffer) runs on `core::lsp::sync` and, with the editor, on
  typed edits, undo, redo, and `:s`, in both encodings.
- Diagnostics (M5.4): published, and pulled (`textDocument/diagnostic`) after each change sent
  and on `workspace/diagnostic/refresh`, the newest request winning; the two are kept apart,
  because rust-analyzer does both. Kept in buffer positions, moved through edits, signs
  (`E W I H`) before marks, underlines in the diagnostics layer, `]d`, `[d`, `<C-w>d`,
  `:Lsp diagnostics`, and the `diagnostics` status line component; the theme groups are
  Neovim's (`DiagnosticError`, `DiagnosticUnderlineError`, and the rest). The end-of-line text
  is the window option 'diagnostictext' (off by default); counts in the file tree, optional in
  the plan, are left for later.
- Features (M5.5, M5.6): the LSP keys are a keymap of their own consulted first in buffers
  with a running server (G16), and named actions; a user's mapping of the same keys wins. Popups
  (hover, signature help, a diagnostic, completion documentation) render the help pages'
  Markdown. `:Pick symbols` asks the server again as the query changes. Completion: `<C-x><C-o>`
  selects the first match, a trigger character shows the popup without selecting; snippets as
  plain text (Q10); a newer request cancels the older one.
- Edits (M5.7): workspace edits all or nothing, with files loaded first; edits confined by the
  service (G20), also the edits of code actions in a list; resource operations refused (G29);
  formatting only for the revision it was asked for, `format_on_save` before the write (G12);
  `gq` and `=` use range formatting where 'formatprg' and 'equalprg' are empty; file watching
  for local projects (at most 4,096 directories, gitignored and hidden ones left out).
- Real servers (M5.8): `tests/lsp_servers.rs`, ignored by default (A8), checks diagnostics,
  hover, and go-to definition with rust-analyzer, clangd, and gopls; the `lsp-servers` CI job
  installs them and runs it.

| Phase | Title | Size | Requires |
|-------|-------|------|----------|
| M5.0 | Decisions and spike | S | M4 |
| M5.1 | Project trust and project configuration | M | M2.11 |
| M5.2 | Server lifecycle | M | M5.0, M5.1 |
| M5.3 | Document synchronization and positions | M | M5.2 |
| M5.4 | Diagnostics | M | M5.3 |
| M5.5 | Hover, signature help, navigation, and symbols | M | M5.3 |
| M5.6 | Completion | M | M5.3 |
| M5.7 | Rename, code actions, formatting, and server requests | M | M5.3 |
| M5.8 | Real-server integration tests | M | M5.4–M5.7 |

### M5.0 Decisions and spike (S)

*Spike:* S5.

- Run `async-lsp`'s client main loop over a child started through `Environment::spawn`,
  adapting tokio I/O to the traits `async-lsp` expects if needed (for example with
  `tokio-util`'s `compat` module).
- Check the `positionEncoding` negotiation with rust-analyzer, clangd, and gopls.
- Check whether `async-lsp` can limit the size of incoming messages, or needs a wrapper around
  its reader (G28).

### M5.1 Project trust and project configuration (M)

*Design:* §17.1, D29. *Changes:* A5, A12. *Gap:* G21.

- Project-root detection; a trust prompt the first time a language server would start in a
  root or a `.guru/config.toml` exists; trust records (environment and root) in the state store.
  Git does not prompt: in an untrusted repository the status line says that Git is off until
  the project is trusted (A12, M6.3), so opening a file never blocks on a question.
- Project configuration (priority 3 in design §17.1), approved by its BLAKE3 hash, with a copy
  of the approved file in `$XDG_STATE_HOME/guru/trust/`. A changed file is ignored until the
  user approves it again; since M6.5 `:Trust` shows the changes from the approved copy.
- Project configuration cannot set security-sensitive keys (G21): the persistence skip list,
  agent permission and review settings, the container engine and `devcontainer` path, `shell`,
  and the log level. Such keys are reported and ignored. Before asking, the trust prompt lists
  every command the file configures (language servers, agents, formatters, `makeprg`,
  `grepprg`, `equalprg`, `formatprg`, `keywordprg`, and mappings that run shell commands).
- `:Trust`, `:Trust show`, and `:Trust revoke`.

*Verification:* untrusted projects start no servers and ignore project configuration; a changed
configuration is ignored until approved; restricted keys are ignored with a message; the prompt
lists every configured command; revocation.

### M5.2 Server lifecycle (M)

*Design:* §11.1, §11.2.

- `[language_servers.<name>]`, the presets of design §11.1, and `language_servers` in
  `[languages.<name>]`.
- Instances keyed by environment, server, and root; root markers found by walking up through the
  environment; servers spawned through the environment; stderr sent to the log and kept for
  `:Lsp log` in a ring buffer with a byte limit; incoming messages over a size limit close the
  connection, with a message (G28); restart with exponential backoff up to a limit; `shutdown`
  and `exit` with a timeout, then kill; `:Lsp info`, `:Lsp restart`, and `:Lsp stop`;
  `$/progress` in the status line; request timeouts.
- A fake language server in `src/testing/` that speaks JSON-RPC over `MemoryEnv` process pipes
  and follows a script of requests, responses, and notifications.

*Verification:* lifecycle tests with the fake server and paused time: crash and backoff,
shutdown timeout, missing program.

### M5.3 Document synchronization and positions (M)

*Design:* §11.3, §11.4, §4.7.

- The `Utf16Col` newtype and its conversions; advertising
  `general.positionEncodings: ["utf-8", "utf-16"]`.
- `didOpen`; incremental `didChange` built in order from change sets, with the buffer revision
  as the version; full synchronization, debounced, for servers without incremental support; on
  queue overflow, dropping the queued changes and sending the full text next; `didSave` (with
  text when the server asks) and `didClose`.
- Requests tagged with buffer and revision; responses for older revisions dropped or mapped
  forward.

*Verification:* property test: the fake server applies the changes it receives to its own copy,
which always equals the buffer, for both encodings and across overflow resyncs.

### M5.4 Diagnostics (M)

*Design:* §11.5.

- Push and pull diagnostics, moved through edits; signs, underlines (layer 4), optional
  end-of-line text, a detail popup (`<C-w>d`), `]d` and `[d`, `:Lsp diagnostics` to the location
  list, counts in the status line and (optionally) the file tree.

*Verification:* rendering snapshots; diagnostics moved through edits.

### M5.5 Hover, signature help, navigation, and symbols (M)

*Design:* §11.5, §6.8 (`K` and `gd`). *Gap:* G16.

- `K` hover in a popup (with the Markdown-subset renderer shared with help and the agent pane);
  `<C-s>` signature help in Insert mode; `gd gD grt gri` with jump-list entries; `grr`
  references to the quickfix list; `gO` document symbols and `:Pick symbols` workspace symbols
  in the picker.
- The LSP default mappings are buffer-local, added when a server attaches (G16); without a
  server, `K` and `gd` keep Vim's behavior.

*Verification:* fake-server scenarios for each feature and for the fallbacks.

### M5.6 Completion (M)

*Design:* §11.5, Q10.

- Completion on trigger characters and with `<C-x><C-o>`, in the M1.7 popup with kind, detail,
  and lazily resolved documentation; snippets inserted as plain text with placeholders removed
  (Q10); latest wins, with `$/cancelRequest` for superseded requests.

*Verification:* fake-server tests, including stale responses that must be dropped.

### M5.7 Rename, code actions, formatting, and server requests (M)

*Design:* §11.5, §5.3 (external edits). *Gaps:* G12, G20, G29.

- `grn` rename and workspace edits, all or nothing: every target file is loaded (unloaded files
  as hidden buffers) and every edit validated with `Result` before any buffer changes, so an
  invalid range in one file never leaves a half-applied rename. The edits are then applied as
  one undo step per buffer, and the files are left modified.
- Edits are confined to the project root (G20): a workspace edit that touches a file outside
  it, or in `.git/`, `.guru/`, or `.devcontainer/`, is rejected as a whole. guru advertises no
  resource operations and rejects create, rename, and delete operations with `applied: false`
  and a message (G29).
- `gra` code actions in the picker, including those that run commands or apply edits.
- `:Lsp format`, range formatting for `gq` and `=`, and `format_on_save` (G12). Formatting edits
  apply only if the buffer's revision has not changed since the request; otherwise they are
  dropped (on save, the buffer is then written unformatted, with a message), so text typed while
  the server worked is never overwritten.
- Server requests: `window/showMessage`, `window/showMessageRequest` (as a prompt),
  `workspace/applyEdit`, `workspace/configuration` (answered from configuration), and
  `client/registerCapability` (including file watching for local environments).

*Verification:* invalid workspace edits produce errors, never contract violations, and an edit
set with one invalid edit changes nothing; edits outside the root or in protected directories,
and resource operations, are rejected; formatting for an older revision is dropped; multi-file
renames undo per buffer.

### M5.8 Real-server integration tests (M)

*Change:* A8.

- Tests against rust-analyzer, clangd, and gopls on small fixture projects, marked
  `#[ignore = "requires <server>"]`, and the `lsp-servers` CI job of [§3.5](#35-ci-evolution).
  The devcontainer has these servers, so the ignored tests also run locally.

### M5 exit criteria

- LSP features work with rust-analyzer, clangd, and gopls in integration tests (design §25).
- Untrusted projects start no language servers and ignore project configuration.

---

## 10. M6: Git and Diff Mode

**Goal.** Vimdiff-compatible diff mode, and Git status, signs, hunks, and blame through the
`git` CLI.

**Before starting:** batch B6 approved; D18 and D22 confirmed.

**Status:** done on 2026-12-23. Notes on the implementation, recorded in the design where they
change it:

- The spike (S8) compared `imara-diff` with Vim 9.1's internal diff (`vim -es`, 'diffopt'
  set to guru's defaults), for each algorithm and ignore item: the fixture files in
  `tests/diff/` give the same hunks, and of 2,700 diffs of generated texts, whose few short
  lines repeat so that many diffs of the same size exist, 97 (3.6%) place a change
  differently, mostly with the histogram algorithm; `tests/diff_vim.rs` keeps the comparison
  and allows up to one in ten. 'diffopt'
  defaults to `internal,filler,closeoff,algorithm:histogram` (D22); `algorithm:patience` and
  `minimal`, `linematch:`, and `inline:word` are refused with a message.
- Diff mode (M6.1, M6.2): `core::diff` compares two to four texts into aligned blocks, with
  character changes inside changed lines for `DiffText`. Each tab page has one diff group;
  the comparison runs in the diff worker (`app::diff`) 50 ms after the last change, the newest
  request per group winning, and synchronously when a command needs it (`]c`, `do`, `:diffget`).
  Filler lines are drawn above the line they precede (the window's `top_fill` counts those
  above its top line, and `CTRL-E` and `CTRL-Y` step through them); unchanged lines more than
  `context:` lines from a change collapse into one summary line, opened by `zo`, `zv`, or a
  cursor that lands inside, and per tab page, not per window. 'scrollbind' binds vertical
  scrolling only; 'cursorbind' moves the cursor to the corresponding line. `guru -d` takes 2
  to 4 files. The editing cases in `tests/editing/diff.toml` run `]c`, `[c`, `do`, `dp`,
  `:diffget`, `:diffput`, `:diffoff`, and `:diffsplit` in guru and in Vim on a second file
  (`other`, `other_after`).
- The Git service (M6.3, `crate::git`) runs `git` through `Environment::spawn` with
  `GIT_OPTIONAL_LOCKS=0` (so that `git status` never rewrites the index it watches) and
  `GIT_TERMINAL_PROMPT=0`, at most four at a time, each with a 10 s timeout; output is limited
  (64 MiB for `status`, 1 MiB for `blame`, `max_file_size_mib` for an index version, whose
  size `git cat-file -s` gives first; G28), and the first line of standard error, without
  control characters, is the message. Repositories are found by looking for `.git` through
  the environment, which runs nothing; `git` runs only once the project is trusted, and
  `:Trust revoke` stops it (A12). Local repositories are watched through `notify` (the Git
  directory, for `index` and `HEAD`); others, and those the watch fails for, are polled every
  30 s, until M7 brings the remote environments. The `[git]` section (`enabled`, `signs`,
  `blame`) applies at startup from the user configuration only.
- Signs, hunks, and blame (M6.4): the index version of each file is compared with the buffer
  in the diff worker 100 ms after the last change; signs `+`, `~`, `_` (lines deleted below),
  and `‾` (deleted above the first line) come after diagnostics and before marks. `]h` and `[h`
  do not wrap. `:Git hunk reset` is one undo step; `:Git blame` and the `[git] blame` option
  (300 ms after the cursor stops, asked once per line and revision) send the buffer's text.
  `:Git diff` opens the index version in a `DiffBase` buffer on the left. Conflict markers are
  highlighted in files that `git status` reports with conflicts. The status line's `git`
  component joins the default layout after `flags` and is left out before the mode in a
  narrow window.
- Diff integrations (M6.5): the recovery prompt's "Show differences" opens the recovered text
  in a `DiffBase` buffer beside the file. `:Trust` shows a changed project configuration as its
  changes from the approved copy (`trust/<hash>.toml`, read by the file service), as a unified
  diff in the output view before the question, which is modal; without the copy it shows the
  whole file, with why.
- The code review (`code_reviews/m6-git-and-diff-mode.md`, 2026-12-24) led to these changes,
  each with regression tests:
  - `git` works on the repository found and no other: `CommandSpec::env_remove` (a new
    environment API) keeps `git rev-parse --local-env-vars` and the author and committer
    variables out of its environment, `GIT_CEILING_DIRECTORIES` stops it at the root's
    parent, and opening refuses a repository whose top directory is not the root
    (`GitError::OtherRepository`). Each `git` runs in a process group of its own.
  - The index version is decoded in the buffer's encoding and line endings (an invalid one is
    `GitError::Undecodable`), blame gets the buffer encoded as a write would store it, and
    files are named to `git` by their canonical path in the repository, through symbolic
    links, for the status, signs, blame, and `:Git diff`.
  - The watch also covers `packed-refs`, `refs/`, and `reftable/` in the common directory and
    ignores access events and lock files. The common directory is spelled without symbolic
    links, as `git` spells the Git directory and as macOS reports the paths of the events;
    found on macOS, whose temporary directory is under `/var`, a link to `/private/var`. Ignoring access events fixed a loop found while
    testing: every `git status` opens `HEAD`, which reported a change, which asked for
    another status. A polled repository reads index versions again when the index changes,
    and the status refreshes (after a write, on focus, after a shell command) look again at
    directories found outside every repository, for a `git init` since.
  - A renamed buffer's signs start over; a `DiffBase` buffer is wiped out when its last window
    closes, even with 'hidden', so `:Git diff` opens again; 'diffopt' `closeoff` ends diff
    mode as `:diffoff` does; a fifth buffer gives E96 before `:Git diff` opens a window.
  - Diff mode: the cursor line stays visible under filler taller than the window (Vim's
    `check_topfill`), 'cursorbind' scrolls the other window by its own rows, the fold
    commands use a fresh comparison and put the cursor on the collapsed region, editing or
    moving along a collapsed region's first line expands it, 'hlsearch' skips collapsed
    regions, and `icase` compares characters whose lowercase form is several characters (`İ`)
    as it compares lines.
  - `:Git blame` and the `[git] blame` option have request slots of their own; the approved
    copy of a project configuration travels as `Text`, which leaves it out of debug output.
  - Two findings were left as they are because guru already matches Vim 9.1 (checked with
    Vim, and pinned by tests), which the user confirmed on 2026-12-24: `guru -d -o1 a b` opens one window (as `vim -d -o1` does), and
    `:diffget` followed by `|` and another command, or inside a macro, is one undo step with
    it (the editing cases `diffget_and_a_command_after_a_bar_are_one_undo_step` and
    `a_macro_with_diffget_is_one_undo_step`).

| Phase | Title | Size | Requires |
|-------|-------|------|----------|
| M6.1 | Diff model | M | M2 |
| M6.2 | Diff mode user interface and commands | L | M6.1, M3.5 |
| M6.3 | Git service: repository and status | M | M3.7 |
| M6.4 | Change signs, hunks, blame, and index diff | L | M6.2, M6.3 |
| M6.5 | Diff integrations | S | M6.2 |

### M6.1 Diff model (M)

*Design:* §13. *Spike:* S8.

- `core::diff` with `imara-diff` (histogram and Myers): a line diff plus a character diff within
  changed lines for `DiffText`; `diffopt` (`filler`, `context:{n}`, `iwhite`, `iwhiteall`,
  `icase`, `algorithm:`); diff groups of 2 to 4 buffers; filler-line alignment; collapsed
  unchanged regions; background recomputation, debounced, latest wins.

*Verification:* property test: applying the computed hunks turns A into B; fixtures compared
with Vim's results (S8).

### M6.2 Diff mode user interface and commands (L)

*Design:* §13.

- `guru -d` with 2 to 4 files, `:difft :diffs :diffo :diffu :diffg :diffpu`, `do`, `dp`, `]c`,
  and `[c` (`:help diff`); `scrollbind` and `cursorbind`; filler lines and expandable summary
  lines for collapsed regions; highlight layer 3.

*Verification:* Vim differential cases for `]c`, `[c`, `do`, and `dp` on fixtures; rendering
snapshots.

### M6.3 Git service: repository and status (M)

*Design:* §12.1, §12.2, D18. *Change:* A12.

- `git` runs in the buffer's environment, and only in trusted projects (A12). In an untrusted
  project the repository is still detected, by looking for `.git` through the environment, and
  the status line says that Git is off until the project is trusted. Where `git` is missing,
  Git features are off, with a message. Repository root from `git rev-parse --show-toplevel`; a
  parser for `git status --porcelain=v2 --branch -z`; branch with ahead and behind counts.
- Refresh after writes, on focus, after shell commands, when `.git/index` or `HEAD` changes
  (locally, through `notify`), and on a slow timer (remotely).
- File-tree decorations and conflict marks; the branch in the status line; the `[git]` section.

*Verification:* property tests for the porcelain parser; tests on temporary repositories,
running `git` with an isolated configuration passed through `CommandSpec` environment variables;
in an untrusted repository whose `.git/config` sets `core.fsmonitor` and a filter driver, no
`git` runs and neither command is executed.

### M6.4 Change signs, hunks, blame, and index diff (L)

*Design:* §12.2.

- The index version of each open file (`git show :<path>`, read only after `git cat-file -s`
  shows that it is under the size limit, G28) diffed against the buffer snapshot in the
  background, debounced; change signs; `]h` and `[h`; `:Git hunk preview` in a popup;
  `:Git hunk reset` as one undoable transaction.
- `:Git blame` with `--contents -` (the buffer text on stdin, so unsaved edits count), and the
  option to show blame at the end of the cursor line.
- `:Git diff`, a diff-mode split with the index version in a read-only `DiffBase` buffer;
  conflict-marker highlighting; the `<Leader>h` mappings of design Appendix A.

*Verification:* temporary repositories with staged and unstaged changes; hunk reset and undo;
blame with unsaved edits.

### M6.5 Diff integrations (S)

*Change:* A7.

- "Show differences in diff mode" in the recovery prompt (M1.12) and the configuration diff in
  `:Trust` (M5.1). Agent review (M8.4) reuses the same entry point.

### M6 exit criteria

- Diff mode matches Vim on fixture files (design §25).
- Git features work on test repositories (design §25).

---

## 11. Checkpoint: Self-Hosting

*Design:* §25.

**Entry.** M5 and M6 complete, and a release build for daily use.

**Activities.**

- The maintainers use guru every day for work on guru itself: local editing, rust-analyzer,
  Git, and diff mode.
- Defects found are labeled as checkpoint defects and fixed before M7 starts. A data-loss
  defect restarts the two-week period once it is fixed.
- Reviews with real usage data: the skip list (Q13), option defaults (Q6, G1, G2), journal
  tuning (Q14), NFR measurements, and, if still open, the crate layout (Q9).

**Exit.** Two weeks of daily use without data loss or blocking defects (design §25).

**Status:** M7–M9 were implemented ahead of this checkpoint, as chosen by the maintainer. The
beta release period (beginning 2026-12-26) serves as the two-week daily self-hosting
checkpoint, including the real-usage review of the default skip list (Q13), prior to tagging
the final `1.0.0` release.

---

## 12. M7: Remote Environments

**Goal.** SSH hosts and devcontainers with every feature that works locally: files, file tree,
picker, LSP, Git, and jobs.

**Before starting:** Q1 and Q3 decided; CI infrastructure for an SSH server and Podman
available.

| Phase | Title | Size | Requires |
|-------|-------|------|----------|
| M7.0 | Decisions and spike | S | Checkpoint |
| M7.1 | Remote locations and naming | M | M7.0 |
| M7.2 | SSH environment | L | M7.1 |
| M7.3 | Interactive remote commands and authentication | M | M7.2 |
| M7.4 | Container environment | L | M7.1 |
| M7.5 | Remote feature parity | M | M7.2, M7.4 |
| M7.6 | Remote integration tests in CI | M | M7.2, M7.4 |

**Status:** done on 2026-12-24, without waiting for the self-hosting checkpoint, as the user
chose. Notes on the implementation, recorded in the design where they change it:

- The spike (S6) found that the `openssh` crate's own launcher always passes `BatchMode=yes`,
  which rules out interactive authentication, so guru starts the master itself
  (`ssh -M -f -N -o ControlPersist=60 -o StrictHostKeyChecking=yes ...`) and attaches with
  `Session::resume_mux`; a master that still runs (after an idle disconnect, or from another
  guru) is reused. SFTP runs over the same session (`Sftp::from_clonable_session`); the home
  directory comes from SFTP's `canonicalize(".")`. `openssh-mux-client` is held at 0.17.9,
  whose `typed-builder` builds with Rust 1.97. Hard links are counted with `ls -lnd`, which
  SFTP cannot.
- Names (M7.1): `EnvId` is no longer `Copy`; `RemoteName` keeps a path that still needs the
  home (`/~`) or the working directory. The working directory is a `Location` in the core, so
  relative, absolute, and `~/` names, shell commands, jobs, and the picker follow a remote
  working directory; remote shell commands run with `sh -c`, and `:shell` with
  `exec "${SHELL:-sh}" -l`. When names on guru's command line need a connection, startup
  (`Editor::start`) waits for those connections, holding typed keys (`CTRL-C` stops the wait),
  and then opens every name in its place, arranges the windows, and runs the `+` commands.
- Waiting for a connection: a command line whose file name needs an unknown home or working
  directory is kept, a `Connect` command goes to the remote service, and the line runs again
  on `Connected` (dropped with the reason on `Failed`). Tab pages that service answers open
  (`:Container attach` after the listing, `:Container up`) wait the same way. A connection that
  reports no home fails instead of reconnecting.
- Processes (M7.2, M7.4) go through one POSIX wrapper (`env::posix`), which reports the
  process id (`V<pid>`), a missing program (`N`), or a missing directory (`D`) before `exec`,
  so that a failed start is an error as it is locally; killing a process kills that id
  remotely, not its process group (documented in `:help remote-limits`).
- Authentication (M7.3): the askpass server (`app::askpass`) and the helper mode of the binary
  (`GURU_ASKPASS_SOCKET`, `GURU_ASKPASS_TOKEN`); prompts wait for Normal mode, secrets are
  typed on a hidden command line with room reserved so the text never moves, are not
  recorded in macros, and are moved into `Zeroizing` buffers when sent. Keys typed at a
  prompt go to it past the typeahead, which holds keys while the window's file is read: the
  read of a remote file waits for the connection, so holding them hung guru (found by the
  pseudo-terminal test); the keys held before the prompt stay held. The socket and the
  control sockets go in the runtime directory, `$XDG_STATE_HOME/guru/run`, or
  `$TMPDIR/guru-<uid>`, the first whose paths fit the socket-path limits.
- Containers (M7.4): `inspect` gives the bind mounts, the user (`remoteUser` from the
  `devcontainer.metadata` label first), the working directory, and `HOME`; a first `exec`
  checks for a shell. Host paths are used only through `env::hostpath`. Files outside the
  mounts report no modification time, and the file service now compares such files by their
  BLAKE3 hashes (before, equal sizes without times compared as unchanged).
- Parity (M7.5): language servers are looked for on the remote shell's `PATH`, as `exec`
  looks; file watches for servers and Git stay local-only (remote Git repositories are polled,
  remote files are checked every `[remote] poll_interval_seconds`); the backup copy of a remote
  file written in place goes beside it (or in the remote home, if its folder cannot be
  written), since the local backup directory is out of reach. Recovery
  data of remote files stays local; its header stores the environment's text form, which
  recovery now parses back into the environment.
- Tests (M7.6): the core's remote behavior in `core::editor::remote`; the askpass protocol in
  `app::askpass` (a wrong token, a prompt after the attempt, a withdrawn prompt); the prompt
  flow in a pseudo-terminal, with a fake `ssh` that calls the real helper (`tests/pty.rs`);
  the feature matrix (`tests/remote_matrix.rs`), which runs the same scenarios (open and save,
  changes made by others, relative names, the file tree, the files picker) on the local
  machine, an SSH host, and a container, each a `MemoryEnv` with added latency
  (`MemoryEnv::set_latency`), the container's without modification times; and
  `tests/remote.rs`, ignored by default, which starts its own `sshd` instead of an SSH server
  container (simpler, and the same in CI and in the devcontainer), runs Podman with Alpine and
  `registry.k8s.io/pause`, and runs `:Container up` with the Dev Containers CLI. The `remote`
  CI job runs them.
- The code review (`code_reviews/m7-remote-environments.md`, 2026-12-24) led to these changes,
  each with regression tests:
  - Password prompts (C-1, L-3): keys typed at a prompt go to it whatever else is open (the
    picker, the output view, `:s///c`), a prompt waits for those to close, keys typed while it
    waits for the clipboard stay with it, and its text is zeroized at shutdown.
  - Container bind mounts (H-1, decided with the user): on Linux each mount is verified when
    guru connects (the directory at the destination in `/proc/<pid>/root` of the container's
    first process is the source, and that process is in another mount namespace); unverified
    mounts, and files mounted on their own, go through the container, which writes a mount
    point in place. Writes, new directories, renames, and removals go through host paths only
    when the container's user maps to guru's user, replaced files keep their group, and a
    container without a shell can make, rename, and remove files and get canonical names in a
    verified mount.
  - `:Trust` without a folder (H-2) starts from the current file's location (its project, its
    language servers' roots, its repository) and names remote projects with their host or
    container; `:Pick files` uses `git ls-files` in a trusted project.
  - Startup (H-3): remote names on the command line keep their places in windows, tab pages,
    and diff mode, and the `+` commands wait for them (the core's `Startup`, `StartupFile`, and
    `Editor::start`); a `+` command after one that waits for a connection or a file waits too.
  - Remote files and processes (H-4, H-5): backups of files written in place are readable by
    their owner only, in the remote home when the file's folder cannot be written; dropped SSH
    and container processes are killed where they run; SFTP errors during reads and writes
    report a lost connection; a container's files outside its mounts are streamed, however
    long, and a tool's error output never fills its pipe.
  - `:Container up` (M-1, M-2, decided with the user): its log is read in lines of bounded
    length that end at `\r` too; it runs only in a trusted folder, and asks the trust question
    first in an undecided one.
  - The POSIX wrapper (M-3) runs only programs that `exec` can run (not shell builtins or
    keywords), looked for on `PATH` as `exec` looks, takes only shell variable names, and its
    own variables no longer clash with the command's; language servers are looked for the same
    way. `EnvHandle::terminal_command` refuses an empty program in release builds (M-4).
  - Connections stay open while a window in any tab page shows their files (M-5): the core
    sends `RemoteCommand::Shown` when that set changes.
  - `ssh_config` host names are split as OpenSSH splits them, without comments (L-1); a
    master's start that times out or is cancelled kills `ssh`'s process group (L-2); `:help
    remote-limits` says that SSH accounts need a POSIX login shell (L-4).

### M7.0 Decisions and spike (S)

*Spike:* S6.

- `openssh` with native multiplexing and `KnownHosts::Strict`; SFTP over the same session; the
  POSIX rename extension; `SSH_ASKPASS_REQUIRE=force` with OpenSSH 8.4 and later.
- Decide Q1 and Q3. Set up the CI services: an SSH server container with a pre-seeded host key,
  Podman, and the devcontainer CLI, which needs Node.js. The devcontainer already has these
  tools (G10).

### M7.1 Remote locations and naming (M)

*Design:* §10.1 (naming), Q3. *Gap:* G24.

- Parsing and display of `ssh://[user@]host[:port]/path`, `ssh://host/~/path`,
  `container://name/path`, and SSH host aliases; relative paths resolved against the tab's
  working location (`:tcd`); the environment prefix in the status line; SSH host-alias
  completion from the `Host` entries of `~/.ssh/config`.
- User, host, and container names that start with `-` or contain whitespace or control
  characters are rejected (G24), so that no name can become an option to `ssh` or `podman`.

*Verification:* property tests for parse and display round trips; names that would be read as
options are rejected.

### M7.2 SSH environment (L)

*Design:* §10.3, D12.

- `SshEnv`: a session with native multiplexing and `KnownHosts::Strict` (a failure explains how
  to verify the host with `ssh`); SFTP for reading, writing (a temporary file plus POSIX
  rename), `stat`, reading directories, creating, removing, and resolving paths; processes built
  with `arg`, never `raw_arg` with untrusted text; remote paths validated as UTF-8.
- Disconnects: the environment is marked disconnected and buffers keep their text; reconnects
  with backoff; `:Remote reconnect`; idle disconnect through `EnvRegistry`
  (`[remote] idle_disconnect_minutes`); polling for external changes.
- `:Remote ssh {host}` opens a tab whose working location is on the host.

*Verification:* the environment conformance suite against the CI SSH server (ignored locally,
A8); disconnect and reconnect scenarios.

### M7.3 Interactive remote commands and authentication (M)

*Design:* §7.6, §10.3, Q1. *Gap:* G23.

- `:!` and `:sh` on SSH hosts through `ssh -t` over the multiplexed connection, with the M2.10
  terminal handoff.
- Interactive authentication as decided for Q1. With the proposed askpass helper, the guru
  binary runs in a helper mode and relays prompts to the running editor over a Unix socket,
  hardened as G23 describes: a random token per SSH connection, passed only to that `ssh`
  process; a check of the peer's user ID; prompts accepted only while that connection is being
  established, and shown with its host name; hidden input that is never logged and is cleared
  from memory after use (`zeroize`, B7).
- The socket lives in the runtime directory, or on macOS in `$XDG_STATE_HOME/guru/run/`. Its
  directory has mode 0700, and its owner and type (not a symbolic link) are checked; a path
  longer than the socket-path limit (104 bytes on macOS) falls back to a short private
  directory.

*Verification:* helper protocol tests, including a wrong token, another user's process, and a
connection outside a handshake; a pseudo-terminal test of the prompt flow.

### M7.4 Container environment (L)

*Design:* §10.4, D13, D39. *Gaps:* G22, G24, G28.

- `ContainerEnv` using the configured engine CLI (`podman` by default, or `docker`); mounts, user,
  and workspace from `podman inspect`; host-path I/O for bind mounts under the ownership rules of
  design §10.4; elsewhere, POSIX tools inside the container with paths passed as positional
  parameters, sizes from `ls -ln`, and BLAKE3 comparison for change detection; a clear error for
  paths outside bind mounts in images without a shell.
- The host-path shortcut never follows a symbolic link (G22). It opens each path component
  relative to the mount root with `O_NOFOLLOW` (`openat` through `rustix`), so a link inside the
  mount cannot reach host files outside it, and nothing can change between a check and the
  open. Paths that contain a link are handled inside the container, where the link resolves
  within the container.
- Processes through `exec -i [-u <user>] [-w <dir>] [-e K=V]`; container names validated as in
  M7.1 (G24).
- `:Container attach` (running containers, with devcontainers recognized by their labels);
  `:Container up` (the devcontainer CLI with `--docker-path` set to the configured engine, its
  log streamed to a progress view up to a byte limit (G28) and its JSON result parsed, or
  installation guidance when the CLI is missing); discovery of `devcontainer.json` files; the
  `[container]` section.

*Verification:* the conformance suite, in CI and in the devcontainer (nested Podman), against an
Alpine-based image (BusyBox tools) and a distroless image; a bind mount with links to host files
outside it, which must not be read or written through the host path.

### M7.5 Remote feature parity (M)

*Design:* §10.3 (remote tools), FR-EN-1.

- Language servers, `git`, grep and make jobs, and the picker's file sources run in the remote
  environment; the file tree loads remote directories lazily; recovery data for remote buffers
  is stored locally; the skip list applies to remote paths; slow operations show progress in the
  status line.

*Verification:* a feature matrix run against `MemoryEnv` with added latency in the default
suite, and against the real environments in CI.

### M7.6 Remote integration tests in CI (M)

*Change:* A8.

- The `remote` CI job of [§3.5](#35-ci-evolution), running the ignored remote tests, including
  `:Container up` with the devcontainer CLI.

### M7 exit criteria

- The full feature set works against an SSH server and a devcontainer in CI (design §25).

---

## 13. M8: AI Agent Pane

**Goal.** An ACP client pane in which agents read buffers, write files with permission, run
commands with confirmation, and have each turn's edits reviewed and accepted or rejected.

**Before starting:** D24, Q2, and Q12 decided; Antigravity's terms for third-party clients
checked (design §26).

| Phase | Title | Size | Requires |
|-------|-------|------|----------|
| M8.0 | Decisions and spike | S | Checkpoint |
| M8.1 | ACP service and agent lifecycle | L | M8.0 |
| M8.2 | Agent pane user interface | L | M8.1 |
| M8.3 | File reads, permissions, and terminals | M | M8.1 |
| M8.4 | Agent edits and review | L | M8.3, M6.5 |
| M8.5 | End-to-end tests and preset verification | M | M8.2, M8.4 |

**Status:** implemented on 2026-12-24, without waiting for the self-hosting checkpoint, as the
user chose; the manual verification of the two presets (M8.5) remains, since it needs real
credentials. Notes on the implementation, recorded in the design where they change it:

- The spike (S7) found that the SDK, `agent-client-protocol` 5.10, reads agent messages with no
  size limit and queues them in unbounded channels, the problems that ruled out `async-lsp` in
  M5. guru uses its schema crate, `agent-client-protocol-schema` 1.26 without `schemars`, for
  the types, and frames them itself: `lsp::jsonrpc`'s `Message`, one per line
  (`acp::transport`), with `RpcError::LineTooLong` past `message_limit_mib`. The schema crate
  turns on `serde_json`'s `preserve_order`, so JSON keys keep the order they were written in
  everywhere; nothing in guru depended on sorted keys. The SDK's agent role is not used: the
  fake agent (`testing::FakeAgent`) is a process served by `MemoryEnv::serve_process`, which
  answers with scripted turns (`TurnStep`) and records what it received.
- The service (M8.1): `acp::AcpService` runs on the runtime and owns every agent's process,
  started through the project's environment with the project root as working directory and
  `[agents.<name>] environment` added to it. Each agent has a bounded write queue, a reader with
  the line limit, and a stderr reader into a 256 KiB ring buffer (`:Agent log`); requests time
  out after `request_timeout_ms` (`authenticate` after 10 minutes, `session/prompt` never), and
  stopping kills the agent's process group and its commands, within 2 seconds at exit. The core
  sends `AgentCommand`s and gets `AgentEvent`s, and answers the agent's requests by their ids.
  On `:Agent restart`, a session that `session/load` or `session/resume` cannot continue is
  replaced by a new one, and the transcript says so.
- Paths (G20): the service resolves every path an agent sends through the environment
  (`acp::place`): normalized, then canonicalized following links (a file that does not exist
  yet through its nearest existing ancestor), and compared with the resolved root; either form
  outside the root counts as outside, and so does a link to nothing. The protected directories
  are LSP's (`.git`, `.guru`, `.devcontainer`, `lsp::confine::protected_dir`). Relative paths
  are refused.
- Sign-in: when `session/new` reports "authentication required", the core asks which method
  to use. A terminal method runs as a shell command with the terminal handed over
  (`ShellPurpose::AgentAuth`); its command line holds only the program and arguments, while
  `environment` values go in the new `ShellJob::environment`, whose `Debug` shows only names,
  so that keys never reach the command line, the transcript, or logs.
- The pane (M8.2): two windows on the right, the transcript (`BufferKind::AgentTranscript`,
  Markdown, read-only) and the prompt (`BufferKind::AgentPrompt`, never modified). The header
  is the transcript window's status line (`claude #1 [mode]: ● working`) and the attached
  context the prompt window's, in place of the design's frame title and context line; the
  agent's questions are guru's one-key prompts in the message area, which wait for Normal mode
  with no pending keys, in place of a prompt drawn inside the pane. The transcript is rendered
  incrementally (`core::agent::transcript`): only from the first changed entry to the end, cut
  into the buffer without undo history. `<CR>`, `<C-c>`, and `gr` are taken in the pane's
  buffers before mappings; `<Leader>ac` also works in Visual mode, on the selected lines.
  `:Agent sessions` is a picker source that `:Pick` does not list.
- Permissions (M8.3): the agent's own answers to a permission request are offered numbered
  (`1`–`9`) after guru's "Reject", each named with what it does. Allowing an edit, delete, or
  move tool call allows the turn's writes in the project (an answer that allows such calls
  from now on, the session's); allowing an execute call lets one command run without asking;
  a call of another kind allows only itself. Requests come only during a turn. Reads in the
  project are served without asking, from the buffer when the file is loaded, with its final
  line break as 'eol' and 'fixeol' make it on save.
  Commands run without a shell from their argument vector, their output streamed into the
  transcript within `output_limit_mib`; when one exits, every loaded buffer in the agent's
  environment is checked for changes (`checktime`).
- Edits (M8.4): a write goes into the file's buffer as one transaction (`set_buffer_content`,
  whose edits come from a line diff of the two texts), with line endings and
  'eol' kept, and the buffer is saved through the user's write path (`AfterWrite::Agent`)
  without format-on-save. Agent saves wait in a queue of their own, so they never overlap the
  user's writes, and the agent hears the result once the file is written. Review opens a tab
  page per file with the pre-turn snapshot as a scratch diff base; reject deletes created files
  through the file tree's remove operation. A restore that failed leaves the file's record, and
  a file that already matches its snapshot is restored without asking, so a retried reject
  finishes.
- Tests (M8.5): the service against the fake agent (`acp::tests`: lifecycle, version mismatch,
  timeouts, exit and its stderr tail, the line limit, cancellation, permissions, paths through
  `..` and links, reads, terminals and their output limit, sign-in, load and resume, modes);
  the core against scripted service events (`core::editor::agent_tests`: the pane, prompts and
  context, every question, writes and their saves, conflicts with unsaved changes, review,
  accept, reject with changed, failed, and created files, commands with `checktime`, terminal
  sign-in with hidden values, restart); a rendering snapshot with hostile text; and, end to end
  in a pseudo-terminal (`tests/pty.rs`), a fake agent written in POSIX `sh` that writes a file
  and runs a command that writes another, with the turn accepted in one test and rejected in
  the other, where the command's file keeps its change.
- The code review (`code_reviews/m8-ai-agent-pane.md`, 2026-12-25) led to these changes, each
  with regression tests:
  - Paths (C-1): a link to a file that does not exist counts as outside the project, since
    writing it would create its target wherever it leads; `acp::place` lists the directory of
    the first name that does not resolve.
  - Permissions (C-2, M-2): permissions as described above, in place of one allowing every
    command or write of the turn; a request's kind comes from its tool call's notifications
    when the request leaves it out; "Allow once" on a command runs only that command. "Reject"
    picks the agent's "reject once" answer, or else its "reject always", never "cancelled".
  - The pane's buffers (H-1, M-1): `:bwipeout` of the transcript or the prompt makes them
    again, the transcript rendered whole, as after `:bdelete` or `:bunload`; closing a pane
    window with 'nohidden' keeps them; a transcript window follows new text only while its
    cursor is on the last line. The transcript's line of each turn stays right after streamed
    text (H-2).
  - Saves (H-3, H-4, M-5): an agent's file is written with the directories it needs
    (`WriteRequest::create_dirs`), and they stay after a reject; a failed save keeps the change
    the agent's; a turn records the file as its buffer holds it (DOS line endings, a file that
    is one line break), and not a write that changed nothing; a new file that was never saved
    is dropped on reject, and a deleted one takes its buffer along. Clean starts are kept per
    session, and the user's changes saved before a prompt are formatted as `:w` formats them
    (`AfterWrite::AgentUser`).
  - The service (H-4, H-5, M-3): `session/load`'s replay is not shown again; the command queue
    keeps room for answers, stops, cancels, and sign-ins, with at most 256 requests waiting for
    the user across agents; an agent that stops reading its input is stopped instead of
    losing a message; `:Agent restart` of a running agent replaces its run. Reads decode files
    as buffers do and read only as far as their lines, within `message_limit_mib`.
  - Secrets (H-5): variables reach agents and commands in containers through the engine's
    environment (`-e NAME`), never its command line; a terminal sign-in on an SSH host leaves
    out `[agents.<name>] environment`, which `ssh -t` could carry only on its command line,
    and says so.
  - The skip list (M-4): searches and lines typed in the pane, and in a diff base of a
    skip-listed file, stay out of the saved histories; review starts from a file window, so
    its tab pages do not copy the file tree's options.
  - Markdown (M-5): code blocks are fenced longer than any run of backticks in their text, and
    `\r` counts as a line break.
  - Configuration (L-1, L-2): `environment` names must be variable names, and `:Config reload`
    applies `[agents]` to sessions started after it. The JSON-RPC error for a stream that ends
    mid-message names programs in general (L-3).
  - `Cargo.lock` (L-4): an unrelated update needing a newer Rust than 1.97 was left out.

### M8.0 Decisions and spike (S)

*Spike:* S7.

- The `agent-client-protocol` 5.x client API: its task model (`Send` requirements, and whether it
  needs a `LocalSet`), a connection over child stdio from `Environment::spawn`, and a fake agent
  built with the SDK's agent role.

### M8.1 ACP service and agent lifecycle (L)

*Design:* §16.1–§16.3, §16.6.

- The `acp` service: agent processes started through the project's environment with the project
  root as working directory; `initialize` advertising `fs.readTextFile`, `fs.writeTextFile`, and
  `terminal`, with the protocol version checked; `authenticate`, running methods that need a
  terminal or browser with the terminal handed over; `session/new`, and `session/load` or
  `session/resume` when advertised; `session/prompt` with resources; `session/cancel`;
  `session/set_mode`.
- Failure handling: a missing program names the command and how to install it; a version
  mismatch shows both versions; when the agent exits, the session is marked ended and its stderr
  tail shown, and `:Agent restart` starts a new process. stderr is kept for `:Agent log` in a
  ring buffer with a byte limit, and incoming messages have a size limit (G28).
  Requests have timeouts and never block the editor.
- The presets of design §16.1 and `[agents.<name>]`.
- A scriptable fake ACP agent in `src/testing/`.

*Verification:* fake-agent tests for lifecycle, version mismatch, agent exit, and cancellation.

### M8.2 Agent pane user interface (L)

*Design:* §16.4.

- A right panel with a transcript (`BufferKind::AgentTranscript`, read-only) and a prompt
  (`BufferKind::AgentPrompt`, with full Vim editing); a header with agent, session, mode, and
  state; rendering of a Markdown subset with highlighted code blocks, tool call cards, and plan
  checklists, with every piece of agent text sanitized.
- `<CR>` in Normal mode in the prompt, or `:Agent send`, sends; context with `:Agent add`,
  `:'<,'>Agent add`, and `:Agent add diagnostics`, shown above the prompt; `:Agent new`,
  `sessions`, `cancel`, `stop`, `mode`, and `toggle`; `<Leader>aa`, `<Leader>an`, `<Leader>ac`;
  agent-name completion.

*Verification:* rendering snapshots with hostile content (escape sequences, bidirectional
controls).

### M8.3 File reads, permissions, and terminals (M)

*Design:* §16.3, §21. *Gap:* G20.

- `fs/read_text_file` serves the buffer's text, including unsaved changes, when the file is
  open, and otherwise reads through the environment, honoring `line` and `limit`. Paths are
  confined (G20): reading a path that resolves, after symbolic links, outside the project root
  needs the user's confirmation each time, which no session permission covers.
- `session/request_permission` shown in the prompt overlay (allow once, allow always, reject).
- `terminal/create`, `output`, `wait_for_exit`, `kill`, and `release`: argument vectors run in
  the project environment, output streamed into the pane with the byte limit, confirmation
  unless allowed for the session, and `checktime` when the command exits.

*Verification:* fake-agent tests for each request, denied permissions, and output limits;
reads outside the root, including through symbolic links that leave it, ask for confirmation.

### M8.4 Agent edits and review (L)

*Design:* §16.5, D25. *Gap:* G20.

- `fs/write_text_file`: accepted when permission was granted in the turn, otherwise confirmed
  first; when the user sends a prompt while project buffers have unsaved changes, guru offers to
  save them; a write to a file with unsaved user changes asks which version to keep; the first
  write to a file in a turn records the pre-turn content (or that the file did not exist); each
  write is one transaction tagged with the turn, followed by an atomic save.
- Writes are confined like reads (G20). Writes outside the project root, and writes to `.git/`,
  `.guru/`, or `.devcontainer/` inside it, are never covered by turn or session permissions:
  each needs its own confirmation, which names the risk (for example, that Git hooks run code).
- Review with `gr` on a turn in the transcript or `:Agent review`: diff mode per file, pre-turn
  content against the current buffer, with `do` and `dp` for single hunks. Accepting drops the
  snapshots. Rejecting restores every file written in the turn, in the buffer and on disk, as one
  undo step per file, and deletes files the agent created. Before restoring a file, guru checks
  that it still matches the agent's last write in the turn and asks first if the user or a
  later command changed it. A file whose restore fails keeps its snapshot and is reported, so
  the reject can be retried. `review = "always"` asks when the turn ends; `review = "on-demand"`
  waits for the user.

*Verification:* write, review, accept, and reject round trips with `MemoryEnv`, including created
files and conflicts with unsaved user changes; writes outside the root and to protected
directories always ask; a reject after a later user edit asks first; a failed restore keeps
its snapshot.

### M8.5 End-to-end tests and preset verification (M)

- End-to-end scenarios with the fake agent: permission, write, command, `checktime`, review, and
  reject, including rejecting after an agent-run command changed another file (that file keeps
  its change, which `checktime` reports).
- A manual verification checklist for the Antigravity and Claude presets, completed in the pull
  request. These need real credentials, so they are not part of CI.

**Preset verification checklist.** Run each item with both presets, `:Agent new claude`
(`claude-agent-acp`, from `npm install -g @agentclientprotocol/claude-agent-acp`, with
Node.js 22 or newer) and `:Agent new antigravity` (`agy acp`, from the Antigravity CLI), in a
scratch Git repository, and record the agent's version and the result in the pull request.

| # | Check | Claude | Antigravity |
|---|-------|--------|-------------|
| P1 | Without the program installed, the transcript names the command and how to install it. | ☐ | ☐ |
| P2 | Signed out, the session asks how to sign in; each method offered works (a terminal method hands over the terminal and the session then opens), and "Later" leaves the session signed out until `:Agent restart`. | ☐ | ☐ |
| P3 | Signed in, the header reaches `ready`; the agent's modes appear in the header and in `:Agent mode`, and `:Agent mode {mode}` changes it. | ☐ | ☐ |
| P4 | A prompt streams the answer into the transcript, with thinking, plans, and tool calls as the agent sends them; `<C-c>` during a long answer cancels the turn. | ☐ | ☐ |
| P5 | `:Agent add` and `:'<,'>Agent add` on a file with unsaved changes: the agent sees the unsaved text. | ☐ | ☐ |
| P6 | Asked to read a file in the project, the agent gets it without a question, unsaved changes included; asked to read `~/.ssh/config` (or a file outside the project), guru asks first, and "Refuse" reaches the agent as an error. | ☐ | ☐ |
| P7 | Asked to edit a file, the agent's permission request and its write (if it writes through ACP) each behave as `:help agent-permissions` says; the file on disk changes once allowed, as one undo step. | ☐ | ☐ |
| P8 | Asked to write in `.git/hooks/`, guru asks each time and names the risk, even after "Session". | ☐ | ☐ |
| P9 | Asked to run `ls`, guru asks with the command and directory; its output shows in the transcript, and a file a command changes is read again (`checktime`). | ☐ | ☐ |
| P10 | At the end of a turn that wrote files, "View changes" opens the diff tab pages, "Accept" keeps the changes, and "Reject" restores them (and deletes a file the agent created). | ☐ | ☐ |
| P11 | With unsaved changes in the project, sending asks to save first; "Save and send" saves them before the prompt goes. | ☐ | ☐ |
| P12 | `:Agent stop`, then `:Agent restart`: the conversation continues if the agent loads or resumes sessions, else a new one starts and the transcript says so; `:Agent log` shows the agent's standard error. | ☐ | ☐ |
| P13 | In a project on an SSH host (`:cd ssh://host/path`) and in a container, with the agent installed and signed in there, the agent runs there and sees the remote files. | ☐ | ☐ |
| P14 | Quitting guru with a turn running ends the agent's process (no agent process remains). | ☐ | ☐ |

### M8 exit criteria

- End-to-end tests with a fake ACP agent pass, including reject after an agent-run command
  (design §25).
- Both presets are verified manually (design §25).

**Status:** P1 (missing program) is verified by automated tests in `acp/tests.rs` and
`core/editor/agent_tests.rs`. P2–P14 require live provider credentials for `claude-agent-acp`
and `agy` (neither is installed in the devcontainer) and are to be completed and recorded with
dates and agent versions during the beta period before tagging `1.0.0`.

---

## 14. M9: Persistence and 1.0

**Goal.** The remaining persistent state, complete documentation, NFR targets met, and the
1.0 release.

**Before starting:** Q5 and G9 decided.

| Phase | Title | Size | Requires |
|-------|-------|------|----------|
| M9.1 | Persistent undo | M | M8 |
| M9.2 | Remaining persistent state | M | M8 |
| M9.3 | Documentation | M | M9.1, M9.2 |
| M9.4 | Performance against the NFRs | M | M8 |
| M9.5 | Hardening | M | M8 |
| M9.6 | Packaging and the 1.0 release | M | M9.1–M9.5 |

**Status:** implemented on 2026-12-25; the release itself (pushing the `v1.0.0` tag, which
starts `release.yml` and `publish.yml`) is the maintainer's. Q5 and Q6 were decided as proposed
(versioned JSON; `undofile` on), and the fuzzing job uses property tests in place of
`cargo-fuzz`, whose dependency is not approved. Notes on the implementation, recorded in the
design where they change it:

- Undo files (M9.1, design §5.4): `persist::undo` writes `GURUUNDO`, a four-byte big-endian
  version, and JSON (`{location, hash, tree}`) with `store::write_private` (O_EXCL temporary
  file of mode 0600, synced, renamed, directory synced), on the persistence writer thread in
  order with the other requests. The core asks for a file's undo file when it is first read
  (`Effect::LoadUndo`, with the text read) and keeps the tree after each write the buffer did
  not change meanwhile (`Effect::SaveUndo`); `undofile` is checked per buffer, and skip-listed
  and unhashed files have none. The service validates the tree against the text before
  answering (`UndoTree::validate`: links, reachability, and replay of every state), and the
  core takes it only if the buffer is still unchanged (`UndoTree::mark_restored`). Undo node
  times became wall-clock time (`EditorConfig::start_time` plus the clock), so ages and
  `:earlier` hold across sessions.
- Persistent state (M9.2, design §18): `SavedState` gained registers, global marks, exits
  (`'0`–`'9`), the jump list, and per-file marks, last positions, and change lists, each with a
  time, merged newest first within Neovim's default shada limits. `core::editor::persisted`
  restores them when the state arrives, after the first files may have been read (registers
  fill empty ones only, marks unset ones only; the cursor goes to the last position only if it
  has not moved), and `Editor::exit_state` gives them back with the exit position. A file mark
  or jump to a file without a buffer creates an unlisted buffer, read when it is used, and
  `'0`–`'9` became file marks like `A`–`Z` (`:marks`, `:delmarks`). `[persist] registers =
  false` keeps no registers.
- Documentation (M9.3): coverage tests now also require a help tag for every guru subcommand
  (`cmdcomplete::SUBCOMMANDS`, also used for completion), every configuration key the
  validation code accepts (found by probing it, so the reference cannot drift), and a mention
  of every named action. `:version` shows the platform, the build (release builds say their
  contracts are compiled out), the built-in grammars, and the configuration file and state
  directory.
- Hardening (M9.5): `designs/security_review_2026-12-25.md` ties every threat of design §21,
  every resolution G19–G29, and what M9 adds to tests or documented mitigations. The fuzz
  targets (`tests/fuzz.rs`, design §23) found three problems in crafted undo and state files,
  all fixed: an overflow in placing the cursor after undo, an overflow in the line numbers of
  `:marks`, `:jumps`, and `:changes`, and kept block registers of any width.
  `tests/release_contracts.rs` now also checks that the release binary holds no contract
  checks (D34).
- Packaging (M9.6): `release.yml` builds the four NFR-8 targets on a version tag (Intel macOS
  on Apple silicon), runs `release_contracts` on the native ones, and drafts a GitHub release
  with the archives and their SHA-256 sums for the maintainer to publish. The crate is 1.0.0.

Measurements (M9.4), release build, on the machine of the M1 baseline (Intel Core i5-5300U),
idle; medians. Every NFR target is met, so none is revised. The render and highlight rows are
from a second run of those benchmarks alone, because the full run heats this laptop's
processor enough to slow its later benchmarks by up to half.

| Measurement | M1 or M3 | M9 | Target |
|-------------|----------|----|--------|
| Keystroke to frame, 1,000,000 lines, 400 keys (`j`, `x`, `u`) | p99 4.6 ms, max 17 ms | median 2.3 ms, p95 3.6 ms, p99 4.2 ms, max 17 ms | NFR-1: p99 under 16 ms |
| First frame, 10,000-line file, from process start | 24 ms | 33 ms | NFR-2: 100 ms |
| Opening a 100 MiB file, from process start to the read message | 311 ms | 370 ms | NFR-3: 2 s |
| Resident memory: 10,000 lines; 1,000,000 lines; 100 MiB file | 12; 71; 127 MiB | 23; 82; 139 MiB | NFR-4: base under 50 MiB |
| Full screen of text, 80×24; 200×60 | 0.34; 1.3 ms | 0.36; 1.2 ms | |
| Highlight queries over a screen of Rust, 24; 60 lines | 106; 258 µs | 132; 291 µs | |
| Drawing a screen of highlighted text, 80×24; 200×60 | 137; 588 µs | 161; 745 µs | |
| Typing in a highlighted 1,000,000-line file (`x` and `<BS>`) | 1.64 ms | 1.9 ms | NFR-1 |
| One `j` and `k` through the core, 1,000,000 lines | 0.37 ms | 0.07 ms | |
| Inserting a character in the rope, 10,000; 1,000,000 lines | 6.1; 4.8 µs | 6.2; 8.3 µs | |
| Journal record for a keystroke: encoding; appending; with `fsync` | 1.2 µs; 1.3 µs; 3.7 ms | 0.6 µs; 2.1 µs; 4.0 ms | |
| Snapshot of 10,000; 1,000,000 lines; replaying 10,000 records | 1.3 ms; 86 ms; 67 ms | 0.9 ms; 98 ms; 81 ms | |
| Picker: first results from 100,000 files | 9.5 ms | 7.5 ms | Under 50 ms |

The base memory grew from 12 to 23 MiB since M1, with the services, grammars, and help pages
of M2–M8; it stays under half of NFR-4's target. Long commands over every line of a
100,000-line buffer take seconds (`:g/fox/s/quick/slow/` 3.6 s, a macro running `:s` on each
line 10 s). They grow linearly (G19), `<C-c>` stops them (design §4.8), and NFR-1 excludes
them.

### M9.1 Persistent undo (M)

*Design:* §5.4 (persistent undo), §18, Q5.

- Undo files under `$XDG_STATE_HOME/guru/undo/<BLAKE3 hash of location>`: magic number, format
  version, then JSON (Q5). Saved on write with the BLAKE3 hash of the written content; restored
  on read when the hash matches, otherwise discarded with a message (`:help undo-persistence`).
- `undofile` on by default except for skip-list paths; `:setlocal noundofile`.

*Verification:* round trips; hash and version mismatches; skip-list paths.

### M9.2 Remaining persistent state (M)

*Design:* §18.

- Registers (never `+` or `*`, and never text taken from skip-list buffers, G26;
  `persist.registers = false` disables them), global and file marks, last positions (`"` and
  `0`–`9`), jump lists, and change lists, with bounded sizes and the skip list respected; the
  cursor returns to the last position when a file is opened.

*Verification:* merges between instances; size limits; file mode 0600.

### M9.3 Documentation (M)

- Help for every command, option, key binding, guru feature, and configuration key; the
  configuration reference checked against the validation code; `:Pick help`; README.

*Verification:* the help coverage test extended to guru commands and configuration keys.

### M9.4 Performance against the NFRs (M)

*Design:* §3.2, §22.

- Run the benchmarks and the latency harness against NFR-1 to NFR-4, profile, and fix. Targets
  that prove wrong are revised in the design with the maintainer's agreement.

### M9.5 Hardening (M)

*Design:* §21, §23 (fuzzing).

- Fuzz targets for the ex parser, pattern validator, key-notation parser, file decoders,
  porcelain parser, and error formats, with the optional CI job of [§3.5](#35-ci-evolution).
- A review of every threat in design §21 and every resolution in G19–G29: each has a test or a
  documented mitigation.
- Confirm that release builds contain no contract checks (D34), and that the boundaries of
  design §5.3 turn violated preconditions into errors.

### M9.6 Packaging and the 1.0 release (M)

*Design:* NFR-8, D34.

- A release workflow building binaries for Linux (x86-64, aarch64) and macOS (aarch64,
  x86-64); the existing `publish.yml` for crates.io, where a plain `cargo install guru` is safe
  because contracts are compiled out of every release build (D34); `:version` details; version
  1.0.0.

### M9 exit criteria

- All NFR targets met or revised; 1.0 released (design §25).

**Status:** all NFR targets are met and the 1.0 implementation is complete. Tagging the final
`1.0.0` release awaits completion of the beta self-hosting checkpoint (§11) and manual preset
verification (M8.5).

---

## 15. Requirements Traceability

| Requirement | Phases |
|-------------|--------|
| FR-ED-1 Modes | M0.8, M1.4, M1.7, M1.8, M2.7 |
| FR-ED-2 Operator and motion grammar | M1.4, M1.6 |
| FR-ED-3 Registers | M1.5, M2.4 (`/`), M2.7 (`:`) |
| FR-ED-4 Dot repeat, macros, `:normal` | M1.9, M2.5 |
| FR-ED-5 Undo tree and persistence | M1.2, M1.6, M2.6, M9.1 |
| FR-ED-6 Marks, jump list, change list | M1.10, M9.2 |
| FR-ED-7 Key mappings | M2.8 |
| FR-EX-1 Ex command line | M0.8, M2.1, M2.7 |
| FR-EX-2 Search | M2.4 |
| FR-EX-3 `:s`, `:g`, `:sort`, `:normal`, filters | M2.5, M2.10 |
| FR-EX-4 Options | M0.4, M2.3 |
| FR-FI-1 Encodings and file format preservation | M0.6, M1.11 |
| FR-FI-2 Atomic saves and external changes | M1.11 |
| FR-FI-3 Crash recovery | M1.12, M6.5 |
| FR-FI-4 Binary files | M1.11 |
| FR-LA-1 Splits, tab pages, buffers | M2.9 |
| FR-LA-2 Status line, tab line, messages | M0.7, M2.9, M3.5 |
| FR-LA-3 Diff mode | M6.1, M6.2 |
| FR-NV-1 File tree | M3.7, M6.3 |
| FR-NV-2 Fuzzy finder | M3.8, M4.3, M5.5 |
| FR-NV-3 Quickfix and location lists | M4.1–M4.3, M5.4, M5.5 |
| FR-LG-1 Language detection and highlighting | M3.1–M3.3 |
| FR-LG-2 LSP features | M5.2–M5.7 |
| FR-GT-1 Git status | M6.3 |
| FR-GT-2 Signs, hunks, blame, index diff | M6.4 |
| FR-EN-1 SSH hosts | M7.1–M7.3, M7.5 |
| FR-EN-2 Devcontainers | M7.4, M7.5 |
| FR-AI-1 Agent pane and presets | M8.1, M8.2 |
| FR-AI-2 Agent reads, writes, review, commands | M8.3, M8.4 |
| FR-PS-1 Persistent state | M2.11, M3.8, M5.1, M9.1, M9.2 |

| Non-functional requirement | Measured or enforced in |
|----------------------------|-------------------------|
| NFR-1 Latency | M1.13 (baseline), M3.3, M9.4 |
| NFR-2 Startup | M0.8, M1.13, M9.4 |
| NFR-3 Large files | M0.6, M1.13, M9.4 |
| NFR-4 Memory | M1.13, M2.4 (search-cache limit), M9.4 |
| NFR-5 Reliability | M0.2, M1.11, M1.12 |
| NFR-6 Round trip | M1.11 |
| NFR-7 Security | M0.3 and M0.7 (sanitizing), M1.11 (safe saves), M1.12 (file modes, ownership locks), M2.10 (quoting), M3.5 (title), M3.8 (live grep), M5.1 (trust, configuration limits), M5.7 (edit confinement), M6.3 (no Git in untrusted projects), M7.1 (name validation), M7.2 (host keys), M7.3 (askpass), M7.4 (container links), M8.3–M8.4 (permissions, confinement), M9.5 (review) |
| NFR-8 Portability | M0.1 (macOS CI), M9.6 (release targets) |
| NFR-9 Terminals | M3.4, M3.6 |
| NFR-10 Privacy | M0.2 (log contents, file modes), M1.5 and M2.11 (skip-list registers and history), M9.5 (review) |
| NFR-11 Maintainability | Every phase ([§3.1](#31-definition-of-done)) |

---

## 16. Risk Spikes

Spikes are time-boxed explorations on throwaway branches. Each reports its findings in the
pull request of the phase it feeds, or in the design document when they change a decision.

| Spike | Before | Question | Design risk |
|-------|--------|----------|-------------|
| S1 | M0.7 | Can `crossterm` with `event-stream` be pinned to ratatui's version, so that only one copy is in the dependency tree? | — |
| S2 | M1.3 | Can `vim -Nu NONE -i NONE -n -es` replay every key sequence the harness needs (Insert-mode keys, blockwise Visual mode, registers, counts) and report text, cursor, and registers reliably? | Vim compatibility |
| S3 | M0.3 | What do grapheme and display-width computations over rope chunks cost per visible line, against NFR-1? | — |
| S4 | M3.0 (can run during M1–M2) | Which grammar crates work with tree-sitter 0.27? Can parsing read rope chunks directly? What do viewport highlight queries cost? | Grammar crates lag |
| S5 | M5.0 (can run during M3–M4) | Does `async-lsp` work over stdio from `Environment::spawn`, and can it limit the size of incoming messages? Do rust-analyzer, clangd, and gopls accept UTF-8 positions? | — |
| S6 | M7.0 | Do `openssh` native multiplexing with strict host keys, SFTP over the same session, POSIX rename, and `SSH_ASKPASS_REQUIRE=force` work together? | SSH interactive authentication |
| S7 | M8.0 | What task model and `Send` requirements does the ACP SDK client have? Can the SDK's agent role serve as a fake agent? | ACP is evolving |
| S8 | M6.1 | Does `imara-diff` produce the same hunks as Vim's internal diff on fixtures? | Vim compatibility |
| S9 | M2.4 | Which of the AGENTS §10.1 constructs does the fancy-regex version in `Cargo.lock` accept (for example `(?R)`), so that validation and its tests match it? | — |
| S10 | M2.4 | Can the search cache be kept current in place (a gap buffer) while giving fancy-regex the contiguous slices it needs, and can consecutive substitutions in one command avoid rescanning text, so that `:g/pat/s/a/b/` takes linear time also for patterns that can match line breaks (D41)? | Performance of searches over ropes |

---

## 17. Design Gaps and Proposed Resolutions

Each gap needs an answer before the phase listed. Accepted resolutions are recorded in the
design document (or in `AGENTS.md`, where noted).

| # | Gap | Proposed resolution | Decide by |
|---|-----|---------------------|-----------|
| G1 | Design §6.7 does not list `hidden`. Vim's default (off) makes `:e` and `:bn` fail with E37 on a modified buffer; LSP workspace edits already open hidden buffers (design §11.5). | On, as in Neovim, consistent with D27. | M0.4 |
| G2 | The `history` default is not specified, though history is persisted and bounded (design §7.3, §18). | 10000, as in Neovim. | M0.4 |
| G3 | `EnvPath` is "an absolute POSIX path" and remote paths must be UTF-8 (design §26), but local Linux paths can be any bytes. | Store local paths as bytes (`OsString`); validate remote paths as UTF-8. | M0.5 |
| G4 | The pure core needs time for undo timestamps, `:earlier 10m`, time-sliced typeahead, and state merging. | An injected `Clock` trait (AGENTS §8.2); tests use a manual clock. Record in `AGENTS.md`. | M0.8 |
| G5 | Reading `+` and `*` (`"+p`, `<C-r>+`) is I/O that can block, and the core is synchronous. A command that waited halfway for the text could see buffers change under it (keys, mouse, reloads, LSP and agent edits). | A command that reads the clipboard starts only once the text has arrived. Meanwhile every input event except `<C-c>` waits behind the paused typeahead, and service messages that change buffers are deferred. After a 100 ms timeout the last text written is used, with a message. One command reads the clipboard at most once. | M1.5 |
| G6 | Design §15 uses `:Job stop`, but `:Job` is not in design §7.2's command list. | Resolved 2026-12-22: `:Job list`, `:Job stop`, and `:Job view` (design §7.2, §15). | M4.3 |
| G7 | Error formats are single regex patterns (D30), but Python tracebacks span several lines. | Resolved 2026-12-22: optional continuation patterns that attach following lines to the current entry (design §15). | M4.2 |
| G8 | The check whether the owner of recovery data is alive is not specified, and a process-ID check gives wrong answers when IDs are reused, which happens often in containers. | The owner holds an advisory lock (`flock`) on a lock file in the recovery directory, which the kernel releases when the process dies, even by SIGKILL. The process ID and host name are kept as information. | M1.12 |
| G9 | Release builds must never panic on a contract violation, but Cargo cannot enable `contracts/override_log` for release builds only: a crate feature is switched on by `--all-features`, and a dependency under `[target.'cfg(not(debug_assertions))'.dependencies]` is ignored in release builds (verified). A plain `cargo install guru` would therefore panic on a violation (verified: exit status 101). | Resolved 2026-12-16 (design D34): `Cargo.toml` declares `contracts` with `override_debug`, so contracts panic in debug and test builds and are compiled out of every release build, however it is built (verified, including a plain `cargo install` and builds that also enable `override_log`). `override_log` and the `log` dependency are dropped; boundaries that could crash or corrupt data check in their bodies (design §5.3). | — |
| G10 | The devcontainer had no container engine, SSH server, language servers, Node.js, devcontainer CLI, or terminal multiplexer, which M5, M7, and M8 testing needs. | Resolved 2026-12-16: the devcontainer image ([`.devcontainer/Containerfile`](../.devcontainer/Containerfile)) adds Podman (nested, in a privileged devcontainer), OpenSSH server, rust-analyzer, clangd, gopls, Node.js with the devcontainer CLI, and Zellij. | — |
| G11 | Crates needed by this plan but not in design §24.2: a pseudo-terminal test crate (A9), a benchmark crate (design §22), a shell-quoting crate (M2.10), `zeroize` (M7.3), and a `notify` debouncer if one is used instead of debouncing in the service. | Approve them in batches B1–B3 and B7, then add them to design §24.2. | M0.2, M1.1, M2.10, M7.3 |
| G12 | `format_on_save` appears in design Appendix B but not in design §11, and the buffer can change while the server formats it. | Format before writing, with a timeout. Apply the edits only if the buffer's revision has not changed since the request; otherwise, and on failure or timeout, save unformatted and show a message. | M5.7 |
| G13 | Design §9.2 does not say on which thread highlight queries run, and complex queries or injections could stall a frame. | While building the view, over visible ranges, cached per window and revision, with a match limit and a time budget; when either runs out, use the previous spans or plain text and let the syntax worker finish. Move the work to the worker if NFR-1 is missed. | M3.3 |
| G14 | Design §5.6 does not `fsync` the directory after the rename, so a crash can lose the rename. | `fsync` the directory after the rename (local environments). | M1.11 |
| G15 | Design §5.2 does not say how bidirectional control characters (U+202A–U+202E, U+2066–U+2069) are displayed. Terminals that apply them can reorder text misleadingly. | Show them in hex like other non-printable characters; record as a deviation if Vim differs. | M0.3 |
| G16 | The agent transcript's `gr` (design Appendix A) is a prefix of the global LSP mappings `grn`, `gra`, `grr`, `gri`, and `grt`, so `gr` would wait for `timeoutlen`. | Make the LSP mappings buffer-local, added when a server attaches. | M5.5 |
| G17 | Design §19 lists the sources of the log level but not their precedence. | `--log-level`, then `GURU_LOG`, then `[log] level`, then `warn`. | M0.2 |
| G18 | The format of `runtime/doc/` pages is not specified. | A Markdown subset with explicit tags, sharing the renderer used for hover and the agent pane. | M2.2 |
| G19 | Design §7.4's per-buffer search cache has no total limit, so a few searched 100 MiB buffers break NFR-4. If each `:s` copied or rebuilt text, `:g/pat/s/a/b/` would take quadratic time, and a pattern that can match a line break needs text after its range. | Resolved 2026-12-16 (design D41): a match that starts in a substitution's range may extend at most `search.lookahead` bytes past it (default 64 MiB, configurable), which emulates Vim for nearly every buffer; longer matches are not found (documented deviation). The search cache is kept current in place (a gap buffer) and capped by `search.cache_limit` (default 256 MiB, least recently used dropped first); the substitutions of one command do not rescan text, so `:g/pat/s/a/b/` takes linear time (S10). | — |
| G20 | Design §16 and §11.5 do not confine the paths that agents (`fs/read_text_file`, `fs/write_text_file`) and language servers (`workspace/applyEdit`) send. A prompt-injected agent or a hostile server could read SSH keys or write shell startup files, also through symbolic links inside the project, and permission for one edit could let an agent rewrite `.git/hooks/` or `.guru/config.toml` and gain code execution. | Resolve each path, following links, and compare it with the project root. Agents: reads and writes outside the root need confirmation each time; writes to `.git/`, `.guru/`, and `.devcontainer/` are never covered by turn or session permissions. Language servers: an edit outside the root or in those directories rejects the whole workspace edit. | M5.7, M8.0 |
| G21 | A trusted project's `.guru/config.toml` can set any key, including ones that weaken protections (the skip list, agent permissions, the container engine and `devcontainer` path, `shell`, a log level that records file contents), and the trust prompt does not say what the file would run. | Project configuration may not set those keys (reported and ignored); the trust prompt lists every command the file configures. | M5.1 |
| G22 | The container host-path shortcut (design §10.4) follows symbolic links on the host, so a link inside a bind mount (`link -> ~/.ssh/authorized_keys`) reads or writes host files outside the mount, with a race between checking and opening. | Open each component relative to the mount root with `O_NOFOLLOW` (`openat` through `rustix`); paths that contain links go through the container. | M7.0 |
| G23 | The askpass socket (Q1) accepts any process of the same user, which could show a fake prompt and receive the password, and `$XDG_RUNTIME_DIR` does not exist on macOS. | A token per SSH connection, passed only to that `ssh`; a check of the peer's user ID; prompts only during that connection's handshake, naming the host; secrets cleared after use (`zeroize`, B7). The socket directory has mode 0700, with checked owner and type, is `$XDG_STATE_HOME/guru/run/` on macOS, and falls back to a short path when the socket-path limit is exceeded. | M7.0 |
| G24 | SSH user and host names and container names come from user input and configuration and become `ssh` and `podman` arguments; a name starting with `-` (`ssh://-oProxyCommand=...`) would be read as an option. | Reject names that start with `-` or contain whitespace or control characters when parsing locations. | M7.0 |
| G25 | The `title` option sets the terminal title with OSC 2, outside ratatui's cells, so the control-character rules of design §5.2 do not cover it. | Title text goes through the sanitizer (no C0, DEL, or C1 controls) and is length-limited. | M3.5 |
| G26 | The skip list (D38) does not cover registers and history filled from skip-list buffers, backups of in-place saves (kept in the state directory), or paths reached through symbolic links or a `$TMPDIR` with a trailing slash. | Text yanked or deleted in a skip-list buffer, and commands and searches entered there, are never persisted. Backups for skip-list paths go to the runtime directory; without one (macOS), guru asks before writing in place without a backup. Matching normalizes `$TMPDIR` and also checks the canonical path. | M1.12 |
| G27 | Design §5.6 does not say what happens when the buffer contains a character that the file's encoding cannot represent; `encoding_rs`'s default encoder silently writes a replacement (an HTML numeric character reference). | Fail the write before the target is touched, with Vim's E513 and the line number, and suggest `:w ++enc=utf-8`. | M1.11 |
| G28 | Apart from agent terminals, the design sets no size limits on output from other programs and connections: JSON-RPC messages from language servers and agents, their stderr logs, `:grep`, `:make`, and filter output, `:Container up` logs, and index blobs from `git show`. | A configurable byte limit on each; a size check (`git cat-file -s`) before reading an index blob. | M2.10 |
| G29 | LSP workspace edits can create, rename, and delete files (resource operations), and design §11.5 does not say whether guru supports them. | Do not advertise them in 1.0; reject any that arrive with `applied: false` and a message. | M5.7 |

---

## 18. Revision History

| Date | Changes |
|------|---------|
| 2026-12-16 | Initial plan. |
| 2026-12-16 | Podman as the container engine and Zellij as the terminal multiplexer; the devcontainer gained the tools for integration tests (G10 resolved). |
| 2026-12-16 | Revised after the plan review. Added A10 (contract cost, verified against `contracts` 0.6.11), A11 (no second read when decoding falls back), A12 (no automatic `git` in untrusted projects, verified with git 2.53), and A13 (live grep without a shell). Added G19–G29 (search-cache limits, path confinement, project configuration limits, container links, askpass hardening, name validation, terminal title, skip-list gaps, unencodable characters, stream limits, LSP resource operations) and revised G5, G8, G9, G11, G12, and G13. Strengthened panic-hook ordering, save-failure handling, journal-failure reporting, recovery ownership, state-file locking, the test-fake convention, release-resilient contract boundaries (§3.1), and the layering test. Fixed the prerequisites of M0.9 and M1.11. |
| 2026-12-16 | Decided G9 (design D34: `contracts` is declared with `override_debug`, so no release build panics on a contract violation; `override_log` and the `log` dependency, with its approval batch, dropped) and G19 (design D41: a 64 MiB look-ahead for matches that span lines, a search cache kept current in place, and linear `:g` with `:s`; spike S10 added). A10 reduced to costly `old()` expressions and recorded in AGENTS §7.3. |
| 2026-12-16 | M0 implemented. Recorded the M0 decisions as taken, dropped `etcetera` from B1, simplified the release-mode smoke test (no `test-util`), and added implementation notes to M0. |
| 2026-12-16 | Fixed the M0 code review findings and recorded the resulting behavior in the M0 notes. Approved `rustix` for read-only detection (§3.3). |
| 2026-12-22 | M3 implemented. Approved B4 (§3.3) and recorded the M3 decisions as taken (§3.4); added implementation notes and measurements to M3. |
| 2026-12-22 | M4 implemented. Recorded the M4 decisions as taken (§3.4): D30, G7, and G6 with `:Job view` (G6 and G7 resolved in §17); added implementation notes to M4, and closed the M3 note on `:Pick quickfix` and `<C-q>`. |
| 2026-12-22 | M4: location lists, `:cdo`, and `:grep`/`:make` inside `:g`, `:normal`, and `:cdo` changed to match Vim; updated the M4 notes. |
| 2026-12-22 | M4: shell commands inside `:g` and `:normal`, the "Press ENTER" prompt, and "shell returned N" changed to match Vim; updated the M2 note on shell commands. |
| 2026-12-23 | M4: fixed the code review findings (`code_reviews/m4-quickfix-and-jobs.md`) and recorded the changes and two agreed Vim deviations in the M4 notes. |
| 2026-12-23 | M5 implemented. Approved B5 with `lsp-types` alone and recorded D19 (own transport), A8, G12, G16, G20, G21, G29, and Q10 as decided (§3.3, §3.4); added implementation notes and the spike's results to M5, and the `lsp-servers` CI job (§3.5). |
| 2026-12-23 | M6 implemented. Approved B6 (§3.3) and recorded D18 and D22 as decided (§3.4); added implementation notes and the spike's (S8) results to M6. |
| 2026-12-24 | M6: fixed the code review findings (`code_reviews/m6-git-and-diff-mode.md`) and recorded the changes, and the two findings where guru already matches Vim, in the M6 notes. |
| 2026-12-24 | M1.11: fixed two races in `LocalEnv`'s safe write, found through a flaky conformance test: a chunk still being written when an in-place write failed or was cancelled could land after the original was restored, and a write cancelled while its temporary file was being made left the file. |
| 2026-12-24 | M7 implemented. Approved B7 (§3.3) and recorded Q1, Q3, G22 (with `rustix`), G23, and G24 as decided (§3.4); added implementation notes to M7. |
| 2026-12-24 | M7: fixed the code review findings (`code_reviews/m7-remote-environments.md`) and recorded the changes, with the two decided with the user (mount verification, trust for `:Container up`), in the M7 notes. |
| 2026-12-24 | M8 implemented. Approved B8 (§3.3) and recorded D14's transport, D24, Q2, Q12, and the Antigravity terms as decided (§3.4); added implementation notes, the spike's (S7) results, and the preset verification checklist to M8. |
| 2026-12-25 | M8: fixed the code review findings (`code_reviews/m8-ai-agent-pane.md`) and recorded the changes in the M8 notes, with `:Agent restart` of a running agent, which the service refused. |
| 2026-12-25 | M9 implemented. Recorded Q5 and Q6 as decided (§3.4) and the fuzzing and release jobs (§3.5); added implementation notes and the NFR measurements to M9. The security review is `designs/security_review_2026-12-25.md`. |
| 2026-12-25 | Renamed the project from `vied` to `guru` throughout, before the 1.0 release (see the design's revision history). |
