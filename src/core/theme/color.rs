//! Colors and their downsampling to what the terminal can show (design §8.4, NFR-9).

use std::fmt;

/// A color in a theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Color {
    /// The terminal's default color (Vim's `NONE`).
    Reset,
    /// A color of the terminal's palette: 0 to 15 are the 16 ANSI colors, which the user's
    /// terminal settings decide; 16 to 255 are xterm's fixed 256-color palette.
    Indexed(u8),
    /// A true color.
    Rgb(u8, u8, u8),
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Color::Reset => f.write_str("NONE"),
            Color::Indexed(n) => write!(f, "{n}"),
            Color::Rgb(r, g, b) => write!(f, "#{r:02x}{g:02x}{b:02x}"),
        }
    }
}

/// How many colors the terminal shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum ColorDepth {
    /// The 16 ANSI colors (NFR-9's minimum).
    #[default]
    Ansi16,
    /// xterm's 256 colors.
    Indexed256,
    /// 24-bit color.
    TrueColor,
}

impl ColorDepth {
    /// Detects the depth from the terminal's environment: true color when `COLORTERM` says
    /// `truecolor` or `24bit`, 256 colors when `TERM` mentions `256color`, else 16.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::theme::ColorDepth;
    ///
    /// assert_eq!(ColorDepth::detect(Some("truecolor"), Some("xterm")), ColorDepth::TrueColor);
    /// assert_eq!(ColorDepth::detect(None, Some("screen-256color")), ColorDepth::Indexed256);
    /// assert_eq!(ColorDepth::detect(None, Some("linux")), ColorDepth::Ansi16);
    /// ```
    #[must_use]
    pub fn detect(colorterm: Option<&str>, term: Option<&str>) -> Self {
        let colorterm = colorterm.unwrap_or_default().to_ascii_lowercase();
        if colorterm == "truecolor" || colorterm == "24bit" {
            return ColorDepth::TrueColor;
        }
        let term = term.unwrap_or_default().to_ascii_lowercase();
        if term.contains("256color") || term.contains("truecolor") || term.contains("direct") {
            ColorDepth::Indexed256
        } else {
            ColorDepth::Ansi16
        }
    }

    /// The color closest to `color` that the depth shows.
    #[must_use]
    pub fn downsample(self, color: Color) -> Color {
        match (self, color) {
            (ColorDepth::TrueColor, c) | (_, c @ Color::Reset) => c,
            (ColorDepth::Indexed256, Color::Rgb(r, g, b)) => Color::Indexed(nearest_256(r, g, b)),
            (ColorDepth::Indexed256, c @ Color::Indexed(_)) => c,
            (ColorDepth::Ansi16, c @ Color::Indexed(0..=15)) => c,
            (ColorDepth::Ansi16, Color::Indexed(n)) => {
                let (r, g, b) = xterm_rgb(n);
                Color::Indexed(nearest_ansi(r, g, b))
            }
            (ColorDepth::Ansi16, Color::Rgb(r, g, b)) => Color::Indexed(nearest_ansi(r, g, b)),
        }
    }
}

/// xterm's default values of the 16 ANSI colors, which downsampling to 16 colors assumes.
const ANSI: [(u8, u8, u8); 16] = [
    (0, 0, 0),
    (205, 0, 0),
    (0, 205, 0),
    (205, 205, 0),
    (0, 0, 238),
    (205, 0, 205),
    (0, 205, 205),
    (229, 229, 229),
    (127, 127, 127),
    (255, 0, 0),
    (0, 255, 0),
    (255, 255, 0),
    (92, 92, 255),
    (255, 0, 255),
    (0, 255, 255),
    (255, 255, 255),
];

/// The levels of each channel in xterm's 6×6×6 color cube.
const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

/// The RGB value of an xterm palette entry.
#[must_use]
pub fn xterm_rgb(index: u8) -> (u8, u8, u8) {
    match index {
        0..=15 => ANSI.get(usize::from(index)).copied().unwrap_or((0, 0, 0)),
        16..=231 => {
            let n = index - 16;
            let level = |i: u8| CUBE.get(usize::from(i)).copied().unwrap_or(0);
            (level(n / 36), level((n / 6) % 6), level(n % 6))
        }
        232..=255 => {
            let v = 8 + 10 * (index - 232);
            (v, v, v)
        }
    }
}

/// Squared distance between two colors, weighted for how the eye sees them ("redmean").
fn distance(a: (u8, u8, u8), b: (u8, u8, u8)) -> u32 {
    let mean = (u32::from(a.0) + u32::from(b.0)) / 2;
    let dr = u32::from(a.0.abs_diff(b.0));
    let dg = u32::from(a.1.abs_diff(b.1));
    let db = u32::from(a.2.abs_diff(b.2));
    (((512 + mean) * dr * dr) >> 8) + 4 * dg * dg + (((767 - mean) * db * db) >> 8)
}

/// The xterm palette entry from 16 to 255 closest to a color; the first 16 are left out,
/// since the user's terminal settings change them.
fn nearest_256(r: u8, g: u8, b: u8) -> u8 {
    (16..=255u8)
        .min_by_key(|&i| distance(xterm_rgb(i), (r, g, b)))
        .unwrap_or(16)
}

/// The ANSI color closest to a color.
fn nearest_ansi(r: u8, g: u8, b: u8) -> u8 {
    (0..16u8)
        .min_by_key(|&i| distance(xterm_rgb(i), (r, g, b)))
        .unwrap_or(7)
}

/// Vim's color names (`:help cterm-colors`), as ANSI colors. Case does not matter.
pub(super) fn named(name: &str) -> Option<Color> {
    let index = match name.to_ascii_lowercase().as_str() {
        "none" | "reset" => return Some(Color::Reset),
        "black" => 0,
        "darkred" => 1,
        "darkgreen" => 2,
        "darkyellow" | "brown" => 3,
        "darkblue" => 4,
        "darkmagenta" => 5,
        "darkcyan" => 6,
        "gray" | "grey" | "lightgray" | "lightgrey" => 7,
        "darkgray" | "darkgrey" => 8,
        "red" | "lightred" => 9,
        "green" | "lightgreen" => 10,
        "yellow" | "lightyellow" => 11,
        "blue" | "lightblue" => 12,
        "magenta" | "lightmagenta" => 13,
        "cyan" | "lightcyan" => 14,
        "white" => 15,
        _ => return None,
    };
    Some(Color::Indexed(index))
}

/// Parses `#rrggbb`.
pub(super) fn hex(text: &str) -> Option<Color> {
    let digits = text.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |i: usize| {
        digits
            .get(i..i + 2)
            .and_then(|d| u8::from_str_radix(d, 16).ok())
    };
    Some(Color::Rgb(channel(0)?, channel(2)?, channel(4)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Downsampling to 256 colors: the cube and the gray ramp, never the ANSI colors.
    #[test]
    fn the_256_color_downsampling_table() {
        let table: &[((u8, u8, u8), u8)] = &[
            ((0, 0, 0), 16),
            ((255, 255, 255), 231),
            ((255, 0, 0), 196),
            ((0, 255, 0), 46),
            ((0, 0, 255), 21),
            ((95, 135, 175), 67),
            ((128, 128, 128), 244),
            ((8, 8, 8), 232),
            ((238, 238, 238), 255),
            ((30, 31, 34), 234),
            ((0xa3, 0xc9, 0x7f), 150),
        ];
        for &((r, g, b), expected) in table {
            assert_eq!(
                ColorDepth::Indexed256.downsample(Color::Rgb(r, g, b)),
                Color::Indexed(expected),
                "#{r:02x}{g:02x}{b:02x}"
            );
        }
    }

    /// Downsampling to 16 colors, from true colors and from the 256-color palette.
    #[test]
    fn the_16_color_downsampling_table() {
        let table: &[(Color, u8)] = &[
            (Color::Rgb(0, 0, 0), 0),
            (Color::Rgb(200, 0, 0), 1),
            (Color::Rgb(250, 10, 10), 9),
            (Color::Rgb(0, 200, 0), 2),
            (Color::Rgb(0, 0, 230), 4),
            (Color::Rgb(230, 230, 230), 7),
            (Color::Rgb(255, 255, 255), 15),
            (Color::Rgb(120, 120, 120), 8),
            (Color::Rgb(0, 200, 200), 6),
            (Color::Indexed(196), 9),
            (Color::Indexed(231), 15),
            (Color::Indexed(16), 0),
            (Color::Indexed(244), 8),
            (Color::Indexed(5), 5),
        ];
        for &(color, expected) in table {
            assert_eq!(
                ColorDepth::Ansi16.downsample(color),
                Color::Indexed(expected),
                "{color}"
            );
        }
    }

    #[test]
    fn reset_and_lower_depths_are_kept() {
        for depth in [
            ColorDepth::Ansi16,
            ColorDepth::Indexed256,
            ColorDepth::TrueColor,
        ] {
            assert_eq!(depth.downsample(Color::Reset), Color::Reset);
        }
        assert_eq!(
            ColorDepth::TrueColor.downsample(Color::Rgb(1, 2, 3)),
            Color::Rgb(1, 2, 3)
        );
        assert_eq!(
            ColorDepth::Indexed256.downsample(Color::Indexed(3)),
            Color::Indexed(3)
        );
    }

    #[test]
    fn the_palette_and_names() {
        assert_eq!(xterm_rgb(16), (0, 0, 0));
        assert_eq!(xterm_rgb(196), (255, 0, 0));
        assert_eq!(xterm_rgb(232), (8, 8, 8));
        assert_eq!(xterm_rgb(255), (238, 238, 238));
        assert_eq!(named("DarkBlue"), Some(Color::Indexed(4)));
        assert_eq!(named("NONE"), Some(Color::Reset));
        assert_eq!(named("chartreuse"), None);
        assert_eq!(hex("#0a0B0c"), Some(Color::Rgb(10, 11, 12)));
        assert_eq!(hex("#abc"), None);
        assert_eq!(hex("123456"), None);
    }

    #[test]
    fn depth_detection() {
        let cases = [
            (
                Some("truecolor"),
                Some("xterm-256color"),
                ColorDepth::TrueColor,
            ),
            (Some("24bit"), None, ColorDepth::TrueColor),
            (Some("yes"), Some("xterm-256color"), ColorDepth::Indexed256),
            (None, Some("xterm-direct"), ColorDepth::Indexed256),
            (None, Some("xterm"), ColorDepth::Ansi16),
            (None, None, ColorDepth::Ansi16),
        ];
        for (colorterm, term, expected) in cases {
            assert_eq!(
                ColorDepth::detect(colorterm, term),
                expected,
                "{colorterm:?} {term:?}"
            );
        }
    }
}
