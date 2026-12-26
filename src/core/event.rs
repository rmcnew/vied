//! What reaches the core, and what the core asks for (design §4.3).
//!
//! The core is a function from events to effects: the event loop feeds it [`Event`]s and
//! dispatches the [`Effect`]s it returns. It never waits for a service.

use std::fmt;
use std::time::Duration;

use crate::core::buffer::{BufferId, FileMetadata, Fingerprint, Revision, SaveFormat};
use crate::core::keymap::{KeyInput, MapDefinition};
use crate::core::location::{EnvPath, Location};
use crate::core::options::{OptionId, OptionValue};
use crate::core::text::{Text, Transaction};

/// Input from the terminal, already decoded by the UI layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    /// A key press.
    Key(KeyInput),
    /// Bracketed paste: text pasted as one event.
    Paste(String),
    /// The terminal changed size.
    Resize {
        /// Columns.
        width: u16,
        /// Rows.
        height: u16,
    },
    /// The terminal gained focus.
    FocusGained,
    /// The terminal lost focus.
    FocusLost,
    /// The mouse was used, with reporting on ('mouse').
    Mouse(MouseInput),
}

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    /// The left button.
    Left,
    /// The right button.
    Right,
    /// The middle button.
    Middle,
}

/// What the mouse did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseAction {
    /// A button went down.
    Press(MouseButton),
    /// The mouse moved with a button down.
    Drag(MouseButton),
    /// A button came up.
    Release(MouseButton),
    /// The wheel turned up.
    ScrollUp,
    /// The wheel turned down.
    ScrollDown,
    /// The wheel was pushed left.
    ScrollLeft,
    /// The wheel was pushed right.
    ScrollRight,
}

/// A mouse event at a cell of the screen; rows and columns count from 0 at the top left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MouseInput {
    /// What happened.
    pub action: MouseAction,
    /// The column.
    pub column: u16,
    /// The row.
    pub row: u16,
    /// The modifier keys held.
    pub modifiers: crate::core::keymap::Modifiers,
}

/// Identifies a timer that the core asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TimerId(pub u64);

/// Why the editor is shutting down from outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownReason {
    /// SIGTERM.
    Terminate,
    /// SIGHUP: the terminal went away.
    Hangup,
}

/// Why a file could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadFailureKind {
    /// The file does not exist.
    NotFound,
    /// The user may not read it.
    PermissionDenied,
    /// The path is a directory.
    IsDirectory,
    /// The file changed while it was being read, twice in a row.
    KeptChanging,
    /// The file is larger than the configured limit (`[files] max_file_size_mib`).
    TooLarge,
    /// The file service's queue was full, so the file was not read.
    Busy,
    /// Anything else.
    Other,
}

/// A file that could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadFailure {
    /// The kind of failure.
    pub kind: LoadFailureKind,
    /// A description of the cause, for messages.
    pub detail: String,
}

/// A file that was read.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedFile {
    /// Its decoded text.
    pub text: Text,
    /// What was learned while decoding it.
    pub metadata: FileMetadata,
    /// Its size in bytes.
    pub bytes: u64,
}

/// What a write may replace (`:help :w`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overwrite {
    /// Whatever the file holds (`:w!`).
    Always,
    /// The file as last read or written, or no file if there was none; a file changed by
    /// someone else fails the write (`:w`).
    IfUnchanged(Option<Fingerprint>),
    /// Nothing: the file must not exist (`:w {file}` naming another file).
    Never,
}

/// A request to write a buffer's text to a file.
#[derive(Debug, Clone, PartialEq)]
pub struct WriteRequest {
    /// The buffer.
    pub buffer: BufferId,
    /// The file.
    pub location: Location,
    /// The text, an O(1) copy.
    pub text: Text,
    /// The revision of the text.
    pub revision: Revision,
    /// How the text becomes bytes.
    pub format: SaveFormat,
    /// What the write may replace.
    pub overwrite: Overwrite,
    /// The file is on the persistence skip list, so a backup made for an in-place write goes
    /// to the runtime directory (G26).
    pub skip_listed: bool,
    /// Make the directories the file is in that do not exist yet, as an agent's write of a
    /// new file expects (review M8 H-3); `:w` leaves them to the user, as Vim does.
    pub create_dirs: bool,
}

/// A file that was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrittenFile {
    /// The file as written.
    pub fingerprint: Fingerprint,
    /// The number of bytes written.
    pub bytes: u64,
    /// Whether the file did not exist before.
    pub created: bool,
    /// Whether the user may not write the file any more.
    pub read_only: bool,
}

/// Why a file could not be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteFailure {
    /// The file changed since it was read or written.
    Changed,
    /// The file was created by someone else after editing started.
    Created,
    /// The file exists, and the write named another file (E13).
    Exists,
    /// A character cannot be represented in the file's encoding (E513).
    Unencodable {
        /// Its line, counted from 1.
        line: usize,
    },
    /// The user may not write the file or create it (E212).
    PermissionDenied {
        /// The cause.
        detail: String,
    },
    /// The file system is full (E514).
    StorageFull {
        /// The cause.
        detail: String,
    },
    /// The file service could not take the request.
    Busy,
    /// Anything else.
    Other {
        /// The cause.
        detail: String,
    },
}

/// A change to a buffer's file made by someone else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalChange {
    /// The contents changed.
    Changed(Fingerprint),
    /// The file is gone.
    Deleted,
    /// The modification time changed but the contents did not; the fingerprint is updated.
    Touched(Fingerprint),
}

/// A long-running part of the editor that the core sends work to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceName {
    /// The file service.
    Files,
    /// The clipboard service.
    Clipboard,
}

impl fmt::Display for ServiceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ServiceName::Files => "file service",
            ServiceName::Clipboard => "clipboard service",
        })
    }
}

/// A reply or notification from a service.
#[derive(Debug, Clone, PartialEq)]
pub enum ServiceMessage {
    /// A file is being read.
    LoadProgress {
        /// The buffer the file is read into.
        buffer: BufferId,
        /// Bytes read so far.
        bytes: u64,
        /// The file size, if known.
        total: Option<u64>,
    },
    /// Reading a file finished.
    FileLoaded {
        /// The buffer the file was read into.
        buffer: BufferId,
        /// The text, or why it could not be read.
        result: Result<LoadedFile, LoadFailure>,
    },
    /// A service could not accept a request because its queue was full.
    Busy {
        /// The service.
        service: ServiceName,
    },
    /// A file was written, or could not be, in reply to [`Effect::WriteFile`].
    FileWritten {
        /// The buffer written.
        buffer: BufferId,
        /// The revision of the text that was written.
        revision: Revision,
        /// Where it was written.
        location: Location,
        /// What happened.
        result: Result<WrittenFile, WriteFailure>,
    },
    /// A check found that a buffer's file changed on disk (`:help timestamp`).
    FileChanged {
        /// The buffer.
        buffer: BufferId,
        /// What changed.
        change: ExternalChange,
    },
    /// Something happened to a watched file; the editor checks it.
    FileTouched {
        /// The buffer.
        buffer: BufferId,
    },
    /// The system clipboard's text, in reply to [`Effect::ReadClipboard`]; `None` if it
    /// could not be read.
    ClipboardText {
        /// The selection that was read.
        selection: ClipboardSelection,
        /// The number of the read, from [`Effect::ReadClipboard`].
        request: u64,
        /// The text.
        text: Option<ClipboardText>,
    },
    /// The system clipboard could not be set; the text is returned so that it can be sent
    /// through the terminal instead.
    ClipboardWriteFailed {
        /// The selection.
        selection: ClipboardSelection,
        /// The text.
        text: ClipboardText,
    },
    /// The answer to [`Effect::LoadUndo`] (plan M9.1).
    UndoRead {
        /// The buffer.
        buffer: BufferId,
        /// Its revision when the file was read; a buffer changed since keeps its history.
        revision: Revision,
        /// What was found.
        result: UndoRead,
    },
    /// The answer to [`Effect::FindRecovery`].
    RecoveryFound {
        /// The buffer.
        buffer: BufferId,
        /// The user asked for recovery (`:recover`, `guru -r`).
        explicit: bool,
        /// What was found; `None` if there is no recovery data.
        found: Option<Box<FoundRecovery>>,
    },
    /// Whether a file is on the persistence skip list (D38, G26), checked against the path as
    /// given and its canonical form. Sent before the result of reading or writing it.
    FileClassified {
        /// The buffer.
        buffer: BufferId,
        /// The file read or written.
        location: Location,
        /// The file is on the skip list.
        skip_listed: bool,
    },
    /// Whether a buffer's edits are protected by recovery data (design §5.7). A problem is
    /// reported when a journal write fails, and `None` once writes succeed again.
    RecoveryStatus {
        /// The buffer.
        buffer: BufferId,
        /// Why the edits are not protected.
        problem: Option<String>,
    },
    /// The answer to [`Effect::CheckDirectory`].
    DirectoryChecked {
        /// The directory checked, as the effect named it.
        location: Location,
        /// What it is.
        check: DirectoryCheck,
    },
    /// The answer to [`Effect::LoadConfig`].
    ConfigLoaded(Box<ConfigUpdate>),
    /// The answer to [`Effect::ListDirectory`].
    DirectoryListed {
        /// The request's id, as the effect gave it.
        id: u64,
        /// The entries, or `None` if the directory could not be read.
        entries: Option<Vec<ListedEntry>>,
    },
    /// The answer to [`Effect::ListTree`].
    TreeListed {
        /// The directory, as the effect named it.
        location: Location,
        /// What it holds, or why it could not be listed.
        result: Result<crate::core::tree::TreeListing, String>,
    },
    /// The answer to [`Effect::TreeOperation`].
    TreeOperationDone {
        /// The operation, as the effect gave it.
        operation: crate::core::tree::TreeOperation,
        /// Why it failed, if it did.
        result: Result<(), String>,
    },
    /// Something changed in a directory watched with [`Effect::WatchDirectory`].
    DirectoryChanged {
        /// The directory.
        location: Location,
    },
    /// The best results of a picker opened with [`Effect::PickerOpen`], so far.
    PickerResults(Box<crate::core::picker::PickerResults>),
    /// The answer to [`Effect::PickerPreview`].
    PickerPreview(Box<crate::core::picker::Preview>),
    /// The answer to [`Effect::PickerExport`]: the items that match the query, best first,
    /// with only the part of each text that was searched (without live grep's file and line).
    PickerExported {
        /// The picker they belong to.
        id: u64,
        /// The items; at most [`crate::core::picker::MAX_PICKER_EXPORT`].
        items: Vec<crate::core::picker::PickerItem>,
        /// More items matched than were sent.
        more: bool,
    },
    /// The background search worker finished a job.
    SearchDone {
        /// The job's id.
        id: u64,
        /// What it found.
        outcome: crate::core::search::SearchOutcome,
    },
    /// A shell command started with [`Effect::RunShell`] ended, or could not be started.
    ShellDone {
        /// The job's id.
        id: u64,
        /// How it ended, or why it could not run.
        result: Result<ShellOutcome, String>,
    },
    /// A background job started with [`Effect::StartJob`] is running.
    JobStarted {
        /// The job's id.
        id: u64,
        /// The job runs its fallback command, because the program it needs cannot run.
        fallback: bool,
    },
    /// Output of a background job: whole lines, each ending in a line break, decoded as
    /// UTF-8 or else as Latin-1. The last line of the output may lack its line break.
    JobOutput {
        /// The job's id.
        id: u64,
        /// The lines.
        text: String,
    },
    /// A background job ended, after all its output was sent, or could not start.
    JobDone {
        /// The job's id.
        id: u64,
        /// How it ended, or why it could not run.
        result: Result<JobEnd, String>,
    },
    /// guru was suspended with `CTRL-Z` and has been resumed (`:help CTRL-Z`).
    Resumed,
    /// The state kept between sessions was read (design §18).
    StateLoaded {
        /// What was read; empty if there was nothing.
        state: Box<crate::core::state::SavedState>,
        /// Something the user should know: the file was damaged and set aside, or was written
        /// by a newer guru and is left alone.
        notice: Option<String>,
    },
    /// The state file, or the approved copy of a project configuration, could not be saved.
    StateSaveFailed {
        /// A user-facing error message with control characters made visible.
        message: String,
    },
    /// The syntax worker parsed a buffer ([`Effect::Parse`]).
    Parsed(Box<crate::core::syntax::SyntaxResult>),
    /// The syntax worker highlighted lines that a frame had no time for
    /// ([`Effect::Highlight`]).
    Highlighted(Box<crate::core::syntax::HighlightResult>),
    /// The result of an [`Effect::Diff`].
    DiffDone(Box<crate::core::diff::DiffDone>),
    /// An answer or a notice from the Git service.
    Git(Box<crate::core::git::GitEvent>),
    /// News from the LSP service: a server started or stopped, a response, a notification,
    /// or a request (design §11).
    Lsp(Box<crate::core::lsp::protocol::LspEvent>),
    /// News from the environment registry: connections, prompts, and containers (plan M7).
    Remote(Box<crate::core::remote::RemoteEvent>),
    /// News from the ACP service: an agent started or stopped, a session update, a request,
    /// or the end of a turn (design §16).
    Agent(Box<crate::core::agent::protocol::AgentEvent>),
    /// The answer to [`Effect::FindProjectConfig`]: the project configuration found, if any.
    ProjectConfigFound(Option<Box<crate::core::trust::ProjectConfigFile>>),
    /// The answer to [`Effect::ReadApprovedConfig`]: the copy's text, or why it could not be
    /// read.
    ApprovedConfigRead {
        /// The hash the copy is named by.
        hash: String,
        /// Its text, a [`Text`] so that debug output and logs show only its size.
        result: Result<Text, String>,
    },
    /// The answer to [`Effect::LoadTheme`].
    ThemeLoaded {
        /// The theme's name.
        name: String,
        /// The file's path, for messages.
        path: String,
        /// The file's contents, `None` if there is no such file, or why it could not be read.
        result: Result<Option<String>, String>,
    },
}

/// A shell command for the app to run (plan M2.10, design §7.6): `{shell} -c {command}`, or
/// the shell alone. It is the one place where guru runs text through a shell, because the
/// user wrote that text as shell code. Its [`Debug`] output leaves out the values of
/// `environment`, which may hold keys.
#[derive(Clone, PartialEq, Eq)]
pub struct ShellJob {
    /// The job's id, which the answer repeats.
    pub id: u64,
    /// The environment it runs in.
    pub env: crate::core::location::EnvId,
    /// The directory it runs in, if not the process's own.
    pub cwd: Option<EnvPath>,
    /// The shell ('shell').
    pub shell: String,
    /// The command for `-c`; `None` starts the shell itself (`:shell`).
    pub command: Option<String>,
    /// How it is connected.
    pub mode: ShellMode,
    /// Variables set for the command, in addition to guru's own environment: an agent's
    /// `environment` while the user signs in to it (design §16.2).
    pub environment: Vec<(String, String)>,
}

impl std::fmt::Debug for ShellJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.environment.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("ShellJob")
            .field("id", &self.id)
            .field("env", &self.env)
            .field("cwd", &self.cwd)
            .field("shell", &self.shell)
            .field("command", &self.command)
            .field("mode", &self.mode)
            .field("environment", &names)
            .finish()
    }
}

/// How a shell command is connected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellMode {
    /// With the terminal, which guru hands over while it runs (design §8.5): `:!`, `:shell`,
    /// and `K`.
    Terminal {
        /// Wait for a key once it has ended ("Press ENTER"); the key is returned. A key that
        /// the prompt ignores ([`prompt_ignores`]) is not: it waits for another.
        prompt: bool,
    },
    /// Without the terminal, with standard output and error captured together: filters,
    /// `:r !`, and `:w !`. `CTRL-C` stops it ([`Effect::CancelShell`]).
    Captured {
        /// What its standard input reads; `None` connects it to nothing.
        input: Option<String>,
        /// The most bytes of output kept (design G28); more makes the job fail.
        limit: usize,
    },
}

/// Returns `true` for the keys that Vim's "Press ENTER or type command to continue" prompt
/// ignores (`:help hit-enter`): `b`, `k`, `u`, `g`, `<Up>`, and `<PageUp>`, which scroll back
/// through the messages there. The prompt reads another key instead.
///
/// # Examples
///
/// ```
/// use guru::core::event::prompt_ignores;
/// use guru::core::keymap::{Key, KeyInput};
///
/// assert!(prompt_ignores(KeyInput::char('k')));
/// assert!(prompt_ignores(KeyInput::key(Key::PageUp)));
/// assert!(!prompt_ignores(KeyInput::char('j')));
/// assert!(!prompt_ignores(KeyInput::key(Key::Enter)));
/// ```
#[must_use]
pub fn prompt_ignores(key: KeyInput) -> bool {
    use crate::core::keymap::Key;
    key == KeyInput::key(Key::Up)
        || key == KeyInput::key(Key::PageUp)
        || ['b', 'k', 'u', 'g']
            .into_iter()
            .any(|c| key == KeyInput::char(c))
}

/// How a shell command ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShellOutcome {
    /// The exit code, if it exited normally.
    pub code: Option<i32>,
    /// The signal that ended it, if any.
    pub signal: Option<i32>,
    /// The output of a captured command, decoded as UTF-8 or else as Latin-1.
    pub output: String,
    /// The output went over the limit and was cut there.
    pub over_limit: bool,
    /// The key typed at the "Press ENTER" prompt, if one was asked for.
    pub key: Option<KeyInput>,
}

/// A background job for the app to run (plan M4.3, design §15): `{shell} -c {command}`,
/// with its output streamed back. Like [`ShellJob`], it runs text through a shell because
/// the user wrote that text as shell code ('grepprg', 'makeprg').
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSpec {
    /// The job's id, which every answer repeats.
    pub id: u64,
    /// The environment it runs in.
    pub env: crate::core::location::EnvId,
    /// The directory it runs in, if not the process's own.
    pub cwd: Option<EnvPath>,
    /// The shell ('shell').
    pub shell: String,
    /// The command for `-c`.
    pub command: String,
    /// The command to run instead when a program cannot run in the environment.
    pub fallback: Option<JobFallback>,
    /// The most bytes of output sent (design G28); past it, the job is stopped.
    pub limit: usize,
}

/// A command a job runs instead of its own when a program it needs cannot run: `:grep`
/// with the default 'grepprg' runs `grep -rnIH -D skip` where `rg` is not installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobFallback {
    /// The program whose absence the job checks for, run with `--version`.
    pub program: String,
    /// The command for `-c` that runs instead.
    pub command: String,
}

/// How a background job ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct JobEnd {
    /// The exit code, if it exited.
    pub code: Option<i32>,
    /// The signal that ended it, if any.
    pub signal: Option<i32>,
    /// It was stopped with [`Effect::StopJob`].
    pub stopped: bool,
    /// Its output went over the limit; it was stopped there.
    pub over_limit: bool,
}

/// One entry of a directory listed for completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedEntry {
    /// The entry's name.
    pub name: String,
    /// It is a directory, or a symbolic link to one.
    pub directory: bool,
}

/// What a directory named in `:cd` turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectoryCheck {
    /// A directory, with its canonical path.
    Directory(EnvPath),
    /// Nothing is there, or it cannot be reached.
    Missing,
    /// Something other than a directory.
    NotADirectory,
}

/// One transaction in a buffer's edit journal (design §5.7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalRecord {
    /// Its sequence number: 1 for the first transaction applied to the buffer, then one more
    /// for each.
    pub seq: u64,
    /// The edits.
    pub transaction: Transaction,
}

/// The transactions applied to a buffer while handling one event, for its crash-recovery
/// journal.
#[derive(Debug, Clone, PartialEq)]
pub struct JournalBatch {
    /// The buffer.
    pub buffer: BufferId,
    /// Its file.
    pub location: Location,
    /// The file as it was read, so that recovery can tell whether it changed since.
    pub fingerprint: Option<Fingerprint>,
    /// The transactions, in order.
    pub records: Vec<JournalRecord>,
    /// The text after them: an O(1) clone, for snapshots.
    pub text: Text,
    /// The sequence number of the last record.
    pub seq: u64,
    /// Earlier records were lost (a full queue): the journal starts again from `text`.
    pub resync: bool,
    /// The file is on the persistence skip list, so its recovery data stays in the runtime
    /// directory (D38).
    pub skip_listed: bool,
}

/// An undo tree to keep in its file's undo file (plan M9.1).
#[derive(Debug, Clone, PartialEq)]
pub struct UndoSave {
    /// The file.
    pub location: Location,
    /// The BLAKE3 hash of the file's contents as written.
    pub hash: [u8; 32],
    /// The tree, whose current state is the text written.
    pub tree: crate::core::undo::UndoTree,
}

/// A request to read a file's undo file (plan M9.1).
#[derive(Debug, Clone, PartialEq)]
pub struct UndoLoad {
    /// The buffer.
    pub buffer: BufferId,
    /// Its revision once the file was read.
    pub revision: Revision,
    /// The file.
    pub location: Location,
    /// The BLAKE3 hash of the contents read.
    pub hash: [u8; 32],
    /// The text read: an O(1) clone, which the tree is checked against.
    pub text: Text,
}

/// What reading an undo file found (plan M9.1, `:help undo-persistence`).
#[derive(Debug, Clone, PartialEq)]
pub enum UndoRead {
    /// There is no undo file for the file.
    None,
    /// The history, checked against the text.
    Restored(Box<crate::core::undo::UndoTree>),
    /// The file changed since its undo file was written; the undo file was removed.
    Mismatch,
    /// A newer version of guru wrote the undo file, which is left alone.
    Newer,
    /// The undo file cannot be used, for the reason given; it was removed.
    Unusable(String),
}

/// Recovery data found for a file (design §5.7).
#[derive(Debug, Clone, PartialEq)]
pub struct FoundRecovery {
    /// The process that made it.
    pub pid: u32,
    /// The host it ran on.
    pub host: String,
    /// Another guru instance holds the data's lock: it is editing the file now.
    pub in_use: bool,
    /// The text recovered from the snapshot and the journal; `None` while in use or when the
    /// snapshot is damaged.
    pub text: Option<Text>,
    /// The file as it was read when the data was made.
    pub fingerprint: Option<Fingerprint>,
    /// What the replay lost after a damaged record; `None` when it was complete.
    pub lost: Option<LostEdits>,
    /// Why the data cannot be used, such as a damaged snapshot.
    pub problem: Option<String>,
}

/// The journal records a replay could not apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LostEdits {
    /// Records from the first damaged one to the end.
    pub records: u64,
    /// Their size in bytes.
    pub bytes: u64,
}

/// A system clipboard selection (`:help quoteplus`, `:help quotestar`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipboardSelection {
    /// The clipboard (`"+`).
    Clipboard,
    /// The primary selection (`"*`); systems without one use the clipboard.
    Primary,
}

/// Text sent to or received from the system clipboard. Its debug output hides the text,
/// which may be a password or a key.
///
/// # Examples
///
/// ```
/// use guru::core::event::ClipboardText;
///
/// let text = ClipboardText::new("secret");
/// assert_eq!(text.as_str(), "secret");
/// assert!(!format!("{text:?}").contains("secret"));
/// ```
#[derive(Clone, PartialEq, Eq, Default)]
pub struct ClipboardText(String);

impl ClipboardText {
    /// Wraps `text`.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// Returns the text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the text, consuming the wrapper.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Debug for ClipboardText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ClipboardText({} bytes)", self.0.len())
    }
}

/// Everything that can wake the core.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Input from the terminal.
    Terminal(TerminalEvent),
    /// A message from a service.
    Service(ServiceMessage),
    /// A timer fired.
    Timer(TimerId),
    /// A termination signal arrived.
    Shutdown(ShutdownReason),
}

/// A process exit status requested by the core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExitStatus(pub u8);

impl ExitStatus {
    /// Success.
    pub const SUCCESS: Self = Self(0);
    /// Failure, as Vim exits after a fatal signal.
    pub const FAILURE: Self = Self(1);
}

/// The settings of the configuration file that apply while guru runs, read again for
/// `:Config reload`. The others, such as `[files]`, apply when guru starts.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigUpdate {
    /// The options `[editor]` sets, in file order.
    pub options: Vec<(OptionId, OptionValue)>,
    /// The key `<Leader>` stands for.
    pub leader: KeyInput,
    /// The mappings of `[keymap.<mode>]`, in file order.
    pub mappings: Vec<MapDefinition>,
    /// Languages, syntax limits, the theme, and the status line.
    pub presentation: crate::core::presentation::PresentationConfig,
    /// The error formats and output limits of `:grep` and `:make`.
    pub quickfix: crate::core::quickfix::format::QuickfixConfig,
    /// The language servers.
    pub lsp: crate::core::lsp::config::LspConfig,
    /// The agents, for sessions started from now on (review M8 L-2).
    pub agents: crate::core::agent::config::AgentsConfig,
    /// The errors found, as messages.
    pub errors: Vec<String>,
}

/// A request from the core for the outside world to act.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Read a file into a buffer.
    LoadFile {
        /// The buffer to fill.
        buffer: BufferId,
        /// The file.
        location: Location,
        /// Read it byte for byte (`binary`, design D33).
        binary: bool,
        /// Decode it with this encoding instead of detecting one (`:e ++enc`).
        encoding: Option<crate::core::buffer::Encoding>,
    },
    /// Write a buffer to a file; answered by [`ServiceMessage::FileWritten`].
    WriteFile(Box<WriteRequest>),
    /// Compare a buffer's file with its fingerprint; a change is answered by
    /// [`ServiceMessage::FileChanged`], and no change by nothing.
    CheckFile {
        /// The buffer.
        buffer: BufferId,
        /// Its file.
        location: Location,
        /// The file as last read or written.
        expected: Fingerprint,
    },
    /// Watch a buffer's file for changes made by others; activity is reported with
    /// [`ServiceMessage::FileTouched`].
    WatchFile {
        /// The buffer.
        buffer: BufferId,
        /// Its file.
        location: Location,
    },
    /// Stop watching a buffer's file.
    UnwatchFile {
        /// The buffer.
        buffer: BufferId,
    },
    /// Check a buffer's new file against the persistence skip list, after `:file {name}`
    /// gave the buffer another name; the answer is [`ServiceMessage::FileClassified`].
    ClassifyFile {
        /// The buffer.
        buffer: BufferId,
        /// Its new file.
        location: Location,
    },
    /// Wake the core with [`Event::Timer`] after a delay.
    SetTimer {
        /// The timer's id.
        id: TimerId,
        /// The delay.
        after: Duration,
    },
    /// Stop a timer.
    CancelTimer {
        /// The timer's id.
        id: TimerId,
    },
    /// Put text on the system clipboard.
    SetClipboard {
        /// The selection to set.
        selection: ClipboardSelection,
        /// The text.
        text: ClipboardText,
        /// Send it through the terminal (OSC 52) rather than the clipboard service.
        terminal: bool,
    },
    /// Read the system clipboard; the reply is [`ServiceMessage::ClipboardText`].
    ReadClipboard {
        /// The selection to read.
        selection: ClipboardSelection,
        /// The number of this read, returned with its answer, so that a late answer to an
        /// earlier read is not taken for this one.
        request: u64,
    },
    /// Append transactions to a buffer's crash-recovery journal (design §5.7).
    Journal(Box<JournalBatch>),
    /// Look for recovery data for a buffer's file; the answer is
    /// [`ServiceMessage::RecoveryFound`].
    FindRecovery {
        /// The buffer.
        buffer: BufferId,
        /// Its file.
        location: Location,
        /// The user asked for recovery.
        explicit: bool,
        /// The file is on the persistence skip list.
        skip_listed: bool,
    },
    /// Write a file's undo file (plan M9.1).
    SaveUndo(Box<UndoSave>),
    /// Read a file's undo file; the answer is [`ServiceMessage::UndoRead`].
    LoadUndo(Box<UndoLoad>),
    /// Remove a buffer's recovery data: it was saved, its changes were discarded, or the user
    /// deleted it.
    RemoveRecovery {
        /// The buffer.
        buffer: BufferId,
        /// Also remove data left by another session that was found for the buffer and not yet
        /// replaced (the user chose to delete it).
        found: bool,
    },
    /// Run a search in the background worker; a newer job replaces it (design §7.4).
    Search(Box<crate::core::search::SearchJob>),
    /// Parse a buffer in the syntax worker; a newer job for the same buffer replaces it. The
    /// answer is [`ServiceMessage::Parsed`].
    Parse(Box<crate::core::syntax::ParseJob>),
    /// Highlight lines in the syntax worker; the answer is [`ServiceMessage::Highlighted`].
    Highlight(Box<crate::core::syntax::HighlightJob>),
    /// Diff texts in the background; a newer job with the same key replaces it. The answer
    /// is [`ServiceMessage::DiffDone`].
    Diff(Box<crate::core::diff::DiffJob>),
    /// Asks the Git service to run `git` or look for a repository (design §12).
    Git(Box<crate::core::git::GitCommand>),
    /// Read a theme file (`:colorscheme`); the answer is [`ServiceMessage::ThemeLoaded`].
    LoadTheme {
        /// The theme's name.
        name: String,
        /// The file.
        path: EnvPath,
    },
    /// Check that a directory exists, after `:cd`; the answer is
    /// [`ServiceMessage::DirectoryChecked`].
    CheckDirectory {
        /// The directory.
        location: Location,
    },
    /// Read the configuration file again (`:Config reload`), with the approved project
    /// configuration over it, if any; the answer is [`ServiceMessage::ConfigLoaded`].
    LoadConfig {
        /// The configuration file.
        path: EnvPath,
        /// The project configuration the user approved (design §17.1).
        project: Option<Box<crate::core::trust::ProjectConfigFile>>,
    },
    /// Look for a project configuration (`.guru/config.toml`) at or above `dir`; the answer
    /// is [`ServiceMessage::ProjectConfigFound`].
    FindProjectConfig {
        /// Where to start looking.
        dir: EnvPath,
    },
    /// Write the state kept between sessions now, merged with the file's (a trust decision
    /// was made).
    SaveState {
        /// The state.
        state: Box<crate::core::state::SavedState>,
        /// The most entries each history keeps ('history').
        limit: usize,
        /// A project configuration just approved, of which a copy is kept in the state
        /// directory's `trust/`, named by its hash (design §17.1).
        approved: Option<Box<crate::core::trust::ProjectConfigFile>>,
    },
    /// Read the approved copy of a project configuration, kept in the state directory's
    /// `trust/` as `<hash>.toml`, for `:Trust`'s differences; the answer is
    /// [`ServiceMessage::ApprovedConfigRead`].
    ReadApprovedConfig {
        /// The hash the copy is named by.
        hash: String,
    },
    /// Run a shell command; the answer is [`ServiceMessage::ShellDone`].
    RunShell(Box<ShellJob>),
    /// Stop a captured shell command (`CTRL-C`); it still answers, as failed.
    CancelShell {
        /// The job's id.
        id: u64,
    },
    /// Start a background job (`:grep`, `:make`); its output comes in
    /// [`ServiceMessage::JobOutput`] and its end in [`ServiceMessage::JobDone`].
    StartJob(Box<JobSpec>),
    /// Stop a background job (`:Job stop`); it still answers with
    /// [`ServiceMessage::JobDone`].
    StopJob {
        /// The job's id.
        id: u64,
    },
    /// Suspend guru, giving the terminal back to the shell that started it (`CTRL-Z`); the
    /// answer, once resumed, is [`ServiceMessage::Resumed`].
    Suspend,
    /// List a directory, for completing file names; the answer is
    /// [`ServiceMessage::DirectoryListed`].
    ListDirectory {
        /// The request's id, which the answer repeats.
        id: u64,
        /// The directory.
        location: Location,
    },
    /// List a directory and read its `.gitignore`, for the file tree; the answer is
    /// [`ServiceMessage::TreeListed`].
    ListTree {
        /// The directory.
        location: Location,
    },
    /// Create, rename, remove, or copy a file or directory from the file tree; the answer
    /// is [`ServiceMessage::TreeOperationDone`].
    TreeOperation(crate::core::tree::TreeOperation),
    /// Watch a directory the file tree shows expanded, which
    /// [`ServiceMessage::DirectoryChanged`] then reports changes of.
    WatchDirectory {
        /// The directory.
        location: Location,
    },
    /// Stop watching a directory.
    UnwatchDirectory {
        /// The directory.
        location: Location,
    },
    /// Open a picker: the picker service gathers its items, matches them against the query,
    /// and publishes the best as [`ServiceMessage::PickerResults`] while they come. A picker
    /// opened replaces the one before.
    PickerOpen {
        /// The picker's id, which the results repeat.
        id: u64,
        /// Where its items come from.
        feed: crate::core::picker::PickerFeed,
    },
    /// The picker's query changed.
    PickerQuery {
        /// The picker's id.
        id: u64,
        /// The query.
        query: String,
    },
    /// Close the picker: its items are dropped, and the commands listing them stopped.
    PickerClose {
        /// The picker's id.
        id: u64,
    },
    /// Send every item that matches the picker's query, as
    /// [`ServiceMessage::PickerExported`] (`<C-q>`, which fills the quickfix list).
    PickerExport {
        /// The picker's id.
        id: u64,
    },
    /// Read part of a file and highlight it, for the picker's preview; the answer is
    /// [`ServiceMessage::PickerPreview`].
    PickerPreview(Box<crate::core::picker::PreviewRequest>),
    /// A command for the LSP service (design §11).
    Lsp(Box<crate::core::lsp::protocol::LspCommand>),
    /// A command for the environment registry (plan M7).
    Remote(Box<crate::core::remote::RemoteCommand>),
    /// A command for the ACP service (design §16).
    Agent(Box<crate::core::agent::protocol::AgentCommand>),
    /// A test-only hook that panics in a spawned background task.
    #[cfg(feature = "test-util")]
    DebugPanicTask,
    /// Shut down and exit.
    Exit(ExitStatus),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review M6 L-2: the approved copy of a project configuration stays out of debug output
    /// and logs, as the configuration itself does.
    #[test]
    fn debug_output_leaves_out_the_approved_configuration() {
        let message = ServiceMessage::ApprovedConfigRead {
            hash: "ab12".into(),
            result: Ok("makeprg = \"secret-command\"\n".into()),
        };
        let shown = format!("{message:?}");
        assert!(shown.contains("ab12"), "{shown}");
        assert!(!shown.contains("secret-command"), "{shown}");
    }
}
