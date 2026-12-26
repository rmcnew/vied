//! Tests of the editor: motions, scrolling, the command line, file loading, and the editing
//! commands of milestone M1.

use super::*;
use crate::core::buffer::{Encoding, FileMetadata};
use crate::core::clock::ManualClock;
use crate::core::keymap::{NotationContext, parse_keys};
use crate::core::location::EnvPath;
use crate::core::text::ByteCol;

/// Sends the file service's answer that a buffer's file is not on the skip list, which comes
/// before the result of reading it.
pub(super) fn classify(editor: &mut Editor, buffer: BufferId) {
    let Some(location) = editor.buffer(buffer).and_then(|b| b.location().cloned()) else {
        return;
    };
    let _ = editor.handle(Event::Service(ServiceMessage::FileClassified {
        buffer,
        location,
        skip_listed: false,
    }));
}

pub(super) fn editor_with(text: &str, width: u16, height: u16) -> (Editor, BufferId) {
    let config = EditorConfig {
        width,
        height,
        ..EditorConfig::default()
    };
    editor_with_config(text, config)
}

/// An editor made with `config`, showing a file that holds `text`.
pub(super) fn editor_with_config(text: &str, config: EditorConfig) -> (Editor, BufferId) {
    let mut editor = Editor::new(config, Arc::new(ManualClock::default()));
    let path = EnvPath::new("/test/file.txt").expect("absolute path");
    let effects = editor.open(vec![Location::local(path)]);
    let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
        panic!("opening a file asks to load it");
    };
    let file = LoadedFile {
        text: Text::from(text),
        metadata: FileMetadata {
            end_of_line: true,
            ..FileMetadata::default()
        },
        bytes: u64::try_from(text.len()).unwrap_or(0),
    };
    classify(&mut editor, buffer);
    let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
        buffer,
        result: Ok(file),
    }));
    (editor, buffer)
}

pub(super) fn keys(editor: &mut Editor, notation: &str) -> Vec<Effect> {
    parse_keys(notation, NotationContext::default())
        .expect("valid notation")
        .into_iter()
        .flat_map(|key| editor.handle(Event::Terminal(TerminalEvent::Key(key))))
        .collect()
}

/// The configuration of tests that open files: `/test` is the working directory.
pub(super) fn files_config() -> EditorConfig {
    EditorConfig {
        cwd: Some(EnvPath::new("/test").expect("absolute path")),
        home: Some(EnvPath::new("/home/u").expect("absolute path")),
        ..EditorConfig::default()
    }
}

/// `config` with option `id` set to `value`.
pub(super) fn with_option(
    mut config: EditorConfig,
    id: OptionId,
    value: OptionValue,
) -> EditorConfig {
    let _ = config.options.set_global(id, value).expect("a valid value");
    config
}

/// Answers the file reads that `effects` ask for, each file holding a line with its own name,
/// and then the reads that those answers lead to, until none is left.
pub(super) fn answer_reads(editor: &mut Editor, effects: Vec<Effect>) {
    let mut pending = effects;
    while !pending.is_empty() {
        let mut next = Vec::new();
        for effect in pending {
            let Effect::LoadFile {
                buffer, location, ..
            } = effect
            else {
                continue;
            };
            let name = String::from_utf8_lossy(location.path.file_name().unwrap_or_default());
            let file = LoadedFile {
                text: Text::from(name.as_ref()),
                metadata: FileMetadata {
                    end_of_line: true,
                    ..FileMetadata::default()
                },
                bytes: u64::try_from(name.len()).unwrap_or(0),
            };
            classify(editor, buffer);
            next.extend(editor.handle(Event::Service(ServiceMessage::FileLoaded {
                buffer,
                result: Ok(file),
            })));
        }
        pending = next;
    }
}

/// Types `notation`, answering the file reads it leads to.
pub(super) fn run(editor: &mut Editor, notation: &str) {
    let effects = keys(editor, notation);
    answer_reads(editor, effects);
}

/// An editor started on `names`, files in `/test` that each hold a line with their name.
pub(super) fn editor_with_files(config: EditorConfig, names: &[&str]) -> Editor {
    let mut editor = Editor::new(config, Arc::new(ManualClock::default()));
    let locations = names
        .iter()
        .map(|name| Location::local(EnvPath::new(format!("/test/{name}")).expect("path")))
        .collect();
    let effects = editor.open(locations);
    answer_reads(&mut editor, effects);
    editor
}

/// Runs the parse jobs among `effects` as the syntax worker would, gives the editor their
/// results, and does the same for the jobs those lead to; returns the other effects.
pub(super) fn run_parses(editor: &mut Editor, effects: Vec<Effect>) -> Vec<Effect> {
    let mut parsers = crate::core::syntax::Parsers::default();
    let mut pending = effects;
    let mut others = Vec::new();
    while let Some(effect) = pending.pop() {
        let Effect::Parse(job) = effect else {
            others.push(effect);
            continue;
        };
        let tree = crate::core::syntax::parse(
            &mut parsers,
            &job.text,
            job.grammar,
            job.tree.as_ref(),
            &job.languages,
            &mut || false,
        )
        .map_err(|_| crate::core::syntax::ParseFailure::Stale);
        let result = crate::core::syntax::SyntaxResult {
            buffer: job.buffer,
            generation: job.generation,
            revision: job.revision,
            tree,
        };
        pending.extend(editor.handle(Event::Service(ServiceMessage::Parsed(Box::new(result)))));
    }
    others
}

/// The text of the message shown, or an empty string.
pub(super) fn message_text(editor: &Editor) -> &str {
    match editor.message() {
        Some(message) => message.text(),
        None => editor
            .output()
            .and_then(|output| output.lines().last())
            .unwrap_or(""),
    }
}

/// Returns the message shown: on the command line, or in the output view when it is too
/// long for the command line.
pub(super) fn shown_message(editor: &Editor) -> Option<String> {
    editor.message().map(|m| m.text().to_string()).or_else(|| {
        editor
            .output()
            .map(|o| o.lines().collect::<Vec<_>>().join("\n"))
    })
}

/// Runs ex command `command` and returns what it printed: the lines of output, or the
/// message. Closes the output.
pub(super) fn printed(editor: &mut Editor, command: &str) -> Vec<String> {
    run(editor, &format!(":{command}<CR>"));
    let lines = match editor.output() {
        Some(output) => output.lines().map(str::to_string).collect(),
        None => vec![message_text(editor).to_string()],
    };
    if editor.output().is_some() {
        run(editor, "<Esc>");
    }
    lines
}

/// The name of the buffer the current window shows.
pub(super) fn current_name(editor: &Editor) -> String {
    editor
        .current_buffer()
        .map(|b| editor.buffer_name(b))
        .unwrap_or_default()
}

fn numbered_lines(n: usize) -> String {
    (1..=n)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn cursor(editor: &Editor) -> (usize, usize) {
    let pos = editor.window().cursor();
    (pos.line.get(), pos.col.get())
}

#[test]
fn j_and_k_keep_the_desired_column() {
    let (mut editor, _) = editor_with("abcdef\nab\nabcdef", 80, 24);
    editor.window.set_cursor(
        Position::new(LineIdx::ZERO, ByteCol::new(4)),
        DisplayCol::new(4),
    );
    let _ = keys(&mut editor, "j");
    assert_eq!(cursor(&editor), (1, 1));
    let _ = keys(&mut editor, "j");
    assert_eq!(cursor(&editor), (2, 4));
    let _ = keys(&mut editor, "2k");
    assert_eq!(cursor(&editor), (0, 4));
}

#[test]
fn j_stops_at_the_last_line_and_fails_there() {
    let (mut editor, _) = editor_with("a\nb\nc", 80, 24);
    let _ = keys(&mut editor, "99j");
    assert_eq!(cursor(&editor), (2, 0));
    let _ = keys(&mut editor, "j");
    assert_eq!(cursor(&editor), (2, 0));
}

#[test]
fn gg_and_g_go_to_lines_and_first_non_blanks() {
    let (mut editor, _) = editor_with("a\n  b\n\tc", 80, 24);
    let _ = keys(&mut editor, "G");
    assert_eq!(cursor(&editor), (2, 1));
    let _ = keys(&mut editor, "2gg");
    assert_eq!(cursor(&editor), (1, 2));
    let _ = keys(&mut editor, "gg");
    assert_eq!(cursor(&editor), (0, 0));
    let _ = keys(&mut editor, "9G");
    assert_eq!(cursor(&editor), (2, 1));
}

#[test]
fn scrolloff_keeps_context_below_the_cursor() {
    // 24 rows: 22 text rows, a status line, and the command line.
    let (mut editor, _) = editor_with(&numbered_lines(100), 80, 24);
    assert_eq!(editor.window().height(), 22);
    let _ = keys(&mut editor, "20j");
    assert_eq!(editor.window().top_line().get(), 4); // lines 4..=25 shown, 5 below line 20
    let _ = keys(&mut editor, "G");
    assert_eq!(editor.window().top_line().get(), 78);
    let _ = keys(&mut editor, "gg");
    assert_eq!(editor.window().top_line().get(), 0);
}

#[test]
fn ctrl_e_and_ctrl_y_scroll_and_drag_the_cursor() {
    let (mut editor, _) = editor_with(&numbered_lines(100), 80, 24);
    let _ = keys(&mut editor, "10<C-e>");
    assert_eq!(editor.window().top_line().get(), 10);
    assert_eq!(cursor(&editor).0, 15);
    let _ = keys(&mut editor, "<C-y>");
    assert_eq!(editor.window().top_line().get(), 9);
    let _ = keys(&mut editor, "9<C-y>");
    assert_eq!(editor.window().top_line().get(), 0);
    assert_eq!(cursor(&editor).0, 15);
    let _ = keys(&mut editor, "50<C-y>");
    assert_eq!(editor.window().top_line().get(), 0);
}

#[test]
fn ctrl_d_and_ctrl_u_move_by_half_a_window() {
    let (mut editor, _) = editor_with(&numbered_lines(100), 80, 24);
    // Half of 22 rows is 11; the cursor then keeps 'scrolloff' (5) lines below the top.
    let _ = keys(&mut editor, "<C-d>");
    assert_eq!(
        (editor.window().top_line().get(), cursor(&editor).0),
        (11, 16)
    );
    let _ = keys(&mut editor, "<C-u>");
    assert_eq!(
        (editor.window().top_line().get(), cursor(&editor).0),
        (0, 5)
    );
    let _ = keys(&mut editor, "4<C-d>");
    assert_eq!(
        (editor.window().top_line().get(), cursor(&editor).0),
        (4, 9)
    );
    let _ = keys(&mut editor, "<C-d>"); // the count stuck in 'scroll'
    assert_eq!(
        (editor.window().top_line().get(), cursor(&editor).0),
        (8, 13)
    );
}

#[test]
fn ctrl_f_and_ctrl_b_page_with_two_lines_of_overlap() {
    let (mut editor, _) = editor_with(&numbered_lines(100), 80, 24);
    let _ = keys(&mut editor, "<C-f>");
    assert_eq!(editor.window().top_line().get(), 20);
    assert_eq!(cursor(&editor).0, 25);
    let _ = keys(&mut editor, "<C-b>");
    assert_eq!(editor.window().top_line().get(), 0);
    let _ = keys(&mut editor, "<C-b>"); // at the top: fails, nothing moves
    assert_eq!(editor.window().top_line().get(), 0);
}

#[test]
fn wrapped_lines_count_their_rows() {
    let long = "x".repeat(250);
    let text = format!("{long}\n{}", numbered_lines(30));
    // 10 columns: the first line takes 25 rows of a 10-row window.
    let (mut editor, _) = editor_with(&text, 10, 12);
    let _ = keys(&mut editor, "j");
    assert_eq!(editor.window().top_line().get(), 1);
}

#[test]
fn quit_commands_exit() {
    for command in [":q<CR>", ":quit!<CR>", ":qa<CR>", ":qall!<CR>"] {
        let (mut editor, _) = editor_with("x", 80, 24);
        let effects = keys(&mut editor, command);
        assert_eq!(effects, [Effect::Exit(ExitStatus::SUCCESS)], "{command}");
    }
}

#[test]
fn unknown_commands_report_e492() {
    let (mut editor, _) = editor_with("x", 80, 24);
    let _ = keys(&mut editor, ":frob<CR>");
    let message = editor.message().expect("an error is shown");
    assert_eq!(message.kind(), MessageKind::Error);
    assert_eq!(message.text(), "E492: Not an editor command: frob");
    assert_eq!(editor.mode(), Mode::Normal);
}

#[test]
fn debug_panic_is_not_a_command_without_test_hooks() {
    let (mut editor, _) = editor_with("x", 80, 24);
    let _ = keys(&mut editor, ":DebugPanic<CR>");
    assert!(
        editor
            .message()
            .is_some_and(|m| m.kind() == MessageKind::Error)
    );
}

#[test]
fn command_line_editing_and_cancelling() {
    let (mut editor, _) = editor_with("x", 80, 24);
    let _ = keys(&mut editor, ":qx<BS>");
    assert_eq!(editor.command_line(), "q");
    let _ = keys(&mut editor, "<BS><BS>");
    assert_eq!(editor.mode(), Mode::Normal);
    let _ = keys(&mut editor, ":abc<Esc>");
    assert_eq!((editor.mode(), editor.command_line()), (Mode::Normal, ""));
}

#[test]
fn alt_keys_type_nothing_on_the_command_line() {
    // Finding M0-1.6: <M-x> inserted a plain `x`.
    let (mut editor, _) = editor_with("x", 80, 24);
    let _ = keys(&mut editor, ":q<M-x><A-y><D-z>a");
    assert_eq!(editor.command_line(), "qa");
}

#[test]
fn the_command_line_length_is_bounded() {
    let (mut editor, _) = editor_with("x", 80, 24);
    let _ = keys(&mut editor, ":");
    let paste = |editor: &mut Editor, text: &str| {
        let _ = editor.handle(Event::Terminal(TerminalEvent::Paste(text.to_string())));
    };
    paste(&mut editor, &"a".repeat(MAX_COMMAND_LINE - 1));
    assert_eq!(editor.command_line().len(), MAX_COMMAND_LINE - 1);
    // A paste that does not fit is refused whole, not cut.
    paste(&mut editor, "bc");
    assert_eq!(editor.command_line().len(), MAX_COMMAND_LINE - 1);
    // A character that does not fit is not typed.
    let _ = keys(&mut editor, "界");
    assert_eq!(editor.command_line().len(), MAX_COMMAND_LINE - 1);
    let _ = keys(&mut editor, "b");
    assert_eq!(editor.command_line().len(), MAX_COMMAND_LINE);
    let _ = keys(&mut editor, "c");
    assert_eq!(editor.command_line().len(), MAX_COMMAND_LINE);
    assert!(editor.command_line().ends_with("ab"));
}

#[test]
fn load_messages_follow_vim() {
    let (editor, _) = editor_with("a\nb", 80, 24);
    assert_eq!(
        editor.message().map(Message::text),
        Some("\"/test/file.txt\" 2L, 3B")
    );

    let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
    let path = EnvPath::new("/x/new.txt").expect("absolute path");
    let effects = editor.open(vec![Location::local(path)]);
    let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
        panic!("load effect");
    };
    classify(&mut editor, buffer);
    let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
        buffer,
        result: Err(LoadFailure {
            kind: LoadFailureKind::NotFound,
            detail: String::new(),
        }),
    }));
    assert_eq!(
        editor.message().map(Message::text),
        Some("\"/x/new.txt\" [New]")
    );
    assert_eq!(
        editor.current_buffer().map(Buffer::load_state),
        Some(LoadState::New)
    );
}

#[test]
fn dos_and_latin1_files_are_flagged() {
    let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
    let path = EnvPath::new("/x/f").expect("absolute path");
    let effects = editor.open(vec![Location::local(path)]);
    let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
        panic!("load effect");
    };
    let metadata = FileMetadata {
        encoding: Encoding::Latin1,
        line_ending: LineEnding::Dos,
        end_of_line: false,
        read_only: true,
        ..FileMetadata::default()
    };
    classify(&mut editor, buffer);
    let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
        buffer,
        result: Ok(LoadedFile {
            text: Text::from("a"),
            metadata,
            bytes: 1,
        }),
    }));
    assert_eq!(
        editor.message().map(Message::text),
        Some("\"/x/f\" [readonly] [latin1] [dos] [noeol] 1L, 1B")
    );
    let ff = editor
        .options()
        .get(OptionId::FileFormat, editor.option_context());
    assert_eq!(ff, OptionValue::String("dos".into()));
}

#[test]
fn errors_stay_until_a_key_is_pressed() {
    let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
    editor.report_errors(&["first".to_string(), "second".to_string()]);
    let path = EnvPath::new("/x/f").expect("absolute path");
    let effects = editor.open(vec![Location::local(path)]);
    let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
        panic!("load effect");
    };
    let file = LoadedFile {
        text: Text::from("a"),
        metadata: FileMetadata::default(),
        bytes: 1,
    };
    classify(&mut editor, buffer);
    let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
        buffer,
        result: Ok(file),
    }));
    assert_eq!(
        editor.message().map(Message::text),
        Some("first (and 1 more; see the log)")
    );
    let _ = keys(&mut editor, "j");
    let _ = keys(&mut editor, ":frob<CR>");
    assert!(
        editor
            .message()
            .is_some_and(|m| m.text().starts_with("E492"))
    );
}

#[test]
fn shutdown_exits_with_failure() {
    let (mut editor, _) = editor_with("x", 80, 24);
    let effects = editor.handle(Event::Shutdown(ShutdownReason::Hangup));
    assert_eq!(effects, [Effect::Exit(ExitStatus::FAILURE)]);
    assert!(
        editor
            .handle(Event::Terminal(TerminalEvent::FocusGained))
            .is_empty()
    );
}

#[test]
fn only_the_shown_file_is_read_at_startup() {
    // Finding M0-1.2: more files than the file queue holds used to leave buffers waiting
    // in Loading forever. As in Vim, only the file the window shows is read.
    let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
    let locations: Vec<Location> = (0..200)
        .map(|i| Location::local(EnvPath::new(format!("/f{i}")).expect("absolute path")))
        .collect();
    let effects = editor.open(locations);
    let shown = editor.window().buffer();
    assert!(
        matches!(effects.as_slice(), [Effect::LoadFile { buffer, .. }] if *buffer == shown),
        "{effects:?}"
    );
    assert_eq!(editor.buffers.len(), 200);
    for (id, buffer) in &editor.buffers {
        let expected = if id == shown {
            LoadState::Loading {
                bytes: 0,
                total: None,
            }
        } else {
            LoadState::NotLoaded
        };
        assert_eq!(buffer.load_state(), expected);
    }
    assert!(editor.open(Vec::new()).is_empty());
}

#[test]
fn a_busy_file_service_leaves_the_buffer_unread_with_an_error() {
    let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
    let path = EnvPath::new("/x/f").expect("absolute path");
    let effects = editor.open(vec![Location::local(path)]);
    let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
        panic!("load effect");
    };
    classify(&mut editor, buffer);
    let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
        buffer,
        result: Err(LoadFailure {
            kind: LoadFailureKind::Busy,
            detail: "the file service is busy".into(),
        }),
    }));
    assert_eq!(
        editor.current_buffer().map(Buffer::load_state),
        Some(LoadState::NotLoaded)
    );
    let message = editor.message().expect("an error is shown");
    assert_eq!(message.kind(), MessageKind::Error);
    assert_eq!(
        message.text(),
        "guru: \"/x/f\" was not read: the file service is busy"
    );
    // The buffer can be read again: starting a load asks for it once more.
    assert!(editor.start_load(buffer).is_some());
}

#[test]
fn files_over_the_size_limit_fail_with_a_message() {
    let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
    let path = EnvPath::new("/x/big").expect("absolute path");
    let effects = editor.open(vec![Location::local(path)]);
    let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
        panic!("load effect");
    };
    classify(&mut editor, buffer);
    let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
        buffer,
        result: Err(LoadFailure {
            kind: LoadFailureKind::TooLarge,
            detail: "it is larger than the limit".into(),
        }),
    }));
    assert_eq!(
        editor.current_buffer().map(Buffer::load_state),
        Some(LoadState::Failed)
    );
    assert_eq!(
        editor.message().map(Message::text),
        Some("guru: could not read \"/x/big\": it is larger than the limit")
    );
}

fn nowrap(editor: &mut Editor) {
    let _ = editor
        .options
        .set_global(OptionId::Wrap, OptionValue::Bool(false));
}

#[test]
fn nowrap_scrolls_a_wide_character_under_the_cursor_into_view() {
    // Finding M0-1.5: the cursor on a wide character cut by the right edge disappeared.
    let (mut editor, _) = editor_with("a\n         界x", 10, 5);
    nowrap(&mut editor);
    let _ = keys(&mut editor, "G");
    assert_eq!(cursor(&editor), (1, 9));
    let left = editor.window().left_col().get();
    // 界 takes display columns 9 and 10; both are inside the window.
    assert!(left <= 9 && 11 <= left + 10, "left column {left}");
}

#[test]
fn nowrap_scrolls_a_tab_under_the_cursor_into_view() {
    // The cursor sits on the last column of a tab; a tab cut by the right edge hid it.
    let (mut editor, _) = editor_with("a\n        \t", 10, 5);
    nowrap(&mut editor);
    let _ = keys(&mut editor, "G");
    assert_eq!(cursor(&editor), (1, 8));
    let left = editor.window().left_col().get();
    // The tab takes display columns 8 to 15.
    assert!(left <= 8 && 16 <= left + 10, "left column {left}");
}

#[test]
fn nowrap_keeps_the_cursor_column_of_a_tab_wider_than_the_window() {
    let (mut editor, _) = editor_with("a\nxxxxxxxx\t\nz", 4, 5);
    nowrap(&mut editor);
    let _ = editor
        .options
        .set_global(OptionId::TabStop, OptionValue::Number(16));
    editor.window.set_cursor(
        Position::new(LineIdx::ZERO, ByteCol::ZERO),
        DisplayCol::new(9),
    );
    let _ = keys(&mut editor, "j");
    assert_eq!(cursor(&editor), (1, 8));
    let left = editor.window().left_col().get();
    // The tab takes display columns 8 to 15; the cursor is on column 15.
    assert!(left <= 15 && 15 < left + 4, "left column {left}");
}

#[test]
fn the_cursor_is_never_inside_a_grapheme_cluster() {
    let (mut editor, _) = editor_with("e\u{301}x\nab", 80, 24);
    assert!(editor.cursor_is_valid());
    editor.window.set_cursor(
        Position::new(LineIdx::ZERO, ByteCol::new(1)),
        DisplayCol::ZERO,
    );
    assert!(
        !editor.cursor_is_valid(),
        "byte 1 is inside the cluster e + U+0301"
    );
    editor.window.set_cursor(
        Position::new(LineIdx::ZERO, ByteCol::new(3)),
        DisplayCol::new(1),
    );
    assert!(editor.cursor_is_valid());
}

#[test]
fn tiny_terminals_keep_a_one_row_window() {
    let (mut editor, _) = editor_with(&numbered_lines(10), 80, 24);
    let _ = editor.handle(Event::Terminal(TerminalEvent::Resize {
        width: 1,
        height: 1,
    }));
    assert_eq!((editor.window().width(), editor.window().height()), (1, 1));
    let _ = keys(&mut editor, "G<C-b><C-f><C-u><C-d>");
    assert!(editor.cursor_is_valid());
}

// ---------------------------------------------------------------------------------------------
// Milestone M1: what the table-driven cases in tests/editing cannot show (time slices,
// interrupts, the clipboard service, messages, and state the UI reads).
// ---------------------------------------------------------------------------------------------

mod m1 {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use super::*;
    use crate::core::clock::Clock;
    use crate::core::edit::VisualKind;
    use crate::core::event::{ClipboardSelection, ClipboardText};

    /// A clock that moves on 1 ms every time it is read, so that a long macro uses up its
    /// time slice.
    #[derive(Debug, Default)]
    struct SteppingClock {
        nanos: AtomicU64,
    }

    impl Clock for SteppingClock {
        fn now(&self) -> Duration {
            Duration::from_nanos(self.nanos.fetch_add(1_000_000, Ordering::Relaxed))
        }
    }

    fn editor_from(text: &str, config: EditorConfig, clock: Arc<dyn Clock>) -> Editor {
        let mut editor = Editor::new(config, clock);
        let path = EnvPath::new("/test/file.txt").expect("absolute path");
        let effects = editor.open(vec![Location::local(path)]);
        let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
            panic!("opening a file asks to load it");
        };
        let file = LoadedFile {
            text: Text::from(text),
            metadata: FileMetadata {
                end_of_line: true,
                ..FileMetadata::default()
            },
            bytes: u64::try_from(text.len()).unwrap_or(0),
        };
        classify(&mut editor, buffer);
        let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(file),
        }));
        editor
    }

    fn contents(editor: &Editor) -> String {
        editor
            .current_buffer()
            .map(|b| b.text().contents())
            .unwrap_or_default()
    }

    fn message(editor: &Editor) -> Option<String> {
        shown_message(editor)
    }

    fn resumes(effects: &[Effect]) -> bool {
        effects.iter().any(|e| {
            matches!(e, Effect::SetTimer { id, after } if *id == TYPEAHEAD_TIMER && after.is_zero())
        })
    }

    /// Delivers typeahead timers until the editor stops asking; returns how many it took.
    fn run_slices(editor: &mut Editor, mut effects: Vec<Effect>) -> usize {
        let mut slices = 0;
        while resumes(&effects) {
            slices += 1;
            assert!(slices < 100_000, "the macro never finishes");
            effects = editor.handle(Event::Timer(TYPEAHEAD_TIMER));
        }
        slices
    }

    #[test]
    fn a_long_macro_runs_in_time_slices_and_finishes() {
        let clock: Arc<dyn Clock> = Arc::new(SteppingClock::default());
        let mut editor = editor_from(&"a".repeat(3000), EditorConfig::default(), clock);
        let _ = keys(&mut editor, "qaxq");
        let effects = keys(&mut editor, "2000@a");
        assert!(resumes(&effects), "a long macro yields to the event loop");
        assert!(editor.has_typeahead());
        let slices = run_slices(&mut editor, effects);
        assert!(slices > 1, "the macro takes several slices");
        assert_eq!(contents(&editor), "a".repeat(999));
        assert!(!editor.has_typeahead());
    }

    #[test]
    fn typed_keys_wait_behind_a_running_macro() {
        let clock: Arc<dyn Clock> = Arc::new(SteppingClock::default());
        let mut editor = editor_from(&"a".repeat(3000), EditorConfig::default(), clock);
        let _ = keys(&mut editor, "qaxq");
        let mut effects = keys(&mut editor, "2000@a");
        effects.extend(keys(&mut editor, "0iX<Esc>"));
        let _ = run_slices(&mut editor, effects);
        assert_eq!(contents(&editor), format!("X{}", "a".repeat(999)));
    }

    #[test]
    fn ctrl_c_interrupts_a_runaway_macro() {
        let flag = Arc::new(AtomicBool::new(false));
        let config = EditorConfig {
            interrupt: Some(Arc::clone(&flag)),
            ..EditorConfig::default()
        };
        let clock: Arc<dyn Clock> = Arc::new(SteppingClock::default());
        let mut editor = editor_from("abc", config, clock);
        // The register runs `rx` and then itself, forever.
        let _ = keys(&mut editor, "qaqqarx@aq");
        let effects = keys(&mut editor, "@a");
        assert!(resumes(&effects));
        flag.store(true, Ordering::Relaxed);
        let effects = editor.handle(Event::Timer(TYPEAHEAD_TIMER));
        assert!(!resumes(&effects));
        assert!(!editor.has_typeahead());
        assert_eq!(message(&editor).as_deref(), Some("Interrupted"));
        // Typing goes on as usual.
        let _ = keys(&mut editor, "$ry");
        assert_eq!(contents(&editor), "xby");
    }

    #[test]
    fn deep_macro_recursion_stops_with_e169() {
        let (mut editor, _) = editor_with("abc", 80, 24);
        // `@a` followed by more keys is not a tail call, so each run nests one level deeper.
        let _ = keys(&mut editor, "qaq");
        let _ = keys(&mut editor, "qa@a~q");
        let _ = keys(&mut editor, "0@a");
        assert_eq!(
            message(&editor).as_deref(),
            Some("E169: Command too recursive")
        );
        assert_eq!(
            contents(&editor),
            "Abc",
            "the keys after the failure do not run"
        );
    }

    #[test]
    fn too_much_typeahead_fails_with_e223() {
        let (mut editor, _) = editor_with("abc", 80, 24);
        let _ = keys(&mut editor, "qaxq");
        let _ = keys(&mut editor, "99999999@a");
        assert_eq!(message(&editor).as_deref(), Some("E223: Recursive mapping"));
        assert_eq!(contents(&editor), "bc");
    }

    #[test]
    fn executing_an_empty_register_fails() {
        let (mut editor, _) = editor_with("abc", 80, 24);
        let _ = keys(&mut editor, "@z");
        assert_eq!(contents(&editor), "abc");
        let _ = keys(&mut editor, "@@");
        assert_eq!(
            message(&editor).as_deref(),
            Some("E748: No previously used register")
        );
    }

    // Clipboard (G5).

    fn clipboard_editor(access: ClipboardAccess) -> Editor {
        let config = EditorConfig {
            clipboard: access,
            ..EditorConfig::default()
        };
        editor_from("abc", config, Arc::new(ManualClock::default()))
    }

    #[test]
    fn put_from_the_clipboard_waits_for_the_text_and_holds_typed_keys() {
        let mut editor = clipboard_editor(ClipboardAccess::ReadWrite);
        let effects = keys(&mut editor, "\"+p");
        assert!(effects.contains(&Effect::ReadClipboard {
            selection: ClipboardSelection::Clipboard,
            request: 1,
        }));
        assert!(effects.contains(&Effect::SetTimer {
            id: CLIPBOARD_TIMER,
            after: CLIPBOARD_TIMEOUT
        }));
        // Keys typed meanwhile wait for the put.
        let _ = keys(&mut editor, "x");
        assert_eq!(contents(&editor), "abc");
        let _ = editor.handle(Event::Service(ServiceMessage::ClipboardText {
            selection: ClipboardSelection::Clipboard,
            request: 1,
            text: Some(ClipboardText::new("XY".to_string())),
        }));
        assert_eq!(contents(&editor), "aXbc", "the put, then the typed x");
    }

    #[test]
    fn a_clipboard_read_that_times_out_uses_the_last_text_written() {
        let mut editor = clipboard_editor(ClipboardAccess::ReadWrite);
        let effects = keys(&mut editor, "\"+yl");
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::SetClipboard {
                terminal: false,
                ..
            }
        )));
        let _ = keys(&mut editor, "$\"+p");
        let _ = editor.handle(Event::Timer(CLIPBOARD_TIMER));
        assert_eq!(contents(&editor), "abca");
        assert_eq!(
            message(&editor).as_deref(),
            Some("guru: the clipboard did not answer; using the last text yanked")
        );
        // A late answer changes nothing.
        let _ = editor.handle(Event::Service(ServiceMessage::ClipboardText {
            selection: ClipboardSelection::Clipboard,
            request: 1,
            text: Some(ClipboardText::new("late".to_string())),
        }));
        assert_eq!(contents(&editor), "abca");
    }

    #[test]
    fn ctrl_c_cancels_a_clipboard_wait() {
        let mut editor = clipboard_editor(ClipboardAccess::ReadWrite);
        let _ = keys(&mut editor, "\"+px");
        let _ = keys(&mut editor, "<C-c>");
        assert_eq!(
            contents(&editor),
            "abc",
            "neither the put nor the held x runs"
        );
        let _ = editor.handle(Event::Service(ServiceMessage::ClipboardText {
            selection: ClipboardSelection::Clipboard,
            request: 1,
            text: Some(ClipboardText::new("late".to_string())),
        }));
        assert_eq!(contents(&editor), "abc");
        let _ = keys(&mut editor, "x");
        assert_eq!(contents(&editor), "bc", "typing works again");
    }

    #[test]
    fn a_failed_clipboard_write_falls_back_to_the_terminal() {
        let mut editor = clipboard_editor(ClipboardAccess::ReadWrite);
        let _ = keys(&mut editor, "\"+yl");
        let effects = editor.handle(Event::Service(ServiceMessage::ClipboardWriteFailed {
            selection: ClipboardSelection::Clipboard,
            text: ClipboardText::new("a".to_string()),
        }));
        assert_eq!(
            effects,
            vec![Effect::SetClipboard {
                selection: ClipboardSelection::Clipboard,
                text: ClipboardText::new("a".to_string()),
                terminal: true,
            }]
        );
        // From now on reads use the register: no request, no wait.
        let effects = keys(&mut editor, "$\"+p");
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::ReadClipboard { .. }))
        );
        assert_eq!(contents(&editor), "abca");
    }

    #[test]
    fn terminal_clipboard_writes_have_a_size_limit() {
        let config = EditorConfig {
            clipboard: ClipboardAccess::WriteOnly,
            ..EditorConfig::default()
        };
        let big = "x".repeat(OSC52_PAYLOAD_LIMIT);
        let mut editor = editor_from(&big, config, Arc::new(ManualClock::default()));
        let effects = keys(&mut editor, "\"+yy");
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::SetClipboard { .. }))
        );
        assert!(message(&editor).is_some_and(|m| m.contains("too large")));
        // A small yank goes through the terminal.
        let effects = keys(&mut editor, "\"+yl");
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::SetClipboard { terminal: true, .. }))
        );
    }

    #[test]
    fn without_a_clipboard_the_registers_still_work() {
        let mut editor = clipboard_editor(ClipboardAccess::None);
        let effects = keys(&mut editor, "\"+yl$\"+p");
        assert!(!effects.iter().any(|e| matches!(
            e,
            Effect::SetClipboard { .. } | Effect::ReadClipboard { .. }
        )));
        assert_eq!(contents(&editor), "abca");
    }

    // Messages (Vim's wording).

    #[test]
    fn yank_shift_and_case_messages_follow_vim() {
        let (mut editor, _) = editor_with("a\nb\nc\nd", 80, 24);
        let _ = keys(&mut editor, "3yy");
        assert_eq!(message(&editor).as_deref(), Some("3 lines yanked"));
        let _ = keys(&mut editor, "\"a3yy");
        assert_eq!(message(&editor).as_deref(), Some("3 lines yanked into \"a"));
        let _ = keys(&mut editor, "3>>");
        assert_eq!(message(&editor).as_deref(), Some("3 lines >ed 1 time"));
        let _ = keys(&mut editor, "g~2j");
        assert_eq!(message(&editor).as_deref(), Some("3 lines changed"));
        let _ = keys(&mut editor, "<C-v>jjly");
        assert_eq!(message(&editor).as_deref(), Some("block of 3 lines yanked"));
    }

    #[test]
    fn undo_messages_follow_vim() {
        let clock = Arc::new(ManualClock::default());
        let mut editor = editor_from("abc", EditorConfig::default(), clock.clone());
        let _ = keys(&mut editor, "x");
        clock.advance(Duration::from_secs(5));
        let _ = keys(&mut editor, "u");
        assert_eq!(
            message(&editor).as_deref(),
            Some("1 change; before #1  5 seconds ago")
        );
        let _ = keys(&mut editor, "<C-r>");
        assert_eq!(
            message(&editor).as_deref(),
            Some("1 change; after #1  5 seconds ago")
        );
        let _ = keys(&mut editor, "<C-r>");
        assert_eq!(
            message(&editor).as_deref(),
            Some("Already at newest change")
        );
    }

    #[test]
    fn undo_reports_lines_added_and_removed() {
        let (mut editor, _) = editor_with("a\nb\nc\nd", 80, 24);
        let _ = keys(&mut editor, "3ddu");
        assert_eq!(
            message(&editor)
                .as_deref()
                .map(|m| m.split(';').next().unwrap_or("")),
            Some("3 more lines")
        );
        let _ = keys(&mut editor, "<C-r>");
        assert_eq!(
            message(&editor)
                .as_deref()
                .map(|m| m.split(';').next().unwrap_or("")),
            Some("3 fewer lines")
        );
    }

    #[test]
    fn putting_an_empty_register_reports_e353() {
        let (mut editor, _) = editor_with("abc", 80, 24);
        let _ = keys(&mut editor, "\"zp");
        assert_eq!(
            message(&editor).as_deref(),
            Some("E353: Nothing in register z")
        );
    }

    // State the UI reads.

    #[test]
    fn recording_is_reported_until_q() {
        let (mut editor, _) = editor_with("abc", 80, 24);
        let _ = keys(&mut editor, "qa");
        assert_eq!(editor.recording(), RegisterName::from_char('a'));
        let _ = keys(&mut editor, "xq");
        assert_eq!(editor.recording(), None);
    }

    #[test]
    fn the_selection_follows_the_visual_area() {
        let (mut editor, _) = editor_with("hello world\nsecond", 80, 24);
        assert!(editor.selection().is_none());
        let _ = keys(&mut editor, "wvj");
        let selection = editor.selection().expect("a selection");
        assert_eq!(selection.kind, VisualKind::Char);
        assert_eq!(
            selection.start,
            Position::new(LineIdx::ZERO, ByteCol::new(6))
        );
        assert_eq!(
            selection.end,
            Position::new(LineIdx::new(1), ByteCol::new(5))
        );
        let _ = keys(&mut editor, "<Esc>");
        assert!(editor.selection().is_none());
    }

    #[test]
    fn the_completion_menu_lists_matches_and_the_selection() {
        let (mut editor, _) = editor_with("foobar foobaz\n", 80, 24);
        let _ = keys(&mut editor, "Gifoo<C-p>");
        let menu = editor.completion_menu().expect("a menu");
        // Shown in buffer order; `<C-p>` starts at the nearest match, at the bottom.
        assert_eq!(menu.items, ["foobar", "foobaz"]);
        assert_eq!(menu.selected, Some(1));
        assert_eq!(message(&editor).as_deref(), Some("match 1 of 2"));
        let _ = keys(&mut editor, "<C-p>");
        assert_eq!(editor.completion_menu().map(|m| m.selected), Some(Some(0)));
        assert_eq!(message(&editor).as_deref(), Some("match 2 of 2"));
        let _ = keys(&mut editor, "<C-p>");
        let menu = editor.completion_menu().expect("a menu");
        assert_eq!(menu.selected, None, "back at the original text");
        assert_eq!(message(&editor).as_deref(), Some("Back at original"));
        let _ = keys(&mut editor, "<C-n>");
        assert_eq!(editor.completion_menu().map(|m| m.selected), Some(Some(0)));
        let _ = keys(&mut editor, "<Esc>");
        assert!(editor.completion_menu().is_none());
    }

    #[test]
    fn the_cursor_may_sit_past_the_end_only_in_insert_mode() {
        let (mut editor, _) = editor_with("abc", 80, 24);
        let _ = keys(&mut editor, "A");
        assert_eq!(cursor(&editor), (0, 3));
        assert!(editor.cursor_is_valid());
        let _ = keys(&mut editor, "<Esc>");
        assert_eq!(cursor(&editor), (0, 2));
    }

    #[test]
    fn showing_the_mode_clears_a_message_from_an_earlier_key() {
        let (mut editor, _) = editor_with("abc", 80, 24);
        assert!(
            message(&editor).is_some(),
            "loading the file shows a message"
        );
        let _ = keys(&mut editor, "i");
        assert_eq!(message(&editor), None, "-- INSERT -- replaces it");
        let _ = keys(&mut editor, "<Esc>:nosuchcommand<CR>");
        assert!(message(&editor).is_some_and(|m| m.starts_with("E492")));
        let _ = keys(&mut editor, "qa");
        assert_eq!(message(&editor), None, "recording @a replaces it");
    }

    #[test]
    fn a_message_from_the_key_that_changes_the_mode_stays() {
        let (mut editor, _) = editor_with("abc", 80, 24);
        // The `<CR>` that runs the command line returns to Insert mode and shows the error.
        let _ = keys(&mut editor, "i<C-o>:nosuchcommand<CR>");
        assert_eq!(editor.mode(), Mode::Insert);
        assert!(
            message(&editor).is_some_and(|m| m.contains("E492")),
            "the error from the command that returns to Insert mode is shown"
        );
    }

    // Regressions from the M1 code review.

    /// Opens the test file and classifies it, without answering the read.
    fn open_unread() -> (Editor, BufferId) {
        let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
        let path = EnvPath::new("/test/file.txt").expect("absolute path");
        let effects = editor.open(vec![Location::local(path)]);
        let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
            panic!("opening a file asks to load it");
        };
        classify(&mut editor, buffer);
        (editor, buffer)
    }

    fn finish_read(editor: &mut Editor, buffer: BufferId, text: &str) {
        let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(LoadedFile {
                text: Text::from(text),
                metadata: FileMetadata {
                    end_of_line: true,
                    ..FileMetadata::default()
                },
                bytes: u64::try_from(text.len()).unwrap_or(0),
            }),
        }));
    }

    fn read_request(effects: &[Effect]) -> u64 {
        effects
            .iter()
            .find_map(|e| match e {
                Effect::ReadClipboard { request, .. } => Some(*request),
                _ => None,
            })
            .expect("the clipboard is read")
    }

    fn clipboard_answer(request: u64, text: &str) -> Event {
        Event::Service(ServiceMessage::ClipboardText {
            selection: ClipboardSelection::Clipboard,
            request,
            text: Some(ClipboardText::new(text.to_string())),
        })
    }

    fn register_text(editor: &Editor, name: char) -> Option<String> {
        editor
            .registers()
            .get(RegisterName::from_char(name).expect("a register name"))
            .map(|value| value.text())
    }

    /// Sets 'clipboard' (there is no `:set` yet).
    fn set_clipboard_option(editor: &mut Editor, value: &str) {
        let _ = editor.options.set_global(
            OptionId::Clipboard,
            OptionValue::StringList(
                value
                    .split(',')
                    .filter(|item| !item.is_empty())
                    .map(str::to_string)
                    .collect(),
            ),
        );
    }

    fn selections_set(effects: &[Effect]) -> Vec<ClipboardSelection> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::SetClipboard { selection, .. } => Some(*selection),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn keys_typed_while_the_file_is_read_run_after_it() {
        // Regression (1.1): an edit made while the file was read was replaced by its text.
        let (mut editor, buffer) = open_unread();
        let _ = keys(&mut editor, "x");
        assert_eq!(contents(&editor), "");
        finish_read(&mut editor, buffer, "abc");
        assert_eq!(contents(&editor), "bc");
    }

    #[test]
    fn ctrl_c_drops_keys_held_for_a_read_and_the_text_cannot_change_until_read() {
        let (mut editor, buffer) = open_unread();
        let _ = keys(&mut editor, "ihello<Esc>");
        let _ = keys(&mut editor, "<C-c>");
        assert_eq!(message(&editor).as_deref(), Some("Interrupted"));
        let _ = keys(&mut editor, "x");
        assert!(
            message(&editor).is_some_and(|m| m.contains("is still being read")),
            "{:?}",
            message(&editor)
        );
        let _ = keys(&mut editor, "ihi");
        assert_eq!(
            editor.mode(),
            Mode::Normal,
            "Insert mode waits for the text"
        );
        finish_read(&mut editor, buffer, "abc");
        assert_eq!(contents(&editor), "abc");
        assert!(!editor.current_buffer().is_some_and(Buffer::is_modified));
        let _ = keys(&mut editor, "x");
        assert_eq!(contents(&editor), "bc", "keys are taken again");
    }

    #[test]
    fn keys_typed_while_the_file_is_read_again_run_after_it() {
        // Regression (1.1): `:e!` replaced the text with the file's after a change typed
        // meanwhile.
        let (mut editor, _) = editor_with("abc", 80, 24);
        let effects = keys(&mut editor, ":e!<CR>");
        let buffer = effects
            .iter()
            .find_map(|e| match e {
                Effect::LoadFile { buffer, .. } => Some(*buffer),
                _ => None,
            })
            .expect("the file is read again");
        let _ = keys(&mut editor, "x");
        assert_eq!(contents(&editor), "abc");
        finish_read(&mut editor, buffer, "new");
        assert_eq!(contents(&editor), "ew");
    }

    #[test]
    fn huge_counts_fail_with_e1240_rather_than_using_up_memory() {
        // Regression (1.3): these built gigabytes of text.
        let e1240 = Some("E1240: Resulting text too long".to_string());
        let (mut editor, _) = editor_with("abc\ndef", 80, 24);
        let _ = keys(&mut editor, "yl999999999p");
        assert_eq!(message(&editor), e1240);
        let _ = keys(&mut editor, "yy999999999p");
        assert_eq!(message(&editor), e1240);
        let _ = keys(&mut editor, "V999999999>");
        assert_eq!(message(&editor), e1240);
        assert_eq!(contents(&editor), "abc\ndef");
        let _ = keys(&mut editor, "<Esc>999999999ix<Esc>");
        assert_eq!(message(&editor), e1240);
        assert_eq!(contents(&editor), "xabc\ndef", "only the text typed");
        let _ = keys(&mut editor, "u999999999ox<Esc>");
        assert_eq!(message(&editor), e1240);
        assert_eq!(contents(&editor), "abc\nx\ndef", "only the line opened");
        // Counts that fit still work.
        let _ = keys(&mut editor, "u3ix<Esc>");
        assert_eq!(contents(&editor), "xxxabc\ndef");
    }

    #[test]
    fn huge_sentence_counts_finish() {
        // Regression (1.3): these looped once per count, a billion times, when the text ran
        // out of sentences.
        let (mut editor, _) = editor_with("", 80, 24);
        let _ = keys(&mut editor, "999999999)999999999(");
        let (mut editor, _) = editor_with("One. Two. Three.", 80, 24);
        let _ = keys(&mut editor, "999999999)");
        let _ = keys(&mut editor, "0d999999999as");
        let _ = keys(&mut editor, "u0v999999999is<Esc>0v999999999as<Esc>");
        assert_eq!(contents(&editor), "One. Two. Three.");
    }

    #[test]
    fn a_clipboard_answer_to_an_earlier_request_is_ignored() {
        // Regression (1.4): a late answer to a read that timed out was taken as the answer to
        // the next read.
        let mut editor = clipboard_editor(ClipboardAccess::ReadWrite);
        let first = read_request(&keys(&mut editor, "\"+p"));
        let _ = editor.handle(Event::Timer(CLIPBOARD_TIMER));
        let second = read_request(&keys(&mut editor, "\"+p"));
        assert_ne!(first, second);
        let _ = editor.handle(clipboard_answer(first, "old"));
        assert_eq!(contents(&editor), "abc", "not the answer waited for");
        let _ = editor.handle(clipboard_answer(second, "new"));
        assert_eq!(contents(&editor), "anewbc");
    }

    #[test]
    fn insert_mode_does_not_resume_in_a_buffer_that_cannot_be_changed() {
        // Regression (M3 review H-1): resuming after `<C-o>` did not check 'modifiable'.
        let (mut editor, _) = editor_with("one", 40, 10);
        let _ = keys(&mut editor, "ia<C-o>:set nomodifiable<CR>");
        assert_eq!(editor.mode(), Mode::Normal);
        assert!(editor.insert.is_none());
        let _ = keys(&mut editor, "x");
        assert_eq!(contents(&editor), "aone", "nothing more is typed");
    }

    #[test]
    fn an_insert_session_never_types_into_another_window() {
        // Regression (M3 review H-1): an Insert session must not go on in, or repeat its text
        // into, a window it was not started in. Leaving the window ends it.
        let (mut editor, _) = editor_with("one", 40, 10);
        let _ = keys(&mut editor, ":new<CR>3ia<C-o><C-w>j");
        assert_eq!(editor.mode(), Mode::Normal);
        assert!(editor.insert.is_none());
        let _ = keys(&mut editor, "<Esc>");
        assert_eq!(contents(&editor), "one");
    }

    #[test]
    fn ctrl_o_put_from_the_clipboard_returns_to_insert_mode_after_the_put() {
        // Regression (1.4): Insert mode resumed before the clipboard answered, so the put ran
        // in Insert mode's place. The result is that of the same put from another register.
        let mut editor = clipboard_editor(ClipboardAccess::ReadWrite);
        let request = read_request(&keys(&mut editor, "i<C-o>\"+p"));
        assert_eq!(editor.mode(), Mode::InsertNormal);
        let _ = keys(&mut editor, "z");
        let _ = editor.handle(clipboard_answer(request, "XY"));
        assert_eq!(editor.mode(), Mode::Insert);
        let mut named = clipboard_editor(ClipboardAccess::ReadWrite);
        let _ = keys(&mut named, "iXY<Esc>0\"ad2l");
        let _ = keys(&mut named, "i<C-o>\"apz");
        assert_eq!(contents(&editor), contents(&named));
        assert_eq!(cursor(&editor), cursor(&named));
    }

    #[test]
    fn repeating_an_insert_of_the_clipboard_reads_it_again() {
        // Regression (1.4): `.` inserted the clipboard's text from before, or nothing.
        let mut editor = clipboard_editor(ClipboardAccess::ReadWrite);
        let request = read_request(&keys(&mut editor, "i<C-r>+"));
        let _ = editor.handle(clipboard_answer(request, "1"));
        let _ = keys(&mut editor, "<Esc>");
        assert_eq!(contents(&editor), "1abc");
        let request = read_request(&keys(&mut editor, "."));
        assert_eq!(
            contents(&editor),
            "1abc",
            "the repeat waits for the clipboard"
        );
        let _ = editor.handle(clipboard_answer(request, "2"));
        assert_eq!(contents(&editor), "21abc");
    }

    /// An editor whose file is on the persistence skip list.
    fn skip_listed_editor(clipboard: &str) -> Editor {
        let mut editor = clipboard_editor(ClipboardAccess::ReadWrite);
        let buffer = editor.window().buffer();
        let location = editor
            .current_buffer()
            .and_then(|b| b.location().cloned())
            .expect("a file");
        let _ = editor.handle(Event::Service(ServiceMessage::FileClassified {
            buffer,
            location,
            skip_listed: true,
        }));
        set_clipboard_option(&mut editor, clipboard);
        editor
    }

    #[test]
    fn text_from_a_skip_listed_file_is_not_copied_to_the_clipboard_implicitly() {
        // Regression (2.2): 'clipboard' sent text from files on the skip list to the system
        // clipboard.
        let mut editor = skip_listed_editor("unnamed,unnamedplus");
        let effects = keys(&mut editor, "yl");
        assert!(selections_set(&effects).is_empty());
        let effects = keys(&mut editor, "p");
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::ReadClipboard { .. }))
        );
        assert_eq!(contents(&editor), "aabc", "the text yanked is put");
        // Asked for by name, the clipboard is used.
        let effects = keys(&mut editor, "\"+yl");
        assert_eq!(selections_set(&effects), [ClipboardSelection::Clipboard]);
    }

    #[test]
    fn registers_filled_in_a_skip_listed_file_are_sensitive() {
        // Regression (2.2): `".`, `":`, and recordings carried no sensitive flag.
        let typed = "ihi<Esc>:edit<CR>qaxq";
        let mut editor = skip_listed_editor("");
        let _ = keys(&mut editor, typed);
        let mut plain = clipboard_editor(ClipboardAccess::ReadWrite);
        let _ = keys(&mut plain, typed);
        for name in ['.', ':', 'a'] {
            let name = RegisterName::from_char(name).expect("a register name");
            assert!(editor.registers().is_sensitive(name), "{name:?}");
            assert!(!plain.registers().is_sensitive(name), "{name:?}");
        }
    }

    #[test]
    fn lines_typed_in_a_skip_listed_file_stay_unsaved_when_used_again_elsewhere() {
        // Finding H-5: a search or command recalled in another buffer was saved.
        let mut editor = skip_listed_editor("");
        let _ = keys(&mut editor, "/abc<CR>:set ts=4<CR>");
        let _ = keys(&mut editor, ":enew<CR>");
        assert!(!editor.in_skip_listed_buffer());
        let _ = keys(&mut editor, "/<Up><CR>:set ts=4<CR>:set sw=2<CR>");
        let state = editor.saved_state();
        assert!(
            state.search_history.iter().all(|e| e.text != "abc"),
            "{:?}",
            state.search_history
        );
        assert!(
            state.command_history.iter().all(|e| e.text != "set ts=4"),
            "{:?}",
            state.command_history
        );
        // What is typed only here is saved.
        assert!(state.command_history.iter().any(|e| e.text == "set sw=2"));
    }

    #[test]
    fn unloading_a_buffer_drops_the_copy_of_its_text_kept_for_searching() {
        // Finding H-5: only `:bwipeout` dropped it; the text of an unloaded buffer, perhaps of
        // a skip-listed file, stayed in memory.
        for (typed, unloaded) in [
            // 'nohidden': leaving the buffer with `:enew!` unloads it.
            (":set nohidden<CR>:enew!<CR>", ":set nohidden<CR>:enew!<CR>"),
            // 'hidden' (the default) keeps it loaded until `:bdelete`.
            (":enew<CR>", ":enew<CR>:bdelete 1<CR>"),
        ] {
            for (keys_typed, emptied) in [(typed, typed == unloaded), (unloaded, true)] {
                let (mut editor, buffer) = editor_with("one two", 80, 24);
                let _ = keys(&mut editor, "/two<CR>");
                assert!(editor.search.texts.total_bytes() > 0);
                let _ = keys(&mut editor, keys_typed);
                assert_eq!(
                    editor.search.texts.total_bytes() == 0,
                    emptied,
                    "{keys_typed}"
                );
                let loaded =
                    editor.buffer(buffer).map(Buffer::load_state) == Some(LoadState::Loaded);
                assert_eq!(loaded, !emptied, "{keys_typed}");
            }
        }
    }

    #[test]
    fn deleting_multibyte_text_while_typing_keeps_the_dot_register_whole() {
        // Regression (3.2): `<BS>`, `<C-w>`, and `<C-u>` took bytes, not characters, off the
        // text typed.
        for (typed, expected) in [
            ("iaéé<BS><Esc>", "aé"),
            ("iab éé<C-w><Esc>", "ab "),
            ("iéé<C-u>x<Esc>", "x"),
            ("ie\u{301}e\u{301}<BS><Esc>", "e\u{301}"),
        ] {
            let (mut editor, _) = editor_with("", 80, 24);
            let _ = keys(&mut editor, typed);
            assert_eq!(
                register_text(&editor, '.').as_deref(),
                Some(expected),
                "{typed}"
            );
        }
    }

    #[test]
    fn unnamedplus_yanks_also_fill_register_zero() {
        // Regression (3.5): with "unnamedplus", a yank skipped `"0`.
        let mut editor = clipboard_editor(ClipboardAccess::ReadWrite);
        set_clipboard_option(&mut editor, "unnamedplus");
        let effects = keys(&mut editor, "yl");
        assert_eq!(selections_set(&effects), [ClipboardSelection::Clipboard]);
        assert_eq!(register_text(&editor, '0').as_deref(), Some("a"));
    }

    #[test]
    fn unnamed_with_unnamedplus_yanks_to_both_and_deletes_to_plus() {
        // Regression (3.5): "unnamed" was ignored when "unnamedplus" was also set. Vim's
        // op_yank() copies a yank to both; adjust_clip_reg() sends a delete to `"+`.
        let mut editor = clipboard_editor(ClipboardAccess::ReadWrite);
        set_clipboard_option(&mut editor, "unnamed,unnamedplus");
        let mut selections = selections_set(&keys(&mut editor, "yl"));
        selections.sort_by_key(|s| *s == ClipboardSelection::Primary);
        assert_eq!(
            selections,
            [ClipboardSelection::Clipboard, ClipboardSelection::Primary]
        );
        assert_eq!(
            selections_set(&keys(&mut editor, "x")),
            [ClipboardSelection::Clipboard]
        );
    }
}

/// `+{command}` arguments (`:help -+`).
mod startup_commands {
    use super::*;

    fn opened(name: &str) -> (Editor, BufferId) {
        let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
        let path = EnvPath::new(name).expect("absolute path");
        let effects = editor.open(vec![Location::local(path)]);
        let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
            panic!("opening a file asks to load it");
        };
        classify(&mut editor, buffer);
        (editor, buffer)
    }

    fn load(editor: &mut Editor, buffer: BufferId, text: &str) {
        let file = LoadedFile {
            text: Text::from(text),
            metadata: FileMetadata {
                end_of_line: true,
                ..FileMetadata::default()
            },
            bytes: u64::try_from(text.len()).unwrap_or(0),
        };
        let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(file),
        }));
    }

    #[test]
    fn commands_wait_for_the_first_file_to_be_read() {
        let (mut editor, buffer) = opened("/s/a.txt");
        let _ = editor.run_startup_commands(vec!["3".into()]);
        assert_eq!(cursor(&editor), (0, 0));
        load(&mut editor, buffer, "one\ntwo\n  three\nfour");
        assert_eq!(cursor(&editor), (2, 2));
    }

    #[test]
    fn a_pattern_argument_goes_to_the_first_matching_line_and_sets_the_last_search() {
        let (mut editor, buffer) = opened("/s/a.txt");
        let _ = editor.run_startup_commands(vec!["/t.o".into()]);
        load(&mut editor, buffer, "one\nx\ntwo\ntoo");
        assert_eq!(cursor(&editor), (2, 0));
        let _ = keys(&mut editor, "n");
        assert_eq!(cursor(&editor), (3, 0));
    }

    #[test]
    fn commands_run_after_a_new_file_and_at_once_without_one() {
        let (mut editor, buffer) = opened("/s/new.txt");
        let _ = editor.run_startup_commands(vec!["set ts=3".into()]);
        let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Err(LoadFailure {
                kind: LoadFailureKind::NotFound,
                detail: String::new(),
            }),
        }));
        let ts = editor
            .options()
            .number(OptionId::TabStop, editor.option_context());
        assert_eq!(ts, 3);

        let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
        let _ = editor.run_startup_commands(vec!["set ts=5".into()]);
        let ts = editor
            .options()
            .number(OptionId::TabStop, editor.option_context());
        assert_eq!(ts, 5);
    }

    #[test]
    fn a_failing_command_ends_the_list() {
        let (mut editor, buffer) = opened("/s/a.txt");
        let _ = editor.run_startup_commands(vec!["$".into(), "/none".into(), "1".into()]);
        load(&mut editor, buffer, "a\nb\nc");
        assert_eq!(cursor(&editor), (2, 0));
        let message = editor.message().map(|m| m.text().to_string());
        assert_eq!(message.as_deref(), Some("E486: Pattern not found: none"));
    }
}
