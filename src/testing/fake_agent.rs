//! A fake ACP agent (plan M8.5) that speaks newline-delimited JSON-RPC over [`MemoryEnv`]'s
//! process pipes.
//!
//! It answers `initialize` and `session/new` with what it is given, other requests from a
//! script of replies for each method (`null` once the script runs out), and runs a script of
//! steps for each `session/prompt`: notifications it sends, requests it sends and waits for,
//! a wait for `session/cancel`, and the answer that ends the turn. It records every message
//! it receives and every response to its requests, and sends the messages a test pushes.
//!
//! [`MemoryEnv`]: super::MemoryEnv

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt;
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::Notify;

use super::fake_lsp::FakeReply;
use super::memory_env::{ProcessHandler, ProcessIo};
use crate::acp::transport::{frame, read_line};
use crate::lsp::jsonrpc::{Message, RequestId, ResponseError};

/// The id of the session the fake opens unless told otherwise.
pub const FAKE_SESSION: &str = "fake-session";

/// One step of a turn.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnStep {
    /// Sends a notification: method and parameters.
    Notify(String, Value),
    /// Sends a request and waits for its response: method and parameters.
    Request(String, Value),
    /// Waits for `session/cancel`, then ends the turn with `cancelled`.
    WaitForCancel,
    /// Ends the turn with this stop reason.
    End(String),
    /// Ends the turn with an error.
    Fail(i64, String),
    /// Exits with this code.
    Exit(i32),
    /// Writes these bytes to standard output as they are.
    Raw(Vec<u8>),
}

impl TurnStep {
    /// A `session/update` notification of the fake session.
    #[must_use]
    pub fn update(update: Value) -> Self {
        Self::Notify(
            "session/update".into(),
            json!({ "sessionId": FAKE_SESSION, "update": update }),
        )
    }

    /// A chunk of the agent's message.
    #[must_use]
    pub fn say(text: &str) -> Self {
        Self::update(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text },
        }))
    }

    /// A request about the fake session: `params` gets its `sessionId`.
    #[must_use]
    pub fn ask(method: &str, mut params: Value) -> Self {
        if let Some(object) = params.as_object_mut() {
            object.insert("sessionId".into(), json!(FAKE_SESSION));
        }
        Self::Request(method.into(), params)
    }
}

#[derive(Debug, Default)]
struct FakeState {
    initialize: Value,
    replies: HashMap<String, VecDeque<FakeReply>>,
    turns: VecDeque<Vec<TurnStep>>,
    received: Vec<(String, Value)>,
    responses: Vec<(String, Result<Value, ResponseError>)>,
    outgoing: VecDeque<Message>,
    /// Messages sent before the reply to a method, as `session/load` replays a conversation.
    preludes: HashMap<String, Vec<Message>>,
    stderr: Vec<u8>,
    starts: usize,
    args: Vec<Vec<String>>,
}

/// A fake agent; clones share their state.
#[derive(Debug, Clone, Default)]
pub struct FakeAgent {
    state: Arc<Mutex<FakeState>>,
    wake: Arc<Notify>,
}

/// The turn being run.
struct Turn {
    id: RequestId,
    steps: VecDeque<TurnStep>,
    /// The request it waits for the response to, with its method, or the cancellation.
    waiting: Option<Waiting>,
}

enum Waiting {
    Response(i64, String),
    Cancel,
}

impl FakeAgent {
    /// An agent of ACP version 1 that takes embedded context and offers no sign-in.
    #[must_use]
    pub fn new() -> Self {
        let agent = Self::default();
        agent.set_initialize(json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": false,
                "promptCapabilities": { "embeddedContext": true },
            },
            "authMethods": [],
            "agentInfo": { "name": "fake-agent", "version": "1.0" },
        }));
        agent
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets what `initialize` answers.
    pub fn set_initialize(&self, response: Value) {
        self.lock().initialize = response;
    }

    /// Adds a reply to the script of `method`.
    pub fn reply(&self, method: &str, reply: FakeReply) {
        self.lock()
            .replies
            .entry(method.to_string())
            .or_default()
            .push_back(reply);
    }

    /// Sends `messages` before each reply to `method`, as an agent replays a conversation
    /// with `session/update` notifications before it answers `session/load`.
    pub fn before_reply(&self, method: &str, messages: Vec<Message>) {
        self.lock().preludes.insert(method.to_string(), messages);
    }

    /// Adds the steps of the next turn; a turn without steps of its own ends at once with
    /// `end_turn`.
    pub fn turn(&self, steps: Vec<TurnStep>) {
        self.lock().turns.push_back(steps);
    }

    /// Writes `text` to standard error when the agent starts.
    pub fn set_stderr(&self, text: &[u8]) {
        self.lock().stderr = text.to_vec();
    }

    /// Sends a message to the client.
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

    /// The responses to the fake's requests, with the method of each request.
    #[must_use]
    pub fn responses(&self) -> Vec<(String, Result<Value, ResponseError>)> {
        self.lock().responses.clone()
    }

    /// How many times the agent has been started.
    #[must_use]
    pub fn starts(&self) -> usize {
        self.lock().starts
    }

    /// The arguments of each start.
    #[must_use]
    pub fn args(&self) -> Vec<Vec<String>> {
        self.lock().args.clone()
    }

    /// The process handler to give [`MemoryEnv::serve_process`](super::MemoryEnv::serve_process).
    #[must_use]
    pub fn handler(&self) -> ProcessHandler {
        let agent = self.clone();
        Arc::new(move |io| {
            let agent = agent.clone();
            async move { agent.run(io).await }.boxed()
        })
    }

    async fn run(self, io: ProcessIo) -> i32 {
        let ProcessIo {
            args,
            stdin,
            mut stdout,
            mut stderr,
            ..
        } = io;
        let early = {
            let mut state = self.lock();
            state.starts += 1;
            state.args.push(args);
            std::mem::take(&mut state.stderr)
        };
        if !early.is_empty() {
            let _ = stderr.write_all(&early).await;
            let _ = stderr.flush().await;
        }
        let mut reader = BufReader::new(stdin);
        let mut turn: Option<Turn> = None;
        let mut next_id = 0_i64;
        loop {
            // The turn runs until it waits for something.
            while let Some(current) = turn.as_mut() {
                if current.waiting.is_some() {
                    break;
                }
                let step = current
                    .steps
                    .pop_front()
                    .unwrap_or_else(|| TurnStep::End("end_turn".into()));
                let message = match step {
                    TurnStep::Notify(method, params) => Message::Notification { method, params },
                    TurnStep::Request(method, params) => {
                        next_id += 1;
                        current.waiting = Some(Waiting::Response(next_id, method.clone()));
                        Message::Request {
                            id: RequestId::Number(next_id),
                            method,
                            params,
                        }
                    }
                    TurnStep::WaitForCancel => {
                        current.waiting = Some(Waiting::Cancel);
                        continue;
                    }
                    TurnStep::End(reason) => {
                        let id = current.id.clone();
                        turn = None;
                        Message::Response {
                            id: Some(id),
                            result: Ok(json!({ "stopReason": reason })),
                        }
                    }
                    TurnStep::Fail(code, message) => {
                        let id = current.id.clone();
                        turn = None;
                        Message::Response {
                            id: Some(id),
                            result: Err(ResponseError {
                                code,
                                message,
                                data: None,
                            }),
                        }
                    }
                    TurnStep::Exit(code) => return code,
                    TurnStep::Raw(bytes) => {
                        if stdout.write_all(&bytes).await.is_err() {
                            return 1;
                        }
                        continue;
                    }
                };
                if stdout.write_all(&frame(&message)).await.is_err() {
                    return 1;
                }
            }
            if !self.flush_outgoing(&mut stdout).await {
                return 1;
            }
            // The read stays pinned while pushed messages go out: dropping it in the middle
            // of a line would lose the bytes it has taken.
            let line = {
                let read = read_line(&mut reader, 64 << 20);
                tokio::pin!(read);
                loop {
                    tokio::select! {
                        line = &mut read => break line,
                        () = self.wake.notified() => {
                            if !self.flush_outgoing(&mut stdout).await {
                                return 1;
                            }
                        }
                    }
                }
            };
            let Ok(Some(line)) = line else {
                return 0;
            };
            let Ok(message) = Message::parse(&line) else {
                continue;
            };
            match message {
                Message::Request { id, method, params } => {
                    self.lock().received.push((method.clone(), params));
                    if method == "session/prompt" {
                        let steps = self.lock().turns.pop_front().unwrap_or_default();
                        turn = Some(Turn {
                            id,
                            steps: steps.into(),
                            waiting: None,
                        });
                        continue;
                    }
                    let prelude = self.lock().preludes.get(&method).cloned();
                    for message in prelude.unwrap_or_default() {
                        if stdout.write_all(&frame(&message)).await.is_err() {
                            return 1;
                        }
                    }
                    let result = match self.reply_for(&method) {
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
                    if stdout.write_all(&frame(&response)).await.is_err() {
                        return 1;
                    }
                }
                Message::Notification { method, params } => {
                    self.lock().received.push((method.clone(), params));
                    let cancelled = method == "session/cancel"
                        && turn
                            .as_ref()
                            .is_some_and(|t| matches!(t.waiting, Some(Waiting::Cancel)));
                    if cancelled && let Some(current) = turn.take() {
                        let response = Message::Response {
                            id: Some(current.id),
                            result: Ok(json!({ "stopReason": "cancelled" })),
                        };
                        if stdout.write_all(&frame(&response)).await.is_err() {
                            return 1;
                        }
                    }
                }
                Message::Response { id, result } => {
                    let Some(current) = turn.as_mut() else {
                        continue;
                    };
                    if let (Some(RequestId::Number(n)), Some(Waiting::Response(want, method))) =
                        (id, current.waiting.as_ref())
                        && n == *want
                    {
                        self.lock().responses.push((method.clone(), result));
                        current.waiting = None;
                    }
                }
            }
        }
    }

    /// Writes the messages a test pushed; returns `false` if the client is gone.
    async fn flush_outgoing(&self, stdout: &mut tokio::io::DuplexStream) -> bool {
        let pending: Vec<Message> = self.lock().outgoing.drain(..).collect();
        for message in pending {
            if stdout.write_all(&frame(&message)).await.is_err() {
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
            "initialize" => FakeReply::Result(state.initialize.clone()),
            "session/new" => FakeReply::Result(json!({ "sessionId": FAKE_SESSION })),
            _ => FakeReply::Result(Value::Null),
        }
    }
}
