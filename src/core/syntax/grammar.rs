//! The built-in tree-sitter grammars and their queries (design §9.2, D20, plan M3.0).
//!
//! Each grammar is compiled into vied behind a `lang-*` Cargo feature; a build without the
//! feature still knows the grammar's name, so that file-type detection works, but shows its
//! files as plain text. Queries come from the grammar crates. Grammars whose highlighting
//! builds on another's (C++ on C, TypeScript on JavaScript) concatenate the queries in the
//! order the grammars' own tooling uses.
//!
//! Queries are compiled the first time a grammar is used, on whichever thread uses it first
//! (normally the syntax worker), and shared from then on: a grammar's compiled queries never
//! change while vied runs.

use std::fmt;
use std::sync::OnceLock;

use tree_sitter::{Language, Query};

use super::SyntaxError;

/// A built-in tree-sitter grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Grammar {
    /// Bash and POSIX shell scripts.
    Bash,
    /// C.
    C,
    /// Containerfiles and Dockerfiles.
    Containerfile,
    /// C++.
    Cpp,
    /// CSS.
    Css,
    /// Unified diffs and patches.
    Diff,
    /// Git commit messages.
    GitCommit,
    /// Go.
    Go,
    /// HTML.
    Html,
    /// Java.
    Java,
    /// JavaScript, with JSX.
    JavaScript,
    /// JSON.
    Json,
    /// Lua.
    Lua,
    /// Makefiles.
    Make,
    /// Markdown's block structure.
    Markdown,
    /// Markdown's inline text, injected into the block structure.
    MarkdownInline,
    /// Python.
    Python,
    /// Rust.
    Rust,
    /// TOML.
    Toml,
    /// TSX: TypeScript with JSX.
    Tsx,
    /// TypeScript.
    TypeScript,
    /// YAML.
    Yaml,
}

impl Grammar {
    /// Every grammar, in order.
    pub const ALL: &'static [Grammar] = &[
        Grammar::Bash,
        Grammar::C,
        Grammar::Containerfile,
        Grammar::Cpp,
        Grammar::Css,
        Grammar::Diff,
        Grammar::GitCommit,
        Grammar::Go,
        Grammar::Html,
        Grammar::Java,
        Grammar::JavaScript,
        Grammar::Json,
        Grammar::Lua,
        Grammar::Make,
        Grammar::Markdown,
        Grammar::MarkdownInline,
        Grammar::Python,
        Grammar::Rust,
        Grammar::Toml,
        Grammar::Tsx,
        Grammar::TypeScript,
        Grammar::Yaml,
    ];

    /// The grammar's name, as `[languages.<name>] grammar` names it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Grammar::Bash => "bash",
            Grammar::C => "c",
            Grammar::Containerfile => "containerfile",
            Grammar::Cpp => "cpp",
            Grammar::Css => "css",
            Grammar::Diff => "diff",
            Grammar::GitCommit => "gitcommit",
            Grammar::Go => "go",
            Grammar::Html => "html",
            Grammar::Java => "java",
            Grammar::JavaScript => "javascript",
            Grammar::Json => "json",
            Grammar::Lua => "lua",
            Grammar::Make => "make",
            Grammar::Markdown => "markdown",
            Grammar::MarkdownInline => "markdown_inline",
            Grammar::Python => "python",
            Grammar::Rust => "rust",
            Grammar::Toml => "toml",
            Grammar::Tsx => "tsx",
            Grammar::TypeScript => "typescript",
            Grammar::Yaml => "yaml",
        }
    }

    /// Finds a grammar by its name.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::syntax::Grammar;
    ///
    /// assert_eq!(Grammar::from_name("rust"), Some(Grammar::Rust));
    /// assert_eq!(Grammar::from_name("cobol"), None);
    /// ```
    #[must_use]
    pub fn from_name(name: &str) -> Option<Grammar> {
        Grammar::ALL.iter().copied().find(|g| g.name() == name)
    }

    /// The Cargo feature that builds the grammar in.
    #[must_use]
    pub const fn feature(self) -> &'static str {
        match self {
            Grammar::Bash => "lang-bash",
            Grammar::C => "lang-c",
            Grammar::Containerfile => "lang-containerfile",
            Grammar::Cpp => "lang-cpp",
            Grammar::Css => "lang-css",
            Grammar::Diff => "lang-diff",
            Grammar::GitCommit => "lang-gitcommit",
            Grammar::Go => "lang-go",
            Grammar::Html => "lang-html",
            Grammar::Java => "lang-java",
            Grammar::JavaScript => "lang-javascript",
            Grammar::Json => "lang-json",
            Grammar::Lua => "lang-lua",
            Grammar::Make => "lang-make",
            Grammar::Markdown | Grammar::MarkdownInline => "lang-markdown",
            Grammar::Python => "lang-python",
            Grammar::Rust => "lang-rust",
            Grammar::Toml => "lang-toml",
            Grammar::Tsx | Grammar::TypeScript => "lang-typescript",
            Grammar::Yaml => "lang-yaml",
        }
    }

    /// Returns `true` if the grammar's incremental parses can differ from fresh ones, so that
    /// its layers are always parsed from scratch. Markdown's inline grammar is one: its
    /// external scanner keeps state that an edited tree does not carry (found by the
    /// property tests of `tree`); its layers are a paragraph each, so starting over costs
    /// little.
    #[must_use]
    pub const fn reparses_from_scratch(self) -> bool {
        matches!(self, Grammar::MarkdownInline)
    }

    /// Returns `true` if this build of vied includes the grammar.
    #[must_use]
    pub fn is_built_in(self) -> bool {
        self.sources().is_some()
    }

    /// The grammar and its query sources, if this build includes it.
    fn sources(self) -> Option<Sources> {
        match self {
            #[cfg(feature = "lang-bash")]
            Grammar::Bash => Some(Sources::new(
                tree_sitter_bash::LANGUAGE.into(),
                &[tree_sitter_bash::HIGHLIGHT_QUERY],
                None,
            )),
            #[cfg(feature = "lang-c")]
            Grammar::C => Some(Sources::new(
                tree_sitter_c::LANGUAGE.into(),
                &[tree_sitter_c::HIGHLIGHT_QUERY],
                None,
            )),
            #[cfg(feature = "lang-containerfile")]
            Grammar::Containerfile => Some(Sources::new(
                tree_sitter_containerfile::LANGUAGE.into(),
                &[tree_sitter_containerfile::HIGHLIGHTS_QUERY],
                Some(tree_sitter_containerfile::INJECTIONS_QUERY),
            )),
            #[cfg(feature = "lang-cpp")]
            Grammar::Cpp => Some(Sources::new(
                tree_sitter_cpp::LANGUAGE.into(),
                &[
                    tree_sitter_c::HIGHLIGHT_QUERY,
                    tree_sitter_cpp::HIGHLIGHT_QUERY,
                ],
                None,
            )),
            #[cfg(feature = "lang-css")]
            Grammar::Css => Some(Sources::new(
                tree_sitter_css::LANGUAGE.into(),
                &[tree_sitter_css::HIGHLIGHTS_QUERY],
                None,
            )),
            #[cfg(feature = "lang-diff")]
            Grammar::Diff => Some(Sources::new(
                tree_sitter_diff::LANGUAGE.into(),
                &[tree_sitter_diff::HIGHLIGHTS_QUERY],
                None,
            )),
            #[cfg(feature = "lang-gitcommit")]
            Grammar::GitCommit => Some(Sources::new(
                tree_sitter_gitcommit::LANGUAGE.into(),
                &[tree_sitter_gitcommit::HIGHLIGHTS_QUERY],
                Some(tree_sitter_gitcommit::INJECTIONS_QUERY),
            )),
            #[cfg(feature = "lang-go")]
            Grammar::Go => Some(Sources::new(
                tree_sitter_go::LANGUAGE.into(),
                &[tree_sitter_go::HIGHLIGHTS_QUERY],
                None,
            )),
            #[cfg(feature = "lang-html")]
            Grammar::Html => Some(Sources::new(
                tree_sitter_html::LANGUAGE.into(),
                &[tree_sitter_html::HIGHLIGHTS_QUERY],
                Some(tree_sitter_html::INJECTIONS_QUERY),
            )),
            #[cfg(feature = "lang-java")]
            Grammar::Java => Some(Sources::new(
                tree_sitter_java::LANGUAGE.into(),
                &[tree_sitter_java::HIGHLIGHTS_QUERY],
                None,
            )),
            #[cfg(feature = "lang-javascript")]
            Grammar::JavaScript => Some(Sources::new(
                tree_sitter_javascript::LANGUAGE.into(),
                &[
                    tree_sitter_javascript::HIGHLIGHT_QUERY,
                    tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                ],
                Some(tree_sitter_javascript::INJECTIONS_QUERY),
            )),
            #[cfg(feature = "lang-json")]
            Grammar::Json => Some(Sources::new(
                tree_sitter_json::LANGUAGE.into(),
                &[tree_sitter_json::HIGHLIGHTS_QUERY],
                None,
            )),
            #[cfg(feature = "lang-lua")]
            Grammar::Lua => Some(Sources::new(
                tree_sitter_lua::LANGUAGE.into(),
                &[tree_sitter_lua::HIGHLIGHTS_QUERY],
                Some(tree_sitter_lua::INJECTIONS_QUERY),
            )),
            #[cfg(feature = "lang-make")]
            Grammar::Make => Some(Sources::new(
                tree_sitter_make::LANGUAGE.into(),
                &[tree_sitter_make::HIGHLIGHTS_QUERY],
                None,
            )),
            #[cfg(feature = "lang-markdown")]
            Grammar::Markdown => Some(Sources::new(
                tree_sitter_md::LANGUAGE.into(),
                &[tree_sitter_md::HIGHLIGHT_QUERY_BLOCK],
                Some(tree_sitter_md::INJECTION_QUERY_BLOCK),
            )),
            #[cfg(feature = "lang-markdown")]
            Grammar::MarkdownInline => Some(Sources::new(
                tree_sitter_md::INLINE_LANGUAGE.into(),
                &[tree_sitter_md::HIGHLIGHT_QUERY_INLINE],
                Some(tree_sitter_md::INJECTION_QUERY_INLINE),
            )),
            #[cfg(feature = "lang-python")]
            Grammar::Python => Some(Sources::new(
                tree_sitter_python::LANGUAGE.into(),
                &[tree_sitter_python::HIGHLIGHTS_QUERY],
                None,
            )),
            #[cfg(feature = "lang-rust")]
            Grammar::Rust => Some(Sources::new(
                tree_sitter_rust::LANGUAGE.into(),
                &[tree_sitter_rust::HIGHLIGHTS_QUERY],
                Some(tree_sitter_rust::INJECTIONS_QUERY),
            )),
            #[cfg(feature = "lang-toml")]
            Grammar::Toml => Some(Sources::new(
                tree_sitter_toml_ng::LANGUAGE.into(),
                &[tree_sitter_toml_ng::HIGHLIGHTS_QUERY],
                None,
            )),
            // The TypeScript-specific patterns come last: the last pattern that matches a
            // node gives its highlight, and they are the more specific ones.
            #[cfg(feature = "lang-typescript")]
            Grammar::Tsx => Some(Sources::new(
                tree_sitter_typescript::LANGUAGE_TSX.into(),
                &[
                    tree_sitter_javascript::HIGHLIGHT_QUERY,
                    tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                    tree_sitter_typescript::HIGHLIGHTS_QUERY,
                ],
                Some(tree_sitter_javascript::INJECTIONS_QUERY),
            )),
            #[cfg(feature = "lang-typescript")]
            Grammar::TypeScript => Some(Sources::new(
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                &[
                    tree_sitter_javascript::HIGHLIGHT_QUERY,
                    tree_sitter_typescript::HIGHLIGHTS_QUERY,
                ],
                Some(tree_sitter_javascript::INJECTIONS_QUERY),
            )),
            #[cfg(feature = "lang-yaml")]
            Grammar::Yaml => Some(Sources::new(
                tree_sitter_yaml::LANGUAGE.into(),
                &[tree_sitter_yaml::HIGHLIGHTS_QUERY],
                None,
            )),
            #[allow(unreachable_patterns)] // Unreachable only when every grammar is built in.
            _ => None,
        }
    }

    /// Returns the grammar with its compiled queries, compiling them on first use.
    ///
    /// # Errors
    ///
    /// Returns [`SyntaxError::NotBuiltIn`] if this build of vied does not include the
    /// grammar, [`SyntaxError::Version`] if tree-sitter cannot load it, and
    /// [`SyntaxError::Query`] if one of its queries does not compile.
    pub fn syntax(self) -> Result<&'static GrammarSyntax, SyntaxError> {
        static CACHE: [OnceLock<Result<GrammarSyntax, SyntaxError>>; Grammar::ALL.len()] =
            [const { OnceLock::new() }; Grammar::ALL.len()];
        let Some(slot) = CACHE.get(self as usize) else {
            return Err(SyntaxError::NotBuiltIn { grammar: self });
        };
        slot.get_or_init(|| GrammarSyntax::compile(self))
            .as_ref()
            .map_err(Clone::clone)
    }
}

impl fmt::Display for Grammar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A grammar's language and query sources, before compiling.
struct Sources {
    language: Language,
    highlights: String,
    injections: Option<&'static str>,
}

impl Sources {
    // Only some grammars are built in when features are left out, so this may go unused.
    #[allow(dead_code)]
    fn new(language: Language, highlights: &[&str], injections: Option<&'static str>) -> Self {
        Self {
            language,
            highlights: highlights.join("\n"),
            injections,
        }
    }
}

/// What an injection query captures, by capture index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InjectionCaptures {
    /// `@injection.content`: the text to parse as another language.
    pub content: Option<u32>,
    /// `@injection.language`: a node whose text names the language.
    pub language: Option<u32>,
}

/// A grammar with its compiled highlight and injection queries.
#[derive(Debug)]
pub struct GrammarSyntax {
    grammar: Grammar,
    language: Language,
    highlights: Query,
    injections: Option<Query>,
    injection_captures: InjectionCaptures,
}

impl GrammarSyntax {
    fn compile(grammar: Grammar) -> Result<Self, SyntaxError> {
        let sources = grammar
            .sources()
            .ok_or(SyntaxError::NotBuiltIn { grammar })?;
        let version = sources.language.abi_version();
        if !(tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION..=tree_sitter::LANGUAGE_VERSION)
            .contains(&version)
        {
            return Err(SyntaxError::Version { grammar, version });
        }
        let query = |source: &str| {
            Query::new(&sources.language, source).map_err(|e| SyntaxError::Query {
                grammar,
                row: e.row,
                column: e.column,
                message: e.message,
            })
        };
        let highlights = query(&sources.highlights)?;
        let injections = sources.injections.map(query).transpose()?;
        let injection_captures = injections
            .as_ref()
            .map(|q| InjectionCaptures {
                content: q.capture_index_for_name("injection.content"),
                language: q.capture_index_for_name("injection.language"),
            })
            .unwrap_or_default();
        Ok(Self {
            grammar,
            language: sources.language,
            highlights,
            injections,
            injection_captures,
        })
    }

    /// The grammar.
    #[must_use]
    pub fn grammar(&self) -> Grammar {
        self.grammar
    }

    /// The tree-sitter language.
    #[must_use]
    pub fn language(&self) -> &Language {
        &self.language
    }

    /// The highlight query.
    #[must_use]
    pub fn highlights(&self) -> &Query {
        &self.highlights
    }

    /// The injection query, if the grammar has one.
    #[must_use]
    pub fn injections(&self) -> Option<&Query> {
        self.injections.as_ref()
    }

    /// The capture indices of the injection query.
    #[must_use]
    pub fn injection_captures(&self) -> InjectionCaptures {
        self.injection_captures
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_built_in_grammar_loads_and_its_queries_compile() {
        for &grammar in Grammar::ALL {
            if !grammar.is_built_in() {
                continue;
            }
            let syntax = grammar
                .syntax()
                .unwrap_or_else(|e| panic!("{grammar}: {e}"));
            assert!(
                syntax.highlights().pattern_count() > 0,
                "{grammar} has highlight patterns"
            );
            if let Some(injections) = syntax.injections() {
                assert!(
                    syntax.injection_captures().content.is_some(),
                    "{grammar}: injections capture @injection.content"
                );
                assert!(injections.pattern_count() > 0);
            }
        }
    }

    #[test]
    fn names_round_trip() {
        for &grammar in Grammar::ALL {
            assert_eq!(Grammar::from_name(grammar.name()), Some(grammar));
            assert_eq!(grammar.to_string(), grammar.name());
            assert!(grammar.feature().starts_with("lang-"));
        }
    }

    #[test]
    fn the_cache_is_indexed_by_grammar_order() {
        for (index, &grammar) in Grammar::ALL.iter().enumerate() {
            assert_eq!(grammar as usize, index);
        }
    }
}
