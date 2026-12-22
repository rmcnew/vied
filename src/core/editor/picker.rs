//! The fuzzy finder (design §14.2, plan M3.8): `:Pick {source}`, the `picker.*` actions,
//! and the keys of the picker, which covers the windows while it is open.
//!
//! The editor keeps the query, the selection, and the preview ([`PickerState`]); the picker
//! service gathers the items, matches them, and publishes the best
//! ([`ServiceMessage::PickerResults`](crate::core::event::ServiceMessage::PickerResults)).
//! Typed keys are never mapped while the picker is open: they edit the query, move the
//! selection, or pick. Buffers are previewed from their text; other files are read by the
//! service.

use std::sync::Arc;

use crate::core::buffer::{Buffer, BufferId, LoadState};
use crate::core::event::Effect;
use crate::core::ex::commands;
use crate::core::keymap::{Key, KeyInput, NamedAction};
use crate::core::location::{EnvId, Location};
use crate::core::picker::{
    PickTarget, PickerFeed, PickerItem, PickerLayout, PickerResults, PickerSource, PickerState,
    Preview, PreviewRequest, preview_range,
};
use crate::core::state::{RECENT_FILES_LIMIT, SavedRecentFile};
use crate::core::text::{ByteCol, LineIdx, Position};

use super::Editor;
use super::excmd::ExCall;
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
            format!("vied: :Pick needs a source: {}", names.join(", "))
        } else {
            format!(
                "vied: unknown picker source: {name} (sources: {})",
                names.join(", ")
            )
        };
        self.error(text);
        self.fail();
    }

    /// Opens a picker over `source`, replacing one that is open.
    pub(super) fn open_picker(&mut self, source: PickerSource) {
        let feed = match source {
            PickerSource::Files | PickerSource::Grep => {
                let Some(root) = self.current_dir().cloned() else {
                    self.error("vied: there is no working directory to pick from");
                    self.fail();
                    return;
                };
                let root = Location {
                    env: EnvId::Local,
                    path: root,
                };
                if source == PickerSource::Files {
                    // `git ls-files` runs only in trusted projects (design A12); vied has no
                    // trusted projects yet.
                    PickerFeed::Files {
                        root,
                        trusted: false,
                    }
                } else {
                    PickerFeed::Grep { root }
                }
            }
            PickerSource::Buffers => PickerFeed::Items(self.buffer_items()),
            PickerSource::Recent => PickerFeed::Items(self.recent_items()),
            PickerSource::Commands => PickerFeed::Items(self.command_items()),
            PickerSource::Help => PickerFeed::Items(self.help_items()),
        };
        self.close_picker();
        self.next_picker = self.next_picker.wrapping_add(1);
        let id = self.next_picker;
        self.picker = Some(PickerState::new(id, source));
        self.effects.push(Effect::PickerOpen { id, feed });
        self.redraw = true;
    }

    /// Closes the picker, if it is open.
    pub(super) fn close_picker(&mut self) {
        if let Some(picker) = self.picker.take() {
            self.effects.push(Effect::PickerClose { id: picker.id() });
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
        self.effects.push(Effect::PickerQuery { id, query });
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
            PickTarget::File { location, line, .. } => {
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
            PickTarget::Command(_) | PickTarget::Action(_) | PickTarget::Help(_) => Preview {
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
        let Some(target) = self
            .picker
            .as_ref()
            .and_then(|p| p.selected_item())
            .map(|item| item.item.target.clone())
        else {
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
                        self.picked_position = Some((buffer, position));
                    } else {
                        self.set_cursor_position(position);
                    }
                }
            }
            PickTarget::Buffer(buffer) => {
                if self.window_for_opening(how) {
                    self.goto_buffer(buffer, false);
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
        }
        self.redraw = true;
    }

    /// A file picked from live grep was read: the cursor goes to the line picked.
    pub(super) fn go_to_picked_position(&mut self, buffer: BufferId) {
        let Some((_, position)) = self.picked_position.take_if(|(b, _)| *b == buffer) else {
            return;
        };
        if self.window.buffer() == buffer {
            self.set_cursor_position(position);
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
            "vied: :Pick needs a source: files, buffers, recent, grep, commands, help"
        );
        let _ = keys(&mut editor, ":Pick symbols<CR>");
        assert!(message_text(&editor).starts_with("vied: unknown picker source: symbols"));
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
}
