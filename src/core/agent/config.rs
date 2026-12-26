//! The configuration of AI agents (design §16.1, §17.2, plan M8.1): the built-in presets and
//! `[agents.<name>]` tables.
//!
//! Presets only name commands; guru installs nothing. An agent runs in the environment of the
//! project it works on (design D24), so its program, and its credentials, must be there
//! (design Q2): nothing from guru's own environment is passed on to it but the variables its
//! `environment` table names.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use contracts::*;

/// The default limit on one message from an agent: 64 MiB (design G28).
pub const DEFAULT_MESSAGE_LIMIT: usize = 64 << 20;

/// How long a request to an agent may wait for its answer, by default. A prompt is not
/// limited: a turn takes as long as the agent works, and `:Agent cancel` ends it.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// How much of a command's output an agent's terminal keeps, by default: 1 MiB (design
/// §16.3). An agent may ask for less.
pub const DEFAULT_OUTPUT_LIMIT: usize = 1 << 20;

/// How much of an agent's standard error `:Agent log` keeps: 256 KiB (design G28).
pub const LOG_LIMIT: usize = 256 * 1024;

/// When guru asks the user to review the files an agent wrote in a turn (design §16.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewPolicy {
    /// When the turn ends (`review = "always"`).
    #[default]
    Always,
    /// Only when the user asks, with `gr` or `:Agent review` (`review = "on-demand"`).
    OnDemand,
}

impl fmt::Display for ReviewPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ReviewPolicy::Always => "always",
            ReviewPolicy::OnDemand => "on-demand",
        })
    }
}

/// One agent: how to start it, and what it may do without asking.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentConfig {
    /// Its name, the key of `[agents.<name>]`.
    pub name: String,
    /// The program.
    pub command: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Environment variables for it (design Q2).
    pub environment: Vec<(String, String)>,
    /// When the files it writes are reviewed.
    pub review: ReviewPolicy,
    /// Whether each command it runs needs the user's confirmation, unless allowed for the
    /// session.
    pub confirm_commands: bool,
    /// Whether its writes inside the project are accepted for the whole session without
    /// asking (design §16.5). Writes outside the project, and to `.git/`, `.guru/`, and
    /// `.devcontainer/`, are always confirmed (design G20).
    pub allow_writes: bool,
    /// The longest message guru reads from it, in bytes (design G28).
    pub message_limit: usize,
    /// How long a request other than a prompt may wait for its answer.
    pub request_timeout: Duration,
    /// The most output of a command it runs that guru keeps, in bytes.
    pub output_limit: usize,
    /// How to install it, for the message when its program is missing.
    pub install_hint: Option<String>,
}

impl fmt::Debug for AgentConfig {
    // The environment's values may be credentials (design §21): only their names are shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.environment.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("AgentConfig")
            .field("name", &self.name)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("environment", &names)
            .field("review", &self.review)
            .field("confirm_commands", &self.confirm_commands)
            .field("allow_writes", &self.allow_writes)
            .field("message_limit", &self.message_limit)
            .field("request_timeout", &self.request_timeout)
            .field("output_limit", &self.output_limit)
            .finish_non_exhaustive()
    }
}

impl AgentConfig {
    /// An agent with defaults for everything but its name, command, and arguments.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::agent::config::AgentConfig;
    ///
    /// let agent = AgentConfig::new("mine", "my-agent", &["--acp"]);
    /// assert_eq!(agent.command_line(), "my-agent --acp");
    /// assert!(agent.confirm_commands);
    /// ```
    #[must_use]
    pub fn new(name: &str, command: &str, args: &[&str]) -> Self {
        Self {
            name: name.to_string(),
            command: command.to_string(),
            args: args.iter().map(|a| (*a).to_string()).collect(),
            environment: Vec::new(),
            review: ReviewPolicy::default(),
            confirm_commands: true,
            allow_writes: false,
            message_limit: DEFAULT_MESSAGE_LIMIT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            output_limit: DEFAULT_OUTPUT_LIMIT,
            install_hint: None,
        }
    }

    fn with_hint(mut self, hint: &str) -> Self {
        self.install_hint = Some(hint.to_string());
        self
    }

    /// The command line, as messages show it.
    #[must_use]
    pub fn command_line(&self) -> String {
        std::iter::once(self.command.as_str())
            .chain(self.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// An `[agents.<name>]` table: each field it sets replaces the preset's (or, for an agent
/// that has no preset, the default).
#[derive(Clone, PartialEq, Eq, Default)]
pub struct AgentOverride {
    /// The agent's name.
    pub name: String,
    /// `command`.
    pub command: Option<String>,
    /// `args`.
    pub args: Option<Vec<String>>,
    /// `environment`.
    pub environment: Option<Vec<(String, String)>>,
    /// `review`.
    pub review: Option<ReviewPolicy>,
    /// `confirm_commands`.
    pub confirm_commands: Option<bool>,
    /// `allow_writes`.
    pub allow_writes: Option<bool>,
    /// `message_limit_mib`, in bytes.
    pub message_limit: Option<usize>,
    /// `request_timeout_ms`.
    pub request_timeout: Option<Duration>,
    /// `output_limit_mib`, in bytes.
    pub output_limit: Option<usize>,
}

impl fmt::Debug for AgentOverride {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Option<Vec<&str>> = self
            .environment
            .as_ref()
            .map(|vars| vars.iter().map(|(k, _)| k.as_str()).collect());
        f.debug_struct("AgentOverride")
            .field("name", &self.name)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("environment", &names)
            .field("review", &self.review)
            .field("confirm_commands", &self.confirm_commands)
            .field("allow_writes", &self.allow_writes)
            .finish_non_exhaustive()
    }
}

/// The name of the agent `:Agent new` starts when no agent is named and no session is shown.
pub const DEFAULT_AGENT: &str = "claude";

/// The built-in presets (design §16.1).
fn presets() -> Vec<AgentConfig> {
    vec![
        AgentConfig::new("antigravity", "agy", &["acp"]).with_hint(
            "install the Antigravity CLI (`agy`) where the project is, and sign in with it \
             once",
        ),
        AgentConfig::new("claude", "claude-agent-acp", &[]).with_hint(
            "install it where the project is with `npm install -g \
             @agentclientprotocol/claude-agent-acp` (Node.js 22 or newer)",
        ),
    ]
}

/// Every agent guru knows: the presets, changed and added to by `[agents.<name>]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentsConfig {
    agents: Vec<Arc<AgentConfig>>,
}

impl Default for AgentsConfig {
    fn default() -> Self {
        Self::new(&[])
    }
}

impl AgentsConfig {
    /// The presets with `overrides` applied, in order: presets first, then agents that only
    /// the configuration names.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::agent::config::{AgentOverride, AgentsConfig};
    ///
    /// let mine = AgentOverride {
    ///     name: "mine".into(),
    ///     command: Some("my-agent".into()),
    ///     ..AgentOverride::default()
    /// };
    /// let agents = AgentsConfig::new(&[mine]);
    /// assert_eq!(agents.names(), ["antigravity", "claude", "mine"]);
    /// assert_eq!(agents.get("claude").map(|a| a.command.as_str()), Some("claude-agent-acp"));
    /// ```
    #[must_use]
    #[ensures(
        overrides.iter().all(|o| ret.get(&o.name).is_some()),
        "every agent the configuration names is there"
    )]
    pub fn new(overrides: &[AgentOverride]) -> Self {
        let mut agents = presets();
        for over in overrides {
            let index = match agents.iter().position(|a| a.name == over.name) {
                Some(index) => index,
                None => {
                    let command = over.command.clone().unwrap_or_else(|| over.name.clone());
                    agents.push(AgentConfig::new(&over.name, &command, &[]));
                    agents.len() - 1
                }
            };
            let Some(agent) = agents.get_mut(index) else {
                continue;
            };
            if let Some(command) = &over.command {
                if *command != agent.command {
                    // Another program: the preset's hint is about its own.
                    agent.install_hint = None;
                }
                agent.command.clone_from(command);
            }
            if let Some(args) = &over.args {
                agent.args.clone_from(args);
            }
            if let Some(environment) = &over.environment {
                agent.environment.clone_from(environment);
            }
            if let Some(review) = over.review {
                agent.review = review;
            }
            if let Some(confirm) = over.confirm_commands {
                agent.confirm_commands = confirm;
            }
            if let Some(allow) = over.allow_writes {
                agent.allow_writes = allow;
            }
            if let Some(limit) = over.message_limit {
                agent.message_limit = limit;
            }
            if let Some(timeout) = over.request_timeout {
                agent.request_timeout = timeout;
            }
            if let Some(limit) = over.output_limit {
                agent.output_limit = limit;
            }
        }
        Self {
            agents: agents.into_iter().map(Arc::new).collect(),
        }
    }

    /// The agent named `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Arc<AgentConfig>> {
        self.agents.iter().find(|a| a.name == name)
    }

    /// The names of every agent, presets first.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.agents.iter().map(|a| a.name.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_change_presets_and_add_agents() {
        let claude = AgentOverride {
            name: "claude".into(),
            args: Some(vec!["--verbose".into()]),
            review: Some(ReviewPolicy::OnDemand),
            environment: Some(vec![("ANTHROPIC_API_KEY".into(), "secret".into())]),
            ..AgentOverride::default()
        };
        let other = AgentOverride {
            name: "other".into(),
            ..AgentOverride::default()
        };
        let agents = AgentsConfig::new(&[claude, other]);
        let claude = agents.get("claude").expect("the preset");
        assert_eq!(claude.command_line(), "claude-agent-acp --verbose");
        assert_eq!(claude.review, ReviewPolicy::OnDemand);
        assert!(claude.install_hint.is_some());
        // An agent without a command runs the program of its name.
        assert_eq!(
            agents.get("other").map(|a| a.command.as_str()),
            Some("other")
        );
        assert_eq!(agents.names(), ["antigravity", "claude", "other"]);
    }

    #[test]
    fn another_program_drops_the_presets_hint() {
        let agents = AgentsConfig::new(&[AgentOverride {
            name: "claude".into(),
            command: Some("/opt/claude/acp".into()),
            ..AgentOverride::default()
        }]);
        assert_eq!(
            agents.get("claude").and_then(|a| a.install_hint.clone()),
            None
        );
    }

    #[test]
    fn debug_output_hides_environment_values() {
        let mut agent = AgentConfig::new("a", "a", &[]);
        agent.environment.push(("TOKEN".into(), "hunter2".into()));
        let shown = format!("{agent:?}");
        assert!(shown.contains("TOKEN"));
        assert!(!shown.contains("hunter2"));
    }
}
