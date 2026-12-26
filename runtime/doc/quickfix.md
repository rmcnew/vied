# Quickfix and jobs {#quickfix} {#quickfix.md} {#quickfix.txt}

The quickfix list holds places in files, each with a message: the errors a compiler gave, or
the lines a search found. [`:make`](#) and [`:grep`](#) fill it from the output of a program,
which runs in the background while you go on editing; the picker fills it with its results
([picker-CTRL-Q](#)). Commands go from one entry to the next, and the quickfix window shows
the whole list. A location list is the same, but belongs to one window ([location-list](#)).

## Lists and entries {#quickfix-list} {#quickfix-error-lists}

An entry has a file, a line, a column, an end line and an end column, a kind (error,
warning, info, or note), and a message. An entry with a file is valid. A line of output that
no error format recognizes ([error-formats](#)) becomes an entry with only its text, which is
not valid: the list keeps it so that the quickfix window shows all of the output, and the
commands that go through the list skip it, unless no entry is valid.

guru keeps 10 lists. A new list goes after the current one and becomes current: the lists
newer than the current one are dropped first, and past 10 the oldest is.

#### `:col[der] [count]` {#:colder} {#:col} {#E380}

Goes `[count]` lists back (1 by default), as far as there are lists, and shows the list
reached: "error list {N} of {M}; {K} errors" and its title. Where there is no older list:
"E380: At bottom of quickfix stack".

#### `:cnew[er] [count]` {#:cnewer} {#:cnew} {#E381}

Goes `[count]` lists forward. Where there is no newer list: "E381: At top of quickfix stack".

## Going to entries {#quickfix-jump}

Going to an entry makes it the current entry, edits its file in the current window (from the
quickfix window, in another window), and puts the cursor on its line and column. A line past
the end of the file is the last line, and a column past the end of the line is its last
character; an entry without a column goes to the first non-blank. The jump is recorded in the
[jump list](#jumplist), and the message shows the entry: "(2 of 5) error: {message}". The
file is edited as `:edit` would: with ['hidden'](#) off, a buffer with changes cannot be
abandoned ("E37: No write since last change"), unless the command has `!`.

When the list has no entries, the commands give {#E42} "E42: No Errors". When there is no
entry in the direction asked, they give {#E553} "E553: No more items".

#### `:cc[!] [N]` {#:cc}

Goes to entry `[N]` (also written `:[N]cc`), counting every entry, valid or not; a number past
the end is the last entry. Without `[N]`, goes to the current entry again. `:$cc` is the last
entry.

| Command | Goes to |
|---------|---------|
| {#:cnext} {#:cn} `:[count]cn[ext][!]` | the `[count]`th next valid entry |
| {#:cprevious} {#:cp} {#:cNext} {#:cN} `:[count]cp[revious][!]` `:[count]cN[ext][!]` | the `[count]`th previous valid entry |
| {#:cfirst} {#:cfir} {#:crewind} {#:cr} `:cfir[st][!] [N]` `:cr[ewind][!] [N]` | entry `[N]`, or the first entry |
| {#:clast} {#:cla} `:cla[st][!] [N]` | entry `[N]`, or the last entry |
| {#:cnfile} {#:cnf} `:[count]cnf[ile][!]` | the first valid entry of the `[count]`th next file |
| {#:cpfile} {#:cpf} {#:cNfile} {#:cNf} `:[count]cpf[ile][!]` `:[count]cNf[ile][!]` | the last valid entry of the `[count]`th previous file |

A count that reaches past the last entry, or the first, stops there. A count may also come
after the command: `:cnext 3`.

#### `:cl[ist][!] [from] [, [to]]` {#:clist} {#:cl}

Lists the valid entries, or every entry with `!`, as "{N} {file}:{line} col {col} {kind}:
{message}". `[from]` and `[to]` are entry numbers, and a
negative number counts back from the last entry: `:clist -5,` lists the last five.
`:clist +{count}` lists the current entry and the `{count}` after it.

## The quickfix window {#quickfix-window}

#### `:cope[n] [height]` {#:copen} {#:cope}

Opens the quickfix window, or goes to it if this tab page has one, with the cursor on the
current entry. It opens below the last window, 10 lines high or `[height]` lines. `CTRL-W p` goes back to the window `:copen` was typed in.

The window shows one entry on each line, as `{file}|{line} col {col} {kind}| {message}`,
with the file name, the place, and an error or a warning highlighted. Its buffer is named
"[Quickfix List]" followed by the title of the list, the command that made it, so the status
line shows both. The buffer cannot be changed, and it is not in the buffer list. The window follows the list:
another list, entries added, or another current entry are shown at once, in every tab page.
A new quickfix window has the global values of the window options, as in Vim: what
`:setlocal` set in the window it was opened from stays there.

`<CR>` {#quickfix-CR} on a line goes to that entry: in the nearest window above that shows
its file, or else the nearest window that shows a file, or else a new window above the
quickfix window.

#### `:ccl[ose]` {#:cclose} {#:ccl}

Closes the quickfix window of this tab page.

#### `:cw[indow] [height]` {#:cwindow} {#:cw}

Opens the quickfix window when the list has valid entries, and closes it when it has none.

## Running a command at each entry {#:cdo} {#:cfdo}

#### `:[range]cdo[!] {cmd}`

Goes to each valid entry in `[range]` (all of them by default; `:2,3cdo` counts valid
entries) and runs the ex command `{cmd}` there, as [`:cc`](#) would go to it; `!` lets it
abandon a buffer with changes. `|` in `{cmd}` is part of `{cmd}`.

#### `:[range]cfdo[!] {cmd}`

The same, at the first valid entry of each file in `[range]`, which counts files.

Without `!`, the current buffer must be one that can be abandoned before the run starts
("E37: No write since last change"). Without a list, or without valid entries, they do
nothing. They go to the first entry of `[range]`, run `{cmd}`, and then go on as
[`:cnext`](#) (or [`:cnfile`](#)) would, from the entry that is current then and in the list
that is current then, until they have run `{cmd}` once for each entry (or file) the range had
when they started. So a `{cmd}` that goes to another entry, or makes another list current,
changes where they go next, as in Vim. A command that fails does not stop the run; failing
to go to the next entry does, with that error, such as "E553: No more items". So does an
entry whose file could not be read (it is too large, a directory, or not readable): guru
stops there with why the read failed, where Vim runs `{cmd}` in the empty buffer
([diff-quickfix](#)).

Each entry waits for `{cmd}` to finish: for the file to be read before `{cmd}` runs there,
for a write that `{cmd}` starts, for the answers to the questions it asks (`:s///c`), and for
a shell command, [`:grep`](#), or [`:make`](#) to end. Typed keys wait meanwhile, except
those that answer a question, and `CTRL-C` stops the run. `:cdo` can run inside
[`:global`](#), [`:normal`](#), and another `:cdo`, which wait for it.

## Location lists {#location-list} {#E776}

Each window may have a location list, with its own stack of 10 lists. `:lgrep` and `:lmake`
make one, and a window split from one gets a copy of its lists. Each quickfix command has a
location list command that works the same way on the current window's location list; in a
window without one they give "E776: No location list".

| Quickfix | Location list |
|----------|---------------|
| `:cc` | {#:ll} `:ll` |
| `:cnext` | {#:lnext} {#:lne} `:lne[xt]` |
| `:cprevious`, `:cNext` | {#:lprevious} {#:lp} {#:lNext} {#:lN} `:lp[revious]`, `:lN[ext]` |
| `:cfirst`, `:crewind` | {#:lfirst} {#:lfir} {#:lrewind} {#:lr} `:lfir[st]`, `:lr[ewind]` |
| `:clast` | {#:llast} {#:lla} `:lla[st]` |
| `:cnfile` | {#:lnfile} {#:lnf} `:lnf[ile]` |
| `:cpfile`, `:cNfile` | {#:lpfile} {#:lpf} {#:lNfile} {#:lNf} `:lpf[ile]`, `:lNf[ile]` |
| `:clist` | {#:llist} {#:lli} `:lli[st]` |
| `:colder` | {#:lolder} {#:lol} `:lol[der]` |
| `:cnewer` | {#:lnewer} {#:lnew} `:lnew[er]` |
| `:copen` | {#:lopen} {#:lop} `:lop[en]` |
| `:cclose` | {#:lclose} {#:lcl} `:lcl[ose]` |
| `:cwindow` | {#:lwindow} {#:lw} `:lw[indow]` |
| `:cdo` | {#:ldo} {#:ld} `:ld[o]` |
| `:cfdo` | {#:lfdo} `:lfdo` |
| `:grep` | {#:lgrep} {#:lgr} `:lgr[ep]` |
| `:grepadd` | {#:lgrepadd} {#:lgrepa} `:lgrepa[dd]` |
| `:make` | {#:lmake} {#:lmak} `:lmak[e]` |

The location list window opens below the current window, and its buffer is named
"[Location List]". In it, the location list commands use the list it shows, and `<CR>` goes
to an entry in the window the list belongs to.

When the window a location list belongs to closes, the list stays while its location list
window (or the window of a job that fills it) shows it, as in Vim. From that window, `<CR>`
goes to an entry in the first window of the tab page that shows its file, or else in the
nearest window above that shows a file (going round from the bottom); when no window shows
a file, or the location list window is the only window, in a new window above it. The window
gone to takes the list as its own location list if it has none. Once no window shows the
list, it is forgotten, and a `:lgrep` or `:lmake` that fills it is stopped.

## Searching and building {#quickfix-jobs}

#### `:gr[ep][!] {arguments}` {#:grep} {#:gr}

Runs ['grepprg'](#) with `{arguments}` in the background and makes a new list of the places
its output names. By default 'grepprg' is `rg --vimgrep --smart-case`, so the arguments are
a pattern and, optionally, files and directories: `:grep -w TODO src`. Where `rg` is not
installed, and 'grepprg' has its default, guru runs `grep -rnIH -D skip` with the same
arguments instead, in the working directory when they name only a pattern (a pattern given
with `-e` or `-f` is not counted as a file, and the value of an option such as `-m 5` is not
either). `-H` names the file on every line, also when only one file is searched, and devices
and FIFOs are skipped, as reading one could wait forever.

#### `:grepa[dd][!] {arguments}` {#:grepadd} {#:grepa}

The same, but adds the places to the current list instead of making a new one; the current
entry of that list stays. Without a current list, it makes one, as `:grep` does.

#### `:mak[e][!] [arguments]` {#:make} {#:mak}

Runs ['makeprg'](#) (`make` by default) with `[arguments]` in the background and makes a new
list of the errors its output names: `:make test`, or with 'makeprg' set to `cargo build
--message-format=short`, `:make`.

The command runs as `{shell} -c ({command}) 2>&1` with ['shell'](#), in the working
directory, so its error output is part of its output. `$*` in 'grepprg' or 'makeprg' stands
for the arguments; without it, they are added at the end. `%` and `#` in the arguments are
the current and alternate file names, quoted for the shell ([cmdline-special](#)). A file name
in the output is read from the working directory the command ran in, unless it is absolute.

While the command runs, a buffer named "[Job {N}] {command}" collects its output, and the
quickfix window (or for `:lgrep` and `:lmake`, the location list window) shows it as it
comes, 10 lines high below the last window, while the cursor stays where it was. The list
fills as the output comes, and the first valid entry becomes current. `CTRL-C` {#job-CTRL-C}
in the window stops the command. When it ends:

- If the list has valid entries, the window shows the list, and guru goes to the current
  entry (for a new list, its first valid entry), unless the command was given with `!` or a
  key was typed since it was given ([diff-jobs](#)). Otherwise the message says how many
  entries there are: ":grep TODO: 3 entries".
- If it has none, the window keeps the output, and the message says how the command ended:
  ":make: no entries (exited 2)".

The output ends with how the command ended: "[exited 0]", "[killed by signal 9]",
"[stopped]", or why it could not run. [`:Job view`](#:Job-view) shows it again.

A new `:grep` or `:make` for the same list stops the one before it. Inside
[`:global`](#), [`:normal`](#), or [`:cdo`](#), the command waits for it, as in Vim, and so
do typed keys; when it ends, guru goes to the current entry unless the command was given
with `!`, and then the command goes on. `CTRL-C` stops the job and the command that waits
for it. The same goes for the commands after it on a line, after `|`, and for what comes
after a write or a jump to another file on one, as in Vim: `:make | cnext` goes to the second
error once the first is known, and `:cfdo %s/old/new/g | update | bdelete` writes each file
before its buffer is deleted. A command that fails, such as a write that cannot be made,
ends the rest of its line.

The output a command may give is limited, 64 MiB by default (`[grep] output_limit_mib` and
`[make] output_limit_mib`, see [config-grep](#)): past the limit, guru stops the command,
keeps the list it has, and says so. Error formats read only the first 64 KiB of a line; the
job's buffer keeps the whole line ([diff-quickfix](#)). The command runs in a process group
of its own, and stopping it kills every process it started. A line of output that is not
UTF-8 is read as ISO-8859-1, by itself.

## Error formats {#error-formats} {#errorformat}

An error format is a Perl pattern ([perl-patterns](#)), checked as search patterns are, that
recognizes one kind of line in a program's output. These named groups give the parts of the
entry; each is optional:

| Group | Gives |
|-------|-------|
| `file` | the file name |
| `line`, `col` | the line and column, counting from 1 |
| `end_line`, `end_col` | the end of the range the entry covers |
| `type` | the kind: a word starting with `e` (or `fatal error`) is an error, `w` a warning, `i` info, and `n` or `h` a note |
| `message` | the message |

A pattern needs a `file` or a `message` group, and a group with another name is an error.
The formats are tried in order on each line, and the first that matches makes the entry; an
entry is valid when it has a file.

A format may also have a continuation pattern: the lines after a line the format
recognized that the continuation pattern matches belong to the same entry. Their `message`
group (or the whole line) is added to the message on a line of its own, and their other
groups fill in what the entry lacks. In the quickfix window and in `:clist`, the lines of a
message are joined with spaces.

guru has these formats built in:

| Name | Recognizes |
|------|------------|
| `vimgrep` | `file:line:col:text`, as `rg --vimgrep` and `grep -n --column` print |
| `grep` | `file:line:text`, as `grep -n` prints |
| `gcc` | GCC and Clang: `main.c:3:5: error: expected ';'` |
| `rustc` | rustc and Cargo with `--message-format=short`: `src/main.rs:3:5: error[E0425]: ...` |
| `go` | the Go compiler, `go vet`, and `go test`: `./main.go:3:5: undefined: x` |
| `python` | Python tracebacks: `File "app.py", line 3, in main`, with the line of code after it |
| `typescript` | `tsc`: `src/app.ts(3,5): error TS2322: ...` |

`:grep` uses `vimgrep` and `grep`, and the `grep` format alone when it runs `grep -rnIH` in
place of `rg`. `:make` uses `gcc`, `rustc`, `go`, `python`, and `typescript`.

#### Configuration {#config-grep} {#config-make}

The `[grep]` and `[make]` sections of the configuration file ([guru-config](#)) set the
program, the formats, and the limit of each:

```toml
[make]
program = "cargo build --message-format=short"
error_formats = ["rustc", "mytool"]
output_limit_mib = 16

[[make.custom_formats]]
name = "mytool"
pattern = '^(?<file>[^:]+):(?<line>\d+): (?<type>\w+): (?<message>.*)$'

[[make.custom_formats]]
name = "pytest"
pattern = '^(?<file>[^:\s]+\.py):(?<line>\d+): (?<message>.*)$'
continuation = '^\s{4,}(?<message>\S.*)$'
```

| Key | Contents |
|-----|----------|
| `program` {#config-grep.program} {#config-make.program} | The value of ['grepprg'](#) or ['makeprg'](#) |
| `error_formats` {#config-grep.error_formats} {#config-make.error_formats} | The names of the formats to use, in order: built-in ones or custom ones of either section |
| `custom_formats` {#config-grep.custom_formats} {#config-make.custom_formats} | Formats of your own: a `name`, a `pattern`, and optionally a `continuation` pattern; a custom format with a built-in name takes its place |
| `output_limit_mib` {#config-grep.output_limit_mib} {#config-make.output_limit_mib} | The most output the command may give, from 1 to 65536 (default 64) |

A pattern that is not valid is reported with where it is, and that section keeps its
default formats.

## Jobs {#jobs}

`:grep` and `:make` run as jobs. guru keeps the jobs that run and the last 10 that ended,
with their output, and numbers them from 1 in each session.

#### `:Job [list]` {#:Job} {#:Job-list}

Lists the jobs: their number, their state ("running", "exited 0", "stopped", and so on), the
list they fill, and the command.

#### `:Job stop [N]` {#:Job-stop}

Stops job `[N]`, or the newest job that runs.

#### `:Job view [N]` {#:Job-view}

Shows the output of job `[N]`, or of the newest job, in the window of the list it fills, and
goes to its last line. The quickfix and location list windows and a job's window keep their
buffers when they close, even with ['nohidden'](#), as Vim's quickfix buffer does;
`:bdelete` empties a job's buffer, and after `:bwipeout`, `:Job view` says its output is
gone. `<Tab>` completes the actions and the numbers of the jobs.
