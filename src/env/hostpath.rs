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
//!
//! A mount's host path is used only once it is verified (review M7 H-1, Linux only): the
//! container's process runs on this kernel, in a mount namespace of its own, and the mount's
//! destination there is the very directory its source is here ([`container_sees`]). An
//! engine on another machine or in a virtual machine reports paths of that machine, which
//! may name other files here, and a single-file mount is not a directory: both are left to
//! the container.

use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, FileType, Mode, OFlags};

use super::{DirEntry, FileKind};

/// Why the host path cannot be used.
#[derive(Debug)]
pub(super) enum HostError {
    /// The path contains a symbolic link, or a component guru does not open itself (`.`,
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
    pub(super) gid: u32,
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
        gid: stat.st_gid,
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

/// Creates the directory `path` (not its parents).
pub(super) fn create_dir(path: &Beneath) -> Result<(), HostError> {
    let Some((dirs, last)) = path.split_last() else {
        return Err(HostError::Io(io::Error::from(io::ErrorKind::AlreadyExists)));
    };
    let dir = open_dirs(&path.root, dirs)?;
    rustix::fs::mkdirat(&dir, os(last), Mode::from_raw_mode(0o777))?;
    Ok(())
}

/// Renames `from` to `to`, both below the same mount's root, replacing a file at `to`. A link
/// is renamed itself, never what it points to.
pub(super) fn rename(from: &Beneath, to: &Beneath) -> Result<(), HostError> {
    if from.root != to.root {
        // Different mounts: the container moves it.
        return Err(HostError::Link);
    }
    let (Some((from_dirs, from_last)), Some((to_dirs, to_last))) =
        (from.split_last(), to.split_last())
    else {
        return Err(HostError::Io(io::Error::from(io::ErrorKind::InvalidInput)));
    };
    let from_dir = open_dirs(&from.root, from_dirs)?;
    let to_dir = open_dirs(&to.root, to_dirs)?;
    rustix::fs::renameat(&from_dir, os(from_last), &to_dir, os(to_last))?;
    Ok(())
}

/// The deepest tree [`remove`] removes itself; a deeper one is left to the container.
const MAX_TREE_DEPTH: usize = 256;

/// Removes the file, empty directory, or whole tree at `path`, without following links: a
/// link is removed itself.
pub(super) fn remove(path: &Beneath, kind: super::RemoveKind) -> Result<(), HostError> {
    let Some((dirs, last)) = path.split_last() else {
        return Err(HostError::Io(io::Error::from(io::ErrorKind::InvalidInput)));
    };
    let dir = open_dirs(&path.root, dirs)?;
    let stat = rustix::fs::statat(&dir, os(last), AtFlags::SYMLINK_NOFOLLOW)?;
    let is_dir = kind_of(stat.st_mode) == FileKind::Directory;
    match kind {
        super::RemoveKind::File if is_dir => {
            Err(HostError::Io(io::Error::from(io::ErrorKind::IsADirectory)))
        }
        super::RemoveKind::File => Ok(rustix::fs::unlinkat(&dir, os(last), AtFlags::empty())?),
        super::RemoveKind::EmptyDir if !is_dir => {
            Err(HostError::Io(io::Error::from(io::ErrorKind::NotADirectory)))
        }
        super::RemoveKind::EmptyDir => {
            Ok(rustix::fs::unlinkat(&dir, os(last), AtFlags::REMOVEDIR)?)
        }
        super::RemoveKind::Tree => remove_tree(&dir, last, 0),
    }
}

/// Removes `name` in `dir` and, if it is a directory, everything in it first.
fn remove_tree(dir: &OwnedFd, name: &[u8], depth: usize) -> Result<(), HostError> {
    let stat = rustix::fs::statat(dir, os(name), AtFlags::SYMLINK_NOFOLLOW)?;
    if kind_of(stat.st_mode) != FileKind::Directory {
        return Ok(rustix::fs::unlinkat(dir, os(name), AtFlags::empty())?);
    }
    if depth >= MAX_TREE_DEPTH {
        return Err(HostError::Link);
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let inner = rustix::fs::openat(dir, os(name), flags, Mode::empty())?;
    let mut names = Vec::new();
    for entry in rustix::fs::Dir::read_from(&inner)? {
        let entry = entry?;
        let entry_name = entry.file_name().to_bytes();
        if entry_name != b"." && entry_name != b".." {
            names.push(entry_name.to_vec());
        }
    }
    for entry_name in names {
        remove_tree(&inner, &entry_name, depth + 1)?;
    }
    Ok(rustix::fs::unlinkat(dir, os(name), AtFlags::REMOVEDIR)?)
}

/// Checks that `path` exists and that no component of it is a link: it is then its own
/// canonical form. A link is [`HostError::Link`], for the container to resolve.
pub(super) fn check_canonical(path: &Beneath) -> Result<(), HostError> {
    stat(path).map(drop)
}

/// The device and inode of a directory, opened at `root` and then one component of `rest` at
/// a time without following links.
#[cfg(target_os = "linux")]
fn dir_identity(root: &Path, rest: &[u8]) -> Result<(u64, u64), HostError> {
    let beneath = Beneath::new(root, rest).ok_or(HostError::Link)?;
    let fd = open_dirs(&beneath.root, &beneath.components)?;
    let stat = rustix::fs::fstat(&fd)?;
    Ok((widen(stat.st_dev), widen(stat.st_ino)))
}

/// Whether the container whose process is `pid` sees `source`, a directory of this machine,
/// at `destination` (review M7 H-1): `destination` in the process's root is the same
/// directory, by device and inode, as `source` here. A single-file mount fails, as does
/// anything guru may not look at.
#[cfg(target_os = "linux")]
pub(super) fn container_sees(pid: u32, source: &Path, destination: &[u8]) -> bool {
    let root = PathBuf::from(format!("/proc/{pid}/root"));
    match (dir_identity(source, b""), dir_identity(&root, destination)) {
        (Ok(ours), Ok(theirs)) => ours == theirs,
        _ => false,
    }
}

/// Whether the process `pid` runs in a mount namespace other than guru's, as a container's
/// does. A process in guru's own namespace sees guru's files: an engine elsewhere may report
/// the id of a process that happens to exist here.
#[cfg(target_os = "linux")]
pub(super) fn own_mount_namespace(pid: u32) -> bool {
    match (
        std::fs::read_link(format!("/proc/{pid}/ns/mnt")),
        std::fs::read_link("/proc/self/ns/mnt"),
    ) {
        (Ok(theirs), Ok(ours)) => theirs != ours,
        _ => false,
    }
}

/// The user id on this machine of the user `uid` in the container whose process is `pid`,
/// from its user namespace's map. A container in guru's own user namespace (a rootful engine
/// run by root) has guru's ids; its map would tell them in the parent namespace instead.
#[cfg(target_os = "linux")]
pub(super) fn host_uid(pid: u32, uid: u32) -> Option<u32> {
    let theirs = std::fs::read_link(format!("/proc/{pid}/ns/user")).ok()?;
    if std::fs::read_link("/proc/self/ns/user").ok()? == theirs {
        return Some(uid);
    }
    let map = std::fs::read_to_string(format!("/proc/{pid}/uid_map")).ok()?;
    map_uid(&map, uid)
}

/// Maps `uid` through the lines of a `uid_map` (`inside outside count`).
#[cfg(target_os = "linux")]
fn map_uid(map: &str, uid: u32) -> Option<u32> {
    map.lines().find_map(|line| {
        let mut fields = line.split_whitespace().map(str::parse::<u32>);
        let (Some(Ok(inside)), Some(Ok(outside)), Some(Ok(count))) =
            (fields.next(), fields.next(), fields.next())
        else {
            return None;
        };
        let offset = uid.checked_sub(inside)?;
        (offset < count)
            .then(|| outside.checked_add(offset))
            .flatten()
    })
}

/// The id of the user `name` in the `/etc/passwd` of the container whose process is `pid`,
/// read without following links and at most 1 MiB of it.
#[cfg(target_os = "linux")]
pub(super) fn container_user_id(pid: u32, name: &str) -> Option<u32> {
    use std::io::Read;
    let root = PathBuf::from(format!("/proc/{pid}/root"));
    let file = open_read(&Beneath::new(&root, b"etc/passwd")?).ok()?;
    let mut text = Vec::new();
    file.take(1 << 20).read_to_end(&mut text).ok()?;
    passwd_uid(&String::from_utf8_lossy(&text), name)
}

/// The user id of `name` in the lines of a `passwd` file (`name:password:uid:...`).
#[cfg(target_os = "linux")]
fn passwd_uid(text: &str, name: &str) -> Option<u32> {
    text.lines().find_map(|line| {
        let mut fields = line.split(':');
        (fields.next() == Some(name))
            .then(|| fields.nth(1).and_then(|uid| uid.parse().ok()))
            .flatten()
    })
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
    /// and its directory belong to `uid` (the user guru runs as) and the file has one link;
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
        // The replacement keeps the original's group (review M7 H-1); where it cannot, the
        // container writes the file in place of the host.
        if let Some(stat) = existing {
            let temp_gid = rustix::fs::fstat(&fd).map(|s| s.st_gid);
            let same = temp_gid.is_ok_and(|gid| gid == stat.gid);
            if !same
                && rustix::fs::fchown(&fd, None, Some(rustix::fs::Gid::from_raw(stat.gid))).is_err()
            {
                let _ = rustix::fs::unlinkat(&dir, os(&temp), AtFlags::empty());
                return Ok(None);
            }
        }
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

    #[test]
    fn directories_are_made_renamed_and_removed_without_following_links() {
        use crate::env::RemoveKind;
        let outside = tempfile::tempdir().expect("tempdir");
        std::fs::write(outside.path().join("keep"), "x").expect("write");
        let mount = tempfile::tempdir().expect("tempdir");
        let root = mount.path();
        create_dir(&beneath(root, "d")).expect("mkdir");
        assert!(root.join("d").is_dir());
        assert!(matches!(
            create_dir(&beneath(root, "d")),
            Err(HostError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists
        ));
        std::fs::write(root.join("d/f"), "data").expect("write");
        rename(&beneath(root, "d/f"), &beneath(root, "g")).expect("rename");
        assert_eq!(
            std::fs::read_to_string(root.join("g")).expect("read"),
            "data"
        );
        // A link is renamed or removed itself, and a path through one is the container's.
        std::os::unix::fs::symlink(outside.path(), root.join("link")).expect("link");
        assert!(matches!(
            create_dir(&beneath(root, "link/new")),
            Err(HostError::Link)
        ));
        assert!(matches!(
            remove(&beneath(root, "link/keep"), RemoveKind::File),
            Err(HostError::Link)
        ));
        std::fs::create_dir_all(root.join("tree/a/b")).expect("mkdir");
        std::fs::write(root.join("tree/a/b/c"), "x").expect("write");
        std::os::unix::fs::symlink(outside.path(), root.join("tree/a/out")).expect("link");
        assert!(matches!(
            remove(&beneath(root, "tree"), RemoveKind::EmptyDir),
            Err(HostError::Io(_))
        ));
        assert!(matches!(
            remove(&beneath(root, "tree"), RemoveKind::File),
            Err(HostError::Io(e)) if e.kind() == io::ErrorKind::IsADirectory
        ));
        remove(&beneath(root, "tree"), RemoveKind::Tree).expect("removes the tree");
        assert!(!root.join("tree").exists());
        assert!(
            outside.path().join("keep").exists(),
            "a link's target is never removed"
        );
        remove(&beneath(root, "link"), RemoveKind::File).expect("removes the link");
        assert!(outside.path().exists());
        remove(&beneath(root, "d"), RemoveKind::EmptyDir).expect("rmdir");
        remove(&beneath(root, "g"), RemoveKind::File).expect("rm");
        assert_eq!(std::fs::read_dir(root).expect("lists").count(), 0);
        // Different mounts are moved by the container.
        let other = tempfile::tempdir().expect("tempdir");
        std::fs::write(root.join("x"), "x").expect("write");
        assert!(matches!(
            rename(&beneath(root, "x"), &beneath(other.path(), "x")),
            Err(HostError::Link)
        ));
    }

    #[test]
    fn a_path_without_links_is_canonical_and_one_with_a_link_is_not() {
        let mount = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(mount.path().join("d")).expect("mkdir");
        std::fs::write(mount.path().join("d/f"), "x").expect("write");
        std::os::unix::fs::symlink("d", mount.path().join("link")).expect("link");
        check_canonical(&beneath(mount.path(), "d/f")).expect("canonical");
        assert!(matches!(
            check_canonical(&beneath(mount.path(), "link/f")),
            Err(HostError::Link)
        ));
        assert!(matches!(
            check_canonical(&beneath(mount.path(), "missing")),
            Err(HostError::Io(e)) if e.kind() == io::ErrorKind::NotFound
        ));
    }

    #[test]
    fn a_replacement_keeps_the_files_group() {
        // Review M7 H-1: the new file had the user's group, not the original's.
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("f");
        std::fs::write(&file, "old").expect("write");
        let own = rustix::process::getegid().as_raw();
        let other = if rustix::process::geteuid().is_root() {
            Some(own.wrapping_add(4242))
        } else {
            rustix::process::getgroups()
                .unwrap_or_default()
                .into_iter()
                .map(rustix::process::Gid::as_raw)
                .find(|&g| g != own)
        };
        let Some(group) = other else {
            eprintln!("notice: skipped: the user has no second group");
            return;
        };
        rustix::fs::chown(&file, None, Some(rustix::fs::Gid::from_raw(group))).expect("chgrp");
        let uid = rustix::process::geteuid().as_raw();
        let (write, mut temp, _) = HostWrite::begin(&beneath(dir.path(), "f"), uid, ".t")
            .expect("begins")
            .expect("allowed");
        temp.write_all(b"new").expect("writes");
        write.commit(&temp).expect("commits");
        assert_eq!(std::fs::read_to_string(&file).expect("reads"), "new");
        assert_eq!(std::fs::metadata(&file).expect("stat").gid(), group);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_mount_is_verified_by_the_directory_the_process_sees() {
        let source = tempfile::tempdir().expect("tempdir");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let pid = std::process::id();
        let path = source.path().to_string_lossy().into_owned();
        assert!(container_sees(pid, source.path(), path.as_bytes()));
        let other = elsewhere.path().to_string_lossy().into_owned();
        assert!(!container_sees(pid, source.path(), other.as_bytes()));
        // A single-file mount is not a directory.
        let file = source.path().join("f");
        std::fs::write(&file, "x").expect("write");
        let file_path = file.to_string_lossy().into_owned();
        assert!(!container_sees(pid, &file, file_path.as_bytes()));
        // guru's own process is in guru's mount namespace: no container is.
        assert!(!own_mount_namespace(pid));
        assert!(!own_mount_namespace(u32::MAX));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn container_users_map_to_host_users() {
        let rootless = "         0       1000          1\n         1     100000      65536\n";
        assert_eq!(map_uid(rootless, 0), Some(1000));
        assert_eq!(map_uid(rootless, 1000), Some(100_999));
        assert_eq!(map_uid(rootless, 65537), None);
        assert_eq!(map_uid("0 0 4294967295\n", 1000), Some(1000));
        assert_eq!(map_uid("garbage\n", 0), None);
        let passwd = "root:x:0:0:root:/root:/bin/sh\nvscode:x:1000:1000::/home/vscode:/bin/bash\n";
        assert_eq!(passwd_uid(passwd, "vscode"), Some(1000));
        assert_eq!(passwd_uid(passwd, "root"), Some(0));
        assert_eq!(passwd_uid(passwd, "nobody"), None);
        // A process in guru's own user namespace has guru's ids, even where that namespace
        // is itself mapped (as in a rootless development container).
        assert_eq!(host_uid(std::process::id(), 1234), Some(1234));
    }
}
