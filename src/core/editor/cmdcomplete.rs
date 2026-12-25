//! Command-line completion (`:help cmdline-completion`): `<Tab>` completes command names and
//! the arguments of commands that take options and their values, buffers, registers,
//! subcommands, or file names, as Vim's 'wildmode' `full` does, and 'wildmenu' shows the
//! matches in a menu.
//!
//! File names come from a directory listing that the file service makes in the background,
//! through the current environment. The listing is used only if the command line, or for
//! Insert-mode `<C-x><C-f>` the buffer and the cursor, did not change after it was asked for
//! (plan M2.7).

use crate::core::edit::Mode;
use crate::core::event::{Effect, ListedEntry};
use crate::core::ex::{CommandId, CommandSpec, CompletionContext, commands, completion_context};
use crate::core::keymap::{Key, KeyInput};
use crate::core::location::Location;
use crate::core::options::{OptionId, OptionKind};
use crate::core::picker::PickerSource;
use crate::core::registers::RegisterName;

use super::Editor;
use super::buflist::Glob;

/// Completion in progress on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CmdCompletion {
    /// Where the completed text starts, as a byte offset into the command line.
    start: usize,
    /// The text that was there before completion.
    original: String,
    /// The texts that replace it.
    matches: Vec<String>,
    /// What the menu shows for each match: for file names, the name without its directory.
    labels: Vec<String>,
    /// Where on the command line the labels start.
    label_start: usize,
    /// The match shown, or `None` for the original text.
    selected: Option<usize>,
}

/// The command-line completion menu ('wildmenu'), for drawing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandLineMenu<'a> {
    /// What the menu shows for each match.
    pub items: &'a [String],
    /// The selected match, if any.
    pub selected: Option<usize>,
    /// The byte offset in the command line that the items line up with.
    pub start: usize,
}

/// A file name being completed, split after its last `/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileQuery {
    /// The directory part, with its final `/`; empty for the current directory.
    pub(super) dir: String,
    /// What the names must start with.
    prefix: String,
    /// Only directories are wanted (`:cd`).
    dirs_only: bool,
}

impl FileQuery {
    pub(super) fn new(name: &str, dirs_only: bool) -> Self {
        let split = name.rfind('/').map_or(0, |i| i + 1);
        let (dir, prefix) = name.split_at(split);
        Self {
            dir: dir.to_string(),
            prefix: prefix.to_string(),
            dirs_only,
        }
    }

    /// The directory to list, as typed.
    fn directory(&self) -> &str {
        if self.dir.is_empty() { "." } else { &self.dir }
    }

    /// The names in `entries` that match, sorted, with a `/` after each directory. Names
    /// that start with `.` match only a prefix that does too.
    pub(super) fn matches(&self, entries: &[ListedEntry]) -> Vec<String> {
        let mut names: Vec<String> = entries
            .iter()
            .filter(|e| {
                e.name.starts_with(&self.prefix)
                    && (!e.name.starts_with('.') || self.prefix.starts_with('.'))
                    && (e.directory || !self.dirs_only)
            })
            .map(|e| {
                if e.directory {
                    format!("{}/", e.name)
                } else {
                    e.name.clone()
                }
            })
            .collect();
        names.sort();
        names
    }
}

/// What a directory listing was asked for.
#[derive(Debug, Clone)]
pub(super) enum ListingTarget {
    /// `<Tab>` on the command line.
    CommandLine {
        /// The command line's generation when the listing was asked for.
        generation: u64,
        /// Where the file name starts.
        start: usize,
        /// The cursor, where it ends.
        end: usize,
        query: FileQuery,
        /// `<S-Tab>`: the last match comes first.
        backward: bool,
    },
    /// `<C-x><C-f>` in Insert mode.
    Insert(super::insert::FileCompletionWait),
    /// `<Tab>` after `:colorscheme`: the theme directory's files and the built-in themes.
    Themes {
        /// The command line's generation when the listing was asked for.
        generation: u64,
        /// Where the name starts.
        start: usize,
        /// The cursor, where it ends.
        end: usize,
        /// The name typed so far.
        word: String,
        /// `<S-Tab>`: the last match comes first.
        backward: bool,
    },
}

/// A directory listing being made.
#[derive(Debug, Clone)]
pub(super) struct ListingWait {
    id: u64,
    target: ListingTarget,
}

/// The characters escaped in a file name put on the command line: those that vied's
/// commands give a meaning (Vim's `vim_strsave_fnameescape()`).
const FILE_ESCAPED: &[char] = &[' ', '\t', '\\', '%', '#', '|', '"'];

/// The characters escaped in an option value put on the command line
/// (`:help option-backslash`).
const VALUE_ESCAPED: &[char] = &[' ', '\t', '\\', '|', '"'];

/// The themes whose names start with `word`, sorted: the built-in ones and the `.toml` files
/// of the theme directory.
fn theme_names(word: &str, files: &[ListedEntry]) -> Vec<String> {
    let mut names: Vec<String> = crate::core::theme::BUILT_IN
        .iter()
        .map(|(name, _)| (*name).to_string())
        .chain(
            files
                .iter()
                .filter(|entry| !entry.directory)
                .filter_map(|entry| entry.name.strip_suffix(".toml"))
                .filter(|name| !name.is_empty() && !name.starts_with('.'))
                .map(str::to_string),
        )
        .filter(|name| name.starts_with(word))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Escapes the characters that ex commands give a meaning in a file name (Vim's
/// `fnameescape()`), so that the name can be put on a command line as one argument.
///
/// # Examples
///
/// ```
/// use vied::core::editor::fnameescape;
///
/// assert_eq!(fnameescape("ssh://h/~/a b%"), "ssh://h/~/a\\ b\\%");
/// ```
#[must_use]
pub fn fnameescape(name: &str) -> String {
    escape(name, FILE_ESCAPED)
}

fn escape(text: &str, special: &[char]) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if special.contains(&c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Removes the backslashes that escape file-name characters.
fn unescape_file_name(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut chars = word.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(&next) = chars.peek()
            && FILE_ESCAPED.contains(&next)
        {
            out.push(next);
            chars.next();
            continue;
        }
        out.push(c);
    }
    out
}

/// The subcommands of vied's own commands, as completion offers them and the help documents
/// them: each has the tag `:{Command}-{subcommand}` (`:help :Lsp-info`), and `:Git hunk`'s
/// have `:Git-hunk-{subcommand}`. `:Pick`'s are the picker's sources.
pub(super) const SUBCOMMANDS: &[(&str, &[&str])] = &[
    ("Agent", &super::agent::SUBCOMMANDS),
    ("Config", &["edit", "reload"]),
    ("Container", &["attach", "up"]),
    ("Git", &["hunk", "blame", "diff"]),
    ("Git hunk", &["preview", "reset"]),
    ("Job", &["list", "stop", "view"]),
    (
        "Lsp",
        &["info", "restart", "stop", "log", "diagnostics", "format"],
    ),
    ("Remote", &["list", "ssh", "reconnect", "disconnect"]),
    ("Tree", &["toggle", "reveal"]),
    ("Trust", &["show", "revoke"]),
];

/// The subcommands of `command` in [`SUBCOMMANDS`].
fn subcommands(command: &str) -> &'static [&'static str] {
    SUBCOMMANDS
        .iter()
        .find(|(name, _)| *name == command)
        .map_or(&[], |(_, subs)| subs)
}

impl Editor {
    /// Returns the command-line completion menu, while completion has several matches and
    /// 'wildmenu' is set.
    #[must_use]
    pub fn command_line_menu(&self) -> Option<CommandLineMenu<'_>> {
        if self.mode != Mode::CommandLine || !self.flag_option(OptionId::WildMenu) {
            return None;
        }
        let completion = self.cmdline.completion.as_ref()?;
        Some(CommandLineMenu {
            items: &completion.labels,
            selected: completion.selected,
            start: completion.label_start,
        })
    }

    /// Handles a key that completes, or moves through the matches (`:help c_<Tab>`,
    /// `:help wildmenumode`). Returns `false` for a key it does not take; that key also
    /// ends completion, keeping the match shown.
    pub(super) fn command_completion_key(&mut self, key: KeyInput) -> bool {
        let ctrl = key.modifiers().ctrl;
        let shift = key.modifiers().shift;
        if self.cmdline.completion.is_some() {
            let menu = self.flag_option(OptionId::WildMenu);
            let plain = !ctrl && !shift;
            let step = match key.code() {
                Key::Tab if !ctrl => Some(!shift),
                Key::Char('n') if ctrl => Some(true),
                Key::Char('p') if ctrl => Some(false),
                Key::Down | Key::Right if menu && plain => Some(true),
                Key::Up | Key::Left if menu && plain => Some(false),
                _ => None,
            };
            if let Some(forward) = step {
                self.cycle_command_completion(forward);
                return true;
            }
            match key.code() {
                // Back to the text before completion.
                Key::Char('e') if ctrl && menu => {
                    self.show_command_match(None);
                    self.cmdline.completion = None;
                    return true;
                }
                Key::Char('y') if ctrl && menu => {
                    self.cmdline.completion = None;
                    return true;
                }
                _ => {
                    self.cmdline.completion = None;
                    return false;
                }
            }
        }
        if key.code() != Key::Tab || ctrl || self.search.prompt.is_some() || self.input.is_some() {
            return false;
        }
        self.start_command_completion(shift)
    }

    /// Completes the word before the cursor. Returns `false` if nothing can be completed
    /// there, so that `<Tab>` is inserted (Vim's `nextwild()` with `EXPAND_NOTHING`).
    fn start_command_completion(&mut self, backward: bool) -> bool {
        self.listing_wait = None;
        let cursor = self.command_line_cursor();
        let before = self.command_line.get(..cursor).unwrap_or("").to_string();
        match completion_context(&before) {
            CompletionContext::Command(start) => {
                let word = before.get(start..).unwrap_or("");
                let names = self.command_names(word);
                self.offer_completion(start, names.clone(), names, start, backward);
                true
            }
            CompletionContext::Argument(spec, start) => {
                let word = before.get(start..).unwrap_or("");
                self.complete_argument(spec, start, word, backward) || backward
            }
            CompletionContext::Nothing => backward,
        }
    }

    /// The names of the commands that start with `word`, sorted.
    fn command_names(&self, word: &str) -> Vec<String> {
        let mut names: Vec<String> = commands()
            .iter()
            .filter(|spec| self.test_hooks || !spec.id().is_test_hook())
            .map(CommandSpec::name)
            .filter(|name| name.starts_with(word))
            .map(str::to_string)
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// Completes an argument of `spec`; returns `false` if it takes none that complete.
    fn complete_argument(
        &mut self,
        spec: &CommandSpec,
        start: usize,
        word: &str,
        backward: bool,
    ) -> bool {
        let fixed = |names: &[&str]| -> Vec<String> {
            names
                .iter()
                .filter(|n| n.starts_with(word))
                .map(|n| (*n).to_string())
                .collect()
        };
        let matches = match spec.id() {
            CommandId::Set | CommandId::SetLocal | CommandId::SetGlobal => {
                self.complete_option(start, word, backward);
                return true;
            }
            CommandId::Buffer
            | CommandId::Bdelete
            | CommandId::Bwipeout
            | CommandId::DiffGet
            | CommandId::DiffPut => self.buffer_names(word),
            CommandId::Config => fixed(subcommands("Config")),
            CommandId::Tree => fixed(subcommands("Tree")),
            CommandId::Lsp => {
                // The action, then for `restart`, `stop`, and `log` the servers' names.
                let before = self.command_line.get(..start).unwrap_or("");
                let mut words = before.split_whitespace().skip(1);
                match words.next() {
                    None => fixed(subcommands("Lsp")),
                    Some("restart" | "stop" | "log") => {
                        let mut names: Vec<String> = self
                            .lsp
                            .servers
                            .keys()
                            .map(|k| k.name.clone())
                            .filter(|n| n.starts_with(word))
                            .collect();
                        names.sort();
                        names.dedup();
                        names
                    }
                    Some(_) => return false,
                }
            }
            CommandId::Git => {
                let before = self.command_line.get(..start).unwrap_or("");
                let mut words = before.split_whitespace().skip(1);
                match words.next() {
                    None => fixed(subcommands("Git")),
                    Some("hunk") if words.next().is_none() => fixed(subcommands("Git hunk")),
                    Some(_) => return false,
                }
            }
            CommandId::Trust => {
                let before = self.command_line.get(..start).unwrap_or("");
                if before.split_whitespace().count() > 1 {
                    return self.complete_file(start, word, true, backward);
                }
                fixed(subcommands("Trust"))
            }
            CommandId::Job => {
                // The action, then for `stop` the running jobs and for `view` every job.
                let before = self.command_line.get(..start).unwrap_or("");
                let mut words = before.split_whitespace().skip(1);
                match (words.next(), words.next()) {
                    (None, _) => fixed(subcommands("Job")),
                    (Some(action @ ("stop" | "view")), None) => self
                        .jobs
                        .iter()
                        .filter(|job| action == "view" || job.running())
                        .map(|job| job.id.to_string())
                        .filter(|id| id.starts_with(word))
                        .collect(),
                    _ => return false,
                }
            }
            CommandId::Pick => {
                let names: Vec<&str> = PickerSource::ALL.iter().map(|s| s.name()).collect();
                fixed(&names)
            }
            CommandId::Colorscheme => {
                self.complete_theme(start, word, backward);
                return true;
            }
            CommandId::Help => self.help_completions(word),
            CommandId::History => fixed(&["all", "cmd", "debug", "expr", "input", "search"]),
            CommandId::Messages => fixed(&["clear"]),
            CommandId::Registers | CommandId::Put => self.register_names(word),
            CommandId::Cd | CommandId::Lcd | CommandId::Tcd => {
                return self.complete_file(start, word, true, backward);
            }
            CommandId::Remote => {
                // The action, then a host for `ssh` or an environment used before.
                let before = self.command_line.get(..start).unwrap_or("");
                let mut words = before.split_whitespace().skip(1);
                match (words.next(), words.next()) {
                    (None, _) => fixed(subcommands("Remote")),
                    (Some("ssh"), None) => {
                        let hosts: Vec<&str> =
                            self.remote.hosts().iter().map(String::as_str).collect();
                        fixed(&hosts)
                    }
                    (Some("reconnect" | "disconnect"), None) => {
                        let names = self.remote.env_names();
                        let names: Vec<&str> = names.iter().map(String::as_str).collect();
                        fixed(&names)
                    }
                    _ => return false,
                }
            }
            CommandId::Container => {
                let before = self.command_line.get(..start).unwrap_or("");
                let mut words = before.split_whitespace().skip(1);
                match (words.next(), words.next()) {
                    (None, _) => fixed(subcommands("Container")),
                    (Some("up"), None) => return self.complete_file(start, word, false, backward),
                    _ => return false,
                }
            }
            CommandId::Agent => {
                // The action, then an agent's name for `new`, a session for `show`, a mode
                // for `mode`, and `diagnostics` for `add`.
                let before = self.command_line.get(..start).unwrap_or("");
                let mut words = before.split_whitespace().skip(1);
                match (words.next(), words.next()) {
                    (None, _) => fixed(subcommands("Agent")),
                    (Some("new"), None) => fixed(&self.agents.config.names()),
                    (Some("show"), None) => self
                        .agents
                        .sessions
                        .iter()
                        .map(|s| s.id.to_string())
                        .filter(|id| id.starts_with(word))
                        .collect(),
                    (Some("mode"), None) => self.agent_mode_names(word),
                    (Some("add"), None) => fixed(&["diagnostics"]),
                    _ => return false,
                }
            }
            _ if spec.takes_file_name() => return self.complete_file(start, word, false, backward),
            _ => return false,
        };
        self.offer_completion(start, matches.clone(), matches, start, backward);
        true
    }

    /// Completes an option name, after `no` or `inv` a boolean one, or the value after `=`
    /// (Vim's `set_context_in_set_cmd()`): with nothing typed after `=`, the current value
    /// comes first, then the values the option takes.
    fn complete_option(&mut self, start: usize, word: &str, backward: bool) {
        if let Some(eq) = word.find(['=', ':']) {
            let name = word
                .get(..eq)
                .unwrap_or("")
                .trim_end_matches(['+', '-', '^']);
            let Some(id) = OptionId::from_name(name) else {
                self.fail();
                return;
            };
            let def = id.def();
            let value = word.get(eq + 1..).unwrap_or("");
            let item_start = match def.kind() {
                OptionKind::StringList => value.rfind(',').map_or(0, |i| i + 1),
                _ => 0,
            };
            let item = value.get(item_start..).unwrap_or("");
            let mut matches = Vec::new();
            if value.is_empty() && def.kind() != OptionKind::Bool {
                let current = self.options.get(id, self.option_context()).to_string();
                matches.push(escape(&current, VALUE_ESCAPED));
            }
            for v in def.values().iter().filter(|v| v.starts_with(item)) {
                let v = escape(v, VALUE_ESCAPED);
                if !matches.contains(&v) {
                    matches.push(v);
                }
            }
            let at = start + eq + 1 + item_start;
            self.offer_completion(at, matches.clone(), matches, at, backward);
            return;
        }
        let (skip, bools) = if word.starts_with("no") {
            (2, true)
        } else if word.starts_with("inv") {
            (3, true)
        } else {
            (0, false)
        };
        let typed = word.get(skip..).unwrap_or("");
        let mut names: Vec<String> = OptionId::ALL
            .iter()
            .map(|id| id.def())
            .filter(|def| !bools || def.kind() == OptionKind::Bool)
            .filter(|def| {
                def.name().starts_with(typed)
                    || def.short_name().is_some_and(|s| s.starts_with(typed))
            })
            .map(|def| def.name().to_string())
            .collect();
        names.sort();
        if !bools && "all".starts_with(typed) {
            names.insert(0, "all".to_string());
        }
        let at = start + skip;
        self.offer_completion(at, names.clone(), names, at, backward);
    }

    /// The names of listed buffers that `word` matches as a pattern, at their start if any
    /// does, else anywhere (Vim's `ExpandBufnames()`).
    fn buffer_names(&self, word: &str) -> Vec<String> {
        let names: Vec<String> = self
            .numbered_buffers(false)
            .into_iter()
            .filter_map(|b| self.buffers.get(b))
            .filter(|b| b.location().is_some())
            .map(|b| self.buffer_name(b))
            .collect();
        let glob = Glob::new(word);
        for at_start in [true, false] {
            let found: Vec<String> = names
                .iter()
                .filter(|n| glob.matches(n, at_start, false))
                .cloned()
                .collect();
            if !found.is_empty() {
                return found;
            }
        }
        Vec::new()
    }

    /// The names of the registers that hold text and start with `word`, in `:registers`
    /// order.
    fn register_names(&self, word: &str) -> Vec<String> {
        let mut names = vec!['"'];
        names.extend('0'..='9');
        names.extend('a'..='z');
        names.extend(['-', '*', '+', '.', ':', '%', '#', '/']);
        names
            .into_iter()
            .filter(|&c| {
                RegisterName::from_char(c).is_some_and(|r| self.registers.get(r).is_some())
            })
            .map(String::from)
            .filter(|name| name.starts_with(word))
            .collect()
    }

    /// Completes a file name, or for `:cd` a directory: `%` and `#` become the current and
    /// the alternate file's name, and otherwise the directory is listed in the background.
    fn complete_file(&mut self, start: usize, word: &str, dirs_only: bool, backward: bool) -> bool {
        // A shell command (`:r !cmd`), `++opt`, or `+cmd`.
        if word.starts_with(['!', '+']) {
            return false;
        }
        if word == "%" || word == "#" {
            let buffer = if word == "%" {
                Some(self.window.buffer())
            } else {
                self.alternate_buffer()
            };
            let matches: Vec<String> = buffer
                .and_then(|b| self.buffers.get(b))
                .filter(|b| b.location().is_some())
                .map(|b| escape(&self.buffer_name(b), FILE_ESCAPED))
                .into_iter()
                .collect();
            self.offer_completion(start, matches.clone(), matches, start, backward);
            return true;
        }
        // `ssh://` and a host from `~/.ssh/config`, before any path.
        if let Some(host) = word.strip_prefix(crate::core::location::SSH_SCHEME)
            && !host.contains('/')
        {
            let matches: Vec<String> = self
                .remote
                .hosts()
                .iter()
                .filter(|h| h.starts_with(host))
                .map(|h| format!("{}{h}", crate::core::location::SSH_SCHEME))
                .collect();
            self.offer_completion(start, matches.clone(), matches, start, backward);
            return true;
        }
        let query = FileQuery::new(&unescape_file_name(word), dirs_only);
        let Ok(location) = self.locate(query.directory()) else {
            self.fail();
            return true;
        };
        let target = ListingTarget::CommandLine {
            generation: self.cmdline.generation,
            start,
            end: self.command_line_cursor(),
            query,
            backward,
        };
        self.request_listing(location, target);
        true
    }

    /// Completes a theme name: the theme directory is listed first, if there is one.
    fn complete_theme(&mut self, start: usize, word: &str, backward: bool) {
        match self.themes_dir() {
            Some(dir) => {
                let target = ListingTarget::Themes {
                    generation: self.cmdline.generation,
                    start,
                    end: self.command_line_cursor(),
                    word: word.to_string(),
                    backward,
                };
                self.request_listing(Location::local(dir), target);
            }
            None => {
                let names = theme_names(word, &[]);
                self.offer_completion(start, names.clone(), names, start, backward);
            }
        }
    }

    /// Asks the file service to list a directory.
    pub(super) fn request_listing(&mut self, location: Location, target: ListingTarget) {
        self.next_listing = self.next_listing.wrapping_add(1);
        let id = self.next_listing;
        self.listing_wait = Some(ListingWait { id, target });
        self.effects.push(Effect::ListDirectory { id, location });
    }

    /// A directory listing arrived: it completes the file name it was asked for, if nothing
    /// changed since.
    pub(super) fn directory_listed(&mut self, id: u64, entries: Option<Vec<ListedEntry>>) {
        let Some(wait) = self.listing_wait.take_if(|w| w.id == id) else {
            return;
        };
        match wait.target {
            ListingTarget::CommandLine {
                generation,
                start,
                end,
                query,
                backward,
            } => {
                if self.mode != Mode::CommandLine
                    || self.search.prompt.is_some()
                    || self.cmdline.generation != generation
                    || self.command_line_cursor() != end
                {
                    return;
                }
                let Some(entries) = entries else {
                    self.fail();
                    return;
                };
                let labels = query.matches(&entries);
                let matches = labels
                    .iter()
                    .map(|name| escape(&format!("{}{name}", query.dir), FILE_ESCAPED))
                    .collect();
                let label_start = start + escape(&query.dir, FILE_ESCAPED).len();
                self.offer_completion(start, matches, labels, label_start, backward);
                self.redraw = true;
            }
            ListingTarget::Insert(wait) => self.file_completion_listed(wait, entries),
            ListingTarget::Themes {
                generation,
                start,
                end,
                word,
                backward,
            } => {
                if self.mode != Mode::CommandLine
                    || self.cmdline.generation != generation
                    || self.command_line_cursor() != end
                {
                    return;
                }
                // A missing theme directory leaves the built-in themes.
                let files = entries.unwrap_or_default();
                let names = theme_names(&word, &files);
                self.offer_completion(start, names.clone(), names, start, backward);
                self.redraw = true;
            }
        }
    }

    /// Puts the matches for the text from `start` to the cursor in place: one match replaces
    /// the text; several start cycling through them, from the first (the last for
    /// `backward`); none fails.
    fn offer_completion(
        &mut self,
        start: usize,
        matches: Vec<String>,
        labels: Vec<String>,
        label_start: usize,
        backward: bool,
    ) {
        let end = self.command_line_cursor();
        match matches.as_slice() {
            [] => self.fail(),
            [only] => {
                let only = only.clone();
                self.replace_command_text(start, end, &only);
            }
            _ => {
                let original = self.command_line.get(start..end).unwrap_or("").to_string();
                self.cmdline.completion = Some(CmdCompletion {
                    start,
                    original,
                    matches,
                    labels,
                    label_start,
                    selected: None,
                });
                self.cycle_command_completion(!backward);
            }
        }
    }

    /// Shows the next or the previous match; the original text sits between the last
    /// match and the first.
    fn cycle_command_completion(&mut self, forward: bool) {
        let Some(completion) = self.cmdline.completion.as_ref() else {
            return;
        };
        let n = completion.matches.len();
        let next = match (completion.selected, forward) {
            (None, true) => Some(0),
            (None, false) => n.checked_sub(1),
            (Some(i), true) => (i + 1 < n).then_some(i + 1),
            (Some(i), false) => i.checked_sub(1),
        };
        self.show_command_match(next);
    }

    /// Puts match `selected`, or the original text, in place of the text shown.
    fn show_command_match(&mut self, selected: Option<usize>) {
        let Some(completion) = self.cmdline.completion.as_ref() else {
            return;
        };
        let shown = completion
            .selected
            .and_then(|i| completion.matches.get(i))
            .unwrap_or(&completion.original)
            .len();
        let text = selected
            .and_then(|i| completion.matches.get(i))
            .unwrap_or(&completion.original)
            .clone();
        let start = completion.start;
        let generation = self.cmdline.generation;
        if self.replace_command_text(start, start + shown, &text)
            && let Some(completion) = self.cmdline.completion.as_mut()
        {
            completion.selected = selected;
        }
        // Moving through the matches is not a change that makes a listing stale.
        self.cmdline.generation = generation;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::edit::Mode;
    use crate::core::editor::tests::{editor_with, editor_with_files, files_config};
    use crate::core::event::{Event, ServiceMessage};

    fn editor(text: &str) -> Editor {
        editor_with(text, 80, 24).0
    }

    fn keys(editor: &mut Editor, notation: &str) -> Vec<Effect> {
        crate::core::editor::tests::keys(editor, notation)
    }

    #[test]
    fn every_vied_subcommand_has_a_help_tag() {
        // Plan M9.3: the help coverage test extended to vied's commands.
        let help = crate::core::help::HelpIndex::new();
        let mut tags: Vec<String> = SUBCOMMANDS
            .iter()
            .flat_map(|(command, subs)| {
                let prefix = command.replace(' ', "-");
                subs.iter()
                    // `:Git hunk` is documented by its own subcommands.
                    .filter(move |sub| !(*command == "Git" && **sub == "hunk"))
                    .map(move |sub| format!(":{prefix}-{sub}"))
            })
            .collect();
        tags.extend(
            PickerSource::ALL
                .iter()
                .map(|source| format!(":Pick-{}", source.name())),
        );
        let missing: Vec<&String> = tags.iter().filter(|t| help.tag(t).is_none()).collect();
        assert!(missing.is_empty(), "subcommands without help: {missing:?}");
        // Each command of the table is one of vied's commands.
        for (command, _) in SUBCOMMANDS {
            let name = command.split(' ').next().unwrap_or_default();
            assert!(help.tag(&format!(":{name}")).is_some(), ":{name}");
        }
    }

    fn menu(editor: &Editor) -> Option<(Vec<String>, Option<usize>)> {
        editor
            .command_line_menu()
            .map(|m| (m.items.to_vec(), m.selected))
    }

    fn entry(name: &str, directory: bool) -> ListedEntry {
        ListedEntry {
            name: name.to_string(),
            directory,
        }
    }

    fn listing(effects: &[Effect]) -> Option<(u64, String)> {
        effects.iter().find_map(|e| match e {
            Effect::ListDirectory { id, location } => Some((*id, location.to_string())),
            _ => None,
        })
    }

    fn answer(editor: &mut Editor, id: u64, entries: Vec<ListedEntry>) {
        let _ = editor.handle(Event::Service(ServiceMessage::DirectoryListed {
            id,
            entries: Some(entries),
        }));
    }

    #[test]
    fn tab_completes_command_names_and_cycles_through_them() {
        let mut ed = editor("x");
        let _ = keys(&mut ed, ":tabf<Tab>");
        assert_eq!(ed.command_line(), "tabfirst");
        assert_eq!(menu(&ed), None);
        let _ = keys(&mut ed, "<C-u>wqa<Tab>");
        assert_eq!(ed.command_line(), "wqall");
        let _ = keys(&mut ed, "<C-u>tabn<Tab>");
        assert_eq!(ed.command_line(), "tabnew");
        assert_eq!(
            menu(&ed),
            Some((vec!["tabnew".into(), "tabnext".into()], Some(0)))
        );
        let _ = keys(&mut ed, "<Tab>");
        assert_eq!(ed.command_line(), "tabnext");
        // After the last match, the text typed comes back, then the first match again.
        let _ = keys(&mut ed, "<Tab>");
        assert_eq!(
            (ed.command_line(), menu(&ed).map(|m| m.1)),
            ("tabn", Some(None))
        );
        let _ = keys(&mut ed, "<S-Tab><S-Tab>");
        assert_eq!(ed.command_line(), "tabnew");
        // `<C-e>` goes back to the typed text, and another key keeps the match.
        let _ = keys(&mut ed, "<C-e>");
        assert_eq!((ed.command_line(), menu(&ed)), ("tabn", None));
        let _ = keys(&mut ed, "<Tab><Tab><Space>");
        assert_eq!((ed.command_line(), menu(&ed)), ("tabnext ", None));
        let _ = keys(&mut ed, "<C-u>zzz<Tab>");
        assert_eq!(ed.command_line(), "zzz");
    }

    #[test]
    fn tab_completes_options_and_their_values() {
        let mut ed = editor("x");
        let _ = keys(&mut ed, ":set tabs<Tab>");
        assert_eq!(ed.command_line(), "set tabstop");
        let _ = keys(&mut ed, "<C-u>set nowrapsc<Tab>");
        assert_eq!(ed.command_line(), "set nowrapscan");
        let _ = keys(&mut ed, "<C-u>set ts=<Tab>");
        assert_eq!(ed.command_line(), "set ts=8");
        let _ = keys(&mut ed, "<C-u>setlocal ff=d<Tab>");
        assert_eq!(ed.command_line(), "setlocal ff=dos");
        let _ = keys(&mut ed, "<C-u>set ff=<Tab>");
        assert_eq!(ed.command_line(), "set ff=unix");
        assert_eq!(
            menu(&ed).map(|m| m.0),
            Some(vec!["unix".into(), "dos".into(), "mac".into()])
        );
        // In a list, the item after the last comma is completed.
        let _ = keys(&mut ed, "<C-u>set bs=indent,e<Tab>");
        assert_eq!(ed.command_line(), "set bs=indent,eol");
        // A boolean option takes no value.
        let _ = keys(&mut ed, "<C-u>set wrap=<Tab>");
        assert_eq!(ed.command_line(), "set wrap=");
    }

    #[test]
    fn tab_completes_buffers_registers_and_subcommands() {
        let mut ed = editor_with_files(files_config(), &["alpha.txt", "beta.txt", "alpine.md"]);
        let _ = keys(&mut ed, ":b al<Tab>");
        assert_eq!(ed.command_line(), "b alpha.txt");
        let _ = keys(&mut ed, "<C-u>b ta<Tab>");
        assert_eq!(ed.command_line(), "b beta.txt");
        let _ = keys(&mut ed, "<C-u>Config <Tab>");
        assert_eq!(ed.command_line(), "Config edit");
        let _ = keys(&mut ed, "<C-u>Config r<Tab>");
        assert_eq!(ed.command_line(), "Config reload");
        let _ = keys(&mut ed, "<C-u>history s<Tab>");
        assert_eq!(ed.command_line(), "history search");
        let _ = keys(&mut ed, "<Esc>\"qyl:put <Tab>");
        assert_eq!(ed.command_line(), "put \"");
        let _ = keys(&mut ed, "<C-u>e %<Tab>");
        assert_eq!(ed.command_line(), "e alpha.txt");
    }

    #[test]
    fn tab_completes_lsp_and_trust_actions() {
        let mut ed = editor("x");
        let _ = keys(&mut ed, ":Lsp <Tab>");
        assert_eq!(ed.command_line(), "Lsp info");
        assert_eq!(
            menu(&ed).map(|m| m.0),
            Some(
                ["info", "restart", "stop", "log", "diagnostics", "format"]
                    .map(String::from)
                    .to_vec()
            )
        );
        let _ = keys(&mut ed, "<C-u>Lsp d<Tab>");
        assert_eq!(ed.command_line(), "Lsp diagnostics");
        let _ = keys(&mut ed, "<C-u>Trust r<Tab>");
        assert_eq!(ed.command_line(), "Trust revoke");
    }

    #[test]
    fn tab_completes_job_actions_and_numbers() {
        // Review finding L-1: `<Tab>` after `:Job ` was inserted.
        let mut ed = editor_with_files(files_config(), &["a.txt"]);
        let _ = keys(&mut ed, ":grep one<CR>:lgrep two<CR>");
        let ids = ed.running_jobs();
        let [done, running] = ids.as_slice() else {
            panic!("two jobs run: {ids:?}");
        };
        let _ = ed.handle(Event::Service(ServiceMessage::JobDone {
            id: *done,
            result: Ok(crate::core::event::JobEnd::default()),
        }));
        let _ = keys(&mut ed, ":Job <Tab>");
        assert_eq!(ed.command_line(), "Job list");
        assert_eq!(
            menu(&ed).map(|m| m.0),
            Some(vec!["list".into(), "stop".into(), "view".into()])
        );
        let _ = keys(&mut ed, "<C-u>Job s<Tab>");
        assert_eq!(ed.command_line(), "Job stop");
        // Only a running job can be stopped; any job kept can be viewed.
        let _ = keys(&mut ed, "<C-u>Job stop <Tab>");
        assert_eq!(ed.command_line(), format!("Job stop {running}"));
        let _ = keys(&mut ed, "<C-u>Job view <Tab>");
        assert_eq!(ed.command_line(), format!("Job view {done}"));
        assert_eq!(
            menu(&ed).map(|m| m.0),
            Some(vec![done.to_string(), running.to_string()])
        );
        let _ = keys(&mut ed, &format!("<C-u>Job view {done} <Tab>"));
        assert_eq!(ed.command_line(), format!("Job view {done} \t"));
    }

    #[test]
    fn tab_inserts_itself_where_nothing_completes() {
        let mut ed = editor("x");
        let _ = keys(&mut ed, ":normal i<Tab>");
        assert_eq!(ed.command_line(), "normal i\t");
        let _ = keys(&mut ed, "<Esc>/a<Tab>");
        assert_eq!(ed.command_line(), "a\t");
        assert_eq!(ed.mode(), Mode::CommandLine);
    }

    #[test]
    fn file_names_complete_from_a_listing_made_in_the_background() {
        let mut ed = editor_with_files(files_config(), &["file.txt"]);
        let effects = keys(&mut ed, ":e sub/f<Tab>");
        let (id, location) = listing(&effects).expect("a listing is asked for");
        assert_eq!(location, "/test/sub");
        assert_eq!(ed.command_line(), "e sub/f");
        answer(
            &mut ed,
            id,
            vec![
                entry("foo bar", false),
                entry("fdir", true),
                entry(".fhidden", false),
                entry("other", false),
            ],
        );
        assert_eq!(ed.command_line(), "e sub/fdir/");
        assert_eq!(
            menu(&ed),
            Some((vec!["fdir/".into(), "foo bar".into()], Some(0)))
        );
        let _ = keys(&mut ed, "<Tab>");
        assert_eq!(ed.command_line(), r"e sub/foo\ bar");
        assert_eq!(ed.command_line_menu().map(|m| m.start), Some(6));
        // Only directories for `:cd`; a hidden name needs a typed `.`.
        let effects = keys(&mut ed, "<C-u>cd .<Tab>");
        let (id, location) = listing(&effects).expect("a listing is asked for");
        assert_eq!(location, "/test");
        answer(
            &mut ed,
            id,
            vec![entry(".git", true), entry(".gitignore", false)],
        );
        assert_eq!(ed.command_line(), "cd .git/");
    }

    #[test]
    fn a_listing_that_arrives_after_the_command_line_changed_is_dropped() {
        let mut ed = editor_with_files(files_config(), &["file.txt"]);
        let effects = keys(&mut ed, ":e f<Tab>");
        let (id, _) = listing(&effects).expect("a listing is asked for");
        let _ = keys(&mut ed, "i");
        answer(&mut ed, id, vec![entry("fig", false)]);
        assert_eq!(ed.command_line(), "e fi");
        // Nor is one for a command line that was left.
        let effects = keys(&mut ed, "<Tab>");
        let (id, _) = listing(&effects).expect("a listing is asked for");
        let _ = keys(&mut ed, "<Esc>");
        answer(&mut ed, id, vec![entry("fig", false)]);
        assert_eq!((ed.mode(), ed.command_line()), (Mode::Normal, ""));
        // An older request is replaced by a newer one.
        let effects = keys(&mut ed, ":e f<Tab>");
        let (old, _) = listing(&effects).expect("a listing is asked for");
        let effects = keys(&mut ed, "<Tab>");
        let (new, _) = listing(&effects).expect("a listing is asked for");
        answer(&mut ed, old, vec![entry("fig", false)]);
        assert_eq!(ed.command_line(), "e f");
        answer(&mut ed, new, vec![entry("fog", false)]);
        assert_eq!(ed.command_line(), "e fog");
    }

    #[test]
    fn ctrl_x_ctrl_f_completes_file_names_in_insert_mode() {
        let mut ed = editor_with_files(files_config(), &["file.txt"]);
        let effects = keys(&mut ed, "osrc/ma<C-x><C-f>");
        let (id, location) = listing(&effects).expect("a listing is asked for");
        assert_eq!(location, "/test/src");
        answer(
            &mut ed,
            id,
            vec![
                entry("main.rs", false),
                entry("macros", true),
                entry("lib.rs", false),
            ],
        );
        let line = |ed: &Editor| {
            let cursor = ed.window().cursor();
            ed.current_buffer()
                .and_then(|b| b.text().line(cursor.line).map(|l| l.to_string()))
                .unwrap_or_default()
        };
        assert_eq!(line(&ed), "src/macros/");
        let items = ed.completion_menu().map(|m| m.items.to_vec());
        assert_eq!(
            items,
            Some(vec!["src/macros/".into(), "src/main.rs".into()])
        );
        let _ = keys(&mut ed, "<C-n><Esc>");
        assert_eq!(line(&ed), "src/main.rs");
        // `.` types the completed name.
        let _ = keys(&mut ed, ".");
        assert_eq!(line(&ed), "src/main.rs");
        assert_eq!(ed.mode(), Mode::Normal);
        // A listing that arrives after more was typed is dropped.
        let effects = keys(&mut ed, "ox<C-x><C-f>");
        let (id, _) = listing(&effects).expect("a listing is asked for");
        let _ = keys(&mut ed, "y");
        answer(&mut ed, id, vec![entry("xylophone", false)]);
        assert_eq!(line(&ed), "xy");
        let effects = keys(&mut ed, "<C-x><C-f>");
        let (id, _) = listing(&effects).expect("a listing is asked for");
        answer(&mut ed, id, vec![]);
        assert_eq!(
            ed.message().map(|m| m.text()),
            Some("-- File name completion (^F^N^P) Pattern not found")
        );
    }

    #[test]
    fn file_query_splits_and_filters() {
        let q = FileQuery::new("a/b/c", false);
        assert_eq!((q.dir.as_str(), q.prefix.as_str()), ("a/b/", "c"));
        assert_eq!(FileQuery::new("c", true).directory(), ".");
        assert_eq!(unescape_file_name(r"a\ b\\c\%\x"), r"a b\c%\x");
        assert_eq!(escape("a b%", FILE_ESCAPED), r"a\ b\%");
    }
}
