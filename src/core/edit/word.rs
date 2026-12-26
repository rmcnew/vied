//! Character classes for word motions and text objects (`:help word`, `:help iskeyword`).
//!
//! A word is a run of characters of one class. Blanks (space, tab, the end of a line, and
//! Unicode spaces) are class 0. For characters below 256, `iskeyword` decides between word
//! characters (class 2) and punctuation (class 1). Above 255, Vim's table of Unicode classes
//! applies: punctuation is 1, emoji 3, and scripts such as CJK, Hiragana, and Hangul have
//! classes of their own, so `w` stops where the script changes. Most other characters are
//! word characters. With `W`, every non-blank is class 1.

/// The class of a blank.
pub const BLANK: u32 = 0;
/// The class of punctuation (and of every non-blank for `W`).
pub const PUNCTUATION: u32 = 1;
/// The class of word characters.
pub const WORD: u32 = 2;
/// The class of emoji.
pub const EMOJI: u32 = 3;

/// Vim's table of Unicode character classes (`utf_class()`), as sorted, non-overlapping
/// ranges.
const CLASSES: &[(u32, u32, u32)] = &[
    (0x037e, 0x037e, 1),
    (0x0387, 0x0387, 1),
    (0x055a, 0x055f, 1),
    (0x0589, 0x0589, 1),
    (0x05be, 0x05be, 1),
    (0x05c0, 0x05c0, 1),
    (0x05c3, 0x05c3, 1),
    (0x05f3, 0x05f4, 1),
    (0x060c, 0x060c, 1),
    (0x061b, 0x061b, 1),
    (0x061f, 0x061f, 1),
    (0x066a, 0x066d, 1),
    (0x06d4, 0x06d4, 1),
    (0x0700, 0x070d, 1),
    (0x0964, 0x0965, 1),
    (0x0970, 0x0970, 1),
    (0x0df4, 0x0df4, 1),
    (0x0e4f, 0x0e4f, 1),
    (0x0e5a, 0x0e5b, 1),
    (0x0f04, 0x0f12, 1),
    (0x0f3a, 0x0f3d, 1),
    (0x0f85, 0x0f85, 1),
    (0x104a, 0x104f, 1),
    (0x10fb, 0x10fb, 1),
    (0x1361, 0x1368, 1),
    (0x166d, 0x166e, 1),
    (0x1680, 0x1680, 0),
    (0x169b, 0x169c, 1),
    (0x16eb, 0x16ed, 1),
    (0x1735, 0x1736, 1),
    (0x17d4, 0x17dc, 1),
    (0x1800, 0x180a, 1),
    (0x2000, 0x200b, 0),
    (0x200c, 0x2027, 1),
    (0x2028, 0x2029, 0),
    (0x202a, 0x202e, 1),
    (0x202f, 0x202f, 0),
    (0x2030, 0x205e, 1),
    (0x205f, 0x205f, 0),
    (0x2060, 0x206f, 1),
    (0x2070, 0x207f, 0x2070),
    (0x2080, 0x2094, 0x2080),
    (0x20a0, 0x27ff, 1),
    (0x2800, 0x28ff, 0x2800),
    (0x2900, 0x2998, 1),
    (0x29d8, 0x29db, 1),
    (0x29fc, 0x29fd, 1),
    (0x2e00, 0x2e7f, 1),
    (0x3000, 0x3000, 0),
    (0x3001, 0x3020, 1),
    (0x3030, 0x3030, 1),
    (0x303d, 0x303d, 1),
    (0x3040, 0x309f, 0x3040),
    (0x30a0, 0x30ff, 0x30a0),
    (0x3300, 0x9fff, 0x4e00),
    (0xac00, 0xd7a3, 0xac00),
    (0xf900, 0xfaff, 0x4e00),
    (0xfd3e, 0xfd3f, 1),
    (0xfe30, 0xfe6b, 1),
    (0xff00, 0xff0f, 1),
    (0xff1a, 0xff20, 1),
    (0xff3b, 0xff40, 1),
    (0xff5b, 0xff65, 1),
    (0x1d000, 0x1d24f, 1),
    (0x1d400, 0x1d7ff, 1),
    (0x1f000, 0x1f2ff, 1),
    (0x1f300, 0x1f9ff, 1),
    (0x20000, 0x2a6df, 0x4e00),
    (0x2a700, 0x2b73f, 0x4e00),
    (0x2b740, 0x2b81f, 0x4e00),
    (0x2f800, 0x2fa1f, 0x4e00),
];

/// Emoji ranges (class 3), approximating Vim's `emoji_all` table by Unicode block.
const EMOJI_RANGES: &[(u32, u32)] = &[
    (0x00a9, 0x00a9),
    (0x00ae, 0x00ae),
    (0x203c, 0x203c),
    (0x2049, 0x2049),
    (0x2122, 0x2122),
    (0x2139, 0x2139),
    (0x2194, 0x2199),
    (0x21a9, 0x21aa),
    (0x231a, 0x231b),
    (0x2328, 0x2328),
    (0x23cf, 0x23cf),
    (0x23e9, 0x23f3),
    (0x23f8, 0x23fa),
    (0x24c2, 0x24c2),
    (0x25aa, 0x25ab),
    (0x25b6, 0x25b6),
    (0x25c0, 0x25c0),
    (0x25fb, 0x25fe),
    (0x2600, 0x27bf),
    (0x2934, 0x2935),
    (0x2b05, 0x2b07),
    (0x2b1b, 0x2b1c),
    (0x2b50, 0x2b50),
    (0x2b55, 0x2b55),
    (0x3030, 0x3030),
    (0x303d, 0x303d),
    (0x3297, 0x3297),
    (0x3299, 0x3299),
    (0x1f004, 0x1f004),
    (0x1f0cf, 0x1f0cf),
    (0x1f170, 0x1f251),
    (0x1f300, 0x1f64f),
    (0x1f680, 0x1f6ff),
    (0x1f7e0, 0x1f7eb),
    (0x1f90c, 0x1f9ff),
    (0x1fa70, 0x1faff),
];

/// Which characters below 256 are word characters, from `iskeyword` (`:help isfname` for
/// the syntax: comma-separated characters, decimal codes, ranges, `@` for letters, and `^`
/// to exclude).
///
/// # Examples
///
/// ```
/// use guru::core::edit::word::Keywords;
///
/// let keywords = Keywords::parse("@,48-57,_,192-255");
/// assert!(keywords.contains('a'));
/// assert!(keywords.contains('_'));
/// assert!(!keywords.contains('-'));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Keywords {
    table: [bool; 256],
}

impl Default for Keywords {
    fn default() -> Self {
        Self::parse("@,48-57,_,192-255")
    }
}

impl Keywords {
    /// Parses an `iskeyword` value; invalid items are ignored.
    #[must_use]
    pub fn parse(spec: &str) -> Self {
        let mut table = [false; 256];
        for raw in split_items(spec) {
            let (exclude, item) = match raw.strip_prefix('^') {
                Some(rest) if !rest.is_empty() => (true, rest),
                _ => (false, raw),
            };
            let range = if item == "@" {
                None
            } else if let Some((a, b)) = item
                .split_once('-')
                .filter(|(a, b)| !a.is_empty() && !b.is_empty())
            {
                parse_code(a).zip(parse_code(b))
            } else {
                parse_code(item).map(|c| (c, c))
            };
            match range {
                None if item == "@" => {
                    for c in 0..=255u8 {
                        if c.is_ascii_alphabetic() {
                            table[usize::from(c)] = !exclude;
                        }
                    }
                }
                Some((a, b)) if a <= b => {
                    for c in a..=b.min(255) {
                        if let Some(slot) = table.get_mut(c as usize) {
                            *slot = !exclude;
                        }
                    }
                }
                _ => {}
            }
        }
        Self { table }
    }

    /// Returns `true` if `c` is a keyword character. Characters above 255 are, unless Vim's
    /// Unicode table says otherwise (see [`class`]).
    #[must_use]
    pub fn contains(&self, c: char) -> bool {
        match u8::try_from(u32::from(c)) {
            Ok(byte) => self.table[usize::from(byte)],
            Err(_) => class(Some(c), false, self) >= WORD,
        }
    }
}

/// Splits on commas; a comma right after another comma (or at the start) is the character
/// itself.
fn split_items(spec: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut start = 0;
    let bytes = spec.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b',' && i > start {
            items.push(&spec[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    if start < spec.len() {
        items.push(&spec[start..]);
    }
    items
}

fn parse_code(item: &str) -> Option<u32> {
    if !item.is_empty() && item.bytes().all(|b| b.is_ascii_digit()) {
        return item.parse().ok();
    }
    let mut chars = item.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Some(u32::from(c)),
        _ => None,
    }
}

/// Returns the class of `c` (`None` at the end of a line), as Vim's `cls()` does; `big`
/// makes every non-blank class 1, for `W`, `B`, `E`, and `gE`.
#[must_use]
pub fn class(c: Option<char>, big: bool, keywords: &Keywords) -> u32 {
    let class = match c {
        None | Some(' ' | '\t' | '\u{a0}') => BLANK,
        Some(c) => match u8::try_from(u32::from(c)) {
            Ok(byte) if keywords.table[usize::from(byte)] => WORD,
            Ok(0) => BLANK,
            Ok(_) => PUNCTUATION,
            Err(_) => unicode_class(u32::from(c)),
        },
    };
    if big && class != BLANK {
        PUNCTUATION
    } else {
        class
    }
}

fn unicode_class(c: u32) -> u32 {
    if EMOJI_RANGES.iter().any(|(a, b)| (*a..=*b).contains(&c)) {
        return EMOJI;
    }
    match CLASSES.binary_search_by(|(first, last, _)| {
        if *last < c {
            std::cmp::Ordering::Less
        } else if *first > c {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    }) {
        Ok(i) => CLASSES.get(i).map_or(WORD, |(_, _, class)| *class),
        Err(_) => WORD,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_follow_vim() {
        let k = Keywords::default();
        assert_eq!(class(Some('a'), false, &k), WORD);
        assert_eq!(class(Some('é'), false, &k), WORD);
        assert_eq!(class(Some('.'), false, &k), PUNCTUATION);
        assert_eq!(class(Some(' '), false, &k), BLANK);
        assert_eq!(class(None, false, &k), BLANK);
        assert_eq!(class(Some('.'), true, &k), PUNCTUATION);
        assert_eq!(class(Some('a'), true, &k), PUNCTUATION);
        assert_eq!(class(Some('漢'), false, &k), 0x4e00);
        assert_eq!(class(Some('か'), false, &k), 0x3040);
        assert_eq!(class(Some('😀'), false, &k), EMOJI);
        assert_eq!(class(Some('\u{3000}'), false, &k), BLANK);
        assert_eq!(class(Some('—'), false, &k), PUNCTUATION);
        assert_eq!(class(Some('ж'), false, &k), WORD);
    }

    #[test]
    fn iskeyword_parses_ranges_letters_and_exclusions() {
        let k = Keywords::parse("@,48-57,_,-,^a");
        assert!(k.contains('b'));
        assert!(!k.contains('a'));
        assert!(k.contains('5'));
        assert!(k.contains('-'));
        let k = Keywords::parse("@,,");
        assert!(k.contains(','));
        let k = Keywords::parse("a-c");
        assert!(k.contains('b') && !k.contains('d'));
    }
}
