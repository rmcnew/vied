//! The event loop (design §4.3).
//!
//! One task owns the [`Editor`]. The loop waits on terminal input, service results, timers,
//! and signals; drains the events that are already available within a time budget, so a burst
//! of keys is handled as one batch without starving input; feeds them to the core; dispatches
//! the effects without waiting on any service; and draws at most once per batch and frame
//! interval. Time comes from `tokio::time`, so tests can pause it.
//!
//! A shell command that needs the terminal (`:!`, `:shell`, `K`) and `CTRL-Z` are the
//! exceptions: the loop hands the terminal over and waits until it has it back (design §8.5),
//! as Vim does. Meanwhile the editor is not on the screen, and services wait in their bounded
//! channels.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

use super::dispatch::Dispatcher;
use crate::core::editor::Editor;
use crate::core::event::{
    Effect, Event, ExitStatus, ServiceMessage, ShellJob, ShellMode, ShellOutcome, ShutdownReason,
    TerminalEvent,
};

/// How long one batch of events may take before the loop draws and looks for input again.
const BATCH_BUDGET: Duration = Duration::from_millis(8);
/// How many service messages one iteration takes, so input stays responsive.
const SERVICE_BUDGET: usize = 64;
/// The shortest time between two frames.
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// The most events the loop takes from its channels before handling them. The channels are
/// bounded, so while the loop is behind, their senders wait instead of the queue growing
/// without limit.
const PENDING_LIMIT: usize = 1024;

/// Something the editor can be drawn on: the terminal, or a test double.
pub trait Screen {
    /// Draws the editor.
    ///
    /// # Errors
    ///
    /// Returns the I/O error if drawing fails, for example because the terminal is gone.
    fn draw(&mut self, editor: &Editor) -> io::Result<()>;

    /// Writes an escape sequence that is not drawn, such as OSC 52, between frames.
    ///
    /// # Errors
    ///
    /// Returns the I/O error if writing fails.
    fn write_sequence(&mut self, sequence: &str) -> io::Result<()> {
        let _ = sequence;
        Ok(())
    }

    /// Hands the terminal to a shell command whose mode is [`ShellMode::Terminal`], waits for
    /// it, and takes the terminal back (design §8.5). A screen that is not a terminal refuses.
    ///
    /// # Errors
    ///
    /// Returns a message for the user if the command could not be run.
    fn run_in_terminal<'a>(
        &'a mut self,
        job: &'a ShellJob,
    ) -> BoxFuture<'a, Result<ShellOutcome, String>> {
        let _ = job;
        Box::pin(async { Err("guru: there is no terminal to hand to a command".to_string()) })
    }

    /// Hands the terminal back to the shell that started guru and stops the process until it
    /// is continued (`CTRL-Z`); then takes the terminal back. A screen that is not a terminal
    /// does nothing.
    fn suspend(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

impl<B: ratatui::backend::Backend + io::Write> Screen for ratatui::Terminal<B> {
    fn draw(&mut self, editor: &Editor) -> io::Result<()> {
        ratatui::Terminal::draw(self, |frame| crate::ui::draw(frame, editor))
            .map(|_| ())
            .map_err(|e| io::Error::other(e.to_string()))
    }

    fn write_sequence(&mut self, sequence: &str) -> io::Result<()> {
        let backend = self.backend_mut();
        backend.write_all(sequence.as_bytes())?;
        io::Write::flush(backend)
    }
}

/// The channels the loop waits on.
#[derive(Debug)]
pub struct LoopChannels {
    /// Decoded terminal input; closes when the terminal goes away.
    pub input: mpsc::Receiver<TerminalEvent>,
    /// Results from services.
    pub services: mpsc::Receiver<ServiceMessage>,
    /// Termination signals.
    pub signals: mpsc::Receiver<ShutdownReason>,
}

/// Runs the editor until it exits; returns its exit status.
///
/// `startup` holds the effects of opening the initial files; they are dispatched after the
/// first frame is drawn, so services start after the user sees the editor (design §4.6).
pub async fn run(
    editor: &mut Editor,
    screen: &mut impl Screen,
    dispatcher: &mut Dispatcher,
    mut channels: LoopChannels,
    startup: Vec<Effect>,
) -> ExitStatus {
    let mut pending: VecDeque<Event> = VecDeque::new();
    let mut startup = Some(startup);
    let mut input_open = true;
    let mut dirty = true;
    let mut last_draw: Option<Instant> = None;
    let mut feedback = Vec::new();

    loop {
        dirty |= editor.take_redraw();
        let now = Instant::now();
        let frame_due = last_draw.is_none_or(|at| now >= at + FRAME_INTERVAL);
        if dirty && frame_due {
            // Highlighting what the frame shows; what had no time goes to the syntax worker.
            for effect in editor.prepare_draw() {
                if let Some(status) = dispatcher.dispatch(effect, &mut feedback) {
                    return status;
                }
            }
            if let Err(error) = screen.draw(editor) {
                tracing::warn!(%error, "drawing failed; shutting down as if the terminal hung up");
                pending.push_front(Event::Shutdown(ShutdownReason::Hangup));
            }
            last_draw = Some(now);
            dirty = false;
        }
        for sequence in dispatcher.take_terminal_writes() {
            if let Err(error) = screen.write_sequence(&sequence) {
                tracing::warn!(%error, "could not write to the terminal");
            }
        }
        // Requests that waited for room in the journal writer's queue go as it drains, not
        // only when the next one is made (review M9 M-5).
        dispatcher.flush_persist_backlog();
        if let Some(effects) = startup.take() {
            for effect in effects {
                let mut out = Outlet {
                    editor: &mut *editor,
                    dispatcher: &mut *dispatcher,
                    signals: &mut channels.signals,
                    feedback: &mut feedback,
                };
                if let Some(status) = carry_out(effect, screen, &mut out).await {
                    return status;
                }
            }
            pending.extend(feedback.drain(..));
        }

        if pending.is_empty() {
            let redraw_at = if dirty {
                last_draw.map(|at| at + FRAME_INTERVAL)
            } else {
                None
            };
            tokio::select! {
                biased;
                event = channels.input.recv(), if input_open => match event {
                    Some(event) => pending.push_back(Event::Terminal(event)),
                    None => {
                        input_open = false;
                        pending.push_back(Event::Shutdown(ShutdownReason::Hangup));
                    }
                },
                Some(reason) = channels.signals.recv() => pending.push_back(Event::Shutdown(reason)),
                Some(message) = channels.services.recv() => pending.push_back(Event::Service(message)),
                Some(id) = dispatcher.next_timer(), if dispatcher.has_timers() => {
                    pending.push_back(Event::Timer(id));
                }
                () = sleep_until(redraw_at.unwrap_or(now)), if redraw_at.is_some() => {}
                () = sleep_until(now + super::dispatch::BACKLOG_RETRY),
                    if dispatcher.has_persist_backlog() => {}
                else => pending.push_back(Event::Shutdown(ShutdownReason::Hangup)),
            }
        }

        let started = Instant::now();
        take_available(&mut pending, &mut channels, &mut input_open, started);

        while let Some(event) = pending.pop_front() {
            for effect in editor.handle(event) {
                let mut out = Outlet {
                    editor: &mut *editor,
                    dispatcher: &mut *dispatcher,
                    signals: &mut channels.signals,
                    feedback: &mut feedback,
                };
                if let Some(status) = carry_out(effect, screen, &mut out).await {
                    return status;
                }
            }
            pending.extend(feedback.drain(..));
            if started.elapsed() >= BATCH_BUDGET {
                break;
            }
        }
        if let Some(status) = editor.exit_status() {
            return status;
        }
    }
}

/// What carrying out an effect may use besides the screen.
struct Outlet<'a> {
    editor: &'a mut Editor,
    dispatcher: &'a mut Dispatcher,
    signals: &'a mut mpsc::Receiver<ShutdownReason>,
    feedback: &'a mut Vec<Event>,
}

/// Carries out one effect: the dispatcher's, except for handing the terminal over, which the
/// loop waits for. Returns the exit status for [`Effect::Exit`], or for a signal that ended
/// guru while a command had the terminal.
async fn carry_out(
    effect: Effect,
    screen: &mut impl Screen,
    out: &mut Outlet<'_>,
) -> Option<ExitStatus> {
    match effect {
        Effect::RunShell(job) if matches!(job.mode, ShellMode::Terminal { .. }) => {
            // SIGTERM and SIGHUP end guru while a command has the terminal, as they do
            // otherwise. Dropping the handoff kills the command; the terminal is restored as
            // guru exits, and nothing is drawn before.
            let result = tokio::select! {
                result = screen.run_in_terminal(&job) => result,
                Some(reason) = out.signals.recv() => return Some(shut_down(reason, out)),
            };
            out.feedback.push(Event::Service(ServiceMessage::ShellDone {
                id: job.id,
                result,
            }));
            None
        }
        Effect::Suspend => {
            screen.suspend().await;
            out.feedback.push(Event::Service(ServiceMessage::Resumed));
            None
        }
        effect => out.dispatcher.dispatch(effect, out.feedback),
    }
}

/// Gives the editor a signal that ends it and carries out what it asks for then, except
/// handing the terminal over; returns its exit status.
fn shut_down(reason: ShutdownReason, out: &mut Outlet<'_>) -> ExitStatus {
    let mut status = None;
    for effect in out.editor.handle(Event::Shutdown(reason)) {
        if matches!(effect, Effect::RunShell(_) | Effect::Suspend) {
            continue;
        }
        if let Some(exit) = out.dispatcher.dispatch(effect, out.feedback) {
            status.get_or_insert(exit);
        }
    }
    status.unwrap_or(ExitStatus::FAILURE)
}

/// Takes the events that are already available, within the time budget and while fewer than
/// [`PENDING_LIMIT`] events are waiting.
fn take_available(
    pending: &mut VecDeque<Event>,
    channels: &mut LoopChannels,
    input_open: &mut bool,
    started: Instant,
) {
    while *input_open && pending.len() < PENDING_LIMIT && started.elapsed() < BATCH_BUDGET {
        match channels.input.try_recv() {
            Ok(event) => pending.push_back(Event::Terminal(event)),
            Err(mpsc::error::TryRecvError::Empty) => break,
            Err(mpsc::error::TryRecvError::Disconnected) => {
                *input_open = false;
                pending.push_back(Event::Shutdown(ShutdownReason::Hangup));
            }
        }
    }
    for _ in 0..SERVICE_BUDGET {
        if pending.len() >= PENDING_LIMIT {
            break;
        }
        match channels.services.try_recv() {
            Ok(message) => pending.push_back(Event::Service(message)),
            Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::{Buffer, FileMetadata, LoadState};
    use crate::core::clock::ManualClock;
    use crate::core::editor::EditorConfig;
    use crate::core::event::LoadedFile;
    use crate::core::keymap::{NotationContext, parse_keys};
    use crate::core::location::{EnvPath, Location};
    use crate::core::text::Text;
    use crate::files::FileRequest;
    use std::sync::Arc;

    #[derive(Debug, Default)]
    struct CountingScreen {
        draws: usize,
    }

    impl Screen for CountingScreen {
        fn draw(&mut self, _editor: &Editor) -> io::Result<()> {
            self.draws += 1;
            Ok(())
        }
    }

    struct Harness {
        editor: Editor,
        input: mpsc::Sender<TerminalEvent>,
        /// Keeps the service channel open, as the real file service does.
        _services: mpsc::Sender<ServiceMessage>,
        _signals: mpsc::Sender<ShutdownReason>,
        files: mpsc::Receiver<FileRequest>,
        channels: Option<LoopChannels>,
        dispatcher: Dispatcher,
    }

    fn harness(file_queue: usize) -> Harness {
        let (input, input_rx) = mpsc::channel(1024);
        let (services, services_rx) = mpsc::channel(64);
        let (signals, signals_rx) = mpsc::channel(4);
        let (files_tx, files) = mpsc::channel(file_queue);
        Harness {
            editor: Editor::new(EditorConfig::default(), Arc::new(ManualClock::default())),
            input,
            _services: services,
            _signals: signals,
            files,
            channels: Some(LoopChannels {
                input: input_rx,
                services: services_rx,
                signals: signals_rx,
            }),
            dispatcher: Dispatcher::new(files_tx),
        }
    }

    async fn send_keys(input: &mpsc::Sender<TerminalEvent>, notation: &str) {
        for key in parse_keys(notation, NotationContext::default()).expect("valid notation") {
            input
                .send(TerminalEvent::Key(key))
                .await
                .expect("loop is listening");
        }
    }

    fn location(name: &str) -> Location {
        Location::local(EnvPath::new(name).expect("absolute path"))
    }

    #[tokio::test(start_paused = true)]
    async fn a_burst_of_keys_is_one_batch_and_at_most_one_more_frame() {
        let mut h = harness(8);
        let startup = h.editor.open(vec![location("/f")]);
        let text = (0..100)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let file = LoadedFile {
            text: Text::from(text.as_str()),
            metadata: FileMetadata::default(),
            bytes: 0,
        };
        let buffer = match startup.first() {
            Some(Effect::LoadFile { buffer, .. }) => *buffer,
            other => panic!("unexpected startup effects {other:?}"),
        };
        // Input is preferred over service messages, so the file is loaded before the loop
        // starts; the test is about how a burst of keys is batched.
        let _ = h.editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(file),
        }));
        send_keys(&h.input, &"j".repeat(50)).await;
        send_keys(&h.input, ":q<CR>").await;
        let mut screen = CountingScreen::default();
        let channels = h.channels.take().expect("channels");
        let status = run(
            &mut h.editor,
            &mut screen,
            &mut h.dispatcher,
            channels,
            startup,
        )
        .await;
        assert_eq!(status, ExitStatus::SUCCESS);
        assert_eq!(h.editor.window().cursor().line.get(), 50);
        assert!(
            screen.draws <= 2,
            "drew {} frames for one burst",
            screen.draws
        );
        assert!(
            h.files.try_recv().is_ok(),
            "the file was requested after the first frame"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_file_queue_shows_busy_instead_of_blocking() {
        let mut h = harness(1);
        let startup = h
            .editor
            .open(vec![location("/a"), location("/b"), location("/c")]);
        // Fill the queue, so that reading the first file cannot be requested.
        let mut feedback = Vec::new();
        let _ = h.dispatcher.dispatch(
            Effect::LoadFile {
                buffer: crate::core::buffer::BufferId::default(),
                location: location("/other"),
                binary: false,
                encoding: None,
            },
            &mut feedback,
        );
        assert!(feedback.is_empty());
        drop(h.input); // then the loop shuts down as if the terminal hung up
        let mut screen = CountingScreen::default();
        let channels = h.channels.take().expect("channels");
        let status = run(
            &mut h.editor,
            &mut screen,
            &mut h.dispatcher,
            channels,
            startup,
        )
        .await;
        assert_eq!(status, ExitStatus::FAILURE);
        let message = h
            .editor
            .message()
            .map(|m| m.text().to_string())
            .unwrap_or_default();
        assert!(message.contains("busy"), "{message}");
        // No buffer waits for a read that was never requested (finding M0-1.2).
        assert_eq!(
            h.editor.current_buffer().map(Buffer::load_state),
            Some(LoadState::NotLoaded)
        );
    }

    #[tokio::test]
    async fn the_pending_queue_is_bounded() {
        let mut h = harness(1);
        let mut channels = h.channels.take().expect("channels");
        for _ in 0..10 {
            h.input
                .send(TerminalEvent::FocusGained)
                .await
                .expect("receiver alive");
        }
        let mut pending: VecDeque<Event> = (0..PENDING_LIMIT)
            .map(|_| Event::Terminal(TerminalEvent::FocusLost))
            .collect();
        let mut input_open = true;
        take_available(&mut pending, &mut channels, &mut input_open, Instant::now());
        assert_eq!(
            pending.len(),
            PENDING_LIMIT,
            "a full queue takes nothing more"
        );

        pending.truncate(PENDING_LIMIT - 3);
        take_available(&mut pending, &mut channels, &mut input_open, Instant::now());
        assert_eq!(pending.len(), PENDING_LIMIT);
        assert!(
            channels.input.try_recv().is_ok(),
            "the rest stays in the bounded channel"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_signal_shuts_down() {
        let mut h = harness(1);
        let (signals, signals_rx) = mpsc::channel(1);
        let mut channels = h.channels.take().expect("channels");
        channels.signals = signals_rx;
        signals
            .send(ShutdownReason::Terminate)
            .await
            .expect("receiver alive");
        let mut screen = CountingScreen::default();
        let status = run(
            &mut h.editor,
            &mut screen,
            &mut h.dispatcher,
            channels,
            Vec::new(),
        )
        .await;
        assert_eq!(status, ExitStatus::FAILURE);
        assert_eq!(screen.draws, 1);
    }

    /// A screen whose command keeps the terminal until it is dropped.
    #[derive(Debug, Default)]
    struct HeldScreen {
        draws: usize,
        handed_over: usize,
    }

    impl Screen for HeldScreen {
        fn draw(&mut self, _editor: &Editor) -> io::Result<()> {
            self.draws += 1;
            Ok(())
        }

        fn run_in_terminal<'a>(
            &'a mut self,
            _job: &'a ShellJob,
        ) -> BoxFuture<'a, Result<ShellOutcome, String>> {
            self.handed_over += 1;
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_signal_shuts_down_while_a_command_has_the_terminal() {
        for reason in [ShutdownReason::Terminate, ShutdownReason::Hangup] {
            let mut h = harness(1);
            let (signals, signals_rx) = mpsc::channel(1);
            let mut channels = h.channels.take().expect("channels");
            channels.signals = signals_rx;
            // Input is taken before signals, so the command starts first.
            send_keys(&h.input, ":!true<CR>").await;
            signals.send(reason).await.expect("receiver alive");
            let mut screen = HeldScreen::default();
            let status = tokio::time::timeout(
                Duration::from_secs(60),
                run(
                    &mut h.editor,
                    &mut screen,
                    &mut h.dispatcher,
                    channels,
                    Vec::new(),
                ),
            )
            .await
            .expect("guru ends although the command still has the terminal");
            assert_eq!(status, ExitStatus::FAILURE);
            assert_eq!(screen.handed_over, 1);
            // Nothing is drawn over the command's output.
            assert_eq!(screen.draws, 1);
            assert_eq!(h.editor.exit_status(), Some(ExitStatus::FAILURE));
        }
    }
}
