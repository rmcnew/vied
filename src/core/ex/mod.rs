//! Ex commands (design §7.1, `:help cmdline.txt`).
//!
//! A command line holds one or more commands separated by `|`. [`parse_command`] reads the
//! first: `:[range]command[!] [arguments]`, as Vim's `do_one_cmd()` does. It parses the range
//! ([`range`]), looks the name up in the registry ([`commands()`]) with Vim's abbreviation rules,
//! and splits the arguments the way the command wants them: `++opt` and `+cmd` arguments, a
//! register and a count, and where `|` and `"` end them (`:help :bar`). It returns the parsed
//! command and the rest of the line, which the editor parses after running the command, so
//! that ranges of later commands see the changes of earlier ones. The editor evaluates the
//! range and carries the command out; this module has no editor state.

pub mod commands;
pub mod range;
pub mod sort;
pub mod substitute;

use crate::core::registers::RegisterName;
use crate::core::search::find_delimiter;

use commands::flags;
pub use commands::{
    CommandId, CommandSpec, ListJump, ListKind, MapAction, MapModes, commands, find_command,
};
pub use range::{AddressContext, LineRange, Range};

/// An error in an ex command, with Vim's message and number where one exists.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExError {
    /// No command has this name.
    #[error("E492: Not an editor command: {line}")]
    NotACommand {
        /// The command line as typed.
        line: String,
    },
    /// The command does not take `!`.
    #[error("E477: No ! allowed")]
    NoBangAllowed,
    /// The command does not take a range.
    #[error("E481: No range allowed")]
    NoRangeAllowed,
    /// The command takes no arguments, but some were given.
    #[error("E488: Trailing characters: {args}")]
    TrailingCharacters {
        /// The unexpected text.
        args: String,
    },
    /// The command needs an argument.
    #[error("E471: Argument required")]
    ArgumentRequired,
    /// An argument is not valid for the command.
    #[error("E474: Invalid argument")]
    InvalidArgument,
    /// An argument is not valid for the command, with the argument.
    #[error("E475: Invalid argument: {arg}")]
    InvalidArgumentValue {
        /// The argument.
        arg: String,
    },
    /// A count of zero was given where a positive one is needed.
    #[error("E939: Positive count required")]
    PositiveCountRequired,
    /// More than one file name was given.
    #[error("E172: Only one file name allowed")]
    OnlyOneFileName,
    /// A line number is outside the buffer.
    #[error("E16: Invalid range")]
    InvalidRange,
    /// An address could not be read.
    #[error("E14: Invalid address")]
    InvalidAddress,
    /// A `\` in an address is not followed by `/`, `?`, or `&`.
    #[error("E10: \\ should be followed by /, ? or &")]
    BackslashAddress,
    /// A line number is too large.
    #[error("E1247: Line number out of range")]
    LineNumberOutOfRange,
    /// A mark used in a range cannot be used.
    #[error(transparent)]
    Mark(#[from] crate::core::marks::MarkError),
    /// An argument of `:set` is wrong.
    #[error(transparent)]
    Set(#[from] crate::core::options::set::SetError),
    /// A mapping command failed.
    #[error(transparent)]
    Map(#[from] crate::core::keymap::MapError),
    /// A pattern used in a range does not match.
    #[error("E486: Pattern not found: {pattern}")]
    PatternNotFound {
        /// The pattern.
        pattern: String,
    },
    /// A search went past the end of the buffer without 'wrapscan'.
    #[error("E385: Search hit BOTTOM without match for: {pattern}")]
    HitBottom {
        /// The pattern.
        pattern: String,
    },
    /// A search went past the start of the buffer without 'wrapscan'.
    #[error("E384: Search hit TOP without match for: {pattern}")]
    HitTop {
        /// The pattern.
        pattern: String,
    },
    /// There is no previous search or substitute pattern.
    #[error("E35: No previous regular expression")]
    NoPreviousPattern,
    /// A pattern could not be used.
    #[error(transparent)]
    Pattern(#[from] crate::core::search::PatternError),
    /// `*` or `#` found no text under the cursor.
    #[error("E348: No string under cursor")]
    NoStringUnderCursor,
    /// `gd` found no identifier under the cursor.
    #[error("E349: No identifier under cursor")]
    NoIdentifierUnderCursor,
    /// A letter was used to delimit a pattern.
    #[error("E146: Regular expressions can't be delimited by letters")]
    LetterDelimiter,
    /// `:g` was given no pattern.
    #[error("E148: Regular expression missing from :global")]
    GlobalPatternMissing,
    /// `:g` with a range was run by `:g`.
    #[error("E147: Cannot do :global recursive with a range")]
    GlobalRecursive,
    /// A pattern has no closing delimiter where one is needed.
    #[error("E654: Missing delimiter after search pattern: {pattern}")]
    MissingDelimiter {
        /// The pattern.
        pattern: String,
    },
    /// A replacement string cannot be used with its pattern.
    #[error(transparent)]
    Replacement(#[from] crate::core::search::ReplacementError),
    /// `:help` found no tag for the subject.
    #[error("E149: Sorry, no help for {topic}")]
    NoHelp {
        /// The subject as given.
        topic: String,
    },
    /// `:help!` without a subject outside a help buffer (`:help E478`).
    #[error("E478: Don't panic!")]
    DontPanic,
    /// `CTRL-]` outside a help buffer: vied has no tags files.
    #[error("E433: No tags file")]
    NoTagsFile,
    /// `CTRL-]` outside a help buffer found no tag for the identifier.
    #[error("E426: Tag not found: {tag}")]
    TagNotFound {
        /// The identifier.
        tag: String,
    },
    /// A `+cmd` argument (`:e +10 file`), which no command takes.
    #[error("vied: +{command} is not supported; a file name that starts with + needs ./")]
    CommandArgument {
        /// The command, `$` for `+` alone.
        command: String,
    },
    /// `CTRL-T` cannot go back.
    #[error(transparent)]
    TagStack(#[from] crate::core::marks::TagStackError),
}

/// Options given with `++` before a file name (`:help ++opt`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileOptions {
    /// `++enc={name}` (or `++encoding`).
    pub encoding: Option<String>,
    /// `++ff={format}` (or `++fileformat`).
    pub fileformat: Option<String>,
    /// `++bin` (`Some(true)`) or `++nobin` (`Some(false)`).
    pub binary: Option<bool>,
    /// `++edit`.
    pub edit: bool,
}

impl FileOptions {
    /// Returns `true` if no option was given.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// One ex command, parsed but not run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedCommand {
    /// The range, not yet evaluated.
    pub range: Range,
    /// The command; `None` for a range alone (`:12`) or an empty line.
    pub spec: Option<&'static CommandSpec>,
    /// Whether `!` followed the name.
    pub bang: bool,
    /// The arguments, with `\|` turned into `|` and comments removed.
    pub args: String,
    /// The register given after the name (`:d a`).
    pub register: Option<RegisterName>,
    /// The count given after the name (`:d 3`).
    pub count: Option<usize>,
    /// `++opt` arguments.
    pub file_options: FileOptions,
    /// A `+cmd` argument (`:e +10 file`); `+` alone gives `$`.
    pub command_arg: Option<String>,
    /// For `:<` and `:>`, the number of `<` or `>` typed.
    pub amount: usize,
    /// `:w >> {file}`: append.
    pub append: bool,
    /// `:w !{cmd}` and `:r !{cmd}`: the argument is a shell command.
    pub filter: bool,
}

impl ParsedCommand {
    /// Returns the command's identifier, if there is a command.
    #[must_use]
    pub fn id(&self) -> Option<CommandId> {
        self.spec.map(CommandSpec::id)
    }
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// Skips leading `:` characters and blanks, as Vim does before a range and before a name.
fn skip_colons(text: &str) -> &str {
    text.trim_start_matches(|c: char| c == ':' || is_blank(c))
}

/// Where the command name starts in `text`, whose range ends at `rest`: as Vim's
/// `do_one_cmd()` looks it up, after what `skip_range()` takes for the range, which can lie
/// past the range read. What lies between is ignored, as in Vim: `:2.d` and `:/a/\/d` delete
/// line 2 (review finding L-4).
fn command_text<'a>(text: &'a str, rest: &'a str) -> &'a str {
    let at = range::skip_range(text);
    if at.len() < rest.len() { at } else { rest }
}

/// Splits the command name from the rest (Vim's `find_ex_command()`).
fn command_name(text: &str) -> (&str, &str) {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return ("", text);
    };
    let split = |len: usize| (text.get(..len).unwrap_or(""), text.get(len..).unwrap_or(""));
    // `:k{a-z}` sets a mark without a space (`:help :k`).
    if first == 'k' && !text.starts_with("kee") {
        return split(1);
    }
    // `:s` followed directly by a flag (`:sg`, `:sc`, `:si`, `:sI`, `:sr`), except where
    // another command begins so, as in Vim's find_ex_command().
    if first == 's' && substitute_with_flags(text) {
        return split(1);
    }
    if first.is_ascii_uppercase() {
        // vied's own commands are capitalized and may contain digits.
        let len = text
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(text.len());
        return split(len);
    }
    if first.is_ascii_alphabetic() {
        let len = text
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(text.len());
        return split(len);
    }
    if "@*!=><&~#".contains(first) {
        return split(first.len_utf8());
    }
    ("", text)
}

/// Returns `true` if `text`, which begins with `s`, is `:s` followed by its flags: Vim's
/// exceptions for `:scriptnames`, `:scscope`, `:simalt`, `:sign`, `:silent`, and `:srewind`.
fn substitute_with_flags(text: &str) -> bool {
    let b = text.as_bytes();
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    match at(1) {
        b'c' => at(2) != b's' && at(2) != b'r' && (at(3) != b'i' || at(4) != b'p'),
        b'g' | b'I' => true,
        b'i' => at(2) != b'm' && at(2) != b'l' && at(2) != b'g',
        b'r' => at(2) != b'e',
        _ => false,
    }
}

/// Parses the first command of a command line and returns it with the text after its `|`,
/// if another command follows.
///
/// # Errors
///
/// Returns [`ExError`] for a malformed range, an unknown command, a `!` or range the command
/// does not take, a missing or extra argument, an invalid `++opt`, or a zero count.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::ex::{CommandId, parse_command};
/// use vied::core::registers::RegisterName;
///
/// let (command, next) = parse_command(":2,3d a | q!")?;
/// assert_eq!(command.id(), Some(CommandId::Delete));
/// assert_eq!(command.register, RegisterName::from_char('a'));
/// assert_eq!(next, Some(" q!"));
///
/// let (command, next) = parse_command("g/x/d | p")?;
/// assert_eq!(command.args, "/x/d | p");
/// assert_eq!(next, None);
/// # Ok(())
/// # }
/// ```
pub fn parse_command(line: &str) -> Result<(ParsedCommand, Option<&str>), ExError> {
    let not_a_command = || ExError::NotACommand {
        line: line.trim_start_matches(':').trim().to_string(),
    };
    let text = skip_colons(line);
    if text.starts_with('"') {
        // A comment.
        return Ok((ParsedCommand::default(), None));
    }
    let (range, rest) = Range::parse(text)?;
    let rest = skip_colons(rest);
    let mut command = ParsedCommand {
        range,
        ..ParsedCommand::default()
    };
    if rest.is_empty() || rest.starts_with('"') {
        // A range alone moves the cursor (`:12`).
        return Ok((command, None));
    }
    if let Some(next) = rest.strip_prefix('|') {
        // `:|` and `:3|` print the line, as in Vi.
        command.spec = find_command("print");
        return Ok((command, Some(next)));
    }
    let (name, after) = command_name(command_text(text, rest));
    let spec = find_command(name).ok_or_else(not_a_command)?;
    command.spec = Some(spec);
    let mut args = after;
    if spec.id() != CommandId::Substitute
        && let Some(after) = args.strip_prefix('!')
    {
        command.bang = true;
        args = after;
    }
    if !command.range.is_empty() && !spec.accepts_range() {
        return Err(ExError::NoRangeAllowed);
    }
    if command.bang && !spec.accepts_bang() {
        return Err(ExError::NoBangAllowed);
    }
    args = args.trim_start_matches(is_blank);
    if spec.has(flags::ARGOPT) {
        while args.starts_with("++") {
            args = file_option(args, &mut command.file_options)?;
        }
    }
    match spec.id() {
        CommandId::Write | CommandId::Update => {
            if let Some(after) = args.strip_prefix('>') {
                let after = after
                    .strip_prefix('>')
                    .ok_or(ExError::InvalidArgumentValue { arg: args.into() })?;
                command.append = true;
                args = after.trim_start_matches(is_blank);
            } else if spec.id() == CommandId::Write
                && let Some(after) = args.strip_prefix('!')
            {
                command.filter = true;
                args = after;
            }
        }
        CommandId::Read => {
            if command.bang {
                command.bang = false;
                command.filter = true;
            } else if let Some(after) = args.strip_prefix('!') {
                command.filter = true;
                args = after;
            }
        }
        CommandId::ShiftLeft | CommandId::ShiftRight => {
            command.amount = 1;
            let c = name.chars().next().unwrap_or('>');
            while let Some(after) = args.strip_prefix(c) {
                command.amount = command.amount.saturating_add(1);
                args = after;
            }
            args = args.trim_start_matches(is_blank);
        }
        _ => {}
    }
    if spec.has(flags::CMDARG) && !command.filter {
        args = command_arg(args, &mut command.command_arg);
    }
    let (mut body, next) = split_arguments(spec, args, command.filter);
    // As in Vim's separate_nextcmd(), only commands that `|` ends lose trailing blanks:
    // `:s/a/b ` replaces with "b ".
    if spec.bar_separates() && !spec.has(flags::NOTRLCOM) && !command.filter {
        trim_trailing_blanks(&mut body);
    }
    let mut body_rest: &str = &body;
    if spec.has(flags::REGSTR) && !body_rest.is_empty() {
        let writing = spec.id() != CommandId::Put;
        let digit_is_count = spec.has(flags::COUNT);
        if let Some(c) = body_rest.chars().next()
            && !(digit_is_count && c.is_ascii_digit())
            && let Some(register) = RegisterName::from_char(c)
            && (!writing || register.is_writable())
        {
            command.register = Some(register);
            body_rest = body_rest.get(c.len_utf8()..).unwrap_or("");
            body_rest = body_rest.trim_start_matches(is_blank);
        }
    }
    if spec.has(flags::COUNT) && body_rest.starts_with(|c: char| c.is_ascii_digit()) {
        let end = body_rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(body_rest.len());
        let digits = body_rest.get(..end).unwrap_or("");
        let n = digits.parse::<usize>().unwrap_or(usize::MAX);
        if n == 0 && !spec.has(flags::ZEROR) {
            return Err(ExError::PositiveCountRequired);
        }
        command.count = Some(n);
        body_rest = body_rest
            .get(end..)
            .unwrap_or("")
            .trim_start_matches(is_blank);
    }
    if !spec.has(flags::EXTRA) && !body_rest.is_empty() {
        return Err(ExError::TrailingCharacters {
            args: body_rest.to_string(),
        });
    }
    if spec.has(flags::NEEDARG) && body_rest.is_empty() {
        return Err(ExError::ArgumentRequired);
    }
    command.args = body_rest.to_string();
    Ok((command, next))
}

/// Parses one `++opt` argument and returns the text after it (`:help ++opt`).
fn file_option<'a>(text: &'a str, options: &mut FileOptions) -> Result<&'a str, ExError> {
    let body = text.get(2..).unwrap_or("");
    let end = body.find(is_blank).unwrap_or(body.len());
    let word = body.get(..end).unwrap_or("");
    let rest = body.get(end..).unwrap_or("").trim_start_matches(is_blank);
    let (key, value) = match word.split_once('=') {
        Some((key, value)) => (key, Some(value)),
        None => (word, None),
    };
    match (key, value) {
        ("bin" | "binary", None) => options.binary = Some(true),
        ("nobin" | "nobinary", None) => options.binary = Some(false),
        ("edit", None) => options.edit = true,
        ("enc" | "encoding", Some(value)) if !value.is_empty() => {
            options.encoding = Some(value.to_ascii_lowercase());
        }
        ("ff" | "fileformat", Some(value @ ("unix" | "dos" | "mac"))) => {
            options.fileformat = Some(value.to_string());
        }
        _ => return Err(ExError::InvalidArgument),
    }
    Ok(rest)
}

/// Takes a `+cmd` argument from the start of `text` (`:help +cmd`): it ends at the first
/// blank that is not escaped with a backslash, and the backslashes are removed. `+` alone
/// stands for `$`.
fn command_arg<'a>(text: &'a str, out: &mut Option<String>) -> &'a str {
    let Some(body) = text.strip_prefix('+') else {
        return text;
    };
    if body.is_empty() || body.starts_with(is_blank) {
        *out = Some("$".to_string());
        return body.trim_start_matches(is_blank);
    }
    let mut command = String::new();
    let mut chars = body.char_indices();
    let mut end = body.len();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some((_, next)) => command.push(next),
                None => command.push('\\'),
            },
            c if is_blank(c) => {
                end = i;
                break;
            }
            c => command.push(c),
        }
    }
    *out = Some(command);
    body.get(end..).unwrap_or("").trim_start_matches(is_blank)
}

/// Splits a command's arguments from the next command, as Vim's `separate_nextcmd()` does for
/// commands where `|` ends the arguments, and as `:s`, `:&`, `:~`, and `:sort` do themselves.
/// Other commands take the rest of the line.
fn split_arguments<'a>(
    spec: &CommandSpec,
    args: &'a str,
    filter: bool,
) -> (String, Option<&'a str>) {
    match spec.id() {
        CommandId::Substitute
        | CommandId::SubstituteRepeat
        | CommandId::SubstituteRepeatLastPattern => {
            let end = substitute_end(args, spec.id() == CommandId::Substitute);
            // Text after the count, up to a `|`, stays in the arguments, for E488; a comment
            // takes the rest of the line (Vim's do_sub()).
            let rest = args.get(end..).unwrap_or("");
            if rest.trim_start_matches(is_blank).starts_with('"') {
                return (args.to_string(), None);
            }
            let tail = rest
                .find('|')
                .map_or(rest, |bar| rest.get(..bar).unwrap_or(""));
            return split_at_bar(args, end + tail.trim_end_matches(is_blank).len());
        }
        CommandId::Sort => {
            let end = sort_end(args);
            return split_at_bar(args, end);
        }
        _ => {}
    }
    if !spec.bar_separates() || filter {
        return (args.to_string(), None);
    }
    let keep_ctrl_v = matches!(spec.id(), CommandId::Map(..));
    let comments = !spec.has(flags::NOTRLCOM);
    let mut body = String::with_capacity(args.len());
    let mut chars = args.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\u{16}' => {
                // CTRL-V quotes the next character.
                if keep_ctrl_v {
                    body.push(c);
                }
                if let Some((_, next)) = chars.next() {
                    body.push(next);
                }
            }
            '|' | '\n' => {
                if body.ends_with('\\') {
                    // `\|` stands for the bar itself.
                    body.pop();
                    body.push(c);
                    continue;
                }
                return (body, Some(args.get(i + 1..).unwrap_or("")));
            }
            '"' if comments => {
                if body.ends_with('\\') {
                    body.pop();
                    body.push(c);
                    continue;
                }
                return (body, None);
            }
            c => body.push(c),
        }
    }
    (body, None)
}

/// Splits `args` at byte `end`: the text before is the argument, and a `|` after it ends the
/// command.
fn split_at_bar(args: &str, end: usize) -> (String, Option<&str>) {
    let body = args.get(..end).unwrap_or(args);
    let rest = args.get(end..).unwrap_or("").trim_start_matches(is_blank);
    let next = rest.strip_prefix('|');
    (body.to_string(), next)
}

/// Returns where the arguments of `:s` (with `pattern`), `:&`, or `:~` end: after the
/// pattern, the replacement, the flags, and the count (`:help :s_flags`).
fn substitute_end(args: &str, pattern: bool) -> usize {
    let mut chars = args.chars();
    let Some(first) = chars.next().filter(|_| pattern) else {
        return flags_end(args, 0);
    };
    if first == '\\' {
        // `\/`, `\?`, and `\&` stand for a pattern and are its delimiter too.
        return match chars.next() {
            Some(delimiter @ ('/' | '?' | '&')) => replacement_end(args, 2, delimiter),
            _ => flags_end(args, 0),
        };
    }
    if first.is_ascii_alphanumeric() || matches!(first, '"' | '|' | ' ' | '\t') {
        return flags_end(args, 0);
    }
    let start = first.len_utf8();
    match find_delimiter(args.get(start..).unwrap_or(""), first) {
        Some(end) => replacement_end(args, start + end + first.len_utf8(), first),
        None => args.len(),
    }
}

/// Where the replacement of `:s` starting at `i` ends, with its flags and count: at the next
/// delimiter not escaped with a backslash.
fn replacement_end(args: &str, i: usize, delimiter: char) -> usize {
    let mut chars = args.get(i..).unwrap_or("").char_indices();
    while let Some((j, c)) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if c == delimiter {
            return flags_end(args, i + j + delimiter.len_utf8());
        }
    }
    args.len()
}

/// Where the flags and the count of `:s` starting at `i` end.
fn flags_end(args: &str, i: usize) -> usize {
    let mut end = args
        .get(i..)
        .unwrap_or("")
        .find(|c: char| !"&cegiInp#lr".contains(c))
        .map_or(args.len(), |n| i + n);
    let after = args.get(end..).unwrap_or("");
    let blanks = after.len() - after.trim_start_matches(is_blank).len();
    let digits = after
        .get(blanks..)
        .unwrap_or("")
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after.len() - blanks);
    if digits > 0 {
        end += blanks + digits;
    }
    end
}

/// Returns where the arguments of `:sort` end: its letters, blanks, and a `/pattern/`
/// (`:help :sort`).
fn sort_end(args: &str) -> usize {
    let mut i = 0;
    while let Some(c) = args.get(i..).and_then(|rest| rest.chars().next()) {
        match c {
            '|' | '"' => return i,
            c if c.is_ascii_alphabetic() || is_blank(c) => i += 1,
            c => {
                let body = args.get(i + c.len_utf8()..).unwrap_or("");
                match find_delimiter(body, c) {
                    Some(end) => i += c.len_utf8() + end + c.len_utf8(),
                    None => return args.len(),
                }
            }
        }
    }
    args.len()
}

/// Removes trailing blanks, except one escaped with a backslash.
fn trim_trailing_blanks(text: &mut String) {
    while text.ends_with(is_blank) {
        let without = text.len() - 1;
        if text.get(..without).is_some_and(|t| t.ends_with('\\')) {
            break;
        }
        text.truncate(without);
    }
}

/// What the end of a command line being typed is, for completion (Vim's
/// `set_one_cmd_context()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionContext {
    /// A command name, which starts at this byte offset.
    Command(usize),
    /// An argument of a command: the word being typed starts at this byte offset.
    Argument(&'static CommandSpec, usize),
    /// Nothing can be completed there.
    Nothing,
}

/// Finds what the end of `line`, a command line being typed, is: a command name, or an
/// argument of a command. Ranges, `!`, and blanks are skipped; after a `|` that ends a
/// command, and after `:vertical`, the next command counts.
///
/// # Examples
///
/// ```
/// use vied::core::ex::{CommandId, CompletionContext, completion_context};
///
/// assert_eq!(completion_context("'<,'>so"), CompletionContext::Command(5));
/// let CompletionContext::Argument(spec, start) = completion_context("set ts=4 sw") else {
///     panic!("an argument");
/// };
/// assert_eq!((spec.id(), start), (CommandId::Set, 9));
/// let edit = |line| match completion_context(line) {
///     CompletionContext::Argument(spec, start) => Some((spec.id(), start)),
///     _ => None,
/// };
/// assert_eq!(edit("e! dir/fi"), Some((CommandId::Edit, 3)));
/// assert_eq!(edit("edit! dir/fi"), Some((CommandId::Edit, 6)));
/// ```
#[must_use]
pub fn completion_context(line: &str) -> CompletionContext {
    let mut offset = 0;
    let mut text = line;
    loop {
        let skip = |text: &str, rest: &str| text.len() - rest.len();
        let rest = skip_colons(text);
        offset += skip(text, rest);
        text = rest;
        if text.starts_with('"') {
            return CompletionContext::Nothing;
        }
        let start = text;
        let Ok((_, rest)) = Range::parse(text) else {
            return CompletionContext::Nothing;
        };
        offset += skip(text, rest);
        text = rest;
        let rest = command_text(start, skip_colons(text));
        offset += skip(text, rest);
        text = rest;
        let (name, after) = command_name(text);
        if after.is_empty() {
            return if name.chars().all(|c| c.is_ascii_alphabetic()) {
                CompletionContext::Command(offset)
            } else {
                CompletionContext::Nothing
            };
        }
        let Some(spec) = find_command(name) else {
            return CompletionContext::Nothing;
        };
        offset += name.len();
        let mut args = after;
        if spec.accepts_bang()
            && spec.id() != CommandId::Substitute
            && let Some(rest) = args.strip_prefix('!')
        {
            offset += 1;
            args = rest;
        }
        if !args.starts_with(is_blank) {
            return CompletionContext::Nothing;
        }
        let rest = args.trim_start_matches(is_blank);
        offset += skip(args, rest);
        args = rest;
        if spec.bar_separates()
            && let Some(bar) = unescaped(args, '|')
        {
            offset += bar + 1;
            text = args.get(bar + 1..).unwrap_or("");
            continue;
        }
        if spec.id() == CommandId::Vertical {
            text = args;
            continue;
        }
        // The word being typed starts after the last blank that is not escaped.
        let mut word = 0;
        let mut escaped = false;
        for (i, c) in args.char_indices() {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if is_blank(c) {
                word = i + c.len_utf8();
            }
        }
        return CompletionContext::Argument(spec, offset + word);
    }
}

/// The byte offset of the first `wanted` in `text` that no backslash escapes.
fn unescaped(text: &str, wanted: char) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == wanted {
            return Some(i);
        }
    }
    None
}

/// Parses a file-name argument: one name, in which `\ ` stands for a space (`:help
/// cmdline-special`). Returns `None` for an empty argument.
///
/// # Errors
///
/// Returns [`ExError::OnlyOneFileName`] if the argument holds more than one name.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::ex::file_name;
///
/// assert_eq!(file_name(r"my\ file.txt")?, Some("my file.txt".to_string()));
/// assert!(file_name("a b").is_err());
/// # Ok(())
/// # }
/// ```
pub fn file_name(args: &str) -> Result<Option<String>, ExError> {
    if args.is_empty() {
        return Ok(None);
    }
    let mut name = String::with_capacity(args.len());
    let mut chars = args.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(next) if is_blank(next) || next == '\\' => name.push(next),
                Some(next) => {
                    name.push('\\');
                    name.push(next);
                }
                None => name.push('\\'),
            },
            c if is_blank(c) => return Err(ExError::OnlyOneFileName),
            c => name.push(c),
        }
    }
    Ok(Some(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// The parser never panics, whatever the command line (M2.1).
        #[test]
        fn the_parser_never_panics(
            line in "([0-9.$%,;'<>/?&+ !|\"#*=~^a-z-]|\\\\|\\PC|\t|\n){0,40}"
        ) {
            if let Ok((_, Some(next))) = parse_command(&line) {
                prop_assert!(line.ends_with(next), "the rest is a suffix of the line");
            }
        }
    }

    fn parse(line: &str) -> (ParsedCommand, Option<&str>) {
        match parse_command(line) {
            Ok(parsed) => parsed,
            Err(error) => panic!("{line}: {error}"),
        }
    }

    fn id(line: &str) -> Option<CommandId> {
        parse(line).0.id()
    }

    #[test]
    fn names_bangs_and_ranges() {
        assert_eq!(id("q"), Some(CommandId::Quit));
        let (command, _) = parse(":: q!");
        assert!(command.bang);
        assert_eq!(id("1,$:s/a/b/"), Some(CommandId::Substitute));
        assert_eq!(id("12"), None);
        assert_eq!(id(""), None);
        assert_eq!(id("\" a comment"), None);
        assert_eq!(id("3|"), Some(CommandId::Print));
        assert_eq!(id("ka"), Some(CommandId::Mark));
        assert_eq!(parse("ka").0.args, "a");
        assert_eq!(id("d3"), Some(CommandId::Delete));
        assert_eq!(parse("d3").0.count, Some(3));
        assert_eq!(id("&&"), Some(CommandId::SubstituteRepeat));
        assert_eq!(parse("&&").0.args, "&");
        assert_eq!(id("!ls"), Some(CommandId::Bang));
        assert!(parse("!!").0.bang);
        assert_eq!(id("Config edit"), Some(CommandId::Config));
    }

    #[test]
    fn errors_use_vim_numbers() {
        let error = |line: &str| parse_command(line).map(|_| ()).map_err(|e| e.to_string());
        assert_eq!(
            error("quitter"),
            Err("E492: Not an editor command: quitter".into())
        );
        assert_eq!(
            error("q extra"),
            Err("E488: Trailing characters: extra".into())
        );
        assert_eq!(error("3pwd"), Err("E481: No range allowed".into()));
        assert_eq!(error("marks!"), Err("E477: No ! allowed".into()));
        assert_eq!(error("norm"), Err("E471: Argument required".into()));
        assert_eq!(error("d 0"), Err("E939: Positive count required".into()));
        assert_eq!(error("e ++bogus f"), Err("E474: Invalid argument".into()));
        assert_eq!(error("w > f"), Err("E475: Invalid argument: > f".into()));
    }

    #[test]
    fn bars_end_commands_that_allow_them() {
        let (command, next) = parse("d|d");
        assert_eq!((command.id(), next), (Some(CommandId::Delete), Some("d")));
        let (command, next) = parse(r"e a\|b");
        assert_eq!((command.args.as_str(), next), ("a|b", None));
        let (command, next) = parse("d \" comment | not a command");
        assert_eq!((command.args.as_str(), next), ("", None));
        // `:normal`, `:g`, and `:!` take the bar as part of their argument.
        assert_eq!(parse("norm a|b").0.args, "a|b");
        assert_eq!(parse("!ls | wc").0.args, "ls | wc");
        assert_eq!(parse("g/x/s/a/b/|d").0.args, "/x/s/a/b/|d");
        // `:s` ends after its flags and count; a bar in the pattern or replacement belongs
        // to them.
        let (command, next) = parse("s/a|b/c|d/g 3 | >");
        assert_eq!((command.args.as_str(), next), ("/a|b/c|d/g 3", Some(" >")));
        // Text after the count stays in the arguments, for E488.
        let (command, next) = parse("s/a/b/ 2x | d");
        assert_eq!((command.args.as_str(), next), ("/a/b/ 2x", Some(" d")));
        let (command, next) = parse("s/a/b/ \" comment | d");
        assert_eq!(
            (command.args.as_str(), next),
            ("/a/b/ \" comment | d", None)
        );
        let (command, next) = parse("s#a#b#|d");
        assert_eq!((command.args.as_str(), next), ("#a#b#", Some("d")));
        let (command, next) = parse("&&|d");
        assert_eq!((command.args.as_str(), next), ("&", Some("d")));
        let (command, next) = parse("sort n /x|y/ | d");
        assert_eq!((command.args.as_str(), next), ("n /x|y/ ", Some(" d")));
        // Mappings keep CTRL-V and end at an unescaped bar.
        let (command, next) = parse("map q 10\u{16}|x|unmap q");
        assert_eq!(
            (command.args.as_str(), next),
            ("q 10\u{16}|x", Some("unmap q"))
        );
    }

    #[test]
    fn registers_counts_and_shift_amounts() {
        let (command, _) = parse("y a 3");
        assert_eq!(command.register, RegisterName::from_char('a'));
        assert_eq!(command.count, Some(3));
        // A digit after a command that takes a count is the count, not a register.
        let (command, _) = parse("d 2");
        assert_eq!((command.register, command.count), (None, Some(2)));
        // `:put` takes numbered registers and read-only ones.
        assert_eq!(parse("pu 2").0.register, RegisterName::from_char('2'));
        assert_eq!(parse("pu %").0.register, RegisterName::from_char('%'));
        assert_eq!(parse(">>>").0.amount, 3);
        assert_eq!(parse("< 2").0.count, Some(2));
    }

    #[test]
    fn file_arguments_options_and_commands() {
        let (command, _) = parse("e ++enc=LATIN1 ++ff=dos +10 my\\ file");
        assert_eq!(command.file_options.encoding.as_deref(), Some("latin1"));
        assert_eq!(command.file_options.fileformat.as_deref(), Some("dos"));
        assert_eq!(command.command_arg.as_deref(), Some("10"));
        assert_eq!(file_name(&command.args), Ok(Some("my file".into())));
        assert_eq!(parse("e + f").0.command_arg.as_deref(), Some("$"));
        assert_eq!(parse("e +/a\\ b f").0.command_arg.as_deref(), Some("/a b"));
        // A file name that starts with `+` is written `./+`.
        let (command, _) = parse("e ./+notes.txt");
        assert_eq!(command.command_arg, None);
        assert_eq!(file_name(&command.args), Ok(Some("./+notes.txt".into())));
        let (command, _) = parse("w >> log");
        assert!(command.append);
        assert_eq!(command.args, "log");
        let (command, next) = parse("w !sort | uniq");
        assert!(command.filter);
        assert_eq!((command.args.as_str(), next), ("sort | uniq", None));
        let (command, _) = parse("r! date");
        assert!(command.filter && !command.bang);
        assert_eq!(command.args, "date");
        assert_eq!(file_name("a b"), Err(ExError::OnlyOneFileName));
    }

    #[test]
    fn trailing_blanks_are_removed_unless_escaped() {
        assert_eq!(parse("e f  ").0.args, "f");
        assert_eq!(parse("e f\\ ").0.args, "f\\ ");
    }
}
