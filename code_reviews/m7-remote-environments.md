# Code Review: Milestone M7 — Remote Environments

- **Commit Reviewed:** `9680fed5979c980b9adc286242ec8b2f7de273a57271d32133064a0f2467ff4f` (`M7 'Remote environments' implementation`) on branch `m7-remote-environments` (68 files changed: +10,312 / −249 lines)
- **Reference Specifications:**
  - [implementation_plan_2026-12-16.md](file:///workspaces/guru/plans/implementation_plan_2026-12-16.md) (§12 Phases M7.0–M7.6, Spike S6, §3.3 B7, §3.4 & §17 `Q1`/`Q3`/`D12`/`D13`/`D39`/`A8`/`G22`/`G23`/`G24`/`G28`)
  - [initial_design_2026-12-13.md](file:///workspaces/guru/designs/initial_design_2026-12-13.md) (§7.6, §8.3, §8.5, §10.1–§10.5, §17–§21, §24.2)
  - [AGENTS.md](file:///workspaces/guru/AGENTS.md) and [rust-instructions.md](file:///workspaces/guru/rust-instructions.md)

---

## 1. Executive Summary

Milestone M7 implements `guru`'s remote editing subsystem across SSH hosts and containers (Podman and Docker, including Dev Containers):
- **Remote locations & naming (`M7.1`, `Q3`, `G24`):** `ssh://[user@]host[:port][/path]`, `ssh://host/~/path`, and `container://name[/path]` parsing, validation against leading `-` / whitespace / control characters, round-trip formatting in [location.rs](file:///workspaces/guru/src/core/location.rs), `Location`-aware working directories (`:cd` / `:tcd` / `:lcd`), status-line environment/state badges, and `~/.ssh/config` host-alias completion.
- **SSH environment & askpass authentication (`M7.2`, `M7.3`, `D12`, `Q1`, `G23`):** [ssh.rs](file:///workspaces/guru/src/env/ssh.rs) launches and reuses a system `ssh` multiplexing master (`StrictHostKeyChecking=yes`, `ControlPersist=60`), attaches via `openssh` (`native-mux`) and `openssh-sftp-client`, executes processes through the positional-parameter POSIX wrapper ([posix.rs](file:///workspaces/guru/src/env/posix.rs)), hands over the terminal via `ssh -t` for `:!` and `:shell`, and relays interactive passwords/passphrases/confirmations/notices through `guru`'s self-exec askpass helper and Unix-socket server ([askpass.rs](file:///workspaces/guru/src/app/askpass.rs)) with peer-UID checks, per-attempt 256-bit tokens, and `zeroize` buffers.
- **Container & devcontainer environment (`M7.4`, `D13`, `D39`, `G22`):** [container.rs](file:///workspaces/guru/src/env/container.rs) inspects running containers via `podman`/`docker`, accelerates bind-mounted file access on the host using component-by-component `openat` + `O_NOFOLLOW` ([hostpath.rs](file:///workspaces/guru/src/env/hostpath.rs)), falls back to POSIX utilities inside the container with BLAKE3 content-hash change detection for timeless files ([write.rs](file:///workspaces/guru/src/files/write.rs)), and provides `:Container attach` and `:Container up` ([app/remote.rs](file:///workspaces/guru/src/app/remote.rs), [core/editor/remote.rs](file:///workspaces/guru/src/core/editor/remote.rs)).
- **Feature parity & integration tests (`M7.5`, `M7.6`, `A8`):** Remote file tree, picker, `:grep`/`:make` jobs, Git polling, LSP (`command -v` server discovery), local crash-recovery storage with serialized `EnvId`, `[remote]` and `[container]` configuration, `:help remote` ([remote.md](file:///workspaces/guru/runtime/doc/remote.md)), the `MemoryEnv` latency/timeless feature matrix ([remote_matrix.rs](file:///workspaces/guru/tests/remote_matrix.rs)), PTY askpass tests ([pty.rs](file:///workspaces/guru/tests/pty.rs#L753-L790)), and real `sshd`, Podman (`alpine` + shell-less `pause`), and Dev Containers CLI integration tests ([remote.rs](file:///workspaces/guru/tests/remote.rs)) wired into CI ([build-and-test.yml](file:///workspaces/guru/.github/workflows/build-and-test.yml#L171-L203)).

The architecture is remarkably clean: `core::location` and `core::remote` remain 100% pure ([layering.rs](file:///workspaces/guru/tests/layering.rs) passes); `NameError` converts into `guru::Error` ([error_types.rs](file:///workspaces/guru/tests/error_types.rs) passes); `posix.rs` and `container.rs` pass all dynamic paths and variables strictly as positional parameters; `hostpath.rs` never follows symlinks on the host; and the entire codebase passes **1,403 unit tests**, **164 doctests**, **all default integration suites**, **all 3 real language-server tests**, and **all 8 real `sshd`/Podman/`devcontainer` integration tests** with **zero warnings**, **zero `unsafe` blocks**, and **zero `.unwrap()` / `.expect()` calls in production code**.

Line-by-line review of all 68 changed and added files uncovered **1 Critical**, **5 High**, **5 Medium**, and **4 Low** issues to address before M7 is considered production-hardened:

1. **Plaintext SSH Password Echo into Picker / Modal Overlays (`C-1`, Security `G23`):**
   - `Editor::next_askpass` checks only `self.mode == Mode::Normal`, `self.prompt.is_none()`, and `self.input.is_none()`, overlooking `self.picker`, `self.output`, and `self.confirm` (all of which run while `self.mode == Mode::Normal`). Opening `:Pick files` (`\f`) or `:Pick grep` (`\/`) on an unconnected or idle-disconnected SSH tab spawns `rg`, which triggers `SshEnv::connect()` and opens the hidden password prompt on the command line — **while `process_key` routes every typed keystroke to `if self.picker.is_some()` first, echoing the user's secret password in plaintext inside the picker search bar** (and streaming it to `rg` in `:Pick grep`) while preventing `<CR>` from answering the prompt.
2. **`ContainerEnv` `hostpath` Assumes Local-Kernel Directory Bind Mounts (`H-1`, Security / Data Integrity / `NFR-8`):**
   - `ContainerEnv` unconditionally opens `inspect`'s `Mounts[].Source` on `guru`'s local filesystem. With remote Docker contexts or Podman connections (`DOCKER_HOST`, `CONTAINER_HOST`, `podman --remote`) or macOS Linux-VM engines (Podman Machine, Docker Desktop, Colima), `Source` belongs to the remote daemon/VM: matching local paths are **silently read and overwritten on the wrong machine**, while VM-only paths hard-fail with `NotFound` instead of falling back to `exec`. In addition, **every single-file bind mount** (`/etc/hosts`, `-v ./file:/app/file`) hard-fails with `IsADirectory` (`components` is empty), rootless Podman without `--userns=keep-id` creates host-owned (`root` in container) files and drops `st_gid`, and distroless containers fail `create_dir`/`rename`/`remove`/`canonicalize` even inside bind mounts.
3. **Bare `:Trust` Targets the Local Project Instead of Active Remote/Container Projects & `:Pick files` Hardcodes `trusted: false` (`H-2`):**
   - Whenever `guru` starts in a local folder with `.guru/config.toml` (the standard `:Container up` workflow), running bare `:Trust` or `:Trust revoke` inside the container or SSH tab hits `if let Some(project) = &self.trust.project` first in `trust_target` and acts on **`EnvId::Local`** instead of the remote/container project — leaving remote Git and LSP permanently untrusted. Meanwhile, `open_picker` still hardcodes `trusted: false` (*"guru has no trusted projects yet"*), so `:Pick files` never uses `git ls-files` as documented in [remote.md](file:///workspaces/guru/runtime/doc/remote.md#L45).
4. **Deferred Remote CLI Names (`ssh://host/~/...`, `ssh://host`, `container://name`) Break `+{command}`, `-d`, and `-o`/`-O`/`-p` (`H-3`):**
   - `file_locations` defers `~/` and default-path remote CLI arguments into `edit`/`badd` commands run *after* `editor.open`, `editor.arrange`, and `editor.diff_windows_of_tab`: `guru +42 ssh://host/~/main.rs` runs `+42` on `[No Name]` before connecting, and `guru -d a.txt ssh://host/~/b.txt` (or `-O`/`-o`/`-p`) diffs/displays `[No Name]` in the second window while `b.txt` is only `:badd`ed in the background.
5. **World-Readable Remote In-Place Backups, Leaked Remote Processes on `Drop`, & `ContainerEnv::read_stream` 16 MiB Pipe Deadlock (`H-4`, `H-5`):**
   - `SshEnv::copy_file` and `ContainerEnv`'s `COPY` create in-place `.bak` backups beside the target file without `0600` / `umask 077` (exposing mode-`0600` files under default umask), dropping `SshChild`/`ContainerChild` on task cancellation leaves remote processes running, and `ContainerChild::kill` omits `-u <user>` and PID-reuse guards (`H-4`).
   - `ContainerEnv::read_stream` reads non-mounted container files via `engine()`, which caps `stdout` at `OUTPUT_LIMIT` (`16 MiB`) *without* dropping `ChildStdout` before `child.wait().await` — **deadlocking for 60 s (`"the engine took too long"`) on any non-mounted container file larger than 16 MiB**, while `SshEnv::read_stream` and `write_in_place` discard connection-loss flags (`sftp_error(...).0`) instead of marking the environment `Disconnected` (`H-5`).

---

## 2. Verification & Plan Compliance Matrix

### 2.1 Mandatory Verification Commands ([AGENTS.md](file:///workspaces/guru/AGENTS.md) §15)

| Check | Command | Result |
|-------|---------|--------|
| Formatting | `cargo fmt -- --check` | **PASS** |
| Clippy (`unwrap_used` & `expect_used` denied) | `cargo clippy --locked --all-targets --all-features -- -D warnings -D clippy::unwrap_used -D clippy::expect_used` | **PASS** (0 warnings) |
| Rustdoc build (`-D warnings`) | `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features` | **PASS** (0 warnings) |
| Documentation tests | `cargo test --locked --doc --all-features` | **PASS** (164 doctests) |
| Library, binary, `remote_matrix`, Vim 9.1 differential (`editing` & `diff_vim`), PTY, layering, error-type, CLI, file-change, & bench smoke tests | `cargo test --locked --all-targets --all-features` (and `--release --bench baseline`) | **PASS** for all M7 & crate suites (1,403 lib unit tests, 6 `remote_matrix`, 25 `pty` including `an_ssh_password_is_asked_on_the_command_line_and_reaches_ssh`, 3 `editing`, 1 `diff_vim`, 20 `file_changes`, 7 `layering`, 2 `error_types`, 4 `cli`, 1 default `lsp_servers`, `baseline` bench); **1 pre-existing sandbox failure** in [env_conformance.rs](file:///workspaces/guru/tests/env_conformance.rs#L153) (see note below) |
| Real remote environment integration tests (`A8`, M7.6: `sshd`, Podman `alpine` & `pause`, `devcontainer up`) | `cargo test --locked --all-features --test remote -- --ignored` | **PASS** (8 passed in 22.05 s) |
| Real language-server integration tests (`A8`) | `cargo test --locked --all-features --test lsp_servers -- --ignored` | **PASS** (3 passed: `rust_analyzer`, `clangd`, `gopls` in 15.29 s) |
| Release-mode contract fallback suite | `cargo test --release --locked --test release_contracts` | **PASS** (9 tests) |
| Single `crossterm` version check | `cargo tree --locked --duplicates -e normal` | **PASS** (single `crossterm v0.29.0`; `openssh v0.11.6`, `openssh-mux-client v0.17.9`, `openssh-sftp-client v0.15.12`, `zeroize v1.9.2`) |
| Vulnerability audit | `cargo audit` / `cargo audit --no-fetch --stale` | **PASS against local DB** (0 vulnerabilities across 379 crate dependencies / 1,691 advisories; live fetch blocked by read-only sandbox — see note below) |
| `unsafe` & `#[allow]` audit | Repository-wide scan of `src/`, `tests/`, `benches/` | **PASS** (0 `unsafe` blocks; 0 new `#[allow]` attributes in M7) |

> **Environment / Sandbox Notes ([AGENTS.md](file:///workspaces/guru/AGENTS.md) §15):**
> 1. `tests/env_conformance.rs::local_read_only_follows_the_users_write_access` ([env_conformance.rs](file:///workspaces/guru/tests/env_conformance.rs#L153)) failed (`left: true, right: false`) in the review sandbox because `/etc/hosts` is bind-mounted read-only (`EROFS`) while running as `uid 0`. All 7 other `env_conformance` tests pass, and `env_conformance.rs` was not modified in M7.
> 2. Plain `cargo audit` cannot acquire `/root/.cargo/advisory-db.lock` on the read-only `/root/.cargo` mount; running `cargo audit --no-fetch --stale` against a temporary `/tmp` copy of `/root/.cargo/advisory-db` (1,691 advisories) scanned all 379 dependencies in `Cargo.lock` and reported **0 vulnerabilities**.

### 2.2 Milestone M7 Phase Coverage ([implementation_plan_2026-12-16.md](file:///workspaces/guru/plans/implementation_plan_2026-12-16.md) §12)

| Phase | Scope | Status & Review Assessment |
|-------|-------|----------------------------|
| **M7.0 & S6** | `openssh` + `openssh-sftp-client` + `zeroize` (B7), `Q1`, `Q3`, `G22`–`G24` | Cleanly settled: self-launched `ssh -M -f -N` master + `Session::resume_mux` enables interactive `SSH_ASKPASS_REQUIRE=force` while keeping `StrictHostKeyChecking=yes`. |
| **M7.1** | `ssh://` & `container://` parsing/display, `G24` option-injection rejection, `Location` working directory, status-line `env` badge, `~/.ssh/config` completion | Excellent `NameError` escaping and proptest round-trips in [location.rs](file:///workspaces/guru/src/core/location.rs); CLI `~/` and default-path remote names misorder `+{command}`, `-d`, and `-o`/`-O`/`-p` (**H-3**), and `ssh_config_hosts` splits quoted strings / comments (**L-1**). |
| **M7.2** | `SshEnv`, SFTP atomic/in-place saves, `env::posix` wrapper, disconnect/backoff, `:Remote`, idle disconnect, remote polling | Clean SFTP atomic write and backoff; in-place `.bak` copies lack `0600` mode and `SshChild::drop` leaks remote processes (**H-4**), mid-stream SFTP errors miss `self.lost()` (**H-5**), `WRAPPER` matches shell builtins (**M-3**), and `idle_disconnect` ignores shown tabs when unpolled (**M-5**). |
| **M7.3** | `:!` / `:shell` via `ssh -t`, `AskpassServer` & helper mode (`G23`), private socket directory fallback, `zeroize` | Strong peer-UID, 256-bit per-attempt token, and socket-path fallback design in [askpass.rs](file:///workspaces/guru/src/app/askpass.rs); **critical UI routing bug** lets `picker`/`output`/`confirm` intercept and echo typed passwords (**C-1**), and `EnvHandle::terminal_command` lacks a release-contract fallback (**M-4**). |
| **M7.4** | `ContainerEnv` (`podman`/`docker`), `env::hostpath` (`O_NOFOLLOW`, `G22`), POSIX fallback + BLAKE3 timeless diffing, `:Container attach`, `:Container up`, `[container]` | Component-wise `O_NOFOLLOW` traversal in [hostpath.rs](file:///workspaces/guru/src/env/hostpath.rs) soundly defeats symlink escapes (**G22**); however, `hostpath` breaks on remote contexts, macOS VMs, single-file bind mounts, rootless UIDs, and distroless `create_dir`/`rename`/`remove`/`canonicalize` (**H-1**), non-mounted reads >16 MiB deadlock (**H-5**), `:Container up` buffers unbounded lines before `clip()` (**M-1**), and `:Container up` runs without a trust warning (**M-2**). |
| **M7.5** | Remote LSP, Git, `:grep`/`:make`, picker, lazy file tree, local crash recovery for remote files, skip-list parity | Recovery header `EnvId` round-tripping and remote polling work cleanly, **but** bare `:Trust` targets local `.guru/config.toml` over remote/container tabs and `:Pick files` hardcodes `trusted: false` (**H-2**). |
| **M7.6** | `tests/remote_matrix.rs`, `tests/remote.rs` (`sshd`, Podman `alpine` & `pause`, `devcontainer up`), `remote` CI job | All 6 `remote_matrix` scenarios and all 8 real `remote` integration tests pass and run in `.github/workflows/build-and-test.yml`. |

---

## 3. Critical & High-Severity Findings

### C-1 [Critical — Security (`G23` / `Q1`) & Broken Authentication]: `next_askpass` opens password prompts while the picker or modal views are active, causing `process_key` to echo typed SSH passwords in plaintext on screen

- **Locations:**
  - [src/core/editor/remote.rs](file:///workspaces/guru/src/core/editor/remote.rs#L583-L611) (`Editor::next_askpass`)
  - [src/core/editor/remote.rs](file:///workspaces/guru/src/core/editor/remote.rs#L616-L636) (`Editor::askpass_input_active`, `Editor::askpass_key`)
  - [src/core/editor/mod.rs](file:///workspaces/guru/src/core/editor/mod.rs#L1276-L1281) (`Editor::handle_key`) and [src/core/editor/mod.rs](file:///workspaces/guru/src/core/editor/mod.rs#L1391-L1434) (`Editor::process_key`)
- **Problem:**
  `Editor::next_askpass` checks whether the editor is ready to display an authentication prompt on the command line:
  ```rust
  pub(super) fn next_askpass(&mut self) {
      if self.remote.askpass.is_some()
          || self.mode != crate::core::edit::Mode::Normal
          || self.prompt.is_some()
          || self.input.is_some()
      {
          return;
      }
  ```
  When the fuzzy picker (`self.picker.is_some()`), the scrollable output view (`self.output.is_some()`), or `:s///c` confirmation (`self.confirm.is_some()`) is open, `self.mode` remains **`Mode::Normal`** while `self.prompt` and `self.input` are `None`:
  1. **Plaintext password echo into the picker (and live grep):**
     Suppose the user is in a remote tab (`:tcd ssh://build-01/srv/app`) whose connection has not been established yet or closed after `idle_disconnect_minutes`, and presses `\f` (`:Pick files`) or `\/` (`:Pick grep`). The picker opens (`self.picker = Some(...)`, `self.mode = Mode::Normal`) and spawns `rg` in `ssh://build-01`, triggering `SshEnv::connect()` and `RemoteEvent::Askpass`.
     - `next_askpass()` activates `self.input = Some(InputPrompt { purpose: InputPurpose::Askpass { hidden: true } })`, setting `self.mode = Mode::CommandLine` and showing `ssh://build-01: alice@build-01's password: ` on the command line.
     - When the user types their password (`s3cret<CR>`), `handle_key` enters `askpass_key`, which calls `self.process_key(key)` ([src/core/editor/mod.rs](file:///workspaces/guru/src/core/editor/mod.rs#L1401-L1427)):
       ```rust
       if self.picker.is_some() {
           self.picker_key(key);
           ...
           return;
       }
       ```
     - Because `self.picker.is_some()` (and likewise `self.confirm`, `self.popup`, and `self.output`) runs **before** `match self.mode { Mode::CommandLine => self.command_line_key(key) }`, **every character of the user's secret password is inserted and rendered in plaintext inside the visible picker query bar** (and in `:Pick grep`, dispatched as live grep search queries!), while `<CR>` selects a picker entry instead of answering `Askpass`!
  2. **`<C-r>+` clipboard paste race in `handle_key`:**
     If a user pastes a passphrase from the system clipboard via `<C-r>+` at an askpass prompt, `needs_clipboard` sets `self.clipboard_wait = Some(...)` (`self.holds_input() == true`). Because `handle_key` checks `if self.askpass_input_active()` *before* `if self.holds_input()`, pressing `<CR>` before the async clipboard read returns immediately submits an empty password instead of holding `<CR>` until `ClipboardRead` arrives.
- **Recommended Fix:**
  - At the very top of `process_key` (before `self.prompt`, `self.confirm`, `self.picker`, `self.popup`, and `self.output`), route `if self.askpass_input_active() { self.command_line_key(key); return; }` directly to command-line input so **no overlay can ever intercept or display keys while an askpass prompt is active** (allowing a connection triggered by `:Pick files` / `:Pick grep` to authenticate safely while keeping the picker open).
  - Also guard `next_askpass` with `self.confirm.is_none() && self.output.is_none()` so background reconnect prompts wait until `:s///c` or `:messages` closes.
  - In `handle_key`, check `if self.askpass_input_active() && self.clipboard_wait.is_none()` so `<C-r>+` waits for `ClipboardRead` (while still allowing `<C-c>` to cancel `clipboard_wait`).

---

### H-1 [High — Data Integrity, Security, & Portability (`NFR-8`)]: `ContainerEnv`'s `hostpath` shortcut assumes local-kernel directory bind mounts, corrupting or failing on remote engine contexts, macOS VMs, single-file bind mounts, rootless UIDs, and distroless bind-mount mutations

- **Locations:**
  - [src/env/container.rs](file:///workspaces/guru/src/env/container.rs#L219-L237) (`parse_inspect`)
  - [src/env/container.rs](file:///workspaces/guru/src/env/container.rs#L593-L650) (`ContainerEnv::host_path`, `host_stat`, `write`)
  - [src/env/container.rs](file:///workspaces/guru/src/env/container.rs#L1038-L1142) (`read_stream`, `read_dir`, `create_dir`, `rename`, `remove`, `canonicalize`)
  - [src/env/hostpath.rs](file:///workspaces/guru/src/env/hostpath.rs#L150-L153) (`open_read`) and [src/env/hostpath.rs](file:///workspaces/guru/src/env/hostpath.rs#L226-L280) (`HostWrite::begin`, `HostWrite::commit`)
- **Problem:**
  1. **Remote Docker contexts / Podman connections and macOS container VMs:**
     Design §10.4 notes that using the `podman`/`docker` CLI respects Podman connections and Docker contexts, and `NFR-8` targets both Linux and macOS. However, `parse_inspect` treats every `"Type": "bind"` `Source` path as directly accessible on `guru`'s local host kernel:
     - When `podman` or `docker` is connected to a **remote daemon** (`DOCKER_HOST=ssh://...`, `DOCKER_CONTEXT`, `CONTAINER_HOST`, `podman --remote`) or a **macOS Linux VM** (Podman Machine, Docker Desktop, Colima), `Mounts[].Source` is a path *on the remote host or inside the Linux VM*.
     - If the same path (e.g., `/home/alice/app` or `/tmp/work`) happens to exist locally on the machine running `guru`, `hostpath` **silently reads and overwrites the local machine's file instead of the container's file**!
     - If the VM/remote `Source` path does not exist locally, `hostpath` returns `HostError::Io(NotFound)`, which `ContainerEnv::stat`, `read_stream`, `read_dir`, and `write` propagate directly as an error **without falling back to the container**, breaking bind-mounted workspace files!
  2. **Single-file bind mounts always fail with `IsADirectory`:**
     Podman and Docker report `"Type": "bind"` for single-file mounts (including `/etc/hosts`, `/etc/resolv.conf`, `/etc/hostname`, and user `-v /host/app.toml:/app/app.toml` mounts). When `path == mount.destination`, `Beneath::new` creates `components: []`, causing `path.split_last()` to return `None` in `hostpath::open_read` ([hostpath.rs](file:///workspaces/guru/src/env/hostpath.rs#L151-L153)) and `HostWrite::begin` ([hostpath.rs](file:///workspaces/guru/src/env/hostpath.rs#L227-L229)), both of which return `Err(HostError::Io(IsADirectory))`. Reading or writing **any** single-file bind mount in a container fails with `"Is a directory"`.
  3. **Rootless user-namespace UID mapping & group-ownership (`st_gid`) loss on `HostWrite`:**
     In rootless Podman without `--userns=keep-id`, host `self.uid` maps to container `root` (UID `0`), while a non-root container user (`remoteUser = "vscode"`, container UID `1000`) maps to a subordinate host UID (e.g., `100999`). When creating a *new* file in a host-owned bind-mounted directory, `HostWrite::begin` sees `dir_stat.st_uid == self.uid` and creates the file on the host as `self.uid` — making it owned by `root:root` inside the container so `vscode` cannot modify or remove it. In addition, `HostWrite::commit` creates a fresh temporary file and `fchmod`s its mode without preserving `st_gid` when replacing a file owned by a supplementary group.
  4. **Distroless / shell-less containers fail `create_dir`, `rename`, `remove`, and `canonicalize` inside bind mounts:**
     `ContainerEnv::create_dir`, `rename`, `remove`, and `canonicalize` never consult `hostpath` and always invoke `self.checked(...)` (`sh -c`). In a shell-less container (`inspected.shell == false`), file-tree mutations, skip-list `canonicalize`, and LSP workspace-edit confinement (`lsp::confine`) fail even for files inside bind mounts with `"the container has no shell: only files in its bind mounts can be used"`.
- **Recommended Fix:**
  - Validate each bind mount before enabling `hostpath`: confirm the engine runs on the local kernel (not a remote `DOCKER_HOST` / `CONTAINER_HOST` / remote context or unshared VM mount — e.g., check engine `info` or compare `(dev, ino)` / directory status, and require `mount.source` on the host to be a directory so single-file bind mounts fall back cleanly to the container or open via `source.parent()` + `O_NOFOLLOW`).
  - Only use `HostWrite` when the container's effective user maps to `self.uid` on the host (e.g., verified via container `id -u` / UID map) and either `existing`'s `st_gid` matches the new temp file's `st_gid` or `fchown` succeeds; otherwise return `Ok(None)` so `write_inside` preserves container ownership.
  - Add `openat`/`mkdirat`/`renameat`/`unlinkat` `hostpath` implementations for `create_dir`, `rename`, `remove`, and `canonicalize` so shell-less containers support all `Environment` file operations within bind mounts.

---

### H-2 [High — Broken Remote Project Trust & Picker Parity]: Bare `:Trust` / `:Trust revoke` acts on the local startup `.guru/config.toml` instead of active remote/container tabs, and `:Pick files` hardcodes `trusted: false`

- **Locations:**
  - [src/core/editor/trust.rs](file:///workspaces/guru/src/core/editor/trust.rs#L345-L375) (`Editor::trust_target`)
  - [src/core/editor/picker.rs](file:///workspaces/guru/src/core/editor/picker.rs#L74-L81) (`Editor::open_picker`)
  - [runtime/doc/remote.md](file:///workspaces/guru/runtime/doc/remote.md#L45)
- **Problem:**
  1. **Bare `:Trust` / `:Trust revoke` ignores remote and container tabs when a local `.guru/config.toml` exists (`trust.rs:345-352`):**
     ```rust
     fn trust_target(&mut self, dir: Option<&str>) -> Option<(EnvId, EnvPath)> {
         if let Some(dir) = dir {
             return self.resolve_file(dir).map(|l| (l.env, l.path));
         }
         if let Some(project) = &self.trust.project {
             return Some((EnvId::Local, project.root.clone()));
         }
     ```
     When a user launches `guru` in a local project that has `.guru/config.toml` and runs `:Container up`, `:Container attach`, or `:Remote ssh`, `self.trust.project` remains `Some(local_project)`. Inside the new container or SSH tab, the status line shows `Git off: untrusted` and `:Git` prompts the user to run `:Trust`. Running `:Trust` (with no argument) unconditionally returns `(EnvId::Local, project.root)` instead of the container/SSH project root! Approving the prompt re-trusts the local folder while leaving Git and language servers inside the container/SSH tab disabled.
     - Furthermore, even when `self.trust.project` is `None`, if a user opens `:e ssh://build-01/srv/app/README.md` from a local `cwd` (without `:cd`) and no LSP server attaches to that file type, `trust_target(None)` does not check `self.git.repos` for the buffer's discovered Git repository and falls back to `self.current_dir()` (`EnvId::Local`).
  2. **`:Pick files` never runs `git ls-files`, even in trusted projects (`picker.rs:74-80`):**
     `open_picker` still carries an M3 stub (`trusted: false`, *"guru has no trusted projects yet"*), contradicting [remote.md](file:///workspaces/guru/runtime/doc/remote.md#L45) (*"The picker lists the files there, with `git ls-files`, `rg --files`, or `find`"*). On remote hosts and containers where `git` is installed and `rg` is not, `:Pick files` skips `git ls-files` and falls back to `find`, indexing ignored `target/` and `node_modules/` trees.
- **Recommended Fix:**
  - In `trust_target(None)`, prefer the current buffer's environment: check `self.trust.project` only when the current buffer (or working directory, if the buffer has no file) is in `EnvId::Local` and covered by `project.root`; check the current buffer's LSP roots, **its discovered Git repository root in `self.git`**, and finally `self.current_dir()`.
  - In `open_picker`, pass `trusted: self.trust_of(root.env.clone(), &root.path) == Some(true)`.

---

### H-3 [High — Broken CLI Startup Ordering for `~/` & Default-Path Remote Names]: `guru +{command}`, `guru -d`, and `guru -o`/`-O`/`-p` misbehave when given `ssh://host/~/...`, `ssh://host`, or `container://name`

- **Locations:**
  - [src/app/mod.rs](file:///workspaces/guru/src/app/mod.rs#L127-L188) (`file_locations`, `CommandLineFiles::deferred_commands`)
  - [src/app/mod.rs](file:///workspaces/guru/src/app/mod.rs#L321-L326) and [src/app/mod.rs](file:///workspaces/guru/src/app/mod.rs#L700-L712) (`run`, `run_editor`)
  - [src/core/editor/mod.rs](file:///workspaces/guru/src/core/editor/mod.rs#L800-L825) (`Editor::run_startup_commands`, `Editor::run_commands`)
- **Problem:**
  `file_locations` partitions CLI files into `locations` (local paths and absolute `ssh://host/path` names) and `deferred` (`ssh://host/~/path`, `ssh://host`, `container://name`), converting `deferred` into `edit` / `badd` startup commands executed *after* `editor.open(locations)`, `editor.arrange(...)`, and `editor.diff_windows_of_tab()`:
  1. **`guru +42 ssh://build-01/~/main.rs` runs `+42` on `[No Name]` before connecting:**
     With `locations` empty, `editor.open(vec![])` leaves `[No Name]` in `LoadState::Loaded`. `run_startup_commands` sees `loading == false` and calls `run_commands(["edit ssh://build-01/~/main.rs", "42"])`. Command 0 queues `Pending::Line("edit ssh://build-01/~/main.rs")` waiting for `Connect` (with `self.failed == false`), so `run_commands` immediately runs `"42"` (or `+/pat`, `+%s/.../`) on the empty 1-line `[No Name]` buffer before `ssh://build-01` connects or `main.rs` loads.
  2. **`guru -d a.txt ssh://build-01/~/b.txt` (and `guru -d` with two `~/` remote files):**
     `check_diff()` accepts the 2 arguments, `editor.open` opens only `a.txt`, `arrange(SideBySide)` creates a second window showing empty `[No Name]`, `diff_windows_of_tab()` puts `a.txt` and `[No Name]` into diff mode, and `badd ssh://build-01/~/b.txt` only adds `b.txt` as a hidden buffer — leaving window 2 diffing `[No Name]` instead of `b.txt`.
  3. **`guru -O` / `-o` / `-p` with `~/` remote files:**
     Splits/tab pages are populated from `locations` before `deferred_commands` execute, leaving windows/tabs on `[No Name]` and losing mixed local/remote CLI argument order.
- **Recommended Fix:**
  - In `run_commands`, stop and chain remaining commands when a command defers onto `self.remote.pending` or transitions the current buffer into `LoadState::Loading` (attaching the remaining commands to `self.startup_commands` / `Pending::Line`).
  - Preserve CLI file order by creating placeholder buffers for `RemoteName` arguments upfront in `editor.open` so `arrange` (`-o`/`-O`/`-p`) and `diff_windows_of_tab` (`-d`) bind windows, tabs, and diff groups to the exact target `BufferId`s, resolving paths and issuing `LoadFile` once `Connected` arrives.

---

### H-4 [High — File-Permission Leak & Remote Process Leaks]: Remote in-place `.bak` copies expose mode-`0600` files, dropping `SshChild`/`ContainerChild` leaks remote processes, and `ContainerChild::kill` lacks `-u <user>` and PID-reuse guards

- **Locations:**
  - [src/env/ssh.rs](file:///workspaces/guru/src/env/ssh.rs#L956-L982) (`SshEnv::copy_file`) and [src/env/ssh.rs](file:///workspaces/guru/src/env/ssh.rs#L788-L790) (`Replace::DirectoryLocked`)
  - [src/env/container.rs](file:///workspaces/guru/src/env/container.rs#L106) and [src/env/container.rs](file:///workspaces/guru/src/env/container.rs#L838-L844) (`COPY`, `ContainerEnv::write_inside_in_place`)
  - [src/files/write.rs](file:///workspaces/guru/src/files/write.rs#L189-L192) (`write_file`)
  - [src/env/ssh.rs](file:///workspaces/guru/src/env/ssh.rs#L1029-L1089) (`SshChild`) and [src/env/container.rs](file:///workspaces/guru/src/env/container.rs#L996-L1035) (`ContainerChild`)
- **Problem:**
  1. **Unprotected permissions on remote in-place backup files (`NFR-7`, `NFR-10`):**
     When writing a hard-linked file in place on an SSH host or inside a container, `write_file` places the temporary backup `<name>.<pid>.<n>.bak` in `request.location.path.parent()`. Unlike `SshEnv::replace` (which calls `file.set_permissions(Permissions::from(0o600))`) and `ContainerEnv`'s `WRITE_DATA` (which sets `umask 077`), `SshEnv::copy_file` opens the new `.bak` file with default SFTP umask permissions (typically `0644`), and `ContainerEnv`'s `COPY` runs `cat -- "$1" > "$2"` without `umask 077`. Saving a private mode-`0600` file with hard links exposes its contents in a world-readable `.bak` sibling during the write — and leaves that world-readable backup on disk permanently if the write fails.
     - Also, because `backup_dir` for remote writes is always `request.location.path.parent()`, `SshEnv::replace`'s `Replace::DirectoryLocked` fallback (when the target's directory denies file creation) immediately fails in `write_in_place` trying to create the `.bak` file in that same unwritable directory.
  2. **Leaked remote/container processes when `Child` is dropped without `kill().await`:**
     Unlike `LocalChild` (`kill_on_drop(true)` + `Drop` killing its process group), `SshChild::drop` and `ContainerChild::drop` only decrement the child count. Closing an SSH mux channel or killing the local `podman exec` client leaves the remote process running until it next does I/O (or forever if CPU-bound or blocked). Whenever a task holding `Child` is cancelled or aborted (e.g., cancelled picker `rg`/`find` tasks while typing, or cancelled `GitService` tasks on shutdown / `:Trust revoke`), remote processes leak.
  3. **`ContainerChild::kill` omits `-u <user>` and can signal a recycled PID after `wait()`:**
     `ContainerChild::kill` runs `podman exec -- <name> kill -s KILL <pid>` without `-u <user>` (which fails with `EPERM` if the container's default `Config.User` is an unprivileged user distinct from `remoteUser`), and `ContainerChild::wait` never clears `self.pid = None` (nor records `status`), so calling `kill()` after `wait()` can `SIGKILL` an unrelated process if PIDs wrapped inside the container.
- **Recommended Fix:**
  - Set mode `0600` on new backup files (`dest.set_permissions(Permissions::from(0o600))` in `SshEnv::copy_file` when `new == true`, and `umask 077` in `ContainerEnv`'s `COPY` backup step).
  - In `SshChild::drop` and `ContainerChild::drop`, when `status.is_none()` and `self.pid.take()` is `Some(pid)`, spawn a detached 5 s remote `kill -s KILL` task via `tokio::runtime::Handle::try_current()` (matching `TempGuard::drop`).
  - Pass `-u <user>` in `ContainerChild::kill`, and clear `self.pid = None` in both `ContainerChild::wait` and `ContainerChild::kill`.

---

### H-5 [High — 16 MiB Pipe Deadlock on Non-Mounted Container Reads & Unreported Mid-Stream SSH Disconnects]: `ContainerEnv::read_stream` deadlocks on non-mounted files >16 MiB, and `SshEnv` mid-stream SFTP errors fail to mark the connection `Disconnected`

- **Locations:**
  - [src/env/container.rs](file:///workspaces/guru/src/env/container.rs#L49) (`OUTPUT_LIMIT`), [src/env/container.rs](file:///workspaces/guru/src/env/container.rs#L533-L575) (`ContainerEnv::engine`), and [src/env/container.rs](file:///workspaces/guru/src/env/container.rs#L1057-L1060) (`ContainerEnv::read_stream`)
  - [src/env/ssh.rs](file:///workspaces/guru/src/env/ssh.rs#L817-L831) (`replace`), [src/env/ssh.rs](file:///workspaces/guru/src/env/ssh.rs#L901-L925) (`write_in_place`), and [src/env/ssh.rs](file:///workspaces/guru/src/env/ssh.rs#L1126-L1140) (`SshEnv::read_stream`)
- **Problem:**
  1. **`ContainerEnv::read_stream` buffers non-mounted files through `engine()` and deadlocks at 16 MiB (`container.rs:554-563`, `1058`):**
     For any container file outside a bind mount (or reached through a symlink), `ContainerEnv::read_stream` calls `self.checked(EnvOp::Read, path, READ, ...)` -> `self.engine(...)`:
     ```rust
     let (mut stdout, mut stderr) = (child.stdout.take(), child.stderr.take());
     let run = async {
         let mut out = Vec::new();
         let mut err = Vec::new();
         if let Some(s) = stdout.as_mut() {
             s.take(OUTPUT_LIMIT).read_to_end(&mut out).await?;
         }
         if let Some(s) = stderr.as_mut() {
             s.take(64 * 1024).read_to_end(&mut err).await?;
         }
         let status = child.wait().await?;
         Ok::<_, std::io::Error>((status, out, err))
     };
     ```
     When a non-mounted file is larger than `OUTPUT_LIMIT` (`16 MiB` — well under `[files] max_file_size_mib = 1024 MiB`), `s.take(OUTPUT_LIMIT).read_to_end(&mut out)` stops reading after 16 MiB **while keeping `stdout` (`Option<ChildStdout>`) open**! Inside the container, `cat` blocks writing byte 16,777,217+ to the full stdout pipe, so `stderr` never hits EOF and `child.wait()` **hangs for the entire 60-second `TOOL_TIMEOUT`** before failing with `"the engine took too long"` (and even for files <=16 MiB, `read_stream` buffers the entire file in one `Vec<u8>` instead of streaming chunks with progress).
  2. **`SshEnv` drops connection-loss detection during streaming reads and in-place writes:**
     In `SshEnv::read_stream` (`unfold` at line 1136), `replace` (`sync_all`/`set_permissions`/`close` at lines 819–829), and `write_in_place` (lines 909–924), SFTP errors are mapped via `sftp_error(...).0` instead of `self.fail(&conn, ...).await`, discarding the `lost` boolean. If an SSH connection drops mid-read or mid-write, `SshEnv` neither clears `self.state.current` nor emits `EnvState::Disconnected` to the status line.
- **Recommended Fix:**
  - Stream non-mounted container reads directly from a spawned `exec` child (`ReaderStream::with_capacity(child_stdout, READ_CHUNK)`, checking the initial error exit / marker before streaming) so files up to `max_file_size_mib` stream in 64 KiB chunks with progress and zero 16 MiB deadlock.
  - Also drop `stdout` (or read `stdout` and `stderr` concurrently with `tokio::join!`) in `ContainerEnv::engine` so tools emitting >64 KiB stderr or hitting `OUTPUT_LIMIT` never deadlock on full pipes.
  - Pass a clone of `SshEnv`'s disconnect callback / `fail` helper into `read_stream`, `replace`, and `write_in_place` so any transport-level SFTP failure transitions the environment to `EnvState::Disconnected`.

---

## 4. Security & Privacy Assessment

| Control / Threat Vector | Implementation Reviewed | Verdict |
|-------------------------|-------------------------|---------|
| **Option & shell injection in `ssh` / `podman` / remote tools (`G24`, §10.5)** | `EnvName::new` ([location.rs](file:///workspaces/guru/src/core/location.rs#L172-L202)) rejects empty names, leading `-`, whitespace, and control characters (and restricts container names to `[A-Za-z0-9][A-Za-z0-9_.-]*`); `--` precedes host and container names in `ssh` and `podman`/`docker`; `env::posix` ([posix.rs](file:///workspaces/guru/src/env/posix.rs#L20-L115)) and `ContainerEnv` scripts pass all paths, env vars, and argv strictly as positional parameters (`"$1"`, `"$@"`). | **Sound.** Hostile file names, env values, and arguments are never interpolated as shell syntax or CLI flags (tighten `variable_name` identifier checks in **M-3**). |
| **SSH host-key verification (§10.3, §21)** | `SshEnv::launch_master` ([ssh.rs](file:///workspaces/guru/src/env/ssh.rs#L512-L513)) and `terminal_command` ([ssh.rs](file:///workspaces/guru/src/env/ssh.rs#L1254-L1255)) explicitly pass `-o StrictHostKeyChecking=yes` at the front of `ssh`'s CLI options (where OpenSSH's first-match rule overrides permissive `~/.ssh/config` settings), and `failure_message` instructs the user how to verify keys manually. | **Sound.** Verified by `an_unknown_host_key_is_refused_with_how_to_check_it` in [remote.rs](file:///workspaces/guru/tests/remote.rs#L353-L366). |
| **Askpass socket, token, & secret handling (`Q1`, `G23`)** | Socket resides in a verified `0700` private directory with length fallback (`$XDG_RUNTIME_DIR/guru`, `$XDG_STATE_HOME/guru/run`, `$TMPDIR/guru-<uid>`); `handle` checks `stream.peer_cred()` UID == `geteuid()`; 256-bit `/dev/urandom` token per attempt is withdrawn immediately when `AskpassTicket` drops; prompts prefix `"{prompt.env}: "`; secrets use `Zeroizing`, custom `Debug`, macro-recording suppression, and pre-reserved `SECRET_CAPACITY`. | **Needs Fix (`C-1`, `L-3`).** Protocol and socket hardening are excellent, **but** `process_key` routes typed password characters into an open `picker` / overlay (`C-1`), and `Event::Shutdown` does not zeroize an active partial prompt (`L-3`). |
| **Container bind-mount symlink confinement (`G22`)** | `env::hostpath` ([hostpath.rs](file:///workspaces/guru/src/env/hostpath.rs#L79-L300)) opens the mount source directory and steps one component at a time with `openat` + `O_NOFOLLOW` (and `statat` with `SYMLINK_NOFOLLOW`, rejecting FIFOs/devices before open); any symlink or `..` returns `HostError::Link` so resolution happens inside the container namespace. | **Sound against symlink escapes** (verified by unit tests and `links_in_a_bind_mount_never_reach_host_files_outside_it`), **but** `hostpath` must verify the engine is local before trusting `Mounts[].Source` (**H-1**). |
| **Project configuration & trust boundaries (`G21`, `D29`, `A12`)** | `[remote]` and `[container]` are added to `RESTRICTED_SECTIONS` in [project.rs](file:///workspaces/guru/src/config/project.rs#L32-L35) so `.guru/config.toml` cannot hijack `container.engine` or `container.devcontainer`; `[container]` values beginning with `-` or containing `\0` are rejected ([config/mod.rs](file:///workspaces/guru/src/config/mod.rs#L1005)). | **Needs Fix (`H-2`, `M-2`).** Bare `:Trust` misroutes to local `.guru/config.toml` (`H-2`), and `:Container up` executes `devcontainer.json` (`initializeCommand` runs on the host) without checking project trust (`M-2`). |
| **Remote skip-list privacy & backup modes (`D38`, `G26`, `NFR-10`)** | `FileService::classify` runs `SkipList::classify` through the remote `EnvHandle` before journaling, so remote `/tmp/*` files keep recovery journals in local `$XDG_RUNTIME_DIR` and suppress history/register persistence; `SnapshotHeader` stores `EnvId` cleanly. | **Needs Fix (`H-4`).** Remote in-place `.bak` copies in `SshEnv::copy_file` and `ContainerEnv` omit `0600` / `umask 077` permissions. |

---

## 5. Medium & Low Findings

### M-1 [Medium — Unbounded Line Allocation in `:Container up` Log Streaming (`G28`)]: `ContainerUpRun::run` allocates full lines via `BufReader::lines().next_line()` before `clip()` truncates them

- **Location:** [src/app/remote.rs](file:///workspaces/guru/src/app/remote.rs#L510-L535) (`ContainerUpRun::run`)
- **Problem:**
  `ContainerUpRun::run` reads `devcontainer up`'s `stdout` and `stderr` with `BufReader::new(...).lines().next_line().await` and calls `clip(line)` (`LOG_LINE_LIMIT = 4096`) only *after* `next_line()` returns. Because `next_line()` buffers every byte up to `\n` in memory first, container build tools emitting long `\r`-delimited progress output without `\n` (or a malicious Dockerfile emitting an unbounded single line) can exhaust memory before `clip()` or `CONTAINER_LOG_LIMIT` (`1 MiB`) ever runs.
- **Recommended Fix:**
  Read bounded byte chunks (splitting on both `\n` and `\r` for progress lines, and discarding excess bytes past `LOG_LINE_LIMIT` on `stderr`, while capping `stdout` line buffering to a bounded JSON result limit such as `1 MiB` before `\n`).

---

### M-2 [Medium — Host Code Execution Without Trust Check in `:Container up`]: `:Container up` invokes `devcontainer up` in untrusted or `"Don't trust"` workspaces without confirmation

- **Locations:**
  - [src/core/editor/remote.rs](file:///workspaces/guru/src/core/editor/remote.rs#L495-L531) (`Editor::container_up`)
  - [runtime/doc/remote.md](file:///workspaces/guru/runtime/doc/remote.md#L127-L134)
- **Problem:**
  In the Dev Containers specification, `.devcontainer/devcontainer.json` supports `initializeCommand` — which the `devcontainer` CLI executes **directly on the local host machine (outside any container)** before building or starting the container — as well as `runArgs` (`--privileged`, `-v /:/host`) and custom `mounts`. Currently, `:Container up` runs `devcontainer up` immediately even in a repository the user has not trusted or has explicitly marked `"Don't trust"`.
- **Recommended Fix:**
  Gate `:Container up` on project trust (`self.trust_of(EnvId::Local, &dir.path) == Some(true)`), or prompt the user with a confirmation warning (noting that `devcontainer.json` can run host commands and mount host paths) when the workspace is untrusted, and document this in [remote.md](file:///workspaces/guru/runtime/doc/remote.md#L127-L134).

---

### M-3 [Medium — POSIX Wrapper Builtin False-Positives & Env-Var Name Validation]: `command -v` succeeds on shell builtins/keywords that `exec "$@"` cannot execute, and `variable_name` accepts non-identifier names

- **Locations:**
  - [src/env/posix.rs](file:///workspaces/guru/src/env/posix.rs#L20-L27) (`WRAPPER`) and [src/env/posix.rs](file:///workspaces/guru/src/env/posix.rs#L118-L128) (`variable_name`)
  - [src/lsp/roots.rs](file:///workspaces/guru/src/lsp/roots.rs#L71-L87) (`remote_installed`)
- **Problem:**
  1. In POSIX `sh`, `command -v -- "$1"` exits `0` for shell builtins (`test`, `true`, `read`, `cd`, `type`, `command`, `eval`, `exec`, `:`) and shell keywords (`if`, `while`) even when no external executable exists on `PATH`. `remote_installed` (which also omits `--` before `"$1"`) falsely reports builtins as installed language servers, and `WRAPPER` prints `V<pid>\n` (reporting a successful spawn to `guru`) before `exec "$@"` fails with exit status `127`.
  2. `variable_name` checks only `!key.is_empty() && !key.contains('=')`. An invalid identifier such as `"-p"` or `"1A"` causes `export "$1"` or `unset -v "$1"` in the remote shell to exit non-zero before emitting a marker.
- **Recommended Fix:**
  Require POSIX variable identifier syntax (`[A-Za-z_][A-Za-z0-9_]*`) in `variable_name`, and check in `WRAPPER` and `remote_installed` that `p=$(command -v -- "$1")` resolves to an executable path containing `'/'` (`case $p in /*) [ -x "$p" ] ;; *) false ;; esac`).

---

### M-4 [Medium — Missing Release-Mode Contract Fallback on `EnvHandle::terminal_command`]: `EnvHandle::terminal_command` panics on an empty program in debug builds without `# Panics` docs or a release-build `violation::report` fallback

- **Locations:**
  - [src/env/mod.rs](file:///workspaces/guru/src/env/mod.rs#L901-L914) (`EnvHandle::spawn`) vs [src/env/mod.rs](file:///workspaces/guru/src/env/mod.rs#L936-L945) (`EnvHandle::terminal_command`)
  - [tests/release_contracts.rs](file:///workspaces/guru/tests/release_contracts.rs#L194-L216)
- **Problem:**
  `EnvHandle::terminal_command` calls `check_command(command)` (`#[requires(!command.program().is_empty(), ...)]`), which panics in debug/test builds and compiles out in release builds (`D34`, [AGENTS.md](file:///workspaces/guru/AGENTS.md) §7.1). Unlike `EnvHandle::spawn`, `EnvHandle::terminal_command` has no `# Panics` rustdoc section ([AGENTS.md](file:///workspaces/guru/AGENTS.md) §7.4, §14), performs no `if command.program().is_empty()` check or `violation::report` in release builds, and lacks a test case in [release_contracts.rs](file:///workspaces/guru/tests/release_contracts.rs) ([AGENTS.md](file:///workspaces/guru/AGENTS.md) §13).
- **Recommended Fix:**
  Document `# Panics`, add the same `if command.program().is_empty()` `violation::report("EnvHandle::terminal_command", ...)` + `EnvErrorKind::InvalidInput` guard as `EnvHandle::spawn`, and add an assertion in [release_contracts.rs](file:///workspaces/guru/tests/release_contracts.rs).

---

### M-5 [Medium — Idle Disconnect vs Shown Remote Buffers]: Connections can idle-disconnect while a remote buffer is shown in an inactive tab, as `[New]`, or when `poll_interval_seconds > idle_disconnect_minutes`

- **Locations:**
  - [runtime/doc/remote.md](file:///workspaces/guru/runtime/doc/remote.md#L94-L95)
  - [src/core/editor/remote.rs](file:///workspaces/guru/src/core/editor/remote.rs#L698-L746) (`Editor::remote_poll_timer`)
  - [src/app/remote.rs](file:///workspaces/guru/src/app/remote.rs#L358-L368) (`Service::close_idle`)
- **Problem:**
  [remote.md](file:///workspaces/guru/runtime/doc/remote.md#L94-L95) states that idle connections close after `idle_disconnect_minutes` *"except while a remote file is shown or a command runs there."* In practice, `idle_for` only tracks `last` I/O time and running child processes; shown files stay connected only when `remote_poll_timer` happens to issue `Effect::CheckFile` more frequently than `idle_disconnect_minutes`. Thus a remote buffer disconnects while shown whenever:
  1. `poll_interval_seconds` (up to `3600` s) exceeds `idle_disconnect_minutes` (down to `1` min);
  2. the shown remote buffer is a new unsaved file (`LoadState::New`, where `seen_fingerprint()` is `None` so `CheckFile` is skipped); or
  3. the remote buffer is shown in another tab page (`self.other_tabs` is not polled).
- **Recommended Fix:**
  Either pass/touch active window environments so `close_idle` skips environments currently displayed in windows (including `LoadState::New` buffers and higher `poll_interval_seconds`), or document the exact rule in [remote.md](file:///workspaces/guru/runtime/doc/remote.md#L94-L95).

---

### Low-Severity Findings

- **L-1 [Low — `ssh_config_hosts` Splits Quoted Tokens & Includes Inline `#` Comments]:** In [src/core/remote.rs](file:///workspaces/guru/src/core/remote.rs#L204-L216), `names.split_whitespace().map(|n| n.trim_matches('"'))` splits inside quoted arguments (`Host "my box" prod` yields bogus completion candidates `"my"` and `"box"`) and treats trailing `# comment words` on a `Host` line as host aliases. Strip unquoted `#` comments first and skip quoted tokens containing whitespace.
- **L-2 [Low — `SshEnv::launch_master` Kills Only `ssh` PID on Auth Timeout, Not Its Process Group]:** In [src/env/ssh.rs](file:///workspaces/guru/src/env/ssh.rs#L536-L566), `launch_master` puts `ssh` in `.process_group(0)` with `.kill_on_drop(true)`. If `auth_timeout` fires while a `ProxyCommand` or askpass helper child is hung, `kill_on_drop` kills only `ssh`, leaving grandchildren in that process group running; signal the process group via `rustix::process::kill_process_group` on timeout/drop as `LocalChild::kill_group` does.
- **L-3 [Low — Unzeroized `self.command_line` on `Event::Shutdown` Mid-Askpass Prompt]:** While `finish_input` ([tree.rs](file:///workspaces/guru/src/core/editor/tree.rs#L984-L988)) and `askpass_closed` ([core/editor/remote.rs](file:///workspaces/guru/src/core/editor/remote.rs#L647)) wrap `std::mem::take(&mut self.command_line)` in `Zeroizing`, an `Event::Shutdown` (`SIGTERM`/`SIGHUP`) arriving while an askpass secret is partially typed exits without zeroizing `self.command_line`. Clear active askpass input on `Event::Shutdown` (or store hidden input in a `Zeroizing<String>`).
- **L-4 [Low — Undocumented POSIX Login-Shell Requirement for SSH Hosts]:** `SshEnv::terminal_command` ([ssh.rs](file:///workspaces/guru/src/env/ssh.rs#L1244-L1267)) and `openssh` rely on POSIX single-quote escaping (`'...'` / `'\''`), which OpenSSH feeds to the remote user's login shell (`$SHELL -c`). Remote accounts whose login shell is `csh`/`tcsh`, `nushell`, or Windows `cmd.exe` will fail when arguments contain single quotes or special characters; note the POSIX login-shell requirement under `:help remote-limits` ([remote.md](file:///workspaces/guru/runtime/doc/remote.md#L142-L151)).

---

## 6. Prioritized Remediation Checklist

1. **Prevent picker and overlays from intercepting or echoing askpass secrets (`C-1`, `L-3`):**
   - Route `if self.askpass_input_active()` directly to `self.command_line_key(key)` at the top of `Editor::process_key` in [src/core/editor/mod.rs](file:///workspaces/guru/src/core/editor/mod.rs#L1391-L1434), wait on `confirm`/`output` in `next_askpass`, honor `clipboard_wait` in `handle_key`, and zeroize active askpass text on `Event::Shutdown`.
2. **Harden `ContainerEnv` `hostpath` & streaming non-mounted reads (`H-1`, `H-5`):**
   - Verify local-kernel directory mounts before enabling `hostpath` (handling or excluding remote contexts, VM mounts, and single-file bind mounts), enforce container-user UID/GID equivalence in `HostWrite`, add `hostpath` support for `create_dir`/`rename`/`remove`/`canonicalize` on distroless bind mounts, and stream non-mounted `ContainerEnv::read_stream` reads instead of buffering/deadlocking at `OUTPUT_LIMIT` (`16 MiB`).
3. **Fix remote `:Trust` targeting and enable `git ls-files` in trusted `:Pick files` (`H-2`, `M-2`):**
   - Scope `self.trust.project` in `Editor::trust_target` ([src/core/editor/trust.rs](file:///workspaces/guru/src/core/editor/trust.rs#L345-L375)) to local buffers/directories, fall back to the buffer's discovered Git root as well as LSP roots, pass `self.trust_of(...) == Some(true)` in `Editor::open_picker` ([src/core/editor/picker.rs](file:///workspaces/guru/src/core/editor/picker.rs#L74-L81)), and check/warn on project trust before `:Container up`.
4. **Preserve CLI file order and `+command` sequencing for deferred `RemoteName` arguments (`H-3`):**
   - Hold subsequent startup commands in `Editor::run_commands` when an earlier command waits on a remote connection or file load, and allocate placeholder buffers in CLI order so `guru -d`, `-o`/`-O`/`-p`, and `+{command}` work identically for `ssh://host/~/...`, `ssh://host`, and `container://name`.
5. **Protect remote backup file modes, clean up dropped remote children, and report mid-stream SFTP disconnects (`H-4`, `H-5`):**
   - Create remote `.bak` files with mode `0600` / `umask 077`, spawn detached remote `kill -s KILL` cleanup on `Drop` of `SshChild` and `ContainerChild`, include `-u <user>` and clear `pid` after `wait()` in `ContainerChild`, and route mid-stream `SshEnv` SFTP errors through `self.fail(...)` so lost connections emit `EnvState::Disconnected`.
6. **Bound `:Container up` per-line reads, refine `env::posix` builtin/identifier checks, and add `terminal_command`'s release-contract fallback (`M-1`, `M-3`–`M-5`, `L-1`, `L-2`, `L-4`):**
   - Cap per-line buffering in `ContainerUpRun::run`, reject shell builtins without external executables in `WRAPPER`/`remote_installed` and validate POSIX env-var identifiers, add `# Panics` + release-mode `violation::report` + a `release_contracts.rs` test for `EnvHandle::terminal_command`, align `idle_disconnect` with visible buffers/docs, and clean up `ssh_config_hosts`, `launch_master` group kill, and `:help remote-limits`.
