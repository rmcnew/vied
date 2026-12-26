# Remote environments {#remote} {#remote.md}

guru edits files on other machines over SSH, and in containers, as if they were local: files
open, save, and reload there; the file tree and the picker list them; shell commands,
`:grep`, `:make`, Git, and language servers run there. Each place files can be is an
*environment*: the local machine, an SSH host, or a container.

## Remote names {#remote-names} {#ssh://} {#container://}

A file name that starts with `ssh://` or `container://` is remote:

| Name | Meaning |
|------|---------|
| `ssh://build-01/etc/hosts` | `/etc/hosts` on the host `build-01` |
| `ssh://alice@build-01:2222/srv/app` | The same, as user `alice`, on port 2222 |
| `ssh://[2001:db8::1]/tmp/x` | An IPv6 address goes in brackets |
| `ssh://build-01/~/notes.md` | `notes.md` in the home directory on `build-01` |
| `ssh://build-01` | The host's home directory |
| `container://web/app/main.py` | `/app/main.py` in the container `web` |
| `container://web` | The container's working directory |

The host is passed to `ssh`, so the aliases, users, ports, and jump hosts of `~/.ssh/config`
apply. A name with whitespace or a control character, or a host, user, or container name that
starts with `-`, is refused. Paths must be UTF-8; directory entries whose names are not are
left out of listings.

A path that starts with `/~` is relative to the home directory. To name a directory called
`~` at the root, write two slashes: `ssh://build-01//~`.

Remote names work wherever a file name does: on guru's command line, with `:edit`, `:split`,
`:write`, `:read`, `:cd`, `:badd`, the file tree, and `:Trust`. A name that needs the home or
working directory of a machine guru has not connected to yet waits: guru connects, then runs
the command. A name with an absolute path needs no connection to be named.

## The working directory {#remote-cwd}

`:cd ssh://build-01/srv/app` (also `:lcd` and `:tcd`) makes a remote directory the working
directory. Then, until it is changed:

- Relative names, absolute names, and `~/` names are in that environment: `:e src/main.rs`
  opens `/srv/app/src/main.rs` on `build-01`, `:e /etc/hosts` opens the host's `/etc/hosts`,
  and `~` is the remote home. `:cd` alone goes to the remote home.
- Shell commands (`:!`, filters, `:r !`, `:w !`), `:grep`, `:make`, and jobs run there, with
  `sh -c`: ['shell'](#) names a local program and is not used. `:shell` starts the user's login
  shell on the remote machine. `CTRL-C` stops the command there.
- The picker lists the files there, with `git ls-files` (in a trusted project), `rg --files`,
  or `find` ([picker-files](#)).

A local name needs a local working directory: `:cd ~` or `:cd /path` while the working
directory is local, or `:tcd` in another tab page.

The project configuration (`.guru/config.toml`) is read only from a local working directory.

## Connecting {#remote-connect}

#### `:Rem[ote] ssh {host}` {#:Remote} {#:Rem} {#:Remote-ssh}

Opens a tab page whose working directory is the home directory on `{host}`, which can be any
SSH name: `:Remote ssh alice@build-01:2222`. Hosts of `~/.ssh/config` complete with `<Tab>`, as
they do after `ssh://`.

#### `:Rem[ote]` {#:Remote-list}

Lists the remote environments guru has used and the state of each: connecting, connected,
disconnected, or failed, with why.

#### `:Rem[ote] reconnect [env]` {#:Remote-reconnect}

Closes the connection to `env` (by default that of the current buffer, or of the working
directory) and connects again at once, without waiting for the pause after a failure.

#### `:Rem[ote] disconnect [env]` {#:Remote-disconnect}

Closes the connection. Buffers keep their text, and the next operation connects again.

### SSH {#remote-ssh}

guru runs the system's `ssh` as a connection master, and sends every file operation and
command for that host through it, with SFTP for files: one login per host and session.

- **Host keys** are always checked (`StrictHostKeyChecking=yes`). A host whose key is not in
  `~/.ssh/known_hosts`, or whose key changed, fails with a message that says to connect with
  `ssh` once to check and accept its key. guru never accepts a key itself.
- **Authentication** uses keys and agents as `ssh` does. When `ssh` asks for a password, a
  passphrase, or a confirmation, guru asks on the command line, naming the host:
  `ssh://build-01: alice@build-01's password: `. What is typed for a password is not shown,
  not kept in the command-line history or a register, and cleared from memory once sent.
  `<Esc>` cancels. A notice from `ssh` (such as "touch your security key") shows as a
  message. Prompts wait until guru is in Normal mode with no other question asked. Keys typed
  at a prompt go to it, also while a file waits to be read over that connection; keys typed
  before it was shown wait for the file, and never reach the prompt.
  {#remote-askpass}
- **Lost connections** are reported in the status line (`ssh://build-01 [disconnected]`).
  Buffers keep their text; the next operation connects again, waiting a second after the
  first failure, then two, up to a minute. During that wait, operations on the host fail at
  once with the time left; `:Remote reconnect` tries at once.
- **Idle connections** close after `[remote] idle_disconnect_minutes` (default 30) without use,
  except while a window in any tab page shows one of the host's or container's files (a new
  file too) or a command runs there.
- guru stops its connection masters when it exits; after a crash, they end within a minute.
  Their sockets are in a private directory in `$XDG_RUNTIME_DIR/guru`, or else
  `$XDG_STATE_HOME/guru/run`.

### Containers {#remote-container}

guru drives the container engine's command-line program: `podman` by default, or `docker`
(`[container] engine`). The container must be running.

- **Files in bind mounts** are read and listed through their host paths, which is fast. On
  Linux, when guru connects, it checks each mounted folder: the folder the container's first
  process sees must be the same folder as the mount's source on this machine. A mount that
  fails the check, such as one on another machine (an engine reached over the network, with
  `DOCKER_HOST` or `podman --remote`), one in a virtual machine (as on macOS), or one that guru
  is not allowed to look at (a rootful engine run by another user), is handled inside the
  container like other files. A file mounted on its own (`-v ./settings.toml:/app/settings.toml`)
  is handled inside the container too, and written in place, after a copy to the backup
  directory, because it cannot be replaced by renaming another file over it.
- guru opens files in a verified mount one directory at a time without following symbolic
  links; a path through a link is handled inside the container instead, so a link in the
  mounted folder cannot lead guru to a host file outside it. Writes, new folders, renames,
  and removals go through the host path only when the container's user is your own user on
  this machine (a rootless engine's root, or a rootful engine's root when you are root) and the
  file belongs to you; a replaced file keeps its group. Otherwise (for example a container user
  with another id) they happen inside the container, as its user, so owners and permissions
  stay right.
- **Other files** are handled inside the container with `sh`, `cat`, `ls`, `mkdir`, `mv`,
  `rm`, and `chmod`, which BusyBox provides too. They have no modification times, so guru
  notices changes made by others by comparing the contents' hashes. In an image without a
  shell (a "distroless" image), only files in verified bind mounts can be used, and other
  paths fail with a message that says so.
- **Commands** run with the engine's `exec`, as the devcontainer's `remoteUser` when the
  container has one, else the container's user.

#### `:Cont[ainer] attach [name]` {#:Container} {#:Cont} {#:Container-attach}

Opens a tab page in the container's working directory. Without a name, lists the running
containers, or attaches to the only one. A devcontainer is shown with the folder it was made
for.

#### `:Cont[ainer] up [config]` {#:Container-up}

Starts the devcontainer of the local working directory with the Dev Containers CLI
(`devcontainer up --workspace-folder {dir} --docker-path {engine}`), and opens a tab page in
its workspace folder. `config` names a `devcontainer.json` other than the one the CLI finds.
The CLI's progress shows on the command line; if it fails, its log opens in a window. Without
the CLI, guru says how to install it (`npm install -g @devcontainers/cli`); containers started
another way can still be attached.

`:Container up` runs only in a trusted folder ([project-trust](#)), because the folder's
`devcontainer.json` decides what the CLI does on this machine: its `initializeCommand` runs
here, outside any container, and its `runArgs` and `mounts` can start the container
privileged or give it any of your files. In a folder not decided about, guru asks the trust
question first, and `:Container up` goes on if the answer is "Trust". In a folder marked
"Don't trust", or "Not now" in this session, it does not run; `:Trust` asks again.

## Changes made by others {#remote-changes}

Remote files are not watched. Every `[remote] poll_interval_seconds` (default 15), guru checks
the remote files shown in the windows of the current tab page, and asks or reloads as it does
for local files ([timestamp](#)). `:checktime` checks at once.

## Limits {#remote-limits}

- Crash-recovery data for remote files is kept on the local machine, under the same rules as
  for local files ([recovery](#)).
- `CTRL-C` stops a remote command by its process id there; a program that ignores the signal
  keeps running until the connection closes.
- An SSH host's account needs a POSIX login shell (`sh`, `bash`, `dash`, `ksh`, `zsh`):
  `ssh` hands the command, quoted for such a shell, to the account's login shell. With
  `csh`, `tcsh`, `fish`, `nushell`, or Windows' `cmd.exe`, commands whose arguments hold
  quotes or other special characters fail. Containers run `sh` directly.
- Language servers run on the remote machine; guru finds them with the remote shell's
  `PATH`, as a program that the shell's `exec` can run (a shell builtin of the same name does
  not count). They are not told of file changes made outside guru.
- The `ssh://` and `container://` names are guru's own; `scp://` and other netrw names are
  not supported.

## Configuration {#config-remote} {#config-container}

```toml
[remote]
idle_disconnect_minutes = 30   # 0 keeps connections open
poll_interval_seconds = 15     # how often shown remote files are checked

[container]
engine = "docker"              # default: "podman"
devcontainer = "devcontainer"  # the Dev Containers CLI
```

| Key | Contents |
|-----|----------|
| `[remote] idle_disconnect_minutes` {#config-remote.idle_disconnect_minutes} | Minutes after which an idle connection closes; 0 keeps connections open (default 30) |
| `[remote] poll_interval_seconds` {#config-remote.poll_interval_seconds} | How often remote files that are shown are checked for changes made by others (default 15) |
| `[container] engine` {#config-container.engine} | The container engine's program, Podman's or Docker's (default `podman`) |
| `[container] devcontainer` {#config-container.devcontainer} | The Dev Containers CLI's program, for `:Container up` (default `devcontainer`) |

A project's configuration cannot set `[remote]` or `[container]`.
