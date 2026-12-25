# Git {#git} {#git.md}

vied shows where a file stands in its Git repository: the branch in the status line, the
status of files in the file tree, and signs beside the lines changed since the version in the
index. It moves between the changes, previews them, puts the index's lines back, tells who
last changed a line, and compares a buffer with its index version in diff mode. Staging,
committing, and history are left to `git` itself.

vied runs the `git` program found in `PATH`, with the repository's own configuration, hooks,
and file system monitor. Without `git`, Git features are off, with the message "git is not
installed; Git features are off".

`git` works on the repository vied found and no other. vied leaves out of its environment
the variables that point `git` at another repository or change what it reads (`GIT_DIR`,
`GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_CONFIG_COUNT`, and the others that `git rev-parse
--local-env-vars` lists) and those that name an author or committer, so that running vied
from a Git hook changes nothing; `git` also looks no higher than the repository's directory.
If `git` still takes another directory for the top of the repository, vied stops with the
message "git found the repository at {found}, not at {root}".

## Trusted projects only {#git-trust}

A repository's configuration can make `git` run programs (`core.fsmonitor`, filter drivers,
and others), so vied runs `git` only in a trusted project (see [project-trust](#)). In a
project that is not trusted, vied only looks for the `.git` directory, which runs nothing, and
the status line says `Git off: untrusted`. Once the project is trusted, with `:Trust`, Git
features start; `:Trust revoke` stops them.

## The status {#git-status}

The [`git` component](#statusline-git) of the status line shows the branch, the commits it is
ahead of (`↑`) and behind (`↓`) its upstream, and the file's status letter: `main ↑1 ↓2 M`.
With `HEAD` detached, it shows the commit: `(detached 1a2b3c4)`.

The file tree shows the same letter after each changed file, and `•` after each directory
holding changed files. The letters are those of `git status`:

| Letter | Meaning |
|--------|---------|
| `M` | Modified |
| `A` | Added to the index |
| `D` | Deleted |
| `R` | Renamed |
| `C` | Copied |
| `T` | Its type changed |
| `?` | Not tracked |
| `U` | A merge left conflicts in it (also on the directories holding it) |

The status is read again after vied writes a file, when the terminal regains focus, after a
shell command, and when the repository's index, `HEAD`, or a branch or tag changes. Where vied
cannot watch the repository for changes, it reads the status every 30 seconds, and reads a
file's index version again when the index has a new one.

A file opened through a symbolic link has the status of the file the link leads to, by that
file's path in the repository.

## Change signs {#git-signs}

The sign column shows how each line differs from the file's version in the index, which is
compared with the buffer in the background shortly after each change, unsaved changes
included:

| Sign | Meaning | Group |
|------|---------|-------|
| `+` | An added line | [GitSignAdd](#highlight-groups) |
| `~` | A changed line | GitSignChange |
| `_` | Lines deleted below this one | GitSignDelete |
| `‾` | Lines deleted above the first line | GitSignDelete |

A diagnostic's sign takes the place of a change sign on its line, and a change sign takes the
place of marks. A file the index does not have (a new file) has no signs, and neither does a
file whose index version is larger than `[files] max_file_size_mib`.

The index version is read as the file was: in its encoding, with its line endings. An index
version that is not valid in the file's encoding gives no signs; `:Git hunk reset` and
`:Git diff` then say so, as "the index version is not valid {encoding}".

#### `]h` {#]h}

Goes to the start of the `[count]`th next hunk: a run of changed lines. A deletion's hunk is on
the line above it. Without a next hunk, the cursor stays.

#### `[h` {#[h}

Goes to the start of the `[count]`th previous hunk.

## Commands {#:Git}

#### `:Git hunk preview` {#:Git-hunk-preview}

Shows the hunk at the cursor in a popup: the index's lines with `-` and the buffer's with `+`.
`<Leader>hp` does the same.

#### `:Git hunk reset` {#:Git-hunk-reset}

Puts the index's lines of the hunk at the cursor back in place of the buffer's, as one change
that [`u`](#) undoes. `<Leader>hr` does the same.

#### `:Git blame` {#:Git-blame}

Shows who last changed the cursor line, when, and the commit's summary:
`Ada Lovelace, 2026-12-23 · Add the parser`, with the date in UTC. The buffer's text is given
to `git blame` as writing the file would store it, in its encoding and with its line endings,
so a line changed since the last write shows `Not committed yet`. `<Leader>hb` does the same.

#### `:Git diff` {#:Git-diff}

Opens the file's index version in a window on the left, in a read-only buffer named
`[index] {path}` by the file's path in the repository, and compares the two in
[diff mode](#diff-mode). Closing the window wipes the buffer out. `<Leader>hd` does the same.

## Merge conflicts {#git-conflicts}

In a file that `git status` shows with conflicts, the conflict markers (`<<<<<<<`, `|||||||`,
`=======`, and `>>>>>>>` at the start of a line) are drawn in the [ConflictMarker](#highlight-groups)
group, and the file tree marks the file and its directories with `U`.

## Configuration {#config-git}

```toml
[git]
enabled = true
signs = true
blame = false
```

| Key | Meaning |
|-----|---------|
| `enabled` {#config-git.enabled} | Whether vied uses Git at all (default `true`) |
| `signs` {#config-git.signs} | Whether the sign column shows changes against the index (default `true`); [`]h`](#), [`[h`](#), and the commands work either way |
| `blame` {#config-git.blame} | Whether the cursor line shows who last changed it, at its end, once the cursor has stayed on it for a moment (default `false`), in the [GitBlame](#highlight-groups) group |

The `[git]` section applies when vied starts, and only from the user configuration.
