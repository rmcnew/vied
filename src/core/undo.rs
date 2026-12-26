//! The undo tree (design §5.4, `:help undo-tree`).
//!
//! Every committed undo step is a node holding the transactions of one change group (one
//! Normal-mode command, one Insert session, one `:s`), their inverses, the cursor position
//! before the change, a sequence number, and a timestamp from the editor's
//! [`Clock`](crate::core::clock::Clock). Node 0 is the origin: the text as it was read. Undoing
//! moves to the parent; a change made after undoing starts a new branch, as in Vim.
//!
//! The tree never touches text. Each move returns an [`UndoPlan`]: the transactions to apply,
//! in order, which the buffer applies and passes through the editor's change hook like any
//! other change.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use contracts::invariant;
use serde::{Deserialize, Serialize};

use crate::core::text::{ChangeSet, Position, Text, Transaction, TransactionFault};

/// The sequence number of an undo state: the number of the change that produced it, or 0 for
/// the origin (`:help undo-branches`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct UndoSeq(u64);

impl UndoSeq {
    /// The origin: the text before any recorded change.
    pub const ORIGIN: Self = Self(0);

    /// Wraps a raw sequence number.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the raw sequence number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for UndoSeq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// One node of the tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct UndoNode {
    parent: Option<UndoSeq>,
    children: Vec<UndoSeq>,
    /// The child that redo follows: the one most recently created or undone.
    redo_child: Option<UndoSeq>,
    changes: Vec<Transaction>,
    inverses: Vec<Transaction>,
    /// The cursor before the change (Vim's `uh_cursor`).
    cursor: Position,
    time: Duration,
    /// The number of the write that saved this state, or 0.
    save_nr: u64,
}

/// A change group being built; committed as one node.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct PendingGroup {
    changes: Vec<Transaction>,
    inverses: Vec<Transaction>,
    cursor: Option<Position>,
    /// When the first change was made: the step's time, as Vim stamps it.
    time: Option<Duration>,
}

/// One node undone or redone by an [`UndoPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoStep {
    /// The transactions to apply, in order.
    pub transactions: Vec<Transaction>,
    /// `true` when the node is undone, `false` when it is redone.
    pub undo: bool,
    /// The node's sequence number.
    pub seq: UndoSeq,
    /// The cursor before the node's change was first made.
    pub cursor: Position,
    /// When the node's change was made.
    pub time: Duration,
}

/// The moves through the tree that reach a target state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UndoPlan {
    /// The nodes to undo and redo, in order.
    pub steps: Vec<UndoStep>,
}

impl UndoPlan {
    /// Returns `true` if the plan moves nowhere.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

/// A state with no later changes, as `:undolist` shows it (`:help :undolist`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndoLeaf {
    /// The state's sequence number.
    pub seq: UndoSeq,
    /// The number of changes from the origin to the state.
    pub changes: usize,
    /// When its change was made, by the editor's clock.
    pub time: Duration,
    /// The number of the write that saved it, or 0.
    pub save_nr: u64,
}

/// Why an undo tree read from an undo file cannot be used (plan M9.1): the file was damaged,
/// or written for other text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UndoTreeError {
    /// A state the tree refers to is not in it.
    #[error("undo state {seq} is missing")]
    Missing {
        /// The missing state.
        seq: UndoSeq,
    },
    /// A state's links to its parent and children disagree, or it cannot be reached from the
    /// origin.
    #[error("undo state {seq} is linked inconsistently")]
    Link {
        /// The state.
        seq: UndoSeq,
    },
    /// A state's change or its inverse does not apply to the text.
    #[error("undo state {seq} does not apply to the text: {fault}")]
    Replay {
        /// The state.
        seq: UndoSeq,
        /// What is wrong with its change.
        fault: TransactionFault,
    },
    /// A state's change and its inverse do not undo each other on the text, so that undoing
    /// and redoing it would not give back the text it was made from.
    #[error("undo state {seq} does not give back the text it was made from")]
    Mismatch {
        /// The state.
        seq: UndoSeq,
    },
}

/// A unit of time travel for `:earlier` and `:later` (`:help :earlier`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimeStep {
    /// A number of changes, as `g-` and `g+`.
    Changes(u64),
    /// A length of time.
    Time(Duration),
    /// A number of file writes.
    Writes(u64),
}

/// Vim's undo tree.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use std::time::Duration;
/// use guru::core::text::{ByteIdx, Edit, Position, Text, Transaction};
/// use guru::core::undo::UndoTree;
///
/// let mut text = Text::from("abc");
/// let mut tree = UndoTree::new(Duration::ZERO);
/// let change = text.apply(&Transaction::single(Edit::insert(ByteIdx::new(3), "d")))?;
/// tree.record(&change, Position::default(), Duration::from_secs(1));
/// tree.commit(1000);
/// assert!(tree.is_modified());
///
/// for step in tree.undo(1).steps {
///     for transaction in &step.transactions {
///         text.apply(transaction)?;
///     }
/// }
/// assert_eq!(text.contents(), "abc");
/// assert!(!tree.is_modified());
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoTree {
    nodes: BTreeMap<UndoSeq, UndoNode>,
    root: UndoSeq,
    current: UndoSeq,
    last_seq: UndoSeq,
    /// The state last written, if it is still in the tree.
    saved: Option<UndoSeq>,
    /// Changes were made that the tree did not record (`undolevels` is negative), and the
    /// history before them was dropped, since it no longer led to the text.
    unrecorded: bool,
    save_nr_last: u64,
    #[serde(skip)]
    pending: Option<PendingGroup>,
}

impl Default for UndoTree {
    fn default() -> Self {
        Self::new(Duration::ZERO)
    }
}

#[invariant(self.nodes.contains_key(&self.current), "the current state is in the tree")]
#[invariant(self.nodes.contains_key(&self.root), "the origin is in the tree")]
impl UndoTree {
    /// Creates a tree whose origin is the text as it is now, counted as saved.
    #[must_use]
    pub fn new(time: Duration) -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            UndoSeq::ORIGIN,
            UndoNode {
                parent: None,
                children: Vec::new(),
                redo_child: None,
                changes: Vec::new(),
                inverses: Vec::new(),
                cursor: Position::default(),
                time,
                save_nr: 0,
            },
        );
        Self {
            nodes,
            root: UndoSeq::ORIGIN,
            current: UndoSeq::ORIGIN,
            last_seq: UndoSeq::ORIGIN,
            saved: Some(UndoSeq::ORIGIN),
            unrecorded: false,
            save_nr_last: 0,
            pending: None,
        }
    }

    /// Returns the sequence number of the current state.
    #[must_use]
    pub fn current(&self) -> UndoSeq {
        self.current
    }

    /// Returns the highest sequence number used so far.
    #[must_use]
    pub fn last_seq(&self) -> UndoSeq {
        self.last_seq
    }

    /// Returns the number of states in the tree, the origin included.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` if the tree holds only the origin.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.len() == 1
    }

    /// Returns `true` if the text differs from the state last written (design §5.1).
    #[must_use]
    pub fn is_modified(&self) -> bool {
        self.unrecorded || self.pending.is_some() || self.saved != Some(self.current)
    }

    /// Returns `true` if the text has changes the tree did not record (`undolevels` was
    /// negative) since it was last written. The history from before them was dropped, as Vim
    /// drops it (`:help 'undolevels'`): the tree's origin is the text as they left it.
    #[must_use]
    pub fn has_unrecorded(&self) -> bool {
        self.unrecorded
    }

    /// Returns `true` while a change group is being built.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Returns `true` if there is a change to undo.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.current != self.root
    }

    /// Returns `true` if there is a change to redo along the current branch.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.node(self.current)
            .is_some_and(|node| node.redo_child.is_some())
    }

    /// Returns the cursor recorded for the current state's change, or `None` at the origin.
    #[must_use]
    pub fn current_cursor(&self) -> Option<Position> {
        (self.current != self.root)
            .then(|| self.node(self.current).map(|node| node.cursor))
            .flatten()
    }

    /// Adds an applied change, made at `time`, to the group being built. `cursor` is the
    /// cursor position before the change; the first change of a group sets the group's
    /// cursor and time.
    pub fn record(&mut self, change: &ChangeSet, cursor: Position, time: Duration) {
        let group = self.pending.get_or_insert_with(PendingGroup::default);
        group.cursor.get_or_insert(cursor);
        group.time.get_or_insert(time);
        group.changes.push(change.transaction().clone());
        group.inverses.push(change.inverse().clone());
    }

    /// Commits the group being built as one undo step, the child of the current state, and
    /// prunes the oldest steps beyond `levels` (`undolevels`). With a negative `levels`, no
    /// history is kept: the change cannot be undone, and the history before it is dropped,
    /// as Vim drops it (`:help 'undolevels'`), because its steps no longer lead to the text.
    /// Returns the new state's sequence number, or `None` if the group was empty or history
    /// is off.
    #[ensures(
        ret.is_some() -> self.current == self.last_seq,
        "a committed change becomes the current state"
    )]
    #[ensures(
        (ret.is_none() && old(self.has_pending_changes()))
            -> (self.is_empty() && self.is_modified()),
        "a change the tree does not record drops the history"
    )]
    pub fn commit(&mut self, levels: i64) -> Option<UndoSeq> {
        let group = self.pending.take()?;
        if group.changes.is_empty() {
            return None;
        }
        let time = group.time.unwrap_or_default();
        // A sequence number that is free: higher than any in the tree. A tree read from a
        // damaged undo file could have used them up; the history then starts again.
        let next = self
            .last_seq
            .0
            .checked_add(1)
            .map(UndoSeq)
            .filter(|seq| !self.nodes.contains_key(seq));
        let Some(seq) = next.filter(|_| levels >= 0) else {
            self.drop_history(time);
            return None;
        };
        let node = UndoNode {
            parent: Some(self.current),
            children: Vec::new(),
            redo_child: None,
            changes: group.changes,
            inverses: group.inverses,
            cursor: group.cursor.unwrap_or_default(),
            time,
            save_nr: 0,
        };
        if let Some(parent) = self.nodes.get_mut(&self.current) {
            parent.children.push(seq);
            parent.redo_child = Some(seq);
        }
        self.nodes.insert(seq, node);
        self.last_seq = seq;
        self.current = seq;
        // `undolevels=0` keeps one step, which `u` then toggles (Vi-compatible undo).
        let keep = usize::try_from(levels).unwrap_or(usize::MAX).max(1);
        self.prune(keep);
        Some(seq)
    }

    /// Drops the group being built without committing it. Its changes stay in the text, so
    /// the text counts as modified until the next write, and the history before them is
    /// dropped, as [`UndoTree::commit`] drops it with a negative `levels`.
    #[ensures(
        old(self.has_pending_changes()) -> (self.is_empty() && self.is_modified()),
        "a change the tree does not record drops the history"
    )]
    pub fn abandon_pending(&mut self) {
        if let Some(group) = self.pending.take()
            && !group.changes.is_empty()
        {
            self.drop_history(group.time.unwrap_or_default());
        }
    }

    /// Returns `true` while a change group with changes is being built.
    fn has_pending_changes(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|group| !group.changes.is_empty())
    }

    /// Replaces the history with one origin, the text as it is now, after changes the tree
    /// did not record: undoing the old steps would apply them to text they were not made
    /// for. The origin keeps the current sequence number, so that numbers keep growing, unless
    /// they ran out. The text differs from the file until it is written again.
    fn drop_history(&mut self, time: Duration) {
        let seq = if self.last_seq.0 == u64::MAX {
            UndoSeq::ORIGIN
        } else {
            self.last_seq
        };
        self.nodes.clear();
        self.nodes.insert(
            seq,
            UndoNode {
                parent: None,
                children: Vec::new(),
                redo_child: None,
                changes: Vec::new(),
                inverses: Vec::new(),
                cursor: Position::default(),
                time,
                save_nr: 0,
            },
        );
        self.root = seq;
        self.current = seq;
        self.last_seq = seq;
        self.saved = None;
        self.unrecorded = true;
    }

    /// Records that the current state was written to the file.
    pub fn mark_saved(&mut self) {
        self.save_nr_last = self.save_nr_last.saturating_add(1);
        let nr = self.save_nr_last;
        if let Some(node) = self.nodes.get_mut(&self.current) {
            node.save_nr = nr;
        }
        self.saved = Some(self.current);
        self.unrecorded = false;
    }

    /// Takes this tree, read from an undo file and checked with [`UndoTree::validate`], as the
    /// history of text just read from the file: the current state is the file's contents.
    #[ensures(!self.is_modified(), "a restored tree is the file as read")]
    pub fn mark_restored(&mut self) {
        self.saved = Some(self.current);
        self.unrecorded = false;
        self.pending = None;
    }

    /// Records that the state `seq` was written to the file, although the text has changed
    /// since, as when it was changed while it was being written. Changes the tree did not
    /// record still count as unsaved. If `seq` is no longer in the tree, no state matches the
    /// file.
    pub fn mark_saved_at(&mut self, seq: UndoSeq) {
        self.save_nr_last = self.save_nr_last.saturating_add(1);
        let nr = self.save_nr_last;
        match self.nodes.get_mut(&seq) {
            Some(node) => {
                node.save_nr = nr;
                self.saved = Some(seq);
            }
            None => self.saved = None,
        }
    }

    /// Plans undoing `count` changes along the current branch (`u`).
    pub fn undo(&mut self, count: usize) -> UndoPlan {
        let mut plan = UndoPlan::default();
        for _ in 0..count.max(1) {
            let Some(step) = self.undo_one() else { break };
            plan.steps.push(step);
        }
        plan
    }

    /// Plans redoing `count` changes along the current branch (`<C-r>`).
    pub fn redo(&mut self, count: usize) -> UndoPlan {
        let mut plan = UndoPlan::default();
        for _ in 0..count.max(1) {
            let Some(step) = self.redo_one() else { break };
            plan.steps.push(step);
        }
        plan
    }

    /// Plans moving to the state with sequence number `target` (`:undo {N}`), across
    /// branches. Returns `None` if there is no such state.
    pub fn goto(&mut self, target: UndoSeq) -> Option<UndoPlan> {
        if !self.nodes.contains_key(&target) {
            return None;
        }
        // Undo up to the common ancestor, then redo down to the target.
        let up = self.ancestors(self.current);
        let down = self.ancestors(target);
        let common = up
            .iter()
            .copied()
            .find(|seq| down.contains(seq))
            .unwrap_or(self.root);
        let mut plan = UndoPlan::default();
        while self.current != common {
            let Some(step) = self.undo_one() else { break };
            plan.steps.push(step);
        }
        let path: Vec<UndoSeq> = down
            .iter()
            .copied()
            .take_while(|seq| *seq != common)
            .collect();
        for seq in path.into_iter().rev() {
            if let Some(parent) = self.node(seq).and_then(|node| node.parent)
                && let Some(node) = self.nodes.get_mut(&parent)
            {
                node.redo_child = Some(seq);
            }
            let Some(step) = self.redo_one() else { break };
            plan.steps.push(step);
        }
        Some(plan)
    }

    /// Returns the states without later changes, oldest first (`:undolist`).
    #[must_use]
    pub fn leaves(&self) -> Vec<UndoLeaf> {
        self.nodes
            .iter()
            .filter(|(seq, node)| node.children.is_empty() && **seq != self.root)
            .map(|(seq, node)| UndoLeaf {
                seq: *seq,
                changes: self.ancestors(*seq).len().saturating_sub(1),
                time: node.time,
                save_nr: node.save_nr,
            })
            .collect()
    }

    /// Plans moving back in time (`g-`, `:earlier`).
    pub fn earlier(&mut self, step: TimeStep) -> UndoPlan {
        let target = match step {
            TimeStep::Changes(n) => self.existing_at_or_before(self.current.0.saturating_sub(n)),
            TimeStep::Time(span) => {
                let now = self.node(self.current).map_or(Duration::ZERO, |n| n.time);
                self.closest_in_time(now.saturating_sub(span), true)
            }
            TimeStep::Writes(n) => {
                let cur = self.save_nr_cur();
                let at_write = self
                    .node(self.current)
                    .is_some_and(|node| node.save_nr != 0 && node.save_nr == cur);
                // With changes since the last write, one step back is that write.
                let wanted = if at_write {
                    cur.saturating_sub(n)
                } else {
                    cur.saturating_sub(n.saturating_sub(1))
                };
                self.state_of_write(wanted).unwrap_or(self.root)
            }
        };
        self.goto(target).unwrap_or_default()
    }

    /// Plans moving forward in time (`g+`, `:later`).
    pub fn later(&mut self, step: TimeStep) -> UndoPlan {
        let target = match step {
            TimeStep::Changes(n) => self.existing_at_or_after(self.current.0.saturating_add(n)),
            TimeStep::Time(span) => {
                let now = self.node(self.current).map_or(Duration::ZERO, |n| n.time);
                self.closest_in_time(now.saturating_add(span), false)
            }
            TimeStep::Writes(n) => {
                let wanted = self.save_nr_cur().saturating_add(n);
                if wanted > self.save_nr_last {
                    self.last_seq
                } else {
                    self.state_of_write(wanted).unwrap_or(self.last_seq)
                }
            }
        };
        self.goto(target).unwrap_or_default()
    }

    fn node(&self, seq: UndoSeq) -> Option<&UndoNode> {
        self.nodes.get(&seq)
    }

    fn undo_one(&mut self) -> Option<UndoStep> {
        let seq = self.current;
        let node = self.nodes.get(&seq)?;
        let parent = node.parent?;
        let step = UndoStep {
            transactions: node.inverses.iter().rev().cloned().collect(),
            undo: true,
            seq,
            cursor: node.cursor,
            time: node.time,
        };
        if let Some(parent_node) = self.nodes.get_mut(&parent) {
            parent_node.redo_child = Some(seq);
        }
        self.current = parent;
        Some(step)
    }

    fn redo_one(&mut self) -> Option<UndoStep> {
        let child = self.node(self.current)?.redo_child?;
        let node = self.nodes.get(&child)?;
        let step = UndoStep {
            transactions: node.changes.clone(),
            undo: false,
            seq: child,
            cursor: node.cursor,
            time: node.time,
        };
        self.current = child;
        Some(step)
    }

    /// The state itself, then its parent, up to the origin.
    fn ancestors(&self, seq: UndoSeq) -> Vec<UndoSeq> {
        let mut out = Vec::new();
        let mut next = Some(seq);
        while let Some(seq) = next {
            // A path visits each state once; a longer one is a loop, which a tree built
            // here or checked by `validate` never has.
            if out.len() >= self.nodes.len() {
                crate::core::violation::report(
                    "UndoTree::ancestors",
                    "the parent links of the undo tree hold no loop",
                );
                break;
            }
            out.push(seq);
            next = self.node(seq).and_then(|node| node.parent);
        }
        out
    }

    fn existing_at_or_before(&self, seq: u64) -> UndoSeq {
        self.nodes
            .range(..=UndoSeq(seq))
            .next_back()
            .map_or(self.root, |(seq, _)| *seq)
    }

    fn existing_at_or_after(&self, seq: u64) -> UndoSeq {
        self.nodes
            .range(UndoSeq(seq)..)
            .next()
            .map_or(self.last_seq, |(seq, _)| *seq)
    }

    /// The state whose time is closest to `target`, among the states before the current one
    /// (`back`) or after it. Ties go to the lowest sequence number going back and the highest
    /// going forward, as in Vim's `undo_time()`.
    fn closest_in_time(&self, target: Duration, back: bool) -> UndoSeq {
        let distance = |time: Duration| time.abs_diff(target);
        let candidates = self.nodes.iter().filter(|(seq, _)| {
            if back {
                **seq <= self.current
            } else {
                **seq > self.current
            }
        });
        let mut best: Option<(Duration, UndoSeq)> = None;
        for (seq, node) in candidates {
            let d = distance(node.time);
            let better = match best {
                None => true,
                Some((bd, bseq)) => {
                    d < bd || d == bd && if back { *seq < bseq } else { *seq > bseq }
                }
            };
            if better {
                best = Some((d, *seq));
            }
        }
        best.map_or(if back { self.root } else { self.last_seq }, |(_, seq)| seq)
    }

    /// The number of the write after which the current state lies: the newest write of the
    /// current state or one of its ancestors.
    fn save_nr_cur(&self) -> u64 {
        self.ancestors(self.current)
            .into_iter()
            .filter_map(|seq| self.node(seq).map(|node| node.save_nr))
            .find(|nr| *nr != 0)
            .unwrap_or(0)
    }

    fn state_of_write(&self, nr: u64) -> Option<UndoSeq> {
        if nr == 0 {
            return Some(self.root);
        }
        self.nodes
            .iter()
            .find(|(_, node)| node.save_nr == nr)
            .map(|(seq, _)| *seq)
    }

    /// Drops the oldest steps until at most `keep` remain besides the origin. The oldest step
    /// is always a child of the origin. If it leads to the current state, it becomes the new
    /// origin and the other branches from the old origin are dropped, as Vim frees alternate
    /// branches with the oldest header; otherwise its whole branch is dropped.
    fn prune(&mut self, keep: usize) {
        while self.nodes.len().saturating_sub(1) > keep {
            let Some(oldest) = self
                .node(self.root)
                .and_then(|root| root.children.iter().min().copied())
            else {
                break;
            };
            if self.ancestors(self.current).contains(&oldest) {
                let siblings: Vec<UndoSeq> = self
                    .node(self.root)
                    .map(|root| {
                        root.children
                            .iter()
                            .copied()
                            .filter(|c| *c != oldest)
                            .collect()
                    })
                    .unwrap_or_default();
                for sibling in siblings {
                    self.remove_subtree(sibling);
                }
                let old_root = self.root;
                self.nodes.remove(&old_root);
                if self.saved == Some(old_root) {
                    self.saved = None;
                }
                if let Some(node) = self.nodes.get_mut(&oldest) {
                    node.parent = None;
                    node.changes.clear();
                    node.inverses.clear();
                }
                self.root = oldest;
            } else {
                if let Some(root) = self.nodes.get_mut(&self.root) {
                    root.children.retain(|c| *c != oldest);
                    if root.redo_child == Some(oldest) {
                        root.redo_child = root.children.last().copied();
                    }
                }
                self.remove_subtree(oldest);
            }
        }
    }

    fn remove_subtree(&mut self, seq: UndoSeq) {
        let mut stack = vec![seq];
        while let Some(seq) = stack.pop() {
            if let Some(node) = self.nodes.remove(&seq) {
                stack.extend(node.children);
            }
            if self.saved == Some(seq) {
                self.saved = None;
            }
        }
    }
}

// Outside the impl with invariants: a tree read from a file may break them, which is what these
// methods find out.
impl UndoTree {
    /// Checks a tree read from an undo file (plan M9.1), whose current state is `text`:
    /// every state is reached from the origin exactly once, through links that agree, from
    /// a lower sequence number to a higher one; and every change and its inverse apply to the
    /// text of the state they leave and undo each other there, so that every move through the
    /// tree gives back the text of the state it reaches. The tree comes from outside the
    /// program, so a tree that fails is never used: its moves could loop, fail part way, or
    /// change the text into something it never was.
    ///
    /// Applying a transaction gives its inverse, so the check compares the inverse each
    /// change gives with the one the tree holds, and the other way round: going up from the
    /// current state to the origin, each inverse applied to the text must give back the
    /// change, so that redoing it gives `text` again; going down every branch from the
    /// origin, each change applied must give back its inverse, so that undoing it gives the
    /// text it was made from. Each state's text is then the same whichever way it is reached.
    ///
    /// The check replays the changes from the current state to the origin and then every
    /// change once, on copies of the text (a copy costs O(1)), so it takes time in proportion
    /// to the history; run it off the event loop.
    ///
    /// # Errors
    ///
    /// Returns the first [`UndoTreeError`] found.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use std::time::Duration;
    /// use guru::core::text::{ByteIdx, Edit, Position, Text, Transaction};
    /// use guru::core::undo::UndoTree;
    ///
    /// let mut text = Text::from("abc");
    /// let mut tree = UndoTree::new(Duration::ZERO);
    /// let change = text.apply(&Transaction::single(Edit::insert(ByteIdx::new(3), "d")))?;
    /// tree.record(&change, Position::default(), Duration::from_secs(1));
    /// tree.commit(1000);
    /// tree.validate(&text)?;
    /// assert!(tree.validate(&Text::from("")).is_err());
    /// assert!(tree.validate(&Text::from("abcx")).is_err());
    /// # Ok(())
    /// # }
    /// ```
    pub fn validate(&self, text: &Text) -> Result<(), UndoTreeError> {
        self.validate_links()?;
        // Up from the current state to the origin, then down every branch.
        // The links were checked: the walk up ends at the origin.
        let mut origin = text.clone();
        let mut seq = self.current;
        while seq != self.root {
            let Some(node) = self.nodes.get(&seq) else {
                return Err(UndoTreeError::Missing { seq });
            };
            replay(
                &mut origin,
                node.inverses.iter().rev(),
                node.changes.iter().rev(),
                seq,
            )?;
            seq = node.parent.ok_or(UndoTreeError::Link { seq })?;
        }
        let mut stack = vec![(self.root, origin)];
        while let Some((seq, text)) = stack.pop() {
            let Some(node) = self.nodes.get(&seq) else {
                return Err(UndoTreeError::Missing { seq });
            };
            for &child in &node.children {
                let Some(child_node) = self.nodes.get(&child) else {
                    return Err(UndoTreeError::Missing { seq: child });
                };
                let mut after = text.clone();
                replay(
                    &mut after,
                    child_node.changes.iter(),
                    child_node.inverses.iter(),
                    child,
                )?;
                stack.push((child, after));
            }
        }
        Ok(())
    }

    /// The structural half of [`UndoTree::validate`].
    fn validate_links(&self) -> Result<(), UndoTreeError> {
        let missing = |seq| UndoTreeError::Missing { seq };
        let link = |seq| UndoTreeError::Link { seq };
        let root = self.nodes.get(&self.root).ok_or(missing(self.root))?;
        if root.parent.is_some() {
            return Err(link(self.root));
        }
        if !self.nodes.contains_key(&self.current) {
            return Err(missing(self.current));
        }
        if let Some(saved) = self.saved
            && !self.nodes.contains_key(&saved)
        {
            return Err(missing(saved));
        }
        // The next change needs a sequence number above every one in the tree.
        if self.last_seq.0 == u64::MAX {
            return Err(link(self.last_seq));
        }
        for (&seq, node) in &self.nodes {
            let mut children = BTreeSet::new();
            // A change is always numbered after the state it was made in.
            let consistent = seq <= self.last_seq
                && node.changes.len() == node.inverses.len()
                && node
                    .children
                    .iter()
                    .all(|c| *c > seq && children.insert(*c))
                && node.redo_child.is_none_or(|r| children.contains(&r));
            if !consistent {
                return Err(link(seq));
            }
            for &child in &node.children {
                let child_node = self.nodes.get(&child).ok_or(missing(child))?;
                if child_node.parent != Some(seq) {
                    return Err(link(child));
                }
            }
            if seq != self.root {
                let parent = node.parent.ok_or(link(seq))?;
                let parent_node = self.nodes.get(&parent).ok_or(missing(parent))?;
                if !parent_node.children.contains(&seq) {
                    return Err(link(seq));
                }
            }
        }
        // Each state names one parent, which lists it: reaching every state from the origin
        // rules out cycles.
        let mut reached = BTreeSet::new();
        let mut stack = vec![self.root];
        while let Some(seq) = stack.pop() {
            if !reached.insert(seq) {
                return Err(link(seq));
            }
            if let Some(node) = self.nodes.get(&seq) {
                stack.extend(node.children.iter().copied());
            }
        }
        match self.nodes.keys().find(|seq| !reached.contains(seq)) {
            Some(&seq) => Err(link(seq)),
            None => Ok(()),
        }
    }
}

/// Applies `transactions` to `text`, checking each first, so that a damaged undo file is an
/// error and never a contract violation; and checks that each gives the inverse in
/// `inverses` beside it, so that applying that inverse gives back the text it was applied to.
fn replay<'a>(
    text: &mut Text,
    transactions: impl Iterator<Item = &'a Transaction>,
    inverses: impl Iterator<Item = &'a Transaction>,
    seq: UndoSeq,
) -> Result<(), UndoTreeError> {
    for (transaction, inverse) in transactions.zip(inverses) {
        transaction
            .validate(text)
            .map_err(|fault| UndoTreeError::Replay { seq, fault })?;
        // Checked just above; a failure here would be a bug in the check.
        let change = match text.apply(transaction) {
            Ok(change) => change,
            Err(error) => {
                tracing::warn!(%error, "a checked undo transaction did not apply");
                return Err(UndoTreeError::Link { seq });
            }
        };
        if change.inverse() != inverse {
            return Err(UndoTreeError::Mismatch { seq });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::text::{ByteIdx, Edit};
    use proptest::prelude::*;

    struct Fixture {
        text: Text,
        tree: UndoTree,
        time: u64,
    }

    impl Fixture {
        fn new(s: &str) -> Self {
            Self {
                text: Text::from(s),
                tree: UndoTree::new(Duration::ZERO),
                time: 0,
            }
        }

        fn change(&mut self, at: usize, insert: &str) {
            let change = self
                .text
                .apply(&Transaction::single(Edit::insert(ByteIdx::new(at), insert)))
                .expect("well formed");
            self.time += 1;
            self.tree
                .record(&change, Position::default(), Duration::from_secs(self.time));
            self.tree.commit(1000);
        }

        fn run(&mut self, plan: UndoPlan) -> usize {
            let n = plan.steps.len();
            for step in plan.steps {
                for transaction in &step.transactions {
                    self.text.apply(transaction).expect("plans apply");
                }
            }
            n
        }
    }

    /// A tree with branches: "ab" then undo, "ac", then "acd".
    fn branched() -> Fixture {
        let mut f = Fixture::new("a");
        f.change(1, "b");
        let plan = f.tree.undo(1);
        f.run(plan);
        f.change(1, "c");
        f.change(2, "d");
        f
    }

    #[test]
    fn a_tree_read_back_validates_against_its_text() {
        let f = branched();
        let json = serde_json::to_string(&f.tree).expect("encodes");
        let read: UndoTree = serde_json::from_str(&json).expect("decodes");
        assert_eq!(read, f.tree);
        assert_eq!(read.validate(&f.text), Ok(()));
        // Every state is reachable after validation, across branches.
        let mut f2 = Fixture {
            text: f.text.clone(),
            tree: read,
            time: 10,
        };
        let plan = f2.tree.goto(UndoSeq::new(1)).expect("state 1 exists");
        f2.run(plan);
        assert_eq!(f2.text.contents(), "ab");
    }

    #[test]
    fn validation_rejects_other_text() {
        let f = branched();
        assert!(matches!(
            f.tree.validate(&Text::from("zz")),
            Err(UndoTreeError::Replay { .. })
        ));
    }

    /// Edits the JSON form of a tree and reads it back.
    fn tampered(tree: &UndoTree, edit: impl FnOnce(&mut serde_json::Value)) -> UndoTree {
        let mut value = serde_json::to_value(tree).expect("encodes");
        edit(&mut value);
        serde_json::from_value(value).expect("still a tree")
    }

    #[test]
    fn validation_rejects_broken_links_and_cycles() {
        let f = branched();
        // A child that names another parent.
        let tree = tampered(&f.tree, |v| v["nodes"]["3"]["parent"] = 1.into());
        assert!(matches!(
            tree.validate(&f.text),
            Err(UndoTreeError::Link { .. })
        ));
        // A missing current state.
        let tree = tampered(&f.tree, |v| v["current"] = 99.into());
        assert_eq!(
            tree.validate(&f.text),
            Err(UndoTreeError::Missing {
                seq: UndoSeq::new(99)
            })
        );
        // A cycle away from the origin: 2 and 3 name each other.
        let tree = tampered(&f.tree, |v| {
            v["nodes"]["0"]["children"] = serde_json::json!([1]);
            v["nodes"]["0"]["redo_child"] = 1.into();
            v["nodes"]["2"]["parent"] = 3.into();
            v["nodes"]["3"]["children"] = serde_json::json!([2]);
        });
        assert!(matches!(
            tree.validate(&f.text),
            Err(UndoTreeError::Link { .. } | UndoTreeError::Missing { .. })
        ));
        // A state listed twice.
        let tree = tampered(&f.tree, |v| {
            v["nodes"]["0"]["children"] = serde_json::json!([1, 2, 2]);
        });
        assert!(matches!(
            tree.validate(&f.text),
            Err(UndoTreeError::Link { .. })
        ));
        // A change without its inverse.
        let tree = tampered(&f.tree, |v| {
            v["nodes"]["3"]["inverses"] = serde_json::json!([]);
        });
        assert!(matches!(
            tree.validate(&f.text),
            Err(UndoTreeError::Link { .. })
        ));
    }

    #[test]
    fn a_restored_tree_counts_as_saved() {
        let mut f = branched();
        assert!(f.tree.is_modified());
        f.tree.mark_restored();
        assert!(!f.tree.is_modified());
        let plan = f.tree.undo(1);
        f.run(plan);
        assert!(f.tree.is_modified());
    }

    #[test]
    fn undo_and_redo_follow_the_current_branch() {
        let mut f = Fixture::new("");
        f.change(0, "a");
        f.change(1, "b");
        let plan = f.tree.undo(1);
        f.run(plan);
        assert_eq!(f.text.contents(), "a");
        // A new change after undoing starts a branch (`:help undo-branches`).
        f.change(1, "c");
        assert_eq!(f.tree.current(), UndoSeq::new(3));
        let plan = f.tree.undo(1);
        f.run(plan);
        let plan = f.tree.redo(1);
        f.run(plan);
        assert_eq!(f.text.contents(), "ac");
        let plan = f.tree.undo(5);
        assert_eq!(f.run(plan), 2);
        assert_eq!(f.text.contents(), "");
        assert!(!f.tree.can_undo());
    }

    #[test]
    fn chronological_moves_cross_branches() {
        let mut f = Fixture::new("");
        f.change(0, "a"); // 1
        f.change(1, "b"); // 2
        let plan = f.tree.undo(1);
        f.run(plan);
        f.change(1, "c"); // 3, a branch beside 2
        let plan = f.tree.earlier(TimeStep::Changes(1));
        f.run(plan);
        assert_eq!(f.text.contents(), "ab");
        assert_eq!(f.tree.current(), UndoSeq::new(2));
        let plan = f.tree.earlier(TimeStep::Changes(1));
        f.run(plan);
        assert_eq!(f.text.contents(), "a");
        let plan = f.tree.later(TimeStep::Changes(2));
        f.run(plan);
        assert_eq!(f.text.contents(), "ac");
        let plan = f.tree.goto(UndoSeq::ORIGIN).expect("origin exists");
        f.run(plan);
        assert_eq!(f.text.contents(), "");
    }

    #[test]
    fn time_travel_finds_the_closest_state() {
        let mut f = Fixture::new("");
        for (i, c) in ["a", "b", "c", "d"].into_iter().enumerate() {
            f.change(i, c); // at 1 s, 2 s, 3 s, 4 s
        }
        let plan = f.tree.earlier(TimeStep::Time(Duration::from_secs(2)));
        f.run(plan);
        assert_eq!(f.text.contents(), "ab");
        let plan = f.tree.later(TimeStep::Time(Duration::from_secs(1)));
        f.run(plan);
        assert_eq!(f.text.contents(), "abc");
        let plan = f.tree.earlier(TimeStep::Time(Duration::from_secs(100)));
        f.run(plan);
        assert_eq!(f.text.contents(), "");
    }

    #[test]
    fn file_writes_are_states_to_travel_to() {
        let mut f = Fixture::new("");
        f.change(0, "a");
        f.tree.mark_saved(); // write 1 at "a"
        f.change(1, "b");
        f.change(2, "c");
        f.tree.mark_saved(); // write 2 at "abc"
        f.change(3, "d");
        assert!(f.tree.is_modified());
        // Changes since the last write: one write back is that write.
        let plan = f.tree.earlier(TimeStep::Writes(1));
        f.run(plan);
        assert_eq!(f.text.contents(), "abc");
        assert!(!f.tree.is_modified());
        let plan = f.tree.earlier(TimeStep::Writes(1));
        f.run(plan);
        assert_eq!(f.text.contents(), "a");
        let plan = f.tree.earlier(TimeStep::Writes(1));
        f.run(plan);
        assert_eq!(f.text.contents(), "");
        let plan = f.tree.later(TimeStep::Writes(9));
        f.run(plan);
        assert_eq!(f.text.contents(), "abcd");
    }

    #[test]
    fn a_state_written_before_later_changes_becomes_the_save_point() {
        let mut f = Fixture::new("");
        f.change(0, "a");
        let written = f.tree.current();
        f.change(1, "b"); // made while "a" was being written
        f.tree.mark_saved_at(written);
        assert!(f.tree.is_modified(), "the text differs from the file");
        let plan = f.tree.undo(1);
        f.run(plan);
        assert_eq!(f.text.contents(), "a");
        assert!(!f.tree.is_modified(), "the written state is the save point");
        // It counts as a write for `:earlier {N}f`.
        let plan = f.tree.later(TimeStep::Changes(1));
        f.run(plan);
        let plan = f.tree.earlier(TimeStep::Writes(1));
        f.run(plan);
        assert_eq!(f.text.contents(), "a");
    }

    #[test]
    fn a_written_state_pruned_meanwhile_leaves_no_save_point() {
        let mut f = Fixture::new("");
        f.change(0, "a");
        let gone = UndoSeq(99);
        f.tree.mark_saved_at(gone);
        assert!(f.tree.is_modified());
        let plan = f.tree.undo(1);
        f.run(plan);
        assert!(
            f.tree.is_modified(),
            "the origin is no longer the file's text"
        );
    }

    #[test]
    fn the_modified_state_follows_the_save_point() {
        let mut f = Fixture::new("x");
        assert!(!f.tree.is_modified());
        f.change(0, "a");
        assert!(f.tree.is_modified());
        let plan = f.tree.undo(1);
        f.run(plan);
        assert!(!f.tree.is_modified());
    }

    #[test]
    fn negative_undolevels_keep_no_history_but_track_modification() {
        let mut tree = UndoTree::new(Duration::ZERO);
        let mut text = Text::from("");
        let change = text
            .apply(&Transaction::single(Edit::insert(ByteIdx::ZERO, "a")))
            .expect("well formed");
        tree.record(&change, Position::default(), Duration::ZERO);
        assert_eq!(tree.commit(-1), None);
        assert!(tree.is_modified());
        assert!(!tree.can_undo());
        tree.mark_saved();
        assert!(!tree.is_modified());
    }

    /// Records an insertion at `at` without committing it.
    fn record_insert(f: &mut Fixture, at: usize, insert: &str) {
        let change = f
            .text
            .apply(&Transaction::single(Edit::insert(ByteIdx::new(at), insert)))
            .expect("well formed");
        f.tree
            .record(&change, Position::default(), Duration::from_secs(50));
    }

    #[test]
    fn a_change_with_negative_undolevels_drops_the_earlier_history() {
        // Regression (review M9 H-3): the old steps stayed, and undoing applied them to text
        // they were not made for. `:help 'undolevels'`: -1 then a change clears the history.
        let mut f = Fixture::new("");
        f.change(0, "a");
        f.change(1, "b");
        record_insert(&mut f, 2, "c");
        assert_eq!(f.tree.commit(-1), None);
        assert!(f.tree.is_empty());
        assert!(!f.tree.can_undo());
        assert!(f.tree.is_modified());
        assert!(f.tree.undo(1).is_empty());
        // Sequence numbers keep growing, and history starts again from here.
        f.change(3, "d");
        assert_eq!(f.tree.current(), UndoSeq::new(3));
        let plan = f.tree.undo(5);
        assert_eq!(f.run(plan), 1);
        assert_eq!(f.text.contents(), "abc");
        assert!(f.tree.is_modified(), "the origin is not the file's text");
        assert_eq!(f.tree.validate(&f.text), Ok(()));
        // Written, the origin is the file.
        let plan = f.tree.redo(1);
        f.run(plan);
        f.tree.mark_saved();
        assert!(!f.tree.is_modified());
    }

    #[test]
    fn an_abandoned_group_drops_the_earlier_history() {
        let mut f = Fixture::new("");
        f.change(0, "a");
        record_insert(&mut f, 1, "b");
        f.tree.abandon_pending();
        assert!(f.tree.is_empty());
        assert!(f.tree.is_modified());
        assert_eq!(f.tree.validate(&f.text), Ok(()));
    }

    #[test]
    fn validation_rejects_a_last_sequence_number_at_the_limit() {
        // Regression (review M9 H-1): a tree whose numbers had run out passed, and the next
        // change reused the current state's number, making it its own parent.
        let f = branched();
        let tree = tampered(&f.tree, |v| v["last_seq"] = u64::MAX.into());
        assert!(matches!(
            tree.validate(&f.text),
            Err(UndoTreeError::Link { .. })
        ));
    }

    #[test]
    fn a_tree_whose_numbers_ran_out_never_loops() {
        // Unchecked, such a tree still never gets a state that is its own parent: the next
        // change starts the history again.
        let mut f = branched();
        f.tree = tampered(&f.tree, |v| v["last_seq"] = u64::MAX.into());
        record_insert(&mut f, 0, "x");
        assert_eq!(f.tree.commit(1000), None);
        assert!(f.tree.is_empty());
        assert_eq!(f.tree.current(), UndoSeq::ORIGIN);
        assert!(f.tree.leaves().is_empty());
        f.change(0, "y");
        assert_eq!(f.tree.leaves().len(), 1);
        let plan = f.tree.goto(UndoSeq::ORIGIN).expect("the origin");
        f.run(plan);
        assert_eq!(f.text.contents(), "xacd");
    }

    #[test]
    fn validation_rejects_children_numbered_before_their_parents() {
        let f = branched();
        // State 3 (a child of 2) renumbered 1 is a child numbered before its parent.
        let tree = tampered(&f.tree, |v| {
            let three = v["nodes"]["3"].clone();
            let one = v["nodes"]["1"].clone();
            v["nodes"]["1"] = three;
            v["nodes"]["3"] = one;
            v["nodes"]["3"]["parent"] = 0.into();
            v["nodes"]["1"]["parent"] = 2.into();
            v["nodes"]["0"]["children"] = serde_json::json!([3, 2]);
            v["nodes"]["0"]["redo_child"] = 2.into();
            v["nodes"]["2"]["children"] = serde_json::json!([1]);
            v["nodes"]["2"]["redo_child"] = 1.into();
            v["current"] = 1.into();
        });
        assert!(matches!(
            tree.validate(&f.text),
            Err(UndoTreeError::Link { .. })
        ));
    }

    /// A tree of one step, read from an undo file: `changes` made state 1, which `inverses`
    /// undo.
    fn one_step(changes: Vec<Edit>, inverses: Vec<Edit>) -> UndoTree {
        let tree = UndoTree::new(Duration::ZERO);
        tampered(&tree, |v| {
            v["nodes"]["0"]["children"] = serde_json::json!([1]);
            v["nodes"]["0"]["redo_child"] = 1.into();
            v["nodes"]["1"] = serde_json::json!({
                "parent": 0,
                "children": [],
                "redo_child": null,
                "changes": [Transaction::new(changes)],
                "inverses": [Transaction::new(inverses)],
                "cursor": Position::default(),
                "time": Duration::ZERO,
                "save_nr": 0,
            });
            v["current"] = 1.into();
            v["last_seq"] = 1.into();
            v["saved"] = 1.into();
        })
    }

    #[test]
    fn validation_rejects_a_redo_that_does_not_give_back_the_text() {
        // Regression (review M9 H-2): the inverse took "hello" to "world", and the change took
        // "world" to "XXXXX": undoing and redoing replaced the text the file holds while the
        // buffer still counted as unmodified.
        let edit = |range: std::ops::Range<usize>, s: &str| {
            Edit::new(ByteIdx::new(range.start)..ByteIdx::new(range.end), s)
        };
        let text = Text::from("hello\n");
        let tree = one_step(vec![edit(0..5, "XXXXX")], vec![edit(0..5, "world")]);
        assert_eq!(
            tree.validate(&text),
            Err(UndoTreeError::Mismatch {
                seq: UndoSeq::new(1)
            })
        );
        // The same step with the change the inverse calls for passes.
        let tree = one_step(vec![edit(0..5, "hello")], vec![edit(0..5, "world")]);
        assert_eq!(tree.validate(&text), Ok(()));
    }

    #[test]
    fn validation_checks_every_branch_against_the_text_it_starts_from() {
        // Regression (review M9 H-2): state 2's change was checked against the text state 1's
        // damaged change gave, where byte 2 is a boundary, not against the text redoing from
        // the file reaches ("héllo", where byte 2 is inside "é").
        let text = Text::from("h\u{e9}llo");
        let edit = |range: std::ops::Range<usize>, s: &str| {
            Edit::new(ByteIdx::new(range.start)..ByteIdx::new(range.end), s)
        };
        let tree = tampered(
            &one_step(vec![edit(0..6, "123456")], vec![edit(0..6, "abcdef")]),
            |v| {
                v["nodes"]["1"]["children"] = serde_json::json!([2]);
                v["nodes"]["1"]["redo_child"] = 2.into();
                v["nodes"]["2"] = serde_json::json!({
                    "parent": 1,
                    "children": [],
                    "redo_child": null,
                    "changes": [Transaction::single(edit(2..2, "X"))],
                    "inverses": [Transaction::single(edit(2..3, ""))],
                    "cursor": Position::default(),
                    "time": Duration::ZERO,
                    "save_nr": 0,
                });
                v["last_seq"] = 2.into();
            },
        );
        assert!(matches!(
            tree.validate(&text),
            Err(UndoTreeError::Mismatch { .. } | UndoTreeError::Replay { .. })
        ));
    }

    #[test]
    fn validation_rejects_inverses_that_do_not_restore_the_parent() {
        let mut f = Fixture::new("abc");
        f.change(3, "d");
        // The inverse deletes the inserted "d" but the change claims it inserted "e".
        let tree = tampered(&f.tree, |v| {
            v["nodes"]["1"]["changes"][0]["edits"][0]["replacement"] = "e".into();
        });
        assert!(tree.validate(&f.text).is_err());
    }

    #[test]
    fn pruning_keeps_the_newest_steps() {
        let mut f = Fixture::new("");
        for i in 0..5 {
            let change = f
                .text
                .apply(&Transaction::single(Edit::insert(ByteIdx::new(i), "x")))
                .expect("well formed");
            f.tree.record(&change, Position::default(), Duration::ZERO);
            f.tree.commit(3);
        }
        assert_eq!(f.tree.len(), 4);
        let plan = f.tree.undo(10);
        assert_eq!(f.run(plan), 3);
        assert_eq!(f.text.contents(), "xx");
        // The saved origin was pruned, so no reachable state matches the file.
        assert!(f.tree.is_modified());
    }

    #[test]
    fn the_tree_round_trips_through_serde() {
        let mut f = Fixture::new("");
        f.change(0, "a");
        f.change(1, "b");
        let json = serde_json::to_string(&f.tree).expect("serializes");
        let back: UndoTree = serde_json::from_str(&json).expect("deserializes");
        assert_eq!(back, f.tree);
    }

    proptest! {
        #[test]
        fn undoing_everything_restores_the_original(
            inserts in proptest::collection::vec((0usize..8, "[a-c\n]{1,3}"), 1..20),
            redo in any::<bool>(),
        ) {
            let mut f = Fixture::new("start");
            for (at, s) in &inserts {
                let at = (*at).min(f.text.len_bytes());
                f.change(at, s);
            }
            let latest = f.text.contents();
            let plan = f.tree.undo(usize::MAX);
            f.run(plan);
            prop_assert_eq!(f.text.contents(), "start");
            if redo {
                let plan = f.tree.redo(usize::MAX);
                f.run(plan);
                prop_assert_eq!(f.text.contents(), latest);
            }
        }

        /// Every tree built by editing passes validation against its text, wherever it
        /// stands: groups of several changes, deletions, multi-byte text, branches, and
        /// pruning (review M9 H-2: validation became stricter, and must never refuse a
        /// genuine history).
        #[test]
        fn every_tree_built_by_editing_validates(
            ops in proptest::collection::vec(
                (0usize..4, 0usize..16, 0usize..4, "[aé\n😀]{0,3}", 1usize..3),
                1..16,
            ),
            levels in prop_oneof![Just(1000i64), 0i64..4],
        ) {
            let mut f = Fixture::new("one\ntwo é\n");
            for (op, at, len, insert, group) in ops {
                match op {
                    0 if f.tree.can_undo() => {
                        let plan = f.tree.undo(1);
                        f.run(plan);
                    }
                    1 if f.tree.can_redo() => {
                        let plan = f.tree.redo(1);
                        f.run(plan);
                    }
                    _ => {
                        // A group of `group` changes, each replacing a range on character
                        // boundaries.
                        for _ in 0..group {
                            let text = f.text.contents();
                            let boundaries: Vec<usize> = (0..=text.len())
                                .filter(|i| text.is_char_boundary(*i))
                                .collect();
                            let pick = |i: usize| boundaries[i % boundaries.len()];
                            let start = pick(at);
                            let end = boundaries
                                .iter()
                                .copied()
                                .filter(|b| *b >= start)
                                .nth(len)
                                .unwrap_or(start);
                            let edit = Edit::new(
                                ByteIdx::new(start)..ByteIdx::new(end),
                                insert.clone(),
                            );
                            let change = f
                                .text
                                .apply(&Transaction::single(edit))
                                .expect("on boundaries");
                            f.time += 1;
                            f.tree.record(
                                &change,
                                Position::default(),
                                Duration::from_secs(f.time),
                            );
                        }
                        f.tree.commit(levels);
                    }
                }
                prop_assert_eq!(f.tree.validate(&f.text), Ok(()));
                let json = serde_json::to_string(&f.tree).expect("encodes");
                let read: UndoTree = serde_json::from_str(&json).expect("decodes");
                prop_assert_eq!(read.validate(&f.text), Ok(()));
            }
        }

        #[test]
        fn chronological_traversal_visits_every_state(
            ops in proptest::collection::vec(any::<bool>(), 1..16),
        ) {
            // Make changes, undoing now and then so that branches form; remember each state.
            let mut f = Fixture::new("");
            let mut states = vec![String::new()];
            for (i, undo) in ops.iter().enumerate() {
                if *undo && f.tree.can_undo() {
                    let plan = f.tree.undo(1);
                    f.run(plan);
                }
                let at = f.text.len_bytes();
                f.change(at, &char::from(b'a' + u8::try_from(i % 26).unwrap_or(0)).to_string());
                states.push(f.text.contents());
            }
            let plan = f.tree.goto(UndoSeq::ORIGIN).expect("origin");
            f.run(plan);
            for expected in states.iter().skip(1) {
                let plan = f.tree.later(TimeStep::Changes(1));
                f.run(plan);
                prop_assert_eq!(&f.text.contents(), expected);
            }
        }
    }
}
