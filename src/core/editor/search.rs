//! Searching the window's buffer (`:help search-commands`, `:help pattern-searches`, design
//! §7.4): `/`, `?`, `n`, `N`, `*`, `#`, `g*`, `g#`, `gd`, `gD`, search offsets, pattern
//! addresses in ranges, and the state they share: the last pattern, its offset and
//! direction, and 'hlsearch'.
//!
//! Searches run synchronously over the buffer's contiguous search text (design D36, D41).

use std::sync::Arc;

use crate::core::edit::motion::{Curswant, MotionOutcome};
use crate::core::edit::{Count, Mode, Motion, MotionKind, NormalCommand, Target};
use crate::core::event::Effect;
use crate::core::ex::ExError;
use crate::core::options::OptionId;
use crate::core::search::{
    CaseRule, Pattern, PatternCache, Search, SearchJob, SearchJobKind, SearchOffset, SearchOutcome,
    SearchTexts, next_matching_line, parse_search, previous_matching_line, search,
};
use crate::core::text::{ByteCol, ByteIdx, DisplayCol, LineIdx, Position};

use super::Editor;
use super::cmdhistory::HistoryKind;

/// The last search (`:help last-pattern`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LastSearch {
    pub(super) pattern: String,
    pub(super) offset: SearchOffset,
    pub(super) forward: bool,
    /// The pattern came from `*`, `#`, or `gd`, which do not use 'smartcase' (`:help *`).
    pub(super) no_smartcase: bool,
}

/// The `/` or `?` prompt, and the command it completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SearchPrompt {
    pub(super) command: NormalCommand,
    pub(super) forward: bool,
    /// The mode to return to: Normal, Visual, or Insert's `<C-o>`.
    pub(super) return_mode: Mode,
    /// The cursor, `curswant`, and view when the prompt opened, restored when it closes; an
    /// incremental search moves them to its preview.
    pub(super) origin: (Position, DisplayCol, LineIdx, DisplayCol),
}

/// The most matches the background worker counts for `[n/m]`.
pub const SEARCH_COUNT_LIMIT: usize = 9999;

/// What searching remembers.
#[derive(Debug, Clone)]
pub(super) struct SearchState {
    pub(super) last: Option<LastSearch>,
    /// The last substitute pattern (`:help :s`), for `\&` and `:&`.
    pub(super) last_substitute: Option<String>,
    /// The last pattern of a search command or `:g`, with whether 'smartcase' is ignored
    /// for it: what `\/` stands for in `:s` and `:g`. `last` holds the last pattern used by
    /// anything, which `:s` also sets (`:help last-pattern`).
    pub(super) search_pattern: Option<(String, bool)>,
    /// The replacement of the last substitution, for `:&`, `:~`, `&`, and `g&`.
    pub(super) last_replacement: Option<String>,
    /// The flags of the last substitution, which `:&&` keeps.
    pub(super) sub_flags: super::substitute::SubFlags,
    /// What the last substitution's search found, for the next one (D41).
    pub(super) scan_memo: Option<super::substitute::MemoEntry>,
    /// The substitutions of the command running, and of all those `:g` runs.
    pub(super) totals: super::substitute::SubTotals,
    /// `:nohlsearch` turned the highlighting off until the next search.
    pub(super) highlight_off: bool,
    /// The compiled last pattern, for 'hlsearch'.
    pub(super) highlight: Option<Arc<Pattern>>,
    pub(super) patterns: PatternCache,
    pub(super) texts: SearchTexts,
    /// What was typed at the `/` or `?` prompt, for the command it completes.
    pub(super) typed: Option<String>,
    pub(super) prompt: Option<SearchPrompt>,
    /// How far past a substitution's range a match may extend, in bytes (design D41).
    pub(super) lookahead: usize,
    /// The id of the last job given to the background worker.
    pub(super) last_job: u64,
    /// The count job whose result is waited for, and the message it belongs to.
    pub(super) count_job: Option<(u64, u64)>,
    /// `[n/m]`, with the message it belongs to.
    pub(super) count: Option<(u64, String)>,
    /// The preview job whose result is waited for.
    pub(super) preview_job: Option<u64>,
    /// The match an incremental search shows, as positions.
    pub(super) preview: Option<(Position, Position)>,
    /// The pattern typed so far, whose matches 'hlsearch' shows while the prompt is open.
    pub(super) typed_highlight: Option<Arc<Pattern>>,
}

impl SearchState {
    pub(super) fn new(cache_limit: usize, lookahead: usize) -> Self {
        Self {
            last: None,
            last_substitute: None,
            search_pattern: None,
            last_replacement: None,
            sub_flags: super::substitute::SubFlags::default(),
            scan_memo: None,
            totals: super::substitute::SubTotals::default(),
            highlight_off: false,
            highlight: None,
            patterns: PatternCache::default(),
            texts: SearchTexts::new(cache_limit),
            typed: None,
            prompt: None,
            lookahead,
            last_job: 0,
            count_job: None,
            count: None,
            preview_job: None,
            preview: None,
            typed_highlight: None,
        }
    }
}

/// Where a search went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Hit {
    pos: Position,
    kind: MotionKind,
    wrapped: bool,
}

/// Returns the direction of a typed search (`/`, `?`) in `command`, if it has one.
pub(super) fn typed_search(command: &NormalCommand) -> Option<bool> {
    match command {
        NormalCommand::Motion {
            motion: Motion::Search { forward },
            ..
        }
        | NormalCommand::Operator {
            target: Target::Motion(Motion::Search { forward }),
            ..
        } => Some(*forward),
        _ => None,
    }
}

/// Escapes `text` so that a pattern matches it literally: Perl's metacharacters, and `/`,
/// so that the pattern can be recalled into a `/` search, as Vim's `nv_ident()` escapes it.
/// Other punctuation stays as it is: fancy-regex reads `\<` and `\>` as word boundaries.
fn escape_literal(text: &str) -> String {
    const SPECIAL: &str = r"\.+*?()|[]{}^$/";
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if SPECIAL.contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// The class of a character for `*` and `gd` (Vim's `mb_get_class()`): blank, punctuation,
/// or keyword.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Blank,
    Punctuation,
    Keyword,
}

/// Returns `true` if column `col` of `line` is outside a C comment and a string (Vim's
/// `is_ident()`), for `gd`.
fn is_ident(line: &str, col: usize) -> bool {
    let mut in_comment = false;
    let mut in_string: Option<char> = None;
    let mut prev = '\0';
    for (i, c) in line.char_indices() {
        if i >= col {
            break;
        }
        if let Some(quote) = in_string {
            if prev != '\\' && c == quote {
                in_string = None;
            }
        } else if (c == '"' || c == '\'') && !in_comment {
            in_string = Some(c);
        } else if in_comment {
            if prev == '*' && c == '/' {
                in_comment = false;
            }
        } else if prev == '/' && c == '*' {
            in_comment = true;
        } else if prev == '/' && c == '/' {
            return false;
        }
        prev = c;
    }
    !in_comment && in_string.is_none()
}

/// Returns `true` if `line` starts with a comment leader of Vim's default 'comments' (`//`,
/// `/*`, `*`, `#`, `%`, `>`, `XCOMM`, or `- `), so that `gd` skips it.
fn has_comment_leader(line: &str) -> bool {
    let line = line.trim_start();
    ["//", "/*", "*", "#", "%", ">", "XCOMM", "- "]
        .iter()
        .any(|leader| line.starts_with(leader))
}

impl Editor {
    // ---------------------------------------------------------------------------------------
    // State.
    // ---------------------------------------------------------------------------------------

    /// Returns the compiled pattern 'hlsearch' highlights, if any: the last search pattern,
    /// or, while an incremental search previews a pattern at the prompt, that pattern.
    #[must_use]
    pub fn search_highlight(&self) -> Option<&Pattern> {
        if !self.flag_option(OptionId::HlSearch) {
            return None;
        }
        // While 'incsearch' previews a pattern, its matches are shown (`:help 'incsearch'`).
        if self.search.prompt.is_some()
            && let Some(typed) = &self.search.typed_highlight
        {
            return Some(typed);
        }
        if self.search.highlight_off {
            return None;
        }
        self.search.highlight.as_deref()
    }

    pub(super) fn case_rule(&self, no_smartcase: bool) -> CaseRule {
        CaseRule {
            ignore_case: self.flag_option(OptionId::IgnoreCase),
            smart_case: self.flag_option(OptionId::SmartCase) && !no_smartcase,
        }
    }

    fn compile(&mut self, pattern: &str, no_smartcase: bool) -> Result<Arc<Pattern>, ExError> {
        let rule = self.case_rule(no_smartcase);
        Ok(self.search.patterns.get(pattern, rule)?)
    }

    /// Makes `last` the last search: for `n`, the `/` register, and 'hlsearch'.
    pub(super) fn set_last_search(&mut self, last: LastSearch) {
        self.search.search_pattern = Some((last.pattern.clone(), last.no_smartcase));
        self.registers.set_last_search(last.pattern.clone());
        self.search.last = Some(last);
        self.search.highlight_off = false;
        self.refresh_search_highlight();
    }

    /// Makes `pattern` the last substitute pattern and the last pattern used, which `n` and
    /// 'hlsearch' use with the offset and direction of the last search; with `search`, as
    /// `:g` does, also the last search pattern (Vim's `save_re_pat()`).
    pub(super) fn use_substitute_pattern(
        &mut self,
        pattern: &str,
        no_smartcase: bool,
        search: bool,
    ) {
        self.search.last_substitute = Some(pattern.to_owned());
        if search {
            self.search.search_pattern = Some((pattern.to_owned(), no_smartcase));
        }
        let last = match self.search.last.take() {
            Some(last) => LastSearch {
                pattern: pattern.to_owned(),
                no_smartcase,
                ..last
            },
            None => LastSearch {
                pattern: pattern.to_owned(),
                offset: SearchOffset::default(),
                forward: true,
                no_smartcase,
            },
        };
        self.registers.set_last_search(last.pattern.clone());
        self.search.last = Some(last);
        self.search.highlight_off = false;
        self.refresh_search_highlight();
    }

    /// Compiles the last pattern again for 'hlsearch', after it or 'ignorecase' or
    /// 'smartcase' changed.
    pub(super) fn refresh_search_highlight(&mut self) {
        let last = self
            .search
            .last
            .as_ref()
            .map(|l| (l.pattern.clone(), l.no_smartcase));
        self.search.highlight =
            last.and_then(|(pattern, no_smartcase)| self.compile(&pattern, no_smartcase).ok());
        self.redraw = true;
    }

    /// `:nohlsearch`.
    pub(super) fn ex_nohlsearch(&mut self) {
        self.search.highlight_off = true;
        self.redraw = true;
    }

    /// Drops search text copies that are only kept for one command, and the copy of a buffer
    /// that is gone.
    pub(super) fn trim_search_texts(&mut self) {
        self.search.texts.trim();
    }

    /// Returns the character `/` or `?` the command line shows for the search prompt, or `:`.
    #[must_use]
    pub fn command_line_prompt(&self) -> char {
        match &self.search.prompt {
            Some(prompt) if prompt.forward => '/',
            Some(_) => '?',
            None => ':',
        }
    }

    /// Returns what the command line shows before its text: `:`, `/`, or `?`, or the
    /// question of a line of text the editor asks for (such as a new file's name in the file
    /// tree).
    #[must_use]
    pub fn command_line_prompt_text(&self) -> std::borrow::Cow<'_, str> {
        match &self.input {
            Some(input) => std::borrow::Cow::Borrowed(input.prompt.as_str()),
            None => std::borrow::Cow::Owned(self.command_line_prompt().to_string()),
        }
    }

    // ---------------------------------------------------------------------------------------
    // The prompt.
    // ---------------------------------------------------------------------------------------

    /// Opens the `/` or `?` prompt for `command`, which runs when it is entered.
    pub(super) fn open_search_prompt(&mut self, command: NormalCommand, forward: bool) {
        let origin = (
            self.window.cursor(),
            self.window.curswant(),
            self.window.top_line(),
            self.window.left_col(),
        );
        self.search.prompt = Some(SearchPrompt {
            command,
            forward,
            return_mode: self.mode,
            origin,
        });
        self.command_line.clear();
        self.mode = Mode::CommandLine;
        self.begin_command_line();
        self.redraw = true;
    }

    /// Ends the prompt: runs its command with what was typed, or, when `run` is `false`,
    /// abandons it.
    pub(super) fn close_search_prompt(&mut self, run: bool) {
        let input = std::mem::take(&mut self.command_line);
        let Some(prompt) = self.search.prompt.take() else {
            return;
        };
        self.search.preview = None;
        self.search.preview_job = None;
        self.search.typed_highlight = None;
        let (cursor, curswant, top, left) = prompt.origin;
        self.window.set_cursor(cursor, curswant);
        self.window.set_top_line(top);
        self.window.set_left_col(left);
        self.mode = prompt.return_mode;
        // The text may have changed while the prompt was open (a filter's or a read's result).
        self.clamp_cursor();
        self.redraw = true;
        if run {
            self.search.typed = Some(input);
            self.run_command(prompt.command);
            self.search.typed = None;
        }
        if self.mode == Mode::InsertNormal && self.clipboard_wait.is_none() {
            self.resume_insert();
        }
    }

    /// Asks the background worker for the match the search typed so far goes to
    /// (`:help 'incsearch'`).
    pub(super) fn update_search_preview(&mut self) {
        let Some(prompt) = &self.search.prompt else {
            return;
        };
        let (origin, ..) = prompt.origin;
        let forward = prompt.forward;
        if !self.flag_option(OptionId::IncSearch) {
            return;
        }
        let spec = parse_search(&self.command_line, forward).into_iter().next();
        let pattern = spec
            .as_ref()
            .and_then(|s| s.pattern.clone())
            .and_then(|p| self.compile(&p, false).ok());
        let Some(pattern) = pattern else {
            self.end_search_preview();
            return;
        };
        let forward = spec.is_none_or(|s| s.forward);
        let wrap = self.flag_option(OptionId::WrapScan);
        let Some(buf) = self.current_buffer() else {
            return;
        };
        let cursor = buf.text().position_to_byte(origin).map_or(0, ByteIdx::get);
        let snapshot = buf.snapshot();
        let job = SearchJob {
            id: self.next_search_job(),
            snapshot,
            pattern,
            cursor,
            kind: SearchJobKind::Preview { forward, wrap },
        };
        self.search.preview_job = Some(job.id);
        self.search.typed_highlight = Some(Arc::clone(&job.pattern));
        self.effects.push(Effect::Search(Box::new(job)));
        self.redraw = true;
    }

    /// Removes the preview and puts the cursor back where the prompt opened.
    fn end_search_preview(&mut self) {
        self.search.preview = None;
        self.search.preview_job = None;
        self.search.typed_highlight = None;
        if let Some(prompt) = &self.search.prompt {
            let (cursor, curswant, top, left) = prompt.origin;
            self.window.set_cursor(cursor, curswant);
            self.window.set_top_line(top);
            self.window.set_left_col(left);
        }
        self.redraw = true;
    }

    fn next_search_job(&mut self) -> u64 {
        self.search.last_job = self.search.last_job.wrapping_add(1);
        self.search.last_job
    }

    /// Asks the background worker to count the matches of `last` for `[n/m]`, with the cursor
    /// at `pos`.
    fn request_search_count(&mut self, last: &LastSearch, pos: Position) {
        let Ok(pattern) = self.compile(&last.pattern, last.no_smartcase) else {
            return;
        };
        let Some(buf) = self.current_buffer() else {
            return;
        };
        let cursor = buf.text().position_to_byte(pos).map_or(0, ByteIdx::get);
        let snapshot = buf.snapshot();
        let job = SearchJob {
            id: self.next_search_job(),
            snapshot,
            pattern,
            cursor,
            kind: SearchJobKind::Count {
                limit: SEARCH_COUNT_LIMIT,
            },
        };
        self.search.count_job = Some((job.id, self.message_serial));
        self.effects.push(Effect::Search(Box::new(job)));
    }

    /// Takes a result of the background search worker.
    pub(super) fn search_done(&mut self, id: u64, outcome: SearchOutcome) {
        match outcome {
            SearchOutcome::Count {
                current,
                total,
                complete,
            } => {
                let Some((job, serial)) = self.search.count_job else {
                    return;
                };
                if job != id {
                    return;
                }
                self.search.count_job = None;
                let limit = SEARCH_COUNT_LIMIT;
                let shown_current = if !complete && current >= total {
                    format!(">{limit}")
                } else {
                    current.to_string()
                };
                let shown_total = if complete {
                    total.to_string()
                } else {
                    format!(">{limit}")
                };
                self.search.count = Some((serial, format!("[{shown_current}/{shown_total}]")));
                self.redraw = true;
            }
            SearchOutcome::Preview { found } => {
                if self.search.preview_job != Some(id) || self.search.prompt.is_none() {
                    return;
                }
                self.search.preview_job = None;
                let positions = found.and_then(|range| {
                    let text = self.text()?;
                    let start = text.byte_to_position(ByteIdx::new(range.start)).ok()?;
                    let end = text.byte_to_position(ByteIdx::new(range.end)).ok()?;
                    Some((start, end))
                });
                match positions {
                    Some((start, end)) => {
                        self.search.preview = Some((start, end));
                        self.window.set_cursor_keep_curswant(start);
                        // A match at the end of a line is shown by its highlight.
                        self.clamp_cursor();
                        self.scroll_to_cursor();
                        self.redraw = true;
                    }
                    None => self.end_search_preview(),
                }
            }
            SearchOutcome::Failed => {
                if self.search.preview_job == Some(id) {
                    self.end_search_preview();
                }
                if self.search.count_job.is_some_and(|(job, _)| job == id) {
                    self.search.count_job = None;
                }
            }
        }
    }

    /// Returns `[n/m]` for the search just made, while its message is shown.
    #[must_use]
    pub fn search_count(&self) -> Option<&str> {
        match &self.search.count {
            Some((serial, text)) if *serial == self.message_serial && self.message.is_some() => {
                Some(text)
            }
            _ => None,
        }
    }

    /// Returns the match an incremental search shows, from its start to its end.
    #[must_use]
    pub fn search_preview(&self) -> Option<(Position, Position)> {
        self.search.preview
    }

    // ---------------------------------------------------------------------------------------
    // Motions.
    // ---------------------------------------------------------------------------------------

    /// Finds where a search motion goes; shows an error and returns `None` if it fails.
    pub(super) fn search_motion(
        &mut self,
        motion: Motion,
        count: Option<Count>,
    ) -> Option<MotionOutcome> {
        let count = count.map_or(1, Count::get);
        let result = match motion {
            Motion::Search { forward } => {
                let input = self.search.typed.take()?;
                self.typed_search_motion(&input, forward, count)
            }
            Motion::SearchNext { reverse } => self.search_next(reverse, count),
            Motion::SearchWord { forward, whole } => self.search_word(forward, whole, count),
            Motion::Declaration { global } => return self.declaration(global),
            _ => return None,
        };
        match result {
            Ok(hit) => {
                if let Some(last) = self.search.last.clone() {
                    let mut last = last;
                    if let Motion::SearchNext { reverse: true } = motion {
                        last.forward = !last.forward;
                    }
                    self.request_search_count(&last, hit.pos);
                }
                Some(MotionOutcome {
                    pos: hit.pos,
                    kind: hit.kind,
                    curswant: Curswant::Update,
                    keep_end: false,
                })
            }
            Err(error) => {
                self.ex_error(&error);
                None
            }
        }
    }

    /// `/{input}<CR>` and `?{input}<CR>`, with offsets and `;` (`:help //;`).
    fn typed_search_motion(
        &mut self,
        input: &str,
        forward: bool,
        count: usize,
    ) -> Result<Hit, ExError> {
        let mut from = self.window.cursor();
        let mut hit = None;
        for (i, spec) in parse_search(input, forward).into_iter().enumerate() {
            let previous = self.search.last.clone();
            let (pattern, no_smartcase) = match (spec.pattern, &previous) {
                (Some(pattern), _) => (pattern, false),
                (None, Some(last)) => (last.pattern.clone(), last.no_smartcase),
                (None, None) => return Err(ExError::NoPreviousPattern),
            };
            let offset = spec
                .offset
                .or_else(|| previous.map(|l| l.offset))
                .unwrap_or_default();
            let last = LastSearch {
                pattern,
                offset,
                forward: spec.forward,
                no_smartcase,
            };
            self.set_last_search(last.clone());
            let found = self.find_match(&last, from, if i == 0 { count } else { 1 })?;
            from = found.pos;
            hit = Some(found);
        }
        let hit = hit.ok_or(ExError::NoPreviousPattern)?;
        self.report_search(hit.wrapped);
        Ok(hit)
    }

    /// `n` and `N` (`:help n`).
    fn search_next(&mut self, reverse: bool, count: usize) -> Result<Hit, ExError> {
        let mut last = self.search.last.clone().ok_or(ExError::NoPreviousPattern)?;
        self.search.highlight_off = false;
        self.redraw = true;
        last.forward ^= reverse;
        let hit = self.find_match(&last, self.window.cursor(), count)?;
        self.report_search_with(&last, hit.wrapped);
        Ok(hit)
    }

    /// `*`, `#`, `g*`, and `g#` (`:help star`).
    fn search_word(&mut self, forward: bool, whole: bool, count: usize) -> Result<Hit, ExError> {
        let Some((col, word, keyword)) = self.ident_under_cursor(true) else {
            return Err(ExError::NoStringUnderCursor);
        };
        let escaped = escape_literal(&word);
        let pattern = if whole && keyword {
            format!(r"\b{escaped}\b")
        } else {
            escaped
        };
        // Compiled first, so that a pattern that fails changes nothing.
        self.compile(&pattern, true)?;
        // The pattern goes into the search history, as in Vim's nv_ident().
        self.add_history(HistoryKind::Search, &pattern, None);
        let last = LastSearch {
            pattern,
            offset: SearchOffset::default(),
            forward,
            no_smartcase: true,
        };
        self.set_last_search(last.clone());
        // The search starts at the start of the word, so that it skips the word itself.
        let from = Position::new(self.window.cursor().line, col);
        let hit = self.find_match(&last, from, count)?;
        self.report_search_with(&last, hit.wrapped);
        Ok(hit)
    }

    /// Echoes the last search as Vim does, or the warning that it wrapped around.
    fn report_search(&mut self, wrapped: bool) {
        if let Some(last) = self.search.last.clone() {
            self.report_search_with(&last, wrapped);
        }
    }

    fn report_search_with(&mut self, last: &LastSearch, wrapped: bool) {
        if wrapped {
            let text = if last.forward {
                "search hit BOTTOM, continuing at TOP"
            } else {
                "search hit TOP, continuing at BOTTOM"
            };
            self.warn(text);
            return;
        }
        let dir = if last.forward { '/' } else { '?' };
        let offset = last.offset.to_string();
        let text = if offset.is_empty() {
            format!("{dir}{}", last.pattern)
        } else {
            format!("{dir}{}{dir}{offset}", last.pattern)
        };
        self.echo(text);
    }

    /// Searches `count` times for `last` from `from` and applies its offset (Vim's
    /// `do_search()`).
    fn find_match(
        &mut self,
        last: &LastSearch,
        from: Position,
        count: usize,
    ) -> Result<Hit, ExError> {
        let pattern = self.compile(&last.pattern, last.no_smartcase)?;
        let wrap = self.flag_option(OptionId::WrapScan);
        let id = self.window.buffer();
        let buf = self.buffers.get(id).ok_or(ExError::PatternNotFound {
            pattern: last.pattern.clone(),
        })?;
        let text = self.search.texts.get(id, buf.revision(), buf.text());
        let mut pos = buf.text().position_to_byte(from).map_or(0, |b| b.get());
        let match_end = matches!(last.offset, SearchOffset::End(_));
        let mut accept_at_start = false;
        // A character offset is taken back first, so that `n` does not find the same match
        // again (`/pat/e+1`, `?pat?s-2`).
        match last.offset {
            SearchOffset::Start(n) | SearchOffset::End(n) if n > 0 => {
                for _ in 0..n {
                    match decl(text, pos) {
                        Some(p) => pos = p,
                        None => {
                            accept_at_start = last.forward;
                            break;
                        }
                    }
                }
            }
            SearchOffset::Start(n) | SearchOffset::End(n) if n < 0 => {
                for _ in 0..n.unsigned_abs() {
                    match incl(text, pos) {
                        Some(p) => pos = p,
                        None => break,
                    }
                }
            }
            _ => {}
        }
        let mut wrapped = false;
        for _ in 0..count.max(1) {
            let request = Search {
                forward: last.forward,
                from: pos,
                match_end,
                accept_at_start,
                wrap,
            };
            accept_at_start = false;
            let found = search(&pattern, text, request)?.ok_or_else(|| {
                let pattern = last.pattern.clone();
                if wrap {
                    ExError::PatternNotFound { pattern }
                } else if last.forward {
                    ExError::HitBottom { pattern }
                } else {
                    ExError::HitTop { pattern }
                }
            })?;
            wrapped |= found.wrapped;
            pos = if match_end {
                last_char_of(text, &found.range)
            } else {
                found.range.start
            };
        }
        let rope = buf.text();
        let (pos, kind) = match last.offset {
            SearchOffset::Lines(n) => {
                let line = rope.byte_to_line(ByteIdx::new(pos)).map_or(0, LineIdx::get);
                let last_line = rope.last_line().get();
                let target = i64::try_from(line)
                    .unwrap_or(i64::MAX)
                    .saturating_add(n)
                    .clamp(0, i64::try_from(last_line).unwrap_or(i64::MAX));
                let target = usize::try_from(target).unwrap_or(0);
                let start = rope
                    .line_to_byte(LineIdx::new(target))
                    .map_or(0, ByteIdx::get);
                (start, MotionKind::Linewise)
            }
            SearchOffset::Start(n) | SearchOffset::End(n) => {
                let mut pos = pos;
                if n > 0 {
                    for _ in 0..n {
                        match incl(text, pos) {
                            Some(p) => pos = p,
                            None => break,
                        }
                    }
                } else {
                    for _ in 0..n.unsigned_abs() {
                        match decl(text, pos) {
                            Some(p) => pos = p,
                            None => break,
                        }
                    }
                }
                let kind = if match_end {
                    MotionKind::Inclusive
                } else {
                    MotionKind::Exclusive
                };
                (pos, kind)
            }
        };
        let pos = rope.byte_to_position(ByteIdx::new(pos)).unwrap_or_default();
        Ok(Hit { pos, kind, wrapped })
    }

    // ---------------------------------------------------------------------------------------
    // The word under the cursor.
    // ---------------------------------------------------------------------------------------

    /// Returns the start column, the text, and whether it is a keyword, of the identifier
    /// under or after the cursor; with `string`, failing that, of the non-blank text under or
    /// after it (Vim's `find_ident_under_cursor()`).
    pub(super) fn ident_under_cursor(&self, string: bool) -> Option<(ByteCol, String, bool)> {
        let keywords = self.keywords();
        let cursor = self.window.cursor();
        let line = self.text()?.line(cursor.line)?.to_string();
        let class = |c: char| {
            if c == ' ' || c == '\t' {
                CharClass::Blank
            } else if keywords.contains(c) {
                CharClass::Keyword
            } else {
                CharClass::Punctuation
            }
        };
        let chars: Vec<(usize, char)> = line.char_indices().collect();
        let at = chars
            .iter()
            .position(|&(i, _)| i >= cursor.col.get())
            .unwrap_or(chars.len());
        for ident in [true, false] {
            if !ident && !string {
                break;
            }
            // 1. Skip to the start of an identifier (or of any non-blank text).
            let mut i = at;
            while let Some(&(_, c)) = chars.get(i) {
                let k = class(c);
                if k == CharClass::Keyword || (!ident && k != CharClass::Blank) {
                    break;
                }
                i += 1;
            }
            let Some(&(_, c)) = chars.get(i) else {
                continue;
            };
            let this = class(c);
            if ident && this != CharClass::Keyword {
                continue;
            }
            // 2. Back up to its start.
            while i > 0 && chars.get(i - 1).is_some_and(|&(_, p)| class(p) == this) {
                i -= 1;
            }
            // 3. Find its end.
            let mut end = i;
            while chars.get(end).is_some_and(|&(_, c)| {
                if ident {
                    class(c) == this
                } else {
                    class(c) != CharClass::Blank
                }
            }) {
                end += 1;
            }
            let start = chars.get(i).map_or(line.len(), |&(b, _)| b);
            let stop = chars.get(end).map_or(line.len(), |&(b, _)| b);
            let word = line.get(start..stop)?.to_owned();
            return Some((ByteCol::new(start), word, this == CharClass::Keyword));
        }
        None
    }

    // ---------------------------------------------------------------------------------------
    // `gd` and `gD`.
    // ---------------------------------------------------------------------------------------

    /// `gd` and `gD` (`:help gd`, Vim's `find_decl()`): the first occurrence of the keyword
    /// under the cursor in the current function (after the blank line above the `{` that
    /// starts it) or, with `global`, in the file; lines that start with a comment leader and
    /// matches inside comments and strings are skipped.
    fn declaration(&mut self, global: bool) -> Option<MotionOutcome> {
        let Some((_, word, keyword)) = self.ident_under_cursor(false) else {
            self.ex_error(&ExError::NoIdentifierUnderCursor);
            return None;
        };
        let escaped = escape_literal(&word);
        let pattern = if keyword {
            format!(r"\b{escaped}\b")
        } else {
            escaped
        };
        let old = self.window.cursor();
        let (par_line, start_line) = if global {
            (LineIdx::new(0), LineIdx::new(0))
        } else {
            let par = self
                .resolve_motion(Motion::SectionBackward, None, None)
                .map_or(LineIdx::new(0), |o| o.pos.line);
            let mut line = par;
            while line.get() > 0
                && self
                    .text()
                    .and_then(|t| t.line(line))
                    .is_some_and(|l| l.chars().any(|c| c != ' ' && c != '\t'))
            {
                line = LineIdx::new(line.get() - 1);
            }
            (par, line)
        };
        let offset = self
            .search
            .last
            .as_ref()
            .map(|l| l.offset)
            .unwrap_or_default();
        self.set_last_search(LastSearch {
            pattern: pattern.clone(),
            offset,
            forward: true,
            no_smartcase: true,
        });
        let compiled = match self.compile(&pattern, true) {
            Ok(compiled) => compiled,
            Err(error) => {
                self.ex_error(&error);
                return None;
            }
        };
        let id = self.window.buffer();
        let buf = self.buffers.get(id)?;
        let rope = buf.text();
        let text = self.search.texts.get(id, buf.revision(), rope);
        let mut pos = rope.line_to_byte(start_line).map_or(0, |b| b.get());
        let mut accept_at_start = true;
        let mut found_pos: Option<Position> = None;
        let result = loop {
            let request = Search {
                forward: true,
                from: pos,
                match_end: false,
                accept_at_start,
                wrap: false,
            };
            let found = match search(&compiled, text, request) {
                Ok(found) => {
                    found.and_then(|f| rope.byte_to_position(ByteIdx::new(f.range.start)).ok())
                }
                Err(_) => None,
            };
            let Some(here) = found.filter(|p| p.line < old.line) else {
                break found_pos;
            };
            let line_text = rope
                .line(here.line)
                .map(|l| l.to_string())
                .unwrap_or_default();
            if has_comment_leader(&line_text) {
                // Continue at the start of the next line.
                pos = rope
                    .line_to_byte(LineIdx::new(here.line.get() + 1))
                    .map_or(text.len(), |b| b.get());
                continue;
            }
            let valid = is_ident(&line_text, here.col.get());
            if !valid && found_pos.is_some() {
                break found_pos;
            }
            if valid && global {
                break Some(here);
            }
            if valid && here.line >= par_line {
                break found_pos.or(Some(here));
            }
            found_pos = valid.then_some(here);
            accept_at_start = false;
            pos = rope.position_to_byte(here).map_or(pos, |b| b.get());
        };
        let pos = result?;
        Some(MotionOutcome {
            pos,
            kind: MotionKind::Exclusive,
            curswant: Curswant::Update,
            keep_end: false,
        })
    }

    // ---------------------------------------------------------------------------------------
    // Pattern addresses.
    // ---------------------------------------------------------------------------------------

    /// Finds the line of the next match of `pattern` (the last pattern if `None`) after or
    /// before line `from` (1-based), for a pattern address (`:help :/`). A forward search from
    /// line 0 also finds line 1.
    pub(super) fn search_for_line(
        &mut self,
        pattern: Option<&str>,
        forward: bool,
        from: usize,
    ) -> Result<usize, ExError> {
        let (pattern, no_smartcase) = match pattern {
            Some(pattern) => {
                self.add_history(HistoryKind::Search, pattern, None);
                let offset = self
                    .search
                    .last
                    .as_ref()
                    .map(|l| l.offset)
                    .unwrap_or_default();
                self.set_last_search(LastSearch {
                    pattern: pattern.to_owned(),
                    offset,
                    forward,
                    no_smartcase: false,
                });
                (pattern.to_owned(), false)
            }
            None => {
                let last = self
                    .search
                    .last
                    .as_ref()
                    .ok_or(ExError::NoPreviousPattern)?;
                (last.pattern.clone(), last.no_smartcase)
            }
        };
        self.line_search(&pattern, no_smartcase, forward, from)
    }

    /// Finds the line of the next match of the last substitute pattern after line `from`
    /// (`:help :\&`).
    pub(super) fn search_substitute_line(&mut self, from: usize) -> Result<usize, ExError> {
        let pattern = self
            .search
            .last_substitute
            .clone()
            .ok_or(ExError::NoPreviousPattern)?;
        self.line_search(&pattern, false, true, from)
    }

    fn line_search(
        &mut self,
        pattern: &str,
        no_smartcase: bool,
        forward: bool,
        from: usize,
    ) -> Result<usize, ExError> {
        let compiled = self.compile(pattern, no_smartcase)?;
        let wrap = self.flag_option(OptionId::WrapScan);
        let id = self.window.buffer();
        let buf = self.buffers.get(id).ok_or(ExError::PatternNotFound {
            pattern: pattern.to_owned(),
        })?;
        let rope = buf.text();
        let text = self.search.texts.get(id, buf.revision(), rope);
        let line_byte = |line: usize| {
            rope.line_to_byte(LineIdx::new(line.saturating_sub(1)))
                .map_or(0, |b| b.get())
        };
        let found = if forward && from == 0 {
            crate::core::search::LineMatches::new(&compiled, text, 0)
                .next()
                .transpose()?
                .map(|range| (range.start, false))
        } else if forward {
            next_matching_line(&compiled, text, line_byte(from), wrap)?
        } else {
            previous_matching_line(&compiled, text, line_byte(from.max(1)), wrap)?
        };
        let Some((byte, wrapped)) = found else {
            let pattern = pattern.to_owned();
            return Err(if wrap {
                ExError::PatternNotFound { pattern }
            } else if forward {
                ExError::HitBottom { pattern }
            } else {
                ExError::HitTop { pattern }
            });
        };
        let line = rope
            .byte_to_line(ByteIdx::new(byte))
            .map_or(0, LineIdx::get)
            + 1;
        if wrapped && self.global.is_none() {
            let text = if forward {
                "search hit BOTTOM, continuing at TOP"
            } else {
                "search hit TOP, continuing at BOTTOM"
            };
            self.warn(text);
        }
        Ok(line)
    }
}

/// Returns the offset of the last character of `range`, or its start if it is empty.
fn last_char_of(text: &str, range: &std::ops::Range<usize>) -> usize {
    text.get(range.start..range.end)
        .and_then(|m| m.char_indices().last())
        .map_or(range.start, |(i, _)| range.start + i)
}

/// Moves to the next character, skipping the line break after a non-empty line (Vim's
/// `incl()`); `None` at the end of the text.
fn incl(text: &str, pos: usize) -> Option<usize> {
    let c = text.get(pos..)?.chars().next()?;
    let next = pos + c.len_utf8();
    if c == '\n' {
        return (next <= text.len()).then_some(next);
    }
    match text.get(next..).and_then(|r| r.chars().next()) {
        // The last character of a non-empty line: on to the next line.
        Some('\n') => (next < text.len()).then_some(next + 1),
        Some(_) => Some(next),
        None => None,
    }
}

/// Moves to the previous character, skipping the line break before a non-empty line (Vim's
/// `decl()`); `None` at the start of the text.
fn decl(text: &str, pos: usize) -> Option<usize> {
    let before = text.get(..pos)?;
    let (i, c) = before.char_indices().last()?;
    if c != '\n' {
        return Some(i);
    }
    // At the start of a line: the last character of the previous line, or its start if it
    // is empty.
    match text.get(..i).and_then(|b| b.char_indices().last()) {
        Some((j, p)) if p != '\n' => Some(j),
        _ => Some(i),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incl_and_decl_cross_lines_as_vim_does() {
        let text = "ab\n\ncd";
        assert_eq!(incl(text, 0), Some(1));
        assert_eq!(incl(text, 1), Some(3));
        assert_eq!(incl(text, 3), Some(4));
        assert_eq!(incl(text, 5), None);
        assert_eq!(decl(text, 4), Some(3));
        assert_eq!(decl(text, 3), Some(1));
        assert_eq!(decl(text, 0), None);
    }

    #[test]
    fn literals_are_escaped() {
        assert_eq!(escape_literal("a.b*c"), r"a\.b\*c");
        assert_eq!(escape_literal("foo_bar"), "foo_bar");
        assert_eq!(escape_literal("x/y"), r"x\/y");
        // Finding M-2: `\<` and `\>` are word boundaries in fancy-regex, and rejected.
        assert_eq!(escape_literal("a<b>-c@d"), "a<b>-c@d");
        let all = r"\.+*?()|[]{}^$/<>-#~'`";
        let pattern = Pattern::new(&escape_literal(all), CaseRule::default())
            .expect("an escaped text is a valid pattern");
        let found = pattern.find_at(all, 0).expect("no error").expect("a match");
        assert_eq!(found, 0..all.len());
    }

    #[test]
    fn identifiers_inside_comments_and_strings_are_not_valid() {
        assert!(is_ident("int x = 1;", 4));
        assert!(!is_ident("// x", 3));
        assert!(!is_ident("a /* x */", 5));
        assert!(is_ident("a /* x */ x", 10));
        assert!(!is_ident("s = \"x\"", 5));
        assert!(has_comment_leader("  # note"));
        assert!(!has_comment_leader("int x;"));
    }
}

#[cfg(test)]
mod editor_tests {
    use super::super::tests::{editor_with, keys, shown_message};
    use super::*;
    use crate::core::event::{Event, ServiceMessage};

    fn jobs(effects: &[Effect]) -> Vec<SearchJob> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Search(job) => Some((**job).clone()),
                _ => None,
            })
            .collect()
    }

    fn counts(effects: &[Effect]) -> Vec<SearchJob> {
        jobs(effects)
            .into_iter()
            .filter(|job| matches!(job.kind, SearchJobKind::Count { .. }))
            .collect()
    }

    fn cursor(editor: &Editor) -> (usize, usize) {
        let pos = editor.window().cursor();
        (pos.line.get(), pos.col.get())
    }

    #[test]
    fn star_finds_punctuation_with_angle_brackets() {
        // Finding M-2: `<=` became `\<=`, which is rejected, and the last search was lost.
        // No keyword follows on the line, so `*` takes the punctuation (`:help star`).
        let (mut editor, _) = editor_with("x <=\nz <=", 80, 24);
        let _ = keys(&mut editor, "/x<CR>3|*");
        assert_eq!(cursor(&editor), (1, 2));
        assert_eq!(
            editor.search.last.as_ref().map(|l| l.pattern.as_str()),
            Some("<=")
        );
        let _ = keys(&mut editor, "#");
        assert_eq!(cursor(&editor), (0, 2));
    }

    #[test]
    fn a_search_asks_for_a_count_and_shows_it_with_its_message() {
        let (mut editor, _) = editor_with("a x b x c x", 80, 24);
        let effects = keys(&mut editor, "/x<CR>");
        let jobs = counts(&effects);
        let [job] = jobs.as_slice() else {
            panic!("one count job: {jobs:?}");
        };
        assert_eq!(
            job.kind,
            SearchJobKind::Count {
                limit: SEARCH_COUNT_LIMIT
            }
        );
        assert_eq!(job.cursor, 2);
        assert_eq!(editor.search_count(), None);
        let outcome = crate::core::search::run_job(job, &|| false).expect("not cancelled");
        let _ = editor.handle(Event::Service(ServiceMessage::SearchDone {
            id: job.id,
            outcome,
        }));
        assert_eq!(editor.search_count(), Some("[1/3]"));
        // A newer message hides it.
        let _ = keys(&mut editor, ":zzz<CR>");
        assert_eq!(editor.search_count(), None);
    }

    #[test]
    fn a_result_for_an_older_job_is_ignored() {
        let (mut editor, _) = editor_with("a x b x c x", 80, 24);
        let first = counts(&keys(&mut editor, "/x<CR>"));
        let _second = counts(&keys(&mut editor, "n"));
        let _ = editor.handle(Event::Service(ServiceMessage::SearchDone {
            id: first[0].id,
            outcome: SearchOutcome::Count {
                current: 1,
                total: 3,
                complete: true,
            },
        }));
        assert_eq!(editor.search_count(), None);
    }

    #[test]
    fn counts_past_the_limit_are_shown_as_more_than_it() {
        let (mut editor, _) = editor_with("a x", 80, 24);
        let job = counts(&keys(&mut editor, "/x<CR>"))[0].clone();
        let _ = editor.handle(Event::Service(ServiceMessage::SearchDone {
            id: job.id,
            outcome: SearchOutcome::Count {
                current: SEARCH_COUNT_LIMIT,
                total: SEARCH_COUNT_LIMIT,
                complete: false,
            },
        }));
        assert_eq!(editor.search_count(), Some("[>9999/>9999]"));
    }

    #[test]
    fn incsearch_previews_the_match_and_escape_restores_the_cursor() {
        let (mut editor, _) = editor_with("one\ntwo\nthree", 80, 24);
        let effects = keys(&mut editor, "/th");
        let previews = jobs(&effects);
        assert_eq!(previews.len(), 2, "one job per typed character");
        let job = previews.last().cloned().expect("a preview");
        assert_eq!(
            job.kind,
            SearchJobKind::Preview {
                forward: true,
                wrap: true
            }
        );
        let outcome = crate::core::search::run_job(&job, &|| false).expect("not cancelled");
        let _ = editor.handle(Event::Service(ServiceMessage::SearchDone {
            id: job.id,
            outcome,
        }));
        assert_eq!(cursor(&editor), (2, 0));
        let start = Position::new(LineIdx::new(2), ByteCol::new(0));
        let end = Position::new(LineIdx::new(2), ByteCol::new(2));
        assert_eq!(editor.search_preview(), Some((start, end)));
        let _ = keys(&mut editor, "<Esc>");
        assert_eq!(cursor(&editor), (0, 0));
        assert_eq!(editor.search_preview(), None);
    }

    #[test]
    fn incsearch_keeps_the_cursor_on_a_character_for_an_end_of_line_match() {
        // Regression (review C-1): previewing `/$` put the cursor past the end of the line.
        let (mut editor, _) = editor_with("one\ntwo", 80, 24);
        let effects = keys(&mut editor, "/$");
        let job = jobs(&effects).last().cloned().expect("a preview");
        let outcome = crate::core::search::run_job(&job, &|| false).expect("not cancelled");
        let _ = editor.handle(Event::Service(ServiceMessage::SearchDone {
            id: job.id,
            outcome,
        }));
        assert!(editor.cursor_is_valid());
        assert_eq!(cursor(&editor), (0, 2));
        let end = Position::new(LineIdx::new(0), ByteCol::new(3));
        assert_eq!(editor.search_preview(), Some((end, end)));
        let _ = keys(&mut editor, "<Esc>");
        assert_eq!(cursor(&editor), (0, 0));
    }

    #[test]
    fn incsearch_enter_searches_from_where_the_prompt_opened() {
        let (mut editor, _) = editor_with("ab ab ab", 80, 24);
        let job = jobs(&keys(&mut editor, "/ab")).pop().expect("a preview");
        let outcome = crate::core::search::run_job(&job, &|| false).expect("not cancelled");
        let _ = editor.handle(Event::Service(ServiceMessage::SearchDone {
            id: job.id,
            outcome,
        }));
        assert_eq!(cursor(&editor), (0, 3));
        let _ = keys(&mut editor, "<CR>");
        assert_eq!(cursor(&editor), (0, 3));
    }

    #[test]
    fn without_incsearch_no_preview_is_asked_for() {
        let (mut editor, _) = editor_with("one", 80, 24);
        let _ = keys(&mut editor, ":set nois<CR>");
        assert!(jobs(&keys(&mut editor, "/on")).is_empty());
    }

    #[test]
    fn nohlsearch_hides_the_highlight_until_the_next_search() {
        let (mut editor, _) = editor_with("a x b x", 80, 24);
        let _ = keys(&mut editor, ":set hls<CR>/x<CR>");
        assert!(editor.search_highlight().is_some());
        let _ = keys(&mut editor, ":noh<CR>");
        assert!(editor.search_highlight().is_none());
        let _ = keys(&mut editor, "n");
        assert!(editor.search_highlight().is_some());
        let _ = keys(&mut editor, ":set nohls<CR>");
        assert!(editor.search_highlight().is_none());
    }

    #[test]
    fn the_search_text_is_kept_current_through_edits() {
        let (mut editor, _) = editor_with("one two", 80, 24);
        let _ = keys(&mut editor, "/two<CR>");
        assert_eq!(cursor(&editor), (0, 4));
        let _ = keys(&mut editor, "0ithree <Esc>0/two<CR>");
        assert_eq!(cursor(&editor), (0, 10));
        let _ = keys(&mut editor, "u0/two<CR>");
        assert_eq!(cursor(&editor), (0, 4));
    }

    #[test]
    fn invalid_patterns_are_reported() {
        let (mut editor, _) = editor_with("a", 80, 24);
        let _ = keys(&mut editor, r"/\h<CR>");
        let message = shown_message(&editor).unwrap_or_default();
        assert!(message.contains(r"\h is not supported"), "{message}");
        let _ = keys(&mut editor, "/(a<CR>");
        let message = shown_message(&editor).unwrap_or_default();
        assert!(
            message.starts_with("guru: invalid pattern (a: "),
            "{message}"
        );
    }
}
