//! `file:` URIs for the paths of an environment: language servers name documents by URI.
//!
//! A path is a sequence of bytes (design G3), so each byte outside the unreserved characters
//! of RFC 3986 and `/` is percent-encoded, and decoding gives the bytes back exactly. Only
//! `file:` URIs with an empty or `localhost` authority name paths; anything else from a
//! server is rejected.

use std::str::FromStr;

use lsp_types::Uri;

use crate::core::location::EnvPath;

/// Returns `true` for the bytes a path keeps as they are in a URI.
fn is_kept(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/')
}

/// The `file:` URI of a path. Every byte is kept (unreserved characters and `/`) or
/// percent-encoded, so the text is always a valid URI; `None` would mean that the URI parser
/// disagrees, and the document is then not sent to a server.
///
/// # Examples
///
/// ```
/// use vied::core::location::EnvPath;
/// use vied::core::lsp::uri::{path_to_uri, uri_to_path};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let path = EnvPath::new("/src/a b#é.rs")?;
/// let uri = path_to_uri(&path).ok_or("no URI")?;
/// assert_eq!(uri.as_str(), "file:///src/a%20b%23%C3%A9.rs");
/// assert_eq!(uri_to_path(&uri), Some(path));
/// # Ok(())
/// # }
/// ```
#[must_use]
pub fn path_to_uri(path: &EnvPath) -> Option<Uri> {
    let mut text = String::from("file://");
    for &byte in path.as_bytes() {
        if is_kept(byte) {
            text.push(char::from(byte));
        } else {
            text.push_str(&format!("%{byte:02X}"));
        }
    }
    Uri::from_str(&text).ok()
}

/// The path a `file:` URI names, or `None` if it is not a `file:` URI with an empty or
/// `localhost` authority, its path is not absolute, or a percent sign is not followed by two
/// hex digits.
#[must_use]
pub fn uri_to_path(uri: &Uri) -> Option<EnvPath> {
    let text = uri.as_str();
    let rest = text
        .strip_prefix("file://")
        .or_else(|| text.strip_prefix("FILE://"))?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') || rest.contains(['?', '#']) {
        return None;
    }
    let mut bytes = Vec::with_capacity(rest.len());
    let mut iter = rest.bytes();
    while let Some(byte) = iter.next() {
        if byte == b'%' {
            let high = iter.next().and_then(|b| char::from(b).to_digit(16))?;
            let low = iter.next().and_then(|b| char::from(b).to_digit(16))?;
            bytes.push(u8::try_from(high * 16 + low).ok()?);
        } else {
            bytes.push(byte);
        }
    }
    EnvPath::new(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn uri(text: &str) -> Uri {
        Uri::from_str(text).expect("a valid URI")
    }

    #[test]
    fn servers_uris_name_paths() {
        assert_eq!(
            uri_to_path(&uri("file:///a/b%20c")),
            Some(EnvPath::new("/a/b c").expect("absolute"))
        );
        assert_eq!(
            uri_to_path(&uri("file://localhost/x")),
            Some(EnvPath::new("/x").expect("absolute"))
        );
        // Lowercase hex digits, as some servers write them.
        assert_eq!(
            uri_to_path(&uri("file:///%c3%a9")),
            Some(EnvPath::new("/é").expect("absolute"))
        );
    }

    #[test]
    fn uris_that_name_no_local_path_are_rejected() {
        for text in [
            "https://example.com/a",
            "file://host/a",
            "untitled:Untitled-1",
            "file:///a?query",
            "relative/path",
        ] {
            assert_eq!(uri_to_path(&uri(text)), None, "{text}");
        }
    }

    #[test]
    fn non_utf8_paths_keep_their_bytes() {
        let path = EnvPath::new(b"/a\xff\x80".to_vec()).expect("absolute");
        let uri = path_to_uri(&path).expect("a URI");
        assert_eq!(uri.as_str(), "file:///a%FF%80");
        assert_eq!(uri_to_path(&uri), Some(path));
    }

    proptest! {
        #[test]
        fn any_path_converts_back(name in proptest::collection::vec(1u8..=255, 1..20)) {
            let mut bytes = b"/d/".to_vec();
            bytes.extend(name.into_iter().filter(|&b| b != b'/'));
            if let Ok(path) = EnvPath::new(bytes) {
                let uri = path_to_uri(&path);
                prop_assert!(uri.is_some());
                prop_assert_eq!(uri.and_then(|u| uri_to_path(&u)), Some(path));
            }
        }
    }
}
