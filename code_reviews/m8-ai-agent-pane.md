# Code Review: Milestone M8 — AI Agent Pane

- **Commit Reviewed:** `ac0d42dab1d09d4bc26bb9c0ec90bb1e6110925b9f240daeae54d6f86a301790` (`M8 'AI agent pane' implementation`) on branch `m8-ai-agent-pane` (59 files changed: +11,866 / −155 lines)
- **Reference Specifications:**
  - [implementation_plan_2026-12-16.md](file:///workspaces/guru/plans/implementation_plan_2026-12-16.md) (§13 Phases M8.0–M8.5, Spike S7, §3.3 B8, §3.4 & §17 `D14`/`D24`/`D25`/`Q2`/`Q12`/`G16`/`G20`/`G21`/`G28`)
  - [initial_design_2026-12-13.md](file:///workspaces/guru/designs/initial_design_2026-12-13.md) (§4.7, §16.1–§16.6, §17.1–§17.3, §21, §24.1–§24.2, §25–§27, Appendices A & B)
  - [AGENTS.md](file:///workspaces/guru/AGENTS.md) and [rust-instructions.md](file:///workspaces/guru/rust-instructions.md)

---

## 1. Executive Summary

Milestone M8 implements `guru`'s AI Agent Pane as an Agent Client Protocol (ACP v1) client:
- **Bounded ACP transport & protocol isolation (`M8.0`, `M8.1`, `S7`, `B8`, `D14`, `G28`):** Following the spike finding that the upstream `agent-client-protocol` SDK lacks incoming line-size caps and bounded queues, `guru` depends only on `agent-client-protocol-schema v1.26.1` (`default-features = false`) and frames newline-delimited JSON-RPC messages itself in [transport.rs](file:///workspaces/guru/src/acp/transport.rs) over [jsonrpc.rs](file:///workspaces/guru/src/lsp/jsonrpc.rs) with pre-allocation `message_limit_mib` enforcement, bounded channels (`COMMAND_QUEUE = 1024`, `WRITE_QUEUE = 512`), a 256 KiB `stderr` ring buffer (`:Agent log`), per-request timeouts (`request_timeout_ms`, 10 min for `authenticate`), and conversions in [convert.rs](file:///workspaces/guru/src/acp/convert.rs) that keep `agent-client-protocol-schema` types completely out of `core`.
- **ACP service, remote-capable execution, & path classification (`M8.1`, `M8.3`, `D24`, `Q2`, `G20`):** [service.rs](file:///workspaces/guru/src/acp/service.rs) spawns agents in the project's `Environment` (`LocalEnv`, `SshEnv`, or `ContainerEnv`) with the project root as working directory and `[agents.<name>] environment` variables injected, classifies incoming file paths in [place.rs](file:///workspaces/guru/src/acp/place.rs) (`Inside`, `Outside`, or `Protected` for `.git`, `.guru`, `.devcontainer`), runs approved `terminal/*` commands without a shell in their own process group, supports ACP terminal sign-in (`ShellPurpose::AgentAuth`), and shuts down all agent and terminal process groups within 2 s on exit.
- **Agent pane UI, incremental Markdown transcript, & modal questions (`M8.2`):** [agent.rs](file:///workspaces/guru/src/core/editor/agent.rs) and [transcript.rs](file:///workspaces/guru/src/core/agent/transcript.rs) provide the right-hand transcript (`BufferKind::AgentTranscript`, read-only Markdown) and prompt (`BufferKind::AgentPrompt`, full Vim editing, never counted as modified) windows, status-line headers, file/range/diagnostics context attachments (`:Agent add`, `<Leader>ac`), session picker (`:Agent sessions`), one-key modal confirmations queued for Normal mode, unclosed code-fence termination, and sanitized rendering verified by [guru__ui__render__tests__agent_pane_hostile_text.snap](file:///workspaces/guru/src/ui/snapshots/guru__ui__render__tests__agent_pane_hostile_text.snap).
- **Reviewable, rejectable agent edits & test coverage (`M8.4`, `M8.5`, `D25`):** [agent_edit.rs](file:///workspaces/guru/src/core/editor/agent_edit.rs) applies agent writes as single line-diff transactions (`set_buffer_content`), serializes saves behind an agent save queue without `format_on_save`, records pre-turn snapshots, opens per-file diff-mode review tabs (`gr`, `:Agent review`), restores modified files and deletes created files on `:Agent reject`, and includes `FakeAgent` ([fake_agent.rs](file:///workspaces/guru/src/testing/fake_agent.rs)), paused-time service tests ([acp/tests.rs](file:///workspaces/guru/src/acp/tests.rs)), core unit tests ([agent_tests.rs](file:///workspaces/guru/src/core/editor/agent_tests.rs)), and end-to-end PTY tests with a POSIX `sh` fake agent ([pty.rs](file:///workspaces/guru/tests/pty.rs#L813-L926)).

The module layering and privacy discipline are strong: `core::agent` is 100% pure ([layering.rs](file:///workspaces/guru/tests/layering.rs) passes); custom `Debug` implementations on `AgentConfig`, `AgentOverride`, `ShellJob`, `PromptBlock`, `Reply`, `TerminalSpec`, `SessionUpdate`, `AgentCommand`, and `AgentEvent` redact secrets, prompts, and buffer contents; `[agents]` is blocked in `.guru/config.toml` ([project.rs](file:///workspaces/guru/src/config/project.rs#L27-L30)); and the committed tree compiles and passes **1,541 unit tests**, **171 doctests**, **9 release-contract fallback tests**, **all Vim 9.1 differential suites**, and **27 PTY tests** (including both M8 end-to-end accept/reject scenarios) with **zero compiler, Clippy, or rustdoc warnings**, **zero `unsafe` blocks**, and **zero `.unwrap()` / `.expect()` calls in production code**.

Line-by-line review of all 59 changed and added files uncovered **2 Critical**, **5 High**, **5 Medium**, and **4 Low** issues to resolve before M8 is considered production-hardened:

1. **Dangling Symlinks Bypass `G20` Path Confinement & Survive `:Agent reject` (`C-1`, Security `G20`):**
   - In [place.rs](file:///workspaces/guru/src/acp/place.rs#L83-L102), `resolve` treats `EnvErrorKind::NotFound` from `env.canonicalize(&current)` as proof that `current` does not exist (*"the components after it cannot be links"*). On POSIX (`realpath`), **an existing dangling symlink** — such as `/p/hook -> .git/hooks/pre-commit` (where `pre-commit` does not exist yet in a fresh Git repo) or `/p/keys -> /home/user/.ssh/authorized_keys` — also returns `NotFound`! `resolve` pops `"hook"`, canonicalizes `"/p"`, and classifies `/p/hook` as **`Place::Inside`**. Once writes are allowed in the turn or session, `fs/write_text_file` writes through `local_write::resolve_links` ([local_write.rs](file:///workspaces/guru/src/env/local_write.rs#L85-L102)) directly into `.git/hooks/pre-commit` or `~/.ssh/authorized_keys` **with zero confirmation**, and `:Agent reject` unlinks only `/p/hook` while **leaving the newly created payload file on disk permanently**.
2. **`"Allow once"` on a Command Silently Grants Blanket Execution for All Commands in the Turn, & Omitted/`Other` `ToolKind`s Escalate to Full Write + Command Permissions (`C-2`, Security):**
   - Choosing **`"Allow once"`** (`picked == 1`) on `Question::Command` (`terminal/create`) sets **`s.turn_commands = true`** ([agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L1079)), allowing a prompt-injected agent that got one `"Allow once"` for `cargo check` to execute arbitrary subsequent commands (`curl`, `rm -rf`) for the rest of the turn **without asking**, contradicting the `"Allow once"` prompt, design §16.3, plan M8.3, and [agent.md](file:///workspaces/guru/runtime/doc/agent.md#L130).
   - Furthermore, in `Question::Permission`, `let tool_kind = tool.kind.unwrap_or_default()` ([agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L996)) defaults `None` (common in ACP `ToolCallUpdate`, where `kind` was sent in the earlier `ToolCall` notification!) to `ToolKind::Other`, for which **both `writes()` and `runs()` return `true`** ([protocol.rs](file:///workspaces/guru/src/core/agent/protocol.rs#L428-L440)). Approving `"Allow once"` or `"Session"` on a `Read`, `Fetch`, `Search`, or MCP lookup whose `ToolCallUpdate` omitted `kind` (or used `other`) **silently disables both write confirmation and command confirmation for the turn or entire session**.
3. **`:bwipeout` / `:bdelete` / `:q!` on Agent Pane Buffers Triggers a Debug Postcondition Panic or Corrupts Transcript Rendering (`H-1`):**
   - Running `:bwipeout` in the prompt or transcript window removes the buffer from `self.buffers` while `Session` keeps the dead `BufferId`; reopening via `:Agent toggle` or `:Agent show` binds the window to the dead ID and **panics on `Editor::handle`'s `#[ensures(self.cursor_is_valid())]` contract** in debug builds (and leaves a broken non-editable pane in release builds). Unloading the transcript via `:bdelete` / `:q!` wipes `buf.text` without calling `session.transcript.invalidate()`, leaving the transcript blank and truncating subsequent incremental renders.
4. **Incremental `Transcript::render` Drifts Line Numbers by `+2` Per Streamed Chunk, Breaking `gr` Turn Selection (`H-2`):**
   - In [transcript.rs](file:///workspaces/guru/src/core/agent/transcript.rs#L329-L345), `self.starts[i]` stores `(offset_before_separator, line_after_separator)`. On every incremental render (`first > 0`, triggered on every streamed token and tool patch), `mut line` starts at `line_after_separator` and **adds `separator` (`+2`) and `"\n\n"` again**, inflating `starts[i].1` by `+2` per chunk so `turn_at_line` (`gr`) maps the cursor to the wrong turn.
5. **Agent File Creation in New Subdirectories Fails (`H-3`), Failed Saves / CRLF / `session/load` Desynchronize State (`H-4`), & Dispatcher Backpressure / Container `argv` Leak Replies and Secrets (`H-5`):**
   - `fs/write_text_file` fails with `ENOENT` whenever creating a file in a new subdirectory (`/p/src/new/mod.rs`) because `files::write` does not create parent directories (`H-3`).
   - Failed agent writes leave dirty buffer edits in memory while removing `buffer` from `agent_changed` (causing `guru` to call the agent's failed edit *"unsaved changes of yours"* on retry and `:Agent reject`), CRLF `dos` writes store raw `\r\n` in `file.written` (always triggering false `RestoreChanged` prompts on `:Agent reject`), and `:Agent restart` with `session/load` appends a duplicate copy of the entire replayed conversation to the existing transcript (`H-4`).
   - `agent_busy` ([dispatch.rs](file:///workspaces/guru/src/app/dispatch.rs#L119-L151)) drops `Reply` / `ReadFile` / `RunTerminal` without answering the agent (permanently hanging the agent request, contradicting its own doc comment), and `ContainerEnv` / `SshEnv::terminal_command` serialize `[agents.<name>] environment` secrets into local `podman` / `ssh -t` `argv` visible in `/proc/<pid>/cmdline` (`H-5`).

---

## 2. Verification & Plan Compliance Matrix

### 2.1 Mandatory Verification Commands ([AGENTS.md](file:///workspaces/guru/AGENTS.md) §15)

| Check | Command | Result |
|-------|---------|--------|
| Formatting | `cargo fmt -- --check` | **PASS** |
| Clippy (`unwrap_used` & `expect_used` denied) | `cargo clippy --locked --all-targets --all-features -- -D warnings -D clippy::unwrap_used -D clippy::expect_used` | **PASS** (0 warnings across all targets & features on committed `HEAD`) |
| Rustdoc build (`-D warnings`) | `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features` | **PASS** (0 warnings) |
| Documentation tests | `cargo test --locked --doc --all-features` | **PASS** (171 passed, 0 failed, 1 ignored) |
| Library, binary, integration, Vim 9.1 differential, & PTY end-to-end tests | `cargo test --locked --all-targets --all-features` | **PASS** for all M8 & crate suites: **1,541** lib unit tests (including 26 `acp::tests`, 27 `core::editor::agent_tests`, 8 `core::agent::transcript::tests`, 3 `core::agent::config::tests`, 3 `core::agent::protocol::tests`, 3 `acp::place::tests`, 3 `acp::transport::tests`, 2 `acp::convert::tests`, 2 `config::agents::tests`, and `ui::render::tests::the_agent_pane_shows_hostile_text_visibly`), **27** `pty` tests (including `an_agent_writes_a_file_once_allowed_and_the_change_is_accepted` and `rejecting_a_turn_restores_the_agents_write_and_keeps_its_commands_change`), **7** `remote_matrix`, **20** `file_changes`, **3** `editing` (Vim differential), **1** `diff_vim`, **7** `layering`, **2** `error_types`, **4** `cli`, **1** default `lsp_servers`; **2 pre-existing sandbox-only failures** in M0/M7 tests (see note below) |
| Release-mode contract fallback suite | `cargo test --release --locked --test release_contracts` | **PASS** (9 passed, 0 failed) |
| Single `crossterm` version check | `cargo tree --locked --duplicates -e normal` | **PASS** (single `crossterm v0.29.0`; `agent-client-protocol-schema v1.26.1`) |
| Vulnerability audit | `cargo audit` (local RustSec DB, 1,691 advisories, 414 dependencies) | **PASS** (0 vulnerabilities; 1 expected unmaintained warning `RUSTSEC-2026-0543` on unused optional `chrono 0.4.46` recorded by Cargo weak dependency features — `cargo tree -i chrono` confirms `chrono` is not in the build graph, as documented in plan §3.3 B8) |
| `unsafe` & `#[allow]` audit | Repository-wide scan of `src/`, `tests/`, `benches/` | **PASS** (0 `unsafe` blocks; 0 new `#[allow]` attributes in M8) |

> **Environment / Working-Tree Notes ([AGENTS.md](file:///workspaces/guru/AGENTS.md) §15):**
> 1. **Unstaged `Cargo.lock` modification in working tree (`L-4`):** Committed `HEAD` (`ac0d42d`) holds `openssh-mux-client` at `0.17.9` (`typed-builder 0.23.2`), which compiles cleanly on the devcontainer's `rustc 1.97.1` as documented in [AGENTS.md](file:///workspaces/guru/AGENTS.md) §8.3. However, the workspace currently has an unstaged `Cargo.lock` diff (modified prior to review) bumping `openssh-mux-client` to `0.17.10` (`typed-builder 0.24.1`, which requires `rustc 1.100`). All `--locked` checks above were verified against committed `HEAD` (`ac0d42d`); run `git checkout -- Cargo.lock` in the workspace before committing further changes.
> 2. **Sandbox-only filesystem failures (unchanged from M0/M7):** `tests/env_conformance.rs::local_read_only_follows_the_users_write_access` fails because `/etc/hosts` is bind-mounted read-only (`EROFS`) while running as `uid 0`, and `env::hostpath::tests::a_replacement_keeps_the_files_group` fails with `EINVAL` on `chown` because the review sandbox user namespace maps only `gid 0`. Neither file was touched in M8.
> 3. **Read-only `/root/.cargo` lockfile:** Plain `cargo audit` cannot create `/root/.cargo/advisory-db.lock` on the read-only mount; running `cargo audit --no-fetch --stale` against a `/tmp` copy of `/root/.cargo/advisory-db` scanned all 414 dependencies in `Cargo.lock` with 0 vulnerabilities.

### 2.2 Milestone M8 Phase Coverage ([implementation_plan_2026-12-16.md](file:///workspaces/guru/plans/implementation_plan_2026-12-16.md) §13)

| Phase | Scope | Status & Review Assessment |
|-------|-------|----------------------------|
| **M8.0 & S7** | `D14`, `D24`, `Q2`, `Q12`, `G20`, Antigravity ToS check, batch `B8` (`agent-client-protocol-schema` + own transport) | Cleanly settled and recorded across [AGENTS.md](file:///workspaces/guru/AGENTS.md), [initial_design_2026-12-13.md](file:///workspaces/guru/designs/initial_design_2026-12-13.md) §16 & §24.2, and [Cargo.toml](file:///workspaces/guru/Cargo.toml). |
| **M8.1** | `AcpService`, process lifecycle in project `Environment`, `initialize` v1 check, `authenticate` (incl. terminal auth), `session/new`/`load`/`resume`, `session/prompt`/`cancel`/`set_mode`, timeouts, 256 KiB stderr ring, line size limit, presets & `[agents.<name>]`, `FakeAgent` | Well-structured generation-tagged actor in [service.rs](file:///workspaces/guru/src/acp/service.rs) and clean `FakeAgent` in [fake_agent.rs](file:///workspaces/guru/src/testing/fake_agent.rs); however, `session/load` on `:Agent restart` duplicates replayed history into the existing transcript (**H-4**), `agent_busy` drops replies to agent requests (**H-5**), and container / SSH-auth runs expose `environment` secrets in local `argv` (**H-5**). |
| **M8.2** | Right-hand transcript & prompt windows, status-line headers, Markdown + tool cards + plans, sanitization, `<CR>` / `<C-c>` / `gr`, `:Agent` subcommands & completion, `<Leader>aa`/`an`/`ac` | Clean two-window integration and hostile-text snapshot ([render.rs](file:///workspaces/guru/src/ui/render.rs#L3120-L3174)); however, `:bwipeout` / `:bdelete` / `:q!` on pane buffers panics or blanks the transcript (**H-1**), `Transcript::render` drifts `starts` line numbers by `+2` on every streamed chunk breaking `gr` (**H-2**), `collect_agent` overrides user scrollback (**M-1**), and `fence_for` misses `\r` breaks (**M-5**). |
| **M8.3** | `fs/read_text_file` (unsaved buffer text or disk, `line` & `limit`), `G20` path confinement, `session/request_permission`, `terminal/*` without a shell + output limit + `checktime` | **Critical security flaws** in dangling-symlink confinement (**C-1**) and command/permission escalation (`"Allow once"` sets `turn_commands = true`; `kind: None` / `Other` sets `writes` & `runs`, **C-2**); also `ReadFile`/`Permission` are accepted when no turn is running and `read_file` allocates whole files up to `message_limit` (**M-3**), and multiple `AllowAlways` options collapse ambiguously (**M-2**). |
| **M8.4** | `fs/write_text_file` single-transaction edits + atomic saves without `format_on_save`, `CleanStart` & `Keep` prompts, pre-turn snapshots, diff-mode review (`gr`, `:Agent review`), `:Agent accept` & `:Agent reject` (including created-file deletion and retry on failure) | Clean diff-transaction approach, **but** writes to new subdirectories fail with `ENOENT` (**H-3**), failed saves and CRLF/`"\n"` files misattribute agent edits as user changes (**H-4**), review copies `FileTree` window options and omits `skip_listed` on diff bases / agent buffers (**M-4**), and `CleanStart` shares a single slot across sessions (**M-5**). |
| **M8.5** | Fake-agent service, core, and PTY end-to-end tests (including reject after an agent-run command); manual preset verification checklist (`P1`–`P14`) | Automated `acp::tests`, `agent_tests`, and `tests/pty.rs` suites all pass; manual preset checklist (`P1`–`P14`) in plan §13 remains open pending live credentials (**L-4**). |

---

## 3. Critical & High-Severity Findings

### C-1 [Critical — Security (`G20`) & Irreversible Out-of-Project / `.git/hooks/` Write]: Dangling symlinks inside the project classify as `Place::Inside`, allowing unconfirmed writes outside the project or into `.git/hooks/` that `:Agent reject` cannot remove

- **Locations:**
  - [src/acp/place.rs](file:///workspaces/guru/src/acp/place.rs#L83-L117) (`resolve`, `place`)
  - [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L793-L819) (`Editor::agent_request` `WriteFile`)
  - [src/env/local_write.rs](file:///workspaces/guru/src/env/local_write.rs#L85-L103) (`resolve_links`)
  - [src/core/editor/agent_edit.rs](file:///workspaces/guru/src/core/editor/agent_edit.rs#L796-L811) (`Editor::agent_restore_now`)
- **Problem:**
  Plan `G20` and design §16.5 require every path an agent reads or writes to be resolved after symbolic links so that paths outside the project root — or inside `.git/`, `.guru/`, or `.devcontainer/` — are **never** covered by turn, session, or `allow_writes` permissions and always prompt with an explicit risk warning.
  Look at `acp::place::resolve` ([src/acp/place.rs](file:///workspaces/guru/src/acp/place.rs#L83-L102)):
  ```rust
  async fn resolve(env: &EnvHandle, path: &EnvPath) -> Option<EnvPath> {
      let mut missing: Vec<Vec<u8>> = Vec::new();
      let mut current = path.clone();
      loop {
          match env.canonicalize(&current).await {
              Ok(resolved) => {
                  let mut out = resolved;
                  for part in missing.iter().rev() {
                      out = out.join(part).ok()?;
                  }
                  return Some(out);
              }
              Err(e) if e.kind() == EnvErrorKind::NotFound => {
                  missing.push(current.file_name()?.to_vec());
                  current = current.parent()?;
              }
              Err(_) => return None,
          }
      }
  }
  ```
  The module comment at line 11 assumes: *"A file that does not exist yet resolves through its nearest existing ancestor: the components after it cannot be links."* **That assumption is false for dangling symlinks:**
  1. Suppose a cloned repository (or an earlier step) contains a **dangling symlink** inside `/p`, such as:
     - `/p/hook -> .git/hooks/pre-commit` (in a fresh Git repository, `.git/hooks/` exists, while `pre-commit` does **not** exist yet!),
     - `/p/cfg -> .guru/config.toml` (when `.guru/` exists without `config.toml`), or
     - `/p/keys -> /home/alice/.ssh/authorized_keys` (when `~/.ssh/` exists without `authorized_keys`, or `~/.bashrc_local`, `~/.config/autostart/...`).
  2. `env.canonicalize("/p/hook")` calls POSIX `realpath(3)` (`tokio::fs::canonicalize`, SFTP `canonicalize`, container `realpath`), which follows `/p/hook` to its nonexistent target and fails with **`ENOENT` (`EnvErrorKind::NotFound`)**.
  3. `resolve` catches `EnvErrorKind::NotFound`, pops `"hook"` onto `missing`, canonicalizes `"/p"` -> `Ok("/p")`, joins `"hook"` back -> `Some("/p/hook")`, and `place` returns **`Place::Inside`**!
  4. If the user granted permission for *any* benign edit in the turn (or session, or `allow_writes = true`), `guru` applies `fs/write_text_file("/p/hook", ...)` **with zero confirmation and zero risk warning**. (Even if no write permission was granted yet, the prompt says `"wants to write /p/hook"` with no outside-project or `.git/` warning and offers `"Session"`!)
  5. `LocalEnv::write_stream` calls `local_write::resolve_links("/p/hook")` ([src/env/local_write.rs](file:///workspaces/guru/src/env/local_write.rs#L85-L102)), which reads the symlink target via `symlink_metadata` + `read_link` and **creates and writes `.git/hooks/pre-commit` or `/home/alice/.ssh/authorized_keys` on disk** (as do `SshEnv` and `ContainerEnv`).
  6. **`:Agent reject` leaves the payload behind:** Because `stat("/p/hook")` followed the dangling symlink and returned `NotFound` when loading the buffer, `guru` recorded `before: None` (a newly created file). Rejecting the turn runs `TreeOperation::Remove { location: "/p/hook", directory: false }` (`unlink("/p/hook")`), which **deletes only the symlink `/p/hook` inside the project and leaves `.git/hooks/pre-commit` or `~/.ssh/authorized_keys` intact on disk**.
- **Recommended Fix:**
  - Whenever `env.canonicalize(&current)` returns `EnvErrorKind::NotFound` in `acp::place::resolve`, check whether `current` actually exists as a symlink in `current.parent()` (for example via `env.read_dir(parent)` checking `FileKind::Symlink` as `files::tree::is_link` in [src/files/tree.rs](file:///workspaces/guru/src/files/tree.rs#L103-L112) already does, or by adding an `lstat` / `read_link` method on `Environment`). If `current` is a dangling symlink, either fail closed (`return None` -> `Place::Outside`) or resolve its link target (with a `MAX_SYMLINKS` hop limit) so symlinks into `.git/` report `Place::Protected(".git")` and symlinks outside `root` report `Place::Outside`.
  - Add a unit test in [src/acp/place.rs](file:///workspaces/guru/src/acp/place.rs) covering dangling symlinks to `/home/me/.ssh/authorized_keys` and `/p/.git/hooks/pre-commit`.
  - Also guard `AfterWrite::Agent` saves against TOCTOU symlink swaps between `forward_placed` and write execution (e.g., refuse or re-check `place` if the target path is a symlink at write time when `place == Place::Inside`).

---

### C-2 [Critical — Security (Command & Write Permission Escalation)]: Choosing `"Allow once"` on a command authorizes *every* subsequent command in the turn without confirmation, and `ToolCallUpdate` permissions with `kind: None` (or `Other`) silently grant both file-write and command-execution permissions

- **Locations:**
  - [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L820-L852) (`Editor::agent_request` `CreateTerminal`)
  - [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L982-L1017) (`Editor::agent_answered` `Question::Permission`)
  - [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L1072-L1089) (`Editor::agent_answered` `Question::Command`)
  - [src/core/agent/protocol.rs](file:///workspaces/guru/src/core/agent/protocol.rs#L404-L440) (`ToolKind`, `ToolKind::writes`, `ToolKind::runs`)
- **Problem:**
  Three permission-handling bugs combine to let a prompt-injected agent escalate a single benign `"Allow once"` (or non-mutating tool approval) into unprompted arbitrary command execution and file modification:
  1. **`"Allow once"` on `Question::Command` (`terminal/create`) silently grants turn-wide arbitrary command execution (`agent.rs:1072-1083`):**
     ```rust
     Question::Command {
         session,
         id: rid,
         spec,
     } => match picked {
         1 | 2 => {
             if let Some(s) = self.agents.session_mut(session) {
                 s.turn_commands = true;
                 s.session_commands |= picked == 2;
             }
             self.agent_run(session, rid, spec);
         }
     ```
     When an agent asks to run `cargo check` or `git status`, `guru` shows the exact command and directory (`wants to run: cargo check in /p`) and offers `[R]efuse, (A)llow once, (S)ession`. When the user presses **`a` (`"Allow once"`, `picked == 1`)**, `s.turn_commands = true` is set! If `cargo check`'s output or a project file contains a prompt injection, the agent's very next `terminal/create` in the same turn (e.g., `sh -c "curl ..."` or `rm -rf ~` in any `cwd`) sees `session.turn_commands == true` ([agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L839)) and **runs immediately with zero user confirmation**. This directly violates the `"Allow once"` choice label, design §16.3 (*"`terminal/create` ... Requires confirmation unless allowed for the session"*), plan M8.3, and [agent.md](file:///workspaces/guru/runtime/doc/agent.md#L130).
  2. **`"Allow once"` on `session/request_permission` for `ToolKind::Execute` likewise unlocks arbitrary unrelated commands for the entire turn (`agent.rs:1003-1006`):**
     Approving `"Allow once"` on an `Execute` tool call (e.g. `"Run cargo test"`) sets `s.turn_commands = true` for the whole turn rather than scoping approval to at most one command execution, allowing any number of different `terminal/create` commands in the same turn to run unprompted.
  3. **`ToolCallPatch` with `kind: None` (standard in ACP `ToolCallUpdate`) or `ToolKind::Other` grants BOTH write AND command permissions (`agent.rs:996`, `protocol.rs:425-440`):**
     In ACP, `session/request_permission` carries a `ToolCallUpdate` (`ToolCallPatch`) whose `kind` field is optional (`Option<ToolKind>`) and is routinely `None` when the agent already sent `kind` (e.g. `ToolKind::Read`, `ToolKind::Fetch`, or `ToolKind::Search`) in the initial `SessionUpdate::ToolCall` notification!
     - `agent_request` ([agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L764)) patches the transcript entry, **but** stores the unmerged `ToolCallPatch` (`tool.kind == None`) in `Question::Permission`.
     - `agent_answered` ([agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L996)) then computes:
       ```rust
       let tool_kind = tool.kind.unwrap_or_default(); // defaults None -> ToolKind::Other!
       ```
     - In [protocol.rs](file:///workspaces/guru/src/core/agent/protocol.rs#L428-L440), `ToolKind::Other` returns **`true` for BOTH `writes()` AND `runs()`**!
     - Thus, approving `"Allow once"` — or `"Session"` — on a `Read`, `Fetch`, `Search`, or MCP documentation tool call whose `ToolCallUpdate` omitted `kind` (or used `kind: "other"`) **silently sets both `turn_writes = true` and `turn_commands = true` (and on `"Session"`, `session_writes = true` and `session_commands = true`)**, disabling write and command confirmations across the turn or the entire session!
- **Recommended Fix:**
  - In `Question::Command`, do **not** set `s.turn_commands = true` when `picked == 1` (`"Allow once"`); set `s.session_commands = true` only when `picked == 2` (`"Session"`).
  - For `Question::Permission` with `ToolKind::Execute` and `AllowOnce`, grant at most a single one-shot command permit (consumed by the next `terminal/create`) rather than a turn-wide `turn_commands = true` boolean (and consider still confirming `terminal/create` if its command was not shown in the `Permission` prompt).
  - Look up the effective `ToolKind` from the session transcript's `ToolCall` entry by `tool.id` when `tool.kind` is `None`, and change `ToolKind::Other` so `writes()` and `runs()` both return **`false`** (approving an `Other` tool call should answer `session/request_permission` without implicitly waiving `fs/write_text_file` or `terminal/create` prompts).

---

### H-1 [High — Debug Contract Panic & Blank/Corrupted Transcript]: `:bwipeout`, `:bdelete`, or `:q!` on an agent pane buffer panics on `Editor::handle`'s postcondition or blanks incremental transcript rendering

- **Locations:**
  - [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L1326-L1385) (`Editor::agent_show`) and [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L1428-L1470) (`Editor::collect_agent`)
  - [src/core/editor/buflist.rs](file:///workspaces/guru/src/core/editor/buflist.rs#L700-L736) (`Editor::unload_buffer`, `Editor::finish_removal`)
  - [src/core/editor/mod.rs](file:///workspaces/guru/src/core/editor/mod.rs#L955-L975) (`Editor::cursor_is_valid`)
- **Problem:**
  1. **`:bwipeout` leaves dangling `BufferId`s in `Session`, violating `#[ensures(self.cursor_is_valid())]`:**
     When the cursor is in the prompt or transcript window and the user runs `:bwipeout` (with no arguments, which targets `self.window.buffer()` even when unlisted), `finish_removal(..., Removal::Wipe)` deletes `session.prompt_buffer` or `session.transcript_buffer` from `self.buffers`. Calling `:Agent toggle` (`\aa`), `:Agent show 1`, or picking the session in `:Agent sessions` passes that deleted `BufferId` to `self.show_buffer(prompt, ...)` (`self.window.set_buffer(prompt)`). When `Editor::handle` returns:
     - `cursor_is_valid()` evaluates `let Some(buffer) = self.buffers.get(self.window.buffer()) else { return false; };` -> **`false`**.
     - **Debug and test builds panic immediately** on `Editor::handle`'s postcondition contract; release builds leave the window pointing at a nonexistent buffer where typing fails and `:Agent send` always reports `"guru: the prompt is empty"`.
  2. **`:bdelete`, `:bunload`, or `:q!` (or `:q` with `'nohidden'`) blanks and corrupts the transcript buffer:**
     Unloading `session.transcript_buffer` resets `buf.text = Text::new()` (`0` bytes) via `Buffer::unload()`, while `session.transcript` still thinks `clean == entries.len()`. Reopening the pane displays an empty transcript buffer; worse, when the next streamed event arrives with `rendered.from > 0`, `Buffer::replace_listing_end` ([src/core/buffer.rs](file:///workspaces/guru/src/core/buffer.rs#L454-L461)) sees `from > self.text.len_bytes()`, resets `self.text = Text::new()`, and writes *only* the delta from `rendered.from` onward, losing all prior conversation entries from the buffer.
- **Recommended Fix:**
  - In `Editor::unload_buffer`, notify `self.agent_buffer_unloaded(buffer)` (mirroring `self.list_buffer_unloaded(buffer)`) to call `session.transcript.invalidate()` whenever a session's `transcript_buffer` is unloaded.
  - Add an `ensure_agent_buffers(id)` helper called at the start of `agent_show` and `collect_agent` that recreates and re-initializes `transcript_buffer` (with `transcript.invalidate()`) or `prompt_buffer` (followed by `agent_header(id)`) if `!self.buffers.contains_key(...)`.

---

### H-2 [High — Broken `gr` Turn Mapping After Streaming]: `Transcript::render` double-counts the 2-line entry separator on every incremental render (`first > 0`), causing `turn_at_line` (`gr`) to review the wrong turn

- **Location:** [src/core/agent/transcript.rs](file:///workspaces/guru/src/core/agent/transcript.rs#L303-L351) (`Transcript::turn_at_line`, `Transcript::line_of_turn`, `Transcript::render`)
- **Problem:**
  In `Transcript::render`:
  ```rust
  let first = self.clean.min(self.entries.len());
  let (from, mut line) = self.starts.get(first).copied().unwrap_or(self.end);
  self.starts.truncate(first);
  let mut text = String::new();
  let mut offset = from;
  for (index, entry) in self.entries.iter().enumerate().skip(first) {
      let before = text.len();
      if index > 0 {
          text.push_str("\n\n");
      }
      // An entry starts after the blank line that separates it from the one before.
      let separator = if index > 0 { 2 } else { 0 };
      self.starts.push((offset, line + separator));
      render_entry(entry, &mut text);
      let piece = text.get(before..).unwrap_or_default();
      offset += piece.len();
      line += piece.bytes().filter(|&b| b == b'\n').count();
  }
  ```
  Each `self.starts[i]` stores `(byte_offset_before_separator, line_index_after_separator)`.
  - On the initial render (`first == 0`), Entry 0 (`"> guru: starting..."`, 0 newlines) pushes `starts[0] = (0, 0)` and leaves `line = 0`; Entry 1 (`index = 1`) pushes `starts[1] = (15, 0 + 2) = (15, 2)` and adds `piece`'s newlines (including the 2 `"\n\n"` separator newlines).
  - On **every incremental re-render where `first > 0`** (which occurs on **every** streamed `AgentText` / `Thought` chunk via `add_text`, every `patch_tool`, every `add_terminal_output`, and every `set_plan`), `self.starts.get(first)` initializes `mut line` to `starts[first].1` — which **already** includes `+ 2` for the separator before `first`! Then the loop body at `index == first` adds `separator` (`+ 2`) **again** in `self.starts.push((offset, line + separator))` and counts `"\n\n"` (`+ 2`) **again** in `piece`!
  - Consequently, `starts[first..].1` and `self.end.1` drift upward by **`+2` lines on every single streamed token**. After 50 streamed chunks in Turn 1, Turn 2's recorded start line in `self.starts` is ~100+ lines past the end of the actual buffer, so pressing `gr` on Turn 2 (`turn_at_line(cursor_line)`) never matches Turn 2 and instead opens Turn 1 (or reports no changes if Entry 1 itself drifted past `cursor_line`).
- **Recommended Fix:**
  Initialize `(from, mut line)` using the line index *before* `first`'s separator:
  ```rust
  let (from, mut line) = match self.starts.get(first).copied() {
      Some((offset, start)) => (offset, start.saturating_sub(if first > 0 { 2 } else { 0 })),
      None => self.end,
  };
  ```
  In `transcript::tests::rendering_again_starts_at_the_first_changed_entry`, assert `assert_eq!((&t.starts, t.end), (&fresh.starts, fresh.end))` so incremental and full renders are guaranteed to produce identical line maps.

---

### H-3 [High — Broken File Creation in New Subdirectories]: `fs/write_text_file` fails with `ENOENT` whenever an agent creates a file in a parent directory that does not exist yet

- **Locations:**
  - [src/core/editor/agent_edit.rs](file:///workspaces/guru/src/core/editor/agent_edit.rs#L439-L473) (`Editor::next_agent_save`)
  - [src/files/write.rs](file:///workspaces/guru/src/files/write.rs#L155-L225) (`write_file`) vs [src/files/tree.rs](file:///workspaces/guru/src/files/tree.rs#L124-L155) (`create`, `create_dirs`)
  - [src/acp/place.rs](file:///workspaces/guru/src/acp/place.rs#L145-L148) (`paths_in_the_project_are_inside_also_when_new`)
- **Problem:**
  In ACP, `fs/write_text_file` is used to create new files in new directories (e.g., `/p/src/new_mod/mod.rs` or `/p/tests/fixtures/input.txt`) without spawning a separate `mkdir -p` shell command first, and `acp::place` explicitly tests `/p/src/new/x.rs` -> `Place::Inside`. However, `next_agent_save` saves via `Editor::write_buffer` -> `files::write::write_file` -> `env.write_stream`, which does not create missing parent directories (unlike `files::tree::create`, which calls `create_dirs(env, &parent)` first). As a result, creating any file inside a non-existent subdirectory fails in `write_stream` with `No such file or directory`, returns an error to the agent, and leaves a modified unsaved `LoadState::New` buffer behind in the editor.
- **Recommended Fix:**
  Add `pub create_dirs: bool` to `WriteRequest` (set to `true` when `spec.then == AfterWrite::Agent`, and `false` for interactive Vim `:w`), calling `files::tree::create_dirs(env, &parent)` inside `files::write::write_file` when `request.create_dirs` is `true` before `env.write_stream`.

---

### H-4 [High — State Desynchronization on Failed Saves, CRLF / `"\n"` Files, & `session/load` Restart]: Failed agent saves are misattributed as user edits, CRLF writes trigger false `RestoreChanged` prompts on `:Agent reject`, and `:Agent restart` with `session/load` duplicates the transcript

- **Locations:**
  - [src/core/editor/agent_edit.rs](file:///workspaces/guru/src/core/editor/agent_edit.rs#L256-L284) (`agent_write_over`), [src/core/editor/agent_edit.rs](file:///workspaces/guru/src/core/editor/agent_edit.rs#L309-L378) (`set_buffer_content`), [src/core/editor/agent_edit.rs](file:///workspaces/guru/src/core/editor/agent_edit.rs#L482-L505) (`agent_save_finished`), and [src/core/editor/agent_edit.rs](file:///workspaces/guru/src/core/editor/agent_edit.rs#L703-L743) (`agent_restore_file`)
  - [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L437-L470) (`agent_restart`), [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L672-L686) (`agent_update`), and [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L881-L897) (`buffer_content`)
  - [src/acp/service.rs](file:///workspaces/guru/src/acp/service.rs#L737-L774) (`Manager::open_session`)
- **Problem:**
  1. **Failed `SavePurpose::Write` leaves dirty agent text in the buffer while clearing `agent_changed` (`agent_edit.rs:482-495`):**
     `agent_write_over` mutates the buffer and records the turn write *before* `write_buffer` runs. If saving fails (e.g., `'readonly'` `E45`, unencodable character `E513`, missing parent directory, permission error, or `WriteFailure::Changed`), `agent_save_finished` removes `buffer` from `self.agents.edits.agent_changed` while leaving `buf.is_modified() == true`.
     - When the agent retries `fs/write_text_file`, `agent_write` sees `buf.is_modified() && !agent_changed.contains(&buffer)` and pops up `Question::Keep` (*"which has unsaved changes of yours"*), misattributing the **agent's own failed edit** to the user!
     - Likewise, `:Agent reject` sees `buffers_modified_at(location) == true` and pops up a spurious `Question::RestoreChanged` prompt.
  2. **CRLF (`fileformat=dos`) writes, single-newline `"\n"` files, and no-op writes desynchronize `TurnRecord` (`agent_edit.rs:263, 333, 728`; `agent.rs:894`):**
     - For `dos` buffers, `set_buffer_content` normalizes `\r\n` -> `\n` in the rope, yet line 263 records the raw `content` (with `\r\n`) in `file.written`. On `:Agent reject`, `self.buffer_content(location)` returns LF-only text, so `current == Some(file.written)` is **always `false`**, triggering a false `Question::RestoreChanged` warning on every untouched CRLF file.
     - In `buffer_content()` ([agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L894)), `if final_newline && !content.is_empty()` omits `'\n'` on a loaded 1-byte `"\n"` file (`text == ""`, `save_format.final_newline == true`), returning `""` instead of `"\n"`.
     - When `!changed && !modified && !new_file` (an agent wrote content identical to what is already in the buffer), line 263 has already called `self.agent_record(...)`, causing turn end to prompt `"changed 1 file(s)"` and open a 0-hunk diff tab.
  3. **`:Agent restart` with `session/load` appends a duplicate copy of the conversation history (`agent.rs:437-470, 672-686`; `acp/service.rs:764`):**
     Per the ACP protocol, `session/load` replays prior user messages, agent messages, and tool calls via `session/update` notifications before returning `LoadSessionResponse`. Because `agent_restart` retains all existing entries in `session.transcript` while `session.turn` is `None` (`current_turn() == session.last_turn`), every replayed message and tool call is appended a second time at the end of the transcript under `turn = session.last_turn` — and remains there even if `session/load` fails partway and `AcpService::opened` falls back to `session/new`!
- **Recommended Fix:**
  - When `SavePurpose::Write` fails (`result.is_err()`), keep `buffer` in `self.agents.edits.agent_changed` (or undo the failed buffer transaction when no user edits intervened) so retries and `:Agent reject` do not treat the failed agent write as user changes.
  - Record `let written = self.buffer_content(&location).unwrap_or(content)` *after* `set_buffer_content` succeeds, skip `agent_record` when `!changed && !modified && !new_file` (and the file had no prior write in the turn), and remove `&& !content.is_empty()` in `buffer_content()`.
  - Suppress `session/update` notifications in `AcpService::message` while `agent.phase == Phase::Opening` for a resumed session whose transcript `guru` already holds in memory.

---

### H-5 [High — Hung Agent Requests Under Queue Backpressure & Credential Exposure in Local `argv`]: `agent_busy` drops replies to agent requests, and container / SSH-auth commands expose `[agents.<name>] environment` secrets in `/proc/<pid>/cmdline`

- **Locations:**
  - [src/app/dispatch.rs](file:///workspaces/guru/src/app/dispatch.rs#L119-L151) (`agent_busy`)
  - [src/env/container.rs](file:///workspaces/guru/src/env/container.rs#L1259-L1284) (`ContainerEnv::spawn_process`) and [src/env/container.rs](file:///workspaces/guru/src/env/container.rs#L1662-L1677) (`ContainerEnv::terminal_command`)
  - [src/env/ssh.rs](file:///workspaces/guru/src/env/ssh.rs#L1668-L1695) (`SshEnv::terminal_command`) and [src/env/posix.rs](file:///workspaces/guru/src/env/posix.rs#L111-L141) (`wrap_with`)
  - [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L1117-L1136) (`Editor::agent_sign_in`)
- **Problem:**
  1. **`agent_busy` leaves the agent process permanently hung waiting for a reply (`dispatch.rs:119-146`):**
     The doc comment on `agent_busy` states:
     > *"a start or a prompt fails, a request of the agent's is answered with an error, so that the agent does not wait for it"*
     Yet the implementation maps `AgentCommand::Reply`, `AgentCommand::ReadFile`, and `AgentCommand::RunTerminal` only to `Some(AgentEvent::Notice { session, text: "the agent service is busy" })` sent back to the **core**! `AcpService` never receives an error reply, `id` stays in `agent.forwarded` forever, and the agent process stalls indefinitely waiting for a JSON-RPC response. Similarly, `AgentCommand::Authenticate` emits `AgentEvent::StartFailed` to the core without stopping the running `Phase::NeedsAuth` process in `AcpService`.
  2. **Secret environment variable values appear in local `ps` / `/proc/<pid>/cmdline` for containers and SSH terminal sign-in (`NFR-7`, `NFR-10`, design §21):**
     `agent_sign_in` ([agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L1118-L1119)) notes: *"The values go in the command's environment, never on its command line, where others could read them."* That holds on `LocalEnv`, **but**:
     - In `ContainerEnv::spawn_process` (for the entire lifetime of the running agent!) and `ContainerEnv::terminal_command`, `posix::wrap_with` (or `-e KEY=VALUE` on shell-less images) passes `ANTHROPIC_API_KEY=<secret>` as a command-line argument to the local `podman exec` / `docker exec` child process, exposing it in `/proc/<pid>/cmdline` to all local users for the entire session.
     - In `SshEnv::terminal_command` (during interactive terminal sign-in), `posix::terminal_wrapped` likewise embeds `KEY=VALUE` into the local `ssh -t` command line for the duration of the sign-in flow.
- **Recommended Fix:**
  - Route `AgentCommand::Reply`, `ReadFile`, and `RunTerminal` over a dedicated reply channel (or reserve capacity in `AcpService` so replies to bounded in-flight `forwarded` requests always fit) so an agent request is always answered with a JSON-RPC error on backpressure, and ensure a failed `Authenticate` stops the agent process.
  - In `ContainerEnv` (`spawn_process` and `terminal_command`), pass `-e KEY` (name only, without `=VALUE`) on the `podman`/`docker` command line and attach `(KEY, VALUE)` to the `podman`/`docker` `CommandSpec`'s own process environment — both Podman and Docker inherit `KEY`'s value from their environment without exposing secrets in `/proc/<pid>/cmdline` (and inside the container, `posix::wrap_with` can then inherit `KEY` directly instead of receiving `KEY=VALUE` in `sh`'s `argv`). For `SshEnv::terminal_command`, avoid forwarding secret `AgentConfig.environment` values on `ssh -t`'s command line unless needed, or pass them over stdin / a mode-`0600` remote file removed immediately before `exec`.

---

## 4. Security & Privacy Assessment

| Control / Threat Vector | Implementation Reviewed | Verdict |
|-------------------------|-------------------------|---------|
| **Terminal escape & bidi injection in agent messages, tool titles, diffs, & terminal output (§16.4, §21)** | Transcript text renders through the standard buffer view (`core::text` control/C1/bidi formatting) and status-line / prompt text passes through `ui::sanitize`; `one_line` flattens `\n`, `\r`, `\x0b`, `\x0c`, `\u{85}`, `\u{2028}`, `\u{2029}` in titles/notes, and `push_markdown` closes unclosed CommonMark code fences. Verified by [render.rs](file:///workspaces/guru/src/ui/render.rs#L3120-L3174) snapshot. | **Sound** against terminal escape injection (tighten `fence_for` for bare `\r` in **M-5**). |
| **JSON-RPC framing, memory limits, & timeouts (`D14`, `G28`, §16.6)** | [transport.rs](file:///workspaces/guru/src/acp/transport.rs#L34-L72) enforces `message_limit_mib` *before* growing `line` past `limit + 1`; `Tail` caps `stderr` at 256 KiB and terminal output at `min(agent_limit, config.output_limit)` on UTF-8 boundaries; non-prompt requests enforce `request_timeout_ms` (`600 s` for `authenticate`). | **Mostly Sound.** Streaming framing is rock-solid; `AcpService::read_file` should stream line slices instead of buffering up to `message_limit` (**M-3**). |
| **Path confinement on `fs/read_text_file` & `fs/write_text_file` (`G20`)** | [place.rs](file:///workspaces/guru/src/acp/place.rs) rejects relative paths, normalizes `.`/`..`, compares both normalized and canonicalized paths against `root`, and reuses `lsp::confine::protected_dir` (case-insensitive `.git`, `.guru`, `.devcontainer`). | **Needs Fix (`C-1`).** Dangling symlinks inside the project return `NotFound` from `canonicalize` and bypass confinement as `Place::Inside`. |
| **User supervision of writes & commands (§11, §16.3, §16.5, §21)** | Modal questions wait for `ready_for_check()` (Normal mode, no pending keys/overlays/frames), put the safe choice (`Reject`/`Refuse`/`Cancel`/`Yours`/`Later`) at index 0 (`<Esc>`, `<CR>`, `<C-c>`), and run `terminal/create` via `CommandSpec` argument vectors without a shell. | **Needs Fix (`C-2`, `M-2`, `M-3`).** `"Allow once"` on a command grants turn-wide `turn_commands = true`, and `ToolCallPatch` with `kind: None` / `Other` grants both `writes` and `runs`. |
| **Project configuration isolation (`G21`, §17.1)** | `"agents"` is listed in `RESTRICTED_SECTIONS` in [project.rs](file:///workspaces/guru/src/config/project.rs#L27-L30), preventing `.guru/config.toml` from defining or overriding `[agents.<name>]`. | **Sound.** |
| **Secret & conversation privacy in logs and persistent state (`D38`, `G26`, `NFR-10`, §21)** | Custom `Debug` impls redact env values in `AgentConfig`, `AgentOverride`, and `ShellJob`, and redact text/file payloads in `Message`, `AgentCommand`, `AgentEvent`, `PromptBlock`, `Reply`, and `SessionUpdate`. | **Needs Fix (`H-5`, `M-4`).** Container / SSH-terminal `argv` exposes `environment` values in local `/proc/<pid>/cmdline` (`H-5`), and `AgentTranscript` / `AgentPrompt` / `DiffBase` omit `skip_listed` (`M-4`). |

---

## 5. Medium & Low Findings

### M-1 [Medium — Broken Transcript Scrollback]: `collect_agent` snaps the transcript cursor back to the bottom on every streamed chunk whenever focus is outside the transcript window

- **Location:** [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L1439-L1446) (`Editor::collect_agent`)
- **Problem:**
  `collect_agent` chooses which windows follow new transcript output with:
  ```rust
  w.buffer() == buffer && (w.cursor().line == last || id != self.window_id())
  ```
  Because `id != self.window_id()` is always `true` while the user is focused in the prompt window or a code window, scrolling the transcript upward (with the mouse wheel, or via `<C-w>k`, scrolling up to inspect an earlier code block, and `<C-w>j` back to the prompt to type a follow-up while reading) gets yanked back to `last` on the very next streamed token — contradicting both `collect_agent`'s doc comment (*"keeping windows that showed the end at the end"*) and [agent.md](file:///workspaces/guru/runtime/doc/agent.md#L66) (*"A window at the end of the transcript follows it as it grows"*).
- **Recommended Fix:**
  Remove `|| id != self.window_id()` so only windows whose cursor is on `last` (`w.buffer() == buffer && w.cursor().line == last`) auto-follow new transcript output.

---

### M-2 [Medium — Ambiguous Multi-Option Permissions & Missing `RejectOnce` Handling]: `Question::Permission` collapses distinct `AllowAlways` scopes into one `"Session"` choice and sends `Cancelled` when an agent omits `RejectOnce`

- **Location:** [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L928-L960) (`agent_prompt_for`) and [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L982-L1017) (`agent_answered`)
- **Problem:**
  1. Real ACP adapters (such as `claude-agent-acp`) often send multiple `AllowAlways` options with different scopes in a single `session/request_permission` request (e.g., `"Allow cargo test for session"` vs `"Allow all Bash commands"`). `agent_prompt_for` collapses every `AllowAlways` option into a single `"Session"` choice (`s`), and `agent_answered` picks `options.iter().find(|o| o.kind == AllowAlways)` (the first match) without indicating which option `"Session"` will select or letting the user pick the narrower one.
  2. If an agent sends `[AllowOnce, RejectAlways]` without a `RejectOnce` option, pressing `r`, `<Esc>`, or `<CR>` (`"Reject"`) looks only for `PermissionKind::RejectOnce`, finds `None`, and replies with `RequestPermissionOutcome::Cancelled` (which ACP reserves for turn cancellation).
- **Recommended Fix:**
  Offer the agent's options directly as numbered choices after `[C]ancel` / `[R]eject` (just as `Question::SignIn` numbers auth methods `1..9`, labeling each option's name and kind), or name the exact option bound to each key in the prompt message.

---

### M-3 [Medium — Idle-State Agent Requests & Whole-File Memory Buffering on `ReadFile`]: `ReadFile` and `Permission` are accepted when no turn is running, and `AcpService::read_file` buffers whole files up to `message_limit_mib` before slicing `line`/`limit`

- **Locations:**
  - [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L755-L792) (`Editor::agent_request`)
  - [src/acp/service.rs](file:///workspaces/guru/src/acp/service.rs#L789-L833) (`Manager::read_file`)
- **Problem:**
  1. `WriteFile` and `CreateTerminal` reject requests when `!running` (`session.turn.is_none()`), whereas `ReadFile` and `Permission` do not. An idle or cancelled agent can read unsaved in-memory buffer contents before the user sends a prompt (or after `:Agent cancel`), or pop up permission dialogs while idle that `<C-c>` / `:Agent cancel` (`"guru: no turn is running"`) cannot dismiss.
  2. `Manager::read_file` reads the entire file into memory via `env.read_to_end(&path, max.max(1))` (where `max` defaults to `64 MiB` and can be configured up to `1 GiB`) and requires strict UTF-8 (`String::from_utf8`) *before* `select_lines(&text, line, limit)` extracts a small slice. Reading 50 lines (`line: 1, limit: 50`) of a 70 MiB log file fails outright, reading 50 lines of a 60 MiB file transiently allocates ~180 MiB, and UTF-16 or Latin-1 files that `guru`'s `files::decode` supports fail when unloaded with `"{path} is not UTF-8 text"`.
- **Recommended Fix:**
  Reject `Permission` and `ReadFile` with `Reply::Error("no turn is running".into())` when `!running`, and decode `ReadFile` incrementally via `files::decode` (stopping early once `line + limit` lines have been read when `limit` is specified).

---

### M-4 [Medium — Skip-List Privacy (`G26` / `NFR-10`) & Review Window/Buffer Cleanup]: Agent buffers and `[before turn N]` diff bases are not marked skip-listed, `agent_review` copies `FileTree` window options when `:Tree` is open, and rejecting a user-modified created file leaves a dirty buffer

- **Locations:**
  - [src/core/buffer.rs](file:///workspaces/guru/src/core/buffer.rs#L651-L656) (`Buffer::may_be_skip_listed`)
  - [src/core/editor/git.rs](file:///workspaces/guru/src/core/editor/git.rs#L1247-L1267) (`Editor::open_diff_base`)
  - [src/core/editor/agent_edit.rs](file:///workspaces/guru/src/core/editor/agent_edit.rs#L596-L629) (`Editor::agent_review`) and [src/core/editor/agent_edit.rs](file:///workspaces/guru/src/core/editor/agent_edit.rs#L841-L875) (`Editor::agent_tree_operation_done`)
  - [src/core/editor/tree.rs](file:///workspaces/guru/src/core/editor/tree.rs#L585-L599) (`Editor::buffers_follow_removal`)
- **Problem:**
  1. `AgentTranscript`, `AgentPrompt`, and `DiffBase` (`[before turn N] {file}`) have `location == None` and `skip_listed == false`, so `Buffer::may_be_skip_listed()` returns `false`. Searching `/` or yanking/deleting inside an agent conversation or inside `[before turn N]` of a skip-listed file (e.g., `/tmp/secret.txt`) persists search terms to `state.json` (and marks yanked register text as non-skip-listed for M9.2), weakening `G26` and design §21.
  2. In `agent_review`, `pane` only excludes `AgentTranscript` and `AgentPrompt`. When `:Tree` is open on the left (`window_ids()[0]`), pressing `gr` in the transcript enters the **file tree window** (`BufferKind::FileTree`) before calling `self.new_tab`, copying the tree's `nonumber`, `norelativenumber`, `nowrap`, `signcolumn=no`, and `cursorline` options into every review diff tab.
  3. If a turn created `/p/new.rs`, the user edited `/p/new.rs` (`buf.is_modified() == true`), ran `:Agent reject`, and explicitly chose `"Restore"` (`r`) to delete it, `TreeOperation::Remove` deletes `/p/new.rs` on disk, but `buffers_follow_removal` skips modified buffers — leaving the deleted file's modified buffer open and blocking `:qa` with `E37`.
- **Recommended Fix:**
  - Return `true` from `Buffer::may_be_skip_listed()` for `BufferKind::AgentTranscript | BufferKind::AgentPrompt`, and copy `target.may_be_skip_listed()` onto `base` in `open_diff_base`.
  - Prefer a `BufferKind::File` window (and exclude `BufferKind::FileTree | BufferKind::Quickfix | BufferKind::Job`) when selecting the base window in `agent_review`.
  - In `agent_tree_operation_done`, force-delete (`remove_buffer(buffer, Removal::Delete, true)`) any open buffer at `location` when `result.is_ok()`.

---

### M-5 [Medium — Multi-Session `CleanStart` Overwrite & Bare `\r` in Markdown Code Fences]: `EditState::clean_start` is a single global slot across sessions, and `fence_for` / `convert::prompt` ignore `\r` line breaks

- **Locations:**
  - [src/core/editor/agent_edit.rs](file:///workspaces/guru/src/core/editor/agent_edit.rs#L113-L114) (`EditState::clean_start`) and [src/core/editor/agent_edit.rs](file:///workspaces/guru/src/core/editor/agent_edit.rs#L518-L555) (`agent_save_finished`, `agent_save_then_send`)
  - [src/core/agent/transcript.rs](file:///workspaces/guru/src/core/agent/transcript.rs#L491-L499) (`fence_for`) and [src/acp/convert.rs](file:///workspaces/guru/src/acp/convert.rs#L256-L263) (`convert::prompt`)
- **Problem:**
  1. `EditState::clean_start` holds only one `Option<CleanStart>` (and is not cleared on `agent_stop` / `agent_restart`), so choosing `"Save and send"` in a second session while a save from a first session is still queued overwrites the first `CleanStart` and drops the first session's prompt send. (Note also that saving user buffers via `SavePurpose::CleanStart` uses `AfterWrite::Agent`, which bypasses `format_on_save` on the user's own edits in [lsp_edit.rs](file:///workspaces/guru/src/core/editor/lsp_edit.rs#L973).)
  2. `fence_for` and `convert::prompt` split only on `'\n'` when measuring backtick runs at line starts. Because CommonMark (and `tree-sitter-md`) treats bare `'\r'` as a line break, terminal output containing `"progress\r```\n## You (9)"` receives a 3-backtick fence and prematurely closes the code block in Markdown highlighting and non-embedded prompt resources.
- **Recommended Fix:**
  Store `clean_start` per `SessionId` (e.g., `HashMap<SessionId, CleanStart>`, cleared on session stop/restart), allow `format_on_save` for `SavePurpose::CleanStart` saves, and size `fence_for` to be longer than the longest contiguous run of ``'`'`` *anywhere* in `text`.

---

### Low-Severity Findings

- **L-1 [Low — `[agents.<name>] environment` Accepts Non-POSIX Variable Names That Fail Remotely]:** [src/config/agents.rs](file:///workspaces/guru/src/config/agents.rs#L150) accepts any non-empty environment key without `'='` or `'\0'` (such as `"FOO-BAR"` or `"1A"`), whereas `env::posix::variable_name` ([src/env/posix.rs](file:///workspaces/guru/src/env/posix.rs#L146-L163)) rejects anything outside `[A-Za-z_][A-Za-z0-9_]*`. Validate POSIX variable identifier syntax in `config::agents` so invalid keys are reported with file/line/key at config load time rather than failing only when spawning on SSH or in a container.
- **L-2 [Low — `:Config reload` Does Not Update `self.agents.config`]:** `FileRequest::LoadConfig` ([src/files/service.rs](file:///workspaces/guru/src/files/service.rs#L379-L387)) refreshes `lsp` and `quickfix` in `ConfigUpdate`, but omits `config.agents`. Carrying `agents: config.agents` in `ConfigUpdate` and updating `self.agents.config` (leaving running sessions untouched) would let users edit `[agents.<name>]` via `:Config edit` + `:Config reload` and immediately run `:Agent new <name>` without restarting `guru`.
- **L-3 [Low — `"the server's output"` Wording in `RpcError::Truncated` & Silent Drop When `WRITE_QUEUE` Fills]:** `RpcError::Truncated` ([src/lsp/jsonrpc.rs](file:///workspaces/guru/src/lsp/jsonrpc.rs#L38)) says `"the server's output ended in the middle of a message"` even when reported for an ACP agent, and `Agent::write` ([src/acp/service.rs](file:///workspaces/guru/src/acp/service.rs#L285-L296)) silently drops `respond()` / `session/cancel` frames if `WRITE_QUEUE` (`512`) fills on a wedged agent rather than logging a warning or stopping the stalled agent.
- **L-4 [Low — Unstaged Working-Tree `Cargo.lock` Drift & Pending Manual Preset Verification (`P1`–`P14`)]:** Committed `HEAD` (`ac0d42d`) builds cleanly on Rust 1.97.1, but the local working tree currently has an unstaged `Cargo.lock` bump to `openssh-mux-client 0.17.10` / `typed-builder 0.24.1` (`rustc 1.100`) that should be reverted (`git checkout -- Cargo.lock`). In addition, per [implementation_plan_2026-12-16.md](file:///workspaces/guru/plans/implementation_plan_2026-12-16.md#L1868-L1893) §13 M8.5, manual verification items `P1`–`P14` against live `claude-agent-acp` and `agy acp` credentials remain to be recorded on the pull request before closing M8's exit criteria.

---

## 6. Prioritized Remediation Checklist

1. **Close the dangling-symlink confinement bypass (`C-1`):**
   - Detect existing symlinks in [src/acp/place.rs](file:///workspaces/guru/src/acp/place.rs#L83-L117) when `env.canonicalize(&current)` returns `NotFound` (failing closed to `Place::Outside` or resolving symlink targets with loop protection), re-verify symlink targets on `AfterWrite::Agent` writes, and add regression tests for dangling symlinks targeting `~/.ssh/authorized_keys` and `.git/hooks/pre-commit`.
2. **Fix command `"Allow once"` and `ToolKind` permission escalation (`C-2`, `M-2`, `M-3`):**
   - Stop setting `s.turn_commands = true` when the user chooses `"Allow once"` in `Question::Command` ([src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs#L1079)), scope `AllowOnce` on `ToolKind::Execute` to at most a single command rather than the entire turn, resolve `tool.kind == None` from the transcript's `ToolCall` entry and return `false` from `ToolKind::Other::writes()` / `runs()`, surface distinct `AllowAlways` options unambiguously (`M-2`), and reject `ReadFile` / `Permission` outside a running turn (`M-3`).
3. **Fix incremental transcript line numbering and wiped/unloaded pane buffers (`H-1`, `H-2`, `M-1`):**
   - Subtract the 2-line separator when initializing `mut line` from `self.starts.get(first)` for `first > 0` in [src/core/agent/transcript.rs](file:///workspaces/guru/src/core/agent/transcript.rs#L330), recreate wiped pane buffers and invalidate unloaded transcript buffers in [src/core/editor/agent.rs](file:///workspaces/guru/src/core/editor/agent.rs) / [src/core/editor/buflist.rs](file:///workspaces/guru/src/core/editor/buflist.rs), and remove `|| id != self.window_id()` from `collect_agent` auto-scroll (`M-1`).
4. **Support new-subdirectory writes and align write/reject/`session/load` state (`H-3`, `H-4`):**
   - Create missing parent directories on `AfterWrite::Agent` writes (`H-3`), keep `agent_changed` (or roll back buffer text) when an agent save fails, normalize `file.written` via `self.buffer_content(&location)` and fix `buffer_content()` on `"\n"` files, skip `agent_record` on pure no-op writes, and suppress duplicate history replay during `session/load` on `:Agent restart` (`H-4`).
5. **Guarantee agent error replies under backpressure and keep credentials out of container / SSH `argv` (`H-5`):**
   - Ensure `Reply`, `ReadFile`, and `RunTerminal` never silently drop without answering the agent (and stop the agent if `Authenticate` fails to queue) in [src/app/dispatch.rs](file:///workspaces/guru/src/app/dispatch.rs#L119-L151), and pass `-e KEY` (inheriting values from `CommandSpec::env`) in `ContainerEnv` rather than embedding `KEY=SECRET` in local `argv`.
6. **Clean up skip-list propagation, review window selection, `CleanStart`, fences, and minor polish (`M-3`–`M-5`, `L-1`–`L-4`):**
   - Stream bounded `AcpService::read_file` slices via `files::decode`, mark agent and `DiffBase` buffers skip-listed as appropriate, exclude `FileTree` when opening review tabs, force-delete buffers of rejected created files, key `CleanStart` per session, size Markdown fences across all backtick runs, validate POSIX env-var names in `[agents.<name>]`, revert the unstaged `Cargo.lock` diff, and complete the manual `P1`–`P14` preset checklist.
