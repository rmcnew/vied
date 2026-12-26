//! The binary's own output outside the editor screen: argument errors, startup errors, help.
//!
//! Error messages quote arguments, environment variables, and paths, so everything written to
//! standard error must have its control characters in visible form (AGENTS §11, finding M0-3.1).

use std::path::Path;
use std::process::{Command, Output, Stdio};

/// Runs guru with a clean environment whose home is `home`.
fn run_guru(home: &Path, args: &[&str], env: &[(&str, &str)]) -> std::io::Result<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_guru"));
    command
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in env {
        command.env(name, value);
    }
    command.output()
}

/// Asserts that `text` contains no control character other than line breaks.
fn assert_no_controls(text: &str) {
    let bad: Vec<char> = text
        .chars()
        .filter(|c| c.is_control() && *c != '\n')
        .collect();
    assert!(bad.is_empty(), "control characters {bad:?} in {text:?}");
}

#[test]
fn argument_errors_show_control_characters_visibly() -> std::io::Result<()> {
    let home = tempfile::tempdir()?;
    let output = run_guru(home.path(), &["--log-level", "\u{1b}[2J\u{9b}31m"], &[])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert_no_controls(&stderr);
    // clap's plain rendering drops the ESC sequence; the C1 CSI it keeps is shown visibly.
    assert!(stderr.contains("<9b>31m"), "{stderr}");
    Ok(())
}

#[test]
fn startup_errors_show_control_characters_visibly() -> std::io::Result<()> {
    let home = tempfile::tempdir()?;
    // A state directory under a regular file cannot be created, so startup fails with an
    // error that quotes the path, before the terminal is touched.
    let blocker = home.path().join("file");
    std::fs::write(&blocker, "")?;
    let state = blocker.join("\u{1b}]0;pwned\u{7}");
    let state = state.to_str().unwrap_or_default();
    let output = run_guru(home.path(), &[], &[("XDG_STATE_HOME", state)])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.starts_with("guru: "), "{stderr}");
    assert_no_controls(&stderr);
    assert!(stderr.contains("^[]0;pwned^G"), "{stderr}");
    Ok(())
}

#[test]
fn too_many_plus_commands_are_refused_before_anything_is_created() -> std::io::Result<()> {
    let home = tempfile::tempdir()?;
    let args: Vec<String> = (0..11).map(|n| format!("+{n}")).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = run_guru(home.path(), &args, &[])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(
        stderr,
        "guru: too many \"+command\" arguments (at most 10)\n"
    );
    assert!(!home.path().join("state").exists());
    Ok(())
}

#[test]
fn help_and_version_still_go_to_standard_output() -> std::io::Result<()> {
    let home = tempfile::tempdir()?;
    for flag in ["--help", "--version"] {
        let output = run_guru(home.path(), &[flag], &[])?;
        assert!(output.status.success(), "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("guru"),
            "{flag}"
        );
    }
    Ok(())
}
