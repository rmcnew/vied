//! The panic hook and crash reports (design §4.6, §19).
//!
//! The hook is installed before the terminal is taken over, so ratatui's own hook (installed by
//! `ratatui::try_init`) runs first and restores the terminal, then this one runs. A panic inside
//! a panic hook aborts the process, so the steps go from most to least important and from least
//! to most risky: recovery snapshots, turning off terminal modes, the crash report, then
//! the backtrace, which allocates and reads debug information. The report's contents (the panic
//! message and the recent log lines) are gathered only after the terminal is reset, because
//! gathering them allocates. Every I/O error is ignored and locks are only tried, never waited
//! for. Allocation failure aborts the process without running any hook; the edit journal
//! protects edits in that case.
//!
//! Reports are text a user may print to a terminal, so every part of them is sanitized
//! (AGENTS §11).

use std::fmt::Write as _;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::logging::RecentLines;
use crate::core::text::make_visible;
use crate::persist::RecoveryRegistry;
use crate::ui::sanitize_lines;

/// Set once any thread starts panicking so the event loop stops drawing into a terminal that
/// ratatui's panic hook is restoring or has already restored.
static PANICKING: AtomicBool = AtomicBool::new(false);

/// Returns `true` after any thread has entered the panic hook.
#[must_use]
pub(super) fn is_panicking() -> bool {
    PANICKING.load(Ordering::Acquire)
}

/// Wraps the current panic hook (after `ui::terminal::enter` installs ratatui's hook) so
/// [`is_panicking`] turns `true` before ratatui restores the terminal.
pub(super) fn gate_terminal_draws() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        PANICKING.store(true, Ordering::Release);
        previous(info);
    }));
}

/// What a crash report contains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashReport {
    /// The panic message.
    pub message: String,
    /// Where the panic happened.
    pub location: Option<String>,
    /// Recent log lines, if the log buffer was not locked.
    pub recent: Option<Vec<String>>,
}

/// Writes a crash report with mode 0600, in a directory with mode 0700, and returns its path.
///
/// # Errors
///
/// Returns the I/O error if the report cannot be written, or if `dir` is a symbolic link or
/// not a directory.
pub fn write_report(dir: &Path, report: &CrashReport) -> std::io::Result<PathBuf> {
    super::paths::make_private_dir(dir)?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path = dir.join(format!("crash-{secs}-{}.txt", std::process::id()));
    let mut text = String::new();
    let _ = writeln!(text, "guru {} crashed", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(text, "message: {}", make_visible(&report.message));
    if let Some(location) = &report.location {
        let _ = writeln!(text, "location: {}", make_visible(location));
    }
    match &report.recent {
        Some(lines) => {
            let _ = writeln!(text, "\nrecent log lines:");
            for line in lines {
                let _ = writeln!(text, "  {}", make_visible(line));
            }
        }
        None => text.push_str("\nrecent log lines: unavailable (log buffer busy)\n"),
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(text.as_bytes())?;
    Ok(path)
}

/// Appends a backtrace to a crash report.
///
/// # Errors
///
/// Returns the I/O error if the report cannot be appended to.
pub fn append_backtrace(path: &Path, backtrace: &str) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new().append(true).open(path)?;
    writeln!(file, "\nbacktrace:\n{}", sanitize_lines(backtrace))
}

/// Runs the hook's steps for one panic. Each step's failure is ignored so that the later steps,
/// and finally `previous` (the panic hook that was installed before guru's), still run.
/// `final_snapshots` writes recovery snapshots; `make_report` gathers the report's contents,
/// after the terminal is reset.
pub fn on_panic(
    dir: &Path,
    final_snapshots: impl FnOnce(),
    make_report: impl FnOnce() -> CrashReport,
    reset_terminal: impl FnOnce(),
    previous: impl FnOnce(),
) {
    // 1. Recovery snapshots: the user's edits come first.
    final_snapshots();
    // 2. ratatui's hook restores raw mode and the alternate screen; the other modes are guru's.
    reset_terminal();
    // 3. The crash report.
    let report = make_report();
    let written = write_report(dir, &report);
    // 4. The backtrace, last because it allocates and reads debug information.
    if let Ok(path) = &written {
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        let _ = append_backtrace(path, &backtrace);
    }
    previous();
}

/// Installs guru's panic hook. Call it before `ui::terminal::enter`.
///
/// When a background thread or task panics, this hook finishes writing recovery snapshots,
/// disabling terminal modes, and writing the crash report, runs the previous hook, and then
/// aborts the process so the event loop does not keep drawing into a cooked terminal and the
/// next start offers recovery.
pub fn install(dir: PathBuf, recent: RecentLines, registry: RecoveryRegistry) {
    let main_thread = std::thread::current().id();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        PANICKING.store(true, Ordering::Release);
        let make_report = || CrashReport {
            message: info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "(no message)".to_string()),
            location: info.location().map(ToString::to_string),
            recent: recent.try_snapshot(),
        };
        on_panic(
            &dir,
            || {
                // Only tries the registry's lock, and ignores every I/O error.
                let _ = registry.write_final_snapshots();
            },
            make_report,
            || {
                let _ = crate::ui::terminal::disable_modes();
            },
            || previous(info),
        );
        if std::thread::current().id() != main_thread {
            let _ = std::io::stdout().flush();
            let _ = std::io::stderr().flush();
            std::process::abort();
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn report() -> CrashReport {
        CrashReport {
            message: "boom".into(),
            location: Some("src/x.rs:1:1".into()),
            recent: Some(vec!["WARN guru: something".into()]),
        }
    }

    #[test]
    fn reports_are_private_and_complete() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let path = write_report(tmp.path(), &report())?;
        append_backtrace(&path, "frame 0")?;
        let text = std::fs::read_to_string(&path)?;
        assert!(text.contains("message: boom"));
        assert!(text.contains("WARN guru: something"));
        assert!(text.contains("backtrace:\nframe 0"));
        assert_eq!(
            std::fs::metadata(&path)?.permissions().mode() & 0o777,
            0o600
        );
        Ok(())
    }

    #[test]
    fn a_failing_report_does_not_stop_the_later_steps() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        // A file where the crash directory should be makes every write fail.
        let blocked = tmp.path().join("not-a-dir");
        std::fs::write(&blocked, b"")?;
        let mut previous_ran = false;
        on_panic(&blocked, || {}, report, || {}, || previous_ran = true);
        assert!(previous_ran);
        Ok(())
    }

    #[test]
    fn the_terminal_is_reset_before_the_report_is_gathered()
    -> Result<(), Box<dyn std::error::Error>> {
        // Finding M0-3.3: the log lines were copied, which allocates, before the reset.
        let tmp = tempfile::tempdir()?;
        let steps = std::cell::RefCell::new(Vec::new());
        on_panic(
            tmp.path(),
            || steps.borrow_mut().push("snapshots"),
            || {
                steps.borrow_mut().push("gather");
                report()
            },
            || steps.borrow_mut().push("reset"),
            || steps.borrow_mut().push("previous"),
        );
        assert_eq!(
            steps.into_inner(),
            ["snapshots", "reset", "gather", "previous"]
        );
        Ok(())
    }

    #[test]
    fn reports_show_control_characters_visibly() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let hostile = CrashReport {
            message: "bad \u{1b}]0;title\u{7}".into(),
            location: Some("src/\u{9b}x.rs:1:1".into()),
            recent: Some(vec!["WARN file \u{1b}[2J\nnext".into()]),
        };
        let path = write_report(tmp.path(), &hostile)?;
        append_backtrace(&path, "frame \u{1b}[31m0\n  at x")?;
        let text = std::fs::read_to_string(&path)?;
        let bad: Vec<char> = text
            .chars()
            .filter(|c| c.is_control() && *c != '\n')
            .collect();
        assert!(bad.is_empty(), "{bad:?} in {text:?}");
        assert!(text.contains("message: bad ^[]0;title^G"), "{text}");
        assert!(text.contains("  WARN file ^[[2J^Jnext"), "{text}");
        assert!(text.contains("frame ^[[31m0\n  at x"), "{text}");
        Ok(())
    }

    #[test]
    fn the_crash_directory_is_private() -> Result<(), Box<dyn std::error::Error>> {
        // Finding M0-3.2: the directory was created with mode 0755.
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("state/crash");
        let _ = write_report(&dir, &report())?;
        assert_eq!(std::fs::metadata(&dir)?.permissions().mode() & 0o777, 0o700);
        Ok(())
    }
}
