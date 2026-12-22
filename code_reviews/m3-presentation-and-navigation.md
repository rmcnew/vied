# Code Review: Milestone M3 — Presentation and Navigation

- **Commit Reviewed:** `23766b8e59f4c6f29527abda90048be48f76d620c8c61f2779733bb82c5178e5` (`M3 'Presentation and navigation' implementation`)
- **Branch:** `m3-presentation-and-navigation` (155 files changed, +22,272 / −568 lines)
- **Reference Specifications:**
  - [implementation_plan_2026-12-16.md](file:///workspaces/vied/plans/implementation_plan_2026-12-16.md) (§3, §7 Phases M3.0–M3.8, §17)
  - [initial_design_2026-12-13.md](file:///workspaces/vied/designs/initial_design_2026-12-13.md) (§6–§9, §14, §17–§25)
  - [AGENTS.md](file:///workspaces/vied/AGENTS.md) and [rust-instructions.md](file:///workspaces/vied/rust-instructions.md)

---

## 1. Executive Summary

Milestone M3 delivers the presentation and navigation subsystems of `vied`: kitty keyboard protocol disambiguation and named `[keymap.<mode>]` actions, tree-sitter syntax highlighting across 20 statically compiled grammars with incremental background parsing and a 4 ms per-frame highlight budget, built-in and user TOML themes downsampled across truecolor / 256-color / 16-color palettes, configurable status lines, line-number and mark sign gutters, `cursorline`, `listchars`, `showcmd`, `matchparen`, OSC 2 terminal titles, full SGR mouse support (cursor placement, Visual drag, split-border drag, wheel scrolling), a scrollable `-- More --` output view, a lazy `.gitignore`-aware `[Tree]` file browser with filesystem watches (`notify`) and safe create/rename/delete/copy operations, and a dedicated-thread `nucleo-matcher` fuzzy picker (`:Pick files|buffers|recent|grep|commands|help`) with syntax-highlighted previews and persistent recent-file state.

Architectural boundaries remain strictly enforced: [layering.rs](file:///workspaces/vied/tests/layering.rs) verifies the new `picker` service isolation alongside `core` and `ui`; [error_types.rs](file:///workspaces/vied/tests/error_types.rs) verifies every `thiserror` enum (`SyntaxError`, `ThemeError`, `PresentationConfigError`) rolls up into `vied::Error`; and the repository compiles with **zero warnings**, **zero `unsafe` blocks**, **zero `.unwrap()` / `.expect()` in production code**, 932 passing unit tests, 122 passing doctests, 20 per-language syntax `insta` snapshots, Vim 9.1 differential editing tests, and 20 PTY end-to-end tests.

Deep review of all 155 changed files uncovered **1 Critical**, **4 High**, **6 Medium**, and **4 Low** issues that should be addressed to harden M3:

1. **Buffer State Corruption & Crash-Recovery Loss on File-Tree Operations (`C-1`):**
   - `Editor::tree_operation_done` reports `Err(reason)` on the command line **without returning**, unconditionally executing the success branch! Failed `Rename` and `Remove` operations in `[Tree]` falsely rename or delete open buffers in memory, log bogus `"renamed"` / `"deleted"` messages, create duplicate-location buffers (breaking `E95` and `PersistService` `flock`), and set up `:w!` to clobber existing files.
   - Even when a `[Tree]` rename *succeeds* on a modified buffer whose edits were already flushed to `PersistService`, `buffers_follow_rename` emits no journal/recovery migration, leaving unsaved changes stranded under the old path's BLAKE3 recovery directory until another edit is typed.
2. **Mode, Buffer, & Navigation Invariant Violations (`H-1`, `H-2`):**
   - Clicking or dragging the mouse across windows (or invoking `<Leader>e` / `<C-w>`) while in `Mode::InsertNormal` (`<C-o>`) fails to end the active `InsertSession`, allowing `resume_insert()` on the next key to enter `Mode::Insert` inside `nomodifiable` `[Tree]` or `:help` buffers (`H-1`).
   - `:Pick` and `:Tree` call `Editor::edit_location`, which treats selecting a file already displayed in the current window as `:edit` (reload from disk) — failing with `E37` when the current buffer has unsaved edits (e.g. picking a `:Pick grep` match in the current file!), wiping the undo tree and marks on clean buffers, and jumping the cursor in the *wrong* buffer after `E37` under `:set nohidden` (`H-2`).
3. **Syntax Starvation, Worker Head-of-Line Blocking, & Injection Bugs (`H-3`, `H-4`):**
   - When two split windows view different line ranges of the same buffer and the 4 ms highlight budget expires, `SyntaxWorker` stores at most one pending `HighlightJob` per `BufferId` (`HashMap<BufferId, HighlightJob>`), overwriting the first window's job while `BufferSyntax::cache.requested` suppresses re-requesting it — leaving the first split permanently unhighlighted until the next buffer edit (`H-3`).
   - `find_injections` looks up the host language's `Injections` policy by scanning `Languages`'s alphabetical `BTreeMap` for the first entry matching `host.grammar`. Defining any custom `[languages.astro] grammar = "html"` or `[languages.apib] grammar = "markdown"` (defaulting to `Injections::None`) **silently disables injections for all HTML or Markdown files**, while multi-range injected AST nodes bleed captures across excluded host bytes (`H-4`).
4. **Security, Availability, & Edge-Case Hardening (`M-1`–`M-6`, `L-1`–`L-4`):**
   - OSC 2 terminal title bypasses `ui::sanitize`, allowing Unicode `Cf` bidirectional override spoofing (`U+202A..=U+202E`, `U+2066..=U+2069`, design `G15`/`G25`) and splitting multi-codepoint grapheme clusters in `truncate_middle` (`M-1`).
   - Fallback live grep (`grep -rnIF`) omits `-D skip` (`--devices=skip`), hanging on named pipes (FIFOs) or device nodes where `rg` is unavailable (`M-2`).
   - `:edit`, `:buffer`, `:bnext`, `<C-^>`, and `<C-o>` executed inside `[Tree]` overwrite the `[Tree]` buffer in place, turning the 30-column `fixed_width` sidebar into an ordinary file window and allowing duplicate `[Tree]` panels (`M-3`).
   - `mouse_active()` keeps terminal mouse capture enabled during the picker, confirmation prompts, `Mode::CommandLine`, and `-- More --` output view even though `handle_mouse()` ignores all events there (`M-4`).
   - Byte-level glob matching in `core::syntax::glob` mis-handles multi-byte UTF-8 characters on `?` and `[...]` (`M-5`), and `:Config reload` misses `[syntax]` limit updates and newly added filetype rules (`M-6`).

---

## 2. Verification & Plan Compliance Matrix

### 2.1 Mandatory Verification Commands ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §15)

| Check | Command | Result |
|-------|---------|--------|
| Formatting | `cargo fmt -- --check` | **PASS** |
| Clippy (`unwrap_used` & `expect_used` denied) | `cargo clippy --locked --all-targets --all-features -- -D warnings -D clippy::unwrap_used -D clippy::expect_used` | **PASS** (0 warnings) |
| Rustdoc build (`-D warnings`) | `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features` | **PASS** (0 warnings) |
| Documentation tests | `cargo test --locked --doc --all-features` | **PASS** (122 doctests) |
| Unit, Vim differential, PTY, layering, error-type, CLI, file-change, & bench smoke tests | `cargo test --locked --all-targets --all-features` | **PASS** for all M3 & crate suites (932 lib unit tests, 19 `file_changes`, 20 `pty`, 7 `layering`, 2 `error_types`, 4 `cli`, 3 `editing`, `baseline` bench); **1 pre-existing sandbox failure** in [env_conformance.rs](file:///workspaces/vied/tests/env_conformance.rs#L153) (see note below) |
| Release-mode contract fallback suite | `cargo test --release --locked --test release_contracts` | **PASS** (7 tests, including `tree::rows_cannot_nest_under_a_file` and `picker::preview_clamps_an_inverted_range`) |
| Single `crossterm` version check | `cargo tree --locked --duplicates -e normal` | **PASS** (single `crossterm v0.29.0`; only `syn` v2/v3 duplicated across build/proc-macros) |
| Vulnerability audit | `cargo audit` / `cargo audit --no-fetch --stale` | **PASS against local DB** (0 vulnerabilities across 337 dependencies / 1,673 advisories; live fetch blocked by read-only sandbox — see note below) |
| `unsafe` & `#[allow]` audit | Repository-wide scan of `src/`, `tests/`, `benches/` | **PASS** (0 `unsafe` blocks; only 2 commented feature-cfg `#[allow]`s in [grammar.rs](file:///workspaces/vied/src/core/syntax/grammar.rs#L333-L372) and 1 test-only cast `#[allow]` in [tree.rs](file:///workspaces/vied/src/core/syntax/tree.rs#L759)) |

> **Environment / Sandbox Notes ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §15):**
> 1. `tests/env_conformance.rs::local_read_only_follows_the_users_write_access` ([env_conformance.rs](file:///workspaces/vied/tests/env_conformance.rs#L153)) failed with `assertion left == right failed: left: true, right: false` because the review sandbox runs as `uid 0` while bind-mounting `/etc/hosts` read-only (`EROFS`), violating the M0 test's assumption that `root` has `W_OK` write permission on `/etc/hosts`. All 7 other `env_conformance` tests pass, and `env_conformance.rs` was untouched by M3.
> 2. Plain `cargo audit` exited with `error: couldn't fetch advisory database: I/O operation failed: failed to obtain lock file '/root/.cargo/advisory-db.lock' -> attempted to take an exclusive lock on a read-only path` because `/root/.cargo` is mounted read-only with network disabled in the sandbox. Running `cargo audit --no-fetch --stale` against a `/tmp` copy of `/root/.cargo/advisory-db` (dated 2026-12-22, 1,673 advisories) scanned all 337 crate dependencies in `Cargo.lock` and reported **0 vulnerabilities**.

### 2.2 Milestone M3 Phase Coverage ([implementation_plan_2026-12-16.md](file:///workspaces/vied/plans/implementation_plan_2026-12-16.md) §7)

| Phase | Scope | Status & Review Assessment |
|-------|-------|----------------------------|
| **M3.0** | Kitty keyboard protocol (`DISAMBIGUATE_ESCAPE_CODES`), simplified/exact key matching, named actions in `[keymap.<mode>]`, `<Leader>` defaults (`e`, `E`, `f`, `b`, `r`, `/`, `:`), `state.json` v1 `recent_files` | Cleanly implemented in [ui/chrome.rs](file:///workspaces/vied/src/ui/chrome.rs), [keymap/mapping.rs](file:///workspaces/vied/src/core/keymap/mapping.rs), [editor/mappings.rs](file:///workspaces/vied/src/core/editor/mappings.rs), and [core/state.rs](file:///workspaces/vied/src/core/state.rs). Named actions bypass `<C-o>` insert-normal cleanup (**H-1**). |
| **M3.1** | Filetype detection (extension, filename, glob, shebang, modeline), `:set filetype`, `[languages.<name>]` config, language-local indent & `commentstring` | Solid precedence rules and safe modeline parser in [core/syntax/language.rs](file:///workspaces/vied/src/core/syntax/language.rs); UTF-8 byte-matching bug in [core/syntax/glob.rs](file:///workspaces/vied/src/core/syntax/glob.rs) (**M-5**) and `:Config reload` gap for newly added patterns (**M-6**). |
| **M3.2** | Tree-sitter integration (20 grammars behind `lang-*` features), incremental edits, `SyntaxWorker`, `HighlightCache`, 4 ms frame budget, `[syntax]` limits, 1-level injections (HTML & Markdown) | Strong pure-core / background-worker split and 20 per-language snapshots; multi-window highlight starvation + `MATCH_LIMIT` requeue waste + single-loop head-of-line blocking (**H-3**), and alphabetical `Grammar` injection hijack + multi-range capture bleed (**H-4**). |
| **M3.3** | Built-in TOML themes (`dark`, `light`, `ansi`), user themes (`$XDG_CONFIG_HOME/vied/themes/*.toml`), `[theme]` overrides, `:colorscheme`, `ColorDepth` downsampling | Clean `Oklab`/perceptual downsampling and path-traversal rejection; `@capture` `link` targets skip dotted-prefix & attribute fallbacks (**L-1**). |
| **M3.4** | Configurable `[statusline]` (`mode`, `env`, `file`, `flags`, `filetype`, `encoding`, `position`), width degradation, active/inactive styling | Matches design §6.2 and degrades gracefully on narrow splits. |
| **M3.5** | Gutter (`number`, `relativenumber`, `numberwidth`, `signcolumn` with marks), `cursorline`, `list` & `listchars`, `showcmd`, `matchparen`, `synmaxcol`, `title`/`titlelen`, scrollable output view | Comprehensive rendering and snapshot coverage; OSC 2 title misses Unicode `Cf` BiDi sanitization and grapheme-safe middle truncation (**M-1**), and `'synmaxcol'` docs say bytes instead of display columns (**L-3**). |
| **M3.6** | SGR mouse capture gated by `'mouse'`, click cursor placement & window focus, Visual drag, split/status-line border drag, wheel scrolling, Shift passthrough | Clean hit-testing and separator drag; `<C-o>` (`Mode::InsertNormal`) click/drag violates `nomodifiable` and leaks `InsertSession` (**H-1**), and `mouse_active()` / `handle_mouse()` disagree on picker, prompts, `c`, and `r` (**M-4**). |
| **M3.7** | File tree (`:Tree [toggle\|focus\|close\|reveal]`, `fixed_width` panel), lazy `ListTree` with nested `.gitignore`, `notify` watches, create/rename/delete/copy with buffer tracking | Critical missing `return` on failed `TreeOperationDone` + missing crash-recovery migration on rename (**C-1**), current-buffer `:Tree` open triggers reload / `E37` (**H-2**), `:e`/`:b`/`<C-^>`/`<C-o>` hijack `[Tree]` window (**M-3**), and minor `Frame::equalize` `fixed_width` math (**L-2**). |
| **M3.8** | Dedicated-thread `nucleo-matcher` picker (`:Pick files\|buffers\|recent\|grep\|commands\|help`), streaming `ignore::WalkParallel` / `rg` / `fd` / `find` / `grep`, syntax-highlighted preview, skip-list `recent_files` filtering | Excellent streaming cancellation, skip-list filtering, and `<50 ms` 100k-file benchmark; picking current file triggers reload / `E37` and wrong-buffer jump under `nohidden` (**H-2**), and fallback `grep -r` lacks `-D skip` for FIFOs/devices (**M-2**). |
| **Exit Criteria** | NFR-1 (`p99 < 5 ms` typing on highlighted 1M-line file), `<50 ms` first picker results on 100k files, all 20 grammars highlighted, full mouse/tree/picker workflows | Benchmarks recorded in [implementation_plan_2026-12-16.md](file:///workspaces/vied/plans/implementation_plan_2026-12-16.md#L1217-L1242) (`p99 = 1.66 ms` on 1M-line file; `24.6 ms` first 100k-file picker results) and exercised by [benches/baseline.rs](file:///workspaces/vied/benches/baseline.rs) and [tests/pty.rs](file:///workspaces/vied/tests/pty.rs). |

---

## 3. Critical & High-Severity Findings

### C-1 [Critical — Buffer State Corruption & Crash-Recovery Loss]: `Editor::tree_operation_done` mutates open buffers even when the filesystem operation failed, and succeeded renames strand crash-recovery journals

- **Locations:**
  - [src/core/editor/tree.rs](file:///workspaces/vied/src/core/editor/tree.rs#L438-L476) (`Editor::tree_operation_done`)
  - [src/core/editor/tree.rs](file:///workspaces/vied/src/core/editor/tree.rs#L519-L570) (`Editor::buffers_follow_rename` and `Editor::buffers_follow_removal`)
  - [src/persist/service.rs](file:///workspaces/vied/src/persist/service.rs#L371-L408) (`PersistService::claim`)
- **Problem:**
  1. **Missing `return` on `Err(reason)` corrupts open buffers on every failed `[Tree]` operation:**
     In `Editor::tree_operation_done` ([src/core/editor/tree.rs](file:///workspaces/vied/src/core/editor/tree.rs#L444-L472)):
     ```rust
     if let Err(reason) = result {
         self.error(format!("vied: {reason}"));
     }
     let env = ...;
     // Even a failed operation may have done part of its work.
     match operation {
         TreeOperation::Rename { from, to } => {
             self.buffers_follow_rename(from, to);
             self.forget_in_trees(from);
             self.info(format!("\"{}\" renamed to \"{}\"", from.path, to.path));
             self.reveal_in_current_tree(&to.path);
         }
         TreeOperation::Remove { location, .. } => {
             self.buffers_follow_removal(location);
             self.forget_in_trees(location);
             self.info(format!("\"{}\" deleted", location.path));
         }
         ...
     ```
     Because the `if let Err(reason) = result` block does **not** return (and `self.info(...)` only skips overwriting `self.message` when an error is already displayed, while still pushing the success text to `self.message_history` for `:messages`):
     - **Failed `Rename` (`r` in `[Tree]`):** Suppose `a.txt` is open in a buffer and the user presses `r` in `[Tree]` and types `b.txt`, which already exists (`nothing_at` in [src/files/tree.rs](file:///workspaces/vied/src/files/tree.rs#L308-L320) immediately fails with `"/project/b.txt already exists"` without touching disk — or `rename` fails with `EACCES`, `EINVAL` moving `dir` into `dir/sub`, or `Dispatcher` queue full at [src/app/dispatch.rs](file:///workspaces/vied/src/app/dispatch.rs#L402-L412)). `buffers_follow_rename` **still renames `a.txt`'s buffer in memory to `b.txt`** (`buf.moved(b.txt)`):
       - `a.txt` remains on disk untouched, while the editor now believes its buffer is `b.txt` with `a.txt`'s stale `FileFingerprint`.
       - If `b.txt` was *also* open in another buffer, two `BufferId`s now own `Location("/project/b.txt")` simultaneously (violating `E95` uniqueness and causing `PersistService` to collide on its own `flock` lock and downgrade to `[unprotected]`).
       - Running `:w!` clobbers `b.txt` with `a.txt`'s contents!
     - **Failed `Remove` (`d` in `[Tree]`):** If deleting a file or directory fails (`EACCES`, read-only filesystem, or busy `FileService`), `buffers_follow_removal` **still deletes every unmodified open buffer** under `location` even though the files were never deleted on disk.
     - **Failed `Create` / `Copy` (`a` / `c` in `[Tree]`):** Appends false `"created"` / `"copied"` entries into `:messages` and triggers `reveal_in_current_tree` on a target that failed.
     *(Note: re-listing `operation.changed_directories()` after an error IS desirable because a multi-file directory copy/delete may have partially modified disk before failing, **but** buffer identity updates, `forget_in_trees`, `self.info(...)`, and `reveal_in_current_tree` must only run when `result.is_ok()`!)*
  2. **Crash-recovery loss when renaming a modified buffer via `[Tree]`:**
     Even when `TreeOperation::Rename { from, to }` *succeeds*, consider a buffer for `a.rs` with unsaved edits that have already been flushed to `PersistService` (`buf.has_journal() == false`). `buffers_follow_rename` calls `buf.moved(to)`, `UnwatchFile`, `ClassifyFile`, and `WatchFile`, **but emits no `Effect::Journal` or recovery-directory migration**.
     - `PersistService` ([src/persist/service.rs](file:///workspaces/vied/src/persist/service.rs#L384-L386)) only learns a buffer's new `Location` when a *new* `JournalBatch` arrives, and when it eventually does, `self.forget(buffer, false)` closes the old `a.rs` recovery directory **without removing it from disk** (`remove = false`).
     - Meanwhile, `RecoveryRegistry` (used by the `SIGTERM`/`SIGHUP` signal handler for final snapshots) still maps `buffer` to `a.rs`'s old location until `publish_recovery()` runs after classification, and if `vied` crashes (`SIGKILL` / power loss / panic) before the user makes *another* edit in `b.rs`, **`b.rs` has zero recovery directory on disk** (the user's unsaved work is stranded under `BLAKE3(a.rs)`, which instead triggers a stale `E325` if `a.rs` is ever created again).
- **Recommended Fix:**
  1. In `Editor::tree_operation_done`, on `Err(reason)`: call `self.error(format!("vied: {reason}"))`, refresh `operation.changed_directories()` so any partial recursive filesystem changes are reflected in the tree listing, and **`return;` before the `match operation` block**.
  2. When `buffers_follow_rename` renames a modified buffer (`buf.is_modified()`), discard the old path's recovery directory (`remove = true` on the old recovery entry) and immediately queue a full snapshot `JournalBatch` for the new `Location` once `ClassifyFile` confirms the new path is not skip-listed (mirroring `:saveas` / `:file` recovery migration).

---

### H-1 [High — Mode & `nomodifiable` Invariant Violation]: Mouse clicks/drags and named actions during `Mode::InsertNormal` (`<C-o>`) leak `InsertSession` and enter Insert mode in `nomodifiable` buffers

- **Locations:**
  - [src/core/editor/mouse.rs](file:///workspaces/vied/src/core/editor/mouse.rs#L155-L185) (`Editor::mouse_press`)
  - [src/core/editor/mouse.rs](file:///workspaces/vied/src/core/editor/mouse.rs#L208-L225) (`Editor::mouse_drag`)
  - [src/core/editor/normal.rs](file:///workspaces/vied/src/core/editor/normal.rs#L40-L49) (`Editor::handle_normal_key` `Mode::InsertNormal` resume)
  - [src/core/editor/insert.rs](file:///workspaces/vied/src/core/editor/insert.rs#L1486-L1491) (`Editor::resume_insert`)
  - [src/core/editor/mappings.rs](file:///workspaces/vied/src/core/editor/mappings.rs#L259-L273) (`Editor::run_named_action`)
- **Problem:**
  `Mode::is_insert()` returns `true` only for `Mode::Insert | Mode::Replace`, returning `false` for `Mode::InsertNormal` (entered via `<C-o>` from Insert mode while `self.insert` still holds `Some(InsertSession)`).
  1. **Cross-window mouse click enters `Mode::Insert` inside `[Tree]` or `:help` (`nomodifiable`):**
     In `mouse_press` ([src/core/editor/mouse.rs](file:///workspaces/vied/src/core/editor/mouse.rs#L162-L167)):
     ```rust
     if window != self.tab.current {
         if self.mode.is_insert() {
             self.leave_insert(true);
         }
         let _ = self.enter_window(window);
     }
     ```
     If the user types `i<C-o>` in an ordinary buffer and clicks the `[Tree]` sidebar (or a `:help` split), `self.mode.is_insert()` is `false`, so `leave_insert` is skipped and the editor enters the `[Tree]` window **still in `Mode::InsertNormal`** with `self.insert` holding the previous buffer's `InsertSession` (`count`, `block`, `auto_indent`, `replaced`).
     On the very next Normal key in `[Tree]`:
     - Because `tree_takes_key` ([src/core/editor/tree.rs](file:///workspaces/vied/src/core/editor/tree.rs#L317)) checks `self.mode == Mode::Normal`, `[Tree]` keys like `<CR>`, `o`, `a`, `r`, `d`, `q` bypass `handle_tree_key` and run as ordinary Normal commands!
     - `handle_normal_key` ([src/core/editor/normal.rs](file:///workspaces/vied/src/core/editor/normal.rs#L44-L46)) then calls `self.resume_insert()`, which unconditionally sets `self.mode = session.kind` (`Mode::Insert` or `Mode::Replace`) **without checking `buffer.options().modifiable`**! The user is now in **Insert mode inside a `nomodifiable` `[Tree]` or `:help` buffer** with an `InsertSession` whose undo group, block coordinates, and repeat register belong to a different buffer.
  2. **Same invariant break via `<C-o><Leader>e` (`run_named_action`) or `<C-o><C-w>w`:**
     Pressing `<C-o><Leader>e` runs `NamedAction::TreeToggle` (focusing `[Tree]`) without calling `resume_insert()` (because `run_named_action` short-circuits before `handle_normal_key`) and without calling `leave_insert(true)`. Pressing `<C-o><C-w>h` focuses `[Tree]` and then immediately calls `resume_insert()` inside `[Tree]`, landing directly in `Mode::Insert` inside the `nomodifiable` `[Tree]` buffer!
  3. **`mouse_drag` leaks `self.insert` when entering Visual mode from `Mode::InsertNormal`:**
     In `mouse_drag` ([src/core/editor/mouse.rs](file:///workspaces/vied/src/core/editor/mouse.rs#L211-L218)), dragging to select text while in `Mode::InsertNormal` checks `if self.mode.is_insert() { self.leave_insert(true); }` (false!), then transitions `self.mode = Mode::Visual(VisualKind::Char)` while **leaking `self.insert = Some(...)`** — discarding counted-insert / block-insert completion, `".` register updates, and the `'^` mark.
- **Recommended Fix:**
  - Treat `self.mode.is_insert() || self.mode == Mode::InsertNormal` (or `self.insert.is_some()`) as an active insert session whenever switching windows in `mouse_press`, starting Visual selection in `mouse_drag`, or switching windows into a `nomodifiable` / special (`[Tree]` / `:help`) buffer.
  - Guard `Editor::resume_insert()` itself: if the current buffer is `!modifiable` or `BufferKind::FileTree` (or if the buffer changed since `<C-o>` started and cannot accept the pending block/counted insert), call `self.leave_insert(false)` and stay in `Mode::Normal` instead of entering `Mode::Insert` on a `nomodifiable` buffer.

---

### H-2 [High — Unintended Reload, `E37` Failure, & Wrong-Buffer Jump]: `:Pick` and `:Tree` reload (or fail with `E37`) when selecting the current buffer, and jump the cursor in the wrong buffer after `E37` under `nohidden`

- **Locations:**
  - [src/core/editor/files.rs](file:///workspaces/vied/src/core/editor/files.rs#L965-L1025) (`Editor::edit_location` / `Editor::edit_target`)
  - [src/core/editor/picker.rs](file:///workspaces/vied/src/core/editor/picker.rs#L368-L408) (`Editor::pick`)
  - [src/core/editor/tree.rs](file:///workspaces/vied/src/core/editor/tree.rs#L397-L420) (`Editor::tree_open`)
- **Problem:**
  Both `Editor::pick` (`PickTarget::File`) and `Editor::tree_open` open a chosen `Location` by calling `self.edit_location(location)`, which simply calls `self.edit_target(false, Some(location), None, None)` — the implementation of `:edit {file}`.
  1. **Selecting a result in the current buffer triggers `:edit` reload instead of reusing the buffer:**
     In `edit_target` ([src/core/editor/files.rs](file:///workspaces/vied/src/core/editor/files.rs#L990-L1018)), `let same = self.buffer().location() == Some(&location);` is checked *before* `existing`:
     - **Modified current buffer -> `E37` failure:** If the user edits `foo.rs` (unsaved changes), opens `:Pick grep` (`<Leader>/`), searches for a function in the project, and selects a match inside `foo.rs` (or selects `foo.rs` in `:Pick files`, `:Pick recent`, or `[Tree]`), `same` is `true` and `!bang` is `true`: `edit_target` **rejects the navigation with `E37: No write since last change (add ! to override)`**! (By contrast, if *another* buffer happened to be focused when `:Pick grep` opened, `same` is `false`, `existing` matches `foo.rs`, and `show_buffer` switches cleanly to the modified `foo.rs` without reloading or `E37`!)
     - **Unmodified current buffer -> destructive reload from disk:** If `foo.rs` is unmodified and the user picks a `:Pick grep` match in `foo.rs`, `same` is `true`, so `edit_target` calls **`self.reload(current)`** ([src/core/editor/files.rs](file:///workspaces/vied/src/core/editor/files.rs#L1009)), asynchronously reloading `foo.rs` from disk via `set_loaded` — **wiping the buffer's undo tree, local marks, and cached syntax highlights** just to jump to another line in the file already on screen!
  2. **Cursor jumps in the wrong buffer when `edit_location` fails under `:set nohidden`:**
     In `Editor::pick` ([src/core/editor/picker.rs](file:///workspaces/vied/src/core/editor/picker.rs#L381-L407)):
     ```rust
     if line.is_some() {
         self.set_pcmark();
     }
     self.edit_location(location);
     if let Some(line) = line {
         let position = Position::new(LineIdx::new(line), ByteCol::new(col.unwrap_or_default()));
         ...
         self.window.set_cursor(position);
         self.clamp_cursor();
         self.scroll_to_cursor();
     }
     ```
     `edit_location` returns `()` rather than `bool`. Under `:set nohidden` with unsaved changes in `dirty.rs`, picking `other.rs:500` in `:Pick grep` fails inside `can_abandon_current(false)` with `E37` and leaves `dirty.rs` active — **and then lines 385–406 unconditionally jump `dirty.rs`'s cursor to line 500** (having already overwritten `''` via `set_pcmark()`)!
- **Recommended Fix:**
  - Introduce a dedicated `Editor::open_or_focus_location(&mut self, location: Location) -> bool` helper for `:Pick` and `:Tree` (distinct from `:edit`'s reload semantics):
    - If `self.buffer().location() == Some(&location)` and the buffer is already loaded/loading, keep the current buffer in place without reloading and return `true`.
    - Otherwise delegate to `edit_target` (returning `true` only when the current window now displays `location`, and `false` if `can_abandon_current` / validation failed).
  - In `Editor::pick`, call `set_pcmark()` and move the cursor to `(line, col)` **only** when `open_or_focus_location` returns `true` (or before switching if `same` is true).

---

### H-3 [High — Multi-Window Highlight Starvation & Worker Head-of-Line Blocking]: Split windows viewing the same buffer starve off-budget highlights, `MATCH_LIMIT` loops redundantly, and long parses block all highlight jobs

- **Locations:**
  - [src/core/syntax/state.rs](file:///workspaces/vied/src/core/syntax/state.rs#L489-L547) (`BufferSyntax::prepare`)
  - [src/core/editor/syntax.rs](file:///workspaces/vied/src/core/editor/syntax.rs#L142-L172) (`Editor::prepare_draw`)
  - [src/app/syntax.rs](file:///workspaces/vied/src/app/syntax.rs#L88-L100) and [src/app/syntax.rs](file:///workspaces/vied/src/app/syntax.rs#L135-L249) (`SyntaxWorker::highlight` / `SyntaxWorker::run`)
  - [src/core/syntax/highlight.rs](file:///workspaces/vied/src/core/syntax/highlight.rs#L147-L210) (`highlight_lines`)
- **Problem:**
  1. **Permanent highlight starvation in split windows showing the same buffer:**
     `Editor::prepare_draw` iterates over every visible window in the tab and calls `syntax.prepare(buffer, text, lines, &mut stop)` with a shared 4 ms `HIGHLIGHT_BUDGET` across the frame. Suppose two splits show different regions of the **same `BufferId`** (e.g. Window A shows lines `0..30` and Window B shows lines `500..530`), and the 4 ms frame budget is exhausted (e.g. right after a theme change, a split open on a complex file, or a third heavy window):
     - Window A's `prepare` sees `found.complete == false`, pushes `0..30` into `self.cache.requested`, and emits `Effect::Highlight(job_A)`.
     - Window B's `prepare` sees `found.complete == false`, pushes `500..530` into `self.cache.requested`, and emits `Effect::Highlight(job_B)`.
     - In `Dispatcher`, both effects call `SyntaxWorker::highlight` ([src/app/syntax.rs](file:///workspaces/vied/src/app/syntax.rs#L88-L100)), which stores pending jobs in **`pending.highlights: HashMap<BufferId, HighlightJob>`** (at most **one** job per `BufferId`!). `job_B` **overwrites `job_A`** and sets `highlight_replaced = true`.
     - Meanwhile, `BufferSyntax` ([src/core/syntax/state.rs](file:///workspaces/vied/src/core/syntax/state.rs#L521-L527)) recorded `0..30` in `self.cache.requested`, so subsequent `prepare_draw` calls skip `0..30` (`is_requested(line) == true`) forever! Window A remains **permanently unhighlighted (or stuck on stale pre-edit spans)** until the user edits the buffer or changes `:colorscheme`.
  2. **Redundant worker spin when `MATCH_LIMIT` (`256`) is exceeded:**
     In `highlight_lines` ([src/core/syntax/highlight.rs](file:///workspaces/vied/src/core/syntax/highlight.rs#L200)), `complete` is set to `false` not only when `stop()` (the 4 ms time budget) triggers, **but also when `cursor.did_exceed_match_limit()` is `true`**. When `MATCH_LIMIT` (`256`) is exceeded within < 1 ms on a dense line:
     - `BufferSyntax::prepare` ([src/core/syntax/state.rs](file:///workspaces/vied/src/core/syntax/state.rs#L531-L546)) **discards `found` without storing its spans** and sends a `HighlightJob` to `SyntaxWorker`.
     - `SyntaxWorker` runs the **exact same `highlight_lines` function with the exact same `MATCH_LIMIT = 256`**, producing the exact same `complete: false` spans, which `BufferSyntax::highlighted` then stores anyway!
  3. **Head-of-line blocking & duplicate initial full parses in `SyntaxWorker`:**
     The doc comment on `SyntaxWorker` ([src/app/syntax.rs](file:///workspaces/vied/src/app/syntax.rs#L11-L16)) notes that highlights run ahead of parses, yet `SyntaxWorker::run` executes a single sequential loop awaiting one `tokio::task::spawn_blocking` task at a time ([src/app/syntax.rs](file:///workspaces/vied/src/app/syntax.rs#L142-L163)). While an initial full parse of a large file is running (which is **not** cancelled by edits because `job.is_incremental()` is `false`, and can run up to `parse_timeout = 10 s`), **every `HighlightJob` for every open buffer is blocked behind it**. Moreover, if the user types one character while that initial parse (`self.tree == None`) is in flight, `BufferSyntax` emits a *second* `ParseJob` with `tree: None` (`is_incremental() == false`), causing `SyntaxWorker` to run two back-to-back non-cancellable full parses from scratch.
- **Recommended Fix:**
  - Key `SyntaxWorker`'s pending highlight queue by `(BufferId, Range<usize>)` (or a `VecDeque<HighlightJob>` retaining all distinct line ranges for the latest `(generation, revision, version)` of each buffer, only dropping jobs whose `(generation, revision, version)` was superseded) so multiple splits of the same buffer never cancel each other's highlight ranges.
  - Separate `stopped_by_budget: bool` from `did_exceed_match_limit()` in `LineHighlights`: if `highlight_lines` finished without hitting `stop()`, store `found` immediately on the UI side without dispatching a duplicate `HighlightJob` to `SyntaxWorker`.
  - Run `HighlightJob`s on their own `spawn_blocking` lane (separately from long `ParseJob`s) so a slow initial parse in one buffer cannot block viewport highlighting in other buffers, and allow a newer full-parse (`tree: None`) job for the *same* `BufferId` to cancel an obsolete in-flight `tree: None` parse via `parse_replaced`.

---

### H-4 [High — Language Injection Hijack & Capture Bleed]: Custom `[languages.*]` entries sharing a grammar hijack host injections alphabetically, and multi-range injected captures bleed across excluded host bytes

- **Locations:**
  - [src/core/syntax/tree.rs](file:///workspaces/vied/src/core/syntax/tree.rs#L315-L322) (`parse_layer`)
  - [src/core/syntax/tree.rs](file:///workspaces/vied/src/core/syntax/tree.rs#L352-L378) (`find_injections`)
  - [src/core/syntax/highlight.rs](file:///workspaces/vied/src/core/syntax/highlight.rs#L173-L196) (`highlight_lines`)
  - [src/core/syntax/language.rs](file:///workspaces/vied/src/core/syntax/language.rs#L244-L280) (`Languages`)
- **Problem:**
  1. **Alphabetical `BTreeMap` lookup by `Grammar` hijacks injection rules globally:**
     `Languages` stores definitions in an alphabetical `BTreeMap<String, LanguageDef>`. `ParseJob` and `parse(...)` pass only `Grammar` (not the buffer's `filetype` / `LanguageDef`), so `find_injections` ([src/core/syntax/tree.rs](file:///workspaces/vied/src/core/syntax/tree.rs#L352-L356)) guesses the policy via:
     ```rust
     let policy = languages
         .iter()
         .find(|def| def.grammar() == Some(host.grammar))
         .map(|def| def.injections().clone())
         .unwrap_or_default();
     ```
     Because custom `[languages.<name>]` entries without an explicit `injections` field default to `Injections::None`:
     - If a user adds `[languages.astro] extensions = ["astro"] grammar = "html"` or `[languages.apib] extensions = ["apib"] grammar = "markdown"` to `config.toml`, `"astro"` sorts before `"html"` and `"apib"` sorts before `"markdown"` in the `BTreeMap`! `find_injections` finds `"astro"` / `"apib"` first, gets `Injections::None`, and **silently disables `<script>`/`<style>` injections in ALL `.html` files and inline/code-fence injections in ALL `.md` files**!
     - Conversely, configuring `injections = [...]` on `[languages.javascriptreact]` (`grammar = "javascript"`) or `[languages.typescriptreact]` has **zero effect** because `"javascript"` sorts before `"javascriptreact"`.
  2. **Injected captures bleed across excluded host bytes between ranges:**
     When an injected layer parses multiple disjoint ranges (`ranges.len() > 1` — e.g. a fenced code block inside a Markdown `> ` blockquote where `content_ranges` excludes the `> ` blockquote markers on each line, or `injection.combined` `<script>` blocks in HTML), a multi-line AST node in the injected tree (such as a multi-line comment `/* ... */`, string literal, or template literal) has `node.start_byte()` in range 1 and `node.end_byte()` in range 2, **spanning across the excluded host bytes in between**.
     In `highlight_lines` ([src/core/syntax/highlight.rs](file:///workspaces/vied/src/core/syntax/highlight.rs#L173-L196)), capture ranges `(node.start_byte(), node.end_byte())` are **never intersected with `layer.ranges()`**! Because injected layers have `Priority { layer: index > 0, ... }`, which always outranks the host layer (`layer: 0`), the injected comment/string style overwrites the host Markdown `>` blockquote markers or the HTML markup between combined `<script>` tags.
     Even worse, in `parse_layer` ([src/core/syntax/tree.rs](file:///workspaces/vied/src/core/syntax/tree.rs#L318-L321)):
     ```rust
     if parser.set_included_ranges(ranges).is_err() {
         let _ = parser.set_included_ranges(&[]);
     }
     ```
     In tree-sitter, `set_included_ranges(&[])` means **"parse the entire document from byte 0 to EOF"**, so if an injection query ever produces overlapping/unsorted ranges (`set_included_ranges` returns `Err`), `parse_layer` parses the **entire host buffer** as the injected language at `layer > 0`, completely clobbering the host document's syntax highlighting!
  3. **Unbounded injection query:**
     `find_injections` ([src/core/syntax/tree.rs](file:///workspaces/vied/src/core/syntax/tree.rs#L368-L374)) creates `QueryCursor::new()` without `set_match_limit` and iterates `matches.next()` over `host.tree.root_node()` without polling `stop()`, so `parse_timeout` and stale-revision cancellation cannot interrupt a slow injection query on a 10 MiB file.
- **Recommended Fix:**
  - Pass the root buffer's `Injections` policy (from its resolved `LanguageDef`, not looked up by `Grammar`) into `ParseJob` / `parse(...)`, and for nested layers look up the canonical language definition by `host.grammar.name()` (`languages.get(host.grammar.name())`).
  - If `parser.set_included_ranges(ranges)` returns `Err` for a non-empty `ranges` slice (an injected layer), skip that injection (`continue`) instead of falling back to `set_included_ranges(&[])`!
  - In `highlight_lines`, when `index > 0` (`!layer.ranges().is_empty()`), clip each capture `(start_byte, end_byte)` to the overlapping sub-ranges in `layer.ranges()` (via binary search on `layer.ranges()`) before pushing `RawSpan`s.
  - Check `if stop() { return Err(ParseError::Stopped); }` inside the `while let Some(m) = matches.next()` loop in `find_injections`.

---

## 4. Security & Privacy Assessment ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §11, Design §18, Plan §3 & §17)

| Security Surface | Implementation Reviewed | Verdict |
|------------------|-------------------------|---------|
| **Terminal escape & BiDi sanitization (`G15`, `G25`, Plan §3.1 #9)** | All buffer cells, gutter signs, status/tab lines, `[Tree]` entries, and picker items/previews pass through [ui/sanitize.rs](file:///workspaces/vied/src/ui/sanitize.rs) (neutralizing C0, DEL, C1, and Unicode `Cf` BiDi overrides `U+202A..=U+202E`, `U+2066..=U+2069`). However, OSC 2 terminal title construction in [display.rs](file:///workspaces/vied/src/core/editor/display.rs#L353) and [chrome.rs](file:///workspaces/vied/src/ui/chrome.rs#L156) uses `c.is_control()` instead of `ui::sanitize`. | **1 Gap Found (`M-1`):** Unicode `Cf` BiDi overrides (`U+202E` RLO, etc.) pass unsanitized into the terminal title, enabling Trojan Source filename spoofing in the window title bar. |
| **Picker external command execution (`A13`)** | [src/picker/mod.rs](file:///workspaces/vied/src/picker/mod.rs#L597-L639) (`file_commands`) and [src/picker/mod.rs](file:///workspaces/vied/src/picker/mod.rs#L727-L755) (`grep_commands`) spawn `rg`, `fd`, `find`, and `grep` directly via `CommandSpec` argv (no shell), pass `--no-config` to `rg`/`fd`, place the user query as a single argument after `-e`, and place `.` after `--`. `LocalEnv` spawns children in their own process group and kills `-pgid` on cancellation. | **No command/argument injection.** **1 Availability Gap (`M-2`):** Fallback `grep -rnIF` lacks `-D skip`, hanging if the workspace contains a FIFO or device node. |
| **Theme & language config path traversal** | [src/core/theme/mod.rs](file:///workspaces/vied/src/core/theme/mod.rs#L365-L378) (`is_theme_name`) and [src/core/syntax/language.rs](file:///workspaces/vied/src/core/syntax/language.rs#L540-L547) (`is_plain_name`) strictly restrict theme/language names to `[A-Za-z0-9_-]` (1..=64 bytes), blocking `..`, `/`, `\`, and NUL before `$XDG_CONFIG_HOME/vied/themes/{name}.toml` lookup; user themes are capped at `MAX_THEME_BYTES` (`1 MiB`) and parsed with `serde` / `toml` (`deny_unknown_fields`). | **Sound.** |
| **Skip-list secret isolation (`G26`)** | `Editor::remember_recent` ([src/core/editor/picker.rs](file:///workspaces/vied/src/core/editor/picker.rs#L557-L579)) refuses buffers where `buf.may_be_skip_listed()` is `true`; `Editor::saved_state` and `state_loaded` filter `recent_files` against `SkipList`; and `PickerService::preview` ([src/picker/mod.rs](file:///workspaces/vied/src/picker/mod.rs#L964-L1020)) caps reads at `MAX_PREVIEW_BYTES` (`1 MiB`), rejects binary files containing NUL bytes, and never persists preview text to disk. | **Sound.** |
| **File-tree operations & symlink safety** | [src/files/tree.rs](file:///workspaces/vied/src/files/tree.rs#L178-L355) validates single-component entry names (`validate_entry_name` rejects `.`, `..`, `/`, NUL), refuses to clobber existing targets (`nothing_at` via `lstat`), unlinks symlinks instead of recursing into symlinked directories on `Remove`, copies symlinks as symlinks or regular files up to `MAX_COPY_ENTRIES` (`100,000`), caps directory listings at `MAX_TREE_ENTRIES` (`50,000`), and caps `.gitignore` reads at `MAX_IGNORE_BYTES` (`1 MiB`). | **Filesystem layer sound; editor callback bug (`C-1`)** corrupts in-memory buffer locations when `TreeOperationDone` returns `Err`. |
| **Tree-sitter C/C++ parser & stream caps (`G13`, `G28`)** | All 20 grammars compile statically (no `dlopen` / `unsafe`), guarded by `max_file_mib = 10`, `max_line_bytes = 20_000`, `parse_timeout_ms = 10_000`, `MAX_INJECTION_DEPTH = 3`, `MATCH_LIMIT = 256`, and `HIGHLIGHT_BUDGET = 4 ms`. Stream reader `run_lister` caps records at `MAX_RECORD` (`64 KiB`), `MAX_PICKER_FILES` (`300,000`), and `MAX_GREP_RESULTS` (`10,000`). | **Strong bounds; 1 parser gap (`H-4`):** `find_injections` omits `stop()` / `MATCH_LIMIT`, and `set_included_ranges(&[])` fallback parses the full document on invalid injection ranges. |

---

## 5. Medium & Low Findings

### M-1 [Medium — Security (`G15` / `G25`) & Unicode Truncation]: OSC 2 terminal title bypasses `ui::sanitize` (allowing BiDi spoofing) and `truncate_middle` slices mid-grapheme

- **Locations:**
  - [src/core/editor/display.rs](file:///workspaces/vied/src/core/editor/display.rs#L321-L361) (`Editor::title`)
  - [src/core/editor/display.rs](file:///workspaces/vied/src/core/editor/display.rs#L473-L515) (`truncate_middle`)
  - [src/ui/chrome.rs](file:///workspaces/vied/src/ui/chrome.rs#L150-L162) (`clean_title`)
  - [src/ui/sanitize.rs](file:///workspaces/vied/src/ui/sanitize.rs)
- **Problem:**
  1. **Unicode `Cf` BiDi override spoofing in terminal title:**
     [implementation_plan_2026-12-16.md](file:///workspaces/vied/plans/implementation_plan_2026-12-16.md#L121-L133) §3.1 #9 & §3.2 explicitly require that all external text — *including the terminal title* — pass through `ui::sanitize`, and design `G15` requires bidirectional controls (`U+202A..=U+202E`, `U+2066..=U+2069`) to be neutralized so crafted filenames cannot spoof extensions (Trojan Source, e.g. `invoice\u{202E}txt.sh` rendering as `invoicesh.txt` in the terminal title bar). Currently, `Editor::title` and `Chrome::clean_title` use `c.is_control()`, which only strips Unicode `Cc` (C0, DEL, C1) and passes Unicode `Cf` format/BiDi characters raw into `\x1b]2;...\x07`.
  2. **Mid-grapheme slicing and `room < 3` overflow in `truncate_middle`:**
     `truncate_middle` iterates by `char` (`text.chars()`) rather than extended grapheme clusters (`unicode_segmentation::UnicodeSegmentation::graphemes`, [AGENTS.md](file:///workspaces/vied/AGENTS.md) §10), so truncating a filename containing combining accents (`e\u{0301}`) or ZWJ emoji sequences (`👨‍👩‍👧‍👦`) splits the cluster across `"..."` (leaving orphaned combining marks attached to `.`). Also, when `room` is `1` or `2` (narrow terminal with low `'titlelen'`) and `total > room`, `truncate_middle` returns `"..."` (3 columns wide, exceeding `room`).
- **Recommended Fix:**
  Strip or replace `ui::sanitize::is_bidi_control` / format control characters alongside `c.is_control()` in both `Editor::title` and `Chrome::clean_title`, and operate on `text.graphemes(true)` with `unicode_width::UnicodeWidthStr::width` in `truncate_middle` (returning `".".repeat(room)` when `room < 3`).

---

### M-2 [Medium — Availability / Hang]: Fallback live `grep` omits `-D skip`, hanging on FIFOs or device nodes when `rg` is not installed

- **Location:** [src/picker/mod.rs](file:///workspaces/vied/src/picker/mod.rs#L747-L754) (`grep_commands`)
- **Problem:**
  When `rg` is absent (common on minimal remote SSH hosts or containers), `:Pick grep` falls back to:
  ```rust
  let grep = CommandSpec::new("grep")
      .args([flags.as_str(), "--exclude-dir=.git", "-e"])
      .arg(query)
      .args(["--", "."]);
  ```
  Unlike `walk` (`entry.file_type().is_some_and(|k| k.is_file())`), `rg` (which skips FIFOs/devices by default), and `find` (`-type f`), POSIX/GNU/BSD `grep -r` defaults to `-D read` (`--devices=read`): if any subdirectory under `.` contains a named pipe (FIFO, e.g. a test socket/pipe or `mkfifo` artifact) or device node, `grep` blocks indefinitely on `open(2)`/`read(2)`, hanging the picker search spinner until the user closes or changes the query.
- **Recommended Fix:**
  Pass `"-D"`, `"skip"` (supported by both GNU `grep` and BSD/macOS `grep`) in `grep_commands`.

---

### M-3 [Medium — Layout / Panel Invariant]: `:edit`, `:buffer`, `:bnext`, `<C-^>`, and `<C-o>` executed while focused in `[Tree]` overwrite the sidebar in place and allow duplicate sidebars

- **Locations:**
  - [src/core/editor/tree.rs](file:///workspaces/vied/src/core/editor/tree.rs#L159-L166) (`Editor::tree_window`)
  - [src/core/editor/tree.rs](file:///workspaces/vied/src/core/editor/tree.rs#L224-L279) (`Editor::window_for_opening`)
  - [src/core/editor/files.rs](file:///workspaces/vied/src/core/editor/files.rs#L969-L1024) (`Editor::edit_target`)
  - [src/core/editor/buflist.rs](file:///workspaces/vied/src/core/editor/buflist.rs#L158-L220) (`ex_buffer` / `cycle_buffer` / `edit_alternate`)
- **Problem:**
  When opening a file via `[Tree]` keys (`<CR>`, `o`), `tree_open` calls `self.window_for_opening(OpenIn::Current)` so the `[Tree]` sidebar is never replaced by an ordinary file. However, if the user focuses `[Tree]` and runs `:e foo.rs`, `:b 2`, `:bn`, `:bp`, `<C-^>`, or `<C-o>` (jumplist back):
  1. Those commands switch `self.window`'s buffer directly in the `[Tree]` window! That window retains `Layout::is_fixed_width(win) == true` (locked to 30 columns across `<C-w>=` and terminal resizes) plus `[Tree]`'s window-local options (`nonumber`, `norelativenumber`, `nowrap`, `cursorline`, `signcolumn=no`, `nolist`).
  2. Because `tree_window()` locates the sidebar by finding a window whose *current buffer* is `self.tab.tree`, `tree_window()` now returns `None` even though `self.tree_shown` is still `true` and the old 30-column `fixed_width` window is still on screen. Running `:Tree` (or switching tabs) then spawns a **second** 30-column `fixed_width` sidebar next to the hijacked 30-column `fixed_width` file window!
- **Recommended Fix:**
  Whenever `self.current_buffer_is_tree()` is `true` and an ordinary buffer-switching command (`:edit`, `:buffer`, `:bnext`/`:bprevious`/`:bfirst`/`:blast`, `<C-^>`, cross-buffer `<C-o>`/`<C-i>`/`'A`) switches away from the `[Tree]` buffer, redirect the target into `self.window_for_opening(OpenIn::Current)` first (or, if intentionally replacing the panel window, clear `self.tab.layout.set_fixed_width(win, false)` and restore default window options).

---

### M-4 [Medium — Terminal Mouse Capture]: `mouse_active()` keeps terminal mouse capture enabled during the picker, prompts, `CommandLine`, and `-- More --` even though `handle_mouse()` drops all events

- **Locations:**
  - [src/core/editor/display.rs](file:///workspaces/vied/src/core/editor/display.rs#L433-L461) (`Editor::mouse_active`)
  - [src/core/editor/mouse.rs](file:///workspaces/vied/src/core/editor/mouse.rs#L97-L138) (`Editor::handle_mouse`)
- **Problem:**
  [options.md](file:///workspaces/vied/runtime/doc/options.md#L349-L353) states: *"In the other modes, and with an empty value, the terminal keeps the mouse for selecting and copying text."* Yet `mouse_active()` and `handle_mouse()` disagree in two directions:
  1. **Picker, confirm prompts, and modal prompts steal mouse capture in `mouse=nvi`:** While `:Pick`, a `[Y]es/(N)o` prompt (`self.prompt.is_some()`), or `:s///c` (`self.confirm.is_some()`) is open, `self.mode` remains `Mode::Normal`, so `mouse_active()` returns `true` (telling `ui::chrome` to enable terminal mouse capture and blocking native unshifted terminal text selection), even though `handle_mouse()` unconditionally drops every mouse event when `self.picker.is_some() || self.prompt.is_some() || self.confirm.is_some()`.
  2. **`mouse=r`, `mouse=c`, and `mouse=a` capture the mouse for zero functionality:** `mouse_active()` explicitly turns terminal mouse reporting *on* when `self.output().is_some()` (`'r'`) or `self.mode == Mode::CommandLine` (`'c'`), yet `handle_mouse()` immediately returns at `self.output.is_some() || self.mode == Mode::CommandLine` without even scrolling `self.output` on wheel events! Setting `:set mouse=a` therefore breaks native terminal selection at `-- More --` and `:` without doing anything with the captured clicks or wheel events.
- **Recommended Fix:**
  - Either return `false` from `mouse_active()` whenever `handle_mouse()` will ignore mouse input (`self.prompt.is_some()`, `self.confirm.is_some()`, `self.mode == Mode::CommandLine`, and — unless picker/output mouse navigation is wired up — `self.picker.is_some()` and `self.output.is_some()`), **or** support wheel scrolling (and click selection) in `self.output` under `'r'` and in `self.picker` while releasing terminal capture when prompts/command-line ignore the mouse.

---

### M-5 [Medium — UTF-8 Filetype Globbing]: `core::syntax::glob` matches raw UTF-8 bytes instead of `char`s, mis-matching `?`, `[...]`, and `[a-\-]`

- **Location:** [src/core/syntax/glob.rs](file:///workspaces/vied/src/core/syntax/glob.rs#L46-L138) (`matches` and `class`)
- **Problem:**
  `glob_matches` converts `pattern` and `text` to `&[u8]` (`as_bytes()`) and advances by 1 byte on `?`, `[...]`, and `*` backtracking, despite its rustdoc stating that `?` and `[abc]` match *"one character other than `/`"*:
  1. On any multi-byte UTF-8 character (e.g. `ä`, `0xC3 0xA4`), `glob_matches("?.rs", "ä.rs")` returns **`false`** (because `?` consumes 1 byte instead of 1 `char`).
  2. Inside `[...]`, `class` compares individual UTF-8 bytes! Thus `[ä]` becomes the byte set `{0xC3, 0xA4}` — matching the leading byte `0xC3` of *unrelated* Latin-1 characters, so `glob_matches("[ä]?.rs", "ö.rs")` (`ö` = `0xC3 0xB6`) falsely returns **`true`**!
  3. In `class` ([src/core/syntax/glob.rs](file:///workspaces/vied/src/core/syntax/glob.rs#L125-L129)), `low` handles `\` escaping, **but `high` (`pattern.get(i + 2)`) does not**, so an escaped range upper bound like `[a-\-]` sets `high = b'\\'` instead of `b'-'` and leaves the trailing `-]` misparsed.
- **Recommended Fix:**
  Match over `&[char]` (or `char_indices` slices on `&str`) rather than `&[u8]`, and decode `\` escapes identically for both `low` and `high` endpoints in `class`.

---

### M-6 [Medium — `:Config reload` & Design Doc Drift]: `:Config reload` ignores `[syntax]` limit changes and newly added filetype rules on open buffers

- **Locations:**
  - [src/core/editor/syntax.rs](file:///workspaces/vied/src/core/editor/syntax.rs#L422-L445) (`Editor::presentation_loaded`)
  - [designs/initial_design_2026-12-13.md](file:///workspaces/vied/designs/initial_design_2026-12-13.md#L1985-L1988) (§17.3 Hot reload)
- **Problem:**
  1. In `Editor::presentation_loaded`:
     ```rust
     let languages_changed = presentation.languages != self.presentation.languages;
     self.presentation = presentation;
     self.status_line = status_line;
     if languages_changed {
         let ids: Vec<BufferId> = self.buffers.keys().collect();
         for buffer in ids {
             self.restart_syntax(buffer);
         }
     }
     ```
     - **Changing `[syntax]` (`max_file_mib`, `max_line_bytes`, `parse_timeout_ms`) has no effect on open buffers** on `:Config reload`, because `languages_changed` is `false` even when `presentation.limits != self.presentation.limits`! A buffer previously disabled as `SyntaxOff::TooLarge` or `LineTooLong` stays unhighlighted after raising the limit (and an over-limit buffer keeps its active syntax tree after lowering the limit).
     - **Newly added `[languages.<name>]` extensions/patterns are not detected on open `filetype=""` buffers:** `restart_syntax(buffer)` only re-looks-up `buf.options().filetype` (which is still `""` for a file whose extension had no rule before `:Config reload`) without calling `detect_filetype_if_unset(buffer)`.
  2. **Design doc drift:** [designs/initial_design_2026-12-13.md](file:///workspaces/vied/designs/initial_design_2026-12-13.md#L1985-L1988) §17.3 still states that `:Config reload` applies only `[editor]`, `leader`, and `[keymap.*]` (*"The other sections apply when vied starts"*), whereas M3 reloads `[languages]`, `[syntax]`, `[theme]`, and `[statusline]` live.
- **Recommended Fix:**
  Check `let syntax_changed = presentation.languages != self.presentation.languages || presentation.limits != self.presentation.limits;`, run `self.detect_filetype_if_unset(buffer)` before `self.restart_syntax(buffer)` when `languages_changed` is `true`, and update §17.3 of `initial_design_2026-12-13.md` to list `[languages]`, `[syntax]`, `[theme]`, and `[statusline]`.

---

### Low-Severity Findings

- **L-1 [Low — Theme `@capture` Link Resolution]:** In [src/core/theme/mod.rs](file:///workspaces/vied/src/core/theme/mod.rs#L600-L615) (`resolve`), when a group or capture links to another `@capture` name (e.g. `"@function.builtin" = { link = "@function.call" }` or `MyBold = { link = "@markup.strong" }`), `resolve` checks only exact keys in `raw` and `default_link(&target)`. It does **not** perform dotted-prefix fallback (`@function.call` -> `@function` -> `Function`) or `CAPTURE_ATTRIBUTES` lookup (`@markup.strong` -> `BOLD`), so linking to `@function.call` or `@markup.strong` resolves to `Style::PLAIN` even though `theme.capture("function.call")` and `theme.capture("markup.strong")` are styled.
- **L-2 [Low — `Frame::equalize` `fixed_width` Accounting]:** In [src/core/layout/frame.rs](file:///workspaces/vied/src/core/layout/frame.rs#L552-L571) (`Frame::equalize`), when a `fixed_width` child of a `Row` contains `how.current` (e.g. `<C-w>=` run while focused inside `[Tree]` with `winwidth` > 30): (a) `size = size.max(wanted)` compares the frame's total width (which includes 1 cell of right separator for non-rightmost panels) against the text-only `wanted`, leaving the text width 1 column short of `winwidth` (`size.max(m)` should be used, where `m = child.min_size(..., Some(how.current), ...)` includes the separator); and (b) if a vertical `Column` inside a `Row` holds multiple `fixed_width` windows and one is `how.current`, the `if child.contains(how.current)` branch skips subtracting the sibling `fixed_width` windows in that column from `total_windows`.
- **L-3 [Low — `'synmaxcol'` Help Doc Unit Mismatch]:** Both [runtime/doc/syntax.md](file:///workspaces/vied/runtime/doc/syntax.md#L116) (*"Each line is highlighted up to `'synmaxcol'` bytes"*) and [runtime/doc/options.md](file:///workspaces/vied/runtime/doc/options.md#L494) (*"Syntax highlighting stops this many bytes into a line"*) describe `'synmaxcol'` in **bytes**, whereas [src/core/options/mod.rs](file:///workspaces/vied/src/core/options/mod.rs#L585) and [src/ui/render.rs](file:///workspaces/vied/src/ui/render.rs#L607) enforce `synmaxcol` in **display columns** (matching design §8.2). Update both help pages to say *"columns"* (or clarify display columns).
- **L-4 [Low — Unused Public Method `BufferSyntax::clear_highlights`]:** [src/core/syntax/state.rs](file:///workspaces/vied/src/core/syntax/state.rs#L566-L568) exposes `pub fn clear_highlights(&mut self)` (*"Forgets the cached highlights, for a new theme"*), which has zero callers anywhere in the workspace or tests (because cached `HighlightSpan`s store capture indices resolved against the `Theme` at render time, so changing themes does not invalidate `HighlightCache`). Remove it or add a unit test if it is intentionally part of the public `core::syntax` API.

---

## 6. Prioritized Remediation Checklist

1. **Fix buffer corruption & crash-recovery loss in `[Tree]` operations (`C-1`):**
   - Return early after refreshing `changed_directories()` when `result.is_err()` in `Editor::tree_operation_done`, so failed renames/deletes never mutate open buffers or log false success messages; add a regression test in `tests/file_changes.rs` renaming `notes.txt` onto an existing file while both are open.
   - Migrate crash-recovery state (remove old recovery dir + emit fresh snapshot batch after `ClassifyFile`) when `buffers_follow_rename` moves a modified buffer.
2. **Enforce mode, `nomodifiable`, & navigation invariants (`H-1`, `H-2`, `M-3`):**
   - End `Mode::InsertNormal` (`leave_insert`) on cross-window mouse clicks, Visual mouse drags, and panel actions, and guard `Editor::resume_insert()` against `!modifiable` / `[Tree]` buffers.
   - Replace `edit_location` in `:Pick` and `:Tree` with `open_or_focus_location` so picking the current file never triggers `:edit` reload or `E37`, and only jump to `(line, col)` / set `pcmark` when buffer navigation succeeded.
   - Redirect `:edit`, `:buffer`, `:bnext`, `<C-^>`, and cross-buffer `<C-o>` out of the `[Tree]` panel window via `window_for_opening`.
3. **Fix syntax highlight starvation, worker blocking, & language injections (`H-3`, `H-4`):**
   - Store all distinct requested line ranges for a buffer's current `(generation, revision, version)` in `SyntaxWorker`, store `MATCH_LIMIT`-bounded spans immediately when `stop()` did not fire, and decouple `HighlightJob` execution from long non-incremental `ParseJob`s.
   - Pass the host buffer's `Injections` policy directly into `ParseJob` / `parse(...)`, skip injected layers when `set_included_ranges` fails, clip injected captures to `layer.ranges()`, and poll `stop()` inside `find_injections`.
4. **Close security, availability, mouse, glob, config-reload, and doc items (`M-1`, `M-2`, `M-4`–`M-6`, `L-1`–`L-4`):**
   - Strip Unicode `Cf` BiDi controls in OSC 2 titles and switch `truncate_middle` to grapheme clusters (`M-1`).
   - Add `-D skip` to fallback `grep_commands` (`M-2`).
   - Align `mouse_active()` with `handle_mouse()` (`M-4`), switch `glob.rs` from `&[u8]` to `char` matching (`M-5`), trigger syntax re-check on `[syntax]` limit / new `[languages]` changes in `presentation_loaded` (`M-6`), and clean up `L-1`–`L-4`.
