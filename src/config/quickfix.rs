//! The configuration of `:grep` and `:make` (design §15, §17.2, plan M4.2): the `[grep]` and
//! `[make]` sections, with the program each runs, the error formats that read its output,
//! formats of the user's own, and the most output each keeps.

use serde::Deserialize;
use toml::Spanned;

use super::ConfigError;
use super::presentation::Invalid;
use crate::core::options::{OptionId, OptionValue};
use crate::core::quickfix::format::{ErrorFormat, QuickfixConfig, resolve};
use crate::files::MIB;

/// The largest `output_limit_mib` of `[grep]` and `[make]`.
const MAX_OUTPUT_MIB: i64 = 64 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CustomFormat {
    name: Spanned<String>,
    pattern: Spanned<String>,
    continuation: Option<Spanned<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobSection {
    program: Option<Spanned<String>>,
    error_formats: Option<Spanned<Vec<String>>>,
    #[serde(default)]
    custom_formats: Vec<CustomFormat>,
    output_limit_mib: Option<Spanned<i64>>,
}

#[derive(Debug, Deserialize)]
struct GrepOnly {
    #[serde(default)]
    grep: Option<JobSection>,
}

#[derive(Debug, Deserialize)]
struct MakeOnly {
    #[serde(default)]
    make: Option<JobSection>,
}

/// What the `[grep]` and `[make]` sections set.
#[derive(Debug, Default)]
pub(super) struct JobSettings {
    /// The formats and limits.
    pub(super) quickfix: QuickfixConfig,
    /// The options `program` sets: 'grepprg' and 'makeprg'.
    pub(super) options: Vec<(OptionId, OptionValue)>,
}

/// Reads `[grep]` and `[make]`. The custom formats of both sections can be named in either
/// section's `error_formats`; where both sections define a name, each section's own format
/// is the one it uses. An invalid format, or a list that names an unknown one, is reported,
/// and that section keeps its default formats.
pub(super) fn parse_jobs(
    text: &str,
    invalid: Invalid<'_>,
    errors: &mut Vec<ConfigError>,
) -> JobSettings {
    let mut settings = JobSettings::default();
    let mut section = |key: &str, parsed: Result<Option<JobSection>, toml::de::Error>| {
        parsed.unwrap_or_else(|e| {
            let span = e.span().unwrap_or(0..0);
            errors.push(invalid(span, key.into(), e.message().to_string()));
            None
        })
    };
    let grep = section("grep", toml::from_str::<GrepOnly>(text).map(|s| s.grep));
    let make = section("make", toml::from_str::<MakeOnly>(text).map(|s| s.make));
    let named = [("grep", &grep), ("make", &make)];
    let mut custom: [Vec<ErrorFormat>; 2] = Default::default();
    for ((key, section), custom) in named.into_iter().zip(&mut custom) {
        let Some(section) = section else { continue };
        for format in &section.custom_formats {
            let compiled = ErrorFormat::new(
                format.name.get_ref(),
                format.pattern.get_ref(),
                format.continuation.as_ref().map(|c| c.get_ref().as_str()),
            );
            match compiled {
                Ok(compiled) => custom.push(compiled),
                Err(error) => errors.push(invalid(
                    format.pattern.span(),
                    format!("{key}.custom_formats"),
                    error.to_string(),
                )),
            }
        }
    }
    for (own, (key, section)) in named.into_iter().enumerate() {
        let Some(section) = section else { continue };
        if let Some(program) = &section.program {
            let id = if key == "grep" {
                OptionId::GrepPrg
            } else {
                OptionId::MakePrg
            };
            settings
                .options
                .push((id, OptionValue::String(program.get_ref().clone())));
        }
        if let Some(names) = &section.error_formats {
            // The section's own formats are found first.
            let [grep_custom, make_custom] = &custom;
            let ordered: Vec<ErrorFormat> = if own == 0 {
                grep_custom.iter().chain(make_custom).cloned().collect()
            } else {
                make_custom.iter().chain(grep_custom).cloned().collect()
            };
            match resolve(names.get_ref(), &ordered) {
                Ok(formats) if key == "grep" => settings.quickfix.grep_formats = formats,
                Ok(formats) => settings.quickfix.make_formats = formats,
                Err(error) => errors.push(invalid(
                    names.span(),
                    format!("{key}.error_formats"),
                    error.to_string(),
                )),
            }
        }
        if let Some(mib) = &section.output_limit_mib {
            match usize::try_from(*mib.get_ref()) {
                Ok(value) if (1..=MAX_OUTPUT_MIB).contains(mib.get_ref()) => {
                    let bytes = value.saturating_mul(usize::try_from(MIB).unwrap_or(usize::MAX));
                    if key == "grep" {
                        settings.quickfix.grep_limit = bytes;
                    } else {
                        settings.quickfix.make_limit = bytes;
                    }
                }
                _ => errors.push(invalid(
                    mib.span(),
                    format!("{key}.output_limit_mib"),
                    format!("must be between 1 and {MAX_OUTPUT_MIB}"),
                )),
            }
        }
    }
    settings
}
