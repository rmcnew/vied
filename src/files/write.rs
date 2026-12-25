//! Writing buffers and checking files for changes made by others (design §5.6, D37, G27).

use bytes::Bytes;
use futures::StreamExt;
use tokio_util::sync::CancellationToken;

use super::encode::{check, encode_in_pieces};
use super::load::modified_nanos;
use crate::core::buffer::Fingerprint;
use crate::core::event::{ExternalChange, Overwrite, WriteFailure, WriteRequest, WrittenFile};
use crate::env::{EnvError, EnvErrorKind, EnvHandle, EnvPath, FileKind, FileStat, WriteOptions};

/// How many encoded pieces wait for the writer.
const WRITE_QUEUE: usize = 4;

/// Where the file service keeps backups and how much it hashes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WriteConfig {
    /// The largest file whose contents are hashed (`[files] hash_limit_mib`).
    pub hash_limit: u64,
    /// The directory for backups made before in-place writes (in the state directory).
    pub backup_dir: Option<EnvPath>,
    /// The directory for such backups of skip-list paths (in the runtime directory, G26).
    pub runtime_backup_dir: Option<EnvPath>,
}

fn failure(error: &EnvError) -> WriteFailure {
    let detail = error.to_string();
    match error.kind() {
        EnvErrorKind::PermissionDenied => WriteFailure::PermissionDenied { detail },
        EnvErrorKind::StorageFull => WriteFailure::StorageFull { detail },
        _ => WriteFailure::Other { detail },
    }
}

/// Hashes a file's contents, if it is no larger than `limit`.
async fn hash_file(env: &EnvHandle, path: &EnvPath, size: u64, limit: u64) -> Option<[u8; 32]> {
    if size > limit {
        return None;
    }
    let mut stream = env.read_stream(path).await.ok()?;
    let mut hasher = blake3::Hasher::new();
    let mut read = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.ok()?;
        read = read.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        if read > limit {
            return None;
        }
        // Hashing runs inline: chunks are small and BLAKE3 is fast; files above the limit
        // are not hashed at all.
        hasher.update(&chunk);
    }
    Some(*hasher.finalize().as_bytes())
}

/// The fingerprint of a file as it is now, hashing it only when size and time cannot tell.
async fn compare(
    env: &EnvHandle,
    path: &EnvPath,
    stat: &FileStat,
    expected: &Fingerprint,
    limit: u64,
) -> Comparison {
    let modified = modified_nanos(stat.modified);
    if stat.size != expected.size {
        let hash = hash_file(env, path, stat.size, limit).await;
        return Comparison::Changed(Fingerprint {
            size: stat.size,
            modified,
            hash,
        });
    }
    if modified.is_some() && modified == expected.modified {
        return Comparison::Same;
    }
    // Same size, another time, or no times at all (files inside a container that are not in
    // a bind mount, design §10.4): the contents decide, when both hashes are known.
    let hash = hash_file(env, path, stat.size, limit).await;
    let now = Fingerprint {
        size: stat.size,
        modified,
        hash,
    };
    let timeless = modified.is_none() && expected.modified.is_none();
    match (hash, expected.hash) {
        (Some(new), Some(old)) if new == old && timeless => Comparison::Same,
        (Some(new), Some(old)) if new == old => Comparison::Touched(now),
        // Without times or hashes, nothing but the size tells a change.
        (None, _) | (_, None) if timeless => Comparison::Same,
        _ => Comparison::Changed(now),
    }
}

/// How a file on disk compares with its fingerprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Comparison {
    Same,
    Touched(Fingerprint),
    Changed(Fingerprint),
}

/// Checks whether a buffer's file changed; `None` if it did not.
pub async fn check_file(
    env: &EnvHandle,
    path: &EnvPath,
    expected: &Fingerprint,
    limit: u64,
) -> Option<ExternalChange> {
    let stat = match env.stat(path).await {
        Ok(stat) if stat.kind == FileKind::File => stat,
        Ok(_) => return Some(ExternalChange::Deleted),
        Err(e) if e.kind() == EnvErrorKind::NotFound => return Some(ExternalChange::Deleted),
        Err(error) => {
            tracing::debug!(%error, "could not check a file for changes");
            return None;
        }
    };
    match compare(env, path, &stat, expected, limit).await {
        Comparison::Same => None,
        Comparison::Touched(now) => Some(ExternalChange::Touched(now)),
        Comparison::Changed(now) => Some(ExternalChange::Changed(now)),
    }
}

/// Checks what the write may replace before anything is written.
async fn check_overwrite(
    env: &EnvHandle,
    request: &WriteRequest,
    limit: u64,
) -> Result<(), WriteFailure> {
    let path = &request.location.path;
    let existing = match env.stat(path).await {
        Ok(stat) => Some(stat),
        Err(e) if e.kind() == EnvErrorKind::NotFound => None,
        Err(error) => return Err(failure(&error)),
    };
    match (request.overwrite, existing) {
        (Overwrite::Always, _) | (_, None) => Ok(()),
        (Overwrite::Never, Some(_)) => Err(WriteFailure::Exists),
        (Overwrite::IfUnchanged(None), Some(_)) => Err(WriteFailure::Created),
        (Overwrite::IfUnchanged(Some(expected)), Some(stat)) => {
            match compare(env, path, &stat, &expected, limit).await {
                Comparison::Same | Comparison::Touched(_) => Ok(()),
                Comparison::Changed(_) => Err(WriteFailure::Changed),
            }
        }
    }
}

/// Writes a buffer as [`WriteRequest`] asks.
///
/// # Errors
///
/// Returns [`WriteFailure`] if the file was not written; the file is then unchanged.
pub async fn write_file(
    env: &EnvHandle,
    request: &WriteRequest,
    config: &WriteConfig,
    cancel: &CancellationToken,
) -> Result<WrittenFile, WriteFailure> {
    check_overwrite(env, request, config.hash_limit).await?;
    // Every character is checked before the target is touched (G27). Checking and encoding
    // run on a blocking thread, which hands the encoded pieces to the writer.
    let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(WRITE_QUEUE);
    let text = request.text.clone();
    let format = request.format;
    let (checked_tx, checked_rx) = tokio::sync::oneshot::channel();
    let producer = tokio::task::spawn_blocking(move || {
        let checked = check(&text, &format);
        let ok = checked.is_ok();
        let _ = checked_tx.send(checked);
        ok.then(|| encode_in_pieces(&text, format, |piece| tx.blocking_send(piece).is_ok()))
    });
    match checked_rx.await {
        Ok(Ok(())) => {}
        Ok(Err(unencodable)) => {
            return Err(WriteFailure::Unencodable {
                line: unencodable.line,
            });
        }
        Err(_) => {
            return Err(WriteFailure::Other {
                detail: "the encoder stopped".to_string(),
            });
        }
    }
    if request.create_dirs
        && let Some(parent) = request.location.path.parent()
    {
        super::tree::create_dirs(env, &parent)
            .await
            .map_err(|detail| WriteFailure::Other { detail })?;
    }
    let stream = tokio_stream_from(rx);
    let backup_dir = if !request.location.env.is_local() {
        // The local backup directory is out of a remote environment's reach: the copy goes
        // beside the file, and is removed once the write has succeeded.
        request.location.path.parent()
    } else if request.skip_listed {
        config.runtime_backup_dir.clone()
    } else {
        config.backup_dir.clone()
    };
    let options = WriteOptions { backup_dir };
    let path = &request.location.path;
    let report = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            return Err(WriteFailure::Other { detail: "the write was cancelled".to_string() });
        }
        report = env.write_stream(path, stream, &options) => report.map_err(|e| failure(&e))?,
    };
    let (bytes, hash) = producer
        .await
        .ok()
        .flatten()
        .ok_or_else(|| WriteFailure::Other {
            detail: "the encoder stopped".to_string(),
        })?;
    let stat = report.stat;
    Ok(WrittenFile {
        fingerprint: Fingerprint {
            size: stat.size,
            modified: modified_nanos(stat.modified),
            hash: (bytes <= config.hash_limit).then_some(hash),
        },
        bytes,
        created: report.created,
        read_only: stat.read_only,
    })
}

/// Turns the encoder's channel into the stream the environment writes.
fn tokio_stream_from(mut rx: tokio::sync::mpsc::Receiver<Bytes>) -> crate::env::ByteStream {
    futures::stream::poll_fn(move |cx| rx.poll_recv(cx).map(|piece| piece.map(Ok))).boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::{BufferId, Encoding, Revision, SaveFormat};
    use crate::core::location::Location;
    use crate::core::text::Text;
    use crate::testing::MemoryEnv;
    use std::sync::Arc;

    fn request(path: &EnvPath, text: &str, overwrite: Overwrite) -> WriteRequest {
        WriteRequest {
            buffer: BufferId::default(),
            location: Location::local(path.clone()),
            text: Text::from(text),
            revision: Revision::default(),
            format: SaveFormat {
                final_newline: true,
                ..SaveFormat::default()
            },
            overwrite,
            skip_listed: false,
            create_dirs: false,
        }
    }

    fn config() -> WriteConfig {
        WriteConfig {
            hash_limit: 1 << 20,
            ..WriteConfig::default()
        }
    }

    async fn fingerprint(env: &EnvHandle, path: &EnvPath) -> Fingerprint {
        let stat = env.stat(path).await.expect("stat");
        Fingerprint {
            size: stat.size,
            modified: modified_nanos(stat.modified),
            hash: hash_file(env, path, stat.size, 1 << 20).await,
        }
    }

    #[tokio::test]
    async fn a_write_encodes_the_text_and_returns_the_new_fingerprint() {
        let mem = MemoryEnv::new();
        let env = EnvHandle::new(Arc::new(mem.clone()));
        let path = EnvPath::new("/d/f.txt").expect("path");
        mem.add_file(&path, "old\n");
        let expected = fingerprint(&env, &path).await;
        let written = write_file(
            &env,
            &request(&path, "new\ntext", Overwrite::IfUnchanged(Some(expected))),
            &config(),
            &CancellationToken::new(),
        )
        .await
        .expect("written");
        assert_eq!(
            env.read_to_end(&path, 100).await.expect("read"),
            b"new\ntext\n"
        );
        assert_eq!(written.bytes, 9);
        assert!(!written.created);
        assert_eq!(written.fingerprint, fingerprint(&env, &path).await);
    }

    #[tokio::test]
    async fn a_write_makes_missing_directories_only_when_asked() {
        // Review M8 H-3: an agent's new file in a new directory could not be written.
        let mem = MemoryEnv::new();
        let env = EnvHandle::new(Arc::new(mem.clone()));
        mem.add_file(&EnvPath::new("/d/f.txt").expect("path"), "x\n");
        let path = EnvPath::new("/d/new/deeper/g.txt").expect("path");
        let plain = request(&path, "g", Overwrite::IfUnchanged(None));
        let refused = write_file(&env, &plain, &config(), &CancellationToken::new()).await;
        assert!(refused.is_err(), "{refused:?}");
        assert!(env.stat(&path.parent().expect("a parent")).await.is_err());
        let asked = WriteRequest {
            create_dirs: true,
            ..plain
        };
        let written = write_file(&env, &asked, &config(), &CancellationToken::new())
            .await
            .expect("written");
        assert!(written.created);
        assert_eq!(env.read_to_end(&path, 100).await.expect("read"), b"g\n");
    }

    #[tokio::test]
    async fn a_file_changed_by_someone_else_is_not_overwritten_without_bang() {
        let mem = MemoryEnv::new();
        let env = EnvHandle::new(Arc::new(mem.clone()));
        let path = EnvPath::new("/d/f.txt").expect("path");
        mem.add_file(&path, "old\n");
        let expected = fingerprint(&env, &path).await;
        mem.add_file(&path, "theirs\n");
        let result = write_file(
            &env,
            &request(&path, "mine", Overwrite::IfUnchanged(Some(expected))),
            &config(),
            &CancellationToken::new(),
        )
        .await;
        assert_eq!(result, Err(WriteFailure::Changed));
        assert_eq!(
            env.read_to_end(&path, 100).await.expect("read"),
            b"theirs\n"
        );
        // Touched but not changed: the contents decide.
        mem.add_file(&path, "theirs\n");
        let touched = fingerprint(&env, &path).await;
        mem.add_file(&path, "theirs\n");
        assert!(
            write_file(
                &env,
                &request(&path, "mine", Overwrite::IfUnchanged(Some(touched))),
                &config(),
                &CancellationToken::new(),
            )
            .await
            .is_ok()
        );
        // `:w!` writes whatever is there.
        mem.add_file(&path, "theirs again\n");
        assert!(
            write_file(
                &env,
                &request(&path, "forced", Overwrite::Always),
                &config(),
                &CancellationToken::new(),
            )
            .await
            .is_ok()
        );
        assert_eq!(
            env.read_to_end(&path, 100).await.expect("read"),
            b"forced\n"
        );
    }

    #[tokio::test]
    async fn existing_and_created_files_are_reported() {
        let mem = MemoryEnv::new();
        let env = EnvHandle::new(Arc::new(mem.clone()));
        let path = EnvPath::new("/d/f.txt").expect("path");
        mem.add_file(&path, "there\n");
        let cancel = CancellationToken::new();
        let result = write_file(
            &env,
            &request(&path, "x", Overwrite::Never),
            &config(),
            &cancel,
        )
        .await;
        assert_eq!(result, Err(WriteFailure::Exists));
        let result = write_file(
            &env,
            &request(&path, "x", Overwrite::IfUnchanged(None)),
            &config(),
            &cancel,
        )
        .await;
        assert_eq!(result, Err(WriteFailure::Created));
        let new = EnvPath::new("/d/new.txt").expect("path");
        let written = write_file(
            &env,
            &request(&new, "x", Overwrite::Never),
            &config(),
            &cancel,
        )
        .await
        .expect("written");
        assert!(written.created);
    }

    #[tokio::test]
    async fn an_unencodable_character_fails_before_the_file_is_touched() {
        let mem = MemoryEnv::new();
        let env = EnvHandle::new(Arc::new(mem.clone()));
        let path = EnvPath::new("/d/f.txt").expect("path");
        mem.add_file(&path, "old\n");
        let mut req = request(&path, "fine\nnot € latin", Overwrite::Always);
        req.format.encoding = Encoding::Latin1;
        let result = write_file(&env, &req, &config(), &CancellationToken::new()).await;
        assert_eq!(result, Err(WriteFailure::Unencodable { line: 2 }));
        assert_eq!(env.read_to_end(&path, 100).await.expect("read"), b"old\n");
    }

    #[tokio::test]
    async fn checks_report_changes_deletions_and_touches() {
        let mem = MemoryEnv::new();
        let env = EnvHandle::new(Arc::new(mem.clone()));
        let path = EnvPath::new("/d/f.txt").expect("path");
        mem.add_file(&path, "one\n");
        let first = fingerprint(&env, &path).await;
        assert_eq!(check_file(&env, &path, &first, 1 << 20).await, None);
        mem.add_file(&path, "one\n");
        assert!(matches!(
            check_file(&env, &path, &first, 1 << 20).await,
            Some(ExternalChange::Touched(_))
        ));
        mem.add_file(&path, "two\n");
        assert!(matches!(
            check_file(&env, &path, &first, 1 << 20).await,
            Some(ExternalChange::Changed(_))
        ));
        // Without hashes, a new time is a change.
        let unhashed = Fingerprint {
            hash: None,
            ..fingerprint(&env, &path).await
        };
        mem.add_file(&path, "two\n");
        assert!(matches!(
            check_file(&env, &path, &unhashed, 0).await,
            Some(ExternalChange::Changed(_))
        ));
        env.remove(&path, crate::env::RemoveKind::File)
            .await
            .expect("removed");
        assert_eq!(
            check_file(&env, &path, &first, 1 << 20).await,
            Some(ExternalChange::Deleted)
        );
    }

    #[tokio::test]
    async fn files_without_times_are_compared_by_their_contents() {
        // As inside a container, outside its bind mounts (design §10.4).
        let mem = MemoryEnv::new();
        mem.set_timeless(true);
        let env = EnvHandle::new(Arc::new(mem.clone()));
        let path = EnvPath::new("/d/f.txt").expect("path");
        mem.add_file(&path, "one\n");
        let first = fingerprint(&env, &path).await;
        assert_eq!(first.modified, None);
        mem.add_file(&path, "one\n");
        assert_eq!(check_file(&env, &path, &first, 1 << 20).await, None);
        mem.add_file(&path, "two\n");
        assert!(
            matches!(
                check_file(&env, &path, &first, 1 << 20).await,
                Some(ExternalChange::Changed(_))
            ),
            "the same size, other contents"
        );
    }
}
