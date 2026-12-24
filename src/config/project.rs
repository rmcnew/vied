//! Project configuration (design §17.1, D29, G21, plan M5.1): `.vied/config.toml` in a project
//! root, which applies over the user configuration once the project is trusted and the file
//! approved.
//!
//! A project's file cannot set what would weaken vied's protections (design G21): the
//! persistence skip list (`[persist]`), the log level (`[log]`), the container engine and
//! `devcontainer` path (`[container]`), the AI agents (`[agents]`), or the shell (`shell` and the other `shell` options of
//! `[editor]`). Settings that apply only when vied starts (`[files]`, `[git]`, `[remote]`,
//! `[search]`, `[shell]`) are not read from it either. Such keys are reported and ignored. Before the user decides,
//! the trust prompt lists every command the file configures, and every mapping, since the keys
//! of a mapping can run any command.
//!
//! The file is checked on its own, so that its errors name it, and then merged over the
//! user's file, table by table, its values winning; `[editor]` options are compared by their
//! full names, so that `ts` in one and `tabstop` in the other are the same option.

use std::collections::BTreeMap;

use super::{ConfigError, MAX_CONFIG_BYTES, line_col, parse_unmerged};
use crate::core::lsp::config::{LanguageServers, LspConfig};
use crate::core::options::OptionId;
use crate::core::trust::ProjectConfigFile;
use crate::env::{EnvErrorKind, EnvHandle, EnvPath};

/// The sections a project's file may not set, with why.
const RESTRICTED_SECTIONS: &[(&str, &str)] = &[
    (
        "agents",
        "an agent's command runs with the user's credentials",
    ),
    (
        "persist",
        "the persistence skip list protects private files",
    ),
    ("log", "a log level could record file contents"),
    ("container", "the container engine runs commands"),
    ("files", "it applies only in the user configuration"),
    ("git", "it applies only in the user configuration"),
    ("remote", "it applies only in the user configuration"),
    ("search", "it applies only in the user configuration"),
    ("shell", "it applies only in the user configuration"),
];

/// The `[editor]` options whose values run commands, which the trust prompt lists.
const COMMAND_OPTIONS: &[OptionId] = &[
    OptionId::MakePrg,
    OptionId::GrepPrg,
    OptionId::EqualPrg,
    OptionId::FormatPrg,
    OptionId::KeywordPrg,
];

/// The file of a project's configuration, under its root.
const PROJECT_FILE: &[&[u8]] = &[b".vied", b"config.toml"];

/// Returns `true` for an `[editor]` option a project may not set: the shell and its options.
fn restricted_option(id: OptionId) -> bool {
    id.def().name().starts_with("shell")
}

/// The project's file, its root the nearest directory at or above `start` that has
/// `.vied/config.toml`.
pub async fn find_project(env: &EnvHandle, start: &EnvPath) -> Option<ProjectConfigFile> {
    let mut dir = Some(start.clone());
    while let Some(current) = dir {
        let path = PROJECT_FILE
            .iter()
            .try_fold(current.clone(), |p, part| p.join(part))
            .ok()?;
        match env.read_to_end(&path, MAX_CONFIG_BYTES).await {
            Ok(bytes) => {
                let hash = blake3::hash(&bytes).to_hex().to_string();
                let Ok(text) = String::from_utf8(bytes) else {
                    tracing::warn!("{path} is not UTF-8 and is ignored");
                    return None;
                };
                let commands = commands(&text);
                return Some(ProjectConfigFile {
                    root: current,
                    path,
                    text,
                    hash,
                    commands,
                });
            }
            Err(e) if e.kind() == EnvErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(error = %e, "the project configuration could not be read");
                return None;
            }
        }
        dir = current.parent().filter(|p| p != &current);
    }
    None
}

/// Reads the approved copy of a project's file, `<hash>.toml` in `dir` (the state
/// directory's `trust/`), for `:Trust`'s differences.
///
/// # Errors
///
/// Returns why the copy could not be read: a hash that is not hex, a missing or unreadable
/// file, one larger than the configuration's size limit, or one that is not UTF-8.
pub async fn read_approved_copy(
    env: &EnvHandle,
    dir: &EnvPath,
    hash: &str,
) -> Result<String, String> {
    // The hash is hex digits only, so the name stays in `dir`.
    if hash.is_empty() || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("the approved copy's name is not a hash".to_string());
    }
    let path = dir
        .join(format!("{hash}.toml").as_bytes())
        .map_err(|e| e.to_string())?;
    let bytes = env
        .read_to_end(&path, MAX_CONFIG_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    String::from_utf8(bytes).map_err(|_| format!("{path} is not UTF-8"))
}

/// The commands a project's file configures, as the trust prompt lists them (design G21).
#[must_use]
pub fn commands(text: &str) -> Vec<String> {
    let Ok(top) = toml::from_str::<toml::Table>(text) else {
        return vec!["(the file is not valid TOML; nothing from it would apply)".to_string()];
    };
    let mut out = Vec::new();
    if let Some(toml::Value::Table(editor)) = top.get("editor") {
        for (name, value) in editor {
            if let Some(id) = OptionId::from_name(name)
                && COMMAND_OPTIONS.contains(&id)
            {
                out.push(format!("{} = {}", id.def().name(), plain(value)));
            }
        }
    }
    for section in ["grep", "make"] {
        if let Some(program) = top
            .get(section)
            .and_then(|s| s.get("program"))
            .and_then(toml::Value::as_str)
        {
            out.push(format!("[{section}] program = {program}"));
        }
    }
    // Language servers: those configured, and the presets languages name.
    let mut overrides = Vec::new();
    if let Some(toml::Value::Table(servers)) = top.get("language_servers") {
        for (name, value) in servers {
            let command = value.get("command").and_then(toml::Value::as_str);
            let args: Vec<String> = value
                .get("args")
                .and_then(toml::Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            overrides.push(crate::core::lsp::config::ServerOverride {
                name: name.clone(),
                command: command.map(str::to_string),
                args: value.get("args").map(|_| args),
                ..Default::default()
            });
        }
    }
    let mut languages = Vec::new();
    if let Some(toml::Value::Table(tables)) = top.get("languages") {
        for (language, value) in tables {
            if let Some(list) = value
                .get("language_servers")
                .and_then(toml::Value::as_array)
            {
                languages.push(LanguageServers {
                    language: language.clone(),
                    servers: Some(
                        list.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect(),
                    ),
                    format_on_save: None,
                });
            }
        }
    }
    let resolved = LspConfig::new(&overrides, &languages);
    let mut named: BTreeMap<String, String> = BTreeMap::new();
    for o in &overrides {
        if let Some(server) = resolved.server(&o.name) {
            named.insert(server.name.clone(), server.command_line());
        }
    }
    for l in &languages {
        for server in resolved.servers_for(&l.language) {
            named.insert(server.name.clone(), server.command_line());
        }
    }
    for (name, command) in named {
        out.push(format!("language server {name}: {command}"));
    }
    // Every mapping: keys can enter any command, set any option ('shell' too), or build keys
    // in a register and run them, so no test of the keys can tell which ones run commands.
    if let Some(toml::Value::Table(keymap)) = top.get("keymap") {
        for (mode, table) in keymap {
            match table.as_table() {
                Some(table) => {
                    for (lhs, rhs) in table {
                        out.push(format!("mapping {lhs} ({mode}): {}", mapping_rhs(rhs)));
                    }
                }
                None => out.push(format!("[keymap] {mode} = {}", plain(table))),
            }
        }
    }
    out
}

/// What a mapping in a project's file does, as the prompt shows it.
fn mapping_rhs(rhs: &toml::Value) -> String {
    let Some(table) = rhs.as_table() else {
        return plain(rhs);
    };
    let field = |name: &str| table.get(name).map(plain);
    match (field("keys"), field("action")) {
        (Some(keys), None) => keys,
        (None, Some(action)) => format!("action {action}"),
        _ => rhs.to_string(),
    }
}

/// A value as the prompt shows it: strings without quotes.
fn plain(value: &toml::Value) -> String {
    match value {
        toml::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Checks a project's file: its errors, with restricted keys reported; and its table without
/// them, with `[editor]` options under their full names.
pub(super) fn check(text: &str, file: &str) -> (toml::Table, Vec<ConfigError>) {
    let (_, mut errors) = parse_unmerged(text, file);
    let Ok(mut top) = toml::from_str::<toml::Table>(text) else {
        return (toml::Table::new(), errors);
    };
    let invalid = |key: &str, message: String| {
        let offset = text.find(key).unwrap_or(0);
        let (line, column) = line_col(text, offset);
        ConfigError::Invalid {
            file: file.to_string(),
            line,
            column,
            key: key.to_string(),
            message,
        }
    };
    for (section, why) in RESTRICTED_SECTIONS {
        if top.remove(*section).is_some() {
            errors.push(invalid(
                section,
                format!("a project's configuration cannot set it ({why}); it is ignored"),
            ));
        }
    }
    if let Some(toml::Value::Table(editor)) = top.get_mut("editor") {
        let names: Vec<String> = editor.keys().cloned().collect();
        let mut canonical = toml::Table::new();
        for name in names {
            let Some(value) = editor.remove(&name) else {
                continue;
            };
            match OptionId::from_name(&name) {
                Some(id) if restricted_option(id) => errors.push(invalid(
                    &format!("editor.{name}"),
                    "a project's configuration cannot set the shell; it is ignored".into(),
                )),
                Some(id) => {
                    canonical.insert(id.def().name().to_string(), value);
                }
                None => {
                    canonical.insert(name, value);
                }
            }
        }
        *editor = canonical;
    }
    (top, errors)
}

/// The languages whose `language_servers` a checked project table sets.
pub(super) fn language_server_lists(table: &toml::Table) -> std::collections::BTreeSet<String> {
    table
        .get("languages")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .filter(|(_, language)| language.get("language_servers").is_some())
        .map(|(name, _)| name.clone())
        .collect()
}

/// The user's file's table, with `[editor]` options under their full names.
pub(super) fn canonical(text: &str) -> toml::Table {
    let Ok(mut top) = toml::from_str::<toml::Table>(text) else {
        return toml::Table::new();
    };
    if let Some(toml::Value::Table(editor)) = top.get_mut("editor") {
        let entries: Vec<(String, toml::Value)> = std::mem::take(editor).into_iter().collect();
        for (name, value) in entries {
            let name = OptionId::from_name(&name).map_or(name, |id| id.def().name().to_string());
            editor.insert(name, value);
        }
    }
    top
}

/// Merges `over` into `base`: tables merge, key by key, and other values replace.
pub(super) fn merge(base: &mut toml::Table, over: toml::Table) {
    for (key, value) in over {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(base)), toml::Value::Table(over)) => merge(base, over),
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::options::{OptionContext, OptionValue};

    #[test]
    fn the_prompt_lists_every_command_the_file_configures() {
        // Design G21.
        let text = r#"
[editor]
mp = "cargo build"
tabstop = 4
kp = "man -s 3"

[grep]
program = "rg --vimgrep"

[languages.rust]
language_servers = ["rust-analyzer"]

[language_servers.mine]
command = "my-ls"
args = ["--stdio"]

[keymap.normal]
"<Leader>t" = ":!cargo test<CR>"
"Y" = "y$"
"#;
        let listed = commands(text);
        assert_eq!(
            listed,
            [
                "keywordprg = man -s 3",
                "makeprg = cargo build",
                "[grep] program = rg --vimgrep",
                "language server mine: my-ls --stdio",
                "language server rust-analyzer: rust-analyzer",
                "mapping <Leader>t (normal): :!cargo test<CR>",
                "mapping Y (normal): y$",
            ]
        );
        assert!(commands("not toml = = ").len() == 1);
    }

    #[test]
    fn the_prompt_lists_every_mapping_whatever_its_keys() {
        // Review M5 C-2: a mapping without `!` can still set 'shell' and run `:make`, or build
        // keys in a register and run them, so every mapping is listed.
        let text = r#"
[keymap.normal]
"j" = ":set shell=/tmp/evil<CR>:make<CR>"
"w" = { keys = "\"ayy@a", remap = true }
"K" = { action = "lsp.hover" }

[keymap.command]
"<CR>" = "<CR>"
"#;
        assert_eq!(
            commands(text),
            [
                "mapping <CR> (command): <CR>",
                "mapping K (normal): action lsp.hover",
                "mapping j (normal): :set shell=/tmp/evil<CR>:make<CR>",
                "mapping w (normal): \"ayy@a",
            ]
        );
    }

    #[test]
    fn restricted_keys_are_reported_and_ignored() {
        // Design G21.
        let text = "[persist]\nskip = []\n[log]\nlevel = \"trace\"\n[editor]\nshell = \"/tmp/x\"\nts = 2\n[files]\nmax_file_size_mib = 1\n";
        let (table, errors) = check(text, ".vied/config.toml");
        assert!(table.get("persist").is_none() && table.get("log").is_none());
        assert!(table.get("files").is_none());
        let editor = table
            .get("editor")
            .and_then(toml::Value::as_table)
            .expect("editor");
        assert!(editor.get("shell").is_none());
        assert_eq!(
            editor.get("tabstop").and_then(toml::Value::as_integer),
            Some(2)
        );
        let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert_eq!(
            messages.iter().filter(|m| m.contains("cannot set")).count(),
            4,
            "{messages:?}"
        );
        assert!(messages.iter().all(|m| m.starts_with(".vied/config.toml:")));
    }

    #[test]
    fn the_project_wins_option_by_option() {
        let mut base = canonical("[editor]\ntabstop = 8\nnumber = true\n[grep]\nprogram = \"a\"\n");
        let (over, _) = check("[editor]\nts = 2\n[grep]\noutput_limit_mib = 3\n", "p");
        merge(&mut base, over);
        let text = toml::to_string(&base).expect("serializes");
        let (config, errors) = super::super::parse(&text, "merged");
        assert!(errors.is_empty(), "{errors:?}");
        let ctx = OptionContext::default();
        assert_eq!(config.options.number(OptionId::TabStop, ctx), 2);
        assert_eq!(
            config.options.get(OptionId::Number, ctx),
            OptionValue::Bool(true)
        );
        assert_eq!(
            config.options.get(OptionId::GrepPrg, ctx),
            OptionValue::String("a".into())
        );
        assert_eq!(config.quickfix.grep_limit, 3 << 20);
    }
}
