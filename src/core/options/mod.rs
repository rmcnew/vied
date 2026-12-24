//! Options (design §6.7, D27).
//!
//! Options are typed, validated, and scoped as in Vim. The table in this module is the single
//! source of each option's name, short name, type, scope, default, and description: `:set`,
//! configuration, completion, and help all read it, so they cannot disagree.
//!
//! Defaults follow Vim, with the modernized values that design §6.7 lists, `hidden` on and
//! `history=10000` as in Neovim (G1, G2).

use std::collections::BTreeMap;
use std::fmt;

use contracts::requires;

pub mod set;

/// The type of an option's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptionKind {
    /// On or off (`:set number`, `:set nonumber`).
    Bool,
    /// A number (`:set tabstop=4`).
    Number,
    /// A string (`:set signcolumn=yes`).
    String,
    /// A comma-separated list (`:set backspace=indent,eol,start`).
    StringList,
    /// A string of single-character flags (`:set mouse=nvi`).
    FlagList,
}

impl fmt::Display for OptionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            OptionKind::Bool => "boolean",
            OptionKind::Number => "number",
            OptionKind::String => "string",
            OptionKind::StringList => "comma-separated list",
            OptionKind::FlagList => "list of flags",
        })
    }
}

/// Where an option's value lives (`:help option-summary`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptionScope {
    /// One value for the whole editor.
    Global,
    /// Each window has its own value.
    Window,
    /// Each buffer has its own value.
    Buffer,
    /// A global value that a buffer may override (`:help global-local`).
    GlobalBuffer,
    /// A global value that a window may override.
    GlobalWindow,
}

/// The value of an option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OptionValue {
    /// A boolean option's value.
    Bool(bool),
    /// A number option's value.
    Number(i64),
    /// A string option's value.
    String(String),
    /// A comma-separated list option's items.
    StringList(Vec<String>),
    /// A flag-list option's flags.
    FlagList(String),
}

impl OptionValue {
    /// Returns the value's type.
    #[must_use]
    pub fn kind(&self) -> OptionKind {
        match self {
            OptionValue::Bool(_) => OptionKind::Bool,
            OptionValue::Number(_) => OptionKind::Number,
            OptionValue::String(_) => OptionKind::String,
            OptionValue::StringList(_) => OptionKind::StringList,
            OptionValue::FlagList(_) => OptionKind::FlagList,
        }
    }
}

impl fmt::Display for OptionValue {
    /// Shows the value in Vim's `:set` syntax (`on` and `off` for booleans).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OptionValue::Bool(true) => f.write_str("on"),
            OptionValue::Bool(false) => f.write_str("off"),
            OptionValue::Number(n) => n.fmt(f),
            OptionValue::String(s) | OptionValue::FlagList(s) => f.write_str(s),
            OptionValue::StringList(items) => f.write_str(&items.join(",")),
        }
    }
}

/// A value as written in a configuration file or on the command line, before validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawOptionValue {
    /// `true` or `false`.
    Bool(bool),
    /// An integer.
    Integer(i64),
    /// A string, in Vim's value syntax for list options (`"indent,eol,start"`).
    String(String),
    /// A list of strings, for list options.
    List(Vec<String>),
}

/// An error in an option name or value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OptionError {
    /// No option has this name.
    #[error("E518: Unknown option: {name}")]
    Unknown {
        /// The name as given.
        name: String,
    },
    /// The value has the wrong type for the option.
    #[error("E474: Invalid argument: {name} needs a {expected} value")]
    WrongType {
        /// The option's full name.
        name: &'static str,
        /// The type the option needs.
        expected: OptionKind,
    },
    /// The value has the right type but is not allowed.
    #[error("E474: Invalid argument: {name}={value} ({reason})")]
    Invalid {
        /// The option's full name.
        name: &'static str,
        /// The rejected value.
        value: String,
        /// Why it is rejected.
        reason: String,
    },
}

/// How a value is checked beyond its type.
#[derive(Debug, Clone, Copy)]
enum Rule {
    /// Any value of the right type.
    Any,
    /// A number within an inclusive range.
    Range(i64, i64),
    /// One of a fixed set of strings.
    OneOf(&'static [&'static str]),
    /// List items from a fixed set; an item may carry a `:value` suffix (`algorithm:histogram`).
    Items(&'static [&'static str]),
    /// Flags from a fixed set of characters.
    Flags(&'static str),
    /// List items of the form `key:value` with a key from a fixed set (`listchars`).
    KeyedItems(&'static [&'static str]),
    /// List items of the form `x:y` with single characters (`matchpairs`).
    CharPairs,
    /// The items of 'diffopt' (`crate::core::diff::DiffOptions::parse`).
    DiffOpt,
}

/// A default value, as written in the table.
#[derive(Debug, Clone, Copy)]
enum DefaultValue {
    Bool(bool),
    Number(i64),
    Str(&'static str),
}

/// The definition of one option.
#[derive(Debug, Clone, Copy)]
pub struct OptionDef {
    name: &'static str,
    short: Option<&'static str>,
    kind: OptionKind,
    scope: OptionScope,
    default: DefaultValue,
    rule: Rule,
    description: &'static str,
}

impl OptionDef {
    /// Returns the full name (`tabstop`).
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Returns the short name (`ts`), if there is one.
    #[must_use]
    pub fn short_name(&self) -> Option<&'static str> {
        self.short
    }

    /// Returns the value type.
    #[must_use]
    pub fn kind(&self) -> OptionKind {
        self.kind
    }

    /// Returns the scope.
    #[must_use]
    pub fn scope(&self) -> OptionScope {
        self.scope
    }

    /// Returns a one-line description.
    #[must_use]
    pub fn description(&self) -> &'static str {
        self.description
    }

    /// Returns the values the option takes from a fixed set, or the keys of its `key:value`
    /// items; empty if its values are not from a fixed set.
    #[must_use]
    pub fn values(&self) -> &'static [&'static str] {
        match self.rule {
            Rule::OneOf(values) | Rule::Items(values) | Rule::KeyedItems(values) => values,
            Rule::DiffOpt => crate::core::diff::ITEMS,
            Rule::Any | Rule::Range(..) | Rule::Flags(_) | Rule::CharPairs => &[],
        }
    }

    /// Returns the default value.
    #[must_use]
    pub fn default_value(&self) -> OptionValue {
        match self.default {
            DefaultValue::Bool(b) => OptionValue::Bool(b),
            DefaultValue::Number(n) => OptionValue::Number(n),
            DefaultValue::Str(s) => match self.kind {
                OptionKind::StringList => OptionValue::StringList(split_list(s)),
                OptionKind::FlagList => OptionValue::FlagList(s.to_string()),
                _ => OptionValue::String(s.to_string()),
            },
        }
    }

    /// Converts and validates a raw value.
    ///
    /// # Errors
    ///
    /// Returns [`OptionError::WrongType`] if the value has the wrong type and
    /// [`OptionError::Invalid`] if the option does not allow it.
    pub fn validate(&self, raw: RawOptionValue) -> Result<OptionValue, OptionError> {
        let wrong_type = || OptionError::WrongType {
            name: self.name,
            expected: self.kind,
        };
        let value = match (self.kind, raw) {
            (OptionKind::Bool, RawOptionValue::Bool(b)) => OptionValue::Bool(b),
            (OptionKind::Number, RawOptionValue::Integer(n)) => OptionValue::Number(n),
            (OptionKind::String, RawOptionValue::String(s)) => OptionValue::String(s),
            (OptionKind::StringList, RawOptionValue::String(s)) => {
                OptionValue::StringList(split_list(&s))
            }
            (OptionKind::StringList, RawOptionValue::List(items)) => OptionValue::StringList(items),
            (OptionKind::FlagList, RawOptionValue::String(s)) => OptionValue::FlagList(s),
            _ => return Err(wrong_type()),
        };
        self.check(&value)?;
        Ok(value)
    }

    fn check(&self, value: &OptionValue) -> Result<(), OptionError> {
        let invalid = |reason: String| OptionError::Invalid {
            name: self.name,
            value: value.to_string(),
            reason,
        };
        match (self.rule, value) {
            (Rule::Any, _) => Ok(()),
            (Rule::Range(low, high), OptionValue::Number(n)) => {
                if (low..=high).contains(n) {
                    Ok(())
                } else {
                    Err(invalid(format!("must be between {low} and {high}")))
                }
            }
            (Rule::OneOf(allowed), OptionValue::String(s)) => {
                if allowed.contains(&s.as_str()) {
                    Ok(())
                } else {
                    Err(invalid(format!("must be one of {}", allowed.join(", "))))
                }
            }
            (Rule::Items(allowed), OptionValue::StringList(items)) => {
                match items.iter().find(|item| {
                    let key = item.split(':').next().unwrap_or(item);
                    !allowed.contains(&key)
                }) {
                    Some(bad) => Err(invalid(format!("unknown item `{bad}`"))),
                    None => Ok(()),
                }
            }
            (Rule::KeyedItems(allowed), OptionValue::StringList(items)) => {
                if let Some(bad) = items.iter().find(|item| {
                    item.split_once(':')
                        .is_none_or(|(key, _)| !allowed.contains(&key))
                }) {
                    return Err(invalid(format!("unknown item `{bad}`")));
                }
                match items.iter().find(|item| {
                    item.split_once(':')
                        .is_some_and(|(key, value)| !list_chars_fit(key, value))
                }) {
                    Some(bad) => Err(invalid(format!("wrong number of characters in `{bad}`"))),
                    None => Ok(()),
                }
            }
            (Rule::CharPairs, OptionValue::StringList(items)) => {
                match items.iter().find(|item| {
                    let chars: Vec<char> = item.chars().collect();
                    !(chars.len() == 3 && chars.get(1) == Some(&':'))
                }) {
                    Some(bad) => Err(invalid(format!("`{bad}` is not a pair like `(:)`"))),
                    None => Ok(()),
                }
            }
            (Rule::DiffOpt, OptionValue::StringList(items)) => {
                crate::core::diff::DiffOptions::parse(items)
                    .map(|_| ())
                    .map_err(|err| invalid(format!("{}: {}", err.item, err.reason)))
            }
            (Rule::Flags(allowed), OptionValue::FlagList(flags)) => {
                match flags.chars().find(|c| !allowed.contains(*c)) {
                    Some(bad) => Err(invalid(format!("unknown flag `{bad}`"))),
                    None => Ok(()),
                }
            }
            // A rule that does not apply to the value's type accepts it; the type itself was
            // checked when the value was converted.
            _ => Ok(()),
        }
    }
}

/// Returns `true` if `value` holds as many characters as the 'listchars' item `key` takes,
/// each a printable one that fills one column (`:help 'listchars'`): two or three for `tab`,
/// one or more for `multispace` and `leadmultispace`, one for the others.
fn list_chars_fit(key: &str, value: &str) -> bool {
    let printable =
        |c: char| !c.is_control() && unicode_width::UnicodeWidthChar::width(c) == Some(1);
    let count = value.chars().count();
    let counted = match key {
        "tab" => count == 2 || count == 3,
        "multispace" | "leadmultispace" => count >= 1,
        _ => count == 1,
    };
    counted && value.chars().all(printable)
}

/// Splits a comma-separated option value; an empty string is an empty list.
fn split_list(value: &str) -> Vec<String> {
    if value.is_empty() {
        Vec::new()
    } else {
        value.split(',').map(str::to_string).collect()
    }
}

macro_rules! options {
    ($(
        $id:ident {
            name: $name:literal,
            short: $short:expr,
            kind: $kind:ident,
            scope: $scope:ident,
            default: $default:expr,
            rule: $rule:expr,
            description: $description:literal $(,)?
        }
    ),* $(,)?) => {
        /// Identifies an option.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum OptionId {
            $(
                #[doc = $description]
                $id,
            )*
        }

        impl OptionId {
            /// Every option, in table order.
            pub const ALL: &'static [OptionId] = &[$(OptionId::$id),*];

            /// Returns the option's definition.
            #[must_use]
            pub fn def(self) -> &'static OptionDef {
                match self {
                    $(
                        OptionId::$id => &OptionDef {
                            name: $name,
                            short: $short,
                            kind: OptionKind::$kind,
                            scope: OptionScope::$scope,
                            default: $default,
                            rule: $rule,
                            description: $description,
                        },
                    )*
                }
            }
        }
    };
}

options! {
    AutoIndent { name: "autoindent", short: Some("ai"), kind: Bool, scope: Buffer,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Copy indent from the current line when starting a new line." },
    AutoRead { name: "autoread", short: Some("ar"), kind: Bool, scope: GlobalBuffer,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Reload a file changed outside vied when the buffer is unmodified." },
    Backspace { name: "backspace", short: Some("bs"), kind: StringList, scope: Global,
        default: DefaultValue::Str("indent,eol,start"),
        rule: Rule::Items(&["indent", "eol", "start", "nostop"]),
        description: "What backspace may delete in Insert mode." },
    Binary { name: "binary", short: Some("bin"), kind: Bool, scope: Buffer,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Edit the file byte for byte." },
    Clipboard { name: "clipboard", short: Some("cb"), kind: StringList, scope: Global,
        default: DefaultValue::Str(""), rule: Rule::Items(&["unnamed", "unnamedplus"]),
        description: "Use the system clipboard for the unnamed register." },
    CommentString { name: "commentstring", short: Some("cms"), kind: String, scope: Buffer,
        default: DefaultValue::Str("/* %s */"), rule: Rule::Any,
        description: "Template for a comment; %s stands for the text." },
    CursorBind { name: "cursorbind", short: Some("crb"), kind: Bool, scope: Window,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Move the cursor in step with the other windows that have it set." },
    CursorLine { name: "cursorline", short: Some("cul"), kind: Bool, scope: Window,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Highlight the line of the cursor." },
    DiagnosticText { name: "diagnostictext", short: Some("dgt"), kind: Bool, scope: Window,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Show the first diagnostic of a line after its text." },
    Diff { name: "diff", short: None, kind: Bool, scope: Window,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "The window is in diff mode: its buffer is compared with the others'." },
    DiffOpt { name: "diffopt", short: Some("dip"), kind: StringList, scope: Global,
        default: DefaultValue::Str("internal,filler,closeoff,algorithm:histogram"),
        rule: Rule::DiffOpt,
        description: "Options for diff mode." },
    Display { name: "display", short: Some("dy"), kind: StringList, scope: Global,
        default: DefaultValue::Str(""), rule: Rule::Items(&["lastline", "truncate", "uhex"]),
        description: "How lines that do not fit are displayed." },
    EndOfLine { name: "endofline", short: Some("eol"), kind: Bool, scope: Buffer,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "The file ends with a line break." },
    EqualAlways { name: "equalalways", short: Some("ea"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Make all windows the same size after splitting or closing one." },
    EqualPrg { name: "equalprg", short: Some("ep"), kind: String, scope: GlobalBuffer,
        default: DefaultValue::Str(""), rule: Rule::Any,
        description: "External program that = filters lines through; empty uses the built-in." },
    ExpandTab { name: "expandtab", short: Some("et"), kind: Bool, scope: Buffer,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Insert spaces instead of tabs." },
    FileEncoding { name: "fileencoding", short: Some("fenc"), kind: String, scope: Buffer,
        default: DefaultValue::Str(""), rule: Rule::Any,
        description: "The encoding of the file." },
    FileFormat { name: "fileformat", short: Some("ff"), kind: String, scope: Buffer,
        default: DefaultValue::Str("unix"), rule: Rule::OneOf(&["unix", "dos", "mac"]),
        description: "The line ending of the file." },
    FileFormats { name: "fileformats", short: Some("ffs"), kind: StringList, scope: Global,
        default: DefaultValue::Str("unix,dos"), rule: Rule::Items(&["unix", "dos", "mac"]),
        description: "Line endings to try when reading a file." },
    FixEndOfLine { name: "fixendofline", short: Some("fixeol"), kind: Bool, scope: Buffer,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Add a final line break when writing." },
    FormatPrg { name: "formatprg", short: Some("fp"), kind: String, scope: GlobalBuffer,
        default: DefaultValue::Str(""), rule: Rule::Any,
        description: "External program that gq filters lines through; empty uses the built-in." },
    GDefault { name: "gdefault", short: Some("gd"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Make :s replace every match on a line; the g flag then replaces one." },
    GrepPrg { name: "grepprg", short: Some("gp"), kind: String, scope: Global,
        default: DefaultValue::Str("rg --vimgrep --smart-case"), rule: Rule::Any,
        description: "Program :grep runs; $* stands for the arguments." },
    HelpHeight { name: "helpheight", short: Some("hh"), kind: Number, scope: Global,
        default: DefaultValue::Number(20), rule: Rule::Range(0, i64::MAX),
        description: "Minimum height of a new help window; 0 sets none." },
    FileType { name: "filetype", short: Some("ft"), kind: String, scope: Buffer,
        default: DefaultValue::Str(""), rule: Rule::Any,
        description: "The buffer's language, which picks its highlighting and defaults." },
    Hidden { name: "hidden", short: Some("hid"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Keep a buffer loaded when it is abandoned." },
    History { name: "history", short: Some("hi"), kind: Number, scope: Global,
        default: DefaultValue::Number(10_000), rule: Rule::Range(0, 10_000),
        description: "Number of command-line and search history entries kept." },
    HlSearch { name: "hlsearch", short: Some("hls"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Highlight all matches of the last search." },
    IgnoreCase { name: "ignorecase", short: Some("ic"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Ignore case in search patterns." },
    IncSearch { name: "incsearch", short: Some("is"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Show matches while typing a search pattern." },
    IsKeyword { name: "iskeyword", short: Some("isk"), kind: StringList, scope: Buffer,
        default: DefaultValue::Str("@,48-57,_,192-255"), rule: Rule::Any,
        description: "Characters that are part of a word." },
    JoinSpaces { name: "joinspaces", short: Some("js"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Insert two spaces after a '.', '?' or '!' when joining lines." },
    KeywordPrg { name: "keywordprg", short: Some("kp"), kind: String, scope: GlobalBuffer,
        default: DefaultValue::Str("man"), rule: Rule::Any,
        description: "Program that K runs for the word under the cursor; :cmd runs an ex command." },
    LastStatus { name: "laststatus", short: Some("ls"), kind: Number, scope: Global,
        default: DefaultValue::Number(2), rule: Rule::Range(0, 2),
        description: "When the last window has a status line." },
    List { name: "list", short: None, kind: Bool, scope: Window,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Show tabs, trailing spaces, and other characters with listchars." },
    ListChars { name: "listchars", short: Some("lcs"), kind: StringList, scope: GlobalWindow,
        default: DefaultValue::Str("tab:> ,trail:-,nbsp:+"),
        rule: Rule::KeyedItems(&["eol", "tab", "space", "multispace", "lead",
            "leadmultispace", "trail", "extends", "precedes", "conceal", "nbsp"]),
        description: "Characters shown in list mode." },
    MakePrg { name: "makeprg", short: Some("mp"), kind: String, scope: Global,
        default: DefaultValue::Str("make"), rule: Rule::Any,
        description: "Program :make runs; $* stands for the arguments." },
    MatchPairs { name: "matchpairs", short: Some("mps"), kind: StringList, scope: Buffer,
        default: DefaultValue::Str("(:),{:},[:]"), rule: Rule::CharPairs,
        description: "Pairs of characters that % jumps between." },
    MaxMapDepth { name: "maxmapdepth", short: Some("mmd"), kind: Number, scope: Global,
        default: DefaultValue::Number(1_000), rule: Rule::Range(0, i64::MAX),
        description: "Maximum number of mappings expanded before a key is used (E223)." },
    Modeline { name: "modeline", short: Some("ml"), kind: Bool, scope: Buffer,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Read option settings from modelines (off for security)." },
    Modifiable { name: "modifiable", short: Some("ma"), kind: Bool, scope: Buffer,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "The buffer can be changed; when off, changes fail with E21." },
    Mouse { name: "mouse", short: None, kind: FlagList, scope: Global,
        default: DefaultValue::Str("nvi"), rule: Rule::Flags("nvichar"),
        description: "Modes in which the mouse is enabled." },
    NrFormats { name: "nrformats", short: Some("nf"), kind: StringList, scope: Buffer,
        default: DefaultValue::Str("bin,octal,hex"),
        rule: Rule::Items(&["alpha", "octal", "hex", "bin", "unsigned", "blank"]),
        description: "Number formats for CTRL-A and CTRL-X." },
    Number { name: "number", short: Some("nu"), kind: Bool, scope: Window,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Show line numbers." },
    NumberWidth { name: "numberwidth", short: Some("nuw"), kind: Number, scope: Window,
        default: DefaultValue::Number(4), rule: Rule::Range(1, 20),
        description: "Fewest columns for the line number." },
    ReadOnly { name: "readonly", short: Some("ro"), kind: Bool, scope: Buffer,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Refuse to write the buffer without !." },
    RelativeNumber { name: "relativenumber", short: Some("rnu"), kind: Bool, scope: Window,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Show line numbers relative to the cursor." },
    Report { name: "report", short: None, kind: Number, scope: Global,
        default: DefaultValue::Number(2), rule: Rule::Range(0, i64::MAX),
        description: "Report changes of more than this many lines." },
    Scroll { name: "scroll", short: Some("scr"), kind: Number, scope: Window,
        default: DefaultValue::Number(0), rule: Rule::Range(0, i64::MAX),
        description: "Lines scrolled by CTRL-D and CTRL-U; 0 means half the window." },
    ScrollBind { name: "scrollbind", short: Some("scb"), kind: Bool, scope: Window,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Scroll in step with the other windows that have it set." },
    ScrollOff { name: "scrolloff", short: Some("so"), kind: Number, scope: GlobalWindow,
        default: DefaultValue::Number(5), rule: Rule::Range(0, i64::MAX),
        description: "Minimum number of lines kept above and below the cursor." },
    Shell { name: "shell", short: Some("sh"), kind: String, scope: Global,
        default: DefaultValue::Str("/bin/sh"), rule: Rule::Any,
        description: "Shell that runs :! commands and filters; starts as $SHELL." },
    ShiftRound { name: "shiftround", short: Some("sr"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Round indents to a multiple of shiftwidth." },
    ShiftWidth { name: "shiftwidth", short: Some("sw"), kind: Number, scope: Buffer,
        default: DefaultValue::Number(8), rule: Rule::Range(0, 9_999),
        description: "Columns of one indent step; 0 means tabstop." },
    ShowCmd { name: "showcmd", short: Some("sc"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Show a partly typed command in the last line." },
    ShowMode { name: "showmode", short: Some("smd"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Show the mode in the last line." },
    ShowTabLine { name: "showtabline", short: Some("stal"), kind: Number, scope: Global,
        default: DefaultValue::Number(1), rule: Rule::Range(0, 2),
        description: "When to show tab page labels: never, with two tab pages or more, always." },
    SideScroll { name: "sidescroll", short: Some("ss"), kind: Number, scope: Global,
        default: DefaultValue::Number(0), rule: Rule::Range(0, i64::MAX),
        description: "Columns scrolled horizontally at a time; 0 means half the window." },
    SideScrollOff { name: "sidescrolloff", short: Some("siso"), kind: Number,
        scope: GlobalWindow, default: DefaultValue::Number(0), rule: Rule::Range(0, i64::MAX),
        description: "Minimum number of columns kept left and right of the cursor." },
    SignColumn { name: "signcolumn", short: Some("scl"), kind: String, scope: Window,
        default: DefaultValue::Str("auto"), rule: Rule::OneOf(&["auto", "no", "yes", "number"]),
        description: "When to show the sign column." },
    SmartCase { name: "smartcase", short: Some("scs"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Match case when the pattern contains an uppercase letter." },
    SoftTabStop { name: "softtabstop", short: Some("sts"), kind: Number, scope: Buffer,
        default: DefaultValue::Number(0), rule: Rule::Range(-1, 9_999),
        description: "Columns a tab counts for while editing; 0 disables, -1 uses shiftwidth." },
    SplitBelow { name: "splitbelow", short: Some("sb"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Put a new horizontal split below the current window." },
    SplitRight { name: "splitright", short: Some("spr"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Put a new vertical split right of the current window." },
    SynMaxCol { name: "synmaxcol", short: Some("smc"), kind: Number, scope: Buffer,
        default: DefaultValue::Number(3_000), rule: Rule::Range(0, i64::MAX),
        description: "Byte of a line after which syntax highlighting stops; 0 for none." },
    StartOfLine { name: "startofline", short: Some("sol"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Move to the first non-blank after G, gg, and scrolling commands." },
    TabStop { name: "tabstop", short: Some("ts"), kind: Number, scope: Buffer,
        default: DefaultValue::Number(8), rule: Rule::Range(1, 9_999),
        description: "Columns a tab counts for." },
    TextWidth { name: "textwidth", short: Some("tw"), kind: Number, scope: Buffer,
        default: DefaultValue::Number(0), rule: Rule::Range(0, i64::MAX),
        description: "Maximum width of inserted text; 0 disables wrapping." },
    Title { name: "title", short: None, kind: Bool, scope: Global,
        default: DefaultValue::Bool(false), rule: Rule::Any,
        description: "Set the terminal's title to the file name." },
    TitleLen { name: "titlelen", short: None, kind: Number, scope: Global,
        default: DefaultValue::Number(85), rule: Rule::Range(0, i64::MAX),
        description: "Percentage of the columns the title may use." },
    Timeout { name: "timeout", short: Some("to"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Stop waiting for a mapped key sequence after timeoutlen." },
    TimeoutLen { name: "timeoutlen", short: Some("tm"), kind: Number, scope: Global,
        default: DefaultValue::Number(1_000), rule: Rule::Range(0, i64::MAX),
        description: "Milliseconds to wait for a mapped key sequence to complete." },
    TTimeoutLen { name: "ttimeoutlen", short: Some("ttm"), kind: Number, scope: Global,
        default: DefaultValue::Number(50), rule: Rule::Range(-1, i64::MAX),
        description: "Milliseconds to wait for a key code sequence to complete." },
    UndoFile { name: "undofile", short: Some("udf"), kind: Bool, scope: Buffer,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Save undo history to a file (not for skip-list paths)." },
    UndoLevels { name: "undolevels", short: Some("ul"), kind: Number, scope: GlobalBuffer,
        default: DefaultValue::Number(1_000), rule: Rule::Range(-1, i64::MAX),
        description: "Maximum number of changes that can be undone." },
    UpdateCount { name: "updatecount", short: Some("uc"), kind: Number, scope: Global,
        default: DefaultValue::Number(200), rule: Rule::Range(0, i64::MAX),
        description: "Characters typed before recovery data is written." },
    UpdateTime { name: "updatetime", short: Some("ut"), kind: Number, scope: Global,
        default: DefaultValue::Number(4_000), rule: Rule::Range(1, i64::MAX),
        description: "Milliseconds of idle time before recovery data is written." },
    WhichWrap { name: "whichwrap", short: Some("ww"), kind: StringList, scope: Global,
        default: DefaultValue::Str("b,s"),
        rule: Rule::Items(&["b", "s", "h", "l", "<", ">", "~", "[", "]"]),
        description: "Keys that move to the previous or next line at line ends." },
    WildMenu { name: "wildmenu", short: Some("wmnu"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Show command-line completion candidates in a menu." },
    WinHeight { name: "winheight", short: Some("wh"), kind: Number, scope: Global,
        default: DefaultValue::Number(1), rule: Rule::Range(1, i64::MAX),
        description: "Minimal number of lines for the current window." },
    WinWidth { name: "winwidth", short: Some("wiw"), kind: Number, scope: Global,
        default: DefaultValue::Number(20), rule: Rule::Range(1, i64::MAX),
        description: "Minimal number of columns for the current window." },
    Wrap { name: "wrap", short: None, kind: Bool, scope: Window,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Wrap long lines." },
    WrapMargin { name: "wrapmargin", short: Some("wm"), kind: Number, scope: Buffer,
        default: DefaultValue::Number(0), rule: Rule::Range(0, i64::MAX),
        description: "Wrap inserted text this many columns from the right edge when 'textwidth' is 0." },
    WrapScan { name: "wrapscan", short: Some("ws"), kind: Bool, scope: Global,
        default: DefaultValue::Bool(true), rule: Rule::Any,
        description: "Searches wrap around the end of the buffer." },
}

impl OptionId {
    /// Finds an option by its full or short name.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::options::OptionId;
    ///
    /// assert_eq!(OptionId::from_name("ts"), Some(OptionId::TabStop));
    /// assert_eq!(OptionId::from_name("tabstop"), Some(OptionId::TabStop));
    /// assert_eq!(OptionId::from_name("tabs"), None);
    /// ```
    #[must_use]
    pub fn from_name(name: &str) -> Option<OptionId> {
        OptionId::ALL.iter().copied().find(|id| {
            let def = id.def();
            def.name == name || def.short == Some(name)
        })
    }
}

/// Window-local or buffer-local option values that differ from the global ones.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LocalOptions {
    values: BTreeMap<OptionId, OptionValue>,
}

impl LocalOptions {
    /// Returns the local value of `id`, if set.
    #[must_use]
    pub fn get(&self, id: OptionId) -> Option<&OptionValue> {
        self.values.get(&id)
    }

    /// Sets the local value of `id`.
    ///
    /// # Errors
    ///
    /// Returns [`OptionError::WrongType`] if `value` has the wrong type for the option.
    pub fn set(&mut self, id: OptionId, value: OptionValue) -> Result<OptionChange, OptionError> {
        check_kind(id, &value)?;
        self.values.insert(id, value);
        Ok(OptionChange { id })
    }

    /// Removes the local value of `id`, so that the global value applies again.
    pub fn remove(&mut self, id: OptionId) -> Option<OptionValue> {
        self.values.remove(&id)
    }
}

/// Which local values apply when looking up an option.
#[derive(Debug, Clone, Copy, Default)]
pub struct OptionContext<'a> {
    /// The current window's local values.
    pub window: Option<&'a LocalOptions>,
    /// The current buffer's local values.
    pub buffer: Option<&'a LocalOptions>,
}

/// Reports that an option changed, so that dependent state can be updated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct OptionChange {
    /// The option that changed.
    pub id: OptionId,
}

/// The global option values.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::options::{OptionContext, OptionId, OptionStore, OptionValue};
///
/// let mut store = OptionStore::default();
/// assert_eq!(store.number(OptionId::TabStop, OptionContext::default()), 8);
/// let _change = store.set_global(OptionId::TabStop, OptionValue::Number(4))?;
/// assert_eq!(store.number(OptionId::TabStop, OptionContext::default()), 4);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionStore {
    global: BTreeMap<OptionId, OptionValue>,
}

impl std::default::Default for OptionStore {
    fn default() -> Self {
        Self {
            global: OptionId::ALL
                .iter()
                .map(|id| (*id, id.def().default_value()))
                .collect(),
        }
    }
}

impl OptionStore {
    /// Sets the global value of `id`.
    ///
    /// # Errors
    ///
    /// Returns [`OptionError::WrongType`] if `value` has the wrong type for the option.
    pub fn set_global(
        &mut self,
        id: OptionId,
        value: OptionValue,
    ) -> Result<OptionChange, OptionError> {
        check_kind(id, &value)?;
        self.global.insert(id, value);
        Ok(OptionChange { id })
    }

    /// Returns the effective value of `id`: the window's or buffer's local value where the
    /// option's scope allows one, else the global value.
    #[must_use]
    pub fn get(&self, id: OptionId, context: OptionContext<'_>) -> OptionValue {
        let local = match id.def().scope {
            OptionScope::Global => None,
            OptionScope::Window => context.window.and_then(|w| w.get(id)),
            OptionScope::Buffer => context.buffer.and_then(|b| b.get(id)),
            OptionScope::GlobalBuffer => context.buffer.and_then(|b| b.get(id)),
            OptionScope::GlobalWindow => context.window.and_then(|w| w.get(id)),
        };
        local
            .or_else(|| self.global.get(&id))
            .cloned()
            .unwrap_or_else(|| id.def().default_value())
    }

    /// Returns the effective value of a boolean option.
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if `id` is not a boolean option (contract violation).
    #[requires(id.def().kind == OptionKind::Bool, "the option is a boolean option")]
    #[must_use]
    pub fn flag(&self, id: OptionId, context: OptionContext<'_>) -> bool {
        match self.get(id, context) {
            OptionValue::Bool(value) => value,
            _ => {
                crate::core::violation::report(
                    "OptionStore::flag",
                    "the option is a boolean option",
                );
                false
            }
        }
    }

    /// Returns the effective value of a number option.
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if `id` is not a number option (contract violation).
    #[requires(id.def().kind == OptionKind::Number, "the option is a number option")]
    #[must_use]
    pub fn number(&self, id: OptionId, context: OptionContext<'_>) -> i64 {
        match self.get(id, context) {
            OptionValue::Number(n) => n,
            _ => {
                crate::core::violation::report(
                    "OptionStore::number",
                    "the option is a number option",
                );
                0
            }
        }
    }
}

fn check_kind(id: OptionId, value: &OptionValue) -> Result<(), OptionError> {
    let def = id.def();
    if value.kind() == def.kind {
        Ok(())
    } else {
        Err(OptionError::WrongType {
            name: def.name,
            expected: def.kind,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pins the defaults of design §6.7 (with G1 and G2), so that changing one is deliberate.
    #[test]
    fn defaults_match_the_design() {
        let expected: &[(&str, &str)] = &[
            ("autoindent", "on"),
            ("autoread", "on"),
            ("backspace", "indent,eol,start"),
            ("binary", "off"),
            ("clipboard", ""),
            ("cursorline", "off"),
            ("diffopt", "internal,filler,closeoff,algorithm:histogram"),
            ("expandtab", "off"),
            ("tabstop", "8"),
            ("shiftwidth", "8"),
            ("softtabstop", "0"),
            ("fileformats", "unix,dos"),
            ("fixendofline", "on"),
            ("hlsearch", "on"),
            ("incsearch", "on"),
            ("ignorecase", "off"),
            ("smartcase", "off"),
            ("laststatus", "2"),
            ("list", "off"),
            ("listchars", "tab:> ,trail:-,nbsp:+"),
            ("modeline", "off"),
            ("mouse", "nvi"),
            ("number", "off"),
            ("relativenumber", "off"),
            ("scrolloff", "5"),
            ("sidescrolloff", "0"),
            ("shiftround", "off"),
            ("showcmd", "on"),
            ("showmode", "on"),
            ("signcolumn", "auto"),
            ("splitbelow", "off"),
            ("splitright", "off"),
            ("textwidth", "0"),
            ("timeout", "on"),
            ("timeoutlen", "1000"),
            ("maxmapdepth", "1000"),
            ("ttimeoutlen", "50"),
            ("undofile", "on"),
            ("undolevels", "1000"),
            ("updatetime", "4000"),
            ("updatecount", "200"),
            ("wildmenu", "on"),
            ("wrap", "on"),
            ("wrapscan", "on"),
            ("hidden", "on"),
            ("history", "10000"),
            ("helpheight", "20"),
            ("modifiable", "on"),
            ("shell", "/bin/sh"),
            ("grepprg", "rg --vimgrep --smart-case"),
            ("makeprg", "make"),
            ("keywordprg", "man"),
            ("equalprg", ""),
            ("formatprg", ""),
            ("filetype", ""),
            ("synmaxcol", "3000"),
            ("commentstring", "/* %s */"),
            ("numberwidth", "4"),
            ("title", "off"),
            ("titlelen", "85"),
        ];
        for (name, value) in expected {
            let id = OptionId::from_name(name).expect("every design option is defined");
            assert_eq!(id.def().default_value().to_string(), *value, "{name}");
        }
    }

    #[test]
    fn every_default_passes_its_own_validation() {
        for id in OptionId::ALL {
            let def = id.def();
            assert!(def.check(&def.default_value()).is_ok(), "{}", def.name);
        }
    }

    #[test]
    fn names_are_unique() {
        let mut names: Vec<&str> = OptionId::ALL
            .iter()
            .flat_map(|id| std::iter::once(id.def().name).chain(id.def().short))
            .collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
    }

    #[test]
    fn validation_rejects_bad_values() {
        let ts = OptionId::TabStop.def();
        assert!(matches!(
            ts.validate(RawOptionValue::Integer(0)),
            Err(OptionError::Invalid { .. })
        ));
        assert!(matches!(
            ts.validate(RawOptionValue::String("4".into())),
            Err(OptionError::WrongType { .. })
        ));
        let mouse = OptionId::Mouse.def();
        assert!(mouse.validate(RawOptionValue::String("a".into())).is_ok());
        assert!(mouse.validate(RawOptionValue::String("nz".into())).is_err());
        let bs = OptionId::Backspace.def();
        assert!(
            bs.validate(RawOptionValue::List(vec!["eol".into(), "start".into()]))
                .is_ok()
        );
        assert!(
            bs.validate(RawOptionValue::String("indent,bogus".into()))
                .is_err()
        );
        let scl = OptionId::SignColumn.def();
        assert!(
            scl.validate(RawOptionValue::String("maybe".into()))
                .is_err()
        );
        let lcs = OptionId::ListChars.def();
        assert!(
            lcs.validate(RawOptionValue::String("tab:>-,eol:$".into()))
                .is_ok()
        );
        assert!(lcs.validate(RawOptionValue::String("tab".into())).is_err());
        // Each item takes as many characters as `:help 'listchars'` says, each one column.
        for good in ["tab:>-<", "multispace:---+", "lead:.", "space:\u{b7}"] {
            assert!(
                lcs.validate(RawOptionValue::String(good.into())).is_ok(),
                "{good}"
            );
        }
        for bad in [
            "tab:>",
            "tab:>-->",
            "eol:",
            "eol:$$",
            "trail:\u{4e00}",
            "nbsp:\u{7}",
        ] {
            assert!(
                lcs.validate(RawOptionValue::String(bad.into())).is_err(),
                "{bad}"
            );
        }
        let mps = OptionId::MatchPairs.def();
        assert!(mps.validate(RawOptionValue::String("<:>".into())).is_ok());
        assert!(mps.validate(RawOptionValue::String("<>".into())).is_err());
    }

    #[test]
    fn local_values_override_global_ones_by_scope() -> Result<(), OptionError> {
        let mut store = OptionStore::default();
        let mut window = LocalOptions::default();
        let mut buffer = LocalOptions::default();
        let _ = window.set(OptionId::Wrap, OptionValue::Bool(false))?;
        let _ = buffer.set(OptionId::TabStop, OptionValue::Number(2))?;
        let _ = store.set_global(OptionId::TabStop, OptionValue::Number(4))?;
        let ctx = OptionContext {
            window: Some(&window),
            buffer: Some(&buffer),
        };
        assert!(!store.flag(OptionId::Wrap, ctx));
        assert_eq!(store.number(OptionId::TabStop, ctx), 2);
        assert_eq!(store.number(OptionId::TabStop, OptionContext::default()), 4);
        // A window value never applies to a buffer option.
        let _ = window.set(OptionId::ShiftWidth, OptionValue::Number(3))?;
        let ctx = OptionContext {
            window: Some(&window),
            buffer: None,
        };
        assert_eq!(store.number(OptionId::ShiftWidth, ctx), 8);
        Ok(())
    }

    #[test]
    fn setting_a_value_of_the_wrong_type_fails() {
        let mut store = OptionStore::default();
        assert!(
            store
                .set_global(OptionId::Wrap, OptionValue::Number(1))
                .is_err()
        );
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "the option is a number option")]
    fn reading_a_flag_as_a_number_violates_the_contract() {
        let _ = OptionStore::default().number(OptionId::Wrap, OptionContext::default());
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "the option is a boolean option")]
    fn reading_a_number_as_a_flag_violates_the_contract() {
        let _ = OptionStore::default().flag(OptionId::TabStop, OptionContext::default());
    }
}
