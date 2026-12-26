# Changing text {#changing} {#change.md} {#change.txt}

## Operators {#operator}

An operator acts on the text a motion moves over or a text object selects:
`["x][count]{operator}[count]{motion}`. The counts multiply. Doubling an operator (`dd`,
`g~~`, `gUU`) acts on `[count]` lines. In Visual mode an operator acts on the selection.

| Operator | Meaning |
|----------|---------|
| {#d} `d` | delete |
| {#c} `c` | change: delete, then start Insert mode |
| {#y} `y` | yank (copy) into a register |
| {#<} `<` | shift lines left by ['shiftwidth'](#), rounded with ['shiftround'](#) |
| {#>} `>` | shift lines right |
| {#=} `=` | indent lines: each line gets the indent of the line above the lines |
| {#g~} `g~` | switch case |
| {#gu} `gu` | make lowercase |
| {#gU} `gU` | make uppercase |
| {#g?} `g?` | ROT13 |
| {#gq} `gq` | format lines to ['textwidth'](#) (when it is 0, the window width less one, at most 79), leaving the cursor on the last line |
| {#gw} `gw` | format lines and keep the cursor where it was |

The commands that delete, change, or yank put the text in registers as [registers](#)
describes. `cw` on a non-blank changes to the end of the word, as `ce` would.

## Deleting {#deleting}

| Key | Deletes |
|-----|---------|
| {#x} `x` `<Del>` | `[count]` characters under and after the cursor |
| {#X} `X` | `[count]` characters before the cursor |
| {#dd} `dd` | `[count]` lines |
| {#D} `D` | to the end of the line, and `[count] - 1` more lines |
| {#J} `J` | joins `[count]` lines (at least two), putting a space between them and removing leading white space; two spaces after `.`, `?`, and `!` with ['joinspaces'](#) |
| {#gJ} `gJ` | joins lines without inserting or removing spaces |

## Changing {#changing-text}

| Key | Changes |
|-----|---------|
| {#cc} `cc` {#S} `S` | `[count]` lines, keeping the indent with ['autoindent'](#) |
| {#C} `C` | to the end of the line, and `[count] - 1` more lines |
| {#s} `s` | `[count]` characters |
| {#r} `r{char}` | replaces `[count]` characters with `{char}`; `r<CR>` replaces them with a line break |
| {#~} `~` | switches the case of `[count]` characters and moves right |
| {#CTRL-A} `CTRL-A` | adds `[count]` to the number at or after the cursor, in the formats of ['nrformats'](#) |
| {#CTRL-X} `CTRL-X` | subtracts `[count]` |
| {#&} `&` | repeats the last `:s` on the line, without its flags ([:&](#)) |
| {#g&} `g&` | repeats the last `:s` with its flags on every line ([:&&](#)) |

## Copying and moving {#copy-move}

| Key | Meaning |
|-----|---------|
| {#yy} `yy` {#Y} `Y` | yanks `[count]` lines |
| {#p} `p` | puts the text of a register after the cursor, `[count]` times |
| {#P} `P` | puts it before the cursor |
| {#gp} `gp` `gP` | as `p` and `P`, leaving the cursor just after the new text |
| {#]p} `]p` `[p` `[P` | as `p` and `P`, adjusting the indent to the current line |

A command that would make more than 256 MiB of text, such as `999999999p`, fails with
"E1240: Resulting text too long" and changes nothing.

## Registers {#registers} {#register} {#quote}

`"{register}` before a command names the register it uses.

| Register | Contents |
|----------|----------|
| {#quote_quote} `""` | the unnamed register: the last delete or yank, which `p` puts without a name |
| {#quote0} `"0` | the last yank |
| {#quote_number} {#quote1} `"1`-`"9` | deletes of a line or more, and those made with `%`, `(`, `)`, `` ` ``, `/`, `?`, `n`, `N`, `*`, `#`, `{`, and `}`; each shifts the others down |
| {#quote_-} {#quote-} `"-` | deletes within a line |
| {#quote_alpha} {#quotea} `"a`-`"z` | named registers; `"A`-`"Z` append to them |
| {#quote_.} {#quote.} `".` | the last inserted text (read-only) |
| {#quote_:} {#quote:} `":` | the last command line (read-only) |
| {#quote_%} {#quote%} `"%` | the current file name (read-only) |
| {#quote_#} {#quote#} `"#` | the alternate file name (read-only) |
| {#quote_/} {#quote/} `"/` | the last search pattern (read-only) |
| {#quote_+} {#quote+} `"+` | the system clipboard |
| {#quotestar} {#quote_star} `"*` | the primary selection (the clipboard where there is none) |
| {#quote__} {#quote_} `"_` | the black hole: what goes in is dropped |

Text keeps whether it was yanked characterwise, linewise, or blockwise, and is put the same
way.

With ['clipboard'](#) set to `unnamed` or `unnamedplus`, deletes and yanks also go to `"*` or
`"+`, and `p` without a name reads it. A command that reads the clipboard waits for its text,
at most 100 ms; then the last text guru wrote there is used, with a message. Inside an SSH
session, or where no clipboard can be reached, guru writes to the clipboard with the
terminal's OSC 52 sequence.

#### `:reg[isters] [arg]` {#:registers} {#:reg} {#:display} {#:di}

`:reg[isters]` and `:di[splay]` list the registers that are not empty, or those named in
`[arg]`, with their type (`c`, `l`, or `b`).

## Ex commands that change text {#ex-edit-index}

`[range]` is a [cmdline-ranges](#) range; the current line by default.

#### `:[range]d[elete] [x] [count]` {#:delete} {#:d}

Deletes the lines, into register `x` if given. With `[count]`, deletes `[count]` lines from
the last line of `[range]`.

#### `:[range]y[ank] [x] [count]` {#:yank} {#:y}

Yanks the lines into register `x`, or the unnamed register.

#### `:[line]pu[t][!] [x]` {#:put} {#:pu}

Puts the text of register `x` linewise below `[line]`, or above it with `!`. `:0put` puts
above the first line.

#### `:[range]m[ove] {address}` {#:move} {#:m} {#E134}

Moves the lines below `{address}`. Moving lines into themselves is "E134: Cannot move a range
of lines into itself".

#### `:[range]co[py] {address}` {#:copy} {#:co} {#:t}

`:co[py]` and `:t` copy the lines below `{address}`.

#### `:[range]j[oin][!] [count]` {#:join} {#:j}

Joins the lines, as `J` does, or as `gJ` with `!`. Without a range, joins the current line and
the next; with `[count]`, `[count]` lines from the last line of `[range]`.

#### `:[range]> [count]` {#:>} {#:<}

`:>` and `:<` shift the lines by ['shiftwidth'](#), once for each `>` or `<` typed (`:>>>`).

#### `:[range]ret[ab][!] [new_tabstop]` {#:retab} {#:ret}

Changes white space containing tabs to match `[new_tabstop]`, then sets ['tabstop'](#) to it;
with ['expandtab'](#), tabs become spaces. With `!`, runs of spaces become tabs where they can.

#### `:[range]le[ft] [indent]` {#:left} {#:le}

Left-aligns the lines, with an indent of `[indent]` columns (0 by default).

#### `:[range]ri[ght] [width]` {#:right} {#:ri}

Right-aligns the lines to `[width]` columns, ['textwidth'](#) by default (80 when it is 0).

#### `:[range]ce[nter] [width]` {#:center} {#:ce}

Centers the lines in `[width]` columns, as `:right` counts them.
