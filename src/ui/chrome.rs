//! What vied sets in the terminal besides the cells of the screen (design §8.5, G25): the
//! window title ('title'), the cursor's shape in each mode, mouse reporting ('mouse'), and the
//! keyboard protocol that tells `<C-i>` from `<Tab>`.
//!
//! [`Chrome`] remembers what it last told the terminal and writes only changes, as escape
//! sequences that the caller writes between frames, so that nothing else writes to the
//! terminal (AGENTS §8.4).

use std::sync::atomic::{AtomicBool, Ordering};

use crate::core::editor::{CursorShape, Editor};

/// Set while the keyboard flags are pushed, so that the panic hook pops them only then: a
/// pop with nothing pushed would reset flags that the program which started vied set.
static KEYBOARD_PUSHED: AtomicBool = AtomicBool::new(false);

/// Pushes the window title onto the terminal's title stack (xterm's `XTWINOPS` 22).
const PUSH_TITLE: &str = "\x1b[22;2t";
/// Pops it again, putting back the title the terminal had (`XTWINOPS` 23).
const POP_TITLE: &str = "\x1b[23;2t";
/// Mouse reporting: presses and releases (1000), motion while a button is down (1002), in
/// SGR encoding (1006), which has no limit on the column.
const MOUSE_ON: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1006h";
/// Turns mouse reporting off.
const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1002l\x1b[?1000l";
/// Pushes the kitty keyboard protocol's "disambiguate escape codes" flag, with which keys
/// such as `<C-i>` and `<Tab>` arrive as different sequences. Terminals without the protocol
/// ignore it.
const KEYBOARD_ON: &str = "\x1b[>1u";
/// Pops the flags pushed by [`KEYBOARD_ON`].
const KEYBOARD_OFF: &str = "\x1b[<1u";
/// Gives the cursor the terminal's default shape (`DECSCUSR` 0).
const DEFAULT_CURSOR: &str = "\x1b[0 q";

/// What vied has set in the terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chrome {
    /// The title written last; `None` when vied has set none.
    title: Option<String>,
    /// The terminal's own title was pushed onto its stack.
    title_pushed: bool,
    /// The cursor shape set last.
    shape: Option<CursorShape>,
    /// Whether mouse reporting is on, once set.
    mouse: Option<bool>,
    /// The keyboard flags were pushed.
    keyboard: bool,
}

impl Chrome {
    /// The sequences that bring the terminal in line with `editor`: empty when nothing
    /// changed.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    /// use vied::core::clock::ManualClock;
    /// use vied::core::editor::{Editor, EditorConfig};
    /// use vied::ui::chrome::Chrome;
    ///
    /// let editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
    /// let mut chrome = Chrome::default();
    /// assert!(chrome.update(&editor).contains("\x1b[2 q"));
    /// assert_eq!(chrome.update(&editor), "");
    /// ```
    #[must_use]
    pub fn update(&mut self, editor: &Editor) -> String {
        let mut out = String::new();
        if !self.keyboard {
            out.push_str(KEYBOARD_ON);
            self.keyboard = true;
            KEYBOARD_PUSHED.store(true, Ordering::SeqCst);
        }
        let shape = editor.cursor_shape();
        if self.shape != Some(shape) {
            out.push_str(match shape {
                CursorShape::Block => "\x1b[2 q",
                CursorShape::Bar => "\x1b[6 q",
                CursorShape::Underline => "\x1b[4 q",
            });
            self.shape = Some(shape);
        }
        let mouse = editor.mouse_active();
        if self.mouse != Some(mouse) {
            out.push_str(if mouse { MOUSE_ON } else { MOUSE_OFF });
            self.mouse = Some(mouse);
        }
        let title = editor.title().map(|title| clean_title(&title));
        if title != self.title {
            match &title {
                Some(text) => {
                    if !self.title_pushed {
                        out.push_str(PUSH_TITLE);
                        self.title_pushed = true;
                    }
                    out.push_str("\x1b]2;");
                    out.push_str(text);
                    out.push('\x07');
                }
                None => {
                    if self.title_pushed {
                        out.push_str(POP_TITLE);
                        self.title_pushed = false;
                    }
                }
            }
            self.title = title;
        }
        out
    }

    /// The sequences that give the terminal back as vied found it, before another program
    /// uses it or vied exits; the next [`Chrome::update`] sets everything again.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::ui::chrome::Chrome;
    ///
    /// // Nothing was set, so nothing is undone.
    /// assert_eq!(Chrome::default().release(), "");
    /// ```
    #[must_use]
    pub fn release(&mut self) -> String {
        let mut out = String::new();
        if self.mouse == Some(true) {
            out.push_str(MOUSE_OFF);
        }
        if self.shape.is_some() {
            out.push_str(DEFAULT_CURSOR);
        }
        if self.title_pushed {
            out.push_str(POP_TITLE);
        }
        if self.keyboard {
            out.push_str(KEYBOARD_OFF);
            KEYBOARD_PUSHED.store(false, Ordering::SeqCst);
        }
        *self = Chrome::default();
        out
    }
}

/// The sequences that undo what any [`Chrome`] may have set but the title, for the panic
/// hook, which has no `Chrome` at hand: mouse reporting off, the default cursor, and the
/// keyboard flags popped if they were pushed.
#[must_use]
pub fn emergency_release() -> String {
    let mut out = format!("{MOUSE_OFF}{DEFAULT_CURSOR}");
    if KEYBOARD_PUSHED.swap(false, Ordering::SeqCst) {
        out.push_str(KEYBOARD_OFF);
    }
    out
}

/// The title without control characters, which would end the sequence early and let a
/// file name send its own, or bidirectional and other format characters, which would let it
/// show a name other than its own (design G15, G25). The editor drops them too; the terminal
/// writer does not rely on it.
fn clean_title(title: &str) -> String {
    title
        .chars()
        .filter(|&c| !c.is_control() && !crate::core::text::is_unprintable(c))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::clock::ManualClock;
    use crate::core::editor::EditorConfig;
    use crate::core::event::{Event, TerminalEvent};
    use crate::core::keymap::{NotationContext, parse_keys};
    use std::sync::Arc;

    fn keys(editor: &mut Editor, notation: &str) {
        for key in parse_keys(notation, NotationContext::default()).expect("valid notation") {
            let _ = editor.handle(Event::Terminal(TerminalEvent::Key(key)));
        }
    }

    #[test]
    fn only_changes_are_written() {
        let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
        let mut chrome = Chrome::default();
        let first = chrome.update(&editor);
        assert_eq!(first, format!("{KEYBOARD_ON}\x1b[2 q{MOUSE_ON}"));
        keys(&mut editor, "i");
        assert_eq!(chrome.update(&editor), "\x1b[6 q");
        // Command-line mode is not in the default 'mouse': the terminal gets it back.
        keys(&mut editor, "<Esc>:");
        assert_eq!(chrome.update(&editor), format!("\x1b[2 q{MOUSE_OFF}"));
        keys(&mut editor, "<Esc>");
        assert_eq!(chrome.update(&editor), MOUSE_ON);
        assert_eq!(chrome.update(&editor), "");
    }

    #[test]
    fn the_title_is_pushed_set_and_popped() {
        let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
        let mut chrome = Chrome::default();
        let _ = chrome.update(&editor);
        keys(&mut editor, ":set title<CR>");
        assert_eq!(
            chrome.update(&editor),
            format!("{PUSH_TITLE}\x1b]2;[No Name] - vied\x07")
        );
        keys(&mut editor, ":set notitle<CR>");
        assert_eq!(chrome.update(&editor), POP_TITLE);
        keys(&mut editor, ":set title<CR>");
        let _ = chrome.update(&editor);
        let released = chrome.release();
        assert_eq!(
            released,
            format!("{MOUSE_OFF}{DEFAULT_CURSOR}{POP_TITLE}{KEYBOARD_OFF}")
        );
        // After a release, everything is set again.
        assert!(chrome.update(&editor).contains(PUSH_TITLE));
    }

    #[test]
    fn control_characters_never_reach_the_title_sequence() {
        let hostile = "a\u{1b}]0;x\u{7}b\u{9b}c\u{7f}d\u{1b}\\";
        assert_eq!(clean_title(hostile), "a]0;xbcd\\");
    }

    #[test]
    fn bidirectional_controls_never_reach_the_title_sequence() {
        // Regression (M3 review M-1): `invoice<U+202E>txt.sh` showed as `invoicehs.txt`.
        let hostile = "invoice\u{202e}txt.sh\u{2066}\u{2069}\u{200f}\u{feff}\u{e0041}";
        assert_eq!(clean_title(hostile), "invoicetxt.sh");
    }
}
