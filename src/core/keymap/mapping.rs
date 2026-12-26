//! Key mappings (`:help map.txt`, design §6.2).
//!
//! Each mode has its own index of mappings by left-hand side, kept in a sorted map. The
//! left-hand sides that start with a sequence of keys form a contiguous range of it, right
//! after the sequence itself, so the map answers what a trie would: whether the keys typed so
//! far are a mapping, and whether a longer mapping could still follow.
//!
//! Left-hand sides are kept [canonical](KeyInput::canonical): `<C-i>`, `<C-m>`, and `<C-[>`
//! stay apart from `<Tab>`, `<CR>`, and `<Esc>`, which a terminal with the kitty keyboard
//! protocol sends differently. A second index holds every mapping by its
//! [simplified](KeyInput::simplified) keys, as Vim compares them on a terminal without
//! keyboard enhancements. Typed keys that are told apart are looked up as they are first; when
//! no mapping takes them, they are looked up simplified, so that a mapping of `<C-i>` also
//! maps `<Tab>` unless `<Tab>` has its own.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt;
use std::ops::Bound;

use contracts::requires;
#[cfg(test)]
use contracts::test_ensures;
use unicode_width::UnicodeWidthStr;

use super::{Key, KeyInput};

/// The most keys in a left-hand side (Vim's `MAXMAPLEN`).
pub const MAX_LHS: usize = 50;

/// A mode that mappings apply in (`:help map-modes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MapMode {
    /// Normal mode, including a command run with `<C-o>` from Insert mode.
    Normal,
    /// Visual mode.
    Visual,
    /// Select mode.
    Select,
    /// Operator-pending mode: after an operator, before its motion.
    Operator,
    /// Insert and Replace modes.
    Insert,
    /// Command-line mode: ex commands and search patterns.
    CommandLine,
}

impl MapMode {
    /// Every mode, in the order of [`MapMode::index`].
    pub const ALL: [Self; 6] = [
        Self::Normal,
        Self::Visual,
        Self::Select,
        Self::Operator,
        Self::Insert,
        Self::CommandLine,
    ];

    /// The position of the mode in [`MapMode::ALL`].
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    const fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// A set of [`MapMode`]s.
///
/// # Examples
///
/// ```
/// use guru::core::keymap::{MapMode, ModeSet};
///
/// let modes = ModeSet::MAP.difference(ModeSet::of(MapMode::Normal));
/// assert!(modes.contains(MapMode::Operator));
/// assert_eq!(modes.to_string(), "ov");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ModeSet(u8);

impl ModeSet {
    /// No mode.
    pub const EMPTY: Self = Self(0);
    /// `:map`: Normal, Visual, Select, and Operator-pending modes.
    pub const MAP: Self = Self(
        MapMode::Normal.bit()
            | MapMode::Visual.bit()
            | MapMode::Select.bit()
            | MapMode::Operator.bit(),
    );
    /// `:map!`: Insert and Command-line modes.
    pub const MAP_BANG: Self = Self(MapMode::Insert.bit() | MapMode::CommandLine.bit());
    /// `:vmap`: Visual and Select modes.
    pub const VISUAL_SELECT: Self = Self(MapMode::Visual.bit() | MapMode::Select.bit());

    /// The set of one mode.
    #[must_use]
    pub const fn of(mode: MapMode) -> Self {
        Self(mode.bit())
    }

    /// Returns `true` if `mode` is in the set.
    #[must_use]
    pub const fn contains(self, mode: MapMode) -> bool {
        self.0 & mode.bit() != 0
    }

    /// Returns `true` if the sets share a mode.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// The modes in either set.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// The modes of `self` that are not in `other`.
    #[must_use]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Returns `true` if the set has no mode.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if every mode of `other` is in the set.
    #[must_use]
    pub const fn contains_all(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// The modes in the set.
    pub fn modes(self) -> impl Iterator<Item = MapMode> {
        MapMode::ALL.into_iter().filter(move |m| self.contains(*m))
    }

    /// The modes of a `[keymap.<mode>]` configuration section (design §17.2): `normal`,
    /// `visual` (Visual and Select, as `:vmap`), `select`, `operator`, `insert`, or `command`.
    #[must_use]
    pub fn from_config_name(name: &str) -> Option<Self> {
        Some(match name {
            "normal" => Self::of(MapMode::Normal),
            "visual" => Self::VISUAL_SELECT,
            "select" => Self::of(MapMode::Select),
            "operator" => Self::of(MapMode::Operator),
            "insert" => Self::of(MapMode::Insert),
            "command" => Self::of(MapMode::CommandLine),
            _ => return None,
        })
    }
}

impl fmt::Display for ModeSet {
    /// Writes the mode letters that `:map` lists (Vim's `map_mode_to_chars()`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let has = |mode| self.contains(mode);
        if self.contains_all(Self::MAP_BANG) {
            return f.write_str("!");
        }
        if has(MapMode::Insert) {
            return f.write_str("i");
        }
        if has(MapMode::CommandLine) {
            return f.write_str("c");
        }
        if self.contains_all(Self::MAP) {
            return f.write_str(" ");
        }
        if has(MapMode::Normal) {
            f.write_str("n")?;
        }
        if has(MapMode::Operator) {
            f.write_str("o")?;
        }
        if self.contains_all(Self::VISUAL_SELECT) {
            f.write_str("v")?;
        } else {
            if has(MapMode::Visual) {
                f.write_str("x")?;
            }
            if has(MapMode::Select) {
                f.write_str("s")?;
            }
        }
        Ok(())
    }
}

/// An editor action that a mapping runs by name instead of keys (design §6.2). Each feature
/// adds its actions here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NamedAction {
    /// `config.edit`: edits the configuration file, as `:Config edit` does.
    ConfigEdit,
    /// `config.reload`: reads the configuration again, as `:Config reload` does.
    ConfigReload,
    /// `tree.toggle`: opens or closes the file tree, as `:Tree toggle` does.
    TreeToggle,
    /// `tree.reveal`: shows the current file in the file tree, as `:Tree reveal` does.
    TreeReveal,
    /// `picker.files`: picks a file below the working directory, as `:Pick files` does.
    PickerFiles,
    /// `picker.buffers`: picks a buffer, as `:Pick buffers` does.
    PickerBuffers,
    /// `picker.recent`: picks a file opened recently, as `:Pick recent` does.
    PickerRecent,
    /// `picker.grep`: picks a line containing the query, as `:Pick grep` does.
    PickerGrep,
    /// `picker.commands`: picks an ex command or an action, as `:Pick commands` does.
    PickerCommands,
    /// `picker.help`: picks a help tag, as `:Pick help` does.
    PickerHelp,
    /// `picker.symbols`: picks a workspace symbol, as `:Pick symbols` does.
    PickerSymbols,
    /// `lsp.hover`: hover information in a popup (`K` with a language server).
    LspHover,
    /// `lsp.definition`: goes to the definition (`gd` with a language server).
    LspDefinition,
    /// `lsp.declaration`: goes to the declaration (`gD`).
    LspDeclaration,
    /// `lsp.type_definition`: goes to the type definition (`grt`).
    LspTypeDefinition,
    /// `lsp.implementation`: goes to the implementation (`gri`).
    LspImplementation,
    /// `lsp.references`: the references to the quickfix list (`grr`).
    LspReferences,
    /// `lsp.rename`: renames the symbol under the cursor (`grn`).
    LspRename,
    /// `lsp.code_action`: picks a code action (`gra`).
    LspCodeAction,
    /// `lsp.document_symbols`: picks a symbol of the buffer (`gO`).
    LspDocumentSymbols,
    /// `lsp.signature_help`: the signature of the call around the cursor (`<C-s>` in Insert
    /// mode).
    LspSignatureHelp,
    /// `lsp.format`: formats the buffer, as `:Lsp format` does.
    LspFormat,
    /// `diagnostic.next`: the next diagnostic (`]d`).
    DiagnosticNext,
    /// `diagnostic.previous`: the previous diagnostic (`[d`).
    DiagnosticPrevious,
    /// `diagnostic.show`: the diagnostics of the line in a popup (`<C-w>d`).
    DiagnosticShow,
    /// `git.hunk_preview`: the hunk at the cursor in a popup, as `:Git hunk preview` does.
    GitHunkPreview,
    /// `git.hunk_reset`: puts back the index's lines of the hunk at the cursor, as `:Git
    /// hunk reset` does.
    GitHunkReset,
    /// `git.blame`: who last changed the cursor line, as `:Git blame` does.
    GitBlame,
    /// `git.diff`: compares the buffer with its index version, as `:Git diff` does.
    GitDiff,
    /// `agent.toggle`: shows or hides the agent pane, as `:Agent toggle` does.
    AgentToggle,
    /// `agent.new`: starts a new agent session, as `:Agent new` does.
    AgentNew,
    /// `agent.add`: attaches the current buffer to the next prompt, as `:Agent add` does.
    AgentAdd,
    /// `agent.send`: sends the prompt, as `:Agent send` does.
    AgentSend,
    /// `agent.cancel`: cancels the agent's turn, as `:Agent cancel` does.
    AgentCancel,
    /// `agent.review`: reviews the agent's turn, as `:Agent review` does.
    AgentReview,
}

impl NamedAction {
    /// Every action.
    pub const ALL: &'static [Self] = &[
        Self::ConfigEdit,
        Self::ConfigReload,
        Self::TreeToggle,
        Self::TreeReveal,
        Self::PickerFiles,
        Self::PickerBuffers,
        Self::PickerRecent,
        Self::PickerGrep,
        Self::PickerCommands,
        Self::PickerHelp,
        Self::PickerSymbols,
        Self::LspHover,
        Self::LspDefinition,
        Self::LspDeclaration,
        Self::LspTypeDefinition,
        Self::LspImplementation,
        Self::LspReferences,
        Self::LspRename,
        Self::LspCodeAction,
        Self::LspDocumentSymbols,
        Self::LspSignatureHelp,
        Self::LspFormat,
        Self::DiagnosticNext,
        Self::DiagnosticPrevious,
        Self::DiagnosticShow,
        Self::GitHunkPreview,
        Self::GitHunkReset,
        Self::GitBlame,
        Self::GitDiff,
        Self::AgentToggle,
        Self::AgentNew,
        Self::AgentAdd,
        Self::AgentSend,
        Self::AgentCancel,
        Self::AgentReview,
    ];

    /// The name configuration uses for the action.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ConfigEdit => "config.edit",
            Self::ConfigReload => "config.reload",
            Self::TreeToggle => "tree.toggle",
            Self::TreeReveal => "tree.reveal",
            Self::PickerFiles => "picker.files",
            Self::PickerBuffers => "picker.buffers",
            Self::PickerRecent => "picker.recent",
            Self::PickerGrep => "picker.grep",
            Self::PickerCommands => "picker.commands",
            Self::PickerHelp => "picker.help",
            Self::PickerSymbols => "picker.symbols",
            Self::LspHover => "lsp.hover",
            Self::LspDefinition => "lsp.definition",
            Self::LspDeclaration => "lsp.declaration",
            Self::LspTypeDefinition => "lsp.type_definition",
            Self::LspImplementation => "lsp.implementation",
            Self::LspReferences => "lsp.references",
            Self::LspRename => "lsp.rename",
            Self::LspCodeAction => "lsp.code_action",
            Self::LspDocumentSymbols => "lsp.document_symbols",
            Self::LspSignatureHelp => "lsp.signature_help",
            Self::LspFormat => "lsp.format",
            Self::DiagnosticNext => "diagnostic.next",
            Self::DiagnosticPrevious => "diagnostic.previous",
            Self::DiagnosticShow => "diagnostic.show",
            Self::GitHunkPreview => "git.hunk_preview",
            Self::GitHunkReset => "git.hunk_reset",
            Self::GitBlame => "git.blame",
            Self::GitDiff => "git.diff",
            Self::AgentToggle => "agent.toggle",
            Self::AgentNew => "agent.new",
            Self::AgentAdd => "agent.add",
            Self::AgentSend => "agent.send",
            Self::AgentCancel => "agent.cancel",
            Self::AgentReview => "agent.review",
        }
    }

    /// The action with this name.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::keymap::NamedAction;
    ///
    /// assert_eq!(NamedAction::from_name("config.reload"), Some(NamedAction::ConfigReload));
    /// assert_eq!(NamedAction::from_name("picker.nothing"), None);
    /// ```
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.name() == name)
    }
}

impl fmt::Display for NamedAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What a mapping stands for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MapRhs {
    /// Keys, used as if typed; none for `<Nop>`.
    Keys(Vec<KeyInput>),
    /// A named action.
    Action(NamedAction),
}

/// Where a mapping came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MapOrigin {
    /// A `:map` command.
    #[default]
    Command,
    /// A `[keymap.<mode>]` section of the configuration, replaced when it is read again.
    Config,
    /// guru's default mappings (design Appendix A), defined again when the leader changes.
    Default,
}

/// A mapping to define (`:help :map`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapDefinition {
    /// The modes it applies in.
    pub modes: ModeSet,
    /// The keys that trigger it.
    pub lhs: Vec<KeyInput>,
    /// What it stands for.
    pub rhs: MapRhs,
    /// Whether the keys of the right-hand side are mapped again (`:map`, not `:noremap`).
    pub remap: bool,
    /// Whether it applies without waiting for a longer mapping (`:help map-nowait`).
    pub nowait: bool,
    /// Whether to fail if the left-hand side is already mapped (`:help map-<unique>`).
    pub unique: bool,
    /// Where it came from.
    pub origin: MapOrigin,
}

/// A defined mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mapping {
    lhs: Vec<KeyInput>,
    rhs: MapRhs,
    modes: ModeSet,
    remap: bool,
    nowait: bool,
    origin: MapOrigin,
    /// Orders listings: of two mappings in one group, the later one is listed first.
    serial: u64,
}

impl Mapping {
    /// The keys that trigger it.
    #[must_use]
    pub fn lhs(&self) -> &[KeyInput] {
        &self.lhs
    }

    /// What it stands for.
    #[must_use]
    pub fn rhs(&self) -> &MapRhs {
        &self.rhs
    }

    /// The modes it applies in.
    #[must_use]
    pub fn modes(&self) -> ModeSet {
        self.modes
    }

    /// Whether the keys of the right-hand side are mapped again.
    #[must_use]
    pub fn remap(&self) -> bool {
        self.remap
    }

    /// Whether it applies without waiting for a longer mapping.
    #[must_use]
    pub fn nowait(&self) -> bool {
        self.nowait
    }

    /// Where it came from.
    #[must_use]
    pub fn origin(&self) -> MapOrigin {
        self.origin
    }

    /// The line `:map` shows for the mapping (Vim's `showmap()`): the mode letters in three
    /// columns, the left-hand side in at least twelve, `*` if the right-hand side is not
    /// mapped again, and the right-hand side.
    #[must_use]
    pub fn listing(&self) -> String {
        let mut line = self.modes.to_string();
        while line.len() < 3 {
            line.push(' ');
        }
        let lhs = keys_listing(&self.lhs, true);
        let mut width = lhs.width();
        line.push_str(&lhs);
        loop {
            line.push(' ');
            width += 1;
            if width >= 12 {
                break;
            }
        }
        line.push(if self.remap { ' ' } else { '*' });
        line.push(' ');
        match &self.rhs {
            MapRhs::Keys(keys) if keys.is_empty() => line.push_str("<Nop>"),
            MapRhs::Keys(keys) => line.push_str(&keys_listing(keys, false)),
            MapRhs::Action(action) => {
                line.push_str("<Action:");
                line.push_str(action.name());
                line.push('>');
            }
        }
        line
    }

    /// The group of the mapping in listings (Vim's hash bucket `MAP_HASH()`): the first byte of
    /// its first key, with the high bit flipped for Insert and Command-line mappings.
    fn group(&self) -> u8 {
        let first = self.lhs.first().map_or(0, |key| first_byte(*key));
        if self.modes.intersects(ModeSet::MAP) {
            first
        } else {
            first ^ 0x80
        }
    }
}

/// The first byte of a key as Vim stores it: a character's first UTF-8 byte, a control
/// character, or `K_SPECIAL` (0x80) for other keys and for keys with modifiers.
fn first_byte(key: KeyInput) -> u8 {
    if !key.modifiers().is_empty() {
        return 0x80;
    }
    match key.code() {
        Key::Char(c) => {
            let mut buf = [0; 4];
            c.encode_utf8(&mut buf)
                .as_bytes()
                .first()
                .copied()
                .unwrap_or(0)
        }
        Key::Tab => b'\t',
        Key::Enter => b'\r',
        Key::Esc => 0x1b,
        _ => 0x80,
    }
}

/// Formats keys as `:map` lists them (Vim's `str2special()`): characters as themselves,
/// other keys in `<>` notation with uppercase Control letters (`<C-A>`), and a space as
/// `<Space>` in a left-hand side and at either end of a right-hand side.
fn keys_listing(keys: &[KeyInput], lhs: bool) -> String {
    let mut text = String::new();
    let last = keys.len().saturating_sub(1);
    for (i, key) in keys.iter().enumerate() {
        let m = key.modifiers();
        let name = match key.code() {
            Key::Char(' ') if m.is_empty() && !lhs && i != 0 && i != last => {
                text.push(' ');
                continue;
            }
            Key::Char(' ') => "Space".to_string(),
            Key::Char(c) if m.is_empty() && !c.is_control() => {
                text.push(c);
                continue;
            }
            Key::Char(c) if m.ctrl => c.to_ascii_uppercase().to_string(),
            Key::Char(c) if c.is_control() => {
                // Not simplified: show the code, which is never sent raw to the screen.
                format!("x{:02x}", u32::from(c))
            }
            Key::Char(c) => c.to_string(),
            _ => {
                let plain = KeyInput::key(key.code()).to_string();
                plain
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .to_string()
            }
        };
        text.push('<');
        // Vim's order of modifier names: Meta, Control, Shift, then Command.
        for (on, prefix) in [
            (m.alt, "M-"),
            (m.ctrl, "C-"),
            (m.shift, "S-"),
            (m.super_key, "D-"),
        ] {
            if on {
                text.push_str(prefix);
            }
        }
        text.push_str(&name);
        text.push('>');
    }
    text
}

/// An error from a mapping command.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MapError {
    /// The left-hand side is empty or longer than [`MAX_LHS`] keys, or no mode was given.
    #[error("E474: Invalid argument")]
    InvalidArgument,
    /// `:unmap` found no mapping.
    #[error("E31: No such mapping")]
    NoSuchMapping,
    /// A special argument that guru does not support was given (`<buffer>`, `<expr>`,
    /// `<script>`).
    #[error("guru: {argument} is not supported in mappings")]
    Unsupported {
        /// The argument.
        argument: String,
    },
    /// `<unique>` was given and the left-hand side is already mapped.
    #[error("E227: Mapping already exists for {lhs}")]
    AlreadyExists {
        /// The left-hand side, as `:map` lists it.
        lhs: String,
    },
}

/// What the keys at the front of the typeahead mean (`:help map-typing`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapLookup<'a> {
    /// No mapping applies: the first key is used as it is.
    None,
    /// The keys start a longer mapping: wait for more keys or for the timeout.
    Wait,
    /// The first `len` keys are the left-hand side of `mapping`.
    Match {
        /// How many keys the left-hand side has.
        len: usize,
        /// The mapping.
        mapping: &'a Mapping,
    },
}

/// The mappings of every mode.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::keymap::{
///     KeyInput, MapDefinition, MapLookup, MapMode, MapOrigin, MapRhs, Keymaps, ModeSet,
///     NotationContext, parse_keys,
/// };
///
/// let mut keymaps = Keymaps::default();
/// keymaps.define(MapDefinition {
///     modes: ModeSet::of(MapMode::Insert),
///     lhs: parse_keys("jk", NotationContext::default())?,
///     rhs: MapRhs::Keys(parse_keys("<Esc>", NotationContext::default())?),
///     remap: false,
///     nowait: false,
///     unique: false,
///     origin: MapOrigin::Config,
/// })?;
/// let typed = [KeyInput::char('j')];
/// assert_eq!(keymaps.lookup(MapMode::Insert, &typed, false), MapLookup::Wait);
/// assert_eq!(keymaps.lookup(MapMode::Insert, &typed, true), MapLookup::None);
/// let typed = [KeyInput::char('j'), KeyInput::char('k')];
/// assert!(matches!(keymaps.lookup(MapMode::Insert, &typed, false), MapLookup::Match { len: 2, .. }));
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Default)]
pub struct Keymaps {
    mappings: Vec<Mapping>,
    next_serial: u64,
    /// Per mode: each simplified left-hand side and the index of its mapping. Where two
    /// mappings simplify to the same keys, the one written that way wins, else the newest.
    index: [BTreeMap<Vec<KeyInput>, usize>; 6],
    /// Per mode: the left-hand sides with a key that only keyboard enhancements tell apart,
    /// as written, and the index of their mapping.
    exact: [BTreeMap<Vec<KeyInput>, usize>; 6],
    /// Per mode: the length of the longest left-hand side.
    longest: [usize; 6],
}

impl Keymaps {
    /// Defines a mapping (Vim's `do_map()`). A mapping of the same keys in some of the modes
    /// loses those modes; one that loses all of them is replaced in place, so that it keeps
    /// its place in listings.
    ///
    /// # Errors
    ///
    /// Returns [`MapError::InvalidArgument`] for an empty left-hand side, one longer than
    /// [`MAX_LHS`] keys, or no modes, and [`MapError::AlreadyExists`] for a `unique`
    /// definition whose keys are mapped in one of its modes.
    #[cfg_attr(test, test_ensures(self.is_consistent(), "the index matches the mappings"))]
    pub fn define(&mut self, definition: MapDefinition) -> Result<(), MapError> {
        let MapDefinition {
            modes,
            lhs,
            rhs,
            remap,
            nowait,
            unique,
            origin,
        } = definition;
        let lhs: Vec<KeyInput> = lhs.into_iter().map(KeyInput::canonical).collect();
        if lhs.is_empty() || lhs.len() > MAX_LHS || modes.is_empty() {
            return Err(MapError::InvalidArgument);
        }
        let rhs = match rhs {
            MapRhs::Keys(keys) => MapRhs::Keys(keys.into_iter().map(KeyInput::canonical).collect()),
            action @ MapRhs::Action(_) => action,
        };
        if unique
            && self
                .mappings
                .iter()
                .any(|m| m.lhs == lhs && m.modes.intersects(modes))
        {
            return Err(MapError::AlreadyExists {
                lhs: keys_listing(&lhs, true),
            });
        }
        let mut reused = false;
        for i in self.newest_first() {
            let Some(mapping) = self.mappings.get_mut(i) else {
                continue;
            };
            if mapping.lhs != lhs || !mapping.modes.intersects(modes) {
                continue;
            }
            mapping.modes = mapping.modes.difference(modes);
            if mapping.modes.is_empty() && !reused {
                mapping.rhs = rhs.clone();
                mapping.modes = modes;
                mapping.remap = remap;
                mapping.nowait = nowait;
                mapping.origin = origin;
                reused = true;
            }
        }
        if !reused {
            self.mappings.push(Mapping {
                lhs,
                rhs,
                modes,
                remap,
                nowait,
                origin,
                serial: self.next_serial,
            });
            self.next_serial += 1;
        }
        self.rebuild();
        Ok(())
    }

    /// Removes `modes` from the mapping of `lhs` (`:help :unmap`); if no mapping has these
    /// keys, from the mappings whose right-hand side they are, as Vim does.
    ///
    /// # Errors
    ///
    /// Returns [`MapError::NoSuchMapping`] if no mapping in `modes` matches.
    #[cfg_attr(test, test_ensures(self.is_consistent(), "the index matches the mappings"))]
    pub fn unmap(&mut self, modes: ModeSet, lhs: &[KeyInput]) -> Result<(), MapError> {
        let lhs: Vec<KeyInput> = lhs.iter().map(|k| k.canonical()).collect();
        let simplified = simplify(&lhs);
        let mut found = false;
        // The keys as written first, then simplified (`:unmap <Tab>` removes a mapping of
        // `<C-i>` when `<Tab>` has none), then the right-hand sides.
        for pass in 0..3 {
            for mapping in &mut self.mappings {
                let matches = match pass {
                    0 => mapping.lhs == lhs,
                    1 => simplify(&mapping.lhs) == simplified,
                    _ => matches!(&mapping.rhs, MapRhs::Keys(keys) if *keys == lhs),
                };
                if matches && mapping.modes.intersects(modes) {
                    mapping.modes = mapping.modes.difference(modes);
                    found = true;
                }
            }
            if found {
                break;
            }
        }
        self.rebuild();
        if found {
            Ok(())
        } else {
            Err(MapError::NoSuchMapping)
        }
    }

    /// Removes every mapping in `modes` (`:help :mapclear`).
    #[cfg_attr(test, test_ensures(self.is_consistent(), "the index matches the mappings"))]
    pub fn clear(&mut self, modes: ModeSet) {
        for mapping in &mut self.mappings {
            mapping.modes = mapping.modes.difference(modes);
        }
        self.rebuild();
    }

    /// Removes the mappings that came from `origin`.
    #[cfg_attr(test, test_ensures(self.is_consistent(), "the index matches the mappings"))]
    pub fn remove_origin(&mut self, origin: MapOrigin) {
        self.mappings.retain(|m| m.origin != origin);
        self.rebuild();
    }

    /// The mappings in any of `modes` whose left-hand side starts with `prefix`, in the order
    /// Vim lists them: by the first byte of the left-hand side, the latest first.
    #[must_use]
    pub fn list(&self, modes: ModeSet, prefix: &[KeyInput]) -> Vec<&Mapping> {
        let prefix = simplify(prefix);
        let mut found: Vec<&Mapping> = self
            .mappings
            .iter()
            .filter(|m| m.modes.intersects(modes) && simplify(&m.lhs).starts_with(&prefix))
            .collect();
        found.sort_by_key(|m| (m.group(), Reverse(m.serial)));
        found
    }

    /// Returns `true` if no mapping applies in `mode`.
    #[must_use]
    pub fn is_empty(&self, mode: MapMode) -> bool {
        self.index.get(mode.index()).is_none_or(BTreeMap::is_empty)
    }

    /// The length of the longest left-hand side in `mode`: more keys than this never decide
    /// a lookup.
    #[must_use]
    pub fn longest(&self, mode: MapMode) -> usize {
        self.longest.get(mode.index()).copied().unwrap_or(0)
    }

    /// Finds what the keys at the front of the typeahead mean in `mode` (Vim's
    /// `handle_mapping()`). `keys` are the keys that may be mapped,
    /// [canonical](KeyInput::canonical); `complete` says
    /// that no more keys can follow them, because a key that may not be mapped comes next, or
    /// the wait for one timed out. The longest mapping that the keys start with applies, unless
    /// a longer one could still follow and the mapping was not defined `<nowait>`.
    ///
    /// # Panics
    ///
    /// Panics in debug and test builds if a key in `keys` is not canonical (contract
    /// violation). In release builds the violation is logged and the keys are made canonical
    /// here.
    #[must_use]
    #[requires(
        keys.iter().all(|k| *k == k.canonical()),
        "keys looked up are canonical"
    )]
    pub fn lookup(&self, mode: MapMode, keys: &[KeyInput], complete: bool) -> MapLookup<'_> {
        if keys.iter().any(|k| *k != k.canonical()) {
            // Only a caller's mistake leads here: the editor gives canonical keys.
            crate::core::violation::report("Keymaps::lookup", "keys looked up are canonical");
            let canonical: Vec<KeyInput> = keys.iter().map(|k| k.canonical()).collect();
            return self.lookup_canonical(mode, &canonical, complete);
        }
        self.lookup_canonical(mode, keys, complete)
    }

    /// [`Keymaps::lookup`] for keys that are canonical: as they are among the mappings
    /// written with keys only keyboard enhancements tell apart, then simplified among all.
    fn lookup_canonical(&self, mode: MapMode, keys: &[KeyInput], complete: bool) -> MapLookup<'_> {
        if keys.iter().any(|k| *k != k.simplified())
            && let Some(exact) = self.exact.get(mode.index())
        {
            let found = self.lookup_in(exact, keys, complete);
            if found != MapLookup::None {
                return found;
            }
        }
        let Some(index) = self.index.get(mode.index()) else {
            return MapLookup::None;
        };
        self.lookup_in(index, &simplify(keys), complete)
    }

    /// The longest mapping in `index` that `keys` start with, or whether a longer one could
    /// still follow.
    fn lookup_in(
        &self,
        index: &BTreeMap<Vec<KeyInput>, usize>,
        keys: &[KeyInput],
        complete: bool,
    ) -> MapLookup<'_> {
        let mut full = None;
        let mut open = true;
        for len in 1..=keys.len() {
            let Some(prefix) = keys.get(..len) else {
                break;
            };
            let next = index
                .range::<[KeyInput], _>((Bound::Included(prefix), Bound::Unbounded))
                .next();
            match next {
                Some((lhs, &i)) if lhs.as_slice() == prefix => full = Some((len, i)),
                Some((lhs, _)) if lhs.starts_with(prefix) => {}
                _ => {
                    open = false;
                    break;
                }
            }
        }
        let longer = open
            && !complete
            && !keys.is_empty()
            && index
                .range::<[KeyInput], _>((Bound::Excluded(keys), Bound::Unbounded))
                .next()
                .is_some_and(|(lhs, _)| lhs.starts_with(keys));
        let full = full.and_then(|(len, i)| self.mappings.get(i).map(|m| (len, m)));
        match full {
            Some((len, mapping)) if mapping.nowait || !longer => MapLookup::Match { len, mapping },
            _ if longer => MapLookup::Wait,
            _ => MapLookup::None,
        }
    }

    /// The indexes of the mappings, the latest first.
    fn newest_first(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.mappings.len()).collect();
        order.sort_by_key(|&i| Reverse(self.mappings.get(i).map_or(0, |m| m.serial)));
        order
    }

    /// Drops mappings left with no mode and indexes the rest.
    fn rebuild(&mut self) {
        self.mappings.retain(|m| !m.modes.is_empty());
        let order = self.newest_first();
        for (mode, ((index, exact), longest)) in MapMode::ALL.iter().zip(
            self.index
                .iter_mut()
                .zip(self.exact.iter_mut())
                .zip(self.longest.iter_mut()),
        ) {
            index.clear();
            exact.clear();
            *longest = 0;
            // The newest first, so that an older mapping takes a simplified place only when
            // its keys are written that way.
            for &i in &order {
                let Some(mapping) = self.mappings.get(i) else {
                    continue;
                };
                if !mapping.modes.contains(*mode) {
                    continue;
                }
                *longest = (*longest).max(mapping.lhs.len());
                let simplified = simplify(&mapping.lhs);
                if simplified == mapping.lhs {
                    index.insert(simplified, i);
                } else {
                    exact.insert(mapping.lhs.clone(), i);
                    index.entry(simplified).or_insert(i);
                }
            }
        }
    }

    /// Returns `true` if each mode's indexes reach exactly its mappings: each one written
    /// with simplified keys under them in the simplified index, each other one under its keys
    /// in the exact index, and every entry at a mapping of the mode with those keys.
    #[cfg(test)]
    fn is_consistent(&self) -> bool {
        MapMode::ALL.iter().all(|mode| {
            let (Some(index), Some(exact)) =
                (self.index.get(mode.index()), self.exact.get(mode.index()))
            else {
                return false;
            };
            let reached = self
                .mappings
                .iter()
                .enumerate()
                .filter(|(_, m)| m.modes.contains(*mode))
                .all(|(i, m)| {
                    let simplified = simplify(&m.lhs);
                    if simplified == m.lhs {
                        index.get(&simplified) == Some(&i)
                    } else {
                        exact.get(&m.lhs) == Some(&i) && index.contains_key(&simplified)
                    }
                });
            let index_ok = index.iter().all(|(lhs, &i)| {
                self.mappings
                    .get(i)
                    .is_some_and(|m| simplify(&m.lhs) == *lhs && m.modes.contains(*mode))
            });
            let exact_ok = exact.iter().all(|(lhs, &i)| {
                self.mappings
                    .get(i)
                    .is_some_and(|m| m.lhs == *lhs && m.modes.contains(*mode))
            });
            reached && index_ok && exact_ok
        }) && self.mappings.iter().all(|m| !m.modes.is_empty())
    }
}

/// The keys [simplified](KeyInput::simplified).
fn simplify(keys: &[KeyInput]) -> Vec<KeyInput> {
    keys.iter().map(|k| k.simplified()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::keymap::{NotationContext, parse_keys};

    fn keys(notation: &str) -> Vec<KeyInput> {
        parse_keys(notation, NotationContext::default()).expect("valid notation")
    }

    fn define(keymaps: &mut Keymaps, modes: ModeSet, lhs: &str, rhs: &str, remap: bool) {
        keymaps
            .define(MapDefinition {
                modes,
                lhs: keys(lhs),
                rhs: MapRhs::Keys(keys(rhs)),
                remap,
                nowait: false,
                unique: false,
                origin: MapOrigin::Command,
            })
            .expect("a valid mapping");
    }

    fn listing(keymaps: &Keymaps, modes: ModeSet) -> Vec<String> {
        keymaps
            .list(modes, &[])
            .iter()
            .map(|m| m.listing())
            .collect()
    }

    const N: ModeSet = ModeSet::of(MapMode::Normal);
    const X: ModeSet = ModeSet::of(MapMode::Visual);
    const O: ModeSet = ModeSet::of(MapMode::Operator);
    const I: ModeSet = ModeSet::of(MapMode::Insert);

    /// Checked against `:map` and `:map!` in Vim 9.1.
    #[test]
    fn listings_match_vim() {
        let mut keymaps = Keymaps::default();
        define(&mut keymaps, N, "ab", "x", true);
        define(&mut keymaps, ModeSet::MAP, "<C-a>", "<C-b>yy<Tab>", false);
        define(&mut keymaps, ModeSet::MAP_BANG, "<F2>", "foo bar", true);
        define(&mut keymaps, X, "<M-x>", "<Esc>", true);
        define(&mut keymaps, O, "<Space>q", "", true);
        define(&mut keymaps, I, "jk", "<Esc>", false);
        define(&mut keymaps, N, "Q", ":echo 1<CR>", true);
        define(&mut keymaps, N, "<C-Left>", "<S-Up>", false);
        define(&mut keymaps, ModeSet::MAP, "z\\", "y", true);
        define(&mut keymaps, ModeSet::MAP, "<Bar>", "|", true);
        define(&mut keymaps, N, "<lt>a", "<BS><C-h><Del>", true);
        define(&mut keymaps, N, "g", " h ", true);
        assert_eq!(
            listing(&keymaps, ModeSet::MAP),
            [
                "o  <Space>q      <Nop>",
                "n  <a            <BS><C-H><Del>",
                "n  Q             :echo 1<CR>",
                "n  ab            x",
                "n  g             <Space>h<Space>",
                "   z\\            y",
                "   |             |",
                "n  <C-Left>    * <S-Up>",
                "x  <M-x>         <Esc>",
                "   <C-A>       * <C-B>yy<Tab>",
            ]
        );
        assert_eq!(
            listing(&keymaps, ModeSet::MAP_BANG),
            ["!  <F2>          foo bar", "i  jk          * <Esc>"]
        );
    }

    /// Checked against Vim 9.1: redefining in some modes splits a mapping, and redefining in
    /// all of its modes keeps its place.
    #[test]
    fn redefinitions_split_and_replace_as_in_vim() {
        let mut keymaps = Keymaps::default();
        define(&mut keymaps, ModeSet::MAP, "a", "b", true);
        keymaps.unmap(N, &keys("a")).expect("mapped");
        define(&mut keymaps, ModeSet::MAP, "c", "d", true);
        define(&mut keymaps, ModeSet::MAP, "e", "f", true);
        define(&mut keymaps, ModeSet::MAP, "c", "D", true);
        define(&mut keymaps, N, "e", "F", true);
        assert_eq!(
            listing(&keymaps, ModeSet::MAP),
            [
                "ov a             b",
                "   c             D",
                "n  e             F",
                "ov e             f"
            ]
        );
        keymaps.clear(N);
        assert_eq!(
            listing(&keymaps, ModeSet::MAP),
            [
                "ov a             b",
                "ov c             D",
                "ov e             f"
            ]
        );
    }

    #[test]
    fn unmap_falls_back_to_the_right_hand_side() {
        let mut keymaps = Keymaps::default();
        define(&mut keymaps, ModeSet::MAP, "m", "ZZtop", true);
        assert_eq!(
            keymaps.unmap(ModeSet::MAP, &keys("zz")),
            Err(MapError::NoSuchMapping)
        );
        keymaps
            .unmap(ModeSet::MAP, &keys("ZZtop"))
            .expect("found by its right-hand side");
        assert!(keymaps.list(ModeSet::MAP, &[]).is_empty());
    }

    #[test]
    fn unique_refuses_a_mapped_left_hand_side() {
        let mut keymaps = Keymaps::default();
        define(&mut keymaps, O, "e", "f", true);
        let result = keymaps.define(MapDefinition {
            modes: ModeSet::MAP,
            lhs: keys("e"),
            rhs: MapRhs::Keys(keys("x")),
            remap: true,
            nowait: false,
            unique: true,
            origin: MapOrigin::Command,
        });
        assert_eq!(
            result.map_err(|e| e.to_string()),
            Err("E227: Mapping already exists for e".to_string())
        );
    }

    #[test]
    fn invalid_left_hand_sides_are_refused() {
        let mut keymaps = Keymaps::default();
        for lhs in [String::new(), "x".repeat(MAX_LHS + 1)] {
            let result = keymaps.define(MapDefinition {
                modes: N,
                lhs: keys(&lhs),
                rhs: MapRhs::Keys(Vec::new()),
                remap: true,
                nowait: false,
                unique: false,
                origin: MapOrigin::Command,
            });
            assert_eq!(result, Err(MapError::InvalidArgument));
        }
    }

    #[test]
    fn lookup_waits_for_longer_mappings_until_complete() {
        let mut keymaps = Keymaps::default();
        define(&mut keymaps, N, "a", "1", true);
        define(&mut keymaps, N, "abc", "2", true);
        define(&mut keymaps, N, "bd", "3", true);
        let lookup =
            |typed: &str, complete| match keymaps.lookup(MapMode::Normal, &keys(typed), complete) {
                MapLookup::None => "none".to_string(),
                MapLookup::Wait => "wait".to_string(),
                MapLookup::Match { len, mapping } => {
                    format!("{len}:{}", keys_listing_rhs(mapping))
                }
            };
        assert_eq!(lookup("a", false), "wait");
        assert_eq!(lookup("ab", false), "wait");
        assert_eq!(lookup("ab", true), "1:1");
        assert_eq!(lookup("abc", false), "3:2");
        assert_eq!(lookup("abx", false), "1:1");
        assert_eq!(lookup("b", false), "wait");
        assert_eq!(lookup("b", true), "none");
        assert_eq!(lookup("x", false), "none");
        assert_eq!(lookup("", false), "none");
        assert_eq!(keymaps.longest(MapMode::Normal), 3);
        assert!(keymaps.is_empty(MapMode::Insert));
    }

    fn keys_listing_rhs(mapping: &Mapping) -> String {
        match mapping.rhs() {
            MapRhs::Keys(keys) => keys_listing(keys, false),
            MapRhs::Action(action) => action.to_string(),
        }
    }

    #[test]
    fn nowait_mappings_do_not_wait() {
        let mut keymaps = Keymaps::default();
        define(&mut keymaps, N, "abc", "2", true);
        keymaps
            .define(MapDefinition {
                modes: N,
                lhs: keys("a"),
                rhs: MapRhs::Keys(keys("1")),
                remap: true,
                nowait: true,
                unique: false,
                origin: MapOrigin::Command,
            })
            .expect("valid");
        assert!(matches!(
            keymaps.lookup(MapMode::Normal, &keys("a"), false),
            MapLookup::Match { len: 1, .. }
        ));
    }

    #[test]
    fn keys_are_compared_simplified_when_nothing_tells_them_apart() {
        let mut keymaps = Keymaps::default();
        define(&mut keymaps, I, "<C-i>", "x", true);
        assert!(matches!(
            keymaps.lookup(MapMode::Insert, &[KeyInput::key(Key::Tab)], false),
            MapLookup::Match { len: 1, .. }
        ));
        let mut keymaps = Keymaps::default();
        define(&mut keymaps, I, "<Tab>", "x", true);
        // `<C-i>` from a terminal that tells it apart still finds the `<Tab>` mapping.
        assert!(matches!(
            keymaps.lookup(MapMode::Insert, &[KeyInput::ctrl('i')], false),
            MapLookup::Match { len: 1, .. }
        ));
    }

    fn rhs_of(found: MapLookup<'_>) -> String {
        match found {
            MapLookup::Match { mapping, .. } => match &mapping.rhs {
                MapRhs::Keys(keys) => crate::core::keymap::format_keys(keys),
                MapRhs::Action(action) => format!("{action:?}"),
            },
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn keys_told_apart_by_the_terminal_have_their_own_mappings() {
        let mut keymaps = Keymaps::default();
        define(&mut keymaps, N, "<C-i>", "a", true);
        define(&mut keymaps, N, "<Tab>", "b", true);
        define(&mut keymaps, N, "<C-m>x", "c", true);
        define(&mut keymaps, N, "<CR>", "d", true);
        let tab = KeyInput::key(Key::Tab);
        let enter = KeyInput::key(Key::Enter);
        let (ctrl_i, ctrl_m, x) = (
            KeyInput::ctrl('i'),
            KeyInput::ctrl('m'),
            KeyInput::char('x'),
        );
        assert_eq!(
            rhs_of(keymaps.lookup(MapMode::Normal, &[ctrl_i], false)),
            "a"
        );
        assert_eq!(rhs_of(keymaps.lookup(MapMode::Normal, &[tab], false)), "b");
        assert_eq!(
            rhs_of(keymaps.lookup(MapMode::Normal, &[ctrl_m, x], false)),
            "c"
        );
        assert_eq!(
            keymaps.lookup(MapMode::Normal, &[ctrl_m], false),
            MapLookup::Wait
        );
        // No `<C-m>` mapping but a longer one: once nothing more can follow, `<CR>`'s.
        assert_eq!(
            rhs_of(keymaps.lookup(MapMode::Normal, &[ctrl_m], true)),
            "d"
        );
        // `<CR>` waits, since `<C-m>x` is also `<CR>x` where keys are not told apart.
        assert_eq!(
            keymaps.lookup(MapMode::Normal, &[enter], false),
            MapLookup::Wait
        );
        assert_eq!(rhs_of(keymaps.lookup(MapMode::Normal, &[enter], true)), "d");
        // Removing one leaves the other.
        keymaps.unmap(N, &[tab]).expect("mapped");
        assert_eq!(
            rhs_of(keymaps.lookup(MapMode::Normal, &[ctrl_i], false)),
            "a"
        );
        assert_eq!(rhs_of(keymaps.lookup(MapMode::Normal, &[tab], false)), "a");
        keymaps.unmap(N, &[tab]).expect("`<C-i>` maps `<Tab>` too");
        assert_eq!(
            keymaps.lookup(MapMode::Normal, &[ctrl_i], false),
            MapLookup::None
        );
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "keys looked up are canonical")]
    fn lookup_requires_canonical_keys() {
        // Finding M-12: a literal tab would never match the `<Tab>` mapping it stands for.
        let mut keymaps = Keymaps::default();
        define(&mut keymaps, I, "<Tab>", "x", true);
        let _ = keymaps.lookup(MapMode::Insert, &[KeyInput::char('\t')], false);
    }

    #[test]
    fn config_mappings_are_removed_together() {
        let mut keymaps = Keymaps::default();
        define(&mut keymaps, N, "a", "b", true);
        keymaps
            .define(MapDefinition {
                modes: N,
                lhs: keys("c"),
                rhs: MapRhs::Action(NamedAction::ConfigReload),
                remap: false,
                nowait: false,
                unique: false,
                origin: MapOrigin::Config,
            })
            .expect("valid");
        assert_eq!(
            listing(&keymaps, N),
            [
                "n  a             b",
                "n  c           * <Action:config.reload>"
            ]
        );
        keymaps.remove_origin(MapOrigin::Config);
        assert_eq!(listing(&keymaps, N), ["n  a             b"]);
    }

    #[test]
    fn mode_letters_follow_vim() {
        let cases = [
            (ModeSet::MAP, " "),
            (ModeSet::MAP_BANG, "!"),
            (N, "n"),
            (ModeSet::VISUAL_SELECT, "v"),
            (X, "x"),
            (ModeSet::of(MapMode::Select), "s"),
            (N.union(O), "no"),
            (ModeSet::MAP.difference(X), "nos"),
            (I, "i"),
            (ModeSet::of(MapMode::CommandLine), "c"),
        ];
        for (modes, letters) in cases {
            assert_eq!(modes.to_string(), letters);
        }
    }
}
