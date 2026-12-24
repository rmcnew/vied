//! Running processes in remote environments through a POSIX shell (design §10.3, §10.4).
//!
//! `ssh` and `podman exec` start a program with arguments but have no working directory or
//! environment of their own, and report a missing program only once it has "exited". A short
//! wrapper script, the same text every time, does those parts: every value reaches it as a
//! positional parameter, never inside the script's text (design §10.5), so no file name or
//! variable can be read as shell code. Before running the program it writes a marker to
//! standard output: `V` and its process id if it starts, `N` if the program is not found, and
//! `D` if the directory is missing, so that starting a process fails as it does locally.

use std::ffi::OsString;

use tokio::io::{AsyncRead, AsyncReadExt};

use super::{CommandSpec, EnvError, EnvErrorKind, EnvOp, EnvPath};

/// The wrapper: `sh -c WRAPPER vied DIR N K=V... M K... PROGRAM ARGS...`.
///
/// `exec` keeps the shell's process id, so the id in the marker is the program's.
pub(super) const WRAPPER: &str = r#"d=$1; shift
n=$1; shift
while [ "$n" -gt 0 ]; do export "$1"; shift; n=$((n - 1)); done
n=$1; shift
while [ "$n" -gt 0 ]; do unset -v "$1"; shift; n=$((n - 1)); done
if [ -n "$d" ]; then cd -- "$d" 2>/dev/null || { printf D; exit 127; }; fi
command -v -- "$1" >/dev/null 2>&1 || { printf N; exit 127; }
printf 'V%s\n' "$$"
exec "$@""#;

/// The wrapper for a command given the terminal (`:!`, `:shell`): no marker, since its output
/// is the user's, and the shell's own message for a missing program or directory.
pub(super) const TERMINAL_WRAPPER: &str = r#"d=$1; shift
n=$1; shift
while [ "$n" -gt 0 ]; do export "$1"; shift; n=$((n - 1)); done
n=$1; shift
while [ "$n" -gt 0 ]; do unset -v "$1"; shift; n=$((n - 1)); done
if [ -n "$d" ]; then cd -- "$d" || exit 127; fi
exec "$@""#;

/// The name the wrapper's `$0` gets.
const WRAPPER_NAME: &str = "vied";

/// The longest marker line: `V`, a process id, and a line break.
const MARKER_LIMIT: usize = 24;

/// Converts an argument to UTF-8, which remote commands need (design §10.1).
pub(super) fn utf8(arg: &std::ffi::OsStr, path: Option<&EnvPath>) -> Result<String, EnvError> {
    arg.to_str().map(str::to_owned).ok_or_else(|| {
        EnvError::new(
            EnvOp::Spawn,
            path,
            EnvErrorKind::InvalidInput,
            &format!(
                "remote commands take UTF-8 arguments only: {}",
                arg.to_string_lossy()
            ),
        )
    })
}

/// The argument vector that runs `command` through the wrapper.
///
/// # Errors
///
/// Returns an error of kind [`EnvErrorKind::InvalidInput`] if an argument, variable, or the
/// directory is not UTF-8, or a variable's name is empty or contains `=`.
pub(super) fn wrapped(command: &CommandSpec) -> Result<Vec<String>, EnvError> {
    wrap_with(WRAPPER, command)
}

/// The argument vector that runs `command` with the terminal, through
/// [`TERMINAL_WRAPPER`].
///
/// # Errors
///
/// As [`wrapped`].
pub(super) fn terminal_wrapped(command: &CommandSpec) -> Result<Vec<String>, EnvError> {
    wrap_with(TERMINAL_WRAPPER, command)
}

fn wrap_with(script: &str, command: &CommandSpec) -> Result<Vec<String>, EnvError> {
    let dir = command.working_dir();
    let mut argv = vec![
        "sh".to_owned(),
        "-c".to_owned(),
        script.to_owned(),
        WRAPPER_NAME.to_owned(),
    ];
    argv.push(match dir {
        Some(dir) => std::str::from_utf8(dir.as_bytes())
            .map(str::to_owned)
            .map_err(|_| {
                EnvError::new(
                    EnvOp::Spawn,
                    Some(dir),
                    EnvErrorKind::InvalidInput,
                    "remote directories are UTF-8 only",
                )
            })?,
        None => String::new(),
    });
    argv.push(command.env_vars().len().to_string());
    for (key, value) in command.env_vars() {
        let key = variable_name(key, dir)?;
        argv.push(format!("{key}={}", utf8(value, dir)?));
    }
    argv.push(command.removed_env_vars().len().to_string());
    for key in command.removed_env_vars() {
        argv.push(variable_name(key, dir)?);
    }
    argv.push(utf8(command.program(), dir)?);
    for arg in command.arguments() {
        argv.push(utf8(arg, dir)?);
    }
    Ok(argv)
}

/// Checks a variable's name: not empty, without `=`.
fn variable_name(key: &OsString, dir: Option<&EnvPath>) -> Result<String, EnvError> {
    let key = utf8(key, dir)?;
    if key.is_empty() || key.contains('=') {
        return Err(EnvError::new(
            EnvOp::Spawn,
            dir,
            EnvErrorKind::InvalidInput,
            &format!("invalid environment variable name: {key:?}"),
        ));
    }
    Ok(key)
}

/// Reads the wrapper's marker from the start of standard output: the process id if the program
/// started.
///
/// # Errors
///
/// Returns [`EnvErrorKind::NotFound`] if the program or directory is missing, and an error of
/// kind [`EnvErrorKind::Other`] if the output ends or holds something else.
pub(super) async fn read_marker(
    stdout: &mut (impl AsyncRead + Unpin),
    command: &CommandSpec,
) -> Result<Option<u32>, EnvError> {
    let mut line = Vec::with_capacity(MARKER_LIMIT);
    let mut byte = [0u8; 1];
    loop {
        let read = stdout
            .read(&mut byte)
            .await
            .map_err(|e| EnvError::io(EnvOp::Spawn, command.working_dir(), e))?;
        let Some(&b) = byte.get(..read).and_then(<[u8]>::first) else {
            break;
        };
        match (line.first(), b) {
            (None, b'N') => {
                return Err(EnvError::new(
                    EnvOp::Spawn,
                    None,
                    EnvErrorKind::NotFound,
                    &format!("program not found: {}", command.program().to_string_lossy()),
                ));
            }
            (None, b'D') => {
                return Err(EnvError::new(
                    EnvOp::Spawn,
                    command.working_dir(),
                    EnvErrorKind::NotFound,
                    "the directory does not exist",
                ));
            }
            (_, b'\n') => break,
            _ if line.len() >= MARKER_LIMIT => break,
            _ => line.push(b),
        }
    }
    match line.split_first() {
        Some((b'V', pid)) => Ok(std::str::from_utf8(pid).ok().and_then(|p| p.parse().ok())),
        _ => Err(EnvError::new(
            EnvOp::Spawn,
            None,
            EnvErrorKind::Other,
            "the remote shell did not start the program",
        )),
    }
}

/// Quotes a word for a POSIX shell: in single quotes, with each `'` written as `'\''`.
///
/// # Examples
///
/// ```ignore
/// assert_eq!(quote("it's"), r"'it'\''s'");
/// ```
pub(super) fn quote(word: &str) -> String {
    let mut quoted = String::with_capacity(word.len() + 2);
    quoted.push('\'');
    for c in word.chars() {
        if c == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(c);
        }
    }
    quoted.push('\'');
    quoted
}

/// A command line for a remote login shell, which `ssh` hands its command to: each word
/// quoted.
pub(super) fn command_line(words: &[String]) -> String {
    words
        .iter()
        .map(|word| quote(word))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::StdioSpec;

    async fn run(argv: &[String]) -> (Result<Option<u32>, EnvError>, String, Option<i32>) {
        let mut child = tokio::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("sh starts");
        let mut stdout = child.stdout.take().expect("stdout");
        let spec = CommandSpec::new("x").stdout(StdioSpec::Piped);
        let marker = read_marker(&mut stdout, &spec).await;
        let mut rest = String::new();
        stdout.read_to_string(&mut rest).await.expect("reads");
        let status = child.wait().await.expect("waits");
        (marker, rest, status.code())
    }

    #[tokio::test]
    async fn the_wrapper_sets_the_directory_and_variables_and_runs_the_program() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path =
            EnvPath::from_local(&dir.path().canonicalize().expect("canonical")).expect("path");
        let spec = CommandSpec::new("sh")
            .args(["-c", "pwd; printf '%s|%s' \"$A\" \"${HOME-unset}\"", "x"])
            .current_dir(path.clone())
            .env("A", "a b'c$(x)")
            .env_remove("HOME");
        let (marker, out, code) = run(&wrapped(&spec).expect("wraps")).await;
        assert!(marker.expect("starts").is_some());
        assert_eq!(out, format!("{path}\na b'c$(x)|unset"));
        assert_eq!(code, Some(0));
    }

    #[tokio::test]
    async fn missing_programs_and_directories_are_not_found() {
        let missing = CommandSpec::new("vied-no-such-program");
        let (marker, _, code) = run(&wrapped(&missing).expect("wraps")).await;
        assert_eq!(marker.map_err(|e| e.kind()), Err(EnvErrorKind::NotFound));
        assert_eq!(code, Some(127));
        let nowhere =
            CommandSpec::new("true").current_dir(EnvPath::new("/no/such/dir").expect("path"));
        let (marker, _, _) = run(&wrapped(&nowhere).expect("wraps")).await;
        assert_eq!(marker.map_err(|e| e.kind()), Err(EnvErrorKind::NotFound));
    }

    #[tokio::test]
    async fn arguments_are_never_read_as_shell_code() {
        let spec = CommandSpec::new("printf").args(["%s", "$(touch /tmp/x) `id` ; rm -rf /"]);
        let (marker, out, _) = run(&wrapped(&spec).expect("wraps")).await;
        assert!(marker.is_ok());
        assert_eq!(out, "$(touch /tmp/x) `id` ; rm -rf /");
    }

    #[test]
    fn bad_variable_names_are_refused() {
        let spec = CommandSpec::new("true").env("A=B", "c");
        assert_eq!(
            wrapped(&spec).map_err(|e| e.kind()),
            Err(EnvErrorKind::InvalidInput)
        );
    }

    #[tokio::test]
    async fn quoted_words_reach_the_shell_unchanged() {
        let words = [
            "it's".to_owned(),
            "a b".to_owned(),
            "$HOME".to_owned(),
            String::new(),
        ];
        let line = format!("printf '[%s]' {}", command_line(&words));
        let out = tokio::process::Command::new("sh")
            .args(["-c", &line])
            .output()
            .await
            .expect("runs");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "[it's][a b][$HOME][]");
    }
}
