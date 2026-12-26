//! Remote environments, the pure side (design §10, plan M7): the state of a connection, the
//! messages between the editor core and the application's environment registry, interactive
//! authentication prompts (design Q1, G23), and the parser of the `Host` entries of
//! `~/.ssh/config`, which complete SSH host names.
//!
//! The registry creates SSH and container environments on demand and connects them lazily,
//! on their first operation; it reports every change of a connection as
//! [`RemoteEvent::Status`], which tells the core the environment's home directory, so that
//! `ssh://host/~/notes.md` can be resolved.

use std::fmt;

use zeroize::Zeroizing;

use crate::core::location::{EnvId, EnvPath};

/// What a connected environment reports about itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EnvInfo {
    /// The home directory, for `~/` (`ssh://host/~/notes.md`).
    pub home: Option<EnvPath>,
    /// The default directory, for a location name without a path (`ssh://host`): the home
    /// directory on SSH hosts, the working directory in containers.
    pub workdir: Option<EnvPath>,
}

/// The state of a remote environment's connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvState {
    /// Connecting, or reconnecting.
    Connecting,
    /// Connected.
    Connected(EnvInfo),
    /// The connection was lost or closed (after being idle, design §10.1); buffers keep their
    /// text, and the next operation reconnects.
    Disconnected {
        /// Why, for people.
        reason: String,
    },
    /// Connecting failed.
    Failed {
        /// Why, for people.
        message: String,
    },
}

impl EnvState {
    /// The word the status line shows after the environment's name, if any.
    #[must_use]
    pub fn label(&self) -> Option<&'static str> {
        match self {
            EnvState::Connecting => Some("connecting"),
            EnvState::Connected(_) => None,
            EnvState::Disconnected { .. } => Some("disconnected"),
            EnvState::Failed { .. } => Some("failed"),
        }
    }
}

/// What an authentication prompt asks for (OpenSSH's `SSH_ASKPASS_PROMPT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AskpassKind {
    /// Hidden input: a password, passphrase, or one-time code.
    Secret,
    /// A yes-or-no question.
    Confirm,
    /// A notice that needs no answer, such as "touch your security key"; it closes when the
    /// connection goes on.
    Notice,
}

/// A secret the user typed: its memory is cleared when it is dropped (`zeroize`, G23), and
/// it never appears in `Debug` output.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    /// Wraps a secret.
    #[must_use]
    pub fn new(text: Zeroizing<String>) -> Self {
        Self(text)
    }

    /// Returns the secret's text.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// A prompt from `ssh` while it connects, relayed by the askpass helper (design Q1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskpassPrompt {
    /// The prompt's id, which the answer repeats.
    pub id: u64,
    /// The environment being connected, which the prompt names (G23).
    pub env: EnvId,
    /// The text `ssh` shows, such as `alice@build-01's password:`.
    pub text: String,
    /// What it asks for.
    pub kind: AskpassKind,
}

/// A running container, for `:Container attach`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerSummary {
    /// Its name.
    pub name: String,
    /// Its image.
    pub image: String,
    /// The local folder of a devcontainer (its `devcontainer.local_folder` label).
    pub local_folder: Option<String>,
}

/// The result of `devcontainer up`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerUp {
    /// The container's id.
    pub container: String,
    /// The folder of the workspace inside the container.
    pub workspace: Option<String>,
}

/// A message from the environment registry to the core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteEvent {
    /// An environment's connection changed.
    Status {
        /// The environment.
        env: EnvId,
        /// Its new state.
        state: EnvState,
    },
    /// The host aliases of `~/.ssh/config`, for completion.
    SshHosts(Vec<String>),
    /// `ssh` asks something while connecting; answered with [`RemoteCommand::AskpassAnswer`].
    Askpass(AskpassPrompt),
    /// A prompt is no longer wanted: the connection went on or gave up.
    AskpassClosed {
        /// The prompt.
        id: u64,
    },
    /// The running containers, for `:Container attach`.
    Containers(Result<Vec<ContainerSummary>, String>),
    /// Output of `:Container up`, for its log.
    ContainerUpLog(String),
    /// `:Container up` ended.
    ContainerUpDone(Result<ContainerUp, String>),
}

/// A command from the core to the environment registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteCommand {
    /// Connect, if not connected; the answer is [`RemoteEvent::Status`].
    Connect(EnvId),
    /// Close the connection and connect again (`:Remote reconnect`).
    Reconnect(EnvId),
    /// Close the connection (`:Remote disconnect`); the next operation reconnects.
    Disconnect(EnvId),
    /// The answer to a [`RemoteEvent::Askpass`] prompt; `None` if it was cancelled.
    AskpassAnswer {
        /// The prompt.
        id: u64,
        /// What the user typed, or `yes` to a question.
        answer: Option<Secret>,
    },
    /// List the running containers; the answer is [`RemoteEvent::Containers`].
    ListContainers,
    /// Start a devcontainer with the Dev Containers CLI (`:Container up`); the answers are
    /// [`RemoteEvent::ContainerUpLog`] and [`RemoteEvent::ContainerUpDone`].
    ContainerUp {
        /// The local workspace folder.
        workspace: EnvPath,
        /// Its `devcontainer.json`, if not the one the CLI finds.
        config: Option<EnvPath>,
    },
    /// The remote environments whose files the windows of all tab pages show, sorted, sent
    /// whenever they change: their connections are not closed for being idle.
    Shown(Vec<EnvId>),
}

/// Returns the host aliases that the `Host` lines of an OpenSSH client configuration name,
/// without patterns (`*`, `?`) and negations (`!`), and only names that location names accept
/// (G24), in the order they appear and without repeats.
///
/// # Examples
///
/// ```
/// use guru::core::remote::ssh_config_hosts;
///
/// let config = "Host build-01 build-02\n  HostName 10.0.0.1\nHost *.corp !x\nhost Dev\n";
/// assert_eq!(ssh_config_hosts(config), ["build-01", "build-02", "Dev"]);
/// ```
#[must_use]
pub fn ssh_config_hosts(text: &str) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        // Keywords are case-insensitive and may be followed by `=` (`ssh_config(5)`).
        let Some((keyword, rest)) = line.split_once(|c: char| c.is_whitespace() || c == '=') else {
            continue;
        };
        if !keyword.eq_ignore_ascii_case("host") {
            continue;
        }
        let names = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
        for name in config_words(names) {
            // A quoted name with a space in it fails the check of location names.
            let pattern = name.contains(['*', '?', '!']);
            let valid =
                crate::core::location::EnvName::new(crate::core::location::NameKind::Host, &name)
                    .is_ok();
            if !pattern && valid && !hosts.contains(&name) {
                hosts.push(name);
            }
        }
    }
    hosts
}

/// The arguments of an `ssh_config` line, split as OpenSSH splits them (review M7 L-1): at
/// spaces and tabs outside quotes (`"` or `'`, which may start anywhere in a word), with a `\`
/// before a quote, a `\`, or (outside quotes) a space taking it as it is; a `#` that starts a
/// word starts a comment, which ends the line.
fn config_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.next_if(|&c| c == ' ' || c == '\t').is_some() {}
        if matches!(chars.peek(), None | Some('#')) {
            return words;
        }
        let mut word = String::new();
        let mut quote = None;
        while let Some(c) = chars.next() {
            let escaped = c == '\\'
                && match chars.peek() {
                    Some('\'' | '"' | '\\') => true,
                    Some(' ') => quote.is_none(),
                    _ => false,
                };
            match (c, quote) {
                _ if escaped => word.extend(chars.next()),
                (' ' | '\t', None) => break,
                ('"' | '\'', None) => quote = Some(c),
                (c, Some(q)) if c == q => quote = None,
                _ => word.push(c),
            }
        }
        words.push(word);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_lines_are_read_with_any_case_and_equals_signs() {
        let config = "# comment\nHOST=a\n  host  b \"c\"\nMatch host d\nHost e\nHost a\n";
        assert_eq!(ssh_config_hosts(config), ["a", "b", "c", "e"]);
    }

    #[test]
    fn host_lines_lose_comments_and_keep_quoted_words_whole() {
        // Review M7 L-1: a quoted name with a space became two names, and the words of a
        // comment became names.
        let config = "Host \"my box\" prod # the build box\n\
                      Host 'q'uoted mid#dle #gone\n\
                      Host a\\ b \"c\"d\tlast\n";
        // A `#` inside a word is part of it, as OpenSSH reads it.
        assert_eq!(
            ssh_config_hosts(config),
            ["prod", "quoted", "mid#dle", "cd", "last"]
        );
        assert_eq!(
            config_words(r#"a\ b "c d" 'e"f' g\"h #x"#),
            ["a b", "c d", "e\"f", "g\"h"]
        );
        assert!(config_words("  # all comment").is_empty());
    }

    #[test]
    fn hosts_that_would_be_options_are_left_out() {
        assert_eq!(ssh_config_hosts("Host -oProxyCommand=x ok\n"), ["ok"]);
    }

    #[test]
    fn secrets_stay_out_of_debug_output() {
        let secret = Secret::new(Zeroizing::new("hunter2".to_owned()));
        let command = RemoteCommand::AskpassAnswer {
            id: 1,
            answer: Some(secret.clone()),
        };
        assert!(!format!("{command:?}").contains("hunter2"));
        assert_eq!(secret.expose(), "hunter2");
    }
}
