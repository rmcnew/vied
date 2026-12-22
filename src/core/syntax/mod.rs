//! Syntax highlighting and language support (design §9, plan M3.1 to M3.3).
//!
//! - [`language`]: the language registry and file-type detection.
//! - [`grammar`]: the built-in tree-sitter grammars and their queries.
//! - [`tree`]: syntax trees with injection layers, kept aligned with edits, and parsing.
//! - [`highlight`]: highlight queries over the visible lines.
//! - [`state`]: each buffer's syntax state: its tree, the edits since it was parsed, and its
//!   cached highlights.
//!
//! Everything here is pure: the syntax worker (`app::syntax`) runs [`parse`] and
//! [`highlight_lines`] in the background, and the core runs [`highlight_lines`] with a time
//! budget while it prepares a frame.

pub mod glob;
pub mod grammar;
pub mod highlight;
pub mod language;
pub mod state;
pub mod tree;

pub use glob::glob_matches;
pub use grammar::{Grammar, GrammarSyntax};
pub use highlight::{HighlightKey, HighlightSpan, LineHighlights, MATCH_LIMIT, highlight_lines};
pub use language::{
    DetectionRule, Indentation, Injections, LanguageConfig, LanguageDef, Languages,
};
pub use state::{
    BufferSyntax, HighlightJob, HighlightResult, JobContext, ParseFailure, ParseJob, SyntaxLimits,
    SyntaxOff, SyntaxResult,
};
pub use tree::{Layer, ParseError, Parsers, SyntaxTree, input_edit, parse, parse_with_injections};

use tree_sitter::{Node, TextProvider};

use crate::core::text::Text;

/// Why a grammar cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SyntaxError {
    /// This build of vied does not include the grammar.
    #[error("the {grammar} grammar is not built in (Cargo feature {})", grammar.feature())]
    NotBuiltIn {
        /// The grammar.
        grammar: Grammar,
    },
    /// tree-sitter cannot load the grammar's ABI version.
    #[error("the {grammar} grammar has ABI version {version}, which tree-sitter cannot load")]
    Version {
        /// The grammar.
        grammar: Grammar,
        /// Its ABI version.
        version: usize,
    },
    /// One of the grammar's queries does not compile.
    #[error("a query of the {grammar} grammar is invalid at {row}:{column}: {message}")]
    Query {
        /// The grammar.
        grammar: Grammar,
        /// The line of the query, from 0.
        row: usize,
        /// The column of the query, from 0.
        column: usize,
        /// tree-sitter's message.
        message: String,
    },
}

/// Gives tree-sitter's query predicates (`#eq?`, `#match?`) the text of a node, in chunks
/// of the rope.
#[derive(Debug, Clone, Copy)]
pub struct TextChunks<'a>(pub &'a Text);

impl<'a> TextProvider<&'a [u8]> for TextChunks<'a> {
    type I = NodeChunks<'a>;

    fn text(&mut self, node: Node<'_>) -> Self::I {
        NodeChunks {
            text: self.0,
            at: node.start_byte(),
            end: node.end_byte(),
        }
    }
}

/// The chunks of one node's text.
#[derive(Debug, Clone)]
pub struct NodeChunks<'a> {
    text: &'a Text,
    at: usize,
    end: usize,
}

impl<'a> Iterator for NodeChunks<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if self.at >= self.end {
            return None;
        }
        let chunk = self.text.bytes_from(self.at);
        if chunk.is_empty() {
            self.at = self.end;
            return None;
        }
        let take = chunk.len().min(self.end - self.at);
        self.at += take;
        chunk.get(..take)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_chunks_cover_exactly_the_node() {
        let long = "x".repeat(5_000);
        let text = Text::from(format!("{long}abc{long}").as_str());
        let chunks = NodeChunks {
            text: &text,
            at: 4_990,
            end: 5_010,
        };
        let joined: Vec<u8> = chunks.flatten().copied().collect();
        assert_eq!(joined.len(), 20);
        assert_eq!(&joined[10..13], b"abc");
    }
}
