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
