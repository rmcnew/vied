//! Where files live: environments, paths, and locations (design §10.1, G3).
//!
//! These are plain data used by both the core (a buffer's location) and the services that act
//! on them, so they live in the core rather than in `env`.

use std::fmt;

/// Identifies an environment: the local machine, and later SSH hosts and containers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum EnvId {
    /// The machine vied runs on.
    #[default]
    Local,
}

impl fmt::Display for EnvId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EnvId::Local => f.write_str("local"),
        }
    }
}

/// An error in a path given to [`EnvPath::new`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    /// The path does not start with `/`.
    #[error("path is not absolute: {0}")]
    NotAbsolute(String),
    /// The path contains a NUL byte, which POSIX paths cannot contain.
    #[error("path contains a NUL byte: {0}")]
    ContainsNul(String),
}

/// An absolute POSIX path within an environment.
///
/// Local paths may be any bytes except NUL, so the path is stored as bytes (G3); remote paths
/// are additionally required to be UTF-8 when remote environments arrive. Display is lossy and
/// for people only: the UI shows it through its sanitizer.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::location::EnvPath;
///
/// let path = EnvPath::new("/home/alice/notes.md")?;
/// assert_eq!(path.file_name(), Some(&b"notes.md"[..]));
/// assert_eq!(path.join(b"x")?.to_string(), "/home/alice/notes.md/x");
/// assert!(EnvPath::new("relative/path").is_err());
/// # Ok(())
/// # }
/// ```
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EnvPath(Vec<u8>);

impl EnvPath {
    /// Validates an absolute path.
    ///
    /// # Errors
    ///
    /// Returns [`PathError::NotAbsolute`] if the path does not start with `/`, and
    /// [`PathError::ContainsNul`] if it contains a NUL byte.
    pub fn new(path: impl Into<Vec<u8>>) -> Result<Self, PathError> {
        let bytes = path.into();
        if bytes.first() != Some(&b'/') {
            return Err(PathError::NotAbsolute(lossy(&bytes)));
        }
        if bytes.contains(&0) {
            return Err(PathError::ContainsNul(lossy(&bytes)));
        }
        Ok(Self(bytes))
    }

    /// Converts a local file-system path.
    ///
    /// # Errors
    ///
    /// Returns a [`PathError`] if the path is not absolute or contains a NUL byte.
    pub fn from_local(path: &std::path::Path) -> Result<Self, PathError> {
        use std::os::unix::ffi::OsStrExt;
        Self::new(path.as_os_str().as_bytes())
    }

    /// Returns the path as a local file-system path.
    #[must_use]
    pub fn to_local(&self) -> std::path::PathBuf {
        use std::os::unix::ffi::OsStrExt;
        std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&self.0))
    }

    /// Returns the raw bytes of the path.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Returns the last component, or `None` for `/`.
    #[must_use]
    pub fn file_name(&self) -> Option<&[u8]> {
        self.0
            .split(|&b| b == b'/')
            .rev()
            .find(|component| !component.is_empty())
    }

    /// Returns the parent directory, or `None` for `/`.
    #[must_use]
    pub fn parent(&self) -> Option<EnvPath> {
        let trimmed = self.0.strip_suffix(b"/").unwrap_or(&self.0);
        let cut = trimmed.iter().rposition(|&b| b == b'/')?;
        let parent = if cut == 0 {
            &b"/"[..]
        } else {
            trimmed.get(..cut)?
        };
        Some(Self(parent.to_vec()))
    }

    /// Appends a relative component.
    ///
    /// # Errors
    ///
    /// Returns [`PathError::ContainsNul`] if `component` contains a NUL byte.
    pub fn join(&self, component: &[u8]) -> Result<EnvPath, PathError> {
        let mut bytes = self.0.clone();
        if bytes.last() != Some(&b'/') {
            bytes.push(b'/');
        }
        bytes.extend_from_slice(component.strip_prefix(b"/").unwrap_or(component));
        Self::new(bytes)
    }
}

impl fmt::Debug for EnvPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EnvPath({:?})", lossy(&self.0))
    }
}

impl fmt::Display for EnvPath {
    /// Shows the path lossily; invalid UTF-8 becomes U+FFFD.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&String::from_utf8_lossy(&self.0))
    }
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A file's identity: an environment and an absolute path within it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Location {
    /// The environment.
    pub env: EnvId,
    /// The path within the environment.
    pub path: EnvPath,
}

impl Location {
    /// Creates a location on the local machine.
    #[must_use]
    pub fn local(path: EnvPath) -> Self {
        Self {
            env: EnvId::Local,
            path,
        }
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.env {
            EnvId::Local => self.path.fmt(f),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_relative_and_nul_paths() {
        assert!(matches!(
            EnvPath::new("a/b"),
            Err(PathError::NotAbsolute(_))
        ));
        assert!(matches!(
            EnvPath::new(&b"/a\0b"[..]),
            Err(PathError::ContainsNul(_))
        ));
    }

    #[test]
    fn non_utf8_local_paths_round_trip() -> Result<(), PathError> {
        let path = EnvPath::new(&b"/tmp/\xff\xfe"[..])?;
        assert_eq!(EnvPath::from_local(&path.to_local())?, path);
        assert_eq!(path.file_name(), Some(&b"\xff\xfe"[..]));
        Ok(())
    }

    #[test]
    fn parents_walk_up_to_the_root() -> Result<(), PathError> {
        let path = EnvPath::new("/a/b/")?;
        let parent = path.parent();
        assert_eq!(
            parent.as_ref().map(ToString::to_string).as_deref(),
            Some("/a")
        );
        assert_eq!(
            EnvPath::new("/a")?
                .parent()
                .map(|p| p.to_string())
                .as_deref(),
            Some("/")
        );
        assert_eq!(EnvPath::new("/")?.parent(), None);
        Ok(())
    }
}
