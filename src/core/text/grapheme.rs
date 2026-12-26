//! Grapheme-cluster navigation over rope slices (design §5.2).
//!
//! Cursors move by grapheme cluster where Vim moves by character, so that combining marks,
//! emoji sequences, and similar clusters are never split. A rope stores its text in chunks and
//! a cluster can span a chunk boundary, so this module drives `unicode-segmentation`'s
//! `GraphemeCursor`, which asks for the next chunk (or for earlier context) when it needs it.

use std::borrow::Cow;

use ropey::RopeSlice;
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

/// Iterates over the grapheme clusters of a rope slice, with their byte offsets.
///
/// # Examples
///
/// ```
/// use ropey::Rope;
/// use guru::core::text::Graphemes;
///
/// let rope = Rope::from_str("e\u{301}x");
/// let clusters: Vec<(usize, String)> = Graphemes::new(rope.slice(..))
///     .map(|(offset, g)| (offset, g.into_owned()))
///     .collect();
/// assert_eq!(clusters, [(0, "e\u{301}".to_string()), (3, "x".to_string())]);
/// ```
#[derive(Debug, Clone)]
pub struct Graphemes<'a> {
    text: RopeSlice<'a>,
    chunks: ropey::iter::Chunks<'a>,
    chunk: &'a str,
    chunk_start: usize,
    cursor: GraphemeCursor,
}

impl<'a> Graphemes<'a> {
    /// Starts iterating at the beginning of `text`.
    #[must_use]
    pub fn new(text: RopeSlice<'a>) -> Self {
        let mut chunks = text.chunks();
        let first = chunks.next().unwrap_or("");
        Self {
            text,
            chunks,
            chunk: first,
            chunk_start: 0,
            cursor: GraphemeCursor::new(0, text.len_bytes(), true),
        }
    }
}

impl<'a> Iterator for Graphemes<'a> {
    type Item = (usize, Cow<'a, str>);

    fn next(&mut self) -> Option<Self::Item> {
        let start = self.cursor.cur_cursor();
        let end = loop {
            match self.cursor.next_boundary(self.chunk, self.chunk_start) {
                Ok(None) => return None,
                Ok(Some(end)) => break end,
                Err(GraphemeIncomplete::NextChunk) => {
                    self.chunk_start += self.chunk.len();
                    self.chunk = self.chunks.next().unwrap_or("");
                }
                Err(GraphemeIncomplete::PreContext(at)) => {
                    let (chunk, chunk_start, _, _) =
                        self.text.try_chunk_at_byte(at.saturating_sub(1)).ok()?;
                    self.cursor.provide_context(chunk, chunk_start);
                }
                // The cursor only asks for the two cases above when moving forward from a
                // valid offset; anything else ends the iteration rather than panicking.
                Err(_) => return None,
            }
        };
        if start >= self.chunk_start {
            let cluster = self
                .chunk
                .get(start - self.chunk_start..end - self.chunk_start)?;
            Some((start, Cow::Borrowed(cluster)))
        } else {
            let cluster = self.text.get_byte_slice(start..end)?;
            Some((start, Cow::Owned(cluster.to_string())))
        }
    }
}

/// Returns the offset of the grapheme boundary after `offset`, or `None` at the end of `text`
/// or if `offset` is not within it.
///
/// # Examples
///
/// ```
/// use ropey::Rope;
/// use guru::core::text::next_grapheme_boundary;
///
/// let rope = Rope::from_str("a👍🏽b");
/// assert_eq!(next_grapheme_boundary(rope.slice(..), 1), Some(9));
/// assert_eq!(next_grapheme_boundary(rope.slice(..), 10), None);
/// ```
#[must_use]
pub fn next_grapheme_boundary(text: RopeSlice<'_>, offset: usize) -> Option<usize> {
    if offset >= text.len_bytes() {
        return None;
    }
    let (mut chunk, mut chunk_start, _, _) = text.try_chunk_at_byte(offset).ok()?;
    let mut cursor = GraphemeCursor::new(offset, text.len_bytes(), true);
    loop {
        match cursor.next_boundary(chunk, chunk_start) {
            Ok(found) => return found,
            Err(GraphemeIncomplete::NextChunk) => {
                chunk_start += chunk.len();
                let (next, next_start, _, _) = text.try_chunk_at_byte(chunk_start).ok()?;
                chunk = next;
                chunk_start = next_start;
            }
            Err(GraphemeIncomplete::PreContext(at)) => {
                let (context, context_start, _, _) =
                    text.try_chunk_at_byte(at.saturating_sub(1)).ok()?;
                cursor.provide_context(context, context_start);
            }
            Err(_) => return None,
        }
    }
}

/// Returns the offset of the grapheme boundary before `offset`, or `None` at the start of
/// `text` or if `offset` is not within it.
///
/// # Examples
///
/// ```
/// use ropey::Rope;
/// use guru::core::text::prev_grapheme_boundary;
///
/// let rope = Rope::from_str("ae\u{301}");
/// assert_eq!(prev_grapheme_boundary(rope.slice(..), 4), Some(1));
/// assert_eq!(prev_grapheme_boundary(rope.slice(..), 0), None);
/// ```
#[must_use]
pub fn prev_grapheme_boundary(text: RopeSlice<'_>, offset: usize) -> Option<usize> {
    if offset == 0 || offset > text.len_bytes() {
        return None;
    }
    let (mut chunk, mut chunk_start, _, _) = text.try_chunk_at_byte(offset - 1).ok()?;
    let mut cursor = GraphemeCursor::new(offset, text.len_bytes(), true);
    loop {
        match cursor.prev_boundary(chunk, chunk_start) {
            Ok(found) => return found,
            Err(GraphemeIncomplete::PrevChunk) => {
                let (prev, prev_start, _, _) =
                    text.try_chunk_at_byte(chunk_start.checked_sub(1)?).ok()?;
                chunk = prev;
                chunk_start = prev_start;
            }
            Err(GraphemeIncomplete::PreContext(at)) => {
                let (context, context_start, _, _) =
                    text.try_chunk_at_byte(at.saturating_sub(1)).ok()?;
                cursor.provide_context(context, context_start);
            }
            Err(_) => return None,
        }
    }
}

/// Returns whether `offset` is a grapheme boundary of `text`. Offsets `0` and the length of
/// `text` are boundaries; offsets beyond it are not.
///
/// # Examples
///
/// ```
/// use ropey::Rope;
/// use guru::core::text::is_grapheme_boundary;
///
/// let rope = Rope::from_str("ae\u{301}");
/// assert!(is_grapheme_boundary(rope.slice(..), 1));
/// assert!(!is_grapheme_boundary(rope.slice(..), 2));
/// assert!(is_grapheme_boundary(rope.slice(..), 4));
/// ```
#[must_use]
pub fn is_grapheme_boundary(text: RopeSlice<'_>, offset: usize) -> bool {
    let len = text.len_bytes();
    if offset == 0 || offset == len {
        return true;
    }
    if offset > len {
        return false;
    }
    let Ok((chunk, chunk_start, _, _)) = text.try_chunk_at_byte(offset) else {
        return false;
    };
    // `GraphemeCursor::is_boundary` rejects an offset that splits a character with an error,
    // rather than answering `false`, so check the character boundary first.
    if !chunk.is_char_boundary(offset - chunk_start) {
        return false;
    }
    let mut cursor = GraphemeCursor::new(offset, len, true);
    loop {
        match cursor.is_boundary(chunk, chunk_start) {
            Ok(answer) => return answer,
            Err(GraphemeIncomplete::PreContext(at)) => {
                let Ok((context, context_start, _, _)) =
                    text.try_chunk_at_byte(at.saturating_sub(1))
                else {
                    return false;
                };
                cursor.provide_context(context, context_start);
            }
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use ropey::Rope;
    use unicode_segmentation::UnicodeSegmentation;

    /// A rope whose chunks are tiny, so clusters often span chunk boundaries.
    fn chunked_rope(text: &str) -> Rope {
        let mut builder = ropey::RopeBuilder::new();
        let mut buf = [0u8; 4];
        for c in text.chars() {
            builder.append(c.encode_utf8(&mut buf));
        }
        builder.finish()
    }

    proptest! {
        #[test]
        fn iteration_matches_unicode_segmentation(
            s in "(\\PC|\r|\n|\u{301}|\u{200d}|👍|🏽|🇫|🇷|界){0,200}"
        ) {
            for rope in [Rope::from_str(&s), chunked_rope(&s)] {
                let ours: Vec<(usize, String)> = Graphemes::new(rope.slice(..))
                    .map(|(o, g)| (o, g.into_owned()))
                    .collect();
                let reference: Vec<(usize, String)> = s
                    .grapheme_indices(true)
                    .map(|(o, g)| (o, g.to_string()))
                    .collect();
                prop_assert_eq!(ours, reference);
            }
        }

        #[test]
        fn stepping_never_lands_inside_a_cluster(
            s in "(\\PC|\r\n|\u{301}|\u{200d}|👍🏽|🇫🇷|界){0,100}"
        ) {
            let rope = chunked_rope(&s);
            let boundaries: Vec<usize> = s
                .grapheme_indices(true)
                .map(|(o, _)| o)
                .chain(std::iter::once(s.len()))
                .collect();
            let mut forward = vec![0];
            let mut at = 0;
            while let Some(next) = next_grapheme_boundary(rope.slice(..), at) {
                forward.push(next);
                at = next;
            }
            prop_assert_eq!(&forward, &boundaries);
            let mut backward = vec![s.len()];
            let mut at = s.len();
            while let Some(prev) = prev_grapheme_boundary(rope.slice(..), at) {
                backward.push(prev);
                at = prev;
            }
            backward.reverse();
            prop_assert_eq!(backward, boundaries);
        }

        #[test]
        fn boundary_test_agrees_with_segmentation(
            s in "(\\PC|\r\n|\u{301}|\u{200d}|👍🏽|🇫🇷|界){0,100}"
        ) {
            let boundaries: Vec<usize> = s
                .grapheme_indices(true)
                .map(|(o, _)| o)
                .chain(std::iter::once(s.len()))
                .collect();
            for rope in [Rope::from_str(&s), chunked_rope(&s)] {
                for offset in 0..=s.len() + 1 {
                    prop_assert_eq!(
                        is_grapheme_boundary(rope.slice(..), offset),
                        boundaries.contains(&offset),
                        "offset {}", offset
                    );
                }
            }
        }
    }
}
