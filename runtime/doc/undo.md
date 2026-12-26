# Undo, redo, and repeating {#undo-redo} {#undo.md} {#undo}

Every Normal-mode command that changes text is one undo step, and so is one Insert session and
one ex command, whatever it changes (`:s`, `:g`, `:normal`).

| Key | Meaning |
|-----|---------|
| {#u} `u` | undoes `[count]` changes |
| {#CTRL-R} `CTRL-R` | redoes `[count]` changes |
| {#U} `U` | undoes all the latest changes on the last changed line; `U` again redoes them, and is itself a change that `u` undoes |

## The undo tree {#undo-tree} {#undo-branches}

Undoing and then making a change starts a new branch; no change is lost. Each change has a
number and a time.

| Key or command | Meaning |
|----------------|---------|
| {#g-} `g-` | goes to the `[count]`th older text state, across branches |
| {#g+} `g+` | goes to the `[count]`th newer text state |
| {#:undo} {#:u} `:u[ndo] [N]` | undoes one change, or goes to the state after change `[N]` (0 is the original text) |
| {#:redo} {#:red} `:red[o]` | redoes one change |
| {#:earlier} {#:ea} `:earlier {N}` | goes `{N}` states back; `{N}s`, `{N}m`, `{N}h`, `{N}d` go back in time, and `{N}f` to the state of `{N}` writes ago |
| {#:later} {#:lat} `:later {N}` | goes forward the same way |
| {#:undolist} {#:undol} `:undol[ist]` | lists the leaves of the undo tree: change number, changes, and age |

The message after an undo says how many lines changed, the change number, and its age in
seconds. ['undolevels'](#) limits how many changes are kept.

## Undo between sessions {#undo-persistence} {#persistent-undo} {#undo-file}

With ['undofile'](#) on, as it is by default, writing the whole buffer to its file also keeps
its undo tree, and reading the file in a later session brings the tree back: `u` undoes the
changes of the earlier session, and `:earlier 1h` reaches them by their time.

Each file's tree is kept in its own file in `$XDG_STATE_HOME/guru/undo/`
(`~/.local/state/guru/undo/` when `XDG_STATE_HOME` is not set), named by the BLAKE3 hash of the
file's name, with mode 0600 in a directory of mode 0700. The undo file holds a version number,
the BLAKE3 hash of the file's contents as written, and the tree as JSON. It is written after
the write succeeds, and only if the text did not change while it was written; writing part of
the buffer, or to another file (`:w {file}`), keeps no tree. A buffer with nothing to undo
removes its file's undo file. A change made while ['undolevels'](#) is negative clears the
history, as in Vim, and so does a change that cannot be added to it (an undo group abandoned
part way, or change numbers used up): the next write removes the undo file.

guru uses the undo directory only if it is a directory of the user's, never a symbolic link,
and gives it mode 0700 if it has another; reading an undo file never creates the directory.

When the file is read again, its undo file is used only if the hash of the contents read is the
hash it was written with, and if every change in it applies to the text. Otherwise it is
discarded, and the message says why:

- `"{file}" changed since its undo file was written; undo history discarded`: the file was
  changed by something other than guru, or by guru with 'undofile' off. The undo file is
  removed.
- `guru: the undo file of "{file}" cannot be used: ...`: the undo file is damaged, does not
  give back the text it was made from, or is larger than 256 MiB. It is removed.
- `"{file}": the undo file was written by a newer guru and is left alone`.

A change made before the undo file has been read keeps the new history.

No undo file is kept for a file on the persistence skip list ([recovery-skip](#)), nor for a
buffer that was one before `:file` gave it another name (its history holds the skip-listed
file's text), for a buffer with `:setlocal noundofile`, for a file larger than `[files]
hash_limit_mib` (whose contents are not hashed), or for a history larger than 256 MiB;
`--clean` neither reads nor writes them.

## Repeating {#repeating} {#single-repeat}

#### `.` {#.}

Repeats the last change, `[count]` times if given; a count replaces the count of the change.
Inserted text is repeated too. A Visual-mode change is repeated on the same amount of text
from the cursor.

#### `q{register}` {#q} {#recording}

Records typed keys into a register (`a`-`z`, `0`-`9`, `"`; `A`-`Z` append) until `q` is
typed again. Keys are recorded as typed, before [mappings](#mapping) apply.

#### `@{register}` {#@}

Runs the keys of a register `[count]` times. `@@` runs the last register again, and `@:` the
last command line. A command that fails stops the rest of the keys, and `CTRL-C` interrupts
them; "Interrupted" is shown, and the changes made so far stay as one undo step. Macros run
in slices, so the screen stays up to date while a long one runs.
