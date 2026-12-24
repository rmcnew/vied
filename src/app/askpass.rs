//! The askpass helper and its server (design Q1, G23, plan M7.2).
//!
//! When `ssh` needs a password, a passphrase, or a confirmation while vied connects, it runs
//! the program named by `SSH_ASKPASS`, which is vied itself: started with `VIED_ASKPASS_SOCKET`
//! and `VIED_ASKPASS_TOKEN` set, the binary runs [`helper`] instead of the editor. The helper
//! sends the prompt to the editor over a Unix socket and prints the answer for `ssh`.
//!
//! - The socket is in a private directory (mode 0700) and accepts only connections from
//!   processes of the same user, checked with the peer's credentials.
//! - Each connection attempt has a token of its own (256 random bits), and prompts are
//!   accepted only while that attempt runs: a prompt with an unknown token, or one that comes
//!   after `ssh` has finished, is refused.
//! - Answers are kept in [`Secret`]s, which wipe their memory when dropped, and are never
//!   logged or shown.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::core::event::ServiceMessage;
use crate::core::location::EnvId;
use crate::core::remote::{AskpassKind, AskpassPrompt, RemoteEvent, Secret};
use crate::env::{Askpass, AskpassTicket};

/// The variable that names the server's socket for the helper.
pub const SOCKET_VAR: &str = "VIED_ASKPASS_SOCKET";

/// The variable that carries the connection's token for the helper.
pub const TOKEN_VAR: &str = "VIED_ASKPASS_TOKEN";

/// The longest request the server reads: a prompt is a line or two.
const REQUEST_LIMIT: u64 = 16 * 1024;

/// The longest answer the helper reads.
const ANSWER_LIMIT: u64 = 64 * 1024;

/// The longest socket path: macOS allows 104 bytes.
pub const MAX_SOCKET_PATH: usize = 100;

/// How long a prompt waits for its answer; `ssh` gives up on its own before that.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(600);

/// A request from the helper: one line of JSON.
#[derive(Debug, serde::Deserialize)]
struct Request {
    token: String,
    prompt: String,
    /// `SSH_ASKPASS_PROMPT`: `confirm`, `none`, or absent for a secret.
    kind: Option<String>,
}

#[derive(Debug, serde::Serialize)]
struct RequestOut<'a> {
    token: &'a str,
    prompt: &'a str,
    kind: Option<&'a str>,
}

/// One connection attempt: its environment and the prompts it has open.
#[derive(Debug)]
struct Window {
    env: EnvId,
    prompts: Vec<u64>,
}

#[derive(Debug)]
struct Inner {
    socket: PathBuf,
    program: PathBuf,
    windows: Mutex<HashMap<String, Window>>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Option<Secret>>>>,
    next_id: AtomicU64,
    events: mpsc::Sender<ServiceMessage>,
}

impl Inner {
    fn windows(&self) -> std::sync::MutexGuard<'_, HashMap<String, Window>> {
        self.windows.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<u64, oneshot::Sender<Option<Secret>>>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells the core that a prompt is no longer wanted.
    fn closed(&self, id: u64) {
        let event = ServiceMessage::Remote(Box::new(RemoteEvent::AskpassClosed { id }));
        if self.events.try_send(event).is_err() {
            tracing::warn!(id, "could not withdraw an authentication prompt");
        }
    }
}

/// Closes a connection attempt's window when `ssh` has finished.
struct WindowGuard {
    inner: Weak<Inner>,
    token: Zeroizing<String>,
}

impl Drop for WindowGuard {
    fn drop(&mut self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let window = inner.windows().remove(self.token.as_str());
        for id in window.map(|w| w.prompts).unwrap_or_default() {
            // The helper's request ends without an answer.
            inner.pending().remove(&id);
            inner.closed(id);
        }
    }
}

/// The server that relays `ssh`'s prompts to the editor.
#[derive(Debug, Clone)]
pub struct AskpassServer {
    inner: Arc<Inner>,
}

impl AskpassServer {
    /// Listens on `socket`, which must be in a private directory, and runs the helper as
    /// `program` (vied's own binary). Prompts go to `events`; the server stops with `cancel`.
    ///
    /// # Errors
    ///
    /// Returns the I/O error if the socket cannot be made.
    pub fn start(
        socket: PathBuf,
        program: PathBuf,
        events: mpsc::Sender<ServiceMessage>,
        cancel: CancellationToken,
    ) -> std::io::Result<(Self, JoinHandle<()>)> {
        if socket.as_os_str().len() > MAX_SOCKET_PATH {
            return Err(std::io::Error::other(format!(
                "the socket path {} is too long",
                socket.display()
            )));
        }
        // A socket left by a vied that crashed with the same process id.
        match std::fs::symlink_metadata(&socket) {
            Ok(meta) if std::os::unix::fs::FileTypeExt::is_socket(&meta.file_type()) => {
                std::fs::remove_file(&socket)?;
            }
            Ok(_) => {
                return Err(std::io::Error::other(format!(
                    "{} is not a socket",
                    socket.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let listener = UnixListener::bind(&socket)?;
        let inner = Arc::new(Inner {
            socket,
            program,
            windows: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            events,
        });
        let task = tokio::spawn(serve(listener, Arc::clone(&inner), cancel));
        Ok((Self { inner }, task))
    }

    /// Hands the user's answer to the prompt `id` to its helper; `None` cancels it.
    pub fn answer(&self, id: u64, answer: Option<Secret>) {
        if let Some(reply) = self.inner.pending().remove(&id) {
            let _ = reply.send(answer);
        }
    }

    /// The socket's path, removed when vied exits.
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.inner.socket
    }
}

impl Askpass for AskpassServer {
    fn begin(&self, env: &EnvId) -> Option<AskpassTicket> {
        let token = match random_token() {
            Ok(token) => token,
            Err(error) => {
                tracing::warn!(%error, "no random token for the askpass helper");
                return None;
            }
        };
        self.inner.windows().insert(
            token.as_str().to_owned(),
            Window {
                env: env.clone(),
                prompts: Vec::new(),
            },
        );
        let vars: Vec<(OsString, OsString)> = vec![
            ("SSH_ASKPASS".into(), self.inner.program.clone().into()),
            // Also without a display, and when `ssh` has a terminal (OpenSSH 8.4).
            ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
            (SOCKET_VAR.into(), self.inner.socket.clone().into()),
            (TOKEN_VAR.into(), token.as_str().into()),
        ];
        Some(AskpassTicket::new(
            vars,
            Box::new(WindowGuard {
                inner: Arc::downgrade(&self.inner),
                token,
            }),
        ))
    }
}

/// 32 random bytes from the system, as hex.
fn random_token() -> std::io::Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    std::fs::File::open("/dev/urandom")?.read_exact(bytes.as_mut())?;
    let mut token = Zeroizing::new(String::with_capacity(64));
    for byte in bytes.iter() {
        use std::fmt::Write as _;
        let _ = write!(token, "{byte:02x}");
    }
    Ok(token)
}

/// Accepts the helper's connections until cancelled, then removes the socket.
async fn serve(listener: UnixListener, inner: Arc<Inner>, cancel: CancellationToken) {
    loop {
        let accepted = tokio::select! {
            () = cancel.cancelled() => break,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((stream, _)) => {
                let inner = Arc::clone(&inner);
                let cancel = cancel.child_token();
                tokio::spawn(async move {
                    tokio::select! {
                        () = cancel.cancelled() => {}
                        () = handle(stream, &inner) => {}
                    }
                });
            }
            Err(error) => {
                tracing::warn!(%error, "the askpass server could not accept a connection");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
    let _ = tokio::fs::remove_file(&inner.socket).await;
}

/// Serves one prompt: checks the peer and the token, asks the core, and replies.
async fn handle(stream: UnixStream, inner: &Arc<Inner>) {
    let same_user = stream
        .peer_cred()
        .is_ok_and(|cred| cred.uid() == rustix::process::geteuid().as_raw());
    if !same_user {
        tracing::warn!("refused an askpass connection from another user");
        return;
    }
    let (read, mut write) = stream.into_split();
    let mut line = Zeroizing::new(String::new());
    let mut read = BufReader::new(read).take(REQUEST_LIMIT);
    if read.read_line(&mut line).await.is_err() {
        return;
    }
    let Ok(request) = serde_json::from_str::<Request>(line.trim_end()) else {
        let _ = write.write_all(b"n").await;
        return;
    };
    let token = Zeroizing::new(request.token);
    let kind = match request.kind.as_deref() {
        Some("confirm") => AskpassKind::Confirm,
        Some("none") => AskpassKind::Notice,
        _ => AskpassKind::Secret,
    };
    let id = inner.next_id.fetch_add(1, Ordering::Relaxed);
    let (reply, answer) = oneshot::channel();
    let env = {
        let mut windows = inner.windows();
        windows.get_mut(token.as_str()).map(|window| {
            window.prompts.push(id);
            inner.pending().insert(id, reply);
            window.env.clone()
        })
    };
    let Some(env) = env else {
        tracing::warn!("refused an askpass prompt outside a connection attempt");
        let _ = write.write_all(b"n").await;
        return;
    };
    let prompt = AskpassPrompt {
        id,
        env,
        text: request.prompt,
        kind,
    };
    if inner
        .events
        .send(ServiceMessage::Remote(Box::new(RemoteEvent::Askpass(
            prompt,
        ))))
        .await
        .is_err()
    {
        return;
    }
    // A notice is shown until `ssh` ends the helper; the others wait for the user.
    let mut gone = [0u8; 1];
    let answered = tokio::select! {
        answer = tokio::time::timeout(ANSWER_TIMEOUT, answer) => answer.ok().and_then(Result::ok),
        _ = read.read(&mut gone) => None,
    };
    // Still pending unless the attempt ended, which withdrew the prompt already.
    let pending = inner.pending().remove(&id).is_some();
    if let Some(window) = inner.windows().get_mut(token.as_str()) {
        window.prompts.retain(|p| *p != id);
    }
    match answered {
        Some(Some(secret)) => {
            let _ = write.write_all(b"y").await;
            let _ = write.write_all(secret.expose().as_bytes()).await;
            let _ = write.shutdown().await;
        }
        Some(None) => {
            let _ = write.write_all(b"n").await;
        }
        None if pending => inner.closed(id),
        None => {}
    }
}

/// The helper: sends `prompt` to the editor's server and prints the answer for `ssh`.
/// `kind` is `SSH_ASKPASS_PROMPT`. Runs in a process of its own, without a runtime, so its
/// calls block.
///
/// Returns success with the answer printed, or failure if the prompt was cancelled or refused,
/// which makes `ssh` stop asking.
#[must_use]
pub fn helper(socket: &Path, token: &str, prompt: &str, kind: Option<&str>) -> ExitCode {
    match ask(socket, token, prompt, kind) {
        Ok(Some(answer)) => {
            let mut stdout = std::io::stdout().lock();
            let printed = stdout
                .write_all(answer.as_bytes())
                .and_then(|()| stdout.write_all(b"\n"))
                .and_then(|()| stdout.flush());
            if printed.is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Ok(None) => ExitCode::FAILURE,
        Err(error) => {
            let message = format!("vied askpass: {error}");
            eprintln!("{}", crate::ui::sanitize_lines(&message));
            ExitCode::FAILURE
        }
    }
}

/// Sends one request and reads the answer: `y` and the answer, or `n`.
fn ask(
    socket: &Path,
    token: &str,
    prompt: &str,
    kind: Option<&str>,
) -> std::io::Result<Option<Zeroizing<String>>> {
    let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
    let mut request = Zeroizing::new(serde_json::to_vec(&RequestOut {
        token,
        prompt,
        kind,
    })?);
    request.push(b'\n');
    stream.write_all(&request)?;
    let mut reply = Zeroizing::new(Vec::with_capacity(1024));
    stream.take(ANSWER_LIMIT).read_to_end(&mut reply)?;
    match reply.split_first() {
        Some((b'y', answer)) => {
            let text = std::str::from_utf8(answer)
                .map_err(|_| std::io::Error::other("the answer is not UTF-8"))?;
            Ok(Some(Zeroizing::new(text.to_owned())))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        server: AskpassServer,
        events: mpsc::Receiver<ServiceMessage>,
        _dir: tempfile::TempDir,
        cancel: CancellationToken,
    }

    fn start() -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("a.sock");
        let (tx, events) = mpsc::channel(8);
        let cancel = CancellationToken::new();
        let (server, _task) =
            AskpassServer::start(socket, PathBuf::from("/bin/vied"), tx, cancel.clone())
                .expect("starts");
        Fixture {
            server,
            events,
            _dir: dir,
            cancel,
        }
    }

    fn token_of(ticket: &AskpassTicket) -> String {
        ticket
            .vars()
            .iter()
            .find(|(k, _)| k == TOKEN_VAR)
            .and_then(|(_, v)| v.to_str())
            .expect("token")
            .to_owned()
    }

    async fn prompt_of(events: &mut mpsc::Receiver<ServiceMessage>) -> AskpassPrompt {
        match events.recv().await {
            Some(ServiceMessage::Remote(event)) => match *event {
                RemoteEvent::Askpass(prompt) => prompt,
                other => panic!("unexpected {other:?}"),
            },
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_prompt_inside_the_window_gets_the_users_answer() {
        let mut f = start();
        let env: EnvId = "ssh://h".parse().expect("env");
        let ticket = f.server.begin(&env).expect("ticket");
        let token = token_of(&ticket);
        let socket = f.server.socket().to_path_buf();
        let asked = tokio::task::spawn_blocking(move || {
            ask(&socket, &token, "Password: ", None).map(|a| a.map(|s| s.as_str().to_owned()))
        });
        let prompt = prompt_of(&mut f.events).await;
        assert_eq!(
            (prompt.env, prompt.text, prompt.kind),
            (env, "Password: ".to_owned(), AskpassKind::Secret)
        );
        f.server.answer(
            prompt.id,
            Some(Secret::new(Zeroizing::new("hunter2".to_owned()))),
        );
        let answer = asked.await.expect("joins").expect("asks");
        assert_eq!(answer.as_deref(), Some("hunter2"));
        f.cancel.cancel();
    }

    #[tokio::test]
    async fn a_cancelled_prompt_fails_the_helper() {
        let mut f = start();
        let env: EnvId = "ssh://h".parse().expect("env");
        let ticket = f.server.begin(&env).expect("ticket");
        let token = token_of(&ticket);
        let socket = f.server.socket().to_path_buf();
        let asked = tokio::task::spawn_blocking(move || {
            ask(&socket, &token, "Allow? ", Some("confirm")).map(|a| a.is_some())
        });
        let prompt = prompt_of(&mut f.events).await;
        assert_eq!(prompt.kind, AskpassKind::Confirm);
        f.server.answer(prompt.id, None);
        assert!(!asked.await.expect("joins").expect("asks"));
    }

    #[tokio::test]
    async fn a_wrong_token_is_refused_without_asking() {
        let mut f = start();
        let env: EnvId = "ssh://h".parse().expect("env");
        let _ticket = f.server.begin(&env).expect("ticket");
        let socket = f.server.socket().to_path_buf();
        let asked = tokio::task::spawn_blocking(move || {
            ask(&socket, &"0".repeat(64), "Password: ", None).map(|a| a.is_some())
        })
        .await
        .expect("joins")
        .expect("asks");
        assert!(!asked);
        assert!(f.events.try_recv().is_err(), "the core was not asked");
    }

    #[tokio::test]
    async fn prompts_after_the_connection_attempt_are_refused() {
        let mut f = start();
        let env: EnvId = "ssh://h".parse().expect("env");
        let ticket = f.server.begin(&env).expect("ticket");
        let token = token_of(&ticket);
        drop(ticket);
        let socket = f.server.socket().to_path_buf();
        let asked = tokio::task::spawn_blocking(move || {
            ask(&socket, &token, "Password: ", None).map(|a| a.is_some())
        })
        .await
        .expect("joins")
        .expect("asks");
        assert!(!asked);
        assert!(f.events.try_recv().is_err());
    }

    #[tokio::test]
    async fn ending_the_attempt_withdraws_its_open_prompts() {
        let mut f = start();
        let env: EnvId = "ssh://h".parse().expect("env");
        let ticket = f.server.begin(&env).expect("ticket");
        let token = token_of(&ticket);
        let socket = f.server.socket().to_path_buf();
        let asked = tokio::task::spawn_blocking(move || {
            ask(&socket, &token, "Password: ", None).map(|a| a.is_some())
        });
        let prompt = prompt_of(&mut f.events).await;
        drop(ticket);
        match f.events.recv().await {
            Some(ServiceMessage::Remote(event)) => {
                assert_eq!(*event, RemoteEvent::AskpassClosed { id: prompt.id });
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(!asked.await.expect("joins").expect("asks"));
    }

    #[test]
    fn tokens_are_long_and_differ() {
        let a = random_token().expect("token");
        let b = random_token().expect("token");
        assert_eq!(a.len(), 64);
        assert_ne!(*a, *b);
    }
}
