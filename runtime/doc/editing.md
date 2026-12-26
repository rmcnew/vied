# Editing files {#editing-files} {#editing.md}

A buffer holds the text of a file while it is edited. Windows show buffers; see
[windows](#) for windows, tab pages, and the buffer list.

## Editing a file {#edit-a-file}

#### `:e[dit][!] [++opt] [file]` {#:edit} {#:e} {#:edit_f} {#E37}

Edits `file`, or reads the current file again. Without `!`, a buffer with changes is kept as
a hidden buffer when ['hidden'](#) is on (the default); with 'hidden' off it is "E37: No write
since last change (add ! to override)". With `!`, the changes of the current buffer are
discarded. `:e!` alone reads the file again, discarding the changes.

`++enc={name}` reads the file in another encoding, and `++bin` or `++nobin` sets
['binary'](#) for it. guru knows UTF-8, ISO-8859-1 (`latin1`), UTF-16 (`utf-16`, big-endian,
and `utf-16le`), and the encodings of the Encoding Standard by name (`cp1252`, `shift_jis`,
`koi8-r`, ...).

Names may contain `%` for the current file and `#` for the alternate file
(`:help cmdline-special`), and `~/` for the home directory.

#### `:ene[w][!]` {#:enew} {#:ene}

Edits a new, empty buffer with no name.

#### `CTRL-G` {#CTRL-G} {#:f} {#:file}

`CTRL-G` and `:f[ile]` show the file name, whether it changed, the number of lines, and the
cursor's position.

`:f[ile] {name}` renames the buffer; the old name becomes the [alternate file](#alternate-file).
The buffer is then marked `[Not edited]`: the file of the new name was not read, so `:w` does
not overwrite it if it exists ("E13: File exists (add ! to override)") until it has been
written once. A name that another loaded buffer has, or one a window shows, is refused
("E95: Buffer with this name already exists") {#E95}; a buffer that has the name but is not
loaded is forgotten.

#### `:[line]r[ead] [++opt] [file]` {#:read} {#:r}

Inserts `file` (the current file without a name) below `[line]`, the cursor line by default.
`:0r` inserts above the first line.

## Writing {#writing} {#save-file}

#### `:[range]w[rite][!] [++enc={name}] [file]` {#:write} {#:w} {#E212} {#E45} {#E13} {#E139}

Writes the buffer, or the lines of `[range]`, to its file or to `file`, in the encoding
`++enc` names or else in ['fileencoding'](#). A file with
['readonly'](#) set needs `!` ("E45: 'readonly' option is set (add ! to override)"); so does
writing to another existing file ("E13: File exists (add ! to override)"). A file that changed
on disk since it was read is not overwritten without `!` (see [timestamp](#)). A file that
another loaded buffer holds is not written at all ("E139: File is loaded in another buffer").

`:w >> {file}` is not available yet; for `:w !{cmd}` see [:w_c](#).

#### `:sav[eas][!] {file}` {#:saveas} {#:sav}

Writes the buffer to `file`, which becomes the buffer's name; the old name becomes the
alternate file. The buffer takes the name before it is written, as in Vim, so after a failed
write it is `[Not edited]` (see [:file](#)). A file that another loaded buffer holds gives E139.

#### `:[range]up[date][!] [file]` {#:update} {#:up}

As `:write`, but only when the buffer has changes.

#### `:wa[ll][!]` {#:wall} {#:wa} {#E141}

Writes every buffer with changes that has a file name. A changed buffer without a name gives
"E141: No file name for buffer {N}", for the first such buffer in the buffer list; the others
are written all the same, and `:wqa` and `:xa` do not quit.

#### `:q[uit][!]` {#:quit} {#:q} {#E162}

Closes the current window; the last window quits guru. Without `!` guru does not quit while a
buffer has changes ("E37: No write since last change", or "E162: No write since last change
for buffer "name"" for a hidden one). With `!` the changes are discarded. `:{N}q` closes
window `{N}`.

#### `:qa[ll][!]` {#:qall} {#:qa} {#:quitall} {#:quita}

Quits guru, unless a buffer has changes; with `!` they are discarded.

#### `:[range]wq[!] [file]` {#:wq}

Writes the buffer and closes the window, as `:write` then `:quit`. If the text changes while
the file is being written (by keys typed during a slow write), the window stays open, the
change is kept, and an error says why.

#### `:[range]x[it][!] [file]` {#:xit} {#:x} {#:exit} {#:exi} {#ZZ}

Like `:wq`, but writes only when the buffer has changes. `ZZ` is the same as `:x`.

#### `ZQ` {#ZQ}

The same as `:q!`.

#### `:wqa[ll][!]` {#:wqall} {#:wqa} {#:xall} {#:xa}

Writes every buffer with changes and quits.

## How files are written {#safe-write}

A file is written to a temporary file in its directory, synced, and renamed over the
original, keeping its owner, group, and permissions; if anything fails, the original is left
as it was. Files with several hard links, whose owner, group, or permissions cannot be set on
a new file, or in a directory guru may not write to, are written in place after a backup copy
is made; if that write fails, the original is restored from the backup.
The backup copy is readable by its owner only. For a remote file it is made beside the file,
or in the remote home when guru may not write in the file's directory, and is removed once
the write has succeeded.
An in-place write opens the file once, without following a symbolic link, and stops if the
path no longer names the file it examined.

A buffer emptied by editing is written as an empty file.

## Encodings and line endings {#encoding} {#E513}

A file is read as UTF-8 if it is valid UTF-8, as UTF-16 if it starts with a UTF-16 byte order
mark, and otherwise as ISO-8859-1, which reads any file. ['fileencoding'](#) shows the
encoding and decides the encoding of the next write; a character the encoding cannot
represent fails the write with E513, and `:w ++enc=utf-8` then writes UTF-8. guru reads
files up to `[files] max_file_size_mib` (see [guru-config](#)).

When every line of a file ends in CR LF, ['fileformat'](#) is `dos`: the CRs are removed when
reading and restored when writing. A CR elsewhere is ordinary text. ['endofline'](#) records
whether the last line ended in a line break, and ['fixendofline'](#) adds one when writing.

## Binary files {#binary-files} {#edit-binary}

With ['binary'](#) set, by `-b`, `++bin`, or `:set binary`, a file is read and written byte
for byte: no encoding is applied, every CR stays, and no final line break is added. A file
whose first 8 KiB contain a NUL byte is opened with 'binary' set, and a message says so.

## Changes made by others {#timestamp} {#timestamps} {#W11} {#W12} {#E211}

guru notices when another program changes an open file: when the terminal regains focus, when
the file system reports the change, and at `:checktime`. With ['autoread'](#) on (the default)
an unchanged buffer is read again; otherwise guru asks whether to keep the buffer or load the
file (W11, or W12 when the buffer also has changes). A file that was deleted gives "E211: File
"name" no longer available".

#### `:checkt[ime]` {#:checktime} {#:checkt}

Checks the current window's file for changes made by others now.

Keys typed while a file is being read wait until it has been read. `CTRL-C` then drops the
waiting keys; the buffer cannot be changed until its file has been read.
