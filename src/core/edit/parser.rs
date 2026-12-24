//! The Normal-mode and Visual-mode command parser (design §6.3).
//!
//! An explicit state machine accumulates `["x][count]operator[count](motion | text-object)`.
//! Counts multiply (`2d3w` acts on six words); the operator-pending state is a state of the
//! parser, not a mode. Every key either leaves the command pending, completes it, or makes it
//! invalid (Vim beeps and forgets the keys typed so far).

use super::{
    Action, Count, FindKind, FoldCommand, InsertEntry, Motion, MotionKind, NormalCommand, Operator,
    PutStyle, Scroll, Side, Target, TextObject, TextObjectKind, VisualKind, WindowCommand,
};
use crate::core::keymap::{Key, KeyInput};
use crate::core::registers::RegisterName;

/// The largest count; longer counts stop growing, as Vim's do.
const MAX_COUNT: usize = 999_999_999;

/// What the parser needs to know about the editor's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ParseContext {
    /// The Visual selection's kind, in Visual mode.
    pub visual: Option<VisualKind>,
    /// A macro is being recorded, so `q` stops recording.
    pub recording: bool,
}

/// The result of feeding one key to the parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseStep {
    /// More keys are needed.
    Pending,
    /// A command is complete.
    Complete(NormalCommand),
    /// The keys do not form a command; they are forgotten (Vim beeps).
    Invalid,
    /// `<Esc>` or `<C-c>` cancelled the command.
    Cancelled,
}

/// What the next key means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum State {
    #[default]
    Start,
    Register,
    G,
    Z,
    UpperZ,
    Bracket(char),
    Find(FindKind),
    Mark {
        linewise: bool,
    },
    SetMark,
    ReplaceChar,
    Record,
    Execute,
    TextObject {
        inner: bool,
    },
    /// After `CTRL-W`: the count before it is in `operator_count`, the count after it in
    /// `count`, and the two multiply, as in Vim.
    Window,
}

/// The Normal-mode command parser.
///
/// # Examples
///
/// ```
/// use vied::core::edit::{Motion, NormalCommand, NormalParser, Operator, ParseContext, ParseStep, Target};
/// use vied::core::keymap::KeyInput;
///
/// let mut parser = NormalParser::default();
/// let context = ParseContext::default();
/// let mut step = ParseStep::Pending;
/// for c in "2d3w".chars() {
///     step = parser.feed(KeyInput::char(c), context);
/// }
/// let ParseStep::Complete(NormalCommand::Operator { operator, count, target, .. }) = step else {
///     panic!("2d3w is complete");
/// };
/// assert_eq!(operator, Operator::Delete);
/// assert_eq!(count.map(|c| c.get()), Some(6));
/// assert_eq!(target, Target::Motion(Motion::WordForward { big: false }));
/// ```
#[derive(Debug, Clone, Default)]
pub struct NormalParser {
    register: Option<RegisterName>,
    count: Option<usize>,
    operator_count: Option<usize>,
    operator: Option<Operator>,
    force: Option<MotionKind>,
    state: State,
    typed: String,
}

impl NormalParser {
    /// Returns the keys of the command typed so far, for `showcmd`.
    #[must_use]
    pub fn pending_keys(&self) -> &str {
        &self.typed
    }

    /// Returns `true` if part of a command has been typed.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        !self.typed.is_empty()
    }

    /// Returns `true` while `r` waits for its character, when Vim shows the cursor as in
    /// Replace mode.
    #[must_use]
    pub fn replacing_char(&self) -> bool {
        self.state == State::ReplaceChar
    }

    /// Returns `true` while an operator waits for its motion.
    #[must_use]
    pub fn operator_pending(&self) -> bool {
        self.operator.is_some()
    }

    /// Returns `true` if the next key starts a command, an operator's motion, or a count, so
    /// that mappings apply to it. A key that completes a command (the character after `f`,
    /// the register after `"`, the second key of `gg`) is never mapped (`:help map-overview`).
    #[must_use]
    pub fn takes_mapped_key(&self) -> bool {
        self.state == State::Start
    }

    /// Returns `true` while a count is being typed, when `0` belongs to it and is not mapped
    /// (Vim's `no_zero_mapping`).
    #[must_use]
    pub fn counting(&self) -> bool {
        self.count.is_some()
    }

    /// Forgets a partly typed command.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Feeds one key.
    pub fn feed(&mut self, key: KeyInput, context: ParseContext) -> ParseStep {
        let key = canonical(key);
        if key == KeyInput::key(Key::Esc) || key == KeyInput::ctrl('c') {
            let pending = self.is_pending();
            self.reset();
            return if context.visual.is_some() && !pending {
                self.complete_action(Action::ExitVisual)
            } else {
                ParseStep::Cancelled
            };
        }
        self.typed.push_str(&key.to_string());
        let step = match self.state {
            State::Start => self.start(key, context),
            State::Register => self.register(key),
            State::G => self.g(key, context),
            State::Z => self.z(key),
            State::UpperZ => self.upper_z(key),
            State::Bracket(first) => self.bracket(first, key),
            State::Find(kind) => match literal_char(key) {
                Some(ch) => self.motion(Motion::Find { kind, ch }),
                None => ParseStep::Invalid,
            },
            State::Mark { linewise } => match key.plain_char() {
                Some(name) => self.motion(Motion::Mark { name, linewise }),
                None => ParseStep::Invalid,
            },
            State::SetMark => match key.plain_char() {
                Some(name) => self.complete_action(Action::SetMark(name)),
                None => ParseStep::Invalid,
            },
            State::ReplaceChar => match literal_char(key) {
                Some(ch) if context.visual.is_some() => {
                    self.complete_action(Action::VisualReplace(ch))
                }
                Some(ch) => self.complete_action(Action::ReplaceChar(ch)),
                None => ParseStep::Invalid,
            },
            State::Record => match key.plain_char().and_then(RegisterName::from_char) {
                Some(name) if name.is_recordable() => self.complete_action(Action::Record(name)),
                _ => ParseStep::Invalid,
            },
            State::Execute => match key.plain_char() {
                Some('@') => self.complete_action(Action::Execute(None)),
                Some(c) => match RegisterName::from_char(c) {
                    Some(name) => self.complete_action(Action::Execute(Some(name))),
                    None => ParseStep::Invalid,
                },
                None => ParseStep::Invalid,
            },
            State::TextObject { inner } => match text_object_kind(key) {
                Some(kind) => self.text_object(TextObject { kind, inner }, context),
                None => ParseStep::Invalid,
            },
            State::Window => self.window(key),
        };
        match step {
            ParseStep::Pending => {}
            ParseStep::Complete(_) | ParseStep::Invalid | ParseStep::Cancelled => self.reset(),
        }
        step
    }

    fn start(&mut self, key: KeyInput, context: ParseContext) -> ParseStep {
        if let Some(c) = key.plain_char() {
            if let Some(digit) = c.to_digit(10)
                && (digit != 0 || self.count.is_some())
            {
                let n = self.count.unwrap_or(0);
                self.count = Some(
                    n.saturating_mul(10)
                        .saturating_add(digit as usize)
                        .min(MAX_COUNT),
                );
                return ParseStep::Pending;
            }
            return self.start_char(c, context);
        }
        let visual = context.visual.is_some();
        let ctrl = key.modifiers().ctrl && !key.modifiers().alt;
        match (key.code(), ctrl) {
            (Key::Left, false) => self.motion(Motion::Left),
            (Key::Right, false) => self.motion(Motion::Right),
            (Key::Up, false) => self.motion(Motion::Up),
            (Key::Down, false) => self.motion(Motion::Down),
            (Key::Home, false) => self.motion(Motion::LineStart),
            (Key::End, false) => self.motion(Motion::LineEnd),
            (Key::Backspace, false) => self.motion(Motion::BackspaceLeft),
            (Key::Enter, false) => self.motion(Motion::NextLine),
            (Key::PageDown, false) => self.scroll(Scroll::PageDown),
            (Key::PageUp, false) => self.scroll(Scroll::PageUp),
            (Key::Delete, false) if visual => self.visual_operator(Operator::Delete),
            (Key::Delete, false) => self.shortcut(Operator::Delete, Target::Motion(Motion::Right)),
            (Key::Insert, false) if self.operator.is_none() && !visual => {
                self.complete_action(Action::Insert(InsertEntry::Before))
            }
            (Key::Tab, false) if self.operator.is_none() && !visual => {
                self.complete_action(Action::JumpNewer)
            }
            (Key::F(1), false) if self.operator.is_none() && !visual => {
                self.complete_action(Action::Help)
            }
            (Key::Char(c), true) => self.start_ctrl(c, context),
            _ => ParseStep::Invalid,
        }
    }

    fn start_ctrl(&mut self, c: char, context: ParseContext) -> ParseStep {
        let visual = context.visual.is_some();
        match c {
            'h' => self.motion(Motion::BackspaceLeft),
            'j' | 'n' => self.motion(Motion::Down),
            'p' => self.motion(Motion::Up),
            'm' => self.motion(Motion::NextLine),
            _ if self.operator.is_some() => match c {
                'v' => self.force(MotionKind::Blockwise),
                _ => ParseStep::Invalid,
            },
            'e' => self.scroll(Scroll::LinesDown),
            'y' => self.scroll(Scroll::LinesUp),
            'd' => self.scroll(Scroll::HalfPageDown),
            'u' => self.scroll(Scroll::HalfPageUp),
            'f' => self.scroll(Scroll::PageDown),
            'b' => self.scroll(Scroll::PageUp),
            'v' => self.complete_action(Action::Visual(VisualKind::Block)),
            'l' => self.complete_action(Action::Redraw),
            'a' if !visual => self.complete_action(Action::Increment { negative: false }),
            'x' if !visual => self.complete_action(Action::Increment { negative: true }),
            'r' if !visual => self.complete_action(Action::Redo),
            'g' if !visual => self.complete_action(Action::FileInfo),
            'o' if !visual => self.complete_action(Action::JumpOlder),
            'i' if !visual => self.complete_action(Action::JumpNewer),
            '^' if !visual => self.complete_action(Action::Alternate),
            ']' if !visual => self.complete_action(Action::JumpToTag),
            't' if !visual => self.complete_action(Action::PopTag),
            'z' => self.complete_action(Action::Suspend),
            'w' => {
                self.operator_count = self.count.take();
                self.wait(State::Window)
            }
            _ => ParseStep::Invalid,
        }
    }

    /// The key after `CTRL-W` (`:help CTRL-W`), or a digit of the count typed after it.
    fn window(&mut self, key: KeyInput) -> ParseStep {
        if let Some(digit) = key.plain_char().and_then(|c| c.to_digit(10))
            && (digit != 0 || self.count.is_some())
        {
            let n = self.count.unwrap_or(0);
            self.count = Some(
                n.saturating_mul(10)
                    .saturating_add(digit as usize)
                    .min(MAX_COUNT),
            );
            return ParseStep::Pending;
        }
        let ctrl = key.modifiers().ctrl && !key.modifiers().alt;
        let command = match (key.code(), ctrl) {
            (Key::Up, false) => Some(WindowCommand::Go(Side::Top)),
            (Key::Down, false) => Some(WindowCommand::Go(Side::Bottom)),
            (Key::Left | Key::Backspace, false) => Some(WindowCommand::Go(Side::Left)),
            (Key::Right, false) => Some(WindowCommand::Go(Side::Right)),
            // `CTRL-W CTRL-C` cancels, as `CTRL-C` always does.
            (Key::Char('c'), true) => None,
            (Key::Char(c), true) if c.is_ascii_lowercase() || c == '^' || c == '_' => {
                WindowCommand::from_key(c)
            }
            (Key::Char(c), false) if key.modifiers().is_empty() || !c.is_ascii_alphabetic() => {
                WindowCommand::from_key(c)
            }
            _ => None,
        };
        match command {
            Some(command) => self.complete_action(Action::Window(command)),
            None => ParseStep::Invalid,
        }
    }

    fn start_char(&mut self, c: char, context: ParseContext) -> ParseStep {
        let visual = context.visual.is_some();
        // The last key of a `g` operator doubles it (`g~~`, `guu`, `gqq`, `gww`), even when
        // that key is a motion elsewhere (`:help g~~`, `:help gww`).
        if let Some(operator) = self.operator
            && g_operator_key(c) == Some(operator)
        {
            return self.operator_target(Target::Lines);
        }
        // Keys shared by every state of a command: motions and the text-object prefixes.
        let motion = match c {
            'h' => Some(Motion::Left),
            'l' => Some(Motion::Right),
            ' ' => Some(Motion::SpaceRight),
            '0' => Some(Motion::LineStart),
            '^' => Some(Motion::FirstNonBlank),
            '$' => Some(Motion::LineEnd),
            '|' => Some(Motion::Column),
            ';' => Some(Motion::RepeatFind),
            ',' => Some(Motion::RepeatFindReverse),
            'j' => Some(Motion::Down),
            'k' => Some(Motion::Up),
            '+' => Some(Motion::NextLine),
            '-' => Some(Motion::PrevLine),
            '_' => Some(Motion::CurrentLine),
            'G' => Some(Motion::GotoLine),
            '%' if self.total_count().is_some() => Some(Motion::Percent),
            '%' => Some(Motion::MatchPair),
            'w' => Some(Motion::WordForward { big: false }),
            'W' => Some(Motion::WordForward { big: true }),
            'b' => Some(Motion::WordBackward { big: false }),
            'B' => Some(Motion::WordBackward { big: true }),
            'e' => Some(Motion::WordEnd { big: false }),
            'E' => Some(Motion::WordEnd { big: true }),
            ')' => Some(Motion::SentenceForward),
            '(' => Some(Motion::SentenceBackward),
            '}' => Some(Motion::ParagraphForward),
            '{' => Some(Motion::ParagraphBackward),
            'H' => Some(Motion::ScreenTop),
            'M' => Some(Motion::ScreenMiddle),
            'L' => Some(Motion::ScreenBottom),
            '/' => Some(Motion::Search { forward: true }),
            '?' => Some(Motion::Search { forward: false }),
            'n' => Some(Motion::SearchNext { reverse: false }),
            'N' => Some(Motion::SearchNext { reverse: true }),
            '*' => Some(Motion::SearchWord {
                forward: true,
                whole: true,
            }),
            '#' => Some(Motion::SearchWord {
                forward: false,
                whole: true,
            }),
            _ => None,
        };
        if let Some(motion) = motion {
            return self.motion(motion);
        }
        match c {
            'f' => return self.wait(State::Find(FindKind::Forward)),
            'F' => return self.wait(State::Find(FindKind::Backward)),
            't' => return self.wait(State::Find(FindKind::TillForward)),
            'T' => return self.wait(State::Find(FindKind::TillBackward)),
            '\'' => return self.wait(State::Mark { linewise: true }),
            '`' => return self.wait(State::Mark { linewise: false }),
            'g' => return self.wait(State::G),
            '[' => return self.wait(State::Bracket('[')),
            ']' => return self.wait(State::Bracket(']')),
            _ => {}
        }
        if let Some(operator) = self.operator {
            return match c {
                // `do` and `dp` are commands of their own; the count before `d` names the
                // other buffer (Vim's nv_diffgetput() with `opcount`).
                'o' | 'p' if operator == Operator::Delete && self.force.is_none() => {
                    self.operator = None;
                    self.count = self.operator_count.take();
                    let action = if c == 'o' {
                        Action::DiffGet
                    } else {
                        Action::DiffPut
                    };
                    self.complete_action(action)
                }
                'i' => self.wait(State::TextObject { inner: true }),
                'a' => self.wait(State::TextObject { inner: false }),
                'v' => self.force(MotionKind::Exclusive),
                'V' => self.force(MotionKind::Linewise),
                _ if operator_key(c) == Some(operator) => self.operator_target(Target::Lines),
                _ => ParseStep::Invalid,
            };
        }
        if visual {
            return self.start_visual(c, context.visual == Some(VisualKind::Block));
        }
        if let Some(operator) = operator_key(c) {
            return self.set_operator(operator);
        }
        let action = match c {
            '"' => return self.wait(State::Register),
            'z' => return self.wait(State::Z),
            'Z' => return self.wait(State::UpperZ),
            'm' => return self.wait(State::SetMark),
            'r' => return self.wait(State::ReplaceChar),
            'q' if context.recording => Action::StopRecording,
            'q' => return self.wait(State::Record),
            '@' => return self.wait(State::Execute),
            'x' => return self.shortcut(Operator::Delete, Target::Motion(Motion::Right)),
            'X' => return self.shortcut(Operator::Delete, Target::Motion(Motion::Left)),
            'D' => return self.shortcut(Operator::Delete, Target::Motion(Motion::LineEnd)),
            'C' => return self.shortcut(Operator::Change, Target::Motion(Motion::LineEnd)),
            's' => return self.shortcut(Operator::Change, Target::Motion(Motion::Right)),
            'S' => return self.shortcut(Operator::Change, Target::Lines),
            'Y' => return self.shortcut(Operator::Yank, Target::Lines),
            'i' => Action::Insert(InsertEntry::Before),
            'a' => Action::Insert(InsertEntry::After),
            'I' => Action::Insert(InsertEntry::LineStart),
            'A' => Action::Insert(InsertEntry::LineEnd),
            'o' => Action::Insert(InsertEntry::OpenBelow),
            'O' => Action::Insert(InsertEntry::OpenAbove),
            'R' => Action::Insert(InsertEntry::Replace),
            'J' => Action::Join { spaces: true },
            'p' => Action::Put(PutStyle::default()),
            'P' => Action::Put(PutStyle {
                before: true,
                ..PutStyle::default()
            }),
            '~' => Action::ToggleCaseChar,
            'u' => Action::Undo,
            'U' => Action::UndoLine,
            '.' => Action::Repeat,
            'v' => Action::Visual(VisualKind::Char),
            'V' => Action::Visual(VisualKind::Line),
            ':' => Action::CommandLine,
            '&' => Action::SubstituteRepeat,
            'K' => Action::Keyword,
            _ => return ParseStep::Invalid,
        };
        self.complete_action(action)
    }

    fn start_visual(&mut self, c: char, block: bool) -> ParseStep {
        let operator = match c {
            'd' | 'x' => Some(Operator::Delete),
            'c' | 's' => Some(Operator::Change),
            'y' => Some(Operator::Yank),
            '<' => Some(Operator::ShiftLeft),
            '>' => Some(Operator::ShiftRight),
            '=' => Some(Operator::Indent),
            '!' => Some(Operator::Filter),
            '~' => Some(Operator::ToggleCase),
            'u' => Some(Operator::Lowercase),
            'U' => Some(Operator::Uppercase),
            _ => None,
        };
        if let Some(operator) = operator {
            return self.visual_operator(operator);
        }
        let action = match c {
            'i' => return self.wait(State::TextObject { inner: true }),
            'a' => return self.wait(State::TextObject { inner: false }),
            '"' => return self.wait(State::Register),
            'r' => return self.wait(State::ReplaceChar),
            'm' => return self.wait(State::SetMark),
            'z' => return self.wait(State::Z),
            // Linewise forms (`:help v_D`, `v_X`, `v_Y`, `v_C`, `v_S`, `v_R`), as Vim's
            // v_visop() and nv_Replace() make them: in a block, `D` and `C` act up to the end
            // of each line and `X` and `Y` on the block, while `S` and `R` stay linewise.
            'D' if block => return self.visual_to_line_end(Operator::Delete),
            'C' if block => return self.visual_to_line_end(Operator::Change),
            'X' if block => return self.visual_operator(Operator::Delete),
            'Y' if block => return self.visual_operator(Operator::Yank),
            'D' | 'X' => return self.visual_linewise(Operator::Delete),
            'Y' => return self.visual_linewise(Operator::Yank),
            'C' | 'S' | 'R' => return self.visual_linewise(Operator::Change),
            'o' => Action::SelectionOtherEnd,
            'O' => Action::SelectionOtherCorner,
            'I' => Action::VisualInsert,
            'A' => Action::VisualAppend,
            'J' => Action::VisualJoin { spaces: true },
            'p' => Action::VisualPut {
                keep_register: false,
            },
            'P' => Action::VisualPut {
                keep_register: true,
            },
            'v' => Action::Visual(VisualKind::Char),
            'V' => Action::Visual(VisualKind::Line),
            ':' => Action::CommandLine,
            _ => return ParseStep::Invalid,
        };
        self.complete_action(action)
    }

    fn register(&mut self, key: KeyInput) -> ParseStep {
        match key.plain_char().and_then(RegisterName::from_char) {
            Some(name) => {
                self.register = Some(name);
                self.state = State::Start;
                ParseStep::Pending
            }
            None => ParseStep::Invalid,
        }
    }

    fn g(&mut self, key: KeyInput, context: ParseContext) -> ParseStep {
        let visual = context.visual.is_some();
        let c = match key.code() {
            Key::Down if key.modifiers().is_empty() => return self.motion(Motion::ScreenDown),
            Key::Up if key.modifiers().is_empty() => return self.motion(Motion::ScreenUp),
            _ => match key.plain_char() {
                Some(c) => c,
                None => return ParseStep::Invalid,
            },
        };
        let motion = match c {
            '_' => Some(Motion::LastNonBlank),
            'j' => Some(Motion::ScreenDown),
            'k' => Some(Motion::ScreenUp),
            'g' => Some(Motion::FirstLine),
            'e' => Some(Motion::WordEndBackward { big: false }),
            'E' => Some(Motion::WordEndBackward { big: true }),
            '*' => Some(Motion::SearchWord {
                forward: true,
                whole: false,
            }),
            '#' => Some(Motion::SearchWord {
                forward: false,
                whole: false,
            }),
            'd' => Some(Motion::Declaration { global: false }),
            'D' => Some(Motion::Declaration { global: true }),
            _ => None,
        };
        if let Some(motion) = motion {
            return self.motion(motion);
        }
        if let Some(operator) = g_operator_key(c) {
            return match self.operator {
                Some(pending) if pending == operator => self.operator_target(Target::Lines),
                Some(_) => ParseStep::Invalid,
                None if visual => self.visual_operator(operator),
                None => self.set_operator(operator),
            };
        }
        if self.operator.is_some() {
            return ParseStep::Invalid;
        }
        let action = match c {
            'v' => Action::Reselect,
            'J' if visual => Action::VisualJoin { spaces: false },
            _ if visual => return ParseStep::Invalid,
            'J' => Action::Join { spaces: false },
            'p' => Action::Put(PutStyle {
                cursor_after: true,
                ..PutStyle::default()
            }),
            'P' => Action::Put(PutStyle {
                before: true,
                cursor_after: true,
                indent: false,
            }),
            'i' => Action::Insert(InsertEntry::LastInsert),
            'I' => Action::Insert(InsertEntry::Column0),
            'a' => Action::ShowAscii,
            '8' => Action::ShowUtf8,
            '-' => Action::UndoOlder,
            '+' => Action::UndoNewer,
            ';' => Action::ChangeOlder,
            ',' => Action::ChangeNewer,
            '&' => Action::SubstituteAll,
            't' => Action::TabNext,
            'T' => Action::TabPrevious,
            _ => return ParseStep::Invalid,
        };
        self.complete_action(action)
    }

    fn z(&mut self, key: KeyInput) -> ParseStep {
        if self.operator.is_some() {
            return ParseStep::Invalid;
        }
        let fold = match key.plain_char() {
            Some('o' | 'O' | 'v') => Some(FoldCommand::Open),
            Some('c' | 'C') => Some(FoldCommand::Close),
            Some('a' | 'A') => Some(FoldCommand::Toggle),
            Some('R') => Some(FoldCommand::OpenAll),
            Some('M') => Some(FoldCommand::CloseAll),
            _ => None,
        };
        if let Some(fold) = fold {
            return self.complete_action(Action::Fold(fold));
        }
        let scroll = match key.code() {
            Key::Enter if key.modifiers().is_empty() => Scroll::CursorTop {
                first_non_blank: true,
            },
            Key::Left if key.modifiers().is_empty() => Scroll::ColumnsLeft,
            Key::Right if key.modifiers().is_empty() => Scroll::ColumnsRight,
            _ => match key.plain_char() {
                Some('t') => Scroll::CursorTop {
                    first_non_blank: false,
                },
                Some('z') => Scroll::CursorMiddle {
                    first_non_blank: false,
                },
                Some('.') => Scroll::CursorMiddle {
                    first_non_blank: true,
                },
                Some('b') => Scroll::CursorBottom {
                    first_non_blank: false,
                },
                Some('-') => Scroll::CursorBottom {
                    first_non_blank: true,
                },
                Some('h') => Scroll::ColumnsLeft,
                Some('l') => Scroll::ColumnsRight,
                Some('s') => Scroll::CursorStart,
                Some('e') => Scroll::CursorEnd,
                _ => return ParseStep::Invalid,
            },
        };
        self.scroll(scroll)
    }

    fn upper_z(&mut self, key: KeyInput) -> ParseStep {
        match key.plain_char() {
            Some('Z') => self.complete_action(Action::WriteQuit),
            Some('Q') => self.complete_action(Action::QuitDiscard),
            _ => ParseStep::Invalid,
        }
    }

    fn bracket(&mut self, first: char, key: KeyInput) -> ParseStep {
        let Some(c) = key.plain_char() else {
            return ParseStep::Invalid;
        };
        let motion = match (first, c) {
            ('[', '(') | ('[', '{') | (']', ')') | (']', '}') => {
                Some(Motion::Unmatched { bracket: c })
            }
            ('[', '[') => Some(Motion::SectionBackward),
            (']', ']') => Some(Motion::SectionForward),
            ('[', ']') => Some(Motion::SectionEndBackward),
            (']', '[') => Some(Motion::SectionEndForward),
            (']', 'c') => Some(Motion::DiffChange { forward: true }),
            ('[', 'c') => Some(Motion::DiffChange { forward: false }),
            (']', 'h') => Some(Motion::GitHunk { forward: true }),
            ('[', 'h') => Some(Motion::GitHunk { forward: false }),
            _ => None,
        };
        if let Some(motion) = motion {
            return self.motion(motion);
        }
        if self.operator.is_some() {
            return ParseStep::Invalid;
        }
        match (first, c) {
            (']', 'p') => self.complete_action(Action::Put(PutStyle {
                before: false,
                cursor_after: false,
                indent: true,
            })),
            ('[', 'p' | 'P') | (']', 'P') => self.complete_action(Action::Put(PutStyle {
                before: true,
                cursor_after: false,
                indent: true,
            })),
            _ => ParseStep::Invalid,
        }
    }

    fn wait(&mut self, state: State) -> ParseStep {
        self.state = state;
        ParseStep::Pending
    }

    fn total_count(&self) -> Option<usize> {
        match (self.operator_count, self.count) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(1).saturating_mul(b.unwrap_or(1)).min(MAX_COUNT)),
        }
    }

    fn count(&self) -> Option<Count> {
        self.total_count().and_then(Count::new)
    }

    fn set_operator(&mut self, operator: Operator) -> ParseStep {
        self.operator = Some(operator);
        self.operator_count = self.count.take();
        self.state = State::Start;
        ParseStep::Pending
    }

    fn force(&mut self, kind: MotionKind) -> ParseStep {
        self.force = Some(kind);
        self.state = State::Start;
        ParseStep::Pending
    }

    fn motion(&mut self, motion: Motion) -> ParseStep {
        match self.operator {
            Some(_) => self.operator_target(Target::Motion(motion)),
            None => ParseStep::Complete(NormalCommand::Motion {
                motion,
                count: self.count(),
            }),
        }
    }

    fn scroll(&mut self, scroll: Scroll) -> ParseStep {
        if self.operator.is_some() {
            return ParseStep::Invalid;
        }
        ParseStep::Complete(NormalCommand::Scroll {
            scroll,
            count: self.count(),
        })
    }

    fn text_object(&mut self, object: TextObject, context: ParseContext) -> ParseStep {
        if self.operator.is_some() {
            return self.operator_target(Target::TextObject(object));
        }
        if context.visual.is_some() {
            return ParseStep::Complete(NormalCommand::SelectObject {
                object,
                count: self.count(),
            });
        }
        ParseStep::Invalid
    }

    fn operator_target(&mut self, target: Target) -> ParseStep {
        let Some(operator) = self.operator else {
            return ParseStep::Invalid;
        };
        ParseStep::Complete(NormalCommand::Operator {
            operator,
            register: self.register,
            count: self.count(),
            target,
            force: self.force,
        })
    }

    /// `x`, `X`, `D`, `C`, `s`, `S`, and `Y`, which Vim defines as `dl`, `dh`, `d$`, `c$`,
    /// `cl`, `cc`, and `yy` (`:help x`).
    fn shortcut(&mut self, operator: Operator, target: Target) -> ParseStep {
        if self.operator.is_some() {
            return ParseStep::Invalid;
        }
        self.operator = Some(operator);
        self.operator_target(target)
    }

    fn visual_operator(&mut self, operator: Operator) -> ParseStep {
        self.operator = Some(operator);
        self.operator_target(Target::Selection)
    }

    fn visual_linewise(&mut self, operator: Operator) -> ParseStep {
        self.operator = Some(operator);
        self.force = Some(MotionKind::Linewise);
        self.operator_target(Target::Selection)
    }

    /// `D` and `C` on a Visual block: the block is extended to the end of every line, which
    /// a blockwise force on the selection stands for.
    fn visual_to_line_end(&mut self, operator: Operator) -> ParseStep {
        self.operator = Some(operator);
        self.force = Some(MotionKind::Blockwise);
        self.operator_target(Target::Selection)
    }

    fn complete_action(&mut self, action: Action) -> ParseStep {
        if self.operator.is_some() {
            return ParseStep::Invalid;
        }
        ParseStep::Complete(NormalCommand::Action {
            action,
            count: self.count(),
            register: self.register,
        })
    }
}

/// Maps keys that terminals send for the same thing to one form: `<C-[>` is `<Esc>`, and
/// `<C-6>` is `<C-^>` (`:help CTRL-^`), as terminals send `<C-^>` for both.
fn canonical(key: KeyInput) -> KeyInput {
    if key == KeyInput::ctrl('[') {
        KeyInput::key(Key::Esc)
    } else if key == KeyInput::ctrl('6') {
        KeyInput::ctrl('^')
    } else {
        key
    }
}

/// The character an argument key stands for: `f<Tab>` finds a tab.
fn literal_char(key: KeyInput) -> Option<char> {
    match key.code() {
        Key::Tab if key.modifiers().is_empty() => Some('\t'),
        Key::Enter if key.modifiers().is_empty() => Some('\n'),
        _ => key.plain_char(),
    }
}

fn operator_key(c: char) -> Option<Operator> {
    match c {
        'd' => Some(Operator::Delete),
        'c' => Some(Operator::Change),
        'y' => Some(Operator::Yank),
        '<' => Some(Operator::ShiftLeft),
        '>' => Some(Operator::ShiftRight),
        '=' => Some(Operator::Indent),
        '!' => Some(Operator::Filter),
        _ => None,
    }
}

/// The operator that `g` followed by `c` starts.
fn g_operator_key(c: char) -> Option<Operator> {
    match c {
        '~' => Some(Operator::ToggleCase),
        'u' => Some(Operator::Lowercase),
        'U' => Some(Operator::Uppercase),
        '?' => Some(Operator::Rot13),
        'q' => Some(Operator::Format),
        'w' => Some(Operator::FormatKeepCursor),
        _ => None,
    }
}

fn text_object_kind(key: KeyInput) -> Option<TextObjectKind> {
    Some(match key.plain_char()? {
        'w' => TextObjectKind::Word { big: false },
        'W' => TextObjectKind::Word { big: true },
        's' => TextObjectKind::Sentence,
        'p' => TextObjectKind::Paragraph,
        '(' | ')' | 'b' => TextObjectKind::Bracket { open: '(' },
        '[' | ']' => TextObjectKind::Bracket { open: '[' },
        '{' | '}' | 'B' => TextObjectKind::Bracket { open: '{' },
        '<' | '>' => TextObjectKind::Bracket { open: '<' },
        't' => TextObjectKind::Tag,
        q @ ('"' | '\'' | '`') => TextObjectKind::Quote { quote: q },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::keymap::{NotationContext, parse_keys};

    fn parse(notation: &str) -> Vec<ParseStep> {
        parse_in(notation, ParseContext::default())
    }

    fn parse_in(notation: &str, context: ParseContext) -> Vec<ParseStep> {
        let mut parser = NormalParser::default();
        parse_keys(notation, NotationContext::default())
            .expect("valid notation")
            .into_iter()
            .map(|key| parser.feed(key, context))
            .collect()
    }

    fn last(notation: &str) -> ParseStep {
        parse(notation).last().copied().expect("at least one key")
    }

    fn op(operator: Operator, count: Option<usize>, target: Target) -> ParseStep {
        ParseStep::Complete(NormalCommand::Operator {
            operator,
            register: None,
            count: count.and_then(Count::new),
            target,
            force: None,
        })
    }

    #[test]
    fn counts_multiply_across_the_operator() {
        // `:help operator`: "2d3w" deletes six words.
        assert_eq!(
            last("2d3w"),
            op(
                Operator::Delete,
                Some(6),
                Target::Motion(Motion::WordForward { big: false })
            )
        );
        assert_eq!(
            last("d3w"),
            op(
                Operator::Delete,
                Some(3),
                Target::Motion(Motion::WordForward { big: false })
            )
        );
        assert_eq!(last("10dd"), op(Operator::Delete, Some(10), Target::Lines));
    }

    #[test]
    fn zero_is_a_motion_unless_it_extends_a_count() {
        assert_eq!(
            last("0"),
            ParseStep::Complete(NormalCommand::Motion {
                motion: Motion::LineStart,
                count: None
            })
        );
        assert_eq!(
            last("10j"),
            ParseStep::Complete(NormalCommand::Motion {
                motion: Motion::Down,
                count: Count::new(10)
            })
        );
    }

    #[test]
    fn doubled_operators_act_on_lines() {
        for keys in [
            "dd", "cc", "yy", ">>", "<<", "==", "g~~", "g~g~", "guu", "gugu", "gUU", "gUgU", "g??",
            "g?g?", "gqq", "gqgq", "gww", "gwgw",
        ] {
            let step = last(keys);
            assert!(
                matches!(
                    step,
                    ParseStep::Complete(NormalCommand::Operator {
                        target: Target::Lines,
                        ..
                    })
                ),
                "{keys}: {step:?}"
            );
        }
        assert_eq!(last("dc"), ParseStep::Invalid);
        assert_eq!(last("gugU"), ParseStep::Invalid);
    }

    #[test]
    fn shortcuts_are_operators() {
        assert_eq!(
            last("3x"),
            op(Operator::Delete, Some(3), Target::Motion(Motion::Right))
        );
        assert_eq!(
            last("D"),
            op(Operator::Delete, None, Target::Motion(Motion::LineEnd))
        );
        assert_eq!(last("S"), op(Operator::Change, None, Target::Lines));
        assert_eq!(last("Y"), op(Operator::Yank, None, Target::Lines));
    }

    #[test]
    fn registers_text_objects_and_forced_motions() {
        let step = last("\"a2yiw");
        assert_eq!(
            step,
            ParseStep::Complete(NormalCommand::Operator {
                operator: Operator::Yank,
                register: RegisterName::from_char('a'),
                count: Count::new(2),
                target: Target::TextObject(TextObject {
                    kind: TextObjectKind::Word { big: false },
                    inner: true
                }),
                force: None,
            })
        );
        let step = last("dvj");
        assert!(matches!(
            step,
            ParseStep::Complete(NormalCommand::Operator {
                force: Some(MotionKind::Exclusive),
                ..
            })
        ));
        assert!(matches!(
            last("d<C-v>j"),
            ParseStep::Complete(NormalCommand::Operator {
                force: Some(MotionKind::Blockwise),
                ..
            })
        ));
        assert_eq!(last("\"!"), ParseStep::Invalid);
    }

    #[test]
    fn showcmd_shows_the_pending_keys_and_escape_cancels() {
        let mut parser = NormalParser::default();
        let context = ParseContext::default();
        for key in ["2", "\"", "a", "d"] {
            parser.feed(KeyInput::char(key.chars().next().unwrap_or(' ')), context);
        }
        assert_eq!(parser.pending_keys(), "2\"ad");
        assert!(parser.operator_pending());
        assert_eq!(
            parser.feed(KeyInput::key(Key::Esc), context),
            ParseStep::Cancelled
        );
        assert_eq!(parser.pending_keys(), "");
    }

    #[test]
    fn find_and_mark_take_an_argument() {
        assert_eq!(
            last("dt)"),
            op(
                Operator::Delete,
                None,
                Target::Motion(Motion::Find {
                    kind: FindKind::TillForward,
                    ch: ')'
                })
            )
        );
        assert_eq!(
            last("'a"),
            ParseStep::Complete(NormalCommand::Motion {
                motion: Motion::Mark {
                    name: 'a',
                    linewise: true
                },
                count: None
            })
        );
        assert_eq!(
            last("r<CR>"),
            ParseStep::Complete(NormalCommand::Action {
                action: Action::ReplaceChar('\n'),
                count: None,
                register: None
            })
        );
    }

    #[test]
    fn visual_mode_applies_operators_at_once() {
        let context = ParseContext {
            visual: Some(VisualKind::Char),
            recording: false,
        };
        let steps = parse_in("d", context);
        assert_eq!(steps, [op(Operator::Delete, None, Target::Selection)]);
        let steps = parse_in("U", context);
        assert_eq!(steps, [op(Operator::Uppercase, None, Target::Selection)]);
        let steps = parse_in("iw", context);
        assert_eq!(
            steps.last(),
            Some(&ParseStep::Complete(NormalCommand::SelectObject {
                object: TextObject {
                    kind: TextObjectKind::Word { big: false },
                    inner: true
                },
                count: None
            }))
        );
        assert_eq!(
            parse_in("<Esc>", context),
            [ParseStep::Complete(NormalCommand::Action {
                action: Action::ExitVisual,
                count: None,
                register: None
            })]
        );
    }

    #[test]
    fn counts_are_capped() {
        let step = last("99999999999j");
        assert_eq!(
            step,
            ParseStep::Complete(NormalCommand::Motion {
                motion: Motion::Down,
                count: Count::new(MAX_COUNT)
            })
        );
    }
}
