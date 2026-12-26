//! Persistent undo (design §5.4, plan M9.1, `:help undo-persistence`).
//!
//! When the whole buffer has been written to its file, its undo tree goes to the persist
//! service with the BLAKE3 hash of what was written ([`Effect::SaveUndo`]). When a file has
//! been read, the service is asked for its undo file with the hash of what was read
//! ([`Effect::LoadUndo`]); it answers with the tree only if the hashes match and every change
//! of the tree applies to the text. The tree replaces the new, empty history unless the buffer
//! was changed meanwhile.
//!
//! No undo file is kept for a buffer whose 'undofile' is off, for a file on the persistence
//! skip list (D38, G26), for a buffer whose history holds text of a file on the skip list (it
//! was read from one and renamed with `:file`), or for a file too large to be hashed
//! (`[files] hash_limit_mib`).

use super::{Editor, MessageKind};
use crate::core::buffer::{Buffer, BufferId, BufferKind, Revision};
use crate::core::event::{Effect, UndoLoad, UndoRead, UndoSave};
use crate::core::options::{OptionContext, OptionId};
use crate::core::undo::UndoTree;

impl Editor {
    /// Returns `true` if `buf`'s history may be kept in an undo file: a file's buffer that is
    /// not on the skip list (nor may be, before the file service has said), with 'undofile'
    /// set.
    fn keeps_undo_file(&self, buf: &Buffer) -> bool {
        let context = OptionContext {
            window: None,
            buffer: Some(buf.options()),
        };
        buf.kind() == BufferKind::File
            && buf.location().is_some()
            && !buf.may_be_skip_listed()
            && self.options.flag(OptionId::UndoFile, context)
    }

    /// Asks for the undo file of a buffer whose file has just been read.
    pub(super) fn load_undo_file(&mut self, buffer: BufferId) {
        let Some(buf) = self.buffers.get(buffer) else {
            return;
        };
        if !self.keeps_undo_file(buf) {
            return;
        }
        let (Some(location), Some(hash)) = (
            buf.location().cloned(),
            buf.file().fingerprint.and_then(|f| f.hash),
        ) else {
            return;
        };
        self.effects.push(Effect::LoadUndo(Box::new(UndoLoad {
            buffer,
            revision: buf.revision(),
            location,
            hash,
            text: buf.text().clone(),
        })));
    }

    /// Keeps the undo tree of a buffer that has just been written whole to its own file,
    /// unchanged while it was written: its current state is the file's contents.
    pub(super) fn save_undo_file(&mut self, buffer: BufferId) {
        let Some(buf) = self.buffers.get(buffer) else {
            return;
        };
        if !self.keeps_undo_file(buf) {
            return;
        }
        // The tree always leads to the text: a change it did not record ('undolevels' below
        // 0) dropped the history before it (review M9 H-3).
        let tree = buf.undo_tree();
        if tree.has_pending() || tree.is_modified() {
            return;
        }
        let (Some(location), Some(hash)) = (
            buf.location().cloned(),
            buf.file().fingerprint.and_then(|f| f.hash),
        ) else {
            return;
        };
        // An empty tree removes an older undo file, which would no longer match. A history
        // with text of a file on the skip list is never kept (review M9 H-4).
        let tree = if buf.has_skip_listed_history() {
            UndoTree::new(self.undo_clock())
        } else {
            tree.clone()
        };
        self.effects.push(Effect::SaveUndo(Box::new(UndoSave {
            location,
            hash,
            tree,
        })));
    }

    /// Acts on the persist service's answer to [`Effect::LoadUndo`].
    pub(super) fn undo_read(&mut self, buffer: BufferId, revision: Revision, result: UndoRead) {
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        let name = buf.display_name();
        match result {
            UndoRead::None => {}
            UndoRead::Restored(mut tree) => {
                // Changes made while the undo file was read have a history of their own.
                let untouched = buf.revision() == revision
                    && buf.undo_tree().is_empty()
                    && !buf.undo_tree().has_pending()
                    && !buf.is_modified();
                if untouched {
                    tree.mark_restored();
                    *buf.undo_tree_mut() = *tree;
                }
            }
            UndoRead::Mismatch => self.info(format!(
                "\"{name}\" changed since its undo file was written; undo history discarded \
                 (see :help undo-persistence)"
            )),
            UndoRead::Newer => self.info(format!(
                "\"{name}\": the undo file was written by a newer guru and is left alone"
            )),
            UndoRead::Unusable(reason) => self.set_message(
                MessageKind::Error,
                format!("guru: the undo file of \"{name}\" cannot be used: {reason}"),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::core::buffer::{FileMetadata, Fingerprint};
    use crate::core::clock::ManualClock;
    use crate::core::editor::EditorConfig;
    use crate::core::editor::tests::{classify, keys};
    use crate::core::event::{Event, LoadedFile, ServiceMessage, WrittenFile};
    use crate::core::location::{EnvPath, Location};
    use crate::core::text::Text;

    const PATH: &str = "/test/file.txt";

    fn location() -> Location {
        Location::local(EnvPath::new(PATH).expect("path"))
    }

    fn fingerprint(n: u8) -> Fingerprint {
        Fingerprint {
            size: u64::from(n),
            modified: Some(i128::from(n)),
            hash: Some([n; 32]),
        }
    }

    /// Opens `PATH` holding `text`, read with hash `[hash; 32]`; returns the editor, the
    /// buffer, and the effects of reading the file.
    fn open(text: &str, hash: Option<u8>, skip: bool) -> (Editor, BufferId, Vec<Effect>) {
        open_with(EditorConfig::default(), text, hash, skip)
    }

    /// [`open`] with `config`.
    fn open_with(
        config: EditorConfig,
        text: &str,
        hash: Option<u8>,
        skip: bool,
    ) -> (Editor, BufferId, Vec<Effect>) {
        let clock = Arc::new(ManualClock::default());
        let mut editor = Editor::new(config, clock);
        let effects = editor.open(vec![location()]);
        let buffer = effects
            .iter()
            .find_map(|e| match e {
                Effect::LoadFile { buffer, .. } => Some(*buffer),
                _ => None,
            })
            .expect("a file is read");
        if skip {
            let _ = editor.handle(Event::Service(ServiceMessage::FileClassified {
                buffer,
                location: location(),
                skip_listed: true,
            }));
        } else {
            classify(&mut editor, buffer);
        }
        let effects = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(LoadedFile {
                text: Text::from(text),
                metadata: FileMetadata {
                    end_of_line: true,
                    fingerprint: Some(Fingerprint {
                        hash: hash.map(|n| [n; 32]),
                        ..fingerprint(1)
                    }),
                    ..FileMetadata::default()
                },
                bytes: u64::try_from(text.len()).expect("small"),
            }),
        }));
        (editor, buffer, effects)
    }

    fn load_request(effects: &[Effect]) -> Option<&UndoLoad> {
        effects.iter().find_map(|e| match e {
            Effect::LoadUndo(load) => Some(load.as_ref()),
            _ => None,
        })
    }

    fn save_request(effects: &[Effect]) -> Option<&UndoSave> {
        effects.iter().find_map(|e| match e {
            Effect::SaveUndo(save) => Some(save.as_ref()),
            _ => None,
        })
    }

    /// Writes the current buffer and answers the write with `hash`.
    fn write(editor: &mut Editor, hash: u8) -> Vec<Effect> {
        let effects = keys(editor, ":w<CR>");
        let request = effects
            .iter()
            .find_map(|e| match e {
                Effect::WriteFile(request) => Some(request.clone()),
                _ => None,
            })
            .expect("a write");
        editor.handle(Event::Service(ServiceMessage::FileWritten {
            buffer: request.buffer,
            revision: request.revision,
            location: request.location.clone(),
            result: Ok(WrittenFile {
                fingerprint: fingerprint(hash),
                bytes: 4,
                created: false,
                read_only: false,
            }),
        }))
    }

    #[test]
    fn writing_keeps_the_tree_with_the_hash_written() {
        let (mut editor, buffer, effects) = open("abc\n", Some(1), false);
        let load = load_request(&effects).expect("the undo file is asked for");
        assert_eq!(load.hash, [1; 32]);
        assert_eq!(load.location, location());
        assert_eq!(load.text, Text::from("abc\n"));
        keys(&mut editor, "xx");
        let effects = write(&mut editor, 2);
        let save = save_request(&effects).expect("the tree is kept");
        assert_eq!(save.hash, [2; 32]);
        assert_eq!(save.location, location());
        assert_eq!(save.tree.len(), 3);
        assert_eq!(
            Some(&save.tree),
            editor.buffer(buffer).map(Buffer::undo_tree)
        );
    }

    #[test]
    fn a_restored_tree_undoes_the_changes_of_an_earlier_session() {
        // The first session: two changes, written.
        let (mut first, _, _) = open("abc\n", Some(1), false);
        keys(&mut first, "xx");
        let tree = save_request(&write(&mut first, 2))
            .expect("kept")
            .tree
            .clone();
        // The second session reads the file as written.
        let (mut editor, buffer, effects) = open("c\n", Some(2), false);
        let load = load_request(&effects).expect("asked for").clone();
        assert!(tree.validate(&load.text).is_ok());
        editor.handle(Event::Service(ServiceMessage::UndoRead {
            buffer,
            revision: load.revision,
            result: UndoRead::Restored(Box::new(tree)),
        }));
        assert!(!editor.buffer(buffer).is_some_and(Buffer::is_modified));
        keys(&mut editor, "u");
        assert_eq!(
            editor.buffer(buffer).map(|b| b.text().contents()),
            Some("bc\n".to_string())
        );
        keys(&mut editor, "u");
        assert_eq!(
            editor.buffer(buffer).map(|b| b.text().contents()),
            Some("abc\n".to_string())
        );
        assert!(editor.buffer(buffer).is_some_and(Buffer::is_modified));
    }

    #[test]
    fn a_change_with_negative_undolevels_keeps_no_stale_history() {
        // Regression (review M9 H-3): the steps from before the change stayed, so `u` undid
        // into text they were not made for, and `:w` wrote them to the undo file with the hash
        // of text they do not lead to.
        let (mut editor, buffer, _) = open("abc\n", Some(1), false);
        keys(&mut editor, "xx:set undolevels=-1<CR>x");
        let text = |editor: &Editor| editor.buffer(buffer).map(|b| b.text().contents());
        assert_eq!(text(&editor).as_deref(), Some("\n"));
        keys(&mut editor, "u");
        assert_eq!(text(&editor).as_deref(), Some("\n"), "nothing to undo");
        keys(&mut editor, ":set undolevels=1000<CR>");
        let save = save_request(&write(&mut editor, 2))
            .expect("the old undo file is removed")
            .clone();
        assert!(save.tree.is_empty(), "{:?}", save.tree);
        assert!(!editor.buffer(buffer).is_some_and(Buffer::is_modified));
    }

    #[test]
    fn recovering_without_asking_keeps_the_files_undo_history() {
        // Regression (review M9 M-4): `guru -r` recovered the text before the undo file was
        // answered, which then no longer fitted and was dropped.
        let (mut first, _, _) = open("abc\n", Some(1), false);
        keys(&mut first, "xx");
        let tree = save_request(&write(&mut first, 2))
            .expect("kept")
            .tree
            .clone();
        let config = EditorConfig {
            recover: true,
            ..EditorConfig::default()
        };
        let (mut editor, buffer, effects) = open_with(config, "c\n", Some(2), false);
        let order: Vec<&str> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::LoadUndo(_) => Some("undo"),
                Effect::FindRecovery { explicit, .. } => {
                    assert!(explicit, "-r recovers without asking");
                    Some("recovery")
                }
                _ => None,
            })
            .collect();
        assert_eq!(order, ["undo", "recovery"], "answered in the order asked");
        let load = load_request(&effects).expect("asked for").clone();
        // The persist service answers in order.
        editor.handle(Event::Service(ServiceMessage::UndoRead {
            buffer,
            revision: load.revision,
            result: UndoRead::Restored(Box::new(tree)),
        }));
        editor.handle(Event::Service(ServiceMessage::RecoveryFound {
            buffer,
            explicit: true,
            found: Some(Box::new(crate::core::event::FoundRecovery {
                pid: 7,
                host: "box".to_string(),
                in_use: false,
                text: Some(Text::from("recovered\n")),
                fingerprint: Some(fingerprint(2)),
                lost: None,
                problem: None,
            })),
        }));
        let text = |editor: &Editor| editor.buffer(buffer).map(|b| b.text().contents());
        assert_eq!(text(&editor).as_deref(), Some("recovered\n"));
        let message = editor.message().map(|m| m.text.clone()).unwrap_or_default();
        assert!(message.starts_with("Recovery completed"), "{message}");
        keys(&mut editor, "u");
        assert_eq!(text(&editor).as_deref(), Some("c\n"));
        assert!(!editor.buffer(buffer).is_some_and(Buffer::is_modified));
        keys(&mut editor, "u");
        assert_eq!(
            text(&editor).as_deref(),
            Some("bc\n"),
            "the earlier session's"
        );
    }

    #[test]
    fn a_tree_that_arrives_after_a_change_is_not_used() {
        let (mut editor, buffer, effects) = open("abc\n", Some(1), false);
        let load = load_request(&effects).expect("asked for").clone();
        keys(&mut editor, "x");
        let before = editor.buffer(buffer).map(|b| b.undo_tree().clone());
        editor.handle(Event::Service(ServiceMessage::UndoRead {
            buffer,
            revision: load.revision,
            result: UndoRead::Restored(Box::new(UndoTree::new(Duration::ZERO))),
        }));
        assert_eq!(editor.buffer(buffer).map(|b| b.undo_tree().clone()), before);
    }

    #[test]
    fn a_mismatch_is_reported_with_the_help_topic() {
        let (mut editor, buffer, effects) = open("abc\n", Some(1), false);
        let load = load_request(&effects).expect("asked for").clone();
        editor.handle(Event::Service(ServiceMessage::UndoRead {
            buffer,
            revision: load.revision,
            result: UndoRead::Mismatch,
        }));
        let message = editor.message().map(|m| m.text.clone()).unwrap_or_default();
        assert!(message.contains(":help undo-persistence"), "{message}");
    }

    #[test]
    fn skip_listed_files_have_no_undo_file() {
        let (mut editor, _, effects) = open("abc\n", Some(1), true);
        assert!(load_request(&effects).is_none());
        keys(&mut editor, "x");
        assert!(save_request(&write(&mut editor, 2)).is_none());
    }

    #[test]
    fn a_skip_listed_files_history_stays_out_after_a_rename() {
        // Regression (review M9 H-4): `:file` to a name off the skip list, then `:w`, kept the
        // history, with the text deleted from the skip-listed file, in an undo file.
        let (mut editor, buffer, _) = open("password\nrest\n", Some(1), true);
        keys(&mut editor, "dd");
        let effects = keys(&mut editor, ":file /test/notes.txt<CR>");
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::ClassifyFile { .. }))
        );
        let notes = Location::local(EnvPath::new("/test/notes.txt").expect("path"));
        let _ = editor.handle(Event::Service(ServiceMessage::FileClassified {
            buffer,
            location: notes.clone(),
            skip_listed: false,
        }));
        assert!(editor.buffer(buffer).is_some_and(|b| !b.is_skip_listed()));
        let effects = keys(&mut editor, ":w!<CR>");
        let request = effects
            .iter()
            .find_map(|e| match e {
                Effect::WriteFile(request) => Some(request.clone()),
                _ => None,
            })
            .expect("a write");
        let effects = editor.handle(Event::Service(ServiceMessage::FileWritten {
            buffer: request.buffer,
            revision: request.revision,
            location: request.location.clone(),
            result: Ok(WrittenFile {
                fingerprint: fingerprint(2),
                bytes: 5,
                created: false,
                read_only: false,
            }),
        }));
        let save = save_request(&effects).expect("an older undo file of the name is removed");
        assert_eq!(save.location, notes);
        assert!(save.tree.is_empty(), "{:?}", save.tree);
        // The history still holds the deleted text until the file is read again.
        assert!(
            editor
                .buffer(buffer)
                .is_some_and(Buffer::has_skip_listed_history)
        );
    }

    #[test]
    fn noundofile_and_unhashed_files_have_no_undo_file() {
        let (mut editor, _, _) = open("abc\n", Some(1), false);
        keys(&mut editor, ":setlocal noundofile<CR>x");
        assert!(save_request(&write(&mut editor, 2)).is_none());
        let (mut editor, _, effects) = open("abc\n", None, false);
        assert!(load_request(&effects).is_none());
        keys(&mut editor, "x");
        let effects = keys(&mut editor, ":w<CR>");
        let request = effects
            .iter()
            .find_map(|e| match e {
                Effect::WriteFile(request) => Some(request.clone()),
                _ => None,
            })
            .expect("a write");
        let effects = editor.handle(Event::Service(ServiceMessage::FileWritten {
            buffer: request.buffer,
            revision: request.revision,
            location: request.location.clone(),
            result: Ok(WrittenFile {
                fingerprint: Fingerprint {
                    hash: None,
                    ..fingerprint(2)
                },
                bytes: 4,
                created: false,
                read_only: false,
            }),
        }));
        assert!(save_request(&effects).is_none());
    }

    /// Replaces numbers in `value` with extreme ones, as a damaged or hostile undo file could
    /// hold: the `pick`s choose which numbers change and to what. With `all` false, only the
    /// numbers that validation cannot check against the text change: cursor positions, times,
    /// and write numbers; and the highest sequence number, which a tree whose numbers ran out
    /// once had at `u64::MAX` (review M9 H-1).
    fn tamper(
        value: &mut serde_json::Value,
        picks: &mut impl Iterator<Item = (bool, usize)>,
        all: bool,
    ) {
        const EXTREMES: &[u64] = &[0, 1, 2, 3, 7, 100, 999_999_999, u32::MAX as u64, u64::MAX];
        match value {
            serde_json::Value::Number(number) if all => {
                if let Some((true, pick)) = picks.next() {
                    let extreme = EXTREMES.get(pick % EXTREMES.len()).copied().unwrap_or(0);
                    *number = serde_json::Number::from(extreme);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    tamper(item, picks, all);
                }
            }
            serde_json::Value::Object(fields) => {
                for (key, field) in fields.iter_mut() {
                    let unchecked = matches!(
                        key.as_str(),
                        "cursor" | "time" | "save_nr" | "save_nr_last" | "last_seq"
                    );
                    tamper(field, picks, all || unchecked);
                }
            }
            _ => {}
        }
    }

    proptest::proptest! {
        /// A tree from an undo file whose numbers were changed (cursor positions, times,
        /// sequence numbers, write numbers) is either refused by validation, as
        /// `persist::undo::load` refuses it, or works: undoing, redoing, and moving through
        /// time never panic (plan M9.5).
        #[test]
        fn a_tampered_undo_file_never_breaks_undo(
            picks in proptest::collection::vec((proptest::bool::weighted(0.3), 0usize..64), 0..200),
            all in proptest::bool::weighted(0.2),
            commands in proptest::collection::vec(proptest::sample::select(vec![
                "u", "<C-r>", "5u", "9<C-r>", "g-", "g+", "3g-", "U", ":undo 0<CR>",
                ":undo 3<CR>", ":undo 99<CR>", ":undolist<CR>", ":earlier 1f<CR>",
                ":later 1f<CR>", ":earlier 10s<CR>", ":later 10s<CR>", ":earlier 1d<CR>",
                ":later 99d<CR>", "jx", "Gdd", "ix<Esc>", ":w<CR>",
            ]), 1..8),
        ) {
            // The first session: changes on several lines, with the cursor moving, written.
            let (mut first, _, _) = open("one\ntwo\nthree\n", Some(1), false);
            keys(&mut first, "xjjxkdd");
            write(&mut first, 2);
            keys(&mut first, "uix<Esc>Gp");
            let tree = save_request(&write(&mut first, 3)).expect("kept").tree.clone();
            let mut json = serde_json::to_value(&tree).expect("encodes");
            tamper(&mut json, &mut picks.into_iter(), all);
            let Ok(tree) = serde_json::from_value::<UndoTree>(json) else {
                return Ok(());
            };
            let text = first
                .buffer(first.window.buffer())
                .map(|b| b.text().contents())
                .unwrap_or_default();
            let (mut editor, buffer, effects) = open(&text, Some(3), false);
            let load = load_request(&effects).expect("asked for").clone();
            if tree.validate(&load.text).is_err() {
                return Ok(());
            }
            editor.handle(Event::Service(ServiceMessage::UndoRead {
                buffer,
                revision: load.revision,
                result: UndoRead::Restored(Box::new(tree)),
            }));
            for command in commands {
                keys(&mut editor, command);
                if editor.output().is_some() {
                    keys(&mut editor, "<Esc>");
                }
            }
        }
    }
}
