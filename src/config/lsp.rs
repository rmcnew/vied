//! `[language_servers.<name>]` (design §11.1, §17.2, plan M5.2): how vied starts each language
//! server. The servers of each language are named by `language_servers` in
//! `[languages.<name>]`, read with the other language keys.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;
use toml::Spanned;

use super::ConfigError;
use super::presentation::{Invalid, is_plain_name};
use crate::core::lsp::config::ServerOverride;

/// The fields of `[language_servers.<name>]`.
const SERVER_FIELDS: &[&str] = &[
    "command",
    "args",
    "environment",
    "initialization_options",
    "settings",
    "root_markers",
    "message_limit_mib",
    "request_timeout_ms",
];

/// The largest `message_limit_mib`: 1 GiB.
const MAX_MESSAGE_MIB: i64 = 1024;

/// The longest `request_timeout_ms`: ten minutes.
const MAX_TIMEOUT_MS: i64 = 600_000;

#[derive(Debug, serde::Deserialize)]
struct ServersOnly {
    #[serde(default)]
    language_servers: BTreeMap<String, Spanned<toml::Value>>,
}

/// Converts a TOML value to JSON, for settings and initialization options.
pub(super) fn to_json(value: &toml::Value) -> Value {
    match value {
        toml::Value::String(s) => Value::String(s.clone()),
        toml::Value::Integer(n) => Value::from(*n),
        toml::Value::Float(f) => {
            serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number)
        }
        toml::Value::Boolean(b) => Value::Bool(*b),
        toml::Value::Datetime(d) => Value::String(d.to_string()),
        toml::Value::Array(items) => Value::Array(items.iter().map(to_json).collect()),
        toml::Value::Table(table) => {
            Value::Object(table.iter().map(|(k, v)| (k.clone(), to_json(v))).collect())
        }
    }
}

/// Reads `[language_servers.<name>]`; a server whose table is invalid is reported and
/// ignored.
pub(super) fn parse_servers(
    text: &str,
    invalid: Invalid<'_>,
    errors: &mut Vec<ConfigError>,
) -> Vec<ServerOverride> {
    let section = match toml::from_str::<ServersOnly>(text) {
        Ok(section) => section,
        Err(e) => {
            let span = e.span().unwrap_or(0..0);
            errors.push(invalid(
                span,
                "language_servers".into(),
                e.message().to_string(),
            ));
            return Vec::new();
        }
    };
    let mut entries: Vec<_> = section.language_servers.into_iter().collect();
    entries.sort_by_key(|(_, value)| value.span().start);
    let mut servers = Vec::new();
    for (name, value) in entries {
        let path = format!("language_servers.{name}");
        if !is_plain_name(&name) {
            let message = "a server name has only letters, digits, `_`, `-`, and `.`";
            errors.push(invalid(value.span(), path, message.into()));
            continue;
        }
        match server(&name, value.get_ref()) {
            Ok(server) => servers.push(server),
            Err((key, message)) => {
                let key = if key.is_empty() {
                    path
                } else {
                    format!("{path}.{key}")
                };
                errors.push(invalid(value.span(), key, message));
            }
        }
    }
    servers
}

/// Checks one server table.
fn server(name: &str, value: &toml::Value) -> Result<ServerOverride, (String, String)> {
    let Some(table) = value.as_table() else {
        return Err((String::new(), "must be a table".into()));
    };
    for key in table.keys() {
        if !SERVER_FIELDS.contains(&key.as_str()) {
            return Err((
                key.clone(),
                format!(
                    "unknown field `{key}`, expected one of {}",
                    super::quoted_list(SERVER_FIELDS)
                ),
            ));
        }
    }
    let fail = |key: &str, message: &str| (key.to_string(), message.to_string());
    let string = |key: &str| -> Result<Option<String>, (String, String)> {
        match table.get(key) {
            None => Ok(None),
            Some(toml::Value::String(s)) if !s.is_empty() && !s.contains('\0') => {
                Ok(Some(s.clone()))
            }
            Some(_) => Err(fail(key, "must be a non-empty string")),
        }
    };
    let strings = |key: &str| -> Result<Option<Vec<String>>, (String, String)> {
        let Some(value) = table.get(key) else {
            return Ok(None);
        };
        let items: Option<Vec<String>> = value.as_array().and_then(|items| {
            items
                .iter()
                .map(|i| i.as_str().filter(|s| !s.contains('\0')).map(str::to_string))
                .collect()
        });
        match items {
            Some(items) => Ok(Some(items)),
            None => Err(fail(key, "must be a list of strings")),
        }
    };
    let environment = match table.get("environment") {
        None => None,
        Some(toml::Value::Table(vars)) => {
            let mut out = Vec::new();
            for (k, v) in vars {
                match v.as_str() {
                    Some(v) if !k.is_empty() && !k.contains(['=', '\0']) && !v.contains('\0') => {
                        out.push((k.clone(), v.to_string()));
                    }
                    _ => return Err(fail("environment", "must be a table of names and strings")),
                }
            }
            Some(out)
        }
        Some(_) => return Err(fail("environment", "must be a table of names and strings")),
    };
    let message_limit = match table.get("message_limit_mib") {
        None => None,
        Some(value) => match value.as_integer() {
            Some(n) if (1..=MAX_MESSAGE_MIB).contains(&n) => {
                usize::try_from(n).ok().map(|n| n << 20)
            }
            _ => {
                return Err(fail(
                    "message_limit_mib",
                    &format!("must be between 1 and {MAX_MESSAGE_MIB}"),
                ));
            }
        },
    };
    let request_timeout = match table.get("request_timeout_ms") {
        None => None,
        Some(value) => match value.as_integer() {
            Some(n) if (1..=MAX_TIMEOUT_MS).contains(&n) => {
                u64::try_from(n).ok().map(Duration::from_millis)
            }
            _ => {
                return Err(fail(
                    "request_timeout_ms",
                    &format!("must be between 1 and {MAX_TIMEOUT_MS}"),
                ));
            }
        },
    };
    Ok(ServerOverride {
        name: name.to_string(),
        command: string("command")?,
        args: strings("args")?,
        environment,
        initialization_options: table.get("initialization_options").map(to_json),
        settings: table.get("settings").map(to_json),
        root_markers: strings("root_markers")?,
        message_limit,
        request_timeout,
    })
}
