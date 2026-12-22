//! Shell commands (plan M2.10, design §7.6, §8.5): captured commands run in the background,
//! and commands that need the terminal run while vied hands it over.
//!
//! A captured command (a filter, `:r !`, `:w !`) gets its input through a pipe that is written
//! while its output is read, so that neither side waits for the other. Its output, standard
//! error included, is kept up to a byte limit (design G28); past it, vied kills the command at
//! once, and the job fails. `CTRL-C` kills it too. Either way the processes it started die
//! with it: it runs in a process group of its own.

use std::io::{self, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::BoxFuture;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::event_loop::Screen;
use super::registry::EnvRegistry;
use crate::core::editor::Editor;
use crate::core::event::{ServiceMessage, ShellJob, ShellMode, ShellOutcome, TerminalEvent};
use crate::core::text::make_visible;
use crate::env::{ChildOutput, CommandSpec, EnvHandle, EnvResolver, ProcessGroup, StdioSpec};
use crate::ui::terminal::{self as term, InputTask};

/// Runs captured shell commands; at most one runs at a time, as the editor waits for each.
#[derive(Debug)]
pub struct JobRunner {
    envs: EnvRegistry,
    services: mpsc::Sender<ServiceMessage>,
    current: Option<(u64, CancellationToken, JoinHandle<()>)>,
}

impl JobRunner {
    /// Creates a runner that starts commands in `envs` and reports on `services`.
    #[must_use]
    pub fn new(envs: EnvRegistry, services: mpsc::Sender<ServiceMessage>) -> Self {
        Self {
            envs,
            services,
            current: None,
        }
    }

    /// Starts `job` in the background; its answer is a [`ServiceMessage::ShellDone`].
    pub fn start(&mut self, job: ShellJob) {
        if let Some((_, cancel, _)) = self.current.take() {
            cancel.cancel();
        }
        let id = job.id;
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let env = self.envs.resolve(job.env);
        let services = self.services.clone();
        let handle = tokio::spawn(async move {
            let result = match env {
                Some(env) => run_captured(&env, job, &token).await,
                None => Err("vied: the command's environment is not available".to_string()),
            };
            // The editor is gone if this fails; nothing waits for the answer then.
            let _ = services
                .send(ServiceMessage::ShellDone { id, result })
                .await;
        });
        self.current = Some((id, cancel, handle));
    }

    /// Kills the command with this id, if it still runs; it still answers.
    pub fn cancel(&mut self, id: u64) {
        if let Some((current, cancel, _)) = &self.current
            && *current == id
        {
            cancel.cancel();
        }
    }
}

impl Drop for JobRunner {
    fn drop(&mut self) {
        // The task kills its command when cancelled, and the process is killed if the task is
        // dropped by the runtime first.
        if let Some((_, cancel, _)) = self.current.take() {
            cancel.cancel();
        }
    }
}

/// The arguments that run `job`'s command: `{shell} -c {command}`, or the shell alone.
fn shell_command(job: &ShellJob) -> CommandSpec {
    let mut spec = CommandSpec::new(&job.shell);
    if let Some(command) = &job.command {
        spec = spec.arg("-c").arg(command);
    }
    if let Some(cwd) = &job.cwd {
        spec = spec.current_dir(cwd.clone());
    }
    spec
}

/// Runs a captured command to its end, or until `cancel` fires.
///
/// The command runs in a process group of its own, so that killing it on `CTRL-C` or past
/// the limit also kills the processes it started (the shell's subshells and pipelines).
async fn run_captured(
    env: &EnvHandle,
    job: ShellJob,
    cancel: &CancellationToken,
) -> Result<ShellOutcome, String> {
    let ShellMode::Captured { input, limit } = &job.mode else {
        return Err("vied: a command that needs the terminal was run without one".to_string());
    };
    let spec = shell_command(&job)
        .stdin(if input.is_some() {
            StdioSpec::Piped
        } else {
            StdioSpec::Null
        })
        .stdout(StdioSpec::Piped)
        .stderr(StdioSpec::Piped)
        .process_group(ProcessGroup::Own);
    let mut child = env
        .spawn(&spec)
        .await
        .map_err(|e| format!("vied: cannot run '{}': {e}", job.shell))?;
    let stdin = child.take_stdin();
    let stdout = child.take_stdout();
    let stderr = child.take_stderr();
    let write = async move {
        if let (Some(mut stdin), Some(input)) = (stdin, input) {
            // A command that does not read all its input closes the pipe; that is no error.
            let _ = stdin.write_all(input.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }
    };
    let io = async {
        tokio::pin!(write);
        let read = read_output(stdout, stderr, *limit);
        tokio::pin!(read);
        let mut written = false;
        let output = loop {
            tokio::select! {
                () = &mut write, if !written => written = true,
                output = &mut read => break output,
            }
        };
        // A command may close its output and go on reading its input, which is written in
        // full; past the limit, the input is dropped with the command.
        if !written && output.as_ref().is_ok_and(|o| o.is_some()) {
            write.await;
        }
        output
    };
    let output = tokio::select! {
        () = cancel.cancelled() => {
            let _ = child.kill().await;
            return Err("Interrupted".to_string());
        }
        output = io => output,
    };
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            let _ = child.kill().await;
            return Err(format!("vied: reading the command's output: {error}"));
        }
    };
    if output.is_none() {
        // Ended at once, rather than when the command ends its output.
        let _ = child.kill().await;
    }
    let status = tokio::select! {
        () = cancel.cancelled() => {
            let _ = child.kill().await;
            return Err("Interrupted".to_string());
        }
        status = child.wait() => status.map_err(|e| format!("vied: waiting for the command: {e}"))?,
    };
    Ok(ShellOutcome {
        code: status.code,
        signal: status.signal,
        over_limit: output.is_none(),
        output: output.map(decode).unwrap_or_default(),
        key: None,
    })
}

/// Reads standard output and standard error together to their ends; returns the bytes of
/// both, output first, or `None` as soon as there are more than `limit` of them. Never more
/// than `limit` bytes are kept.
async fn read_output(
    mut stdout: Option<ChildOutput>,
    mut stderr: Option<ChildOutput>,
    limit: usize,
) -> io::Result<Option<Vec<u8>>> {
    const CHUNK: usize = 64 * 1024;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (mut out_chunk, mut err_chunk) = (vec![0u8; CHUNK], vec![0u8; CHUNK]);
    loop {
        let kept = out.len() + err.len();
        let (read, stream, chunk, bytes) = tokio::select! {
            read = read_some(&mut stdout, &mut out_chunk), if stdout.is_some() => {
                (read?, &mut stdout, &out_chunk, &mut out)
            }
            read = read_some(&mut stderr, &mut err_chunk), if stderr.is_some() => {
                (read?, &mut stderr, &err_chunk, &mut err)
            }
            else => break,
        };
        let Some(chunk) = chunk.get(..read).filter(|c| !c.is_empty()) else {
            *stream = None;
            continue;
        };
        if kept.saturating_add(chunk.len()) > limit {
            return Ok(None);
        }
        bytes.extend_from_slice(chunk);
    }
    out.extend_from_slice(&err);
    Ok(Some(out))
}

/// Reads what is available from `stream` into `chunk`; 0 means its end.
async fn read_some(stream: &mut Option<ChildOutput>, chunk: &mut [u8]) -> io::Result<usize> {
    match stream {
        Some(stream) => stream.read(chunk).await,
        None => Ok(0),
    }
}

/// Decodes output as UTF-8, or else as ISO-8859-1, where every byte is a character.
fn decode(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes)
        .unwrap_or_else(|error| error.into_bytes().iter().copied().map(char::from).collect())
}

/// Runs a command with the terminal, which has been handed over; prints how it failed and
/// asks for the key that continues, as Vim does.
async fn run_with_terminal(env: &EnvHandle, job: &ShellJob) -> Result<ShellOutcome, String> {
    let spec = shell_command(job)
        .stdin(StdioSpec::Inherit)
        .stdout(StdioSpec::Inherit)
        .stderr(StdioSpec::Inherit);
    let mut child = env
        .spawn(&spec)
        .await
        .map_err(|e| format!("vied: cannot run '{}': {e}", job.shell))?;
    let status = child
        .wait()
        .await
        .map_err(|e| format!("vied: waiting for the command: {e}"))?;
    let mut out = io::stdout();
    if let Some(code) = status.code.filter(|&c| c != 0) {
        let _ = write!(out, "\nshell returned {code}\n");
    } else if status.signal.is_some() {
        let _ = write!(out, "\nCommand terminated\n");
    }
    let _ = out.flush();
    Ok(ShellOutcome {
        code: status.code,
        signal: status.signal,
        ..ShellOutcome::default()
    })
}

/// The terminal the editor is drawn on, with the input task that reads it; it can hand both
/// over to another program (design §8.5).
#[derive(Debug)]
pub struct TerminalScreen<'t> {
    terminal: &'t mut ratatui::DefaultTerminal,
    input: Option<InputTask>,
    events: mpsc::Sender<TerminalEvent>,
    interrupt: Arc<AtomicBool>,
    envs: EnvRegistry,
    handed_over: Arc<AtomicBool>,
    /// The title, cursor shape, mouse reporting, and keyboard flags set in the terminal.
    chrome: crate::ui::chrome::Chrome,
}

impl<'t> TerminalScreen<'t> {
    /// Starts reading input from `terminal`, sending it to `events`; `<C-c>` sets
    /// `interrupt`. While a program has the terminal, `handed_over` is set.
    #[must_use]
    pub fn new(
        terminal: &'t mut ratatui::DefaultTerminal,
        events: mpsc::Sender<TerminalEvent>,
        interrupt: Arc<AtomicBool>,
        envs: EnvRegistry,
        handed_over: Arc<AtomicBool>,
    ) -> Self {
        let input = InputTask::spawn(events.clone(), Arc::clone(&interrupt));
        Self {
            terminal,
            input: Some(input),
            events,
            interrupt,
            envs,
            handed_over,
            chrome: crate::ui::chrome::Chrome::default(),
        }
    }

    /// Puts back what vied set in the terminal besides the screen, and stops reading input;
    /// called when vied exits and before another program gets the terminal.
    pub async fn stop(&mut self) {
        let sequences = self.chrome.release();
        if !sequences.is_empty()
            && let Err(error) = Screen::write_sequence(&mut *self.terminal, &sequences)
        {
            tracing::debug!(%error, "could not restore the terminal's title and modes");
        }
        if let Some(input) = self.input.take() {
            input.stop().await;
        }
    }

    /// Steps 1 and 2 of the handoff: stop reading input, and restore the terminal.
    async fn release(&mut self) {
        self.stop().await;
        let _ = self.terminal.show_cursor();
        if let Err(error) = term::leave() {
            tracing::warn!(%error, "could not restore the terminal for another program");
        }
        self.handed_over.store(true, Ordering::SeqCst);
    }

    /// Step 4: take the terminal back, drop the input typed meanwhile, read input again, and
    /// redraw everything.
    async fn reclaim(&mut self) {
        self.handed_over.store(false, Ordering::SeqCst);
        if let Err(error) = term::resume() {
            tracing::warn!(%error, "could not take the terminal back");
        }
        let _ = tokio::task::spawn_blocking(term::discard_input).await;
        // Clears the screen and makes the next frame draw every cell. Unlike `clear()`, it
        // does not ask the terminal where the cursor is and wait for the answer.
        let size = self
            .terminal
            .size()
            .unwrap_or(ratatui::layout::Size::new(80, 24));
        if let Err(error) =
            self.terminal
                .resize(ratatui::layout::Rect::new(0, 0, size.width, size.height))
        {
            tracing::warn!(%error, "could not clear the terminal");
        }
        // A `CTRL-C` typed for the program also reached vied as SIGINT.
        self.interrupt.store(false, Ordering::SeqCst);
        self.input = Some(InputTask::spawn(
            self.events.clone(),
            Arc::clone(&self.interrupt),
        ));
        if let Ok((width, height)) = crossterm::terminal::size() {
            // The terminal may have been resized meanwhile.
            let _ = self
                .events
                .try_send(TerminalEvent::Resize { width, height });
        }
    }

    async fn hand_over(&mut self, job: &ShellJob) -> Result<ShellOutcome, String> {
        let Some(env) = self.envs.resolve(job.env) else {
            return Err("vied: the command's environment is not available".to_string());
        };
        self.release().await;
        let mut out = io::stdout();
        // The command is shown as Vim shows it, with control characters made visible.
        let shown = match &job.command {
            Some(command) => format!("\n:!{}\n", make_visible(command)),
            None => "\n".to_string(),
        };
        let _ = out.write_all(shown.as_bytes());
        let _ = out.flush();
        let mut result = run_with_terminal(&env, job).await;
        if let (Ok(outcome), ShellMode::Terminal { prompt: true }) = (&mut result, &job.mode) {
            // Without raw mode, reading a key would wait for a whole line, or for ever on a
            // terminal that is gone: vied goes on as if `<CR>` was typed.
            match crossterm::terminal::enable_raw_mode() {
                Ok(()) => {
                    let _ = tokio::task::spawn_blocking(term::discard_input).await;
                    let _ = out.write_all(b"\r\nPress ENTER or type command to continue");
                    let _ = out.flush();
                    outcome.key = term::read_key().await;
                }
                Err(error) => tracing::warn!(%error, "could not read the key that continues"),
            }
        }
        self.reclaim().await;
        result
    }

    async fn suspend_process(&mut self) {
        self.release().await;
        // Stops vied until the shell continues it (SIGCONT); in an orphaned process group the
        // system discards the signal, and vied goes on at once.
        if let Err(error) =
            rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::TSTP)
        {
            tracing::warn!(%error, "could not suspend");
        }
        self.reclaim().await;
    }
}

impl Screen for TerminalScreen<'_> {
    fn draw(&mut self, editor: &Editor) -> io::Result<()> {
        Screen::draw(&mut *self.terminal, editor)?;
        let sequences = self.chrome.update(editor);
        if sequences.is_empty() {
            return Ok(());
        }
        Screen::write_sequence(&mut *self.terminal, &sequences)
    }

    fn write_sequence(&mut self, sequence: &str) -> io::Result<()> {
        Screen::write_sequence(&mut *self.terminal, sequence)
    }

    fn run_in_terminal<'a>(
        &'a mut self,
        job: &'a ShellJob,
    ) -> BoxFuture<'a, Result<ShellOutcome, String>> {
        Box::pin(self.hand_over(job))
    }

    fn suspend(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(self.suspend_process())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::location::EnvId;
    use crate::env::LocalEnv;

    fn local() -> EnvRegistry {
        EnvRegistry::new(EnvHandle::new(Arc::new(LocalEnv::new())))
    }

    fn captured(id: u64, command: &str, input: Option<&str>, limit: usize) -> ShellJob {
        ShellJob {
            id,
            env: EnvId::Local,
            cwd: None,
            shell: "sh".to_string(),
            command: Some(command.to_string()),
            mode: ShellMode::Captured {
                input: input.map(str::to_string),
                limit,
            },
        }
    }

    async fn run(job: ShellJob) -> Result<ShellOutcome, String> {
        let (tx, mut rx) = mpsc::channel(4);
        let mut runner = JobRunner::new(local(), tx);
        runner.start(job);
        match rx.recv().await {
            Some(ServiceMessage::ShellDone { result, .. }) => result,
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_filter_reads_its_input_and_gives_its_output() {
        let outcome = run(captured(1, "(sort) 2>&1", Some("b\na\n"), 1 << 20))
            .await
            .expect("sort runs");
        assert_eq!(outcome.output, "a\nb\n");
        assert_eq!(outcome.code, Some(0));
    }

    #[tokio::test]
    async fn error_output_and_the_exit_code_come_back() {
        let outcome = run(captured(1, "(echo oops >&2; exit 3) 2>&1", None, 1 << 20))
            .await
            .expect("sh runs");
        assert_eq!(outcome.output, "oops\n");
        assert_eq!(outcome.code, Some(3));
    }

    #[tokio::test]
    async fn output_over_the_limit_fails_and_ends_the_command() {
        let outcome = run(captured(1, "yes", None, 1000)).await.expect("yes runs");
        assert!(outcome.over_limit);
        assert!(outcome.output.is_empty());
    }

    #[tokio::test]
    async fn output_over_the_limit_ends_the_command_at_once_although_its_output_stays_open() {
        // Finding H-4: vied waited for the end of every stream before it looked at the limit.
        let command = "printf '%2000s' x; sleep 600";
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            run(captured(1, command, None, 1000)),
        )
        .await
        .expect("the command ends past the limit")
        .expect("sh runs");
        assert!(outcome.over_limit);
        assert!(outcome.output.is_empty());
        assert_eq!(outcome.signal, Some(9));
    }

    #[tokio::test]
    async fn output_and_error_output_count_together_and_never_keep_more_than_the_limit() {
        fn stream(bytes: &'static [u8]) -> Option<ChildOutput> {
            Some(Box::new(bytes))
        }
        let both = read_output(stream(b"out "), stream(b"err"), 7)
            .await
            .expect("in memory");
        assert_eq!(both.as_deref(), Some(&b"out err"[..]));
        let over = read_output(stream(&[b'o'; 600]), stream(&[b'e'; 600]), 1000)
            .await
            .expect("in memory");
        assert_eq!(over, None);
        let nothing = read_output(None, None, 0).await.expect("no streams");
        assert_eq!(nothing.as_deref(), Some(&b""[..]));
    }

    /// Returns `true` once process `pid` is gone, or is a zombie that its new parent has not
    /// waited for yet.
    fn is_dead(pid: &str) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat
                .rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
            Err(_) => true,
        }
    }

    async fn wait_until_dead(pid: &str) -> bool {
        for _ in 0..200 {
            if is_dead(pid) {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        false
    }

    #[tokio::test]
    async fn killing_a_command_kills_the_processes_it_started() {
        // Finding H-4: only the shell was killed; its subshells went on.
        let dir = tempfile::tempdir().expect("temporary directory");
        for (n, limit) in [(1u64, 1 << 20), (2, 10)] {
            let pid_file = dir.path().join(format!("pid{n}"));
            // The subshell writes its pid, then the parent's output passes `limit` or not.
            let command = format!(
                "(sh -c 'echo $$ > {}; exec sleep 600') & sleep 0.2; printf '%20s' x; wait",
                pid_file.display()
            );
            let (tx, mut rx) = mpsc::channel(4);
            let mut runner = JobRunner::new(local(), tx);
            runner.start(captured(n, &command, None, limit));
            let mut pid = String::new();
            for _ in 0..200 {
                pid = std::fs::read_to_string(&pid_file).unwrap_or_default();
                if pid.ends_with('\n') {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            let pid = pid.trim().to_string();
            assert!(!pid.is_empty(), "the subshell started");
            if limit > 100 {
                runner.cancel(n);
            }
            let message = tokio::time::timeout(std::time::Duration::from_secs(20), rx.recv())
                .await
                .expect("the command ends");
            assert!(
                matches!(message, Some(ServiceMessage::ShellDone { id, .. }) if id == n),
                "{message:?}"
            );
            assert!(wait_until_dead(&pid).await, "process {pid} still runs");
        }
    }

    #[tokio::test]
    async fn a_large_input_that_is_not_read_does_not_hang() {
        let input = "x".repeat(4 << 20);
        let outcome = run(captured(1, "true", Some(&input), 1 << 20))
            .await
            .expect("true runs");
        assert_eq!(outcome.code, Some(0));
    }

    #[tokio::test]
    async fn output_that_is_not_utf8_is_read_as_latin1() {
        let outcome = run(captured(1, "printf 'caf\\351\\n'", None, 1 << 20))
            .await
            .expect("printf runs");
        assert_eq!(outcome.output, "caf\u{e9}\n");
    }

    #[tokio::test]
    async fn cancelling_kills_the_command() {
        let (tx, mut rx) = mpsc::channel(4);
        let mut runner = JobRunner::new(local(), tx);
        runner.start(captured(7, "sleep 30", None, 1 << 20));
        runner.cancel(7);
        let message = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
            .await
            .expect("the command ends at once");
        assert_eq!(
            message,
            Some(ServiceMessage::ShellDone {
                id: 7,
                result: Err("Interrupted".to_string())
            })
        );
    }

    /// Opens `/q/{name}` in an editor, types `:r !printf %s %`, and runs the job with `sh`:
    /// the output is the file name exactly as it is, whatever characters it holds.
    fn quoted_name_through_sh(name: &str) -> Result<String, String> {
        use crate::core::buffer::FileMetadata;
        use crate::core::clock::ManualClock;
        use crate::core::editor::EditorConfig;
        use crate::core::event::{Effect, Event, LoadedFile};
        use crate::core::keymap::{NotationContext, parse_keys};
        use crate::core::location::{EnvPath, Location};
        use crate::core::text::Text;

        let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
        let path = EnvPath::new(format!("/q/{name}")).map_err(|e| e.to_string())?;
        let effects = editor.open(vec![Location::local(path)]);
        let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
            return Err("no file was read".to_string());
        };
        let file = LoadedFile {
            text: Text::from("x"),
            metadata: FileMetadata::default(),
            bytes: 1,
        };
        let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(file),
        }));
        let keys = parse_keys(":r !printf \\%s %<CR>", NotationContext::default())
            .map_err(|e| e.to_string())?;
        let job = keys
            .into_iter()
            .flat_map(|key| editor.handle(Event::Terminal(TerminalEvent::Key(key))))
            .find_map(|effect| match effect {
                Effect::RunShell(job) => Some(*job),
                _ => None,
            })
            .ok_or("no shell job")?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let env = EnvHandle::new(Arc::new(LocalEnv::new()));
        let outcome = runtime.block_on(run_captured(&env, job, &CancellationToken::new()))?;
        Ok(outcome.output)
    }

    #[test]
    fn hostile_file_names_reach_the_command_as_one_word() {
        for name in [
            "a b",
            "$(touch pwned)",
            "`id`",
            "it's",
            "a\"b",
            "x;y|z&",
            "!!",
            "%#",
            "-n",
        ] {
            assert_eq!(
                quoted_name_through_sh(name).as_deref(),
                Ok(format!("/q/{name}").as_str())
            );
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

        /// Plan M2.10: quoted names pass through a local `sh` unchanged.
        #[test]
        fn any_file_name_reaches_the_command_unchanged(
            name in "[a-zA-Z0-9 \t\n'\"$`\\!#%&*()|;<>?~{}\\[\\]=^,.:@+\u{e9}\u{4e2d}-]{1,24}"
        ) {
            proptest::prop_assert_eq!(quoted_name_through_sh(&name), Ok(format!("/q/{name}")));
        }
    }

    #[test]
    fn a_shell_alone_gets_no_arguments() {
        let mut job = captured(1, "x", None, 1);
        job.command = None;
        assert!(shell_command(&job).arguments().is_empty());
    }
}
