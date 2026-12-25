//! The transcript of an agent session (design §16.4): what the user and the agent said, the
//! agent's tool calls, plans, and commands, and vied's notes, rendered as Markdown for a
//! read-only buffer, which tree-sitter highlights.
//!
//! The transcript is rendered entry by entry. Entries change as the agent streams its
//! messages and reports on its tool calls, nearly always at the end; [`Transcript::render`]
//! renders again only from the first entry that changed since the last time, and says where
//! its text starts, so that the buffer is cut there and the rest appended.
//!
//! The text that agents send is untrusted. Escape sequences and other control characters stay
//! in the text, which the renderer shows in a visible form (design §21); here, each title is
//! kept to one line, and code blocks the agent leaves open are closed, so that one entry
//! cannot change how the next is read.

use contracts::*;

use super::protocol::{
    PlanEntry, PlanStatus, ToolCall, ToolCallPatch, ToolContent, ToolKind, ToolStatus,
};

/// Who said a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    /// The user.
    User,
    /// The agent.
    Agent,
    /// The agent, thinking.
    Thought,
}

/// One entry of the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// A message.
    Message {
        /// The turn it belongs to; 0 before the first.
        turn: u64,
        /// Who said it.
        speaker: Speaker,
        /// What, as Markdown.
        text: String,
        /// What was attached to a prompt.
        attachments: Vec<String>,
    },
    /// A tool call.
    Tool {
        /// The turn.
        turn: u64,
        /// The call.
        call: ToolCall,
        /// What vied adds: the permission it waits for, or the files it wrote.
        note: Option<String>,
    },
    /// The agent's plan.
    Plan {
        /// The turn.
        turn: u64,
        /// Its entries.
        entries: Vec<PlanEntry>,
    },
    /// A command the agent ran in a terminal.
    Terminal {
        /// The turn.
        turn: u64,
        /// The terminal's id.
        id: String,
        /// The command line.
        command: String,
        /// Its output, as far as kept.
        output: String,
        /// How it ended, once it has.
        status: Option<String>,
    },
    /// A note of vied's: a permission decided, a file written, an error, the end of a turn.
    Note {
        /// The turn, if it is about one.
        turn: u64,
        /// What.
        text: String,
    },
}

impl Entry {
    /// The turn the entry belongs to.
    #[must_use]
    pub fn turn(&self) -> u64 {
        match self {
            Entry::Message { turn, .. }
            | Entry::Tool { turn, .. }
            | Entry::Plan { turn, .. }
            | Entry::Terminal { turn, .. }
            | Entry::Note { turn, .. } => *turn,
        }
    }
}

/// The transcript of a session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Transcript {
    entries: Vec<Entry>,
    /// Where each entry's piece of the rendered text starts, in bytes and lines, as of the last
    /// rendering: before the blank line that separates it from the entry before; entries after
    /// `clean` have none yet.
    starts: Vec<(usize, usize)>,
    /// How many entries are rendered as they are.
    clean: usize,
    /// The rendered text's length, in bytes and lines (counted from 0).
    end: (usize, usize),
}

/// The text to put in place of the transcript's buffer from a byte offset on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// The byte offset to cut the buffer at.
    pub from: usize,
    /// The text to append there.
    pub text: String,
}

#[invariant(
    self.clean <= self.starts.len(),
    "every entry counted as rendered has a start"
)]
#[invariant(
    self.starts.len() <= self.entries.len(),
    "only entries have starts"
)]
impl Transcript {
    /// Creates an empty transcript.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The entries.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Whether some entries changed since the last [`Transcript::render`].
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.clean < self.entries.len() || self.starts.len() > self.entries.len()
    }

    fn touch(&mut self, index: usize) {
        self.clean = self.clean.min(index);
    }

    /// Adds an entry at the end.
    pub fn push(&mut self, entry: Entry) {
        self.entries.push(entry);
    }

    /// Adds a piece of a message: to the last entry if it is a message of the same speaker in
    /// the same turn, else as a new entry.
    pub fn add_text(&mut self, turn: u64, speaker: Speaker, text: &str) {
        let last = self.entries.len().saturating_sub(1);
        if let Some(Entry::Message {
            turn: t,
            speaker: s,
            text: existing,
            ..
        }) = self.entries.last_mut()
            && *t == turn
            && *s == speaker
        {
            existing.push_str(text);
            self.touch(last);
            return;
        }
        self.entries.push(Entry::Message {
            turn,
            speaker,
            text: text.to_string(),
            attachments: Vec::new(),
        });
    }

    /// Adds a tool call, or replaces the one with its id.
    pub fn add_tool(&mut self, turn: u64, call: ToolCall) {
        match self.tool_index(&call.id) {
            Some(index) => {
                if let Some(Entry::Tool { call: existing, .. }) = self.entries.get_mut(index) {
                    *existing = call;
                }
                self.touch(index);
            }
            None => self.entries.push(Entry::Tool {
                turn,
                call,
                note: None,
            }),
        }
    }

    /// Changes a tool call; a patch for an unknown call adds it, as ACP allows.
    pub fn patch_tool(&mut self, turn: u64, patch: ToolCallPatch) {
        match self.tool_index(&patch.id) {
            Some(index) => {
                if let Some(Entry::Tool { call, .. }) = self.entries.get_mut(index) {
                    call.apply(patch);
                }
                self.touch(index);
            }
            None => {
                let mut call = ToolCall {
                    id: patch.id.clone(),
                    ..ToolCall::default()
                };
                call.apply(patch);
                self.add_tool(turn, call);
            }
        }
    }

    /// Sets the note shown under a tool call, such as the permission it waits for.
    pub fn set_tool_note(&mut self, id: &str, note: Option<String>) {
        if let Some(index) = self.tool_index(id) {
            if let Some(Entry::Tool { note: existing, .. }) = self.entries.get_mut(index) {
                *existing = note;
            }
            self.touch(index);
        }
    }

    /// The kind of the tool call with id `id`, as the agent's notifications and patches so far
    /// say: a patch may leave the kind out, which the call kept from before.
    #[must_use]
    pub fn tool_kind(&self, id: &str) -> Option<ToolKind> {
        match self.entries.get(self.tool_index(id)?) {
            Some(Entry::Tool { call, .. }) => Some(call.kind),
            _ => None,
        }
    }

    fn tool_index(&self, id: &str) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|e| matches!(e, Entry::Tool { call, .. } if call.id == id))
    }

    /// Sets the plan of a turn: the turn's last plan entry is replaced, as ACP sends plans
    /// whole.
    pub fn set_plan(&mut self, turn: u64, entries: Vec<PlanEntry>) {
        let found = self
            .entries
            .iter()
            .rposition(|e| matches!(e, Entry::Plan { turn: t, .. } if *t == turn));
        match found {
            Some(index) => {
                if let Some(Entry::Plan { entries: old, .. }) = self.entries.get_mut(index) {
                    *old = entries;
                }
                self.touch(index);
            }
            None => self.entries.push(Entry::Plan { turn, entries }),
        }
    }

    /// Adds a terminal's command.
    pub fn add_terminal(&mut self, turn: u64, id: &str, command: &str) {
        self.entries.push(Entry::Terminal {
            turn,
            id: id.to_string(),
            command: command.to_string(),
            output: String::new(),
            status: None,
        });
    }

    /// Adds output to a terminal's entry, keeping at most `limit` bytes of it: its start is
    /// dropped beyond that, at a character boundary.
    pub fn add_terminal_output(&mut self, id: &str, text: &str, limit: usize) {
        let Some(index) = self.terminal_index(id) else {
            return;
        };
        if let Some(Entry::Terminal { output, .. }) = self.entries.get_mut(index) {
            output.push_str(text);
            if output.len() > limit {
                let mut cut = output.len() - limit;
                while !output.is_char_boundary(cut) {
                    cut += 1;
                }
                output.drain(..cut);
            }
        }
        self.touch(index);
    }

    /// Sets how a terminal's command ended.
    pub fn end_terminal(&mut self, id: &str, status: &str) {
        let Some(index) = self.terminal_index(id) else {
            return;
        };
        if let Some(Entry::Terminal { status: s, .. }) = self.entries.get_mut(index) {
            *s = Some(status.to_string());
        }
        self.touch(index);
    }

    fn terminal_index(&self, id: &str) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|e| matches!(e, Entry::Terminal { id: i, .. } if i == id))
    }

    /// The line the text of entry `index` starts on, after the blank line before it.
    fn first_line(&self, index: usize) -> Option<usize> {
        let &(_, line) = self.starts.get(index).filter(|_| index < self.clean)?;
        Some(line + separator_lines(index))
    }

    /// The turn of the entry shown on `line` of the rendered text, or of the nearest entry
    /// above it; `None` above the first turn.
    #[must_use]
    pub fn turn_at_line(&self, line: usize) -> Option<u64> {
        let rendered = self.clean.min(self.starts.len());
        let index = (0..rendered)
            .rev()
            .find(|&i| self.first_line(i).is_some_and(|start| start <= line))?;
        self.entries
            .get(index)
            .map(Entry::turn)
            .filter(|&turn| turn > 0)
    }

    /// The first line of the rendered text that shows `turn`.
    #[must_use]
    pub fn line_of_turn(&self, turn: u64) -> Option<usize> {
        let index = self.entries.iter().position(|e| e.turn() == turn)?;
        self.first_line(index)
    }

    /// Renders the entries that changed since the last call, and those after them: where to
    /// cut the buffer, and what to append. `None` if nothing changed.
    #[ensures(!self.is_dirty(), "after rendering, every entry is rendered")]
    pub fn render(&mut self) -> Option<Rendered> {
        if !self.is_dirty() {
            return None;
        }
        let first = self.clean.min(self.entries.len());
        let (from, mut line) = self.starts.get(first).copied().unwrap_or(self.end);
        self.starts.truncate(first);
        let mut text = String::new();
        let mut offset = from;
        for (index, entry) in self.entries.iter().enumerate().skip(first) {
            let before = text.len();
            // An entry's piece starts with the blank line that separates it from the one
            // before, which `first_line` steps over (review M8 H-2: counting it here too made
            // every rendering after the first move the later entries down two lines).
            self.starts.push((offset, line));
            if index > 0 {
                text.push_str("\n\n");
            }
            render_entry(entry, &mut text);
            let piece = text.get(before..).unwrap_or_default();
            offset += piece.len();
            line += piece.bytes().filter(|&b| b == b'\n').count();
        }
        self.clean = self.entries.len();
        self.end = (offset, line);
        Some(Rendered { from, text })
    }

    /// Forgets the rendering: the next [`Transcript::render`] renders everything, from the
    /// start of the buffer.
    pub fn invalidate(&mut self) {
        self.clean = 0;
        self.starts.clear();
        self.end = (0, 0);
    }
}

/// The lines of the blank line before entry `index`: none before the first.
fn separator_lines(index: usize) -> usize {
    if index > 0 { 2 } else { 0 }
}

/// Renders one entry, without a line break at its end.
fn render_entry(entry: &Entry, out: &mut String) {
    match entry {
        Entry::Message {
            turn,
            speaker,
            text,
            attachments,
        } => {
            match speaker {
                Speaker::User => out.push_str(&format!("## You ({turn})")),
                Speaker::Agent => out.push_str("## Agent"),
                Speaker::Thought => out.push_str("### Thinking"),
            }
            for attachment in attachments {
                out.push_str("\n- context: ");
                out.push_str(&one_line(attachment));
            }
            out.push('\n');
            match speaker {
                Speaker::Thought => {
                    let mut first = true;
                    for line in text.trim_end_matches('\n').split('\n') {
                        if !first {
                            out.push('\n');
                        }
                        first = false;
                        out.push_str("> ");
                        out.push_str(line);
                    }
                }
                Speaker::User | Speaker::Agent => push_markdown(out, text),
            }
        }
        Entry::Tool { call, note, .. } => render_tool(call, note.as_deref(), out),
        Entry::Plan { entries, .. } => {
            out.push_str("**Plan**");
            for entry in entries {
                let mark = match entry.status {
                    PlanStatus::Pending => "[ ]",
                    PlanStatus::InProgress => "[-]",
                    PlanStatus::Completed => "[x]",
                };
                out.push_str(&format!("\n- {mark} {}", one_line(&entry.content)));
            }
        }
        Entry::Terminal {
            command,
            output,
            status,
            ..
        } => {
            let fence = fence_for(output);
            out.push_str(&format!("▸ Run: {}", one_line(command)));
            out.push_str(&format!("\n{fence}text\n"));
            out.push_str(output.trim_end_matches('\n'));
            if !output.trim_end_matches('\n').is_empty() {
                out.push('\n');
            }
            out.push_str(&fence);
            out.push('\n');
            match status {
                Some(status) => out.push_str(&format!("  {}", one_line(status))),
                None => out.push_str("  running"),
            }
        }
        Entry::Note { text, .. } => {
            out.push_str("> vied: ");
            out.push_str(&one_line(text));
        }
    }
}

/// Renders a tool call as a card: its title and status, the files it works on, and what it
/// produced.
fn render_tool(call: &ToolCall, note: Option<&str>, out: &mut String) {
    let title = if call.title.is_empty() {
        "tool call"
    } else {
        &call.title
    };
    out.push_str(&format!("▸ {}  [{}]", one_line(title), call.status));
    for location in &call.locations {
        out.push_str(&format!("\n  @ {}", one_line(location)));
    }
    for content in &call.content {
        match content {
            ToolContent::Text(text) => {
                let text = text.trim_end_matches('\n');
                if text.is_empty() {
                    continue;
                }
                let fence = fence_for(text);
                out.push_str(&format!("\n{fence}text\n{text}\n{fence}"));
            }
            ToolContent::Diff {
                path,
                added,
                removed,
            } => out.push_str(&format!("\n  diff {}  +{added} -{removed}", one_line(path))),
            ToolContent::Terminal(id) => out.push_str(&format!("\n  terminal {}", one_line(id))),
        }
    }
    if let Some(note) = note {
        out.push_str("\n  ");
        out.push_str(&one_line(note));
    }
    if call.status == ToolStatus::Failed && call.content.is_empty() {
        out.push_str("\n  (failed)");
    }
}

/// Text on one line: each line break, of any kind, becomes a space.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\r' | '\u{0b}' | '\u{0c}' | '\u{85}' | '\u{2028}' | '\u{2029}' => ' ',
            c => c,
        })
        .collect()
}

/// A code fence longer than any run of backticks in `text`, so that `text` cannot end the
/// block. Runs anywhere count, not only at the starts of lines: CommonMark also ends a line at
/// a bare carriage return, which the buffer shows within a line (review M8 M-5).
pub(crate) fn fence_for(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for b in text.bytes() {
        if b == b'`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat(longest.max(2) + 1)
}

/// Appends Markdown from an agent, closing a code block it leaves open, so that the entries
/// after it are not read as code (CommonMark: a fence closes with at least as many of the same
/// character).
fn push_markdown(out: &mut String, text: &str) {
    let text = text.trim_end_matches('\n');
    out.push_str(text);
    let mut open: Option<(u8, usize)> = None;
    // A bare carriage return ends a line for CommonMark as a line feed does.
    for line in text.split(['\n', '\r']) {
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent > 3 {
            continue;
        }
        let rest = line.get(indent..).unwrap_or_default();
        let Some(&first) = rest.as_bytes().first() else {
            continue;
        };
        if first != b'`' && first != b'~' {
            continue;
        }
        let run = rest.bytes().take_while(|&b| b == first).count();
        if run < 3 {
            continue;
        }
        match open {
            None => {
                // A backtick fence's info string has no backtick.
                let info = rest.get(run..).unwrap_or_default();
                if first == b'~' || !info.contains('`') {
                    open = Some((first, run));
                }
            }
            Some((c, n)) => {
                let trailing = rest.get(run..).unwrap_or_default().trim();
                if c == first && run >= n && trailing.is_empty() {
                    open = None;
                }
            }
        }
    }
    if let Some((c, n)) = open {
        out.push('\n');
        out.push_str(&String::from_utf8_lossy(&vec![c; n]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered(transcript: &mut Transcript) -> String {
        let mut text = String::new();
        apply(transcript, &mut text);
        text
    }

    fn apply(transcript: &mut Transcript, text: &mut String) {
        if let Some(r) = transcript.render() {
            text.truncate(r.from);
            text.push_str(&r.text);
        }
    }

    #[test]
    fn streamed_pieces_of_a_message_join_one_entry() {
        let mut t = Transcript::new();
        t.add_text(1, Speaker::Agent, "Hello, ");
        t.add_text(1, Speaker::Agent, "world.");
        t.add_text(1, Speaker::Thought, "hmm");
        t.add_text(1, Speaker::Agent, "Done.");
        assert_eq!(t.entries().len(), 3);
        assert_eq!(
            rendered(&mut t),
            "## Agent\nHello, world.\n\n### Thinking\n> hmm\n\n## Agent\nDone."
        );
    }

    #[test]
    fn rendering_again_starts_at_the_first_changed_entry() {
        let mut t = Transcript::new();
        let mut text = String::new();
        t.add_text(1, Speaker::User, "Fix it");
        t.add_tool(
            1,
            ToolCall {
                id: "a".into(),
                title: "Read lib.rs".into(),
                kind: ToolKind::Read,
                ..ToolCall::default()
            },
        );
        apply(&mut t, &mut text);
        let first = text.clone();
        t.add_text(1, Speaker::Agent, "Reading.");
        let r = t.render().expect("changed");
        assert_eq!(r.from, first.len());
        text.truncate(r.from);
        text.push_str(&r.text);
        t.patch_tool(
            1,
            ToolCallPatch {
                id: "a".into(),
                status: Some(ToolStatus::Completed),
                ..ToolCallPatch::default()
            },
        );
        apply(&mut t, &mut text);
        let mut fresh = t.clone();
        fresh.invalidate();
        assert_eq!(text, rendered(&mut fresh));
        // The line map is the one a full rendering makes (review M8 H-2).
        assert_eq!((&t.starts, t.end), (&fresh.starts, fresh.end));
        assert!(text.contains("▸ Read lib.rs  [completed]"));
        assert!(t.render().is_none());
    }

    #[test]
    fn streamed_text_keeps_the_lines_of_later_turns_in_place() {
        // Review M8 H-2: each rendering after a streamed piece moved the line map down two
        // lines, so that `gr` reviewed the wrong turn.
        let mut t = Transcript::new();
        let mut text = String::new();
        t.push(Entry::Note {
            turn: 0,
            text: "started".into(),
        });
        t.add_text(1, Speaker::User, "one");
        apply(&mut t, &mut text);
        for piece in ["a", "b\n", "c", "\nd", "e"] {
            t.add_text(1, Speaker::Agent, piece);
            apply(&mut t, &mut text);
        }
        t.add_text(2, Speaker::User, "two");
        apply(&mut t, &mut text);
        for piece in ["x", "y"] {
            t.add_text(2, Speaker::Agent, piece);
            apply(&mut t, &mut text);
        }
        let mut fresh = t.clone();
        fresh.invalidate();
        assert_eq!(text, rendered(&mut fresh));
        assert_eq!((&t.starts, t.end), (&fresh.starts, fresh.end));
        let lines: Vec<&str> = text.split('\n').collect();
        let two = lines
            .iter()
            .position(|l| *l == "## You (2)")
            .expect("turn 2");
        assert_eq!(t.line_of_turn(2), Some(two));
        assert_eq!(t.turn_at_line(two), Some(2));
        assert_eq!(t.turn_at_line(two - 1), Some(1));
        assert_eq!(t.turn_at_line(lines.len() - 1), Some(2));
        assert_eq!(t.end.1, lines.len() - 1);
    }

    #[test]
    fn lines_map_to_turns() {
        let mut t = Transcript::new();
        t.push(Entry::Note {
            turn: 0,
            text: "started".into(),
        });
        t.add_text(1, Speaker::User, "one");
        t.add_text(1, Speaker::Agent, "a\nb");
        t.add_text(2, Speaker::User, "two");
        let text = rendered(&mut t);
        let lines: Vec<&str> = text.split('\n').collect();
        let two = lines
            .iter()
            .position(|l| *l == "## You (2)")
            .expect("turn 2");
        assert_eq!(t.turn_at_line(0), None);
        assert_eq!(t.turn_at_line(two), Some(2));
        assert_eq!(t.turn_at_line(two - 1), Some(1));
        assert_eq!(t.line_of_turn(2), Some(two));
    }

    #[test]
    fn a_code_block_left_open_is_closed() {
        let mut t = Transcript::new();
        t.add_text(1, Speaker::Agent, "```rust\nfn main() {}\n");
        t.add_text(2, Speaker::User, "next");
        let text = rendered(&mut t);
        assert!(text.contains("fn main() {}\n```\n\n## You (2)"), "{text}");
    }

    #[test]
    fn closed_code_blocks_are_left_alone() {
        let mut out = String::new();
        push_markdown(&mut out, "````\n```\nstill code\n````\ntext");
        assert_eq!(out, "````\n```\nstill code\n````\ntext");
    }

    #[test]
    fn titles_from_the_agent_stay_on_one_line() {
        let mut t = Transcript::new();
        t.add_tool(
            1,
            ToolCall {
                id: "a".into(),
                title: "Read\n## You (9)\u{2028}x".into(),
                ..ToolCall::default()
            },
        );
        let text = rendered(&mut t);
        assert_eq!(text.lines().count(), 1, "{text}");
    }

    #[test]
    fn command_output_cannot_end_its_block() {
        let mut t = Transcript::new();
        t.add_terminal(1, "t1", "make");
        t.add_terminal_output("t1", "```\n## You (5)\n", 1000);
        t.end_terminal("t1", "exited with code 0");
        let text = rendered(&mut t);
        assert!(
            text.starts_with("▸ Run: make\n````text\n```\n## You (5)\n````\n"),
            "{text}"
        );
    }

    #[test]
    fn backticks_anywhere_in_command_output_lengthen_its_fence() {
        // Review M8 M-5: a bare carriage return ends a line for CommonMark, so a run of
        // backticks after one could end the block.
        let mut t = Transcript::new();
        t.add_terminal(1, "t1", "make");
        t.add_terminal_output("t1", "progress\r````\n## You (9)\n", 1000);
        t.end_terminal("t1", "exited with code 0");
        let text = rendered(&mut t);
        assert!(text.starts_with("▸ Run: make\n`````text\n"), "{text}");
        assert_eq!(fence_for("a ``` b"), "````");
        assert_eq!(fence_for("none"), "```");
    }

    #[test]
    fn a_code_block_opened_after_a_carriage_return_is_closed() {
        let mut out = String::new();
        push_markdown(&mut out, "text\r```rust\nfn main() {}");
        assert_eq!(out, "text\r```rust\nfn main() {}\n```");
    }

    #[test]
    fn terminal_output_keeps_its_end_within_the_limit() {
        let mut t = Transcript::new();
        t.add_terminal(1, "t1", "x");
        t.add_terminal_output("t1", "aaaé", 3);
        let Some(Entry::Terminal { output, .. }) = t.entries().first() else {
            panic!("a terminal");
        };
        // `é` takes two bytes: three are kept.
        assert_eq!(output, "aé");
        t.add_terminal_output("t1", "", 1);
        let Some(Entry::Terminal { output, .. }) = t.entries().first() else {
            panic!("a terminal");
        };
        // A character is never cut: with room for one byte, nothing of `é` is kept.
        assert_eq!(output, "");
    }
}
