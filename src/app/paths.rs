//! guru's directories (design §18).
//!
//! The XDG base directories are resolved from an injected environment lookup, not from the
//! process environment directly, so that tests never need `std::env::set_var` (which is
//! `unsafe` in edition 2024). The same XDG rules apply on Linux and macOS.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// Reads environment variables.
pub trait EnvLookup: Send + Sync {
    /// Returns the value of `name`, if set.
    fn var_os(&self, name: &str) -> Option<OsString>;
}

/// The process environment.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessEnv;

impl EnvLookup for ProcessEnv {
    fn var_os(&self, name: &str) -> Option<OsString> {
        std::env::var_os(name)
    }
}

impl<F> EnvLookup for F
where
    F: Fn(&str) -> Option<OsString> + Send + Sync,
{
    fn var_os(&self, name: &str) -> Option<OsString> {
        self(name)
    }
}

/// An error in finding guru's directories.
#[derive(Debug, thiserror::Error)]
pub enum PathsError {
    /// `HOME` is not set to an absolute path.
    #[error(
        "HOME is not set to an absolute path, so guru cannot find its configuration and state directories"
    )]
    NoHome,
    /// A directory could not be created or made private.
    #[error("could not set up the private directory {path}: {source}")]
    Create {
        /// The directory.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },
}

/// guru's directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    /// `$XDG_CONFIG_HOME/guru`.
    pub config: PathBuf,
    /// `$XDG_STATE_HOME/guru`.
    pub state: PathBuf,
    /// `$XDG_CACHE_HOME/guru`.
    pub cache: PathBuf,
    /// `$XDG_RUNTIME_DIR/guru`, if the system has a runtime directory (macOS does not).
    pub runtime: Option<PathBuf>,
}

impl Dirs {
    /// The user configuration file.
    #[must_use]
    pub fn config_file(&self) -> PathBuf {
        self.config.join("config.toml")
    }

    /// Where log files go.
    #[must_use]
    pub fn log_dir(&self) -> PathBuf {
        self.state.join("log")
    }

    /// Where crash reports go.
    #[must_use]
    pub fn crash_dir(&self) -> PathBuf {
        self.state.join("crash")
    }

    /// Where copies of files written in place are kept until the write succeeds.
    #[must_use]
    pub fn backup_dir(&self) -> PathBuf {
        self.state.join("backup")
    }

    /// Where such copies of skip-list paths are kept (G26), if there is a runtime directory.
    #[must_use]
    pub fn runtime_backup_dir(&self) -> Option<PathBuf> {
        self.runtime.as_ref().map(|dir| dir.join("backup"))
    }

    /// Where crash-recovery data goes (design §5.7).
    #[must_use]
    pub fn recovery_dir(&self) -> PathBuf {
        self.state.join("recovery")
    }

    /// Where undo files go (plan M9.1).
    #[must_use]
    pub fn undo_dir(&self) -> PathBuf {
        self.state.join("undo")
    }

    /// Where recovery data for skip-list paths goes (D38), if there is a runtime directory.
    #[must_use]
    pub fn runtime_recovery_dir(&self) -> Option<PathBuf> {
        self.runtime.as_ref().map(|dir| dir.join("recovery"))
    }
}

/// An absolute path from a variable; the XDG specification says relative values are ignored.
fn absolute_var(env: &dyn EnvLookup, name: &str) -> Option<PathBuf> {
    env.var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Resolves guru's directories.
///
/// # Errors
///
/// Returns [`PathsError::NoHome`] if `HOME` is missing or relative.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use std::ffi::OsString;
/// use guru::app::paths::resolve;
///
/// let env = |name: &str| (name == "HOME").then(|| OsString::from("/home/alice"));
/// let dirs = resolve(&env)?;
/// assert_eq!(dirs.state.to_str(), Some("/home/alice/.local/state/guru"));
/// assert_eq!(dirs.runtime, None);
/// # Ok(())
/// # }
/// ```
pub fn resolve(env: &dyn EnvLookup) -> Result<Dirs, PathsError> {
    let home = absolute_var(env, "HOME").ok_or(PathsError::NoHome)?;
    let base =
        |var: &str, default: &str| absolute_var(env, var).unwrap_or_else(|| home.join(default));
    Ok(Dirs {
        config: base("XDG_CONFIG_HOME", ".config").join("guru"),
        state: base("XDG_STATE_HOME", ".local/state").join("guru"),
        cache: base("XDG_CACHE_HOME", ".cache").join("guru"),
        runtime: absolute_var(env, "XDG_RUNTIME_DIR").map(|d| d.join("guru")),
    })
}

/// Why guru refuses to use a path for its private files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum UnsafePath {
    /// The path is a symbolic link, which could lead anywhere.
    #[error("it is a symbolic link")]
    Symlink,
    /// A directory was expected.
    #[error("it is not a directory")]
    NotADirectory,
    /// A regular file was expected.
    #[error("it is not a regular file")]
    NotAFile,
    /// The path named another file after it was opened.
    #[error("it was replaced while being opened")]
    Replaced,
}

fn unsafe_path(problem: UnsafePath) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, problem)
}

/// Checks that the object `opened` is the one `path` names now, without following a final
/// symbolic link, so that a path swapped for a link after the checks is noticed.
fn check_same(opened: &std::fs::Metadata, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let named = std::fs::symlink_metadata(path)?;
    if named.file_type().is_symlink() {
        return Err(unsafe_path(UnsafePath::Symlink));
    }
    if (named.dev(), named.ino()) != (opened.dev(), opened.ino()) {
        return Err(unsafe_path(UnsafePath::Replaced));
    }
    Ok(())
}

/// Creates a directory (and its parents) that only the user can enter, and makes an existing
/// one so: mode 0700. Parents that already exist are left as they are, and may be symbolic
/// links; the directory itself must be a real directory, not a symbolic link. Its mode is set
/// through an open handle that is checked to be the directory the path names, so a path
/// swapped meanwhile is refused rather than changed.
///
/// This is the blocking form, for the panic hook; startup uses [`ensure_private_dir`].
///
/// # Errors
///
/// Returns the I/O error if the directory cannot be created, opened, or changed, and one of
/// kind [`io::ErrorKind::InvalidInput`] carrying an [`UnsafePath`] if the path is a symbolic
/// link or not a directory.
pub fn make_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let named = std::fs::symlink_metadata(path)?;
    if named.file_type().is_symlink() {
        return Err(unsafe_path(UnsafePath::Symlink));
    }
    if !named.is_dir() {
        return Err(unsafe_path(UnsafePath::NotADirectory));
    }
    let dir = std::fs::File::open(path)?;
    let opened = dir.metadata()?;
    if !opened.is_dir() {
        return Err(unsafe_path(UnsafePath::NotADirectory));
    }
    check_same(&opened, path)?;
    dir.set_permissions(std::fs::Permissions::from_mode(0o700))
}

/// Opens a file for appending that only the user can read: mode 0600, set on new and existing
/// files. The file must be a regular file, not a symbolic link, and is checked through the open
/// handle as in [`make_private_dir`].
///
/// # Errors
///
/// Returns the I/O error if the file cannot be opened or changed, and one of kind
/// [`io::ErrorKind::InvalidInput`] carrying an [`UnsafePath`] if the path is a symbolic link
/// or not a regular file.
pub fn open_private_file(path: &Path) -> io::Result<std::fs::File> {
    use rustix::fs::{Mode, OFlags};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let fd = match rustix::fs::open(
        path,
        OFlags::WRONLY
            | OFlags::CREATE
            | OFlags::APPEND
            | OFlags::NOFOLLOW
            | OFlags::NONBLOCK
            | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::LOOP) => return Err(unsafe_path(UnsafePath::Symlink)),
        Err(rustix::io::Errno::ISDIR | rustix::io::Errno::NXIO) => {
            return Err(unsafe_path(UnsafePath::NotAFile));
        }
        Err(errno) => {
            // BSDs return EMLINK or EFTYPE for O_NOFOLLOW on a symbolic link.
            if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(unsafe_path(UnsafePath::Symlink));
            }
            return Err(io::Error::from(errno));
        }
    };
    let file = std::fs::File::from(fd);
    let opened = file.metadata()?;
    if !opened.is_file() {
        return Err(unsafe_path(UnsafePath::NotAFile));
    }
    if opened.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the private file belongs to another user",
        ));
    }
    check_same(&opened, path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

/// Creates a private directory as [`make_private_dir`] does, on a blocking thread.
///
/// # Errors
///
/// Returns [`PathsError::Create`] if the directory cannot be created or made private.
pub async fn ensure_private_dir(path: &Path) -> Result<(), PathsError> {
    let owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || make_private_dir(&owned))
        .await
        .unwrap_or_else(|join| Err(io::Error::other(join.to_string())))
        .map_err(|source| PathsError::Create {
            path: path.to_path_buf(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_variables_override_the_defaults_when_absolute() -> Result<(), PathsError> {
        let env = |name: &str| match name {
            "HOME" => Some(OsString::from("/h")),
            "XDG_CONFIG_HOME" => Some(OsString::from("/cfg")),
            "XDG_STATE_HOME" => Some(OsString::from("relative/state")),
            "XDG_RUNTIME_DIR" => Some(OsString::from("/run/user/1000")),
            _ => None,
        };
        let dirs = resolve(&env)?;
        assert_eq!(dirs.config, PathBuf::from("/cfg/guru"));
        assert_eq!(dirs.state, PathBuf::from("/h/.local/state/guru"));
        assert_eq!(dirs.cache, PathBuf::from("/h/.cache/guru"));
        assert_eq!(dirs.runtime, Some(PathBuf::from("/run/user/1000/guru")));
        assert_eq!(dirs.config_file(), PathBuf::from("/cfg/guru/config.toml"));
        Ok(())
    }

    #[test]
    fn a_missing_or_relative_home_is_an_error() {
        let none = |_: &str| None;
        assert!(matches!(resolve(&none), Err(PathsError::NoHome)));
        let relative = |name: &str| (name == "HOME").then(|| OsString::from("home"));
        assert!(matches!(resolve(&relative), Err(PathsError::NoHome)));
    }

    fn mode(path: &Path) -> io::Result<u32> {
        use std::os::unix::fs::PermissionsExt;
        Ok(std::fs::symlink_metadata(path)?.permissions().mode() & 0o777)
    }

    fn unsafe_kind(error: &io::Error) -> Option<UnsafePath> {
        error
            .get_ref()
            .and_then(|e| e.downcast_ref::<UnsafePath>())
            .copied()
    }

    #[tokio::test]
    async fn private_directories_have_mode_0700() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("a/b");
        ensure_private_dir(&dir).await?;
        // Finding M0-3.2: every directory created on the way is private, not only the last.
        assert_eq!(mode(&tmp.path().join("a"))?, 0o700);
        assert_eq!(mode(&dir)?, 0o700);
        // An existing directory is made private.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))?;
        make_private_dir(&dir)?;
        assert_eq!(mode(&dir)?, 0o700);
        Ok(())
    }

    #[test]
    fn private_directories_refuse_symbolic_links_and_files() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir()?;
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere)?;
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o755))?;
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&elsewhere, &link)?;
        let error = make_private_dir(&link).err();
        assert_eq!(
            error.as_ref().and_then(unsafe_kind),
            Some(UnsafePath::Symlink)
        );
        assert_eq!(mode(&elsewhere)?, 0o755, "the link's target is left alone");

        let file = tmp.path().join("file");
        std::fs::write(&file, "")?;
        let error = make_private_dir(&file).err();
        assert!(error.is_some());
        Ok(())
    }

    #[test]
    fn private_files_are_0600_and_refuse_symbolic_links() -> io::Result<()> {
        use std::io::Write;
        let tmp = tempfile::tempdir()?;
        let log = tmp.path().join("guru.log");
        open_private_file(&log)?.write_all(b"one\n")?;
        assert_eq!(mode(&log)?, 0o600);
        open_private_file(&log)?.write_all(b"two\n")?;
        assert_eq!(std::fs::read_to_string(&log)?, "one\ntwo\n");

        let target = tmp.path().join("target");
        std::fs::write(&target, "keep")?;
        let link = tmp.path().join("link.log");
        std::os::unix::fs::symlink(&target, &link)?;
        let error = open_private_file(&link).err();
        assert_eq!(
            error.as_ref().and_then(unsafe_kind),
            Some(UnsafePath::Symlink)
        );
        assert_eq!(std::fs::read_to_string(&target)?, "keep");

        let error = open_private_file(tmp.path()).err();
        assert_eq!(
            error.as_ref().and_then(unsafe_kind),
            Some(UnsafePath::NotAFile)
        );
        Ok(())
    }

    #[test]
    fn private_files_refuse_dangling_links_and_fifos() -> io::Result<()> {
        use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
        let tmp = tempfile::tempdir()?;
        let missing = tmp.path().join("missing-target");
        let dangling = tmp.path().join("dangling.log");
        std::os::unix::fs::symlink(&missing, &dangling)?;
        let error = open_private_file(&dangling).err();
        assert_eq!(
            error.as_ref().and_then(unsafe_kind),
            Some(UnsafePath::Symlink)
        );
        assert!(
            !missing.exists(),
            "opening a dangling link must not create its target"
        );

        let fifo = tmp.path().join("pipe.log");
        mkfifoat(CWD, &fifo, Mode::RUSR | Mode::WUSR)?;
        // No reader: must fail immediately with NotAFile instead of blocking.
        let error = open_private_file(&fifo).err();
        assert_eq!(
            error.as_ref().and_then(unsafe_kind),
            Some(UnsafePath::NotAFile)
        );
        // With a reader open: must still refuse the FIFO without writing to it.
        let _reader = open(&fifo, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty())?;
        let error = open_private_file(&fifo).err();
        assert_eq!(
            error.as_ref().and_then(unsafe_kind),
            Some(UnsafePath::NotAFile)
        );
        Ok(())
    }
}
