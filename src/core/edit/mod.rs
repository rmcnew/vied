//! The editing engine's grammar: modes, motions, operators, text objects, and the command
//! parser (design §6.1, §6.3).
//!
//! The parser turns keys into a typed [`NormalCommand`]; the editor executes it. Motion and
//! text-object algorithms are pure functions over [`Text`](crate::core::text::Text) in
//! [`motion`] and [`textobj`].

pub mod motion;
mod parser;
pub mod textobj;
pub mod word;

use std::fmt;
use std::num::NonZeroUsize;

pub use parser::{NormalParser, ParseContext, ParseStep};

use crate::core::registers::RegisterName;

/// A command count: at least 1 when given.
pub type Count = NonZeroUsize;

/// The kind of a Visual selection (`:help visual-mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VisualKind {
    /// Characterwise (`v`).
    #[default]
    Char,
    /// Linewise (`V`).
    Line,
    /// Blockwise (`<C-v>`).
    Block,
}

/// The editor's current mode (design §6.1). Operator-pending is a state of the parser, not a
/// mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Mode {
    /// Normal mode.
    #[default]
    Normal,
    /// Insert mode.
    Insert,
    /// Replace mode (`R`).
    Replace,
    /// Visual mode.
    Visual(VisualKind),
    /// Command-line mode (`:`, `/`, `?`).
    CommandLine,
    /// Insert mode suspended for one Normal-mode command (`<C-o>`).
    InsertNormal,
}

impl Mode {
    /// Returns the text `showmode` shows for the mode, or `None` for Normal mode.
    #[must_use]
    pub fn show(self) -> Option<&'static str> {
        match self {
            Mode::Normal | Mode::CommandLine => None,
            Mode::Insert => Some("-- INSERT --"),
            Mode::Replace => Some("-- REPLACE --"),
            Mode::InsertNormal => Some("-- (insert) --"),
            Mode::Visual(VisualKind::Char) => Some("-- VISUAL --"),
            Mode::Visual(VisualKind::Line) => Some("-- VISUAL LINE --"),
            Mode::Visual(VisualKind::Block) => Some("-- VISUAL BLOCK --"),
        }
    }

    /// Returns `true` in Insert and Replace mode, where the cursor may sit after the last
    /// character of a line.
    #[must_use]
    pub fn is_insert(self) -> bool {
        matches!(self, Mode::Insert | Mode::Replace)
    }
}

/// The type of a motion, which decides what an operator acts on (`:help motion.txt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MotionKind {
    /// Characterwise; the character at the end is not included.
    Exclusive,
    /// Characterwise; the character at the end is included.
    Inclusive,
    /// Whole lines.
    Linewise,
    /// A block of display columns.
    Blockwise,
}

/// Which way `f`, `F`, `t`, and `T` search, and whether they stop before the character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FindKind {
    /// `f`: forward, onto the character.
    Forward,
    /// `F`: backward, onto the character.
    Backward,
    /// `t`: forward, just before the character.
    TillForward,
    /// `T`: backward, just after the character.
    TillBackward,
}

impl FindKind {
    /// Returns `true` for `f` and `t`.
    #[must_use]
    pub fn is_forward(self) -> bool {
        matches!(self, FindKind::Forward | FindKind::TillForward)
    }

    /// Returns `true` for `t` and `T`.
    #[must_use]
    pub fn is_till(self) -> bool {
        matches!(self, FindKind::TillForward | FindKind::TillBackward)
    }

    /// Returns the search in the other direction (for `,`).
    #[must_use]
    pub fn reversed(self) -> Self {
        match self {
            FindKind::Forward => FindKind::Backward,
            FindKind::Backward => FindKind::Forward,
            FindKind::TillForward => FindKind::TillBackward,
            FindKind::TillBackward => FindKind::TillForward,
        }
    }
}

/// A cursor motion (`:help motion.txt`, design §6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Motion {
    /// `h`, `<Left>`, `<C-h>`.
    Left,
    /// `l`, `<Right>`.
    Right,
    /// `<BS>`: like `h`, but wraps to the previous line (`whichwrap` `b`).
    BackspaceLeft,
    /// `<Space>`: like `l`, but wraps to the next line (`whichwrap` `s`).
    SpaceRight,
    /// `0`, `<Home>`.
    LineStart,
    /// `^`.
    FirstNonBlank,
    /// `$`, `<End>`.
    LineEnd,
    /// `g_`.
    LastNonBlank,
    /// `|`.
    Column,
    /// `f`, `F`, `t`, `T`.
    Find {
        /// Direction and stopping rule.
        kind: FindKind,
        /// The character to find.
        ch: char,
    },
    /// `;`.
    RepeatFind,
    /// `,`.
    RepeatFindReverse,
    /// `j`, `<Down>`, `<C-j>`, `<C-n>`.
    Down,
    /// `k`, `<Up>`, `<C-p>`.
    Up,
    /// `gj`.
    ScreenDown,
    /// `gk`.
    ScreenUp,
    /// `+`, `<CR>`.
    NextLine,
    /// `-`.
    PrevLine,
    /// `_`.
    CurrentLine,
    /// `G`.
    GotoLine,
    /// `gg`.
    FirstLine,
    /// `{count}%`.
    Percent,
    /// `w` (`W` when `big`).
    WordForward {
        /// `W`: words are separated by blanks only.
        big: bool,
    },
    /// `b` (`B`).
    WordBackward {
        /// `B`.
        big: bool,
    },
    /// `e` (`E`).
    WordEnd {
        /// `E`.
        big: bool,
    },
    /// `ge` (`gE`).
    WordEndBackward {
        /// `gE`.
        big: bool,
    },
    /// `)`.
    SentenceForward,
    /// `(`.
    SentenceBackward,
    /// `}`.
    ParagraphForward,
    /// `{`.
    ParagraphBackward,
    /// `]]`.
    SectionForward,
    /// `[[`.
    SectionBackward,
    /// `][`.
    SectionEndForward,
    /// `[]`.
    SectionEndBackward,
    /// `H`.
    ScreenTop,
    /// `M`.
    ScreenMiddle,
    /// `L`.
    ScreenBottom,
    /// `%`.
    MatchPair,
    /// `[(`, `[{`, `])`, `]}`.
    Unmatched {
        /// The bracket searched for: `(`, `{`, `)`, or `}`.
        bracket: char,
    },
    /// `` `{mark} `` and `'{mark}`.
    Mark {
        /// The mark's name.
        name: char,
        /// `'`: the first non-blank of the mark's line, linewise.
        linewise: bool,
    },
    /// `/` and `?`: a search typed at the prompt (`:help /`).
    Search {
        /// `/`.
        forward: bool,
    },
    /// `n` and `N`: the last search again (`:help n`).
    SearchNext {
        /// `N`: in the other direction.
        reverse: bool,
    },
    /// `*`, `#`, `g*`, and `g#`: the word under the cursor (`:help star`).
    SearchWord {
        /// `*` and `g*`.
        forward: bool,
        /// `*` and `#`: whole words only.
        whole: bool,
    },
    /// `gd` and `gD`: the declaration of the word under the cursor (`:help gd`).
    Declaration {
        /// `gD`: in the whole file rather than the current function.
        global: bool,
    },
    /// `]c` and `[c`: the start of the next or previous change in diff mode (`:help ]c`).
    DiffChange {
        /// `]c`.
        forward: bool,
    },
    /// `]h` and `[h`: the start of the next or previous Git hunk (design §12.2).
    GitHunk {
        /// `]h`.
        forward: bool,
    },
}

impl Motion {
    /// Returns `true` for motions that are jumps and set the previous-context mark
    /// (`:help jump-motions`).
    #[must_use]
    pub fn is_jump(self) -> bool {
        matches!(
            self,
            Motion::GotoLine
                | Motion::FirstLine
                | Motion::Percent
                | Motion::MatchPair
                | Motion::SentenceForward
                | Motion::SentenceBackward
                | Motion::ParagraphForward
                | Motion::ParagraphBackward
                | Motion::SectionForward
                | Motion::SectionBackward
                | Motion::SectionEndForward
                | Motion::SectionEndBackward
                | Motion::ScreenTop
                | Motion::ScreenMiddle
                | Motion::ScreenBottom
                | Motion::Mark { .. }
                | Motion::Search { .. }
                | Motion::SearchNext { .. }
                | Motion::SearchWord { .. }
                | Motion::Declaration { .. }
                | Motion::DiffChange { .. }
                | Motion::GitHunk { .. }
        )
    }

    /// Returns `true` for the search motions, which the editor carries out itself.
    #[must_use]
    pub fn is_search(self) -> bool {
        matches!(
            self,
            Motion::Search { .. }
                | Motion::SearchNext { .. }
                | Motion::SearchWord { .. }
                | Motion::Declaration { .. }
        )
    }
}

/// An operator (`:help operator`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operator {
    /// `d`.
    Delete,
    /// `c`.
    Change,
    /// `y`.
    Yank,
    /// `<`.
    ShiftLeft,
    /// `>`.
    ShiftRight,
    /// `=`.
    Indent,
    /// `g~` (and `~` in Visual mode).
    ToggleCase,
    /// `gu` (and `u` in Visual mode).
    Lowercase,
    /// `gU` (and `U` in Visual mode).
    Uppercase,
    /// `g?`.
    Rot13,
    /// `gq`.
    Format,
    /// `gw`: format, keeping the cursor.
    FormatKeepCursor,
    /// `!`: filter lines through a shell command typed on the command line.
    Filter,
}

impl Operator {
    /// Returns the keys that type the operator.
    #[must_use]
    pub fn keys(self) -> &'static str {
        match self {
            Operator::Delete => "d",
            Operator::Change => "c",
            Operator::Yank => "y",
            Operator::ShiftLeft => "<",
            Operator::ShiftRight => ">",
            Operator::Indent => "=",
            Operator::ToggleCase => "g~",
            Operator::Lowercase => "gu",
            Operator::Uppercase => "gU",
            Operator::Rot13 => "g?",
            Operator::Format => "gq",
            Operator::FormatKeepCursor => "gw",
            Operator::Filter => "!",
        }
    }

    /// Returns `true` for operators that change the text.
    #[must_use]
    pub fn changes_text(self) -> bool {
        self != Operator::Yank
    }
}

/// The kind of a text object (`:help text-objects`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextObjectKind {
    /// `iw`, `aw` (`iW`, `aW` when `big`).
    Word {
        /// `W`.
        big: bool,
    },
    /// `is`, `as`.
    Sentence,
    /// `ip`, `ap`.
    Paragraph,
    /// `i(`, `a[`, `iB`, and the other bracket objects; holds the opening bracket.
    Bracket {
        /// The opening bracket: `(`, `[`, `{`, or `<`.
        open: char,
    },
    /// `it`, `at`.
    Tag,
    /// `i"`, `a'`, `` i` ``; holds the quote character.
    Quote {
        /// The quote character.
        quote: char,
    },
}

/// A text object: its kind and whether it is the inner (`i`) or whole (`a`) object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextObject {
    /// What it selects.
    pub kind: TextObjectKind,
    /// `i`: without surrounding white space or delimiters.
    pub inner: bool,
}

/// What an operator acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    /// The text a motion moves over.
    Motion(Motion),
    /// A text object.
    TextObject(TextObject),
    /// Whole lines: the operator doubled (`dd`, `cc`, `>>`, `gUU`).
    Lines,
    /// The Visual selection.
    Selection,
}

/// A scrolling command (`:help scrolling`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scroll {
    /// `<C-e>`.
    LinesDown,
    /// `<C-y>`.
    LinesUp,
    /// `<C-d>`.
    HalfPageDown,
    /// `<C-u>`.
    HalfPageUp,
    /// `<C-f>`, `<PageDown>`.
    PageDown,
    /// `<C-b>`, `<PageUp>`.
    PageUp,
    /// `zt` and `z<CR>` (which also moves to the first non-blank).
    CursorTop {
        /// `z<CR>`.
        first_non_blank: bool,
    },
    /// `zz` and `z.`.
    CursorMiddle {
        /// `z.`.
        first_non_blank: bool,
    },
    /// `zb` and `z-`.
    CursorBottom {
        /// `z-`.
        first_non_blank: bool,
    },
    /// `zh`.
    ColumnsLeft,
    /// `zl`.
    ColumnsRight,
    /// `zs`.
    CursorStart,
    /// `ze`.
    CursorEnd,
}

/// Where an Insert session starts (`:help inserting`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InsertEntry {
    /// `i`.
    Before,
    /// `a`.
    After,
    /// `I`.
    LineStart,
    /// `A`.
    LineEnd,
    /// `gI`.
    Column0,
    /// `o`.
    OpenBelow,
    /// `O`.
    OpenAbove,
    /// `gi`: where Insert mode was last stopped.
    LastInsert,
    /// `R`.
    Replace,
}

/// How `p` and its variants put text (`:help p`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PutStyle {
    /// `P`: before the cursor.
    pub before: bool,
    /// `gp`, `gP`: the cursor ends just after the new text.
    pub cursor_after: bool,
    /// `]p`, `[p`: adjust the indent to the current line.
    pub indent: bool,
}

/// A Normal-mode command that acts directly (`:help normal-index`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Enter Insert or Replace mode.
    Insert(InsertEntry),
    /// `r{char}` (`r<CR>` replaces with a line break, given as `'\n'`).
    ReplaceChar(char),
    /// `J` (`gJ` without inserting spaces).
    Join {
        /// `J`: insert a space and remove leading white space.
        spaces: bool,
    },
    /// `p`, `P`, `gp`, `gP`, `]p`, `[p`.
    Put(PutStyle),
    /// `~`.
    ToggleCaseChar,
    /// `u`.
    Undo,
    /// `<C-r>`.
    Redo,
    /// `U`.
    UndoLine,
    /// `g-`.
    UndoOlder,
    /// `g+`.
    UndoNewer,
    /// `<C-a>` (`<C-x>` when `negative`).
    Increment {
        /// `<C-x>`.
        negative: bool,
    },
    /// `ga`.
    ShowAscii,
    /// `g8`.
    ShowUtf8,
    /// `<C-g>`.
    FileInfo,
    /// `v`, `V`, `<C-v>` in Normal mode, or a change of selection kind in Visual mode.
    Visual(VisualKind),
    /// `gv`.
    Reselect,
    /// `o` in Visual mode: go to the other end of the selection.
    SelectionOtherEnd,
    /// `O` in Visual block mode: go to the other corner on the same line.
    SelectionOtherCorner,
    /// `I` in Visual block mode (and the linewise and characterwise forms).
    VisualInsert,
    /// `A` in Visual block mode.
    VisualAppend,
    /// `r{char}` in Visual mode.
    VisualReplace(char),
    /// `J`/`gJ` in Visual mode.
    VisualJoin {
        /// `J`.
        spaces: bool,
    },
    /// `p`/`P` in Visual mode.
    VisualPut {
        /// `P`: keep the unnamed register.
        keep_register: bool,
    },
    /// `$` in Visual block mode extends every line to its end; handled as a motion, so not
    /// here. `<Esc>` and `<C-c>` in Visual mode.
    ExitVisual,
    /// `:`.
    CommandLine,
    /// `.`.
    Repeat,
    /// `q{register}`.
    Record(RegisterName),
    /// `q` while recording.
    StopRecording,
    /// `@{register}`; `@@` is given as `None`.
    Execute(Option<RegisterName>),
    /// `m{mark}`.
    SetMark(char),
    /// `<C-o>`.
    JumpOlder,
    /// `<C-i>`, `<Tab>`.
    JumpNewer,
    /// `g;`.
    ChangeOlder,
    /// `g,`.
    ChangeNewer,
    /// `ZZ`.
    WriteQuit,
    /// `ZQ`.
    QuitDiscard,
    /// `<C-l>`.
    Redraw,
    /// `&`: repeat the last `:s` on the cursor line, without its flags (`:help &`).
    SubstituteRepeat,
    /// `g&`: repeat the last `:s` with its flags on every line, with the last search
    /// pattern (`:help g&`).
    SubstituteAll,
    /// `CTRL-^`: edit the alternate file, or buffer N with a count (`:help CTRL-^`).
    Alternate,
    /// `CTRL-]`: in a help buffer, follow the link or subject under the cursor; elsewhere,
    /// jump to the tag of the identifier under the cursor (`:help CTRL-]`).
    JumpToTag,
    /// `CTRL-T`: go back to where the `[count]`th older tag jump came from
    /// (`:help CTRL-T`).
    PopTag,
    /// `<F1>`: open the help (`:help <F1>`).
    Help,
    /// `K`: look up the keyword under the cursor with 'keywordprg' (`:help K`).
    Keyword,
    /// `CTRL-Z`: suspend guru (`:help CTRL-Z`).
    Suspend,
    /// `gt`: go to the next tab page, or tab page N with a count (`:help gt`).
    TabNext,
    /// `gT`: go back a tab page, or N tab pages with a count (`:help gT`).
    TabPrevious,
    /// `CTRL-W` and a key (`:help CTRL-W`).
    Window(WindowCommand),
    /// `do`: `:diffget` the change at the cursor; a count is the buffer number (`:help do`).
    DiffGet,
    /// `dp`: `:diffput` the change at the cursor; a count is the buffer number (`:help dp`).
    DiffPut,
    /// A fold command on diff mode's collapsed regions (`:help fold-commands`).
    Fold(FoldCommand),
}

/// A command on the regions diff mode collapses (design §13): Vim's fold commands, for the
/// one level of folds diff mode has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FoldCommand {
    /// `zo`, `zO`, `zv`: expand the region at the cursor.
    Open,
    /// `zc`, `zC`: collapse the region at the cursor.
    Close,
    /// `za`, `zA`: expand the region at the cursor if it is collapsed, else collapse it.
    Toggle,
    /// `zR`: expand every region.
    OpenAll,
    /// `zM`: collapse every region.
    CloseAll,
}

/// A side of a window or of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    /// Above.
    Top,
    /// Below.
    Bottom,
    /// To the left.
    Left,
    /// To the right.
    Right,
}

/// How a window command changes a window's size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SizeChange {
    /// Make it bigger by the count (default 1).
    Increase,
    /// Make it smaller by the count (default 1).
    Decrease,
    /// Make it the count, or as big as it can be without a count.
    Set,
}

/// A window command: `CTRL-W` and a key (`:help CTRL-W`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowCommand {
    /// `CTRL-W s`, `CTRL-W S`, `CTRL-W CTRL-S`: split the window; a count is the height.
    Split,
    /// `CTRL-W v`, `CTRL-W CTRL-V`: split the window vertically; a count is the width.
    VerticalSplit,
    /// `CTRL-W n`, `CTRL-W CTRL-N`: a new window with an empty buffer.
    New,
    /// `CTRL-W ^`, `CTRL-W CTRL-^`: split and edit the alternate file, or buffer N.
    SplitAlternate,
    /// `CTRL-W q`, `CTRL-W CTRL-Q`: `:quit`.
    Quit,
    /// `CTRL-W c`: `:close`.
    Close,
    /// `CTRL-W o`, `CTRL-W CTRL-O`: `:only`.
    Only,
    /// `CTRL-W k`, `j`, `h`, `l` and the arrow keys: go to the window on that side.
    Go(Side),
    /// `CTRL-W w`, `CTRL-W CTRL-W`: the next window, or window N.
    Next,
    /// `CTRL-W W`: the previous window, or window N.
    Previous,
    /// `CTRL-W t`, `CTRL-W CTRL-T`: the first window.
    Top,
    /// `CTRL-W b`, `CTRL-W CTRL-B`: the last window.
    Bottom,
    /// `CTRL-W p`, `CTRL-W CTRL-P`: the window that was current before.
    LastAccessed,
    /// `CTRL-W r` (downwards) and `CTRL-W R` (upwards): rotate the windows.
    Rotate {
        /// `CTRL-W r`.
        downwards: bool,
    },
    /// `CTRL-W x`, `CTRL-W CTRL-X`: exchange with the next window, or window N.
    Exchange,
    /// `CTRL-W K`, `J`, `H`, `L`: move the window to that side of the screen.
    MoveToEdge(Side),
    /// `CTRL-W T`: move the window to a new tab page.
    MoveToTab,
    /// `CTRL-W =`: make the windows the same size.
    Equalize,
    /// `CTRL-W +`, `-`, `_`: change the height.
    Height(SizeChange),
    /// `CTRL-W >`, `<`, `|`: change the width.
    Width(SizeChange),
    /// `CTRL-W z`: close the preview window (guru has none).
    ClosePreview,
    /// `CTRL-W :`: as `:`.
    CommandLine,
}

impl WindowCommand {
    /// The window command a key after `CTRL-W` stands for (`:help CTRL-W`), as `:wincmd`
    /// takes it; `CTRL-W` with a control key is the same command as with the plain key.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::edit::{Side, WindowCommand};
    ///
    /// assert_eq!(WindowCommand::from_key('j'), Some(WindowCommand::Go(Side::Bottom)));
    /// assert_eq!(WindowCommand::from_key('y'), None);
    /// ```
    #[must_use]
    pub fn from_key(c: char) -> Option<Self> {
        Some(match c {
            's' | 'S' => Self::Split,
            'v' => Self::VerticalSplit,
            'n' => Self::New,
            '^' => Self::SplitAlternate,
            'q' => Self::Quit,
            'c' => Self::Close,
            'o' => Self::Only,
            'k' => Self::Go(Side::Top),
            'j' => Self::Go(Side::Bottom),
            'h' => Self::Go(Side::Left),
            'l' => Self::Go(Side::Right),
            'w' => Self::Next,
            'W' => Self::Previous,
            't' => Self::Top,
            'b' => Self::Bottom,
            'p' => Self::LastAccessed,
            'r' => Self::Rotate { downwards: true },
            'R' => Self::Rotate { downwards: false },
            'x' => Self::Exchange,
            'K' => Self::MoveToEdge(Side::Top),
            'J' => Self::MoveToEdge(Side::Bottom),
            'H' => Self::MoveToEdge(Side::Left),
            'L' => Self::MoveToEdge(Side::Right),
            'T' => Self::MoveToTab,
            '=' => Self::Equalize,
            '+' => Self::Height(SizeChange::Increase),
            '-' => Self::Height(SizeChange::Decrease),
            '_' => Self::Height(SizeChange::Set),
            '>' => Self::Width(SizeChange::Increase),
            '<' => Self::Width(SizeChange::Decrease),
            '|' => Self::Width(SizeChange::Set),
            'z' => Self::ClosePreview,
            ':' => Self::CommandLine,
            _ => return None,
        })
    }
}

/// A fully parsed Normal-mode or Visual-mode command (design §6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NormalCommand {
    /// Move the cursor.
    Motion {
        /// The motion.
        motion: Motion,
        /// The count, if one was typed.
        count: Option<Count>,
    },
    /// Scroll the window.
    Scroll {
        /// The scroll command.
        scroll: Scroll,
        /// The count, if one was typed.
        count: Option<Count>,
    },
    /// Select a text object in Visual mode.
    SelectObject {
        /// The object.
        object: TextObject,
        /// The count, if one was typed.
        count: Option<Count>,
    },
    /// Apply an operator.
    Operator {
        /// The operator.
        operator: Operator,
        /// The register prefix (`"x`).
        register: Option<RegisterName>,
        /// The product of the counts before and after the operator.
        count: Option<Count>,
        /// What it acts on.
        target: Target,
        /// The motion type forced with `v`, `V`, or `<C-v>` (`:help o_v`).
        force: Option<MotionKind>,
    },
    /// A command that acts directly.
    Action {
        /// The action.
        action: Action,
        /// The count, if one was typed.
        count: Option<Count>,
        /// The register prefix.
        register: Option<RegisterName>,
    },
}

impl fmt::Display for VisualKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            VisualKind::Char => "v",
            VisualKind::Line => "V",
            VisualKind::Block => "<C-v>",
        })
    }
}
