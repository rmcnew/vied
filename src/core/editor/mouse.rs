//! The mouse (design §8.5, plan M3.6, `:help mouse-using`): with 'mouse' on for the mode, a
//! click places the cursor or makes a window current, a drag selects text or moves a status
//! line or a separator, and the wheel scrolls the window under the pointer.
//!
//! [`Editor::mouse_target`] finds what is at a cell of the screen from the same window areas
//! and gutters the renderer draws, and a row and column of a window's text are turned into a
//! position by laying the line out as the screen does ([`cell_hit`]).

use crate::core::edit::{Count, Mode, Scroll, VisualKind};
use crate::core::event::{MouseAction, MouseButton, MouseInput};
use crate::core::layout::{Direction, Window, WindowId};
use crate::core::options::OptionId;
use crate::core::text::{ByteCol, LineIdx, Position, cell_hit, display_col_of, wrapped_rows};

use super::Editor;
use super::visual::VisualState;

/// The lines one turn of the wheel scrolls, as Vim's default 'mousescroll' has it.
const WHEEL_LINES: usize = 3;
/// The columns a sideways push of the wheel scrolls.
const WHEEL_COLUMNS: usize = 6;

/// What is at a cell of the screen, for the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseTarget {
    /// The text of a window, or its gutter: the row and column within the text, the column
    /// counted from the text's first column (0 in the gutter).
    Text {
        /// The window.
        window: WindowId,
        /// The row, from the window's first.
        row: usize,
        /// The column, from the first column of the text.
        col: usize,
    },
    /// A window's status line.
    StatusLine {
        /// The window above it.
        window: WindowId,
    },
    /// The separator column at the right of a window.
    Separator {
        /// The window left of it.
        window: WindowId,
    },
    /// The tab line.
    TabLine,
    /// The command line, or nothing.
    Nothing,
}

/// What a drag that started with a press of the left button moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MouseDrag {
    /// It selects text of `window` from `anchor`.
    Text { window: WindowId, anchor: Position },
    /// It moves the status line of `window`.
    StatusLine(WindowId),
    /// It moves the separator right of `window`.
    Separator(WindowId),
}

impl Editor {
    /// Finds what is at `column` and `row` of the screen.
    #[must_use]
    pub fn mouse_target(&self, column: u16, row: u16) -> MouseTarget {
        let (x, y) = (usize::from(column), usize::from(row));
        if self.shows_tab_line() && y == 0 {
            return MouseTarget::TabLine;
        }
        for shown in self.screen_windows() {
            let area = shown.area;
            let window = area.window;
            if (area.x..area.x + area.width).contains(&x) {
                if (area.y..area.y + area.height).contains(&y) {
                    let gutter = self.gutter(shown.window).width();
                    return MouseTarget::Text {
                        window,
                        row: y - area.y,
                        col: (x - area.x).saturating_sub(gutter),
                    };
                }
                if area.status_line && y == area.y + area.height {
                    return MouseTarget::StatusLine { window };
                }
            }
            let rows = area.height + usize::from(area.status_line);
            if area.separator && x == area.x + area.width && (area.y..area.y + rows).contains(&y) {
                return MouseTarget::Separator { window };
            }
        }
        MouseTarget::Nothing
    }

    /// Handles a mouse event, when 'mouse' is on for the mode and nothing waits for keys or
    /// covers the windows (the picker).
    pub(super) fn handle_mouse(&mut self, input: MouseInput) {
        // `mouse_active` is false where the mouse does nothing: Command-line mode, prompts,
        // the picker, and output that waits for a key.
        if !self.mouse_active()
            || self.holds_input()
            || self.waits_for_mapping()
            || !self.parser.pending_keys().is_empty()
        {
            return;
        }
        let target = self.mouse_target(input.column, input.row);
        match input.action {
            MouseAction::ScrollUp | MouseAction::ScrollDown => {
                let scroll = if input.action == MouseAction::ScrollUp {
                    Scroll::LinesUp
                } else {
                    Scroll::LinesDown
                };
                self.wheel(target, scroll, WHEEL_LINES);
            }
            MouseAction::ScrollLeft | MouseAction::ScrollRight => {
                let scroll = if input.action == MouseAction::ScrollLeft {
                    Scroll::ColumnsLeft
                } else {
                    Scroll::ColumnsRight
                };
                self.wheel(target, scroll, WHEEL_COLUMNS);
            }
            // With Shift the terminal keeps the mouse for its own selection; should it report
            // the event anyway, it is left alone.
            _ if input.modifiers.shift => {}
            MouseAction::Press(MouseButton::Left) => self.mouse_press(target),
            MouseAction::Drag(MouseButton::Left) => self.mouse_drag(input),
            MouseAction::Release(MouseButton::Left) => self.mouse_drag = None,
            MouseAction::Press(_) | MouseAction::Drag(_) | MouseAction::Release(_) => {}
        }
    }

    /// Scrolls the window under the pointer, whichever window is current.
    fn wheel(&mut self, target: MouseTarget, scroll: Scroll, amount: usize) {
        let window = match target {
            MouseTarget::Text { window, .. } | MouseTarget::StatusLine { window } => window,
            _ => return,
        };
        let count = Count::new(amount);
        let _ = self.with_window(window, |editor| {
            let _ = editor.scroll(scroll, count);
        });
        self.redraw = true;
    }

    /// A press of the left button: places the cursor where it is, making its window current,
    /// or starts moving a status line or a separator.
    fn mouse_press(&mut self, target: MouseTarget) {
        self.mouse_drag = None;
        match target {
            MouseTarget::Text { window, row, col } => {
                if self.visual.is_some() {
                    self.exit_visual();
                }
                if window != self.tab.current {
                    // Insert mode, and a command typed with `<C-o>` in it, end there.
                    if self.insert.is_some() {
                        self.leave_insert(true);
                    }
                    let _ = self.enter_window(window);
                }
                let Some(position) = self.mouse_position(row, col) else {
                    return;
                };
                self.mouse_place_cursor(position);
                self.mouse_drag = Some(MouseDrag::Text {
                    window,
                    anchor: self.window.cursor(),
                });
            }
            MouseTarget::StatusLine { window } => {
                if window != self.tab.current {
                    // Insert mode, and a command typed with `<C-o>` in it, end there.
                    if self.insert.is_some() {
                        self.leave_insert(true);
                    }
                    if self.visual.is_some() {
                        self.exit_visual();
                    }
                    let _ = self.enter_window(window);
                }
                self.mouse_drag = Some(MouseDrag::StatusLine(window));
            }
            MouseTarget::Separator { window } => {
                self.mouse_drag = Some(MouseDrag::Separator(window));
            }
            MouseTarget::TabLine | MouseTarget::Nothing => {}
        }
        self.redraw = true;
    }

    /// The mouse moved with the left button down.
    fn mouse_drag(&mut self, input: MouseInput) {
        let Some(drag) = self.mouse_drag else {
            return;
        };
        let (x, y) = (usize::from(input.column), usize::from(input.row));
        let Some(area) = self
            .screen_windows()
            .into_iter()
            .find(|shown| shown.area.window == drag_window(drag))
            .map(|shown| shown.area)
        else {
            return;
        };
        match drag {
            MouseDrag::Text { window, anchor } => {
                if window != self.tab.current {
                    return;
                }
                // Outside the window, the nearest row and column of its text.
                let gutter = self.gutter(&self.window).width();
                let row = y.clamp(area.y, area.y + area.height.saturating_sub(1)) - area.y;
                let col = x
                    .clamp(area.x, area.x + area.width.saturating_sub(1))
                    .saturating_sub(area.x + gutter);
                let Some(position) = self.mouse_position(row, col) else {
                    return;
                };
                if self.visual.is_none() {
                    // Insert mode, and a command typed with `<C-o>` in it, end there.
                    if self.insert.is_some() {
                        self.leave_insert(true);
                    }
                    self.visual = Some(VisualState {
                        anchor,
                        kind: VisualKind::Char,
                    });
                    self.mode = Mode::Visual(VisualKind::Char);
                }
                self.mouse_place_cursor(position);
            }
            MouseDrag::StatusLine(window) => {
                // The status line goes to the pointer's row: the text above it is that high.
                let height = y.saturating_sub(area.y).max(1);
                let status = self.status_lines();
                let _ = self
                    .tab
                    .layout
                    .set_size(window, Direction::Column, height, status);
                self.layout();
            }
            MouseDrag::Separator(window) => {
                let width = x.saturating_sub(area.x).max(1);
                let status = self.status_lines();
                let _ = self
                    .tab
                    .layout
                    .set_size(window, Direction::Row, width, status);
                self.layout();
            }
        }
        self.redraw = true;
    }

    /// The position shown at `row` and `col` of the current window's text, and whether it is
    /// past the end of the line. Below the last line, the last line's last row counts.
    fn mouse_position(&self, row: usize, col: usize) -> Option<(Position, bool)> {
        let window: &Window = &self.window;
        let text = self.text()?;
        let context = self.window_option_context(window);
        let tabstop = self.tabstop();
        let wrap = self.options.flag(OptionId::Wrap, context);
        let width = window.width().max(1);
        let mut line = window.top_line().get();
        let mut row = row;
        loop {
            let slice = text.line(LineIdx::new(line))?;
            let rows = if wrap {
                wrapped_rows(slice, tabstop, width, row.saturating_add(1))
            } else {
                1
            };
            let last = line >= text.last_line().get();
            if row < rows || last {
                let row = row.min(rows.saturating_sub(1));
                let hit = if wrap {
                    cell_hit(slice, tabstop, Some(width), row, col)
                } else {
                    let left = window.left_col().get();
                    cell_hit(slice, tabstop, None, 0, left.saturating_add(col))
                };
                // Past the end of the line's last row is past its end; past a row that the
                // line goes on after is on that row's last character.
                let line_rows = if wrap {
                    wrapped_rows(slice, tabstop, width, usize::MAX)
                } else {
                    1
                };
                let past_end = hit.past_end && row + 1 >= line_rows;
                return Some((Position::new(LineIdx::new(line), hit.col), past_end));
            }
            row -= rows;
            line += 1;
        }
    }

    /// Puts the cursor where the mouse points: past the end of the line only in Insert mode,
    /// where it starts a new insert as a cursor key does.
    fn mouse_place_cursor(&mut self, (position, past_end): (Position, bool)) {
        let tabstop = self.tabstop();
        let Some(text) = self.text() else {
            return;
        };
        let len = text.line_len(position.line).unwrap_or(0);
        let mut position = position;
        if self.mode.is_insert() && past_end {
            position.col = ByteCol::new(len);
        }
        let curswant = text
            .line(position.line)
            .map(|line| display_col_of(line, position.col, tabstop))
            .unwrap_or_default();
        if self.mode.is_insert() {
            self.insert_moved_to(position, curswant);
        } else {
            self.window.set_cursor(position, curswant);
            self.clamp_cursor();
        }
        self.scroll_to_cursor();
    }
}

/// The window a drag belongs to.
fn drag_window(drag: MouseDrag) -> WindowId {
    match drag {
        MouseDrag::Text { window, .. }
        | MouseDrag::StatusLine(window)
        | MouseDrag::Separator(window) => window,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::editor::tests::{editor_with, keys};
    use crate::core::event::{Event, TerminalEvent};
    use crate::core::keymap::Modifiers;

    fn mouse(editor: &mut Editor, action: MouseAction, column: u16, row: u16) {
        let input = MouseInput {
            action,
            column,
            row,
            modifiers: Modifiers::default(),
        };
        let _ = editor.handle(Event::Terminal(TerminalEvent::Mouse(input)));
    }

    fn click(editor: &mut Editor, column: u16, row: u16) {
        mouse(editor, MouseAction::Press(MouseButton::Left), column, row);
        mouse(editor, MouseAction::Release(MouseButton::Left), column, row);
    }

    fn cursor(editor: &Editor) -> (usize, usize) {
        let c = editor.window().cursor();
        (c.line.get(), c.col.get())
    }

    fn numbered(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}\n")).collect()
    }

    #[test]
    fn targets_follow_the_layout_of_windows_status_lines_and_separators() {
        let (mut editor, _) = editor_with(&numbered(30), 40, 12);
        // One window: rows 0 to 9 of text, its status line at 10, the command line at 11.
        let first = editor.window_id();
        assert_eq!(
            editor.mouse_target(5, 2),
            MouseTarget::Text {
                window: first,
                row: 2,
                col: 5
            }
        );
        assert_eq!(
            editor.mouse_target(5, 10),
            MouseTarget::StatusLine { window: first }
        );
        assert_eq!(editor.mouse_target(5, 11), MouseTarget::Nothing);
        // A vertical split: the new window at the left, 20 columns, then the separator.
        keys(&mut editor, ":vsplit<CR>");
        let left = editor.window_id();
        assert_eq!(
            editor.mouse_target(3, 0),
            MouseTarget::Text {
                window: left,
                row: 0,
                col: 3
            }
        );
        assert_eq!(
            editor.mouse_target(20, 4),
            MouseTarget::Separator { window: left }
        );
        assert_eq!(
            editor.mouse_target(20, 10),
            MouseTarget::Separator { window: left }
        );
        assert_eq!(
            editor.mouse_target(21, 4),
            MouseTarget::Text {
                window: first,
                row: 4,
                col: 0
            }
        );
        // The gutter belongs to the text, at its column 0; a tab line pushes everything down.
        keys(&mut editor, ":set nu<CR>:tabnew<CR>:tabprevious<CR>");
        assert_eq!(editor.mouse_target(3, 0), MouseTarget::TabLine);
        assert_eq!(
            editor.mouse_target(2, 1),
            MouseTarget::Text {
                window: left,
                row: 0,
                col: 0
            }
        );
        assert_eq!(
            editor.mouse_target(6, 1),
            MouseTarget::Text {
                window: left,
                row: 0,
                col: 2
            }
        );
    }

    #[test]
    fn a_click_places_the_cursor_on_the_character_shown_there() {
        let (mut editor, _) = editor_with("abcdefghij\n\tx\nwide \u{4e00}\u{4e01}", 4, 12);
        // "abcdefghij" wraps into rows of four: its third row starts with `i`.
        click(&mut editor, 0, 2);
        assert_eq!(cursor(&editor), (0, 8));
        // Past the end of a line, its last character.
        click(&mut editor, 3, 2);
        assert_eq!(cursor(&editor), (0, 9));
        // On any column of a tab, the tab.
        click(&mut editor, 2, 3);
        assert_eq!(cursor(&editor), (1, 0));
        click(&mut editor, 0, 5);
        assert_eq!(cursor(&editor), (1, 1));
        // A wide character that does not fit at the end of a row starts the next one.
        click(&mut editor, 1, 7);
        assert_eq!(cursor(&editor), (2, 5));
        // Below the last line, the last line.
        click(&mut editor, 0, 9);
        assert_eq!(cursor(&editor).0, 2);
    }

    #[test]
    fn in_insert_mode_a_click_may_go_past_the_end_and_starts_a_new_insert() {
        let (mut editor, _) = editor_with("one\ntwo", 40, 10);
        keys(&mut editor, "ia");
        click(&mut editor, 30, 1);
        assert_eq!(editor.mode(), Mode::Insert);
        assert_eq!(cursor(&editor), (1, 3));
        keys(&mut editor, "b<Esc>");
        assert_eq!(
            editor
                .current_buffer()
                .map(|b| b.text().contents())
                .as_deref(),
            Some("aone\ntwob")
        );
        // `u` undoes only what was typed after the click.
        keys(&mut editor, "u");
        assert_eq!(
            editor
                .current_buffer()
                .map(|b| b.text().contents())
                .as_deref(),
            Some("aone\ntwo")
        );
    }

    #[test]
    fn a_click_in_another_window_ends_a_command_typed_with_ctrl_o() {
        // Regression (M3 review H-1): Insert mode went on in the window clicked, even in a
        // help window, which cannot be changed.
        let (mut editor, _) = editor_with(&numbered(30), 40, 20);
        keys(&mut editor, ":help<CR><C-w>j");
        assert!(!editor.in_help_buffer());
        keys(&mut editor, "Ax<C-o>");
        assert_eq!(editor.mode(), Mode::InsertNormal);
        let help = editor
            .screen_windows()
            .iter()
            .find(|w| w.area.window != editor.window_id())
            .map(|w| w.area.y)
            .expect("the help window");
        click(&mut editor, 2, u16::try_from(help + 1).expect("row"));
        assert!(editor.in_help_buffer());
        assert_eq!(editor.mode(), Mode::Normal);
        assert!(
            editor.insert.is_none(),
            "the session ended where it was typed"
        );
        keys(&mut editor, "j");
        assert_eq!(editor.mode(), Mode::Normal, "no Insert mode in help");
        keys(&mut editor, "<C-w>j");
        assert_eq!(
            editor
                .text()
                .map(|t| t.line(LineIdx::new(0)).map(|l| l.to_string())),
            Some(Some("line 1x".to_string()))
        );
    }

    #[test]
    fn dragging_after_ctrl_o_ends_insert_mode_before_selecting() {
        // Regression (M3 review H-1): the Insert session was left behind under Visual mode.
        let (mut editor, _) = editor_with("hello world\nsecond", 40, 10);
        keys(&mut editor, "ia<C-o>");
        mouse(&mut editor, MouseAction::Press(MouseButton::Left), 2, 0);
        mouse(&mut editor, MouseAction::Drag(MouseButton::Left), 4, 1);
        mouse(&mut editor, MouseAction::Release(MouseButton::Left), 4, 1);
        assert_eq!(editor.mode(), Mode::Visual(VisualKind::Char));
        assert!(editor.insert.is_none());
        keys(&mut editor, "<Esc>");
        assert_eq!(editor.mode(), Mode::Normal);
    }

    #[test]
    fn a_click_in_another_window_makes_it_current() {
        let (mut editor, _) = editor_with(&numbered(30), 40, 12);
        keys(&mut editor, ":split<CR>");
        let top = editor.window_id();
        let bottom_row = editor
            .screen_windows()
            .iter()
            .find(|w| w.area.window != top)
            .map(|w| w.area.y)
            .expect("a second window");
        click(&mut editor, 2, u16::try_from(bottom_row + 1).expect("row"));
        assert_ne!(editor.window_id(), top);
        assert_eq!(cursor(&editor), (1, 2));
    }

    #[test]
    fn dragging_selects_text_and_a_click_ends_the_selection() {
        let (mut editor, _) = editor_with("hello world\nsecond", 40, 10);
        mouse(&mut editor, MouseAction::Press(MouseButton::Left), 2, 0);
        mouse(&mut editor, MouseAction::Drag(MouseButton::Left), 4, 1);
        mouse(&mut editor, MouseAction::Release(MouseButton::Left), 4, 1);
        assert_eq!(editor.mode(), Mode::Visual(VisualKind::Char));
        let selection = editor.selection().expect("a selection");
        assert_eq!(
            (selection.start.col.get(), selection.end.line.get()),
            (2, 1)
        );
        assert_eq!(selection.end.col.get(), 4);
        keys(&mut editor, "d");
        assert_eq!(
            editor
                .current_buffer()
                .map(|b| b.text().contents())
                .as_deref(),
            Some("hed")
        );
        mouse(&mut editor, MouseAction::Press(MouseButton::Left), 0, 0);
        mouse(&mut editor, MouseAction::Drag(MouseButton::Left), 2, 0);
        click(&mut editor, 1, 0);
        assert_eq!(editor.mode(), Mode::Normal);
    }

    #[test]
    fn dragging_a_status_line_or_a_separator_resizes_windows() {
        let (mut editor, _) = editor_with(&numbered(30), 40, 12);
        keys(&mut editor, ":split<CR>");
        let top = editor.window_id();
        let height = |editor: &Editor| editor.window_by_id(top).map(Window::height);
        let status = u16::try_from(height(&editor).unwrap_or(0)).expect("row");
        mouse(
            &mut editor,
            MouseAction::Press(MouseButton::Left),
            5,
            status,
        );
        mouse(&mut editor, MouseAction::Drag(MouseButton::Left), 5, 2);
        mouse(&mut editor, MouseAction::Release(MouseButton::Left), 5, 2);
        assert_eq!(height(&editor), Some(2));
        keys(&mut editor, ":only<CR>:vsplit<CR>");
        let left = editor.window_id();
        mouse(&mut editor, MouseAction::Press(MouseButton::Left), 20, 3);
        mouse(&mut editor, MouseAction::Drag(MouseButton::Left), 12, 3);
        assert_eq!(editor.window_by_id(left).map(Window::width), Some(12));
    }

    #[test]
    fn the_wheel_scrolls_the_window_under_the_pointer() {
        let (mut editor, _) = editor_with(&numbered(50), 40, 12);
        keys(&mut editor, ":vsplit<CR>");
        let left = editor.window_id();
        mouse(&mut editor, MouseAction::ScrollDown, 30, 2);
        let right = editor
            .screen_windows()
            .iter()
            .find(|w| w.area.window != left)
            .map(|w| w.area.window)
            .expect("right");
        assert_eq!(editor.window_id(), left);
        assert_eq!(
            editor.window_by_id(right).map(|w| w.top_line().get()),
            Some(3)
        );
        assert_eq!(editor.window().top_line().get(), 0);
        mouse(&mut editor, MouseAction::ScrollDown, 3, 2);
        mouse(&mut editor, MouseAction::ScrollUp, 3, 2);
        mouse(&mut editor, MouseAction::ScrollDown, 3, 2);
        assert_eq!(editor.window().top_line().get(), 3);
    }

    #[test]
    fn the_terminal_keeps_the_mouse_wherever_the_editor_would_drop_its_events() {
        // Regression (M3 review M-4): with 'mouse' set, the mouse was captured at a prompt, in
        // the picker, in Command-line mode, and in output waiting for a key, where every event
        // is dropped, so that the terminal could not select text there.
        let (mut editor, _) = editor_with("one\ntwo\nthree\n", 40, 10);
        keys(&mut editor, ":set mouse=a<CR>");
        assert!(editor.mouse_active());
        keys(&mut editor, ":");
        assert!(!editor.mouse_active(), "Command-line mode");
        keys(&mut editor, "<Esc>:3,1d<CR>");
        assert!(editor.prompt().is_some());
        assert!(!editor.mouse_active(), "a prompt");
        keys(&mut editor, "<Esc>:%s/o/0/c<CR>");
        assert!(editor.confirm.is_some());
        assert!(!editor.mouse_active(), "a confirmation");
        keys(&mut editor, "q:Pick buffers<CR>");
        assert!(editor.picker.is_some());
        assert!(!editor.mouse_active(), "the picker");
        keys(&mut editor, "<Esc>:set all<CR>");
        assert!(editor.output().is_some());
        assert!(!editor.mouse_active(), "output waiting for a key");
        // A click there changes nothing, and once it is gone the mouse is used again.
        click(&mut editor, 2, 1);
        assert!(editor.output().is_some());
        keys(&mut editor, "q");
        assert!(editor.output().is_none());
        assert!(editor.mouse_active());
        click(&mut editor, 2, 1);
        assert_eq!(cursor(&editor), (1, 2));
    }

    #[test]
    fn the_mouse_does_nothing_where_mouse_leaves_it_to_the_terminal() {
        let (mut editor, _) = editor_with("one two", 40, 10);
        keys(&mut editor, ":set mouse=<CR>");
        click(&mut editor, 4, 0);
        assert_eq!(cursor(&editor), (0, 0));
        keys(&mut editor, ":set mouse=i<CR>");
        click(&mut editor, 4, 0);
        assert_eq!(cursor(&editor), (0, 0));
        keys(&mut editor, "i");
        click(&mut editor, 4, 0);
        assert_eq!(cursor(&editor), (0, 4));
        // With Shift, the terminal selects.
        keys(&mut editor, "<Esc>:set mouse=a<CR>");
        let input = MouseInput {
            action: MouseAction::Press(MouseButton::Left),
            column: 6,
            row: 0,
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        };
        let _ = editor.handle(Event::Terminal(TerminalEvent::Mouse(input)));
        assert_eq!(cursor(&editor), (0, 3));
    }
}
