//! The configuration of how buffers and windows look (design §17.2): `[languages.<name>]`,
//! `[syntax]`, `[theme]`, and `[statusline]`.

use std::collections::BTreeMap;
use std::ops::Range;

use serde::Deserialize;
use toml::Spanned;

use super::ConfigError;
use crate::core::presentation::{PresentationConfig, StatusComponent};
use crate::core::syntax::{Grammar, Indentation, Injections, LanguageConfig};
use crate::core::theme::{StyleFields, parse_style_table};
use crate::files::MIB;

/// The largest value of `[syntax] max_file_size_mib`.
const MAX_SYNTAX_MIB: i64 = 1024;

/// The largest value of `[syntax] max_line_length`.
const MAX_LINE_LENGTH: i64 = 10_000_000;

/// The longest `[syntax] parse_timeout_ms`: ten minutes.
const MAX_PARSE_TIMEOUT_MS: i64 = 600_000;

/// The largest indentation value a language may set.
const MAX_INDENT: i64 = 9_999;

/// Reports an invalid entry: its span, key path, and message.
pub(super) type Invalid<'a> = &'a dyn Fn(Range<usize>, String, String) -> ConfigError;

/// The fields of `[languages.<name>]`.
const LANGUAGE_FIELDS: &[&str] = &[
    "grammar",
    "file_names",
    "patterns",
    "extensions",
    "shebangs",
    "line_comment",
    "block_comment",
    "injections",
    "shiftwidth",
    "tabstop",
    "softtabstop",
    "expandtab",
    "textwidth",
    "language_servers",
    "format_on_save",
];

/// The fields of a table, with their positions.
type Fields = BTreeMap<String, Spanned<toml::Value>>;

#[derive(Debug, Deserialize)]
struct LanguagesOnly {
    #[serde(default)]
    languages: BTreeMap<String, Spanned<Fields>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SyntaxSection {
    max_file_size_mib: Option<Spanned<i64>>,
    max_line_length: Option<Spanned<i64>>,
    parse_timeout_ms: Option<Spanned<i64>>,
}

#[derive(Debug, Deserialize)]
struct SyntaxOnly {
    #[serde(default)]
    syntax: Option<SyntaxSection>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeSection {
    name: Option<Spanned<String>>,
    #[serde(default)]
    overrides: BTreeMap<String, Spanned<StyleFields>>,
}

#[derive(Debug, Deserialize)]
struct ThemeOnly {
    #[serde(default)]
    theme: Option<ThemeSection>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusLineSection {
    left: Option<Spanned<Vec<Spanned<String>>>>,
    right: Option<Spanned<Vec<Spanned<String>>>>,
}

#[derive(Debug, Deserialize)]
struct StatusLineOnly {
    #[serde(default)]
    statusline: Option<StatusLineSection>,
}

/// Returns `true` if `name` can name a language or a theme: ASCII letters, digits, `_`,
/// `-`, and `.`, not starting with `.`.
pub(super) fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Reads `[languages.<name>]`: each language on its own, so that a mistake skips only it.
pub(super) fn parse_languages(
    text: &str,
    invalid: Invalid<'_>,
    config: &mut PresentationConfig,
    errors: &mut Vec<ConfigError>,
) {
    let section = match toml::from_str::<LanguagesOnly>(text) {
        Ok(section) => section,
        Err(e) => {
            let span = e.span().unwrap_or(0..0);
            errors.push(invalid(span, "languages".into(), e.message().to_string()));
            return;
        }
    };
    let mut entries: Vec<_> = section.languages.into_iter().collect();
    entries.sort_by_key(|(_, value)| value.span().start);
    for (name, value) in entries {
        let path = format!("languages.{name}");
        if !is_plain_name(&name) {
            let message = "a language name has only letters, digits, `_`, `-`, and `.`";
            errors.push(invalid(value.span(), path, message.into()));
            continue;
        }
        match language(name, &path, value.get_ref()) {
            Ok(language) => config.languages.push(language),
            Err((span, key, message)) => errors.push(invalid(span, key, message)),
        }
    }
}

/// An error in a language table: its span, key path, and message.
type FieldFailure = (Range<usize>, String, String);

/// Checks one `[languages.<name>]` table.
fn language(name: String, path: &str, fields: &Fields) -> Result<LanguageConfig, FieldFailure> {
    let error = |field: &Spanned<toml::Value>, key: &str, message: &str| {
        (field.span(), format!("{path}.{key}"), message.to_string())
    };
    for (key, value) in fields {
        if !LANGUAGE_FIELDS.contains(&key.as_str()) {
            let message = format!(
                "unknown field `{key}`, expected one of {}",
                super::quoted_list(LANGUAGE_FIELDS)
            );
            return Err((value.span(), format!("{path}.{key}"), message));
        }
    }
    let text = |key: &str| -> Result<Option<String>, FieldFailure> {
        match fields.get(key) {
            None => Ok(None),
            Some(value) => match value.get_ref() {
                toml::Value::String(s) if !s.is_empty() && !s.contains('\0') => Ok(Some(s.clone())),
                _ => Err(error(value, key, "must be a non-empty string")),
            },
        }
    };
    let list = |key: &str| -> Result<Vec<String>, FieldFailure> {
        let Some(value) = fields.get(key) else {
            return Ok(Vec::new());
        };
        let items: Option<Vec<String>> = value.get_ref().as_array().and_then(|items| {
            items
                .iter()
                .map(|item| {
                    item.as_str()
                        .filter(|s| !s.is_empty() && !s.contains('\0'))
                        .map(str::to_string)
                })
                .collect()
        });
        items.ok_or_else(|| error(value, key, "must be a list of non-empty strings"))
    };
    let number = |key: &str, min: i64| -> Result<Option<i64>, FieldFailure> {
        let Some(value) = fields.get(key) else {
            return Ok(None);
        };
        match value.get_ref().as_integer() {
            Some(n) if (min..=MAX_INDENT).contains(&n) => Ok(Some(n)),
            _ => Err(error(
                value,
                key,
                &format!("must be a number between {min} and {MAX_INDENT}"),
            )),
        }
    };
    let grammar = match text("grammar")? {
        Some(grammar) => match Grammar::from_name(&grammar) {
            Some(found) => Some(found),
            None => {
                let names: Vec<&str> = Grammar::ALL.iter().map(|g| g.name()).collect();
                let message = format!(
                    "unknown grammar `{grammar}` (expected one of {})",
                    names.join(", ")
                );
                let value = fields.get("grammar");
                let span = value.map_or(0..0, Spanned::span);
                return Err((span, format!("{path}.grammar"), message));
            }
        },
        None => None,
    };
    let block_comment = match fields.get("block_comment") {
        Some(value) => match list("block_comment")?.as_slice() {
            [start, end] => Some((start.clone(), end.clone())),
            _ => {
                let message = "must be two non-empty strings: start and end";
                return Err(error(value, "block_comment", message));
            }
        },
        None => None,
    };
    let injections = match fields.get("injections") {
        Some(value) => match value.get_ref() {
            toml::Value::Boolean(true) => Some(Injections::Any),
            toml::Value::Boolean(false) => Some(Injections::None),
            toml::Value::Array(_) => Some(Injections::Only(list("injections").map_err(|_| {
                error(
                    value,
                    "injections",
                    "must be true, false, or a list of language names",
                )
            })?)),
            _ => {
                let message = "must be true, false, or a list of language names";
                return Err(error(value, "injections", message));
            }
        },
        None => None,
    };
    let expandtab = match fields.get("expandtab") {
        Some(value) => match value.get_ref() {
            toml::Value::Boolean(b) => Some(*b),
            _ => return Err(error(value, "expandtab", "must be true or false")),
        },
        None => None,
    };
    let indentation = Indentation {
        shiftwidth: number("shiftwidth", 0)?,
        tabstop: number("tabstop", 1)?,
        softtabstop: number("softtabstop", -1)?,
        expandtab,
        textwidth: number("textwidth", 0)?,
    };
    let language_servers = match fields.get("language_servers") {
        Some(_) => Some(list("language_servers")?),
        None => None,
    };
    let format_on_save = match fields.get("format_on_save") {
        Some(value) => match value.get_ref() {
            toml::Value::Boolean(b) => Some(*b),
            _ => return Err(error(value, "format_on_save", "must be true or false")),
        },
        None => None,
    };
    Ok(LanguageConfig {
        name,
        grammar,
        file_names: list("file_names")?,
        patterns: list("patterns")?,
        extensions: list("extensions")?,
        shebangs: list("shebangs")?,
        line_comment: text("line_comment")?,
        block_comment,
        indentation,
        injections,
        language_servers,
        format_on_save,
    })
}

/// Reads `[syntax]`.
pub(super) fn parse_syntax(
    text: &str,
    invalid: Invalid<'_>,
    config: &mut PresentationConfig,
    errors: &mut Vec<ConfigError>,
) {
    let section = match toml::from_str::<SyntaxOnly>(text) {
        Ok(SyntaxOnly {
            syntax: Some(section),
        }) => section,
        Ok(SyntaxOnly { syntax: None }) => return,
        Err(e) => {
            let span = e.span().unwrap_or(0..0);
            errors.push(invalid(span, "syntax".into(), e.message().to_string()));
            return;
        }
    };
    let limits = &mut config.syntax;
    let mut check = |value: Option<Spanned<i64>>, key: &str, max: i64| {
        let value = value?;
        if (1..=max).contains(value.get_ref()) {
            Some(*value.get_ref())
        } else {
            errors.push(invalid(
                value.span(),
                format!("syntax.{key}"),
                format!("must be between 1 and {max}"),
            ));
            None
        }
    };
    if let Some(mib) = check(
        section.max_file_size_mib,
        "max_file_size_mib",
        MAX_SYNTAX_MIB,
    ) {
        limits.max_bytes = usize::try_from(mib)
            .unwrap_or(usize::MAX)
            .saturating_mul(usize::try_from(MIB).unwrap_or(usize::MAX));
    }
    if let Some(bytes) = check(section.max_line_length, "max_line_length", MAX_LINE_LENGTH) {
        limits.max_line_bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
    }
    if let Some(ms) = check(
        section.parse_timeout_ms,
        "parse_timeout_ms",
        MAX_PARSE_TIMEOUT_MS,
    ) {
        limits.parse_timeout = std::time::Duration::from_millis(ms.unsigned_abs());
    }
}

/// Reads `[theme]`: the theme's name and the groups it overrides.
pub(super) fn parse_theme(
    text: &str,
    invalid: Invalid<'_>,
    config: &mut PresentationConfig,
    errors: &mut Vec<ConfigError>,
) {
    let section = match toml::from_str::<ThemeOnly>(text) {
        Ok(ThemeOnly {
            theme: Some(section),
        }) => section,
        Ok(ThemeOnly { theme: None }) => return,
        Err(e) => {
            let span = e.span().unwrap_or(0..0);
            errors.push(invalid(span, "theme".into(), e.message().to_string()));
            return;
        }
    };
    if let Some(name) = section.name {
        if is_plain_name(name.get_ref()) {
            config.theme = Some(name.into_inner());
        } else {
            let message = "a theme name has only letters, digits, `_`, `-`, and `.`";
            errors.push(invalid(name.span(), "theme.name".into(), message.into()));
        }
    }
    let (specs, failures) = parse_style_table(&section.overrides);
    config.theme_overrides = specs;
    for (group, failure) in failures {
        let key = if failure.field.is_empty() {
            format!("theme.overrides.{group}")
        } else {
            format!("theme.overrides.{group}.{}", failure.field)
        };
        errors.push(invalid(failure.span, key, failure.message));
    }
}

/// Reads `[statusline]`: the components at the left and at the right.
pub(super) fn parse_status_line(
    text: &str,
    invalid: Invalid<'_>,
    config: &mut PresentationConfig,
    errors: &mut Vec<ConfigError>,
) {
    let section = match toml::from_str::<StatusLineOnly>(text) {
        Ok(StatusLineOnly {
            statusline: Some(section),
        }) => section,
        Ok(StatusLineOnly { statusline: None }) => return,
        Err(e) => {
            let span = e.span().unwrap_or(0..0);
            errors.push(invalid(span, "statusline".into(), e.message().to_string()));
            return;
        }
    };
    let sides = [
        (
            section.left,
            "statusline.left",
            &mut config.status_line.left,
        ),
        (
            section.right,
            "statusline.right",
            &mut config.status_line.right,
        ),
    ];
    for (list, key, side) in sides {
        let Some(list) = list else { continue };
        let mut components = Vec::new();
        let mut failed = false;
        for item in list.into_inner() {
            match StatusComponent::from_name(item.get_ref()) {
                Some(component) => components.push(component),
                None => {
                    let names: Vec<&str> = StatusComponent::ALL.iter().map(|c| c.name()).collect();
                    let message = format!(
                        "unknown component `{}` (expected one of {}); the default is used",
                        item.get_ref(),
                        names.join(", ")
                    );
                    errors.push(invalid(item.span(), key.into(), message));
                    failed = true;
                    break;
                }
            }
        }
        if !failed {
            *side = components;
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::config::parse;
    use crate::core::presentation::{StatusComponent, StatusLineLayout};
    use crate::core::syntax::{Grammar, Injections};
    use crate::core::theme::{Color, Style};

    #[test]
    fn languages_are_read_entry_by_entry() {
        let text = r#"
[languages.rust]
shiftwidth = 2
extensions = ["rs.in"]

[languages.mylang]
grammar = "python"
patterns = ["*.myl"]
block_comment = ["(*", "*)"]
injections = ["sh"]

[languages.broken]
grammar = "cobol"

[languages."bad/name"]
grammar = "c"
"#;
        let (config, errors) = parse(text, "c.toml");
        let languages = &config.presentation.languages;
        assert_eq!(languages.len(), 2, "{errors:?}");
        let rust = &languages[0];
        assert_eq!(rust.name, "rust");
        assert_eq!(rust.indentation.shiftwidth, Some(2));
        assert_eq!(rust.extensions, vec!["rs.in".to_string()]);
        let mine = &languages[1];
        assert_eq!(mine.grammar, Some(Grammar::Python));
        assert_eq!(mine.block_comment, Some(("(*".into(), "*)".into())));
        assert_eq!(mine.injections, Some(Injections::Only(vec!["sh".into()])));
        let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert_eq!(messages.len(), 2, "{messages:?}");
        assert!(
            messages[0].starts_with("c.toml:13:11: languages.broken.grammar: unknown grammar"),
            "{messages:?}"
        );
        assert!(
            messages[1].starts_with("c.toml:15:1: languages.bad/name:"),
            "{messages:?}"
        );
    }

    #[test]
    fn syntax_limits_theme_and_status_line_are_read() {
        let text = r##"
[syntax]
max_file_size_mib = 2
max_line_length = 0
parse_timeout_ms = 500

[theme]
name = "light"
overrides = { Comment = { fg = "#808080", italic = true }, Todo = { colour = 1 } }

[statusline]
left = ["file", "flags"]
right = ["clock"]
"##;
        let (config, errors) = parse(text, "c.toml");
        let p = &config.presentation;
        assert_eq!(p.syntax.max_bytes, 2 * 1024 * 1024);
        assert_eq!(p.syntax.max_line_bytes, 20_000);
        assert_eq!(
            p.syntax.parse_timeout,
            std::time::Duration::from_millis(500)
        );
        assert_eq!(p.theme.as_deref(), Some("light"));
        assert_eq!(p.theme_overrides.len(), 1);
        assert_eq!(
            p.theme_overrides[0].1.style,
            Style::fg(Color::Rgb(0x80, 0x80, 0x80)).with(crate::core::theme::Attributes::ITALIC)
        );
        assert_eq!(
            p.status_line.left,
            vec![StatusComponent::File, StatusComponent::Flags]
        );
        assert_eq!(
            p.status_line.right,
            StatusLineLayout::default().right,
            "the default stays"
        );
        let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert_eq!(messages.len(), 3, "{messages:?}");
        assert!(messages[0].contains("syntax.max_line_length: must be between 1"));
        assert!(messages[1].contains("theme.overrides.Todo.colour: unknown field"));
        assert!(messages[2].contains("statusline.right: unknown component `clock`"));
    }
}
