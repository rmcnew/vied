//! The search text cache (design §7.4, D41): fancy-regex searches contiguous text, so each
//! searched buffer gets a contiguous copy of its text. A copy is built at the first search,
//! then kept current in place from each change set rather than rebuilt; all copies together
//! stay under a byte limit, the least recently used being dropped first. A copy larger than the
//! limit lasts only until [`SearchTexts::trim`], which the editor calls after each command.
//!
//! A copy is a gap buffer: a `String` with a run of filler spaces, the gap, where the last
//! change was made. A change moves the gap to itself, which costs as much as the distance
//! moved, and then fills or widens the gap, so that changes close to each other, as `:g` and
//! macros make them, cost as much as the text they change. A search reads the text after the
//! gap ([`SearchTexts::get_from`]), from the start of a line; only a search that needs the
//! text before the gap moves it out of the way, to the nearer end of the text
//! ([`SearchTexts::get`]).

use contracts::requires;

use super::Haystack;
use crate::core::buffer::{BufferId, Revision};
use crate::core::text::{ByteIdx, ChangeSet, Text};
use crate::core::violation;

/// The default for `search.cache_limit`: 256 MiB.
pub const DEFAULT_CACHE_LIMIT: usize = 256 * 1024 * 1024;

/// The default for `search.lookahead`: 64 MiB.
pub const DEFAULT_LOOKAHEAD: usize = 64 * 1024 * 1024;

/// The smallest gap, and the one a new copy starts with.
const MIN_GAP: usize = 4096;

/// A text with a gap (module documentation).
#[derive(Debug, Clone)]
struct GapText {
    /// The text, with `gap_len` filler spaces at byte `gap`.
    buf: String,
    gap: usize,
    gap_len: usize,
}

impl GapText {
    fn new(text: &Text) -> Self {
        let mut buf = String::with_capacity(text.len_bytes() + MIN_GAP);
        for chunk in text.chunks() {
            buf.push_str(chunk);
        }
        let gap = buf.len();
        buf.extend(std::iter::repeat_n(' ', MIN_GAP));
        Self {
            buf,
            gap,
            gap_len: MIN_GAP,
        }
    }

    /// The length of the text.
    fn len(&self) -> usize {
        self.buf.len() - self.gap_len
    }

    /// Whether text offset `pos` lies on a character boundary.
    fn is_char_boundary(&self, pos: usize) -> bool {
        if pos <= self.gap {
            self.buf.is_char_boundary(pos)
        } else {
            self.buf.is_char_boundary(pos + self.gap_len)
        }
    }

    /// Moves the gap to text offset `to`, a character boundary, copying the text between.
    fn move_gap(&mut self, to: usize) {
        let (gap, len) = (self.gap, self.gap_len);
        if to == gap || to > self.len() {
            return;
        }
        if to > gap {
            let distance = to - gap;
            let moved = self
                .buf
                .get(gap + len..gap + len + distance)
                .unwrap_or("")
                .to_owned();
            if distance <= len {
                // Into the gap, and the text that moved becomes filler.
                self.buf.replace_range(gap..gap + distance, &moved);
                self.buf
                    .replace_range(gap + len..gap + len + distance, &" ".repeat(distance));
            } else {
                let mut block = moved;
                block.extend(std::iter::repeat_n(' ', len));
                self.buf.replace_range(gap..gap + len + distance, &block);
            }
        } else {
            let distance = gap - to;
            let moved = self.buf.get(to..gap).unwrap_or("").to_owned();
            if distance <= len {
                self.buf
                    .replace_range(gap + len - distance..gap + len, &moved);
                self.buf.replace_range(to..gap, &" ".repeat(distance));
            } else {
                let mut block = " ".repeat(len);
                block.push_str(&moved);
                self.buf.replace_range(to..gap + len, &block);
            }
        }
        self.gap = to;
    }

    /// Replaces text offsets `start..end` with `with`. Returns `false`, changing nothing, if
    /// the range is not one of the text.
    fn replace(&mut self, start: usize, end: usize, with: &str) -> bool {
        if start > end
            || end > self.len()
            || !self.is_char_boundary(start)
            || !self.is_char_boundary(end)
        {
            return false;
        }
        self.move_gap(start);
        // The text replaced joins the gap.
        let removed = end - start;
        let after = self.gap + self.gap_len;
        self.buf
            .replace_range(after..after + removed, &" ".repeat(removed));
        self.gap_len += removed;
        if with.len() > self.gap_len {
            // Widen the gap in proportion to the text, so that widening is rare.
            let grow = with.len() - self.gap_len + MIN_GAP.max(self.len() / 16);
            self.buf.insert_str(self.gap, &" ".repeat(grow));
            self.gap_len += grow;
        }
        self.buf
            .replace_range(self.gap..self.gap + with.len(), with);
        self.gap += with.len();
        self.gap_len -= with.len();
        // Narrow a gap that deletions made large; rare for the same reason.
        if self.gap_len > (4 * MIN_GAP).max(self.len() / 4) {
            let start = self.gap + MIN_GAP;
            self.buf.replace_range(start..self.gap + self.gap_len, "");
            self.gap_len = MIN_GAP;
        }
        true
    }

    /// The whole text, after moving the gap to the nearer end.
    fn whole(&mut self) -> &str {
        let len = self.len();
        if self.gap != 0 && self.gap != len {
            self.move_gap(if self.gap * 2 >= len { len } else { 0 });
        }
        if self.gap == 0 {
            self.buf.get(self.gap_len..).unwrap_or("")
        } else {
            self.buf.get(..len).unwrap_or("")
        }
    }

    /// The text from offset `base`, a character boundary, to the end.
    fn from(&mut self, base: usize) -> &str {
        let len = self.len();
        if self.gap > base && self.gap != len {
            self.move_gap(base);
        }
        if self.gap <= base {
            self.buf.get(base + self.gap_len..).unwrap_or("")
        } else {
            self.buf.get(base..len).unwrap_or("")
        }
    }
}

#[derive(Debug, Clone)]
struct CachedText {
    buffer: BufferId,
    revision: Revision,
    text: GapText,
    used: u64,
}

/// Contiguous copies of buffer texts, for searching.
#[derive(Debug, Clone)]
pub struct SearchTexts {
    entries: Vec<CachedText>,
    limit: usize,
    clock: u64,
}

impl Default for SearchTexts {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_LIMIT)
    }
}

impl SearchTexts {
    /// Creates an empty cache whose copies together stay under `limit` bytes.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            entries: Vec::new(),
            limit,
            clock: 0,
        }
    }

    /// Changes the byte limit, dropping copies to stay under it.
    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
        self.evict(None);
    }

    /// Returns the total size of the copies' texts; their gaps add at most a quarter more.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.entries.iter().map(|e| e.text.len()).sum()
    }

    /// Returns a contiguous copy of `text`, the text of `buffer` at `revision`, building it if
    /// the cache has none or an outdated one.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::buffer::{BufferId, Revision};
    /// use guru::core::search::SearchTexts;
    /// use guru::core::text::Text;
    ///
    /// let mut texts = SearchTexts::default();
    /// let text = Text::from("one\ntwo");
    /// let copy = texts.get(BufferId::default(), Revision::default(), &text);
    /// assert_eq!(copy, "one\ntwo");
    /// ```
    pub fn get(&mut self, buffer: BufferId, revision: Revision, text: &Text) -> &str {
        match self.entry(buffer, revision, text) {
            Some(entry) => entry.text.whole(),
            None => "",
        }
    }

    /// Returns the text of `buffer` at `revision` from byte `base` to its end, building a copy
    /// if the cache has none or an outdated one. `base` should be the start of a line: then a
    /// search from there gives the same results as in the whole text, unless the pattern
    /// looks behind its start or refers to the start of the text. This costs less than
    /// [`SearchTexts::get`] when the last change was made before `base`. The haystack holds
    /// the offset where its text starts, so the matches found in it are buffer offsets.
    ///
    /// # Panics
    ///
    /// Panics in debug and test builds if `base` is not on a character boundary of `text`
    /// (contract violation). In release builds the violation is logged and the haystack holds
    /// the whole text.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::buffer::{BufferId, Revision};
    /// use guru::core::search::SearchTexts;
    /// use guru::core::text::Text;
    ///
    /// let mut texts = SearchTexts::default();
    /// let text = Text::from("one\ntwo");
    /// let rest = texts.get_from(BufferId::default(), Revision::default(), &text, 4);
    /// assert_eq!((rest.text(), rest.base()), ("two", 4));
    /// ```
    #[requires(
        text.is_char_boundary(ByteIdx::new(base)),
        "a search text starts on a character boundary"
    )]
    pub fn get_from(
        &mut self,
        buffer: BufferId,
        revision: Revision,
        text: &Text,
        base: usize,
    ) -> Haystack<'_> {
        // Checked here too: contracts are compiled out of release builds, and a slice that
        // did not start at `base` would shift every match found in it (finding M-12).
        let base = if text.is_char_boundary(ByteIdx::new(base)) {
            base
        } else {
            violation::report(
                "SearchTexts::get_from",
                "a search text starts on a character boundary",
            );
            0
        };
        match self.entry(buffer, revision, text) {
            Some(entry) if entry.text.is_char_boundary(base) => {
                Haystack::from_offset(entry.text.from(base), base)
            }
            Some(entry) => Haystack::whole(entry.text.whole()),
            None => Haystack::whole(""),
        }
    }

    /// The current copy of `buffer`'s text, built if needed.
    fn entry(
        &mut self,
        buffer: BufferId,
        revision: Revision,
        text: &Text,
    ) -> Option<&mut CachedText> {
        self.clock += 1;
        let clock = self.clock;
        match self.entries.iter().position(|e| e.buffer == buffer) {
            Some(index) => {
                if let Some(entry) = self.entries.get_mut(index)
                    && entry.revision != revision
                {
                    entry.text = GapText::new(text);
                    entry.revision = revision;
                }
            }
            None => self.entries.push(CachedText {
                buffer,
                revision,
                text: GapText::new(text),
                used: clock,
            }),
        }
        self.evict(Some(buffer));
        let entry = self.entries.iter_mut().find(|e| e.buffer == buffer)?;
        entry.used = clock;
        Some(entry)
    }

    /// Applies `change`, which took `buffer` to `revision`, to its copy, if there is one and
    /// it was current; drops an outdated copy.
    pub fn update(&mut self, buffer: BufferId, revision: Revision, change: &ChangeSet) {
        let Some(index) = self.entries.iter().position(|e| e.buffer == buffer) else {
            return;
        };
        let current = self
            .entries
            .get(index)
            .is_some_and(|e| e.revision.next() == revision);
        if !current {
            self.entries.swap_remove(index);
            return;
        }
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };
        for (record, replacement) in change.changes() {
            let (start, end) = (record.start_byte.get(), record.old_end_byte.get());
            if !entry.text.replace(start, end, replacement) {
                // The copy does not match the buffer; it is rebuilt at the next search.
                self.entries.swap_remove(index);
                return;
            }
        }
        entry.revision = revision;
        self.evict(None);
    }

    /// Drops the copy of `buffer`.
    pub fn remove(&mut self, buffer: BufferId) {
        self.entries.retain(|e| e.buffer != buffer);
    }

    /// Drops every copy.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Drops copies larger than the limit, which last only for one command.
    pub fn trim(&mut self) {
        let limit = self.limit;
        self.entries.retain(|e| e.text.len() <= limit);
    }

    /// Drops the least recently used copies, except that of `keep`, until the total size is
    /// under the limit.
    fn evict(&mut self, keep: Option<BufferId>) {
        while self.total_bytes() > self.limit {
            let oldest = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| Some(e.buffer) != keep)
                .min_by_key(|(_, e)| e.used)
                .map(|(i, _)| i);
            match oldest {
                Some(index) => {
                    self.entries.swap_remove(index);
                }
                None => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::text::{ByteIdx, Edit, Transaction};
    use slotmap::SlotMap;

    fn ids(n: usize) -> Vec<BufferId> {
        let mut map: SlotMap<BufferId, ()> = SlotMap::with_key();
        (0..n).map(|_| map.insert(())).collect()
    }

    #[test]
    fn copies_are_kept_current_in_place() {
        let id = ids(1)[0];
        let mut text = Text::from("abc\ndef");
        let mut texts = SearchTexts::default();
        let revision = Revision::default();
        assert_eq!(texts.get(id, revision, &text), "abc\ndef");
        let transaction = Transaction::new(vec![
            Edit::new(ByteIdx::new(1)..ByteIdx::new(2), "XY"),
            Edit::insert(ByteIdx::new(7), "!"),
        ]);
        let change = text.apply(&transaction).expect("valid edit");
        texts.update(id, revision.next(), &change);
        assert_eq!(texts.entries[0].text.clone().whole(), "aXYc\ndef!");
        assert_eq!(texts.get(id, revision.next(), &text), "aXYc\ndef!");
    }

    #[test]
    fn a_search_after_the_gap_does_not_move_it() {
        let id = ids(1)[0];
        let mut text = Text::from("one\ntwo\nthree");
        let mut texts = SearchTexts::default();
        let revision = Revision::default();
        texts.get(id, revision, &text);
        let change = text
            .apply(&Transaction::single(Edit::new(
                ByteIdx::new(0)..ByteIdx::new(3),
                "1",
            )))
            .expect("valid edit");
        texts.update(id, revision.next(), &change);
        assert_eq!(texts.entries[0].text.gap, 1);
        let rest = texts.get_from(id, revision.next(), &text, 2);
        assert_eq!((rest.text(), rest.base()), ("two\nthree", 2));
        assert_eq!(texts.entries[0].text.gap, 1);
        // Text before the gap moves it.
        let whole = texts.get_from(id, revision.next(), &text, 0);
        assert_eq!((whole.text(), whole.base()), ("1\ntwo\nthree", 0));
        assert_eq!(texts.entries[0].text.gap, 0);
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "a search text starts on a character boundary")]
    fn a_search_text_cannot_start_inside_a_character() {
        // Finding M-12: the whole text came back for an offset inside a character, and the
        // caller took it to start at that offset.
        let mut texts = SearchTexts::default();
        let text = Text::from("é\nx");
        let _ = texts.get_from(BufferId::default(), Revision::default(), &text, 1);
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

        /// A gap buffer gives the same text as a plain string after any edits and moves.
        #[test]
        fn the_gap_buffer_matches_a_string(
            start in "[a-zé\n]{0,40}",
            ops in proptest::collection::vec(
                (0..60usize, 0..8usize, "[xyé\n]{0,300}|x{4000,5000}", 0..60usize, proptest::bool::ANY),
                1..30,
            ),
        ) {
            let mut gap = GapText::new(&Text::from(start.as_str()));
            let mut reference = start.clone();
            for (at, removed, with, base, whole) in ops {
                let floor = |s: &str, mut p: usize| {
                    p = p.min(s.len());
                    while !s.is_char_boundary(p) {
                        p -= 1;
                    }
                    p
                };
                let a = floor(&reference, at);
                let b = floor(&reference, a + removed);
                proptest::prop_assert!(gap.replace(a, b, &with));
                reference.replace_range(a..b, &with);
                proptest::prop_assert_eq!(gap.len(), reference.len());
                if whole {
                    proptest::prop_assert_eq!(gap.whole(), reference.as_str());
                } else {
                    let base = floor(&reference, base);
                    proptest::prop_assert_eq!(gap.from(base), &reference[base..]);
                }
            }
            proptest::prop_assert!(!gap.replace(0, reference.len() + 1, ""));
        }
    }

    #[test]
    fn an_outdated_copy_is_rebuilt() {
        let id = ids(1)[0];
        let mut texts = SearchTexts::default();
        texts.get(id, Revision::default(), &Text::from("old"));
        let later = Revision::default().next().next();
        assert_eq!(texts.get(id, later, &Text::from("new")), "new");
    }

    #[test]
    fn the_least_recently_used_copies_are_dropped_over_the_limit() {
        let id = ids(3);
        let mut texts = SearchTexts::new(10);
        let r = Revision::default();
        texts.get(id[0], r, &Text::from("aaaa"));
        texts.get(id[1], r, &Text::from("bbbb"));
        texts.get(id[0], r, &Text::from("aaaa"));
        texts.get(id[2], r, &Text::from("cccc"));
        let kept: Vec<BufferId> = texts.entries.iter().map(|e| e.buffer).collect();
        assert!(kept.contains(&id[0]) && kept.contains(&id[2]) && !kept.contains(&id[1]));
        // A copy larger than the limit lasts until `trim`.
        assert_eq!(
            texts.get(id[1], r, &Text::from("bbbbbbbbbbbb")),
            "bbbbbbbbbbbb"
        );
        assert_eq!(texts.entries.len(), 1);
        texts.trim();
        assert_eq!(texts.total_bytes(), 0);
    }
}
