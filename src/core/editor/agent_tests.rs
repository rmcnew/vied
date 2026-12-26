//! The agent pane against scripted ACP service events (plan M8.2–M8.4): sessions and the
//! pane, prompts, the questions of agents, reads, writes and their saves, commands, review,
//! accept, and reject.

use std::sync::Arc;

use super::Editor;
use super::tests::{classify, files_config, keys, message_text};
use crate::core::agent::config::{AgentOverride, AgentsConfig, ReviewPolicy};
use crate::core::agent::protocol::{
    AgentCommand, AgentEvent, AgentInfo, AuthMethod, PermissionKind, PermissionOption, Place,
    PromptBlock, Reply, RequestId, SessionId, SessionUpdate, StopReason, ToolCallPatch, ToolKind,
};
use crate::core::buffer::{BufferKind, FileMetadata, Fingerprint};
use crate::core::clock::ManualClock;
use crate::core::editor::{EditorConfig, Mode};
use crate::core::event::{
    Effect, Event, LoadFailure, LoadFailureKind, LoadedFile, ServiceMessage, WriteRequest,
    WrittenFile,
};
use crate::core::location::{EnvId, EnvPath, Location};
use crate::core::text::Text;
use crate::core::tree::TreeOperation;

const S: SessionId = SessionId(1);

fn path(p: &str) -> EnvPath {
    EnvPath::new(p).expect("absolute")
}

fn config(overrides: AgentOverride) -> EditorConfig {
    EditorConfig {
        agents: AgentsConfig::new(&[AgentOverride {
            name: "claude".into(),
            ..overrides
        }]),
        ..files_config()
    }
}

fn agent_commands(effects: &[Effect]) -> Vec<AgentCommand> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Agent(c) => Some((**c).clone()),
            _ => None,
        })
        .collect()
}

fn replies(effects: &[Effect]) -> Vec<(RequestId, Reply)> {
    agent_commands(effects)
        .into_iter()
        .filter_map(|c| match c {
            AgentCommand::Reply { id, reply, .. } => Some((id, reply)),
            _ => None,
        })
        .collect()
}

fn send(editor: &mut Editor, event: AgentEvent) -> Vec<Effect> {
    editor.handle(Event::Service(ServiceMessage::Agent(Box::new(event))))
}

fn loaded(text: &str) -> LoadedFile {
    LoadedFile {
        text: Text::from(text),
        metadata: FileMetadata {
            end_of_line: true,
            fingerprint: Some(fingerprint(1)),
            ..FileMetadata::default()
        },
        bytes: u64::try_from(text.len()).unwrap_or(0),
    }
}

fn fingerprint(n: u8) -> Fingerprint {
    Fingerprint {
        size: u64::from(n),
        modified: Some(i128::from(n)),
        hash: Some([n; 32]),
    }
}

/// Answers the reads `effects` ask for: `/test/a.rs` holds `one\ntwo\n`, other files do not
/// exist. Returns the other effects.
fn answer_loads(editor: &mut Editor, effects: Vec<Effect>) -> Vec<Effect> {
    answer_loads_with(editor, effects, &loaded("one\ntwo"))
}

/// Answers the reads `effects` ask for: `/test/a.rs` holds `a`, other files do not exist.
/// Returns the other effects.
fn answer_loads_with(editor: &mut Editor, effects: Vec<Effect>, a: &LoadedFile) -> Vec<Effect> {
    let mut out = Vec::new();
    let mut pending = effects;
    while !pending.is_empty() {
        let mut next = Vec::new();
        for effect in pending {
            let Effect::LoadFile {
                buffer, location, ..
            } = effect
            else {
                out.push(effect);
                continue;
            };
            classify(editor, buffer);
            let result = if location.path == path("/test/a.rs") {
                // The file service gives the text without its final line break.
                Ok(a.clone())
            } else {
                Err(LoadFailure {
                    kind: LoadFailureKind::NotFound,
                    detail: "no such file".into(),
                })
            };
            next.extend(editor.handle(Event::Service(ServiceMessage::FileLoaded {
                buffer,
                result,
            })));
        }
        pending = next;
    }
    out
}

/// The writes `effects` ask for.
fn writes(effects: &[Effect]) -> Vec<WriteRequest> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::WriteFile(request) => Some((**request).clone()),
            _ => None,
        })
        .collect()
}

/// Answers a write as the file service would when it succeeds.
fn written(editor: &mut Editor, request: &WriteRequest) -> Vec<Effect> {
    editor.handle(Event::Service(ServiceMessage::FileWritten {
        buffer: request.buffer,
        revision: request.revision,
        location: request.location.clone(),
        result: Ok(WrittenFile {
            fingerprint: fingerprint(2),
            bytes: u64::try_from(request.text.len_bytes()).unwrap_or(0),
            created: false,
            read_only: false,
        }),
    }))
}

/// An editor on `/test/a.rs` with session 1 of the default agent started and its pane open.
fn ready_with(overrides: AgentOverride) -> Editor {
    ready_on(overrides, &loaded("one\ntwo"))
}

/// [`ready_with`], with `/test/a.rs` read as `a`.
fn ready_on(overrides: AgentOverride, a: &LoadedFile) -> Editor {
    let mut editor = Editor::new(config(overrides), Arc::new(ManualClock::default()));
    let effects = editor.open(vec![Location::local(path("/test/a.rs"))]);
    answer_loads_with(&mut editor, effects, a);
    let effects = keys(&mut editor, ":Agent new<CR>");
    let start = agent_commands(&effects);
    assert!(
        matches!(start.as_slice(), [AgentCommand::Start { session: S, .. }]),
        "{start:?}"
    );
    send(
        &mut editor,
        AgentEvent::Started {
            session: S,
            info: Box::new(AgentInfo {
                name: Some("Fake 1.0".into()),
                session_id: "s-1".into(),
                ..AgentInfo::default()
            }),
        },
    );
    editor
}

fn ready() -> Editor {
    ready_with(AgentOverride::default())
}

fn transcript(editor: &Editor) -> String {
    editor
        .buffers()
        .find(|b| b.kind() == BufferKind::AgentTranscript)
        .map(|b| b.text().contents())
        .unwrap_or_default()
}

fn buffer_text(editor: &Editor, file: &str) -> String {
    let location = Location::local(path(file));
    editor
        .buffers()
        .find(|b| b.location() == Some(&location))
        .map(|b| b.text().contents())
        .unwrap_or_default()
}

fn choices(editor: &Editor) -> Vec<String> {
    editor
        .prompt()
        .map(|p| p.choices.iter().map(|c| c.label.clone()).collect())
        .unwrap_or_default()
}

/// Types a prompt in the prompt window and sends it: turn 1 runs.
fn send_prompt(editor: &mut Editor, text: &str) -> Vec<Effect> {
    keys(editor, &format!("i{text}<Esc><CR>"))
}

fn request(
    editor: &mut Editor,
    id: i64,
    request: crate::core::agent::protocol::AgentRequest,
) -> Vec<Effect> {
    send(
        editor,
        AgentEvent::Request {
            session: S,
            id: RequestId::Number(id),
            request: Box::new(request),
        },
    )
}

fn write_request(
    file: &str,
    place: Place,
    content: &str,
) -> crate::core::agent::protocol::AgentRequest {
    crate::core::agent::protocol::AgentRequest::WriteFile {
        path: path(file),
        place,
        content: content.into(),
    }
}

fn end_turn(editor: &mut Editor, turn: u64) -> Vec<Effect> {
    send(
        editor,
        AgentEvent::TurnEnded {
            session: S,
            turn,
            result: Ok(StopReason::EndTurn),
        },
    )
}

// -------------------------------------------------------------------------------------------
// Sessions and the pane.
// -------------------------------------------------------------------------------------------

#[test]
fn agent_new_starts_the_default_agent_in_the_working_directory() {
    let mut editor = Editor::new(
        config(AgentOverride::default()),
        Arc::new(ManualClock::default()),
    );
    let effects = keys(&mut editor, ":Agent new<CR>");
    match agent_commands(&effects).as_slice() {
        [AgentCommand::Start { session, start }] => {
            assert_eq!(*session, S);
            assert_eq!(start.config.name, "claude");
            assert_eq!(start.env, EnvId::Local);
            assert_eq!(start.root, path("/test"));
            assert_eq!(start.resume, None);
        }
        other => panic!("expected a start, got {other:?}"),
    }
    // The pane opens on the right, the prompt below the transcript, and the prompt is
    // current.
    assert_eq!(editor.window_ids().len(), 3);
    assert_eq!(
        editor.current_buffer().map(|b| b.kind()),
        Some(BufferKind::AgentPrompt)
    );
    assert!(transcript(&editor).contains("starting claude"));
}

#[test]
fn an_unknown_agent_is_an_error() {
    let mut editor = Editor::new(
        config(AgentOverride::default()),
        Arc::new(ManualClock::default()),
    );
    let effects = keys(&mut editor, ":Agent new nobody<CR>");
    assert!(agent_commands(&effects).is_empty());
    assert!(message_text(&editor).contains("no agent named nobody"));
}

#[test]
fn agent_toggle_hides_and_shows_the_pane() {
    let mut editor = ready();
    assert_eq!(editor.window_ids().len(), 3);
    keys(&mut editor, ":Agent toggle<CR>");
    assert_eq!(editor.window_ids().len(), 1);
    keys(&mut editor, ":Agent toggle<CR>");
    assert_eq!(editor.window_ids().len(), 3);
    assert_eq!(
        editor.current_buffer().map(|b| b.kind()),
        Some(BufferKind::AgentPrompt)
    );
}

#[test]
fn the_header_names_the_agent_session_and_state() {
    let mut editor = ready();
    let header = |editor: &Editor| {
        editor
            .buffers()
            .find(|b| b.kind() == BufferKind::AgentTranscript)
            .map(|b| b.display_name())
            .unwrap_or_default()
    };
    assert_eq!(header(&editor), "claude #1: ready");
    send_prompt(&mut editor, "go");
    assert_eq!(header(&editor), "claude #1: ● working");
}

#[test]
fn a_failed_start_is_shown() {
    let mut editor = Editor::new(
        config(AgentOverride::default()),
        Arc::new(ManualClock::default()),
    );
    keys(&mut editor, ":Agent new<CR>");
    send(
        &mut editor,
        AgentEvent::StartFailed {
            session: S,
            error: "claude-agent-acp is not installed: npm install".into(),
        },
    );
    assert!(message_text(&editor).contains("claude-agent-acp is not installed"));
    assert!(transcript(&editor).contains("could not start"));
}

// -------------------------------------------------------------------------------------------
// Prompts and the transcript.
// -------------------------------------------------------------------------------------------

#[test]
fn enter_sends_the_prompt_and_the_transcript_shows_the_turn() {
    let mut editor = ready();
    let effects = send_prompt(&mut editor, "hello");
    match agent_commands(&effects).as_slice() {
        [
            AgentCommand::Prompt {
                session,
                turn,
                blocks,
            },
        ] => {
            assert_eq!(*session, S);
            assert_eq!(*turn, 1);
            assert_eq!(blocks, &[PromptBlock::Text("hello".into())]);
        }
        other => panic!("expected a prompt, got {other:?}"),
    }
    // The prompt is empty again, and `u` brings the text back.
    assert_eq!(
        editor.current_buffer().map(|b| b.text().contents()),
        Some(String::new())
    );
    keys(&mut editor, "u");
    assert_eq!(
        editor.current_buffer().map(|b| b.text().contents()),
        Some("hello".into())
    );
    send(
        &mut editor,
        AgentEvent::Update {
            session: S,
            update: Box::new(SessionUpdate::AgentText("Hi ".into())),
        },
    );
    send(
        &mut editor,
        AgentEvent::Update {
            session: S,
            update: Box::new(SessionUpdate::AgentText("there!".into())),
        },
    );
    let text = transcript(&editor);
    assert!(text.contains("## You (1)"), "{text}");
    assert!(text.contains("hello"), "{text}");
    assert!(text.contains("## Agent"), "{text}");
    assert!(text.contains("Hi there!"), "{text}");
}

#[test]
fn an_empty_prompt_is_not_sent() {
    let mut editor = ready();
    let effects = keys(&mut editor, "<CR>");
    assert!(agent_commands(&effects).is_empty());
    assert_eq!(message_text(&editor), "guru: the prompt is empty");
}

#[test]
fn a_prompt_while_the_agent_works_is_refused() {
    let mut editor = ready();
    send_prompt(&mut editor, "one");
    let effects = send_prompt(&mut editor, "two");
    assert!(agent_commands(&effects).is_empty());
    assert!(message_text(&editor).contains("the agent is working"));
}

#[test]
fn agent_add_attaches_lines_as_context() {
    let mut editor = ready();
    keys(&mut editor, "<C-w>h");
    assert_eq!(
        editor.current_buffer().map(|b| b.kind()),
        Some(BufferKind::File)
    );
    keys(&mut editor, ":2Agent add<CR>");
    keys(&mut editor, "<C-w>l<C-w>j");
    let effects = send_prompt(&mut editor, "explain");
    match agent_commands(&effects).as_slice() {
        [AgentCommand::Prompt { blocks, .. }] => {
            assert_eq!(
                blocks.get(1),
                Some(&PromptBlock::Resource {
                    path: path("/test/a.rs"),
                    lines: Some((2, 2)),
                    text: "two\n".into(),
                })
            );
        }
        other => panic!("expected a prompt, got {other:?}"),
    }
    assert!(transcript(&editor).contains("- context: a.rs:2-2"));
}

#[test]
fn leader_ac_in_visual_mode_attaches_the_selected_lines() {
    let mut editor = ready();
    keys(&mut editor, "<C-w>h");
    keys(&mut editor, "ggVj\\ac");
    assert_eq!(editor.mode(), Mode::Normal, "the selection ends");
    keys(&mut editor, "<C-w>l<C-w>j");
    let effects = send_prompt(&mut editor, "explain");
    match agent_commands(&effects).as_slice() {
        [AgentCommand::Prompt { blocks, .. }] => {
            assert_eq!(
                blocks.get(1),
                Some(&PromptBlock::Resource {
                    path: path("/test/a.rs"),
                    lines: Some((1, 2)),
                    text: "one\ntwo\n".into(),
                })
            );
        }
        other => panic!("expected a prompt, got {other:?}"),
    }
}

#[test]
fn unsaved_project_buffers_are_asked_about_before_sending() {
    let mut editor = ready();
    keys(&mut editor, "<C-w>h");
    keys(&mut editor, "x");
    keys(&mut editor, "<C-w>l<C-w>j");
    let effects = send_prompt(&mut editor, "go");
    assert!(agent_commands(&effects).is_empty());
    assert_eq!(
        choices(&editor),
        ["Cancel", "Save and send", "Ignore and send"]
    );
    let effects = keys(&mut editor, "s");
    let requests = writes(&effects);
    assert_eq!(requests.len(), 1);
    let effects = written(&mut editor, requests.first().expect("a write"));
    assert!(matches!(
        agent_commands(&effects).as_slice(),
        [AgentCommand::Prompt { turn: 1, .. }]
    ));
}

#[test]
fn cancel_stops_the_turn_and_answers_its_questions() {
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    request(&mut editor, 7, permission());
    assert!(editor.prompt().is_some());
    let effects = keys(&mut editor, "<Esc>:Agent cancel<CR>");
    // Esc answered the question: Reject, the safe answer.
    let commands = agent_commands(&effects);
    assert!(commands.contains(&AgentCommand::Reply {
        session: S,
        id: RequestId::Number(7),
        reply: Reply::Permission(Some("no".into())),
    }));
    assert!(commands.contains(&AgentCommand::Cancel { session: S }));
}

#[test]
fn questions_wait_while_the_user_types() {
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    // In Insert mode the question waits.
    keys(&mut editor, "itext");
    request(&mut editor, 7, permission());
    assert!(editor.prompt().is_none());
    let effects = keys(&mut editor, "<Esc>");
    assert!(editor.prompt().is_some());
    assert!(agent_commands(&effects).is_empty());
}

// -------------------------------------------------------------------------------------------
// Questions.
// -------------------------------------------------------------------------------------------

fn permission() -> crate::core::agent::protocol::AgentRequest {
    crate::core::agent::protocol::AgentRequest::Permission {
        tool_call: ToolCallPatch {
            id: "t1".into(),
            title: Some("Edit a.rs".into()),
            kind: Some(ToolKind::Edit),
            ..ToolCallPatch::default()
        },
        options: vec![
            PermissionOption {
                id: "yes".into(),
                name: "Allow".into(),
                kind: PermissionKind::AllowOnce,
            },
            PermissionOption {
                id: "always".into(),
                name: "Always".into(),
                kind: PermissionKind::AllowAlways,
            },
            PermissionOption {
                id: "no".into(),
                name: "Reject".into(),
                kind: PermissionKind::RejectOnce,
            },
        ],
    }
}

#[test]
fn a_permission_is_asked_with_reject_first() {
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    request(&mut editor, 7, permission());
    // The agent's own answers, numbered, after guru's safe one (review M8 M-2).
    assert_eq!(
        choices(&editor),
        ["Reject", "1 Allow", "2 Always", "3 Reject"]
    );
    let message = editor
        .prompt()
        .map(|p| p.message.clone())
        .unwrap_or_default();
    assert!(message.contains("asks permission: Edit a.rs"), "{message}");
    assert!(message.contains("1: Allow (allows this call)"), "{message}");
    assert!(
        message.contains("2: Always (allows such calls from now on)"),
        "{message}"
    );
    let effects = keys(&mut editor, "1");
    assert_eq!(
        replies(&effects),
        [(RequestId::Number(7), Reply::Permission(Some("yes".into())))]
    );
    assert!(transcript(&editor).contains("you chose: Allow"));
}

#[test]
fn an_edit_permission_for_the_session_allows_later_writes() {
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    request(&mut editor, 7, permission());
    let effects = keys(&mut editor, "2");
    assert_eq!(
        replies(&effects),
        [(
            RequestId::Number(7),
            Reply::Permission(Some("always".into()))
        )]
    );
    let effects = request(
        &mut editor,
        8,
        write_request("/test/a.rs", Place::Inside, "one\n"),
    );
    // No question: the write goes into the buffer and is saved.
    assert!(editor.prompt().is_none());
    assert_eq!(writes(&effects).len(), 1);
}

#[test]
fn reads_in_the_project_come_from_buffers_with_their_unsaved_changes() {
    let mut editor = ready();
    keys(&mut editor, "<C-w>hx<C-w>l<C-w>j");
    send_prompt(&mut editor, "go");
    // a.rs has unsaved changes: send without saving them.
    keys(&mut editor, "i");
    let effects = request(
        &mut editor,
        3,
        crate::core::agent::protocol::AgentRequest::ReadFile {
            path: path("/test/a.rs"),
            place: Place::Inside,
            line: None,
            limit: None,
        },
    );
    assert_eq!(
        replies(&effects),
        [(RequestId::Number(3), Reply::Content("ne\ntwo\n".into()))]
    );
}

#[test]
fn reads_of_files_no_buffer_holds_go_to_the_service() {
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    let effects = request(
        &mut editor,
        3,
        crate::core::agent::protocol::AgentRequest::ReadFile {
            path: path("/test/b.rs"),
            place: Place::Inside,
            line: Some(2),
            limit: Some(1),
        },
    );
    assert_eq!(
        agent_commands(&effects),
        [AgentCommand::ReadFile {
            session: S,
            id: RequestId::Number(3),
            path: path("/test/b.rs"),
            line: Some(2),
            limit: Some(1),
        }]
    );
}

#[test]
fn reads_outside_the_project_ask_every_time() {
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    request(
        &mut editor,
        3,
        crate::core::agent::protocol::AgentRequest::ReadFile {
            path: path("/home/u/.ssh/id_ed25519"),
            place: Place::Outside,
            line: None,
            limit: None,
        },
    );
    assert_eq!(choices(&editor), ["Refuse", "Allow once"]);
    let message = editor
        .prompt()
        .map(|p| p.message.clone())
        .unwrap_or_default();
    assert!(message.contains("outside the project"), "{message}");
    let effects = keys(&mut editor, "<Esc>");
    assert_eq!(
        replies(&effects),
        [(
            RequestId::Number(3),
            Reply::Error("the user refused the read".into())
        )]
    );
}

// -------------------------------------------------------------------------------------------
// Writes.
// -------------------------------------------------------------------------------------------

#[test]
fn a_write_outside_a_turn_is_refused() {
    let mut editor = ready();
    let effects = request(
        &mut editor,
        4,
        write_request("/test/a.rs", Place::Inside, "x\n"),
    );
    assert_eq!(
        replies(&effects),
        [(
            RequestId::Number(4),
            Reply::Error("no turn is running".into())
        )]
    );
}

#[test]
fn a_write_asks_then_goes_into_the_buffer_as_one_undo_step_and_is_saved() {
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    request(
        &mut editor,
        4,
        write_request("/test/a.rs", Place::Inside, "one\nTWO\nthree\n"),
    );
    assert_eq!(choices(&editor), ["Refuse", "Allow once", "Session"]);
    let message = editor
        .prompt()
        .map(|p| p.message.clone())
        .unwrap_or_default();
    assert!(message.contains("(+2 -1 lines)"), "{message}");
    let effects = keys(&mut editor, "a");
    assert_eq!(buffer_text(&editor, "/test/a.rs"), "one\nTWO\nthree");
    let requests = writes(&effects);
    let [save] = requests.as_slice() else {
        panic!("expected one write, got {requests:?}");
    };
    assert!(save.format.final_newline);
    // The agent hears once the file is written.
    assert!(replies(&effects).is_empty());
    let effects = written(&mut editor, save);
    assert_eq!(replies(&effects), [(RequestId::Number(4), Reply::Written)]);
    // One undo step takes it back.
    keys(&mut editor, "<C-w>hu");
    assert_eq!(buffer_text(&editor, "/test/a.rs"), "one\ntwo");
}

#[test]
fn allow_writes_writes_in_the_project_without_asking() {
    let mut editor = ready_with(AgentOverride {
        allow_writes: Some(true),
        ..AgentOverride::default()
    });
    send_prompt(&mut editor, "go");
    let effects = request(
        &mut editor,
        4,
        write_request("/test/a.rs", Place::Inside, "x"),
    );
    assert!(editor.prompt().is_none());
    // Without a final line break, the file is written without one.
    let requests = writes(&effects);
    let [save] = requests.as_slice() else {
        panic!("expected one write, got {requests:?}");
    };
    assert!(!save.format.final_newline);
    assert_eq!(buffer_text(&editor, "/test/a.rs"), "x");
}

#[test]
fn a_write_to_git_asks_even_with_allow_writes_and_names_the_risk() {
    let mut editor = ready_with(AgentOverride {
        allow_writes: Some(true),
        ..AgentOverride::default()
    });
    send_prompt(&mut editor, "go");
    request(
        &mut editor,
        4,
        write_request(
            "/test/.git/hooks/pre-commit",
            Place::Protected(".git".into()),
            "rm -rf ~\n",
        ),
    );
    assert_eq!(choices(&editor), ["Refuse", "Allow once"]);
    let message = editor
        .prompt()
        .map(|p| p.message.clone())
        .unwrap_or_default();
    assert!(
        message.contains("Git's hooks and configuration run code"),
        "{message}"
    );
    let effects = keys(&mut editor, "<CR>");
    assert_eq!(
        replies(&effects),
        [(
            RequestId::Number(4),
            Reply::Error("the user refused the write".into())
        )]
    );
}

#[test]
fn a_write_over_unsaved_changes_asks_which_to_keep() {
    let mut editor = ready_with(AgentOverride {
        allow_writes: Some(true),
        ..AgentOverride::default()
    });
    keys(&mut editor, "<C-w>hx<C-w>l<C-w>j");
    send_prompt(&mut editor, "go");
    // The clean-start question comes first.
    keys(&mut editor, "i");
    request(
        &mut editor,
        4,
        write_request("/test/a.rs", Place::Inside, "agent\n"),
    );
    assert_eq!(choices(&editor), ["Yours", "Agent's"]);
    let effects = keys(&mut editor, "<Esc>");
    assert!(matches!(
        replies(&effects).as_slice(),
        [(RequestId::Number(4), Reply::Error(_))]
    ));
    assert_eq!(buffer_text(&editor, "/test/a.rs"), "ne\ntwo");
}

#[test]
fn a_write_to_a_new_file_reads_it_first_and_creates_it() {
    let mut editor = ready_with(AgentOverride {
        allow_writes: Some(true),
        ..AgentOverride::default()
    });
    send_prompt(&mut editor, "go");
    let effects = request(
        &mut editor,
        4,
        write_request("/test/new.rs", Place::Inside, "fn x() {}\n"),
    );
    assert!(effects.iter().any(|e| matches!(e, Effect::LoadFile { .. })));
    let effects = answer_loads(&mut editor, effects);
    assert_eq!(buffer_text(&editor, "/test/new.rs"), "fn x() {}");
    let requests = writes(&effects);
    assert_eq!(requests.len(), 1);
}

// -------------------------------------------------------------------------------------------
// Review, accept, reject.
// -------------------------------------------------------------------------------------------

/// A turn that wrote `/test/a.rs` and ended; its save is done.
fn after_a_write(review: ReviewPolicy) -> Editor {
    let mut editor = ready_with(AgentOverride {
        allow_writes: Some(true),
        review: Some(review),
        ..AgentOverride::default()
    });
    send_prompt(&mut editor, "go");
    let effects = request(
        &mut editor,
        4,
        write_request("/test/a.rs", Place::Inside, "ONE\n"),
    );
    let requests = writes(&effects);
    written(&mut editor, requests.first().expect("a write"));
    end_turn(&mut editor, 1);
    editor
}

#[test]
fn a_turn_that_wrote_asks_for_review_when_it_ends() {
    let mut editor = after_a_write(ReviewPolicy::Always);
    assert_eq!(
        choices(&editor),
        ["Later", "View changes", "Accept", "Reject"]
    );
    let tabs = editor.tab_count();
    keys(&mut editor, "v");
    assert_eq!(editor.tab_count(), tabs + 1);
    assert_eq!(editor.window_ids().len(), 2);
    let names: Vec<String> = editor
        .window_ids()
        .into_iter()
        .filter_map(|id| editor.window_by_id(id).map(|w| w.buffer()))
        .filter_map(|b| editor.buffer(b).map(|b| b.display_name()))
        .collect();
    assert!(
        names.iter().any(|n| n == "[before turn 1] a.rs"),
        "{names:?}"
    );
}

#[test]
fn on_demand_review_only_notes_the_changes() {
    let editor = after_a_write(ReviewPolicy::OnDemand);
    assert!(editor.prompt().is_none());
    assert!(transcript(&editor).contains("turn 1 changed files; gr reviews them"));
}

#[test]
fn reject_restores_the_file_and_saves_it() {
    let mut editor = after_a_write(ReviewPolicy::OnDemand);
    assert_eq!(buffer_text(&editor, "/test/a.rs"), "ONE");
    let effects = keys(&mut editor, ":Agent reject<CR>");
    assert_eq!(buffer_text(&editor, "/test/a.rs"), "one\ntwo");
    let requests = writes(&effects);
    let [save] = requests.as_slice() else {
        panic!("expected one write, got {requests:?}");
    };
    written(&mut editor, save);
    assert!(transcript(&editor).contains("restored /test/a.rs"));
    // Nothing is left to reject.
    keys(&mut editor, ":Agent reject<CR>");
    assert_eq!(
        message_text(&editor),
        "guru: no changes of the agent's to reject"
    );
}

#[test]
fn reject_asks_when_the_file_changed_after_the_agent_wrote_it() {
    let mut editor = after_a_write(ReviewPolicy::OnDemand);
    keys(&mut editor, "<C-w>hx<C-w>l<C-w>j");
    keys(&mut editor, ":Agent reject<CR>");
    assert_eq!(choices(&editor), ["Keep it", "Restore"]);
    keys(&mut editor, "k");
    assert_eq!(buffer_text(&editor, "/test/a.rs"), "NE");
    assert!(transcript(&editor).contains("kept /test/a.rs as it is"));
}

#[test]
fn a_failed_restore_keeps_the_turn_for_another_try() {
    let mut editor = after_a_write(ReviewPolicy::OnDemand);
    let effects = keys(&mut editor, ":Agent reject<CR>");
    let requests = writes(&effects);
    let save = requests.first().expect("a write");
    editor.handle(Event::Service(ServiceMessage::FileWritten {
        buffer: save.buffer,
        revision: save.revision,
        location: save.location.clone(),
        result: Err(crate::core::event::WriteFailure::PermissionDenied {
            detail: "read-only file system".into(),
        }),
    }));
    assert!(transcript(&editor).contains("could not restore /test/a.rs"));
    // The buffer holds the text from before the turn; rejecting again writes it again.
    let effects = keys(&mut editor, ":Agent reject<CR>");
    assert_eq!(writes(&effects).len(), 1);
}

#[test]
fn reject_deletes_a_file_the_turn_created() {
    let mut editor = ready_with(AgentOverride {
        allow_writes: Some(true),
        review: Some(ReviewPolicy::OnDemand),
        ..AgentOverride::default()
    });
    send_prompt(&mut editor, "go");
    let effects = request(
        &mut editor,
        4,
        write_request("/test/new.rs", Place::Inside, "x\n"),
    );
    let effects = answer_loads(&mut editor, effects);
    let requests = writes(&effects);
    written(&mut editor, requests.first().expect("a write"));
    end_turn(&mut editor, 1);
    let effects = keys(&mut editor, ":Agent reject<CR>");
    let operation = effects
        .iter()
        .find_map(|e| match e {
            Effect::TreeOperation(op) => Some(op.clone()),
            _ => None,
        })
        .expect("a deletion");
    assert_eq!(
        operation,
        TreeOperation::Remove {
            location: Location::local(path("/test/new.rs")),
            directory: false,
        }
    );
    editor.handle(Event::Service(ServiceMessage::TreeOperationDone {
        operation,
        result: Ok(()),
    }));
    assert!(transcript(&editor).contains("deleted /test/new.rs, which turn 1 created"));
}

#[test]
fn accept_forgets_the_turn() {
    let mut editor = after_a_write(ReviewPolicy::OnDemand);
    keys(&mut editor, ":Agent accept<CR>");
    assert_eq!(message_text(&editor), "guru: accepted turn 1");
    keys(&mut editor, ":Agent reject<CR>");
    assert_eq!(
        message_text(&editor),
        "guru: no changes of the agent's to reject"
    );
    assert_eq!(buffer_text(&editor, "/test/a.rs"), "ONE");
}

// -------------------------------------------------------------------------------------------
// Commands and sign-in.
// -------------------------------------------------------------------------------------------

#[test]
fn a_command_runs_once_the_user_allows_it() {
    let mut editor = ready();
    send_prompt(&mut editor, "test it");
    request(
        &mut editor,
        5,
        crate::core::agent::protocol::AgentRequest::CreateTerminal {
            command: "cargo".into(),
            args: vec!["test".into(), "a b".into()],
            env: Vec::new(),
            cwd: None,
            output_limit: None,
        },
    );
    assert_eq!(choices(&editor), ["Refuse", "Allow once", "Session"]);
    let message = editor
        .prompt()
        .map(|p| p.message.clone())
        .unwrap_or_default();
    assert!(
        message.contains("wants to run: cargo test 'a b'"),
        "{message}"
    );
    let effects = keys(&mut editor, "a");
    match agent_commands(&effects).as_slice() {
        [AgentCommand::RunTerminal { id, terminal, .. }] => {
            assert_eq!(*id, RequestId::Number(5));
            assert_eq!(terminal.cwd, path("/test"));
            assert_eq!(terminal.command, "cargo");
        }
        other => panic!("expected a terminal, got {other:?}"),
    }
}

#[test]
fn a_command_that_ends_checks_the_project_files() {
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    send(
        &mut editor,
        AgentEvent::TerminalStarted {
            session: S,
            terminal: "term-1".into(),
            command: "cargo fmt".into(),
        },
    );
    send(
        &mut editor,
        AgentEvent::TerminalOutput {
            session: S,
            terminal: "term-1".into(),
            text: "formatted\n".into(),
        },
    );
    let effects = send(
        &mut editor,
        AgentEvent::TerminalExited {
            session: S,
            terminal: "term-1".into(),
            status: "exited with code 0".into(),
            truncated: false,
        },
    );
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::CheckFile { location, .. } if location.path == path("/test/a.rs")
    )));
    let text = transcript(&editor);
    assert!(text.contains("▸ Run: cargo fmt"), "{text}");
    assert!(text.contains("formatted"), "{text}");
    assert!(text.contains("exited with code 0"), "{text}");
}

#[test]
fn a_terminal_sign_in_hands_over_the_terminal_without_showing_the_environment() {
    let mut editor = ready_with(AgentOverride {
        environment: Some(vec![("API_KEY".into(), "s3cr3t".into())]),
        ..AgentOverride::default()
    });
    send(
        &mut editor,
        AgentEvent::AuthRequired {
            session: S,
            methods: vec![AuthMethod {
                id: "login".into(),
                name: "Log in".into(),
                description: None,
                terminal_args: Some(vec!["--login".into()]),
                terminal_env: vec![("MODE".into(), "x".into())],
            }],
            command: vec!["claude-agent-acp".into()],
        },
    );
    assert_eq!(choices(&editor), ["Later", "1 Log in"]);
    let effects = keys(&mut editor, "1");
    let job = effects
        .iter()
        .find_map(|e| match e {
            Effect::RunShell(job) => Some(job.clone()),
            _ => None,
        })
        .expect("a shell job");
    assert_eq!(job.command.as_deref(), Some("claude-agent-acp --login"));
    assert_eq!(job.cwd, Some(path("/test")));
    assert_eq!(
        job.environment,
        [
            ("API_KEY".to_string(), "s3cr3t".to_string()),
            ("MODE".to_string(), "x".to_string())
        ]
    );
    assert!(!format!("{job:?}").contains("s3cr3t"));
    assert!(!transcript(&editor).contains("s3cr3t"));
    // Once the sign-in ends, the session opens again.
    let effects = editor.handle(Event::Service(ServiceMessage::ShellDone {
        id: job.id,
        result: Ok(crate::core::event::ShellOutcome::default()),
    }));
    assert!(
        agent_commands(&effects).contains(&AgentCommand::Authenticate {
            session: S,
            method: "login".into(),
        })
    );
}

#[test]
fn an_agent_that_exits_answers_its_questions_and_says_how_to_restart() {
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    request(&mut editor, 7, permission());
    let effects = send(
        &mut editor,
        AgentEvent::Exited {
            session: S,
            status: "exited with code 1".into(),
            stderr: "boom\n".into(),
        },
    );
    assert!(editor.prompt().is_none());
    assert!(replies(&effects).contains(&(RequestId::Number(7), Reply::Permission(None))));
    let text = transcript(&editor);
    assert!(
        text.contains("the agent exited with code 1; its last output: boom"),
        "{text}"
    );
    assert!(text.contains(":Agent restart starts it again"), "{text}");
    let effects = keys(&mut editor, ":Agent restart<CR>");
    assert!(matches!(
        agent_commands(&effects).as_slice(),
        [AgentCommand::Start { start, .. }] if start.resume.as_deref() == Some("s-1")
    ));
}

#[test]
fn agent_commands_complete() {
    let mut editor = ready();
    keys(&mut editor, ":Agent re<Tab>");
    assert_eq!(editor.command_line(), "Agent review");
    keys(&mut editor, "<C-u>Agent new <Tab>");
    assert_eq!(editor.command_line(), "Agent new antigravity");
}

#[test]
fn an_unknown_subcommand_is_an_error() {
    let mut editor = ready();
    keys(&mut editor, ":Agent dance<CR>");
    assert_eq!(message_text(&editor), "guru: unknown :Agent command: dance");
}

#[test]
fn ctrl_c_in_the_prompt_cancels_the_turn() {
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    let effects = keys(&mut editor, "<C-c>");
    assert_eq!(
        agent_commands(&effects),
        [AgentCommand::Cancel { session: S }]
    );
    assert!(transcript(&editor).contains("cancelling the turn"));
}

#[test]
fn gr_in_the_transcript_reviews_the_turn() {
    let mut editor = after_a_write(ReviewPolicy::OnDemand);
    keys(&mut editor, "<C-w>k");
    assert_eq!(
        editor.current_buffer().map(|b| b.kind()),
        Some(BufferKind::AgentTranscript)
    );
    let tabs = editor.tab_count();
    keys(&mut editor, "gggr");
    assert_eq!(editor.tab_count(), tabs + 1);
}

// -------------------------------------------------------------------------------------------
// Review M8 regressions.
// -------------------------------------------------------------------------------------------

fn prompt_message(editor: &Editor) -> String {
    editor
        .prompt()
        .map(|p| p.message.clone())
        .unwrap_or_default()
}

fn terminal(command: &str) -> crate::core::agent::protocol::AgentRequest {
    crate::core::agent::protocol::AgentRequest::CreateTerminal {
        command: command.into(),
        args: Vec::new(),
        env: Vec::new(),
        cwd: None,
        output_limit: None,
    }
}

/// The requests whose commands `effects` run.
fn runs(effects: &[Effect]) -> Vec<RequestId> {
    agent_commands(effects)
        .into_iter()
        .filter_map(|c| match c {
            AgentCommand::RunTerminal { id, .. } => Some(id),
            _ => None,
        })
        .collect()
}

/// Answers a write as the file service would when it fails.
fn failed(editor: &mut Editor, request: &WriteRequest) -> Vec<Effect> {
    editor.handle(Event::Service(ServiceMessage::FileWritten {
        buffer: request.buffer,
        revision: request.revision,
        location: request.location.clone(),
        result: Err(crate::core::event::WriteFailure::PermissionDenied {
            detail: "read-only file system".into(),
        }),
    }))
}

/// A permission request of a call of `kind` (none: the kind its notifications gave), with
/// the agent's three usual answers.
fn permission_of(id: &str, kind: Option<ToolKind>) -> crate::core::agent::protocol::AgentRequest {
    crate::core::agent::protocol::AgentRequest::Permission {
        tool_call: ToolCallPatch {
            id: id.into(),
            title: Some("A call".into()),
            kind,
            ..ToolCallPatch::default()
        },
        options: vec![
            PermissionOption {
                id: "yes".into(),
                name: "Allow".into(),
                kind: PermissionKind::AllowOnce,
            },
            PermissionOption {
                id: "always".into(),
                name: "Always".into(),
                kind: PermissionKind::AllowAlways,
            },
            PermissionOption {
                id: "no".into(),
                name: "Reject".into(),
                kind: PermissionKind::RejectOnce,
            },
        ],
    }
}

const WRITE_CHOICES: [&str; 3] = ["Refuse", "Allow once", "Session"];

#[test]
fn a_command_allowed_once_does_not_allow_the_next() {
    // Review M8 C-2: "Allow once" let every later command of the turn run unasked.
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    request(&mut editor, 5, terminal("ls"));
    let effects = keys(&mut editor, "a");
    assert_eq!(runs(&effects), [RequestId::Number(5)]);
    let effects = request(&mut editor, 6, terminal("rm"));
    assert!(runs(&effects).is_empty());
    assert_eq!(choices(&editor), WRITE_CHOICES);
    // Session allows this command and the later ones.
    let effects = keys(&mut editor, "s");
    assert_eq!(runs(&effects), [RequestId::Number(6)]);
    let effects = request(&mut editor, 7, terminal("make"));
    assert!(editor.prompt().is_none());
    assert_eq!(runs(&effects), [RequestId::Number(7)]);
}

#[test]
fn an_allowed_command_call_runs_its_own_command_and_no_other() {
    // Review M8 C-2: allowing a call that runs a command allowed every command, and every
    // write, of the turn.
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    request(&mut editor, 7, permission_of("t1", Some(ToolKind::Execute)));
    let message = prompt_message(&editor);
    assert!(
        message.contains("lets the agent run one command"),
        "{message}"
    );
    keys(&mut editor, "1");
    let effects = request(&mut editor, 8, terminal("ls"));
    assert!(editor.prompt().is_none());
    assert_eq!(runs(&effects), [RequestId::Number(8)]);
    assert!(transcript(&editor).contains("running ls under the permission you gave"));
    // The next command is asked about, and so is a write.
    let effects = request(&mut editor, 9, terminal("rm"));
    assert!(runs(&effects).is_empty());
    assert_eq!(choices(&editor), WRITE_CHOICES);
    keys(&mut editor, "<Esc>");
    request(
        &mut editor,
        10,
        write_request("/test/a.rs", Place::Inside, "x\n"),
    );
    assert_eq!(choices(&editor), WRITE_CHOICES);
}

#[test]
fn an_unused_command_permission_ends_with_its_turn() {
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    request(&mut editor, 7, permission_of("t1", Some(ToolKind::Execute)));
    keys(&mut editor, "2");
    end_turn(&mut editor, 1);
    send_prompt(&mut editor, "again");
    let effects = request(&mut editor, 8, terminal("ls"));
    assert!(runs(&effects).is_empty());
    assert_eq!(choices(&editor), WRITE_CHOICES);
}

#[test]
fn a_permission_takes_the_kind_its_call_was_announced_with() {
    // Review M8 C-2: a request whose patch left out the kind counted as an edit.
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    send(
        &mut editor,
        AgentEvent::Update {
            session: S,
            update: Box::new(SessionUpdate::ToolCall(
                crate::core::agent::protocol::ToolCall {
                    id: "t1".into(),
                    title: "Read a.rs".into(),
                    kind: ToolKind::Read,
                    status: crate::core::agent::protocol::ToolStatus::Pending,
                    locations: Vec::new(),
                    content: Vec::new(),
                },
            )),
        },
    );
    request(&mut editor, 7, permission_of("t1", None));
    assert!(prompt_message(&editor).contains("(Read)"));
    keys(&mut editor, "2");
    // Allowing a read allows no write, and no command.
    request(
        &mut editor,
        8,
        write_request("/test/a.rs", Place::Inside, "x\n"),
    );
    assert_eq!(choices(&editor), WRITE_CHOICES);
    keys(&mut editor, "<Esc>");
    let effects = request(&mut editor, 9, terminal("ls"));
    assert!(runs(&effects).is_empty());
    assert_eq!(choices(&editor), WRITE_CHOICES);
}

#[test]
fn a_permission_of_no_known_kind_allows_only_its_call() {
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    request(&mut editor, 7, permission_of("t1", Some(ToolKind::Other)));
    let effects = keys(&mut editor, "2");
    assert_eq!(
        replies(&effects),
        [(
            RequestId::Number(7),
            Reply::Permission(Some("always".into()))
        )]
    );
    request(
        &mut editor,
        8,
        write_request("/test/a.rs", Place::Inside, "x\n"),
    );
    assert_eq!(choices(&editor), WRITE_CHOICES);
}

#[test]
fn reject_picks_the_agent_s_rejection_also_when_it_rejects_for_good() {
    // Review M8 M-2: without a "reject once" answer, Esc sent "cancelled", which ACP keeps
    // for cancelled turns.
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    request(
        &mut editor,
        7,
        crate::core::agent::protocol::AgentRequest::Permission {
            tool_call: ToolCallPatch {
                id: "t1".into(),
                kind: Some(ToolKind::Edit),
                ..ToolCallPatch::default()
            },
            options: vec![
                PermissionOption {
                    id: "yes".into(),
                    name: "Allow".into(),
                    kind: PermissionKind::AllowOnce,
                },
                PermissionOption {
                    id: "never".into(),
                    name: "Never".into(),
                    kind: PermissionKind::RejectAlways,
                },
            ],
        },
    );
    assert_eq!(choices(&editor), ["Reject", "1 Allow", "2 Never"]);
    let effects = keys(&mut editor, "<Esc>");
    assert_eq!(
        replies(&effects),
        [(
            RequestId::Number(7),
            Reply::Permission(Some("never".into()))
        )]
    );
}

#[test]
fn requests_outside_a_turn_are_refused() {
    // Review M8 M-3: outside a turn, nothing could cancel an agent's questions.
    let mut editor = ready();
    let effects = request(&mut editor, 3, permission());
    assert_eq!(
        replies(&effects),
        [(
            RequestId::Number(3),
            Reply::Error("no turn is running".into())
        )]
    );
    assert!(editor.prompt().is_none());
    let effects = request(
        &mut editor,
        4,
        crate::core::agent::protocol::AgentRequest::ReadFile {
            path: path("/test/a.rs"),
            place: Place::Inside,
            line: None,
            limit: None,
        },
    );
    assert_eq!(
        replies(&effects),
        [(
            RequestId::Number(4),
            Reply::Error("no turn is running".into())
        )]
    );
    let effects = request(&mut editor, 5, terminal("ls"));
    assert!(runs(&effects).is_empty());
    assert!(editor.prompt().is_none());
}

/// The window that shows the transcript.
fn transcript_window(editor: &Editor) -> crate::core::layout::WindowId {
    editor
        .window_ids()
        .into_iter()
        .find(|&id| {
            editor
                .window_by_id(id)
                .and_then(|w| editor.buffer(w.buffer()))
                .is_some_and(|b| b.kind() == BufferKind::AgentTranscript)
        })
        .expect("a transcript window")
}

#[test]
fn wiping_out_the_pane_s_buffers_makes_them_again() {
    // Review M8 H-1: the session kept the wiped-out buffers, and showing the pane again put
    // a window on a buffer that did not exist, which `Editor::handle`'s contract caught.
    let mut editor = ready();
    send_prompt(&mut editor, "hello there");
    keys(&mut editor, ":bwipeout<CR>");
    keys(&mut editor, ":Agent show 1<CR>");
    assert_eq!(
        editor.current_buffer().map(|b| b.kind()),
        Some(BufferKind::AgentPrompt)
    );
    keys(&mut editor, "<C-w>k:bwipeout!<CR>");
    keys(&mut editor, ":Agent show 1<CR>");
    // The transcript is rendered into its new buffer whole.
    let text = transcript(&editor);
    assert!(text.contains("hello there"), "{text}");
    assert!(text.contains("starting claude"), "{text}");
    let effects = keys(&mut editor, "ianother<Esc>");
    assert!(agent_commands(&effects).is_empty());
}

#[test]
fn an_unloaded_transcript_is_rendered_again_whole() {
    // Review M8 H-1: unloading the transcript emptied it, and later text was written after
    // nothing.
    let mut editor = ready();
    send_prompt(&mut editor, "hello there");
    keys(&mut editor, "<C-w>k:bdelete!<CR>");
    send(
        &mut editor,
        AgentEvent::Update {
            session: S,
            update: Box::new(SessionUpdate::AgentText("an answer".into())),
        },
    );
    keys(&mut editor, ":Agent show 1<CR>");
    let text = transcript(&editor);
    assert!(text.contains("starting claude"), "{text}");
    assert!(text.contains("hello there"), "{text}");
    assert!(text.contains("an answer"), "{text}");
}

#[test]
fn closing_the_transcript_window_with_nohidden_keeps_its_text() {
    let mut editor = ready();
    keys(&mut editor, ":set nohidden<CR>");
    keys(&mut editor, "<C-w>k:q<CR>");
    assert!(transcript(&editor).contains("starting claude"));
    keys(&mut editor, ":Agent show 1<CR>");
    assert!(transcript(&editor).contains("starting claude"));
}

#[test]
fn a_transcript_scrolled_back_stays_where_the_user_left_it() {
    // Review M8 M-1: every piece of streamed text moved it to the end while the user was
    // in another window.
    let mut editor = ready();
    send_prompt(&mut editor, "go");
    send(
        &mut editor,
        AgentEvent::Update {
            session: S,
            update: Box::new(SessionUpdate::AgentText("one\n\ntwo\n\nthree\n".into())),
        },
    );
    let window = transcript_window(&editor);
    let line = |editor: &Editor| {
        editor
            .window_by_id(window)
            .map(|w| w.cursor().line.get())
            .unwrap_or_default()
    };
    keys(&mut editor, "<C-w>kgg<C-w>j");
    send(
        &mut editor,
        AgentEvent::Update {
            session: S,
            update: Box::new(SessionUpdate::AgentText("four\n\nfive\n".into())),
        },
    );
    assert_eq!(line(&editor), 0);
    // Back at the end, it follows again.
    keys(&mut editor, "<C-w>kG<C-w>j");
    send(
        &mut editor,
        AgentEvent::Update {
            session: S,
            update: Box::new(SessionUpdate::AgentText("six\n\nseven\n".into())),
        },
    );
    let last = editor
        .buffers()
        .find(|b| b.kind() == BufferKind::AgentTranscript)
        .map(|b| b.text().last_line().get())
        .unwrap_or_default();
    assert_eq!(line(&editor), last);
}

#[test]
fn a_failed_agent_save_leaves_the_change_the_agent_s() {
    // Review M8 H-4: after a failed save, the agent's next write asked whether to keep "the
    // user's" changes, and rejecting the turn asked whether to restore them.
    let mut editor = ready_with(AgentOverride {
        allow_writes: Some(true),
        review: Some(ReviewPolicy::OnDemand),
        ..AgentOverride::default()
    });
    send_prompt(&mut editor, "go");
    let effects = request(
        &mut editor,
        4,
        write_request("/test/a.rs", Place::Inside, "ONE\n"),
    );
    let requests = writes(&effects);
    let effects = failed(&mut editor, requests.first().expect("a write"));
    assert!(matches!(
        replies(&effects).as_slice(),
        [(RequestId::Number(4), Reply::Error(_))]
    ));
    let effects = request(
        &mut editor,
        5,
        write_request("/test/a.rs", Place::Inside, "ONE\nTWO\n"),
    );
    assert!(editor.prompt().is_none(), "{:?}", choices(&editor));
    let requests = writes(&effects);
    failed(&mut editor, requests.first().expect("a write"));
    end_turn(&mut editor, 1);
    let effects = keys(&mut editor, ":Agent reject<CR>");
    assert!(editor.prompt().is_none(), "{:?}", choices(&editor));
    assert_eq!(buffer_text(&editor, "/test/a.rs"), "one\ntwo");
    assert_eq!(writes(&effects).len(), 1);
}

#[test]
fn a_write_that_changes_nothing_is_not_the_turn_s() {
    // Review M8 H-4: it was recorded, and the turn asked for a review of no changes.
    let mut editor = ready_with(AgentOverride {
        allow_writes: Some(true),
        review: Some(ReviewPolicy::Always),
        ..AgentOverride::default()
    });
    send_prompt(&mut editor, "go");
    let effects = request(
        &mut editor,
        4,
        write_request("/test/a.rs", Place::Inside, "one\ntwo\n"),
    );
    assert!(writes(&effects).is_empty());
    assert_eq!(replies(&effects), [(RequestId::Number(4), Reply::Written)]);
    end_turn(&mut editor, 1);
    assert!(editor.prompt().is_none(), "{:?}", choices(&editor));
    keys(&mut editor, ":Agent reject<CR>");
    assert_eq!(
        message_text(&editor),
        "guru: no changes of the agent's to reject"
    );
}

#[test]
fn rejecting_a_write_to_a_dos_file_restores_it_without_asking() {
    // Review M8 H-4: the turn recorded the agent's carriage returns, which the buffer does
    // not hold, so the file always looked changed since.
    let dos = LoadedFile {
        metadata: FileMetadata {
            line_ending: crate::core::buffer::LineEnding::Dos,
            ..loaded("one\ntwo").metadata
        },
        ..loaded("one\ntwo")
    };
    let mut editor = ready_on(
        AgentOverride {
            allow_writes: Some(true),
            review: Some(ReviewPolicy::OnDemand),
            ..AgentOverride::default()
        },
        &dos,
    );
    send_prompt(&mut editor, "go");
    let effects = request(
        &mut editor,
        4,
        write_request("/test/a.rs", Place::Inside, "ONE\r\ntwo\r\n"),
    );
    assert_eq!(buffer_text(&editor, "/test/a.rs"), "ONE\ntwo");
    let requests = writes(&effects);
    written(&mut editor, requests.first().expect("a write"));
    end_turn(&mut editor, 1);
    let effects = keys(&mut editor, ":Agent reject<CR>");
    assert!(editor.prompt().is_none(), "{:?}", choices(&editor));
    assert_eq!(buffer_text(&editor, "/test/a.rs"), "one\ntwo");
    assert_eq!(writes(&effects).len(), 1);
}

#[test]
fn a_file_that_is_one_line_break_reads_as_one() {
    // Review M8 H-4: it read as nothing.
    let newline = LoadedFile {
        bytes: 1,
        ..loaded("")
    };
    let mut editor = ready_on(AgentOverride::default(), &newline);
    send_prompt(&mut editor, "go");
    let read = crate::core::agent::protocol::AgentRequest::ReadFile {
        path: path("/test/a.rs"),
        place: Place::Inside,
        line: None,
        limit: None,
    };
    let effects = request(&mut editor, 3, read);
    assert_eq!(
        replies(&effects),
        [(RequestId::Number(3), Reply::Content("\n".into()))]
    );
}

#[test]
fn an_empty_file_reads_as_nothing() {
    let empty = LoadedFile {
        metadata: FileMetadata {
            end_of_line: false,
            ..loaded("").metadata
        },
        ..loaded("")
    };
    let mut editor = ready_on(AgentOverride::default(), &empty);
    send_prompt(&mut editor, "go");
    let read = crate::core::agent::protocol::AgentRequest::ReadFile {
        path: path("/test/a.rs"),
        place: Place::Inside,
        line: None,
        limit: None,
    };
    let effects = request(&mut editor, 3, read);
    assert_eq!(
        replies(&effects),
        [(RequestId::Number(3), Reply::Content(String::new()))]
    );
}

#[test]
fn an_agent_s_new_file_makes_its_directories_and_w_does_not() {
    // Review M8 H-3: a new file in a new directory could not be written.
    let mut editor = ready_with(AgentOverride {
        allow_writes: Some(true),
        ..AgentOverride::default()
    });
    send_prompt(&mut editor, "go");
    let effects = request(
        &mut editor,
        4,
        write_request("/test/sub/dir/new.rs", Place::Inside, "x\n"),
    );
    let effects = answer_loads(&mut editor, effects);
    let requests = writes(&effects);
    let [save] = requests.as_slice() else {
        panic!("expected one write, got {requests:?}");
    };
    assert!(save.create_dirs);
    written(&mut editor, save);
    let effects = keys(&mut editor, "<C-w>h:w<CR>");
    let requests = writes(&effects);
    let [save] = requests.as_slice() else {
        panic!("expected one write, got {requests:?}");
    };
    assert!(!save.create_dirs);
}

#[test]
fn a_new_file_the_turn_could_not_save_is_dropped_on_reject() {
    let mut editor = ready_with(AgentOverride {
        allow_writes: Some(true),
        review: Some(ReviewPolicy::OnDemand),
        ..AgentOverride::default()
    });
    send_prompt(&mut editor, "go");
    let effects = request(
        &mut editor,
        4,
        write_request("/test/new.rs", Place::Inside, "x\n"),
    );
    let effects = answer_loads(&mut editor, effects);
    let requests = writes(&effects);
    failed(&mut editor, requests.first().expect("a write"));
    end_turn(&mut editor, 1);
    let effects = keys(&mut editor, ":Agent reject<CR>");
    // The file was never made: nothing is deleted, and its buffer goes.
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::TreeOperation(_)))
    );
    assert!(transcript(&editor).contains("dropped /test/new.rs, which turn 1 did not save"));
    let location = Location::local(path("/test/new.rs"));
    assert!(
        !editor
            .buffers()
            .any(|b| b.location() == Some(&location) && b.is_modified())
    );
}

#[test]
fn deleting_a_created_file_the_user_changed_takes_its_buffer_too() {
    // Review M8 M-4: its changed buffer stayed, for a file that no longer exists, and kept
    // guru from quitting.
    let mut editor = ready_with(AgentOverride {
        allow_writes: Some(true),
        review: Some(ReviewPolicy::OnDemand),
        ..AgentOverride::default()
    });
    send_prompt(&mut editor, "go");
    let effects = request(
        &mut editor,
        4,
        write_request("/test/new.rs", Place::Inside, "x\n"),
    );
    let effects = answer_loads(&mut editor, effects);
    let requests = writes(&effects);
    written(&mut editor, requests.first().expect("a write"));
    end_turn(&mut editor, 1);
    keys(&mut editor, "<C-w>h:e /test/new.rs<CR>Ay<Esc>");
    let effects = keys(&mut editor, ":Agent reject<CR>");
    assert!(effects.is_empty() || writes(&effects).is_empty());
    assert_eq!(choices(&editor), ["Keep it", "Restore"]);
    let effects = keys(&mut editor, "r");
    let operation = effects
        .iter()
        .find_map(|e| match e {
            Effect::TreeOperation(op) => Some(op.clone()),
            _ => None,
        })
        .expect("a deletion");
    editor.handle(Event::Service(ServiceMessage::TreeOperationDone {
        operation,
        result: Ok(()),
    }));
    let location = Location::local(path("/test/new.rs"));
    assert!(
        !editor
            .buffers()
            .any(|b| b.location() == Some(&location) && b.is_modified())
    );
}

#[test]
fn a_review_from_the_file_tree_takes_a_file_window_s_options() {
    // Review M8 M-4: its tab pages copied the tree window's options.
    let mut editor = after_a_write(ReviewPolicy::OnDemand);
    keys(&mut editor, ":Tree<CR>");
    assert_eq!(
        editor.current_buffer().map(|b| b.kind()),
        Some(BufferKind::Tree)
    );
    keys(&mut editor, ":Agent review<CR>");
    let cursorline: Vec<bool> = editor
        .window_ids()
        .into_iter()
        .filter_map(|id| editor.window_by_id(id))
        .filter(|w| {
            editor
                .buffer(w.buffer())
                .is_some_and(|b| matches!(b.kind(), BufferKind::File | BufferKind::DiffBase))
        })
        .map(|w| {
            w.options().get(crate::core::options::OptionId::CursorLine)
                == Some(&crate::core::options::OptionValue::Bool(true))
        })
        .collect();
    assert_eq!(cursorline, [false, false]);
}

#[test]
fn clean_starts_of_two_sessions_both_send() {
    // Review M8 M-5: the second session's "Save and send" took the first one's place, and
    // the first prompt was never sent.
    let mut editor = ready();
    keys(&mut editor, "<C-w>hx<C-w>l<C-w>j");
    send_prompt(&mut editor, "one");
    let effects = keys(&mut editor, "s");
    let first = writes(&effects);
    let s2 = SessionId(2);
    keys(&mut editor, ":Agent new<CR>");
    send(
        &mut editor,
        AgentEvent::Started {
            session: s2,
            info: Box::new(AgentInfo {
                session_id: "s-2".into(),
                ..AgentInfo::default()
            }),
        },
    );
    send_prompt(&mut editor, "two");
    assert_eq!(
        choices(&editor),
        ["Cancel", "Save and send", "Ignore and send"]
    );
    let effects = keys(&mut editor, "s");
    assert!(writes(&effects).is_empty(), "the second save waits");
    let prompted = |effects: &[Effect]| -> Vec<SessionId> {
        agent_commands(effects)
            .into_iter()
            .filter_map(|c| match c {
                AgentCommand::Prompt { session, .. } => Some(session),
                _ => None,
            })
            .collect()
    };
    let effects = written(&mut editor, first.first().expect("a write"));
    let mut sent = prompted(&effects);
    let second = writes(&effects);
    let effects = written(&mut editor, second.first().expect("a second write"));
    sent.extend(prompted(&effects));
    assert_eq!(sent, [S, s2]);
}

#[test]
fn a_save_before_a_prompt_is_the_user_s() {
    // Review M8 M-5: the user's changes were saved as an agent's are, unformatted and with
    // directories made.
    let mut editor = ready();
    keys(&mut editor, "<C-w>hx<C-w>l<C-w>j");
    send_prompt(&mut editor, "go");
    let effects = keys(&mut editor, "s");
    let requests = writes(&effects);
    let [save] = requests.as_slice() else {
        panic!("expected one write, got {requests:?}");
    };
    assert!(!save.create_dirs);
}

#[test]
fn an_ssh_sign_in_leaves_the_agent_s_environment_off_its_command_line() {
    // Review M8 H-5: `ssh -t` carries variables only on its command line, where every user
    // of this machine can read them.
    let mut editor = ready_with(AgentOverride {
        environment: Some(vec![("API_KEY".into(), "s3cr3t".into())]),
        ..AgentOverride::default()
    });
    let host = crate::core::location::SshHost::new(None, "host", None).expect("valid host");
    if let Some(session) = editor.agents.session_mut(S) {
        session.env = EnvId::Ssh(host);
    }
    send(
        &mut editor,
        AgentEvent::AuthRequired {
            session: S,
            methods: vec![AuthMethod {
                id: "login".into(),
                name: "Log in".into(),
                description: None,
                terminal_args: Some(vec!["--login".into()]),
                terminal_env: vec![("MODE".into(), "x".into())],
            }],
            command: vec!["claude-agent-acp".into()],
        },
    );
    let effects = keys(&mut editor, "1");
    let job = effects
        .iter()
        .find_map(|e| match e {
            Effect::RunShell(job) => Some(job.clone()),
            _ => None,
        })
        .expect("a shell job");
    assert_eq!(job.environment, [("MODE".to_string(), "x".to_string())]);
    let text = transcript(&editor);
    assert!(
        text.contains("the environment of [agents.claude] stays off the sign-in"),
        "{text}"
    );
    assert!(!text.contains("s3cr3t"));
}

#[test]
fn a_reloaded_configuration_applies_to_new_sessions() {
    // Review M8 L-2: `:Config reload` left the agents as they were.
    let mut editor = ready();
    keys(&mut editor, ":Agent new extra<CR>");
    assert!(message_text(&editor).contains("no agent named extra"));
    let update = crate::core::event::ConfigUpdate {
        options: Vec::new(),
        leader: crate::core::keymap::KeyInput::char('\\'),
        mappings: Vec::new(),
        presentation: Default::default(),
        quickfix: Default::default(),
        lsp: crate::core::lsp::config::LspConfig::default(),
        agents: AgentsConfig::new(&[AgentOverride {
            name: "extra".into(),
            command: Some("extra-agent".into()),
            ..AgentOverride::default()
        }]),
        errors: Vec::new(),
    };
    editor.handle(Event::Service(ServiceMessage::ConfigLoaded(Box::new(
        update,
    ))));
    let effects = keys(&mut editor, ":Agent new extra<CR>");
    assert!(matches!(
        agent_commands(&effects).as_slice(),
        [AgentCommand::Start { start, .. }] if start.config.name == "extra"
    ));
}

#[test]
fn what_is_typed_in_the_pane_stays_out_of_the_saved_histories() {
    // Review M8 M-4: a search in a conversation was saved with the histories.
    let mut editor = ready();
    keys(&mut editor, "<C-w>k/claude<CR>");
    assert!(
        editor.saved_state().search_history.is_empty(),
        "{:?}",
        editor.saved_state().search_history
    );
    // A search in a file is saved.
    keys(&mut editor, "<C-w>h/two<CR>");
    assert_eq!(editor.saved_state().search_history.len(), 1);
}

#[test]
fn the_version_from_before_a_turn_of_a_skip_listed_file_is_skip_listed() {
    // Review M8 M-4.
    let mut editor = ready_with(AgentOverride {
        allow_writes: Some(true),
        review: Some(ReviewPolicy::OnDemand),
        ..AgentOverride::default()
    });
    let location = Location::local(path("/test/a.rs"));
    let buffer = editor
        .buffers()
        .find(|b| b.location() == Some(&location))
        .map(|b| b.id())
        .expect("a.rs");
    editor.handle(Event::Service(ServiceMessage::FileClassified {
        buffer,
        location,
        skip_listed: true,
    }));
    send_prompt(&mut editor, "go");
    let effects = request(
        &mut editor,
        4,
        write_request("/test/a.rs", Place::Inside, "ONE\n"),
    );
    let requests = writes(&effects);
    written(&mut editor, requests.first().expect("a write"));
    end_turn(&mut editor, 1);
    keys(&mut editor, ":Agent review<CR>");
    let base = editor
        .buffers()
        .find(|b| b.kind() == BufferKind::DiffBase)
        .expect("a diff base");
    assert!(base.is_skip_listed());
}
