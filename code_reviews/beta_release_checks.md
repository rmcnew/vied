# Beta Release Checks: Project-Wide Review

- **Date:** 2026-12-26
- **Revision reviewed:** `a1e29f6` on branch `beta_release_checks` (the merge of M9 and its
  code review fixes into `main`; the working tree was clean)
- **Scope:** the whole crate (210 source files, about 103,000 lines of production code and
  52,000 of tests), the workflows, and the packaging, checked against
  - [implementation_plan_2026-12-16.md](../plans/implementation_plan_2026-12-16.md): the
    milestones, exit criteria, and release gates;
  - [initial_design_2026-12-13.md](../designs/initial_design_2026-12-13.md): the decisions,
    the open questions, and the security model (§21);
  - [security_review_2026-12-25.md](../designs/security_review_2026-12-25.md): every threat
    and resolution, and the tests it cites;
  - [AGENTS.md](../AGENTS.md) and [rust-instructions.md](../rust-instructions.md).

## 1. Summary

The implementation is in good shape for a beta. Every verification command passes on
`a1e29f6`, and so do the suites that need real programs: language servers, `sshd`, Podman,
and the Dev Containers CLI. The package builds from its own sources. Automated scans of the
production code found no `unsafe`, no `unwrap`, `expect`, or explicit panic outside the
`test-util` hook, and no unchecked slicing of outside input. Every pattern is compiled in one
place, and every process starts from an argument vector. All 128 tests that the security
review cites exist and pass, and every `requires` contract has a release-mode case.

The review found **1 High**, **3 Medium**, and **4 Low** issues:

| # | Severity | Finding |
|---|----------|---------|
| [H-1](#h-1-saving-gives-a-file-owned-by-someone-else-to-the-user-who-saves-it) | High | Saving a file owned by someone else gives it to the user who saves it, locally and over SSH; Vim writes such a file in place |
| [M-1](#m-1-a-panic-on-a-background-thread-gives-the-terminal-back-while-the-editor-keeps-running) | Medium | A panic on any background thread or task gives the terminal back while the editor keeps running |
| [M-2](#m-2-the-release-and-publish-jobs-run-third-party-actions-by-mutable-tag) | Medium | The release and publish jobs run third-party actions by mutable tag, with the rights to draft releases and publish the crate |
| [M-3](#m-3-two-release-gates-of-the-plan-are-still-open) | Medium | Two release gates of the plan are still open: the preset checklist (M8.5) and the self-hosting checkpoint (§11) |
| [L-1](#l-1-the-file-watch-of-language-servers-queues-events-without-a-bound) | Low | The file watch of language servers queues every event, unfiltered, on an unbounded channel |
| [L-2](#l-2-private-log-files-are-opened-by-name-after-a-check) | Low | Private log files are opened by name after a symbolic-link check, not with `O_NOFOLLOW` |
| [L-3](#l-3-the-approved-copy-of-a-project-configuration-is-rewritten-in-place) | Low | The approved copy of a project configuration is truncated and rewritten in place, and a failure is only logged |
| [L-4](#l-4-the-security-review-and-the-design-lag-the-code) | Low | The security review and the design's decision table lag the code |

H-1 should be fixed before the beta: it silently changes who owns a user's file and who can
write it, and the design and help both say saves keep permissions as Vim's `backupcopy=auto`
does. M-1 and M-2 are worth fixing before 1.0. M-3 is the maintainer's work and cannot be
done in CI.

## 2. Verification

### 2.1 Commands (AGENTS.md §15 and CI)

All were run on `a1e29f6` in the devcontainer.

| Check | Command | Result |
|-------|---------|--------|
| Tests, all targets | `INSTA_UPDATE=no cargo test --locked --all-targets --all-features` | Pass: 1,649 library tests and 93 integration tests, 0 failures. Vim 9.1 and Git were present, so nothing was skipped: 950 of the 985 editing cases were compared with Vim (the other 35 cannot run there and say why) |
| Doctests | `cargo test --locked --doc --all-features` | Pass: 175 passed, 1 ignored |
| Clippy | `cargo clippy --locked --all-targets --all-features -- -D warnings -D clippy::unwrap_used -D clippy::expect_used` | Pass, no warnings |
| Formatting | `cargo fmt -- --check` | Pass |
| Rustdoc | `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features` | Pass, no warnings |
| Audit | `cargo audit` | Pass: no vulnerabilities; the one allowed warning, RUSTSEC-2026-0543 (`chrono` unmaintained), is for an optional dependency that is never built (plan §3.3, B8) |
| Release contracts | `cargo test --release --locked --test release_contracts` | Pass: 10 passed, including `the_release_binary_holds_no_contract_checks` |
| Real language servers | `cargo test --locked --all-features --test lsp_servers -- --ignored` | Pass: 3 passed (rust-analyzer, clangd, gopls) |
| Remote environments | `cargo test --locked --all-features --test remote -- --ignored` | Pass: 15 passed (`sshd`, Podman, Dev Containers CLI) |
| One `crossterm` | `cargo tree --locked --duplicates -e normal` | Pass: no second copy |
| Package | `cargo package --locked` | Pass: 371 files; the packaged crate builds without warnings |

### 2.2 Automated scans of the production code

Test modules and test-only files were removed first, so that these counts are of production
code only.

| Scan | Result |
|------|--------|
| `unsafe` | None |
| `panic!`, `unreachable!`, `todo!`, `unimplemented!`, `assert!` | One `panic!`: the `:DebugPanic` hook, compiled only with `test-util` and run only with `GURU_TEST_HOOKS=1` |
| `#[allow(...)]` | Three, each scoped and commented: `deprecated` in `core/clock.rs` (until the MSRV has `try_update`), and `unreachable_patterns` and `dead_code` in `core/syntax/grammar.rs` (grammars left out by features) |
| Range slicing and integer indexing | Seven slices and five indexes; each is at an ASCII boundary, on a list that is never empty, or on a fixed-size table |
| `as` casts between integers | 29; each widens, or converts a size guru made |
| Process launches | Every process starts from an argument vector. `sh -c` is used only for the user's own `:!`, `:grep`, and `:make` commands, and for the fixed POSIX wrapper of remote environments, which receives every value as a positional parameter. Over SSH each argument is escaped by `openssh`'s `args`; `raw_arg` is never used |
| Regular expressions | One construction site (`core/search/pattern.rs`), after validation, with a backtrack limit, `multi_line(true)`, and `crlf(false)` |
| Environment variables | Read only through `app::paths::EnvLookup`, and in `main.rs` for the askpass helper |
| Blocking calls in async code | `std::fs` appears only on the blocking pool, on service threads, or during startup and the panic hook |
| Unbounded channels | Two: remote connection statuses (few) and the LSP file watch ([L-1](#l-1-the-file-watch-of-language-servers-queues-events-without-a-bound)) |
| Ignored results (`let _ =`) | 306, all checked by file. They are sends whose receiver is gone at shutdown, options set to values known to be valid, and clean-up after an error already being returned. None drops a write or a journal record silently |

### 2.3 The security review's evidence

The review ties threats to tests written `file::test`. A script matched all 128 citations to
functions in the named files; none is missing, and all of them pass. Section 5 of the review
says every precondition at the boundaries of design §5.3 has a release-mode case; checked:
all 18 functions with a `requires` contract are exercised in `tests/release_contracts.rs`,
directly or through their public callers (`EnvHandle::read_to_end` and `EnvHandle::spawn`
for the two helpers in `env/mod.rs`).

## 3. Plan and design conformance

- **Milestones.** M0–M9 are implemented as the plan describes, and the plan's M9 notes and
  measurements match the code (NFR-1 to NFR-4 met). The traceability table's requirements
  each have code and tests; hex editing is still planned, as the README says.
- **Exit criteria not yet met:** the M8 criterion "both presets are verified manually" and the
  self-hosting checkpoint ([M-3](#m-3-two-release-gates-of-the-plan-are-still-open)).
- **Design decisions.** All open questions are decided except Q13 (the default skip list),
  which the plan leaves to the self-hosting checkpoint. D27, D28, D35, and D36 are built as
  described but still marked "Proposed" ([L-4](#l-4-the-security-review-and-the-design-lag-the-code)).
- **Vim compatibility.** The differential suite has 985 cases checked against Vim 9.1. Only
  one is listed as a deliberate deviation; 35 that Vim cannot run say why. The one
  undocumented difference found is H-1.

## 4. Findings

### H-1: Saving gives a file owned by someone else to the user who saves it

- **Where:**
  - [src/env/local_write.rs](../src/env/local_write.rs): `write` chooses the method at line
    340, and `replace` (line 368) ignores the result of `fchown` (line 403);
  - [src/env/ssh.rs](../src/env/ssh.rs): `write` chooses the method at line 810, and
    `replace` (line 841) never compares owners.
- **What happens.** A file is written in place only if it has several hard links or its
  directory is not writable. Otherwise a temporary file is renamed over it. When the file
  belongs to another user, the `fchown` that would keep its owner and group fails for a
  non-root user and is ignored. The new file therefore belongs to the user who saved it,
  with that user's primary group, and gets the old mode bits. Over SFTP the replaced file
  always belongs to the SSH user. ACLs and extended attributes (SELinux labels, macOS
  metadata) are not copied in either case.
- **Reproduced** with the debug binary of `a1e29f6`, running as the unprivileged user `ubuntu`
  (uid 1000) on a file owned by root, with group `ubuntu` and mode 0664, in a group-writable
  directory:

  ```
  before:  -rw-rw-r-- 1 0    1000 f.txt
  guru --clean '+s/shared/edited/' +wq f.txt
  after:   -rw-rw-r-- 1 1000 1000 f.txt      (owner changed from root to ubuntu)
  ```

  Vim 9.1 (`vim -u NONE -i NONE -es -c 's/shared/edited/' -c wq`), on the same kind of file
  as the same user, kept the owner (uid 0).
- **Why it matters.** On shared machines and in group-owned project directories, editing a
  colleague's file takes it from them. When the file's group is not the editor's primary
  group (and the directory is not set-group-ID), the group's members also lose write access.
  The original owner can no longer change the file's mode. This contradicts the design
  (§5.6 "Saving", step 3: "Vim's `backupcopy=auto` behavior") and AGENTS.md §11 ("preserve
  file permissions"). The help ([editing.md, `safe-write`](../runtime/doc/editing.md)) and
  the README say the file "keeps its permissions". The container environment already gets
  this right: it writes through the host path only when the host owner is the current user,
  and otherwise inside the container.
- **Recommendation.** Do what Vim's `bufwrite.c` does for `backupcopy=auto`:
  1. Locally, after `fchown` on the temporary file, `fstat` it. If its uid, gid, or mode
     differs from the original's, remove it and write in place, through the existing backup
     path. As a cheaper first test, write in place when the original's uid differs from
     `geteuid()`.
  2. Over SFTP, compare the original's uid and gid (from `MetaData`) with the temporary
     file's after `set_permissions`, or with the user's ids from the connection. Write in
     place when they differ.
  3. Decide whether to copy ACLs and extended attributes. Vim copies them; if guru does not,
     say so in `differences.md`.
  4. Test the decision as a unit, with metadata whose owner differs. Add an end-to-end test
     that runs only as root and saves as another user, ignored by default like the other
     tests that need the machine set up.

### M-1: A panic on a background thread gives the terminal back while the editor keeps running

- **Where:** [src/app/crash.rs](../src/app/crash.rs) (`install`, line 111) and
  [src/ui/terminal.rs](../src/ui/terminal.rs) (`enter`, line 30, where `ratatui::try_init`
  adds ratatui's hook). `Cargo.toml` sets no panic strategy, so release builds unwind.
- **What happens.** The panic hook is process-wide. A panic in any thread runs ratatui's hook,
  which leaves raw mode and the alternate screen, and then guru's, which writes final
  snapshots and a crash report. That includes the persistence writer, the clipboard and
  picker threads, a `tokio::spawn` task, or `spawn_blocking` work. Only a panic on the main
  thread ends the process. Tokio catches a panic in a task, and a `std::thread` simply ends,
  so the event loop keeps drawing into a terminal in cooked mode. Keys are echoed and
  line-buffered, and the screen is garbled. The dead service is noticed only where a send
  fails: the journal writer's failure is reported (`RecoveryStatus`), while others answer
  "busy" or fall silent. No code inspects `JoinError::is_panic`.
- **How likely.** Production code holds no panic, and contracts are compiled out of release
  builds, so it takes a bug in a dependency or an overlooked arithmetic edge. Fuzzing found
  two such panics in M9 (security review F1 and F2), both in the core.
- **Recommendation.** Make the outcome of a panic the same on every thread. Either:
  - in the hook, when the panicking thread is not the event loop's, write the snapshots and
    the report and then `std::process::abort()`, so the next start offers recovery; or
  - leave the terminal alone for other threads, and let the event loop report the service
    as stopped (from the `JoinError` or a flag set by the hook), so the user can save and
    quit.

  Test it with a test-only hook that panics in a spawned task, run in the pseudo-terminal
  harness, and check what is on the screen afterwards.

### M-2: The release and publish jobs run third-party actions by mutable tag

- **Where:** [.github/workflows/publish.yml](../.github/workflows/publish.yml) (lines 30 and
  34) and [.github/workflows/release.yml](../.github/workflows/release.yml) (lines 50 and
  55).
- **What happens.** The `publish` job has `id-token: write` and gets a crates.io token from
  `rust-lang/crates-io-auth-action@v1`. In the same job it runs `dtolnay/rust-toolchain@stable`,
  which names a branch. The `release` job's build steps restore `Swatinem/rust-cache@v2`
  caches into the binaries that are attached to the release, and the job that drafts the
  release has `contents: write`. A moved tag or branch, or a poisoned cache, would put
  someone else's code into the published crate or the release archives. The archives carry
  SHA-256 sums but no provenance.
- **Recommendation.** Pin every action in `release.yml` and `publish.yml` to a full commit
  SHA, with the version in a comment, and let Dependabot update them. Do not use
  `rust-cache` for release builds. Consider `actions/attest-build-provenance` for the
  archives. `build-and-test.yml` runs only with read permissions, so pinning there is less
  urgent.

### M-3: Two release gates of the plan are still open

- **The M8.5 preset checklist** (P1–P14, for both the Claude and the Antigravity presets) is
  unchecked, and the M8 exit criteria require it. P1 (a missing program) is covered by
  automated tests in `acp/tests.rs` and `core/editor/agent_tests.rs`. The rest need real
  credentials. Neither `claude-agent-acp` nor `agy` is installed in the devcontainer, so this
  review could not run them.
- **The self-hosting checkpoint** (plan §11: two weeks of daily use without data loss or
  blocking defects) has no record in the plan. The review of the default skip list (Q13)
  waits on it.
- **Recommendation.** Record both, with dates and agent versions, in the plan or in the
  release's pull request before tagging. If the beta is meant to be the self-hosting period,
  say so in the plan.

### L-1: The file watch of language servers queues events without a bound

- **Where:** [src/lsp/watch.rs](../src/lsp/watch.rs), line 198.
- **What happens.** The watcher's handler sends every event path to an unbounded channel
  before the patterns are applied. The batching task filters them afterwards. Heavy file
  churn in a watched project (a dependency install, a build writing into a watched directory)
  can therefore queue events faster than they are drained. Only directories the walk keeps
  are watched (ignored ones are skipped, at most 4,096), which limits how often this happens.
- **Recommendation.** Match against the patterns in the handler, or use a bounded channel
  with `try_send` and a "dropped" flag. A dropped event can become one
  `workspace/didChangeWatchedFiles` with a coarse change, as the existing full-queue policy
  for batches already does.

### L-2: Private log files are opened by name after a check

- **Where:** [src/app/paths.rs](../src/app/paths.rs), `open_private_file` (line 236).
- **What happens.** It checks `symlink_metadata` and then opens the path with `create` and
  `append`, without `O_NOFOLLOW` or `O_NONBLOCK`. Between the check and the open, a link or
  FIFO put in its place would be followed or waited on. The identity check after the open
  catches the link before anything is written, but by then the open could already have
  created a file elsewhere. The directory is the user's own, mode 0700, so only the user
  could do this, which is why this is Low. `persist::store` already opens with `O_NOFOLLOW`
  and `O_NONBLOCK`.
- **Recommendation.** Open with `rustix::fs::open` and
  `CREATE | APPEND | NOFOLLOW | NONBLOCK | CLOEXEC`, as `keep_approved_copy` and
  `persist::store` do, and keep the checks that follow.

### L-3: The approved copy of a project configuration is rewritten in place

- **Where:** [src/app/dispatch.rs](../src/app/dispatch.rs), `keep_approved_copy` (lines
  42–78).
- **What happens.** The approved copy is truncated (`set_len(0)`) and then written, and a
  failure is only logged. A crash or a full disk leaves a short or empty copy. The trust
  decision itself is safe, because it compares hashes kept in the state file. But the next
  trust question would show the whole configuration as changed, which is the copy's purpose.
- **Recommendation.** Write the copy with `store::write_private` (temporary file, sync,
  rename), and show a message when it cannot be kept.

### L-4: The security review and the design lag the code

- [security_review_2026-12-25.md](../designs/security_review_2026-12-25.md) §6 lists F1–F3
  only. The M9 code review then found and fixed more problems at the same trust boundary:
  - change numbers that could run out and loop in a crafted undo file;
  - a validation that accepted redos and inverses not giving back their text;
  - a linked undo directory;
  - the history of a skip-listed file kept after `:file`;
  - oversized undo files that were kept.

  Their regression tests are not cited:
  - `core/undo.rs::a_tree_whose_numbers_ran_out_never_loops`;
  - `core/undo.rs::validation_rejects_a_redo_that_does_not_give_back_the_text`;
  - `core/undo.rs::validation_rejects_inverses_that_do_not_restore_the_parent`;
  - `persist/undo.rs::a_linked_undo_directory_is_never_used`;
  - `persist/undo.rs::an_undo_file_over_the_limit_is_removed`;
  - `core/editor/undofile.rs::a_skip_listed_files_history_stays_out_after_a_rename`;
  - `persist/state.rs::with_registers_off_the_kept_registers_are_removed`.

  Add them as F4 onwards, and to the rows of §1 and §3 they belong to.
- [initial_design_2026-12-13.md](../designs/initial_design_2026-12-13.md) lines 187–196:
  D27 (option defaults), D28 (guru-specific commands), D35 (effect dispatch), and D36 (search
  execution) are built as described but still say "Proposed".
- Until H-1 is fixed, the help and the README claim more about saving than the code does.

## 5. Areas checked without findings

| Area | What was checked |
|------|------------------|
| Terminal output | All drawing goes through `put` and `put_str` in `ui/render.rs` and `ui/picker.rs`. Each caller passes text made visible by `sanitize` or by the layout, and bidirectional and C1 controls get hex forms (tests in `core/text/display.rs` and `ui/render.rs`). |
| File reads | Only regular files are opened, checked before the open, so a FIFO cannot stall it. Files are limited by `max_file_size_mib`, and picker previews by `PREVIEW_BYTES`. |
| Safe writes | O_EXCL temporary files, `fsync` of the file and the directory, in-place writes through one handle opened with `O_NOFOLLOW` and checked against the file examined, and restoring from the backup on failure. The one gap is ownership ([H-1](#h-1-saving-gives-a-file-owned-by-someone-else-to-the-user-who-saves-it)). |
| Crash reports and logs | Private directories that refuse symbolic links; reports created with `create_new`, mode 0600, and their text made visible. |
| Project trust | Language servers, Git, the picker's `git ls-files`, a project's configuration, and `:Container up` (whose `devcontainer.json` can run commands on this machine) all wait for trust. |
| Language servers | Server requests: `applyEdit` is confined to the project, unknown requests (such as `window/showDocument`) are refused, and registered file watches stay under the root. Message size limits and timeouts are in place. |
| Agents | Permissions and confinement, as in the security review. The `[agents.<name>] environment` values never go on a command line. A local agent inherits the user's environment, as any program started from the user's shell does; that falls under the review's accepted risk that agents act with the user's credentials. |
| SSH and askpass | `StrictHostKeyChecking=yes`, 256-bit tokens per connection, a `peer_cred` uid check, and secrets cleared with `zeroize`. |
| Concurrency | The service threads (persistence, clipboard, picker) are kept by owners that stop them at exit. The picker's file walk is left to stop through its cancellation token, as its comment says. Services are stopped in order with timeouts. Clippy's `await_holding_lock` passes. A dead journal writer is reported to the user. |
| Configuration | Each table rejects unknown keys: with `deny_unknown_fields`, or in code for `[language_servers.*]` and `[agents.*]`. The `*Only` wrappers each read one table out of the whole file, so they need not. |
| Packaging | `exclude` keeps development files out of the crate (371 files), and `keywords` and `categories` are set. `publish.yml` runs on `ubuntu-latest`. |

## 6. Before tagging

1. Fix H-1 and add its tests; until then, document the limitation.
2. Decide on M-1, and pin the actions in the release and publish workflows (M-2).
3. Complete and record the preset checklist and the self-hosting checkpoint (M-3).
4. Update the security review and the design's decision table (L-4).
5. Run the commands of §2.1 again on the commit to be tagged, including the ignored
   `lsp_servers` and `remote` suites.
