//! The validation of search patterns against the Perl-compatible subset of fancy-regex
//! (AGENTS.md §10.1, design §7.4).
//!
//! fancy-regex accepts some constructs with a meaning other than Perl's, and some that are not
//! Perl syntax at all; it also lacks some Perl constructs. [`validate`] scans a pattern once,
//! following Perl's rules for escapes, character classes (including POSIX classes), groups, and
//! inline flags, and rejects every such construct with a [`Construct`] that names it, before
//! the pattern is compiled. The scan also reports what the search needs to know about the
//! pattern: whether it may match a line break, whether it uses assertions about the whole text
//! (`\A`, `\z`, `\G`), and whether it has an uppercase letter (for 'smartcase').
//!
//! Differences found by testing fancy-regex 0.21 against Perl, beyond those AGENTS.md lists:
//! `\g1` is a subroutine call, not a backreference; `\Z` matches before any number of final
//! line breaks; `\N{U+41}` is `\N` followed by literal text; `[a[b]]` is a nested class;
//! `[[:foo:]]`, `[[=a=]]`, and `[[.a.]]` are nested classes; `a{2}{3}` and `a{ 1 }` are read
//! differently; and a condition such as `(?(R)...)` or `(?(name)...)` is a pattern to match.

use std::fmt;

use super::PatternError;

/// What [`validate`] found out about a pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PatternInfo {
    /// The pattern may match a line break, or look at one: it has `\n`, `\s`, `\R`, a negated
    /// class or escape, a Unicode property, `.` under `(?s)`, or the like. Conservative: a
    /// pattern without any of these cannot match a line break.
    pub may_match_line_break: bool,
    /// The pattern has `\A`, `\z`, or `\G`, which refer to the whole text rather than a line.
    pub anchors_text: bool,
    /// The pattern has a look-behind assertion (`(?<=...)`, `(?<!...)`).
    pub looks_behind: bool,
    /// The pattern has an uppercase letter outside escapes, group names, property names, and
    /// inline flags (`:help 'smartcase'`).
    pub has_uppercase: bool,
}

impl PatternInfo {
    /// Returns `true` if the pattern gives the same matches when each line is searched on its
    /// own as when the whole text is: it cannot match or look at a line break and does not
    /// refer to the whole text.
    #[must_use]
    pub fn is_line_local(self) -> bool {
        !self.may_match_line_break && !self.anchors_text
    }

    /// Returns `true` if a search that starts at the start of a line needs no text before
    /// that line: the pattern does not refer to the start of the text, and does not look
    /// behind where a look-behind could cross a line break.
    #[must_use]
    pub fn searches_from_line(self) -> bool {
        !self.anchors_text && !(self.looks_behind && self.may_match_line_break)
    }
}

/// A construct that patterns may not use (AGENTS.md §10.1), with the reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Construct {
    /// `\h` or `\H`: a hex digit in fancy-regex, horizontal white space in Perl.
    HexDigitEscape {
        /// `\H`.
        negated: bool,
    },
    /// `\v`: a vertical tab in fancy-regex, any vertical white space in Perl.
    VerticalTabEscape,
    /// `\V`: not vertical white space in Perl; fancy-regex lacks it.
    NotVerticalSpace,
    /// `\<` or `\>`: word boundaries in fancy-regex, literal characters in Perl.
    WordBoundaryEscape,
    /// `\u`, `\U`, `\l`, `\L`, or `\E`: case modifiers in Perl, code point escapes in
    /// fancy-regex.
    CaseModifier(char),
    /// `\Q...\E`.
    Quoting,
    /// `\0`, `\012`, or `\o{...}`: octal escapes.
    OctalEscape,
    /// `\cX`: a control character.
    ControlEscape,
    /// `\N{...}`: a named character.
    NamedCharacter,
    /// `\X`: an extended grapheme cluster.
    GraphemeCluster,
    /// `\C`: a single byte.
    SingleByte,
    /// `\O`: fancy-regex's any character.
    AnyCharacterEscape,
    /// `\Z`: before any number of final line breaks in fancy-regex, before at most one in
    /// Perl.
    EndBeforeLineBreak,
    /// `\g1`, `\g{1}`, `\g-1`, or `\g{name}`: a backreference in Perl, a subroutine call in
    /// fancy-regex (or not supported).
    GBackreference,
    /// `\g<...>` or `\g'...'`: a subroutine call, which is not Perl syntax.
    SubroutineCall,
    /// `\k{name}`.
    BraceBackreference,
    /// `\b{...}` or `\B{...}`: a boundary type.
    BoundaryType,
    /// `(?R)`, `(?1)`, `(?-1)`, `(?+1)`, or `(?&name)`: recursion.
    Recursion,
    /// `(?P<name>...)`, `(?P=name)`, or `(?P>name)`: Python syntax.
    PythonGroup,
    /// `(?|...)`: a branch reset.
    BranchReset,
    /// `(?~...)`: an absent repeater.
    AbsentRepeater,
    /// `(?^...)`: Perl's caret flags.
    CaretFlags,
    /// An inline flag other than `i`, `m`, `s`, `x`, and `u`, such as `(?U)` or `(?n)`.
    InlineFlag(char),
    /// `(?-u)`: turning Unicode off.
    UnicodeOff,
    /// `(?xx)`: extended mode that also ignores blanks in classes.
    DoubleExtended,
    /// A condition other than a group number or name, such as `(?(R)...)`, `(?(DEFINE)...)`,
    /// or `(?(?=...)...)`.
    Condition,
    /// A group name that is not a Perl identifier.
    GroupName,
    /// A backtracking control verb other than `(*FAIL)` and `(*F)`.
    ControlVerb,
    /// `&&`, `--`, or `~~` inside a class: set operations in fancy-regex.
    ClassSetOperation,
    /// A `[` inside a class that does not start a POSIX class: a nested class in fancy-regex.
    NestedClass,
    /// `[:name:]` with a name POSIX does not define.
    UnknownPosixClass,
    /// `[=a=]` or `[.a.]`: POSIX syntax Perl reserves.
    PosixCollation,
    /// A quantifier that follows a quantifier, such as `a{2}{3}`.
    NestedQuantifier,
    /// Blanks inside the braces of a quantifier, such as `a{ 1 }`.
    QuantifierBlanks,
    /// A comment inside braces, such as `a{(?#c)3}`, which fancy-regex skips, reading a
    /// quantifier, and Perl reads as literal text.
    QuantifierComment,
    /// `{,}`: any number of times in fancy-regex, literal text in Perl.
    EmptyQuantifier,
    /// `\)` in a `(?#...)` comment: fancy-regex goes on to the next `)`, and Perl ends the
    /// comment there.
    CommentEscape,
}

impl Construct {
    /// Returns the construct's name and a hint for writing what the user may have meant.
    fn describe(self) -> (&'static str, &'static str) {
        match self {
            Construct::HexDigitEscape { negated: false } => (
                r"\h",
                r"use [ \t] for horizontal white space or [0-9A-Fa-f] for a hex digit",
            ),
            Construct::HexDigitEscape { negated: true } => (r"\H", r"use [^ \t] or [^0-9A-Fa-f]"),
            Construct::VerticalTabEscape => (
                r"\v",
                r"use \x0B for a vertical tab or [\n\x0B\f\r] for vertical white space",
            ),
            Construct::NotVerticalSpace => (r"\V", r"use [^\n\x0B\f\r]"),
            Construct::WordBoundaryEscape => (r"\< or \>", r"use \b for a word boundary"),
            Construct::CaseModifier(_) => ("a case modifier", r"use \x{...} for a code point"),
            Construct::Quoting => (r"\Q...\E", r"escape each special character with \"),
            Construct::OctalEscape => ("an octal escape", r"use \x{...}"),
            Construct::ControlEscape => (r"\c", r"use \x{...}"),
            Construct::NamedCharacter => (r"\N{...}", r"use \x{...}"),
            Construct::GraphemeCluster => (r"\X", r"use \P{M}\p{M}*"),
            Construct::SingleByte => (r"\C", "match characters instead"),
            Construct::AnyCharacterEscape => (r"\O", r"use (?s:.)"),
            Construct::EndBeforeLineBreak => (r"\Z", r"use (?=\n?\z)"),
            Construct::GBackreference => (r"\g backreference", r"use \1 or \k<name>"),
            Construct::SubroutineCall => ("a subroutine call", "repeat the group instead"),
            Construct::BraceBackreference => (r"\k{name}", r"use \k<name>"),
            Construct::BoundaryType => (r"\b{...}", r"use \b"),
            Construct::Recursion => ("recursion", "repeat the group instead"),
            Construct::PythonGroup => ("(?P...)", "use (?<name>...) and \\k<name>"),
            Construct::BranchReset => ("(?|...)", "number the groups separately"),
            Construct::AbsentRepeater => ("(?~...)", "use a negative look-ahead"),
            Construct::CaretFlags => ("(?^...)", "use (?-imsx)"),
            Construct::InlineFlag(_) => ("this inline flag", "use i, m, s, x, or u"),
            Construct::UnicodeOff => ("(?-u)", "patterns always use Unicode"),
            Construct::DoubleExtended => ("(?xx)", "use (?x) and escape blanks in classes"),
            Construct::Condition => ("this condition", "use a group number or (<name>)"),
            Construct::GroupName => ("this group name", "use letters, digits, and _"),
            Construct::ControlVerb => ("this control verb", "only (*FAIL) is supported"),
            Construct::ClassSetOperation => ("&&, --, or ~~ in a class", r"escape one with \"),
            Construct::NestedClass => ("[ in a class", r"write \[ for a literal ["),
            Construct::UnknownPosixClass => ("this POSIX class", "use a name such as alpha"),
            Construct::PosixCollation => ("[= =] or [. .]", "list the characters instead"),
            Construct::NestedQuantifier => ("a quantifier after a quantifier", "use a group"),
            Construct::QuantifierBlanks => ("blanks in a quantifier", "remove the blanks"),
            Construct::QuantifierComment => ("a comment in braces", "move the comment out"),
            Construct::EmptyQuantifier => ("{,}", r"use * for any number, or \{,} for the text"),
            Construct::CommentEscape => (r"\) in a comment", "a comment ends at the first )"),
        }
    }
}

impl fmt::Display for Construct {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, hint) = self.describe();
        match self {
            Construct::CaseModifier(c) | Construct::InlineFlag(c) => {
                write!(f, "{name} ({c}) is not supported; {hint}")
            }
            _ => write!(f, "{name} is not supported; {hint}"),
        }
    }
}

/// The POSIX class names Perl knows (`:help` has no equivalent; see `perlrecharclass`).
const POSIX_CLASSES: [&str; 14] = [
    "alpha", "digit", "alnum", "upper", "lower", "space", "blank", "punct", "print", "graph",
    "cntrl", "xdigit", "word", "ascii",
];

/// The inline flags of the subset.
const FLAGS: [char; 5] = ['i', 'm', 's', 'x', 'u'];

/// Checks that `pattern` uses only the Perl-compatible subset of fancy-regex (AGENTS.md
/// §10.1), and returns what the search needs to know about it.
///
/// Errors the scan does not look for (an unclosed group, a bad repeat) are left to the
/// compiler, which reports them with their position.
///
/// # Errors
///
/// Returns [`PatternError::Unsupported`] for the first construct outside the subset, naming
/// it.
///
/// # Examples
///
/// ```
/// use vied::core::search::validate;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let info = validate(r"foo\d+")?;
/// assert!(info.is_line_local());
/// assert!(!info.has_uppercase);
/// assert!(validate(r"Foo\s").map(|info| info.may_match_line_break)?);
/// assert!(validate(r"\h").is_err());
/// # Ok(())
/// # }
/// ```
pub fn validate(pattern: &str) -> Result<PatternInfo, PatternError> {
    let mut scanner = Scanner {
        text: pattern,
        pos: 0,
        info: PatternInfo::default(),
        flags: vec![Flags::default()],
        after_quantifier: false,
    };
    scanner
        .run()
        .map_err(|(position, construct)| PatternError::Unsupported {
            pattern: pattern.to_owned(),
            position,
            construct,
        })?;
    Ok(scanner.info)
}

/// The inline flags in effect.
#[derive(Debug, Clone, Copy, Default)]
struct Flags {
    extended: bool,
    dot_all: bool,
}

type ScanResult<T> = Result<T, (usize, Construct)>;

struct Scanner<'a> {
    text: &'a str,
    pos: usize,
    info: PatternInfo,
    /// The flags of each open group, innermost last; never empty.
    flags: Vec<Flags>,
    /// The last item was a quantifier, so a `{n}` now would be a nested quantifier.
    after_quantifier: bool,
}

impl<'a> Scanner<'a> {
    fn peek(&self) -> Option<char> {
        self.text.get(self.pos..)?.chars().next()
    }

    fn peek_at(&self, ahead: usize) -> Option<char> {
        self.text.get(self.pos..)?.chars().nth(ahead)
    }

    fn rest(&self) -> &'a str {
        self.text.get(self.pos..).unwrap_or("")
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn flags(&self) -> Flags {
        self.flags.last().copied().unwrap_or_default()
    }

    fn set_flags(&mut self, flags: Flags) {
        if let Some(last) = self.flags.last_mut() {
            *last = flags;
        }
    }

    fn run(&mut self) -> ScanResult<()> {
        while let Some(c) = self.peek() {
            let start = self.pos;
            let quantifier = self.after_quantifier;
            self.after_quantifier = false;
            match c {
                '\\' => {
                    self.bump();
                    self.escape(start, false)?;
                }
                '[' => self.class(start)?,
                '(' => {
                    self.bump();
                    self.group(start)?;
                }
                ')' => {
                    self.bump();
                    if self.flags.len() > 1 {
                        self.flags.pop();
                    }
                }
                '*' | '+' | '?' => {
                    self.bump();
                    // `*?` and `*+` make one quantifier; `{n}` after either is nested.
                    self.after_quantifier = true;
                }
                '{' => {
                    self.bump();
                    if let Some(form) = self.quantifier_braces() {
                        match form {
                            Braces::Blanks => return Err((start, Construct::QuantifierBlanks)),
                            Braces::Comment => {
                                return Err((start, Construct::QuantifierComment));
                            }
                            Braces::Empty => return Err((start, Construct::EmptyQuantifier)),
                            Braces::Quantifier => {}
                        }
                        if quantifier {
                            return Err((start, Construct::NestedQuantifier));
                        }
                        self.after_quantifier = true;
                    }
                }
                '.' => {
                    self.bump();
                    if self.flags().dot_all {
                        self.info.may_match_line_break = true;
                    }
                }
                '#' if self.flags().extended => self.skip_comment(),
                c if self.flags().extended && c.is_whitespace() => {
                    self.bump();
                    // Blanks between an item and its quantifier are ignored.
                    self.after_quantifier = quantifier;
                }
                c => {
                    self.bump();
                    self.literal(c);
                }
            }
        }
        Ok(())
    }

    fn literal(&mut self, c: char) {
        if c == '\n' {
            self.info.may_match_line_break = true;
        }
        if c.is_uppercase() {
            self.info.has_uppercase = true;
        }
    }

    fn skip_comment(&mut self) {
        while let Some(c) = self.bump() {
            if c == '\n' {
                break;
            }
        }
    }

    /// Reads the braces of a quantifier after `{`, if they form one: `{n}`, `{n,}`, `{n,m}`,
    /// or `{,m}`. Anything else is a literal `{`, in Perl and fancy-regex alike.
    fn quantifier_braces(&mut self) -> Option<Braces> {
        let rest = self.rest();
        let end = rest.find('}')?;
        let body = rest.get(..end)?;
        // fancy-regex skips comments inside the braces (and blanks with `(?x)`), Perl does
        // not: which one reads a quantifier is not worth working out.
        if body.contains("(?#") || (self.flags().extended && body.contains('#')) {
            return Some(Braces::Comment);
        }
        let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        if compact == "," {
            return Some(Braces::Empty);
        }
        let (low, high) = match compact.split_once(',') {
            Some((low, high)) => (low, Some(high)),
            None => (compact.as_str(), None),
        };
        let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
        let valid = digits(low) && high.is_none_or(digits) && !(low.is_empty() && high.is_none());
        if !valid {
            return None;
        }
        self.pos += end + 1;
        Some(if compact.len() == body.len() {
            Braces::Quantifier
        } else {
            Braces::Blanks
        })
    }

    /// Checks an escape; `start` is the position of the backslash, which has been read.
    fn escape(&mut self, start: usize, in_class: bool) -> ScanResult<Option<char>> {
        let Some(c) = self.bump() else {
            // A trailing backslash is a compile error.
            return Ok(None);
        };
        let reject = |construct| Err((start, construct));
        match c {
            'h' => reject(Construct::HexDigitEscape { negated: false }),
            'H' => reject(Construct::HexDigitEscape { negated: true }),
            'v' => reject(Construct::VerticalTabEscape),
            'V' => reject(Construct::NotVerticalSpace),
            '<' | '>' if !in_class => reject(Construct::WordBoundaryEscape),
            'u' | 'U' | 'l' | 'L' | 'E' => reject(Construct::CaseModifier(c)),
            'Q' => reject(Construct::Quoting),
            '0' | 'o' => reject(Construct::OctalEscape),
            'c' => reject(Construct::ControlEscape),
            'N' if self.peek() == Some('{') => reject(Construct::NamedCharacter),
            'X' => reject(Construct::GraphemeCluster),
            'C' => reject(Construct::SingleByte),
            'O' => reject(Construct::AnyCharacterEscape),
            'Z' if !in_class => reject(Construct::EndBeforeLineBreak),
            'g' if !in_class => match self.peek() {
                Some('<' | '\'') => reject(Construct::SubroutineCall),
                _ => reject(Construct::GBackreference),
            },
            'k' if !in_class => match self.peek() {
                Some('{') => reject(Construct::BraceBackreference),
                Some(open @ ('<' | '\'')) => {
                    self.bump();
                    let close = if open == '<' { '>' } else { '\'' };
                    self.group_name(start, close)?;
                    Ok(None)
                }
                _ => Ok(None),
            },
            'b' | 'B' if !in_class && self.peek() == Some('{') => reject(Construct::BoundaryType),
            // A backspace in a class, in Perl and fancy-regex alike: `[\b-\r]` holds `\n`.
            'b' if in_class => Ok(Some('\x08')),
            'A' | 'z' | 'G' if !in_class => {
                self.info.anchors_text = true;
                Ok(None)
            }
            'p' | 'P' => {
                // Properties such as \p{Cc} and \p{White_Space} include the line break.
                self.info.may_match_line_break = true;
                if self.peek() == Some('{') {
                    while let Some(c) = self.bump() {
                        if c == '}' {
                            break;
                        }
                    }
                } else {
                    self.bump();
                }
                Ok(None)
            }
            'n' => {
                self.info.may_match_line_break = true;
                Ok(Some('\n'))
            }
            's' | 'S' | 'W' | 'D' | 'R' => {
                self.info.may_match_line_break = true;
                Ok(None)
            }
            'x' => {
                let value = self.hex_escape();
                if value == Some('\n') {
                    self.info.may_match_line_break = true;
                }
                Ok(value)
            }
            't' => Ok(Some('\t')),
            'r' => Ok(Some('\r')),
            'f' => Ok(Some('\x0C')),
            'a' => Ok(Some('\x07')),
            'e' => Ok(Some('\x1B')),
            c if !c.is_alphanumeric() => Ok(Some(c)),
            // Other letters and digits (backreferences, \w, \d, \b, \K) are either the same in
            // Perl and fancy-regex or a compile error.
            _ => Ok(None),
        }
    }

    /// Reads the digits of `\x..` or `\x{...}` and returns the character, if valid.
    fn hex_escape(&mut self) -> Option<char> {
        let digits: String = if self.peek() == Some('{') {
            self.bump();
            let mut digits = String::new();
            while let Some(c) = self.bump() {
                if c == '}' {
                    break;
                }
                digits.push(c);
            }
            digits
        } else {
            let mut digits = String::new();
            for _ in 0..2 {
                match self.peek() {
                    Some(c) if c.is_ascii_hexdigit() => {
                        self.bump();
                        digits.push(c);
                    }
                    _ => break,
                }
            }
            digits
        };
        u32::from_str_radix(digits.trim(), 16)
            .ok()
            .and_then(char::from_u32)
    }

    /// Checks a group name up to `close`, which ends it.
    fn group_name(&mut self, start: usize, close: char) -> ScanResult<()> {
        let rest = self.rest();
        let Some(end) = rest.find(close) else {
            // An unclosed name is a compile error.
            return Ok(());
        };
        let name = rest.get(..end).unwrap_or("");
        let mut chars = name.chars();
        let first_ok = chars.next().is_some_and(|c| c.is_alphabetic() || c == '_');
        if !first_ok || !chars.all(|c| c.is_alphanumeric() || c == '_') {
            return Err((start, Construct::GroupName));
        }
        self.pos += end + close.len_utf8();
        Ok(())
    }

    /// Checks a group; `start` is the position of the `(`, which has been read.
    fn group(&mut self, start: usize) -> ScanResult<()> {
        let outer = self.flags();
        match self.peek() {
            Some('?') => {
                self.bump();
                self.group_kind(start, outer)
            }
            Some('*') => {
                let rest = self.rest();
                if rest.starts_with("*FAIL)") || rest.starts_with("*F)") {
                    self.pos += rest.find(')').map_or(0, |i| i + 1);
                    Ok(())
                } else {
                    Err((start, Construct::ControlVerb))
                }
            }
            _ => {
                self.flags.push(outer);
                Ok(())
            }
        }
    }

    /// Checks what follows `(?`.
    fn group_kind(&mut self, start: usize, outer: Flags) -> ScanResult<()> {
        let Some(c) = self.peek() else {
            return Ok(());
        };
        let reject = |construct| Err((start, construct));
        match c {
            '#' => {
                // A comment, to the next `)`. fancy-regex skips the character after a `\`,
                // so `\)` would not end it there as in Perl.
                while let Some(c) = self.bump() {
                    match c {
                        ')' => break,
                        '\\' if self.peek() == Some(')') => {
                            return reject(Construct::CommentEscape);
                        }
                        '\\' => {
                            self.bump();
                        }
                        _ => {}
                    }
                }
                Ok(())
            }
            ':' | '=' | '!' | '>' => {
                self.bump();
                self.flags.push(outer);
                Ok(())
            }
            '<' => {
                self.bump();
                if matches!(self.peek(), Some('=' | '!')) {
                    self.bump();
                    self.info.looks_behind = true;
                } else {
                    self.group_name(start, '>')?;
                }
                self.flags.push(outer);
                Ok(())
            }
            '\'' => {
                self.bump();
                self.group_name(start, '\'')?;
                self.flags.push(outer);
                Ok(())
            }
            'P' => reject(Construct::PythonGroup),
            '|' => reject(Construct::BranchReset),
            '~' => reject(Construct::AbsentRepeater),
            '^' => reject(Construct::CaretFlags),
            'R' | '&' | '+' | '0'..='9' => reject(Construct::Recursion),
            '-' if self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) => {
                reject(Construct::Recursion)
            }
            '(' => {
                self.bump();
                self.condition(start)?;
                self.flags.push(outer);
                Ok(())
            }
            _ => self.inline_flags(start, outer),
        }
    }

    /// Checks the condition of `(?(...)...)`, after its `(`: a group number or a name in
    /// `<...>` or `'...'`.
    fn condition(&mut self, start: usize) -> ScanResult<()> {
        let rest = self.rest();
        let Some(end) = rest.find(')') else {
            return Ok(());
        };
        let condition = rest.get(..end).unwrap_or("");
        let number = !condition.is_empty() && condition.chars().all(|c| c.is_ascii_digit());
        if number {
            self.pos += end + 1;
            return Ok(());
        }
        let close = match condition.chars().next() {
            Some('<') => '>',
            Some('\'') => '\'',
            _ => return Err((start, Construct::Condition)),
        };
        self.bump();
        self.group_name(start, close)?;
        if self.peek() == Some(')') {
            self.bump();
            Ok(())
        } else {
            Err((start, Construct::Condition))
        }
    }

    /// Checks inline flags: `(?imsx-imsx)` or `(?imsx-imsx:...)`.
    fn inline_flags(&mut self, start: usize, outer: Flags) -> ScanResult<()> {
        let mut flags = outer;
        let mut on = true;
        let mut seen_x = false;
        while let Some(c) = self.bump() {
            match c {
                ')' => {
                    self.set_flags(flags);
                    return Ok(());
                }
                ':' => {
                    self.flags.push(flags);
                    return Ok(());
                }
                '-' => on = false,
                'u' if !on => return Err((start, Construct::UnicodeOff)),
                'x' if seen_x => return Err((start, Construct::DoubleExtended)),
                c if FLAGS.contains(&c) => match c {
                    'x' => {
                        seen_x = true;
                        flags.extended = on;
                    }
                    's' => flags.dot_all = on,
                    _ => {}
                },
                c => return Err((start, Construct::InlineFlag(c))),
            }
        }
        Ok(())
    }

    /// Checks a character class; the `[` is at the current position.
    fn class(&mut self, start: usize) -> ScanResult<()> {
        self.bump();
        if self.peek() == Some('^') {
            self.bump();
            self.info.may_match_line_break = true;
        }
        // A `]` first in the class is literal.
        let mut previous: Option<char> = None;
        if self.peek() == Some(']') {
            self.bump();
            previous = Some(']');
        }
        let mut range_from: Option<char> = None;
        while let Some(c) = self.peek() {
            let at = self.pos;
            let item: Option<char> = match c {
                ']' => {
                    self.bump();
                    return Ok(());
                }
                '\\' => {
                    self.bump();
                    self.escape(at, true)?
                }
                '[' => {
                    self.class_bracket(at)?;
                    None
                }
                '&' | '-' | '~' if self.peek_at(1) == Some(c) => {
                    return Err((at, Construct::ClassSetOperation));
                }
                '-' if previous.is_some() && self.peek_at(1).is_some_and(|n| n != ']') => {
                    self.bump();
                    range_from = previous;
                    previous = None;
                    continue;
                }
                c => {
                    self.bump();
                    self.literal(c);
                    Some(c)
                }
            };
            let was_range = range_from.is_some();
            if let (Some(from), Some(to)) = (range_from.take(), item)
                && from <= '\n'
                && '\n' <= to
            {
                self.info.may_match_line_break = true;
            }
            // After a range, a `-` is literal (`[a-c-e]`).
            previous = if was_range { None } else { item };
        }
        // An unclosed class is a compile error.
        let _ = start;
        Ok(())
    }

    /// Checks a `[` inside a class: it must start a POSIX class.
    fn class_bracket(&mut self, at: usize) -> ScanResult<()> {
        let rest = self.rest();
        if rest.starts_with("[=") || rest.starts_with("[.") {
            return Err((at, Construct::PosixCollation));
        }
        let Some(len) = super::posix_class_len(rest) else {
            return Err((at, Construct::NestedClass));
        };
        let inner = rest.get(2..len - 2).unwrap_or("");
        let (negated, name) = match inner.strip_prefix('^') {
            Some(name) => (true, name),
            None => (false, inner),
        };
        if !POSIX_CLASSES.contains(&name) {
            return Err((at, Construct::UnknownPosixClass));
        }
        if negated || matches!(name, "space" | "cntrl" | "ascii") {
            self.info.may_match_line_break = true;
        }
        self.pos += len;
        Ok(())
    }
}

/// How the braces after `{` read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Braces {
    /// A quantifier.
    Quantifier,
    /// A quantifier with blanks inside, which Perl reads as a quantifier and fancy-regex as
    /// literal text.
    Blanks,
    /// A comment inside the braces.
    Comment,
    /// `{,}`.
    Empty,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::search::{CaseRule, Pattern};
    use proptest::prelude::*;

    proptest! {
        /// Validation and compilation never panic, whatever the pattern; a pattern that
        /// compiles was first accepted by validation.
        #[test]
        fn validation_and_compilation_never_panic(
            pattern in "([\\[\\](){}?*+|^$.:<>=!&~,# PpgkNRQEhvuUxXcobBAzZGK0-9a-f-]|\\\\|\\PC){0,24}"
        ) {
            let validated = validate(&pattern);
            let compiled = Pattern::new(&pattern, CaseRule::default());
            prop_assert!(compiled.is_err() || validated.is_ok());
        }
    }

    fn rejected(pattern: &str) -> Construct {
        match validate(pattern) {
            Err(PatternError::Unsupported { construct, .. }) => construct,
            other => panic!("{pattern:?} was not rejected: {other:?}"),
        }
    }

    fn accepted(pattern: &str) -> PatternInfo {
        match validate(pattern) {
            Ok(info) => info,
            Err(error) => panic!("{pattern:?} was rejected: {error}"),
        }
    }

    // AGENTS.md §10.1: constructs whose meaning differs from Perl.

    #[test]
    fn h_escapes_are_rejected_outside_and_inside_classes() {
        assert_eq!(
            rejected(r"a\hb"),
            Construct::HexDigitEscape { negated: false }
        );
        assert_eq!(rejected(r"\H"), Construct::HexDigitEscape { negated: true });
        assert_eq!(
            rejected(r"[\h]"),
            Construct::HexDigitEscape { negated: false }
        );
        accepted(r"\\h");
        accepted(r"[\\h]");
        accepted("[h]");
    }

    #[test]
    fn v_escape_is_rejected_outside_and_inside_classes() {
        assert_eq!(rejected(r"\v"), Construct::VerticalTabEscape);
        assert_eq!(rejected(r"[a\v]"), Construct::VerticalTabEscape);
        assert_eq!(rejected(r"\V"), Construct::NotVerticalSpace);
        accepted(r"\\v");
        accepted(r"\x0B");
    }

    #[test]
    fn angle_escapes_are_rejected_outside_classes_only() {
        assert_eq!(rejected(r"\<word"), Construct::WordBoundaryEscape);
        assert_eq!(rejected(r"word\>"), Construct::WordBoundaryEscape);
        // Inside a class, \< is a literal < in Perl and fancy-regex alike.
        accepted(r"[\<\>]");
        accepted(r"\\<");
        accepted("<a>");
    }

    #[test]
    fn case_modifiers_and_quoting_are_rejected() {
        assert_eq!(rejected(r"\u00E9"), Construct::CaseModifier('u'));
        assert_eq!(rejected(r"\U0001F600"), Construct::CaseModifier('U'));
        assert_eq!(rejected(r"[\u0041]"), Construct::CaseModifier('u'));
        assert_eq!(rejected(r"\lx"), Construct::CaseModifier('l'));
        assert_eq!(rejected(r"\Lx\E"), Construct::CaseModifier('L'));
        assert_eq!(rejected(r"\Q.\E"), Construct::Quoting);
        accepted(r"\\u00E9");
    }

    #[test]
    fn crlf_flag_and_recursion_are_rejected() {
        assert_eq!(rejected("(?R)"), Construct::Recursion);
        assert_eq!(rejected("(?iR)"), Construct::InlineFlag('R'));
        assert_eq!(rejected("(a)(?1)"), Construct::Recursion);
        assert_eq!(rejected("(a)(?-1)"), Construct::Recursion);
        assert_eq!(rejected("(a)(?+1)"), Construct::Recursion);
        assert_eq!(rejected("(?<n>a)(?&n)"), Construct::Recursion);
        accepted(r"\(?R\)");
    }

    #[test]
    fn class_set_operations_are_rejected() {
        assert_eq!(rejected("[a&&b]"), Construct::ClassSetOperation);
        assert_eq!(rejected("[a--b]"), Construct::ClassSetOperation);
        assert_eq!(rejected("[a~~b]"), Construct::ClassSetOperation);
        // Outside a class, or escaped, they are literal.
        accepted("a&&b--c~~d");
        accepted(r"[a\&&b]");
        accepted(r"[a\-\-b]");
        accepted("[a-b]");
        accepted("[-a]");
        accepted("[a-]");
    }

    #[test]
    fn nested_and_unknown_posix_classes_are_rejected() {
        assert_eq!(rejected("[a[b]]"), Construct::NestedClass);
        assert_eq!(rejected("[[:foo:]]"), Construct::UnknownPosixClass);
        assert_eq!(rejected("[[=a=]]"), Construct::PosixCollation);
        assert_eq!(rejected("[[.a.]]"), Construct::PosixCollation);
        accepted("[[:alpha:]]");
        accepted("[[:^digit:]x]");
        accepted(r"[\[]");
        accepted("[]a]");
        accepted("[^]a]");
    }

    // AGENTS.md §10.1: fancy-regex syntax that is not Perl syntax.

    #[test]
    fn python_groups_and_subroutine_calls_are_rejected() {
        assert_eq!(rejected("(?P<n>a)"), Construct::PythonGroup);
        assert_eq!(rejected("(?P=n)"), Construct::PythonGroup);
        assert_eq!(rejected("(?P>n)"), Construct::PythonGroup);
        assert_eq!(rejected(r"(a)\g<1>"), Construct::SubroutineCall);
        assert_eq!(rejected(r"(?<n>a)\g<n>"), Construct::SubroutineCall);
        assert_eq!(rejected(r"(a)\g'1'"), Construct::SubroutineCall);
    }

    #[test]
    fn fancy_regex_only_escapes_and_flags_are_rejected() {
        assert_eq!(rejected("(?~abc)"), Construct::AbsentRepeater);
        assert_eq!(rejected(r"\O"), Construct::AnyCharacterEscape);
        assert_eq!(rejected("(?U)a*"), Construct::InlineFlag('U'));
        assert_eq!(rejected("(?-u)a"), Construct::UnicodeOff);
        assert_eq!(rejected(r"\b{start}"), Construct::BoundaryType);
        assert_eq!(rejected(r"\b{end}"), Construct::BoundaryType);
        assert_eq!(rejected(r"\b{start-half}"), Construct::BoundaryType);
        assert_eq!(rejected(r"\b{end-half}"), Construct::BoundaryType);
        accepted("(?u)a");
        accepted(r"\b\B");
    }

    // AGENTS.md §10.1: Perl constructs that fancy-regex lacks, named.

    #[test]
    fn perl_constructs_fancy_regex_lacks_are_named() {
        assert_eq!(rejected(r"\Q.\E"), Construct::Quoting);
        assert_eq!(rejected("(a)(?1)"), Construct::Recursion);
        assert_eq!(rejected("(?<n>a)(?&n)"), Construct::Recursion);
        assert_eq!(rejected(r"(a)\g{1}"), Construct::GBackreference);
        assert_eq!(rejected(r"(?<n>a)\k{n}"), Construct::BraceBackreference);
        assert_eq!(rejected(r"\V"), Construct::NotVerticalSpace);
        assert_eq!(rejected(r"\b{wb}"), Construct::BoundaryType);
        assert_eq!(rejected("(?|a|b)"), Construct::BranchReset);
        assert_eq!(rejected(r"\cJ"), Construct::ControlEscape);
        assert_eq!(rejected(r"\o{12}"), Construct::OctalEscape);
        assert_eq!(rejected(r"\012"), Construct::OctalEscape);
        assert_eq!(rejected(r"\0"), Construct::OctalEscape);
        assert_eq!(rejected(r"\N{U+41}"), Construct::NamedCharacter);
        assert_eq!(rejected(r"\X"), Construct::GraphemeCluster);
        assert_eq!(rejected(r"\C"), Construct::SingleByte);
        assert_eq!(rejected("(?^i)a"), Construct::CaretFlags);
        assert_eq!(rejected("(?n)(a)"), Construct::InlineFlag('n'));
        assert_eq!(rejected("(?xx)a"), Construct::DoubleExtended);
        assert_eq!(rejected("a(*ACCEPT)b"), Construct::ControlVerb);
        assert_eq!(rejected("(?(?=a)a|b)"), Construct::Condition);
    }

    // Differences found by testing fancy-regex 0.21 against Perl.

    #[test]
    fn constructs_found_to_differ_are_rejected() {
        // fancy-regex reads \g1 as a subroutine call: (a|b)\g1 matches "ab".
        assert_eq!(rejected(r"(a|b)\g1"), Construct::GBackreference);
        assert_eq!(rejected(r"(a|b)\g-1"), Construct::GBackreference);
        // fancy-regex's \Z matches before any number of final line breaks.
        assert_eq!(rejected(r"a\Z"), Construct::EndBeforeLineBreak);
        assert_eq!(rejected("(?(R)a|b)"), Construct::Condition);
        assert_eq!(rejected("(?(DEFINE)a)"), Construct::Condition);
        assert_eq!(rejected("(?<n>a)(?(n)b|c)"), Construct::Condition);
        assert_eq!(rejected("a{2}{3}"), Construct::NestedQuantifier);
        assert_eq!(rejected("a*{3}"), Construct::NestedQuantifier);
        assert_eq!(rejected("a{ 1 }"), Construct::QuantifierBlanks);
        assert_eq!(rejected("(?x)a{\n3}"), Construct::QuantifierBlanks);
        // Finding H-7: fancy-regex reads `a{,}` as `a*`; Perl reads it as text.
        assert_eq!(rejected("a{,}"), Construct::EmptyQuantifier);
        assert_eq!(rejected("a{ , }"), Construct::EmptyQuantifier);
        // fancy-regex skips a comment inside braces and reads a quantifier.
        assert_eq!(rejected("a{(?#c)3}"), Construct::QuantifierComment);
        assert_eq!(rejected("a{3,(?#c)}"), Construct::QuantifierComment);
        assert_eq!(rejected("(?x)a{#c\n3}"), Construct::QuantifierComment);
        // fancy-regex goes past `\)` in a comment: what follows was not checked.
        assert_eq!(rejected(r"(?#\)[)(?U)a*]"), Construct::CommentEscape);
        assert_eq!(rejected(r"(?#\)[)(?s).]"), Construct::CommentEscape);
        assert_eq!(rejected(r"(?#a\\\)b)"), Construct::CommentEscape);
        assert_eq!(rejected("(?<a-b>x)"), Construct::GroupName);
        assert_eq!(rejected("(?<1a>x)"), Construct::GroupName);
        assert_eq!(rejected(r"(?<n>x)\k<n-1>"), Construct::GroupName);
    }

    #[test]
    fn the_supported_subset_is_accepted() {
        for pattern in [
            r"foo.bar",
            r"[[:alpha:]]+\d\w\s\D\W\S",
            r"\p{L}\pL\P{Lu}\p{^L}",
            r"\t\n\e\x{263A}\x41\r\f\a",
            r"a*?b+?c??d*+e++f?+g{1,3}h{2}i{,3}j{2,}",
            r"^\A\z$\b\B\G\Kx",
            r"(a)(?:b)(?<name>c)(?'q'd)(?>e)",
            r"(a)\1\k<name>(?<name>b)\k'name'",
            r"(?=a)(?!b)(?<=c)(?<!d)",
            r"(a)?(?(1)b|c)(?<n>x)?(?(<n>)y|z)(?('n')y|z)",
            r"(*FAIL)|(*F)|\R|\N",
            r"(?i)a(?m)b(?s)c(?x) d (?-i)e(?i:f)",
            r"(?#a comment)x",
            r"(?#a \b \\)x",
            r"a(?#c){3}",
            r"a{,5}",
            "(?x)a{3} # comment",
            r"\/\-\@\%\ \.",
            "a{foo}",
            "{",
        ] {
            accepted(pattern);
        }
    }

    #[test]
    fn line_breaks_are_detected_conservatively() {
        for pattern in [
            r"a\nb",
            r"\s",
            r"\S",
            r"\W",
            r"\D",
            r"\R",
            r"[^a]",
            r"\p{L}",
            r"\x0A",
            r"\x{a}",
            r"[\x00-\x7f]",
            r"[[:space:]]",
            r"[[:^alpha:]]",
            r"(?s).",
            "a\nb",
            // Finding H-7: `\b` in a class is a backspace, and the range holds `\n`.
            r"[\b-\r]",
            r"[\x08-\r]",
        ] {
            assert!(accepted(pattern).may_match_line_break, "{pattern:?}");
        }
        for pattern in [
            r"abc",
            r"a.b",
            r"\w+\d",
            r"[a-z]",
            r"(?s:x).",
            r"[[:alpha:]]",
            r"\N",
            r"[\b]",
            r"[\b-\t]",
        ] {
            assert!(!accepted(pattern).may_match_line_break, "{pattern:?}");
        }
        assert!(accepted(r"\Aa").anchors_text);
        assert!(accepted(r"a\z").anchors_text);
        assert!(accepted("^a$").is_line_local());
        // A look-behind that may cross a line break needs the text before a line.
        assert!(accepted("(?<=a)b").looks_behind && accepted("(?<=a)b").searches_from_line());
        assert!(!accepted(r"(?<!\s)b").searches_from_line());
        assert!(!accepted(r"\Ab").searches_from_line());
        assert!(!accepted("(?<n>a)").looks_behind);
    }

    #[test]
    fn uppercase_letters_in_escapes_and_names_do_not_count() {
        assert!(accepted("Foo").has_uppercase);
        assert!(accepted("[A-Z]").has_uppercase);
        assert!(!accepted(r"\S\W\D\p{Lu}\P{L}(?<Name>x)\k<Name>").has_uppercase);
        assert!(!accepted("(?i)foo").has_uppercase);
        assert!(!accepted("[[:upper:]]").has_uppercase);
        assert!(!accepted(r"\x{4F}").has_uppercase);
        assert!(accepted(r"\x{4F}A").has_uppercase);
        // A comment under (?x) is not part of the pattern.
        assert!(!accepted("(?x)a # Comment").has_uppercase);
    }

    #[test]
    fn rejections_report_the_position_and_name_the_construct() {
        let error = validate(r"ab\h").err();
        let Some(PatternError::Unsupported { position, .. }) = &error else {
            panic!("not rejected");
        };
        assert_eq!(*position, 2);
        let message = error.map(|e| e.to_string()).unwrap_or_default();
        assert!(message.contains(r"\h is not supported"), "{message}");
        assert!(message.contains("position 2"), "{message}");
    }

    #[test]
    fn delimiters_and_classes_with_brackets_are_scanned_correctly() {
        // A `]` first in a class is literal, so the class runs to the second `]`.
        assert_eq!(
            rejected(r"[]\h]"),
            Construct::HexDigitEscape { negated: false }
        );
        // An escaped `]` does not end the class.
        assert_eq!(rejected(r"[\]&&]"), Construct::ClassSetOperation);
        // After the class ends, \< is outside it.
        assert_eq!(rejected(r"[<]\<"), Construct::WordBoundaryEscape);
    }
}
