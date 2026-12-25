# Starting vied {#starting} {#starting.md}

## The command line {#vied-arguments}

```
vied [OPTIONS] [FILE]... [-- FILE...]
```

Each file is opened in a buffer, and the first is shown. Files whose names begin with `+` or
`-` go after `--`. A file can be remote: `ssh://build-01/etc/hosts` or `container://web/app`
(see [remote-names](#)). A remote name that needs the machine's home or working directory
(`ssh://build-01/~/notes.md`, `container://web`) is known once vied has connected: until then
vied waits, holding the keys typed, and the files keep their order in windows, tab pages, and
diff mode, with the `+{command}` arguments run on the first. `CTRL-C` stops waiting and leaves
out the names still waiting; a name whose machine cannot be reached is left out with the
error. A `+{command}` that reads a file or waits for a connection, such as `+e
ssh://build-01/~/x`, holds back the ones after it until it is done.

| Argument | Meaning |
|----------|---------|
| `+{command}` {#-+c} | Runs an ex command after the first file has been read, as in Vim; up to 10 |
| `+{N}` {#-+} | Goes to line `{N}` of the first file; `+` alone goes to the last line |
| `+/{pattern}` {#-+/} | Goes to the first line that matches `{pattern}` |
| `-R` {#-R} | Read-only: sets ['readonly'](#) for every file, so writing needs `!` |
| `-b` {#-b} | Binary: reads and writes every file byte for byte (see [binary-files](#)) |
| `-r` {#-r} | Recovery: lists the recovery data and exits; with files, recovers the first (see [recovery](#)) |
| `-o[N]` {#-o} | Opens a window for each file, stacked; `N` windows if given |
| `-O[N]` {#-O} | Opens a window for each file, side by side |
| `-p[N]` {#-p} | Opens a tab page for each file |
| `--clean` {#--clean} | Starts without reading the configuration file, and neither reads nor writes the state kept between sessions ([state-file](#)) or undo files ([undo-persistence](#)) |
| `--log-level LEVEL` {#--log-level} | Log level: `error`, `warn`, `info`, `debug`, or `trace` |

With `-o`, `-O`, or `-p`, files that do not fit on the screen are left out of the layout but
stay in the buffer list, and `N` windows or tab pages beyond the files show empty buffers.

The log goes to `$XDG_STATE_HOME/vied/log/vied.log`. Its level comes from `--log-level`, then
the `VIED_LOG` environment variable, then `[log] level` in the configuration, then `warn`.
{#vied-log} {#VIED_LOG}

## The configuration file {#vied-config} {#config.toml}

vied reads `$XDG_CONFIG_HOME/vied/config.toml` (`~/.config/vied/config.toml` when
`XDG_CONFIG_HOME` is not set) at startup. It is a TOML file, not a vimrc: vied runs no script
from it. Unknown sections and keys are errors. Each error names the file, line, column, and
key, and the rest of the file still applies: one wrong entry does not discard the others.

```toml
leader = ","

[editor]
tabstop = 4
expandtab = true
backspace = "indent,eol,start"

[keymap.normal]
"<Leader>w" = ":w<CR>"
"Q" = { keys = "gq", remap = true }
"<C-p>" = { action = "config.reload" }

[files]
max_file_size_mib = 1024

[log]
level = "info"
```

| Section or key | Contents |
|----------------|----------|
| `leader` {#config-leader} | The key [`<Leader>`](#<Leader>) stands for (default `\`) |
| `[editor]` {#config-editor} | Global values of [options](#options), by their full names: `true` or `false`, a number, or a string; list options also take an array of strings |
| `[keymap.<mode>]` {#config-keymap} | Key mappings; see [config-mappings](#) |
| `[files] max_file_size_mib` {#config-files} {#config-files.max_file_size_mib} | The largest file vied reads (default 1024) |
| `[files] hash_limit_mib` {#config-files.hash_limit_mib} | The largest file whose contents are hashed to notice changes made by others (default 64) |
| `[files] journal_sync_ms` {#config-files.journal_sync_ms} | How long the recovery journal waits without edits before it is flushed to disk (default 1000) |
| `[persist] skip` {#config-persist} {#config-persist.skip} | The persistence skip list; see [recovery-skip](#) |
| `[persist] registers` {#config-persist.registers} | Whether registers are kept between sessions (default `true`); see [state-file](#) |
| `[search] cache_limit_mib` {#config-search} {#config-search.cache_limit_mib} | The memory the search text caches may use together (default 256) |
| `[search] lookahead_mib` {#config-search.lookahead_mib} | How far past its range a `:s` match may extend (default 64); see [:s-lookahead](#) |
| `[shell] output_limit_mib` {#config-shell} {#config-shell.output_limit_mib} | The most output a filter, `:r !`, or `:w !` command may give (default 64); see [filter](#) |
| `[grep]`, `[make]` | The program, error formats, and output limit of `:grep` and `:make`; see [config-grep](#) |
| `[languages.<name>]` | File types and their settings; see [config-languages](#) |
| `[syntax]` | When syntax highlighting stops; see [config-syntax](#) |
| `[theme]` | The theme and changes to it; see [config-theme](#) |
| `[statusline]` | The components of the status line; see [config-statusline](#) |
| `[git]` | Whether vied uses Git, shows change signs, and shows the cursor line's blame; see [config-git](#) |
| `[remote]` | When idle connections close and how often remote files are checked; see [config-remote](#) |
| `[container]` | The container engine and the Dev Containers CLI; see [config-container](#) |
| `[agents.<name>]` | The AI agents `:Agent` starts; see [config-agents](#) |
| `[language_servers.<name>]` | The language servers; see [config-language-servers](#) |
| `[log] level` {#config-log} {#config-log.level} | The log level |

#### `:Config edit` {#:Config} {#:Config-edit}

Edits the configuration file, as `:edit` does. `:Config! edit` discards the changes of the
current buffer, as `:edit!` does.

#### `:Config reload` {#:Config-reload}

Reads the configuration file again in the background and, once it has been read, sets the
options of `[editor]` (globally and in the current buffer and window, as `:set` does), the
leader, and the mappings of `[keymap.<mode>]`, which replace the mappings the configuration
made before. Mappings made with `:map` and the other commands stay. It also takes the
languages, the `[syntax]` limits, the theme, and the status line: new languages or limits
highlight every buffer again, and a buffer with no file type gets the one a new rule gives
its file. The message is
"Configuration reloaded", or the first error with the number of others (all are in the log).

vied's own commands, such as `:Config`, start with a capital letter and take a subcommand.
`:Config` without one is "E471: Argument required".
