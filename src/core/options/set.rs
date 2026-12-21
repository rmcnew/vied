//! The arguments of `:set`, `:setlocal`, and `:setglobal` (`:help :set-args`).
//!
//! [`parse_set_argument`] reads one argument at a time, as Vim's `do_set()` does, so that a
//! command stops at the first bad argument after carrying out the ones before it.
//! [`apply_operation`] computes the value an argument with `=`, `+=`, `^=`, or `-=` gives.

use super::{OptionDef, OptionError, OptionId, OptionKind, OptionValue, Rule};

/// How a value is combined with the current one (`:help :set+=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetOperation {
    /// `=` or `:`: replace.
    Assign,
    /// `+=`: add to a number, append to a string, or add list items and flags.
    Add,
    /// `^=`: multiply a number, or prepend to a string or list.
    Prepend,
    /// `-=`: subtract from a number, or remove from a string or list.
    Remove,
}

/// What one `:set` argument asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetAction {
    /// `{option}?`, or a non-boolean option alone: show the value.
    Show,
    /// A boolean option alone: switch it on.
    On,
    /// `no{option}`: switch a boolean option off.
    Off,
    /// `inv{option}` or `{option}!`: toggle a boolean option.
    Toggle,
    /// `{option}&`, `{option}&vi`, `{option}&vim`: the default value.
    Default,
    /// `{option}<`: the global value for the local one (`:help :set<`).
    FromGlobal,
    /// `{option}={value}` and the like.
    Value {
        /// How the value combines with the current one.
        operation: SetOperation,
        /// The value, with backslash escapes removed.
        value: String,
    },
}

/// One parsed `:set` argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetArgument {
    /// `all`: show every option.
    All,
    /// `all&`: set every option to its default.
    AllDefault,
    /// An argument naming an option.
    Option {
        /// The option.
        id: OptionId,
        /// What to do with it.
        action: SetAction,
    },
}

/// An error in a `:set` argument, with Vim's message. Each carries the argument as typed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SetError {
    /// No option has this name.
    #[error("E518: Unknown option: {arg}")]
    Unknown {
        /// The argument.
        arg: String,
    },
    /// The argument does not fit the option's type.
    #[error("E474: Invalid argument: {arg}")]
    Invalid {
        /// The argument.
        arg: String,
    },
    /// A number option was given something other than a number.
    #[error("E521: Number required after =: {arg}")]
    NumberRequired {
        /// The argument.
        arg: String,
    },
    /// A number option was given a number below its minimum of 1.
    #[error("E487: Argument must be positive: {arg}")]
    NotPositive {
        /// The argument.
        arg: String,
    },
    /// Something follows the argument.
    #[error("E488: Trailing characters: {arg}")]
    Trailing {
        /// The argument.
        arg: String,
    },
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// Parses the first argument of `text` (blanks before it are skipped) and returns it with
/// the argument as typed and the rest of the text. Returns `None` when no argument is left.
///
/// # Errors
///
/// Returns a [`SetError`] for an unknown option, an argument that does not fit the option's
/// type, or characters after the argument.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::options::OptionId;
/// use vied::core::options::set::{SetAction, SetArgument, SetOperation, parse_set_argument};
///
/// let Some((argument, typed, rest)) = parse_set_argument("ts=4 nonu")? else {
///     return Err("an argument".into());
/// };
/// assert_eq!(typed, "ts=4");
/// assert_eq!(rest, " nonu");
/// assert_eq!(
///     argument,
///     SetArgument::Option {
///         id: OptionId::TabStop,
///         action: SetAction::Value { operation: SetOperation::Assign, value: "4".into() },
///     }
/// );
/// # Ok(())
/// # }
/// ```
pub fn parse_set_argument(text: &str) -> Result<Option<(SetArgument, &str, &str)>, SetError> {
    let text = text.trim_start_matches(is_blank);
    if text.is_empty() {
        return Ok(None);
    }
    let end = argument_end(text);
    let (typed, rest) = text.split_at(end);
    let arg = || typed.to_string();
    if let Some(after) = typed.strip_prefix("all") {
        match after {
            "" => return Ok(Some((SetArgument::All, typed, rest))),
            "&" => return Ok(Some((SetArgument::AllDefault, typed, rest))),
            _ => {}
        }
    }
    let name_len = typed
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(typed.len());
    let (name, mut after) = typed.split_at(name_len);
    let (id, prefix) = match OptionId::from_name(name) {
        Some(id) => (id, None),
        None => {
            let found = ["no", "inv"].into_iter().find_map(|p| {
                let id = OptionId::from_name(name.strip_prefix(p)?)?;
                Some((id, p))
            });
            match found {
                Some((id, p)) => (id, Some(p)),
                None => return Err(SetError::Unknown { arg: arg() }),
            }
        }
    };
    let def = id.def();
    let boolean = def.kind() == OptionKind::Bool;
    if prefix.is_some() && !boolean {
        return Err(SetError::Invalid { arg: arg() });
    }
    // Vim allows blanks between the name and what follows (`:set ai  ?`).
    after = after.trim_start_matches(is_blank);
    let action = if let Some(prefix) = prefix {
        if !after.is_empty() {
            return Err(SetError::Trailing { arg: arg() });
        }
        if prefix == "no" {
            SetAction::Off
        } else {
            SetAction::Toggle
        }
    } else if after.is_empty() {
        if boolean {
            SetAction::On
        } else {
            SetAction::Show
        }
    } else if let Some(value) = after.strip_prefix(['=', ':']) {
        value_action(def, SetOperation::Assign, value, typed)?
    } else if let Some(value) = after.strip_prefix("+=") {
        value_action(def, SetOperation::Add, value, typed)?
    } else if let Some(value) = after.strip_prefix("^=") {
        value_action(def, SetOperation::Prepend, value, typed)?
    } else if let Some(value) = after.strip_prefix("-=") {
        value_action(def, SetOperation::Remove, value, typed)?
    } else {
        match after {
            "?" => SetAction::Show,
            "!" if boolean => SetAction::Toggle,
            "&" | "&vi" | "&vim" => SetAction::Default,
            "<" => SetAction::FromGlobal,
            _ => return Err(SetError::Trailing { arg: arg() }),
        }
    };
    Ok(Some((SetArgument::Option { id, action }, typed, rest)))
}

/// The end of the argument at the start of `text`: the first blank not escaped with a
/// backslash. Blanks between an option name and `=`, `?`, `!`, `&`, or `<` belong to it.
fn argument_end(text: &str) -> usize {
    let name_end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(text.len());
    let after_name = text.get(name_end..).unwrap_or("");
    let blanks = after_name.len() - after_name.trim_start_matches(is_blank).len();
    let next = after_name.get(blanks..).unwrap_or("");
    let mut start = name_end;
    if blanks > 0 && next.starts_with(['=', ':', '?', '!', '&', '<', '+', '^', '-']) {
        start += blanks;
    }
    let mut chars = text
        .get(start..)
        .unwrap_or("")
        .char_indices()
        .map(|(i, c)| (i + start, c));
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            c if is_blank(c) => return i,
            _ => {}
        }
    }
    text.len()
}

fn value_action(
    def: &OptionDef,
    operation: SetOperation,
    value: &str,
    typed: &str,
) -> Result<SetAction, SetError> {
    if def.kind() == OptionKind::Bool {
        return Err(SetError::Invalid {
            arg: typed.to_string(),
        });
    }
    Ok(SetAction::Value {
        operation,
        value: unescape(value),
    })
}

/// Removes the backslashes that escape blanks and backslashes (`:help option-backslash`).
fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(&next) = chars.peek()
            && (is_blank(next) || next == '\\')
        {
            out.push(next);
            chars.next();
            continue;
        }
        out.push(c);
    }
    out
}

/// Parses a number as Vim's `:set` does: decimal, hexadecimal after `0x`, or octal after a
/// leading `0`, with an optional `-`.
fn parse_number(text: &str) -> Option<i64> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let value = if let Some(hex) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        i64::from_str_radix(hex, 16).ok()?
    } else if digits.len() > 1
        && let Some(octal) = digits.strip_prefix('0')
    {
        i64::from_str_radix(octal, 8).ok()?
    } else {
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok()?
    };
    Some(if negative { -value } else { value })
}

/// Computes the value that `operation` with `value` gives an option whose value is
/// `current`, and validates it.
///
/// # Errors
///
/// Returns a [`SetError`] naming `typed` if a number option is not given a number, or the
/// result is not allowed.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::core::options::{OptionId, OptionValue};
/// use vied::core::options::set::{SetOperation, apply_operation};
///
/// let current = OptionValue::StringList(vec!["indent".into(), "start".into()]);
/// let value = apply_operation(OptionId::Backspace, &current, SetOperation::Add, "eol", "bs+=eol")?;
/// assert_eq!(value.to_string(), "indent,start,eol");
/// # Ok(())
/// # }
/// ```
pub fn apply_operation(
    id: OptionId,
    current: &OptionValue,
    operation: SetOperation,
    value: &str,
    typed: &str,
) -> Result<OptionValue, SetError> {
    let def = id.def();
    let arg = || typed.to_string();
    let new = match current {
        OptionValue::Bool(_) => return Err(SetError::Invalid { arg: arg() }),
        OptionValue::Number(old) => {
            let n = parse_number(value).ok_or_else(|| SetError::NumberRequired { arg: arg() })?;
            OptionValue::Number(match operation {
                SetOperation::Assign => n,
                SetOperation::Add => old.saturating_add(n),
                SetOperation::Prepend => old.saturating_mul(n),
                SetOperation::Remove => old.saturating_sub(n),
            })
        }
        OptionValue::String(old) => OptionValue::String(match operation {
            SetOperation::Assign => value.to_string(),
            SetOperation::Add => format!("{old}{value}"),
            SetOperation::Prepend => format!("{value}{old}"),
            SetOperation::Remove => old.replacen(value, "", 1),
        }),
        OptionValue::StringList(old) => {
            let items = super::split_list(value);
            OptionValue::StringList(match operation {
                SetOperation::Assign => items,
                SetOperation::Add => {
                    let mut list = old.clone();
                    list.extend(items.into_iter().filter(|i| !old.contains(i)));
                    list
                }
                SetOperation::Prepend => {
                    let mut list: Vec<String> =
                        items.into_iter().filter(|i| !old.contains(i)).collect();
                    list.extend(old.iter().cloned());
                    list
                }
                SetOperation::Remove => {
                    old.iter().filter(|i| !items.contains(i)).cloned().collect()
                }
            })
        }
        OptionValue::FlagList(old) => OptionValue::FlagList(match operation {
            SetOperation::Assign => value.to_string(),
            SetOperation::Add => {
                let mut flags = old.clone();
                flags.extend(value.chars().filter(|c| !old.contains(*c)));
                flags
            }
            SetOperation::Prepend => {
                let mut flags: String = value.chars().filter(|c| !old.contains(*c)).collect();
                flags.push_str(old);
                flags
            }
            SetOperation::Remove => old.chars().filter(|c| !value.contains(*c)).collect(),
        }),
    };
    def.check(&new)
        .map_err(|error| match (error, def.rule, &new) {
            (OptionError::Invalid { .. }, Rule::Range(low, _), OptionValue::Number(n))
                if low >= 1 && *n < low =>
            {
                SetError::NotPositive { arg: arg() }
            }
            _ => SetError::Invalid { arg: arg() },
        })?;
    Ok(new)
}

/// Shows an option's value as `:set {option}?` does: `  tabstop=8`, `  number`, or
/// `nonumber`.
#[must_use]
pub fn show_value(id: OptionId, value: &OptionValue) -> String {
    let name = id.def().name();
    match value {
        OptionValue::Bool(true) => format!("  {name}"),
        OptionValue::Bool(false) => format!("no{name}"),
        other => format!("  {name}={other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<SetArgument, SetError> {
        parse_set_argument(text).map(|parsed| {
            parsed
                .map(|(argument, _, _)| argument)
                .unwrap_or(SetArgument::All)
        })
    }

    fn option(id: OptionId, action: SetAction) -> SetArgument {
        SetArgument::Option { id, action }
    }

    fn value(operation: SetOperation, value: &str) -> SetAction {
        SetAction::Value {
            operation,
            value: value.to_string(),
        }
    }

    #[test]
    fn every_form_of_argument_parses() {
        use OptionId::{Backspace, Number, TabStop};
        assert_eq!(parse("nu"), Ok(option(Number, SetAction::On)));
        assert_eq!(parse("nonu"), Ok(option(Number, SetAction::Off)));
        assert_eq!(parse("invnu"), Ok(option(Number, SetAction::Toggle)));
        assert_eq!(parse("nu!"), Ok(option(Number, SetAction::Toggle)));
        assert_eq!(parse("nu?"), Ok(option(Number, SetAction::Show)));
        assert_eq!(parse("ts"), Ok(option(TabStop, SetAction::Show)));
        assert_eq!(parse("ts&"), Ok(option(TabStop, SetAction::Default)));
        assert_eq!(parse("ts&vim"), Ok(option(TabStop, SetAction::Default)));
        assert_eq!(parse("ts<"), Ok(option(TabStop, SetAction::FromGlobal)));
        assert_eq!(
            parse("ts=4"),
            Ok(option(TabStop, value(SetOperation::Assign, "4")))
        );
        assert_eq!(
            parse("ts:4"),
            Ok(option(TabStop, value(SetOperation::Assign, "4")))
        );
        assert_eq!(
            parse("ts =4"),
            Ok(option(TabStop, value(SetOperation::Assign, "4")))
        );
        assert_eq!(
            parse("bs+=eol"),
            Ok(option(Backspace, value(SetOperation::Add, "eol")))
        );
        assert_eq!(
            parse("bs^=x"),
            Ok(option(Backspace, value(SetOperation::Prepend, "x")))
        );
        assert_eq!(
            parse("bs-=x"),
            Ok(option(Backspace, value(SetOperation::Remove, "x")))
        );
        assert_eq!(parse("all"), Ok(SetArgument::All));
        assert_eq!(parse("all&"), Ok(SetArgument::AllDefault));
    }

    #[test]
    fn errors_use_vims_messages() {
        let message = |text: &str| parse(text).map_err(|e| e.to_string()).err();
        assert_eq!(message("foo").as_deref(), Some("E518: Unknown option: foo"));
        assert_eq!(
            message("nots").as_deref(),
            Some("E474: Invalid argument: nots")
        );
        assert_eq!(
            message("invts").as_deref(),
            Some("E474: Invalid argument: invts")
        );
        assert_eq!(
            message("nu=3").as_deref(),
            Some("E474: Invalid argument: nu=3")
        );
        assert_eq!(
            message("ts!").as_deref(),
            Some("E488: Trailing characters: ts!")
        );
        assert_eq!(
            message("nonu?").as_deref(),
            Some("E488: Trailing characters: nonu?")
        );
    }

    #[test]
    fn arguments_end_at_unescaped_blanks() -> Result<(), SetError> {
        let Some((argument, typed, rest)) = parse_set_argument(r"lcs=tab:>\ ,eol:$ ts=4")? else {
            panic!("an argument");
        };
        assert_eq!(typed, r"lcs=tab:>\ ,eol:$");
        assert_eq!(rest, " ts=4");
        assert_eq!(
            argument,
            option(
                OptionId::ListChars,
                value(SetOperation::Assign, "tab:> ,eol:$")
            )
        );
        assert_eq!(unescape(r"a\\b\x"), r"a\b\x");
        Ok(())
    }

    #[test]
    fn numbers_follow_vim() {
        assert_eq!(parse_number("0x10"), Some(16));
        assert_eq!(parse_number("010"), Some(8));
        assert_eq!(parse_number("-1"), Some(-1));
        assert_eq!(parse_number("0"), Some(0));
        assert_eq!(parse_number("4x"), None);
        assert_eq!(parse_number(""), None);
    }

    #[test]
    fn operations_combine_values_as_vim_does() -> Result<(), SetError> {
        let sw = OptionValue::Number(8);
        let add = apply_operation(OptionId::ShiftWidth, &sw, SetOperation::Add, "3", "")?;
        let mul = apply_operation(OptionId::ShiftWidth, &add, SetOperation::Prepend, "2", "")?;
        let sub = apply_operation(OptionId::ShiftWidth, &mul, SetOperation::Remove, "1", "")?;
        assert_eq!(sub, OptionValue::Number(21));
        let bs = OptionValue::StringList(vec!["indent".into(), "eol".into(), "start".into()]);
        let removed = apply_operation(OptionId::Backspace, &bs, SetOperation::Remove, "eol", "")?;
        assert_eq!(removed.to_string(), "indent,start");
        let again = apply_operation(OptionId::Backspace, &bs, SetOperation::Add, "eol", "")?;
        assert_eq!(again.to_string(), "indent,eol,start");
        let front = apply_operation(
            OptionId::Backspace,
            &bs,
            SetOperation::Prepend,
            "nostop",
            "",
        )?;
        assert_eq!(front.to_string(), "nostop,indent,eol,start");
        let mouse = OptionValue::FlagList("nv".into());
        let more = apply_operation(OptionId::Mouse, &mouse, SetOperation::Add, "vi", "")?;
        assert_eq!(more.to_string(), "nvi");
        let less = apply_operation(OptionId::Mouse, &more, SetOperation::Remove, "v", "")?;
        assert_eq!(less.to_string(), "ni");
        Ok(())
    }

    #[test]
    fn values_out_of_range_use_vims_messages() {
        let ts = OptionValue::Number(8);
        let error = |v: &str| {
            apply_operation(
                OptionId::TabStop,
                &ts,
                SetOperation::Assign,
                v,
                &format!("ts={v}"),
            )
            .map_err(|e| e.to_string())
            .err()
        };
        assert_eq!(
            error("0").as_deref(),
            Some("E487: Argument must be positive: ts=0")
        );
        assert_eq!(
            error("abc").as_deref(),
            Some("E521: Number required after =: ts=abc")
        );
        assert_eq!(
            error("").as_deref(),
            Some("E521: Number required after =: ts=")
        );
    }

    #[test]
    fn values_are_shown_as_vim_shows_them() {
        assert_eq!(
            show_value(OptionId::TabStop, &OptionValue::Number(8)),
            "  tabstop=8"
        );
        assert_eq!(
            show_value(OptionId::Number, &OptionValue::Bool(false)),
            "nonumber"
        );
        assert_eq!(
            show_value(OptionId::Number, &OptionValue::Bool(true)),
            "  number"
        );
    }
}
