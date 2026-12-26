//! Agent edits (design §16.5, plan M8.4): an agent's writes go into buffers, as one undo step
//! each, and are saved through the file service; each turn keeps the files' content from
//! before its first write, so that the user can review the turn in diff mode, accept it, or
//! reject it.
//!
//! A write to a file with unsaved changes of the user's asks which version to keep. A write
//! to a file that is not loaded loads it first. Saves wait for each other, and for the
//! user's, in a queue; the agent hears that its write succeeded once the file is written.
//! Rejecting a turn puts each file back as it was before the turn, as one undo step, and
//! saves it; a file the turn created is deleted. A file that changed after the agent wrote it
//! is restored only if the user says so, and one that cannot be restored keeps its record, so
//! that rejecting again tries again.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::core::agent::protocol::{Reply, RequestId, SessionId};
use crate::core::buffer::{BufferId, BufferKind, LoadState};
use crate::core::diff::{DiffOptions, diff_texts, line_count};
use crate::core::event::Effect;
use crate::core::location::{EnvPath, Location};
use crate::core::options::{OptionId, OptionValue};
use crate::core::text::{Bias, ByteIdx, Edit, LineIdx, Text, Transaction};
use crate::core::tree::TreeOperation;

use super::Editor;
use super::agent::{Question, relative};
use super::buflist::{Removal, ReturnColumn};
use super::files::{AfterWrite, WriteSpec};
use super::windows::Leave;

/// A file a turn wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileRecord {
    pub(super) location: Location,
    /// The file's content before the turn's first write to it, or `None` if the turn created
    /// it.
    pub(super) before: Option<String>,
    /// What the agent wrote last.
    pub(super) written: String,
}

/// The files a turn wrote, until the user accepts or rejects them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TurnRecord {
    pub(super) turn: u64,
    pub(super) files: Vec<FileRecord>,
}

impl TurnRecord {
    /// The turn still has changes to review.
    pub(super) fn is_open(&self) -> bool {
        !self.files.is_empty()
    }
}

/// A change that waits for its file to be read.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Waiting {
    /// An agent's write.
    Write {
        session: SessionId,
        id: RequestId,
        path: EnvPath,
        content: String,
    },
    /// The restoring of a file of a rejected turn.
    Restore {
        session: SessionId,
        turn: u64,
        location: Location,
    },
}

/// What a save of the agent queue is for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SavePurpose {
    /// An agent's write, which the agent hears about once it is saved.
    Write { session: SessionId, id: RequestId },
    /// A file of a rejected turn, restored.
    Restore {
        session: SessionId,
        turn: u64,
        location: Location,
    },
    /// A buffer the user chose to save before sending a prompt (design §16.5).
    CleanStart { session: SessionId },
}

/// A save in the agent queue.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Save {
    buffer: BufferId,
    purpose: SavePurpose,
}

/// A prompt that waits for the buffers saved before it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CleanStart {
    remaining: HashSet<BufferId>,
    failed: bool,
}

/// The agent edits in progress.
#[derive(Debug, Default)]
pub(super) struct EditState {
    /// Changes waiting for their buffers to be read.
    waiting: Vec<(BufferId, Waiting)>,
    /// Saves waiting their turn.
    saves: VecDeque<Save>,
    /// The save the file service carries out.
    saving: Option<Save>,
    /// Buffers whose changes are an agent's own, not yet saved: another write of the agent's
    /// to them asks nothing. A buffer whose save failed stays here, its changes still the
    /// agent's (review M8 H-4).
    agent_changed: HashSet<BufferId>,
    /// Files of rejected turns being deleted, which those turns created.
    removing: Vec<(SessionId, u64, Location)>,
    /// The prompts waiting for the buffers saved before them, one for each session (review
    /// M8 M-5).
    clean_starts: HashMap<SessionId, CleanStart>,
}

/// The lines added and removed when `old` becomes `new`.
pub(super) fn line_change(old: &str, new: &str) -> (usize, usize) {
    let (old, new) = (Text::from(old), Text::from(new));
    match diff_texts(&old, &new, &DiffOptions::default()) {
        Ok(hunks) => hunks.iter().fold((0, 0), |(added, removed), hunk| {
            (added + hunk.after.len(), removed + hunk.before.len())
        }),
        Err(_) => (line_count(&new), line_count(&old)),
    }
}

/// The edits that turn `old` into `new` line by line, so that marks and cursors on lines that
/// stay keep their places; one edit replacing everything if the texts are too large to
/// compare.
fn edits_between(old: &Text, new: &Text) -> Vec<Edit> {
    let whole = || {
        vec![Edit::new(
            ByteIdx::new(0)..ByteIdx::new(old.len_bytes()),
            new.contents(),
        )]
    };
    let Ok(hunks) = diff_texts(old, new, &DiffOptions::default()) else {
        return whole();
    };
    let replacements: Vec<(usize, usize, Vec<String>)> = hunks
        .iter()
        .map(|hunk| {
            let lines = hunk
                .after
                .clone()
                .filter_map(|l| new.line(LineIdx::new(l)).map(|s| s.to_string()))
                .collect();
            (hunk.before.start, hunk.before.len(), lines)
        })
        .collect();
    super::diff::replacement_edits(old, &replacements).unwrap_or_else(whole)
}

impl Editor {
    // ---------------------------------------------------------------------------------------
    // Writes.
    // ---------------------------------------------------------------------------------------

    /// The buffer whose file is `location`.
    fn agent_buffer_of(&self, location: &Location) -> Option<BufferId> {
        self.buffers
            .iter()
            .find(|(_, b)| b.location() == Some(location))
            .map(|(id, _)| id)
    }

    /// Carries out an agent's write that the user allowed: into the file's buffer, read first
    /// if needed, asking first if the buffer has unsaved changes of the user's.
    pub(super) fn agent_write(
        &mut self,
        session: SessionId,
        id: RequestId,
        path: EnvPath,
        content: String,
    ) {
        let Some(env) = self.agents.session(session).map(|s| s.env.clone()) else {
            return;
        };
        let location = Location::new(env, path.clone());
        let buffer = match self.agent_buffer_of(&location) {
            Some(buffer) => buffer,
            None => self.add_buffer(Some(location), None),
        };
        let Some(buf) = self.buffers.get(buffer) else {
            return;
        };
        match buf.load_state() {
            LoadState::Loaded | LoadState::New => {
                let theirs =
                    buf.is_modified() && !self.agents.edits.agent_changed.contains(&buffer);
                if theirs {
                    self.agents.questions.push_back(Question::Keep {
                        session,
                        id,
                        path,
                        content,
                    });
                } else {
                    self.agent_write_over(session, id, path, content);
                }
            }
            LoadState::NotLoaded | LoadState::Loading { .. } => {
                if let Some(effect) = self.start_load(buffer) {
                    self.effects.push(effect);
                }
                self.agents.edits.waiting.push((
                    buffer,
                    Waiting::Write {
                        session,
                        id,
                        path,
                        content,
                    },
                ));
            }
            LoadState::Failed | LoadState::NoFile => {
                self.agent_reply(
                    session,
                    id,
                    Reply::Error(format!("guru could not read {path}")),
                );
            }
        }
    }

    /// Puts an agent's content into the buffer of `path`, which is read, and queues its save.
    pub(super) fn agent_write_over(
        &mut self,
        session: SessionId,
        id: RequestId,
        path: EnvPath,
        content: String,
    ) {
        let Some(s) = self.agents.session(session) else {
            return;
        };
        let turn = s.turn.unwrap_or(s.last_turn);
        let location = Location::new(s.env.clone(), path.clone());
        let Some(buffer) = self.agent_buffer_of(&location) else {
            self.agent_reply(
                session,
                id,
                Reply::Error(format!("guru could not read {path}")),
            );
            return;
        };
        let state = self.buffers.get(buffer).map(|b| b.load_state());
        if !matches!(state, Some(LoadState::Loaded | LoadState::New)) {
            self.agent_reply(
                session,
                id,
                Reply::Error(format!("guru could not read {path}")),
            );
            return;
        }
        // The turn's first write of the file records what it was.
        let recorded = self
            .agents
            .session(session)
            .and_then(|s| s.turns.iter().find(|t| t.turn == turn))
            .is_some_and(|t| t.files.iter().any(|f| f.location == location));
        let before = (!recorded).then(|| match state {
            Some(LoadState::New) => None,
            _ => self.buffer_content(&location),
        });
        match self.set_buffer_content(buffer, &content) {
            Err(error) => {
                self.agent_reply(session, id, Reply::Error(error));
                return;
            }
            Ok(changed) => {
                // What the file holds, as the buffer gives it: a DOS file's line breaks are
                // the buffer's (review M8 H-4).
                let written = self
                    .buffer_content(&location)
                    .unwrap_or_else(|| content.clone());
                let new_file = state == Some(LoadState::New);
                let modified = self.buffers.get(buffer).is_some_and(|b| b.is_modified());
                if !changed && !modified && !new_file {
                    // Nothing to save. A write that changed nothing is not one of the turn's,
                    // unless the turn wrote the file before.
                    if recorded {
                        self.agent_record(session, turn, &location, None, &written);
                    }
                    self.agent_reply(session, id, Reply::Written);
                    return;
                }
                self.agent_record(session, turn, &location, before, &written);
            }
        }
        self.agents.edits.agent_changed.insert(buffer);
        self.agents.edits.saves.push_back(Save {
            buffer,
            purpose: SavePurpose::Write { session, id },
        });
        self.next_agent_save();
    }

    /// Records a write of a turn's: `before` is the file's content before the turn, if this
    /// is the turn's first write of the file.
    fn agent_record(
        &mut self,
        session: SessionId,
        turn: u64,
        location: &Location,
        before: Option<Option<String>>,
        written: &str,
    ) {
        let Some(s) = self.agents.session_mut(session) else {
            return;
        };
        if !s.turns.iter().any(|t| t.turn == turn) {
            s.turns.push(super::agent_edit::TurnRecord {
                turn,
                files: Vec::new(),
            });
        }
        let Some(record) = s.turns.iter_mut().find(|t| t.turn == turn) else {
            return;
        };
        match record.files.iter_mut().find(|f| f.location == *location) {
            Some(file) => written.clone_into(&mut file.written),
            None => record.files.push(FileRecord {
                location: location.clone(),
                before: before.unwrap_or_default(),
                written: written.to_string(),
            }),
        }
    }

    /// Makes a buffer's text `content`, a file's content, as one undo step that changes only
    /// the lines that differ; its 'endofline' follows the content. Returns whether anything
    /// changed.
    pub(super) fn set_buffer_content(
        &mut self,
        buffer: BufferId,
        content: &str,
    ) -> Result<bool, String> {
        let Some(buf) = self.buffers.get(buffer) else {
            return Err("the buffer is gone".to_string());
        };
        let modifiable = buf
            .options()
            .get(OptionId::Modifiable)
            .is_none_or(|v| *v == OptionValue::Bool(true));
        if !modifiable {
            return Err(format!("{} is not modifiable", buf.display_name()));
        }
        let dos = matches!(
            buf.options().get(OptionId::FileFormat),
            Some(OptionValue::String(ff)) if ff == "dos"
        );
        // Buffer text has no carriage returns where a DOS file's lines end (design D32).
        let content = if dos {
            std::borrow::Cow::Owned(content.replace("\r\n", "\n"))
        } else {
            std::borrow::Cow::Borrowed(content)
        };
        let (body, final_newline) = match content.strip_suffix('\n') {
            Some(body) => (body, true),
            None => (content.as_ref(), false),
        };
        let was = self.save_format(buffer, None).map(|f| f.final_newline);
        if let Some(buf) = self.buffers.get_mut(buffer) {
            let options = buf.options_mut();
            if final_newline {
                let _ = options.set(OptionId::EndOfLine, OptionValue::Bool(true));
            } else if !body.is_empty() {
                let _ = options.set(OptionId::EndOfLine, OptionValue::Bool(false));
                let _ = options.set(OptionId::FixEndOfLine, OptionValue::Bool(false));
            }
        }
        let old = match self.buffers.get(buffer) {
            Some(buf) => buf.text().clone(),
            None => return Err("the buffer is gone".to_string()),
        };
        let new = Text::from(body);
        let same = old.len_bytes() == new.len_bytes() && old.contents() == body;
        if !same {
            let edits = edits_between(&old, &new);
            self.apply_transactions(buffer, vec![Transaction::new(edits)], Bias::Left);
            self.clamp_other_windows(buffer);
            if self.window.buffer() == buffer {
                let text = self
                    .buffers
                    .get(buffer)
                    .map(|b| b.text().clone())
                    .unwrap_or_default();
                let cursor = super::clamp_position(&text, self.window.cursor(), false);
                self.set_cursor_position(cursor);
            }
            self.redraw = true;
        }
        let now = self.save_format(buffer, None).map(|f| f.final_newline);
        Ok(!same || was != now)
    }

    /// A buffer was read (or could not be): the agent changes waiting for it go on.
    pub(super) fn agent_buffer_read(&mut self, buffer: BufferId) {
        if !self.agents.edits.waiting.iter().any(|(b, _)| *b == buffer) {
            return;
        }
        let waiting = std::mem::take(&mut self.agents.edits.waiting);
        let (ready, rest): (Vec<_>, Vec<_>) = waiting.into_iter().partition(|(b, _)| *b == buffer);
        self.agents.edits.waiting = rest;
        let read = self
            .buffers
            .get(buffer)
            .is_some_and(|b| matches!(b.load_state(), LoadState::Loaded | LoadState::New));
        for (_, change) in ready {
            match change {
                Waiting::Write {
                    session,
                    id,
                    path,
                    content,
                } => {
                    if read {
                        self.agent_write(session, id, path, content);
                    } else {
                        self.agent_reply(
                            session,
                            id,
                            Reply::Error(format!("guru could not read {path}")),
                        );
                    }
                }
                Waiting::Restore {
                    session,
                    turn,
                    location,
                } => {
                    if read {
                        self.agent_restore_file(session, turn, &location);
                    } else {
                        self.agent_note(
                            session,
                            format!("could not read {} to restore it", location.path),
                        );
                    }
                }
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // Saves.
    // ---------------------------------------------------------------------------------------

    /// Starts the next save of the agent queue, if no write is under way.
    pub(super) fn next_agent_save(&mut self) {
        while self.agents.edits.saving.is_none() && !self.writing() {
            let Some(save) = self.agents.edits.saves.pop_front() else {
                return;
            };
            let buffer = save.buffer;
            if !self.buffers.contains_key(buffer) {
                self.agent_save_finished(save, Err("the buffer is gone".to_string()));
                continue;
            }
            // The user's own changes, saved before a prompt, are formatted as `:w` formats
            // them; an agent's file is written as the agent wrote it (review M8 M-5).
            let then = match save.purpose {
                SavePurpose::CleanStart { .. } => AfterWrite::AgentUser,
                _ => AfterWrite::Agent,
            };
            self.agents.edits.saving = Some(save);
            self.write_buffer(&WriteSpec {
                buffer,
                force: false,
                file: None,
                lines: None,
                then,
                rename: false,
                encoding: None,
            });
            if !self.is_writing(buffer) && !self.formatting_before_write(buffer) {
                // Refused at once; the message says why.
                let reason = self.message.as_ref().map_or_else(
                    || "guru could not write the file".to_string(),
                    |m| m.text().to_string(),
                );
                if let Some(save) = self.agents.edits.saving.take() {
                    self.agent_save_finished(save, Err(reason));
                }
            }
        }
    }

    /// A save of the agent queue ended.
    pub(super) fn agent_save_done(&mut self, buffer: BufferId, result: Result<(), String>) {
        let Some(save) = self.agents.edits.saving.take_if(|s| s.buffer == buffer) else {
            return;
        };
        self.agent_save_finished(save, result);
        self.next_agent_save();
    }

    fn agent_save_finished(&mut self, save: Save, result: Result<(), String>) {
        let buffer = save.buffer;
        // A failed save leaves the agent's changes in the buffer, still the agent's: another
        // write of the agent's, or rejecting the turn, does not take them for the user's
        // (review M8 H-4).
        let agents_unsaved =
            result.is_err() && !matches!(save.purpose, SavePurpose::CleanStart { .. });
        if !agents_unsaved && !self.agents.edits.saves.iter().any(|s| s.buffer == buffer) {
            self.agents.edits.agent_changed.remove(&buffer);
        }
        match save.purpose {
            SavePurpose::Write { session, id } => {
                let reply = match result {
                    Ok(()) => Reply::Written,
                    Err(error) => Reply::Error(error),
                };
                self.agent_reply(session, id, reply);
            }
            SavePurpose::Restore {
                session,
                turn,
                location,
            } => match result {
                Ok(()) => {
                    self.agent_forget_file(session, turn, &location);
                    self.agent_note(session, format!("restored {}", location.path));
                }
                Err(error) => self.agent_note(
                    session,
                    format!(
                        "could not restore {}: {error}; :Agent reject {turn} tries again",
                        location.path
                    ),
                ),
            },
            SavePurpose::CleanStart { session } => {
                let ready = match self.agents.edits.clean_starts.get_mut(&session) {
                    Some(start) => {
                        start.remaining.remove(&buffer);
                        start.failed |= result.is_err();
                        start.remaining.is_empty()
                    }
                    None => false,
                };
                if ready && let Some(start) = self.agents.edits.clean_starts.remove(&session) {
                    if start.failed {
                        self.error("guru: not sent: a buffer could not be written");
                    } else {
                        self.agent_send_now(session);
                    }
                }
            }
        }
        if let Some(id) = self.agents.shown {
            self.agent_header(id);
        }
    }

    /// "Save and send": saves the buffers with unsaved changes, then sends the prompt.
    pub(super) fn agent_save_then_send(&mut self, session: SessionId, buffers: Vec<BufferId>) {
        let buffers: Vec<BufferId> = buffers
            .into_iter()
            .filter(|b| self.buffers.get(*b).is_some_and(|b| b.is_modified()))
            .collect();
        if buffers.is_empty() {
            self.agent_send_now(session);
            return;
        }
        self.agents.edits.clean_starts.insert(
            session,
            CleanStart {
                remaining: buffers.iter().copied().collect(),
                failed: false,
            },
        );
        for buffer in buffers {
            self.agents.edits.saves.push_back(Save {
                buffer,
                purpose: SavePurpose::CleanStart { session },
            });
        }
        self.next_agent_save();
    }

    // ---------------------------------------------------------------------------------------
    // Review, accept, reject.
    // ---------------------------------------------------------------------------------------

    /// The turn `turn` names, or else the last turn with changes to review.
    fn agent_turn_record(&self, session: SessionId, turn: Option<u64>) -> Option<TurnRecord> {
        let s = self.agents.session(session)?;
        match turn {
            Some(turn) => s.turns.iter().find(|t| t.turn == turn && t.is_open()),
            None => s.turns.iter().rev().find(|t| t.is_open()),
        }
        .cloned()
    }

    /// `:Agent review [turn]`, `gr`: opens a tab page for each file the turn changed,
    /// comparing it in diff mode with its content from before the turn.
    pub(super) fn agent_review(&mut self, session: SessionId, turn: Option<u64>) {
        let Some(record) = self.agent_turn_record(session, turn) else {
            self.info("guru: no changes of the agent's to review");
            return;
        };
        let Some(root) = self.agents.session(session).map(|s| s.root.clone()) else {
            return;
        };
        // A review starts from a window of a file, not the pane, the file tree, or a list,
        // whose options its tab pages would copy (review M8 M-4).
        let editing = |editor: &Self, buffer: BufferId| {
            editor
                .buffers
                .get(buffer)
                .is_some_and(|b| matches!(b.kind(), BufferKind::File | BufferKind::Scratch))
        };
        if !editing(self, self.window.buffer())
            && let Some(other) = self.window_ids().into_iter().find(|&id| {
                self.window_by_id(id)
                    .is_some_and(|w| editing(self, w.buffer()))
            })
        {
            self.enter_window(other);
        }
        for file in &record.files {
            let buffer = match self.agent_buffer_of(&file.location) {
                Some(buffer) => buffer,
                None => self.add_buffer(Some(file.location.clone()), None),
            };
            self.new_tab(self.tab_index + 1);
            self.show_buffer(buffer, Leave::Hide, ReturnColumn::LineStart);
            let before = file.before.as_deref().unwrap_or_default();
            let before = before.strip_suffix('\n').unwrap_or(before);
            let name = format!(
                "[before turn {}] {}",
                record.turn,
                relative(&root, &file.location.path)
            );
            self.open_diff_base(&name, Text::from(before));
        }
        self.info(format!(
            "guru: turn {}: {} file(s); :Agent accept {} or :Agent reject {}",
            record.turn,
            record.files.len(),
            record.turn,
            record.turn
        ));
    }

    /// `:Agent accept [turn]`: keeps the turn's changes (every turn's, without a number).
    pub(super) fn agent_accept(&mut self, session: SessionId, turn: Option<u64>) {
        let Some(s) = self.agents.session_mut(session) else {
            return;
        };
        let before = s.turns.len();
        let mut accepted = Vec::new();
        s.turns.retain(|t| {
            let keep = turn.is_some_and(|n| n != t.turn) || !t.is_open();
            if !keep {
                accepted.push(t.turn);
            }
            keep
        });
        if before == s.turns.len() || accepted.is_empty() {
            self.info("guru: no changes of the agent's to accept");
            return;
        }
        let list: Vec<String> = accepted.iter().map(u64::to_string).collect();
        self.agent_note(session, format!("you accepted turn {}", list.join(", ")));
        self.info(format!("guru: accepted turn {}", list.join(", ")));
    }

    /// `:Agent reject [turn]`: puts each file the turn changed back as it was before the
    /// turn, and deletes the files it created.
    pub(super) fn agent_reject(&mut self, session: SessionId, turn: Option<u64>) {
        let Some(record) = self.agent_turn_record(session, turn) else {
            self.info("guru: no changes of the agent's to reject");
            return;
        };
        let running = self
            .agents
            .session(session)
            .is_some_and(|s| s.turn == Some(record.turn));
        if running {
            self.error("guru: the turn is still running; :Agent cancel stops it");
            return;
        }
        self.agent_note(session, format!("rejecting turn {}", record.turn));
        for file in &record.files {
            self.agent_restore_file(session, record.turn, &file.location);
        }
    }

    /// Restores one file of a rejected turn, asking first if it changed after the agent
    /// wrote it.
    fn agent_restore_file(&mut self, session: SessionId, turn: u64, location: &Location) {
        let Some(file) = self.agent_file_record(session, turn, location) else {
            return;
        };
        let buffer = self.agent_buffer_of(location);
        let state = buffer
            .and_then(|b| self.buffers.get(b))
            .map(|b| b.load_state());
        match (buffer, state) {
            (None, _) if file.before.is_none() => self.agent_restore_now(session, turn, location),
            (None, _) => {
                let buffer = self.add_buffer(Some(location.clone()), None);
                self.agent_wait_for_read(buffer, session, turn, location);
            }
            (Some(buffer), Some(LoadState::NotLoaded | LoadState::Loading { .. })) => {
                self.agent_wait_for_read(buffer, session, turn, location);
            }
            (Some(_), Some(LoadState::Loaded | LoadState::New)) => {
                let current = self.buffer_content(location);
                // A restore that could not be saved left the text from before the turn in
                // the buffer: it is saved again.
                let as_left = current.as_deref() == Some(file.written.as_str())
                    && !self.buffers_modified_at(location);
                let restored = current.is_some() && current == file.before;
                if as_left || restored {
                    self.agent_restore_now(session, turn, location);
                } else {
                    self.agents.questions.push_back(Question::RestoreChanged {
                        session,
                        turn,
                        path: location.path.clone(),
                    });
                }
            }
            _ => self.agent_note(
                session,
                format!("could not read {} to restore it", location.path),
            ),
        }
    }

    /// Whether the buffer of `location` has changes that are not the agent's.
    fn buffers_modified_at(&self, location: &Location) -> bool {
        self.agent_buffer_of(location).is_some_and(|b| {
            !self.agents.edits.agent_changed.contains(&b)
                && self.buffers.get(b).is_some_and(|buf| buf.is_modified())
        })
    }

    fn agent_wait_for_read(
        &mut self,
        buffer: BufferId,
        session: SessionId,
        turn: u64,
        location: &Location,
    ) {
        if let Some(effect) = self.start_load(buffer) {
            self.effects.push(effect);
        }
        self.agents.edits.waiting.push((
            buffer,
            Waiting::Restore {
                session,
                turn,
                location: location.clone(),
            },
        ));
    }

    fn agent_file_record(
        &self,
        session: SessionId,
        turn: u64,
        location: &Location,
    ) -> Option<FileRecord> {
        self.agents
            .session(session)?
            .turns
            .iter()
            .find(|t| t.turn == turn)?
            .files
            .iter()
            .find(|f| f.location == *location)
            .cloned()
    }

    /// Forgets a file of a turn, and the turn once it has none.
    fn agent_forget_file(&mut self, session: SessionId, turn: u64, location: &Location) {
        if let Some(s) = self.agents.session_mut(session) {
            for record in s.turns.iter_mut().filter(|t| t.turn == turn) {
                record.files.retain(|f| f.location != *location);
            }
            s.turns.retain(TurnRecord::is_open);
        }
    }

    /// The user answered whether to restore a file that changed after the agent wrote it.
    pub(super) fn agent_restore_answered(
        &mut self,
        session: SessionId,
        turn: u64,
        path: &EnvPath,
        restore: bool,
    ) {
        let Some(env) = self.agents.session(session).map(|s| s.env.clone()) else {
            return;
        };
        let location = Location::new(env, path.clone());
        if restore {
            self.agent_restore_now(session, turn, &location);
        } else {
            self.agent_forget_file(session, turn, &location);
            self.agent_note(session, format!("kept {path} as it is"));
        }
    }

    /// Puts a file back as it was before the turn, or deletes it if the turn created it.
    fn agent_restore_now(&mut self, session: SessionId, turn: u64, location: &Location) {
        let Some(file) = self.agent_file_record(session, turn, location) else {
            return;
        };
        let Some(before) = file.before else {
            let unsaved = self
                .agent_buffer_of(location)
                .filter(|&b| self.buffers.get(b).map(|b| b.load_state()) == Some(LoadState::New));
            if let Some(buffer) = unsaved {
                // Its save failed: the file was never made, and only its buffer goes.
                self.remove_buffer(buffer, Removal::Delete, true);
                self.agents.edits.agent_changed.remove(&buffer);
                self.agent_forget_file(session, turn, location);
                self.agent_note(
                    session,
                    format!("dropped {}, which turn {turn} did not save", location.path),
                );
                return;
            }
            self.agents
                .edits
                .removing
                .push((session, turn, location.clone()));
            self.effects
                .push(Effect::TreeOperation(TreeOperation::Remove {
                    location: location.clone(),
                    directory: false,
                }));
            return;
        };
        let Some(buffer) = self.agent_buffer_of(location) else {
            return;
        };
        match self.set_buffer_content(buffer, &before) {
            Err(error) => self.agent_note(
                session,
                format!("could not restore {}: {error}", location.path),
            ),
            Ok(changed) => {
                let modified = self.buffers.get(buffer).is_some_and(|b| b.is_modified());
                if !changed && !modified {
                    self.agent_forget_file(session, turn, location);
                    self.agent_note(session, format!("{} is as it was", location.path));
                    return;
                }
                self.agents.edits.agent_changed.insert(buffer);
                self.agents.edits.saves.push_back(Save {
                    buffer,
                    purpose: SavePurpose::Restore {
                        session,
                        turn,
                        location: location.clone(),
                    },
                });
                self.next_agent_save();
            }
        }
    }

    /// A file operation ended: the deletion of a file a rejected turn created, perhaps.
    pub(super) fn agent_tree_operation_done(
        &mut self,
        operation: &TreeOperation,
        result: &Result<(), String>,
    ) {
        let TreeOperation::Remove { location, .. } = operation else {
            return;
        };
        let Some(index) = self
            .agents
            .edits
            .removing
            .iter()
            .position(|(_, _, l)| l == location)
        else {
            return;
        };
        let (session, turn, location) = self.agents.edits.removing.remove(index);
        match result {
            Ok(()) => {
                // The user chose to delete it: its buffer goes too, with changes made after
                // the agent's, which would otherwise keep guru from quitting (review M8 M-4).
                if let Some(buffer) = self.agent_buffer_of(&location) {
                    self.remove_buffer(buffer, Removal::Delete, true);
                    self.agents.edits.agent_changed.remove(&buffer);
                }
                self.agent_forget_file(session, turn, &location);
                self.agent_note(
                    session,
                    format!("deleted {}, which turn {turn} created", location.path),
                );
            }
            Err(error) => self.agent_note(
                session,
                format!(
                    "could not delete {}: {error}; :Agent reject {turn} tries again",
                    location.path
                ),
            ),
        }
    }

    /// Forgets the writes of a session whose agent is gone that wait for their files to be
    /// read. Writes already in buffers are still saved: the user allowed them.
    pub(super) fn agent_edits_dropped(&mut self, session: SessionId) {
        self.agents.edits.waiting.retain(|(_, w)| match w {
            Waiting::Write { session: s, .. } => *s != session,
            Waiting::Restore { .. } => true,
        });
        // Its prompt is not sent once the buffers are saved.
        self.agents.edits.clean_starts.remove(&session);
    }

    /// The agent took back a request: a write of it that waits for its file is forgotten.
    pub(super) fn agent_request_gone(&mut self, session: SessionId, id: &RequestId) {
        self.agents.edits.waiting.retain(|(_, w)| {
            !matches!(w, Waiting::Write { session: s, id: i, .. } if *s == session && i == id)
        });
    }
}
