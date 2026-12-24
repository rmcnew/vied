# Code Review: Milestone M6 — Git and Diff Mode

- **Commit Reviewed:** `30890a2cee025d0fb6eb45421cc0768df05482a4271692ac92c59a321d266477` (`M6 'Git and diff modes' implementation`) on branch `m6-git-and-diff-mode` (86 files changed: +10,308 / −131 lines)
- **Reference Specifications:**
  - [implementation_plan_2026-12-16.md](file:///workspaces/vied/plans/implementation_plan_2026-12-16.md) (§10 Phases M6.1–M6.5, Spike S8, §3.3 B6, §3.4 & §17 `D18`/`D22`/`A7`/`A12`/`G28`)
  - [initial_design_2026-12-13.md](file:///workspaces/vied/designs/initial_design_2026-12-13.md) (§5.7, §8.2, §12, §13, §17.1, §18–§20)
  - [AGENTS.md](file:///workspaces/vied/AGENTS.md) and [rust-instructions.md](file:///workspaces/vied/rust-instructions.md)

---

## 1. Executive Summary

Milestone M6 delivers `vied`'s 2-to-4-way diff engine (`core::diff`, powered by `imara-diff` 0.2 with histogram default `D22` and Myers support), the coalescing background diff worker (`app::diff`), full Vim-compatible diff mode in the editor (`core::editor::diff`, `vied -d`, `:diffthis`, `:diffsplit`, `:diffoff[!]`, `:diffupdate[!]`, `]c`/`[c`, `do`/`dp`, `:diffget`/`:diffput`, `'diff'`, `'diffopt'`, `'scrollbind'`, `'cursorbind'`, filler lines, and collapsed unchanged regions with `zo`/`zc`/`za`/`zR`/`zM`), the pure Git output parsers (`core::git` for Porcelain v2 `-z` status, `--porcelain` blame, and merge conflict markers), the trust-gated async Git service (`crate::git`, `D18` & `A12`), editor Git integration (`core::editor::git`: status-line branch/ahead/behind/status component, file-tree status and directory marks, debounced gutter change signs against the index, `]h`/`[h`, `:Git hunk preview`, `:Git hunk reset`, `:Git blame`, `[git] blame` virtual text, `:Git diff`, `<Leader>hp`/`hr`/`hb`/`hd`, and conflict marker highlighting), and M6.5's diff integrations ("Show differences" in the crash-recovery prompt and unified diffs against the approved copy in `:Trust`).

The architectural layering and engineering discipline remain very strong:
- `core::diff` and `core::git` are 100% pure ([layering.rs](file:///workspaces/vied/tests/layering.rs) passes), with background computation isolated in [app/diff.rs](file:///workspaces/vied/src/app/diff.rs) and subprocess/watch I/O isolated in [src/git/mod.rs](file:///workspaces/vied/src/git/mod.rs).
- `DiffError`, `GitParseError`, and `GitError` all use `thiserror` and convert cleanly into `vied::Error` ([error_types.rs](file:///workspaces/vied/tests/error_types.rs) passes).
- Contract preconditions on `Comparison` and `DiffView` panic on programming bugs in debug/test builds while logging via `core::violation::report` and returning safe defaults in release builds ([release_contracts.rs](file:///workspaces/vied/tests/release_contracts.rs) passes).
- Differential tests verify both the pure line diff ([diff_vim.rs](file:///workspaces/vied/tests/diff_vim.rs)) and end-to-end diff editing commands ([diff.toml](file:///workspaces/vied/tests/editing/diff.toml)) against Vim 9.1, and [src/git/tests.rs](file:///workspaces/vied/src/git/tests.rs) exercises the real `git` binary across timeouts, size limits, watchers, NUL-delimited quoting, and missing binaries.
- All **1,305 library unit tests**, **156 doctests**, **all integration test targets**, and **all 3 real language-server tests** pass with **zero compiler/clippy/rustdoc warnings**, **zero `unsafe` blocks**, and **zero `.unwrap()` / `.expect()` calls in production code**.

Line-by-line review of all 86 changed and added files identified **0 Critical**, **5 High**, **6 Medium**, and **4 Low** issues to address for production hardening:

1. **Inherited `GIT_*` Environment Variables Contaminate Cross-Repository Operations & Bypass Project Trust (`H-1`, Security `A12`):**
   - `GitService::git_os` spawns `git` inheriting `vied`'s process environment (`CommandSpec` currently lacks `env_remove`). When `git commit` (or a hook/rebase/worktree command) launches `vied` as `$EDITOR` / `$GIT_EDITOR`, `vied` inherits `GIT_INDEX_FILE`, `GIT_CONFIG_PARAMETERS`, `GIT_AUTHOR_*` (and in hooks/worktrees `GIT_DIR` / `GIT_WORK_TREE`) and forwards them to every `git` subprocess run for *other* repositories opened in that session. Worse, an ambient `GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR`, or `GIT_CONFIG_*` in the shell redirects `git` away from the `.git` directory `Discover` found and `Editor::follow_trust` checked — allowing `git` (and its `core.fsmonitor` / filter drivers) to execute against an **untrusted** repository (`Editor::git_opened` also discards `Repository.root` without checking trust).
2. **`index_text` and `blame` Ignore Buffer Line Endings (`CRLF`) and Non-UTF-8 Encodings, Corrupting Buffers on `:Git hunk reset` / `:diffget` (`H-2`):**
   - `index_text` decodes `git show :<path>` via `String::from_utf8_lossy(&out)` without stripping `\r\n` (unlike `files::decode`) and replaces non-UTF-8 bytes (Latin-1, Windows-1252, UTF-16) with `U+FFFD`. On any CRLF-indexed file, every line shows as changed (`~`) with trailing `\r`, `:Git hunk reset` (or `do` from `:Git diff`) injects literal `\r` into a `dos`-format buffer (writing `\r\r\n` on `:w`), `blame` marks every unmodified CRLF line `"Not committed yet"`, and `:Git hunk reset` on a Latin-1 file permanently corrupts non-ASCII text with `U+FFFD`.
3. **`'diffopt'` `closeoff` Leaks Closed Diff Buffers in `tab.diff.buffers` and `BufferKind::DiffBase` Never Wipes on Close, Breaking Repeat `:Git diff` / `:diffsplit` (`H-3`):**
   - Under default `'hidden'` (`true`) and `'diffopt'` (`closeoff`), closing one of two diff windows removes only the *surviving* window's buffer from `self.tab.diff.buffers`, leaving the closed window's hidden buffer in the active diff group, while `abandon_buffer` returns early on `Leave::Hide` and never frees `BufferKind::DiffBase` (`[index] ...`, `[recovered] ...`). Running `:Git diff`, closing the split (`<C-w>o` or `:q`), and running `:Git diff` again produces a phantom 3-way diff against the stale closed buffer, breaks `do` / `:diffget` with `E101`, and hits `E96: Cannot diff more than 4 buffers` after three cycles.
4. **Disappearing Cursor Above Tall Filler Blocks & `cursorbind` / `scrollbind` Desynchronization Across Folds (`H-4`):**
   - In `scroll_to_cursor`, when the cursor line `top == line` is preceded by `filler_above(top) >= window.height` filler rows, `window.top_fill` is set to the full filler count instead of clamping so the cursor line fits on screen — filling the entire window with `----` filler rows, pushing the cursor line below the viewport, and leaving `view.cursor = None`. In `move_bound_cursor` and `scroll_bound`, viewport bounds are computed with raw line arithmetic (`top + height`) ignoring collapsed regions and `top_fill`, desynchronizing side-by-side diff windows whenever folds or filler blocks exist.
5. **Buffer Rename (`:saveas`, `:file`, File-Tree Rename) Retains the Old File's `BufferSigns`, Causing Cross-File Overwrites on `:Git hunk reset` (`H-5`):**
   - `GitState::signs` keys solely by `BufferId` without tracking the buffer's `Location`. Renaming `/repo/a.txt` to `/repo/b.txt` (or `/outside/foo.txt`) leaves `a.txt`'s `BaseState::Known` index text attached to the renamed buffer, displaying bogus signs and overwriting `b.txt` with `a.txt`'s index lines on `:Git hunk reset`.

---

## 2. Verification & Plan Compliance Matrix

### 2.1 Mandatory Verification Commands ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §15)

| Check | Command | Result |
|-------|---------|--------|
| Formatting | `cargo fmt -- --check` | **PASS** |
| Clippy (`unwrap_used` & `expect_used` denied) | `cargo clippy --locked --all-targets --all-features -- -D warnings -D clippy::unwrap_used -D clippy::expect_used` | **PASS** (0 warnings) |
| Rustdoc build (`-D warnings`) | `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features` | **PASS** (0 warnings) |
| Documentation tests | `cargo test --locked --doc --all-features` | **PASS** (156 doctests) |
| Library, binary, Vim 9.1 differential (`editing` & `diff_vim`), PTY, layering, error-type, CLI, file-change, & bench smoke tests | `cargo test --locked --all-targets --all-features` (and `--release --bench baseline`) | **PASS** for all M6 & crate suites (1,305 lib unit tests, 1 `diff_vim`, 3 `editing` suites including [diff.toml](file:///workspaces/vied/tests/editing/diff.toml), 24 `pty`, 20 `file_changes`, 7 `layering`, 2 `error_types`, 4 `cli`, 1 default `lsp_servers`, `baseline` bench); **1 pre-existing sandbox failure** in [env_conformance.rs](file:///workspaces/vied/tests/env_conformance.rs#L153) (see note below) |
| Real language-server integration tests (`A8`) | `cargo test --locked --all-features --test lsp_servers -- --ignored` | **PASS** (3 passed: `rust_analyzer`, `clangd`, `gopls` in 14.19 s) |
| Release-mode contract fallback suite | `cargo test --release --locked --test release_contracts` | **PASS** (9 tests, including `diff_queries_about_buffers_not_compared_answer_safely_and_log`) |
| Single `crossterm` version check | `cargo tree --locked --duplicates -e normal` | **PASS** (single `crossterm v0.29.0`; `imara-diff v0.2.0` added with `default-features = false`) |
| Vulnerability audit | `cargo audit` / `cargo audit --no-fetch --stale` | **PASS against local DB** (0 vulnerabilities across 344 crate dependencies / 1,689 advisories; live fetch blocked by read-only sandbox — see note below) |
| `unsafe` & `#[allow]` audit | Repository-wide scan of `src/`, `tests/`, `benches/` | **PASS** (0 `unsafe` blocks; 0 new `#[allow]` attributes in M6) |

> **Environment / Sandbox Notes ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §15):**
> 1. `tests/env_conformance.rs::local_read_only_follows_the_users_write_access` ([env_conformance.rs](file:///workspaces/vied/tests/env_conformance.rs#L153)) failed (`left: true, right: false`) because the review sandbox runs as `uid 0` while bind-mounting `/etc/hosts` read-only (`EROFS`), whereas the M0 test expects `root` to have `W_OK` write permission on `/etc/hosts`. All 7 other `env_conformance` tests pass, and `env_conformance.rs` was not modified in M6.
> 2. Plain `cargo audit` cannot acquire `/root/.cargo/advisory-db.lock` on the read-only `/root/.cargo` mount; running `cargo audit --no-fetch --stale` against a temporary `/tmp` copy of `/root/.cargo/advisory-db` (1,689 advisories) scanned all 344 dependencies in `Cargo.lock` and reported **0 vulnerabilities**.

### 2.2 Milestone M6 Phase Coverage ([implementation_plan_2026-12-16.md](file:///workspaces/vied/plans/implementation_plan_2026-12-16.md) §10)

| Phase | Scope | Status & Review Assessment |
|-------|-------|----------------------------|
| **Spike S8 & B6** | `imara-diff` 0.2 (Apache-2.0, `default-features = false`), comparison with Vim 9.1 internal diff (`D22`) | Cleanly verified and retained as [diff_vim.rs](file:///workspaces/vied/tests/diff_vim.rs) with fixtures in `tests/diff/`; exact match on all fixture pairs and 96.4% agreement on adversarial repeated-line proptest inputs. |
| **M6.1** | Pure 2–4 buffer `core::diff` model, `DiffOptions` (`'diffopt'`), inline character/simple diff, `app::diff::DiffWorker` | Solid N-way hunk merge, proptest consistency invariants, release-mode contract fallbacks, and latest-per-key coalescing worker; minor Unicode multi-codepoint `icase` discrepancy between `normalize` and `pieces` (**M-6**). |
| **M6.2** | Diff mode in editor & UI: `vied -d`, `:diffthis`, `:diffsplit`, `:diffoff[!]`, `:diffupdate[!]`, `]c`/`[c`, `do`/`dp`, `:diffget`/`:diffput`, filler rows (`top_fill`), collapsed regions (`zo`/`zc`/`za`/`zR`/`zM`), `'scrollbind'` & `'cursorbind'`, [diff.toml](file:///workspaces/vied/tests/editing/diff.toml), `:help diff` | Comprehensive command & differential coverage against Vim 9.1, **but** `closeoff` leaks closed buffers in `tab.diff.buffers` (**H-3**), `top_fill >= height` pushes the cursor off-screen and `cursorbind`/`scrollbind` ignore folds and `top_fill` (**H-4**), fold commands skip `ensure_diff_fresh()` and mis-handle `zM`/`zc`/`region.start` editing (**M-4**), and `hlsearch` scans hidden collapsed lines (**M-5**). |
| **M6.3** | `core::git` parsers & `crate::git::GitService` (`D18`, `A12`, `G28`): `.git` discovery without running `git`, trust gating, `GIT_OPTIONAL_LOCKS=0`, `GIT_TERMINAL_PROMPT=0`, 4-process cap, 10 s timeout, output caps, `.git` watcher + 30 s poll fallback | Parsers handle NUL-delimited arbitrary byte paths cleanly with proptests, and `cat-file -s` pre-checks index blob sizes before `git show`; **however**, inherited `GIT_*` env vars contaminate cross-repo runs and bypass trust (**H-1**), `index_text`/`blame` mishandle CRLF and non-UTF-8 files (**H-2**), `git_os` omits `ProcessGroup::Own` (**M-1**), `.git` watching misses `refs/` updates while polled repos never refresh index blobs (**M-2**), and symlinked subdirectories inside repos fail Git path lookup (**M-3**). |
| **M6.4** | Editor Git features: `git` status-line component, file-tree status & directory marks, debounced gutter signs (`+`, `~`, `_`, `‾`), `]h`/`[h`, `:Git hunk preview`, `:Git hunk reset`, `:Git blame`, `[git] blame` (300 ms), `:Git diff`, `<Leader>hp`/`hr`/`hb`/`hd`, conflict markers, `[git]` config, `:help git` | Clean UI precedence (`diagnostics` > `git signs` > `marks`) and sanitization across status line, tree, blame, and popups; renaming a buffer retains stale `BufferSigns` (**H-5**), `DiffBase` buffers leak on window close (**H-3**), and a single `BlameState.pending` slot lets `[git] blame` overwrite `:Git blame` (**L-1**). |
| **M6.5** | Diff integrations: "Show differences" in crash-recovery prompt ([recovery.rs](file:///workspaces/vied/src/core/editor/recovery.rs#L226-L288)) & unified diff against `$XDG_STATE_HOME/vied/trust/<hash>.toml` in `:Trust` ([trust.rs](file:///workspaces/vied/src/core/editor/trust.rs#L417-L507), [project.rs](file:///workspaces/vied/src/config/project.rs#L99-L116)) | `:Trust` properly waits for `ApprovedConfigRead` before presenting the modal trust prompt and falls back cleanly to the whole file when the copy is missing; recovery `DiffBase` shares the `DiffBase` close leak (**H-3**), and `ServiceMessage::ApprovedConfigRead` derives unredacted `Debug` (**L-2**). |

---

## 3. Critical & High-Severity Findings

*(No Critical findings.)*

### H-1 [High — Security (`A12`) & Cross-Repository Correctness]: `GitService` inherits ambient `GIT_*` environment variables (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_CONFIG_PARAMETERS`, `GIT_AUTHOR_*`, etc.), contaminating cross-repository sessions and bypassing project trust

- **Locations:**
  - [src/git/mod.rs](file:///workspaces/vied/src/git/mod.rs#L492-L507) (`git_os`)
  - [src/git/tests.rs](file:///workspaces/vied/src/git/tests.rs#L38-L46), [src/git/tests.rs](file:///workspaces/vied/src/git/tests.rs#L127-L138), and [src/git/tests.rs](file:///workspaces/vied/src/git/tests.rs#L565-L597) (`Repo::config`, `status_does_not_take_locks_or_rewrite_the_index`)
  - [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L309-L321) (`Editor::follow_trust`) and [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L402-L436) (`Editor::git_opened`)
  - [src/env/mod.rs](file:///workspaces/vied/src/env/mod.rs#L276-L380) (`CommandSpec`) and [src/env/local.rs](file:///workspaces/vied/src/env/local.rs#L218-L237) (`LocalEnv::spawn`)
- **Problem:**
  `git_os` constructs `CommandSpec::new(config.program.clone()).current_dir(root.clone())` and adds only `GIT_OPTIONAL_LOCKS=0` and `GIT_TERMINAL_PROMPT=0`. Because `CommandSpec` currently has no mechanism to remove inherited environment variables, every `git` subprocess spawned by `GitService` inherits `vied`'s full process environment:
  1. **`git commit` / hook editor contamination across repositories:**
     When `git commit` (or `git commit -a`, `git commit <file>`, `git rebase -i`, or a Git hook) launches `vied` as `$EDITOR` / `$GIT_EDITOR` to edit `.git/COMMIT_EDITMSG`, `git` exports repository-local state into `vied`'s environment — notably `GIT_INDEX_FILE` (pointing to `.git/index` or a temporary `.git/index.lock` for partial commits), `GIT_CONFIG_PARAMETERS`, `GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`, `GIT_AUTHOR_DATE`, `GIT_PREFIX`, and in worktrees/submodules/hooks `GIT_DIR` and `GIT_WORK_TREE`. While that `vied` session is open, if the user opens any file in *another* trusted repository (via `:e`, `:tabnew`, the picker, or LSP jump), `GitService` passes those inherited `GIT_*` variables straight through to `git rev-parse`, `git status`, `git cat-file`, `git show :<path>`, and `git blame --contents -` in the second repository — reading the outer commit's index file, applying the outer command's `-c` config overrides, or attributing uncommitted blame lines to the outer commit's `GIT_AUTHOR_*`.
  2. **Project-trust boundary bypass (`A12`):**
     Under decision `A12` ([initial_design_2026-12-13.md](file:///workspaces/vied/designs/initial_design_2026-12-13.md#L1761-L1763)), `vied` must never run `git` against an untrusted repository because repository `.git/config` directives (`core.fsmonitor`, `core.sshCommand`, clean/smudge/textconv/diff drivers) execute arbitrary code. `GitCommand::Discover` ([src/git/mod.rs](file:///workspaces/vied/src/git/mod.rs#L386-L396)) discovers `root` purely by walking parent directories for `.git` via `Environment::stat`, and `Editor::follow_trust` checks `self.trust_of(repo.env, &repo.root) == Some(true)` for that discovered `root`. However, if `GIT_DIR` (or `GIT_WORK_TREE`, `GIT_COMMON_DIR`, `GIT_INDEX_FILE`, `GIT_OBJECT_DIRECTORY`, `GIT_ALTERNATE_OBJECT_DIRECTORIES`, `GIT_CONFIG`, `GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_*` / `GIT_CONFIG_VALUE_*`, or `GIT_EXEC_PATH`) is set in the user's shell environment, `git` ignores `current_dir(root)`'s `.git` directory and operates instead on the repository or configuration specified by those variables — **even when that target repository is untrusted or explicitly marked `"Don't trust"`**, executing its `core.fsmonitor` or filter helpers! Furthermore, `Editor::git_opened` ([src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L422-L426)) matches `Ok(_) =>` and ignores the actual `Repository { root: top, git_dir }` reported by `git rev-parse --show-toplevel`, never verifying that `git`'s effective toplevel matches `root` or lies inside a trusted project.
- **Recommended Fix:**
  - *(Note: Changing `CommandSpec` modifies the public `crate::env` API across module boundaries, so get user sign-off per [AGENTS.md](file:///workspaces/vied/AGENTS.md) §5.2 when implementing.)* Add `CommandSpec::env_remove` (and `CommandSpec::removed_envs(&self) -> &[OsString]`), apply `cmd.env_remove(key)` in [src/env/local.rs](file:///workspaces/vied/src/env/local.rs#L221-L226) (and record/honor it in `MemoryEnv` and future M7 `SshEnv` / `ContainerEnv`).
  - In `git_os`, strip the full set of repository-local variables that `git` itself clears when crossing into another repository/submodule (`git rev-parse --local-env-vars`, `LOCAL_REPO_ENV` in Git's `environment.c`):
    `GIT_ALTERNATE_OBJECT_DIRECTORIES`, `GIT_COMMON_DIR`, `GIT_CONFIG`, `GIT_CONFIG_COUNT`, `GIT_CONFIG_PARAMETERS`, `GIT_DIR`, `GIT_GRAFT_FILE`, `GIT_IMPLICIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_NAMESPACE`, `GIT_NO_REPLACE_OBJECTS`, `GIT_OBJECT_DIRECTORY`, `GIT_PREFIX`, `GIT_REPLACE_REF_BASE`, `GIT_SHALLOW_FILE`, `GIT_WORK_TREE`, plus `GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`, `GIT_AUTHOR_DATE`, `GIT_COMMITTER_NAME`, `GIT_COMMITTER_EMAIL`, `GIT_COMMITTER_DATE` (setting `GIT_CONFIG_COUNT=0` or removing `GIT_CONFIG_COUNT` also neutralizes any `GIT_CONFIG_KEY_*` / `GIT_CONFIG_VALUE_*` pairs). Apply `config.env` *after* the removals so test overrides (`GIT_CONFIG_GLOBAL`, `GIT_CONFIG_NOSYSTEM`, `HOME`) still work without needing dummy `GIT_INDEX_FILE=""` workarounds.
  - As defense in depth in `Editor::git_opened`, verify that `self.trust_of(env, &opened.root) == Some(true)` before transitioning `repo.state` to `RepoState::Open` (and refuse/close the repo if `git rev-parse --show-toplevel` resolved to an untrusted path).

---

### H-2 [High — Data Corruption & Broken Signs/Diffs/Blame on CRLF & Non-UTF-8 Files]: `index_text` and `blame` bypass `vied`'s line-ending and encoding codecs

- **Locations:**
  - [src/git/mod.rs](file:///workspaces/vied/src/git/mod.rs#L444-L449) (`index_text`)
  - [src/git/mod.rs](file:///workspaces/vied/src/git/mod.rs#L453-L478) (`blame`)
  - [src/core/git/mod.rs](file:///workspaces/vied/src/core/git/mod.rs#L543-L579) (`GitCommand::IndexText`, `GitCommand::Blame`)
  - [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L943-L971) (`Editor::git_hunk_reset`) and [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L1089-L1107) (`Editor::git_diff`)
- **Problem:**
  When `vied` loads a working-tree file (`crate::files`), it decodes the file's character encoding (`UTF-8`, `Latin1`, `UTF-16LE/BE`, or `:e ++enc=...`) and normalizes `\r\n` line breaks to `\n` in the buffer's `Text` (storing `LineEnding::Crlf` and `end_of_line` in `FileMetadata`). By contrast, `index_text` and `blame` assume raw UTF-8 with Unix `\n` line endings:
  ```rust
  let out = git_os(env, config, root, &[os("show".into()), spec], None, limit).await?;
  // The buffer's text keeps its final line break as 'endofline', so the base does too.
  let text = String::from_utf8_lossy(&out);
  let text = text.strip_suffix('\n').unwrap_or(&text);
  Ok(Some(Text::from(text)))
  ```
  1. **CRLF (`fileformat=dos`) corruption & false-positive diffs:**
     When a tracked file is stored with `\r\n` in Git's index (e.g., Windows sources, `.bat`/`.cmd`/`.sln` files, HTTP fixtures, or repositories with `core.autocrlf=false`), `git show :<path>` outputs `\r\n` on every line. `index_text` strips only the final `\n`, leaving a trailing `'\r'` on **every line** of `signs.base`, while the buffer's `Text` has all `\r` stripped:
     - **Every line of an unmodified CRLF file is marked changed (`~`)** in the gutter, and `:Git diff` marks the entire file changed with `^M` on every line of `[index]`.
     - Running **`:Git hunk reset` (`\hr`)** — or `do` / `:diffget` from `:Git diff` — copies lines ending in `'\r'` into the `LineEnding::Crlf` buffer; saving with `:w` then translates `\n` -> `\r\n` and writes **`\r\r\n` (corrupted double CR)** to disk!
     - `blame()` sends `contents.contents().into_bytes()` + `b'\n'` (always LF, always trailing newline) to `git blame --contents -`, so **`git blame` reports every line of an unmodified CRLF file (and the final line of any `noeol` file) as `"Not committed yet"`**!
  2. **Silent `U+FFFD` replacement in non-UTF-8 files:**
     `vied` supports lossless editing of ISO-8859-1 (`Latin1`), UTF-16, and legacy single-byte encodings ([AGENTS.md](file:///workspaces/vied/AGENTS.md) §6.1: *"An editor must never lose user data"*). Because `index_text` calls `String::from_utf8_lossy(&out)`, non-UTF-8 bytes in the index blob are replaced with **`U+FFFD` (`\u{FFFD}`)**. Running `:Git hunk reset` or `:diffget` injects `U+FFFD` into the buffer, permanently corrupting the text and causing `:w` to fail with `E513` (unencodable character in Latin-1 / single-byte encodings).
- **Recommended Fix:**
  Pass the buffer's `Encoding`, `LineEnding`, and `end_of_line` (plus `'binary'`) with `GitCommand::IndexText` and `GitCommand::Blame`: decode `git show :<path>` using the same `files` decoder/encoding rules as the buffer (stripping `\r\n` when the buffer is `LineEnding::Crlf` or auto-detected DOS and not `'binary'`, and falling back to `Latin1` rather than lossy `U+FFFD`), and encode `blame`'s `--contents -` stdin with the buffer's `Encoding`, `LineEnding`, and `end_of_line` (failing gracefully if unencodable).

---

### H-3 [High — Diff State Corruption & Buffer Memory Leak]: `'diffopt'` `closeoff` leaves closed buffers in `tab.diff.buffers` and `BufferKind::DiffBase` buffers never wipe when hidden, causing phantom 3-way diffs, `E101`, and `E96`

- **Locations:**
  - [src/core/editor/diff.rs](file:///workspaces/vied/src/core/editor/diff.rs#L246-L261) (`Editor::sync_diff_members`)
  - [src/core/editor/windows.rs](file:///workspaces/vied/src/core/editor/windows.rs#L907-L925) (`Editor::abandon_buffer`)
  - [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L1109-L1126) (`Editor::open_diff_base`)
- **Problem:**
  Two interacting lifecycle bugs break closing and re-entering diff mode under `vied`'s default options (`'hidden'` = `true`, `'diffopt'` = `internal,filler,closeoff,algorithm:histogram`):
  1. **`closeoff` clears only the surviving window's buffer (`diff.rs:253-261`):**
     ```rust
     if options.close_off && closed_one && self.tab.diff.windows.len() >= 2 && ids.len() == 1 {
         if let Some(&(id, buffer)) = windows.first() {
             self.reset_diff_window_options(id, options.follow_wrap);
             self.remove_diff_buffer(buffer);
         }
         self.tab.diff.windows = Vec::new();
         return;
     }
     ```
     When windows 1 (`a.txt`) and 2 (`b.txt` or `[index] a.txt`) are in diff mode and the user closes window 2 (`:q`, `:close`, `<C-w>c`, or `<C-w>o` / `:only` from window 1), `'hidden'` keeps buffer 2 loaded (`LoadState::Loaded`). `sync_diff_members` resets window 1's options, removes **only buffer 1 (`a.txt`)** from `self.tab.diff.buffers`, clears `self.tab.diff.windows`, and returns early — **leaving buffer 2 stranded inside `self.tab.diff.buffers` while zero windows are in diff mode**! (In Vim, `closeoff` runs `ex_diffoff_all()`, i.e., `self.ex_diffoff(true)`, which clears all windows *and* all hidden buffers from the tab page's diff group.)
  2. **`BufferKind::DiffBase` is never freed on window close (`windows.rs:907-925`):**
     `open_diff_base` creates a fresh `BufferKind::DiffBase` buffer on every `:Git diff` (`[index] {path}`) and recovery `"Show differences"` (`[recovered] {name}`). When the user closes that split, `:q` / `<C-w>c` / `<C-w>o` passes `Leave::Hide` (because `'hidden'` is `true`), causing `abandon_buffer` to return at line 909 (`|| leave == Leave::Hide`) before reaching line 922 (`self.buffers.remove(buffer)`). Every closed `DiffBase` buffer and its `Text` rope leak in `self.buffers` for the rest of the session.
  3. **User-visible breakage after a single `:Git diff` -> close -> `:Git diff` (or `:diffsplit`) cycle:**
     - Opening `:Git diff` (`\hd`) a second time adds `[new_base, a.txt]` alongside the leaked `[old_base]`, creating an unintended **3-buffer comparison**: `a.txt` highlights phantom `DiffChange` / filler lines against `old_base`, and pressing **`do` or `:diffget`** fails with **`E101: More than two buffers in diff mode, don't know which one to use`**.
     - After three `:Git diff` -> close cycles, `self.tab.diff.buffers` holds 3 leaked `DiffBase` buffers; on the 4th `:Git diff`, `open_diff_base` splits the window, adds the 4th buffer on the left, and then fails `ex_diffthis()` on `a.txt` with **`E96: Cannot diff more than 4 buffers`**, leaving `[index] a.txt` in diff mode and `a.txt` out of diff mode.
- **Recommended Fix:**
  - When `closeoff` triggers in `sync_diff_members`, call `self.ex_diffoff(true)` so all hidden buffers leave `self.tab.diff.buffers` and `self.tab.diff` resets to `DiffGroup::default()`.
  - In `abandon_buffer`, always remove `BufferKind::DiffBase` buffers when `self.windows_showing(buffer) == 0`, regardless of `leave == Leave::Hide` (matching Vim's `bufhidden=wipe` on temporary diff buffers).
  - In `open_diff_base`, check before splitting that adding both `base` and the current buffer will not exceed `MAX_BUFFERS` (or wipe/replace any existing `DiffBase` in the current tab's diff group first).

---

### H-4 [High — Viewport & Cursor Desynchronization in Diff Mode]: `scroll_to_cursor` pushes the cursor off-screen when `filler_above(top) >= height`, and `cursorbind` / `scrollbind` ignore collapsed regions and `top_fill`

- **Locations:**
  - [src/core/editor/view.rs](file:///workspaces/vied/src/core/editor/view.rs#L258-L330) (`Editor::scroll_to_cursor`)
  - [src/ui/render.rs](file:///workspaces/vied/src/ui/render.rs#L882-L897) (`draw_window`)
  - [src/core/editor/diff.rs](file:///workspaces/vied/src/core/editor/diff.rs#L1098-L1179) (`Editor::scroll_bound`, `Editor::move_bound_cursor`)
- **Problem:**
  1. **Cursor disappears below the window when `filler_above(top) >= window.height` (`view.rs:309-327`):**
     In `scroll_to_cursor`, `while top < line && rows > geometry.height` stops advancing `top` once `top == line`. Whenever the cursor is on line `L` and the other buffer has `fill >= geometry.height` added lines immediately above `L` (e.g., `b.txt` adds 25 lines at the top of the file in a 20-row window while `a.txt`'s cursor is on line 0, or the user jumps via `]c` / `j` onto a line preceded by 25 filler rows), `top` stops at `L` with `rows >= 26 > 20`, and lines 321–327 set `self.window.set_top_fill(fill)` (`25`) without clamping `top_fill` to leave room for the cursor line! `draw_window` ([src/ui/render.rs](file:///workspaces/vied/src/ui/render.rs#L886-L896)) then draws 20 `----` filler rows, hits `y >= rect.bottom()`, and `break`s **before drawing line `L`** — rendering a window of nothing but filler dashes with **`view.cursor = None` (invisible cursor; edits happen off-screen)**.
  2. **`move_bound_cursor` and `scroll_bound` use raw buffer-line arithmetic (`diff.rs:1131-1139`, `1170-1177`):**
     - `move_bound_cursor` checks `if line >= top + height { other.set_top_line(LineIdx::new(line + 1 - height)); }` without consulting `DiffView` or `Geometry` and without resetting `other.top_fill`. When unchanged lines `0..50` are collapsed into **1** summary row in a 20-row window, moving down with `j` onto line 20 in window 1 keeps window 1's `top_line` at `0` (only ~8 screen rows used), yet `move_bound_cursor` sees `20 >= 0 + 20` and scrolls window 2's `top_line` to `1` (inside the collapsed region!), breaking side-by-side alignment.
     - Conversely, when filler rows appear between `top` and `line` in `other`, `line < top + height` can hold even though `line` is pushed off-screen below `other`'s bottom row; and `scroll_bound` clamps `other`'s cursor to `top..=top + height - 1` in raw buffer lines rather than visible screen lines.
- **Recommended Fix:**
  - At the end of `scroll_to_cursor`, after `top` is chosen, compute the rows still needed from `top` through `need` (`(line + so).min(last)`); if `rows > geometry.height`, reduce `top_fill` by `(rows - geometry.height)` (ensuring `top_fill <= geometry.height.saturating_sub(cursor_rows)` so the cursor line is always on screen, matching Vim's `check_topfill()`).
  - Run `scroll_to_cursor` (or `Geometry::bottom_line` / `Geometry::clamp_cursor`) inside `self.with_window(id, ...)` for `move_bound_cursor` and `scroll_bound` so collapsed folds, wrapped lines, and `top_fill` are respected uniformly.

---

### H-5 [High — Stale Git Base & Cross-File Data Overwrite on Buffer Rename]: Renaming a buffer (`:saveas`, `:file`, file-tree rename) retains the old file's `BufferSigns`

- **Locations:**
  - [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L97-L111) (`BufferSigns`)
  - [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L580-L628) (`Editor::collect_signs`) and [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L749-L828) (`current_hunks`, `git_signs`, `git_sign_group`, `has_git_signs`)
  - [src/core/editor/buflist.rs](file:///workspaces/vied/src/core/editor/buflist.rs#L698-L735) (`unload_buffer`, `finish_removal`)
- **Problem:**
  Unlike `lsp::SyncedDocument` ([src/core/editor/lsp.rs](file:///workspaces/vied/src/core/editor/lsp.rs#L105), which stores `location: Location` *"to notice a rename"*), `GitState::signs` is keyed only by `BufferId` and `BufferSigns` does not record the `Location` its `base` text was loaded for:
  1. When `/repo/a.txt` has `BaseState::Known` (`signs.base = Some(index_of_a)`) and the user renames the buffer to `/repo/b.txt` via `:saveas b.txt`, `:file b.txt`, or `r` in `[Tree]`, the `BufferId` stays the same. `collect_signs` sees `BaseState::Known` and **never fetches `b.txt`'s index blob**. The buffer now edits `b.txt` while displaying gutter signs, `]h`/`[h`, `:Git hunk preview`, and `:Git diff` against **`a.txt`'s index blob** — and running **`:Git hunk reset` (`\hr`) overwrites `b.txt` with `a.txt`'s index contents**!
  2. If `:file /tmp/outside.txt` or `:saveas /untrusted/b.txt` renames the buffer outside any open trusted repository, `collect_signs` hits `let Some(...) = self.open_repo_of(buffer) else { continue; }` without removing `self.git.signs.remove(&buffer)`, while `git_signs`, `git_sign_group`, `has_git_signs`, and `current_hunks` do not check `open_repo_of(buffer)` — leaving `a.txt`'s Git signs and `]h`/`[h` hunks active on a file outside Git or in an untrusted project. (Unloading or wiping a buffer in `unload_buffer` / `finish_removal` also leaves stale `BufferSigns` in `self.git.signs` until `git_signs_timer` happens to fire.)
- **Recommended Fix:**
  Record `location: Location` on `BufferSigns`. In `collect_signs`, remove `self.git.signs` entries for buffers where `open_repo_of(buffer)` is `None` or the buffer is not loaded, and reset `BufferSigns` (clearing `base`, `hunks`, `compared`, `pending`, and setting `base_state = BaseState::Unknown`) whenever `buf.location() != Some(&signs.location)`. Also call `self.git.signs.remove(&buffer)` in `unload_buffer` and `finish_removal`.

---

## 4. Security & Privacy Assessment

| Control / Threat Vector | Implementation Reviewed | Verdict |
|-------------------------|-------------------------|---------|
| **Untrusted repository code execution (`A12`, `D18`)** | `GitCommand::Discover` ([src/git/mod.rs](file:///workspaces/vied/src/git/mod.rs#L386-L396)) inspects `.git` via `Environment::stat` without spawning `git`; `Editor::follow_trust` ([src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L309-L347)) spawns `git` only after `trust_of == Some(true)` and sends `GitCommand::Close` + clears signs on `:Trust revoke`. | **Needs Fix (`H-1`).** Sound against `.git/config` in untrusted directories under a clean environment, **but** inherited `GIT_DIR` / `GIT_WORK_TREE` / `GIT_CONFIG_*` variables in `git_os` can redirect `git` into an untrusted repository, and `git_opened` does not check `Repository.root` against trust. |
| **Shell injection & argument-flag injection in `git` invocations** | `git_os` ([src/git/mod.rs](file:///workspaces/vied/src/git/mod.rs#L492-L507)) invokes `git` directly via `Environment::spawn` without a shell, prefixes index specs with `:` (`:<path>`, which cannot start with `-`), and passes `--` before `<path>` in `git blame` ([src/git/mod.rs](file:///workspaces/vied/src/git/mod.rs#L473)). | **Sound.** Filenames beginning with `-` (e.g. `--output=...`) or containing shell metacharacters cannot inject flags or shell commands. |
| **Bounded subprocess concurrency, timeouts, & output caps (`G28`)** | `GitService` bounds its command queue (`COMMAND_CAPACITY = 64`, returning `git_busy` on overflow so the core never hangs), caps concurrent `git` processes via `Semaphore::new(4)`, enforces a 10 s timeout (`DEFAULT_TIMEOUT`), pre-checks index blob size via `git cat-file -s` before `git show`, and caps stdout/stderr via `read_limited` (`64 MiB` status, `1 MiB` blame, `max_file_size` index, `64 KiB` stderr). | **Sound** for memory and non-blocking UI; add `ProcessGroup::Own` (**M-1**) so timed-out helper/filter grandchildren are killed with `git`. |
| **Terminal escape & BiDi injection via malicious Git metadata** | `git_os` strips all control characters (`!c.is_control()`) from stderr failure lines; `ui::render` passes status-line branch/upstream strings, file-tree paths/marks, `line_blame` author/summary virtual text, `:Git hunk preview` popups, and `:Trust` diffs through `ui::sanitize` (`sanitize` / `sanitize_to_width`). | **Sound.** Crafted branch names, commit messages, author names, or stderr output cannot inject CSI/OSC sequences or BiDi overrides. |
| **`:Trust` approved-copy reading (`M6.5`, `G21`)** | `config::project::read_approved_copy` ([src/config/project.rs](file:///workspaces/vied/src/config/project.rs#L99-L116)) validates `!hash.is_empty() && hash.chars().all(|c| c.is_ascii_hexdigit())` before joining `<hash>.toml` in `trust_dir`, caps reads to `MAX_CONFIG_BYTES` (1 MiB), restricts `[git]` in project `.vied/config.toml` ([project.rs](file:///workspaces/vied/src/config/project.rs#L34)), and delays the modal trust prompt until `ApprovedConfigRead` arrives. | **Sound** (redact `ServiceMessage::ApprovedConfigRead` in `Debug`, **L-2**). |
| **Buffer content redaction in logs (`G26`, §18.2)** | `GitCommand::Blame { contents: Text }`, `GitEvent::IndexText`, and `DiffJobKind` store buffer contents as `core::text::Text`, whose custom `fmt::Debug` ([rope.rs](file:///workspaces/vied/src/core/text/rope.rs#L104-L112)) prints only byte and line counts. | **Sound** for buffers; redact `ApprovedConfigRead`'s raw `String` (**L-2**). |

---

## 5. Medium & Low Findings

### M-1 [Medium — Subprocess Group Isolation]: `GitService::git_os` omits `ProcessGroup::Own`, leaving `git` filter/hook grandchildren orphaned in `vied`'s terminal process group on timeout or kill

- **Locations:**
  - [src/git/mod.rs](file:///workspaces/vied/src/git/mod.rs#L492-L550) (`git_os`)
  - [src/env/local.rs](file:///workspaces/vied/src/env/local.rs#L228-L290) (`LocalEnv::spawn`, `LocalChild::kill_group`)
- **Problem:**
  Unlike `LspService` ([src/lsp/service.rs](file:///workspaces/vied/src/lsp/service.rs#L463)), `JobRunner`, and `BackgroundJobs` — all of which set `.process_group(ProcessGroup::Own)` — `git_os` leaves `CommandSpec` at its default `ProcessGroup::Inherit`. In `LocalChild`, `kill_group()` only signals the process group when `self.group == ProcessGroup::Own`. If a `git` subprocess spawns helper children (`core.fsmonitor` hook/daemon, `git-lfs` filter process, custom diff/clean/smudge driver, or SSH helper) that hang past `config.timeout` (10 s) or hit `OutputTooLarge`, `child.kill().await` kills only `git` itself, leaving the hung grandchildren alive inside `vied`'s foreground terminal process group.
- **Recommended Fix:**
  Set `.process_group(ProcessGroup::Own)` on `CommandSpec` in `git_os`.

---

### M-2 [Medium — Stale Git Status & Signs on Commits, Push/Fetch, Polled Repositories, and `:!git init`]: Non-recursive `.git` watcher misses ref updates, polled/refreshed repos never refresh cached index blobs, and `git.outside` permanently caches non-repo directories

- **Locations:**
  - [src/git/mod.rs](file:///workspaces/vied/src/git/mod.rs#L254-L291) (`watch`)
  - [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L248-L253) (`Editor::git_refresh`), [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L362-L365) (`GitEvent::Discovered`), and [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L487-L505) (`Editor::git_poll_timer`)
- **Problem:**
  1. **`.git` watcher misses `git commit` (when changes were already staged), `git push`, `git fetch`, and `git reset --soft`:**
     `watch()` watches `git_dir` with `RecursiveMode::NonRecursive` and emits `Changed` **only** when `name == "index" || name == "HEAD"`. When files are already staged (`git add a.txt`) and the user runs `git commit` in another terminal on branch `main`, `.git/HEAD` still contains `ref: refs/heads/main` (untouched) and `.git/index` already matches the commit tree (untouched) — only `.git/refs/heads/main` (or `.git/packed-refs`) changes! Likewise `git push` and `git fetch` update `.git/refs/remotes/...` or `packed-refs`. `vied` receives no `GitEvent::Changed`, leaving stale staged status letters (`A`/`M`) and stale `↑ahead ↓behind` counts in the status line and file tree. (In linked worktrees, `refs/` and `packed-refs` also reside in `--git-common-dir` rather than `--absolute-git-dir`.)
  2. **Polled repositories (`repo.polled = true`) never refresh `signs.base`:**
     When filesystem watching is unavailable (`GitEvent::Unwatched`), `git_poll_timer()` and `git_refresh()` (on `:w`, `FocusGained`, and `ShellDone`) call `self.request_status(index)` **without** calling `self.index_changed(index)`. As a result, `signs.base` is never re-read for the entire session in polled repositories, leaving gutter signs, `:Git diff`, and `:Git hunk reset` diffing against the stale startup index blob even after `:!git add %` or `git commit`.
  3. **`self.git.outside` never clears after `:!git init` or transient `git_busy` errors:**
     `GitEvent::Discovered` inserts `(env, dir)` into `self.git.outside` on both `Ok(None)` and `Err(_)` (including `"the Git service is busy"` when the 64-command queue is full), and `outside` is never cleared. Opening a file in a new directory and running `:!git init` inside `vied` leaves Git permanently disabled for that directory until `vied` is restarted.
- **Recommended Fix:**
  - Query `--git-common-dir` alongside `--absolute-git-dir` in `open()`, and watch `packed-refs` (in `common_dir`) plus `refs/` recursively so branch commits, soft resets, fetches, and pushes fire `GitEvent::Changed`.
  - Refresh `index_changed` in `git_poll_timer()` and after `ShellDone` / `FocusGained` (or include the index object ID from Porcelain v2's `<hI>` field in `FileStatus` so `Editor::git_status` invalidates `BaseState` precisely for buffers whose index blob OID changed, avoiding unnecessary `git show` calls in both watched and polled repos!).
  - Do not insert `(env, dir)` into `self.git.outside` on `Err(_)`, and clear `self.git.outside` inside `git_refresh()`.

---

### M-3 [Medium — Symlinked Directories Inside a Repository]: Lexical `Discover` + `relative` paths fail `git cat-file`, `git blame`, and status marks when editing through an in-repo directory symlink

- **Locations:**
  - [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L183-L224) (`status_marks`, `relative`, `open_repo_of`)
  - [src/git/mod.rs](file:///workspaces/vied/src/git/mod.rs#L386-L420) (`discover`, `open`)
- **Problem:**
  When a file is opened through a symlinked directory inside a repository (e.g., `/repo/current/a.txt` where `current -> v2`), `discover` finds `/repo` and `open_repo_of` computes the lexical relative path `current/a.txt`. Because Git tracks `current` as a mode-`120000` symlink blob rather than a directory tree:
  - `git status --porcelain=v2` reports modifications under `v2/a.txt`, so `a.txt` receives no status-line letter and no merge-conflict highlighting (`has_conflicts` returns `false`);
  - `git cat-file -s :current/a.txt` exits non-zero, which `index_text` maps to `Ok(None)` (treating a tracked file as untracked with no signs and `"the file is not in the index"` on `:Git diff`);
  - `:Git blame` fails with `fatal: no such path` / `Not a directory`.
- **Recommended Fix:**
  Resolve canonical paths via `Environment::canonicalize` when mapping a buffer's `Location` to `Repository.root` (`git rev-parse --show-toplevel`) for `IndexText`, `Blame`, and `status_marks` lookup, while requiring trust on the canonical repository root as well.

---

### M-4 [Medium — Diff Fold Commands & Collapsed-Line Editing]: `fold_command` skips `ensure_diff_fresh()`, `zM` / `zc` breaks cursor/topline invariants (causing `zM` to auto-reopen), and editing on `region.start` types blind behind the summary line

- **Locations:**
  - [src/core/editor/diff.rs](file:///workspaces/vied/src/core/editor/diff.rs#L498-L513) (`Editor::open_region_at_cursor`)
  - [src/core/editor/diff.rs](file:///workspaces/vied/src/core/editor/diff.rs#L978-L1028) (`Editor::fold_command`)
  - [src/ui/render.rs](file:///workspaces/vied/src/ui/render.rs#L911-L920) (`draw_window`)
- **Problem:**
  1. **`fold_command` omits `self.ensure_diff_fresh()`:** Unlike `]c`/`[c` (`diff.rs:669`) and `:diffget`/`:diffput` (`diff.rs:803`), `fold_command` checks `self.tab.diff.comparison.is_none()` directly. Pressing `zR`, `zM`, `zo`, `zc`, or `za` during the 50 ms diff debounce window after `:diffsplit`, `:diffthis`, `:set diffopt=...`, or an edit (or in `:vert diffsplit b.txt | normal! zR`) fails spuriously with `E490: No fold found` or toggles stale region keys.
  2. **`zM` and `zc` leave invalid cursor / `top_line` state:**
     - `zM` (`FoldCommand::CloseAll`) clears `toggled` and returns without snapping `self.window.cursor` to `region.start` when the cursor sits inside a newly collapsed region (`line > region.start`). On the very next `scroll_to_cursor()` call, `open_region_at_cursor()` sees `region.start != line` and **immediately re-opens the fold that `zM` just closed**.
     - `zc` (`FoldCommand::Close`) moves `self.window.cursor` up to `lines.start` without calling `self.scroll_to_cursor()`, leaving `window.top_line() > window.cursor().line` whenever `lines.start < window.top_line()`.
  3. **Blind editing & pinned cursor on `region.start`:** Because `open_region_at_cursor` returns early whenever `region.start == line`, entering Insert/Replace mode (`i`, `a`, `cw`), deleting/modifying characters (`x`, `r`), moving horizontally (`l`, `w`, `$`), or landing on `region.start` via `/pattern` leaves the `+-- N lines:` fold summary banner drawn over line `region.start` and pins `view.cursor` at column 0 (`rect.x`) in `draw_window` while the user edits or moves across the hidden line.
- **Recommended Fix:**
  Call `self.ensure_diff_fresh()` at the top of `fold_command`; on both `Close` and `CloseAll`, move the cursor to `region.start` if it lies inside a closed region and call `self.scroll_to_cursor()`; and expand a closed region at `region.start` whenever the mode enters Insert/Replace/Visual, an edit targets that line, or `cursor.col > ByteCol::ZERO`.

---

### M-5 [Medium — `hlsearch` Across Collapsed Diff Regions]: `draw_window` scans hidden collapsed lines up to `HLSEARCH_MAX_BYTES` per frame, dropping search highlights on visible lines below large folds

- **Locations:**
  - [src/ui/render.rs](file:///workspaces/vied/src/ui/render.rs#L337-L386) (`SearchMatches::find`)
  - [src/ui/render.rs](file:///workspaces/vied/src/ui/render.rs#L820-L828) (`draw_window`)
- **Problem:**
  `draw_window` computes `rows_searched = last_shown.get().saturating_sub(line.get()) + 1` and passes the entire contiguous span `top_line..=last_shown` to `SearchMatches::find`. When diff mode collapses e.g. 50,000 unchanged lines into a single summary row between visible hunks near the top and bottom of a file, `SearchMatches::find` copies and runs the `hlsearch` regex across `HLSEARCH_MAX_BYTES` of **hidden, collapsed lines** on every frame render, hits `if slice.len() > HLSEARCH_MAX_BYTES { break; }` inside the fold, and **fails to highlight any search matches on the visible lines below the collapsed region**.
- **Recommended Fix:**
  Skip collapsed diff regions (keeping at most `HLSEARCH_MARGIN` context lines around each visible segment) when building search slices in `SearchMatches::find`.

---

### M-6 [Medium — Unicode Multi-Codepoint Case-Folding Mismatch in `core::diff`]: `normalize` uses full `.to_lowercase()` while `pieces` truncates to `.to_lowercase().next()` under `'diffopt'` `icase`

- **Locations:**
  - [src/core/diff/mod.rs](file:///workspaces/vied/src/core/diff/mod.rs#L172) (`normalize`)
  - [src/core/diff/mod.rs](file:///workspaces/vied/src/core/diff/mod.rs#L608-L612) (`pieces`)
- **Problem:**
  With `'diffopt'` `icase`, `normalize` expands each character via `out.extend(c.to_lowercase())`, whereas `pieces` keeps only the first scalar via `c.to_lowercase().next().unwrap_or(c)`. For characters whose Unicode lowercase mapping has multiple codepoints (e.g., Turkish `'İ'` U+0130 -> `"i\u{307}"`), `normalize("İ", icase) != normalize("i", icase)` classifies the lines as `LineStatus::Changed`, while `pieces` maps both `'İ'` and `'i'` to `'i'` and produces an empty inline `DiffText` range (`LineStatus::Changed(&[])`).
- **Recommended Fix:**
  Store the full lowercased character sequence (or slice into a normalized buffer) per `Piece` so line normalization and inline character diffing agree on every Unicode scalar.

---

### Low-Severity Findings

- **L-1 [Low — Single-Slot `BlameState.pending` Lets Automatic `[git] blame` Overwrite an Explicit `:Git blame` Command]:** In [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L114-L127) and [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L978-L1035), `BlameState.pending` holds only one request at a time. When `[git] blame = true` is configured, running `:Git blame` (`command = true`) and moving the cursor to another line for 300 ms while `git blame` is still running overwrites `pending` with `(new_request, ..., false)` and drops the user's explicit `:Git blame` message. Separate the command request slot from the automatic virtual-text request slot (and skip re-arming `GIT_BLAME_TIMER` in `collect_blame` when `pending` already matches `here`).
- **L-2 [Low — Unredacted `Debug` on `ServiceMessage::ApprovedConfigRead`]:** While `ProjectConfigFile` implements a custom `Debug` ([src/core/trust.rs](file:///workspaces/vied/src/core/trust.rs#L74-L83)) that omits `.vied/config.toml` file text from logs, `ServiceMessage::ApprovedConfigRead { hash, result: Result<String, String> }` ([src/core/event.rs](file:///workspaces/vied/src/core/event.rs#L440-L447)) derives `Debug` directly on the full approved configuration `String`. Wrap the approved text in `Text` or a small redacted newtype.
- **L-3 [Low — `vied -d` Combined with `-o1` / `-O1` Opens Only One Window]:** In [src/app/args.rs](file:///workspaces/vied/src/app/args.rs#L153-L163), `vied -d -o1 a.txt b.txt` passes `check_diff()` (`2` files) and then returns `Some((Arrangement::Stacked, Some(1)))`, opening only `a.txt` in a single window so `b.txt` never enters diff mode. Floor `window_count` at `self.paths().count()` (or ignore `window_count` when smaller) when `self.diff` is `true`.
- **L-4 [Low — `diff_get_into_current` Omits Trailing `commit_undo()`]:** Unlike `git_hunk_reset` ([src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L963-L969)), `diff_get_into_current` ([src/core/editor/diff.rs](file:///workspaces/vied/src/core/editor/diff.rs#L940-L949)) calls `self.commit_undo()` before `apply_edits` but not after restoring the cursor, allowing a subsequent edit in a `|`-chained Ex command or macro (`:diffget | s/x/y/`) to merge into the `:diffget` undo entry. Add `self.commit_undo()` after `self.clamp_cursor()`.

---

## 6. Prioritized Remediation Checklist

1. **Strip inherited repository-local `GIT_*` variables and verify `Repository.root` trust (`H-1`, `M-1`):**
   - Add `CommandSpec::env_remove` to `crate::env` (after confirming the public API addition per [AGENTS.md](file:///workspaces/vied/AGENTS.md) §5.2), clear Git's `LOCAL_REPO_ENV` + `GIT_AUTHOR_*` / `GIT_COMMITTER_*` variables and set `.process_group(ProcessGroup::Own)` in [src/git/mod.rs](file:///workspaces/vied/src/git/mod.rs#L492-L507), and verify `self.trust_of(env, &opened.root) == Some(true)` in `Editor::git_opened`.
2. **Decode `index_text` and encode `blame` using buffer line-ending and encoding metadata (`H-2`):**
   - Decode `git show :<path>` in [src/git/mod.rs](file:///workspaces/vied/src/git/mod.rs#L444-L449) with the buffer's `Encoding` and `LineEnding` (eliminating CRLF `\r\r\n` corruption and lossy `U+FFFD` replacement on `:Git hunk reset` / `:diffget`), and serialize `blame`'s `--contents -` input with matching line endings, `end_of_line`, and encoding.
3. **Fix `'diffopt'` `closeoff` buffer cleanup and wipe closed `BufferKind::DiffBase` buffers (`H-3`):**
   - Call `self.ex_diffoff(true)` when `closeoff` triggers in [src/core/editor/diff.rs](file:///workspaces/vied/src/core/editor/diff.rs#L253-L261), remove `BufferKind::DiffBase` buffers once `windows_showing == 0` in [src/core/editor/windows.rs](file:///workspaces/vied/src/core/editor/windows.rs#L907-L925) even under `Leave::Hide`, and pre-check `MAX_BUFFERS` in `open_diff_base`.
4. **Clamp `top_fill` so the cursor stays visible and make `cursorbind` / `scrollbind` fold- and filler-aware (`H-4`):**
   - Reduce `top_fill` when `rows > geometry.height` at `top == line` in [src/core/editor/view.rs](file:///workspaces/vied/src/core/editor/view.rs#L309-L328), and use `Geometry` / `scroll_to_cursor` inside `with_window` for `move_bound_cursor` and `scroll_bound`.
5. **Invalidate `BufferSigns` on buffer rename, unload, and non-repo transitions (`H-5`):**
   - Track `location: Location` on `BufferSigns` in [src/core/editor/git.rs](file:///workspaces/vied/src/core/editor/git.rs#L97-L111), reset or remove entries whenever a buffer's `Location` changes or leaves an open trusted repository, and clean up `self.git.signs` in `unload_buffer` / `finish_removal`.
6. **Harden `.git` ref watching, polled index refreshes, symlinks, fold commands, `hlsearch`, and minor polish (`M-2`–`M-6`, `L-1`–`L-4`):**
   - Watch `refs/` and `packed-refs` (in `--git-common-dir`), invalidate changed index blobs in polled/refreshed repos, and clear `self.git.outside` on `git_refresh()` (`M-2`); resolve canonical repo-relative paths across symlinks (`M-3`); call `ensure_diff_fresh()` in `fold_command`, fix `zM`/`zc` cursor/topline updates, and open closed folds on `region.start` edits/horizontal moves (`M-4`); skip collapsed regions in `SearchMatches::find` (`M-5`); align multi-codepoint `icase` folding in `pieces` (`M-6`); and address `L-1`–`L-4`.
