# Differences from Vim {#guru-differences} {#differences.md} {#vi_diff.txt}

guru follows Vim's documentation where it can. This page lists where it does something else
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
- `:sort l` sorts byte for byte, as `:sort` does: guru does not sort by locale.

## Configuration {#diff-config}

- The configuration file is TOML ([guru-config](#)), not a vimrc. There is no Vimscript: no
  `:let`, no expressions, no `=` register, no `<expr>` mappings, and no `:source`.
- ['hidden'](#) and ['autoread'](#) are on by default, as in Neovim, and ['history'](#) is
  10000. ['undofile'](#) is on by default ([undo-persistence](#)), and ['modeline'](#) off and
  reserved ([options-reserved](#)).
- Some options keep their value for a later feature and change nothing yet; they are marked
  *Reserved* in [option-list](#).
- ['fileformat'](#) `mac` is accepted, and a buffer with it is written with LF line endings.
- A project's `.guru/config.toml` applies over the configuration once the project is trusted
  and the file approved ([project-config](#)); Vim's 'exrc' has no such approval.

## Files, recovery, and undo {#diff-files}

- There are no swap files. Recovery data is a snapshot plus a journal of edits, kept in the
  state directory, written from the first change, and only for buffers with a file name. See
  [recovery](#).
- A file whose first 8 KiB contain a NUL byte is opened with ['binary'](#) set, and a message
  says so.
- A buffer emptied by editing is written as an empty file. Vim writes a single line break
  when one empty line is left.
- A file written by renaming a temporary file over it keeps the original's owner, group, and
  mode (or is written in place when it cannot), but access-control lists and extended
  attributes are not copied ([safe-write](#)).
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
- A mapping can name an action of guru's own instead of keys ([config-mappings](#)); `:map`
  lists it as `<Action:name>`, and `remap` does not apply to it.
- `:Config reload` with an error in the file removes the mappings that the file made.
- With the kitty keyboard protocol, a mapping of `<C-i>`, `<C-m>`, or `<C-[>` also applies to
  `<Tab>`, `<CR>`, or `<Esc>` when that key has no mapping of its own; in Vim it applies to
  `<C-i>`, `<C-m>`, or `<C-[>` alone ([map-keys-fails](#)).
- ['maxmapdepth'](#) may be 0, which stops every mapping that would be expanded.
- guru has default mappings of its own, `<Leader>e` and `<Leader>E` for the file tree,
  `<Leader>f`, `<Leader>b`, `<Leader>r`, `<Leader>/`, and `<Leader>:` for the picker, and
  `<Leader>hp`, `<Leader>hr`, `<Leader>hb`, and `<Leader>hd` for Git, and `<Leader>aa`,
  `<Leader>an`, and `<Leader>ac` for the agent pane ([<Leader>](#)); Vim has none with
  `<Leader>`.

## Windows {#diff-windows}

- When ['laststatus'](#) gives status lines back and a row of windows along the bottom is one
  line high, the row takes one line for all its windows from a window above. Vim takes a line
  for each window of the row and leaves the extra lines unused.
- When there is no line to spare for such a status line, both give [E36](#). Vim then leaves
  the window at the bottom without a status line; guru shows the status line, and the window
  has no line of text until there is room.

- The file tree's window is a panel: `:q` in the last window beside it closes the tab page
  or quits, and windows made the same size leave its width alone ([file-tree](#)).
- The picker ([picker](#)) is guru's own; it covers the windows while it is open, and keys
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
- The title is "{file} {+} ({directory}) - guru", and whatever 'titlelen' says it is never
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
- The histories, registers, marks, and jump and change lists are kept between sessions in a
  JSON file, not a viminfo file, with the limits of Neovim's default 'shada' (`'100,<50,s10`),
  and there is no 'viminfo' option and no `:wviminfo` or `:rviminfo` ([state-file](#)). Lines
  typed while a file on the persistence skip list is edited are not kept, even when they are
  used again in another buffer, and neither is text yanked or deleted from such a file.
- The cursor goes to the file's last position when it is opened, as with the autocommand of
  Vim's `defaults.vim` ([restore-cursor](#)).
- Undo files are kept in `$XDG_STATE_HOME/guru/undo/`, named by a hash of the file's name, and
  are checked against a hash of the file's contents; there is no 'undodir' option and no
  `:wundo` or `:rundo` ([undo-persistence](#)).
- A search pattern recalled into the other prompt (`/` into `?`) gets its separator escaped
  after an escaped backslash too: `/a\\?b` becomes `?a\\\?b`. Vim leaves that `?` as it is,
  which ends the pattern.

## Shell commands {#diff-shell}

- `%` and `#` in a shell command are inserted quoted for the shell, so that a file name with
  spaces or shell characters stays one word and runs nothing ([:!](#)). Vim inserts them as
  they are.
- ['shell'](#) starts as `$SHELL`, but `:set shell&` sets it to `/bin/sh`. Without `$SHELL`
  it is `/bin/sh`; in Vim it is `sh`.
- A command whose output guru reads (a [filter](#), [`:r !`](#:r!), [`:w !`](#:w_c)) runs
  with its input and output connected to guru, not to temporary files, and its output has a
  size limit. It runs in a process group of its own: `CTRL-C`, or output past the limit,
  kills it and every process it started at once.
- With a remote working directory, shell commands run on that machine with `sh -c`, not
  with ['shell'](#), and `:shell` starts the remote login shell ([remote-cwd](#)). There,
  `CTRL-C` kills the command's own process, not the processes it started.
- `.` after [`!`](#) starts the same command line again, without the filter typed after it.
- A count before [`K`](#) is used only as the manual section of `man`; Vim filters lines with
  other programs.
- `{Visual}K` is not supported.
- SIGQUIT is ignored while a shell command has the terminal; otherwise it ends guru as SIGTERM
  does, keeping recovery data.
- SIGTERM or SIGHUP while a shell command has the terminal, or while guru waits for the key
  after it, ends guru at once and kills the command.

## Quickfix and jobs {#diff-quickfix} {#diff-jobs}

- [`:grep`](#) and [`:make`](#) run in the background. guru goes on taking keys while they
  run, shows their output in the quickfix window, and fills the list as the output comes;
  `CTRL-C` in that window or [`:Job stop`](#:Job-stop) stops them ([quickfix-jobs](#)). In
  Vim they take the terminal until they end.
- When the command ends with entries, guru goes to the first one only if no key was typed
  since the command was given, so that it does not move the cursor from under you; otherwise
  it says how many entries there are. Vim goes to the first entry when the command ends. Both
  stay where they are after `:grep!` and `:make!`. Inside [`:global`](#), [`:normal`](#),
  and [`:cdo`](#), guru waits for the command, as Vim does, and so do typed keys.
- Error formats are Perl patterns with named groups, set in the `[grep]` and `[make]`
  sections of the configuration ([error-formats](#)). There is no 'errorformat' or
  'grepformat' option and no `%f`-style format; a message on several lines uses a
  continuation pattern.
- ['grepprg'](#) is `rg --vimgrep --smart-case` by default, and with that default guru runs
  `grep -rnIH` where `rg` is not installed. 'grepprg' and ['makeprg'](#) are global options.
  There is no 'shellpipe' or 'makeef': guru reads the output itself, and keeps it in the
  job's buffer ([:Job-view](#)).
- The output of `:grep` and `:make` has a size limit, and the command runs in a process group
  of its own, which stopping it kills. Error formats read only the first 64 KiB of a line, so
  that a match in a huge line, such as minified code, never holds up the editor; the job's
  buffer keeps the whole line. Vim reads all of it.
- [`:cdo`](#) and the commands like it stop at an entry whose file could not be read (too
  large, a directory, or not readable), and say why. Vim runs the command in the empty
  buffer; in guru, a command there that writes with `!` could replace a file too large to
  read with nothing.

## Language servers {#diff-lsp}

- guru is a client of the Language Server Protocol ([lsp](#)); Vim has none built in. In a
  buffer with a running server, [`K`](#lsp-K), [`gd`](#lsp-gd), and [`gD`](#lsp-gD) ask the
  server instead of using 'keywordprg' or searching, and `gr` starts the keys `grn`, `grr`,
  `gra`, `gri`, and `grt` (as in Neovim), so Vim's `gr` (virtual replace of one character)
  waits for the next key there. `]d`, `[d`, `CTRL-W d`, `gO`, and `CTRL-S` in Insert mode are
  added too. Elsewhere all these keys keep Vim's meaning.
- `CTRL-X CTRL-O` completes from the server, not from 'omnifunc'.
- With a server that formats ranges, `gq` and `=` format with it where 'formatprg' and
  'equalprg' are empty.
- Language servers start only in a trusted project ([project-trust](#)).

## Diff mode {#diff-vimdiff}

- See [diff-diffmode](#): the histogram algorithm by default, `guru -d` with two to four
  files, and collapsed regions that are not folds.

## Help {#diff-help}

- `:help` shows guru's own pages, written in Markdown with tags ([help-pages](#)), not Vim's.
