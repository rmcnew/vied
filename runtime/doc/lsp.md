# Language servers {#lsp} {#lsp.md} {#language-server}

guru is a client of the Language Server Protocol (3.17). A language server is a program that
knows a language: it reports problems in a file, answers what a name means and where it is
defined, completes code, renames, and formats. guru starts the servers of a file's language
when the file is opened in a trusted project ([project-trust](#)), and talks to them in the
background, so typing never waits for a server.

## Servers and languages {#lsp-servers} {#config-language-servers} {#config-language_servers}

Each language uses the servers named by `language_servers` in its `[languages.<name>]` table,
in order. These are built in; a server whose program is not installed is left out quietly
(`:Lsp info` says so), and guru installs nothing:

| Server | Command | Languages | Root markers |
|--------|---------|-----------|--------------|
| `rust-analyzer` | `rust-analyzer` | rust | `Cargo.toml`, `rust-project.json` |
| `clangd` | `clangd` | c, cpp | `compile_commands.json`, `compile_flags.txt`, `.clangd` |
| `gopls` | `gopls` | go | `go.work`, `go.mod` |
| `basedpyright` | `basedpyright-langserver --stdio` | python | `pyproject.toml`, `pyrightconfig.json`, `setup.py`, `setup.cfg`, `requirements.txt` |
| `typescript-language-server` | `typescript-language-server --stdio` | typescript, typescriptreact, javascript, javascriptreact | `tsconfig.json`, `jsconfig.json`, `package.json` |
| `lua-language-server` | `lua-language-server` | lua | `.luarc.json`, `.luarc.jsonc` |
| `bash-language-server` | `bash-language-server start` | sh | |
| `taplo` | `taplo lsp stdio` | toml | `taplo.toml`, `.taplo.toml` |
| `yaml-language-server` | `yaml-language-server --stdio` | yaml | |
| `marksman` | `marksman server` | markdown | `.marksman.toml` |

A server's project root is the nearest directory at or above the file that holds one of its
root markers, else the nearest that holds `.git`, else the file's own directory. One server
runs for each environment, server, and root, and every file of that project shares it.

```toml
[languages.rust]
language_servers = ["rust-analyzer"]   # [] turns them off
format_on_save = true

[language_servers.rust-analyzer]
command = "rust-analyzer"
[language_servers.rust-analyzer.settings]
check = { command = "clippy" }
```

`[language_servers.<name>]` changes a built-in server, field by field, or adds one:

| Key | Contents |
|-----|----------|
| `command` {#config-language_servers.command} | The program |
| `args` {#config-language_servers.args} | Its arguments |
| `environment` {#config-language_servers.environment} | A table of environment variables for it |
| `initialization_options` {#config-language_servers.initialization_options} | What `initializationOptions` sends |
| `settings` {#config-language_servers.settings} | Its settings: sent as written with `workspace/didChangeConfiguration`, and the part a `workspace/configuration` request names (a section named after the server, when the settings do not have one, is the settings themselves) |
| `root_markers` {#config-language_servers.root_markers} | File names that mark a project's root, nearest first |
| `message_limit_mib` {#config-language_servers.message_limit_mib} | The longest message guru reads from it, from 1 to 1024 (default 64); a longer one ends the connection |
| `request_timeout_ms` {#config-language_servers.request_timeout_ms} | How long a request waits for its answer (default 10000) |

`format_on_save` in `[languages.<name>]` formats a buffer with its server before `:w` writes
it ([lsp-format](#)).

## Project trust {#project-trust} {#:Trust} {#trust}

A language server can run a project's code when it starts (rust-analyzer runs build scripts
and procedural macros), and a project's configuration can set commands, so guru asks once per
project before either is used:

    Trust the project /home/me/src/app?
    Language servers that can run the project's code would start: rust-analyzer (rust-analyzer).
    [N]ot now, (T)rust, (D)on't trust:

"Not now", the default, keeps the project untrusted until guru exits. "Trust" and "Don't
trust" are kept in the state file and cover the project's root and everything under it. An
untrusted project gets editing, highlighting, and search, but no language servers, no Git
features (see [git-trust](#)), and no project configuration.

#### `:Trust [dir]`

Asks again about the current project, or `dir`. The current project is the one the current
buffer's file is in (the working directory's, for a buffer without a file): the project of the
project configuration, if the file is in it, else that of the buffer's language servers, else
its Git repository, else the working directory. A remote project is named with its host or
container, as in `ssh://build/srv/app`. The project configuration, if it is that project's, is
shown first: in full, or, if it changed since it
was approved, as its changes from the approved copy, each with up to three unchanged lines
around it, removed lines marked `-` and added ones `+`. Trusting a directory trusts
the projects inside it too, except those with a "Don't trust" of their own; their servers
start once the project configuration, if any, has been read.

#### `:Trust show` {#:Trust-show}

Lists the decisions kept.

#### `:Trust revoke [dir]` {#:Trust-revoke}

Takes back the decision about a project: its servers, and those of the projects inside it,
stop, its configuration no longer applies, and guru asks again. A project covered by the
decision about a directory above it has no decision of its own to take back; the message names
the directory, whose decision `:Trust revoke` takes back.

### Project configuration {#project-config} {#.guru/config.toml}

`.guru/config.toml` in a project applies over the user configuration once the project is
trusted. guru looks for it from the working directory upwards when it starts, and no language
server starts before it is read. The trust question lists every command it sets:
`makeprg`, `grepprg`, `equalprg`, `formatprg`, and `keywordprg`, the programs of `[grep]` and
`[make]`, the language servers it configures or names, and every mapping, since a mapping can
run any command (`:!`, or `:set` of an option that names a program); approving the file
approves them. The file's hash is kept with the decision: when the file changes, guru ignores
it, with a message, until `:Trust` approves it again. When an approved configuration changes a
language server's settings, the server restarts with them; one no longer given to a language
stops.

A project's configuration cannot set the persistence skip list (`[persist]`), the log level
(`[log]`), `[container]`, the agents (`[agents]`, whose commands run with the user's
credentials), or the shell (`shell` and the other `shell` options); nor
`[files]`, `[git]`, `[search]`, or `[shell]`, which apply only in the user configuration. Such keys are
reported and ignored.

## Keys {#lsp-keys}

In a buffer with a running language server these keys work as in Neovim; elsewhere `K`, `gd`,
and `gD` keep their usual meaning ([K](#), [gd](#), [gD](#)). A mapping of your own with the
same keys replaces them; one of your own that is longer, such as `Kx`, is waited for as any
longer mapping is, and a `<nowait>` one, such as `gr`, is not kept waiting by them. Each is
also a named action for `[keymap.<mode>]`:

| Key | Action | What it does |
|-----|--------|--------------|
| `K` {#lsp-K} | `lsp.hover` | Shows what the server knows about the name under the cursor, in a popup |
| `gd` {#lsp-gd} | `lsp.definition` | Goes to the definition |
| `gD` {#lsp-gD} | `lsp.declaration` | Goes to the declaration |
| `grt` {#grt} | `lsp.type_definition` | Goes to the definition of the type |
| `gri` {#gri} | `lsp.implementation` | Goes to the implementation |
| `grr` {#grr} | `lsp.references` | Puts the references in the quickfix list and opens its window |
| `grn` {#grn} | `lsp.rename` | Renames the symbol under the cursor ([lsp-rename](#)) |
| `gra` {#gra} | `lsp.code_action` | Picks a code action, for the cursor or the Visual lines ([lsp-code-action](#)) |
| `gO` {#gO} | `lsp.document_symbols` | Picks a symbol of the buffer |
| `]d` {#]d} | `diagnostic.next` | Goes to the next diagnostic |
| `[d` {#[d} | `diagnostic.previous` | Goes to the previous diagnostic |
| `CTRL-W d` {#CTRL-W_d} | `diagnostic.show` | Shows the diagnostics of the line in full, in a popup |
| `CTRL-S` {#i_CTRL-S} | `lsp.signature_help` | In Insert mode: the signature of the call around the cursor |

A jump to another place is a jump: `CTRL-O` and `''` come back. When a go-to request finds
several places, they go to the quickfix list. A popup closes at the next key; in Normal mode
`CTRL-F`, `CTRL-B`, `CTRL-E`, and `CTRL-Y` scroll it first.

`:Pick symbols` {#:Pick-symbols} (the named action `picker.symbols`) picks among the symbols
of the workspace, asking the server
again as the query changes; the request for the query before is cancelled, and its answer, if
it still comes, is dropped.

## Diagnostics {#lsp-diagnostics} {#diagnostics}

The problems a server reports are marked in the sign column (`E`, `W`, `I`, `H`), before marks,
and underlined in the text; they stay on their text as it is edited, until the server reports
again. A server that answers requests for diagnostics (LSP 3.17) is asked after each change it
is sent, and when it says that its diagnostics changed; what it publishes on its own is kept
beside those answers. The status line can count them ([statusline-diagnostics](#)), and with
['diagnostictext'](#) the most serious one of each line is shown after its text.

#### `:Lsp diagnostics` {#:Lsp-diagnostics}

Puts the buffer's diagnostics in the window's location list ([location-list](#)) and opens its
window.

## Completion {#lsp-completion} {#i_CTRL-X_CTRL-O} {#compl-omni}

`CTRL-X CTRL-O` in Insert mode asks the server for completions at the cursor and selects the
first, as Vim's omni completion does. Typing one of the server's trigger characters (such as
`.` or `::`) asks too, and shows the popup without selecting anything. While nothing is
selected, typing narrows the matches and `<BS>` widens them again ([popupmenu-keys](#)); the
popup closes when nothing matches. `CTRL-N`, `CTRL-P`, `CTRL-Y`, and `CTRL-E` work as for
keyword completion ([i_CTRL-N](#)). Each item replaces the part of the line the server says,
which may begin before the word (a postfix completion replaces the expression before the `.`)
or go on after the cursor. The popup shows each item's kind and detail, and the selected
item's documentation beside it. A snippet is inserted as plain text, its placeholders replaced
by their default text; edits an item adds elsewhere, such as an import, are made when it is
accepted, in the same undo step as the typing. A newer request replaces an older one, and a
list the server calls incomplete is asked for again as typing goes on.

## Rename and code actions {#lsp-rename} {#lsp-code-action}

`grn` asks for the new name, prefilled with the word under the cursor. The server's edit is all
or nothing: every file it changes is read (into a hidden buffer if it has none) and every edit
checked before any buffer changes. An edit for a version of a buffer the server no longer has,
or of a buffer changed while other files were read, is refused. Each buffer changes in one undo
step, and the files are left modified for `:wa` to write.

`gra` offers the server's code actions in the picker; picking one makes its edit, runs its
command, or both.

An edit from a server may change only files of its project: one that touches a file outside
the project root (also through a symbolic link), in `.git/`, `.guru/`, or `.devcontainer/`, or
that creates, renames, or deletes files, is refused as a whole, with a message.

## Formatting {#lsp-format}

#### `:Lsp format` {#:Lsp-format}

Formats the buffer with its server; the named action `lsp.format` does the same.

`gq` and `=` format their lines with a server that formats ranges, where ['formatprg'](#) and
['equalprg'](#) are empty ([gq](#), [=](#)). With `format_on_save`, `:w` formats the buffer
first and then writes it. Formatting applies only to the text it was asked for: if the buffer
changes while the server works, the edits are dropped, with a message, and a write goes on with
the text as it is. `:wa` and `:wqa` format and write each buffer in turn; another write asked
for while a buffer is formatted before its write is refused, with a message to try again.

## Managing servers {#:Lsp}

#### `:Lsp [info]` {#:Lsp-info}

Lists the current buffer's servers, and why any of them is not running (not installed, not
trusted), then every server that runs: its state, project root, command, and documents.

#### `:Lsp restart [name ...]` {#:Lsp-restart}

Stops the current buffer's servers, or those named, and starts them again.

#### `:Lsp stop [name ...]` {#:Lsp-stop}

Stops the current buffer's servers, or those named: guru sends `shutdown` and `exit`, and kills
a server that has not exited after two seconds.

#### `:Lsp log [name]` {#:Lsp-log}

Shows what the server wrote to its standard error (the last 256 KiB) and its log messages.

A server that exits unasked starts again after 1, 2, 4, 8, then 16 seconds; after five crashes
in three minutes guru stops trying until `:Lsp restart`. A request that gets no answer within
the server's timeout fails with a message. The status line shows what a server reports it is
doing (`$/progress`).
