# Insert and Replace modes {#insert.txt} {#insert.md} {#Insert-mode} {#Insert}

## Entering Insert mode {#inserting} {#insert}

| Key | Inserts |
|-----|---------|
| {#i} `i` `<Insert>` | before the cursor |
| {#a} `a` | after the cursor |
| {#I} `I` | before the first non-blank character of the line |
| {#gI} `gI` | in column 1 |
| {#A} `A` | at the end of the line |
| {#o} `o` | in a new line below, `[count]` times |
| {#O} `O` | in a new line above |
| {#gi} `gi` | where Insert mode was last left (the [`'^`](#'^) mark) |
| {#R} `R` | in Replace mode: typed characters replace those under the cursor |

With `[count]`, the inserted text is repeated `[count]` times when Insert mode ends. One
Insert session is one undo step, unless [`CTRL-G u`](#i_CTRL-G_u) splits it. In Replace mode,
`<BS>` puts back the characters that were replaced.

A paste from the terminal (bracketed paste) is inserted as typed text, as one undo step,
without mappings and without automatic indentation or wrapping.

## Keys in Insert mode {#ins-special-keys}

| Key | Meaning |
|-----|---------|
| {#i_<Esc>} `<Esc>` `CTRL-[` | ends Insert mode; the cursor moves left |
| {#i_CTRL-C} `CTRL-C` | ends Insert mode without repeating a `[count]` |
| {#i_<CR>} `<CR>` `CTRL-M` `CTRL-J` | starts a new line, with the indent of ['autoindent'](#) |
| {#i_<Tab>} `<Tab>` `CTRL-I` | inserts a tab, or spaces with ['expandtab'](#) and ['softtabstop'](#) |
| {#i_<BS>} `<BS>` `CTRL-H` | deletes the character before the cursor, across indent, line breaks, and the start of the insert as ['backspace'](#) allows |
| {#i_<Del>} `<Del>` | deletes the character under the cursor |
| {#i_CTRL-W} `CTRL-W` | deletes the word before the cursor |
| {#i_CTRL-U} `CTRL-U` | deletes the text entered before the cursor in the line, then the indent |
| {#i_CTRL-T} `CTRL-T` | adds one ['shiftwidth'](#) of indent |
| {#i_CTRL-D} `CTRL-D` | removes one 'shiftwidth' of indent; {#i_0_CTRL-D} `0 CTRL-D` removes all of it |
| {#i_CTRL-R} `CTRL-R {register}` | inserts the text of a register as if typed |
| {#i_CTRL-R_CTRL-R} `CTRL-R CTRL-R {register}` | inserts it literally; `CTRL-R CTRL-O` too |
| {#i_CTRL-A} `CTRL-A` | inserts the text inserted last |
| {#i_CTRL-@} `CTRL-@` | inserts the text inserted last and ends Insert mode |
| {#i_CTRL-E} `CTRL-E` | inserts the character below the cursor |
| {#i_CTRL-Y} `CTRL-Y` | inserts the character above the cursor |
| {#i_CTRL-V} `CTRL-V {char}` | inserts `{char}` literally, also a control character; {#i_CTRL-V_digit} `CTRL-V` followed by up to three decimal digits, `o` and up to three octal digits, `x` and up to two hex digits, `u` and up to four, or `U` and up to eight, inserts that character |
| {#i_CTRL-Q} `CTRL-Q` | the same as `CTRL-V` |
| {#i_CTRL-O} `CTRL-O` | runs one Normal-mode command, then returns to Insert mode |
| {#i_CTRL-G_u} `CTRL-G u` | starts a new undo step |
| {#i_CTRL-G_j} `CTRL-G j` | moves down to the column where inserting started |
| {#i_CTRL-G_k} `CTRL-G k` | moves up to that column |
| {#i_<Left>} `<Left>` `<Right>` `<Up>` `<Down>` `<Home>` `<End>` | move the cursor and start a new undo step |
| {#i_<PageUp>} `<PageUp>` `<PageDown>` | scroll a page |

## Completion {#ins-completion}

| Key | Meaning |
|-----|---------|
| {#i_CTRL-N} `CTRL-N` | completes the word before the cursor with the next matching keyword in the buffer, shown in a menu |
| {#i_CTRL-P} `CTRL-P` | the same, searching backward |
| {#i_CTRL-X} `CTRL-X` | starts a completion submode |
| {#i_CTRL-X_CTRL-F} `CTRL-X CTRL-F` | completes a file name, relative to the current directory |
| {#i_CTRL-X_CTRL-N} `CTRL-X CTRL-N` `CTRL-X CTRL-P` | complete keywords, as `CTRL-N` and `CTRL-P` do |

While the menu is shown, `CTRL-N` and `CTRL-P` select the next and previous match, {#popupmenu-keys}
`CTRL-E` goes back to the text typed, and `CTRL-Y` accepts the selected match. Typing another
key accepts it and goes on.

## Automatic indent and wrapping {#auto-format}

With ['autoindent'](#), a new line gets the indent of the line before it; an indent left
unused when Insert mode ends is removed. With ['textwidth'](#), or ['wrapmargin'](#) when
'textwidth' is 0, a line is broken at white space when typing goes past that width.
