//! The help pages and their tags (`:help`, plan M2.2, design §6.8).
//!
//! The pages are the Markdown files in `runtime/doc/`, compiled into guru with
//! `include_str!` and rendered as [`page`] describes. Every tag names one place on one page;
//! `:help {topic}` goes to the tag that matches `topic` best, ranked as Vim ranks help tags.

pub mod page;

use std::collections::BTreeMap;

use contracts::*;

pub use page::{HelpLink, HelpPage, HelpTag};

/// The help pages: their file names and Markdown sources. The first is the one `:help`
/// opens without a topic.
const PAGES: &[(&str, &str)] = &[
    ("help.md", include_str!("../../../runtime/doc/help.md")),
    (
        "starting.md",
        include_str!("../../../runtime/doc/starting.md"),
    ),
    (
        "editing.md",
        include_str!("../../../runtime/doc/editing.md"),
    ),
    (
        "recovery.md",
        include_str!("../../../runtime/doc/recovery.md"),
    ),
    ("motion.md", include_str!("../../../runtime/doc/motion.md")),
    ("change.md", include_str!("../../../runtime/doc/change.md")),
    ("insert.md", include_str!("../../../runtime/doc/insert.md")),
    ("visual.md", include_str!("../../../runtime/doc/visual.md")),
    ("undo.md", include_str!("../../../runtime/doc/undo.md")),
    (
        "cmdline.md",
        include_str!("../../../runtime/doc/cmdline.md"),
    ),
    (
        "pattern.md",
        include_str!("../../../runtime/doc/pattern.md"),
    ),
    (
        "windows.md",
        include_str!("../../../runtime/doc/windows.md"),
    ),
    ("map.md", include_str!("../../../runtime/doc/map.md")),
    ("syntax.md", include_str!("../../../runtime/doc/syntax.md")),
    ("browse.md", include_str!("../../../runtime/doc/browse.md")),
    (
        "quickfix.md",
        include_str!("../../../runtime/doc/quickfix.md"),
    ),
    ("lsp.md", include_str!("../../../runtime/doc/lsp.md")),
    ("diff.md", include_str!("../../../runtime/doc/diff.md")),
    ("git.md", include_str!("../../../runtime/doc/git.md")),
    ("remote.md", include_str!("../../../runtime/doc/remote.md")),
    ("agent.md", include_str!("../../../runtime/doc/agent.md")),
    (
        "options.md",
        include_str!("../../../runtime/doc/options.md"),
    ),
    (
        "various.md",
        include_str!("../../../runtime/doc/various.md"),
    ),
    (
        "differences.md",
        include_str!("../../../runtime/doc/differences.md"),
    ),
];

/// The tag `:help` goes to without a topic.
pub const MAIN_TAG: &str = "help";

/// Where a tag is: a page and the position of its `*name*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TagTarget {
    /// The index of the page in [`HelpIndex::pages`].
    pub page: usize,
    /// The line, counted from 0.
    pub line: usize,
    /// The byte column of the tag's leading `*`.
    pub col: usize,
}

/// The rendered help pages and the tags they define.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpIndex {
    pages: Vec<HelpPage>,
    tags: BTreeMap<String, TagTarget>,
}

impl Default for HelpIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl HelpIndex {
    /// Renders guru's help pages and indexes their tags. Where two pages define a tag, the
    /// first wins (a test keeps tags unique).
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::help::HelpIndex;
    ///
    /// let help = HelpIndex::new();
    /// assert_eq!(help.search(":subst").first().map(String::as_str), Some(":substitute"));
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self::from_pages(
            PAGES
                .iter()
                .map(|(name, source)| HelpPage::render(name, source)),
        )
    }

    /// Indexes the tags of `pages`.
    fn from_pages(pages: impl IntoIterator<Item = HelpPage>) -> Self {
        let pages: Vec<HelpPage> = pages.into_iter().collect();
        let mut tags = BTreeMap::new();
        for (index, page) in pages.iter().enumerate() {
            for tag in page.tags() {
                tags.entry(tag.name().to_string()).or_insert(TagTarget {
                    page: index,
                    line: tag.line(),
                    col: tag.col(),
                });
            }
        }
        Self { pages, tags }
    }

    /// Returns the pages.
    #[must_use]
    pub fn pages(&self) -> &[HelpPage] {
        &self.pages
    }

    /// Returns the page at `index`.
    #[must_use]
    pub fn page(&self, index: usize) -> Option<&HelpPage> {
        self.pages.get(index)
    }

    /// Returns the names of all tags, sorted.
    pub fn tag_names(&self) -> impl Iterator<Item = &str> {
        self.tags.keys().map(String::as_str)
    }

    /// Returns where the tag named exactly `name` is (Vim's `:tag` in a help buffer).
    #[must_use]
    #[ensures(ret.is_none_or(|t| t.page < self.pages.len()), "a tag is on a page")]
    pub fn tag(&self, name: &str) -> Option<TagTarget> {
        self.tags.get(name).copied()
    }

    /// Returns the tags that match `topic`, best first (Vim's `find_help_tags()`): those
    /// that contain it, ranked by Vim's `help_heuristic()`, which prefers fewer letters, a
    /// match at the start, and matching case. `^x` in `topic` stands for `CTRL-X`, and
    /// backticks around it are ignored. An empty topic matches nothing.
    #[must_use]
    pub fn search(&self, topic: &str) -> Vec<String> {
        let topic = normalize_topic(topic);
        if topic.is_empty() {
            return Vec::new();
        }
        let lower = topic.to_ascii_lowercase();
        let mut found: Vec<(usize, &str)> = self
            .tags
            .keys()
            .filter_map(|tag| {
                if let Some(offset) = tag.find(&topic) {
                    return Some((heuristic(tag, offset, false), tag.as_str()));
                }
                let offset = tag.to_ascii_lowercase().find(&lower)?;
                Some((heuristic(tag, offset, true), tag.as_str()))
            })
            .collect();
        found.sort_unstable();
        found.into_iter().map(|(_, tag)| tag.to_string()).collect()
    }
}

/// Prepares a typed topic for matching, as Vim's `find_help_tags()` does for the parts that
/// apply to literal tags: surrounding backticks go, an option name ends at its closing
/// quote, and `^x` becomes `CTRL-X`, with `_` between it and what comes before or after
/// (`i^r` is `i_CTRL-R`).
fn normalize_topic(topic: &str) -> String {
    let topic = topic.trim();
    let topic = topic
        .strip_prefix('`')
        .and_then(|t| t.strip_suffix('`'))
        .unwrap_or(topic);
    let topic = match topic.strip_prefix('\'') {
        Some(rest) => match rest.find('\'') {
            Some(end) => topic.get(..end + 2).unwrap_or(topic),
            None => topic,
        },
        None => topic,
    };
    let mut out = String::new();
    let mut chars = topic.chars().peekable();
    while let Some(c) = chars.next() {
        let ctrl = match (c, chars.peek()) {
            ('^', Some(&next)) if next.is_ascii_alphabetic() || "?@[\\]^".contains(next) => {
                Some(next.to_ascii_uppercase())
            }
            _ => None,
        };
        let Some(key) = ctrl else {
            out.push(c);
            continue;
        };
        chars.next();
        if !out.is_empty() && !out.ends_with('_') && !out.ends_with('\\') {
            out.push('_');
        }
        out.push_str("CTRL-");
        out.push(key);
        if chars.peek().is_some_and(|&next| next != '_') {
            out.push('_');
        }
    }
    out
}

/// Vim's `help_heuristic()`: lower is better. Letters weigh most, so short tags come first;
/// a match in the middle of a word goes far down, one further than two characters from the
/// start goes down, and one that needs case to be ignored goes down too.
fn heuristic(tag: &str, offset: usize, wrong_case: bool) -> usize {
    let bytes = tag.as_bytes();
    let letters = bytes.iter().filter(|b| b.is_ascii_alphanumeric()).count();
    let in_word = offset > 0
        && bytes.get(offset).is_some_and(u8::is_ascii_alphanumeric)
        && bytes.get(offset - 1).is_some_and(u8::is_ascii_alphanumeric);
    let mut penalty = if in_word {
        offset + 10_000
    } else if offset > 2 {
        offset * 200
    } else {
        offset
    };
    if wrong_case {
        penalty += 5_000;
    }
    if bytes.first() == Some(&b'+') && bytes.len() > 1 {
        penalty += 100;
    }
    100 * letters + tag.len() + penalty
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::core::ex::commands::commands;
    use crate::core::options::{OptionId, OptionKind, OptionScope};

    fn index(sources: &[&str]) -> HelpIndex {
        HelpIndex::from_pages(
            sources
                .iter()
                .enumerate()
                .map(|(i, s)| HelpPage::render(&format!("p{i}.md"), s)),
        )
    }

    #[test]
    fn search_ranks_tags_as_vim_does() {
        let help = index(&["{#:s} {#:substitute} {#s} {#:set} {#'shiftwidth'} {#gs} {#S}"]);
        assert_eq!(help.search(":s"), [":s", ":set", ":substitute"]);
        assert_eq!(help.search("s").first().map(String::as_str), Some("s"));
        assert_eq!(help.search("S").first().map(String::as_str), Some("S"));
        assert_eq!(help.search("subst"), [":substitute"]);
        assert_eq!(help.search("'shift"), ["'shiftwidth'"]);
        assert!(help.search("nothing").is_empty());
        assert!(help.search("").is_empty());
    }

    #[test]
    fn a_match_that_needs_case_ignored_comes_after() {
        let help = index(&["{#CTRL-R} {#ctrl-r-long} {#i_CTRL-R}"]);
        assert_eq!(help.search("ctrl-r"), ["ctrl-r-long", "CTRL-R", "i_CTRL-R"]);
    }

    #[test]
    fn caret_notation_means_ctrl() {
        assert_eq!(normalize_topic("^w"), "CTRL-W");
        assert_eq!(normalize_topic("i^r"), "i_CTRL-R");
        assert_eq!(normalize_topic("^w^v"), "CTRL-W_CTRL-V");
        assert_eq!(normalize_topic("i_^r"), "i_CTRL-R");
        assert_eq!(normalize_topic("^"), "^");
        assert_eq!(normalize_topic("`:s`"), ":s");
        assert_eq!(normalize_topic("'wrap'."), "'wrap'");
    }

    #[test]
    fn exact_tags_are_found() {
        let help = index(&["a\n{#x}", "{#y}"]);
        assert_eq!(
            help.tag("x"),
            Some(TagTarget {
                page: 0,
                line: 1,
                col: TAG_COL_ONE
            })
        );
        assert_eq!(help.tag("y").map(|t| t.page), Some(1));
        assert_eq!(help.tag("z"), None);
    }

    const TAG_COL_ONE: usize = page::TAG_COLUMN - 3;

    // ---------------------------------------------------------------------------------------
    // The pages themselves.
    // ---------------------------------------------------------------------------------------

    #[test]
    fn tags_are_unique_across_pages() {
        let mut seen = BTreeSet::new();
        let mut dups = Vec::new();
        for (name, source) in PAGES {
            for tag in HelpPage::render(name, source).tags() {
                if !seen.insert(tag.name().to_string()) {
                    dups.push(format!("{name}: {}", tag.name()));
                }
            }
        }
        assert!(dups.is_empty(), "tags defined twice: {dups:?}");
    }

    #[test]
    fn every_link_goes_to_a_tag() {
        let help = HelpIndex::new();
        let broken: Vec<String> = help
            .pages()
            .iter()
            .flat_map(|p| {
                p.links()
                    .iter()
                    .filter(|l| help.tag(l.target()).is_none())
                    .map(|l| format!("{}:{}: {}", p.name(), l.line() + 1, l.target()))
            })
            .collect();
        assert!(broken.is_empty(), "links to no tag: {broken:?}");
    }

    #[test]
    fn the_main_tag_starts_the_first_page() {
        let help = HelpIndex::new();
        assert_eq!(help.tag(MAIN_TAG).map(|t| (t.page, t.line)), Some((0, 0)));
    }

    #[test]
    fn every_ex_command_has_a_help_tag() {
        let help = HelpIndex::new();
        let missing: Vec<String> = commands()
            .iter()
            .filter(|spec| !spec.id().is_test_hook())
            .flat_map(|spec| {
                let full = format!(":{}", spec.name());
                let short = format!(":{}", spec.abbreviation());
                [full, short]
            })
            .filter(|tag| help.tag(tag).is_none())
            .collect();
        assert!(missing.is_empty(), "ex commands without help: {missing:?}");
    }

    #[test]
    fn every_named_action_is_documented() {
        // Plan M9.3: the actions a mapping of the configuration can name.
        let help = HelpIndex::new();
        let text: String = help
            .pages()
            .iter()
            .flat_map(|p| p.lines())
            .collect::<Vec<_>>()
            .join("\n");
        let missing: Vec<&str> = crate::core::keymap::NamedAction::ALL
            .iter()
            .map(|a| a.name())
            .filter(|name| !text.contains(&format!("`{name}`")))
            .collect();
        assert!(
            missing.is_empty(),
            "named actions without help: {missing:?}"
        );
    }

    #[test]
    fn every_option_has_a_help_tag_and_its_summary_matches_the_registry() {
        let help = HelpIndex::new();
        let mut problems = Vec::new();
        for id in OptionId::ALL {
            let def = id.def();
            let mut names = vec![def.name()];
            names.extend(def.short_name());
            for name in names {
                if help.tag(&format!("'{name}'")).is_none() {
                    problems.push(format!("no tag '{name}'"));
                }
            }
            let Some(target) = help.tag(&format!("'{}'", def.name())) else {
                continue;
            };
            let summary = option_summary(*id);
            let found = help
                .page(target.page)
                .and_then(|p| p.lines().nth(target.line + 1))
                .unwrap_or_default();
            if found != summary {
                problems.push(format!(
                    "'{}': expected {summary:?}, found {found:?}",
                    def.name()
                ));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    /// The line under an option's heading in `options.md`: its type, default, and scope.
    fn option_summary(id: OptionId) -> String {
        let def = id.def();
        let kind = match def.kind() {
            OptionKind::Bool => "boolean",
            OptionKind::Number => "number",
            OptionKind::String => "string",
            OptionKind::StringList => "string list",
            OptionKind::FlagList => "flag list",
        };
        let default = def.default_value().to_string();
        let default = match def.kind() {
            OptionKind::Bool => default,
            _ if default.is_empty() => "empty".to_string(),
            _ => format!("`{default}`"),
        };
        let scope = match def.scope() {
            OptionScope::Global => "global",
            OptionScope::Window => "local to window",
            OptionScope::Buffer => "local to buffer",
            OptionScope::GlobalBuffer => "global or local to buffer",
            OptionScope::GlobalWindow => "global or local to window",
        };
        format!("{kind} (default {default}), {scope}")
    }
}
