//! Ex commands for files (`:help edit-files`, `:help write-quit`): `:w` with a range,
//! `:up`, `:sav`, `:wa`, `:wqa`, `:xa`, `:ene`, `:e ++enc`, `:r`, `:f`, and `:checkt`.
//!
//! `:r {file}` reads the file through a buffer of its own that is never shown, so that the
//! file service reads it as any other file, and copies the text in when it arrives.

use crate::core::buffer::{Buffer, BufferId, Encoding};
use crate::core::event::{Effect, LoadFailure, LoadedFile};
use crate::core::ex::ExError;
use crate::core::text::{ByteCol, ByteIdx, Edit, LineIdx, Position, Text};

use super::Editor;
use super::excmd::ExCall;
use super::files::{AfterWrite, WriteSpec};

/// A `:r` waiting for its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PendingRead {
    /// The buffer the file is read into, which is never shown.
    reader: BufferId,
    /// The buffer the text goes into.
    target: BufferId,
    /// The text goes below this line (1-based; 0 is above the first line).
    below: usize,
}

impl Editor {
    /// The encoding and `++bin` of a command's `++opt` arguments, with an error message for
    /// an encoding vied does not know.
    pub(super) fn read_options_of(
        &mut self,
        call: &ExCall,
    ) -> Result<(Option<Encoding>, Option<bool>), ()> {
        let options = &call.command.file_options;
        let encoding = match options.encoding.as_deref() {
            None => None,
            Some(name) => match Encoding::from_name(name) {
                Some(encoding) => Some(encoding),
                None => {
                    self.error(format!("E474: Invalid argument: ++enc={name}"));
                    return Err(());
                }
            },
        };
        Ok((encoding, options.binary))
    }

    /// `:e[dit] [++opt] [file]`.
    pub(super) fn ex_edit(&mut self, call: &ExCall) {
        let Ok(file) = self.ex_file_arg(call) else {
            return;
        };
        let Ok((encoding, binary)) = self.read_options_of(call) else {
            return;
        };
        self.edit_file(call.command.bang, file.as_deref(), encoding, binary);
    }

    /// `:[range]w[rite][!] [file]` (`:help :w`), and `:[range]w !{cmd}` (`:help :w_c`).
    /// `:w >>` is not supported yet.
    pub(super) fn ex_write_range(&mut self, call: &ExCall, then: AfterWrite) {
        if call.command.append {
            self.error("vied: appending with :w >> is not supported yet");
            return;
        }
        if call.command.filter {
            if then == AfterWrite::Nothing {
                self.ex_write_command(call);
            } else {
                self.error("vied: a shell command cannot follow :wq or :x");
            }
            return;
        }
        let Ok(file) = self.ex_file_arg(call) else {
            return;
        };
        let Ok((encoding, _)) = self.read_options_of(call) else {
            return;
        };
        self.write_buffer(&WriteSpec {
            buffer: self.window.buffer(),
            force: call.command.bang,
            file: file.as_deref(),
            lines: Some((call.first(), call.last())),
            then,
            rename: false,
            encoding,
        });
    }

    /// `:up[date]`: writes only if the buffer changed (`:help :update`).
    pub(super) fn ex_update(&mut self, call: &ExCall) {
        if self.current_buffer().is_some_and(Buffer::is_modified) {
            self.ex_write_range(call, AfterWrite::Nothing);
        }
    }

    /// `:sav[eas][!] {file}`: writes to `file`, which becomes the buffer's file; the old name
    /// becomes the alternate file (`:help :saveas`).
    pub(super) fn ex_saveas(&mut self, call: &ExCall) {
        let file = match self.ex_file_arg(call) {
            Ok(Some(file)) => file,
            Ok(None) => {
                self.ex_error(&ExError::ArgumentRequired);
                return;
            }
            Err(()) => return,
        };
        self.write_buffer(&WriteSpec {
            buffer: self.window.buffer(),
            force: call.command.bang,
            file: Some(&file),
            lines: None,
            then: AfterWrite::Nothing,
            rename: true,
            encoding: None,
        });
    }

    /// `:wa[ll]`, `:wqa[ll]`, and `:xa[ll]`.
    pub(super) fn ex_write_all(&mut self, call: &ExCall, quit: bool) {
        // E141: a changed buffer without a name cannot be written. As in Vim's do_wqall(),
        // the buffers with a name are written all the same, and vied does not quit. The
        // buffer named is the first in the buffer list, by its number (finding L-1): the
        // order of the buffer map is not that of the list.
        let unnamed = self
            .buffers
            .values()
            .filter(|b| b.is_modified() && b.location().is_none())
            .map(Buffer::number)
            .min();
        if let Some(number) = unnamed {
            self.error(format!("E141: No file name for buffer {number}"));
        }
        let then = if quit && unnamed.is_none() {
            AfterWrite::Quit {
                force: call.command.bang,
            }
        } else {
            AfterWrite::Nothing
        };
        self.write_all(call.command.bang, then);
    }

    /// `:ene[w][!]`: edits a new buffer without a name (`:help :enew`).
    pub(super) fn ex_enew(&mut self, call: &ExCall) {
        if !self.leave_tree_window() {
            return;
        }
        let current = self.window.buffer();
        let modified = self.current_buffer().is_some_and(Buffer::is_modified);
        let hidden = self.flag_option(crate::core::options::OptionId::Hidden);
        if modified && !hidden && !call.command.bang {
            self.error("E37: No write since last change (add ! to override)");
            return;
        }
        self.set_pcmark();
        let next = self.add_buffer(None, Some(current));
        let leave = if hidden || !call.command.bang {
            super::windows::Leave::Hide
        } else {
            super::windows::Leave::Unload
        };
        self.show_buffer(next, leave, super::buflist::ReturnColumn::FirstNonBlank);
        self.redraw = true;
    }

    /// `:[line]r[ead] [++opt] [file]`: reads a file below the line (`:help :read`).
    pub(super) fn ex_read(&mut self, call: &ExCall) {
        if call.command.filter {
            self.ex_read_command(call);
            return;
        }
        if !self.check_modifiable() {
            return;
        }
        let Ok(file) = self.ex_file_arg(call) else {
            return;
        };
        let Ok((encoding, binary)) = self.read_options_of(call) else {
            return;
        };
        let location = match file.as_deref() {
            Some(name) => match self.resolve_file(name) {
                Some(location) => location,
                None => return,
            },
            None => match self.current_buffer().and_then(|b| b.location().cloned()) {
                Some(location) => location,
                None => {
                    self.error("E32: No file name");
                    return;
                }
            },
        };
        let reader = self.buffers.insert_with_key(|id| {
            let mut buffer = Buffer::new(id, Some(location));
            // Only read from: not in the buffer list.
            buffer.set_listed(false);
            buffer
        });
        self.pending_reads.push(PendingRead {
            reader,
            target: self.window.buffer(),
            below: call.line2,
        });
        if encoding.is_some() || binary.is_some() {
            self.read_options = Some(super::files::ReadOptions {
                buffer: reader,
                encoding,
                binary,
            });
        }
        if let Some(effect) = self.start_load(reader) {
            self.effects.push(effect);
        }
    }

    /// Returns `true` if `buffer` reads a file for `:r`.
    pub(super) fn is_reader(&self, buffer: BufferId) -> bool {
        self.pending_reads.iter().any(|r| r.reader == buffer)
    }

    /// The file of a `:r` arrived, or could not be read: its text goes below the line, and
    /// the cursor to the first new line, as in Vim's `readfile()` outside Ex mode.
    pub(super) fn read_done(&mut self, reader: BufferId, result: Result<LoadedFile, LoadFailure>) {
        let Some(i) = self.pending_reads.iter().position(|r| r.reader == reader) else {
            return;
        };
        let read = self.pending_reads.remove(i);
        let name = self
            .buffers
            .remove(reader)
            .map(|b| b.display_name())
            .unwrap_or_default();
        let file = match result {
            Ok(file) => file,
            Err(_) => {
                self.error(format!("E484: Can't open file {name}"));
                return;
            }
        };
        if read.target != self.window.buffer() {
            // The window shows another buffer now; the text is not put where it was meant.
            return;
        }
        let lines = if file.bytes == 0 {
            0
        } else {
            file.text.len_lines()
        };
        if lines > 0 {
            // Keys are taken while the file is read: the buffer may have been made
            // 'nomodifiable', or lost the line, since `:r`.
            if !self.check_modifiable() {
                return;
            }
            let below = read.below.min(self.line_count());
            self.commit_undo();
            let Some(edit) = self
                .text()
                .and_then(|t| insert_text_below(t, below, &file.text))
            else {
                return;
            };
            if self.apply_edits(vec![edit]).is_none() {
                return;
            }
            self.commit_undo();
            let first = LineIdx::new(below);
            let last = LineIdx::new(below + lines - 1);
            let end_len = self.text().and_then(|t| t.line_len(last)).unwrap_or(0);
            self.set_change_marks(
                Position::new(first, ByteCol::ZERO),
                Position::new(last, ByteCol::new(end_len.saturating_sub(1))),
            );
            self.move_to_line(first, true);
        }
        self.info(format!("\"{name}\" {lines}L, {}B", file.bytes));
        self.redraw = true;
    }

    /// `:f[ile]` shows the file information; `:f[ile] {name}` renames the buffer, and the old
    /// name becomes the alternate file (`:help :file`).
    pub(super) fn ex_file(&mut self, call: &ExCall) {
        let Ok(file) = self.ex_file_arg(call) else {
            return;
        };
        if let Some(name) = file {
            let Some(location) = self.resolve_file(&name) else {
                return;
            };
            let buffer = self.window.buffer();
            if self.current_buffer().and_then(Buffer::location) != Some(&location) {
                if !self.free_name(buffer, &location) {
                    self.error("E95: Buffer with this name already exists");
                    return;
                }
                let old = self.current_buffer().map(Buffer::display_name);
                if let Some(buf) = self.buffers.get_mut(buffer) {
                    buf.rename(location.clone());
                }
                self.effects
                    .push(crate::core::event::Effect::UnwatchFile { buffer });
                // Until the file service says whether the new file is on the skip list, the
                // buffer's edits wait to be journaled (G26).
                self.effects
                    .push(crate::core::event::Effect::ClassifyFile { buffer, location });
                let current = self.current_buffer().map(Buffer::display_name);
                self.registers.set_file_names(current, old);
            }
        }
        self.file_info();
    }

    /// `:Config edit` edits the configuration file; `:Config reload` reads it again
    /// (design §17.3).
    pub(super) fn ex_config(&mut self, call: &ExCall) {
        match call.command.args.trim() {
            "edit" => self.config_edit(call.command.bang),
            "reload" => self.config_reload(),
            "" => self.ex_error(&ExError::ArgumentRequired),
            other => self.error(format!("vied: unknown :Config subcommand: {other}")),
        }
    }

    /// `:Config edit`: edits the configuration file.
    pub(super) fn config_edit(&mut self, force: bool) {
        let Some(path) = self.config_file.clone() else {
            self.error("vied: the configuration file is not known");
            return;
        };
        let name = String::from_utf8_lossy(path.as_bytes()).into_owned();
        self.edit_command(force, Some(&name));
    }

    /// `:Config reload`: reads the configuration file again and applies its options and
    /// mappings once it has been read.
    pub(super) fn config_reload(&mut self) {
        let Some(path) = self.config_file.clone() else {
            self.error("vied: the configuration file is not known");
            return;
        };
        self.effects.push(Effect::LoadConfig { path });
    }

    /// `:checkt[ime]`: checks the window's file for changes made by others.
    pub(super) fn ex_checktime(&mut self) {
        self.check_current_file();
    }
}

/// An edit that inserts `text` (whole lines) below line `below` (1-based; 0 is above the
/// first line).
fn insert_text_below(text: &Text, below: usize, inserted: &Text) -> Option<Edit> {
    let contents = inserted.contents();
    if below >= text.len_lines() {
        let mut block = String::from("\n");
        block.push_str(&contents);
        return Some(Edit::insert(ByteIdx::new(text.len_bytes()), block));
    }
    let mut block = contents;
    block.push('\n');
    let at = text.line_to_byte(LineIdx::new(below)).ok()?;
    Some(Edit::insert(at, block))
}
