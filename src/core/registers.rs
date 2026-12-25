//! Registers (design §6.5, `:help registers`).
//!
//! The core keeps every register's value and applies Vim's rules for which registers a yank
//! or delete writes. The clipboard registers `+` and `*` are reached through effects (D23):
//! writes become [`Effect::SetClipboard`](crate::core::event::Effect::SetClipboard), and a
//! command that reads them waits until the text has arrived (G5). The last text written to
//! them is kept here, so that reads can fall back to it.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A register name (`:help registers`). The expression register `=` does not exist, because
/// vied has no expression language (design §6.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RegisterName {
    /// `"`: the unnamed register, which refers to the register written last.
    Unnamed,
    /// `0` to `9`.
    Numbered(u8),
    /// `a` to `z`; `A` to `Z` append.
    Named {
        /// The lowercase letter.
        letter: char,
        /// `true` for the uppercase name, which appends.
        append: bool,
    },
    /// `-`: the small delete register.
    SmallDelete,
    /// `.`: the last inserted text (read-only).
    LastInserted,
    /// `:`: the last command line (read-only).
    LastCommand,
    /// `%`: the current file name (read-only).
    CurrentFile,
    /// `#`: the alternate file name (read-only).
    AlternateFile,
    /// `/`: the last search pattern (read-only).
    LastSearch,
    /// `_`: the black hole register.
    BlackHole,
    /// `+`: the system clipboard.
    Clipboard,
    /// `*`: the primary selection.
    Selection,
}

impl RegisterName {
    /// Parses a register name.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::registers::RegisterName;
    ///
    /// assert_eq!(
    ///     RegisterName::from_char('A'),
    ///     Some(RegisterName::Named { letter: 'a', append: true })
    /// );
    /// assert_eq!(RegisterName::from_char('='), None);
    /// ```
    #[must_use]
    pub fn from_char(c: char) -> Option<Self> {
        Some(match c {
            '"' => Self::Unnamed,
            '0'..='9' => Self::Numbered(u8::try_from(c.to_digit(10)?).ok()?),
            'a'..='z' => Self::Named {
                letter: c,
                append: false,
            },
            'A'..='Z' => Self::Named {
                letter: c.to_ascii_lowercase(),
                append: true,
            },
            '-' => Self::SmallDelete,
            '.' => Self::LastInserted,
            ':' => Self::LastCommand,
            '%' => Self::CurrentFile,
            '#' => Self::AlternateFile,
            '/' => Self::LastSearch,
            '_' => Self::BlackHole,
            '+' => Self::Clipboard,
            '*' => Self::Selection,
            _ => return None,
        })
    }

    /// Returns the register's character.
    #[must_use]
    pub fn to_char(self) -> char {
        match self {
            Self::Unnamed => '"',
            Self::Numbered(n) => char::from(b'0'.saturating_add(n.min(9))),
            Self::Named { letter, append } => {
                if append {
                    letter.to_ascii_uppercase()
                } else {
                    letter
                }
            }
            Self::SmallDelete => '-',
            Self::LastInserted => '.',
            Self::LastCommand => ':',
            Self::CurrentFile => '%',
            Self::AlternateFile => '#',
            Self::LastSearch => '/',
            Self::BlackHole => '_',
            Self::Clipboard => '+',
            Self::Selection => '*',
        }
    }

    /// Returns `true` for registers a yank or delete may write.
    #[must_use]
    pub fn is_writable(self) -> bool {
        !matches!(
            self,
            Self::LastInserted
                | Self::LastCommand
                | Self::CurrentFile
                | Self::AlternateFile
                | Self::LastSearch
        )
    }

    /// Returns `true` for registers `q` may record into: `0`-`9`, `a`-`z`, `A`-`Z`, and `"`.
    #[must_use]
    pub fn is_recordable(self) -> bool {
        matches!(self, Self::Unnamed | Self::Numbered(_) | Self::Named { .. })
    }

    /// Returns `true` for `+` and `*`.
    #[must_use]
    pub fn is_clipboard(self) -> bool {
        matches!(self, Self::Clipboard | Self::Selection)
    }
}

impl fmt::Display for RegisterName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "\"{}", self.to_char())
    }
}

/// How a register's text is put (`:help linewise-register`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RegisterKind {
    /// Characterwise: put inside a line.
    #[default]
    Charwise,
    /// Linewise: put as whole lines.
    Linewise,
    /// Blockwise: put as a block of the given display width.
    Blockwise {
        /// The block's width in display columns.
        width: usize,
    },
}

/// A register's value: its lines and how they are put.
///
/// The lines carry no line breaks. A characterwise value of `"a\nb"` has the lines `a` and
/// `b`; a linewise value of one line has that line only.
#[derive(Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct RegisterValue {
    lines: Vec<String>,
    kind: RegisterKind,
    /// The text came from a buffer on the persistence skip list, so it is never persisted
    /// (G26).
    sensitive: bool,
}

impl fmt::Debug for RegisterValue {
    /// Shows the shape only: register contents never go into logs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegisterValue")
            .field("lines", &self.lines.len())
            .field("kind", &self.kind)
            .field("sensitive", &self.sensitive)
            .finish()
    }
}

impl RegisterValue {
    /// Creates a value from lines.
    #[must_use]
    pub fn new(lines: Vec<String>, kind: RegisterKind) -> Self {
        let lines = if lines.is_empty() {
            vec![String::new()]
        } else {
            lines
        };
        Self {
            lines,
            kind,
            sensitive: false,
        }
    }

    /// Creates a characterwise value from text; line breaks split it into lines.
    #[must_use]
    pub fn charwise(text: &str) -> Self {
        Self::new(
            text.split('\n').map(str::to_string).collect(),
            RegisterKind::Charwise,
        )
    }

    /// Creates a linewise value from text; a final line break is ignored.
    #[must_use]
    pub fn linewise(text: &str) -> Self {
        let text = text.strip_suffix('\n').unwrap_or(text);
        Self::new(
            text.split('\n').map(str::to_string).collect(),
            RegisterKind::Linewise,
        )
    }

    /// Marks the value as coming from a buffer on the persistence skip list (G26).
    #[must_use]
    pub fn with_sensitive(mut self, sensitive: bool) -> Self {
        self.sensitive = sensitive;
        self
    }

    /// Returns the lines.
    #[must_use]
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// Returns how the value is put.
    #[must_use]
    pub fn kind(&self) -> RegisterKind {
        self.kind
    }

    /// Returns `true` if the text came from a buffer on the persistence skip list.
    #[must_use]
    pub fn is_sensitive(&self) -> bool {
        self.sensitive
    }

    /// Returns the text as Vim's `getreg()` does: lines joined with line breaks, with a final
    /// line break for linewise values.
    #[must_use]
    pub fn text(&self) -> String {
        let mut text = self.lines.join("\n");
        if self.kind == RegisterKind::Linewise {
            text.push('\n');
        }
        text
    }

    /// Appends `other`, as an uppercase register name does (`:help quote_alpha`): a linewise
    /// value makes the result linewise; a characterwise result joins the last old line with
    /// the first new one; otherwise the new lines follow.
    pub fn append(&mut self, other: RegisterValue) {
        if other.kind == RegisterKind::Linewise {
            self.kind = RegisterKind::Linewise;
        }
        self.sensitive |= other.sensitive;
        let mut new_lines = other.lines.into_iter();
        if self.kind == RegisterKind::Charwise
            && let (Some(last), Some(first)) = (self.lines.last_mut(), new_lines.next())
        {
            last.push_str(&first);
        }
        self.lines.extend(new_lines);
        if let RegisterKind::Blockwise { width } = self.kind {
            let widest = self
                .lines
                .iter()
                .map(|l| crate::core::text::visible_width(l))
                .max()
                .unwrap_or(0);
            self.kind = RegisterKind::Blockwise {
                width: width.max(widest),
            };
        }
    }
}

/// Why a register write deleted text, which decides the registers used (`:help quote1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WriteReason {
    /// A yank.
    Yank,
    /// A delete or change. `multiline` is set for linewise and multi-line deletes and for the
    /// motions that always use register 1 (`%`, `(`, `)`, `` ` ``, `/`, `?`, `n`, `N`, `{`,
    /// `}`).
    Delete {
        /// Register 1 and the shifting numbered registers are used.
        uses_register_one: bool,
    },
}

/// Which registers the `clipboard` option routes unnamed operations to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ClipboardOption {
    /// The default: no routing.
    #[default]
    None,
    /// `unnamed`: the `*` register.
    Unnamed,
    /// `unnamedplus`: the `+` register.
    UnnamedPlus,
}

/// Every register's value.
///
/// # Examples
///
/// ```
/// use vied::core::registers::{RegisterName, RegisterValue, Registers, WriteReason};
///
/// let mut registers = Registers::default();
/// registers.write(None, RegisterValue::linewise("one\n"), WriteReason::Yank);
/// registers.write(
///     None,
///     RegisterValue::linewise("two\n"),
///     WriteReason::Delete { uses_register_one: true },
/// );
/// assert_eq!(registers.get(RegisterName::Numbered(0)).map(|v| v.text()), Some("one\n".into()));
/// assert_eq!(registers.get(RegisterName::Unnamed).map(|v| v.text()), Some("two\n".into()));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Registers {
    named: [Option<RegisterValue>; 26],
    numbered: [Option<RegisterValue>; 10],
    small_delete: Option<RegisterValue>,
    clipboard: Option<RegisterValue>,
    selection: Option<RegisterValue>,
    last_inserted: Option<RegisterValue>,
    last_command: Option<RegisterValue>,
    last_search: Option<String>,
    current_file: Option<String>,
    alternate_file: Option<String>,
    /// The register the unnamed register refers to (Vim's `y_previous`).
    previous: Option<RegisterName>,
}

impl Registers {
    /// Returns a register's value. The unnamed register returns the register written last.
    #[must_use]
    pub fn get(&self, name: RegisterName) -> Option<RegisterValue> {
        match name {
            RegisterName::Unnamed => self.get(self.previous.unwrap_or(RegisterName::Numbered(0))),
            RegisterName::Numbered(n) => self.numbered.get(usize::from(n))?.clone(),
            RegisterName::Named { letter, .. } => self.named.get(letter_index(letter)?)?.clone(),
            RegisterName::SmallDelete => self.small_delete.clone(),
            RegisterName::Clipboard => self.clipboard.clone(),
            RegisterName::Selection => self.selection.clone(),
            RegisterName::LastInserted => self.last_inserted.clone(),
            RegisterName::LastCommand => self.last_command.clone(),
            RegisterName::LastSearch => self.last_search.as_deref().map(RegisterValue::charwise),
            RegisterName::CurrentFile => self.current_file.as_deref().map(RegisterValue::charwise),
            RegisterName::AlternateFile => {
                self.alternate_file.as_deref().map(RegisterValue::charwise)
            }
            RegisterName::BlackHole => None,
        }
    }

    /// Returns `true` if a register holds text from a buffer on the persistence skip list
    /// (G26). The unnamed register answers for the register it refers to.
    #[must_use]
    pub fn is_sensitive(&self, name: RegisterName) -> bool {
        let slot = match name {
            RegisterName::Unnamed => return self.is_sensitive(self.unnamed_target()),
            RegisterName::Numbered(n) => self.numbered.get(usize::from(n)).and_then(Option::as_ref),
            RegisterName::Named { letter, .. } => letter_index(letter)
                .and_then(|i| self.named.get(i))
                .and_then(Option::as_ref),
            RegisterName::SmallDelete => self.small_delete.as_ref(),
            RegisterName::Clipboard => self.clipboard.as_ref(),
            RegisterName::Selection => self.selection.as_ref(),
            RegisterName::LastInserted => self.last_inserted.as_ref(),
            RegisterName::LastCommand => self.last_command.as_ref(),
            RegisterName::LastSearch
            | RegisterName::CurrentFile
            | RegisterName::AlternateFile
            | RegisterName::BlackHole => None,
        };
        slot.is_some_and(RegisterValue::is_sensitive)
    }

    /// Puts a register kept by an earlier session (design §18) into its slot if the slot is
    /// empty: `a`–`z`, `0`–`9`, or `-`. Returns `false`, storing nothing, for a slot that holds
    /// a value already or another register.
    pub fn restore(&mut self, name: RegisterName, value: RegisterValue) -> bool {
        let slot = match name {
            RegisterName::Numbered(n) => self.numbered.get_mut(usize::from(n)),
            RegisterName::Named {
                letter,
                append: false,
            } => letter_index(letter).and_then(|i| self.named.get_mut(i)),
            RegisterName::SmallDelete => Some(&mut self.small_delete),
            _ => None,
        };
        match slot {
            Some(slot @ None) => {
                *slot = Some(value);
                true
            }
            _ => false,
        }
    }

    /// Returns the register the unnamed register refers to.
    #[must_use]
    pub fn unnamed_target(&self) -> RegisterName {
        self.previous.unwrap_or(RegisterName::Numbered(0))
    }

    /// Stores yanked or deleted text following Vim's rules (`:help quote_number`), and
    /// returns the clipboard register written, if any, for the caller to send to the system
    /// clipboard.
    ///
    /// `name` is the register given with `"x`, already resolved for the `clipboard` option.
    /// A read-only name stores nothing.
    pub fn write(
        &mut self,
        name: Option<RegisterName>,
        value: RegisterValue,
        reason: WriteReason,
    ) -> Option<RegisterName> {
        let name = match name {
            Some(RegisterName::Unnamed) => None,
            other => other,
        };
        if name == Some(RegisterName::BlackHole) {
            return None;
        }
        if name.is_some_and(|n| !n.is_writable()) {
            return None;
        }
        let mut clipboard = None;
        match reason {
            WriteReason::Yank => match name {
                None => {
                    self.numbered[0] = Some(value);
                    self.previous = Some(RegisterName::Numbered(0));
                }
                Some(name) => {
                    if self.store(name, value) {
                        clipboard = Some(name);
                    }
                }
            },
            WriteReason::Delete { uses_register_one } => {
                let mut appended = false;
                if let Some(name) = name {
                    appended = matches!(name, RegisterName::Named { append: true, .. });
                    if self.store(name, value.clone()) {
                        clipboard = Some(name);
                    }
                }
                if uses_register_one {
                    self.numbered.rotate_right(1);
                    // Register 0 is not part of the shift; put it back.
                    self.numbered.swap(0, 1);
                    self.numbered[1] = Some(value.clone());
                    if !appended {
                        self.previous = Some(RegisterName::Numbered(1));
                    }
                }
                let to_small = name.is_none_or(RegisterName::is_clipboard)
                    && value.kind() != RegisterKind::Linewise
                    && value.lines().len() == 1;
                if to_small {
                    self.small_delete = Some(value);
                    if name.is_none() {
                        self.previous = Some(RegisterName::SmallDelete);
                    }
                }
            }
        }
        clipboard
    }

    /// Stores `value` in one register, appending for uppercase names. Returns `true` if the
    /// register is a clipboard register.
    fn store(&mut self, name: RegisterName, value: RegisterValue) -> bool {
        self.previous = Some(match name {
            RegisterName::Named { letter, .. } => RegisterName::Named {
                letter,
                append: false,
            },
            other => other,
        });
        match name {
            RegisterName::Named { letter, append } => {
                if let Some(slot) = letter_index(letter).and_then(|i| self.named.get_mut(i)) {
                    match slot {
                        Some(existing) if append => existing.append(value),
                        _ => *slot = Some(value),
                    }
                }
                false
            }
            RegisterName::Numbered(n) => {
                if let Some(slot) = self.numbered.get_mut(usize::from(n)) {
                    *slot = Some(value);
                }
                false
            }
            RegisterName::SmallDelete => {
                self.small_delete = Some(value);
                false
            }
            RegisterName::Clipboard => {
                self.clipboard = Some(value);
                true
            }
            RegisterName::Selection => {
                self.selection = Some(value);
                true
            }
            RegisterName::Unnamed
            | RegisterName::BlackHole
            | RegisterName::LastInserted
            | RegisterName::LastCommand
            | RegisterName::CurrentFile
            | RegisterName::AlternateFile
            | RegisterName::LastSearch => false,
        }
    }

    /// Records keys typed while recording a macro into `name` (`:help q`); uppercase names
    /// append. The unnamed register is not changed, as in Vim. `sensitive` marks keys typed
    /// in a buffer on the persistence skip list (G26).
    pub fn set_recording(&mut self, name: RegisterName, text: &str, sensitive: bool) {
        let previous = self.previous;
        let value = RegisterValue::charwise(text).with_sensitive(sensitive);
        match name {
            RegisterName::Unnamed => {
                self.numbered[0] = Some(value);
            }
            other => {
                self.store(other, value);
            }
        }
        self.previous = previous;
    }

    /// Stores text received from the system clipboard in `+` or `*`.
    pub fn set_clipboard(&mut self, name: RegisterName, value: RegisterValue) {
        match name {
            RegisterName::Clipboard => self.clipboard = Some(value),
            RegisterName::Selection => self.selection = Some(value),
            _ => {}
        }
    }

    /// Sets the last inserted text (`".`). `sensitive` marks text typed in a buffer on the
    /// persistence skip list (G26).
    pub fn set_last_inserted(&mut self, text: &str, sensitive: bool) {
        self.last_inserted = Some(RegisterValue::charwise(text).with_sensitive(sensitive));
    }

    /// Sets the last command line (`":`). `sensitive` marks a command entered in a buffer on
    /// the persistence skip list (G26).
    pub fn set_last_command(&mut self, text: &str, sensitive: bool) {
        self.last_command = Some(RegisterValue::charwise(text).with_sensitive(sensitive));
    }

    /// Sets the last search pattern (`"/`).
    pub fn set_last_search(&mut self, text: String) {
        self.last_search = Some(text);
    }

    /// Sets the current and alternate file names (`"%` and `"#`).
    pub fn set_file_names(&mut self, current: Option<String>, alternate: Option<String>) {
        self.current_file = current;
        self.alternate_file = alternate;
    }
}

fn letter_index(letter: char) -> Option<usize> {
    letter
        .is_ascii_lowercase()
        .then(|| usize::from(u8::try_from(letter).unwrap_or(b'a') - b'a'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(registers: &Registers, c: char) -> Option<String> {
        RegisterName::from_char(c)
            .and_then(|name| registers.get(name))
            .map(|v| v.text())
    }

    fn delete(registers: &mut Registers, name: Option<char>, value: RegisterValue) {
        let one = value.kind() == RegisterKind::Linewise || value.lines().len() > 1;
        registers.write(
            name.and_then(RegisterName::from_char),
            value,
            WriteReason::Delete {
                uses_register_one: one,
            },
        );
    }

    #[test]
    fn names_round_trip() {
        for c in "\"0123456789azAZ-.:%#/_+*".chars() {
            let name = RegisterName::from_char(c).expect("valid name");
            assert_eq!(name.to_char(), c);
        }
        assert_eq!(RegisterName::from_char('='), None);
        assert_eq!(RegisterName::from_char('!'), None);
    }

    /// `:help quote_number`: yanks go to "0; deletes of a line or more shift "1-"9; smaller
    /// deletes go to "-.
    #[test]
    fn numbered_registers_shift_on_line_deletes() {
        let mut r = Registers::default();
        r.write(None, RegisterValue::charwise("yanked"), WriteReason::Yank);
        for i in 1..=10 {
            delete(&mut r, None, RegisterValue::linewise(&format!("line {i}")));
        }
        assert_eq!(text(&r, '0').as_deref(), Some("yanked"));
        assert_eq!(text(&r, '1').as_deref(), Some("line 10\n"));
        assert_eq!(text(&r, '9').as_deref(), Some("line 2\n"));
        delete(&mut r, None, RegisterValue::charwise("word"));
        assert_eq!(text(&r, '-').as_deref(), Some("word"));
        assert_eq!(text(&r, '"').as_deref(), Some("word"));
        assert_eq!(text(&r, '1').as_deref(), Some("line 10\n"));
    }

    #[test]
    fn named_registers_append_with_uppercase() {
        let mut r = Registers::default();
        r.write(
            RegisterName::from_char('a'),
            RegisterValue::charwise("one"),
            WriteReason::Yank,
        );
        r.write(
            RegisterName::from_char('A'),
            RegisterValue::charwise("two"),
            WriteReason::Yank,
        );
        assert_eq!(text(&r, 'a').as_deref(), Some("onetwo"));
        r.write(
            RegisterName::from_char('A'),
            RegisterValue::linewise("three"),
            WriteReason::Yank,
        );
        assert_eq!(text(&r, 'a').as_deref(), Some("onetwo\nthree\n"));
        assert_eq!(text(&r, '"').as_deref(), Some("onetwo\nthree\n"));
        // A yank into a named register leaves "0 alone.
        assert_eq!(text(&r, '0'), None);
    }

    #[test]
    fn the_black_hole_and_read_only_registers_store_nothing() {
        let mut r = Registers::default();
        r.write(None, RegisterValue::charwise("keep"), WriteReason::Yank);
        delete(&mut r, Some('_'), RegisterValue::linewise("gone"));
        r.write(
            RegisterName::from_char('.'),
            RegisterValue::charwise("x"),
            WriteReason::Yank,
        );
        assert_eq!(text(&r, '"').as_deref(), Some("keep"));
        assert_eq!(text(&r, '1'), None);
    }

    #[test]
    fn a_named_multiline_delete_also_fills_register_one() {
        let mut r = Registers::default();
        delete(&mut r, Some('a'), RegisterValue::linewise("x"));
        assert_eq!(text(&r, 'a').as_deref(), Some("x\n"));
        assert_eq!(text(&r, '1').as_deref(), Some("x\n"));
        assert_eq!(r.unnamed_target(), RegisterName::Numbered(1));
    }

    #[test]
    fn clipboard_writes_are_reported() {
        let mut r = Registers::default();
        let written = r.write(
            RegisterName::from_char('+'),
            RegisterValue::charwise("clip"),
            WriteReason::Yank,
        );
        assert_eq!(written, Some(RegisterName::Clipboard));
        assert_eq!(text(&r, '+').as_deref(), Some("clip"));
    }

    #[test]
    fn recording_leaves_the_unnamed_register() {
        let mut r = Registers::default();
        r.write(None, RegisterValue::charwise("y"), WriteReason::Yank);
        r.set_recording(RegisterName::from_char('q').expect("q"), "dd", false);
        assert_eq!(text(&r, 'q').as_deref(), Some("dd"));
        assert_eq!(text(&r, '"').as_deref(), Some("y"));
    }

    #[test]
    fn debug_output_hides_contents() {
        let value = RegisterValue::charwise("secret");
        assert!(!format!("{value:?}").contains("secret"));
    }
}
