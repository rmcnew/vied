//! Ex commands that list state or travel in time: `:marks`, `:delmarks`, `:registers`,
//! `:jumps`, `:changes`, `:messages`, `:version`, `:undo`, `:redo`, `:undolist`,
//! `:earlier`, and `:later`.
//!
//! Listings use Vim's column layout; their output goes to the output view (design §8.3).

use std::time::Duration;

use crate::core::buffer::Buffer;
use crate::core::ex::ExError;
use crate::core::location::EnvPath;
use crate::core::marks::Jump;
use crate::core::registers::{RegisterKind, RegisterName};
use crate::core::text::{LineIdx, Position};
use crate::core::undo::{TimeStep, UndoSeq};

use super::excmd::ExCall;
use super::{Editor, MessageKind};

impl Editor {
    /// The text `:marks` and `:jumps` show for a position: its line without leading blanks
    /// in the window's buffer, else the name of the other buffer (Vim's `mark_line()`).
    fn position_text(&self, buffer: crate::core::buffer::BufferId, pos: Position) -> String {
        if buffer != self.window.buffer() {
            return self
                .buffers
                .get(buffer)
                .map(Buffer::display_name)
                .unwrap_or_default();
        }
        self.text()
            .and_then(|t| t.line(pos.line))
            .map(|l| l.to_string().trim_start_matches([' ', '\t']).to_string())
            .unwrap_or_default()
    }

    /// `:marks [{marks}]` (`:help :marks`).
    pub(super) fn ex_marks(&mut self, call: &ExCall) {
        let wanted: Vec<char> = call.command.args.chars().filter(|c| *c != ' ').collect();
        let current = self.window.buffer();
        let Some(buf) = self.current_buffer() else {
            return;
        };
        let marks = buf.marks().clone();
        let mut entries: Vec<(char, crate::core::buffer::BufferId, Position)> = Vec::new();
        entries.push((
            '\'',
            current,
            self.pcmark
                .unwrap_or(Position::new(LineIdx::ZERO, Default::default())),
        ));
        for c in 'a'..='z' {
            if let Some(pos) = marks.get(c) {
                entries.push((c, current, pos));
            }
        }
        for (i, slot) in self.file_marks.iter().enumerate() {
            if let Some((buffer, pos)) = slot {
                entries.push((super::persisted::file_mark_name(i), *buffer, *pos));
            }
        }
        for (c, pos) in [
            ('"', marks.last_exit),
            ('[', marks.change_start),
            (']', marks.change_end),
            ('^', marks.last_insert),
            ('.', marks.last_change),
            ('<', marks.visual_start),
            ('>', marks.visual_end),
        ] {
            if let Some(pos) = pos {
                entries.push((c, current, pos));
            }
        }
        // Marks, jumps, and changes from the state file may lie past the end of their file,
        // at any line: the numbers shown saturate.
        let mut lines = vec!["mark line  col file/text".to_string()];
        for (c, buffer, pos) in entries {
            if !wanted.is_empty() && !wanted.contains(&c) {
                continue;
            }
            let text = self.position_text(buffer, pos);
            lines.push(format!(
                " {c} {:>6} {:>4} {text}",
                pos.line.get().saturating_add(1),
                pos.col.get()
            ));
        }
        if lines.len() == 1 {
            let arg = call.command.args.trim();
            self.error(format!("E283: No marks matching \"{arg}\""));
            return;
        }
        self.show_output(lines);
    }

    /// `:delm[arks] {marks}` and `:delm[arks]!` (`:help :delmarks`).
    pub(super) fn ex_delmarks(&mut self, call: &ExCall) {
        let arg = call.command.args.trim();
        if call.command.bang {
            if !arg.is_empty() {
                self.ex_error(&ExError::InvalidArgument);
                return;
            }
            if let Some(buf) = self.buffers.get_mut(self.window.buffer()) {
                for c in 'a'..='z' {
                    buf.marks_mut().remove(c);
                }
            }
            return;
        }
        if arg.is_empty() {
            self.ex_error(&ExError::ArgumentRequired);
            return;
        }
        let Some(names) = mark_names(arg) else {
            self.ex_error(&ExError::InvalidArgumentValue {
                arg: arg.to_string(),
            });
            return;
        };
        let current = self.window.buffer();
        for c in names {
            match c {
                'A'..='Z' | '0'..='9' => {
                    let i = super::persisted::file_mark_index(c).unwrap_or(0);
                    if let Some(slot) = self.file_marks.get_mut(i) {
                        *slot = None;
                    }
                    self.global_mark_deleted(c);
                }
                _ => {
                    let Some(buf) = self.buffers.get_mut(current) else {
                        continue;
                    };
                    let marks = buf.marks_mut();
                    match c {
                        'a'..='z' => marks.remove(c),
                        '"' => marks.last_exit = None,
                        '^' => marks.last_insert = None,
                        '.' => marks.last_change = None,
                        '[' => marks.change_start = None,
                        ']' => marks.change_end = None,
                        '<' => marks.visual_start = None,
                        '>' => marks.visual_end = None,
                        _ => {}
                    }
                }
            }
        }
    }

    /// `:reg[isters] [{regs}]` and `:di[splay]` (`:help :registers`).
    pub(super) fn ex_registers(&mut self, call: &ExCall) {
        let wanted: Vec<char> = call
            .command
            .args
            .chars()
            .filter(|c| *c != ' ')
            .map(|c| c.to_ascii_lowercase())
            .collect();
        let mut names = vec!['"'];
        names.extend('0'..='9');
        names.extend('a'..='z');
        names.extend(['-', '*', '+', '.', ':', '%', '#', '/']);
        let mut lines = vec!["Type Name Content".to_string()];
        for c in names {
            if !wanted.is_empty() && !wanted.contains(&c) {
                continue;
            }
            let Some(name) = RegisterName::from_char(c) else {
                continue;
            };
            let Some(value) = self.registers.get(name) else {
                continue;
            };
            let kind = match value.kind() {
                RegisterKind::Charwise => 'c',
                RegisterKind::Linewise => 'l',
                RegisterKind::Blockwise { .. } => 'b',
            };
            let mut content = value.lines().join("^J");
            if value.kind() == RegisterKind::Linewise {
                content.push_str("^J");
            }
            if content.is_empty() {
                continue;
            }
            lines.push(format!("  {kind}  \"{c}   {content}"));
        }
        self.show_output(lines);
    }

    /// `:ju[mps]` (`:help :jumps`).
    pub(super) fn ex_jumps(&mut self) {
        let list = self.window.jumps().clone();
        let index = list.index();
        let mut lines = vec![" jump line  col file/text".to_string()];
        for (i, Jump { buffer, pos }) in list.entries().iter().enumerate() {
            let text = self.position_text(*buffer, *pos);
            lines.push(format!(
                "{} {:>2} {:>5} {:>4} {text}",
                if i == index { '>' } else { ' ' },
                i.abs_diff(index),
                pos.line.get().saturating_add(1),
                pos.col.get()
            ));
        }
        if index >= list.entries().len() {
            lines.push(">".to_string());
        }
        self.show_output(lines);
    }

    /// `:changes` (`:help :changes`).
    pub(super) fn ex_changes(&mut self) {
        let Some(buf) = self.current_buffer() else {
            return;
        };
        let changes = buf.marks().changes().to_vec();
        let index = buf.marks().change_index().unwrap_or(changes.len());
        let current = self.window.buffer();
        let mut lines = vec!["change line  col text".to_string()];
        for (i, pos) in changes.iter().enumerate() {
            let text = self.position_text(current, *pos);
            lines.push(format!(
                "{} {:>3} {:>5} {:>4} {text}",
                if i == index { '>' } else { ' ' },
                i.abs_diff(index),
                pos.line.get().saturating_add(1),
                pos.col.get()
            ));
        }
        if index >= changes.len() {
            lines.push(">".to_string());
        }
        self.show_output(lines);
    }

    /// `:[count]mes[sages]` and `:mes[sages] clear` (`:help :messages`).
    pub(super) fn ex_messages(&mut self, call: &ExCall) {
        match call.command.args.trim() {
            "" => {}
            "clear" => {
                self.message_history.clear();
                return;
            }
            other => {
                self.ex_error(&ExError::InvalidArgumentValue {
                    arg: other.to_string(),
                });
                return;
            }
        }
        let keep = if call.addr_count > 0 {
            call.line2
        } else {
            usize::MAX
        };
        let lines: Vec<(MessageKind, String)> = self
            .message_history
            .latest(keep)
            .map(|(kind, text)| (kind, text.to_string()))
            .collect();
        if let Some(run) = self.global.as_mut() {
            // `:g` shows what its commands print together when it ends.
            run.output.extend(lines.into_iter().map(|(_, text)| text));
        } else if !lines.is_empty() {
            // Even a single message is listed in the output view, not shown as a new message;
            // errors keep their color.
            self.open_output(lines);
        }
    }

    /// `:ve[rsion]` (`:help :version`): the version, the build, the grammars built in, and
    /// the configuration file and state directory.
    pub(super) fn ex_version(&mut self) {
        // Contracts are `debug_assert!`s (the `override_debug` feature, design D34), so they
        // are checked exactly when debug assertions are.
        let build = if cfg!(debug_assertions) {
            "debug build, contracts checked"
        } else {
            "release build, contracts compiled out"
        };
        let mut languages: Vec<&str> = Vec::new();
        for grammar in crate::core::syntax::Grammar::ALL {
            let name = grammar.feature().trim_start_matches("lang-");
            if grammar.is_built_in() && !languages.contains(&name) {
                languages.push(name);
            }
        }
        let path_text = |path: Option<&EnvPath>, none: &str| {
            path.map_or_else(|| none.to_string(), EnvPath::to_string)
        };
        let platform = if self.about.platform.is_empty() {
            "unknown platform"
        } else {
            self.about.platform.as_str()
        };
        self.show_output(vec![
            format!("guru {} ({platform}, {build})", env!("CARGO_PKG_VERSION")),
            "A terminal text editor with Vim key bindings".to_string(),
            "License: GNU Affero General Public License v3.0".to_string(),
            format!(
                "Languages: {}",
                if languages.is_empty() {
                    "none".to_string()
                } else {
                    languages.join(" ")
                }
            ),
            format!(
                "Configuration file: {}",
                path_text(self.config_file.as_ref(), "none")
            ),
            format!(
                "State directory: {}",
                path_text(self.about.state_dir.as_ref(), "none (--clean)")
            ),
        ]);
    }

    /// `:u[ndo]` and `:u[ndo] {N}` (`:help :undo`): without a number one step back, with one
    /// the state after change N (0 is the original text).
    pub(super) fn ex_undo(&mut self, call: &ExCall) {
        if call.addr_count == 0 {
            self.undo(1);
            return;
        }
        let seq = u64::try_from(call.line2).unwrap_or(u64::MAX);
        self.undo_to(UndoSeq::new(seq));
    }

    /// `:undol[ist]` (`:help :undolist`).
    pub(super) fn ex_undolist(&mut self) {
        let Some(buf) = self.current_buffer() else {
            return;
        };
        let leaves = buf.undo_tree().leaves();
        if leaves.is_empty() {
            self.info("Nothing to undo");
            return;
        }
        let now = self.undo_clock();
        let mut lines = vec!["number changes  when               saved".to_string()];
        for leaf in leaves {
            let mut line = format!(
                "{:>6} {:>7}  {}",
                leaf.seq.get(),
                leaf.changes,
                time_ago(now.saturating_sub(leaf.time))
            );
            if leaf.save_nr != 0 {
                while line.len() < 33 {
                    line.push(' ');
                }
                line.push_str(&format!("  {:>3}", leaf.save_nr));
            }
            lines.push(line);
        }
        self.show_output(lines);
    }

    /// `:earlier` and `:later` with `{N}`, `{N}s`, `{N}m`, `{N}h`, `{N}d`, or `{N}f`
    /// (`:help :earlier`).
    pub(super) fn ex_time_travel(&mut self, call: &ExCall, back: bool) {
        let arg = call.command.args.trim();
        let Some(step) = time_step(arg) else {
            self.ex_error(&ExError::InvalidArgumentValue {
                arg: arg.to_string(),
            });
            return;
        };
        self.undo_time(step, back);
    }
}

/// The mark names of a `:delmarks` argument: letters, ranges such as `a-d`, and `"^.[]<>`.
/// Returns `None` for anything else.
fn mark_names(arg: &str) -> Option<Vec<char>> {
    let chars: Vec<char> = arg.chars().collect();
    let mut names = Vec::new();
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        if c == ' ' {
            i += 1;
            continue;
        }
        if c.is_ascii_alphanumeric() {
            if chars.get(i + 1) == Some(&'-')
                && let Some(&to) = chars.get(i + 2)
            {
                let same_kind = (c.is_ascii_lowercase() && to.is_ascii_lowercase())
                    || (c.is_ascii_uppercase() && to.is_ascii_uppercase())
                    || (c.is_ascii_digit() && to.is_ascii_digit());
                if !same_kind || to < c {
                    return None;
                }
                names.extend(c..=to);
                i += 3;
                continue;
            }
            names.push(c);
        } else if "\"^.[]<>".contains(c) {
            names.push(c);
        } else {
            return None;
        }
        i += 1;
    }
    Some(names)
}

/// Parses the argument of `:earlier` and `:later`: a count (1 if empty), optionally followed
/// by `s`, `m`, `h`, `d`, or `f`.
fn time_step(arg: &str) -> Option<TimeStep> {
    let digits_end = arg.find(|c: char| !c.is_ascii_digit()).unwrap_or(arg.len());
    let (digits, unit) = arg.split_at(digits_end);
    let n: u64 = if digits.is_empty() {
        1
    } else {
        digits.parse().ok()?
    };
    let seconds = |factor: u64| TimeStep::Time(Duration::from_secs(n.saturating_mul(factor)));
    Some(match unit {
        "" => TimeStep::Changes(n),
        "s" => seconds(1),
        "m" => seconds(60),
        "h" => seconds(3600),
        "d" => seconds(86_400),
        "f" => TimeStep::Writes(n),
        _ => return None,
    })
}

/// How long ago something happened, as `:undolist` shows it. Vim shows the clock time for
/// times over 100 seconds ago; the editor core has only its own clock, so longer times are
/// shown in minutes, hours, or days.
fn time_ago(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    let (n, unit) = match secs {
        0..100 => (secs, "second"),
        100..7200 => (secs / 60, "minute"),
        7200..172_800 => (secs / 3600, "hour"),
        _ => (secs / 86_400, "day"),
    };
    let plural = if n == 1 { "" } else { "s" };
    format!("{n} {unit}{plural} ago")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delmarks_arguments_take_letters_ranges_and_special_marks() {
        assert_eq!(mark_names("a-c x"), Some(vec!['a', 'b', 'c', 'x']));
        assert_eq!(mark_names("\"^."), Some(vec!['"', '^', '.']));
        assert_eq!(mark_names("c-a"), None);
        assert_eq!(mark_names("a-C"), None);
        assert_eq!(mark_names("!"), None);
    }

    #[test]
    fn time_steps_parse_counts_and_units() {
        assert_eq!(time_step(""), Some(TimeStep::Changes(1)));
        assert_eq!(time_step("3"), Some(TimeStep::Changes(3)));
        assert_eq!(
            time_step("10s"),
            Some(TimeStep::Time(Duration::from_secs(10)))
        );
        assert_eq!(
            time_step("2m"),
            Some(TimeStep::Time(Duration::from_secs(120)))
        );
        assert_eq!(time_step("1f"), Some(TimeStep::Writes(1)));
        assert_eq!(time_step("x"), None);
    }

    #[test]
    fn version_shows_the_build_languages_and_directories() {
        use crate::core::editor::tests::{editor_with_config, printed};
        use crate::core::editor::{About, EditorConfig};
        let config = EditorConfig {
            config_file: Some(EnvPath::new("/home/u/.config/guru/config.toml").expect("path")),
            about: About {
                platform: "linux x86_64".to_string(),
                state_dir: Some(EnvPath::new("/home/u/.local/state/guru").expect("path")),
            },
            ..EditorConfig::default()
        };
        let (mut editor, _) = editor_with_config("", config);
        let lines = printed(&mut editor, "version");
        let build = if cfg!(debug_assertions) {
            "debug build, contracts checked"
        } else {
            "release build, contracts compiled out"
        };
        assert_eq!(
            lines.first().map(String::as_str),
            Some(format!("guru {} (linux x86_64, {build})", env!("CARGO_PKG_VERSION")).as_str())
        );
        assert!(lines.contains(&"Configuration file: /home/u/.config/guru/config.toml".into()));
        assert!(lines.contains(&"State directory: /home/u/.local/state/guru".into()));
        let languages = lines
            .iter()
            .find_map(|line| line.strip_prefix("Languages: "))
            .expect("languages");
        if cfg!(feature = "lang-rust") {
            assert!(
                languages.split(' ').any(|name| name == "rust"),
                "{languages}"
            );
        }
        // Each language once, though Markdown and TypeScript have two grammars each.
        let names: Vec<&str> = languages.split(' ').collect();
        let mut unique = names.clone();
        unique.dedup();
        assert_eq!(names, unique);

        let (mut editor, _) = editor_with_config("", EditorConfig::default());
        let lines = printed(&mut editor, "version");
        assert!(lines.contains(&"State directory: none (--clean)".into()));
    }

    #[test]
    fn times_are_shown_in_seconds_then_larger_units() {
        assert_eq!(time_ago(Duration::from_secs(1)), "1 second ago");
        assert_eq!(time_ago(Duration::from_secs(99)), "99 seconds ago");
        assert_eq!(time_ago(Duration::from_secs(600)), "10 minutes ago");
    }
}
