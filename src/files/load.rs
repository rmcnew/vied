//! Reading a file into buffer text (design §5.6, A11).

use std::time::SystemTime;

use bytes::Bytes;
use futures::StreamExt;
use tokio_util::sync::CancellationToken;

use super::decode::{DecodeError, DecodeOptions, Decoded, Decoder};
use crate::core::buffer::Fingerprint;
use crate::core::event::{LoadFailure, LoadFailureKind, LoadedFile};
use crate::env::{EnvError, EnvErrorKind, EnvHandle, EnvPath, FileKind, FileStat};

/// How many decoded chunks may wait for the decoder thread.
const DECODE_QUEUE: usize = 8;

/// Progress is reported each time this many more bytes have been read.
const PROGRESS_STEP: u64 = 1024 * 1024;

/// One mebibyte, the unit of `[files] max_file_size_mib`.
pub const MIB: u64 = 1024 * 1024;

/// The largest file guru reads unless configured otherwise: 1024 MiB.
pub const DEFAULT_MAX_FILE_SIZE: u64 = 1024 * MIB;

/// The default of `[files] hash_limit_mib`: files up to this size are hashed.
pub const DEFAULT_HASH_LIMIT: u64 = 64 * MIB;

/// Why a file could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// The file does not exist.
    #[error("\"{path}\" does not exist")]
    NotFound {
        /// The file.
        path: EnvPath,
    },
    /// The path is a directory.
    #[error("\"{path}\" is a directory")]
    IsDirectory {
        /// The path.
        path: EnvPath,
    },
    /// The file is a device, socket, or pipe.
    #[error("\"{path}\" is not a regular file")]
    NotAFile {
        /// The path.
        path: EnvPath,
    },
    /// The file changed during two reads in a row.
    #[error("\"{path}\" kept changing while being read")]
    KeptChanging {
        /// The file.
        path: EnvPath,
    },
    /// The file is larger than the limit.
    #[error("\"{path}\" is larger than the {} MiB limit", .limit / MIB)]
    TooLarge {
        /// The file.
        path: EnvPath,
        /// The limit in bytes.
        limit: u64,
    },
    /// The environment failed.
    #[error(transparent)]
    Env(#[from] EnvError),
    /// The load was cancelled.
    #[error("loading was cancelled")]
    Cancelled,
    /// The decoder thread failed.
    #[error("the decoder stopped unexpectedly")]
    Decoder,
    /// The encoding requested is not supported.
    #[error("unknown encoding {name}")]
    UnknownEncoding {
        /// The encoding's name.
        name: &'static str,
    },
}

impl LoadError {
    /// Converts the error into the form the core shows.
    #[must_use]
    pub fn to_failure(&self) -> LoadFailure {
        if let LoadError::TooLarge { limit, .. } = self {
            return LoadFailure {
                kind: LoadFailureKind::TooLarge,
                detail: format!(
                    "it is larger than the {} MiB limit (`max_file_size_mib` in [files])",
                    limit / MIB
                ),
            };
        }
        let kind = match self {
            LoadError::NotFound { .. } => LoadFailureKind::NotFound,
            LoadError::IsDirectory { .. } => LoadFailureKind::IsDirectory,
            LoadError::KeptChanging { .. } => LoadFailureKind::KeptChanging,
            LoadError::Env(e) if e.kind() == EnvErrorKind::NotFound => LoadFailureKind::NotFound,
            LoadError::Env(e) if e.kind() == EnvErrorKind::PermissionDenied => {
                LoadFailureKind::PermissionDenied
            }
            LoadError::Env(e) if e.kind() == EnvErrorKind::IsADirectory => {
                LoadFailureKind::IsDirectory
            }
            _ => LoadFailureKind::Other,
        };
        LoadFailure {
            kind,
            detail: self.to_string(),
        }
    }
}

/// Reads and decodes a file of at most `max_size` bytes.
///
/// The file's metadata is taken before and after the read. If it changed meanwhile, the file
/// is read once more; if it changed again, loading fails. Decoding runs on a blocking thread fed
/// through a bounded channel, so it never occupies the async executor. `progress` is called
/// with the bytes read so far and the file size.
///
/// A file larger than `max_size` is refused before it is read, and the read stops as soon as
/// a file that grows passes the limit, so that a huge file cannot exhaust memory.
///
/// # Errors
///
/// Returns [`LoadError`] if the file is missing, not a regular file, larger than `max_size`,
/// unreadable, kept changing, or the load was cancelled.
pub async fn load(
    env: &EnvHandle,
    path: &EnvPath,
    max_size: u64,
    progress: &(dyn Fn(u64, Option<u64>) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<LoadedFile, LoadError> {
    let options = LoadOptions {
        max_size,
        ..LoadOptions::default()
    };
    load_with(env, path, &options, progress, cancel).await
}

/// How [`load_with`] reads a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadOptions {
    /// The largest file read, in bytes (`[files] max_file_size_mib`).
    pub max_size: u64,
    /// The largest file whose contents are hashed for its fingerprint
    /// (`[files] hash_limit_mib`).
    pub hash_limit: u64,
    /// How the bytes are decoded.
    pub decode: DecodeOptions,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            max_size: DEFAULT_MAX_FILE_SIZE,
            hash_limit: DEFAULT_HASH_LIMIT,
            decode: DecodeOptions::default(),
        }
    }
}

/// Converts a modification time to the core's form: nanoseconds since the Unix epoch.
#[must_use]
pub fn modified_nanos(time: Option<SystemTime>) -> Option<i128> {
    let time = time?;
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => i128::try_from(after.as_nanos()).ok(),
        Err(before) => i128::try_from(before.duration().as_nanos())
            .ok()
            .map(|n| -n),
    }
}

/// Reads and decodes a file as [`load`] does, with options for decoding and fingerprints.
///
/// # Errors
///
/// As for [`load`], and [`LoadError::UnknownEncoding`] for an encoding the service does not
/// support.
pub async fn load_with(
    env: &EnvHandle,
    path: &EnvPath,
    options: &LoadOptions,
    progress: &(dyn Fn(u64, Option<u64>) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<LoadedFile, LoadError> {
    let limit = Limit {
        path,
        max_size: options.max_size,
    };
    let mut decode = options.decode;
    let mut attempts = 0;
    while attempts < 2 {
        let before = stat_regular(env, path).await?;
        limit.check(before.size)?;
        let hash = before.size <= options.hash_limit;
        let (decoded, hash, bytes) =
            read_once(env, limit, before.size, decode, hash, progress, cancel).await?;
        let decoded = match decoded {
            Ok(decoded) => decoded,
            Err(DecodeError::MalformedUtf16) if !decode.ignore_bom => {
                // As Vim tries the next of its 'fileencodings'.
                tracing::debug!(path = %path, "malformed UTF-16; reading without the BOM");
                decode.ignore_bom = true;
                continue;
            }
            Err(DecodeError::MalformedUtf16) => return Err(LoadError::Decoder),
            Err(DecodeError::UnknownEncoding(name)) => {
                return Err(LoadError::UnknownEncoding { name });
            }
        };
        let after = stat_regular(env, path).await?;
        if after.size == before.size && after.modified == before.modified {
            let mut metadata = decoded.metadata;
            metadata.read_only = after.read_only;
            metadata.fingerprint = Some(Fingerprint {
                size: after.size,
                modified: modified_nanos(after.modified),
                hash,
            });
            return Ok(LoadedFile {
                text: decoded.text,
                metadata,
                bytes,
            });
        }
        attempts += 1;
        tracing::debug!(path = %path, "file changed while being read; reading it again");
    }
    Err(LoadError::KeptChanging { path: path.clone() })
}

async fn stat_regular(env: &EnvHandle, path: &EnvPath) -> Result<FileStat, LoadError> {
    let stat = env.stat(path).await.map_err(|e| {
        if e.kind() == EnvErrorKind::NotFound {
            LoadError::NotFound { path: path.clone() }
        } else {
            LoadError::Env(e)
        }
    })?;
    match stat.kind {
        FileKind::File => Ok(stat),
        FileKind::Directory => Err(LoadError::IsDirectory { path: path.clone() }),
        FileKind::Symlink | FileKind::Other => Err(LoadError::NotAFile { path: path.clone() }),
    }
}

/// The size limit of one load.
#[derive(Debug, Clone, Copy)]
struct Limit<'a> {
    path: &'a EnvPath,
    max_size: u64,
}

impl Limit<'_> {
    fn check(self, size: u64) -> Result<(), LoadError> {
        if size > self.max_size {
            Err(LoadError::TooLarge {
                path: self.path.clone(),
                limit: self.max_size,
            })
        } else {
            Ok(())
        }
    }
}

/// What one read produced: the decoded file, the hash of its bytes, and their number.
type ReadOutcome = (Result<Decoded, DecodeError>, Option<[u8; 32]>, u64);

async fn read_once(
    env: &EnvHandle,
    limit: Limit<'_>,
    size: u64,
    options: DecodeOptions,
    hash: bool,
    progress: &(dyn Fn(u64, Option<u64>) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<ReadOutcome, LoadError> {
    let mut stream = env.read_stream(limit.path).await?;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Bytes>(DECODE_QUEUE);
    let decoder = tokio::task::spawn_blocking(move || {
        let mut decoder = Decoder::with_options(options);
        let mut hasher = hash.then(blake3::Hasher::new);
        while let Some(chunk) = rx.blocking_recv() {
            if let Some(hasher) = hasher.as_mut() {
                hasher.update(&chunk);
            }
            decoder.push(&chunk);
        }
        (decoder.finish(), hasher.map(|h| *h.finalize().as_bytes()))
    });
    let mut bytes = 0u64;
    let mut next_report = PROGRESS_STEP;
    loop {
        // Cancellation is checked first, so a cancelled load stops even when data is ready.
        let chunk = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(LoadError::Cancelled),
            chunk = stream.next() => chunk,
        };
        let Some(chunk) = chunk else { break };
        let chunk = chunk?;
        bytes = bytes.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        // The file may have grown since it was measured.
        limit.check(bytes)?;
        if bytes >= next_report {
            progress(bytes, Some(size));
            next_report = bytes.saturating_add(PROGRESS_STEP);
        }
        if tx.send(chunk).await.is_err() {
            return Err(LoadError::Decoder);
        }
    }
    drop(tx);
    let (decoded, hash) = decoder.await.map_err(|_| LoadError::Decoder)?;
    Ok((decoded, hash, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::{Encoding, LineEnding};
    use crate::testing::MemoryEnv;
    use std::sync::Arc;

    fn setup(data: &[u8]) -> (MemoryEnv, EnvHandle, EnvPath) {
        let mem = MemoryEnv::new();
        let path = EnvPath::new("/f.txt").expect("absolute path");
        mem.add_file(&path, data.to_vec());
        let handle = EnvHandle::new(Arc::new(mem.clone()));
        (mem, handle, path)
    }

    fn no_progress(_: u64, _: Option<u64>) {}

    const NO_LIMIT: u64 = u64::MAX;

    #[tokio::test]
    async fn files_over_the_limit_are_refused_before_reading() {
        // Finding M0-1.3: a huge file could exhaust memory.
        let (mem, env, path) = setup(&[b'a'; 4096]);
        let result = load(&env, &path, 4095, &no_progress, &CancellationToken::new()).await;
        assert!(
            matches!(result, Err(LoadError::TooLarge { limit: 4095, .. })),
            "{result:?}"
        );
        assert_eq!(mem.read_count(&path), 0, "nothing is read");
        let failure = result.err().map(|e| e.to_failure());
        assert_eq!(failure.map(|f| f.kind), Some(LoadFailureKind::TooLarge));

        let file = load(&env, &path, 4096, &no_progress, &CancellationToken::new()).await;
        assert!(file.is_ok(), "a file of exactly the limit is read");
    }

    #[tokio::test]
    async fn a_file_that_grows_past_the_limit_stops_the_read() {
        let (mem, env, path) = setup(b"small");
        mem.set_chunk_size(4);
        // The file is measured at 5 bytes, then grows while it is read.
        mem.grow_on_read(&path, vec![b'x'; 100]);
        let result = load(&env, &path, 50, &no_progress, &CancellationToken::new()).await;
        assert!(
            matches!(result, Err(LoadError::TooLarge { limit: 50, .. })),
            "{result:?}"
        );
    }

    #[test]
    fn the_too_large_message_names_the_limit_and_the_setting() {
        let error = LoadError::TooLarge {
            path: EnvPath::new("/big").expect("absolute path"),
            limit: 2 * MIB,
        };
        assert_eq!(error.to_string(), "\"/big\" is larger than the 2 MiB limit");
        assert_eq!(
            error.to_failure().detail,
            "it is larger than the 2 MiB limit (`max_file_size_mib` in [files])"
        );
    }

    #[tokio::test]
    async fn every_fallback_reads_the_file_once() -> Result<(), LoadError> {
        let mut data = "x\r\n".repeat(5000).into_bytes();
        data.extend_from_slice(b"bare\n\xff\n");
        let (mem, env, path) = setup(&data);
        mem.set_chunk_size(1000);
        let file = load(
            &env,
            &path,
            NO_LIMIT,
            &no_progress,
            &CancellationToken::new(),
        )
        .await?;
        assert_eq!(mem.read_count(&path), 1);
        assert_eq!(file.metadata.encoding, Encoding::Latin1);
        assert_eq!(file.metadata.line_ending, LineEnding::Unix);
        assert_eq!(file.bytes, u64::try_from(data.len()).unwrap_or(0));
        Ok(())
    }

    #[tokio::test]
    async fn a_file_that_changes_during_the_read_is_read_again_once() -> Result<(), LoadError> {
        let (mem, env, path) = setup(b"hello\n");
        mem.change_on_read(&path, 1);
        let file = load(
            &env,
            &path,
            NO_LIMIT,
            &no_progress,
            &CancellationToken::new(),
        )
        .await?;
        assert_eq!(mem.read_count(&path), 2);
        assert_eq!(file.text.contents(), "hello\n!");

        mem.change_on_read(&path, 2);
        let result = load(
            &env,
            &path,
            NO_LIMIT,
            &no_progress,
            &CancellationToken::new(),
        )
        .await;
        assert!(matches!(result, Err(LoadError::KeptChanging { .. })));
        Ok(())
    }

    #[tokio::test]
    async fn missing_files_and_directories_are_reported() {
        let (mem, env, _) = setup(b"");
        let missing = EnvPath::new("/nope").expect("absolute path");
        let err = load(
            &env,
            &missing,
            NO_LIMIT,
            &no_progress,
            &CancellationToken::new(),
        )
        .await;
        assert!(matches!(err, Err(LoadError::NotFound { .. })));
        let dir = EnvPath::new("/d/f").expect("absolute path");
        mem.add_file(&dir, b"x".to_vec());
        let parent = EnvPath::new("/d").expect("absolute path");
        let err = load(
            &env,
            &parent,
            NO_LIMIT,
            &no_progress,
            &CancellationToken::new(),
        )
        .await;
        assert_eq!(
            err.map_err(|e| e.to_failure().kind).err(),
            Some(LoadFailureKind::IsDirectory)
        );
    }

    #[tokio::test]
    async fn read_only_files_are_flagged() -> Result<(), LoadError> {
        let (mem, env, path) = setup(b"x");
        mem.set_mode(&path, 0o444);
        let file = load(
            &env,
            &path,
            NO_LIMIT,
            &no_progress,
            &CancellationToken::new(),
        )
        .await?;
        assert!(file.metadata.read_only);
        Ok(())
    }

    #[tokio::test]
    async fn progress_is_reported_for_large_files() -> Result<(), LoadError> {
        let data = vec![b'a'; 3 * 1024 * 1024];
        let (mem, env, path) = setup(&data);
        mem.set_chunk_size(64 * 1024);
        let reports = std::sync::Mutex::new(Vec::new());
        let progress = |bytes: u64, total: Option<u64>| {
            if let Ok(mut r) = reports.lock() {
                r.push((bytes, total));
            }
        };
        let _ = load(&env, &path, NO_LIMIT, &progress, &CancellationToken::new()).await?;
        let reports = reports.into_inner().unwrap_or_default();
        assert_eq!(reports.len(), 3);
        assert!(
            reports
                .iter()
                .all(|(_, total)| *total == Some(3 * 1024 * 1024))
        );
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_loads_stop() {
        let (_, env, path) = setup(b"x");
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result = load(&env, &path, NO_LIMIT, &no_progress, &cancel).await;
        assert!(matches!(result, Err(LoadError::Cancelled)));
    }
}
