//! The OSC 52 escape sequence, which puts text on the terminal's clipboard (design §6.5).
//!
//! The event loop writes these sequences through the ratatui backend between frames, so
//! nothing else writes to the terminal (AGENTS §8.4). Zellij and tmux (with its
//! `set-clipboard` option on) accept the plain sequence from programs in their panes.

use crate::core::event::ClipboardSelection;

pub use crate::core::editor::{
    OSC52_PAYLOAD_LIMIT as PAYLOAD_LIMIT, osc52_encoded_len as encoded_len,
};

/// Builds the sequence that sets `selection` to `text`, or `None` if its payload would exceed
/// [`PAYLOAD_LIMIT`].
///
/// # Examples
///
/// ```
/// use guru::core::event::ClipboardSelection;
/// use guru::ui::osc52::sequence;
///
/// assert_eq!(
///     sequence(ClipboardSelection::Clipboard, "hi").as_deref(),
///     Some("\u{1b}]52;c;aGk=\u{7}"),
/// );
/// ```
#[must_use]
pub fn sequence(selection: ClipboardSelection, text: &str) -> Option<String> {
    if encoded_len(text.len()) > PAYLOAD_LIMIT {
        return None;
    }
    let target = match selection {
        ClipboardSelection::Clipboard => 'c',
        ClipboardSelection::Primary => 'p',
    };
    Some(format!("\x1b]52;{target};{}\x07", base64(text.as_bytes())))
}

/// Standard base64 with padding (RFC 4648).
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(encoded_len(bytes.len()));
    for chunk in bytes.chunks(3) {
        let b = [
            chunk.first().copied().unwrap_or(0),
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                let index = usize::try_from((n >> (18 - 6 * i)) & 63).unwrap_or(0);
                out.push(char::from(ALPHABET.get(index).copied().unwrap_or(b'A')));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (input, expected) in cases {
            assert_eq!(base64(input.as_bytes()), expected, "{input}");
        }
    }

    #[test]
    fn primary_uses_p_and_large_payloads_are_refused() {
        assert_eq!(
            sequence(ClipboardSelection::Primary, "x").as_deref(),
            Some("\x1b]52;p;eA==\x07")
        );
        let big = "x".repeat(PAYLOAD_LIMIT / 4 * 3 + 1);
        assert_eq!(sequence(ClipboardSelection::Clipboard, &big), None);
        let fits = "x".repeat(PAYLOAD_LIMIT / 4 * 3);
        assert!(sequence(ClipboardSelection::Clipboard, &fits).is_some());
    }
}
