//! The fuzzy finder's data (design §14.2, plan M3.8): its sources, the items they give, what
//! picking one does, the results the matcher publishes, the preview, and where the picker is
//! drawn.
//!
//! The picker service matches items with `nucleo` off the event loop and publishes the best
//! of them ([`PickerResults`]); the editor keeps the query, the selection, and the preview,
//! and the UI draws them in the areas of [`PickerLayout`]. This module is plain data, shared
//! by the three.

use std::fmt;
use std::sync::Arc;

use contracts::*;

use crate::core::buffer::BufferId;
use crate::core::keymap::NamedAction;
use crate::core::location::Location;
use crate::core::syntax::{Grammar, HighlightSpan, Languages};

/// The most results the picker service publishes for the editor to show and scroll through.
pub const MAX_PICKER_RESULTS: usize = 500;

/// The most files the files source gives, so that a huge tree cannot exhaust memory.
pub const MAX_PICKER_FILES: usize = 300_000;

/// The most lines one live-grep query gives.
pub const MAX_GREP_RESULTS: usize = 10_000;

/// The most bytes of a file the preview reads.
pub const PREVIEW_BYTES: usize = 1024 * 1024;

/// The most results `<C-q>` sends to the quickfix list.
pub const MAX_PICKER_EXPORT: usize = 100_000;

/// What the picker picks from (design §14.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PickerSource {
    /// The files below the working directory.
    Files,
    /// The buffer list.
    Buffers,
    /// Files opened recently, in this and earlier sessions.
    Recent,
    /// Lines that contain the query, in the files below the working directory.
    Grep,
    /// Ex commands and guru's named actions.
    Commands,
    /// Help tags.
    Help,
    /// The entries of the current quickfix list.
    Quickfix,
    /// The symbols of the workspace, as a language server finds them for the query.
    Symbols,
    /// The symbols of the current buffer (`gO`).
    Outline,
    /// The code actions a language server offers at the cursor (`gra`).
    CodeActions,
    /// The agent sessions (`:Agent sessions`).
    AgentSessions,
}

impl PickerSource {
    /// Every source, in the order `:Pick` completes them.
    pub const ALL: &'static [Self] = &[
        Self::Files,
        Self::Buffers,
        Self::Recent,
        Self::Grep,
        Self::Commands,
        Self::Help,
        Self::Quickfix,
        Self::Symbols,
    ];

    /// The name `:Pick` takes.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Buffers => "buffers",
            Self::Recent => "recent",
            Self::Grep => "grep",
            Self::Commands => "commands",
            Self::Help => "help",
            Self::Quickfix => "quickfix",
            Self::Symbols => "symbols",
            Self::Outline => "outline",
            Self::CodeActions => "code actions",
            Self::AgentSessions => "agent sessions",
        }
    }

    /// The source with this name.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::picker::PickerSource;
    ///
    /// assert_eq!(PickerSource::from_name("grep"), Some(PickerSource::Grep));
    /// assert_eq!(PickerSource::from_name("symbols"), Some(PickerSource::Symbols));
    /// assert_eq!(PickerSource::from_name("nothing"), None);
    /// ```
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|s| s.name() == name)
    }

    /// The title the picker shows.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::Buffers => "Buffers",
            Self::Recent => "Recent files",
            Self::Grep => "Grep",
            Self::Commands => "Commands",
            Self::Help => "Help",
            Self::Quickfix => "Quickfix",
            Self::Symbols => "Workspace symbols",
            Self::Outline => "Symbols",
            Self::CodeActions => "Code actions",
            Self::AgentSessions => "Agent sessions",
        }
    }
}

impl fmt::Display for PickerSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What picking an item does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickTarget {
    /// Edits a file, at a line and column (both counted from 0) if given.
    File {
        /// The file.
        location: Location,
        /// The line to go to.
        line: Option<usize>,
        /// The byte column to go to on that line.
        col: Option<usize>,
    },
    /// Shows a buffer.
    Buffer(BufferId),
    /// Puts `:{command} ` on the command line, to finish and run.
    Command(String),
    /// Runs a named action.
    Action(NamedAction),
    /// Shows a help tag.
    Help(String),
    /// Goes to entry `index` (from 0) of quickfix list `list`, which is in `location` at
    /// `line` (from 0).
    Entry {
        /// The list's id ([`crate::core::quickfix::QuickfixList::id`]).
        list: u64,
        /// The entry's index.
        index: usize,
        /// Its file.
        location: Location,
        /// Its line, if it has one.
        line: Option<usize>,
    },
    /// Runs entry `index` (from 0) of the editor's list of code actions.
    CodeAction(usize),
    /// Shows agent session `n` in the agent pane.
    AgentSession(u64),
}

impl PickTarget {
    /// The file the target shows, with the line, for the preview.
    #[must_use]
    pub fn file(&self) -> Option<(&Location, Option<usize>)> {
        match self {
            Self::File { location, line, .. } | Self::Entry { location, line, .. } => {
                Some((location, *line))
            }
            _ => None,
        }
    }
}

/// One item to pick from: the text matched and shown, and what picking it does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerItem {
    /// The text the query is matched against and the list shows.
    pub text: String,
    /// What picking it does.
    pub target: PickTarget,
}

/// Where the items of a picker come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerFeed {
    /// Items the editor has (buffers, recent files, commands, help tags).
    Items(Vec<PickerItem>),
    /// The files below `root`, listed by the picker service.
    Files {
        /// The directory listed.
        root: Location,
        /// `git ls-files` may list them where no local walk is possible (a trusted project,
        /// design A12).
        trusted: bool,
    },
    /// The lines that contain the query, in the files below `root`, searched for again on
    /// each change of the query.
    Grep {
        /// The directory searched.
        root: Location,
    },
}

/// An item among the results, with the characters of its text that matched the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedItem {
    /// The item.
    pub item: PickerItem,
    /// The indices of the matched characters (`char`s, not bytes), in order.
    pub matched: Vec<u32>,
}

/// The best results of a picker, as the picker service publishes them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PickerResults {
    /// The picker they belong to.
    pub id: u64,
    /// The best matches, best first; at most [`MAX_PICKER_RESULTS`].
    pub items: Vec<PickedItem>,
    /// How many items match.
    pub matched: u32,
    /// How many items there are.
    pub total: u32,
    /// The items are still coming, or the matcher is still working.
    pub running: bool,
    /// Why the source gave nothing more, if it failed or stopped early.
    pub note: Option<String>,
}

/// A request for the preview of a file.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewRequest {
    /// The picker it is for.
    pub id: u64,
    /// The file.
    pub location: Location,
    /// The line to show, counted from 0.
    pub line: Option<usize>,
    /// The grammar to highlight it with.
    pub grammar: Option<Grammar>,
    /// The languages, for injections.
    pub languages: Arc<Languages>,
}

/// Some lines of a file, highlighted, for the picker's preview.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Preview {
    /// The picker it is for.
    pub id: u64,
    /// The file; `None` for a buffer's preview.
    pub location: Option<Location>,
    /// The number of the first line shown, counted from 0.
    pub first_line: usize,
    /// The lines.
    pub lines: Vec<String>,
    /// The highlighted parts of each line.
    pub spans: Vec<Vec<HighlightSpan>>,
    /// The line to mark, counted from 0 in the file.
    pub target: Option<usize>,
    /// What to show instead of the text (a binary file, or why it could not be read).
    pub note: Option<String>,
}

/// The open picker, as the editor keeps it and the UI draws it: the query, the results the
/// service last published, the selected result, the first result shown, and the preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerState {
    id: u64,
    source: PickerSource,
    query: String,
    results: PickerResults,
    selected: usize,
    top: usize,
    preview: Option<Preview>,
    /// The target the preview was last asked for.
    previewed: Option<PickTarget>,
}

#[invariant(
    self.selected == 0 || self.selected < self.results.items.len(),
    "the selection is one of the results"
)]
#[invariant(self.top <= self.selected, "the selection is not above the results shown")]
impl PickerState {
    /// Opens a picker with no query and no results yet.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::picker::{PickerSource, PickerState};
    ///
    /// let picker = PickerState::new(1, PickerSource::Files);
    /// assert_eq!(picker.query(), "");
    /// assert!(picker.selected_item().is_none());
    /// ```
    #[must_use]
    pub fn new(id: u64, source: PickerSource) -> Self {
        Self {
            id,
            source,
            query: String::new(),
            results: PickerResults {
                id,
                running: true,
                ..PickerResults::default()
            },
            selected: 0,
            top: 0,
            preview: None,
            previewed: None,
        }
    }

    /// The picker's id, which the service's answers repeat.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// What it picks from.
    #[must_use]
    pub fn source(&self) -> PickerSource {
        self.source
    }

    /// The query typed.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// The results last published.
    #[must_use]
    pub fn results(&self) -> &PickerResults {
        &self.results
    }

    /// The index of the selected result.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The index of the first result shown.
    #[must_use]
    pub fn top(&self) -> usize {
        self.top
    }

    /// The selected result, if there are any.
    #[must_use]
    pub fn selected_item(&self) -> Option<&PickedItem> {
        self.results.items.get(self.selected)
    }

    /// The preview of the selected result, once it has come.
    #[must_use]
    pub fn preview(&self) -> Option<&Preview> {
        self.preview.as_ref()
    }

    /// Replaces the query; the first result will be selected.
    pub fn set_query(&mut self, query: String) {
        self.query = query;
        self.selected = 0;
        self.top = 0;
    }

    /// Takes results the service published, keeping the selection where it was if it is
    /// still a result, with `rows` results shown. Returns `false` for another picker's.
    pub fn set_results(&mut self, results: PickerResults, rows: usize) -> bool {
        if results.id != self.id {
            return false;
        }
        self.results = results;
        self.selected = self
            .selected
            .min(self.results.items.len().saturating_sub(1));
        self.scroll(rows);
        true
    }

    /// Moves the selection by `delta` results, stopping at the first and the last, with
    /// `rows` results shown.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::picker::{PickerSource, PickerState};
    ///
    /// let mut picker = PickerState::new(1, PickerSource::Buffers);
    /// picker.move_selection(3, 10);
    /// assert_eq!(picker.selected(), 0);
    /// ```
    pub fn move_selection(&mut self, delta: isize, rows: usize) {
        let last = self.results.items.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(delta).min(last);
        self.scroll(rows);
    }

    /// Takes a preview; returns `false` for another picker's.
    pub fn set_preview(&mut self, preview: Preview) -> bool {
        if preview.id != self.id {
            return false;
        }
        self.preview = Some(preview);
        true
    }

    /// Returns the selected result's target if its preview has not been asked for yet, and
    /// notes that it has been; the preview shown so far stays until the new one comes.
    pub fn wants_preview(&mut self) -> Option<PickTarget> {
        let target = self
            .results
            .items
            .get(self.selected)
            .map(|i| &i.item.target);
        if target == self.previewed.as_ref() {
            return None;
        }
        self.previewed = target.cloned();
        if self.previewed.is_none() {
            self.preview = None;
        }
        self.previewed.clone()
    }
}

impl PickerState {
    /// Brings the selection into the `rows` results shown.
    fn scroll(&mut self, rows: usize) {
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top.saturating_add(rows) {
            self.top = self.selected + 1 - rows.clamp(1, self.selected + 1);
        }
    }
}

/// How many lines a preview shows before the line it is for.
pub const PREVIEW_CONTEXT: usize = 5;

/// How many lines a preview holds.
pub const PREVIEW_LINES: usize = 200;

/// Returns the lines of a preview for line `target` of a file of `count` lines: a few lines
/// of context before it, and as many after as a preview holds.
///
/// # Examples
///
/// ```
/// use guru::core::picker::preview_range;
///
/// assert_eq!(preview_range(Some(100), 1000), 95..295);
/// assert_eq!(preview_range(None, 10), 0..10);
/// ```
#[must_use]
#[ensures(ret.start <= ret.end && ret.end <= count, "the lines are lines of the file")]
#[ensures(ret.len() <= PREVIEW_LINES, "a preview holds at most its lines")]
pub fn preview_range(target: Option<usize>, count: usize) -> std::ops::Range<usize> {
    let first = target
        .map_or(0, |t| t.saturating_sub(PREVIEW_CONTEXT))
        .min(count);
    first..first.saturating_add(PREVIEW_LINES).min(count)
}

/// Where the picker and its parts are on the screen, in cells: plain numbers, so that the
/// editor can scroll the results and the UI can draw them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PickerLayout {
    /// The column of the picker's left border.
    pub x: usize,
    /// The row of its top border.
    pub y: usize,
    /// The width of the list's box, borders included.
    pub list_width: usize,
    /// The height of both boxes, borders included.
    pub height: usize,
    /// The width of the preview's box, borders included; 0 when there is no room for it.
    pub preview_width: usize,
}

/// The narrowest screen that shows a preview beside the list.
const PREVIEW_MIN_SCREEN: usize = 60;

#[invariant(self.height == 0 || self.height >= 4, "a shown picker has room for a row of results")]
impl PickerLayout {
    /// Lays the picker out on a screen of `width` by `height` cells: nine tenths of it,
    /// centered above the command line, the list on the left and the preview on the right
    /// when the screen is wide enough. A screen too small for any of it gets an empty layout.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::picker::PickerLayout;
    ///
    /// let layout = PickerLayout::new(100, 30);
    /// // 26 of the 29 rows above the command line, less the borders and the input line.
    /// assert_eq!(layout.result_rows(), 23);
    /// assert!(layout.preview_width > 0);
    /// assert_eq!(PickerLayout::new(10, 3).result_rows(), 0);
    /// ```
    #[must_use]
    pub fn new(width: usize, height: usize) -> Self {
        // The command line stays below the picker.
        let rows = height.saturating_sub(1);
        let outer_width = (width * 9 / 10).max(width.min(20));
        let outer_height = rows * 9 / 10;
        if outer_height < 4 || outer_width < 10 {
            return Self::default();
        }
        let x = (width - outer_width) / 2;
        let y = (rows - outer_height) / 2;
        let (list_width, preview_width) = if width >= PREVIEW_MIN_SCREEN {
            let list = outer_width / 2;
            (list, outer_width - list)
        } else {
            (outer_width, 0)
        };
        Self {
            x,
            y,
            list_width,
            height: outer_height,
            preview_width,
        }
    }

    /// Returns how many results the list shows: its height without the borders and the
    /// input line.
    #[must_use]
    pub fn result_rows(&self) -> usize {
        self.height.saturating_sub(3)
    }
}

/// A line of `rg --line-number --column` (or `grep -n`) output, split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrepLine<'a> {
    /// The file's path, as the tool wrote it.
    pub path: &'a [u8],
    /// The line number, counted from 1.
    pub line: usize,
    /// The byte column, counted from 1, if the tool wrote columns.
    pub column: Option<usize>,
    /// The line's text.
    pub text: &'a [u8],
}

/// Splits a line of `rg --line-number --column` output (or `grep -n` output, without
/// `with_column`) into the path, the line number, the column, and the text.
///
/// # Examples
///
/// ```
/// use guru::core::picker::parse_grep_line;
///
/// let line = parse_grep_line(b"src/a.rs:12:5:let x = 1;", true).ok_or("no match")?;
/// assert_eq!((line.path, line.line, line.column, line.text), (&b"src/a.rs"[..], 12, Some(5), &b"let x = 1;"[..]));
/// let line = parse_grep_line(b"a.txt:3:x:y", false).ok_or("no match")?;
/// assert_eq!((line.line, line.column, line.text), (3, None, &b"x:y"[..]));
/// assert_eq!(parse_grep_line(b"no numbers here", true), None);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[must_use]
pub fn parse_grep_line(line: &[u8], with_column: bool) -> Option<GrepLine<'_>> {
    // A file name may contain `:`; the first `:` followed by digits and `:` ends it.
    let mut start = 0;
    while let Some(offset) = line.get(start..)?.iter().position(|&b| b == b':') {
        let colon = start + offset;
        let rest = line.get(colon + 1..)?;
        if let Some((number, after)) = leading_number(rest) {
            let (column, text) = if with_column {
                match leading_number(after) {
                    Some((column, text)) => (Some(column), text),
                    None => {
                        start = colon + 1;
                        continue;
                    }
                }
            } else {
                (None, after)
            };
            return Some(GrepLine {
                path: line.get(..colon)?,
                line: number,
                column,
                text,
            });
        }
        start = colon + 1;
    }
    None
}

/// A number at the start of `text` followed by `:`, and what follows that `:`.
fn leading_number(text: &[u8]) -> Option<(usize, &[u8])> {
    let digits = text.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || text.get(digits) != Some(&b':') {
        return None;
    }
    let number = std::str::from_utf8(text.get(..digits)?)
        .ok()?
        .parse()
        .ok()?;
    Some((number, text.get(digits + 1..)?))
}

/// Returns the indices of the characters of `text` that are part of an occurrence of
/// `query`, ignoring case unless the query has an uppercase letter (as `rg --smart-case`
/// does), for highlighting live-grep results.
///
/// # Examples
///
/// ```
/// use guru::core::picker::occurrences;
///
/// assert_eq!(occurrences("a Foo foo", "foo"), [2, 3, 4, 6, 7, 8]);
/// assert_eq!(occurrences("a Foo foo", "Foo"), [2, 3, 4]);
/// ```
#[must_use]
#[ensures(ret.windows(2).all(|w| w[0] < w[1]), "the indices are in order, each once")]
pub fn occurrences(text: &str, query: &str) -> Vec<u32> {
    if query.is_empty() {
        return Vec::new();
    }
    let fold = !query.chars().any(char::is_uppercase);
    let normalize = |c: char| {
        if fold {
            c.to_lowercase().next().unwrap_or(c)
        } else {
            c
        }
    };
    let text: Vec<char> = text.chars().map(normalize).collect();
    let query: Vec<char> = query.chars().map(normalize).collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i + query.len() <= text.len() {
        if text.get(i..i + query.len()) == Some(query.as_slice()) {
            found.extend((i..i + query.len()).filter_map(|n| u32::try_from(n).ok()));
            i += query.len();
        } else {
            i += 1;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grep_lines_with_colons_in_names_split_at_the_numbers() {
        let split = |line: &'static [u8], columns| {
            parse_grep_line(line, columns).map(|l| (l.path, l.line, l.column, l.text))
        };
        assert_eq!(
            split(b"dir:x/a:b.txt:7:2:text: more", true),
            Some((&b"dir:x/a:b.txt"[..], 7, Some(2), &b"text: more"[..]))
        );
        assert_eq!(split(b"a:1:", false), Some((&b"a"[..], 1, None, &b""[..])));
        assert_eq!(split(b"a:1:text", true), None);
        assert_eq!(split(b"", true), None);
    }

    #[test]
    fn the_layout_leaves_the_command_line_and_drops_the_preview_on_narrow_screens() {
        let layout = PickerLayout::new(80, 24);
        assert!(layout.y + layout.height <= 23);
        assert_eq!(layout.list_width + layout.preview_width, 72);
        let narrow = PickerLayout::new(50, 24);
        assert_eq!(narrow.preview_width, 0);
        assert_eq!(narrow.list_width, 45);
        assert_eq!(PickerLayout::new(80, 5), PickerLayout::default());
    }

    fn results(id: u64, n: usize) -> PickerResults {
        let items = (0..n)
            .map(|i| PickedItem {
                item: PickerItem {
                    text: i.to_string(),
                    target: PickTarget::Help(i.to_string()),
                },
                matched: Vec::new(),
            })
            .collect();
        PickerResults {
            id,
            items,
            ..PickerResults::default()
        }
    }

    #[test]
    fn the_selection_scrolls_the_results_and_stays_on_one() {
        let mut picker = PickerState::new(7, PickerSource::Help);
        assert!(!picker.set_results(results(6, 3), 4));
        assert!(picker.set_results(results(7, 20), 4));
        picker.move_selection(5, 4);
        assert_eq!((picker.selected(), picker.top()), (5, 2));
        picker.move_selection(-4, 4);
        assert_eq!((picker.selected(), picker.top()), (1, 1));
        picker.move_selection(100, 4);
        assert_eq!((picker.selected(), picker.top()), (19, 16));
        // Fewer results: the selection moves to the last.
        assert!(picker.set_results(results(7, 3), 4));
        assert_eq!((picker.selected(), picker.top()), (2, 2));
        picker.set_query("x".to_string());
        assert_eq!((picker.selected(), picker.top()), (0, 0));
        assert!(picker.set_results(results(7, 0), 4));
        assert!(picker.selected_item().is_none());
    }

    #[test]
    fn a_preview_is_asked_for_once_per_selected_target() {
        let mut picker = PickerState::new(1, PickerSource::Help);
        assert_eq!(picker.wants_preview(), None);
        assert!(picker.set_results(results(1, 3), 4));
        assert_eq!(
            picker.wants_preview(),
            Some(PickTarget::Help("0".to_string()))
        );
        assert_eq!(picker.wants_preview(), None);
        picker.move_selection(1, 4);
        assert_eq!(
            picker.wants_preview(),
            Some(PickTarget::Help("1".to_string()))
        );
        assert!(!picker.set_preview(Preview {
            id: 2,
            ..Preview::default()
        }));
        assert!(picker.set_preview(Preview {
            id: 1,
            ..Preview::default()
        }));
        assert!(picker.preview().is_some());
    }

    #[test]
    fn occurrences_do_not_overlap_and_count_characters() {
        assert_eq!(occurrences("aaaa", "aa"), [0, 1, 2, 3]);
        assert_eq!(occurrences("éa éa", "éa"), [0, 1, 3, 4]);
        assert!(occurrences("abc", "").is_empty());
    }
}
