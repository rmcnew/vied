# The file tree and the picker {#browse} {#browse.md}

The file tree shows the files of the working directory in a window at the left of the
screen. The picker finds files, buffers, lines, commands, and help tags by a fuzzy query.
Both are guru's own: Vim has neither (its netrw plugin is different).

# The file tree {#file-tree}

## Showing the tree {#:Tree} {#:Tree-toggle}

`:Tree`, `:Tree toggle`, or `<Leader>e` opens the tree in a window 30 columns wide along the
left edge of the tab page, and puts the cursor in it. The same command closes it. The tree
is shown in every tab page or in none: a tab page you enter, or one you open, opens or
closes its tree to match. Closing the tree's window with `:close` or `CTRL-W c` closes the
tree everywhere too.

Each tab page has a tree of its own, rooted, when it is first opened, at the tab page's
working directory (`:tcd`), or the global one (`:cd`); `-`, `C`, and `:Tree reveal` change
the root. When windows are made the same size ('equalalways', `CTRL-W =`), the
tree's window keeps its width, as a window with Vim's 'winfixwidth' does; `CTRL-W <`,
`CTRL-W >`, and the mouse still change it.

`:q` in the last window beside the tree closes the tab page, or quits guru if it is the
only one, as if the tree were not there.

#### `:Tree reveal` {#:Tree-reveal}

`:Tree reveal`, or `<Leader>E`, shows the current window's file in the tree: it opens the
tree, expands the directories on the way to the file, and puts the cursor on the file. A
file outside the tree's root makes its directory the root. In the tree's window, it reveals
the file of the window the tree was entered from.

## What the tree shows {#tree-lines}

The first line is the root directory. Below it come the root's directories, marked `▸` when
collapsed and `▾` when expanded and ending in `/`, then its files; each level is indented by
two columns more. Entries are sorted by name without regard to case, directories first. A
symbolic link to a directory is shown as a directory.

Directories are listed when they are first expanded, in the background, and show
`(listing...)` until then. A directory that cannot be listed shows why, after a `!`. A
directory shows at most 50,000 entries. While a local directory is shown expanded, guru
watches it, and the tree follows changes made by other programs; `R` lists the expanded
directories again, for files elsewhere (remote environments are not watched).

Hidden entries, those whose names start with a `.`, are not shown until `H` is pressed.
Entries that `.gitignore` files ignore are not shown until `I` is pressed, and are then
dimmed. Each directory's `.gitignore` applies to the entries below it, as in Git: the
nearest `.gitignore` with a rule that matches an entry decides, a rule starting with `!`
takes an entry back, and the entries of an ignored directory are ignored too. Only the
`.gitignore` files of the root and the directories below it are read, through the same
environment as the files, so that the rules work wherever the files are.

In a trusted project's Git repository, each changed file has its status letter after its
name, and each directory holding changed files has `•` (`U` when one has conflicts); see
[git-status](#).

The tree is a buffer named `[Tree]`, which cannot be changed ("E21"): motions, searches, and
the mouse work in it as in any buffer.

## Keys in the tree {#tree-keys}

These keys act on the entry under the cursor while nothing else has been typed in Normal
mode: after a count, an operator, or a register, they are Vim's commands again. They come
before mappings of the same keys, as buffer-local mappings come before global ones in Vim.

| Key | Does |
|-----|------|
| `<CR>`, `o` {#tree-o} | Opens the file, or expands or collapses the directory |
| `s` {#tree-s} | Opens the file in a new window above the one it would open in |
| `v` {#tree-v} | Opens the file in a new window beside the one it would open in |
| `t` {#tree-t} | Opens the file in a new tab page |
| `a` {#tree-a} | Creates a file, or a directory if the name ends in `/` |
| `r` {#tree-r} | Renames or moves the entry |
| `d` {#tree-d} | Deletes the entry, after asking |
| `c` {#tree-c} | Remembers the entry, to copy |
| `p` {#tree-p} | Copies the remembered entry here |
| `y` {#tree-y} | Yanks the entry's path |
| `R` {#tree-R} | Lists the expanded directories again |
| `H` {#tree-H} | Shows or hides hidden entries |
| `I` {#tree-I} | Shows or hides ignored entries |
| `-` {#tree--} | Makes the root's parent the root |
| `C` {#tree-C} | Makes the directory under the cursor (or the file's directory) the root |

A file opens in the window the tree was entered from, or else in the first window that does
not show the tree, or else in a new window to the right of it; `s` and `v` split that
window first ('splitbelow' and 'splitright' apply).

`a` and `p` act on the directory under the cursor, or on the file's directory. `a`, `r`, and
`p` ask for a name on the command line: `<CR>` takes it, and `<Esc>` or an empty name drops
it. There is no completion or history there. A name is relative to the directory, or to the
root for `r`, which starts with the entry's path from the root; a name starting with `/` is
absolute. A name with an empty part, `.`, or `..` is refused. The missing directories on the
way to a new name are created, and nothing is ever replaced: a name that is taken is an
error.

`p` copies a directory with everything in it; symbolic links to files are copied as the
files they lead to, and links to directories are left out. When the name is taken in the
directory, `p` asks for another. A directory cannot be copied into itself.

`d` asks before deleting: `n`, `<Esc>`, or `<CR>` keeps the entry, and `y` deletes it, and a
directory with everything in it. A symbolic link is deleted alone, never what it leads to.
If a buffer with changes is open for the file, or for a file in the directory, the question
says so.

`y` yanks the path into the unnamed register, as a yank does, so that 'clipboard' applies.

Open buffers follow what the tree does. A renamed or moved file's buffer takes the new name
and stays the same file: it is written to the new name, without `!`. A deleted file's buffer
is deleted with it, unless it has changes, which it keeps (writing it creates the file
again). After each operation, the directories it changed are listed again, and the cursor
goes to a created, renamed, or copied entry.

## Mappings {#tree-mappings}

`<Leader>e` and `<Leader>E` are guru's default mappings for `:Tree toggle` and
`:Tree reveal`, as the named actions `tree.toggle` and `tree.reveal` (see
[config-mappings](#)). A mapping of the same keys, made with `:map` or in the configuration,
takes their place, and `:Config reload` makes them again with the new leader.

# The picker {#picker} {#fuzzy-finder}

The picker opens over the windows: a box with the query on its first line and the results
below it, the best match first, and beside it, when the screen is at least 60 columns wide,
a preview of the selected result. The top edge shows how many items match and how many
there are, and `...` while items are still coming or being matched. Items are matched in the
background, so the picker stays responsive while a large tree is listed.

## Opening the picker {#:Pick}

`:Pick {source}` opens the picker over a source:

| Source | Picks from | Default mapping |
|--------|------------|-----------------|
| `files` {#:Pick-files} | The files below the working directory | `<Leader>f` |
| `buffers` {#:Pick-buffers} | The buffer list | `<Leader>b` |
| `recent` {#:Pick-recent} | The files opened recently, the newest first | `<Leader>r` |
| `grep` {#:Pick-grep} | The lines that contain the query, in the files below the working directory | `<Leader>/` |
| `commands` {#:Pick-commands} | Ex commands and guru's named actions | `<Leader>:` |
| `help` {#:Pick-help} | Help tags | |
| `quickfix` {#:Pick-quickfix} | The valid entries of the [quickfix list](#quickfix) | |

The named actions `picker.files`, `picker.buffers`, `picker.recent`, `picker.grep`,
`picker.commands`, and `picker.help` open the same pickers from a mapping (see
[config-mappings](#)). A mapping of the same keys takes the place of a default one.

## The query {#picker-query}

Every source but `grep` matches the query fuzzily: the characters of the query appear in
the item in order, not necessarily side by side, and the matched characters are
highlighted. Items with closer matches, and matches at the start of words and path
components, come first. The query ignores case unless it has an uppercase letter.
Words separated by spaces must all match, in any order, and some forms match differently,
as in fzf:

| Word | Matches items |
|------|---------------|
| `'word` | that contain `word` exactly |
| `^word` | that start with `word` |
| `word$` | that end with `word` |
| `!word` | that do not contain `word` |

A `\` before a space makes it part of the word.

## Keys in the picker {#picker-keys}

While the picker is open, typed keys go to it and are never mapped. Mouse clicks and the
wheel do nothing.

| Key | Does |
|-----|------|
| a character | Adds it to the query |
| `<BS>`, `CTRL-H` | Deletes the last character of the query |
| `CTRL-W` | Deletes the last word of the query |
| `CTRL-U` | Deletes the query |
| `<Down>`, `CTRL-N`, `CTRL-J`, `<Tab>` | Selects the next result |
| `<Up>`, `CTRL-P`, `CTRL-K`, `<S-Tab>` | Selects the previous result |
| `<PageDown>`, `CTRL-F` | Selects the result a page down |
| `<PageUp>`, `CTRL-B` | Selects the result a page up |
| `<Home>`, `<End>` | Selects the first or the last result |
| `<CR>` {#picker-CR} | Picks the selected result |
| `CTRL-S` {#picker-CTRL-S} | Picks it, opening it in a new window above |
| `CTRL-V` {#picker-CTRL-V} | Picks it, opening it in a new window beside |
| `CTRL-T` {#picker-CTRL-T} | Picks it, opening it in a new tab page |
| `CTRL-Q` {#picker-CTRL-Q} | Makes every result that matches a new quickfix list |
| `<Esc>`, `CTRL-C` | Closes the picker |

Text pasted goes into the query, its first line only. With no results, `<CR>` does nothing.

Picking a file or a buffer shows it in the current window, as `:e` and `:b` would, or in
the window or tab page that `CTRL-S`, `CTRL-V`, or `CTRL-T` opens ('splitbelow' and
'splitright' apply). From the file tree's window, it opens where a file opened from the tree
does ([tree-keys](#)); from a quickfix, location list, or job window, where an entry opens
([quickfix-CR](#)), and a new window or tab page is made from that window. A line picked
from `grep` puts the cursor on the match, as a jump (`''` goes back). Picking a command puts
`:{command} ` on the command line, to complete and run; picking an action runs it, and
picking a help tag shows it as `:help` does. Picking a quickfix entry goes to it as
[`:cc`](#) does, and makes it the current entry; if another list has become current since
the picker opened, it says so instead.

`CTRL-Q` closes the picker and makes a new quickfix list of every result that matches the
query, best first, up to 100,000, titled with the source and the query (":Pick grep TODO"),
and opens the quickfix window ([quickfix-window](#)) unless the list is empty. A line from
`grep` becomes an entry at the line and column of the match, a file or a buffer an entry
without a line, which goes to the file, and an entry of `quickfix` a copy of the entry.
Commands and help tags are not places in files, so `CTRL-Q` leaves them in the picker.

## Sources {#picker-sources}

#### Files {#picker-files}

On the local machine the files are listed by walking the working directory in parallel.
Hidden files and directories (names starting with `.`) are skipped, and so is what the
`.gitignore` files of the working directory and the directories below it ignore, as with
`rg --files`; symbolic links are not followed. In another environment, guru lists them with
`git ls-files` in a trusted project ([project-trust](#)), else with `rg --files`, or with
`find` where neither works. The list stops at 300,000 files.

#### Recent files {#picker-recent}

A local file is remembered when it is read into a buffer, unless it is on the persistence
skip list, such as a file in `/tmp` ([recovery-skip](#)), or its name is not UTF-8. The 100
newest are kept between sessions in the state file ([state-file](#)), with the command-line
history; `--clean` neither reads nor writes them.

#### Live grep {#picker-grep}

`grep` searches the files below the working directory each time the query changes, and
stops the search before. The query is searched for as text, not as a pattern, ignoring case
unless it has an uppercase letter. Each result is `{file}:{line}: {text}`, with the query
highlighted in the text. guru runs `rg` (ripgrep), which skips hidden files, binary files,
and what `.gitignore` files ignore, or `grep -r` where `rg` is not installed, which skips
binary files, `.git` directories, and devices, FIFOs, and sockets only. The query is passed to them as one argument, never
through a shell, so no query is read as an option or a command. The results stop at 10,000
lines.

#### Buffers, commands, help, and quickfix entries {#picker-items}

`buffers` lists the buffer list in number order, by the names `:ls` shows. `commands` lists
every ex command, then guru's named actions. `help` lists every help tag. `quickfix` lists
the valid entries of the current quickfix list, as the quickfix window shows them; with no
entries it is "E42: No Errors".

## The preview {#picker-preview}

The preview shows the selected file around the line picked, or from its start, highlighted
as its language is, with line numbers; the line picked is marked with `CursorLine`. A file
loaded in a buffer is shown from the buffer, with its changes; other files are read in the
background, at most their first 1 MiB. A binary file shows `binary file`, and a file that
cannot be read shows why. Commands and help tags have no preview.

If the source cannot list its items, the bottom edge of the picker says why.
