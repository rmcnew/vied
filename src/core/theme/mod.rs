//! Themes: styles for highlight groups and syntax captures (design §8.4, plan M3.4).
//!
//! A theme is a TOML file that gives highlight groups their styles. Group names are Vim's
//! (`Normal`, `Comment`, `StatusLine`, `Search`, ...; case does not matter, as in Vim), and
//! tree-sitter capture names start with `@` (`@keyword.function`):
//!
//! ```toml
//! [palette]                 # optional: names for colors
//! fg = "#d4d7dd"
//!
//! [groups]
//! Normal = { fg = "fg", bg = "#1c1e24" }
//! Comment = { fg = "#7a8290", italic = true }
//! "@keyword.function" = { link = "Function" }
//! ```
//!
//! A style has `fg` and `bg` (a palette name, `#rrggbb`, a number from 0 to 255, a Vim color
//! name such as `DarkBlue`, or `NONE`), the attributes `bold`, `italic`, `underline`,
//! `undercurl`, `strikethrough`, `reverse`, and `dim`, or `link` to another group.
//!
//! A capture's style is the theme's style for its longest dotted prefix that has one
//! (`@keyword.function`, then `@keyword`), else the group that vied links the capture to by
//! default (`@keyword` to `Keyword`), as Neovim does. A Vim group without a style of its own
//! takes the one Vim links it to by default (`Conditional` to `Statement`).
//!
//! Colors are downsampled to the terminal's [`ColorDepth`] when a theme is loaded.

pub mod color;
mod layers;
mod parse;

use std::collections::HashMap;
use std::fmt;

pub use color::{Color, ColorDepth};
pub use layers::{HighlightLayer, Layers};

/// Text attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Attributes(u8);

impl Attributes {
    /// Bold.
    pub const BOLD: Attributes = Attributes(1);
    /// Italic.
    pub const ITALIC: Attributes = Attributes(1 << 1);
    /// Underlined (`undercurl` too, which terminals show as an underline).
    pub const UNDERLINE: Attributes = Attributes(1 << 2);
    /// Struck through.
    pub const STRIKETHROUGH: Attributes = Attributes(1 << 3);
    /// Foreground and background swapped.
    pub const REVERSE: Attributes = Attributes(1 << 4);
    /// Dim.
    pub const DIM: Attributes = Attributes(1 << 5);
    /// No attributes.
    pub const NONE: Attributes = Attributes(0);

    /// Returns `true` if every attribute of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Attributes) -> bool {
        self.0 & other.0 == other.0
    }

    /// Returns `true` if no attribute is set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The attributes of both.
    #[must_use]
    pub const fn union(self, other: Attributes) -> Attributes {
        Attributes(self.0 | other.0)
    }
}

/// A style: colors and attributes that a layer of highlighting sets. Unset colors let the
/// layer below show through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Style {
    /// The foreground color.
    pub fg: Option<Color>,
    /// The background color.
    pub bg: Option<Color>,
    /// Attributes added.
    pub attributes: Attributes,
}

impl Style {
    /// No colors and no attributes.
    pub const PLAIN: Style = Style {
        fg: None,
        bg: None,
        attributes: Attributes::NONE,
    };

    /// A style with only a foreground color.
    #[must_use]
    pub const fn fg(color: Color) -> Style {
        Style {
            fg: Some(color),
            bg: None,
            attributes: Attributes::NONE,
        }
    }

    /// This style with `attributes` added.
    #[must_use]
    pub const fn with(self, attributes: Attributes) -> Style {
        Style {
            attributes: self.attributes.union(attributes),
            ..self
        }
    }

    /// This style with `other` on top: `other`'s colors where it sets them, and the
    /// attributes of both (design §8.2: later layers win where they set a property).
    #[must_use]
    pub fn patch(self, other: Style) -> Style {
        Style {
            fg: other.fg.or(self.fg),
            bg: other.bg.or(self.bg),
            attributes: self.attributes.union(other.attributes),
        }
    }

    /// Returns `true` if the style sets nothing.
    #[must_use]
    pub fn is_plain(&self) -> bool {
        *self == Style::PLAIN
    }

    fn downsample(self, depth: ColorDepth) -> Style {
        Style {
            fg: self.fg.map(|c| depth.downsample(c)),
            bg: self.bg.map(|c| depth.downsample(c)),
            attributes: self.attributes,
        }
    }
}

macro_rules! groups {
    ($($id:ident => $name:literal: $doc:literal),* $(,)?) => {
        /// A highlight group that vied's own screen elements use (Vim's names,
        /// `:help highlight-groups`).
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Group {
            $(#[doc = $doc] $id,)*
        }

        impl Group {
            /// Every group.
            pub const ALL: &'static [Group] = &[$(Group::$id),*];

            /// The group's name.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self {
                    $(Group::$id => $name,)*
                }
            }
        }
    };
}

groups! {
    Normal => "Normal": "Text.",
    NonText => "NonText": "`@` and the `listchars` characters `eol`, `extends`, `precedes`.",
    EndOfBuffer => "EndOfBuffer": "The `~` lines after the end of the buffer.",
    SpecialKey => "SpecialKey": "Visible forms of control characters.",
    Whitespace => "Whitespace": "The `listchars` characters for spaces and tabs.",
    LineNr => "LineNr": "Line numbers.",
    CursorLineNr => "CursorLineNr": "The cursor line's number.",
    CursorLine => "CursorLine": "The cursor line with `cursorline`.",
    SignColumn => "SignColumn": "The sign column.",
    StatusLine => "StatusLine": "The current window's status line.",
    StatusLineNC => "StatusLineNC": "Other windows' status lines.",
    VertSplit => "VertSplit": "The separator between windows side by side.",
    TabLine => "TabLine": "Labels of tab pages that are not current.",
    TabLineSel => "TabLineSel": "The current tab page's label.",
    TabLineFill => "TabLineFill": "The rest of the tab line.",
    Title => "Title": "Titles, and window counts in tab labels.",
    ErrorMsg => "ErrorMsg": "Error messages.",
    WarningMsg => "WarningMsg": "Warnings.",
    MoreMsg => "MoreMsg": "The more-prompt.",
    ModeMsg => "ModeMsg": "The mode message (`-- INSERT --`).",
    Question => "Question": "Questions and the hit-enter prompt.",
    Visual => "Visual": "The Visual selection.",
    Search => "Search": "Matches of the last search with `hlsearch`.",
    IncSearch => "IncSearch": "The match an incremental search shows.",
    MatchParen => "MatchParen": "The bracket matching the one under the cursor.",
    Pmenu => "Pmenu": "Completion and picker items.",
    PmenuSel => "PmenuSel": "The selected item.",
    PmenuMatch => "PmenuMatch": "Matched characters of picker items.",
    PmenuMatchSel => "PmenuMatchSel": "Matched characters of the selected item.",
    Directory => "Directory": "Directories in the file tree.",
    FloatBorder => "FloatBorder": "Borders of the picker and of popups.",
    DiagnosticError => "DiagnosticError": "Signs of errors from language servers.",
    DiagnosticWarn => "DiagnosticWarn": "Signs of warnings from language servers.",
    DiagnosticInfo => "DiagnosticInfo": "Signs of information from language servers.",
    DiagnosticHint => "DiagnosticHint": "Signs of hints from language servers.",
    DiagnosticUnderlineError => "DiagnosticUnderlineError": "Text with an error.",
    DiagnosticUnderlineWarn => "DiagnosticUnderlineWarn": "Text with a warning.",
    DiagnosticUnderlineInfo => "DiagnosticUnderlineInfo": "Text with information.",
    DiagnosticUnderlineHint => "DiagnosticUnderlineHint": "Text with a hint.",
    DiffAdd => "DiffAdd": "Diff mode: a line only this buffer has.",
    DiffChange => "DiffChange": "Diff mode: a changed line.",
    DiffDelete => "DiffDelete": "Diff mode: filler lines, where other buffers have lines.",
    DiffText => "DiffText": "Diff mode: the changed text within a changed line.",
    Folded => "Folded": "Diff mode: the summary line of collapsed unchanged lines.",
    GitSignAdd => "GitSignAdd": "The sign of lines added since the index.",
    GitSignChange => "GitSignChange": "The sign of lines changed since the index.",
    GitSignDelete => "GitSignDelete": "The sign of lines deleted since the index.",
    GitBlame => "GitBlame": "The blame shown after the cursor line.",
    ConflictMarker => "ConflictMarker": "Merge conflict markers (`<<<<<<<`, `=======`, `>>>>>>>`).",
}

/// The groups Vim links others to by default (`:help group-name`), and the groups vied links
/// tree-sitter captures to, as Neovim does.
const DEFAULT_LINKS: &[(&str, &str)] = &[
    // Vim's syntax groups.
    ("string", "Constant"),
    ("character", "Constant"),
    ("number", "Constant"),
    ("boolean", "Constant"),
    ("float", "Number"),
    ("function", "Identifier"),
    ("conditional", "Statement"),
    ("repeat", "Statement"),
    ("label", "Statement"),
    ("operator", "Statement"),
    ("keyword", "Statement"),
    ("exception", "Statement"),
    ("include", "PreProc"),
    ("define", "PreProc"),
    ("macro", "PreProc"),
    ("precondit", "PreProc"),
    ("storageclass", "Type"),
    ("structure", "Type"),
    ("typedef", "Type"),
    ("specialchar", "Special"),
    ("tag", "Special"),
    ("delimiter", "Special"),
    ("specialcomment", "Special"),
    ("debug", "Special"),
    ("whitespace", "NonText"),
    ("cursorlinenr", "LineNr"),
    ("signcolumn", "LineNr"),
    ("pmenumatch", "Pmenu"),
    ("pmenumatchsel", "PmenuSel"),
    ("floatborder", "Pmenu"),
    ("diagnosticerror", "ErrorMsg"),
    ("diagnosticwarn", "WarningMsg"),
    ("diagnosticinfo", "Identifier"),
    ("diagnostichint", "Comment"),
    ("diagnosticunderlineerror", "Underlined"),
    ("diagnosticunderlinewarn", "Underlined"),
    ("diagnosticunderlineinfo", "Underlined"),
    ("diagnosticunderlinehint", "Underlined"),
    ("gitsignadd", "Added"),
    ("gitsignchange", "Changed"),
    ("gitsigndelete", "Removed"),
    ("gitblame", "NonText"),
    ("conflictmarker", "Error"),
    // tree-sitter captures.
    ("@comment", "Comment"),
    ("@string", "String"),
    ("@string.escape", "SpecialChar"),
    ("@string.special", "SpecialChar"),
    ("@string.regex", "String"),
    ("@string.regexp", "String"),
    ("@escape", "SpecialChar"),
    ("@character", "Character"),
    ("@character.special", "SpecialChar"),
    ("@number", "Number"),
    ("@number.float", "Float"),
    ("@float", "Float"),
    ("@boolean", "Boolean"),
    ("@constant", "Constant"),
    ("@constant.builtin", "Special"),
    ("@constant.macro", "Define"),
    ("@function", "Function"),
    ("@function.builtin", "Special"),
    ("@function.macro", "Macro"),
    ("@function.method", "Function"),
    ("@method", "Function"),
    ("@constructor", "Special"),
    ("@keyword", "Keyword"),
    ("@keyword.conditional", "Conditional"),
    ("@conditional", "Conditional"),
    ("@keyword.repeat", "Repeat"),
    ("@repeat", "Repeat"),
    ("@keyword.import", "Include"),
    ("@include", "Include"),
    ("@keyword.exception", "Exception"),
    ("@exception", "Exception"),
    ("@keyword.directive", "PreProc"),
    ("@preproc", "PreProc"),
    ("@define", "Define"),
    ("@keyword.storage", "StorageClass"),
    ("@storageclass", "StorageClass"),
    ("@label", "Label"),
    ("@operator", "Operator"),
    ("@type", "Type"),
    ("@type.definition", "Typedef"),
    ("@attribute", "PreProc"),
    ("@property", "Identifier"),
    ("@field", "Identifier"),
    ("@variable.builtin", "Special"),
    ("@module", "Structure"),
    ("@namespace", "Structure"),
    ("@tag", "Tag"),
    ("@tag.attribute", "Identifier"),
    ("@tag.delimiter", "Delimiter"),
    ("@punctuation", "Delimiter"),
    ("@punctuation.special", "Special"),
    ("@embedded", "Special"),
    ("@markup.heading", "Title"),
    ("@text.title", "Title"),
    ("@markup.link", "Underlined"),
    ("@markup.link.url", "Underlined"),
    ("@text.uri", "Underlined"),
    ("@text.reference", "Identifier"),
    ("@markup.raw", "Constant"),
    ("@text.literal", "Constant"),
    ("@markup.list", "Special"),
    ("@markup.quote", "Comment"),
    ("@diff.plus", "Added"),
    ("@diff.minus", "Removed"),
    ("@diff.delta", "Changed"),
    ("@addition", "Added"),
    ("@deletion", "Removed"),
    ("@error", "Error"),
];

/// Captures styled by attributes rather than by a group.
const CAPTURE_ATTRIBUTES: &[(&str, Attributes)] = &[
    ("@markup.strong", Attributes::BOLD),
    ("@text.strong", Attributes::BOLD),
    ("@markup.italic", Attributes::ITALIC),
    ("@text.emphasis", Attributes::ITALIC),
    ("@markup.underline", Attributes::UNDERLINE),
    ("@markup.strikethrough", Attributes::STRIKETHROUGH),
    ("@text.strike", Attributes::STRIKETHROUGH),
];

/// The built-in themes: their names and sources.
pub const BUILT_IN: &[(&str, &str)] = &[
    ("ansi", include_str!("../../../runtime/themes/ansi.toml")),
    ("dark", include_str!("../../../runtime/themes/dark.toml")),
    ("light", include_str!("../../../runtime/themes/light.toml")),
];

/// The theme for terminals of a depth when the configuration names none: `dark` with 256
/// colors or more, `ansi` with 16.
#[must_use]
pub fn default_name(depth: ColorDepth) -> &'static str {
    match depth {
        ColorDepth::Ansi16 => "ansi",
        ColorDepth::Indexed256 | ColorDepth::TrueColor => "dark",
    }
}

/// An error in a theme, with its position.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ThemeError {
    /// No built-in theme or theme file has the name.
    #[error("E185: Cannot find color scheme '{name}'")]
    NotFound {
        /// The name.
        name: String,
    },
    /// The theme is invalid.
    #[error("{file}:{line}:{column}: {key}: {message}")]
    Invalid {
        /// The theme's file.
        file: String,
        /// The line, from 1.
        line: usize,
        /// The column, from 1.
        column: usize,
        /// The key path.
        key: String,
        /// What is wrong.
        message: String,
    },
}

/// A theme, with its colors downsampled to the terminal's depth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    name: String,
    depth: ColorDepth,
    /// The styles as the theme gives them, by lowercase group name, or capture name with its
    /// `@`.
    raw: HashMap<String, StyleSpec>,
    /// The same, links resolved and colors downsampled.
    styles: HashMap<String, Style>,
    /// The resolved style of each of vied's own groups.
    groups: Vec<Style>,
}

impl Default for Theme {
    fn default() -> Self {
        Theme::built_in("ansi", ColorDepth::Ansi16).unwrap_or_else(|_| Theme {
            name: "ansi".to_string(),
            depth: ColorDepth::Ansi16,
            raw: HashMap::new(),
            styles: HashMap::new(),
            groups: vec![Style::PLAIN; Group::ALL.len()],
        })
    }
}

/// A style as a theme or the configuration gives it, before links are resolved.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StyleSpec {
    /// The style's own colors and attributes.
    pub style: Style,
    /// The group it links to, if it does.
    pub link: Option<String>,
}

impl Theme {
    /// A built-in theme, for terminals of `depth`.
    ///
    /// # Errors
    ///
    /// Returns [`ThemeError::NotFound`] if no built-in theme has the name, and
    /// [`ThemeError::Invalid`] if it does not parse (a bug that the tests catch).
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use vied::core::theme::{ColorDepth, Group, Theme};
    ///
    /// let theme = Theme::built_in("dark", ColorDepth::TrueColor)?;
    /// assert!(theme.group(Group::Normal).bg.is_some());
    /// # Ok(())
    /// # }
    /// ```
    pub fn built_in(name: &str, depth: ColorDepth) -> Result<Theme, ThemeError> {
        let (name, source) =
            BUILT_IN
                .iter()
                .find(|(n, _)| *n == name)
                .ok_or_else(|| ThemeError::NotFound {
                    name: name.to_string(),
                })?;
        Theme::parse(name, source, &format!("runtime/themes/{name}.toml"), depth)
    }

    /// Parses a theme; `file` names it in error messages.
    ///
    /// # Errors
    ///
    /// Returns [`ThemeError::Invalid`], with the position, for the first error in `source`.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::theme::{ColorDepth, Theme};
    ///
    /// let error = Theme::parse("mine", "[groups]\nComment = { fg = \"#zz0000\" }\n", "mine.toml", ColorDepth::TrueColor)
    ///     .err()
    ///     .map(|e| e.to_string());
    /// assert_eq!(
    ///     error.as_deref(),
    ///     Some("mine.toml:2:18: groups.Comment.fg: invalid color `#zz0000`")
    /// );
    /// ```
    pub fn parse(
        name: &str,
        source: &str,
        file: &str,
        depth: ColorDepth,
    ) -> Result<Theme, ThemeError> {
        let specs = parse::parse_theme(source, file)?;
        Ok(Theme::from_specs(name, &specs, depth))
    }

    /// Builds a theme from styles by group name.
    #[must_use]
    pub fn from_specs(name: &str, specs: &[(String, StyleSpec)], depth: ColorDepth) -> Theme {
        let raw = specs
            .iter()
            .map(|(group, spec)| (normalize(group), spec.clone()))
            .collect();
        Theme::build(name.to_string(), raw, depth)
    }

    fn build(name: String, raw: HashMap<String, StyleSpec>, depth: ColorDepth) -> Theme {
        let styles = raw
            .keys()
            .map(|key| (key.clone(), resolve(&raw, key, 0).downsample(depth)))
            .collect();
        let mut theme = Theme {
            name,
            depth,
            raw,
            styles,
            groups: Vec::new(),
        };
        theme.groups = Group::ALL
            .iter()
            .map(|g| theme.lookup_group(g.name()))
            .collect();
        theme
    }

    /// This theme with `overrides` (`[theme.overrides]`) on top: each replaces the theme's
    /// style for its group, and so changes the groups and captures that link to it.
    #[must_use]
    pub fn with_overrides(&self, overrides: &[(String, StyleSpec)]) -> Theme {
        if overrides.is_empty() {
            return self.clone();
        }
        let mut raw = self.raw.clone();
        for (group, spec) in overrides {
            raw.insert(normalize(group), spec.clone());
        }
        Theme::build(self.name.clone(), raw, self.depth)
    }

    /// This theme for a terminal of another depth.
    #[must_use]
    pub fn at_depth(&self, depth: ColorDepth) -> Theme {
        Theme::build(self.name.clone(), self.raw.clone(), depth)
    }

    /// The theme's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The color depth its colors were downsampled to.
    #[must_use]
    pub fn depth(&self) -> ColorDepth {
        self.depth
    }

    /// The style of one of vied's own groups.
    #[must_use]
    pub fn group(&self, group: Group) -> Style {
        self.groups.get(group as usize).copied().unwrap_or_default()
    }

    /// The style of a group by name (case does not matter), following Vim's default links.
    #[must_use]
    pub fn lookup_group(&self, name: &str) -> Style {
        let mut key = normalize(name);
        for _ in 0..8 {
            if let Some(style) = self.styles.get(&key) {
                return *style;
            }
            match default_link(&key) {
                Some(next) => key = normalize(next),
                None => return Style::PLAIN,
            }
        }
        Style::PLAIN
    }

    /// The style of a tree-sitter capture name (without `@`): the theme's style for its
    /// longest dotted prefix that has one, else the group it links to by default.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::theme::{Color, ColorDepth, Theme};
    ///
    /// let source = "[groups]\nKeyword = { fg = 1 }\n\"@keyword.return\" = { fg = 2 }\n";
    /// let theme = Theme::parse("t", source, "t.toml", ColorDepth::Indexed256).ok();
    /// let fg = |name| theme.as_ref().and_then(|t| t.capture(name).fg);
    /// assert_eq!(fg("keyword.return.x"), Some(Color::Indexed(2)));
    /// assert_eq!(fg("keyword.function"), Some(Color::Indexed(1)));
    /// assert_eq!(fg("variable"), None);
    /// ```
    #[must_use]
    pub fn capture(&self, name: &str) -> Style {
        let full = format!("@{name}");
        let prefixes = || {
            std::iter::successors(Some(full.as_str()), |p| {
                p.rsplit_once('.').map(|(head, _)| head)
            })
        };
        for prefix in prefixes() {
            if let Some(style) = self.styles.get(prefix) {
                return *style;
            }
        }
        for prefix in prefixes() {
            if let Some((_, attributes)) = CAPTURE_ATTRIBUTES.iter().find(|(c, _)| *c == prefix) {
                return Style::PLAIN.with(*attributes);
            }
            if let Some(group) = default_link(prefix) {
                return self.lookup_group(group);
            }
        }
        Style::PLAIN
    }

    /// The names of the groups and captures the theme styles itself, for `:highlight`.
    pub fn styled(&self) -> impl Iterator<Item = (&str, &Style)> {
        self.styles.iter().map(|(k, v)| (k.as_str(), v))
    }
}

/// Group names are compared without case, as Vim compares them; capture names keep theirs.
fn normalize(name: &str) -> String {
    if name.starts_with('@') {
        name.to_string()
    } else {
        name.to_ascii_lowercase()
    }
}

fn default_link(key: &str) -> Option<&'static str> {
    let key = normalize(key);
    DEFAULT_LINKS
        .iter()
        .find(|(from, _)| *from == key)
        .map(|(_, to)| *to)
}

/// Follows links, stopping at a loop or after a few steps; a link to a group without a style
/// follows that group's default link.
fn resolve(raw: &HashMap<String, StyleSpec>, key: &str, depth: usize) -> Style {
    if depth > 8 {
        return Style::PLAIN;
    }
    match raw.get(key) {
        Some(StyleSpec {
            link: Some(target), ..
        }) => {
            let target = normalize(target);
            resolve(raw, &target, depth + 1)
        }
        Some(spec) => spec.style,
        None if key.starts_with('@') => resolve_capture(raw, key, depth),
        None => match default_link(key) {
            Some(next) => resolve(raw, &normalize(next), depth + 1),
            None => Style::PLAIN,
        },
    }
}

/// A capture with no entry of its own, as [`Theme::capture`] styles it: like its longest
/// dotted prefix that has an entry, else by the attributes or the group that its longest
/// prefix with either has by default.
fn resolve_capture(raw: &HashMap<String, StyleSpec>, key: &str, depth: usize) -> Style {
    let prefixes =
        || std::iter::successors(Some(key), |p| p.rsplit_once('.').map(|(head, _)| head));
    if let Some(prefix) = prefixes().skip(1).find(|p| raw.contains_key(*p)) {
        return resolve(raw, prefix, depth + 1);
    }
    for prefix in prefixes() {
        if let Some((_, attributes)) = CAPTURE_ATTRIBUTES.iter().find(|(c, _)| *c == prefix) {
            return Style::PLAIN.with(*attributes);
        }
        if let Some(group) = default_link(prefix) {
            return resolve(raw, &normalize(group), depth + 1);
        }
    }
    Style::PLAIN
}

impl fmt::Display for Style {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if let Some(fg) = self.fg {
            parts.push(format!("fg={fg}"));
        }
        if let Some(bg) = self.bg {
            parts.push(format!("bg={bg}"));
        }
        for (attribute, name) in [
            (Attributes::BOLD, "bold"),
            (Attributes::ITALIC, "italic"),
            (Attributes::UNDERLINE, "underline"),
            (Attributes::STRIKETHROUGH, "strikethrough"),
            (Attributes::REVERSE, "reverse"),
            (Attributes::DIM, "dim"),
        ] {
            if self.attributes.contains(attribute) {
                parts.push(name.to_string());
            }
        }
        if parts.is_empty() {
            f.write_str("cleared")
        } else {
            f.write_str(&parts.join(" "))
        }
    }
}

pub use parse::{FieldError, NamedStyles, StyleFields, parse_style_table, style_from_fields};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_to_a_capture_finds_its_style_as_the_capture_does() {
        // Regression (M3 review L-1): a link to a capture with no entry of its own, such as
        // `@function.call` or `@markup.strong`, gave no style.
        let source = "[groups]\n\
            Function = { fg = 1 }\n\
            \"@string\" = { fg = 2 }\n\
            \"@function.builtin\" = { link = \"@function.call\" }\n\
            Mine = { link = \"@markup.strong.x\" }\n\
            Quoted = { link = \"@string.special.path\" }\n";
        let theme = Theme::parse("t", source, "t.toml", ColorDepth::Indexed256).expect("parses");
        assert_eq!(theme.capture("function.call").fg, Some(Color::Indexed(1)));
        assert_eq!(
            theme.capture("function.builtin"),
            theme.capture("function.call")
        );
        assert_eq!(theme.lookup_group("Mine"), theme.capture("markup.strong.x"));
        assert!(
            theme
                .lookup_group("Mine")
                .attributes
                .contains(Attributes::BOLD)
        );
        assert_eq!(theme.lookup_group("Quoted").fg, Some(Color::Indexed(2)));
    }

    #[test]
    fn every_built_in_theme_parses_at_every_depth_and_styles_every_group() {
        for (name, _) in BUILT_IN {
            for depth in [
                ColorDepth::Ansi16,
                ColorDepth::Indexed256,
                ColorDepth::TrueColor,
            ] {
                let theme = Theme::built_in(name, depth).unwrap_or_else(|e| panic!("{e}"));
                assert_eq!(theme.name(), *name);
                for group in [
                    Group::StatusLine,
                    Group::Visual,
                    Group::Search,
                    Group::LineNr,
                    Group::Pmenu,
                    Group::ErrorMsg,
                    Group::DiffAdd,
                    Group::DiffChange,
                    Group::DiffDelete,
                    Group::DiffText,
                    Group::Folded,
                    Group::GitSignAdd,
                    Group::GitSignChange,
                    Group::GitSignDelete,
                    Group::GitBlame,
                    Group::ConflictMarker,
                ] {
                    assert!(!theme.group(group).is_plain(), "{name}: {group:?}");
                }
                for capture in ["comment", "string", "keyword", "function", "type"] {
                    assert!(!theme.capture(capture).is_plain(), "{name}: @{capture}");
                }
            }
        }
    }

    #[test]
    fn colors_are_downsampled_when_loaded() {
        let source = "[groups]\nComment = { fg = \"#ff0000\", bg = 196 }\n";
        let at =
            |depth| Theme::parse("t", source, "t.toml", depth).map(|t| t.lookup_group("comment"));
        assert_eq!(
            at(ColorDepth::TrueColor).map(|s| s.fg),
            Ok(Some(Color::Rgb(255, 0, 0)))
        );
        assert_eq!(
            at(ColorDepth::Indexed256).map(|s| s.fg),
            Ok(Some(Color::Indexed(196)))
        );
        assert_eq!(
            at(ColorDepth::Ansi16).map(|s| s.fg),
            Ok(Some(Color::Indexed(9)))
        );
        assert_eq!(
            at(ColorDepth::Ansi16).map(|s| s.bg),
            Ok(Some(Color::Indexed(9)))
        );
    }

    #[test]
    fn links_follow_vim_defaults_and_stop_at_loops() {
        let source = "[groups]\nStatement = { fg = 3 }\nA = { link = \"B\" }\nB = { link = \"A\" }\n\
                      Todo = { link = \"conditional\" }\n";
        let theme = Theme::parse("t", source, "t.toml", ColorDepth::Indexed256).expect("parses");
        // Conditional has no style: it links to Statement by default.
        assert_eq!(
            theme.lookup_group("Conditional").fg,
            Some(Color::Indexed(3))
        );
        assert_eq!(theme.lookup_group("TODO").fg, Some(Color::Indexed(3)));
        assert_eq!(theme.lookup_group("a"), Style::PLAIN);
        assert_eq!(
            theme.capture("keyword.conditional").fg,
            Some(Color::Indexed(3))
        );
    }

    #[test]
    fn markup_captures_get_attributes_without_a_style() {
        let theme = Theme::parse("t", "", "t.toml", ColorDepth::TrueColor).expect("parses");
        assert!(
            theme
                .capture("markup.strong")
                .attributes
                .contains(Attributes::BOLD)
        );
        assert!(
            theme
                .capture("text.emphasis")
                .attributes
                .contains(Attributes::ITALIC)
        );
    }

    #[test]
    fn overrides_replace_a_group_and_what_links_to_it() {
        let theme = Theme::built_in("dark", ColorDepth::TrueColor).expect("built in");
        let overridden = theme.with_overrides(&[(
            "Comment".to_string(),
            StyleSpec {
                style: Style::fg(Color::Rgb(1, 2, 3)).with(Attributes::ITALIC),
                link: None,
            },
        )]);
        assert_eq!(overridden.capture("comment").fg, Some(Color::Rgb(1, 2, 3)));
        assert!(
            overridden
                .capture("comment")
                .attributes
                .contains(Attributes::ITALIC)
        );
        assert_eq!(overridden.group(Group::Normal), theme.group(Group::Normal));
    }

    #[test]
    fn styles_patch_in_layer_order() {
        let base = Style {
            fg: Some(Color::Indexed(1)),
            bg: Some(Color::Indexed(2)),
            attributes: Attributes::BOLD,
        };
        let top = Style {
            fg: Some(Color::Indexed(3)),
            bg: None,
            attributes: Attributes::ITALIC,
        };
        let patched = base.patch(top);
        assert_eq!(patched.fg, Some(Color::Indexed(3)));
        assert_eq!(patched.bg, Some(Color::Indexed(2)));
        assert!(patched.attributes.contains(Attributes::BOLD));
        assert!(patched.attributes.contains(Attributes::ITALIC));
        assert_eq!(patched.to_string(), "fg=3 bg=2 bold italic");
        assert_eq!(Style::PLAIN.to_string(), "cleared");
    }

    #[test]
    fn unknown_themes_are_not_found() {
        assert_eq!(
            Theme::built_in("nope", ColorDepth::Ansi16).err(),
            Some(ThemeError::NotFound {
                name: "nope".to_string()
            })
        );
        assert_eq!(default_name(ColorDepth::Ansi16), "ansi");
        assert_eq!(default_name(ColorDepth::TrueColor), "dark");
    }
}
