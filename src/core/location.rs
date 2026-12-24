//! Where files live: environments, paths, and locations (design §10.1, G3).
//!
//! These are plain data used by both the core (a buffer's location) and the services that act
//! on them, so they live in the core rather than in `env`.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

/// The scheme of SSH location names: `ssh://[user@]host[:port]/path` (design §10.1).
pub const SSH_SCHEME: &str = "ssh://";
/// The scheme of container location names: `container://name/path` (design §10.1).
pub const CONTAINER_SCHEME: &str = "container://";

/// Identifies an environment: the local machine, an SSH host, or a container.
///
/// Cloning is cheap: names are shared.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::location::EnvId;
///
/// let host: EnvId = "ssh://alice@build-01:2222".parse()?;
/// assert_eq!(host.to_string(), "ssh://alice@build-01:2222");
/// assert_eq!("local".parse::<EnvId>()?, EnvId::Local);
/// assert!("ssh://-oProxyCommand=x".parse::<EnvId>().is_err());
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum EnvId {
    /// The machine vied runs on.
    #[default]
    Local,
    /// An SSH host (design §10.3).
    Ssh(SshHost),
    /// A container (design §10.4).
    Container(ContainerName),
}

impl EnvId {
    /// Returns `true` for the local machine.
    #[must_use]
    pub fn is_local(&self) -> bool {
        matches!(self, EnvId::Local)
    }
}

impl fmt::Display for EnvId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EnvId::Local => f.write_str("local"),
            EnvId::Ssh(host) => write!(f, "{SSH_SCHEME}{host}"),
            EnvId::Container(name) => write!(f, "{CONTAINER_SCHEME}{name}"),
        }
    }
}

impl FromStr for EnvId {
    type Err = NameError;

    /// Parses `local`, `ssh://[user@]host[:port]`, or `container://name`: what
    /// [`EnvId`]'s `Display` writes.
    fn from_str(text: &str) -> Result<Self, NameError> {
        if text == "local" {
            return Ok(EnvId::Local);
        }
        match RemoteName::parse(text)? {
            Some(RemoteName {
                env,
                path: RemotePath::Default,
            }) => Ok(env),
            _ => Err(NameError::NotAnEnvironment(text.to_owned())),
        }
    }
}

/// What a name in an environment id names, for error messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NameKind {
    /// An SSH user name.
    User,
    /// An SSH host name or alias.
    Host,
    /// A container name or id.
    Container,
}

impl fmt::Display for NameKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NameKind::User => "user name",
            NameKind::Host => "host name",
            NameKind::Container => "container name",
        })
    }
}

/// An error in an environment or remote location name.
///
/// Names that could be read as options by `ssh` or `podman`, or that contain whitespace or
/// control characters, are rejected (G24). Messages show rejected text with Rust's escapes, so
/// that a control character never reaches the terminal.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    /// A name is empty.
    #[error("the {kind} is empty")]
    Empty {
        /// What the name names.
        kind: NameKind,
    },
    /// A name starts with `-`, so that a program would read it as an option.
    #[error("the {kind} {name:?} starts with \"-\"")]
    LeadingDash {
        /// What the name names.
        kind: NameKind,
        /// The name.
        name: String,
    },
    /// A name contains a character it cannot contain: whitespace, a control character, or a
    /// character with a meaning in location names (`/`, `@`, `:`).
    #[error("the {kind} {name:?} contains {character:?}")]
    BadCharacter {
        /// What the name names.
        kind: NameKind,
        /// The name.
        name: String,
        /// The first character it cannot contain.
        character: char,
    },
    /// A port is not a number from 1 to 65535.
    #[error("the port {0:?} is not a number from 1 to 65535")]
    Port(String),
    /// A remote path is not valid.
    #[error(transparent)]
    Path(#[from] PathError),
    /// The text names a location, or nothing, rather than an environment.
    #[error("{0:?} does not name an environment")]
    NotAnEnvironment(String),
}

/// A validated user, host, or container name (G24): not empty, not starting with `-`, and
/// without whitespace, control characters, or the characters that separate the parts of a
/// location name. Cloning is cheap.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EnvName(Arc<str>);

impl EnvName {
    /// Validates a name of the given kind.
    ///
    /// Container names must also be names `podman` and `docker` accept: a letter or digit
    /// followed by letters, digits, `_`, `.`, and `-`. Host names may contain `:` only for
    /// IPv6 addresses, which location names write in brackets.
    ///
    /// # Errors
    ///
    /// Returns a [`NameError`] naming the problem.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::location::{EnvName, NameKind};
    ///
    /// assert!(EnvName::new(NameKind::Host, "build-01").is_ok());
    /// assert!(EnvName::new(NameKind::Host, "-oProxyCommand=x").is_err());
    /// assert!(EnvName::new(NameKind::User, "a b").is_err());
    /// ```
    pub fn new(kind: NameKind, name: &str) -> Result<Self, NameError> {
        let Some(first) = name.chars().next() else {
            return Err(NameError::Empty { kind });
        };
        if first == '-' {
            return Err(NameError::LeadingDash {
                kind,
                name: name.to_owned(),
            });
        }
        let bad = |c: char| match kind {
            _ if c.is_whitespace() || c.is_control() => true,
            NameKind::User => matches!(c, '/' | '@' | ':'),
            NameKind::Host => matches!(c, '/' | '@' | '[' | ']'),
            NameKind::Container => !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')),
        };
        let leading_symbol = kind == NameKind::Container && !first.is_ascii_alphanumeric();
        if let Some(character) = name
            .chars()
            .find(|&c| bad(c))
            .or(leading_symbol.then_some(first))
        {
            return Err(NameError::BadCharacter {
                kind,
                name: name.to_owned(),
                character,
            });
        }
        Ok(Self(Arc::from(name)))
    }

    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for EnvName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

impl fmt::Display for EnvName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An SSH host as named in a location: an optional user, a host name or `~/.ssh/config`
/// alias, and an optional port. Unset parts come from the SSH configuration.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SshHost {
    user: Option<EnvName>,
    host: EnvName,
    port: Option<u16>,
}

impl SshHost {
    /// Validates the parts of an SSH host (G24).
    ///
    /// # Errors
    ///
    /// Returns a [`NameError`] if a name is invalid or the port is zero.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use vied::core::location::SshHost;
    ///
    /// let host = SshHost::new(Some("alice"), "build-01", Some(2222))?;
    /// assert_eq!(host.to_string(), "alice@build-01:2222");
    /// assert_eq!(host.destination(), "alice@build-01");
    /// # Ok(())
    /// # }
    /// ```
    pub fn new(user: Option<&str>, host: &str, port: Option<u16>) -> Result<Self, NameError> {
        if port == Some(0) {
            return Err(NameError::Port("0".to_owned()));
        }
        Ok(Self {
            user: user
                .map(|user| EnvName::new(NameKind::User, user))
                .transpose()?,
            host: EnvName::new(NameKind::Host, host)?,
            port,
        })
    }

    /// The user, if the location names one.
    #[must_use]
    pub fn user(&self) -> Option<&str> {
        self.user.as_ref().map(EnvName::as_str)
    }

    /// The host name or alias.
    #[must_use]
    pub fn host(&self) -> &str {
        self.host.as_str()
    }

    /// The port, if the location names one.
    #[must_use]
    pub fn port(&self) -> Option<u16> {
        self.port
    }

    /// The destination argument for `ssh`: `[user@]host`.
    #[must_use]
    pub fn destination(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}@{}", self.host),
            None => self.host.to_string(),
        }
    }
}

impl fmt::Display for SshHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(user) = &self.user {
            write!(f, "{user}@")?;
        }
        if self.host.as_str().contains(':') {
            write!(f, "[{}]", self.host)?;
        } else {
            write!(f, "{}", self.host)?;
        }
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        Ok(())
    }
}

/// A container's name or id, validated as [`EnvName::new`] describes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContainerName(EnvName);

impl ContainerName {
    /// Validates a container name or id (G24).
    ///
    /// # Errors
    ///
    /// Returns a [`NameError`] if the name is not one `podman` or `docker` accepts.
    pub fn new(name: &str) -> Result<Self, NameError> {
        EnvName::new(NameKind::Container, name).map(Self)
    }

    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Display for ContainerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Where a remote location name points within its environment.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RemotePath {
    /// No path (`ssh://host`): the environment's default directory, the home directory on SSH
    /// hosts and the working directory in containers.
    Default,
    /// A path relative to the home directory (`ssh://host/~/notes.md`); empty for the home
    /// directory itself.
    Home(String),
    /// An absolute path.
    Absolute(EnvPath),
}

/// A remote location name as typed: an environment and a path that may still need the
/// environment's home or default directory (design §10.1).
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::location::{RemoteName, RemotePath};
///
/// let name = RemoteName::parse("ssh://build-01/~/notes.md")?.ok_or("not remote")?;
/// assert_eq!(name.path, RemotePath::Home("notes.md".to_owned()));
/// assert_eq!(name.to_string(), "ssh://build-01/~/notes.md");
/// assert!(RemoteName::parse("notes.md")?.is_none());
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemoteName {
    /// The environment.
    pub env: EnvId,
    /// The path within it.
    pub path: RemotePath,
}

impl RemoteName {
    /// Parses `ssh://[user@]host[:port][/path]` (the host in brackets if it is an IPv6
    /// address) or `container://name[/path]`. A path of `/~` or starting with `/~/` is relative
    /// to the home directory; a path starting with `//` is the absolute path after the first
    /// `/`, so that `//~/x` names a directory `~` at the root.
    ///
    /// # Errors
    ///
    /// Returns a [`NameError`] if the text has one of these schemes but an invalid name, port,
    /// or path.
    pub fn parse(text: &str) -> Result<Option<RemoteName>, NameError> {
        if let Some(rest) = text.strip_prefix(SSH_SCHEME) {
            let (authority, path) = split_authority(rest);
            let host = parse_ssh_authority(authority)?;
            return Ok(Some(RemoteName {
                env: EnvId::Ssh(host),
                path: parse_remote_path(path)?,
            }));
        }
        if let Some(rest) = text.strip_prefix(CONTAINER_SCHEME) {
            let (name, path) = split_authority(rest);
            return Ok(Some(RemoteName {
                env: EnvId::Container(ContainerName::new(name)?),
                path: parse_remote_path(path)?,
            }));
        }
        Ok(None)
    }
}

impl fmt::Display for RemoteName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            RemotePath::Default => self.env.fmt(f),
            RemotePath::Home(rest) if rest.is_empty() => write!(f, "{}/~", self.env),
            RemotePath::Home(rest) => write!(f, "{}/~/{rest}", self.env),
            RemotePath::Absolute(path) => fmt_located(f, &self.env, path),
        }
    }
}

/// Splits `authority/path` at the first `/`.
fn split_authority(rest: &str) -> (&str, &str) {
    match rest.find('/') {
        Some(cut) => rest.split_at(cut),
        None => (rest, ""),
    }
}

/// Parses `[user@]host[:port]`, with an IPv6 host in brackets.
fn parse_ssh_authority(authority: &str) -> Result<SshHost, NameError> {
    let (user, host_port) = match authority.split_once('@') {
        Some((user, rest)) => (Some(user), rest),
        None => (None, authority),
    };
    let (host, port) = if let Some(bracketed) = host_port.strip_prefix('[') {
        match bracketed.split_once(']') {
            Some((host, "")) => (host, None),
            Some((host, port)) => match port.strip_prefix(':') {
                Some(port) => (host, Some(port)),
                None => (host_port, None),
            },
            None => (host_port, None),
        }
    } else {
        match host_port.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (host_port, None),
        }
    };
    // Only the plain decimal form is accepted (not `+22` or `022`), so that a name has one
    // spelling.
    let port = port
        .map(|text| {
            text.parse::<u16>()
                .ok()
                .filter(|&port| port != 0 && port.to_string() == text)
                .ok_or_else(|| NameError::Port(text.to_owned()))
        })
        .transpose()?;
    SshHost::new(user, host, port)
}

/// Parses the path of a remote location name.
fn parse_remote_path(path: &str) -> Result<RemotePath, NameError> {
    if path.is_empty() {
        return Ok(RemotePath::Default);
    }
    if path == "/~" {
        return Ok(RemotePath::Home(String::new()));
    }
    if let Some(rest) = path.strip_prefix("/~/") {
        return Ok(RemotePath::Home(rest.to_owned()));
    }
    // An extra `/` writes a path that would otherwise read as relative to the home directory
    // (see `fmt_located`).
    if let Some(rest) = path.strip_prefix('/').filter(|rest| rest.starts_with('/')) {
        return Ok(RemotePath::Absolute(EnvPath::new(rest)?));
    }
    Ok(RemotePath::Absolute(EnvPath::new(path)?))
}

/// Writes a location: the bare path on the local machine, and the environment followed by the
/// path elsewhere. A path that starts with a `~` directory or with `//` gets an extra `/`, so
/// that it does not read as relative to the home directory and reads back unchanged.
fn fmt_located(f: &mut fmt::Formatter<'_>, env: &EnvId, path: &EnvPath) -> fmt::Result {
    if env.is_local() {
        return fmt::Display::fmt(path, f);
    }
    let bytes = path.as_bytes();
    let extra = bytes == b"/~" || bytes.starts_with(b"/~/") || bytes.starts_with(b"//");
    write!(f, "{env}{}{path}", if extra { "/" } else { "" })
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
/// Local paths may be any bytes except NUL, so the path is stored as bytes (G3); remote
/// environments use only UTF-8 paths (design §10.1). Display is lossy and for people only: the
/// UI shows it through its sanitizer.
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
    /// Creates a location.
    #[must_use]
    pub fn new(env: EnvId, path: EnvPath) -> Self {
        Self { env, path }
    }

    /// Creates a location on the local machine.
    #[must_use]
    pub fn local(path: EnvPath) -> Self {
        Self {
            env: EnvId::Local,
            path,
        }
    }

    /// Returns a location in the same environment.
    #[must_use]
    pub fn with_path(&self, path: EnvPath) -> Self {
        Self {
            env: self.env.clone(),
            path,
        }
    }
}

impl fmt::Display for Location {
    /// Writes the path alone for local files, and a remote location name (`ssh://host/path`)
    /// otherwise, which [`RemoteName::parse`] reads back.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_located(f, &self.env, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn remote(text: &str) -> RemoteName {
        RemoteName::parse(text)
            .expect("valid name")
            .expect("remote name")
    }

    fn ssh(user: Option<&str>, host: &str, port: Option<u16>) -> EnvId {
        EnvId::Ssh(SshHost::new(user, host, port).expect("valid host"))
    }

    #[test]
    fn ssh_names_have_an_optional_user_port_and_path() {
        let name = remote("ssh://alice@build-01:2222/home/alice/project/src/main.rs");
        assert_eq!(name.env, ssh(Some("alice"), "build-01", Some(2222)));
        assert_eq!(
            name.path,
            RemotePath::Absolute(EnvPath::new("/home/alice/project/src/main.rs").expect("path"))
        );
        assert_eq!(remote("ssh://build-01").path, RemotePath::Default);
        assert_eq!(
            remote("ssh://build-01/").path,
            RemotePath::Absolute(EnvPath::new("/").expect("path"))
        );
        assert_eq!(
            remote("ssh://build-01/~").path,
            RemotePath::Home(String::new())
        );
        assert_eq!(
            remote("ssh://build-01/~/notes.md").path,
            RemotePath::Home("notes.md".to_owned())
        );
        assert_eq!(remote("ssh://[::1]:22/x").env, ssh(None, "::1", Some(22)));
        assert_eq!(remote("ssh://[fe80::1]").env.to_string(), "ssh://[fe80::1]");
    }

    #[test]
    fn container_names_follow_the_engines_rules() {
        let name = remote("container://my-devcontainer/workspaces/project/README.md");
        assert_eq!(
            name.env,
            EnvId::Container(ContainerName::new("my-devcontainer").expect("name"))
        );
        for bad in ["_x", ".x", "a:b", "a b", "a@b", "ä"] {
            assert!(
                ContainerName::new(bad).is_err(),
                "{bad:?} is not a container name"
            );
        }
    }

    #[test]
    fn names_that_programs_would_read_as_options_are_rejected() {
        for text in [
            "ssh://-oProxyCommand=sh/x",
            "ssh://-l@host/x",
            "ssh://host/x".replacen("host", "-host", 1).as_str(),
            "ssh://alice@-p1/x",
            "container://--privileged/x",
            "container://-it/x",
        ] {
            assert!(
                matches!(
                    RemoteName::parse(text),
                    Err(NameError::LeadingDash { .. } | NameError::BadCharacter { .. })
                ),
                "{text:?} is rejected"
            );
        }
    }

    #[test]
    fn names_with_whitespace_control_characters_or_bad_ports_are_rejected() {
        for text in [
            "ssh://a b/x",
            "ssh://ho\tst/x",
            "ssh://host\u{1b}[2J/x",
            "ssh://al ice@host/x",
            "ssh://a@b@c/x",
            "ssh://host:0/x",
            "ssh://host:65536/x",
            "ssh://host:+22/x",
            "ssh://host:022/x",
            "ssh://host:/x",
            "ssh:///x",
            "ssh://@host/x",
            "container:///x",
            "container://a\u{7f}/x",
        ] {
            assert!(RemoteName::parse(text).is_err(), "{text:?} is rejected");
        }
    }

    #[test]
    fn rejected_names_are_shown_with_escapes() {
        let error = RemoteName::parse("ssh://ho\u{1b}st/x").expect_err("rejected");
        let message = error.to_string();
        assert!(!message.chars().any(char::is_control), "{message:?}");
        assert!(message.contains("\\u{1b}"), "{message:?}");
    }

    #[test]
    fn other_names_are_not_remote() {
        for text in ["notes.md", "/etc/hosts", "~/x", "ssh:/x", "sftp://host/x"] {
            assert_eq!(RemoteName::parse(text), Ok(None), "{text:?}");
        }
    }

    #[test]
    fn remote_locations_are_shown_with_their_environment() {
        let location = Location::new(
            ssh(None, "build-01", None),
            EnvPath::new("/home/a/x.rs").expect("path"),
        );
        assert_eq!(location.to_string(), "ssh://build-01/home/a/x.rs");
        let tilde = Location::new(
            ssh(None, "build-01", None),
            EnvPath::new("/~/x").expect("path"),
        );
        assert_eq!(tilde.to_string(), "ssh://build-01//~/x");
        assert_eq!(
            remote(&tilde.to_string()).path,
            RemotePath::Absolute(tilde.path.clone())
        );
        assert_eq!(
            Location::local(EnvPath::new("/~/x").expect("path")).to_string(),
            "/~/x"
        );
    }

    #[test]
    fn environment_ids_round_trip_through_their_names() {
        for text in [
            "local",
            "ssh://host",
            "ssh://u@host:1",
            "ssh://[::1]:2",
            "container://c",
        ] {
            let id: EnvId = text.parse().expect("an id");
            assert_eq!(id.to_string(), text);
        }
        assert!("ssh://host/x".parse::<EnvId>().is_err());
        assert!("other".parse::<EnvId>().is_err());
    }

    fn user() -> impl Strategy<Value = Option<String>> {
        proptest::option::of("[a-z_][a-z0-9_.-]{0,8}")
    }

    fn host() -> impl Strategy<Value = String> {
        prop_oneof!["[a-z0-9][a-z0-9.-]{0,12}", "[0-9a-f]{0,4}:[0-9a-f:]{0,10}"]
    }

    fn path() -> impl Strategy<Value = String> {
        proptest::collection::vec("[a-zé~. ]{0,4}", 0..5).prop_map(|parts| {
            parts.iter().fold(String::new(), |mut path, part| {
                path.push('/');
                path.push_str(part);
                path
            })
        })
    }

    proptest! {
        #[test]
        fn ssh_locations_round_trip(
            user in user(),
            host in host(),
            port in proptest::option::of(1..=u16::MAX),
            path in path(),
        ) {
            let env = ssh(user.as_deref(), &host, port);
            let path = EnvPath::new(if path.is_empty() { "/".to_owned() } else { path })
                .expect("path");
            let location = Location::new(env.clone(), path.clone());
            let parsed = remote(&location.to_string());
            prop_assert_eq!(parsed.env, env);
            prop_assert_eq!(parsed.path, RemotePath::Absolute(path));
        }

        #[test]
        fn remote_names_round_trip(
            name in "[a-zA-Z0-9][a-zA-Z0-9_.-]{0,12}",
            home in proptest::option::of("[a-z~. /]{0,10}"),
        ) {
            let env = EnvId::Container(ContainerName::new(&name).expect("name"));
            let path = home.map_or(RemotePath::Default, RemotePath::Home);
            let original = RemoteName { env, path };
            prop_assert_eq!(remote(&original.to_string()), original);
        }

        #[test]
        fn names_starting_with_a_dash_or_holding_whitespace_are_rejected(
            prefix in "[a-z]{0,3}",
            bad in prop_oneof![Just('-'), Just(' '), Just('\t'), Just('\n'), Just('\u{0}'),
                Just('\u{1b}'), Just('\u{85}'), Just('\u{a0}'), Just('\u{2028}')],
            suffix in "[a-z]{0,3}",
            kind in prop_oneof![Just(NameKind::User), Just(NameKind::Host),
                Just(NameKind::Container)],
        ) {
            // A dash is allowed after the first character.
            prop_assume!(!(bad == '-' && !prefix.is_empty()));
            let name = format!("{prefix}{bad}{suffix}");
            prop_assert!(EnvName::new(kind, &name).is_err());
        }
    }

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
