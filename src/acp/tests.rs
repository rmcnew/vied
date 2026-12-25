//! Tests of the ACP service with the fake agent, in paused time (plan M8.5): the lifecycle,
//! version checks, sign-in, prompts and cancellation, each request of an agent's, denied
//! permissions, terminals and their output limits, path confinement, and agents that exit or
//! misbehave.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::AcpService;
use crate::core::agent::config::{AgentConfig, AgentsConfig};
use crate::core::agent::protocol::{
    AgentCommand, AgentEvent, AgentRequest, PermissionKind, Place, PromptBlock, Reply, RequestId,
    SessionId, SessionUpdate, StartRequest, StopReason, TerminalSpec,
};
use crate::core::event::ServiceMessage;
use crate::core::location::{EnvId, EnvPath};
use crate::env::{EnvHandle, EnvResolver};
use crate::testing::{FAKE_SESSION, FakeAgent, FakeReply, MemoryEnv, ScriptedProcess, TurnStep};

#[derive(Debug)]
struct One(EnvHandle);

impl EnvResolver for One {
    fn resolve(&self, _: EnvId) -> Option<EnvHandle> {
        Some(self.0.clone())
    }
}

const S: SessionId = SessionId(1);

fn path(p: &str) -> EnvPath {
    EnvPath::new(p).expect("absolute")
}

struct Harness {
    service: AcpService,
    events: mpsc::Receiver<ServiceMessage>,
    fake: FakeAgent,
    memory: MemoryEnv,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

fn harness() -> Harness {
    let memory = MemoryEnv::new();
    memory.add_file(&path("/p/src/a.rs"), "one\ntwo\nthree\n");
    memory.add_file(&path("/p/.git/config"), "[core]\n");
    memory.add_file(&path("/home/u/.bashrc"), "secret\n");
    memory.add_symlink(&path("/p/link"), b"/home/u/.bashrc");
    let fake = FakeAgent::new();
    memory.serve_process("fake-agent", fake.handler());
    let (tx, events) = mpsc::channel(256);
    let cancel = CancellationToken::new();
    let envs: Arc<dyn EnvResolver> = Arc::new(One(EnvHandle::new(Arc::new(memory.clone()))));
    let (service, task) = AcpService::start(envs, tx, cancel.clone());
    Harness {
        service,
        events,
        fake,
        memory,
        cancel,
        task,
    }
}

fn config() -> AgentConfig {
    AgentConfig::new("fake", "fake-agent", &["acp"])
}

impl Harness {
    fn send(&self, command: AgentCommand) {
        self.service
            .send(command)
            .expect("the service takes the command");
    }

    fn start_with(&self, config: AgentConfig, resume: Option<&str>) {
        self.send(AgentCommand::Start {
            session: S,
            start: Box::new(StartRequest {
                config: Arc::new(config),
                env: EnvId::Local,
                root: path("/p"),
                resume: resume.map(str::to_string),
            }),
        });
    }

    async fn next(&mut self) -> AgentEvent {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(600), self.events.recv())
                .await
                .expect("an event in time")
                .expect("the service runs");
            if let ServiceMessage::Agent(event) = message {
                return *event;
            }
        }
    }

    /// Starts the agent and waits until its session is open.
    async fn started(&mut self) {
        self.start_with(config(), None);
        match self.next().await {
            AgentEvent::Started { info, .. } => {
                assert_eq!(info.session_id, FAKE_SESSION);
            }
            other => panic!("expected Started, got {other:?}"),
        }
    }

    fn prompt(&self, turn: u64, text: &str) {
        self.send(AgentCommand::Prompt {
            session: S,
            turn,
            blocks: vec![PromptBlock::Text(text.into())],
        });
    }

    /// The next request of the agent's that the core decides.
    async fn request(&mut self) -> (RequestId, AgentRequest) {
        loop {
            if let AgentEvent::Request { id, request, .. } = self.next().await {
                return (id, *request);
            }
        }
    }

    /// The result of the turn.
    async fn turn_ended(&mut self) -> Result<StopReason, String> {
        loop {
            if let AgentEvent::TurnEnded { result, .. } = self.next().await {
                return result;
            }
        }
    }

    fn reply(&self, id: RequestId, reply: Reply) {
        self.send(AgentCommand::Reply {
            session: S,
            id,
            reply,
        });
    }

    async fn stop(self) {
        self.cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(10), self.task).await;
    }
}

/// The response the fake got to its request of `method`.
fn response(fake: &FakeAgent, method: &str) -> Result<Value, crate::lsp::jsonrpc::ResponseError> {
    fake.responses()
        .into_iter()
        .rev()
        .find(|(m, _)| m == method)
        .map(|(_, r)| r)
        .expect("a response")
}

#[tokio::test(start_paused = true)]
async fn starts_initializes_and_opens_a_session() {
    let mut h = harness();
    h.start_with(config(), None);
    match h.next().await {
        AgentEvent::Started { info, .. } => {
            assert_eq!(info.name.as_deref(), Some("fake-agent 1.0"));
            assert_eq!(info.session_id, FAKE_SESSION);
            assert!(info.embedded_context);
            assert!(!info.resumed);
        }
        other => panic!("expected Started, got {other:?}"),
    }
    let received = h.fake.received();
    let (method, init) = received.first().expect("initialize");
    assert_eq!(method, "initialize");
    assert_eq!(init["protocolVersion"], json!(1));
    assert_eq!(
        init["clientCapabilities"]["fs"]["readTextFile"],
        json!(true)
    );
    assert_eq!(
        init["clientCapabilities"]["fs"]["writeTextFile"],
        json!(true)
    );
    assert_eq!(init["clientCapabilities"]["terminal"], json!(true));
    let (method, new) = received.get(1).expect("session/new");
    assert_eq!(method, "session/new");
    assert_eq!(new["cwd"], json!("/p"));
    // The agent ran in the project root, with its arguments.
    let spawned = h.memory.spawned();
    let spec = spawned.first().expect("spawned");
    assert_eq!(spec.working_dir(), Some(&path("/p")));
    assert_eq!(h.fake.args(), vec![vec!["acp".to_string()]]);
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_missing_program_names_how_to_install_it() {
    let mut h = harness();
    let claude = AgentsConfig::default()
        .get("claude")
        .map(|c| (**c).clone())
        .expect("the claude preset");
    h.start_with(claude, None);
    match h.next().await {
        AgentEvent::StartFailed { error, .. } => {
            assert!(
                error.contains("claude-agent-acp is not installed"),
                "{error}"
            );
            assert!(error.contains("npm install -g"), "{error}");
        }
        other => panic!("expected StartFailed, got {other:?}"),
    }
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn another_protocol_version_fails_the_start() {
    let mut h = harness();
    h.fake.set_initialize(json!({
        "protocolVersion": 2,
        "agentCapabilities": {},
        "authMethods": [],
    }));
    h.start_with(config(), None);
    match h.next().await {
        AgentEvent::StartFailed { error, .. } => {
            assert_eq!(
                error,
                "the agent speaks ACP version 2; vied speaks version 1"
            );
        }
        other => panic!("expected StartFailed, got {other:?}"),
    }
    // The agent is stopped.
    loop {
        if let AgentEvent::Exited { .. } = h.next().await {
            break;
        }
    }
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn an_unanswered_initialize_times_out() {
    let mut h = harness();
    h.fake.reply("initialize", FakeReply::Silence);
    let mut config = config();
    config.request_timeout = Duration::from_secs(5);
    h.start_with(config, None);
    match h.next().await {
        AgentEvent::StartFailed { error, .. } => {
            assert_eq!(error, "the agent did not answer initialize within 5 s");
        }
        other => panic!("expected StartFailed, got {other:?}"),
    }
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_prompt_streams_updates_and_ends_the_turn() {
    let mut h = harness();
    h.fake.turn(vec![
        TurnStep::say("hel"),
        TurnStep::say("lo"),
        TurnStep::update(json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": "hmm" },
        })),
        // An update this version does not know is skipped.
        TurnStep::update(json!({ "sessionUpdate": "something_new", "x": 1 })),
        TurnStep::End("end_turn".into()),
    ]);
    h.started().await;
    h.prompt(1, "hi there");
    let mut texts = Vec::new();
    let result = loop {
        match h.next().await {
            AgentEvent::Update { update, .. } => match *update {
                SessionUpdate::AgentText(text) => texts.push(format!("agent:{text}")),
                SessionUpdate::Thought(text) => texts.push(format!("thought:{text}")),
                other => panic!("unexpected update {other:?}"),
            },
            AgentEvent::TurnEnded { turn, result, .. } => {
                assert_eq!(turn, 1);
                break result;
            }
            other => panic!("unexpected event {other:?}"),
        }
    };
    assert_eq!(result, Ok(StopReason::EndTurn));
    assert_eq!(texts, ["agent:hel", "agent:lo", "thought:hmm"]);
    let (_, prompt) = h
        .fake
        .received()
        .into_iter()
        .find(|(m, _)| m == "session/prompt")
        .expect("a prompt");
    assert_eq!(prompt["sessionId"], json!(FAKE_SESSION));
    assert_eq!(
        prompt["prompt"][0],
        json!({ "type": "text", "text": "hi there" })
    );
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_second_prompt_while_one_runs_is_refused() {
    let mut h = harness();
    h.fake.turn(vec![TurnStep::WaitForCancel]);
    h.started().await;
    h.prompt(1, "one");
    h.prompt(2, "two");
    match h.next().await {
        AgentEvent::TurnEnded { turn, result, .. } => {
            assert_eq!(turn, 2);
            assert_eq!(result, Err("a turn is already running".to_string()));
        }
        other => panic!("expected TurnEnded, got {other:?}"),
    }
    h.send(AgentCommand::Cancel { session: S });
    assert_eq!(h.turn_ended().await, Ok(StopReason::Cancelled));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn cancel_sends_session_cancel_and_the_turn_ends_cancelled() {
    let mut h = harness();
    h.fake
        .turn(vec![TurnStep::say("working"), TurnStep::WaitForCancel]);
    h.started().await;
    h.prompt(1, "go");
    h.send(AgentCommand::Cancel { session: S });
    assert_eq!(h.turn_ended().await, Ok(StopReason::Cancelled));
    assert!(h.fake.methods().contains(&"session/cancel".to_string()));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_failed_prompt_ends_the_turn_with_its_error() {
    let mut h = harness();
    h.fake.turn(vec![TurnStep::Fail(
        -32603,
        "the model is overloaded".into(),
    )]);
    h.started().await;
    h.prompt(1, "go");
    assert_eq!(
        h.turn_ended().await,
        Err("the model is overloaded".to_string())
    );
    h.stop().await;
}

fn permission_request() -> TurnStep {
    TurnStep::ask(
        "session/request_permission",
        json!({
            "toolCall": { "toolCallId": "t1", "title": "Edit a.rs", "kind": "edit" },
            "options": [
                { "optionId": "yes", "name": "Allow", "kind": "allow_once" },
                { "optionId": "always", "name": "Always", "kind": "allow_always" },
                { "optionId": "no", "name": "Reject", "kind": "reject_once" },
            ],
        }),
    )
}

#[tokio::test(start_paused = true)]
async fn a_permission_request_goes_to_the_core_and_back() {
    let mut h = harness();
    h.fake
        .turn(vec![permission_request(), TurnStep::End("end_turn".into())]);
    h.started().await;
    h.prompt(1, "edit");
    let (id, request) = h.request().await;
    let AgentRequest::Permission { tool_call, options } = request else {
        panic!("expected a permission request, got {request:?}");
    };
    assert_eq!(tool_call.title.as_deref(), Some("Edit a.rs"));
    let kinds: Vec<PermissionKind> = options.iter().map(|o| o.kind).collect();
    assert_eq!(
        kinds,
        [
            PermissionKind::AllowOnce,
            PermissionKind::AllowAlways,
            PermissionKind::RejectOnce
        ]
    );
    h.reply(id, Reply::Permission(Some("yes".into())));
    assert_eq!(h.turn_ended().await, Ok(StopReason::EndTurn));
    let answer = response(&h.fake, "session/request_permission").expect("a result");
    assert_eq!(
        answer["outcome"],
        json!({ "outcome": "selected", "optionId": "yes" })
    );
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_permission_without_an_answer_is_cancelled() {
    let mut h = harness();
    h.fake
        .turn(vec![permission_request(), TurnStep::End("end_turn".into())]);
    h.started().await;
    h.prompt(1, "edit");
    let (id, _) = h.request().await;
    h.reply(id.clone(), Reply::Permission(None));
    // A second answer to the same request is not sent.
    h.reply(id, Reply::Permission(Some("yes".into())));
    assert_eq!(h.turn_ended().await, Ok(StopReason::EndTurn));
    let answer = response(&h.fake, "session/request_permission").expect("a result");
    assert_eq!(answer["outcome"], json!({ "outcome": "cancelled" }));
    assert_eq!(h.fake.responses().len(), 1);
    h.stop().await;
}

/// Asks the service where the agent's read of `file` lies.
async fn place_of(h: &mut Harness, file: &str) -> (RequestId, Place, EnvPath) {
    h.fake.turn(vec![
        TurnStep::ask("fs/read_text_file", json!({ "path": file })),
        TurnStep::End("end_turn".into()),
    ]);
    h.prompt(1, "read");
    let (id, request) = h.request().await;
    let AgentRequest::ReadFile { path, place, .. } = request else {
        panic!("expected a read, got {request:?}");
    };
    (id, place, path)
}

#[tokio::test(start_paused = true)]
async fn reads_in_the_project_are_inside() {
    let mut h = harness();
    h.started().await;
    let (id, place, read) = place_of(&mut h, "/p/src/./a.rs").await;
    assert_eq!(place, Place::Inside);
    assert_eq!(read, path("/p/src/a.rs"));
    h.reply(id, Reply::Content("two\n".into()));
    assert_eq!(h.turn_ended().await, Ok(StopReason::EndTurn));
    let answer = response(&h.fake, "fs/read_text_file").expect("a result");
    assert_eq!(answer["content"], json!("two\n"));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn reads_that_climb_out_of_the_project_are_outside() {
    let mut h = harness();
    h.started().await;
    let (_, place, read) = place_of(&mut h, "/p/src/../../home/u/.bashrc").await;
    assert_eq!(place, Place::Outside);
    assert_eq!(read, path("/home/u/.bashrc"));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn reads_through_a_link_out_of_the_project_are_outside() {
    let mut h = harness();
    h.started().await;
    let (_, place, _) = place_of(&mut h, "/p/link").await;
    assert_eq!(place, Place::Outside);
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn reads_in_git_are_protected() {
    let mut h = harness();
    h.started().await;
    let (_, place, _) = place_of(&mut h, "/p/.git/config").await;
    assert_eq!(place, Place::Protected(".git".into()));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_relative_path_is_refused() {
    let mut h = harness();
    h.fake.turn(vec![
        TurnStep::ask("fs/read_text_file", json!({ "path": "src/a.rs" })),
        TurnStep::End("end_turn".into()),
    ]);
    h.started().await;
    h.prompt(1, "read");
    assert_eq!(h.turn_ended().await, Ok(StopReason::EndTurn));
    let error = response(&h.fake, "fs/read_text_file").expect_err("refused");
    assert_eq!(error.code, crate::lsp::jsonrpc::INVALID_PARAMS);
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn the_service_reads_files_no_buffer_holds() {
    let mut h = harness();
    h.started().await;
    let (id, _, read) = place_of(&mut h, "/p/src/a.rs").await;
    h.send(AgentCommand::ReadFile {
        session: S,
        id,
        path: read,
        line: Some(2),
        limit: Some(1),
    });
    assert_eq!(h.turn_ended().await, Ok(StopReason::EndTurn));
    let answer = response(&h.fake, "fs/read_text_file").expect("a result");
    assert_eq!(answer["content"], json!("two\n"));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_read_of_a_missing_file_fails() {
    let mut h = harness();
    h.started().await;
    let (id, _, read) = place_of(&mut h, "/p/nothing.rs").await;
    h.send(AgentCommand::ReadFile {
        session: S,
        id,
        path: read,
        line: None,
        limit: None,
    });
    assert_eq!(h.turn_ended().await, Ok(StopReason::EndTurn));
    let error = response(&h.fake, "fs/read_text_file").expect_err("missing");
    assert!(
        error.message.contains("does not exist"),
        "{}",
        error.message
    );
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_refused_write_reaches_the_agent_as_an_error() {
    let mut h = harness();
    h.fake.turn(vec![
        TurnStep::ask(
            "fs/write_text_file",
            json!({ "path": "/p/src/a.rs", "content": "new\n" }),
        ),
        TurnStep::End("end_turn".into()),
    ]);
    h.started().await;
    h.prompt(1, "write");
    let (id, request) = h.request().await;
    assert_eq!(
        request,
        AgentRequest::WriteFile {
            path: path("/p/src/a.rs"),
            place: Place::Inside,
            content: "new\n".into(),
        }
    );
    h.reply(id, Reply::Error("the user refused the write".into()));
    assert_eq!(h.turn_ended().await, Ok(StopReason::EndTurn));
    let error = response(&h.fake, "fs/write_text_file").expect_err("refused");
    assert_eq!(error.message, "the user refused the write");
    // The file is as it was: the service never writes files itself.
    let file = EnvHandle::new(Arc::new(h.memory.clone()))
        .read_to_end(&path("/p/src/a.rs"), 1024)
        .await
        .expect("the file");
    assert_eq!(file, b"one\ntwo\nthree\n");
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn an_unknown_method_is_not_found() {
    let mut h = harness();
    h.fake.turn(vec![
        TurnStep::ask("fs/delete_everything", json!({})),
        TurnStep::End("end_turn".into()),
    ]);
    h.started().await;
    h.prompt(1, "go");
    assert_eq!(h.turn_ended().await, Ok(StopReason::EndTurn));
    let error = response(&h.fake, "fs/delete_everything").expect_err("unknown");
    assert_eq!(error.code, crate::lsp::jsonrpc::METHOD_NOT_FOUND);
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_request_about_another_session_is_refused() {
    let mut h = harness();
    h.fake.turn(vec![
        TurnStep::Request(
            "fs/read_text_file".into(),
            json!({ "sessionId": "other", "path": "/p/src/a.rs" }),
        ),
        TurnStep::End("end_turn".into()),
    ]);
    h.started().await;
    h.prompt(1, "go");
    assert_eq!(h.turn_ended().await, Ok(StopReason::EndTurn));
    let error = response(&h.fake, "fs/read_text_file").expect_err("refused");
    assert_eq!(error.message, "unknown session");
    h.stop().await;
}

fn terminal_steps() -> Vec<TurnStep> {
    vec![
        TurnStep::ask(
            "terminal/create",
            json!({ "command": "fake-cmd", "args": ["x"], "outputByteLimit": 1000 }),
        ),
        TurnStep::ask("terminal/wait_for_exit", json!({ "terminalId": "term-1" })),
        TurnStep::ask("terminal/output", json!({ "terminalId": "term-1" })),
        TurnStep::ask("terminal/release", json!({ "terminalId": "term-1" })),
        TurnStep::End("end_turn".into()),
    ]
}

fn script(memory: &MemoryEnv, stdout: &[u8], code: i32) {
    memory.script_process(ScriptedProcess {
        program: "fake-cmd".into(),
        args: vec!["x".into()],
        stdout: Bytes::copy_from_slice(stdout),
        stderr: Bytes::new(),
        code,
        delay: Duration::from_millis(10),
    });
}

fn spec(request: &AgentRequest, limit: usize) -> TerminalSpec {
    let AgentRequest::CreateTerminal {
        command, args, env, ..
    } = request
    else {
        panic!("expected a terminal, got {request:?}");
    };
    TerminalSpec {
        command: command.clone(),
        args: args.clone(),
        env: env.clone(),
        cwd: path("/p"),
        output_limit: limit,
    }
}

#[tokio::test(start_paused = true)]
async fn a_terminal_runs_once_the_core_allows_it() {
    let mut h = harness();
    script(&h.memory, b"out\n", 3);
    h.fake.turn(terminal_steps());
    h.started().await;
    h.prompt(1, "run");
    let (id, request) = h.request().await;
    assert_eq!(
        request,
        AgentRequest::CreateTerminal {
            command: "fake-cmd".into(),
            args: vec!["x".into()],
            env: Vec::new(),
            cwd: None,
            output_limit: Some(1000),
        }
    );
    // Nothing runs before the core says so.
    assert!(h.memory.spawned().iter().all(|s| s.program() != "fake-cmd"));
    h.send(AgentCommand::RunTerminal {
        session: S,
        id,
        terminal: Box::new(spec(&request, 1000)),
    });
    let mut output = String::new();
    let mut exit = None;
    let result = loop {
        match h.next().await {
            AgentEvent::TerminalStarted {
                terminal, command, ..
            } => {
                assert_eq!(terminal, "term-1");
                assert_eq!(command, "fake-cmd x");
            }
            AgentEvent::TerminalOutput { text, .. } => output.push_str(&text),
            AgentEvent::TerminalExited {
                status, truncated, ..
            } => exit = Some((status, truncated)),
            AgentEvent::TurnEnded { result, .. } => break result,
            other => panic!("unexpected event {other:?}"),
        }
    };
    assert_eq!(result, Ok(StopReason::EndTurn));
    assert_eq!(output, "out\n");
    assert_eq!(exit, Some(("exited with code 3".to_string(), false)));
    let created = response(&h.fake, "terminal/create").expect("created");
    assert_eq!(created["terminalId"], json!("term-1"));
    let waited = response(&h.fake, "terminal/wait_for_exit").expect("waited");
    assert_eq!(waited["exitCode"], json!(3));
    let shown = response(&h.fake, "terminal/output").expect("output");
    assert_eq!(shown["output"], json!("out\n"));
    assert_eq!(shown["truncated"], json!(false));
    assert!(response(&h.fake, "terminal/release").is_ok());
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_terminal_keeps_only_the_end_of_long_output() {
    let mut h = harness();
    script(&h.memory, b"0123456789abcdefghij", 0);
    h.fake.turn(terminal_steps());
    h.started().await;
    h.prompt(1, "run");
    let (id, request) = h.request().await;
    h.send(AgentCommand::RunTerminal {
        session: S,
        id,
        terminal: Box::new(spec(&request, 8)),
    });
    let mut truncated = None;
    loop {
        match h.next().await {
            AgentEvent::TerminalExited { truncated: t, .. } => truncated = Some(t),
            AgentEvent::TurnEnded { .. } => break,
            _ => {}
        }
    }
    assert_eq!(truncated, Some(true));
    let shown = response(&h.fake, "terminal/output").expect("output");
    assert_eq!(shown["output"], json!("cdefghij"));
    assert_eq!(shown["truncated"], json!(true));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_terminal_of_a_missing_program_fails() {
    let mut h = harness();
    h.fake.turn(vec![
        TurnStep::ask("terminal/create", json!({ "command": "nope" })),
        TurnStep::End("end_turn".into()),
    ]);
    h.started().await;
    h.prompt(1, "run");
    let (id, request) = h.request().await;
    let mut spec = spec(&request, 100);
    spec.args.clear();
    h.send(AgentCommand::RunTerminal {
        session: S,
        id,
        terminal: Box::new(spec),
    });
    assert_eq!(h.turn_ended().await, Ok(StopReason::EndTurn));
    let error = response(&h.fake, "terminal/create").expect_err("missing");
    assert!(
        error.message.contains("nope is not installed"),
        "{}",
        error.message
    );
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_exits_fails_its_turn_and_shows_its_error_output() {
    let mut h = harness();
    h.fake.set_stderr(b"panic: out of tokens\n");
    h.fake.turn(vec![TurnStep::Exit(3)]);
    h.started().await;
    h.prompt(1, "go");
    assert_eq!(h.turn_ended().await, Err("the agent exited".to_string()));
    match h.next().await {
        AgentEvent::Exited { status, stderr, .. } => {
            assert_eq!(status, "exited with code 3");
            assert!(stderr.contains("out of tokens"), "{stderr}");
        }
        other => panic!("expected Exited, got {other:?}"),
    }
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn stopping_an_agent_takes_back_its_requests() {
    let mut h = harness();
    h.fake
        .turn(vec![permission_request(), TurnStep::End("end_turn".into())]);
    h.started().await;
    h.prompt(1, "edit");
    let (id, _) = h.request().await;
    h.send(AgentCommand::Stop { session: S });
    let mut gone = Vec::new();
    let mut ended = None;
    loop {
        match h.next().await {
            AgentEvent::RequestGone { id, .. } => gone.push(id),
            AgentEvent::TurnEnded { result, .. } => ended = Some(result),
            AgentEvent::Exited { status, .. } => {
                assert_eq!(status, "stopped");
                break;
            }
            _ => {}
        }
    }
    assert_eq!(gone, [id]);
    assert_eq!(ended, Some(Err("the agent exited".to_string())));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_line_over_the_limit_stops_the_agent() {
    let mut h = harness();
    let mut line = vec![b'x'; 4096];
    line.push(b'\n');
    h.fake.turn(vec![TurnStep::Raw(line)]);
    let mut config = config();
    config.message_limit = 1024;
    h.start_with(config, None);
    assert!(matches!(h.next().await, AgentEvent::Started { .. }));
    h.prompt(1, "go");
    let status = loop {
        if let AgentEvent::Exited { status, .. } = h.next().await {
            break status;
        }
    };
    assert!(
        status.contains("longer than the limit of 1024 bytes"),
        "{status}"
    );
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn an_invalid_message_is_skipped() {
    let mut h = harness();
    h.fake.turn(vec![
        TurnStep::Raw(b"this is not json\n".to_vec()),
        TurnStep::say("still here"),
        TurnStep::End("end_turn".into()),
    ]);
    h.started().await;
    h.prompt(1, "go");
    let mut said = Vec::new();
    let result = loop {
        match h.next().await {
            AgentEvent::Update { update, .. } => said.push(*update),
            AgentEvent::TurnEnded { result, .. } => break result,
            _ => {}
        }
    };
    assert_eq!(result, Ok(StopReason::EndTurn));
    assert_eq!(said, [SessionUpdate::AgentText("still here".into())]);
    h.stop().await;
}

fn with_sign_in(fake: &FakeAgent, load: bool) {
    fake.set_initialize(json!({
        "protocolVersion": 1,
        "agentCapabilities": { "loadSession": load },
        "authMethods": [
            { "id": "login", "name": "Log in", "description": "with a browser" },
        ],
    }));
}

#[tokio::test(start_paused = true)]
async fn a_session_that_needs_a_sign_in_asks_for_one() {
    let mut h = harness();
    with_sign_in(&h.fake, false);
    h.fake.reply(
        "session/new",
        FakeReply::Error {
            code: -32000,
            message: "authentication required".into(),
        },
    );
    h.start_with(config(), None);
    match h.next().await {
        AgentEvent::AuthRequired {
            methods, command, ..
        } => {
            assert_eq!(methods.len(), 1);
            assert_eq!(methods.first().map(|m| m.id.as_str()), Some("login"));
            assert_eq!(command, ["fake-agent", "acp"]);
        }
        other => panic!("expected AuthRequired, got {other:?}"),
    }
    h.send(AgentCommand::Authenticate {
        session: S,
        method: "login".into(),
    });
    assert!(matches!(h.next().await, AgentEvent::Started { .. }));
    let methods = h.fake.methods();
    assert_eq!(
        methods,
        ["initialize", "session/new", "authenticate", "session/new"]
    );
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_sign_in_without_methods_fails_the_start() {
    let mut h = harness();
    h.fake.reply(
        "session/new",
        FakeReply::Error {
            code: -32000,
            message: "authentication required".into(),
        },
    );
    h.start_with(config(), None);
    match h.next().await {
        AgentEvent::StartFailed { error, .. } => {
            assert!(error.contains("offers no way to sign in"), "{error}");
        }
        other => panic!("expected StartFailed, got {other:?}"),
    }
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_restart_loads_the_earlier_session() {
    let mut h = harness();
    with_sign_in(&h.fake, true);
    h.start_with(config(), Some("earlier"));
    match h.next().await {
        AgentEvent::Started { info, .. } => {
            assert!(info.resumed);
            assert_eq!(info.session_id, "earlier");
        }
        other => panic!("expected Started, got {other:?}"),
    }
    let (method, params) = h.fake.received().into_iter().nth(1).expect("load");
    assert_eq!(method, "session/load");
    assert_eq!(params["sessionId"], json!("earlier"));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_session_that_cannot_be_loaded_starts_anew() {
    let mut h = harness();
    with_sign_in(&h.fake, true);
    h.fake.reply(
        "session/load",
        FakeReply::Error {
            code: -32602,
            message: "no such session".into(),
        },
    );
    h.start_with(config(), Some("earlier"));
    match h.next().await {
        AgentEvent::Notice { text, .. } => {
            assert!(text.contains("a new one starts"), "{text}");
        }
        other => panic!("expected Notice, got {other:?}"),
    }
    match h.next().await {
        AgentEvent::Started { info, .. } => {
            assert!(!info.resumed);
            assert_eq!(info.session_id, FAKE_SESSION);
        }
        other => panic!("expected Started, got {other:?}"),
    }
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn set_mode_reports_the_new_mode() {
    let mut h = harness();
    h.started().await;
    h.send(AgentCommand::SetMode {
        session: S,
        mode: "plan".into(),
    });
    match h.next().await {
        AgentEvent::ModeSet { mode, .. } => assert_eq!(mode, "plan"),
        other => panic!("expected ModeSet, got {other:?}"),
    }
    let (method, params) = h.fake.received().into_iter().last().expect("set_mode");
    assert_eq!(method, "session/set_mode");
    assert_eq!(params["modeId"], json!("plan"));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn the_log_is_the_end_of_the_agents_error_output() {
    let mut h = harness();
    h.fake.set_stderr(b"starting up\n");
    h.started().await;
    // The error output arrives on its own; ask until it is there.
    let text = loop {
        h.send(AgentCommand::ReadLog { session: S });
        if let AgentEvent::Log { text, .. } = h.next().await
            && !text.is_empty()
        {
            break text;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(text, "starting up\n");
    h.stop().await;
}

// -------------------------------------------------------------------------------------------
// Review M8 regressions.
// -------------------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_restart_of_a_running_agent_starts_a_new_run() {
    // `:Agent restart` of a running agent sends Stop, then Start: the start was refused as
    // "already running", and the session stayed down.
    let mut h = harness();
    h.started().await;
    h.send(AgentCommand::Stop { session: S });
    h.start_with(config(), None);
    loop {
        match h.next().await {
            AgentEvent::Started { .. } => break,
            AgentEvent::Notice { text, .. } => panic!("the start was refused: {text}"),
            _ => {}
        }
    }
    assert_eq!(h.fake.starts(), 2);
    h.prompt(1, "go");
    assert_eq!(h.turn_ended().await, Ok(StopReason::EndTurn));
    h.stop().await;
}

/// A `session/update` notification of the session `earlier`.
fn earlier_update(update: Value) -> crate::lsp::jsonrpc::Message {
    crate::lsp::jsonrpc::Message::Notification {
        method: "session/update".into(),
        params: json!({ "sessionId": "earlier", "update": update }),
    }
}

#[tokio::test(start_paused = true)]
async fn the_conversation_a_loaded_session_replays_is_not_shown_again() {
    // Review M8 H-4: `session/load` replays the conversation before it answers, and vied's
    // transcript, which holds it already, showed it twice.
    let mut h = harness();
    with_sign_in(&h.fake, true);
    h.fake.before_reply(
        "session/load",
        vec![
            earlier_update(json!({
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": "old question" },
            })),
            earlier_update(json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "old answer" },
            })),
        ],
    );
    h.start_with(config(), Some("earlier"));
    loop {
        match h.next().await {
            AgentEvent::Started { info, .. } => {
                assert!(info.resumed);
                break;
            }
            AgentEvent::Update { update, .. } => panic!("a replayed update: {update:?}"),
            _ => {}
        }
    }
    // The updates of new turns still arrive.
    h.fake.turn(vec![
        TurnStep::Notify(
            "session/update".into(),
            json!({
                "sessionId": "earlier",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "new answer" },
                },
            }),
        ),
        TurnStep::End("end_turn".into()),
    ]);
    h.prompt(1, "go");
    let mut said = Vec::new();
    loop {
        match h.next().await {
            AgentEvent::Update { update, .. } => said.push(*update),
            AgentEvent::TurnEnded { result, .. } => {
                assert_eq!(result, Ok(StopReason::EndTurn));
                break;
            }
            _ => {}
        }
    }
    assert_eq!(said, [SessionUpdate::AgentText("new answer".into())]);
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_full_command_queue_keeps_room_for_answers() {
    // Review M8 H-5: once the user's commands filled the queue, the answers to an agent's
    // requests were lost, and the agent waited for them for good. The manager does not run
    // until the test awaits, so the queue fills.
    let h = harness();
    let room = super::service::COMMAND_QUEUE - super::service::RESERVED;
    for _ in 0..room {
        h.send(AgentCommand::ReadLog { session: S });
    }
    assert!(
        h.service
            .send(AgentCommand::ReadLog { session: S })
            .is_err()
    );
    for urgent in [
        AgentCommand::Reply {
            session: S,
            id: RequestId::Number(1),
            reply: Reply::Permission(None),
        },
        AgentCommand::Cancel { session: S },
        AgentCommand::Stop { session: S },
    ] {
        assert!(h.service.send(urgent).is_ok());
    }
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn requests_beyond_those_that_may_wait_are_refused_at_once() {
    // Review M8 H-5: an agent could send requests faster than the user answers them; those
    // beyond the limit are refused, so that the answers always fit in the queue.
    let mut h = harness();
    let mut steps: Vec<TurnStep> = (0..super::service::MAX_FORWARDED)
        .map(|i| {
            let message = crate::lsp::jsonrpc::Message::Request {
                id: crate::lsp::jsonrpc::RequestId::Number(1000 + i64::try_from(i).unwrap_or(0)),
                method: "session/request_permission".into(),
                params: json!({
                    "sessionId": crate::testing::FAKE_SESSION,
                    "toolCall": { "toolCallId": format!("t{i}"), "title": "Edit" },
                    "options": [{ "optionId": "yes", "name": "Allow", "kind": "allow_once" }],
                }),
            };
            TurnStep::Raw(super::transport::frame(&message))
        })
        .collect();
    steps.push(permission_request());
    steps.push(TurnStep::End("end_turn".into()));
    h.fake.turn(steps);
    h.started().await;
    h.prompt(1, "ask");
    let mut asked = 0;
    loop {
        match h.next().await {
            AgentEvent::Request { .. } => asked += 1,
            AgentEvent::TurnEnded { result, .. } => {
                assert_eq!(result, Ok(StopReason::EndTurn));
                break;
            }
            _ => {}
        }
    }
    assert_eq!(asked, super::service::MAX_FORWARDED);
    let error = response(&h.fake, "session/request_permission").expect_err("refused");
    assert!(
        error.message.contains("too many requests"),
        "{}",
        error.message
    );
    h.stop().await;
}

async fn read_lines(
    memory: &MemoryEnv,
    file: &str,
    line: Option<u32>,
    limit: Option<u32>,
    max: usize,
) -> Result<String, crate::lsp::jsonrpc::ResponseError> {
    let env = EnvHandle::new(Arc::new(memory.clone()));
    super::service::read_lines(&env, &path(file), line, limit, max).await
}

#[tokio::test(start_paused = true)]
async fn reads_decode_files_as_buffers_do() {
    // Review M8 M-3: a UTF-16 file was read as UTF-8, or not at all.
    let memory = MemoryEnv::new();
    let mut utf16 = vec![0xFF, 0xFE];
    utf16.extend("añ\nb\nc\n".encode_utf16().flat_map(u16::to_le_bytes));
    memory.add_file(&path("/p/w.txt"), utf16);
    assert_eq!(
        read_lines(&memory, "/p/w.txt", Some(2), Some(1), 1 << 20).await,
        Ok("b\n".to_string())
    );
    // Chunks of 7 bytes: the read stops in the middle of a character once it has its lines.
    memory.set_chunk_size(7);
    assert_eq!(
        read_lines(&memory, "/p/w.txt", None, Some(1), 1 << 20).await,
        Ok("añ\n".to_string())
    );
    assert_eq!(
        read_lines(&memory, "/p/w.txt", None, None, 1 << 20).await,
        Ok("añ\nb\nc\n".to_string())
    );
}

#[tokio::test(start_paused = true)]
async fn reads_take_only_as_much_of_a_file_as_their_lines_need() {
    // Review M8 M-3: a read of a few lines held the whole file, however large.
    // Past the bytes the decoder holds to find the encoding, it stops at the lines' end.
    let memory = MemoryEnv::new();
    let text: String = (1..=10_000).map(|n| format!("line {n}\n")).collect();
    memory.add_file(&path("/p/big.txt"), text);
    memory.set_chunk_size(1024);
    let max = 16 * 1024;
    assert_eq!(
        read_lines(&memory, "/p/big.txt", Some(2), Some(2), max).await,
        Ok("line 2\nline 3\n".to_string())
    );
    let error = read_lines(&memory, "/p/big.txt", None, None, max)
        .await
        .expect_err("too large");
    assert!(
        error.message.contains("the most one message carries"),
        "{}",
        error.message
    );
}
