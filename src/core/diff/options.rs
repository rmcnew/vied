//! The items of the 'diffopt' option (`:help 'diffopt'`, design §13).

use std::fmt;

/// The items 'diffopt' accepts, by their key (the part before a `:`).
pub const ITEMS: &[&str] = &[
    "filler",
    "context",
    "iblank",
    "icase",
    "iwhite",
    "iwhiteall",
    "iwhiteeol",
    "horizontal",
    "vertical",
    "closeoff",
    "hiddenoff",
    "followwrap",
    "internal",
    "indent-heuristic",
    "algorithm",
    "inline",
];

/// Vim's default number of context lines kept around a change (`:help 'diffopt'`).
pub const DEFAULT_CONTEXT: usize = 6;

/// The most context lines `context:{n}` takes; more would never collapse anything.
const MAX_CONTEXT: usize = 1_000_000;

/// The line diff algorithm (`algorithm:{name}` in 'diffopt').
///
/// guru's default is the histogram algorithm, where Vim's is Myers (design D22).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Algorithm {
    /// A variant of patience diff that finds the least common lines first; it usually gives
    /// the diff a reader expects.
    #[default]
    Histogram,
    /// Myers' algorithm, with the heuristics of GNU diff and Git; Vim's default.
    Myers,
}

impl fmt::Display for Algorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Histogram => "histogram",
            Self::Myers => "myers",
        })
    }
}

/// How changes within a changed line are shown (`inline:{kind}` in 'diffopt').
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Inline {
    /// No `DiffText` highlighting: the whole line has `DiffChange`.
    None,
    /// One `DiffText` span, from the first character that differs to the last (Vim's
    /// classic display).
    Simple,
    /// `DiffText` on each run of characters a character diff finds changed.
    #[default]
    Char,
}

/// 'diffopt', parsed.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::diff::{Algorithm, DiffOptions};
///
/// let items = ["filler".to_string(), "context:3".to_string(), "algorithm:myers".to_string()];
/// let options = DiffOptions::parse(&items)?;
/// assert!(options.filler);
/// assert_eq!(options.context, 3);
/// assert_eq!(options.algorithm, Algorithm::Myers);
/// assert!(DiffOptions::parse(&["algorithm:patience".to_string()]).is_err());
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiffOptions {
    /// Show filler lines where a buffer has fewer lines than another (`filler`).
    pub filler: bool,
    /// Unchanged lines kept around a change; more are collapsed (`context:{n}`).
    pub context: usize,
    /// Ignore changes in which every line is blank (`iblank`).
    pub ignore_blank: bool,
    /// Ignore changes in case (`icase`).
    pub ignore_case: bool,
    /// Ignore changes in the amount of white space, and white space at line ends (`iwhite`).
    pub ignore_white: bool,
    /// Ignore all white space (`iwhiteall`).
    pub ignore_white_all: bool,
    /// Ignore white space at the end of lines (`iwhiteeol`).
    pub ignore_white_eol: bool,
    /// `:diffsplit` and `:Git diff` split vertically (`vertical`; `horizontal` clears it).
    pub vertical: bool,
    /// Closing the last window but one in diff mode ends diff mode in it (`closeoff`).
    pub close_off: bool,
    /// A buffer that becomes hidden leaves diff mode (`hiddenoff`).
    pub hidden_off: bool,
    /// Diff mode leaves 'wrap' as it is (`followwrap`).
    pub follow_wrap: bool,
    /// Slide changes to where the indentation suggests they belong (`indent-heuristic`).
    pub indent_heuristic: bool,
    /// The line diff algorithm.
    pub algorithm: Algorithm,
    /// How changes within lines are shown.
    pub inline: Inline,
}

impl Default for DiffOptions {
    /// The options of the default 'diffopt': `internal,filler,closeoff,algorithm:histogram`.
    fn default() -> Self {
        Self {
            filler: true,
            context: DEFAULT_CONTEXT,
            ignore_blank: false,
            ignore_case: false,
            ignore_white: false,
            ignore_white_all: false,
            ignore_white_eol: false,
            vertical: false,
            close_off: true,
            hidden_off: false,
            follow_wrap: false,
            indent_heuristic: false,
            algorithm: Algorithm::Histogram,
            inline: Inline::Char,
        }
    }
}

/// An item of 'diffopt' that guru does not accept.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid 'diffopt' item `{item}`: {reason}")]
pub struct DiffOptError {
    /// The item as written.
    pub item: String,
    /// Why it is refused.
    pub reason: DiffOptReason,
}

/// Why a 'diffopt' item is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DiffOptReason {
    /// The item is not one 'diffopt' has.
    #[error("unknown item")]
    Unknown,
    /// `context:` needs a number.
    #[error("context takes a number")]
    Context,
    /// `algorithm:` names an algorithm guru does not have.
    #[error("the algorithm is myers or histogram")]
    Algorithm,
    /// `inline:` names a kind guru does not have.
    #[error("inline is none, simple, or char")]
    Inline,
    /// The item takes no value.
    #[error("the item takes no value")]
    Value,
}

impl DiffOptions {
    /// Reads the items of 'diffopt'; an item later in the list overrides an earlier one, as
    /// in Vim.
    ///
    /// # Errors
    ///
    /// Returns [`DiffOptError`] for an unknown item or a bad value.
    pub fn parse<S: AsRef<str>>(items: &[S]) -> Result<Self, DiffOptError> {
        // Every item not given is off, except the context, which keeps its default; Vim's
        // diffopt_changed() starts the same way.
        let mut options = Self {
            filler: false,
            close_off: false,
            ..Self::default()
        };
        for item in items {
            let item = item.as_ref();
            let error = |reason| DiffOptError {
                item: item.to_string(),
                reason,
            };
            let (key, value) = match item.split_once(':') {
                Some((key, value)) => (key, Some(value)),
                None => (item, None),
            };
            match (key, value) {
                ("context", Some(value)) => {
                    options.context = value
                        .parse::<usize>()
                        .ok()
                        .filter(|n| *n <= MAX_CONTEXT)
                        .ok_or_else(|| error(DiffOptReason::Context))?;
                }
                ("context", None) => return Err(error(DiffOptReason::Context)),
                ("algorithm", Some("histogram")) => options.algorithm = Algorithm::Histogram,
                ("algorithm", Some("myers")) => options.algorithm = Algorithm::Myers,
                ("algorithm", _) => return Err(error(DiffOptReason::Algorithm)),
                ("inline", Some("none")) => options.inline = Inline::None,
                ("inline", Some("simple")) => options.inline = Inline::Simple,
                ("inline", Some("char")) => options.inline = Inline::Char,
                ("inline", _) => return Err(error(DiffOptReason::Inline)),
                (_, Some(_)) if ITEMS.contains(&key) => return Err(error(DiffOptReason::Value)),
                ("filler", None) => options.filler = true,
                ("iblank", None) => options.ignore_blank = true,
                ("icase", None) => options.ignore_case = true,
                ("iwhite", None) => options.ignore_white = true,
                ("iwhiteall", None) => options.ignore_white_all = true,
                ("iwhiteeol", None) => options.ignore_white_eol = true,
                ("horizontal", None) => options.vertical = false,
                ("vertical", None) => options.vertical = true,
                ("closeoff", None) => options.close_off = true,
                ("hiddenoff", None) => options.hidden_off = true,
                ("followwrap", None) => options.follow_wrap = true,
                ("indent-heuristic", None) => options.indent_heuristic = true,
                // The internal diff is the only one guru has.
                ("internal", None) => {}
                _ => return Err(error(DiffOptReason::Unknown)),
            }
        }
        Ok(options)
    }

    /// Whether any item makes lines that differ in white space or case compare equal.
    #[must_use]
    pub fn ignores_any(&self) -> bool {
        self.ignore_case || self.ignore_white || self.ignore_white_all || self.ignore_white_eol
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(items: &str) -> Result<DiffOptions, DiffOptError> {
        let items: Vec<&str> = items.split(',').filter(|s| !s.is_empty()).collect();
        DiffOptions::parse(&items)
    }

    #[test]
    fn the_default_diffopt_gives_the_default_options() {
        assert_eq!(
            parse("internal,filler,closeoff,algorithm:histogram"),
            Ok(DiffOptions::default())
        );
    }

    #[test]
    fn an_empty_diffopt_turns_everything_off_but_the_context() {
        let options = parse("").expect("empty is valid");
        assert!(!options.filler && !options.close_off);
        assert_eq!(options.context, DEFAULT_CONTEXT);
    }

    #[test]
    fn every_item_is_read() {
        let options = parse(
            "filler,context:2,iblank,icase,iwhite,iwhiteall,iwhiteeol,vertical,closeoff,\
             hiddenoff,followwrap,internal,indent-heuristic,algorithm:myers,inline:simple",
        )
        .expect("valid");
        assert!(options.filler && options.ignore_blank && options.ignore_case);
        assert!(options.ignore_white && options.ignore_white_all && options.ignore_white_eol);
        assert!(options.vertical && options.close_off && options.hidden_off);
        assert!(options.follow_wrap && options.indent_heuristic);
        assert_eq!(options.context, 2);
        assert_eq!(options.algorithm, Algorithm::Myers);
        assert_eq!(options.inline, Inline::Simple);
        assert!(!parse("vertical,horizontal").expect("valid").vertical);
    }

    #[test]
    fn bad_items_and_values_are_refused_with_the_reason() {
        let reason = |items: &str| parse(items).err().map(|e| e.reason);
        assert_eq!(reason("algorithm:patience"), Some(DiffOptReason::Algorithm));
        assert_eq!(reason("algorithm:minimal"), Some(DiffOptReason::Algorithm));
        assert_eq!(reason("context:x"), Some(DiffOptReason::Context));
        assert_eq!(reason("context:-1"), Some(DiffOptReason::Context));
        assert_eq!(reason("context"), Some(DiffOptReason::Context));
        assert_eq!(reason("inline:word"), Some(DiffOptReason::Inline));
        assert_eq!(reason("filler:1"), Some(DiffOptReason::Value));
        assert_eq!(reason("linematch:40"), Some(DiffOptReason::Unknown));
        assert_eq!(reason("bogus"), Some(DiffOptReason::Unknown));
    }
}
