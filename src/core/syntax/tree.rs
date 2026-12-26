//! Syntax trees with injection layers, and parsing them (design §9.2, plan M3.2, M3.3).
//!
//! A [`SyntaxTree`] has a root layer, which parses the whole text in the buffer's grammar,
//! and injection layers, each of which parses some ranges of the text in another grammar
//! (Markdown's inline text and code fences, `<script>` and `<style>` in HTML). Injections come
//! from each grammar's injection query, for the language pairs that the language registry
//! allows ([`Injections`]).
//!
//! **Keeping a tree aligned.** Each change to the text is applied to every layer as a
//! tree-sitter `InputEdit` ([`SyntaxTree::edit`]): node positions move with the text, and the
//! layers whose ranges the change touched are marked. Parsing again with the edited tree
//! ([`parse`]) reuses everything the change did not touch. Injection layers whose ranges are
//! unchanged and untouched are kept as they are; the others are parsed again, incrementally
//! when a layer of the same grammar started at the same place.
//!
//! [`parse`] is a pure function of the text and the old tree: the syntax worker runs it, and
//! tests compare its incremental results with fresh parses.

use std::collections::HashMap;
use std::fmt;
use std::ops::ControlFlow;

use tree_sitter::{
    InputEdit, Node, ParseOptions, Parser, Point, QueryCursor, QueryCursorOptions, Range, Tree,
};

use super::grammar::{Grammar, GrammarSyntax};
use super::highlight::MATCH_LIMIT;
use super::language::{Injections, Languages};
use super::{SyntaxError, TextChunks};
use crate::core::text::{ChangeRecord, Text};
use tree_sitter::StreamingIterator;

/// How deep injections nest: Markdown, its code fence's HTML, the HTML's script.
const MAX_DEPTH: u8 = 3;

/// The most injection layers one tree has; injections beyond it are left out.
const MAX_LAYERS: usize = 20_000;

/// One layer of a syntax tree.
#[derive(Clone)]
pub struct Layer {
    grammar: Grammar,
    tree: Tree,
    /// The ranges the layer parses; empty for the root layer, which parses everything.
    ranges: Vec<Range>,
    /// How many injections deep the layer is: 0 for the root layer.
    depth: u8,
    /// An edit since the layer was parsed touched its ranges.
    touched: bool,
}

impl fmt::Debug for Layer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Layer")
            .field("grammar", &self.grammar)
            .field("ranges", &self.ranges.len())
            .field("depth", &self.depth)
            .field("touched", &self.touched)
            .finish_non_exhaustive()
    }
}

impl Layer {
    /// The layer's grammar.
    #[must_use]
    pub fn grammar(&self) -> Grammar {
        self.grammar
    }

    /// The layer's tree.
    #[must_use]
    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    /// The ranges the layer parses; empty for the root layer.
    #[must_use]
    pub fn ranges(&self) -> &[Range] {
        &self.ranges
    }

    /// How many injections deep the layer is: 0 for the root layer.
    #[must_use]
    pub fn depth(&self) -> u8 {
        self.depth
    }

    /// Returns `true` if the layer covers some of the bytes `start..end`.
    #[must_use]
    pub fn overlaps(&self, start: usize, end: usize) -> bool {
        if self.ranges.is_empty() {
            return true;
        }
        // The ranges are in order and do not overlap.
        let after = self.ranges.partition_point(|r| r.end_byte <= start);
        self.ranges.get(after).is_some_and(|r| r.start_byte < end)
    }

    fn key(&self) -> LayerKey {
        LayerKey {
            grammar: self.grammar,
            depth: self.depth,
            start: self.ranges.first().map_or(0, |r| r.start_byte),
        }
    }
}

/// Finds the old layer a new injection layer can reuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct LayerKey {
    grammar: Grammar,
    depth: u8,
    start: usize,
}

/// A syntax tree: the root layer and the injection layers, in the order they were found
/// (each layer after the layer it is injected into).
#[derive(Clone, Debug)]
pub struct SyntaxTree {
    layers: Vec<Layer>,
}

impl PartialEq for SyntaxTree {
    /// Trees are equal if their layers have the same grammars, ranges, and root nodes:
    /// clones of one tree, edited the same way.
    fn eq(&self, other: &Self) -> bool {
        self.layers.len() == other.layers.len()
            && self.layers.iter().zip(&other.layers).all(|(a, b)| {
                a.grammar == b.grammar
                    && a.ranges == b.ranges
                    && a.tree.root_node().id() == b.tree.root_node().id()
            })
    }
}

impl SyntaxTree {
    /// The layers: the root first, then the injections.
    #[must_use]
    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    /// The root layer's grammar.
    #[must_use]
    pub fn grammar(&self) -> Option<Grammar> {
        self.layers.first().map(Layer::grammar)
    }

    /// The root layer's tree.
    #[must_use]
    pub fn root(&self) -> Option<&Tree> {
        self.layers.first().map(Layer::tree)
    }

    /// Applies a change to every layer, so that the tree stays aligned with the text until
    /// it is parsed again.
    pub fn edit(&mut self, record: &ChangeRecord) {
        let edit = input_edit(record);
        for layer in &mut self.layers {
            layer.tree.edit(&edit);
            if layer.ranges.is_empty() {
                layer.touched = true;
                continue;
            }
            let mut touched = false;
            for range in &mut layer.ranges {
                // A change touching a range's edge may change what the range holds.
                touched |=
                    edit.start_byte <= range.end_byte && edit.old_end_byte >= range.start_byte;
                edit.edit_range(range);
            }
            layer.ranges.retain(|r| r.end_byte > r.start_byte);
            layer.touched |= touched;
        }
    }
}

/// The tree-sitter edit for a change record. Positions are line and byte column, as
/// tree-sitter's points are.
#[must_use]
pub fn input_edit(record: &ChangeRecord) -> InputEdit {
    let point = |p: crate::core::text::Position| Point::new(p.line.get(), p.col.get());
    InputEdit {
        start_byte: record.start_byte.get(),
        old_end_byte: record.old_end_byte.get(),
        new_end_byte: record.new_end_byte.get(),
        start_position: point(record.start),
        old_end_position: point(record.old_end),
        new_end_position: point(record.new_end),
    }
}

/// Why a parse produced no tree.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// The caller stopped it: it became stale or ran out of time.
    #[error("parsing stopped")]
    Stopped,
    /// The grammar is not available.
    #[error(transparent)]
    Grammar(#[from] SyntaxError),
}

/// Tree-sitter parsers, one per grammar, kept between parses.
#[derive(Default)]
pub struct Parsers {
    parsers: HashMap<Grammar, Parser>,
}

impl fmt::Debug for Parsers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Parsers")
            .field("grammars", &self.parsers.len())
            .finish()
    }
}

impl Parsers {
    fn get(&mut self, syntax: &GrammarSyntax) -> Result<&mut Parser, SyntaxError> {
        let grammar = syntax.grammar();
        match self.parsers.entry(grammar) {
            std::collections::hash_map::Entry::Occupied(entry) => Ok(entry.into_mut()),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let mut parser = Parser::new();
                parser
                    .set_language(syntax.language())
                    .map_err(|_| SyntaxError::Version {
                        grammar,
                        version: syntax.language().abi_version(),
                    })?;
                Ok(entry.insert(parser))
            }
        }
    }
}

/// Parses `text` in `grammar` with its injections, reusing `old`, which must have been edited
/// to match `text` ([`SyntaxTree::edit`]). `stop` is asked now and then whether to give up.
/// The text is taken to be in the grammar's own language, whose rules say which languages
/// it may inject ([`Languages::grammar_injections`]); [`parse_with_injections`] takes the
/// rules of another language that uses the grammar.
///
/// # Errors
///
/// Returns [`ParseError::Stopped`] if `stop` returned `true`, and [`ParseError::Grammar`] if
/// the grammar is not available.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::syntax::{Grammar, Languages, Parsers, parse};
/// use guru::core::text::Text;
///
/// if Grammar::Rust.is_built_in() {
///     let text = Text::from("fn main() {}\n");
///     let tree = parse(&mut Parsers::default(), &text, Grammar::Rust, None, &Languages::default(), &mut || false)?;
///     assert_eq!(tree.root().map(|t| t.root_node().kind()), Some("source_file"));
/// }
/// # Ok(())
/// # }
/// ```
pub fn parse(
    parsers: &mut Parsers,
    text: &Text,
    grammar: Grammar,
    old: Option<&SyntaxTree>,
    languages: &Languages,
    stop: &mut dyn FnMut() -> bool,
) -> Result<SyntaxTree, ParseError> {
    let injections = languages.grammar_injections(grammar);
    parse_with_injections(parsers, text, grammar, &injections, old, languages, stop)
}

/// Parses `text` as [`parse`] does, for a buffer whose language uses `grammar` and lets it
/// inject what `injections` says (the buffer's 'filetype' may be one of several languages
/// that share a grammar). Layers injected into the text follow the rules of their grammar's
/// own language.
///
/// # Errors
///
/// Returns [`ParseError::Stopped`] if `stop` returned `true`, and [`ParseError::Grammar`] if
/// the grammar is not available.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::syntax::{Grammar, Injections, Languages, Parsers, parse_with_injections};
/// use guru::core::text::Text;
///
/// if Grammar::Html.is_built_in() && Grammar::JavaScript.is_built_in() {
///     let text = Text::from("<script>let x = 1;</script>\n");
///     let languages = Languages::default();
///     let tree = parse_with_injections(
///         &mut Parsers::default(), &text, Grammar::Html, &Injections::None, None, &languages,
///         &mut || false,
///     )?;
///     assert_eq!(tree.layers().len(), 1, "no script layer");
/// }
/// # Ok(())
/// # }
/// ```
pub fn parse_with_injections(
    parsers: &mut Parsers,
    text: &Text,
    grammar: Grammar,
    injections: &Injections,
    old: Option<&SyntaxTree>,
    languages: &Languages,
    stop: &mut dyn FnMut() -> bool,
) -> Result<SyntaxTree, ParseError> {
    let old = old.filter(|t| t.grammar() == Some(grammar));
    let Some(root) = parse_layer(
        parsers,
        text,
        grammar,
        &[],
        old.and_then(SyntaxTree::root),
        stop,
    )?
    else {
        // The whole text is always a range tree-sitter takes.
        return Err(ParseError::Stopped);
    };
    let mut layers = vec![Layer {
        grammar,
        tree: root,
        ranges: Vec::new(),
        depth: 0,
        touched: false,
    }];
    // Old injection layers by where they started, to reuse.
    let mut reusable: HashMap<LayerKey, Vec<&Layer>> = HashMap::new();
    for layer in old.map_or(&[][..], |t| &t.layers[1..]) {
        reusable.entry(layer.key()).or_default().push(layer);
    }
    let mut index = 0;
    while let Some(host) = layers.get(index) {
        index += 1;
        if host.depth >= MAX_DEPTH {
            continue;
        }
        let depth = host.depth;
        // The buffer's language decides what the root layer injects; an injected layer
        // follows its grammar's own language.
        let nested;
        let policy = if depth == 0 {
            injections
        } else {
            nested = languages.grammar_injections(host.grammar);
            &nested
        };
        let found = find_injections(host, text, languages, policy, stop)?;
        for (injected, ranges) in found {
            if layers.len() >= MAX_LAYERS {
                break;
            }
            let key = LayerKey {
                grammar: injected,
                depth: depth + 1,
                start: ranges.first().map_or(0, |r| r.start_byte),
            };
            let previous = reusable.get_mut(&key).and_then(Vec::pop);
            let tree = match previous {
                Some(layer) if !layer.touched && layer.ranges == ranges => layer.tree.clone(),
                previous => match parse_layer(
                    parsers,
                    text,
                    injected,
                    &ranges,
                    previous.map(Layer::tree),
                    stop,
                ) {
                    Ok(Some(tree)) => tree,
                    // Ranges that tree-sitter refuses leave their text to the host layer;
                    // parsing the whole text in the injected grammar would hide the host's
                    // highlights.
                    Ok(None) => continue,
                    Err(ParseError::Stopped) => return Err(ParseError::Stopped),
                    // An injected grammar that is missing leaves its text plain.
                    Err(ParseError::Grammar(_)) => continue,
                },
            };
            layers.push(Layer {
                grammar: injected,
                tree,
                ranges,
                depth: depth + 1,
                touched: false,
            });
        }
    }
    Ok(SyntaxTree { layers })
}

/// Parses one layer: the whole text, or `ranges` of it. Returns `None` if tree-sitter refuses
/// the ranges (out of order or overlapping).
fn parse_layer(
    parsers: &mut Parsers,
    text: &Text,
    grammar: Grammar,
    ranges: &[Range],
    old: Option<&Tree>,
    stop: &mut dyn FnMut() -> bool,
) -> Result<Option<Tree>, ParseError> {
    let syntax = grammar.syntax()?;
    let old = old.filter(|_| !grammar.reparses_from_scratch());
    let parser = parsers.get(syntax)?;
    if parser.set_included_ranges(ranges).is_err() {
        return Ok(None);
    }
    let mut progress = |_: &tree_sitter::ParseState| {
        if stop() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let options = ParseOptions::new().progress_callback(&mut progress);
    let tree = parser.parse_with_options(
        &mut |byte, _point| text.bytes_from(byte),
        old,
        Some(options),
    );
    match tree {
        Some(tree) => Ok(Some(tree)),
        None => {
            // A stopped parse would otherwise resume where it stopped on the next call.
            parser.reset();
            Err(ParseError::Stopped)
        }
    }
}

/// The injections a layer's injection query finds, as `policy` allows them: each injected
/// grammar with the ranges it parses, in the order of the text. Injections of one pattern
/// marked `injection.combined` share one layer. The query stops at [`MATCH_LIMIT`] matches in
/// progress, as highlight queries do, and when `stop` says so.
fn find_injections(
    host: &Layer,
    text: &Text,
    languages: &Languages,
    policy: &Injections,
    stop: &mut dyn FnMut() -> bool,
) -> Result<Vec<(Grammar, Vec<Range>)>, ParseError> {
    let syntax = host.grammar.syntax()?;
    let Some(query) = syntax.injections() else {
        return Ok(Vec::new());
    };
    if *policy == Injections::None {
        return Ok(Vec::new());
    }
    let allowed = |grammar: Grammar| match policy {
        Injections::None => false,
        Injections::Any => true,
        Injections::Only(names) => names
            .iter()
            .any(|name| languages.injected_grammar(name) == Some(grammar)),
    };
    let captures = syntax.injection_captures();
    let mut cursor = QueryCursor::new();
    cursor.set_match_limit(MATCH_LIMIT);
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
    let mut matches =
        cursor.matches_with_options(query, host.tree.root_node(), TextChunks(text), options);
    let mut found: Vec<(Grammar, Vec<Range>)> = Vec::new();
    // Combined layers by pattern and grammar: their index in `found`.
    let mut combined: HashMap<(usize, Grammar), usize> = HashMap::new();
    while let Some(m) = matches.next() {
        let properties = query.property_settings(m.pattern_index);
        let property = |key: &str| properties.iter().find(|p| &*p.key == key);
        let mut name = property("injection.language")
            .and_then(|p| p.value.as_deref())
            .map(str::to_string);
        let mut content = Vec::new();
        for capture in m.captures() {
            if Some(capture.index) == captures.language {
                name = Some(node_text(capture.node, text));
            } else if Some(capture.index) == captures.content {
                content.push(capture.node);
            }
        }
        let Some(grammar) = name.as_deref().and_then(|n| languages.injected_grammar(n)) else {
            continue;
        };
        if !allowed(grammar) || !grammar.is_built_in() {
            continue;
        }
        let include_children = property("injection.include-children").is_some();
        let mut ranges = Vec::new();
        for node in content {
            content_ranges(node, include_children, host, &mut ranges);
        }
        if ranges.is_empty() {
            continue;
        }
        if property("injection.combined").is_some() {
            let slot = *combined
                .entry((m.pattern_index, grammar))
                .or_insert_with(|| {
                    found.push((grammar, Vec::new()));
                    found.len() - 1
                });
            if let Some((_, all)) = found.get_mut(slot) {
                all.extend(ranges);
            }
        } else {
            found.push((grammar, ranges));
        }
    }
    drop(matches);
    if stopped {
        return Err(ParseError::Stopped);
    }
    for (_, ranges) in &mut found {
        ranges.sort_by_key(|r| r.start_byte);
        ranges.dedup_by(|b, a| b.start_byte < a.end_byte);
    }
    found.sort_by_key(|(_, ranges)| ranges.first().map_or(0, |r| r.start_byte));
    Ok(found)
}

/// The text of a node, for an injection's language name (a few bytes).
fn node_text(node: Node<'_>, text: &Text) -> String {
    let (start, end) = (node.start_byte(), node.end_byte().min(start_plus(node, 64)));
    let mut bytes = Vec::with_capacity(end.saturating_sub(start));
    let mut at = start;
    while at < end {
        let chunk = text.bytes_from(at);
        if chunk.is_empty() {
            break;
        }
        let take = chunk.len().min(end - at);
        bytes.extend_from_slice(chunk.get(..take).unwrap_or_default());
        at += take;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn start_plus(node: Node<'_>, limit: usize) -> usize {
    node.start_byte().saturating_add(limit)
}

/// Adds the ranges of an injection's content node: the whole node, or without its named
/// children unless `injection.include-children` is set, as Neovim does. (Markdown's code
/// fences have named children only for the `>` of block quotes around them.) Ranges are
/// limited to the host layer's own ranges.
fn content_ranges(node: Node<'_>, include_children: bool, host: &Layer, out: &mut Vec<Range>) {
    let mut pieces = Vec::new();
    if include_children || node.named_child_count() == 0 {
        pieces.push(node.range());
    } else {
        let mut start = (node.start_byte(), node.start_position());
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.start_byte() > start.0 {
                pieces.push(Range {
                    start_byte: start.0,
                    end_byte: child.start_byte(),
                    start_point: start.1,
                    end_point: child.start_position(),
                });
            }
            start = (child.end_byte(), child.end_position());
        }
        if node.end_byte() > start.0 {
            pieces.push(Range {
                start_byte: start.0,
                end_byte: node.end_byte(),
                start_point: start.1,
                end_point: node.end_position(),
            });
        }
    }
    for piece in pieces {
        if host.ranges.is_empty() {
            out.push(piece);
            continue;
        }
        for range in &host.ranges {
            let start = piece.start_byte.max(range.start_byte);
            let end = piece.end_byte.min(range.end_byte);
            if start < end {
                out.push(Range {
                    start_byte: start,
                    end_byte: end,
                    start_point: if start == piece.start_byte {
                        piece.start_point
                    } else {
                        range.start_point
                    },
                    end_point: if end == piece.end_byte {
                        piece.end_point
                    } else {
                        range.end_point
                    },
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::text::{ByteIdx, Edit, Transaction};

    fn parse_fresh(text: &Text, grammar: Grammar) -> SyntaxTree {
        parse(
            &mut Parsers::default(),
            text,
            grammar,
            None,
            &Languages::default(),
            &mut || false,
        )
        .expect("parses")
    }

    /// A layer's grammar, byte ranges, and tree.
    type LayerShape = (Grammar, Vec<(usize, usize)>, String);

    fn sexps(tree: &SyntaxTree) -> Vec<LayerShape> {
        tree.layers()
            .iter()
            .map(|l| {
                (
                    l.grammar(),
                    l.ranges()
                        .iter()
                        .map(|r| (r.start_byte, r.end_byte))
                        .collect(),
                    l.tree().root_node().to_sexp(),
                )
            })
            .collect()
    }

    #[test]
    fn markdown_injects_inline_text_and_code_fences() {
        if !Grammar::Markdown.is_built_in() || !Grammar::Rust.is_built_in() {
            return;
        }
        let text = Text::from("# Title\n\nSome *text*.\n\n```rust\nfn main() {}\n```\n");
        let tree = parse_fresh(&text, Grammar::Markdown);
        let grammars: Vec<Grammar> = tree.layers().iter().map(Layer::grammar).collect();
        assert_eq!(grammars.first(), Some(&Grammar::Markdown));
        assert!(grammars.contains(&Grammar::MarkdownInline), "{grammars:?}");
        assert!(grammars.contains(&Grammar::Rust), "{grammars:?}");
        let rust = tree
            .layers()
            .iter()
            .find(|l| l.grammar() == Grammar::Rust)
            .expect("a Rust layer");
        let range = rust.ranges().first().expect("a range");
        assert_eq!(
            text.slice_to_string(ByteIdx::new(range.start_byte)..ByteIdx::new(range.end_byte))
                .expect("in range"),
            "fn main() {}\n"
        );
    }

    #[test]
    fn html_injects_script_and_style_only() {
        if !Grammar::Html.is_built_in() || !Grammar::JavaScript.is_built_in() {
            return;
        }
        let text =
            Text::from("<style>p { color: red }</style>\n<script>let x = 1;</script>\n<p>hi</p>\n");
        let tree = parse_fresh(&text, Grammar::Html);
        let grammars: Vec<Grammar> = tree.layers().iter().map(Layer::grammar).collect();
        assert_eq!(grammars, [Grammar::Html, Grammar::Css, Grammar::JavaScript]);
    }

    #[test]
    fn a_language_of_the_users_on_a_grammar_leaves_that_grammars_own_language_alone() {
        // Regression (M3 review H-4): injection rules were looked up by grammar in name
        // order, so `[languages.astro] grammar = "html"` took `<script>` and `<style>` away
        // from every HTML file.
        use crate::core::syntax::LanguageConfig;
        if !Grammar::Html.is_built_in() || !Grammar::JavaScript.is_built_in() {
            return;
        }
        let languages = Languages::new(&[LanguageConfig {
            name: "astro".to_string(),
            grammar: Some(Grammar::Html),
            extensions: vec!["astro".to_string()],
            ..LanguageConfig::default()
        }]);
        let text = Text::from("<script>let x = 1;</script>\n");
        let grammars = |tree: &SyntaxTree| -> Vec<Grammar> {
            tree.layers().iter().map(Layer::grammar).collect()
        };
        let tree = parse(
            &mut Parsers::default(),
            &text,
            Grammar::Html,
            None,
            &languages,
            &mut || false,
        )
        .expect("parses");
        assert_eq!(grammars(&tree), [Grammar::Html, Grammar::JavaScript]);
        // The user's language follows its own rules, which inject nothing.
        let astro = languages
            .get("astro")
            .map(|l| l.injections().clone())
            .expect("astro is defined");
        assert_eq!(astro, Injections::None);
        let tree = parse_with_injections(
            &mut Parsers::default(),
            &text,
            Grammar::Html,
            &astro,
            None,
            &languages,
            &mut || false,
        )
        .expect("parses");
        assert_eq!(grammars(&tree), [Grammar::Html]);
    }

    #[test]
    fn ranges_tree_sitter_refuses_leave_the_text_to_the_host() {
        // Regression (M3 review H-4): refused ranges were parsed as the whole text, which
        // then showed in the injected language.
        if !Grammar::JavaScript.is_built_in() {
            return;
        }
        let text = Text::from("let a = 1;\nlet b = 2;\n");
        let range = |start: usize, end: usize| Range {
            start_byte: start,
            end_byte: end,
            start_point: Point::new(0, start),
            end_point: Point::new(0, end),
        };
        let backwards = [range(11, 21), range(0, 10)];
        let mut parsers = Parsers::default();
        let parsed = parse_layer(
            &mut parsers,
            &text,
            Grammar::JavaScript,
            &backwards,
            None,
            &mut || false,
        );
        assert!(matches!(parsed, Ok(None)), "{parsed:?}");
        // The parser takes good ranges after that.
        let parsed = parse_layer(
            &mut parsers,
            &text,
            Grammar::JavaScript,
            &[range(0, 10)],
            None,
            &mut || false,
        )
        .expect("parses")
        .expect("ranges in order");
        assert_eq!(parsed.root_node().end_byte(), 10);
    }

    #[test]
    fn the_injection_query_stops_when_asked() {
        // Regression (M3 review H-4): it had no match limit and never asked `stop`, so a
        // parse past its time could not end while the query ran.
        if !Grammar::Markdown.is_built_in() || !Grammar::Rust.is_built_in() {
            return;
        }
        let source = "Some *text*.\n\n```rust\nfn main() {}\n```\n\n".repeat(2_000);
        let text = Text::from(source.as_str());
        let tree = parse_fresh(&text, Grammar::Markdown);
        let root = tree.layers().first().expect("a root layer");
        let languages = Languages::default();
        let all = find_injections(root, &text, &languages, &Injections::Any, &mut || false)
            .expect("finds");
        assert!(all.len() > 2_000, "{}", all.len());
        let stopped = find_injections(root, &text, &languages, &Injections::Any, &mut || true);
        assert_eq!(stopped.err(), Some(ParseError::Stopped));
    }

    #[test]
    fn languages_without_configured_injections_get_none() {
        if !Grammar::Rust.is_built_in() {
            return;
        }
        // Rust's injection query injects Rust into macros; no pair is configured for Rust.
        let text = Text::from("fn main() { println!(\"{}\", 1); }\n");
        assert_eq!(parse_fresh(&text, Grammar::Rust).layers().len(), 1);
    }

    #[test]
    fn a_stopped_parse_returns_stopped_and_the_next_one_starts_over() {
        if !Grammar::Rust.is_built_in() {
            return;
        }
        let source = "fn f() { let x = 1; }\n".repeat(2_000);
        let text = Text::from(source.as_str());
        let mut parsers = Parsers::default();
        let stopped = parse(
            &mut parsers,
            &text,
            Grammar::Rust,
            None,
            &Languages::default(),
            &mut || true,
        );
        assert_eq!(stopped.err(), Some(ParseError::Stopped));
        let other = Text::from("struct S;\n");
        let tree = parse(
            &mut parsers,
            &other,
            Grammar::Rust,
            None,
            &Languages::default(),
            &mut || false,
        )
        .expect("parses");
        assert_eq!(sexps(&tree), sexps(&parse_fresh(&other, Grammar::Rust)));
    }

    #[test]
    fn edits_move_injection_ranges_and_mark_touched_layers() {
        if !Grammar::Markdown.is_built_in() || !Grammar::Rust.is_built_in() {
            return;
        }
        let mut text = Text::from("Intro.\n\n```rust\nfn main() {}\n```\n\nEnd.\n");
        let mut tree = parse_fresh(&text, Grammar::Markdown);
        let rust_start = |tree: &SyntaxTree| {
            tree.layers()
                .iter()
                .find(|l| l.grammar() == Grammar::Rust)
                .and_then(|l| l.ranges().first())
                .map(|r| r.start_byte)
        };
        let before = rust_start(&tree).expect("a Rust layer");
        let transaction = Transaction::single(Edit::insert(ByteIdx::new(0), "New "));
        let changes = text.apply(&transaction).expect("applies");
        for record in changes.records() {
            tree.edit(record);
        }
        assert_eq!(rust_start(&tree), Some(before + 4));
        let touched: Vec<(Grammar, bool)> = tree
            .layers()
            .iter()
            .map(|l| (l.grammar(), l.touched))
            .collect();
        assert!(touched.contains(&(Grammar::Rust, false)), "{touched:?}");
        assert!(touched.contains(&(Grammar::Markdown, true)), "{touched:?}");
    }

    mod incremental {
        use super::*;
        use proptest::prelude::*;

        /// Pieces of source text that make interesting trees: tokens, strings, comments,
        /// brackets, and Markdown fences, so that injections come and go.
        const PIECES: &[&str] = &[
            "fn ",
            "f",
            "(",
            ")",
            "{",
            "}",
            "[",
            "]",
            "let x = 1;",
            "\"s\"",
            "\"",
            "// c\n",
            "/* ",
            " */",
            "\n",
            " ",
            "struct S;",
            "if a { b }",
            "'a'",
            "#",
            "```rust\n",
            "```\n",
            "*em*",
            "`code`",
            "<script>",
            "</script>",
            "- item\n",
        ];

        fn piece() -> impl Strategy<Value = String> {
            prop::sample::select(PIECES).prop_map(str::to_string)
        }

        fn source() -> impl Strategy<Value = String> {
            prop::collection::vec(piece(), 0..40).prop_map(|p| p.concat())
        }

        /// An edit: where (as a fraction of the text), how much to delete, what to insert.
        fn edits() -> impl Strategy<Value = Vec<(f64, usize, String)>> {
            prop::collection::vec(
                (
                    0.0..=1.0f64,
                    0..8usize,
                    prop::collection::vec(piece(), 0..3),
                ),
                1..8,
            )
            .prop_map(|v| {
                v.into_iter()
                    .map(|(at, del, ins)| (at, del, ins.concat()))
                    .collect()
            })
        }

        fn char_floor(text: &Text, mut at: usize) -> usize {
            while at > 0 && !text.is_char_boundary(ByteIdx::new(at)) {
                at -= 1;
            }
            at
        }

        fn check(grammar: Grammar, source: &str, edits: &[(f64, usize, String)]) {
            if !grammar.is_built_in() {
                return;
            }
            let languages = Languages::default();
            let mut parsers = Parsers::default();
            let mut text = Text::from(source);
            let mut tree = parse(&mut parsers, &text, grammar, None, &languages, &mut || {
                false
            })
            .expect("parses");
            for (at, delete, insert) in edits {
                let len = text.len_bytes();
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    clippy::cast_precision_loss
                )]
                let start = char_floor(&text, ((len as f64) * at) as usize);
                let end = char_floor(&text, (start + delete).min(len));
                let edit = Edit::new(
                    ByteIdx::new(start)..ByteIdx::new(end.max(start)),
                    insert.as_str(),
                );
                let changes = text.apply(&Transaction::single(edit)).expect("applies");
                for record in changes.records() {
                    tree.edit(record);
                }
                tree = parse(
                    &mut parsers,
                    &text,
                    grammar,
                    Some(&tree),
                    &languages,
                    &mut || false,
                )
                .expect("parses");
            }
            let fresh = parse(
                &mut Parsers::default(),
                &text,
                grammar,
                None,
                &languages,
                &mut || false,
            )
            .expect("parses");
            assert_eq!(sexps(&tree), sexps(&fresh), "text: {:?}", text.contents());
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(64))]

            #[test]
            fn incremental_rust_parses_match_fresh_ones(source in source(), edits in edits()) {
                check(Grammar::Rust, &source, &edits);
            }

            #[test]
            fn incremental_markdown_parses_with_injections_match_fresh_ones(
                source in source(),
                edits in edits(),
            ) {
                check(Grammar::Markdown, &source, &edits);
            }

            #[test]
            fn incremental_html_parses_with_injections_match_fresh_ones(
                source in source(),
                edits in edits(),
            ) {
                check(Grammar::Html, &source, &edits);
            }
        }
    }
}
