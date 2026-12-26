# Windows, tab pages, and buffers {#windows} {#windows.md} {#window}

A window shows a buffer. Each window has its own cursor, scroll position, [jump list](#jumplist),
window-local options, and working directory if `:lcd` set one. A tab page is a layout of
windows; the tab line at the top shows the tab pages as ['showtabline'](#) says. Every window
has a status line unless ['laststatus'](#) leaves it out for the last one.

## The status line {#status-line} {#config-statusline}

A window's status line shows, from the left: the mode (in the current window only), the
file name, and flags (`[+]` for changes, `[Help]`, `[RO]` for a file guru may not write,
`[New]` for a file not written yet, and `[unprotected]` while edits would be lost by a
crash, see [recovery](#)); and at the right: ['filetype'](#), the file's encoding and line
ending (`utf-8[unix]`), and the cursor's line and column with where the window is in the
buffer (`12,5-9  Top`), as Vim's ruler shows them. In a Git repository, the branch and the
file's status follow the flags ([statusline-git](#)). A window too narrow for all of it leaves
out the encoding, then the file type, then the Git status, then the mode.

The `[statusline]` table of the configuration file chooses the components and their order,
`left` {#config-statusline.left} for the left side and `right` {#config-statusline.right} for
the right:

```toml
[statusline]
left = ["mode", "file", "flags"]
right = ["filetype", "position"]
```

The components are `mode`, `env` (the environment of a file that is not local, with its
connection's state unless connected: `ssh://build-01 [disconnected]`, see [remote](#)), `file`,
`flags`, `filetype`, `encoding`, `position`, `diagnostics` {#statusline-diagnostics} (the
buffer's diagnostics from language servers, counted by severity: `E2 W1`, see
[lsp-diagnostics](#)), `lsp` {#statusline-lsp} (in the current window, what a language
server reports it is doing), and `git` {#statusline-git} (the branch with the commits it is
ahead and behind, and the file's status letter: `main ↑1 M`; `Git off: untrusted` in a
project that is not trusted; see [git-status](#)). `diagnostics` and `lsp` are at the right by
default, before `filetype`, and show nothing without a language server; `git` is at the left,
after `flags`, and shows nothing outside a repository. A name guru does not know is an error, and that side
keeps its default.

## Splitting {#opening-window}

#### `:[N]sp[lit] [++opt] [file]` {#:split} {#:sp} {#CTRL-W_s} {#CTRL-W_S} {#CTRL-W_CTRL-S}

Splits the current window in two, the new one above (below with ['splitbelow'](#)), `[N]`
lines high, and edits `file` in it. `CTRL-W s` is the same. With ['equalalways'](#), the
windows are then made the same size. Without room: {#E36} "E36: Not enough room".

#### `:[N]vs[plit] [++opt] [file]` {#:vsplit} {#:vs} {#CTRL-W_v} {#CTRL-W_CTRL-V}

Splits the window vertically, the new one on the left (right with ['splitright'](#)).

#### `:[N]new` {#:new} {#CTRL-W_n} {#CTRL-W_CTRL-N}

Splits the window and edits an empty buffer in the new one; `:vne[w]` {#:vnew} {#:vne} does
the same vertically.

#### `CTRL-W ^` {#CTRL-W_^} {#CTRL-W_CTRL-^}

Splits the window and edits the alternate file, or buffer `[count]`.

#### `:vert[ical] {cmd}` {#:vertical} {#:vert}

Runs `{cmd}`, splitting vertically where it would split horizontally.

## Closing {#closing-window}

#### `:clo[se][!]` {#:close} {#:clo} {#CTRL-W_c} {#E444}

Closes the current window, or window `[count]`; the buffer stays loaded, as with
['hidden'](#). The last window cannot be closed: "E444: Cannot close last window".

#### `:hid[e]` {#:hide} {#:hid}

Closes the current window and hides its buffer, even with 'hidden' off.

#### `CTRL-W q` {#CTRL-W_q} {#CTRL-W_CTRL-Q}

Quits the current window, as `:quit` does.

#### `:on[ly][!]` {#:only} {#:on} {#CTRL-W_o} {#CTRL-W_CTRL-O}

Closes every other window of the tab page. A window whose buffer has changes stays open when
'hidden' is off, unless `!` is given.

#### `CTRL-W z` {#CTRL-W_z}

Closes the preview window; guru has none, so it does nothing.

## Moving between windows {#window-move-cursor}

| Keys | Go to |
|------|-------|
| {#CTRL-W_h} `CTRL-W h` `CTRL-W <Left>` `CTRL-W CTRL-H` | the `[count]`th window to the left |
| {#CTRL-W_j} `CTRL-W j` `CTRL-W <Down>` | the window below |
| {#CTRL-W_k} `CTRL-W k` `CTRL-W <Up>` | the window above |
| {#CTRL-W_l} `CTRL-W l` `CTRL-W <Right>` | the window to the right |
| {#CTRL-W_w} `CTRL-W w` `CTRL-W CTRL-W` | the next window, or window `[count]` |
| {#CTRL-W_W} `CTRL-W W` | the previous window |
| {#CTRL-W_t} `CTRL-W t` | the top-left window |
| {#CTRL-W_b} `CTRL-W b` | the bottom-right window |
| {#CTRL-W_p} `CTRL-W p` | the previously used window |
| {#CTRL-W_:} `CTRL-W :` | starts the command line, as `:` does |

## Moving windows {#window-moving}

| Keys | Meaning |
|------|---------|
| {#CTRL-W_r} `CTRL-W r` | rotates the windows of the row or column downward or rightward |
| {#CTRL-W_R} `CTRL-W R` | rotates them upward or leftward |
| {#CTRL-W_x} `CTRL-W x` | exchanges the window with the next one, or with window `[count]` |
| {#CTRL-W_K} `CTRL-W K` | moves the window to the top, at full width |
| {#CTRL-W_J} `CTRL-W J` | moves it to the bottom |
| {#CTRL-W_H} `CTRL-W H` | moves it to the far left, at full height |
| {#CTRL-W_L} `CTRL-W L` | moves it to the far right |
| {#CTRL-W_T} `CTRL-W T` | moves it to a new tab page |

Windows that `CTRL-W r`, `CTRL-W R`, and `CTRL-W x` move keep the size of their text, as in
Vim.

## Window size {#window-resize}

| Keys or command | Meaning |
|-----------------|---------|
| {#CTRL-W_=} `CTRL-W =` | makes all windows the same size |
| {#CTRL-W_+} `CTRL-W +` | makes the window `[count]` lines higher |
| {#CTRL-W_-} `CTRL-W -` | makes it `[count]` lines lower |
| {#CTRL-W__} `CTRL-W _` | sets its height to `[count]`, as high as possible by default |
| {#CTRL-W_>} `CTRL-W >` | makes it `[count]` columns wider |
| {#CTRL-W_<} `CTRL-W <` | makes it `[count]` columns narrower |
| {#CTRL-W_bar} `CTRL-W \|` | sets its width to `[count]`, as wide as possible by default |
| {#:resize} {#:res} `:res[ize] [+-]N` | sets the height to `N` lines, or changes it by `N`; `:vertical resize` sets the width |

A window gets the room it is given from the windows after it, then from those before it, down
to one line or column each. A window that becomes current is made at least ['winheight'](#)
lines high and ['winwidth'](#) columns wide, as far as there is room, and making the windows
the same size leaves it that big. A window at the right edge has no separator and can be one
column wide; a window at the bottom can be one line high when ['laststatus'](#) leaves out its
status line.

#### `:[count]winc[md] {arg}` {#:wincmd} {#:winc}

The same as `CTRL-W {arg}`.

## Tab pages {#tab-page} {#tabpage}

| Keys or command | Meaning |
|-----------------|---------|
| {#:tabnew} {#:tabnew_f} `:[N]tabnew [file]` | opens a tab page after the current one, or after tab page `[N]`, editing `file` or an empty buffer |
| {#:tabedit} {#:tabe} `:[N]tabe[dit] [file]` | the same |
| {#:tabclose} {#:tabc} `:tabc[lose][!] [N]` | closes the current tab page, or tab page `[N]`; the last one cannot be closed: {#E784} "E784: Cannot close last tab page" |
| {#:tabonly} {#:tabo} `:tabo[nly][!]` | closes every other tab page |
| {#:tabnext} {#:tabn} {#gt} `:tabn[ext]` `gt` | goes to the next tab page, wrapping around; `{N}gt` and `:tabnext {N}` go to tab page `{N}` |
| {#:tabprevious} {#:tabp} {#:tabNext} {#:tabN} {#gT} `:tabp[revious] [N]` `:tabN[ext]` `gT` | goes `[N]` tab pages back |
| {#:tabfirst} {#:tabfir} {#:tabrewind} {#:tabr} `:tabfir[st]` `:tabr[ewind]` | goes to the first tab page |
| {#:tablast} {#:tabl} `:tabl[ast]` | goes to the last tab page |
| {#:tabmove} {#:tabm} `:tabm[ove] [N]` | moves the tab page after tab page `[N]` (0 first, `$` or nothing last); `+N` and `-N` move it relative to where it is |
| {#:tabs} `:tabs` | lists the tab pages and their windows |

## The working directory {#current-directory}

The current directory is the window's (`:lcd`), else the tab page's (`:tcd`), else the
global one.

| Command | Meaning |
|---------|---------|
| {#:cd} {#:chdir} {#:chd} `:cd [dir]` `:chd[ir]` | changes the global directory; `:cd` alone goes home and `:cd -` to the previous directory |
| {#:tcd} {#:tc} {#:tchdir} {#:tch} `:tc[d] [dir]` `:tch[dir]` | changes the directory of the tab page |
| {#:lcd} {#:lc} {#:lchdir} {#:lch} `:lc[d] [dir]` `:lch[dir]` | changes the directory of the window |
| {#:pwd} {#:pw} `:pw[d]` | shows the current directory |

## The buffer list {#buffer-list} {#buffers}

Every file opened gets a buffer with a number. A buffer that is not shown can stay loaded, as
a hidden buffer: ['hidden'](#) is on by default, so abandoning a buffer with changes keeps them.
Buffers such as help pages are not in the list (unlisted), nor are the buffers of files that
a mark or jump of an earlier session names, until they are shown ([state-file](#)).
{#unlisted-buffer}

#### `:ls[!] [flags]` {#:ls} {#:buffers} {#:buffers!} {#:files} {#:files!}

`:ls`, `:buffers`, and `:files` list the buffers: the number; `u` for an unlisted buffer;
`%` for the current buffer or `#` for the alternate one; `a` if a window shows it or `h` if it
is loaded but hidden; `-` if ['modifiable'](#) is off or `=` if ['readonly'](#) is set; `x` if
reading it failed or `+` if it has changes; then the name and the cursor line. `!` includes
unlisted buffers. `[flags]` show only the buffers with those flags: `u`, `%`, `#`, `a`, `h`,
`-`, `=`, `+`, and `x`.

#### `:[N]b[uffer][!] [N]` {#:buffer} {#:b} {#E86} {#E94} {#E93}

Edits buffer `[N]`, `%`, `#`, or the buffer whose name matches the argument: the whole name
first, then its start, then its end, then anywhere in it, with `*` and `?` as wildcards.
Buffers in the list are tried before unlisted ones. Several matches are "E93: More than one
match for {name}".

| Command | Edits |
|---------|-------|
| {#:bnext} {#:bn} `:[N]bn[ext][!] [N]` | the `[N]`th next buffer in the list, wrapping around |
| {#:bprevious} {#:bp} {#:bNext} {#:bN} `:[N]bp[revious][!] [N]` `:bN[ext]` | the `[N]`th previous buffer |
| {#:bfirst} {#:bf} `:bf[irst]` | the first buffer in the list |
| {#:blast} {#:bl} `:bl[ast]` | the last buffer in the list |
| {#CTRL-^} `CTRL-^` | the [alternate file](#alternate-file), or buffer `[count]` |

#### `:[N]bd[elete][!] [N...]` {#:bdelete} {#:bd} {#E89}

Unloads buffers and takes them out of the list; windows that show them show another buffer.
A buffer with changes needs `!` ("E89: No write since last change for buffer N (add ! to
override)"). Buffers are named by number, name, or a range `N,M`.

#### `:[N]bw[ipeout][!] [N...]` {#:bwipeout} {#:bw}

As `:bdelete`, but forgets the buffers altogether: their marks and options too.

#### `:bad[d] {file}` {#:badd} {#:bad}

Adds `file` to the buffer list without loading it.

## The alternate file {#alternate-file}

Each window remembers the file it edited before the current one: the alternate file, which
`CTRL-^` edits and `#` names on the command line.

## Using the mouse {#mouse-using} {#mouse}

Where ['mouse'](#) allows it:

- A click of the left button puts the cursor on the character under the pointer, making its
  window current. Right of the end of a line, the cursor goes to the last character, or in
  Insert mode after it; below the last line, to the last line. In the gutter, it goes to the
  start of the row. A click ends Visual mode. In Insert mode it starts a new insert for `.`
  and undo, as a cursor key does, and a click in another window ends Insert mode first.
- Dragging with the left button selects text in Visual mode, from where the button went down.
- Dragging a status line moves it up or down, and dragging the separator between windows side
  by side moves it left or right. A click on a status line makes its window current.
- The wheel scrolls the window under the pointer three lines, as `CTRL-E` and `CTRL-Y` do,
  whichever window is current; sideways, six columns when ['wrap'](#) is off.
- The right and middle buttons do nothing.

With Shift held, most terminals select text themselves, so that it can be copied to the
system clipboard as in any other program.
