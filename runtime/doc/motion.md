# Motions {#motion.txt} {#motion.md} {#motions}

A motion moves the cursor; after an operator it says which text the operator acts on (see
[operator](#)). Most motions take a `[count]`. As in Vim, a motion is exclusive, inclusive, or
linewise ([exclusive](#), [inclusive](#), [linewise](#)), and `v`, `V`, and `CTRL-V` after an
operator force another kind ([o_v](#), [o_V](#), [o_CTRL-V](#)). The special cases of Vim's
`:help exclusive-linewise` apply. A motion that fails, such as `l` at the end of a line, stops a
running macro.

Movement works on grapheme clusters and display columns, so a wide character or a tab is one
step, and `j` and `k` keep the column the cursor wants.

#### Exclusive, inclusive, and linewise {#exclusive} {#inclusive} {#linewise} {#exclusive-linewise}

An exclusive motion leaves out the character it ends on, an inclusive one includes it, and a
linewise one acts on whole lines.

| Key | Forces |
|-----|--------|
| {#o_v} `v` | characterwise: exclusive becomes inclusive and inclusive exclusive; linewise becomes exclusive |
| {#o_V} `V` | linewise |
| {#o_CTRL-V} `CTRL-V` | blockwise |

## Left and right {#left-right-motions}

| Key | Moves |
|-----|-------|
| {#h} `h` `<Left>` `CTRL-H` `<BS>` | `[count]` characters left; `<BS>` and `CTRL-H` go on to the previous line as ['whichwrap'](#) allows |
| {#l} `l` `<Right>` `<Space>` | `[count]` characters right; `<Space>` goes on to the next line as 'whichwrap' allows |
| {#0} `0` `<Home>` | to the first character of the line |
| {#^} `^` | to the first non-blank character of the line |
| {#$} `$` `<End>` | to the end of the line; with `[count]`, of the line `[count] - 1` lines down |
| {#g_} `g_` | to the last non-blank character, `[count] - 1` lines down |
| {#bar} `\|` | to display column `[count]` |
| {#f} `f{char}` | to the `[count]`th `{char}` to the right (inclusive) |
| {#F} `F{char}` | to the `[count]`th `{char}` to the left |
| {#t} `t{char}` | till before the `[count]`th `{char}` to the right (inclusive) |
| {#T} `T{char}` | till after the `[count]`th `{char}` to the left |
| {#;} `;` | repeats the last `f`, `F`, `t`, or `T`; a repeated `t` does not stay stuck before the same character |
| {#,} `,` | repeats it in the other direction |

## Up and down {#up-down-motions}

| Key | Moves |
|-----|-------|
| {#j} `j` `<Down>` `CTRL-J` `CTRL-N` | `[count]` lines down (linewise) |
| {#k} `k` `<Up>` `CTRL-P` | `[count]` lines up (linewise) |
| {#+} `+` `<CR>` `CTRL-M` | `[count]` lines down, to the first non-blank character |
| {#-} `-` | `[count]` lines up, to the first non-blank character |
| {#_} `_` | `[count] - 1` lines down, to the first non-blank character |
| {#G} `G` | to line `[count]`, the last line by default; ['startofline'](#) decides the column |
| {#gg} `gg` | to line `[count]`, the first line by default |
| {#N%} `{count}%` | to `{count}` percent of the file |
| {#gj} `gj` `g<Down>` | `[count]` screen lines down, when lines wrap |
| {#gk} `gk` `g<Up>` | `[count]` screen lines up |

## Word motions {#word-motions} {#word} {#WORD}

A word is a run of letters, digits, and the characters of ['iskeyword'](#), or a run of other
non-blank characters; Unicode punctuation, symbols, and CJK characters form classes of their
own, as in Vim. A WORD is a run of non-blank characters. An empty line counts as a word.

| Key | Moves |
|-----|-------|
| {#w} `w` | `[count]` words forward; `cw` changes to the end of the word, and `dw` on the last word of a line stops at its end |
| {#W} `W` | `[count]` WORDS forward |
| {#b} `b` | `[count]` words backward |
| {#B} `B` | `[count]` WORDS backward |
| {#e} `e` | to the end of the `[count]`th word (inclusive) |
| {#E} `E` | to the end of the `[count]`th WORD |
| {#ge} `ge` | backward to the end of the `[count]`th word |
| {#gE} `gE` | backward to the end of the `[count]`th WORD |

## Text objects {#text-objects} {#object-select}

After an operator or in Visual mode, `i` and `a` select a text object: `i` its inside, `a`
with white space or delimiters. `[count]` selects that many, or for brackets and quotes the
`[count]`th enclosing pair.

| Keys | Object |
|------|--------|
| {#iw} `iw` {#aw} `aw` | a word, with the white space after it (or before, at the end of a line) for `aw` |
| {#iW} `iW` {#aW} `aW` | a WORD |
| {#is} `is` {#as} `as` | a sentence |
| {#ip} `ip` {#ap} `ap` | a paragraph; `ap` with the blank lines after it |
| {#i(} `i(` `i)` `ib` {#a(} `a(` `a)` `ab` | a `( )` block |
| {#i[} `i[` `i]` {#a[} `a[` `a]` | a `[ ]` block |
| {#i\{} `i{` `i}` `iB` {#a\{} `a{` `a}` `aB` | a `{ }` block |
| {#i<} `i<` `i>` {#a<} `a<` `a>` | a `< >` block |
| {#it} `it` {#at} `at` | an XML or HTML tag block |
| {#i"} `i"` {#a"} `a"` | a double-quoted string, on the line |
| {#i'} `i'` {#a'} `a'` | a single-quoted string |
| {#i`} ``i` `` {#a`} ``a` `` | a backquoted string |

## Sentences, paragraphs, and sections {#object-motions}

| Key | Moves |
|-----|-------|
| {#(} `(` | `[count]` sentences backward |
| {#)} `)` | `[count]` sentences forward |
| {#\{} `{` | `[count]` paragraphs backward |
| {#\}} `}` | `[count]` paragraphs forward |
| {#[[} `[[` | `[count]` sections backward: to a `{` in the first column |
| {#]]} `]]` | `[count]` sections forward |
| {#[]} `[]` | `[count]` sections backward, to a `}` in the first column |
| {#][} `][` | `[count]` sections forward, to a `}` in the first column |

## Brackets {#various-motions}

| Key | Moves |
|-----|-------|
| {#%} `%` | to the match of the bracket under or after the cursor on the line, as ['matchpairs'](#) pairs them |
| {#[(} `[(` | to the `[count]`th unmatched `(` before the cursor |
| {#[\{} `[{` | to the `[count]`th unmatched `{` before the cursor |
| {#])} `])` | to the `[count]`th unmatched `)` after the cursor |
| {#]\}} `]}` | to the `[count]`th unmatched `}` after the cursor |

## The window {#window-motions}

| Key | Moves |
|-----|-------|
| {#H} `H` | to line `[count]` from the top of the window, kept ['scrolloff'](#) lines from the edge |
| {#M} `M` | to the middle line of the window |
| {#L} `L` | to line `[count]` from the bottom of the window |

## Searching {#search-commands}

`/`, `?`, `n`, `N`, `*`, `#`, `g*`, `g#`, `gd`, and `gD` are motions; see [search-pattern](#).

## Marks {#mark-motions} {#marks} {#E20} {#E78}

| Keys | Meaning |
|------|---------|
| {#m} `m{a-zA-Z}` | sets mark `{a-zA-Z}` at the cursor; lowercase marks belong to the buffer, uppercase marks are global |
| {#m'} ``m'`` ``m` `` | sets the previous context mark |
| {#m[} `m[` `m]` `m<` `m>` | sets the start or end of the last change or of the last Visual selection |
| {#'} `'{mark}` | to the first non-blank character of the mark's line (linewise) |
| {#`} `` `{mark} `` | to the mark's position (exclusive) |
| {#''} `''` ``` `` ``` | to the position before the latest jump |
| {#'[} `'[` `` `[ `` `']` `` `] `` | to the start or end of the last changed or yanked text |
| {#'<} `'<` `` `< `` `'>` `` `> `` | to the start or end of the last Visual selection |
| {#'.} `'.` `` `. `` | to where the last change was made |
| {#'^} `'^` `` `^ `` | to where Insert mode was last left |
| {#'quote} `'"` `` `" `` | to where the cursor was when the file was last left in an earlier session |
| {#'0} `'0` to `'9` `` `0 `` | to where guru last exited (`'0`), the time before (`'1`), up to `'9`: global marks that earlier sessions left ([state-file](#)) |

Marks move with the text as it is edited; a lowercase mark on a deleted line is removed.
Lowercase and uppercase marks, `'"`, and `'0` to `'9` are kept between sessions
([state-file](#)).
`'{A-Z0-9}` and `` `{A-Z0-9} `` go to the mark's buffer when it is another one, as `CTRL-^` would:
the buffer left must be hidden or have no changes ([E37](#)). With an operator, in Visual
mode, or in a range, a mark in another buffer gives "E20: Mark not set".

The commands [:marks](#), [:delmarks](#), [:mark](#), and [:k](#) are on the
[various](#) page.

## Jumps {#jump-motions} {#jumplist}

A jump is a command that can move the cursor far: `G`, `gg`, `{count}%`, `%`, `(`, `)`, `{`,
`}`, `[[`, `]]`, `[]`, `][`, `H`, `M`, `L`, searches, `gd`, `gD`, mark motions, `:{N}`,
`:help`, and `CTRL-]`. Each window keeps a list of
the places jumps left, 100 at most. The jump list of the window that is current when guru
exits, and each file's change list, are kept between sessions ([state-file](#)).

| Key | Meaning |
|-----|---------|
| {#CTRL-O} `CTRL-O` | to the `[count]`th older place in the jump list, also in another buffer |
| {#CTRL-I} `CTRL-I` `<Tab>` | to the `[count]`th newer place |
| {#g;} `g;` | to the `[count]`th older place in the change list, where changes were made |
| {#g,} `g,` | to the `[count]`th newer place in the change list |

The commands [:jumps](#) and [:changes](#) list them.

## Scrolling {#scrolling} {#scroll-down} {#scroll-up}

| Key | Scrolls |
|-----|---------|
| {#CTRL-E} `CTRL-E` | the window `[count]` lines down in the buffer |
| {#CTRL-Y} `CTRL-Y` | the window `[count]` lines up |
| {#CTRL-D} `CTRL-D` | down by ['scroll'](#) lines, half a window by default; `[count]` sets 'scroll' |
| {#CTRL-U} `CTRL-U` | up by 'scroll' lines |
| {#CTRL-F} `CTRL-F` `<PageDown>` | `[count]` pages down |
| {#CTRL-B} `CTRL-B` `<PageUp>` | `[count]` pages up |
| {#zt} `zt` {#z<CR>} `z<CR>` | so that the cursor line, or line `[count]`, is at the top; `z<CR>` also goes to the first non-blank |
| {#zz} `zz` {#z.} `z.` | so that it is in the middle; `z.` also goes to the first non-blank |
| {#zb} `zb` {#z-} `z-` | so that it is at the bottom; `z-` also goes to the first non-blank |
| {#zh} `zh` `z<Left>` {#zl} `zl` `z<Right>` | without ['wrap'](#), `[count]` columns left or right |
| {#zs} `zs` {#ze} `ze` | without 'wrap', so that the cursor is at the start or end of the window |
