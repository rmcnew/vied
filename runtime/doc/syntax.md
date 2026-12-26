# Syntax highlighting and themes {#syntax} {#syntax.md} {#syntax.txt}

guru highlights the text of a buffer with a tree-sitter grammar chosen by the buffer's file
type, and draws everything on the screen in the colors of a theme. Highlighting never makes
typing wait: files are parsed in the background, and while a parse or a highlight is not
ready, the lines show as they were before the last change, or as plain text.

## File types {#filetype} {#filetypes} {#filetype-detect}

When a file is read, or a buffer gets a file name by `:w {file}` or `:saveas`, guru sets
['filetype'](#) from the first rule that matches, from the strongest:

1. a value set with `:set filetype=` (or `:setlocal`), which is never replaced;
2. the file names, patterns, and extensions of [config-languages](#), in the order of the
   configuration file;
3. the built-in file names and patterns, such as `Makefile` and `*.bashrc`;
4. the built-in extensions, such as `.rs`;
5. the program on a `#!` first line, such as `#!/usr/bin/env python3`: after `env`, its
   options and variable settings are skipped, and a program with a version, such as
   `python3.12`, is also looked up as `python3` and `python`.

A backup suffix (`~`, `.bak`, `.orig`, and the like) is left out of the name first. A file
that matches no rule has an empty 'filetype' and is shown as plain text.

A pattern without a `/` is matched against the file name, and one with a `/` against the
end of the path, as Vim's autocommand patterns are. `*` matches any characters, `/`
included, as in Vim; `?` matches one character other than `/`; `[abc]` matches one of the
characters, and `[!abc]` or `[^abc]` one that is none of them; `\` makes the next character
literal.

Setting 'filetype' gives the buffer the language's grammar and the defaults a Vim file-type
plugin would set: ['shiftwidth'](#), ['tabstop'](#), ['softtabstop'](#), ['expandtab'](#),
and ['textwidth'](#) where the language has them, and ['commentstring'](#). Help buffers keep
their own look.

The built-in languages, by the 'filetype' name, with the other names they are known by:

| 'filetype' | Also | Read from |
|------------|------|-----------|
| `c` | | `*.c`, `*.h` |
| `cpp` | `c++`, `cxx` | `*.cpp`, `*.cc`, `*.hpp`, and the like |
| `css` | | `*.css` |
| `diff` | `patch` | `*.diff`, `*.patch`, `*.rej` |
| `dockerfile` | `containerfile`, `docker` | `Dockerfile`, `Containerfile`, `*.dockerfile` |
| `gitcommit` | | `COMMIT_EDITMSG`, `MERGE_MSG`, `TAG_EDITMSG`, `SQUASH_MSG` |
| `go` | `golang` | `*.go` |
| `html` | `htm`, `xhtml` | `*.html`, `*.htm` |
| `java` | | `*.java` |
| `javascript` | `js`, `node` | `*.js`, `*.mjs`, `*.cjs` |
| `javascriptreact` | `jsx` | `*.jsx` |
| `json` | `jsonc` | `*.json`, `*.jsonc`, `flake.lock` |
| `lua` | | `*.lua` |
| `make` | `makefile`, `mk` | `Makefile`, `GNUmakefile`, `*.mk` |
| `markdown` | `md` | `*.md`, `*.markdown` |
| `python` | `py`, `python3` | `*.py`, `*.pyi`, `#!` `python` |
| `rust` | `rs` | `*.rs` |
| `sh` | `bash`, `shell`, `zsh`, `ksh` | `*.sh`, `.bashrc`, `.profile`, `#!` `sh` or `bash` |
| `toml` | | `*.toml`, `Cargo.lock` |
| `typescript` | `ts` | `*.ts`, `*.mts`, `*.cts` |
| `typescriptreact` | `tsx` | `*.tsx` |
| `yaml` | `yml` | `*.yaml`, `*.yml`, `.clang-format` |

`:set filetype=` takes any of these names. A name guru has no grammar for is kept, and the
buffer shows as plain text.

### Languages in the configuration {#config-languages} {#languages}

A `[languages.<name>]` table of the [configuration file](#guru-config) adds a language, or
changes a built-in one when `<name>` is one of its names. Every field may be left out.

```toml
[languages.rust]
shiftwidth = 2

[languages.jinja]
grammar = "html"
extensions = ["jinja", "j2"]
block_comment = ["{#", "#}"]

[languages.python]
file_names = ["SConstruct"]
patterns = ["*/scripts/*"]
```

| Field | Contents |
|-------|----------|
| `grammar` {#config-languages.grammar} | The grammar that parses it: `bash`, `c`, `containerfile`, `cpp`, `css`, `diff`, `gitcommit`, `go`, `html`, `java`, `javascript`, `json`, `lua`, `make`, `markdown`, `python`, `rust`, `toml`, `tsx`, `typescript`, or `yaml` |
| `file_names` {#config-languages.file_names} | File names that have the language |
| `patterns` {#config-languages.patterns} | Patterns, as above, of paths or names that have it |
| `extensions` {#config-languages.extensions} | Extensions without the dot |
| `shebangs` {#config-languages.shebangs} | Programs that, on a `#!` first line, mean the language |
| `line_comment` {#config-languages.line_comment} | The line comment, which makes 'commentstring' `{line_comment} %s` |
| `block_comment` {#config-languages.block_comment} | The start and end of a block comment, used for 'commentstring' when there is no line comment |
| `shiftwidth`, `tabstop`, `softtabstop`, `expandtab`, `textwidth` {#config-languages.shiftwidth} {#config-languages.tabstop} {#config-languages.softtabstop} {#config-languages.expandtab} {#config-languages.textwidth} | Values the options get in the language's buffers |
| `injections` {#config-languages.injections} | Which languages the grammar's injections may start: `true` for any, `false` for none, or a list of names |
| `language_servers` {#config-languages.language_servers} | The language servers of its buffers, in order; see [lsp-servers](#) |
| `format_on_save` {#config-languages.format_on_save} | Format a buffer with its language server before `:w` writes it (default `false`); see [lsp-format](#) |

### Languages inside others {#syntax-injections}

Some languages hold others: a Markdown code fence is highlighted in the language its info
string names (` ```rust `), and in HTML the text of `<script>` and `<style>` is JavaScript and
CSS. Injections go at most three levels deep.

## Limits {#config-syntax} {#syntax-limits}

Highlighting is switched off for a buffer, with a message that says why, when its file is too
large, when a line is too long, or when parsing takes too long. These limits come from the
`[syntax]` table of the configuration file:

| Key | Contents |
|-----|----------|
| `max_file_size_mib` {#config-syntax.max_file_size_mib} | Files larger than this many MiB show as plain text (default 10) |
| `max_line_length` {#config-syntax.max_line_length} | Files with a line longer than this many bytes show as plain text (default 20000) |
| `parse_timeout_ms` {#config-syntax.parse_timeout_ms} | A parse that takes longer stops, and the file shows as plain text (default 10000) |

The limits are checked again as the text changes. Each line is highlighted up to
['synmaxcol'](#) bytes. Setting 'filetype' again tries highlighting again.

## Themes {#colorscheme} {#theme} {#themes}

#### `:colo[rscheme]` {#:colorscheme} {#:colo}

Shows the name of the theme.

#### `:colo[rscheme] {name}` {#:colorscheme-name} {#E185}

Switches to the theme `{name}`: the file `{name}.toml` in the `themes` directory beside the
configuration file (`~/.config/guru/themes/`) when there is one, else the built-in theme of
that name. Without either: "E185: Cannot find color scheme '{name}'". A theme file with an
error is reported with its line and column, and the theme stays as it was. `<Tab>` completes
`{name}` from the built-in themes and the theme files.

guru has three built-in themes: `dark`, `light`, and `ansi`, which uses only the 16 colors of
the terminal's own palette, so that it follows the terminal's colors. `dark` is the default on
terminals with 256 colors or more, `ansi` on the others.

### Color depth {#color-depth} {#COLORTERM}

guru uses 24-bit color when `COLORTERM` is `truecolor` or `24bit`, 256 colors when `TERM`
contains `256color`, and the 16 ANSI colors otherwise. A theme's colors are changed to the
nearest ones the terminal has.

### The theme in the configuration {#config-theme}

```toml
[theme]
name = "light"

[theme.overrides]
Comment = { fg = "#808080", italic = true }
"@keyword" = { link = "Statement" }
```

`name` {#config-theme.name} is the theme used at startup, found as `:colorscheme` finds it.
The styles of `[theme.overrides]` {#config-theme.overrides} replace those of every theme,
including one chosen with `:colorscheme`.

### Theme files {#theme-files}

A theme file is a TOML file with two tables: `[palette]` names colors, and `[groups]` gives the
style of each highlight group or tree-sitter capture.

```toml
[palette]
bg = "#1c1e24"
red = "#f06a6a"

[groups]
Normal = { fg = "#d4d7dd", bg = "bg" }
Error = { fg = "#ffffff", bg = "red", bold = true }
"@string.escape" = { fg = 6 }
Todo = { link = "Error" }
```

A style has the fields `fg` and `bg`, each a palette name, `#rrggbb`, a number from 0 to 255,
a Vim color name such as `DarkRed`, or `NONE` for the terminal's own color; `bold`, `italic`, `underline` (also `undercurl`),
`strikethrough`, `reverse`, and `dim`, each `true` or `false`; or `link`, the name of another
group whose style it takes. Unknown fields are errors.

### Highlight groups {#highlight-groups} {#group-name}

The groups are Vim's. For the screen: `Normal`; `NonText` (the `eol` character of
['listchars'](#), and the edges of a wide character cut by the window's edge); `EndOfBuffer`
(the `~` lines); `SpecialKey` (`^I` and other control characters); `Whitespace` (the other
characters of 'listchars'); `LineNr`, `CursorLineNr`, and `SignColumn` (the gutter);
`CursorLine`; `StatusLine` and `StatusLineNC`; `VertSplit`; `TabLine`, `TabLineSel`,
`TabLineFill`, and `Title` (the tab line); `ErrorMsg`, `WarningMsg`, `MoreMsg`, `ModeMsg`,
and `Question` (the command line); `Visual`; `Search` and `IncSearch`; `MatchParen`;
`Pmenu` and `PmenuSel` (menus); `FloatBorder` (the borders of the picker and of popups);
and, as in Neovim, `DiagnosticError`, `DiagnosticWarn`, `DiagnosticInfo`, and `DiagnosticHint`
(the signs of diagnostics, [lsp-diagnostics](#)) and `DiagnosticUnderlineError`,
`DiagnosticUnderlineWarn`, `DiagnosticUnderlineInfo`, and `DiagnosticUnderlineHint` (the text
they are about); `DiffAdd`, `DiffChange`, `DiffDelete` (filler lines), `DiffText`, and
`Folded` ([diff-mode](#)); and, for Git ([git](#)), `GitSignAdd`, `GitSignChange`, and
`GitSignDelete` (the change signs, linked to `Added`, `Changed`, and `Removed`), `GitBlame`
(linked to `NonText`), and `ConflictMarker` (linked to `Error`). For text: `Comment`,
`Constant`, `String`, `Character`, `Number`, `Boolean`, `Float`, `Identifier`, `Function`,
`Statement`, `Conditional`, `Repeat`, `Label`, `Operator`, `Keyword`, `Exception`,
`PreProc`, `Include`, `Define`, `Macro`, `Type`, `StorageClass`, `Structure`, `Typedef`,
`Special`, `SpecialChar`, `Tag`, `Delimiter`, `Underlined`, `Error`, and `Todo`. A group a
theme leaves out takes the style of the group Vim links it to, such as `String` to
`Constant`. Group names are compared without case.

### Captures {#highlight-captures} {#treesitter-highlight-groups}

A grammar's highlight queries name what they find with captures such as `@keyword.return`
and `@string.escape`. A theme can style a capture by name, with its `@`; a capture without a
style takes that of its longest dotted prefix that has one (`@keyword.return` takes
`@keyword`'s), and else the Vim group it stands for, such as `Statement` for `@keyword` and
`Comment` for `@comment`.

### What is drawn over what {#highlight-layers}

Where several highlights cover a cell, the later in this list wins for each color it sets,
and the attributes of all are combined: the text's `Normal` style and `CursorLine`; syntax
highlighting; search matches (`Search`, then `IncSearch`); the matching bracket
(`MatchParen`); the Visual selection (`Visual`).

## Matching brackets {#matchparen}

When the cursor is on a bracket of ['matchpairs'](#), the bracket and the one that matches
it are highlighted with `MatchParen`, if the match is in the lines the window shows. In
Insert mode the character before the cursor counts as well.

#### `:NoMatchParen` {#:NoMatchParen} {#:NoM}

Stops highlighting matching brackets.

#### `:DoMatchParen` {#:DoMatchParen} {#:DoM}

Starts highlighting them again.
