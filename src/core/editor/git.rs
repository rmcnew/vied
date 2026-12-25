//! Git in the editor (design §12, plan M6.3 and M6.4): the repositories of open files, their
//! status (the branch in the status line, marks in the file tree), the change signs of each
//! buffer against the version of its file in the index, hunks, and blame.
//!
//! Repositories are found by looking for `.git` through the environment, which runs nothing;
//! `git` runs only once the project is trusted (plan A12), and stops running when trust is
//! revoked. The status is asked for again after writes, on focus, after shell commands, when
//! the Git service sees the index or `HEAD` change, and every [`POLL_INTERVAL`] for
//! repositories it cannot watch.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::core::buffer::{Buffer, BufferId, BufferKind, LoadState, Revision, SaveFormat};
use crate::core::diff::{DiffError, DiffJob, DiffJobKind, DiffKey, DiffOptions, DiffOutcome, Hunk};
use crate::core::edit::motion::{Curswant, MotionOutcome};
use crate::core::edit::{Count, MotionKind};
use crate::core::event::{Effect, TimerId};
use crate::core::git::{
    Blame, Change, GitCommand, GitError, GitEvent, GitSettings, RepoStatus, StatusKind,
};
use crate::core::layout::Direction;
use crate::core::location::{EnvId, EnvPath, Location};
use crate::core::text::{ByteCol, LineIdx, Position, Text};
use crate::core::theme::Group;
use crate::core::trust::covers;

use super::Editor;
use super::buflist::{Removal, ReturnColumn};
use super::windows::Leave;

/// The timer that finds the hunks of changed buffers once changes stop.
pub(super) const GIT_SIGNS_TIMER: TimerId = TimerId(51);

/// The timer that asks for the status of repositories the Git service cannot watch.
pub(super) const GIT_POLL_TIMER: TimerId = TimerId(52);

/// The timer that asks for the blame of the cursor line once the cursor stops.
pub(super) const GIT_BLAME_TIMER: TimerId = TimerId(53);

/// How long after a change the change signs are found again.
const SIGNS_DEBOUNCE: Duration = Duration::from_millis(100);

/// How often the status of a repository that cannot be watched is asked for.
pub(super) const POLL_INTERVAL: Duration = Duration::from_secs(30);

/// How long the cursor stays on a line before its blame is asked for.
const BLAME_DELAY: Duration = Duration::from_millis(300);

/// Where a repository stands.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RepoState {
    /// Found, in a project that is not trusted: no `git` runs.
    Untrusted,
    /// `git rev-parse` was asked for.
    Opening,
    /// Open: its status is known or asked for.
    Open,
    /// The environment has no `git`.
    Missing,
    /// `git` failed to open it.
    Failed,
}

/// A repository holding open files.
#[derive(Debug, Clone)]
struct Repo {
    env: EnvId,
    /// Its top directory.
    root: EnvPath,
    state: RepoState,
    status: Option<RepoStatus>,
    /// The letter of each changed file and of each directory holding one, by absolute path.
    marks: HashMap<Vec<u8>, char>,
    status_pending: bool,
    /// The status was asked for again while one was on its way.
    status_again: bool,
    /// The Git service cannot watch it: its status is polled.
    polled: bool,
}

/// Where the index version of a buffer's file stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum BaseState {
    /// Not asked for, or out of date.
    #[default]
    Unknown,
    /// Asked for, with this serial.
    Pending(u64),
    /// Known (possibly absent).
    Known,
}

/// What the editor knows of a buffer's changes against the index.
#[derive(Debug, Clone, Default)]
pub(super) struct BufferSigns {
    /// The file the signs are of: when the buffer is renamed (`:saveas`, `:file`, a rename
    /// in the file tree), they start over for its new file (review M6 H-5).
    location: Option<Location>,
    /// The file's path in the repository as `git` knows it, once the service gave it: after
    /// symbolic links to directories inside the repository (review M6 M-3).
    git_path: Option<Vec<u8>>,
    /// Why the base could not be read, for `:Git diff` and `:Git hunk reset` to show.
    base_error: Option<String>,
    /// The file's text in the index, or `None` if it is not there (a new file).
    pub(super) base: Option<Text>,
    /// Where getting the base stands.
    pub(super) base_state: BaseState,
    /// Counts changes of [`BufferSigns::base`].
    pub(super) base_serial: u64,
    /// The hunks, in the buffer's lines.
    pub(super) hunks: Vec<Hunk>,
    /// What the hunks were found for: the buffer's revision and the base's serial.
    pub(super) compared: Option<(Revision, u64)>,
    /// The serial of the background comparison asked for, and what it is of.
    pub(super) pending: Option<(u64, Revision, u64)>,
}

/// The blame asked for and the one shown.
#[derive(Debug, Clone, Default)]
struct BlameState {
    /// The request `:Git blame` made, on its way: its number, the buffer, the line, and the
    /// revision. Its answer is shown as a message.
    command: Option<(u64, BufferId, usize, Revision)>,
    /// The request `[git] blame` made, on its way. It has a slot of its own, so that moving
    /// the cursor does not drop the answer to `:Git blame`.
    automatic: Option<(u64, BufferId, usize, Revision)>,
    /// The blame of a line: the buffer, the line, the revision, and the text.
    shown: Option<(BufferId, usize, Revision, String)>,
    /// The line the cursor was on when the blame timer was set.
    waiting: Option<(BufferId, usize, Revision)>,
    /// The line whose blame `[git] blame` asked for last, answered or not, so that a line
    /// without blame (a file Git does not track) is not asked about again and again.
    asked: Option<(BufferId, usize, Revision)>,
}

/// Git's state in the editor.
#[derive(Debug, Default)]
pub(super) struct GitState {
    settings: GitSettings,
    /// The change signs of each buffer whose file is in an open repository.
    pub(super) signs: HashMap<BufferId, BufferSigns>,
    repos: Vec<Repo>,
    /// Discovery requests on their way, with what they look for.
    discovering: HashMap<u64, (EnvId, EnvPath)>,
    /// Directories known to be outside every repository.
    outside: HashSet<(EnvId, EnvPath)>,
    next_request: u64,
    /// The message that `git` is missing was shown.
    missing_shown: bool,
    signs_timer: bool,
    poll_timer: bool,
    blame: BlameState,
}

impl GitState {
    /// Git's state with the settings of the `[git]` section.
    pub(super) fn new(settings: GitSettings) -> Self {
        Self {
            settings,
            ..Self::default()
        }
    }
}

/// The marks of a status: each file's letter, and for each directory up to the root `•`, or
/// `U` if it holds a conflict.
fn status_marks(root: &EnvPath, status: &RepoStatus) -> HashMap<Vec<u8>, char> {
    let mut marks = HashMap::new();
    for file in &status.files {
        if matches!(file.kind, StatusKind::Ignored) {
            continue;
        }
        let letter = file.letter();
        let Ok(path) = root.join(file.path.strip_suffix(b"/").unwrap_or(&file.path)) else {
            continue;
        };
        marks.insert(path.as_bytes().to_vec(), letter);
        let mut dir = path.parent();
        while let Some(at) = dir {
            if !covers(root, &at) || at.as_bytes() == root.as_bytes() {
                break;
            }
            let mark = marks.entry(at.as_bytes().to_vec()).or_insert('•');
            if letter == 'U' {
                *mark = 'U';
            }
            dir = at.parent();
        }
    }
    marks
}

/// `path` relative to `root`, which covers it.
fn relative<'a>(root: &EnvPath, path: &'a EnvPath) -> Option<&'a [u8]> {
    let rest = path.as_bytes().strip_prefix(root.as_bytes())?;
    let rest = rest.strip_prefix(b"/").unwrap_or(rest);
    (!rest.is_empty()).then_some(rest)
}

impl Editor {
    // ---------------------------------------------------------------------------------------
    // Repositories.
    // ---------------------------------------------------------------------------------------

    /// The repository holding `location`, the innermost if they nest.
    fn repo_index(&self, location: &Location) -> Option<usize> {
        self.repo_index_at(location.env.clone(), &location.path)
    }

    /// The innermost repository holding `path` in `env`.
    /// The top directory of the repository found to hold `path`, trusted or not.
    pub(super) fn repo_root_at(&self, env: EnvId, path: &EnvPath) -> Option<EnvPath> {
        self.repo_index_at(env, path)
            .and_then(|i| self.git.repos.get(i))
            .map(|r| r.root.clone())
    }

    fn repo_index_at(&self, env: EnvId, path: &EnvPath) -> Option<usize> {
        self.git
            .repos
            .iter()
            .enumerate()
            .filter(|(_, r)| r.env == env && covers(&r.root, path))
            .max_by_key(|(_, r)| r.root.as_bytes().len())
            .map(|(i, _)| i)
    }

    /// The open repository holding a buffer's file, and the file's path relative to it.
    fn open_repo_of(&self, buffer: BufferId) -> Option<(usize, Vec<u8>)> {
        let buf = self.buffers.get(buffer)?;
        if buf.kind() != BufferKind::File {
            return None;
        }
        let location = buf.location()?;
        let index = self.repo_index(location)?;
        let repo = self.git.repos.get(index)?;
        if repo.state != RepoState::Open {
            return None;
        }
        Some((index, relative(&repo.root, &location.path)?.to_vec()))
    }

    fn git_effect(&mut self, command: GitCommand) {
        self.effects.push(Effect::Git(Box::new(command)));
    }

    fn request_status(&mut self, index: usize) {
        let Some(repo) = self.git.repos.get_mut(index) else {
            return;
        };
        if repo.state != RepoState::Open {
            return;
        }
        if repo.status_pending {
            repo.status_again = true;
            return;
        }
        repo.status_pending = true;
        let command = GitCommand::Status {
            env: repo.env.clone(),
            root: repo.root.clone(),
        };
        self.git_effect(command);
    }

    /// Asks for the status of every open repository: after a write, on focus, and after a
    /// shell command. Directories found outside every repository are looked at again, for
    /// a `git init` since (review M6 M-2).
    pub(super) fn git_refresh(&mut self) {
        self.git.outside.clear();
        for index in 0..self.git.repos.len() {
            self.request_status(index);
        }
    }

    /// At the end of every event: looks for the repositories of newly read files, starts and
    /// stops `git` as trust changes, and asks for the change signs and the blame that are
    /// out of date.
    pub(super) fn collect_git(&mut self) {
        if !self.git.settings.enabled {
            return;
        }
        self.discover_repos();
        self.follow_trust();
        // The hunks are found also without signs, for `]h`, `[h`, and `:Git`.
        self.collect_signs();
        if self.git.settings.blame {
            self.collect_blame();
        }
    }

    fn discover_repos(&mut self) {
        let mut wanted: Vec<(EnvId, EnvPath)> = Vec::new();
        for buf in self.buffers.values() {
            if buf.kind() != BufferKind::File
                || !matches!(buf.load_state(), LoadState::Loaded | LoadState::New)
            {
                continue;
            }
            let Some(location) = buf.location() else {
                continue;
            };
            if self.repo_index(location).is_some() {
                continue;
            }
            let Some(dir) = location.path.parent() else {
                continue;
            };
            let key = (location.env.clone(), dir);
            if self.git.outside.contains(&key)
                || self.git.discovering.values().any(|k| *k == key)
                || wanted.contains(&key)
            {
                continue;
            }
            wanted.push(key);
        }
        for (env, dir) in wanted {
            self.git.next_request += 1;
            let request = self.git.next_request;
            self.git
                .discovering
                .insert(request, (env.clone(), dir.clone()));
            self.git_effect(GitCommand::Discover { request, env, dir });
        }
    }

    /// Opens the repositories of projects that became trusted, and closes those of projects
    /// that are no longer trusted.
    fn follow_trust(&mut self) {
        for index in 0..self.git.repos.len() {
            let Some(repo) = self.git.repos.get(index) else {
                continue;
            };
            let trusted = self.trust_of(repo.env.clone(), &repo.root) == Some(true);
            let (env, root) = (repo.env.clone(), repo.root.clone());
            match (&repo.state, trusted) {
                (RepoState::Untrusted, true) => {
                    if let Some(repo) = self.git.repos.get_mut(index) {
                        repo.state = RepoState::Opening;
                    }
                    self.git_effect(GitCommand::Open { env, root });
                }
                (RepoState::Opening | RepoState::Open, false) => {
                    if let Some(repo) = self.git.repos.get_mut(index) {
                        repo.state = RepoState::Untrusted;
                        repo.status = None;
                        repo.marks.clear();
                        repo.status_pending = false;
                        repo.polled = false;
                    }
                    let gone: Vec<BufferId> = self
                        .buffers
                        .iter()
                        .filter(|(_, b)| {
                            b.location()
                                .is_some_and(|l| l.env == env && covers(&root, &l.path))
                        })
                        .map(|(id, _)| id)
                        .collect();
                    for buffer in gone {
                        self.git.signs.remove(&buffer);
                    }
                    self.redraw = true;
                    self.git_effect(GitCommand::Close { env, root });
                }
                _ => {}
            }
        }
    }

    /// Handles an answer or notice of the Git service.
    pub(super) fn git_event(&mut self, event: GitEvent) {
        match event {
            GitEvent::Discovered { request, result } => {
                let Some((env, dir)) = self.git.discovering.remove(&request) else {
                    return;
                };
                match result {
                    Ok(Some(root)) => {
                        let known = self
                            .git
                            .repos
                            .iter()
                            .any(|r| r.env == env && r.root == root);
                        if !known {
                            self.git.repos.push(Repo {
                                env,
                                root,
                                state: RepoState::Untrusted,
                                status: None,
                                marks: HashMap::new(),
                                status_pending: false,
                                status_again: false,
                                polled: false,
                            });
                            self.redraw = true;
                        }
                    }
                    // Not asked again for this directory until the next refresh (a write, the
                    // terminal's focus, a shell command), also when the service was busy.
                    Ok(None) | Err(_) => {
                        self.git.outside.insert((env, dir));
                    }
                }
            }
            GitEvent::Opened { env, root, result } => self.git_opened(env, &root, result),
            GitEvent::Status { env, root, result } => self.git_status(env, &root, result),
            GitEvent::IndexText {
                buffer,
                serial,
                path,
                result,
            } => self.index_text_arrived(buffer, serial, path, result),
            GitEvent::Blame { request, result } => self.blame_arrived(request, result),
            GitEvent::Changed { env, root } => {
                if let Some(index) = self.find_repo(env, &root) {
                    self.request_status(index);
                    self.index_changed(index);
                }
            }
            GitEvent::Unwatched { env, root } => {
                if let Some(repo) = self
                    .git
                    .repos
                    .iter_mut()
                    .find(|r| r.env == env && r.root == root)
                {
                    repo.polled = true;
                }
                if !self.git.poll_timer {
                    self.git.poll_timer = true;
                    self.effects.push(Effect::SetTimer {
                        id: GIT_POLL_TIMER,
                        after: POLL_INTERVAL,
                    });
                }
            }
        }
    }

    fn find_repo(&self, env: EnvId, root: &EnvPath) -> Option<usize> {
        self.git
            .repos
            .iter()
            .position(|r| r.env == env && r.root == *root)
    }

    fn git_opened(
        &mut self,
        env: EnvId,
        root: &EnvPath,
        result: Result<crate::core::git::Repository, GitError>,
    ) {
        let Some(index) = self.find_repo(env.clone(), root) else {
            return;
        };
        // The service checked that `git` opened the repository at `root`; it opens only in
        // a project that is still trusted.
        let trusted = self.trust_of(env.clone(), root) == Some(true);
        let Some(repo) = self.git.repos.get_mut(index) else {
            return;
        };
        if repo.state != RepoState::Opening {
            return;
        }
        if !trusted {
            repo.state = RepoState::Untrusted;
            self.git_effect(GitCommand::Close {
                env,
                root: root.clone(),
            });
            return;
        }
        match result {
            Ok(_) => {
                repo.state = RepoState::Open;
                // The service follows the opening with the status.
                repo.status_pending = true;
            }
            Err(GitError::Missing) => {
                repo.state = RepoState::Missing;
                if !self.git.missing_shown {
                    self.git.missing_shown = true;
                    self.error("vied: git is not installed; Git features are off");
                }
            }
            Err(error) => {
                repo.state = RepoState::Failed;
                self.error(format!("vied: git: {error}"));
            }
        }
        self.redraw = true;
    }

    fn git_status(&mut self, env: EnvId, root: &EnvPath, result: Result<RepoStatus, GitError>) {
        let Some(index) = self.find_repo(env, root) else {
            return;
        };
        let Some(repo) = self.git.repos.get_mut(index) else {
            return;
        };
        if repo.state != RepoState::Open {
            return;
        }
        repo.status_pending = false;
        let again = std::mem::take(&mut repo.status_again);
        let mut index_changed = false;
        match result {
            Ok(status) => {
                // Without a watch on the repository, the status tells when its index changed
                // (review M6 M-2).
                index_changed = repo.polled
                    && repo
                        .status
                        .as_ref()
                        .is_some_and(|old| index_key(old) != index_key(&status));
                repo.marks = status_marks(&repo.root, &status);
                repo.status = Some(status);
                self.redraw = true;
            }
            Err(error) => self.error(format!("vied: git: {error}")),
        }
        if index_changed {
            self.index_changed(index);
        }
        if again {
            self.request_status(index);
        }
    }

    /// The poll timer: asks for the status of the repositories the service cannot watch.
    pub(super) fn git_poll_timer(&mut self) {
        self.git.poll_timer = false;
        let polled: Vec<usize> = (0..self.git.repos.len())
            .filter(|&i| self.git.repos.get(i).is_some_and(|r| r.polled))
            .collect();
        if polled.is_empty() {
            return;
        }
        for index in polled {
            self.request_status(index);
        }
        self.git.poll_timer = true;
        self.effects.push(Effect::SetTimer {
            id: GIT_POLL_TIMER,
            after: POLL_INTERVAL,
        });
    }

    /// What the status line shows for a buffer's repository: the branch with its ahead and
    /// behind counts and the file's status letter (`main ↑1 M`), or that Git is off until
    /// the project is trusted.
    #[must_use]
    pub fn git_status_line(&self, buffer: BufferId) -> Option<String> {
        if !self.git.settings.enabled {
            return None;
        }
        let location = self.buffers.get(buffer)?.location()?;
        let repo = self.git.repos.get(self.repo_index(location)?)?;
        match repo.state {
            RepoState::Untrusted => Some("Git off: untrusted".to_string()),
            RepoState::Open => {
                let branch = repo.status.as_ref()?.branch.to_string();
                Some(match self.file_mark(buffer, repo, location) {
                    Some(letter) => format!("{branch} {letter}"),
                    None => branch,
                })
            }
            RepoState::Opening | RepoState::Missing | RepoState::Failed => None,
        }
    }

    /// The Git mark of a path in the file tree: a file's status letter, `•` for a directory
    /// holding changes, or `U` for a conflict, with the group it is drawn in.
    #[must_use]
    pub fn git_mark(&self, env: EnvId, path: &EnvPath) -> Option<(char, Group)> {
        let repo = self.git.repos.get(self.repo_index_at(env, path)?)?;
        let mark = *repo.marks.get(path.as_bytes())?;
        let group = match mark {
            'U' => Group::ConflictMarker,
            '?' | 'A' => Group::GitSignAdd,
            'D' => Group::GitSignDelete,
            _ => Group::GitSignChange,
        };
        Some((mark, group))
    }

    /// The Git mark of line `line` of a tree buffer, drawn after its name.
    #[must_use]
    pub fn tree_git_mark(&self, buffer: BufferId, line: usize) -> Option<(char, Group)> {
        if self.git.repos.is_empty() {
            return None;
        }
        let tree = self.file_tree(buffer)?;
        let row = tree.rows().get(line)?;
        if matches!(row.kind, crate::core::tree::RowKind::Note) {
            return None;
        }
        self.git_mark(tree.env(), &row.path)
    }

    /// Whether `git status` shows a buffer's file with merge conflicts, whose markers are
    /// then highlighted.
    #[must_use]
    pub fn has_conflicts(&self, buffer: BufferId) -> bool {
        let Some(location) = self.buffers.get(buffer).and_then(|b| b.location()) else {
            return false;
        };
        self.repo_index(location)
            .and_then(|i| self.git.repos.get(i))
            .and_then(|r| self.file_mark(buffer, r, location))
            == Some('U')
    }

    /// The status letter of a buffer's file in `repo`, found by the path `git` knows the file
    /// by, which differs from the buffer's where a directory on the way is a symbolic link.
    fn file_mark(&self, buffer: BufferId, repo: &Repo, location: &Location) -> Option<char> {
        let git_path = self
            .git
            .signs
            .get(&buffer)
            .and_then(|s| s.git_path.as_deref());
        match git_path.map(|path| repo.root.join(path)) {
            Some(Ok(path)) => repo.marks.get(path.as_bytes()).copied(),
            _ => repo.marks.get(location.path.as_bytes()).copied(),
        }
    }

    // ---------------------------------------------------------------------------------------
    // Change signs.
    // ---------------------------------------------------------------------------------------

    /// Asks for the index versions that are not known, and sets the timer that finds the
    /// hunks of buffers that changed.
    fn collect_signs(&mut self) {
        // Buffers wiped out since.
        let before = self.git.signs.len();
        let buffers = &self.buffers;
        self.git.signs.retain(|id, _| buffers.get(*id).is_some());
        let mut changed = self.git.signs.len() != before;
        let ids: Vec<BufferId> = self.buffers.iter().map(|(id, _)| id).collect();
        let mut stale = false;
        for buffer in ids {
            let Some(buf) = self.buffers.get(buffer) else {
                continue;
            };
            let loaded = matches!(buf.load_state(), LoadState::Loaded | LoadState::New);
            let (location, revision) = (buf.location().cloned(), buf.revision());
            let (encoding, binary) = (buf.file().encoding, buf.file().binary);
            // Unloaded, or no longer in an open repository (renamed out of it, or its
            // project is no longer trusted): no signs.
            let found = self.open_repo_of(buffer).filter(|_| loaded);
            let Some((index, path)) = found else {
                changed |= self.git.signs.remove(&buffer).is_some();
                continue;
            };
            let signs = self.git.signs.entry(buffer).or_default();
            if signs.location != location {
                // A new file (or the first look): its own index version.
                changed |= !signs.hunks.is_empty();
                *signs = BufferSigns {
                    location,
                    ..BufferSigns::default()
                };
            }
            match signs.base_state {
                BaseState::Unknown => {
                    self.git.next_request += 1;
                    let serial = self.git.next_request;
                    signs.base_state = BaseState::Pending(serial);
                    let Some(repo) = self.git.repos.get(index) else {
                        continue;
                    };
                    let command = GitCommand::IndexText {
                        env: repo.env.clone(),
                        root: repo.root.clone(),
                        path,
                        buffer,
                        serial,
                        limit: self.git.settings.index_limit,
                        encoding,
                        binary,
                    };
                    self.git_effect(command);
                }
                BaseState::Pending(_) => {}
                BaseState::Known => {
                    let wanted = Some((revision, signs.base_serial));
                    let asked = signs.pending.map(|(_, r, b)| (r, b));
                    if signs.compared != wanted && asked != wanted {
                        stale = true;
                    }
                }
            }
        }
        if changed {
            self.redraw = true;
        }
        if stale && !self.git.signs_timer {
            self.git.signs_timer = true;
            self.effects.push(Effect::SetTimer {
                id: GIT_SIGNS_TIMER,
                after: SIGNS_DEBOUNCE,
            });
        }
    }

    /// The signs timer: finds the hunks of the buffers whose text or base changed, in the
    /// background.
    pub(super) fn git_signs_timer(&mut self) {
        self.git.signs_timer = false;
        let buffers: Vec<BufferId> = self.git.signs.keys().copied().collect();
        for buffer in buffers {
            let Some(buf) = self.buffers.get(buffer) else {
                self.git.signs.remove(&buffer);
                continue;
            };
            let revision = buf.revision();
            let text = buf.text().clone();
            let Some(signs) = self.git.signs.get_mut(&buffer) else {
                continue;
            };
            if signs.base_state != BaseState::Known {
                continue;
            }
            let wanted = (revision, signs.base_serial);
            if signs.compared == Some(wanted)
                || signs.pending.map(|(_, r, b)| (r, b)) == Some(wanted)
            {
                continue;
            }
            let Some(base) = signs.base.clone() else {
                // Not in the index: no signs.
                signs.hunks.clear();
                signs.compared = Some(wanted);
                self.redraw = true;
                continue;
            };
            self.next_diff += 1;
            let serial = self.next_diff;
            signs.pending = Some((serial, revision, signs.base_serial));
            self.effects.push(Effect::Diff(Box::new(DiffJob {
                key: DiffKey::Signs(buffer),
                serial,
                options: DiffOptions::default(),
                kind: DiffJobKind::Hunks { base, text },
            })));
        }
    }

    /// A background comparison of a buffer with its index version is done.
    pub(super) fn git_hunks_done(
        &mut self,
        buffer: BufferId,
        serial: u64,
        outcome: Result<DiffOutcome, DiffError>,
    ) {
        let Some(signs) = self.git.signs.get_mut(&buffer) else {
            return;
        };
        let Some((pending, revision, base)) = signs.pending else {
            return;
        };
        if pending != serial {
            return;
        }
        signs.pending = None;
        match outcome {
            Ok(DiffOutcome::Hunks(hunks)) => {
                signs.hunks = hunks;
                signs.compared = Some((revision, base));
                self.redraw = true;
            }
            Ok(DiffOutcome::Comparison(_)) => {}
            // A file too large to diff shows no signs.
            Err(_) => {
                signs.hunks.clear();
                signs.compared = Some((revision, base));
            }
        }
    }

    fn index_text_arrived(
        &mut self,
        buffer: BufferId,
        serial: u64,
        path: Vec<u8>,
        result: Result<Option<Text>, GitError>,
    ) {
        let Some(signs) = self.git.signs.get_mut(&buffer) else {
            return;
        };
        if signs.base_state != BaseState::Pending(serial) {
            return;
        }
        signs.base_state = BaseState::Known;
        signs.base_serial += 1;
        signs.git_path = Some(path);
        (signs.base, signs.base_error) = match result {
            Ok(base) => (base, None),
            // Over the size limit, not valid in the buffer's encoding, or `git` failed: no
            // signs for the file.
            Err(error) => {
                tracing::debug!(%error, "no index version for change signs");
                (None, Some(error.to_string()))
            }
        };
        self.redraw = true;
    }

    /// The index version of the current buffer's file, or why there is none (with a message
    /// shown).
    fn index_version(&mut self) -> Option<Text> {
        let signs = self.git.signs.get(&self.window.buffer());
        match signs.map(|s| (s.base_state, s.base.clone(), s.base_error.clone())) {
            Some((BaseState::Known, Some(base), _)) => Some(base),
            Some((BaseState::Known, None, Some(error))) => {
                self.error(format!("vied: git: {error}"));
                None
            }
            Some((BaseState::Known, None, None)) => {
                self.error("vied: the file is not in the index");
                None
            }
            _ => {
                self.error("vied: the index version is not read yet; try again");
                None
            }
        }
    }

    /// The index of a repository changed: the index versions of its files are read again.
    fn index_changed(&mut self, index: usize) {
        let Some(repo) = self.git.repos.get(index) else {
            return;
        };
        let (env, root) = (repo.env.clone(), repo.root.clone());
        for (id, buf) in &self.buffers {
            let inside = buf
                .location()
                .is_some_and(|l| l.env == env && covers(&root, &l.path));
            if inside && let Some(signs) = self.git.signs.get_mut(&id) {
                signs.base_state = BaseState::Unknown;
            }
        }
    }

    /// The hunks of the current buffer against the index, if Git tracks its file.
    pub(super) fn current_hunks(&self) -> Option<&[Hunk]> {
        self.git
            .signs
            .get(&self.window.buffer())
            .map(|s| s.hunks.as_slice())
    }

    /// The change signs of a buffer on the lines `first..=last`: `+` added, `~` changed, `_`
    /// deleted below the line, and `‾` deleted above the first line.
    #[must_use]
    pub fn git_signs(
        &self,
        buffer: BufferId,
        first: LineIdx,
        last: LineIdx,
    ) -> Vec<(LineIdx, char)> {
        let Some(signs) = self
            .git
            .signs
            .get(&buffer)
            .filter(|_| self.git.settings.signs)
        else {
            return Vec::new();
        };
        let (first, last) = (first.get(), last.get());
        let mut out = Vec::new();
        for hunk in &signs.hunks {
            if hunk.after.is_empty() {
                let line = hunk_line(hunk);
                if (first..=last).contains(&line)
                    && let Some(sign) = hunk_sign(hunk, line)
                {
                    out.push((LineIdx::new(line), sign));
                }
                continue;
            }
            let from = hunk.after.start.max(first);
            let to = hunk.after.end.min(last.saturating_add(1));
            out.extend(
                (from..to).filter_map(|line| Some((LineIdx::new(line), hunk_sign(hunk, line)?))),
            );
        }
        out.sort_by_key(|(line, _)| *line);
        out.dedup_by_key(|(line, _)| *line);
        out
    }

    /// The group of the change sign on `line`, if it has one.
    #[must_use]
    pub fn git_sign_group(&self, buffer: BufferId, line: LineIdx) -> Option<Group> {
        // Called for every gutter row of every frame: scans the hunks without allocating.
        let line = line.get();
        if !self.git.settings.signs {
            return None;
        }
        let sign = self
            .git
            .signs
            .get(&buffer)?
            .hunks
            .iter()
            .find_map(|hunk| hunk_sign(hunk, line))?;
        Some(match sign {
            '+' => Group::GitSignAdd,
            '~' => Group::GitSignChange,
            _ => Group::GitSignDelete,
        })
    }

    /// Whether a buffer has change signs.
    pub(super) fn has_git_signs(&self, buffer: BufferId) -> bool {
        self.git.settings.signs
            && self
                .git
                .signs
                .get(&buffer)
                .is_some_and(|s| !s.hunks.is_empty())
    }

    /// `]h` and `[h`: the first line of the `count`th next or previous hunk of changes
    /// against the index; a deletion is shown on the line above it.
    pub(super) fn git_hunk_motion(
        &mut self,
        forward: bool,
        count: Option<Count>,
    ) -> Option<MotionOutcome> {
        let starts: Vec<usize> = self.current_hunks()?.iter().map(hunk_line).collect();
        let cursor = self.window.cursor().line.get();
        let mut line = cursor;
        for _ in 0..count.map_or(1, Count::get) {
            let next = if forward {
                starts.iter().copied().find(|&s| s > line)
            } else {
                starts.iter().rev().copied().find(|&s| s < line)
            };
            match next {
                Some(next) => line = next,
                None => break,
            }
        }
        if line == cursor {
            return None;
        }
        let line = line.min(self.line_count().saturating_sub(1));
        Some(MotionOutcome {
            pos: Position::new(LineIdx::new(line), ByteCol::ZERO),
            kind: MotionKind::Exclusive,
            curswant: Curswant::Update,
            keep_end: false,
        })
    }

    /// The hunk of the current buffer at the cursor line.
    fn hunk_at_cursor(&self) -> Option<Hunk> {
        let line = self.window.cursor().line.get();
        self.current_hunks()?
            .iter()
            .find(|h| h.after.contains(&line) || (h.after.is_empty() && hunk_line(h) == line))
            .cloned()
    }

    // ---------------------------------------------------------------------------------------
    // Commands.
    // ---------------------------------------------------------------------------------------

    /// `:Git {subcommand}`: `hunk preview`, `hunk reset`, `blame`, and `diff`.
    pub(super) fn ex_git(&mut self, args: &str) {
        let words: Vec<&str> = args.split_whitespace().collect();
        match words.as_slice() {
            ["hunk", "preview"] => self.git_hunk_preview(),
            ["hunk", "reset"] => self.git_hunk_reset(),
            ["blame"] => self.git_blame_command(),
            ["diff"] => self.git_diff(),
            _ => self.error(format!(
                "vied: :Git {}: use hunk preview, hunk reset, blame, or diff",
                args.trim()
            )),
        }
    }

    /// Fails with a message unless the current buffer's file is in an open repository.
    fn require_repo(&mut self) -> Option<(usize, Vec<u8>)> {
        let buffer = self.window.buffer();
        if let Some(found) = self.open_repo_of(buffer) {
            return Some(found);
        }
        let untrusted = self
            .current_buffer()
            .and_then(|b| b.location())
            .and_then(|l| self.repo_index(l))
            .and_then(|i| self.git.repos.get(i))
            .is_some_and(|r| r.state == RepoState::Untrusted);
        if untrusted {
            self.error("vied: Git is off until the project is trusted (:Trust)");
        } else {
            self.error("vied: the file is not in a Git repository");
        }
        None
    }

    /// `:Git hunk preview`: shows the hunk at the cursor in a popup, the index's lines with
    /// `-` and the buffer's with `+`.
    fn git_hunk_preview(&mut self) {
        if self.require_repo().is_none() {
            return;
        }
        let Some(hunk) = self.hunk_at_cursor() else {
            self.error("vied: no hunk at the cursor");
            return;
        };
        let buffer = self.window.buffer();
        let base = self.git.signs.get(&buffer).and_then(|s| s.base.clone());
        let Some(text) = self.text().cloned() else {
            return;
        };
        let mut lines = vec![format!(
            "@@ -{},{} +{},{} @@",
            hunk.before.start + 1,
            hunk.before.len(),
            hunk.after.start + 1,
            hunk.after.len()
        )];
        if let Some(base) = &base {
            lines.extend(
                hunk.before
                    .clone()
                    .filter_map(|l| base.line(LineIdx::new(l)).map(|s| format!("-{s}"))),
            );
        }
        lines.extend(
            hunk.after
                .clone()
                .filter_map(|l| text.line(LineIdx::new(l)).map(|s| format!("+{s}"))),
        );
        self.open_popup(lines);
    }

    /// `:Git hunk reset`: puts back the index's lines of the hunk at the cursor, as one
    /// change that `u` undoes.
    fn git_hunk_reset(&mut self) {
        if self.require_repo().is_none() {
            return;
        }
        let Some(hunk) = self.hunk_at_cursor() else {
            self.error("vied: no hunk at the cursor");
            return;
        };
        let Some(base) = self.index_version() else {
            return;
        };
        let lines: Vec<String> = hunk
            .before
            .clone()
            .filter_map(|l| base.line(LineIdx::new(l)).map(|s| s.to_string()))
            .collect();
        let Some(text) = self.text().cloned() else {
            return;
        };
        let Some(edits) =
            super::diff::replacement_edits(&text, &[(hunk.after.start, hunk.after.len(), lines)])
        else {
            return;
        };
        if !self.check_modifiable() {
            return;
        }
        self.commit_undo();
        if self.apply_edits(edits).is_some() {
            let line = hunk.after.start.min(self.line_count().saturating_sub(1));
            self.move_to_line(LineIdx::new(line), true);
            self.commit_undo();
        }
    }

    /// `:Git blame`: shows who last changed the cursor line, counting unsaved edits.
    fn git_blame_command(&mut self) {
        if self.require_repo().is_none() {
            return;
        }
        let line = self.window.cursor().line.get();
        self.request_blame(self.window.buffer(), line, true);
    }

    fn request_blame(&mut self, buffer: BufferId, line: usize, command: bool) {
        let Some((index, path)) = self.open_repo_of(buffer) else {
            return;
        };
        let Some(buf) = self.buffers.get(buffer) else {
            return;
        };
        let (revision, contents) = (buf.revision(), buf.text().clone());
        // The bytes of the file as `git` compares them with its history: as it was read.
        let file = buf.file();
        let format = SaveFormat {
            encoding: file.encoding,
            bom: file.bom,
            line_ending: file.line_ending,
            final_newline: file.end_of_line,
        };
        let Some(repo) = self.git.repos.get(index) else {
            return;
        };
        self.git.next_request += 1;
        let request = self.git.next_request;
        let pending = Some((request, buffer, line, revision));
        if command {
            self.git.blame.command = pending;
        } else {
            self.git.blame.automatic = pending;
        }
        let blame = GitCommand::Blame {
            request,
            env: repo.env.clone(),
            root: repo.root.clone(),
            path,
            line: line + 1,
            contents,
            format,
        };
        self.git_effect(blame);
    }

    fn blame_arrived(&mut self, request: u64, result: Result<Blame, GitError>) {
        let blame = &mut self.git.blame;
        let (command, (_, buffer, line, revision)) =
            if let Some(pending) = blame.command.take_if(|p| p.0 == request) {
                (true, pending)
            } else if let Some(pending) = blame.automatic.take_if(|p| p.0 == request) {
                (false, pending)
            } else {
                return;
            };
        match result {
            Ok(blame) => {
                let text = blame.to_string();
                // The blame at the end of the cursor line stays the cursor line's.
                let on_line =
                    self.window.buffer() == buffer && self.window.cursor().line.get() == line;
                if command {
                    self.info(text.clone());
                }
                if !command || on_line {
                    self.git.blame.shown = Some((buffer, line, revision, text));
                }
                self.redraw = true;
            }
            Err(error) if command => self.error(format!("vied: git: {error}")),
            Err(error) => tracing::debug!(%error, "no blame for the cursor line"),
        }
    }

    /// With `[git] blame`, sets the timer that asks for the blame of the cursor line once
    /// the cursor stays on it.
    fn collect_blame(&mut self) {
        let buffer = self.window.buffer();
        let Some(revision) = self.buffers.get(buffer).map(|b| b.revision()) else {
            return;
        };
        let line = self.window.cursor().line.get();
        let here = (buffer, line, revision);
        let shown = self
            .git
            .blame
            .shown
            .as_ref()
            .is_some_and(|(b, l, r, _)| (*b, *l, *r) == here);
        if shown
            || self.blame_commanded(here)
            || self.git.blame.waiting == Some(here)
            || self.git.blame.asked == Some(here)
            || self.open_repo_of(buffer).is_none()
        {
            return;
        }
        self.git.blame.waiting = Some(here);
        self.effects.push(Effect::SetTimer {
            id: GIT_BLAME_TIMER,
            after: BLAME_DELAY,
        });
    }

    /// The blame timer: asks for the blame of the line the cursor stayed on.
    pub(super) fn git_blame_timer(&mut self) {
        let Some((buffer, line, revision)) = self.git.blame.waiting.take() else {
            return;
        };
        let here = self.buffers.get(buffer).map(|b| b.revision()) == Some(revision)
            && self.window.buffer() == buffer
            && self.window.cursor().line.get() == line;
        if here && !self.blame_commanded((buffer, line, revision)) {
            self.git.blame.asked = Some((buffer, line, revision));
            self.request_blame(buffer, line, false);
        }
    }

    /// Whether an answer to `:Git blame` for the line is on its way: it is shown at the end
    /// of the line too, so `[git] blame` need not ask.
    fn blame_commanded(&self, here: (BufferId, usize, Revision)) -> bool {
        self.git
            .blame
            .command
            .is_some_and(|(_, b, l, r)| (b, l, r) == here)
    }

    /// The blame shown at the end of a line with `[git] blame`.
    #[must_use]
    pub fn line_blame(&self, buffer: BufferId, line: LineIdx) -> Option<&str> {
        if !self.git.settings.blame {
            return None;
        }
        let (b, l, revision, text) = self.git.blame.shown.as_ref()?;
        let current = self.buffers.get(buffer).map(|b| b.revision()) == Some(*revision);
        (*b == buffer && *l == line.get() && current).then_some(text.as_str())
    }

    /// `:Git diff`: compares the buffer with the version of its file in the index, in diff
    /// mode, the index version in a read-only buffer on the left.
    fn git_diff(&mut self) {
        let Some((_, path)) = self.require_repo() else {
            return;
        };
        let Some(base) = self.index_version() else {
            return;
        };
        let path = self
            .git
            .signs
            .get(&self.window.buffer())
            .and_then(|s| s.git_path.clone())
            .unwrap_or(path);
        let name = format!("[index] {}", String::from_utf8_lossy(&path));
        self.open_diff_base(&name, base);
    }

    /// Splits the window to the left, shows `text` there in a new read-only buffer named
    /// `name`, and compares it with the current buffer in diff mode.
    pub(super) fn open_diff_base(&mut self, name: &str, text: Text) {
        // Both must fit in the diff, or neither is added (review M6 H-3).
        if !self.diff_has_room_for_base(self.window.buffer()) {
            return;
        }
        let current = self.window_id();
        // The base is a copy of a version of the file, so it shares the file's place on the
        // persistence skip list (review M8 M-4).
        let skip_listed = self
            .buffers
            .get(self.window.buffer())
            .is_some_and(Buffer::may_be_skip_listed);
        let base = self.add_buffer(None, None);
        if let Some(buf) = self.buffers.get_mut(base) {
            buf.set_listing(BufferKind::DiffBase, name, text);
            if skip_listed {
                buf.set_skip_listed(true);
            }
        }
        if !self.split_window_at(Direction::Row, None, None, Some(false)) {
            self.remove_buffer(base, Removal::Wipe, true);
            return;
        }
        self.show_buffer(base, Leave::Hide, ReturnColumn::LineStart);
        self.ex_diffthis();
        if self.enter_window(current) {
            self.ex_diffthis();
        }
        self.layout();
    }
}

/// What a status says of a repository's index: the commit `HEAD` names, and the files whose
/// index version differs from it, with the version's object name. It changes whenever the
/// index version of a file changes, and not when only the work tree does.
#[derive(Debug, PartialEq, Eq)]
struct IndexKey<'a> {
    head: Option<&'a str>,
    staged: Vec<(&'a [u8], Option<&'a str>)>,
}

/// The [`IndexKey`] of a status.
fn index_key(status: &RepoStatus) -> IndexKey<'_> {
    let staged = status.files.iter().filter(|file| match &file.kind {
        StatusKind::Changed { index, .. } | StatusKind::Renamed { index, .. } => {
            *index != Change::Unmodified
        }
        StatusKind::Conflicted => true,
        StatusKind::Untracked | StatusKind::Ignored => false,
    });
    IndexKey {
        head: status.branch.oid.as_deref(),
        staged: staged
            .map(|file| (file.path.as_slice(), file.index_oid.as_deref()))
            .collect(),
    }
}

/// The line a hunk is shown on and `]h` goes to: its first line, or for a deletion the line
/// above it.
pub(super) fn hunk_line(hunk: &Hunk) -> usize {
    if hunk.after.is_empty() {
        hunk.after.start.saturating_sub(1)
    } else {
        hunk.after.start
    }
}

/// The change sign a hunk puts on `line`: `+` added, `~` changed, `_` deleted below the line,
/// and `‾` deleted above the first line.
fn hunk_sign(hunk: &Hunk, line: usize) -> Option<char> {
    if hunk.after.is_empty() {
        let sign = if hunk.after.start == 0 { '‾' } else { '_' };
        return (hunk_line(hunk) == line).then_some(sign);
    }
    if !hunk.after.contains(&line) {
        return None;
    }
    Some(if hunk.before.is_empty() { '+' } else { '~' })
}

#[cfg(test)]
mod tests;
