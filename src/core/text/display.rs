//! How text is shown on screen (design §5.2, AGENTS §8.4 and §11).
//!
//! Text from files and other programs can contain characters that a terminal would interpret
//! instead of showing: control characters start escape sequences, bidirectional controls
//! reorder text, and zero-width characters hide content. Every such character gets a visible
//! form here, as Vim shows it: `^X` for C0 controls and DEL, and hex (`<9b>`, `<202e>`) for the
//! C1 controls and other non-printable characters. Nothing outside these rules decides what is
//! safe to draw.

use std::borrow::Cow;

use unicode_width::UnicodeWidthStr;

use super::coords::{ByteCol, DisplayCol};

/// Visible forms of the C0 control characters, indexed by code point.
const CARET_FORMS: [&str; 32] = [
    "^@", "^A", "^B", "^C", "^D", "^E", "^F", "^G", "^H", "^I", "^J", "^K", "^L", "^M", "^N", "^O",
    "^P", "^Q", "^R", "^S", "^T", "^U", "^V", "^W", "^X", "^Y", "^Z", "^[", "^\\", "^]", "^^",
    "^_",
];

/// Code points shown in hex although `unicode-width` gives them a width: format and layout
/// characters that are invisible or that make a terminal reorder text.
///
/// This is Vim's list of non-printable ranges (`utf_printable()`), plus the Arabic letter mark
/// U+061C, the line and paragraph separators U+2028 and U+2029 (G15), and two invisible ranges
/// that can carry hidden text: the tag characters U+E0000 to U+E007F, which mirror ASCII, and
/// the Variation Selectors Supplement U+E0100 to U+E01EF, which can encode arbitrary bytes after
/// any character. Showing them costs some legitimate text its intended look: emoji tag
/// sequences (the flags of England, Scotland, and Wales) and ideographic variation sequences
/// (CJK glyph variants) appear in visible form; hidden text is the greater risk.
const UNPRINTABLE_RANGES: &[(u32, u32)] = &[
    (0x061c, 0x061c),
    (0x070f, 0x070f),
    (0x180b, 0x180e),
    (0x200b, 0x200f),
    (0x2028, 0x202e),
    (0x2060, 0x206f),
    (0xfeff, 0xfeff),
    (0xfff9, 0xfffb),
    (0xfffe, 0xffff),
    (0xe0000, 0xe007f),
    (0xe0100, 0xe01ef),
];

/// Returns `true` if `c` must not be sent to the terminal as is.
///
/// Tab is not included: it is expanded to spaces by [`tab_width`].
///
/// # Examples
///
/// ```
/// use guru::core::text::is_unprintable;
///
/// assert!(is_unprintable('\u{1b}')); // ESC
/// assert!(is_unprintable('\u{9b}')); // C1 CSI
/// assert!(is_unprintable('\u{202e}')); // right-to-left override
/// assert!(!is_unprintable('é'));
/// assert!(!is_unprintable('\t'));
/// ```
#[must_use]
pub fn is_unprintable(c: char) -> bool {
    if c == '\t' {
        return false;
    }
    if c.is_control() {
        return true;
    }
    let cp = u32::from(c);
    UNPRINTABLE_RANGES
        .iter()
        .any(|&(low, high)| (low..=high).contains(&cp))
}

/// Returns the visible form of a non-printable character, or `None` if `c` is printable.
///
/// # Examples
///
/// ```
/// use guru::core::text::visible_form;
///
/// assert_eq!(visible_form('\u{1b}').as_deref(), Some("^["));
/// assert_eq!(visible_form('\u{7f}').as_deref(), Some("^?"));
/// assert_eq!(visible_form('\u{9b}').as_deref(), Some("<9b>"));
/// assert_eq!(visible_form('\u{202e}').as_deref(), Some("<202e>"));
/// assert_eq!(visible_form('a'), None);
/// ```
#[must_use]
pub fn visible_form(c: char) -> Option<Cow<'static, str>> {
    if !is_unprintable(c) {
        return None;
    }
    let cp = u32::from(c);
    if cp == 0x7f {
        return Some(Cow::Borrowed("^?"));
    }
    if let Some(form) = usize::try_from(cp).ok().and_then(|i| CARET_FORMS.get(i)) {
        return Some(Cow::Borrowed(form));
    }
    if cp <= 0xff {
        Some(Cow::Owned(format!("<{cp:02x}>")))
    } else {
        Some(Cow::Owned(format!("<{cp:04x}>")))
    }
}

/// Returns the number of columns a tab occupies when it starts at display column `col`.
///
/// A `tabstop` of zero is treated as one, so the result is always at least one.
///
/// # Examples
///
/// ```
/// use guru::core::text::{tab_width, DisplayCol};
///
/// assert_eq!(tab_width(DisplayCol::new(0), 8), 8);
/// assert_eq!(tab_width(DisplayCol::new(5), 8), 3);
/// assert_eq!(tab_width(DisplayCol::new(8), 4), 4);
/// ```
#[must_use]
pub fn tab_width(col: DisplayCol, tabstop: usize) -> usize {
    let ts = tabstop.max(1);
    ts - col.get() % ts
}

/// What one display cell group shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellContent<'a> {
    /// A grapheme cluster that is safe to draw as is.
    Text(Cow<'a, str>),
    /// A tab, drawn as spaces.
    Tab,
    /// The visible form of non-printable characters (`^[`, `<202e>`); always ASCII.
    Visible(Cow<'static, str>),
}

impl CellContent<'_> {
    /// Returns the same content without borrowing the source text.
    #[must_use]
    pub fn into_owned_content(self) -> CellContent<'static> {
        match self {
            CellContent::Text(text) => CellContent::Text(Cow::Owned(text.into_owned())),
            CellContent::Tab => CellContent::Tab,
            CellContent::Visible(form) => CellContent::Visible(form),
        }
    }
}

/// One grapheme cluster of a line, positioned on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayCell<'a> {
    /// Byte offset of the grapheme within the line.
    pub byte: ByteCol,
    /// Length of the grapheme in bytes.
    pub len: usize,
    /// Display column where the grapheme starts.
    pub col: DisplayCol,
    /// Number of columns it occupies; at least one.
    pub width: usize,
    /// What to draw.
    pub content: CellContent<'a>,
}

/// Lays out one grapheme cluster that starts at display column `col`.
///
/// Graphemes that contain a non-printable character are shown entirely in visible form, so no
/// part of them reaches the terminal. A printable grapheme of width zero (a combining mark with
/// no base) is drawn on a space, as Vim does, so every grapheme occupies at least one column.
///
/// # Examples
///
/// ```
/// use guru::core::text::{layout_grapheme, CellContent, DisplayCol};
///
/// let (width, content) = layout_grapheme("\t", DisplayCol::new(2), 8);
/// assert_eq!((width, content), (6, CellContent::Tab));
///
/// let (width, content) = layout_grapheme("\u{1b}", DisplayCol::new(0), 8);
/// assert_eq!(width, 2);
/// assert_eq!(content, CellContent::Visible("^[".into()));
///
/// let (width, _) = layout_grapheme("界", DisplayCol::new(0), 8);
/// assert_eq!(width, 2);
/// ```
#[must_use]
pub fn layout_grapheme(
    grapheme: &str,
    col: DisplayCol,
    tabstop: usize,
) -> (usize, CellContent<'_>) {
    if grapheme == "\t" {
        return (tab_width(col, tabstop), CellContent::Tab);
    }
    if grapheme.chars().any(is_unprintable) {
        let visible = visible_grapheme(grapheme);
        return (visible.len(), CellContent::Visible(visible));
    }
    match grapheme.width() {
        0 => (1, CellContent::Text(Cow::Owned(format!(" {grapheme}")))),
        width => (width, CellContent::Text(Cow::Borrowed(grapheme))),
    }
}

/// The visible form of a grapheme that contains at least one non-printable character.
///
/// Every character is shown: non-printable ones in their visible form, printable ASCII as
/// itself, and anything else in hex. The result is ASCII, so its width is its length and the
/// UI can split it across rows byte by byte.
fn visible_grapheme(grapheme: &str) -> Cow<'static, str> {
    let mut chars = grapheme.chars();
    if let (Some(c), None) = (chars.next(), chars.next())
        && let Some(form) = visible_form(c)
    {
        return form;
    }
    let mut out = String::new();
    for c in grapheme.chars() {
        match visible_form(c) {
            Some(form) => out.push_str(&form),
            None if c.is_ascii_graphic() || c == ' ' => out.push(c),
            None if u32::from(c) <= 0xff => out.push_str(&format!("<{:02x}>", u32::from(c))),
            None => out.push_str(&format!("<{:04x}>", u32::from(c))),
        }
    }
    Cow::Owned(out)
}

/// Returns `text` with every non-printable character replaced by its visible form.
///
/// This is the rule for short texts from outside the program (file names, messages, process
/// output) that the UI shows outside the buffer view. Tabs become a single space, so a line
/// never changes width unexpectedly.
///
/// # Examples
///
/// ```
/// use guru::core::text::make_visible;
///
/// assert_eq!(make_visible("plain"), "plain");
/// assert_eq!(make_visible("a\u{1b}[2Jb"), "a^[[2Jb");
/// assert_eq!(make_visible("x\u{9d}0;title\u{7}"), "x<9d>0;title^G");
/// assert_eq!(make_visible("a\tb"), "a b");
/// ```
#[must_use]
pub fn make_visible(text: &str) -> Cow<'_, str> {
    if !text.chars().any(|c| c == '\t' || is_unprintable(c)) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if c == '\t' {
            out.push(' ');
        } else if let Some(form) = visible_form(c) {
            out.push_str(&form);
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Returns the display width of `text` after [`make_visible`].
#[must_use]
pub fn visible_width(text: &str) -> usize {
    make_visible(text).width()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_c0_control_and_del_have_caret_forms() {
        for cp in 0u32..0x20 {
            let c = char::from_u32(cp).expect("C0 code points are valid chars");
            if c == '\t' {
                continue;
            }
            let form = visible_form(c).expect("C0 controls are unprintable");
            assert_eq!(form.len(), 2, "{cp:#x}");
            assert!(form.starts_with('^'));
        }
        assert_eq!(visible_form('\u{7f}').as_deref(), Some("^?"));
    }

    #[test]
    fn every_c1_control_has_a_hex_form() {
        for cp in 0x80u32..=0x9f {
            let c = char::from_u32(cp).expect("C1 code points are valid chars");
            assert_eq!(visible_form(c), Some(Cow::Owned(format!("<{cp:02x}>"))));
        }
    }

    #[test]
    fn tag_characters_and_supplementary_variation_selectors_are_hex() {
        // Finding M0-3.5: both ranges are invisible and can smuggle text past a reader.
        for cp in [0xe0000, 0xe0001, 0xe0041, 0xe007f, 0xe0100, 0xe01ef] {
            let c = char::from_u32(cp).expect("valid code point");
            assert!(is_unprintable(c), "{cp:#x}");
            assert_eq!(visible_form(c), Some(Cow::Owned(format!("<{cp:04x}>"))));
        }
        // The code points just outside the ranges are not affected.
        for cp in [0xe0080, 0xe01f0] {
            let c = char::from_u32(cp).expect("valid code point");
            assert!(!is_unprintable(c), "{cp:#x}");
        }
        // "hi" hidden in tag characters after a visible word.
        assert_eq!(make_visible("ok\u{e0068}\u{e0069}"), "ok<e0068><e0069>");
    }

    #[test]
    fn bidirectional_and_invisible_format_characters_are_hex() {
        for cp in [
            0x061c, 0x200b, 0x200e, 0x200f, 0x2028, 0x2029, 0x202a, 0x202e, 0x2066, 0x2069, 0xfeff,
        ] {
            let c = char::from_u32(cp).expect("valid code point");
            assert!(is_unprintable(c), "{cp:#x}");
            assert_eq!(visible_form(c), Some(Cow::Owned(format!("<{cp:04x}>"))));
        }
    }

    #[test]
    fn tabs_expand_to_the_next_stop_at_every_column() {
        for ts in 1..=9 {
            for col in 0..40 {
                let w = tab_width(DisplayCol::new(col), ts);
                assert!((1..=ts).contains(&w));
                assert_eq!((col + w) % ts, 0, "col {col} ts {ts}");
            }
        }
        assert_eq!(tab_width(DisplayCol::new(3), 0), 1);
    }

    #[test]
    fn graphemes_with_hidden_parts_are_shown_entirely() {
        let (w, content) = layout_grapheme("a\u{200d}", DisplayCol::ZERO, 8);
        assert_eq!(content, CellContent::Visible("a<200d>".into()));
        assert_eq!(w, 7);
        let (w, content) = layout_grapheme("\u{301}", DisplayCol::ZERO, 8);
        assert_eq!(w, 1);
        assert_eq!(content, CellContent::Text(" \u{301}".into()));
    }

    #[test]
    fn made_visible_text_contains_no_control_characters() {
        let hostile: String = (0u32..0x2070).filter_map(char::from_u32).collect();
        let visible = make_visible(&hostile);
        assert!(!visible.chars().any(|c| c.is_control() || is_unprintable(c)));
    }
}
