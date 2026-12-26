//! End-to-end tests that run the real binary in a pseudo-terminal (plan A9, M0.8).
//!
//! Each test gets its own home, configuration, and state directories, so it never touches the
//! user's files. The tests need the `test-util` feature for `:DebugPanic`.

use std::error::Error;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// Rows of the pseudo-terminal.
const ROWS: u16 = 24;

/// Columns of the pseudo-terminal. Messages show absolute paths, and temporary directories can
/// be long (macOS uses `/private/var/folders/.../T/`), so the terminal is wide enough for a
/// message about any test file to be shown whole instead of cut off at the right edge.
const COLS: u16 = 200;

/// How long a test waits for the editor to show something or to exit.
const TIMEOUT: Duration = Duration::from_secs(20);

/// The escape sequence that leaves the alternate screen; seeing it means the terminal was
/// restored.
const LEAVE_ALTERNATE_SCREEN: &str = "\u{1b}[?1049l";

/// The escape sequence that enters the alternate screen.
const ENTER_ALTERNATE_SCREEN: &str = "\u{1b}[?1049h";

/// The screen contents, rebuilt from the output stream.
///
/// ratatui writes only the cells that change and moves the cursor over the others, so the raw
/// output does not contain the screen's text in order. This replays the subset of escape
/// sequences that ratatui and crossterm emit (cursor moves, clears) onto a grid; others, such as
/// colors and modes, are skipped.
fn render_screen(output: &str, rows: usize, cols: usize) -> Vec<String> {
    let mut grid = vec![vec![' '; cols]; rows];
    let (mut row, mut col) = (0usize, 0usize);
    let mut chars = output.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    let mut params = String::new();
                    let mut last = ' ';
                    for p in chars.by_ref() {
                        if p.is_ascii_alphabetic() || p == '~' {
                            last = p;
                            break;
                        }
                        params.push(p);
                    }
                    let nums: Vec<usize> = params
                        .trim_start_matches('?')
                        .split(';')
                        .map(|n| n.parse().unwrap_or(1))
                        .collect();
                    match last {
                        'H' => {
                            row = nums
                                .first()
                                .copied()
                                .unwrap_or(1)
                                .saturating_sub(1)
                                .min(rows - 1);
                            col = nums
                                .get(1)
                                .copied()
                                .unwrap_or(1)
                                .saturating_sub(1)
                                .min(cols - 1);
                        }
                        'J' if params == "2" => grid = vec![vec![' '; cols]; rows],
                        'K' => grid[row][col..].fill(' '),
                        _ => {}
                    }
                }
                Some(']') => {
                    // OSC: skip to BEL or ESC \.
                    while let Some(p) = chars.next() {
                        if p == '\u{7}' || (p == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' => col = 0,
            '\n' => row = (row + 1).min(rows - 1),
            c if c.is_control() => {}
            c => {
                if col < cols {
                    grid[row][col] = c;
                }
                col += 1;
            }
        }
    }
    grid.into_iter()
        .map(|line| line.into_iter().collect())
        .collect()
}

struct Guru {
    child: Box<dyn Child + Send + Sync>,
    writer: Box<dyn Write + Send>,
    output: Arc<Mutex<Vec<u8>>>,
    _master: Box<dyn MasterPty + Send>,
    _home: tempfile::TempDir,
}

impl Guru {
    fn start(
        home: tempfile::TempDir,
        args: &[&str],
        test_hooks: bool,
    ) -> Result<Self, Box<dyn Error>> {
        Self::start_with_path(home, args, test_hooks, None)
    }

    /// Starts guru as [`Guru::start`] does, with `path` as its `PATH` if given.
    fn start_with_path(
        home: tempfile::TempDir,
        args: &[&str],
        test_hooks: bool,
        path: Option<std::ffi::OsString>,
    ) -> Result<Self, Box<dyn Error>> {
        let pty = native_pty_system().openpty(PtySize {
            rows: ROWS,
            cols: COLS,
            pixel_width: 0,
            pixel_height: 0,
        })?;
        let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_guru"));
        cmd.args(args);
        cmd.cwd(home.path());
        cmd.env("HOME", home.path());
        cmd.env("XDG_CONFIG_HOME", home.path().join("config"));
        cmd.env("XDG_STATE_HOME", home.path().join("state"));
        cmd.env("XDG_CACHE_HOME", home.path().join("cache"));
        // As in a login session on Linux; files under /tmp keep their recovery data here.
        cmd.env("XDG_RUNTIME_DIR", home.path().join("runtime"));
        cmd.env("TERM", "xterm-256color");
        cmd.env_remove("GURU_LOG");
        if let Some(path) = path {
            cmd.env("PATH", path);
        }
        if test_hooks {
            cmd.env("GURU_TEST_HOOKS", "1");
        }
        let child = pty.slave.spawn_command(cmd)?;
        drop(pty.slave);
        let mut reader = pty.master.try_clone_reader()?;
        let writer = pty.master.take_writer()?;
        let output = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&output);
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock()
                    .map(|mut out| out.extend_from_slice(&buf[..n]))
                    .ok();
            }
        });
        Ok(Self {
            child,
            writer,
            output,
            _master: pty.master,
            _home: home,
        })
    }

    fn output(&self) -> String {
        let bytes = self.output.lock().map(|o| o.clone()).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// The current screen, one string per row.
    fn screen(&self) -> Vec<String> {
        render_screen(&self.output(), usize::from(ROWS), usize::from(COLS))
    }

    /// Waits until some row of the screen contains `needle`.
    fn wait_for(&self, needle: &str) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if self.screen().iter().any(|row| row.contains(needle)) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(format!(
            "timed out waiting for {needle:?}; screen:\n{}",
            self.screen().join("\n")
        )
        .into())
    }

    /// Waits until no row of the screen contains `needle`.
    fn wait_for_gone(&self, needle: &str) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if !self.screen().iter().any(|row| row.contains(needle)) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(format!(
            "timed out waiting for {needle:?} to go; screen:\n{}",
            self.screen().join("\n")
        )
        .into())
    }

    fn type_keys(&mut self, keys: &str) -> Result<(), Box<dyn Error>> {
        self.writer.write_all(keys.as_bytes())?;
        self.writer.flush()?;
        Ok(())
    }

    /// Waits until the output holds `needle` at least `count` times.
    fn wait_for_output(&self, needle: &str, count: usize) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if self.output().matches(needle).count() >= count {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(format!("timed out waiting for {needle:?} {count} times").into())
    }

    /// Waits until guru has taken the terminal back for the `count`th time after handing it
    /// over: it entered the alternate screen again and cleared it, which it does after dropping
    /// the input typed meanwhile, so keys typed from now on reach it.
    fn wait_for_reclaim(&self, count: usize) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            let output = self.output();
            let reclaimed = output
                .match_indices(ENTER_ALTERNATE_SCREEN)
                .nth(count)
                .is_some_and(|(at, _)| output[at..].contains("\u{1b}[2J"));
            if reclaimed {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(format!(
            "guru did not take the terminal back; screen:\n{}",
            self.screen().join("\n")
        )
        .into())
    }

    /// Sends a signal (`TERM`, `HUP`, `KILL`) to guru.
    fn signal(&self, name: &str) -> Result<(), Box<dyn Error>> {
        let pid = self.child.process_id().ok_or("no process id")?;
        let status = std::process::Command::new("kill")
            .args([format!("-{name}"), pid.to_string()])
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("kill -{name} failed").into())
        }
    }

    /// Waits until guru exits, whatever its status, and returns its home for another run.
    fn into_home(mut self) -> Result<tempfile::TempDir, Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        while self.child.try_wait()?.is_none() {
            if Instant::now() > deadline {
                return Err("guru did not exit".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(self._home)
    }

    fn wait_exit(&mut self) -> Result<u32, Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status.exit_code());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        Err(format!("guru did not exit; output:\n{:?}", self.output()).into())
    }
}

fn home_with_file(name: &str, contents: &str) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    std::fs::write(home.path().join(name), contents)?;
    Ok(home)
}

fn numbered(n: usize) -> String {
    (1..=n).map(|i| format!("row{i}\n")).collect()
}

#[test]
fn opens_scrolls_and_quits_cleanly() -> Result<(), Box<dyn Error>> {
    let home = home_with_file("hundred.txt", &numbered(100))?;
    let mut guru = Guru::start(home, &["hundred.txt"], false)?;
    guru.wait_for("hundred.txt\" 100L, 592B")?;
    let screen = guru.screen();
    assert_eq!(screen[0].trim_end(), "row1");
    assert_eq!(
        screen[21].trim_end(),
        "row22",
        "22 text rows above the status line"
    );
    guru.type_keys("50j")?;
    guru.wait_for("51,1")?;
    // A jump this far puts the cursor line in the middle (Vim's scroll_cursor_halfway()):
    // rows 41 to 62 are shown, as in Vim in a 24-line terminal.
    assert_eq!(guru.screen()[0].trim_end(), "row41");
    assert_eq!(guru.screen()[21].trim_end(), "row62");
    guru.type_keys("G")?;
    guru.wait_for("row100")?;
    assert_eq!(guru.screen()[21].trim_end(), "row100");
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    assert!(guru.output().contains(LEAVE_ALTERNATE_SCREEN));
    Ok(())
}

#[test]
fn a_forced_panic_restores_the_terminal_and_writes_a_crash_report() -> Result<(), Box<dyn Error>> {
    let home = home_with_file("f.txt", "hello\n")?;
    let state = home.path().join("state");
    let mut guru = Guru::start(home, &["f.txt"], true)?;
    guru.wait_for("hello")?;
    guru.type_keys(":DebugPanic\r")?;
    let code = guru.wait_exit()?;
    assert_ne!(code, 0);
    let output = guru.output();
    let panic_at = output
        .find("DebugPanic: crash requested")
        .ok_or("no panic message")?;
    let restored_at = output
        .rfind(LEAVE_ALTERNATE_SCREEN)
        .ok_or("terminal not restored")?;
    assert!(
        restored_at < panic_at,
        "the terminal is restored before the panic message"
    );
    let reports: Vec<_> = std::fs::read_dir(state.join("guru/crash"))?.collect::<Result<_, _>>()?;
    assert_eq!(reports.len(), 1);
    let report = std::fs::read_to_string(reports[0].path())?;
    assert!(report.contains("message: DebugPanic: crash requested by a test"));
    assert!(report.contains("backtrace:"));
    Ok(())
}

#[test]
fn a_background_task_panic_restores_the_terminal_and_saves_recovery() -> Result<(), Box<dyn Error>>
{
    let home = home_with_file("f.txt", "hello\n")?;
    let state = home.path().join("state");
    let mut guru = Guru::start(home, &["f.txt"], true)?;
    guru.wait_for("hello")?;
    guru.type_keys("A world\x1b")?;
    guru.wait_for("hello world")?;
    guru.type_keys(":DebugPanic task\r")?;
    let code = guru.wait_exit()?;
    assert_ne!(code, 0);
    let output = guru.output();
    let panic_at = output
        .find("DebugPanic: background task crash requested")
        .ok_or("no background panic message")?;
    let restored_at = output
        .rfind(LEAVE_ALTERNATE_SCREEN)
        .ok_or("terminal not restored")?;
    assert!(
        restored_at < panic_at,
        "the terminal is restored before the panic message"
    );
    let after_restore = output
        .get(restored_at + LEAVE_ALTERNATE_SCREEN.len()..)
        .unwrap_or("");
    assert!(
        !after_restore.contains(ENTER_ALTERNATE_SCREEN) && !after_restore.contains("\u{1b}[1;1H"),
        "the event loop must not keep drawing after the terminal is restored"
    );
    let reports: Vec<_> = std::fs::read_dir(state.join("guru/crash"))?.collect::<Result<_, _>>()?;
    assert_eq!(reports.len(), 1);
    let report = std::fs::read_to_string(reports[0].path())?;
    assert!(report.contains("message: DebugPanic: background task crash requested by a test"));
    assert!(report.contains("backtrace:"));

    let home = guru.into_home()?;
    let file = home.path().join("f.txt");
    let mut recovered = Guru::start(home, &["f.txt"], false)?;
    recovered.wait_for("Found recovery data")?;
    recovered.type_keys("R")?;
    recovered.wait_for("hello world")?;
    recovered.type_keys(":wq\r")?;
    assert_eq!(recovered.wait_exit()?, 0);
    assert_eq!(std::fs::read_to_string(&file)?, "hello world\n");
    Ok(())
}

#[test]
fn debug_panic_needs_test_hooks() -> Result<(), Box<dyn Error>> {
    let home = home_with_file("f.txt", "hello\n")?;
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("hello")?;
    guru.type_keys(":DebugPanic\r")?;
    guru.wait_for("E492: Not an editor command: DebugPanic")?;
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

#[test]
fn sigterm_exits_cleanly() -> Result<(), Box<dyn Error>> {
    let home = home_with_file("f.txt", "hello\n")?;
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("hello")?;
    let pid = guru.child.process_id().ok_or("no process id")?;
    let status = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()?;
    assert!(status.success());
    assert_eq!(guru.wait_exit()?, 1);
    assert!(guru.output().contains(LEAVE_ALTERNATE_SCREEN));
    Ok(())
}

#[test]
fn configuration_errors_are_shown_and_do_not_stop_startup() -> Result<(), Box<dyn Error>> {
    let home = home_with_file("f.txt", "hello\n")?;
    let config_dir = home.path().join("config/guru");
    std::fs::create_dir_all(&config_dir)?;
    std::fs::write(config_dir.join("config.toml"), "[editor]\ntabstop = 0\n")?;
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("editor.tabstop")?;
    guru.wait_for("hello")?;
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

#[test]
fn a_first_run_without_a_state_file_still_asks_about_the_project() -> Result<(), Box<dyn Error>> {
    // The state directory is new, so no state file is read; trust decisions are known all
    // the same, and the project configuration is found and asked about.
    let home = home_with_file("f.txt", "hello\n")?;
    std::fs::create_dir(home.path().join(".guru"))?;
    std::fs::write(
        home.path().join(".guru/config.toml"),
        "[editor]\ntabstop = 4\n",
    )?;
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("Trust the project")?;
    guru.type_keys("n")?;
    guru.wait_for("hello")?;
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

#[test]
fn clean_skips_the_configuration() -> Result<(), Box<dyn Error>> {
    let home = home_with_file("f.txt", "hello\n")?;
    let config_dir = home.path().join("config/guru");
    std::fs::create_dir_all(&config_dir)?;
    std::fs::write(config_dir.join("config.toml"), "[editor]\ntabstop = 0\n")?;
    let mut guru = Guru::start(home, &["--clean", "f.txt"], false)?;
    guru.wait_for("hello")?;
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    assert!(!guru.output().contains("editor.tabstop"));
    Ok(())
}

#[test]
fn history_is_kept_for_the_next_session_unless_clean() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt;
    const UP: &str = "\u{1b}[A";
    // CTRL-C leaves the command line: Esc followed at once by `:` would read as Alt-`:`.
    let home = home_with_file("f.txt", "hello\n")?;
    let state = home.path().join("state/guru/state.json");
    // The test's file is in the temporary directory, on the skip list: nothing typed while it
    // is edited is saved (G26).
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("hello")?;
    guru.type_keys(":set ts=4\r:q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    let home = guru.into_home()?;
    let saved = std::fs::read_to_string(&state)?;
    assert!(!saved.contains("ts=4"), "{saved}");

    let config_dir = home.path().join("config/guru");
    std::fs::create_dir_all(&config_dir)?;
    std::fs::write(config_dir.join("config.toml"), "[persist]\nskip = []\n")?;
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("hello")?;
    guru.type_keys(":set ts=4\r/hel\r:q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    let home = guru.into_home()?;
    let saved = std::fs::read_to_string(&state)?;
    assert!(saved.contains(r#""text":"set ts=4""#), "{saved}");
    assert!(saved.contains(r#""text":"hel","separator":"/""#), "{saved}");
    assert_eq!(
        std::fs::metadata(&state)?.permissions().mode() & 0o777,
        0o600
    );

    // `--clean` neither reads nor writes it.
    let mut guru = Guru::start(home, &["--clean", "f.txt"], false)?;
    guru.wait_for("hello")?;
    guru.type_keys(":set sw=2\r")?;
    std::thread::sleep(Duration::from_millis(300));
    guru.type_keys(&format!(":{UP}{UP}"))?;
    guru.wait_for(":set sw=2")?;
    guru.type_keys("\u{3}")?;
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    let home = guru.into_home()?;
    assert_eq!(std::fs::read_to_string(&state)?, saved);

    // The next session recalls the lines of the first.
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("hello")?;
    // The file is read in the background.
    std::thread::sleep(Duration::from_millis(300));
    guru.type_keys(&format!(":{UP}{UP}"))?;
    guru.wait_for(":set ts=4")?;
    guru.type_keys("\u{3}")?;
    guru.type_keys(&format!("/{UP}"))?;
    guru.wait_for("/hel")?;
    guru.type_keys("\u{3}")?;
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

/// The rows of the screen whose text, after the sign column, is exactly `text`.
fn rows_holding(guru: &Guru, text: &str) -> usize {
    guru.screen()
        .iter()
        .filter(|row| row.split_whitespace().last() == Some(text))
        .count()
}

#[test]
fn a_restart_keeps_undo_marks_registers_and_positions_unless_clean() -> Result<(), Box<dyn Error>> {
    // Plan M9.1 and M9.2, through the real binary (review M9 L-2). The test's file is in the
    // temporary directory, on the skip list, so the configuration empties the list.
    let home = home_with_file("r.txt", &numbered(20))?;
    let dir = home.path().to_path_buf();
    let config_dir = dir.join("config/guru");
    std::fs::create_dir_all(&config_dir)?;
    std::fs::write(config_dir.join("config.toml"), "[persist]\nskip = []\n")?;
    let state_dir = dir.join("state/guru");
    let state = || guru::persist::StateStore::new(&state_dir).load(100).state;

    // Mark line 7 as `A`, yank it into `a`, change line 12, write, and leave on line 15.
    let mut guru = Guru::start(home, &["r.txt"], false)?;
    guru.wait_for("r.txt\" 20L")?;
    guru.type_keys("7GmA\"ayy12Gx")?;
    guru.wait_for_gone("row12")?;
    guru.type_keys(":w\r")?;
    guru.wait_for("written")?;
    guru.type_keys("15G")?;
    guru.wait_for("15,1")?;
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    let home = guru.into_home()?;

    // The next session starts where the file was left, undoes the first session's change, and
    // has its mark, exit mark, and register.
    let mut guru = Guru::start(home, &["r.txt"], false)?;
    guru.wait_for("15,1")?;
    guru.type_keys("u")?;
    guru.wait_for("row12")?;
    guru.wait_for("12,1")?;
    guru.type_keys("'A")?;
    guru.wait_for("7,1")?;
    guru.type_keys("'0")?;
    guru.wait_for("15,1")?;
    guru.type_keys("'A\"ap")?;
    guru.wait_for("8,1")?;
    assert_eq!(
        rows_holding(&guru, "row7"),
        2,
        "{}",
        guru.screen().join("\n")
    );
    guru.type_keys(":q!\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    let home = guru.into_home()?;
    let saved = std::fs::read(state_dir.join("state.json"))?;

    // `--clean` reads no undo file and no state, and writes neither.
    let mut guru = Guru::start(home, &["--clean", "r.txt"], false)?;
    guru.wait_for("r.txt\" 20L")?;
    guru.type_keys("u")?;
    guru.wait_for("Already at oldest change")?;
    guru.type_keys("'A")?;
    guru.wait_for("E20: Mark not set")?;
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    let home = guru.into_home()?;
    assert_eq!(std::fs::read(state_dir.join("state.json"))?, saved);

    // A deleted global mark stays deleted, and with `registers = false` the kept registers are
    // removed from the state file (review M9 M-1).
    assert!(
        state()
            .registers
            .iter()
            .any(|register| register.name == 'a')
    );
    assert!(state().marks.iter().any(|mark| mark.name == 'A'));
    std::fs::write(
        config_dir.join("config.toml"),
        "[persist]\nskip = []\nregisters = false\n",
    )?;
    let mut guru = Guru::start(home, &["r.txt"], false)?;
    guru.wait_for("8,1")?;
    guru.type_keys(":delmarks A\r:q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    let home = guru.into_home()?;
    assert!(state().registers.is_empty());
    assert!(!state().marks.iter().any(|mark| mark.name == 'A'));

    let mut guru = Guru::start(home, &["r.txt"], false)?;
    guru.wait_for("8,1")?;
    guru.type_keys("'A")?;
    guru.wait_for("E20: Mark not set")?;
    guru.type_keys("\"ap")?;
    guru.wait_for("E353: Nothing in register a")?;
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

#[test]
fn plus_arguments_run_after_the_file_is_read() -> Result<(), Box<dyn Error>> {
    let home = home_with_file("hundred.txt", &numbered(100))?;
    let mut guru = Guru::start(home, &["+/row4.", "hundred.txt", "+set ts=3"], false)?;
    // `row4` alone does not match: the first match is on line 40.
    guru.wait_for("40,1")?;
    guru.type_keys(":set ts?\r")?;
    guru.wait_for("tabstop=3")?;
    guru.type_keys("n")?;
    guru.wait_for("41,1")?;
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

#[test]
fn missing_files_open_as_new() -> Result<(), Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("new.txt");
    let mut guru = Guru::start(home, &["new.txt"], false)?;
    guru.wait_for("[New]")?;
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    assert!(!Path::new(&path).exists());
    Ok(())
}

#[test]
fn wq_writes_the_file_keeping_its_mode_and_quits() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt;
    let home = home_with_file("w.txt", "one\ntwo\n")?;
    let dir = home.path().to_path_buf();
    let path = dir.join("w.txt");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640))?;
    let mut guru = Guru::start(home, &["w.txt"], false)?;
    guru.wait_for("w.txt\" 2L, 8B")?;
    // Esc goes alone: followed at once by `:`, the terminal would read Alt-`:`.
    guru.type_keys("xAz\x1b")?;
    guru.wait_for("1,3")?;
    guru.type_keys(":w\r")?;
    guru.wait_for("w.txt\" 2L, 8B written")?;
    assert_eq!(std::fs::read_to_string(&path)?, "nez\ntwo\n");
    guru.type_keys("dd:wq\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    assert_eq!(std::fs::read_to_string(&path)?, "two\n");
    assert_eq!(
        std::fs::metadata(&path)?.permissions().mode() & 0o777,
        0o640
    );
    // The safe write left no temporary file behind.
    let names: Vec<String> = std::fs::read_dir(&dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("guru-"))
        .collect();
    assert!(names.is_empty(), "left behind: {names:?}");
    Ok(())
}

#[test]
fn read_only_mode_needs_a_bang_to_write() -> Result<(), Box<dyn Error>> {
    let home = home_with_file("r.txt", "abc\n")?;
    let path = home.path().join("r.txt");
    let mut guru = Guru::start(home, &["-R", "r.txt"], false)?;
    guru.wait_for("r.txt\" [readonly] 1L, 4B")?;
    guru.type_keys("x")?;
    guru.wait_for("W10: Warning: Changing a readonly file")?;
    guru.type_keys(":w\r")?;
    guru.wait_for("E45: 'readonly' option is set (add ! to override)")?;
    assert_eq!(std::fs::read_to_string(&path)?, "abc\n");
    guru.type_keys(":w!\r")?;
    guru.wait_for("1L, 3B written")?;
    assert_eq!(std::fs::read_to_string(&path)?, "bc\n");
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

#[test]
fn a_file_changed_by_another_program_is_read_again() -> Result<(), Box<dyn Error>> {
    let home = home_with_file("c.txt", "before\n")?;
    let path = home.path().join("c.txt");
    let mut guru = Guru::start(home, &["c.txt"], false)?;
    guru.wait_for("c.txt\" 1L, 7B")?;
    // Replaced the way many programs save: a new file renamed over the old one. The watcher
    // notices without any key or focus event, and 'autoread' reloads the unmodified buffer.
    let temporary = path.with_extension("new");
    std::fs::write(&temporary, "after the change\n")?;
    std::fs::rename(&temporary, &path)?;
    guru.wait_for("after the change")?;
    // A change to a modified buffer asks first.
    guru.type_keys("x")?;
    std::fs::write(&path, "third version\n")?;
    guru.wait_for("W12: Warning: File")?;
    guru.wait_for("[O]K, (L)oad File:")?;
    guru.type_keys("l")?;
    guru.wait_for("third version")?;
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

/// The recovery directories of a test's home: files under the system's temporary directory
/// are on the skip list, so theirs are in the runtime directory.
#[test]
fn a_shell_command_gets_the_terminal_and_the_keys_typed_for_it() -> Result<(), Box<dyn Error>> {
    // Plan M2.10: the child reads the keys, not guru's input task.
    let home = home_with_file("f.txt", "hello\n")?;
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("hello")?;
    guru.type_keys(":set shell=/bin/sh\r")?;
    guru.type_keys(":!read x && echo got-$x && exit 3\r")?;
    // Once guru has left the alternate screen, its input task has stopped.
    guru.wait_for_output(LEAVE_ALTERNATE_SCREEN, 1)?;
    guru.type_keys("typed\r")?;
    // The screen model does not scroll, so the command's lines are looked for in the output.
    guru.wait_for_output("\r\ngot-typed\r\n", 1)?;
    guru.wait_for_output("shell returned 3", 1)?;
    guru.wait_for_output("Press ENTER or type command to continue", 1)?;
    guru.type_keys("\r")?;
    guru.wait_for_reclaim(1)?;
    guru.type_keys(":set ts?\r")?;
    guru.wait_for("tabstop=8")?;
    // The buffer is unchanged, so `:q` quits.
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

#[test]
fn the_prompt_after_a_shell_command_ignores_keys_that_scroll_back() -> Result<(), Box<dyn Error>> {
    // As Vim's hit-enter prompt does (`:help hit-enter`): `k` does nothing, and the prompt
    // waits for another key.
    let home = home_with_file("f.txt", "one\ntwo\n")?;
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("two")?;
    guru.type_keys(":set shell=/bin/sh\rG:!true\r")?;
    guru.wait_for_output("Press ENTER or type command to continue", 1)?;
    guru.type_keys("k")?;
    guru.type_keys("\r")?;
    guru.wait_for_reclaim(1)?;
    guru.type_keys(":s/^/X/\r")?;
    guru.wait_for("Xtwo")?;
    guru.type_keys(":q!\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

#[test]
fn a_signal_ends_guru_while_a_command_has_the_terminal() -> Result<(), Box<dyn Error>> {
    // Finding H-3: SIGTERM and SIGHUP were not read until the command ended and a key was
    // typed at the prompt.
    for (signal, command, wait) in [
        ("TERM", ":!sleep 600\r", LEAVE_ALTERNATE_SCREEN),
        ("HUP", ":!true\r", "Press ENTER or type command to continue"),
    ] {
        let home = home_with_file("f.txt", "hello\n")?;
        let mut guru = Guru::start(home, &["f.txt"], false)?;
        guru.wait_for("hello")?;
        guru.type_keys(":set shell=/bin/sh\r")?;
        guru.type_keys(command)?;
        guru.wait_for_output(wait, 1)?;
        guru.signal(signal)?;
        assert_eq!(guru.wait_exit()?, 1, "after SIG{signal}");
    }
    Ok(())
}

#[test]
fn a_key_typed_at_the_prompt_is_a_command() -> Result<(), Box<dyn Error>> {
    let home = home_with_file("f.txt", "hello\n")?;
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("hello")?;
    guru.type_keys(":set shell=/bin/sh\r:!true\r")?;
    guru.wait_for_output("Press ENTER or type command to continue", 1)?;
    guru.type_keys(":")?;
    guru.wait_for_reclaim(1)?;
    guru.type_keys("q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

#[test]
fn ctrl_z_hands_the_terminal_back_and_guru_resumes() -> Result<(), Box<dyn Error>> {
    let home = home_with_file("f.txt", "hello\n")?;
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("hello")?;
    guru.type_keys("\u{1a}")?;
    guru.wait_for_output(LEAVE_ALTERNATE_SCREEN, 1)?;
    // The harness's process group has no job control, so the system may discard the stop
    // signal; SIGCONT continues guru if it did stop.
    std::thread::sleep(Duration::from_millis(200));
    guru.signal("CONT")?;
    guru.wait_for_reclaim(1)?;
    guru.wait_for("hello")?;
    guru.type_keys(":set ts?\r")?;
    guru.wait_for("tabstop=8")?;
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

#[test]
fn a_filter_replaces_lines_with_the_output_of_a_real_command() -> Result<(), Box<dyn Error>> {
    let home = home_with_file("f.txt", "c\nb\na\n")?;
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("f.txt")?;
    guru.type_keys(":set shell=/bin/sh\r:%!sort\r")?;
    guru.wait_for("3 lines filtered")?;
    let screen = guru.screen();
    assert_eq!(
        [
            screen[0].trim_end(),
            screen[1].trim_end(),
            screen[2].trim_end()
        ],
        ["a", "b", "c"]
    );
    guru.type_keys(":q!\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

#[test]
fn grep_runs_in_the_background_and_goes_to_what_it_found() -> Result<(), Box<dyn Error>> {
    // `rg` where it is installed, else the `grep -rnIH` fallback: both name line 2.
    let home = home_with_file("f.txt", "one\nzebra\nthree\n")?;
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("f.txt")?;
    guru.type_keys(":set shell=/bin/sh\r:grep zebra f.txt\r")?;
    guru.wait_for("(1 of 1): zebra")?;
    guru.wait_for("f.txt|2")?;
    guru.type_keys(":Job list\r")?;
    guru.wait_for("exited 0")?;
    // Enter closes the listing, which covered the quickfix window's status line.
    guru.type_keys("\r")?;
    guru.wait_for("[Quickfix List] :grep zebra f.txt")?;
    guru.type_keys(":qa!\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

#[test]
fn grep_falls_back_to_grep_where_rg_is_not_installed() -> Result<(), Box<dyn Error>> {
    // CI without `rg` failed: `grep -rn` leaves the file name out when it searches one file,
    // so the `grep` format found no entries. A `PATH` with `grep` and no `rg` runs the
    // fallback wherever the tests run.
    let home = home_with_file("f.txt", "one\nzebra\nthree\n")?;
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin)?;
    let grep = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("grep"))
        .find(|path| path.is_file())
        .ok_or("grep is not installed")?;
    std::os::unix::fs::symlink(grep, bin.join("grep"))?;
    let mut guru = Guru::start_with_path(home, &["f.txt"], false, Some(bin.into_os_string()))?;
    guru.wait_for("f.txt")?;
    guru.type_keys(":set shell=/bin/sh\r:grep zebra f.txt\r")?;
    guru.wait_for("(1 of 1): zebra")?;
    guru.wait_for("f.txt|2| zebra")?;
    // The output is grep's, without the column that `rg --vimgrep` gives.
    guru.type_keys(":Job view\r")?;
    guru.wait_for("f.txt:2:zebra")?;
    guru.type_keys(":qa!\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

#[test]
fn an_ssh_password_is_asked_on_the_command_line_and_reaches_ssh() -> Result<(), Box<dyn Error>> {
    // A fake `ssh` asks for a password through guru's askpass helper (`SSH_ASKPASS`), keeps
    // the answer, and fails as a refused login does (plan M7.3). The file being read waits
    // for the connection, as keys do for the file: the password must get through all the
    // same.
    use std::os::unix::fs::PermissionsExt;
    let home = home_with_file("f.txt", "local\n")?;
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin)?;
    let answer = home.path().join("answer");
    let ssh = bin.join("ssh");
    // `-E log` comes first: `$2` is the log, where `ssh` writes why it failed.
    std::fs::write(
        &ssh,
        format!(
            "#!/bin/sh\n\
             answer=$(\"$SSH_ASKPASS\" \"alice@build-01's password: \") || exit 255\n\
             printf '%s' \"$answer\" > '{}'\n\
             echo 'alice@build-01: Permission denied (password).' >> \"$2\"\n\
             exit 255\n",
            answer.display()
        ),
    )?;
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755))?;
    let mut guru = Guru::start_with_path(home, &["f.txt"], false, Some(bin.into_os_string()))?;
    guru.wait_for("f.txt")?;
    guru.type_keys(":e ssh://alice@build-01/etc/hosts\r")?;
    guru.wait_for("ssh://alice@build-01: alice@build-01's password:")?;
    guru.type_keys("s3cret\r")?;
    guru.wait_for("Permission denied")?;
    assert_eq!(std::fs::read_to_string(&answer)?, "s3cret");
    // What was typed was never drawn.
    assert!(!guru.output().contains("s3cret"));
    guru.type_keys(":qa!\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    Ok(())
}

/// A fake ACP agent in POSIX `sh` (plan M8.5). It answers `initialize` and `session/new`;
/// given a prompt, it says so and asks to write `f.txt` in the session's directory; once guru
/// answers, it runs a command that writes `g.txt` there, waits for it to exit, releases its
/// terminal, and ends the turn. A message's own id is the first `"id"` before any nested
/// object; the agent's requests count from 900.
const FAKE_AGENT: &str = r#"#!/bin/sh
prompt=
root=
term=
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/^{[^{]*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{},"authMethods":[]}}\n' "$id" ;;
    *'"method":"session/new"'*)
      root=$(printf '%s\n' "$line" | sed -n 's/.*"cwd":"\([^"]*\)".*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"s1"}}\n' "$id" ;;
    *'"method":"session/prompt"'*)
      prompt=$id
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Rewriting f.txt"}}}}\n'
      printf '{"jsonrpc":"2.0","id":900,"method":"fs/write_text_file","params":{"sessionId":"s1","path":"%s/f.txt","content":"changed by the agent\\n"}}\n' "$root" ;;
    *'"result"'*)
      case "$id" in
        900)
          printf '{"jsonrpc":"2.0","id":901,"method":"terminal/create","params":{"sessionId":"s1","command":"sh","args":["-c","echo made by a command > g.txt"],"cwd":"%s"}}\n' "$root" ;;
        901)
          term=$(printf '%s\n' "$line" | sed -n 's/.*"terminalId":"\([^"]*\)".*/\1/p')
          printf '{"jsonrpc":"2.0","id":902,"method":"terminal/wait_for_exit","params":{"sessionId":"s1","terminalId":"%s"}}\n' "$term" ;;
        902)
          printf '{"jsonrpc":"2.0","id":903,"method":"terminal/release","params":{"sessionId":"s1","terminalId":"%s"}}\n' "$term" ;;
        903)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$prompt" ;;
      esac ;;
  esac
done
"#;

/// Starts guru on `f.txt` with [`FAKE_AGENT`] as agent `fake`, sends a prompt, allows the
/// agent's write and its command, and waits for the question at the end of the turn. Returns
/// guru and the paths of `f.txt` and `g.txt`.
fn run_agent_turn() -> Result<(Guru, std::path::PathBuf, std::path::PathBuf), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt;
    let home = home_with_file("f.txt", "original\n")?;
    let agent = home.path().join("fake-agent");
    std::fs::write(&agent, FAKE_AGENT)?;
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755))?;
    let config_dir = home.path().join("config/guru");
    std::fs::create_dir_all(&config_dir)?;
    std::fs::write(
        config_dir.join("config.toml"),
        format!(
            "[agents.fake]\ncommand = {:?}\n",
            agent.display().to_string()
        ),
    )?;
    let file = home.path().join("f.txt");
    let other = home.path().join("g.txt");
    let mut guru = Guru::start(home, &["f.txt"], false)?;
    guru.wait_for("original")?;
    guru.type_keys(":Agent new fake\r")?;
    guru.wait_for("fake #1: ready")?;
    guru.type_keys("irewrite f.txt")?;
    guru.wait_for("rewrite f.txt")?;
    guru.type_keys("\x1b")?;
    guru.wait_for_gone("-- INSERT --")?;
    guru.type_keys("\r")?;
    guru.wait_for("wants to write")?;
    guru.wait_for("Rewriting f.txt")?;
    // Nothing is written before the user allows it.
    assert_eq!(std::fs::read_to_string(&file)?, "original\n");
    guru.type_keys("a")?;
    guru.wait_for("wants to run: sh -c")?;
    assert_eq!(std::fs::read_to_string(&file)?, "changed by the agent\n");
    assert!(!other.exists(), "the command waits for the user");
    guru.type_keys("a")?;
    guru.wait_for("changed 1 file(s) in turn 1")?;
    assert_eq!(std::fs::read_to_string(&other)?, "made by a command\n");
    Ok((guru, file, other))
}

#[test]
fn an_agent_writes_a_file_once_allowed_and_the_change_is_accepted() -> Result<(), Box<dyn Error>> {
    // The M8 exit criterion, end to end with a real agent process: a prompt is sent from the
    // pane, the agent's write and command wait for the user's answers, the write reaches the
    // file on disk, and the turn's changes are offered for review.
    let (mut guru, file, other) = run_agent_turn()?;
    guru.type_keys("a")?;
    guru.wait_for("accepted turn 1")?;
    guru.type_keys(":qa!\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    assert_eq!(std::fs::read_to_string(&file)?, "changed by the agent\n");
    assert_eq!(std::fs::read_to_string(&other)?, "made by a command\n");
    Ok(())
}

#[test]
fn rejecting_a_turn_restores_the_agents_write_and_keeps_its_commands_change()
-> Result<(), Box<dyn Error>> {
    // Design §16.5's limits: rejecting covers the writes made through ACP; the file the
    // agent's command wrote keeps its change.
    let (mut guru, file, other) = run_agent_turn()?;
    guru.type_keys("r")?;
    guru.wait_for("restored")?;
    guru.wait_for("original")?;
    assert_eq!(std::fs::read_to_string(&file)?, "original\n");
    assert_eq!(std::fs::read_to_string(&other)?, "made by a command\n");
    // The restore is one undo step in the file's buffer.
    guru.type_keys(":wincmd h\r")?;
    guru.type_keys("u")?;
    guru.wait_for("changed by the agent")?;
    guru.type_keys(":qa!\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    assert_eq!(std::fs::read_to_string(&file)?, "original\n");
    Ok(())
}

fn recovery_dirs(home: &Path) -> Vec<std::path::PathBuf> {
    ["state/guru/recovery", "runtime/guru/recovery"]
        .iter()
        .flat_map(|root| std::fs::read_dir(home.join(root)).into_iter().flatten())
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect()
}

/// The text the recovery data in `home` holds: its snapshot with the journal replayed, and
/// what the snapshot alone holds.
fn recovered_text(home: &Path) -> Option<(String, String)> {
    use guru::persist::{format, store};
    let dir = recovery_dirs(home).into_iter().next()?;
    let snapshot = store::read(&dir.join(store::SNAPSHOT), u64::MAX).ok()?;
    let (header, text) = format::read_snapshot(&snapshot).ok()?;
    let journal = store::read(&dir.join(store::JOURNAL), u64::MAX).unwrap_or_default();
    let replayed = format::replay(text.clone(), header.seq, &journal);
    Some((replayed.text.contents(), text.contents()))
}

/// Waits until the recovery data in `home` holds `expected`.
fn wait_for_journal(home: &Path, expected: &str) -> Result<(), Box<dyn Error>> {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        if recovered_text(home).is_some_and(|(text, _)| text == expected) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(format!(
        "the journal never held {expected:?}: {:?}",
        recovered_text(home)
    )
    .into())
}

/// The buffer text [`type_edits`] makes; the file's final newline is not part of it.
const EDITED: &str = "onetwo\nthree\nfour";

/// Types three edits into a file holding "one\n". Esc goes alone, and the test waits for
/// Normal mode's cursor position after it, because Esc followed by a key in the same read is
/// decoded as Alt and that key.
fn type_edits(guru: &mut Guru) -> Result<(), Box<dyn Error>> {
    for (keys, shown, cursor) in [
        ("Atwo", "onetwo", "1,6"),
        ("othree", "three", "2,5"),
        ("ofour", "four", "3,4"),
    ] {
        guru.type_keys(keys)?;
        guru.wait_for(shown)?;
        guru.type_keys("\x1b")?;
        guru.wait_for(cursor)?;
    }
    Ok(())
}

#[test]
fn kill_9_loses_no_journaled_edit() -> Result<(), Box<dyn Error>> {
    // The M1 exit criterion: the journal recovers all edits after `kill -9` (design §25).
    let home = home_with_file("k.txt", "one\n")?;
    let dir = home.path().to_path_buf();
    let path = dir.join("k.txt");
    let mut guru = Guru::start(home, &["k.txt"], false)?;
    guru.wait_for("k.txt\" 1L, 4B")?;
    type_edits(&mut guru)?;
    wait_for_journal(&dir, EDITED)?;
    guru.signal("KILL")?;
    let home = guru.into_home()?;
    assert_eq!(std::fs::read_to_string(&path)?, "one\n");

    // `guru -r` lists the data; the lock died with the process, so it is not in use.
    let listing = std::process::Command::new(env!("CARGO_BIN_EXE_guru"))
        .arg("-r")
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("XDG_STATE_HOME", home.path().join("state"))
        .env("XDG_CACHE_HOME", home.path().join("cache"))
        .env("XDG_RUNTIME_DIR", home.path().join("runtime"))
        .output()?;
    let stdout = String::from_utf8_lossy(&listing.stdout);
    assert!(listing.status.success(), "{stdout}");
    assert!(stdout.contains("Recovery data found:"), "{stdout}");
    assert!(stdout.contains("k.txt\n"), "{stdout}");
    assert!(!stdout.contains("in use"), "{stdout}");

    // `guru -r FILE` recovers without asking.
    let mut guru = Guru::start(home, &["-r", "k.txt"], false)?;
    guru.wait_for("Recovery completed")?;
    guru.wait_for("four")?;
    guru.type_keys(":wq\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    assert_eq!(std::fs::read_to_string(&path)?, format!("{EDITED}\n"));
    assert!(recovered_text(&dir).is_none(), "saving removed the data");
    Ok(())
}

/// Sends `signal` while three edits are journaled, checks that the snapshot alone holds them,
/// then restarts and answers the recovery question with `answer`.
fn final_snapshot_on(signal: &str, answer: &str) -> Result<(String, Guru), Box<dyn Error>> {
    let home = home_with_file("s.txt", "one\n")?;
    let dir = home.path().to_path_buf();
    let mut guru = Guru::start(home, &["s.txt"], false)?;
    guru.wait_for("s.txt\" 1L, 4B")?;
    type_edits(&mut guru)?;
    wait_for_journal(&dir, EDITED)?;
    guru.signal(signal)?;
    let home = guru.into_home()?;
    let (replayed, snapshot) = recovered_text(&dir).ok_or("no recovery data")?;
    assert_eq!(replayed, EDITED);
    assert_eq!(snapshot, EDITED, "the final snapshot holds every edit");

    let mut guru = Guru::start(home, &["s.txt"], false)?;
    guru.wait_for("E325: ATTENTION")?;
    guru.wait_for("It holds every edit.")?;
    guru.wait_for("[O]pen without recovering, (R)ecover, (D)elete it, (S)how differences:")?;
    guru.type_keys(answer)?;
    Ok((dir.join("s.txt").display().to_string(), guru))
}

#[test]
fn sigterm_writes_a_final_snapshot_that_can_be_recovered() -> Result<(), Box<dyn Error>> {
    let (path, mut guru) = final_snapshot_on("TERM", "r")?;
    guru.wait_for("Recovery completed")?;
    guru.wait_for("four")?;
    guru.type_keys(":wq\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    assert_eq!(std::fs::read_to_string(path)?, format!("{EDITED}\n"));
    Ok(())
}

#[test]
fn sighup_writes_a_final_snapshot_that_can_be_deleted() -> Result<(), Box<dyn Error>> {
    let (path, mut guru) = final_snapshot_on("HUP", "d")?;
    guru.wait_for("Recovery data deleted")?;
    let home = std::path::PathBuf::from(&path)
        .parent()
        .ok_or("no directory")?
        .to_path_buf();
    let deadline = Instant::now() + TIMEOUT;
    while recovered_text(&home).is_some() {
        if Instant::now() > deadline {
            return Err("the recovery data was not deleted".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    guru.type_keys(":q\r")?;
    assert_eq!(guru.wait_exit()?, 0);
    assert_eq!(std::fs::read_to_string(path)?, "one\n");
    Ok(())
}

/// Lines of about 55 bytes, with a final line break.
fn numbered_lines(n: usize) -> String {
    (0..n)
        .map(|i| format!("{i:>7}: the quick brown fox jumps over the lazy dog\n"))
        .collect()
}

/// The resident memory of a process in KiB, where the system reports it (Linux).
fn resident_kib(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

impl Guru {
    fn output_len(&self) -> usize {
        self.output.lock().map(|o| o.len()).unwrap_or_default()
    }

    /// Waits for `needle` like [`Guru::wait_for`], polling every millisecond.
    fn wait_for_closely(&self, needle: &str) -> Result<Duration, Box<dyn Error>> {
        let started = Instant::now();
        while started.elapsed() < TIMEOUT {
            if self.screen().iter().any(|row| row.contains(needle)) {
                return Ok(started.elapsed());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Err(format!("timed out waiting for {needle:?}").into())
    }

    /// Types `key` and returns how long the first output after it took: the next frame, since
    /// guru draws only when something changed.
    fn time_frame(&mut self, key: &str) -> Result<Duration, Box<dyn Error>> {
        let before = self.output_len();
        let started = Instant::now();
        self.type_keys(key)?;
        while self.output_len() == before {
            if started.elapsed() > TIMEOUT {
                return Err("no frame".into());
            }
            std::thread::sleep(Duration::from_micros(100));
        }
        Ok(started.elapsed())
    }
}

fn percentile(sorted: &[Duration], p: usize) -> Duration {
    let index = (sorted.len() * p / 100).min(sorted.len().saturating_sub(1));
    sorted.get(index).copied().unwrap_or_default()
}

#[test]
#[ignore = "a measurement, not a check (plan M1.13): run with --ignored --nocapture"]
fn measure_startup_latency_and_memory() -> Result<(), Box<dyn Error>> {
    // NFR-2: the first frame for a 10,000-line file, from spawning the process.
    let home = home_with_file("small.txt", &numbered_lines(10_000))?;
    let started = Instant::now();
    let mut guru = Guru::start(home, &["small.txt"], false)?;
    guru.wait_for_closely("10000L")?;
    let startup = started.elapsed();
    let pid = guru.child.process_id().ok_or("no process id")?;
    let small_rss = resident_kib(pid);
    guru.type_keys(":q\r")?;
    let _ = guru.wait_exit()?;

    // NFR-3: a 100 MiB file, until its text is shown.
    let line = "the quick brown fox jumps over the lazy dog, again and again\n";
    let lines = 100 * 1024 * 1024 / line.len();
    let home = home_with_file("huge.txt", &line.repeat(lines))?;
    let started = Instant::now();
    let mut guru = Guru::start(home, &["huge.txt"], false)?;
    guru.wait_for_closely(&format!("{lines}L"))?;
    let huge_open = started.elapsed();
    let pid = guru.child.process_id().ok_or("no process id")?;
    let huge_rss = resident_kib(pid);
    guru.type_keys(":q\r")?;
    let _ = guru.wait_exit()?;

    // NFR-1: keystroke to frame on a 1,000,000-line file. Keys are 25 ms apart, so that the
    // 16 ms frame interval never holds a frame back.
    let home = home_with_file("large.txt", &numbered_lines(1_000_000))?;
    let mut guru = Guru::start(home, &["large.txt"], false)?;
    guru.wait_for_closely("1000000L")?;
    let pid = guru.child.process_id().ok_or("no process id")?;
    let mut samples = Vec::new();
    for i in 0..400 {
        let key = match i % 4 {
            0 | 1 => "j",
            2 => "x",
            _ => "u",
        };
        samples.push(guru.time_frame(key)?);
        std::thread::sleep(Duration::from_millis(25));
    }
    let large_rss = resident_kib(pid);
    guru.type_keys(":q!\r")?;
    let _ = guru.wait_exit()?;
    samples.sort();

    let kib =
        |rss: Option<u64>| rss.map_or_else(|| "n/a".to_string(), |k| format!("{} MiB", k / 1024));
    println!("startup, 10,000 lines (NFR-2, < 100 ms): {startup:.1?}");
    println!("open, 100 MiB (NFR-3, < 2 s): {huge_open:.1?}");
    println!(
        "keystroke to frame, 1,000,000 lines (NFR-1, p99 < 16 ms): median {:.2?}, p95 {:.2?}, \
         p99 {:.2?}, max {:.2?}",
        percentile(&samples, 50),
        percentile(&samples, 95),
        percentile(&samples, 99),
        samples.last().copied().unwrap_or_default()
    );
    println!(
        "resident memory (NFR-4): 10,000 lines {}, 1,000,000 lines {}, 100 MiB {}",
        kib(small_rss),
        kib(large_rss),
        kib(huge_rss)
    );
    Ok(())
}

/// Finds an unprivileged user `(uid, gid)` in `/etc/passwd`.
fn unprivileged_ids() -> Result<Option<(u32, u32)>, Box<dyn Error>> {
    let passwd = std::fs::read_to_string("/etc/passwd")?;
    for line in passwd.lines() {
        let mut fields = line.split(':');
        let (Some(_name), Some(_), Some(uid), Some(gid)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if let (Ok(uid), Ok(gid)) = (uid.parse::<u32>(), gid.parse::<u32>())
            && (1000..65000).contains(&uid)
        {
            return Ok(Some((uid, gid)));
        }
    }
    Ok(None)
}

#[test]
#[ignore = "requires root and an unprivileged account"]
fn saving_another_users_file_keeps_its_owner_and_group() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::process::CommandExt;
    if std::fs::metadata("/proc/self")?.uid() != 0 {
        eprintln!("notice: skipped: requires root");
        return Ok(());
    }
    let Some((uid, gid)) = unprivileged_ids()? else {
        eprintln!("notice: skipped: no unprivileged account in /etc/passwd");
        return Ok(());
    };
    let root = tempfile::tempdir()?;
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o755))?;
    let home = root.path().join("home");
    std::fs::create_dir(&home)?;
    std::os::unix::fs::chown(&home, Some(uid), Some(gid))?;
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))?;

    // Case 1: file owned by root in a group-writable directory (uid != euid).
    let shared_dir = root.path().join("shared");
    std::fs::create_dir(&shared_dir)?;
    std::os::unix::fs::chown(&shared_dir, Some(0), Some(gid))?;
    std::fs::set_permissions(&shared_dir, std::fs::Permissions::from_mode(0o775))?;
    let by_root = shared_dir.join("by_root.txt");
    std::fs::write(&by_root, "shared\n")?;
    std::os::unix::fs::chown(&by_root, Some(0), Some(gid))?;
    std::fs::set_permissions(&by_root, std::fs::Permissions::from_mode(0o664))?;

    // Case 2: file owned by the user with group root (uid == euid, unowned gid).
    let owned_dir = root.path().join("owned");
    std::fs::create_dir(&owned_dir)?;
    std::os::unix::fs::chown(&owned_dir, Some(uid), Some(gid))?;
    std::fs::set_permissions(&owned_dir, std::fs::Permissions::from_mode(0o755))?;
    let root_group = owned_dir.join("root_group.txt");
    std::fs::write(&root_group, "shared\n")?;
    std::os::unix::fs::chown(&root_group, Some(uid), Some(0))?;
    std::fs::set_permissions(&root_group, std::fs::Permissions::from_mode(0o644))?;

    let guru_bin = env!("CARGO_BIN_EXE_guru");
    for file in [&by_root, &root_group] {
        let before = std::fs::metadata(file)?;
        let cmdline = format!(
            "'{guru_bin}' --clean '+s/shared/edited/' +wq '{}'",
            file.display()
        );
        let output = std::process::Command::new("script")
            .args(["-qec", &cmdline, "/dev/null"])
            .current_dir(&home)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("XDG_RUNTIME_DIR", home.join("runtime"))
            .env("TERM", "xterm-256color")
            .env_remove("GURU_LOG")
            .uid(uid)
            .gid(gid)
            .output()?;
        assert!(
            output.status.success(),
            "guru failed for {}: {}",
            file.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        let after = std::fs::metadata(file)?;
        assert_eq!(std::fs::read_to_string(file)?, "edited\n");
        assert_eq!(after.uid(), before.uid(), "owner of {}", file.display());
        assert_eq!(after.gid(), before.gid(), "group of {}", file.display());
        assert_eq!(
            after.permissions().mode() & 0o7777,
            before.permissions().mode() & 0o7777,
            "mode of {}",
            file.display()
        );
        assert_eq!(after.ino(), before.ino(), "inode of {}", file.display());
    }
    Ok(())
}
