# Code Review: Milestone M9 — Persistence and 1.0, and Project Rename (`vied` -> `guru`)

- **Commits Reviewed:**
  1. `2fc98399e111bad5897c95fbd097f3ccf40a1708648bed97d04da88b9af62702` (`M9 'Persistence and 1.0' implementation`) — 60 files changed (+4,203 / −169 lines)
  2. `f360a0b8ed709d501773d8b11d58c587e635c79996f32c01b3b1ee21ce07a5ac` (`Rename project to 'guru'`) — 313 files changed (+2,767 / −2,765 lines)
- **Branch:** `m9-persistence-and-1.0` (`HEAD` at `f360a0b`)
- **Reference Specifications:**
  - [implementation_plan_2026-12-16.md](file:///workspaces/guru/plans/implementation_plan_2026-12-16.md) (§14 Phases M9.1–M9.6, §3.4 & §17 `Q5`/`Q6`/`D34`/`D37`/`D38`/`G19`–`G29`, §3.5 CI evolution)
  - [initial_design_2026-12-13.md](file:///workspaces/guru/designs/initial_design_2026-12-13.md) (§3.2 NFR-1–NFR-10, §5.4, §5.5, §18, §21–§27)
  - [security_review_2026-12-25.md](file:///workspaces/guru/designs/security_review_2026-12-25.md)
  - [AGENTS.md](file:///workspaces/guru/AGENTS.md) and [rust-instructions.md](file:///workspaces/guru/rust-instructions.md)

---

## 1. Executive Summary

The reviewed commits complete Milestone M9 ("Persistence and 1.0") and rename the project from `vied` to `guru` prior to tagging `1.0.0`:

- **Persistent undo (`M9.1`, `Q5`, `Q6`, design §5.4 & §18):** [persist/undo.rs](file:///workspaces/guru/src/persist/undo.rs), [core/undo.rs](file:///workspaces/guru/src/core/undo.rs), and [core/editor/undofile.rs](file:///workspaces/guru/src/core/editor/undofile.rs) store per-file undo trees in `$XDG_STATE_HOME/guru/undo/<BLAKE3(location)>` behind an 8-byte magic header (`GURUUNDO`) and 4-byte big-endian format version (`1`), followed by JSON (`{location, hash, tree}`) written atomically at mode `0600` up to 256 MiB via `store::write_private` on the journal writer thread. On load, `persist::undo::load` checks the location, compares the BLAKE3 content hash, and runs `UndoTree::validate` off the UI thread before restoring; undo timestamps now use wall-clock time (`Editor::undo_clock`) so `:earlier` and undo ages hold across sessions. `'undofile'` defaults to on (`Q6`), while skip-listed files, unhashed large files, `:setlocal noundofile`, and `--clean` neither read nor write undo files.
- **Remaining persistent state (`M9.2`, design §5.5 & §18):** [core/state.rs](file:///workspaces/guru/src/core/state.rs), [core/editor/persisted.rs](file:///workspaces/guru/src/core/editor/persisted.rs), and [persist/state.rs](file:///workspaces/guru/src/persist/state.rs) extend `state.json` with registers (`a`–`z`, `0`–`9`, `-`, bounded to 50 lines, 10 KiB, and 10,240 block columns, excluding `+`/`*` and sensitive skip-list text, toggleable via `[persist] registers = false`), global marks (`A`–`Z`), exit marks (`'0`–`'9`), the window jump list (100 entries), and per-file marks (`a`–`z`), last-exit cursor position (`'"`), and change list (100 entries across up to 100 files). Concurrent instances merge entries by timestamp under `state.lock`, and opening a non-commit-message file restores the cursor to its last position.
- **Documentation, NFR verification, security hardening, & 1.0 packaging (`M9.3`–`M9.6`):** Help pages in `runtime/doc/` now carry automated coverage assertions for every ex command, guru subcommand ([cmdcomplete.rs](file:///workspaces/guru/src/core/editor/cmdcomplete.rs#L814-L840)), option, named action ([help/mod.rs](file:///workspaces/guru/src/core/help/mod.rs#L376-L395)), and probed configuration key ([config/mod.rs](file:///workspaces/guru/src/config/mod.rs#L1196-L1244)). `:version` reports platform, contract build status, built-in grammars, config file, and state directory. [tests/fuzz.rs](file:///workspaces/guru/tests/fuzz.rs) and [.github/workflows/fuzz.yml](file:///workspaces/guru/.github/workflows/fuzz.yml) fuzz 11 external-input parsers plus editor-level tampered undo/state files; [tests/release_contracts.rs](file:///workspaces/guru/tests/release_contracts.rs#L254-L273) verifies that the compiled release binary contains no `contracts` assertion strings (`D34`); [security_review_2026-12-25.md](file:///workspaces/guru/designs/security_review_2026-12-25.md) maps design §21 threats and `G19`–`G29` to tests; and [.github/workflows/release.yml](file:///workspaces/guru/.github/workflows/release.yml) builds and drafts `1.0.0` archives for all four NFR-8 targets.
- **Project rename (`vied` -> `guru`, commit `f360a0b`):** Thoroughly renames the crate, binary, XDG directories (`$XDG_CONFIG_HOME/guru`, `$XDG_STATE_HOME/guru`, etc.), protected project config directory (`.guru/config.toml`), environment variables (`GURU_LOG`, `GURU_ASKPASS_SOCKET`, `GURU_ASKPASS_TOKEN`, `GURU_TEST_HOOKS`), undo magic (`GURUUNDO`), `tracing` target (`guru::contract`), thread names, 66 `insta` snapshot filenames, workflows, devcontainer config, and help tags/pages. No unintended substring replacements or stale `vied` identifiers remain.

All six mandatory verification commands in [AGENTS.md](file:///workspaces/guru/AGENTS.md) §15 plus `release_contracts` and `crossterm` duplicate checks pass on `HEAD` (**1,620** library unit tests, **92** integration tests, **174** doctests, **10** release-contract checks, and all `divan` baseline benchmarks, with **zero warnings**, **zero `unsafe` blocks**, and **zero `.unwrap()` / `.expect()` calls in production code**).

Line-by-line review uncovered **0 Critical**, **4 High**, **5 Medium**, and **5 Low** issues that should be addressed before tagging `v1.0.0`:

1. **Crafted Undo File with `last_seq == u64::MAX` Causes Self-Loop Cycle & Infinite-Loop OOM Abort (`H-1`, Security / Robustness):**
   - `UndoTree::validate_links` ([core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L780)) accepts `last_seq == UndoSeq(u64::MAX)` (`seq <= self.last_seq`). Making 1–2 edits runs `UndoTree::commit` ([core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L329)), where `self.last_seq.0.saturating_add(1)` saturates to `u64::MAX == self.current` and overwrites `nodes[&u64::MAX]` with `parent: Some(u64::MAX)`. Any subsequent call to `ancestors` (`:undolist`, `:undo 0`, `:earlier 1f`, or pruning) loops forever pushing onto a `Vec` until OOM aborts the process without running the panic hook.
2. **`UndoTree::validate` Does Not Check Inverse Text Round-Trips or That Replayed `changes` Match the Actual Buffer Text at `self.current` (`H-2`, Correctness / Robustness):**
   - In [core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L753-L756), `validate` checks only that `changes` and `inverses` apply without bounds/UTF-8 faults, never checking that `inverses(changes(parent_text)) == parent_text` or that at `child == self.current`, `after == *text`. A damaged or tampered undo file can pass `validate`, replace buffer contents on `u` + `<C-r>` with corrupt text while reporting `is_modified() == false`, or fail `<C-r>` into a `redo_child` with `"guru: internal error: edit splits a UTF-8 character"` after `tree.current` has already advanced out of sync with `buf.text`.
3. **Negative `'undolevels'` Leaves Stale Undo Nodes & `mark_saved()` Clears `unrecorded` Before `save_undo_file()` Checks `tree.has_unrecorded()` (`H-3`, Correctness):**
   - `UndoTree::commit` with `levels < 0` ([core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L324-L328)) sets `self.unrecorded = true` without clearing prior undo nodes, and `Editor::file_written` ([core/editor/files.rs](file:///workspaces/guru/src/core/editor/files.rs#L707)) calls `mark_saved()` (resetting `self.unrecorded = false`) *before* `save_undo_file()` ([core/editor/files.rs](file:///workspaces/guru/src/core/editor/files.rs#L726)), making `tree.has_unrecorded()` in [core/editor/undofile.rs](file:///workspaces/guru/src/core/editor/undofile.rs#L62) dead code and writing an undo file whose transactions do not match the saved file hash.
4. **Symlink & Skip-List Boundary Gaps in Undo Persistence (`H-4`, Security `G26` / `D38`):**
   - `persist::undo::load` and empty-tree `persist::undo::save` ([persist/undo.rs](file:///workspaces/guru/src/persist/undo.rs#L191-L248)) do not validate `$XDG_STATE_HOME/guru/undo` (`dir`) with `O_NOFOLLOW` / ownership / `0700` checks (unlike `recovery_dir`), allowing reads and `fs::remove_file` calls through a symlinked `undo` directory; renaming an edited skip-listed buffer via `:file ~/out.txt` followed by `:w` clears `skip_listed` and writes undo transactions containing deleted skip-list secrets to `undo/`; and oversized undo files (`FileTooLarge`) return `UndoRead::Unusable` without removing the unusable file.

---

## 2. Verification & Plan Compliance Matrix

### 2.1 Mandatory Verification Commands ([AGENTS.md](file:///workspaces/guru/AGENTS.md) §15)

| Check | Command | Result |
|-------|---------|--------|
| Formatting | `cargo fmt -- --check` | **PASS** |
| Clippy (`unwrap_used` & `expect_used` denied) | `cargo clippy --locked --all-targets --all-features -- -D warnings -D clippy::unwrap_used -D clippy::expect_used` | **PASS** (0 warnings across all targets & features) |
| Rustdoc build (`-D warnings`) | `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features` | **PASS** (0 warnings) |
| Documentation tests | `cargo test --locked --doc --all-features` | **PASS** (174 passed, 0 failed, 1 ignored) |
| Library, binary, integration, Vim 9.1 differential, fuzz, PTY, & benchmark targets | `INSTA_UPDATE=no cargo test --locked --all-targets --all-features` | **PASS** (**1,620** lib unit tests including 6 `persist::undo::tests`, 7 `core::editor::undofile::tests`, 8 `core::editor::persisted::tests`, 8 `core::state::tests`, 15 `core::undo::tests`, 11 `persist::state::tests`, help/config/subcommand coverage tests, and all 55 `ui::render::tests` snapshots; **4** `cli`, **1** `diff_vim`, **3** `editing`, **8** `env_conformance`, **2** `error_types`, **20** `file_changes`, **12** `fuzz`, **7** `layering`, **1** default `lsp_servers`, **27** `pty`, **7** `remote_matrix`, and all `baseline` benchmarks = **1,712 passed, 0 failed**) |
| Release-mode contract fallback & binary check (`D34`) | `cargo test --release --locked --test release_contracts` | **PASS** (10 passed, 0 failed, including `the_release_binary_holds_no_contract_checks`) |
| Single `crossterm` version check | `cargo tree --locked --duplicates -e normal` | **PASS** (single `crossterm v0.29.0`) |
| Vulnerability audit | `cargo audit` (1,691 advisories, 414 dependencies) | **PASS** (0 vulnerabilities; 1 expected allowed warning `RUSTSEC-2026-0543` on unused optional `chrono 0.4.46` recorded by Cargo weak dependency features) |
| `unsafe`, `#[allow]`, & residual `vied` audit | Repo-wide scan of tracked files and filenames | **PASS** (0 `unsafe` blocks; 0 new `#[allow]` attributes; 0 residual `vied` identifiers outside 3 historical revision-history entries in `designs/` and `plans/`) |

### 2.2 Milestone M9 & Rename Coverage ([implementation_plan_2026-12-16.md](file:///workspaces/guru/plans/implementation_plan_2026-12-16.md) §14)

| Phase / Commit | Scope | Status & Review Assessment |
|----------------|-------|----------------------------|
| **M9.1** | Persistent undo (`GURUUNDO` + v1 + JSON, BLAKE3 content hash, `undofile` on by default, skip-list exclusion, `:setlocal noundofile`, `--clean`) | Clean architecture and off-thread validation, **but** `UndoTree::validate` misses `last_seq == u64::MAX` self-loops (**H-1**) and inverse/current-text equality (**H-2**), negative `'undolevels'` + `mark_saved()` bypasses `has_unrecorded()` (**H-3**), `undo_dir` skips directory `O_NOFOLLOW` checks on `load` / empty `save` and `:file` loses skip-list taint (**H-4**), and explicit `guru -r` drops restored undo history (**M-4**). |
| **M9.2** | Registers, global & file marks, `'0`–`'9` exits, `'"` last cursor position, jump & change lists in `state.json` (mode `0600`, bounded, skip-list & `persist.registers` respected) | Thoughtful timestamp-preserving merge and custom redacted `Debug` on `SavedRegister`; however, `:delmarks A-Z`/`0-9` and `persist.registers = false` resurrect old entries from disk (**M-1**), unloading a buffer (`:bdelete`/`'nohidden'`) drops in-session marks/cursor (**M-2**), re-jumping from a restored jump line keeps its old timestamp and reorders jumps (**M-3**), `+1` races with `StateLoaded` and `-o`/`-O`/`-p` skip non-current windows (**M-4**), and `SavedRegister::is_valid` allows embedded `'\n'` and empty `lines` (**M-5**). |
| **M9.3** | Complete `:help` coverage (ex commands, guru subcommands, options, named actions, probed config keys), `:Pick help`, `:version`, `README.md` | Excellent self-verifying help coverage tests in [config/mod.rs](file:///workspaces/guru/src/config/mod.rs#L1196-L1244), [cmdcomplete.rs](file:///workspaces/guru/src/core/editor/cmdcomplete.rs#L814-L840), and [help/mod.rs](file:///workspaces/guru/src/core/help/mod.rs#L376-L395); minor doc updates needed in [src/lib.rs](file:///workspaces/guru/src/lib.rs) and [AGENTS.md](file:///workspaces/guru/AGENTS.md) (**L-4**). |
| **M9.4** | Benchmark & PTY latency/memory measurements against NFR-1 to NFR-4 | Recorded in [implementation_plan_2026-12-16.md](file:///workspaces/guru/plans/implementation_plan_2026-12-16.md#L2562-L2584): p99 keystroke-to-frame 4.2 ms (< 16 ms), first frame 33 ms (< 100 ms), 100 MiB open 370 ms (< 2 s), base RSS 23 MiB (< 50 MiB), picker 7.5 ms (< 50 ms). Note debug-mode benchmark runtime in `cargo test --all-targets` (**L-5**). |
| **M9.5** | Fuzz targets ([tests/fuzz.rs](file:///workspaces/guru/tests/fuzz.rs), [fuzz.yml](file:///workspaces/guru/.github/workflows/fuzz.yml)), security review ([security_review_2026-12-25.md](file:///workspaces/guru/designs/security_review_2026-12-25.md)), `D34` binary contract verification | Strong property-based fuzz suite and binary inspection test in [release_contracts.rs](file:///workspaces/guru/tests/release_contracts.rs#L254-L273); tightening `UndoTree::validate` (**H-1**, **H-2**) and `SavedRegister::is_valid` (**M-5**) closes remaining crafted-state/undo vectors. |
| **M9.6** | `1.0.0` version bump, [release.yml](file:///workspaces/guru/.github/workflows/release.yml) for NFR-8 targets, [publish.yml](file:///workspaces/guru/.github/workflows/publish.yml) | Clean 4-target build + draft release workflow with least-privilege permissions and no shell-interpolated `${{ github.ref_name }}`; verify `ubuntu-26.04` runner label in `publish.yml` and add `exclude` / metadata to `Cargo.toml` (**L-3**). |
| **Rename (`f360a0b`)** | Rename `vied` -> `guru` across crate, binary, XDG/project paths, env vars, magic bytes, snapshots, workflows, devcontainer, and docs | Cleanly and consistently executed across all 313 touched files; 4-byte length parity (`vied`/`guru`, `VIEDUNDO`/`GURUUNDO`, `.vied`/`.guru`) preserved all layout widths and snapshot alignments. |

---

## 3. Critical & High-Severity Findings

*(No Critical findings.)*

### H-1 [High — Infinite Loop & OOM Abort on Crafted Undo File (`M9.1` / `M9.5`)]: `UndoTree::validate` accepts `last_seq == u64::MAX`, causing `UndoTree::commit` (`saturating_add(1)`) to create a self-parent cycle that hangs `ancestors` until OOM crash

- **Locations:**
  - [src/core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L316-L353) (`UndoTree::commit`)
  - [src/core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L574-L581) (`UndoTree::ancestors`)
  - [src/core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L766-L812) (`UndoTree::validate_links`)
  - [src/core/editor/undofile.rs](file:///workspaces/guru/src/core/editor/undofile.rs#L344-L371) (`undofile::tests::tamper`)
- **Problem:**
  [security_review_2026-12-25.md](file:///workspaces/guru/designs/security_review_2026-12-25.md) §3 & §6 treat crafted `0600` undo files in `$XDG_STATE_HOME/guru/undo/` (for instance, tampered numbers near `u64::MAX` in findings `F1` and `F2`) as inputs that must never panic, hang, or corrupt the editor.
  1. In `UndoTree::validate_links` ([src/core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L780)), sequence bounds are checked with `seq <= self.last_seq`, which accepts `self.last_seq == UndoSeq(u64::MAX)` (and even `self.current == UndoSeq(u64::MAX)`).
  2. Once that undo file is restored, making one edit (when `current == u64::MAX`) or two edits (when `last_seq == u64::MAX` and `current < u64::MAX`) runs `UndoTree::commit` ([src/core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L329)):
     ```rust
     let seq = UndoSeq(self.last_seq.0.saturating_add(1));
     let node = UndoNode {
         parent: Some(self.current),
         ...
     };
     if let Some(parent) = self.nodes.get_mut(&self.current) {
         parent.children.push(seq);
         parent.redo_child = Some(seq);
     }
     self.nodes.insert(seq, node);
     ```
     `self.last_seq.0.saturating_add(1)` saturates to `UndoSeq(u64::MAX) == self.current`! `self.nodes.insert(seq, node)` **overwrites the existing node `u64::MAX` in `self.nodes` with `parent: Some(UndoSeq(u64::MAX))` (a self-loop)**.
  3. Any subsequent operation that calls `UndoTree::ancestors` ([src/core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L574-L581)) — `:undolist` (`leaves()`), `:undo 0` (`goto()`), `:earlier 1f` (`save_nr_cur()`), or `prune()` on a later edit — enters an infinite loop (`while let Some(seq) = next { out.push(seq); next = Some(u64::MAX); }`), allocating unbounded memory until the process aborts on OOM (bypassing the panic hook and losing unjournaled/unsaved state across all open buffers).
  4. `a_tampered_undo_file_never_breaks_undo` missed this because `tamper()` ([src/core/editor/undofile.rs](file:///workspaces/guru/src/core/editor/undofile.rs#L363)) only mutates `"last_seq"` when `all == true` (`20%` weight), where edit byte ranges are simultaneously mutated ~30% of the time and rejected before editing commands run.
- **Recommended Fix:**
  - In `UndoTree::commit`, use `checked_add(1)` instead of `saturating_add(1)`: if `self.last_seq.0.checked_add(1)` is `None`, set `self.unrecorded = true` and return `None`.
  - In `UndoTree::validate_links`, require `child > seq` for every parent-child edge and require `self.last_seq.0 < u64::MAX` (e.g., `self.last_seq` equals the maximum key in `self.nodes` and `self.last_seq.0 <= u64::from(u32::MAX)` or `< u64::MAX / 2`).
  - Add `"last_seq"` to `unchecked` in `undofile::tests::tamper` and add a dedicated regression test with `last_seq = UndoSeq::new(u64::MAX)`.

---

### H-2 [High — Silent Text Corruption & Desynchronized Redo State on Damaged/Tampered Undo File (`M9.1` / `M9.5`)]: `UndoTree::validate` checks only that `changes` and `inverses` apply without faults, never checking that `inverses` restores the parent text or that `changes` from `origin` reproduces `text` at `self.current`

- **Location:** [src/core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L729-L763) (`UndoTree::validate`)
- **Problem:**
  Look at `UndoTree::validate`:
  ```rust
  let mut origin = text.clone();
  let mut seq = self.current;
  while seq != self.root {
      let Some(node) = self.nodes.get(&seq) else {
          return Err(UndoTreeError::Missing { seq });
      };
      replay(&mut origin, node.inverses.iter().rev(), seq)?;
      seq = node.parent.ok_or(UndoTreeError::Link { seq })?;
  }
  let mut stack = vec![(self.root, origin)];
  while let Some((seq, text)) = stack.pop() {
      ...
      for &child in &node.children {
          ...
          let mut after = text.clone();
          replay(&mut after, child_node.changes.iter(), child)?;
          replay(&mut after.clone(), child_node.inverses.iter().rev(), child)?;
          stack.push((child, after));
      }
  }
  ```
  `validate` discards the output of `replay(&mut after.clone(), child_node.inverses.iter().rev(), child)` without comparing it to the parent `text`, and never checks at `child == self.current` (or `self.root == self.current`) that the downward-replayed text equals the actual buffer `text` read from disk!
  *(Note: even checking `inverses(changes(P)) == P` on every edge is mathematically insufficient on its own, because `g(f(P)) == P` does not imply `f(g(C)) == C` when `C` is outside the image of `f`.)*
  Concretely:
  1. **Silent corruption while reporting `is_modified() == false`:** Suppose the file on disk (`current = 1`) is `"hello\n"`, while a damaged/crafted undo file has `node[1].inverses = [Edit(0..5, "world")]` and `node[1].changes = [Edit(0..5, "XXXXX")]`. Walking up gives `origin = "world\n"`; walking down gives `after = "XXXXX\n"`, and `inverses("XXXXX\n") = "world\n" == origin`. `validate` returns `Ok(())` and `mark_restored()` sets `saved = Some(1)`. Pressing `u` then `<C-r>` changes the buffer to `"XXXXX\n"` while `current == 1 == saved`, so **`buf.is_modified()` is `false`** (allowing `:q` without `E37` or misleading the user into thinking the buffer matches disk).
  2. **Internal contract-violation error & desynchronized `UndoTree::current` on `<C-r>`:** Suppose the file on disk (`current = 1`) is `"héllo"` (6 bytes; byte `2` is inside the 2-byte UTF-8 sequence `é`), `node[1]` has `inverses = [Edit(0..6, "abcdef")]` and `changes = [Edit(0..6, "123456")]`, and `node[2]` (a `redo_child` of `1`) has `changes = [Edit(2..2, "X")]` and `inverses = [Edit(2..3, "")]`. During `validate`, `node[2]` is replayed against `"123456"` (where byte `2` is an ASCII boundary!) and passes `Ok(())`. In the editor, pressing `<C-r>` from the restored state `1` advances `tree.current` to `2` (`redo_one`) and then runs `[Edit(2..2, "X")]` against `"héllo"` in `Editor::apply_unrecorded` ([src/core/editor/history.rs](file:///workspaces/guru/src/core/editor/history.rs#L195-L200)), which logs a contract violation and errors with `"guru: internal error: edit splits a UTF-8 character"` — leaving `tree.current == 2` permanently out of sync with `buf.text`!
- **Recommended Fix:**
  Bind `let current_text = text;` at the top of `UndoTree::validate`. Verify both:
  1. On every edge `seq -> child` from `parent_text`, compute `let mut back = after.clone(); replay(&mut back, child_node.inverses.iter().rev(), child)?;` and return an `UndoTreeError` if `back != parent_text` (or verify each `(change_i, inverse_i)` pair in lockstep).
  2. Whenever a visited node is `self.current` (at `self.root` before the loop, or `child == self.current` inside the loop), return an `UndoTreeError` if its computed text `!= *current_text`.
  Together, (1) and (2) prove by induction that every node `v` in the tree has a unique text `T(v)` preserved identically across any sequence of `u`, `<C-r>`, `g-`, `g+`, and `:undo`, with `T(self.current) == *current_text`.

---

### H-3 [High — Dead Unrecorded-Change Check & Corrupt Undo Files After Negative `'undolevels'` (`M9.1`)]: `UndoTree::commit` with `levels < 0` retains invalidated nodes, and `mark_saved()` clears `self.unrecorded` *before* `save_undo_file()` checks `tree.has_unrecorded()`

- **Locations:**
  - [src/core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L321-L328) (`UndoTree::commit`) and [src/core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L364-L372) (`UndoTree::mark_saved`)
  - [src/core/editor/files.rs](file:///workspaces/guru/src/core/editor/files.rs#L705-L727) (`Editor::file_written`)
  - [src/core/editor/undofile.rs](file:///workspaces/guru/src/core/editor/undofile.rs#L55-L76) (`Editor::save_undo_file`)
- **Problem:**
  1. **Stale nodes remain active when `'undolevels'` becomes negative:** If a buffer already has undo steps (`tree.len() > 1`) and the user sets `:set undolevels=-1` and makes another edit, `UndoTree::commit(-1)` sets `self.unrecorded = true` and returns `None` *without* clearing `self.nodes` (unlike Vim's `u_savecommon`, which frees all undo headers when `p_ul < 0`). Pressing `u` in the same session still plans `self.nodes[&self.current].inverses` against buffer text that has changed underneath it, either failing `apply_unrecorded` with `"guru: internal error"` or modifying the wrong bytes.
  2. **`tree.has_unrecorded()` in `save_undo_file` is unreachable dead code:** In `Editor::file_written` ([src/core/editor/files.rs](file:///workspaces/guru/src/core/editor/files.rs#L705-L727)):
     ```rust
     let unchanged = buf.revision() == revision;
     if unchanged {
         buf.undo_tree_mut().mark_saved(); // sets `self.unrecorded = false`!
     }
     ...
     if unchanged {
         self.save_undo_file(buffer);      // checks `if tree.has_unrecorded()` -> ALWAYS false!
     }
     ```
     Because `mark_saved()` ([src/core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L371)) clears `self.unrecorded = false` nineteen lines before `save_undo_file(buffer)` runs, `tree.has_unrecorded()` in [src/core/editor/undofile.rs](file:///workspaces/guru/src/core/editor/undofile.rs#L62) can never evaluate to `true`. `save_undo_file` therefore writes the stale pre-`undolevels=-1` `UndoTree` alongside the BLAKE3 hash of the *new* file contents, causing the next session that opens the file either to report a damaged undo file or (if byte lengths/boundaries happen to align) to undo into corrupted text.
- **Recommended Fix:**
  - When `levels < 0` in `UndoTree::commit` (and when `UndoTree::abandon_pending` drops non-empty changes), clear `self.nodes` back to a single fresh origin node (`parent: None`, `children: []`, `current = root`) while setting `self.unrecorded = true` and `self.saved = None`. Then `u` cleanly reports `"Already at oldest change"`, and on `:w` `save.tree.is_empty()` removes any outdated undo file on disk.
  - Also preserve or check `had_unrecorded` before `mark_saved()` in `Editor::file_written` so unrecorded edits can never write an inconsistent tree.

---

### H-4 [High — Security (`G26` / `D38` Symlink & Skip-List Boundary Gaps in Undo Files)]: `persist::undo::load` and empty-tree `save` do not validate `undo_dir` against symlinks/ownership, `:file` renames leak skip-listed undo history, and oversized undo files are not removed on `FileTooLarge`

- **Locations:**
  - [src/persist/undo.rs](file:///workspaces/guru/src/persist/undo.rs#L190-L248) (`save`, `load`)
  - [src/app/mod.rs](file:///workspaces/guru/src/app/mod.rs#L371-L375) (`PersistConfig::undo_dir`)
  - [src/core/buffer.rs](file:///workspaces/guru/src/core/buffer.rs#L663-L680) (`may_be_skip_listed`, `set_skip_listed`) and [src/core/editor/filecmd.rs](file:///workspaces/guru/src/core/editor/filecmd.rs#L283-L315) (`ex_file`)
- **Problem:**
  1. **Unchecked `undo_dir` symlink and permissions on `load` and empty-tree `save`:** At startup, `recovery_dir` is validated via `private_path(&dirs.recovery_dir()).await` (`paths::ensure_private_dir`), whereas `undo_dir` is passed raw as `(!args.clean).then(|| dirs.undo_dir())` ([src/app/mod.rs](file:///workspaces/guru/src/app/mod.rs#L374)) so it is created lazily. However:
     - `persist::undo::load(dir, ...)` never calls `store::create_dir` or checks `dir`! `store::read(&dir.join(key), limit)` uses `OFlags::NOFOLLOW`, which only checks the final component (`key`), **not** the parent directory `dir` (`$XDG_STATE_HOME/guru/undo`). If `undo` is a symbolic link (or has looser permissions like `0755`), `load` follows the symlink to read and `fs::remove_file` files in the target directory — violating [src/persist/undo.rs](file:///workspaces/guru/src/persist/undo.rs#L14-L15) (*"undo files have mode 0600 in a directory of mode 0700, and are never read through a symbolic link"*) and design §19.
     - Likewise, when `save.tree.is_empty()` ([src/persist/undo.rs](file:///workspaces/guru/src/persist/undo.rs#L191-L199)), `persist::undo::save` skips `store::create_dir(dir)` and calls `fs::remove_file(dir.join(key))` directly through any symlink at `dir`.
  2. **Renaming a skip-listed buffer via `:file` persists deleted skip-list secrets into `undo/` (`G26`):** Under `G26`, yanks/deletes in a skip-listed buffer (`/tmp/secret`) permanently taint `RegisterValue::sensitive = true` and command/search history lines taint `unsaved = true`, so switching buffers never leaks secrets to `state.json`. By contrast, if a user opens `/tmp/secret`, deletes a password line (`dd`, storing the password in `Buffer::undo`'s `inverses`), renames the buffer to a non-skip-listed path with `:file ~/notes.txt`, and writes `:w`, `FileClassified` sets `buf.set_skip_listed(false)` and `save_undo_file` writes the full undo tree — **including the deleted password from `/tmp/secret`** — to `$XDG_STATE_HOME/guru/undo/<key>`.
  3. **Oversized regular undo files (`FileTooLarge`) are never removed:** When `store::read(&path, limit)` fails with `io::ErrorKind::FileTooLarge` ([src/persist/undo.rs](file:///workspaces/guru/src/persist/undo.rs#L212-L218)), `load` returns `UndoRead::Unusable(...)` before line 241's cleanup removal, contradicting `UndoRead::Unusable`'s rustdoc ([src/core/event.rs](file:///workspaces/guru/src/core/event.rs#L708): *"it was removed"*) and [runtime/doc/undo.md](file:///workspaces/guru/runtime/doc/undo.md#L51), so every subsequent open of that file repeats the error until a non-empty edit is saved over it.
- **Recommended Fix:**
  - Add a `store::check_dir(dir)` helper that opens `dir` with `OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW` and runs `check_private(&opened, 0o700)` (treating `NotFound` as "no undo directory yet"), and call it at the top of `persist::undo::load` and the `save.tree.is_empty()` branch of `persist::undo::save`.
  - Track a sticky `undo_tainted: bool` (or `was_skip_listed: bool`) flag on `Buffer` that becomes `true` whenever `skip_listed` is `true` (cleared only when `set_loaded` replaces the entire text and undo tree from a non-skip-listed file), and check it in `Editor::keeps_undo_file`.
  - When `store::read` returns `io::ErrorKind::FileTooLarge` (which only occurs *after* `open_regular` has verified the target is a regular file owned by the effective user and not a symlink), remove `&path` before returning `UndoRead::Unusable`.

---

## 4. Security & Rename Assessment

### 4.1 Security Controls Reviewed (`M9.1`, `M9.2`, `M9.5`)

| Surface / Control | Implementation Reviewed | Verdict |
|-------------------|-------------------------|---------|
| **Undo file storage, permissions, & atomic writes (§5.4, §18)** | `store::write_private` ([persist/store.rs](file:///workspaces/guru/src/persist/store.rs#L208-L228)) writes to `<key>.<pid>.tmp` with `O_WRONLY \| O_CREAT \| O_EXCL \| O_NOFOLLOW \| O_CLOEXEC`, enforces `0600` and effective-UID ownership on the open fd, `sync_all`s the file, renames into place, and `sync_all`s the directory. `location` collision check (`decoded.location != load.location.to_string()`) prevents hash-collision history mixups. | **Mostly Sound** — enforce `O_NOFOLLOW` + `0700` check on `undo_dir` itself during `load` and empty-tree `save`, and taint undo history across `:file` renames from skip-listed paths (**H-4**). |
| **Untrusted / damaged undo-file validation (`M9.5`, `F1`)** | 256 MiB read/encode limit (`store::read` uses `try_reserve_exact` + `.take(limit + 1)`), magic & version check (`version > 1` preserved untouched, `version == 0` rejected), iterative `validate_links` + `validate` (no recursion stack overflow), saturating `Editor::undo_cursor`. | **Needs Fix (`H-1`, `H-2`).** Reject `last_seq == u64::MAX` / non-increasing child sequences (**H-1**) and enforce `inverses` + `current` text equality (**H-2**). |
| **`state.json` privacy, concurrency, & crafted-input resilience (`M9.2`, `M9.5`, `F2`, `F3`)** | `StateStore` ([persist/state.rs](file:///workspaces/guru/src/persist/state.rs)) locks `state.lock` (bounded 2 s wait), refuses symlinks/FIFOs/foreign UIDs (`O_NOFOLLOW \| O_NONBLOCK`), caps size at 64 MiB, moves corrupt files aside via `fs::hard_link` without overwriting prior backups, leaves newer versions untouched, redacts `SavedRegister` contents in `Debug`, excludes `+`/`*` and `RegisterValue::is_sensitive()` registers, fits restored UTF-8 columns (`fit_column`), and saturates `:marks`/`:jumps`/`:changes` line numbers. | **Mostly Sound** — reject embedded `'\n'` and empty `lines` in `SavedRegister::is_valid` (**M-5**), and purge on-disk registers/deleted marks when `[persist] registers = false` or `:delmarks` is used (**M-1**). |
| **Release-build contract stripping & fail-safe boundaries (`D34`, `M9.5`)** | `contracts` is declared with `features = ["override_debug"]` in [Cargo.toml](file:///workspaces/guru/Cargo.toml#L25), and `the_release_binary_holds_no_contract_checks` ([tests/release_contracts.rs](file:///workspaces/guru/tests/release_contracts.rs#L254-L273)) scans `CARGO_BIN_EXE_guru` bytes to prove zero `contracts` panic strings remain in release binaries while boundary checks return safe results and log to `guru::contract`. | **Sound.** |
| **CI workflow security ([fuzz.yml](file:///workspaces/guru/.github/workflows/fuzz.yml), [release.yml](file:///workspaces/guru/.github/workflows/release.yml), [publish.yml](file:///workspaces/guru/.github/workflows/publish.yml))** | Top-level `permissions: contents: read`; `contents: write` scoped strictly to the final `release` job gated on `if: github.repository == 'rmcnew/guru'`; tag name read via `$GITHUB_REF_NAME` environment variable rather than `${{ ... }}` script interpolation; `--draft --verify-tag` + SHA-256 checksums. | **Sound** (verify `ubuntu-26.04` runner label in `publish.yml`, **L-3**). |

### 4.2 Rename Verification (`vied` -> `guru`, Commit `f360a0b`)

- **Completeness:** `git grep -in 'vied'` and `find . -not -path './.git/*' -not -path './target/*' -iname '*vied*'` confirm zero remaining `vied` occurrences in code, documentation, help tags, tests, snapshots, themes, devcontainer files, git hooks, or workflows (only 3 intentional historical notes in `designs/initial_design_2026-12-13.md` Appendix D and `plans/implementation_plan_2026-12-16.md` §18 recording the `via -> vied -> guru` renames).
- **No accidental over-replacement:** Scanning for `[a-z]guru` and `guru[a-rt-z]` across all tracked files (excluding `Cargo.lock`) confirmed no English words (such as *envied* or *levied*) were corrupted; the only matches are intentional identifiers (`GURUUNDO`, `GuruRun`, `run_guru`, and `oniguruma_mode`).
- **Protocol, path, & binary compatibility:** Because `vied` and `guru` are both 4 ASCII bytes, `.guru` (`src/lsp/confine.rs`, `src/config/project.rs`), `GURUUNDO` (`[u8; 8]` in `src/persist/undo.rs`), `GURU_LOG`, `GURU_ASKPASS_SOCKET`, `GURU_ASKPASS_TOKEN`, `GURU_TEST_HOOKS`, `guru::contract` (`src/core/violation.rs` and `tests/release_contracts.rs`), and all 66 renamed `src/ui/snapshots/guru__ui__render__tests__*.snap` files maintain exact byte/display-column parity and pass every snapshot, help-link, and CLI test.

---

## 5. Medium & Low Findings

### M-1 [Medium — Deleted Global Marks (`:delmarks A-Z`, `:delmarks 0-9`) & Disabled `[persist] registers = false` Resurrect from `state.json` (`M9.2`)]

- **Locations:**
  - [src/core/editor/listing.rs](file:///workspaces/guru/src/core/editor/listing.rs#L120-L145) (`Editor::ex_delmarks`)
  - [src/core/editor/persisted.rs](file:///workspaces/guru/src/core/editor/persisted.rs#L280-L306) (`Editor::add_persisted`)
  - [src/core/state.rs](file:///workspaces/guru/src/core/state.rs#L84-L118) (`SavedState::merge`)
  - [src/persist/state.rs](file:///workspaces/guru/src/persist/state.rs#L274-L303) (`StateStore::save`)
- **Problem:**
  1. **`:delmarks A` resurrects `'A` in the next session:** Deleting a global mark clears `self.file_marks[index] = None`, so `add_persisted` simply omits `'A'` from `state.marks`. When `StateStore::save` merges `state` into `on_disk` (`merged.merge(state, limit)`), `merge_by_time` takes the union of `on_disk.marks` and `state.marks` — writing the deleted `'A'` mark from `on_disk` right back to `state.json`!
  2. **`:delmarks 0` resurrects `'0` immediately in `exit_state()`:** `ex_delmarks` clears `self.file_marks[26..36]`, but `add_persisted` ([src/core/editor/persisted.rs](file:///workspaces/guru/src/core/editor/persisted.rs#L306)) unconditionally executes `state.exits.clone_from(&self.restored.exits)`, ignoring deletions of `'0`–`'9` even before merging with `on_disk`.
  3. **`[persist] registers = false` leaves previously saved registers on disk forever:** When `persist_registers` is `false`, `Editor` emits `state.registers = []`, but `StateStore::save` union-merges `on_disk.registers` with `[]`, preserving old register contents in `state.json` instead of purging them.
- **Recommended Fix:**
  Record timestamped deletion tombstones for deleted `A`–`Z` marks (e.g., `SavedMark` with an empty `file` or `deleted: true` field so `merge_by_time` resolves deletions against concurrent instances by timestamp and then strips tombstones), update `self.restored.exits` when `:delmarks` deletes `'0`–`'9`, and clear `merged.registers` on save when `[persist] registers = false`.

---

### M-2 [Medium — Unloading a Buffer (`:bdelete`, `:bunload`, `'nohidden'`) Loses Session Marks, Change List, & Last Cursor Position (`M9.2`)]

- **Locations:**
  - [src/core/editor/persisted.rs](file:///workspaces/guru/src/core/editor/persisted.rs#L370-L408) (`Editor::saved_files`)
  - [src/core/buffer.rs](file:///workspaces/guru/src/core/buffer.rs#L755-L769) (`Buffer::set_loaded`) and [src/core/buffer.rs](file:///workspaces/guru/src/core/buffer.rs#L843-L856) (`Buffer::unload`)
  - [src/core/editor/trust.rs](file:///workspaces/guru/src/core/editor/trust.rs#L267-L275) (`Editor::save_state_now`)
- **Problem:**
  1. **Exit drops marks/cursor of buffers unloaded during the session:** `Buffer::unload()` sets `self.load = LoadState::NotLoaded` while keeping `self.marks` and `self.last_cursor`. At exit, `saved_files` skips every buffer with `buf.load_state() != LoadState::Loaded` ([src/core/editor/persisted.rs](file:///workspaces/guru/src/core/editor/persisted.rs#L372)), discarding any local marks `a`–`z`, change-list positions, and last cursor position set before `:bdelete`, `:bunload`, or a `'nohidden'` buffer switch.
  2. **Re-opening an unloaded buffer in the same session reverts marks to the *previous* session:** When an unloaded buffer is shown again in the same session, `file_loaded` calls `buf.set_loaded(...)`, which resets `self.marks = BufferMarks::default()` ([src/core/buffer.rs](file:///workspaces/guru/src/core/buffer.rs#L760)), and `restore_file_state` then re-applies `self.restored.files[key]` from the earlier session — wiping marks set earlier in the current session!
  3. **Early `save_state_now` (`:Trust`) before `StateLoaded` overwrites `on_disk.files`:** If a `:Trust` prompt is answered before background `StateLoaded` arrives (`!self.restored.loaded`), `save_state_now` writes a `SavedFile` with `time = now`, `last = (1, 0)`, and empty `marks`/`changes` that overwrites the file's older saved marks and last position on disk. Also, `Editor::saved_state()` / `exit_state()` omits untouched `self.restored.files` entries (unlike `exits`, `marks`, `jumps`, and `registers`).
- **Recommended Fix:**
  Snapshot a `Loaded` buffer's `SavedFile` record into `self.restored.files` inside `Editor::unload_buffer`, include untouched `self.restored.files` records in `saved_files`, and avoid emitting `SavedFile` records from `saved_files` until `self.restored.loaded` is `true` (or only once the user has actually moved/marked/edited the buffer).

---

### M-3 [Medium — Re-Jumping from a Line Present in Restored Jumps Preserves the Old Session's Timestamp, Reordering or Evicting the Newest Jump (`M9.2`)]

- **Locations:**
  - [src/core/editor/persisted.rs](file:///workspaces/guru/src/core/editor/persisted.rs#L118-L129) (`restore_persisted`) and [src/core/editor/persisted.rs](file:///workspaces/guru/src/core/editor/persisted.rs#L307-L318) (`add_persisted`)
  - [src/core/state.rs](file:///workspaces/guru/src/core/state.rs#L105-L107) (`SavedState::merge`)
- **Problem:**
  `self.restored.jumps` is a `HashMap<(String, u64), u64>` keyed only by `(file, line)`. If Session 1 saved jumps `[(/a.txt, 10, t=1000), (/a.txt, 20, t=1000)]`, and in Session 2 (`t = 2050`) the user jumps from line 50 and later jumps **from line 10** again, `JumpList::push` moves `(/a.txt, 10)` to the end of `window.jumps` (`[20, 50, 10]`) as the newest jump. On exit, `add_persisted` looks up `("/a.txt", 10)` in `self.restored.jumps`, gets `Some(1000)`, and stamps the newest jump with `1000` instead of `2050`. `exit_state()` calls `state.merge(...)`, which sorts by `time` and reorders `[20, 50, 10]` into `[20, 10, 50]` — breaking `<C-o>` jump order in the next session and evicting `line 10` among the oldest entries when the list reaches `JUMPS_LIMIT`.
- **Recommended Fix:**
  Keep `restored.jumps` as an ordered `Vec<((String, u64), u64)>`. Because `JumpList::push` only removes an existing line and appends to the end, surviving un-revisited jumps always form a strictly increasing index subsequence of `restored.jumps` at the front of `window.jumps().entries()`; as soon as an entry is not found strictly after the previous matched index (or a new jump is seen), stamp it and every subsequent entry with `now`.

---

### M-4 [Medium — Startup `+1` Commands Race with `StateLoaded`, Multi-Window Startup (`-o`, `-O`, `-p`) Skips Non-Current Windows, & Explicit `guru -r` Drops Undo History (`M9.1` / `M9.2`)]

- **Locations:**
  - [src/core/editor/persisted.rs](file:///workspaces/guru/src/core/editor/persisted.rs#L65-L68) and [src/core/editor/persisted.rs](file:///workspaces/guru/src/core/editor/persisted.rs#L125-L154) (`Restored::awaiting`, `restore_persisted`, `restore_file_state`)
  - [src/core/editor/mod.rs](file:///workspaces/guru/src/core/editor/mod.rs#L850-L873) (`Editor::run_commands`) and [src/core/editor/mod.rs](file:///workspaces/guru/src/core/editor/mod.rs#L1815-L1821) (`Editor::file_loaded`)
  - [src/core/editor/recovery.rs](file:///workspaces/guru/src/core/editor/recovery.rs#L222-L225) (`Editor::recovery_found`)
- **Problem:**
  1. **`guru +1 file` / `guru +/line1_match file` race:** When `FileLoaded` arrives before `StateLoaded`, `restore_file_state` records `awaiting = Some((buffer, Position(0, 0)))`. Running `+1` leaves the cursor at `Position(0, 0)`. When `StateLoaded` then arrives, `window.cursor() == pos` is still `true`, so `restore_persisted` jumps away from line 1 to the previous session's `last` line — overriding the explicit `+1` command (whereas if `StateLoaded` arrives first, `+1` runs after `restore_file_state` and stays on line 1).
  2. **`guru -o a b`, `-O`, and `-p` only restore the first window's cursor:** `restore_file_state` checks `buffer == self.window.buffer()`, and `awaiting` holds only one `(BufferId, Position)`, so non-current windows and tab pages opened at startup stay at line 1 instead of restoring each file's `'"` position.
  3. **Explicit recovery (`guru -r file`, `:recover file`) drops persistent undo history:** `file_loaded` queues `FindRecovery` before `LoadUndo(revision = R1)`. With `explicit == true`, `RecoveryFound` immediately applies `recover_text` (bumping `buf.revision()` to `R2`), so `UndoRead(revision = R1)` arriving right behind it is discarded by `buf.revision() == revision` (losing pre-crash undo history that interactive `r` recovery preserves), and `UndoRead::Mismatch` overwrites `"Recovery completed..."` on the message line.
- **Recommended Fix:**
  Clear `self.restored.awaiting` for `self.window.buffer()` whenever `run_commands` runs a startup command; track `awaiting` per window `(WindowId, BufferId, Position)` across `all_windows()` so `-o`/`-O`/`-p` restore every unplaced window's cursor; and defer or rebase `LoadUndo` when `recover_on_load` (`explicit` recovery) is pending for `buffer`.

---

### M-5 [Medium — `SavedRegister::is_valid` Permits Embedded `'\n'` and Empty `lines`, & `Dispatcher::backlog` Is Unbounded (`M9.1` / `M9.2` / `M9.5`)]

- **Locations:**
  - [src/core/state.rs](file:///workspaces/guru/src/core/state.rs#L215-L227) (`SavedRegister::is_valid`)
  - [src/core/registers.rs](file:///workspaces/guru/src/core/registers.rs#L162-L198) (`RegisterValue::new`)
  - [src/app/dispatch.rs](file:///workspaces/guru/src/app/dispatch.rs#L258) and [src/app/dispatch.rs](file:///workspaces/guru/src/app/dispatch.rs#L400-L478) (`backlog`, `flush_backlog`, `persist_in_order`)
- **Problem:**
  1. `RegisterValue` documents that *"The lines carry no line breaks"* ([src/core/registers.rs](file:///workspaces/guru/src/core/registers.rs#L162)), and `put_lines`, `put_block`, `:put`, and `:registers` assume one logical line per `String` element. However, `SavedRegister::is_valid()` does not reject `self.lines.is_empty()` or elements containing `'\n'` (note `persisted::tests::fuzz` used `".{0,4}"`, where `.` excludes `'\n'`). A crafted `state.json` with `lines: ["a\nb"]` misaligns `put_block`, miscomputes `end_line` and line-count reports in `put_lines` / `:put`, and puts raw newlines into `:registers`; `lines: []` becomes `[""]` in `RegisterValue::new`, mismatching `restored.registers` (`[]`) and bumping register timestamps on exit.
  2. `Dispatcher::backlog` (`VecDeque<PersistRequest>`) is unbounded, does not coalesce superseded `PersistRequest::SaveUndo` requests for the same `Location` (each holding a cloned `UndoTree` of up to 256 MiB), and is never flushed when `ServiceMessage` replies arrive from the journal writer — only when new persistence effects or shutdown occur.
- **Recommended Fix:**
  Add `!self.lines.is_empty() && self.lines.iter().all(|l| !l.contains('\n'))` to `SavedRegister::is_valid()` (and include `"\n"` in `persisted::tests::fuzz`'s line strategy); in `Dispatcher`, flush `self.backlog` whenever persistence replies are drained, coalesce queued `SaveUndo` entries for the same `location`, and cap `backlog` capacity (replying with `UndoRead::None` / `RecoveryFound { found: None }` and logging a warning if the cap is exceeded).

---

### Low-Severity Findings

- **L-1 [Low — Missing `#[ensures]` Contracts on New M9 Public Module-Boundary APIs ([AGENTS.md](file:///workspaces/guru/AGENTS.md) §1 Rule #9 & §7.2)]:** Commit `2fc9839` added 4,203 lines across `core::state`, `core::undo`, `core::marks`, `core::registers`, and `persist::undo` without adding any `#[ensures]` or `#[requires]` contract attributes — even in [src/core/state.rs](file:///workspaces/guru/src/core/state.rs#L84), where `SavedState::merge` has no `#[ensures]` directly above `merge_history` and `merge_recent` which both carry `#[ensures]`. Add `#[ensures]` postconditions to `SavedState::merge` (enforcing `FILES_LIMIT`, `EXITS_LIMIT`, `JUMPS_LIMIT`, history `limit`, and `SavedRegister::is_valid`), `BufferMarks::restore_changes` (`len <= CHANGE_LIST_SIZE`), `JumpList::restore` (`len <= JUMP_LIST_SIZE`), `UndoTree::mark_restored` (`!self.is_modified()`), and `persist::undo::encode` (magic header & `len <= limit`).
- **L-2 [Low — No End-to-End PTY Test for Persistent Undo & Persisted State Across Binary Restarts (`M9.1` / `M9.2`)]:** [tests/pty.rs](file:///workspaces/guru/tests/pty.rs) tests crash recovery across binary restarts, but has no end-to-end test exercising normal `:wq` shutdown and fresh startup of the real `guru` binary to verify that undo history (`u`), cursor restoration (`'"`), registers (`"ap`), global/exit marks (`'A`, `'0`), and `--clean` isolation work end to end through `app::run`.
- **L-3 [Low — Crates.io Package Payload & `publish.yml` Runner Label (`M9.6`, [Cargo.toml](file:///workspaces/guru/Cargo.toml), [publish.yml](file:///workspaces/guru/.github/workflows/publish.yml))]:**
  - `cargo package --list --locked` currently bundles 391 files, including `code_reviews/`, `designs/`, `plans/`, `git-hooks/`, and `proptest-regressions/`. Adding `exclude = [".devcontainer/", ".github/", "code_reviews/", "designs/", "git-hooks/", "plans/", "proptest-regressions/"]` plus crates.io `keywords` and `categories` to [Cargo.toml](file:///workspaces/guru/Cargo.toml) keeps the `.crate` archive lean and matches [rust-instructions.md](file:///workspaces/guru/rust-instructions.md) §Project Organization.
  - [publish.yml](file:///workspaces/guru/.github/workflows/publish.yml#L20) specifies `runs-on: ubuntu-26.04`, whereas [build-and-test.yml](file:///workspaces/guru/.github/workflows/build-and-test.yml), [fuzz.yml](file:///workspaces/guru/.github/workflows/fuzz.yml), and [release.yml](file:///workspaces/guru/.github/workflows/release.yml) use `ubuntu-latest` or `ubuntu-24.04`. Verify that `ubuntu-26.04` is an active GitHub-hosted runner label (or use `ubuntu-latest`) so pushing `v1.0.0` does not queue indefinitely.
- **L-4 [Low — Minor Crate Doc & `AGENTS.md` Drift ([src/lib.rs](file:///workspaces/guru/src/lib.rs), [AGENTS.md](file:///workspaces/guru/AGENTS.md))]:**
  - [src/lib.rs](file:///workspaces/guru/src/lib.rs#L9) still describes `persist` only as `"crash recovery"`, `blake3` (line 21) without undo-file keys/hashes, and `serde_json` (line 39) as `"the state file, state.json, that keeps command-line history and recent files between sessions"` (omitting undo files, registers, marks, jump/change lists, and trust records).
  - [AGENTS.md](file:///workspaces/guru/AGENTS.md#L100) §2.4 still begins with *"The project is at an early stage"* right before noting that M0–M9 are done and the crate is `1.0.0` (which `README.md` already updated), and §3's Repository Layout table omits `README.md` and `code_reviews/` ([AGENTS.md](file:///workspaces/guru/AGENTS.md) §18).
- **L-5 [Low — Debug-Mode Benchmark Runtime in `cargo test --all-targets` & Pre-Tag Human Sign-Off Items]:**
  - Under `cargo test --locked --all-targets --all-features` (and `git-hooks/pre-commit`), [benches/baseline.rs](file:///workspaces/guru/benches/baseline.rs) runs each benchmark once in unoptimized debug mode with `AllocProfiler` and contracts active, where `ex::macro_substitute_per_line(100_000)` alone takes ~4 minutes. Using a smaller input size under `#[cfg(debug_assertions)]` (while keeping `[10_000, 100_000]` in release/`cargo bench`) would cut `pre-commit` and `cargo test --all-targets` wall time by ~4 minutes without affecting release benchmarks.
  - Per [implementation_plan_2026-12-16.md](file:///workspaces/guru/plans/implementation_plan_2026-12-16.md) §11 and §13 M8.5, the manual live-credential preset checklist (`P1`–`P14` for `claude-agent-acp` and `agy acp`) and self-hosting checkpoint remain human sign-off items prior to pushing the `v1.0.0` release tag.

---

## 6. Prioritized Remediation Checklist

1. **Harden `UndoTree::commit` and `UndoTree::validate` against crafted/damaged undo files (`H-1`, `H-2`):**
   - Use `checked_add(1)` in `UndoTree::commit` ([src/core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L329)), require `child > seq` and `last_seq < u64::MAX` in `validate_links`, and verify both `back == parent_text` on every edge and `node_text == *current_text` at `self.current` in `UndoTree::validate` ([src/core/undo.rs](file:///workspaces/guru/src/core/undo.rs#L729-L763)), adding regression tests and `"last_seq"` tampering coverage.
2. **Fix negative `'undolevels'` undo clearing and `has_unrecorded()` ordering (`H-3`):**
   - Reset `self.nodes` to a single empty root when `UndoTree::commit` runs with `levels < 0` (or `abandon_pending` drops edits), and ensure `save_undo_file` never saves a non-empty tree after unrecorded edits ([src/core/editor/files.rs](file:///workspaces/guru/src/core/editor/files.rs#L705-L727)).
3. **Close `undo_dir` symlink checks, `:file` skip-list taint, and `FileTooLarge` cleanup (`H-4`):**
   - Validate `undo_dir` with `O_NOFOLLOW | O_DIRECTORY` and `check_private(..., 0o700)` in `persist::undo::load` and empty-tree `persist::undo::save` ([src/persist/undo.rs](file:///workspaces/guru/src/persist/undo.rs#L190-L248)), track sticky skip-list taint on `Buffer` across `:file` renames, and unlink user-owned regular undo files that fail `store::read` with `FileTooLarge`.
4. **Fix persisted mark deletions, `[persist] registers = false` cleanup, unloaded-buffer state, jump timestamps, and startup cursor races (`M-1`–`M-4`):**
   - Persist `:delmarks A-Z` tombstones, update `restored.exits` on `:delmarks 0-9`, and clear `on_disk.registers` when `persist_registers` is `false` (`M-1`); snapshot `SavedFile` state on buffer unload and guard pre-`StateLoaded` `:Trust` saves (`M-2`); track restored jump order so re-visited jump lines get `time = now` (`M-3`); and clear `awaiting` on startup `+` commands, support multi-window `-o`/`-O`/`-p` cursor restoration, and coordinate explicit `guru -r` recovery with `LoadUndo` (`M-4`).
5. **Tighten `SavedRegister::is_valid`, bound `Dispatcher::backlog`, and apply 1.0 polish (`M-5`, `L-1`–`L-5`):**
   - Reject empty `lines` and embedded `'\n'` in `SavedRegister::is_valid()` (`M-5`), bound/flush/coalesce `Dispatcher::backlog` (`M-5`), add `#[ensures]` contracts on M9 module-boundary functions (`L-1`), add a restart round-trip test in [tests/pty.rs](file:///workspaces/guru/tests/pty.rs) (`L-2`), add `exclude` + `keywords`/`categories` to [Cargo.toml](file:///workspaces/guru/Cargo.toml) and verify `publish.yml`'s runner label (`L-3`), and update [src/lib.rs](file:///workspaces/guru/src/lib.rs) and [AGENTS.md](file:///workspaces/guru/AGENTS.md) (`L-4`).
