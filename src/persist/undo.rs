//! Undo files (design §5.4, §18, plan M9.1, Q5).
//!
//! A file's undo tree is kept in `$XDG_STATE_HOME/guru/undo/<key>`, where the key is the
//! BLAKE3 hash of the file's location ([`location_key`]). An undo file is a magic number
//! ([`UNDO_MAGIC`]), the format version as four big-endian bytes ([`UNDO_VERSION`]), and then
//! JSON: the location, the BLAKE3 hash of the file's contents as they were written, and the
//! tree.
//!
//! The tree is written when the whole buffer is written to its file, and read when the file
//! is read again. It is used only if the hash of the contents read is the hash it was written
//! with, and if [`UndoTree::validate`] finds every change applies to the text; otherwise the
//! undo file is removed and the editor says why (`:help undo-persistence`). An undo file
//! written by a newer guru is left alone.
//!
//! Like recovery data, undo files have mode 0600 in a directory of mode 0700, and are never
//! read through a symbolic link. They are written to a temporary file of this process's own,
//! synced, and renamed into place, so that a crash never leaves half an undo file and two
//! instances never write the same temporary file.

use std::fs;
use std::io;
use std::path::Path;

use contracts::*;
use serde::{Deserialize, Serialize};

use super::format::location_key;
use super::store;
use crate::core::event::{UndoLoad, UndoRead, UndoSave};
use crate::core::undo::{UndoTree, UndoTreeError};

/// The bytes an undo file starts with.
pub const UNDO_MAGIC: &[u8; 8] = b"GURUUNDO";

/// The format version of undo files.
pub const UNDO_VERSION: u32 = 1;

/// The largest undo file written or read, in bytes. A longer history is not kept.
pub const UNDO_FILE_LIMIT: u64 = 256 * 1024 * 1024;

/// The length of the magic number and the version.
const HEADER_LEN: usize = UNDO_MAGIC.len() + 4;

/// Why an undo file could not be written or used.
#[derive(Debug, thiserror::Error)]
pub enum UndoFileError {
    /// The file does not start with the magic number.
    #[error("it is not a guru undo file")]
    NotUndoFile,
    /// The file was written by a newer guru.
    #[error("it was written by a newer version of guru (format {version})")]
    Newer {
        /// The file's format version.
        version: u32,
    },
    /// The JSON could not be read or written.
    #[error("its contents are damaged: {0}")]
    Json(#[from] serde_json::Error),
    /// The tree does not fit the text.
    #[error("its history does not fit the text: {0}")]
    Tree(#[from] UndoTreeError),
    /// The history is larger than [`UNDO_FILE_LIMIT`].
    #[error("the undo history is larger than {limit} bytes")]
    TooLarge {
        /// The limit.
        limit: u64,
    },
    /// Reading or writing failed.
    #[error("could not {action}: {source}")]
    Io {
        /// What was being done.
        action: &'static str,
        /// The cause.
        #[source]
        source: io::Error,
    },
}

fn io_error(action: &'static str) -> impl FnOnce(io::Error) -> UndoFileError {
    move |source| UndoFileError::Io { action, source }
}

#[derive(Serialize)]
struct UndoFileOut<'a> {
    location: String,
    hash: String,
    tree: &'a UndoTree,
}

#[derive(Deserialize)]
struct UndoFileIn {
    location: String,
    hash: String,
    tree: UndoTree,
}

/// An undo file's contents, as [`decode`] reads them.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedUndo {
    /// The location it was written for, as text.
    pub location: String,
    /// The BLAKE3 hash of the contents it was written with, in hexadecimal.
    pub hash: String,
    /// The tree, not yet checked against any text.
    pub tree: UndoTree,
}

/// Encodes an undo file.
///
/// # Errors
///
/// Returns [`UndoFileError::Json`] if the tree cannot be encoded, and
/// [`UndoFileError::TooLarge`] if the result is larger than `limit`.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use std::time::Duration;
/// use guru::core::location::{EnvPath, Location};
/// use guru::core::undo::UndoTree;
/// use guru::persist::undo::{UNDO_MAGIC, decode, encode};
///
/// let location = Location::local(EnvPath::new("/home/a/notes.txt")?);
/// let tree = UndoTree::new(Duration::from_secs(5));
/// let bytes = encode(&location, &[7; 32], &tree, u64::MAX)?;
/// assert!(bytes.starts_with(UNDO_MAGIC));
/// let decoded = decode(&bytes)?;
/// assert_eq!(decoded.location, "/home/a/notes.txt");
/// assert_eq!(decoded.tree, tree);
/// # Ok(())
/// # }
/// ```
#[ensures(
    ret.as_ref().map_or(true, |bytes| bytes.starts_with(UNDO_MAGIC)
        && u64::try_from(bytes.len()).is_ok_and(|len| len <= limit)),
    "an encoded undo file starts with the magic number and is within the limit"
)]
pub fn encode(
    location: &crate::core::location::Location,
    hash: &[u8; 32],
    tree: &UndoTree,
    limit: u64,
) -> Result<Vec<u8>, UndoFileError> {
    let mut bytes = Vec::with_capacity(HEADER_LEN + 4096);
    bytes.extend_from_slice(UNDO_MAGIC);
    bytes.extend_from_slice(&UNDO_VERSION.to_be_bytes());
    serde_json::to_writer(
        &mut bytes,
        &UndoFileOut {
            location: location.to_string(),
            hash: hex(hash),
            tree,
        },
    )?;
    if u64::try_from(bytes.len()).map_or(true, |len| len > limit) {
        return Err(UndoFileError::TooLarge { limit });
    }
    Ok(bytes)
}

/// Decodes an undo file. The tree is not checked against any text: see
/// [`UndoTree::validate`].
///
/// # Errors
///
/// Returns [`UndoFileError::NotUndoFile`] if the magic number is missing,
/// [`UndoFileError::Newer`] for a later format version, and [`UndoFileError::Json`] if the
/// JSON is damaged.
pub fn decode(bytes: &[u8]) -> Result<DecodedUndo, UndoFileError> {
    let rest = bytes
        .strip_prefix(UNDO_MAGIC.as_slice())
        .ok_or(UndoFileError::NotUndoFile)?;
    let (version, json) = rest
        .split_first_chunk::<4>()
        .ok_or(UndoFileError::NotUndoFile)?;
    let version = u32::from_be_bytes(*version);
    if version > UNDO_VERSION {
        return Err(UndoFileError::Newer { version });
    }
    if version == 0 {
        return Err(UndoFileError::NotUndoFile);
    }
    let file: UndoFileIn = serde_json::from_slice(json)?;
    Ok(DecodedUndo {
        location: file.location,
        hash: file.hash,
        tree: file.tree,
    })
}

/// Writes a buffer's undo file into `dir`, creating `dir` if needed; a tree with nothing to
/// undo removes the file's undo file instead.
///
/// # Errors
///
/// Returns [`UndoFileError::TooLarge`] for a history larger than `limit`, and
/// [`UndoFileError::Io`] if the directory or file cannot be written.
pub fn save(dir: &Path, save: &UndoSave, limit: u64) -> Result<(), UndoFileError> {
    if save.tree.is_empty() {
        // Nothing to undo: an older undo file would no longer match the file. Never removed
        // through a directory that is a link or another user's (review M9 H-4).
        if !store::check_dir(dir).map_err(io_error("open the undo directory"))? {
            return Ok(());
        }
        return match fs::remove_file(dir.join(location_key(&save.location))) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(io_error("remove the undo file")(error))
            }
            _ => Ok(()),
        };
    }
    let bytes = encode(&save.location, &save.hash, &save.tree, limit)?;
    store::create_dir(dir).map_err(io_error("create the undo directory"))?;
    store::write_private(dir, &location_key(&save.location), &bytes)
        .map_err(io_error("write the undo file"))
}

/// Reads a buffer's undo file from `dir` and checks it against the text just read. An undo
/// file that cannot be used is removed, unless a newer guru wrote it. Nothing is read through
/// a directory that is a symbolic link or another user's.
#[must_use]
pub fn load(dir: &Path, load: &UndoLoad, limit: u64) -> UndoRead {
    match store::check_dir(dir) {
        Ok(true) => {}
        Ok(false) => return UndoRead::None,
        Err(error) => {
            return UndoRead::Unusable(io_error("open the undo directory")(error).to_string());
        }
    }
    let path = dir.join(location_key(&load.location));
    let bytes = match store::read(&path, limit) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return UndoRead::None,
        Err(error) => {
            // A file over the limit is a regular file of the user's (the read checked): it is
            // removed like any other that cannot be used, so that it is not read again.
            if error.kind() == io::ErrorKind::FileTooLarge {
                remove(&path);
            }
            return UndoRead::Unusable(io_error("read the undo file")(error).to_string());
        }
    };
    let outcome = decode(&bytes).and_then(|decoded| {
        if decoded.location != load.location.to_string() {
            // Another file's, by a hash collision: never this file's history.
            return Ok(None);
        }
        if decoded.hash != hex(&load.hash) {
            return Ok(Some(UndoRead::Mismatch));
        }
        decoded.tree.validate(&load.text)?;
        Ok(Some(UndoRead::Restored(Box::new(decoded.tree))))
    });
    let read = match outcome {
        Ok(None) => return UndoRead::None,
        Ok(Some(read)) => read,
        Err(UndoFileError::Newer { .. }) => return UndoRead::Newer,
        Err(error) => UndoRead::Unusable(error.to_string()),
    };
    if !matches!(read, UndoRead::Restored(_)) {
        remove(&path);
    }
    read
}

/// Removes an undo file that cannot be used.
fn remove(path: &Path) {
    if let Err(error) = fs::remove_file(path)
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), %error, "could not remove an undo file");
    }
}

/// Lowercase hexadecimal.
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use super::*;
    use crate::core::buffer::{BufferId, Revision};
    use crate::core::location::{EnvPath, Location};
    use crate::core::text::{ByteIdx, Edit, Position, Text, Transaction};

    fn location(path: &str) -> Location {
        Location::local(EnvPath::new(path).expect("path"))
    }

    /// A tree with two changes to "abc", and the text after them.
    fn history() -> (UndoTree, Text) {
        let mut text = Text::from("abc\n");
        let mut tree = UndoTree::new(Duration::from_secs(100));
        for (at, insert) in [(3, "d"), (0, "x")] {
            let change = text
                .apply(&Transaction::single(Edit::insert(ByteIdx::new(at), insert)))
                .expect("applies");
            tree.record(&change, Position::default(), Duration::from_secs(200));
            tree.commit(1000);
        }
        tree.mark_saved();
        (tree, text)
    }

    fn request(location: &Location, hash: [u8; 32], text: &Text) -> UndoLoad {
        UndoLoad {
            buffer: BufferId::default(),
            revision: Revision::default(),
            location: location.clone(),
            hash,
            text: text.clone(),
        }
    }

    #[test]
    fn an_undo_file_round_trips_with_mode_0600() -> Result<(), UndoFileError> {
        let tmp = tempfile::tempdir().map_err(io_error("make a directory"))?;
        let dir = tmp.path().join("undo");
        let (tree, text) = history();
        let file = location("/home/a/notes.txt");
        save(
            &dir,
            &UndoSave {
                location: file.clone(),
                hash: [1; 32],
                tree: tree.clone(),
            },
            UNDO_FILE_LIMIT,
        )?;
        let path = dir.join(location_key(&file));
        let mode = |p: &Path| fs::metadata(p).map(|m| m.permissions().mode() & 0o777);
        assert_eq!(mode(&path).ok(), Some(0o600));
        assert_eq!(mode(&dir).ok(), Some(0o700));
        let names: Vec<_> = fs::read_dir(&dir)
            .map_err(io_error("list"))?
            .filter_map(Result::ok)
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 1, "no temporary file is left: {names:?}");
        match load(&dir, &request(&file, [1; 32], &text), UNDO_FILE_LIMIT) {
            UndoRead::Restored(restored) => assert_eq!(*restored, tree),
            other => panic!("expected the tree, found {other:?}"),
        }
        Ok(())
    }

    #[test]
    fn a_hash_mismatch_discards_the_undo_file() -> Result<(), UndoFileError> {
        let tmp = tempfile::tempdir().map_err(io_error("make a directory"))?;
        let dir = tmp.path().join("undo");
        let (tree, text) = history();
        let file = location("/a");
        let entry = UndoSave {
            location: file.clone(),
            hash: [1; 32],
            tree,
        };
        save(&dir, &entry, UNDO_FILE_LIMIT)?;
        assert_eq!(
            load(&dir, &request(&file, [2; 32], &text), UNDO_FILE_LIMIT),
            UndoRead::Mismatch
        );
        assert!(!dir.join(location_key(&file)).exists());
        assert_eq!(
            load(&dir, &request(&file, [1; 32], &text), UNDO_FILE_LIMIT),
            UndoRead::None
        );
        Ok(())
    }

    #[test]
    fn a_tree_that_does_not_fit_the_text_is_discarded() -> Result<(), UndoFileError> {
        let tmp = tempfile::tempdir().map_err(io_error("make a directory"))?;
        let dir = tmp.path().join("undo");
        let (tree, _) = history();
        let file = location("/a");
        let entry = UndoSave {
            location: file.clone(),
            hash: [1; 32],
            tree,
        };
        save(&dir, &entry, UNDO_FILE_LIMIT)?;
        let read = load(
            &dir,
            &request(&file, [1; 32], &Text::from("")),
            UNDO_FILE_LIMIT,
        );
        assert!(matches!(read, UndoRead::Unusable(_)), "{read:?}");
        assert!(!dir.join(location_key(&file)).exists());
        Ok(())
    }

    #[test]
    fn version_and_magic_mismatches_are_reported() -> Result<(), UndoFileError> {
        let (tree, text) = history();
        let file = location("/a");
        let mut bytes = encode(&file, &[1; 32], &tree, UNDO_FILE_LIMIT)?;
        let newer = (UNDO_VERSION + 1).to_be_bytes();
        bytes[UNDO_MAGIC.len()..HEADER_LEN].copy_from_slice(&newer);
        assert!(matches!(
            decode(&bytes),
            Err(UndoFileError::Newer { version }) if version == UNDO_VERSION + 1
        ));
        assert!(matches!(
            decode(b"GURUUND"),
            Err(UndoFileError::NotUndoFile)
        ));
        assert!(matches!(
            decode(b"GURUUNDO\0\0\0\x01{"),
            Err(UndoFileError::Json(_))
        ));
        // A newer guru's undo file stays for it.
        let tmp = tempfile::tempdir().map_err(io_error("make a directory"))?;
        let dir = tmp.path().join("undo");
        store::create_dir(&dir).map_err(io_error("create"))?;
        store::write_private(&dir, &location_key(&file), &bytes).map_err(io_error("write"))?;
        assert_eq!(
            load(&dir, &request(&file, [1; 32], &text), UNDO_FILE_LIMIT),
            UndoRead::Newer
        );
        assert!(dir.join(location_key(&file)).exists());
        Ok(())
    }

    #[test]
    fn a_history_over_the_limit_is_not_written() {
        let (tree, _) = history();
        let error = encode(&location("/a"), &[1; 32], &tree, 16).expect_err("too large");
        assert!(matches!(error, UndoFileError::TooLarge { limit: 16 }));
    }

    #[test]
    fn a_linked_undo_directory_is_never_used() -> Result<(), UndoFileError> {
        // Regression (review M9 H-4): reads and removals followed a link in the undo
        // directory's place.
        let tmp = tempfile::tempdir().map_err(io_error("make a directory"))?;
        let elsewhere = tmp.path().join("elsewhere");
        let (tree, text) = history();
        let file = location("/a");
        let entry = UndoSave {
            location: file.clone(),
            hash: [1; 32],
            tree,
        };
        save(&elsewhere, &entry, UNDO_FILE_LIMIT)?;
        let dir = tmp.path().join("undo");
        std::os::unix::fs::symlink(&elsewhere, &dir).map_err(io_error("link"))?;
        let read = load(&dir, &request(&file, [1; 32], &text), UNDO_FILE_LIMIT);
        assert!(matches!(read, UndoRead::Unusable(_)), "{read:?}");
        let read = load(&dir, &request(&file, [2; 32], &text), UNDO_FILE_LIMIT);
        assert!(matches!(read, UndoRead::Unusable(_)), "{read:?}");
        let empty = UndoSave {
            tree: UndoTree::new(Duration::ZERO),
            ..entry.clone()
        };
        assert!(save(&dir, &empty, UNDO_FILE_LIMIT).is_err());
        assert!(save(&dir, &entry, UNDO_FILE_LIMIT).is_err());
        assert!(elsewhere.join(location_key(&file)).exists(), "left alone");
        Ok(())
    }

    #[test]
    fn a_loose_undo_directory_is_made_private_and_a_missing_one_is_not_made() {
        let tmp = tempfile::tempdir().expect("a directory");
        let dir = tmp.path().join("undo");
        let (_, text) = history();
        let file = location("/a");
        assert_eq!(
            load(&dir, &request(&file, [1; 32], &text), UNDO_FILE_LIMIT),
            UndoRead::None
        );
        let empty = UndoSave {
            location: file.clone(),
            hash: [1; 32],
            tree: UndoTree::new(Duration::ZERO),
        };
        assert!(save(&dir, &empty, UNDO_FILE_LIMIT).is_ok());
        assert!(!dir.exists());
        fs::create_dir(&dir).expect("made");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).expect("loosened");
        assert_eq!(
            load(&dir, &request(&file, [1; 32], &text), UNDO_FILE_LIMIT),
            UndoRead::None
        );
        let mode = fs::metadata(&dir).map(|m| m.permissions().mode() & 0o777);
        assert_eq!(mode.ok(), Some(0o700));
    }

    #[test]
    fn an_undo_file_over_the_limit_is_removed() -> Result<(), UndoFileError> {
        // Regression (review M9 H-4): it stayed, and every read of the file reported it again.
        let tmp = tempfile::tempdir().map_err(io_error("make a directory"))?;
        let dir = tmp.path().join("undo");
        let (tree, text) = history();
        let file = location("/a");
        let entry = UndoSave {
            location: file.clone(),
            hash: [1; 32],
            tree,
        };
        save(&dir, &entry, UNDO_FILE_LIMIT)?;
        let read = load(&dir, &request(&file, [1; 32], &text), 16);
        assert!(matches!(read, UndoRead::Unusable(_)), "{read:?}");
        assert!(!dir.join(location_key(&file)).exists());
        Ok(())
    }

    #[test]
    fn another_files_undo_file_is_ignored() -> Result<(), UndoFileError> {
        let tmp = tempfile::tempdir().map_err(io_error("make a directory"))?;
        let dir = tmp.path().join("undo");
        let (tree, text) = history();
        let bytes = encode(&location("/other"), &[1; 32], &tree, UNDO_FILE_LIMIT)?;
        store::create_dir(&dir).map_err(io_error("create"))?;
        let file = location("/a");
        store::write_private(&dir, &location_key(&file), &bytes).map_err(io_error("write"))?;
        assert_eq!(
            load(&dir, &request(&file, [1; 32], &text), UNDO_FILE_LIMIT),
            UndoRead::None
        );
        Ok(())
    }
}
