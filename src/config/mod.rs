//! Configuration (design §17).
//!
//! The user configuration is a TOML file, read in two stages so that one mistake does not
//! discard the rest of the file (design §17.3):
//!
//! 1. The whole file is parsed. A syntax error makes vied use the defaults for the whole file.
//! 2. Each section is checked on its own, and each `[editor]` entry on its own through the
//!    option registry, so only the faulty part is skipped.
//!
//! Errors carry the file, line, column, and key path, and are shown after startup; they never
//! stop vied from starting. Each subsystem adds its own section in the phase that introduces
//! it; this module covers `[editor]`, `leader`, `[keymap.<mode>]`, `[files]`, `[persist]`,
//! `[search]`, `[shell]`, `[log]`, `[languages.<name>]`, `[syntax]`, `[theme]`, and
//! `[statusline]`.

mod agents;
mod lsp;
mod presentation;
mod project;
mod quickfix;

pub use project::{commands as project_commands, find_project, read_approved_copy};

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::str::FromStr;

use serde::Deserialize;
use toml::Spanned;

use crate::core::editor::DEFAULT_OUTPUT_LIMIT;
use crate::core::git::GitSettings;
use crate::core::keymap::{
    KeyInput, MAX_LHS, MapDefinition, MapOrigin, MapRhs, ModeSet, NamedAction, NotationContext,
    parse_keys,
};
use crate::core::lsp::config::{LanguageServers, LspConfig};
use crate::core::options::{OptionId, OptionStore, OptionValue, RawOptionValue};
use crate::core::presentation::{PresentationConfig, ThemeFile};
use crate::core::quickfix::format::QuickfixConfig;
use crate::core::search::{DEFAULT_CACHE_LIMIT, DEFAULT_LOOKAHEAD};
use crate::env::{EnvErrorKind, EnvHandle, EnvPath};
use crate::files::{DEFAULT_HASH_LIMIT, DEFAULT_MAX_FILE_SIZE, MIB};
use crate::persist::DEFAULT_SYNC_MS;

/// The largest configuration file vied reads.
const MAX_CONFIG_BYTES: usize = 1024 * 1024;

/// The largest theme file vied reads.
const MAX_THEME_BYTES: usize = 1024 * 1024;

/// The largest value of `[files] max_file_size_mib`: 1 TiB.
const MAX_FILE_SIZE_MIB: u64 = 1024 * 1024;

/// The largest value of `[files] journal_sync_ms`: one minute.
const MAX_JOURNAL_SYNC_MS: u64 = 60_000;

/// The largest value of `[search] cache_limit_mib` and `lookahead_mib`: 64 GiB.
const MAX_SEARCH_MIB: u64 = 64 * 1024;

/// The largest value of `[remote] idle_disconnect_minutes`: a week.
const MAX_IDLE_MINUTES: u64 = 7 * 24 * 60;

/// The values `[remote] poll_interval_seconds` may take: a second to an hour.
const POLL_SECONDS: std::ops::RangeInclusive<u64> = 1..=3600;

/// The largest value of `[shell] output_limit_mib`: 64 GiB.
const MAX_SHELL_MIB: u64 = 64 * 1024;

/// How much vied logs (`[log] level`, `--log-level`, `VIED_LOG`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum LogLevel {
    /// Errors only.
    Error,
    /// Errors and warnings (the default).
    #[default]
    Warn,
    /// Informational messages too.
    Info,
    /// Debugging detail.
    Debug,
    /// Everything, including file contents in some traces.
    Trace,
}

impl FromStr for LogLevel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "error" => Ok(LogLevel::Error),
            "warn" | "warning" => Ok(LogLevel::Warn),
            "info" => Ok(LogLevel::Info),
            "debug" => Ok(LogLevel::Debug),
            "trace" => Ok(LogLevel::Trace),
            _ => Err(format!(
                "unknown log level `{s}` (expected error, warn, info, debug, or trace)"
            )),
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
            LogLevel::Trace => "trace",
        })
    }
}

/// The result of reading the configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Global option values: defaults, then `[editor]`.
    pub options: OptionStore,
    /// The options `[editor]` sets, in file order, for `:Config reload`.
    pub editor_options: Vec<(OptionId, OptionValue)>,
    /// The mappings of `[keymap.<mode>]`, in file order.
    pub mappings: Vec<MapDefinition>,
    /// The key `<Leader>` stands for.
    pub leader: KeyInput,
    /// `[log] level`, if set.
    pub log_level: Option<LogLevel>,
    /// The largest file vied reads, in bytes (`[files] max_file_size_mib`).
    pub max_file_size: u64,
    /// The largest file whose contents are hashed to notice changes, in bytes
    /// (`[files] hash_limit_mib`).
    pub hash_limit: u64,
    /// How long the journal writer waits without new edits before it flushes the journals to
    /// disk, in milliseconds (`[files] journal_sync_ms`).
    pub journal_sync_ms: u64,
    /// The persistence skip list (`[persist] skip`); `None` for the default list.
    pub skip: Option<Vec<String>>,
    /// The most memory the search text caches use together, in bytes (`[search]
    /// cache_limit_mib`, design D41).
    pub search_cache_limit: u64,
    /// How far past a substitution's range a match may extend, in bytes (`[search]
    /// lookahead_mib`, design D41).
    pub search_lookahead: u64,
    /// The most output a filter, `:r !`, or `:w !` command may give, in bytes (`[shell]
    /// output_limit_mib`, design G28).
    pub shell_output_limit: u64,
    /// Languages, syntax limits, the theme, and the status line (`[languages.<name>]`,
    /// `[syntax]`, `[theme]`, `[statusline]`).
    pub presentation: PresentationConfig,
    /// The error formats and output limits of `:grep` and `:make` (`[grep]`, `[make]`).
    pub quickfix: QuickfixConfig,
    /// The language servers (`[language_servers.<name>]`, `language_servers` in
    /// `[languages.<name>]`).
    pub lsp: LspConfig,
    /// Git's settings (`[git]`); its `index_limit` is [`Config::max_file_size`].
    pub git: GitSettings,
    /// Remote environments and containers (`[remote]`, `[container]`).
    pub remote: RemoteConfig,
    /// The AI agents: the presets and `[agents.<name>]` (design §16.1).
    pub agents: crate::core::agent::config::AgentsConfig,
    /// Registers are kept between sessions (`[persist] registers`, design §18).
    pub persist_registers: bool,
}

/// How vied uses remote environments and containers (`[remote]`, `[container]`, design §10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteConfig {
    /// How long a connection may go unused before it is closed (`[remote]
    /// idle_disconnect_minutes`); `None` (0 in the file) keeps connections open.
    pub idle_disconnect: Option<std::time::Duration>,
    /// How often visible remote files are checked for changes made by others (`[remote]
    /// poll_interval_seconds`).
    pub poll_interval: std::time::Duration,
    /// The container engine's program (`[container] engine`): `podman` (D39) or `docker`.
    pub engine: String,
    /// The Dev Containers CLI (`[container] devcontainer`).
    pub devcontainer: String,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            idle_disconnect: Some(std::time::Duration::from_secs(30 * 60)),
            poll_interval: crate::core::editor::DEFAULT_REMOTE_POLL,
            engine: "podman".to_owned(),
            devcontainer: "devcontainer".to_owned(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            options: OptionStore::default(),
            editor_options: Vec::new(),
            mappings: Vec::new(),
            leader: NotationContext::default().leader,
            log_level: None,
            max_file_size: DEFAULT_MAX_FILE_SIZE,
            hash_limit: DEFAULT_HASH_LIMIT,
            journal_sync_ms: DEFAULT_SYNC_MS,
            skip: None,
            search_cache_limit: DEFAULT_CACHE_LIMIT as u64,
            search_lookahead: DEFAULT_LOOKAHEAD as u64,
            shell_output_limit: DEFAULT_OUTPUT_LIMIT as u64,
            presentation: PresentationConfig::default(),
            quickfix: QuickfixConfig::default(),
            lsp: LspConfig::default(),
            git: GitSettings::default(),
            remote: RemoteConfig::default(),
            agents: crate::core::agent::config::AgentsConfig::default(),
            persist_registers: true,
        }
    }
}

/// An error in the configuration file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("{file}: could not read the configuration: {message}")]
    Read {
        /// The file.
        file: String,
        /// The cause.
        message: String,
    },
    /// The file is not valid TOML; all of it is ignored.
    #[error("{file}:{line}:{column}: TOML syntax error, so the whole file is ignored: {message}")]
    Syntax {
        /// The file.
        file: String,
        /// One-based line.
        line: usize,
        /// One-based column.
        column: usize,
        /// The parser's message.
        message: String,
    },
    /// A key or value is invalid; that entry or section is ignored.
    #[error("{file}:{line}:{column}: {key}: {message}")]
    Invalid {
        /// The file.
        file: String,
        /// One-based line.
        line: usize,
        /// One-based column.
        column: usize,
        /// The key path, such as `editor.tabstop`.
        key: String,
        /// What is wrong.
        message: String,
    },
}

/// Reads and checks the configuration file at `path`.
///
/// A missing file is not an error: vied starts with its defaults.
pub async fn load(env: &EnvHandle, path: &EnvPath) -> (Config, Vec<ConfigError>) {
    load_with_project(env, path, None).await
}

/// Reads and checks the configuration file at `path`, with an approved project
/// configuration over it (design §17.1): each file's errors name it, a project's restricted
/// keys are reported and ignored (design G21), and the project's values win.
pub async fn load_with_project(
    env: &EnvHandle,
    path: &EnvPath,
    project: Option<&crate::core::trust::ProjectConfigFile>,
) -> (Config, Vec<ConfigError>) {
    let file = path.to_string();
    let user_text = match env.read_to_end(path, MAX_CONFIG_BYTES).await {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => Ok(text),
            Err(_) => Err(ConfigError::Read {
                file: file.clone(),
                message: "the file is not UTF-8".into(),
            }),
        },
        // The project's own file, when vied has no user configuration.
        Err(e) if e.kind() == EnvErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(ConfigError::Read {
            file: file.clone(),
            message: e.to_string(),
        }),
    };
    let (mut config, mut errors) = match (&user_text, project) {
        (Ok(text), None) => parse(text, &file),
        (Ok(text), Some(project)) if project.path != *path => {
            let project_file = project.path.to_string();
            let (_, mut errors) = parse_unmerged(text, &file);
            let (over, project_errors) = project::check(&project.text, &project_file);
            errors.extend(project_errors);
            let sets = project::language_server_lists(&over);
            let mut merged = project::canonical(text);
            project::merge(&mut merged, over);
            let merged_text = toml::to_string(&merged).unwrap_or_default();
            // Each file's errors were found above, with its own name and lines; a server one
            // file names may be defined in the other, so only the merged lists are checked.
            let (config, _) = parse_unmerged(&merged_text, &file);
            errors.extend(unknown_servers(&config.lsp, |language| {
                if sets.contains(language) {
                    project_file.clone()
                } else {
                    file.clone()
                }
            }));
            (config, errors)
        }
        (Ok(_), Some(project)) => {
            let project_file = project.path.to_string();
            let (over, mut errors) = project::check(&project.text, &project_file);
            let merged_text = toml::to_string(&over).unwrap_or_default();
            let (config, _) = parse_unmerged(&merged_text, &file);
            errors.extend(unknown_servers(&config.lsp, |_| project_file.clone()));
            (config, errors)
        }
        (Err(error), _) => (Config::default(), vec![error.clone()]),
    };
    // The theme `[theme] name` picks comes from the theme directory next to the file, if it
    // holds one; otherwise it is built in.
    if let Some(name) = config.presentation.theme.clone()
        && let Some(theme_path) = theme_path(path, &name)
    {
        match read_theme(env, &theme_path).await {
            Ok(Some(text)) => {
                config.presentation.theme_file = Some(ThemeFile {
                    path: theme_path.to_string(),
                    text,
                });
            }
            Ok(None) => {}
            Err(message) => errors.push(ConfigError::Read {
                file: theme_path.to_string(),
                message,
            }),
        }
    }
    (config, errors)
}

/// The file of the theme `name` in the theme directory next to the configuration file.
#[must_use]
pub fn theme_path(config_file: &EnvPath, name: &str) -> Option<EnvPath> {
    config_file
        .parent()?
        .join(b"themes")
        .ok()?
        .join(format!("{name}.toml").as_bytes())
        .ok()
}

/// Reads a theme file: its text, `None` if there is no such file, or why it could not be
/// read.
///
/// # Errors
///
/// Returns a message if the file exists but cannot be read, is larger than 1 MiB, or is
/// not UTF-8.
pub async fn read_theme(env: &EnvHandle, path: &EnvPath) -> Result<Option<String>, String> {
    match env.read_to_end(path, MAX_THEME_BYTES).await {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| "the file is not UTF-8".to_string()),
        Err(e) if e.kind() == EnvErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Converts a byte offset to a one-based line and column (in characters).
fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let before = text.get(..offset).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, column)
}

#[derive(Debug, Deserialize)]
struct EditorOnly {
    #[serde(default)]
    editor: BTreeMap<String, Spanned<toml::Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LogSection {
    level: Option<Spanned<String>>,
}

#[derive(Debug, Deserialize)]
struct LogOnly {
    #[serde(default)]
    log: Option<LogSection>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilesSection {
    max_file_size_mib: Option<Spanned<i64>>,
    hash_limit_mib: Option<Spanned<i64>>,
    journal_sync_ms: Option<Spanned<i64>>,
}

#[derive(Debug, Deserialize)]
struct FilesOnly {
    #[serde(default)]
    files: Option<FilesSection>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistSection {
    skip: Option<Spanned<Vec<Spanned<String>>>>,
    registers: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct PersistOnly {
    #[serde(default)]
    persist: Option<PersistSection>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchSection {
    cache_limit_mib: Option<Spanned<i64>>,
    lookahead_mib: Option<Spanned<i64>>,
}

#[derive(Debug, Deserialize)]
struct SearchOnly {
    #[serde(default)]
    search: Option<SearchSection>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShellSection {
    output_limit_mib: Option<Spanned<i64>>,
}

#[derive(Debug, Deserialize)]
struct ShellOnly {
    #[serde(default)]
    shell: Option<ShellSection>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitSection {
    enabled: Option<bool>,
    signs: Option<bool>,
    blame: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct GitOnly {
    #[serde(default)]
    git: Option<GitSection>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteSection {
    idle_disconnect_minutes: Option<Spanned<i64>>,
    poll_interval_seconds: Option<Spanned<i64>>,
}

#[derive(Debug, Deserialize)]
struct RemoteOnly {
    #[serde(default)]
    remote: Option<RemoteSection>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContainerSection {
    engine: Option<Spanned<String>>,
    devcontainer: Option<Spanned<String>>,
}

#[derive(Debug, Deserialize)]
struct ContainerOnly {
    #[serde(default)]
    container: Option<ContainerSection>,
}

/// Names keys as serde's messages do: `` `a`, `b` ``.
fn quoted_list(keys: &[&str]) -> String {
    keys.iter()
        .map(|key| format!("`{key}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The sections and keys this version understands.
const KNOWN_KEYS: &[&str] = &[
    "agents",
    "container",
    "editor",
    "files",
    "git",
    "grep",
    "keymap",
    "language_servers",
    "languages",
    "leader",
    "log",
    "make",
    "persist",
    "remote",
    "search",
    "shell",
    "statusline",
    "syntax",
    "theme",
];

/// The modes of `[keymap.<mode>]`, for error messages.
const KEYMAP_MODES: &str = "normal, visual, select, operator, insert, or command";

/// Parses and checks configuration text; `file` names the file in error messages.
///
/// # Examples
///
/// ```
/// use vied::config::parse;
/// use vied::core::options::{OptionContext, OptionId};
///
/// let (config, errors) = parse("[editor]\ntabstop = 4\nnumbr = true\n", "config.toml");
/// assert_eq!(config.options.number(OptionId::TabStop, OptionContext::default()), 4);
/// assert_eq!(errors.len(), 1);
/// assert_eq!(
///     errors[0].to_string(),
///     "config.toml:3:9: editor.numbr: E518: Unknown option: numbr"
/// );
/// ```
#[must_use]
pub fn parse(text: &str, file: &str) -> (Config, Vec<ConfigError>) {
    let (config, mut errors) = parse_unmerged(text, file);
    errors.extend(unknown_servers(&config.lsp, |_| file.to_string()));
    (config, errors)
}

/// Errors for the servers `[languages.<name>]` tables name that no `[language_servers.*]`
/// table or preset defines; `file_of` names the file that set a language's list.
fn unknown_servers(lsp: &LspConfig, file_of: impl Fn(&str) -> String) -> Vec<ConfigError> {
    lsp.unknown_servers()
        .into_iter()
        .map(|(language, server)| ConfigError::Invalid {
            file: file_of(&language),
            line: 1,
            column: 1,
            key: format!("languages.{language}.language_servers"),
            message: format!("no language server is named `{server}`"),
        })
        .collect()
}

/// Parses and checks one file of a configuration that may be merged with another: language
/// servers named but not defined are left for the merged configuration to report, since the
/// other file may define them.
pub(super) fn parse_unmerged(text: &str, file: &str) -> (Config, Vec<ConfigError>) {
    let mut config = Config::default();
    let mut errors = Vec::new();
    let invalid = |span: std::ops::Range<usize>, key: String, message: String| {
        let (line, column) = line_col(text, span.start);
        ConfigError::Invalid {
            file: file.to_string(),
            line,
            column,
            key,
            message,
        }
    };

    // Stage 1: the whole file must be valid TOML.
    let top: BTreeMap<String, Spanned<toml::Value>> = match toml::from_str(text) {
        Ok(top) => top,
        Err(e) => {
            let (line, column) = e.span().map_or((1, 1), |s| line_col(text, s.start));
            errors.push(ConfigError::Syntax {
                file: file.to_string(),
                line,
                column,
                message: e.message().to_string(),
            });
            return (config, errors);
        }
    };

    // Stage 2: each section on its own.
    for (key, value) in &top {
        if !KNOWN_KEYS.contains(&key.as_str()) {
            errors.push(invalid(
                value.span(),
                key.clone(),
                "unknown section or key".into(),
            ));
        }
    }

    if let Some(leader) = top.get("leader") {
        match leader.get_ref() {
            toml::Value::String(notation) => {
                match parse_keys(notation, NotationContext::default()).as_deref() {
                    Ok([key]) => config.leader = *key,
                    Ok(_) => errors.push(invalid(
                        leader.span(),
                        "leader".into(),
                        "must be exactly one key".into(),
                    )),
                    Err(e) => errors.push(invalid(leader.span(), "leader".into(), e.to_string())),
                }
            }
            _ => errors.push(invalid(
                leader.span(),
                "leader".into(),
                "must be a string".into(),
            )),
        }
    }

    if top.contains_key("editor") {
        match toml::from_str::<EditorOnly>(text) {
            Ok(section) => {
                // In file order, so that of two entries for the same option (`ts` and
                // `tabstop`), the first applies and the second is reported.
                let mut entries: Vec<_> = section.editor.iter().collect();
                entries.sort_by_key(|(_, value)| value.span().start);
                let mut seen: HashMap<OptionId, (&str, usize)> = HashMap::new();
                for (name, value) in entries {
                    let key = format!("editor.{name}");
                    let span = value.span();
                    let Some(id) = OptionId::from_name(name) else {
                        errors.push(invalid(span, key, format!("E518: Unknown option: {name}")));
                        continue;
                    };
                    if let Some((first, line)) = seen.get(&id) {
                        let message = format!(
                            "`{first}` on line {line} already sets the {} option; \
                             this entry is ignored",
                            id.def().name()
                        );
                        errors.push(invalid(span, key, message));
                        continue;
                    }
                    seen.insert(id, (name.as_str(), line_col(text, span.start).0));
                    let raw = match value.get_ref() {
                        toml::Value::Boolean(b) => RawOptionValue::Bool(*b),
                        toml::Value::Integer(n) => RawOptionValue::Integer(*n),
                        toml::Value::String(s) => RawOptionValue::String(s.clone()),
                        toml::Value::Array(items) => {
                            let strings: Option<Vec<String>> = items
                                .iter()
                                .map(|item| item.as_str().map(str::to_string))
                                .collect();
                            match strings {
                                Some(list) => RawOptionValue::List(list),
                                None => {
                                    errors.push(invalid(
                                        span,
                                        key,
                                        "lists must contain strings".into(),
                                    ));
                                    continue;
                                }
                            }
                        }
                        other => {
                            errors.push(invalid(span, key, format!("unsupported value `{other}`")));
                            continue;
                        }
                    };
                    match id.def().validate(raw) {
                        Ok(value) => {
                            config.editor_options.push((id, value.clone()));
                            let _ = config.options.set_global(id, value);
                        }
                        Err(e) => errors.push(invalid(span, key, e.to_string())),
                    }
                }
            }
            Err(e) => {
                let span = e.span().unwrap_or(0..0);
                errors.push(invalid(span, "editor".into(), e.message().to_string()));
            }
        }
    }

    if top.contains_key("keymap") {
        parse_keymaps(
            text,
            config.leader,
            &invalid,
            &mut config.mappings,
            &mut errors,
        );
    }

    if top.contains_key("files") {
        match toml::from_str::<FilesOnly>(text) {
            Ok(FilesOnly {
                files: Some(section),
            }) => {
                if let Some(mib) = section.max_file_size_mib {
                    match u64::try_from(*mib.get_ref()) {
                        Ok(value @ 1..=MAX_FILE_SIZE_MIB) => {
                            config.max_file_size = value.saturating_mul(MIB);
                        }
                        _ => errors.push(invalid(
                            mib.span(),
                            "files.max_file_size_mib".into(),
                            format!("must be between 1 and {MAX_FILE_SIZE_MIB}"),
                        )),
                    }
                }
                if let Some(ms) = section.journal_sync_ms {
                    // 0 flushes after every batch of edits.
                    match u64::try_from(*ms.get_ref()) {
                        Ok(value @ 0..=MAX_JOURNAL_SYNC_MS) => config.journal_sync_ms = value,
                        _ => errors.push(invalid(
                            ms.span(),
                            "files.journal_sync_ms".into(),
                            format!("must be between 0 and {MAX_JOURNAL_SYNC_MS}"),
                        )),
                    }
                }
                if let Some(mib) = section.hash_limit_mib {
                    // 0 turns hashing off: changes are then noticed by size and time alone.
                    match u64::try_from(*mib.get_ref()) {
                        Ok(value @ 0..=MAX_FILE_SIZE_MIB) => {
                            config.hash_limit = value.saturating_mul(MIB);
                        }
                        _ => errors.push(invalid(
                            mib.span(),
                            "files.hash_limit_mib".into(),
                            format!("must be between 0 and {MAX_FILE_SIZE_MIB}"),
                        )),
                    }
                }
            }
            Ok(FilesOnly { files: None }) => {}
            Err(e) => {
                let span = e.span().unwrap_or(0..0);
                errors.push(invalid(span, "files".into(), e.message().to_string()));
            }
        }
    }

    if top.contains_key("search") {
        match toml::from_str::<SearchOnly>(text) {
            Ok(SearchOnly {
                search: Some(section),
            }) => {
                let entries = [
                    (section.cache_limit_mib, "search.cache_limit_mib"),
                    (section.lookahead_mib, "search.lookahead_mib"),
                ];
                for (value, key) in entries {
                    let Some(mib) = value else { continue };
                    match u64::try_from(*mib.get_ref()) {
                        Ok(value @ 1..=MAX_SEARCH_MIB) => {
                            let bytes = value.saturating_mul(MIB);
                            if key == "search.cache_limit_mib" {
                                config.search_cache_limit = bytes;
                            } else {
                                config.search_lookahead = bytes;
                            }
                        }
                        _ => errors.push(invalid(
                            mib.span(),
                            key.into(),
                            format!("must be between 1 and {MAX_SEARCH_MIB}"),
                        )),
                    }
                }
            }
            Ok(SearchOnly { search: None }) => {}
            Err(e) => {
                let span = e.span().unwrap_or(0..0);
                errors.push(invalid(span, "search".into(), e.message().to_string()));
            }
        }
    }

    if top.contains_key("git") {
        match toml::from_str::<GitOnly>(text) {
            Ok(GitOnly { git: Some(section) }) => {
                if let Some(enabled) = section.enabled {
                    config.git.enabled = enabled;
                }
                if let Some(signs) = section.signs {
                    config.git.signs = signs;
                }
                if let Some(blame) = section.blame {
                    config.git.blame = blame;
                }
            }
            Ok(GitOnly { git: None }) => {}
            Err(e) => {
                let span = e.span().unwrap_or(0..0);
                errors.push(invalid(span, "git".into(), e.message().to_string()));
            }
        }
    }

    if top.contains_key("shell") {
        match toml::from_str::<ShellOnly>(text) {
            Ok(ShellOnly {
                shell: Some(section),
            }) => {
                if let Some(mib) = section.output_limit_mib {
                    match u64::try_from(*mib.get_ref()) {
                        Ok(value @ 1..=MAX_SHELL_MIB) => {
                            config.shell_output_limit = value.saturating_mul(MIB);
                        }
                        _ => errors.push(invalid(
                            mib.span(),
                            "shell.output_limit_mib".into(),
                            format!("must be between 1 and {MAX_SHELL_MIB}"),
                        )),
                    }
                }
            }
            Ok(ShellOnly { shell: None }) => {}
            Err(e) => {
                let span = e.span().unwrap_or(0..0);
                errors.push(invalid(span, "shell".into(), e.message().to_string()));
            }
        }
    }

    if top.contains_key("remote") {
        parse_remote(text, &invalid, &mut config.remote, &mut errors);
    }
    if top.contains_key("container") {
        parse_container(text, &invalid, &mut config.remote, &mut errors);
    }

    if top.contains_key("persist") {
        match toml::from_str::<PersistOnly>(text) {
            Ok(PersistOnly {
                persist: Some(section),
            }) => {
                if let Some(registers) = section.registers {
                    config.persist_registers = registers;
                }
                if let Some(skip) = section.skip {
                    // A pattern that is empty or holds a NUL byte could never name a file; the
                    // whole list is kept or ignored, so that a typo never drops one entry.
                    let bad = skip.get_ref().iter().find(|pattern| {
                        pattern.get_ref().is_empty() || pattern.get_ref().contains('\0')
                    });
                    match bad {
                        Some(pattern) => errors.push(invalid(
                            pattern.span(),
                            "persist.skip".into(),
                            "patterns must be non-empty and contain no NUL byte; the default \
                             list is used"
                                .into(),
                        )),
                        None => {
                            config.skip = Some(
                                skip.into_inner()
                                    .into_iter()
                                    .map(Spanned::into_inner)
                                    .collect(),
                            );
                        }
                    }
                }
            }
            Ok(PersistOnly { persist: None }) => {}
            Err(e) => {
                let span = e.span().unwrap_or(0..0);
                errors.push(invalid(span, "persist".into(), e.message().to_string()));
            }
        }
    }

    if top.contains_key("grep") || top.contains_key("make") {
        let jobs = quickfix::parse_jobs(text, &invalid, &mut errors);
        config.quickfix = jobs.quickfix;
        for (id, value) in jobs.options {
            config.editor_options.push((id, value.clone()));
            let _ = config.options.set_global(id, value);
        }
    }

    if top.contains_key("languages") {
        presentation::parse_languages(text, &invalid, &mut config.presentation, &mut errors);
    }
    if top.contains_key("syntax") {
        presentation::parse_syntax(text, &invalid, &mut config.presentation, &mut errors);
    }
    if top.contains_key("theme") {
        presentation::parse_theme(text, &invalid, &mut config.presentation, &mut errors);
    }
    if top.contains_key("statusline") {
        presentation::parse_status_line(text, &invalid, &mut config.presentation, &mut errors);
    }
    let servers = if top.contains_key("language_servers") {
        lsp::parse_servers(text, &invalid, &mut errors)
    } else {
        Vec::new()
    };
    let languages: Vec<LanguageServers> = config
        .presentation
        .languages
        .iter()
        .map(|l| LanguageServers {
            language: l.name.clone(),
            servers: l.language_servers.clone(),
            format_on_save: l.format_on_save,
        })
        .collect();
    config.lsp = LspConfig::new(&servers, &languages);
    if top.contains_key("agents") {
        let agents = agents::parse_agents(text, &invalid, &mut errors);
        config.agents = crate::core::agent::config::AgentsConfig::new(&agents);
    }

    if top.contains_key("log") {
        match toml::from_str::<LogOnly>(text) {
            Ok(LogOnly { log: Some(section) }) => {
                if let Some(level) = section.level {
                    match level.get_ref().parse::<LogLevel>() {
                        Ok(parsed) => config.log_level = Some(parsed),
                        Err(message) => {
                            errors.push(invalid(level.span(), "log.level".into(), message))
                        }
                    }
                }
            }
            Ok(LogOnly { log: None }) => {}
            Err(e) => {
                let span = e.span().unwrap_or(0..0);
                errors.push(invalid(span, "log".into(), e.message().to_string()));
            }
        }
    }

    (config, errors)
}

/// Reads `[keymap.<mode>]` (design §17.2) entry by entry, in file order: a faulty entry is
/// reported and skipped. Keys use Vim notation with `leader` for `<Leader>`; a value is the
/// keys to type (not mapped again) or a table with `keys` or `action`, and `remap`.
/// Reads `[remote]`.
fn parse_remote(
    text: &str,
    invalid: &impl Fn(std::ops::Range<usize>, String, String) -> ConfigError,
    remote: &mut RemoteConfig,
    errors: &mut Vec<ConfigError>,
) {
    let section = match toml::from_str::<RemoteOnly>(text) {
        Ok(RemoteOnly {
            remote: Some(section),
        }) => section,
        Ok(RemoteOnly { remote: None }) => return,
        Err(e) => {
            let span = e.span().unwrap_or(0..0);
            errors.push(invalid(span, "remote".into(), e.message().to_string()));
            return;
        }
    };
    if let Some(minutes) = section.idle_disconnect_minutes {
        // 0 keeps connections open.
        match u64::try_from(*minutes.get_ref()) {
            Ok(0) => remote.idle_disconnect = None,
            Ok(value @ 1..=MAX_IDLE_MINUTES) => {
                remote.idle_disconnect = Some(std::time::Duration::from_secs(value * 60));
            }
            _ => errors.push(invalid(
                minutes.span(),
                "remote.idle_disconnect_minutes".into(),
                format!("must be between 0 and {MAX_IDLE_MINUTES}"),
            )),
        }
    }
    if let Some(seconds) = section.poll_interval_seconds {
        match u64::try_from(*seconds.get_ref()) {
            Ok(value) if POLL_SECONDS.contains(&value) => {
                remote.poll_interval = std::time::Duration::from_secs(value);
            }
            _ => errors.push(invalid(
                seconds.span(),
                "remote.poll_interval_seconds".into(),
                format!(
                    "must be between {} and {}",
                    POLL_SECONDS.start(),
                    POLL_SECONDS.end()
                ),
            )),
        }
    }
}

/// Reads `[container]`.
fn parse_container(
    text: &str,
    invalid: &impl Fn(std::ops::Range<usize>, String, String) -> ConfigError,
    remote: &mut RemoteConfig,
    errors: &mut Vec<ConfigError>,
) {
    let section = match toml::from_str::<ContainerOnly>(text) {
        Ok(ContainerOnly {
            container: Some(section),
        }) => section,
        Ok(ContainerOnly { container: None }) => return,
        Err(e) => {
            let span = e.span().unwrap_or(0..0);
            errors.push(invalid(span, "container".into(), e.message().to_string()));
            return;
        }
    };
    let entries = [
        (section.engine, "container.engine", &mut remote.engine),
        (
            section.devcontainer,
            "container.devcontainer",
            &mut remote.devcontainer,
        ),
    ];
    for (value, key, target) in entries {
        let Some(value) = value else { continue };
        // A program, run without a shell: a name looked up in `PATH`, or a path.
        let program = value.get_ref();
        if program.is_empty() || program.starts_with('-') || program.contains('\0') {
            errors.push(invalid(
                value.span(),
                key.into(),
                "must name a program".into(),
            ));
        } else {
            *target = value.into_inner();
        }
    }
}

fn parse_keymaps(
    text: &str,
    leader: KeyInput,
    invalid: &impl Fn(std::ops::Range<usize>, String, String) -> ConfigError,
    mappings: &mut Vec<MapDefinition>,
    errors: &mut Vec<ConfigError>,
) {
    use toml::de::{DeTable, DeValue};

    // Stage 1 found the file valid; this parse keeps the position of every value.
    let Ok(document) = DeTable::parse(text) else {
        return;
    };
    let Some((_, section)) = document
        .get_ref()
        .iter()
        .find(|(key, _)| key.get_ref().as_ref() == "keymap")
    else {
        return;
    };
    let Some(modes) = section.get_ref().as_table() else {
        errors.push(invalid(
            section.span(),
            "keymap".into(),
            "must be a table of modes".into(),
        ));
        return;
    };
    let context = NotationContext { leader };
    let mut entries = Vec::new();
    // Errors with their position, reported in file order.
    let mut found = Vec::new();
    for (mode, table) in modes {
        let path = format!("keymap.{}", mode.get_ref());
        let Some(set) = ModeSet::from_config_name(mode.get_ref()) else {
            let message = format!("unknown mode (expected {KEYMAP_MODES})");
            found.push((mode.span().start, invalid(mode.span(), path, message)));
            continue;
        };
        let Some(table) = table.get_ref().as_table() else {
            let message = "must be a table of mappings".to_string();
            found.push((table.span().start, invalid(table.span(), path, message)));
            continue;
        };
        for (lhs, value) in table {
            entries.push((set, format!("{path}.{}", lhs.get_ref()), lhs, value));
        }
    }
    entries.sort_by_key(|(_, _, lhs, _)| lhs.span().start);
    for (modes, path, lhs, value) in entries {
        let rhs = match value.get_ref() {
            DeValue::String(keys) => {
                map_keys(keys, context).map(|keys| (MapRhs::Keys(keys), false))
            }
            DeValue::Table(table) => map_table(table, context),
            _ => Err("must be keys or a table with `keys` or `action`".to_string()),
        };
        let lhs_keys = parse_keys(lhs.get_ref(), context).map_err(|e| e.to_string());
        let result = lhs_keys.and_then(|keys| match keys.len() {
            0 => Err("the keys to map are empty".to_string()),
            n if n > MAX_LHS => Err(format!("more than {MAX_LHS} keys to map")),
            _ => Ok(keys),
        });
        match (result, rhs) {
            (Ok(lhs), Ok((rhs, remap))) => mappings.push(MapDefinition {
                modes,
                lhs,
                rhs,
                remap,
                nowait: false,
                unique: false,
                origin: MapOrigin::Config,
            }),
            (Err(message), _) => {
                found.push((lhs.span().start, invalid(lhs.span(), path, message)));
            }
            (_, Err(message)) => {
                found.push((value.span().start, invalid(value.span(), path, message)));
            }
        }
    }
    found.sort_by_key(|(start, _)| *start);
    errors.extend(found.into_iter().map(|(_, error)| error));
}

/// The keys of a mapping's right-hand side; `<Nop>` alone stands for none.
fn map_keys(notation: &str, context: NotationContext) -> Result<Vec<KeyInput>, String> {
    if notation.eq_ignore_ascii_case("<Nop>") {
        return Ok(Vec::new());
    }
    parse_keys(notation, context).map_err(|e| e.to_string())
}

/// A mapping written as a table: `{ keys = "...", remap = true }` or `{ action = "..." }`.
fn map_table(
    table: &toml::de::DeTable<'_>,
    context: NotationContext,
) -> Result<(MapRhs, bool), String> {
    let mut keys = None;
    let mut action = None;
    let mut remap = false;
    for (key, value) in table {
        let value = value.get_ref();
        match key.get_ref().as_ref() {
            "keys" => keys = Some(value.as_str().ok_or("`keys` must be a string")?),
            "action" => action = Some(value.as_str().ok_or("`action` must be a string")?),
            "remap" => remap = value.as_bool().ok_or("`remap` must be true or false")?,
            other => {
                return Err(format!(
                    "unknown key `{other}` (expected keys, action, or remap)"
                ));
            }
        }
    }
    let rhs = match (keys, action) {
        (Some(keys), None) => MapRhs::Keys(map_keys(keys, context)?),
        (None, Some(name)) => MapRhs::Action(NamedAction::from_name(name).ok_or_else(|| {
            let known: Vec<&str> = NamedAction::ALL.iter().map(|a| a.name()).collect();
            format!("unknown action `{name}` (known: {})", known.join(", "))
        })?),
        _ => return Err("give either `keys` or `action`".to_string()),
    };
    Ok((rhs, remap))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::options::{OptionContext, OptionValue};
    use crate::testing::MemoryEnv;
    use std::sync::Arc;

    fn messages(errors: &[ConfigError]) -> Vec<String> {
        errors.iter().map(ToString::to_string).collect()
    }

    /// The keys a table accepts, as its parser names them when it meets an unknown key
    /// (serde's "unknown field `x`, expected one of `a`, `b`").
    fn accepted_keys(table: &str, prefix: &str) -> Vec<String> {
        let text = format!("[{table}]\n{prefix}zz_unknown = 1\n");
        let (_, errors) = parse(&text, "c");
        let message = messages(&errors).join("\n");
        let Some((_, expected)) = message.split_once("expected") else {
            return Vec::new();
        };
        let expected = expected.lines().next().unwrap_or_default();
        expected
            .split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn every_configuration_key_has_a_help_tag() {
        // Plan M9.3: the configuration reference is checked against the parser. Each section
        // has the tag `config-{section}` and each key `config-{section}.{key}`; the keys of
        // `[keymap.<mode>]` are mappings, and those of `[editor]` options, which have their
        // own tags.
        let help = crate::core::help::HelpIndex::new();
        let mut missing = Vec::new();
        for section in KNOWN_KEYS {
            if help.tag(&format!("config-{section}")).is_none() {
                missing.push(format!("config-{section}"));
            }
        }
        let tables = [
            ("files", "files"),
            ("log", "log"),
            ("persist", "persist"),
            ("search", "search"),
            ("shell", "shell"),
            ("git", "git"),
            ("remote", "remote"),
            ("container", "container"),
            ("syntax", "syntax"),
            ("theme", "theme"),
            ("statusline", "statusline"),
            ("grep", "grep"),
            ("make", "make"),
            ("languages.x", "languages"),
            ("agents.x", "agents"),
            ("language_servers.x", "language_servers"),
        ];
        let mut probed = 0;
        for (table, name) in tables {
            let keys = accepted_keys(table, "");
            assert!(!keys.is_empty(), "[{table}] names no keys");
            probed += keys.len();
            for key in keys {
                let tag = format!("config-{name}.{key}");
                if help.tag(&tag).is_none() {
                    missing.push(tag);
                }
            }
        }
        assert!(probed > 30, "keys are found ({probed})");
        assert!(
            missing.is_empty(),
            "configuration without help: {missing:?}"
        );
    }

    #[test]
    fn one_bad_editor_entry_is_skipped_and_the_others_apply() {
        let text = "[editor]\nnumber = true\ntabstop = 0\nshiftwidth = 4\nmouse = \"z\"\n";
        let (config, errors) = parse(text, "c.toml");
        let ctx = OptionContext::default();
        assert!(config.options.flag(OptionId::Number, ctx));
        assert_eq!(config.options.number(OptionId::ShiftWidth, ctx), 4);
        assert_eq!(config.options.number(OptionId::TabStop, ctx), 8);
        assert_eq!(
            messages(&errors),
            [
                "c.toml:3:11: editor.tabstop: E474: Invalid argument: tabstop=0 (must be between 1 and 9999)",
                "c.toml:5:9: editor.mouse: E474: Invalid argument: mouse=z (unknown flag `z`)",
            ]
        );
    }

    #[test]
    fn an_option_set_twice_under_different_names_is_reported() {
        // Finding M0-1.6: `ts` and `tabstop` both set 'tabstop', and which one applied
        // depended on the names' sort order.
        let text = "[editor]\ntabstop = 4\nnumber = true\nts = 2\nnu = false\n";
        let (config, errors) = parse(text, "c.toml");
        let ctx = OptionContext::default();
        assert_eq!(config.options.number(OptionId::TabStop, ctx), 4);
        assert!(config.options.flag(OptionId::Number, ctx));
        assert_eq!(
            messages(&errors),
            [
                "c.toml:4:6: editor.ts: `tabstop` on line 2 already sets the tabstop option; \
                 this entry is ignored",
                "c.toml:5:6: editor.nu: `number` on line 3 already sets the number option; \
                 this entry is ignored",
            ]
        );
        // The short name first: it applies and the full name is reported.
        let (config, errors) = parse("[editor]\nts = 2\ntabstop = 4\n", "c.toml");
        assert_eq!(config.options.number(OptionId::TabStop, ctx), 2);
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    #[test]
    fn the_file_size_limit_is_read_and_checked() {
        let (config, errors) = parse("[files]\nmax_file_size_mib = 16\n", "c");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(config.max_file_size, 16 * MIB);
        assert_eq!(Config::default().max_file_size, DEFAULT_MAX_FILE_SIZE);
        let (config, errors) = parse("[files]\nhash_limit_mib = 0\n", "c");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(config.hash_limit, 0);
        assert_eq!(Config::default().hash_limit, DEFAULT_HASH_LIMIT);
        let (_, errors) = parse("[files]\nhash_limit_mib = -1\n", "c");
        assert_eq!(
            errors.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["c:2:18: files.hash_limit_mib: must be between 0 and 1048576"]
        );
        for bad in ["0", "-1", "1048577"] {
            let (config, errors) = parse(&format!("[files]\nmax_file_size_mib = {bad}\n"), "c");
            assert_eq!(config.max_file_size, DEFAULT_MAX_FILE_SIZE, "{bad}");
            assert_eq!(
                messages(&errors),
                ["c:2:21: files.max_file_size_mib: must be between 1 and 1048576"],
                "{bad}"
            );
        }
        let (_, errors) = parse("[files]\nmax_size = 1\n", "c");
        assert!(
            messages(&errors)
                .first()
                .is_some_and(|m| m.contains("files: unknown field `max_size`")),
            "{errors:?}"
        );
    }

    #[test]
    fn search_limits_are_read_and_checked() {
        let defaults = Config::default();
        assert_eq!(defaults.search_cache_limit, 256 * MIB);
        assert_eq!(defaults.search_lookahead, 64 * MIB);
        let (config, errors) = parse("[search]\ncache_limit_mib = 8\nlookahead_mib = 2\n", "c");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(config.search_cache_limit, 8 * MIB);
        assert_eq!(config.search_lookahead, 2 * MIB);
        let (config, errors) = parse("[search]\ncache_limit_mib = 0\nlookahead_mib = -1\n", "c");
        assert_eq!(config.search_cache_limit, 256 * MIB);
        assert_eq!(
            messages(&errors),
            [
                "c:2:19: search.cache_limit_mib: must be between 1 and 65536",
                "c:3:17: search.lookahead_mib: must be between 1 and 65536",
            ]
        );
        let (_, errors) = parse("[search]\nlimit = 1\n", "c");
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn grep_and_make_sections_set_programs_formats_and_limits() {
        // Plan M4.2 (design D30, gap G7): regex formats in place of 'errorformat'.
        let text = r#"
[grep]
program = "git grep -n $*"
error_formats = ["grep"]
output_limit_mib = 2

[make]
program = "cargo build"
error_formats = ["mine", "rustc"]

[[make.custom_formats]]
name = "mine"
pattern = '^(?<file>\S+) line (?<line>\d+): (?<message>.*)$'
continuation = '^\s+(?<message>.+)$'
"#;
        let (config, errors) = parse(text, "c");
        assert!(errors.is_empty(), "{errors:?}");
        let ctx = OptionContext::default();
        assert_eq!(
            config.options.get(OptionId::GrepPrg, ctx),
            OptionValue::String("git grep -n $*".into())
        );
        assert_eq!(
            config.options.get(OptionId::MakePrg, ctx),
            OptionValue::String("cargo build".into())
        );
        assert!(
            config
                .editor_options
                .iter()
                .any(|(id, _)| *id == OptionId::MakePrg),
            ":Config reload sets the programs too"
        );
        let names = |formats: &[crate::core::quickfix::format::ErrorFormat]| {
            formats
                .iter()
                .map(|f| f.name().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&config.quickfix.grep_formats), ["grep"]);
        assert_eq!(names(&config.quickfix.make_formats), ["mine", "rustc"]);
        assert_eq!(config.quickfix.grep_limit, 2 << 20);
        assert_eq!(
            config.quickfix.make_limit,
            crate::core::quickfix::format::DEFAULT_JOB_OUTPUT_LIMIT
        );
    }

    #[test]
    fn each_section_uses_its_own_custom_format_of_a_name_both_define() {
        // Review finding M-6: `[make]` used the `[grep]` format of the same name.
        let text = r#"
[grep]
error_formats = ["mine"]

[[grep.custom_formats]]
name = "mine"
pattern = '^grep (?<file>\S+):(?<line>\d+): (?<message>.*)$'

[[grep.custom_formats]]
name = "shared"
pattern = '^shared (?<file>\S+):(?<line>\d+): (?<message>.*)$'

[make]
error_formats = ["mine", "shared"]

[[make.custom_formats]]
name = "mine"
pattern = '^make (?<file>\S+):(?<line>\d+): (?<message>.*)$'
"#;
        let (config, errors) = parse(text, "c");
        assert!(errors.is_empty(), "{errors:?}");
        let recognizes = |formats, line: &str| {
            let mut parser = crate::core::quickfix::format::OutputParser::new(formats);
            let mut entries = parser.line(line);
            entries.extend(parser.finish());
            entries.iter().any(|e| e.entry.valid)
        };
        let grep = &config.quickfix.grep_formats;
        let make = &config.quickfix.make_formats;
        assert!(recognizes(Arc::clone(grep), "grep a.c:1: x"));
        assert!(!recognizes(Arc::clone(grep), "make a.c:1: x"));
        assert!(recognizes(Arc::clone(make), "make a.c:1: x"));
        assert!(!recognizes(Arc::clone(make), "grep a.c:1: x"));
        assert!(
            recognizes(Arc::clone(make), "shared a.c:1: x"),
            "a format of the other section can be named"
        );
    }

    #[test]
    fn bad_error_formats_are_reported_with_where_they_are() {
        let text = r#"
[grep]
error_formats = ["vimgrep", "nope"]
output_limit_mib = 0

[[grep.custom_formats]]
name = "bad"
pattern = '(?<file>\h+)'

[[grep.custom_formats]]
name = "odd"
pattern = '(?<file>.+):(?<lnum>\d+)'

[make]
colour = true
"#;
        let (config, errors) = parse(text, "c");
        assert_eq!(
            config.quickfix.grep_formats.len(),
            crate::core::quickfix::format::DEFAULT_GREP_FORMATS.len(),
            "the default formats stay"
        );
        let messages = messages(&errors);
        assert_eq!(messages.len(), 5, "{messages:?}");
        assert!(
            messages
                .iter()
                .any(|m| m.starts_with("c:8:11: grep.custom_formats: ") && m.contains("\\h")),
            "{messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.starts_with("c:12:11: grep.custom_formats: ") && m.contains("lnum")),
            "{messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.starts_with("c:3:17: grep.error_formats: ") && m.contains("nope")),
            "{messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m == "c:4:20: grep.output_limit_mib: must be between 1 and 65536"),
            "{messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("make: unknown field `colour`")),
            "{messages:?}"
        );
    }

    #[test]
    fn the_shell_output_limit_is_read_and_checked() {
        assert_eq!(Config::default().shell_output_limit, 64 * MIB);
        let (config, errors) = parse("[shell]\noutput_limit_mib = 3\n", "c");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(config.shell_output_limit, 3 * MIB);
        let (config, errors) = parse("[shell]\noutput_limit_mib = 0\n", "c");
        assert_eq!(config.shell_output_limit, 64 * MIB);
        assert_eq!(
            messages(&errors),
            ["c:2:20: shell.output_limit_mib: must be between 1 and 65536"]
        );
    }

    #[test]
    fn the_journal_sync_interval_is_read_and_checked() {
        assert_eq!(Config::default().journal_sync_ms, 1000);
        let (config, errors) = parse("[files]\njournal_sync_ms = 0\n", "c");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(config.journal_sync_ms, 0);
        for bad in ["-1", "60001"] {
            let (config, errors) = parse(&format!("[files]\njournal_sync_ms = {bad}\n"), "c");
            assert_eq!(config.journal_sync_ms, 1000, "{bad}");
            assert_eq!(
                messages(&errors),
                ["c:2:19: files.journal_sync_ms: must be between 0 and 60000"],
                "{bad}"
            );
        }
    }

    #[test]
    fn the_skip_list_replaces_the_default_or_is_ignored_whole() {
        assert_eq!(Config::default().skip, None);
        let (config, errors) = parse("[persist]\nskip = [\"/tmp/*\", \"*.gpg\"]\n", "c");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(config.skip, Some(vec!["/tmp/*".into(), "*.gpg".into()]));
        let (config, errors) = parse("[persist]\nskip = []\n", "c");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(config.skip, Some(Vec::new()));
        let (config, errors) = parse("[persist]\nskip = [\"/tmp/*\", \"\"]\n", "c");
        assert_eq!(config.skip, None);
        assert_eq!(
            messages(&errors),
            [
                "c:2:19: persist.skip: patterns must be non-empty and contain no NUL byte; \
                 the default list is used"
            ]
        );
        let (_, errors) = parse("[persist]\nskip = \"/tmp/*\"\n", "c");
        assert_eq!(errors.len(), 1, "{errors:?}");
        let (config, errors) = parse("[persist]\nregisters = false\n", "c");
        assert!(errors.is_empty(), "{errors:?}");
        assert!(!config.persist_registers);
        assert!(Config::default().persist_registers);
        let (_, errors) = parse("[persist]\nregister = false\n", "c");
        assert!(
            messages(&errors)
                .first()
                .is_some_and(|m| m.contains("unknown field `register`")),
            "{errors:?}"
        );
    }

    #[test]
    fn list_options_accept_strings_and_arrays() {
        let (config, errors) = parse(
            "[editor]\nclipboard = \"unnamedplus\"\nbackspace = [\"eol\"]\n",
            "c",
        );
        assert!(errors.is_empty(), "{errors:?}");
        let ctx = OptionContext::default();
        assert_eq!(
            config.options.get(OptionId::Clipboard, ctx),
            OptionValue::StringList(vec!["unnamedplus".into()])
        );
        assert_eq!(
            config.options.get(OptionId::Backspace, ctx),
            OptionValue::StringList(vec!["eol".into()])
        );
    }

    #[test]
    fn syntax_errors_ignore_the_whole_file() {
        let (config, errors) = parse("[editor]\nnumber = true\ntabstop = \n", "c.toml");
        assert_eq!(config, Config::default());
        assert!(
            matches!(errors.as_slice(), [ConfigError::Syntax { line: 3, .. }]),
            "{errors:?}"
        );
    }

    #[test]
    fn unknown_sections_and_keys_are_reported() {
        let text = "[keymaps.normal]\nY = \"y$\"\n\n[log]\nlevel = \"debug\"\nformat = \"json\"\n";
        let (config, errors) = parse(text, "c.toml");
        let messages = messages(&errors);
        assert_eq!(messages.len(), 2, "{messages:?}");
        assert!(messages[0].starts_with("c.toml:1:"), "{messages:?}");
        assert!(messages[0].contains("keymaps: unknown section"));
        assert!(
            messages[1].contains("log: unknown field `format`"),
            "{messages:?}"
        );
        // The [log] section had an error, so none of it applies.
        assert_eq!(config.log_level, None);
    }

    #[test]
    fn keymaps_are_read_entry_by_entry() {
        let text = concat!(
            "leader = \"<Space>\"\n",
            "[keymap.normal]\n",
            "\"<C-p>\" = { action = \"config.reload\" }\n",
            "\"<Leader>w\" = \":w<CR>\"\n",
            "\"Y\" = \"y$\"\n",
            "\"Q\" = { keys = \"@q\", remap = true }\n",
            "\"<Bad>\" = \"x\"\n",
            "\"Z\" = { action = \"picker.nothing\" }\n",
            "\"K\" = 3\n",
            "\"\" = \"x\"\n",
            "[keymap.insert]\n",
            "jk = \"<Esc>\"\n",
            "x = \"<Nop>\"\n",
            "[keymap.terminal]\n",
            "a = \"b\"\n",
        );
        let (config, errors) = parse(text, "c");
        assert_eq!(
            messages(&errors),
            [
                "c:7:1: keymap.normal.<Bad>: unknown key name `<Bad>`",
                format!(
                    "c:8:7: keymap.normal.Z: unknown action `picker.nothing` (known: {})",
                    NamedAction::ALL
                        .iter()
                        .map(|a| a.name())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
                .as_str(),
                "c:9:7: keymap.normal.K: must be keys or a table with `keys` or `action`",
                "c:10:1: keymap.normal.: the keys to map are empty",
                "c:14:9: keymap.terminal: unknown mode (expected normal, visual, select, operator, insert, or command)",
            ]
        );
        let ctx = NotationContext {
            leader: KeyInput::char(' '),
        };
        let shown: Vec<(ModeSet, String, String, bool)> = config
            .mappings
            .iter()
            .map(|m| {
                let rhs = match &m.rhs {
                    MapRhs::Keys(keys) => crate::core::keymap::format_keys(keys),
                    MapRhs::Action(action) => action.to_string(),
                };
                (
                    m.modes,
                    crate::core::keymap::format_keys(&m.lhs),
                    rhs,
                    m.remap,
                )
            })
            .collect();
        let normal = ModeSet::from_config_name("normal").expect("a mode");
        let insert = ModeSet::from_config_name("insert").expect("a mode");
        assert_eq!(
            shown,
            [
                (normal, "<C-p>".into(), "config.reload".into(), false),
                (normal, "<Space>w".into(), ":w<CR>".into(), false),
                (normal, "Y".into(), "y$".into(), false),
                (normal, "Q".into(), "@q".into(), true),
                (insert, "jk".into(), "<Esc>".into(), false),
                (insert, "x".into(), String::new(), false),
            ]
        );
        assert_eq!(
            parse_keys("<Leader>", ctx).expect("valid"),
            [KeyInput::char(' ')]
        );
    }

    #[test]
    fn leader_and_log_level_are_read() {
        let (config, errors) = parse("leader = \"<Space>\"\n[log]\nlevel = \"info\"\n", "c");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(config.leader, KeyInput::char(' '));
        assert_eq!(config.log_level, Some(LogLevel::Info));
        let (_, errors) = parse("leader = \"ab\"\n[log]\nlevel = \"loud\"\n", "c");
        assert_eq!(
            messages(&errors),
            [
                "c:1:10: leader: must be exactly one key",
                "c:3:9: log.level: unknown log level `loud` (expected error, warn, info, debug, or trace)",
            ]
        );
    }

    #[tokio::test]
    async fn a_missing_file_means_defaults_without_errors() {
        let env = EnvHandle::new(Arc::new(MemoryEnv::new()));
        let path = EnvPath::new("/home/u/.config/vied/config.toml").expect("absolute path");
        let (config, errors) = load(&env, &path).await;
        assert_eq!(config, Config::default());
        assert!(errors.is_empty());
    }

    #[tokio::test]
    async fn a_server_one_file_defines_may_be_named_in_the_other() {
        // Review M5 H-3: the project's file names a server the user's file defines, and the
        // other way round; only names neither defines are errors, against the file naming
        // them.
        let mem = MemoryEnv::new();
        let path = EnvPath::new("/home/u/c.toml").expect("absolute path");
        mem.add_file(
            &path,
            b"[language_servers.mine]\ncommand = \"my-ls\"\n[languages.go]\nlanguage_servers = [\"theirs\", \"gone\"]\n"
                .to_vec(),
        );
        let env = EnvHandle::new(Arc::new(mem));
        let text = "[language_servers.theirs]\ncommand = \"their-ls\"\n\
                    [languages.rust]\nlanguage_servers = [\"mine\", \"nope\"]\n";
        let project = crate::core::trust::ProjectConfigFile {
            root: EnvPath::new("/p").expect("absolute path"),
            path: EnvPath::new("/p/.vied/config.toml").expect("absolute path"),
            text: text.to_string(),
            hash: String::new(),
            commands: Vec::new(),
        };
        let (config, errors) = load_with_project(&env, &path, Some(&project)).await;
        assert_eq!(
            messages(&errors),
            [
                "/home/u/c.toml:1:1: languages.go.language_servers: no language server is named `gone`",
                "/p/.vied/config.toml:1:1: languages.rust.language_servers: no language server is named `nope`",
            ]
        );
        let names: Vec<&str> = config
            .lsp
            .servers_for("rust")
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(names, ["mine"]);
    }

    #[tokio::test]
    async fn files_are_read_through_the_environment() {
        let mem = MemoryEnv::new();
        let path = EnvPath::new("/c.toml").expect("absolute path");
        mem.add_file(&path, b"[editor]\nwrap = false\n".to_vec());
        let env = EnvHandle::new(Arc::new(mem));
        let (config, errors) = load(&env, &path).await;
        assert!(errors.is_empty());
        assert!(
            !config
                .options
                .flag(OptionId::Wrap, OptionContext::default())
        );
    }
}
