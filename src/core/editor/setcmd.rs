//! `:set`, `:setlocal`, and `:setglobal` (`:help :set`, `:help local-options`).
//!
//! `:set` on a buffer-local or window-local option sets both the local value and the global
//! value that new buffers and windows start with; on a global option with a local value
//! (`:help global-local`) it sets the global value and removes the local one. `:setlocal`
//! sets only local values (a global option has none, so its global value is set), and
//! `:setglobal` only global ones.

use crate::core::ex::ExError;
use crate::core::layout::Direction;
use crate::core::options::set::{
    SetAction, SetArgument, SetError, apply_operation, parse_set_argument, show_value,
};
use crate::core::options::{LocalOptions, OptionId, OptionKind, OptionScope, OptionValue};

use super::Editor;
use super::excmd::ExCall;

/// Which values a `:set` command reads and changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SetScope {
    /// `:set`.
    Both,
    /// `:setlocal`.
    Local,
    /// `:setglobal`.
    Global,
}

/// Vim's column width and gap in option listings (`showoptions()`).
const COLUMN: usize = 20;
const GAP: usize = 3;

impl Editor {
    /// Runs `:set`, `:setlocal`, or `:setglobal` with the arguments of `call`.
    pub(super) fn ex_set(&mut self, call: &ExCall, scope: SetScope) {
        let mut rest = call.command.args.as_str();
        if rest.trim().is_empty() {
            let lines = self.option_listing(scope, false);
            self.show_output(lines);
            return;
        }
        let mut shown = Vec::new();
        loop {
            match parse_set_argument(rest) {
                Ok(None) => break,
                Ok(Some((argument, typed, after))) => {
                    rest = after;
                    match self.set_argument(&argument, typed, scope) {
                        Ok(lines) => shown.extend(lines),
                        Err(error) => {
                            self.show_output(shown);
                            self.ex_error(&ExError::Set(error));
                            return;
                        }
                    }
                }
                Err(error) => {
                    self.show_output(shown);
                    self.ex_error(&ExError::Set(error));
                    return;
                }
            }
        }
        self.show_output(shown);
    }

    /// Carries out one argument; returns the lines it shows.
    fn set_argument(
        &mut self,
        argument: &SetArgument,
        typed: &str,
        scope: SetScope,
    ) -> Result<Vec<String>, SetError> {
        let (id, action) = match argument {
            SetArgument::All => return Ok(self.option_listing(scope, true)),
            SetArgument::AllDefault => {
                for id in OptionId::ALL {
                    self.store_option(*id, id.def().default_value(), scope);
                }
                return Ok(Vec::new());
            }
            SetArgument::Option { id, action } => (*id, action),
        };
        let current = self.option_value(id, scope);
        let value = match action {
            SetAction::Show => return Ok(vec![show_value(id, &current)]),
            SetAction::On => OptionValue::Bool(true),
            SetAction::Off => OptionValue::Bool(false),
            SetAction::Toggle => OptionValue::Bool(current != OptionValue::Bool(true)),
            SetAction::Default => id.def().default_value(),
            SetAction::FromGlobal => {
                self.option_from_global(id, scope);
                return Ok(Vec::new());
            }
            SetAction::Value { operation, value } => {
                apply_operation(id, &current, *operation, value, typed)?
            }
        };
        self.store_option(id, value, scope);
        Ok(Vec::new())
    }

    /// The value `:set` reads: the global one for `:setglobal`, else the one in effect.
    fn option_value(&self, id: OptionId, scope: SetScope) -> OptionValue {
        match scope {
            SetScope::Global => self.options.get(id, Default::default()),
            SetScope::Both | SetScope::Local => self.options.get(id, self.option_context()),
        }
    }

    /// The local values of the window's buffer or of the window, whichever `id` lives in.
    fn local_options_mut(&mut self, id: OptionId) -> Option<&mut LocalOptions> {
        match id.def().scope() {
            OptionScope::Global => None,
            OptionScope::Buffer | OptionScope::GlobalBuffer => self
                .buffers
                .get_mut(self.window.buffer())
                .map(|b| b.options_mut()),
            OptionScope::Window | OptionScope::GlobalWindow => Some(self.window.options_mut()),
        }
    }

    /// Stores a value already validated, in the places `scope` says.
    pub(super) fn store_option(&mut self, id: OptionId, value: OptionValue, scope: SetScope) {
        let def = id.def();
        let global_local = matches!(
            def.scope(),
            OptionScope::GlobalBuffer | OptionScope::GlobalWindow
        );
        // 'filetype' has no global value (Vim's `P_NOGLOB`): it belongs to the buffer alone,
        // so that a new buffer never takes the type of another.
        let set_global = match scope {
            _ if id == OptionId::FileType => false,
            SetScope::Global | SetScope::Both => true,
            SetScope::Local => def.scope() == OptionScope::Global,
        };
        if scope == SetScope::Global {
            self.pin_local_values(id);
        }
        if set_global {
            let _ = self.options.set_global(id, value.clone());
        }
        let string = matches!(
            def.kind(),
            OptionKind::String | OptionKind::StringList | OptionKind::FlagList
        );
        match scope {
            // A global-local string option uses the global value again; a number or boolean
            // with a local value gets the new value in both (Vim's `set_num_option()`).
            SetScope::Both if global_local => {
                if let Some(local) = self.local_options_mut(id) {
                    if string || local.get(id).is_none() {
                        local.remove(id);
                    } else {
                        let _ = local.set(id, value);
                    }
                }
            }
            SetScope::Both | SetScope::Local => {
                if let Some(local) = self.local_options_mut(id) {
                    let _ = local.set(id, value);
                }
            }
            SetScope::Global => {}
        }
        self.option_changed(id);
    }

    /// Before `:setglobal` changes a buffer-local or window-local option, every buffer or
    /// window that uses the global value keeps it as its own: in Vim each has its own copy,
    /// and the global value only seeds new ones.
    fn pin_local_values(&mut self, id: OptionId) {
        let global = self.options.get(id, Default::default());
        match id.def().scope() {
            OptionScope::Buffer => {
                for buf in self.buffers.values_mut() {
                    if buf.options().get(id).is_none() {
                        let _ = buf.options_mut().set(id, global.clone());
                    }
                }
            }
            OptionScope::Window => {
                // Every window: those of other tab pages too (finding M-7).
                for window in self.all_windows_mut() {
                    if window.options().get(id).is_none() {
                        let _ = window.options_mut().set(id, global.clone());
                    }
                }
            }
            OptionScope::Global | OptionScope::GlobalBuffer | OptionScope::GlobalWindow => {}
        }
    }

    /// `{option}<`: a global option with a local value uses the global value again (a string
    /// option gets a copy of it, as in Vim); a local option gets the global value.
    fn option_from_global(&mut self, id: OptionId, scope: SetScope) {
        if scope == SetScope::Global {
            return;
        }
        let def = id.def();
        let global = self.options.get(id, Default::default());
        let copies = match def.scope() {
            OptionScope::Global => return,
            OptionScope::GlobalBuffer | OptionScope::GlobalWindow => {
                matches!(
                    def.kind(),
                    OptionKind::String | OptionKind::StringList | OptionKind::FlagList
                ) && scope == SetScope::Local
            }
            OptionScope::Buffer | OptionScope::Window => true,
        };
        if let Some(local) = self.local_options_mut(id) {
            if copies {
                let _ = local.set(id, global);
            } else {
                local.remove(id);
            }
        }
        self.option_changed(id);
    }

    /// Updates what depends on an option that changed.
    fn option_changed(&mut self, id: OptionId) {
        self.redraw = true;
        match id {
            OptionId::Binary if self.flag_option(OptionId::Binary) => {
                // As `:set binary` does in Vim (`:help 'binary'`).
                if let Some(local) = self
                    .buffers
                    .get_mut(self.window.buffer())
                    .map(|b| b.options_mut())
                {
                    let _ = local.set(OptionId::TextWidth, OptionValue::Number(0));
                    let _ = local.set(OptionId::WrapMargin, OptionValue::Number(0));
                    let _ = local.set(OptionId::ExpandTab, OptionValue::Bool(false));
                }
            }
            // Status lines that come back take a line from a window above where the window at
            // the bottom has only one (Vim's `last_status()`).
            OptionId::LastStatus => {
                let status = self.status_lines();
                if let Err(error) = self.tab.layout.fit_status_lines(status) {
                    self.error(error.to_string());
                }
                self.layout();
            }
            // The current window grows to a larger 'winheight' or 'winwidth' at once (Vim's
            // `did_set_winheight_helpheight()` and `did_set_winwidth()`).
            OptionId::WinHeight | OptionId::WinWidth => {
                let direction = if id == OptionId::WinHeight {
                    Direction::Column
                } else {
                    Direction::Row
                };
                let size = self.number_option(id);
                if self.grow_current_window(direction, size) {
                    self.layout();
                }
            }
            OptionId::ShowTabLine
            | OptionId::Number
            | OptionId::RelativeNumber
            | OptionId::SignColumn
            | OptionId::Wrap
            | OptionId::ScrollOff
            | OptionId::SideScrollOff
            | OptionId::TabStop
            | OptionId::List
            | OptionId::ListChars => self.layout(),
            // Switching 'equalalways' on makes the windows the same size at once.
            OptionId::EqualAlways if self.flag_option(OptionId::EqualAlways) => {
                let sizes = self.size_options();
                self.tab.layout.equalize(None, self.tab.current, sizes);
                self.layout();
            }
            OptionId::IgnoreCase | OptionId::SmartCase => self.refresh_search_highlight(),
            OptionId::FileType => self.filetype_changed(self.window.buffer()),
            // Setting 'hlsearch' shows the highlighting again (`:help 'hlsearch'`).
            OptionId::HlSearch => self.search.highlight_off = false,
            // Vim's `init_history()`: a smaller 'history' drops the oldest entries now, so
            // that no more are saved (finding M-7).
            OptionId::History => self.trim_histories(),
            _ => {}
        }
        self.clamp_cursor();
    }

    /// The lines `:set` (only options that differ from their defaults) and `:set all` show.
    fn option_listing(&self, scope: SetScope, all: bool) -> Vec<String> {
        let mut short = Vec::new();
        let mut long = Vec::new();
        let mut ids: Vec<OptionId> = OptionId::ALL.to_vec();
        ids.sort_by_key(|id| id.def().name());
        for id in ids {
            let def = id.def();
            if scope == SetScope::Local && def.scope() == OptionScope::Global {
                continue;
            }
            let value = self.option_value(id, scope);
            if !all && value == def.default_value() {
                continue;
            }
            let item = show_value(id, &value);
            // Vim counts a boolean as fitting a column, whatever its name's length.
            if def.kind() == OptionKind::Bool || item.len() <= COLUMN - GAP {
                short.push(item);
            } else {
                long.push(item);
            }
        }
        let mut lines = vec!["--- Options ---".to_string()];
        lines.extend(columns(&short, usize::from(self.screen_width)));
        lines.extend(long);
        lines
    }
}

/// Lays out items in columns, down then across, as Vim's `showoptions()` does.
fn columns(items: &[String], width: usize) -> Vec<String> {
    let cols = ((width + GAP).saturating_sub(3) / COLUMN).max(1);
    let rows = items.len().div_ceil(cols);
    let mut lines = Vec::with_capacity(rows);
    for row in 0..rows {
        let mut line = String::new();
        for (n, item) in items.iter().skip(row).step_by(rows.max(1)).enumerate() {
            let col = n * COLUMN;
            let used = line.chars().count();
            if used < col {
                line.push_str(&" ".repeat(col - used));
            }
            line.push_str(item);
        }
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::super::tests::{editor_with, keys};
    use super::*;

    #[test]
    fn setglobal_keeps_the_value_of_every_window_in_every_tab_page() {
        // Finding M-7: only the current window kept its value.
        let (mut editor, _) = editor_with("text", 80, 24);
        let _ = keys(&mut editor, ":sp<CR>:tabnew<CR>:sp<CR>:tabprevious<CR>");
        let _ = keys(&mut editor, ":setglobal nowrap<CR>");
        let windows: Vec<bool> = editor
            .all_windows()
            .map(|w| {
                editor
                    .options
                    .flag(OptionId::Wrap, editor.window_option_context(w))
            })
            .collect();
        assert_eq!(windows, [true; 4]);
        assert!(!editor.options.flag(OptionId::Wrap, Default::default()));
    }

    #[test]
    fn a_smaller_history_drops_the_oldest_entries_at_once() {
        // Finding M-7: the entries were dropped only when a history was next used.
        let (mut editor, _) = editor_with("text", 80, 24);
        let _ = keys(&mut editor, "/a<CR>/b<CR>/c<CR>:set ts=4<CR>:set sw=2<CR>");
        let _ = keys(&mut editor, ":set history=2<CR>");
        let state = editor.saved_state();
        let texts = |h: &[crate::core::state::SavedHistoryEntry]| {
            h.iter().map(|e| e.text.clone()).collect::<Vec<_>>()
        };
        assert_eq!(texts(&state.search_history), ["b", "c"]);
        assert_eq!(texts(&state.command_history).len(), 2);
    }

    #[test]
    fn listings_fill_columns_down_then_across() {
        let items: Vec<String> = (0..6).map(|i| format!("  item{i}")).collect();
        let lines = columns(&items, 50);
        // Two columns of three rows.
        let row = |a: &str, b: &str| format!("{a:<20}{b}");
        assert_eq!(
            lines,
            vec![
                row("  item0", "  item3"),
                row("  item1", "  item4"),
                row("  item2", "  item5"),
            ]
        );
    }
}
