//! Error formats (design §15, D30, gap G7): regex patterns that turn lines of program output
//! into quickfix entries.
//!
//! Instead of Vim's scanf-like 'errorformat', a format is a Perl-syntax pattern, validated as
//! search patterns are, with the named groups `file`, `line`, `col`, `end_line`, `end_col`,
//! `type`, and `message`. A format may also have a continuation pattern: lines after a line
//! that the format recognized, which the continuation pattern matches, belong to that entry
//! (a Python traceback gives the code of each frame on the line after it). Their `message`
//! group, or the whole line if there is none, is added to the entry's text on a line of its
//! own, and their other groups fill what the entry lacks.
//!
//! [`OutputParser`] reads output one line at a time and tries the formats in order; the first
//! that matches makes the entry. A line that none recognizes becomes an entry with only text,
//! as in Vim, so that the quickfix window shows all of the output.

use std::sync::Arc;

use super::{Entry, EntryKind};
use crate::core::search::{CaseRule, Pattern, PatternError};

/// The named groups a format may use.
pub const GROUPS: &[&str] = &[
    "file", "line", "col", "end_line", "end_col", "type", "message",
];

/// The built-in formats: name, pattern, and continuation pattern.
const BUILTIN: &[(&str, &str, Option<&str>)] = &[
    // `rg --vimgrep`, `grep -n --column`, and anything else that prints file:line:col:text.
    (
        "vimgrep",
        r"^(?<file>[^:\n]+):(?<line>\d+):(?<col>\d+):(?<message>.*)$",
        None,
    ),
    // `grep -n`: file:line:text.
    (
        "grep",
        r"^(?<file>[^:\n]+):(?<line>\d+):(?<message>.*)$",
        None,
    ),
    // GCC and Clang: `main.c:3:5: error: expected ';'`, the column optional.
    (
        "gcc",
        r"^(?<file>[^:\n]+):(?<line>\d+):(?:(?<col>\d+):)? (?<type>fatal error|error|warning|note|remark): (?<message>.*)$",
        None,
    ),
    // rustc and cargo with `--message-format=short`:
    // `src/main.rs:3:5: error[E0425]: cannot find value`.
    (
        "rustc",
        r"^(?<file>[^:\n]+):(?<line>\d+):(?<col>\d+): (?<type>error|warning|note|help)(?:\[[\w-]+\])?: (?<message>.*)$",
        None,
    ),
    // The Go compiler, `go vet`, and `go test`: `./main.go:3:5: undefined: x`, the column
    // optional, and indented in test output.
    (
        "go",
        r"^\s*(?<file>[^:\s][^:\n]*\.go):(?<line>\d+)(?::(?<col>\d+))?: (?<message>.*)$",
        None,
    ),
    // A Python traceback: `  File "app.py", line 3, in main`, followed by the line of code.
    (
        "python",
        r#"^\s*File "(?<file>[^"\n]+)", line (?<line>\d+)(?:, in (?<message>.*))?$"#,
        Some(r"^\s{4,}(?<message>\S.*)$"),
    ),
    // `tsc`: `src/app.ts(3,5): error TS2322: Type 'string' is not assignable`.
    (
        "typescript",
        r"^(?<file>[^(\n]+)\((?<line>\d+),(?<col>\d+)\): (?<type>error|warning|message) (?<message>TS\d+: .*)$",
        None,
    ),
];

/// The names of the built-in formats.
///
/// # Examples
///
/// ```
/// assert!(vied::core::quickfix::format::builtin_names().any(|n| n == "rustc"));
/// ```
pub fn builtin_names() -> impl Iterator<Item = &'static str> {
    BUILTIN.iter().map(|(name, _, _)| *name)
}

/// The formats `:grep` uses unless `[grep] error_formats` says otherwise.
pub const DEFAULT_GREP_FORMATS: &[&str] = &["vimgrep", "grep"];

/// The formats `:grep` uses when it runs `grep -rnIH -D skip` because `rg` cannot run.
pub const FALLBACK_GREP_FORMATS: &[&str] = &["grep"];

/// The formats `:make` uses unless `[make] error_formats` says otherwise.
pub const DEFAULT_MAKE_FORMATS: &[&str] = &["gcc", "rustc", "go", "python", "typescript"];

/// An error in an error format.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FormatError {
    /// A pattern is not a valid pattern.
    #[error("error format {name}: {source}")]
    Pattern {
        /// The format's name.
        name: String,
        /// What is wrong with the pattern.
        #[source]
        source: PatternError,
    },
    /// A pattern names a group that is not one of [`GROUPS`].
    #[error(
        "error format {name}: unknown group {group}; use file, line, col, end_line, end_col, \
         type, or message"
    )]
    UnknownGroup {
        /// The format's name.
        name: String,
        /// The group.
        group: String,
    },
    /// The pattern has neither a `file` nor a `message` group, so its entries would be empty.
    #[error("error format {name}: the pattern needs a file or a message group")]
    Empty {
        /// The format's name.
        name: String,
    },
    /// No built-in or configured format has the name.
    #[error("unknown error format {name}")]
    Unknown {
        /// The name.
        name: String,
    },
}

/// A compiled error format.
#[derive(Debug, Clone, PartialEq)]
pub struct ErrorFormat {
    name: String,
    pattern: Pattern,
    continuation: Option<Pattern>,
}

impl ErrorFormat {
    /// Validates and compiles a format.
    ///
    /// # Errors
    ///
    /// Returns [`FormatError::Pattern`] if a pattern is not valid (AGENTS.md §10.1),
    /// [`FormatError::UnknownGroup`] if one names a group outside [`GROUPS`], and
    /// [`FormatError::Empty`] if the pattern has neither a `file` nor a `message` group.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use vied::core::quickfix::format::ErrorFormat;
    ///
    /// let format = ErrorFormat::new("mytool", r"^(?<file>[^:]+):(?<line>\d+): (?<message>.*)$", None)?;
    /// assert_eq!(format.name(), "mytool");
    /// assert!(ErrorFormat::new("typo", r"^(?<fil>.*)$", None).is_err());
    /// # Ok(())
    /// # }
    /// ```
    pub fn new(name: &str, pattern: &str, continuation: Option<&str>) -> Result<Self, FormatError> {
        let compile = |text: &str| {
            let pattern =
                Pattern::new(text, CaseRule::default()).map_err(|source| FormatError::Pattern {
                    name: name.to_string(),
                    source,
                })?;
            if let Some(group) = pattern
                .regex()
                .capture_names()
                .flatten()
                .find(|group| !GROUPS.contains(group))
            {
                return Err(FormatError::UnknownGroup {
                    name: name.to_string(),
                    group: group.to_string(),
                });
            }
            Ok(pattern)
        };
        let pattern = compile(pattern)?;
        let has = |group: &str| {
            pattern
                .regex()
                .capture_names()
                .flatten()
                .any(|g| g == group)
        };
        if !has("file") && !has("message") {
            return Err(FormatError::Empty {
                name: name.to_string(),
            });
        }
        let continuation = continuation.map(compile).transpose()?;
        Ok(Self {
            name: name.to_string(),
            pattern,
            continuation,
        })
    }

    /// The built-in format with this name.
    #[must_use]
    pub fn builtin(name: &str) -> Option<Self> {
        let (name, pattern, continuation) = BUILTIN.iter().find(|(n, _, _)| *n == name)?;
        Self::new(name, pattern, *continuation).ok()
    }

    /// Returns the format's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the pattern as written.
    #[must_use]
    pub fn pattern(&self) -> &str {
        self.pattern.as_str()
    }

    /// Returns the continuation pattern as written, if the format has one.
    #[must_use]
    pub fn continuation(&self) -> Option<&str> {
        self.continuation.as_ref().map(Pattern::as_str)
    }
}

/// Resolves format names against the built-in formats and `custom` ones; a custom format
/// with a built-in name replaces it.
///
/// # Errors
///
/// Returns [`FormatError::Unknown`] for a name that neither has.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::quickfix::format::resolve;
///
/// let formats = resolve(&["gcc".to_string(), "python".to_string()], &[])?;
/// assert_eq!(formats.len(), 2);
/// assert!(resolve(&["nope".to_string()], &[]).is_err());
/// # Ok(())
/// # }
/// ```
pub fn resolve(
    names: &[String],
    custom: &[ErrorFormat],
) -> Result<Arc<[ErrorFormat]>, FormatError> {
    names
        .iter()
        .map(|name| {
            custom
                .iter()
                .find(|f| f.name == *name)
                .cloned()
                .or_else(|| ErrorFormat::builtin(name))
                .ok_or_else(|| FormatError::Unknown { name: name.clone() })
        })
        .collect()
}

/// Built-in formats by name; names that are not built in are left out.
fn builtins(names: &[&str]) -> Arc<[ErrorFormat]> {
    names
        .iter()
        .filter_map(|n| ErrorFormat::builtin(n))
        .collect()
}

/// The error formats and output limits of `:grep` and `:make` (`[grep]`, `[make]`).
#[derive(Debug, Clone, PartialEq)]
pub struct QuickfixConfig {
    /// The formats `:grep` uses.
    pub grep_formats: Arc<[ErrorFormat]>,
    /// The formats `:make` uses.
    pub make_formats: Arc<[ErrorFormat]>,
    /// The most output `:grep` keeps, in bytes (design G28).
    pub grep_limit: usize,
    /// The most output `:make` keeps, in bytes (design G28).
    pub make_limit: usize,
}

/// The default output limit of `:grep` and `:make`: 64 MiB.
pub const DEFAULT_JOB_OUTPUT_LIMIT: usize = 64 << 20;

/// How much of one line of output the error formats read, in bytes: only the start of a
/// longer line is parsed, and its entry keeps only that much of its text (the job's buffer
/// keeps the whole line), so that one huge line, such as a match in minified code, never
/// holds up the editor.
pub const MAX_PARSED_LINE: usize = 64 * 1024;

impl Default for QuickfixConfig {
    fn default() -> Self {
        Self {
            grep_formats: builtins(DEFAULT_GREP_FORMATS),
            make_formats: builtins(DEFAULT_MAKE_FORMATS),
            grep_limit: DEFAULT_JOB_OUTPUT_LIMIT,
            make_limit: DEFAULT_JOB_OUTPUT_LIMIT,
        }
    }
}

impl QuickfixConfig {
    /// The formats `:grep` uses when it falls back to `grep -rnIH -D skip`.
    #[must_use]
    pub fn fallback_grep_formats() -> Arc<[ErrorFormat]> {
        builtins(FALLBACK_GREP_FORMATS)
    }
}

/// An entry an error format made, with the file name as the output gave it, which the
/// editor makes into a location.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedEntry {
    /// The file name, as written in the output.
    pub file: Option<String>,
    /// The entry, without its location; `valid` is set when a format recognized the line and
    /// it names a file.
    pub entry: Entry,
}

/// Reads program output one line at a time and makes entries of it.
///
/// An entry recognized by a format with a continuation pattern is held back until a line
/// that does not continue it, or the end of the output ([`OutputParser::finish`]).
#[derive(Debug, Clone)]
pub struct OutputParser {
    formats: Arc<[ErrorFormat]>,
    /// The entry that following lines may continue, and the index of its format.
    open: Option<(usize, ParsedEntry)>,
}

impl OutputParser {
    /// Creates a parser that tries `formats` in order.
    #[must_use]
    pub fn new(formats: Arc<[ErrorFormat]>) -> Self {
        Self {
            formats,
            open: None,
        }
    }

    /// Replaces the formats, for lines read from now on.
    pub fn set_formats(&mut self, formats: Arc<[ErrorFormat]>) {
        self.formats = formats;
    }

    /// Reads one line (without its line break) and returns the entries it completes. Only
    /// the first [`MAX_PARSED_LINE`] bytes of a longer line are read.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::quickfix::format::{OutputParser, QuickfixConfig};
    ///
    /// let mut parser = OutputParser::new(QuickfixConfig::default().make_formats);
    /// let done = parser.line("src/main.rs:3:5: error[E0425]: cannot find value `x`");
    /// assert_eq!(done.len(), 1);
    /// assert_eq!(done[0].file.as_deref(), Some("src/main.rs"));
    /// assert_eq!((done[0].entry.line, done[0].entry.col), (3, 5));
    /// ```
    pub fn line(&mut self, line: &str) -> Vec<ParsedEntry> {
        let line = line
            .get(..line.floor_char_boundary(MAX_PARSED_LINE))
            .unwrap_or(line);
        // A CR before the line break is not part of the line (output from Windows tools).
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some((index, open)) = self.open.as_mut()
            && let Some(continuation) = self
                .formats
                .get(*index)
                .and_then(|f| f.continuation.as_ref())
            && continue_entry(continuation, line, open)
        {
            return Vec::new();
        }
        let mut done: Vec<ParsedEntry> = self.open.take().map(|(_, e)| e).into_iter().collect();
        for (index, format) in self.formats.iter().enumerate() {
            let Some(parsed) = parse_with(&format.pattern, line) else {
                continue;
            };
            if format.continuation.is_some() {
                self.open = Some((index, parsed));
            } else {
                done.push(parsed);
            }
            return done;
        }
        done.push(ParsedEntry {
            file: None,
            entry: Entry::text_only(line),
        });
        done
    }

    /// Ends the output: returns the entry held back for continuation lines, if any.
    pub fn finish(&mut self) -> Option<ParsedEntry> {
        self.open.take().map(|(_, entry)| entry)
    }
}

/// The text of group `name` in `captures`, if it took part in the match.
fn group<'t>(captures: &fancy_regex::Captures<'t, str>, name: &str) -> Option<&'t str> {
    captures.name(name).map(|m| m.as_str())
}

/// A number from a group: 0 if absent or too large.
fn number(captures: &fancy_regex::Captures<'_, str>, name: &str) -> usize {
    group(captures, name).map_or(0, |n| n.parse().unwrap_or(0))
}

/// The entry `pattern` makes of `line`, if it matches. A pattern that reaches the backtrack
/// limit counts as not matching.
fn parse_with(pattern: &Pattern, line: &str) -> Option<ParsedEntry> {
    let captures = pattern.regex().captures(line).ok().flatten()?;
    let file = group(&captures, "file")
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(str::to_string);
    Some(ParsedEntry {
        entry: Entry {
            location: None,
            line: number(&captures, "line"),
            col: number(&captures, "col"),
            end_line: number(&captures, "end_line"),
            end_col: number(&captures, "end_col"),
            kind: group(&captures, "type").map_or(EntryKind::None, EntryKind::from_type),
            text: group(&captures, "message").unwrap_or_default().to_string(),
            valid: file.is_some(),
            ..Entry::default()
        },
        file,
    })
}

/// Adds `line` to `open` if `continuation` matches it: its message on a line of its own, and
/// its other groups where the entry has none. Returns `false` if it does not match.
fn continue_entry(continuation: &Pattern, line: &str, open: &mut ParsedEntry) -> bool {
    let Ok(Some(captures)) = continuation.regex().captures(line) else {
        return false;
    };
    let message = group(&captures, "message").unwrap_or(line);
    if !open.entry.text.is_empty() {
        open.entry.text.push('\n');
    }
    open.entry.text.push_str(message);
    if open.file.is_none()
        && let Some(file) = group(&captures, "file")
            .map(str::trim)
            .filter(|f| !f.is_empty())
    {
        open.file = Some(file.to_string());
        open.entry.valid = true;
    }
    let entry = &mut open.entry;
    for (slot, name) in [
        (&mut entry.line, "line"),
        (&mut entry.col, "col"),
        (&mut entry.end_line, "end_line"),
        (&mut entry.end_col, "end_col"),
    ] {
        if *slot == 0 {
            *slot = number(&captures, name);
        }
    }
    if entry.kind == EntryKind::None
        && let Some(kind) = group(&captures, "type")
    {
        entry.kind = EntryKind::from_type(kind);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parses `output` with the named built-in formats.
    fn parse(names: &[&str], output: &str) -> Vec<ParsedEntry> {
        let mut parser = OutputParser::new(builtins(names));
        let mut entries: Vec<ParsedEntry> = output.lines().flat_map(|l| parser.line(l)).collect();
        entries.extend(parser.finish());
        entries
    }

    /// The valid entries as `file:line:col kind: text`.
    fn valid(entries: &[ParsedEntry]) -> Vec<String> {
        entries
            .iter()
            .filter(|e| e.entry.valid)
            .map(|e| {
                format!(
                    "{}:{}:{}{}: {}",
                    e.file.as_deref().unwrap_or(""),
                    e.entry.line,
                    e.entry.col,
                    e.entry.kind.label(),
                    e.entry.text
                )
            })
            .collect()
    }

    #[test]
    fn every_builtin_format_compiles() {
        for name in builtin_names() {
            assert!(ErrorFormat::builtin(name).is_some(), "{name}");
        }
        assert_eq!(QuickfixConfig::default().make_formats.len(), 5);
        assert_eq!(QuickfixConfig::default().grep_formats.len(), 2);
    }

    #[test]
    fn ripgrep_vimgrep_output() {
        // `rg --vimgrep --smart-case needle` (ripgrep 14).
        let output = "src/lib.rs:3:5:let needle = 1;\n\
                      src/a b.rs:10:1:needle: with colons: 2\n\
                      tests/x.rs:7:12:    // needle\n";
        assert_eq!(
            valid(&parse(DEFAULT_GREP_FORMATS, output)),
            [
                "src/lib.rs:3:5: let needle = 1;",
                "src/a b.rs:10:1: needle: with colons: 2",
                "tests/x.rs:7:12:     // needle",
            ]
        );
    }

    #[test]
    fn grep_rn_output() {
        // `grep -rn needle` (GNU grep 3.11).
        let output = "./src/lib.rs:3:let needle = 1;\n./README.md:12:a needle in a haystack\n";
        assert_eq!(
            valid(&parse(FALLBACK_GREP_FORMATS, output)),
            [
                "./src/lib.rs:3:0: let needle = 1;",
                "./README.md:12:0: a needle in a haystack"
            ]
        );
    }

    #[test]
    fn gcc_and_clang_output() {
        // `gcc -c main.c` (GCC 15) and `clang -c main.c` (Clang 20).
        let output = "main.c: In function 'main':\n\
                      main.c:3:5: error: expected ';' before 'return'\n\
                      \x20   3 |     int x = 1\n\
                      \x20     |              ^\n\
                      main.c:2:9: warning: unused variable 'y' [-Wunused-variable]\n\
                      main.c:7:2: note: previous definition is here\n\
                      lib.h:1:10: fatal error: 'missing.h' file not found\n\
                      linker.c:12: error: no column here\n\
                      1 error generated.\n";
        let entries = parse(DEFAULT_MAKE_FORMATS, output);
        assert_eq!(
            valid(&entries),
            [
                "main.c:3:5 error: expected ';' before 'return'",
                "main.c:2:9 warning: unused variable 'y' [-Wunused-variable]",
                "main.c:7:2 note: previous definition is here",
                "lib.h:1:10 error: 'missing.h' file not found",
                "linker.c:12:0 error: no column here",
            ]
        );
        // Unrecognized lines are kept as text.
        assert_eq!(entries.len(), 9);
        assert_eq!(entries[0].entry.text, "main.c: In function 'main':");
        assert!(!entries[0].entry.valid);
    }

    #[test]
    fn rustc_and_cargo_short_output() {
        // `cargo build --message-format=short` (Rust 1.97).
        let output = "   Compiling demo v0.1.0 (/work/demo)\n\
                      src/main.rs:2:9: warning: unused variable: `x`\n\
                      src/main.rs:3:5: error[E0425]: cannot find value `y` in this scope\n\
                      src/lib.rs:10:1: error: unused import: `std::fmt`\n\
                      error: could not compile `demo` (bin \"demo\") due to 2 previous errors\n";
        let entries = parse(DEFAULT_MAKE_FORMATS, output);
        assert_eq!(
            valid(&entries),
            [
                "src/main.rs:2:9 warning: unused variable: `x`",
                "src/main.rs:3:5 error: cannot find value `y` in this scope",
                "src/lib.rs:10:1 error: unused import: `std::fmt`",
            ]
        );
        assert_eq!(entries.len(), 5);
    }

    #[test]
    fn go_output() {
        // `go build ./...` and `go test` (Go 1.25).
        let output = "# example.com/demo\n\
                      ./main.go:3:5: undefined: x\n\
                      ./main.go:9:2: declared and not used: y\n\
                      --- FAIL: TestAdd (0.00s)\n\
                      \x20   add_test.go:12: got 3, want 4\n\
                      FAIL\n";
        assert_eq!(
            valid(&parse(DEFAULT_MAKE_FORMATS, output)),
            [
                "./main.go:3:5: undefined: x",
                "./main.go:9:2: declared and not used: y",
                "add_test.go:12:0: got 3, want 4",
            ]
        );
    }

    #[test]
    fn python_tracebacks_span_lines() {
        // `python3 app.py` (Python 3.14).
        let output = "Traceback (most recent call last):\n\
                      \x20 File \"/work/app.py\", line 10, in <module>\n\
                      \x20   main()\n\
                      \x20 File \"/work/app.py\", line 6, in main\n\
                      \x20   raise ValueError(\"bad value\")\n\
                      ValueError: bad value\n";
        let entries = parse(DEFAULT_MAKE_FORMATS, output);
        assert_eq!(
            valid(&entries),
            [
                "/work/app.py:10:0: <module>\nmain()",
                "/work/app.py:6:0: main\nraise ValueError(\"bad value\")",
            ]
        );
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[3].entry.text, "ValueError: bad value");
    }

    #[test]
    fn a_traceback_at_the_end_of_the_output_is_kept() {
        let output = "  File \"x.py\", line 1, in f\n    pass";
        assert_eq!(valid(&parse(&["python"], output)), ["x.py:1:0: f\npass"]);
    }

    #[test]
    fn typescript_output() {
        // `tsc --noEmit` (TypeScript 5.9), which writes this form when not on a terminal.
        let output = "src/app.ts(3,7): error TS2322: Type 'string' is not assignable to type 'number'.\n\
                      src/util.ts(12,1): error TS1005: ';' expected.\n\
                      \n\
                      Found 2 errors in 2 files.\n";
        let entries = parse(DEFAULT_MAKE_FORMATS, output);
        assert_eq!(
            valid(&entries),
            [
                "src/app.ts:3:7 error: TS2322: Type 'string' is not assignable to type 'number'.",
                "src/util.ts:12:1 error: TS1005: ';' expected.",
            ]
        );
        assert_eq!(entries.len(), 4);
    }

    #[test]
    fn formats_are_validated_like_search_patterns() {
        assert!(matches!(
            ErrorFormat::new("hex", r"^(?<file>\h+)$", None),
            Err(FormatError::Pattern { .. })
        ));
        assert!(matches!(
            ErrorFormat::new("named", r"^(?P<file>.+)$", None),
            Err(FormatError::Pattern { .. })
        ));
        assert_eq!(
            ErrorFormat::new("typo", r"^(?<lne>\d+)(?<file>.*)$", None),
            Err(FormatError::UnknownGroup {
                name: "typo".into(),
                group: "lne".into()
            })
        );
        assert_eq!(
            ErrorFormat::new("empty", r"^(?<line>\d+)$", None),
            Err(FormatError::Empty {
                name: "empty".into()
            })
        );
        assert!(matches!(
            ErrorFormat::new("cont", r"^(?<file>.*)$", Some(r"(?<x>.)")),
            Err(FormatError::UnknownGroup { .. })
        ));
    }

    #[test]
    fn continuation_lines_fill_what_the_entry_lacks() {
        let format = ErrorFormat::new(
            "two-line",
            r"^(?<type>error|warning): (?<message>.*)$",
            Some(r"^\s+--> (?<file>[^:]+):(?<line>\d+):(?<col>\d+)$"),
        )
        .expect("a valid format");
        let mut parser = OutputParser::new(Arc::from(vec![format]));
        assert!(parser.line("error: mismatched types").is_empty());
        assert!(parser.line("  --> src/main.rs:4:5").is_empty());
        let done = parser.line("next");
        assert_eq!(done.len(), 2);
        assert_eq!(done[0].file.as_deref(), Some("src/main.rs"));
        assert_eq!((done[0].entry.line, done[0].entry.col), (4, 5));
        assert_eq!(done[0].entry.kind, EntryKind::Error);
        assert!(done[0].entry.valid);
        assert_eq!(
            done[0].entry.text,
            "mismatched types\n  --> src/main.rs:4:5"
        );
    }

    #[test]
    fn a_custom_format_replaces_a_builtin_of_the_same_name() {
        let custom = ErrorFormat::new("gcc", r"^(?<message>.*)$", None).expect("valid");
        let formats = resolve(&["gcc".to_string()], &[custom]).expect("known");
        assert_eq!(
            formats.first().map(ErrorFormat::pattern),
            Some("^(?<message>.*)$")
        );
        assert_eq!(
            resolve(&["nope".to_string()], &[]),
            Err(FormatError::Unknown {
                name: "nope".into()
            })
        );
    }

    #[test]
    fn a_pathological_line_never_hangs_and_is_kept_as_text() {
        let format = ErrorFormat::new("slow", r"^(?<message>(a+)+)b$", None).expect("valid");
        let mut parser = OutputParser::new(Arc::from(vec![format]));
        let line = "a".repeat(40);
        let done = parser.line(&line);
        assert_eq!(done.len(), 1);
        assert!(!done[0].entry.valid);
    }

    #[test]
    fn only_the_start_of_a_very_long_line_is_parsed() {
        // Review finding H-2: a match in minified code gave a line of megabytes, and every
        // format read all of it on the editor's thread.
        let head = "app.min.js:1:9:";
        // A two-byte character straddles the limit, which never splits it.
        let filler = "x".repeat(MAX_PARSED_LINE - head.len() - 1);
        let line = format!("{head}{filler}é{}", "y".repeat(5 << 20));
        let done = parse(DEFAULT_GREP_FORMATS, &line);
        assert_eq!(done.len(), 1);
        let entry = &done[0];
        assert!(entry.entry.valid, "the start is still recognized");
        assert_eq!(entry.file.as_deref(), Some("app.min.js"));
        assert_eq!((entry.entry.line, entry.entry.col), (1, 9));
        assert_eq!(
            entry.entry.text, filler,
            "the text stops before the split character"
        );
        // A line no format recognizes is kept as text up to the limit too.
        let line = format!(
            "{}é{}",
            "z".repeat(MAX_PARSED_LINE - 1),
            "z".repeat(1 << 20)
        );
        let done = parse(DEFAULT_GREP_FORMATS, &line);
        assert_eq!(done.len(), 1);
        assert!(!done[0].entry.valid);
        assert_eq!(done[0].entry.text.len(), MAX_PARSED_LINE - 1);
        // Shorter lines are read whole.
        let line = format!("a.rs:2:3:{}é", "w".repeat(MAX_PARSED_LINE - 12));
        let done = parse(DEFAULT_GREP_FORMATS, &line);
        assert!(done[0].entry.text.ends_with('é'));
    }

    #[test]
    fn carriage_returns_before_line_breaks_are_dropped() {
        let done = parse(&["vimgrep"], "a.rs:1:2:text\r\n");
        assert_eq!(valid(&done), ["a.rs:1:2: text"]);
    }
}
