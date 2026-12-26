# Diff mode {#diff-mode} {#diff.md} {#diff.txt} {#vimdiff}

Diff mode shows two, three, or four buffers side by side and marks how they differ. Lines are
aligned across the windows: where one buffer has lines the others lack, the others show
filler lines in their place, and unchanged lines far from any change are collapsed into one
summary line. Commands move between the changes and copy them from one buffer to another.

The buffers in diff mode belong to a tab page: each tab page can compare its own buffers.

## Starting diff mode {#start-vimdiff}

#### `guru -d {file1} {file2} [{file3} [{file4}]]` {#-d}

Opens each file in a window of its own, side by side (stacked with `-o`), and puts every
window in diff mode. `-d` takes two to four files. A count, as in `-o1` or `-O1`, opens that
many windows, as in Vim, and only their buffers are compared.

#### `:difft[his]` {#:diffthis} {#:difft}

Puts the current window in diff mode: its buffer joins the comparison. With more than four
buffers: {#E96} "E96: Cannot diff more than 4 buffers".

#### `:diffs[plit] {file}` {#:diffsplit} {#:diffs}

Splits the window, edits `{file}` in the new window, and puts both windows in diff mode. The
new window is side by side with the old one with 'diffopt' `vertical` or after
[`:vertical`](#), and above or below it otherwise.

#### `:diffo[ff][!]` {#:diffoff} {#:diffo}

Ends diff mode in the current window, or with `!` in every window of the tab page. The options
diff mode set are given back the values they had: 'diff', 'scrollbind', 'cursorbind', and
'wrap'. A buffer leaves the comparison when no window shows it in diff mode any more.

#### `:diffu[pdate][!]` {#:diffupdate} {#:diffu}

Compares the buffers again. With `!`, first checks whether their files were changed by others,
as [`:checktime`](#) does.

The comparison follows changes on its own: it is made again in the background shortly after
the buffers change, and at once when a command needs it, such as `]c` or `do`.

## What is shown {#diff-highlights}

Putting a window in diff mode sets 'diff', 'scrollbind', and 'cursorbind' in it, and 'nowrap'
unless 'diffopt' has `followwrap`. The lines are highlighted with these groups
([highlight-groups](#)):

| Group | Lines |
|-------|-------|
| `DiffAdd` | A line no other buffer has |
| `DiffChange` | A line that differs from another buffer's |
| `DiffText` | The text that differs within a changed line ('diffopt' `inline`) |
| `DiffDelete` | Filler lines, shown as `-`, where other buffers have lines this one lacks |
| `Folded` | The summary line of collapsed unchanged lines |

With 'scrollbind' and 'cursorbind', scrolling a window or moving its cursor moves the other
windows of the comparison to the corresponding lines.

### Collapsed lines {#diff-folds}

Unchanged lines more than 'diffopt' `context` lines (6 by default) away from a change are
collapsed into one line: `+-- 12 lines: ` followed by the first of them. A buffer that is the
same as all the others is collapsed entirely. The regions are the same in all the windows of
the comparison, and these commands expand and collapse them:

| Keys | Action |
|------|--------|
| `zo`, `zO`, `zv` {#diff-zo} | Expand the region at the cursor |
| `zc`, `zC` {#diff-zc} | Collapse the region at the cursor |
| `za`, `zA` {#diff-za} | Expand it if it is collapsed, collapse it otherwise |
| `zR` {#diff-zR} | Expand every region |
| `zM` {#diff-zM} | Collapse every region again |

Outside a region, or outside diff mode: {#E490} "E490: No fold found". Collapsing the region
the cursor is in puts the cursor on its summary line. `j`, `k`, `+`, and `-` count a collapsed
region as one line and stop on its summary line; a command that moves the cursor into a
collapsed region, such as a search, expands it, and so do moving along its summary line and
editing its first line. ['hlsearch'](#) highlights matches only in the lines shown.

## Jumping to changes {#jumpto-diffs}

#### `[count]]c` {#]c}

Goes to the start of the `[count]`th next change, in column 0. Fails where no change is below
the cursor. The jump is recorded in the [jump list](#jumplist).

#### `[count][c` {#[c}

Goes to the start of the `[count]`th previous change.

## Copying changes {#copy-diffs}

#### `:[range]diffg[et] [bufspec]` {#:diffget} {#:diffg}

Changes the current buffer to match the other buffer in the changes in `[range]` (the lines
around the cursor by default). `[bufspec]` names the other buffer by its number or a pattern
of its name, as [`:buffer`](#) does; without it, the comparison must have only one other
buffer. The change is one step for [`u`](#).

Without a range, the line above the cursor counts too, so that `:diffget` on the line after
lines the other buffer has and this one lacks gets them; on the last line, the line below
counts instead when nothing changed above.

#### `:[range]diffpu[t] [bufspec]` {#:diffput} {#:diffpu}

Changes the other buffer to match the current one in the changes in `[range]`. Without
`[bufspec]`, the other buffer is the only other one that is ['modifiable'](#).

#### `[count]do` {#do}

`:diffget` without a range ("diff obtain"); `[count]` is the number of the other buffer.

#### `[count]dp` {#dp}

`:diffput` without a range; `[count]` is the number of the other buffer.

The errors:

- {#E99} "E99: Current buffer is not in diff mode"
- {#E100} "E100: No other buffer in diff mode"
- {#E101} "E101: More than two buffers in diff mode, don't know which one to use"
- {#E102} "E102: Can't find buffer \"{N}\"", for a buffer number that does not exist
- {#E103} "E103: Buffer \"{name}\" is not in diff mode"
- {#E793} "E793: No other buffer in diff mode is modifiable", for `:diffput`

## How buffers are compared {#diff-options}

['diffopt'](#) says how. Lines are compared with the histogram algorithm by default, which
places changes as Git does; `algorithm:myers` uses Myers' algorithm. The `i…` items ignore
case, white space, or blank lines when lines are compared, and `inline` says how the changed
text within a line is found: by character (the default) or as one span from the first to the
last difference (`inline:simple`).

## Differences from Vim {#diff-diffmode}

- Lines are compared with the histogram algorithm by default; Vim's default is Myers'
  (`algorithm:myers` gives it). Both are built in, so 'diffexpr' and `diffopt-internal` do not
  apply, and `algorithm:patience`, `algorithm:minimal`, `linematch`, and `inline:word` are not
  accepted.
- `guru -d` takes two to four files; Vim also takes one.
- The collapsed regions are not folds: 'foldmethod', 'foldcolumn', and the other fold commands
  do not exist, the regions belong to the tab page's comparison rather than to each window,
  and a command that moves the cursor into a region expands it.
- 'scrollbind' binds only vertical scrolling ('scrollopt' is always `ver`).
- `:diffpatch` does not exist.
