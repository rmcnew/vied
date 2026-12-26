//! How buffers and windows look (design §8.2–§8.4, §9, plan M3): the configuration of
//! languages, syntax highlighting, the theme, and the status line, which the configuration
//! file gives at startup and on `:Config reload`.

use std::fmt;

use crate::core::syntax::{LanguageConfig, SyntaxLimits};
use crate::core::theme::StyleSpec;

/// What the configuration says about how buffers and windows look.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PresentationConfig {
    /// Language definitions added or changed by `[languages.<name>]`.
    pub languages: Vec<LanguageConfig>,
    /// When tree-sitter is used (`[syntax]`).
    pub syntax: SyntaxLimits,
    /// The theme `[theme] name` picks; `None` for the default of the terminal's color depth.
    pub theme: Option<String>,
    /// The theme's file, if the configuration directory holds one for the theme.
    pub theme_file: Option<ThemeFile>,
    /// Groups `[theme.overrides]` changes, in file order.
    pub theme_overrides: Vec<(String, StyleSpec)>,
    /// The components of the status line (`[statusline]`).
    pub status_line: StatusLineLayout,
}

/// A theme file as read, for parsing at the terminal's color depth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeFile {
    /// Its path, for messages.
    pub path: String,
    /// Its contents.
    pub text: String,
}

/// A part of the status line (design §8.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatusComponent {
    /// The mode, in the current window (`NORMAL`, `INSERT`, ...).
    Mode,
    /// The environment of a file that is not local (`[ssh:host]`, `[ctr:name]`).
    Env,
    /// The file name.
    File,
    /// The modified, read-only, help, new, and unprotected flags.
    Flags,
    /// The file type (`filetype`).
    FileType,
    /// The file encoding and format (`utf-8[unix]`).
    Encoding,
    /// The cursor position and where the window is in the buffer (`12,5  Top`).
    Position,
    /// The buffer's diagnostics, counted by severity (`E2 W1`).
    Diagnostics,
    /// What a language server reports it is doing (`$/progress`), in the current window.
    Lsp,
    /// The Git branch with its ahead and behind counts, and the file's status letter
    /// (`main ↑1 M`); `Git off: untrusted` until the project is trusted.
    Git,
}

impl StatusComponent {
    /// Every component, in the order the configuration names them.
    pub const ALL: [StatusComponent; 10] = [
        StatusComponent::Mode,
        StatusComponent::Env,
        StatusComponent::File,
        StatusComponent::Flags,
        StatusComponent::FileType,
        StatusComponent::Encoding,
        StatusComponent::Position,
        StatusComponent::Diagnostics,
        StatusComponent::Lsp,
        StatusComponent::Git,
    ];

    /// The name the configuration uses.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            StatusComponent::Mode => "mode",
            StatusComponent::Env => "env",
            StatusComponent::File => "file",
            StatusComponent::Flags => "flags",
            StatusComponent::FileType => "filetype",
            StatusComponent::Encoding => "encoding",
            StatusComponent::Position => "position",
            StatusComponent::Diagnostics => "diagnostics",
            StatusComponent::Lsp => "lsp",
            StatusComponent::Git => "git",
        }
    }

    /// The component with the configuration name `name`.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::presentation::StatusComponent;
    ///
    /// assert_eq!(StatusComponent::from_name("filetype"), Some(StatusComponent::FileType));
    /// assert_eq!(StatusComponent::from_name("clock"), None);
    /// ```
    #[must_use]
    pub fn from_name(name: &str) -> Option<StatusComponent> {
        StatusComponent::ALL.into_iter().find(|c| c.name() == name)
    }
}

impl fmt::Display for StatusComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Which components the status line shows at its left and at its right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusLineLayout {
    /// The components at the left, in order.
    pub left: Vec<StatusComponent>,
    /// The components at the right, in order.
    pub right: Vec<StatusComponent>,
}

impl Default for StatusLineLayout {
    fn default() -> Self {
        Self {
            left: vec![
                StatusComponent::Mode,
                StatusComponent::Env,
                StatusComponent::File,
                StatusComponent::Flags,
                StatusComponent::Git,
            ],
            right: vec![
                StatusComponent::Lsp,
                StatusComponent::Diagnostics,
                StatusComponent::FileType,
                StatusComponent::Encoding,
                StatusComponent::Position,
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn component_names_round_trip() {
        for component in StatusComponent::ALL {
            assert_eq!(
                StatusComponent::from_name(component.name()),
                Some(component)
            );
            assert_eq!(component.to_string(), component.name());
        }
    }

    #[test]
    fn the_default_layout_uses_every_component_once() {
        let layout = StatusLineLayout::default();
        let mut used: Vec<_> = layout.left.iter().chain(&layout.right).copied().collect();
        used.sort_by_key(|c| c.name());
        let mut all = StatusComponent::ALL.to_vec();
        all.sort_by_key(|c| c.name());
        assert_eq!(used, all);
    }
}
