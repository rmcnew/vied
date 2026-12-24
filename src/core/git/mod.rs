//! Git, the pure side (design §12, D18, plan M6.3 and M6.4): the parsers of `git status
//! --porcelain=v2 --branch -z` and `git blame --porcelain`, merge conflict markers, and the
//! messages between the editor core and the Git service, which runs the `git` program in the
//! buffer's environment.
//!
//! `git` runs only in trusted projects (plan A12): in an untrusted one the core asks only for
//! [`GitCommand::Discover`], which looks for `.git` through the environment and runs nothing.

use std::fmt;

use crate::core::buffer::{BufferId, Encoding, SaveFormat};
use crate::core::location::{EnvId, EnvPath};
use crate::core::text::Text;

/// How one side of a file differs: a letter of `git status`'s `XY` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Change {
    /// `.`: unchanged.
    #[default]
    Unmodified,
    /// `M`: modified.
    Modified,
    /// `T`: its type changed (a file became a link).
    TypeChanged,
    /// `A`: added.
    Added,
    /// `D`: deleted.
    Deleted,
    /// `R`: renamed.
    Renamed,
    /// `C`: copied.
    Copied,
    /// `U`: updated but unmerged.
    Unmerged,
}

impl Change {
    fn from_letter(letter: u8) -> Option<Self> {
        Some(match letter {
            b'.' => Change::Unmodified,
            b'M' => Change::Modified,
            b'T' => Change::TypeChanged,
            b'A' => Change::Added,
            b'D' => Change::Deleted,
            b'R' => Change::Renamed,
            b'C' => Change::Copied,
            b'U' => Change::Unmerged,
            _ => return None,
        })
    }

    /// The letter `git status` uses.
    #[must_use]
    pub const fn letter(self) -> char {
        match self {
            Change::Unmodified => '.',
            Change::Modified => 'M',
            Change::TypeChanged => 'T',
            Change::Added => 'A',
            Change::Deleted => 'D',
            Change::Renamed => 'R',
            Change::Copied => 'C',
            Change::Unmerged => 'U',
        }
    }
}

/// What `git status` says about one file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum StatusKind {
    /// Changed in the index (`index`) or the working tree (`worktree`), or both.
    Changed {
        /// The change staged in the index.
        index: Change,
        /// The change in the working tree since the index.
        worktree: Change,
    },
    /// Renamed or copied, from `from` (relative to the repository root).
    Renamed {
        /// The change staged in the index (`R` or `C`).
        index: Change,
        /// The change in the working tree since the index.
        worktree: Change,
        /// The path it was renamed or copied from.
        from: Vec<u8>,
    },
    /// A merge left conflicts in it.
    Conflicted,
    /// Git does not track it.
    Untracked,
    /// Git ignores it.
    Ignored,
}

/// One file of [`RepoStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FileStatus {
    /// The path relative to the repository root, with `/` between its parts.
    pub path: Vec<u8>,
    /// Its state.
    pub kind: StatusKind,
    /// The object name of its version in the index (`hI`), for a changed or renamed file.
    pub index_oid: Option<String>,
}

impl FileStatus {
    /// The letter the file tree shows for it: `U` for a conflict, `?` untracked, `!`
    /// ignored, else the working tree's change, or the index's if the working tree has none.
    #[must_use]
    pub fn letter(&self) -> char {
        match &self.kind {
            StatusKind::Conflicted => 'U',
            StatusKind::Untracked => '?',
            StatusKind::Ignored => '!',
            StatusKind::Changed { index, worktree }
            | StatusKind::Renamed {
                index, worktree, ..
            } => {
                if *worktree == Change::Unmodified {
                    index.letter()
                } else {
                    worktree.letter()
                }
            }
        }
    }
}

/// The branch part of `git status --branch`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Branch {
    /// The current commit, or `None` before the first commit (`(initial)`).
    pub oid: Option<String>,
    /// The branch checked out, or `None` when `HEAD` is detached.
    pub head: Option<String>,
    /// The upstream branch, if one is set.
    pub upstream: Option<String>,
    /// Commits on the branch that are not on its upstream.
    pub ahead: u64,
    /// Commits on the upstream that are not on the branch.
    pub behind: u64,
}

impl fmt::Display for Branch {
    /// `main ↑1 ↓2`, or `(detached 1a2b3c4)` when `HEAD` is detached.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.head, &self.oid) {
            (Some(head), _) => f.write_str(head)?,
            (None, Some(oid)) => {
                write!(f, "(detached {})", oid.get(..7).unwrap_or(oid))?;
            }
            (None, None) => f.write_str("(detached)")?,
        }
        if self.ahead > 0 {
            write!(f, " ↑{}", self.ahead)?;
        }
        if self.behind > 0 {
            write!(f, " ↓{}", self.behind)?;
        }
        Ok(())
    }
}

/// The output of `git status --porcelain=v2 --branch -z`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct RepoStatus {
    /// The branch.
    pub branch: Branch,
    /// The files that are not unchanged, in Git's order.
    pub files: Vec<FileStatus>,
}

/// Output of `git` that vied cannot read.
#[derive(Debug, Clone, PartialEq, Eq, Hash, thiserror::Error)]
pub enum GitParseError {
    /// A record of `git status` has a type vied does not know or too few fields.
    #[error("unexpected git status record: {record}")]
    Status {
        /// The record, shown with invalid UTF-8 replaced.
        record: String,
    },
    /// A rename in `git status -z` has no original path after it.
    #[error("git status: a rename of {path} has no original path")]
    MissingOrigin {
        /// The renamed path.
        path: String,
    },
    /// `git blame --porcelain` gave no commit line, or no author.
    #[error("unexpected git blame output")]
    Blame,
}

/// Parses `git status --porcelain=v2 --branch -z` (`:help` of `git status`, "Porcelain
/// Format Version 2"): NUL-terminated records, the headers (`# branch.oid`, `# branch.head`,
/// `# branch.upstream`, `# branch.ab`) first. A record whose path holds spaces keeps them:
/// the path is all that follows the fixed fields.
///
/// # Errors
///
/// Returns a [`GitParseError`] for a record of an unknown type or with missing fields.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::git::{parse_status, StatusKind};
///
/// let output = b"# branch.oid 1234567890abcdef\0# branch.head main\0? new file.txt\0";
/// let status = parse_status(output)?;
/// assert_eq!(status.branch.head.as_deref(), Some("main"));
/// assert_eq!(status.files[0].path, b"new file.txt");
/// assert_eq!(status.files[0].kind, StatusKind::Untracked);
/// # Ok(())
/// # }
/// ```
pub fn parse_status(output: &[u8]) -> Result<RepoStatus, GitParseError> {
    let mut status = RepoStatus::default();
    let mut records = output.split(|&b| b == 0).filter(|r| !r.is_empty());
    while let Some(record) = records.next() {
        let bad = || GitParseError::Status {
            record: String::from_utf8_lossy(record).into_owned(),
        };
        match record.first() {
            Some(b'#') => parse_header(record, &mut status.branch),
            Some(b'1') => {
                let fields = split_fields(record, 9).ok_or_else(bad)?;
                let (index, worktree) = xy(fields.get(1).copied()).ok_or_else(bad)?;
                let path = fields.get(8).ok_or_else(bad)?.to_vec();
                status.files.push(FileStatus {
                    path,
                    kind: StatusKind::Changed { index, worktree },
                    index_oid: oid(fields.get(7).copied()),
                });
            }
            Some(b'2') => {
                let fields = split_fields(record, 10).ok_or_else(bad)?;
                let (index, worktree) = xy(fields.get(1).copied()).ok_or_else(bad)?;
                let path = fields.get(9).ok_or_else(bad)?.to_vec();
                // With -z the original path is the next record.
                let from = records
                    .next()
                    .ok_or_else(|| GitParseError::MissingOrigin {
                        path: String::from_utf8_lossy(&path).into_owned(),
                    })?
                    .to_vec();
                status.files.push(FileStatus {
                    path,
                    kind: StatusKind::Renamed {
                        index,
                        worktree,
                        from,
                    },
                    index_oid: oid(fields.get(7).copied()),
                });
            }
            Some(b'u') => {
                let fields = split_fields(record, 11).ok_or_else(bad)?;
                let path = fields.get(10).ok_or_else(bad)?.to_vec();
                status.files.push(FileStatus {
                    path,
                    kind: StatusKind::Conflicted,
                    index_oid: None,
                });
            }
            Some(kind @ (b'?' | b'!')) => {
                let path = record.get(2..).filter(|p| !p.is_empty()).ok_or_else(bad)?;
                status.files.push(FileStatus {
                    path: path.to_vec(),
                    kind: if *kind == b'?' {
                        StatusKind::Untracked
                    } else {
                        StatusKind::Ignored
                    },
                    index_oid: None,
                });
            }
            _ => return Err(bad()),
        }
    }
    Ok(status)
}

/// An object name field of a status record.
fn oid(field: Option<&[u8]>) -> Option<String> {
    field.map(|f| String::from_utf8_lossy(f).into_owned())
}

/// Reads a `# branch.*` header; unknown headers are skipped, as Git's documentation asks.
fn parse_header(record: &[u8], branch: &mut Branch) {
    let text = String::from_utf8_lossy(record);
    let mut words = text.splitn(3, ' ');
    let (Some("#"), Some(key), Some(value)) = (words.next(), words.next(), words.next()) else {
        return;
    };
    match key {
        "branch.oid" => branch.oid = (value != "(initial)").then(|| value.to_string()),
        "branch.head" => branch.head = (value != "(detached)").then(|| value.to_string()),
        "branch.upstream" => branch.upstream = Some(value.to_string()),
        "branch.ab" => {
            for part in value.split(' ') {
                if let Some(n) = part.strip_prefix('+') {
                    branch.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix('-') {
                    branch.behind = n.parse().unwrap_or(0);
                }
            }
        }
        _ => {}
    }
}

/// Splits a record into `count` fields at spaces; the last field is the rest of the record,
/// spaces and all.
fn split_fields(record: &[u8], count: usize) -> Option<Vec<&[u8]>> {
    let fields: Vec<&[u8]> = record.splitn(count, |&b| b == b' ').collect();
    (fields.len() == count && fields.last().is_some_and(|f| !f.is_empty())).then_some(fields)
}

fn xy(field: Option<&[u8]>) -> Option<(Change, Change)> {
    match field? {
        [x, y] => Some((Change::from_letter(*x)?, Change::from_letter(*y)?)),
        _ => None,
    }
}

/// Who last changed a line, from `git blame --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Blame {
    /// The commit, or `None` for a line not committed yet (an unsaved or unstaged edit).
    pub commit: Option<String>,
    /// The author.
    pub author: String,
    /// When the author made the commit, in seconds since the Unix epoch.
    pub time: i64,
    /// The commit's summary line.
    pub summary: String,
}

impl fmt::Display for Blame {
    /// `Ada Lovelace, 2026-12-23 · Add the parser`, or `Not committed yet`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.commit.is_none() {
            return f.write_str("Not committed yet");
        }
        let (year, month, day) = civil_date(self.time);
        write!(
            f,
            "{}, {year:04}-{month:02}-{day:02} · {}",
            self.author, self.summary
        )
    }
}

/// The year, month, and day of a time in seconds since the Unix epoch, in UTC (Howard
/// Hinnant's `civil_from_days`).
fn civil_date(time: i64) -> (i64, u32, u32) {
    let days = time.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        year,
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

/// Parses the output of `git blame --porcelain -L <n>,<n>`: the commit line, then headers
/// (`author`, `author-time`, `summary`, ...), then the line itself after a tab.
///
/// # Errors
///
/// Returns [`GitParseError::Blame`] if the output has no commit line.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::git::parse_blame;
///
/// let output = "1a2b3c4d5e6f7a8b9c0d1a2b3c4d5e6f7a8b9c0d 3 3 1\nauthor Ada\n\
///               author-time 1766448000\nsummary Add the parser\n\tlet x = 1;\n";
/// let blame = parse_blame(output.as_bytes())?;
/// assert_eq!(blame.author, "Ada");
/// assert_eq!(blame.to_string(), "Ada, 2025-12-23 · Add the parser");
/// # Ok(())
/// # }
/// ```
pub fn parse_blame(output: &[u8]) -> Result<Blame, GitParseError> {
    let text = String::from_utf8_lossy(output);
    let mut lines = text.lines();
    let commit = lines
        .next()
        .and_then(|l| l.split(' ').next())
        .filter(|c| c.len() >= 40 && c.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or(GitParseError::Blame)?;
    let mut blame = Blame {
        commit: (!commit.bytes().all(|b| b == b'0')).then(|| commit.to_string()),
        ..Blame::default()
    };
    for line in lines {
        if line.starts_with('\t') {
            break;
        }
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        match key {
            "author" => blame.author = value.to_string(),
            "author-time" => blame.time = value.parse().unwrap_or(0),
            "summary" => blame.summary = value.to_string(),
            _ => {}
        }
    }
    Ok(blame)
}

/// Which merge conflict marker a line is (`:help` of `git merge`, "How conflicts are
/// presented"): seven `<`, `|`, `=`, or `>` at its start, followed by its end or a space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConflictMarker {
    /// `<<<<<<< ours`
    Ours,
    /// `||||||| base` (with `merge.conflictStyle = diff3`)
    Base,
    /// `=======`
    Separator,
    /// `>>>>>>> theirs`
    Theirs,
}

/// The conflict marker `line` is, if any; only its first eight bytes are read.
///
/// # Examples
///
/// ```
/// use vied::core::git::{ConflictMarker, conflict_marker};
///
/// assert_eq!(conflict_marker("<<<<<<< HEAD"), Some(ConflictMarker::Ours));
/// assert_eq!(conflict_marker("======="), Some(ConflictMarker::Separator));
/// assert_eq!(conflict_marker("========"), None);
/// ```
#[must_use]
pub fn conflict_marker(line: impl AsRef<[u8]>) -> Option<ConflictMarker> {
    let bytes = line.as_ref();
    let first = *bytes.first()?;
    let marker = match first {
        b'<' => ConflictMarker::Ours,
        b'|' => ConflictMarker::Base,
        b'=' => ConflictMarker::Separator,
        b'>' => ConflictMarker::Theirs,
        _ => return None,
    };
    let run = bytes.get(..7)?;
    if !run.iter().all(|&b| b == first) {
        return None;
    }
    match bytes.get(7) {
        None | Some(b'\r') => Some(marker),
        Some(b' ') if marker != ConflictMarker::Separator => Some(marker),
        _ => None,
    }
}

/// Why `git` gave no answer.
#[derive(Debug, Clone, PartialEq, Eq, Hash, thiserror::Error)]
pub enum GitError {
    /// The `git` program is not installed in the environment.
    #[error("git is not installed")]
    Missing,
    /// `git` failed; `message` is the start of what it wrote to standard error.
    #[error("{command} failed: {message}")]
    Failed {
        /// The git subcommand (`status`, `show`, ...).
        command: String,
        /// Its message, sanitized for showing.
        message: String,
    },
    /// The file in the index is larger than vied reads (design G28).
    #[error("the index version is {size} bytes, over the limit of {limit}")]
    TooLarge {
        /// Its size.
        size: u64,
        /// The limit.
        limit: u64,
    },
    /// `git` gave more output than vied reads (design G28).
    #[error("{command} gave more than {limit} bytes of output")]
    OutputTooLarge {
        /// The git subcommand.
        command: String,
        /// The limit.
        limit: u64,
    },
    /// `git` did not finish in time.
    #[error("{command} timed out")]
    Timeout {
        /// The git subcommand.
        command: String,
    },
    /// The environment could not run `git` or read from it.
    #[error("cannot run git: {message}")]
    Env {
        /// What went wrong.
        message: String,
    },
    /// The index version is not valid in the encoding of the buffer's file; vied does not
    /// show it with characters replaced, which a reset would put into the buffer.
    #[error("the index version is not valid {encoding}")]
    Undecodable {
        /// The encoding.
        encoding: Encoding,
    },
    /// `git` found another repository than the one in the project's directory: `root/.git`
    /// is no repository of its own.
    #[error("git found the repository at {found}, not at {root}")]
    OtherRepository {
        /// The top directory `git` gave.
        found: EnvPath,
        /// The directory where vied found `.git`.
        root: EnvPath,
    },
    /// `git` gave output vied cannot read.
    #[error(transparent)]
    Parse(#[from] GitParseError),
}

/// A repository the Git service found.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Repository {
    /// The top directory of its working tree, without symbolic links.
    pub root: EnvPath,
    /// Its Git directory, without symbolic links, once `git rev-parse` gave it (only in a
    /// trusted project).
    pub git_dir: Option<EnvPath>,
    /// Its common Git directory, which holds the branches, without symbolic links: the Git
    /// directory, except in a linked work tree.
    pub common_dir: Option<EnvPath>,
}

/// A request from the core to the Git service.
#[derive(Debug, Clone, PartialEq)]
pub enum GitCommand {
    /// Looks for the repository holding `dir`: the nearest directory, from `dir` up, that has
    /// a `.git` entry, through the environment. Runs no `git`.
    Discover {
        /// Names the answer.
        request: u64,
        /// The environment.
        env: EnvId,
        /// The directory of a file.
        dir: EnvPath,
    },
    /// Opens the repository at `root` in a trusted project: runs `git rev-parse
    /// --show-toplevel --absolute-git-dir`, watches its index and `HEAD` where it can, and
    /// then gets its status.
    Open {
        /// The environment.
        env: EnvId,
        /// The directory discovery found.
        root: EnvPath,
    },
    /// Runs `git status --porcelain=v2 --branch -z` in an open repository.
    Status {
        /// The environment.
        env: EnvId,
        /// The repository's root.
        root: EnvPath,
    },
    /// Reads the index version of a file: `git cat-file -s :<path>`, then, if it is at most
    /// `limit` bytes, `git show :<path>`.
    IndexText {
        /// The environment.
        env: EnvId,
        /// The repository's root.
        root: EnvPath,
        /// The file, relative to the root.
        path: Vec<u8>,
        /// The buffer the answer is for.
        buffer: BufferId,
        /// Names the answer.
        serial: u64,
        /// The largest file read, in bytes.
        limit: u64,
        /// The encoding the buffer's file was read with, which the index version is read
        /// with too.
        encoding: Encoding,
        /// Whether the buffer is edited byte for byte (`binary`).
        binary: bool,
    },
    /// Runs `git blame --porcelain -L <line>,<line> --contents - -- <path>` with `contents`
    /// on standard input, so that unsaved edits count.
    Blame {
        /// Names the answer.
        request: u64,
        /// The environment.
        env: EnvId,
        /// The repository's root.
        root: EnvPath,
        /// The file, relative to the root.
        path: Vec<u8>,
        /// The line, from 1.
        line: usize,
        /// The buffer's text.
        contents: Text,
        /// How the text becomes the bytes `git` compares with the file's history: the
        /// encoding, line ending, and final line break of the buffer's file.
        format: SaveFormat,
    },
    /// Stops watching a repository and forgets it.
    Close {
        /// The environment.
        env: EnvId,
        /// The repository's root.
        root: EnvPath,
    },
}

/// An answer or a notice from the Git service.
#[derive(Debug, Clone, PartialEq)]
pub enum GitEvent {
    /// The answer to [`GitCommand::Discover`]: the repository, or `None` outside one.
    Discovered {
        /// The request.
        request: u64,
        /// The repository's root.
        result: Result<Option<EnvPath>, GitError>,
    },
    /// The answer to [`GitCommand::Open`].
    Opened {
        /// The environment.
        env: EnvId,
        /// The root discovery found, as the command gave it.
        root: EnvPath,
        /// The repository, as `git` sees it.
        result: Result<Repository, GitError>,
    },
    /// The status of a repository.
    Status {
        /// The environment.
        env: EnvId,
        /// The repository's root.
        root: EnvPath,
        /// The status.
        result: Result<RepoStatus, GitError>,
    },
    /// The answer to [`GitCommand::IndexText`]: the text, or `None` if the index does not
    /// have the file.
    IndexText {
        /// The buffer.
        buffer: BufferId,
        /// The command's serial.
        serial: u64,
        /// The file's path in the repository as `git` knows it: relative to the root, after
        /// symbolic links to directories inside the repository.
        path: Vec<u8>,
        /// The text, read as the buffer's file is: in its encoding, without the line
        /// ending's carriage returns, and without the final line break. `None` if the
        /// index does not have the file.
        result: Result<Option<Text>, GitError>,
    },
    /// The answer to [`GitCommand::Blame`].
    Blame {
        /// The request.
        request: u64,
        /// The blame.
        result: Result<Blame, GitError>,
    },
    /// The repository's index or `HEAD` changed.
    Changed {
        /// The environment.
        env: EnvId,
        /// The repository's root.
        root: EnvPath,
    },
    /// The repository's index and `HEAD` cannot be watched; the core polls its status.
    Unwatched {
        /// The environment.
        env: EnvId,
        /// The repository's root.
        root: EnvPath,
    },
}

/// The largest index version of a file read for change signs by default: 1 GiB, the
/// default of `[files] max_file_size_mib`.
pub const DEFAULT_INDEX_LIMIT: u64 = 1024 * 1024 * 1024;

/// The `[git]` section of the configuration.
///
/// # Examples
///
/// ```
/// use vied::core::git::GitSettings;
///
/// let settings = GitSettings::default();
/// assert!(settings.enabled && settings.signs && !settings.blame);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitSettings {
    /// Whether vied uses Git at all (`enabled`).
    pub enabled: bool,
    /// Whether the sign column shows changes against the index (`signs`).
    pub signs: bool,
    /// Whether the cursor line shows who last changed it (`blame`).
    pub blame: bool,
    /// The largest index version of a file read for change signs, in bytes (the files'
    /// `max_file_size_mib`).
    pub index_limit: u64,
}

impl Default for GitSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            signs: true,
            blame: false,
            index_limit: DEFAULT_INDEX_LIMIT,
        }
    }
}

#[cfg(test)]
mod tests;
