# Patterns and searching {#pattern} {#pattern.md} {#search-pattern} {#regexp}

vied's patterns are Perl regular expressions, not Vim's: they are the part of Perl's syntax
that the fancy-regex library supports with the same meaning as Perl. There are no "magic"
modes and no translation from Vim's dialect. Every command that takes a pattern (`/`, `?`,
`:s`, `:g`, `:sort`, and pattern addresses) checks it the same way.

## Searching {#search-commands-index}

| Key | Searches |
|-----|----------|
| {#/} `/{pattern}[/[offset]]<CR>` | forward for the `[count]`th match (exclusive) |
| {#?} `?{pattern}[?[offset]]<CR>` | backward |
| {#//} `/<CR>` `?<CR>` | for the last pattern again, with a new offset if given |
| {#n} `n` | repeats the last search `[count]` times |
| {#N} `N` | repeats it in the other direction |
| {#star} `*` | forward for the whole word under the cursor (`\bword\b`) |
| {##} `#` | backward for it |
| {#gstar} `g*` {#g#} `g#` | as `*` and `#`, but also matching inside other words |
| {#gd} `gd` | to the first match of the word under the cursor in the current block or function: Vim's local declaration search |
| {#gD} `gD` | to its first match in the buffer |

A search wraps around the end of the buffer with ['wrapscan'](#), and says so. Without a match:
"E486: Pattern not found: {pattern}"; without 'wrapscan', "E384: Search hit TOP without match
for: {pattern}" or E385 at the bottom. Without a previous pattern: "E35: No previous regular
expression". Searches are [jumps](#jumplist), and the last pattern is in the [`"/`](#quote_/)
register.

While a pattern is typed, ['incsearch'](#) shows where it matches. With ['hlsearch'](#), the
matches of the last pattern are highlighted in the visible lines until [:nohlsearch](#).

#### Search offsets {#search-offset} {#//;}

| Offset | Ends |
|--------|------|
| `[num]` | `[num]` lines down or up, at the start of the line (linewise) |
| `+[num]` `-[num]` | the same |
| `e[+num]` `e[-num]` | `[num]` characters after or before the end of the match (inclusive) |
| `s[+num]` `s[-num]` `b[+num]` `b[-num]` | `[num]` characters after or before its start |
| `;{search}` | then searches again from there: `/foo/;/bar` |

#### `:noh[lsearch]` {#:nohlsearch} {#:noh}

Stops highlighting the matches until the next search, or until ['hlsearch'](#) is set again.

## Pattern syntax {#perl-patterns} {#pattern-overview}

A pattern is Perl syntax that fancy-regex supports with the same meaning:

- literals, `.`, classes (`[...]`, `[[:alpha:]]`), `\d \w \s \D \W \S`, Unicode properties
  (`\p{L}`), and escapes such as `\t`, `\n`, `\e`, and `\x{263A}`;
- greedy, lazy (`*?`), and possessive (`*+`) quantifiers, and `{n,m}`;
- `^`, `$`, `\A`, `\z`, `\b`, `\B`, `\G`, and `\K`;
- capturing, non-capturing (`(?:...)`), named (`(?<name>...)`), and atomic (`(?>...)`)
  groups, and backreferences `\1` and `\k<name>`;
- look-ahead and look-behind (`(?=...)`, `(?!...)`, `(?<=...)`, `(?<!...)`);
- conditionals (`(?(1)yes|no)`), `(*FAIL)`, `\R`, `\N`, and the inline flags `i`, `m`, `s`,
  `x`, and `u` (`(?i)`, `(?-m)`).

#### Lines {#pattern-lines} {#/^} {#/$} {#/\\n}

`^` and `$` match at the start and end of every line, as in Vim (Perl's `/m`); `(?-m)` makes
them match only at the start and end of the buffer, as `\A` and `\z` always do. `.` does not
match a line break; `(?s)` makes it. `\n` matches the line break between two lines, so a
pattern can match across lines. The buffer has no line break after its last line, so `\n`
does not match there. A CR is ordinary text, matched by `\r`, also in a file whose CR LF line
endings were removed when it was read.

#### Case {#/ignorecase}

With ['ignorecase'](#), case is ignored; with ['smartcase'](#) too, a pattern with an uppercase
letter matches case. Letters in escapes and flags (`\S`, `\p{Lu}`, `(?i)`) do not count as
uppercase. `(?i)` and `(?-i)` in the pattern decide for themselves.

#### Rejected constructs {#perl-rejected} {#perl-subset}

A pattern with one of these constructs is refused with a message that names it and says what
to write instead, because fancy-regex reads it differently from Perl, or it is not Perl
syntax, or fancy-regex lacks it:

| Construct | Why |
|-----------|-----|
| `\h` `\H` | a hex digit in fancy-regex, horizontal white space in Perl |
| `\v` | a vertical tab only in fancy-regex, any vertical white space in Perl |
| `\V` | not vertical white space in Perl; fancy-regex lacks it |
| `\<` `\>` | word boundaries in fancy-regex, literal characters in Perl; use `\b` |
| `\u` `\U` `\l` `\L` `\E` | case modifiers in Perl, code points in fancy-regex |
| `\Q...\E` | quoting; escape each special character instead |
| `\0` `\012` `\o{...}` `\c` `\N{...}` | octal, control, and named character escapes; use `\x{...}` |
| `\X` `\C` `\O` | grapheme clusters, single bytes, fancy-regex's any character |
| `\Z` | before any number of final line breaks in fancy-regex, at most one in Perl |
| `\g1` `\g{1}` `\g-1` `\g{name}` | backreferences in Perl, subroutine calls or unsupported in fancy-regex; use `\1` or `\k<name>` |
| `\g<...>` `\g'...'` | subroutine calls, not Perl syntax |
| `\k{name}` | use `\k<name>` |
| `\b{...}` `\B{...}` | boundary types |
| `(?R)` `(?1)` `(?-1)` `(?+1)` `(?&name)` | recursion |
| `(?P<name>...)` `(?P=name)` `(?P>name)` | Python syntax |
| `(?\|...)` | branch reset |
| `(?~...)` | fancy-regex's absent repeater |
| `(?^...)` | Perl's caret flags |
| `(?U)` `(?n)` and other flags | only `i`, `m`, `s`, `x`, and `u` |
| `(?-u)` | patterns always use Unicode |
| `(?xx)` | use `(?x)` and escape blanks in classes |
| `(?(R)...)` `(?(DEFINE)...)` `(?(?=...)...)` | conditions other than a group number or name |
| group names that are not identifiers, control verbs other than `(*FAIL)` | |
| `&&` `--` `~~` inside `[...]` | set operations in fancy-regex, literal in Perl; escape one |
| `[` inside `[...]` other than a POSIX class, `[:name:]` unknown to POSIX, `[= =]`, `[. .]` | nested classes in fancy-regex |
| `a{2}{3}`, `a{ 1 }` | a quantifier after a quantifier, blanks in a quantifier |
| `a{,}` | any number of times in fancy-regex, literal text in Perl; use `*`, or `\{,}` for the text |
| `a{(?#c)3}`, `(?x)a{#c` and a line break `3}` | a comment inside braces: a quantifier in fancy-regex, literal text in Perl |
| `\)` inside `(?#...)` | fancy-regex goes on to the next `)`; Perl ends the comment at the first `)` |

An escaped character (`\\h`) and the same letters inside a class (`[h\\]`) are ordinary.

A pattern that backtracks too long fails with an error instead of hanging, and so does a
search in it.

## Substitute {#:substitute} {#:s} {#substitute}

```
:[range]s[ubstitute]/{pattern}/{string}/[flags] [count]
```

Replaces matches of `{pattern}` with `{string}` in the lines of `[range]`, the current line by
default; with `[count]`, in `[count]` lines from the last line of the range. Any character
other than a letter, digit, `\`, `"`, or `|` can take the place of `/`. Without the `g` flag,
the first match that starts on each line is replaced. All the replacements are one undo step;
`CTRL-C` stops between lines, keeping what was replaced.

An empty `{pattern}` uses the last search pattern. A match starts within the range and may
extend at most `[search] lookahead_mib` (default 64 MiB) past its end. {#:s-lookahead}

| Flag | Meaning {#:s_flags} |
|------|---------|
| {#:s_&} `&` | keeps the flags of the previous substitute; must come first |
| {#:s_c} `c` | asks before each replacement: `y` yes, `n` no, `a` all, `q` quit, `l` this one and quit, `CTRL-E` and `CTRL-Y` scroll; a typed `CTRL-C` also stops the [`:global`](#), [`:normal`](#), or [`:cdo`](#) that ran it, and the rest of the command line |
| {#:s_e} `e` | no error when nothing matches |
| {#:s_g} `g` | replaces every match on a line; with ['gdefault'](#), only the first |
| {#:s_i} `i` | ignores case |
| {#:s_I} `I` | matches case |
| {#:s_n} `n` | counts the matches and replaces nothing |
| {#:s_p} `p` `#` `l` | prints the last line replaced, as `:print`, `:number`, or `:list` |
| {#:s_r} `r` | an empty pattern, or `:&` and `:s` without one, use the last search pattern instead of the last substitute pattern |

#### Replacement strings {#sub-replace-special} {#:s\\=} {#replacement-table}

`{string}` uses fancy-regex's expander syntax (that of Rust's `regex` crate), not Vim's or
Perl's, but for backslashes: as in Perl, `\` before the delimiter makes it part of the
replacement, and `\\` is one backslash, so `:s#/#\\#g` puts a backslash in place of each `/`.

| Purpose | vied (fancy-regex) | Perl |
|---------|--------------------|------|
| Numbered group | `$1`, `${1}` | `$1`, `${1}` |
| Numbered group followed by a letter or `_` | `${1}x` only (`$1x` means a group named `1x`) | `${1}x` or `$1x` |
| Numbered group followed by a digit | `${1}0` only (`$10` means group `10`) | `${1}0` only (`$10` means group `10`) |
| Named group | `$name`, `${name}` | `$+{name}` |
| Whole match | `$0`, `${0}` | `$&` |
| Literal `$` | `$$` | `\$` |
| Literal `\` | `\\` | `\\` |
| The delimiter | `\` before it (`\/`) | `\` before it (`\/`) |
| Other backslash escapes (`\n`, `\t`) | none: `\` is copied literally | interpreted |
| Numbered reference (other than `$0`) when the pattern has named groups | error (use the name; `$0` is still allowed) | allowed |
| Reference to a nonexistent group | error | empty string |

The replacement is checked before anything changes. A reference to a group the pattern does
not have, `$1x`, a `$` that is not followed by a group or another `$`, and Perl's `$&`,
`$+{name}`, and `\$` (also in `\$1` and `\$$`) are errors that say what to write instead, so a
typo never deletes text; `\\$$` is a `\` followed by a literal `$`. `\r` and `\n` are copied as
written, as is any `\` that is not part of `\\` or before the delimiter. A line feed typed
with `CTRL-V CTRL-J` splits the line there; a CR typed with `CTRL-V CTRL-M` is inserted as a
CR character.

#### `:[range]&[&][flags] [count]` {#:&} {#:&&}

Repeats the last `:s` with the same pattern and replacement, without its flags; `:&&` keeps
the flags. {#:~} `:~` does the same with the last search pattern.

## Global {#:global} {#:g} {#:vglobal} {#:v} {#:g!} {#E147} {#E148}

```
:[range]g[lobal]/{pattern}/[cmd]
:[range]g[lobal]!/{pattern}/[cmd]
:[range]v[global]/{pattern}/[cmd]
```

Marks the lines of `[range]` (the whole buffer by default) that match `{pattern}`, or with
`!` and `:v` those that do not, then runs the ex command `[cmd]` (`:p` by default) on each
marked line that is still there. The whole command is one undo step, and `CTRL-C` stops it
between lines. `:g` cannot run inside `:g` ("E147: Cannot do :global recursive with a
range"). [`:normal`](#:normal) runs Normal-mode commands on the lines.

## Sorting {#:sort} {#:sor}

```
:[range]sor[t][!] [b][f][i][l][n][o][r][u][x] [/{pattern}/]
```

Sorts the lines of `[range]`, the whole buffer by default. With `!`, in reverse order.

| Option | Sorts by |
|--------|----------|
| `i` | text, ignoring case |
| `n` | the first decimal number in the line; lines without one come first |
| `f` | the first floating-point number |
| `x` | the first hexadecimal number (`0x` is optional) |
| `o` | the first octal number |
| `b` | the first binary number |
| `u` | keeps only the first of lines that compare equal |
| `/{pattern}/` | what follows the match of `{pattern}`; with `r`, the match itself |

Text compares byte for byte; `l` is accepted and changes nothing, as vied does not sort by
locale. Lines that compare equal keep their order.
