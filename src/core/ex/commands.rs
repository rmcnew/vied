//! The ex command registry (design §7.1).
//!
//! Each [`CommandSpec`] gives a command's full name, its shortest abbreviation as Vim's
//! `:help ex-cmd-index` writes it (`:d[elete]`), what it accepts (a range, `!`, a count, a
//! register), and how its arguments end (`:help :bar`). The editor carries out a command by its
//! [`CommandId`].

use std::fmt;

/// What a mapping command does (`:help map-overview`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MapAction {
    /// `:map`: a recursive mapping, or a listing.
    Map,
    /// `:noremap`: a non-recursive mapping.
    Noremap,
    /// `:unmap`.
    Unmap,
    /// `:mapclear`.
    Clear,
}

/// The modes a mapping command applies to, by its first letter (`:help map-modes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MapModes {
    /// `:map`: Normal, Visual, Select, and Operator-pending; with `!`, Insert and
    /// Command-line.
    NormalVisualOperator,
    /// `:nmap`.
    Normal,
    /// `:vmap`: Visual and Select.
    VisualSelect,
    /// `:xmap`.
    Visual,
    /// `:smap`.
    Select,
    /// `:omap`.
    Operator,
    /// `:imap`.
    Insert,
    /// `:cmap`.
    CommandLine,
}

/// Identifies what an ex command does; several names can share one (`:ls` and `:files`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommandId {
    /// `:append`.
    Append,
    /// `:badd`.
    Badd,
    /// `:bdelete`.
    Bdelete,
    /// `:bfirst`.
    Bfirst,
    /// `:blast`.
    Blast,
    /// `:bnext`.
    Bnext,
    /// `:bprevious` and `:bNext`.
    Bprevious,
    /// `:buffer`.
    Buffer,
    /// `:buffers`, `:files`, and `:ls`.
    Buffers,
    /// `:bwipeout`.
    Bwipeout,
    /// `:cd` and `:chdir`.
    Cd,
    /// `:center`.
    Center,
    /// `:changes`.
    Changes,
    /// `:checktime`.
    Checktime,
    /// `:close`.
    Close,
    /// `:colorscheme`.
    Colorscheme,
    /// `:Config`.
    Config,
    /// `:copy` and `:t`.
    Copy,
    /// `:delete`.
    Delete,
    /// `:delmarks`.
    Delmarks,
    /// `:earlier`.
    Earlier,
    /// `:edit`.
    Edit,
    /// `:enew`.
    Enew,
    /// `:file`.
    File,
    /// `:global`.
    Global,
    /// `:help`.
    Help,
    /// `:hide`.
    Hide,
    /// `:history`.
    History,
    /// `:join`.
    Join,
    /// `:jumps`.
    Jumps,
    /// `:later`.
    Later,
    /// `:lcd` and `:lchdir`.
    Lcd,
    /// `:left`.
    Left,
    /// `:=`.
    LineNumber,
    /// `:list`.
    List,
    /// The mapping commands: `:map`, `:noremap`, `:unmap`, and `:mapclear`, and their forms
    /// for each mode (`:nmap` and the others).
    Map(MapAction, MapModes),
    /// `:mark` and `:k`.
    Mark,
    /// `:marks`.
    Marks,
    /// `:messages`.
    Messages,
    /// `:move`.
    Move,
    /// `:new`.
    New,
    /// `:nohlsearch`.
    Nohlsearch,
    /// `:normal`.
    Normal,
    /// `:number` and `:#`.
    Number,
    /// `:only`.
    Only,
    /// `:print`.
    Print,
    /// `:put`.
    Put,
    /// `:pwd`.
    Pwd,
    /// `:quitall` and `:qall`.
    QuitAll,
    /// `:quit`.
    Quit,
    /// `:read`.
    Read,
    /// `:recover`.
    Recover,
    /// `:redo`.
    Redo,
    /// `:registers` and `:display`.
    Registers,
    /// `:resize`.
    Resize,
    /// `:retab`.
    Retab,
    /// `:right`.
    Right,
    /// `:saveas`.
    Saveas,
    /// `:set`.
    Set,
    /// `:setglobal`.
    SetGlobal,
    /// `:setlocal`.
    SetLocal,
    /// `:shell`.
    Shell,
    /// `:<`.
    ShiftLeft,
    /// `:>`.
    ShiftRight,
    /// `:!`.
    Bang,
    /// `:sort`.
    Sort,
    /// `:split`.
    Split,
    /// `:substitute`.
    Substitute,
    /// `:&`.
    SubstituteRepeat,
    /// `:~`.
    SubstituteRepeatLastPattern,
    /// `:suspend` and `:stop`.
    Suspend,
    /// `:tabclose`.
    Tabclose,
    /// `:tabedit` and `:tabnew`.
    Tabedit,
    /// `:tabfirst` and `:tabrewind`.
    Tabfirst,
    /// `:tablast`.
    Tablast,
    /// `:tabmove`.
    Tabmove,
    /// `:tabnext`.
    Tabnext,
    /// `:tabonly`.
    Tabonly,
    /// `:tabprevious` and `:tabNext`.
    Tabprevious,
    /// `:tabs`.
    Tabs,
    /// `:tcd` and `:tchdir`.
    Tcd,
    /// `:Tree`.
    Tree,
    /// `:Pick`.
    Pick,
    /// `:undo`.
    Undo,
    /// `:undolist`.
    Undolist,
    /// `:update`.
    Update,
    /// `:version`.
    Version,
    /// `:vertical`.
    Vertical,
    /// `:vglobal`.
    Vglobal,
    /// `:vnew`.
    Vnew,
    /// `:vsplit`.
    Vsplit,
    /// `:wall`.
    Wall,
    /// `:wincmd`.
    Wincmd,
    /// `:wqall`.
    Wqall,
    /// `:write`.
    Write,
    /// `:wq`.
    WriteQuit,
    /// `:xall`.
    Xall,
    /// `:xit` and `:exit`.
    Xit,
    /// `:yank`.
    Yank,
    /// `:NoMatchParen` and `:DoMatchParen`.
    MatchParen(bool),
    /// `:DebugPanic`, a test-only hook that panics on purpose.
    #[cfg(feature = "test-util")]
    DebugPanic,
}

impl CommandId {
    /// Returns `true` for a test-only hook, such as `:DebugPanic`, which exists only with the
    /// `test-util` feature and is neither documented nor completed.
    #[must_use]
    pub(crate) fn is_test_hook(self) -> bool {
        #[cfg(feature = "test-util")]
        {
            self == CommandId::DebugPanic
        }
        #[cfg(not(feature = "test-util"))]
        {
            false
        }
    }
}

/// Command properties, as in Vim's `ex_cmds.h`.
pub(crate) mod flags {
    /// The command takes a range.
    pub const RANGE: u32 = 0x1;
    /// The command takes `!`.
    pub const BANG: u32 = 0x2;
    /// The command takes arguments.
    pub const EXTRA: u32 = 0x4;
    /// The command takes one file name.
    pub const FILE1: u32 = 0x8 | EXTRA;
    /// `|` and `"` end the arguments; otherwise they belong to them.
    pub const TRLBAR: u32 = 0x10;
    /// A register name may follow (`:d a`).
    pub const REGSTR: u32 = 0x20;
    /// A count may follow (`:d 3`).
    pub const COUNT: u32 = 0x40;
    /// `"` does not start a comment.
    pub const NOTRLCOM: u32 = 0x80;
    /// Line 0 is allowed (`:0put`).
    pub const ZEROR: u32 = 0x100;
    /// Without a range, the whole buffer (`:w`, `:g`).
    pub const DFLALL: u32 = 0x200;
    /// `++opt` arguments are allowed (`:e ++enc=latin1`).
    pub const ARGOPT: u32 = 0x400;
    /// A `+cmd` argument is allowed (`:e +10 file`).
    pub const CMDARG: u32 = 0x800;
    /// An argument is required.
    pub const NEEDARG: u32 = 0x1000;
    /// The command changes the buffer.
    pub const MODIFY: u32 = 0x2000;
    /// The range counts something other than lines (windows, buffers, tab pages), so it is
    /// not checked against the buffer.
    pub const OTHER_ADDR: u32 = 0x4000;
    /// The command may be followed by a non-letter without a space (`:s/a/b/`).
    pub const NONWHITE_OK: u32 = 0x8000;
}

use flags::{
    ARGOPT, BANG, CMDARG, COUNT, DFLALL, EXTRA, FILE1, MODIFY, NEEDARG, NONWHITE_OK, NOTRLCOM,
    OTHER_ADDR, RANGE, REGSTR, TRLBAR, ZEROR,
};

/// The definition of one ex command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSpec {
    name: &'static str,
    min_abbrev: usize,
    id: CommandId,
    flags: u32,
}

impl CommandSpec {
    const fn new(name: &'static str, min_abbrev: usize, id: CommandId, flags: u32) -> Self {
        Self {
            name,
            min_abbrev,
            id,
            flags,
        }
    }

    /// Returns the full name.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Returns the shortest abbreviation, such as `q` for `quit`.
    #[must_use]
    pub fn abbreviation(&self) -> &'static str {
        self.name.get(..self.min_abbrev).unwrap_or(self.name)
    }

    /// Returns what the command does.
    #[must_use]
    pub fn id(&self) -> CommandId {
        self.id
    }

    /// Returns `true` if the command takes a range (`:help [range]`).
    #[must_use]
    pub fn accepts_range(&self) -> bool {
        self.has(RANGE)
    }

    /// Returns `true` if the command takes `!`.
    #[must_use]
    pub fn accepts_bang(&self) -> bool {
        self.has(BANG)
    }

    /// Returns `true` if the command's argument is a file name, which `<Tab>` completes.
    #[must_use]
    pub fn takes_file_name(&self) -> bool {
        self.has(FILE1)
    }

    /// Returns `true` if `|` ends the command's arguments, so that another command can follow
    /// (`:help :bar`).
    #[must_use]
    pub fn bar_separates(&self) -> bool {
        self.has(TRLBAR)
    }

    /// Returns `true` if the command acts on the whole buffer when no range is given.
    #[must_use]
    pub fn defaults_to_whole_buffer(&self) -> bool {
        self.has(DFLALL)
    }

    /// Returns `true` if the command changes the buffer.
    #[must_use]
    pub fn modifies(&self) -> bool {
        self.has(MODIFY)
    }

    pub(crate) fn has(&self, flag: u32) -> bool {
        self.flags & flag == flag
    }

    /// Returns `true` if `typed` names this command: a prefix of the name at least as long as
    /// the shortest abbreviation.
    #[must_use]
    pub fn matches(&self, typed: &str) -> bool {
        typed.len() >= self.min_abbrev && self.name.starts_with(typed)
    }
}

impl fmt::Display for CommandSpec {
    /// Formats the command as Vim's help does: `:d[elete]`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rest = self.name.get(self.min_abbrev..).unwrap_or("");
        if rest.is_empty() {
            write!(f, ":{}", self.name)
        } else {
            write!(f, ":{}[{rest}]", self.abbreviation())
        }
    }
}

use CommandId as C;
use MapAction as A;
use MapModes as M;

/// Flags of the mapping commands (`:map` and friends).
const MAP: u32 = EXTRA | TRLBAR | NOTRLCOM;
/// Flags of the commands that write the buffer.
const WRITE: u32 = RANGE | BANG | FILE1 | ARGOPT | DFLALL | TRLBAR;
/// Flags of the commands that print lines.
const PRINT: u32 = RANGE | COUNT | TRLBAR;
/// Flags of the commands that open a window.
const SPLIT: u32 = BANG | FILE1 | RANGE | CMDARG | ARGOPT | TRLBAR | OTHER_ADDR;
/// Flags of the tab page commands.
const TAB: u32 = RANGE | ZEROR | EXTRA | TRLBAR | OTHER_ADDR;
/// Flags of the commands that change the working directory.
const CD: u32 = BANG | FILE1 | TRLBAR;

/// The commands vied knows. Abbreviations follow `:help ex-cmd-index`; a typed name matches
/// at most one entry.
const COMMANDS: &[CommandSpec] = &[
    CommandSpec::new(
        "append",
        1,
        C::Append,
        BANG | RANGE | ZEROR | TRLBAR | MODIFY,
    ),
    CommandSpec::new("badd", 3, C::Badd, NEEDARG | FILE1 | CMDARG | TRLBAR),
    CommandSpec::new(
        "bNext",
        2,
        C::Bprevious,
        BANG | RANGE | COUNT | CMDARG | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new(
        "bdelete",
        2,
        C::Bdelete,
        BANG | RANGE | COUNT | EXTRA | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new("bfirst", 2, C::Bfirst, BANG | TRLBAR),
    CommandSpec::new("blast", 2, C::Blast, BANG | TRLBAR),
    CommandSpec::new(
        "bnext",
        2,
        C::Bnext,
        BANG | RANGE | COUNT | CMDARG | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new(
        "bprevious",
        2,
        C::Bprevious,
        BANG | RANGE | COUNT | CMDARG | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new(
        "buffer",
        1,
        C::Buffer,
        BANG | RANGE | COUNT | EXTRA | CMDARG | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new("buffers", 7, C::Buffers, BANG | EXTRA | TRLBAR),
    CommandSpec::new(
        "bwipeout",
        2,
        C::Bwipeout,
        BANG | RANGE | COUNT | EXTRA | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new("cd", 2, C::Cd, CD),
    CommandSpec::new("center", 2, C::Center, TRLBAR | RANGE | EXTRA | MODIFY),
    CommandSpec::new("changes", 7, C::Changes, TRLBAR),
    CommandSpec::new("chdir", 3, C::Cd, CD),
    CommandSpec::new(
        "checktime",
        6,
        C::Checktime,
        RANGE | COUNT | EXTRA | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new(
        "close",
        3,
        C::Close,
        BANG | RANGE | COUNT | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new("colorscheme", 4, C::Colorscheme, EXTRA | TRLBAR),
    CommandSpec::new("copy", 2, C::Copy, RANGE | EXTRA | TRLBAR | MODIFY),
    CommandSpec::new(
        "delete",
        1,
        C::Delete,
        RANGE | REGSTR | COUNT | TRLBAR | MODIFY,
    ),
    CommandSpec::new("delmarks", 4, C::Delmarks, BANG | EXTRA | TRLBAR),
    CommandSpec::new("display", 2, C::Registers, EXTRA | NOTRLCOM | TRLBAR),
    CommandSpec::new("earlier", 2, C::Earlier, TRLBAR | EXTRA),
    CommandSpec::new("edit", 1, C::Edit, BANG | FILE1 | CMDARG | ARGOPT | TRLBAR),
    CommandSpec::new("enew", 3, C::Enew, BANG | TRLBAR),
    CommandSpec::new("exit", 3, C::Xit, WRITE),
    CommandSpec::new(
        "file",
        1,
        C::File,
        RANGE | ZEROR | BANG | FILE1 | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new("files", 5, C::Buffers, BANG | EXTRA | TRLBAR),
    CommandSpec::new(
        "global",
        1,
        C::Global,
        RANGE | BANG | EXTRA | DFLALL | NONWHITE_OK,
    ),
    CommandSpec::new("help", 1, C::Help, BANG | EXTRA | NOTRLCOM),
    CommandSpec::new(
        "hide",
        3,
        C::Hide,
        BANG | RANGE | COUNT | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new("history", 3, C::History, EXTRA | TRLBAR),
    CommandSpec::new("join", 1, C::Join, BANG | RANGE | COUNT | TRLBAR | MODIFY),
    CommandSpec::new("jumps", 2, C::Jumps, TRLBAR),
    CommandSpec::new("k", 1, C::Mark, RANGE | EXTRA | TRLBAR | NONWHITE_OK),
    CommandSpec::new("later", 3, C::Later, TRLBAR | EXTRA),
    CommandSpec::new("lcd", 2, C::Lcd, CD),
    CommandSpec::new("lchdir", 3, C::Lcd, CD),
    CommandSpec::new("left", 2, C::Left, TRLBAR | RANGE | EXTRA | MODIFY),
    CommandSpec::new("list", 1, C::List, PRINT),
    CommandSpec::new("ls", 2, C::Buffers, BANG | EXTRA | TRLBAR),
    CommandSpec::new(
        "map",
        3,
        C::Map(A::Map, M::NormalVisualOperator),
        BANG | MAP,
    ),
    CommandSpec::new(
        "mapclear",
        4,
        C::Map(A::Clear, M::NormalVisualOperator),
        EXTRA | BANG | TRLBAR,
    ),
    CommandSpec::new("mark", 2, C::Mark, RANGE | EXTRA | TRLBAR),
    CommandSpec::new("marks", 5, C::Marks, EXTRA | TRLBAR),
    CommandSpec::new(
        "messages",
        3,
        C::Messages,
        RANGE | EXTRA | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new("move", 1, C::Move, RANGE | EXTRA | TRLBAR | MODIFY),
    CommandSpec::new("new", 3, C::New, SPLIT),
    CommandSpec::new("nmap", 2, C::Map(A::Map, M::Normal), MAP),
    CommandSpec::new("nmapclear", 5, C::Map(A::Clear, M::Normal), EXTRA | TRLBAR),
    CommandSpec::new("nnoremap", 2, C::Map(A::Noremap, M::Normal), MAP),
    CommandSpec::new(
        "noremap",
        2,
        C::Map(A::Noremap, M::NormalVisualOperator),
        BANG | MAP,
    ),
    CommandSpec::new("nohlsearch", 3, C::Nohlsearch, TRLBAR),
    CommandSpec::new(
        "normal",
        4,
        C::Normal,
        RANGE | BANG | EXTRA | NEEDARG | NOTRLCOM,
    ),
    CommandSpec::new("number", 2, C::Number, PRINT),
    CommandSpec::new("nunmap", 3, C::Map(A::Unmap, M::Normal), MAP),
    CommandSpec::new("omap", 2, C::Map(A::Map, M::Operator), MAP),
    CommandSpec::new(
        "omapclear",
        5,
        C::Map(A::Clear, M::Operator),
        EXTRA | TRLBAR,
    ),
    CommandSpec::new(
        "only",
        2,
        C::Only,
        BANG | RANGE | COUNT | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new("onoremap", 3, C::Map(A::Noremap, M::Operator), MAP),
    CommandSpec::new("ounmap", 2, C::Map(A::Unmap, M::Operator), MAP),
    CommandSpec::new("print", 1, C::Print, PRINT),
    CommandSpec::new(
        "put",
        2,
        C::Put,
        RANGE | BANG | REGSTR | TRLBAR | ZEROR | MODIFY,
    ),
    CommandSpec::new("pwd", 2, C::Pwd, TRLBAR),
    CommandSpec::new("qall", 2, C::QuitAll, BANG | TRLBAR),
    CommandSpec::new(
        "quit",
        1,
        C::Quit,
        BANG | RANGE | COUNT | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new("quitall", 5, C::QuitAll, BANG | TRLBAR),
    CommandSpec::new(
        "read",
        1,
        C::Read,
        BANG | RANGE | FILE1 | ARGOPT | TRLBAR | ZEROR | MODIFY,
    ),
    CommandSpec::new("recover", 3, C::Recover, BANG | FILE1 | TRLBAR),
    CommandSpec::new("redo", 3, C::Redo, TRLBAR),
    CommandSpec::new("registers", 3, C::Registers, EXTRA | NOTRLCOM | TRLBAR),
    CommandSpec::new("resize", 3, C::Resize, RANGE | TRLBAR | EXTRA | OTHER_ADDR),
    CommandSpec::new(
        "retab",
        3,
        C::Retab,
        TRLBAR | RANGE | DFLALL | BANG | EXTRA | MODIFY,
    ),
    CommandSpec::new("right", 2, C::Right, TRLBAR | RANGE | EXTRA | MODIFY),
    CommandSpec::new("saveas", 3, C::Saveas, BANG | FILE1 | ARGOPT | TRLBAR),
    CommandSpec::new("set", 2, C::Set, BANG | TRLBAR | EXTRA),
    CommandSpec::new("setglobal", 4, C::SetGlobal, BANG | TRLBAR | EXTRA),
    CommandSpec::new("setlocal", 4, C::SetLocal, BANG | TRLBAR | EXTRA),
    CommandSpec::new("shell", 2, C::Shell, TRLBAR),
    CommandSpec::new(
        "sort",
        3,
        C::Sort,
        RANGE | DFLALL | BANG | EXTRA | NOTRLCOM | MODIFY,
    ),
    CommandSpec::new("split", 2, C::Split, SPLIT),
    CommandSpec::new("stop", 2, C::Suspend, TRLBAR | BANG),
    CommandSpec::new("substitute", 1, C::Substitute, RANGE | EXTRA | NONWHITE_OK),
    CommandSpec::new("suspend", 3, C::Suspend, TRLBAR | BANG),
    CommandSpec::new("t", 1, C::Copy, RANGE | EXTRA | TRLBAR | MODIFY),
    CommandSpec::new("tabNext", 4, C::Tabprevious, TAB),
    CommandSpec::new("tabclose", 4, C::Tabclose, BANG | TAB),
    CommandSpec::new(
        "tabedit",
        4,
        C::Tabedit,
        BANG | FILE1 | RANGE | ZEROR | CMDARG | ARGOPT | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new("tabfirst", 6, C::Tabfirst, TRLBAR),
    CommandSpec::new("tablast", 4, C::Tablast, TRLBAR),
    CommandSpec::new("tabmove", 4, C::Tabmove, TAB),
    CommandSpec::new(
        "tabnew",
        6,
        C::Tabedit,
        BANG | FILE1 | RANGE | ZEROR | CMDARG | ARGOPT | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new("tabnext", 4, C::Tabnext, TAB),
    CommandSpec::new("tabonly", 4, C::Tabonly, BANG | TAB),
    CommandSpec::new("tabprevious", 4, C::Tabprevious, TAB),
    CommandSpec::new("tabrewind", 4, C::Tabfirst, TRLBAR),
    CommandSpec::new("tabs", 4, C::Tabs, TRLBAR),
    CommandSpec::new("tcd", 2, C::Tcd, CD),
    CommandSpec::new("tchdir", 3, C::Tcd, CD),
    CommandSpec::new(
        "undo",
        1,
        C::Undo,
        RANGE | COUNT | ZEROR | TRLBAR | OTHER_ADDR,
    ),
    CommandSpec::new("undolist", 5, C::Undolist, TRLBAR),
    CommandSpec::new(
        "unmap",
        3,
        C::Map(A::Unmap, M::NormalVisualOperator),
        BANG | MAP,
    ),
    CommandSpec::new("update", 2, C::Update, WRITE),
    CommandSpec::new("version", 2, C::Version, EXTRA | TRLBAR),
    CommandSpec::new("vertical", 4, C::Vertical, NEEDARG | EXTRA | NOTRLCOM),
    CommandSpec::new(
        "vglobal",
        1,
        C::Vglobal,
        RANGE | EXTRA | DFLALL | NONWHITE_OK,
    ),
    CommandSpec::new("vmap", 2, C::Map(A::Map, M::VisualSelect), MAP),
    CommandSpec::new(
        "vmapclear",
        5,
        C::Map(A::Clear, M::VisualSelect),
        EXTRA | TRLBAR,
    ),
    CommandSpec::new("vnew", 3, C::Vnew, SPLIT),
    CommandSpec::new("vnoremap", 2, C::Map(A::Noremap, M::VisualSelect), MAP),
    CommandSpec::new("vsplit", 2, C::Vsplit, SPLIT),
    CommandSpec::new("vunmap", 2, C::Map(A::Unmap, M::VisualSelect), MAP),
    CommandSpec::new("wall", 2, C::Wall, BANG | TRLBAR),
    // `|` is a window command here (`:wincmd |`), so the command line goes on only after it.
    CommandSpec::new("wincmd", 4, C::Wincmd, NEEDARG | EXTRA | RANGE | OTHER_ADDR),
    CommandSpec::new("wq", 2, C::WriteQuit, WRITE),
    CommandSpec::new("wqall", 3, C::Wqall, BANG | FILE1 | ARGOPT | TRLBAR),
    CommandSpec::new("write", 1, C::Write, WRITE),
    CommandSpec::new("xall", 2, C::Xall, BANG | TRLBAR),
    CommandSpec::new("xit", 1, C::Xit, WRITE),
    CommandSpec::new("xmap", 2, C::Map(A::Map, M::Visual), MAP),
    CommandSpec::new("xmapclear", 5, C::Map(A::Clear, M::Visual), EXTRA | TRLBAR),
    CommandSpec::new("xnoremap", 2, C::Map(A::Noremap, M::Visual), MAP),
    CommandSpec::new("xunmap", 2, C::Map(A::Unmap, M::Visual), MAP),
    CommandSpec::new("yank", 1, C::Yank, RANGE | REGSTR | COUNT | TRLBAR),
    CommandSpec::new("cmap", 2, C::Map(A::Map, M::CommandLine), MAP),
    CommandSpec::new(
        "cmapclear",
        5,
        C::Map(A::Clear, M::CommandLine),
        EXTRA | TRLBAR,
    ),
    CommandSpec::new("cnoremap", 3, C::Map(A::Noremap, M::CommandLine), MAP),
    CommandSpec::new("cunmap", 2, C::Map(A::Unmap, M::CommandLine), MAP),
    CommandSpec::new("imap", 2, C::Map(A::Map, M::Insert), MAP),
    CommandSpec::new("imapclear", 5, C::Map(A::Clear, M::Insert), EXTRA | TRLBAR),
    CommandSpec::new("inoremap", 3, C::Map(A::Noremap, M::Insert), MAP),
    CommandSpec::new("iunmap", 2, C::Map(A::Unmap, M::Insert), MAP),
    CommandSpec::new("smap", 4, C::Map(A::Map, M::Select), MAP),
    CommandSpec::new("smapclear", 5, C::Map(A::Clear, M::Select), EXTRA | TRLBAR),
    CommandSpec::new("snoremap", 4, C::Map(A::Noremap, M::Select), MAP),
    CommandSpec::new("sunmap", 4, C::Map(A::Unmap, M::Select), MAP),
    // Commands whose name is not a letter (`:help :!`, `:help :&`, `:help :<`).
    CommandSpec::new("!", 1, C::Bang, RANGE | BANG | EXTRA | NONWHITE_OK),
    CommandSpec::new("#", 1, C::Number, PRINT),
    CommandSpec::new(
        "&",
        1,
        C::SubstituteRepeat,
        RANGE | EXTRA | MODIFY | NONWHITE_OK,
    ),
    CommandSpec::new("<", 1, C::ShiftLeft, RANGE | COUNT | TRLBAR | MODIFY),
    CommandSpec::new("=", 1, C::LineNumber, RANGE | TRLBAR | DFLALL),
    CommandSpec::new(">", 1, C::ShiftRight, RANGE | COUNT | TRLBAR | MODIFY),
    CommandSpec::new(
        "~",
        1,
        C::SubstituteRepeatLastPattern,
        RANGE | EXTRA | MODIFY | NONWHITE_OK,
    ),
    // vied's own commands are capitalized and take subcommands (design D28).
    CommandSpec::new("Config", 6, C::Config, EXTRA | TRLBAR),
    CommandSpec::new("Tree", 4, C::Tree, EXTRA | TRLBAR),
    CommandSpec::new("Pick", 4, C::Pick, EXTRA | TRLBAR),
    // The commands of Vim's matchparen plugin (`:help matchparen`).
    CommandSpec::new("DoMatchParen", 3, C::MatchParen(true), TRLBAR),
    CommandSpec::new("NoMatchParen", 3, C::MatchParen(false), TRLBAR),
    #[cfg(feature = "test-util")]
    CommandSpec::new("DebugPanic", 10, C::DebugPanic, TRLBAR),
];

/// Returns every registered command.
#[must_use]
pub fn commands() -> &'static [CommandSpec] {
    COMMANDS
}

/// Finds the command a typed name stands for.
///
/// # Examples
///
/// ```
/// use vied::core::ex::{CommandId, find_command};
///
/// assert_eq!(find_command("d").map(|c| c.id()), Some(CommandId::Delete));
/// assert_eq!(find_command("delm").map(|c| c.id()), Some(CommandId::Delmarks));
/// assert!(find_command("de").is_some());
/// assert!(find_command("frobnicate").is_none());
/// ```
#[must_use]
pub fn find_command(typed: &str) -> Option<&'static CommandSpec> {
    if typed.is_empty() {
        return None;
    }
    COMMANDS.iter().find(|spec| spec.matches(typed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_abbreviation_is_a_prefix_of_its_name() {
        for spec in commands() {
            assert!(spec.name().starts_with(spec.abbreviation()), "{spec}");
            assert!(!spec.abbreviation().is_empty(), "{spec}");
        }
    }

    #[test]
    fn no_typed_name_matches_two_commands() {
        for spec in commands() {
            for len in spec.min_abbrev..=spec.name.len() {
                let typed = spec.name.get(..len).unwrap_or("");
                let matching: Vec<String> = commands()
                    .iter()
                    .filter(|other| other.matches(typed))
                    .map(ToString::to_string)
                    .collect();
                assert_eq!(matching.len(), 1, "{typed} matches {matching:?}");
            }
        }
    }

    #[test]
    fn names_resolve_as_in_vim() {
        let cases = [
            ("s", C::Substitute),
            ("su", C::Substitute),
            ("sp", C::Split),
            ("se", C::Set),
            ("setl", C::SetLocal),
            ("sor", C::Sort),
            ("j", C::Join),
            ("ju", C::Jumps),
            ("ma", C::Mark),
            ("marks", C::Marks),
            ("m", C::Move),
            ("map", C::Map(A::Map, M::NormalVisualOperator)),
            ("p", C::Print),
            ("pu", C::Put),
            ("t", C::Copy),
            ("co", C::Copy),
            ("tabn", C::Tabnext),
            ("tabnew", C::Tabedit),
            ("tabN", C::Tabprevious),
            ("bN", C::Bprevious),
            ("b", C::Buffer),
            ("v", C::Vglobal),
            ("vs", C::Vsplit),
            ("vne", C::Vnew),
            ("ve", C::Version),
            ("vert", C::Vertical),
            ("noh", C::Nohlsearch),
            ("norm", C::Normal),
            ("no", C::Map(A::Noremap, M::NormalVisualOperator)),
            ("nu", C::Number),
            ("u", C::Undo),
            ("undol", C::Undolist),
            ("red", C::Redo),
            ("reg", C::Registers),
            ("di", C::Registers),
            ("res", C::Resize),
            ("ret", C::Retab),
            ("ri", C::Right),
            ("le", C::Left),
            ("l", C::List),
            ("ls", C::Buffers),
            ("lc", C::Lcd),
            ("lat", C::Later),
            ("ea", C::Earlier),
            ("e", C::Edit),
            ("ene", C::Enew),
            ("f", C::File),
            ("files", C::Buffers),
            ("x", C::Xit),
            ("xa", C::Xall),
            ("exi", C::Xit),
            ("wa", C::Wall),
            ("wqa", C::Wqall),
            ("up", C::Update),
            ("on", C::Only),
            ("clo", C::Close),
            ("cd", C::Cd),
            ("ce", C::Center),
            ("checkt", C::Checktime),
            ("changes", C::Changes),
            ("sh", C::Shell),
            ("st", C::Suspend),
            ("sus", C::Suspend),
            ("su", C::Substitute),
            ("mes", C::Messages),
            ("h", C::Help),
            ("k", C::Mark),
        ];
        for (typed, id) in cases {
            assert_eq!(
                find_command(typed).map(CommandSpec::id),
                Some(id),
                "{typed}"
            );
        }
        let others = [
            ("de", Some("delete")),
            ("mar", Some("mark")),
            ("re", Some("read")),
            ("un", Some("undo")),
            ("wqal", Some("wqall")),
            ("chan", None),
            ("tab", None),
            ("ta", None),
            ("n", None),
            ("c", None),
        ];
        for (typed, name) in others {
            assert_eq!(find_command(typed).map(CommandSpec::name), name, "{typed}");
        }
    }

    #[test]
    fn commands_print_as_in_vims_index() {
        let delete = find_command("d").map(ToString::to_string);
        assert_eq!(delete.as_deref(), Some(":d[elete]"));
        let tabnew = find_command("tabnew").map(ToString::to_string);
        assert_eq!(tabnew.as_deref(), Some(":tabnew"));
    }
}
