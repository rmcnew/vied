# vied help {#help} {#help.md}

vied is a terminal text editor with Vim's key bindings and editing grammar. These pages
describe vied as it is: where vied does what Vim does, they say so briefly, and where it
differs, they say how. The differences are collected in [vied-differences](#).

## Using help {#online-help}

#### `:h[elp]` {#:help} {#:h} {#F1}

Opens this page in a help window. If a window of the current tab page already shows help,
that window is used; otherwise the current window is split, and the help window is made at
least ['helpheight'](#) lines high. The new window goes above the current one (below with
['splitbelow'](#)), or along the whole top of the screen when the current window is narrower
than 80 columns and not as wide as the screen. `:vertical help` splits beside the current
window instead. `<F1>` in Normal mode is `:help`.

#### `:h[elp] {subject}` {#:help-subject} {#E149}

Opens help on `{subject}`, a tag defined in these pages, and puts the line of the tag at the top
of the window. When no tag is exactly `{subject}`, the tags that contain it are ranked as Vim
ranks them: tags with fewer letters come first, then those where `{subject}` starts the tag or
a word in it, then those that match only when case is ignored. `^x` stands for `CTRL-X`, so
`:help i^r` finds `i_CTRL-R`. With no match, the error is "E149: Sorry, no help for
{subject}".

A `|` followed by another character ends `{subject}` and starts the next command, so
`:help |` is help on `|`.

`<Tab>` on the command line completes `{subject}` from the tags, in the same order.

#### `:h[elp]!` {#:help!} {#E478}

Without a subject and outside a help window: "E478: Don't panic!". With a subject, the same as
`:help {subject}`.

#### `CTRL-]` {#CTRL-]}

In a help window: follows the link under the cursor, or else runs `:help` with the text under
the cursor, which ends at white space and at `*`, `|`, and `"`. The place left is pushed onto
the window's tag stack, and the jump is recorded in the [jump list](#jumplist). Elsewhere
there are no tags files: "E433: No tags file", then {#E426} "E426: Tag not found".

#### `CTRL-T` {#CTRL-T} {#E73}

Goes back to the place `CTRL-]` or `:help` left, `[count]` entries back on the tag stack (20
entries per window), in the current window. With an empty stack: "E73: Tag stack empty"; when
every entry has been gone back from: {#E555} "E555: At bottom of tag stack". A new jump drops
the entries gone back from.

`CTRL-O` also goes back, through the [jump list](#jumplist).

## Help pages {#help-pages}

Help buffers are read-only: ['modifiable'](#) is off, so they cannot be changed. They are not
in the buffer list; `:ls!` shows them. The window that shows one has no line numbers.

Each page is a Markdown file in vied's source, under `runtime/doc/`. Tags are shown as
`*tag*` and links as `|text|`, as in Vim's help.

| Page | Contents |
|------|----------|
| [starting.md](#starting) | Starting vied, the command line, the configuration file |
| [editing.md](#editing-files) | Files, buffers, saving, encodings, binary files |
| [recovery.md](#recovery) | Crash recovery |
| [motion.md](#motion.txt) | Motions, text objects, marks, jumps, scrolling |
| [change.md](#changing) | Operators, registers, and other commands that change text |
| [insert.md](#insert.txt) | Insert and Replace modes |
| [visual.md](#visual-mode) | Visual mode |
| [undo.md](#undo-redo) | Undo, redo, repeating, and macros |
| [cmdline.md](#cmdline) | The command line, ranges, history, and completion |
| [pattern.md](#pattern) | Search patterns, `:s`, `:g`, and `:sort` |
| [windows.md](#windows) | Windows, tab pages, and the buffer list |
| [map.md](#mapping) | Key mappings and key notation |
| [syntax.md](#syntax) | File types, syntax highlighting, themes, and matching brackets |
| [browse.md](#browse) | The file tree and the picker |
| [quickfix.md](#quickfix) | The quickfix and location lists, `:grep`, `:make`, and jobs |
| [lsp.md](#lsp) | Language servers, project trust, and the project configuration |
| [diff.md](#diff-mode) | Diff mode: comparing buffers side by side |
| [git.md](#git) | Git: the status, change signs, hunks, blame, and conflicts |
| [remote.md](#remote) | Remote environments: SSH hosts and containers |
| [agent.md](#agent) | The AI agent pane: agents, prompts, permissions, and review |
| [options.md](#options) | Options and `:set` |
| [various.md](#various) | Other commands |
| [differences.md](#vied-differences) | Where vied differs from Vim |
