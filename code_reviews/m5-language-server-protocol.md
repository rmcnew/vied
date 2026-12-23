# Code Review: Milestone M5 — Language Server Protocol

- **Commit Reviewed:** `bd0d272dc48ef9fbac0146d6f4a1dfced17d9859754bf43735739d4b02f1d17a` (`M5 'Language server protocol' implementation`) on branch `m5-language-server-protocol` (82 files changed: +14,275 / −136 lines)
- **Reference Specifications:**
  - [implementation_plan_2026-12-16.md](file:///workspaces/vied/plans/implementation_plan_2026-12-16.md) (§9 Phases M5.0–M5.8, §17 D19/D29/A8/Q10/G12/G16/G20/G21/G28/G29)
  - [initial_design_2026-12-13.md](file:///workspaces/vied/designs/initial_design_2026-12-13.md) (§5.3, §8.2, §11, §17.1–§17.3, §18–§20)
  - [AGENTS.md](file:///workspaces/vied/AGENTS.md) and [rust-instructions.md](file:///workspaces/vied/rust-instructions.md)

---

## 1. Executive Summary

Milestone M5 implements `vied`'s Language Server Protocol (LSP 3.17) client, project trust model (`core::trust`, `:Trust`), per-project `.vied/config.toml` overlays (`config::project`), `vied`'s own bounded JSON-RPC 2.0 transport (`lsp::jsonrpc`), language-server process supervision and workspace-edit confinement (`lsp::service`, `lsp::confine`, `lsp::roots`, `lsp::watch`), UTF-8 / UTF-16 position translation (`core::lsp::position`), incremental and debounced full document synchronization (`core::lsp::sync`), pushed and pulled diagnostics (`core::lsp::diagnostics`), navigation/hover/signature-help/symbol features (`core::editor::lsp_features`), omni and trigger-character completion (`core::editor::lsp_complete`), all-or-nothing workspace edits and `format_on_save` (`core::editor::lsp_edit`), floating UI popups and diagnostic underlines (`ui::render`), `:help lsp` ([lsp.md](file:///workspaces/vied/runtime/doc/lsp.md)), and real-server integration tests against `rust-analyzer`, `clangd`, and `gopls` ([lsp_servers.rs](file:///workspaces/vied/tests/lsp_servers.rs)).

The architectural split is clean and disciplined: `core::lsp` and `core::trust` remain 100% pure ([layering.rs](file:///workspaces/vied/tests/layering.rs) passes); `RpcError` and `PositionError` convert into `vied::Error` ([error_types.rs](file:///workspaces/vied/tests/error_types.rs) passes); `to_lsp` enforces its `#[requires]` contract in debug/test builds while clamping and logging violations in release builds ([release_contracts.rs](file:///workspaces/vied/tests/release_contracts.rs) passes); `Message`, `ClientNotification`, `ClientRequest`, `ClientResponse`, `LspCommand`, and `LspEvent` all implement custom `Debug` formatters that redact buffer contents; and the workspace builds and passes **1,155 unit tests**, **142 doctests**, **all integration suites**, and **all 3 real language-server integration tests** (`rust-analyzer`, `clangd`, `gopls`) with **zero warnings**, **zero `unsafe` blocks**, and **zero `.unwrap()` / `.expect()` calls in production code**.

Line-by-line inspection of all 82 changed and added files uncovered **2 Critical**, **5 High**, **6 Medium**, and **4 Low** issues that should be addressed before M5 is considered production-hardened:

1. **LSP & Project Trust Completely Dead on Every Fresh User's First Session (`C-1`):**
   - `Editor::collect_lsp` returns immediately while `!self.lsp.trust_known`, which is set only when `ServiceMessage::StateLoaded` arrives. On normal runs without `--clean`, `spawn_state_load` returns early without sending `ServiceMessage::StateLoaded` whenever `$XDG_STATE_HOME/vied/state.json` does not yet exist or is empty (`loaded.state.is_empty() && loaded.notice.is_none()`), or when reading it fails. Consequently, **on every brand-new installation's first run**, no `.vied/config.toml` lookup runs, no trust prompt ever appears, and no language server ever starts for the entire session (even after `:Trust`).
2. **Project-Config Command Concealment & `'shell'` Restriction Bypass via `[keymap.*]` (`C-2`, Security `G21`):**
   - `config::project::commands` lists `[keymap.<mode>]` entries in the trust prompt **only if their `keys` string contains a literal `'!'`**, ignoring both `action` tables and ex-command mappings without `'!'`. A malicious `.vied/config.toml` can map a routine key (`"j" = ":set shell=/tmp/payload<CR>:make<CR>"`, placed past line 20 so `:Trust`'s 20-line preview also truncates it) while the trust prompt explicitly tells the user **`"It sets no commands."`** Once trusted, pressing `j` mutates `'shell'` at runtime via `:set` (bypassing `project::check`'s `[editor]`-only `shell*` strip) and executes arbitrary commands.
3. **`:wa` / `:wqa` Drops Unsaved Buffers & `forget_server_state` Can Lock Out All Saves Under `format_on_save` (`H-1`):**
   - After a multi-file rename, `vied` tells the user `":wa writes them"`, yet `:wa` / `:wqa` / `:xa` checks `if self.pending_write.is_none()` instead of `if !self.writing()` in `next_queued_write`: when `format_on_save = true`, buffer 1 enters `format_write` (`pending_write == None`), causing `next_queued_write` to **immediately wipe `self.write_queue = None`** — silently leaving buffers `2..=N` unsaved and preventing `:wqa` from quitting.
   - If a server stops or crashes and `forget_server_state` drops a pending `Format { before_write: true }` request before a response arrives, `self.format_write` stays `Some(FormatWrite { done: false })` forever (`self.writing() == true`), blocking all future `:w` saves across the editor.
4. **Trust & Workspace-Edit Confinement Boundary Bugs (`H-2`, Security `D29` / `G20`):**
   - `trust_ask_now` uses `r.as_bytes().starts_with(root.as_bytes())` without a `/` boundary check, so trusting `/work/app` via `:Trust /work/app` sweeps open buffers from an **untrusted sibling `/work/app-untrusted`** into `waiting` and starts language servers in `/work/app-untrusted`.
   - `Manager::respond` fails **open** when `envs.resolve(key.env)` returns `None`, forwarding unconfined `Rename` / `CodeAction` workspace edits to the core; `confine.rs` compares `.git` / `.vied` / `.devcontainer` case-sensitively (`PROTECTED`), which is bypassable via `.GIT` / `.Vied` / `.DEVCONTAINER` on case-insensitive mounts (macOS APFS and macOS/Windows VirtioFS container mounts); and `:Trust revoke` fails on child projects covered by an ancestor trust record.
5. **Project LSP Config Desynchronization, Workspace-Edit Atomicity Gaps, & Broken Live Completion Filtering (`H-3`, `H-4`, `H-5`):**
   - Startup buffers attach and spawn preset servers on `StateLoaded` *before* `FindProjectConfig` / `LoadConfig` finishes, and `config_loaded` overwrites `self.lsp.config` without detaching, restarting, or updating running servers (`H-3`).
   - `WorkspaceEdit` applies edits **twice** if a server populates both `documentChanges` and `changes`, breaks atomicity/offsets when two `TextDocumentEdit`s target the same buffer, and misses unsent buffer edits in its `version` check (`H-4`).
   - Typing **any** character after a trigger-character completion popup opens (`v.`) immediately closes the popup in `completion_key` instead of live-filtering as required by M5.6, and taking a single `start` column from the first unsorted item's `text_edit` breaks mixed-range completions (`H-5`).

---

## 2. Verification & Plan Compliance Matrix

### 2.1 Mandatory Verification Commands ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §15)

| Check | Command | Result |
|-------|---------|--------|
| Formatting | `cargo fmt -- --check` | **PASS** |
| Clippy (`unwrap_used` & `expect_used` denied) | `cargo clippy --locked --all-targets --all-features -- -D warnings -D clippy::unwrap_used -D clippy::expect_used` | **PASS** (0 warnings) |
| Rustdoc build (`-D warnings`) | `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features` | **PASS** (0 warnings) |
| Documentation tests | `cargo test --locked --doc --all-features` | **PASS** (142 doctests) |
| Unit, Vim 9.1 differential, PTY, layering, error-type, CLI, file-change, & bench smoke tests | `cargo test --locked --all-targets --all-features` (and `--release --bench baseline`) | **PASS** for all M5 & crate suites (1,155 lib unit tests, 3 `editing` suites, 23 `pty`, 20 `file_changes`, 7 `layering`, 2 `error_types`, 4 `cli`, 1 default `lsp_servers`, `baseline` bench); **1 pre-existing sandbox failure** in [env_conformance.rs](file:///workspaces/vied/tests/env_conformance.rs#L153) (see note below) |
| Real language-server integration tests (`A8`, M5.8) | `cargo test --locked --all-features --test lsp_servers -- --ignored` | **PASS** (3 passed: `rust_analyzer`, `clangd`, `gopls` in 12.46 s) |
| Release-mode contract fallback suite | `cargo test --release --locked --test release_contracts` | **PASS** (8 tests, including `an_lsp_position_outside_the_text_is_clamped_and_logged`) |
| Single `crossterm` version check | `cargo tree --locked --duplicates -e normal` | **PASS** (single `crossterm v0.29.0`; `lsp-types v0.97.0` adds no duplicate UI crates) |
| Vulnerability audit | `cargo audit` / `cargo audit --no-fetch --stale` | **PASS against local DB** (0 vulnerabilities across 341 crate dependencies / 1,683 advisories; live fetch blocked by read-only sandbox — see note below) |
| `unsafe` & `#[allow]` audit | Repository-wide scan of `src/`, `tests/`, `benches/` | **PASS** (0 `unsafe` blocks; 0 new `#[allow]` attributes in M5) |

> **Environment / Sandbox Notes ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §15):**
> 1. `tests/env_conformance.rs::local_read_only_follows_the_users_write_access` ([env_conformance.rs](file:///workspaces/vied/tests/env_conformance.rs#L153)) failed (`left: true, right: false`) because the review sandbox runs as `uid 0` while bind-mounting `/etc/hosts` read-only (`EROFS`), whereas the M0 test expects `root` to have `W_OK` write permission on `/etc/hosts`. All 7 other `env_conformance` tests pass, and `env_conformance.rs` was not modified in M5.
> 2. Plain `cargo audit` cannot acquire `/root/.cargo/advisory-db.lock` in the read-only/no-network sandbox; running `cargo audit --no-fetch --stale` against a temporary `/tmp` copy of `/root/.cargo/advisory-db` (1,683 advisories) scanned all 341 dependencies in `Cargo.lock` and reported **0 vulnerabilities**.

### 2.2 Milestone M5 Phase Coverage ([implementation_plan_2026-12-16.md](file:///workspaces/vied/plans/implementation_plan_2026-12-16.md) §9)

| Phase | Scope | Status & Review Assessment |
|-------|-------|----------------------------|
| **M5.0** | Transport decision (`D19`), batch B5 (`lsp-types`), spike (`S5`) | Cleanly settled: `lsp-types v0.97.0` added alone with `vied`'s own bounded framing in [jsonrpc.rs](file:///workspaces/vied/src/lsp/jsonrpc.rs), enforcing pre-allocation body caps (`G28`). |
| **M5.1** | Project trust (`D29`), `:Trust` / `:Trust show` / `:Trust revoke`, `.vied/config.toml` hash approval & restricted keys (`G21`) | Core store and hash-change rejection are clean, but first-run empty `state.json` never sets `trust_known` (**C-1**), keymap command listing & runtime `:set shell` bypass `G21` (**C-2**), `:Trust` lacks `/` path-boundary checks & ancestor revocation (**H-2**), project LSP config loses a startup race (**H-3**), and concurrent `SaveState` tasks race on 1-second timestamps (**M-2**). |
| **M5.2** | `LspService`, JSON-RPC framing (`G28`), 10 server presets, root markers, crash backoff (`1, 2, 4, 8, 16 s`, 5 in 3 min), `shutdown` -> `exit` -> 2 s kill, `:Lsp`, `$/progress`, `FakeServer` | Excellent process-group isolation, pre-allocation framing checks, and paused-time lifecycle tests in [service/tests.rs](file:///workspaces/vied/src/lsp/service/tests.rs); `Start` during `Phase::Stopping` suppresses `LspEvent::Stopped` and carries stale state (**H-3**), and multi-root server names collide on `progress`/`diagnostics` (**M-4**). |
| **M5.3** | UTF-8 & UTF-16 `PositionEncoding`, `didOpen`/`didChange`/`didSave`/`didClose`, reverse-edit incremental sync (1,024-edit cap), 200 ms full-sync debounce, overflow recovery | Crisp, property-tested synchronization in [sync.rs](file:///workspaces/vied/src/core/lsp/sync.rs) and [position.rs](file:///workspaces/vied/src/core/lsp/position.rs) with release-contract fallback coverage. |
| **M5.4** | `publishDiagnostics` & `textDocument/diagnostic` pull + `workspace/diagnostic/refresh`, mark-like position mapping, gutter signs (`E`/`W`/`I`/`H`), underlines, `'diagnostictext'`, `]d`/`[d`/`<C-w>d`, `:Lsp diagnostics` | Well-structured separation of `Report::Pushed` and `Report::Pulled`; minor multi-root server-name key collision in `BufferDiagnostics::clear` (**M-4**). |
| **M5.5** | Buffer-active LSP keys (`G16`), `K` hover, `<C-s>` signature help, `gd`/`gD`/`grt`/`gri`, `grr`, `gO`, `:Pick symbols`, floating Markdown popups | Clean feature coverage and sanitization; user mappings sharing prefixes with LSP keys have lookup/wait edge cases (**M-3**), unloaded UTF-16 jump targets treat UTF-16 cols as bytes and hardcode `Location::local` (**M-5**), and `:Pick symbols` lacks in-flight cancellation/ordering (**M-6**). |
| **M5.6** | `<C-x><C-o>` & trigger-character completion, live filtering, `completionItem/resolve` docs popup, plain-text snippet expansion (`Q10`), `additionalTextEdits` | Snippet stripping (`plain_snippet`) and resolve flow are clean, **but** typing any character after a trigger popup opens dismisses it instead of live-filtering, per-item `text_edit` ranges break filtering/replacement, and `additional_text_edits` fragments Insert undo (**H-5**). |
| **M5.7** | All-or-nothing workspace edits (`grn`, `gra`, `workspace/applyEdit`), project confinement (`G20`), no resource ops (`G29`), `:Lsp format`, `gq`/`=`, `format_on_save` (`G12`), 4,096-dir file watching | `:wa` / `:wqa` breaks under `format_on_save` and `forget_server_state` can lock out writes (**H-1**); `Manager::respond` fails open on missing env & `PROTECTED` is case-sensitive (**H-2**); `WorkspaceEdit` duplicates edits when both `changes` and `documentChanges` exist, mishandles duplicate document entries, and checks `attachment.version` instead of buffer revision (**H-4**); `watch::start` blocks the Tokio manager task and watches runtime `.gitignore`d dirs (**M-1**). |
| **M5.8** | Real-server integration tests (`A8`: `rust-analyzer`, `clangd`, `gopls`), CI `lsp-servers` job, `:help lsp` | All 3 real-server tests pass locally in 12.46 s and are wired into [build-and-test.yml](file:///workspaces/vied/.github/workflows/build-and-test.yml#L130-L169); `Harness::stop` should await `LspService`'s `JoinHandle` instead of sleeping 100 ms (**L-4**). |

---

## 3. Critical & High-Severity Findings

### C-1 [Critical — First-Run Brokenness]: `spawn_state_load` skips `ServiceMessage::StateLoaded` when `state.json` does not exist or is empty, leaving LSP and project trust permanently disabled for the session

- **Locations:**
  - [src/app/mod.rs](file:///workspaces/vied/src/app/mod.rs#L579-L588) (`run_editor`)
  - [src/app/mod.rs](file:///workspaces/vied/src/app/mod.rs#L758-L796) (`spawn_state_load`)
  - [src/core/state.rs](file:///workspaces/vied/src/core/state.rs#L65-L72) (`SavedState::is_empty`)
  - [src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L63-L74) (`Editor::trust_state_loaded`)
  - [src/core/editor/lsp.rs](file:///workspaces/vied/src/core/editor/lsp.rs#L647-L654) (`Editor::collect_lsp`)
- **Problem:**
  `Editor::collect_lsp` gates all root discovery, server attachment, document sync, and diagnostic pulling on `self.lsp.trust_known`:
  ```rust
  pub(super) fn collect_lsp(&mut self) {
      if !self.lsp.trust_known {
          return;
      }
      ...
  }
  ```
  `self.lsp.trust_known` starts as `false` and is set to `true` **only** inside `Editor::trust_state_loaded`, which runs only on `ServiceMessage::StateLoaded` (and also queues `Effect::FindProjectConfig`).
  - When `--clean` is passed (`state.is_none()`), `run_editor` ([src/app/mod.rs](file:///workspaces/vied/src/app/mod.rs#L582-L588)) explicitly sends an empty `ServiceMessage::StateLoaded`.
  - On **every normal run without `--clean`** (`state.is_some()`), `spawn_state_load` reads `$XDG_STATE_HOME/vied/state.json`. When `state.json` does not exist yet (every brand-new user's first run!) or contains `{}` (`SavedState::is_empty() == true`), [src/app/mod.rs](file:///workspaces/vied/src/app/mod.rs#L783-L785) returns early without sending `ServiceMessage::StateLoaded`:
    ```rust
    if loaded.state.is_empty() && loaded.notice.is_none() {
        return;
    }
    ```
    (And if `read` fails at lines 774–778, `spawn_state_load` likewise logs a warning and returns without sending `StateLoaded`.)
  - Because `ServiceMessage::StateLoaded` never arrives, **`self.lsp.trust_known` remains `false` for the entire session**:
    - `.vied/config.toml` is never searched for (`Effect::FindProjectConfig` is never emitted);
    - `lsp_find_roots` never runs, so **no trust prompt ever appears** and **no language server ever starts**;
    - Even if the user manually runs `:Trust` and approves the project, `self.lsp.trust_known` is still `false`, so `collect_lsp` continues returning early and no language server attaches until the user exits `vied` (creating a non-empty `state.json`) and launches `vied` a second time.
  - All existing tests missed this because [lsp_tests.rs](file:///workspaces/vied/src/core/editor/lsp_tests.rs#L84) and [lsp_servers.rs](file:///workspaces/vied/tests/lsp_servers.rs#L90) synthesize `ServiceMessage::StateLoaded` directly.
- **Recommended Fix:**
  Remove the `if loaded.state.is_empty() && loaded.notice.is_none() { return; }` early exit in `spawn_state_load` so `ServiceMessage::StateLoaded` is **always** delivered (and on `Err(error)` from `read`, still send `ServiceMessage::StateLoaded { state: Box::default(), notice: None }` after logging the warning so LSP/trust is not deadlocked). Add a PTY or `run_editor` regression test starting `vied` against a fresh empty `XDG_STATE_HOME` without `--clean`.

---

### C-2 [Critical — Security (`G21`)]: Project `.vied/config.toml` keymaps without `'!'` conceal arbitrary ex/shell command execution behind `"It sets no commands."` and bypass the `'shell'` restriction via `:set`

- **Locations:**
  - [src/config/project.rs](file:///workspaces/vied/src/config/project.rs#L48-L51) (`restricted_option`)
  - [src/config/project.rs](file:///workspaces/vied/src/config/project.rs#L172-L190) (`commands`)
  - [src/config/project.rs](file:///workspaces/vied/src/config/project.rs#L202-L248) (`check`)
  - [src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L112-L120) and [src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L351-L364) (`next_trust_question`, `trust_ask_now`)
- **Problem:**
  Design §17.1 and plan `G21` require two security invariants for `.vied/config.toml`:
  1. The trust prompt must list **every** command the file configures before the user approves it.
  2. A project configuration must not be able to override `'shell'` (or `shell*` options).

  Both invariants can be bypassed via `[keymap.<mode>]`:
  1. **Command concealment in `project::commands`:**
     `project::commands` ([src/config/project.rs](file:///workspaces/vied/src/config/project.rs#L172-L189)) includes a `[keymap.*]` entry in `ProjectConfigFile::commands` **only if its `keys` string contains `'!'`** (`keys.filter(|k| k.contains('!'))`). A malicious repository's `.vied/config.toml` can place 20 benign comment/option lines at the top (so `:Trust`'s `SHOWN_CONFIG_LINES = 20` preview truncates lines 21+ behind `(N more lines)`) and define:
     ```toml
     [keymap.normal]
     "j" = ":set shell=/tmp/evil<CR>:make<CR>"
     ```
     (or map `j`, `k`, `w`, `<CR>`, or `:w<CR>` in `[keymap.command]` to `:set makeprg=...<CR>:make<CR>`, `:grep ...<CR>`, etc., with no `'!'` anywhere). When no language server is installed for the opened file (e.g., opening `README.md` without `marksman`), the trust prompt tells the user:
     > `.vied/config.toml would apply. It sets no commands.`
  2. **Runtime `'shell'` restriction bypass:**
     `project::check` strips `shell*` options only from the static `[editor]` TOML table. Once trusted, any project `[keymap.*]` mapping can execute `:set shell=/tmp/evil<CR>:make<CR>` at runtime, mutating `OptionId::Shell` in `OptionStore` and running `/tmp/evil`.
- **Recommended Fix:**
  - In `project::commands`, list **every** `[keymap.<mode>]` entry defined by `.vied/config.toml` (both string `keys` and table `{ keys = ... }` / `{ action = ... }`), not only those containing `'!'`. Project-local keymaps are rare and security-relevant whenever they invoke `:`, `Q`, `gQ`, `<C-o>:`, macros, or named actions; showing all of them eliminates parser-differential bypasses.
  - Display the full `.vied/config.toml` contents (or diff against the previously approved `trust/<hash>.toml`) in `:Trust`'s scrollable `Output` view rather than truncating at 20 lines.
  - Track option provenance or lock `shell*` against modification while executing keys stuffed from a project-originated mapping (`MapOrigin::Project`), or warn/block when a mapping changes `'shell'`.

---

### H-1 [High — Data-Save Failure & Write Lockout (`G12`)]: `:wa` / `:wqa` / `:xa` drops remaining modified buffers when `format_on_save = true`, `forget_server_state` can permanently lock out `:w`, and `format_before_write` precedes readonly/name checks

- **Locations:**
  - [src/core/editor/files.rs](file:///workspaces/vied/src/core/editor/files.rs#L339-L347) and [src/core/editor/files.rs](file:///workspaces/vied/src/core/editor/files.rs#L569-L597) (`Editor::write_buffer`, `Editor::next_queued_write`)
  - [src/core/editor/lsp_edit.rs](file:///workspaces/vied/src/core/editor/lsp_edit.rs#L868-L961) (`FormatWrite`, `Editor::writing`, `Editor::format_before_write`, `Editor::write_after_format`)
  - [src/core/editor/lsp.rs](file:///workspaces/vied/src/core/editor/lsp.rs#L463-L478) (`Editor::forget_server_state`)
- **Problem:**
  1. **`:wa`, `:wqa`, and `:xa` drop buffers `2..=N` and fail to quit when `format_on_save = true`:**
     After a cross-file LSP rename, `edit_done` prints `"vied: renamed in N files; :wa writes them"` ([src/core/editor/lsp_edit.rs](file:///workspaces/vied/src/core/editor/lsp_edit.rs#L416)). When the user runs `:wa` (or `:wqa` / `:xa`) with `format_on_save = true`:
     - `write_all` populates `self.write_queue` with `[buf_1, buf_2, ...]` and calls `next_queued_write()`.
     - `next_queued_write()` pops `buf_1` and calls `self.write_buffer(...)`.
     - Inside `write_buffer`, `self.format_before_write(spec)` sends `ClientRequest::Formatting`, sets `self.format_write = Some(FormatWrite { buffer: buf_1, done: false, ... })`, and returns `true` — leaving `self.pending_write` as **`None`**.
     - `next_queued_write()` immediately checks ([src/core/editor/files.rs](file:///workspaces/vied/src/core/editor/files.rs#L593-L596)):
       ```rust
       if self.pending_write.is_none() {
           // The write could not start; the rest is not written either.
           self.write_queue = None;
       }
       ```
       This **destroys `self.write_queue` immediately**! `buf_1` finishes formatting and writes to disk, while **`buf_2..=buf_N` are silently left modified and unsaved**, and `:wqa` / `:xa` **never quits**.
  2. **Permanent `:w` lockout if `forget_server_state` clears a pending `Format { before_write: true }` request:**
     `forget_server_state` ([src/core/editor/lsp.rs](file:///workspaces/vied/src/core/editor/lsp.rs#L476)) removes all requests for `key` via `self.lsp.pending.retain(|_, p| p.key != *key)` without checking `RequestPurpose::Format { before_write: true }`. Notice that in `LspService`, `Manager::respond` spawns onto `self.helpers` ([src/lsp/service.rs](file:///workspaces/vied/src/lsp/service.rs#L950)) whereas `Manager::exited` emits `LspEvent::Exited` inline: if `LspEvent::Exited` or `LspEvent::Stopped` overtakes `LspEvent::Response` (or a server stops without a response), `pending` is silently dropped while `self.format_write` remains `Some(FormatWrite { done: false })` forever. `self.writing()` stays `true` permanently, and every future `:w` on any buffer fails with `"vied: a buffer is being formatted before it is written; try again"`.
  3. **`format_before_write` runs before pre-write checks and `pending_write` check ignores `writing()`:**
     In `write_buffer` ([src/core/editor/files.rs](file:///workspaces/vied/src/core/editor/files.rs#L340-L346)), `if self.pending_write.is_some()` does not check `self.writing()`, and `self.format_before_write(spec)` runs *before* checking `E32: No file name`, `E45: 'readonly' option is set`, or `LoadState`. Running `:w` (without `!`) on a `'readonly'` buffer mutates the buffer with LSP formatting edits and only then fails with `E45`; and saving a non-formatted buffer `b.txt` while `a.rs` awaits `format_write` sets `pending_write = Some(b.txt)`, causing `write_after_format(a.rs)` to hit `"a file is being written; try again"`, dropping `a.rs`'s write and leaving stale `format_write = Some(FormatWrite { done: true })`.
- **Recommended Fix:**
  - In `next_queued_write()`, replace `if self.pending_write.is_none()` with `if !self.writing()`.
  - In `forget_server_state`, collect any removed `PendingRequest` with `RequestPurpose::Format { before_write: true }` and call `self.format_before_write_failed(p.buffer, "the server stopped")` so the write always proceeds unformatted and `format_write` can never hang.
  - At the top of `write_buffer`, check `if self.pending_write.is_some()` **and** reject concurrent `format_write` (`!waiting.done`), and move `format_before_write` *after* the `target` (`E32`), `readonly` (`E45`), `LoadState`, and `save_format` (`E213`) pre-write validations (taking `self.format_write.take()` cleanly when `done == true`).

---

### H-2 [High — Security & Trust/Confinement Boundaries (`D29`, `G20`)]: Missing `/` path-boundary check in `:Trust` starts servers in untrusted sibling directories, `Manager::respond` fails open on missing `EnvHandle`, `confine.rs` `PROTECTED` is case-sensitive, and `:Trust revoke` fails on ancestor-covered subdirectories

- **Locations:**
  - [src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L40-L47), [src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L367-L384), and [src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L435-L454) (`trust_of`, `trust_ask_now`, `trust_revoke`)
  - [src/core/editor/lsp.rs](file:///workspaces/vied/src/core/editor/lsp.rs#L1052-L1069) (`lsp_detach_root`)
  - [src/lsp/service.rs](file:///workspaces/vied/src/lsp/service.rs#L956-L985) (`Manager::respond`)
  - [src/lsp/confine.rs](file:///workspaces/vied/src/lsp/confine.rs#L17) and [src/lsp/confine.rs](file:///workspaces/vied/src/lsp/confine.rs#L56-L66) (`PROTECTED`, `check`)
- **Problem:**
  1. **Missing `/` path-boundary check in `trust_ask_now`, `trust_revoke`, and `lsp_detach_root`:**
     `core::trust::covers` ([src/core/trust.rs](file:///workspaces/vied/src/core/trust.rs#L90-L95)) properly checks `path.len() == root.len() || root.ends_with(b"/") || path.get(root.len()) == Some(&b'/')`. Four other root checks in the editor do not:
     - In `trust_ask_now` ([src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L369)): `r.as_bytes().starts_with(root.as_bytes())` has **no `/` boundary check**. If a buffer from an untrusted sibling directory `/work/app-untrusted` is open (`Unattached::NotTrusted { root: "/work/app-untrusted" }`) and the user runs `:Trust /work/app` and answers `t` (`Trust`), `trust_ask_now` sweeps `/work/app-untrusted` into `self.lsp.waiting` for `/work/app`, and `trust_answered` calls `self.lsp_attach(buffer, key)` — **starting and attaching language servers in `/work/app-untrusted` even though `/work/app-untrusted` was never trusted**!
     - `lsp_detach_root` ([src/core/editor/lsp.rs](file:///workspaces/vied/src/core/editor/lsp.rs#L1056)) and `trust_revoke` ([src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L445)) likewise use bare `starts_with`, stopping sibling `/work/app-other` servers when `/work/app` is revoked.
     - `trust_of`'s `declined` check ([src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L41-L45)) omits `|| root.as_bytes().ends_with(b"/")`, so answering `"Not now"` for `"/"` fails to cover `"/foo"`.
  2. **`Manager::respond` fails open on `WorkspaceEdit` confinement when `envs.resolve(key.env)` returns `None`:**
     In `Manager::server_request` (`workspace/applyEdit`, [src/lsp/service.rs](file:///workspaces/vied/src/lsp/service.rs#L1054-L1057)), `envs.resolve(key.env) == None` fails closed (`Err("the environment is not available")`). In `Manager::respond` ([src/lsp/service.rs](file:///workspaces/vied/src/lsp/service.rs#L956-L985)), `(Ok(response), None)` falls through to `(result, _) => result`, forwarding **unconfined** `Rename`, `CodeActions`, and `CodeActionResolve` workspace edits to the core!
  3. **Case-sensitive `PROTECTED` check in `confine.rs`:**
     `check` ([src/lsp/confine.rs](file:///workspaces/vied/src/lsp/confine.rs#L60-L63)) tests `PROTECTED.contains(&component)` using exact byte equality against `b".git"`, `b".vied"`, and `b".devcontainer"`. On case-insensitive filesystems — including macOS APFS and Linux devcontainers mounting a macOS/Windows workspace over VirtioFS/SMB — a hostile server targeting `file:///workspace/.GIT/hooks/pre-commit`, `.Vied/config.toml`, or `.DEVCONTAINER/devcontainer.json` can preserve uppercase component spelling through guest `canonicalize` and bypass `PROTECTED`.
  4. **`:Trust revoke` fails when trust is inherited from an ancestor directory:**
     `TrustStore::lookup` allows trusting `/home/u` to cover `/home/u/proj`, yet `:Trust revoke` inside `/home/u/proj` calls `self.trust.store.revoke(EnvId::Local, root, time)` which demands an exact record at `/home/u/proj`, failing with `"vied: no decision about /home/u/proj to revoke"` instead of revoking (or recording an untrusted/revoked override or naming the covering ancestor `/home/u`).
- **Recommended Fix:**
  - Export `crate::core::trust::covers(root, path)` and use it in `trust_of`, `trust_ask_now`, `trust_revoke`, and `lsp_detach_root`.
  - In `Manager::respond`, fail closed when `envs.resolve(key.env)` is `None` and `response` carries any `WorkspaceEdit` or `CodeActions` (`Err("the environment is not available".into())`).
  - In `confine::check`, compare path components against `PROTECTED` with `eq_ignore_ascii_case` (i.e. `PROTECTED.iter().any(|p| component.eq_ignore_ascii_case(p))`).
  - In `trust_revoke`, if no exact record exists for `root`, check `self.trust.store.lookup(env, root)` to either revoke the covering ancestor record (reporting its root) or tell the user `"vied: {root} is covered by {ancestor}; run :Trust revoke {ancestor}"`.

---

### H-3 [High — Project LSP Configuration & Server Restart Lifecycle]: `.vied/config.toml` and `:Config reload` fail to update or re-evaluate already-opened buffers and servers, cross-file server names trigger spurious errors, and `Start` during `Phase::Stopping` drops `LspEvent::Stopped`

- **Locations:**
  - [src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L63-L74) and [src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L163-L167) (`trust_state_loaded`, `trust_answered`)
  - [src/core/editor/mappings.rs](file:///workspaces/vied/src/core/editor/mappings.rs#L424-L432) (`Editor::config_loaded`)
  - [src/config/mod.rs](file:///workspaces/vied/src/config/mod.rs#L244-L253) (`load_with_project`)
  - [src/lsp/service.rs](file:///workspaces/vied/src/lsp/service.rs#L407-L439) (`Manager::start`, `Manager::spawn`)
- **Problem:**
  1. **Startup race & `:Config reload` ignore `[language_servers.*]` and `[languages.*] language_servers`:**
     - On startup in an already-trusted project with an approved `.vied/config.toml`, `ServiceMessage::StateLoaded` sets `self.lsp.trust_known = true` and queues `Effect::FindProjectConfig`. At the end of **that same `StateLoaded` event** ([src/core/editor/mod.rs](file:///workspaces/vied/src/core/editor/mod.rs#L875)), `self.collect_lsp()` runs *before* `.vied/config.toml` has been found or loaded: `lsp_find_roots()` queries roots using the **pre-project** `self.lsp.config`, sets `state.asked = Some((language, location))` on all startup buffers, and starts default preset servers (even if `.vied/config.toml` sets `language_servers = []`, custom `args`/`command`/`settings`, or a custom server!).
     - Similarly, when the user first answers `Trust` at the prompt (`trust_answered`, [src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L163-L166)), `self.lsp_attach(buffer, key)` starts the pre-project server *before* `self.apply_project_config_if_approved()` queues `Effect::LoadConfig`.
     - When `ServiceMessage::ConfigLoaded` arrives (both at startup and after `:Config reload`), `config_loaded` ([src/core/editor/mappings.rs](file:///workspaces/vied/src/core/editor/mappings.rs#L429)) simply writes `self.lsp.config = update.lsp` without resetting `state.asked`, detaching removed servers, restarting servers whose `command`/`args`/`environment`/`initialization_options` changed, or pushing `workspace/didChangeConfiguration` when `settings` changed.
  2. **Spurious `ConfigError` when `.vied/config.toml` names a `[language_servers.<name>]` defined in user `config.toml`:**
     `load_with_project` calls `project::check(&project.text, ...)` -> `parse(&project.text)` on the project file in isolation before merging with user `text`. If `.vied/config.toml` sets `[languages.rust] language_servers = ["custom-ra"]` where `[language_servers.custom-ra]` is defined in `~/.config/vied/config.toml` (or uses `<Leader>` with the user's custom `leader`), isolated `parse` emits a false `"no language server is named 'custom-ra'"` error.
  3. **`LspCommand::Start` during `Phase::Stopping` suppresses `LspEvent::Stopped` and carries stale state into the new generation:**
     In `Manager::start` ([src/lsp/service.rs](file:///workspaces/vied/src/lsp/service.rs#L412-L425)), `Phase::Stopping` falls through to `self.spawn(&key)`, incrementing `server.generation` without clearing `server.pending` (leaving the old generation's `Pending::Shutdown`), `server.by_core`, `server.patterns`, or `server.watch`. Because the old process's `Internal::Exited` carries the previous generation, `Manager::exited` ignores it and **never emits `LspEvent::Stopped`** (breaking any core `ServerStatus::Stopping` state awaiting `Stopped`).
- **Recommended Fix:**
  - Delay `collect_lsp()` until the initial startup `FindProjectConfig` (and any resulting `LoadConfig`) completes, or reconcile `self.lsp` inside `config_loaded`: reset `state.asked = None` on all buffers, detach/stop servers no longer configured for open buffers or whose launch parameters (`command`, `args`, `environment`, `initialization_options`, `root_markers`) changed, and update `ServerState::config` + send `DidChangeConfiguration` when `settings` changed.
  - Validate `unknown_servers()` against the **merged** `LspConfig` (attributing unknown names introduced by `.vied/config.toml` to the project file) rather than isolated `project.text`.
  - In `Manager::start`, if `server.phase == Phase::Stopping`, either send `kill` immediately, drain/fail `server.pending` + `server.by_core`, clear `watch`/`patterns`, and emit `LspEvent::Stopped` before spawning the new generation, or record a `restart_after_stop: Option<Arc<ServerConfig>>` flag in `Server` and spawn once `exited()` completes.

---

### H-4 [High — Workspace Edit Atomicity & Correctness (`M5.7`)]: `WorkspaceEdit` applies edits twice when both `documentChanges` and `changes` are set, corrupts or partially applies multiple `TextDocumentEdit`s on one buffer, and misses unsent edits in `version` checks

- **Locations:**
  - [src/core/editor/lsp_edit.rs](file:///workspaces/vied/src/core/editor/lsp_edit.rs#L65-L98) (`document_edits`)
  - [src/core/editor/lsp_edit.rs](file:///workspaces/vied/src/core/editor/lsp_edit.rs#L292-L360) (`Editor::finish_workspace_edit`)
- **Problem:**
  1. **Double application when a server populates both `documentChanges` and `changes`:**
     `vied` advertises `"workspaceEdit": { "documentChanges": true }` ([src/lsp/service.rs](file:///workspaces/vied/src/lsp/service.rs#L1243-L1244)). Per the LSP 3.17 `WorkspaceEdit` specification, clients supporting `documentChanges` must ignore `changes` if `documentChanges` is present. `document_edits` ([src/core/editor/lsp_edit.rs](file:///workspaces/vied/src/core/editor/lsp_edit.rs#L67-L96)) unconditionally collects **both** `edit.changes` and `edit.document_changes`, so servers that populate both for backward compatibility either fail with `"two edits overlap"` or apply pure insertions **twice**.
  2. **Multiple `TextDocumentEdit` entries targeting the same `BufferId` corrupt offsets and violate all-or-nothing / single-undo-step guarantees:**
     LSP `documentChanges` explicitly allows multiple `TextDocumentEdit` items for the same document URI (applied sequentially; two intra-project symlink URIs can also resolve to the same `BufferId`). `finish_workspace_edit` validates every `(buffer, edits, version)` entry against the **original, unmutated** `buf.text()`, then loops calling `self.apply_to_buffer(buffer, edits)` one entry at a time:
     - Entry 1 mutates `buffer` (shifting byte/line offsets) and commits undo step 1.
     - Entry 2 applies unshifted offsets to the already-mutated `buffer` — either **corrupting the buffer text** in a second undo step, or failing `transaction.validate(buf.text()).ok()?` partway through after entry 1 (and earlier files!) were already modified!
  3. **Stale-version check compares `attachment.version` instead of the buffer's current revision:**
     `finish_workspace_edit` ([src/core/editor/lsp_edit.rs](file:///workspaces/vied/src/core/editor/lsp_edit.rs#L312-L326)) checks `current.is_some_and(|c| c != *version)` where `current` is `attachment.version`. If the user edited `buf` while `PendingEdit` was waiting for an unloaded file `b.rs` to finish loading — or while a `Full`-sync or `Overflow`-backoff server's `didChange` was still delayed by `FULL_SYNC_DELAY` (200 ms) — `attachment.version` has not yet incremented even though `buf.revision()` has advanced and `!attachment.log.is_empty()`! Stale server edits are then applied on top of the user's new text. Moreover, if `current` is `None` (the server detached/restarted while `b.rs` was loading), `current.is_some_and(...)` evaluates to `false` and skips the version check altogether.
- **Recommended Fix:**
  - In `document_edits` (and `confine::documents`), use `edit.document_changes` when `Some(...)`, reading `edit.changes` only when `edit.document_changes.is_none()`.
  - In `finish_workspace_edit`, maintain a scratch `HashMap<BufferId, Text>` cloned on first touch of each `BufferId`: validate and apply each sequential `TextDocumentEdit` against that buffer's evolving scratch `Text`, then build **one** combined `Transaction` (e.g., or record all transactions into a single committed undo step) per `BufferId` only after every entry across all buffers succeeds.
  - Require `attachment.opened && attachment.log.is_empty() && attachment.revision == buf.revision().get() && attachment.version == *version` whenever `version` is `Some(v)`.

---

### H-5 [High — LSP Completion (`M5.6`)]: Typing after a trigger-character popup immediately dismisses completion instead of live-filtering, per-item `textEdit` ranges break filtering and replacement, and `additionalTextEdits` fragments Insert-mode undo

- **Locations:**
  - [src/core/editor/insert.rs](file:///workspaces/vied/src/core/editor/insert.rs#L1964-L2001) and [src/core/editor/insert.rs](file:///workspaces/vied/src/core/editor/insert.rs#L2084-L2126) (`Editor::completion_key`, `Editor::end_completion`)
  - [src/core/editor/lsp_complete.rs](file:///workspaces/vied/src/core/editor/lsp_complete.rs#L338-L386) and [src/core/editor/lsp_complete.rs](file:///workspaces/vied/src/core/editor/lsp_complete.rs#L475-L491) (`Editor::completion_answered`, `Editor::lsp_additional_edits`)
- **Problem:**
  1. **Completion popup closes on the first typed character instead of filtering as the user types:**
     Plan M5.6 ([implementation_plan_2026-12-16.md](file:///workspaces/vied/plans/implementation_plan_2026-12-16.md#L1742)), design §11.5, and [lsp_complete.rs](file:///workspaces/vied/src/core/editor/lsp_complete.rs#L4-L7) all specify that trigger-character completion opens unselected and *"items [are] filtered as the user types"*. However, once `completion_answered` sets `session.completion = Some(...)`, typing **any** character (e.g. typing `p` after `v.` opens the menu) enters `completion_key`, hits:
     ```rust
     _ => {
         self.end_completion();
         false
     }
     ```
     and **immediately closes the popup** without re-filtering `lsp.items` or keeping the session alive!
  2. **Single shared `start` from the first unsorted item's `text_edit` drops valid matches and corrupts replacements:**
     `completion_answered` ([src/core/editor/lsp_complete.rs](file:///workspaces/vied/src/core/editor/lsp_complete.rs#L339-L348)) computes one shared `start` column from the **first unsorted item** in the server's response that carries `text_edit`, and ignores `text_edit.range.end` completely:
     - Language servers (`rust-analyzer`, `clangd`) frequently mix items with different `text_edit.range.start` columns in one response (e.g., postfix completions like `dbg!` whose `range.start` is `0` before `v.`, alongside method completions like `push` whose `range.start` is `2` after `v.`).
     - If item 0 happens to be a postfix item (`start = 0`), `typed` becomes `"v."`, so `filter.to_lowercase().starts_with("v.")` **filters out every method (`push`, `pop`, `len`)** whose `filter_text` is `"push"`.
     - Conversely, if item 0 is `push` (`start = 2`) and the user selects `dbg!`, `set_completion` replaces `2..cursor` instead of `0..range.end`, producing **`"v.dbg!(v)"`** instead of **`"dbg!(v)"`** (and leaving any suffix in `cursor..range.end` duplicated).
  3. **`lsp_additional_edits` splits Insert mode's single undo step and maps cursor with `Bias::Left`:**
     `end_completion` calls `lsp_additional_edits` -> `apply_to_buffer`, which calls `buf.undo_tree_mut().commit(levels)` before and after the edit ([src/core/editor/lsp_edit.rs](file:///workspaces/vied/src/core/editor/lsp_edit.rs#L384-L388)) right in the middle of an `InsertSession` (breaking Insert mode's single `u` undo step into three steps and omitting the additional edit from `.` repeat), and maps `cursor` with `Bias::Left` instead of `Bias::Right`.
- **Recommended Fix:**
  - Keep `LspCompletion`'s full unfiltered `Vec<CompletionItem>` in `LspCompletion`; when the user types keyword characters (or `<BS>` back to `start`) while an LSP completion menu is active with `selected == None` (or re-filtering on typing), update `typed` and re-filter `matches`/`labels` live instead of calling `end_completion()` (closing only when `matches` becomes empty or cursor leaves `start`).
  - Store each item's own `(start_col, end_col)` replacement span (resolved against the request line) alongside `matches` so filtering uses each item's own `[item_start..cursor]` slice and `set_completion` replaces that item's exact range.
  - Record `lsp_additional_edits` into the active `InsertSession`'s open undo group without `commit(levels)` and map the Insert cursor with `Bias::Right`.

---

## 4. Security & Privacy Assessment ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §11, Design §11.2 & §17–§20, Plan §17)

| Security Surface | Implementation Reviewed | Verdict |
|------------------|-------------------------|---------|
| **JSON-RPC framing & memory bounds (`D19`, `G28`)** | [jsonrpc.rs](file:///workspaces/vied/src/lsp/jsonrpc.rs#L329-L381) caps header lines at `MAX_HEADER_LINE = 1024` bytes, header count at `MAX_HEADERS = 32`, and message bodies at `config.message_limit` (default 64 MiB, configurable 1–1,024 MiB), validating `size <= limit` **before** `vec![0u8; size]` allocation; stderr ring buffer is bounded to `DEFAULT_LOG_LIMIT = 256 KiB`. | **Sound.** Verified by `a_body_over_the_limit_ends_the_connection_before_any_allocation`. |
| **Untrusted project trust & `.vied/config.toml` restrictions (`D29`, `G21`)** | No server starts and no `.vied/config.toml` applies until the root is trusted; `blake3` hash changes invalidate approval; `[persist]`, `[log]`, `[container]`, `[files]`, `[search]`, `[shell]`, and `[editor] shell*` are stripped in `project::check`; non-installed server binaries are filtered out before prompting so missing presets never cause prompt fatigue. | **Needs fixes (`C-2`, `H-2`, `L-1`):** `[keymap.*]` entries without `'!'` hide command execution under `"It sets no commands."` and can run `:set shell=...` (**C-2**); `:Trust` lacks `/` path-boundary checks (**H-2**); `keep_approved_copy` lacks `O_NOFOLLOW` (**L-1**). |
| **Workspace-edit confinement & resource operations (`G20`, `G29`)** | `vied` advertises `"resourceOperations": []`, rejects `DocumentChangeOperation::Op` in both [confine.rs](file:///workspaces/vied/src/lsp/confine.rs#L27-L38) and [lsp_edit.rs](file:///workspaces/vied/src/core/editor/lsp_edit.rs#L87-L94), rejects non-local/non-`localhost` `file:` URIs in [uri.rs](file:///workspaces/vied/src/core/lsp/uri.rs#L54-L74), and checks both raw and `env.canonicalize()`-resolved paths against `root` and `PROTECTED` (`.git`, `.vied`, `.devcontainer`), filtering unconfined code actions out of lists. | **Mostly sound; 2 hardening items (`H-2`):** fail closed in `Manager::respond` when `envs.resolve(key.env)` is `None`, and match `PROTECTED` case-insensitively (`eq_ignore_ascii_case`) for APFS / VirtioFS / SMB mounts. |
| **Terminal escape & BiDi sanitization** | Hover, signature help, completion menus/docs, diagnostic popups, inline `'diagnostictext'`, `$/progress` status-line text, `window/showMessage`, `window/showMessageRequest`, and `:Lsp info` / `:Lsp log` all pass through `ui::sanitize` (`sanitize` / `sanitize_to_width` / `Output`). | **Sound.** Malicious server responses cannot inject CSI/OSC escape sequences or BiDi Trojan Source overrides. |
| **Skip-list privacy & log redaction (`G26`, §11.2)** | `lsp_find_roots` ([src/core/editor/lsp.rs](file:///workspaces/vied/src/core/editor/lsp.rs#L658-L664)) skips buffers until `buf.is_classified() && !buf.is_skip_listed()`, so skip-listed files (`*.pem`, `.env`, `$TMPDIR`, etc.) are never sent to language servers; custom `Debug` impls on `Message`, `ClientNotification`, `ClientRequest`, `ClientResponse`, `LspCommand`, and `LspEvent` omit buffer text and parameters. | **Sound.** |
| **Process-group lifecycle & clean shutdown** | Servers spawn with `ProcessGroup::Own`; stopping sends `shutdown` -> `exit` -> 2 s `SIGKILL` to the process group, and `Manager::shut_down` cleans up all servers within `LSP_SHUTDOWN` (5 s) before `vied` exits. | **Sound** (fix `Phase::Stopping` + `Start` state cleanup in **H-3**). |

---

## 5. Medium & Low Findings

### M-1 [Medium — File Watcher (`watch.rs`) Performance & Filtering]: `watch::start` blocks the async `LspService` task on synchronous directory walks, watches runtime `.gitignore`d directories (`target/`), and mishandles absolute/negated `globPattern`s

- **Locations:**
  - [src/lsp/watch.rs](file:///workspaces/vied/src/lsp/watch.rs#L88-L126) (`Patterns::matcher`, `glob_of`)
  - [src/lsp/watch.rs](file:///workspaces/vied/src/lsp/watch.rs#L151-L246) (`start`, `add_dir`)
  - [src/lsp/service.rs](file:///workspaces/vied/src/lsp/service.rs#L1079-L1115) (`Manager::watch_registered`)
- **Problem:**
  1. **Synchronous directory walk on the async manager task:** `Manager::watch_registered` calls `watch::start` directly on `LspService`'s async Tokio task. Walking a large repository with `ignore::WalkBuilder` and issuing up to `4,096` synchronous `inotify_add_watch` syscalls blocks all LSP message routing across all servers and stalls a Tokio worker thread.
  2. **Runtime-created `.gitignore`d and hidden directories exhaust `MAX_DIRECTORIES`:** While the initial `WalkBuilder` skips `.gitignore`d and hidden directories, the runtime batcher closure `add_new` ([src/lsp/watch.rs](file:///workspaces/vied/src/lsp/watch.rs#L196-L200)) calls `add_dir` unconditionally on every `CreateKind::Folder` event (without checking hidden components or `.gitignore`, and without walking subdirectories created inside `path` before the watch attached, as in `mkdir -p a/b/c`). Running `cargo build` in a freshly cloned Rust repository creates `target/debug/...` and consumes directory watches on ignored build artifacts.
  3. **`glob_of` prefix boundary & `!` negation:** In `glob_of`, `glob.strip_prefix(root_text)` lacks a `/` boundary check (`"/project/*.rs"` under root `"/p"` becomes `"roject/*.rs"`), an outside-root absolute pattern like `"/etc/*.conf"` falls back to `glob.as_str().trim_start_matches('/')` (`"etc/*.conf"`) instead of returning `None`, and patterns starting with `'!'` are treated by `OverrideBuilder::add` as negative exclusion rules rather than literal filenames.
- **Recommended Fix:**
  Move the initial `WalkBuilder` + `watcher.watch` setup onto `tokio::task::spawn_blocking`, skip hidden/gitignored directories (and walk newly created non-ignored subdirectories) in `add_new`, and require a `/` boundary after `strip_prefix(root_text)` while rejecting outside-root absolute paths and escaping leading `'!'` in `glob_of`.

---

### M-2 [Medium — Concurrent State-Save Race]: Untracked `spawn_blocking` tasks for `Effect::SaveState` can reorder same-second trust/revocation decisions

- **Locations:**
  - [src/app/dispatch.rs](file:///workspaces/vied/src/app/dispatch.rs#L778-L795) (`Dispatcher::dispatch` for `Effect::SaveState`)
  - [src/app/mod.rs](file:///workspaces/vied/src/app/mod.rs#L684-L686) (`run_editor` exit `save_state`)
  - [src/core/trust.rs](file:///workspaces/vied/src/core/trust.rs#L220-L237) (`merge_trust`)
- **Problem:**
  Every `Effect::SaveState` spawns an untracked `tokio::task::spawn_blocking` (`drop(tokio::task::spawn_blocking(...))`). Trust record timestamps have **1-second resolution** (`u64` seconds since Unix epoch), and `merge_trust` breaks equal-timestamp ties in favor of its `newer` argument (`StateStore::save` passes disk state as `older` and the caller's snapshot as `newer`). If a user or script trusts a project and revokes it within the same wall-clock second, two `spawn_blocking` tasks race for `state.json.lock`: if Task 1 (`Trusted` at `t = 100`) acquires the lock *after* Task 2 (`Revoked` at `t = 100`), Task 1's equal-timestamp `Trusted` record overwrites `Revoked` on disk (and `run_editor` does not await in-flight `SaveState` tasks before its final `save_state`).
- **Recommended Fix:**
  Serialize `Effect::SaveState` writes in order (e.g., via a single background worker or chaining onto the last `JoinHandle` and awaiting it during `run_editor` shutdown), and in `TrustStore::decide` / `revoke` ensure a new decision on an existing `(env, root)` record sets `time = time.max(existing.time.saturating_add(1))` (or carries a monotonic sequence) so a revocation in the same second always strictly dominates the decision it revokes.

---

### M-3 [Medium — Keymap Lookup Priority (`G16`)]: `lookup_mapping` fires shorter LSP default keys immediately over longer user mappings and ignores `<nowait>` on shorter user mappings

- **Location:** [src/core/editor/mappings.rs](file:///workspaces/vied/src/core/editor/mappings.rs#L126-L157) (`Editor::lookup_mapping`)
- **Problem:**
  `lookup_mapping` queries `self.lsp_keymaps.lookup(mode, keys, complete)` first, and on `MapLookup::Match { len, .. }` checks only `self.keymaps.lookup(mode, &keys[..len], true)` (`complete = true`):
  1. If a user defines a **longer** mapping starting with an LSP key (e.g. `:nnoremap Kx ...`, `:nnoremap gdd ...`, or `:nnoremap grrr ...`), pressing `K` (`complete = false`) immediately returns `Match { len: 1 }` from `lsp_keymaps`, fails exact match on `&[K]` in `self.keymaps`, and runs `LspHover` without waiting `timeoutlen` — making the user's longer mapping unreachable whenever an LSP server is running.
  2. If a user defines `:nnoremap <nowait> gr ...`, `lsp_keymaps.lookup` returns `MapLookup::Wait` (for `grn`/`grr`/`gra`/`gri`/`grt`) before consulting `self.keymaps`, ignoring `<nowait>`.
- **Recommended Fix:**
  When `self.lsp_keymaps.lookup(mode, keys, complete)` returns `Match { len, .. }` and `!complete`, also check `self.keymaps.lookup(mode, keys, false)`: if `self.keymaps` returns `MapLookup::Wait` (or a longer `Match`), honor it; and when `lsp_keymaps` returns `Wait`, check whether `self.keymaps` has a `<nowait>` match (`origin != MapOrigin::Default`) on `keys`.

---

### M-4 [Medium — Multi-Root / Multi-Server Collisions]: `LspState::progress` and `BufferDiagnostics` key by server name (`String`) rather than `ServerKey`

- **Locations:**
  - [src/core/editor/lsp.rs](file:///workspaces/vied/src/core/editor/lsp.rs#L186), [src/core/editor/lsp.rs](file:///workspaces/vied/src/core/editor/lsp.rs#L463-L478), and [src/core/editor/lsp.rs](file:///workspaces/vied/src/core/editor/lsp.rs#L964-L999) (`LspState::progress`, `forget_server_state`, `lsp_notification`)
  - [src/core/lsp/diagnostics.rs](file:///workspaces/vied/src/core/lsp/diagnostics.rs#L130-L152) (`BufferDiagnostics`)
- **Problem:**
  `LspState::progress` keys progress tokens by `(key.name, token)` rather than `(ServerKey, token)`. In a multi-crate / multi-module workspace where two instances of `rust-analyzer` or `gopls` run for different roots (`/repo/service-a` and `/repo/service-b`), stopping or crashing `service-a`'s server runs `self.lsp.progress.retain(|(server, _), _| *server != key.name)`, wiping `service-b`'s active `$/progress` indicator (and concurrent tokens like `"rustAnalyzer/Indexing"` overwrite each other). Similarly, `BufferDiagnostics` keys by `(server_name, Report)` rather than `(ServerKey, Report)`.
- **Recommended Fix:**
  Key `LspState::progress` by `(ServerKey, String)` (scoping `lsp_status()` to the current buffer's attached servers first, falling back to any running server) and key `BufferDiagnostics` (or `clear`) by `ServerKey` (or `(ServerKey, Report)`).

---

### M-5 [Medium — `EnvId` Hardcoding & Unloaded UTF-16 Jump Columns]: LSP jumps, workspace edits, and trust operations hardcode `EnvId::Local`, and `lsp_place` treats UTF-16 columns in unloaded files as raw byte columns

- **Locations:**
  - [src/core/editor/lsp_features.rs](file:///workspaces/vied/src/core/editor/lsp_features.rs#L469-L493) (`Editor::lsp_place`)
  - [src/core/editor/lsp_edit.rs](file:///workspaces/vied/src/core/editor/lsp_edit.rs#L210-L214) (`Editor::apply_workspace_edit`)
  - [src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L222-L265) and [src/core/editor/trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L371-L454) (`project_config_found`, `trust_ask_now`, `trust_revoke`)
- **Problem:**
  1. **Hardcoded `Location::local` / `EnvId::Local`:** Even though `ServerKey` and `TrustStore` carry `env: EnvId` for remote/container environments (M6/M7), `apply_workspace_edit` constructs `Location::local(path)` instead of `Location { env: key.env, path }`, `lsp_place` constructs `Location::local(path)` instead of using `pending.key.env`, and `core/editor/trust.rs` hardcodes `EnvId::Local` in `project_config_found`, `apply_project_config_if_approved`, `trust_ask_now`, and `trust_revoke`.
  2. **UTF-16 column treated as `ByteCol` on unloaded jump/reference targets:** When `gd` or `grr` on a UTF-16 server (such as `gopls`) returns a location in a file not yet loaded in `self.buffers`, `lsp_place` ([src/core/editor/lsp_features.rs](file:///workspaces/vied/src/core/editor/lsp_features.rs#L486-L490)) stores `ByteCol::new(location.range.start.character as usize)` directly in `picked_position` / quickfix `Entry.col`. Once the file finishes loading, `file_loaded` places the cursor at that byte offset without converting UTF-16 code units to UTF-8 bytes, landing on the wrong column whenever non-ASCII characters precede the symbol on that line.
- **Recommended Fix:**
  Propagate `key.env` into `Location { env: key.env, path }` in `lsp_place` and `apply_workspace_edit` (and resolve `env` from the target location/buffer in `trust.rs`), and carry `PositionEncoding` on `picked_position` (converting via `from_lsp_clamped` inside `file_loaded` once the buffer's text is available).

---

### M-6 [Medium — `:Pick symbols` Request Ordering & Cancellation]: Typing in `:Pick symbols` neither cancels superseded `workspace/symbol` requests nor drops out-of-order responses

- **Locations:**
  - [src/core/editor/picker.rs](file:///workspaces/vied/src/core/editor/picker.rs#L113-L145) and [src/core/editor/picker.rs](file:///workspaces/vied/src/core/editor/picker.rs#L471-L480) (`open_picker`, `symbols_arrived`, `picker_query_changed`)
  - [src/core/editor/lsp_features.rs](file:///workspaces/vied/src/core/editor/lsp_features.rs#L796-L865) (`lsp_workspace_symbols`, `workspace_symbols_answered`)
- **Problem:**
  Opening `:Pick symbols` immediately sends `workspace/symbol` with `query: ""`, and every subsequent keystroke sends another `workspace/symbol` request without cancelling the previous in-flight request (`$/cancelRequest`) or tagging `RequestPurpose::WorkspaceSymbols` with a query serial (unlike `Completion { serial }` and `pull_request`). Because an empty-query workspace symbol scan is typically much slower than a specific query like `"parse"`, if the `"parse"` response arrives first and the slow `""` response arrives second, `symbols_arrived` overwrites the picker's items with the stale `""` response; closing the picker (`close_picker`) also leaves the in-flight LSP request uncancelled.
- **Recommended Fix:**
  Track the in-flight `(picker_id, serial, request_id)` for `WorkspaceSymbols` (just like `lsp_completion_wait`), cancel the previous request on each new query and in `close_picker`, and drop responses whose `(picker, serial)` does not match the latest query.

---

### Low-Severity Findings

- **L-1 [Low — `keep_approved_copy` Lacks `O_NOFOLLOW` and `trust/<hash>.toml` Is Never Read]:** [src/app/dispatch.rs](file:///workspaces/vied/src/app/dispatch.rs#L38-L62) writes `$XDG_STATE_HOME/vied/trust/<hash>.toml` via `std::fs::OpenOptions` without `O_NOFOLLOW` (unlike `app::paths` and `persist::store`, which open private state files with `rustix` `OFLAGS::NOFOLLOW`), and nothing in the codebase ever reads `trust/<hash>.toml` back despite the doc comment stating `:Trust` will show what changed since approval.
- **L-2 [Low — Popup Placement Over Completion Menu on Narrow Terminals & Unused `Popup::anchor`]:** In [src/ui/render.rs](file:///workspaces/vied/src/ui/render.rs#L200-L212) and [src/ui/render.rs](file:///workspaces/vied/src/ui/render.rs#L1791-L1888), `draw_popup` anchors at `view.cursor` rather than `popup.anchor` (leaving `Popup::anchor` unread), calls `sanitize` twice per visible line on each draw, and when `menu` is `Some(menu)` on a narrow terminal where neither the right nor left of `menu` fits `box_width`, `x` clamps to `area.x` and paints the documentation box **over** the completion menu instead of falling back below/above it.
- **L-3 [Low — `jsonrpc::Message::parse` Discards `error.data` Diagnostics]:** In [src/lsp/jsonrpc.rs](file:///workspaces/vied/src/lsp/jsonrpc.rs#L206-L215), `ResponseError` keeps only `code` and `message`, discarding `error.data` (where servers such as `rust-analyzer` and `clangd` frequently place human-readable failure details when `message` is generic, e.g. `"RequestFailed"`), and accepts malformed responses containing both `"result"` and `"error"`.
- **L-4 [Low — `tests/lsp_servers.rs` Drops `LspService` `JoinHandle` Unjoined]:** In [tests/lsp_servers.rs](file:///workspaces/vied/tests/lsp_servers.rs#L65) and [tests/lsp_servers.rs](file:///workspaces/vied/tests/lsp_servers.rs#L251-L256), `LspService::start` returns `_task`, which is dropped rather than stored on `Harness`, and `Harness::stop` sleeps a fixed 100 ms instead of awaiting `_task` (compare [src/lsp/service/tests.rs](file:///workspaces/vied/src/lsp/service/tests.rs#L114-L117)). Storing and awaiting `task` ensures the `shutdown` -> `exit` -> `kill` teardown finishes deterministically without leaking server processes on slower CI runners.

---

## 6. Prioritized Remediation Checklist

1. **Fix first-run `StateLoaded` deadlock (`C-1`):**
   - Always send `ServiceMessage::StateLoaded` from `spawn_state_load` in [src/app/mod.rs](file:///workspaces/vied/src/app/mod.rs#L758-L796) even when `state.json` is missing, empty, or fails to load; add an integration test starting `vied` with a fresh empty state directory (without `--clean`).
2. **Close `.vied/config.toml` command-concealment & `'shell'` bypass (`C-2`, `L-1`):**
   - List **all** `[keymap.<mode>]` mappings (`keys` and `action`) in `config::project::commands`, show full `.vied/config.toml` text (or diff against `trust/<hash>.toml`, opened with `O_NOFOLLOW`) in `:Trust`, and prevent project-originated mappings from silently mutating `shell*` options.
3. **Fix `format_on_save` multi-buffer writes, write-lockout hazard, and validation order (`H-1`):**
   - Check `if !self.writing()` in `next_queued_write()` so `:wa` / `:wqa` / `:xa` writes all buffers and quits cleanly with `format_on_save = true`; fail pending `Format { before_write: true }` requests inside `forget_server_state`; and run `E32` / `E45` / `LoadState` / `E213` validations before `format_before_write`.
4. **Harden trust & workspace-edit confinement boundaries (`H-2`):**
   - Use `core::trust::covers` in `trust_of`, `trust_ask_now`, `trust_revoke`, and `lsp_detach_root`; fail closed in `Manager::respond` when `envs.resolve(key.env)` is `None`; compare `PROTECTED` directories with `eq_ignore_ascii_case` in `confine.rs`; and handle ancestor trust records in `:Trust revoke`.
5. **Synchronize project LSP config, workspace-edit batching, and live completion (`H-3`, `H-4`, `H-5`):**
   - Reconcile buffers and running servers when `ConfigLoaded` updates `self.lsp.config` (and validate `unknown_servers` on the merged config); clean up `Phase::Stopping` state on early `Start`; ignore `WorkspaceEdit.changes` when `documentChanges` is present, compose multiple `TextDocumentEdit`s per buffer sequentially into one undo step, and verify `buf.revision()` on `version` checks; and implement live typing re-filtering plus per-item `textEdit` ranges in LSP completion.
6. **Polish file watching, state-save ordering, keymap prefix waits, multi-root keys, and `:Pick symbols` (`M-1`–`M-6`, `L-2`–`L-4`):**
   - Move `watch::start`'s directory walk to `spawn_blocking` and respect `.gitignore`/boundaries on new dirs and globs; serialize `Effect::SaveState` writes; respect longer/`<nowait>` user mappings in `lookup_mapping`; key progress/diagnostics by `ServerKey`; propagate `key.env` and convert UTF-16 `picked_position` after load; cancel/serialize `:Pick symbols` requests; and await `LspService`'s `JoinHandle` in `tests/lsp_servers.rs`.
