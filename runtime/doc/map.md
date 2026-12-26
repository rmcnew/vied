# Key mappings {#mapping} {#map.md} {#key-mapping} {#map-overview}

A mapping makes a sequence of keys, its left-hand side (`{lhs}`), stand for other keys, its
right-hand side (`{rhs}`), in some modes. Mappings come from the commands below and from
the `[keymap.<mode>]` sections of the [configuration file](#config-mappings).

## Mapping commands {#:map-commands}

| Command | Modes | Remaps `{rhs}` |
|---------|-------|----------------|
| {#:map} `:map {lhs} {rhs}` | Normal, Visual, Select, Operator-pending | yes |
| {#:nmap} {#:nm} `:nm[ap]` | Normal | yes |
| {#:vmap} {#:vm} `:vm[ap]` | Visual and Select | yes |
| {#:xmap} {#:xm} `:xm[ap]` | Visual | yes |
| {#:smap} `:smap` | Select | yes |
| {#:omap} {#:om} `:om[ap]` | Operator-pending | yes |
| {#:map!} `:map!` | Insert and Command-line | yes |
| {#:imap} {#:im} `:im[ap]` | Insert (and Replace) | yes |
| {#:cmap} {#:cm} `:cm[ap]` | Command-line | yes |
| {#:noremap} {#:no} `:no[remap]` | as `:map` | no |
| {#:nnoremap} {#:nn} `:nn[oremap]` | Normal | no |
| {#:vnoremap} {#:vn} `:vn[oremap]` | Visual and Select | no |
| {#:xnoremap} {#:xn} `:xn[oremap]` | Visual | no |
| {#:snoremap} {#:snor} `:snor[emap]` | Select | no |
| {#:onoremap} {#:ono} `:ono[remap]` | Operator-pending | no |
| {#:noremap!} `:no[remap]!` | Insert and Command-line | no |
| {#:inoremap} {#:ino} `:ino[remap]` | Insert | no |
| {#:cnoremap} {#:cno} `:cno[remap]` | Command-line | no |

Without `{rhs}`, the commands list the mappings of their modes whose `{lhs}` starts with
`{lhs}`; without arguments, all of them. A listing shows the modes (blank for Normal, Visual,
Select, and Operator-pending together, `!` for Insert and Command-line), the `{lhs}`, `*` when
`{rhs}` is not remapped, and the `{rhs}`, newest first within each group, as Vim lists them.
"No mapping found" when there is none.

| Command | Removes {#:unmap-commands} |
|---------|---------|
| {#:unmap} {#:unm} `:unm[ap] {lhs}` | the mapping of `{lhs}` in the modes of `:map`; if there is none, the mapping whose `{rhs}` is `{lhs}` |
| {#:nunmap} {#:nun} `:nun[map]` {#:vunmap} {#:vu} `:vu[nmap]` {#:xunmap} {#:xu} `:xu[nmap]` | the same, in the modes of `:nmap`, `:vmap`, `:xmap` |
| {#:sunmap} {#:sunm} `:sunm[ap]` {#:ounmap} {#:ou} `:ou[nmap]` | in Select or Operator-pending mode |
| {#:unmap!} `:unm[ap]!` {#:iunmap} {#:iu} `:iu[nmap]` {#:cunmap} {#:cu} `:cu[nmap]` | in Insert and Command-line mode, Insert, or Command-line |

With nothing to remove: "E31: No such mapping".

| Command | Removes all mappings {#:mapclear-commands} |
|---------|---------|
| {#:mapclear} {#:mapc} `:mapc[lear]` | in the modes of `:map` |
| {#:nmapclear} {#:nmapc} `:nmapc[lear]` {#:vmapclear} {#:vmapc} `:vmapc[lear]` {#:xmapclear} {#:xmapc} `:xmapc[lear]` | in the modes of `:nmap`, `:vmap`, `:xmap` |
| {#:smapclear} {#:smapc} `:smapc[lear]` {#:omapclear} {#:omapc} `:omapc[lear]` | in Select or Operator-pending mode |
| {#:mapclear!} `:mapc[lear]!` {#:imapclear} {#:imapc} `:imapc[lear]` {#:cmapclear} {#:cmapc} `:cmapc[lear]` | in Insert and Command-line mode, Insert, or Command-line |

guru has no Select mode yet, so Select-mode mappings are kept but never used.

#### Arguments {#:map-arguments} {#:map-<nowait>} {#:map-<unique>} {#map-nowait} {#E227}

Arguments come first, before `{lhs}`:

- `<nowait>`: when the keys typed so far match this mapping, it is used at once, without
  waiting for keys that could make a longer mapping match. Keys already typed still decide.
- `<unique>`: the command fails if `{lhs}` is already mapped in one of its modes ("E227:
  Mapping already exists for {lhs}").
- `<silent>` and `<special>` are accepted and change nothing: guru never echoes the commands
  of a mapping, and always reads key notation.
- `<buffer>`, `<expr>`, and `<script>` are not supported: "guru: <buffer> is not supported in
  mappings".

#### Writing {lhs} and {rhs} {#map-special-keys} {#map-bar} {#map_bar} {#<Nop>}

Both are written in [key notation](#key-notation). `{lhs}` ends at the first blank; `{rhs}`
is the rest of the line, so a blank or `|` in it is written `<Space>` or `<Bar>`, or `\|`
for a `|`. `CTRL-V` quotes the next character. `{lhs}` is at most 50 keys. A `{rhs}` of
`<Nop>` does nothing, so the keys are simply eaten.

## How mappings apply {#map-typing} {#recursive_mapping}

As keys are typed, guru looks for a mapping whose `{lhs}` they match. When the keys could
still become a longer mapping, guru waits for the next key; after ['timeoutlen'](#)
milliseconds without one (when ['timeout'](#) is set), the longest mapping that matches is
used, or the keys mean what they mean without mappings. Pending keys are shown at the right of
the command line.

The keys of a mapping's `{rhs}` are mapped again, unless the mapping was made with a
`noremap` command; a `{rhs}` that starts with its own `{lhs}` does not map that first part
again. After ['maxmapdepth'](#) mappings in a row without a key being used: {#E223} "E223:
Recursive mapping".

Some keys are never mapped:

- the key after a command that takes a character, such as `f`, `t`, `r`, `m`, `'`, `q`, `@`,
  and `"`, and the second key of `g`, `z`, `Z`, `[`, `]`, and `CTRL-W` commands;
- a `0` after a count;
- the answer to a question, such as the one `:s///c` asks;
- the keys of `CTRL-V`, `CTRL-R`, `CTRL-G`, and `CTRL-X` commands in Insert mode, and of
  `CTRL-V` and `CTRL-R` on the command line;
- the keys that scroll or close a listing such as `:map`'s.

Keys inserted by a paste from the terminal, `.` repeats, and `@:` are not mapped. Macros
(`@{register}`) and `:normal` are mapped, unless `:normal!` is used. A macro records the keys
as typed, before mappings apply.

`CTRL-C` while keys wait for a mapping drops them.

## <Leader> {#<Leader>} {#mapleader}

`<Leader>` in a mapping stands for the key set by `leader` in the configuration, `\` by
default. It is replaced when the mapping is made.

guru has default mappings of its own, in Normal mode except where the table says, which `:map`
lists with the others:

| Keys | Does |
|------|------|
| `<Leader>e` | [`:Tree toggle`](#:Tree-toggle) |
| `<Leader>E` | [`:Tree reveal`](#:Tree-reveal) |
| `<Leader>f` | [`:Pick files`](#:Pick) |
| `<Leader>b` | [`:Pick buffers`](#:Pick) |
| `<Leader>r` | [`:Pick recent`](#:Pick) |
| `<Leader>/` | [`:Pick grep`](#:Pick) |
| `<Leader>:` | [`:Pick commands`](#:Pick) |
| `<Leader>hp` | [`:Git hunk preview`](#:Git-hunk-preview) |
| `<Leader>hr` | [`:Git hunk reset`](#:Git-hunk-reset) |
| `<Leader>hb` | [`:Git blame`](#:Git-blame) |
| `<Leader>hd` | [`:Git diff`](#:Git-diff) |
| `<Leader>aa` | [`:Agent toggle`](#:Agent-toggle) |
| `<Leader>an` | [`:Agent new`](#:Agent-new) |
| `<Leader>ac` | [`:Agent add`](#:Agent-add); in Visual mode, of the selected lines |

A mapping of the same keys takes the place of a default one, and `:mapclear` removes them
too. `:Config reload` makes them again with the new leader, except for keys another mapping
uses.

## Mappings in the configuration file {#config-mappings} {#keymap}

```toml
leader = ","

[keymap.normal]
"<Leader>w" = ":w<CR>"
"Y" = "y$"
"Q" = { keys = "gq", remap = true }
"<C-p>" = { action = "config.reload" }

[keymap.insert]
"jk" = "<Esc>"
```

The sections are `normal`, `visual` (Visual and Select), `select`, `operator`, `insert`, and
`command`. A value is a string of keys, not mapped again; a table with `keys` and `remap`
(`remap = true` maps them again); or a table with an `action`, one of guru's named actions:

| Action | Does |
|--------|------|
| `config.edit` | [`:Config edit`](#:Config-edit) |
| `config.reload` | [`:Config reload`](#:Config-reload) |
| `tree.toggle` | [`:Tree toggle`](#:Tree-toggle) |
| `tree.reveal` | [`:Tree reveal`](#:Tree-reveal) |
| `picker.files` | [`:Pick files`](#:Pick) |
| `picker.buffers` | [`:Pick buffers`](#:Pick) |
| `picker.recent` | [`:Pick recent`](#:Pick) |
| `picker.grep` | [`:Pick grep`](#:Pick) |
| `picker.commands` | [`:Pick commands`](#:Pick) |
| `picker.help` | [`:Pick help`](#:Pick) |
| `git.hunk_preview` | [`:Git hunk preview`](#:Git-hunk-preview) |
| `git.hunk_reset` | [`:Git hunk reset`](#:Git-hunk-reset) |
| `git.blame` | [`:Git blame`](#:Git-blame) |
| `git.diff` | [`:Git diff`](#:Git-diff) |
| `agent.toggle` | [`:Agent toggle`](#:Agent-toggle) |
| `agent.new` | [`:Agent new`](#:Agent-new) |
| `agent.add` | [`:Agent add`](#:Agent-add), of the selected lines in Visual mode |
| `agent.send` | [`:Agent send`](#:Agent-send) |
| `agent.cancel` | [`:Agent cancel`](#:Agent-cancel) |
| `agent.review` | [`:Agent review`](#:Agent-review) |

The actions of language servers, such as `lsp.hover`, are listed with their keys in
[lsp-keys](#), and `picker.symbols` is [`:Pick symbols`](#:Pick-symbols).

An action is listed as `<Action:name>`. Each entry is checked on its own; a wrong one is
reported with its file, line, and key, and the others still apply. `:Config reload` replaces
the mappings the configuration made, and leaves those of mapping commands.

## Key notation {#key-notation} {#<>} {#keycodes}

| Notation | Key |
|----------|-----|
| `<Esc>` | escape |
| `<CR>` `<Enter>` `<Return>` | carriage return |
| `<Tab>` | tab |
| `<BS>` | backspace |
| `<Del>` `<Delete>` | delete |
| `<Insert>` | insert |
| `<Up>` `<Down>` `<Left>` `<Right>` | cursor keys |
| `<Home>` `<End>` `<PageUp>` `<PageDown>` | |
| `<F1>` to `<F35>` | function keys |
| `<Space>` | space |
| `<lt>` | `<` |
| `<Bslash>` | `\` |
| `<Bar>` | `\|` |
| `<NL>` | line feed |
| `<Nul>` | the NUL character |
| `<Leader>` | the [leader key](#<Leader>) |
| `<C-x>` | `x` with Control |
| `<S-x>` | with Shift |
| `<M-x>` `<A-x>` | with Alt (Meta) |
| `<D-x>` | with Super (Command) |

Names are matched ignoring case, and modifiers combine (`<C-S-Tab>`). As in Vim, `<C-6>` is
`<C-^>`, because a terminal sends the same for both. In a mapping command, a `<` that does
not start a known name stands for itself; in the configuration file, an unknown name is an
error.

{#map-keys-fails} {#kitty-keyboard-protocol} Most terminals also send the same for `<C-i>`
and `<Tab>`, for `<C-m>` and `<CR>`, and for `<C-[>` and `<Esc>`. guru asks the terminal for
the kitty keyboard protocol, with which a terminal that has it (kitty, WezTerm, foot, Ghostty,
and others) sends them differently. Then a mapping of `<C-i>` applies to `<C-i>` alone when
`<Tab>` has a mapping of its own, and the other way round; a key that no mapping of its own
takes means what the other means, so `<C-i>` still jumps forward and `<C-m>` still starts a
new line. On other terminals both keys arrive as `<Tab>`, `<CR>`, or `<Esc>`: a mapping of
that key applies, and a mapping of `<C-i>`, `<C-m>`, or `<C-[>` only when it has none.
