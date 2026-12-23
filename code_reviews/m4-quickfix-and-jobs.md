# Code Review: Milestone M4 — Quickfix and Jobs

- **Changes Reviewed:** Working-tree implementation of M4 (`Quickfix and jobs`) on branch `m4-quickfix-and-jobs` atop base commit `3a3cc67e6de58fe7417466f0fbdea8b3d76db64de1273441cecc6160f7ffcdef` (44 modified files + 7 new files = 51 files)
- **Reference Specifications:**
  - [implementation_plan_2026-12-16.md](file:///workspaces/vied/plans/implementation_plan_2026-12-16.md) (§8 Phases M4.1–M4.3, §17 D30/G6/G7/G28)
  - [initial_design_2026-12-13.md](file:///workspaces/vied/designs/initial_design_2026-12-13.md) (§7.2, §7.5–§7.6, §10.5, §14.2, §15, §17.2)
  - [AGENTS.md](file:///workspaces/vied/AGENTS.md) and [rust-instructions.md](file:///workspaces/vied/rust-instructions.md)

---

## 1. Executive Summary

Milestone M4 implements quickfix and per-window location lists (`core::quickfix`), Perl-syntax regular expression error formats with optional multi-line continuation patterns (`core::quickfix::format`, `[grep]` and `[make]` in `config`), streaming background jobs (`app::jobs::BackgroundJobs`, `:grep`, `:grepadd`, `:make`, `:lgrep`, `:lgrepadd`, `:lmake`, and `:Job list|stop|view`), composable suspended execution frames (`:global`, `:normal`, and `:cdo`/`:cfdo`/`:ldo`/`:lfdo` running inside one another while awaiting files, writes, prompts, shell commands, or jobs), Vim-compatible `"Press ENTER"` queued-key handling, and picker integration (`:Pick quickfix` and `<C-q>` export).

The implementation adheres cleanly to `vied`'s architecture: `core::quickfix` is pure and invariant-guarded; [layering.rs](file:///workspaces/vied/tests/layering.rs) and [error_types.rs](file:///workspaces/vied/tests/error_types.rs) pass with `QuickfixError` and `FormatError` rolled up into `vied::Error`; and the workspace builds with **zero warnings**, **zero `unsafe` blocks**, **zero `.unwrap()` / `.expect()` in production code**, 1,045 passing unit tests, 132 passing doctests, 40 new Vim 9.1 differential quickfix/location-list cases in [quickfix.toml](file:///workspaces/vied/tests/editing/quickfix.toml), 8 new Vim 9.1 differential shell-in-`:g`/`:normal` cases, and 22 passing PTY integration tests.

Line-by-line review of all 51 changed and added files uncovered **1 Critical**, **4 High**, **6 Medium**, and **4 Low** issues that should be resolved before considering M4 production-hardened:

1. **Data Destruction Risk & Permanent Input Freeze in `:cdo` / `:cfdo` (`C-1`):**
   - When `:cdo` jumps to an unread buffer and `FileLoaded` fails with `LoadFailureKind::Busy`, `load_failed` resets the buffer to `LoadState::NotLoaded`. Because `buffer_unread` treats `NotLoaded` as still loading while no retry `Effect::LoadFile` is queued, `list_runs` remains stuck in `RunPhase::Load` forever — **permanently freezing all user keyboard input (`holds_input() == true`)**.
   - When `FileLoaded` fails with `TooLarge`, `PermissionDenied`, `IsDirectory`, or `Other` (`LoadState::Failed`), `buffer_unread` returns `false` and **`:cdo` executes its command on the empty failed buffer**! A command like `:cdo 1s/^/header\n/ | w!` will **overwrite and destroy an unreadable >64 MiB `TooLarge` file on disk** with a 1-line buffer, instead of aborting `:cdo` on the failed jump as Vim's `ex_listdo()` does.
2. **Async Frame Desynchronization Across `|` Chains & Cross-File `:normal` (`H-1`):**
   - `Editor::run_ex` executes `|`-chained commands synchronously without pausing when an earlier command starts an async write (`:cfdo %s/old/new/g | update | bdelete` fails with `E89` — or with `bdelete!`, **discards unsaved edits and crash recovery before the write completes**), a waited `:grep`/`:make` job (`:normal :make | cnext`), or an async file load (`:cnext | s/a/b/`).
   - `normal_blocked()` omits `reading_window_file()` and `pending_write.is_some()`, and `FileLoaded`/`FileWritten` only call `resume_commands()` when `!list_runs.is_empty()`. Consequently, `:normal :grep needle<C-v><CR>x<CR>` (or `:normal :cnext<C-v><CR>x<CR>`) **fails whenever the target entry lies in an unloaded file**, running `x` on the empty `Loading` buffer before the file is read! `NormalRun` also executes remaining `run.rest` keys even after a waited `:grep` or filter fails.
3. **UI-Thread Stalls, Multi-Line UTF-8 Mojibake, & Delayed Kills in Streaming Jobs (`H-2`):**
   - `LineSender` buffers single lines without `\n` up to `job.limit` (64 MiB default; configurable up to 64 GiB) and sends them to `Editor::job_output` on the **UI thread** (e.g. `rg --vimgrep` without `--max-columns` matching `K` times on a 5 MiB minified JS line), stalling the UI on synchronous regex matching and triple buffer copies.
   - `LineSender` runs `String::from_utf8` across an entire 64 KiB multi-line `read()` batch at once (and slices raw bytes at `room` on `over_limit`), so a single non-UTF-8 byte or mid-codepoint `over_limit` cut transcodes **every line in that batch as ISO-8859-1**, corrupting UTF-8 filenames on neighboring lines.
   - `run_streaming` awaits `sender.finish().await` (`services.send().await`) *before* `child.kill().await`, delaying process-group termination if the bounded service channel is full.
4. **Picker Quickfix Export Corruption & Quickfix/Location-List Lifecycle Bugs (`H-3`, `H-4`):**
   - Pressing `<C-q>` inside `:Pick quickfix` doubles the `file|line|` prefix (`"a.rs|3| a.rs|3 col 5 error| msg"`), drops `col`, `end_line`, `end_col`, and `EntryKind`, and wipes `entry.text` on file-only (`line == 0`) entries; pressing `<C-s>`/`<C-v>`/`<C-t>` in `:Pick` from a quickfix window duplicates the `[Quickfix List]` window (`H-3`).
   - `:bdelete` (or `:close` / `<C-w>c` / `:only` under `:set nohidden`) permanently blanks `[Quickfix List]` across future `:copen` calls and wipes `[Job N]` output, while `<C-w>T` (`move_to_tab`) allocates a new `WindowId` without migrating `location_lists`, causing `tidy_lists()` to **destroy the moved window's location list and kill its running `:lgrep`/`:lmake` job** (`H-4`).

---

## 2. Verification & Plan Compliance Matrix

### 2.1 Mandatory Verification Commands ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §15)

| Check | Command | Result |
|-------|---------|--------|
| Formatting | `cargo fmt -- --check` | **PASS** |
| Clippy (`unwrap_used` & `expect_used` denied) | `cargo clippy --locked --all-targets --all-features -- -D warnings -D clippy::unwrap_used -D clippy::expect_used` | **PASS** (0 warnings) |
| Rustdoc build (`-D warnings`) | `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features` | **PASS** (0 warnings) |
| Documentation tests | `cargo test --locked --doc --all-features` | **PASS** (132 doctests) |
| Unit, Vim 9.1 differential, PTY, layering, error-type, CLI, file-change, & bench smoke tests | `cargo test --locked --all-targets --all-features` (and `--release --bench baseline`) | **PASS** for all M4 & crate suites (1,045 lib unit tests, 40 new Vim 9.1 quickfix differential cases + 8 shell-in-`:g`/`:normal` cases in `editing`, 22 `pty`, 20 `file_changes`, 7 `layering`, 2 `error_types`, 4 `cli`, `baseline` bench); **1 pre-existing sandbox failure** in [env_conformance.rs](file:///workspaces/vied/tests/env_conformance.rs#L153) (see note below) |
| Release-mode contract fallback suite | `cargo test --release --locked --test release_contracts` | **PASS** (7 tests) |
| Single `crossterm` version check | `cargo tree --locked --duplicates -e normal` | **PASS** (single `crossterm v0.29.0`) |
| Vulnerability audit | `cargo audit` / `cargo audit --no-fetch --stale` | **PASS against local DB** (0 vulnerabilities across 337 dependencies / 1,683 advisories; live fetch blocked by read-only sandbox — see note below) |
| `unsafe` & `#[allow]` audit | Repository-wide scan of `src/`, `tests/`, `benches/` | **PASS** (0 `unsafe` blocks; 0 new `#[allow]` attributes in M4) |

> **Environment / Sandbox Notes ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §15):**
> 1. `tests/env_conformance.rs::local_read_only_follows_the_users_write_access` ([env_conformance.rs](file:///workspaces/vied/tests/env_conformance.rs#L153)) failed (`left: true, right: false`) because the review sandbox runs as `uid 0` while bind-mounting `/etc/hosts` read-only (`EROFS`), whereas the M0 test expects `root` to have `W_OK` write permission on `/etc/hosts`. All 7 other `env_conformance` tests pass, and `env_conformance.rs` was not modified in M4.
> 2. Plain `cargo audit` cannot acquire `/root/.cargo/advisory-db.lock` in the read-only/no-network sandbox; running `cargo audit --no-fetch --stale` against a `/tmp` copy of `/root/.cargo/advisory-db` (1,683 advisories) scanned all 337 crate dependencies in `Cargo.lock` and reported **0 vulnerabilities**.

### 2.2 Milestone M4 Phase Coverage ([implementation_plan_2026-12-16.md](file:///workspaces/vied/plans/implementation_plan_2026-12-16.md) §8)

| Phase | Scope | Status & Review Assessment |
|-------|-------|----------------------------|
| **M4.1** | Quickfix & per-window location lists (stack of 10), `BufferKind::Quickfix` window & `qf.vim` highlighting, `<CR>`, `:copen`/`:cclose`/`:cwindow`, `:cn`/`:cp`/`:cnf`/`:cpf`/`:cfir`/`:cla`/`:cc`/`:clist`/`:col`/`:cnew`, `:cdo`/`:cfdo` & `:l*` equivalents, nested `:g`/`:normal`/`:cdo` frames | Faithful Vim 9.1 navigation verified by 40 differential cases in [quickfix.toml](file:///workspaces/vied/tests/editing/quickfix.toml). Issues in `:cdo` load-failure handling (**C-1**), `|`-chained async waits & cross-file `:normal` (**H-1**), `:bdelete`/`nohidden` unloading & `<C-w>T` location-list loss (**H-4**), external-change checks during frame waits (**M-3**), multi-tab cursor/scroll sync (**M-4**), and `\|` in filenames in `list_line_styles` (**M-5**). |
| **M4.2** | Perl-subset regex error formats (`file`, `line`, `col`, `end_line`, `end_col`, `type`, `message`), continuation patterns (`G7`), built-in `vimgrep`/`grep`/`gcc`/`rustc`/`go`/`python`/`typescript`, `[grep]` & `[make]` config | Clean validation reusing `core::search::Pattern` (with backtrack caps) and comprehensive tool-output fixture tests in [format.rs](file:///workspaces/vied/src/core/quickfix/format.rs); cross-section custom format name shadowing in [config/quickfix.rs](file:///workspaces/vied/src/config/quickfix.rs) (**M-6**). |
| **M4.3** | `:grep`/`:grepadd`/`:lgrep`/`:lgrepadd` (`grepprg`, `rg` -> `grep -rnI` fallback), `:make`/`:lmake` (`makeprg`), streaming `[Job N]` view, `<C-c>` & `:Job list\|stop\|view` (`G6`), byte limit (`G28`), `:Pick quickfix` & picker `<C-q>` | Process-group isolation and streaming architecture work end-to-end; issues in long-line UI stalls, batch UTF-8->Latin-1 corruption & pre-kill `finish().await` (**H-2**), `<C-q>` on `:Pick quickfix` & picker splits from `[Quickfix List]` (**H-3**), `grep_fallback` missing `-D skip` + operand counting + `rg --version` probe (**M-1**), `:grepadd` initial `found_valid` (**M-2**), shutdown task joins (**M-6**), and `:Job` `<Tab>` completion (**L-1**). |
| **Exit Criteria** | Built-in error formats parse real tool fixtures; cancelling a running job kills its process group and never blocks the UI | Verified by fixture tests in [format.rs](file:///workspaces/vied/src/core/quickfix/format.rs#L455-L727) and `stopping_a_background_job_kills_the_processes_it_started` in [app/jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L1026-L1054); harden `run_streaming` kill ordering (**H-2**) and `program_runs` cancellation (**M-1**). |

---

## 3. Critical & High-Severity Findings

### C-1 [Critical — Data Destruction Risk & Permanent Input Freeze]: `:cdo` / `:cfdo` freezes keyboard input permanently on `LoadFailureKind::Busy` and executes commands on empty `LoadState::Failed` buffers

- **Locations:**
  - [src/core/editor/quickfix.rs](file:///workspaces/vied/src/core/editor/quickfix.rs#L533-L561) (`Editor::go_to_entry` / `Editor::buffer_unread`)
  - [src/core/editor/quickfix.rs](file:///workspaces/vied/src/core/editor/quickfix.rs#L1002-L1072) (`Editor::list_run_waiting`, `Editor::continue_list_run`, `Editor::list_run_jump`)
  - [src/core/editor/mod.rs](file:///workspaces/vied/src/core/editor/mod.rs#L1401-L1416) (`ServiceMessage::FileLoaded`)
  - [src/core/editor/mod.rs](file:///workspaces/vied/src/core/editor/mod.rs#L1613-L1677) (`Editor::load_failed`)
  - [src/core/editor/files.rs](file:///workspaces/vied/src/core/editor/files.rs#L387-L392) (`Editor::write_buffer`)
- **Problem:**
  When `:cdo` / `:cfdo` / `:ldo` / `:lfdo` jumps to an entry whose target buffer has not been loaded yet, `list_run_jump` sets `run.phase = RunPhase::Load(buffer)`. If `ServiceMessage::FileLoaded` returns `Err(failure)`:
  1. **Permanent input deadlock on `LoadFailureKind::Busy`:**
     When `FILE_QUEUE` is full ([src/app/dispatch.rs](file:///workspaces/vied/src/app/dispatch.rs#L294-L310)), `load_failed` ([src/core/editor/mod.rs](file:///workspaces/vied/src/core/editor/mod.rs#L1657-L1661)) resets `buf.set_load_state(LoadState::NotLoaded)`. Then `ServiceMessage::FileLoaded` calls `self.resume_commands()` -> `continue_list_run()`, which checks:
     ```rust
     RunPhase::Load(buffer) => {
         if self.buffer_unread(buffer) {
             break;
         }
         self.set_run_phase(RunPhase::Command);
     }
     ```
     Because `buffer_unread` ([src/core/editor/quickfix.rs](file:///workspaces/vied/src/core/editor/quickfix.rs#L554-L561)) returns `true` for `LoadState::Loading { .. } | LoadState::NotLoaded`, `continue_list_run()` breaks out without retrying `Effect::LoadFile` or ending the run. `list_run_waiting()` and `holds_input()` remain **`true` forever**, trapping every subsequent keystroke (except `<C-c>`) and paste in `typeahead`.
  2. **Executing `:cdo` edits and writes on empty `LoadState::Failed` buffers (`TooLarge`, `PermissionDenied`, `IsDirectory`, `KeptChanging`, `Other`):**
     When a file fails to load for any other reason (for example, `:grep` matched a 100 MiB file exceeding `max_file_size_mib`, an unreadable `0000`-mode file, or a directory path matched by an error format), `load_failed` sets `buf.set_load_state(LoadState::Failed)` while leaving the buffer empty (`Text::new()`) and `modifiable == true`.
     - `buffer_unread(buffer)` returns **`false`** for `LoadState::Failed`, so `continue_list_run()` transitions to `RunPhase::Command` and **executes `:cdo`'s command on the empty failed buffer** (note `check_modifiable()` at [src/core/editor/mod.rs](file:///workspaces/vied/src/core/editor/mod.rs#L1260-L1280) also permits modifying `LoadState::Failed` buffers!).
     - If the `:cdo` command inserts text and force-writes (e.g. `:cfdo 1s/^/\/\/ Copyright\n/ | w!` or `:cdo %!fmt | w!`), `write_buffer` ([src/core/editor/files.rs](file:///workspaces/vied/src/core/editor/files.rs#L387-L392)) allows writing `LoadState::Failed` buffers when `force == true`, **clobbering and destroying the 100 MiB `TooLarge` file on disk with a 1-line buffer**!
     - In Vim (`ex_listdo()` / `qf_jump_edit_buffer()`), a file-read error fails the jump and terminates `:cdo` immediately without running `{cmd}` on that buffer.
  3. **Leaked `entry_position` (and `picked_position`) on `load_failed`:**
     `go_to_entry` sets `self.entry_position = Some(EntryPosition { buffer, ... })`, which is only taken in `file_loaded` (`Ok`), never cleared in `load_failed` (`Err`). If the buffer is later loaded successfully (e.g. `:e` after `Busy` or fixing permissions), `file_loaded` jumps the cursor to the stale quickfix entry and prints the stale `(N of M)` message.
- **Recommended Fix:**
  - Clear `self.entry_position.take_if(|p| p.buffer == buffer)` (and `self.picked_position.take_if(|(b, _)| *b == buffer)`) inside `load_failed`.
  - In `continue_list_run()`'s `RunPhase::Load(buffer)` arm, inspect `buf.load_state()`:
    - `LoadState::Loading { .. }` -> keep waiting (`break`);
    - `LoadState::Loaded | LoadState::New | LoadState::NoFile` -> proceed to `RunPhase::Command` (`NotFound` -> `LoadState::New` legitimately creates a new file, as in Vim);
    - `LoadState::Failed | LoadState::NotLoaded` (or missing buffer) -> abort the `:cdo` run (`self.end_list_run(); self.fail();`) without running `RunPhase::Command`, matching Vim's `ex_listdo()`.
  - Also reject `LoadState::Failed` in `check_modifiable()` (`"vied: \"{name}\" could not be read"`) unless explicitly reloaded or cleared, so failed reads cannot be accidentally edited and written over the original file.

---

### H-1 [High — Async Frame Desynchronization]: `run_ex` ignores async waits across `|`-chained commands, `:normal` fails on cross-file `:grep`/`:cnext` jumps, and `NormalRun` continues after failed waits

- **Locations:**
  - [src/core/editor/excmd.rs](file:///workspaces/vied/src/core/editor/excmd.rs#L170-L202) (`Editor::run_ex`)
  - [src/core/editor/global.rs](file:///workspaces/vied/src/core/editor/global.rs#L442-L493) (`Editor::run_normal_lines`)
  - [src/core/editor/global.rs](file:///workspaces/vied/src/core/editor/global.rs#L538-L558) (`command_waits`, `commands_hold_input`, `normal_blocked`)
  - [src/core/editor/mod.rs](file:///workspaces/vied/src/core/editor/mod.rs#L1405-L1429) and [src/core/editor/mod.rs](file:///workspaces/vied/src/core/editor/mod.rs#L1457-L1468) (`FileLoaded`, `FileWritten`, `JobDone`)
- **Problem:**
  1. **`run_ex` runs `|`-chained tail commands before async head commands complete:**
     `run_ex` loops through `|`-separated commands in a single call, returning early only on `confirm`, `!ok`, `prompt.is_some()`, or `clipboard_wait.is_some()`. It **does not pause `next`** when a command initiates an async write (`pending_write`), async buffer read (`reading_window_file()`), shell job (`shell_running()`), waited background job (`waiting_job`), or `:cdo` wait (`list_run_waiting()`):
     - **Data-loss hazard on `:cfdo %s/old/new/g | update | bdelete[!]`:** `update` queues `Effect::WriteFile` (buffer remains `is_modified() == true` until `FileWritten`), and `run_ex` immediately executes `| bdelete`, failing with `E89` — or with `bdelete!`, **unloading the modified buffer and deleting its crash-recovery data before the disk write has even happened**!
     - **Broken `|` chaining after `:grep` / `:make` / `:cnext`:** Because `GREP`, `MAKE`, and `LIST_JUMP` all set `TRLBAR`, `:normal :grep foo | cnext<C-v><CR><CR>` or `:g/pat/grep foo % | copen` runs `| cnext` / `| copen` immediately against the empty 0-entry list before `waiting_job` starts (`E42: No Errors`); `:g/pat/grep a % | grep b %` immediately kills job `a` with job `b`; and `:cnext | s/a/b/` jumping to an unloaded file runs `s/a/b/` immediately against the `Loading` buffer (`"is still being read"`).
  2. **`:normal :grep needle<C-v><CR>x<CR>` (and `:normal :cnext<C-v><CR>x<CR>`) fails whenever the jumped-to entry is in an unloaded file:**
     When a waited `:grep` or `:make` finishes (`JobDone`) and its first valid entry is in an unloaded file `other.c`, `job_done` -> `go_to_entry` opens `other.c` in `LoadState::Loading` (`Effect::LoadFile`, cursor pending in `entry_position`). `JobDone` immediately calls `self.resume_commands()`. Because `normal_blocked()` ([src/core/editor/global.rs](file:///workspaces/vied/src/core/editor/global.rs#L555-L557)) does **not** check `self.reading_window_file()` (or `self.pending_write.is_some()`), `run_normal_lines` immediately pops `run.rest` (`x`) and executes it against the unread `Loading` buffer, failing with `"vied: \".../other.c\" is still being read"` before `other.c` is loaded! Moreover, `FileLoaded` and `FileWritten` ([src/core/editor/mod.rs](file:///workspaces/vied/src/core/editor/mod.rs#L1408-L1427)) gate `self.resume_commands()` on `if !self.list_runs.is_empty()` instead of `if self.in_frame()`.
  3. **`NormalRun` executes remaining `run.rest` keys after a failed waited job or filter:**
     When a waited `:grep` fails to start (`JobDone { result: Err(...) }`) or a filter inside `:normal` fails (`over_limit`), `self.error(...)` sets `self.failed = true`, **but** `resume_commands()` -> `run_normal_lines()` -> `run_queued_now()` resets `self.failed = false` on entry and executes `run.rest` anyway (mutating text at the old cursor position after the failed command).
- **Recommended Fix:**
  - Include `self.reading_window_file() || self.pending_write.is_some()` in `normal_blocked()` and `command_waits()` (when `self.in_frame()`), and in `FileLoaded` / `FileWritten` call `self.resume_commands()` + `self.after_commands_resumed()` whenever `self.in_frame()` (or pending `|` continuation exists), not only when `!self.list_runs.is_empty()`.
  - Store pending `|`-chained `next: Option<String>` continuations on a small ex-continuation stack (mirroring `confirm.then`) whenever `execute_ex` leaves `self.command_waits() || self.reading_window_file() || self.pending_write.is_some() || self.in_frame()` waiting, resuming the continuation before outer frames once the wait finishes (and dropping it if `self.failed` or interrupted).
  - In `run_normal_lines`, if `self.failed` is `true` when resuming `run.rest`, clear `run.rest` (`self.failed = false`) so a failed waited command ends that line's `:normal` keys as documented.

---

### H-2 [High — UI Freeze, UTF-8 Batch Corruption, & Delayed Kill]: `LineSender` buffers up to `job.limit` single lines for UI-thread regex parsing, corrupts UTF-8 batches to Latin-1, and awaits channel backpressure before killing stopped jobs

- **Locations:**
  - [src/app/jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L176-L316) (`LineSender` and `run_streaming`)
  - [src/app/jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L429-L432) (`decode`)
  - [src/core/editor/jobs.rs](file:///workspaces/vied/src/core/editor/jobs.rs#L308-L329) (`Editor::job_output`)
  - [src/core/options/mod.rs](file:///workspaces/vied/src/core/options/mod.rs#L463-L465) (`GrepPrg` default)
- **Problem:**
  1. **Multi-megabyte single-line buffering & UI-thread regex stall (Mandatory Rule 10):**
     `LineSender::push` accumulates bytes in `self.pending` until `\n` or `job.limit` (64 MiB default; configurable up to 64 GiB via `MAX_OUTPUT_MIB`). Unlike `:Pick grep` ([src/picker/mod.rs](file:///workspaces/vied/src/picker/mod.rs#L736)), default `'grepprg'` (`rg --vimgrep --smart-case`) passes no `--max-columns` cap: matching a common identifier 10 times on a 5 MiB minified JS/JSON line streams ten 5 MiB lines (50 MiB) into `Editor::job_output` on the **main UI thread** (and `\r`-delimited progress output without `\n` buffers up to 64 MiB as a single line). `Editor::job_output` runs all `fancy-regex` error formats synchronously on the UI thread (where `go`'s `^\s*(?<file>[^:\s][^:\n]*\.go):(?<line>\d+)...` also backtracks across `.go` occurrences up to the 1M backtrack limit) and copies the text three times (`[Job N]`, `QuickfixList`, and `[Quickfix List]`).
  2. **Batch-wide UTF-8 -> ISO-8859-1 corruption & mid-codepoint `over_limit` slicing:**
     - `LineSender::push` passes an entire multi-line read buffer (up to 64 KiB, hundreds of lines) to `decode(bytes)`, which calls `String::from_utf8(bytes)` on the whole batch. If **one** line in that 64 KiB batch contains a single non-UTF-8 byte, `decode` falls back to ISO-8859-1 for **all** lines in the batch — mangling valid non-ASCII UTF-8 filenames on neighboring lines (`src/données.rs` -> `src/donnÃ©es.rs`) so quickfix entries point to nonexistent paths!
     - When `chunk.len() > room` ([src/app/jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L294-L297)), `chunk.get(..room)` slices at a raw byte offset `room`. If `room` splits a multi-byte UTF-8 character on the final line, `sender.finish()` fails `String::from_utf8` and corrupts the entire final line to Latin-1.
  3. **`child.kill().await` blocked behind bounded `services.send().await`:**
     At [src/app/jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L302-L307), `run_streaming` awaits `sender.finish().await` (which calls `services.send(...).await` on a 64-slot bounded channel without `cancel` selection) **before** calling `child.kill().await` when `end.stopped` or `end.over_limit` is true. If `services` is full while the UI is busy, killing the runaway or user-stopped process group is delayed behind channel backpressure.
- **Recommended Fix:**
  - Kill the child process group **immediately** when `end.stopped || end.over_limit` triggers, before flushing trailing `LineSender` bytes (and skip flushing partial un-terminated lines on `end.stopped`, or `select!` `services.send` against `cancel.cancelled()`).
  - Decode UTF-8 **per line** (not per 64 KiB multi-line batch), and when `over_limit` truncates `chunk` at `room`, back up `room` (by up to 3 bytes) if it splits an incomplete leading UTF-8 sequence.
  - Cap individual line length fed into `OutputParser::line` (e.g. `MAX_PARSE_LINE = 64 KiB`, mirroring `picker::MAX_RECORD`, treating longer lines as `Entry::text_only` or truncating parsed columns) so pathological multi-megabyte lines without `\n` never stall UI-thread regex matching.

---

### H-3 [High — Picker Quickfix Integration Bugs]: `<C-q>` inside `:Pick quickfix` doubles `file|line|` prefixes and loses entry metadata, and `:Pick` splits/tabs from `[Quickfix List]` duplicate the list window

- **Locations:**
  - [src/core/editor/picker.rs](file:///workspaces/vied/src/core/editor/picker.rs#L183-L263) (`Editor::quickfix_items` and `Editor::picker_exported`)
  - [src/core/editor/picker.rs](file:///workspaces/vied/src/core/editor/picker.rs#L510-L550) (`Editor::pick`)
  - [src/core/editor/tree.rs](file:///workspaces/vied/src/core/editor/tree.rs#L694-L725) (`Editor::window_for_opening`)
- **Problem:**
  1. **`<C-q>` in `:Pick quickfix` corrupts exported entries:**
     Filtering the quickfix list via `:Pick quickfix` and pressing `<C-q>` to narrow the quickfix list to matching entries fails in three ways:
     - `quickfix_items()` sets `item.text = entry.window_line(&file)` (e.g. `"src/main.rs|12 col 5 error| cannot find value"`) with `prefix = 0`, and stores `PickTarget::Entry { index, location, line: entry.line.checked_sub(1) }`.
     - In `picker_exported` ([src/core/editor/picker.rs](file:///workspaces/vied/src/core/editor/picker.rs#L220-L244)), `PickTarget::Entry` discards `col`, `end_line`, `end_col`, and `kind` (`EntryKind::Error`/`Warning`), and copies `item.text` verbatim into `Entry.text`, which `sync_list_buffer` then wraps with `window_line` a second time — rendering **`"src/main.rs|12| src/main.rs|12 col 5 error| cannot find value"`**!
     - If the original quickfix entry had `line == 0` (a file-level valid entry, where `checked_sub(1)` is `None`), `if line.is_some()` is `false` and **wipes `entry.text` to `""`**.
  2. **Picking from `:Pick` while focused in `[Quickfix List]` or `[Job N]` duplicates or clobbers the list window:**
     Note that `<C-q>` (`picker_exported` line 251), `:copen`, and `:Job view` all leave focus inside the 10-line `[Quickfix List]` / `[Job N]` window.
     - If the user opens `:Pick quickfix` from `[Quickfix List]` and presses **`<C-s>` (Split), `<C-v>` (VerticalSplit), or `<C-t>` (Tab)**: `window_for_opening(how)` only checks `self.in_tree_buffer()`, so it splits (or `new_tab` clones) the `[Quickfix List]` window itself! Because the newly created split/tab window **still displays `[Quickfix List]`** (`self.in_list_window() == true`), `go_to_entry` then calls `window_for_entry`, **leaving behind a duplicate `[Quickfix List]` window** and opening the entry elsewhere!
     - If the user opens `:Pick files` / `:Pick buffers` / `:Pick recent` / `:Pick grep` while focused in `[Quickfix List]` / `[Job N]` and presses `<CR>`, `window_for_opening(OpenIn::Window)` stays in the 10-line list window and replaces `[Quickfix List]` with the ordinary file instead of opening it in the editor window above.
- **Recommended Fix:**
  - Include the source `list_id: u64` on `PickTarget::Entry` (or clone the original `Entry` fields into `PickTarget::Entry` / look up `(list_id, index)` in `self.quickfix.by_id(list_id)`) so `picker_exported` preserves `col`, `end_line`, `end_col`, `kind`, and raw `entry.text` without `window_line` prefix duplication.
  - In `window_for_opening`, when `self.in_list_window()` is `true`, first move focus to a usable file window (via the same previous/above window selection as `window_for_entry`, or replace the buffer in `OpenIn::Tab` before `go_to_entry`) before applying `OpenIn::{Window, Split, VerticalSplit, Tab}`.

---

### H-4 [High — Buffer & Location-List Lifecycle Bugs]: `:bdelete` or `nohidden` close permanently blanks `[Quickfix List]` and wipes `[Job N]` output, while `<C-w>T` destroys the moved window's location list

- **Locations:**
  - [src/core/editor/quickfix.rs](file:///workspaces/vied/src/core/editor/quickfix.rs#L720-L735) and [src/core/editor/quickfix.rs](file:///workspaces/vied/src/core/editor/quickfix.rs#L795-L850) (`Editor::list_buffer` / `Editor::sync_list_buffer`)
  - [src/core/editor/jobs.rs](file:///workspaces/vied/src/core/editor/jobs.rs#L533-L553) (`Editor::job_view`)
  - [src/core/editor/wincmd.rs](file:///workspaces/vied/src/core/editor/wincmd.rs#L251-L269) (`Editor::move_to_tab`)
  - [src/core/editor/wincmd.rs](file:///workspaces/vied/src/core/editor/wincmd.rs#L444-L456) (`Editor::close_command`)
- **Problem:**
  1. **`:bdelete` or `nohidden` window close permanently blanks `[Quickfix List]`:**
     Running `:bdelete` in `[Quickfix List]` — or closing `[Quickfix List]` with `:close` / `<C-w>c` / `:only` when `:set nohidden` is set (`close_command` uses `Leave::Unload`) — calls `unload_buffer`, resetting `buf.text = Text::new()` while keeping `buffer` in `self.buffers` and keeping `ListBuffer { list: Some(id), shown: len, index }` in `self.list_buffers`. Every subsequent `:copen` / `:lopen` / `:cwindow` reuses `buffer` without rebuilding, displaying an **empty 1-line `[Quickfix List]` window** (and `:grepadd` appends onto that blank line, desynchronizing buffer lines from `QuickfixList::entries()`!). (Compare `help_buffer` in [src/core/editor/helpcmd.rs](file:///workspaces/vied/src/core/editor/helpcmd.rs#L156-L176), which explicitly checks `b.text().is_empty()` to repopulate unloaded help buffers.)
  2. **`:bdelete` / `nohidden` close wipes `[Job N]` output, and `:bwipeout` makes `:Job view` silently no-op:**
     Closing a `[Job N]` window via `:close` / `<C-w>c` / `:only` under `:set nohidden` (or `:bdelete`) unloads the job buffer, permanently discarding all captured job output even though `:Job view [N]` is meant to show the output of running and recent jobs. If `:bwipeout` removes a `[Job N]` buffer, `self.jobs` still lists job `N` in `:Job list`, while `:Job view N` ([src/core/editor/jobs.rs](file:///workspaces/vied/src/core/editor/jobs.rs#L542-L544)) silently returns without opening a window or reporting an error.
  3. **`<C-w>T` (`move_to_tab`) destroys the moved window's location list and kills its `:lgrep`/`:lmake` job:**
     `move_to_tab` closes `current` (`WindowId`) in the old tab and calls `self.new_tab(index)`, which allocates a **new `WindowId`** without migrating `self.location_lists`! At the end of `Editor::handle`, `tidy_lists()` ([src/core/editor/quickfix.rs](file:///workspaces/vied/src/core/editor/quickfix.rs#L947-L989)) sees `!self.window_exists(current)`, deletes the moved window's entire location-list stack, and sends `Effect::StopJob` to kill any running `:lgrep` / `:lmake` job filling it (making `:lnext` in the moved window fail with `E776: No location list`).
- **Recommended Fix:**
  - In `sync_list_buffer` (and `list_buffer`), force `rebuild = true` whenever `state.shown > 0 && buf.text().is_empty()` (and call `sync_list_buffer(buffer, false)` before returning an existing buffer from `list_buffer`).
  - Keep `BufferKind::Job` buffers loaded (`Leave::Hide`) when closing windows even under `nohidden`, and if `:bdelete` / `:bwipeout` explicitly deletes a finished job's buffer, either recreate the buffer notice or report `"vied: job {id}'s output buffer was deleted"` in `:Job view`.
  - In `move_to_tab`, call `self.adopt_location_list(current, self.window_id())` immediately after `self.new_tab(index)`.

---

## 4. Security & Privacy Assessment ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §11, Design §10.5 & §18, Plan §17)

| Security Surface | Implementation Reviewed | Verdict |
|------------------|-------------------------|---------|
| **Shell quoting of `%` and `#` in `:grep` / `:make`** | `start_list_job` ([src/core/editor/jobs.rs](file:///workspaces/vied/src/core/editor/jobs.rs#L165)) expands `%` and `#` via `self.expand_special(raw_args, true)`, quoting each expanded filename with `shlex::try_quote` (verified by proptest `any_file_name_reaches_the_command_unchanged` in [src/app/jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L906-L913)). `grepprg`/`makeprg` and user `:grep`/`:make` args run via `{shell} -c ({command}) 2>&1` by design (§10.5, §15; project-local `.vied/config.toml` restrictions on `grepprg`/`makeprg`/`shell` are scheduled for M5.1 `G21`). | **Sound.** |
| **Process-group isolation & cancellation** | `run_streaming` ([src/app/jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L232-L238)) spawns background jobs with `StdioSpec::Null` stdin and `ProcessGroup::Own`; `LocalChild::kill` and `LocalChild::drop` send `SIGKILL` to the entire process group via `rustix::process::kill_process_group`, preventing orphaned pipeline/subshell processes. | **Sound; 2 hardening items:** kill before `sender.finish().await` (**H-2**), and select `program_runs` probe against `cancel` + join tasks on shutdown (**M-1**, **M-6**). |
| **Output size & regex DoS bounds (`G28`, §10.1)** | `[grep]` and `[make]` enforce `output_limit_mib` (default 64 MiB, range `1..=65536` MiB) in `run_streaming`; `ErrorFormat::new` validates all custom and built-in regexes through `core::search::Pattern::new` (Perl subset, 10 MiB DFA cap, 1,000,000 backtrack cap, graceful non-match on backtrack limit); `<C-q>` export caps matches at `MAX_PICKER_EXPORT` (`100,000`) and `EXPORT_TICKS` (`250 * 4 ms = 1 s`). | **Mostly sound; 2 gaps:** single lines without `\n` up to `job.limit` stall UI-thread regex parsing (**H-2**), and fallback `grep -rnI` omits `-D skip` for FIFOs/devices (**M-1**). |
| **Terminal escape & BiDi sanitization** | `[Quickfix List]` and `[Job N]` buffers render through `ui::render` (`LineCells` / `visible_form`), `:clist` and `:Job list` render through `Output` (`ui::sanitize`), `jump_message` renders through command-line/output sanitization, and OSC 2 window titles strip C0/DEL/C1 and Unicode `Cf` BiDi controls. | **Sound.** Untrusted compiler/grep output cannot inject terminal escape or BiDi sequences. |
| **Skip-list privacy (`G26`)** | Commands typed in skip-listed buffers carry sticky `sensitive = true` taint in command history, and files opened via quickfix navigation (`:cc`, `:cnext`, `<CR>`, `:cdo`, `:Pick quickfix`) pass through `ClassifyFile` and `remember_recent`'s `!buf.may_be_skip_listed()` guard, keeping skip-listed paths and patterns out of `$XDG_STATE_HOME/vied/state.json`. | **Sound.** |

---

## 5. Medium & Low Findings

### M-1 [Medium — Fallback `:grep` Robustness]: `grep_fallback` omits `-D skip` (FIFO hang), miscounts option arguments when appending `.`, and probes `rg --version` uncancellably on every `:grep`

- **Locations:**
  - [src/core/editor/jobs.rs](file:///workspaces/vied/src/core/editor/jobs.rs#L568-L576) (`grep_fallback`)
  - [src/app/jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L156-L173) and [src/app/jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L227-L231) (`program_runs`)
- **Problem:**
  1. **FIFO / device hang (`-D skip` missing):** Unlike `:Pick grep` ([src/picker/mod.rs](file:///workspaces/vied/src/picker/mod.rs#L1454-L1457)), `grep_fallback` runs `(grep -rnI {args}{dir}) 2>&1` without `-D skip`. Where `rg` is absent, encountering a FIFO or device node under `.` blocks `grep` indefinitely.
  2. **Operand counting mis-detects path arguments:** `grep_fallback` counts `shlex::split(args)` words that do not start with `'-'` and appends `" ."` when `operands <= 1`:
     - `:grep -A 2 foo` or `:grep -m 5 foo` has **2** non-`-` words (`"2"` and `"foo"`), so `grep_fallback` omits `" ."` and runs `grep -rnI -A 2 foo` with stdin `/dev/null` (`StdioSpec::Null`), silently returning **0 matches** (or failing on BSD `grep`)!
     - Conversely, `:grep -e -foo src` has **1** non-`-` word (`"src"`), so `grep_fallback` appends `" ."` and searches the entire working directory `.` in addition to `src`!
     *(Note: GNU `grep -r` without a file operand already defaults to searching `.` when stdin is not read or on modern GNU grep, whereas POSIX/BSD `grep -r` needs `.`; skipping known value-taking short options `-e`, `-f`, `-m`, `-A`, `-B`, `-C`, `--include`, `--exclude`, `--exclude-dir` and honoring `--` avoids both miscounts.)*
  3. **Uncached, uncancellable `rg --version` probe:** `program_runs(env, "rg")` spawns a separate `rg --version` subprocess before *every* `:grep` job and waits up to `PROBE_TIMEOUT` (5 s) without selecting on `cancel.cancelled()`, delaying `:Job stop` if spawning or waiting stalls.
- **Recommended Fix:**
  Add `-D skip` to `grep_fallback` (`grep -rnI -D skip`), handle `--` and argument-taking `grep` flags (`-e`, `-f`, `-m`, `-A`, `-B`, `-C`, `--include`, `--exclude`, `--exclude-dir`) when counting operands, `tokio::select!` `program_runs` against `cancel.cancelled()`, and cache `"rg"` availability per `EnvId` in `BackgroundJobs`.

---

### M-2 [Medium — `:grepadd` / `:lgrepadd` Bug]: `found_valid: add` prevents `:grepadd` from selecting or jumping to the first valid entry when creating a new list or adding to a list with no valid entries

- **Locations:**
  - [src/core/editor/jobs.rs](file:///workspaces/vied/src/core/editor/jobs.rs#L206-L240) (`Editor::start_list_job`)
  - [src/core/editor/jobs.rs](file:///workspaces/vied/src/core/editor/jobs.rs#L353-L382) (`Editor::add_job_entries`)
- **Problem:**
  In `start_list_job`, `job.found_valid` is initialized to `add` (`true` for `:grepadd` / `:lgrepadd`), **even when no current list existed (`existing == None`, so `:grepadd` created a brand-new list)** or when the existing list contained only non-valid text lines (`valid_count() == 0`). Because `found_valid` is `true`, `add_job_entries` never advances `list.index` to the first valid entry: if line 1 of output is an unrecognized status/stderr line (index 0, `valid == false`) and line 2 is `main.c:10:1:match` (index 1, `valid == true`), `list.index` stays at `0`, and on completion `:grepadd` jumps to entry `0` (`location: None`) instead of opening `main.c` at line 10!
- **Recommended Fix:**
  Initialize `found_valid` to `existing.is_some() && self.list_stack(target).and_then(ListStack::current).is_some_and(|l| l.valid_count() > 0)`.

---

### M-3 [Medium — External-Change Race]: `ready_for_check()` fires while `:g`, `:normal`, or `:cdo` is paused waiting for a job or file I/O

- **Locations:**
  - [src/core/editor/files.rs](file:///workspaces/vied/src/core/editor/files.rs#L707-L719) (`Editor::ready_for_check`)
  - [src/core/editor/mod.rs](file:///workspaces/vied/src/core/editor/mod.rs#L1176-L1220) (`Editor::handle_key` / `Editor::holds_input`)
- **Problem:**
  `ready_for_check()` blocks external-change checks during `shell_running()` and `clipboard_wait`, **but omits `!self.in_frame()` and `!self.commands_hold_input()`**. When `:g`, `:normal`, or `:cdo` waits for a `:make`/`:grep` job (`waiting_job.is_some()`) or `:cdo` file read/write (`list_run_waiting()`):
  - If `:make` modifies the current buffer's file on disk (`FileTouched` / `FocusGained`):
    - On a modified buffer, `file_changed` opens the `W12` prompt while `holds_input()` is `true`. Keys the user types to answer `W12` (`o` / `l`) are diverted by `handle_key` into `typeahead.typed` instead of `self.prompt`, leaving the prompt unresponsive on screen until the job finishes!
    - On an unmodified buffer with `autoread`, `file_changed` triggers `self.reload(buffer)` underneath a suspended `GlobalRun` / `NormalRun`, invalidating `GlobalRun`'s line marks and resetting the buffer's undo history.
- **Recommended Fix:**
  Add `!self.in_frame() && !self.commands_hold_input()` to `ready_for_check()`.

---

### M-4 [Medium — Multi-Tab Quickfix Window Rendering]: `sync_list_buffer` and `place_list_cursors` leave quickfix windows in inactive tab pages with out-of-bounds `top_line` and `cursor`

- **Locations:**
  - [src/core/editor/quickfix.rs](file:///workspaces/vied/src/core/editor/quickfix.rs#L795-L866) (`Editor::sync_list_buffer` and `Editor::place_list_cursors`)
- **Problem:**
  All tab pages share one `BufferKind::Quickfix` buffer for `ListTarget::Quickfix`, yet `place_list_cursors` updates only `self.window_ids()` (windows in the current tab page), and `sync_list_buffer` does not call `self.clamp_other_windows(buffer)` when `rebuild` replaces `buf.text` via `set_listing`. If Tab 2 has an inactive `[Quickfix List]` split scrolled to `top_line = 15, cursor.line = 18` on a 20-entry list, and Tab 1 runs `:make` or `:colder` replacing the buffer with 2 entries, switching to Tab 2 (`gt`) only clamps Tab 2's active window (`entered_window()`), leaving Tab 2's inactive `[Quickfix List]` split with `top_line = 15 > last_line (1)` — rendering it completely blank (`~` filler lines only)!
- **Recommended Fix:**
  Call `self.clamp_other_windows(buffer)` whenever `rebuild` is `true` in `sync_list_buffer`, and update quickfix window cursors across `self.other_tabs` as well as `self.tab` in `place_list_cursors`.

---

### M-5 [Medium — Quickfix Highlighting]: `list_line_styles` mis-highlights entries whose display filename contains `|`

- **Location:** [src/core/editor/quickfix.rs](file:///workspaces/vied/src/core/editor/quickfix.rs#L872-L922) (`Editor::list_line_styles`)
- **Problem:**
  `list_line_styles` finds the quickfix `|` separators by taking the first two `b == b'|'` positions from byte 0 (`bars.next(), bars.next()`). If a filename contains `|` (valid on POSIX, e.g. `a|bcdefgh.rs|3 col 5 error| msg`), `first` lands inside the filename and `second` lands on the first separator, styling the filename tail as `LineNr` / `ErrorMsg` and slicing `second + 1 - label` at arbitrary byte offsets inside the filename (which can split a multi-byte UTF-8 character in the filename).
- **Recommended Fix:**
  Compute `first` directly from the formatted filename length (`entry.location.as_ref().map_or(0, |l| self.location_name(l).len())`), verify `text.get_byte(first) == Some(b'|')`, and search for `second` only in `first + 1..`.

---

### M-6 [Medium — Configuration & Shutdown Lifecycle]: `[[grep.custom_formats]]` silently shadows `[[make.custom_formats]]` of the same name, and `run_editor` does not await cancelled job tasks on exit

- **Locations:**
  - [src/config/quickfix.rs](file:///workspaces/vied/src/config/quickfix.rs#L74-L115) (`parse_jobs`)
  - [src/app/jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L38-L155) (`JobRunner` and `BackgroundJobs`) and [src/app/mod.rs](file:///workspaces/vied/src/app/mod.rs#L684-L722) (`run_editor`)
- **Problem:**
  1. **Cross-section custom error-format shadowing:** `parse_jobs` pushes all `[[grep.custom_formats]]` and then `[[make.custom_formats]]` into a single `Vec<ErrorFormat>`, and `resolve` picks the first matching name (`custom.iter().find(...)`). If a user defines `name = "custom"` in both `[[grep.custom_formats]]` and `[[make.custom_formats]]`, `[make] error_formats = ["custom"]` silently compiles with `[grep]`'s regex instead of `[make]`'s own `[[make.custom_formats]]` definition!
  2. **Unjoined job tasks at shutdown ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §9):** `run_editor` joins `file_service`, `signals`, `search_task`, `syntax_task`, `state_load`, `picker_thread`, and `persist_done`, whereas `JobRunner` and `BackgroundJobs` only call `cancel.cancel()` in `Drop` without awaiting their `JoinHandle<()>`s. While `LocalChild::drop` synchronously kills local process groups, awaiting cancelled job tasks (bounded by `TASK_SHUTDOWN`) reaps exited children cleanly and ensures future async environments (M7 SSH / container `child.kill().await`) execute before runtime teardown.
- **Recommended Fix:**
  - Resolve each section's `error_formats` against its own `custom_formats` first (falling back to the other section's `custom_formats` and built-ins), or report duplicate `custom_formats` names as a `ConfigError`.
  - Add an async `shutdown(&mut self)` method to `JobRunner` / `BackgroundJobs` (or `Dispatcher`) awaited with `TASK_SHUTDOWN` in `run_editor`.

---

### Low-Severity Findings

- **L-1 [Low — Missing `<Tab>` Completion for `:Job`]:** [src/core/editor/cmdcomplete.rs](file:///workspaces/vied/src/core/editor/cmdcomplete.rs#L296-L335) (`Editor::complete_argument`) completes subcommands for `:Config`, `:Tree`, and `:Pick`, but omits `CommandId::Job`: pressing `<Tab>` after `:Job ` inserts a literal tab instead of completing `["list", "stop", "view"]` (and job IDs after `:Job stop ` / `:Job view `).
- **L-2 [Low — List Window Inherits Neighboring Window-Local Options]:** In [src/core/editor/quickfix.rs](file:///workspaces/vied/src/core/editor/quickfix.rs#L753-L775) (`Editor::open_list_window`), splitting `last` (for `:copen`) or the current window (for `:lopen`) clones that window's local `OptionStore` (`wrap`, `relativenumber`, `list`, `signcolumn`, etc.) instead of initializing clean list-window defaults (compare `open_tree_window` in [src/core/editor/tree.rs](file:///workspaces/vied/src/core/editor/tree.rs#L254-L263)).
- **L-3 [Low — Fallback Message & Dependency Doc Drift]:** `Editor::job_started` ([src/core/editor/jobs.rs](file:///workspaces/vied/src/core/editor/jobs.rs#L301-L304)) reports `"running grep -rn"` (and comments in [format.rs](file:///workspaces/vied/src/core/quickfix/format.rs#L88) / [event.rs](file:///workspaces/vied/src/core/event.rs#L543) say `grep -rn`), whereas `grep_fallback` actually runs `grep -rnI` (matching [quickfix.md](file:///workspaces/vied/runtime/doc/quickfix.md#L179)). In [src/lib.rs](file:///workspaces/vied/src/lib.rs#L26-L36), update the `# Dependencies` table entries for `fancy-regex` and `shlex` to mention M4 error formats and `:grep`/`:make` expansion ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §3).
- **L-4 [Low — `<C-q>` With Zero Exportable File Entries Opens Empty Quickfix Window]:** In [src/core/editor/picker.rs](file:///workspaces/vied/src/core/editor/picker.rs#L212-L263) (`Editor::picker_exported`), pressing `<C-q>` when 0 items resolve to file locations (e.g. a query with 0 matches, or `:Pick buffers` containing only `[No Name]` scratch buffers) still opens and focuses an empty 10-line `[Quickfix List]` window instead of behaving like `:cwindow` / `job_done` (keeping the window closed and reporting `0 entries`).

---

## 6. Prioritized Remediation Checklist

1. **Eliminate `:cdo` input deadlock & failed-read buffer clobbering (`C-1`):**
   - Abort `list_runs` in `RunPhase::Load` when `buf.load_state()` becomes `LoadState::Failed` or `LoadState::NotLoaded`, clear `entry_position` / `picked_position` in `load_failed`, and reject editing `LoadState::Failed` buffers in `check_modifiable()`; add regression tests for `:cdo` hitting `LoadFailureKind::Busy` and `LoadFailureKind::TooLarge`.
2. **Close async frame & `|`-chain synchronization gaps (`H-1`):**
   - Add `reading_window_file()` and `pending_write.is_some()` to `normal_blocked()` / frame wait checks, resume frames on `FileLoaded`/`FileWritten` whenever `in_frame()`, queue `|`-chained `next` continuations across async waits (testing `:cfdo %s/a/b/ | update | bd` and `:normal :grep needle<C-v><CR>x<CR>` across unloaded files), and clear `NormalRun::rest` on `self.failed`.
3. **Harden streaming background job decoding, line caps, and kill ordering (`H-2`, `M-1`, `M-6`):**
   - Call `child.kill().await` before `sender.finish().await` on `stopped || over_limit`, decode UTF-8 per line (respecting char boundaries on `over_limit` truncation), cap line length passed to `OutputParser::line` on the UI thread, add `-D skip` and option-value awareness to `grep_fallback`, make `program_runs` cancellable/cached, and join job tasks on shutdown.
4. **Fix picker `<C-q>` export & quickfix/location-list window lifecycles (`H-3`, `H-4`):**
   - Preserve original `Entry` metadata (`col`, `end_line`, `end_col`, `kind`, unprefixed `text`) when exporting `PickTarget::Entry` via `<C-q>`, leave list/job windows in `window_for_opening`, rebuild unloaded `[Quickfix List]` buffers in `list_buffer`/`sync_list_buffer`, protect `[Job N]` buffers from `nohidden` unloading, and call `adopt_location_list` in `<C-w>T` (`move_to_tab`).
5. **Address remaining polish items (`M-2`–`M-6`, `L-1`–`L-4`):**
   - Fix `:grepadd` `found_valid` initialization, block `ready_for_check()` during `in_frame()`, sync/clamp quickfix windows across inactive tabs, use exact filename length in `list_line_styles`, scope custom error formats per section first, and add `:Job` `<Tab>` completion.
