//! Key mappings in the editor (`:help map.txt`, design §6.2): keys pass through the
//! [`Keymaps`](crate::core::keymap::Keymaps) before they are used, and the `:map` commands
//! define and list them.
//!
//! The queued keys are looked at without being taken. While they could still become a longer
//! mapping, the editor waits for more keys, for at most 'timeoutlen' milliseconds when
//! 'timeout' is set ([`MAPPING_TIMER`]); then the longest mapping they start with applies, or
//! the first key is used as it is. The keys of a mapping are queued in front of the others,
//! mapped again only if the mapping is recursive. Typed keys are recorded into a macro when
//! they are taken, whether a mapping takes them or not, so a macro holds the keys as typed.

use std::time::Duration;

use crate::core::edit::Mode;
use crate::core::event::{ConfigUpdate, Effect, TimerId};
use crate::core::ex::{ExError, MapAction, MapModes};
use crate::core::keymap::{
    KeyInput, MapDefinition, MapError, MapLookup, MapMode, MapOrigin, MapRhs, Mapping, ModeSet,
    NamedAction, NotationContext, format_keys, parse_map_keys,
};
use crate::core::options::OptionId;
use crate::core::picker::PickerSource;

use super::Editor;
use super::excmd::ExCall;
use super::repeat::{MAX_TYPEAHEAD, Next, Remap, Typed};
use super::setcmd::SetScope;

/// The timer that ends the wait for a longer mapping.
pub(super) const MAPPING_TIMER: TimerId = TimerId(3);

/// The special arguments of `:map` that come before the keys (`:help :map-arguments`).
const MAP_ARGUMENTS: &[&str] = &[
    "<buffer>",
    "<nowait>",
    "<silent>",
    "<special>",
    "<script>",
    "<expr>",
    "<unique>",
];

/// vied's default Normal-mode mappings, each `<Leader>` and the keys after it (design
/// Appendix A).
const DEFAULT_MAPPINGS: &[(&str, NamedAction)] = &[
    ("e", NamedAction::TreeToggle),
    ("E", NamedAction::TreeReveal),
    ("f", NamedAction::PickerFiles),
    ("b", NamedAction::PickerBuffers),
    ("r", NamedAction::PickerRecent),
    ("/", NamedAction::PickerGrep),
    (":", NamedAction::PickerCommands),
    ("hp", NamedAction::GitHunkPreview),
    ("hr", NamedAction::GitHunkReset),
    ("hb", NamedAction::GitBlame),
    ("hd", NamedAction::GitDiff),
    ("aa", NamedAction::AgentToggle),
    ("an", NamedAction::AgentNew),
    ("ac", NamedAction::AgentAdd),
];

/// vied's default Visual-mode mappings, as [`DEFAULT_MAPPINGS`].
const DEFAULT_VISUAL_MAPPINGS: &[(&str, NamedAction)] = &[("ac", NamedAction::AgentAdd)];

/// What the typeahead gives next, after mappings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Input {
    /// Nothing is queued.
    None,
    /// The queued keys may still become a longer mapping.
    Wait,
    /// A typed key.
    Typed(KeyInput),
    /// A key from a macro, a repeat, `:normal`, or a mapping, with its macro depth.
    Stuffed(KeyInput, u8),
    /// Pasted text.
    Paste(String),
    /// A mapping applied: its keys are queued, or its action has run.
    Mapped,
}

impl Editor {
    /// Takes the next key from the typeahead, or applies the mapping that the first queued
    /// keys trigger (Vim's `handle_mapping()`). `end_is_complete` says that no key follows the
    /// queued ones, as for `:normal`, so a mapping is decided without waiting.
    pub(super) fn next_input(&mut self, end_is_complete: bool) -> Input {
        let lsp = self
            .mapping_mode()
            .is_some_and(|mode| !self.lsp_keymaps.is_empty(mode))
            && self.has_language_server();
        if let Some(mode) = self.mapping_mode()
            && (lsp || !self.keymaps.is_empty(mode))
        {
            let longest = if lsp {
                self.keymaps
                    .longest(mode)
                    .max(self.lsp_keymaps.longest(mode))
            } else {
                self.keymaps.longest(mode)
            };
            let (keys, blocked) = self.typeahead.mappable_keys(longest);
            if let Some(&first) = keys.first()
                && self.maps_first_key(mode, first)
            {
                let timed_out = std::mem::take(&mut self.map_timed_out);
                let complete = blocked || timed_out || end_is_complete;
                match self.lookup_mapping(mode, &keys, complete, lsp) {
                    MapLookup::Wait => {
                        self.wait_for_mapping(keys.len());
                        return Input::Wait;
                    }
                    MapLookup::Match { len, mapping } => {
                        let mapping = mapping.clone();
                        self.apply_mapping(len, &mapping);
                        return Input::Mapped;
                    }
                    MapLookup::None => {}
                }
            }
        }
        self.end_mapping_wait();
        // A key is used: the count of mappings in a row starts again (Vim's `mapdepth`).
        self.map_depth = 0;
        // Keys no mapping took mean what they mean on a terminal without keyboard
        // enhancements: `<C-i>` is `<Tab>` (`:help map-keys-fails`).
        match self.typeahead.next() {
            None => Input::None,
            Some(Next::Typed(Typed::Key(key))) => Input::Typed(key.simplified()),
            Some(Next::Typed(Typed::Paste(text))) => Input::Paste(text),
            Some(Next::Stuffed(key, depth)) => Input::Stuffed(key.simplified(), depth),
        }
    }

    /// The mapping that `keys` trigger: with `lsp`, the LSP keys of a buffer with a language
    /// server (design G16) join the mappings. They replace vied's default mappings with the
    /// same keys, and a mapping of the user's with the same keys replaces them. As within
    /// one set of mappings, the longest that the keys start with applies, a longer one that
    /// could still follow is waited for, and a user's `<nowait>` mapping is not kept waiting
    /// by LSP keys.
    fn lookup_mapping(
        &self,
        mode: MapMode,
        keys: &[KeyInput],
        complete: bool,
        lsp: bool,
    ) -> MapLookup<'_> {
        let own = self.keymaps.lookup(mode, keys, complete);
        if !lsp {
            return own;
        }
        let server = self.lsp_keymaps.lookup(mode, keys, complete);
        let users = |mapping: &crate::core::keymap::Mapping| mapping.origin() != MapOrigin::Default;
        match (server, own) {
            (MapLookup::None, own) => own,
            (server, MapLookup::None) => server,
            (
                MapLookup::Match {
                    len: server_len,
                    mapping: server_mapping,
                },
                MapLookup::Match {
                    len: own_len,
                    mapping: own_mapping,
                },
            ) => {
                let own_wins =
                    own_len > server_len || (own_len == server_len && users(own_mapping));
                if own_wins {
                    MapLookup::Match {
                        len: own_len,
                        mapping: own_mapping,
                    }
                } else {
                    MapLookup::Match {
                        len: server_len,
                        mapping: server_mapping,
                    }
                }
            }
            (MapLookup::Wait, MapLookup::Match { len, mapping })
                if mapping.nowait() && users(mapping) =>
            {
                MapLookup::Match { len, mapping }
            }
            (
                MapLookup::Wait | MapLookup::Match { .. },
                MapLookup::Wait | MapLookup::Match { .. },
            ) => MapLookup::Wait,
        }
    }

    /// The mode whose mappings apply to the next key, or `None` where keys are never mapped:
    /// at a question, in the picker, and for a key that completes a command (the character
    /// after `f`, the register after `"` or `<C-r>`, a key after `<C-v>`).
    fn mapping_mode(&self) -> Option<MapMode> {
        if self.prompt.is_some() || self.confirm.is_some() || self.picker.is_some() {
            return None;
        }
        match self.mode {
            Mode::Normal | Mode::InsertNormal | Mode::Visual(_) => {
                if !self.parser.takes_mapped_key() {
                    None
                } else if matches!(self.mode, Mode::Visual(_)) {
                    Some(MapMode::Visual)
                } else if self.parser.operator_pending() {
                    Some(MapMode::Operator)
                } else {
                    Some(MapMode::Normal)
                }
            }
            Mode::Insert | Mode::Replace => Some(MapMode::Insert),
            Mode::CommandLine => self
                .command_line_maps_keys()
                .then_some(MapMode::CommandLine),
        }
    }

    /// Returns `true` if mappings may start with `key`: not with a `0` that continues a count
    /// (Vim's `no_zero_mapping`), a key the output view uses itself, or a key that `<C-x>`
    /// gives a meaning in Insert mode.
    fn maps_first_key(&self, mode: MapMode, key: KeyInput) -> bool {
        if self.output.is_some() && self.output_takes_key(key) {
            return false;
        }
        if mode == MapMode::Normal
            && (self.tree_takes_key(key) || self.list_takes_key(key) || self.agent_takes_key(key))
        {
            return false;
        }
        match mode {
            MapMode::Normal | MapMode::Visual | MapMode::Select | MapMode::Operator => {
                !(key == KeyInput::char('0') && self.parser.counting())
            }
            MapMode::Insert => self.insert_maps_key(key),
            MapMode::CommandLine => true,
        }
    }

    /// Takes the `len` keys of `mapping` from the typeahead and queues its keys in their place,
    /// or runs its action. More than 'maxmapdepth' mappings in a row without a key being used
    /// is an error (Vim's E223), which drops the queued keys.
    fn apply_mapping(&mut self, len: usize, mapping: &Mapping) {
        let mut typed = Vec::new();
        let mut depth = 0;
        for i in 0..len {
            match self.typeahead.next() {
                Some(Next::Typed(Typed::Key(key))) => typed.push(key),
                Some(Next::Stuffed(_, d)) if i == 0 => depth = d,
                _ => {}
            }
        }
        if typed.is_empty() {
            self.typeahead.depth = depth;
            self.key_typed = false;
        } else {
            self.use_typed_keys(&typed);
        }
        self.end_mapping_wait();
        self.map_depth = self.map_depth.saturating_add(1);
        let limit = self
            .options
            .number(OptionId::MaxMapDepth, self.option_context());
        if i64::try_from(self.map_depth).unwrap_or(i64::MAX) >= limit {
            self.map_depth = 0;
            self.typeahead.clear_stuffed();
            self.error("E223: Recursive mapping");
            return;
        }
        match mapping.rhs() {
            MapRhs::Keys(keys) => {
                if keys.len().saturating_add(self.typeahead.stuffed_len()) > MAX_TYPEAHEAD {
                    self.typeahead.clear_stuffed();
                    self.error("E223: Recursive mapping");
                    return;
                }
                // The first key of a recursive mapping whose keys start with its own is not
                // mapped again (`:help recursive_mapping`).
                let remap = if !mapping.remap() {
                    Remap::No
                } else if keys.starts_with(mapping.lhs()) {
                    Remap::SkipFirst
                } else {
                    Remap::Yes
                };
                self.typeahead.stuff_front(keys, depth, remap);
            }
            MapRhs::Action(action) => {
                // An action is a command of its own: a partly typed command is dropped.
                self.parser.reset();
                self.run_named_action(*action);
                // Typed with `<C-o>`, it is that command; a picker it opened ends it when it
                // closes.
                if self.mode == Mode::InsertNormal
                    && self.picker.is_none()
                    && self.clipboard_wait.is_none()
                {
                    self.resume_insert();
                }
            }
        }
    }

    /// Waits for more keys while `keys` queued keys start a longer mapping; the timer is set
    /// again only when a key was added.
    fn wait_for_mapping(&mut self, keys: usize) {
        if self.map_wait == Some(keys) {
            return;
        }
        self.map_wait = Some(keys);
        self.redraw = true;
        let context = self.option_context();
        if self.options.flag(OptionId::Timeout, context) {
            let ms = u64::try_from(self.options.number(OptionId::TimeoutLen, context)).unwrap_or(0);
            self.effects.push(Effect::SetTimer {
                id: MAPPING_TIMER,
                after: Duration::from_millis(ms),
            });
        } else {
            self.effects.push(Effect::CancelTimer { id: MAPPING_TIMER });
        }
    }

    /// Stops waiting for a longer mapping.
    fn end_mapping_wait(&mut self) {
        self.map_timed_out = false;
        if self.map_wait.take().is_some() {
            self.effects.push(Effect::CancelTimer { id: MAPPING_TIMER });
            self.redraw = true;
        }
    }

    /// 'timeoutlen' passed with no key: the keys that wait are decided as they are.
    pub(super) fn mapping_timed_out(&mut self) {
        if self.map_wait.take().is_some() {
            self.map_timed_out = true;
            self.run_typeahead();
        }
    }

    /// `<C-c>` typed while keys wait for a longer mapping drops them (Vim's vgetorpeek()
    /// flushes the typeahead on an interrupt).
    pub(super) fn interrupt_mapping_wait(&mut self) {
        if self.map_wait.is_some() {
            self.typeahead.clear();
            self.end_mapping_wait();
        }
    }

    /// Returns `true` while queued keys wait for a longer mapping.
    pub(super) fn waits_for_mapping(&self) -> bool {
        self.map_wait.is_some()
    }

    /// The keys that wait for a longer mapping, for `showcmd`.
    pub(super) fn mapping_wait_keys(&self) -> Option<String> {
        let keys = self.map_wait?;
        Some(format_keys(&self.typeahead.front_keys(keys)))
    }

    /// Runs a mapping's named action.
    pub(super) fn run_named_action(&mut self, action: NamedAction) {
        match action {
            NamedAction::ConfigEdit => self.config_edit(false),
            NamedAction::ConfigReload => self.config_reload(),
            NamedAction::TreeToggle => self.tree_toggle(),
            NamedAction::TreeReveal => self.tree_reveal(),
            NamedAction::PickerFiles => self.open_picker(PickerSource::Files),
            NamedAction::PickerBuffers => self.open_picker(PickerSource::Buffers),
            NamedAction::PickerRecent => self.open_picker(PickerSource::Recent),
            NamedAction::PickerGrep => self.open_picker(PickerSource::Grep),
            NamedAction::PickerCommands => self.open_picker(PickerSource::Commands),
            NamedAction::PickerHelp => self.open_picker(PickerSource::Help),
            NamedAction::PickerSymbols => self.open_picker(PickerSource::Symbols),
            NamedAction::LspHover => self.lsp_hover(),
            NamedAction::LspDefinition => self.lsp_goto(super::lsp_features::GotoKind::Definition),
            NamedAction::LspDeclaration => {
                self.lsp_goto(super::lsp_features::GotoKind::Declaration);
            }
            NamedAction::LspTypeDefinition => {
                self.lsp_goto(super::lsp_features::GotoKind::TypeDefinition);
            }
            NamedAction::LspImplementation => {
                self.lsp_goto(super::lsp_features::GotoKind::Implementation);
            }
            NamedAction::LspReferences => self.lsp_references(),
            NamedAction::LspRename => self.lsp_rename_prompt(),
            NamedAction::LspCodeAction => {
                let range = self.visual.as_ref().map(|v| {
                    let cursor = self.window.cursor().line;
                    (v.anchor.line.min(cursor), v.anchor.line.max(cursor))
                });
                if range.is_some() {
                    self.exit_visual();
                }
                self.lsp_code_actions(range);
            }
            NamedAction::LspDocumentSymbols => self.lsp_document_symbols(),
            NamedAction::LspSignatureHelp => self.lsp_signature_help(),
            NamedAction::LspFormat => {
                self.lsp_format_buffer(None);
            }
            NamedAction::DiagnosticNext => self.diagnostic_jump(true),
            NamedAction::DiagnosticPrevious => self.diagnostic_jump(false),
            NamedAction::DiagnosticShow => self.diagnostic_detail(),
            NamedAction::GitHunkPreview => self.ex_git("hunk preview"),
            NamedAction::GitHunkReset => self.ex_git("hunk reset"),
            NamedAction::GitBlame => self.ex_git("blame"),
            NamedAction::GitDiff => self.ex_git("diff"),
            NamedAction::AgentToggle => self.ex_agent("toggle", None),
            NamedAction::AgentNew => self.ex_agent("new", None),
            NamedAction::AgentAdd => {
                // From Visual mode, the selected lines, as `:'<,'>Agent add`.
                let range = self.visual.as_ref().map(|v| {
                    let cursor = self.window.cursor().line;
                    (v.anchor.line.min(cursor), v.anchor.line.max(cursor))
                });
                if range.is_some() {
                    self.exit_visual();
                }
                self.ex_agent("add", range);
            }
            NamedAction::AgentSend => self.ex_agent("send", None),
            NamedAction::AgentCancel => self.ex_agent("cancel", None),
            NamedAction::AgentReview => self.ex_agent("review", None),
        }
    }

    /// Defines vied's default mappings (design Appendix A) with the current leader, in place
    /// of the ones defined before. Keys that another mapping uses keep it.
    pub(super) fn define_default_mappings(&mut self) {
        self.keymaps.remove_origin(MapOrigin::Default);
        let lists = [
            (ModeSet::of(MapMode::Normal), DEFAULT_MAPPINGS),
            (ModeSet::of(MapMode::Visual), DEFAULT_VISUAL_MAPPINGS),
        ];
        for (modes, list) in lists {
            for &(keys, action) in list {
                let lhs: Vec<KeyInput> = std::iter::once(self.leader)
                    .chain(keys.chars().map(KeyInput::char))
                    .map(KeyInput::canonical)
                    .collect();
                let taken = self
                    .keymaps
                    .list(modes, &lhs)
                    .iter()
                    .any(|m| m.lhs() == lhs.as_slice());
                if taken {
                    continue;
                }
                let _ = self.keymaps.define(MapDefinition {
                    modes,
                    lhs,
                    rhs: MapRhs::Action(action),
                    remap: false,
                    nowait: false,
                    unique: false,
                    origin: MapOrigin::Default,
                });
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // The configuration.
    // ---------------------------------------------------------------------------------------

    /// Defines the mappings of the configuration, at startup.
    pub(super) fn define_config_mappings(&mut self, mappings: Vec<MapDefinition>) {
        for definition in mappings {
            // The configuration checked each entry; a mapping it gives is valid.
            let _ = self.keymaps.define(definition);
        }
    }

    /// Applies the configuration read again for `:Config reload`: its options as `:set` sets
    /// them, its leader, and its mappings in place of the ones it gave before; then reports
    /// its errors.
    pub(super) fn config_loaded(&mut self, update: ConfigUpdate) {
        for (id, value) in update.options {
            self.store_option(id, value, SetScope::Both);
        }
        self.leader = update.leader;
        self.keymaps.remove_origin(MapOrigin::Config);
        self.define_default_mappings();
        self.define_config_mappings(update.mappings);
        let mut errors = update.errors;
        errors.extend(self.presentation_loaded(update.presentation));
        self.quickfix_config = update.quickfix;
        // Language servers waited for the project configuration; it is read now.
        self.trust.project_pending = false;
        let lsp_changed = self.lsp.config != update.lsp;
        self.lsp.config = update.lsp;
        // Running sessions keep the configuration they started with.
        self.agents.config = update.agents;
        if lsp_changed {
            self.lsp_reconfigured();
        }
        if errors.is_empty() {
            self.info("Configuration reloaded");
        } else {
            self.report_errors(&errors);
        }
        self.redraw = true;
    }

    // ---------------------------------------------------------------------------------------
    // `:map` and its relatives.
    // ---------------------------------------------------------------------------------------

    /// `:map`, `:noremap`, `:unmap`, `:mapclear`, and their forms for each mode
    /// (`:help map-commands`).
    pub(super) fn ex_map(&mut self, call: &ExCall, action: MapAction, family: MapModes) {
        let modes = map_modes(family, call.command.bang);
        if let Err(error) = self.map_command(&call.command.args, action, modes) {
            self.ex_error(&error);
        }
    }

    fn map_command(
        &mut self,
        args: &str,
        action: MapAction,
        modes: ModeSet,
    ) -> Result<(), ExError> {
        let mut args = args.trim_start_matches(is_blank);
        let mut nowait = false;
        let mut unique = false;
        while let Some((argument, rest)) = MAP_ARGUMENTS
            .iter()
            .find_map(|a| args.strip_prefix(a).map(|rest| (*a, rest)))
        {
            match argument {
                "<nowait>" => nowait = true,
                "<unique>" => unique = true,
                // Commands are never echoed while a mapping runs, and key notation is always
                // recognized.
                "<silent>" | "<special>" => {}
                _ => {
                    return Err(MapError::Unsupported {
                        argument: argument.to_string(),
                    }
                    .into());
                }
            }
            args = rest.trim_start_matches(is_blank);
        }
        if action == MapAction::Clear {
            if args.is_empty() {
                self.keymaps.clear(modes);
                return Ok(());
            }
            return Err(ExError::InvalidArgument);
        }
        let unmap = action == MapAction::Unmap;
        let (lhs, rhs) = split_map_arguments(args, unmap);
        let context = NotationContext {
            leader: self.leader,
        };
        if lhs.is_empty() {
            if unmap {
                return Err(ExError::InvalidArgument);
            }
            self.list_mappings(modes, &[]);
            return Ok(());
        }
        let lhs = parse_map_keys(lhs, context, true);
        if unmap {
            self.keymaps.unmap(modes, &lhs)?;
            return Ok(());
        }
        if rhs.is_empty() {
            self.list_mappings(modes, &lhs);
            return Ok(());
        }
        let rhs = if rhs.eq_ignore_ascii_case("<Nop>") {
            Vec::new()
        } else {
            parse_map_keys(rhs, context, false)
        };
        self.keymaps.define(MapDefinition {
            modes,
            lhs,
            rhs: MapRhs::Keys(rhs),
            remap: action == MapAction::Map,
            nowait,
            unique,
            origin: MapOrigin::Command,
        })?;
        Ok(())
    }

    /// Lists the mappings in `modes` that start with `prefix` (`:help map-listing`).
    fn list_mappings(&mut self, modes: ModeSet, prefix: &[KeyInput]) {
        let lines: Vec<String> = self
            .keymaps
            .list(modes, prefix)
            .iter()
            .map(|m| m.listing())
            .collect();
        if lines.is_empty() {
            self.info("No mapping found");
        } else {
            self.show_output(lines);
        }
    }
}

/// The modes a mapping command applies to; `!` gives `:map!` and its relatives Insert and
/// Command-line modes.
fn map_modes(family: MapModes, bang: bool) -> ModeSet {
    match family {
        MapModes::NormalVisualOperator if bang => ModeSet::MAP_BANG,
        MapModes::NormalVisualOperator => ModeSet::MAP,
        MapModes::Normal => ModeSet::of(MapMode::Normal),
        MapModes::VisualSelect => ModeSet::VISUAL_SELECT,
        MapModes::Visual => ModeSet::of(MapMode::Visual),
        MapModes::Select => ModeSet::of(MapMode::Select),
        MapModes::Operator => ModeSet::of(MapMode::Operator),
        MapModes::Insert => ModeSet::of(MapMode::Insert),
        MapModes::CommandLine => ModeSet::of(MapMode::CommandLine),
    }
}

/// Splits the arguments of a mapping command into the keys and what they map to: the keys end
/// at the first blank that `CTRL-V` does not quote, and the rest after blanks, trailing blanks
/// included, is the right-hand side (`:help map-trailing-white`). For `:unmap`, every
/// character is part of the keys.
fn split_map_arguments(args: &str, unmap: bool) -> (&str, &str) {
    let mut end = args.len();
    let mut chars = args.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\u{16}' {
            chars.next();
        } else if !unmap && is_blank(c) {
            end = i;
            break;
        }
    }
    let lhs = args.get(..end).unwrap_or(args);
    let rhs = args.get(end..).unwrap_or("").trim_start_matches(is_blank);
    (lhs, rhs)
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::tests::{editor_with, editor_with_config, keys, message_text, printed};
    use super::*;
    use crate::core::event::{Event, ServiceMessage, TerminalEvent};
    use crate::core::keymap::parse_keys;
    use crate::core::location::EnvPath;
    use crate::core::options::OptionValue;

    fn contents(editor: &Editor) -> String {
        editor
            .current_buffer()
            .map(|b| b.text().contents())
            .unwrap_or_default()
    }

    fn mapping_timer(effects: &[Effect]) -> Option<Duration> {
        effects.iter().find_map(|effect| match effect {
            Effect::SetTimer { id, after } if *id == MAPPING_TIMER => Some(*after),
            _ => None,
        })
    }

    fn typed(editor: &mut Editor, key: KeyInput) {
        let _ = editor.handle(Event::Terminal(TerminalEvent::Key(key)));
    }

    #[test]
    fn keys_the_terminal_tells_apart_mean_the_same_unless_mapped_apart() {
        let (mut editor, _) = editor_with("one\ntwo\nthree", 40, 10);
        // Unmapped, `<C-m>` is `<CR>`.
        typed(&mut editor, KeyInput::ctrl('m'));
        assert_eq!(editor.window().cursor().line.get(), 1);
        keys(
            &mut editor,
            ":nnoremap <lt>C-m> gg<CR>:nnoremap <lt>CR> G<CR>",
        );
        typed(&mut editor, KeyInput::key(crate::core::keymap::Key::Enter));
        assert_eq!(editor.window().cursor().line.get(), 2);
        typed(&mut editor, KeyInput::ctrl('m'));
        assert_eq!(editor.window().cursor().line.get(), 0);
        // In Insert mode `<C-i>` inserts a tab, as `<Tab>` does.
        keys(&mut editor, "i");
        typed(&mut editor, KeyInput::ctrl('i'));
        keys(&mut editor, "<Esc>");
        assert_eq!(contents(&editor).lines().next(), Some("\tone"));
    }

    #[test]
    fn an_ambiguous_prefix_waits_for_timeoutlen_then_applies_the_shorter_mapping() {
        let (mut editor, _) = editor_with("abc def", 40, 10);
        keys(&mut editor, ":nnoremap , x<CR>:nnoremap ,w dw<CR>");
        let effects = keys(&mut editor, ",");
        assert_eq!(mapping_timer(&effects), Some(Duration::from_millis(1_000)));
        assert_eq!(contents(&editor), "abc def");
        assert_eq!(editor.pending_keys(), ",");
        let _ = editor.handle(Event::Timer(MAPPING_TIMER));
        assert_eq!(contents(&editor), "bc def");
        assert_eq!(editor.pending_keys(), "");
        // A timer that fires after the keys were decided changes nothing.
        let _ = editor.handle(Event::Timer(MAPPING_TIMER));
        assert_eq!(contents(&editor), "bc def");
    }

    #[test]
    fn each_key_that_keeps_the_wait_going_sets_the_timer_again() {
        let (mut editor, _) = editor_with("abc def", 40, 10);
        keys(&mut editor, ":nnoremap ,ab x<CR>:set timeoutlen=300<CR>");
        let effects = keys(&mut editor, ",");
        assert_eq!(mapping_timer(&effects), Some(Duration::from_millis(300)));
        let effects = keys(&mut editor, "a");
        assert_eq!(mapping_timer(&effects), Some(Duration::from_millis(300)));
        let effects = keys(&mut editor, "b");
        assert_eq!(mapping_timer(&effects), None);
        assert!(effects.contains(&Effect::CancelTimer { id: MAPPING_TIMER }));
        assert_eq!(contents(&editor), "bc def");
    }

    #[test]
    fn with_notimeout_the_wait_lasts_until_a_key_decides() {
        let (mut editor, _) = editor_with("abc def", 40, 10);
        keys(
            &mut editor,
            ":nnoremap , x<CR>:nnoremap ,w dw<CR>:set notimeout<CR>",
        );
        let effects = keys(&mut editor, ",");
        assert_eq!(mapping_timer(&effects), None);
        assert!(effects.contains(&Effect::CancelTimer { id: MAPPING_TIMER }));
        keys(&mut editor, "l");
        assert_eq!(contents(&editor), "bc def");
        assert_eq!(editor.window().cursor().col.get(), 1);
    }

    #[test]
    fn a_paste_decides_a_waiting_mapping_first() {
        let (mut editor, _) = editor_with("abc", 40, 10);
        keys(&mut editor, ":inoremap jk <lt>Esc><CR>i");
        keys(&mut editor, "j");
        assert_eq!(contents(&editor), "abc");
        let _ = editor.handle(Event::Terminal(TerminalEvent::Paste("XY".into())));
        assert_eq!(contents(&editor), "jXYabc");
    }

    #[test]
    fn mappings_list_in_vims_format() {
        let (mut editor, _) = editor_with("abc", 40, 10);
        keys(
            &mut editor,
            ":nnoremap <lt>C-k> x<CR>:map Q dd<CR>:imap jk <lt>Esc><CR>",
        );
        assert_eq!(
            printed(&mut editor, "map"),
            [
                "   Q             dd",
                "x  \\ac         * <Action:agent.add>",
                "n  \\ac         * <Action:agent.add>",
                "n  \\an         * <Action:agent.new>",
                "n  \\aa         * <Action:agent.toggle>",
                "n  \\hd         * <Action:git.diff>",
                "n  \\hb         * <Action:git.blame>",
                "n  \\hr         * <Action:git.hunk_reset>",
                "n  \\hp         * <Action:git.hunk_preview>",
                "n  \\:          * <Action:picker.commands>",
                "n  \\/          * <Action:picker.grep>",
                "n  \\r          * <Action:picker.recent>",
                "n  \\b          * <Action:picker.buffers>",
                "n  \\f          * <Action:picker.files>",
                "n  \\E          * <Action:tree.reveal>",
                "n  \\e          * <Action:tree.toggle>",
                "n  <C-K>       * x"
            ]
            .map(String::from)
            .to_vec()
        );
        assert_eq!(printed(&mut editor, "map!"), ["i  jk            <Esc>"]);
        assert_eq!(printed(&mut editor, "nmap Q"), ["   Q             dd"]);
        assert_eq!(printed(&mut editor, "omap"), ["   Q             dd"]);
        assert_eq!(printed(&mut editor, "cmap"), ["No mapping found"]);
    }

    #[test]
    fn unsupported_and_invalid_arguments_are_errors() {
        let (mut editor, _) = editor_with("abc", 40, 10);
        assert_eq!(
            printed(&mut editor, "nmap <lt>buffer> a b"),
            ["vied: <buffer> is not supported in mappings"]
        );
        assert_eq!(
            printed(&mut editor, "mapclear x"),
            ["E474: Invalid argument"]
        );
        assert_eq!(printed(&mut editor, "unmap"), ["E474: Invalid argument"]);
        let long = "x".repeat(crate::core::keymap::MAX_LHS + 1);
        assert_eq!(
            printed(&mut editor, &format!("nmap {long} y")),
            ["E474: Invalid argument"]
        );
    }

    #[test]
    fn keys_after_ctrl_x_are_not_mapped_in_insert_mode() {
        let (mut editor, _) = editor_with("abc", 40, 10);
        keys(&mut editor, ":inoremap <lt>C-e> X<CR>A <C-x><C-e>");
        assert!(!contents(&editor).contains('X'), "{}", contents(&editor));
        keys(&mut editor, "<C-e><Esc>");
        assert_eq!(contents(&editor), "abc X");
    }

    #[test]
    fn keys_the_output_view_uses_are_not_mapped() {
        let (mut editor, _) = editor_with("abc", 40, 10);
        keys(&mut editor, ":nnoremap q x<CR>:nnoremap ; x<CR>:map<CR>");
        assert!(editor.output().is_some());
        keys(&mut editor, "q");
        assert!(editor.output().is_none());
        assert_eq!(contents(&editor), "abc");
        keys(&mut editor, ":map<CR>;");
        assert!(editor.output().is_none());
        assert_eq!(contents(&editor), "bc");
    }

    fn config_definition(lhs: &str, rhs: MapRhs) -> MapDefinition {
        MapDefinition {
            modes: ModeSet::of(MapMode::Normal),
            lhs: parse_keys(lhs, NotationContext::default()).expect("valid"),
            rhs,
            remap: false,
            nowait: false,
            unique: false,
            origin: MapOrigin::Config,
        }
    }

    #[test]
    fn config_mappings_apply_from_startup_and_reload_replaces_them() {
        let config = super::super::EditorConfig {
            config_file: Some(EnvPath::new("/home/u/.config/vied/config.toml").expect("path")),
            mappings: vec![
                config_definition(
                    "Q",
                    MapRhs::Keys(parse_keys("x", NotationContext::default()).expect("valid")),
                ),
                config_definition("<C-p>", MapRhs::Action(NamedAction::ConfigReload)),
            ],
            ..super::super::EditorConfig::default()
        };
        let (mut editor, _) = editor_with_config("abcd", config);
        keys(&mut editor, ":nnoremap X dd<CR>Q");
        assert_eq!(contents(&editor), "bcd");
        let effects = keys(&mut editor, "<C-p>");
        let Some(Effect::LoadConfig { path, .. }) = effects
            .iter()
            .find(|e| matches!(e, Effect::LoadConfig { .. }))
            .cloned()
        else {
            panic!("the action asks for the configuration: {effects:?}");
        };
        assert_eq!(path.to_string(), "/home/u/.config/vied/config.toml");
        let update = ConfigUpdate {
            options: vec![(OptionId::Number, OptionValue::Bool(true))],
            leader: KeyInput::char(' '),
            mappings: vec![config_definition(
                "<Space>l",
                MapRhs::Keys(parse_keys("~", NotationContext::default()).expect("valid")),
            )],
            presentation: Default::default(),
            quickfix: Default::default(),
            lsp: crate::core::lsp::config::LspConfig::default(),
            agents: Default::default(),
            errors: Vec::new(),
        };
        let _ = editor.handle(Event::Service(ServiceMessage::ConfigLoaded(Box::new(
            update,
        ))));
        assert_eq!(message_text(&editor), "Configuration reloaded");
        assert!(
            editor
                .options()
                .flag(OptionId::Number, editor.option_context())
        );
        assert_eq!(editor.leader(), KeyInput::char(' '));
        // `Q` came from the old configuration; `X` from a command stays; the default
        // mappings follow the new leader.
        assert_eq!(
            printed(&mut editor, "nmap"),
            [
                "n  <Space>l    * ~",
                "n  <Space>ac   * <Action:agent.add>",
                "n  <Space>an   * <Action:agent.new>",
                "n  <Space>aa   * <Action:agent.toggle>",
                "n  <Space>hd   * <Action:git.diff>",
                "n  <Space>hb   * <Action:git.blame>",
                "n  <Space>hr   * <Action:git.hunk_reset>",
                "n  <Space>hp   * <Action:git.hunk_preview>",
                "n  <Space>:    * <Action:picker.commands>",
                "n  <Space>/    * <Action:picker.grep>",
                "n  <Space>r    * <Action:picker.recent>",
                "n  <Space>b    * <Action:picker.buffers>",
                "n  <Space>f    * <Action:picker.files>",
                "n  <Space>E    * <Action:tree.reveal>",
                "n  <Space>e    * <Action:tree.toggle>",
                "n  X           * dd"
            ]
            .map(String::from)
            .to_vec()
        );
        keys(&mut editor, "<Space>l");
        assert_eq!(contents(&editor), "Bcd");
    }

    #[test]
    fn reload_reports_the_errors_of_the_configuration() {
        let config = super::super::EditorConfig {
            config_file: Some(EnvPath::new("/c.toml").expect("path")),
            ..super::super::EditorConfig::default()
        };
        let (mut editor, _) = editor_with_config("abc", config);
        let effects = keys(&mut editor, ":Config reload<CR>");
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::LoadConfig { .. }))
        );
        let update = ConfigUpdate {
            options: Vec::new(),
            leader: KeyInput::char('\\'),
            mappings: Vec::new(),
            presentation: Default::default(),
            quickfix: Default::default(),
            lsp: crate::core::lsp::config::LspConfig::default(),
            agents: Default::default(),
            errors: vec!["c:1:1: one".into(), "c:2:1: two".into()],
        };
        let _ = editor.handle(Event::Service(ServiceMessage::ConfigLoaded(Box::new(
            update,
        ))));
        assert_eq!(
            message_text(&editor),
            "c:1:1: one (and 1 more; see the log)"
        );
    }

    #[test]
    fn reload_without_a_configuration_file_is_an_error() {
        let (mut editor, _) = editor_with("abc", 40, 10);
        let effects = keys(&mut editor, ":Config reload<CR>");
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::LoadConfig { .. }))
        );
        assert_eq!(
            message_text(&editor),
            "vied: the configuration file is not known"
        );
    }

    #[test]
    fn mappings_of_the_user_replace_the_default_leader_mappings() {
        let config = super::super::EditorConfig {
            mappings: vec![config_definition(
                "\\f",
                MapRhs::Keys(parse_keys("x", NotationContext::default()).expect("valid")),
            )],
            ..super::super::EditorConfig::default()
        };
        let (mut editor, _) = editor_with_config("abcd", config);
        keys(&mut editor, "\\f");
        assert_eq!(contents(&editor), "bcd", "the configuration's \\f deletes");
        assert!(editor.picker().is_none(), "the default \\f opens no picker");
        keys(&mut editor, ":nnoremap \\b ~<CR>\\b");
        assert_eq!(
            contents(&editor),
            "Bcd",
            "a :map of \\b replaces the default"
        );
        assert!(editor.picker().is_none());
        keys(&mut editor, ":nunmap \\b<CR>\\b");
        assert!(
            editor.picker().is_none(),
            "an unmapped default stays unmapped"
        );
        keys(&mut editor, "\\r");
        assert!(editor.picker().is_some(), "the other defaults remain");
    }

    #[test]
    fn ctrl_c_drops_the_keys_that_wait_for_a_mapping() {
        let (mut editor, _) = editor_with("abc", 40, 10);
        keys(&mut editor, ":inoremap jk <lt>Esc><CR>ij<C-c>");
        assert_eq!(contents(&editor), "abc");
        assert_eq!(editor.mode(), Mode::Normal);
    }
}
