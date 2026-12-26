//! Diff mode (design §13, `:help diff`): the buffers of the windows of a tab page that have
//! 'diff' set are compared, as in Vim, and the comparison drives the display, `]c` and `[c`,
//! `do` and `dp` (`:diffget`, `:diffput`), and the collapsed regions.
//!
//! The comparison is made in the background (`Effect::Diff`) after a change, once no change
//! has come for [`DIFF_DEBOUNCE`]; the newest job wins. A command that needs the comparison of
//! the buffers as they are (`]c`, `do`, `:diffupdate`) makes it at once if it is out of date.
//!
//! The collapsed regions (Vim's folds with 'foldmethod' `diff`) belong to the group rather
//! than to each window, so that windows side by side always collapse the same lines.

use std::collections::BTreeMap;
use std::ops::Range;
use std::time::Duration;

use crate::core::buffer::{BufferId, LoadState, Revision};
use crate::core::diff::{
    self, Comparison, DiffDone, DiffJob, DiffJobKind, DiffKey, DiffOptions, DiffOutcome, DiffView,
    MAX_BUFFERS,
};
use crate::core::edit::motion::{Curswant, MotionOutcome};
use crate::core::edit::{Count, FoldCommand, Mode, MotionKind};
use crate::core::event::{Effect, TimerId};
use crate::core::layout::{DiffSaved, Direction, Window, WindowId};
use crate::core::options::{OptionId, OptionValue};
use crate::core::text::{ByteCol, ByteIdx, Edit, LineIdx, Position, Text};

use super::Editor;
use super::excmd::ExCall;

/// The timer that starts a background comparison once changes stop.
pub(super) const DIFF_TIMER: TimerId = TimerId(50);

/// How long after a change the comparison is made again.
const DIFF_DEBOUNCE: Duration = Duration::from_millis(50);

/// The diff mode of a tab page.
#[derive(Debug, Clone, Default)]
pub(super) struct DiffGroup {
    /// Names the group's background comparisons; 0 until it first has buffers.
    id: u64,
    /// The buffers in diff mode, in the order they joined; the first is the one the others
    /// are compared with (Vim's `tp_diffbuf`).
    buffers: Vec<BufferId>,
    /// The latest comparison.
    comparison: Option<Comparison>,
    /// What the comparison was made of: the buffers, their revisions, and 'diffopt'.
    compared: Option<(Vec<(BufferId, Revision)>, DiffOptions)>,
    /// The serial of the background comparison asked for, until it answers.
    pending: Option<u64>,
    /// The debounce timer is set.
    timer: bool,
    /// Regions expanded (`true`) or collapsed against [`DiffGroup::all_open`], by key.
    toggled: BTreeMap<usize, bool>,
    /// `zR` expanded every region; `zM` collapses them again.
    all_open: bool,
    /// The windows of the tab page in diff mode when last seen, for 'diffopt' `closeoff`.
    windows: Vec<WindowId>,
}

impl DiffGroup {
    /// The index of `buffer` in the comparison.
    fn index_of(&self, buffer: BufferId) -> Option<usize> {
        self.buffers.iter().position(|&b| b == buffer)
    }

    /// Whether region `key` is expanded.
    fn is_open(&self, key: usize) -> bool {
        self.toggled.get(&key).copied().unwrap_or(self.all_open)
    }

    /// The collapsed regions of buffer `index`.
    fn closed_regions(&self, index: usize) -> Vec<Range<usize>> {
        self.comparison
            .as_ref()
            .map(|c| {
                c.regions(index)
                    .into_iter()
                    .filter(|r| !self.is_open(r.key))
                    .map(|r| r.lines)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The region of buffer `index` holding `line`, open or collapsed, with its key.
    fn region_at(&self, index: usize, line: usize) -> Option<(usize, Range<usize>)> {
        let comparison = self.comparison.as_ref()?;
        comparison
            .regions(index)
            .into_iter()
            .find(|r| r.lines.contains(&line))
            .map(|r| (r.key, r.lines))
    }
}

/// A background comparison asked for and not yet answered.
#[derive(Debug)]
pub(super) struct DiffRequest {
    /// The group's [`DiffGroup::id`].
    group: u64,
    /// The buffers compared, with their revisions.
    inputs: Vec<(BufferId, Revision)>,
    /// The 'diffopt' used.
    options: DiffOptions,
}

/// Where the current window was at the end of the last event, so that the windows bound to
/// it follow when it scrolls or its cursor moves ('scrollbind', 'cursorbind').
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BindState {
    window: WindowId,
    top: usize,
    fill: usize,
    cursor: Position,
}

impl Editor {
    // ---------------------------------------------------------------------------------------
    // Options and membership.
    // ---------------------------------------------------------------------------------------

    /// 'diffopt', parsed; an invalid value (which `:set` refuses) gives the defaults.
    pub(super) fn diff_options(&self) -> DiffOptions {
        DiffOptions::parse(&self.list_option(OptionId::DiffOpt)).unwrap_or_default()
    }

    /// Whether `window` has the boolean option `id` set.
    fn window_flag(&self, window: &Window, id: OptionId) -> bool {
        self.options.flag(id, self.window_option_context(window))
    }

    /// The windows of the current tab page in diff mode, in window-number order.
    fn diff_windows(&self) -> Vec<(WindowId, BufferId)> {
        self.window_ids()
            .into_iter()
            .filter_map(|id| {
                let window = self.window_by_id(id)?;
                self.window_flag(window, OptionId::Diff)
                    .then_some((id, window.buffer()))
            })
            .collect()
    }

    /// Whether `buffer` is in diff mode in the current tab page.
    pub(super) fn in_diff(&self, buffer: BufferId) -> bool {
        self.tab.diff.buffers.contains(&buffer)
    }

    /// Sets the options of diff mode in a window (Vim's `diff_win_options()`): 'diff',
    /// 'scrollbind', 'cursorbind', and, without 'diffopt' `followwrap`, 'nowrap'. The values
    /// they replace are kept for `:diffoff`.
    fn set_diff_window_options(&mut self, id: WindowId, follow_wrap: bool) {
        let Some(window) = self.window_by_id(id) else {
            return;
        };
        let saved = window.diff_saved().unwrap_or(DiffSaved {
            scrollbind: self.window_flag(window, OptionId::ScrollBind),
            cursorbind: self.window_flag(window, OptionId::CursorBind),
            wrap: self.window_flag(window, OptionId::Wrap),
        });
        let Some(window) = self.window_by_id_mut(id) else {
            return;
        };
        window.set_diff_saved(Some(saved));
        let options = window.options_mut();
        let _ = options.set(OptionId::Diff, OptionValue::Bool(true));
        let _ = options.set(OptionId::ScrollBind, OptionValue::Bool(true));
        let _ = options.set(OptionId::CursorBind, OptionValue::Bool(true));
        if !follow_wrap {
            let _ = options.set(OptionId::Wrap, OptionValue::Bool(false));
        }
        self.redraw = true;
    }

    /// Ends diff mode in a window, restoring the options it replaced (`:help :diffoff`).
    fn reset_diff_window_options(&mut self, id: WindowId, follow_wrap: bool) {
        let Some(window) = self.window_by_id_mut(id) else {
            return;
        };
        let saved = window.diff_saved().unwrap_or_default();
        window.set_diff_saved(None);
        window.set_top_fill(0);
        let options = window.options_mut();
        let _ = options.set(OptionId::Diff, OptionValue::Bool(false));
        let _ = options.set(OptionId::ScrollBind, OptionValue::Bool(saved.scrollbind));
        let _ = options.set(OptionId::CursorBind, OptionValue::Bool(saved.cursorbind));
        if !follow_wrap {
            let _ = options.set(OptionId::Wrap, OptionValue::Bool(saved.wrap));
        }
        self.redraw = true;
    }

    /// A window of the current tab page, to change.
    pub(super) fn window_by_id_mut(&mut self, id: WindowId) -> Option<&mut Window> {
        if id == self.tab.current {
            Some(&mut self.window)
        } else {
            self.tab.windows.get_mut(&id)
        }
    }

    /// Adds `buffer` to the diff of the current tab page (Vim's `diff_buf_add()`). Returns
    /// `false`, with E96, if the diff already has the most buffers.
    fn add_diff_buffer(&mut self, buffer: BufferId) -> bool {
        let group = &mut self.tab.diff;
        if group.buffers.contains(&buffer) {
            return true;
        }
        if group.buffers.len() >= MAX_BUFFERS {
            self.error(format!("E96: Cannot diff more than {MAX_BUFFERS} buffers"));
            return false;
        }
        if group.id == 0 {
            self.next_diff += 1;
            self.tab.diff.id = self.next_diff;
        }
        self.tab.diff.buffers.push(buffer);
        self.tab.diff.comparison = None;
        self.tab.diff.compared = None;
        self.redraw = true;
        true
    }

    /// Whether the diff of the current tab page can take a new buffer and `buffer` too (if
    /// not in it already); `false`, with E96, if not.
    pub(super) fn diff_has_room_for_base(&mut self, buffer: BufferId) -> bool {
        let group = &self.tab.diff.buffers;
        let wanted = group.len() + 1 + usize::from(!group.contains(&buffer));
        if wanted > MAX_BUFFERS {
            self.error(format!("E96: Cannot diff more than {MAX_BUFFERS} buffers"));
            return false;
        }
        true
    }

    /// Removes `buffer` from the diff of the current tab page.
    fn remove_diff_buffer(&mut self, buffer: BufferId) {
        let group = &mut self.tab.diff;
        let before = group.buffers.len();
        group.buffers.retain(|&b| b != buffer);
        if group.buffers.len() != before {
            group.comparison = None;
            group.compared = None;
            self.redraw = true;
        }
    }

    /// Brings the diff of the current tab page up to date with its windows (Vim's
    /// `diff_buf_adjust()`): a buffer a diff window shows joins, and buffers that were
    /// wiped out or unloaded leave, as do, with 'diffopt' `hiddenoff`, buffers no window
    /// shows. With `closeoff`, closing all diff windows but one ends diff mode in it.
    fn sync_diff_members(&mut self) {
        let options = self.diff_options();
        let windows = self.diff_windows();
        let ids: Vec<WindowId> = windows.iter().map(|(id, _)| *id).collect();
        let existing = self.window_ids();
        let closed_one = self
            .tab
            .diff
            .windows
            .iter()
            .any(|id| !existing.contains(id));
        if options.close_off && closed_one && self.tab.diff.windows.len() >= 2 && ids.len() == 1 {
            // Vim runs `:diffoff!`: hidden buffers leave the diff too, the closed window's
            // among them (review M6 H-3).
            self.ex_diffoff(true);
            return;
        }
        self.tab.diff.windows = ids;
        for (_, buffer) in windows {
            if !self.in_diff(buffer) && !self.add_diff_buffer(buffer) {
                break;
            }
        }
        let shown: Vec<BufferId> = self
            .window_ids()
            .into_iter()
            .filter_map(|id| self.window_by_id(id).map(Window::buffer))
            .collect();
        let gone: Vec<BufferId> = self
            .tab
            .diff
            .buffers
            .iter()
            .copied()
            .filter(|&b| {
                self.buffers
                    .get(b)
                    .is_none_or(|buf| buf.load_state() == LoadState::NotLoaded)
                    || (options.hidden_off && !shown.contains(&b))
            })
            .collect();
        for buffer in gone {
            self.remove_diff_buffer(buffer);
        }
    }

    // ---------------------------------------------------------------------------------------
    // The comparison.
    // ---------------------------------------------------------------------------------------

    /// The buffers of the diff with their revisions, or `None` while one is being read.
    fn diff_inputs(&self) -> Option<Vec<(BufferId, Revision)>> {
        self.tab
            .diff
            .buffers
            .iter()
            .map(|&b| {
                let buf = self.buffers.get(b)?;
                (!matches!(
                    buf.load_state(),
                    LoadState::Loading { .. } | LoadState::NotLoaded
                ) && !self.reloading.contains(&b))
                .then(|| (b, buf.revision()))
            })
            .collect()
    }

    /// Whether the comparison is of the buffers as they are, with the current 'diffopt'.
    fn diff_is_fresh(&self, inputs: &[(BufferId, Revision)], options: &DiffOptions) -> bool {
        self.tab
            .diff
            .compared
            .as_ref()
            .is_some_and(|(compared, used)| compared == inputs && used == options)
    }

    /// The texts of the diff's buffers.
    fn diff_texts(&self) -> Vec<Text> {
        self.tab
            .diff
            .buffers
            .iter()
            .filter_map(|&b| self.buffers.get(b).map(|buf| buf.text().clone()))
            .collect()
    }

    /// Makes the comparison now if it is out of date (Vim's `ex_diffupdate()` when
    /// `tp_diff_invalid`). Returns `false` if there is none to make: fewer than two buffers,
    /// or one still being read.
    pub(super) fn ensure_diff_fresh(&mut self) -> bool {
        if self.tab.diff.buffers.len() < 2 {
            return false;
        }
        let Some(inputs) = self.diff_inputs() else {
            return false;
        };
        let options = self.diff_options();
        if self.diff_is_fresh(&inputs, &options) {
            return true;
        }
        let texts = self.diff_texts();
        let texts: Vec<&Text> = texts.iter().collect();
        match diff::compare(&texts, &options) {
            Ok(comparison) => {
                self.set_comparison(comparison, inputs, options);
                true
            }
            Err(err) => {
                self.error(format!("guru: {err}"));
                false
            }
        }
    }

    fn set_comparison(
        &mut self,
        comparison: Comparison,
        inputs: Vec<(BufferId, Revision)>,
        options: DiffOptions,
    ) {
        let group = &mut self.tab.diff;
        group.comparison = Some(comparison);
        group.compared = Some((inputs, options));
        // A background comparison asked for before is out of date.
        group.pending = None;
        self.diff_bind = None;
        self.redraw = true;
    }

    /// At the end of every event: brings the diff's members up to date, asks for a new
    /// comparison after a change, and moves the windows bound to the current one.
    pub(super) fn collect_diff(&mut self) {
        self.sync_diff_members();
        let group = &self.tab.diff;
        if group.buffers.len() < 2 {
            if group.comparison.is_some() {
                self.tab.diff.comparison = None;
                self.tab.diff.compared = None;
                self.redraw = true;
            }
        } else if let Some(inputs) = self.diff_inputs() {
            let options = self.diff_options();
            if !self.diff_is_fresh(&inputs, &options) && self.tab.diff.pending.is_none() {
                if self.tab.diff.comparison.is_none() {
                    // The first comparison is asked for at once.
                    self.submit_diff();
                } else if !self.tab.diff.timer {
                    self.tab.diff.timer = true;
                    self.effects.push(Effect::SetTimer {
                        id: DIFF_TIMER,
                        after: DIFF_DEBOUNCE,
                    });
                }
            }
        }
        self.sync_bound_windows();
    }

    /// The debounce timer: asks for the comparison in the background.
    pub(super) fn diff_timer(&mut self) {
        self.tab.diff.timer = false;
        if self.tab.diff.pending.is_none() && self.tab.diff.buffers.len() >= 2 {
            self.submit_diff();
        }
    }

    fn submit_diff(&mut self) {
        let Some(inputs) = self.diff_inputs() else {
            return;
        };
        let options = self.diff_options();
        if self.diff_is_fresh(&inputs, &options) {
            return;
        }
        self.next_diff += 1;
        let serial = self.next_diff;
        let group = self.tab.diff.id;
        self.tab.diff.pending = Some(serial);
        // An older request of the group's is never answered: the worker keeps only the
        // newest job of each key.
        self.diff_jobs.retain(|_, r| r.group != group);
        self.diff_jobs.insert(
            serial,
            DiffRequest {
                group,
                inputs,
                options: options.clone(),
            },
        );
        self.effects.push(Effect::Diff(Box::new(DiffJob {
            key: DiffKey::Group(self.tab.diff.id),
            serial,
            options,
            kind: DiffJobKind::Compare(self.diff_texts()),
        })));
    }

    /// A background comparison is done.
    pub(super) fn diff_done(&mut self, done: DiffDone) {
        if let DiffKey::Signs(buffer) = done.key {
            self.git_hunks_done(buffer, done.serial, done.outcome);
            return;
        }
        let Some(request) = self.diff_jobs.remove(&done.serial) else {
            return;
        };
        // The comparison may be of another tab page's group.
        let group = std::iter::once(&mut self.tab)
            .chain(self.other_tabs.iter_mut())
            .map(|tab| &mut tab.diff)
            .find(|g| g.pending == Some(done.serial));
        let Some(group) = group else {
            return;
        };
        group.pending = None;
        let same = request
            .inputs
            .iter()
            .map(|(b, _)| b)
            .eq(group.buffers.iter());
        match done.outcome {
            Ok(DiffOutcome::Comparison(comparison)) if same => {
                group.comparison = Some(comparison);
                group.compared = Some((request.inputs, request.options));
                self.diff_bind = None;
                self.redraw = true;
            }
            Ok(_) => {}
            Err(err) => self.error(format!("guru: {err}")),
        }
    }

    /// What `window` shows of the diff of the current tab page, if it is in diff mode.
    #[must_use]
    pub fn diff_view(&self, window: &Window) -> Option<DiffView<'_>> {
        if !self.window_flag(window, OptionId::Diff) {
            return None;
        }
        let group = &self.tab.diff;
        let index = group.index_of(window.buffer())?;
        let comparison = group.comparison.as_ref()?;
        Some(DiffView::new(
            comparison,
            index,
            group.closed_regions(index),
        ))
    }

    /// The collapsed region holding `line` in the current window, if any.
    pub(super) fn closed_region_at(&self, line: usize) -> Option<Range<usize>> {
        self.diff_view(&self.window)?.closed_region(line)
    }

    /// Expands the region the cursor is in if it is collapsed and the cursor is not on its
    /// first line, where the summary line shows it (as Vim's 'foldopen' opens a fold that a
    /// command moves the cursor into).
    pub(super) fn open_region_at_cursor(&mut self) {
        let cursor = self.window.cursor();
        let line = cursor.line.get();
        let Some(region) = self.closed_region_at(line) else {
            return;
        };
        // The region's summary line stands for its first line, where the cursor may rest;
        // the region opens once that line is edited, selected, or moved along, which would
        // otherwise happen out of sight (review M6 M-4).
        let on_summary =
            cursor.col == ByteCol::ZERO && matches!(self.mode, Mode::Normal | Mode::CommandLine);
        if region.start == line && on_summary {
            return;
        }
        let Some(index) = self.tab.diff.index_of(self.window.buffer()) else {
            return;
        };
        if let Some((key, _)) = self.tab.diff.region_at(index, line) {
            self.tab.diff.toggled.insert(key, true);
            self.redraw = true;
        }
    }

    /// The line `count` visible lines above or below `line` in the current window, where
    /// a collapsed region is one line, or `None` without collapsed regions. A region is
    /// reached at its first line.
    pub(super) fn fold_line_step(&self, line: usize, count: usize, down: bool) -> Option<usize> {
        let view = self.diff_view(&self.window)?;
        if !view.has_closed() {
            return None;
        }
        let last = self.line_count().saturating_sub(1);
        let mut at = view.closed_region(line).map_or(line, |r| r.start);
        for _ in 0..count {
            let next = if down {
                let end = view.closed_region(at).map_or(at + 1, |r| r.end);
                if end > last {
                    break;
                }
                end
            } else {
                if at == 0 {
                    break;
                }
                at - 1
            };
            at = view.closed_region(next).map_or(next, |r| r.start);
        }
        Some(at)
    }

    // ---------------------------------------------------------------------------------------
    // Commands.
    // ---------------------------------------------------------------------------------------

    /// `:diffthis` (`:help :diffthis`): puts the current window in diff mode.
    pub(super) fn ex_diffthis(&mut self) {
        let buffer = self.window.buffer();
        if !self.in_diff(buffer) && !self.add_diff_buffer(buffer) {
            return;
        }
        let follow = self.diff_options().follow_wrap;
        self.set_diff_window_options(self.window_id(), follow);
    }

    /// Puts every window of the current tab page in diff mode, as `guru -d` starts (Vim's
    /// `diff_win_options()` for each window), and returns the effects to carry out.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    /// use guru::core::clock::ManualClock;
    /// use guru::core::editor::{Editor, EditorConfig};
    ///
    /// let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
    /// let _effects = editor.diff_windows_of_tab();
    /// ```
    pub fn diff_windows_of_tab(&mut self) -> Vec<Effect> {
        for id in self.window_ids() {
            if self.with_window(id, Self::ex_diffthis).is_none() {
                break;
            }
        }
        self.collect_diff();
        std::mem::take(&mut self.effects)
    }

    /// `:diffoff[!]` (`:help :diffoff`): ends diff mode in the current window, or with `!` in
    /// every window of the tab page.
    pub(super) fn ex_diffoff(&mut self, all: bool) {
        let follow = self.diff_options().follow_wrap;
        let windows: Vec<WindowId> = if all {
            self.window_ids()
        } else {
            vec![self.window_id()]
        };
        for id in windows {
            let in_diff = self
                .window_by_id(id)
                .is_some_and(|w| self.window_flag(w, OptionId::Diff));
            if in_diff {
                self.reset_diff_window_options(id, follow);
            }
        }
        // A buffer leaves when no window shows it in diff mode any more; with `!`, hidden
        // buffers leave too.
        let still: Vec<BufferId> = self.diff_windows().into_iter().map(|(_, b)| b).collect();
        let leaving: Vec<BufferId> = self
            .tab
            .diff
            .buffers
            .iter()
            .copied()
            .filter(|b| !still.contains(b))
            .filter(|&b| {
                all || self
                    .window_ids()
                    .iter()
                    .any(|&id| self.window_by_id(id).is_some_and(|w| w.buffer() == b))
            })
            .collect();
        for buffer in leaving {
            self.remove_diff_buffer(buffer);
        }
        if self.tab.diff.buffers.is_empty() {
            self.tab.diff = DiffGroup::default();
        }
    }

    /// `:diffs[plit] {file}` (`:help :diffsplit`): splits the window, edits `file` in the new
    /// one, and puts both in diff mode.
    pub(super) fn ex_diffsplit(&mut self, call: &ExCall) {
        let old = self.window_id();
        let direction = if self.diff_options().vertical || self.vertical {
            Direction::Row
        } else {
            Direction::Column
        };
        if self.ex_file_arg(call).is_err() || self.read_options_of(call).is_err() {
            return;
        }
        if !self.split_window(direction, None, None) {
            return;
        }
        self.ex_edit(call);
        if self.window_id() == old {
            return;
        }
        // The new window's buffer joins first, as in Vim.
        self.ex_diffthis();
        let follow = self.diff_options().follow_wrap;
        if let Some(buffer) = self.window_by_id(old).map(Window::buffer)
            && (self.in_diff(buffer) || self.add_diff_buffer(buffer))
        {
            self.set_diff_window_options(old, follow);
        }
    }

    /// `:diffu[pdate][!]` (`:help :diffupdate`): compares the buffers again; with `!`, checks
    /// their files for changes first.
    pub(super) fn ex_diffupdate(&mut self, check_files: bool) {
        if check_files {
            self.ex_checktime();
        }
        self.tab.diff.compared = None;
        self.ensure_diff_fresh();
    }

    /// `]c` and `[c` (Vim's `diff_move_to()`): the start of the `count`th next or previous
    /// change, column 0.
    pub(super) fn diff_change_motion(
        &mut self,
        forward: bool,
        count: Option<Count>,
    ) -> Option<MotionOutcome> {
        let buffer = self.window.buffer();
        if !self.in_diff(buffer) || !self.ensure_diff_fresh() {
            return None;
        }
        let group = &self.tab.diff;
        let index = group.index_of(buffer)?;
        let comparison = group.comparison.as_ref()?;
        // Vim counts lines from 1; a change with no lines starts at the line after it.
        let starts: Vec<usize> = comparison
            .blocks()
            .iter()
            .filter_map(|b| b.side(index).map(|s| s.start() + 1))
            .collect();
        let first = *starts.first()?;
        let cursor = self.window.cursor().line.get() + 1;
        let mut lnum = cursor;
        for _ in 0..count.map_or(1, Count::get) {
            if !forward && lnum <= first {
                break;
            }
            for (k, &start) in starts.iter().enumerate() {
                let next = starts.get(k + 1);
                if (forward && lnum < start) || (!forward && next.is_none_or(|&n| lnum <= n)) {
                    lnum = start;
                    break;
                }
            }
        }
        let lnum = lnum.min(self.line_count().max(1));
        if lnum == cursor {
            return None;
        }
        Some(MotionOutcome {
            pos: Position::new(LineIdx::new(lnum - 1), ByteCol::ZERO),
            kind: MotionKind::Exclusive,
            curswant: Curswant::Update,
            keep_end: false,
        })
    }

    /// `do` and `dp`: `:diffget` and `:diffput` without a range; a count names the buffer.
    pub(super) fn diff_get_put_key(&mut self, put: bool, count: Option<Count>) {
        let arg = count.map(|c| c.get().to_string()).unwrap_or_default();
        let line = self.window.cursor().line.get() + 1;
        if !self.diff_get_put(put, (line, line, 0), &arg) {
            self.fail();
        }
    }

    /// `:[range]diffg[et] [bufspec]` and `:[range]diffpu[t] [bufspec]`.
    pub(super) fn ex_diffgetput(&mut self, call: &ExCall, put: bool) {
        let arg = call.command.args.trim_end().to_string();
        let range = (call.line1, call.line2, call.addr_count);
        self.diff_get_put(put, range, &arg);
    }

    /// The other buffer of `:diffget` and `:diffput` (Vim's `ex_diffgetput()`): the one named
    /// by `arg`, or the only other one in the diff (for `:diffput`, the only other
    /// modifiable one).
    fn diff_other(&mut self, put: bool, arg: &str) -> Option<BufferId> {
        let current = self.window.buffer();
        if arg.is_empty() {
            let modifiable = |editor: &Self, b: BufferId| {
                editor.buffers.get(b).is_some_and(|buf| {
                    buf.options()
                        .get(OptionId::Modifiable)
                        .is_none_or(|v| *v == OptionValue::Bool(true))
                })
            };
            let others: Vec<BufferId> = self
                .tab
                .diff
                .buffers
                .iter()
                .copied()
                .filter(|&b| b != current)
                .collect();
            let usable: Vec<BufferId> = others
                .iter()
                .copied()
                .filter(|&b| !put || modifiable(self, b))
                .collect();
            return match usable.as_slice() {
                [] if others.is_empty() => {
                    self.error("E100: No other buffer in diff mode");
                    None
                }
                [] => {
                    self.error("E793: No other buffer in diff mode is modifiable");
                    None
                }
                [one] => Some(*one),
                _ => {
                    self.error(
                        "E101: More than two buffers in diff mode, don't know which one to use",
                    );
                    None
                }
            };
        }
        let buffer = if arg.bytes().all(|b| b.is_ascii_digit()) {
            let number = arg.parse::<usize>().unwrap_or(usize::MAX);
            let Some(buffer) = self.buffer_by_number(number) else {
                self.error(format!("E102: Can't find buffer \"{arg}\""));
                return None;
            };
            buffer
        } else {
            self.find_buffer(arg, true)?
        };
        if buffer == current {
            return Some(buffer);
        }
        if !self.in_diff(buffer) {
            self.error(format!("E103: Buffer \"{arg}\" is not in diff mode"));
            return None;
        }
        Some(buffer)
    }

    /// Copies the changes in a range from one buffer of the diff to another (Vim's
    /// `ex_diffgetput()`): `range` is the first and last line from 1, and how many addresses
    /// were given. Returns `false` if it failed.
    fn diff_get_put(&mut self, put: bool, range: (usize, usize, usize), arg: &str) -> bool {
        let current = self.window.buffer();
        if !self.in_diff(current) {
            self.error("E99: Current buffer is not in diff mode");
            return false;
        }
        let Some(other) = self.diff_other(put, arg) else {
            return false;
        };
        if other == current {
            return true;
        }
        if !self.ensure_diff_fresh() {
            return false;
        }
        let (mut line1, mut line2, addr_count) = range;
        let group = &self.tab.diff;
        let (Some(idx_cur), Some(idx_other), Some(comparison)) = (
            group.index_of(current),
            group.index_of(other),
            group.comparison.as_ref(),
        ) else {
            return false;
        };
        if addr_count == 0 {
            // Without a range the line above the cursor counts too, so that a change
            // deleted just above it is found; `:diffget` on the last line takes the line
            // below instead when nothing changed above it.
            let last = self.line_count();
            let unchanged = |line: usize| {
                line == 0
                    || (comparison.block_at(idx_cur, line - 1).is_none()
                        && comparison.filler_above(idx_cur, line - 1) == 0)
            };
            if !put && line1 == last && unchanged(line1) && (line1 == 1 || unchanged(line1 - 1)) {
                line2 += 1;
            } else {
                line1 = line1.saturating_sub(1);
            }
        }
        let (idx_from, idx_to) = if put {
            (idx_cur, idx_other)
        } else {
            (idx_other, idx_cur)
        };
        let (from_buffer, to_buffer) = if put {
            (current, other)
        } else {
            (other, current)
        };
        let Some(from_text) = self.buffers.get(from_buffer).map(|b| b.text().clone()) else {
            return false;
        };
        let from_lines = diff::line_count(&from_text);
        // Each change in the range: where it goes in the target (from 0), how many lines it
        // replaces, and the lines that replace them.
        let mut replacements: Vec<(usize, usize, Vec<String>)> = Vec::new();
        for block in comparison.blocks() {
            let (Some(cur), Some(to), Some(from)) = (
                block.side(idx_cur),
                block.side(idx_to),
                block.side(idx_from),
            ) else {
                continue;
            };
            let cur_lnum = signed(cur.start() + 1);
            let cur_count = signed(cur.count());
            let (l1, l2) = (signed(line1), signed(line2));
            if cur_lnum > l2 {
                break;
            }
            if cur_lnum + cur_count <= l1 {
                continue;
            }
            let mut lnum = signed(to.start() + 1);
            let mut count = signed(to.count());
            let from_count = signed(from.count());
            let mut start_skip = 0i64;
            let mut end_skip = 0i64;
            if addr_count > 0 {
                start_skip = l1 - cur_lnum;
                if start_skip > 0 {
                    if start_skip > count {
                        lnum += count;
                        count = 0;
                    } else {
                        count -= start_skip;
                        lnum += start_skip;
                    }
                } else {
                    start_skip = 0;
                }
                end_skip = cur_lnum + cur_count - 1 - l2;
                if end_skip > 0 {
                    if put {
                        count = count.min(cur_count - start_skip - end_skip);
                    } else {
                        count -= end_skip;
                        end_skip = (from_count - start_skip - count).max(0);
                    }
                } else {
                    end_skip = 0;
                }
            }
            let first = signed(from.start()) + start_skip;
            let wanted = (from_count - start_skip - end_skip).max(0);
            let lines: Vec<String> = (first..first + wanted)
                .filter_map(|nr| usize::try_from(nr).ok())
                .take_while(|&nr| nr < from_lines)
                .filter_map(|nr| from_text.line(LineIdx::new(nr)).map(|l| l.to_string()))
                .collect();
            let at = usize::try_from(lnum - 1).unwrap_or(0);
            let count = usize::try_from(count.max(0)).unwrap_or(0);
            if count > 0 || !lines.is_empty() {
                replacements.push((at, count, lines));
            }
        }
        if replacements.is_empty() {
            return true;
        }
        if put {
            self.diff_put_into(to_buffer, &replacements)
        } else {
            self.diff_get_into_current(&replacements)
        }
    }

    /// `:diffget`: changes the current buffer, as one change of the command.
    fn diff_get_into_current(&mut self, replacements: &[(usize, usize, Vec<String>)]) -> bool {
        if !self.check_modifiable() {
            return false;
        }
        let Some(text) = self.text().cloned() else {
            return false;
        };
        let Some(edits) = replacement_edits(&text, replacements) else {
            return false;
        };
        // The cursor moves as Vim's ex_diffgetput() moves it: down by the lines added above
        // it, or to the start of a change that removed its line.
        let mut cursor = self.window.cursor();
        let mut shift = 0i64;
        for (at, count, lines) in replacements {
            let lnum = signed(*at) + shift;
            let added = signed(lines.len()) - signed(*count);
            let line = signed(cursor.line.get());
            if line >= lnum {
                if line >= lnum + signed(*count) {
                    cursor.line = LineIdx::new(usize::try_from(line + added).unwrap_or(0));
                } else if added < 0 {
                    cursor.line = LineIdx::new(usize::try_from(lnum).unwrap_or(0));
                }
            }
            shift += added;
        }
        self.commit_undo();
        if self.apply_edits(edits).is_none() {
            return false;
        }
        let curswant = self.window.curswant();
        self.window.set_cursor(cursor, curswant);
        self.clamp_cursor();
        self.tab.diff.compared = None;
        true
    }

    /// `:diffput`: changes the other buffer, as an undo step of its own.
    fn diff_put_into(
        &mut self,
        buffer: BufferId,
        replacements: &[(usize, usize, Vec<String>)],
    ) -> bool {
        let Some(buf) = self.buffers.get(buffer) else {
            return false;
        };
        let modifiable = buf
            .options()
            .get(OptionId::Modifiable)
            .is_none_or(|v| *v == OptionValue::Bool(true));
        if !modifiable {
            self.error("E21: Cannot make changes, 'modifiable' is off");
            return false;
        }
        let text = buf.text().clone();
        let Some(edits) = replacement_edits(&text, replacements) else {
            return false;
        };
        if self
            .apply_transactions(
                buffer,
                vec![crate::core::text::Transaction::new(edits)],
                crate::core::text::Bias::Left,
            )
            .is_empty()
        {
            return false;
        }
        self.tab.diff.compared = None;
        true
    }

    /// `zo`, `zc`, `za`, `zR`, `zM` on diff mode's collapsed regions.
    pub(super) fn fold_command(&mut self, command: FoldCommand) {
        let buffer = self.window.buffer();
        let in_diff = self.window_flag(&self.window, OptionId::Diff) && self.in_diff(buffer);
        // The regions of the text as it is, also within the comparison's debounce (review
        // M6 M-4).
        if !in_diff || !self.ensure_diff_fresh() || self.tab.diff.comparison.is_none() {
            self.error("E490: No fold found");
            self.fail();
            return;
        }
        self.redraw = true;
        let group = &mut self.tab.diff;
        match command {
            FoldCommand::OpenAll => {
                group.all_open = true;
                group.toggled.clear();
                return;
            }
            FoldCommand::CloseAll => {
                group.all_open = false;
                group.toggled.clear();
                self.cursor_to_closed_region();
                return;
            }
            _ => {}
        }
        let line = self.window.cursor().line.get();
        let region = self
            .tab
            .diff
            .index_of(buffer)
            .and_then(|index| self.tab.diff.region_at(index, line));
        let Some((key, _)) = region else {
            self.error("E490: No fold found");
            self.fail();
            return;
        };
        let group = &mut self.tab.diff;
        let open = group.is_open(key);
        let want = match command {
            FoldCommand::Open => true,
            FoldCommand::Close => false,
            _ => !open,
        };
        group.toggled.insert(key, want);
        if !want {
            self.cursor_to_closed_region();
        }
    }

    /// Puts the cursor on the summary line of the collapsed region it is in, as on a closed
    /// fold in Vim, and scrolls to it (review M6 M-4).
    fn cursor_to_closed_region(&mut self) {
        let line = self.window.cursor().line.get();
        if let Some(region) = self.closed_region_at(line) {
            let at = Position::new(LineIdx::new(region.start), ByteCol::ZERO);
            self.window.set_cursor_keep_curswant(at);
        }
        self.scroll_to_cursor();
    }

    // ---------------------------------------------------------------------------------------
    // 'scrollbind' and 'cursorbind'.
    // ---------------------------------------------------------------------------------------

    /// Moves the windows bound to the current one after it scrolled or its cursor moved
    /// (Vim's `do_check_scrollbind()` and `do_check_cursorbind()`); in diff mode they show
    /// the corresponding lines.
    fn sync_bound_windows(&mut self) {
        let now = BindState {
            window: self.window_id(),
            top: self.window.top_line().get(),
            fill: self.window.top_fill(),
            cursor: self.window.cursor(),
        };
        let before = self.diff_bind.replace(now);
        let Some(before) = before.filter(|b| b.window == now.window) else {
            return;
        };
        let scrolled = (before.top, before.fill) != (now.top, now.fill);
        let moved = before.cursor != now.cursor;
        let scrollbind = self.flag_option(OptionId::ScrollBind);
        let cursorbind = self.flag_option(OptionId::CursorBind);
        if !(scrolled && scrollbind) && !(moved && cursorbind) {
            return;
        }
        let others: Vec<WindowId> = self
            .window_ids()
            .into_iter()
            .filter(|&id| id != now.window)
            .collect();
        for id in others {
            if scrolled && scrollbind {
                self.scroll_bound(id, before, now);
            }
            if moved && cursorbind {
                self.move_bound_cursor(id, now.cursor);
            }
        }
    }

    /// The indexes in the diff of the current window's buffer and of window `id`'s, when both
    /// windows are in diff mode and the comparison is there.
    fn diff_pair(&self, id: WindowId) -> Option<(usize, usize)> {
        let other = self.window_by_id(id)?;
        if !self.window_flag(&self.window, OptionId::Diff)
            || !self.window_flag(other, OptionId::Diff)
        {
            return None;
        }
        let group = &self.tab.diff;
        group.comparison.as_ref()?;
        Some((
            group.index_of(self.window.buffer())?,
            group.index_of(other.buffer())?,
        ))
    }

    fn scroll_bound(&mut self, id: WindowId, before: BindState, now: BindState) {
        let Some(other) = self.window_by_id(id) else {
            return;
        };
        if !self.window_flag(other, OptionId::ScrollBind) {
            return;
        }
        let lines = self
            .buffers
            .get(other.buffer())
            .map_or(1, |b| b.text().len_lines());
        let (top, fill) = match self.diff_pair(id) {
            Some((from, to)) => self
                .tab
                .diff
                .comparison
                .as_ref()
                .map_or((0, 0), |c| c.align_top(from, now.top, now.fill, to)),
            None => {
                let delta = signed(now.top) - signed(before.top);
                let top = (signed(other.top_line().get()) + delta).clamp(0, signed(lines) - 1);
                (usize::try_from(top).unwrap_or(0), 0)
            }
        };
        let Some(other) = self.window_by_id_mut(id) else {
            return;
        };
        let top = top.min(lines.saturating_sub(1));
        other.set_top_line(LineIdx::new(top));
        other.set_top_fill(fill);
        // The cursor stays in the window, as Vim's cursor_correct() keeps it, among the
        // lines the window shows: collapsed regions take one row, filler rows take rows of
        // their own (review M6 H-4).
        let _ = self.with_window(id, |editor| {
            let cursor = editor.window.cursor();
            let Some(line) = editor
                .geometry()
                .map(|g| g.clamp_cursor(top, cursor.line.get()))
            else {
                return;
            };
            if line != cursor.line.get() {
                let at = Position::new(LineIdx::new(line), cursor.col);
                editor.window.set_cursor_keep_curswant(at);
            }
        });
        self.clamp_window_cursor(id);
        self.redraw = true;
    }

    fn move_bound_cursor(&mut self, id: WindowId, cursor: Position) {
        let Some(other) = self.window_by_id(id) else {
            return;
        };
        if !self.window_flag(other, OptionId::CursorBind) {
            return;
        }
        let line = match self.diff_pair(id) {
            Some((from, to)) => self
                .tab
                .diff
                .comparison
                .as_ref()
                .map_or(cursor.line.get(), |c| {
                    c.corresponding(from, cursor.line.get(), to)
                }),
            None => cursor.line.get(),
        };
        let curswant = self.window.curswant();
        let Some(other) = self.window_by_id_mut(id) else {
            return;
        };
        other.set_cursor(Position::new(LineIdx::new(line), cursor.col), curswant);
        self.clamp_window_cursor(id);
        // Scroll it to show the cursor, if 'scrollbind' did not, counting its collapsed
        // regions and filler rows (review M6 H-4).
        let _ = self.with_window(id, Self::scroll_to_cursor);
        self.redraw = true;
    }

    /// Puts the cursor of window `id` on a character of its buffer: its line within the
    /// buffer and its column on a character boundary, not past the end of the line.
    fn clamp_window_cursor(&mut self, id: WindowId) {
        let Some(buffer) = self.window_by_id(id).map(Window::buffer) else {
            return;
        };
        let Some(text) = self.buffers.get(buffer).map(|b| b.text().clone()) else {
            return;
        };
        let Some(window) = self.window_by_id_mut(id) else {
            return;
        };
        let cursor = window.cursor();
        let line = cursor.line.min(text.last_line());
        let len = text.line_len(line).unwrap_or(0);
        let mut col = cursor.col.get().min(len.saturating_sub(1));
        let start = text.line_to_byte(line).map_or(0, ByteIdx::get);
        while col > 0 && !text.is_char_boundary(ByteIdx::new(start + col)) {
            col -= 1;
        }
        window.set_cursor_keep_curswant(Position::new(line, ByteCol::new(col)));
    }
}

fn signed(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// The edits that replace, for each `(at, count, lines)`, the `count` lines from line `at`
/// (from 0) of `text` with `lines`, as diff mode counts lines: an empty text has none. The
/// replacements are in order and apart.
pub(super) fn replacement_edits(
    text: &Text,
    replacements: &[(usize, usize, Vec<String>)],
) -> Option<Vec<Edit>> {
    let total = diff::line_count(text);
    let len = text.len_bytes();
    let start_of = |line: usize| -> Option<usize> {
        if line >= total {
            Some(len)
        } else {
            text.line_to_byte(LineIdx::new(line)).ok().map(ByteIdx::get)
        }
    };
    let mut edits = Vec::with_capacity(replacements.len());
    for (at, count, lines) in replacements {
        let (at, count) = (*at, *count);
        let end = at + count;
        if end > total {
            return None;
        }
        let edit = if count == 0 {
            if lines.is_empty() {
                continue;
            }
            if total == 0 {
                Edit::insert(ByteIdx::new(0), lines.join("\n"))
            } else if at >= total {
                // After the last line, which has no line break of its own.
                Edit::insert(ByteIdx::new(len), format!("\n{}", lines.join("\n")))
            } else {
                let mut block = lines.join("\n");
                block.push('\n');
                Edit::insert(ByteIdx::new(start_of(at)?), block)
            }
        } else if !lines.is_empty() {
            let start = start_of(at)?;
            let last = LineIdx::new(end - 1);
            let stop = text.line_to_byte(last).ok()?.get() + text.line_len(last)?;
            Edit::new(ByteIdx::new(start)..ByteIdx::new(stop), lines.join("\n"))
        } else if end < total {
            Edit::delete(ByteIdx::new(start_of(at)?)..ByteIdx::new(start_of(end)?))
        } else if at > 0 {
            // The last lines go, with the line break before them.
            let prev = LineIdx::new(at - 1);
            let from = text.line_to_byte(prev).ok()?.get() + text.line_len(prev)?;
            Edit::delete(ByteIdx::new(from)..ByteIdx::new(len))
        } else {
            Edit::delete(ByteIdx::new(0)..ByteIdx::new(len))
        };
        edits.push(edit);
    }
    Some(edits)
}

#[cfg(test)]
mod tests;
