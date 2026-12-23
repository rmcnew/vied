# Crash recovery {#recovery} {#recovery.md} {#crash-recovery}

vied keeps no swap files. Every change to a buffer is appended to a journal as soon as it is
made, and the journal is flushed to disk after one second without edits
(`[files] journal_sync_ms` in the [configuration](#vied-config)). The recovery data of a
file is a snapshot of its text plus that journal.

If vied is killed, crashes, or loses its terminal, the next `vied FILE` finds the recovery data
and asks whether to recover it, delete it, open the file without recovering, or show the
differences. The question says whether every edit was kept and warns if the file changed
since. If another vied is editing the file, it offers to open it read-only, edit it anyway, or
quit. Choosing "open without recovering" keeps the data until the buffer's first change
replaces it.

{#recovery-diff} "Show differences" opens the recovered text in a read-only buffer named
`[recovered] {file}`, in a window on the left, and compares it with the file in
[diff mode](#diff-mode): [`do`](#) takes a change from the recovered text. As with "open
without recovering", the recovery data stays until the buffer's first change replaces it.

`vied -r` lists the recovery data and exits. `vied -r FILE` recovers without asking.

#### `:rec[over][!] [file]` {#:recover} {#:rec}

Recovers the current file, or `file`, from its recovery data without asking. Without `!`, a
buffer with changes is not replaced: "E37: No write since last change".

## Where recovery data is kept {#recovery-dir}

Recovery data lives in `$XDG_STATE_HOME/vied/recovery/`, never next to the file, and only for
buffers with a file name. Saving a file or discarding its changes removes its recovery data,
and so does quitting normally.

Recovery directories and files must belong to the user. vied gives them modes 0700 and 0600
again if they have others, and refuses data that belongs to someone else. Recovery data larger
than four times `[files] max_file_size_mib` is reported instead of read.

When edits cannot be protected (a full disk, for example), the status line shows
`[unprotected]`, and a warning repeats at most once a minute.

## The skip list {#recovery-skip} {#persist-skip}

Files in temporary and shared-memory directories (`/tmp`, `/var/tmp`, `$TMPDIR`, `/dev/shm`,
`/run/user`, also when reached through a symbolic link) often hold secrets, so their recovery
data stays in `$XDG_RUNTIME_DIR`, which is cleared on reboot. Where there is no runtime
directory (macOS), recovery is off for them. `[persist] skip` in the configuration replaces
the list.

A buffer's edits are journaled only once vied knows whether its file is on the list; a file
whose environment cannot be reached counts as on it. Text yanked or deleted in such a file is
not copied to the system clipboard by `clipboard=unnamed` or `unnamedplus` (see
['clipboard'](#)), and command lines and search patterns typed while it is edited are not kept
between sessions ([state-file](#)).
