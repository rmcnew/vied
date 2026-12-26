//! Buffers: text with its file metadata (design §5.1).

use std::fmt;
use std::time::Duration;

use contracts::requires;
use slotmap::new_key_type;

use crate::core::edit::VisualKind;
use crate::core::event::JournalRecord;
use crate::core::location::Location;
use crate::core::marks::BufferMarks;
use crate::core::options::{LocalOptions, OptionId, OptionValue};
use crate::core::syntax::BufferSyntax;
use crate::core::text::{ChangeSet, Position, Text, TextError, Transaction};
use crate::core::undo::UndoTree;
use crate::core::violation;

new_key_type! {
    /// Identifies a buffer. Keys are generational, so a stale id is detected rather than
    /// silently naming a newer buffer.
    pub struct BufferId;
}

/// A per-buffer counter that increases with every change to the buffer's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Revision(u64);

impl Revision {
    /// Returns the next revision.
    #[must_use]
    pub fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    /// Returns the raw counter.
    #[must_use]
    pub fn get(self) -> u64 {
        self.0
    }
}

/// An immutable copy of a buffer's text at a revision; cloning is O(1) (design §4.4).
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// The buffer it was taken from.
    pub buffer: BufferId,
    /// The revision it shows.
    pub revision: Revision,
    /// The text.
    pub text: Text,
}

/// What a buffer is used for; controls which commands apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BufferKind {
    /// A buffer backed by a file.
    File,
    /// A buffer with no file (`[No Name]`).
    Scratch,
    /// A help page (`:help help-buffer-options`): unlisted, and not modifiable.
    Help,
    /// The file tree of a tab page (design §14.1): unlisted, and not modifiable.
    Tree,
    /// A quickfix or location list (design §15, `:help quickfix-window`): unlisted, and not
    /// modifiable.
    Quickfix,
    /// The output of a background job (`:grep`, `:make`): unlisted, and not modifiable.
    Job,
    /// A version of a file that diff mode compares a buffer with (`:Git diff`, the recovery
    /// prompt's differences, `:Trust`'s changes, an agent's turn under review): unlisted, and
    /// not modifiable.
    DiffBase,
    /// The transcript of an agent session (design §16.4): unlisted, and not modifiable.
    AgentTranscript,
    /// The prompt of an agent session (design §16.4): unlisted and without a file, edited
    /// like any buffer; its text is never "modified", so that it never keeps guru from
    /// quitting.
    AgentPrompt,
}

/// A character encoding of a file (design §5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Encoding {
    /// UTF-8.
    #[default]
    Utf8,
    /// ISO-8859-1 (Latin-1), which maps each byte to one character and so reads any file.
    Latin1,
    /// UTF-16, little-endian.
    Utf16Le,
    /// UTF-16, big-endian.
    Utf16Be,
    /// Another encoding that the file service supports, by its canonical name (for
    /// `:e ++enc`).
    Named(&'static str),
}

/// The items of 'iskeyword' in a help buffer, as in Vim's help files: every printable ASCII
/// character but `*`, `|`, and `"`, which surround tags, links, and examples.
const HELP_KEYWORD: &[&str] = &["!-~", "^*", "^|", "^\"", "192-255"];

/// The encodings the file service supports by name, with the names Vim and the WHATWG
/// Encoding Standard give them, for [`Encoding::from_name`].
const NAMED_ENCODINGS: &[(&str, &str)] = &[
    ("ibm866", "IBM866"),
    ("cp866", "IBM866"),
    ("iso-8859-2", "ISO-8859-2"),
    ("latin2", "ISO-8859-2"),
    ("iso-8859-3", "ISO-8859-3"),
    ("iso-8859-4", "ISO-8859-4"),
    ("iso-8859-5", "ISO-8859-5"),
    ("iso-8859-6", "ISO-8859-6"),
    ("iso-8859-7", "ISO-8859-7"),
    ("iso-8859-8", "ISO-8859-8"),
    ("iso-8859-8-i", "ISO-8859-8-I"),
    ("iso-8859-10", "ISO-8859-10"),
    ("iso-8859-13", "ISO-8859-13"),
    ("iso-8859-14", "ISO-8859-14"),
    ("iso-8859-15", "ISO-8859-15"),
    ("latin9", "ISO-8859-15"),
    ("iso-8859-16", "ISO-8859-16"),
    ("koi8-r", "KOI8-R"),
    ("koi8-u", "KOI8-U"),
    ("macintosh", "macintosh"),
    ("macroman", "macintosh"),
    ("windows-874", "windows-874"),
    ("cp874", "windows-874"),
    ("windows-1250", "windows-1250"),
    ("cp1250", "windows-1250"),
    ("windows-1251", "windows-1251"),
    ("cp1251", "windows-1251"),
    ("windows-1252", "windows-1252"),
    ("cp1252", "windows-1252"),
    ("windows-1253", "windows-1253"),
    ("cp1253", "windows-1253"),
    ("windows-1254", "windows-1254"),
    ("cp1254", "windows-1254"),
    ("windows-1255", "windows-1255"),
    ("cp1255", "windows-1255"),
    ("windows-1256", "windows-1256"),
    ("cp1256", "windows-1256"),
    ("windows-1257", "windows-1257"),
    ("cp1257", "windows-1257"),
    ("windows-1258", "windows-1258"),
    ("cp1258", "windows-1258"),
    ("x-mac-cyrillic", "x-mac-cyrillic"),
    ("gbk", "GBK"),
    ("cp936", "GBK"),
    ("gb18030", "gb18030"),
    ("big5", "Big5"),
    ("cp950", "Big5"),
    ("euc-jp", "EUC-JP"),
    ("iso-2022-jp", "ISO-2022-JP"),
    ("shift_jis", "Shift_JIS"),
    ("sjis", "Shift_JIS"),
    ("cp932", "Shift_JIS"),
    ("euc-kr", "EUC-KR"),
    ("cp949", "EUC-KR"),
];

impl Encoding {
    /// Finds an encoding by a name Vim or the WHATWG Encoding Standard gives it, ignoring
    /// case (`:e ++enc=latin1`, `:set fileencoding=cp1252`).
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::buffer::Encoding;
    ///
    /// assert_eq!(Encoding::from_name("UTF8"), Some(Encoding::Utf8));
    /// assert_eq!(Encoding::from_name("cp1252"), Some(Encoding::Named("windows-1252")));
    /// assert_eq!(Encoding::from_name("klingon"), None);
    /// ```
    #[must_use]
    pub fn from_name(name: &str) -> Option<Encoding> {
        let name = name.trim().to_ascii_lowercase();
        Some(match name.as_str() {
            "utf-8" | "utf8" => Encoding::Utf8,
            "latin1" | "latin-1" | "iso-8859-1" | "iso8859-1" => Encoding::Latin1,
            "utf-16le" | "utf16le" | "ucs-2le" => Encoding::Utf16Le,
            "utf-16" | "utf16" | "utf-16be" | "utf16be" | "ucs-2" | "ucs-2be" => Encoding::Utf16Be,
            other => {
                let (_, canonical) = NAMED_ENCODINGS.iter().find(|(n, _)| *n == other)?;
                Encoding::Named(canonical)
            }
        })
    }
}

impl fmt::Display for Encoding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Vim's names for 'fileencoding'.
        match self {
            Encoding::Utf8 => f.write_str("utf-8"),
            Encoding::Latin1 => f.write_str("latin1"),
            Encoding::Utf16Le => f.write_str("utf-16le"),
            Encoding::Utf16Be => f.write_str("utf-16"),
            Encoding::Named(name) => f.write_str(&name.to_ascii_lowercase()),
        }
    }
}

/// What identifies the contents of a file as read or written, to notice changes made by
/// others (design §5.6, D37).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Fingerprint {
    /// The size in bytes.
    pub size: u64,
    /// The modification time, in nanoseconds since the Unix epoch, if known.
    pub modified: Option<i128>,
    /// The BLAKE3 hash of the contents, for files under the size limit
    /// (`[files] hash_limit_mib`).
    pub hash: Option<[u8; 32]>,
}

/// The line ending of a file (`fileformat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LineEnding {
    /// LF.
    #[default]
    Unix,
    /// CRLF: removed when reading, restored when writing.
    Dos,
}

impl fmt::Display for LineEnding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LineEnding::Unix => "unix",
            LineEnding::Dos => "dos",
        })
    }
}

/// What was learned about a file when it was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FileMetadata {
    /// The encoding it was decoded with.
    pub encoding: Encoding,
    /// Its line ending.
    pub line_ending: LineEnding,
    /// Whether it ended with a line break (`endofline`).
    pub end_of_line: bool,
    /// Whether the user may not write it (shown as `[readonly]`).
    pub read_only: bool,
    /// Whether it starts with a byte-order mark (Vim's `bomb`).
    pub bom: bool,
    /// Whether it is edited byte for byte (Vim's `binary`, design D33).
    pub binary: bool,
    /// Whether some bytes could not be decoded with the encoding and were replaced.
    pub conversion_error: bool,
    /// The file as it was read or last written.
    pub fingerprint: Option<Fingerprint>,
}

/// How a buffer's text becomes bytes when it is written (design §5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SaveFormat {
    /// The character encoding.
    pub encoding: Encoding,
    /// Whether a byte-order mark comes first (UTF-8 and UTF-16 only).
    pub bom: bool,
    /// The line ending.
    pub line_ending: LineEnding,
    /// Whether a line break follows the last line.
    pub final_newline: bool,
}

/// How far a buffer's file has been read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadState {
    /// The buffer has no file.
    NoFile,
    /// The file has not been read yet. As in Vim, only the file a window shows is read; the
    /// others are read when they are first shown.
    NotLoaded,
    /// The file is being read.
    Loading {
        /// Bytes read so far.
        bytes: u64,
        /// The file size, if known.
        total: Option<u64>,
    },
    /// The file was read.
    Loaded,
    /// The file does not exist yet.
    New,
    /// The file could not be read.
    Failed,
}

/// The last Visual selection of a buffer, for `gv` (`:help gv`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LastVisual {
    /// The selection's kind.
    pub kind: VisualKind,
    /// Where the selection started.
    pub anchor: Position,
    /// Where the cursor was.
    pub cursor: Position,
    /// The block extended to the end of every line (`$`).
    pub to_end: bool,
}

/// In-memory text with its file metadata, editing history, and marks.
#[derive(Debug, Clone)]
pub struct Buffer {
    id: BufferId,
    text: Text,
    revision: Revision,
    location: Option<Location>,
    kind: BufferKind,
    file: FileMetadata,
    load: LoadState,
    options: LocalOptions,
    undo: UndoTree,
    marks: BufferMarks,
    last_visual: Option<LastVisual>,
    /// The file is on the persistence skip list (G26).
    skip_listed: bool,
    /// The undo history holds text of a file on the skip list: the buffer's file was on it
    /// since its text was last read, even if the buffer was given another name since.
    skip_listed_history: bool,
    /// The file service has said whether the buffer's current file is on the skip list.
    classified: bool,
    /// The file as last seen by a check, which can differ from the file as read once the
    /// user has been told about a change (`:help timestamp`).
    seen: Option<Fingerprint>,
    /// W10 was shown for this buffer.
    readonly_warned: bool,
    /// The buffer was given another file's name with `:file`, and that file has not been
    /// read or written since (Vim's `BF_NOTEDITED`, shown as `[Not edited]`).
    not_edited: bool,
    /// Recovery data was found while another buffer was current; the user is asked about it
    /// when a window showing this buffer is entered.
    recovery_unasked: bool,
    /// Transactions applied since the editor last collected them for the edit journal.
    journal: Vec<JournalRecord>,
    /// The sequence number of the last transaction applied.
    journal_seq: u64,
    /// Crash recovery cannot protect the buffer's edits (shown as `[unprotected]`).
    unprotected: bool,
    /// The buffer number (`:help :ls`); 0 until the editor gives it one.
    number: usize,
    /// The buffer is in the buffer list (`:help unlisted-buffer`).
    listed: bool,
    /// Where the cursor was when a window last left the buffer (`:help '"`).
    last_cursor: Option<Position>,
    /// For a help buffer, the index of its page in the help and the page's name.
    help: Option<(usize, String)>,
    /// For a file tree, a list, or a job's output, the name it shows.
    tree_name: Option<String>,
    /// The syntax tree and highlights.
    syntax: BufferSyntax,
}

impl Buffer {
    /// Creates an empty buffer.
    #[must_use]
    pub fn new(id: BufferId, location: Option<Location>) -> Self {
        let (kind, load) = match location {
            Some(_) => (BufferKind::File, LoadState::NotLoaded),
            None => (BufferKind::Scratch, LoadState::NoFile),
        };
        Self {
            id,
            text: Text::new(),
            revision: Revision::default(),
            location,
            kind,
            file: FileMetadata::default(),
            load,
            options: LocalOptions::default(),
            undo: UndoTree::default(),
            marks: BufferMarks::default(),
            last_visual: None,
            skip_listed: false,
            skip_listed_history: false,
            classified: false,
            seen: None,
            not_edited: false,
            recovery_unasked: false,
            readonly_warned: false,
            journal: Vec::new(),
            journal_seq: 0,
            unprotected: false,
            number: 0,
            listed: true,
            last_cursor: None,
            help: None,
            tree_name: None,
            syntax: BufferSyntax::default(),
        }
    }

    /// Makes the buffer show help page `page`, named `name`, with the rendered `text`
    /// (`:help help-buffer-options`): unlisted, with 'modifiable' off and 'readonly' on, and
    /// with Vim's 'iskeyword' for help, so that `CTRL-]` takes a subject such as `:set` whole.
    pub(crate) fn set_help(&mut self, page: usize, name: &str, text: Text) {
        self.kind = BufferKind::Help;
        self.help = Some((page, name.to_string()));
        self.text = text;
        self.revision = self.revision.next();
        self.syntax.reset();
        self.listed = false;
        for (id, value) in [
            (OptionId::Modifiable, OptionValue::Bool(false)),
            (OptionId::ReadOnly, OptionValue::Bool(true)),
            (
                OptionId::IsKeyword,
                OptionValue::StringList(HELP_KEYWORD.iter().map(|s| s.to_string()).collect()),
            ),
        ] {
            let _ = self.options.set(id, value);
        }
    }

    /// Makes the buffer show a file tree, named `name`, with the rows as `text`: unlisted,
    /// with 'modifiable' off and 'readonly' on. Called again, it replaces the text; there is
    /// no undo history to keep.
    pub(crate) fn set_tree(&mut self, name: &str, text: Text) {
        self.set_listing(BufferKind::Tree, name, text);
        let _ = self
            .options
            .set(OptionId::ReadOnly, OptionValue::Bool(true));
    }

    /// Makes the buffer show text that guru makes, of kind `kind` (a file tree, a list, or a
    /// job's output), named `name`: unlisted, without a file, and with 'modifiable' off.
    /// Called again, it replaces the text; there is no undo history to keep.
    pub(crate) fn set_listing(&mut self, kind: BufferKind, name: &str, text: Text) {
        self.kind = kind;
        self.tree_name = Some(name.to_string());
        self.text = text;
        self.revision = self.revision.next();
        self.syntax.reset();
        self.listed = false;
        self.load = LoadState::NoFile;
        let _ = self
            .options
            .set(OptionId::Modifiable, OptionValue::Bool(false));
    }

    /// Adds `text` at the end of a buffer that [`Buffer::set_listing`] made, without undo
    /// history: the output of a job as it comes.
    pub(crate) fn append_listing(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.text.push_str(text);
        self.revision = self.revision.next();
    }

    /// Replaces the text of a buffer that [`Buffer::set_listing`] made from byte `from` to
    /// its end with `text`, without undo history: the end of an agent's transcript, rendered
    /// again. A `from` past the end, or inside a character, replaces the whole text.
    pub(crate) fn replace_listing_end(&mut self, from: usize, text: &str) {
        let from = crate::core::text::ByteIdx::new(from);
        if !self.text.is_char_boundary(from) || self.text.truncate(from).is_err() {
            self.text = Text::new();
        }
        self.text.push_str(text);
        self.revision = self.revision.next();
    }

    /// Makes the buffer the prompt of an agent session, named `name`: unlisted, without a
    /// file, and modifiable.
    pub(crate) fn set_agent_prompt(&mut self, name: &str) {
        self.kind = BufferKind::AgentPrompt;
        self.tree_name = Some(name.to_string());
        self.listed = false;
        self.load = LoadState::NoFile;
    }

    /// Renames a buffer that [`Buffer::set_listing`] made.
    pub(crate) fn set_listing_name(&mut self, name: &str) {
        self.tree_name = Some(name.to_string());
    }

    /// Returns the index of the help page a help buffer shows.
    #[must_use]
    pub fn help_page(&self) -> Option<usize> {
        self.help.as_ref().map(|(page, _)| *page)
    }

    /// Returns the buffer number (`:help :ls`).
    #[must_use]
    pub fn number(&self) -> usize {
        self.number
    }

    /// Sets the buffer number.
    pub(crate) fn set_number(&mut self, number: usize) {
        self.number = number;
    }

    /// Returns `true` if the buffer is in the buffer list (`:help unlisted-buffer`).
    #[must_use]
    pub fn is_listed(&self) -> bool {
        self.listed
    }

    /// Adds the buffer to the buffer list or takes it out.
    pub(crate) fn set_listed(&mut self, listed: bool) {
        self.listed = listed;
    }

    /// Returns where the cursor was when a window last left the buffer.
    #[must_use]
    pub fn last_cursor(&self) -> Option<Position> {
        self.last_cursor
    }

    /// Remembers where the cursor was when a window left the buffer.
    pub(crate) fn set_last_cursor(&mut self, position: Position) {
        self.last_cursor = Some(position);
    }

    /// Applies `transaction` to the text and returns the resulting change set. The caller
    /// passes the change set to the editor's change hook, which records it for undo and moves
    /// marks and cursors.
    ///
    /// # Errors
    ///
    /// Returns [`TextError::MalformedTransaction`] if the edits are unsorted, overlap, fall
    /// outside the buffer, or split a UTF-8 character. The buffer is left unchanged.
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if the transaction is malformed (contract violation);
    /// release builds do not check contracts and return the error instead.
    #[requires(
        transaction.is_well_formed(&self.text),
        "edits are sorted, disjoint, in bounds, and on character boundaries"
    )]
    #[ensures(
        ret.is_ok() -> self.revision > old(self.revision),
        "every applied transaction advances the revision"
    )]
    pub fn apply(&mut self, transaction: &Transaction) -> Result<ChangeSet, TextError> {
        if let Err(fault) = transaction.validate(&self.text) {
            violation::report(
                "Buffer::apply",
                "edits are sorted, disjoint, in bounds, and on character boundaries",
            );
            return Err(TextError::MalformedTransaction { fault });
        }
        let change = self.text.apply(transaction)?;
        self.revision = self.revision.next();
        self.journal_seq += 1;
        self.journal.push(JournalRecord {
            seq: self.journal_seq,
            transaction: transaction.clone(),
        });
        Ok(change)
    }

    /// Takes the transactions applied since the last call, for the edit journal (design
    /// §5.7), with the sequence number of the last one.
    pub(crate) fn take_journal(&mut self) -> (Vec<JournalRecord>, u64) {
        (std::mem::take(&mut self.journal), self.journal_seq)
    }

    /// Returns `true` if transactions wait to be journaled.
    #[must_use]
    pub fn has_journal(&self) -> bool {
        !self.journal.is_empty()
    }

    /// Returns `true` if crash recovery cannot protect the buffer's edits.
    #[must_use]
    pub fn is_unprotected(&self) -> bool {
        self.unprotected
    }

    /// Records whether crash recovery protects the buffer's edits.
    pub(crate) fn set_unprotected(&mut self, unprotected: bool) {
        self.unprotected = unprotected;
    }

    /// Returns `true` if the text differs from the file as last read or written, or would be
    /// written in another format: Vim counts a changed 'fileformat' or 'fileencoding' as a
    /// change (`file_ff_differs()`).
    #[must_use]
    pub fn is_modified(&self) -> bool {
        if self.kind == BufferKind::AgentPrompt {
            return false;
        }
        self.undo.is_modified() || self.format_changed()
    }

    /// Returns `true` if 'fileformat' or 'fileencoding' differs from the file as last read or
    /// written.
    fn format_changed(&self) -> bool {
        if self.load != LoadState::Loaded {
            return false;
        }
        let differs = |id: OptionId, current: String| match self.options.get(id) {
            Some(OptionValue::String(value)) => !value.is_empty() && *value != current,
            _ => false,
        };
        differs(OptionId::FileFormat, self.file.line_ending.to_string())
            || (!self.file.binary
                && differs(OptionId::FileEncoding, self.file.encoding.to_string()))
    }

    /// Returns the undo tree.
    #[must_use]
    pub fn undo_tree(&self) -> &UndoTree {
        &self.undo
    }

    /// Returns the undo tree for changing.
    pub(crate) fn undo_tree_mut(&mut self) -> &mut UndoTree {
        &mut self.undo
    }

    /// Returns the marks.
    #[must_use]
    pub fn marks(&self) -> &BufferMarks {
        &self.marks
    }

    /// Returns the marks for changing.
    pub(crate) fn marks_mut(&mut self) -> &mut BufferMarks {
        &mut self.marks
    }

    /// Returns the last Visual selection, for `gv`.
    #[must_use]
    pub fn last_visual(&self) -> Option<LastVisual> {
        self.last_visual
    }

    /// Records the last Visual selection.
    pub(crate) fn set_last_visual(&mut self, visual: LastVisual) {
        self.last_visual = Some(visual);
    }

    /// Returns `true` if the file is on the persistence skip list, so text from it is never
    /// persisted (G26).
    #[must_use]
    pub fn is_skip_listed(&self) -> bool {
        self.skip_listed
    }

    /// Returns `true` once the file service has said whether the buffer's current file is on
    /// the persistence skip list. Until then the buffer's text is not journaled.
    #[must_use]
    pub fn is_classified(&self) -> bool {
        self.classified
    }

    /// Returns `true` if the file is on the persistence skip list, or may be because it has
    /// not been classified yet. An agent conversation's buffers count as skip-listed: what is
    /// searched or typed in them stays out of persistent storage, as their text does.
    #[must_use]
    pub fn may_be_skip_listed(&self) -> bool {
        self.skip_listed
            || (self.location.is_some() && !self.classified)
            || matches!(
                self.kind,
                BufferKind::AgentTranscript | BufferKind::AgentPrompt
            )
    }

    /// Returns `true` if the undo history may hold text of a file on the persistence skip
    /// list: the buffer's file was on it, or may be, at some time since its text was last
    /// read. A buffer renamed with `:file` keeps the history of the file it was read from, so
    /// that history is never kept in an undo file (G26, review M9 H-4).
    #[must_use]
    pub fn has_skip_listed_history(&self) -> bool {
        self.skip_listed_history || self.may_be_skip_listed()
    }

    /// Records whether the file is on the persistence skip list.
    pub(crate) fn set_skip_listed(&mut self, skip_listed: bool) {
        self.skip_listed = skip_listed;
        self.skip_listed_history |= skip_listed;
        self.classified = true;
    }

    /// Returns the buffer's id.
    #[must_use]
    pub fn id(&self) -> BufferId {
        self.id
    }

    /// Returns the text.
    #[must_use]
    pub fn text(&self) -> &Text {
        &self.text
    }

    /// Returns the current revision.
    #[must_use]
    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// Returns an O(1) snapshot of the text.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            buffer: self.id,
            revision: self.revision,
            text: self.text.clone(),
        }
    }

    /// Returns the file's location, or `None` for a scratch buffer.
    #[must_use]
    pub fn location(&self) -> Option<&Location> {
        self.location.as_ref()
    }

    /// Returns what the buffer is used for.
    #[must_use]
    pub fn kind(&self) -> BufferKind {
        self.kind
    }

    /// Returns what was learned about the file when it was read.
    #[must_use]
    pub fn file(&self) -> &FileMetadata {
        &self.file
    }

    /// Returns how far the file has been read.
    #[must_use]
    pub fn load_state(&self) -> LoadState {
        self.load
    }

    /// Returns the buffer-local option values.
    #[must_use]
    pub fn options(&self) -> &LocalOptions {
        &self.options
    }

    /// Returns the buffer-local option values for changing.
    pub(crate) fn options_mut(&mut self) -> &mut LocalOptions {
        &mut self.options
    }

    /// Returns a name for messages and the status line: the path, the name of a help page,
    /// or `[No Name]`.
    #[must_use]
    pub fn display_name(&self) -> String {
        match (&self.location, &self.help, &self.tree_name) {
            (Some(location), _, _) => location.to_string(),
            (None, Some((_, name)), _) | (None, None, Some(name)) => name.clone(),
            (None, None, None) => "[No Name]".to_string(),
        }
    }

    /// Replaces the text with a file's contents after reading it, starting a new undo history
    /// whose origin is the text as read.
    pub(crate) fn set_loaded(&mut self, text: Text, file: FileMetadata, time: Duration) {
        self.text = text;
        self.file = file;
        self.load = LoadState::Loaded;
        self.revision = self.revision.next();
        self.syntax.reset();
        self.undo = UndoTree::new(time);
        // The history starts again from the file just read.
        self.skip_listed_history = self.skip_listed;
        self.marks = BufferMarks::default();
        self.last_visual = None;
        self.seen = file.fingerprint;
        self.readonly_warned = false;
        self.not_edited = false;
        // The text was replaced wholesale; a journal starts again from a snapshot.
        self.journal.clear();
    }

    /// Records new file metadata, after the file was written.
    pub(crate) fn set_file(&mut self, file: FileMetadata) {
        self.file = file;
        self.seen = file.fingerprint;
        self.not_edited = false;
    }

    /// Gives the buffer another file's name (`:file {name}`): the file it was read from is no
    /// longer its file, so nothing is known about the new one until it is read or written,
    /// and writing it needs `!` if it exists (Vim's `BF_NOTEDITED`).
    pub(crate) fn rename(&mut self, location: Location) {
        if self.location.as_ref() == Some(&location) {
            return;
        }
        self.set_location(location);
        self.file.fingerprint = None;
        self.seen = None;
        self.not_edited = true;
    }

    /// Follows the buffer's file to its new name after it was renamed or moved (by the file
    /// tree): it is the same file, so what is known about it stays.
    pub(crate) fn moved(&mut self, location: Location) {
        self.set_location(location);
    }

    /// Records that recovery data was found for the buffer while another one was current.
    pub(crate) fn set_recovery_unasked(&mut self, unasked: bool) {
        self.recovery_unasked = unasked;
    }

    /// Returns whether recovery data found for the buffer waits to be asked about, and
    /// forgets it.
    pub(crate) fn take_recovery_unasked(&mut self) -> bool {
        std::mem::take(&mut self.recovery_unasked)
    }

    /// Returns `true` if the buffer was given another file's name with `:file` and that file
    /// has not been read or written since.
    #[must_use]
    pub fn is_not_edited(&self) -> bool {
        self.not_edited
    }

    /// Gives the buffer a file, as `:w {file}` does for a buffer without one. The new file is
    /// not classified yet; whether the old one was on the skip list still counts until it is.
    pub(crate) fn set_location(&mut self, location: Location) {
        if self.location.as_ref() != Some(&location) {
            self.classified = false;
        }
        self.location = Some(location);
        self.kind = BufferKind::File;
    }

    /// Returns the file as last seen by a check, or as read or written.
    #[must_use]
    pub fn seen_fingerprint(&self) -> Option<Fingerprint> {
        self.seen.or(self.file.fingerprint)
    }

    /// Records the file as seen by a check.
    pub(crate) fn set_seen(&mut self, fingerprint: Option<Fingerprint>) {
        self.seen = fingerprint;
    }

    /// Records that W10 was shown; returns `true` the first time.
    pub(crate) fn warn_readonly_once(&mut self) -> bool {
        !std::mem::replace(&mut self.readonly_warned, true)
    }

    /// Drops the text and history, so the file is read again when the buffer is next shown
    /// (Vim unloads a buffer that is abandoned).
    pub(crate) fn unload(&mut self) {
        self.text = Text::new();
        self.revision = self.revision.next();
        self.syntax.reset();
        self.undo = UndoTree::default();
        self.skip_listed_history = self.skip_listed;
        self.load = if self.location.is_some() {
            LoadState::NotLoaded
        } else {
            LoadState::NoFile
        };
        self.seen = None;
        self.readonly_warned = false;
        self.journal.clear();
    }

    /// Records the progress or outcome of reading the file.
    pub(crate) fn set_load_state(&mut self, load: LoadState) {
        self.load = load;
    }

    /// Returns the syntax tree and highlights.
    #[must_use]
    pub fn syntax(&self) -> &BufferSyntax {
        &self.syntax
    }

    /// Returns the syntax state, with the text and revision it belongs to.
    pub(crate) fn syntax_parts(&mut self) -> (&mut BufferSyntax, &Text, Revision) {
        (&mut self.syntax, &self.text, self.revision)
    }
}
