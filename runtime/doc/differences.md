# Differences from Vim {#vied-differences} {#differences.md} {#vi_diff.txt}

vied follows Vim's documentation where it can. This page lists where it does something else
on purpose, and the Vim features it does not have.

## Patterns and substitution {#diff-patterns}

- Patterns are Perl regular expressions: the part of Perl's syntax that fancy-regex supports
  with Perl's meaning. Vim's dialect, its "magic" modes, and constructs whose meaning differs
  between the two are errors. See [perl-patterns](#) and [perl-rejected](#).
- `^` and `$` match at every line, as in Vim; `(?-m)` makes them match only at the start and
  end of the buffer. `\n` does not match after the last line of the buffer, which has no line
  break there; in Vim it does.
- The replacement string of `:s` uses `$1`, `${name}`, `$0`, and `$$`, not `\1`, `&`, `~`,
  and `\n`; a reference to a group the pattern does not have is an error, never an empty
  string. See [replacement-table](#).
- A line break typed into a replacement string with `CTRL-V CTRL-J` splits the line; a
  carriage return stays a carriage return. In Vim, `\r` and a typed carriage return split the
  line.
- A match of `:s` may reach at most `[search] lookahead_mib` (64 MiB) past the end of its
  range ([:s-lookahead](#)).
- `:sort l` sorts byte for byte, as `:sort` does: vied does not sort by locale.

## Configuration {#diff-config}

- The configuration file is TOML ([vied-config](#)), not a vimrc. There is no Vimscript: no
  `:let`, no expressions, no `=` register, no `<expr>` mappings, and no `:source`.
- ['hidden'](#) and ['autoread'](#) are on by default, as in Neovim, and ['history'](#) is
  10000. ['undofile'](#) is on and ['modeline'](#) off by default; both are reserved
  ([options-reserved](#)).
- Some options keep their value for a later feature and change nothing yet; they are marked
  *Reserved* in [option-list](#).
- ['fileformat'](#) `mac` is accepted, and a buffer with it is written with LF line endings.

## Files, recovery, and undo {#diff-files}

- There are no swap files. Recovery data is a snapshot plus a journal of edits, kept in the
  state directory, written from the first change, and only for buffers with a file name. See
  [recovery](#).
- A file whose first 8 KiB contain a NUL byte is opened with ['binary'](#) set, and a message
  says so.
- A buffer emptied by editing is written as an empty file. Vim writes a single line break
  when one empty line is left.
- The undo message gives the age of a change in seconds. Vim shows the time of day for
  changes older than 100 seconds.
- Text yanked or deleted in a file on the persistence skip list is not copied to the system
  clipboard by `clipboard=unnamed` or `unnamedplus` ([recovery-skip](#)).
- A command that would make more than 256 MiB of text, such as `999999999p`, fails with
  "E1240: Resulting text too long" and changes nothing.
- Keys typed while a file is read wait until it has been read. `CTRL-C` drops them but does
  not stop the reading, and the buffer cannot be changed until its file has been read.
- `:wq` does not quit if the text was changed while the file was being written; the change is
  kept and an error says why.
- `:edit` and the other commands that take a file name do not take a `+{command}` argument:
  one is an error. A file name that starts with `+` is written `./+name`, as in Vim.

## Editing {#diff-editing}

- [`=`](#) gives each line the indent of the line above the lines, as ['autoindent'](#)
  would. Vim uses C indenting when 'equalprg' and 'indentexpr' are empty.
- There is no Select mode and there is no folding.

## Mappings {#diff-mappings}

- `<buffer>`, `<expr>`, and `<script>` are not supported, and `<Cmd>` has no special meaning.
  There is no `:lmap` and there are no abbreviations.
- A `<nowait>` mapping is used as soon as the keys typed match it, whichever mappings were
  made before it, as Vim's help describes ([map-nowait](#)). Vim also lets keys that arrive
  together decide, so a fast typist or a paste can get a longer mapping there.
- A mapping can name an action of vied's own instead of keys ([config-mappings](#)); `:map`
  lists it as `<Action:name>`, and `remap` does not apply to it.
- `:Config reload` with an error in the file removes the mappings that the file made.
- With the kitty keyboard protocol, a mapping of `<C-i>`, `<C-m>`, or `<C-[>` also applies to
  `<Tab>`, `<CR>`, or `<Esc>` when that key has no mapping of its own; in Vim it applies to
  `<C-i>`, `<C-m>`, or `<C-[>` alone ([map-keys-fails](#)).
- ['maxmapdepth'](#) may be 0, which stops every mapping that would be expanded.
- vied has default mappings of its own, `<Leader>e` and `<Leader>E` for the file tree and
  `<Leader>f`, `<Leader>b`, `<Leader>r`, `<Leader>/`, and `<Leader>:` for the picker
  ([<Leader>](#)); Vim has none with `<Leader>`.

## Windows {#diff-windows}

- When ['laststatus'](#) gives status lines back and a row of windows along the bottom is one
  line high, the row takes one line for all its windows from a window above. Vim takes a line
  for each window of the row and leaves the extra lines unused.
- When there is no line to spare for such a status line, both give [E36](#). Vim then leaves
  the window at the bottom without a status line; vied shows the status line, and the window
  has no line of text until there is room.

- The file tree's window is a panel: `:q` in the last window beside it closes the tab page
  or quits, and windows made the same size leave its width alone ([file-tree](#)).
- The picker ([picker](#)) is vied's own; it covers the windows while it is open, and keys
  typed in it are never mapped.

## The screen {#diff-screen}

- The status line shows a fixed set of components, chosen and ordered in the configuration
  ([config-statusline](#)); there is no 'statusline' option and no 'ruler' option, and the
  mode is shown in the status line as well as on the command line.
- Highlighting comes from tree-sitter grammars and themes in TOML files
  ([syntax](#)), not from Vim syntax files and color schemes; there is no `:syntax` and no
  `:highlight`. Highlighting stops at files over the limits of [config-syntax](#).
- The sign column shows marks; Vim shows no marks there.
- In list mode without a `tab:` item in ['listchars'](#), a tab shows as `^I` followed by
  blanks to the tab's width. Vim shows `^I` alone, two columns wide.
- The title is "{file} {+} ({directory}) - vied", and whatever 'titlelen' says it is never
  wider than 256 columns.
- A mouse click in another window in Insert mode ends Insert mode; in Vim, Insert mode goes
  on in that window. The right and middle buttons do nothing.

## Command line and messages {#diff-cmdline}

- The command line is one screen line; a longer command scrolls sideways.
- When a command gives two errors, the last one is shown; `:messages` lists both. Errors too
  long for the command line are all shown in the output view.
- Instead of the hit-enter and more prompts, listings and long messages open a view at the
  bottom of the screen that scrolls both ways ([hit-enter](#)). A note too wide for the
  command line is cut at its end; Vim cuts it in the middle, or a file message at its start.
- Errors do not repeat the command line after the message.
- `:normal` nests at most 100 deep.
- `:hide {command}` is not supported; `:hide` alone closes the window.
- `:append` is recognized but not supported ([:append](#)).
- The histories are kept between sessions in a JSON file, not a viminfo file, and there is no
  'viminfo' option and no `:wviminfo` or `:rviminfo` ([state-file](#)). Lines typed while a
  file on the persistence skip list is edited are not kept, even when they are used again
  in another buffer.
- A search pattern recalled into the other prompt (`/` into `?`) gets its separator escaped
  after an escaped backslash too: `/a\\?b` becomes `?a\\\?b`. Vim leaves that `?` as it is,
  which ends the pattern.

## Shell commands {#diff-shell}

- `%` and `#` in a shell command are inserted quoted for the shell, so that a file name with
  spaces or shell characters stays one word and runs nothing ([:!](#)). Vim inserts them as
  they are.
- ['shell'](#) starts as `$SHELL`, but `:set shell&` sets it to `/bin/sh`. Without `$SHELL`
  it is `/bin/sh`; in Vim it is `sh`.
- A command whose output vied reads (a [filter](#), [`:r !`](#:r!), [`:w !`](#:w_c)) runs
  with its input and output connected to vied, not to temporary files, and its output has a
  size limit. It runs in a process group of its own: `CTRL-C`, or output past the limit,
  kills it and every process it started at once.
- Shell commands cannot run inside [`:global`](#) or [`:normal`](#).
- `.` after [`!`](#) starts the same command line again, without the filter typed after it.
- A count before [`K`](#) is used only as the manual section of `man`; Vim filters lines with
  other programs.
- `{Visual}K` is not supported.
- SIGQUIT is ignored while a shell command has the terminal; otherwise it ends vied as SIGTERM
  does, keeping recovery data.
- SIGTERM or SIGHUP while a shell command has the terminal, or while vied waits for the key
  after it, ends vied at once and kills the command.

## Help {#diff-help}

- `:help` shows vied's own pages, written in Markdown with tags ([help-pages](#)), not Vim's.
