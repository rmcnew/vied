# guru

A terminal text editor with Vim key bindings and grammar, written in async Rust.

guru edits files with Vim's Normal, Insert, Replace, Visual, and Command-line modes,
operators, motions, text objects, counts, registers (including the system clipboard), macros,
marks, the jump and change lists, and an undo tree. Between sessions it keeps each file's undo
history (`undofile`, on by default), registers, global and file marks, the jump and change
lists, and the last cursor position, where it puts the cursor when the file is opened again. It has Vim's ex
commands for editing, searching (`/`, `?`, `:s`, `:g`, `:sort`, `:normal`), options (`:set`),
mappings, windows, tab pages, buffers, and shell commands and filters (`:!`, `:r !`, `!`),
with command-line history (kept between sessions) and completion, and a `:help` that
documents all of them. It saves files safely, notices when another program changes them, and
journals every edit for crash recovery. It highlights twenty languages with tree-sitter, in
dark, light, or 16-color themes, has a configurable status line, line numbers, a sign column,
and the mouse, and adds a file tree (`:Tree`, `<Leader>e`) and a fuzzy finder for files,
buffers, recent files, text, commands, and help (`:Pick`, `<Leader>f`). It has Vim's quickfix
and location lists, filled by `:grep` and `:make`, which run in the background while you edit
and read compiler output with regex error formats (`:Job` lists and stops them). It is a
Language Server Protocol client: in a project you trust (`:Trust`), the servers of a file's
language (rust-analyzer, clangd, gopls, and others) report diagnostics and give hover
information, go-to definition, references, symbols, completion, rename, code actions, and
formatting, with Neovim's default keys; a trusted project's `.guru/config.toml` applies over
your configuration. It has Vim's diff mode (`guru -d`, `:diffsplit`, `]c`, `do`, `dp`), and in
a trusted project's Git repository shows the branch, the status of files in the tree, and
signs for the lines changed since the index, with `]h`, `:Git hunk preview`, `:Git hunk
reset`, `:Git blame`, and `:Git diff`. It edits files on SSH hosts and in containers (Podman
or Docker) as if they were local, through names such as `ssh://build-01/~/notes.md` and
`container://web/app/main.py` that work wherever a file name does, also on its command line;
with a remote working directory (`:cd ssh://build-01/srv/app`, `:Remote ssh`, `:Container
attach`, or `:Container up` for a Dev Container), shell commands, `:grep`, `:make`, Git, and
language servers run there, and it asks for SSH passwords and passphrases on its command line.
It hosts AI coding agents that speak the Agent Client Protocol, such as Claude
(`claude-agent-acp`) and Google Antigravity (`agy acp`), in a pane beside your files
(`:Agent`, `<Leader>aa`): the agent runs in the project, wherever the project is, reads your
buffers with their unsaved changes, and writes files and runs commands only when you allow it;
each turn's changes are saved, can be reviewed in diff mode, and can be rejected
(`:help agent`). `:help` documents every command, option, key, and configuration key; the
remaining planned features (hex editing) are described in the
[implementation plan](plans/implementation_plan_2026-12-16.md).

## Usage

```
guru [OPTIONS] [FILE]...
```

| Option | Meaning |
|--------|---------|
| `-R` | Read-only: set `readonly` for every file, so writing needs `!` (as `vim -R`) |
| `-b` | Binary: read and write every file byte for byte (as `vim -b`) |
| `-r` | Recovery: list the recovery data and exit; with files, recover the first (as `vim -r`) |
| `-o[N]`, `-O[N]`, `-p[N]` | Open a window for each file, stacked or side by side, or a tab page for each (`N` of them if given) |
| `-d` | Diff mode: compare two to four files side by side (stacked with `-o`), as `vimdiff` |
| `+{command}` | Run an ex command once the first file has been read; `+` alone goes to the last line, `+N` to line N (at most ten) |
| `--clean` | Start without reading the configuration file or the saved state, and save no state or undo files |
| `--log-level LEVEL` | Log level: `error`, `warn`, `info`, `debug`, or `trace` |

Files are opened in buffers; the first is shown. A file can be a remote name
(`ssh://host/path`, `container://name/path`; `:help remote`). `-o`, `-O`, and `-p` open them in
windows or tab pages, and `+{command}` runs an ex command once the first file has been read. `:help`
lists the commands, options, and configuration; `:help guru-differences` lists every
deliberate difference from Vim.

Patterns use Perl syntax (the subset that `fancy-regex` gives the same meaning), not Vim's
regex dialect, and `^` and `$` match at every line. Constructs whose meaning would differ from
Perl's are rejected with a message that names them (`:help perl-patterns`).

### Saving and changes made by others

A file is written to a temporary file in its directory, synced, and renamed over the original,
keeping its owner, group, and permissions; if anything fails, the original is left as it was.
Files with several hard links, whose owner, group, or permissions cannot be set on a new file,
or in a directory guru may not write to, are written in place after a backup copy is made; if
that write fails, the original is restored from the backup. An in-place
write opens the file once, without following a symbolic link, and stops if the path no longer
names the file it examined.

When another program changes an open file, guru notices when the terminal regains focus or when
the file system reports the change. With `autoread` (on by default) an unchanged buffer is read
again; otherwise guru asks whether to keep the buffer or load the file (Vim's W11 and W12).
Remote files shown in the current tab page are checked every 15 seconds (`[remote]
poll_interval_seconds`). `:w` refuses to overwrite a file that changed since it was read; `:w!` writes anyway.

### Crash recovery

Every change to a buffer is appended to a journal as soon as it is made, and the journal is
flushed to disk after one second without edits (`[files] journal_sync_ms` in the
configuration file). If guru is killed, crashes, or loses its terminal, the next `guru FILE`
finds the recovery data and asks whether to recover it, delete it, or open the file without
recovering. The question says whether every edit was kept and warns if the file changed since.
If another guru is editing the file, it offers to open it read-only, edit it anyway, or quit.
`guru -r` lists the recovery data, and `guru -r FILE` or `:recover` recovers without asking.

Recovery data lives in `$XDG_STATE_HOME/guru/recovery/`, never next to the file. Files in
temporary and shared-memory directories (`/tmp`, `/var/tmp`, `$TMPDIR`, `/dev/shm`,
`/run/user`, also when reached through a symbolic link) often hold secrets, so their recovery
data stays in `$XDG_RUNTIME_DIR`, which is cleared on reboot; where there is no runtime
directory (macOS), recovery is off for them. The list can be replaced with `[persist] skip`.
A buffer's edits are journaled only once guru knows whether its file is on that list; a file
whose environment cannot be reached counts as on it. Saving a file or discarding its changes
removes its recovery data, and so does quitting normally. When edits cannot be protected (a
full disk, for example), the status line shows `[unprotected]` and a warning repeats at most
once a minute.

Recovery directories and files must belong to the user; guru gives them modes 0700 and 0600
again if they have others, and refuses data that belongs to someone else. Recovery data larger
than four times `[files] max_file_size_mib` is reported instead of read.

## Differences from Vim

- `hidden` and `autoread` are on by default, as in Neovim.
- A file whose first 8 KiB contain a NUL byte is opened with `binary` set, and a message says
  so.
- A buffer emptied by editing is written as an empty file. Vim writes a single line break when
  the buffer still has one empty line (after `x` on a one-character file, for example), and an
  empty file only after all lines were deleted.
- `=` gives each line the indent of the line above the region, as `autoindent` would. Vim uses
  C-indenting when `equalprg` and `indentexpr` are empty.
- The undo message gives the age of a change in seconds. Vim shows the time of day for changes
  older than 100 seconds.
- There are no swap files. Recovery data is a snapshot plus a journal of edits, kept in the
  state directory rather than next to the file, written from the first change rather than when
  the file is opened, and only for buffers with a file name. Choosing "open without
  recovering" keeps the data until the buffer's first change replaces it.
- Text yanked or deleted in a file on the persistence skip list (see Crash recovery) is not
  copied to the system clipboard by `clipboard=unnamed` or `unnamedplus`. It stays in the
  unnamed register, which `p` then puts. Naming `"*` or `"+` still uses the clipboard.
- A command that would make more than 256 MiB of text, such as `999999999p`, fails with
  E1240 ("Resulting text too long") and changes nothing. Vim's limit for a put is about 2 GiB,
  so `999999999p` of one character succeeds there.
- Keys typed while a file is read wait until it has been read, as they do in Vim, which reads
  the file before it takes another key. `CTRL-C` then drops the waiting keys but does not stop
  the reading, and the buffer cannot be changed until its file has been read. In Vim, `CTRL-C`
  stops the reading and keeps what was read.
- `:wq` and `:wq!` do not quit if the text was changed while the file was being written (by
  keys typed during a slow write); the change is kept and an error says why. Vim writes the
  file before it takes another key.
- `%` and `#` in a shell command are inserted quoted for the shell, so that a file name with
  spaces or shell characters stays one word and runs nothing. Vim inserts them as they are.
- The command-line and search histories, registers, marks, and jump and change lists are kept
  in `$XDG_STATE_HOME/guru/state.json`, a JSON file merged by every instance that exits, not in
  a viminfo file, with the limits of Neovim's default `shada`. Lines typed while a file on the
  persistence skip list is edited are not kept, and neither is text yanked or deleted from such
  a file; `[persist] registers = false` keeps no registers.
- The cursor goes to the file's last position when it is opened, as with the autocommand of
  Vim's `defaults.vim`.
- `undofile` is on by default. Undo files are kept in `$XDG_STATE_HOME/guru/undo/`, named by a
  hash of the file's name, and are used only if the file's contents hash to what was written;
  files on the persistence skip list get none. There is no `undodir`, `:wundo`, or `:rundo`.
- Highlighting comes from tree-sitter grammars and themes in TOML files, not from Vim syntax
  files and color schemes; there is no `:syntax` or `:highlight`. The status line is chosen
  from a fixed set of components in the configuration, not with `statusline`.
- Long messages and listings open a view at the bottom of the screen that scrolls both ways,
  instead of the hit-enter and more prompts.
- `:grep` and `:make` run in the background and show their output in the quickfix window as it
  comes. When they end, guru goes to the first entry only if no key was typed meanwhile. Their
  output is read with Perl-syntax error formats set in the configuration, not with
  `errorformat`, and the formats read only the first 64 KiB of each line. `:cdo` stops at a
  file that cannot be read instead of running its command in an empty buffer.
- guru has default mappings of its own: `<Leader>e` and `<Leader>E` for the file tree,
  `<Leader>f`, `<Leader>b`, `<Leader>r`, `<Leader>/`, and `<Leader>:` for the picker, and
  `<Leader>hp`, `<Leader>hr`, `<Leader>hb`, and `<Leader>hd` for Git, and `<Leader>aa`,
  `<Leader>an`, and `<Leader>ac` for the agent pane. A mapping of the same keys replaces them.
- Diff mode compares with the histogram algorithm by default ('diffopt' has
  `algorithm:histogram`); Vim's default is Myers. The patience and minimal algorithms,
  `linematch:`, and `inline:word` are not available.
- In a buffer with a running language server, `K`, `gd`, `gD`, `]d`, `[d`, `<C-w>d`, the
  `gr` keys (`grn`, `grr`, `gra`, `gri`, `grt`), `gO`, and `<C-s>` in Insert mode work as in
  Neovim; elsewhere `K`, `gd`, and `gD` keep Vim's meaning. guru asks before a project's
  language servers start or its `.guru/config.toml` applies.

`:help guru-differences` has the complete list.

## Development

Read [AGENTS.md](AGENTS.md) first: it describes the repository, the coding rules, and the
checks every change must pass. The design is in [designs/](designs/).

## License

GNU Affero General Public License v3.0; see [LICENSE](LICENSE).
