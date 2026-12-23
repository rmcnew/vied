//! The language registry and file-type detection (design §9.1, plan M3.1).
//!
//! Each language has a name, which is its `filetype`, the names and patterns of its files,
//! the interpreters of its scripts, a grammar, comment tokens, and indentation defaults.
//! The built-in definitions use Vim's file-type names; configuration (`[languages.<name>]`)
//! changes them or adds languages.
//!
//! Detection tries, in order (design §9.1): the patterns, names, and extensions that the
//! configuration gives; the built-in file names and patterns; the built-in extensions; the
//! interpreter on a `#!` first line; and otherwise none, which is plain text. `:set filetype=`
//! overrides all of them. Backup suffixes such as `~` and `.orig` are ignored, as Vim's
//! `filetype.vim` ignores them.

use std::collections::BTreeMap;
use std::fmt;

use super::Grammar;
use super::glob::glob_matches;

/// Which injected languages a language's injection query may start (plan M3.3).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Injections {
    /// None.
    #[default]
    None,
    /// The languages named, by name or alias.
    Only(Vec<String>),
    /// Any language vied has a grammar for (Markdown code fences).
    Any,
}

/// Indentation defaults that a language sets in its buffers (`:help ftplugin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Indentation {
    /// `shiftwidth`.
    pub shiftwidth: Option<i64>,
    /// `tabstop`.
    pub tabstop: Option<i64>,
    /// `softtabstop`.
    pub softtabstop: Option<i64>,
    /// `expandtab`.
    pub expandtab: Option<bool>,
    /// `textwidth`.
    pub textwidth: Option<i64>,
}

impl Indentation {
    /// Takes each value that `other` sets.
    fn merge(&mut self, other: &Indentation) {
        self.shiftwidth = other.shiftwidth.or(self.shiftwidth);
        self.tabstop = other.tabstop.or(self.tabstop);
        self.softtabstop = other.softtabstop.or(self.softtabstop);
        self.expandtab = other.expandtab.or(self.expandtab);
        self.textwidth = other.textwidth.or(self.textwidth);
    }
}

/// A language definition.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LanguageDef {
    name: String,
    aliases: Vec<String>,
    grammar: Option<Grammar>,
    file_names: Vec<String>,
    patterns: Vec<String>,
    extensions: Vec<String>,
    shebangs: Vec<String>,
    line_comment: Option<String>,
    block_comment: Option<(String, String)>,
    indentation: Indentation,
    injections: Injections,
}

impl LanguageDef {
    /// The language's name, which is the `filetype` of its buffers.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Other names the language goes by, in `:set filetype=` and Markdown code fences.
    #[must_use]
    pub fn aliases(&self) -> &[String] {
        &self.aliases
    }

    /// The grammar that parses the language, if it has one.
    #[must_use]
    pub fn grammar(&self) -> Option<Grammar> {
        self.grammar
    }

    /// The token that starts a line comment (`//`).
    #[must_use]
    pub fn line_comment(&self) -> Option<&str> {
        self.line_comment.as_deref()
    }

    /// The tokens around a block comment (`/*`, `*/`).
    #[must_use]
    pub fn block_comment(&self) -> Option<(&str, &str)> {
        self.block_comment
            .as_ref()
            .map(|(start, end)| (start.as_str(), end.as_str()))
    }

    /// The value of `commentstring` the language sets: its line comment, else its block
    /// comment, around `%s`.
    #[must_use]
    pub fn commentstring(&self) -> Option<String> {
        if let Some(token) = &self.line_comment {
            return Some(format!("{token} %s"));
        }
        self.block_comment
            .as_ref()
            .map(|(start, end)| format!("{start} %s {end}"))
    }

    /// The indentation defaults.
    #[must_use]
    pub fn indentation(&self) -> Indentation {
        self.indentation
    }

    /// Which injected languages the language's injection query may start.
    #[must_use]
    pub fn injections(&self) -> &Injections {
        &self.injections
    }

    /// The names of the language's files.
    #[must_use]
    pub fn file_names(&self) -> &[String] {
        &self.file_names
    }

    /// The glob patterns of the language's files.
    #[must_use]
    pub fn patterns(&self) -> &[String] {
        &self.patterns
    }

    /// The extensions of the language's files, without the dot.
    #[must_use]
    pub fn extensions(&self) -> &[String] {
        &self.extensions
    }

    /// The interpreters named on the `#!` line of the language's scripts.
    #[must_use]
    pub fn shebangs(&self) -> &[String] {
        &self.shebangs
    }

    fn knows(&self, name: &str) -> bool {
        self.name == name || self.aliases.iter().any(|a| a == name)
    }
}

/// A language as configuration gives it (`[languages.<name>]`): every field is optional, and
/// for a built-in language changes only what it sets.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LanguageConfig {
    /// The language's name, or an alias of a built-in language.
    pub name: String,
    /// The grammar that parses it.
    pub grammar: Option<Grammar>,
    /// File names, checked before every built-in rule.
    pub file_names: Vec<String>,
    /// Glob patterns, checked before every built-in rule.
    pub patterns: Vec<String>,
    /// Extensions without the dot, checked before every built-in rule.
    pub extensions: Vec<String>,
    /// Interpreters on the `#!` line, checked before the built-in ones.
    pub shebangs: Vec<String>,
    /// The line comment token.
    pub line_comment: Option<String>,
    /// The block comment tokens.
    pub block_comment: Option<(String, String)>,
    /// Indentation defaults.
    pub indentation: Indentation,
    /// Which languages its injection query may start.
    pub injections: Option<Injections>,
    /// The language servers its files use, in order (`language_servers`); `[]` for none.
    pub language_servers: Option<Vec<String>>,
    /// Whether its buffers are formatted before they are written (`format_on_save`).
    pub format_on_save: Option<bool>,
}

/// The rule that detected a file's language, from the strongest to the weakest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DetectionRule {
    /// A file name, pattern, or extension from the configuration.
    Configured,
    /// A built-in file name or pattern.
    FileName,
    /// A built-in extension.
    Extension,
    /// The interpreter on the `#!` first line.
    Shebang,
}

impl fmt::Display for DetectionRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DetectionRule::Configured => "configured pattern",
            DetectionRule::FileName => "file name",
            DetectionRule::Extension => "extension",
            DetectionRule::Shebang => "#! line",
        })
    }
}

/// The languages vied knows: the built-in ones, changed and extended by configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Languages {
    /// By name.
    languages: BTreeMap<String, LanguageDef>,
    /// The configured languages' detection rules, in configuration order:
    /// (language, file names, patterns, extensions, interpreters).
    configured: Vec<ConfiguredRules>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConfiguredRules {
    language: String,
    file_names: Vec<String>,
    patterns: Vec<String>,
    extensions: Vec<String>,
    shebangs: Vec<String>,
}

impl Default for Languages {
    fn default() -> Self {
        Self::new(&[])
    }
}

/// Suffixes of backup and package-manager copies, which detection looks past (Vim's
/// `filetype.vim`).
const BACKUP_SUFFIXES: &[&str] = &[
    "~",
    ".bak",
    ".orig",
    ".old",
    ".new",
    ".rpmsave",
    ".rpmnew",
    ".dpkg-dist",
    ".dpkg-old",
    ".dpkg-new",
    ".dpkg-bak",
];

impl Languages {
    /// The built-in languages, changed and extended by `config` (in configuration order).
    #[must_use]
    pub fn new(config: &[LanguageConfig]) -> Self {
        let mut languages: BTreeMap<String, LanguageDef> = built_in()
            .into_iter()
            .map(|def| (def.name.clone(), def))
            .collect();
        let mut configured = Vec::with_capacity(config.len());
        for entry in config {
            // A configured alias of a built-in language changes that language.
            let name = languages
                .values()
                .find(|def| def.knows(&entry.name))
                .map_or_else(|| entry.name.clone(), |def| def.name.clone());
            let def = languages
                .entry(name.clone())
                .or_insert_with(|| LanguageDef {
                    name: name.clone(),
                    ..LanguageDef::default()
                });
            if entry.grammar.is_some() {
                def.grammar = entry.grammar;
            }
            if entry.line_comment.is_some() {
                def.line_comment.clone_from(&entry.line_comment);
            }
            if entry.block_comment.is_some() {
                def.block_comment.clone_from(&entry.block_comment);
            }
            def.indentation.merge(&entry.indentation);
            if let Some(injections) = &entry.injections {
                def.injections = injections.clone();
            }
            configured.push(ConfiguredRules {
                language: name,
                file_names: entry.file_names.clone(),
                patterns: entry.patterns.clone(),
                extensions: entry.extensions.clone(),
                shebangs: entry.shebangs.clone(),
            });
        }
        Self {
            languages,
            configured,
        }
    }

    /// Finds a language by its name or an alias.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&LanguageDef> {
        self.languages
            .get(name)
            .or_else(|| self.languages.values().find(|def| def.knows(name)))
    }

    /// Every language, by name.
    pub fn iter(&self) -> impl Iterator<Item = &LanguageDef> {
        self.languages.values()
    }

    /// Detects the language of the file at `path` whose first line is `first_line`.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::syntax::Languages;
    ///
    /// let languages = Languages::default();
    /// let detect = |path, first| languages.detect(path, first).map(|l| l.name().to_string());
    /// assert_eq!(detect("/src/main.rs", None).as_deref(), Some("rust"));
    /// assert_eq!(detect("/bin/tool", Some("#!/usr/bin/env python3")).as_deref(), Some("python"));
    /// assert_eq!(detect("/notes.txt", None), None);
    /// ```
    #[must_use]
    pub fn detect(&self, path: &str, first_line: Option<&str>) -> Option<&LanguageDef> {
        self.detect_with_rule(path, first_line).map(|(def, _)| def)
    }

    /// Detects a file's language as [`Languages::detect`] does, and returns the rule that
    /// found it.
    #[must_use]
    pub fn detect_with_rule(
        &self,
        path: &str,
        first_line: Option<&str>,
    ) -> Option<(&LanguageDef, DetectionRule)> {
        let path = strip_backup_suffix(path);
        let name = path.rsplit('/').next().unwrap_or(path);
        let extension = extension_of(name);
        let found = |language: &str, rule| self.languages.get(language).map(|def| (def, rule));

        for rules in &self.configured {
            let hit = rules.file_names.iter().any(|n| n == name)
                || rules.patterns.iter().any(|p| glob_matches(p, path))
                || extension.is_some_and(|e| rules.extensions.iter().any(|x| x == e));
            if hit {
                return found(&rules.language, DetectionRule::Configured);
            }
        }
        if let Some(def) = self.languages.values().find(|def| {
            def.file_names.iter().any(|n| n == name)
                || def.patterns.iter().any(|p| glob_matches(p, path))
        }) {
            return Some((def, DetectionRule::FileName));
        }
        if let Some(extension) = extension
            && let Some(def) = self
                .languages
                .values()
                .find(|def| def.extensions.iter().any(|x| x == extension))
        {
            return Some((def, DetectionRule::Extension));
        }
        let interpreter = first_line.and_then(shebang_interpreter)?;
        let candidates = interpreter_candidates(interpreter);
        for candidate in &candidates {
            if let Some(rules) = self
                .configured
                .iter()
                .find(|rules| rules.shebangs.iter().any(|s| s == candidate))
            {
                return found(&rules.language, DetectionRule::Shebang);
            }
        }
        for candidate in &candidates {
            if let Some(def) = self
                .languages
                .values()
                .find(|def| def.shebangs.iter().any(|s| s == candidate))
            {
                return Some((def, DetectionRule::Shebang));
            }
        }
        None
    }

    /// The grammar for a language that an injection names (a Markdown code fence's info
    /// string, or `#set! injection.language`): a language name or alias, or an extension.
    #[must_use]
    pub fn injected_grammar(&self, name: &str) -> Option<Grammar> {
        let name = name.trim();
        if let Some(grammar) = Grammar::from_name(name).filter(|g| g.is_built_in()) {
            return Some(grammar);
        }
        let lower = name.to_ascii_lowercase();
        self.get(&lower)
            .or_else(|| {
                self.languages
                    .values()
                    .find(|def| def.extensions.contains(&lower))
            })
            .and_then(LanguageDef::grammar)
    }

    /// Which languages a layer in `grammar` may inject when it is not the buffer's own
    /// language: those of the built-in language the grammar was made for (`javascript` for
    /// the JavaScript grammar, never `javascriptreact`), as the configuration changed it.
    /// A grammar no built-in language uses takes the rules of the first language that uses
    /// it.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::syntax::{Grammar, Injections, LanguageConfig, Languages};
    ///
    /// // A language of the user's that uses the HTML grammar changes nothing for HTML.
    /// let languages = Languages::new(&[LanguageConfig {
    ///     name: "astro".to_string(),
    ///     grammar: Some(Grammar::Html),
    ///     ..LanguageConfig::default()
    /// }]);
    /// assert_eq!(languages.grammar_injections(Grammar::Html), languages.get("html").map_or(Injections::None, |l| l.injections().clone()));
    /// ```
    #[must_use]
    pub fn grammar_injections(&self, grammar: Grammar) -> Injections {
        let own = BUILT_IN
            .iter()
            .find(|b| b.grammar == Some(grammar))
            .and_then(|b| self.languages.get(b.name));
        own.or_else(|| {
            self.languages
                .values()
                .find(|def| def.grammar == Some(grammar))
        })
        .map(|def| def.injections.clone())
        .unwrap_or_default()
    }
}

/// The path without a backup suffix, unless nothing would be left.
fn strip_backup_suffix(path: &str) -> &str {
    for suffix in BACKUP_SUFFIXES {
        if let Some(rest) = path.strip_suffix(suffix)
            && !rest.is_empty()
            && !rest.ends_with('/')
        {
            return rest;
        }
    }
    path
}

/// The extension of a file name: what follows its last dot, unless the dot starts the name
/// (`.bashrc` has none).
fn extension_of(name: &str) -> Option<&str> {
    let (stem, extension) = name.rsplit_once('.')?;
    (!stem.is_empty() && !extension.is_empty()).then_some(extension)
}

/// The interpreter a `#!` line names: `#!/bin/sh` gives `sh`, `#!/usr/bin/env -S python3 -u`
/// gives `python3`.
fn shebang_interpreter(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("#!")?;
    let mut words = rest.split_whitespace();
    let program = words.next()?;
    let program = program.rsplit('/').next().unwrap_or(program);
    if program != "env" {
        return Some(program);
    }
    // `env` takes options and variable assignments before the program.
    words
        .find(|w| !w.starts_with('-') && !w.contains('='))
        .map(|w| w.rsplit('/').next().unwrap_or(w))
}

/// The names to look an interpreter up by: itself, then without a version (`python3.12`,
/// `python3`, `python`).
fn interpreter_candidates(interpreter: &str) -> Vec<String> {
    let mut candidates = vec![interpreter.to_string()];
    let without_version = interpreter.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if let Some(major) = interpreter
        .strip_prefix(without_version)
        .and_then(|v| v.split('.').next())
        .filter(|m| !m.is_empty())
    {
        candidates.push(format!("{without_version}{major}"));
    }
    if !without_version.is_empty() {
        candidates.push(without_version.to_string());
    }
    candidates.dedup();
    candidates
}

/// One built-in language, as data.
struct BuiltIn {
    name: &'static str,
    aliases: &'static [&'static str],
    grammar: Option<Grammar>,
    file_names: &'static [&'static str],
    patterns: &'static [&'static str],
    extensions: &'static [&'static str],
    shebangs: &'static [&'static str],
    line_comment: Option<&'static str>,
    block_comment: Option<(&'static str, &'static str)>,
    indentation: Indentation,
    injections: &'static [&'static str],
}

const NONE: BuiltIn = BuiltIn {
    name: "",
    aliases: &[],
    grammar: None,
    file_names: &[],
    patterns: &[],
    extensions: &[],
    shebangs: &[],
    line_comment: None,
    block_comment: None,
    indentation: Indentation {
        shiftwidth: None,
        tabstop: None,
        softtabstop: None,
        expandtab: None,
        textwidth: None,
    },
    injections: &[],
};

/// `expandtab` with `shiftwidth` and `softtabstop` both `width`.
const fn spaces(width: i64) -> Indentation {
    Indentation {
        shiftwidth: Some(width),
        tabstop: None,
        softtabstop: Some(width),
        expandtab: Some(true),
        textwidth: None,
    }
}

/// The built-in languages, named as Vim names their file types. Indentation defaults are
/// those of Vim's file-type plugins with their recommended styles.
const BUILT_IN: &[BuiltIn] = &[
    BuiltIn {
        name: "c",
        grammar: Some(Grammar::C),
        extensions: &["c", "h"],
        line_comment: Some("//"),
        block_comment: Some(("/*", "*/")),
        ..NONE
    },
    BuiltIn {
        name: "cpp",
        aliases: &["c++", "cxx"],
        grammar: Some(Grammar::Cpp),
        extensions: &[
            "cpp", "cc", "cxx", "c++", "hpp", "hh", "hxx", "h++", "ipp", "tcc", "inl", "C", "H",
        ],
        line_comment: Some("//"),
        block_comment: Some(("/*", "*/")),
        ..NONE
    },
    BuiltIn {
        name: "css",
        grammar: Some(Grammar::Css),
        extensions: &["css"],
        block_comment: Some(("/*", "*/")),
        ..NONE
    },
    BuiltIn {
        name: "diff",
        aliases: &["patch"],
        grammar: Some(Grammar::Diff),
        extensions: &["diff", "patch", "rej"],
        ..NONE
    },
    BuiltIn {
        name: "dockerfile",
        aliases: &["containerfile", "docker"],
        grammar: Some(Grammar::Containerfile),
        file_names: &["Dockerfile", "Containerfile", "dockerfile", "containerfile"],
        patterns: &[
            "Dockerfile.*",
            "Containerfile.*",
            "*.Dockerfile",
            "*.Containerfile",
        ],
        extensions: &["dockerfile", "containerfile"],
        line_comment: Some("#"),
        ..NONE
    },
    BuiltIn {
        name: "gitcommit",
        grammar: Some(Grammar::GitCommit),
        file_names: &["COMMIT_EDITMSG", "MERGE_MSG", "SQUASH_MSG", "TAG_EDITMSG"],
        line_comment: Some("#"),
        indentation: Indentation {
            textwidth: Some(72),
            ..NONE.indentation
        },
        injections: &["diff"],
        ..NONE
    },
    BuiltIn {
        name: "go",
        aliases: &["golang"],
        grammar: Some(Grammar::Go),
        extensions: &["go"],
        line_comment: Some("//"),
        block_comment: Some(("/*", "*/")),
        indentation: Indentation {
            expandtab: Some(false),
            ..NONE.indentation
        },
        ..NONE
    },
    BuiltIn {
        name: "html",
        aliases: &["htm", "xhtml"],
        grammar: Some(Grammar::Html),
        extensions: &["html", "htm", "xhtml", "shtml"],
        block_comment: Some(("<!--", "-->")),
        injections: &["javascript", "css"],
        ..NONE
    },
    BuiltIn {
        name: "java",
        grammar: Some(Grammar::Java),
        extensions: &["java"],
        line_comment: Some("//"),
        block_comment: Some(("/*", "*/")),
        ..NONE
    },
    BuiltIn {
        name: "javascript",
        aliases: &["js", "node", "mjs", "cjs"],
        grammar: Some(Grammar::JavaScript),
        extensions: &["js", "mjs", "cjs"],
        shebangs: &["node", "nodejs", "bun", "deno"],
        line_comment: Some("//"),
        block_comment: Some(("/*", "*/")),
        ..NONE
    },
    BuiltIn {
        name: "javascriptreact",
        aliases: &["jsx"],
        grammar: Some(Grammar::JavaScript),
        extensions: &["jsx"],
        line_comment: Some("//"),
        block_comment: Some(("/*", "*/")),
        ..NONE
    },
    BuiltIn {
        name: "json",
        aliases: &["jsonc"],
        grammar: Some(Grammar::Json),
        file_names: &["flake.lock", ".babelrc", ".jshintrc"],
        extensions: &["json", "jsonc", "geojson", "webmanifest", "jsonl"],
        ..NONE
    },
    BuiltIn {
        name: "lua",
        grammar: Some(Grammar::Lua),
        extensions: &["lua"],
        shebangs: &["lua", "luajit"],
        line_comment: Some("--"),
        ..NONE
    },
    BuiltIn {
        name: "make",
        aliases: &["makefile", "mk"],
        grammar: Some(Grammar::Make),
        file_names: &["Makefile", "makefile", "GNUmakefile"],
        patterns: &["Makefile.*", "makefile.*", "*.mk.*"],
        extensions: &["mk", "mak", "make"],
        shebangs: &["make"],
        line_comment: Some("#"),
        indentation: Indentation {
            expandtab: Some(false),
            ..NONE.indentation
        },
        ..NONE
    },
    BuiltIn {
        name: "markdown",
        aliases: &["md"],
        grammar: Some(Grammar::Markdown),
        extensions: &["md", "markdown", "mkd", "mkdn", "mdwn", "mdown"],
        block_comment: Some(("<!--", "-->")),
        indentation: spaces(4),
        injections: &["*"],
        ..NONE
    },
    BuiltIn {
        name: "markdown_inline",
        grammar: Some(Grammar::MarkdownInline),
        injections: &["html"],
        ..NONE
    },
    BuiltIn {
        name: "python",
        aliases: &["py", "python3"],
        grammar: Some(Grammar::Python),
        file_names: &["SConstruct", "SConscript", "wscript"],
        extensions: &["py", "pyi", "pyw"],
        shebangs: &["python", "python2", "python3", "pypy", "pypy3"],
        line_comment: Some("#"),
        indentation: Indentation {
            tabstop: Some(8),
            ..spaces(4)
        },
        ..NONE
    },
    BuiltIn {
        name: "rust",
        aliases: &["rs"],
        grammar: Some(Grammar::Rust),
        extensions: &["rs"],
        line_comment: Some("//"),
        block_comment: Some(("/*", "*/")),
        indentation: spaces(4),
        ..NONE
    },
    BuiltIn {
        name: "sh",
        aliases: &["bash", "shell", "zsh", "ksh"],
        grammar: Some(Grammar::Bash),
        file_names: &[
            ".bashrc",
            ".bash_profile",
            ".bash_login",
            ".bash_logout",
            ".bash_aliases",
            ".profile",
            ".envrc",
            "PKGBUILD",
            "APKBUILD",
        ],
        patterns: &["*.bashrc", "bashrc", "bash.bashrc"],
        extensions: &["sh", "bash", "ksh", "ebuild", "eclass"],
        shebangs: &["sh", "bash", "dash", "ksh", "mksh", "ash", "zsh"],
        line_comment: Some("#"),
        ..NONE
    },
    BuiltIn {
        name: "toml",
        grammar: Some(Grammar::Toml),
        file_names: &["Cargo.lock", "Pipfile", "poetry.lock", "uv.lock"],
        extensions: &["toml"],
        line_comment: Some("#"),
        ..NONE
    },
    BuiltIn {
        name: "typescript",
        aliases: &["ts", "mts", "cts"],
        grammar: Some(Grammar::TypeScript),
        extensions: &["ts", "mts", "cts"],
        shebangs: &["ts-node", "tsx"],
        line_comment: Some("//"),
        block_comment: Some(("/*", "*/")),
        ..NONE
    },
    BuiltIn {
        name: "typescriptreact",
        aliases: &["tsx"],
        grammar: Some(Grammar::Tsx),
        extensions: &["tsx"],
        line_comment: Some("//"),
        block_comment: Some(("/*", "*/")),
        ..NONE
    },
    BuiltIn {
        name: "yaml",
        aliases: &["yml"],
        grammar: Some(Grammar::Yaml),
        file_names: &[".clang-format", ".clang-tidy", ".clangd"],
        extensions: &["yaml", "yml"],
        line_comment: Some("#"),
        indentation: spaces(2),
        ..NONE
    },
];

fn built_in() -> Vec<LanguageDef> {
    let strings = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect();
    BUILT_IN
        .iter()
        .map(|b| LanguageDef {
            name: b.name.to_string(),
            aliases: strings(b.aliases),
            grammar: b.grammar,
            file_names: strings(b.file_names),
            patterns: strings(b.patterns),
            extensions: strings(b.extensions),
            shebangs: strings(b.shebangs),
            line_comment: b.line_comment.map(str::to_string),
            block_comment: b
                .block_comment
                .map(|(start, end)| (start.to_string(), end.to_string())),
            indentation: b.indentation,
            injections: match b.injections {
                [] => Injections::None,
                ["*"] => Injections::Any,
                names => Injections::Only(strings(names)),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(languages: &Languages, path: &str, first: Option<&str>) -> Option<String> {
        languages
            .detect(path, first)
            .map(|def| def.name().to_string())
    }

    /// Every detection rule of design §9.1, with a case for each built-in language.
    #[test]
    fn the_detection_table() {
        let config = [
            LanguageConfig {
                name: "jinja".to_string(),
                patterns: vec!["*.html.j2".to_string(), "templates/*.html".to_string()],
                extensions: vec!["j2".to_string()],
                ..LanguageConfig::default()
            },
            LanguageConfig {
                name: "rust".to_string(),
                extensions: vec!["ron".to_string()],
                shebangs: vec!["run-cargo-script".to_string()],
                ..LanguageConfig::default()
            },
            LanguageConfig {
                name: "zig".to_string(),
                extensions: vec!["zig".to_string()],
                file_names: vec!["build.zig.zon".to_string()],
                shebangs: vec!["python3".to_string()],
                ..LanguageConfig::default()
            },
        ];
        let languages = Languages::new(&config);
        /// A path, its first line, and the language and rule expected.
        type Case<'a> = (&'a str, Option<&'a str>, Option<(&'a str, DetectionRule)>);
        let table: &[Case<'_>] = &[
            // Configured patterns come first, even over built-in extensions and names.
            (
                "/p/templates/index.html",
                None,
                Some(("jinja", DetectionRule::Configured)),
            ),
            (
                "/p/page.html.j2",
                None,
                Some(("jinja", DetectionRule::Configured)),
            ),
            ("/p/x.j2", None, Some(("jinja", DetectionRule::Configured))),
            (
                "/p/build.zig.zon",
                None,
                Some(("zig", DetectionRule::Configured)),
            ),
            (
                "/p/main.zig",
                None,
                Some(("zig", DetectionRule::Configured)),
            ),
            (
                "/p/data.ron",
                None,
                Some(("rust", DetectionRule::Configured)),
            ),
            // Built-in names and patterns come before extensions.
            ("/p/Makefile", None, Some(("make", DetectionRule::FileName))),
            (
                "/p/GNUmakefile",
                None,
                Some(("make", DetectionRule::FileName)),
            ),
            (
                "/p/Makefile.am",
                None,
                Some(("make", DetectionRule::FileName)),
            ),
            (
                "/p/Dockerfile",
                None,
                Some(("dockerfile", DetectionRule::FileName)),
            ),
            (
                "/p/Containerfile",
                None,
                Some(("dockerfile", DetectionRule::FileName)),
            ),
            (
                "/p/Dockerfile.dev",
                None,
                Some(("dockerfile", DetectionRule::FileName)),
            ),
            (
                "/p/api.Containerfile",
                None,
                Some(("dockerfile", DetectionRule::FileName)),
            ),
            (
                "/p/.git/COMMIT_EDITMSG",
                None,
                Some(("gitcommit", DetectionRule::FileName)),
            ),
            ("/h/.bashrc", None, Some(("sh", DetectionRule::FileName))),
            ("/p/PKGBUILD", None, Some(("sh", DetectionRule::FileName))),
            (
                "/p/Cargo.lock",
                None,
                Some(("toml", DetectionRule::FileName)),
            ),
            (
                "/p/flake.lock",
                None,
                Some(("json", DetectionRule::FileName)),
            ),
            (
                "/p/.clang-format",
                None,
                Some(("yaml", DetectionRule::FileName)),
            ),
            (
                "/p/SConstruct",
                None,
                Some(("python", DetectionRule::FileName)),
            ),
            // Extensions.
            ("/p/main.rs", None, Some(("rust", DetectionRule::Extension))),
            ("/p/a.c", None, Some(("c", DetectionRule::Extension))),
            ("/p/a.h", None, Some(("c", DetectionRule::Extension))),
            ("/p/a.cpp", None, Some(("cpp", DetectionRule::Extension))),
            ("/p/a.hpp", None, Some(("cpp", DetectionRule::Extension))),
            ("/p/a.py", None, Some(("python", DetectionRule::Extension))),
            (
                "/p/a.js",
                None,
                Some(("javascript", DetectionRule::Extension)),
            ),
            (
                "/p/a.mjs",
                None,
                Some(("javascript", DetectionRule::Extension)),
            ),
            (
                "/p/a.jsx",
                None,
                Some(("javascriptreact", DetectionRule::Extension)),
            ),
            (
                "/p/a.ts",
                None,
                Some(("typescript", DetectionRule::Extension)),
            ),
            (
                "/p/a.d.ts",
                None,
                Some(("typescript", DetectionRule::Extension)),
            ),
            (
                "/p/a.tsx",
                None,
                Some(("typescriptreact", DetectionRule::Extension)),
            ),
            ("/p/a.go", None, Some(("go", DetectionRule::Extension))),
            ("/p/A.java", None, Some(("java", DetectionRule::Extension))),
            ("/p/a.sh", None, Some(("sh", DetectionRule::Extension))),
            ("/p/a.json", None, Some(("json", DetectionRule::Extension))),
            ("/p/a.toml", None, Some(("toml", DetectionRule::Extension))),
            ("/p/a.yml", None, Some(("yaml", DetectionRule::Extension))),
            (
                "/p/README.md",
                None,
                Some(("markdown", DetectionRule::Extension)),
            ),
            ("/p/a.html", None, Some(("html", DetectionRule::Extension))),
            ("/p/a.css", None, Some(("css", DetectionRule::Extension))),
            ("/p/a.lua", None, Some(("lua", DetectionRule::Extension))),
            (
                "/p/rules.mk",
                None,
                Some(("make", DetectionRule::Extension)),
            ),
            (
                "/p/fix.patch",
                None,
                Some(("diff", DetectionRule::Extension)),
            ),
            (
                "/p/x.dockerfile",
                None,
                Some(("dockerfile", DetectionRule::Extension)),
            ),
            // Backup suffixes are looked past.
            (
                "/p/main.rs~",
                None,
                Some(("rust", DetectionRule::Extension)),
            ),
            (
                "/p/main.rs.orig",
                None,
                Some(("rust", DetectionRule::Extension)),
            ),
            (
                "/p/Makefile.bak",
                None,
                Some(("make", DetectionRule::FileName)),
            ),
            // The extension wins over the #! line.
            (
                "/p/tool.py",
                Some("#!/bin/sh"),
                Some(("python", DetectionRule::Extension)),
            ),
            // Then the #! line: configured interpreters first.
            (
                "/p/tool",
                Some("#!/usr/bin/env python3"),
                Some(("zig", DetectionRule::Shebang)),
            ),
            (
                "/p/tool",
                Some("#!/usr/bin/python3.12 -u"),
                Some(("zig", DetectionRule::Shebang)),
            ),
            (
                "/p/tool",
                Some("#!/usr/bin/python"),
                Some(("python", DetectionRule::Shebang)),
            ),
            (
                "/p/tool",
                Some("#!/bin/bash -e"),
                Some(("sh", DetectionRule::Shebang)),
            ),
            (
                "/p/tool",
                Some("#! /bin/sh"),
                Some(("sh", DetectionRule::Shebang)),
            ),
            (
                "/p/tool",
                Some("#!/usr/bin/env -S node --no-warnings"),
                Some(("javascript", DetectionRule::Shebang)),
            ),
            (
                "/p/tool",
                Some("#!/usr/bin/env LANG=C lua5.4"),
                Some(("lua", DetectionRule::Shebang)),
            ),
            (
                "/p/tool",
                Some("#!/usr/bin/run-cargo-script"),
                Some(("rust", DetectionRule::Shebang)),
            ),
            // Plain text.
            ("/p/notes.txt", None, None),
            ("/p/tool", Some("echo hi"), None),
            ("/p/tool", Some("#!/usr/bin/perl"), None),
            ("/p/.hidden", None, None),
            ("/p/LICENSE", None, None),
        ];
        for &(path, first, expected) in table {
            let got = languages
                .detect_with_rule(path, first)
                .map(|(def, rule)| (def.name(), rule));
            assert_eq!(got, expected, "{path} {first:?}");
        }
    }

    #[test]
    fn every_built_in_language_with_a_grammar_is_detected_by_some_rule_or_injected() {
        let languages = Languages::default();
        for def in languages.iter() {
            let detected = def.extensions().iter().any(|e| {
                detect(&languages, &format!("/p/x.{e}"), None).as_deref() == Some(def.name())
            }) || def.file_names().iter().any(|n| {
                detect(&languages, &format!("/p/{n}"), None).as_deref() == Some(def.name())
            });
            assert!(
                detected || def.name() == "markdown_inline",
                "{} is never detected",
                def.name()
            );
        }
    }

    #[test]
    fn configuration_changes_a_built_in_language_by_name_or_alias() {
        let config = [
            LanguageConfig {
                name: "py".to_string(),
                indentation: Indentation {
                    shiftwidth: Some(2),
                    ..Indentation::default()
                },
                line_comment: Some("##".to_string()),
                ..LanguageConfig::default()
            },
            LanguageConfig {
                name: "jsonc".to_string(),
                grammar: Some(Grammar::Json),
                ..LanguageConfig::default()
            },
        ];
        let languages = Languages::new(&config);
        let python = languages.get("python").expect("python");
        assert_eq!(python.indentation().shiftwidth, Some(2));
        assert_eq!(python.indentation().expandtab, Some(true));
        assert_eq!(python.commentstring().as_deref(), Some("## %s"));
        // `jsonc` is an alias of `json`, so it changes `json`.
        assert_eq!(languages.get("jsonc").map(LanguageDef::name), Some("json"));
    }

    #[test]
    fn aliases_and_comment_strings() {
        let languages = Languages::default();
        assert_eq!(languages.get("bash").map(LanguageDef::name), Some("sh"));
        assert_eq!(
            languages.get("js").map(LanguageDef::name),
            Some("javascript")
        );
        assert_eq!(
            languages
                .get("c")
                .and_then(LanguageDef::commentstring)
                .as_deref(),
            Some("// %s")
        );
        assert_eq!(
            languages
                .get("css")
                .and_then(LanguageDef::commentstring)
                .as_deref(),
            Some("/* %s */")
        );
        assert_eq!(
            languages.get("json").and_then(LanguageDef::commentstring),
            None
        );
    }

    #[test]
    fn injected_languages_resolve_by_name_alias_or_extension() {
        let languages = Languages::default();
        for (name, expected) in [
            ("rust", Some(Grammar::Rust)),
            ("rs", Some(Grammar::Rust)),
            ("Python", Some(Grammar::Python)),
            ("py", Some(Grammar::Python)),
            ("bash", Some(Grammar::Bash)),
            ("sh", Some(Grammar::Bash)),
            ("tsx", Some(Grammar::Tsx)),
            ("markdown_inline", Some(Grammar::MarkdownInline)),
            ("yml", Some(Grammar::Yaml)),
            ("cobol", None),
            ("", None),
        ] {
            let expected = expected.filter(|g| g.is_built_in());
            assert_eq!(languages.injected_grammar(name), expected, "{name}");
        }
    }

    #[test]
    fn interpreter_versions_are_looked_past() {
        assert_eq!(
            interpreter_candidates("python3.12"),
            ["python3.12", "python3", "python"]
        );
        assert_eq!(interpreter_candidates("lua5.4"), ["lua5.4", "lua5", "lua"]);
        assert_eq!(interpreter_candidates("bash"), ["bash"]);
        assert_eq!(shebang_interpreter("#!/usr/bin/env"), None);
        assert_eq!(shebang_interpreter("#!"), None);
        assert_eq!(shebang_interpreter("no"), None);
    }
}
