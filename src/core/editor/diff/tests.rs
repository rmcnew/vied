//! Diff mode in the editor (`:help diff`): joining and leaving, the comparison, `]c` and `[c`,
//! `do`, `dp`, `:diffget`, `:diffput`, collapsed regions, and 'scrollbind' and 'cursorbind'.

use std::sync::Arc;

use super::super::Editor;
use super::super::tests::{classify, files_config, keys, message_text};
use crate::core::buffer::{BufferId, FileMetadata};
use crate::core::clock::ManualClock;
use crate::core::diff::{self, LineStatus};
use crate::core::editor::EditorConfig;
use crate::core::event::{Effect, Event, LoadedFile, ServiceMessage};
use crate::core::location::{EnvPath, Location};
use crate::core::options::{OptionId, OptionValue};
use crate::core::text::Text;

/// Carries out the effects that diff mode needs: reads files, each holding the text `texts`
/// gives for its name, and runs comparisons as the diff worker would.
fn settle(editor: &mut Editor, effects: Vec<Effect>, texts: &[(&str, &str)]) {
    let mut pending = effects;
    while !pending.is_empty() {
        let mut next = Vec::new();
        for effect in pending {
            match effect {
                Effect::LoadFile {
                    buffer, location, ..
                } => {
                    let name = String::from_utf8_lossy(location.path.as_bytes()).into_owned();
                    let file = texts
                        .iter()
                        .find(|(n, _)| name.ends_with(n))
                        .map_or("", |(_, t)| *t);
                    // The final line break is kept as 'endofline', not in the text.
                    let text = file.strip_suffix('\n').unwrap_or(file);
                    classify(editor, buffer);
                    next.extend(editor.handle(Event::Service(ServiceMessage::FileLoaded {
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
                Effect::Diff(job) => {
                    let done = diff::run_job(&job);
                    next.extend(
                        editor.handle(Event::Service(ServiceMessage::DiffDone(Box::new(done)))),
                    );
                }
                _ => {}
            }
        }
        pending = next;
    }
}

/// Types `notation` and carries out what it leads to.
fn run(editor: &mut Editor, notation: &str, texts: &[(&str, &str)]) {
    let effects = keys(editor, notation);
    settle(editor, effects, texts);
}

fn config() -> EditorConfig {
    EditorConfig {
        width: 80,
        height: 24,
        ..files_config()
    }
}

/// An editor comparing `/test/a.txt` (current, on the left) and `/test/b.txt`.
fn diff_editor(a: &str, b: &str) -> Editor {
    diff_editor_with(config(), a, b)
}

fn diff_editor_with(config: EditorConfig, a: &str, b: &str) -> Editor {
    let mut editor = Editor::new(config, Arc::new(ManualClock::default()));
    let path = EnvPath::new("/test/a.txt").expect("absolute path");
    let texts = [("/test/a.txt", a), ("/test/b.txt", b)];
    let effects = editor.open(vec![Location::local(path)]);
    settle(&mut editor, effects, &texts);
    run(&mut editor, ":vert diffsplit b.txt<CR>", &texts);
    run(&mut editor, "<C-w>p", &texts);
    editor
}

fn buffer_text(editor: &Editor, buffer: BufferId) -> String {
    editor
        .buffer(buffer)
        .map(|b| format!("{}\n", b.text().contents()))
        .unwrap_or_default()
}

fn current_text(editor: &Editor) -> String {
    buffer_text(editor, editor.window().buffer())
}

/// The buffer of the other window.
fn other_buffer(editor: &Editor) -> BufferId {
    let current = editor.window_id();
    editor
        .window_ids()
        .into_iter()
        .filter(|&id| id != current)
        .find_map(|id| editor.window_by_id(id).map(|w| w.buffer()))
        .expect("a second window")
}

fn cursor_line(editor: &Editor) -> usize {
    editor.window().cursor().line.get() + 1
}

fn flag(editor: &Editor, id: OptionId) -> bool {
    editor
        .options()
        .flag(id, editor.window_option_context(editor.window()))
}

#[test]
fn diffsplit_puts_both_windows_in_diff_mode_and_compares_them() {
    let editor = diff_editor("a\nb\nc\n", "a\nB\nc\nd\n");
    assert_eq!(editor.window_ids().len(), 2);
    assert!(flag(&editor, OptionId::Diff));
    assert!(flag(&editor, OptionId::ScrollBind));
    assert!(flag(&editor, OptionId::CursorBind));
    assert!(!flag(&editor, OptionId::Wrap), "diff mode sets 'nowrap'");
    let view = editor.diff_view(editor.window()).expect("a comparison");
    assert_eq!(view.status(0), LineStatus::Same);
    let changed = std::slice::from_ref(&(0..1));
    assert!(matches!(view.status(1), LineStatus::Changed(ranges) if ranges == changed));
    // b.txt has a line more: a filler line below the last line of a.txt.
    assert_eq!(view.filler_above(3), 1);
}

#[test]
fn bracket_c_moves_between_changes_and_fails_past_the_last() {
    let a = "1\n2\nx\n4\n5\n6\n7\n8\n9\ny\n11\n";
    let b = "1\n2\nX\n4\n5\n6\n7\n8\n9\nY\n11\n";
    let mut editor = diff_editor(a, b);
    run(&mut editor, "]c", &[]);
    assert_eq!(cursor_line(&editor), 3);
    run(&mut editor, "]c", &[]);
    assert_eq!(cursor_line(&editor), 10);
    run(&mut editor, "]c", &[]);
    assert_eq!(cursor_line(&editor), 10, "no change below");
    run(&mut editor, "gg2]c", &[]);
    assert_eq!(cursor_line(&editor), 10, "a count skips changes");
    run(&mut editor, "[c", &[]);
    assert_eq!(cursor_line(&editor), 3);
    // `]c` is a jump: `''` goes back.
    run(&mut editor, "''", &[]);
    assert_eq!(cursor_line(&editor), 10);
}

#[test]
fn do_and_dp_copy_a_change_between_the_buffers() {
    let mut editor = diff_editor("a\nb\nc\n", "a\nB\nc\n");
    let other = other_buffer(&editor);
    run(&mut editor, "jdo", &[]);
    assert_eq!(current_text(&editor), "a\nB\nc\n");
    run(&mut editor, "u", &[]);
    assert_eq!(current_text(&editor), "a\nb\nc\n");
    run(&mut editor, "dp", &[]);
    assert_eq!(buffer_text(&editor, other), "a\nb\nc\n");
    assert_eq!(current_text(&editor), "a\nb\nc\n");
}

#[test]
fn do_on_a_line_after_a_deletion_gets_the_deleted_lines() {
    // b.txt has two lines that a.txt lacks, above "c".
    let mut editor = diff_editor("a\nc\n", "a\nx\ny\nc\n");
    run(&mut editor, "jdo", &[]);
    assert_eq!(current_text(&editor), "a\nx\ny\nc\n");
    assert_eq!(cursor_line(&editor), 4, "the cursor stays on its line");
}

#[test]
fn dp_deletes_lines_the_other_buffer_has_extra() {
    let mut editor = diff_editor("a\nc\n", "a\nx\nc\n");
    let other = other_buffer(&editor);
    run(&mut editor, "jdp", &[]);
    assert_eq!(buffer_text(&editor, other), "a\nc\n");
}

#[test]
fn diffget_with_a_range_takes_only_those_lines_of_a_change() {
    let mut editor = diff_editor("1\n2\n3\n4\n", "1\nA\nB\nC\n");
    run(&mut editor, ":2,3diffget<CR>", &[]);
    assert_eq!(current_text(&editor), "1\nA\nB\n4\n");
}

#[test]
fn diffput_with_a_range_puts_only_those_lines_of_a_change() {
    let mut editor = diff_editor("1\nA\nB\nC\n", "1\n2\n3\n4\n");
    let other = other_buffer(&editor);
    run(&mut editor, ":3diffput<CR>", &[]);
    assert_eq!(buffer_text(&editor, other), "1\n2\nB\n4\n");
}

#[test]
fn diffget_needs_diff_mode_and_another_buffer() {
    let mut editor = diff_editor("a\n", "b\n");
    run(&mut editor, ":diffoff<CR>", &[]);
    run(&mut editor, ":diffget<CR>", &[]);
    assert_eq!(
        message_text(&editor),
        "E99: Current buffer is not in diff mode"
    );
    run(&mut editor, ":diffthis<CR>", &[]);
    run(&mut editor, "<C-w>p:diffoff<CR><C-w>p", &[]);
    run(&mut editor, ":diffget<CR>", &[]);
    assert_eq!(message_text(&editor), "E100: No other buffer in diff mode");
}

#[test]
fn diffget_names_the_buffer_by_number_or_name() {
    let mut editor = diff_editor("a\n", "b\n");
    run(&mut editor, ":diffget 9<CR>", &[]);
    assert_eq!(message_text(&editor), "E102: Can't find buffer \"9\"");
    run(&mut editor, ":diffget b.txt<CR>", &[]);
    assert_eq!(current_text(&editor), "b\n");
}

#[test]
fn diffoff_restores_the_options_diff_mode_changed() {
    let mut editor = diff_editor("a\n", "b\n");
    run(&mut editor, ":diffoff!<CR>", &[]);
    assert!(!flag(&editor, OptionId::Diff));
    assert!(!flag(&editor, OptionId::ScrollBind));
    assert!(flag(&editor, OptionId::Wrap));
    assert!(editor.diff_view(editor.window()).is_none());
    run(&mut editor, "<C-w>p", &[]);
    assert!(
        !flag(&editor, OptionId::Diff),
        "`!` ends diff mode in every window"
    );
}

#[test]
fn closing_one_of_two_diff_windows_ends_diff_mode_with_closeoff() {
    let mut editor = diff_editor("a\n", "b\n");
    run(&mut editor, ":close<CR>", &[]);
    assert!(!flag(&editor, OptionId::Diff));
}

/// Review M6 H-3: with 'closeoff', closing one of two diff windows takes the hidden buffer
/// out of the diff too (Vim's `:diffoff!`), so that a new `:diffsplit` compares two buffers,
/// not three.
#[test]
fn closeoff_takes_the_closed_windows_buffer_out_of_the_diff() {
    let mut editor = diff_editor("a\n", "b\n");
    let a = editor.window().buffer();
    let b = other_buffer(&editor);
    run(&mut editor, "<C-w>p:close<CR>", &[]);
    assert_eq!(editor.window().buffer(), a);
    assert!(!editor.in_diff(a));
    assert!(!editor.in_diff(b), "the hidden buffer left the diff");
    let texts = [("c.txt", "c\n")];
    run(&mut editor, ":vert diffsplit c.txt<CR><C-w>p", &texts);
    assert!(!editor.in_diff(b));
    run(&mut editor, "do", &texts);
    assert_eq!(current_text(&editor), "c\n");
}

#[test]
fn unchanged_lines_far_from_changes_are_collapsed() {
    let lines: Vec<String> = (1..=30).map(|n| n.to_string()).collect();
    let a = format!("{}\n", lines.join("\n"));
    let b = a.replace("\n15\n", "\nfifteen\n");
    let mut editor = diff_editor(&a, &b);
    let view = editor.diff_view(editor.window()).expect("a comparison");
    // Six lines of context around line 15: lines 1-8 and 22-30 are collapsed.
    assert_eq!(view.closed_region(0), Some(0..8));
    assert_eq!(view.closed_region(25), Some(21..30));
    assert_eq!(view.closed_region(10), None);
    // `j` steps over a collapsed region as one line.
    run(&mut editor, "gg", &[]);
    run(&mut editor, "j", &[]);
    assert_eq!(cursor_line(&editor), 9);
    run(&mut editor, "k", &[]);
    assert_eq!(cursor_line(&editor), 1);
    // `zR` expands them all, `zM` collapses them again.
    run(&mut editor, "zR", &[]);
    assert!(
        !editor
            .diff_view(editor.window())
            .expect("view")
            .has_closed()
    );
    run(&mut editor, "zMzo", &[]);
    let view = editor.diff_view(editor.window()).expect("view");
    assert_eq!(
        view.closed_region(0),
        None,
        "`zo` expands the region at the cursor"
    );
    assert_eq!(view.closed_region(25), Some(21..30));
}

/// Thirty lines, of which `b.txt` changes the fifteenth: lines 1-8 and 22-30 are collapsed.
fn thirty_lines() -> (String, String) {
    let lines: Vec<String> = (1..=30).map(|n| n.to_string()).collect();
    let a = format!("{}\n", lines.join("\n"));
    let b = a.replace("\n15\n", "\nfifteen\n");
    (a, b)
}

/// Review M6 M-4: fold commands use the regions of the text as it is, also before the
/// background comparison of an edit answers.
#[test]
fn fold_commands_use_the_regions_of_the_text_as_it_is() {
    let (a, b) = thirty_lines();
    let mut editor = diff_editor(&a, &b);
    // Lines 1-5 deleted, and the comparison not run again: a.txt's lines 17-25 are
    // collapsed now, where the old comparison had none.
    let _ = keys(&mut editor, "gg5dd20G");
    let _ = keys(&mut editor, "zc");
    assert_ne!(message_text(&editor), "E490: No fold found");
    let view = editor.diff_view(editor.window()).expect("a comparison");
    assert_eq!(view.closed_region(19), Some(16..25));
}

/// Review M6 M-4: `zM` and `zc` put the cursor on the summary line of the region it is in,
/// which stays closed, and keep it in the window.
#[test]
fn zm_and_zc_put_the_cursor_on_the_closed_region() {
    let (a, b) = thirty_lines();
    let mut editor = diff_editor(&a, &b);
    run(&mut editor, "zR4G", &[]);
    run(&mut editor, "zM", &[]);
    assert_eq!(cursor_line(&editor), 1);
    let view = editor.diff_view(editor.window()).expect("view");
    assert_eq!(view.closed_region(0), Some(0..8), "the region stays closed");
    run(&mut editor, "zRG", &[]);
    run(&mut editor, "zc", &[]);
    assert_eq!(cursor_line(&editor), 22);
    let window = editor.window();
    assert!(window.top_line().get() <= window.cursor().line.get());
}

/// Review M6 M-4: editing the first line of a collapsed region opens it, rather than
/// changing a line out of sight behind the summary.
#[test]
fn editing_a_collapsed_regions_first_line_opens_it() {
    let (a, b) = thirty_lines();
    let mut editor = diff_editor(&a, &b);
    run(&mut editor, "gg", &[]);
    let view = editor.diff_view(editor.window()).expect("view");
    assert_eq!(view.closed_region(0), Some(0..8));
    run(&mut editor, "i", &[]);
    let view = editor.diff_view(editor.window()).expect("view");
    assert_eq!(view.closed_region(0), None);
}

#[test]
fn zc_outside_a_region_reports_no_fold() {
    let mut editor = diff_editor("a\n", "b\n");
    run(&mut editor, "zc", &[]);
    assert_eq!(message_text(&editor), "E490: No fold found");
}

#[test]
fn the_cursor_and_the_view_of_the_other_window_follow() {
    let lines: Vec<String> = (1..=100).map(|n| n.to_string()).collect();
    let a = format!("{}\n", lines.join("\n"));
    // b.txt has three lines more near its top, and a change below.
    let b = a
        .replacen("2\n", "2\nx\ny\nz\n", 1)
        .replace("\n60\n", "\nsixty\n");
    let mut editor = diff_editor(&a, &b);
    run(&mut editor, "zR50G", &[]);
    let other = editor
        .window_ids()
        .into_iter()
        .find(|&id| id != editor.window_id())
        .expect("another window");
    let window = editor.window_by_id(other).expect("the other window");
    // Line 50 of a.txt is line 53 of b.txt.
    assert_eq!(window.cursor().line.get() + 1, 53);
    let top = editor.window().top_line().get();
    assert_eq!(window.top_line().get(), top + 3);
}

/// Review M6 H-4: on a line with more filler rows above it than the window has rows, the
/// filler rows give way, so that the cursor line shows (Vim's check_topfill()).
#[test]
fn the_cursor_line_shows_below_filler_taller_than_the_window() {
    let lines: Vec<String> = (1..=60).map(|n| n.to_string()).collect();
    let a = format!("{}\n", lines.join("\n"));
    let extra: Vec<String> = (1..=40).map(|n| format!("x{n}")).collect();
    let b = a.replacen("\n31\n", &format!("\n{}\n31\n", extra.join("\n")), 1);
    let mut editor = diff_editor(&a, &b);
    run(&mut editor, "gg31G", &[]);
    let window = editor.window();
    assert_eq!(window.top_line().get(), 30);
    assert!(window.top_fill() > 0, "some filler rows still show");
    assert!(
        window.top_fill() < window.height(),
        "{} filler rows in {} rows",
        window.top_fill(),
        window.height()
    );
}

/// Review M6 H-4: with 'cursorbind', the other window scrolls by the rows it shows, which a
/// collapsed region takes one of, not by the lines of its buffer.
#[test]
fn cursorbind_scrolls_the_other_window_by_its_rows() {
    let lines: Vec<String> = (1..=100).map(|n| n.to_string()).collect();
    let a = format!("{}\n", lines.join("\n"));
    let b = a.replace("\n80\n", "\neighty\n");
    let mut editor = diff_editor(&a, &b);
    run(&mut editor, "ggj", &[]);
    // Lines 1-73 are one row; line 74 is the second.
    assert_eq!(cursor_line(&editor), 74);
    assert_eq!(editor.window().top_line().get(), 0);
    let other = editor
        .window_ids()
        .into_iter()
        .find(|&id| id != editor.window_id())
        .expect("another window");
    let window = editor.window_by_id(other).expect("the other window");
    assert_eq!(window.cursor().line.get() + 1, 74);
    assert_eq!(
        window.top_line().get(),
        0,
        "the other window shows the same rows"
    );
}

#[test]
fn a_fifth_buffer_cannot_join() {
    let mut editor = diff_editor("a\n", "b\n");
    let texts = [("c.txt", "c\n"), ("d.txt", "d\n"), ("e.txt", "e\n")];
    run(&mut editor, ":vert diffsplit c.txt<CR>", &texts);
    run(&mut editor, ":vert diffsplit d.txt<CR>", &texts);
    run(&mut editor, ":vert diffsplit e.txt<CR>", &texts);
    assert_eq!(
        message_text(&editor),
        "E96: Cannot diff more than 4 buffers"
    );
}

#[test]
fn the_comparison_follows_changes_after_the_debounce() {
    let mut editor = diff_editor("a\nb\n", "a\nb\n");
    let effects = keys(&mut editor, "ccx<Esc>");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::SetTimer { id, .. } if *id == super::DIFF_TIMER)),
        "a change sets the debounce timer"
    );
    let effects = editor.handle(Event::Timer(super::DIFF_TIMER));
    settle(&mut editor, effects, &[]);
    let view = editor.diff_view(editor.window()).expect("a comparison");
    assert!(matches!(view.status(0), LineStatus::Changed(_)));
}

#[test]
fn diffopt_changes_the_comparison() {
    let config = config();
    let mut editor = diff_editor_with(config, "a b\n", "a  b\n");
    let view = editor.diff_view(editor.window()).expect("a comparison");
    assert!(matches!(view.status(0), LineStatus::Changed(_)));
    run(&mut editor, ":set diffopt+=iwhite<CR>", &[]);
    let effects = editor.handle(Event::Timer(super::DIFF_TIMER));
    settle(&mut editor, effects, &[]);
    let view = editor.diff_view(editor.window()).expect("a comparison");
    assert_eq!(view.status(0), LineStatus::Same);
    let _ = OptionValue::Bool(true);
}
