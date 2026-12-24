//! The file tree's model (design §14.1, plan M3.7): a root directory, the directories listed
//! so far, which of them are expanded, and the rows the tree shows.
//!
//! Directories are listed lazily: [`FileTree::wanted`] names the expanded directories that
//! have no listing yet, the file service lists them through the environment, and
//! [`FileTree::listed`] stores what it found. A listing carries the directory's `.gitignore`,
//! from which a matcher is built with the `ignore` crate, so that the rules work in any
//! environment: an entry is ignored when the nearest `.gitignore` on its way up to the root
//! that has an opinion ignores it (a negation re-includes it), or when its directory is
//! ignored, as Git decides.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

use contracts::*;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::core::location::{EnvId, EnvPath, Location};

/// An entry of a directory, as listed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TreeEntry {
    /// Its name, as the file system has it.
    pub name: Vec<u8>,
    /// It is a directory, or a symbolic link to one.
    pub directory: bool,
}

/// A directory as the file service lists it for the tree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TreeListing {
    /// Its entries, in no particular order.
    pub entries: Vec<TreeEntry>,
    /// The contents of its `.gitignore`, if it has one.
    pub gitignore: Option<String>,
}

/// A change to files that the file tree asks the file service for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeOperation {
    /// Create a file, or a directory, and the directories missing on the way to it. Nothing
    /// may be there yet.
    Create {
        /// What to create.
        location: Location,
        /// Create a directory.
        directory: bool,
    },
    /// Rename or move a file or directory; nothing may be at the new name yet.
    Rename {
        /// What to rename.
        from: Location,
        /// Its new name.
        to: Location,
    },
    /// Remove a file, or a directory with everything in it.
    Remove {
        /// What to remove.
        location: Location,
        /// It is a directory.
        directory: bool,
    },
    /// Copy a file, or a directory with everything in it; nothing may be at the copy's name
    /// yet.
    Copy {
        /// What to copy.
        from: Location,
        /// Where the copy goes.
        to: Location,
    },
}

impl TreeOperation {
    /// Returns the directories whose listings the operation changes.
    #[must_use]
    pub fn changed_directories(&self) -> Vec<EnvPath> {
        let parent = |location: &Location| location.path.parent();
        match self {
            Self::Create { location, .. } | Self::Remove { location, .. } => {
                parent(location).into_iter().collect()
            }
            Self::Rename { from, to } | Self::Copy { from, to } => {
                let mut dirs: Vec<EnvPath> =
                    [parent(from), parent(to)].into_iter().flatten().collect();
                dirs.dedup();
                dirs
            }
        }
    }
}

/// What a row of the tree shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowKind {
    /// The root directory, on the first row.
    Root,
    /// A directory, and whether it is expanded.
    Directory {
        /// Its entries are shown below it.
        expanded: bool,
    },
    /// A file.
    File,
    /// A note under a directory that could not be listed, or is being listed.
    Note,
}

/// A row of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    /// The path the row shows; for a note, its directory.
    pub path: EnvPath,
    /// How deep it is: the root is 0, its entries 1.
    pub depth: usize,
    /// What it shows.
    pub kind: RowKind,
    /// Its `.gitignore` rules ignore it.
    pub ignored: bool,
}

/// What is known of a directory.
#[derive(Debug, Clone)]
enum DirState {
    /// Its listing was asked for.
    Loading,
    /// Its entries, and the matcher built from its `.gitignore`.
    Loaded {
        entries: Vec<TreeEntry>,
        ignore: Option<Gitignore>,
    },
    /// It could not be listed.
    Failed(String),
}

/// A file tree rooted at a directory of an environment.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::location::{EnvPath, Location};
/// use vied::core::tree::{FileTree, RowKind, TreeEntry, TreeListing};
///
/// let root = EnvPath::new("/project")?;
/// let mut tree = FileTree::new(Location::local(root.clone()));
/// assert_eq!(tree.wanted(), [root.clone()]);
/// let entries = vec![
///     TreeEntry { name: b"src".to_vec(), directory: true },
///     TreeEntry { name: b"main.rs".to_vec(), directory: false },
/// ];
/// tree.listed(&root, Ok(TreeListing { entries, gitignore: None }));
/// assert_eq!(tree.lines(), ["/project/", "▸ src/", "  main.rs"]);
/// assert_eq!(tree.rows()[1].kind, RowKind::Directory { expanded: false });
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct FileTree {
    env: EnvId,
    root: EnvPath,
    dirs: HashMap<EnvPath, DirState>,
    expanded: BTreeSet<EnvPath>,
    show_hidden: bool,
    show_ignored: bool,
    rows: Vec<TreeRow>,
}

/// The marker before a collapsed directory.
const COLLAPSED: &str = "▸ ";
/// The marker before an expanded directory.
const EXPANDED: &str = "▾ ";
/// The indent of each level.
const INDENT: &str = "  ";

#[invariant(
    self.rows.first().is_some_and(|row| row.kind == RowKind::Root && row.path == self.root),
    "the first row is the root"
)]
impl FileTree {
    /// Creates a tree rooted at `root`, expanded and not yet listed; hidden and ignored
    /// entries are not shown.
    #[must_use]
    pub fn new(root: Location) -> Self {
        let mut expanded = BTreeSet::new();
        expanded.insert(root.path.clone());
        Self {
            env: root.env,
            rows: vec![root_row(&root.path)],
            root: root.path,
            dirs: HashMap::new(),
            expanded,
            show_hidden: false,
            show_ignored: false,
        }
    }

    /// Returns the root directory.
    #[must_use]
    pub fn root(&self) -> Location {
        Location {
            env: self.env.clone(),
            path: self.root.clone(),
        }
    }

    /// Returns the environment of the tree's files.
    #[must_use]
    pub fn env(&self) -> EnvId {
        self.env.clone()
    }

    /// Makes `root` the root, expanded; what was listed is kept.
    pub fn set_root(&mut self, root: EnvPath) {
        self.expanded.insert(root.clone());
        self.root = root;
        self.rebuild();
    }

    /// Returns `true` if `path` is the root or inside it.
    #[must_use]
    pub fn contains(&self, path: &EnvPath) -> bool {
        is_within(path, &self.root)
    }

    /// Returns the rows shown, the root first.
    #[must_use]
    pub fn rows(&self) -> &[TreeRow] {
        &self.rows
    }

    /// Returns the index of the row showing `path`, if it is shown.
    #[must_use]
    pub fn row_of(&self, path: &EnvPath) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| row.kind != RowKind::Note && &row.path == path)
    }

    /// Returns `true` while hidden entries (names starting with `.`) are shown.
    #[must_use]
    pub fn shows_hidden(&self) -> bool {
        self.show_hidden
    }

    /// Returns `true` while entries that `.gitignore` rules ignore are shown.
    #[must_use]
    pub fn shows_ignored(&self) -> bool {
        self.show_ignored
    }

    /// Shows hidden entries, or stops showing them.
    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        self.rebuild();
    }

    /// Shows ignored entries, or stops showing them.
    pub fn toggle_ignored(&mut self) {
        self.show_ignored = !self.show_ignored;
        self.rebuild();
    }

    /// Expands directory `path`, or collapses it if it is expanded; the root stays expanded.
    /// Directories inside it keep their state for when it is expanded again.
    pub fn toggle(&mut self, path: &EnvPath) {
        if *path == self.root {
            return;
        }
        if !self.expanded.remove(path) {
            self.expanded.insert(path.clone());
        }
        self.rebuild();
    }

    /// Expands `path` and every directory between the root and it.
    pub fn expand_to(&mut self, path: &EnvPath) {
        let mut dir = Some(path.clone());
        while let Some(current) = dir {
            if !is_within(&current, &self.root) {
                break;
            }
            dir = current.parent().filter(|_| current != self.root);
            self.expanded.insert(current);
        }
        self.rebuild();
    }

    /// Returns `true` if directory `path` is expanded.
    #[must_use]
    pub fn is_expanded(&self, path: &EnvPath) -> bool {
        self.expanded.contains(path)
    }

    /// Returns `true` if directory `path` has been listed (or could not be).
    #[must_use]
    pub fn is_listed(&self, path: &EnvPath) -> bool {
        matches!(
            self.dirs.get(path),
            Some(DirState::Loaded { .. } | DirState::Failed(_))
        )
    }

    /// Returns `true` if directory `path` could not be listed.
    #[must_use]
    pub fn listing_failed(&self, path: &EnvPath) -> bool {
        matches!(self.dirs.get(path), Some(DirState::Failed(_)))
    }

    /// Returns the expanded directories shown that need listing, and records that their
    /// listings were asked for.
    pub fn wanted(&mut self) -> Vec<EnvPath> {
        let mut wanted = Vec::new();
        self.collect_wanted(&self.root.clone(), &mut wanted);
        for path in &wanted {
            self.dirs.insert(path.clone(), DirState::Loading);
        }
        if !wanted.is_empty() {
            self.rebuild();
        }
        wanted
    }

    /// Returns the expanded directories shown that have been listed, for listing again.
    #[must_use]
    pub fn listed_and_expanded(&self) -> Vec<EnvPath> {
        self.rows
            .iter()
            .filter(|row| {
                matches!(
                    row.kind,
                    RowKind::Root | RowKind::Directory { expanded: true }
                ) && self.is_listed(&row.path)
            })
            .map(|row| row.path.clone())
            .collect()
    }

    /// Returns `true` if the tree asked for `path`'s listing or has one, so that a listing
    /// of it is for the tree.
    #[must_use]
    pub fn knows(&self, path: &EnvPath) -> bool {
        self.dirs.contains_key(path)
    }

    /// Stores the listing of `dir`, or why it could not be listed.
    pub fn listed(&mut self, dir: &EnvPath, listing: Result<TreeListing, String>) {
        let state = match listing {
            Ok(listing) => DirState::Loaded {
                ignore: listing
                    .gitignore
                    .as_deref()
                    .and_then(|text| build_ignore(dir, text)),
                entries: listing.entries,
            },
            Err(reason) => DirState::Failed(reason),
        };
        self.dirs.insert(dir.clone(), state);
        self.rebuild();
    }

    /// Forgets what is known of `dir` and what is inside it, so that it is listed again
    /// when shown.
    pub fn forget(&mut self, dir: &EnvPath) {
        self.dirs.retain(|path, _| !is_within(path, dir));
        self.rebuild();
    }

    /// Returns the directory the row at `index` stands for when something is created or
    /// pasted there: a directory row's own directory, or a file's directory.
    #[must_use]
    pub fn directory_at(&self, index: usize) -> Option<EnvPath> {
        let row = self.rows.get(index)?;
        match row.kind {
            RowKind::Root | RowKind::Directory { .. } | RowKind::Note => Some(row.path.clone()),
            RowKind::File => row.path.parent(),
        }
    }

    /// Returns `true` if directory `dir`'s listing has an entry named `name`.
    #[must_use]
    pub fn has_entry(&self, dir: &EnvPath, name: &[u8]) -> bool {
        match self.dirs.get(dir) {
            Some(DirState::Loaded { entries, .. }) => entries.iter().any(|e| e.name == name),
            _ => false,
        }
    }

    /// Returns the text of each row: the root's path, then each entry indented by its depth,
    /// directories with a marker and a trailing `/`.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        self.rows.iter().map(|row| self.line(row)).collect()
    }

    /// Returns the byte range of the name in the line of `row`, for highlighting.
    #[must_use]
    pub fn name_range(&self, row: &TreeRow) -> std::ops::Range<usize> {
        let line = self.line(row);
        Self::name_start(row).min(line.len())..line.len()
    }

    /// Returns where the name starts in the line of `row`, after the indent and the marker;
    /// the name runs to the end of the line.
    #[must_use]
    pub fn name_start(row: &TreeRow) -> usize {
        match row.kind {
            RowKind::Root => 0,
            RowKind::Directory { .. } => {
                INDENT.len() * row.depth.saturating_sub(1) + COLLAPSED.len()
            }
            RowKind::File | RowKind::Note => INDENT.len() * row.depth,
        }
    }
}

// Helpers that run while the rows are being rebuilt, outside the invariant's checks.
impl FileTree {
    fn collect_wanted(&self, dir: &EnvPath, wanted: &mut Vec<EnvPath>) {
        if !self.expanded.contains(dir) {
            return;
        }
        match self.dirs.get(dir) {
            None => wanted.push(dir.clone()),
            Some(DirState::Loaded { entries, .. }) => {
                for entry in entries.iter().filter(|e| e.directory) {
                    if let Ok(child) = dir.join(&entry.name) {
                        self.collect_wanted(&child, wanted);
                    }
                }
            }
            Some(DirState::Loading | DirState::Failed(_)) => {}
        }
    }

    fn line(&self, row: &TreeRow) -> String {
        let name = || {
            row.path
                .file_name()
                .map(|n| String::from_utf8_lossy(n).into_owned())
                .unwrap_or_default()
        };
        match row.kind {
            RowKind::Root => {
                let mut text = row.path.to_string();
                if !text.ends_with('/') {
                    text.push('/');
                }
                text
            }
            RowKind::Directory { expanded } => {
                let marker = if expanded { EXPANDED } else { COLLAPSED };
                format!("{}{marker}{}/", INDENT.repeat(row.depth - 1), name())
            }
            RowKind::File => format!("{}{}", INDENT.repeat(row.depth), name()),
            RowKind::Note => {
                let note = match self.dirs.get(&row.path) {
                    Some(DirState::Failed(reason)) => format!("! {reason}"),
                    _ => "(listing...)".to_string(),
                };
                format!("{}{note}", INDENT.repeat(row.depth))
            }
        }
    }

    /// Computes the rows from the root down through the expanded directories.
    fn rebuild(&mut self) {
        let mut rows = vec![root_row(&self.root)];
        self.push_children(&self.root, 1, false, &mut rows);
        self.rows = rows;
    }

    fn push_children(&self, dir: &EnvPath, depth: usize, ignored: bool, rows: &mut Vec<TreeRow>) {
        let note = |rows: &mut Vec<TreeRow>| {
            rows.push(TreeRow {
                path: dir.clone(),
                depth,
                kind: RowKind::Note,
                ignored,
            });
        };
        let entries = match self.dirs.get(dir) {
            Some(DirState::Loaded { entries, .. }) => entries,
            Some(DirState::Failed(_) | DirState::Loading) => return note(rows),
            None => return,
        };
        let mut shown: Vec<(&TreeEntry, bool)> = entries
            .iter()
            .filter(|e| self.show_hidden || e.name.first() != Some(&b'.'))
            .filter_map(|e| {
                let path = dir.join(&e.name).ok()?;
                let ignored = ignored || self.is_ignored(&path, e.directory);
                (self.show_ignored || !ignored).then_some((e, ignored))
            })
            .collect();
        shown.sort_by(|(a, _), (b, _)| compare_entries(a, b));
        for (entry, ignored) in shown {
            let Ok(path) = dir.join(&entry.name) else {
                continue;
            };
            if entry.directory {
                let expanded = self.expanded.contains(&path);
                rows.push(TreeRow {
                    path: path.clone(),
                    depth,
                    kind: RowKind::Directory { expanded },
                    ignored,
                });
                if expanded {
                    self.push_children(&path, depth + 1, ignored, rows);
                }
            } else {
                rows.push(TreeRow {
                    path,
                    depth,
                    kind: RowKind::File,
                    ignored,
                });
            }
        }
    }

    /// Decides whether `path` is ignored by the rules of the directories between it and the
    /// root: the nearest `.gitignore` with a matching rule decides.
    fn is_ignored(&self, path: &EnvPath, directory: bool) -> bool {
        let local = path.to_local();
        let mut dir = path.parent();
        while let Some(current) = dir {
            if !is_within(&current, &self.root) {
                break;
            }
            if let Some(DirState::Loaded {
                ignore: Some(rules),
                ..
            }) = self.dirs.get(&current)
            {
                let found = rules.matched(&local, directory);
                if found.is_ignore() {
                    return true;
                }
                if found.is_whitelist() {
                    return false;
                }
            }
            dir = current.parent().filter(|_| current != self.root);
        }
        false
    }
}

/// The row of the root directory.
fn root_row(root: &EnvPath) -> TreeRow {
    TreeRow {
        path: root.clone(),
        depth: 0,
        kind: RowKind::Root,
        ignored: false,
    }
}

/// Directories first, then by name without regard to case, then byte for byte.
fn compare_entries(a: &TreeEntry, b: &TreeEntry) -> Ordering {
    b.directory
        .cmp(&a.directory)
        .then_with(|| {
            let lower = |name: &[u8]| name.to_ascii_lowercase();
            lower(&a.name).cmp(&lower(&b.name))
        })
        .then_with(|| a.name.cmp(&b.name))
}

/// Returns `true` if `path` is `dir` or inside it.
#[must_use]
pub fn is_within(path: &EnvPath, dir: &EnvPath) -> bool {
    let (path, dir) = (path.as_bytes(), dir.as_bytes());
    let dir = dir.strip_suffix(b"/").unwrap_or(dir);
    match path.strip_prefix(dir) {
        Some(rest) => rest.is_empty() || rest.first() == Some(&b'/'),
        None => false,
    }
}

/// Builds the matcher of a directory's `.gitignore`; lines that are not valid globs are
/// skipped, as Git skips them.
fn build_ignore(dir: &EnvPath, text: &str) -> Option<Gitignore> {
    let mut builder = GitignoreBuilder::new(dir.to_local());
    for line in text.lines() {
        let _ = builder.add_line(None, line);
    }
    builder.build().ok().filter(|rules| !rules.is_empty())
}

/// Moves `path` from under `from` to under `to`: `from` itself becomes `to`, and a path
/// inside `from` keeps its place inside `to`. Returns `None` for a path outside `from`.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::location::EnvPath;
/// use vied::core::tree::moved_path;
///
/// let from = EnvPath::new("/p/old")?;
/// let to = EnvPath::new("/p/new")?;
/// assert_eq!(moved_path(&EnvPath::new("/p/old/a.rs")?, &from, &to), Some(EnvPath::new("/p/new/a.rs")?));
/// assert_eq!(moved_path(&from, &from, &to), Some(to.clone()));
/// assert_eq!(moved_path(&EnvPath::new("/p/older")?, &from, &to), None);
/// # Ok(())
/// # }
/// ```
#[must_use]
pub fn moved_path(path: &EnvPath, from: &EnvPath, to: &EnvPath) -> Option<EnvPath> {
    if !is_within(path, from) {
        return None;
    }
    let from_bytes = from
        .as_bytes()
        .strip_suffix(b"/")
        .unwrap_or(from.as_bytes());
    let rest = path.as_bytes().get(from_bytes.len()..)?;
    if rest.is_empty() {
        return Some(to.clone());
    }
    to.join(rest).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(p: &str) -> EnvPath {
        EnvPath::new(p).expect("absolute")
    }

    fn entry(name: &str, directory: bool) -> TreeEntry {
        TreeEntry {
            name: name.as_bytes().to_vec(),
            directory,
        }
    }

    fn listing(entries: &[(&str, bool)], gitignore: Option<&str>) -> TreeListing {
        TreeListing {
            entries: entries.iter().map(|(n, d)| entry(n, *d)).collect(),
            gitignore: gitignore.map(str::to_string),
        }
    }

    fn tree() -> FileTree {
        FileTree::new(Location::local(path("/p")))
    }

    #[test]
    fn directories_come_first_then_names_without_regard_to_case() {
        let mut tree = tree();
        assert_eq!(tree.wanted(), [path("/p")]);
        assert_eq!(tree.lines(), ["/p/", "  (listing...)"]);
        tree.listed(
            &path("/p"),
            Ok(listing(
                &[
                    ("b.txt", false),
                    ("Zed", true),
                    ("a.txt", false),
                    ("lib", true),
                ],
                None,
            )),
        );
        assert_eq!(
            tree.lines(),
            ["/p/", "▸ lib/", "▸ Zed/", "  a.txt", "  b.txt"]
        );
    }

    #[test]
    fn expanding_asks_for_the_listing_once() {
        let mut tree = tree();
        let _ = tree.wanted();
        tree.listed(&path("/p"), Ok(listing(&[("src", true)], None)));
        assert!(
            tree.wanted().is_empty(),
            "collapsed directories are not listed"
        );
        tree.toggle(&path("/p/src"));
        assert_eq!(tree.wanted(), [path("/p/src")]);
        assert!(tree.wanted().is_empty(), "asked for once");
        tree.listed(&path("/p/src"), Ok(listing(&[("main.rs", false)], None)));
        assert_eq!(tree.lines(), ["/p/", "▾ src/", "    main.rs"]);
        assert_eq!(tree.row_of(&path("/p/src/main.rs")), Some(2));
        // Collapsed and expanded again, it is not listed again.
        tree.toggle(&path("/p/src"));
        assert_eq!(tree.lines(), ["/p/", "▸ src/"]);
        tree.toggle(&path("/p/src"));
        assert!(tree.wanted().is_empty());
        assert_eq!(tree.rows().len(), 3);
    }

    #[test]
    fn a_directory_that_cannot_be_listed_says_why() {
        let mut tree = tree();
        let _ = tree.wanted();
        tree.listed(&path("/p"), Err("permission denied".into()));
        assert_eq!(tree.lines(), ["/p/", "  ! permission denied"]);
        assert_eq!(tree.rows()[1].kind, RowKind::Note);
        assert_eq!(tree.directory_at(1), Some(path("/p")));
    }

    #[test]
    fn hidden_entries_show_when_asked() {
        let mut tree = tree();
        let _ = tree.wanted();
        tree.listed(
            &path("/p"),
            Ok(listing(&[(".env", false), ("a", false)], None)),
        );
        assert_eq!(tree.lines(), ["/p/", "  a"]);
        tree.toggle_hidden();
        assert_eq!(tree.lines(), ["/p/", "  .env", "  a"]);
    }

    #[test]
    fn nested_gitignore_files_and_negations_decide_what_is_ignored() {
        let mut tree = tree();
        let _ = tree.wanted();
        tree.listed(
            &path("/p"),
            Ok(listing(
                &[
                    ("target", true),
                    ("src", true),
                    ("notes.log", false),
                    ("keep.log", false),
                ],
                Some("target/\n*.log\n!keep.log\n# a comment\n"),
            )),
        );
        assert_eq!(tree.lines(), ["/p/", "▸ src/", "  keep.log"]);
        tree.toggle(&path("/p/src"));
        let _ = tree.wanted();
        // The nested file re-includes one log and ignores generated code.
        tree.listed(
            &path("/p/src"),
            Ok(listing(
                &[("gen.rs", false), ("main.rs", false), ("debug.log", false)],
                Some("gen.rs\n!debug.log\n"),
            )),
        );
        assert_eq!(
            tree.lines(),
            [
                "/p/",
                "▾ src/",
                "    debug.log",
                "    main.rs",
                "  keep.log"
            ]
        );
        tree.toggle_ignored();
        let ignored: Vec<(String, bool)> = tree
            .rows()
            .iter()
            .map(|r| (r.path.to_string(), r.ignored))
            .collect();
        assert!(ignored.contains(&("/p/target".into(), true)));
        assert!(ignored.contains(&("/p/notes.log".into(), true)));
        assert!(ignored.contains(&("/p/src/gen.rs".into(), true)));
        assert!(ignored.contains(&("/p/src/main.rs".into(), false)));
        // Inside an ignored directory, everything is ignored.
        tree.toggle(&path("/p/target"));
        let _ = tree.wanted();
        tree.listed(&path("/p/target"), Ok(listing(&[("out.bin", false)], None)));
        let row = tree.row_of(&path("/p/target/out.bin")).expect("shown");
        assert!(tree.rows()[row].ignored);
    }

    #[test]
    fn expand_to_opens_every_directory_on_the_way() {
        let mut tree = tree();
        tree.expand_to(&path("/p/a/b/c.txt"));
        assert!(tree.is_expanded(&path("/p/a")));
        assert!(tree.is_expanded(&path("/p/a/b")));
        assert_eq!(tree.wanted(), [path("/p")]);
        tree.listed(&path("/p"), Ok(listing(&[("a", true)], None)));
        assert_eq!(tree.wanted(), [path("/p/a")]);
        tree.listed(&path("/p/a"), Ok(listing(&[("b", true)], None)));
        assert_eq!(tree.wanted(), [path("/p/a/b")]);
        tree.listed(&path("/p/a/b"), Ok(listing(&[("c.txt", false)], None)));
        assert_eq!(tree.row_of(&path("/p/a/b/c.txt")), Some(3));
    }

    #[test]
    fn a_new_root_keeps_what_was_listed() {
        let mut tree = tree();
        let _ = tree.wanted();
        tree.listed(&path("/p"), Ok(listing(&[("src", true)], None)));
        tree.set_root(path("/"));
        assert_eq!(tree.wanted(), [path("/")]);
        tree.listed(&path("/"), Ok(listing(&[("p", true)], None)));
        // The old root stays expanded, showing where it was.
        assert!(tree.wanted().is_empty(), "/p was listed already");
        assert_eq!(tree.lines(), ["/", "▾ p/", "  ▸ src/"]);
        tree.forget(&path("/p"));
        assert_eq!(tree.wanted(), [path("/p")]);
    }

    #[test]
    fn names_are_found_in_their_lines() {
        let mut tree = tree();
        let _ = tree.wanted();
        tree.listed(
            &path("/p"),
            Ok(listing(&[("src", true), ("a.rs", false)], None)),
        );
        let lines = tree.lines();
        for (row, line) in tree.rows().iter().zip(&lines) {
            let range = tree.name_range(row);
            let name = line.get(range).expect("in the line");
            assert!(name == "/p/" || name == "src/" || name == "a.rs", "{name}");
        }
    }

    #[test]
    fn paths_move_with_their_directory() {
        let from = path("/p/a");
        let to = path("/q");
        assert_eq!(
            moved_path(&path("/p/a/x/y"), &from, &to),
            Some(path("/q/x/y"))
        );
        assert_eq!(moved_path(&path("/p/ab"), &from, &to), None);
        assert!(is_within(&path("/p/a"), &path("/p")));
        assert!(is_within(&path("/p"), &path("/")));
        assert!(!is_within(&path("/pa"), &path("/p")));
    }
}
