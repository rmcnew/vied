//! Parsing theme files and style tables (design §8.4, plan M3.4).

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use serde::Deserialize;
use toml::Spanned;

use super::color::{self, Color};
use super::{Attributes, Style, StyleSpec, ThemeError};

/// The fields of one style, with their positions in the source.
pub type StyleFields = BTreeMap<String, Spanned<toml::Value>>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeFile {
    #[serde(default)]
    palette: BTreeMap<String, Spanned<toml::Value>>,
    #[serde(default)]
    groups: BTreeMap<String, Spanned<StyleFields>>,
}

/// A field of a style table that is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    /// The field, or empty for the table itself.
    pub field: String,
    /// Where it is in the source.
    pub span: Range<usize>,
    /// What is wrong.
    pub message: String,
}

/// Converts a byte offset to a one-based line and column (in characters).
fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let before = text.get(..offset).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, column)
}

/// Parses a theme file into styles by group name, in file order.
pub(super) fn parse_theme(
    source: &str,
    file: &str,
) -> Result<Vec<(String, StyleSpec)>, ThemeError> {
    let invalid = |span: Range<usize>, key: String, message: String| {
        let (line, column) = line_col(source, span.start);
        ThemeError::Invalid {
            file: file.to_string(),
            line,
            column,
            key,
            message,
        }
    };
    let parsed: ThemeFile = toml::from_str(source).map_err(|e| {
        invalid(
            e.span().unwrap_or(0..0),
            "theme".to_string(),
            e.message().to_string(),
        )
    })?;
    let mut palette = HashMap::new();
    for (name, value) in &parsed.palette {
        let color = value_color(value.get_ref(), &HashMap::new()).ok_or_else(|| {
            invalid(
                value.span(),
                format!("palette.{name}"),
                color_message(value.get_ref()),
            )
        })?;
        palette.insert(name.clone(), color);
    }
    let mut groups: Vec<(&String, &Spanned<StyleFields>)> = parsed.groups.iter().collect();
    groups.sort_by_key(|(_, fields)| fields.span().start);
    let mut specs = Vec::with_capacity(groups.len());
    for (name, fields) in groups {
        let spec = style_from_fields(fields.get_ref(), &palette).map_err(|e| {
            let key = if e.field.is_empty() {
                format!("groups.{name}")
            } else {
                format!("groups.{name}.{}", e.field)
            };
            invalid(e.span, key, e.message)
        })?;
        specs.push((name.clone(), spec));
    }
    Ok(specs)
}

fn color_message(value: &toml::Value) -> String {
    match value {
        toml::Value::String(s) => format!("invalid color `{s}`"),
        other => format!("invalid color `{other}`"),
    }
}

/// A color: a palette name, `#rrggbb`, a number from 0 to 255, or a Vim color name.
fn value_color(value: &toml::Value, palette: &HashMap<String, Color>) -> Option<Color> {
    match value {
        toml::Value::String(s) => palette
            .get(s)
            .copied()
            .or_else(|| color::hex(s))
            .or_else(|| color::named(s)),
        toml::Value::Integer(n) => u8::try_from(*n).ok().map(Color::Indexed),
        _ => None,
    }
}

/// Builds a style from the fields of a style table (`{ fg = "...", bold = true }`), with
/// colors named in `palette`.
///
/// # Errors
///
/// Returns the first field that is unknown, or whose value is invalid.
pub fn style_from_fields(
    fields: &StyleFields,
    palette: &HashMap<String, Color>,
) -> Result<StyleSpec, FieldError> {
    let mut spec = StyleSpec::default();
    for (field, value) in fields {
        let error = |message: String| FieldError {
            field: field.clone(),
            span: value.span(),
            message,
        };
        let flag = |attribute: Attributes, spec: &mut StyleSpec| match value.get_ref() {
            toml::Value::Boolean(true) => {
                spec.style = spec.style.with(attribute);
                Ok(())
            }
            toml::Value::Boolean(false) => Ok(()),
            _ => Err(error("must be true or false".to_string())),
        };
        match field.as_str() {
            "fg" | "bg" => {
                let color = value_color(value.get_ref(), palette)
                    .ok_or_else(|| error(color_message(value.get_ref())))?;
                if field == "fg" {
                    spec.style.fg = Some(color);
                } else {
                    spec.style.bg = Some(color);
                }
            }
            "bold" => flag(Attributes::BOLD, &mut spec)?,
            "italic" => flag(Attributes::ITALIC, &mut spec)?,
            "underline" | "undercurl" => flag(Attributes::UNDERLINE, &mut spec)?,
            "strikethrough" => flag(Attributes::STRIKETHROUGH, &mut spec)?,
            "reverse" => flag(Attributes::REVERSE, &mut spec)?,
            "dim" => flag(Attributes::DIM, &mut spec)?,
            "link" => match value.get_ref() {
                toml::Value::String(target) if !target.is_empty() => {
                    spec.link = Some(target.clone());
                }
                _ => return Err(error("must be the name of a group".to_string())),
            },
            other => {
                return Err(error(format!(
                    "unknown field `{other}`, expected one of fg, bg, bold, italic, underline, \
                     undercurl, strikethrough, reverse, dim, link"
                )));
            }
        }
    }
    if spec.link.is_some() && spec.style != Style::PLAIN {
        let span = fields.get("link").map_or(0..0, Spanned::span);
        return Err(FieldError {
            field: "link".to_string(),
            span,
            message: "a link cannot have colors or attributes of its own".to_string(),
        });
    }
    Ok(spec)
}

/// Styles by group name, in order.
pub type NamedStyles = Vec<(String, StyleSpec)>;

/// Parses a table of styles by group name, such as `[theme.overrides]`, from configuration
/// text: the styles that are valid, and the errors of the others with their groups' names.
pub fn parse_style_table(
    table: &BTreeMap<String, Spanned<StyleFields>>,
) -> (NamedStyles, Vec<(String, FieldError)>) {
    let mut specs = Vec::new();
    let mut errors = Vec::new();
    let mut entries: Vec<_> = table.iter().collect();
    entries.sort_by_key(|(_, fields)| fields.span().start);
    for (group, fields) in entries {
        match style_from_fields(fields.get_ref(), &HashMap::new()) {
            Ok(spec) => specs.push((group.clone(), spec)),
            Err(error) => errors.push((group.clone(), error)),
        }
    }
    (specs, errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::theme::{ColorDepth, Theme};

    fn error(source: &str) -> String {
        Theme::parse("t", source, "t.toml", ColorDepth::TrueColor)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    }

    /// Errors carry the file, line, column, and key path (plan M3.4).
    #[test]
    fn errors_are_reported_with_their_positions() {
        let cases = [
            (
                "[groups]\nComment = { fg = \"#zz0000\" }\n",
                "t.toml:2:18: groups.Comment.fg: invalid color `#zz0000`",
            ),
            (
                "[groups]\nComment = { fg = 300 }\n",
                "t.toml:2:18: groups.Comment.fg: invalid color `300`",
            ),
            (
                "[groups]\n\nString = { colour = \"red\" }\n",
                "t.toml:3:21: groups.String.colour: unknown field `colour`, expected one of fg, \
                 bg, bold, italic, underline, undercurl, strikethrough, reverse, dim, link",
            ),
            (
                "[groups]\nTodo = { bold = 1 }\n",
                "t.toml:2:17: groups.Todo.bold: must be true or false",
            ),
            (
                "[groups]\nTodo = { link = \"Comment\", bold = true }\n",
                "t.toml:2:17: groups.Todo.link: a link cannot have colors or attributes of its own",
            ),
            (
                "[palette]\nbg = \"dark\"\n",
                "t.toml:2:6: palette.bg: invalid color `dark`",
            ),
            (
                "[colors]\n",
                "t.toml:1:2: theme: unknown field `colors`, expected `palette` or `groups`",
            ),
            (
                "[groups\n",
                "t.toml:1:8: theme: unclosed table, expected `]`",
            ),
            (
                "[groups]\nComment = 3\n",
                "t.toml:2:11: theme: invalid type: integer `3`, expected a map",
            ),
        ];
        let wrong: Vec<(String, &str)> = cases
            .iter()
            .map(|(source, expected)| (error(source), *expected))
            .filter(|(got, expected)| got != expected)
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn palette_names_and_every_field() {
        let source = "[palette]\naccent = \"#102030\"\n[groups]\n\
                      Title = { fg = \"accent\", bg = \"DarkBlue\", bold = true, italic = true, \
                      underline = true, strikethrough = true, reverse = true, dim = true }\n\
                      Todo = { undercurl = true, bold = false }\n";
        let theme = Theme::parse("t", source, "t.toml", ColorDepth::TrueColor).expect("parses");
        let title = theme.lookup_group("title");
        assert_eq!(title.fg, Some(Color::Rgb(0x10, 0x20, 0x30)));
        assert_eq!(title.bg, Some(Color::Indexed(4)));
        assert_eq!(
            title.to_string(),
            "fg=#102030 bg=4 bold italic underline strikethrough reverse dim"
        );
        assert_eq!(theme.lookup_group("todo").to_string(), "underline");
    }
}
