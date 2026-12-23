//! The configuration of language servers (design §11.1, plan M5.2): `[language_servers.<name>]`
//! tables, the built-in presets, and the servers each language uses (`language_servers` in
//! `[languages.<name>]`).
//!
//! Presets only name commands; vied installs nothing. A server whose program is not found on
//! the environment's `PATH` is left out quietly (`:Lsp info` says so), so that opening a file
//! never asks about a server that cannot run.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

/// The default limit on one message from a server: 64 MiB (design G28).
pub const DEFAULT_MESSAGE_LIMIT: usize = 64 << 20;

/// How long a request may wait for its response before it fails, by default.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// How much of a server's standard error `:Lsp log` keeps, by default: 256 KiB.
pub const DEFAULT_LOG_LIMIT: usize = 256 * 1024;

/// One language server: how to start it and where its projects start.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ServerConfig {
    /// Its name, the key of `[language_servers.<name>]`.
    pub name: String,
    /// The program.
    pub command: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Environment variables for it.
    pub environment: Vec<(String, String)>,
    /// `initializationOptions`, as JSON.
    pub initialization_options: Option<Value>,
    /// The settings `workspace/configuration` and `workspace/didChangeConfiguration` give it,
    /// as JSON.
    pub settings: Option<Value>,
    /// File names that mark a project's root, nearest first; `.git` is tried after them.
    pub root_markers: Vec<String>,
    /// The longest message vied reads from it, in bytes (design G28).
    pub message_limit: usize,
    /// How long a request may wait for its response.
    pub request_timeout: Duration,
}

impl ServerConfig {
    /// A server with defaults for everything but its name, command, and arguments.
    #[must_use]
    pub fn new(name: &str, command: &str, args: &[&str]) -> Self {
        Self {
            name: name.to_string(),
            command: command.to_string(),
            args: args.iter().map(|a| (*a).to_string()).collect(),
            environment: Vec::new(),
            initialization_options: None,
            settings: None,
            root_markers: Vec::new(),
            message_limit: DEFAULT_MESSAGE_LIMIT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
        }
    }

    fn with_markers(mut self, markers: &[&str]) -> Self {
        self.root_markers = markers.iter().map(|m| (*m).to_string()).collect();
        self
    }

    /// The command line, as the trust prompt and `:Lsp info` show it.
    #[must_use]
    pub fn command_line(&self) -> String {
        std::iter::once(self.command.as_str())
            .chain(self.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// A `[language_servers.<name>]` table: each field it sets replaces the preset's (or, for a
/// server that has no preset, the default).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ServerOverride {
    /// The server's name.
    pub name: String,
    /// `command`.
    pub command: Option<String>,
    /// `args`.
    pub args: Option<Vec<String>>,
    /// `environment`.
    pub environment: Option<Vec<(String, String)>>,
    /// `initialization_options`.
    pub initialization_options: Option<Value>,
    /// `settings`.
    pub settings: Option<Value>,
    /// `root_markers`.
    pub root_markers: Option<Vec<String>>,
    /// `message_limit_mib`, in bytes.
    pub message_limit: Option<usize>,
    /// `request_timeout_ms`.
    pub request_timeout: Option<Duration>,
}

/// The built-in servers (design §11.1) and the languages each serves by default.
fn presets() -> Vec<(ServerConfig, &'static [&'static str])> {
    vec![
        (
            ServerConfig::new("rust-analyzer", "rust-analyzer", &[])
                .with_markers(&["Cargo.toml", "rust-project.json"]),
            &["rust"],
        ),
        (
            ServerConfig::new("clangd", "clangd", &[]).with_markers(&[
                "compile_commands.json",
                "compile_flags.txt",
                ".clangd",
            ]),
            &["c", "cpp"],
        ),
        (
            ServerConfig::new("gopls", "gopls", &[]).with_markers(&["go.work", "go.mod"]),
            &["go"],
        ),
        (
            ServerConfig::new("basedpyright", "basedpyright-langserver", &["--stdio"])
                .with_markers(&[
                    "pyproject.toml",
                    "pyrightconfig.json",
                    "setup.py",
                    "setup.cfg",
                    "requirements.txt",
                ]),
            &["python"],
        ),
        (
            ServerConfig::new(
                "typescript-language-server",
                "typescript-language-server",
                &["--stdio"],
            )
            .with_markers(&["tsconfig.json", "jsconfig.json", "package.json"]),
            &[
                "typescript",
                "typescriptreact",
                "javascript",
                "javascriptreact",
            ],
        ),
        (
            ServerConfig::new("lua-language-server", "lua-language-server", &[])
                .with_markers(&[".luarc.json", ".luarc.jsonc"]),
            &["lua"],
        ),
        (
            ServerConfig::new("bash-language-server", "bash-language-server", &["start"]),
            &["sh"],
        ),
        (
            ServerConfig::new("taplo", "taplo", &["lsp", "stdio"])
                .with_markers(&["taplo.toml", ".taplo.toml"]),
            &["toml"],
        ),
        (
            ServerConfig::new("yaml-language-server", "yaml-language-server", &["--stdio"]),
            &["yaml"],
        ),
        (
            ServerConfig::new("marksman", "marksman", &["server"])
                .with_markers(&[".marksman.toml"]),
            &["markdown"],
        ),
    ]
}

/// The language servers vied knows and the servers of each language.
#[derive(Debug, Clone, PartialEq)]
pub struct LspConfig {
    servers: BTreeMap<String, ServerConfig>,
    by_language: BTreeMap<String, Vec<String>>,
    format_on_save: BTreeMap<String, bool>,
}

impl Default for LspConfig {
    fn default() -> Self {
        Self::new(&[], &[])
    }
}

impl LspConfig {
    /// The presets, changed by `overrides` (`[language_servers.<name>]`) and `languages`:
    /// for each language, its `language_servers` list and `format_on_save`.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::core::lsp::config::{LanguageServers, LspConfig, ServerOverride};
    ///
    /// let config = LspConfig::new(
    ///     &[ServerOverride {
    ///         name: "mine".into(),
    ///         command: Some("my-ls".into()),
    ///         ..ServerOverride::default()
    ///     }],
    ///     &[LanguageServers {
    ///         language: "rust".into(),
    ///         servers: Some(vec!["mine".into()]),
    ///         format_on_save: Some(true),
    ///     }],
    /// );
    /// let names: Vec<&str> = config.servers_for("rust").map(|s| s.name.as_str()).collect();
    /// assert_eq!(names, ["mine"]);
    /// assert!(config.format_on_save("rust"));
    /// assert_eq!(config.servers_for("go").count(), 1);
    /// ```
    #[must_use]
    pub fn new(overrides: &[ServerOverride], languages: &[LanguageServers]) -> Self {
        let mut servers = BTreeMap::new();
        let mut by_language: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (server, languages) in presets() {
            for language in languages {
                by_language
                    .entry((*language).to_string())
                    .or_default()
                    .push(server.name.clone());
            }
            servers.insert(server.name.clone(), server);
        }
        for o in overrides {
            let server = servers
                .entry(o.name.clone())
                .or_insert_with(|| ServerConfig::new(&o.name, &o.name, &[]));
            if let Some(command) = &o.command {
                server.command.clone_from(command);
            }
            if let Some(args) = &o.args {
                server.args.clone_from(args);
            }
            if let Some(environment) = &o.environment {
                server.environment.clone_from(environment);
            }
            if o.initialization_options.is_some() {
                server
                    .initialization_options
                    .clone_from(&o.initialization_options);
            }
            if o.settings.is_some() {
                server.settings.clone_from(&o.settings);
            }
            if let Some(markers) = &o.root_markers {
                server.root_markers.clone_from(markers);
            }
            if let Some(limit) = o.message_limit {
                server.message_limit = limit;
            }
            if let Some(timeout) = o.request_timeout {
                server.request_timeout = timeout;
            }
        }
        let mut format_on_save = BTreeMap::new();
        for language in languages {
            if let Some(list) = &language.servers {
                by_language.insert(language.language.clone(), list.clone());
            }
            if let Some(on) = language.format_on_save {
                format_on_save.insert(language.language.clone(), on);
            }
        }
        Self {
            servers,
            by_language,
            format_on_save,
        }
    }

    /// The servers of a language, in order; names that no server has are skipped.
    pub fn servers_for(&self, language: &str) -> impl Iterator<Item = &ServerConfig> {
        self.by_language
            .get(language)
            .into_iter()
            .flatten()
            .filter_map(|name| self.servers.get(name))
    }

    /// The server named `name`.
    #[must_use]
    pub fn server(&self, name: &str) -> Option<&ServerConfig> {
        self.servers.get(name)
    }

    /// The names of the servers a language list names that no server has, for messages.
    #[must_use]
    pub fn unknown_servers(&self) -> Vec<(String, String)> {
        self.by_language
            .iter()
            .flat_map(|(language, names)| {
                names
                    .iter()
                    .filter(|n| !self.servers.contains_key(*n))
                    .map(move |n| (language.clone(), n.clone()))
            })
            .collect()
    }

    /// Whether a language's buffers are formatted before they are written.
    #[must_use]
    pub fn format_on_save(&self, language: &str) -> bool {
        self.format_on_save.get(language).copied().unwrap_or(false)
    }
}

/// The language-server keys of one `[languages.<name>]` table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LanguageServers {
    /// The language.
    pub language: String,
    /// `language_servers`: the servers, in order; `[]` turns them off.
    pub servers: Option<Vec<String>>,
    /// `format_on_save`.
    pub format_on_save: Option<bool>,
}

/// The `languageId` the protocol names a vied language by: the same name, except for shell
/// scripts.
#[must_use]
pub fn language_id(language: &str) -> &str {
    match language {
        "sh" => "shellscript",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_serves_a_language_vied_detects() {
        let known = crate::core::syntax::Languages::default();
        for (server, languages) in presets() {
            assert!(!server.command.is_empty(), "{}", server.name);
            for language in languages {
                assert!(
                    known.get(language).is_some(),
                    "{} serves {language}",
                    server.name
                );
            }
        }
    }

    #[test]
    fn overrides_change_only_what_they_set() {
        let config = LspConfig::new(
            &[ServerOverride {
                name: "rust-analyzer".into(),
                args: Some(vec!["--log".into()]),
                settings: Some(serde_json::json!({"check": {"command": "clippy"}})),
                ..ServerOverride::default()
            }],
            &[],
        );
        let server = config.server("rust-analyzer").expect("a preset");
        assert_eq!(server.command, "rust-analyzer");
        assert_eq!(server.args, ["--log"]);
        assert_eq!(server.root_markers, ["Cargo.toml", "rust-project.json"]);
        assert!(server.settings.is_some());
        assert_eq!(server.command_line(), "rust-analyzer --log");
    }

    #[test]
    fn a_language_can_turn_its_servers_off_or_name_unknown_ones() {
        let config = LspConfig::new(
            &[],
            &[
                LanguageServers {
                    language: "rust".into(),
                    servers: Some(Vec::new()),
                    format_on_save: None,
                },
                LanguageServers {
                    language: "go".into(),
                    servers: Some(vec!["nope".into()]),
                    format_on_save: Some(false),
                },
            ],
        );
        assert_eq!(config.servers_for("rust").count(), 0);
        assert_eq!(config.servers_for("go").count(), 0);
        assert_eq!(
            config.unknown_servers(),
            [("go".to_string(), "nope".to_string())]
        );
        assert!(!config.format_on_save("go"));
        assert_eq!(language_id("sh"), "shellscript");
        assert_eq!(language_id("rust"), "rust");
    }
}
