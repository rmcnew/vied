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
                Ok(loaded("one\ntwo"))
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
    let mut editor = Editor::new(config(overrides), Arc::new(ManualClock::default()));
    let effects = editor.open(vec![Location::local(path("/test/a.rs"))]);
    answer_loads(&mut editor, effects);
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
    assert_eq!(message_text(&editor), "vied: the prompt is empty");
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
    assert_eq!(choices(&editor), ["Reject", "Allow once", "Session"]);
    let message = editor
        .prompt()
        .map(|p| p.message.clone())
        .unwrap_or_default();
    assert!(message.contains("asks permission: Edit a.rs"), "{message}");
    let effects = keys(&mut editor, "a");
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
    keys(&mut editor, "s");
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
        "vied: no changes of the agent's to reject"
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
    assert_eq!(message_text(&editor), "vied: accepted turn 1");
    keys(&mut editor, ":Agent reject<CR>");
    assert_eq!(
        message_text(&editor),
        "vied: no changes of the agent's to reject"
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
    assert_eq!(message_text(&editor), "vied: unknown :Agent command: dance");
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
