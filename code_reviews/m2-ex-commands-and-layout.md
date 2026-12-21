# Code Review: Milestone M2 — Ex Commands and Layout

- **Commit Reviewed:** `be772839323bd14dfbc55db57f0944e422932b7` (`M2 'ex commands and layout' implementation`)
- **Branch:** `m2-ex-commands-and-layout` (142 files changed, +39,886 / −1,580 lines)
- **Reference Specifications:**
  - [implementation_plan_2026-12-16.md](file:///workspaces/vied/plans/implementation_plan_2026-12-16.md) (§6, Phases M2.1–M2.11)
  - [initial_design_2026-12-13.md](file:///workspaces/vied/designs/initial_design_2026-12-13.md) (§5.7, §6.2, §7.4–§7.8, §17–§18)
  - [AGENTS.md](file:///workspaces/vied/AGENTS.md) and [rust-instructions.md](file:///workspaces/vied/rust-instructions.md)

---

## 1. Executive Summary

Milestone M2 delivers a substantial, cleanly layered expansion of `vied`: a full ex command-line editor and parser, Perl-syntax regular expression search and substitution (`fancy-regex` with subset validation, LRU cache, `SearchTexts` rope snapshots, and background search worker), `:global`/`:vglobal`/`:sort`/`:normal`, typed options and `:set`, mode-scoped key mappings with timeout disambiguation, split-tree window layout and tab pages, the buffer list, async shell commands/filters and terminal handoff, built-in `:help`, and locked persistent command/search history (`state.json`).

All mandatory verification checks in [AGENTS.md](file:///workspaces/vied/AGENTS.md) §15 pass with zero warnings, zero `unsafe` blocks, zero `.unwrap()` / `.expect()` in production code, and 717 unit tests + differential Vim 9.1 editing suites + PTY integration tests passing.

However, deep code review uncovered **3 Critical**, **7 High**, **12 Medium**, and **5 Low** issues that should be resolved before considering M2 production-hardened:

1. **Panics & Contract Violations (Mandatory Rules 2, 3, & 9):**
   - Zero-width / end-of-line (`/$`, `/\z`, `/\b`) and mid-grapheme (`/\p{Mn}`) matches in `:s/.../.../c` confirm mode and `incsearch` place the cursor out of Normal-mode bounds (`col == line_len` or mid-cluster), **panicking** in `#[ensures(self.cursor_is_valid())]` in debug/test builds and leaving an invalid cursor in release builds (**C-1**).
   - `:resize 18446744073709551615` (`usize::MAX`) **panics with integer overflow** at `text.max(1) + border` in `Layout::set_size`, and `Frame::equalize` truncates `usize` via `signed()` (**C-2**).
2. **Data Loss, Crash-Recovery Gaps, & Async State Races:**
   - `:file {name}` sets `buf.classified = false` without triggering path classification, **permanently disabling crash-recovery journaling and final signal snapshots** until the user manually writes the buffer, while leaking `buf.journal` in RAM, treating the buffer as skip-listed, keeping the old file's `fingerprint` (breaking `E13`), and omitting duplicate-buffer `E95` checks (**C-3**).
   - Startup `-o` / `-O` / `-p` (`arrange()`) **silently drops `E325` crash-recovery prompts** for every window/tab except the first (**H-1**).
   - External-change checks (`ready_for_check`) remain active during `:s/.../.../c` confirm mode, where `W12` intercepts `l` ("last") as `(L)oad File` and **discards unsaved edits** (**H-2**).
   - Async `:r {file}` (`read_done`) neither re-checks `modifiable` nor clamps `read.below` if lines were deleted in flight (**M-1**).
3. **Process Hangs, Signal Deadlocks, & UI Freeze (Mandatory Rule 10):**
   - Terminal handoff (`:!cmd`, `:shell`, `K`) blocks the event loop without selecting on `SIGTERM` / `SIGHUP` or `CancellationToken`, deadlocking graceful shutdown after final snapshots are already written (**H-3**).
   - Captured shell jobs (`:r !cmd`, `:{range}!cmd`) wait for `stdout`, `stderr`, and `stdin` EOF inside `tokio::join!` *before* checking `over_limit` (hanging if a process exceeds 64 MiB and stays alive), allocate up to `3 * limit` (~192 MiB), and kill only `/bin/sh` rather than the child process group on `<C-c>` (**H-4**).
   - `hlsearch` rendering performs an `O(cells * matches)` linear scan per cell over up to ~1,000,000 matches per frame, freezing the UI for seconds on broad patterns like `/.` or `/\w` (**H-6**).
4. **Security, Privacy (`G26`), & Regex Subset Soundness ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §10.1 & §11):**
   - Reusing or recalling a history item from a skip-listed buffer inside a normal buffer overwrites `sensitive: true` to `false` in `History::add`, leaking secrets to `$XDG_STATE_HOME/vied/state.json`; `:bdelete` also retains up to 256 MiB of unloaded buffer plaintext in `SearchTexts` (**H-5**).
   - `(?#\)[)(?U)a*]` bypasses `search::validate` via comment-escape desynchronization, allowing forbidden non-Perl regex constructs (`(?U)`, `(?P<x>...)`, `\g<1>`, `\u0041`) and breaking `is_line_local()` (**H-7**).

---

## 2. Verification & Plan Compliance Matrix

### 2.1 Mandatory Verification Commands ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §15)

| Check | Command | Result |
|-------|---------|--------|
| Unit, integration, Vim differential, PTY, & bench smoke tests | `cargo test --locked --all-targets --all-features` | **PASS** (717 unit tests + all integration suites) |
| Documentation tests | `cargo test --locked --doc --all-features` | **PASS** (94 doctests) |
| Clippy (`unwrap_used` & `expect_used` denied) | `cargo clippy --locked --all-targets --all-features -- -D warnings -D clippy::unwrap_used -D clippy::expect_used` | **PASS** (0 warnings) |
| Formatting | `cargo fmt -- --check` | **PASS** |
| Rustdoc build (`-D warnings`) | `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features` | **PASS** (0 warnings) |
| Vulnerability audit | `cargo audit` | **PASS** (0 vulnerabilities across 305 crates) |
| Single `crossterm` version check | `cargo tree --locked --duplicates -e normal` | **PASS** (`crossterm v0.29.0` only) |
| Release-mode contract fallback suite | `cargo test --release --locked --test release_contracts` | **PASS** (5 tests) |
| `unsafe` audit | Repository-wide scan for `unsafe` | **PASS** (0 occurrences) |

### 2.2 Milestone M2 Phase Coverage ([implementation_plan_2026-12-16.md](file:///workspaces/vied/plans/implementation_plan_2026-12-16.md) §6)

| Phase | Scope | Status & Review Assessment |
|-------|-------|----------------------------|
| **M2.1** | Command-line editing, ex range/command parser, `\|` chaining, `%`/`#` expansion, `<Tab>`/`<C-d>` completion | Implemented cleanly in `core::ex` and `core::editor::{cmdedit,cmdline,cmdcomplete,excmd}`; dead `+cmd` `command_arg` (**M-8**) and minor `range.rs` chained `\/` gap (**L-4**). |
| **M2.2** | Perl regex subset validator, `PatternCache`, `SearchTexts`, `/`/`?`/`n`/`N`/`*`/`#`, `incsearch`, `hlsearch`, background search worker | Strong architecture and cancellation handling; issues in `incsearch` EOL cursor clamping (**C-1**), `hlsearch` `O(cells * matches)` scan (**H-6**), `validate.rs` comment/class/brace edge cases (**H-7**), `*`/`#` `<`/`>` escaping (**M-2**), and `SearchTexts::get_from` contract (**M-12**). |
| **M2.3** | `:substitute`, Perl `$1`/`${name}`/`$$` replacements, `g`/`i`/`I`/`e`/`n`/`p`/`#`/`l`/`c` flags, `&` / `g&` | Two-pass mark-adjusted substitution and undo grouping are well-designed; issues in `:s///c` EOL/mid-grapheme panic (**C-1**), `ready_for_check` during `:s///c` (**H-2**), and `\$$` / trailing-`\` delimiter escaping (**M-3**). |
| **M2.4** | `:d`, `:y`, `:put`, `:m`, `:t`/`:co`, `:j`, `:<`/`:>`, `:=`, `:g`/`:v`, `:sort`, `:normal` | Mark-tracked two-phase `:global` properly matches Vim; `:{range}normal` over-executes on line-deleting commands and drops lines on clipboard wait (**M-5**). |
| **M2.5** | Options registry, global/buffer/window scopes, `:set` / `:setlocal` / `:setglobal`, `[editor]` config sync | Clean typed registry; `:setglobal` fails to pin non-current windows, and `:set history=N` omits immediate history trim (**M-7**). |
| **M2.6** | Key mappings (`:map`/`:noremap`/`:unmap`/`:mapclear`), `BTreeMap` prefix lookup, `timeout`/`timeoutlen`, `maxmapdepth`, `[keymap.<mode>]` | Solid Vim-compatible prefix & listing semantics; minor missing `#[requires]` on `Keymaps::lookup` (**M-12**). |
| **M2.7** | Recursive split-tree `Frame` layout, `<C-w>` & `:split`/`:vsplit`/`:close`/`:only`/`:resize`, status/tab lines, `-o`/`-O`/`-p` | Clean invariant-checked layout tree; `:resize usize::MAX` overflow panic (**C-2**), `-o`/`-O`/`-p` dropped recovery prompts (**H-1**), `:split ++opt` leaks/drops (**M-9**), and `<C-w>r` separator / `laststatus` resize bugs (**M-10**). |
| **M2.8** | Tab pages (`:tabnew`, `:tabclose`, `:tabonly`, `:tabnext`, `:tabmove`, `gt`/`gT`, `<C-w>T`) | Implemented and snapshot-tested; shares window-scope `:setglobal` (**M-7**) and `-p` startup recovery (**H-1**) interactions. |
| **M2.9** | Buffer list (`:ls`, `:b`, `:bn`/`:bp`, `:bd`, `:bw`), `hidden`, `:e`/`:r`/`:w`/`:saveas`/`:file`/`:wa`/`:qa`, `:cd`/`:pwd` | Critical classification/recovery bug in `:file` + missing `E95` in `:file`/`:saveas` (**C-3**), unloaded buffer cache retention in `SearchTexts` (**H-5**), async `:r` race (**M-1**), `:bd` blanking `:help` (**M-6**), and `E141` buffer number (**L-1**). |
| **M2.10** | `:!`, `:r !`, `:{range}!`, `:w !`, `:shell`, `K`, `shlex` quoting, terminal handoff, output pager | `shlex::try_quote` prevents filename shell injection; signal deadlock during terminal handoff (**H-3**) and `over_limit` hang / grandchild leak in captured jobs (**H-4**). |
| **M2.11** | Built-in `:help` (`runtime/doc/*.md`) and persistent `state.json` history with `flock` & skip-list filtering | Clean tag parser and `flock` merge logic; skip-list taint clearing in `History::add` (**H-5**), `convert_separator` `\\` bug (**M-4**), and `:bd` on help buffers (**M-6**). |

---

## 3. Critical & High-Severity Findings

### C-1 [Critical — Panic / Contract Violation]: Zero-width, end-of-line, and mid-grapheme matches in `:s/.../.../c` and `incsearch` violate `cursor_is_valid()`

- **Locations:**
  - [substitute.rs](file:///workspaces/vied/src/core/editor/substitute.rs#L703-L716) (`Editor::ask_next_match`)
  - [search.rs](file:///workspaces/vied/src/core/editor/search.rs#L469-L478) (`Editor::search_done`, `SearchOutcome::Preview`)
  - [search.rs](file:///workspaces/vied/src/core/editor/search.rs#L341-L345) (`Editor::close_search_prompt`)
  - [mod.rs](file:///workspaces/vied/src/core/editor/mod.rs#L603-L686) (`Editor::handle` `#[ensures(self.cursor_is_valid())]`)
- **Problem:**
  In Normal and Command-line modes (`!self.mode.is_insert()`), `Editor::cursor_is_valid()` requires `cursor.col < line_len_bytes` (for non-empty lines) and `text.is_grapheme_boundary(cursor.line, cursor.col)`.
  1. In `:s/.../.../c` (`Mode::Normal`), `ask_next_match` converts `found.start` via `text.byte_to_position(ByteIdx::new(found.start))` and calls `self.window.set_cursor_keep_curswant(start)` **without clamping**. On a non-empty line `"abc"` (`len == 3`), running `:%s/$/x/c` (or `:%s/\z/x/c`, `:%s/\b/x/gc`, or `:%s/\p{Mn}//c` on `"e\u{301}"`) produces `start.col == 3` (`col == len`) or `start.col == 1` (mid-grapheme). Returning from `Editor::handle` immediately **panics** in `#[ensures(self.cursor_is_valid())]` in debug/test builds and leaves an invalid cursor in release builds.
  2. In `incsearch` preview (`Mode::CommandLine`), `search_done` (`SearchOutcome::Preview`) likewise calls `self.window.set_cursor_keep_curswant(pos)` without clamping, panicking as soon as the user types `/$` on any non-empty line! (By contrast, `jump_to_search_match` at [search.rs](file:///workspaces/vied/src/core/editor/search.rs#L492-L501) remembered to call `self.clamp_cursor()`.)
  3. `close_search_prompt(restore: true)` restores `prompt.origin` via `set_cursor_keep_curswant(prompt.origin)` without `self.clamp_cursor()`, which also violates `cursor_is_valid()` if the buffer changed while the search prompt was open.
- **Recommended Fix:**
  Call `self.clamp_cursor()` (which clamps `col` into valid Normal-mode bounds and snaps to a grapheme boundary) immediately after `set_cursor_keep_curswant(...)` in `ask_next_match`, `search_done` (`SearchOutcome::Preview`), and `close_search_prompt`.

---

### C-2 [Critical — Panic / Arithmetic Overflow]: `:resize` with `usize::MAX` panics on integer overflow in `Layout::set_size`

- **Locations:**
  - [frame.rs](file:///workspaces/vied/src/core/layout/frame.rs#L1012) (`Layout::set_size`)
  - [frame.rs](file:///workspaces/vied/src/core/layout/frame.rs#L333-L421) and [frame.rs](file:///workspaces/vied/src/core/layout/frame.rs#L513) (`Frame::equalize` / `signed`)
  - [wincmd.rs](file:///workspaces/vied/src/core/editor/wincmd.rs#L274-L289) and [wincmd.rs](file:///workspaces/vied/src/core/editor/wincmd.rs#L495-L524) (`ex_resize` / `resize_args`)
- **Problem:**
  1. Typing `:resize 18446744073709551615` (`usize::MAX`, 20 characters — well within the command-line buffer) parses `Some(usize::MAX)` in `resize_args` and passes `text = usize::MAX` directly to `Layout::set_size`. Line 1012 evaluates:
     ```rust
     let wanted = text.max(1) + border;
     ```
     With `border == 1`, `usize::MAX + 1` **panics with arithmetic overflow** in debug/test builds (violating Mandatory Rule 3 and Rule 7.1 that external/user input must never panic) and wraps to `0` in release builds, collapsing the window to minimum height instead of maximizing it.
  2. In `Frame::equalize` ([frame.rs](file:///workspaces/vied/src/core/layout/frame.rs#L333-L421)), dimensions are converted through `signed(n: usize) -> isize` (`isize::try_from(n).unwrap_or(isize::MAX)`). If a `Layout` is ever constructed with dimensions exceeding `isize::MAX`, `split` / `equalize` assigns child sizes summing to `isize::MAX != total`, panicking in `#[invariant(self.is_valid())]`.
- **Recommended Fix:**
  Use `text.max(1).saturating_add(border)` in `Layout::set_size` (and `saturating_add` throughout `frame.rs` size calculations), and add a `#[requires(width <= u16::MAX as usize && height <= u16::MAX as usize, ...)]` (or `<= isize::MAX as usize`) precondition or clamp at the `Layout` boundary.

---

### C-3 [Critical — Data Loss / Crash Recovery]: `:file {name}` disables crash recovery until manual write, leaks `buf.journal`, marks buffer skip-listed, breaks `E13`, and omits `E95`

- **Locations:**
  - [filecmd.rs](file:///workspaces/vied/src/core/editor/filecmd.rs#L286-L308) (`Editor::ex_file`)
  - [filecmd.rs](file:///workspaces/vied/src/core/editor/filecmd.rs#L96-L115) (`Editor::ex_saveas`)
  - [buffer.rs](file:///workspaces/vied/src/core/buffer.rs#L554-L557) (`Buffer::set_location`) and [buffer.rs](file:///workspaces/vied/src/core/buffer.rs#L665-L671) (`Buffer::may_be_skip_listed`)
  - [recovery.rs](file:///workspaces/vied/src/core/editor/recovery.rs#L27-L46) (`Editor::collect_journal`)
  - [files.rs](file:///workspaces/vied/src/core/editor/files.rs#L321-L355) (`Editor::write_buffer`)
- **Problem:**
  `ex_file` renames the current buffer via `buf.set_location(Some(location))`, which resets `self.classified = false` and `self.skip_listed = false` — **but `ex_file` never emits an effect to classify the new path** (`FileService` only classifies paths on `Load` and `Write`). Four bugs follow immediately:
  1. **Silent loss of crash recovery & signal snapshots:** `collect_journal` ([recovery.rs](file:///workspaces/vied/src/core/editor/recovery.rs#L31-L33)) skips every buffer where `!buf.is_classified()`, and `publish_recovery` only publishes classified buffers with `has_recovery()`. If a user opens `vied`, runs `:file notes.txt`, types for an hour without `:w`, and `vied` crashes or receives `SIGTERM`, **zero recovery snapshots or journals are written** (100% data loss), while `buf.journal` accumulates unboundedly in RAM on every edit.
  2. **False skip-list quarantine:** Because `buf.may_be_skip_listed()` returns `self.skip_listed || !self.classified`, the buffer is treated as skip-listed until `:w`, suppressing command/search history persistence and `unnamed`/`unnamedplus` clipboard sync.
  3. **Stale fingerprint breaks `E13` overwrite protection:** `ex_file` keeps the previous file's `fingerprint` and `seen`. In Vim, `:file existing.txt` marks the buffer `[Not edited]` so `:w` (without `!`) refuses to clobber `existing.txt` with `E13: File exists (add ! to override)`. In `vied`, if the buffer had no prior fingerprint (`No Name`), `write_buffer` uses `Overwrite::Never` (correct), **but** if the buffer was previously loaded from `a.txt` and renamed with `:file b.txt`, `buf.fingerprint()` still holds `a.txt`'s fingerprint: `:w` sends `Overwrite::IfUnchanged(fp_of_a)` against `b.txt` (producing a misleading `E212` / `ChangedSinceRead` prompt instead of `E13`), and external-change checks probe `b.txt` against `a.txt`'s fingerprint.
  4. **Missing `E95: Buffer with this name already exists` in `:file` and `:saveas`:** Neither `ex_file` nor `ex_saveas` checks whether another buffer in `self.buffers` already has `buf.location() == Some(&location)`. Two `BufferId`s can therefore share the same `Location`; editing both causes `PersistService` ([service.rs](file:///workspaces/vied/src/persist/service.rs#L395)) to open a second `flock` file descriptor on the same recovery directory, fail against its own PID (`"another vied (process <self>) is editing the file"`), and downgrade the buffer to `[unprotected]`.
- **Recommended Fix:**
  - Reject `:file {name}` and `:saveas {name}` with `E95: Buffer with this name already exists` when another buffer already owns `location` (unless that other buffer is an unlisted/unloaded dummy buffer that can be wiped, matching Vim).
  - In `ex_file`, clear the old file's `fingerprint` and `seen` state (`buf.clear_file_identity()`), discard any old recovery session (`Effect::DiscardRecovery { buffer }`), and emit a new `Effect::ClassifyFile { buffer, location }` (or check skip-list + `FindRecovery`) so crash recovery, skip-list flags, and `E325` checks activate immediately without waiting for `:w`.

---

### H-1 [High — Data Loss / Crash Recovery]: Startup `-o`, `-O`, and `-p` (`arrange()`) silently drop `E325` crash-recovery prompts on all non-current windows/tabs

- **Locations:**
  - [windows.rs](file:///workspaces/vied/src/core/editor/windows.rs#L384-L447) (`Editor::arrange`)
  - [mod.rs](file:///workspaces/vied/src/core/editor/mod.rs#L1415-L1430) (`Editor::file_loaded`)
  - [recovery.rs](file:///workspaces/vied/src/core/editor/recovery.rs#L120-L139) (`Editor::recovery_found`)
  - [files.rs](file:///workspaces/vied/src/core/editor/files.rs#L845-L883) (`Editor::reloaded`)
- **Problem:**
  1. When `vied -o a.txt b.txt` (or `-O` / `-p`) starts, `arrange()` calls `self.start_load(buffer)` for *every* visible split/tab buffer while Window 1 (`a.txt`) remains `self.window`. When `Event::FileLoaded` arrives for `b.txt`, `file_loaded` transitions `b.txt` to `LoadState::Loaded` and calls `self.find_recovery(buf_b)`. When `Event::RecoveryFound` arrives for `b.txt`, `recovery_found` ([recovery.rs](file:///workspaces/vied/src/core/editor/recovery.rs#L135-L138)) executes:
     ```rust
     if buffer != self.window.buffer() {
         // The user left the buffer while the check was in flight; ...
         return;
     }
     ```
     Because `b.txt` is already `LoadState::Loaded`, focusing Window 2 (`<C-w>w` or `gt`) calls `entered_window()`, which sees `LoadState::Loaded` and **never checks recovery again**. The user receives no `E325` warning for `b.txt`, and their first edit in Window 2 overwrites `b.txt`'s crash-recovery journal.
  2. Related multi-window staleness in `reloaded()` ([files.rs](file:///workspaces/vied/src/core/editor/files.rs#L845-L883)): when a buffer displayed in multiple windows (or a non-current window) reloads a shorter file (> 10,000 lines via `set_loaded`, or when `buffer != self.window.buffer()`), only `self.window` (if it shows `buffer`) has its cursor and `top_line` clamped; other windows showing `buffer` retain out-of-bounds `cursor` and `top_line` positions until entered.
- **Recommended Fix:**
  Store pending `RecoveryInfo` on the `Buffer` (e.g. `buf.set_pending_recovery(info)`) whenever `RecoveryFound` arrives for a buffer that is not currently focused (or while another prompt is open), and surface the `E325` prompt in `entered_window()` / after the current prompt closes before allowing edits to that buffer. In `reloaded()`, clamp cursors and `top_line`s across all open windows (`self.tab.windows` and `self.other_tabs`) displaying `buffer`.

---

### H-2 [High — Unsaved Data Loss]: External-change checks (`ready_for_check`) fire during `:s/.../.../c` confirm mode, `-- More --` pager, and shell filters

- **Locations:**
  - [files.rs](file:///workspaces/vied/src/core/editor/files.rs#L664-L672) (`Editor::ready_for_check`)
  - [mod.rs](file:///workspaces/vied/src/core/editor/mod.rs#L611-L660) (`Editor::handle_event` dispatch order)
- **Problem:**
  `ready_for_check()` guards external-change polling (`FocusGained`, `FileTouched`, `TimerFired(CHECK_TIMER)`):
  ```rust
  fn ready_for_check(&self) -> bool {
      self.prompt.is_none()
          && !self.clipboard_waiting()
          && matches!(self.mode, Mode::Normal | Mode::Visual(_))
          && !self.parser.is_pending()
  }
  ```
  It fails to check `self.confirm.is_none()`, `self.output.is_none()`, and `!self.shell_running()` — all three of which leave `self.mode == Mode::Normal`.
  - If an external file touch or terminal `FocusGained` arrives while `:s/pat/rep/c` is waiting for `y`/`n`/`a`/`q`/`l`:
    - On an unmodified buffer (e.g. before the first `y`), `autoread` silently reloads the buffer underneath `ConfirmSubstitute`, invalidating its stored byte offsets and `base_line`.
    - On a modified buffer (e.g. after pressing `y` on earlier matches), `check_result` opens the `W12: Warning: File has changed and the buffer was changed in vied as well — [O]K, (L)oad File:` prompt! Because `handle_prompt_key` runs *before* `handle_confirm_key` in `Editor::handle_event`, if the user presses `l` (intending `:s///c`'s **"last"** substitution), `handle_prompt_key` interprets `l` as **`(L)oad File`** and immediately reloads the file from disk, **destroying the user's unsaved buffer changes**!
- **Recommended Fix:**
  Add `self.confirm.is_none() && self.output.is_none() && !self.shell_running()` to `ready_for_check()`.

---

### H-3 [High — Signal Deadlock / Terminal Handoff]: `SIGTERM` / `SIGHUP` is ignored indefinitely while a foreground terminal command or hit-enter prompt is active

- **Locations:**
  - [event_loop.rs](file:///workspaces/vied/src/app/event_loop.rs#L219-L231) (`run_loop` `HandOverTerminal`)
  - [jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L313-L338) (`hand_over`)
  - [terminal.rs](file:///workspaces/vied/src/ui/terminal.rs#L94-L105) (`TerminalGuard::run_in_terminal`)
- **Problem:**
  1. `screen.run_in_terminal(&job).await` runs directly on the main `event_loop` task, awaiting `child.wait().await` and then `term::read_key()` (`"Press ENTER or type command to continue"`) **without selecting on `channels.signals.recv()` or the app `CancellationToken`**.
  2. Meanwhile, `spawn_signals` ([app/mod.rs](file:///workspaces/vied/src/app/mod.rs#L379-L411)) handles `SIGTERM` / `SIGHUP` on its own task by immediately writing final recovery snapshots and sending `ShutdownSignal` on `channels.signals`. Because `event_loop` is blocked inside `run_in_terminal`, `vied` never reads `channels.signals` and hangs indefinitely on `SIGTERM` / `SIGHUP` whenever `:!cmd`, `:shell`, `K`, or the post-command `"Press ENTER"` prompt is active.
  3. Additionally, in `hand_over` ([jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L328-L334)), `let raw = term::enable_raw_mode();` ignores a raw-mode failure before calling `term::read_key()` — if `enable_raw_mode()` returned `Err` (e.g. disconnected PTY on `SIGHUP`), `read_key()` still blocks in cooked mode before `raw?` is checked.
- **Recommended Fix:**
  Pass a shutdown signal / `CancellationToken` into `run_in_terminal` / `hand_over`, `tokio::select!` both `child.wait()` and `term::read_key()` against cancellation (terminating the child and skipping `read_key()` on `SIGTERM`/`SIGHUP`), and propagate `term::enable_raw_mode()?` *before* calling `term::read_key()`.

---

### H-4 [High — Process Hang / Memory Spike / Orphaned Grandchildren]: Captured shell jobs wait for EOF before enforcing `over_limit` and leak subshell grandchildren on `<C-c>`

- **Locations:**
  - [jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L122-L160) (`run_captured` / `read_limited`)
  - [shell.rs](file:///workspaces/vied/src/core/editor/shell.rs#L108-L115) (`Editor::start_captured_shell`)
  - [local.rs](file:///workspaces/vied/src/env/local.rs#L265-L273) (`LocalProcess::kill`)
- **Problem:**
  1. **Hang after exceeding `max_file_bytes`:** `run_captured` runs `tokio::join!(write, read_limited(stdout, *limit), read_limited(stderr, *limit))` inside `tokio::select!`. When `stdout` exceeds `*limit` (default 64 MiB), `read_limited` drops the `stdout` pipe and returns `Ok((buf, true))` — **but `tokio::join!` continues waiting for both `write` (`stdin`) and `read_limited(stderr)` to reach EOF** before line 149 checks `over_limit` and calls `child.kill()`! Because Rust sets `SIGPIPE = SIG_IGN` at process startup (which Unix `exec` inherits into `/bin/sh` and its children unless reset), a child that ignores `EPIPE`, sleeps after printing > 64 MiB, or keeps `stderr` open via a background process hangs `vied`'s shell job until manually cancelled.
  2. **`3 * limit` transient memory allocation:** `start_captured_shell` wraps commands as `({command}) 2>&1`, yet `run_captured` still allocates up to `limit + 1` bytes for `stdout` and `limit + 1` bytes for `stderr`, plus up to `limit` bytes of `stdin`, and calls `bytes.extend_from_slice(&err_bytes)` ([jobs.rs](file:///workspaces/vied/src/app/jobs.rs#L148)) *before* checking `if over_limit || err_over || bytes.len() > *limit` (~192 MiB peak for a 64 MiB cap).
  3. **Orphaned subshell grandchildren on `<C-c>`:** Because commands run as `/bin/sh -c "({command}) 2>&1"`, `/bin/sh` forks a subshell child process. On `<C-c>` (`cancel.cancelled()`), `LocalProcess::kill` calls `tokio::process::Child::start_kill()`, which sends `SIGKILL` **only to `/bin/sh`'s PID** (not a process group) and returns without `wait().await` reaping, leaving the forked subshell/pipeline grandchildren alive in the background.
- **Recommended Fix:**
  - Spawn captured shell children in their own process group (`process_group(0)` on Unix in `LocalEnv::spawn`), reset `SIGPIPE` to `SIG_DFL` in `pre_exec` (or via a safe wrapper crate / documented signal disposition; note Rule 6 requires user approval before any `unsafe`), and send `SIGKILL` to `-pgid` + reap with `child.wait().await` on cancellation or `over_limit`.
  - Abort immediately (cancelling the sibling `join` branches and killing the process group) the instant combined `stdout + stderr` bytes exceed `limit`, and check `over_limit || err_over || bytes.len() + err_bytes.len() > *limit` *before* calling `bytes.extend_from_slice(&err_bytes)`.

---

### H-5 [High — Security / Privacy (`G26`)]: Skip-list history taint is cleared on reuse in a normal window, and unloaded buffers remain in `SearchTexts`

- **Locations:**
  - [cmdhistory.rs](file:///workspaces/vied/src/core/editor/cmdhistory.rs#L62-L87) (`History::add`)
  - [buflist.rs](file:///workspaces/vied/src/core/editor/buflist.rs#L661-L689) (`Editor::finish_removal`)
  - [windows.rs](file:///workspaces/vied/src/core/editor/windows.rs#L740-L758) (`Editor::abandon_buffer`)
- **Problem:**
  1. **Cross-window declassification of skip-listed secrets (`G26`):** Design §18 / `G26` and [AGENTS.md](file:///workspaces/vied/AGENTS.md) §11 require that commands and search patterns typed while editing a skip-listed file (e.g. `/dev/shm/*`, `/tmp/*`, `*.age`, `.env`-configured globs) are marked `sensitive: true` and never written to `$XDG_STATE_HOME/vied/state.json`. However, in `History::add`:
     ```rust
     if let Some(newest) = self.entries.back_mut()
         && newest.text == text
     {
         newest.sensitive = sensitive;
         return;
     }
     self.entries.retain(|entry| entry.text != text);
     self.entries.push_back(Entry { text: text.to_string(), sensitive });
     ```
     If a user searches `/ghp_secretToken123` (or runs `:s/old_secret/new_secret/`) in a skip-listed buffer (`sensitive == true`), switches to a normal buffer, and recalls or re-runs that command/search (`/<Up><CR>`, `:<Up><CR>`, etc., where `self.current_buffer_may_be_skip_listed()` is `false`), `History::add` **overwrites `sensitive` to `false`**, causing the secret from the skip-listed session to be written in cleartext to `state.json` on exit!
  2. **Unloaded buffer plaintext retained in `SearchTexts`:** `SearchTexts` ([cache.rs](file:///workspaces/vied/src/core/search/cache.rs#L42)) caches up to 256 MiB of contiguous `Arc<str>` buffer snapshots. `self.search.texts.remove(buffer)` is called only on `:bwipeout` (`Removal::Wipe`), **not** on `:bdelete` (`Removal::Delete`) or `nohidden` window abandonment (`Leave::Unload`), keeping full plaintext of unloaded (and potentially skip-listed) buffers resident in `SearchTexts`.
- **Recommended Fix:**
  - Make `sensitive` monotonic sticky taint in `History::add`: preserve `was_sensitive = self.entries.iter().any(|e| e.text == text && e.sensitive)` and store `sensitive: sensitive || was_sensitive`.
  - Evict `self.search.texts.remove(buffer)` whenever `buf.unload()` runs (`Removal::Delete` in `finish_removal` and `Leave::Unload` in `abandon_buffer`).

---

### H-6 [High — UI Freeze / Rule 10]: `hlsearch` rendering scans all visible matches linearly for every screen cell (`O(cells * matches)`)

- **Locations:**
  - [render.rs](file:///workspaces/vied/src/ui/render.rs#L274-L350) (`SearchMatches::find` and `SearchMatches::style`)
- **Problem:**
  On every frame when `hlsearch` is active, `SearchMatches::find` runs `CompiledPattern::find_iter` over up to `HLSEARCH_MAX_BYTES` (1 MiB) per visible window (plus 100 margin lines, and full long lines even when `nowrap` displays only 80 columns). For a common broad pattern such as `/.`, `/\w`, or `/a*` on a buffer with 1 MiB of visible/wrapped/long-line text, `self.ranges` collects up to **~1,000,000 sorted `(usize, usize)` byte ranges**.
  Then, for **every visible character cell** on screen, `SearchMatches::style` runs a **linear scan**:
  ```rust
  let hit = self.ranges.iter().any(|&(start, end)| {
      if start == end {
          byte == start && at_match_cell
      } else {
          byte >= start && byte < end
      }
  });
  ```
  On a 200x50 terminal (10,000 cells), `10,000 * 1,000,000` performs up to **10 billion tuple checks per frame** on the UI thread, freezing keystroke handling for multiple seconds.
- **Recommended Fix:**
  `self.ranges` is already sorted in ascending match order! Replace `self.ranges.iter().any(...)` in `SearchMatches::style` with binary search (`partition_point(|&(start, _)| start <= byte)`) — or maintain a monotonically advancing match cursor during sequential cell rendering — reducing per-cell lookup from `O(M)` to `O(log M)` or `O(1)`. Also cap match count per window when `nowrap` renders only a narrow horizontal slice of a megabyte-long line.

---

### H-7 [High — Regex Subset Bypass & Line-Local Unsoundness]: `(?#\)[...]` bypasses Perl subset validation; `[\b-\r]` breaks `is_line_local()`; `a{,}` diverges from Perl

- **Locations:**
  - [validate.rs](file:///workspaces/vied/src/core/search/validate.rs#L582-L589) (`Scanner::group`, comment `(?#...)`)
  - [validate.rs](file:///workspaces/vied/src/core/search/validate.rs#L475-L514) and [validate.rs](file:///workspaces/vied/src/core/search/validate.rs#L675-L712) (`Scanner::class` / `Scanner::escape`)
  - [validate.rs](file:///workspaces/vied/src/core/search/validate.rs#L429-L460) (`Scanner::quantifier_braces`)
- **Problem:**
  1. **Comment `(?#...)` escape desynchronization (`validate` bypass):**
     In `Scanner::group` ([validate.rs](file:///workspaces/vied/src/core/search/validate.rs#L582-L589)), `(?#` scans until the first `')'` **without handling `\` escapes**. However, `fancy-regex` treats `\)` inside `(?#...)` as an escaped parenthesis that does *not* close the comment (while Perl 5 rejects `(?#a\)b)` with a syntax error).
     Consequently, a pattern like `(?#\)[)(?U)a*]` or `(?#\)[)(?s).]` desynchronizes `validate` from `fancy-regex`:
     - `validate` thinks the comment ended at `\)`, enters `[...]` character-class mode, and ignores `(?U)` / `(?s).` / `(?P<x>...)` / `\g<1>` / `\u0041` until the final `]`.
     - `fancy-regex` closes the comment at `(?#\)[)`, compiles and executes the **forbidden non-Perl construct** (`(?U)a*`, `(?P<x>...)`, etc.), and for `(?#\)[)(?s).]`, `ValidatedPattern::is_line_local()` falsely returns `true` even though `(?s).` matches `'\n'`!
  2. **`[\b-\r]` false `is_line_local() == true`:**
     Inside a character class `[...]`, `\b` means `U+0008` (backspace), not a word boundary. `Scanner::escape` ([validate.rs](file:///workspaces/vied/src/core/search/validate.rs#L708)) returns `Ok(None)` for `\b`, so in `[\b-\r]` (`U+0008..=U+000D`, which includes `'\n'` = `U+000A`), `previous` becomes `None`, `-` is treated as a literal hyphen instead of a range endpoint, and `may_match_line_break` remains `false`. `:s/[\b-\r]/X/g` then takes the line-local fast path and fails to match across line breaks at range boundaries.
  3. **`a{,}` Perl 5 vs. `fancy-regex` divergence:**
     `quantifier_braces` returns `None` for `{,}`, assuming `fancy-regex` treats `{,}` literally like Perl 5. In fact, `fancy-regex` 0.21 (with Oniguruma mode off) compiles `a{,}` as `a{0,}` (`a*`), silently changing pattern semantics from Perl.
- **Recommended Fix:**
  - Inside `(?#...)`, reject `\` before `)` (or handle `\` escapes identically to `fancy-regex`, rejecting `\)` if strict Perl 5 parity is desired so `validate` and `fancy-regex` can never disagree on where `(?#...)` ends).
  - In `Scanner::class`, handle `\b` inside `[...]` as `Some('\x08')` so `[\b-\r]` sets `may_match_line_break = true`.
  - In `Scanner::pattern`, explicitly reject `{,}` (or `{,N}` without a lower bound, which Perl treats as literal `{,N}` while `regex-syntax` treats as `{0,N}`) with a `PatternError::Unsupported` variant so `vied` never silently diverges from Perl 5.

---

## 4. Security & Privacy Assessment ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §11, Design §18)

| Security Control | Implementation Reviewed | Verdict |
|------------------|-------------------------|---------|
| **Shell argument quoting (`:!`, `:r !`, filters, `K`)** | `%`, `#`, and `expand_percent_hash` in [shell.rs](file:///workspaces/vied/src/core/editor/shell.rs#L244-L320) quote filenames via `shlex::try_quote`; `K` ([shell.rs](file:///workspaces/vied/src/core/editor/shell.rs#L218-L242)) quotes the identifier with `shlex::try_quote` and prevents leading `-` option injection (`--` / `./` / man guard). | **Sound.** No filename or `K`-word command injection found. |
| **Terminal escape sanitization** | `ui::sanitize` strips C0/C1 control characters and escape sequences from untrusted filenames, buffer lines, shell output, and status messages before rendering. | **Sound.** |
| **Skip-list secret isolation (`G26`)** | `Buffer::may_be_skip_listed()` gates `state.json` history persistence, crash-recovery journaling, and implicit clipboard sync. | **2 Bugs Found:** `:file` leaves `classified == false` (**C-3**), and `History::add` clears `sensitive: true` when an entry is reused in a non-skip-listed buffer (**H-5**); `:bd` also leaves buffer text in `SearchTexts` (**H-5**). |
| **Persistent `state.json` hardening** | [persist/state.rs](file:///workspaces/vied/src/persist/state.rs#L48-L280) enforces `0700` dir / `0600` file modes, `O_NOFOLLOW` + `fstat` regular-file & `euid` ownership checks, 4 MiB read cap, and exclusive `flock` merge before atomic rename. | **Mostly Sound; minor hardening needed** (**L-3**): `state.lock` and `state.json.tmp` use fixed names without `O_NOFOLLOW` on `state.lock` / `O_EXCL` on `.tmp`. |
| **Regex & memory DoS caps** | `fancy-regex` uses 10 MiB DFA cap + 1,000,000 backtrack limit; `SearchTexts` caps per-buffer (64 MiB) and total (256 MiB) snapshots; background search worker isolates slow searches with `<C-c>` cancellation. | **2 Gaps Found:** `hlsearch` UI `O(cells * matches)` linear scan (**H-6**) and captured shell `over_limit` hang + `3 * limit` spike (**H-4**). |

---

## 5. Medium & Low Findings

### M-1 [Medium — Async State Race]: Async `:r {file}` (`read_done`) skips `modifiable` check and uses stale `read.below` line index

- **Location:** [filecmd.rs](file:///workspaces/vied/src/core/editor/filecmd.rs#L18-L24) and [filecmd.rs](file:///workspaces/vied/src/core/editor/filecmd.rs#L236-L277) (`PendingRead` / `Editor::read_done`)
- **Problem:** `:r {file}` checks `check_modifiable()` when dispatched, then loads asynchronously via `Effect::ReadFile`. While the read is in flight, the user is not blocked from editing or running `:set nomodifiable`. When `read_done` fires:
  1. It does not re-check `self.buffer().options().modifiable`, mutating a buffer that was made `nomodifiable`.
  2. If lines were deleted while the read was in flight (e.g. `:10r foo.txt` followed by `ggdG` reducing the buffer to 1 line), `insert_read_lines(read.below, ...)` clamps its rope byte offset internally, **but** lines 263–269 compute `first = LineIdx::new(read.below)` (`LineIdx(10)` on a 2-line buffer!), setting out-of-bounds `'[` / `']` change marks and moving the cursor from an unclamped base.
- **Recommended Fix:** Re-check `self.check_modifiable()` at the start of `read_done` (and verify `read.buffer == self.window.buffer()`, or target `read.buffer`), and clamp `let below = read.below.min(self.line_count());` before computing `insert_read_lines`, `first`, `last`, and marks.

---

### M-2 [Medium — Search Bug]: `*`, `#`, `g*`, `g#`, `gd`, and `gD` fail on tokens containing `<` or `>`

- **Location:** [search.rs](file:///workspaces/vied/src/core/editor/search.rs#L114-L156) (`word_search_pattern` / `escape_literal`)
- **Problem:** `escape_literal` prefixes every `c.is_ascii_punctuation() && c != '_'` with `\`. For `<` and `>` (reachable via `g*`/`g#` or when `iskeyword` includes `<`/`>` or punctuation tokens), `escape_literal` emits `\<` and `\>`, which `search::validate` explicitly rejects as `Construct::WordBoundaryEscape` (`"use \\b, not \\< or \\>"`). Worse, `start_word_search` calls `self.set_last_search(...)` *before* `compile`, clobbering `"/` and `hlsearch` with an uncompilable pattern.
- **Recommended Fix:** In `escape_literal`, escape only regex metacharacters (`\`, `.`, `+`, `*`, `?`, `(`, `)`, `|`, `[`, `]`, `{`, `}`, `^`, `$`) — never `<` or `>` — and validate/compile the pattern before mutating `last_search`.

---

### M-3 [Medium — `:s` Replacement Syntax]: Impossible to write literal `\$` (`\$$`) or end a delimited replacement with `\` before flags

- **Locations:**
  - [replace.rs](file:///workspaces/vied/src/core/search/replace.rs#L169-L177) (`perl_check`)
  - [substitute.rs](file:///workspaces/vied/src/core/ex/substitute.rs#L126-L148) (`take_replacement`)
- **Problem:**
  1. **`\$$` rejected:** `perl_check` rejects `\` followed by `$` unconditionally (`Construct::EscapedDollar`), even when the `$` is the start of `$$` (`\$$`). Because `Expander::default()` copies `\` literally (`\\$$` expands to `\\$`), **there is no replacement string in `vied` that produces a single `\` followed by `$`** (breaking common edits like `:s/\$/\$$/g` to escape `$` in Markdown, LaTeX, or shell scripts). Allowing `\` when followed by `$$` (advancing past `\` so the loop then validates `$$`) makes `\$$` expand cleanly to `\$` while still rejecting `\$1` and `\$` (single `$`).
  2. **Trailing `\` before closing delimiter:** `take_replacement` strips `\` before `delimiter` (`\/` -> `/`), **but keeps both backslashes of `\\` (`\\` -> `\\`)**. As a result, `:s#/#\\#g` replaces `/` with **two** backslashes (`\\`), while `:s#/#\#g` treats `#` as an escaped delimiter and consumes `g` into the replacement — making it **impossible** to replace text with a single trailing backslash when flags, a count, or `|` follow!
- **Recommended Fix:**
  - In `perl_check`, check `if rest.starts_with("\\$") && !rest.starts_with("\\$$")` before returning `EscapedDollar`.
  - Unescape `\\` -> `\` either in `take_replacement` or in `replace::expand` (consistent with `runtime/doc/pattern.md`), so `:s#/#\\#g` produces a single `\`.

---

### M-4 [Medium — Search History Bug]: `convert_separator` misparses `\\` followed by `/` or `?`

- **Location:** [cmdhistory.rs](file:///workspaces/vied/src/core/editor/cmdhistory.rs#L285-L305) (`convert_separator`)
- **Problem:** `convert_separator` tracks escapes with `let escaped = previous == Some('\\');` and unconditionally sets `previous = Some(c);`. After an escaped backslash `\\`, `previous` is still `Some('\\')`, so the next character is falsely treated as escaped! Recalling `/a\\?b` into `?` fails to escape `?` (`?a\\?b`), and recalling `?a\\/` into `/` fails to escape `/`.
- **Recommended Fix:** Track `let mut escaped = false;` as a boolean state (`if escaped { escaped = false; } else if c == '\\' { escaped = true; }`).

---

### M-5 [Medium — Ex Command Correctness]: `:{range}normal` over-executes when commands delete lines and drops lines on clipboard wait

- **Location:** [global.rs](file:///workspaces/vied/src/core/editor/global.rs#L384-L393) (`Editor::ex_normal`)
- **Problem:**
  1. `for line in call.line1.max(1)..=call.line2` clamps `LineIdx::new(line.min(self.line_count()) - 1)` instead of breaking when `line > self.line_count()`. In Vim, `:1,4normal dd` on a 4-line buffer stops after 2 iterations (leaving lines 2 and 4) because line 3 no longer exists; in `vied`, it runs 4 times and deletes the entire buffer.
  2. The loop checks `if self.clipboard_waiting() { break; }` without saving remaining lines (silently dropping the rest of the range if `+`/`*` is read), and does not break if a mapped/executed command opened a prompt, `:s///c` confirm state, or async shell job.
- **Recommended Fix:** Break immediately when `line > self.line_count()`, `self.prompt.is_some()`, `self.confirm.is_some()`, or `self.shell_running()`, and resume remaining `:normal` lines in `finish_clipboard_wait` (mirroring `PendingGlobal`).

---

### M-6 [Medium — Help / Buffer Lifecycle]: `:bdelete` (or `nohidden` unload) on a `:help` buffer permanently blanks that help page

- **Locations:**
  - [helpcmd.rs](file:///workspaces/vied/src/core/editor/helpcmd.rs#L157-L176) (`Editor::open_help_buffer`)
  - [buflist.rs](file:///workspaces/vied/src/core/editor/buflist.rs#L661-L678) (`Editor::finish_removal`)
  - [buffer.rs](file:///workspaces/vied/src/core/buffer.rs#L692-L703) (`Buffer::unload`)
- **Problem:** Running `:help` followed by `:bd` calls `buf.unload()`, which replaces `buf.text` with `TextBuffer::new()` (`LoadState::Unloaded`) while keeping `buf.help = Some((page, name))` in `self.buffers`. Every subsequent `:help` for that page finds the existing buffer via `b.help_page() == Some(topic.page)` and switches to it **without reloading `topic.page.text()`**, showing a permanently empty help window for the rest of the session.
- **Recommended Fix:** In `open_help_buffer`, reload `buf.set_help(topic.page, help_options())` whenever `buf.load_state() == LoadState::Unloaded` (or wipe unlisted help buffers on `:bdelete`).

---

### M-7 [Medium — Options / `:setglobal`]: `:setglobal` on window-local options mutates all inactive splits/tabs, and `:set history=N` skips immediate trim

- **Locations:**
  - [setcmd.rs](file:///workspaces/vied/src/core/editor/setcmd.rs#L167-L187) (`Editor::pin_local_values`)
  - [setcmd.rs](file:///workspaces/vied/src/core/editor/setcmd.rs#L215-L253) (`Editor::option_changed`)
- **Problem:**
  1. `pin_local_values` pins `OptionScope::Buffer` across *all* `self.buffers`, **but for `OptionScope::Window` it pins only `self.window`**, forgetting `self.tab.windows` and every window in `self.other_tabs`! Running `:setglobal nowrap` or `:setglobal nonumber` therefore immediately flips every non-current split and tab window that had not manually `:setlocal`'d that option, violating `:setglobal`'s contract that existing windows keep their effective value and only future windows inherit the new global default.
  2. In `option_changed`, lowering `:set history=5` updates `self.global_options.history` without calling `self.trim_histories()`. If the user immediately quits (`:q`), `editor.saved_state()` emits more entries than `editor.history_limit()`.
- **Recommended Fix:** Pin `OptionScope::Window` across `self.window`, `self.tab.windows.values_mut()`, and all `tab.windows` / `tab.active` in `self.other_tabs`. Call `self.trim_histories()` on `OptionId::History` in `option_changed`.

---

### M-8 [Medium — Ex Parser]: `parse_command` parses `+cmd` into an unused field, breaking `+file` names and silently ignoring `:e +10 file`

- **Locations:**
  - [ex/mod.rs](file:///workspaces/vied/src/core/ex/mod.rs#L194), [ex/mod.rs](file:///workspaces/vied/src/core/ex/mod.rs#L377-L387), and [ex/mod.rs](file:///workspaces/vied/src/core/ex/mod.rs#L454-L470) (`ParsedCommand::command_arg` / `take_plus_command`)
  - [differences.md](file:///workspaces/vied/runtime/doc/differences.md#L56)
- **Problem:** [differences.md](file:///workspaces/vied/runtime/doc/differences.md#L56) explicitly documents that `vied` omits `+cmd` on file commands (`:edit +10 file`). Yet `parse_command` calls `take_plus_command`, stripping any leading `+...` argument into `ParsedCommand::command_arg` — **a field that zero command handlers in the codebase read**!
  - `:e +10 foo.txt` silently drops `+10` with no error and opens `foo.txt` at line 1.
  - `:e +notes.txt` (a file whose name starts with `+`) strips `+notes.txt` as `command_arg`, leaving `args == ""`, which silently reloads the current buffer instead of opening `+notes.txt`!
- **Recommended Fix:** Either execute or reject `command_arg.is_some()` with an explicit `vied: +cmd is not supported` error (matching how unsupported `++opt` values fail loudly rather than being silently eaten).

---

### M-9 [Medium — Window Commands]: `:split ++opt` drops options without a filename and leaks a split window when `++opt` is invalid

- **Location:** [wincmd.rs](file:///workspaces/vied/src/core/editor/wincmd.rs#L295-L315) and [wincmd.rs](file:///workspaces/vied/src/core/editor/wincmd.rs#L342-L355) (`ex_split` / `split_window`)
- **Problem:**
  1. `let file = (!call.command.args.is_empty()).then_some(call);` checks only `args.is_empty()`, ignoring `call.command.file_options`, so `:split ++enc=latin1` silently drops `++enc=latin1`.
  2. `split_window` creates and focuses the new split window *before* calling `self.ex_edit(call)?`. If `:split ++enc=bogus foo.txt` (or `:split a b`) fails validation in `ex_edit`, the error is returned **after** the extra split window has already been added to the layout.
- **Recommended Fix:** Validate `call.command.file_options` and single-filename arguments *before* mutating `self.tab.layout`, and check `!call.command.args.is_empty() || !call.command.file_options.is_empty()`.

---

### M-10 [Medium — Layout Geometry]: `<C-w>r` / `<C-w>R` miscomputes rightmost vertical separator width, and `:resize` ignores `laststatus=0`/`1`

- **Location:** [frame.rs](file:///workspaces/vied/src/core/layout/frame.rs#L1005), [frame.rs](file:///workspaces/vied/src/core/layout/frame.rs#L1043), and [frame.rs](file:///workspaces/vied/src/core/layout/frame.rs#L1079-L1114) (`Layout::set_size`, `Layout::change_size`, `Layout::rotate`)
- **Problem:**
  1. In `vied`'s layout model, every vertical child except the rightmost reserves 1 cell of its `width` for a vertical separator (`rightmost` flag in `collect_rects`). `Layout::rotate` (`<C-w>r` / `<C-w>R`) permutes `children` in a `SplitKind::Vertical` **without transferring the 1-cell separator allowance**: if a 1-column rightmost window (`frame.width == 1`, usable text width `1`) is rotated left into a non-rightmost position, its `frame.width` stays `1` (`rect.width = 1 - 1 = 0`), collapsing its text area to **0 columns** while the new rightmost window unexpectedly gains 1 text column.
  2. `Layout::set_size` and `Layout::change_size` hardcode `StatusLines::Always` (`border = 1` for vertical resizing), so under `:set laststatus=0` (or `laststatus=1` with a single window), `:resize N` sets the window height to `N + 1` text rows instead of `N`.
- **Recommended Fix:** Preserve each child's usable text width across `Layout::rotate` in `SplitKind::Vertical` (or pass `StatusLines` into `set_size` / `change_size` and adjust the old/new rightmost frame widths during vertical rotation when possible).

---

### M-11 [Medium — Error Reporting]: `Dispatcher` silently drops `:Config reload`, `:cd`, and directory completion when `FILE_QUEUE` is full

- **Location:** [dispatch.rs](file:///workspaces/vied/src/app/dispatch.rs#L321-L349) (`Dispatcher::send`)
- **Problem:** When `self.files.try_send(...)` fails (`FILE_QUEUE` full or closed), `Effect::LoadFile` and `Effect::WriteFile` properly synthesize `Event::FileLoadFailed` / `Event::FileWriteFailed` back to the editor, whereas `Effect::LoadConfig` (`:Config reload`), `Effect::ListDirectory` (`<Tab>` completion), and `Effect::CheckDirectory` (`:cd`) fall through to `_ => {}`, silently dropping the user's command with no status-line message or `tracing::warn!`.
- **Recommended Fix:** Emit `Event::ConfigFailed`, `Event::DirectoryChecked { result: Err(...) }`, and `Event::DirectoryListed` (or log + surface a busy error) instead of silently dropping those effects.

---

### M-12 [Medium — Public Module-Boundary Contracts]: `SearchTexts::get_from` silent offset fallback and missing `#[requires]` on `Keymaps::lookup`

- **Locations:**
  - [cache.rs](file:///workspaces/vied/src/core/search/cache.rs#L248-L262) (`SearchTexts::get_from`) and [substitute.rs](file:///workspaces/vied/src/core/search/substitute.rs#L107-L122) (`Haystack::from_offset`)
  - [mapping.rs](file:///workspaces/vied/src/core/keymap/mapping.rs#L644-L648) (`Keymaps::lookup`)
- **Problem:**
  1. `SearchTexts::get_from` is a `pub fn` whose rustdoc states: *"If `base` is past the end or not on a character boundary, the whole buffer is returned."* Its internal caller in `substitute.rs` immediately passes the returned slice to `Haystack::from_offset(slice, base)`, which **adds `base` to every match offset** assuming `slice` started at `base`! Any external caller following `get_from` + `Haystack::from_offset` with an unaligned `base` gets silently shifted/out-of-bounds byte offsets. `get_from` should either enforce `#[requires(base <= text.len_bytes() && text.is_char_boundary(base), ...)]` and return `(SearchText, usize)` (the actual start byte offset: `(self.get(id, text), 0)` on release fallback with `violation::report`), or return `Option<SearchText>`.
  2. `Keymaps::lookup` is a `pub fn` whose rustdoc requires `keys` to be pre-simplified (`KeyInput::simplified`), unlike `define`, `unmap`, and `list` which simplify internally, yet `lookup` lacks a `#[requires(keys.iter().all(|k| *k == k.simplified()), "lookup keys must be simplified")]` contract ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §7.2).

---

### Low-Severity Findings

- **L-1 [Low — Wrong Buffer Number in `E141`]:** In [filecmd.rs](file:///workspaces/vied/src/core/editor/filecmd.rs#L121-L128) (`ex_write_all`), `for (n, (_, b)) in self.buffers.iter().enumerate()` formats `NoFileNameForBuffer { number: n + 1 }` using the `SlotMap` iteration index `n + 1` instead of `b.number()`, printing the wrong buffer number after any `:bwipeout`.
- **L-2 [Low — Coding Standards Rule 7 / §5.3]:** [commands.rs](file:///workspaces/vied/src/core/ex/commands.rs#L47-L49) puts `#[allow(missing_docs)]` without an explanatory comment on `pub enum CommandId` (~85 undocumented public variants), conflicting with Mandatory Rule 7 (*"All public items have `///` rustdoc"*) and [AGENTS.md](file:///workspaces/vied/AGENTS.md) §5.3 (*"Do not suppress lints with `#[allow(...)]` to make checks pass"*).
- **L-3 [Low — `state.json` Lock/Temp Hardening]:** In [persist/state.rs](file:///workspaces/vied/src/persist/state.rs#L84-L115) and [persist/state.rs](file:///workspaces/vied/src/persist/state.rs#L261-L273), `open_lock` opens `state.lock` via `fs::OpenOptions` without `O_NOFOLLOW`, and `write_atomic` opens a fixed `state.json.tmp` path with `create(true).truncate(true)` rather than `O_NOFOLLOW` / unique per-PID temp naming; `usize as u64` casts at lines 173 and 220 should also use `u64::try_from(...).unwrap_or(u64::MAX)`. (Risk is low because `ensure_dir` verifies `0700` directory ownership first, but matching `files/write.rs`'s `O_NOFOLLOW` + unique temp-file discipline is cleaner.)
- **L-4 [Low — Ex Range Chaining]:** In [range.rs](file:///workspaces/vied/src/core/ex/range.rs#L254-L258) (`parse_item`), chained search addresses after another address check only `Some('/' | '?')`, omitting `\/`, `\?`, and `\&` (e.g. `:/foo/\/d` fails with trailing characters whereas Vim chains `\/` just like `//`).
- **L-5 [Low — Crate-Root Dependency Doc Drift]:** The `# Dependencies` table in [lib.rs](file:///workspaces/vied/src/lib.rs#L31-L34) lists only M1's uses of `rustix` and `serde_json`, omitting M2's `flock(2)` and `state.json` persistence in `persist::state` ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §3).

---

## 6. Prioritized Remediation Checklist

1. **Eliminate panics & contract violations first (`C-1`, `C-2`):**
   - Add `self.clamp_cursor()` in `ask_next_match`, `search_done` (`SearchOutcome::Preview`), and `close_search_prompt`; add unit/regression tests for `:%s/$/x/c`, `:%s/\p{Mn}//c`, and `incsearch` `/$` on non-empty lines.
   - Replace `text.max(1) + border` with `saturating_add` in `Layout::set_size` and guard `Layout` dimensions; add a regression test for `:resize 18446744073709551615`.
2. **Close data-safety & crash-recovery bugs (`C-3`, `H-1`, `H-2`, `M-1`):**
   - Add `E95` duplicate-buffer checks to `:file` and `:saveas`; clear file fingerprint and classify/recover the new path immediately in `:file`.
   - Retain `RecoveryInfo` on non-current buffers loaded by `-o`/`-O`/`-p` so `E325` prompts when entering those windows, and clamp all windows showing a reloaded buffer.
   - Block `ready_for_check()` while `confirm.is_some() || output.is_some() || shell_running()`.
   - Re-check `modifiable` and clamp `read.below` in `read_done`.
3. **Fix process/signal lifecycles & UI `hlsearch` scaling (`H-3`, `H-4`, `H-6`):**
   - Select on shutdown signals / `CancellationToken` during terminal handoff and check `enable_raw_mode()?` before `read_key()`.
   - Abort captured shell jobs immediately when combined output exceeds `limit` (without waiting for EOF or pre-extending `3 * limit`), and terminate/reap the child process group on cancellation.
   - Switch `SearchMatches::style` from linear `.any()` to binary search (`partition_point`).
4. **Harden skip-list isolation & Perl regex subset (`H-5`, `H-7`):**
   - Keep `sensitive: true` sticky across duplicate history insertions in `History::add`, and evict `SearchTexts` on `:bdelete` / `Leave::Unload`.
   - Fix `(?#...)` escape handling, `[\b-\r]` class range newline detection, and `{,}` rejection in `search::validate`.
5. **Clean up medium/low Ex, option, layout, and doc items (`M-2`–`M-12`, `L-1`–`L-5`).**
