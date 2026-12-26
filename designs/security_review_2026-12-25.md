# guru Security Review (1.0)

**Date:** 2026-12-25. **Scope:** plan M9.5. Every threat in design §21 and every resolution
in plan G19–G29 is checked against the code as of M9, and each is tied to the tests that
check it or to a documented mitigation. The review also covers what M9 adds: undo files and
the registers, marks, and lists kept in the state file. Release builds were also checked for
contract checks (D34).

**Method.** Each mitigation was traced to the code that implements it and to its tests. Every
parser of outside input got a fuzz target (see [Fuzzing](#fuzzing)), and the files guru reads
back from earlier sessions were fuzzed through the whole editor. Paths in the tables are test
functions, `file::test`.

**Result.** Every threat and resolution has a mitigation in the code. All but three have
tests, and those three are documented. Fuzzing, the M9 code review, and the beta release
review found issues in debug builds, undo/state validation, private file opening, config
copy updates, and save ownership; all are fixed and have regression tests
([Findings](#findings)).

---

## 1. Threats of design §21

| Threat | Mitigation as built | Evidence |
|--------|---------------------|----------|
| Terminal escape sequences in file contents, file names, Git/LSP output, agent text | All output goes through ratatui after `ui::sanitize`: C0 and DEL get caret forms; C1, bidirectional, and invisible format characters are shown in hex. The terminal title (G25) and messages on standard error get the same treatment. | `core/text/display.rs::every_c0_control_and_del_have_caret_forms`, `::every_c1_control_has_a_hex_form`, `::bidirectional_and_invisible_format_characters_are_hex`, `::made_visible_text_contains_no_control_characters`; `ui/render.rs::escape_sequences_in_file_content_are_shown_visibly`, `::the_agent_pane_shows_hostile_text_visibly`; `git/tests.rs::a_failing_git_reports_its_first_error_line_without_controls`; `tests/cli.rs::argument_errors_show_control_characters_visibly` |
| Code execution from opened files and projects | `modeline` is off and reserved, so no modeline is read. An untrusted project starts no language server, runs no Git, and its `.guru/config.toml` is ignored. | `core/options/mod.rs::defaults_match_the_design`; `core/editor/lsp_tests.rs::an_undecided_project_is_asked_about_before_a_server_starts`, `::trusting_a_directory_starts_nothing_in_a_sibling_whose_name_it_begins`; `core/editor/git/tests.rs::an_untrusted_repository_runs_no_git`; `git/tests.rs::discovery_runs_no_git_in_an_untrusted_repository` |
| Malicious change to a trusted project's configuration | Approval is a private copy kept under the file's content hash. A changed file is ignored until it is approved again, and the prompt shows how it changed. | `core/editor/lsp_tests.rs::a_project_configuration_applies_once_trusted_and_not_after_it_changes`, `::trust_shows_how_a_changed_project_configuration_changed`; `app/dispatch.rs::an_approved_project_configuration_is_kept_privately_by_its_hash`, `::an_approved_copy_is_not_written_through_a_symbolic_link`, `::a_linked_trust_directory_is_refused_and_existing_copies_are_replaced_whole` |
| Shell injection through file names | Processes start from argument vectors, with `--` before file names. `%` and `#` in shell commands are quoted, and remote shells get values as positional parameters. | `core/editor/shell.rs::file_names_are_quoted_for_the_shell`; `app/jobs.rs::hostile_file_names_reach_the_command_as_one_word`, `::any_file_name_reaches_the_command_unchanged`; `env/posix.rs::quoted_words_reach_the_shell_unchanged`; `picker/mod.rs::grep_passes_the_query_as_one_argument_after_e_and_the_path_after_dashes` |
| Man-in-the-middle on SSH | guru starts the master with `StrictHostKeyChecking=yes`, which cannot be configured away (`[remote]` has no such key). | `tests/remote.rs::an_unknown_host_key_is_refused_with_how_to_check_it` (ignored by default; runs in the `remote` CI job); `env/ssh.rs::host_key_failures_say_how_to_verify_the_host` |
| Agents modifying files or running commands without consent | Permission prompts list reject first. Writes outside a granted permission are confirmed. Writes to `.git/`, `.guru/`, and `.devcontainer/` always ask (G20), and so does every command. Every turn's writes can be rejected, which restores buffer and disk. | `core/editor/agent_tests.rs::a_permission_is_asked_with_reject_first`, `::a_write_to_git_asks_even_with_allow_writes_and_names_the_risk`, `::a_command_allowed_once_does_not_allow_the_next`, `::an_allowed_command_call_runs_its_own_command_and_no_other`, `::requests_outside_a_turn_are_refused`, `::reject_restores_the_file_and_saves_it`, `::reject_deletes_a_file_the_turn_created` |
| Prompt injection through files an agent reads | Covered by the permission flow above. guru never answers a permission on the agent's behalf, and reads outside the project ask every time. | `core/editor/agent_tests.rs::reads_outside_the_project_ask_every_time`; `acp/tests.rs::a_permission_without_an_answer_is_cancelled`. *Documented:* `:help agent-permissions`. A user who allows a step lets the agent take it. |
| Credential leakage | guru stores no provider credentials; agents keep their own. The `Debug` output of agent configuration, approved project files, and protocol messages leaves out environment values, conversation text, and file contents. Log files are private and opened with `O_NOFOLLOW` and `O_NONBLOCK`. SSH passwords are cleared after use (`zeroize`) and never recorded in a macro. | `core/agent/config.rs::debug_output_hides_environment_values`; `core/agent/protocol.rs::debug_output_leaves_out_conversation_text_and_file_contents`; `core/event.rs::debug_output_leaves_out_the_approved_configuration`; `app/logging.rs::log_files_are_private_and_rotate`; `app/paths.rs::private_files_refuse_dangling_links_and_fifos`; `core/remote.rs::secrets_stay_out_of_debug_output`; `core/editor/remote.rs::what_is_typed_at_a_password_prompt_is_not_recorded_in_a_macro`, `::a_password_being_typed_is_cleared_when_guru_exits` |
| Secrets persisted in undo files, history, or recovery data | The persistence skip list (D38, G26) covers temporary and shared-memory paths, also when reached through a link. Their recovery data goes to the runtime directory. They get no undo file, and nothing typed, yanked, or deleted in them is kept. State, undo, and recovery files have mode 0600 in 0700 directories that must belong to the user. | `core/editor/undofile.rs::skip_listed_files_have_no_undo_file`, `::a_skip_listed_files_history_stays_out_after_a_rename`; `persist/undo.rs::an_undo_file_round_trips_with_mode_0600`, `::a_linked_undo_directory_is_never_used`; `persist/state.rs::the_file_is_versioned_json_with_mode_0600`, `::with_registers_off_the_kept_registers_are_removed`; `core/editor/persisted.rs::registers_from_skip_listed_files_large_ones_and_with_registers_off_stay`; `core/editor/cmdhistory.rs::lines_typed_in_a_skip_listed_file_are_not_saved`; `persist/service.rs::skip_listed_files_keep_their_data_in_the_runtime_directory`; `persist/store.rs::files_and_directories_are_private`, `::recovery_data_must_belong_to_the_user`; `tests/file_changes.rs::a_file_reached_through_a_link_into_a_skip_listed_directory_is_classified` |
| Data loss from failed writes | Saves write a temporary file and rename it, then `fsync` the directory (G14), preserving owner, group, and mode (falling back to in-place writes when they cannot be matched). In-place writes keep a backup until they succeed and restore it on failure, and check the target was not swapped meanwhile. Injected failures at every step leave the original intact. | `testing/conformance.rs` run by `tests/env_conformance.rs` (`MemoryEnv::fail_write_at`); `env/local_write.rs::a_failed_in_place_write_restores_the_original`, `::an_in_place_target_swapped_meanwhile_is_not_opened`, `::files_whose_owner_or_group_differs_choose_in_place_writes`; `env/ssh.rs::sftp_replace_requires_matching_owner_group_and_mode`; `tests/pty.rs::saving_another_users_file_keeps_its_owner_and_group`; `tests/remote.rs::saving_another_users_ssh_file_keeps_its_owner_and_group` |
| Pathological regular expressions | Every pattern is built with a backtrack limit, so a pathological pattern fails with an error. `:s` and `:g` check for interrupts between lines. Incremental previews and live grep run off the UI thread and are cancelled by newer input. | `core/search/pattern.rs::pathological_patterns_fail_instead_of_hanging`; `core/quickfix/format.rs::a_pathological_line_never_hangs_and_is_kept_as_text`; `tests/fuzz.rs::fuzz_pattern_validator` |
| Vulnerable dependencies | `cargo audit` runs in the pre-commit hook and in CI. Tree-sitter grammars compile C that `cargo audit` does not see, so grammar updates get their own review (AGENTS §16). | *Documented:* AGENTS §4.2, §15, §16 |
| Vulnerability disclosure | Reports are made privately. | *Documented:* `SECURITY.md` |

## 2. Resolutions G19–G29

| Gap | Resolution as built | Evidence |
|-----|---------------------|----------|
| G19: unbounded search caches | The search caches share a total limit (`search.cache_limit`), dropping the least recently used first. Substitute matches may extend at most `search.lookahead` past their range. | `core/search/cache.rs::the_least_recently_used_copies_are_dropped_over_the_limit`; `core/search/substitute.rs::matches_must_start_in_the_range_and_may_end_within_the_lookahead`; `core/editor/substitute.rs::matches_may_end_within_the_lookahead_past_the_range` |
| G20: unconfined paths from agents and servers | Each path is resolved, following links, and compared with the project root. Agents need confirmation for anything outside the root and for protected directories. A workspace edit that touches either is rejected whole. | `acp/place.rs::links_that_leave_the_project_are_outside`, `::links_to_files_that_do_not_exist_are_outside`, `::protected_directories_are_found_also_through_links_and_case`; `acp/tests.rs::reads_through_a_link_out_of_the_project_are_outside`, `::reads_in_git_are_protected`; `lsp/confine.rs::edits_outside_the_project_or_in_protected_directories_are_rejected` |
| G21: project configuration weakening protections | Restricted keys and options in a project file are reported and ignored. The trust prompt lists every command and mapping the file configures. | `config/project.rs::restricted_keys_are_reported_and_ignored`, `::the_prompt_lists_every_command_the_file_configures`, `::the_prompt_lists_every_mapping_whatever_its_keys` |
| G22: links in container bind mounts | Each path component is opened relative to the mount root with `O_NOFOLLOW`; paths that contain links go through the container. | `env/hostpath.rs::links_inside_the_mount_are_never_followed_on_the_host`; `tests/remote.rs::links_in_a_bind_mount_never_reach_host_files_outside_it` (ignored by default; `remote` CI job) |
| G23: askpass socket | Each SSH connection gets its own token. Prompts are accepted only during that connection's handshake and name the host. The peer's user ID is checked (`peer_cred`), secrets are cleared with `zeroize`, and the socket directory is private with its owner checked. | `app/askpass.rs::a_wrong_token_is_refused_without_asking`, `::prompts_after_the_connection_attempt_are_refused`, `::tokens_are_long_and_differ`; `tests/remote.rs::a_key_passphrase_is_asked_through_the_askpass_helper` (ignored by default). *Documented:* the peer check has no unit test, because a socket of another user needs a second account. |
| G24: option injection through names | User, host, and container names that start with `-` or contain whitespace or control characters are rejected when locations are parsed. | `core/location.rs::names_that_programs_would_read_as_options_are_rejected`, `::names_with_whitespace_control_characters_or_bad_ports_are_rejected`, `::rejected_names_are_shown_with_escapes` |
| G25: the terminal title | Title text is sanitized (no C0, DEL, C1, or bidirectional controls) and cut between grapheme clusters to its room. | `ui/chrome.rs::control_characters_never_reach_the_title_sequence`, `::bidirectional_controls_never_reach_the_title_sequence`; `core/editor/display.rs::a_hostile_file_name_cannot_put_control_characters_or_any_length_in_the_title` |
| G26: gaps in the skip list | Registers and history filled in skip-listed buffers are never kept, and their text is not copied to the clipboard implicitly. Backups of skip-listed files go to the runtime directory. Matching normalizes `$TMPDIR` and also checks the canonical path. M9 adds undo files, the restored registers, and the marks and lists of skip-listed files to what is never kept. | `core/editor/tests.rs::registers_filled_in_a_skip_listed_file_are_sensitive`, `::text_from_a_skip_listed_file_is_not_copied_to_the_clipboard_implicitly`, `::lines_typed_in_a_skip_listed_file_stay_unsaved_when_used_again_elsewhere`; `core/editor/undofile.rs::skip_listed_files_have_no_undo_file`; `core/editor/persisted.rs::registers_from_skip_listed_files_large_ones_and_with_registers_off_stay` |
| G27: characters the encoding cannot represent | The write fails with E513 and the line before the target is touched. | `files/encode.rs::unencodable_characters_are_found_with_their_line`; `core/editor/files.rs::write_failures_are_reported_with_vims_messages` |
| G28: output size limits | Each source has its own byte limit: JSON-RPC messages from language servers and agents, filter, `:grep`, and `:make` output, Git output, and agent terminals. Index blobs are sized with `git cat-file -s` before they are read. M9 adds limits on undo files (256 MiB) and on kept registers (50 lines, 10 KiB, blocks 10240 columns wide). | `lsp/service/tests.rs::a_message_over_the_limit_ends_the_connection_with_a_message`; `acp/tests.rs::a_line_over_the_limit_stops_the_agent`, `::a_terminal_keeps_only_the_end_of_long_output`; `app/jobs.rs::output_over_the_limit_fails_and_ends_the_command`, `::a_background_job_past_its_limit_is_stopped_and_says_so`; `core/editor/shell.rs::output_over_the_limit_changes_nothing`; `git/tests.rs::output_past_the_limit_is_refused`, `::the_index_version_of_a_file_is_read_within_the_limit`; `persist/undo.rs::a_history_over_the_limit_is_not_written` |
| G29: LSP resource operations | They are not advertised. Any that arrive are rejected with `applied: false` and a message. | `lsp/confine.rs::resource_operations_are_rejected` |

## 3. What M9 adds

| Surface | Threat | Mitigation | Evidence |
|---------|--------|------------|----------|
| Undo files (`$XDG_STATE_HOME/guru/undo/`) | A damaged or crafted file breaks undo or the editor. A file written for other contents is applied to this one. File contents are disclosed. | A magic number and format version come first; a newer version is left alone. The file is used only if the contents read hash (BLAKE3) to what was written, and the location inside matches. The tree is checked against the text before use: links, reachability, and every transaction of every state replayed. Undo files are 0600 in a 0700 directory, never written for skip-listed files, and limited to 256 MiB. | `persist/undo.rs::a_hash_mismatch_discards_the_undo_file`, `::a_tree_that_does_not_fit_the_text_is_discarded`, `::version_and_magic_mismatches_are_reported`, `::another_files_undo_file_is_ignored`, `::a_linked_undo_directory_is_never_used`, `::an_undo_file_over_the_limit_is_removed`; `core/undo.rs::validation_rejects_broken_links_and_cycles`, `::validation_rejects_other_text`, `::a_tree_whose_numbers_ran_out_never_loops`, `::validation_rejects_a_redo_that_does_not_give_back_the_text`, `::validation_rejects_inverses_that_do_not_restore_the_parent`; `core/editor/undofile.rs::a_tampered_undo_file_never_breaks_undo`, `::a_skip_listed_files_history_stays_out_after_a_rename`; `tests/fuzz.rs::fuzz_undo_files` |
| Registers, marks, jump and change lists in `state.json` | Crafted positions or sizes break the editor. Secrets are kept. | Positions may be any number: marks are fitted to the text when their file is read, a line past the end is reported (E19) when used, and every number shown saturates. Register sizes are bounded and `+` and `*` are never kept. Text from skip-listed buffers is never kept, and `[persist] registers = false` keeps no register. | `core/editor/persisted.rs::a_hostile_state_file_never_breaks_the_editor`; `core/state.rs::sizes_are_bounded_and_invalid_entries_dropped`; `persist/state.rs::two_instances_merge_their_marks_registers_and_files`, `::with_registers_off_the_kept_registers_are_removed`; `tests/fuzz.rs::fuzz_state_file` |

## 4. Fuzzing

The fuzz targets are property tests over arbitrary bytes, over text made mostly of each
parser's special characters, and over valid inputs damaged at random (bytes replaced,
inserted, or removed, structural tokens and extreme numbers inserted, the input cut short).
They need no extra dependency or nightly toolchain, so they run in the default suite with 256
cases each. The scheduled `fuzz` CI job runs them with 50,000 cases each:

| Target | Input | Test |
|--------|-------|------|
| Ex parser | Command lines | `tests/fuzz.rs::fuzz_ex_parser`; `core/ex/mod.rs::the_parser_never_panics`; `core/editor/excmd.rs::running_any_command_line_never_panics` |
| Pattern validator | Search patterns; a pattern that compiles passed validation | `tests/fuzz.rs::fuzz_pattern_validator`; `core/search/validate.rs::validation_and_compilation_never_panic` |
| Key notation | Mappings and configuration; what parses formats back to the same keys | `tests/fuzz.rs::fuzz_key_notation` |
| File decoders | File contents in every mode, in two chunks that must decode like one | `tests/fuzz.rs::fuzz_file_decoders` |
| Porcelain parser | `git status`, `git blame`, conflict markers | `tests/fuzz.rs::fuzz_porcelain_parser`; `core/git/tests.rs::the_status_parser_never_panics` |
| Error formats | `:grep` and `:make` output with every built-in format, and formats from the configuration | `tests/fuzz.rs::fuzz_error_formats` |
| Undo files | Decoding; a tree that passes validation reaches every state | `tests/fuzz.rs::fuzz_undo_files`; `core/editor/undofile.rs::a_tampered_undo_file_never_breaks_undo` |
| Recovery data | Journals and snapshots | `tests/fuzz.rs::fuzz_recovery_journal` |
| State file | Reading and merging; the result is within its limits | `tests/fuzz.rs::fuzz_state_file`; `core/editor/persisted.rs::a_hostile_state_file_never_breaks_the_editor` |
| JSON-RPC | Messages from language servers and agents | `tests/fuzz.rs::fuzz_jsonrpc_messages` |
| Configuration | The configuration file and a trusted project's | `tests/fuzz.rs::fuzz_configuration` |

The plan's optional job named `cargo-fuzz`, which would need the `libfuzzer-sys` dependency
and a nightly toolchain. Neither is approved, so the job uses the property tests instead. A
coverage-guided target can be added in a separate `fuzz/` crate once the dependency is
approved (AGENTS §5.2).

## 5. Release builds and contracts (D34)

`Cargo.toml` declares `contracts` with `override_debug`, so every contract is a
`debug_assert!`, absent from release builds however they are built.
`tests/release_contracts.rs::the_release_binary_holds_no_contract_checks` checks the release
binary itself: it contains none of the messages the `contracts` crate gives a failed check
(`Pre-condition of ... violated`), which a debug binary does contain. The other cases in that
file check that boundaries with preconditions (design §5.3) turn violations into errors or
safe values and log them. They cover text conversions, transactions, journal records, option
reads, key lookups, environment calls, LSP positions, search texts, and diff queries. CI runs
them in release mode (`cargo test --release --locked --test release_contracts`).

## 6. Findings

| # | Finding | Severity | Fix | Regression test |
|---|---------|----------|-----|-----------------|
| F1 | An undo file whose saved cursor line was near `u64::MAX` made undo add past `usize::MAX`: a panic in debug builds (overflow check) and a wrapped comparison in release builds. | Low: needs a crafted 0600 file in the user's own state directory. | `Editor::undo_cursor` saturates. | `core/editor/undofile.rs::a_tampered_undo_file_never_breaks_undo` (with its saved case in `proptest-regressions/`) |
| F2 | A mark or jump from the state file at a line near `u64::MAX`, moved by a later edit, made `:marks`, `:jumps`, and `:changes` add past `usize::MAX`: a panic in debug builds. | Low: as F1. | The line numbers shown saturate. | `core/editor/persisted.rs::a_hostile_state_file_never_breaks_the_editor` (with its saved case) |
| F3 | A kept block register could claim any width. Putting it failed with E1240, so no memory was used, but the register could never be put. | Low | `SavedRegister::is_valid` refuses blocks wider than 10240 columns. | `core/state.rs::sizes_are_bounded_and_invalid_entries_dropped` |
| F4 | Undo change numbers near `u64::MAX` in a crafted undo file could wrap and loop when allocating new change numbers. | Low | Checked/bounded allocation avoids wrapping and looping. | `core/undo.rs::a_tree_whose_numbers_ran_out_never_loops` |
| F5 | Undo tree validation accepted redo and inverse transactions that did not reproduce the expected child or parent text. | Low | Validation replays and checks both redo and inverse results against the expected text. | `core/undo.rs::validation_rejects_a_redo_that_does_not_give_back_the_text`, `::validation_rejects_inverses_that_do_not_restore_the_parent` |
| F6 | A symbolic link at the undo directory was not refused. | Low | Undo directory creation and reads verify it is a private directory owned by the user, not a link. | `persist/undo.rs::a_linked_undo_directory_is_never_used` |
| F7 | Oversized undo files on disk were left in place, and renaming a skip-listed buffer with `:file` kept its sensitive undo history. | Low | Undo files over the size limit are removed, and skip-listed history stays excluded after rename. | `persist/undo.rs::an_undo_file_over_the_limit_is_removed`; `core/editor/undofile.rs::a_skip_listed_files_history_stays_out_after_a_rename` |
| F8 | Turning `[persist] registers = false` left previously saved registers in `state.json`. | Low | Saving with registers disabled removes kept registers from the state file. | `persist/state.rs::with_registers_off_the_kept_registers_are_removed` |
| F9 | Saving a file owned by another user (or with an unowned group) replaced it with a temporary file owned by the saving user (`H-1` of the beta release review). | High | Local and SFTP writes probe/verify owner, group, and mode before consuming the stream and fall back to backed-up in-place writes when they cannot be matched. | `env/local_write.rs::files_whose_owner_or_group_differs_choose_in_place_writes`; `env/ssh.rs::sftp_replace_requires_matching_owner_group_and_mode`; `tests/pty.rs::saving_another_users_file_keeps_its_owner_and_group`; `tests/remote.rs::saving_another_users_ssh_file_keeps_its_owner_and_group` |
| F10 | Private log files were opened by path after a `symlink_metadata` check instead of with `O_NOFOLLOW` and `O_NONBLOCK` (`L-2` of the beta release review). | Low | `open_private_file` opens directly with `O_NOFOLLOW`, `O_NONBLOCK`, and `O_CLOEXEC`, then verifies file type, owner, and identity on the open handle. | `app/paths.rs::private_files_refuse_dangling_links_and_fifos` |
| F11 | Approved project configuration copies were truncated and rewritten in place, and save failures were only logged (`L-3` of the beta release review). | Low | `keep_approved_copy` uses `persist::store::create_dir` and `persist::store::write_private`, and failures are surfaced through `ServiceMessage::StateSaveFailed`. | `app/dispatch.rs::a_linked_trust_directory_is_refused_and_existing_copies_are_replaced_whole` |

## 7. Accepted risks

- The development container runs privileged, so code run inside it has about the user's
  access to the host (AGENTS §4.1). This affects development only, not guru's users.
- Agents keep their own credentials and send the user's code to their providers; guru cannot
  limit what an agent does with what it is allowed to read (`:help agent`).
- A user who trusts a project runs its language servers and Git, and a user who allows an
  agent's step lets it take that step. guru asks first but cannot judge the answer.
- Undo files and the state file hold file contents and positions, like the files themselves.
  Files on the skip list are excluded, `undofile` can be turned off (`:set noundofile`, or
  `:setlocal noundofile` for one buffer), and `[persist] registers = false` keeps no
  registers.
