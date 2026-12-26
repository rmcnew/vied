//! The clipboard service (design §6.5, D23).
//!
//! The system clipboard is reached through `arboard`, whose calls block (an X11 or Wayland
//! round trip, or a wait for the selection owner), so the service owns the clipboard on a
//! blocking thread and talks to the event loop only through channels. A write that fails is
//! reported back, and the editor then sends the text through the terminal with OSC 52.

use std::sync::mpsc as std_mpsc;

use tokio::sync::mpsc;

use crate::core::event::{ClipboardSelection, ClipboardText, ServiceMessage};

/// A request for the clipboard service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardRequest {
    /// Put text on the clipboard.
    Set {
        /// The selection.
        selection: ClipboardSelection,
        /// The text.
        text: ClipboardText,
    },
    /// Read the clipboard; the reply is [`ServiceMessage::ClipboardText`].
    Get {
        /// The selection.
        selection: ClipboardSelection,
        /// The number of the read, returned with the answer.
        request: u64,
    },
}

/// Why the clipboard could not be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClipboardError {
    /// No clipboard is reachable (no display server, or it refused).
    #[error("the clipboard is not available: {reason}")]
    Unavailable {
        /// What the clipboard library reported.
        reason: String,
    },
    /// The clipboard holds no text.
    #[error("the clipboard holds no text")]
    Empty,
}

/// Access to a system clipboard. Calls may block.
pub trait ClipboardBackend: Send {
    /// Reads the text of `selection`.
    ///
    /// # Errors
    ///
    /// Returns [`ClipboardError`] if the clipboard cannot be read or holds no text.
    fn get(&mut self, selection: ClipboardSelection) -> Result<String, ClipboardError>;

    /// Sets the text of `selection`.
    ///
    /// # Errors
    ///
    /// Returns [`ClipboardError::Unavailable`] if the clipboard cannot be written.
    fn set(&mut self, selection: ClipboardSelection, text: &str) -> Result<(), ClipboardError>;
}

/// The system clipboard through `arboard`, connected on first use.
#[derive(Default)]
pub struct SystemClipboard {
    clipboard: Option<arboard::Clipboard>,
}

impl std::fmt::Debug for SystemClipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemClipboard")
            .field("connected", &self.clipboard.is_some())
            .finish()
    }
}

impl SystemClipboard {
    fn clipboard(&mut self) -> Result<&mut arboard::Clipboard, ClipboardError> {
        if self.clipboard.is_none() {
            self.clipboard = Some(arboard::Clipboard::new().map_err(unavailable)?);
        }
        self.clipboard.as_mut().ok_or(ClipboardError::Empty)
    }
}

fn unavailable(error: arboard::Error) -> ClipboardError {
    match error {
        arboard::Error::ContentNotAvailable => ClipboardError::Empty,
        other => ClipboardError::Unavailable {
            reason: other.to_string(),
        },
    }
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "android", target_os = "emscripten"))
))]
fn linux_kind(selection: ClipboardSelection) -> arboard::LinuxClipboardKind {
    match selection {
        ClipboardSelection::Clipboard => arboard::LinuxClipboardKind::Clipboard,
        ClipboardSelection::Primary => arboard::LinuxClipboardKind::Primary,
    }
}

impl ClipboardBackend for SystemClipboard {
    fn get(&mut self, selection: ClipboardSelection) -> Result<String, ClipboardError> {
        let clipboard = self.clipboard()?;
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "android", target_os = "emscripten"))
        ))]
        {
            use arboard::GetExtLinux;
            clipboard
                .get()
                .clipboard(linux_kind(selection))
                .text()
                .map_err(unavailable)
        }
        #[cfg(not(all(
            unix,
            not(any(target_os = "macos", target_os = "android", target_os = "emscripten"))
        )))]
        {
            // Systems without a primary selection use the clipboard for both.
            let _ = selection;
            clipboard.get_text().map_err(unavailable)
        }
    }

    fn set(&mut self, selection: ClipboardSelection, text: &str) -> Result<(), ClipboardError> {
        let clipboard = self.clipboard()?;
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "android", target_os = "emscripten"))
        ))]
        {
            use arboard::SetExtLinux;
            clipboard
                .set()
                .clipboard(linux_kind(selection))
                .text(text)
                .map_err(unavailable)
        }
        #[cfg(not(all(
            unix,
            not(any(target_os = "macos", target_os = "android", target_os = "emscripten"))
        )))]
        {
            let _ = selection;
            clipboard.set_text(text).map_err(unavailable)
        }
    }
}

/// Starts the clipboard service on a thread of its own and returns the sender for its
/// requests. The thread ends when the sender is dropped.
///
/// # Errors
///
/// Returns the I/O error if the thread could not be started.
pub fn spawn(
    mut backend: Box<dyn ClipboardBackend>,
    replies: mpsc::Sender<ServiceMessage>,
) -> std::io::Result<(
    std_mpsc::SyncSender<ClipboardRequest>,
    std::thread::JoinHandle<()>,
)> {
    let (sender, requests) = std_mpsc::sync_channel::<ClipboardRequest>(QUEUE);
    let handle = std::thread::Builder::new()
        .name("guru-clipboard".to_string())
        .spawn(move || serve(backend.as_mut(), &requests, &replies))?;
    Ok((sender, handle))
}

/// How many clipboard requests may wait.
pub const QUEUE: usize = 16;

/// Answers requests until the request channel closes.
pub fn serve(
    backend: &mut dyn ClipboardBackend,
    requests: &std_mpsc::Receiver<ClipboardRequest>,
    replies: &mpsc::Sender<ServiceMessage>,
) {
    while let Ok(request) = requests.recv() {
        let reply = match request {
            ClipboardRequest::Get { selection, request } => {
                let text = match backend.get(selection) {
                    Ok(text) => Some(ClipboardText::new(text)),
                    Err(error) => {
                        tracing::info!(%error, "could not read the clipboard");
                        None
                    }
                };
                ServiceMessage::ClipboardText {
                    selection,
                    request,
                    text,
                }
            }
            ClipboardRequest::Set { selection, text } => {
                match backend.set(selection, text.as_str()) {
                    Ok(()) => continue,
                    Err(error) => {
                        tracing::info!(%error, "could not set the clipboard");
                        ServiceMessage::ClipboardWriteFailed { selection, text }
                    }
                }
            }
        };
        if replies.blocking_send(reply).is_err() {
            return;
        }
    }
}

/// A clipboard held in memory, for tests.
#[derive(Debug, Default, Clone)]
pub struct MemoryClipboard {
    clipboard: Option<String>,
    primary: Option<String>,
    /// Every call fails, as when no display server is reachable.
    pub unavailable: bool,
}

impl ClipboardBackend for MemoryClipboard {
    fn get(&mut self, selection: ClipboardSelection) -> Result<String, ClipboardError> {
        if self.unavailable {
            return Err(ClipboardError::Unavailable {
                reason: "no display".to_string(),
            });
        }
        let slot = match selection {
            ClipboardSelection::Clipboard => &self.clipboard,
            ClipboardSelection::Primary => &self.primary,
        };
        slot.clone().ok_or(ClipboardError::Empty)
    }

    fn set(&mut self, selection: ClipboardSelection, text: &str) -> Result<(), ClipboardError> {
        if self.unavailable {
            return Err(ClipboardError::Unavailable {
                reason: "no display".to_string(),
            });
        }
        let slot = match selection {
            ClipboardSelection::Clipboard => &mut self.clipboard,
            ClipboardSelection::Primary => &mut self.primary,
        };
        *slot = Some(text.to_string());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_service_reads_back_what_it_wrote() {
        let (replies, mut received) = mpsc::channel(4);
        let (sender, handle) =
            spawn(Box::new(MemoryClipboard::default()), replies).expect("thread starts");
        sender
            .send(ClipboardRequest::Set {
                selection: ClipboardSelection::Clipboard,
                text: ClipboardText::new("copied"),
            })
            .expect("service runs");
        sender
            .send(ClipboardRequest::Get {
                selection: ClipboardSelection::Clipboard,
                request: 7,
            })
            .expect("service runs");
        let reply = received.recv().await.expect("a reply");
        // The answer carries the number of the read it answers.
        assert_eq!(
            reply,
            ServiceMessage::ClipboardText {
                selection: ClipboardSelection::Clipboard,
                request: 7,
                text: Some(ClipboardText::new("copied")),
            }
        );
        drop(sender);
        handle.join().expect("thread ends");
    }

    #[tokio::test]
    async fn failed_writes_are_reported_for_the_terminal_fallback() {
        let (replies, mut received) = mpsc::channel(4);
        let backend = MemoryClipboard {
            unavailable: true,
            ..MemoryClipboard::default()
        };
        let (sender, handle) = spawn(Box::new(backend), replies).expect("thread starts");
        sender
            .send(ClipboardRequest::Set {
                selection: ClipboardSelection::Primary,
                text: ClipboardText::new("x"),
            })
            .expect("service runs");
        let reply = received.recv().await.expect("a reply");
        assert!(matches!(reply, ServiceMessage::ClipboardWriteFailed { .. }));
        drop(sender);
        handle.join().expect("thread ends");
    }
}
