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

/// A shell command that succeeds if `$1` names a program that `exec` can run (review M7
/// M-3): a name with a `/` is that file, and any other name is looked for in each directory of
/// `PATH`, an empty entry being the working directory, as `exec` looks. Shell builtins,
/// keywords, functions, and aliases, which `command -v` reports too, are not programs. It runs
/// in a subshell, so that its variables never reach the program.
macro_rules! find_program {
    () => {
        r#"(case $1 in
*/*) [ -f "$1" ] && [ -x "$1" ] ;;
*) set -f; IFS=:
  for p in $PATH; do
    [ -n "$p" ] || p=.
    if [ -f "$p/$1" ] && [ -x "$p/$1" ]; then exit 0; fi
  done
  exit 1 ;;
esac)"#
    };
}

/// [`find_program!`] as a script of its own: `sh -c FIND_PROGRAM sh PROGRAM`.
pub(crate) const FIND_PROGRAM: &str = find_program!();

/// The wrapper: `sh -c WRAPPER vied DIR N K=V... M K... PROGRAM ARGS...`.
///
/// `exec` keeps the shell's process id, so the id in the marker is the program's. The
/// wrapper's own variables have names that no variable of the command is expected to have,
/// since exporting one would change them.
pub(super) const WRAPPER: &str = concat!(
    r#"vied_dir=$1; shift
vied_count=$1; shift
while [ "$vied_count" -gt 0 ]; do export "$1"; shift; vied_count=$((vied_count - 1)); done
vied_count=$1; shift
while [ "$vied_count" -gt 0 ]; do unset -v "$1"; shift; vied_count=$((vied_count - 1)); done
if [ -n "$vied_dir" ]; then cd -- "$vied_dir" 2>/dev/null || { printf D; exit 127; }; fi
"#,
    find_program!(),
    r#" || { printf N; exit 127; }
unset -v vied_dir vied_count
printf 'V%s\n' "$$"
exec "$@""#
);

/// The wrapper for a command given the terminal (`:!`, `:shell`): no marker, since its output
/// is the user's, and the shell's own message for a missing program or directory.
pub(super) const TERMINAL_WRAPPER: &str = r#"vied_dir=$1; shift
vied_count=$1; shift
while [ "$vied_count" -gt 0 ]; do export "$1"; shift; vied_count=$((vied_count - 1)); done
vied_count=$1; shift
while [ "$vied_count" -gt 0 ]; do unset -v "$1"; shift; vied_count=$((vied_count - 1)); done
if [ -n "$vied_dir" ]; then cd -- "$vied_dir" || exit 127; fi
unset -v vied_dir vied_count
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
/// directory is not UTF-8, or a variable's name is not a shell variable's name.
pub(super) fn wrapped(command: &CommandSpec) -> Result<Vec<String>, EnvError> {
    wrap_with(WRAPPER, command, Variables::Arguments)
}

/// The argument vector that runs `command` with the terminal, through
/// [`TERMINAL_WRAPPER`].
///
/// # Errors
///
/// As [`wrapped`].
pub(super) fn terminal_wrapped(command: &CommandSpec) -> Result<Vec<String>, EnvError> {
    wrap_with(TERMINAL_WRAPPER, command, Variables::Arguments)
}

/// As [`wrapped`], for a wrapper whose environment already holds `command`'s variables: the
/// container engine sets them from its own environment (`-e NAME`), so that their values are
/// on no command line, where other users of the machine could read them (review M8 H-5).
///
/// # Errors
///
/// As [`wrapped`].
pub(super) fn wrapped_inheriting(command: &CommandSpec) -> Result<Vec<String>, EnvError> {
    wrap_with(WRAPPER, command, Variables::Inherited)
}

/// As [`terminal_wrapped`], for a wrapper whose environment already holds `command`'s
/// variables.
///
/// # Errors
///
/// As [`wrapped`].
pub(super) fn terminal_wrapped_inheriting(command: &CommandSpec) -> Result<Vec<String>, EnvError> {
    wrap_with(TERMINAL_WRAPPER, command, Variables::Inherited)
}

/// The checked names of `command`'s variables.
///
/// # Errors
///
/// As [`wrapped`].
pub(super) fn variable_names(command: &CommandSpec) -> Result<Vec<String>, EnvError> {
    let dir = command.working_dir();
    command
        .env_vars()
        .iter()
        .map(|(key, _)| variable_name(key, dir))
        .collect()
}

/// How the wrapper gets the command's variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Variables {
    /// As `NAME=VALUE` arguments, which it exports.
    Arguments,
    /// In its environment, from the program that starts it.
    Inherited,
}

fn wrap_with(
    script: &str,
    command: &CommandSpec,
    variables: Variables,
) -> Result<Vec<String>, EnvError> {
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
    match variables {
        Variables::Arguments => {
            argv.push(command.env_vars().len().to_string());
            for (key, value) in command.env_vars() {
                let key = variable_name(key, dir)?;
                argv.push(format!("{key}={}", utf8(value, dir)?));
            }
        }
        Variables::Inherited => argv.push("0".to_owned()),
    }
    // A variable that is set is kept, also when it is removed (`CommandSpec::env_remove`).
    let removed: Vec<&OsString> = command
        .removed_env_vars()
        .iter()
        .filter(|key| !command.env_vars().iter().any(|(k, _)| k == *key))
        .collect();
    argv.push(removed.len().to_string());
    for key in removed {
        argv.push(variable_name(key, dir)?);
    }
    argv.push(utf8(command.program(), dir)?);
    for arg in command.arguments() {
        argv.push(utf8(arg, dir)?);
    }
    Ok(argv)
}

/// Checks a variable's name: a shell variable's name (`[A-Za-z_][A-Za-z0-9_]*`), which is all
/// that `export` and `unset` take (review M7 M-3).
fn variable_name(key: &OsString, dir: Option<&EnvPath>) -> Result<String, EnvError> {
    let key = utf8(key, dir)?;
    let mut chars = key.chars();
    let valid = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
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
    async fn the_inheriting_wrapper_leaves_values_off_its_arguments() {
        // Review M8 H-5: the engine sets the variables (`-e NAME`) from its own environment.
        let spec = CommandSpec::new("sh")
            .args(["-c", "printf '%s|%s' \"$A\" \"${B-unset}\"", "x"])
            .env("A", "s3cret")
            .env_remove("A")
            .env_remove("B");
        let argv = wrapped_inheriting(&spec).expect("wraps");
        assert!(argv.iter().all(|a| !a.contains("s3cret")), "{argv:?}");
        let mut child = tokio::process::Command::new(&argv[0])
            .args(&argv[1..])
            .env("A", "s3cret")
            .env("B", "b")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("sh starts");
        let mut stdout = child.stdout.take().expect("stdout");
        let marker = read_marker(&mut stdout, &spec).await;
        assert!(marker.expect("starts").is_some());
        let mut out = String::new();
        stdout.read_to_string(&mut out).await.expect("reads");
        // A variable set is kept although it is also removed; the other one is removed.
        assert_eq!(out, "s3cret|unset");
        assert_eq!(variable_names(&spec).expect("valid"), ["A"]);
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
        // Review M7 M-3: `export` and `unset` failed on names that are not identifiers.
        for name in ["A=B", "", "-p", "1A", "A-B", "A B", "é"] {
            let spec = CommandSpec::new("true").env(name, "c");
            assert_eq!(
                wrapped(&spec).map_err(|e| e.kind()),
                Err(EnvErrorKind::InvalidInput),
                "{name:?}"
            );
            let spec = CommandSpec::new("true").env_remove(name);
            assert_eq!(
                wrapped(&spec).map_err(|e| e.kind()),
                Err(EnvErrorKind::InvalidInput),
                "{name:?}"
            );
        }
        for name in ["A", "_", "a_1", "_X9"] {
            assert!(wrapped(&CommandSpec::new("true").env(name, "c")).is_ok());
        }
    }

    #[tokio::test]
    async fn shell_builtins_and_keywords_are_not_programs() {
        // Review M7 M-3: `command -v` found them, so the wrapper reported a start and then
        // `exec` failed. The lookup gets a `PATH` of its own, because some systems install
        // regular builtins as programs too, as POSIX allows (macOS has `/usr/bin/cd`).
        use std::os::unix::fs::PermissionsExt;
        let bin = tempfile::tempdir().expect("tempdir");
        let path = bin.path().to_string_lossy().into_owned();
        let in_bin = |name: &str| CommandSpec::new(name).env("PATH", &path);
        for name in ["cd", "if", "export", "vied_no_such_builtin"] {
            let (marker, _, code) = run(&wrapped(&in_bin(name)).expect("wraps")).await;
            assert_eq!(
                marker.map_err(|e| e.kind()),
                Err(EnvErrorKind::NotFound),
                "{name}"
            );
            assert_eq!(code, Some(127));
        }
        // A program that is a builtin too is found on `PATH`, where `exec` finds it.
        let cd = bin.path().join("cd");
        std::fs::write(&cd, "#!/bin/sh\nexit 0\n").expect("write");
        std::fs::set_permissions(&cd, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let (marker, _, code) = run(&wrapped(&in_bin("cd")).expect("wraps")).await;
        assert!(marker.expect("starts").is_some());
        assert_eq!(code, Some(0));
        let (marker, _, code) = run(&wrapped(&CommandSpec::new("true")).expect("wraps")).await;
        assert!(marker.expect("starts").is_some());
        assert_eq!(code, Some(0));
        // A name with a `/` is that file, which must be an executable file.
        let dir = tempfile::tempdir().expect("tempdir");
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let (marker, _, _) = run(&wrapped(&CommandSpec::new(at(""))).expect("wraps")).await;
        assert_eq!(marker.map_err(|e| e.kind()), Err(EnvErrorKind::NotFound));
        let sh = CommandSpec::new("/bin/sh").args(["-c", "exit 3"]);
        let (marker, _, code) = run(&wrapped(&sh).expect("wraps")).await;
        assert!(marker.expect("starts").is_some());
        assert_eq!(code, Some(3));
    }

    #[tokio::test]
    async fn variables_named_like_the_wrappers_own_reach_the_program() {
        // The wrapper counted and changed directory with `n` and `d`, which a command's own
        // variables replaced.
        let dir = tempfile::tempdir().expect("tempdir");
        let path =
            EnvPath::from_local(&dir.path().canonicalize().expect("canonical")).expect("path");
        let spec = CommandSpec::new("sh")
            .args(["-c", "pwd; printf '%s|%s|%s' \"$n\" \"$d\" \"$p\"", "x"])
            .current_dir(path.clone())
            .env("n", "7")
            .env("d", "/")
            .env("p", "kept");
        let (marker, out, code) = run(&wrapped(&spec).expect("wraps")).await;
        assert!(marker.expect("starts").is_some());
        assert_eq!(out, format!("{path}\n7|/|kept"));
        assert_eq!(code, Some(0));
    }

    #[tokio::test]
    async fn the_program_lookup_finds_only_executable_files() {
        use std::os::unix::fs::PermissionsExt;
        // `PATH` is this test's own where it matters, because some systems install regular
        // builtins as programs too (macOS has `/usr/bin/cd`).
        let found = |program: &str, path: Option<&std::path::Path>| {
            let mut command = tokio::process::Command::new("/bin/sh");
            command.args(["-c", FIND_PROGRAM, "sh", program]);
            if let Some(path) = path {
                command.env("PATH", path);
            }
            async move { command.status().await.expect("runs").success() }
        };
        assert!(found("sh", None).await);
        assert!(found("/bin/sh", None).await);
        assert!(!found("vied-no-such-program", None).await);
        assert!(!found("/", None).await);
        let bin = tempfile::tempdir().expect("tempdir");
        let program = bin.path().join("program");
        std::fs::write(&program, "#!/bin/sh\n").expect("write");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        std::fs::write(bin.path().join("plain"), "#!/bin/sh\n").expect("write");
        assert!(found("program", Some(bin.path())).await);
        assert!(!found("plain", Some(bin.path())).await);
        assert!(!found("cd", Some(bin.path())).await);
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
