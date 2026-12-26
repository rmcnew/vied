//! `:s`, `:&`, `:~`, `&`, and `g&` (`:help :substitute`, `:help :s_flags`, design §7.5,
//! D41).
//!
//! A substitution follows Vim's `do_sub()`: which pattern and replacement it uses, its flags
//! (`& g c e i I n p # l r` and 'gdefault'), the range and count, the messages, the marks
//! `'[` and `']`, and where the cursor ends. Its pattern is a Perl regular expression, and its
//! replacement uses the syntax of fancy-regex's default `Expander`, passed on as typed but for
//! `\\`, which is one `\` as in Perl (AGENTS.md §10.1):
//!
//! | Purpose | guru (fancy-regex) | Perl |
//! |---------|--------------------|------|
//! | Numbered group | `$1`, `${1}` | `$1`, `${1}` |
//! | Numbered group followed by a letter or `_` | `${1}x` only (`$1x` means a group named `1x`) | `${1}x` or `$1x` |
//! | Numbered group followed by a digit | `${1}0` only (`$10` means group `10`) | `${1}0` only (`$10` means group `10`) |
//! | Named group | `$name`, `${name}` | `$+{name}` |
//! | Whole match | `$0`, `${0}` | `$&` |
//! | Literal `$` | `$$` | `\$` |
//! | Literal `\` | `\\` | `\\` |
//! | The delimiter | `\` before it (`\/`) | `\` before it (`\/`) |
//! | Other backslash escapes (`\n`, `\t`) | none: `\` is copied literally | interpreted |
//! | Numbered reference (other than `$0`) when the pattern has named groups | error (use the name; `$0` is still allowed) | allowed |
//! | Reference to a nonexistent group | error | empty string |
//!
//! [`Replacement::new`] rejects the error rows and the Perl forms before anything changes.
//!
//! [`plan_substitution`] finds the matches in the buffer's search text and expands the
//! replacement for each; the replacements are then applied as one transaction, which is one
//! undo step. With the `c` flag the same matches are asked about one at a time; each one
//! accepted is applied at once, so that the screen shows the text so far, and together they
//! form one undo step.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::core::buffer::{BufferId, Revision};
use crate::core::edit::{Count, Scroll};
use crate::core::ex::substitute::{PatternSource, SubstituteArgs, parse_substitute};
use crate::core::ex::{CommandId, ExError};
use crate::core::keymap::{Key, KeyInput};
use crate::core::options::OptionId;
use crate::core::search::{
    CaseRule, Pattern, Replacement, ScanMemo, SubstitutePlan, SubstituteScope, Substitution,
    plan_substitution,
};
use crate::core::text::{ByteCol, ByteIdx, Edit, LineIdx, Position};

use super::cmdhistory::HistoryKind;
use super::excmd::ExCall;
use super::{END_OF_LINE, Editor};

/// The flags of the last substitution, which `&` keeps (Vim's `subflags`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SubFlags {
    /// `g`: every match on a line, not only the first.
    all: bool,
    /// `c`: ask about each match.
    confirm: bool,
    /// `n`: count the matches without changing anything.
    count_only: bool,
    /// Without `e`: a pattern that matches nothing is an error.
    report_error: bool,
    /// `p`, `#`, `l`: show the last line substituted.
    print: bool,
    /// `#`: with its number.
    number: bool,
    /// `l`: as `:list` shows it.
    list: bool,
    /// `i` (`Some(true)`) or `I` (`Some(false)`), which override 'ignorecase'.
    ignore_case: Option<bool>,
}

impl Default for SubFlags {
    fn default() -> Self {
        Self {
            all: false,
            confirm: false,
            count_only: false,
            report_error: true,
            print: false,
            number: false,
            list: false,
            ignore_case: None,
        }
    }
}

/// Which remembered pattern an empty pattern stands for (Vim's `RE_SUBST`, `RE_SEARCH`,
/// and `RE_LAST`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Remembered {
    Substitute,
    Search,
    Last,
}

/// The result of the last search of a substitution, kept while its buffer does not change,
/// so that the next substitution with the same pattern does not search the same text again
/// (D41): `:g/pat/s/a/b/`, or a macro that runs `:s` line by line.
#[derive(Debug, Clone)]
pub(super) struct MemoEntry {
    buffer: BufferId,
    revision: Revision,
    pattern: Arc<Pattern>,
    memo: ScanMemo,
}

/// The substitutions of a command, and of all those `:g` runs, for the message that reports
/// them (Vim's `sub_nsubs` and `sub_nlines`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct SubTotals {
    pub(super) subs: usize,
    pub(super) lines: usize,
    pub(super) interrupted: bool,
}

/// A substitution that asks about each match (`:s///c`).
#[derive(Debug, Clone)]
pub(super) struct Confirm {
    buffer: BufferId,
    /// The revision of the buffer after the last substitution made here: any other change
    /// ends the questions, because the positions of the matches would be wrong.
    revision: Revision,
    /// The matches not asked about yet, at their positions when the substitution started;
    /// the first is the one being asked about.
    pending: VecDeque<Substitution>,
    /// The bytes the substitutions made so far added (or removed, when negative), all
    /// before the pending matches.
    delta: isize,
    /// The lines they added (or removed).
    line_shift: isize,
    line1: usize,
    line2: usize,
    /// The replacement as typed, for the question.
    replacement: String,
    flags: SubFlags,
    /// The substitution repeated a previous one with the cursor at the end of a line.
    endcolumn: bool,
    subs: usize,
    lines: usize,
    /// The line whose search found the last match substituted, as the substitution started.
    counted: Option<LineIdx>,
    /// The line of the last substitution, in the text as it is now.
    last_line: Option<LineIdx>,
    /// The rest of the command line, run once the questions end.
    pub(super) then: Option<String>,
}

/// How a substitution ended, for its messages and the cursor.
struct Outcome {
    subs: usize,
    lines: usize,
    interrupted: bool,
    line1: usize,
    /// The last line of the range after the substitutions (Vim's adjusted `line2`).
    line2: usize,
    /// The line of the last substitution.
    last_line: Option<LineIdx>,
    /// The cursor stays where the questions left it.
    asked: bool,
    endcolumn: bool,
}

impl Editor {
    // ---------------------------------------------------------------------------------------
    // Commands.
    // ---------------------------------------------------------------------------------------

    /// `:s`, `:&`, and `:~`.
    pub(super) fn ex_substitute(&mut self, call: &ExCall) {
        let id = call.id();
        let args = match parse_substitute(&call.command.args, id == Some(CommandId::Substitute)) {
            Ok(args) => args,
            Err(error) => {
                self.ex_error(&error);
                return;
            }
        };
        let remembered = if id == Some(CommandId::SubstituteRepeatLastPattern) {
            Remembered::Last
        } else {
            Remembered::Substitute
        };
        self.substitute(call.line1.max(1), call.line2.max(1), args, remembered);
    }

    /// `&`: `:s` on the cursor line, or with a count on that many lines, as Vim runs it: as
    /// keys that were not typed (`:help &`).
    pub(super) fn substitute_repeat(&mut self, count: Option<Count>) {
        let line = match count.map(Count::get) {
            None | Some(1) => "s".to_string(),
            Some(n) => format!(".,.+{}s", n - 1),
        };
        let typed = std::mem::replace(&mut self.key_typed, false);
        self.run_ex(&line);
        self.key_typed = typed;
    }

    /// `g&`: `:%s//~/&`, the last substitution with its flags on every line, with the last
    /// pattern used (`:help g&`).
    pub(super) fn substitute_all(&mut self) {
        let replacement = self.search.last_replacement.clone().unwrap_or_default();
        let args = SubstituteArgs {
            new: Some((PatternSource::Typed(String::new()), replacement)),
            keep_flags: true,
            flags: String::new(),
            count: None,
        };
        self.substitute(1, self.line_count(), args, Remembered::Last);
    }

    /// Runs a substitution on lines `line1` to `line2` (1-based).
    fn substitute(
        &mut self,
        line1: usize,
        line2: usize,
        args: SubstituteArgs,
        remembered: Remembered,
    ) {
        let mut remembered = remembered;
        let mut typed = None;
        let endcolumn;
        let SubstituteArgs {
            new,
            keep_flags,
            flags,
            count,
        } = args;
        if let Some((PatternSource::Typed(pattern), replacement)) = &new
            && pattern == "\\n"
            && replacement.is_empty()
            && !keep_flags
            && count.is_none()
            && matches!(flags.as_str(), "" | "g" | "l" | "p" | "#")
        {
            self.search.last_replacement = Some(String::new());
            self.substitute_join(line1, line2, &flags);
            return;
        }
        let replacement_text = match new {
            Some((source, replacement)) => {
                match source {
                    PatternSource::Typed(pattern) => {
                        remembered = Remembered::Last;
                        if !pattern.is_empty() {
                            typed = Some(pattern);
                        }
                    }
                    PatternSource::LastSearch => remembered = Remembered::Search,
                    PatternSource::LastSubstitute => remembered = Remembered::Substitute,
                }
                self.search.last_replacement = Some(replacement.clone());
                endcolumn = false;
                replacement
            }
            None => {
                let Some(replacement) = self.search.last_replacement.clone() else {
                    self.ex_error(&ExError::NoPreviousPattern);
                    return;
                };
                // Vi: repeating with `:s` keeps the cursor at the end of the line after `$`.
                endcolumn = self.window.curswant() == END_OF_LINE;
                replacement
            }
        };
        let flags = self.substitute_flags(keep_flags, &flags, &mut remembered);
        let last = self.line_count();
        let (line1, line2) = match count {
            Some(n) => (line2, line2.saturating_add(n - 1).min(last)),
            None => (line1, line2.min(last)),
        };
        if !flags.count_only && !self.check_modifiable() {
            return;
        }
        // A typed pattern goes into the search history (Vim's search_regcomp()).
        if let Some(pattern) = typed.as_deref().filter(|p| !p.is_empty()) {
            self.add_history(HistoryKind::Search, pattern, None);
        }
        let (pattern_text, no_smartcase) = match typed {
            Some(pattern) => (pattern, false),
            None => match self.remembered_pattern(remembered) {
                Some(found) => found,
                None => {
                    self.ex_error(&ExError::NoPreviousPattern);
                    return;
                }
            },
        };
        self.use_substitute_pattern(&pattern_text, no_smartcase, false);
        let rule = match flags.ignore_case {
            Some(ignore_case) => CaseRule {
                ignore_case,
                smart_case: false,
            },
            None => self.case_rule(no_smartcase),
        };
        let pattern = match self.search.patterns.get(&pattern_text, rule) {
            Ok(pattern) => pattern,
            Err(error) => {
                self.ex_error(&ExError::from(error));
                return;
            }
        };
        let replacement = if flags.count_only {
            None
        } else {
            match Replacement::new(&replacement_text, &pattern) {
                Ok(replacement) => Some(replacement),
                Err(error) => {
                    self.ex_error(&ExError::from(error));
                    return;
                }
            }
        };
        let scope = SubstituteScope {
            first: LineIdx::new(line1 - 1),
            last: LineIdx::new(line2 - 1),
            all: flags.all,
            lookahead: self.search.lookahead,
        };
        let plan = match self.plan_substitution(&pattern, replacement.as_ref(), &scope) {
            Ok(plan) => plan,
            Err(error) => {
                self.ex_error(&error);
                return;
            }
        };
        if self.global.is_none() {
            self.search.totals = SubTotals::default();
        }
        if plan.substitutions.is_empty() {
            self.search.totals.interrupted |= plan.interrupted;
            self.substitute_found_nothing(false, flags.report_error, &pattern_text);
            return;
        }
        // At the first match, Vim remembers the cursor as the previous context mark.
        self.set_pcmark();
        if flags.confirm {
            self.start_confirm(plan, line1, line2, replacement_text, flags, endcolumn);
            return;
        }
        let subs = plan.substitutions.len();
        let mut outcome = Outcome {
            subs,
            lines: plan.lines,
            interrupted: plan.interrupted,
            line1,
            line2,
            last_line: plan.last_line,
            asked: false,
            endcolumn,
        };
        if flags.count_only {
            // `:s///n` leaves the cursor on its line (Vim restores it, then goes to the
            // first non-blank).
            outcome.last_line = Some(self.window.cursor().line);
        } else {
            let before = self.line_count();
            let edits: Vec<Edit> = plan
                .substitutions
                .into_iter()
                .map(|s| {
                    Edit::new(
                        ByteIdx::new(s.range.start)..ByteIdx::new(s.range.end),
                        s.text,
                    )
                })
                .collect();
            if self.apply_edits(edits).is_none() {
                return;
            }
            outcome.line2 = shifted(line2, self.line_count(), before);
        }
        self.finish_substitute(&outcome, flags);
    }

    /// `:s/\n//`, which Vim runs as `:j!` on the lines of the range and the line after it
    /// (Vim's do_sub() shortcut): the cursor ends where the last line was joined.
    fn substitute_join(&mut self, line1: usize, line2: usize, flag: &str) {
        let last = self.line_count();
        let line2 = line2.min(last);
        let mut count = line2.saturating_sub(line1) + 1;
        if line2 < last {
            count += 1;
        }
        let first = LineIdx::new(line1 - 1);
        self.put_cursor_on_line(first, false);
        if count > 1 {
            if !self.check_modifiable() {
                return;
            }
            if self.global.is_none() {
                self.search.totals = SubTotals::default();
            }
            if !self.join_lines(first, count, false) {
                return;
            }
            self.search.totals.subs += count - 1;
            self.search.totals.lines += 1;
            if self.global.is_none() {
                self.substitute_message(false);
            }
            if matches!(flag, "l" | "p" | "#") {
                let line = first.get() + 1;
                self.print_lines(line, line, flag == "#", flag == "l");
            }
        }
        self.use_substitute_pattern("\\n", false, false);
        self.scroll_to_cursor();
    }

    /// Works out the flags of a substitution: those of the last one with `&`, otherwise the
    /// defaults, changed by the flags typed (`:help :s_flags`).
    fn substitute_flags(
        &mut self,
        keep_flags: bool,
        typed: &str,
        remembered: &mut Remembered,
    ) -> SubFlags {
        let mut flags = if keep_flags {
            self.search.sub_flags
        } else {
            SubFlags {
                all: self.flag_option(OptionId::GDefault),
                ..SubFlags::default()
            }
        };
        for c in typed.chars() {
            match c {
                'g' => flags.all = !flags.all,
                'c' => flags.confirm = !flags.confirm,
                'n' => flags.count_only = true,
                'e' => flags.report_error = !flags.report_error,
                'r' => *remembered = Remembered::Last,
                'p' => flags.print = true,
                '#' => {
                    flags.print = true;
                    flags.number = true;
                }
                'l' => {
                    flags.print = true;
                    flags.list = true;
                }
                'i' => flags.ignore_case = Some(true),
                'I' => flags.ignore_case = Some(false),
                _ => {}
            }
        }
        if flags.count_only {
            flags.confirm = false;
        }
        self.search.sub_flags = flags;
        flags
    }

    /// Returns a remembered pattern, with whether 'smartcase' is ignored for it.
    fn remembered_pattern(&self, remembered: Remembered) -> Option<(String, bool)> {
        match remembered {
            Remembered::Substitute => self.search.last_substitute.clone().map(|p| (p, false)),
            Remembered::Search => self.search.search_pattern.clone(),
            Remembered::Last => self
                .search
                .last
                .as_ref()
                .map(|l| (l.pattern.clone(), l.no_smartcase)),
        }
    }

    /// Finds what a substitution replaces in the window's buffer, reusing the result of the
    /// last search where the text and the pattern are the same.
    fn plan_substitution(
        &mut self,
        pattern: &Arc<Pattern>,
        replacement: Option<&Replacement>,
        scope: &SubstituteScope,
    ) -> Result<SubstitutePlan, ExError> {
        let id = self.window.buffer();
        let flag = self.interrupt.clone();
        let interrupted = move || {
            flag.as_ref()
                .is_some_and(|f| f.swap(false, Ordering::SeqCst))
        };
        let Some(buf) = self.buffers.get(id) else {
            return Ok(SubstitutePlan::default());
        };
        let revision = buf.revision();
        let rope = buf.text();
        // From the first line of the range, which the gap of the search text cache is usually
        // before: `:g` and macros make their changes in order (D41).
        let base = if pattern.info().searches_from_line() {
            rope.line_to_byte(scope.first).map_or(0, ByteIdx::get)
        } else {
            0
        };
        let text = self.search.texts.get_from(id, revision, rope, base);
        let mut memo = self
            .search
            .scan_memo
            .take()
            .filter(|m| {
                m.buffer == id && m.revision == revision && Arc::ptr_eq(&m.pattern, pattern)
            })
            .map(|m| m.memo);
        let plan = plan_substitution(
            text,
            rope,
            pattern,
            replacement,
            scope,
            &mut memo,
            &interrupted,
        );
        self.search.scan_memo = memo.map(|memo| MemoEntry {
            buffer: id,
            revision,
            pattern: Arc::clone(pattern),
            memo,
        });
        Ok(plan?)
    }

    /// Ends a substitution that made no substitution: an interrupt, an answer of `n` to
    /// every question, or a pattern that matched nothing (E486 unless the `e` flag is given).
    /// Inside `:g`, nothing is said.
    fn substitute_found_nothing(&mut self, got_match: bool, report_error: bool, pattern: &str) {
        if self.global.is_some() {
            return;
        }
        if self.search.totals.interrupted {
            self.error("Interrupted");
        } else if got_match {
            self.clear_message();
        } else if report_error {
            self.ex_error(&ExError::PatternNotFound {
                pattern: pattern.to_owned(),
            });
        }
    }

    /// Sets the marks, the cursor, and the message after substitutions were made (Vim's
    /// `do_sub()` after its loop).
    fn finish_substitute(&mut self, outcome: &Outcome, flags: SubFlags) {
        let totals = &mut self.search.totals;
        totals.subs += outcome.subs;
        totals.lines += outcome.lines;
        totals.interrupted |= outcome.interrupted;
        if outcome.subs == 0 {
            self.substitute_found_nothing(true, flags.report_error, "");
            return;
        }
        let last = self.line_count();
        let line1 = LineIdx::new(outcome.line1.clamp(1, last) - 1);
        let line2 = LineIdx::new(outcome.line2.clamp(1, last) - 1);
        self.set_change_marks(
            Position::new(line1, ByteCol::ZERO),
            Position::new(line2, ByteCol::ZERO),
        );
        let target = outcome
            .last_line
            .unwrap_or(self.window.cursor().line)
            .min(LineIdx::new(last - 1));
        if let Some(run) = self.global.as_mut() {
            // `:g` puts the cursor on the first non-blank when it ends.
            run.need_beginline = true;
            self.window
                .set_cursor_keep_curswant(Position::new(target, ByteCol::ZERO));
        } else {
            if !outcome.asked {
                if outcome.endcolumn {
                    let col = self.text().and_then(|t| t.line_len(target)).unwrap_or(0);
                    self.window
                        .set_cursor(Position::new(target, ByteCol::new(col)), END_OF_LINE);
                    self.clamp_cursor();
                } else {
                    self.put_cursor_on_line(target, true);
                }
            }
            if !self.substitute_message(flags.count_only) && outcome.asked {
                self.clear_message();
            }
        }
        if flags.print {
            let line = self.window.cursor().line.get() + 1;
            self.print_lines(line, line, flags.number, flags.list);
        }
        self.scroll_to_cursor();
    }

    /// Reports the substitutions made, as Vim's `do_sub_msg()` does: when there are more than
    /// 'report' and the command was typed or changed more than one line, or when only
    /// counting. Returns `true` if something was said.
    pub(super) fn substitute_message(&mut self, count_only: bool) -> bool {
        let SubTotals {
            subs,
            lines,
            interrupted,
        } = self.search.totals;
        let report = self.number_option(OptionId::Report);
        if (subs > report && (self.key_typed || lines > 1 || report == 0)) || count_only {
            let prefix = if interrupted { "(Interrupted) " } else { "" };
            let noun = match (count_only, subs == 1) {
                (true, true) => "match",
                (true, false) => "matches",
                (false, true) => "substitution",
                (false, false) => "substitutions",
            };
            let line_noun = if lines == 1 { "line" } else { "lines" };
            self.info(format!("{prefix}{subs} {noun} on {lines} {line_noun}"));
            return true;
        }
        if interrupted {
            self.error("Interrupted");
            return true;
        }
        false
    }

    // ---------------------------------------------------------------------------------------
    // Confirm mode (`:help :s_c`).
    // ---------------------------------------------------------------------------------------

    /// Returns the question a substitution with the `c` flag asks while it waits for an
    /// answer.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use std::sync::Arc;
    /// use guru::core::clock::ManualClock;
    /// use guru::core::editor::{Editor, EditorConfig};
    /// use guru::core::event::{Event, TerminalEvent};
    /// use guru::core::keymap::{NotationContext, parse_keys};
    ///
    /// let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
    /// for key in parse_keys("ione<Esc>:s/o/0/c<CR>", NotationContext::default())? {
    ///     editor.handle(Event::Terminal(TerminalEvent::Key(key)));
    /// }
    /// assert_eq!(editor.substitute_question().as_deref(), Some("replace with 0 (y/n/a/q/l/^E/^Y)?"));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn substitute_question(&self) -> Option<String> {
        self.confirm
            .as_ref()
            .map(|c| format!("replace with {} (y/n/a/q/l/^E/^Y)?", c.replacement))
    }

    fn start_confirm(
        &mut self,
        plan: SubstitutePlan,
        line1: usize,
        line2: usize,
        replacement: String,
        flags: SubFlags,
        endcolumn: bool,
    ) {
        let buffer = self.window.buffer();
        let Some(revision) = self.buffers.get(buffer).map(|b| b.revision()) else {
            return;
        };
        self.confirm = Some(Box::new(Confirm {
            buffer,
            revision,
            pending: plan.substitutions.into(),
            delta: 0,
            line_shift: 0,
            line1,
            line2,
            replacement,
            flags,
            endcolumn,
            subs: 0,
            lines: 0,
            counted: None,
            last_line: None,
            then: None,
        }));
        self.ask_next_match();
    }

    /// Shows the match to ask about, or ends the questions when none is left.
    fn ask_next_match(&mut self) {
        let Some(confirm) = self.confirm.as_ref() else {
            return;
        };
        let current = self.buffers.get(confirm.buffer).map(|b| b.revision());
        if confirm.buffer != self.window.buffer() || current != Some(confirm.revision) {
            // Something else changed the text: the positions no longer hold.
            self.end_confirm(true);
            return;
        }
        let Some(next) = confirm.pending.front() else {
            self.end_confirm(true);
            return;
        };
        let start = shift(next.range.start, confirm.delta);
        let end = shift(next.range.end, confirm.delta);
        let positions = self.text().and_then(|text| {
            let start = text.byte_to_position(ByteIdx::new(start)).ok()?;
            let end = text.byte_to_position(ByteIdx::new(end)).ok()?;
            Some((start, end))
        });
        let Some((start, end)) = positions else {
            self.end_confirm(true);
            return;
        };
        self.search.preview = Some((start, end));
        self.window.set_cursor_keep_curswant(start);
        // A match at the end of a line or inside a character is shown by its highlight; the
        // cursor goes to a character, as Normal mode requires.
        self.clamp_cursor();
        self.scroll_to_cursor();
        self.redraw = true;
    }

    /// Handles a key while a substitution asks about a match. Keys other than the answers are
    /// ignored, as in Vim.
    pub(super) fn confirm_key(&mut self, key: KeyInput) {
        if key == KeyInput::ctrl('e') {
            self.scroll(Scroll::LinesDown, None);
            return;
        }
        if key == KeyInput::ctrl('y') {
            self.scroll(Scroll::LinesUp, None);
            return;
        }
        if key == KeyInput::ctrl('c') || (key.code() == Key::Esc && key.modifiers().is_empty()) {
            // A typed `CTRL-C` interrupts, as Vim's `got_int` does.
            let interrupted = key == KeyInput::ctrl('c') && self.key_typed;
            self.finish_confirm(true, interrupted);
            return;
        }
        match key.plain_char() {
            Some('y') => {
                self.confirm_substitute(1);
                self.ask_next_match();
            }
            Some('l') => {
                self.confirm_substitute(1);
                self.end_confirm(true);
            }
            Some('n') => {
                if let Some(confirm) = self.confirm.as_mut() {
                    confirm.pending.pop_front();
                }
                self.ask_next_match();
            }
            Some('a') => {
                self.confirm_substitute(usize::MAX);
                self.end_confirm(false);
            }
            Some('q') => self.end_confirm(true),
            _ => {}
        }
    }

    /// Makes the first `count` pending substitutions as one change.
    fn confirm_substitute(&mut self, count: usize) {
        let Some(mut confirm) = self.confirm.take() else {
            return;
        };
        let take = count.min(confirm.pending.len());
        let mut edits = Vec::with_capacity(take);
        let base = confirm.delta;
        let mut delta = base;
        let mut last_start = None;
        for s in confirm.pending.drain(..take) {
            let start = shift(s.range.start, base);
            let end = shift(s.range.end, base);
            // Where this substitution starts once the ones before it in this change are made.
            last_start = Some(shift(s.range.start, delta));
            delta += signed(s.text.len()) - signed(s.range.len());
            if confirm.counted != Some(s.line) {
                confirm.lines += 1;
                confirm.counted = Some(s.line);
            }
            confirm.subs += 1;
            edits.push(Edit::new(ByteIdx::new(start)..ByteIdx::new(end), s.text));
        }
        let before = self.line_count();
        if self.apply_edits(edits).is_none() {
            // The buffer could not be changed: stop asking.
            confirm.pending.clear();
            self.confirm = Some(confirm);
            return;
        }
        confirm.line_shift += signed(self.line_count()) - signed(before);
        confirm.delta = delta;
        if let Some(buf) = self.buffers.get(confirm.buffer) {
            confirm.revision = buf.revision();
            confirm.last_line = last_start
                .and_then(|start| buf.text().byte_to_line(ByteIdx::new(start)).ok())
                .or(confirm.last_line);
        }
        self.confirm = Some(confirm);
    }

    /// Ends the questions: reports what was substituted, then runs the rest of the command
    /// line and lets the commands that waited go on (see `global`). `asked` is `false` after
    /// `a`, which leaves the cursor as a substitution without questions does.
    fn end_confirm(&mut self, asked: bool) {
        self.finish_confirm(asked, false);
    }

    /// Ends the questions as [`Editor::end_confirm`] does; when `interrupted`, the rest of
    /// the command line does not run, and the `:g`, `:normal`, and `:cdo` that ran the
    /// command end, as after Vim's `got_int`.
    fn finish_confirm(&mut self, asked: bool, interrupted: bool) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        self.search.preview = None;
        self.redraw = true;
        let line2 = usize::try_from(signed(confirm.line2) + confirm.line_shift).unwrap_or(1);
        let outcome = Outcome {
            subs: confirm.subs,
            lines: confirm.lines,
            interrupted: false,
            line1: confirm.line1,
            line2,
            last_line: confirm.last_line,
            asked,
            endcolumn: confirm.endcolumn,
        };
        self.finish_substitute(&outcome, confirm.flags);
        self.clamp_cursor();
        if interrupted {
            self.interrupt_frames();
            return;
        }
        if let Some(then) = confirm.then
            && !self.failed
        {
            self.run_ex(&then);
        }
        self.resume_commands();
    }
}

/// Returns `offset` moved by `delta` bytes.
fn shift(offset: usize, delta: isize) -> usize {
    offset.saturating_add_signed(delta)
}

fn signed(n: usize) -> isize {
    isize::try_from(n).unwrap_or(isize::MAX)
}

/// Returns `line` moved by the change of the line count from `before` to `after`.
fn shifted(line: usize, after: usize, before: usize) -> usize {
    usize::try_from(signed(line) + signed(after) - signed(before)).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::super::tests::{editor_with, keys};
    use super::*;
    use crate::core::editor::EditorConfig;

    fn contents(editor: &Editor) -> String {
        editor
            .current_buffer()
            .map(|b| b.text().contents())
            .unwrap_or_default()
    }

    fn message(editor: &Editor) -> Option<String> {
        super::super::tests::shown_message(editor)
    }

    fn cursor(editor: &Editor) -> (usize, usize) {
        let pos = editor.window().cursor();
        (pos.line.get(), pos.col.get())
    }

    fn editor_from(text: &str, config: EditorConfig) -> Editor {
        super::super::tests::editor_with_config(text, config).0
    }

    #[test]
    fn a_backslash_before_a_literal_dollar_can_be_written() {
        // Finding M-3: nothing wrote `\$`. As in Perl, `\\` is a backslash and `\$` is
        // refused, for Perl reads it as a literal `$`.
        let (mut editor, _) = editor_with("cost $5 or $6", 40, 10);
        let _ = keys(&mut editor, r":s/\$/\\$$/g<CR>");
        assert_eq!(contents(&editor), r"cost \$5 or \$6");
        for refused in [r":s/o/\$/<CR>", r":s/o/\$$/<CR>"] {
            let _ = keys(&mut editor, refused);
            assert!(
                message(&editor).is_some_and(|m| m.contains("$$")),
                "{refused}: {:?}",
                message(&editor)
            );
            assert_eq!(contents(&editor), r"cost \$5 or \$6");
        }
    }

    #[test]
    fn a_backslash_can_end_the_replacement_before_the_delimiter() {
        // Finding M-3: `\\` before the delimiter put two backslashes in, and `\#` escapes
        // the delimiter, so nothing put one there. In Perl, `s#/#\\#g` gives `a\b\c`.
        let (mut editor, _) = editor_with("a/b/c", 40, 10);
        let _ = keys(&mut editor, r":s#/#\\#g<CR>");
        assert_eq!(contents(&editor), r"a\b\c");
        let _ = keys(&mut editor, r":s#\\#\##<CR>");
        assert_eq!(contents(&editor), r"a#b\c");
        let _ = keys(&mut editor, r":s/\\/x\\\/y/<CR>");
        assert_eq!(contents(&editor), r"a#bx\/yc");
    }

    // Confirm mode (`:help :s_c`).

    #[test]
    fn confirm_asks_about_each_match_and_shows_it() {
        let (mut editor, _) = editor_with("a1 a2\na3", 40, 10);
        let _ = keys(&mut editor, ":%s/a/b/gc<CR>");
        assert_eq!(
            editor.substitute_question().as_deref(),
            Some("replace with b (y/n/a/q/l/^E/^Y)?")
        );
        let first = editor.search_preview().expect("the match is shown");
        assert_eq!((first.0.col.get(), first.1.col.get()), (0, 1));
        let _ = keys(&mut editor, "y");
        assert_eq!(contents(&editor), "b1 a2\na3");
        let second = editor.search_preview().expect("the next match is shown");
        assert_eq!(second.0.col.get(), 3);
        assert_eq!(cursor(&editor), (0, 3));
        let _ = keys(&mut editor, "n");
        let third = editor.search_preview().expect("the match on the next line");
        assert_eq!(third.0.line.get(), 1);
        let _ = keys(&mut editor, "y");
        assert_eq!(contents(&editor), "b1 a2\nb3");
        assert_eq!(editor.substitute_question(), None);
        assert_eq!(editor.search_preview(), None);
        // The cursor stays on the last match asked about.
        assert_eq!(cursor(&editor), (1, 0));
    }

    #[test]
    fn confirm_keeps_the_cursor_on_a_character_for_end_of_line_and_mid_character_matches() {
        // Regression (review C-1): a zero-width match at the end of a line, or one inside a
        // character, put the Normal-mode cursor past the end or inside the character.
        let (mut editor, _) = editor_with("abc\nde", 40, 10);
        let _ = keys(&mut editor, ":%s/$/x/c<CR>");
        assert!(editor.cursor_is_valid());
        assert_eq!(cursor(&editor), (0, 2));
        let shown = editor.search_preview().expect("the match is shown");
        assert_eq!((shown.0.col.get(), shown.1.col.get()), (3, 3));
        let _ = keys(&mut editor, "y");
        assert!(editor.cursor_is_valid());
        assert_eq!(cursor(&editor), (1, 1));
        let _ = keys(&mut editor, "y");
        assert_eq!(contents(&editor), "abcx\ndex");
        assert!(editor.cursor_is_valid());

        let (mut editor, _) = editor_with("e\u{301}x", 40, 10);
        let _ = keys(&mut editor, r":s/\p{Mn}//c<CR>");
        assert!(editor.cursor_is_valid());
        assert_eq!(cursor(&editor), (0, 0));
        let _ = keys(&mut editor, "y");
        assert_eq!(contents(&editor), "ex");
        assert!(editor.cursor_is_valid());
    }

    #[test]
    fn confirm_substitutions_are_one_undo_step() {
        let (mut editor, _) = editor_with("a\na\na", 40, 10);
        let _ = keys(&mut editor, ":%s/a/b/c<CR>yny");
        assert_eq!(contents(&editor), "b\na\nb");
        let _ = keys(&mut editor, "u");
        assert_eq!(contents(&editor), "a\na\na");
    }

    #[test]
    fn confirm_a_substitutes_the_rest_and_l_the_last() {
        let (mut editor, _) = editor_with("a\na\n  a", 40, 10);
        let _ = keys(&mut editor, ":%s/a/b/c<CR>na");
        assert_eq!(contents(&editor), "a\nb\n  b");
        // After `a`, the cursor goes where it goes without questions.
        assert_eq!(cursor(&editor), (2, 2));
        let _ = keys(&mut editor, ":%s/[ab]/c/c<CR>l");
        assert_eq!(contents(&editor), "c\nb\n  b");
        assert_eq!(editor.substitute_question(), None);
    }

    #[test]
    fn confirm_q_escape_and_ctrl_c_stop() {
        for stop in ["q", "<Esc>", "<C-c>"] {
            let (mut editor, _) = editor_with("a\na", 40, 10);
            let _ = keys(&mut editor, &format!(":%s/a/b/c<CR>y{stop}"));
            assert_eq!(contents(&editor), "b\na", "{stop}");
            assert_eq!(editor.substitute_question(), None, "{stop}");
        }
    }

    #[test]
    fn a_typed_ctrl_c_at_a_question_ends_global_and_the_rest_of_the_line() {
        // Vim's got_int: a typed `CTRL-C` ends the `:g` that asks too, and the rest of the
        // command line does not run.
        let (mut editor, _) = editor_with("a\na\na", 40, 10);
        let _ = keys(&mut editor, ":g/a/s//b/c<CR>y<C-c>");
        assert_eq!(contents(&editor), "b\na\na");
        assert!(editor.global.is_none());
        assert_eq!(editor.substitute_question(), None);
        let _ = keys(&mut editor, "u:s/a/x/c|s/$/!/<CR><C-c>");
        assert_eq!(contents(&editor), "a\na\na");
    }

    #[test]
    fn confirm_ignores_other_keys_and_scrolls_with_ctrl_e() {
        let text = (0..30).map(|_| "a").collect::<Vec<_>>().join("\n");
        let (mut editor, _) = editor_with(&text, 40, 10);
        let _ = keys(&mut editor, ":%s/a/b/c<CR>xjk");
        assert_eq!(contents(&editor), text);
        assert!(editor.substitute_question().is_some());
        let _ = keys(&mut editor, "<C-e>");
        assert_eq!(editor.window().top_line().get(), 1);
        assert!(editor.substitute_question().is_some());
    }

    #[test]
    fn confirm_answers_none_says_nothing() {
        let (mut editor, _) = editor_with("a\na", 40, 10);
        let _ = keys(&mut editor, ":%s/a/b/c<CR>nn");
        assert_eq!(contents(&editor), "a\na");
        assert_eq!(message(&editor), None);
        assert!(!editor.failed);
    }

    #[test]
    fn the_rest_of_the_line_runs_after_the_questions() {
        let (mut editor, _) = editor_with("ab", 40, 10);
        let _ = keys(&mut editor, ":s/a/x/c|s/b/y/<CR>");
        assert_eq!(contents(&editor), "ab");
        let _ = keys(&mut editor, "y");
        assert_eq!(contents(&editor), "xy");
    }

    #[test]
    fn global_waits_for_the_answers() {
        let (mut editor, _) = editor_with("xa\nb\nxa", 40, 10);
        let _ = keys(&mut editor, ":g/x/s/a/c/c<CR>");
        assert!(editor.global.is_some());
        let _ = keys(&mut editor, "y");
        assert_eq!(contents(&editor), "xc\nb\nxa");
        assert!(editor.substitute_question().is_some());
        let _ = keys(&mut editor, "y");
        assert_eq!(contents(&editor), "xc\nb\nxc");
        assert!(editor.global.is_none());
        let _ = keys(&mut editor, "u");
        assert_eq!(contents(&editor), "xa\nb\nxa");
    }

    #[test]
    fn normal_quits_the_questions_when_its_keys_run_out() {
        let (mut editor, _) = editor_with("a\na", 40, 10);
        // `:normal` cannot type `<CR>` before command-line mode has `<C-v>`; the substitution
        // runs through `:g` instead, whose questions `:normal`'s keys answer.
        editor.run_ex("g/^/normal x");
        assert_eq!(contents(&editor), "\n");
        let (mut editor, _) = editor_with("a\na", 40, 10);
        let keys = crate::core::keymap::parse_keys(
            ":%s/a/b/c<CR>y",
            crate::core::keymap::NotationContext::default(),
        )
        .expect("keys");
        let rest = editor.run_queued_now(super::super::repeat::queue_keys(&keys, 0, true));
        assert!(rest.is_empty());
        assert_eq!(contents(&editor), "b\na");
        assert_eq!(editor.substitute_question(), None);
    }

    // Messages (`:help 'report'`).

    #[test]
    fn substitutions_from_a_macro_report_only_several_lines() {
        let (mut editor, _) = editor_with("aaa\naaa", 40, 10);
        let _ = keys(&mut editor, "qq:s/a/b/g<CR>");
        assert_eq!(
            message(&editor).as_deref(),
            Some("3 substitutions on 1 line")
        );
        let _ = keys(&mut editor, "qj:<Esc>@q");
        assert_eq!(contents(&editor), "bbb\nbbb");
        assert_ne!(
            message(&editor).as_deref(),
            Some("3 substitutions on 1 line")
        );
    }

    #[test]
    fn report_zero_reports_every_substitution() {
        let (mut editor, _) = editor_with("a", 40, 10);
        let _ = keys(&mut editor, ":set report=0<CR>:s/a/b/<CR>");
        assert_eq!(
            message(&editor).as_deref(),
            Some("1 substitution on 1 line")
        );
    }

    #[test]
    fn an_interrupt_stops_between_lines() {
        let flag = Arc::new(AtomicBool::new(false));
        let config = EditorConfig {
            width: 40,
            height: 10,
            interrupt: Some(Arc::clone(&flag)),
            ..EditorConfig::default()
        };
        let mut editor = editor_from("xxx\nxb\nxc", config);
        flag.store(true, Ordering::SeqCst);
        editor.key_typed = true;
        editor.run_ex("%s/x/y/g");
        assert_eq!(contents(&editor), "yyy\nxb\nxc");
        assert_eq!(
            message(&editor).as_deref(),
            Some("(Interrupted) 3 substitutions on 1 line")
        );
        assert!(!flag.load(Ordering::SeqCst), "the interrupt was taken");
        // Too few to report: the interrupt is the message.
        flag.store(true, Ordering::SeqCst);
        editor.run_ex("2,3s/x/y/");
        assert_eq!(contents(&editor), "yyy\nyb\nxc");
        assert_eq!(message(&editor).as_deref(), Some("Interrupted"));
    }

    // The look-ahead (D41).

    #[test]
    fn matches_may_end_within_the_lookahead_past_the_range() {
        let config = EditorConfig {
            width: 40,
            height: 10,
            search_lookahead: 4,
            ..EditorConfig::default()
        };
        // From the end of line 1, "\nbbb" is 4 bytes: just inside the look-ahead.
        let mut editor = editor_from("a\nbbb\nc", config.clone());
        editor.run_ex(r"1s/a\nb*/X/");
        assert_eq!(contents(&editor), "X\nc");
        // "\nbbbb" is 5 bytes: just beyond it, so the match is shorter.
        let mut editor = editor_from("a\nbbbb\nc", config);
        editor.run_ex(r"1s/a\nb*/X/");
        assert_eq!(contents(&editor), "Xb\nc");
    }

    // The scan memo (D41).

    #[test]
    fn a_search_without_a_match_is_remembered_for_the_next_substitution() {
        let (mut editor, _) = editor_with("a\nb\nc\nd", 40, 10);
        editor.run_ex(r"1s/\s+$//e");
        let memo = editor
            .search
            .scan_memo
            .clone()
            .expect("the search is remembered");
        assert_eq!(memo.buffer, editor.window().buffer());
        // The next line's substitution starts from the memo.
        editor.run_ex(r"2s/\s+$//e");
        let again = editor.search.scan_memo.clone().expect("still remembered");
        assert!(Arc::ptr_eq(&memo.pattern, &again.pattern));
        // A change to the text drops it.
        editor.run_ex("1s/a/x/");
        editor.run_ex(r"2s/\s+$//e");
        let fresh = editor.search.scan_memo.clone().expect("remembered again");
        assert_ne!(fresh.revision, memo.revision);
    }

    #[test]
    fn substitute_flags_follow_vim() {
        let (mut editor, _) = editor_with("aAa", 40, 10);
        let _ = keys(&mut editor, ":s/a/x/gi<CR>");
        assert_eq!(contents(&editor), "xxx");
        let flags = editor.search.sub_flags;
        assert!(flags.all && flags.ignore_case == Some(true));
        // `n` cancels `c`.
        let _ = keys(&mut editor, ":s/x/y/gcn<CR>");
        assert!(!editor.search.sub_flags.confirm);
        assert_eq!(editor.substitute_question(), None);
        assert_eq!(message(&editor).as_deref(), Some("3 matches on 1 line"));
    }
}
