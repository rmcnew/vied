//! Command-line arguments (design §4.6 step 1).
//!
//! Options arrive with their features: `-o`, `-O`, and `-p` in M2.9, and `-d` in M6.2.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use clap::Parser;

use crate::config::LogLevel;
use crate::core::editor::Arrangement;

/// The most `+{command}` arguments, as in Vim (`:help -c`).
pub const MAX_COMMANDS: usize = 10;

/// A problem with the command-line arguments that clap cannot see.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ArgsError {
    /// More than [`MAX_COMMANDS`] `+{command}` arguments were given.
    #[error("too many \"+command\" arguments (at most {max})", max = MAX_COMMANDS)]
    TooManyCommands,
    /// A `+{command}` argument is not valid UTF-8, so it cannot be run as an ex command.
    #[error("the argument {argument} is not valid UTF-8")]
    NotUtf8 {
        /// The argument, with the bytes that are not UTF-8 replaced.
        argument: String,
    },
    /// `-d` was given with fewer than two files or more than [`MAX_DIFF_FILES`].
    #[error("-d compares 2 to {max} files, not {count}", max = MAX_DIFF_FILES)]
    DiffFiles {
        /// How many files were given.
        count: usize,
    },
}

/// The most files `-d` compares (Vim's limit of buffers in diff mode).
pub const MAX_DIFF_FILES: usize = crate::core::diff::MAX_BUFFERS;

/// guru: a terminal text editor with Vim key bindings.
#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(name = "guru", version, about)]
pub struct Args {
    /// Files to edit. `+{command}` runs an ex command after the first file has been read:
    /// `+{N}` goes to line N, `+` to the last line, and `+/{pattern}` to the first line that
    /// matches the pattern.
    #[arg(value_name = "FILE")]
    pub files: Vec<PathBuf>,
    /// Files to edit whose names begin with `+` or `-`, given after `--`.
    #[arg(last = true, value_name = "FILE", hide = true)]
    pub literal_files: Vec<PathBuf>,

    /// Start without reading the configuration file or the saved state, and save no state.
    #[arg(long)]
    pub clean: bool,
    /// Read-only mode: set 'readonly' for every file, so writing needs `!` (as `vim -R`).
    #[arg(short = 'R')]
    pub read_only: bool,
    /// Binary mode: read and write every file byte for byte (as `vim -b`).
    #[arg(short = 'b')]
    pub binary: bool,
    /// Recovery: with files, recover the first one from its crash-recovery data; without,
    /// list the recovery data and exit (as `vim -r`).
    #[arg(short = 'r')]
    pub recover: bool,
    /// Open a window for each file, stacked (as `vim -o`); `-oN` opens N windows.
    #[arg(short = 'o', overrides_with_all = ["side_by_side", "tab_pages"])]
    pub stacked: bool,
    /// Open a window for each file, side by side (as `vim -O`); `-ON` opens N windows.
    #[arg(short = 'O', overrides_with_all = ["stacked", "tab_pages"])]
    pub side_by_side: bool,
    /// Open a tab page for each file (as `vim -p`); `-pN` opens N tab pages.
    #[arg(short = 'p', overrides_with_all = ["stacked", "side_by_side"])]
    pub tab_pages: bool,
    /// Diff mode: compare two to four files side by side, or stacked with `-o` (as `vim -d`).
    #[arg(short = 'd')]
    pub diff: bool,
    /// The N of `-oN`, `-ON`, and `-pN`.
    #[arg(long = "window-count", value_name = "N", hide = true)]
    pub window_count: Option<usize>,

    /// Log level: error, warn, info, debug, or trace (overrides GURU_LOG and the
    /// configuration).
    #[arg(long, value_name = "LEVEL", value_parser = parse_level)]
    pub log_level: Option<LogLevel>,
}

fn parse_level(value: &str) -> Result<LogLevel, String> {
    value.parse()
}

/// Splits `-o3`, `-O3`, or `-p3` into the option and its count.
fn window_count_arg(arg: &OsStr) -> Option<(&'static str, &str)> {
    let text = arg.to_str()?;
    let rest = text.strip_prefix('-')?;
    let flag = match rest.chars().next()? {
        'o' => "-o",
        'O' => "-O",
        'p' => "-p",
        _ => return None,
    };
    let count = rest.get(1..)?;
    (!count.is_empty() && count.bytes().all(|b| b.is_ascii_digit())).then_some((flag, count))
}

/// Whether a file argument is a `+{command}` argument (`:help -+`).
fn is_command(argument: &Path) -> bool {
    argument.as_os_str().as_encoded_bytes().first() == Some(&b'+')
}

impl Args {
    /// Parses arguments as Vim takes them: a count can follow `-o`, `-O`, or `-p` directly
    /// (`-o3`), which clap alone would read as more short options.
    ///
    /// # Errors
    ///
    /// Returns clap's error for arguments it does not accept, and for `--help` and
    /// `--version`.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use guru::core::editor::Arrangement;
    ///
    /// let args = guru::app::Args::try_parse_vim(["guru", "-O2", "a", "b", "c"])?;
    /// assert_eq!(args.arrangement(), Some((Arrangement::SideBySide, Some(2))));
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_parse_vim<I, T>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString>,
    {
        let mut rewritten = Vec::new();
        let mut literal = false;
        for arg in args {
            let arg: OsString = arg.into();
            if !literal && let Some((flag, count)) = window_count_arg(&arg) {
                rewritten.push(OsString::from(flag));
                rewritten.push(OsString::from(format!("--window-count={count}")));
                continue;
            }
            literal |= arg == "--";
            rewritten.push(arg);
        }
        Self::try_parse_from(rewritten)
    }

    /// Returns how to show the files: in stacked windows, side by side, or in tab pages,
    /// with the number given, if `-o`, `-O`, or `-p` was given.
    #[must_use]
    pub fn arrangement(&self) -> Option<(Arrangement, Option<usize>)> {
        let arrangement = if self.stacked {
            Arrangement::Stacked
        } else if self.side_by_side || self.diff {
            // Diff mode shows its files in windows of one tab page.
            Arrangement::SideBySide
        } else if self.tab_pages {
            Arrangement::TabPages
        } else {
            return None;
        };
        Some((arrangement, self.window_count.filter(|&n| n > 0)))
    }

    /// Checks that `-d` has files to compare: two to [`MAX_DIFF_FILES`] (Vim also accepts
    /// one, which is not compared with anything).
    ///
    /// # Errors
    ///
    /// Returns [`ArgsError::DiffFiles`] if `-d` was given with another number of files.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use clap::Parser;
    ///
    /// let args = guru::app::Args::try_parse_from(["guru", "-d", "a.txt", "b.txt"])?;
    /// args.check_diff()?;
    /// let one = guru::app::Args::try_parse_from(["guru", "-d", "a.txt"])?;
    /// assert!(one.check_diff().is_err());
    /// # Ok(())
    /// # }
    /// ```
    pub fn check_diff(&self) -> Result<(), ArgsError> {
        let count = self.paths().count();
        if self.diff && !(2..=MAX_DIFF_FILES).contains(&count) {
            return Err(ArgsError::DiffFiles { count });
        }
        Ok(())
    }

    /// Returns the files to edit: the arguments before `--` that are not `+{command}`, then
    /// those after it.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use clap::Parser;
    /// use std::path::Path;
    ///
    /// let args = guru::app::Args::try_parse_from(["guru", "+3", "a.txt", "--", "+b"])?;
    /// assert_eq!(args.paths().collect::<Vec<_>>(), [Path::new("a.txt"), Path::new("+b")]);
    /// # Ok(())
    /// # }
    /// ```
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.files
            .iter()
            .map(PathBuf::as_path)
            .filter(|path| !is_command(path))
            .chain(self.literal_files.iter().map(PathBuf::as_path))
    }

    /// Returns the ex commands of the `+{command}` arguments, in order, without their `+`:
    /// `+` alone stands for `$`, the last line, as in Vim.
    ///
    /// # Errors
    ///
    /// Returns [`ArgsError::TooManyCommands`] for more than [`MAX_COMMANDS`] of them, and
    /// [`ArgsError::NotUtf8`] for one that is not valid UTF-8.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use clap::Parser;
    ///
    /// let args = guru::app::Args::try_parse_from(["guru", "+", "a.txt", "+/foo"])?;
    /// assert_eq!(args.commands()?, ["$", "/foo"]);
    /// # Ok(())
    /// # }
    /// ```
    pub fn commands(&self) -> Result<Vec<String>, ArgsError> {
        let commands: Vec<&Path> = self
            .files
            .iter()
            .map(PathBuf::as_path)
            .filter(|p| is_command(p))
            .collect();
        if commands.len() > MAX_COMMANDS {
            return Err(ArgsError::TooManyCommands);
        }
        commands
            .into_iter()
            .map(|argument| {
                let text = argument.to_str().ok_or_else(|| ArgsError::NotUtf8 {
                    argument: argument.to_string_lossy().into_owned(),
                })?;
                let command = text.get(1..).unwrap_or_default();
                Ok(if command.is_empty() { "$" } else { command }.to_string())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_and_flags_parse() -> Result<(), clap::Error> {
        let args = Args::try_parse_from(["guru", "--clean", "--log-level", "debug", "a.txt", "b"])?;
        assert!(args.clean);
        assert!(!args.read_only && !args.binary);
        assert_eq!(args.log_level, Some(LogLevel::Debug));
        assert_eq!(args.files, [PathBuf::from("a.txt"), PathBuf::from("b")]);
        assert!(Args::try_parse_from(["guru", "--log-level", "loud"]).is_err());
        let args = Args::try_parse_from(["guru", "-R", "-b", "x"])?;
        assert!(args.read_only && args.binary && !args.recover);
        assert_eq!(args.files, [PathBuf::from("x")]);
        assert!(Args::try_parse_from(["guru", "-r"])?.recover);
        Ok(())
    }

    #[test]
    fn plus_arguments_are_commands_and_names_after_dashes_are_files() -> Result<(), clap::Error> {
        let args = Args::try_parse_from(["guru", "+12", "a", "+", "+/x y", "--", "+b", "-c"])?;
        let paths: Vec<&Path> = args.paths().collect();
        assert_eq!(paths, [Path::new("a"), Path::new("+b"), Path::new("-c")]);
        assert_eq!(
            args.commands(),
            Ok(vec!["12".into(), "$".into(), "/x y".into()])
        );
        Ok(())
    }

    #[test]
    fn o_upper_o_and_p_take_a_count_as_vim_does() -> Result<(), clap::Error> {
        let parse = |argv: &[&str]| Args::try_parse_vim(argv.iter().copied());
        assert_eq!(parse(&["guru", "a"])?.arrangement(), None);
        assert_eq!(
            parse(&["guru", "-o", "a", "b"])?.arrangement(),
            Some((Arrangement::Stacked, None))
        );
        assert_eq!(
            parse(&["guru", "-O3", "a"])?.arrangement(),
            Some((Arrangement::SideBySide, Some(3)))
        );
        assert_eq!(
            parse(&["guru", "-p12", "a"])?.arrangement(),
            Some((Arrangement::TabPages, Some(12)))
        );
        assert_eq!(
            parse(&["guru", "-p0"])?.arrangement(),
            Some((Arrangement::TabPages, None))
        );
        // The last of them wins, keeping a count given before, as in Vim.
        assert_eq!(
            parse(&["guru", "-o2", "-p"])?.arrangement(),
            Some((Arrangement::TabPages, Some(2)))
        );
        // After `--`, a name like the option is a file.
        let args = parse(&["guru", "--", "-o3"])?;
        assert_eq!(args.arrangement(), None);
        assert_eq!(args.paths().collect::<Vec<_>>(), [Path::new("-o3")]);
        Ok(())
    }

    /// Review M6 L-3: with `-d`, a count still limits the windows. Vim 9.1 does the same
    /// (`vim -d -o1 a b` opens one window, in diff mode, with `b` in the argument list),
    /// checked by hand.
    #[test]
    fn a_window_count_limits_the_windows_of_diff_mode_as_in_vim() -> Result<(), clap::Error> {
        let parse = |argv: &[&str]| Args::try_parse_vim(argv.iter().copied());
        assert_eq!(
            parse(&["guru", "-d", "a", "b"])?.arrangement(),
            Some((Arrangement::SideBySide, None))
        );
        assert_eq!(
            parse(&["guru", "-d", "-o", "a", "b"])?.arrangement(),
            Some((Arrangement::Stacked, None))
        );
        assert_eq!(
            parse(&["guru", "-d", "-o1", "a", "b"])?.arrangement(),
            Some((Arrangement::Stacked, Some(1)))
        );
        Ok(())
    }

    #[test]
    fn more_than_ten_commands_are_refused() -> Result<(), clap::Error> {
        let mut argv = vec!["guru".to_string()];
        argv.extend((1..=MAX_COMMANDS).map(|n| format!("+{n}")));
        assert_eq!(
            Args::try_parse_from(&argv)?.commands().map(|c| c.len()),
            Ok(MAX_COMMANDS)
        );
        argv.push("+11".into());
        let args = Args::try_parse_from(&argv)?;
        assert_eq!(args.commands(), Err(ArgsError::TooManyCommands));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_is_not_utf8_is_refused() -> Result<(), clap::Error> {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let argv = [
            OsString::from("guru"),
            OsString::from_vec(b"+/caf\xe9".to_vec()),
        ];
        let args = Args::try_parse_from(argv)?;
        let error = args.commands().expect_err("not UTF-8");
        assert_eq!(
            error.to_string(),
            "the argument +/caf\u{fffd} is not valid UTF-8"
        );
        Ok(())
    }
}
