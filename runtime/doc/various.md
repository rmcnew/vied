# Various commands {#various} {#various.md} {#various.txt}

## Showing lines {#print-lines}

#### `:[range]p[rint] [count]` {#:print} {#:p}

Shows the lines of `[range]` (the current line without one), or `[count]` lines from its
last line, and moves the cursor to the last line shown. With ['number'](#) they are numbered;
with ['list'](#) they are shown as `:list` shows them.

#### `:[range]nu[mber] [count]` `:[range]# [count]` {#:number} {#:nu} {#:#}

Like `:print`, with each line's number in front of it.

#### `:[range]l[ist] [count]` {#:list} {#:l}

Like `:print`, with control characters shown as `^X` and a `$` at the end of each line.

#### `:[range]=` {#:=}

Shows the number of the last line of `[range]`, or of the last line of the buffer without one.

#### `ga` {#ga}

Shows the character under the cursor: in decimal, hexadecimal, and octal, and for each
combining character that follows it.

#### `g8` {#g8}

Shows the bytes of the character under the cursor in UTF-8, in hexadecimal; the bytes of a
combining character follow a `+`.

#### `CTRL-L` {#CTRL-L}

Clears the message line and draws the screen again.

## Marks, jumps, and changes {#mark-commands}

#### `:[range]ma[rk] {a-zA-Z'}` `:[range]k{a-zA-Z'}` {#:mark} {#:ma} {#:k}

Sets a mark at the first non-blank of the last line of `[range]`, or of the current line.
`:kx` needs no space before the name. Other names than letters, `'`, `` ` ``, `[`, `]`, `<`,
and `>` give {#E191} "E191: Argument must be a letter or forward/backward quote".

#### `:marks [{marks}]` {#:marks}

Lists the marks, or those named in `{marks}`, with their line, column, and the text there or
the name of their file. Asking for marks none of which is set gives {#E283} "E283: No marks
matching". See [marks](#).

#### `:delm[arks] {marks}` `:delm[arks]!` {#:delmarks} {#:delm}

Deletes the marks named in `{marks}`, which may hold ranges such as `a-d` and spaces between
names. `:delmarks!` deletes the lowercase marks of the current buffer.

#### `:ju[mps]` {#:jumps} {#:ju}

Lists the window's jump list; `>` marks the current place. See [jumplist](#).

#### `:changes` {#:changes}

Lists the buffer's change list; `>` marks the current place. See [g;](#).

## Messages and information {#messages}

Messages appear on the command line. An error or warning wider than the screen, and any
message of more than one line, is shown whole in the output view at the bottom of the screen
instead {#hit-enter} {#more-prompt}, as are listings such as [`:ls`](#), [`:marks`](#), and
`:messages`. Its lines wrap at the width of the screen, and messages given while it is open
are added below. A note wider than the screen, such as the message about a file read, is
cut to fit, as Vim cuts it with its default 'shortmess'; `:messages` shows it whole.

In the output view:

| Key | Action |
|-----|--------|
| `j`, `<Down>`, `<CR>` | Scroll one line down |
| `k`, `<Up>` | Scroll one line up |
| `<Space>`, `f`, `<PageDown>`, `CTRL-F` | Scroll one page down |
| `b`, `<PageUp>`, `CTRL-B` | Scroll one page up |
| `d`, `CTRL-D` | Scroll half a page down |
| `u`, `CTRL-U` | Scroll half a page up |
| `g`, `G` | Go to the first or the last line |
| `q`, `<Esc>`, `CTRL-C` | Close the view; at the last line `<CR>` and `<Space>` close it too |
| `:` | Close the view and start a command line |

Any other key closes the view and is then used as typed, as at Vim's hit-enter prompt.

#### `:mes[sages]` {#:messages} {#:mes}

Lists the messages shown since vied started, the last 200 at most. `:{count}messages` lists
the last `{count}`; `:messages clear` forgets them.

#### `:ve[rsion]` {#:version} {#:ve}

Shows vied's version and license, then:

- the platform the binary was built for, and whether it is a release build, whose contract
  checks are compiled out, or a debug build, which checks them;
- the languages whose grammars are built in ([syntax](#syntax));
- the configuration file ([vied-config](#vied-config)) and the state directory, which holds
  the state file, undo files, and recovery data (none with `--clean`).

## Running Normal-mode commands {#normal-commands}

#### `:norm[al][!] {commands}` {#:normal} {#:norm}

Runs `{commands}` as if typed in Normal mode, with mappings unless `!` is given. An
incomplete command is ended as `<Esc>` would end it; Insert mode is left at the end. With a
`[range]`, the cursor is put on each line of the range and the commands run there. The rest
of the line is `{commands}`, so `:normal` cannot be followed by `|` and another command.
`:normal` inside commands run by `:normal` nests at most 100 deep.

## Shell commands {#shell-commands}

Shell commands run in the directory of the window (see [:cd](#)). While one runs, the keys
typed wait for it, and vied neither draws nor reads files; after it, vied checks whether
files changed (see [timestamp](#)). A shell command run by [`:global`](#), [`:normal`](#),
or [`:cdo`](#) runs as any other command does there: they wait for it and go on once it has
ended.

#### `:!{cmd}` {#:!} {#:!cmd}

Runs `{cmd}` with ['shell'](#) and its `-c` flag, handing it the terminal. If it fails,
"shell returned N" follows its output. Then "Press ENTER or type command to continue" waits
for a key: `<Enter>`, `<NL>`, `<Space>`, or `CTRL-C` draws the screen again; `b`, `k`, `u`,
`g`, `<Up>`, and `<PageUp>`, which scroll back through Vim's messages, do nothing; and any
other key is also used as a command, so `:` starts a command line at once. Keys typed while
the command ran and that it did not read are dropped.

As in Vim, the prompt reads a key that is already waiting before it waits for one: a key of
a mapping or a macro, or one typed ahead. Inside [`:normal`](#) it reads the next of the keys
of `:normal`, and does not wait when none is left, so `:normal :!make^M^Mx` uses the second
`^M` to answer it and runs `x`. A key typed at the prompt inside [`:global`](#) answers the
prompts after it too, and is used once `:global` has ended. A `CTRL-C` typed at the prompt
also stops the [`:global`](#), [`:normal`](#), or [`:cdo`](#) that ran the command.

In `{cmd}`, `%` stands for the current file name and `#` for the alternate one, with the
modifiers of [cmdline-special](#), each quoted for the shell (see [diff-shell](#)). `!`
stands for the previous command, with E34 when there is none; `\%`, `\#`, and `\!` stand
for the characters themselves.

#### `:!!` {#:!!}

Runs the previous command again, followed by the rest of the line.

#### `:{range}!{filter}` {#:range!} {#filter}

Gives the lines of `{range}` to `{filter}` as its input and replaces them with its output,
even when the filter fails, in one change that `u` undoes; "shell returned N" says that it
failed. As in Vim, this is not an error: a mapping, [`:global`](#), or [`:normal`](#) that
ran the filter goes on. The cursor goes to the first non-blank of the first line, and [`'[`](#'[) and `']`
mark the new lines. The filter runs without the terminal and its error output is
part of its output; `CTRL-C` stops it, and the lines stay as they were. Output that is not
UTF-8 is read as Latin-1. Output over the limit of
[`[shell] output_limit_mib`](#config-shell) fails the filter and leaves the lines unchanged.

#### `!{motion}` {#!}

Types `:`, the range of the lines `{motion}` moves over, and `!` on the command line: `.!`
for one line, `.,.+N!` for more, and `.,$!` up to the last line. Type the filter and
`<Enter>` to run it.

#### `!!` {#!!}

Types the range of `[count]` lines, as `!` does.

#### `{Visual}!` {#v_!}

Types `:'<,'>!` on the command line, for the lines of the selection.

#### `:r[ead] !{cmd}` {#:r!} {#:read!}

Inserts the output of `{cmd}` below the cursor line, or below the line of the range (`:0r !`
inserts above the first line), in one change. The cursor goes to the first non-blank of the
last new line.

#### `:[range]w[rite] !{cmd}` {#:w_c} {#:write_c}

Gives the lines of `[range]`, or of the whole buffer, to `{cmd}` as its input, and shows its
output.

#### `:sh[ell]` {#:shell} {#:sh}

Starts ['shell'](#) with the terminal; vied comes back when the shell exits.

#### `[count]K` {#K}

Runs ['keywordprg'](#) with the identifier under the cursor, handing it the terminal, or
fails with E349 when there is none. For `man`, `[count]` is the manual section.

#### `CTRL-Z` {#CTRL-Z} {#suspend}

Suspends vied and gives the terminal back to the shell that started it; `fg` resumes it,
after which vied draws the screen again and checks whether files changed. Where the shell
has no job control, vied goes on at once.

#### `:st[op][!]` {#:stop} {#:st} {#:sus[pend][!]} {#:suspend} {#:sus}

Suspend vied, as `CTRL-Z` does. `!` is accepted and changes nothing.

## Commands vied does not run {#not-supported}

#### `:a[ppend]` {#:append} {#:a}

Recognized so that `:a` means `:append` as in Vim, and fails with "vied: :append is not
supported"; use `o`, `:put`, or `:normal o` to add lines.
