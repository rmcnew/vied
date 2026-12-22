//! Highlight queries over a range of lines (design §8.2 layer 2, §9.2, plan M3.3, G13).
//!
//! [`highlight_lines`] runs each layer's highlight query over the bytes of the lines asked
//! for, and turns the captures into spans per line that do not overlap. Where captures
//! overlap, an injected layer wins over the layer it is injected into, a smaller node over a
//! larger one, and for the same node the last pattern in the query, as tree-sitter's own
//! highlighter decides: the grammars' queries put general patterns such as
//! `(identifier) @variable` first and the patterns they refine after them.
//!
//! The query cursor has a match limit, and a `stop` callback that the caller uses for its
//! time budget; when either cuts the work short, the result says it is incomplete, so that
//! the caller can show what it had before and let the syntax worker finish (G13).

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::{ControlFlow, Range as StdRange};

use tree_sitter::{QueryCursor, QueryCursorOptions, StreamingIterator};

use super::TextChunks;
use super::grammar::Grammar;
use super::tree::SyntaxTree;
use crate::core::text::{LineIdx, Text};

/// The most in-progress matches a query cursor keeps (tree-sitter's match limit).
pub const MATCH_LIMIT: u32 = 256;

/// Capture names that queries written for Neovim use for something other than color.
const NOT_HIGHLIGHTS: [&str; 3] = ["spell", "nospell", "conceal"];

/// A capture name of a grammar's highlight query, which a theme turns into a style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HighlightKey {
    /// The grammar whose query has the capture.
    pub grammar: Grammar,
    /// The capture's index in the query.
    pub capture: u16,
}

impl HighlightKey {
    /// The capture's name, such as `keyword.function`.
    #[must_use]
    pub fn name(self) -> Option<&'static str> {
        let syntax = self.grammar.syntax().ok()?;
        syntax
            .highlights()
            .capture_names()
            .get(usize::from(self.capture))
            .copied()
    }
}

/// A highlighted part of a line: bytes `start..end` of the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighlightSpan {
    /// The first byte, counted from the start of the line.
    pub start: usize,
    /// The byte after the last.
    pub end: usize,
    /// The capture.
    pub key: HighlightKey,
}

/// The spans of a range of lines.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LineHighlights {
    /// The first line.
    pub first: usize,
    /// The spans of each line, from the first, in order.
    pub lines: Vec<Vec<HighlightSpan>>,
    /// Every match was found: neither the match limit nor `stop` cut the work short.
    pub complete: bool,
}

/// A capture, with what decides which of two overlapping captures wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Priority {
    layer: usize,
    smaller: Reverse<usize>,
    pattern: usize,
    order: usize,
}

/// Highlights `lines` of `text` with `tree`. `stop` is asked now and then whether to give up.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::syntax::{Grammar, Languages, Parsers, highlight_lines, parse};
/// use vied::core::text::{LineIdx, Text};
///
/// if Grammar::Rust.is_built_in() {
///     let text = Text::from("fn main() {}\n");
///     let tree = parse(&mut Parsers::default(), &text, Grammar::Rust, None, &Languages::default(), &mut || false)?;
///     let spans = highlight_lines(&tree, &text, LineIdx::new(0)..LineIdx::new(1), &mut || false);
///     let first = spans.lines[0].first().and_then(|s| s.key.name());
///     assert_eq!(first, Some("keyword"));
/// }
/// # Ok(())
/// # }
/// ```
pub fn highlight_lines(
    tree: &SyntaxTree,
    text: &Text,
    lines: StdRange<LineIdx>,
    stop: &mut dyn FnMut() -> bool,
) -> LineHighlights {
    let last = text.len_lines();
    let first = lines.start.get().min(last);
    let end_line = lines.end.get().clamp(first, last);
    let mut result = LineHighlights {
        first,
        lines: vec![Vec::new(); end_line - first],
        complete: true,
    };
    if first == end_line {
        return result;
    }
    let line_start = |line: usize| {
        text.line_to_byte(LineIdx::new(line))
            .map_or(text.len_bytes(), |b| b.get())
    };
    let start = line_start(first);
    let end = if end_line >= last {
        text.len_bytes()
    } else {
        line_start(end_line)
    };

    // Collect the captures of every layer that covers the range.
    let mut captures: Vec<(usize, usize, Priority, HighlightKey)> = Vec::new();
    let mut cursor = QueryCursor::new();
    cursor.set_match_limit(MATCH_LIMIT);
    for (index, layer) in tree.layers().iter().enumerate() {
        if !layer.overlaps(start, end) {
            continue;
        }
        // A frame out of time starts no query.
        if stop() {
            result.complete = false;
            break;
        }
        let Ok(syntax) = layer.grammar().syntax() else {
            continue;
        };
        let query = syntax.highlights();
        let names = query.capture_names();
        cursor.set_byte_range(start..end);
        let mut stopped = false;
        let mut progress = |_: &tree_sitter::QueryCursorState| {
            if stop() {
                stopped = true;
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let options = QueryCursorOptions::new().progress_callback(&mut progress);
        let mut found = cursor.captures_with_options(
            query,
            layer.tree().root_node(),
            TextChunks(text),
            options,
        );
        while let Some((m, capture_index)) = found.next() {
            let Some(capture) = m.captures().get(*capture_index) else {
                continue;
            };
            let Some(name) = names.get(capture.index as usize) else {
                continue;
            };
            // Captures that start with `_` are helpers for predicates, and Neovim's spell and
            // conceal captures say where to check spelling or hide text: none is a highlight,
            // and as the last capture of a node one would hide the highlight before it.
            if name.starts_with('_') || NOT_HIGHLIGHTS.contains(name) {
                continue;
            }
            let node = capture.node;
            let (node_start, node_end) = (node.start_byte(), node.end_byte());
            if node_end <= start || node_start >= end || node_start >= node_end {
                continue;
            }
            let Ok(capture_id) = u16::try_from(capture.index) else {
                continue;
            };
            let order = captures.len();
            captures.push((
                node_start.max(start),
                node_end.min(end),
                Priority {
                    layer: index,
                    smaller: Reverse(node_end - node_start),
                    pattern: m.pattern_index,
                    order,
                },
                HighlightKey {
                    grammar: layer.grammar(),
                    capture: capture_id,
                },
            ));
        }
        drop(found);
        if stopped || cursor.did_exceed_match_limit() {
            result.complete = false;
        }
        if stopped {
            break;
        }
    }

    // Sweep the range: at each boundary, the highest-priority capture that covers the bytes
    // after it wins.
    let mut events: Vec<(usize, bool, usize)> = Vec::with_capacity(captures.len() * 2);
    for (i, &(s, e, _, _)) in captures.iter().enumerate() {
        events.push((s, true, i));
        events.push((e, false, i));
    }
    events.sort_unstable();
    let mut active: BinaryHeap<(Priority, usize)> = BinaryHeap::new();
    let mut ended = vec![false; captures.len()];
    let mut spans: Vec<(usize, usize, HighlightKey)> = Vec::new();
    let mut at = start;
    let mut events = events.into_iter().peekable();
    while let Some(&(position, _, _)) = events.peek() {
        if position > at {
            while active
                .peek()
                .is_some_and(|&(_, i)| ended.get(i).copied().unwrap_or(true))
            {
                active.pop();
            }
            if let Some(&(_, i)) = active.peek()
                && let Some(&(_, _, _, key)) = captures.get(i)
            {
                push_span(&mut spans, at, position, key);
            }
            at = position;
        }
        while let Some(&(p, opening, i)) = events.peek() {
            if p != position {
                break;
            }
            events.next();
            if opening {
                if let Some(&(_, _, priority, _)) = captures.get(i) {
                    active.push((priority, i));
                }
            } else if let Some(flag) = ended.get_mut(i) {
                *flag = true;
            }
        }
    }

    // Split the spans at line breaks, which belong to no span.
    let line_starts: Vec<usize> = (first..end_line).map(line_start).collect();
    for (mut s, e, key) in spans {
        let mut index = line_starts.partition_point(|&ls| ls <= s).saturating_sub(1);
        while s < e {
            let Some(&this_start) = line_starts.get(index) else {
                break;
            };
            let next_start = line_starts.get(index + 1).copied().unwrap_or(end);
            // The line's text ends before its line break, if it has one.
            let text_end = if next_start > this_start
                && text.byte(crate::core::text::ByteIdx::new(next_start - 1)) == Some(b'\n')
            {
                next_start - 1
            } else {
                next_start
            };
            let piece_end = e.min(text_end);
            if piece_end > s
                && let Some(spans) = result.lines.get_mut(index)
            {
                spans.push(HighlightSpan {
                    start: s - this_start,
                    end: piece_end - this_start,
                    key,
                });
            }
            s = next_start.max(s + 1);
            index += 1;
        }
    }
    result
}

/// Adds a span, joining it to the one before when they meet and have the same key.
fn push_span(
    spans: &mut Vec<(usize, usize, HighlightKey)>,
    start: usize,
    end: usize,
    key: HighlightKey,
) {
    if let Some(last) = spans.last_mut()
        && last.1 == start
        && last.2 == key
    {
        last.1 = end;
        return;
    }
    spans.push((start, end, key));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::syntax::{Languages, Parsers, parse};

    fn highlighted(source: &str, grammar: Grammar) -> Vec<Vec<(String, &'static str)>> {
        let text = Text::from(source);
        let tree = parse(
            &mut Parsers::default(),
            &text,
            grammar,
            None,
            &Languages::default(),
            &mut || false,
        )
        .expect("parses");
        let all = highlight_lines(
            &tree,
            &text,
            LineIdx::new(0)..LineIdx::new(text.len_lines()),
            &mut || false,
        );
        assert!(all.complete);
        all.lines
            .iter()
            .enumerate()
            .map(|(i, spans)| {
                let line = text
                    .line(LineIdx::new(i))
                    .map(|l| l.to_string())
                    .unwrap_or_default();
                spans
                    .iter()
                    .map(|s| {
                        (
                            line.get(s.start..s.end).unwrap_or("?").to_string(),
                            s.key.name().unwrap_or("?"),
                        )
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn rust_keywords_functions_and_strings() {
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let lines = highlighted("fn main() {\n    let s = \"hi\\n\";\n}\n", Grammar::Rust);
        let first = &lines[0];
        assert!(first.contains(&("fn".to_string(), "keyword")), "{first:?}");
        assert!(
            first.contains(&("main".to_string(), "function")),
            "{first:?}"
        );
        let second = &lines[1];
        assert!(
            second.contains(&("let".to_string(), "keyword")),
            "{second:?}"
        );
        // The escape inside the string wins over the string: the smaller node.
        assert!(
            second.contains(&("\\n".to_string(), "escape")),
            "{second:?}"
        );
        assert!(
            second.contains(&("\"hi".to_string(), "string")),
            "{second:?}"
        );
    }

    #[test]
    fn for_the_same_node_the_last_pattern_wins() {
        // The C query starts with `(identifier) @variable` and refines it later, as
        // tree-sitter's highlighter reads it.
        if Grammar::C.is_built_in() {
            let lines = highlighted("int main(void) { f(1); }\n", Grammar::C);
            let first = &lines[0];
            assert!(
                first.contains(&("main".to_string(), "function")),
                "{first:?}"
            );
            assert!(first.contains(&("f".to_string(), "function")), "{first:?}");
        }
        // `(comment) @comment @spell`: the spell capture is no highlight.
        if Grammar::Containerfile.is_built_in() {
            let lines = highlighted("# tools\nFROM alpine\n", Grammar::Containerfile);
            assert_eq!(lines[0], [("# tools".to_string(), "comment")]);
        }
    }

    #[test]
    fn a_span_across_lines_is_split_at_each_line_break() {
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let lines = highlighted("/* one\ntwo\nthree */\n", Grammar::Rust);
        assert_eq!(lines[0], [("/* one".to_string(), "comment")]);
        assert_eq!(lines[1], [("two".to_string(), "comment")]);
        assert_eq!(lines[2], [("three */".to_string(), "comment")]);
    }

    #[test]
    fn injected_layers_win_over_their_host() {
        if !Grammar::Markdown.is_built_in() || !Grammar::Rust.is_built_in() {
            return;
        }
        let lines = highlighted("```rust\nfn f() {}\n```\n", Grammar::Markdown);
        assert!(
            lines[1].contains(&("fn".to_string(), "keyword")),
            "{:?}",
            lines[1]
        );
    }

    #[test]
    fn only_the_lines_asked_for_are_highlighted() {
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let text = Text::from("fn a() {}\nfn b() {}\nfn c() {}\n");
        let tree = parse(
            &mut Parsers::default(),
            &text,
            Grammar::Rust,
            None,
            &Languages::default(),
            &mut || false,
        )
        .expect("parses");
        let some = highlight_lines(&tree, &text, LineIdx::new(1)..LineIdx::new(2), &mut || {
            false
        });
        assert_eq!(some.first, 1);
        assert_eq!(some.lines.len(), 1);
        let names: Vec<_> = some.lines[0].iter().map(|s| (s.start, s.end)).collect();
        assert!(names.contains(&(0, 2)), "{names:?}");
        // Past the end of the text: nothing.
        let none = highlight_lines(&tree, &text, LineIdx::new(9)..LineIdx::new(12), &mut || {
            false
        });
        assert!(none.lines.is_empty());
    }

    #[test]
    fn a_stop_leaves_the_result_incomplete() {
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let source = "fn f() { let x = 1; }\n".repeat(500);
        let text = Text::from(source.as_str());
        let tree = parse(
            &mut Parsers::default(),
            &text,
            Grammar::Rust,
            None,
            &Languages::default(),
            &mut || false,
        )
        .expect("parses");
        let cut = highlight_lines(
            &tree,
            &text,
            LineIdx::new(0)..LineIdx::new(500),
            &mut || true,
        );
        assert!(!cut.complete);
    }
}
