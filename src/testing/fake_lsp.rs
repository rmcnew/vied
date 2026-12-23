//! A fake language server (plan M5.2) that speaks JSON-RPC over [`MemoryEnv`]'s process
//! pipes.
//!
//! It answers `initialize` with the capabilities it is given, `shutdown` with `null`, and other
//! requests from a script of replies for each method (`null` once the script runs out). It
//! keeps its own copy of each open document, applying `didOpen` and `didChange` in the
//! encoding it chose, records every message it receives, and sends the notifications and
//! requests a test pushes. Tests check the copies against the buffers.
//!
//! [`MemoryEnv`]: super::MemoryEnv

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt;
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::Notify;

use super::memory_env::{ProcessHandler, ProcessIo};
use crate::core::lsp::position::{PositionEncoding, from_lsp};
use crate::core::text::{Edit, Text, Transaction};
use crate::lsp::jsonrpc::{Message, RequestId, ResponseError, read_body};

/// How the fake answers a request.
#[derive(Debug, Clone, PartialEq)]
pub enum FakeReply {
    /// With this result.
    Result(Value),
    /// With this error.
    Error {
        /// The JSON-RPC error code.
        code: i64,
        /// The message.
        message: String,
    },
    /// Never.
    Silence,
    /// By exiting with this code.
    Exit(i32),
}

#[derive(Debug, Default)]
struct FakeState {
    capabilities: Value,
    encoding: PositionEncoding,
    replies: HashMap<String, VecDeque<FakeReply>>,
    received: Vec<(String, Value)>,
    responses: Vec<(RequestId, Result<Value, ResponseError>)>,
    documents: HashMap<String, (i64, Text)>,
    outgoing: VecDeque<Message>,
    stderr: Vec<u8>,
    starts: usize,
}

/// A fake language server; clones share their state.
#[derive(Debug, Clone, Default)]
pub struct FakeServer {
    state: Arc<Mutex<FakeState>>,
    wake: Arc<Notify>,
}

impl FakeServer {
    /// A server that offers incremental synchronization and UTF-8 positions.
    #[must_use]
    pub fn new() -> Self {
        let server = Self::default();
        server.set_capabilities(json!({
            "positionEncoding": "utf-8",
            "textDocumentSync": { "openClose": true, "change": 2, "save": { "includeText": false } },
        }));
        server
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the capabilities `initialize` answers with; their `positionEncoding` decides how
    /// the fake counts columns.
    pub fn set_capabilities(&self, capabilities: Value) {
        let encoding = match capabilities.get("positionEncoding").and_then(Value::as_str) {
            Some("utf-8") => PositionEncoding::Utf8,
            _ => PositionEncoding::Utf16,
        };
        let mut state = self.lock();
        state.capabilities = capabilities;
        state.encoding = encoding;
    }

    /// Adds a reply to the script of `method`.
    pub fn reply(&self, method: &str, reply: FakeReply) {
        self.lock()
            .replies
            .entry(method.to_string())
            .or_default()
            .push_back(reply);
    }

    /// Writes `text` to standard error when the server starts.
    pub fn set_stderr(&self, text: &[u8]) {
        self.lock().stderr = text.to_vec();
    }

    /// Sends a message to the client: a notification or a request.
    pub fn send(&self, message: Message) {
        self.lock().outgoing.push_back(message);
        self.wake.notify_one();
    }

    /// The messages received so far: method and parameters.
    #[must_use]
    pub fn received(&self) -> Vec<(String, Value)> {
        self.lock().received.clone()
    }

    /// The methods received so far, in order.
    #[must_use]
    pub fn methods(&self) -> Vec<String> {
        self.lock()
            .received
            .iter()
            .map(|(m, _)| m.clone())
            .collect()
    }

    /// The responses the client sent to the fake's requests.
    #[must_use]
    pub fn responses(&self) -> Vec<(RequestId, Result<Value, ResponseError>)> {
        self.lock().responses.clone()
    }

    /// The fake's copy of a document and its version.
    #[must_use]
    pub fn document(&self, uri: &str) -> Option<(i64, String)> {
        self.lock()
            .documents
            .get(uri)
            .map(|(v, t)| (*v, t.contents()))
    }

    /// How many times the server has been started.
    #[must_use]
    pub fn starts(&self) -> usize {
        self.lock().starts
    }

    /// The process handler to give [`MemoryEnv::serve_process`](super::MemoryEnv::serve_process).
    #[must_use]
    pub fn handler(&self) -> ProcessHandler {
        let server = self.clone();
        Arc::new(move |io| {
            let server = server.clone();
            async move { server.run(io).await }.boxed()
        })
    }

    async fn run(self, io: ProcessIo) -> i32 {
        let ProcessIo {
            stdin,
            mut stdout,
            mut stderr,
            ..
        } = io;
        let early = {
            let mut state = self.lock();
            state.starts += 1;
            std::mem::take(&mut state.stderr)
        };
        if !early.is_empty() {
            let _ = stderr.write_all(&early).await;
            let _ = stderr.flush().await;
        }
        let mut reader = BufReader::new(stdin);
        loop {
            if !self.flush_outgoing(&mut stdout).await {
                return 1;
            }
            // The read stays pinned while pushed messages go out: dropping it in the middle
            // of a message would lose the bytes it has taken.
            let body = {
                let read = read_body(&mut reader, 64 << 20);
                tokio::pin!(read);
                loop {
                    tokio::select! {
                        body = &mut read => break body,
                        () = self.wake.notified() => {
                            if !self.flush_outgoing(&mut stdout).await {
                                return 1;
                            }
                        }
                    }
                }
            };
            let Ok(Some(body)) = body else {
                return 0;
            };
            let Ok(message) = Message::parse(&body) else {
                continue;
            };
            match message {
                Message::Request { id, method, params } => {
                    self.lock().received.push((method.clone(), params));
                    let reply = self.reply_for(&method);
                    let result = match reply {
                        FakeReply::Result(value) => Ok(value),
                        FakeReply::Error { code, message } => Err(ResponseError {
                            code,
                            message,
                            data: None,
                        }),
                        FakeReply::Silence => continue,
                        FakeReply::Exit(code) => return code,
                    };
                    let response = Message::Response {
                        id: Some(id),
                        result,
                    };
                    if stdout.write_all(&response.frame()).await.is_err() {
                        return 1;
                    }
                }
                Message::Notification { method, params } => {
                    self.apply(&method, &params);
                    self.lock().received.push((method.clone(), params));
                    if method == "exit" {
                        return 0;
                    }
                }
                Message::Response { id, result } => {
                    if let Some(id) = id {
                        self.lock().responses.push((id, result));
                    }
                }
            }
        }
    }

    /// Writes the messages a test pushed; returns `false` if the client is gone.
    async fn flush_outgoing(&self, stdout: &mut tokio::io::DuplexStream) -> bool {
        let pending: Vec<Message> = self.lock().outgoing.drain(..).collect();
        for message in pending {
            if stdout.write_all(&message.frame()).await.is_err() {
                return false;
            }
        }
        stdout.flush().await.is_ok()
    }

    fn reply_for(&self, method: &str) -> FakeReply {
        let mut state = self.lock();
        if let Some(reply) = state.replies.get_mut(method).and_then(VecDeque::pop_front) {
            return reply;
        }
        match method {
            "initialize" => FakeReply::Result(json!({
                "capabilities": state.capabilities.clone(),
                "serverInfo": { "name": "fake", "version": "1" },
            })),
            _ => FakeReply::Result(Value::Null),
        }
    }

    /// Applies a document notification to the fake's copies.
    fn apply(&self, method: &str, params: &Value) {
        let uri = params
            .pointer("/textDocument/uri")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let version = params
            .pointer("/textDocument/version")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let mut state = self.lock();
        let encoding = state.encoding;
        match method {
            "textDocument/didOpen" => {
                let text = params
                    .pointer("/textDocument/text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                state.documents.insert(uri, (version, Text::from(text)));
            }
            "textDocument/didChange" => {
                let Some((current, text)) = state.documents.get_mut(&uri) else {
                    return;
                };
                *current = version;
                let changes = params
                    .get("contentChanges")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for change in changes {
                    let new = change
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let range: Option<lsp_types::Range> = change
                        .get("range")
                        .and_then(|r| serde_json::from_value(r.clone()).ok());
                    match range {
                        None => *text = Text::from(new),
                        Some(range) => apply_range(text, range, new, encoding),
                    }
                }
            }
            "textDocument/didClose" => {
                state.documents.remove(&uri);
            }
            _ => {}
        }
    }
}

/// Applies one ranged change to a copy; a change that does not fit leaves the copy marked
/// as wrong, so that the test comparing it fails.
fn apply_range(text: &mut Text, range: lsp_types::Range, new: &str, encoding: PositionEncoding) {
    let start = from_lsp(text, range.start, encoding)
        .ok()
        .and_then(|p| text.position_to_byte(p).ok());
    let end = from_lsp(text, range.end, encoding)
        .ok()
        .and_then(|p| text.position_to_byte(p).ok());
    match (start, end) {
        (Some(start), Some(end)) if start <= end => {
            if text
                .apply(&Transaction::single(Edit::new(start..end, new)))
                .is_err()
            {
                *text = Text::from("<change did not apply>");
            }
        }
        _ => *text = Text::from("<change out of range>"),
    }
}
