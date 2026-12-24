//! The host-path shortcut for container files in bind mounts (design §10.4, G22).
//!
//! A file inside a bind mount is also on the host, where reading it is fast. A symbolic link
//! inside the mount could point anywhere on the host (`link -> ~/.ssh/authorized_keys`), and a
//! path checked first and opened afterwards could be swapped in between. So no path is ever
//! opened as a whole: the mount's root is opened, and then each component relative to the
//! directory before it with `O_NOFOLLOW`, so that a link anywhere in the path fails the open
//! ([`HostError::Link`]). Such paths are handled inside the container instead, where links
//! resolve as the container sees them. The calls block; callers run them with
//! `spawn_blocking`.

use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, FileType, Mode, OFlags};

use super::{DirEntry, FileKind};

/// Why the host path cannot be used.
#[derive(Debug)]
pub(super) enum HostError {
    /// The path contains a symbolic link, or a component vied does not open itself (`.`,
    /// `..`): the container handles it.
    Link,
    /// The file system refused.
    Io(io::Error),
}

impl From<rustix::io::Errno> for HostError {
    fn from(errno: rustix::io::Errno) -> Self {
        // `O_NOFOLLOW` fails with `ELOOP` on a link, and `O_DIRECTORY` with `ENOTDIR` on a
        // link to a directory.
        if errno == rustix::io::Errno::LOOP || errno == rustix::io::Errno::NOTDIR {
            HostError::Link
        } else {
            HostError::Io(io::Error::from(errno))
        }
    }
}

/// A path below a mount's root on the host, as components.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Beneath {
    root: PathBuf,
    components: Vec<Vec<u8>>,
}

impl Beneath {
    /// The path `rest` (relative, `/`-separated) below `root`, or `None` if it has a component
    /// that is `.` or `..`.
    pub(super) fn new(root: &Path, rest: &[u8]) -> Option<Self> {
        let components: Vec<Vec<u8>> = rest
            .split(|&b| b == b'/')
            .filter(|c| !c.is_empty())
            .map(<[u8]>::to_vec)
            .collect();
        if components.iter().any(|c| c == b"." || c == b"..") {
            return None;
        }
        Some(Self {
            root: root.to_path_buf(),
            components,
        })
    }

    /// The directory holding the path and its last component; the root itself has none.
    fn split_last(&self) -> Option<(&[Vec<u8>], &[u8])> {
        self.components
            .split_last()
            .map(|(last, dirs)| (dirs, last.as_slice()))
    }
}

fn os(bytes: &[u8]) -> &std::ffi::OsStr {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(bytes)
}

/// Opens the directory `dirs` below `root`, one component at a time without following links.
fn open_dirs(root: &Path, dirs: &[Vec<u8>]) -> Result<OwnedFd, HostError> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let mut fd = rustix::fs::open(root, flags, Mode::empty())?;
    for dir in dirs {
        fd = rustix::fs::openat(&fd, os(dir), flags | OFlags::NOFOLLOW, Mode::empty())?;
    }
    Ok(fd)
}

/// The kind of a file from its mode.
fn kind_of(mode: rustix::fs::RawMode) -> FileKind {
    match FileType::from_raw_mode(mode) {
        FileType::RegularFile => FileKind::File,
        FileType::Directory => FileKind::Directory,
        FileType::Symlink => FileKind::Symlink,
        _ => FileKind::Other,
    }
}

/// What the host says about a file, without following a link at its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct HostStat {
    pub(super) kind: FileKind,
    pub(super) size: u64,
    pub(super) mode: u32,
    pub(super) uid: u32,
    pub(super) links: u64,
    pub(super) modified: Option<std::time::SystemTime>,
}

/// Widens a field of `stat`: `st_mode` and `st_nlink` have 16 bits on macOS, and more on
/// Linux, where a cast to their own type would be flagged.
fn widen<T: Into<U>, U>(value: T) -> U {
    value.into()
}

fn host_stat(stat: &rustix::fs::Stat) -> HostStat {
    let modified = u64::try_from(stat.st_mtime).ok().map(|secs| {
        std::time::UNIX_EPOCH
            + std::time::Duration::new(secs, u32::try_from(stat.st_mtime_nsec).unwrap_or(0))
    });
    HostStat {
        kind: kind_of(stat.st_mode),
        size: u64::try_from(stat.st_size).unwrap_or(0),
        mode: widen(stat.st_mode & 0o7777),
        uid: stat.st_uid,
        links: widen(stat.st_nlink),
        modified,
    }
}

/// Inspects a path; a link at its end is [`HostError::Link`], since the container decides
/// where it points.
pub(super) fn stat(path: &Beneath) -> Result<HostStat, HostError> {
    let Some((dirs, last)) = path.split_last() else {
        let fd = open_dirs(&path.root, &[])?;
        return Ok(host_stat(&rustix::fs::fstat(&fd)?));
    };
    let dir = open_dirs(&path.root, dirs)?;
    let stat = host_stat(&rustix::fs::statat(
        &dir,
        os(last),
        AtFlags::SYMLINK_NOFOLLOW,
    )?);
    if stat.kind == FileKind::Symlink {
        return Err(HostError::Link);
    }
    Ok(stat)
}

/// Opens a regular file for reading. A directory fails with `IsADirectory` and other kinds of
/// file with `InvalidInput`, without being opened for reading.
pub(super) fn open_read(path: &Beneath) -> Result<std::fs::File, HostError> {
    let Some((dirs, last)) = path.split_last() else {
        return Err(HostError::Io(io::Error::from(io::ErrorKind::IsADirectory)));
    };
    let dir = open_dirs(&path.root, dirs)?;
    // Checked before opening, because opening a FIFO waits for a writer; and again on the
    // open file.
    let named = host_stat(&rustix::fs::statat(
        &dir,
        os(last),
        AtFlags::SYMLINK_NOFOLLOW,
    )?);
    check_regular(named.kind)?;
    let fd = rustix::fs::openat(
        &dir,
        os(last),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    check_regular(host_stat(&rustix::fs::fstat(&fd)?).kind)?;
    Ok(std::fs::File::from(fd))
}

fn check_regular(kind: FileKind) -> Result<(), HostError> {
    match kind {
        FileKind::File => Ok(()),
        FileKind::Directory => Err(HostError::Io(io::Error::from(io::ErrorKind::IsADirectory))),
        FileKind::Symlink => Err(HostError::Link),
        FileKind::Other => Err(HostError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ))),
    }
}

/// Lists a directory, without following links.
pub(super) fn list(path: &Beneath) -> Result<Vec<DirEntry>, HostError> {
    let dir = open_dirs(&path.root, &path.components)?;
    let mut out = Vec::new();
    for entry in rustix::fs::Dir::read_from(&dir)? {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        let kind = match entry.file_type() {
            FileType::Unknown => rustix::fs::statat(&dir, os(name), AtFlags::SYMLINK_NOFOLLOW)
                .map_or(FileKind::Other, |s| kind_of(s.st_mode)),
            other => kind_of(other.as_raw_mode()),
        };
        out.push(DirEntry {
            name: name.to_vec(),
            kind,
        });
    }
    Ok(out)
}

/// A replacing write through the host path: a temporary file in the target's directory,
/// opened relative to it, renamed over the target once written. Dropping it before
/// [`HostWrite::commit`] removes the temporary file.
#[derive(Debug)]
pub(super) struct HostWrite {
    dir: OwnedFd,
    name: Vec<u8>,
    temp: Vec<u8>,
    mode: Option<Mode>,
    done: bool,
}

impl HostWrite {
    /// Starts a write of `path` if the host path may be used for it (design §10.4): the file
    /// and its directory belong to `uid` (the user vied runs as) and the file has one link;
    /// `Ok(None)` otherwise, when the container writes it so that ownership stays right.
    pub(super) fn begin(
        path: &Beneath,
        uid: u32,
        suffix: &str,
    ) -> Result<Option<(Self, std::fs::File, Option<HostStat>)>, HostError> {
        let Some((dirs, last)) = path.split_last() else {
            return Err(HostError::Io(io::Error::from(io::ErrorKind::IsADirectory)));
        };
        let dir = open_dirs(&path.root, dirs)?;
        // The mode is kept as the host's own type, which is narrower on macOS.
        let (existing, existing_mode) =
            match rustix::fs::statat(&dir, os(last), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => (
                    Some(host_stat(&stat)),
                    Some(Mode::from_raw_mode(stat.st_mode)),
                ),
                Err(rustix::io::Errno::NOENT) => (None, None),
                Err(errno) => return Err(errno.into()),
            };
        if let Some(stat) = existing {
            match stat.kind {
                FileKind::Symlink => return Err(HostError::Link),
                FileKind::Directory => {
                    return Err(HostError::Io(io::Error::from(io::ErrorKind::IsADirectory)));
                }
                FileKind::Other => {
                    return Err(HostError::Io(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "not a regular file",
                    )));
                }
                FileKind::File if stat.uid != uid || stat.links > 1 => return Ok(None),
                FileKind::File => {}
            }
        }
        let dir_stat = rustix::fs::fstat(&dir)?;
        if dir_stat.st_uid != uid || dir_stat.st_mode & 0o200 == 0 {
            return Ok(None);
        }
        let mut temp = b".".to_vec();
        temp.extend_from_slice(last);
        temp.extend_from_slice(suffix.as_bytes());
        // A new file gets 0666 less the umask; an existing file's mode is copied at the end,
        // so the temporary file starts private.
        let mode = if existing.is_some() { 0o600 } else { 0o666 };
        let fd = rustix::fs::openat(
            &dir,
            os(&temp),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(mode),
        )?;
        Ok(Some((
            Self {
                dir,
                name: last.to_vec(),
                temp,
                mode: existing_mode,
                done: false,
            },
            std::fs::File::from(fd),
            existing,
        )))
    }

    /// Gives the written file the original's mode, renames it over the target, and syncs the
    /// directory.
    pub(super) fn commit(mut self, file: &std::fs::File) -> Result<(), HostError> {
        file.sync_all().map_err(HostError::Io)?;
        if let Some(mode) = self.mode {
            rustix::fs::fchmod(file, mode)?;
        }
        rustix::fs::renameat(&self.dir, os(&self.temp), &self.dir, os(&self.name))?;
        self.done = true;
        let _ = rustix::fs::fsync(&self.dir);
        Ok(())
    }
}

impl Drop for HostWrite {
    fn drop(&mut self) {
        if !self.done {
            let _ = rustix::fs::unlinkat(&self.dir, os(&self.temp), AtFlags::empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    fn beneath(root: &Path, rest: &str) -> Beneath {
        Beneath::new(root, rest.as_bytes()).expect("a path")
    }

    #[test]
    fn files_below_the_root_are_read_and_listed() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("a")).expect("mkdir");
        std::fs::write(dir.path().join("a/b.txt"), "hello").expect("write");
        let mut text = String::new();
        open_read(&beneath(dir.path(), "a/b.txt"))
            .expect("opens")
            .read_to_string(&mut text)
            .expect("reads");
        assert_eq!(text, "hello");
        let listed = list(&beneath(dir.path(), "a")).expect("lists");
        assert_eq!(listed.len(), 1);
        assert_eq!(stat(&beneath(dir.path(), "a/b.txt")).expect("stat").size, 5);
    }

    #[test]
    fn links_inside_the_mount_are_never_followed_on_the_host() {
        // A link to a host file outside the mount (G22), and a link to a directory.
        let outside = tempfile::tempdir().expect("tempdir");
        let secret = outside.path().join("secret");
        std::fs::write(&secret, "keys").expect("write");
        let mount = tempfile::tempdir().expect("tempdir");
        std::os::unix::fs::symlink(&secret, mount.path().join("link")).expect("link");
        std::os::unix::fs::symlink(outside.path(), mount.path().join("dirlink")).expect("link");
        assert!(matches!(
            open_read(&beneath(mount.path(), "link")),
            Err(HostError::Link)
        ));
        assert!(matches!(
            open_read(&beneath(mount.path(), "dirlink/secret")),
            Err(HostError::Link)
        ));
        assert!(matches!(
            stat(&beneath(mount.path(), "link")),
            Err(HostError::Link)
        ));
        assert!(matches!(
            list(&beneath(mount.path(), "dirlink")),
            Err(HostError::Link)
        ));
        let uid = rustix::process::geteuid().as_raw();
        assert!(matches!(
            HostWrite::begin(&beneath(mount.path(), "link"), uid, ".t"),
            Err(HostError::Link)
        ));
        assert!(matches!(
            HostWrite::begin(&beneath(mount.path(), "dirlink/secret"), uid, ".t"),
            Err(HostError::Link)
        ));
        assert_eq!(std::fs::read_to_string(&secret).expect("reads"), "keys");
    }

    #[test]
    fn dot_dot_is_left_to_the_container() {
        assert!(Beneath::new(Path::new("/m"), b"a/../b").is_none());
        assert!(Beneath::new(Path::new("/m"), b"./b").is_none());
    }

    #[test]
    fn writes_replace_the_file_and_keep_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("f");
        std::fs::write(&file, "old").expect("write");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).expect("chmod");
        let uid = rustix::process::geteuid().as_raw();
        let (write, mut temp, existing) = HostWrite::begin(&beneath(dir.path(), "f"), uid, ".t")
            .expect("begins")
            .expect("allowed");
        assert_eq!(existing.map(|s| s.size), Some(3));
        temp.write_all(b"new").expect("writes");
        write.commit(&temp).expect("commits");
        assert_eq!(std::fs::read_to_string(&file).expect("reads"), "new");
        let mode = std::fs::metadata(&file).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
        assert_eq!(std::fs::read_dir(dir.path()).expect("lists").count(), 1);
    }

    #[test]
    fn an_abandoned_write_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let uid = rustix::process::geteuid().as_raw();
        let started = HostWrite::begin(&beneath(dir.path(), "new"), uid, ".t").expect("begins");
        drop(started);
        assert_eq!(std::fs::read_dir(dir.path()).expect("lists").count(), 0);
    }

    #[test]
    fn files_of_other_owners_and_with_hard_links_are_left_to_the_container() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a"), "x").expect("write");
        std::fs::hard_link(dir.path().join("a"), dir.path().join("b")).expect("link");
        let uid = rustix::process::geteuid().as_raw();
        let linked = HostWrite::begin(&beneath(dir.path(), "a"), uid, ".t").expect("begins");
        assert!(linked.is_none());
        let other = HostWrite::begin(&beneath(dir.path(), "new"), uid.wrapping_add(1), ".t")
            .expect("begins");
        assert!(other.is_none());
    }
}
