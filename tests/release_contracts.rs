//! Release builds compile contracts out (design D34, AGENTS.md §7.1): a call that violates a
//! precondition must not panic, and the function's own check must handle the input and log the
//! violation.
//!
//! Run with `cargo test --release --test release_contracts`. In debug builds the contracts
//! panic by design, so this file compiles to no tests there.
#![cfg(not(debug_assertions))]

use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};

use tracing::subscriber::DefaultGuard;
use vied::core::buffer::{Buffer, BufferId, Revision};
use vied::core::event::JournalRecord;
use vied::core::keymap::{
    Key, KeyInput, Keymaps, MapDefinition, MapLookup, MapMode, MapOrigin, MapRhs, ModeSet,
};
use vied::core::options::{OptionContext, OptionId, OptionStore};
use vied::core::search::SearchTexts;
use vied::core::text::{ByteIdx, CharIdx, Edit, LineIdx, Text, TextError, Transaction};
use vied::env::{CommandSpec, EnvErrorKind, EnvHandle, EnvPath, LocalEnv};
use vied::persist::format::{FormatError, encode_record};

/// Collects what the log subscriber writes.
#[derive(Debug, Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    fn text(&self) -> String {
        let bytes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Sends this thread's log to `self` until the guard is dropped.
    fn install(&self) -> DefaultGuard {
        let sink = self.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || sink.clone())
            .finish();
        tracing::subscriber::set_default(subscriber)
    }

    /// Asserts that one contract violation in `function` was logged, and clears the log.
    fn take_violation(&self, function: &str) {
        let text = self.text();
        assert!(
            text.contains("contract violation") && text.contains(function),
            "expected a logged violation in {function}, got: {text:?}"
        );
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn text_conversions_return_errors_and_log_violations() {
    let log = Captured::default();
    let _guard = log.install();
    let text = Text::from("abc");
    assert_eq!(
        text.byte_to_char(ByteIdx::new(10)),
        Err(TextError::ByteOutOfBounds { offset: 10, len: 3 })
    );
    log.take_violation("Text::byte_to_char");
    assert_eq!(
        text.char_to_byte(CharIdx::new(10)),
        Err(TextError::CharOutOfBounds { index: 10, len: 3 })
    );
    log.take_violation("Text::char_to_byte");
    assert_eq!(
        text.byte_to_line(ByteIdx::new(10)),
        Err(TextError::ByteOutOfBounds { offset: 10, len: 3 })
    );
    log.take_violation("Text::byte_to_line");
    assert_eq!(
        text.line_to_byte(LineIdx::new(5)),
        Err(TextError::LineOutOfBounds { line: 5, count: 1 })
    );
    log.take_violation("Text::line_to_byte");
    assert_eq!(
        text.byte_to_position(ByteIdx::new(10)),
        Err(TextError::ByteOutOfBounds { offset: 10, len: 3 })
    );
    log.take_violation("Text::byte_to_position");
}

#[test]
fn an_lsp_position_outside_the_text_is_clamped_and_logged() {
    use vied::core::lsp::position::{PositionEncoding, to_lsp};
    use vied::core::text::{ByteCol, Position};
    let log = Captured::default();
    let _guard = log.install();
    let text = Text::from("ab\ncd");
    for encoding in [PositionEncoding::Utf8, PositionEncoding::Utf16] {
        let lsp = to_lsp(
            &text,
            Position::new(LineIdx::new(9), ByteCol::new(9)),
            encoding,
        );
        assert_eq!((lsp.line, lsp.character), (1, 2));
        log.take_violation("to_lsp");
    }
}

#[test]
fn malformed_transactions_change_nothing_and_log_violations() {
    let log = Captured::default();
    let _guard = log.install();
    let outside = || Transaction::new(vec![Edit::new(ByteIdx::new(10)..ByteIdx::new(12), "x")]);
    let mut text = Text::from("abc");
    assert!(matches!(
        text.apply(&outside()),
        Err(TextError::MalformedTransaction { .. })
    ));
    assert_eq!(text.contents(), "abc");
    log.take_violation("Text::apply");
    let mut buffer = Buffer::new(BufferId::default(), None);
    let revision = buffer.revision();
    assert!(matches!(
        buffer.apply(&outside()),
        Err(TextError::MalformedTransaction { .. })
    ));
    assert_eq!(buffer.revision(), revision);
    log.take_violation("Buffer::apply");
}

#[test]
fn a_search_text_inside_a_character_is_the_whole_text_and_logged() {
    let log = Captured::default();
    let _guard = log.install();
    let mut texts = SearchTexts::default();
    let text = Text::from("é\nx");
    // The haystack says where it starts, so no match found in it is shifted.
    let haystack = texts.get_from(BufferId::default(), Revision::default(), &text, 1);
    assert_eq!((haystack.text(), haystack.base()), ("é\nx", 0));
    log.take_violation("SearchTexts::get_from");
}

#[test]
fn keys_looked_up_not_canonical_are_made_canonical_and_logged()
-> Result<(), Box<dyn std::error::Error>> {
    let log = Captured::default();
    let _guard = log.install();
    let mut keymaps = Keymaps::default();
    keymaps.define(MapDefinition {
        modes: ModeSet::of(MapMode::Insert),
        lhs: vec![KeyInput::key(Key::Tab)],
        rhs: MapRhs::Keys(vec![KeyInput::char('x')]),
        remap: true,
        nowait: false,
        unique: false,
        origin: MapOrigin::Command,
    })?;
    assert!(matches!(
        keymaps.lookup(MapMode::Insert, &[KeyInput::char('\t')], false),
        MapLookup::Match { len: 1, .. }
    ));
    log.take_violation("Keymaps::lookup");
    Ok(())
}

#[test]
fn option_reads_of_the_wrong_kind_answer_and_log_violations() {
    let log = Captured::default();
    let _guard = log.install();
    let store = OptionStore::default();
    // Reading a boolean option as a number violates a contract; the body still answers.
    assert_eq!(store.number(OptionId::Wrap, OptionContext::default()), 0);
    log.take_violation("OptionStore::number");
    assert!(!store.flag(OptionId::TabStop, OptionContext::default()));
    log.take_violation("OptionStore::flag");
}

#[tokio::test]
async fn environment_calls_return_errors_and_log_violations()
-> Result<(), Box<dyn std::error::Error>> {
    let log = Captured::default();
    let _guard = log.install();
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("f");
    std::fs::write(&file, "data")?;
    let env = EnvHandle::new(Arc::new(LocalEnv::new()));
    let path = EnvPath::from_local(&file)?;

    let error = env.read_to_end(&path, 0).await.err();
    assert_eq!(error.map(|e| e.kind()), Some(EnvErrorKind::InvalidInput));
    log.take_violation("EnvHandle::read_to_end");

    let error = env.spawn(&CommandSpec::new("")).await.err();
    assert_eq!(error.map(|e| e.kind()), Some(EnvErrorKind::InvalidInput));
    log.take_violation("EnvHandle::spawn");

    // Review M7 M-4: the terminal's command had no release-build check.
    let error = env.terminal_command(&CommandSpec::new("")).err();
    assert_eq!(error.map(|e| e.kind()), Some(EnvErrorKind::InvalidInput));
    log.take_violation("EnvHandle::terminal_command");

    // The largest limit cannot overflow the length check.
    assert_eq!(env.read_to_end(&path, usize::MAX).await?, b"data");
    Ok(())
}

#[test]
fn a_journal_record_numbered_zero_is_refused_and_logged() {
    let log = Captured::default();
    let _guard = log.install();
    let mut out = Vec::new();
    let record = JournalRecord {
        seq: 0,
        transaction: Transaction::single(Edit::insert(ByteIdx::new(0), "x")),
    };
    // Replay would skip a record numbered 0, losing the edit without a word.
    assert!(matches!(
        encode_record(&mut out, &record),
        Err(FormatError::Sequence)
    ));
    assert!(out.is_empty());
    log.take_violation("format::encode_record");
}

#[test]
fn diff_queries_about_buffers_not_compared_answer_safely_and_log() {
    use vied::core::diff::{DiffOptions, DiffView, LineStatus, compare_lines};
    let log = Captured::default();
    let _guard = log.install();
    let comparison = compare_lines(&[vec!["a", "b"], vec!["a", "c"]], &DiffOptions::default())
        .expect("compares");
    assert_eq!(comparison.corresponding(0, 5, 2), 0);
    log.take_violation("Comparison::corresponding");
    assert_eq!(comparison.align_top(4, 1, 2, 0), (1, 0));
    log.take_violation("Comparison::align_top");
    let view = DiffView::new(&comparison, 2, Vec::new());
    log.take_violation("DiffView::new");
    assert_eq!(view.status(1), LineStatus::Same);
    assert_eq!(view.filler_above(1), 0);
}

/// The release binary holds none of the messages that the `contracts` crate gives a failed
/// check (`Pre-condition of {function} violated: ...`): no contract check is compiled in,
/// however the binary is built (design D34, plan M9.5). A debug binary holds them all.
#[test]
fn the_release_binary_holds_no_contract_checks() -> io::Result<()> {
    let binary = std::fs::read(env!("CARGO_BIN_EXE_vied"))?;
    for message in [
        "Pre-condition of ",
        "Post-condition of ",
        "Invariant (as pre-condition) of ",
        "Invariant (as post-condition) of ",
    ] {
        let found = binary
            .windows(message.len())
            .any(|window| window == message.as_bytes());
        assert!(!found, "the release binary holds {message:?}");
    }
    Ok(())
}
