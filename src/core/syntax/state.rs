//! A buffer's syntax state (design §9.2, §9.3, plan M3.2, M3.3).
//!
//! The core owns each buffer's [`BufferSyntax`]. After every change it applies the change to
//! its tree, which keeps the tree aligned with the text, and once an event is handled it asks
//! the syntax worker for a new parse of the newest revision ([`ParseJob`]). The worker sends back a tree tagged with the
//! revision it parsed. A tree for the newest revision replaces the core's at once; one for an
//! older revision, which arrives when the text changed while the worker parsed, is brought up
//! to date with the edits made since, so that a long first parse is never wasted. Results of
//! an earlier grammar, or older than the edits the state still keeps, are dropped.
//!
//! Highlights are cached per line for the revision and tree they were computed with. When a
//! frame runs out of time, lines not yet highlighted show the spans they had before the last
//! change, or none, and the worker highlights them ([`HighlightJob`]).

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use super::highlight::{HighlightSpan, LineHighlights, highlight_lines};
use super::language::{Injections, LanguageDef, Languages};
use super::tree::SyntaxTree;
use super::{Grammar, SyntaxError};
use crate::core::buffer::{BufferId, Revision};
use crate::core::text::{ChangeRecord, LineIdx, Text};

/// The most edits a state keeps for bringing an older tree up to date.
const MAX_EDITS: usize = 10_000;

/// The most lines a highlight cache keeps.
const MAX_CACHED_LINES: usize = 10_000;

/// When tree-sitter is used (design §9.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntaxLimits {
    /// Files larger than this many bytes show as plain text.
    pub max_bytes: usize,
    /// Files with a line longer than this many bytes show as plain text.
    pub max_line_bytes: usize,
    /// A parse that takes longer stops, and the file shows as plain text.
    pub parse_timeout: Duration,
}

impl Default for SyntaxLimits {
    fn default() -> Self {
        Self {
            max_bytes: 10 * 1024 * 1024,
            max_line_bytes: 20_000,
            parse_timeout: Duration::from_secs(10),
        }
    }
}

/// Why a buffer shows as plain text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntaxOff {
    /// Its file type has no grammar, or it has no file type.
    NoGrammar,
    /// It is larger than [`SyntaxLimits::max_bytes`].
    TooLarge {
        /// Its size.
        bytes: usize,
        /// The limit.
        limit: usize,
    },
    /// A line is longer than [`SyntaxLimits::max_line_bytes`].
    LineTooLong {
        /// The line, from 0.
        line: usize,
        /// Its length in bytes.
        bytes: usize,
        /// The limit.
        limit: usize,
    },
    /// Parsing took longer than [`SyntaxLimits::parse_timeout`].
    TimedOut,
    /// The grammar cannot be used.
    Failed(SyntaxError),
}

impl SyntaxOff {
    /// The message that says why, or `None` when nothing needs saying.
    #[must_use]
    pub fn message(&self) -> Option<String> {
        match self {
            SyntaxOff::NoGrammar => None,
            SyntaxOff::TooLarge { bytes, limit } => Some(format!(
                "syntax highlighting is off: the file has {bytes} bytes, more than {limit}"
            )),
            SyntaxOff::LineTooLong { line, bytes, limit } => Some(format!(
                "syntax highlighting is off: line {} has {bytes} bytes, more than {limit}",
                line + 1
            )),
            SyntaxOff::TimedOut => {
                Some("syntax highlighting is off: parsing took too long".to_string())
            }
            SyntaxOff::Failed(error) => Some(format!("syntax highlighting is off: {error}")),
        }
    }
}

/// What the jobs a state makes need to know about its buffer.
#[derive(Debug, Clone, Copy)]
pub struct JobContext<'a> {
    /// The buffer.
    pub buffer: BufferId,
    /// The languages, for injections.
    pub languages: &'a Arc<Languages>,
    /// The limits.
    pub limits: &'a SyntaxLimits,
    /// The buffer's language (its 'filetype'), whose rules say what the text injects; for
    /// `None`, or a language of another grammar, the grammar's own language says
    /// ([`Languages::grammar_injections`]).
    pub language: Option<&'a LanguageDef>,
}

/// A request to parse a buffer, for the syntax worker.
#[derive(Debug, Clone, PartialEq)]
pub struct ParseJob {
    /// The buffer.
    pub buffer: BufferId,
    /// Which grammar setting of the buffer it belongs to.
    pub generation: u64,
    /// The revision of the text.
    pub revision: Revision,
    /// The grammar.
    pub grammar: Grammar,
    /// Which languages the buffer's language lets the text inject.
    pub injections: Injections,
    /// The text.
    pub text: Text,
    /// The previous tree, edited to match the text.
    pub tree: Option<SyntaxTree>,
    /// The languages, for injections.
    pub languages: Arc<Languages>,
    /// How long the parse may take.
    pub timeout: Duration,
}

impl ParseJob {
    /// Returns `true` if the job only reparses what changed; a newer job for the same buffer
    /// may then stop it, since starting again costs little.
    #[must_use]
    pub fn is_incremental(&self) -> bool {
        self.tree.is_some()
    }
}

/// Why the syntax worker sent no tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseFailure {
    /// A newer job replaced it.
    Stale,
    /// It took longer than the job allowed.
    TimedOut,
    /// The grammar cannot be used.
    Grammar(SyntaxError),
}

/// What the syntax worker sends back for a [`ParseJob`].
#[derive(Debug, Clone, PartialEq)]
pub struct SyntaxResult {
    /// The buffer.
    pub buffer: BufferId,
    /// The job's generation.
    pub generation: u64,
    /// The revision it parsed.
    pub revision: Revision,
    /// The tree, or why there is none.
    pub tree: Result<SyntaxTree, ParseFailure>,
}

/// A request to highlight lines that a frame had no time for, for the syntax worker.
#[derive(Debug, Clone, PartialEq)]
pub struct HighlightJob {
    /// The buffer.
    pub buffer: BufferId,
    /// The job's generation.
    pub generation: u64,
    /// The revision of the text.
    pub revision: Revision,
    /// The version of the tree.
    pub version: u64,
    /// The tree.
    pub tree: SyntaxTree,
    /// The text.
    pub text: Text,
    /// The lines.
    pub lines: Range<usize>,
}

/// Highlights cached for one revision and tree version.
#[derive(Debug, Clone, Default)]
struct HighlightCache {
    revision: Revision,
    version: u64,
    lines: HashMap<usize, Arc<[HighlightSpan]>>,
    /// The spans from before the last change, shown until the new ones are ready.
    previous: HashMap<usize, Arc<[HighlightSpan]>>,
    /// Lines handed to the worker for this revision and version.
    requested: Vec<Range<usize>>,
}

/// What the syntax worker sends back for a [`HighlightJob`].
#[derive(Debug, Clone, PartialEq)]
pub struct HighlightResult {
    /// The buffer.
    pub buffer: BufferId,
    /// The job's generation.
    pub generation: u64,
    /// The job's revision.
    pub revision: Revision,
    /// The job's tree version.
    pub version: u64,
    /// The highlights.
    pub highlights: LineHighlights,
}

/// A buffer's syntax state.
#[derive(Debug, Clone, Default)]
pub struct BufferSyntax {
    grammar: Option<Grammar>,
    off: Option<SyntaxOff>,
    generation: u64,
    tree: Option<SyntaxTree>,
    /// The revision the tree was parsed at; edits after it have been applied to it.
    parsed: Option<Revision>,
    /// The revision of the last job made.
    requested: Option<Revision>,
    /// The oldest revision a result can be brought up to date from.
    base: Revision,
    /// Changes after `base`, with the revision each made.
    edits: Vec<(Revision, ChangeRecord)>,
    /// Bumped whenever the tree changes.
    version: u64,
    cache: HighlightCache,
}

impl BufferSyntax {
    /// The grammar, if highlighting is on.
    #[must_use]
    pub fn grammar(&self) -> Option<Grammar> {
        self.grammar.filter(|_| self.off.is_none())
    }

    /// Why the buffer shows as plain text, if it does.
    #[must_use]
    pub fn off(&self) -> Option<&SyntaxOff> {
        self.off.as_ref()
    }

    /// The tree, aligned with the newest text.
    #[must_use]
    pub fn tree(&self) -> Option<&SyntaxTree> {
        self.tree.as_ref().filter(|_| self.off.is_none())
    }

    /// The version of the tree, which changes whenever the tree does.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Returns `true` if no grammar was set since the state was made or reset.
    #[must_use]
    pub fn is_unset(&self) -> bool {
        self.grammar.is_none() && self.off.is_none()
    }

    /// The current generation, which results must carry.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Starts highlighting `text` at `revision` with `grammar`, or stops when it is `None`.
    /// Whatever was parsed before is dropped; [`BufferSyntax::job`] then asks for a parse.
    pub fn set_grammar(
        &mut self,
        grammar: Option<Grammar>,
        text: &Text,
        revision: Revision,
        limits: &SyntaxLimits,
    ) {
        self.generation += 1;
        self.version += 1;
        self.grammar = grammar;
        self.tree = None;
        self.parsed = None;
        self.requested = None;
        self.base = revision;
        self.edits.clear();
        self.cache = HighlightCache::default();
        self.off = match grammar {
            None => Some(SyntaxOff::NoGrammar),
            Some(grammar) => match grammar.syntax() {
                Err(error) => Some(SyntaxOff::Failed(error)),
                Ok(_) => over_limits(text, 0..text.len_lines(), limits),
            },
        };
    }

    /// Forgets everything, for a buffer whose text was replaced wholesale; highlighting is
    /// off until a grammar is set again.
    pub fn reset(&mut self) {
        *self = BufferSyntax {
            generation: self.generation + 1,
            version: self.version + 1,
            ..BufferSyntax::default()
        };
    }

    /// Applies the changes that made `revision` to the tree, which keeps it aligned with the
    /// text until the next parse. When the text grows past the limits, highlighting stops;
    /// the result is `true` then, and [`BufferSyntax::off`] says why.
    pub fn edited(
        &mut self,
        records: &[ChangeRecord],
        text: &Text,
        revision: Revision,
        limits: &SyntaxLimits,
    ) -> bool {
        if self.off.is_some() || self.grammar.is_none() {
            return false;
        }
        if let Some(tree) = &mut self.tree {
            for record in records {
                tree.edit(record);
            }
        }
        self.version += 1;
        self.edits
            .extend(records.iter().map(|record| (revision, *record)));
        if self.edits.len() > MAX_EDITS {
            let drop = self.edits.len() - MAX_EDITS;
            if let Some(&(last_dropped, _)) = self.edits.get(drop - 1) {
                self.base = last_dropped;
            }
            self.edits.drain(..drop);
        }
        // Only the changed lines can have grown too long.
        let first = records
            .iter()
            .map(|r| r.start.line.get())
            .min()
            .unwrap_or(0);
        let last = records
            .iter()
            .map(|r| r.new_end.line.get())
            .max()
            .unwrap_or(0);
        if let Some(off) = over_limits(text, first..last + 1, limits) {
            self.disable(off);
            return true;
        }
        false
    }

    /// Returns a job to parse the text at `revision`, unless highlighting is off, a job for
    /// that revision was already made, or the first parse still runs: its tree is brought up
    /// to date with the edits made since, and the next job then reparses only what changed,
    /// where a second parse from nothing would repeat the first.
    pub fn job(
        &mut self,
        text: &Text,
        revision: Revision,
        context: JobContext<'_>,
    ) -> Option<ParseJob> {
        if self.off.is_some()
            || self.requested == Some(revision)
            || (self.tree.is_none() && self.requested.is_some())
        {
            return None;
        }
        let grammar = self.grammar?;
        self.requested = Some(revision);
        let injections = match context.language {
            Some(language) if language.grammar() == Some(grammar) => language.injections().clone(),
            _ => context.languages.grammar_injections(grammar),
        };
        Some(ParseJob {
            buffer: context.buffer,
            generation: self.generation,
            revision,
            grammar,
            injections,
            text: text.clone(),
            tree: self.tree.clone(),
            languages: Arc::clone(context.languages),
            timeout: context.limits.parse_timeout,
        })
    }

    /// Takes a result from the syntax worker. Returns `true` if the tree changed, and turns
    /// highlighting off when parsing failed; [`BufferSyntax::off`] then says why.
    pub fn parsed(&mut self, result: SyntaxResult) -> bool {
        if result.generation != self.generation || self.off.is_some() {
            return false;
        }
        // A first parse that brings no tree lets the next job start over.
        let first = self.tree.is_none();
        let mut tree = match result.tree {
            Ok(tree) => tree,
            Err(ParseFailure::Stale) => {
                if first {
                    self.requested = None;
                }
                return false;
            }
            Err(ParseFailure::TimedOut) => {
                self.disable(SyntaxOff::TimedOut);
                return true;
            }
            Err(ParseFailure::Grammar(error)) => {
                self.disable(SyntaxOff::Failed(error));
                return true;
            }
        };
        if result.revision < self.base || self.parsed.is_some_and(|p| result.revision < p) {
            if first {
                self.requested = None;
            }
            return false;
        }
        for (_, record) in self.edits.iter().filter(|(r, _)| *r > result.revision) {
            tree.edit(record);
        }
        self.edits.retain(|(r, _)| *r > result.revision);
        self.base = result.revision;
        self.parsed = Some(result.revision);
        self.tree = Some(tree);
        self.version += 1;
        true
    }

    fn disable(&mut self, off: SyntaxOff) {
        self.off = Some(off);
        self.tree = None;
        self.edits.clear();
        self.generation += 1;
        self.version += 1;
        self.cache = HighlightCache::default();
    }

    /// The highlights of `line`, if any are known: those of the newest text and tree, or
    /// those from before the last change while the new ones are not ready.
    #[must_use]
    pub fn spans(&self, line: usize) -> Option<&[HighlightSpan]> {
        if self.off.is_some() {
            return None;
        }
        self.cache
            .lines
            .get(&line)
            .or_else(|| self.cache.previous.get(&line))
            .map(|spans| &spans[..])
    }

    /// Highlights the lines of `lines` that are not cached for `revision`, asking `stop`
    /// now and then whether the frame's time is up. Returns a job for the lines that got no
    /// time, if any.
    pub fn prepare(
        &mut self,
        buffer: BufferId,
        text: &Text,
        revision: Revision,
        lines: Range<usize>,
        stop: &mut dyn FnMut() -> bool,
    ) -> Option<HighlightJob> {
        let tree = self.tree.as_ref().filter(|_| self.off.is_none())?;
        if (self.cache.revision, self.cache.version) != (revision, self.version) {
            let old = std::mem::take(&mut self.cache.lines);
            if !old.is_empty() {
                self.cache.previous = old;
            }
            self.cache.revision = revision;
            self.cache.version = self.version;
            self.cache.requested.clear();
        }
        if self.cache.lines.len() > MAX_CACHED_LINES {
            self.cache.lines.retain(|l, _| lines.contains(l));
            self.cache.previous.clear();
        }
        let end = lines.end.min(text.len_lines());
        let mut missing = lines.start..lines.start;
        for line in lines.start..end {
            if self.cache.lines.contains_key(&line) {
                continue;
            }
            if missing.is_empty() {
                missing = line..line + 1;
            } else {
                missing.end = line + 1;
            }
        }
        if missing.is_empty() {
            return None;
        }
        if self
            .cache
            .requested
            .iter()
            .any(|r| r.start <= missing.start && missing.end <= r.end)
        {
            return None;
        }
        let found = highlight_lines(
            tree,
            text,
            LineIdx::new(missing.start)..LineIdx::new(missing.end),
            stop,
        );
        if found.complete {
            self.store(found);
            return None;
        }
        self.cache.requested.push(missing.clone());
        Some(HighlightJob {
            buffer,
            generation: self.generation,
            revision,
            version: self.version,
            tree: tree.clone(),
            text: text.clone(),
            lines: missing,
        })
    }

    /// Takes highlights the syntax worker computed. Returns `true` if they were stored, which
    /// they are only if neither the text nor the tree changed since the job was made.
    pub fn highlighted(&mut self, result: HighlightResult) -> bool {
        if result.generation != self.generation
            || (self.cache.revision, self.cache.version) != (result.revision, result.version)
        {
            return false;
        }
        self.store(result.highlights);
        true
    }

    fn store(&mut self, highlights: LineHighlights) {
        for (offset, spans) in highlights.lines.into_iter().enumerate() {
            self.cache
                .lines
                .insert(highlights.first + offset, Arc::from(spans));
        }
    }
}

/// Checks the size of the text and the length of `lines` against the limits.
fn over_limits(text: &Text, lines: Range<usize>, limits: &SyntaxLimits) -> Option<SyntaxOff> {
    let bytes = text.len_bytes();
    if bytes > limits.max_bytes {
        return Some(SyntaxOff::TooLarge {
            bytes,
            limit: limits.max_bytes,
        });
    }
    // A text with no line that long cannot have one.
    if bytes <= limits.max_line_bytes {
        return None;
    }
    for line in lines.start..lines.end.min(text.len_lines()) {
        let length = text.line_len(LineIdx::new(line)).unwrap_or(0);
        if length > limits.max_line_bytes {
            return Some(SyntaxOff::LineTooLong {
                line,
                bytes: length,
                limit: limits.max_line_bytes,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::syntax::{Parsers, parse, parse_with_injections};
    use crate::core::text::{ByteIdx, Edit, Transaction};

    fn context<'a>(languages: &'a Arc<Languages>, limits: &'a SyntaxLimits) -> JobContext<'a> {
        JobContext {
            buffer: BufferId::default(),
            languages,
            limits,
            language: None,
        }
    }

    fn run(job: &ParseJob) -> SyntaxResult {
        SyntaxResult {
            buffer: job.buffer,
            generation: job.generation,
            revision: job.revision,
            tree: parse_with_injections(
                &mut Parsers::default(),
                &job.text,
                job.grammar,
                &job.injections,
                job.tree.as_ref(),
                &job.languages,
                &mut || false,
            )
            .map_err(|_| ParseFailure::Stale),
        }
    }

    fn insert(text: &mut Text, at: usize, s: &str) -> Vec<ChangeRecord> {
        let transaction = Transaction::single(Edit::insert(ByteIdx::new(at), s));
        text.apply(&transaction)
            .expect("applies")
            .records()
            .to_vec()
    }

    fn sexp(state: &BufferSyntax) -> Option<String> {
        state
            .tree()
            .and_then(SyntaxTree::root)
            .map(|t| t.root_node().to_sexp())
    }

    fn fresh(text: &Text) -> String {
        parse(
            &mut Parsers::default(),
            text,
            Grammar::Rust,
            None,
            &Languages::default(),
            &mut || false,
        )
        .expect("parses")
        .root()
        .map(|t| t.root_node().to_sexp())
        .unwrap_or_default()
    }

    #[test]
    fn a_job_carries_the_injection_rules_of_the_buffers_language() {
        // Regression (M3 review H-4): the worker looked the rules up by grammar, in name
        // order, so that `injections` set for `javascriptreact` never applied (`javascript`,
        // with the same grammar, comes first).
        use crate::core::syntax::{Injections, LanguageConfig};
        if !Grammar::JavaScript.is_built_in() {
            return;
        }
        let css = Injections::Only(vec!["css".to_string()]);
        let languages = Arc::new(Languages::new(&[LanguageConfig {
            name: "javascriptreact".to_string(),
            injections: Some(css.clone()),
            ..LanguageConfig::default()
        }]));
        let limits = SyntaxLimits::default();
        let text = Text::from("let x = 1;\n");
        let job = |language: Option<&str>| {
            let mut state = BufferSyntax::default();
            state.set_grammar(
                Some(Grammar::JavaScript),
                &text,
                Revision::default(),
                &limits,
            );
            let context = JobContext {
                language: language.and_then(|name| languages.get(name)),
                ..context(&languages, &limits)
            };
            state
                .job(&text, Revision::default(), context)
                .expect("a job")
                .injections
        };
        assert_eq!(job(Some("javascriptreact")), css);
        assert_eq!(job(Some("javascript")), Injections::None);
        // A language of another grammar, or none: the grammar's own language's rules.
        assert_eq!(job(Some("rust")), Injections::None);
        assert_eq!(job(None), Injections::None);
    }

    #[test]
    fn a_result_for_the_newest_revision_is_installed() {
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let limits = SyntaxLimits::default();
        let languages = Arc::new(Languages::default());
        let text = Text::from("fn a() {}\n");
        let mut state = BufferSyntax::default();
        state.set_grammar(Some(Grammar::Rust), &text, Revision::default(), &limits);
        let job = state
            .job(&text, Revision::default(), context(&languages, &limits))
            .expect("a job");
        // One job per revision.
        assert!(
            state
                .job(&text, Revision::default(), context(&languages, &limits))
                .is_none()
        );
        assert!(state.parsed(run(&job)));
        assert_eq!(sexp(&state), Some(fresh(&text)));
        // Starting over forgets the tree.
        state.reset();
        assert!(state.tree().is_none());
        assert!(
            state
                .job(&text, Revision::default(), context(&languages, &limits))
                .is_none()
        );
        assert!(!state.parsed(run(&job)));
    }

    #[test]
    fn an_older_result_is_brought_up_to_date_with_later_edits() {
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let limits = SyntaxLimits::default();
        let languages = Arc::new(Languages::default());
        let mut text = Text::from("fn a() {}\n");
        let mut state = BufferSyntax::default();
        let r0 = Revision::default();
        state.set_grammar(Some(Grammar::Rust), &text, r0, &limits);
        let first = state
            .job(&text, r0, context(&languages, &limits))
            .expect("a job");
        // The text changes while the first parse runs. Regression (M3 review H-3): a second
        // parse from nothing followed the first, and repeated it.
        let records = insert(&mut text, 0, "struct S;\n");
        let r1 = r0.next();
        assert!(!state.edited(&records, &text, r1, &limits));
        assert!(state.job(&text, r1, context(&languages, &limits)).is_none());
        assert!(state.parsed(run(&first)));
        // The old tree, edited: the struct is not parsed yet, but the function moved.
        let root = state.tree().and_then(SyntaxTree::root).expect("a tree");
        let function = root.root_node().child(0).expect("a child");
        assert_eq!(function.kind(), "function_item");
        assert_eq!(function.start_byte(), 10);
        // The second parse reparses what changed, and brings it up to date.
        let second = state
            .job(&text, r1, context(&languages, &limits))
            .expect("a job");
        assert_eq!(second.revision, r1);
        assert!(second.is_incremental());
        assert!(state.parsed(run(&second)));
        assert_eq!(sexp(&state), Some(fresh(&text)));
    }

    #[test]
    fn stale_and_foreign_results_are_dropped() {
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let limits = SyntaxLimits::default();
        let languages = Arc::new(Languages::default());
        let mut text = Text::from("fn a() {}\n");
        let mut state = BufferSyntax::default();
        let r0 = Revision::default();
        state.set_grammar(Some(Grammar::Rust), &text, r0, &limits);
        let initial = state
            .job(&text, r0, context(&languages, &limits))
            .expect("a job");
        assert!(state.parsed(run(&initial)));
        let records = insert(&mut text, 0, "x");
        let r1 = r0.next();
        assert!(!state.edited(&records, &text, r1, &limits));
        let first = state
            .job(&text, r1, context(&languages, &limits))
            .expect("a job");
        let records = insert(&mut text, 0, "y");
        let r2 = r1.next();
        assert!(!state.edited(&records, &text, r2, &limits));
        let second = state
            .job(&text, r2, context(&languages, &limits))
            .expect("a job");
        // The newer result arrives first; the older one is then dropped.
        assert!(state.parsed(run(&second)));
        let version = state.version();
        assert!(!state.parsed(run(&first)));
        assert_eq!(state.version(), version);
        // A result for a grammar set before is dropped.
        state.set_grammar(Some(Grammar::Rust), &text, r2, &limits);
        assert!(!state.parsed(run(&second)));
        // A stopped job changes nothing, and a first parse that brings no tree lets the next
        // job start over.
        let job = state
            .job(&text, r2, context(&languages, &limits))
            .expect("a job");
        let records = insert(&mut text, 0, "z");
        let r3 = r2.next();
        assert!(!state.edited(&records, &text, r3, &limits));
        assert!(state.job(&text, r3, context(&languages, &limits)).is_none());
        assert!(!state.parsed(SyntaxResult {
            buffer: job.buffer,
            generation: job.generation,
            revision: job.revision,
            tree: Err(ParseFailure::Stale),
        }));
        let again = state
            .job(&text, r3, context(&languages, &limits))
            .expect("a job");
        assert!(!again.is_incremental());
        assert!(state.parsed(run(&again)));
        assert_eq!(sexp(&state), Some(fresh(&text)));
    }

    #[test]
    fn size_and_line_limits_turn_highlighting_off() {
        let limits = SyntaxLimits {
            max_bytes: 100,
            max_line_bytes: 20,
            parse_timeout: Duration::from_secs(1),
        };
        let languages = Arc::new(Languages::default());
        let mut state = BufferSyntax::default();
        let big = Text::from("x\n".repeat(60).as_str());
        state.set_grammar(Some(Grammar::Rust), &big, Revision::default(), &limits);
        assert!(
            state
                .job(&big, Revision::default(), context(&languages, &limits))
                .is_none()
        );
        assert!(matches!(
            state.off(),
            Some(SyntaxOff::TooLarge {
                bytes: 120,
                limit: 100
            })
        ));
        assert!(state.off().and_then(SyntaxOff::message).is_some());

        let long = Text::from(format!("short\n{}\n", "y".repeat(30)).as_str());
        state.set_grammar(Some(Grammar::Rust), &long, Revision::default(), &limits);
        if Grammar::Rust.is_built_in() {
            assert_eq!(
                state.off(),
                Some(&SyntaxOff::LineTooLong {
                    line: 1,
                    bytes: 30,
                    limit: 20
                })
            );
        }

        // A line that grows too long while editing turns highlighting off.
        let mut text = Text::from("ok\n");
        state.set_grammar(Some(Grammar::Rust), &text, Revision::default(), &limits);
        let job = state.job(&text, Revision::default(), context(&languages, &limits));
        if Grammar::Rust.is_built_in() {
            assert!(job.is_some());
            let records = insert(&mut text, 0, &"z".repeat(25));
            let r1 = Revision::default().next();
            assert!(state.edited(&records, &text, r1, &limits));
            assert!(state.job(&text, r1, context(&languages, &limits)).is_none());
            assert!(matches!(
                state.off(),
                Some(SyntaxOff::LineTooLong { line: 0, .. })
            ));
        }

        // No grammar: plain text, with nothing to say.
        state.set_grammar(None, &text, Revision::default(), &limits);
        assert_eq!(state.off(), Some(&SyntaxOff::NoGrammar));
        assert_eq!(state.off().and_then(SyntaxOff::message), None);
    }

    #[test]
    fn a_timed_out_parse_turns_highlighting_off() {
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let text = Text::from("fn a() {}\n");
        let mut state = BufferSyntax::default();
        let limits = SyntaxLimits::default();
        state.set_grammar(Some(Grammar::Rust), &text, Revision::default(), &limits);
        let job = state
            .job(
                &text,
                Revision::default(),
                context(&Arc::new(Languages::default()), &limits),
            )
            .expect("a job");
        assert!(state.parsed(SyntaxResult {
            buffer: job.buffer,
            generation: job.generation,
            revision: job.revision,
            tree: Err(ParseFailure::TimedOut),
        }));
        assert_eq!(state.off(), Some(&SyntaxOff::TimedOut));
        assert!(state.tree().is_none());
    }

    #[test]
    fn highlights_are_cached_and_fall_back_to_the_previous_ones() {
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let limits = SyntaxLimits::default();
        let languages = Arc::new(Languages::default());
        let mut text = Text::from("fn a() {}\nfn b() {}\n");
        let mut state = BufferSyntax::default();
        let r0 = Revision::default();
        state.set_grammar(Some(Grammar::Rust), &text, r0, &limits);
        let job = state
            .job(&text, r0, context(&languages, &limits))
            .expect("a job");
        assert!(state.parsed(run(&job)));
        assert!(
            state
                .prepare(BufferId::default(), &text, r0, 0..2, &mut || false)
                .is_none()
        );
        let before = state.spans(1).map(<[HighlightSpan]>::to_vec);
        assert!(before.as_ref().is_some_and(|s| !s.is_empty()));

        // After a change, a frame out of time shows the old spans and asks the worker.
        let records = insert(&mut text, 0, "// x\n");
        let r1 = r0.next();
        assert!(!state.edited(&records, &text, r1, &limits));
        let job = state.job(&text, r1, context(&languages, &limits));
        assert!(state.parsed(run(&job.expect("a job"))));
        let job = state
            .prepare(BufferId::default(), &text, r1, 0..3, &mut || true)
            .expect("a highlight job");
        assert_eq!(job.lines, 0..3);
        assert_eq!(state.spans(1).map(<[HighlightSpan]>::to_vec), before);
        // Asking again for the same lines sends no second job.
        assert!(
            state
                .prepare(BufferId::default(), &text, r1, 0..3, &mut || true)
                .is_none()
        );
        // The worker's result is stored.
        let found = highlight_lines(
            &job.tree,
            &job.text,
            LineIdx::new(0)..LineIdx::new(3),
            &mut || false,
        );
        assert!(state.highlighted(HighlightResult {
            buffer: job.buffer,
            generation: job.generation,
            revision: job.revision,
            version: job.version,
            highlights: found,
        }));
        let comment = state
            .spans(0)
            .and_then(|s| s.first())
            .and_then(|s| s.key.name());
        assert_eq!(comment, Some("comment"));
        // A result for an older version is not.
        assert!(!state.highlighted(HighlightResult {
            buffer: job.buffer,
            generation: job.generation,
            revision: r0,
            version: job.version,
            highlights: LineHighlights::default(),
        }));
    }
}
