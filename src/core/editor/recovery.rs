//! Crash recovery in the core (design §5.7, `:help :recover`).
//!
//! Every transaction applied to a buffer is queued on it; after each event the editor hands
//! them to the persist service as one journal batch per buffer, with an O(1) clone of the text
//! for snapshots. When a file is opened the editor asks whether recovery data exists, and asks
//! the user what to do with it (Vim's E325 dialog).

use std::time::Duration;

use crate::core::buffer::{BufferId, Fingerprint, LoadState};
use crate::core::event::{Effect, FoundRecovery, JournalBatch};
use crate::core::location::Location;
use crate::core::options::{OptionId, OptionValue};
use crate::core::text::{ByteIdx, Edit, Text};

use super::files::{PromptChoice, PromptPurpose};
use super::{Editor, MessageKind, Prompt};

/// How often the warning about unprotected edits may repeat.
const UNPROTECTED_WARNING_INTERVAL: Duration = Duration::from_secs(60);

impl Editor {
    /// Turns the transactions applied while handling an event into journal batches. Buffers
    /// without a file have no recovery data. A buffer's transactions wait until its file has
    /// been classified, so that text from a file on the skip list never reaches persistent
    /// storage (G26).
    pub(super) fn collect_journal(&mut self) {
        for (buffer, buf) in &mut self.buffers {
            if !buf.has_journal() || (buf.location().is_some() && !buf.is_classified()) {
                continue;
            }
            let (records, seq) = buf.take_journal();
            let Some(location) = buf.location().cloned() else {
                continue;
            };
            self.effects.push(Effect::Journal(Box::new(JournalBatch {
                buffer,
                location,
                fingerprint: buf.file().fingerprint,
                records,
                text: buf.text().clone(),
                seq,
                resync: false,
                skip_listed: buf.is_skip_listed(),
            })));
        }
    }

    /// Removes the recovery data this session wrote for a buffer: it was saved, or its changes
    /// were discarded. Data left by another session stays until the buffer's first change
    /// replaces it, or until the user deletes it.
    pub(super) fn remove_recovery(&mut self, buffer: BufferId) {
        self.remove_recovery_data(buffer, false);
    }

    fn remove_recovery_data(&mut self, buffer: BufferId, found: bool) {
        if let Some(buf) = self.buffers.get_mut(buffer) {
            // Transactions not yet journaled belong to the data being removed.
            let _ = buf.take_journal();
        }
        self.effects.push(Effect::RemoveRecovery { buffer, found });
    }

    /// Records whether a buffer's file is on the persistence skip list.
    ///
    /// A buffer with changes whose file got another name (`:file {name}`, a rename in the
    /// file tree) had its edits journaled under the old name, and its new name was not
    /// journaled while unclassified. A batch for the new name, even with no records, makes
    /// the persist service write a snapshot there and drop the data of the old name, so that
    /// the changes can be recovered under the name the buffer now has.
    pub(super) fn file_classified(&mut self, buffer: BufferId, location: &Location, skip: bool) {
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        if buf.location() != Some(location) {
            return;
        }
        let first = !buf.is_classified();
        buf.set_skip_listed(skip);
        // Transactions waiting to be journaled go out with the new name at the end of this
        // event anyway.
        if !first || !buf.is_modified() || buf.has_journal() {
            return;
        }
        let (records, seq) = buf.take_journal();
        self.effects.push(Effect::Journal(Box::new(JournalBatch {
            buffer,
            location: location.clone(),
            fingerprint: buf.file().fingerprint,
            records,
            text: buf.text().clone(),
            seq,
            resync: false,
            skip_listed: skip,
        })));
    }

    /// Asks for recovery data once a buffer's file has been read (or found missing).
    pub(super) fn find_recovery(&mut self, buffer: BufferId) {
        let Some((location, skip_listed)) = self
            .buffers
            .get(buffer)
            .and_then(|b| Some((b.location().cloned()?, b.is_skip_listed())))
        else {
            return;
        };
        let explicit = self.recover_on_load.take_if(|b| *b == buffer).is_some();
        self.effects.push(Effect::FindRecovery {
            buffer,
            location,
            explicit,
            skip_listed,
        });
    }

    /// `:recover`, `:recover!`, and `:recover {file}` (`:help :recover`).
    pub(super) fn recover_command(&mut self, force: bool, file: Option<&str>) {
        if let Some(name) = file {
            let before = self.window.buffer();
            self.edit_command(force, Some(name));
            if self.failed && self.window.buffer() == before {
                return;
            }
        }
        let buffer = self.window.buffer();
        let Some(buf) = self.buffers.get(buffer) else {
            return;
        };
        if buf.location().is_none() {
            self.error("E32: No file name");
            return;
        }
        if file.is_none() && buf.is_modified() && !force {
            self.error("E37: No write since last change (add ! to override)");
            return;
        }
        match buf.load_state() {
            LoadState::Loaded | LoadState::New | LoadState::Failed => {
                self.recover_on_load = Some(buffer);
                self.find_recovery(buffer);
            }
            LoadState::NotLoaded | LoadState::Loading { .. } => {
                self.recover_on_load = Some(buffer);
            }
            LoadState::NoFile => self.error("E32: No file name"),
        }
    }

    /// Acts on the persist service's answer to [`Effect::FindRecovery`].
    pub(super) fn recovery_found(
        &mut self,
        buffer: BufferId,
        explicit: bool,
        found: Option<Box<FoundRecovery>>,
    ) {
        let Some(name) = self.buffers.get(buffer).map(|b| b.display_name()) else {
            return;
        };
        let Some(found) = found else {
            if explicit {
                self.error(format!("E305: No recovery data found for \"{name}\""));
            }
            return;
        };
        if buffer != self.window.buffer() {
            // Asked about again when a window showing the buffer is entered (`-o`, `-O`, and
            // `-p` read the files of the other windows too).
            if let Some(buf) = self.buffers.get_mut(buffer) {
                buf.set_recovery_unasked(true);
            }
            return;
        }
        if let Some(problem) = &found.problem {
            self.set_message(
                MessageKind::Error,
                format!("vied: the recovery data for \"{name}\" cannot be used: {problem}"),
            );
            return;
        }
        let owner = format!("process {} on host {}", found.pid, found.host);
        if found.in_use {
            if explicit {
                self.error(format!(
                    "E325: \"{name}\" is being edited by another vied ({owner})"
                ));
                return;
            }
            let choices = choices(&[("Open Read-Only", 'o'), ("Edit anyway", 'e'), ("Quit", 'q')]);
            self.ask(
                Prompt {
                    message: format!(
                        "E325: ATTENTION\nAnother vied ({owner}) is editing \"{name}\".\n\
                         Its edits and yours would overwrite each other."
                    ),
                    choices,
                },
                PromptPurpose::InUse { buffer },
            );
            return;
        }
        let Some(text) = found.text else {
            return;
        };
        let mut message = vec![
            "E325: ATTENTION".to_string(),
            format!("Found recovery data for \"{name}\", made by {owner}."),
        ];
        message.push(match found.lost {
            None => "It holds every edit.".to_string(),
            Some(lost) => format!(
                "{} edits ({} bytes) after a damaged record were lost.",
                lost.records, lost.bytes
            ),
        });
        if self.changed_since(buffer, found.fingerprint) {
            message.push(
                "WARNING: the file has changed since the recovery data was made.".to_string(),
            );
        }
        if explicit {
            self.recover_text(buffer, &text);
            return;
        }
        self.recovered = Some((buffer, text));
        let choices = choices(&[
            ("Open without recovering", 'o'),
            ("Recover", 'r'),
            ("Delete it", 'd'),
            ("Show differences", 's'),
        ]);
        self.ask(
            Prompt {
                message: message.join("\n"),
                choices,
            },
            PromptPurpose::Recovery { buffer },
        );
    }

    /// Acts on the answer to a question about recovery data.
    pub(super) fn recovery_answer(&mut self, purpose: PromptPurpose, picked: usize) {
        match purpose {
            PromptPurpose::Recovery { buffer } => {
                let recovered = self.recovered.take_if(|(b, _)| *b == buffer);
                match (picked, recovered) {
                    (1, Some((_, text))) => self.recover_text(buffer, &text),
                    (2, _) => {
                        self.remove_recovery_data(buffer, true);
                        self.info("Recovery data deleted");
                    }
                    (3, Some((_, text))) => self.show_recovery_differences(buffer, text),
                    // Kept until this buffer is changed, which replaces it.
                    _ => {}
                }
            }
            PromptPurpose::InUse { buffer } => match picked {
                0 => {
                    if let Some(buf) = self.buffers.get_mut(buffer) {
                        let _ = buf
                            .options_mut()
                            .set(OptionId::ReadOnly, OptionValue::Bool(true));
                    }
                }
                2 => self.quit(false),
                // Edit anyway: the persist service reports the edits as unprotected.
                _ => {}
            },
            PromptPurpose::FileChanged { .. }
            | PromptPurpose::BackwardsRange { .. }
            | PromptPurpose::TreeDelete { .. }
            | PromptPurpose::Trust { .. }
            | PromptPurpose::LspMessage { .. }
            | PromptPurpose::Agent(_) => {}
        }
    }

    /// "Show differences": compares the file with the recovered text in diff mode, the
    /// recovered text on the left in a read-only buffer, from which `do` takes changes. As
    /// with "Open without recovering", the recovery data stays until the buffer is changed.
    fn show_recovery_differences(&mut self, buffer: BufferId, text: Text) {
        if buffer != self.window.buffer() {
            return;
        }
        let Some(name) = self.buffers.get(buffer).map(|b| b.display_name()) else {
            return;
        };
        self.open_diff_base(&format!("[recovered] {name}"), text);
        self.info("The recovered text is on the left; do takes a change from it");
    }

    /// Replaces the buffer's text with recovered text, as one undo step.
    fn recover_text(&mut self, buffer: BufferId, text: &Text) {
        if buffer != self.window.buffer() {
            return;
        }
        let Some(old) = self.text().map(Text::len_bytes) else {
            return;
        };
        self.leave_visual_quietly();
        self.commit_undo();
        let _ = self.apply_edits(vec![Edit::new(
            ByteIdx::ZERO..ByteIdx::new(old),
            text.contents(),
        )]);
        self.commit_undo();
        let line = self.window.cursor().line;
        let last = self.text().map_or(line, Text::last_line);
        self.move_to_line(line.min(last), true);
        self.info("Recovery completed. You should check if everything is OK.");
    }

    /// Returns `true` if the file read into `buffer` differs from the one the recovery data was
    /// made from.
    fn changed_since(&self, buffer: BufferId, then: Option<Fingerprint>) -> bool {
        let now = self.buffers.get(buffer).and_then(|b| b.file().fingerprint);
        match (then, now) {
            (None, None) => false,
            (Some(then), Some(now)) => {
                if then.size != now.size {
                    return true;
                }
                match (then.hash, now.hash) {
                    (Some(a), Some(b)) => a != b,
                    _ => then.modified != now.modified,
                }
            }
            _ => true,
        }
    }

    /// Records whether a buffer's edits are protected; a problem is shown at once, then at
    /// most once a minute while it lasts.
    pub(super) fn recovery_status(&mut self, buffer: BufferId, problem: Option<String>) {
        let now = self.clock.now();
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        let was = buf.is_unprotected();
        buf.set_unprotected(problem.is_some());
        let name = buf.display_name();
        self.redraw = true;
        let Some(problem) = problem else {
            return;
        };
        let due = !was
            || self
                .unprotected_warned
                .is_none_or(|at| now.saturating_sub(at) >= UNPROTECTED_WARNING_INTERVAL);
        if due {
            self.unprotected_warned = Some(now);
            // A warning from a background service fails no command.
            self.set_message(
                MessageKind::Error,
                format!("vied: edits to \"{name}\" are not protected from a crash: {problem}"),
            );
        }
    }
}

fn choices(items: &[(&str, char)]) -> Vec<PromptChoice> {
    items
        .iter()
        .map(|(label, key)| PromptChoice {
            label: (*label).to_string(),
            key: *key,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::core::buffer::FileMetadata;
    use crate::core::clock::ManualClock;
    use crate::core::editor::EditorConfig;
    use crate::core::editor::tests::keys;
    use crate::core::event::{Event, LoadedFile, LostEdits, ServiceMessage};
    use crate::core::location::EnvPath;

    const PATH: &str = "/test/file.txt";

    fn location(path: &str) -> Location {
        Location::local(EnvPath::new(path).expect("path"))
    }

    fn fingerprint(n: u8) -> Fingerprint {
        Fingerprint {
            size: u64::from(n),
            modified: Some(i128::from(n)),
            hash: Some([n; 32]),
        }
    }

    /// Opens `PATH` holding `text`; returns the editor, its clock, the buffer, and the
    /// effects of reading the file.
    fn open_with(
        config: EditorConfig,
        text: &str,
    ) -> (Editor, Arc<ManualClock>, BufferId, Vec<Effect>) {
        let clock = Arc::new(ManualClock::default());
        let mut editor = Editor::new(config, clock.clone());
        let effects = editor.open(vec![location(PATH)]);
        let buffer = effects
            .iter()
            .find_map(|e| match e {
                Effect::LoadFile { buffer, .. } => Some(*buffer),
                _ => None,
            })
            .expect("a file is read");
        crate::core::editor::tests::classify(&mut editor, buffer);
        let effects = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(LoadedFile {
                text: Text::from(text),
                metadata: FileMetadata {
                    end_of_line: true,
                    fingerprint: Some(fingerprint(1)),
                    ..FileMetadata::default()
                },
                bytes: u64::try_from(text.len()).expect("small"),
            }),
        }));
        (editor, clock, buffer, effects)
    }

    fn open(text: &str) -> (Editor, BufferId) {
        let (editor, _, buffer, _) = open_with(EditorConfig::default(), text);
        (editor, buffer)
    }

    fn found(text: &str) -> Box<FoundRecovery> {
        Box::new(FoundRecovery {
            pid: 77,
            host: "box".to_string(),
            in_use: false,
            text: Some(Text::from(text)),
            fingerprint: Some(fingerprint(1)),
            lost: None,
            problem: None,
        })
    }

    fn answer(
        editor: &mut Editor,
        buffer: BufferId,
        explicit: bool,
        found: Option<Box<FoundRecovery>>,
    ) -> Vec<Effect> {
        editor.handle(Event::Service(ServiceMessage::RecoveryFound {
            buffer,
            explicit,
            found,
        }))
    }

    fn text(editor: &Editor) -> String {
        editor
            .current_buffer()
            .map(|b| b.text().contents())
            .unwrap_or_default()
    }

    fn message(editor: &Editor) -> String {
        super::super::tests::shown_message(editor).unwrap_or_default()
    }

    fn journals(effects: &[Effect]) -> Vec<&JournalBatch> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Journal(batch) => Some(&**batch),
                _ => None,
            })
            .collect()
    }

    fn find_request(effects: &[Effect]) -> Option<(bool, bool)> {
        effects.iter().find_map(|e| match e {
            Effect::FindRecovery {
                explicit,
                skip_listed,
                ..
            } => Some((*explicit, *skip_listed)),
            _ => None,
        })
    }

    #[test]
    fn recovery_data_of_a_file_in_another_window_is_asked_about_when_it_is_entered() {
        // Regression (review H-1): with `-o`, the answer for the second window's file came
        // while the first window was current and was dropped, and nothing asked again.
        use crate::core::editor::Arrangement;
        use crate::core::editor::tests::{answer_reads, files_config};
        let mut editor = Editor::new(files_config(), Arc::new(ManualClock::default()));
        let locations = ["a.txt", "b.txt"]
            .iter()
            .map(|name| Location::local(EnvPath::new(format!("/test/{name}")).expect("path")))
            .collect();
        let effects = editor.open(locations);
        answer_reads(&mut editor, effects);
        let effects = editor.arrange(Arrangement::Stacked, None);
        answer_reads(&mut editor, effects);
        let b = editor
            .buffers
            .iter()
            .find(|(_, buf)| buf.display_name().ends_with("b.txt"))
            .map(|(id, _)| id)
            .expect("b.txt has a buffer");
        assert_ne!(editor.window().buffer(), b);
        let _ = answer(&mut editor, b, false, Some(found("recovered")));
        assert!(
            editor.prompt().is_none(),
            "not asked while another file is shown"
        );
        let effects = keys(&mut editor, "<C-w>j");
        assert_eq!(editor.window().buffer(), b);
        assert_eq!(find_request(&effects), Some((false, false)));
        let _ = answer(&mut editor, b, false, Some(found("recovered")));
        let prompt = editor.prompt().expect("the recovery question");
        assert!(
            prompt.message.starts_with("E325: ATTENTION"),
            "{}",
            prompt.message
        );
        let _ = keys(&mut editor, "o");
        // Asked once: entering the window again does not ask again.
        let effects = keys(&mut editor, "<C-w>k<C-w>j");
        assert_eq!(find_request(&effects), None);
    }

    #[test]
    fn a_buffer_with_changes_is_journaled_under_its_new_name_once_classified() {
        // Regression (M3 review C-1): after a rename, the changes stayed journaled under the
        // old name until the next edit, so a crash left them where the new name never finds
        // them.
        let (mut editor, buffer) = open("abc");
        let effects = keys(&mut editor, "x");
        assert_eq!(journals(&effects).len(), 1);
        let effects = keys(&mut editor, ":file /test/renamed.txt<CR>");
        assert!(journals(&effects).is_empty(), "not before it is classified");
        let renamed = location("/test/renamed.txt");
        let effects = editor.handle(Event::Service(ServiceMessage::FileClassified {
            buffer,
            location: renamed.clone(),
            skip_listed: false,
        }));
        let batches = journals(&effects);
        let batch = batches.first().expect("a batch for the new name");
        assert_eq!(batches.len(), 1);
        assert_eq!(batch.location, renamed);
        assert!(batch.records.is_empty(), "the text goes as a snapshot");
        assert_eq!(batch.text.contents(), "bc");
        assert_eq!(batch.seq, 1);
        // Told again, or for a buffer without changes, nothing more is written.
        let effects = editor.handle(Event::Service(ServiceMessage::FileClassified {
            buffer,
            location: renamed,
            skip_listed: false,
        }));
        assert!(journals(&effects).is_empty());
        let (mut editor, buffer) = open("abc");
        let _ = keys(&mut editor, ":file /test/clean.txt<CR>");
        let effects = editor.handle(Event::Service(ServiceMessage::FileClassified {
            buffer,
            location: location("/test/clean.txt"),
            skip_listed: false,
        }));
        assert!(journals(&effects).is_empty());
    }

    #[test]
    fn reading_a_file_asks_for_its_recovery_data() {
        let (_, _, _, effects) = open_with(EditorConfig::default(), "abc");
        assert_eq!(find_request(&effects), Some((false, false)));
        // `vied -r FILE`: the request is explicit.
        let recover = EditorConfig {
            recover: true,
            ..EditorConfig::default()
        };
        let (_, _, _, effects) = open_with(recover, "abc");
        assert_eq!(find_request(&effects), Some((true, false)));
    }

    #[test]
    fn each_event_journals_its_transactions_once() {
        let (mut editor, buffer) = open("abc");
        let effects = keys(&mut editor, "x");
        let batches = journals(&effects);
        assert_eq!(batches.len(), 1);
        let batch = batches.first().expect("one batch");
        assert_eq!(
            (batch.buffer, batch.seq, batch.records.len()),
            (buffer, 1, 1)
        );
        assert_eq!(batch.text.contents(), "bc");
        assert_eq!(batch.fingerprint, Some(fingerprint(1)));
        assert!(!batch.resync && !batch.skip_listed);
        // Moving the cursor changes nothing, so nothing is journaled.
        assert!(journals(&keys(&mut editor, "l")).is_empty());
        let effects = keys(&mut editor, "ihi<Esc>");
        let seqs: Vec<u64> = journals(&effects).iter().map(|b| b.seq).collect();
        assert_eq!(seqs, [2, 3]);
    }

    #[test]
    fn the_skip_list_flag_follows_the_classification_of_the_buffers_own_file() {
        let (mut editor, buffer) = open("abc");
        let classify = |path: &str| {
            Event::Service(ServiceMessage::FileClassified {
                buffer,
                location: location(path),
                skip_listed: true,
            })
        };
        // A write to another file says nothing about this buffer's.
        let _ = editor.handle(classify("/other"));
        assert!(
            journals(&keys(&mut editor, "x"))
                .iter()
                .all(|b| !b.skip_listed)
        );
        let _ = editor.handle(classify(PATH));
        assert!(
            journals(&keys(&mut editor, "x"))
                .iter()
                .all(|b| b.skip_listed)
        );
    }

    #[test]
    fn a_buffer_is_journaled_only_once_its_file_is_classified() {
        // Regression: text typed after `:w {file}` named a buffer was journaled to persistent
        // storage before the file service said the file is on the skip list.
        let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
        let buffer = editor.window().buffer();
        assert!(journals(&keys(&mut editor, "isecret<Esc>")).is_empty());
        let effects = keys(&mut editor, ":w /tmp/key.txt<CR>");
        assert!(effects.iter().any(|e| matches!(e, Effect::WriteFile(_))));
        assert!(
            journals(&keys(&mut editor, "x")).is_empty(),
            "held until the file is classified"
        );
        let effects = editor.handle(Event::Service(ServiceMessage::FileClassified {
            buffer,
            location: location("/tmp/key.txt"),
            skip_listed: true,
        }));
        let batches = journals(&effects);
        assert_eq!(batches.len(), 1);
        let batch = batches.first().expect("one batch");
        assert!(batch.skip_listed);
        assert_eq!(batch.records.len(), 1, "the held change");
        assert_eq!(batch.text.contents(), "secre");
    }

    #[test]
    fn a_file_not_yet_classified_may_be_on_the_skip_list() {
        let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
        let effects = editor.open(vec![location(PATH)]);
        let buffer = effects
            .iter()
            .find_map(|e| match e {
                Effect::LoadFile { buffer, .. } => Some(*buffer),
                _ => None,
            })
            .expect("a file is read");
        assert!(
            editor
                .buffer(buffer)
                .is_some_and(crate::core::buffer::Buffer::may_be_skip_listed),
            "not classified yet"
        );
        let _ = editor.handle(Event::Service(ServiceMessage::FileClassified {
            buffer,
            location: location(PATH),
            skip_listed: false,
        }));
        assert!(
            !editor
                .buffer(buffer)
                .is_some_and(crate::core::buffer::Buffer::may_be_skip_listed)
        );
    }

    #[test]
    fn abandoned_data_is_offered_and_recovered_as_one_undo_step() {
        let (mut editor, buffer) = open("old");
        let _ = answer(&mut editor, buffer, false, Some(found("new\ntext")));
        let prompt = editor.prompt().expect("a question");
        assert!(
            prompt.message.starts_with("E325: ATTENTION\n"),
            "{}",
            prompt.message
        );
        assert!(
            prompt.message.contains("process 77 on host box"),
            "{}",
            prompt.message
        );
        assert!(
            prompt.message.contains("It holds every edit."),
            "{}",
            prompt.message
        );
        assert!(!prompt.message.contains("WARNING"), "{}", prompt.message);
        assert_eq!(
            prompt.choices_line(),
            "[O]pen without recovering, (R)ecover, (D)elete it, (S)how differences: "
        );
        let effects = keys(&mut editor, "r");
        assert!(editor.prompt().is_none());
        assert_eq!(text(&editor), "new\ntext");
        assert!(message(&editor).starts_with("Recovery completed."));
        // The recovered text replaces the data on its first journal batch.
        assert_eq!(journals(&effects).len(), 1);
        let _ = keys(&mut editor, "u");
        assert_eq!(text(&editor), "old");
    }

    #[test]
    fn show_differences_compares_the_file_with_the_recovered_text() {
        // Plan M6.5: "Show differences in diff mode" in the recovery prompt.
        let (mut editor, buffer) = open("one\ntwo");
        let _ = answer(&mut editor, buffer, false, Some(found("one\nTWO\nthree")));
        assert_eq!(
            editor.prompt().expect("a question").choices_line(),
            "[O]pen without recovering, (R)ecover, (D)elete it, (S)how differences: "
        );
        let effects = keys(&mut editor, "s");
        assert!(editor.prompt().is_none());
        assert_eq!(
            editor.window().buffer(),
            buffer,
            "the file's window stays current"
        );
        assert_eq!(text(&editor), "one\ntwo");
        assert_eq!(
            message(&editor),
            "The recovered text is on the left; do takes a change from it"
        );
        assert!(editor.in_diff(buffer));
        let recovered = editor
            .buffers()
            .find(|b| b.kind() == crate::core::buffer::BufferKind::DiffBase)
            .expect("the recovered text's buffer");
        assert_eq!(recovered.text().contents(), "one\nTWO\nthree");
        assert_eq!(editor.buffer_name(recovered), "[recovered] /test/file.txt");
        let recovered = recovered.id();
        assert!(editor.in_diff(recovered));
        // The data stays until the buffer is changed.
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::RemoveRecovery { .. }))
        );
        // `do` takes a change from the recovered text.
        let mut effects = keys(&mut editor, "]cdo");
        while let Some(effect) = effects.pop() {
            if let Effect::Diff(job) = effect {
                let done = crate::core::diff::run_job(&job);
                effects.extend(
                    editor.handle(Event::Service(ServiceMessage::DiffDone(Box::new(done)))),
                );
            }
        }
        assert_eq!(text(&editor), "one\nTWO\nthree");
    }

    #[test]
    fn lost_edits_and_a_changed_file_are_named_in_the_question() {
        let (mut editor, buffer) = open("old");
        let mut data = found("new");
        data.lost = Some(LostEdits {
            records: 3,
            bytes: 120,
        });
        data.fingerprint = Some(fingerprint(9));
        let _ = answer(&mut editor, buffer, false, Some(data));
        let prompt = editor.prompt().expect("a question");
        assert!(
            prompt
                .message
                .contains("3 edits (120 bytes) after a damaged record were lost."),
            "{}",
            prompt.message
        );
        assert!(
            prompt
                .message
                .contains("WARNING: the file has changed since the recovery data was made."),
            "{}",
            prompt.message
        );
    }

    #[test]
    fn opening_without_recovering_is_the_default_and_keeps_the_data() {
        let (mut editor, buffer) = open("old");
        let _ = answer(&mut editor, buffer, false, Some(found("new")));
        let effects = keys(&mut editor, "<Esc>");
        assert!(editor.prompt().is_none());
        assert_eq!(text(&editor), "old");
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::RemoveRecovery { .. }))
        );
    }

    #[test]
    fn deleting_removes_the_data_found() {
        let (mut editor, buffer) = open("old");
        let _ = answer(&mut editor, buffer, false, Some(found("new")));
        let effects = keys(&mut editor, "d");
        assert!(effects.contains(&Effect::RemoveRecovery {
            buffer,
            found: true
        }));
        assert_eq!(message(&editor), "Recovery data deleted");
        assert_eq!(text(&editor), "old");
    }

    #[test]
    fn data_in_use_offers_read_only_editing_anyway_or_quitting() {
        let (mut editor, buffer) = open("old");
        let mut data = found("new");
        data.in_use = true;
        data.text = None;
        let _ = answer(&mut editor, buffer, false, Some(data.clone()));
        let prompt = editor.prompt().expect("a question");
        assert!(
            prompt
                .message
                .contains("Another vied (process 77 on host box)")
        );
        assert_eq!(
            prompt.choices_line(),
            "[O]pen Read-Only, (E)dit anyway, (Q)uit: "
        );
        let _ = keys(&mut editor, "o");
        let read_only = editor
            .current_buffer()
            .and_then(|b| b.options().get(OptionId::ReadOnly).cloned());
        assert_eq!(read_only, Some(OptionValue::Bool(true)));

        let (mut editor, buffer) = open("old");
        let _ = answer(&mut editor, buffer, false, Some(data));
        let _ = keys(&mut editor, "q");
        assert!(editor.exit_status().is_some());
    }

    #[test]
    fn recover_command_restores_without_asking() {
        // `:help :recover`
        let (mut editor, buffer) = open("old");
        let effects = keys(&mut editor, ":recover<CR>");
        assert_eq!(find_request(&effects), Some((true, false)));
        let _ = answer(&mut editor, buffer, true, None);
        assert_eq!(
            message(&editor),
            "E305: No recovery data found for \"/test/file.txt\""
        );
        let _ = keys(&mut editor, ":rec<CR>");
        let _ = answer(&mut editor, buffer, true, Some(found("saved")));
        assert!(editor.prompt().is_none());
        assert_eq!(text(&editor), "saved");
        // A changed buffer needs `!`.
        let effects = keys(&mut editor, ":recover<CR>");
        assert_eq!(find_request(&effects), None);
        assert_eq!(
            message(&editor),
            "E37: No write since last change (add ! to override)"
        );
        let effects = keys(&mut editor, ":recover!<CR>");
        assert_eq!(find_request(&effects), Some((true, false)));
    }

    #[test]
    fn unprotected_edits_are_marked_and_warned_about_at_most_once_a_minute() {
        let (mut editor, clock, buffer, _) = open_with(EditorConfig::default(), "abc");
        let status = |problem: Option<&str>| {
            Event::Service(ServiceMessage::RecoveryStatus {
                buffer,
                problem: problem.map(str::to_string),
            })
        };
        let unprotected =
            |editor: &Editor| editor.current_buffer().is_some_and(|b| b.is_unprotected());
        let _ = editor.handle(status(Some("disk full")));
        assert!(unprotected(&editor));
        assert!(message(&editor).ends_with("are not protected from a crash: disk full"));
        let _ = editor.handle(status(Some("still full")));
        assert!(
            message(&editor).ends_with("disk full"),
            "not repeated within a minute"
        );
        clock.advance(Duration::from_secs(61));
        let _ = editor.handle(status(Some("still full")));
        assert!(message(&editor).ends_with("still full"));
        let _ = editor.handle(status(None));
        assert!(!unprotected(&editor));
    }

    #[test]
    fn discarding_changes_removes_only_this_sessions_data() {
        let (mut editor, buffer) = open("abc");
        let _ = keys(&mut editor, "x");
        let effects = keys(&mut editor, ":e!<CR>");
        assert!(
            effects.iter().any(|e| matches!(e, Effect::LoadFile { .. })),
            "the file is read again"
        );
        crate::core::editor::tests::classify(&mut editor, buffer);
        let effects = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(LoadedFile {
                text: Text::from("abc"),
                metadata: FileMetadata {
                    end_of_line: true,
                    fingerprint: Some(fingerprint(1)),
                    ..FileMetadata::default()
                },
                bytes: 3,
            }),
        }));
        assert!(effects.contains(&Effect::RemoveRecovery {
            buffer,
            found: false
        }));
        // The reload's own edit belongs to the data removed; it is not journaled.
        assert!(journals(&effects).is_empty());
        assert_eq!(
            find_request(&effects),
            None,
            "a reload does not look for data"
        );
    }
}
