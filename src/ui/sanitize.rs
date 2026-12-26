//! The one path by which text from outside the program reaches the screen (AGENTS §8.4, §11).
//!
//! File names, messages, command-line text, and later Git, LSP, and agent output can contain
//! escape sequences. Every widget passes such text through [`sanitize`], which shows control
//! and other non-printable characters in a visible form (`^[`, `<9b>`). Buffer text goes through
//! `core::text::LineCells`, which applies the same rules.

use std::borrow::Cow;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::core::text::make_visible;

/// Returns `text` with every non-printable character in visible form.
///
/// # Examples
///
/// ```
/// use guru::ui::sanitize;
///
/// assert_eq!(sanitize("evil\u{1b}]0;pwned\u{7}name"), "evil^[]0;pwned^Gname");
/// ```
#[must_use]
pub fn sanitize(text: &str) -> Cow<'_, str> {
    make_visible(text)
}

/// Sanitizes each line of `text` and keeps its line breaks (`\n`), for multi-line text written
/// outside the editor's screen: error messages on standard error, log files, and crash
/// reports, which a user may later print to a terminal.
///
/// # Examples
///
/// ```
/// use guru::ui::sanitize_lines;
///
/// assert_eq!(
///     sanitize_lines("error: bad value \u{1b}[2J\n\nUsage: guru\r\n"),
///     "error: bad value ^[[2J\n\nUsage: guru^M\n"
/// );
/// ```
#[must_use]
pub fn sanitize_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&sanitize(line));
    }
    out
}

/// Sanitizes `text` and cuts it to at most `width` display columns, never splitting a
/// grapheme cluster.
#[must_use]
pub fn sanitize_to_width(text: &str, width: usize) -> String {
    let visible = sanitize(text);
    let mut out = String::new();
    let mut used = 0;
    for grapheme in visible.graphemes(true) {
        let w = grapheme.width();
        if used + w > width {
            break;
        }
        out.push_str(grapheme);
        used += w;
    }
    out
}

/// Sanitizes `text` and keeps its last `width` display columns, for text whose end matters
/// most (the command line being typed).
#[must_use]
pub fn sanitize_tail(text: &str, width: usize) -> String {
    let visible = sanitize(text);
    let mut kept: Vec<&str> = Vec::new();
    let mut used = 0;
    for grapheme in visible.graphemes(true).rev() {
        let w = grapheme.width();
        if used + w > width {
            break;
        }
        kept.push(grapheme);
        used += w;
    }
    kept.into_iter().rev().collect()
}

/// Sanitizes `text` and breaks it into rows of at most `width` display columns, never
/// splitting a grapheme cluster; an empty text is one empty row. A cluster wider than `width`
/// is left out.
#[must_use]
pub fn wrap_to_width(text: &str, width: usize) -> Vec<String> {
    let visible = sanitize(text);
    let mut rows = vec![String::new()];
    let mut used = 0;
    for grapheme in visible.graphemes(true) {
        let w = grapheme.width();
        if w > width {
            continue;
        }
        if used + w > width {
            rows.push(String::new());
            used = 0;
        }
        if let Some(row) = rows.last_mut() {
            row.push_str(grapheme);
        }
        used += w;
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_are_respected_without_splitting_clusters() {
        assert_eq!(sanitize_to_width("ab界cd", 3), "ab");
        assert_eq!(sanitize_to_width("a\u{1b}b", 3), "a^[");
        assert_eq!(sanitize_tail("abcdef", 3), "def");
        assert_eq!(sanitize_tail("x界", 2), "界");
        assert_eq!(wrap_to_width("abcde", 2), ["ab", "cd", "e"]);
        assert_eq!(wrap_to_width("a界b", 2), ["a", "界", "b"]);
        assert_eq!(wrap_to_width("", 4), [""]);
        assert_eq!(wrap_to_width("\u{1b}x", 2), ["^[", "x"]);
    }
}
