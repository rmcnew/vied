# The command line {#cmdline} {#cmdline.md} {#Cmdline-mode} {#Command-line}

`:` starts an ex command, and `/` and `?` start a search. The command line is one row at the
bottom of the screen; a long line scrolls in it.

## Editing the command line {#cmdline-editing} {#ex-edit-keys}

| Key | Meaning |
|-----|---------|
| {#c_<CR>} `<CR>` `CTRL-J` `CTRL-M` | runs the command |
| {#c_<Esc>} `<Esc>` `CTRL-C` `CTRL-[` | abandons it; a typed `<Esc>` in a macro or mapping runs it, as in Vi |
| {#c_<BS>} `<BS>` `CTRL-H` | deletes the character before the cursor; on an empty line, leaves the command line |
| {#c_<Del>} `<Del>` | deletes the character under the cursor, or before it at the end |
| {#c_CTRL-W} `CTRL-W` | deletes the word before the cursor |
| {#c_CTRL-U} `CTRL-U` | deletes everything before the cursor |
| {#c_CTRL-B} `CTRL-B` `<Home>` | to the start of the line |
| {#c_CTRL-E} `CTRL-E` `<End>` | to the end of the line |
| {#c_<Left>} `<Left>` `<Right>` | a character left or right |
| {#c_<S-Left>} `<S-Left>` `<C-Left>` `<S-Right>` `<C-Right>` | a WORD left or right |
| {#c_CTRL-V} `CTRL-V` `CTRL-Q` | inserts the next character literally, or a character by its number as in Insert mode ([i_CTRL-V_digit](#)) |
| {#c_CTRL-R} `CTRL-R {register}` | inserts the text of a register as if typed |
| {#c_CTRL-R_CTRL-R} `CTRL-R CTRL-R {register}` | inserts it literally; `CTRL-R CTRL-O` and `CTRL-R CTRL-P` too |
| {#c_CTRL-R_CTRL-W} `CTRL-R CTRL-W` | inserts the word under the cursor in the buffer |
| {#c_CTRL-R_CTRL-A} `CTRL-R CTRL-A` | inserts the WORD under the cursor |
| {#c_CTRL-R_CTRL-L} `CTRL-R CTRL-L` | inserts the line under the cursor |

Other characters, control characters included, are inserted as typed.

## History {#cmdline-history} {#history}

Command lines and search patterns are kept in histories, ['history'](#) entries each. `/` and
`?` share one. A command line that was not typed (from a mapping or a macro) is not added.

| Key | Meaning |
|-----|---------|
| {#c_<Up>} `<Up>` | recalls the older entry that starts with the text before the cursor |
| {#c_<Down>} `<Down>` | recalls the newer one |
| {#c_<S-Up>} `<S-Up>` `<PageUp>` `CTRL-P` | recalls the older entry, whatever it starts with |
| {#c_<S-Down>} `<S-Down>` `<PageDown>` `CTRL-N` | recalls the newer entry |

#### `:his[tory] [{name}] [{first}][, [{last}]]` {#:history} {#:his}

Lists the history: `cmd` or `:`, `search` or `/`, `all`, and `expr`, `input`, and `debug`,
which are empty. `{first}` and `{last}` select entries by number; negative numbers count from
the newest.

### Kept between sessions {#state-file} {#viminfo} {#state.json}

The histories are kept in `$XDG_STATE_HOME/vied/state.json` (`~/.local/state/vied/state.json`
when `XDG_STATE_HOME` is not set), a private JSON file of mode 0600, with the picker's recent
files ([picker-recent](#)). vied reads it in the
background when it starts, so lines typed before it has been read come after the saved ones,
and writes it when it exits. Several vied instances can run at once: on exit each reads the
file again and merges its entries with the file's by the time each line was last used, so
that the newest ['history'](#) entries of every instance are kept. An instance waits at most
two seconds for another one that is writing the file; after that it does not save.

Lines typed while a file on the persistence skip list is being edited are not saved
([recovery-skip](#)). `--clean` neither reads nor writes the file.

A file written by a newer vied is left untouched, and the history of the session is not
saved. A file that cannot be parsed, or that is larger than 64 MiB, is moved to
`state.json.corrupt-{seconds}`, with a number added if that name is taken, and a new one is
started. Both are reported when vied starts.

## Completion {#cmdline-completion} {#c_<Tab>} {#wildmenu}

`<Tab>` completes the word before the cursor: command names, options and their values after
`:set`, file names, buffer names, registers, help tags after `:help`, and the subcommands of
`:Config` and `:history`. With ['wildmenu'](#) the matches are shown in a menu above the
command line. `<Tab>` and `CTRL-N` go to the next match, `<S-Tab>` and `CTRL-P` to the
previous one, `CTRL-E` goes back to the text typed, and `CTRL-Y` accepts the match. File names
are completed in the background; the result is used only if the command line has not changed
meanwhile.

## Ex command syntax {#cmdline-lines} {#:bar} {#bar-command}

```
:[range]command[!] [arguments] [| next command]
```

A command name may be abbreviated as far as `:help` shows its optional part in brackets
(`:s[ubstitute]`). `|` separates commands, except for those that take it as part of their
argument, such as `:normal`, `:global`, and `:vertical`; for `:help`, see [:help](#). In a
mapping command, `\|` and `<Bar>` stand for a `|` (see [map-bar](#)). Errors use Vim's
numbers and messages where vied has the same error, as in "E492: Not an editor command".

`"` starts a comment where a command takes no argument that could contain it.

## Ranges {#cmdline-ranges} {#[range]} {#:range} {#E16} {#E14}

A range is one or two addresses separated by `,`, or by `;`, which makes the first address
the cursor line before the second is read.

| Address | Line |
|---------|------|
| {#:N} `{number}` | that line |
| {#:.} `.` | the cursor line |
| {#:$} `$` | the last line |
| {#:%} `%` | the whole buffer, `1,$` |
| {#:'} `'{mark}` | the line of the mark; `'<,'>` is the last Visual selection |
| {#:/} `/{pattern}/` | the next line that matches |
| {#:?} `?{pattern}?` | the previous line that matches |
| {#:\\/} `\/` `\?` `\&` | the next or previous line that matches the last search or substitute pattern |
| `+[N]` `-[N]` | an offset: `[N]` lines (1 by default) after or before the address, or the cursor line alone |

`:` in Visual mode starts the command line with `'<,'>`, and `{count}:` with `.,.+{count-1}`.
A range that goes backward asks whether to swap it, as Vim does. `:{N}` alone goes to line
`{N}`. An address beyond the buffer is "E16: Invalid range".

A search address continues with another (`/a//b/` is the next `b` after the next `a`), but an
address ends at anything else that is not `,` or `;`. As in Vim, the characters of a range
between there and the command are ignored: `:2.d` deletes line 2, and `:/a/\/d` and
`:/a/\/,5d` both delete only the next line with an `a`. A mark there is not taken for a
range: `:2'ad` is "E492: Not an editor command".

## Special characters {#cmdline-special} {#:_%} {#:_#}

In file name arguments, `%` stands for the current file name and `#` for the alternate file
name, `#{N}` for the name of buffer `{N}`; `\%` and `\#` are literal. `~/` at the start of a
name is the home directory.
