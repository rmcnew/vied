# Visual mode {#visual-mode} {#visual.md} {#Visual} {#visual.txt}

Visual mode selects text; a motion moves one end of the selection, and an operator then acts
on it.

| Key | Meaning |
|-----|---------|
| {#v} `v` | starts characterwise Visual mode, or switches to it |
| {#V} `V` | starts linewise Visual mode |
| {#CTRL-V} `CTRL-V` | starts blockwise Visual mode |
| {#gv} `gv` | selects the previous selection again; in Visual mode, exchanges it with the current one |
| {#v_<Esc>} `<Esc>` `CTRL-C` | ends Visual mode |
| {#v_o} `o` | goes to the other end of the selection |
| {#v_O} `O` | in a block, goes to the other corner on the same line |
| {#v_:} `:` | starts a command line with the range `'<,'>` |

The marks `'<` and `'>` keep the last selection.

## Operators on the selection {#visual-operators}

| Keys | Meaning |
|------|---------|
| {#v_d} `d` `x` `<Del>` | deletes the selection |
| {#v_D} `D` {#v_X} `X` | deletes the selected lines; in a block, `D` deletes to the end of each line and `X` the block |
| {#v_y} `y` | yanks the selection |
| {#v_Y} `Y` | yanks the selected lines; in a block, the block |
| {#v_c} `c` `s` | changes the selection |
| {#v_C} `C` {#v_S} `S` {#v_R} `R` | change the selected lines; `C` in a block changes to the end of each line |
| {#v_r} `r{char}` | replaces every selected character with `{char}` |
| {#v_J} `J` `gJ` | joins the selected lines |
| {#v_p} `p` `P` | replaces the selection with a register; `P` leaves the unnamed register as it was |
| {#v_~} `~` `u` `U` | switches case, makes lowercase, makes uppercase |
| {#v_>} `>` `<` | shifts the lines, `[count]` times |
| {#v_=} `=` `g?` `gq` `gw` `g~` `gu` `gU` | the operators of [operator](#) on the selection |
| {#v_iw} `iw` `ap` ... | extends the selection by a [text object](#text-objects) |

## Block selections {#blockwise-operators} {#visual-block}

A block is defined in display columns. A tab that straddles an edge of the block is split into
spaces, short lines are padded where the command needs it, and no command splits a multi-byte
or wide character.

| Keys | Meaning |
|------|---------|
| {#v_b_I} `I` | inserts text before the block in every line, once Insert mode ends |
| {#v_b_A} `A` | appends text after the block in every line; short lines are padded |
| {#v_b_c} `c` | changes the block in every line |
| {#v_b_C} `C` {#v_b_D} `D` | change or delete from the block to the end of every line |
| {#v_b_$} `$` | extends the block to the end of every line |
| {#v_b_r} `r{char}` | replaces every character of the block |
| {#v_b_d} `d` `y` `~` `>` `<` | act on the block |
