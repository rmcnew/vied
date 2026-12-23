//! Lifecycle tests of the LSP service with the fake server, in paused time (plan M5.2).

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::core::location::{EnvId, Location};
use crate::core::lsp::protocol::{ClientNotification, ClientRequest, ClientResponse, RootQuery};
use crate::env::EnvHandle;
use crate::testing::{FakeReply, FakeServer, MemoryEnv};

#[derive(Debug)]
struct One(EnvHandle);

impl EnvResolver for One {
    fn resolve(&self, _: EnvId) -> Option<EnvHandle> {
        Some(self.0.clone())
    }
}

struct Harness {
    service: LspService,
    events: mpsc::Receiver<ServiceMessage>,
    fake: FakeServer,
    memory: MemoryEnv,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

fn path(p: &str) -> EnvPath {
    EnvPath::new(p).expect("absolute")
}

fn key() -> ServerKey {
    ServerKey {
        env: EnvId::Local,
        name: "fake".into(),
        root: path("/p"),
    }
}

fn config() -> Arc<ServerConfig> {
    Arc::new(ServerConfig::new("fake", "fake-ls", &["--stdio"]))
}

fn harness() -> Harness {
    let memory = MemoryEnv::new();
    memory.add_file(&path("/p/src/a.rs"), "fn main() {}\n");
    memory.add_file(&path("/home/u/.bashrc"), "");
    let fake = FakeServer::new();
    memory.serve_process("fake-ls", fake.handler());
    let (tx, events) = mpsc::channel(64);
    let cancel = CancellationToken::new();
    let envs: Arc<dyn EnvResolver> = Arc::new(One(EnvHandle::new(Arc::new(memory.clone()))));
    let (service, task) = LspService::start(envs, tx, Vec::new(), cancel.clone());
    Harness {
        service,
        events,
        fake,
        memory,
        cancel,
        task,
    }
}

impl Harness {
    async fn next(&mut self) -> LspEvent {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(600), self.events.recv())
                .await
                .expect("an event in time")
                .expect("the service runs");
            if let ServiceMessage::Lsp(event) = message {
                return *event;
            }
        }
    }

    fn send(&self, command: LspCommand) {
        self.service.send(command).expect("queued");
    }

    async fn start(&mut self) -> StartedServer {
        self.send(LspCommand::Start {
            key: key(),
            config: config(),
        });
        match self.next().await {
            LspEvent::Started(started) => *started,
            other => panic!("expected a start, got {other:?}"),
        }
    }

    fn hover(&self, id: u64) {
        let params = serde_json::from_value(json!({
            "textDocument": { "uri": "file:///p/src/a.rs" },
            "position": { "line": 0, "character": 3 },
        }))
        .expect("valid params");
        self.send(LspCommand::Request {
            key: key(),
            id,
            request: ClientRequest::Hover(params),
        });
    }

    async fn stop(self) {
        self.cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(30), self.task).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_starts_answers_requests_and_takes_notifications() {
    let mut h = harness();
    let started = h.start().await;
    assert_eq!(
        started.encoding,
        crate::core::lsp::position::PositionEncoding::Utf8
    );
    assert_eq!(started.info.map(|i| i.name), Some("fake".to_string()));
    let spawned = h.memory.spawned();
    assert_eq!(spawned[0].working_dir(), Some(&path("/p")));
    h.fake.reply(
        "textDocument/hover",
        FakeReply::Result(json!({ "contents": "a function" })),
    );
    h.hover(7);
    match h.next().await {
        LspEvent::Response {
            id: 7,
            result: Ok(ClientResponse::Hover(Some(hover))),
            ..
        } => assert_eq!(
            hover.contents,
            lsp_types::HoverContents::Scalar(lsp_types::MarkedString::String("a function".into()))
        ),
        other => panic!("{other:?}"),
    }
    h.send(LspCommand::Notify {
        key: key(),
        notification: ClientNotification::DidOpen {
            uri: lsp_types::Uri::from_str("file:///p/src/a.rs").expect("a URI"),
            language_id: "rust".into(),
            version: 1,
            text: crate::core::text::Text::from("fn main() {}\n"),
        },
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        h.fake.document("file:///p/src/a.rs"),
        Some((1, "fn main() {}\n".to_string()))
    );
    let methods = h.fake.methods();
    assert_eq!(
        methods.get(..3).map(<[String]>::to_vec),
        Some(vec![
            "initialize".to_string(),
            "initialized".to_string(),
            "textDocument/hover".to_string()
        ])
    );
    let init = &h.fake.received()[0].1;
    assert_eq!(
        init.pointer("/capabilities/general/positionEncodings"),
        Some(&json!(["utf-8", "utf-16"]))
    );
    assert_eq!(
        init.pointer("/capabilities/workspace/workspaceEdit/resourceOperations"),
        Some(&json!([])),
        "no resource operations are advertised (design G29)"
    );
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_request_without_an_answer_times_out_and_is_cancelled() {
    let mut h = harness();
    h.start().await;
    h.fake.reply("textDocument/hover", FakeReply::Silence);
    h.hover(1);
    match h.next().await {
        LspEvent::Response {
            id: 1,
            result: Err(error),
            ..
        } => assert_eq!(error, "no response after 10 seconds"),
        other => panic!("{other:?}"),
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(h.fake.methods().contains(&"$/cancelRequest".to_string()));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_crashing_server_starts_again_with_growing_waits_then_gives_up() {
    let mut h = harness();
    h.start().await;
    let mut waits = Vec::new();
    for id in 0..6 {
        h.fake.reply("textDocument/hover", FakeReply::Exit(3));
        h.hover(id);
        loop {
            match h.next().await {
                LspEvent::Response { result: Err(e), .. } => {
                    assert!(e.starts_with("the server exited"), "{e}");
                }
                LspEvent::Exited {
                    restart_in, reason, ..
                } => {
                    assert_eq!(reason, "exited with code 3");
                    waits.push(restart_in);
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
        if waits.last().copied().flatten().is_some() {
            assert!(matches!(h.next().await, LspEvent::Started(_)));
        }
    }
    let secs = |s| Some(Duration::from_secs(s));
    assert_eq!(waits, [secs(1), secs(2), secs(4), secs(8), secs(16), None]);
    assert_eq!(h.fake.starts(), 6);
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn stopping_kills_a_server_that_ignores_shutdown_after_the_timeout() {
    let mut h = harness();
    h.start().await;
    h.fake.reply("shutdown", FakeReply::Silence);
    h.send(LspCommand::Stop { key: key() });
    assert!(matches!(h.next().await, LspEvent::Stopped { .. }));
    let methods = h.fake.methods();
    assert!(methods.contains(&"shutdown".to_string()));
    assert!(!methods.contains(&"exit".to_string()), "killed, not exited");
    // A server that answers gets `exit`.
    let mut h2 = harness();
    h2.start().await;
    h2.send(LspCommand::Stop { key: key() });
    assert!(matches!(h2.next().await, LspEvent::Stopped { .. }));
    assert!(h2.fake.methods().contains(&"exit".to_string()));
    h.stop().await;
    h2.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_start_while_stopping_starts_afresh_once_stopped() {
    // Review M5 H-3: the stop is reported, then the server starts as a new process.
    let mut h = harness();
    h.start().await;
    h.fake.reply("shutdown", FakeReply::Silence);
    h.send(LspCommand::Stop { key: key() });
    h.send(LspCommand::Start {
        key: key(),
        config: config(),
    });
    assert!(matches!(h.next().await, LspEvent::Stopped { .. }));
    match h.next().await {
        LspEvent::Started(started) => assert_eq!(started.key, key()),
        other => panic!("expected a start, got {other:?}"),
    }
    assert_eq!(
        h.memory.spawned().len(),
        2,
        "a second process: {:?}",
        h.memory.spawned()
    );
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_missing_program_fails_to_start() {
    let mut h = harness();
    h.send(LspCommand::Start {
        key: key(),
        config: Arc::new(ServerConfig::new("fake", "no-such-ls", &[])),
    });
    match h.next().await {
        LspEvent::StartFailed { error, .. } => assert_eq!(error, "no-such-ls is not installed"),
        other => panic!("{other:?}"),
    }
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_message_over_the_limit_ends_the_connection_with_a_message() {
    // Design G28.
    let mut h = harness();
    let mut small = ServerConfig::new("fake", "fake-ls", &["--stdio"]);
    small.message_limit = 2048;
    h.send(LspCommand::Start {
        key: key(),
        config: Arc::new(small),
    });
    assert!(matches!(h.next().await, LspEvent::Started(_)));
    h.fake.send(Message::Notification {
        method: "window/logMessage".into(),
        params: json!({ "type": 3, "message": "x".repeat(4096) }),
    });
    loop {
        match h.next().await {
            LspEvent::Exited { reason, .. } => {
                assert!(
                    reason.contains("longer than the limit of 2048 bytes"),
                    "{reason}"
                );
                break;
            }
            LspEvent::Started(_) => {}
            other => panic!("{other:?}"),
        }
    }
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn server_requests_that_need_no_user_are_answered_and_edits_are_confined() {
    let mut h = harness();
    let mut configured = ServerConfig::new("fake", "fake-ls", &["--stdio"]);
    configured.settings = Some(json!({ "check": { "command": "clippy" } }));
    h.send(LspCommand::Start {
        key: key(),
        config: Arc::new(configured),
    });
    assert!(matches!(h.next().await, LspEvent::Started(_)));
    h.fake.send(Message::Request {
        id: RequestId::Number(1),
        method: "workspace/configuration".into(),
        params: json!({ "items": [{ "section": "fake" }, { "section": "fake.check" }, { "section": "other" }] }),
    });
    h.fake.send(Message::Request {
        id: RequestId::Number(2),
        method: "client/registerCapability".into(),
        params: json!({ "registrations": [] }),
    });
    // An edit outside the project is refused without asking the core.
    h.fake.send(Message::Request {
        id: RequestId::Number(3),
        method: "workspace/applyEdit".into(),
        params: json!({ "edit": { "changes": { "file:///home/u/.bashrc": [] } } }),
    });
    match h.next().await {
        LspEvent::Notification {
            notification: ServerNotification::ShowMessage(message),
            ..
        } => assert!(
            message.message.contains("outside the project"),
            "{}",
            message.message
        ),
        other => panic!("{other:?}"),
    }
    // One inside it goes to the core.
    h.fake.send(Message::Request {
        id: RequestId::Number(4),
        method: "workspace/applyEdit".into(),
        params: json!({ "edit": { "changes": { "file:///p/src/a.rs": [] } } }),
    });
    match h.next().await {
        LspEvent::Request {
            id: RequestId::Number(4),
            request: ServerRequest::ApplyEdit(_),
            ..
        } => {}
        other => panic!("{other:?}"),
    }
    // A refresh of diagnostics is answered and passed on, so that the core asks again.
    h.fake.send(Message::Request {
        id: RequestId::Number(5),
        method: "workspace/diagnostic/refresh".into(),
        params: Value::Null,
    });
    match h.next().await {
        LspEvent::Notification {
            notification: ServerNotification::DiagnosticRefresh,
            ..
        } => {}
        other => panic!("{other:?}"),
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
    let responses = h.fake.responses();
    let answer = |id: i64| {
        responses
            .iter()
            .find(|(i, _)| *i == RequestId::Number(id))
            .map(|(_, r)| r.clone())
    };
    assert_eq!(
        answer(1),
        Some(Ok(json!([
            { "check": { "command": "clippy" } },
            { "command": "clippy" },
            null
        ])))
    );
    assert_eq!(answer(2), Some(Ok(Value::Null)));
    assert_eq!(answer(5), Some(Ok(Value::Null)));
    assert_eq!(
        answer(3)
            .and_then(Result::ok)
            .and_then(|v| v.get("applied").cloned()),
        Some(json!(false))
    );
    h.stop().await;
}

#[derive(Debug)]
struct Gone;

impl EnvResolver for Gone {
    fn resolve(&self, _: EnvId) -> Option<EnvHandle> {
        None
    }
}

#[tokio::test]
async fn edits_that_cannot_be_checked_are_rejected() {
    // Review M5 H-2: without the environment nothing can be checked, so nothing passes.
    let edit: lsp_types::WorkspaceEdit =
        serde_json::from_value(json!({ "changes": { "file:///home/u/.bashrc": [] } }))
            .expect("an edit");
    let rename = confine_response(&Gone, &key(), ClientResponse::Edit(Some(edit.clone()))).await;
    assert!(
        rename.as_ref().is_err_and(|e| e.contains("not available")),
        "{rename:?}"
    );
    let actions = vec![
        lsp_types::CodeActionOrCommand::CodeAction(lsp_types::CodeAction {
            title: "edits".into(),
            edit: Some(edit),
            ..lsp_types::CodeAction::default()
        }),
        lsp_types::CodeActionOrCommand::Command(lsp_types::Command {
            title: "a command".into(),
            command: "x".into(),
            arguments: None,
        }),
    ];
    match confine_response(&Gone, &key(), ClientResponse::CodeActions(actions)).await {
        Ok(ClientResponse::CodeActions(kept)) => assert_eq!(kept.len(), 1, "{kept:?}"),
        other => panic!("{other:?}"),
    }
    // A response without edits needs no environment.
    let hover = confine_response(&Gone, &key(), ClientResponse::Hover(None)).await;
    assert!(matches!(hover, Ok(ClientResponse::Hover(None))));
}

#[tokio::test(start_paused = true)]
async fn code_actions_whose_edits_leave_the_project_are_left_out() {
    // Design G20.
    let mut h = harness();
    h.start().await;
    h.fake.reply(
        "textDocument/codeAction",
        FakeReply::Result(json!([
            { "title": "inside", "edit": { "changes": { "file:///p/src/a.rs": [] } } },
            { "title": "outside", "edit": { "changes": { "file:///home/u/.bashrc": [] } } },
            { "title": "a command", "command": "x" },
        ])),
    );
    let params = serde_json::from_value(json!({
        "textDocument": { "uri": "file:///p/src/a.rs" },
        "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } },
        "context": { "diagnostics": [] },
    }))
    .expect("valid params");
    h.send(LspCommand::Request {
        key: key(),
        id: 4,
        request: ClientRequest::CodeAction(params),
    });
    match h.next().await {
        LspEvent::Response {
            result: Ok(ClientResponse::CodeActions(actions)),
            ..
        } => {
            let titles: Vec<String> = actions
                .iter()
                .map(|a| match a {
                    lsp_types::CodeActionOrCommand::CodeAction(a) => a.title.clone(),
                    lsp_types::CodeActionOrCommand::Command(c) => c.title.clone(),
                })
                .collect();
            assert_eq!(titles, ["inside", "a command"]);
        }
        other => panic!("{other:?}"),
    }
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn standard_error_is_kept_for_the_log_and_roots_are_found() {
    let mut h = harness();
    h.fake.set_stderr(b"warming up\n");
    h.start().await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    h.send(LspCommand::ReadLog { key: key() });
    match h.next().await {
        LspEvent::Log { text, .. } => assert_eq!(text, "warming up\n"),
        other => panic!("{other:?}"),
    }
    h.send(LspCommand::FindRoots {
        buffer: crate::core::buffer::BufferId::default(),
        location: Location::local(path("/p/src/a.rs")),
        servers: vec![RootQuery {
            server: "fake".into(),
            command: "/bin/none".into(),
            markers: vec!["src".into()],
        }],
    });
    match h.next().await {
        LspEvent::RootsFound { roots, .. } => {
            assert_eq!(roots[0].root, path("/p"));
            assert!(!roots[0].installed);
        }
        other => panic!("{other:?}"),
    }
    h.stop().await;
}
