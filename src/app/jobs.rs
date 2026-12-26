//! Shell commands (plan M2.10, design §7.6, §8.5): captured commands run in the background,
//! and commands that need the terminal run while guru hands it over. Background jobs (`:grep`,
//! `:make`, plan M4.3) run here too, several at a time, with their output streamed to the
//! editor as it comes.
//!
//! A captured command (a filter, `:r !`, `:w !`) gets its input through a pipe that is written
//! while its output is read, so that neither side waits for the other. Its output, standard
//! error included, is kept up to a byte limit (design G28); past it, guru kills the command at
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
use crate::core::event::{
    JobEnd, JobSpec, ServiceMessage, ShellJob, ShellMode, ShellOutcome, TerminalEvent,
    prompt_ignores,
};
use crate::core::location::EnvId;
use crate::core::text::make_visible;
use crate::env::{
    ChildOutput, CommandSpec, EnvErrorKind, EnvHandle, EnvResolver, ProcessGroup, StdioSpec,
};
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
        let env = self.envs.resolve(job.env.clone());
        let services = self.services.clone();
        let handle = tokio::spawn(async move {
            let result = match env {
                Some(env) => run_captured(&env, job, &token).await,
                None => Err("guru: the command's environment is not available".to_string()),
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

    /// Kills the command that runs, if any, and returns its task, for the editor to wait for
    /// as it exits.
    pub fn stop_all(&mut self) -> Vec<JoinHandle<()>> {
        self.current
            .take()
            .map(|(_, cancel, handle)| {
                cancel.cancel();
                handle
            })
            .into_iter()
            .collect()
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

/// How long the check whether a fallback is needed may take (`rg --version`).
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Runs background jobs (`:grep`, `:make`): any number at a time, each with its output
/// streamed to the editor and its processes in a process group of their own, so that
/// stopping a job stops everything it started.
#[derive(Debug)]
pub struct BackgroundJobs {
    envs: EnvRegistry,
    services: mpsc::Sender<ServiceMessage>,
    running: std::collections::HashMap<u64, (CancellationToken, JoinHandle<()>)>,
    probes: Probes,
}

/// The programs known to run in each environment, so that `rg --version` runs once per
/// environment rather than before every `:grep`. Only programs that ran are kept: a program
/// that could not start costs little to look for again, and may have been installed since.
type Probes = Arc<std::sync::Mutex<std::collections::HashSet<(EnvId, String)>>>;

impl BackgroundJobs {
    /// Creates a runner that starts jobs in `envs` and reports on `services`.
    #[must_use]
    pub fn new(envs: EnvRegistry, services: mpsc::Sender<ServiceMessage>) -> Self {
        Self {
            envs,
            services,
            running: std::collections::HashMap::new(),
            probes: Probes::default(),
        }
    }

    /// Starts `job`; it answers with [`ServiceMessage::JobStarted`], then
    /// [`ServiceMessage::JobOutput`] as output comes, and last [`ServiceMessage::JobDone`].
    pub fn start(&mut self, job: JobSpec) {
        self.running.retain(|_, (_, handle)| !handle.is_finished());
        let id = job.id;
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let env = self.envs.resolve(job.env.clone());
        let services = self.services.clone();
        let probes = Arc::clone(&self.probes);
        let handle = tokio::spawn(async move {
            let result = match env {
                Some(env) => run_streaming(&env, job, &token, &services, &probes).await,
                None => Err("guru: the job's environment is not available".to_string()),
            };
            // The editor is gone if this fails; nothing waits for the answer then.
            let _ = services.send(ServiceMessage::JobDone { id, result }).await;
        });
        if let Some((old, _)) = self.running.insert(id, (cancel, handle)) {
            old.cancel();
        }
    }

    /// Stops the job with this id, if it still runs; it still answers.
    pub fn stop(&mut self, id: u64) {
        if let Some((cancel, _)) = self.running.get(&id) {
            cancel.cancel();
        }
    }

    /// Stops every job and returns their tasks, for the editor to wait for as it exits: each
    /// kills its processes and waits for them.
    pub fn stop_all(&mut self) -> Vec<JoinHandle<()>> {
        self.running
            .drain()
            .map(|(_, (cancel, handle))| {
                cancel.cancel();
                handle
            })
            .collect()
    }
}

impl Drop for BackgroundJobs {
    fn drop(&mut self) {
        for (cancel, _) in self.running.values() {
            cancel.cancel();
        }
    }
}

/// Returns `false` if `program` cannot be started in environment `id` because it is not
/// installed; a program found to run there once is not looked for again.
async fn program_runs(env: &EnvHandle, id: EnvId, program: &str, probes: &Probes) -> bool {
    let key = (id, program.to_string());
    if probes.lock().is_ok_and(|known| known.contains(&key)) {
        return true;
    }
    let runs = probe(env, program).await;
    if runs && let Ok(mut known) = probes.lock() {
        known.insert(key);
    }
    runs
}

/// Runs `program --version` to see whether it can start.
async fn probe(env: &EnvHandle, program: &str) -> bool {
    let spec = CommandSpec::new(program)
        .arg("--version")
        .stdin(StdioSpec::Null)
        .stdout(StdioSpec::Null)
        .stderr(StdioSpec::Null);
    match env.spawn(&spec).await {
        Ok(mut child) => {
            if tokio::time::timeout(PROBE_TIMEOUT, child.wait())
                .await
                .is_err()
            {
                let _ = child.kill().await;
            }
            true
        }
        Err(error) => error.kind() != EnvErrorKind::NotFound,
    }
}

/// Collects a job's output and sends it to the editor in whole lines.
struct LineSender<'a> {
    id: u64,
    services: &'a mpsc::Sender<ServiceMessage>,
    /// Fires when the job is stopped; a send that waits for the editor ends then.
    cancel: &'a CancellationToken,
    /// Bytes after the last line break, waiting for the rest of their line.
    pending: Vec<u8>,
}

impl LineSender<'_> {
    /// Adds output; sends every line it completes. Returns `false` if the job was stopped
    /// while the lines waited for the editor to take them.
    async fn push(&mut self, bytes: &[u8]) -> bool {
        self.pending.extend_from_slice(bytes);
        let Some(end) = self.pending.iter().rposition(|&b| b == b'\n') else {
            return true;
        };
        let rest = self.pending.split_off(end + 1);
        let lines = std::mem::replace(&mut self.pending, rest);
        self.send(&lines).await
    }

    /// Sends what is left, a last line without its line break. When the output was `cut` at
    /// the limit, a character it split in two is dropped rather than read as ISO-8859-1.
    async fn finish(&mut self, cut: bool) {
        if cut {
            drop_split_character(&mut self.pending);
        }
        if !self.pending.is_empty() {
            let lines = std::mem::take(&mut self.pending);
            self.send(&lines).await;
        }
    }

    async fn send(&self, bytes: &[u8]) -> bool {
        let text = decode_lines(bytes);
        // A full channel must not hold up stopping the job: the editor may be busy, and the
        // processes go on running until they are killed.
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => false,
            _ = self.services.send(ServiceMessage::JobOutput { id: self.id, text }) => true,
        }
    }
}

/// Drops an incomplete UTF-8 sequence from the end of `line` when everything before it is
/// UTF-8: a cut at a byte limit split the line's last character.
fn drop_split_character(line: &mut Vec<u8>) {
    if let Err(error) = std::str::from_utf8(line)
        && error.error_len().is_none()
    {
        line.truncate(error.valid_up_to());
    }
}

/// Decodes job output line by line: as UTF-8, or as ISO-8859-1 if a line is not UTF-8, so
/// that one such line never changes how the lines around it are read.
fn decode_lines(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        match std::str::from_utf8(line) {
            Ok(line) => text.push_str(line),
            Err(_) => text.extend(line.iter().copied().map(char::from)),
        }
    }
    text
}

/// Runs a background job to its end, or until `cancel` fires or its output passes its limit,
/// sending its output to `services` as it comes.
async fn run_streaming(
    env: &EnvHandle,
    job: JobSpec,
    cancel: &CancellationToken,
    services: &mpsc::Sender<ServiceMessage>,
    probes: &Probes,
) -> Result<JobEnd, String> {
    let mut command = job.command.clone();
    let mut fallback = false;
    if let Some(alternative) = &job.fallback {
        // A job stopped while the check runs ends there; the check's process dies with it.
        let runs = tokio::select! {
            () = cancel.cancelled() => {
                return Ok(JobEnd {
                    stopped: true,
                    ..JobEnd::default()
                });
            }
            runs = program_runs(env, job.env, &alternative.program, probes) => runs,
        };
        if !runs {
            command.clone_from(&alternative.command);
            fallback = true;
        }
    }
    let mut spec = CommandSpec::new(&job.shell)
        .arg("-c")
        .arg(&command)
        .stdin(StdioSpec::Null)
        .stdout(StdioSpec::Piped)
        .stderr(StdioSpec::Piped)
        .process_group(ProcessGroup::Own);
    if let Some(cwd) = &job.cwd {
        spec = spec.current_dir(cwd.clone());
    }
    let mut child = env
        .spawn(&spec)
        .await
        .map_err(|e| format!("guru: cannot run '{}': {e}", job.shell))?;
    let _ = services
        .send(ServiceMessage::JobStarted {
            id: job.id,
            fallback,
        })
        .await;
    // Each stream has its own partial line, so that lines of the two never mix; the command
    // sends its standard error to standard output (`2>&1`), and the shell's own messages
    // come on standard error.
    let mut senders = [
        LineSender {
            id: job.id,
            services,
            cancel,
            pending: Vec::new(),
        },
        LineSender {
            id: job.id,
            services,
            cancel,
            pending: Vec::new(),
        },
    ];
    let mut streams = [child.take_stdout(), child.take_stderr()];
    const CHUNK: usize = 64 * 1024;
    let mut chunks = [vec![0u8; CHUNK], vec![0u8; CHUNK]];
    let mut sent = 0usize;
    let mut end = JobEnd::default();
    // Until both streams have ended: the branch that waits for `cancel` never ends the
    // `select!` by itself.
    while streams.iter().any(Option::is_some) {
        let [stdout, stderr] = &mut streams;
        let [out_chunk, err_chunk] = &mut chunks;
        let (read, which) = tokio::select! {
            () = cancel.cancelled() => {
                end.stopped = true;
                break;
            }
            read = read_some(stdout, out_chunk), if stdout.is_some() => (read, 0),
            read = read_some(stderr, err_chunk), if stderr.is_some() => (read, 1),
        };
        let read = match read {
            Ok(read) => read,
            Err(error) => {
                let _ = child.kill().await;
                return Err(format!("guru: reading the job's output: {error}"));
            }
        };
        let (Some(chunk), Some(sender)) = (
            chunks
                .get(which)
                .and_then(|c| c.get(..read))
                .filter(|c| !c.is_empty()),
            senders.get_mut(which),
        ) else {
            if let Some(stream) = streams.get_mut(which) {
                *stream = None;
            }
            continue;
        };
        let room = job.limit.saturating_sub(sent);
        if chunk.len() > room {
            end.over_limit = true;
            let _ = child.kill().await;
            if !sender.push(chunk.get(..room).unwrap_or_default()).await {
                end.stopped = true;
            }
            break;
        }
        sent += chunk.len();
        if !sender.push(chunk).await {
            end.stopped = true;
            break;
        }
    }
    // A job that was stopped is killed at once, and the end of a line that it had not
    // finished is dropped; past the limit, the output read so far still counts.
    if end.stopped {
        let _ = child.kill().await;
    } else {
        for sender in &mut senders {
            sender.finish(end.over_limit).await;
        }
    }
    let status = tokio::select! {
        () = cancel.cancelled(), if !end.stopped => {
            end.stopped = true;
            let _ = child.kill().await;
            child.wait().await
        }
        status = child.wait() => status,
    }
    .map_err(|e| format!("guru: waiting for the job: {e}"))?;
    end.code = status.code;
    end.signal = status.signal;
    Ok(end)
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
    for (key, value) in &job.environment {
        spec = spec.env(key, value);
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
        return Err("guru: a command that needs the terminal was run without one".to_string());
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
        .map_err(|e| format!("guru: cannot run '{}': {e}", job.shell))?;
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
            return Err(format!("guru: reading the command's output: {error}"));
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
        status = child.wait() => status.map_err(|e| format!("guru: waiting for the command: {e}"))?,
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
///
/// On a remote environment the command runs through a local program that gives it the
/// terminal there: `ssh -t` over the open connection, or the container engine's `exec -it`.
async fn run_with_terminal(
    local: &EnvHandle,
    env: &EnvHandle,
    job: &ShellJob,
) -> Result<ShellOutcome, String> {
    let spec = shell_command(job)
        .stdin(StdioSpec::Inherit)
        .stdout(StdioSpec::Inherit)
        .stderr(StdioSpec::Inherit);
    let spawned = if env.id().is_local() {
        env.spawn(&spec).await
    } else {
        match env.terminal_command(&spec) {
            Ok(local_spec) => local.spawn(&local_spec).await,
            Err(e) => Err(e),
        }
    };
    let mut child = spawned.map_err(|e| format!("guru: cannot run '{}': {e}", job.shell))?;
    let status = child
        .wait()
        .await
        .map_err(|e| format!("guru: waiting for the command: {e}"))?;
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

    /// Puts back what guru set in the terminal besides the screen, and stops reading input;
    /// called when guru exits and before another program gets the terminal.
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
        // A `CTRL-C` typed for the program also reached guru as SIGINT.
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
        let Some(env) = self.envs.resolve(job.env.clone()) else {
            return Err("guru: the command's environment is not available".to_string());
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
        let local = self.envs.local().clone();
        let mut result = run_with_terminal(&local, &env, job).await;
        if let (Ok(outcome), ShellMode::Terminal { prompt: true }) = (&mut result, &job.mode) {
            // Without raw mode, reading a key would wait for a whole line, or for ever on a
            // terminal that is gone: guru goes on as if `<CR>` was typed.
            match crossterm::terminal::enable_raw_mode() {
                Ok(()) => {
                    let _ = tokio::task::spawn_blocking(term::discard_input).await;
                    let _ = out.write_all(b"\r\nPress ENTER or type command to continue");
                    let _ = out.flush();
                    // Keys that only scroll back through Vim's messages do nothing here.
                    outcome.key = loop {
                        match term::read_key().await {
                            Some(key) if prompt_ignores(key) => {}
                            key => break key,
                        }
                    };
                }
                Err(error) => tracing::warn!(%error, "could not read the key that continues"),
            }
        }
        self.reclaim().await;
        result
    }

    async fn suspend_process(&mut self) {
        self.release().await;
        // Stops guru until the shell continues it (SIGCONT); in an orphaned process group the
        // system discards the signal, and guru goes on at once.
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
        if super::crash::is_panicking() {
            return Ok(());
        }
        Screen::draw(&mut *self.terminal, editor)?;
        let sequences = self.chrome.update(editor);
        if sequences.is_empty() {
            return Ok(());
        }
        Screen::write_sequence(&mut *self.terminal, &sequences)
    }

    fn write_sequence(&mut self, sequence: &str) -> io::Result<()> {
        if super::crash::is_panicking() {
            return Ok(());
        }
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
    use crate::core::location::{EnvId, EnvPath};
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
            environment: Vec::new(),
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
        // Finding H-4: guru waited for the end of every stream before it looked at the limit.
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

    fn background(id: u64, command: &str, limit: usize) -> JobSpec {
        JobSpec {
            id,
            env: EnvId::Local,
            cwd: None,
            shell: "sh".to_string(),
            command: command.to_string(),
            fallback: None,
            limit,
        }
    }

    /// What a background job sent: whether it ran its fallback, its output messages, and its
    /// end.
    struct Report {
        fallback: Option<bool>,
        outputs: Vec<String>,
        result: Result<JobEnd, String>,
    }

    async fn collect(rx: &mut mpsc::Receiver<ServiceMessage>, id: u64) -> Report {
        let mut report = Report {
            fallback: None,
            outputs: Vec::new(),
            result: Err("no end".to_string()),
        };
        let wait = std::time::Duration::from_secs(20);
        while let Ok(Some(message)) = tokio::time::timeout(wait, rx.recv()).await {
            match message {
                ServiceMessage::JobStarted { id: got, fallback } if got == id => {
                    report.fallback = Some(fallback);
                }
                ServiceMessage::JobOutput { id: got, text } if got == id => {
                    report.outputs.push(text);
                }
                ServiceMessage::JobDone { id: got, result } if got == id => {
                    report.result = result;
                    break;
                }
                _ => {}
            }
        }
        report
    }

    async fn run_background(job: JobSpec) -> Report {
        let (tx, mut rx) = mpsc::channel(4);
        let mut jobs = BackgroundJobs::new(local(), tx);
        let id = job.id;
        jobs.start(job);
        collect(&mut rx, id).await
    }

    #[tokio::test]
    async fn background_output_comes_in_whole_lines_as_it_is_written() {
        let report = run_background(background(
            7,
            "(printf 'a\\nb'; sleep 0.2; printf 'c\\nd\\n'; echo err >&2; printf e) 2>&1",
            1 << 20,
        ))
        .await;
        assert_eq!(report.fallback, Some(false));
        assert!(
            report.outputs.len() >= 2,
            "output comes as it is written: {:?}",
            report.outputs
        );
        assert_eq!(report.outputs.first().map(String::as_str), Some("a\n"));
        let (last, lines) = report.outputs.split_last().expect("output");
        assert!(lines.iter().all(|text| text.ends_with('\n')), "whole lines");
        assert_eq!(
            last, "e",
            "the last line may lack its line break: {:?}",
            report.outputs
        );
        assert_eq!(report.outputs.concat(), "a\nbc\nd\nerr\ne");
        assert_eq!(report.result.map(|end| end.code), Ok(Some(0)));
    }

    #[tokio::test]
    async fn stopping_a_background_job_kills_the_processes_it_started() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let pid_file = dir.path().join("pid");
        let command = format!(
            "(sh -c 'echo $$ > {}; exec sleep 600') & echo started; wait",
            pid_file.display()
        );
        let (tx, mut rx) = mpsc::channel(4);
        let mut jobs = BackgroundJobs::new(local(), tx);
        jobs.start(background(3, &command, 1 << 20));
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
        jobs.stop(3);
        let report = collect(&mut rx, 3).await;
        let end = report.result.expect("the job ran");
        assert!(end.stopped);
        assert!(wait_until_dead(&pid).await, "the subshell was killed too");
    }

    #[tokio::test]
    async fn a_background_job_past_its_limit_is_stopped_and_says_so() {
        let report = run_background(background(4, "yes", 1000)).await;
        let end = report.result.expect("yes ran");
        assert!(end.over_limit);
        let total: usize = report.outputs.iter().map(String::len).sum();
        assert_eq!(total, 1000, "exactly the limit is sent");
        assert!(
            report
                .outputs
                .concat()
                .chars()
                .all(|c| c == 'y' || c == '\n')
        );
    }

    #[tokio::test]
    async fn each_line_of_job_output_is_decoded_alone() {
        // Review finding H-2: one line that was not UTF-8 made every line read with it
        // ISO-8859-1, so that file names on the other lines named no file.
        let report = run_background(background(
            9,
            "printf 'caf\\303\\251\\n\\351t\\351\\nna\\303\\257ve\\n'",
            1 << 20,
        ))
        .await;
        assert_eq!(
            report.outputs.concat(),
            "caf\u{e9}\n\u{e9}t\u{e9}\nna\u{ef}ve\n"
        );
    }

    #[test]
    fn output_cut_at_the_limit_drops_a_split_character_only() {
        let mut cut = b"ab\xc3".to_vec();
        drop_split_character(&mut cut);
        assert_eq!(cut, b"ab");
        let mut cut = b"a\xf0\x9f\x98".to_vec();
        drop_split_character(&mut cut);
        assert_eq!(cut, b"a");
        // A line that is not UTF-8 before its end is ISO-8859-1, and keeps every byte.
        let mut latin1 = b"\xe9t\xc3".to_vec();
        drop_split_character(&mut latin1);
        assert_eq!(latin1, b"\xe9t\xc3");
        let mut whole = "caf\u{e9}".as_bytes().to_vec();
        drop_split_character(&mut whole);
        assert_eq!(whole, "caf\u{e9}".as_bytes());
    }

    #[tokio::test]
    async fn a_character_split_by_the_limit_is_dropped() {
        // Review finding H-2: the cut made the last line ISO-8859-1.
        let report = run_background(background(10, "printf 'ab\\303\\251cd'", 3)).await;
        assert!(report.result.expect("printf ran").over_limit);
        assert_eq!(report.outputs.concat(), "ab");
    }

    #[tokio::test]
    async fn stopping_a_job_kills_it_at_once_while_the_editor_takes_no_output() {
        // Review finding H-2: a job waited for room in the editor's channel before it was
        // killed, so a busy editor kept a stopped job running.
        let dir = tempfile::tempdir().expect("temporary directory");
        let pid_file = dir.path().join("pid");
        let command = format!(
            "echo $$ > {}; while :; do echo line; done",
            pid_file.display()
        );
        let (tx, mut rx) = mpsc::channel(1);
        let mut jobs = BackgroundJobs::new(local(), tx);
        jobs.start(background(8, &command, 1 << 30));
        let mut pid = String::new();
        for _ in 0..200 {
            pid = std::fs::read_to_string(&pid_file).unwrap_or_default();
            if pid.ends_with('\n') {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let pid = pid.trim().to_string();
        assert!(!pid.is_empty(), "the job started");
        // Nothing is received, so its output fills the channel.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        jobs.stop(8);
        assert!(
            wait_until_dead(&pid).await,
            "the job was killed while its output waited"
        );
        let report = collect(&mut rx, 8).await;
        assert!(
            report.result.expect("the job ran").stopped,
            "it still answers"
        );
    }

    #[tokio::test]
    async fn the_fallback_runs_where_the_program_is_not_installed() {
        let mut job = background(5, "echo first", 1 << 20);
        job.fallback = Some(crate::core::event::JobFallback {
            program: "guru-test-no-such-program".to_string(),
            command: "echo fallback".to_string(),
        });
        let report = run_background(job.clone()).await;
        assert_eq!(report.fallback, Some(true));
        assert_eq!(report.outputs.concat(), "fallback\n");
        // A program that runs keeps the job's own command.
        job.fallback = Some(crate::core::event::JobFallback {
            program: "sh".to_string(),
            command: "echo fallback".to_string(),
        });
        let report = run_background(job).await;
        assert_eq!(report.fallback, Some(false));
        assert_eq!(report.outputs.concat(), "first\n");
    }

    #[tokio::test]
    async fn stopping_all_jobs_hands_over_tasks_that_end_once_their_processes_die() {
        // Review finding M-6: the editor exited without waiting for the jobs' tasks.
        let dir = tempfile::tempdir().expect("temporary directory");
        let pid_file = dir.path().join("pid");
        let (tx, mut rx) = mpsc::channel(16);
        let mut jobs = BackgroundJobs::new(local(), tx.clone());
        jobs.start(background(
            21,
            &format!("echo $$ > '{}'; exec sleep 600", pid_file.display()),
            1 << 20,
        ));
        let mut runner = JobRunner::new(local(), tx);
        runner.start(captured(22, "exec sleep 600", None, 1 << 20));
        let mut pid = String::new();
        for _ in 0..200 {
            pid = std::fs::read_to_string(&pid_file).unwrap_or_default();
            if pid.ends_with('\n') {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let pid = pid.trim().to_string();
        assert!(!pid.is_empty(), "the job started");
        let mut tasks = jobs.stop_all();
        tasks.extend(runner.stop_all());
        assert_eq!(tasks.len(), 2);
        assert!(jobs.stop_all().is_empty() && runner.stop_all().is_empty());
        // As at exit, nothing takes the answers.
        rx.close();
        let joined = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            futures::future::join_all(tasks),
        )
        .await
        .expect("the tasks end");
        assert!(joined.iter().all(Result::is_ok));
        assert!(
            is_dead(&pid),
            "the job's process died before its task ended"
        );
    }

    /// Writes an executable shell script `name` into `dir` and returns its path.
    fn script(dir: &std::path::Path, name: &str, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script written");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("script made executable");
        path.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn the_program_is_looked_for_once_per_environment() {
        // Review finding M-1: `rg --version` ran before every `:grep`.
        let dir = tempfile::tempdir().expect("temporary directory");
        let count = dir.path().join("count");
        let program = script(
            dir.path(),
            "probed",
            &format!("echo run >> '{}'", count.display()),
        );
        let (tx, mut rx) = mpsc::channel(4);
        let mut jobs = BackgroundJobs::new(local(), tx);
        for id in [11, 12] {
            let mut job = background(id, "echo first", 1 << 20);
            job.fallback = Some(crate::core::event::JobFallback {
                program: program.clone(),
                command: "echo fallback".to_string(),
            });
            jobs.start(job);
            let report = collect(&mut rx, id).await;
            assert_eq!(report.fallback, Some(false));
        }
        let runs = std::fs::read_to_string(&count).expect("the program ran");
        assert_eq!(runs.lines().count(), 1, "looked for once");
    }

    #[tokio::test]
    async fn stopping_a_job_while_its_program_is_looked_for_ends_it_at_once() {
        // Review finding M-1: the check could not be stopped, and held the job up to its
        // time limit.
        let dir = tempfile::tempdir().expect("temporary directory");
        let pid_file = dir.path().join("pid");
        let program = script(
            dir.path(),
            "slow",
            &format!("echo $$ > '{}'; exec sleep 600", pid_file.display()),
        );
        let (tx, mut rx) = mpsc::channel(4);
        let mut jobs = BackgroundJobs::new(local(), tx);
        let mut job = background(13, "echo ran", 1 << 20);
        job.fallback = Some(crate::core::event::JobFallback {
            program,
            command: "echo fallback".to_string(),
        });
        jobs.start(job);
        let mut pid = String::new();
        for _ in 0..200 {
            pid = std::fs::read_to_string(&pid_file).unwrap_or_default();
            if pid.ends_with('\n') {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let pid = pid.trim().to_string();
        assert!(!pid.is_empty(), "the check started");
        let stopped_at = std::time::Instant::now();
        jobs.stop(13);
        let report = collect(&mut rx, 13).await;
        assert!(
            stopped_at.elapsed() < PROBE_TIMEOUT / 2,
            "stopped at once: {:?}",
            stopped_at.elapsed()
        );
        assert!(report.result.expect("it ends").stopped);
        assert!(report.outputs.is_empty(), "the command never ran");
        assert!(
            wait_until_dead(&pid).await,
            "the check's process was killed"
        );
    }

    #[tokio::test]
    async fn a_background_job_runs_in_its_directory_and_reports_a_missing_shell() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let path = dir.path().canonicalize().expect("canonical path");
        let mut job = background(6, "pwd", 1 << 20);
        job.cwd = EnvPath::new(path.to_string_lossy().into_owned()).ok();
        let report = run_background(job.clone()).await;
        assert_eq!(report.outputs.concat(), format!("{}\n", path.display()));
        job.shell = "guru-test-no-such-shell".to_string();
        let report = run_background(job).await;
        assert!(report.result.is_err(), "{:?}", report.result);
        assert_eq!(report.fallback, None);
    }
}
