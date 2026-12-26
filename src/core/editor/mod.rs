//! The editor: all editor state, and the core's single entry point (design §4.3).
//!
//! [`Editor::handle`] takes one [`Event`], updates the state, and returns the [`Effect`]s for
//! the event loop to carry out. Nothing else mutates editor state.
//!
//! The editor is split by concern: `view` scrolls and places the cursor on the screen,
//! `normal` runs Normal-mode commands, `operator` applies operators, `insert` handles Insert
//! and Replace modes, `visual` handles Visual mode, `history` undoes and redoes, `repeat` runs
//! dot repeat, macros, and typeahead, `cmdline` handles the command line, `files` writes and
//! reads files and asks about changes made by others, and `recovery` journals edits and
//! offers recovery data.

mod agent;
mod agent_edit;
mod buflist;
mod cmdcomplete;
mod cmdedit;
mod cmdhistory;
mod cmdline;
mod diff;
mod display;
mod excmd;
mod filecmd;
mod files;
mod git;
mod global;
mod helpcmd;
mod history;
mod insert;
mod jobs;
mod linecmd;
mod listing;
mod lsp;
mod lsp_complete;
mod lsp_edit;
mod lsp_features;
mod mappings;
mod mouse;
mod normal;
mod operator;
mod output;
mod persisted;
mod picker;
mod quickfix;
mod recovery;
mod remote;
pub use cmdcomplete::fnameescape;
pub use remote::DEFAULT_REMOTE_POLL;
mod repeat;
mod search;
mod setcmd;
mod shell;
mod startup;
mod substitute;
mod syntax;
mod tree;
mod trust;
mod undofile;
mod view;
mod visual;
mod wincmd;
mod windows;

#[cfg(test)]
mod agent_tests;
#[cfg(test)]
mod lsp_tests;
#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use contracts::ensures;
use slotmap::SlotMap;

use crate::core::buffer::{Buffer, BufferId, LastVisual, LineEnding, LoadState};
use crate::core::clock::Clock;
use crate::core::edit::word::Keywords;
use crate::core::edit::{FindKind, Mode, NormalParser, VisualKind};
use crate::core::event::{
    ClipboardSelection, ClipboardText, Effect, Event, ExitStatus, LoadFailure, LoadFailureKind,
    LoadedFile, ServiceMessage, ShutdownReason, TerminalEvent, TimerId,
};
use crate::core::keymap::{KeyInput, Keymaps, MapDefinition};
use crate::core::layout::{Window, WindowId};
use crate::core::location::{EnvPath, Location};
use crate::core::marks::{MarkMove, map_mark};
use crate::core::options::{OptionContext, OptionId, OptionStore, OptionValue};
use crate::core::presentation::PresentationConfig;
use crate::core::quickfix::ListStack;
use crate::core::quickfix::format::QuickfixConfig;
use crate::core::registers::{
    ClipboardOption, RegisterName, RegisterValue, Registers, WriteReason,
};
use crate::core::text::{
    Bias, ByteCol, ChangeSet, DisplayCol, Edit, LineIdx, Position, Text, Transaction, byte_col_at,
    display_col_of, first_non_blank, is_grapheme_boundary, prev_grapheme_boundary,
};
use crate::core::theme::ColorDepth;

pub use cmdcomplete::CommandLineMenu;
pub use display::{CursorShape, Gutter, ListChars, SIGN_WIDTH};
pub use files::{Prompt, PromptChoice};
pub use insert::CompletionMenu;
pub use lsp_features::{POPUP_ROWS, Popup};
pub use mouse::MouseTarget;
pub use output::{MESSAGE_HISTORY, Output};
pub use repeat::{MAX_MACRO_DEPTH, MAX_TYPEAHEAD, decode_keys, encode_keys};
pub use shell::DEFAULT_OUTPUT_LIMIT;
pub use startup::{Startup, StartupFile};
pub use visual::Selection;
pub use windows::{Arrangement, MAX_STARTUP_TABS, ScreenWindow, TabLabel};

use files::{PendingWrite, PromptPurpose};
use history::LineUndo;
use insert::InsertSession;
use output::MessageHistory;
use repeat::{Recording, RedoRecord, Typeahead};
use visual::VisualState;

/// The longest command line, in bytes. Longer input is ignored, so that a stuck key or a
/// huge paste cannot grow it without limit.
pub const MAX_COMMAND_LINE: usize = 64 * 1024;

/// The most text one command may make by repeating text a count of times (`999999999p`).
/// More fails with Vim's E1240 instead: running out of memory would end guru at once, without
/// restoring the terminal or journaling the last edits.
pub const MAX_REPEATED_BYTES: usize = 256 * 1024 * 1024;

/// The longest the editor runs queued keys (from macros and repeats) before it returns to the
/// event loop, so that the screen updates and typed keys are read (plan M1.9).
pub const TYPEAHEAD_SLICE: Duration = Duration::from_millis(8);

/// How long a command waits for the system clipboard before it uses the last text written
/// (gap G5).
pub const CLIPBOARD_TIMEOUT: Duration = Duration::from_millis(100);

/// The longest base64 payload sent to the terminal's clipboard with OSC 52; many terminals
/// and multiplexers drop larger ones (design §6.5).
pub const OSC52_PAYLOAD_LIMIT: usize = 100_000;

/// Returns the length of the base64 encoding of `len` bytes, as OSC 52 sends it.
#[must_use]
pub fn osc52_encoded_len(len: usize) -> usize {
    len.div_ceil(3).saturating_mul(4)
}

/// The timer that resumes queued keys after the editor yielded to the event loop.
const TYPEAHEAD_TIMER: TimerId = TimerId(1);

/// The timer that ends a wait for the system clipboard.
const CLIPBOARD_TIMER: TimerId = TimerId(2);

/// The message of the well-formedness contract of [`Buffer::apply`].
const WELL_FORMED: &str = "edits are sorted, disjoint, in bounds, and on character boundaries";

/// The desired column that means "the end of the line" (`$`, Vim's `MAXCOL`).
pub(crate) const END_OF_LINE: DisplayCol = DisplayCol::new(usize::MAX);

/// What kind of message is shown in the command-line area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    /// Information.
    Info,
    /// A warning (Vim's `WarningMsg`).
    Warning,
    /// An error (Vim's `ErrorMsg`).
    Error,
}

/// A message for the command-line area.
///
/// The text may come from outside the program (file names, error causes); the UI shows it
/// only through its sanitizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    text: String,
    kind: MessageKind,
    at: Duration,
}

impl Message {
    /// Returns the text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Returns the kind.
    #[must_use]
    pub fn kind(&self) -> MessageKind {
        self.kind
    }

    /// Returns when the message was shown, by the editor's clock.
    #[must_use]
    pub fn at(&self) -> Duration {
        self.at
    }
}

/// How the editor may use the system clipboard (design D23).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClipboardAccess {
    /// The clipboard can be read and written.
    #[default]
    ReadWrite,
    /// The clipboard can only be written (OSC 52 inside SSH sessions); `"+` and `"*` read
    /// the text last written.
    WriteOnly,
    /// There is no clipboard; `"+` and `"*` act as ordinary registers.
    None,
}

/// Settings fixed when the editor starts.
#[derive(Debug, Clone)]
pub struct EditorConfig {
    /// Global option values, after configuration.
    pub options: OptionStore,
    /// The key `<Leader>` stands for.
    pub leader: KeyInput,
    /// Whether test-only hooks such as `:DebugPanic` may run.
    pub test_hooks: bool,
    /// Terminal width in cells.
    pub width: u16,
    /// Terminal height in rows.
    pub height: u16,
    /// How the system clipboard may be used.
    pub clipboard: ClipboardAccess,
    /// The flag the input task sets when `<C-c>` is pressed, which stops queued keys.
    pub interrupt: Option<Arc<AtomicBool>>,
    /// The directory that file names in commands are relative to.
    pub cwd: Option<EnvPath>,
    /// The home directory, which `~/` in file names stands for.
    pub home: Option<EnvPath>,
    /// Set 'readonly' for every file edited (`guru -R`).
    pub read_only: bool,
    /// Set 'binary' for every file edited (`guru -b`).
    pub binary: bool,
    /// Recover the first file opened (`guru -r {file}`).
    pub recover: bool,
    /// The configuration file, for `:Config edit`.
    pub config_file: Option<EnvPath>,
    /// The most memory the search text caches use together, in bytes (design D41).
    pub search_cache_limit: usize,
    /// How far past a substitution's range a match may extend, in bytes (design D41).
    pub search_lookahead: usize,
    /// The wall-clock time when the editor's clock read zero, in seconds since the Unix
    /// epoch; history entries are stamped with it (the core reads no wall clock).
    pub start_time: u64,
    /// The mappings of the configuration (`[keymap.<mode>]`).
    pub mappings: Vec<MapDefinition>,
    /// The most output a filter, `:r !`, or `:w !` command may give, in bytes (design G28).
    pub shell_output_limit: usize,
    /// Languages, syntax limits, the theme, and the status line, from the configuration.
    pub presentation: PresentationConfig,
    /// The terminal's color depth, which themes are downsampled to.
    pub color_depth: ColorDepth,
    /// The error formats and output limits of `:grep` and `:make` (`[grep]`, `[make]`).
    pub quickfix: QuickfixConfig,
    /// The language servers (`[language_servers.<name>]`).
    pub lsp: crate::core::lsp::config::LspConfig,
    /// Git's settings (`[git]`).
    pub git: crate::core::git::GitSettings,
    /// How often visible remote files are checked for changes made by others (`[remote]
    /// poll_interval_seconds`, design §10.3).
    pub remote_poll: std::time::Duration,
    /// The agents `:Agent new` starts (`[agents.<name>]`, design §16.2).
    pub agents: crate::core::agent::config::AgentsConfig,
    /// Registers are kept between sessions (`[persist] registers`, design §18).
    pub persist_registers: bool,
    /// What `:version` shows about this build and its directories.
    pub about: About,
}

/// What `:version` shows besides the version itself (`:help :version`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct About {
    /// The operating system and processor the binary was built for, such as `linux x86_64`.
    pub platform: String,
    /// The directory of the state file, undo files, and recovery data; `None` with
    /// `--clean`, which keeps no state.
    pub state_dir: Option<EnvPath>,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            options: OptionStore::default(),
            leader: KeyInput::char('\\'),
            test_hooks: false,
            width: 80,
            height: 24,
            clipboard: ClipboardAccess::default(),
            interrupt: None,
            cwd: None,
            home: None,
            read_only: false,
            binary: false,
            recover: false,
            config_file: None,
            search_cache_limit: crate::core::search::DEFAULT_CACHE_LIMIT,
            search_lookahead: crate::core::search::DEFAULT_LOOKAHEAD,
            start_time: 0,
            shell_output_limit: shell::DEFAULT_OUTPUT_LIMIT,
            mappings: Vec::new(),
            presentation: PresentationConfig::default(),
            color_depth: ColorDepth::default(),
            quickfix: QuickfixConfig::default(),
            lsp: crate::core::lsp::config::LspConfig::default(),
            git: crate::core::git::GitSettings::default(),
            remote_poll: remote::DEFAULT_REMOTE_POLL,
            agents: crate::core::agent::config::AgentsConfig::default(),
            persist_registers: true,
            about: About::default(),
        }
    }
}

/// A command waiting for the system clipboard (gap G5).
#[derive(Debug, Clone)]
struct ClipboardWait {
    selection: ClipboardSelection,
    /// The read this command waits for; a late answer to an earlier read is ignored.
    request: u64,
    /// What to run once the text has arrived.
    resume: repeat::Resume,
}

/// All editor state.
#[derive(Debug)]
pub struct Editor {
    buffers: SlotMap<BufferId, Buffer>,
    window: Window,
    mode: Mode,
    parser: NormalParser,
    command_line: String,
    message: Option<Message>,
    options: OptionStore,
    leader: KeyInput,
    test_hooks: bool,
    clock: Arc<dyn Clock>,
    screen_width: u16,
    screen_height: u16,
    redraw: bool,
    exit: Option<ExitStatus>,
    /// An error is shown and no key has been pressed since; information does not replace it,
    /// so that errors (such as configuration errors at startup) are seen, as in Vim.
    error_unseen: bool,
    /// Counts the messages shown, to tell whether a key showed one.
    message_serial: u64,
    /// Effects collected while handling one event.
    effects: Vec<Effect>,
    registers: Registers,
    /// The last `f`, `F`, `t`, or `T` (`:help ;`).
    last_find: Option<(FindKind, char)>,
    /// The Visual selection, in Visual mode.
    visual: Option<VisualState>,
    /// The Insert or Replace session, in those modes.
    insert: Option<InsertSession>,
    /// The last change, for `.`.
    redo: Option<RedoRecord>,
    /// The change being recorded for `.`, while its Insert session runs.
    redo_pending: Option<RedoRecord>,
    /// `.` is running; nothing is recorded for repeating.
    repeating: bool,
    /// The macro being recorded (`q`).
    recording: Option<Recording>,
    /// The register executed last, for `@@`.
    last_executed: Option<RegisterName>,
    typeahead: Typeahead,
    /// The mappings of every mode.
    keymaps: Keymaps,
    /// Mappings applied in a row without a key being used (Vim's `mapdepth`).
    map_depth: usize,
    /// While the first queued keys may still become a longer mapping: how many there are.
    map_wait: Option<usize>,
    /// The wait for a longer mapping timed out: the next lookup decides with the keys queued.
    map_timed_out: bool,
    interrupt: Option<Arc<AtomicBool>>,
    clipboard_access: ClipboardAccess,
    clipboard_wait: Option<ClipboardWait>,
    /// The number of the last clipboard read requested.
    clipboard_requests: u64,
    /// The clipboard selections read for the command now running, so that each is read once.
    clipboard_fresh: Vec<ClipboardSelection>,
    /// `<C-c>` stopped holding keys while the window's file is read; edits are still refused
    /// until it has been read.
    read_wait_interrupted: bool,
    /// Service messages that change buffers, deferred while a command waits for the clipboard.
    deferred: Vec<ServiceMessage>,
    /// The current command failed (Vim beeps); a running macro stops.
    failed: bool,
    /// The state of `U` (`:help U`).
    line_undo: Option<LineUndo>,
    /// The previous context mark (`''`, `:help ''`).
    pcmark: Option<Position>,
    /// The uppercase marks and the numbered marks `'0`–`'9` that earlier sessions left, with
    /// their buffers (`:help file-marks`); see [`persisted::file_mark_index`].
    file_marks: [Option<(BufferId, Position)>; persisted::FILE_MARKS],
    /// What the state of earlier sessions held, for comparing at exit (design §18).
    restored: persisted::Restored,
    /// Registers are kept between sessions (`[persist] registers`).
    persist_registers: bool,
    /// The line a new Insert session starts with only autoindent on it.
    pending_auto_indent: Option<LineIdx>,
    /// The directory that file names in commands are relative to; it may be in a remote
    /// environment (`:tcd ssh://host/dir`, design §10.1).
    cwd: Option<Location>,
    /// The home directory, for `~/`.
    home: Option<EnvPath>,
    /// Every file is edited with 'readonly' set (`-R`).
    read_only_all: bool,
    /// Every file is edited with 'binary' set (`-b`).
    binary_all: bool,
    /// The write the file service is carrying out.
    pending_write: Option<PendingWrite>,
    /// The question waiting for an answer.
    prompt: Option<(Prompt, PromptPurpose)>,
    /// Buffers whose files are being read again.
    reloading: Vec<BufferId>,
    /// Git's state: change signs.
    git: git::GitState,
    /// Names diff groups and background comparisons.
    next_diff: u64,
    /// The background comparisons asked for, by serial.
    diff_jobs: HashMap<u64, diff::DiffRequest>,
    /// Where the current window was at the end of the last event ('scrollbind').
    diff_bind: Option<diff::BindState>,
    /// A check for changes made by others waits for Normal mode.
    check_wanted: bool,
    /// Recover the first file opened (`guru -r {file}`).
    recover_first: bool,
    /// The buffer to recover once its file has been read (`:recover`).
    recover_on_load: Option<BufferId>,
    /// The ex commands of `+{command}` arguments, waiting for this buffer's file to be read.
    startup_commands: Option<(BufferId, Vec<String>)>,
    /// Recovered text waiting for the user's answer.
    recovered: Option<(BufferId, Text)>,
    /// When the warning about unprotected edits was last shown.
    unprotected_warned: Option<Duration>,
    /// Output of a listing command being shown (design §8.3).
    output: Option<Output>,
    /// The messages shown, for `:messages`.
    message_history: MessageHistory,
    /// The `:g` that is running (`:help :g`): a backwards range is an error there, messages
    /// wait until it ends, and its changes form one undo step.
    global: Option<Box<global::GlobalRun>>,
    /// The substitution asking about each match (`:s///c`).
    confirm: Option<Box<substitute::Confirm>>,
    /// The key being run was typed, not run from a macro, a mapping, or `:normal` (Vim's
    /// `KeyTyped`).
    key_typed: bool,
    /// How deeply `:normal` commands are nested; their changes form one undo step.
    normal_depth: usize,
    /// The `:normal` commands running, the innermost last; they stay while one waits for the
    /// clipboard, a file, or a job.
    normal_runs: Vec<global::NormalRun>,
    /// How the next read of a buffer's file decodes it (`:e ++enc`).
    read_options: Option<files::ReadOptions>,
    /// The buffers `:wa` has yet to write.
    write_queue: Option<files::WriteQueue>,
    /// `:r` commands waiting for their files.
    pending_reads: Vec<filecmd::PendingRead>,
    /// The configuration file, for `:Config edit`.
    config_file: Option<EnvPath>,
    /// What `:version` shows about the build and its directories.
    about: About,
    /// The last search, the `/` prompt, and the search caches.
    search: search::SearchState,
    /// The current tab page; [`Editor::window`] is its current window.
    tab: windows::TabPage,
    /// The other tab pages, in order; the current one belongs at `tab_index`.
    other_tabs: Vec<windows::TabPage>,
    /// The index of the current tab page, from 0.
    tab_index: usize,
    /// The ID the next window gets.
    next_window: u32,
    /// The number the next buffer gets (`:help bufnr()`).
    next_buffer_number: usize,
    /// The directory before the last `:cd`, for `:cd -`.
    previous_cwd: Option<Location>,
    /// A `:vertical` command runs: splits are vertical (`:help :vertical`).
    vertical: bool,
    /// The help pages, rendered when help is first asked for (`:help`).
    help: Option<crate::core::help::HelpIndex>,
    /// The shell command that runs; keys wait until it ends.
    shell_job: Option<shell::ShellWait>,
    /// The number the next shell command gets.
    next_shell_id: u64,
    /// The previous `:!` command, which `!` in a command stands for (`:help :!`).
    last_bang: Option<String>,
    /// The most output a captured shell command may give, in bytes.
    shell_output_limit: usize,
    /// The cursor, history browsing, and completion of the command line being typed.
    cmdline: cmdedit::CmdlineState,
    /// The `:` and search histories.
    histories: cmdhistory::Histories,
    /// The wall-clock time when the clock read zero, in seconds since the Unix epoch.
    start_time: u64,
    /// The directory listing that completion waits for.
    listing_wait: Option<cmdcomplete::ListingWait>,
    /// The id of the last directory listing asked for.
    next_listing: u64,
    /// Languages, the theme, and the status line.
    presentation: syntax::Presentation,
    /// Matching brackets are highlighted (`:help matchparen`).
    matchparen: bool,
    /// What a drag of the mouse moves, from the press that started it.
    mouse_drag: Option<mouse::MouseDrag>,
    /// The file trees of the tab pages, by the buffer that shows each.
    trees: HashMap<BufferId, crate::core::tree::FileTree>,
    /// Whether the file tree is shown, in every tab page.
    tree_shown: bool,
    /// The entry `c` in a tree remembered for `p`.
    tree_clipboard: Option<Location>,
    /// The entry each tree puts its cursor on once it is listed.
    tree_reveal: HashMap<BufferId, EnvPath>,
    /// The directories watched for the trees.
    tree_watched: HashSet<Location>,
    /// The line of text the command line asks for.
    input: Option<tree::InputPrompt>,
    /// The files opened recently, oldest first, for the picker.
    recent_files: Vec<crate::core::state::SavedRecentFile>,
    /// The open picker (design §14.2).
    picker: Option<crate::core::picker::PickerState>,
    /// The id the last picker got.
    next_picker: u64,
    /// Where the cursor goes in a buffer picked from live grep or gone to by a language
    /// server, once its file is read, with what its column counts.
    picked_position: Option<(BufferId, Position, crate::core::quickfix::ColumnUnits)>,
    /// The language servers, their documents, diagnostics, and requests (design §11).
    lsp: lsp::LspState,
    /// Project trust and the project configuration (design §17.1).
    trust: trust::TrustState,
    /// Remote environments: their connections, and prompts while they connect (plan M7).
    remote: remote::RemoteState,
    /// The popup next to the cursor: hover, signature help, a diagnostic, documentation.
    popup: Option<Popup>,
    /// Workspace edits waiting for their files to be read.
    lsp_pending_edits: Vec<lsp_edit::PendingEdit>,
    /// The code actions the picker offers, with their server.
    lsp_code_actions: Option<(
        crate::core::lsp::protocol::ServerKey,
        Vec<lsp_types::CodeActionOrCommand>,
    )>,
    /// The completion request in flight, if any.
    lsp_completion_wait: Option<lsp_complete::CompletionWait>,
    /// The serial of the latest completion request.
    lsp_completion_serial: u64,
    /// The workspace symbols `:Pick symbols` asks for.
    lsp_symbol_search: Option<lsp_features::SymbolSearch>,
    /// The LSP keys, which apply in buffers with a running server (design G16).
    lsp_keymaps: Keymaps,
    /// A write waiting for formatting to finish (`format_on_save`, design G12).
    format_write: Option<lsp_edit::FormatWrite>,
    /// The quickfix lists (`:help quickfix-error-lists`).
    quickfix: ListStack,
    /// The location lists, by the window each belongs to (`:help location-list`).
    location_lists: HashMap<WindowId, ListStack>,
    /// The buffers that show lists, and what each shows.
    list_buffers: HashMap<BufferId, quickfix::ListBuffer>,
    /// The `:cdo` and `:cfdo` commands that run, the innermost last.
    list_runs: Vec<quickfix::ListRun>,
    /// The rest of command lines whose command waits for a write, a read, or a job, the
    /// innermost last (see `global`).
    line_runs: Vec<global::LineRun>,
    /// The job that a `:grep` or `:make` run inside `:g`, `:normal`, or `:cdo`, or followed
    /// by `|` and another command, started: they wait for it, and typed keys with them.
    waiting_job: Option<u64>,
    /// The job that the command being run started, for the rest of its line to wait for.
    started_job: Option<u64>,
    /// The number of the last `:g`, `:normal`, `:cdo`, or rest of a line started; the one
    /// with the highest number that still runs is the innermost.
    frame_seq: u64,
    /// Where the cursor goes in a buffer gone to from a list, once its file is read.
    entry_position: Option<quickfix::EntryPosition>,
    /// The background jobs that run, and the last ones that ended.
    jobs: Vec<jobs::Job>,
    /// The id the next job gets.
    next_job: u64,
    /// Counts the keys, pastes, and mouse events received: a job that ends goes to its
    /// first entry only if none came since it started.
    input_serial: u64,
    /// The error formats and output limits of `:grep` and `:make`.
    quickfix_config: QuickfixConfig,
    /// The picker whose results `<C-q>` asked for, and the title of their list.
    picker_export: Option<(u64, String)>,
    /// The agent sessions, their pane, and the questions of agents (design §16).
    agents: agent::AgentState,
}

impl Editor {
    /// Creates an editor showing an empty scratch buffer.
    #[must_use]
    #[ensures(ret.cursor_is_valid(), "the cursor lies on a character of its buffer")]
    pub fn new(config: EditorConfig, clock: Arc<dyn Clock>) -> Self {
        let mut buffers = SlotMap::with_key();
        let scratch = buffers.insert_with_key(|id| {
            let mut buffer = Buffer::new(id, None);
            buffer.set_number(1);
            buffer
        });
        let themes_dir = config
            .config_file
            .as_ref()
            .and_then(EnvPath::parent)
            .and_then(|dir| dir.join(b"themes").ok());
        let (presentation, theme_error) =
            syntax::Presentation::new(config.presentation, config.color_depth, themes_dir);
        let mut editor = Self {
            buffers,
            window: Window::new(scratch, 1, 1),
            mode: Mode::Normal,
            parser: NormalParser::default(),
            command_line: String::new(),
            message: None,
            options: config.options,
            leader: config.leader,
            test_hooks: config.test_hooks,
            clock,
            screen_width: config.width,
            screen_height: config.height,
            redraw: true,
            exit: None,
            error_unseen: false,
            message_serial: 0,
            effects: Vec::new(),
            registers: Registers::default(),
            last_find: None,
            visual: None,
            insert: None,
            redo: None,
            redo_pending: None,
            repeating: false,
            recording: None,
            last_executed: None,
            typeahead: Typeahead::default(),
            keymaps: Keymaps::default(),
            map_depth: 0,
            map_wait: None,
            map_timed_out: false,
            interrupt: config.interrupt,
            clipboard_access: config.clipboard,
            clipboard_wait: None,
            clipboard_requests: 0,
            clipboard_fresh: Vec::new(),
            read_wait_interrupted: false,
            deferred: Vec::new(),
            failed: false,
            line_undo: None,
            pcmark: None,
            file_marks: [None; persisted::FILE_MARKS],
            restored: persisted::Restored::default(),
            persist_registers: config.persist_registers,
            pending_auto_indent: None,
            cwd: config.cwd.map(Location::local),
            home: config.home,
            read_only_all: config.read_only,
            binary_all: config.binary,
            pending_write: None,
            prompt: None,
            reloading: Vec::new(),
            git: git::GitState::new(config.git),
            next_diff: 0,
            diff_jobs: HashMap::new(),
            diff_bind: None,
            check_wanted: false,
            recover_first: config.recover,
            recover_on_load: None,
            startup_commands: None,
            recovered: None,
            unprotected_warned: None,
            output: None,
            message_history: MessageHistory::default(),
            global: None,
            confirm: None,
            key_typed: false,
            normal_depth: 0,
            normal_runs: Vec::new(),
            read_options: None,
            write_queue: None,
            pending_reads: Vec::new(),
            config_file: config.config_file,
            about: config.about,
            search: search::SearchState::new(config.search_cache_limit, config.search_lookahead),
            tab: windows::TabPage::new(windows::FIRST_WINDOW, 1, 1),
            other_tabs: Vec::new(),
            tab_index: 0,
            next_window: windows::FIRST_WINDOW.get() + 1,
            next_buffer_number: 2,
            previous_cwd: None,
            vertical: false,
            help: None,
            shell_job: None,
            next_shell_id: 0,
            last_bang: None,
            shell_output_limit: config.shell_output_limit,
            cmdline: cmdedit::CmdlineState::default(),
            histories: cmdhistory::Histories::default(),
            start_time: config.start_time,
            listing_wait: None,
            next_listing: 0,
            presentation,
            matchparen: true,
            mouse_drag: None,
            trees: HashMap::new(),
            tree_shown: false,
            tree_clipboard: None,
            tree_reveal: HashMap::new(),
            tree_watched: HashSet::new(),
            input: None,
            recent_files: Vec::new(),
            picker: None,
            next_picker: 0,
            picked_position: None,
            lsp: lsp::LspState::new(config.lsp.clone()),
            trust: trust::TrustState::default(),
            remote: remote::RemoteState::new(config.remote_poll),
            popup: None,
            lsp_pending_edits: Vec::new(),
            lsp_code_actions: None,
            lsp_completion_wait: None,
            lsp_completion_serial: 0,
            lsp_symbol_search: None,
            lsp_keymaps: lsp::default_lsp_keymaps(),
            format_write: None,
            quickfix: ListStack::default(),
            location_lists: HashMap::new(),
            list_buffers: HashMap::new(),
            list_runs: Vec::new(),
            line_runs: Vec::new(),
            waiting_job: None,
            started_job: None,
            frame_seq: 0,
            entry_position: None,
            jobs: Vec::new(),
            next_job: 1,
            input_serial: 0,
            quickfix_config: config.quickfix,
            picker_export: None,
            agents: agent::AgentState::new(config.agents),
        };
        editor.define_default_mappings();
        editor.define_config_mappings(config.mappings);
        editor.layout();
        if let Some(error) = theme_error {
            editor.set_message(MessageKind::Error, error.to_string());
        }
        editor
    }

    /// Opens files: one buffer each, the window showing the first. Returns the effect that
    /// reads the first file. As in Vim (`:help argument-list`), the other files are read when
    /// their buffers are first shown, so opening many files never floods the file service.
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if opening leaves the cursor off a character of its
    /// buffer, or asks to read more than one file (contract violations).
    #[ensures(self.cursor_is_valid(), "the cursor lies on a character of its buffer")]
    #[ensures(ret.len() <= 1, "only the file the window shows is read")]
    pub fn open(&mut self, locations: Vec<Location>) -> Vec<Effect> {
        let mut first = None;
        let previous = self.window.buffer();
        for location in locations {
            let replacing = first.is_none().then_some(previous);
            let id = self.add_buffer(Some(location), replacing);
            first.get_or_insert(id);
        }
        let Some(first) = first else {
            return Vec::new();
        };
        if std::mem::take(&mut self.recover_first) {
            self.recover_on_load = Some(first);
        }
        let alternate = self.window.alternate();
        self.window.set_buffer(first);
        if !self.buffers.contains_key(previous) {
            self.window.set_alternate(alternate);
        }
        self.update_file_registers();
        self.redraw = true;
        self.start_load(first).into_iter().collect()
    }

    /// Marks a buffer's file as being read and returns the effect that reads it, if the buffer
    /// has a file that has not been read.
    fn start_load(&mut self, buffer: BufferId) -> Option<Effect> {
        let buf = self.buffers.get_mut(buffer)?;
        if buf.load_state() != LoadState::NotLoaded {
            return None;
        }
        let location = buf.location()?.clone();
        buf.set_load_state(LoadState::Loading {
            bytes: 0,
            total: None,
        });
        self.read_wait_interrupted = false;
        Some(self.load_effect(buffer, location))
    }

    /// Runs the ex commands of `+{command}` arguments, in order (`:help -+`): once the file
    /// the window shows has been read, or at once if it is not being read. A command that
    /// fails or asks a question ends the list.
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if a command leaves the cursor off a character of its
    /// buffer (contract violation).
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use std::sync::Arc;
    /// use guru::core::clock::ManualClock;
    /// use guru::core::editor::{Editor, EditorConfig};
    /// use guru::core::event::{Effect, Event, LoadedFile, ServiceMessage};
    /// use guru::core::location::{EnvPath, Location};
    /// use guru::core::text::{LineIdx, Text};
    ///
    /// let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
    /// let effects = editor.open(vec![Location::local(EnvPath::new("/notes.txt")?)]);
    /// let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
    ///     return Err("opening a file reads it".into());
    /// };
    /// editor.run_startup_commands(vec!["$".to_string()]);
    /// let file = LoadedFile { text: Text::from("one\ntwo"), metadata: Default::default(), bytes: 7 };
    /// editor.handle(Event::Service(ServiceMessage::FileLoaded { buffer, result: Ok(file) }));
    /// assert_eq!(editor.window().cursor().line, LineIdx::new(1));
    /// # Ok(())
    /// # }
    /// ```
    #[ensures(self.cursor_is_valid(), "the cursor lies on a character of its buffer")]
    pub fn run_startup_commands(&mut self, commands: Vec<String>) -> Vec<Effect> {
        self.run_commands(commands);
        self.collect_journal();
        self.collect_syntax();
        std::mem::take(&mut self.effects)
    }

    /// Runs ex commands one after another until one fails, asks a question, or exits. As
    /// Vim reads a file before the next command runs, the rest wait while the window's file
    /// is read, and while a command waits for a remote environment to connect (review M7
    /// H-3).
    fn run_commands(&mut self, commands: Vec<String>) {
        let mut commands = commands.into_iter();
        while let Some(command) = commands.next() {
            let buffer = self.window.buffer();
            let loading = self
                .buffers
                .get(buffer)
                .is_some_and(|b| matches!(b.load_state(), LoadState::Loading { .. }));
            if loading {
                let rest = std::iter::once(command).chain(commands).collect();
                self.startup_commands = Some((buffer, rest));
                return;
            }
            self.failed = false;
            let waiting = self.pending_connections();
            // A `+{command}` decides where the cursor goes, as in Vim, where it runs after the
            // cursor is put back at the last position: the state arriving later leaves it.
            self.cursor_placed();
            self.run_ex(&command);
            if self.failed || self.exit.is_some() || self.prompt.is_some() {
                return;
            }
            if self.pending_connections() > waiting {
                self.run_after_connection(commands.collect());
                return;
            }
        }
    }

    /// Shows messages, such as configuration errors found at startup.
    ///
    /// The first message is shown with a count of the others; all go to the log.
    pub fn report_errors(&mut self, errors: &[String]) {
        match errors {
            [] => {}
            [only] => self.set_message(MessageKind::Error, only.clone()),
            [first, rest @ ..] => self.set_message(
                MessageKind::Error,
                format!("{first} (and {} more; see the log)", rest.len()),
            ),
        }
    }

    /// Handles one event and returns the effects to carry out.
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if handling leaves the cursor off a character of its
    /// buffer (contract violation).
    #[ensures(self.cursor_is_valid(), "the cursor lies on a character of its buffer")]
    pub fn handle(&mut self, event: Event) -> Vec<Effect> {
        if self.exit.is_some() {
            return Vec::new();
        }
        if matches!(
            event,
            Event::Terminal(
                TerminalEvent::Key(_) | TerminalEvent::Paste(_) | TerminalEvent::Mouse(_)
            )
        ) {
            self.input_serial = self.input_serial.wrapping_add(1);
        }
        match event {
            Event::Terminal(TerminalEvent::Key(key)) => self.handle_key(key),
            Event::Terminal(TerminalEvent::Paste(text)) => {
                if self.askpass_input_active() {
                    // A password can be pasted, whatever else waits (see `askpass_key`).
                    self.handle_paste(&text);
                } else if self.holds_input() {
                    // Held like keys, so that nothing changes under a waiting command or a
                    // file being read.
                    self.typeahead.hold_paste(text);
                } else if self.waits_for_mapping() {
                    // The keys that wait for a mapping come first, decided by the paste.
                    self.typeahead.hold_paste(text);
                    self.run_typeahead();
                } else {
                    self.handle_paste(&text);
                }
            }
            Event::Terminal(TerminalEvent::Resize { width, height }) => {
                self.screen_width = width;
                self.screen_height = height;
                let rows = self.output_rows();
                if let Some(output) = self.output.as_mut() {
                    output.rewrap(usize::from(width), rows);
                }
                self.picker_resized();
                self.layout();
            }
            // Vim checks for changes made by others when it regains focus (`:help timestamp`).
            Event::Terminal(TerminalEvent::FocusGained) => {
                self.check_current_file();
                self.git_refresh();
            }
            Event::Terminal(TerminalEvent::FocusLost) => {}
            Event::Terminal(TerminalEvent::Mouse(input)) => self.handle_mouse(input),
            Event::Timer(TYPEAHEAD_TIMER) => self.run_typeahead(),
            Event::Timer(lsp::LSP_SYNC_TIMER) => self.lsp_sync_timer(),
            Event::Timer(CLIPBOARD_TIMER) => self.clipboard_timed_out(),
            Event::Timer(mappings::MAPPING_TIMER) => self.mapping_timed_out(),
            Event::Timer(diff::DIFF_TIMER) => self.diff_timer(),
            Event::Timer(git::GIT_SIGNS_TIMER) => self.git_signs_timer(),
            Event::Timer(git::GIT_POLL_TIMER) => self.git_poll_timer(),
            Event::Timer(git::GIT_BLAME_TIMER) => self.git_blame_timer(),
            Event::Timer(remote::REMOTE_POLL_TIMER) => self.remote_poll_timer(),
            Event::Timer(_) => {}
            Event::Service(message) => self.handle_service(message),
            Event::Shutdown(reason) => {
                self.drop_askpass_input();
                let status = match reason {
                    ShutdownReason::Terminate | ShutdownReason::Hangup => ExitStatus::FAILURE,
                };
                self.exit = Some(status);
                self.effects.push(Effect::Exit(status));
            }
        }
        if self.exit.is_none() {
            self.tidy_lists();
            self.run_wanted_check();
            self.fit_gutters();
            self.collect_lsp();
            self.next_trust_question();
            self.next_askpass();
            self.collect_diff();
            self.collect_git();
            self.collect_shown_envs();
            self.collect_agent();
            self.next_agent_question();
        }
        self.collect_journal();
        self.collect_syntax();
        std::mem::take(&mut self.effects)
    }

    /// Returns `true` if the cursor lies at the start of a grapheme cluster of its buffer, as
    /// Normal mode requires (never inside a cluster, and never past the end of a non-empty
    /// line). In Insert and Replace modes the cursor may also lie just past the end of a line.
    #[must_use]
    pub fn cursor_is_valid(&self) -> bool {
        let Some(buffer) = self.buffers.get(self.window.buffer()) else {
            return false;
        };
        let text = buffer.text();
        let pos = self.window.cursor();
        if !text.is_valid_position(pos) {
            return false;
        }
        let Some(line) = text.line(pos.line) else {
            return false;
        };
        let len = line.len_bytes();
        let col = pos.col.get();
        if self.mode.is_insert() {
            return col <= len && is_grapheme_boundary(line, col);
        }
        len == 0 || (col < len && is_grapheme_boundary(line, col))
    }

    /// Returns and clears the flag that says the screen needs redrawing.
    pub fn take_redraw(&mut self) -> bool {
        std::mem::take(&mut self.redraw)
    }

    /// Returns the exit status, once the editor has decided to exit.
    #[must_use]
    pub fn exit_status(&self) -> Option<ExitStatus> {
        self.exit
    }

    /// Returns the window.
    #[must_use]
    pub fn window(&self) -> &Window {
        &self.window
    }

    /// Returns a buffer.
    #[must_use]
    pub fn buffer(&self, id: BufferId) -> Option<&Buffer> {
        self.buffers.get(id)
    }

    /// Returns the buffer shown in the window.
    #[must_use]
    pub fn current_buffer(&self) -> Option<&Buffer> {
        self.buffers.get(self.window.buffer())
    }

    /// Iterates over all buffers.
    pub fn buffers(&self) -> impl Iterator<Item = &Buffer> {
        self.buffers.values()
    }

    /// Returns the mode.
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Returns the text typed on the command line.
    #[must_use]
    pub fn command_line(&self) -> &str {
        // A password being typed is not shown (design Q1, G23).
        if self.command_line_hidden() {
            return "";
        }
        &self.command_line
    }

    /// Returns the message to show, if any.
    #[must_use]
    pub fn message(&self) -> Option<&Message> {
        self.message.as_ref()
    }

    /// Returns the keys of a partly typed command, and the keys that wait for a longer
    /// mapping, for `showcmd`.
    #[must_use]
    pub fn pending_keys(&self) -> Cow<'_, str> {
        let pending = self.parser.pending_keys();
        match self.mapping_wait_keys() {
            Some(waiting) if self.mode != Mode::CommandLine => {
                Cow::Owned(format!("{pending}{waiting}"))
            }
            _ => Cow::Borrowed(pending),
        }
    }

    /// Returns the register a macro is being recorded into, for the `recording @q` message.
    #[must_use]
    pub fn recording(&self) -> Option<RegisterName> {
        self.recording.as_ref().map(Recording::register)
    }

    /// Returns the registers.
    #[must_use]
    pub fn registers(&self) -> &Registers {
        &self.registers
    }

    /// Returns the Visual selection, in Visual mode.
    #[must_use]
    pub fn selection(&self) -> Option<Selection> {
        let state = self.visual?;
        let tabstop = self.tabstop();
        let text = self.current_buffer()?.text();
        Some(visual::selection(
            text,
            state,
            self.window.cursor(),
            self.window.curswant(),
            tabstop,
        ))
    }

    /// Returns `true` while keys from a macro or a repeat are waiting to run.
    #[must_use]
    pub fn has_typeahead(&self) -> bool {
        self.typeahead.has_stuffed()
    }

    /// Returns the global option values.
    #[must_use]
    pub fn options(&self) -> &OptionStore {
        &self.options
    }

    /// Returns the local option values that apply in the window.
    #[must_use]
    pub fn option_context(&self) -> OptionContext<'_> {
        OptionContext {
            window: Some(self.window.options()),
            buffer: self.current_buffer().map(Buffer::options),
        }
    }

    /// Returns `true` if test-only hooks such as `:DebugPanic` may run.
    #[must_use]
    pub fn test_hooks_enabled(&self) -> bool {
        self.test_hooks
    }

    /// Returns the key `<Leader>` stands for.
    #[must_use]
    pub fn leader(&self) -> KeyInput {
        self.leader
    }

    /// Returns the terminal size as (columns, rows).
    #[must_use]
    pub fn screen_size(&self) -> (u16, u16) {
        (self.screen_width, self.screen_height)
    }

    /// Moves the cursor to `pos` without making a jump, as when a file is opened at a line or
    /// a mouse click places the cursor.
    ///
    /// The position is clamped to the text: to its last line, to the start of the grapheme
    /// cluster that contains it, and outside Insert mode to the last character of a non-empty
    /// line. Without a buffer the cursor does not move.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use std::sync::Arc;
    /// use guru::core::clock::ManualClock;
    /// use guru::core::editor::{Editor, EditorConfig};
    /// use guru::core::event::{Effect, Event, LoadedFile, ServiceMessage};
    /// use guru::core::location::{EnvPath, Location};
    /// use guru::core::text::{ByteCol, LineIdx, Position, Text};
    ///
    /// let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
    /// let effects = editor.open(vec![Location::local(EnvPath::new("/notes.txt")?)]);
    /// let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
    ///     return Err("opening a file reads it".into());
    /// };
    /// let file = LoadedFile { text: Text::from("one\ntwo"), metadata: Default::default(), bytes: 7 };
    /// editor.handle(Event::Service(ServiceMessage::FileLoaded { buffer, result: Ok(file) }));
    ///
    /// editor.set_cursor_position(Position::new(LineIdx::new(9), ByteCol::new(9)));
    /// assert_eq!(editor.window().cursor(), Position::new(LineIdx::new(1), ByteCol::new(2)));
    /// # Ok(())
    /// # }
    /// ```
    pub fn set_cursor_position(&mut self, pos: Position) {
        if self.text().is_none() {
            return;
        }
        let pos = self.clamped(pos);
        self.set_cursor(pos);
        self.clamp_cursor();
        let pos = self.window.cursor();
        self.set_cursor(pos);
        self.scroll_to_cursor();
        self.redraw = true;
    }

    /// Returns `true` if the window has a status line (`laststatus`).
    #[must_use]
    pub fn has_status_line(&self) -> bool {
        self.options
            .number(OptionId::LastStatus, OptionContext::default())
            == 2
    }

    // ---------------------------------------------------------------------------------------
    // Messages.
    // ---------------------------------------------------------------------------------------

    fn set_message(&mut self, kind: MessageKind, text: String) {
        self.show_message(kind, text, true);
    }

    /// Shows a message; `history` adds it to the history `:messages` lists.
    fn show_message(&mut self, kind: MessageKind, text: String, history: bool) {
        if kind != MessageKind::Error && self.error_unseen {
            return;
        }
        self.message_serial = self.message_serial.wrapping_add(1);
        if history {
            self.message_history.push(kind, &text);
        }
        if self.message_needs_view(kind, &text) {
            // Instead of Vim's "Press ENTER" prompt, the whole message is shown in the output
            // view, where it is seen; the command line is cleared, as after Vim's prompt.
            self.error_unseen = false;
            self.message = None;
            self.open_output([(kind, text)]);
            return;
        }
        self.error_unseen = kind == MessageKind::Error;
        self.message = Some(Message {
            text,
            kind,
            at: self.clock.now(),
        });
        self.redraw = true;
    }

    fn info(&mut self, text: impl Into<String>) {
        self.set_message(MessageKind::Info, text.into());
    }

    /// Shows a warning (Vim's `give_warning()`).
    fn warn(&mut self, text: impl Into<String>) {
        self.set_message(MessageKind::Warning, text.into());
    }

    /// Shows text on the command line without adding it to the message history, as Vim
    /// echoes a search.
    fn echo(&mut self, text: impl Into<String>) {
        self.show_message(MessageKind::Info, text.into(), false);
    }

    /// Shows an error and fails the current command, which stops a running macro.
    fn error(&mut self, text: impl Into<String>) {
        self.set_message(MessageKind::Error, text.into());
        self.failed = true;
    }

    /// Fails the current command without a message (Vim beeps).
    fn fail(&mut self) {
        self.failed = true;
    }

    fn clear_message(&mut self) {
        if !self.error_unseen {
            self.message = None;
        }
    }

    // ---------------------------------------------------------------------------------------
    // Options.
    // ---------------------------------------------------------------------------------------

    fn number_option(&self, id: OptionId) -> usize {
        usize::try_from(self.options.number(id, self.option_context())).unwrap_or(0)
    }

    fn flag_option(&self, id: OptionId) -> bool {
        self.options.flag(id, self.option_context())
    }

    fn list_option(&self, id: OptionId) -> Vec<String> {
        match self.options.get(id, self.option_context()) {
            OptionValue::StringList(items) => items,
            OptionValue::String(s) | OptionValue::FlagList(s) => {
                s.split(',').map(str::to_string).collect()
            }
            OptionValue::Bool(_) | OptionValue::Number(_) => Vec::new(),
        }
    }

    fn tabstop(&self) -> usize {
        self.number_option(OptionId::TabStop).max(1)
    }

    fn shiftwidth(&self) -> usize {
        match self.number_option(OptionId::ShiftWidth) {
            0 => self.tabstop(),
            n => n,
        }
    }

    fn keywords(&self) -> Keywords {
        Keywords::parse(&self.list_option(OptionId::IsKeyword).join(","))
    }

    fn startofline(&self) -> bool {
        self.flag_option(OptionId::StartOfLine)
    }

    /// The register an unnamed delete or put uses: with both `unnamed` and `unnamedplus` in
    /// 'clipboard', `+` prevails (Vim's adjust_clip_reg()).
    fn clipboard_option(&self) -> ClipboardOption {
        match self.clipboard_flags() {
            (_, true) => ClipboardOption::UnnamedPlus,
            (true, false) => ClipboardOption::Unnamed,
            (false, false) => ClipboardOption::None,
        }
    }

    /// Whether 'clipboard' holds `unnamed` and `unnamedplus`.
    fn clipboard_flags(&self) -> (bool, bool) {
        let items = self.list_option(OptionId::Clipboard);
        (
            items.iter().any(|i| i == "unnamed"),
            items.iter().any(|i| i == "unnamedplus"),
        )
    }

    /// Returns `true` if the window's buffer is on the persistence skip list (design §18), or
    /// may be because its file has not been classified yet.
    fn in_skip_listed_buffer(&self) -> bool {
        self.current_buffer()
            .is_some_and(Buffer::may_be_skip_listed)
    }

    // ---------------------------------------------------------------------------------------
    // Keys.
    // ---------------------------------------------------------------------------------------

    fn handle_key(&mut self, key: KeyInput) {
        self.redraw = true;
        if self.askpass_input_active() {
            self.askpass_key(key);
            return;
        }
        if self.holds_input() {
            if key != KeyInput::ctrl('c') {
                self.typeahead.push_typed(key);
            } else if self.clipboard_wait.is_some() {
                self.cancel_clipboard_wait();
            } else if self.shell_running() {
                // Like Vim's got_int, the interrupt also ends the commands that wait for it.
                self.interrupt_shell();
                self.abandon_commands();
            } else if self.commands_hold_input() {
                self.interrupt_commands();
            } else if self.startup_waits() {
                self.interrupt_startup();
            } else if self.holds_input() {
                self.interrupt_read_wait();
            }
            return;
        }
        if key == KeyInput::ctrl('c') {
            self.interrupt_mapping_wait();
        }
        self.typeahead.push_typed(key);
        self.run_typeahead();
    }

    /// Returns `true` while the window's file is being read or read again. Vim reads a file
    /// before it takes the next key, so keys typed meanwhile wait: an edit made to the text
    /// being replaced would be lost.
    fn reading_window_file(&self) -> bool {
        let id = self.window.buffer();
        self.reloading.contains(&id)
            || self
                .buffers
                .get(id)
                .is_some_and(|b| matches!(b.load_state(), LoadState::Loading { .. }))
    }

    /// Returns `true` while typed keys and pastes wait: for the clipboard (gap G5), for a
    /// shell command, for commands that wait for a job or a file (see `global`), or for the
    /// window's file to be read.
    fn holds_input(&self) -> bool {
        self.clipboard_wait.is_some()
            || self.startup_waits()
            || self.shell_running()
            || self.commands_hold_input()
            || (!self.read_wait_interrupted && self.reading_window_file())
    }

    /// `<C-c>` while the window's file is read: the keys typed meanwhile are dropped, and
    /// keys are taken again, but the text cannot be changed until it has been read.
    fn interrupt_read_wait(&mut self) {
        self.read_wait_interrupted = true;
        self.typeahead.clear();
        self.parser.reset();
        self.info("Interrupted");
    }

    /// Runs the keys held while the window's file was read, once it has been.
    fn after_read(&mut self) {
        if !self.reading_window_file() {
            self.read_wait_interrupted = false;
        }
        if !self.holds_input() {
            self.run_typeahead();
        }
    }

    /// Returns `false`, with Vim's E1240, if `count` copies of `bytes` bytes are more than
    /// [`MAX_REPEATED_BYTES`].
    pub(super) fn check_repeated_size(&mut self, bytes: usize, count: usize) -> bool {
        if bytes
            .checked_mul(count)
            .is_some_and(|total| total <= MAX_REPEATED_BYTES)
        {
            return true;
        }
        self.text_too_long();
        false
    }

    /// Reports that a command would make too much text (Vim's E1240).
    pub(super) fn text_too_long(&mut self) {
        self.error("E1240: Resulting text too long");
        self.fail();
    }

    /// Returns `false`, with a message, if the window's buffer cannot be changed: its file has
    /// not been read yet, or 'modifiable' is off (`:help E21`).
    pub(super) fn check_modifiable(&mut self) -> bool {
        let id = self.window.buffer();
        let Some(buf) = self.buffers.get(id) else {
            return false;
        };
        let name = buf.display_name();
        let text = if !self.flag_option(OptionId::Modifiable) {
            "E21: Cannot make changes, 'modifiable' is off".to_string()
        } else if self.reloading.contains(&id)
            || matches!(buf.load_state(), LoadState::Loading { .. })
        {
            format!("guru: \"{name}\" is still being read")
        } else if buf.load_state() == LoadState::NotLoaded {
            format!("guru: \"{name}\" has not been read; use :e to read it")
        } else {
            return true;
        };
        self.error(text);
        self.fail();
        false
    }

    /// Runs one key in the current mode.
    fn process_key(&mut self, key: KeyInput) {
        if self.askpass_input_active() {
            // No view drawn over the text (the picker, a popup, the output) takes what is
            // typed for a password (G23).
            self.command_line_key(key);
            return;
        }
        if self.prompt.is_some() {
            // The next key answers the question, as in Vim's confirm().
            self.prompt_key(key);
            self.resume_commands();
            return;
        }
        if self.confirm.is_some() {
            self.confirm_key(key);
            return;
        }
        if self.picker.is_some() {
            self.picker_key(key);
            // A picker opened with `<C-o>` was that command: once it closes, Insert mode goes
            // on, in whatever window the pick went to.
            if self.picker.is_none()
                && self.mode == Mode::InsertNormal
                && self.clipboard_wait.is_none()
            {
                self.resume_insert();
            }
            return;
        }
        if self.popup.is_some() && self.popup_key(key) {
            return;
        }
        if self.output.is_some() && self.output_key(key) {
            return;
        }
        let shown = self.mode_display();
        let serial = self.message_serial;
        match self.mode {
            Mode::Normal | Mode::Visual(_) | Mode::InsertNormal => self.normal_key(key),
            Mode::Insert | Mode::Replace => self.insert_key(key),
            Mode::CommandLine => self.command_line_key(key),
        }
        // Showing or removing the mode message, or `recording`, clears the command line
        // (Vim's showmode()): a message from an earlier key would hide the new mode.
        if self.message_serial == serial && self.mode_display() != shown {
            self.clear_message();
        }
    }

    /// What the command line shows when there is no message: the mode, if 'showmode' is
    /// set, and the register being recorded into.
    fn mode_display(&self) -> (Option<&'static str>, Option<RegisterName>) {
        let mode = self
            .options
            .flag(OptionId::ShowMode, self.option_context())
            .then(|| self.mode.show())
            .flatten();
        (mode, self.recording())
    }

    /// Inserts pasted text: as one undo step in Insert mode and in Normal mode (before the
    /// cursor, like `P`), and its first line on the command line.
    fn handle_paste(&mut self, text: &str) {
        self.redraw = true;
        if self.askpass_input_active() {
            self.paste_command_line(text);
            return;
        }
        if self.prompt.is_some() || self.confirm.is_some() {
            // A question is answered with one key; pasted text does not answer it.
            return;
        }
        if self.picker.is_some() {
            self.paste_picker(text);
            return;
        }
        match self.mode {
            Mode::CommandLine => {
                self.paste_command_line(text);
                self.update_search_preview();
            }
            Mode::Insert | Mode::Replace => self.paste_insert(text),
            Mode::Normal | Mode::Visual(_) | Mode::InsertNormal => self.paste_normal(text),
        }
    }

    // ---------------------------------------------------------------------------------------
    // Services.
    // ---------------------------------------------------------------------------------------

    fn handle_service(&mut self, message: ServiceMessage) {
        match message {
            ServiceMessage::LoadProgress {
                buffer,
                bytes,
                total,
            } => {
                let Some(buf) = self.buffers.get_mut(buffer) else {
                    return;
                };
                buf.set_load_state(LoadState::Loading { bytes, total });
                if buffer == self.window.buffer() {
                    let progress = match total {
                        Some(total) if total > 0 => {
                            format!("{}%", bytes.saturating_mul(100) / total)
                        }
                        _ => format!("{bytes} bytes"),
                    };
                    let text = format!("\"{}\" loading... {progress}", buf.display_name());
                    self.info(text);
                }
            }
            // Messages that change buffers wait until the command waiting for the clipboard
            // has run.
            ServiceMessage::FileLoaded { .. }
            | ServiceMessage::FileWritten { .. }
            | ServiceMessage::FileChanged { .. }
            | ServiceMessage::FileTouched { .. }
            | ServiceMessage::RecoveryFound { .. }
            | ServiceMessage::UndoRead { .. }
            | ServiceMessage::TreeOperationDone { .. }
            | ServiceMessage::Agent(_)
                if self.clipboard_wait.is_some() =>
            {
                self.deferred.push(message);
            }
            ServiceMessage::FileLoaded { buffer, result } if self.is_reader(buffer) => {
                self.read_done(buffer, result);
            }
            ServiceMessage::FileLoaded { buffer, result } => {
                // Commands that wait for the read go on once it is done (see `global`); a
                // failure from before it is not theirs.
                let frames = self.in_frame();
                if frames {
                    self.failed = false;
                }
                match result {
                    Ok(file) => self.file_loaded(buffer, file),
                    Err(failure) => self.load_failed(buffer, &failure),
                }
                self.lsp_edit_buffer_read(buffer);
                self.agent_buffer_read(buffer);
                if let Some((_, commands)) = self.startup_commands.take_if(|(b, _)| *b == buffer) {
                    self.run_commands(commands);
                }
                if frames {
                    self.resume_commands();
                    if self.failed && self.typeahead.has_stuffed() {
                        self.typeahead.clear_stuffed();
                        self.parser.reset();
                    }
                }
                self.after_read();
            }
            ServiceMessage::FileWritten {
                buffer,
                revision,
                location,
                result,
            } => {
                let frames = self.in_frame();
                if frames {
                    self.failed = false;
                }
                let saved = result.is_ok();
                self.file_written(buffer, revision, &location, result);
                if saved {
                    self.lsp_saved(buffer);
                    self.git_refresh();
                }
                if frames {
                    self.resume_commands();
                    self.after_commands_resumed();
                }
            }
            ServiceMessage::FileChanged { buffer, change } => self.file_changed(buffer, change),
            ServiceMessage::FileTouched { buffer } => self.file_touched(buffer),
            ServiceMessage::RecoveryFound {
                buffer,
                explicit,
                found,
            } => self.recovery_found(buffer, explicit, found),
            ServiceMessage::RecoveryStatus { buffer, problem } => {
                self.recovery_status(buffer, problem);
            }
            ServiceMessage::UndoRead {
                buffer,
                revision,
                result,
            } => self.undo_read(buffer, revision, result),
            ServiceMessage::SearchDone { id, outcome } => self.search_done(id, outcome),
            ServiceMessage::DirectoryChecked { location, check } => {
                self.directory_checked(&location, check);
            }
            ServiceMessage::DirectoryListed { id, entries } => self.directory_listed(id, entries),
            ServiceMessage::TreeListed { location, result } => self.tree_listed(&location, result),
            ServiceMessage::TreeOperationDone { operation, result } => {
                self.agent_tree_operation_done(&operation, &result);
                self.tree_operation_done(&operation, result);
            }
            ServiceMessage::DirectoryChanged { location } => self.tree_directory_changed(location),
            ServiceMessage::PickerResults(results) => self.picker_results(*results),
            ServiceMessage::PickerPreview(preview) => self.picker_preview(*preview),
            ServiceMessage::PickerExported { id, items, more } => {
                self.picker_exported(id, items, more);
            }
            ServiceMessage::ShellDone { id, result } => {
                self.shell_done(id, result);
                // A shell command may have changed the repository.
                self.git_refresh();
            }
            ServiceMessage::JobStarted { id, fallback } => self.job_started(id, fallback),
            ServiceMessage::JobOutput { id, text } => self.job_output(id, &text),
            ServiceMessage::JobDone { id, result } => {
                let waited = self.waiting_job.take_if(|job| *job == id).is_some();
                if waited {
                    // Its failure is that of the command that waited.
                    self.failed = false;
                }
                self.job_done(id, result, waited);
                if waited {
                    self.resume_commands();
                    self.after_commands_resumed();
                }
            }
            ServiceMessage::Resumed => self.resumed(),
            ServiceMessage::StateLoaded { state, notice } => {
                self.state_loaded(&state, notice);
                self.trust_state_loaded(&state.trust);
            }
            ServiceMessage::StateSaveFailed { message } => {
                self.set_message(MessageKind::Error, message);
            }
            ServiceMessage::Lsp(event) => self.lsp_event(*event),
            ServiceMessage::Remote(event) => self.remote_event(*event),
            ServiceMessage::Agent(event) => self.agent_event(*event),
            ServiceMessage::ProjectConfigFound(found) => {
                self.project_config_found(found.map(|f| *f))
            }
            ServiceMessage::ApprovedConfigRead { hash, result } => {
                self.approved_config_read(&hash, result);
            }
            ServiceMessage::ConfigLoaded(update) => self.config_loaded(*update),
            ServiceMessage::Parsed(result) => self.syntax_parsed(*result),
            ServiceMessage::Highlighted(result) => self.syntax_highlighted(*result),
            ServiceMessage::DiffDone(done) => self.diff_done(*done),
            ServiceMessage::Git(event) => self.git_event(*event),
            ServiceMessage::ThemeLoaded { name, path, result } => {
                self.theme_loaded(&name, &path, result);
            }
            ServiceMessage::FileClassified {
                buffer,
                location,
                skip_listed,
            } => self.file_classified(buffer, &location, skip_listed),
            ServiceMessage::Busy { service } => {
                self.set_message(
                    MessageKind::Error,
                    format!("guru: the {service} is busy; try again"),
                );
            }
            ServiceMessage::ClipboardText {
                selection,
                request,
                text,
            } => {
                self.clipboard_arrived(selection, request, text);
            }
            ServiceMessage::ClipboardWriteFailed { selection, text } => {
                // No clipboard is reachable: from now on the terminal carries the text, and
                // reads use the text written last (design §6.5).
                if self.clipboard_access == ClipboardAccess::ReadWrite {
                    self.clipboard_access = ClipboardAccess::WriteOnly;
                    self.set_clipboard(selection, text);
                }
            }
        }
    }

    fn file_loaded(&mut self, buffer: BufferId, file: LoadedFile) {
        let reload = self.reloading.contains(&buffer);
        let Some(buf) = self.buffers.get(buffer) else {
            return;
        };
        if !reload && !matches!(buf.load_state(), LoadState::Loading { .. }) {
            // The buffer was abandoned while its file was read.
            return;
        }
        let metadata = file.metadata;
        let bytes = file.bytes;
        // A mark, a jump, or an earlier visit says where the cursor goes.
        let placed = buf.last_cursor().is_some();
        // Vim counts the lines read: an empty file has none.
        let lines = if bytes == 0 { 0 } else { file.text.len_lines() };
        if reload {
            self.reloaded(buffer, file);
            self.reloading.retain(|b| *b != buffer);
            // The changes were discarded.
            self.remove_recovery(buffer);
            self.restart_syntax(buffer);
        } else {
            let now = self.undo_clock();
            if let Some(buf) = self.buffers.get_mut(buffer) {
                buf.set_loaded(file.text, metadata, now);
            }
        }
        // A file with characters that could not be decoded is read-only, as in Vim, so that
        // writing it does not silently replace them.
        let read_only = metadata.read_only || self.read_only_all || metadata.conversion_error;
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        let local = buf.options_mut();
        let fileformat = metadata.line_ending.to_string();
        let _ = local.set(OptionId::FileFormat, OptionValue::String(fileformat));
        let _ = local.set(OptionId::EndOfLine, OptionValue::Bool(metadata.end_of_line));
        let _ = local.set(OptionId::ReadOnly, OptionValue::Bool(read_only));
        let _ = local.set(
            OptionId::FileEncoding,
            OptionValue::String(metadata.encoding.to_string()),
        );
        let _ = local.set(OptionId::Binary, OptionValue::Bool(metadata.binary));
        if metadata.binary {
            // As `:set binary` does in Vim (design §5.6, D33).
            let _ = local.set(OptionId::ExpandTab, OptionValue::Bool(false));
            let _ = local.set(OptionId::TextWidth, OptionValue::Number(0));
            let _ = local.set(OptionId::FixEndOfLine, OptionValue::Bool(false));
        }

        let mut flags = Vec::new();
        if read_only {
            flags.push("[readonly]".to_string());
        }
        if metadata.binary {
            flags.push("[binary]".to_string());
        } else if metadata.encoding != crate::core::buffer::Encoding::Utf8 {
            flags.push(format!("[{}]", metadata.encoding));
        }
        if metadata.conversion_error {
            flags.push("[CONVERSION ERROR]".to_string());
        }
        if metadata.line_ending == LineEnding::Dos {
            flags.push("[dos]".to_string());
        }
        if !metadata.end_of_line && bytes > 0 {
            flags.push("[noeol]".to_string());
        }
        let mut text = format!("\"{}\"", buf.display_name());
        for flag in flags {
            text.push(' ');
            text.push_str(&flag);
        }
        text.push_str(&format!(" {lines}L, {bytes}B"));
        if !reload && let Some(location) = buf.location().cloned() {
            self.effects.push(Effect::WatchFile { buffer, location });
        }

        if buffer == self.window.buffer() {
            if !reload {
                self.window.set_buffer(buffer);
                self.leave_visual_quietly();
                self.insert = None;
                self.mode = Mode::Normal;
                self.line_undo = None;
                self.restore_cursor(buflist::ReturnColumn::FirstNonBlank);
                self.scroll_to_cursor();
            }
            self.info(text);
        }
        if !reload {
            // After the file's message, as Vim's FileType autocommands run after it, so that
            // a warning that highlighting is off shows.
            self.detect_filetype(buffer);
            self.restore_file_state(buffer, placed);
            // The undo file before the recovery data: the persist service answers in order,
            // so the history is in place when recovering without asking (`guru -r`) adds the
            // recovered text as one more undo step (review M9 M-4).
            self.load_undo_file(buffer);
            self.find_recovery(buffer);
            self.remember_recent(buffer);
            self.go_to_picked_position(buffer);
            self.go_to_entry_position(buffer);
        }
        self.redraw = true;
    }

    fn load_failed(&mut self, buffer: BufferId, failure: &LoadFailure) {
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        let name = buf.display_name();
        if self.reloading.contains(&buffer) {
            // The text stays as it was; only reading again failed.
            self.reloading.retain(|b| *b != buffer);
            if buffer == self.window.buffer() {
                let text = match failure.kind {
                    LoadFailureKind::NotFound => {
                        format!("E211: File \"{name}\" no longer available")
                    }
                    _ => format!("guru: could not read \"{name}\" again: {}", failure.detail),
                };
                self.error(text);
            }
            return;
        }
        if !matches!(buf.load_state(), LoadState::Loading { .. }) {
            // The buffer was abandoned while its file was read.
            return;
        }
        let (state, kind, text) = match failure.kind {
            LoadFailureKind::NotFound => (
                LoadState::New,
                MessageKind::Info,
                format!("\"{name}\" [New]"),
            ),
            LoadFailureKind::PermissionDenied => (
                LoadState::Failed,
                MessageKind::Error,
                format!("\"{name}\" [Permission Denied]"),
            ),
            LoadFailureKind::IsDirectory => (
                LoadState::Failed,
                MessageKind::Error,
                format!("\"{name}\" is a directory"),
            ),
            LoadFailureKind::KeptChanging => (
                LoadState::Failed,
                MessageKind::Error,
                format!("guru: could not read \"{name}\": it kept changing while being read"),
            ),
            LoadFailureKind::TooLarge => (
                LoadState::Failed,
                MessageKind::Error,
                format!("guru: could not read \"{name}\": {}", failure.detail),
            ),
            // Nothing was read, so the buffer can be read again later.
            LoadFailureKind::Busy => (
                LoadState::NotLoaded,
                MessageKind::Error,
                format!("guru: \"{name}\" was not read: {}", failure.detail),
            ),
            LoadFailureKind::Other => (
                LoadState::Failed,
                MessageKind::Error,
                format!("guru: could not read \"{name}\": {}", failure.detail),
            ),
        };
        buf.set_load_state(state);
        if state == LoadState::New {
            // A new file gets its type from its name (Vim's `BufNewFile`).
            self.detect_filetype(buffer);
        }
        if buffer == self.window.buffer() {
            self.set_message(kind, text);
        }
        if state == LoadState::New {
            // A file that was never written can still have recovery data.
            self.find_recovery(buffer);
            // The cursor goes where the picker or a list entry said, as after a read.
            self.go_to_picked_position(buffer);
            self.go_to_entry_position(buffer);
        } else {
            // Nothing was read: the place waiting for the text is forgotten, so that a later
            // read does not move the cursor there.
            self.picked_position.take_if(|(b, _, _)| *b == buffer);
            self.forget_entry_position(buffer);
        }
    }

    fn update_file_registers(&mut self) {
        let current = self
            .current_buffer()
            .filter(|b| b.location().is_some())
            .map(Buffer::display_name);
        self.registers.set_file_names(current, None);
    }

    // ---------------------------------------------------------------------------------------
    // Registers and the clipboard.
    // ---------------------------------------------------------------------------------------

    /// Resolves the register a command uses: the `clipboard` option routes unnamed
    /// operations to `*` or `+` (`:help 'clipboard'`).
    fn resolve_register(&self, register: Option<RegisterName>) -> Option<RegisterName> {
        match register {
            None | Some(RegisterName::Unnamed) => match self.clipboard_option() {
                ClipboardOption::None => None,
                ClipboardOption::Unnamed => Some(RegisterName::Selection),
                ClipboardOption::UnnamedPlus => Some(RegisterName::Clipboard),
            },
            other => other,
        }
    }

    /// The register a put reads. 'clipboard' routes an unnamed put to `+` or `*`, except when
    /// the unnamed register holds text from a buffer on the skip list, which was not sent to
    /// the system clipboard (see [`Editor::store_register`]).
    fn put_register(&self, register: Option<RegisterName>) -> RegisterName {
        let unnamed = matches!(register, None | Some(RegisterName::Unnamed));
        if unnamed && self.registers.is_sensitive(RegisterName::Unnamed) {
            return RegisterName::Unnamed;
        }
        self.resolve_register(register)
            .unwrap_or(RegisterName::Unnamed)
    }

    /// Stores yanked or deleted text, and sends text for `+` and `*` to the system clipboard.
    ///
    /// As in Vim's op_yank(), a yank into no named register fills register 0 and is copied to
    /// `*` and `+` as 'clipboard' asks; a delete goes to the register 'clipboard' names. Text
    /// from a buffer on the persistence skip list goes to the system clipboard only when `+`
    /// or `*` is named: clipboard managers often keep a history on disk (design §18, G26).
    fn store_register(
        &mut self,
        register: Option<RegisterName>,
        value: RegisterValue,
        reason: WriteReason,
    ) {
        let sensitive = self.in_skip_listed_buffer();
        let value = value.with_sensitive(sensitive);
        let unnamed = matches!(register, None | Some(RegisterName::Unnamed));
        let (star, plus) = self.clipboard_flags();
        if unnamed && (star || plus) {
            if sensitive {
                let _ = self.registers.write(None, value, reason);
                return;
            }
            if reason == WriteReason::Yank {
                let _ = self.registers.write(None, value.clone(), reason);
                for (wanted, name) in [
                    (star, RegisterName::Selection),
                    (plus, RegisterName::Clipboard),
                ] {
                    if wanted {
                        self.registers.set_clipboard(name, value.clone());
                        self.send_clipboard(name);
                    }
                }
                return;
            }
        }
        let name = self.resolve_register(register);
        if let Some(clipboard) = self.registers.write(name, value, reason) {
            self.send_clipboard(clipboard);
        }
    }

    fn send_clipboard(&mut self, register: RegisterName) {
        if self.clipboard_access == ClipboardAccess::None {
            return;
        }
        let Some(selection) = clipboard_selection(register) else {
            return;
        };
        let Some(value) = self.registers.get(register) else {
            return;
        };
        self.set_clipboard(selection, ClipboardText::new(value.text()));
    }

    /// Sends text to the system clipboard, or through the terminal when only that works.
    fn set_clipboard(&mut self, selection: ClipboardSelection, text: ClipboardText) {
        let terminal = self.clipboard_access == ClipboardAccess::WriteOnly;
        if terminal && osc52_encoded_len(text.as_str().len()) > OSC52_PAYLOAD_LIMIT {
            self.info(format!(
                "guru: the text is too large for the terminal's clipboard ({} bytes)",
                text.as_str().len()
            ));
            return;
        }
        self.effects.push(Effect::SetClipboard {
            selection,
            text,
            terminal,
        });
    }

    /// Returns `true` if the register must first be read from the system clipboard; then a
    /// read has been requested and `resume` runs when the text arrives (gap G5).
    fn needs_clipboard(&mut self, register: RegisterName, resume: repeat::Resume) -> bool {
        if self.clipboard_access != ClipboardAccess::ReadWrite {
            return false;
        }
        let Some(selection) = clipboard_selection(register) else {
            return false;
        };
        self.wait_for_clipboard(selection, resume)
    }

    /// Returns `true` if `selection` must first be read; then a read has been requested and
    /// `resume` runs when the text arrives.
    fn wait_for_clipboard(
        &mut self,
        selection: ClipboardSelection,
        resume: repeat::Resume,
    ) -> bool {
        if self.clipboard_access != ClipboardAccess::ReadWrite
            || self.clipboard_fresh.contains(&selection)
        {
            return false;
        }
        self.clipboard_requests = self.clipboard_requests.wrapping_add(1);
        let request = self.clipboard_requests;
        self.clipboard_wait = Some(ClipboardWait {
            selection,
            request,
            resume,
        });
        self.effects
            .push(Effect::ReadClipboard { selection, request });
        self.effects.push(Effect::SetTimer {
            id: CLIPBOARD_TIMER,
            after: CLIPBOARD_TIMEOUT,
        });
        true
    }

    fn clipboard_arrived(
        &mut self,
        selection: ClipboardSelection,
        request: u64,
        text: Option<ClipboardText>,
    ) {
        // An answer to a read that timed out is late: the command it was for has run.
        let Some(wait) = self
            .clipboard_wait
            .take_if(|w| w.request == request && w.selection == selection)
        else {
            return;
        };
        self.effects.push(Effect::CancelTimer {
            id: CLIPBOARD_TIMER,
        });
        let register = register_for(selection);
        match text {
            Some(text) => {
                let value = register_value_from_clipboard(text.as_str());
                self.registers.set_clipboard(register, value);
            }
            None => self.info("guru: could not read the clipboard; using the last text yanked"),
        }
        self.resume_after_clipboard(selection, wait.resume);
    }

    fn clipboard_timed_out(&mut self) {
        let Some(wait) = self.clipboard_wait.take() else {
            return;
        };
        self.info("guru: the clipboard did not answer; using the last text yanked");
        self.resume_after_clipboard(wait.selection, wait.resume);
    }

    fn cancel_clipboard_wait(&mut self) {
        if self.clipboard_wait.take().is_some() {
            self.effects.push(Effect::CancelTimer {
                id: CLIPBOARD_TIMER,
            });
            // Like any interrupt, `<C-c>` also drops the keys typed while waiting.
            self.typeahead.clear();
            self.forget_askpass_keys();
            self.parser.reset();
            self.clipboard_fresh.clear();
            self.info("Interrupted");
            self.abandon_commands();
            if self.mode == Mode::InsertNormal {
                // The command `<C-o>` ran did not finish; Insert mode continues.
                self.resume_insert();
            }
            self.run_deferred();
            self.run_typeahead();
        }
    }

    fn resume_after_clipboard(&mut self, selection: ClipboardSelection, resume: repeat::Resume) {
        // A command that reads both selections (a `.`) waits for each in turn; the ones read
        // already are not read again.
        self.clipboard_fresh.push(selection);
        self.run_resume(resume);
        self.resume_commands();
        if self.clipboard_wait.is_none() {
            self.clipboard_fresh.clear();
            if self.mode == Mode::InsertNormal {
                // The command run with `<C-o>` has finished.
                self.resume_insert();
            }
        }
        self.after_key();
        self.run_deferred();
        self.run_typeahead();
    }

    fn run_deferred(&mut self) {
        for message in std::mem::take(&mut self.deferred) {
            self.handle_service(message);
        }
    }

    // ---------------------------------------------------------------------------------------
    // Changing text.
    // ---------------------------------------------------------------------------------------

    /// Applies `edits` to the window's buffer as one transaction and passes the change set to
    /// everything that tracks positions (plan M1.1): the undo group, marks, the jump list,
    /// the change list, and the cursor. Returns `None`, with an error message, if the buffer
    /// could not be changed.
    fn apply_edits(&mut self, edits: Vec<Edit>) -> Option<ChangeSet> {
        if !self.check_modifiable() {
            return None;
        }
        let change = self.apply_transaction(edits)?;
        self.warn_if_readonly();
        Some(change)
    }

    /// Applies `edits` as [`Editor::apply_edits`] does, but without its checks and warnings:
    /// for replacing the text with the file read again.
    fn apply_transaction(&mut self, edits: Vec<Edit>) -> Option<ChangeSet> {
        let transaction = Transaction::new(edits);
        if transaction.is_noop() {
            return None;
        }
        let id = self.window.buffer();
        let cursor = self.window.cursor();
        let buf = self.buffers.get_mut(id)?;
        if let Err(fault) = transaction.validate(buf.text()) {
            crate::core::violation::report("Editor::apply_edits", WELL_FORMED);
            self.error(format!("guru: internal error: {fault}"));
            return None;
        }
        self.note_line_undo(&transaction);
        let now = self.undo_clock();
        let buf = self.buffers.get_mut(id)?;
        match buf.apply(&transaction) {
            Ok(change) => {
                buf.undo_tree_mut().record(&change, cursor, now);
                self.after_change(id, &change, true);
                Some(change)
            }
            Err(error) => {
                self.error(format!("guru: internal error: {error}"));
                None
            }
        }
    }

    /// Updates positions after `change` was applied to `buffer`.
    fn after_change(&mut self, buffer: BufferId, change: &ChangeSet, record: bool) {
        let textwidth = self.number_option(OptionId::TextWidth);
        let cursor = self.window.cursor();
        if let Some(buf) = self.buffers.get(buffer) {
            self.search.texts.update(buffer, buf.revision(), change);
        }
        if let Some(buf) = self.buffers.get_mut(buffer) {
            buf.marks_mut().map(change);
            if let Some(last) = buf.last_cursor() {
                buf.set_last_cursor(map_kept(last, change));
            }
            if let Some(mut last) = buf.last_visual() {
                last.anchor = map_kept(last.anchor, change);
                last.cursor = map_kept(last.cursor, change);
                buf.set_last_visual(last);
            }
            if record && let Some(first) = change.records().first() {
                buf.marks_mut().record_change(first.start, textwidth);
            }
        }
        self.syntax_edited(buffer, change);
        self.lsp_changed(buffer, change);
        self.window.jumps_mut().map(buffer, change);
        self.window.tags_mut().map(buffer, change);
        self.map_other_windows(buffer, change);
        self.map_line_undo(buffer, change);
        if let Some(run) = self.global.as_mut() {
            run.map(buffer, change);
        }
        if let Some(pcmark) = self.pcmark.as_mut()
            && buffer == self.window.buffer()
        {
            *pcmark = map_kept(*pcmark, change);
        }
        for (b, pos) in self.file_marks.iter_mut().flatten() {
            if *b == buffer {
                *pos = map_kept(*pos, change);
            }
        }
        if buffer == self.window.buffer() {
            let moved = change.map_position(cursor, Bias::Left);
            self.window.set_cursor_keep_curswant(moved);
            if let Some(visual) = self.visual.as_mut() {
                visual.anchor = change.map_position(visual.anchor, Bias::Left);
            }
        }
        self.redraw = true;
    }

    /// Ends the current undo step; the next change starts a new one. While `:g` or
    /// `:normal` runs, its changes stay in one step (`:help :g`), also those made when a
    /// wait in it ends, such as a filter's.
    fn commit_undo(&mut self) {
        if self.global.is_some() || self.normal_depth > 0 || !self.normal_runs.is_empty() {
            return;
        }
        self.end_undo_step();
    }

    /// Ends the current undo step even while `:g` or `:normal` runs: before an undo or a redo,
    /// which needs the step complete (Vim's `u_undo()` syncs).
    fn end_undo_step(&mut self) {
        let levels = self
            .options
            .number(OptionId::UndoLevels, self.option_context());
        if let Some(buf) = self.buffers.get_mut(self.window.buffer()) {
            buf.undo_tree_mut().commit(levels);
        }
    }

    // ---------------------------------------------------------------------------------------
    // The cursor.
    // ---------------------------------------------------------------------------------------

    fn text(&self) -> Option<&Text> {
        self.current_buffer().map(Buffer::text)
    }

    /// Puts the cursor at `pos`, setting `curswant` from its display column. Outside Insert
    /// mode the cursor is shown on the last cell of a tab, which is the column `curswant`
    /// keeps (Vim's `getvvcol()`), unless 'list' shows tabs as `^I`.
    fn set_cursor(&mut self, pos: Position) {
        let tabstop = self.tabstop();
        let on_tab_end = !self.mode.is_insert() && self.tab_shown_as_space();
        let want = self
            .text()
            .and_then(|t| t.line(pos.line))
            .map_or(DisplayCol::ZERO, |l| {
                let start = display_col_of(l, pos.col, tabstop);
                let is_tab = l
                    .get_byte_slice(pos.col.get()..)
                    .and_then(|rest| rest.chars().next())
                    == Some('\t');
                if on_tab_end && is_tab {
                    let width = tabstop - start.get() % tabstop;
                    DisplayCol::new(start.get() + width - 1)
                } else {
                    start
                }
            });
        self.window.set_cursor(pos, want);
    }

    /// Returns `true` if tabs are shown as white space, not as `^I` ('list' without a `tab:`
    /// item in 'listchars').
    fn tab_shown_as_space(&self) -> bool {
        !self.flag_option(OptionId::List)
            || self
                .list_option(OptionId::ListChars)
                .iter()
                .any(|item| item.starts_with("tab:"))
    }

    /// Keeps the cursor on its buffer: on a line that exists, on a character boundary, and
    /// outside Insert mode never past the end of a non-empty line.
    fn clamp_cursor(&mut self) {
        let insert = self.mode.is_insert();
        let Some(text) = self.text() else {
            return;
        };
        let pos = clamp_position(text, self.window.cursor(), insert);
        if pos != self.window.cursor() {
            self.window.set_cursor_keep_curswant(pos);
        }
    }

    /// Moves the cursor to `line` and scrolls to keep it visible.
    fn move_to_line(&mut self, line: LineIdx, to_first_non_blank: bool) {
        self.put_cursor_on_line(line, to_first_non_blank);
        self.scroll_to_cursor();
    }

    /// Puts the cursor on `line`, either on its first non-blank (which also sets `curswant`)
    /// or at the column that covers `curswant`.
    fn put_cursor_on_line(&mut self, line: LineIdx, to_first_non_blank: bool) {
        let tabstop = self.tabstop();
        let Some(slice) = self.text().and_then(|t| t.line(line)) else {
            return;
        };
        if to_first_non_blank {
            let col = first_non_blank(slice);
            let want = display_col_of(slice, col, tabstop);
            self.window.set_cursor(Position::new(line, col), want);
        } else {
            let col = byte_col_at(slice, self.window.curswant(), tabstop);
            self.window
                .set_cursor_keep_curswant(Position::new(line, col));
        }
    }

    /// Leaves Visual mode without a message, remembering the selection for `gv`.
    fn leave_visual_quietly(&mut self) {
        if let Some(state) = self.visual.take() {
            let cursor = self.window.cursor();
            let to_end = self.window.curswant() == END_OF_LINE;
            if let Some(buf) = self.buffers.get_mut(self.window.buffer()) {
                buf.set_last_visual(LastVisual {
                    kind: state.kind,
                    anchor: state.anchor,
                    cursor,
                    to_end,
                });
                let (start, end) = if state.anchor <= cursor {
                    (state.anchor, cursor)
                } else {
                    (cursor, state.anchor)
                };
                buf.marks_mut().visual_start = Some(start);
                buf.marks_mut().visual_end = Some(end);
            }
        }
        if matches!(self.mode, Mode::Visual(_)) {
            self.mode = Mode::Normal;
        }
    }

    /// Returns the kind of the Visual selection, in Visual mode.
    fn visual_kind(&self) -> Option<VisualKind> {
        self.visual.map(|v| v.kind)
    }

    /// Takes and clears the interrupt flag.
    fn take_interrupt(&self) -> bool {
        self.interrupt
            .as_ref()
            .is_some_and(|flag| flag.swap(false, Ordering::SeqCst))
    }
}

/// Maps a position through a change, keeping it where it was if its text was deleted.
pub(super) fn map_kept(pos: Position, change: &ChangeSet) -> Position {
    match map_mark(pos, change) {
        MarkMove::Moved(pos) | MarkMove::Deleted(pos) => pos,
    }
}

fn clipboard_selection(register: RegisterName) -> Option<ClipboardSelection> {
    match register {
        RegisterName::Clipboard => Some(ClipboardSelection::Clipboard),
        RegisterName::Selection => Some(ClipboardSelection::Primary),
        _ => None,
    }
}

fn register_for(selection: ClipboardSelection) -> RegisterName {
    match selection {
        ClipboardSelection::Clipboard => RegisterName::Clipboard,
        ClipboardSelection::Primary => RegisterName::Selection,
    }
}

/// Text from the system clipboard is linewise if it ends with a line break, as in Vim.
fn register_value_from_clipboard(text: &str) -> RegisterValue {
    if text.ends_with('\n') {
        RegisterValue::linewise(text)
    } else {
        RegisterValue::charwise(text)
    }
}

/// Moves a position into `text`: onto its last line at most, onto a grapheme boundary, and, in
/// Normal mode (`insert` false), onto a character of a line that has one rather than past its
/// end.
fn clamp_position(text: &Text, pos: Position, insert: bool) -> Position {
    let line_idx = pos.line.min(text.last_line());
    let Some(line) = text.line(line_idx) else {
        return Position::new(line_idx, ByteCol::ZERO);
    };
    let len = line.len_bytes();
    let mut col = pos.col.get().min(len);
    if !insert && col >= len && len > 0 {
        col = prev_grapheme_boundary(line, len).unwrap_or(0);
    }
    if !is_grapheme_boundary(line, col) {
        col = prev_grapheme_boundary(line, col).unwrap_or(0);
    }
    Position::new(line_idx, ByteCol::new(col))
}
