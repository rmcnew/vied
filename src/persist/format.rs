//! The on-disk format of recovery data (design §5.7).
//!
//! A buffer's recovery directory holds a snapshot and a journal:
//!
//! - **Snapshot:** one line of JSON (the [`SnapshotHeader`]: format version, location,
//!   fingerprint of the file as read, owner process ID and host name, the sequence number of
//!   the last transaction it includes, and the length and BLAKE3 sum of the text), then the
//!   text itself, byte for byte. It is written from the rope's chunks, never as one string.
//! - **Journal:** newline-delimited JSON, one record per transaction:
//!   `{"seq":7,"edits":[[start,end,"text"],...],"sum":"<BLAKE3 hex>"}`. The sum covers the
//!   record's own bytes before `,"sum"` (with the closing brace), so a record is checked
//!   without re-encoding it. Edits are byte ranges in the text before the transaction.
//!
//! Replay applies the journal's records to the snapshot's text in sequence order, skipping
//! records the snapshot already includes, and stops at the first record that is torn, fails
//! its checksum, is out of sequence, or does not fit the text. What follows it is reported as
//! lost.

use std::io::{self, Write};

use contracts::{ensures, requires};
use serde::{Deserialize, Serialize};

use crate::core::buffer::Fingerprint;
use crate::core::event::{JournalRecord, LostEdits};
use crate::core::location::{EnvId, EnvPath, Location};
use crate::core::text::{ByteIdx, Edit, Text, Transaction};
use crate::core::violation;

/// The version of the format written.
pub const FORMAT_VERSION: u32 = 1;

/// The length of a BLAKE3 sum in hexadecimal.
const SUM_HEX: usize = 64;
/// What precedes the sum in a record.
const SUM_FIELD: &[u8] = b",\"sum\":\"";
/// The length of a record's tail: the sum field, the sum, and `"}`.
const RECORD_TAIL: usize = SUM_FIELD.len() + SUM_HEX + 2;

/// Why recovery data cannot be read or written.
#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    /// The snapshot's header is not valid.
    #[error("the snapshot's header is damaged")]
    Header,
    /// A newer guru wrote the data.
    #[error("it was written in format {0}, which this version of guru cannot read")]
    Version(u32),
    /// The snapshot is shorter or longer than its header says.
    #[error("the snapshot is incomplete")]
    Truncated,
    /// The snapshot's text does not match its checksum.
    #[error("the snapshot's checksum does not match its text")]
    Checksum,
    /// The snapshot's text is not UTF-8.
    #[error("the snapshot's text is not UTF-8")]
    NotUtf8,
    /// A record could not be encoded.
    #[error("could not encode a journal record: {0}")]
    Encode(#[from] serde_json::Error),
    /// A record has sequence number 0, which replay would skip.
    #[error("a journal record has sequence number 0")]
    Sequence,
}

/// The fingerprint of a file, as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredFingerprint {
    /// The size in bytes.
    pub size: u64,
    /// The modification time, in nanoseconds since the Unix epoch.
    pub modified: Option<i128>,
    /// The BLAKE3 hash of the contents, in hexadecimal.
    pub hash: Option<String>,
}

impl From<Fingerprint> for StoredFingerprint {
    fn from(fingerprint: Fingerprint) -> Self {
        Self {
            size: fingerprint.size,
            modified: fingerprint.modified,
            hash: fingerprint.hash.as_ref().map(|hash| to_hex(hash)),
        }
    }
}

impl StoredFingerprint {
    /// Converts back; a damaged hash is dropped, so the comparison falls back to size and
    /// time.
    #[must_use]
    pub fn to_fingerprint(&self) -> Fingerprint {
        Fingerprint {
            size: self.size,
            modified: self.modified,
            hash: self
                .hash
                .as_deref()
                .and_then(from_hex)
                .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok()),
        }
    }
}

/// The first line of a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotHeader {
    /// The format version.
    pub version: u32,
    /// The environment of the file: `local`, `ssh://[user@]host[:port]`, or
    /// `container://name`. Recovery data of remote files is stored locally (plan M7.5).
    pub env: String,
    /// The file's path, in hexadecimal (paths need not be UTF-8).
    pub path: String,
    /// The file as it was read.
    pub fingerprint: Option<StoredFingerprint>,
    /// The process that wrote the data.
    pub pid: u32,
    /// The host it ran on.
    pub host: String,
    /// The sequence number of the last transaction the text includes.
    pub seq: u64,
    /// The length of the text in bytes.
    pub bytes: u64,
    /// The BLAKE3 sum of the text, in hexadecimal.
    pub sum: String,
}

impl SnapshotHeader {
    /// The file the data belongs to, if the header names one this version knows.
    #[must_use]
    pub fn location(&self) -> Option<Location> {
        let env = self.env.parse::<EnvId>().ok()?;
        let path = EnvPath::new(from_hex(&self.path)?).ok()?;
        Some(Location { env, path })
    }
}

/// Who writes a snapshot and for which file.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotInfo {
    /// The file.
    pub location: Location,
    /// The file as it was read.
    pub fingerprint: Option<Fingerprint>,
    /// This process.
    pub pid: u32,
    /// This host.
    pub host: String,
}

/// The name of a location's recovery directory: the BLAKE3 hash of its environment and path
/// (D37), so that the name is stable across processes and reveals nothing about the path.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::location::{EnvPath, Location};
/// use guru::persist::format::location_key;
///
/// let key = location_key(&Location::local(EnvPath::new("/home/a/notes.txt")?));
/// assert_eq!(key.len(), 64);
/// assert_ne!(key, location_key(&Location::local(EnvPath::new("/home/a/other.txt")?)));
/// # Ok(())
/// # }
/// ```
#[must_use]
pub fn location_key(location: &Location) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(location.env.to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(location.path.as_bytes());
    hasher.finalize().to_hex().to_string()
}

/// Writes a snapshot of `text`, which includes the transactions up to `seq`.
///
/// # Errors
///
/// Returns the I/O error if writing fails.
pub fn write_snapshot(
    out: &mut impl Write,
    info: &SnapshotInfo,
    seq: u64,
    text: &Text,
) -> io::Result<()> {
    let mut hasher = blake3::Hasher::new();
    for chunk in text.chunks() {
        hasher.update(chunk.as_bytes());
    }
    let header = SnapshotHeader {
        version: FORMAT_VERSION,
        env: info.location.env.to_string(),
        path: to_hex(info.location.path.as_bytes()),
        fingerprint: info.fingerprint.map(StoredFingerprint::from),
        pid: info.pid,
        host: info.host.clone(),
        seq,
        bytes: u64::try_from(text.len_bytes()).unwrap_or(u64::MAX),
        sum: hasher.finalize().to_hex().to_string(),
    };
    serde_json::to_writer(&mut *out, &header)?;
    out.write_all(b"\n")?;
    for chunk in text.chunks() {
        out.write_all(chunk.as_bytes())?;
    }
    Ok(())
}

/// Reads a snapshot's header: its first line.
///
/// # Errors
///
/// Returns [`FormatError::Header`] if the line is not a header, and [`FormatError::Version`]
/// if a newer guru wrote it.
pub fn read_header(bytes: &[u8]) -> Result<SnapshotHeader, FormatError> {
    let end = bytes
        .iter()
        .position(|&b| b == b'\n')
        .ok_or(FormatError::Header)?;
    let line = bytes.get(..end).ok_or(FormatError::Header)?;
    let header: SnapshotHeader = serde_json::from_slice(line).map_err(|_| FormatError::Header)?;
    if header.version != FORMAT_VERSION {
        return Err(FormatError::Version(header.version));
    }
    Ok(header)
}

/// Reads a whole snapshot and checks its text.
///
/// # Errors
///
/// Returns a [`FormatError`] if the snapshot is damaged or of a newer format.
pub fn read_snapshot(bytes: &[u8]) -> Result<(SnapshotHeader, Text), FormatError> {
    let header = read_header(bytes)?;
    let start = bytes
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len(), |end| end + 1);
    let body = bytes.get(start..).ok_or(FormatError::Truncated)?;
    if u64::try_from(body.len()).ok() != Some(header.bytes) {
        return Err(FormatError::Truncated);
    }
    if blake3::hash(body).to_hex().as_str() != header.sum {
        return Err(FormatError::Checksum);
    }
    let text = std::str::from_utf8(body).map_err(|_| FormatError::NotUtf8)?;
    Ok((header, Text::from(text)))
}

#[derive(Serialize)]
struct RecordBody<'a> {
    seq: u64,
    edits: Vec<(u64, u64, &'a str)>,
}

/// A record as parsed; its `sum` is checked on the raw bytes before parsing.
#[derive(Deserialize)]
struct StoredRecord {
    seq: u64,
    edits: Vec<(u64, u64, String)>,
}

fn to_u64(offset: ByteIdx) -> u64 {
    u64::try_from(offset.get()).unwrap_or(u64::MAX)
}

/// Appends one journal record, with its newline, to `out`.
///
/// # Errors
///
/// Returns [`FormatError::Encode`] if the record cannot be encoded, and
/// [`FormatError::Sequence`] (in release builds, where the contract is not checked) if its
/// sequence number is 0.
///
/// # Panics
///
/// Panics in debug and test builds if the record's sequence number is 0 (contract violation):
/// replay would take it for a transaction the snapshot already includes, and skip it.
#[requires(record.seq > 0, "journal sequence numbers start at 1")]
pub fn encode_record(out: &mut Vec<u8>, record: &JournalRecord) -> Result<(), FormatError> {
    if record.seq == 0 {
        violation::report(
            "format::encode_record",
            "journal sequence numbers start at 1",
        );
        return Err(FormatError::Sequence);
    }
    let body = RecordBody {
        seq: record.seq,
        edits: record
            .transaction
            .edits()
            .iter()
            .map(|edit| {
                let range = edit.range();
                (to_u64(range.start), to_u64(range.end), edit.replacement())
            })
            .collect(),
    };
    let json = serde_json::to_vec(&body)?;
    let sum = blake3::hash(&json);
    // The body is an object, so it ends with `}`; the sum goes before it.
    let open = json.strip_suffix(b"}").unwrap_or(&json);
    out.extend_from_slice(open);
    out.extend_from_slice(SUM_FIELD);
    out.extend_from_slice(sum.to_hex().as_bytes());
    out.extend_from_slice(b"\"}\n");
    Ok(())
}

/// Decodes one record (without its newline), or returns `None` if it is damaged.
#[must_use]
pub fn decode_record(line: &[u8]) -> Option<(u64, Transaction)> {
    let split = line.len().checked_sub(RECORD_TAIL)?;
    let (open, tail) = line.split_at_checked(split)?;
    let sum = tail.strip_prefix(SUM_FIELD)?.strip_suffix(b"\"}")?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(open);
    hasher.update(b"}");
    if hasher.finalize().to_hex().as_bytes() != sum {
        return None;
    }
    let stored: StoredRecord = serde_json::from_slice(line).ok()?;
    let edits = stored
        .edits
        .into_iter()
        .map(|(start, end, text)| {
            let start = ByteIdx::new(usize::try_from(start).ok()?);
            let end = ByteIdx::new(usize::try_from(end).ok()?);
            Some(Edit::new(start..end, text))
        })
        .collect::<Option<Vec<_>>>()?;
    Some((stored.seq, Transaction::new(edits)))
}

/// The result of replaying a journal.
#[derive(Debug, Clone, PartialEq)]
pub struct Replay {
    /// The text after the records that could be applied.
    pub text: Text,
    /// The sequence number of the last transaction applied (or of the snapshot).
    pub seq: u64,
    /// What could not be applied, from the first damaged record on.
    pub lost: Option<LostEdits>,
}

/// Applies a journal's records to a snapshot's text. `base_seq` is the sequence number of the
/// last transaction the snapshot includes; records up to it are skipped (they remain when a
/// crash came between writing a new snapshot and emptying the journal).
#[must_use]
#[ensures(ret.seq >= base_seq, "a replay never goes back before its snapshot")]
pub fn replay(mut text: Text, base_seq: u64, journal: &[u8]) -> Replay {
    let mut seq = base_seq;
    let mut rest = journal;
    while !rest.is_empty() {
        let (line, next) = match rest.iter().position(|&b| b == b'\n') {
            Some(end) => (rest.get(..end), rest.get(end + 1..)),
            // A record without its newline was torn by a crash during the write.
            None => (None, None),
        };
        let applied = match line.and_then(decode_record) {
            Some((record_seq, _)) if record_seq <= seq => true,
            Some((record_seq, transaction)) if Some(record_seq) == seq.checked_add(1) => {
                transaction.validate(&text).is_ok() && text.apply(&transaction).is_ok() && {
                    seq = record_seq;
                    true
                }
            }
            _ => false,
        };
        match (applied, next) {
            (true, Some(next)) => rest = next,
            _ => {
                let records = rest.iter().filter(|&&b| b == b'\n').count()
                    + usize::from(rest.last() != Some(&b'\n'));
                return Replay {
                    text,
                    seq,
                    lost: Some(LostEdits {
                        records: u64::try_from(records).unwrap_or(u64::MAX),
                        bytes: u64::try_from(rest.len()).unwrap_or(u64::MAX),
                    }),
                };
            }
        }
    }
    Replay {
        text,
        seq,
        lost: None,
    }
}

fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        for nibble in [byte >> 4, byte & 0xf] {
            out.push(char::from(
                DIGITS.get(usize::from(nibble)).copied().unwrap_or(b'0'),
            ));
        }
    }
    out
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|&[high, low]| {
            let high = char::from(high).to_digit(16)?;
            let low = char::from(low).to_digit(16)?;
            u8::try_from(high * 16 + low).ok()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn info() -> SnapshotInfo {
        SnapshotInfo {
            location: Location::local(EnvPath::new(b"/home/a/n\xffotes".to_vec()).expect("path")),
            fingerprint: Some(Fingerprint {
                size: 12,
                modified: Some(1_765_000_000_123_456_789),
                hash: Some([7; 32]),
            }),
            pid: 42,
            host: "box".to_string(),
        }
    }

    fn record(seq: u64, edits: Vec<Edit>) -> JournalRecord {
        JournalRecord {
            seq,
            transaction: Transaction::new(edits),
        }
    }

    fn journal(records: &[JournalRecord]) -> Vec<u8> {
        let mut out = Vec::new();
        for record in records {
            encode_record(&mut out, record).expect("encodes");
        }
        out
    }

    fn snapshot(seq: u64, text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        write_snapshot(&mut out, &info(), seq, &Text::from(text)).expect("writes");
        out
    }

    #[test]
    fn a_snapshot_round_trips_with_its_location_and_fingerprint() {
        let bytes = snapshot(3, "héllo\nworld\r\n\0");
        let (header, text) = read_snapshot(&bytes).expect("reads");
        assert_eq!(text.contents(), "héllo\nworld\r\n\0");
        assert_eq!(header.seq, 3);
        assert_eq!(header.pid, 42);
        assert_eq!(header.location(), Some(info().location));
        assert_eq!(
            header.fingerprint.map(|f| f.to_fingerprint()),
            info().fingerprint
        );
    }

    #[test]
    fn remote_files_keep_their_environment_in_recovery_data() {
        for env in ["ssh://alice@build-01:2222", "container://dev"] {
            let mut info = info();
            info.location = Location::new(
                env.parse().expect("an environment"),
                EnvPath::new("/home/alice/notes.md").expect("path"),
            );
            let mut bytes = Vec::new();
            write_snapshot(&mut bytes, &info, 1, &Text::from("x")).expect("writes");
            let (header, _) = read_snapshot(&bytes).expect("reads");
            assert_eq!(header.env, env);
            assert_eq!(header.location(), Some(info.location.clone()));
            assert_ne!(
                location_key(&info.location),
                location_key(&Location::local(info.location.path.clone()))
            );
        }
    }

    #[test]
    fn hex_decoding_accepts_only_pairs_of_hex_digits() {
        let bytes = [0x00, 0x0f, 0xa5, 0xff];
        assert_eq!(from_hex(&to_hex(&bytes)), Some(bytes.to_vec()));
        assert_eq!(from_hex("A5ff"), Some(vec![0xa5, 0xff]));
        assert_eq!(from_hex(""), Some(Vec::new()));
        assert_eq!(from_hex("a5f"), None, "an odd number of digits");
        assert_eq!(
            from_hex("a5g0"),
            None,
            "a character that is not a hex digit"
        );
        assert_eq!(from_hex("+5"), None, "a sign is not a digit");
    }

    #[test]
    fn a_damaged_snapshot_is_refused() {
        let bytes = snapshot(1, "some text");
        let mut flipped = bytes.clone();
        if let Some(last) = flipped.last_mut() {
            *last ^= 1;
        }
        assert!(matches!(
            read_snapshot(&flipped),
            Err(FormatError::Checksum)
        ));
        let short = bytes.get(..bytes.len() - 1).expect("shorter");
        assert!(matches!(read_snapshot(short), Err(FormatError::Truncated)));
        assert!(matches!(
            read_snapshot(b"{not json\n"),
            Err(FormatError::Header)
        ));
        let newer =
            String::from_utf8(bytes)
                .expect("utf-8")
                .replacen("\"version\":1", "\"version\":9", 1);
        assert!(matches!(
            read_snapshot(newer.as_bytes()),
            Err(FormatError::Version(9))
        ));
    }

    #[test]
    fn records_carry_their_checksum_and_survive_any_text() {
        let tricky = "quote \" backslash \\ newline \n nul \0 sum\",\"sum\":\"x\"}";
        let records = [record(1, vec![Edit::insert(ByteIdx::new(0), tricky)])];
        let bytes = journal(&records);
        assert_eq!(bytes.iter().filter(|&&b| b == b'\n').count(), 1);
        let line = bytes.strip_suffix(b"\n").expect("newline");
        let (seq, transaction) = decode_record(line).expect("decodes");
        assert_eq!(seq, 1);
        assert_eq!(transaction, records[0].transaction);
        // One flipped byte anywhere fails the checksum.
        for at in 0..line.len() {
            let mut damaged = line.to_vec();
            if let Some(byte) = damaged.get_mut(at) {
                *byte ^= 0x20;
            }
            assert!(decode_record(&damaged).is_none(), "byte {at}");
        }
    }

    #[test]
    fn a_torn_final_record_loses_only_itself() {
        let records = [
            record(1, vec![Edit::insert(ByteIdx::new(0), "a")]),
            record(2, vec![Edit::insert(ByteIdx::new(1), "b")]),
        ];
        let mut bytes = journal(&records);
        let whole = bytes.len();
        bytes.extend_from_slice(&journal(&[record(
            3,
            vec![Edit::insert(ByteIdx::new(2), "c")],
        )]));
        bytes.truncate(whole + 10);
        let replayed = replay(Text::new(), 0, &bytes);
        assert_eq!(replayed.text.contents(), "ab");
        assert_eq!(replayed.seq, 2);
        assert_eq!(
            replayed.lost,
            Some(LostEdits {
                records: 1,
                bytes: 10
            })
        );
    }

    #[test]
    fn a_damaged_record_in_the_middle_reports_what_follows_as_lost() {
        let records: Vec<_> = (1..=4)
            .map(|seq| {
                let at = usize::try_from(seq - 1).expect("small");
                record(seq, vec![Edit::insert(ByteIdx::new(at), "x")])
            })
            .collect();
        let mut bytes = journal(&records);
        let lines: Vec<usize> = bytes
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == b'\n')
            .map(|(i, _)| i)
            .collect();
        // Damage the second record.
        let second = lines.first().copied().expect("lines") + 5;
        if let Some(byte) = bytes.get_mut(second) {
            *byte = b'#';
        }
        let lost_bytes = bytes.len() - (lines.first().copied().expect("lines") + 1);
        let replayed = replay(Text::new(), 0, &bytes);
        assert_eq!(replayed.text.contents(), "x");
        assert_eq!(
            replayed.lost,
            Some(LostEdits {
                records: 3,
                bytes: u64::try_from(lost_bytes).expect("small"),
            })
        );
    }

    #[test]
    fn records_the_snapshot_includes_are_skipped_and_gaps_stop_the_replay() {
        let records = [
            record(4, vec![Edit::insert(ByteIdx::new(0), "old")]),
            record(5, vec![Edit::insert(ByteIdx::new(0), "new ")]),
            record(7, vec![Edit::insert(ByteIdx::new(0), "gap ")]),
        ];
        let replayed = replay(Text::from("base"), 4, &journal(&records));
        assert_eq!(replayed.text.contents(), "new base");
        assert_eq!(replayed.seq, 5);
        assert_eq!(replayed.lost.map(|l| l.records), Some(1));
    }

    #[test]
    fn a_record_that_does_not_fit_the_text_stops_the_replay() {
        // A range beyond the text, and one that splits a character: neither may reach the rope.
        for edit in [
            Edit::delete(ByteIdx::new(2)..ByteIdx::new(99)),
            Edit::insert(ByteIdx::new(1), "x"),
        ] {
            let replayed = replay(Text::from("é"), 0, &journal(&[record(1, vec![edit])]));
            assert_eq!(replayed.text.contents(), "é");
            assert_eq!(replayed.lost.map(|l| l.records), Some(1));
        }
    }

    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "contracts are checked only with debug assertions"
    )]
    #[should_panic(expected = "journal sequence numbers start at 1")]
    fn a_record_numbered_zero_violates_the_contract() {
        let _ = encode_record(&mut Vec::new(), &record(0, Vec::new()));
    }

    /// Picks a character boundary of `text` from a random number.
    fn boundary(text: &Text, pick: usize) -> usize {
        let contents = text.contents();
        let boundaries: Vec<usize> = contents
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(contents.len()))
            .collect();
        boundaries
            .get(pick % boundaries.len())
            .copied()
            .unwrap_or(0)
    }

    proptest! {
        #[test]
        fn replaying_a_journal_reproduces_the_final_text(
            start in "[a-zé\n]{0,40}",
            steps in proptest::collection::vec(
                (any::<usize>(), 0usize..6, "[a-z€\n]{0,5}", any::<bool>()),
                0..40,
            ),
        ) {
            let base = Text::from(start.as_str());
            let mut text = base.clone();
            let mut records = Vec::new();
            for (seq, (pick, len, insert, two)) in (1u64..).zip(steps) {
                let first = boundary(&text, pick);
                let end = boundary(&text, pick.wrapping_add(len)).max(first);
                let mut edits = vec![Edit::new(ByteIdx::new(first)..ByteIdx::new(end), insert)];
                if two && end < text.len_bytes() {
                    edits.push(Edit::insert(ByteIdx::new(text.len_bytes()), "!"));
                }
                let transaction = Transaction::new(edits);
                prop_assert!(transaction.validate(&text).is_ok());
                text.apply(&transaction).expect("applies");
                records.push(JournalRecord { seq, transaction });
            }
            // Journaled in batches of any size; the boundaries make no difference.
            let replayed = replay(base, 0, &journal(&records));
            prop_assert_eq!(replayed.lost, None);
            prop_assert_eq!(replayed.text.contents(), text.contents());
            prop_assert_eq!(replayed.seq, u64::try_from(records.len()).expect("small"));
        }
    }
}
