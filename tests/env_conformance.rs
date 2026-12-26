//! Runs the environment conformance suite against every environment implementation.

use std::error::Error;
use std::sync::Arc;

use bytes::Bytes;
use guru::env::{EnvHandle, EnvPath, LocalEnv};
use guru::testing::conformance::{self, FixtureWriter};
use guru::testing::{MemoryEnv, ScriptedProcess};

struct LocalFixtures;

impl FixtureWriter for LocalFixtures {
    fn write_file(&self, path: &EnvPath, data: &[u8]) -> Result<(), String> {
        let local = path.to_local();
        if let Some(parent) = local.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&local, data).map_err(|e| e.to_string())
    }

    fn symlink(&self, link: &EnvPath, target: &[u8]) -> Result<(), String> {
        use std::os::unix::ffi::OsStrExt;
        std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(target), link.to_local())
            .map_err(|e| e.to_string())
    }

    fn hard_link(&self, existing: &EnvPath, link: &EnvPath) -> Result<(), String> {
        std::fs::hard_link(existing.to_local(), link.to_local()).map_err(|e| e.to_string())
    }

    fn set_mode(&self, path: &EnvPath, mode: u32) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path.to_local(), std::fs::Permissions::from_mode(mode))
            .map_err(|e| e.to_string())
    }
}

struct MemoryFixtures(MemoryEnv);

impl FixtureWriter for MemoryFixtures {
    fn write_file(&self, path: &EnvPath, data: &[u8]) -> Result<(), String> {
        self.0.add_file(path, data.to_vec());
        Ok(())
    }

    fn symlink(&self, link: &EnvPath, target: &[u8]) -> Result<(), String> {
        self.0.add_symlink(link, target);
        Ok(())
    }

    fn hard_link(&self, existing: &EnvPath, link: &EnvPath) -> Result<(), String> {
        self.0.add_hard_link(existing, link);
        Ok(())
    }

    fn set_mode(&self, path: &EnvPath, mode: u32) -> Result<(), String> {
        self.0.set_mode(path, mode);
        Ok(())
    }
}

#[tokio::test]
async fn the_local_environment_conforms() -> Result<(), Box<dyn Error>> {
    let tmp = tempfile::tempdir()?;
    let root = EnvPath::from_local(tmp.path())?;
    let env = EnvHandle::new(Arc::new(LocalEnv::new()));
    conformance::check_files(&env, &root, &LocalFixtures).await?;
    let writes = tmp.path().join("writes");
    std::fs::create_dir(&writes)?;
    conformance::check_writes(&env, &EnvPath::from_local(&writes)?, &LocalFixtures).await?;
    conformance::check_processes(&env).await?;
    Ok(())
}

#[tokio::test]
async fn the_memory_environment_conforms() -> Result<(), Box<dyn Error>> {
    let mem = MemoryEnv::new();
    let spec = conformance::conformance_process();
    mem.script_process(ScriptedProcess {
        program: spec.program().to_string_lossy().into_owned(),
        args: spec
            .arguments()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect(),
        stdout: Bytes::from_static(b"out"),
        stderr: Bytes::from_static(b"err"),
        code: 3,
        delay: std::time::Duration::ZERO,
    });
    let env = EnvHandle::new(Arc::new(mem.clone()));
    let root = EnvPath::new("/work")?;
    env.create_dir(&root).await?;
    conformance::check_files(&env, &root, &MemoryFixtures(mem.clone())).await?;
    let writes = EnvPath::new("/writes")?;
    env.create_dir(&writes).await?;
    conformance::check_writes(&env, &writes, &MemoryFixtures(mem)).await?;
    conformance::check_processes(&env).await?;
    Ok(())
}

#[tokio::test]
async fn local_reads_refuse_fifos_without_waiting_for_a_writer() -> Result<(), Box<dyn Error>> {
    // Finding M0-3.4: a FIFO (or a file swapped for one) was opened, and opening a FIFO for
    // reading waits until something writes to it.
    let tmp = tempfile::tempdir()?;
    let fifo = tmp.path().join("fifo");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status()?;
    assert!(made.success(), "mkfifo failed");
    let env = EnvHandle::new(Arc::new(LocalEnv::new()));
    let path = EnvPath::from_local(&fifo)?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), env.read_stream(&path))
        .await
        .map_err(|_| "reading a FIFO waited for a writer")?;
    assert_eq!(
        result.err().map(|e| e.kind()),
        Some(guru::env::EnvErrorKind::InvalidInput)
    );
    Ok(())
}

#[tokio::test]
async fn local_read_only_follows_the_users_write_access() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let env = EnvHandle::new(Arc::new(LocalEnv::new()));
    let tmp = tempfile::tempdir()?;
    let mine = tmp.path().join("mine");
    std::fs::write(&mine, "x")?;
    let path = EnvPath::from_local(&mine)?;
    assert!(
        !env.stat(&path).await?.read_only,
        "the user's own 0644 file"
    );
    std::fs::set_permissions(&mine, std::fs::Permissions::from_mode(0o444))?;
    assert!(
        env.stat(&path).await?.read_only,
        "no write bits: read-only, even for root, as in Vim"
    );

    // Finding M0-1.6: read-only came from the permission bits alone, so a file that only its
    // owner may write looked writable to everyone. /etc/hosts is root's, with mode 0644.
    let hosts = std::path::Path::new("/etc/hosts");
    let meta = std::fs::metadata(hosts)?;
    assert_eq!(
        (meta.uid(), meta.mode() & 0o777),
        (0, 0o644),
        "this test expects /etc/hosts to be root's with mode 0644"
    );
    // A file guru creates belongs to the user guru runs as.
    let running_as_root = std::fs::metadata(&mine)?.uid() == 0;
    let stat = env.stat(&EnvPath::from_local(hosts)?).await?;
    assert_eq!(stat.read_only, !running_as_root);
    Ok(())
}

async fn listing(mem: &MemoryEnv, dir: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let env = EnvHandle::new(Arc::new(mem.clone()));
    let entries = env.read_dir(&EnvPath::new(dir)?).await?;
    let mut names: Vec<String> = entries
        .into_iter()
        .map(|e| String::from_utf8_lossy(&e.name).into_owned())
        .collect();
    names.sort();
    Ok(names)
}

#[tokio::test]
async fn a_failure_at_any_step_of_a_replacing_write_keeps_the_original()
-> Result<(), Box<dyn Error>> {
    use guru::env::{EnvErrorKind, WriteOptions};
    use guru::testing::WriteStep;
    for step in [
        WriteStep::CreateTemp,
        WriteStep::Data,
        WriteStep::Sync,
        WriteStep::Permissions,
        WriteStep::Rename,
    ] {
        let mem = MemoryEnv::new();
        let env = EnvHandle::new(Arc::new(mem.clone()));
        let file = EnvPath::new("/d/f.txt")?;
        mem.add_file(&file, "original");
        mem.fail_write_at(step, EnvErrorKind::StorageFull);
        let result = env
            .write_bytes(
                &file,
                Bytes::from_static(b"replacement"),
                &WriteOptions::default(),
            )
            .await;
        assert_eq!(
            result.err().map(|e| e.kind()),
            Some(EnvErrorKind::StorageFull),
            "{step:?}"
        );
        assert_eq!(env.read_to_end(&file, 100).await?, b"original", "{step:?}");
        assert_eq!(
            listing(&mem, "/d").await?,
            ["f.txt"],
            "{step:?}: no temporary file is left"
        );
    }
    // A failure to sync the directory comes after the rename: the new file is in place, and
    // the write still reports the failure, because the rename may not survive a crash.
    let mem = MemoryEnv::new();
    let env = EnvHandle::new(Arc::new(mem.clone()));
    let file = EnvPath::new("/d/f.txt")?;
    mem.add_file(&file, "original");
    mem.fail_write_at(WriteStep::SyncDir, EnvErrorKind::Other);
    let result = env
        .write_bytes(
            &file,
            Bytes::from_static(b"replacement"),
            &WriteOptions::default(),
        )
        .await;
    assert!(result.is_err());
    assert_eq!(listing(&mem, "/d").await?, ["f.txt"]);
    Ok(())
}

#[tokio::test]
async fn a_failed_in_place_write_restores_the_original_and_reports_the_backup()
-> Result<(), Box<dyn Error>> {
    use guru::env::{EnvErrorKind, WriteMethod, WriteOptions};
    use guru::testing::WriteStep;
    let options = WriteOptions {
        backup_dir: Some(EnvPath::new("/state/backup")?),
    };
    for step in [WriteStep::OpenInPlace, WriteStep::Data, WriteStep::Sync] {
        let mem = MemoryEnv::new();
        let env = EnvHandle::new(Arc::new(mem.clone()));
        env.create_dir(&EnvPath::new("/state")?).await?;
        env.create_dir(&EnvPath::new("/state/backup")?).await?;
        let file = EnvPath::new("/d/f.txt")?;
        mem.add_file(&file, "original");
        mem.set_dir_writable(&EnvPath::new("/d")?, false);
        mem.fail_write_at(step, EnvErrorKind::StorageFull);
        let error = env
            .write_bytes(&file, Bytes::from_static(b"replacement"), &options)
            .await
            .err()
            .ok_or("the write succeeded")?;
        assert_eq!(env.read_to_end(&file, 100).await?, b"original", "{step:?}");
        let backup = error.backup().ok_or("no backup reported")?;
        assert_eq!(env.read_to_end(backup, 100).await?, b"original", "{step:?}");
        assert!(
            error.to_string().contains("the original file is kept in"),
            "{error}"
        );
    }

    // A failure to copy the original stops the write before the target is touched.
    let mem = MemoryEnv::new();
    let env = EnvHandle::new(Arc::new(mem.clone()));
    env.create_dir(&EnvPath::new("/state")?).await?;
    env.create_dir(&EnvPath::new("/state/backup")?).await?;
    let file = EnvPath::new("/d/f.txt")?;
    mem.add_file(&file, "original");
    mem.set_dir_writable(&EnvPath::new("/d")?, false);
    mem.fail_write_at(WriteStep::Backup, EnvErrorKind::StorageFull);
    let error = env
        .write_bytes(&file, Bytes::from_static(b"replacement"), &options)
        .await
        .err()
        .ok_or("the write succeeded")?;
    assert!(error.backup().is_none());
    assert_eq!(env.read_to_end(&file, 100).await?, b"original");

    // When restoring fails too, the backup still holds the original.
    mem.fail_write_at(WriteStep::Data, EnvErrorKind::StorageFull);
    mem.fail_write_at(WriteStep::Restore, EnvErrorKind::Other);
    let error = env
        .write_bytes(&file, Bytes::from_static(b"replacement"), &options)
        .await
        .err()
        .ok_or("the write succeeded")?;
    let backup = error.backup().ok_or("no backup reported")?;
    assert_eq!(env.read_to_end(backup, 100).await?, b"original");

    // A directory that cannot be written: the file is written in place.
    let report = env
        .write_bytes(&file, Bytes::from_static(b"in place"), &options)
        .await?;
    assert_eq!(report.method, WriteMethod::InPlace);
    assert_eq!(env.read_to_end(&file, 100).await?, b"in place");
    Ok(())
}

/// A stream that yields one chunk and then never ends, so the write can only be cancelled.
fn stalled() -> guru::env::ByteStream {
    use futures::StreamExt;
    futures::stream::once(async { Ok(Bytes::from_static(b"partial")) })
        .chain(futures::stream::pending())
        .boxed()
}

#[tokio::test]
async fn a_cancelled_write_leaves_the_original_and_no_temporary_file() -> Result<(), Box<dyn Error>>
{
    use guru::env::WriteOptions;
    use std::time::Duration;
    let none = WriteOptions::default();

    let mem = MemoryEnv::new();
    let env = EnvHandle::new(Arc::new(mem.clone()));
    let file = EnvPath::new("/d/f.txt")?;
    mem.add_file(&file, "original");
    let cancelled = tokio::time::timeout(
        Duration::from_millis(50),
        env.write_stream(&file, stalled(), &none),
    )
    .await;
    assert!(cancelled.is_err(), "the write cannot finish");
    assert_eq!(env.read_to_end(&file, 100).await?, b"original");
    assert_eq!(listing(&mem, "/d").await?, ["f.txt"]);

    let tmp = tempfile::tempdir()?;
    let local = tmp.path().join("f.txt");
    std::fs::write(&local, "original")?;
    let env = EnvHandle::new(Arc::new(LocalEnv::new()));
    let path = EnvPath::from_local(&local)?;
    let cancelled = tokio::time::timeout(
        Duration::from_millis(200),
        env.write_stream(&path, stalled(), &none),
    )
    .await;
    assert!(cancelled.is_err(), "the write cannot finish");
    assert_eq!(std::fs::read(&local)?, b"original");
    // The guard removes the temporary file as the future is dropped, also one that was being
    // made then, so none is left and none appears later.
    assert_eq!(
        std::fs::read_dir(tmp.path())?.count(),
        1,
        "the temporary file was left"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        std::fs::read_dir(tmp.path())?.count(),
        1,
        "a temporary file appeared"
    );
    Ok(())
}

#[tokio::test]
async fn a_link_to_another_file_system_is_written_in_the_targets_directory()
-> Result<(), Box<dyn Error>> {
    use guru::env::{WriteMethod, WriteOptions};
    use std::os::unix::fs::MetadataExt;
    // The temporary file goes next to the link's target: one next to the link would be on the
    // wrong file system, where the rename fails with EXDEV.
    let shm = std::path::Path::new("/dev/shm");
    let tmp = tempfile::tempdir()?;
    let other = match tempfile::tempdir_in(shm) {
        Ok(dir) if std::fs::metadata(dir.path())?.dev() != std::fs::metadata(tmp.path())?.dev() => {
            dir
        }
        _ => {
            eprintln!("notice: skipped; /dev/shm is missing or on the same file system");
            return Ok(());
        }
    };
    let target = other.path().join("target.txt");
    std::fs::write(&target, "old")?;
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&target, &link)?;
    let env = EnvHandle::new(Arc::new(LocalEnv::new()));
    let report = env
        .write_bytes(
            &EnvPath::from_local(&link)?,
            Bytes::from_static(b"new"),
            &WriteOptions::default(),
        )
        .await?;
    assert_eq!(report.method, WriteMethod::Replaced);
    assert_eq!(std::fs::read(&target)?, b"new");
    assert!(std::fs::symlink_metadata(&link)?.file_type().is_symlink());
    Ok(())
}
