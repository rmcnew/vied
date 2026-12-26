# Options {#options} {#options.md} {#options.txt} {#option}

Options change how guru behaves. Each has a type, a default, and a scope, shown on the line
under its name below. Set them with [`:set`](#) while editing, or in the `[editor]` table of
the configuration file ([config-editor](#)), which sets their global values.

## Setting options {#set-option} {#:set-args}

#### `:se[t]` {#:set} {#:se}

Shows the options whose values differ from their defaults, in columns.

#### `:se[t] all` {#:set-all}

Shows every option.

#### `:se[t] {option}?` {#:set-?}

Shows the value of `{option}`.

#### `:se[t] {option}` {#:set-show}

Switches a boolean option on; shows the value of any other option.

#### `:se[t] no{option}` {#:set-no}

Switches a boolean option off.

#### `:se[t] {option}!` `:se[t] inv{option}` {#:set-!} {#:set-inv}

Switches a boolean option the other way.

#### `:se[t] {option}&` `:se[t] {option}&vim` {#:set&} {#:set-default} {#:set&vim}

Sets `{option}` to its default value. `:set all&` sets every option to its default.

#### `:se[t] {option}<` {#:set<}

For a global option with a local value ([global-local](#)), removes the local value, so
that the global value applies again. For a local option, sets the local value to the global
one.

#### `:se[t] {option}={value}` `:se[t] {option}:{value}` {#:set=}

Sets `{option}` to `{value}`. A number may be decimal, `0x` hexadecimal, or `0` octal. A
backslash before a space or a backslash puts that character in the value.

#### `:se[t] {option}+={value}` {#:set+=}

Adds `{value}` to a number, appends it to a string, or adds it as an item of a list or as
flags of a flag list, unless it is there already.

#### `:se[t] {option}^={value}` {#:set^=}

Multiplies a number by `{value}`, or puts `{value}` in front of a string or as the first
item of a list.

#### `:se[t] {option}-={value}` {#:set-=}

Subtracts `{value}` from a number, or removes it from a string, a list, or a flag list.

One `:set` may take several arguments, separated by spaces: `:set ts=4 sw=4 et`. It stops at
the first argument that fails, after carrying out the ones before it. The errors are those of
Vim: {#E518} "E518: Unknown option", {#E474} "E474: Invalid argument", and {#E521} "E521:
Number required after =".

#### `:setl[ocal] ...` {#:setlocal} {#:setl}

Like `:set`, but sets only the value local to the current buffer or window. A global option
has no local value; `:setlocal` sets its global value.

#### `:setg[lobal] ...` {#:setglobal} {#:setg}

Like `:set`, but sets only the global value: the value new buffers and windows start with,
and the value of a global-local option where no local value is set.

## Local options {#local-options} {#global-local}

An option is global, local to a buffer, or local to a window. `:set` on a local option sets
both its local value and its global value. Some options are global with a local value that
overrides it ("global or local to buffer", "global or local to window"): `:set` sets the
global value and removes the local one, and `:setlocal` sets the local one.

The `[editor]` table of the configuration file and `:Config reload` set options as `:set`
does.

## Options not used yet {#options-reserved}

Options marked *Reserved* keep a value for a feature that is still to come, so that a
configuration file can set them now. Setting one changes nothing else.

## Option list {#option-list} {#option-summary}

### autoindent {#'autoindent'} {#'ai'} {#'noautoindent'} {#'noai'}
boolean (default on), local to buffer

A new line started with `<CR>` in Insert mode, or with `o` or `O`, gets the indent of the
line it was started from. If nothing but `<Esc>` or `<CR>` is typed on the line, the indent
is removed again.

### autoread {#'autoread'} {#'ar'} {#'noautoread'} {#'noar'}
boolean (default on), global or local to buffer

When a file has been changed outside guru and its buffer has no changes, the file is read
again without asking. See [timestamp](#).

### backspace {#'backspace'} {#'bs'}
string list (default `indent,eol,start`), global

What `<BS>`, `CTRL-W`, and `CTRL-U` in Insert mode may delete.

| Item | Allows |
|------|--------|
| `indent` | deleting over the indent that ['autoindent'](#) inserted |
| `eol` | joining a line to the one above it |
| `start` | deleting before the start of the insert; `CTRL-W` and `CTRL-U` stop once there |
| `nostop` | as `start`, without stopping at the start of the insert |

### binary {#'binary'} {#'bin'} {#'nobinary'} {#'nobin'}
boolean (default off), local to buffer

Edits the file byte for byte, as the `-b` argument and `++bin` do (see
[binary-files](#)). Setting it sets ['textwidth'](#) and ['wrapmargin'](#) to 0 and
switches ['expandtab'](#) off.

### clipboard {#'clipboard'} {#'cb'}
string list (default empty), global

With `unnamed`, deletes and yanks also go to the `"*` register and `p` without a register
name reads it; with `unnamedplus`, the same with `"+`. With both, yanks go to both and `+`
is read. See [quote+](#).

### commentstring {#'commentstring'} {#'cms'}
string (default `/* %s */`), local to buffer

A comment, with `%s` where the text goes. Setting ['filetype'](#) sets it to the language's
comment (see [config-languages](#)).

### cursorbind {#'cursorbind'} {#'crb'} {#'nocursorbind'} {#'nocrb'}
boolean (default off), local to window

When the cursor moves in a window that has it set, the cursor of every other window of the
tab page that has it set moves to the same line and column; in diff mode, to the
corresponding line (see [diff-mode](#)).

### cursorline {#'cursorline'} {#'cul'} {#'nocursorline'} {#'nocul'}
boolean (default off), local to window

Highlights the line of the cursor with `CursorLine`, and its number with `CursorLineNr`
(see [highlight-groups](#)).

### diagnostictext {#'diagnostictext'} {#'dgt'} {#'nodiagnostictext'} {#'nodgt'}
boolean (default off), local to window

Shows the most serious diagnostic of each line after its text, in the color of its sign,
where there is room (see [lsp-diagnostics](#)). Not in Vim.

### diff {#'diff'} {#'nodiff'}
boolean (default off), local to window

The window is in diff mode: its buffer is compared with the buffers of the other windows of
the tab page that have it set (see [diff-mode](#)). `:diffthis` and `:diffoff` set and clear
it, with ['scrollbind'](#), ['cursorbind'](#), and ['wrap'](#).

### diffopt {#'diffopt'} {#'dip'}
string list (default `internal,filler,closeoff,algorithm:histogram`), global

Options for diff mode (see [diff-mode](#)), any of:

| Item | Effect |
|------|--------|
| `filler` | Filler lines keep corresponding lines side by side |
| `context:{n}` | Unchanged lines kept around a change; more are collapsed (default 6) |
| `iblank` | Ignore changes in which every line is blank |
| `icase` | Ignore changes in case |
| `iwhite` | Ignore changes in the amount of white space, and white space at line ends |
| `iwhiteall` | Ignore all white space |
| `iwhiteeol` | Ignore white space at the end of lines |
| `horizontal` | `:diffsplit` splits horizontally (the default) |
| `vertical` | `:diffsplit` splits vertically |
| `closeoff` | Closing the last window but one in diff mode ends diff mode in the other |
| `hiddenoff` | A buffer that becomes hidden leaves diff mode |
| `followwrap` | Diff mode leaves ['wrap'](#) as it is |
| `internal` | Use the internal diff, the only one guru has |
| `indent-heuristic` | Place a change where the indentation suggests it belongs |
| `algorithm:{name}` | `histogram` or `myers` |
| `inline:{kind}` | `char` (each changed run of characters), `simple` (from the first change in a line to the last), or `none` |

The default uses the histogram algorithm, where Vim's uses Myers; without `inline:`, changes
within lines are shown as with `inline:char`. guru refuses Vim's `patience` and `minimal`
algorithms, `linematch:`, `foldcolumn:`, and `inline:word`.

### display {#'display'} {#'dy'}
string list (default empty), global

Reserved: `lastline`, `truncate`, and `uhex`, as in Vim.

### endofline {#'endofline'} {#'eol'} {#'noendofline'} {#'noeol'}
boolean (default on), local to buffer

Whether the file ends with a line break. guru sets it when it reads a file; with
['fixendofline'](#) on, a line break is written at the end whatever its value. See
[editing.md](#editing-files).

### equalalways {#'equalalways'} {#'ea'} {#'noequalalways'} {#'noea'}
boolean (default on), global

Makes the windows the same size after a window is split or closed. Switching it on makes
them the same size at once.

### equalprg {#'equalprg'} {#'ep'}
string (default empty), global or local to buffer

The program that [`=`](#) runs lines through, as [`:{range}!`](#:range!) does; empty uses
guru's own indenting.

### expandtab {#'expandtab'} {#'et'} {#'noexpandtab'} {#'noet'}
boolean (default off), local to buffer

Inserts spaces for a `<Tab>` typed in Insert mode, and for the indent that `>`, `<`, and
`CTRL-T` make. `CTRL-V <Tab>` inserts a real tab. [`:retab`](#) converts existing tabs.

### fileencoding {#'fileencoding'} {#'fenc'}
string (default empty), local to buffer

The encoding the file is written in, set when the file is read: `utf-8`, `latin1`,
`utf-16`, `utf-16le`, or another name that `++enc` accepts (see [encoding](#)). Empty means
the encoding the file was read in. Writing with a name guru does not know fails with
"E213: Cannot convert", and writing a character the encoding cannot hold fails with
[E513](#).

### fileformat {#'fileformat'} {#'ff'}
string (default `unix`), local to buffer

The line ending the file is written with: `unix` (LF) or `dos` (CRLF); set when the file is
read. `mac` is accepted, and a buffer with it is written with LF.

### fileformats {#'fileformats'} {#'ffs'}
string list (default `unix,dos`), global

Reserved: the line endings tried when a file is read. guru reads a file as `dos` when every
line ends in CRLF, else as `unix`.

### filetype {#'filetype'} {#'ft'}
string (default empty), local to buffer

The buffer's file type, set when its file is read (see [filetype](#)). Setting it gives the
buffer the language's grammar for highlighting and its defaults for indenting and comments;
an empty value is plain text. It has no global value: `:setglobal filetype` changes nothing.

### fixendofline {#'fixendofline'} {#'fixeol'} {#'nofixendofline'} {#'nofixeol'}
boolean (default on), local to buffer

Writes a line break after the last line even when the file had none (['endofline'](#)
off). Not used with ['binary'](#).

### formatprg {#'formatprg'} {#'fp'}
string (default empty), global or local to buffer

The program that [`gq`](#) runs lines through, as [`:{range}!`](#:range!) does, before the
cursor goes to the last line it filtered; empty uses guru's own formatting. [`gw`](#) always
uses guru's own.

### gdefault {#'gdefault'} {#'gd'} {#'nogdefault'} {#'nogd'}
boolean (default off), global

Makes [`:s`](#:substitute) replace every match in a line, as with the `g` flag; the `g` flag
then replaces only the first.

### grepprg {#'grepprg'} {#'gp'}
string (default `rg --vimgrep --smart-case`), global

The program [`:grep`](#) runs, through ['shell'](#); `$*` stands for the arguments, which
otherwise go at the end. With the default, guru runs `grep -rnIH` where `rg` is not installed.
The configuration can set it in `[grep] program` ([config-grep](#)).

### helpheight {#'helpheight'} {#'hh'}
number (default `20`), global

The least height of a window that [`:help`](#) opens; 0 sets none. A window that is not as
high is made higher if there is room.

### hidden {#'hidden'} {#'hid'} {#'nohidden'} {#'nohid'}
boolean (default on), global

A buffer that is no longer shown in a window stays loaded, changes and all. When it is off,
leaving a buffer with changes needs `!`, which discards them, or fails with [E37](#).

### history {#'history'} {#'hi'}
number (default `10000`), global

How many command-line and search history entries are kept (at most 10000), also between
sessions. See [cmdline-history](#) and [state-file](#).

### hlsearch {#'hlsearch'} {#'hls'} {#'nohlsearch'} {#'nohls'}
boolean (default on), global

Highlights the matches of the last search pattern. [`:nohlsearch`](#) hides the highlighting
until the next search; setting the option shows it again.

### ignorecase {#'ignorecase'} {#'ic'} {#'noignorecase'} {#'noic'}
boolean (default off), global

Search patterns ignore case. A pattern can override it with `(?i)` or `(?-i)`. See
[/ignorecase](#).

### incsearch {#'incsearch'} {#'is'} {#'noincsearch'} {#'nois'}
boolean (default on), global

Shows where the pattern matches while it is typed after `/` or `?`.

### iskeyword {#'iskeyword'} {#'isk'}
string list (default `@,48-57,_,192-255`), local to buffer

The characters that make up a word for `w`, `*`, `iw`, and the like. Items are character
codes (`48`), ranges (`48-57`), single characters (`_`), and `@` for the letters; `^` before
an item excludes it. Characters above 255 are word characters unless they are punctuation or
white space.

### joinspaces {#'joinspaces'} {#'js'} {#'nojoinspaces'} {#'nojs'}
boolean (default on), global

[`J`](#) and [`gq`](#) put two spaces, not one, after a `.`, `?`, or `!` at the end of a
joined line.

### keywordprg {#'keywordprg'} {#'kp'}
string (default `man`), global or local to buffer

The program that [`K`](#) runs with the word under the cursor, handing it the terminal. For
`man` and `man -s`, a count typed before `K` is the manual section. A value that starts with
`:` is an ex command, run with the word as its argument, so `:help` looks the word up in this
help; an empty value does the same.

### laststatus {#'laststatus'} {#'ls'}
number (default `2`), global

When the last window has a status line: 0 never, 1 when there are two windows or more, 2
always. Without its status line, a window at the bottom can be one line high. When the
status line comes back and such a window has no line to spare, it takes one from the nearest
window above it that has one; if none has, [E36](#) is given.

### list {#'list'} {#'nolist'}
boolean (default off), local to window

List mode: tabs, spaces, and line ends show as ['listchars'](#) says, and
[`:print`](#) shows lines as [`:list`](#) does. Without a `tab:` item in 'listchars', a tab
shows as `^I` followed by blanks to its width ([guru-differences](#)), and the cursor on a
tab is at its start.

### listchars {#'listchars'} {#'lcs'}
string list (default `tab:> ,trail:-,nbsp:+`), global or local to window

The characters shown in list mode (['list'](#)), as `{item}:{characters}` items. Each
character is a printable one that takes one column. The groups they are drawn with are in
[highlight-groups](#).

| Item | Shown |
|------|-------|
| `eol:c` | after the end of each line |
| `tab:xy` | for a tab: `x`, then `y` to fill its width |
| `tab:xyz` | for a tab: `z` last, `x` first if there is room, and `y` between |
| `space:c` | for every space |
| `multispace:c...` | for runs of two or more spaces, the characters in turn |
| `lead:c` | for spaces before the first non-blank, instead of `space` |
| `leadmultispace:c...` | for those spaces, the characters in turn |
| `trail:c` | for spaces at the end of a line, instead of the others |
| `nbsp:c` | for a non-breaking space |
| `extends:c` | at the right edge, when ['wrap'](#) is off and the line goes on |
| `precedes:c` | at the left edge, when 'wrap' is off and the line starts before it |

`conceal:c` is accepted and not used.

### makeprg {#'makeprg'} {#'mp'}
string (default `make`), global

The program [`:make`](#) runs, through ['shell'](#); `$*` stands for the arguments, which
otherwise go at the end. The configuration can set it in `[make] program`
([config-make](#)).

### matchpairs {#'matchpairs'} {#'mps'}
string list (default `(:),{:},[:]`), local to buffer

The pairs of characters that [`%`](#) jumps between, each written as two characters with a
`:` between them.

### maxmapdepth {#'maxmapdepth'} {#'mmd'}
number (default `1000`), global

How many times mappings may be expanded before a key is used; past it, [E223](#) stops
the expansion.

### modeline {#'modeline'} {#'ml'} {#'nomodeline'} {#'noml'}
boolean (default off), local to buffer

Reserved: reading option settings from lines of a file.

### modifiable {#'modifiable'} {#'ma'} {#'nomodifiable'} {#'noma'}
boolean (default on), local to buffer

The buffer can be changed. When it is off, every command that would change the text fails
with {#E21} "E21: Cannot make changes, 'modifiable' is off". Help buffers have it off.

### mouse {#'mouse'}
flag list (default `nvi`), global

The modes in which guru uses the mouse (see [mouse-using](#)): `n` Normal, `v` Visual, `i`
Insert and Replace, `c` Command-line, `r` the prompt that continues after a listing, `h` all
of them while the current buffer is help, and `a` all of them. In the other modes, and with
an empty value, the terminal keeps the mouse for selecting and copying text. guru does
nothing with the mouse in Command-line mode, at a prompt, in output that waits for a key, or
in the [picker](#), so the terminal keeps it there too, whatever the value: `c` and `r` are
accepted, as in Vim, and change nothing.

### nrformats {#'nrformats'} {#'nf'}
string list (default `bin,octal,hex`), local to buffer

The numbers that [`CTRL-A`](#) and [`CTRL-X`](#) recognize besides decimal ones: `bin`
(`0b1010`), `octal` (`017`), `hex` (`0x1f`), and `alpha` (single letters). With `unsigned`,
decimal numbers have no sign; with `blank`, a `-` is a sign only after a blank or at the
start of the line.

### number {#'number'} {#'nu'} {#'nonumber'} {#'nonu'}
boolean (default off), local to window

Shows each line's number at its left, and makes [`:print`](#) show lines with their numbers,
as [`:number`](#) does. The column is wide enough for the largest number and a space, and at
least ['numberwidth'](#) wide. With ['relativenumber'](#), the cursor's line shows its
number at the left of the column and the other lines their distance from it.

### numberwidth {#'numberwidth'} {#'nuw'}
number (default `4`), local to window

The least width of the line-number column, with the space after the numbers: 1 to 20.

### readonly {#'readonly'} {#'ro'} {#'noreadonly'} {#'noro'}
boolean (default off), local to buffer

Writing the buffer needs `!`. Set by the `-R` argument and for files guru may not write.
Changing a buffer with it set shows {#W10} "W10: Warning: Changing a readonly file".

### relativenumber {#'relativenumber'} {#'rnu'} {#'norelativenumber'} {#'nornu'}
boolean (default off), local to window

Shows at the left of each line its distance from the cursor's line, which shows 0, so that
counts for `j` and `k` can be read off. With ['number'](#), see there. Without it, the column
is as wide as the window's height needs.

### report {#'report'}
number (default `2`), global

Commands that change, delete, or yank more lines than this report how many.

### scroll {#'scroll'} {#'scr'}
number (default `0`), local to window

How many lines [`CTRL-D`](#) and [`CTRL-U`](#) scroll; 0 means half the window. A count
given to `CTRL-D` or `CTRL-U` sets it.

### scrollbind {#'scrollbind'} {#'scb'} {#'noscrollbind'} {#'noscb'}
boolean (default off), local to window

When a window that has it set scrolls up or down, every other window of the tab page that
has it set scrolls by as many lines; in diff mode, the windows show corresponding lines (see
[diff-mode](#)). guru binds only vertical scrolling, as with Vim's 'scrollopt' `ver`.

### scrolloff {#'scrolloff'} {#'so'}
number (default `5`), global or local to window

The least number of lines kept above and below the cursor. Over half the window's height,
the cursor line stays in the middle.

### shell {#'shell'} {#'sh'}
string (default `/bin/sh`), global

The shell that runs [`:!`](#), [filters](#filter), [`:r !`](#:r!), [`:w !`](#:w_c), and
[`K`](#), as `{shell} -c {command}`; [`:shell`](#) starts it alone. When guru starts, it is
set to `$SHELL`, unless the configuration sets it. A command whose output guru reads runs as
`({command}) 2>&1`, so its error output is part of its output.

### shiftround {#'shiftround'} {#'sr'} {#'noshiftround'} {#'nosr'}
boolean (default off), global

[`>`](#) and [`<`](#) round the indent to a multiple of ['shiftwidth'](#).

### shiftwidth {#'shiftwidth'} {#'sw'}
number (default `8`), local to buffer

The columns of one step of indent for `>`, `<`, `CTRL-T`, and `CTRL-D`; 0 means
['tabstop'](#).

### showcmd {#'showcmd'} {#'sc'} {#'noshowcmd'} {#'nosc'}
boolean (default on), global

Shows at the right of the last line the keys of a command being typed, and keys that wait
for a longer mapping. In Visual mode it shows the size of the selection: the characters of a
selection within a line, with its bytes after a `-` when they differ (`2-6`); the lines of a
selection over several lines or a linewise one; and for a block its lines and columns
(`3x4`).

### showmode {#'showmode'} {#'smd'} {#'noshowmode'} {#'nosmd'}
boolean (default on), global

Shows the mode, such as `-- INSERT --`, in the last line.

### showtabline {#'showtabline'} {#'stal'}
number (default `1`), global

When the line with the tab page labels is shown: 0 never, 1 when there are two tab pages or
more, 2 always.

### sidescroll {#'sidescroll'} {#'ss'}
number (default `0`), global

Reserved: the columns scrolled at a time when the cursor leaves the screen sideways.

### sidescrolloff {#'sidescrolloff'} {#'siso'}
number (default `0`), global or local to window

The least number of columns kept left and right of the cursor when ['wrap'](#) is off.

### signcolumn {#'signcolumn'} {#'scl'}
string (default `auto`), local to window

When to show the sign column, two columns at the left of the window: `yes` always, `no`
never, `auto` when the buffer has signs, and `number` in the line-number column, or as
`auto` when there is none. The signs are the [marks](#mark-motions) on each line, at most
two, lowercase ones first.

### smartcase {#'smartcase'} {#'scs'} {#'nosmartcase'} {#'noscs'}
boolean (default off), global

With ['ignorecase'](#), a pattern that contains an uppercase letter matches case. Used for
typed patterns, not for those of `*` and `#`.

### softtabstop {#'softtabstop'} {#'sts'}
number (default `0`), local to buffer

The columns a `<Tab>` or `<BS>` counts for in Insert mode, using a mix of tabs and spaces;
0 switches it off, and a negative value means ['shiftwidth'](#).

### splitbelow {#'splitbelow'} {#'sb'} {#'nosplitbelow'} {#'nosb'}
boolean (default off), global

Puts the new window of a horizontal split below the current one.

### splitright {#'splitright'} {#'spr'} {#'nosplitright'} {#'nospr'}
boolean (default off), global

Puts the new window of a vertical split right of the current one.

### startofline {#'startofline'} {#'sol'} {#'nostartofline'} {#'nosol'}
boolean (default on), global

Commands that move to another line, such as `G`, `gg`, `CTRL-D`, and `CTRL-F`, put the cursor
on the first non-blank of the line. When it is off, they keep its column.

### synmaxcol {#'synmaxcol'} {#'smc'}
number (default `3000`), local to buffer

Syntax highlighting stops this many bytes into a line; the rest of the line shows as plain
text. 0 sets no limit. See [syntax](#).

### tabstop {#'tabstop'} {#'ts'}
number (default `8`), local to buffer

The columns a tab in the file counts for.

### textwidth {#'textwidth'} {#'tw'}
number (default `0`), local to buffer

The longest a line may get while text is inserted: a longer line is broken at a blank. It
is also the width for [`gq`](#); 0 switches the wrapping off. See [auto-format](#).

### timeout {#'timeout'} {#'to'} {#'notimeout'} {#'noto'}
boolean (default on), global

Stops waiting for the rest of a mapped key sequence after ['timeoutlen'](#). When it is off,
guru waits until the keys decide the mapping.

### timeoutlen {#'timeoutlen'} {#'tm'}
number (default `1000`), global

The milliseconds to wait for the rest of a mapped key sequence.

### title {#'title'} {#'notitle'}
boolean (default off), global

Sets the terminal window's title to the file name, a `+` when the buffer has changes, the
file's directory, and "guru": `main.rs + (~/src) - guru`. Control characters, and the
characters that the screen shows in hex (such as the bidirectional controls), are left out,
and the title is cut to ['titlelen'](#). The title the terminal had is put back when guru
exits.

### titlelen {#'titlelen'}
number (default `85`), global

The widest the title may be, in percent of the screen's columns; a longer title has `...` in
place of its middle. 0 sets no limit, though guru never writes a title wider than 256
columns.

### ttimeoutlen {#'ttimeoutlen'} {#'ttm'}
number (default `50`), global

Reserved: the milliseconds to wait for the rest of a key code sequence.

### undofile {#'undofile'} {#'udf'} {#'noundofile'} {#'noudf'}
boolean (default on), local to buffer

Keeps the undo tree in a file when the buffer is written, and brings it back when the file is
read again; never for files on the persistence skip list. See [undo-persistence](#).

### undolevels {#'undolevels'} {#'ul'}
number (default `1000`), global or local to buffer

How many changes can be undone; -1 keeps none. See [undo](#).

### updatecount {#'updatecount'} {#'uc'}
number (default `200`), global

Reserved: the characters typed before recovery data is written. The recovery journal is
written as changes are made; see [recovery](#).

### updatetime {#'updatetime'} {#'ut'}
number (default `4000`), global

Reserved: the idle milliseconds before recovery data is written.

### whichwrap {#'whichwrap'} {#'ww'}
string list (default `b,s`), global

The keys that move to the previous or next line at the start or end of a line: `b` for
`<BS>` and `s` for `<Space>` in Normal and Visual mode, `h` and `l`, `<` and `>` for
`<Left>` and `<Right>` in Normal and Visual mode, `~` for `~`, and `[` and `]` for `<Left>`
and `<Right>` in Insert mode.

### wildmenu {#'wildmenu'} {#'wmnu'} {#'nowildmenu'} {#'nowmnu'}
boolean (default on), global

Shows the candidates of command-line completion in a menu above the command line. See
[cmdline-completion](#).

### winheight {#'winheight'} {#'wh'}
number (default `1`), global

The least height of the current window. A window that becomes current and is not as high is
made higher, taking lines from the windows below it and then above it, as far as there is
room; so is the current window when the option is set. [`CTRL-W =`](#CTRL-W_=) and
['equalalways'](#) keep this height for it. A window split off with a height asked for, as
by `:5split`, keeps that height. Set it to 999 to make the current window as high as it can
be, leaving the others one line each.

### winwidth {#'winwidth'} {#'wiw'}
number (default `20`), global

The least width of the current window, as ['winheight'](#) for its height: a window that
becomes current, or the current window when the option is set, is made wider if it is
narrower, as far as there is room, and a window split off with a width asked for keeps it.

### wrap {#'wrap'} {#'nowrap'}
boolean (default on), local to window

Lines longer than the window continue on the next screen line. When it is off, the window
scrolls sideways to show the cursor.

### wrapmargin {#'wrapmargin'} {#'wm'}
number (default `0`), local to buffer

When ['textwidth'](#) is 0, inserted text is broken this many columns from the right edge of
the window.

### wrapscan {#'wrapscan'} {#'ws'} {#'nowrapscan'} {#'nows'}
boolean (default on), global

Searches go on from the other end of the buffer when they reach one.
