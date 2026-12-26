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

### Kept between sessions {#state-file} {#viminfo} {#shada} {#state.json}

guru keeps in `$XDG_STATE_HOME/guru/state.json` (`~/.local/state/guru/state.json` when
`XDG_STATE_HOME` is not set), a private JSON file of mode 0600:

- the `:` and search histories, the newest ['history'](#) entries of each;
- the registers `a`–`z`, `0`–`9`, and `-`, each of at most 50 lines and 10 KiB (and a block
  at most 10240 columns wide), as Neovim's default 'shada' keeps them; never the clipboard registers `+` and `*`, and never text
  yanked or deleted from a file on the persistence skip list. With `[persist] registers =
  false` in the configuration no register is kept, and those that earlier sessions kept are
  removed from the file. {#persist-registers}
- the global marks `A`–`Z`, and where guru exited: `'0` the last time, `'1` the time before,
  up to `'9` ([mark-motions](#)). A global mark deleted with [:delmarks](#) stays deleted in
  later sessions, unless it is set again; as in Vim, an exit mark `'0`–`'9` deleted with
  `:delmarks` comes back in the next session;
- the jump list of the window that is current at exit, at most 100 jumps;
- for each of the last 100 files edited: its marks `a`–`z`, its change list (at most 100
  places), and where the cursor was when it was left (`'"`);
- the picker's recent files ([picker-recent](#)) and the trust decisions ([:Trust](#)).

Nothing is kept of a file on the persistence skip list ([recovery-skip](#)): no marks,
position, jumps, or registers taken from it, and no history typed while it was edited.

When a file is opened, the cursor goes to where it was when the file was last left, if that
line is still in the file, as the autocommand of Vim's `defaults.vim` does; not in a commit
message (a file type with `commit` in its name), and not when a `+{command}` argument, a mark,
a jump, or an earlier visit in this session says where the cursor goes. Every window opened at
startup (`-o`, `-O`, `-p`) goes to its file's last position. {#restore-cursor} {#last-position-jump}

guru reads the file in the background when it starts, so what is set before it has been read
wins: lines typed before come after the saved ones, a register already set keeps its text,
and a file already read gets its last position only if the cursor has not moved since. A file
that a global mark or a jump names, and that has no buffer, gets an unlisted one
([unlisted-buffer](#)), read when the mark or jump is used.

guru writes the file when it exits. Several guru instances can run at once: on exit each reads
the file again and merges it with what it has by time. A line counts at the time it was last
used; a register, mark, jump, or file's record that the session changed counts at the time of
the exit, and one it left as it was read keeps the time it had. The newest of each is kept,
within the limits above. An instance waits at most two seconds for another one that is
writing the file; after that it does not save.

`--clean` neither reads nor writes the file.

A file written by a newer guru is left untouched, and the state of the session is not saved.
A file that cannot be parsed, or that is larger than 64 MiB, is moved to
`state.json.corrupt-{seconds}`, with a number added if that name is taken, and a new one is
started. Both are reported when guru starts.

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
numbers and messages where guru has the same error, as in "E492: Not an editor command".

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
