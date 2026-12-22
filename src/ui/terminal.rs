//! The terminal session and the terminal input task (design §4.3, §8.5; AGENTS §8.4).

use std::io::{self, Write, stdout};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange, EventStream,
};
use crossterm::execute;
use futures::StreamExt;
use ratatui::DefaultTerminal;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::input::decode_event;
use crate::core::event::TerminalEvent;
use crate::core::keymap::KeyInput;

/// Takes over the terminal: raw mode, the alternate screen, bracketed paste, and focus events.
///
/// Uses `ratatui::try_init()`, which also installs a panic hook that restores the terminal, so
/// vied's own panic hook must be installed first (design §4.6).
///
/// # Errors
///
/// Returns the I/O error if the terminal cannot be set up; the caller should then call
/// [`leave`] to undo any partial setup.
pub fn enter() -> io::Result<DefaultTerminal> {
    let terminal = ratatui::try_init()?;
    execute!(stdout(), EnableBracketedPaste, EnableFocusChange)?;
    Ok(terminal)
}

/// Gives the terminal back: undoes everything [`enter`] did.
///
/// Every step is attempted even if an earlier one fails, because after SIGHUP the terminal is
/// usually gone (`EIO`, `ENOTTY`) and the caller must still finish shutting down.
///
/// # Errors
///
/// Returns the first error, after attempting every step.
pub fn leave() -> io::Result<()> {
    let modes = disable_modes();
    let restore = ratatui::try_restore();
    modes.and(restore)
}

/// Turns off bracketed paste, focus events, mouse reporting, and the keyboard protocol, and
/// gives the cursor its default shape (see [`super::chrome`]); also called from the panic
/// hook, because ratatui's hook only leaves raw mode and the alternate screen.
///
/// # Errors
///
/// Returns the I/O error if writing to the terminal fails.
pub fn disable_modes() -> io::Result<()> {
    let mut out = stdout();
    out.write_all(super::chrome::emergency_release().as_bytes())?;
    execute!(out, DisableBracketedPaste, DisableFocusChange)
}

/// Takes the terminal over again after [`leave`], when a program it was handed to has ended or
/// vied was continued after `CTRL-Z` (design §8.5). Unlike [`enter`], it installs no second
/// panic hook; the caller redraws the whole screen.
///
/// # Errors
///
/// Returns the first I/O error, after attempting every step.
pub fn resume() -> io::Result<()> {
    let raw = crossterm::terminal::enable_raw_mode();
    let modes = execute!(
        stdout(),
        crossterm::terminal::EnterAlternateScreen,
        EnableBracketedPaste,
        EnableFocusChange
    );
    raw.and(modes)
}

/// Discards the input typed while another program had the terminal, which was meant for that
/// program. Call it with no [`InputTask`] running, in raw mode; it never waits for input.
pub fn discard_input() {
    while crossterm::event::poll(std::time::Duration::ZERO).unwrap_or(false) {
        if crossterm::event::read().is_err() {
            break;
        }
    }
}

/// Waits for one key, in raw mode with no [`InputTask`] running: the answer to "Press ENTER or
/// type command to continue". Returns `None` if the terminal fails or goes away.
pub async fn read_key() -> Option<KeyInput> {
    let mut stream = EventStream::new();
    while let Some(event) = stream.next().await {
        let Ok(event) = event else {
            return None;
        };
        if let Some(TerminalEvent::Key(key)) = decode_event(event) {
            return Some(key);
        }
    }
    None
}

/// Reads terminal input and forwards it to the event loop.
///
/// It owns crossterm's `EventStream`, so stopping it is what releases the terminal's input
/// before another program uses the terminal (design §8.5). On `<C-c>` it also sets the shared
/// interrupt flag at once, so that a long-running command can stop before the loop sees the
/// key (design §4.8).
#[derive(Debug)]
pub struct InputTask {
    handle: JoinHandle<()>,
    cancel: CancellationToken,
}

impl InputTask {
    /// Starts reading input. The channel closes if the terminal fails or goes away.
    #[must_use]
    pub fn spawn(events: mpsc::Sender<TerminalEvent>, interrupt: Arc<AtomicBool>) -> Self {
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let handle = tokio::spawn(async move {
            let mut stream = EventStream::new();
            loop {
                let next = tokio::select! {
                    biased;
                    () = token.cancelled() => break,
                    next = stream.next() => next,
                };
                match next {
                    Some(Ok(event)) => {
                        let Some(event) = decode_event(event) else {
                            continue;
                        };
                        if event == TerminalEvent::Key(KeyInput::ctrl('c')) {
                            interrupt.store(true, Ordering::SeqCst);
                        }
                        if events.send(event).await.is_err() {
                            break;
                        }
                    }
                    Some(Err(error)) => {
                        tracing::warn!(%error, "terminal input failed");
                        break;
                    }
                    None => break,
                }
            }
        });
        Self { handle, cancel }
    }

    /// Stops reading input and waits for the task to finish.
    pub async fn stop(self) {
        self.cancel.cancel();
        if let Err(error) = self.handle.await {
            tracing::warn!(%error, "terminal input task ended abnormally");
        }
    }
}
