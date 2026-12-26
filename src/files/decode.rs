//! Incremental decoding of file contents (design §5.6, D32, D33, A11).
//!
//! The decoder receives a file in chunks and builds the buffer text as it goes:
//!
//! - **Probe.** The first 8 KiB are held back until the encoding is known. A byte-order mark
//!   selects UTF-8, UTF-16LE, or UTF-16BE and is removed (and recorded as `bomb`). Otherwise a
//!   NUL byte in them makes the file binary (D33): ISO-8859-1, no line-ending detection.
//! - **Encoding.** Valid UTF-8 is read as UTF-8, with sequences split across chunk boundaries
//!   carried over. At the first invalid sequence the file is ISO-8859-1, which maps each byte to
//!   one character and so reads any file. The text decoded so far is converted in memory: valid
//!   UTF-8 maps back to exactly the bytes that were read, so nothing is read twice. UTF-16 that
//!   turns out to be malformed fails the decode, and the loader reads the file again without
//!   the byte-order mark, as Vim tries the next of its 'fileencodings'.
//! - **Line endings** (`fileformats=unix,dos`). While every line so far ends in CRLF, the CRs
//!   are removed. At the first bare LF the file is `unix`, and a CR is restored before every
//!   line break decoded so far, again in memory. A file without line breaks is `unix`.
//! - **Final line break.** The buffer stores lines joined by `\n`; a final line break is
//!   removed and recorded as `endofline`, as in Vim.

use encoding_rs::DecoderResult;
use ropey::{Rope, RopeBuilder};

use crate::core::buffer::{Encoding, FileMetadata, LineEnding};
use crate::core::text::Text;

/// The UTF-8 byte-order mark.
pub const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

/// How many bytes are examined for a byte-order mark and NUL bytes.
pub const PROBE_SIZE: usize = 8 * 1024;

/// The line-ending decision so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Eol {
    Undecided,
    Dos,
    Unix,
}

/// The result of decoding a whole file.
#[derive(Debug, Clone, PartialEq)]
pub struct Decoded {
    /// The text, without the final line break.
    pub text: Text,
    /// Encoding, line ending, and `endofline`. `read_only` and the fingerprint are left for
    /// the caller.
    pub metadata: FileMetadata,
}

/// How to decode a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DecodeOptions {
    /// Read the file byte for byte (`guru -b`): ISO-8859-1, no line-ending detection.
    pub binary: bool,
    /// Decode with this encoding instead of detecting one (`:e ++enc`).
    pub encoding: Option<Encoding>,
    /// Do not look for a byte-order mark: the file had one but did not decode with it.
    pub ignore_bom: bool,
}

/// Why a decode must be repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// The byte-order mark named UTF-16, but the data is not valid UTF-16.
    #[error("the file is not valid UTF-16")]
    MalformedUtf16,
    /// The encoding is not one the file service supports.
    #[error("unknown encoding {0}")]
    UnknownEncoding(&'static str),
}

/// Decodes a file incrementally; see the module documentation.
#[derive(Debug)]
pub struct Decoder {
    options: DecodeOptions,
    builder: RopeBuilder,
    encoding: Encoding,
    eol: Eol,
    pending_utf8: Vec<u8>,
    pending_cr: bool,
    /// The bytes held back until the encoding is chosen; `None` once it is.
    probe: Option<Vec<u8>>,
    /// The decoder for UTF-16 and named encodings.
    codec: Option<encoding_rs::Decoder>,
    bom: bool,
    binary: bool,
    conversion_error: bool,
    failed: Option<DecodeError>,
    /// The line breaks decoded so far.
    breaks: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

/// Decodes ISO-8859-1: each byte is the character with the same number.
fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

/// Names of ISO-8859-1, which Vim calls `latin1`. `encoding_rs` follows the WHATWG standard,
/// in which these names mean windows-1252 instead.
const LATIN1_NAMES: &[&str] = &[
    "latin1",
    "latin-1",
    "l1",
    "iso-8859-1",
    "iso8859-1",
    "iso_8859-1",
    "iso_8859-1:1987",
    "iso-ir-100",
    "ibm819",
    "cp819",
    "csisolatin1",
];

/// Names that Vim gives big-endian UTF-16 and UCS-2. In the WHATWG standard, `utf-16`,
/// `ucs-2`, and `unicode` mean little-endian UTF-16.
const UTF16BE_NAMES: &[&str] = &[
    "utf-16", "utf16", "utf-16be", "utf16be", "ucs-2", "ucs2", "ucs-2be", "ucs2be", "unicode",
];

/// Returns the encoding that `encoding` stands for: a [`Encoding::Named`] encoding that is
/// one of the others, such as `utf-8`, `utf-16le`, or `latin1` (by Vim's names), becomes
/// that one, so that it is read and written the same way.
pub(crate) fn normalize(encoding: Encoding) -> Encoding {
    let Encoding::Named(name) = encoding else {
        return encoding;
    };
    let label = name.trim();
    let named = |names: &[&str]| names.iter().any(|n| n.eq_ignore_ascii_case(label));
    if named(LATIN1_NAMES) {
        return Encoding::Latin1;
    }
    if named(UTF16BE_NAMES) {
        return Encoding::Utf16Be;
    }
    match encoding_rs::Encoding::for_label(label.as_bytes()) {
        Some(codec) if codec == encoding_rs::UTF_8 => Encoding::Utf8,
        Some(codec) if codec == encoding_rs::UTF_16LE => Encoding::Utf16Le,
        Some(codec) if codec == encoding_rs::UTF_16BE => Encoding::Utf16Be,
        _ => encoding,
    }
}

/// Returns the `encoding_rs` encoding for one of ours that it decodes. ISO-8859-1 is not one
/// of them (see [`LATIN1_NAMES`]). A named encoding that `encoding_rs` cannot also encode,
/// such as `replacement`, has none, so that a file is never read in one encoding and written
/// in another.
pub(crate) fn codec_for(encoding: Encoding) -> Option<&'static encoding_rs::Encoding> {
    match normalize(encoding) {
        Encoding::Utf16Le => Some(encoding_rs::UTF_16LE),
        Encoding::Utf16Be => Some(encoding_rs::UTF_16BE),
        Encoding::Named(name) => encoding_rs::Encoding::for_label(name.as_bytes())
            .filter(|codec| codec.output_encoding() == *codec),
        Encoding::Utf8 | Encoding::Latin1 => None,
    }
}

impl Decoder {
    /// Creates a decoder that detects the encoding.
    #[must_use]
    pub fn new() -> Self {
        Self::with_options(DecodeOptions::default())
    }

    /// Creates a decoder with options.
    #[must_use]
    pub fn with_options(options: DecodeOptions) -> Self {
        Self {
            options,
            builder: RopeBuilder::new(),
            encoding: Encoding::Utf8,
            eol: Eol::Undecided,
            pending_utf8: Vec::new(),
            pending_cr: false,
            probe: Some(Vec::new()),
            codec: None,
            bom: false,
            binary: false,
            conversion_error: false,
            failed: None,
            breaks: 0,
        }
    }

    /// The line breaks decoded so far: a reader that wants the first lines of a file can stop
    /// once it has them. The bytes held back to choose the encoding are not counted yet.
    #[must_use]
    pub fn line_breaks(&self) -> usize {
        self.breaks
    }

    /// Decodes the next chunk of the file.
    pub fn push(&mut self, chunk: &[u8]) {
        if self.failed.is_some() {
            return;
        }
        if let Some(probe) = self.probe.as_mut() {
            probe.extend_from_slice(chunk);
            if probe.len() >= PROBE_SIZE {
                self.decide();
            }
            return;
        }
        self.push_decided(chunk);
    }

    /// Chooses the encoding from the bytes probed so far, then decodes them.
    fn decide(&mut self) {
        let Some(probe) = self.probe.take() else {
            return;
        };
        let mut data: &[u8] = &probe;
        let bom = if self.options.ignore_bom || self.options.binary {
            None
        } else {
            encoding_rs::Encoding::for_bom(data)
        };
        let detected = bom.map(|(codec, len)| {
            let encoding = if codec == encoding_rs::UTF_16LE {
                Encoding::Utf16Le
            } else if codec == encoding_rs::UTF_16BE {
                Encoding::Utf16Be
            } else {
                Encoding::Utf8
            };
            (encoding, len)
        });
        match (self.options.encoding.map(normalize), detected) {
            // A byte-order mark that agrees with the requested encoding is removed.
            (Some(wanted), Some((found, len))) if wanted == found => {
                self.bom = true;
                data = data.get(len..).unwrap_or_default();
                self.encoding = wanted;
            }
            (Some(wanted), _) => self.encoding = wanted,
            (None, Some((found, len))) => {
                self.bom = true;
                data = data.get(len..).unwrap_or_default();
                self.encoding = found;
            }
            (None, None)
                if self.options.binary || data.iter().take(PROBE_SIZE).any(|&b| b == 0) =>
            {
                self.encoding = Encoding::Latin1;
                self.binary = true;
                self.eol = Eol::Unix;
            }
            (None, None) => {}
        }
        if let Encoding::Utf16Le | Encoding::Utf16Be | Encoding::Named(_) = self.encoding {
            match codec_for(self.encoding) {
                Some(codec) => self.codec = Some(codec.new_decoder_without_bom_handling()),
                None => {
                    let name = match self.encoding {
                        Encoding::Named(name) => name,
                        _ => "",
                    };
                    self.failed = Some(DecodeError::UnknownEncoding(name));
                    return;
                }
            }
        }
        self.push_decided(data);
    }

    fn push_decided(&mut self, chunk: &[u8]) {
        match self.encoding {
            Encoding::Latin1 => self.push_text(&latin1(chunk)),
            Encoding::Utf8 => self.push_utf8(chunk),
            Encoding::Utf16Le | Encoding::Utf16Be | Encoding::Named(_) => {
                self.push_codec(chunk, false);
            }
        }
    }

    fn push_utf8(&mut self, chunk: &[u8]) {
        let joined;
        let data: &[u8] = if self.pending_utf8.is_empty() {
            chunk
        } else {
            let mut buf = std::mem::take(&mut self.pending_utf8);
            buf.extend_from_slice(chunk);
            joined = buf;
            &joined
        };
        match std::str::from_utf8(data) {
            Ok(text) => self.push_text(text),
            Err(err) => {
                let (valid, rest) = data.split_at(err.valid_up_to());
                self.push_text(std::str::from_utf8(valid).unwrap_or_default());
                if err.error_len().is_none() {
                    // An incomplete sequence at the end: it may continue next chunk.
                    self.pending_utf8 = rest.to_vec();
                } else {
                    self.switch_to_latin1();
                    self.push_text(&latin1(rest));
                }
            }
        }
    }

    /// Decodes with `encoding_rs`: strictly for UTF-16, whose failure falls back to another
    /// encoding, and with replacement characters for a named encoding, recording the error.
    fn push_codec(&mut self, chunk: &[u8], last: bool) {
        let strict = matches!(self.encoding, Encoding::Utf16Le | Encoding::Utf16Be)
            && self.options.encoding.is_none();
        let Some(codec) = self.codec.as_mut() else {
            return;
        };
        let Some(capacity) = codec.max_utf8_buffer_length(chunk.len()) else {
            self.failed = Some(DecodeError::MalformedUtf16);
            return;
        };
        let mut out = String::with_capacity(capacity);
        if strict {
            let (result, _) = codec.decode_to_string_without_replacement(chunk, &mut out, last);
            if let DecoderResult::Malformed(..) | DecoderResult::OutputFull = result {
                self.failed = Some(DecodeError::MalformedUtf16);
                return;
            }
        } else {
            let (_, _, replaced) = codec.decode_to_string(chunk, &mut out, last);
            self.conversion_error |= replaced;
        }
        self.push_text(&out);
    }

    /// Finishes decoding.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] if the file must be read again with other options.
    pub fn finish(mut self) -> Result<Decoded, DecodeError> {
        if self.probe.is_some() {
            self.decide();
        }
        if self.codec.is_some() {
            self.push_codec(&[], true);
        }
        if let Some(error) = self.failed {
            return Err(error);
        }
        if !self.pending_utf8.is_empty() {
            // The file ended inside a UTF-8 sequence, so it is not UTF-8.
            let rest = std::mem::take(&mut self.pending_utf8);
            self.switch_to_latin1();
            self.push_text(&latin1(&rest));
        }
        if self.pending_cr {
            self.pending_cr = false;
            self.builder.append("\r");
        }
        let mut rope = self.builder.finish();
        let len = rope.len_chars();
        let end_of_line = len > 0 && rope.get_char(len - 1) == Some('\n');
        if end_of_line {
            // `try_remove` cannot fail for an in-bounds range; ignoring its result keeps the
            // decoder free of panics.
            let _ = rope.try_remove(len - 1..len);
        }
        Ok(Decoded {
            text: Text::from(rope),
            metadata: FileMetadata {
                encoding: self.encoding,
                line_ending: if self.eol == Eol::Dos {
                    LineEnding::Dos
                } else {
                    LineEnding::Unix
                },
                end_of_line,
                bom: self.bom,
                binary: self.binary,
                conversion_error: self.conversion_error,
                ..FileMetadata::default()
            },
        })
    }

    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            // An empty chunk says nothing about a pending CR.
            return;
        }
        let mut rest = text;
        if self.pending_cr {
            self.pending_cr = false;
            if let Some(after) = rest.strip_prefix('\n') {
                self.line_break(true);
                rest = after;
            } else {
                self.builder.append("\r");
            }
        }
        while let Some(i) = rest.find('\n') {
            let line = rest.get(..i).unwrap_or("");
            let (body, cr) = match line.strip_suffix('\r') {
                Some(body) => (body, true),
                None => (line, false),
            };
            self.builder.append(body);
            self.line_break(cr);
            rest = rest.get(i + 1..).unwrap_or("");
        }
        match rest.strip_suffix('\r') {
            Some(body) if self.eol != Eol::Unix => {
                self.builder.append(body);
                self.pending_cr = true;
            }
            _ => self.builder.append(rest),
        }
    }

    /// Records a line break, preceded by a CR or not.
    fn line_break(&mut self, cr: bool) {
        self.breaks += 1;
        match (self.eol, cr) {
            (Eol::Undecided, true) => {
                self.eol = Eol::Dos;
                self.builder.append("\n");
            }
            (Eol::Undecided, false) => {
                self.eol = Eol::Unix;
                self.builder.append("\n");
            }
            (Eol::Dos, true) | (Eol::Unix, false) => self.builder.append("\n"),
            (Eol::Dos, false) => {
                self.restore_crs();
                self.eol = Eol::Unix;
                self.builder.append("\n");
            }
            (Eol::Unix, true) => self.builder.append("\r\n"),
        }
    }

    /// Rebuilds the text so far with each line break as CRLF again: the file turned out to be
    /// `unix`, so the CRs removed while it looked like `dos` are ordinary text.
    fn restore_crs(&mut self) {
        let rope = self.take_rope();
        for chunk in rope.chunks() {
            let mut parts = chunk.split('\n');
            if let Some(first) = parts.next() {
                self.builder.append(first);
            }
            for part in parts {
                self.builder.append("\r\n");
                self.builder.append(part);
            }
        }
    }

    /// Re-decodes the text so far as ISO-8859-1. The UTF-8 bytes of the decoded text are the
    /// bytes that were read (minus any CRs removed before LFs, which ISO-8859-1 would remove
    /// the same way).
    fn switch_to_latin1(&mut self) {
        self.encoding = Encoding::Latin1;
        let rope = self.take_rope();
        if self.bom {
            // What looked like a UTF-8 byte-order mark is text, like the rest of the file.
            self.bom = false;
            self.builder.append(&latin1(UTF8_BOM));
        }
        for chunk in rope.chunks() {
            self.builder.append(&latin1(chunk.as_bytes()));
        }
    }

    fn take_rope(&mut self) -> Rope {
        std::mem::replace(&mut self.builder, RopeBuilder::new()).finish()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::buffer::SaveFormat;
    use proptest::prelude::*;

    /// The rules of design §5.6 applied to a whole file at once.
    fn reference(bytes: &[u8]) -> (String, FileMetadata) {
        let mut meta = FileMetadata::default();
        let utf16 = |codec: &'static encoding_rs::Encoding, rest: &[u8]| {
            codec
                .decode_without_bom_handling_and_without_replacement(rest)
                .map(std::borrow::Cow::into_owned)
        };
        let text = if let Some(rest) = bytes.strip_prefix(UTF8_BOM) {
            if let Ok(s) = std::str::from_utf8(rest) {
                meta.bom = true;
                s.to_string()
            } else {
                meta.encoding = Encoding::Latin1;
                latin1(bytes)
            }
        } else if let Some(t) = bytes
            .strip_prefix(b"\xff\xfe")
            .and_then(|rest| utf16(encoding_rs::UTF_16LE, rest))
        {
            (meta.bom, meta.encoding) = (true, Encoding::Utf16Le);
            t
        } else if let Some(t) = bytes
            .strip_prefix(b"\xfe\xff")
            .and_then(|rest| utf16(encoding_rs::UTF_16BE, rest))
        {
            (meta.bom, meta.encoding) = (true, Encoding::Utf16Be);
            t
        } else if bytes.iter().take(PROBE_SIZE).any(|&b| b == 0) {
            (meta.binary, meta.encoding) = (true, Encoding::Latin1);
            latin1(bytes)
        } else if let Ok(s) = std::str::from_utf8(bytes) {
            s.to_string()
        } else {
            meta.encoding = Encoding::Latin1;
            latin1(bytes)
        };
        let lf = text.matches('\n').count();
        let dos = !meta.binary && lf > 0 && text.matches("\r\n").count() == lf;
        let mut text = if dos {
            text.replace("\r\n", "\n")
        } else {
            text
        };
        let end_of_line = text.ends_with('\n');
        if end_of_line {
            text.pop();
        }
        let line_ending = if dos {
            LineEnding::Dos
        } else {
            LineEnding::Unix
        };
        meta.line_ending = line_ending;
        meta.end_of_line = end_of_line;
        (text, meta)
    }

    fn decode_with(
        bytes: &[u8],
        cuts: &[usize],
        options: DecodeOptions,
    ) -> Result<Decoded, DecodeError> {
        let mut decoder = Decoder::with_options(options);
        let mut start = 0;
        let mut points: Vec<usize> = cuts.iter().map(|c| c % (bytes.len() + 1)).collect();
        points.sort_unstable();
        for point in points.into_iter().chain(std::iter::once(bytes.len())) {
            decoder.push(bytes.get(start..point).unwrap_or_default());
            start = point.max(start);
        }
        decoder.finish()
    }

    /// Decodes as the loader does, reading malformed UTF-16 again without its BOM.
    pub(crate) fn decode_in_chunks(bytes: &[u8], cuts: &[usize]) -> (String, FileMetadata) {
        let decoded = match decode_with(bytes, cuts, DecodeOptions::default()) {
            Err(DecodeError::MalformedUtf16) => {
                let options = DecodeOptions {
                    ignore_bom: true,
                    ..DecodeOptions::default()
                };
                decode_with(bytes, cuts, options)
            }
            other => other,
        }
        .expect("the file decodes");
        (decoded.text.contents(), decoded.metadata)
    }

    #[test]
    fn fixtures_decode_as_vim_reads_them() {
        let cases: &[(&[u8], &str, LineEnding, bool)] = &[
            (b"", "", LineEnding::Unix, false),
            (b"\n", "", LineEnding::Unix, true),
            (b"a\nb\n", "a\nb", LineEnding::Unix, true),
            (b"a\r\nb\r\n", "a\nb", LineEnding::Dos, true),
            (b"a\r\nb", "a\nb", LineEnding::Dos, false),
            (b"a\r\nb\nc\r\n", "a\r\nb\nc\r", LineEnding::Unix, true),
            (b"stray\rcr\n", "stray\rcr", LineEnding::Unix, true),
            (b"no newline", "no newline", LineEnding::Unix, false),
            (b"a\r\nlast\r", "a\nlast\r", LineEnding::Dos, false),
        ];
        for (input, text, eol, end) in cases {
            let decoded = {
                let mut d = Decoder::new();
                d.push(input);
                d.finish().expect("decodes")
            };
            assert_eq!(decoded.text.contents(), *text, "{input:?}");
            assert_eq!(decoded.metadata.line_ending, *eol, "{input:?}");
            assert_eq!(decoded.metadata.end_of_line, *end, "{input:?}");
        }
    }

    #[test]
    fn line_breaks_are_counted_as_they_are_decoded() {
        let mut d = Decoder::new();
        // The probe holds the first bytes back.
        d.push(b"a\nb\n");
        assert_eq!(d.line_breaks(), 0);
        d.push(&b"x".repeat(PROBE_SIZE));
        assert_eq!(d.line_breaks(), 2);
        // A switch to ISO-8859-1, or to `unix` line endings, counts nothing again.
        d.push(b"\xff\r\nc\n");
        assert_eq!(d.line_breaks(), 4);
        let mut utf16 = Decoder::new();
        let mut bytes = vec![0xff, 0xfe];
        for c in "one\ntwo\n"
            .encode_utf16()
            .chain("z".repeat(PROBE_SIZE).encode_utf16())
        {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
        utf16.push(&bytes);
        assert_eq!(utf16.line_breaks(), 2);
    }

    #[test]
    fn invalid_utf8_late_in_the_file_switches_to_latin1() {
        let mut bytes = "héllo\r\n".repeat(1000).into_bytes();
        bytes.extend_from_slice(b"\xff\r\n");
        let (text, meta) = decode_in_chunks(&bytes, &[7, 100, 5000]);
        assert_eq!(meta.encoding, Encoding::Latin1);
        assert_eq!(meta.line_ending, LineEnding::Dos);
        assert!(text.starts_with("hÃ©llo\n"));
        assert!(text.ends_with('\u{ff}'));
    }

    #[test]
    fn a_utf8_sequence_split_across_chunks_stays_utf8() {
        let bytes = "a€b".as_bytes(); // € is three bytes
        for cut in 1..bytes.len() {
            let (text, meta) = decode_in_chunks(bytes, &[cut]);
            assert_eq!(
                (text.as_str(), meta.encoding),
                ("a€b", Encoding::Utf8),
                "cut {cut}"
            );
        }
    }

    #[test]
    fn an_empty_chunk_after_a_cr_keeps_it_pending() {
        let mut decoder = Decoder::new();
        decoder.push(b"\r");
        decoder.push(b"");
        decoder.push(b"\naa");
        let decoded = decoder.finish().expect("decodes");
        assert_eq!(decoded.text.contents(), "\naa");
        assert_eq!(decoded.metadata.line_ending, LineEnding::Dos);
    }

    #[test]
    fn a_file_ending_inside_a_sequence_is_latin1() {
        let (text, meta) = decode_in_chunks(b"ok\xe2\x82", &[]);
        assert_eq!(meta.encoding, Encoding::Latin1);
        assert_eq!(text, "ok\u{e2}\u{82}");
    }

    #[test]
    fn a_byte_order_mark_selects_the_encoding_and_is_removed() {
        let cases: &[(&[u8], Encoding, &str, LineEnding)] = &[
            (
                b"\xef\xbb\xbfa\r\nb\r\n",
                Encoding::Utf8,
                "a\nb",
                LineEnding::Dos,
            ),
            (b"\xff\xfea\0\n\0", Encoding::Utf16Le, "a", LineEnding::Unix),
            (
                b"\xfe\xff\0a\0\r\0\n",
                Encoding::Utf16Be,
                "a",
                LineEnding::Dos,
            ),
        ];
        for (bytes, encoding, text, eol) in cases {
            for cut in 0..bytes.len() {
                let (decoded, meta) = decode_in_chunks(bytes, &[cut]);
                assert_eq!(
                    (decoded.as_str(), meta.encoding, meta.bom, meta.line_ending),
                    (*text, *encoding, true, *eol),
                    "{bytes:?} cut at {cut}"
                );
            }
        }
    }

    #[test]
    fn malformed_utf16_is_read_again_without_its_bom() {
        // An unpaired surrogate after a UTF-16LE byte-order mark.
        let (text, meta) = decode_in_chunks(b"\xff\xfe\x00\xd8a", &[]);
        assert_eq!(meta.encoding, Encoding::Latin1);
        assert!(!meta.bom);
        assert_eq!(text, "\u{ff}\u{fe}\0\u{d8}a");
        // Not UTF-8 after a UTF-8 byte-order mark: the mark is text too.
        let (text, meta) = decode_in_chunks(b"\xef\xbb\xbf\xff", &[1]);
        assert_eq!((meta.encoding, meta.bom), (Encoding::Latin1, false));
        assert_eq!(text, "\u{ef}\u{bb}\u{bf}\u{ff}");
    }

    #[test]
    fn a_nul_in_the_first_8_kib_makes_the_file_binary() {
        let (text, meta) = decode_in_chunks(b"a\0b\r\nc\r\n", &[2]);
        assert!(meta.binary);
        assert_eq!(meta.encoding, Encoding::Latin1);
        assert_eq!(
            meta.line_ending,
            LineEnding::Unix,
            "no line-ending detection"
        );
        assert_eq!(text, "a\0b\r\nc\r");
        // Later NULs do not.
        let mut late = vec![b'x'; PROBE_SIZE];
        late.extend_from_slice(b"\0\n");
        let (_, meta) = decode_in_chunks(&late, &[100, PROBE_SIZE + 1]);
        assert!(!meta.binary);
        assert_eq!(meta.encoding, Encoding::Utf8);
    }

    #[test]
    fn the_binary_option_reads_byte_for_byte() {
        let options = DecodeOptions {
            binary: true,
            ..DecodeOptions::default()
        };
        let decoded = decode_with(b"\xef\xbb\xbf\xc3\xa9\r\n", &[], options).expect("decodes");
        assert_eq!(decoded.text.contents(), "\u{ef}\u{bb}\u{bf}\u{c3}\u{a9}\r");
        assert!(decoded.metadata.binary && !decoded.metadata.bom);
        assert!(decoded.metadata.end_of_line);
    }

    #[test]
    fn a_named_encoding_decodes_and_records_replacements() {
        let options = DecodeOptions {
            encoding: Some(Encoding::Named("Shift_JIS")),
            ..DecodeOptions::default()
        };
        let decoded = decode_with(b"\x82\xa0\n", &[1], options).expect("decodes");
        assert_eq!(decoded.text.contents(), "あ");
        assert!(!decoded.metadata.conversion_error);
        let decoded = decode_with(b"\x82\n", &[], options).expect("decodes");
        assert!(decoded.metadata.conversion_error);
        let unknown = DecodeOptions {
            encoding: Some(Encoding::Named("no-such-encoding")),
            ..DecodeOptions::default()
        };
        assert_eq!(
            decode_with(b"x", &[], unknown).err(),
            Some(DecodeError::UnknownEncoding("no-such-encoding"))
        );
    }

    #[test]
    fn named_encodings_that_are_ours_read_and_write_alike() {
        // Regression: `utf-16le` by name was read as UTF-16 but written as UTF-8.
        let named = |name: &'static str| DecodeOptions {
            encoding: Some(Encoding::Named(name)),
            ..DecodeOptions::default()
        };
        let decoded = decode_with(b"\xe9\0\n\0", &[1], named("UTF-16LE")).expect("decodes");
        assert_eq!(decoded.text.contents(), "é");
        assert_eq!(decoded.metadata.encoding, Encoding::Utf16Le);
        let format = SaveFormat {
            encoding: Encoding::Named("utf-16le"),
            final_newline: true,
            ..SaveFormat::default()
        };
        assert_eq!(
            super::super::encode::encode_all(&decoded.text, format),
            b"\xe9\0\n\0"
        );
        // Vim's `utf-16` is big-endian, where the WHATWG's is little-endian.
        let decoded = decode_with(b"\0\xe9", &[], named("utf-16")).expect("decodes");
        assert_eq!(decoded.text.contents(), "é");
        assert_eq!(decoded.metadata.encoding, Encoding::Utf16Be);
        // Vim's `latin1` is ISO-8859-1, where the WHATWG's is windows-1252.
        let decoded = decode_with(b"\x80", &[], named("latin1")).expect("decodes");
        assert_eq!(decoded.text.contents(), "\u{80}");
        assert_eq!(decoded.metadata.encoding, Encoding::Latin1);
        let decoded = decode_with(b"\xc3\xa9", &[], named("utf8")).expect("decodes");
        assert_eq!(decoded.metadata.encoding, Encoding::Utf8);
    }

    #[test]
    fn a_named_encoding_that_cannot_be_written_is_unknown() {
        // `encoding_rs` reads these as one replacement character and writes UTF-8.
        let options = DecodeOptions {
            encoding: Some(Encoding::Named("iso-2022-kr")),
            ..DecodeOptions::default()
        };
        assert_eq!(
            decode_with(b"x", &[], options).err(),
            Some(DecodeError::UnknownEncoding("iso-2022-kr"))
        );
        let format = SaveFormat {
            encoding: Encoding::Named("replacement"),
            ..SaveFormat::default()
        };
        assert!(super::super::encode::check(&Text::from("x"), &format).is_err());
    }

    /// Arbitrary file contents, with byte-order marks and NUL bytes now and then.
    pub(crate) fn arbitrary_file() -> impl Strategy<Value = Vec<u8>> {
        (
            prop_oneof![
                4 => Just(Vec::new()),
                1 => Just(UTF8_BOM.to_vec()),
                1 => Just(b"\xff\xfe".to_vec()),
                1 => Just(b"\xfe\xff".to_vec()),
            ],
            prop::collection::vec(
                prop_oneof![
                    Just(b'\r'),
                    Just(b'\n'),
                    Just(b'a'),
                    Just(0xc3),
                    Just(0xa9),
                    Just(0),
                    any::<u8>()
                ],
                0..300,
            ),
        )
            .prop_map(|(mut prefix, body)| {
                prefix.extend(body);
                prefix
            })
    }

    proptest! {
        #[test]
        fn chunked_decoding_matches_the_whole_file_rules(
            bytes in arbitrary_file(),
            cuts in prop::collection::vec(any::<usize>(), 0..6),
        ) {
            let (expected_text, expected_meta) = reference(&bytes);
            let (text, meta) = decode_in_chunks(&bytes, &cuts);
            prop_assert_eq!(text, expected_text);
            prop_assert_eq!(meta, expected_meta);
        }
    }
}
