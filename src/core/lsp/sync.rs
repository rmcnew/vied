//! Document synchronization (design §11.4, plan M5.3): the `contentChanges` of
//! `textDocument/didChange`, built from the transactions applied to a buffer since its last
//! change was sent.
//!
//! The edits of one transaction are in the coordinates of the text before it, and LSP changes
//! each apply to the text after the change before them. Applying a transaction's edits from
//! the last to the first keeps every earlier offset valid, so each edit becomes one change in
//! that order. Its range is converted to the server's encoding against a copy of the text as
//! the server has it, which is updated edit by edit; for UTF-16 columns, a line's text must be
//! the text the server has, not the buffer's current one.

use super::position::{PositionEncoding, to_lsp};
use super::protocol::ContentChange;
use crate::core::text::{Text, TextError, Transaction};

/// Past this many edits since the last change sent, the whole text is sent instead: one
/// change is cheaper for the server than thousands (a `:%s` over a large file).
pub const MAX_INCREMENTAL_EDITS: usize = 1024;

/// Turns `transactions`, applied in order to the text `copy` holds, into changes for a server,
/// and applies them to `copy`, which then equals the buffer's text.
///
/// # Errors
///
/// Returns a [`TextError`] if an edit does not fit `copy`, which means that the copy no longer
/// matches the buffer; the caller then sends the whole text.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::lsp::position::PositionEncoding;
/// use guru::core::lsp::protocol::ContentChange;
/// use guru::core::lsp::sync::changes;
/// use guru::core::text::{ByteIdx, Edit, Text, Transaction};
///
/// let mut copy = Text::from("ab\ncd");
/// let edits = Transaction::new(vec![
///     Edit::insert(ByteIdx::new(0), "x"),
///     Edit::insert(ByteIdx::new(3), "y"),
/// ]);
/// let sent = changes(&mut copy, &[edits], PositionEncoding::Utf8)?;
/// assert_eq!(copy.contents(), "xab\nycd");
/// // The second edit goes first, so that the first one's offset still holds.
/// assert!(matches!(
///     sent.first(),
///     Some(ContentChange::Range { range, .. }) if range.start.line == 1
/// ));
/// # Ok(())
/// # }
/// ```
pub fn changes(
    copy: &mut Text,
    transactions: &[Transaction],
    encoding: PositionEncoding,
) -> Result<Vec<ContentChange>, TextError> {
    let mut out = Vec::new();
    for transaction in transactions {
        for edit in transaction.edits().iter().rev() {
            let single = Transaction::single(edit.clone());
            if let Err(fault) = single.validate(copy) {
                return Err(TextError::MalformedTransaction { fault });
            }
            let range = edit.range();
            let start = copy.byte_to_position(range.start)?;
            let end = copy.byte_to_position(range.end)?;
            let range = lsp_types::Range {
                start: to_lsp(copy, start, encoding),
                end: to_lsp(copy, end, encoding),
            };
            copy.apply(&single)?;
            out.push(ContentChange::Range {
                range,
                text: edit.replacement().to_string(),
            });
        }
    }
    Ok(out)
}

/// The number of edits in `transactions`.
#[must_use]
pub fn edit_count(transactions: &[Transaction]) -> usize {
    transactions.iter().map(|t| t.edits().len()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::lsp::position::from_lsp;
    use crate::core::text::{ByteIdx, Edit};
    use proptest::prelude::*;

    /// Applies changes as a server would, to its own copy.
    fn apply_as_server(text: &mut Text, changes: &[ContentChange], encoding: PositionEncoding) {
        for change in changes {
            match change {
                ContentChange::Full(full) => *text = full.clone(),
                ContentChange::Range { range, text: new } => {
                    let start = from_lsp(text, range.start, encoding).expect("in range");
                    let end = from_lsp(text, range.end, encoding).expect("in range");
                    let start = text.position_to_byte(start).expect("valid");
                    let end = text.position_to_byte(end).expect("valid");
                    text.apply(&Transaction::single(Edit::new(start..end, new.as_str())))
                        .expect("applies");
                }
            }
        }
    }

    /// A transaction of sorted, disjoint edits on character boundaries of `text`, from
    /// arbitrary numbers.
    fn transaction(text: &Text, picks: &[(usize, usize, String)]) -> Transaction {
        let len = text.len_bytes();
        let mut points: Vec<(usize, usize, &str)> = picks
            .iter()
            .map(|(a, b, s)| {
                let snap = |n: usize| {
                    let mut n = if len == 0 { 0 } else { n % (len + 1) };
                    while !text.is_char_boundary(ByteIdx::new(n)) {
                        n -= 1;
                    }
                    n
                };
                let (a, b) = (snap(*a), snap(*b));
                (a.min(b), a.max(b), s.as_str())
            })
            .collect();
        points.sort_unstable();
        let mut edits = Vec::new();
        let mut last_end = None;
        for (start, end, s) in points {
            if last_end.is_some_and(|e| start <= e) {
                continue;
            }
            edits.push(Edit::new(ByteIdx::new(start)..ByteIdx::new(end), s));
            last_end = Some(end.max(start));
        }
        Transaction::new(edits)
    }

    proptest! {
        #[test]
        fn the_servers_copy_always_equals_the_buffer(
            start in "[aé😀\\n ]{0,24}",
            steps in proptest::collection::vec(
                proptest::collection::vec((0usize..64, 0usize..64, "[bü🎉\\n]{0,3}"), 1..4),
                1..6,
            ),
            utf8 in any::<bool>(),
        ) {
            let encoding = if utf8 { PositionEncoding::Utf8 } else { PositionEncoding::Utf16 };
            let mut buffer = Text::from(start.as_str());
            let mut copy = buffer.clone();
            let mut server = buffer.clone();
            let mut pending = Vec::new();
            for (i, picks) in steps.iter().enumerate() {
                let t = transaction(&buffer, picks);
                buffer.apply(&t).expect("applies");
                pending.push(t);
                // Sometimes the changes queue up before they are sent.
                if i % 2 == 0 {
                    let sent = changes(&mut copy, &pending, encoding).expect("fits");
                    pending.clear();
                    apply_as_server(&mut server, &sent, encoding);
                    prop_assert_eq!(copy.contents(), buffer.contents());
                    prop_assert_eq!(server.contents(), buffer.contents());
                }
            }
            let sent = changes(&mut copy, &pending, encoding).expect("fits");
            apply_as_server(&mut server, &sent, encoding);
            prop_assert_eq!(server.contents(), buffer.contents());
        }
    }

    #[test]
    fn an_edit_that_does_not_fit_the_copy_is_an_error() {
        let mut copy = Text::from("ab");
        let t = Transaction::single(Edit::insert(ByteIdx::new(9), "x"));
        assert!(changes(&mut copy, &[t], PositionEncoding::Utf8).is_err());
    }
}
