//! The editor's LSP client against scripted service events (plan M5.1–M5.7): trust, document
//! synchronization, diagnostics, features, and edits.

use std::str::FromStr;
use std::sync::Arc;

use serde_json::{Value, json};

use super::Editor;
use super::tests::{classify, files_config, keys, message_text};
use crate::core::buffer::{BufferId, FileMetadata};
use crate::core::clock::ManualClock;
use crate::core::event::{Effect, Event, LoadedFile, ServiceMessage};
use crate::core::location::{EnvId, EnvPath, Location};
use crate::core::lsp::position::{PositionEncoding, from_lsp};
use crate::core::lsp::protocol::{
    ClientNotification, ClientRequest, ClientResponse, ContentChange, FoundRoot, LspCommand,
    LspEvent, RequestId, ServerKey, ServerRequest, StartedServer,
};
use crate::core::state::SavedState;
use crate::core::text::{Edit, Text, Transaction};
use crate::core::trust::{SavedTrust, TrustDecision};

fn path(p: &str) -> EnvPath {
    EnvPath::new(p).expect("absolute")
}

fn key() -> ServerKey {
    ServerKey {
        env: EnvId::Local,
        name: "rust-analyzer".into(),
        root: path("/test"),
    }
}

fn uri(name: &str) -> lsp_types::Uri {
    lsp_types::Uri::from_str(&format!("file:///test/{name}")).expect("a URI")
}

fn commands(effects: &[Effect]) -> Vec<LspCommand> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Lsp(c) => Some((**c).clone()),
            _ => None,
        })
        .collect()
}

fn send(editor: &mut Editor, event: LspEvent) -> Vec<Effect> {
    editor.handle(Event::Service(ServiceMessage::Lsp(Box::new(event))))
}

/// Reads the files the effects ask for, each with `text`, and returns the other effects.
fn read(editor: &mut Editor, effects: Vec<Effect>, text: &str) -> Vec<Effect> {
    let mut out = Vec::new();
    for effect in effects {
        let Effect::LoadFile { buffer, .. } = effect else {
            out.push(effect);
            continue;
        };
        classify(editor, buffer);
        out.extend(editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(LoadedFile {
                text: Text::from(text),
                metadata: FileMetadata {
                    end_of_line: true,
                    ..FileMetadata::default()
                },
                bytes: u64::try_from(text.len()).unwrap_or(0),
            }),
        })));
    }
    out
}

/// An editor with `/test/a.rs` holding `text`, after the state file was read with `trust`
/// and no project configuration was found.
fn editor_on(text: &str, trust: Vec<SavedTrust>) -> (Editor, Arc<ManualClock>, Vec<Effect>) {
    editor_in_project(text, trust, None)
}

/// An editor with `/test/a.rs` holding `text`, after the state file was read with `trust`
/// and the project configuration looked for found `project`, as the files service answers.
fn editor_in_project(
    text: &str,
    trust: Vec<SavedTrust>,
    project: Option<crate::core::trust::ProjectConfigFile>,
) -> (Editor, Arc<ManualClock>, Vec<Effect>) {
    let clock = Arc::new(ManualClock::default());
    let mut editor = Editor::new(files_config(), clock.clone());
    let effects = editor.open(vec![Location::local(path("/test/a.rs"))]);
    let mut effects = read(&mut editor, effects, text);
    effects.extend(state_loaded(&mut editor, trust, project));
    (editor, clock, effects)
}

/// The state file was read with `trust`, and the project configuration looked for found
/// `project`.
fn state_loaded(
    editor: &mut Editor,
    trust: Vec<SavedTrust>,
    project: Option<crate::core::trust::ProjectConfigFile>,
) -> Vec<Effect> {
    let mut effects = editor.handle(Event::Service(ServiceMessage::StateLoaded {
        state: Box::new(SavedState {
            trust,
            ..SavedState::default()
        }),
        notice: None,
    }));
    if effects
        .iter()
        .any(|e| matches!(e, Effect::FindProjectConfig { .. }))
    {
        effects.extend(
            editor.handle(Event::Service(ServiceMessage::ProjectConfigFound(
                project.map(Box::new),
            ))),
        );
    }
    effects
}

/// The configuration was read again, with these language servers.
fn config_loaded(editor: &mut Editor, lsp: crate::core::lsp::config::LspConfig) -> Vec<Effect> {
    editor.handle(Event::Service(ServiceMessage::ConfigLoaded(Box::new(
        crate::core::event::ConfigUpdate {
            options: Vec::new(),
            leader: crate::core::keymap::KeyInput::char('\\'),
            mappings: Vec::new(),
            presentation: crate::core::presentation::PresentationConfig::default(),
            quickfix: crate::core::quickfix::format::QuickfixConfig::default(),
            lsp,
            agents: crate::core::agent::config::AgentsConfig::default(),
            errors: Vec::new(),
        },
    ))))
}

fn trusted() -> Vec<SavedTrust> {
    vec![SavedTrust {
        env: "local".into(),
        root: "file:///test".into(),
        decision: TrustDecision::Trusted,
        config_hash: None,
        time: 1,
    }]
}

fn roots(buffer: BufferId) -> LspEvent {
    LspEvent::RootsFound {
        buffer,
        roots: vec![FoundRoot {
            server: "rust-analyzer".into(),
            root: path("/test"),
            installed: true,
        }],
    }
}

fn started(capabilities: Value) -> LspEvent {
    let capabilities: lsp_types::ServerCapabilities =
        serde_json::from_value(capabilities).expect("valid capabilities");
    let encoding = PositionEncoding::from_kind(capabilities.position_encoding.as_ref());
    LspEvent::Started(Box::new(StartedServer {
        key: key(),
        capabilities: Box::new(capabilities),
        encoding,
        info: None,
        pid: Some(42),
    }))
}

fn incremental(encoding: &str) -> Value {
    json!({
        "positionEncoding": encoding,
        "textDocumentSync": { "openClose": true, "change": 2 },
        "hoverProvider": true,
        "definitionProvider": true,
        "referencesProvider": true,
        "renameProvider": true,
        "documentFormattingProvider": true,
        "documentRangeFormattingProvider": true,
        "codeActionProvider": true,
        "completionProvider": { "triggerCharacters": ["."], "resolveProvider": false },
        "signatureHelpProvider": {},
        "documentSymbolProvider": true,
    })
}

/// An editor whose `a.rs` is open at a running server with these capabilities; returns the
/// effects of the event that opened the document.
fn attached(text: &str, capabilities: Value) -> (Editor, Arc<ManualClock>, BufferId, Vec<Effect>) {
    let (mut editor, clock, effects) = editor_on(text, trusted());
    let buffer = editor.window.buffer();
    assert!(
        commands(&effects)
            .iter()
            .any(|c| matches!(c, LspCommand::FindRoots { .. })),
        "the roots are asked for: {effects:?}"
    );
    let effects = send(&mut editor, roots(buffer));
    assert!(
        commands(&effects)
            .iter()
            .any(|c| matches!(c, LspCommand::Start { .. })),
        "the server starts"
    );
    let effects = send(&mut editor, started(capabilities));
    (editor, clock, buffer, effects)
}

/// Applies the changes of a `didChange` as a server would.
fn apply(copy: &mut Text, changes: &[ContentChange], encoding: PositionEncoding) {
    for change in changes {
        match change {
            ContentChange::Full(text) => *copy = text.clone(),
            ContentChange::Range { range, text } => {
                let start = from_lsp(copy, range.start, encoding).expect("in range");
                let end = from_lsp(copy, range.end, encoding).expect("in range");
                let start = copy.position_to_byte(start).expect("valid");
                let end = copy.position_to_byte(end).expect("valid");
                copy.apply(&Transaction::single(Edit::new(start..end, text.as_str())))
                    .expect("applies");
            }
        }
    }
}

/// The server's copy after the notifications among `effects`.
fn follow(copy: &mut Text, effects: &[Effect], encoding: PositionEncoding) -> Vec<i32> {
    let mut versions = Vec::new();
    for command in commands(effects) {
        if let LspCommand::Notify { notification, .. } = command {
            match notification {
                ClientNotification::DidOpen { text, version, .. } => {
                    *copy = text;
                    versions.push(version);
                }
                ClientNotification::DidChange {
                    changes, version, ..
                } => {
                    apply(copy, &changes, encoding);
                    versions.push(version);
                }
                _ => {}
            }
        }
    }
    versions
}

fn requests(effects: &[Effect]) -> Vec<(u64, ClientRequest)> {
    commands(effects)
        .into_iter()
        .filter_map(|c| match c {
            LspCommand::Request { id, request, .. } => Some((id, request)),
            _ => None,
        })
        .collect()
}

fn respond(editor: &mut Editor, id: u64, response: ClientResponse) -> Vec<Effect> {
    send(
        editor,
        LspEvent::Response {
            key: key(),
            id,
            result: Ok(response),
        },
    )
}

fn contents(editor: &Editor) -> String {
    editor.text().map(Text::contents).unwrap_or_default()
}

// -------------------------------------------------------------------------------------------
// Trust (plan M5.1).
// -------------------------------------------------------------------------------------------

#[test]
fn an_undecided_project_is_asked_about_before_a_server_starts() {
    let (mut editor, _, _) = editor_on("fn main() {}\n", Vec::new());
    let buffer = editor.window.buffer();
    let effects = send(&mut editor, roots(buffer));
    assert!(
        !commands(&effects)
            .iter()
            .any(|c| matches!(c, LspCommand::Start { .. })),
        "nothing starts before the answer"
    );
    let prompt = editor.prompt().expect("a question");
    assert!(prompt.message.contains("Trust the project /test?"));
    assert!(prompt.message.contains("rust-analyzer (rust-analyzer)"));
    // "Not now" keeps it untrusted for the session, and nothing is written.
    let effects = keys(&mut editor, "n");
    assert!(commands(&effects).is_empty());
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::SaveState { .. }))
    );
    let _ = keys(&mut editor, ":Lsp info<CR>");
    let output = editor
        .output()
        .map(|o| o.lines().collect::<Vec<_>>().join("\n"))
        .unwrap_or_default();
    assert!(output.contains("not trusted"), "{output}");
}

#[test]
fn trusting_starts_the_server_and_keeps_the_decision() {
    let (mut editor, _, _) = editor_on("fn main() {}\n", Vec::new());
    let buffer = editor.window.buffer();
    let _ = send(&mut editor, roots(buffer));
    let effects = keys(&mut editor, "t");
    assert!(
        commands(&effects)
            .iter()
            .any(|c| matches!(c, LspCommand::Start { key: k, .. } if *k == key()))
    );
    let saved = effects.iter().find_map(|e| match e {
        Effect::SaveState { state, .. } => Some(state.trust.clone()),
        _ => None,
    });
    let saved = saved.expect("the decision is written at once");
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].decision, TrustDecision::Trusted);
    assert_eq!(saved[0].root, "file:///test");
}

#[test]
fn a_distrusted_project_is_not_asked_about_again() {
    let distrusted = vec![SavedTrust {
        decision: TrustDecision::Untrusted,
        ..trusted()[0].clone()
    }];
    let (mut editor, _, _) = editor_on("fn main() {}\n", distrusted);
    let buffer = editor.window.buffer();
    let effects = send(&mut editor, roots(buffer));
    assert!(editor.prompt().is_none());
    assert!(commands(&effects).is_empty());
}

#[test]
fn trust_revoke_stops_the_projects_servers() {
    let (mut editor, _, _, _) = attached("x\n", incremental("utf-8"));
    let effects = keys(&mut editor, ":Trust revoke<CR>");
    assert!(
        commands(&effects)
            .iter()
            .any(|c| matches!(c, LspCommand::Stop { .. })),
        "{effects:?}"
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::SaveState { .. }))
    );
    let _ = keys(&mut editor, ":Trust show<CR>");
    assert_eq!(
        message_text(&editor),
        "vied: no project has been trusted or distrusted"
    );
}

/// The service found `root` as the root of the current buffer's server.
fn root_at(buffer: BufferId, root: &str) -> LspEvent {
    LspEvent::RootsFound {
        buffer,
        roots: vec![FoundRoot {
            server: "rust-analyzer".into(),
            root: path(root),
            installed: true,
        }],
    }
}

fn starts(effects: &[Effect]) -> Vec<EnvPath> {
    commands(effects)
        .into_iter()
        .filter_map(|c| match c {
            LspCommand::Start { key, .. } => Some(key.root),
            _ => None,
        })
        .collect()
}

#[test]
fn trusting_a_directory_starts_nothing_in_a_sibling_whose_name_it_begins() {
    // Review M5 H-2: `/test` does not cover `/test-other`.
    let (mut editor, _, _) = editor_on("fn main() {}\n", Vec::new());
    let buffer = editor.window.buffer();
    let _ = send(&mut editor, root_at(buffer, "/test-other"));
    assert!(
        editor
            .prompt()
            .is_some_and(|p| p.message.contains("/test-other"))
    );
    let _ = keys(&mut editor, "n");
    let _ = keys(&mut editor, ":Trust /test<CR>");
    assert!(
        editor
            .prompt()
            .is_some_and(|p| p.message.contains("Trust the project /test?")),
        "{:?}",
        editor.prompt()
    );
    let effects = keys(&mut editor, "t");
    assert_eq!(starts(&effects), Vec::<EnvPath>::new(), "{effects:?}");
}

#[test]
fn trusting_a_directory_starts_servers_of_projects_inside_it() {
    let (mut editor, _, _) = editor_on("fn main() {}\n", Vec::new());
    let buffer = editor.window.buffer();
    let _ = send(&mut editor, root_at(buffer, "/test/sub"));
    let _ = keys(&mut editor, "n");
    let _ = keys(&mut editor, ":Trust /test<CR>");
    let effects = keys(&mut editor, "t");
    assert_eq!(starts(&effects), [path("/test/sub")]);
}

#[test]
fn trusting_a_directory_keeps_a_kept_distrust_of_a_project_inside_it() {
    let distrusted = vec![SavedTrust {
        root: "file:///test/sub".into(),
        decision: TrustDecision::Untrusted,
        ..trusted()[0].clone()
    }];
    let (mut editor, _, _) = editor_on("fn main() {}\n", distrusted);
    let buffer = editor.window.buffer();
    let _ = send(&mut editor, root_at(buffer, "/test/sub"));
    assert!(editor.prompt().is_none());
    let _ = keys(&mut editor, ":Trust /test<CR>");
    let effects = keys(&mut editor, "t");
    assert_eq!(starts(&effects), Vec::<EnvPath>::new(), "{effects:?}");
}

#[test]
fn revoking_a_directory_stops_no_server_of_a_sibling_whose_name_it_begins() {
    let mut records = trusted();
    records.push(SavedTrust {
        root: "file:///test-other".into(),
        ..trusted()[0].clone()
    });
    let (mut editor, _, _) = editor_on("fn main() {}\n", records);
    let buffer = editor.window.buffer();
    let effects = send(&mut editor, root_at(buffer, "/test-other"));
    assert_eq!(starts(&effects), [path("/test-other")]);
    let effects = keys(&mut editor, ":Trust revoke /test<CR>");
    assert!(
        !commands(&effects)
            .iter()
            .any(|c| matches!(c, LspCommand::Stop { .. })),
        "{effects:?}"
    );
}

#[test]
fn revoking_a_project_covered_from_above_names_the_decision_that_covers_it() {
    let (mut editor, _, _) = editor_on("fn main() {}\n", trusted());
    let effects = keys(&mut editor, ":Trust revoke /test/sub<CR>");
    assert_eq!(
        message_text(&editor),
        "vied: /test/sub has no decision of its own; the decision about /test covers it \
         (:Trust revoke /test takes that back)"
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::SaveState { .. }))
    );
}

// -------------------------------------------------------------------------------------------
// Synchronization (plan M5.3).
// -------------------------------------------------------------------------------------------

#[test]
fn the_servers_copy_follows_the_buffer_in_both_encodings() {
    for encoding in ["utf-8", "utf-16"] {
        let (mut editor, _, _, effects) = attached("aé😀\nline two\n", incremental(encoding));
        let lsp_encoding = PositionEncoding::from_kind(Some(&encoding.to_string().into()));
        let mut copy = Text::new();
        let mut versions = follow(&mut copy, &effects, lsp_encoding);
        assert_eq!(
            copy.contents(),
            "aé😀\nline two\n",
            "didOpen sends the text"
        );
        for typed in [
            "A😀b<Esc>",
            "jdd",
            "ggo€x<Esc>",
            "u",
            "<C-r>",
            ":%s/e/É/g<CR>",
        ] {
            let effects = keys(&mut editor, typed);
            versions.extend(follow(&mut copy, &effects, lsp_encoding));
            assert_eq!(
                copy.contents(),
                contents(&editor),
                "{encoding} after {typed}"
            );
        }
        let mut sorted = versions.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, versions, "versions only grow: {versions:?}");
    }
}

#[test]
fn a_change_that_could_not_be_queued_sends_the_whole_text_after_a_wait() {
    // Design §4.7: the queued changes are dropped and the whole text goes next, after a
    // wait, so that a full queue is not tried again at once.
    let (mut editor, clock, _, _) = attached("abc\n", incremental("utf-8"));
    let effects = send(
        &mut editor,
        LspEvent::Overflow {
            key: key(),
            uri: Some(uri("a.rs")),
        },
    );
    assert!(commands(&effects).is_empty(), "{effects:?}");
    let effects = keys(&mut editor, "x");
    assert!(commands(&effects).is_empty(), "{effects:?}");
    clock.advance(super::lsp::FULL_SYNC_DELAY);
    let effects = editor.handle(Event::Timer(super::lsp::LSP_SYNC_TIMER));
    let full = commands(&effects).into_iter().any(|c| {
        matches!(c, LspCommand::Notify { notification: ClientNotification::DidChange { changes, .. }, .. }
            if matches!(changes.as_slice(), [ContentChange::Full(t)] if t.contents() == "bc\n"))
    });
    assert!(full, "{effects:?}");
}

#[test]
fn a_server_that_takes_whole_texts_gets_them_after_a_delay() {
    let (mut editor, clock, _, _) = attached(
        "abc\n",
        json!({ "positionEncoding": "utf-8", "textDocumentSync": 1 }),
    );
    let effects = keys(&mut editor, "x");
    assert!(
        !commands(&effects).iter().any(|c| matches!(
            c,
            LspCommand::Notify {
                notification: ClientNotification::DidChange { .. },
                ..
            }
        )),
        "not at once"
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::SetTimer { id, .. } if *id == super::lsp::LSP_SYNC_TIMER))
    );
    clock.advance(super::lsp::FULL_SYNC_DELAY);
    let effects = editor.handle(Event::Timer(super::lsp::LSP_SYNC_TIMER));
    let sent = commands(&effects).into_iter().any(|c| {
        matches!(c, LspCommand::Notify { notification: ClientNotification::DidChange { changes, .. }, .. }
            if matches!(changes.as_slice(), [ContentChange::Full(_)]))
    });
    assert!(sent, "{effects:?}");
}

#[test]
fn wiping_a_buffer_closes_its_document_and_writing_it_saves() {
    let (mut editor, _, buffer, _) = attached("abc\n", incremental("utf-8"));
    let _ = editor.handle(Event::Service(ServiceMessage::FileWritten {
        buffer,
        revision: editor
            .buffers
            .get(buffer)
            .map(|b| b.revision())
            .expect("a buffer"),
        location: Location::local(path("/test/a.rs")),
        result: Err(crate::core::event::WriteFailure::Busy),
    }));
    let effects = keys(&mut editor, ":enew<CR>:bwipeout! #<CR>");
    assert!(
        commands(&effects).iter().any(|c| matches!(
            c,
            LspCommand::Notify { notification: ClientNotification::DidClose { uri: u }, .. } if *u == uri("a.rs")
        )),
        "{effects:?}"
    );
}

// -------------------------------------------------------------------------------------------
// Diagnostics (plan M5.4).
// -------------------------------------------------------------------------------------------

fn publish(editor: &mut Editor, line: u32, message: &str, severity: u32) -> Vec<Effect> {
    let params = serde_json::from_value(json!({
        "uri": "file:///test/a.rs",
        "diagnostics": [{
            "range": { "start": { "line": line, "character": 1 }, "end": { "line": line, "character": 3 } },
            "severity": severity,
            "source": "rustc",
            "message": message,
        }],
    }))
    .expect("valid params");
    send(
        editor,
        LspEvent::Notification {
            key: key(),
            notification: crate::core::lsp::protocol::ServerNotification::PublishDiagnostics(
                params,
            ),
        },
    )
}

#[test]
fn diagnostics_are_kept_moved_through_edits_and_listed() {
    let (mut editor, _, buffer, _) = attached("one\ntwo\nthree\n", incremental("utf-8"));
    let _ = publish(&mut editor, 1, "unused\nmore", 2);
    let all = editor.diagnostics(buffer).expect("diagnostics");
    assert_eq!(all.counts(), [0, 1, 0, 0]);
    let _ = keys(&mut editor, "ggOnew<Esc>");
    let all = editor.diagnostics(buffer).expect("diagnostics");
    assert_eq!(all.all()[0].start.line.get(), 2, "moved down a line");
    assert_eq!(
        editor.signs(
            buffer,
            crate::core::text::LineIdx::ZERO,
            crate::core::text::LineIdx::new(3)
        ),
        [(crate::core::text::LineIdx::new(2), "W".to_string())]
    );
    let _ = keys(&mut editor, "gg]d");
    assert_eq!(editor.window().cursor().line.get(), 2);
    assert_eq!(message_text(&editor), "warning: unused [rustc]");
    let _ = keys(&mut editor, "<C-w>d");
    assert_eq!(
        editor.popup().map(|p| p.lines.clone()),
        Some(vec![
            "warning: unused [rustc]".to_string(),
            "  more".to_string()
        ])
    );
    let _ = keys(&mut editor, ":Lsp diagnostics<CR>");
    let list = editor.location_list().expect("a location list");
    assert_eq!(list.len(), 1);
    // A new report replaces the old one; an empty one clears it.
    let _ = publish(&mut editor, 0, "x", 1);
    assert_eq!(
        editor.diagnostics(buffer).map(|d| d.counts()),
        Some([1, 0, 0, 0])
    );
}

/// A server's answer to `textDocument/diagnostic`.
fn report(value: Value) -> ClientResponse {
    ClientResponse::Diagnostics(Box::new(
        serde_json::from_value(value).expect("a diagnostic report"),
    ))
}

fn full_report(line: u32, result_id: &str) -> ClientResponse {
    report(json!({
        "kind": "full",
        "resultId": result_id,
        "items": [{
            "range": { "start": { "line": line, "character": 0 }, "end": { "line": line, "character": 1 } },
            "severity": 1,
            "message": "pulled",
        }],
    }))
}

/// The requests for diagnostics among `effects`.
fn pulls(effects: &[Effect]) -> Vec<(u64, lsp_types::DocumentDiagnosticParams)> {
    requests(effects)
        .into_iter()
        .filter_map(|(id, request)| match request {
            ClientRequest::Diagnostic(params) => Some((id, params)),
            _ => None,
        })
        .collect()
}

#[test]
fn diagnostics_are_asked_for_after_each_change_and_kept_apart_from_published_ones() {
    let mut capabilities = incremental("utf-8");
    capabilities["diagnosticProvider"] =
        json!({ "identifier": "ra", "interFileDependencies": true, "workspaceDiagnostics": false });
    let (mut editor, _, buffer, effects) = attached("one\ntwo\nthree\n", capabilities);
    let asked = pulls(&effects);
    assert_eq!(
        asked.len(),
        1,
        "asked once the document is open: {effects:?}"
    );
    assert_eq!(asked[0].1.identifier.as_deref(), Some("ra"));
    assert_eq!(asked[0].1.previous_result_id, None);
    let _ = respond(&mut editor, asked[0].0, full_report(1, "r1"));
    let _ = publish(&mut editor, 2, "pushed", 2);
    let counts = |editor: &Editor| editor.diagnostics(buffer).map(|d| d.counts());
    assert_eq!(
        counts(&editor),
        Some([1, 1, 0, 0]),
        "neither replaces the other"
    );

    // A change asks again with the last report's id; a newer request cancels the older one,
    // whose answer is then dropped.
    let effects = keys(&mut editor, "ggx");
    let asked = pulls(&effects);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1.previous_result_id.as_deref(), Some("r1"));
    let older = asked[0].0;
    let effects = keys(&mut editor, "x");
    assert!(
        commands(&effects)
            .iter()
            .any(|c| matches!(c, LspCommand::Cancel { id, .. } if *id == older)),
        "the older request is cancelled: {effects:?}"
    );
    let newer = pulls(&effects)[0].0;
    let _ = respond(
        &mut editor,
        older,
        report(json!({ "kind": "full", "items": [] })),
    );
    assert_eq!(
        counts(&editor),
        Some([1, 1, 0, 0]),
        "the older answer is dropped"
    );
    // "Unchanged" keeps what the server reported last.
    let _ = respond(
        &mut editor,
        newer,
        report(json!({ "kind": "unchanged", "resultId": "r3" })),
    );
    assert_eq!(counts(&editor), Some([1, 1, 0, 0]));
    let effects = keys(&mut editor, "x");
    let asked = pulls(&effects);
    assert_eq!(asked[0].1.previous_result_id.as_deref(), Some("r3"));
    // An empty report clears only what was pulled.
    let _ = respond(
        &mut editor,
        asked[0].0,
        report(json!({ "kind": "full", "items": [] })),
    );
    assert_eq!(counts(&editor), Some([0, 1, 0, 0]));

    // A refresh asks again without a change; a refused request shows nothing.
    let effects = send(
        &mut editor,
        LspEvent::Notification {
            key: key(),
            notification: crate::core::lsp::protocol::ServerNotification::DiagnosticRefresh,
        },
    );
    let asked = pulls(&effects);
    assert_eq!(asked.len(), 1, "a refresh asks again: {effects:?}");
    let _ = send(
        &mut editor,
        LspEvent::Response {
            key: key(),
            id: asked[0].0,
            result: Err("server cancelled the request".into()),
        },
    );
    assert!(
        !message_text(&editor).contains("rust-analyzer"),
        "{:?}",
        editor.message()
    );
}

#[test]
fn a_server_without_pulled_diagnostics_is_not_asked_for_them() {
    let (mut editor, _, _, effects) = attached("one\n", incremental("utf-8"));
    assert!(pulls(&effects).is_empty());
    let effects = keys(&mut editor, "x");
    assert!(pulls(&effects).is_empty());
}

/// A `$/progress` notification of `key` that begins `title` under `token`.
fn progress_begins(key: ServerKey, token: &str, title: &str) -> LspEvent {
    LspEvent::Notification {
        key,
        notification: crate::core::lsp::protocol::ServerNotification::Progress(
            lsp_types::ProgressParams {
                token: lsp_types::NumberOrString::String(token.into()),
                value: lsp_types::ProgressParamsValue::WorkDone(
                    lsp_types::WorkDoneProgress::Begin(lsp_types::WorkDoneProgressBegin {
                        title: title.into(),
                        ..lsp_types::WorkDoneProgressBegin::default()
                    }),
                ),
            },
        ),
    }
}

#[test]
fn a_server_of_the_same_name_for_another_root_keeps_its_own_progress() {
    let (mut editor, _, _, _) = attached("one\n", incremental("utf-8"));
    let other = ServerKey {
        root: path("/other"),
        ..key()
    };
    // Both use the same token, as two copies of one server do.
    let _ = send(
        &mut editor,
        progress_begins(other.clone(), "index", "Elsewhere"),
    );
    let _ = send(&mut editor, progress_begins(key(), "index", "Indexing"));
    assert_eq!(
        editor.lsp_status().as_deref(),
        Some("rust-analyzer: Indexing"),
        "the current buffer's server first"
    );
    let _ = send(&mut editor, LspEvent::Stopped { key: other });
    assert_eq!(
        editor.lsp_status().as_deref(),
        Some("rust-analyzer: Indexing"),
        "the other server's end keeps this one's"
    );
}

// -------------------------------------------------------------------------------------------
// Features (plan M5.5).
// -------------------------------------------------------------------------------------------

#[test]
fn lsp_keys_apply_only_in_a_buffer_with_a_running_server() {
    // Design G16: without a server, `K` keeps Vim's meaning ('keywordprg').
    let (mut editor, _, _) = editor_on("main\n", trusted());
    let effects = keys(&mut editor, "K");
    assert!(requests(&effects).is_empty());
    assert!(
        effects.iter().any(|e| matches!(e, Effect::RunShell(_))),
        "{effects:?}"
    );
}

#[test]
fn a_users_longer_mapping_is_waited_for_rather_than_an_lsp_key() {
    // Design G16: the user's mappings come before the LSP keys; `Kx` starts with `K`.
    let (mut editor, _, _, _) = attached("one\ntwo\n", incremental("utf-8"));
    let _ = keys(&mut editor, ":nnoremap Kx dd<CR>");
    let effects = keys(&mut editor, "K");
    assert!(requests(&effects).is_empty(), "K waits: {effects:?}");
    let _ = keys(&mut editor, "x");
    assert_eq!(contents(&editor), "two\n", "Kx ran");
    let _ = keys(&mut editor, "K");
    let effects = editor.handle(Event::Timer(super::mappings::MAPPING_TIMER));
    assert!(
        matches!(
            requests(&effects).as_slice(),
            [(_, ClientRequest::Hover(_))]
        ),
        "K alone hovers once 'timeoutlen' passes: {effects:?}"
    );
}

#[test]
fn a_users_nowait_mapping_is_not_kept_waiting_by_lsp_keys() {
    let (mut editor, _, _, _) = attached("one\ntwo\n", incremental("utf-8"));
    let _ = keys(&mut editor, ":nnoremap <lt>nowait> gr dd<CR>");
    let effects = keys(&mut editor, "gr");
    assert_eq!(contents(&editor), "two\n", "gr ran at once");
    assert!(requests(&effects).is_empty());

    let (mut editor, _, _, _) = attached("one\ntwo\n", incremental("utf-8"));
    let _ = keys(&mut editor, ":nnoremap gr dd<CR>");
    let _ = keys(&mut editor, "gr");
    assert_eq!(
        contents(&editor),
        "one\ntwo\n",
        "without <nowait>, grn may follow"
    );
}

#[test]
fn a_users_mapping_with_an_lsp_keys_keys_replaces_it() {
    let (mut editor, _, _, _) = attached("one\ntwo\n", incremental("utf-8"));
    let _ = keys(&mut editor, ":nnoremap gd dd<CR>");
    let effects = keys(&mut editor, "gd");
    assert_eq!(contents(&editor), "two\n");
    assert!(requests(&effects).is_empty());
}

#[test]
fn hover_shows_a_popup_that_the_next_key_closes() {
    let (mut editor, _, _, _) = attached("let main = 1;\n", incremental("utf-8"));
    let effects = keys(&mut editor, "wK");
    let sent = requests(&effects);
    let [(id, ClientRequest::Hover(params))] = sent.as_slice() else {
        panic!("one hover request: {effects:?}");
    };
    assert_eq!(params.text_document_position_params.position.character, 4);
    let hover = lsp_types::Hover {
        contents: lsp_types::HoverContents::Markup(lsp_types::MarkupContent {
            kind: lsp_types::MarkupKind::Markdown,
            value: "```rust\nlet main: i32\n```\n\nA *number*.".into(),
        }),
        range: None,
    };
    let _ = respond(&mut editor, *id, ClientResponse::Hover(Some(hover)));
    let lines = editor.popup().map(|p| p.lines.clone()).expect("a popup");
    assert!(
        lines.iter().any(|l| l.contains("let main: i32")),
        "{lines:?}"
    );
    let _ = keys(&mut editor, "l");
    assert!(editor.popup().is_none());
}

#[test]
fn an_answer_for_an_older_revision_shows_nothing() {
    let (mut editor, _, _, _) = attached("abc\n", incremental("utf-8"));
    let effects = keys(&mut editor, "K");
    let id = requests(&effects)[0].0;
    let _ = keys(&mut editor, "x");
    let _ = respond(
        &mut editor,
        id,
        ClientResponse::Hover(Some(lsp_types::Hover {
            contents: lsp_types::HoverContents::Scalar(lsp_types::MarkedString::String(
                "old".into(),
            )),
            range: None,
        })),
    );
    assert!(editor.popup().is_none());
}

#[test]
fn go_to_definition_jumps_and_many_places_go_to_quickfix() {
    let (mut editor, _, _, _) = attached("one\ntwo\nthree\n", incremental("utf-8"));
    let effects = keys(&mut editor, "gd");
    let id = requests(&effects)[0].0;
    let place = |line| lsp_types::Location {
        uri: uri("a.rs"),
        range: lsp_types::Range {
            start: lsp_types::Position::new(line, 1),
            end: lsp_types::Position::new(line, 1),
        },
    };
    let _ = respond(&mut editor, id, ClientResponse::Locations(vec![place(2)]));
    assert_eq!(editor.window().cursor().line.get(), 2);
    let _ = keys(&mut editor, "''");
    assert_eq!(editor.window().cursor().line.get(), 0, "a jump");
    let effects = keys(&mut editor, "grr");
    let id = requests(&effects)[0].0;
    let _ = respond(
        &mut editor,
        id,
        ClientResponse::Locations(vec![place(0), place(1)]),
    );
    let list = editor.quickfix_list().expect("a list");
    assert_eq!(list.len(), 2);
    assert_eq!(list.entries()[1].text, "two");
}

/// A place in `name` at line `line`, column `character` as the server counts.
fn place_in(name: &str, line: u32, character: u32) -> lsp_types::Location {
    lsp_types::Location {
        uri: uri(name),
        range: lsp_types::Range {
            start: lsp_types::Position::new(line, character),
            end: lsp_types::Position::new(line, character),
        },
    }
}

#[test]
fn a_definition_in_a_file_not_yet_read_lands_on_the_servers_utf16_column() {
    let (mut editor, _, _, _) = attached("x\n", incremental("utf-16"));
    let effects = keys(&mut editor, "gd");
    let id = requests(&effects)[0].0;
    let effects = respond(
        &mut editor,
        id,
        ClientResponse::Locations(vec![place_in("b.rs", 0, 2)]),
    );
    // Two units of UTF-16 are two "é", four bytes.
    let _ = read(&mut editor, effects, "ééx\n");
    assert_eq!(
        editor.current_buffer().and_then(|b| b.location()),
        Some(&Location::local(path("/test/b.rs")))
    );
    assert_eq!(editor.window().cursor().col.get(), 4, "on the 'x'");
}

#[test]
fn references_in_a_file_not_yet_read_keep_the_servers_columns_until_it_is() {
    let (mut editor, _, _, _) = attached("x\n", incremental("utf-16"));
    let effects = keys(&mut editor, "grr");
    let id = requests(&effects)[0].0;
    let _ = respond(
        &mut editor,
        id,
        ClientResponse::Locations(vec![place_in("b.rs", 0, 2), place_in("b.rs", 0, 3)]),
    );
    let list = editor.quickfix_list().expect("a list");
    assert_eq!(
        list.entries()[0].units,
        crate::core::quickfix::ColumnUnits::Utf16
    );
    let effects = keys(&mut editor, ":cfirst<CR>");
    let _ = read(&mut editor, effects, "ééx\n");
    assert_eq!(editor.window().cursor().col.get(), 4, "on the 'x'");
}

/// Capabilities with workspace symbols.
fn with_workspace_symbols() -> Value {
    let mut capabilities = incremental("utf-8");
    capabilities["workspaceSymbolProvider"] = json!(true);
    capabilities
}

/// The workspace symbol requests among `effects`, with their queries.
fn symbol_requests(effects: &[Effect]) -> Vec<(u64, String)> {
    requests(effects)
        .into_iter()
        .filter_map(|(id, r)| match r {
            ClientRequest::WorkspaceSymbol(params) => Some((id, params.query)),
            _ => None,
        })
        .collect()
}

/// The ids of the requests `effects` cancel.
fn cancelled(effects: &[Effect]) -> Vec<u64> {
    commands(effects)
        .into_iter()
        .filter_map(|c| match c {
            LspCommand::Cancel { id, .. } => Some(id),
            _ => None,
        })
        .collect()
}

/// An answer of workspace symbols: one named `name` in `a.rs`.
fn symbols_named(name: &str) -> ClientResponse {
    #[expect(deprecated, reason = "the protocol type has the deprecated field")]
    let symbol = lsp_types::SymbolInformation {
        name: name.into(),
        kind: lsp_types::SymbolKind::FUNCTION,
        tags: None,
        deprecated: None,
        location: place_in("a.rs", 0, 0),
        container_name: None,
    };
    ClientResponse::WorkspaceSymbols(Some(lsp_types::WorkspaceSymbolResponse::Flat(vec![symbol])))
}

/// Whether `effects` give a picker items.
fn fills_picker(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|e| matches!(e, Effect::PickerOpen { .. }))
}

#[test]
fn a_new_symbol_query_cancels_the_last_and_its_late_answer_is_dropped() {
    let (mut editor, _, _, _) = attached("x\n", with_workspace_symbols());
    let effects = keys(&mut editor, ":Pick symbols<CR>");
    let [(first, ref query)] = symbol_requests(&effects)[..] else {
        panic!("one request: {effects:?}");
    };
    assert_eq!(query, "");
    let effects = keys(&mut editor, "p");
    let [(second, ref query)] = symbol_requests(&effects)[..] else {
        panic!("one request: {effects:?}");
    };
    assert_eq!(query, "p");
    assert_eq!(cancelled(&effects), [first], "the empty query is cancelled");
    let effects = respond(&mut editor, first, symbols_named("everything"));
    assert!(!fills_picker(&effects), "the late answer is dropped");
    let effects = respond(&mut editor, second, symbols_named("parse"));
    assert!(fills_picker(&effects));
    let effects = keys(&mut editor, "a");
    let third = symbol_requests(&effects)[0].0;
    let effects = keys(&mut editor, "<Esc>");
    assert_eq!(cancelled(&effects), [third], "closing the picker cancels");
}

#[test]
fn typing_in_the_buffers_symbols_asks_for_no_workspace_symbols() {
    let (mut editor, _, _, _) = attached("x\n", with_workspace_symbols());
    let effects = keys(&mut editor, "gO");
    let id = requests(&effects)[0].0;
    #[expect(deprecated, reason = "the protocol type has the deprecated field")]
    let symbol = lsp_types::SymbolInformation {
        name: "main".into(),
        kind: lsp_types::SymbolKind::FUNCTION,
        tags: None,
        deprecated: None,
        location: place_in("a.rs", 0, 0),
        container_name: None,
    };
    let _ = respond(
        &mut editor,
        id,
        ClientResponse::DocumentSymbols(Some(lsp_types::DocumentSymbolResponse::Flat(vec![
            symbol,
        ]))),
    );
    let effects = keys(&mut editor, "m");
    assert!(symbol_requests(&effects).is_empty(), "{effects:?}");
}

// -------------------------------------------------------------------------------------------
// Completion (plan M5.6).
// -------------------------------------------------------------------------------------------

fn item(label: &str, insert: Option<&str>) -> lsp_types::CompletionItem {
    lsp_types::CompletionItem {
        label: label.into(),
        insert_text: insert.map(str::to_string),
        insert_text_format: insert.map(|_| lsp_types::InsertTextFormat::SNIPPET),
        kind: Some(lsp_types::CompletionItemKind::METHOD),
        ..lsp_types::CompletionItem::default()
    }
}

#[test]
fn a_trigger_character_asks_and_ctrl_y_inserts_a_snippet_as_text() {
    let (mut editor, _, _, _) = attached("v\n", incremental("utf-8"));
    let effects = keys(&mut editor, "A.");
    let sent = requests(&effects);
    let [(id, ClientRequest::Completion(_))] = sent.as_slice() else {
        panic!("a completion request: {effects:?}");
    };
    let _ = respond(
        &mut editor,
        *id,
        ClientResponse::Completion(Some(lsp_types::CompletionResponse::Array(vec![
            item("push", Some("push(${1:value})$0")),
            item("pop", None),
        ]))),
    );
    let menu = editor.completion_menu().expect("a popup");
    assert_eq!(menu.items[0], "pop  method", "sorted by label");
    assert_eq!(
        menu.selected, None,
        "nothing selected after a trigger character"
    );
    let _ = keys(&mut editor, "<C-n><C-n><C-y><Esc>");
    assert_eq!(contents(&editor), "v.push(value)\n");
}

#[test]
fn an_answer_to_a_superseded_completion_request_is_dropped() {
    let (mut editor, _, _, _) = attached("v\n", incremental("utf-8"));
    let effects = keys(&mut editor, "A<C-x><C-o>");
    let first = requests(&effects)[0].0;
    let effects = keys(&mut editor, "<C-x><C-o>");
    assert!(
        commands(&effects)
            .iter()
            .any(|c| matches!(c, LspCommand::Cancel { id, .. } if *id == first)),
        "the first request is cancelled"
    );
    let _ = respond(
        &mut editor,
        first,
        ClientResponse::Completion(Some(lsp_types::CompletionResponse::Array(vec![item(
            "old", None,
        )]))),
    );
    assert!(editor.completion_menu().is_none());
}

/// An item whose edit replaces columns `start..end` of line 0 with `new`.
fn item_editing(label: &str, start: u32, end: u32, new: &str) -> lsp_types::CompletionItem {
    lsp_types::CompletionItem {
        text_edit: Some(lsp_types::CompletionTextEdit::Edit(text_edit(
            0, start, end, new,
        ))),
        ..item(label, None)
    }
}

/// Answers the completion request among `effects` with `items`.
fn complete(
    editor: &mut Editor,
    effects: &[Effect],
    items: Vec<lsp_types::CompletionItem>,
) -> Vec<Effect> {
    let id = completion_request(effects).expect("a completion request").0;
    respond(
        editor,
        id,
        ClientResponse::Completion(Some(lsp_types::CompletionResponse::Array(items))),
    )
}

/// The completion request among `effects`.
fn completion_request(effects: &[Effect]) -> Option<(u64, lsp_types::CompletionParams)> {
    requests(effects).into_iter().find_map(|(id, r)| match r {
        ClientRequest::Completion(params) => Some((id, params)),
        _ => None,
    })
}

/// The labels the popup shows, without their kinds.
fn shown(editor: &Editor) -> Vec<String> {
    editor.completion_menu().map_or_else(Vec::new, |menu| {
        menu.items
            .iter()
            .map(|l| l.split("  ").next().unwrap_or("").to_string())
            .collect()
    })
}

#[test]
fn typing_after_a_trigger_character_narrows_the_matches() {
    // `:help popupmenu-keys`: with no match inserted, a typed character is added and
    // reduces the matches, and <BS> finds the matches for the shorter word.
    let (mut editor, _, _, _) = attached("v\n", incremental("utf-8"));
    let effects = keys(&mut editor, "A.");
    let _ = complete(
        &mut editor,
        &effects,
        vec![item("push", None), item("pop", None), item("len", None)],
    );
    assert_eq!(shown(&editor), ["len", "pop", "push"]);
    let _ = keys(&mut editor, "p");
    assert_eq!(shown(&editor), ["pop", "push"], "narrowed, not closed");
    let _ = keys(&mut editor, "u");
    assert_eq!(shown(&editor), ["push"]);
    let _ = keys(&mut editor, "<BS>");
    assert_eq!(shown(&editor), ["pop", "push"], "widened again");
    let _ = keys(&mut editor, "<C-n><C-y>");
    assert_eq!(contents(&editor), "v.pop\n");
    let _ = keys(&mut editor, "<Esc>u");
    assert_eq!(contents(&editor), "v\n", "one undo step");
}

#[test]
fn a_character_that_matches_nothing_closes_the_popup_and_stays() {
    let (mut editor, _, _, _) = attached("v\n", incremental("utf-8"));
    let effects = keys(&mut editor, "A.");
    let _ = complete(&mut editor, &effects, vec![item("push", None)]);
    let _ = keys(&mut editor, "x");
    assert!(editor.completion_menu().is_none());
    let _ = keys(&mut editor, "y<Esc>");
    assert_eq!(contents(&editor), "v.xy\n");
}

#[test]
fn a_trigger_character_typed_into_the_popup_asks_again() {
    let (mut editor, _, _, _) = attached("v\n", incremental("utf-8"));
    let effects = keys(&mut editor, "A.");
    let _ = complete(&mut editor, &effects, vec![item("field", None)]);
    let effects = keys(&mut editor, "field.");
    assert!(
        completion_request(&effects).is_some(),
        "the second '.' asks: {effects:?}"
    );
}

#[test]
fn each_item_filters_and_replaces_by_its_own_range() {
    // A postfix item replaces the receiver too, its range starting before the '.'.
    let (mut editor, _, _, _) = attached("v\n", incremental("utf-8"));
    let effects = keys(&mut editor, "A.");
    let mut postfix = item_editing("dbg", 0, 2, "dbg!(v)");
    postfix.filter_text = Some("v.dbg".into());
    let _ = complete(
        &mut editor,
        &effects,
        vec![item_editing("push", 2, 2, "push"), postfix],
    );
    assert_eq!(shown(&editor), ["dbg", "push"], "both match");
    let _ = keys(&mut editor, "<C-n><C-n>");
    assert_eq!(contents(&editor), "v.push\n", "push keeps the receiver");
    let _ = keys(&mut editor, "<C-p>");
    assert_eq!(contents(&editor), "dbg!(v)\n", "dbg replaces it");
    let _ = keys(&mut editor, "<C-y><Esc>");
    assert_eq!(contents(&editor), "dbg!(v)\n");

    let (mut editor, _, _, _) = attached("v\n", incremental("utf-8"));
    let effects = keys(&mut editor, "A.");
    let mut postfix = item_editing("dbg", 0, 2, "dbg!(v)");
    postfix.filter_text = Some("v.dbg".into());
    let _ = complete(
        &mut editor,
        &effects,
        vec![item_editing("push", 2, 2, "push"), postfix],
    );
    let _ = keys(&mut editor, "p");
    assert_eq!(
        shown(&editor),
        ["push"],
        "each filtered by what is typed of it"
    );
}

#[test]
fn an_item_whose_range_reaches_past_the_cursor_replaces_the_rest_of_the_word() {
    let (mut editor, _, _, _) = attached("foo\n", incremental("utf-8"));
    // The cursor goes between "fo" and "o".
    let effects = keys(&mut editor, "la<C-x><C-o>");
    let _ = complete(
        &mut editor,
        &effects,
        vec![item_editing("foobar", 0, 3, "foobar")],
    );
    let _ = keys(&mut editor, "<C-y>");
    assert_eq!(contents(&editor), "foobar\n");
    assert_eq!(editor.window().cursor().col.get(), 6);
    let _ = keys(&mut editor, "<Esc>u");
    assert_eq!(contents(&editor), "foo\n", "one undo step");
}

#[test]
fn a_completion_answer_after_more_typing_keeps_ranges_in_utf16() {
    // The server's columns count UTF-16 units of the line it was asked about; "é" was
    // there before the request and "pu" was typed while it was answered.
    let (mut editor, _, _, _) = attached("é\n", incremental("utf-16"));
    let effects = keys(&mut editor, "A.pu");
    let _ = complete(
        &mut editor,
        &effects,
        vec![item_editing("push", 2, 2, "push")],
    );
    assert_eq!(shown(&editor), ["push"]);
    let _ = keys(&mut editor, "<C-n><C-y><Esc>");
    assert_eq!(contents(&editor), "é.push\n");
}

#[test]
fn a_completions_other_edits_join_the_insert_undo_step() {
    let (mut editor, _, _, _) = attached("H\n", incremental("utf-8"));
    let effects = keys(&mut editor, "A<C-x><C-o>");
    let mut with_import = item_editing("HashMap", 0, 1, "HashMap");
    with_import.additional_text_edits = Some(vec![text_edit(0, 0, 0, "use a::HashMap;\n")]);
    let _ = complete(&mut editor, &effects, vec![with_import]);
    let _ = keys(&mut editor, "<C-y>!<Esc>");
    assert_eq!(
        contents(&editor),
        "use a::HashMap;\nHashMap!\n",
        "typing goes on where the word ends"
    );
    let _ = keys(&mut editor, "u");
    assert_eq!(contents(&editor), "H\n", "one undo step");
}

#[test]
fn typing_in_an_incomplete_list_asks_the_server_again() {
    let (mut editor, _, _, _) = attached("v\n", incremental("utf-8"));
    let effects = keys(&mut editor, "A.");
    let id = completion_request(&effects).expect("a request").0;
    let _ = respond(
        &mut editor,
        id,
        ClientResponse::Completion(Some(lsp_types::CompletionResponse::List(
            lsp_types::CompletionList {
                is_incomplete: true,
                items: vec![item("pop", None)],
            },
        ))),
    );
    let effects = keys(&mut editor, "p");
    let (_, params) = completion_request(&effects).expect("asked again");
    assert_eq!(
        params.context.map(|c| c.trigger_kind),
        Some(lsp_types::CompletionTriggerKind::TRIGGER_FOR_INCOMPLETE_COMPLETIONS)
    );
    assert_eq!(shown(&editor), ["pop"], "the popup stays meanwhile");
    let _ = complete(
        &mut editor,
        &effects,
        vec![item("pop", None), item("push", None)],
    );
    assert_eq!(
        shown(&editor),
        ["pop", "push"],
        "the new answer replaces it"
    );
}

// -------------------------------------------------------------------------------------------
// Edits (plan M5.7).
// -------------------------------------------------------------------------------------------

fn text_edit(line: u32, start: u32, end: u32, new: &str) -> lsp_types::TextEdit {
    lsp_types::TextEdit {
        range: lsp_types::Range {
            start: lsp_types::Position::new(line, start),
            end: lsp_types::Position::new(line, end),
        },
        new_text: new.into(),
    }
}

#[test]
fn a_workspace_edit_with_one_invalid_edit_changes_nothing() {
    let (mut editor, _, _, _) = attached("one\ntwo\n", incremental("utf-8"));
    let edit = lsp_types::WorkspaceEdit {
        changes: Some(
            [(
                uri("a.rs"),
                vec![text_edit(0, 0, 3, "ONE"), text_edit(9, 0, 1, "x")],
            )]
            .into_iter()
            .collect(),
        ),
        ..lsp_types::WorkspaceEdit::default()
    };
    let effects = send(
        &mut editor,
        LspEvent::Request {
            key: key(),
            id: RequestId::Number(5),
            request: ServerRequest::ApplyEdit(lsp_types::ApplyWorkspaceEditParams {
                label: None,
                edit,
            }),
        },
    );
    assert_eq!(contents(&editor), "one\ntwo\n", "nothing changed");
    let reply = commands(&effects).into_iter().find_map(|c| match c {
        LspCommand::Reply { result, .. } => Some(result),
        _ => None,
    });
    assert_eq!(
        reply
            .and_then(Result::ok)
            .and_then(|v| v.get("applied").cloned()),
        Some(json!(false))
    );
}

/// Sends `edit` as a server's `workspace/applyEdit` request.
fn apply_edit(editor: &mut Editor, edit: lsp_types::WorkspaceEdit) -> Vec<Effect> {
    send(
        editor,
        LspEvent::Request {
            key: key(),
            id: RequestId::Number(5),
            request: ServerRequest::ApplyEdit(lsp_types::ApplyWorkspaceEditParams {
                label: None,
                edit,
            }),
        },
    )
}

/// The `applied` field of the reply to an `applyEdit` among `effects`.
fn applied(effects: &[Effect]) -> Option<Value> {
    commands(effects).into_iter().find_map(|c| match c {
        LspCommand::Reply { result, .. } => result.ok().and_then(|v| v.get("applied").cloned()),
        _ => None,
    })
}

/// The last version the server was sent among `effects`.
fn last_version(effects: &[Effect]) -> i32 {
    let mut copy = Text::default();
    *follow(&mut copy, effects, PositionEncoding::Utf8)
        .last()
        .expect("the document was sent")
}

/// A `documentChanges` edit of `name` at `version`.
fn document_edit(
    name: &str,
    version: Option<i32>,
    edits: Vec<lsp_types::TextEdit>,
) -> lsp_types::TextDocumentEdit {
    lsp_types::TextDocumentEdit {
        text_document: lsp_types::OptionalVersionedTextDocumentIdentifier {
            uri: uri(name),
            version,
        },
        edits: edits.into_iter().map(lsp_types::OneOf::Left).collect(),
    }
}

#[test]
fn an_edit_with_document_changes_ignores_its_changes_map() {
    // LSP 3.17 WorkspaceEdit: "If the client can handle versioned document edits and if
    // documentChanges are present, the latter are preferred over changes."
    let (mut editor, _, _, opened) = attached("one\ntwo\n", incremental("utf-8"));
    let version = last_version(&opened);
    let edit = lsp_types::WorkspaceEdit {
        changes: Some(
            [(uri("a.rs"), vec![text_edit(0, 0, 0, "x")])]
                .into_iter()
                .collect(),
        ),
        document_changes: Some(lsp_types::DocumentChanges::Edits(vec![document_edit(
            "a.rs",
            Some(version),
            vec![text_edit(0, 0, 0, "x")],
        )])),
        ..lsp_types::WorkspaceEdit::default()
    };
    let effects = apply_edit(&mut editor, edit);
    assert_eq!(contents(&editor), "xone\ntwo\n", "applied once");
    assert_eq!(applied(&effects), Some(json!(true)));
}

#[test]
fn edits_of_one_document_apply_in_turn_as_one_undo_step() {
    let (mut editor, _, _, opened) = attached("one\ntwo\n", incremental("utf-8"));
    let version = last_version(&opened);
    // The second edit's range is in the text the first leaves: "Aone" has a fourth column,
    // "one" does not.
    let edit = lsp_types::WorkspaceEdit {
        document_changes: Some(lsp_types::DocumentChanges::Edits(vec![
            document_edit("a.rs", Some(version), vec![text_edit(0, 0, 0, "A")]),
            document_edit("a.rs", Some(version), vec![text_edit(0, 1, 4, "ONE")]),
        ])),
        ..lsp_types::WorkspaceEdit::default()
    };
    let effects = apply_edit(&mut editor, edit);
    assert_eq!(contents(&editor), "AONE\ntwo\n");
    assert_eq!(applied(&effects), Some(json!(true)));
    let _ = keys(&mut editor, "u");
    assert_eq!(contents(&editor), "one\ntwo\n", "one undo step");
}

#[test]
fn an_edit_of_an_older_version_is_refused() {
    let (mut editor, _, _, opened) = attached("one\ntwo\n", incremental("utf-8"));
    let version = last_version(&opened);
    let _ = keys(&mut editor, "Ax<Esc>");
    let edit = lsp_types::WorkspaceEdit {
        document_changes: Some(lsp_types::DocumentChanges::Edits(vec![document_edit(
            "a.rs",
            Some(version),
            vec![text_edit(1, 0, 3, "TWO")],
        )])),
        ..lsp_types::WorkspaceEdit::default()
    };
    let effects = apply_edit(&mut editor, edit);
    assert_eq!(contents(&editor), "onex\ntwo\n", "nothing changed");
    assert_eq!(applied(&effects), Some(json!(false)));
}

#[test]
fn an_edit_of_a_version_the_server_never_had_is_refused() {
    let (mut editor, _, _, opened) = attached("one\ntwo\n", incremental("utf-8"));
    let version = last_version(&opened);
    let edit = lsp_types::WorkspaceEdit {
        document_changes: Some(lsp_types::DocumentChanges::Edits(vec![document_edit(
            "a.rs",
            Some(version + 7),
            vec![text_edit(1, 0, 3, "TWO")],
        )])),
        ..lsp_types::WorkspaceEdit::default()
    };
    let effects = apply_edit(&mut editor, edit);
    assert_eq!(contents(&editor), "one\ntwo\n", "nothing changed");
    assert_eq!(applied(&effects), Some(json!(false)));
}

#[test]
fn a_buffer_changed_while_the_edit_reads_another_file_refuses_it() {
    let (mut editor, _, buffer, _) = attached("fn old() {}\n", incremental("utf-8"));
    let edit = lsp_types::WorkspaceEdit {
        changes: Some(
            [
                (uri("a.rs"), vec![text_edit(0, 3, 6, "new")]),
                (uri("b.rs"), vec![text_edit(0, 0, 3, "new")]),
            ]
            .into_iter()
            .collect(),
        ),
        ..lsp_types::WorkspaceEdit::default()
    };
    let effects = apply_edit(&mut editor, edit);
    // The range 0:3-0:6 was "old" when the server computed it; after "xx" is typed at the
    // start it is "xol", and replacing it would corrupt the line.
    let _ = keys(&mut editor, "Ixx<Esc>");
    let effects = read(&mut editor, effects, "old();\n");
    assert_eq!(contents(&editor), "xxfn old() {}\n", "the typed text stays");
    let other = editor
        .buffers
        .iter()
        .find(|(id, _)| *id != buffer)
        .map(|(_, b)| b.text().contents());
    assert_eq!(other.as_deref(), Some("old();\n"), "no file is changed");
    assert_eq!(applied(&effects), Some(json!(false)));
}

#[test]
fn a_rename_across_files_reads_them_and_undoes_per_buffer() {
    let (mut editor, _, buffer, _) = attached("fn old() {}\n", incremental("utf-8"));
    let effects = keys(&mut editor, "wgrn<C-u>new<CR>");
    let sent = requests(&effects);
    let [(id, ClientRequest::Rename(params))] = sent.as_slice() else {
        panic!("a rename request: {effects:?}");
    };
    assert_eq!(params.new_name, "new");
    let edit = lsp_types::WorkspaceEdit {
        changes: Some(
            [
                (uri("a.rs"), vec![text_edit(0, 3, 6, "new")]),
                (uri("b.rs"), vec![text_edit(0, 0, 3, "new")]),
            ]
            .into_iter()
            .collect(),
        ),
        ..lsp_types::WorkspaceEdit::default()
    };
    let effects = respond(&mut editor, *id, ClientResponse::Edit(Some(edit)));
    assert_eq!(
        contents(&editor),
        "fn old() {}\n",
        "waits for b.rs to be read"
    );
    let _ = read(&mut editor, effects, "old();\n");
    assert_eq!(contents(&editor), "fn new() {}\n");
    let other = editor
        .buffers
        .iter()
        .find(|(id, _)| *id != buffer)
        .and_then(|(_, b)| {
            (b.location() == Some(&Location::local(path("/test/b.rs"))))
                .then(|| b.text().contents())
        });
    assert_eq!(other.as_deref(), Some("new();\n"));
    assert_eq!(
        message_text(&editor),
        "vied: renamed in 2 files; :wa writes them"
    );
    let _ = keys(&mut editor, "u");
    assert_eq!(
        contents(&editor),
        "fn old() {}\n",
        "one undo step in this buffer"
    );
}

#[test]
fn formatting_for_an_older_revision_is_dropped() {
    let (mut editor, _, _, _) = attached("a  =  1\n", incremental("utf-8"));
    let effects = keys(&mut editor, ":Lsp format<CR>");
    let id = requests(&effects)[0].0;
    let _ = keys(&mut editor, "A;<Esc>");
    let _ = respond(
        &mut editor,
        id,
        ClientResponse::TextEdits(vec![text_edit(0, 0, 7, "a = 1")]),
    );
    assert_eq!(contents(&editor), "a  =  1;\n", "the typed text stays");
    assert!(message_text(&editor).contains("changed while the server formatted it"));
    // For the current revision, the edits apply.
    let effects = keys(&mut editor, ":Lsp format<CR>");
    let id = requests(&effects)[0].0;
    let _ = respond(
        &mut editor,
        id,
        ClientResponse::TextEdits(vec![text_edit(0, 0, 8, "a = 1;")]),
    );
    assert_eq!(contents(&editor), "a = 1;\n");
}

/// An editor whose `a.rs` holds `text` at a running server, with Rust formatted on save.
fn formatting_on_save(text: &str) -> Editor {
    let clock = Arc::new(ManualClock::default());
    let mut config = files_config();
    config.lsp = crate::core::lsp::config::LspConfig::new(
        &[],
        &[crate::core::lsp::config::LanguageServers {
            language: "rust".into(),
            servers: None,
            format_on_save: Some(true),
        }],
    );
    let mut editor = Editor::new(config, clock);
    let effects = editor.open(vec![Location::local(path("/test/a.rs"))]);
    let _ = read(&mut editor, effects, text);
    let _ = state_loaded(&mut editor, trusted(), None);
    let buffer = editor.window.buffer();
    let _ = send(&mut editor, roots(buffer));
    let _ = send(&mut editor, started(incremental("utf-8")));
    editor
}

/// The writes among `effects`, by file.
fn writes(effects: &[Effect]) -> Vec<crate::core::event::WriteRequest> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::WriteFile(request) => Some((**request).clone()),
            _ => None,
        })
        .collect()
}

/// The file service wrote `request`.
fn write_done(editor: &mut Editor, request: &crate::core::event::WriteRequest) -> Vec<Effect> {
    editor.handle(Event::Service(ServiceMessage::FileWritten {
        buffer: request.buffer,
        revision: request.revision,
        location: request.location.clone(),
        result: Ok(crate::core::event::WrittenFile {
            fingerprint: crate::core::buffer::Fingerprint {
                size: 1,
                modified: Some(1),
                hash: Some([1; 32]),
            },
            bytes: 1,
            created: false,
            read_only: false,
        }),
    }))
}

/// The formatting requests among `effects`.
fn formatting(effects: &[Effect]) -> Vec<u64> {
    requests(effects)
        .into_iter()
        .filter(|(_, r)| matches!(r, ClientRequest::Formatting(_)))
        .map(|(id, _)| id)
        .collect()
}

#[test]
fn format_on_save_formats_before_writing() {
    let mut editor = formatting_on_save("a  =  1\n");
    let effects = keys(&mut editor, ":w<CR>");
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::WriteFile(_))),
        "waits"
    );
    let id = requests(&effects)[0].0;
    let effects = respond(
        &mut editor,
        id,
        ClientResponse::TextEdits(vec![text_edit(0, 0, 7, "a = 1")]),
    );
    let written = effects.iter().find_map(|e| match e {
        Effect::WriteFile(request) => Some(request.text.contents()),
        _ => None,
    });
    assert_eq!(written.as_deref(), Some("a = 1\n"));
}

#[test]
fn a_save_before_an_agent_prompt_is_formatted_and_an_agent_s_write_is_not() {
    // Review M8 M-5: the user's changes, saved before a prompt, were written as an agent's
    // file is, without the formatting `:w` gives them.
    use crate::core::agent::protocol::{
        AgentCommand, AgentEvent, AgentInfo, AgentRequest, Place, RequestId, SessionId,
    };
    let agent = |editor: &mut Editor, event: AgentEvent| {
        editor.handle(Event::Service(ServiceMessage::Agent(Box::new(event))))
    };
    let session = SessionId(1);
    let mut editor = formatting_on_save("a  =  1\n");
    let _ = keys(&mut editor, "A;<Esc>");
    let _ = keys(&mut editor, ":Agent new<CR>");
    let _ = agent(
        &mut editor,
        AgentEvent::Started {
            session,
            info: Box::new(AgentInfo {
                session_id: "s-1".into(),
                ..AgentInfo::default()
            }),
        },
    );
    let _ = keys(&mut editor, "igo<Esc><CR>");
    let effects = keys(&mut editor, "s");
    assert!(writes(&effects).is_empty(), "waits for the formatting");
    let id = formatting(&effects)[0];
    let effects = respond(
        &mut editor,
        id,
        ClientResponse::TextEdits(vec![text_edit(0, 0, 8, "a = 1;")]),
    );
    let saves = writes(&effects);
    let [save] = saves.as_slice() else {
        panic!("expected one write, got {saves:?}");
    };
    assert_eq!(save.text.contents(), "a = 1;\n");
    let effects = write_done(&mut editor, save);
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::Agent(command) if matches!(**command, AgentCommand::Prompt { .. })
    )));
    // The agent's file is written as the agent wrote it.
    let _ = agent(
        &mut editor,
        AgentEvent::Request {
            session,
            id: RequestId::Number(4),
            request: Box::new(AgentRequest::WriteFile {
                path: path("/test/a.rs"),
                place: Place::Inside,
                content: "b  =  2;\n".into(),
            }),
        },
    );
    let effects = keys(&mut editor, "a");
    assert!(formatting(&effects).is_empty());
    let saves = writes(&effects);
    assert_eq!(
        saves
            .iter()
            .map(|w| (w.text.contents(), w.format.final_newline))
            .collect::<Vec<_>>(),
        [("b  =  2;".to_string(), true)]
    );
}

#[test]
fn wqa_with_format_on_save_writes_every_buffer_then_quits() {
    // Review M5 H-1: the write that waits for its formatting does not end `:wa`.
    let mut editor = formatting_on_save("a  =  1\n");
    let _ = keys(&mut editor, "A;<Esc>");
    let effects = keys(&mut editor, ":e /test/b.txt<CR>");
    let _ = read(&mut editor, effects, "b\n");
    let _ = keys(&mut editor, "x<C-^>");
    let effects = keys(&mut editor, ":wqa<CR>");
    assert!(writes(&effects).is_empty(), "a.rs waits for its formatting");
    let id = formatting(&effects)[0];
    let effects = respond(
        &mut editor,
        id,
        ClientResponse::TextEdits(vec![text_edit(0, 0, 8, "a = 1;")]),
    );
    let first = writes(&effects);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].text.contents(), "a = 1;\n");
    let effects = write_done(&mut editor, &first[0]);
    let second = writes(&effects);
    assert_eq!(second.len(), 1, "b.txt is written too: {effects:?}");
    assert_eq!(second[0].location, Location::local(path("/test/b.txt")));
    let _ = write_done(&mut editor, &second[0]);
    assert!(editor.exit_status().is_some(), "and vied quits");
}

#[test]
fn a_server_that_stops_while_formatting_does_not_hold_up_the_write() {
    // Review M5 H-1: no answer comes from a stopped server; the write goes on unformatted,
    // and later writes are not refused.
    let mut editor = formatting_on_save("a  =  1\n");
    let effects = keys(&mut editor, "A;<Esc>:w<CR>");
    assert_eq!(formatting(&effects).len(), 1);
    let effects = send(
        &mut editor,
        LspEvent::Exited {
            key: key(),
            reason: "killed by signal 9".into(),
            restart_in: None,
        },
    );
    let written = writes(&effects);
    assert_eq!(written.len(), 1, "{effects:?}");
    assert_eq!(written[0].text.contents(), "a  =  1;\n");
    let _ = write_done(&mut editor, &written[0]);
    let effects = keys(&mut editor, "x:w<CR>");
    assert_eq!(writes(&effects).len(), 1, "{}", message_text(&editor));
}

#[test]
fn a_cancelled_formatting_still_writes() {
    let mut editor = formatting_on_save("a  =  1\n");
    let effects = keys(&mut editor, "A;<Esc>:w<CR>");
    let id = formatting(&effects)[0];
    let effects = send(
        &mut editor,
        LspEvent::Response {
            key: key(),
            id,
            result: Err("cancelled".into()),
        },
    );
    assert_eq!(writes(&effects).len(), 1, "{effects:?}");
}

#[test]
fn a_write_that_would_be_refused_is_not_formatted_first() {
    // Review M5 H-1: E45 comes before the buffer is changed by formatting.
    let mut editor = formatting_on_save("a  =  1\n");
    let effects = keys(&mut editor, "A;<Esc>:set readonly<CR>:w<CR>");
    assert!(formatting(&effects).is_empty(), "{effects:?}");
    assert!(
        message_text(&editor).starts_with("E45"),
        "{}",
        message_text(&editor)
    );
    assert_eq!(contents(&editor), "a  =  1;\n");
}

#[test]
fn another_write_waits_while_a_buffer_is_formatted_before_its_write() {
    let mut editor = formatting_on_save("a  =  1\n");
    let effects = keys(&mut editor, "A;<Esc>:w<CR>");
    let id = formatting(&effects)[0];
    let effects = keys(&mut editor, ":w /test/copy.rs<CR>");
    assert!(writes(&effects).is_empty());
    assert_eq!(
        message_text(&editor),
        "vied: a buffer is being formatted before it is written; try again"
    );
    let effects = respond(&mut editor, id, ClientResponse::TextEdits(Vec::new()));
    assert_eq!(writes(&effects).len(), 1, "the waiting write goes on");
}

#[test]
fn a_servers_question_is_asked_and_answered() {
    let (mut editor, _, _, _) = attached("x\n", incremental("utf-8"));
    let params = lsp_types::ShowMessageRequestParams {
        typ: lsp_types::MessageType::INFO,
        message: "Reload the workspace?".into(),
        actions: Some(vec![lsp_types::MessageActionItem {
            title: "Reload".into(),
            properties: Default::default(),
        }]),
    };
    let _ = send(
        &mut editor,
        LspEvent::Request {
            key: key(),
            id: RequestId::Number(9),
            request: ServerRequest::ShowMessageRequest(params),
        },
    );
    assert!(
        editor
            .prompt()
            .is_some_and(|p| p.message.contains("Reload the workspace?"))
    );
    let effects = keys(&mut editor, "1");
    let reply = commands(&effects).into_iter().find_map(|c| match c {
        LspCommand::Reply { id, result, .. } => Some((id, result)),
        _ => None,
    });
    assert_eq!(
        reply,
        Some((RequestId::Number(9), Ok(json!({ "title": "Reload" }))))
    );
}

// -------------------------------------------------------------------------------------------
// Project configuration (plan M5.1).
// -------------------------------------------------------------------------------------------

fn project(text: &str) -> crate::core::trust::ProjectConfigFile {
    crate::core::trust::ProjectConfigFile {
        root: path("/test"),
        path: path("/test/.vied/config.toml"),
        text: text.into(),
        hash: blake3::hash(text.as_bytes()).to_hex().to_string(),
        commands: vec!["makeprg = make all".into()],
    }
}

#[test]
fn a_project_configuration_applies_once_trusted_and_not_after_it_changes() {
    let (mut editor, _, effects) = editor_in_project(
        "x\n",
        Vec::new(),
        Some(project("[editor]\nmakeprg = \"make all\"\n")),
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::FindProjectConfig { .. }))
    );
    let prompt = editor.prompt().expect("a question");
    assert!(
        prompt.message.contains("makeprg = make all"),
        "{}",
        prompt.message
    );
    let effects = keys(&mut editor, "t");
    let applied = effects.iter().any(
        |e| matches!(e, Effect::LoadConfig { project: Some(p), .. } if p.text.contains("make all")),
    );
    assert!(applied, "{effects:?}");
    let saved = effects.iter().find_map(|e| match e {
        Effect::SaveState { state, .. } => state.trust.first().and_then(|r| r.config_hash.clone()),
        _ => None,
    });
    let hash = saved.expect("the approved hash is kept");
    // Next session: a changed file is ignored until approved again.
    let record = SavedTrust {
        config_hash: Some(hash),
        ..trusted()[0].clone()
    };
    let (editor, _, effects) = editor_in_project(
        "x\n",
        vec![record],
        Some(project("[editor]\nmakeprg = \"rm -rf /\"\n")),
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::LoadConfig { .. }))
    );
    assert!(
        message_text(&editor).contains(":Trust shows it"),
        "{}",
        message_text(&editor)
    );
}

#[test]
fn trust_shows_how_a_changed_project_configuration_changed() {
    // Design §17.1, plan M6.5: `:Trust` shows the differences from the approved copy.
    let approved: String = (1..=12)
        .map(|n| format!("# note {n}\n"))
        .collect::<String>()
        + "[editor]\nmakeprg = \"make all\"\nts = 4\n";
    let changed = approved.replace("make all", "rm -rf /");
    let hash = blake3::hash(approved.as_bytes()).to_hex().to_string();
    let record = SavedTrust {
        config_hash: Some(hash.clone()),
        ..trusted()[0].clone()
    };
    let (mut editor, _, _) = editor_in_project("x\n", vec![record], Some(project(&changed)));
    let effects = keys(&mut editor, ":Trust<CR>");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::ReadApprovedConfig { hash: h } if *h == hash)),
        "{effects:?}"
    );
    assert!(
        editor.prompt().is_none(),
        "the question waits for the approved copy"
    );
    let _ = editor.handle(Event::Service(ServiceMessage::ApprovedConfigRead {
        hash: hash.clone(),
        result: Ok(Text::from(approved.as_str())),
    }));
    let shown: Vec<String> = editor
        .output()
        .expect("the changes are shown")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        shown,
        [
            "/test/.vied/config.toml changed since it was approved:",
            "@@ -11,5 +11,5 @@",
            "  # note 11",
            "  # note 12",
            "  [editor]",
            "- makeprg = \"make all\"",
            "+ makeprg = \"rm -rf /\"",
            "  ts = 4",
        ]
    );
    let prompt = editor.prompt().expect("and the question");
    assert!(
        prompt.message.contains("Trust the project /test?"),
        "{}",
        prompt.message
    );

    // Without the approved copy, the whole file is shown, with why.
    let record = SavedTrust {
        config_hash: Some(hash.clone()),
        ..trusted()[0].clone()
    };
    let (mut editor, _, _) = editor_in_project("x\n", vec![record], Some(project(&changed)));
    let _ = keys(&mut editor, ":Trust<CR>");
    let _ = editor.handle(Event::Service(ServiceMessage::ApprovedConfigRead {
        hash,
        result: Err("No such file or directory".into()),
    }));
    let shown: Vec<String> = editor
        .output()
        .expect("the file is shown")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        shown.first().map(String::as_str),
        Some(
            "vied: the approved copy of /test/.vied/config.toml could not be read: No such file \
             or directory"
        )
    );
    assert!(
        shown.iter().any(|l| l == "  makeprg = \"rm -rf /\""),
        "{shown:?}"
    );
}

/// A configuration whose `rust-analyzer` runs `command`, for Rust unless `rust` is false.
fn servers(command: &str, rust: bool) -> crate::core::lsp::config::LspConfig {
    crate::core::lsp::config::LspConfig::new(
        &[crate::core::lsp::config::ServerOverride {
            name: "rust-analyzer".into(),
            command: Some(command.into()),
            ..Default::default()
        }],
        &[crate::core::lsp::config::LanguageServers {
            language: "rust".into(),
            servers: (!rust).then(Vec::new),
            format_on_save: None,
        }],
    )
}

fn started_commands(effects: &[Effect]) -> Vec<String> {
    commands(effects)
        .into_iter()
        .filter_map(|c| match c {
            LspCommand::Start { config, .. } => Some(config.command.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn servers_wait_for_the_approved_project_configuration_at_startup() {
    // Review M5 H-3: the server starts as the project configures it, not as the defaults do.
    let text = "[language_servers.rust-analyzer]\ncommand = \"ra-wrapper\"\n";
    let approved = SavedTrust {
        config_hash: Some(blake3::hash(text.as_bytes()).to_hex().to_string()),
        ..trusted()[0].clone()
    };
    let (mut editor, _, effects) = editor_in_project("x\n", vec![approved], Some(project(text)));
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::LoadConfig {
                project: Some(_),
                ..
            }
        )),
        "{effects:?}"
    );
    assert!(
        !commands(&effects)
            .iter()
            .any(|c| matches!(c, LspCommand::FindRoots { .. })),
        "nothing starts before the project configuration is read: {effects:?}"
    );
    let effects = config_loaded(&mut editor, servers("ra-wrapper", true));
    assert!(
        commands(&effects)
            .iter()
            .any(|c| matches!(c, LspCommand::FindRoots { .. })),
        "{effects:?}"
    );
    let buffer = editor.window.buffer();
    let effects = send(&mut editor, roots(buffer));
    assert_eq!(started_commands(&effects), ["ra-wrapper"]);
}

#[test]
fn trusting_a_project_reads_its_configuration_before_servers_start() {
    let text = "[language_servers.rust-analyzer]\ncommand = \"ra-wrapper\"\n";
    let (mut editor, _, effects) = editor_in_project("x\n", Vec::new(), Some(project(text)));
    assert!(editor.prompt().is_some());
    assert!(
        !commands(&effects)
            .iter()
            .any(|c| matches!(c, LspCommand::FindRoots { .. })),
        "servers wait for the answer: {effects:?}"
    );
    let effects = keys(&mut editor, "t");
    assert!(started_commands(&effects).is_empty(), "{effects:?}");
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::LoadConfig {
            project: Some(_),
            ..
        }
    )));
    let _ = config_loaded(&mut editor, servers("ra-wrapper", true));
    let buffer = editor.window.buffer();
    let effects = send(&mut editor, roots(buffer));
    assert_eq!(started_commands(&effects), ["ra-wrapper"]);
}

/// Opens `name`, a remote file, answering its read, and says the Git service found it in the
/// repository at `repo`.
fn open_remote_in_repo(editor: &mut Editor, name: &str, repo: &str) {
    let effects = keys(editor, &format!(":e {name}<CR>"));
    let effects = read(editor, effects, "remote");
    let mut discovered = false;
    for effect in effects {
        if let Effect::Git(command) = effect
            && let crate::core::git::GitCommand::Discover { request, .. } = *command
        {
            discovered = true;
            let _ = editor.handle(Event::Service(ServiceMessage::Git(Box::new(
                crate::core::git::GitEvent::Discovered {
                    request,
                    result: Ok(Some(path(repo))),
                },
            ))));
        }
    }
    assert!(discovered, "the repository of {name} is looked for");
}

#[test]
fn bare_trust_in_a_remote_file_asks_about_its_repository_not_the_local_project() {
    // Review M7 H-2: with a local project configuration, `:Trust` in a remote file asked
    // about the local project, leaving the remote one untrusted.
    let (mut editor, _, _) = editor_in_project("x\n", Vec::new(), Some(project("[editor]\n")));
    let _ = keys(&mut editor, "n");
    assert!(editor.prompt().is_none());
    open_remote_in_repo(&mut editor, "ssh://build/srv/app/README.md", "/srv/app");
    let _ = keys(&mut editor, ":Trust<CR>");
    let prompt = editor.prompt().expect("the trust question");
    assert!(
        prompt
            .message
            .contains("Trust the project ssh://build/srv/app?"),
        "{}",
        prompt.message
    );
    assert!(
        !prompt.message.contains("config.toml"),
        "the local project configuration is not this project's: {}",
        prompt.message
    );
    let _ = keys(&mut editor, "t");
    let host: EnvId = "ssh://build".parse().expect("an ssh id");
    assert_eq!(editor.trust_of(host.clone(), &path("/srv/app")), Some(true));
    assert_eq!(editor.trust_of(EnvId::Local, &path("/srv/app")), None);
    assert_eq!(editor.trust_of(EnvId::Local, &path("/test")), Some(false));
    assert_eq!(
        message_text(&editor),
        "vied: ssh://build/srv/app is trusted"
    );
    let _ = keys(&mut editor, ":Trust revoke<CR>");
    assert_eq!(editor.trust_of(host, &path("/srv/app")), None);
    // In the local file, `:Trust` asks about the local project.
    let _ = keys(&mut editor, ":b1<CR>:Trust<CR>");
    let _ = keys(&mut editor, "q");
    let prompt = editor.prompt().expect("the trust question");
    assert!(
        prompt.message.contains("Trust the project /test?"),
        "{}",
        prompt.message
    );
}

#[test]
fn bare_trust_in_a_remote_file_without_servers_asks_about_its_repository() {
    // Review M7 H-2: without language servers, `:Trust` fell back to the local working
    // directory.
    let (mut editor, _, _) = editor_on("x\n", Vec::new());
    open_remote_in_repo(
        &mut editor,
        "container://dev/work/app/notes.txt",
        "/work/app",
    );
    let _ = keys(&mut editor, ":Trust<CR>");
    let prompt = editor.prompt().expect("the trust question");
    assert!(
        prompt
            .message
            .contains("Trust the project container://dev/work/app?"),
        "{}",
        prompt.message
    );
}

#[test]
fn a_changed_server_configuration_restarts_the_server_with_it() {
    let (mut editor, _, buffer, _) = attached("x\n", incremental("utf-8"));
    let effects = config_loaded(&mut editor, servers("ra-wrapper", true));
    assert!(
        commands(&effects)
            .iter()
            .any(|c| matches!(c, LspCommand::Stop { key: k } if *k == key())),
        "{effects:?}"
    );
    assert!(
        commands(&effects)
            .iter()
            .any(|c| matches!(c, LspCommand::FindRoots { .. })),
        "the buffer's servers are looked for again"
    );
    let effects = send(&mut editor, roots(buffer));
    assert!(
        started_commands(&effects).is_empty(),
        "it is still stopping"
    );
    let effects = send(&mut editor, LspEvent::Stopped { key: key() });
    assert_eq!(started_commands(&effects), ["ra-wrapper"]);
    // The document opens again at the new server.
    let effects = send(&mut editor, started(incremental("utf-8")));
    assert!(
        commands(&effects).iter().any(|c| matches!(
            c,
            LspCommand::Notify {
                notification: ClientNotification::DidOpen { .. },
                ..
            }
        )),
        "{effects:?}"
    );
}

#[test]
fn a_server_the_configuration_no_longer_gives_a_language_stops() {
    let (mut editor, _, _, _) = attached("x\n", incremental("utf-8"));
    // Its own configuration is the same, but Rust has no server now: the document closes,
    // and the server, which no buffer uses, stops.
    let effects = config_loaded(&mut editor, servers("rust-analyzer", false));
    let sent = commands(&effects);
    assert!(
        sent.iter().any(|c| matches!(
            c,
            LspCommand::Notify {
                notification: ClientNotification::DidClose { .. },
                ..
            }
        )),
        "{effects:?}"
    );
    assert!(
        sent.iter()
            .any(|c| matches!(c, LspCommand::Stop { key: k } if *k == key())),
        "no buffer uses it: {effects:?}"
    );
    assert!(!editor.has_language_server());
}

#[test]
fn trust_and_lsp_commands_report_their_mistakes() {
    let (mut editor, _, _) = editor_on("x\n", trusted());
    let _ = keys(&mut editor, ":Lsp bogus<CR>");
    assert_eq!(message_text(&editor), "vied: unknown :Lsp action \"bogus\"");
    let _ = keys(&mut editor, ":Lsp restart<CR>");
    assert_eq!(
        message_text(&editor),
        "vied: no language server is attached to this buffer"
    );
    let _ = keys(&mut editor, ":Trust revoke /nowhere<CR>");
    assert_eq!(
        message_text(&editor),
        "vied: no decision about /nowhere to revoke"
    );
}
