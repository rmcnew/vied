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

/// An editor with `/test/a.rs` holding `text`, after the state file was read with `trust`.
fn editor_on(text: &str, trust: Vec<SavedTrust>) -> (Editor, Arc<ManualClock>, Vec<Effect>) {
    let clock = Arc::new(ManualClock::default());
    let mut editor = Editor::new(files_config(), clock.clone());
    let effects = editor.open(vec![Location::local(path("/test/a.rs"))]);
    let mut effects = read(&mut editor, effects, text);
    effects.extend(editor.handle(Event::Service(ServiceMessage::StateLoaded {
        state: Box::new(SavedState {
            trust,
            ..SavedState::default()
        }),
        notice: None,
    })));
    (editor, clock, effects)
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

#[test]
fn format_on_save_formats_before_writing() {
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
    let _ = read(&mut editor, effects, "a  =  1\n");
    let _ = editor.handle(Event::Service(ServiceMessage::StateLoaded {
        state: Box::new(SavedState {
            trust: trusted(),
            ..SavedState::default()
        }),
        notice: None,
    }));
    let buffer = editor.window.buffer();
    let _ = send(&mut editor, roots(buffer));
    let _ = send(&mut editor, started(incremental("utf-8")));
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
    let (mut editor, _, effects) = editor_on("x\n", Vec::new());
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::FindProjectConfig { .. }))
    );
    let _ = editor.handle(Event::Service(ServiceMessage::ProjectConfigFound(Some(
        Box::new(project("[editor]\nmakeprg = \"make all\"\n")),
    ))));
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
    let (mut editor, _, _) = editor_on("x\n", vec![record]);
    let effects = editor.handle(Event::Service(ServiceMessage::ProjectConfigFound(Some(
        Box::new(project("[editor]\nmakeprg = \"rm -rf /\"\n")),
    ))));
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
