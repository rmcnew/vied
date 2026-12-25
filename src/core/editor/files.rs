//! Files: writing, editing another file, and changes made by others (`:help :w`, `:help :e`,
//! `:help timestamp`, design §5.6).
//!
//! The core never touches a file: it asks the file service with effects and acts on its
//! answers. A write remembers what follows it (`:wq` quits only after the write succeeded).
//! A change made by someone else reloads an unmodified buffer when 'autoread' is set, and
//! otherwise asks through the confirmation prompt, which every question the editor asks uses.

use std::collections::VecDeque;

use crate::core::buffer::{
    Buffer, BufferId, Encoding, LineEnding, LoadState, Revision, SaveFormat,
};
use crate::core::edit::Mode;
use crate::core::event::{
    Effect, ExternalChange, LoadedFile, Overwrite, WriteFailure, WriteRequest, WrittenFile,
};
use crate::core::ex::{LineRange, ParsedCommand};
use crate::core::keymap::{Key, KeyInput};
use crate::core::location::{EnvId, EnvPath, Location, RemoteName};
use crate::core::options::{OptionContext, OptionId, OptionValue};
use crate::core::text::{ByteIdx, Edit, LineIdx, Text};
use crate::core::undo::UndoSeq;

use super::buflist::ReturnColumn;
use super::remote::Unlocated;
use super::windows::Leave;
use super::{Editor, MessageKind};

/// Vim's default 'undoreload': a reload of a file with at most this many lines can be undone.
const UNDO_RELOAD_LINES: usize = 10_000;

/// How the next read of a buffer's file decodes it (`:e ++enc`, `:e ++bin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ReadOptions {
    pub(super) buffer: BufferId,
    pub(super) encoding: Option<Encoding>,
    pub(super) binary: Option<bool>,
}

/// What to write, for [`Editor::write_buffer`].
#[derive(Debug, Clone, Copy)]
pub(super) struct WriteSpec<'a> {
    pub(super) buffer: BufferId,
    /// Overwrite, write a part of the buffer's own file, and ignore 'readonly' (`!`).
    pub(super) force: bool,
    /// Another file, as typed.
    pub(super) file: Option<&'a str>,
    /// Only these lines (`:[range]w`).
    pub(super) lines: Option<(LineIdx, LineIdx)>,
    pub(super) then: AfterWrite,
    /// The file becomes the buffer's (`:saveas`).
    pub(super) rename: bool,
    /// The encoding of `++enc={name}` in place of 'fileencoding' (`:w ++enc=utf-8`).
    pub(super) encoding: Option<Encoding>,
}

/// The buffers `:wa` has yet to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WriteQueue {
    buffers: VecDeque<BufferId>,
    force: bool,
    then: AfterWrite,
}

/// What follows a successful write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AfterWrite {
    /// Nothing.
    Nothing,
    /// Quit (`:wq`, `:x`, `ZZ`).
    Quit {
        /// Quit even with other modified buffers.
        force: bool,
    },
    /// Tell the agent queue (design §16.5): an agent's write, or a restore, is saved.
    Agent,
    /// Tell the agent queue: a buffer of the user's, saved before a prompt, is saved; it is
    /// formatted first as `:w` formats it (review M8 M-5).
    AgentUser,
}

impl AfterWrite {
    /// The agent queue waits for the write.
    pub(super) fn for_agent(self) -> bool {
        matches!(self, AfterWrite::Agent | AfterWrite::AgentUser)
    }
}

/// A write the file service is carrying out.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct PendingWrite {
    buffer: BufferId,
    revision: Revision,
    /// The undo state written, or `None` if 'undolevels' keeps no history.
    state: Option<UndoSeq>,
    location: Location,
    /// The buffer's own file, rather than another one (`:w {file}`).
    own_file: bool,
    format: SaveFormat,
    /// The text was converted to another encoding (not for 'binary').
    converted: bool,
    lines: usize,
    then: AfterWrite,
}

/// One answer to a [`Prompt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptChoice {
    /// The label, such as `Load File`.
    pub label: String,
    /// The key that picks it (lowercase).
    pub key: char,
}

/// A question the editor asks, answered with one key (Vim's `confirm()` dialog).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    /// The question; it may span lines.
    pub message: String,
    /// The answers; the first is the default, also picked by `<Esc>` and `<CR>`.
    pub choices: Vec<PromptChoice>,
}

impl Prompt {
    /// The line of choices as Vim shows it: `[O]K, (L)oad File: `, the default in brackets.
    #[must_use]
    pub fn choices_line(&self) -> String {
        let mut line = String::new();
        for (i, choice) in self.choices.iter().enumerate() {
            if i > 0 {
                line.push_str(", ");
            }
            let (open, close) = if i == 0 { ('[', ']') } else { ('(', ')') };
            let mut chars = choice.label.chars();
            if let Some(first) = chars.next() {
                line.push(open);
                line.push(first);
                line.push(close);
                line.push_str(chars.as_str());
            }
        }
        line.push_str(": ");
        line
    }
}

/// What the answer to the open prompt decides.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum PromptPurpose {
    /// W11 and W12: keep the buffer, or load the file that changed.
    FileChanged { buffer: BufferId },
    /// E325: open without recovering, recover, or delete the recovery data.
    Recovery { buffer: BufferId },
    /// E325 while another vied edits the file: open read-only, edit anyway, or quit.
    InUse { buffer: BufferId },
    /// E493: swap a backwards range and run the command, then the rest of the line.
    BackwardsRange {
        /// The command.
        command: Box<ParsedCommand>,
        /// Its range, already swapped.
        range: LineRange,
        /// The command line from the command on.
        source: String,
        /// The commands after it on the line.
        next: Option<String>,
    },
    /// `d` in the file tree: keep the file or directory, or delete it.
    TreeDelete {
        /// What to delete.
        location: Location,
        /// It is a directory, deleted with everything in it.
        directory: bool,
    },
    /// Whether to trust a project (design §17.1): not now, trust, or don't trust.
    Trust {
        /// The project's environment.
        env: crate::core::location::EnvId,
        /// Its root.
        root: crate::core::location::EnvPath,
    },
    /// A language server's question (`window/showMessageRequest`).
    LspMessage {
        /// The server.
        key: crate::core::lsp::protocol::ServerKey,
        /// Its id for the request.
        id: crate::core::lsp::protocol::ServerRequestId,
        /// The answers it offered.
        actions: Vec<lsp_types::MessageActionItem>,
    },
    /// An agent's request, or a question about an agent's work (design §16.5).
    Agent(Box<super::agent::Question>),
}

impl Editor {
    /// Returns the open confirmation prompt, if any.
    #[must_use]
    pub fn prompt(&self) -> Option<&Prompt> {
        self.prompt.as_ref().map(|(prompt, _)| prompt)
    }

    pub(super) fn ask(&mut self, prompt: Prompt, purpose: PromptPurpose) {
        self.prompt = Some((prompt, purpose));
        self.redraw = true;
    }

    /// Handles a key while a prompt is open.
    pub(super) fn prompt_key(&mut self, key: KeyInput) {
        let Some((prompt, purpose)) = self.prompt.take() else {
            return;
        };
        let cancel = key == KeyInput::ctrl('c')
            || (key.code() == Key::Esc && key.modifiers().is_empty())
            || key.code() == Key::Enter;
        let picked = if cancel {
            Some(0)
        } else {
            match key.code() {
                Key::Char(c) if !key.modifiers().ctrl && !key.modifiers().alt => {
                    let c = c.to_lowercase().next().unwrap_or(c);
                    prompt.choices.iter().position(|choice| choice.key == c)
                }
                _ => None,
            }
        };
        let Some(picked) = picked else {
            // Other keys do nothing; the question stays.
            self.prompt = Some((prompt, purpose));
            return;
        };
        self.redraw = true;
        match purpose {
            PromptPurpose::FileChanged { buffer } if picked == 1 => self.reload(buffer),
            PromptPurpose::FileChanged { .. } => {}
            PromptPurpose::Recovery { .. } | PromptPurpose::InUse { .. } => {
                self.recovery_answer(purpose, picked);
            }
            PromptPurpose::BackwardsRange {
                command,
                range,
                source,
                next,
            } => self.backwards_range_answered(picked == 1, *command, range, &source, next),
            PromptPurpose::TreeDelete {
                location,
                directory,
            } => self.tree_delete_answered(location, directory, picked),
            PromptPurpose::Trust { env, root } => self.trust_answered(env, root, picked),
            PromptPurpose::LspMessage { key, id, actions } => {
                self.lsp_message_answered(key, id, actions, picked);
            }
            PromptPurpose::Agent(question) => self.agent_answered(*question, picked),
        }
    }

    // ---------------------------------------------------------------------------------------
    // Names.
    // ---------------------------------------------------------------------------------------

    /// Turns a file name typed in a command into a location: relative names are relative
    /// to the current directory (`:help current-directory`), and `~/` is the home directory.
    ///
    /// Remote location names (`ssh://host/path`, `container://name/path`) name files in
    /// those environments (design §10.1). Other names are in the environment of the current
    /// directory, which may be remote (`:tcd ssh://host/dir`): absolute paths and `~/` as
    /// well as relative names. A name that needs the home or default directory of an
    /// environment that has not connected yet connects it, and the command runs again once
    /// it has (see [`Editor::run_ex`]).
    pub(super) fn resolve_file(&mut self, name: &str) -> Option<Location> {
        match self.locate_name(name) {
            Ok(location) => Some(location),
            Err(Unlocated::Message(message)) => {
                self.error(message);
                None
            }
            Err(Unlocated::Connect(env)) => {
                self.await_env(env);
                None
            }
        }
    }

    /// Turns a file name into a location as [`Editor::resolve_file`] does, without showing
    /// anything or connecting; returns the message to show if it cannot.
    pub(super) fn locate(&self, name: &str) -> Result<Location, String> {
        self.locate_name(name).map_err(|unlocated| match unlocated {
            Unlocated::Message(message) => message,
            Unlocated::Connect(env) => format!("vied: not connected to {env}"),
        })
    }

    /// Turns a file name into a location.
    fn locate_name(&self, name: &str) -> Result<Location, Unlocated> {
        match RemoteName::parse(name) {
            Ok(Some(remote)) => return self.locate_remote(&remote),
            Ok(None) => {}
            Err(error) => return Err(Unlocated::Message(format!("vied: {error}"))),
        }
        let cwd = self.current_dir();
        let env = cwd.map_or(EnvId::Local, |dir| dir.env.clone());
        let (base, rest) = if name.starts_with('/') {
            (Some(b"/".as_slice()), name)
        } else if let Some(rest) = name.strip_prefix("~/") {
            match self.env_home(&env) {
                Some(home) => (Some(home.as_bytes()), rest),
                None if !env.is_local() => return Err(Unlocated::Connect(env)),
                None => (None, rest),
            }
        } else {
            (cwd.map(|dir| dir.path.as_bytes()), name)
        };
        let Some(base) = base else {
            return Err(Unlocated::Message(format!(
                "vied: cannot tell where \"{name}\" is"
            )));
        };
        EnvPath::new(join_lexically(base, rest.as_bytes()))
            .map(|path| Location::new(env, path))
            .map_err(|error| Unlocated::Message(format!("vied: {error}")))
    }

    // ---------------------------------------------------------------------------------------
    // Writing.
    // ---------------------------------------------------------------------------------------

    /// How a buffer's text becomes bytes, from its options (design §5.6). Returns `None`
    /// if its 'fileencoding' names no encoding vied supports.
    pub(super) fn save_format(
        &self,
        buffer: BufferId,
        enc: Option<Encoding>,
    ) -> Option<SaveFormat> {
        let buf = self.buffers.get(buffer)?;
        let context = OptionContext {
            window: (buffer == self.window.buffer()).then(|| self.window.options()),
            buffer: Some(buf.options()),
        };
        let flag = |id| self.options.flag(id, context);
        let binary = flag(OptionId::Binary);
        let eol = flag(OptionId::EndOfLine);
        let fixeol = flag(OptionId::FixEndOfLine);
        let line_ending = match self.options.get(OptionId::FileFormat, context) {
            OptionValue::String(ff) if ff == "dos" => LineEnding::Dos,
            _ => LineEnding::Unix,
        };
        let encoding = match self.options.get(OptionId::FileEncoding, context) {
            _ if binary => buf.file().encoding,
            _ if enc.is_some() => enc?,
            OptionValue::String(name) if !name.is_empty() => {
                if name == buf.file().encoding.to_string() {
                    buf.file().encoding
                } else {
                    Encoding::from_name(&name)?
                }
            }
            _ => buf.file().encoding,
        };
        // Vim tells a buffer with no lines (after `ggdG`), written as an empty file, from one
        // with a single empty line, written as a line break. vied's text cannot: an empty
        // buffer is written as the file it was read from while unchanged, and as an empty file
        // once changed.
        let final_newline = if buf.text().is_empty() {
            eol && !buf.is_modified()
                && buf.load_state() == LoadState::Loaded
                && buf.file().end_of_line
        } else {
            eol || (fixeol && !binary)
        };
        Some(SaveFormat {
            encoding,
            bom: buf.file().bom,
            line_ending,
            final_newline,
        })
    }

    /// `:w`, `:w!`, `:w {file}`, and the writes of `:wq` and `:x` (`:help :w`).
    pub(super) fn write_command(&mut self, force: bool, file: Option<&str>, then: AfterWrite) {
        self.write_buffer(&WriteSpec {
            buffer: self.window.buffer(),
            force,
            file,
            lines: None,
            then,
            rename: false,
            encoding: None,
        });
    }

    /// Writes a buffer, or some of its lines, to its file or another one.
    pub(super) fn write_buffer(&mut self, spec: &WriteSpec<'_>) {
        if self.pending_write.is_some() {
            self.error("vied: a file is being written; try again");
            return;
        }
        if self.writing() {
            self.error("vied: a buffer is being formatted before it is written; try again");
            return;
        }
        let WriteSpec {
            buffer,
            force,
            file,
            lines,
            then,
            rename,
            encoding,
        } = *spec;
        let target = match file {
            Some(name) => match self.resolve_file(name) {
                Some(location) => Some(location),
                None => return,
            },
            None => None,
        };
        let Some(buf) = self.buffers.get(buffer) else {
            return;
        };
        let had_name = buf.location().is_some();
        let target = match (target, buf.location()) {
            (Some(target), _) => target,
            (None, Some(own)) => own.clone(),
            (None, None) => {
                self.error("E32: No file name");
                return;
            }
        };
        let own_file = !had_name || buf.location() == Some(&target) || rename;
        let whole = lines
            .is_none_or(|(first, last)| first == LineIdx::ZERO && last >= buf.text().last_line());
        if own_file && !whole && !force {
            self.error("E140: Use ! to write partial buffer");
            return;
        }
        let name = buf.display_name();
        let overwrite = if force {
            Overwrite::Always
        } else if !own_file || !had_name || rename || buf.is_not_edited() {
            // After `:file {name}` the file is not the one that was read: as Vim does, an
            // existing file is not overwritten without `!` (E13).
            Overwrite::Never
        } else {
            // As Vim does, a change already reported (and kept with "OK") does not warn again.
            Overwrite::IfUnchanged(buf.seen_fingerprint())
        };
        let readonly = self.options.flag(
            OptionId::ReadOnly,
            OptionContext {
                window: None,
                buffer: Some(buf.options()),
            },
        );
        if own_file && !rename {
            if readonly && !force {
                self.error("E45: 'readonly' option is set (add ! to override)");
                return;
            }
            match buf.load_state() {
                LoadState::Loading { .. } | LoadState::NotLoaded => {
                    self.error(format!("vied: \"{name}\" is still being read"));
                    return;
                }
                LoadState::Failed if !force => {
                    self.error(format!(
                        "vied: \"{name}\" could not be read; add ! to overwrite it"
                    ));
                    return;
                }
                LoadState::Failed | LoadState::Loaded | LoadState::New | LoadState::NoFile => {}
            }
        }
        let Some(format) = self.save_format(buffer, encoding) else {
            let fenc = self
                .buffers
                .get(buffer)
                .and_then(|b| b.options().get(OptionId::FileEncoding).cloned())
                .map(|v| v.to_string())
                .unwrap_or_default();
            self.error(format!(
                "E213: Cannot convert (add ! to write without conversion): unknown encoding {fenc}"
            ));
            return;
        };
        // Formatting changes the buffer, so it comes only once nothing above refuses the
        // write; the write comes back here when the formatting is over.
        if self.format_before_write(spec) {
            return;
        }
        let renaming = !had_name || rename;
        if (renaming || !own_file)
            && let Some(other) = self.buffer_named(&target, buffer)
        {
            // Writing over a file that another buffer holds would leave that buffer stale
            // (Vim's E139); a buffer that is not loaded gives up the name when this one takes
            // it.
            if self.buffer_in_use(other) {
                self.error("E139: File is loaded in another buffer");
                return;
            }
            if renaming {
                let _ = self.free_name(buffer, &target);
            }
        }
        if !had_name || rename {
            // 'cpoptions' F: writing a buffer without a name gives it one; `:saveas` renames,
            // as Vim does, before writing, so that a failed write leaves the new name (not
            // edited: writing it again needs `!` if the file exists).
            let old = self.buffers.get(buffer).map(Buffer::display_name);
            if let Some(buf) = self.buffers.get_mut(buffer) {
                if had_name {
                    buf.rename(target.clone());
                } else {
                    buf.set_location(target.clone());
                }
            }
            if rename && had_name {
                self.registers
                    .set_file_names(self.current_buffer().map(Buffer::display_name), old);
            } else {
                self.update_file_registers();
            }
        }
        // A buffer that got a name gets a file type, as Vim's `:saveas` and `:w {file}` do.
        if !had_name || rename {
            self.detect_filetype_if_unset(buffer);
        }
        let binary = self
            .buffers
            .get(buffer)
            .and_then(|b| b.options().get(OptionId::Binary).cloned())
            == Some(OptionValue::Bool(true));
        let converted = format.encoding != Encoding::Utf8 && !binary;
        // The text written is a state of the undo tree, which becomes the save point: changes
        // being grouped (as after `<C-o>`) end their undo step here.
        let levels = self
            .options
            .number(OptionId::UndoLevels, self.option_context());
        if let Some(buf) = self.buffers.get_mut(buffer) {
            buf.undo_tree_mut().commit(levels);
        }
        let Some(buf) = self.buffers.get(buffer) else {
            return;
        };
        let tree = buf.undo_tree();
        let state = (!tree.has_pending() && !tree.has_unrecorded()).then(|| tree.current());
        let text = match lines {
            Some((first, last)) if !whole => {
                let mut part = String::new();
                for l in first.get()..=last.get() {
                    if l > first.get() {
                        part.push('\n');
                    }
                    if let Some(line) = buf.text().line(LineIdx::new(l)) {
                        part.push_str(&line.to_string());
                    }
                }
                Text::from(part.as_str())
            }
            _ => buf.text().clone(),
        };
        let line_count = if text.is_empty() && !format.final_newline {
            0
        } else {
            text.len_lines()
        };
        let revision = buf.revision();
        let request = WriteRequest {
            buffer,
            location: target.clone(),
            text,
            revision,
            format,
            overwrite,
            skip_listed: buf.is_skip_listed(),
            create_dirs: then == AfterWrite::Agent,
        };
        self.effects.push(Effect::WriteFile(Box::new(request)));
        self.pending_write = Some(PendingWrite {
            buffer,
            revision,
            state,
            location: target,
            own_file: own_file && whole,
            format,
            converted,
            lines: line_count,
            then,
        });
    }

    /// `:wa`, `:wqa`, and `:xa`: writes every changed buffer that has a name, one after
    /// another, and then quits if `then` says so (`:help :wall`).
    pub(super) fn write_all(&mut self, force: bool, then: AfterWrite) {
        let mut queue: VecDeque<BufferId> = self
            .buffers
            .iter()
            .filter(|(_, b)| b.is_modified() && b.location().is_some())
            .map(|(id, _)| id)
            .collect();
        // The window's buffer first, as Vim's do_wqall() goes through the buffer list.
        let current = self.window.buffer();
        if let Some(i) = queue.iter().position(|b| *b == current) {
            queue.remove(i);
            queue.push_front(current);
        }
        if queue.is_empty() {
            if let AfterWrite::Quit { force: quit_force } = then {
                self.quit_all(quit_force || force);
            }
            return;
        }
        self.write_queue = Some(WriteQueue {
            buffers: queue,
            force,
            then,
        });
        self.next_queued_write();
    }

    /// Starts the next write of `:wa`, or quits after the last one when asked to.
    fn next_queued_write(&mut self) {
        let Some(queue) = self.write_queue.as_mut() else {
            return;
        };
        let Some(buffer) = queue.buffers.pop_front() else {
            let then = queue.then;
            let force = queue.force;
            self.write_queue = None;
            if let AfterWrite::Quit { force: quit_force } = then {
                self.quit_all(quit_force || force);
            }
            return;
        };
        let force = queue.force;
        self.write_buffer(&WriteSpec {
            buffer,
            force,
            file: None,
            lines: None,
            then: AfterWrite::Nothing,
            rename: false,
            encoding: None,
        });
        if !self.writing() {
            // The write could not start; the rest is not written either.
            self.write_queue = None;
        }
    }

    /// `:wq`, `:x`, and `ZZ`: writes, then quits once the write succeeded.
    pub(super) fn write_quit_command(&mut self, force: bool, file: Option<&str>, xit: bool) {
        let modified = self.current_buffer().is_some_and(|b| b.is_modified());
        if xit && !modified {
            self.quit(force);
            return;
        }
        self.write_command(force, file, AfterWrite::Quit { force });
    }

    /// Handles the file service's answer to a write.
    pub(super) fn file_written(
        &mut self,
        buffer: BufferId,
        revision: Revision,
        location: &Location,
        result: Result<WrittenFile, WriteFailure>,
    ) {
        let Some(pending) = self
            .pending_write
            .take_if(|p| p.buffer == buffer && p.revision == revision && p.location == *location)
        else {
            return;
        };
        let name = location.to_string();
        let written = match result {
            Ok(written) => written,
            Err(failure) => {
                let text = write_failure_text(&name, &failure);
                self.set_message(MessageKind::Error, text.clone());
                if pending.then.for_agent() {
                    self.agent_save_done(buffer, Err(text));
                    return;
                }
                // `:wa` stops at the first failure, and does not quit. A `:cdo` whose command
                // wrote goes on, as it does after any failing command.
                self.write_queue = None;
                return;
            }
        };
        if pending.own_file
            && let Some(buf) = self.buffers.get_mut(buffer)
        {
            let mut file = *buf.file();
            file.fingerprint = Some(written.fingerprint);
            file.read_only = written.read_only;
            // The file now has the format it was written in (`:set ff=dos | w`).
            file.encoding = pending.format.encoding;
            file.line_ending = pending.format.line_ending;
            file.end_of_line = pending.format.final_newline;
            buf.set_file(file);
            // Vim resets 'readonly' once the file was written, as with `:w!`.
            let _ = buf
                .options_mut()
                .set(OptionId::ReadOnly, OptionValue::Bool(false));
            let unchanged = buf.revision() == revision;
            if unchanged {
                buf.undo_tree_mut().mark_saved();
            } else if let Some(state) = pending.state {
                // Changed while it was written: undoing back to the text written makes the
                // buffer unmodified again.
                buf.undo_tree_mut().mark_saved_at(state);
            }
            let saved = !buf.is_modified();
            let was_new = matches!(buf.load_state(), LoadState::New | LoadState::NoFile);
            if was_new {
                buf.set_load_state(LoadState::Loaded);
                self.effects.push(Effect::WatchFile {
                    buffer,
                    location: location.clone(),
                });
            }
            if saved {
                self.remove_recovery(buffer);
            }
            if unchanged {
                self.save_undo_file(buffer);
            }
        }
        let mut text = format!("\"{name}\"");
        if written.created {
            text.push_str(" [New]");
        }
        if pending.converted {
            text.push_str(" [converted]");
        }
        if pending.format.line_ending == LineEnding::Dos {
            text.push_str(" [dos]");
        }
        if !pending.format.final_newline && pending.lines > 0 {
            text.push_str(" [noeol]");
        }
        text.push_str(&format!(" {}L, {}B written", pending.lines, written.bytes));
        self.info(text);
        self.redraw = true;
        if let AfterWrite::Quit { force } = pending.then {
            // Vim writes before it takes another key; here keys typed during the write may
            // have changed the text, and quitting (even with `!`) would lose that change.
            let changed = self
                .buffers
                .get(buffer)
                .is_some_and(|b| b.revision() != revision);
            if changed {
                self.error(format!(
                    "vied: \"{name}\" was changed while it was written; not quitting"
                ));
            } else {
                self.quit(force);
            }
        }
        if pending.then.for_agent() {
            self.agent_save_done(buffer, Ok(()));
        }
        if self.write_queue.is_some() {
            self.next_queued_write();
        }
    }
}

/// The message for a write that failed.
fn write_failure_text(name: &str, failure: &WriteFailure) -> String {
    {
        match failure {
            WriteFailure::Changed => {
                "WARNING: The file has been changed since reading it!!! (add ! to override)"
                    .to_string()
            }
            WriteFailure::Created => format!(
                "W13: Warning: File \"{name}\" has been created after editing started \
                 (add ! to override)"
            ),
            WriteFailure::Exists => "E13: File exists (add ! to override)".to_string(),
            WriteFailure::Unencodable { line } => format!(
                "E513: Write error, conversion failed in line {line} \
                 (use :w ++enc=utf-8 to override)"
            ),
            WriteFailure::PermissionDenied { detail } => {
                format!("\"{name}\" E212: Can't open file for writing: {detail}")
            }
            WriteFailure::StorageFull { detail } => {
                format!("E514: Write error (file system full?): {detail}")
            }
            WriteFailure::Busy => "vied: the file service is busy; try again".to_string(),
            WriteFailure::Other { detail } => format!("vied: could not write \"{name}\": {detail}"),
        }
    }
}

impl Editor {
    // ---------------------------------------------------------------------------------------
    // Changes made by others.
    // ---------------------------------------------------------------------------------------

    /// Returns `true` when a question about the file may be asked: in Normal mode, with no
    /// command partly typed and no keys queued. Otherwise keys typed for something else could
    /// answer it (Vim checks at the same times).
    pub(super) fn ready_for_check(&self) -> bool {
        // `:s///c`, the pager, a running shell command, and commands that wait (`:g`,
        // `:normal`, `:cdo`, the rest of a line) all stay in Normal mode, but a prompt or a
        // reload then would answer their keys or change the text under them.
        self.mode == Mode::Normal
            && self.insert.is_none()
            && self.prompt.is_none()
            && self.confirm.is_none()
            && self.output.is_none()
            && !self.shell_running()
            && self.clipboard_wait.is_none()
            && !self.in_frame()
            && self.pending_keys().is_empty()
            && !self.waits_for_mapping()
            && !self.typeahead.has_stuffed()
    }

    /// Runs a check that waited for Normal mode.
    /// Whether a write of `buffer` is under way.
    pub(super) fn is_writing(&self, buffer: BufferId) -> bool {
        self.pending_write
            .as_ref()
            .is_some_and(|p| p.buffer == buffer)
    }

    pub(super) fn run_wanted_check(&mut self) {
        if self.check_wanted && self.ready_for_check() {
            self.check_wanted = false;
            self.check_current_file();
        }
    }

    /// Asks the file service whether the current buffer's file changed (`:checktime`), when
    /// the terminal regains focus or the watcher saw activity; outside Normal mode, once the
    /// editor is back in it.
    pub(super) fn check_current_file(&mut self) {
        let buffer = self.window.buffer();
        if self
            .pending_write
            .as_ref()
            .is_some_and(|p| p.buffer == buffer)
        {
            return;
        }
        if !self.ready_for_check() {
            self.check_wanted = true;
            return;
        }
        let Some(buf) = self.buffers.get(buffer) else {
            return;
        };
        if buf.load_state() != LoadState::Loaded || self.reloading.contains(&buffer) {
            return;
        }
        let (Some(location), Some(expected)) = (buf.location(), buf.seen_fingerprint()) else {
            return;
        };
        self.effects.push(Effect::CheckFile {
            buffer,
            location: location.clone(),
            expected,
        });
    }

    /// The watcher saw activity on a buffer's file.
    pub(super) fn file_touched(&mut self, buffer: BufferId) {
        // Other buffers are checked when they are shown again (M2.9).
        if buffer == self.window.buffer() {
            self.check_current_file();
        }
    }

    /// Acts on a change to a buffer's file (`:help timestamp`, W11, W12, E211).
    pub(super) fn file_changed(&mut self, buffer: BufferId, change: ExternalChange) {
        if self
            .pending_write
            .as_ref()
            .is_some_and(|p| p.buffer == buffer)
            || self.reloading.contains(&buffer)
        {
            return;
        }
        if !self.ready_for_check() {
            // Nothing is recorded, so the check made later finds the same change.
            self.check_wanted = buffer == self.window.buffer();
            return;
        }
        let autoread = self.flag_option(OptionId::AutoRead);
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        let name = buf.display_name();
        let modified = buf.is_modified();
        match change {
            // Only the time changed: the next check compares with the new time.
            ExternalChange::Touched(now) => buf.set_seen(Some(now)),
            ExternalChange::Deleted => {
                if buf.seen_fingerprint().is_none() {
                    return;
                }
                let mut file = *buf.file();
                file.fingerprint = None;
                buf.set_file(file);
                buf.set_seen(None);
                self.error(format!("E211: File \"{name}\" no longer available"));
            }
            ExternalChange::Changed(now) => {
                // A check that raced with our own write sees what we wrote.
                if buf.file().fingerprint == Some(now) || buf.seen_fingerprint() == Some(now) {
                    return;
                }
                buf.set_seen(Some(now));
                if !modified && autoread {
                    self.reload(buffer);
                    return;
                }
                let (message, tag) = if modified {
                    (
                        format!(
                            "W12: Warning: File \"{name}\" has changed and the buffer was \
                             changed in vied as well"
                        ),
                        "W12",
                    )
                } else {
                    (
                        format!("W11: Warning: File \"{name}\" has changed since editing started"),
                        "W11",
                    )
                };
                let choices = vec![
                    PromptChoice {
                        label: "OK".into(),
                        key: 'o',
                    },
                    PromptChoice {
                        label: "Load File".into(),
                        key: 'l',
                    },
                ];
                self.ask(
                    Prompt {
                        message: format!("{message}\nSee \":help {tag}\" for more info."),
                        choices,
                    },
                    PromptPurpose::FileChanged { buffer },
                );
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // Reading again.
    // ---------------------------------------------------------------------------------------

    /// Reads a buffer's file again, replacing its text (`:e!`, a change with 'autoread',
    /// "Load File").
    pub(super) fn reload(&mut self, buffer: BufferId) {
        let Some(buf) = self.buffers.get(buffer) else {
            return;
        };
        let Some(location) = buf.location().cloned() else {
            return;
        };
        if buf.load_state() != LoadState::Loaded {
            // Nothing was read: read it as the first time.
            if let Some(buf) = self.buffers.get_mut(buffer) {
                buf.unload();
            }
            if let Some(effect) = self.start_load(buffer) {
                self.effects.push(effect);
            }
            return;
        }
        if !self.reloading.contains(&buffer) {
            self.reloading.push(buffer);
        }
        self.read_wait_interrupted = false;
        let effect = self.load_effect(buffer, location);
        self.effects.push(effect);
    }

    /// The effect that reads a buffer's file, with the `++enc` and `++bin` given for this
    /// read, if any.
    pub(super) fn load_effect(&mut self, buffer: BufferId, location: Location) -> Effect {
        let read = self.read_options.take_if(|r| r.buffer == buffer);
        Effect::LoadFile {
            buffer,
            location,
            binary: read
                .as_ref()
                .and_then(|r| r.binary)
                .unwrap_or(self.binary_all),
            encoding: read.and_then(|r| r.encoding),
        }
    }

    /// Replaces a buffer's text with its file read again. In the current buffer, a file of up
    /// to 10,000 lines replaces the text as one undo step (Vim's 'undoreload'); otherwise the
    /// history starts again. The cursor stays on its line (`:help :edit!`).
    pub(super) fn reloaded(&mut self, buffer: BufferId, file: LoadedFile) {
        let now = self.undo_clock();
        let current = buffer == self.window.buffer();
        let cursor_line = self.window.cursor().line;
        if current {
            self.leave_visual_quietly();
            self.insert = None;
            self.mode = Mode::Normal;
        }
        let undoable = current && file.text.len_lines() <= UNDO_RELOAD_LINES;
        let Some(buf) = self.buffers.get(buffer) else {
            return;
        };
        if undoable {
            let old_len = buf.text().len_bytes();
            if *buf.text() != file.text {
                self.commit_undo();
                let replace = Edit::new(ByteIdx::ZERO..ByteIdx::new(old_len), file.text.contents());
                let _ = self.apply_transaction(vec![replace]);
                self.commit_undo();
            }
            if let Some(buf) = self.buffers.get_mut(buffer) {
                buf.set_file(file.metadata);
                buf.undo_tree_mut().mark_saved();
            }
        } else if let Some(buf) = self.buffers.get_mut(buffer) {
            // The text is replaced wholesale; file_loaded() starts its highlighting again.
            buf.set_loaded(file.text, file.metadata, now);
            if current {
                self.line_undo = None;
            }
            self.clamp_other_windows(buffer);
        }
        if current {
            let last = self.text().map_or(LineIdx::ZERO, Text::last_line);
            let sol = self.startofline();
            self.move_to_line(cursor_line.min(last), sol);
        }
    }

    // ---------------------------------------------------------------------------------------
    // Editing another file.
    // ---------------------------------------------------------------------------------------

    /// `:e`, `:e!`, `:e {file}`, and `:e! {file}` (`:help :edit`).
    pub(super) fn edit_command(&mut self, force: bool, file: Option<&str>) {
        self.edit_file(force, file, None, None);
    }

    /// `:e` with `++enc` and `++bin` or `++nobin` for this read (`:help ++opt`).
    pub(super) fn edit_file(
        &mut self,
        force: bool,
        file: Option<&str>,
        encoding: Option<Encoding>,
        binary: Option<bool>,
    ) {
        let target = match file {
            Some(name) => match self.resolve_file(name) {
                Some(location) => Some(location),
                None => return,
            },
            None => None,
        };
        self.edit_target(force, target, encoding, binary);
    }

    /// Opens a file already found in the current window, as the file tree and the picker
    /// do: as `:e {file}`, except that a window already showing the file keeps it as it is,
    /// rather than reading it again (or refusing with E37 when it has changes). Returns
    /// `true` if the window shows the file now.
    pub(super) fn open_location(&mut self, location: Location) -> bool {
        self.open_location_with(location, false)
    }

    /// Opens a file as [`Editor::open_location`] does; with `force`, as `:e!`, abandoning the
    /// changes of the buffer left (`:cc!`).
    pub(super) fn open_location_with(&mut self, location: Location, force: bool) -> bool {
        if self.current_buffer().and_then(Buffer::location) == Some(&location) {
            return true;
        }
        self.edit_target(force, Some(location.clone()), None, None);
        self.current_buffer().and_then(Buffer::location) == Some(&location)
    }

    /// `:e` of `target`, or of the current file again without one.
    fn edit_target(
        &mut self,
        force: bool,
        target: Option<Location>,
        encoding: Option<Encoding>,
        binary: Option<bool>,
    ) {
        if target.is_some() && !self.leave_tree_window() {
            return;
        }
        let read = |buffer| {
            (encoding.is_some() || binary.is_some()).then_some(ReadOptions {
                buffer,
                encoding,
                binary,
            })
        };
        let current = self.window.buffer();
        let Some(buf) = self.buffers.get(current) else {
            return;
        };
        let modified = buf.is_modified();
        let same = target.is_none() || target.as_ref() == buf.location();
        if same {
            if buf.location().is_none() {
                self.error("E32: No file name");
                return;
            }
            if modified && !force {
                self.error("E37: No write since last change (add ! to override)");
                return;
            }
            self.read_options = read(current);
            self.reload(current);
            return;
        }
        // With 'hidden' the buffer left behind keeps its text and changes, even after `:e!`
        // (Vim's buf_hide()); without it, the changes need `!` and are dropped. Another window
        // showing the buffer keeps it, changes and all (Vim's do_ecmd()).
        let hidden = self.flag_option(OptionId::Hidden);
        if modified && !force && !hidden && self.windows_showing(current) <= 1 {
            self.error("E37: No write since last change (add ! to override)");
            return;
        }
        let Some(target) = target else {
            return;
        };
        let existing = self
            .buffers
            .iter()
            .find(|(_, b)| b.location() == Some(&target))
            .map(|(id, _)| id);
        // Vim's do_ecmd(): `<C-o>` returns to where the cursor was.
        self.set_pcmark();
        let next = existing.unwrap_or_else(|| self.add_buffer(Some(target), Some(current)));
        // Editing a buffer that was deleted puts it back in the list.
        if let Some(buf) = self.buffers.get_mut(next) {
            buf.set_listed(true);
        }
        let leave = if hidden { Leave::Hide } else { Leave::Unload };
        self.read_options = read(next);
        self.show_buffer(next, leave, ReturnColumn::FirstNonBlank);
    }

    /// Shows W10 when a read-only buffer is first changed (`:help W10`).
    pub(super) fn warn_if_readonly(&mut self) {
        if !self.flag_option(OptionId::ReadOnly) {
            return;
        }
        let buffer = self.window.buffer();
        if self
            .buffers
            .get_mut(buffer)
            .is_some_and(Buffer::warn_readonly_once)
        {
            self.info("W10: Warning: Changing a readonly file");
        }
    }
}

/// Joins a relative name to a directory, dropping `.` components and repeated slashes, so that
/// one file has one name. `..` is kept: after a symbolic link it leads to the parent of the
/// link's target, which only the file system knows.
pub(super) fn join_lexically(base: &[u8], name: &[u8]) -> Vec<u8> {
    let mut path = Vec::with_capacity(base.len() + name.len() + 1);
    for component in base
        .split(|&b| b == b'/')
        .chain(name.split(|&b| b == b'/'))
        .filter(|c| !c.is_empty() && *c != b".")
    {
        path.push(b'/');
        path.extend_from_slice(component);
    }
    if path.is_empty() {
        path.push(b'/');
    }
    path
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::core::buffer::{FileMetadata, Fingerprint};
    use crate::core::clock::ManualClock;
    use crate::core::editor::tests::keys;
    use crate::core::editor::{EditorConfig, Effect, Message};
    use crate::core::event::{
        Event, ExitStatus, LoadFailure, LoadFailureKind, ServiceMessage, TerminalEvent,
    };
    use crate::core::options::OptionStore;

    const PATH: &str = "/test/file.txt";

    fn fingerprint(n: u8) -> Fingerprint {
        Fingerprint {
            size: u64::from(n),
            modified: Some(i128::from(n)),
            hash: Some([n; 32]),
        }
    }

    fn metadata() -> FileMetadata {
        FileMetadata {
            end_of_line: true,
            fingerprint: Some(fingerprint(1)),
            ..FileMetadata::default()
        }
    }

    fn config() -> EditorConfig {
        EditorConfig {
            cwd: Some(EnvPath::new("/test").expect("path")),
            home: Some(EnvPath::new("/home/u").expect("path")),
            ..EditorConfig::default()
        }
    }

    fn nohidden() -> EditorConfig {
        let mut options = OptionStore::default();
        let _ = options
            .set_global(OptionId::Hidden, OptionValue::Bool(false))
            .expect("a flag");
        EditorConfig {
            options,
            ..config()
        }
    }

    fn without_autoread() -> EditorConfig {
        let mut options = OptionStore::default();
        let _ = options
            .set_global(OptionId::AutoRead, OptionValue::Bool(false))
            .expect("a flag");
        EditorConfig {
            options,
            ..config()
        }
    }

    fn location(path: &str) -> Location {
        Location::local(EnvPath::new(path).expect("path"))
    }

    fn loaded(text: &str, metadata: FileMetadata) -> ServiceMessage {
        ServiceMessage::FileLoaded {
            buffer: BufferId::default(),
            result: Ok(LoadedFile {
                text: Text::from(text),
                metadata,
                bytes: u64::try_from(text.len()).expect("small"),
            }),
        }
    }

    /// Sends a file's contents to the buffer that `effects` asked to read.
    fn answer_load(editor: &mut Editor, effects: &[Effect], text: &str, metadata: FileMetadata) {
        let buffer = effects
            .iter()
            .find_map(|e| match e {
                Effect::LoadFile { buffer, .. } => Some(*buffer),
                _ => None,
            })
            .expect("a file is read");
        let ServiceMessage::FileLoaded { result, .. } = loaded(text, metadata) else {
            unreachable!("loaded() builds FileLoaded");
        };
        crate::core::editor::tests::classify(editor, buffer);
        let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result,
        }));
    }

    fn open_with(config: EditorConfig, text: &str, metadata: FileMetadata) -> Editor {
        let mut editor = Editor::new(config, Arc::new(ManualClock::default()));
        let effects = editor.open(vec![location(PATH)]);
        answer_load(&mut editor, &effects, text, metadata);
        editor
    }

    fn open(text: &str) -> Editor {
        open_with(config(), text, metadata())
    }

    fn write_request(effects: &[Effect]) -> Option<WriteRequest> {
        effects.iter().find_map(|e| match e {
            Effect::WriteFile(request) => Some((**request).clone()),
            _ => None,
        })
    }

    fn answer_write(
        editor: &mut Editor,
        request: &WriteRequest,
        result: Result<WrittenFile, WriteFailure>,
    ) -> Vec<Effect> {
        editor.handle(Event::Service(ServiceMessage::FileWritten {
            buffer: request.buffer,
            revision: request.revision,
            location: request.location.clone(),
            result,
        }))
    }

    fn written(bytes: u64, created: bool) -> Result<WrittenFile, WriteFailure> {
        Ok(WrittenFile {
            fingerprint: fingerprint(2),
            bytes,
            created,
            read_only: false,
        })
    }

    fn changed(editor: &mut Editor, change: ExternalChange) -> Vec<Effect> {
        let buffer = editor.window().buffer();
        editor.handle(Event::Service(ServiceMessage::FileChanged {
            buffer,
            change,
        }))
    }

    fn focus(editor: &mut Editor) -> Vec<Effect> {
        editor.handle(Event::Terminal(TerminalEvent::FocusGained))
    }

    fn message(editor: &Editor) -> &str {
        super::super::tests::message_text(editor)
    }

    fn text(editor: &Editor) -> String {
        editor
            .current_buffer()
            .map(|b| b.text().contents())
            .unwrap_or_default()
    }

    fn modified(editor: &Editor) -> bool {
        editor.current_buffer().is_some_and(Buffer::is_modified)
    }

    fn flag(editor: &Editor, id: OptionId) -> bool {
        editor.options().flag(id, editor.option_context())
    }

    fn checked(effects: &[Effect]) -> Option<Fingerprint> {
        effects.iter().find_map(|e| match e {
            Effect::CheckFile { expected, .. } => Some(*expected),
            _ => None,
        })
    }

    #[test]
    fn w_writes_the_file_and_marks_the_buffer_saved() {
        let mut editor = open("one\ntwo");
        let _ = keys(&mut editor, "x");
        let request = write_request(&keys(&mut editor, ":w<CR>")).expect("a write");
        assert_eq!(request.location, location(PATH));
        assert_eq!(request.text.contents(), "ne\ntwo");
        assert_eq!(
            request.overwrite,
            Overwrite::IfUnchanged(Some(fingerprint(1)))
        );
        assert_eq!(
            request.format,
            SaveFormat {
                encoding: Encoding::Utf8,
                bom: false,
                line_ending: LineEnding::Unix,
                final_newline: true,
            }
        );
        assert!(
            modified(&editor),
            "saved only once the file service answers"
        );
        let _ = answer_write(&mut editor, &request, written(7, false));
        assert_eq!(message(&editor), "\"/test/file.txt\" 2L, 7B written");
        assert!(!modified(&editor));
        // Later checks compare with the file as written.
        assert_eq!(checked(&focus(&mut editor)), Some(fingerprint(2)));
    }

    #[test]
    fn a_change_made_while_writing_keeps_the_buffer_modified() {
        let mut editor = open("one\ntwo");
        let request = write_request(&keys(&mut editor, "x:w<CR>")).expect("a write");
        let _ = keys(&mut editor, "x");
        let _ = answer_write(&mut editor, &request, written(6, false));
        assert!(modified(&editor));
    }

    #[test]
    fn undoing_a_change_made_while_writing_returns_to_the_saved_state() {
        // Regression: the save point was skipped when the text changed during the write.
        let mut editor = open("one\ntwo");
        let request = write_request(&keys(&mut editor, "x:w<CR>")).expect("a write");
        let _ = keys(&mut editor, "x");
        let _ = answer_write(&mut editor, &request, written(6, false));
        assert!(modified(&editor));
        let _ = keys(&mut editor, "u");
        assert_eq!(text(&editor), "ne\ntwo");
        assert!(!modified(&editor), "the text written is the save point");
        let _ = keys(&mut editor, "u");
        assert!(modified(&editor));
    }

    #[test]
    fn a_write_from_insert_mode_saves_the_text_typed_so_far() {
        // Regression: `<C-o>:w` wrote the changes being grouped but marked the state before
        // them as saved.
        let mut editor = open("one");
        let request = write_request(&keys(&mut editor, "Aab<C-o>:w<CR>")).expect("a write");
        assert_eq!(request.text.contents(), "oneab");
        let _ = answer_write(&mut editor, &request, written(6, false));
        let _ = keys(&mut editor, "<Esc>");
        assert!(!modified(&editor), "the file has the text typed");
        let _ = keys(&mut editor, "u");
        assert_eq!(text(&editor), "one");
        assert!(modified(&editor));
    }

    #[test]
    fn wq_bang_does_not_quit_when_the_text_changed_during_the_write() {
        // Regression: `:wq!` quit and lost a change made while it was written.
        let mut editor = open("one");
        let request = write_request(&keys(&mut editor, ":wq!<CR>")).expect("a write");
        let _ = keys(&mut editor, "x");
        let effects = answer_write(&mut editor, &request, written(4, false));
        assert!(!effects.iter().any(|e| matches!(e, Effect::Exit(_))));
        assert_eq!(
            message(&editor),
            "vied: \"/test/file.txt\" was changed while it was written; not quitting"
        );
        assert_eq!(text(&editor), "ne");
        assert!(modified(&editor));
    }

    #[test]
    fn a_second_write_waits_for_the_first() {
        let mut editor = open("one");
        let first = write_request(&keys(&mut editor, ":w<CR>")).expect("a write");
        assert_eq!(write_request(&keys(&mut editor, ":w<CR>")), None);
        assert!(message(&editor).contains("being written"));
        let _ = answer_write(&mut editor, &first, written(4, false));
        assert!(write_request(&keys(&mut editor, ":w<CR>")).is_some());
    }

    #[test]
    fn an_answer_for_another_revision_is_ignored() {
        let mut editor = open("one");
        let mut request = write_request(&keys(&mut editor, "x:w<CR>")).expect("a write");
        request.revision = request.revision.next();
        let _ = answer_write(&mut editor, &request, written(3, false));
        assert!(modified(&editor));
        assert!(!message(&editor).contains("written"));
    }

    #[test]
    fn w_without_a_name_fails_with_e32_and_w_name_names_the_buffer() {
        let mut editor = Editor::new(config(), Arc::new(ManualClock::default()));
        let effects = keys(&mut editor, "ihello<Esc>:w<CR>");
        assert_eq!(write_request(&effects), None);
        assert_eq!(message(&editor), "E32: No file name");
        let request = write_request(&keys(&mut editor, ":w ./new.txt<CR>")).expect("a write");
        assert_eq!(request.location, location("/test/new.txt"));
        assert_eq!(request.overwrite, Overwrite::Never);
        let effects = answer_write(&mut editor, &request, written(6, true));
        assert_eq!(message(&editor), "\"/test/new.txt\" [New] 1L, 6B written");
        assert_eq!(
            editor.current_buffer().and_then(Buffer::location),
            Some(&location("/test/new.txt"))
        );
        assert!(!modified(&editor));
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::WatchFile { .. }))
        );
        assert_eq!(
            editor.current_buffer().map(Buffer::load_state),
            Some(LoadState::Loaded)
        );
    }

    #[test]
    fn file_renames_the_buffer_so_that_it_is_classified_journaled_and_not_overwritten() {
        // Regression (review C-3): `:file {name}` never had the new file classified, so the
        // buffer was never journaled, and it kept the old file's fingerprint.
        let mut editor = open("one");
        let target = location("/test/other.txt");
        let effects = keys(&mut editor, ":file other.txt<CR>");
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::ClassifyFile { location, .. } if *location == target)),
            "{effects:?}"
        );
        assert_eq!(
            message(&editor),
            "\"/test/other.txt\" [Not edited] 1 line --100%--"
        );
        let journaled = |effects: &[Effect]| {
            effects
                .iter()
                .any(|e| matches!(e, Effect::Journal(batch) if batch.location == target))
        };
        // Until the file service answers, nothing is journaled.
        assert!(!journaled(&keys(&mut editor, "x")));
        let buffer = editor.window().buffer();
        let effects = editor.handle(Event::Service(ServiceMessage::FileClassified {
            buffer,
            location: target.clone(),
            skip_listed: false,
        }));
        assert!(
            journaled(&effects),
            "the waiting change is journaled: {effects:?}"
        );
        // The file was not read: writing it does not overwrite an existing file.
        let request = write_request(&keys(&mut editor, ":w<CR>")).expect("a write");
        assert_eq!(request.overwrite, Overwrite::Never);
        let _ = answer_write(&mut editor, &request, Err(WriteFailure::Exists));
        assert_eq!(message(&editor), "E13: File exists (add ! to override)");
        let request = write_request(&keys(&mut editor, ":w!<CR>")).expect("a write");
        assert_eq!(request.overwrite, Overwrite::Always);
        let _ = answer_write(&mut editor, &request, written(2, false));
        let request = write_request(&keys(&mut editor, "ia<Esc>:w<CR>")).expect("a write");
        assert_eq!(
            request.overwrite,
            Overwrite::IfUnchanged(Some(fingerprint(2)))
        );
    }

    #[test]
    fn file_and_saveas_refuse_the_name_of_another_loaded_buffer() {
        // Regression (review C-3): two buffers could share one file.
        let mut editor = open("one");
        let effects = keys(&mut editor, ":e /test/b.txt<CR>");
        answer_load(&mut editor, &effects, "b", metadata());
        let _ = keys(&mut editor, ":e #<CR>");
        let _ = keys(&mut editor, ":file b.txt<CR>");
        assert_eq!(
            message(&editor),
            "E95: Buffer with this name already exists"
        );
        assert_eq!(
            editor.current_buffer().and_then(Buffer::location),
            Some(&location(PATH))
        );
        let effects = keys(&mut editor, ":saveas b.txt<CR>");
        assert_eq!(write_request(&effects), None);
        assert_eq!(message(&editor), "E139: File is loaded in another buffer");
        let effects = keys(&mut editor, ":w! b.txt<CR>");
        assert_eq!(write_request(&effects), None);
        assert_eq!(message(&editor), "E139: File is loaded in another buffer");
        // A buffer that is not loaded gives up its name, as in Vim.
        let _ = keys(&mut editor, ":badd c.txt<CR>:file c.txt<CR>");
        assert_eq!(
            editor.current_buffer().and_then(Buffer::location),
            Some(&location("/test/c.txt"))
        );
        let named_c = editor
            .buffers
            .values()
            .filter(|b| b.location() == Some(&location("/test/c.txt")))
            .count();
        assert_eq!(named_c, 1);
    }

    #[test]
    fn w_to_another_file_keeps_the_buffer_and_refuses_to_overwrite() {
        let mut editor = open("one");
        let request = write_request(&keys(&mut editor, "x:w ~/other.txt<CR>")).expect("a write");
        assert_eq!(request.location, location("/home/u/other.txt"));
        assert_eq!(request.overwrite, Overwrite::Never);
        let _ = answer_write(&mut editor, &request, Err(WriteFailure::Exists));
        assert_eq!(message(&editor), "E13: File exists (add ! to override)");
        let request = write_request(&keys(&mut editor, ":w! ~/other.txt<CR>")).expect("a write");
        assert_eq!(request.overwrite, Overwrite::Always);
        let _ = answer_write(&mut editor, &request, written(3, false));
        assert!(modified(&editor), "the buffer's own file was not written");
        assert_eq!(
            editor.current_buffer().and_then(Buffer::location),
            Some(&location(PATH))
        );
    }

    #[test]
    fn readonly_buffers_warn_on_change_and_need_a_bang_to_write() {
        let config = EditorConfig {
            read_only: true,
            ..config()
        };
        let mut editor = open_with(config, "one", metadata());
        assert_eq!(message(&editor), "\"/test/file.txt\" [readonly] 1L, 3B");
        let _ = keys(&mut editor, "x");
        assert_eq!(message(&editor), "W10: Warning: Changing a readonly file");
        let effects = keys(&mut editor, ":wq<CR>");
        assert_eq!(write_request(&effects), None);
        assert_eq!(
            message(&editor),
            "E45: 'readonly' option is set (add ! to override)"
        );
        assert_eq!(editor.exit_status(), None);
        let request = write_request(&keys(&mut editor, ":w!<CR>")).expect("a write");
        assert_eq!(request.overwrite, Overwrite::Always);
        let _ = answer_write(&mut editor, &request, written(3, false));
        assert!(
            !flag(&editor, OptionId::ReadOnly),
            "as in Vim, writing resets 'readonly'"
        );
    }

    #[test]
    fn insert_mode_in_a_readonly_buffer_warns_before_typing() {
        let mut editor = open_with(
            config(),
            "one",
            FileMetadata {
                read_only: true,
                ..metadata()
            },
        );
        let _ = keys(&mut editor, "i");
        assert_eq!(message(&editor), "W10: Warning: Changing a readonly file");
        let _ = keys(&mut editor, "<Esc>:<Esc>x");
        assert_ne!(
            message(&editor),
            "W10: Warning: Changing a readonly file",
            "only once"
        );
    }

    #[test]
    fn wq_quits_only_after_the_write_succeeded() {
        let mut editor = open("one");
        let request = write_request(&keys(&mut editor, "x:wq<CR>")).expect("a write");
        let effects = answer_write(&mut editor, &request, Err(WriteFailure::Changed));
        assert!(!effects.contains(&Effect::Exit(ExitStatus::SUCCESS)));
        assert_eq!(
            message(&editor),
            "WARNING: The file has been changed since reading it!!! (add ! to override)"
        );
        let request = write_request(&keys(&mut editor, ":wq!<CR>")).expect("a write");
        assert_eq!(request.overwrite, Overwrite::Always);
        let effects = answer_write(&mut editor, &request, written(3, false));
        assert!(effects.contains(&Effect::Exit(ExitStatus::SUCCESS)));
    }

    #[test]
    fn x_and_zz_write_only_a_modified_buffer() {
        let mut editor = open("one");
        let effects = keys(&mut editor, ":x<CR>");
        assert_eq!(write_request(&effects), None);
        assert!(effects.contains(&Effect::Exit(ExitStatus::SUCCESS)));

        let mut editor = open("one");
        let request = write_request(&keys(&mut editor, "xZZ")).expect("a write");
        assert_eq!(editor.exit_status(), None);
        let effects = answer_write(&mut editor, &request, written(3, false));
        assert!(effects.contains(&Effect::Exit(ExitStatus::SUCCESS)));
    }

    #[test]
    fn write_failures_are_reported_with_vims_messages() {
        let cases = [
            (
                WriteFailure::Created,
                "W13: Warning: File \"/test/file.txt\" has been created after editing started",
            ),
            (
                WriteFailure::Unencodable { line: 3 },
                "E513: Write error, conversion failed in line 3 (use :w ++enc=utf-8 to override)",
            ),
            (
                WriteFailure::PermissionDenied {
                    detail: "denied".into(),
                },
                "\"/test/file.txt\" E212: Can't open file for writing: denied",
            ),
            (
                WriteFailure::StorageFull {
                    detail: "full".into(),
                },
                "E514: Write error (file system full?): full",
            ),
            (
                WriteFailure::Busy,
                "vied: the file service is busy; try again",
            ),
        ];
        let mut editor = open("one");
        for (failure, expected) in cases {
            let request = write_request(&keys(&mut editor, ":w<CR>")).expect("a write");
            let _ = answer_write(&mut editor, &request, Err(failure));
            assert!(
                message(&editor).starts_with(expected),
                "{}",
                message(&editor)
            );
            // A message too long for the command line is shown in the output view.
            let kind = editor.message().map(Message::kind).or_else(|| {
                let output = editor.output()?;
                output.visible(usize::MAX).last().map(|(kind, _)| kind)
            });
            assert_eq!(kind, Some(MessageKind::Error));
        }
    }

    #[test]
    fn a_binary_file_is_written_byte_for_byte() {
        let binary = FileMetadata {
            encoding: Encoding::Latin1,
            binary: true,
            end_of_line: false,
            ..metadata()
        };
        let mut editor = open_with(config(), "a\0b", binary);
        assert_eq!(
            message(&editor),
            "\"/test/file.txt\" [binary] [noeol] 1L, 3B"
        );
        assert!(flag(&editor, OptionId::Binary));
        assert!(!flag(&editor, OptionId::FixEndOfLine));
        assert!(!flag(&editor, OptionId::ExpandTab));
        let request = write_request(&keys(&mut editor, ":w<CR>")).expect("a write");
        assert_eq!(request.format.encoding, Encoding::Latin1);
        assert!(!request.format.final_newline);
        let _ = answer_write(&mut editor, &request, written(3, false));
        assert_eq!(
            message(&editor),
            "\"/test/file.txt\" [noeol] 1L, 3B written"
        );
    }

    #[test]
    fn fixeol_adds_the_line_break_a_file_lacked() {
        let noeol = FileMetadata {
            end_of_line: false,
            ..metadata()
        };
        let mut editor = open_with(config(), "one", noeol);
        let request = write_request(&keys(&mut editor, ":w<CR>")).expect("a write");
        assert!(request.format.final_newline);
    }

    #[test]
    fn an_emptied_buffer_is_written_as_an_empty_file() {
        let mut editor = open("one");
        let request = write_request(&keys(&mut editor, "dd:w<CR>")).expect("a write");
        assert!(!request.format.final_newline);
        let _ = answer_write(&mut editor, &request, written(0, false));
        assert_eq!(message(&editor), "\"/test/file.txt\" 0L, 0B written");
        // A file of one empty line is written back as it was.
        let mut editor = open("");
        let request = write_request(&keys(&mut editor, ":w<CR>")).expect("a write");
        assert!(request.format.final_newline);
    }

    #[test]
    fn a_conversion_error_makes_the_buffer_readonly() {
        let damaged = FileMetadata {
            encoding: Encoding::Named("EUC-JP"),
            conversion_error: true,
            ..metadata()
        };
        let editor = open_with(config(), "a\u{fffd}", damaged);
        assert_eq!(
            message(&editor),
            "\"/test/file.txt\" [readonly] [euc-jp] [CONVERSION ERROR] 1L, 4B"
        );
        assert!(flag(&editor, OptionId::ReadOnly));
    }

    #[test]
    fn e_needs_a_bang_to_discard_changes() {
        let mut editor = open_with(nohidden(), "one", metadata());
        let effects = keys(&mut editor, "x:e<CR>");
        assert!(!effects.iter().any(|e| matches!(e, Effect::LoadFile { .. })));
        assert_eq!(
            message(&editor),
            "E37: No write since last change (add ! to override)"
        );
        let effects = keys(&mut editor, ":e other.txt<CR>");
        assert!(!effects.iter().any(|e| matches!(e, Effect::LoadFile { .. })));
        let mut scratch = Editor::new(config(), Arc::new(ManualClock::default()));
        let _ = keys(&mut scratch, ":e<CR>");
        assert_eq!(message(&scratch), "E32: No file name");
    }

    #[test]
    fn e_bang_reloads_as_one_undo_step_and_keeps_the_cursor_line() {
        // `:help :edit!`; checked against Vim 9.1: the cursor stays on its line, at the first
        // non-blank with 'startofline', and `u` brings the discarded changes back.
        let mut editor = open("a\n  b\nc");
        let effects = keys(&mut editor, "jx:e!<CR>");
        answer_load(&mut editor, &effects, "a\n  b\nc\nd", metadata());
        assert_eq!(text(&editor), "a\n  b\nc\nd");
        assert!(!modified(&editor));
        let cursor = editor.window().cursor();
        assert_eq!((cursor.line.get(), cursor.col.get()), (1, 2));
        assert_eq!(message(&editor), "\"/test/file.txt\" 4L, 9B");
        let _ = keys(&mut editor, "u");
        assert_eq!(text(&editor), "a\n b\nc");
        assert!(modified(&editor));
    }

    #[test]
    fn a_reload_that_fails_keeps_the_text() {
        let mut editor = open("one");
        let effects = keys(&mut editor, "x:e!<CR>");
        let buffer = editor.window().buffer();
        assert!(effects.contains(&Effect::LoadFile {
            buffer,
            location: location(PATH),
            binary: false,
            encoding: None,
        }));
        let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Err(LoadFailure {
                kind: LoadFailureKind::NotFound,
                detail: String::new(),
            }),
        }));
        assert_eq!(text(&editor), "ne");
        assert_eq!(
            message(&editor),
            "E211: File \"/test/file.txt\" no longer available"
        );
        assert_eq!(
            editor.current_buffer().map(Buffer::load_state),
            Some(LoadState::Loaded)
        );
    }

    #[test]
    fn with_hidden_e_file_keeps_the_changed_buffer() {
        // Checked against Vim 9.1 with 'hidden': `:e` and `:e!` to another file both keep the
        // changes of the buffer left behind.
        let mut editor = open("one");
        let first = editor.window().buffer();
        let effects = keys(&mut editor, "x:e! other.txt<CR>");
        assert!(!effects.contains(&Effect::UnwatchFile { buffer: first }));
        let second = editor.window().buffer();
        assert_ne!(first, second);
        // Keys typed while the other file is read wait for it, as Vim reads it first. `:q`
        // then goes back to the buffer with changes, unloading the other one (Vim's
        // `check_changed_any()`).
        let _ = keys(&mut editor, ":q<CR>");
        assert_eq!(editor.window().buffer(), second);
        answer_load(&mut editor, &effects, "other", metadata());
        assert_eq!(
            message(&editor),
            "E162: No write since last change for buffer \"file.txt\""
        );
        assert_eq!(editor.window().buffer(), first);
        assert_eq!(text(&editor), "ne");
        let effects = keys(&mut editor, ":e other.txt<CR>");
        assert!(effects.iter().any(|e| matches!(e, Effect::LoadFile { .. })));
        answer_load(&mut editor, &effects, "other", metadata());
        // Returning shows the kept text without reading the file again.
        let effects = keys(&mut editor, ":e file.txt<CR>");
        assert_eq!(editor.window().buffer(), first);
        assert!(!effects.iter().any(|e| matches!(e, Effect::LoadFile { .. })));
        assert_eq!(checked(&effects), Some(fingerprint(1)));
        assert_eq!(text(&editor), "ne");
        assert!(modified(&editor));
    }

    #[test]
    fn without_hidden_e_file_unloads_the_buffer_and_reads_the_other_file() {
        let mut editor = open_with(nohidden(), "one", metadata());
        let first = editor.window().buffer();
        let effects = keys(&mut editor, ":e other.txt<CR>");
        let second = editor.window().buffer();
        assert_ne!(first, second);
        assert!(effects.contains(&Effect::UnwatchFile { buffer: first }));
        assert!(effects.contains(&Effect::LoadFile {
            buffer: second,
            location: location("/test/other.txt"),
            binary: false,
            encoding: None,
        }));
        assert_eq!(
            editor.buffer(first).map(Buffer::load_state),
            Some(LoadState::NotLoaded)
        );
        // Interrupting the read lets keys run again; returning reads the first file again,
        // in its own buffer.
        let _ = keys(&mut editor, "<C-c>");
        assert_eq!(message(&editor), "Interrupted");
        let effects = keys(&mut editor, ":e /test/./file.txt<CR>");
        assert_eq!(editor.window().buffer(), first);
        assert!(effects.contains(&Effect::LoadFile {
            buffer: first,
            location: location(PATH),
            binary: false,
            encoding: None,
        }));
        // The answer for the abandoned second buffer changes nothing.
        let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer: second,
            result: Ok(LoadedFile {
                text: Text::from("late"),
                metadata: metadata(),
                bytes: 4,
            }),
        }));
        assert_eq!(
            editor.buffer(second).map(Buffer::load_state),
            Some(LoadState::NotLoaded)
        );
    }

    #[test]
    fn with_autoread_a_changed_file_reloads_an_unmodified_buffer() {
        let mut editor = open("one");
        assert_eq!(checked(&focus(&mut editor)), Some(fingerprint(1)));
        let effects = changed(&mut editor, ExternalChange::Changed(fingerprint(3)));
        assert!(editor.prompt().is_none());
        answer_load(&mut editor, &effects, "new", metadata());
        assert_eq!(text(&editor), "new");
        assert!(!modified(&editor));
    }

    #[test]
    fn without_autoread_a_changed_file_asks_w11() {
        let mut editor = open_with(without_autoread(), "one", metadata());
        let _ = changed(&mut editor, ExternalChange::Changed(fingerprint(3)));
        let prompt = editor.prompt().expect("a question");
        assert!(prompt.message.starts_with(
            "W11: Warning: File \"/test/file.txt\" has changed since editing started"
        ));
        assert_eq!(prompt.choices_line(), "[O]K, (L)oad File: ");
        // Keys that are not answers change nothing.
        let _ = keys(&mut editor, "x");
        assert_eq!(text(&editor), "one");
        assert!(editor.prompt().is_some());
        let effects = keys(&mut editor, "L");
        assert!(editor.prompt().is_none());
        answer_load(&mut editor, &effects, "new", metadata());
        assert_eq!(text(&editor), "new");
    }

    #[test]
    fn ok_keeps_the_buffer_and_a_later_write_does_not_warn_again() {
        let mut editor = open("one");
        let _ = keys(&mut editor, "x");
        let _ = changed(&mut editor, ExternalChange::Changed(fingerprint(3)));
        let prompt = editor.prompt().expect("a question");
        assert!(
            prompt
                .message
                .starts_with("W12: Warning: File \"/test/file.txt\" has changed")
        );
        assert!(prompt.message.ends_with("See \":help W12\" for more info."));
        let _ = keys(&mut editor, "<Esc>");
        assert!(editor.prompt().is_none());
        assert_eq!(text(&editor), "ne");
        let request = write_request(&keys(&mut editor, ":w<CR>")).expect("a write");
        assert_eq!(
            request.overwrite,
            Overwrite::IfUnchanged(Some(fingerprint(3)))
        );
    }

    #[test]
    fn a_change_waits_while_substitute_asks_the_pager_shows_or_a_shell_command_runs() {
        let reads =
            |effects: &[Effect]| effects.iter().any(|e| matches!(e, Effect::LoadFile { .. }));
        // Unmodified with 'autoread': the file would be read again under `:s///c`.
        let mut editor = open("one\ntwo");
        let _ = keys(&mut editor, ":%s/o/0/c<CR>");
        assert!(editor.substitute_question().is_some());
        let effects = changed(&mut editor, ExternalChange::Changed(fingerprint(3)));
        assert!(!reads(&effects));
        assert!(checked(&focus(&mut editor)).is_none());
        // Modified: `l` is `:s///c`'s "last", not W12's "(L)oad File".
        let _ = keys(&mut editor, "y");
        let _ = changed(&mut editor, ExternalChange::Changed(fingerprint(3)));
        assert!(editor.prompt().is_none());
        let effects = keys(&mut editor, "l");
        assert_eq!(text(&editor), "0ne\ntw0");
        assert!(editor.substitute_question().is_none());
        // The check waited for the end of `:s///c`.
        assert_eq!(checked(&effects), Some(fingerprint(1)));

        // The pager (`-- More --`).
        let mut editor = open("one");
        let _ = keys(&mut editor, ":registers<CR>");
        assert!(editor.output().is_some());
        assert!(checked(&focus(&mut editor)).is_none());
        let effects = keys(&mut editor, "<CR>");
        assert!(editor.output().is_none());
        assert_eq!(checked(&effects), Some(fingerprint(1)));

        // A shell command.
        let mut editor = open("one");
        let id = keys(&mut editor, ":!true<CR>")
            .into_iter()
            .find_map(|e| match e {
                Effect::RunShell(job) => Some(job.id),
                _ => None,
            })
            .expect("a shell job");
        assert!(checked(&focus(&mut editor)).is_none());
        let effects = changed(&mut editor, ExternalChange::Changed(fingerprint(3)));
        assert!(!reads(&effects));
        // Vim checks when a shell command ends.
        let effects = editor.handle(Event::Service(ServiceMessage::ShellDone {
            id,
            result: Ok(crate::core::event::ShellOutcome::default()),
        }));
        assert_eq!(checked(&effects), Some(fingerprint(1)));
    }

    #[test]
    fn a_deleted_file_is_reported_and_writing_it_again_checks_for_a_new_one() {
        let mut editor = open("one");
        let _ = changed(&mut editor, ExternalChange::Deleted);
        assert_eq!(
            message(&editor),
            "E211: File \"/test/file.txt\" no longer available"
        );
        assert_eq!(checked(&focus(&mut editor)), None);
        let request = write_request(&keys(&mut editor, ":w<CR>")).expect("a write");
        assert_eq!(request.overwrite, Overwrite::IfUnchanged(None));
    }

    #[test]
    fn a_touched_file_is_noted_silently() {
        let mut editor = open("one");
        let before = message(&editor).to_string();
        let _ = changed(&mut editor, ExternalChange::Touched(fingerprint(4)));
        assert!(editor.prompt().is_none());
        assert_eq!(message(&editor), before);
        assert_eq!(checked(&focus(&mut editor)), Some(fingerprint(4)));
    }

    #[test]
    fn a_change_that_matches_our_write_is_ignored() {
        let mut editor = open("one");
        let request = write_request(&keys(&mut editor, "x:w<CR>")).expect("a write");
        let _ = answer_write(&mut editor, &request, written(3, false));
        let effects = changed(&mut editor, ExternalChange::Changed(fingerprint(2)));
        assert!(effects.is_empty());
        assert!(editor.prompt().is_none());
    }

    #[test]
    fn checks_wait_for_normal_mode() {
        let mut editor = open_with(without_autoread(), "one", metadata());
        let _ = keys(&mut editor, "i");
        assert_eq!(checked(&focus(&mut editor)), None);
        // An answer that arrives during Insert mode waits too.
        let _ = changed(&mut editor, ExternalChange::Changed(fingerprint(3)));
        assert!(editor.prompt().is_none());
        let _ = keys(&mut editor, "l");
        let effects = keys(&mut editor, "<Esc>");
        assert_eq!(text(&editor), "lone");
        assert_eq!(checked(&effects), Some(fingerprint(1)));
    }

    #[test]
    fn file_names_are_joined_without_dot_components() {
        assert_eq!(join_lexically(b"/a/b", b"./c//d/."), b"/a/b/c/d");
        assert_eq!(join_lexically(b"/", b"x"), b"/x");
        assert_eq!(join_lexically(b"/a", b"../x"), b"/a/../x");
        assert_eq!(join_lexically(b"/", b""), b"/");
    }

    #[test]
    fn a_range_writes_part_of_the_buffer_to_another_file() {
        let mut editor = open("one\ntwo\nthree");
        let effects = keys(&mut editor, ":2,3w part.txt<CR>");
        let request = write_request(&effects).expect("a write");
        assert_eq!(request.location, location("/test/part.txt"));
        assert_eq!(request.text.contents(), "two\nthree");
        let _ = answer_write(&mut editor, &request, written(10, true));
        assert_eq!(message(&editor), "\"/test/part.txt\" [New] 2L, 10B written");
    }

    #[test]
    fn a_range_to_the_own_file_needs_a_bang() {
        let mut editor = open("one\ntwo\nthree");
        let effects = keys(&mut editor, ":2,3w<CR>");
        assert!(write_request(&effects).is_none());
        assert_eq!(message(&editor), "E140: Use ! to write partial buffer");
        let effects = keys(&mut editor, ":2,3w!<CR>");
        let request = write_request(&effects).expect("a write");
        assert_eq!(request.text.contents(), "two\nthree");
    }

    #[test]
    fn update_writes_only_a_changed_buffer() {
        let mut editor = open("one");
        assert!(write_request(&keys(&mut editor, ":up<CR>")).is_none());
        assert!(write_request(&keys(&mut editor, "x:up<CR>")).is_some());
    }

    #[test]
    fn saveas_renames_the_buffer_and_keeps_the_old_name_as_alternate() {
        let mut editor = open("one");
        let effects = keys(&mut editor, ":sav new.txt<CR>");
        let request = write_request(&effects).expect("a write");
        assert_eq!(request.location, location("/test/new.txt"));
        assert_eq!(request.overwrite, Overwrite::Never);
        let name = editor.current_buffer().map(Buffer::display_name);
        assert_eq!(name.as_deref(), Some("/test/new.txt"));
        let alternate = editor
            .registers()
            .get(crate::core::registers::RegisterName::AlternateFile)
            .map(|v| v.text());
        assert_eq!(alternate.as_deref(), Some(PATH));
        assert_eq!(
            keys(&mut editor, ":sav<CR>").len(),
            0,
            "a file name is required"
        );
        assert_eq!(message(&editor), "E471: Argument required");
    }

    #[test]
    fn wall_writes_changed_buffers_one_after_another_and_xa_quits() {
        let mut editor = open("one");
        let effects = keys(&mut editor, "x:e other.txt<CR>");
        answer_load(&mut editor, &effects, "two", metadata());
        let effects = keys(&mut editor, "x:xa<CR>");
        let first = write_request(&effects).expect("a first write");
        assert_eq!(first.location, location("/test/other.txt"));
        let effects = answer_write(&mut editor, &first, written(3, false));
        let second = write_request(&effects).expect("a second write");
        assert_eq!(second.location, location(PATH));
        assert_eq!(editor.exit_status(), None);
        let _ = answer_write(&mut editor, &second, written(3, false));
        assert_eq!(editor.exit_status(), Some(ExitStatus::SUCCESS));
    }

    #[test]
    fn wall_stops_at_a_failed_write() {
        let mut editor = open("one");
        let effects = keys(&mut editor, "x:e other.txt<CR>");
        answer_load(&mut editor, &effects, "two", metadata());
        let effects = keys(&mut editor, "x:wqa<CR>");
        let first = write_request(&effects).expect("a write");
        let effects = answer_write(&mut editor, &first, Err(WriteFailure::Exists));
        assert!(write_request(&effects).is_none());
        assert_eq!(editor.exit_status(), None);
    }

    #[test]
    fn wall_names_the_first_buffer_without_a_name_and_writes_the_others() {
        // Finding L-1: E141 gave the place of the buffer in the buffer map, which reuses
        // the places of wiped-out buffers, rather than its number. Vim 9.1 writes the
        // buffers that have a name all the same, and does not quit.
        let mut editor = open("one");
        let _ = keys(
            &mut editor,
            ":enew<CR>iy<Esc>:bwipeout 1<CR>:enew<CR>ix<Esc>",
        );
        // Buffer 3 takes the place buffer 1 left, before buffer 2.
        let unnamed = editor.current_buffer().map(Buffer::number);
        assert_eq!(unnamed, Some(3));
        let effects = keys(&mut editor, ":e other.txt<CR>");
        answer_load(&mut editor, &effects, "two", metadata());
        let effects = keys(&mut editor, "x:wqa<CR>");
        assert_eq!(message(&editor), "E141: No file name for buffer 2");
        let request = write_request(&effects).expect("the named buffer is written");
        assert_eq!(request.location, location("/test/other.txt"));
        let _ = answer_write(&mut editor, &request, written(3, false));
        assert_eq!(editor.exit_status(), None);
    }

    #[test]
    fn edit_with_an_encoding_reads_with_it() {
        let mut editor = open("one");
        let _ = keys(&mut editor, ":e ++enc=klingon<CR>");
        assert_eq!(message(&editor), "E474: Invalid argument: ++enc=klingon");
        let effects = keys(&mut editor, ":e ++enc=cp1252<CR>");
        let buffer = editor.window().buffer();
        assert!(effects.contains(&Effect::LoadFile {
            buffer,
            location: location(PATH),
            binary: false,
            encoding: Some(Encoding::Named("windows-1252")),
        }));
    }

    #[test]
    fn write_with_an_encoding_writes_with_it_and_keeps_fileencoding() {
        let mut editor = open("one");
        let effects = keys(&mut editor, ":w ++enc=latin1 other.txt<CR>");
        let request = write_request(&effects).expect("a write");
        assert_eq!(request.format.encoding, Encoding::Latin1);
        let _ = answer_write(&mut editor, &request, written(4, false));
        let effects = keys(&mut editor, ":w ++enc=klingon<CR>");
        assert!(write_request(&effects).is_none());
        assert_eq!(message(&editor), "E474: Invalid argument: ++enc=klingon");
        let effects = keys(&mut editor, ":w!<CR>");
        let request = write_request(&effects).expect("a write");
        assert_eq!(request.format.encoding, Encoding::Utf8);
    }

    #[test]
    fn a_changed_fileformat_counts_as_a_change_and_is_written() {
        let mut editor = open("one");
        let _ = keys(&mut editor, ":set ff=dos<CR>");
        assert!(modified(&editor));
        let effects = keys(&mut editor, ":w<CR>");
        let request = write_request(&effects).expect("a write");
        assert_eq!(request.format.line_ending, LineEnding::Dos);
        let _ = answer_write(&mut editor, &request, written(5, false));
        assert!(!modified(&editor));
    }

    #[test]
    fn read_inserts_a_file_below_the_line() {
        let mut editor = open("one\ntwo");
        let effects = keys(&mut editor, ":1r more.txt<CR>");
        let reader = effects
            .iter()
            .find_map(|e| match e {
                Effect::LoadFile {
                    buffer, location, ..
                } if *location == super::tests::location("/test/more.txt") => Some(*buffer),
                _ => None,
            })
            .expect("the file is read");
        let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer: reader,
            result: Ok(LoadedFile {
                text: Text::from("  a\nb"),
                metadata: metadata(),
                bytes: 6,
            }),
        }));
        assert_eq!(text(&editor), "one\n  a\nb\ntwo");
        let cursor = editor.window().cursor();
        assert_eq!((cursor.line.get(), cursor.col.get()), (1, 2));
        assert_eq!(message(&editor), "\"/test/more.txt\" 2L, 6B");
        assert_eq!(editor.buffers().count(), 1, "the reader buffer is gone");
        let effects = keys(&mut editor, ":0r gone.txt<CR>");
        let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
            panic!("the file is read");
        };
        let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Err(LoadFailure {
                kind: LoadFailureKind::NotFound,
                detail: String::new(),
            }),
        }));
        assert_eq!(message(&editor), "E484: Can't open file /test/gone.txt");
    }

    #[test]
    fn a_file_read_after_the_buffer_changed_goes_below_a_line_that_is_still_there() {
        // Finding M-1: the lines were put below a line deleted meanwhile, and the change
        // marks and the cursor went past the end; a buffer made 'nomodifiable' was changed.
        let reader = |effects: &[Effect]| {
            effects
                .iter()
                .find_map(|e| match e {
                    Effect::LoadFile { buffer, .. } => Some(*buffer),
                    _ => None,
                })
                .expect("the file is read")
        };
        let answer = |editor: &mut Editor, buffer| {
            let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
                buffer,
                result: Ok(LoadedFile {
                    text: Text::from("a\nb"),
                    metadata: metadata(),
                    bytes: 4,
                }),
            }));
        };
        let mut editor = open("1\n2\n3\n4\n5");
        let buffer = reader(&keys(&mut editor, ":4r more.txt<CR>"));
        let _ = keys(&mut editor, "ggjdG");
        answer(&mut editor, buffer);
        assert_eq!(text(&editor), "1\na\nb");
        let cursor = editor.window().cursor();
        assert_eq!((cursor.line.get(), cursor.col.get()), (1, 0));
        let _ = keys(&mut editor, "`]");
        assert_eq!(editor.window().cursor().line.get(), 2);

        let mut editor = open("one");
        let buffer = reader(&keys(&mut editor, ":r more.txt<CR>"));
        let _ = keys(&mut editor, ":set nomodifiable<CR>");
        answer(&mut editor, buffer);
        assert_eq!(text(&editor), "one");
        assert_eq!(
            message(&editor),
            "E21: Cannot make changes, 'modifiable' is off"
        );
    }

    #[test]
    fn a_plus_command_is_refused_and_dot_slash_names_a_file_with_a_plus() {
        // Finding M-8: `+cmd` was dropped silently, and `:e +name` edited the current file.
        for command in [":e +10 other.txt<CR>", ":e +notes.txt<CR>", ":sp +/x a<CR>"] {
            let mut editor = open("one");
            let effects = keys(&mut editor, command);
            assert!(
                !effects.iter().any(|e| matches!(e, Effect::LoadFile { .. })),
                "{command}"
            );
            assert!(message(&editor).starts_with("vied: +"), "{command}");
            assert_eq!(editor.window_ids().len(), 1, "{command}");
        }
        let mut editor = open("one");
        let effects = keys(&mut editor, ":e ./+notes.txt<CR>");
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::LoadFile { location, .. } if *location == super::tests::location("/test/+notes.txt")
        )));
    }

    #[test]
    fn enew_edits_a_buffer_without_a_name() {
        let mut editor = open_with(nohidden(), "one", metadata());
        let _ = keys(&mut editor, "x:enew<CR>");
        assert_eq!(
            message(&editor),
            "E37: No write since last change (add ! to override)"
        );
        let _ = keys(&mut editor, ":enew!<CR>");
        assert!(
            editor
                .current_buffer()
                .is_some_and(|b| b.location().is_none())
        );
        assert_eq!(text(&editor), "");
    }
}
