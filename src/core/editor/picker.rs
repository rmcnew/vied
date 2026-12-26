//! The fuzzy finder (design §14.2, plan M3.8): `:Pick {source}`, the `picker.*` actions,
//! and the keys of the picker, which covers the windows while it is open.
//!
//! The editor keeps the query, the selection, and the preview ([`PickerState`]); the picker
//! service gathers the items, matches them, and publishes the best
//! ([`ServiceMessage::PickerResults`](crate::core::event::ServiceMessage::PickerResults)).
//! Typed keys are never mapped while the picker is open: they edit the query, move the
//! selection, or pick. Buffers are previewed from their text; other files are read by the
//! service. `<C-q>` sends every result that matches to the quickfix list (plan M4.3); the
//! service has them all, where the editor has only the best.

use std::sync::Arc;

use crate::core::buffer::{Buffer, BufferId, LoadState};
use crate::core::event::Effect;
use crate::core::ex::commands;
use crate::core::keymap::{Key, KeyInput, NamedAction};
use crate::core::location::{EnvId, Location};
use crate::core::picker::{
    MAX_PICKER_EXPORT, PickTarget, PickerFeed, PickerItem, PickerLayout, PickerResults,
    PickerSource, PickerState, Preview, PreviewRequest, preview_range,
};
use crate::core::quickfix::{Entry, QuickfixError, QuickfixList};
use crate::core::state::{RECENT_FILES_LIMIT, SavedRecentFile};
use crate::core::text::{ByteCol, LineIdx, Position};

use super::Editor;
use super::excmd::ExCall;
use super::quickfix::ListTarget;
use super::tree::OpenIn;

impl Editor {
    /// Returns the open picker, for drawing.
    #[must_use]
    pub fn picker(&self) -> Option<&PickerState> {
        self.picker.as_ref()
    }

    /// `:Pick {source}` (design §14.2).
    pub(super) fn ex_pick(&mut self, call: &ExCall) {
        debug_assert_eq!(call.id(), Some(crate::core::ex::CommandId::Pick));
        let name = call.command.args.trim();
        if let Some(source) = PickerSource::from_name(name) {
            self.open_picker(source);
            return;
        }
        let names: Vec<&str> = PickerSource::ALL.iter().map(|s| s.name()).collect();
        let text = if name.is_empty() {
            format!("guru: :Pick needs a source: {}", names.join(", "))
        } else {
            format!(
                "guru: unknown picker source: {name} (sources: {})",
                names.join(", ")
            )
        };
        self.error(text);
        self.fail();
    }

    /// Opens a picker over `source`, replacing one that is open.
    pub(super) fn open_picker(&mut self, source: PickerSource) {
        if source == PickerSource::Symbols && self.lsp_symbols_server().is_none() {
            self.error("guru: no running language server offers workspace symbols");
            self.fail();
            return;
        }
        let feed = match source {
            PickerSource::Files | PickerSource::Grep => {
                let Some(root) = self.current_dir().cloned() else {
                    self.error("guru: there is no working directory to pick from");
                    self.fail();
                    return;
                };
                if source == PickerSource::Files {
                    // `git ls-files` runs only in trusted projects (design A12).
                    let trusted = self.trust_of(root.env.clone(), &root.path) == Some(true);
                    PickerFeed::Files { root, trusted }
                } else {
                    PickerFeed::Grep { root }
                }
            }
            PickerSource::Buffers => PickerFeed::Items(self.buffer_items()),
            PickerSource::Recent => PickerFeed::Items(self.recent_items()),
            PickerSource::Commands => PickerFeed::Items(self.command_items()),
            PickerSource::Help => PickerFeed::Items(self.help_items()),
            PickerSource::Quickfix => {
                let items = self.quickfix_items();
                if items.is_empty() {
                    self.error(QuickfixError::NoErrors.to_string());
                    return;
                }
                PickerFeed::Items(items)
            }
            // The server's answers fill these; workspace symbols are asked for again as the
            // query changes.
            PickerSource::Symbols
            | PickerSource::Outline
            | PickerSource::CodeActions
            | PickerSource::AgentSessions => PickerFeed::Items(Vec::new()),
        };
        self.close_picker();
        self.next_picker = self.next_picker.wrapping_add(1);
        let id = self.next_picker;
        self.picker = Some(PickerState::new(id, source));
        self.effects.push(Effect::PickerOpen { id, feed });
        self.redraw = true;
        if source == PickerSource::Symbols {
            self.lsp_workspace_symbols(id, String::new());
        }
    }

    /// Opens a picker over items a language server gave (`gO`, `gra`).
    pub(super) fn open_items_picker(&mut self, source: PickerSource, items: Vec<PickerItem>) {
        self.close_picker();
        self.next_picker = self.next_picker.wrapping_add(1);
        let id = self.next_picker;
        self.picker = Some(PickerState::new(id, source));
        self.effects.push(Effect::PickerOpen {
            id,
            feed: PickerFeed::Items(items),
        });
        self.redraw = true;
    }

    /// Workspace symbols arrived for picker `id`: they replace its items, matched against
    /// its query as it is now.
    pub(super) fn symbols_arrived(&mut self, id: u64, items: Vec<PickerItem>) {
        let Some(picker) = self.picker.as_ref().filter(|p| p.id() == id) else {
            return;
        };
        let query = picker.query().to_string();
        self.effects.push(Effect::PickerOpen {
            id,
            feed: PickerFeed::Items(items),
        });
        if !query.is_empty() {
            self.effects.push(Effect::PickerQuery { id, query });
        }
    }

    /// Closes the picker, if it is open.
    pub(super) fn close_picker(&mut self) {
        if let Some(picker) = self.picker.take() {
            self.effects.push(Effect::PickerClose { id: picker.id() });
            self.lsp_symbols_closed(picker.id());
            self.redraw = true;
        }
    }

    /// The buffer list, in number order.
    fn buffer_items(&self) -> Vec<PickerItem> {
        self.numbered_buffers(false)
            .into_iter()
            .filter_map(|id| {
                let buf = self.buffers.get(id)?;
                let text = match buf.location() {
                    Some(_) => self.buffer_name(buf),
                    None => format!("{} (buffer {})", buf.display_name(), buf.number()),
                };
                Some(PickerItem {
                    text,
                    target: PickTarget::Buffer(id),
                })
            })
            .collect()
    }

    /// The files opened recently, the newest first.
    fn recent_items(&self) -> Vec<PickerItem> {
        self.recent_files
            .iter()
            .rev()
            .filter_map(|file| {
                let path = crate::core::location::EnvPath::new(file.path.as_bytes()).ok()?;
                let location = Location::local(path);
                Some(PickerItem {
                    text: self.location_name(&location),
                    target: PickTarget::File {
                        location,
                        line: None,
                        col: None,
                    },
                })
            })
            .collect()
    }

    /// The ex commands, then the named actions.
    fn command_items(&self) -> Vec<PickerItem> {
        let mut names: Vec<&str> = commands()
            .iter()
            .filter(|spec| self.test_hooks || !spec.id().is_test_hook())
            .map(|spec| spec.name())
            .collect();
        names.sort_unstable();
        names.dedup();
        let commands = names.into_iter().map(|name| PickerItem {
            text: format!(":{name}"),
            target: PickTarget::Command(name.to_string()),
        });
        let actions = NamedAction::ALL.iter().map(|&action| PickerItem {
            text: action.name().to_string(),
            target: PickTarget::Action(action),
        });
        commands.chain(actions).collect()
    }

    /// The help tags, in order.
    fn help_items(&mut self) -> Vec<PickerItem> {
        let mut tags: Vec<String> = self.help_index().tag_names().map(str::to_string).collect();
        tags.sort_unstable();
        tags.into_iter()
            .map(|tag| PickerItem {
                text: tag.clone(),
                target: PickTarget::Help(tag),
            })
            .collect()
    }

    /// The valid entries of the current quickfix list, as the quickfix window shows them.
    fn quickfix_items(&self) -> Vec<PickerItem> {
        let Some(list) = self.quickfix.current() else {
            return Vec::new();
        };
        let id = list.id();
        list.entries()
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.valid)
            .filter_map(|(index, entry)| {
                let location = entry.location.clone()?;
                let file = self.location_name(&location);
                Some(PickerItem {
                    text: entry.window_line(&file),
                    target: PickTarget::Entry {
                        list: id,
                        index,
                        location,
                        line: entry.line.checked_sub(1),
                    },
                })
            })
            .collect()
    }

    /// Entry `index` of quickfix list `list`, if the list still holds it in `location`.
    fn picked_entry(&self, list: u64, index: usize, location: &Location) -> Option<&Entry> {
        self.quickfix
            .by_id(list)?
            .entries()
            .get(index)
            .filter(|entry| entry.location.as_ref() == Some(location))
    }

    /// `<C-q>`: asks the service for every result that matches, for the quickfix list, and
    /// closes the picker. Results that are not places in files stay in the picker.
    fn export_picker(&mut self) {
        let Some(picker) = self.picker.as_ref() else {
            return;
        };
        if matches!(picker.source(), PickerSource::Commands | PickerSource::Help) {
            self.error("guru: these results are not places in files");
            return;
        }
        let id = picker.id();
        let title = format!(":Pick {} {}", picker.source(), picker.query());
        self.effects.push(Effect::PickerExport { id });
        self.picker_export = Some((id, title.trim_end().to_string()));
        self.close_picker();
    }

    /// The service sent the results `<C-q>` asked for: they become a new quickfix list, which
    /// the quickfix window shows.
    pub(super) fn picker_exported(&mut self, id: u64, items: Vec<PickerItem>, more: bool) {
        let Some((_, title)) = self.picker_export.take_if(|(wanted, _)| *wanted == id) else {
            return;
        };
        let entries: Vec<Entry> = items
            .into_iter()
            .filter_map(|item| {
                let (location, line, col) = match item.target {
                    PickTarget::File {
                        location,
                        line,
                        col,
                    } => (location, line, col),
                    // An entry is copied whole, with its column, end, kind, and own text.
                    PickTarget::Entry {
                        list,
                        index,
                        location,
                        line,
                    } => match self.picked_entry(list, index, &location) {
                        Some(entry) => return Some(entry.clone()),
                        None => (location, line, None),
                    },
                    PickTarget::Buffer(buffer) => {
                        (self.buffers.get(buffer)?.location()?.clone(), None, None)
                    }
                    PickTarget::Command(_)
                    | PickTarget::Action(_)
                    | PickTarget::Help(_)
                    | PickTarget::CodeAction(_)
                    | PickTarget::AgentSession(_) => {
                        return None;
                    }
                };
                // A file or a buffer is its name, which the quickfix window shows already.
                let text = if line.is_some() {
                    item.text
                } else {
                    String::new()
                };
                Some(Entry {
                    location: Some(location),
                    line: line.map_or(0, |l| l + 1),
                    col: col.map_or(0, |c| c + 1),
                    text,
                    valid: true,
                    ..Entry::default()
                })
            })
            .collect();
        let count = entries.len();
        self.set_quickfix_list(&title, entries);
        // As `:cwindow` does, an empty list opens no window.
        if count > 0 {
            let buffer = self.list_buffer(ListTarget::Quickfix);
            let previous = self.window_id();
            if let Some(window) = self.open_list_window(ListTarget::Quickfix, buffer, None) {
                self.enter_window(window);
                if previous != window {
                    self.tab.previous = Some(previous);
                }
            }
        }
        if more {
            self.warn(format!(
                "guru: the quickfix list holds the first {MAX_PICKER_EXPORT} results"
            ));
        } else {
            let noun = if count == 1 { "entry" } else { "entries" };
            self.info(format!("{title}: {count} {noun}"));
        }
    }

    /// How many results the picker shows on this screen.
    fn picker_rows(&self) -> usize {
        PickerLayout::new(
            usize::from(self.screen_width),
            usize::from(self.screen_height),
        )
        .result_rows()
    }

    /// The screen changed size: the selection stays among the results shown.
    pub(super) fn picker_resized(&mut self) {
        let rows = self.picker_rows();
        if let Some(picker) = self.picker.as_mut() {
            picker.move_selection(0, rows);
        }
    }

    /// The picker service published results.
    pub(super) fn picker_results(&mut self, results: PickerResults) {
        let rows = self.picker_rows();
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        if picker.set_results(results, rows) {
            self.redraw = true;
            self.request_preview();
        }
    }

    /// The picker service read a preview.
    pub(super) fn picker_preview(&mut self, preview: Preview) {
        if let Some(picker) = self.picker.as_mut()
            && picker.set_preview(preview)
        {
            self.redraw = true;
        }
    }

    /// A key typed while the picker is open.
    pub(super) fn picker_key(&mut self, key: KeyInput) {
        let rows = self.picker_rows();
        let page = isize::try_from(rows.max(1)).unwrap_or(1);
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        let mut query = picker.query().to_string();
        let ctrl = |c| key == KeyInput::ctrl(c);
        let shift = key.modifiers().shift;
        match key.code() {
            Key::Esc => {
                self.close_picker();
                return;
            }
            _ if ctrl('c') => {
                self.close_picker();
                return;
            }
            Key::Enter => return self.pick(OpenIn::Window),
            _ if ctrl('s') => return self.pick(OpenIn::Split),
            _ if ctrl('v') => return self.pick(OpenIn::VerticalSplit),
            _ if ctrl('t') => return self.pick(OpenIn::Tab),
            _ if ctrl('q') => return self.export_picker(),
            Key::Tab if shift => picker.move_selection(-1, rows),
            Key::Down | Key::Tab => picker.move_selection(1, rows),
            _ if ctrl('n') || ctrl('j') => picker.move_selection(1, rows),
            Key::Up => picker.move_selection(-1, rows),
            _ if ctrl('p') || ctrl('k') => picker.move_selection(-1, rows),
            Key::PageDown => picker.move_selection(page, rows),
            _ if ctrl('f') => picker.move_selection(page, rows),
            Key::PageUp => picker.move_selection(-page, rows),
            _ if ctrl('b') => picker.move_selection(-page, rows),
            Key::Home => picker.move_selection(isize::MIN, rows),
            Key::End => picker.move_selection(isize::MAX, rows),
            Key::Backspace => {
                query.pop();
            }
            _ if ctrl('h') || ctrl('?') => {
                query.pop();
            }
            _ if ctrl('w') => {
                // As `<C-w>` on the command line: blanks, then a word.
                let kept = query.trim_end().len();
                query.truncate(kept);
                let start = query
                    .char_indices()
                    .rev()
                    .find(|&(_, c)| c.is_whitespace())
                    .map_or(0, |(i, c)| i + c.len_utf8());
                query.truncate(start);
            }
            _ if ctrl('u') => query.clear(),
            Key::Char(c) if key.plain_char().is_some() => query.push(c),
            _ => {}
        }
        self.set_picker_query(query);
        self.request_preview();
        self.redraw = true;
    }

    /// Pasted text goes into the query: its first line.
    pub(super) fn paste_picker(&mut self, text: &str) {
        let Some(picker) = self.picker.as_ref() else {
            return;
        };
        let first = text.split(['\n', '\r']).next().unwrap_or("");
        let mut query = picker.query().to_string();
        query.extend(first.chars().filter(|c| !c.is_control()));
        self.set_picker_query(query);
        self.request_preview();
    }

    /// Sets the query, and tells the service if it changed.
    fn set_picker_query(&mut self, query: String) {
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        if picker.query() == query {
            return;
        }
        let id = picker.id();
        picker.set_query(query.clone());
        self.effects.push(Effect::PickerQuery {
            id,
            query: query.clone(),
        });
        if self.lsp_searches_symbols(id) {
            self.lsp_workspace_symbols(id, query);
        }
    }

    /// Asks for the preview of the selected result, if it changed: a buffer's from its text,
    /// a file's from the service.
    fn request_preview(&mut self) {
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        let id = picker.id();
        let Some(target) = picker.wants_preview() else {
            return;
        };
        let preview = match target {
            PickTarget::Buffer(buffer) => self.buffer_preview(id, buffer, None),
            PickTarget::File { location, line, .. } | PickTarget::Entry { location, line, .. } => {
                let loaded = self.buffers.iter().find(|(_, b)| {
                    b.location() == Some(&location) && b.load_state() == LoadState::Loaded
                });
                if let Some((buffer, _)) = loaded {
                    self.buffer_preview(id, buffer, line)
                } else {
                    let path = location.path.to_string();
                    let grammar = self
                        .presentation
                        .languages
                        .detect(&path, None)
                        .and_then(|language| language.grammar());
                    self.effects
                        .push(Effect::PickerPreview(Box::new(PreviewRequest {
                            id,
                            location,
                            line,
                            grammar,
                            languages: Arc::clone(&self.presentation.languages),
                        })));
                    return;
                }
            }
            PickTarget::Command(_)
            | PickTarget::Action(_)
            | PickTarget::Help(_)
            | PickTarget::CodeAction(_)
            | PickTarget::AgentSession(_) => Preview {
                id,
                ..Preview::default()
            },
        };
        if let Some(picker) = self.picker.as_mut() {
            let _ = picker.set_preview(preview);
        }
    }

    /// The lines of `buffer` around `line` (around its cursor if `None`), with the highlights
    /// known for them.
    fn buffer_preview(&self, id: u64, buffer: BufferId, line: Option<usize>) -> Preview {
        let Some(buf) = self.buffers.get(buffer) else {
            return Preview {
                id,
                ..Preview::default()
            };
        };
        let text = buf.text();
        let target = line.or_else(|| buf.last_cursor().map(|p| p.line.get()));
        let range = preview_range(target, text.len_lines());
        let lines = range
            .clone()
            .map(|n| {
                text.line(LineIdx::new(n))
                    .map(|l| l.to_string())
                    .unwrap_or_default()
            })
            .collect();
        let spans = range
            .clone()
            .map(|n| buf.syntax().spans(n).map(<[_]>::to_vec).unwrap_or_default())
            .collect();
        Preview {
            id,
            location: buf.location().cloned(),
            first_line: range.start,
            lines,
            spans,
            target,
            note: None,
        }
    }

    /// Picks the selected result, opening a file or buffer as `how` says. With no results,
    /// the picker stays open.
    fn pick(&mut self, how: OpenIn) {
        let Some((target, units)) = self.picker.as_ref().and_then(|p| {
            let item = p.selected_item()?;
            Some((item.item.target.clone(), self.picker_column_units(p.id())))
        }) else {
            return;
        };
        self.close_picker();
        match target {
            PickTarget::File {
                location,
                line,
                col,
            } => {
                if !self.window_for_opening(how) {
                    return;
                }
                // A jump within the file shown is a jump of its own; opening another file
                // sets the previous context mark itself.
                let here = self.current_buffer().and_then(Buffer::location) == Some(&location);
                if here && line.is_some() {
                    self.set_pcmark();
                }
                // When the file cannot be opened (E37 without 'hidden'), the cursor stays.
                if !self.open_location(location) {
                    return;
                }
                if let Some(line) = line {
                    let position =
                        Position::new(LineIdx::new(line), ByteCol::new(col.unwrap_or_default()));
                    let buffer = self.window.buffer();
                    let loading = self.buffers.get(buffer).is_some_and(|b| {
                        matches!(
                            b.load_state(),
                            LoadState::Loading { .. } | LoadState::NotLoaded
                        )
                    });
                    if loading {
                        self.picked_position = Some((buffer, position, units));
                    } else {
                        let col = self.byte_column(position.line, position.col.get(), units);
                        self.set_cursor_position(Position::new(position.line, ByteCol::new(col)));
                    }
                }
            }
            PickTarget::Buffer(buffer) => {
                if self.window_for_opening(how) {
                    self.goto_buffer(buffer, false);
                }
            }
            PickTarget::Entry {
                list,
                index,
                location,
                ..
            } => {
                let current = self.quickfix.current().map(QuickfixList::id) == Some(list);
                if !current || self.picked_entry(list, index, &location).is_none() {
                    self.error("guru: the quickfix list has changed since it was picked from");
                } else if self.window_for_opening(how) {
                    let _ = self.go_to_entry(ListTarget::Quickfix, index, false);
                }
            }
            PickTarget::Command(name) => {
                self.command_line = format!("{name} ");
                self.mode = crate::core::edit::Mode::CommandLine;
                self.begin_command_line();
            }
            PickTarget::Action(action) => self.run_named_action(action),
            PickTarget::Help(tag) => {
                let _ = self.help(&tag);
            }
            PickTarget::CodeAction(index) => self.code_action_picked(index),
            PickTarget::AgentSession(id) => self.agent_session_picked(id),
        }
        self.redraw = true;
    }

    /// A file picked from live grep, or gone to by a language server, was read: the cursor
    /// goes to the place picked, its column turned into bytes in the text read.
    pub(super) fn go_to_picked_position(&mut self, buffer: BufferId) {
        let Some((_, position, units)) = self.picked_position.take_if(|(b, _, _)| *b == buffer)
        else {
            return;
        };
        if self.window.buffer() == buffer {
            let col = self.byte_column(position.line, position.col.get(), units);
            self.set_cursor_position(Position::new(position.line, ByteCol::new(col)));
            self.cursor_placed();
        }
    }

    /// Remembers a file that was read, for the recent files, unless it is on the persistence
    /// skip list (design G26). Only local files with UTF-8 names are kept.
    pub(super) fn remember_recent(&mut self, buffer: BufferId) {
        let Some(buf) = self.buffers.get(buffer) else {
            return;
        };
        if buf.may_be_skip_listed() {
            return;
        }
        let Some(location) = buf.location().filter(|l| l.env == EnvId::Local) else {
            return;
        };
        let Ok(path) = std::str::from_utf8(location.path.as_bytes()) else {
            return;
        };
        let path = path.to_string();
        let time = self.wall_time();
        self.recent_files.retain(|f| f.path != path);
        self.recent_files.push(SavedRecentFile { path, time });
        let excess = self.recent_files.len().saturating_sub(RECENT_FILES_LIMIT);
        self.recent_files.drain(..excess);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::FileMetadata;
    use crate::core::editor::tests::{
        answer_reads, classify, current_name, editor_with_files, files_config, keys, message_text,
    };
    use crate::core::event::{Event, LoadedFile, ServiceMessage, TerminalEvent};
    use crate::core::location::EnvPath;
    use crate::core::picker::PickedItem;
    use crate::core::state::SavedState;
    use crate::core::text::Text;

    fn path(p: &str) -> EnvPath {
        EnvPath::new(p).expect("absolute")
    }

    /// The feed of the picker that `effects` open.
    fn opened(effects: &[Effect]) -> Option<&PickerFeed> {
        effects.iter().find_map(|e| match e {
            Effect::PickerOpen { feed, .. } => Some(feed),
            _ => None,
        })
    }

    /// The items of the picker that `effects` open from the editor's items.
    fn items(effects: &[Effect]) -> Vec<PickerItem> {
        match opened(effects) {
            Some(PickerFeed::Items(items)) => items.clone(),
            other => panic!("a picker of the editor's items, not {other:?}"),
        }
    }

    /// Publishes `items` as the open picker's results, as the service would.
    fn publish(editor: &mut Editor, items: Vec<PickerItem>) -> Vec<Effect> {
        let id = editor.picker().expect("a picker").id();
        let count = u32::try_from(items.len()).expect("few");
        let results = PickerResults {
            id,
            items: items
                .into_iter()
                .map(|item| PickedItem {
                    item,
                    matched: Vec::new(),
                })
                .collect(),
            matched: count,
            total: count,
            running: false,
            note: None,
        };
        editor.handle(Event::Service(ServiceMessage::PickerResults(Box::new(
            results,
        ))))
    }

    fn file_item(p: &str, line: Option<usize>, col: Option<usize>) -> PickerItem {
        PickerItem {
            text: p.to_string(),
            target: PickTarget::File {
                location: Location::local(path(p)),
                line,
                col,
            },
        }
    }

    /// Reads a file into the buffer `effects` ask to load, with `text`.
    fn load(editor: &mut Editor, effects: Vec<Effect>, text: &str) {
        for effect in effects {
            if let Effect::LoadFile { buffer, .. } = effect {
                classify(editor, buffer);
                let file = LoadedFile {
                    text: Text::from(text),
                    metadata: FileMetadata {
                        end_of_line: true,
                        ..FileMetadata::default()
                    },
                    bytes: u64::try_from(text.len()).expect("small"),
                };
                let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
                    buffer,
                    result: Ok(file),
                }));
            }
        }
    }

    #[test]
    fn pick_needs_a_known_source() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let _ = keys(&mut editor, ":Pick<CR>");
        assert_eq!(
            message_text(&editor),
            "guru: :Pick needs a source: files, buffers, recent, grep, commands, help, quickfix, symbols"
        );
        let _ = keys(&mut editor, ":Pick nothing<CR>");
        assert!(message_text(&editor).starts_with("guru: unknown picker source: nothing"));
        assert!(editor.picker().is_none());
        // Workspace symbols need a language server.
        let _ = keys(&mut editor, ":Pick symbols<CR>");
        assert_eq!(
            message_text(&editor),
            "guru: no running language server offers workspace symbols"
        );
        assert!(editor.picker().is_none());
    }

    #[test]
    fn the_leader_mappings_open_the_pickers_and_esc_closes_them() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let effects = keys(&mut editor, "\\f");
        assert_eq!(
            opened(&effects),
            Some(&PickerFeed::Files {
                root: Location::local(path("/test")),
                trusted: false,
            })
        );
        assert_eq!(
            editor.picker().map(PickerState::source),
            Some(PickerSource::Files)
        );
        let effects = keys(&mut editor, "<Esc>");
        assert!(matches!(effects.as_slice(), [Effect::PickerClose { .. }]));
        assert!(editor.picker().is_none());
        let effects = keys(&mut editor, "\\/");
        assert_eq!(
            opened(&effects),
            Some(&PickerFeed::Grep {
                root: Location::local(path("/test")),
            })
        );
        // Opening another picker closes this one.
        let effects = keys(&mut editor, "<C-c>:Pick help<CR>");
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::PickerClose { .. }))
        );
        assert!(items(&effects).iter().any(|i| i.text == "picker"));
    }

    #[test]
    fn the_files_picker_uses_git_only_in_a_trusted_project() {
        // Review M7 H-2: the picker said every project was untrusted, so `git ls-files` never
        // ran.
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let trust = vec![crate::core::trust::SavedTrust {
            env: "local".into(),
            root: "file:///test".into(),
            decision: crate::core::trust::TrustDecision::Trusted,
            config_hash: None,
            time: 1,
        }];
        let _ = editor.handle(Event::Service(ServiceMessage::StateLoaded {
            state: Box::new(SavedState {
                trust,
                ..SavedState::default()
            }),
            notice: None,
        }));
        let effects = keys(&mut editor, "\\f");
        assert_eq!(
            opened(&effects),
            Some(&PickerFeed::Files {
                root: Location::local(path("/test")),
                trusted: true,
            })
        );
        // Elsewhere, the project is not trusted.
        let _ = keys(&mut editor, "<Esc>:cd /elsewhere<CR>");
        let effects = keys(&mut editor, "\\f");
        assert_eq!(
            opened(&effects),
            Some(&PickerFeed::Files {
                root: Location::local(path("/elsewhere")),
                trusted: false,
            })
        );
    }

    #[test]
    fn typed_keys_edit_the_query_and_are_never_mapped() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let _ = keys(&mut editor, ":nnoremap j dd<CR>:inoremap k x<CR>");
        let _ = keys(&mut editor, "\\b");
        let effects = keys(&mut editor, "jk l");
        let queries: Vec<&str> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::PickerQuery { query, .. } => Some(query.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(queries, ["j", "jk", "jk ", "jk l"]);
        let query = |editor: &Editor| editor.picker().expect("open").query().to_string();
        let _ = keys(&mut editor, "<BS>");
        assert_eq!(query(&editor), "jk ");
        let _ = keys(&mut editor, "<C-w>");
        assert_eq!(query(&editor), "");
        let _ = keys(&mut editor, "ab cd<C-w>");
        assert_eq!(query(&editor), "ab ");
        let _ = keys(&mut editor, "<C-u>");
        assert_eq!(query(&editor), "");
        let _ = editor.handle(Event::Terminal(TerminalEvent::Paste("x\u{1b}y\nz".into())));
        assert_eq!(query(&editor), "xy");
        // The buffer was not changed by the keys.
        assert_eq!(current_name(&editor), "a.txt");
        assert_eq!(editor.text().map(Text::contents).as_deref(), Some("a.txt"));
    }

    #[test]
    fn picking_a_buffer_shows_it_and_ctrl_v_splits_first() {
        let mut editor = editor_with_files(files_config(), &["a.txt", "b.txt", "c.txt"]);
        let effects = keys(&mut editor, "\\b");
        let listed = items(&effects);
        let names: Vec<&str> = listed.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(names, ["a.txt", "b.txt", "c.txt"]);
        let _ = publish(&mut editor, listed.clone());
        let effects = keys(&mut editor, "<C-n><C-n><Up><CR>");
        answer_reads(&mut editor, effects);
        assert_eq!(current_name(&editor), "b.txt");
        assert!(editor.picker().is_none());
        let _ = keys(&mut editor, "\\b");
        let _ = publish(&mut editor, listed);
        let effects = keys(&mut editor, "<Down><Down><C-v>");
        answer_reads(&mut editor, effects);
        assert_eq!(current_name(&editor), "c.txt");
        assert_eq!(editor.window_ids().len(), 2);
    }

    #[test]
    fn enter_with_no_results_keeps_the_picker_open() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let _ = keys(&mut editor, "\\f");
        let _ = publish(&mut editor, Vec::new());
        let _ = keys(&mut editor, "<CR>");
        assert!(editor.picker().is_some());
    }

    #[test]
    fn a_grep_result_opens_its_file_at_the_line_once_it_is_read() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let _ = keys(&mut editor, "\\/");
        let _ = publish(
            &mut editor,
            vec![file_item("/test/src/c.rs", Some(2), Some(3))],
        );
        let effects = keys(&mut editor, "<C-t>");
        assert_eq!(editor.tab_count(), 2);
        load(&mut editor, effects, "one\ntwo\nlet x = 1;\nfour\n");
        assert_eq!(current_name(&editor), "src/c.rs");
        assert_eq!(
            editor.window().cursor(),
            Position::new(LineIdx::new(2), ByteCol::new(3))
        );
        // The jump went from line 1 of the new buffer, as `:e` puts the cursor there first.
        let _ = keys(&mut editor, "''");
        assert_eq!(editor.window().cursor().line, LineIdx::new(0));
        // A file already read is gone to at once.
        let _ = keys(&mut editor, "\\/");
        let _ = publish(
            &mut editor,
            vec![file_item("/test/src/c.rs", Some(3), None)],
        );
        let _ = keys(&mut editor, "<CR>");
        assert_eq!(editor.window().cursor().line, LineIdx::new(3));
    }

    #[test]
    fn picking_the_file_shown_keeps_its_buffer_as_it_is() {
        // Regression (M3 review H-2): picking a line of the file shown ran `:e` on it, which
        // refused with E37 when it had changes and read it again, losing its undo history,
        // when it had none.
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let buffer = editor.window().buffer();
        let _ = keys(&mut editor, "Ox<Esc>");
        let _ = keys(&mut editor, "\\/");
        let _ = publish(
            &mut editor,
            vec![file_item("/test/a.txt", Some(1), Some(2))],
        );
        let effects = keys(&mut editor, "<CR>");
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::LoadFile { .. })),
            "not read again"
        );
        assert_eq!(message_text(&editor), "");
        assert_eq!(editor.window().buffer(), buffer);
        assert!(editor.buffer(buffer).is_some_and(Buffer::is_modified));
        assert_eq!(
            editor.window().cursor(),
            Position::new(LineIdx::new(1), ByteCol::new(2))
        );
        let _ = keys(&mut editor, "''");
        assert_eq!(
            editor.window().cursor().line,
            LineIdx::new(0),
            "the jump can be undone"
        );
        // Without changes, the buffer keeps its history.
        let _ = keys(&mut editor, "u");
        assert!(editor.buffer(buffer).is_some_and(|b| !b.is_modified()));
        let _ = keys(&mut editor, "\\f");
        let _ = publish(&mut editor, vec![file_item("/test/a.txt", None, None)]);
        let effects = keys(&mut editor, "<CR>");
        assert!(!effects.iter().any(|e| matches!(e, Effect::LoadFile { .. })));
        let _ = keys(&mut editor, "<C-r>");
        assert!(editor.buffer(buffer).is_some_and(Buffer::is_modified));
    }

    #[test]
    fn a_file_that_cannot_be_opened_leaves_the_cursor_where_it_was() {
        // Regression (M3 review H-2): after E37 the cursor went to the line picked in the
        // file that stayed, and the previous context mark was overwritten.
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let buffer = editor.window().buffer();
        let _ = keys(&mut editor, ":set nohidden<CR>Ox<Esc>Ggg");
        let _ = keys(&mut editor, "\\/");
        let _ = publish(
            &mut editor,
            vec![file_item("/test/b.txt", Some(5), Some(1))],
        );
        let _ = keys(&mut editor, "<CR>");
        assert!(message_text(&editor).starts_with("E37"));
        assert_eq!(editor.window().buffer(), buffer);
        assert_eq!(
            editor.window().cursor(),
            Position::new(LineIdx::new(0), ByteCol::new(0))
        );
        let _ = keys(&mut editor, "''");
        assert_eq!(
            editor.window().cursor().line,
            LineIdx::new(1),
            "the previous context mark is the one set before"
        );
    }

    #[test]
    fn a_command_goes_on_the_command_line_and_an_action_runs() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let effects = keys(&mut editor, "\\:");
        let listed = items(&effects);
        assert!(listed.iter().any(|i| i.text == ":write"));
        assert!(listed.iter().any(|i| i.text == "tree.toggle"));
        assert!(!listed.iter().any(|i| i.text == ":DebugPanic"));
        let _ = publish(
            &mut editor,
            vec![PickerItem {
                text: ":substitute".to_string(),
                target: PickTarget::Command("substitute".to_string()),
            }],
        );
        let _ = keys(&mut editor, "<CR>");
        assert_eq!(editor.mode(), crate::core::edit::Mode::CommandLine);
        assert_eq!(editor.command_line(), "substitute ");
        let _ = keys(&mut editor, "<Esc>\\:");
        let _ = publish(
            &mut editor,
            vec![PickerItem {
                text: "picker.help".to_string(),
                target: PickTarget::Action(NamedAction::PickerHelp),
            }],
        );
        let _ = keys(&mut editor, "<CR>");
        assert_eq!(
            editor.picker().map(PickerState::source),
            Some(PickerSource::Help)
        );
        let _ = publish(
            &mut editor,
            vec![PickerItem {
                text: ":Pick".to_string(),
                target: PickTarget::Help(":Pick".to_string()),
            }],
        );
        let _ = keys(&mut editor, "<CR>");
        assert!(editor.in_help_buffer());
        assert!(editor.picker().is_none());
    }

    #[test]
    fn results_of_another_picker_are_ignored() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let _ = keys(&mut editor, "\\f");
        let id = editor.picker().expect("open").id();
        let stale = PickerResults {
            id: id + 1,
            items: vec![PickedItem {
                item: file_item("/test/x", None, None),
                matched: Vec::new(),
            }],
            ..PickerResults::default()
        };
        let _ = editor.handle(Event::Service(ServiceMessage::PickerResults(Box::new(
            stale,
        ))));
        assert!(editor.picker().expect("open").results().items.is_empty());
    }

    #[test]
    fn previews_of_files_are_asked_for_and_buffers_are_previewed_from_their_text() {
        let mut editor = editor_with_files(files_config(), &["a.txt", "b.rs"]);
        let _ = keys(&mut editor, "\\f");
        let effects = publish(
            &mut editor,
            vec![
                file_item("/test/x.rs", Some(4), None),
                file_item("/test/a.txt", None, None),
            ],
        );
        let request = effects
            .iter()
            .find_map(|e| match e {
                Effect::PickerPreview(request) => Some(request),
                _ => None,
            })
            .expect("a preview is asked for");
        assert_eq!(request.location, Location::local(path("/test/x.rs")));
        assert_eq!(request.line, Some(4));
        if cfg!(feature = "lang-rust") {
            assert_eq!(request.grammar, Some(crate::core::syntax::Grammar::Rust));
        }
        // The same result again asks for nothing.
        let effects = keys(&mut editor, "x<BS>");
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::PickerPreview(_)))
        );
        // a.txt is in a buffer: its preview comes from the text.
        let effects = keys(&mut editor, "<C-n>");
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::PickerPreview(_)))
        );
        let preview = editor
            .picker()
            .and_then(PickerState::preview)
            .expect("a preview");
        assert_eq!(preview.lines, ["a.txt"]);
        assert_eq!(preview.location, Some(Location::local(path("/test/a.txt"))));
    }

    #[test]
    fn files_read_are_remembered_unless_skip_listed_and_kept_between_sessions() {
        let mut editor = editor_with_files(files_config(), &["a.txt", "b.txt"]);
        let effects = keys(&mut editor, ":e /tmp/secret<CR>");
        for effect in effects {
            if let Effect::LoadFile {
                buffer, location, ..
            } = effect
            {
                let _ = editor.handle(Event::Service(ServiceMessage::FileClassified {
                    buffer,
                    location,
                    skip_listed: true,
                }));
                let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
                    buffer,
                    result: Ok(LoadedFile {
                        text: Text::from("x"),
                        metadata: FileMetadata::default(),
                        bytes: 1,
                    }),
                }));
            }
        }
        let recent: Vec<String> = editor
            .saved_state()
            .recent_files
            .iter()
            .map(|f| f.path.clone())
            .collect();
        assert_eq!(recent, ["/test/a.txt"]);
        // b.txt has not been read yet: it is read when shown.
        let effects = keys(&mut editor, ":b b.txt<CR>");
        answer_reads(&mut editor, effects);
        let state = SavedState {
            recent_files: vec![SavedRecentFile {
                path: "/old/notes.md".to_string(),
                time: 0,
            }],
            ..SavedState::default()
        };
        let _ = editor.handle(Event::Service(ServiceMessage::StateLoaded {
            state: Box::new(state),
            notice: None,
        }));
        let effects = keys(&mut editor, "\\r");
        let names: Vec<String> = items(&effects).into_iter().map(|i| i.text).collect();
        assert_eq!(names, ["b.txt", "a.txt", "/old/notes.md"]);
    }

    fn qf_entry(name: &str, line: usize, text: &str) -> Entry {
        Entry {
            location: Some(Location::local(path(&format!("/test/{name}")))),
            line,
            text: text.to_string(),
            valid: true,
            ..Entry::default()
        }
    }

    fn exported(editor: &mut Editor, id: u64, items: Vec<PickerItem>, more: bool) {
        let _ = editor.handle(Event::Service(ServiceMessage::PickerExported {
            id,
            items,
            more,
        }));
    }

    #[test]
    fn pick_quickfix_lists_the_places_and_picking_one_makes_it_current() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let _ = keys(&mut editor, ":Pick quickfix<CR>");
        assert_eq!(message_text(&editor), "E42: No Errors");
        assert!(editor.picker().is_none());
        editor.set_quickfix_list(
            ":test",
            vec![
                qf_entry("a.txt", 1, "first"),
                Entry::text_only("a note"),
                qf_entry("b.txt", 1, "second"),
            ],
        );
        let effects = keys(&mut editor, ":Pick quickfix<CR>");
        let listed = items(&effects);
        let shown: Vec<(&str, Option<usize>)> = listed
            .iter()
            .map(|i| match &i.target {
                PickTarget::Entry { index, .. } => (i.text.as_str(), Some(*index)),
                _ => (i.text.as_str(), None),
            })
            .collect();
        assert_eq!(
            shown,
            [("a.txt|1| first", Some(0)), ("b.txt|1| second", Some(2))]
        );
        let _ = publish(&mut editor, listed);
        let effects = keys(&mut editor, "<Down><CR>");
        answer_reads(&mut editor, effects);
        assert!(editor.picker().is_none());
        assert_eq!(current_name(&editor), "b.txt");
        assert_eq!(editor.quickfix_list().map(|l| l.index()), Some(2));
    }

    #[test]
    fn ctrl_q_sends_every_match_to_a_new_quickfix_list() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let _ = keys(&mut editor, "\\/");
        let id = editor.picker().expect("a picker").id();
        let _ = keys(&mut editor, "let");
        let _ = publish(&mut editor, vec![file_item("/test/c.rs", Some(2), Some(3))]);
        let effects = keys(&mut editor, "<C-q>");
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::PickerExport { id: sent } if *sent == id))
        );
        assert!(editor.picker().is_none());
        // Results for another picker are not wanted.
        exported(
            &mut editor,
            id + 1,
            vec![file_item("/test/x.rs", None, None)],
            false,
        );
        assert!(editor.quickfix_list().is_none());
        exported(
            &mut editor,
            id,
            vec![
                file_item("/test/c.rs", Some(2), Some(3)),
                file_item("/test/d.rs", None, None),
            ],
            false,
        );
        let list = editor.quickfix_list().expect("a list");
        assert_eq!(list.title(), ":Pick grep let");
        let places: Vec<(usize, usize, &str)> = list
            .entries()
            .iter()
            .map(|e| (e.line, e.col, e.text.as_str()))
            .collect();
        assert_eq!(places, [(3, 4, "/test/c.rs"), (0, 0, "")]);
        assert_eq!(
            editor.current_buffer().map(|b| b.kind()),
            Some(crate::core::buffer::BufferKind::Quickfix)
        );
        assert_eq!(message_text(&editor), ":Pick grep let: 2 entries");
        // The same answer again changes nothing.
        exported(&mut editor, id, Vec::new(), false);
        assert_eq!(editor.quickfix_stack().len(), 1);
    }

    #[test]
    fn ctrl_q_from_pick_quickfix_keeps_each_entry_whole() {
        // Review finding H-3: the new list's entries lost their column, end, and kind, an
        // entry for a whole file lost its text, and the quickfix window showed every name
        // twice.
        use crate::core::quickfix::EntryKind;
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let mut error = qf_entry("a.txt", 1, "cannot find value");
        error.col = 5;
        error.end_line = 1;
        error.end_col = 9;
        error.kind = EntryKind::Error;
        let whole_file = qf_entry("b.txt", 0, "a note on the file");
        editor.set_quickfix_list(":test", vec![error.clone(), whole_file.clone()]);
        let effects = keys(&mut editor, ":Pick quickfix<CR>");
        let listed = items(&effects);
        let id = editor.picker().expect("a picker").id();
        let _ = publish(&mut editor, listed.clone());
        let _ = keys(&mut editor, "<C-q>");
        exported(&mut editor, id, listed, false);
        let list = editor.quickfix_list().expect("a list");
        assert_eq!(list.title(), ":Pick quickfix");
        assert_eq!(list.entries(), [error.clone(), whole_file.clone()]);
        assert_eq!(
            editor.text().map(|t| t.contents().to_string()),
            Some(format!(
                "{}\n{}",
                error.window_line("a.txt"),
                whole_file.window_line("b.txt")
            ))
        );
    }

    /// How many windows of the current tab page show a quickfix list.
    fn list_windows(editor: &Editor) -> usize {
        editor
            .window_ids()
            .into_iter()
            .filter(|&id| {
                editor
                    .window_by_id(id)
                    .and_then(|w| editor.buffers.get(w.buffer()))
                    .is_some_and(|b| b.kind() == crate::core::buffer::BufferKind::Quickfix)
            })
            .count()
    }

    #[test]
    fn a_place_picked_from_the_quickfix_window_opens_where_an_entry_would() {
        // Review finding H-3: a split window or tab page made from the quickfix window showed
        // the list again, and a file picked with <CR> replaced the list.
        for how in ["<C-s>", "<C-v>", "<C-t>", "<CR>"] {
            let mut editor = editor_with_files(files_config(), &["a.txt"]);
            editor.set_quickfix_list(
                ":test",
                vec![
                    qf_entry("a.txt", 1, "first"),
                    qf_entry("b.txt", 1, "second"),
                ],
            );
            let _ = keys(&mut editor, ":copen<CR>");
            assert_eq!(list_windows(&editor), 1);
            let effects = keys(&mut editor, ":Pick quickfix<CR>");
            let _ = publish(&mut editor, items(&effects));
            let effects = keys(&mut editor, &format!("<Down>{how}"));
            answer_reads(&mut editor, effects);
            assert_eq!(current_name(&editor), "b.txt", "{how}");
            let (windows, lists, tabs) = match how {
                "<C-t>" => (1, 0, 2),
                "<CR>" => (2, 1, 1),
                _ => (3, 1, 1),
            };
            assert_eq!(editor.window_ids().len(), windows, "{how}");
            assert_eq!(list_windows(&editor), lists, "{how}");
            assert_eq!(editor.tab_count(), tabs, "{how}");
        }
        // A file picked from any picker goes there too.
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        editor.set_quickfix_list(":test", vec![qf_entry("a.txt", 1, "first")]);
        let _ = keys(&mut editor, ":copen<CR>");
        let _ = keys(&mut editor, "\\f");
        let _ = publish(&mut editor, vec![file_item("/test/c.txt", None, None)]);
        let effects = keys(&mut editor, "<CR>");
        answer_reads(&mut editor, effects);
        assert_eq!(current_name(&editor), "c.txt");
        assert_eq!(editor.window_ids().len(), 2);
        assert_eq!(list_windows(&editor), 1, "the list stays");
    }

    #[test]
    fn an_entry_picked_after_its_list_was_replaced_is_not_gone_to() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        editor.set_quickfix_list(
            ":one",
            vec![
                qf_entry("a.txt", 1, "first"),
                qf_entry("b.txt", 1, "second"),
            ],
        );
        let effects = keys(&mut editor, ":Pick quickfix<CR>");
        let _ = publish(&mut editor, items(&effects));
        editor.set_quickfix_list(
            ":two",
            vec![
                qf_entry("c.txt", 1, "third"),
                qf_entry("d.txt", 1, "fourth"),
            ],
        );
        let effects = keys(&mut editor, "<Down><CR>");
        answer_reads(&mut editor, effects);
        assert_eq!(current_name(&editor), "a.txt");
        assert_eq!(
            message_text(&editor),
            "guru: the quickfix list has changed since it was picked from"
        );
    }

    #[test]
    fn ctrl_q_with_no_places_opens_no_window() {
        // Review finding L-4: an empty quickfix window opened and took the focus.
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let _ = keys(&mut editor, "\\/");
        let id = editor.picker().expect("a picker").id();
        let _ = keys(&mut editor, "zebra");
        let _ = keys(&mut editor, "<C-q>");
        exported(&mut editor, id, Vec::new(), false);
        assert_eq!(editor.window_ids().len(), 1);
        assert_eq!(current_name(&editor), "a.txt");
        assert_eq!(message_text(&editor), ":Pick grep zebra: 0 entries");
        assert_eq!(editor.quickfix_list().map(|l| l.len()), Some(0));
    }

    #[test]
    fn ctrl_q_says_when_the_list_holds_only_the_first_results() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        let _ = keys(&mut editor, "\\f");
        let id = editor.picker().expect("a picker").id();
        let _ = keys(&mut editor, "<C-q>");
        exported(
            &mut editor,
            id,
            vec![file_item("/test/c.rs", None, None)],
            true,
        );
        assert_eq!(
            message_text(&editor),
            format!("guru: the quickfix list holds the first {MAX_PICKER_EXPORT} results")
        );
        assert_eq!(editor.quickfix_list().map(|l| l.len()), Some(1));
    }

    #[test]
    fn ctrl_q_keeps_results_that_are_not_places_in_the_picker() {
        let mut editor = editor_with_files(files_config(), &["a.txt"]);
        for source in ["commands", "help"] {
            let effects = keys(&mut editor, &format!(":Pick {source}<CR>"));
            assert!(opened(&effects).is_some());
            let effects = keys(&mut editor, "<C-q>");
            assert!(
                !effects
                    .iter()
                    .any(|e| matches!(e, Effect::PickerExport { .. }))
            );
            assert_eq!(
                message_text(&editor),
                "guru: these results are not places in files"
            );
            assert!(editor.picker().is_some());
            let _ = keys(&mut editor, "<Esc>");
        }
    }
}
