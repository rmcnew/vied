//! The file tree sidebar (design §14.1, plan M3.7).
//!
//! Each tab page has its own tree, shown in a window at the left edge of the tab page that
//! holds a buffer of kind [`BufferKind::Tree`]: its lines are the tree's rows, so that Vim's
//! motions, searches, and the mouse work in it. The keys of design §14.1 act on the row under
//! the cursor while the parser waits for a command. Whether the tree is shown is the same in
//! every tab page: `:Tree toggle` opens or closes it in the current one, and entering another
//! tab page opens or closes it there to match. Each tree is rooted at its tab page's working
//! directory.
//!
//! Directories are listed lazily through the file service ([`Effect::ListTree`]), and the
//! expanded local ones are watched ([`Effect::WatchDirectory`]). File operations go through
//! the file service too; when they are done, open buffers follow: a renamed file's buffer
//! takes the new name, and a deleted file's unmodified buffer is deleted, while one with
//! changes is kept (and `d` warns of it first).

use std::collections::HashSet;

use crate::core::buffer::{BufferId, BufferKind};
use crate::core::event::Effect;
use crate::core::ex::CommandId;
use crate::core::keymap::{Key, KeyInput};
use crate::core::layout::{Direction, WindowId};
use crate::core::location::{EnvPath, Location};
use crate::core::options::{OptionId, OptionValue};
use crate::core::registers::{RegisterValue, WriteReason};
use crate::core::text::{ByteCol, LineIdx, Position, Text};
use crate::core::theme::Group;
use crate::core::tree::{FileTree, RowKind, TreeListing, TreeOperation, is_within, moved_path};

use super::Editor;
use super::buflist::{Removal, ReturnColumn};
use super::excmd::ExCall;
use super::files::{Prompt, PromptChoice, PromptPurpose};
use super::windows::Leave;

/// The width of the tree's window.
pub const TREE_WIDTH: usize = 30;

/// The name a tree buffer shows.
const TREE_NAME: &str = "[Tree]";

/// A line of text the command line asks for, and what it is for (Vim's `input()`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InputPrompt {
    /// The prompt before the text.
    pub(super) prompt: String,
    /// What the text is for.
    pub(super) purpose: InputPurpose,
}

/// What an input prompt's text is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum InputPurpose {
    /// `a` in the tree: the name of a file or directory to create in `dir`.
    Create { dir: Location },
    /// `r` in the tree: the new name of `from`, relative to the tree's root `root`.
    Rename { from: Location, root: EnvPath },
    /// `p` in the tree: the name of the copy of `from` in `dir`.
    Copy { from: Location, dir: Location },
    /// `grn`: the new name of the symbol under the cursor.
    LspRename,
    /// An answer for `ssh` while it connects (design Q1); a `hidden` one is a password and
    /// is not shown.
    Askpass { id: u64, hidden: bool },
}

/// Where `<CR>`, `o`, `s`, `v`, and `t` in the tree, and `<CR>`, `<C-s>`, `<C-v>`, and
/// `<C-t>` in the picker, open a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenIn {
    Window,
    Split,
    VerticalSplit,
    Tab,
}

impl Editor {
    // ---------------------------------------------------------------------------------------
    // Commands.
    // ---------------------------------------------------------------------------------------

    /// `:Tree [toggle]` and `:Tree reveal` (design §14.1).
    pub(super) fn ex_tree(&mut self, call: &ExCall) {
        debug_assert_eq!(call.id(), Some(CommandId::Tree));
        match call.command.args.trim() {
            "" | "toggle" => self.tree_toggle(),
            "reveal" => self.tree_reveal(),
            other => self.error(format!("vied: unknown :Tree subcommand: {other}")),
        }
    }

    /// Opens the tree in the current tab page, and in every other one when it is entered, or
    /// closes it everywhere.
    pub(super) fn tree_toggle(&mut self) {
        match self.tree_window() {
            Some(id) => {
                self.tree_shown = false;
                if !self.close_window(id, Leave::Hide) {
                    self.error("E444: Cannot close last window");
                }
            }
            None => {
                self.tree_shown = true;
                let _ = self.open_tree_window(true);
            }
        }
    }

    /// Shows the current window's file in the tree: opens the tree, expands the directories
    /// on the way to the file, and puts the cursor on it. A file outside the tree's root
    /// makes its directory the root.
    pub(super) fn tree_reveal(&mut self) {
        let file = if self.in_tree_buffer() {
            self.tab
                .previous
                .and_then(|id| self.window_by_id(id))
                .and_then(|w| self.buffers.get(w.buffer()))
                .and_then(|b| b.location().cloned())
        } else {
            self.current_buffer().and_then(|b| b.location().cloned())
        };
        let Some(file) = file else {
            self.error("vied: the window shows no file");
            return;
        };
        let id = match self.tree_window() {
            Some(id) => Some(id),
            None => {
                self.tree_shown = true;
                self.open_tree_window(true)
            }
        };
        let Some(id) = id else {
            return;
        };
        if id != self.window_id() {
            self.enter_window(id);
        }
        let Some(buffer) = self.tab.tree else {
            return;
        };
        let Some(dir) = file.path.parent() else {
            return;
        };
        self.with_tree(buffer, |tree| {
            if tree.env() != file.env || !tree.contains(&file.path) {
                tree.set_root(dir.clone());
            }
            tree.expand_to(&dir);
        });
        self.tree_reveal.insert(buffer, file.path);
        self.tree_try_reveal(buffer);
    }

    // ---------------------------------------------------------------------------------------
    // The window and its buffer.
    // ---------------------------------------------------------------------------------------

    /// Returns `true` if the current window shows a file tree.
    pub(super) fn in_tree_buffer(&self) -> bool {
        self.current_buffer()
            .is_some_and(|b| b.kind() == BufferKind::Tree)
    }

    /// Returns the window of the current tab page that shows its tree.
    pub(super) fn tree_window(&self) -> Option<WindowId> {
        let tree = self.tab.tree?;
        self.window_ids()
            .into_iter()
            .find(|&id| self.window_by_id(id).is_some_and(|w| w.buffer() == tree))
    }

    /// Returns `true` if every window of the current tab page but the current one shows a
    /// file tree.
    pub(super) fn only_trees_besides_current(&self) -> bool {
        let current = self.window_id();
        self.window_ids().into_iter().all(|id| {
            id == current
                || self
                    .window_by_id(id)
                    .is_some_and(|w| self.trees.contains_key(&w.buffer()))
        })
    }

    /// Closes the windows of the current tab page that show its file tree, leaving the tree
    /// shown in the other tab pages.
    pub(super) fn close_tree_windows_here(&mut self) {
        let shown = self.tree_shown;
        let current = self.window_id();
        for id in self.window_ids() {
            if id != current
                && self
                    .window_by_id(id)
                    .is_some_and(|w| self.trees.contains_key(&w.buffer()))
            {
                let _ = self.close_window(id, Leave::Hide);
            }
        }
        self.tree_shown = shown;
    }

    /// Returns the file tree a buffer shows.
    #[must_use]
    pub fn file_tree(&self, buffer: BufferId) -> Option<&FileTree> {
        self.trees.get(&buffer)
    }

    /// The highlight of line `line` of a tree buffer: where its name starts (it runs to the
    /// end of the line) and its group: `Directory` for directories, `NonText` for ignored entries and for a directory
    /// being listed, and `ErrorMsg` for why one could not be.
    #[must_use]
    pub fn tree_line_style(&self, buffer: BufferId, line: usize) -> Option<(usize, Group)> {
        let tree = self.trees.get(&buffer)?;
        let row = tree.rows().get(line)?;
        let group = match row.kind {
            RowKind::Note if tree.listing_failed(&row.path) => Group::ErrorMsg,
            RowKind::Note => Group::NonText,
            _ if row.ignored => Group::NonText,
            RowKind::Root | RowKind::Directory { .. } => Group::Directory,
            RowKind::File => return None,
        };
        Some((FileTree::name_start(row), group))
    }

    /// Opens the tree's window at the left edge of the tab page, making the tab page's tree
    /// if it has none. With `focus` the window becomes current; otherwise the current window
    /// stays current. Returns the window.
    fn open_tree_window(&mut self, focus: bool) -> Option<WindowId> {
        let root = self.tab.cwd.clone().or_else(|| self.cwd.clone());
        let Some(root) = root else {
            self.error("vied: the working directory is not known");
            return None;
        };
        let previous = self.window_id();
        let kept = self
            .tab
            .tree
            .filter(|b| self.trees.contains_key(b) && self.buffers.contains_key(*b));
        let buffer = match kept {
            Some(buffer) => buffer,
            None => {
                // Its buffer was wiped out: a new tree takes its place.
                if let Some(old) = self.tab.tree.take() {
                    self.trees.remove(&old);
                    self.tree_reveal.remove(&old);
                }
                let buffer = self.add_buffer(None, None);
                self.trees.insert(buffer, FileTree::new(root));
                self.tab.tree = Some(buffer);
                buffer
            }
        };
        if !self.split_window(Direction::Row, Some(TREE_WIDTH), Some(false)) {
            return None;
        }
        self.show_buffer(buffer, Leave::Hide, ReturnColumn::LineStart);
        for (id, value) in [
            (OptionId::Number, OptionValue::Bool(false)),
            (OptionId::RelativeNumber, OptionValue::Bool(false)),
            (OptionId::List, OptionValue::Bool(false)),
            (OptionId::Wrap, OptionValue::Bool(false)),
            (OptionId::CursorLine, OptionValue::Bool(true)),
            (OptionId::SignColumn, OptionValue::String("no".into())),
        ] {
            let _ = self.window.options_mut().set(id, value);
        }
        let id = self.window_id();
        self.tab.layout.set_fixed_width(id, true);
        self.with_tree(buffer, |_| {});
        self.layout();
        if !focus {
            self.enter_window(previous);
        }
        Some(id)
    }

    /// Opens or closes the tree of the tab page just entered, so that it is shown in every
    /// tab page or in none, and forgets the trees of tab pages that are gone.
    pub(super) fn sync_tree_panel(&mut self) {
        match (self.tree_shown, self.tree_window()) {
            (true, None) => {
                let _ = self.open_tree_window(false);
            }
            // A tree alone in its tab page stays: closing it would close the tab page.
            (false, Some(id)) if self.tab.layout.len() > 1 => {
                let _ = self.close_window(id, Leave::Hide);
            }
            _ => {}
        }
        let kept: HashSet<BufferId> = std::iter::once(&self.tab)
            .chain(&self.other_tabs)
            .filter_map(|tab| tab.tree)
            .collect();
        let gone: Vec<BufferId> = self
            .trees
            .keys()
            .copied()
            .filter(|b| !kept.contains(b))
            .collect();
        for buffer in gone {
            self.trees.remove(&buffer);
            self.tree_reveal.remove(&buffer);
            if self.windows_showing(buffer) == 0 {
                self.buffers.remove(buffer);
                self.search.texts.remove(buffer);
            }
        }
        self.update_tree_watches();
    }

    /// Changes a tree with `change`, asks for the listings it now needs, and shows its rows
    /// again, keeping the cursor of each window that shows it on the same entry.
    fn with_tree(&mut self, buffer: BufferId, change: impl FnOnce(&mut FileTree)) {
        let Some(tree) = self.trees.get(&buffer) else {
            return;
        };
        let windows: Vec<(WindowId, Option<EnvPath>, usize)> = self
            .window_ids()
            .into_iter()
            .filter_map(|id| {
                let window = self.window_by_id(id)?;
                (window.buffer() == buffer).then(|| {
                    let row = window.cursor().line.get();
                    let path = tree.rows().get(row).map(|r| r.path.clone());
                    (id, path, row)
                })
            })
            .collect();
        let Some(tree) = self.trees.get_mut(&buffer) else {
            return;
        };
        change(tree);
        let env = tree.env();
        for path in tree.wanted() {
            self.effects.push(Effect::ListTree {
                location: Location {
                    env: env.clone(),
                    path,
                },
            });
        }
        let lines = tree.lines();
        let rows: Vec<(Option<usize>, usize)> = windows
            .iter()
            .map(|(_, path, row)| (path.as_ref().and_then(|p| tree.row_of(p)), *row))
            .collect();
        let starts: Vec<usize> = tree
            .rows()
            .iter()
            .map(|r| tree.name_range(r).start)
            .collect();
        if let Some(buf) = self.buffers.get_mut(buffer) {
            buf.set_tree(TREE_NAME, Text::from(lines.join("\n").as_str()));
        }
        for ((id, _, _), (found, old)) in windows.into_iter().zip(rows) {
            let row = found.unwrap_or(old).min(lines.len().saturating_sub(1));
            let col = starts.get(row).copied().unwrap_or(0);
            self.with_window(id, |editor| {
                editor.set_cursor(Position::new(LineIdx::new(row), ByteCol::new(col)));
                editor.clamp_cursor_of_window();
                editor.scroll_to_cursor();
            });
        }
        self.update_tree_watches();
        self.redraw = true;
    }

    /// Watches the expanded local directories of every tree, and only those.
    fn update_tree_watches(&mut self) {
        let wanted: HashSet<Location> = self
            .trees
            .values()
            .flat_map(|tree| {
                let env = tree.env();
                tree.listed_and_expanded()
                    .into_iter()
                    .map(move |path| Location {
                        env: env.clone(),
                        path,
                    })
            })
            .collect();
        let gone: Vec<Location> = self.tree_watched.difference(&wanted).cloned().collect();
        let new: Vec<Location> = wanted.difference(&self.tree_watched).cloned().collect();
        for location in gone {
            self.tree_watched.remove(&location);
            self.effects.push(Effect::UnwatchDirectory { location });
        }
        for location in new {
            self.tree_watched.insert(location.clone());
            self.effects.push(Effect::WatchDirectory { location });
        }
    }

    // ---------------------------------------------------------------------------------------
    // Answers from the file service.
    // ---------------------------------------------------------------------------------------

    /// A directory was listed: every tree that asked for it, or shows it, takes the listing.
    pub(super) fn tree_listed(&mut self, location: &Location, result: Result<TreeListing, String>) {
        let buffers: Vec<BufferId> = self
            .trees
            .iter()
            .filter(|(_, tree)| tree.env() == location.env && tree.knows(&location.path))
            .map(|(buffer, _)| *buffer)
            .collect();
        for buffer in buffers {
            let result = result.clone();
            self.with_tree(buffer, |tree| tree.listed(&location.path, result));
            self.tree_try_reveal(buffer);
        }
    }

    /// Something changed in a directory: it is listed again, unless a listing of it is on
    /// its way, which sees the change.
    pub(super) fn tree_directory_changed(&mut self, location: Location) {
        if self
            .trees
            .values()
            .any(|tree| tree.env() == location.env && tree.is_listed(&location.path))
        {
            self.effects.push(Effect::ListTree { location });
        }
    }

    /// A file operation ended: buffers follow a rename or a deletion, and the directories it
    /// changed are listed again. A failed operation changes no buffer: a rename either
    /// happens or not, and buffers of files a failed deletion left are kept with them.
    pub(super) fn tree_operation_done(
        &mut self,
        operation: &TreeOperation,
        result: Result<(), String>,
    ) {
        let env = match operation {
            TreeOperation::Create { location, .. } | TreeOperation::Remove { location, .. } => {
                location.env.clone()
            }
            TreeOperation::Rename { from, .. } | TreeOperation::Copy { from, .. } => {
                from.env.clone()
            }
        };
        if let Err(reason) = result {
            self.error(format!("vied: {reason}"));
            // A failed copy or deletion of a directory may have done part of its work, which
            // the listings show.
            for dir in operation.changed_directories() {
                self.tree_directory_changed(Location {
                    env: env.clone(),
                    path: dir,
                });
            }
            return;
        }
        match operation {
            TreeOperation::Rename { from, to } => {
                self.buffers_follow_rename(from, to);
                self.forget_in_trees(from);
                self.info(format!("\"{}\" renamed to \"{}\"", from.path, to.path));
                self.reveal_in_current_tree(&to.path);
            }
            TreeOperation::Remove { location, .. } => {
                self.buffers_follow_removal(location);
                self.forget_in_trees(location);
                self.info(format!("\"{}\" deleted", location.path));
            }
            TreeOperation::Create { location, .. } => {
                self.info(format!("\"{}\" created", location.path));
                self.reveal_in_current_tree(&location.path);
            }
            TreeOperation::Copy { from, to } => {
                self.info(format!("\"{}\" copied to \"{}\"", from.path, to.path));
                self.reveal_in_current_tree(&to.path);
            }
        }
        for dir in operation.changed_directories() {
            self.tree_directory_changed(Location {
                env: env.clone(),
                path: dir,
            });
        }
    }

    /// Puts the cursor of the current tab page's tree on `path` once it is listed.
    fn reveal_in_current_tree(&mut self, path: &EnvPath) {
        let Some(buffer) = self.tab.tree else {
            return;
        };
        let inside = self
            .trees
            .get(&buffer)
            .is_some_and(|tree| tree.contains(path));
        if !inside {
            return;
        }
        if let Some(dir) = path.parent() {
            self.with_tree(buffer, |tree| tree.expand_to(&dir));
        }
        self.tree_reveal.insert(buffer, path.clone());
        self.tree_try_reveal(buffer);
    }

    /// Moves the cursor onto the entry a reveal waits for, once it is shown.
    fn tree_try_reveal(&mut self, buffer: BufferId) {
        let Some(target) = self.tree_reveal.get(&buffer).cloned() else {
            return;
        };
        let Some(tree) = self.trees.get(&buffer) else {
            return;
        };
        let found = tree.row_of(&target).map(|row| {
            let start = tree.rows().get(row).map_or(0, |r| tree.name_range(r).start);
            (row, start)
        });
        // Every directory on the way listed and the entry not there: it is not coming.
        let settled = target
            .parent()
            .is_none_or(|dir| tree.is_listed(&dir) || !tree.contains(&dir));
        if let Some((row, col)) = found {
            self.tree_reveal.remove(&buffer);
            for id in self.window_ids() {
                if self.window_by_id(id).is_some_and(|w| w.buffer() == buffer) {
                    self.with_window(id, |editor| {
                        editor.set_cursor(Position::new(LineIdx::new(row), ByteCol::new(col)));
                        editor.clamp_cursor_of_window();
                        editor.scroll_to_cursor();
                    });
                }
            }
            self.redraw = true;
        } else if settled {
            self.tree_reveal.remove(&buffer);
        }
    }

    /// Drops what the trees know of `location` and what is inside it.
    fn forget_in_trees(&mut self, location: &Location) {
        let buffers: Vec<BufferId> = self.trees.keys().copied().collect();
        for buffer in buffers {
            self.with_tree(buffer, |tree| {
                if tree.env() == location.env {
                    tree.forget(&location.path);
                }
            });
        }
    }

    /// Gives the buffers of files at or inside `from` their names at or inside `to`.
    fn buffers_follow_rename(&mut self, from: &Location, to: &Location) {
        let moved: Vec<(BufferId, Location)> = self
            .buffers
            .iter()
            .filter_map(|(id, buf)| {
                let location = buf.location()?;
                if location.env != from.env {
                    return None;
                }
                let path = moved_path(&location.path, &from.path, &to.path)?;
                Some((
                    id,
                    Location {
                        env: to.env.clone(),
                        path,
                    },
                ))
            })
            .collect();
        for (buffer, location) in moved {
            if let Some(buf) = self.buffers.get_mut(buffer) {
                buf.moved(location.clone());
            }
            self.effects.push(Effect::UnwatchFile { buffer });
            self.effects.push(Effect::ClassifyFile {
                buffer,
                location: location.clone(),
            });
            self.effects.push(Effect::WatchFile { buffer, location });
        }
        self.update_file_registers();
        self.redraw = true;
    }

    /// Deletes the unmodified buffers of files at or inside `location`, which is gone;
    /// buffers with changes are kept, with their changes.
    fn buffers_follow_removal(&mut self, location: &Location) {
        let gone: Vec<BufferId> = self
            .buffers
            .iter()
            .filter(|(_, buf)| {
                buf.location()
                    .is_some_and(|l| l.env == location.env && is_within(&l.path, &location.path))
                    && !buf.is_modified()
            })
            .map(|(id, _)| id)
            .collect();
        for buffer in gone {
            let _ = self.remove_buffer(buffer, Removal::Delete, false);
        }
    }

    // ---------------------------------------------------------------------------------------
    // Keys.
    // ---------------------------------------------------------------------------------------

    /// Returns `true` if `key` is a key of design §14.1 that the tree in the current window
    /// takes: in Normal mode with no command pending. Mappings do not start with these keys
    /// there, as buffer-local mappings come before global ones in Vim.
    pub(super) fn tree_takes_key(&self, key: KeyInput) -> bool {
        let modifiers = key.modifiers();
        self.mode == crate::core::edit::Mode::Normal
            && self.visual.is_none()
            && !modifiers.ctrl
            && !modifiers.alt
            && self.parser.pending_keys().is_empty()
            && self.trees.contains_key(&self.window.buffer())
            && matches!(
                key.code(),
                Key::Enter
                    | Key::Char(
                        'o' | 's'
                            | 'v'
                            | 't'
                            | 'a'
                            | 'r'
                            | 'd'
                            | 'c'
                            | 'p'
                            | 'y'
                            | 'R'
                            | 'H'
                            | 'I'
                            | '-'
                            | 'C'
                    )
            )
    }

    /// Runs a key that [`Editor::tree_takes_key`] accepted.
    pub(super) fn tree_key(&mut self, key: KeyInput) {
        let buffer = self.window.buffer();
        let row = self.window.cursor().line.get();
        match key.code() {
            Key::Enter | Key::Char('o') => self.tree_open(buffer, row, OpenIn::Window),
            Key::Char('s') => self.tree_open(buffer, row, OpenIn::Split),
            Key::Char('v') => self.tree_open(buffer, row, OpenIn::VerticalSplit),
            Key::Char('t') => self.tree_open(buffer, row, OpenIn::Tab),
            Key::Char('a') => self.tree_ask_create(buffer, row),
            Key::Char('r') => self.tree_ask_rename(buffer, row),
            Key::Char('d') => self.tree_ask_delete(buffer, row),
            Key::Char('c') => self.tree_copy(buffer, row),
            Key::Char('p') => self.tree_paste(buffer, row),
            Key::Char('y') => self.tree_yank(buffer, row),
            Key::Char('R') => self.tree_refresh(buffer),
            Key::Char('H') => {
                self.with_tree(buffer, FileTree::toggle_hidden);
                let shown = self.trees.get(&buffer).is_some_and(FileTree::shows_hidden);
                self.info(if shown {
                    "hidden files are shown"
                } else {
                    "hidden files are not shown"
                });
            }
            Key::Char('I') => {
                self.with_tree(buffer, FileTree::toggle_ignored);
                let shown = self.trees.get(&buffer).is_some_and(FileTree::shows_ignored);
                self.info(if shown {
                    "ignored files are shown"
                } else {
                    "ignored files are not shown"
                });
            }
            Key::Char('-') => {
                let parent = self.trees.get(&buffer).and_then(|t| t.root().path.parent());
                match parent {
                    Some(parent) => self.with_tree(buffer, |tree| tree.set_root(parent)),
                    None => self.fail(),
                }
            }
            Key::Char('C') => {
                let dir = self.trees.get(&buffer).and_then(|t| t.directory_at(row));
                if let Some(dir) = dir {
                    self.with_tree(buffer, |tree| tree.set_root(dir));
                }
            }
            _ => {}
        }
    }

    /// The entry of row `row` of a tree: its location, and whether it is a directory. The
    /// root and notes are not entries.
    fn tree_entry(&self, buffer: BufferId, row: usize) -> Option<(Location, bool)> {
        let tree = self.trees.get(&buffer)?;
        let entry = tree.rows().get(row)?;
        let directory = match entry.kind {
            RowKind::Directory { .. } => true,
            RowKind::File => false,
            RowKind::Root | RowKind::Note => return None,
        };
        Some((
            Location {
                env: tree.env(),
                path: entry.path.clone(),
            },
            directory,
        ))
    }

    /// `<CR>`, `o`, `s`, `v`, `t`: opens the file under the cursor in the window the tree
    /// was entered from, a split of it, or a new tab page; `<CR>` and `o` on a directory
    /// expand or collapse it.
    fn tree_open(&mut self, buffer: BufferId, row: usize, how: OpenIn) {
        let Some((location, directory)) = self.tree_entry(buffer, row) else {
            return;
        };
        if directory {
            if how == OpenIn::Window {
                self.with_tree(buffer, |tree| tree.toggle(&location.path));
            }
            return;
        }
        if self.window_for_opening(how) {
            let _ = self.open_location(location);
        }
    }

    /// Before a command shows another buffer in the current window (`:e`, `:b`, `CTRL-^`, a
    /// jump to another file), leaves the tree's window for the window a file opened from the
    /// tree goes to: the tree's window shows only the tree. Returns `false` if there is no
    /// such window and none could be made; the command then does nothing.
    pub(super) fn leave_tree_window(&mut self) -> bool {
        !self.in_tree_buffer() || self.window_for_opening(OpenIn::Window)
    }

    /// Makes the window that a file opened from the tree or the picker goes to, as `how`
    /// says, the current one: a new split window or tab page, or the current window. The
    /// tree's window never shows a file; one opened from it goes to the window used before
    /// it, or to a new window to its right. Nor does a quickfix, location list, or job
    /// window: one opened from it goes where an entry would (Vim's
    /// `qf_jump_to_usable_window()`), the nearest window before it that shows a file, or a
    /// new window above it, which is then the window the file opens in. Returns `false` if
    /// no window could be made.
    pub(super) fn window_for_opening(&mut self, how: OpenIn) -> bool {
        let mut how = how;
        if self.in_list_window() {
            match self.usable_window_before() {
                Some(id) => {
                    self.enter_window(id);
                }
                None if !self.split_window_at(Direction::Column, None, None, Some(false)) => {
                    return false;
                }
                None => how = OpenIn::Window,
            }
        } else if self.in_tree_buffer() {
            let tree_window = self.window_id();
            let target = self
                .tab
                .previous
                .filter(|&id| id != tree_window && self.window_by_id(id).is_some())
                .or_else(|| self.window_ids().into_iter().find(|&id| id != tree_window));
            match target {
                Some(id) => {
                    self.enter_window(id);
                }
                // The tree is the only window: the file opens to its right.
                None if !self.split_window(Direction::Row, None, Some(true)) => return false,
                None => {}
            }
        }
        match how {
            OpenIn::Window => true,
            OpenIn::Split => self.split_window(Direction::Column, None, None),
            OpenIn::VerticalSplit => self.split_window(Direction::Row, None, None),
            OpenIn::Tab => {
                let index = self.tab_index + 1;
                self.new_tab(index);
                true
            }
        }
    }

    /// `a`: asks for the name of a file or directory to create in the directory under the
    /// cursor.
    fn tree_ask_create(&mut self, buffer: BufferId, row: usize) {
        let Some(tree) = self.trees.get(&buffer) else {
            return;
        };
        let env = tree.env();
        let Some(path) = tree.directory_at(row) else {
            return;
        };
        let prompt = format!("Create in {} (a trailing / makes a directory): ", path);
        self.ask_input(
            prompt,
            String::new(),
            InputPurpose::Create {
                dir: Location { env, path },
            },
        );
    }

    /// `r`: asks for the new name of the entry under the cursor, relative to the root.
    fn tree_ask_rename(&mut self, buffer: BufferId, row: usize) {
        let Some((from, _)) = self.tree_entry(buffer, row) else {
            self.fail();
            return;
        };
        let Some(root) = self.trees.get(&buffer).map(|t| t.root().path) else {
            return;
        };
        let relative = relative_name(&from.path, &root);
        self.ask_input(
            format!("Rename {relative} to: "),
            relative,
            InputPurpose::Rename { from, root },
        );
    }

    /// `d`: asks whether to delete the entry under the cursor, warning of buffers with
    /// changes for it.
    fn tree_ask_delete(&mut self, buffer: BufferId, row: usize) {
        let Some((location, directory)) = self.tree_entry(buffer, row) else {
            self.fail();
            return;
        };
        let mut message = if directory {
            format!("Delete \"{}\" and everything in it?", location.path)
        } else {
            format!("Delete \"{}\"?", location.path)
        };
        let modified = self.buffers.iter().any(|(_, buf)| {
            buf.is_modified()
                && buf
                    .location()
                    .is_some_and(|l| l.env == location.env && is_within(&l.path, &location.path))
        });
        if modified {
            message.push_str("\nA buffer with changes is open for it; the buffer keeps them.");
        }
        let choices = vec![
            PromptChoice {
                label: "No".into(),
                key: 'n',
            },
            PromptChoice {
                label: "Yes".into(),
                key: 'y',
            },
        ];
        self.ask(
            Prompt { message, choices },
            PromptPurpose::TreeDelete {
                location,
                directory,
            },
        );
    }

    /// The answer to `d`'s question: `picked` is the index of the choice.
    pub(super) fn tree_delete_answered(
        &mut self,
        location: Location,
        directory: bool,
        picked: usize,
    ) {
        if picked == 1 {
            self.effects
                .push(Effect::TreeOperation(TreeOperation::Remove {
                    location,
                    directory,
                }));
        }
    }

    /// `c`: remembers the entry under the cursor for `p`.
    fn tree_copy(&mut self, buffer: BufferId, row: usize) {
        let Some((location, _)) = self.tree_entry(buffer, row) else {
            self.fail();
            return;
        };
        self.info(format!("\"{}\" copied; p pastes it", location.path));
        self.tree_clipboard = Some(location);
    }

    /// `p`: copies the entry `c` remembered into the directory under the cursor, asking for
    /// a new name when the name is taken there.
    fn tree_paste(&mut self, buffer: BufferId, row: usize) {
        let Some(from) = self.tree_clipboard.clone() else {
            self.error("vied: nothing to paste; c copies the entry under the cursor");
            return;
        };
        let Some(tree) = self.trees.get(&buffer) else {
            return;
        };
        let env = tree.env();
        let Some(dir) = tree.directory_at(row) else {
            return;
        };
        let Some(name) = from.path.file_name().map(<[u8]>::to_vec) else {
            return;
        };
        let dir = Location {
            env: env.clone(),
            path: dir,
        };
        if tree.has_entry(&dir.path, &name) {
            let name = String::from_utf8_lossy(&name).into_owned();
            self.ask_input(
                format!("{name} is there; copy as: "),
                name,
                InputPurpose::Copy { from, dir },
            );
            return;
        }
        let Ok(path) = dir.path.join(&name) else {
            return;
        };
        self.tree_copy_to(from, Location { env, path });
    }

    fn tree_copy_to(&mut self, from: Location, to: Location) {
        if from.env == to.env && is_within(&to.path, &from.path) {
            self.error("vied: a directory cannot be copied into itself");
            return;
        }
        self.effects
            .push(Effect::TreeOperation(TreeOperation::Copy { from, to }));
    }

    /// `y`: yanks the path of the entry under the cursor (or of the root).
    fn tree_yank(&mut self, buffer: BufferId, row: usize) {
        let Some(path) = self
            .trees
            .get(&buffer)
            .and_then(|t| t.rows().get(row))
            .filter(|r| r.kind != RowKind::Note)
            .map(|r| r.path.to_string())
        else {
            self.fail();
            return;
        };
        self.store_register(None, RegisterValue::charwise(&path), WriteReason::Yank);
        self.info(format!("yanked \"{path}\""));
    }

    /// `R`: lists every expanded directory again.
    fn tree_refresh(&mut self, buffer: BufferId) {
        let Some(tree) = self.trees.get(&buffer) else {
            return;
        };
        let env = tree.env();
        for path in tree.listed_and_expanded() {
            self.effects.push(Effect::ListTree {
                location: Location {
                    env: env.clone(),
                    path,
                },
            });
        }
    }

    // ---------------------------------------------------------------------------------------
    // Input prompts.
    // ---------------------------------------------------------------------------------------

    /// Asks for a line of text on the command line, starting with `text`; `<CR>` gives it to
    /// `purpose` and `<Esc>` drops it.
    pub(super) fn ask_input(&mut self, prompt: String, text: String, purpose: InputPurpose) {
        self.command_line = text;
        self.input = Some(InputPrompt { prompt, purpose });
        self.mode = crate::core::edit::Mode::CommandLine;
        self.begin_command_line();
        self.redraw = true;
    }

    /// Ends an input prompt: with `run`, the text goes to its purpose.
    pub(super) fn finish_input(&mut self, run: bool) {
        let text = std::mem::take(&mut self.command_line);
        self.mode = crate::core::edit::Mode::Normal;
        let Some(input) = self.input.take() else {
            return;
        };
        self.redraw = true;
        if let InputPurpose::Askpass { id, .. } = input.purpose {
            // The text is cleared from memory once sent (G23); an empty answer is one too.
            let text = zeroize::Zeroizing::new(text);
            self.askpass_answered(id, run.then_some(text));
            return;
        }
        if !run || text.is_empty() {
            return;
        }
        match input.purpose {
            InputPurpose::Create { dir } => {
                let directory = text.ends_with('/');
                let Some(path) = name_in(&dir.path, text.trim_end_matches('/')) else {
                    self.error(format!("vied: invalid name: {text}"));
                    return;
                };
                self.effects
                    .push(Effect::TreeOperation(TreeOperation::Create {
                        location: Location { env: dir.env, path },
                        directory,
                    }));
            }
            InputPurpose::Rename { from, root } => {
                let Some(path) = name_in(&root, text.trim_end_matches('/')) else {
                    self.error(format!("vied: invalid name: {text}"));
                    return;
                };
                if path != from.path {
                    let to = Location {
                        env: from.env.clone(),
                        path,
                    };
                    self.effects
                        .push(Effect::TreeOperation(TreeOperation::Rename { from, to }));
                }
            }
            InputPurpose::Copy { from, dir } => {
                let Some(path) = name_in(&dir.path, text.trim_end_matches('/')) else {
                    self.error(format!("vied: invalid name: {text}"));
                    return;
                };
                let to = Location { env: dir.env, path };
                self.tree_copy_to(from, to);
            }
            InputPurpose::LspRename => self.lsp_rename(text),
            InputPurpose::Askpass { .. } => {}
        }
    }
}

/// `path` relative to `root`, or whole if it is not inside.
fn relative_name(path: &EnvPath, root: &EnvPath) -> String {
    let root_bytes = root
        .as_bytes()
        .strip_suffix(b"/")
        .unwrap_or(root.as_bytes());
    let relative = path
        .as_bytes()
        .strip_prefix(root_bytes)
        .and_then(|rest| rest.strip_prefix(b"/"))
        .unwrap_or(path.as_bytes());
    String::from_utf8_lossy(relative).into_owned()
}

/// The path that `name` names: absolute when it starts with `/`, else inside `dir`. Empty
/// components, `.`, and `..` are refused.
fn name_in(dir: &EnvPath, name: &str) -> Option<EnvPath> {
    let (base, rest) = match name.strip_prefix('/') {
        Some(rest) => (EnvPath::new("/").ok()?, rest),
        None => (dir.clone(), name),
    };
    if rest.is_empty() {
        return None;
    }
    let mut path = base;
    for component in rest.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return None;
        }
        path = path.join(component.as_bytes()).ok()?;
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::Buffer;
    use crate::core::editor::tests::{answer_reads, editor_with_files, files_config, keys};
    use crate::core::event::{Event, ServiceMessage};
    use crate::core::registers::RegisterName;
    use crate::core::tree::TreeEntry;

    fn path(p: &str) -> EnvPath {
        EnvPath::new(p).expect("absolute")
    }

    /// The directories of a pretend file system: each with its entries (a trailing `/` marks
    /// a directory) and its `.gitignore`.
    type Fake = &'static [(&'static str, &'static [&'static str], Option<&'static str>)];

    const FILES: Fake = &[
        (
            "/test",
            &["src/", "docs/", "a.txt", "debug.log", ".hidden"],
            Some("*.log\n"),
        ),
        ("/test/src", &["main.rs", "lib/"], None),
        ("/test/src/lib", &["mod.rs"], None),
        ("/test/docs", &[], None),
    ];

    fn listing(fake: Fake, dir: &EnvPath) -> Result<TreeListing, String> {
        let (_, entries, gitignore) = fake
            .iter()
            .find(|(name, _, _)| path(name) == *dir)
            .ok_or_else(|| format!("{dir}: no such directory"))?;
        Ok(TreeListing {
            entries: entries
                .iter()
                .map(|name| TreeEntry {
                    name: name.trim_end_matches('/').as_bytes().to_vec(),
                    directory: name.ends_with('/'),
                })
                .collect(),
            gitignore: gitignore.map(str::to_string),
        })
    }

    /// Answers the listings and file reads `effects` ask for, and those that follow; returns
    /// the other effects.
    fn settle(editor: &mut Editor, effects: Vec<Effect>) -> Vec<Effect> {
        let mut pending = effects;
        let mut others = Vec::new();
        while !pending.is_empty() {
            let mut next = Vec::new();
            let mut reads = Vec::new();
            for effect in pending {
                match effect {
                    Effect::ListTree { location } => {
                        let result = listing(FILES, &location.path);
                        let message = ServiceMessage::TreeListed { location, result };
                        next.extend(editor.handle(Event::Service(message)));
                    }
                    Effect::LoadFile { .. } => reads.push(effect),
                    other => others.push(other),
                }
            }
            answer_reads(editor, reads);
            pending = next;
        }
        others
    }

    fn press(editor: &mut Editor, notation: &str) -> Vec<Effect> {
        let effects = keys(editor, notation);
        settle(editor, effects)
    }

    fn started() -> Editor {
        editor_with_files(files_config(), &["a.txt"])
    }

    /// The lines of the tree in the current window.
    fn tree_lines(editor: &Editor) -> Vec<String> {
        editor
            .current_buffer()
            .filter(|b| b.kind() == BufferKind::Tree)
            .map(|b| b.text().contents().lines().map(str::to_string).collect())
            .unwrap_or_default()
    }

    /// Puts the cursor on the row of `p` in the tree in the current window.
    fn go_to(editor: &mut Editor, p: &str) {
        let row = editor
            .file_tree(editor.window.buffer())
            .and_then(|tree| tree.row_of(&path(p)))
            .unwrap_or_else(|| panic!("{p} is shown"));
        press(editor, &format!("{}G", row + 1));
    }

    fn window_widths(editor: &Editor) -> Vec<usize> {
        editor
            .screen_windows()
            .iter()
            .map(|w| w.area.width)
            .collect()
    }

    fn current_file(editor: &Editor) -> Option<String> {
        editor
            .current_buffer()
            .and_then(|b| b.location())
            .map(|l| l.path.to_string())
    }

    fn operations(effects: &[Effect]) -> Vec<TreeOperation> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::TreeOperation(op) => Some(op.clone()),
                _ => None,
            })
            .collect()
    }

    fn done(editor: &mut Editor, operation: TreeOperation) -> Vec<Effect> {
        let message = ServiceMessage::TreeOperationDone {
            operation,
            result: Ok(()),
        };
        let effects = editor.handle(Event::Service(message));
        settle(editor, effects)
    }

    fn local(p: &str) -> Location {
        Location::local(path(p))
    }

    #[test]
    fn the_tree_lists_only_the_directories_it_shows_expanded() {
        let mut editor = started();
        let effects = keys(&mut editor, ":Tree<CR>");
        let listed: Vec<_> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::ListTree { location } => Some(location.path.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(listed, ["/test"]);
        settle(&mut editor, effects);
        assert_eq!(
            tree_lines(&editor),
            ["/test/", "▸ docs/", "▸ src/", "  a.txt"]
        );
        assert_eq!(window_widths(&editor)[0], TREE_WIDTH);
        go_to(&mut editor, "/test/src");
        let effects = keys(&mut editor, "<CR>");
        assert!(effects.iter().any(
            |e| matches!(e, Effect::ListTree { location } if location.path == path("/test/src"))
        ));
        assert_eq!(tree_lines(&editor)[2], "▾ src/");
        assert_eq!(tree_lines(&editor)[3], "    (listing...)");
        settle(&mut editor, effects);
        assert_eq!(
            tree_lines(&editor),
            [
                "/test/",
                "▸ docs/",
                "▾ src/",
                "  ▸ lib/",
                "    main.rs",
                "  a.txt"
            ]
        );
        // The cursor stays on the directory while its entries arrive, and `o` collapses it.
        press(&mut editor, "o");
        assert_eq!(
            tree_lines(&editor),
            ["/test/", "▸ docs/", "▸ src/", "  a.txt"]
        );
    }

    #[test]
    fn hidden_and_ignored_entries_are_shown_on_request() {
        let mut editor = started();
        press(&mut editor, ":Tree<CR>");
        press(&mut editor, "H");
        assert!(tree_lines(&editor).contains(&"  .hidden".to_string()));
        assert!(!tree_lines(&editor).contains(&"  debug.log".to_string()));
        press(&mut editor, "I");
        assert!(tree_lines(&editor).contains(&"  debug.log".to_string()));
        let tree = editor.window.buffer();
        let row = editor
            .file_tree(tree)
            .and_then(|t| t.row_of(&path("/test/debug.log")))
            .expect("shown");
        assert_eq!(
            editor.tree_line_style(tree, row),
            Some((2, Group::NonText)),
            "ignored entries are dimmed"
        );
        assert_eq!(editor.tree_line_style(tree, 1), Some((4, Group::Directory)));
        press(&mut editor, "HI");
        assert_eq!(tree_lines(&editor).len(), 4);
    }

    #[test]
    fn a_directory_that_cannot_be_listed_says_why() {
        let mut editor = started();
        press(&mut editor, ":Tree<CR>");
        press(&mut editor, ":cd /nowhere<CR>");
        go_to(&mut editor, "/test/src");
        let tree = editor.window.buffer();
        editor.with_tree(tree, |tree| tree.set_root(path("/gone")));
        let effects = std::mem::take(&mut editor.effects);
        settle(&mut editor, effects);
        assert_eq!(
            tree_lines(&editor),
            ["/gone/", "  ! /gone: no such directory"]
        );
        assert_eq!(editor.tree_line_style(tree, 1), Some((2, Group::ErrorMsg)));
    }

    #[test]
    fn enter_opens_a_file_in_the_window_the_tree_was_entered_from() {
        let mut editor = started();
        press(&mut editor, ":Tree<CR>");
        go_to(&mut editor, "/test/src");
        press(&mut editor, "<CR>");
        go_to(&mut editor, "/test/src/main.rs");
        press(&mut editor, "<CR>");
        assert_eq!(current_file(&editor).as_deref(), Some("/test/src/main.rs"));
        assert_eq!(editor.screen_windows().len(), 2);
        assert_eq!(window_widths(&editor)[0], TREE_WIDTH);
        // `s` and `v` split that window; `t` opens a tab page, which shows a tree too.
        press(&mut editor, "<C-w>h");
        go_to(&mut editor, "/test/a.txt");
        press(&mut editor, "s");
        assert_eq!(current_file(&editor).as_deref(), Some("/test/a.txt"));
        assert_eq!(editor.screen_windows().len(), 3);
        press(&mut editor, "<C-w>t");
        press(&mut editor, "v");
        assert_eq!(editor.screen_windows().len(), 4);
        assert_eq!(
            window_widths(&editor)[0],
            TREE_WIDTH,
            "the tree keeps its width"
        );
        press(&mut editor, "<C-w>t");
        go_to(&mut editor, "/test/src/main.rs");
        press(&mut editor, "t");
        assert_eq!(editor.tab_count(), 2);
        assert_eq!(current_file(&editor).as_deref(), Some("/test/src/main.rs"));
        assert_eq!(
            editor.screen_windows().len(),
            2,
            "the new tab page shows a tree"
        );
    }

    #[test]
    fn the_tree_is_shown_in_every_tab_page_or_in_none() {
        let mut editor = started();
        press(&mut editor, ":tabnew<CR>");
        press(&mut editor, "<Bslash>e");
        assert!(editor.in_tree_buffer(), "<Leader>e opens the tree");
        press(&mut editor, "gt");
        assert_eq!(
            editor.screen_windows().len(),
            2,
            "entering a tab page shows its tree"
        );
        assert!(
            !editor.in_tree_buffer(),
            "the tree does not take the cursor"
        );
        press(&mut editor, ":Tree toggle<CR>");
        assert_eq!(editor.screen_windows().len(), 1);
        press(&mut editor, "gt");
        assert_eq!(editor.screen_windows().len(), 1, "hidden everywhere");
        // Closing the tree's window hides it too.
        press(&mut editor, ":Tree<CR>");
        press(&mut editor, ":close<CR>");
        press(&mut editor, "gt");
        assert_eq!(editor.screen_windows().len(), 1);
    }

    #[test]
    fn quitting_the_last_window_beside_the_tree_quits() {
        let mut editor = started();
        press(&mut editor, ":Tree<CR><C-w>l");
        let effects = keys(&mut editor, ":q<CR>");
        assert_eq!(
            effects,
            [Effect::Exit(crate::core::event::ExitStatus::SUCCESS)]
        );

        let mut editor = started();
        press(&mut editor, ":Tree<CR>:tabnew<CR>");
        assert_eq!(editor.screen_windows().len(), 2);
        press(&mut editor, ":q<CR>");
        assert_eq!(editor.tab_count(), 1, "the tab page closes");
        assert_eq!(editor.screen_windows().len(), 2, "the other keeps its tree");
    }

    #[test]
    fn tree_keys_come_before_mappings_and_counts_make_them_commands() {
        let mut editor = started();
        press(&mut editor, ":nmap o x<CR>:Tree<CR>");
        go_to(&mut editor, "/test/src");
        press(&mut editor, "o");
        assert_eq!(tree_lines(&editor)[2], "▾ src/");
        // With a count `o` opens a line, which the tree does not allow.
        press(&mut editor, "2o");
        assert!(crate::core::editor::tests::message_text(&editor).starts_with("E21"));
    }

    #[test]
    fn a_creates_what_is_typed_at_the_prompt() {
        let mut editor = started();
        press(&mut editor, ":Tree<CR>");
        go_to(&mut editor, "/test/src");
        press(&mut editor, "a");
        assert_eq!(editor.mode(), crate::core::edit::Mode::CommandLine);
        assert_eq!(
            editor.command_line_prompt_text(),
            "Create in /test/src (a trailing / makes a directory): "
        );
        // No completion and no history at the prompt.
        press(&mut editor, "<Tab><Up>");
        assert_eq!(editor.command_line(), "\t");
        let effects = press(&mut editor, "<C-u>lib2/x.rs<CR>");
        assert_eq!(
            operations(&effects),
            [TreeOperation::Create {
                location: local("/test/src/lib2/x.rs"),
                directory: false,
            }]
        );
        assert_eq!(editor.mode(), crate::core::edit::Mode::Normal);
        go_to(&mut editor, "/test");
        let effects = press(&mut editor, "anew/<CR>");
        assert_eq!(
            operations(&effects),
            [TreeOperation::Create {
                location: local("/test/new"),
                directory: true,
            }]
        );
        // `<Esc>` and names that leave the directory do nothing.
        let effects = press(&mut editor, "ax<Esc>");
        assert!(operations(&effects).is_empty());
        let effects = press(&mut editor, "a../x<CR>");
        assert!(operations(&effects).is_empty());
        assert!(crate::core::editor::tests::message_text(&editor).contains("invalid name"));
    }

    #[test]
    fn a_renamed_file_keeps_its_buffer() {
        let mut editor = started();
        let buffer = editor.window.buffer();
        press(&mut editor, ":Tree<CR>");
        go_to(&mut editor, "/test/a.txt");
        press(&mut editor, "r");
        assert_eq!(editor.command_line(), "a.txt");
        let effects = press(&mut editor, "<C-u>docs/b.txt<CR>");
        let ops = operations(&effects);
        assert_eq!(
            ops,
            [TreeOperation::Rename {
                from: local("/test/a.txt"),
                to: local("/test/docs/b.txt"),
            }]
        );
        let effects = editor.handle(Event::Service(ServiceMessage::TreeOperationDone {
            operation: ops[0].clone(),
            result: Ok(()),
        }));
        assert!(effects.iter().any(
            |e| matches!(e, Effect::WatchFile { buffer: b, location } if *b == buffer && location.path == path("/test/docs/b.txt"))
        ));
        let mut relisted: Vec<_> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::ListTree { location } => Some(location.path.to_string()),
                _ => None,
            })
            .collect();
        relisted.sort();
        assert_eq!(
            relisted,
            ["/test", "/test/docs"],
            "the directories it changed are listed, once each"
        );
        let buf = editor.buffer(buffer).expect("kept");
        assert_eq!(buf.location(), Some(&local("/test/docs/b.txt")));
        assert!(!buf.is_not_edited(), "it is the same file");
    }

    #[test]
    fn a_failed_operation_leaves_the_buffers_alone() {
        // Regression (M3 review C-1): a failed rename renamed the buffer anyway, and a failed
        // deletion deleted the buffers of files that were still there.
        let mut editor = editor_with_files(files_config(), &["a.txt", "src/main.rs"]);
        let a = editor
            .buffers
            .iter()
            .find(|(_, b)| b.location() == Some(&local("/test/a.txt")))
            .map(|(id, _)| id)
            .expect("a.txt has a buffer");
        let main = editor
            .buffers
            .iter()
            .find(|(_, b)| b.location() == Some(&local("/test/src/main.rs")))
            .map(|(id, _)| id)
            .expect("main.rs has a buffer");
        press(&mut editor, ":Tree<CR>");
        let failed = |editor: &mut Editor, operation: TreeOperation| {
            let message = ServiceMessage::TreeOperationDone {
                operation,
                result: Err("/test/src/main.rs already exists".to_string()),
            };
            let effects = editor.handle(Event::Service(message));
            let relisted = effects.iter().any(|e| matches!(e, Effect::ListTree { .. }));
            settle(editor, effects);
            relisted
        };
        let relisted = failed(
            &mut editor,
            TreeOperation::Rename {
                from: local("/test/a.txt"),
                to: local("/test/src/main.rs"),
            },
        );
        assert!(relisted, "the listings show what the operation did");
        assert_eq!(
            editor.buffer(a).and_then(Buffer::location),
            Some(&local("/test/a.txt"))
        );
        assert_eq!(
            editor.buffer(main).and_then(Buffer::location),
            Some(&local("/test/src/main.rs")),
            "two buffers never have one name"
        );
        let message = crate::core::editor::tests::message_text(&editor);
        assert_eq!(message, "vied: /test/src/main.rs already exists");
        assert!(
            !editor
                .message_history
                .texts()
                .any(|m| m.contains("renamed")),
            "no success is reported"
        );
        failed(
            &mut editor,
            TreeOperation::Remove {
                location: local("/test/src"),
                directory: true,
            },
        );
        assert!(editor.buffer(main).is_some_and(Buffer::is_listed));
        assert!(
            !editor
                .message_history
                .texts()
                .any(|m| m.contains("deleted"))
        );
    }

    #[test]
    fn renaming_a_buffer_with_changes_moves_its_recovery_data() {
        // Regression (M3 review C-1): the changes stayed journaled under the old name.
        let mut editor = started();
        let buffer = editor.window.buffer();
        press(&mut editor, "ix<Esc>:Tree<CR>");
        let renamed = local("/test/docs/b.txt");
        let effects = done(
            &mut editor,
            TreeOperation::Rename {
                from: local("/test/a.txt"),
                to: renamed.clone(),
            },
        );
        assert!(effects.iter().any(
            |e| matches!(e, Effect::ClassifyFile { buffer: b, location } if *b == buffer && *location == renamed)
        ));
        let effects = editor.handle(Event::Service(ServiceMessage::FileClassified {
            buffer,
            location: renamed.clone(),
            skip_listed: false,
        }));
        assert!(
            effects.iter().any(
                |e| matches!(e, Effect::Journal(batch) if batch.buffer == buffer && batch.location == renamed)
            ),
            "{effects:?}"
        );
    }

    #[test]
    fn opening_the_file_shown_from_the_tree_keeps_its_changes() {
        // Regression (M3 review H-2): it ran `:e` on the file, which refused with E37.
        let mut editor = started();
        let buffer = editor.window.buffer();
        press(&mut editor, "ix<Esc>:Tree<CR>");
        go_to(&mut editor, "/test/a.txt");
        let effects = press(&mut editor, "<CR>");
        assert!(!effects.iter().any(|e| matches!(e, Effect::LoadFile { .. })));
        assert_eq!(crate::core::editor::tests::message_text(&editor), "");
        assert_eq!(editor.window.buffer(), buffer);
        assert!(editor.buffer(buffer).is_some_and(Buffer::is_modified));
    }

    #[test]
    fn commands_that_show_another_buffer_never_take_the_trees_window() {
        // Regression (M3 review M-3): typed in the tree, they showed the buffer in the tree's
        // window, which kept the tree's width, and `:Tree` then made a second tree.
        let cases: [(&str, Option<&str>); 8] = [
            (":e /test/a.txt<CR>", Some("/test/a.txt")),
            (":b 1<CR>", Some("/test/a.txt")),
            (":bn<CR>", Some("/test/a.txt")),
            ("<C-^>", None),
            (":enew<CR>", None),
            ("<C-o>", None),
            ("'A", Some("/test/a.txt")),
            (":bfirst<CR>", Some("/test/a.txt")),
        ];
        for (command, file) in cases {
            let mut editor = started();
            press(&mut editor, "mA:e /test/src/main.rs<CR>:Tree<CR>");
            assert!(editor.in_tree_buffer());
            press(&mut editor, command);
            let message = crate::core::editor::tests::message_text(&editor);
            assert!(!message.starts_with('E'), "{command}: {message}");
            let trees = |editor: &Editor| {
                editor
                    .screen_windows()
                    .iter()
                    .filter(|w| {
                        editor
                            .buffer(w.window.buffer())
                            .is_some_and(|b| b.kind() == BufferKind::Tree)
                    })
                    .map(|w| w.area.width)
                    .collect::<Vec<_>>()
            };
            assert_eq!(trees(&editor), [TREE_WIDTH], "{command}");
            assert_eq!(window_widths(&editor).len(), 2, "{command}");
            if let Some(file) = file {
                assert!(!editor.in_tree_buffer(), "{command}");
                assert_eq!(current_file(&editor).as_deref(), Some(file), "{command}");
            }
            press(&mut editor, ":Tree<CR>");
            assert!(
                trees(&editor).is_empty(),
                "{command}: `:Tree` closes the tree"
            );
            assert_eq!(window_widths(&editor).len(), 1, "{command}");
            press(&mut editor, ":Tree<CR>");
            assert!(editor.in_tree_buffer(), "{command}");
            assert_eq!(trees(&editor), [TREE_WIDTH], "{command}");
        }
    }

    #[test]
    fn a_command_typed_with_ctrl_o_never_starts_insert_mode_in_the_tree() {
        // Regression (M3 review H-1): `<C-o><C-w>h` went back to Insert mode in the tree, and
        // `<C-o><Leader>e` left the editor in Insert-Normal mode there, where tree keys did
        // not work.
        use crate::core::edit::Mode;
        let mut editor = started();
        press(&mut editor, ":Tree<CR><C-w>l");
        press(&mut editor, "ix<C-o><C-w>h");
        assert!(editor.in_tree_buffer());
        assert_eq!(editor.mode(), Mode::Normal);
        assert!(editor.insert.is_none());
        go_to(&mut editor, "/test/src");
        press(&mut editor, "o");
        assert_eq!(tree_lines(&editor)[2], "▾ src/", "tree keys work");

        let mut editor = started();
        press(&mut editor, "ix<C-o><Bslash>e");
        assert!(editor.in_tree_buffer());
        assert_eq!(editor.mode(), Mode::Normal);
        go_to(&mut editor, "/test/src");
        press(&mut editor, "o");
        assert_eq!(tree_lines(&editor)[2], "▾ src/");
        press(&mut editor, "<C-w>l");
        assert!(
            editor
                .current_buffer()
                .is_some_and(|b| b.text().contents().starts_with('x')),
            "what was typed stays in the file's buffer"
        );
    }

    #[test]
    fn deleting_asks_first_and_keeps_a_buffer_with_changes() {
        let mut editor = started();
        let buffer = editor.window.buffer();
        press(&mut editor, "ix<Esc>:Tree<CR>");
        go_to(&mut editor, "/test/a.txt");
        press(&mut editor, "d");
        let prompt = editor.prompt().expect("asks");
        assert!(prompt.message.contains("Delete \"/test/a.txt\"?"));
        assert!(prompt.message.contains("buffer with changes"));
        // The default answer keeps it.
        let effects = press(&mut editor, "<CR>");
        assert!(operations(&effects).is_empty());
        press(&mut editor, "d");
        let effects = press(&mut editor, "y");
        let ops = operations(&effects);
        assert_eq!(
            ops,
            [TreeOperation::Remove {
                location: local("/test/a.txt"),
                directory: false,
            }]
        );
        done(&mut editor, ops[0].clone());
        assert!(editor.buffer(buffer).is_some_and(Buffer::is_modified));

        // An unmodified buffer of a deleted file is deleted with it.
        let mut editor = editor_with_files(files_config(), &["src/main.rs"]);
        let buffer = editor.window.buffer();
        press(&mut editor, ":Tree<CR>");
        go_to(&mut editor, "/test/src");
        press(&mut editor, "dy");
        done(
            &mut editor,
            TreeOperation::Remove {
                location: local("/test/src"),
                directory: true,
            },
        );
        assert!(editor.buffer(buffer).is_none_or(|b| !b.is_listed()));
        assert_eq!(tree_lines(&editor).len(), 4);
    }

    #[test]
    fn copy_and_paste_ask_for_a_name_when_it_is_taken() {
        let mut editor = started();
        press(&mut editor, ":Tree<CR>");
        go_to(&mut editor, "/test/a.txt");
        press(&mut editor, "c");
        go_to(&mut editor, "/test/docs");
        let effects = press(&mut editor, "p");
        assert_eq!(
            operations(&effects),
            [TreeOperation::Copy {
                from: local("/test/a.txt"),
                to: local("/test/docs/a.txt"),
            }]
        );
        go_to(&mut editor, "/test/a.txt");
        press(&mut editor, "p");
        assert_eq!(
            editor.command_line_prompt_text(),
            "a.txt is there; copy as: "
        );
        let effects = press(&mut editor, "<C-u>b.txt<CR>");
        assert_eq!(
            operations(&effects),
            [TreeOperation::Copy {
                from: local("/test/a.txt"),
                to: local("/test/b.txt"),
            }]
        );
        // A directory is not copied into itself.
        go_to(&mut editor, "/test/src");
        press(&mut editor, "c<CR>");
        go_to(&mut editor, "/test/src/lib");
        let effects = press(&mut editor, "p");
        assert!(operations(&effects).is_empty());
    }

    #[test]
    fn y_yanks_the_path_and_minus_and_c_change_the_root() {
        let mut editor = started();
        press(&mut editor, ":Tree<CR>");
        go_to(&mut editor, "/test/src");
        press(&mut editor, "y");
        let yanked = editor
            .registers()
            .get(RegisterName::Unnamed)
            .map(|v| v.text());
        assert_eq!(yanked.as_deref(), Some("/test/src"));
        press(&mut editor, "C");
        assert_eq!(tree_lines(&editor), ["/test/src/", "▸ lib/", "  main.rs"]);
        press(&mut editor, "-");
        assert_eq!(tree_lines(&editor)[0], "/test/");
        assert_eq!(
            tree_lines(&editor)[2],
            "▾ src/",
            "what was expanded stays so"
        );
    }

    #[test]
    fn reveal_expands_the_way_to_the_current_file() {
        let mut editor = editor_with_files(files_config(), &["src/lib/mod.rs"]);
        press(&mut editor, ":Tree reveal<CR>");
        assert!(editor.in_tree_buffer());
        assert_eq!(
            tree_lines(&editor),
            [
                "/test/",
                "▸ docs/",
                "▾ src/",
                "  ▾ lib/",
                "      mod.rs",
                "    main.rs",
                "  a.txt"
            ]
        );
        assert_eq!(editor.window.cursor().line.get(), 4);
        // A file outside the root makes its directory the root.
        let mut editor = editor_with_files(files_config(), &["docs/x.md"]);
        press(
            &mut editor,
            ":cd /test/src<CR>:Tree<CR><C-w>l:Tree reveal<CR>",
        );
        assert_eq!(tree_lines(&editor)[0], "/test/docs/");
        assert!(press(&mut editor, ":Tree nonsense<CR>").is_empty());
        assert!(
            crate::core::editor::tests::message_text(&editor).contains("unknown :Tree subcommand")
        );
    }

    #[test]
    fn edits_to_the_tree_buffer_are_refused() {
        let mut editor = started();
        press(&mut editor, ":Tree<CR>");
        press(&mut editor, "x");
        assert!(crate::core::editor::tests::message_text(&editor).starts_with("E21"));
        assert_eq!(tree_lines(&editor)[0], "/test/");
    }

    #[test]
    fn names_are_relative_to_their_directory_unless_absolute() {
        assert_eq!(name_in(&path("/p"), "a/b.rs"), Some(path("/p/a/b.rs")));
        assert_eq!(name_in(&path("/p"), "/q/c"), Some(path("/q/c")));
        for bad in ["", "a//b", "../x", "a/./b", "/"] {
            assert_eq!(name_in(&path("/p"), bad), None, "{bad}");
        }
        assert_eq!(relative_name(&path("/p/src/a.rs"), &path("/p")), "src/a.rs");
        assert_eq!(relative_name(&path("/q/a.rs"), &path("/p")), "/q/a.rs");
    }
}
