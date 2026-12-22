//! Decoding terminal input into editor events (design §6.2).

use crossterm::event::{
    Event as CtEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton as CtButton,
    MouseEvent, MouseEventKind,
};

use crate::core::event::{MouseAction, MouseButton, MouseInput, TerminalEvent};
use crate::core::keymap::{Key, KeyInput, Modifiers};

/// Converts a crossterm event; returns `None` for events vied does not use (key releases,
/// and mouse motion without a button down).
///
/// # Examples
///
/// ```
/// use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
/// use vied::core::event::TerminalEvent;
/// use vied::core::keymap::KeyInput;
/// use vied::ui::decode_event;
///
/// let event = Event::Key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
/// assert_eq!(decode_event(event), Some(TerminalEvent::Key(KeyInput::ctrl('w'))));
/// ```
#[must_use]
pub fn decode_event(event: CtEvent) -> Option<TerminalEvent> {
    match event {
        CtEvent::Key(key) if key.kind != KeyEventKind::Release => {
            decode_key(key).map(TerminalEvent::Key)
        }
        CtEvent::Paste(text) => Some(TerminalEvent::Paste(text)),
        CtEvent::Resize(width, height) => Some(TerminalEvent::Resize { width, height }),
        CtEvent::FocusGained => Some(TerminalEvent::FocusGained),
        CtEvent::FocusLost => Some(TerminalEvent::FocusLost),
        CtEvent::Mouse(mouse) => decode_mouse(mouse).map(TerminalEvent::Mouse),
        _ => None,
    }
}

/// Converts a mouse event; `None` for motion without a button down, which vied does not ask
/// the terminal for.
#[must_use]
pub fn decode_mouse(mouse: MouseEvent) -> Option<MouseInput> {
    let button = |button: CtButton| match button {
        CtButton::Left => MouseButton::Left,
        CtButton::Right => MouseButton::Right,
        CtButton::Middle => MouseButton::Middle,
    };
    let action = match mouse.kind {
        MouseEventKind::Down(b) => MouseAction::Press(button(b)),
        MouseEventKind::Up(b) => MouseAction::Release(button(b)),
        MouseEventKind::Drag(b) => MouseAction::Drag(button(b)),
        MouseEventKind::ScrollUp => MouseAction::ScrollUp,
        MouseEventKind::ScrollDown => MouseAction::ScrollDown,
        MouseEventKind::ScrollLeft => MouseAction::ScrollLeft,
        MouseEventKind::ScrollRight => MouseAction::ScrollRight,
        MouseEventKind::Moved => return None,
    };
    Some(MouseInput {
        action,
        column: mouse.column,
        row: mouse.row,
        modifiers: Modifiers {
            ctrl: mouse.modifiers.contains(KeyModifiers::CONTROL),
            shift: mouse.modifiers.contains(KeyModifiers::SHIFT),
            alt: mouse.modifiers.contains(KeyModifiers::ALT),
            super_key: mouse.modifiers.contains(KeyModifiers::SUPER),
        },
    })
}

/// Converts a key event to a normalized key press.
#[must_use]
pub fn decode_key(key: KeyEvent) -> Option<KeyInput> {
    let mut modifiers = Modifiers {
        ctrl: key.modifiers.contains(KeyModifiers::CONTROL),
        shift: key.modifiers.contains(KeyModifiers::SHIFT),
        alt: key.modifiers.contains(KeyModifiers::ALT),
        super_key: key.modifiers.contains(KeyModifiers::SUPER),
    };
    let code = match key.code {
        KeyCode::Char(c) => Key::Char(c),
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Esc,
        KeyCode::Tab => Key::Tab,
        KeyCode::BackTab => {
            modifiers.shift = true;
            Key::Tab
        }
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        KeyCode::Insert => Key::Insert,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::F(n) => Key::F(n),
        // CTRL-@ and CTRL-Space arrive as NUL.
        KeyCode::Null => {
            modifiers.ctrl = true;
            Key::Char(' ')
        }
        _ => return None,
    };
    Some(KeyInput::new(code, modifiers))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Option<KeyInput> {
        decode_key(KeyEvent::new(code, modifiers))
    }

    #[test]
    fn shifted_letters_and_back_tab_normalize() {
        assert_eq!(
            key(KeyCode::Char('G'), KeyModifiers::SHIFT),
            Some(KeyInput::char('G'))
        );
        assert_eq!(
            key(KeyCode::BackTab, KeyModifiers::SHIFT)
                .map(|k| k.to_string())
                .as_deref(),
            Some("<S-Tab>")
        );
        assert_eq!(
            key(KeyCode::Char('C'), KeyModifiers::CONTROL),
            Some(KeyInput::ctrl('c'))
        );
    }

    #[test]
    fn keys_of_the_kitty_keyboard_protocol_stay_apart() {
        // With "disambiguate escape codes", CTRL-I, CTRL-M, and CTRL-[ arrive as their
        // letters with Control, and Tab, Enter, and Escape as those keys.
        assert_eq!(
            key(KeyCode::Char('i'), KeyModifiers::CONTROL),
            Some(KeyInput::ctrl('i'))
        );
        assert_eq!(
            key(KeyCode::Tab, KeyModifiers::NONE),
            Some(KeyInput::key(Key::Tab))
        );
        assert_eq!(
            key(KeyCode::Char('m'), KeyModifiers::CONTROL),
            Some(KeyInput::ctrl('m'))
        );
        assert_eq!(
            key(KeyCode::Enter, KeyModifiers::NONE),
            Some(KeyInput::key(Key::Enter))
        );
        assert_eq!(
            key(KeyCode::Char('['), KeyModifiers::CONTROL),
            Some(KeyInput::ctrl('['))
        );
        assert_eq!(
            key(KeyCode::Esc, KeyModifiers::NONE),
            Some(KeyInput::key(Key::Esc))
        );
        // A press repeated by holding the key counts; a release does not.
        let mut repeat = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        repeat.kind = KeyEventKind::Repeat;
        assert_eq!(
            decode_event(CtEvent::Key(repeat)),
            Some(TerminalEvent::Key(KeyInput::char('j')))
        );
    }

    #[test]
    fn mouse_events_carry_their_cell_and_modifiers() {
        let event = |kind, modifiers| {
            decode_event(CtEvent::Mouse(MouseEvent {
                kind,
                column: 7,
                row: 3,
                modifiers,
            }))
        };
        let mouse = |action, shift| {
            Some(TerminalEvent::Mouse(MouseInput {
                action,
                column: 7,
                row: 3,
                modifiers: Modifiers {
                    shift,
                    ..Modifiers::default()
                },
            }))
        };
        let none = KeyModifiers::NONE;
        assert_eq!(
            event(MouseEventKind::Down(CtButton::Left), none),
            mouse(MouseAction::Press(MouseButton::Left), false)
        );
        assert_eq!(
            event(MouseEventKind::Drag(CtButton::Left), KeyModifiers::SHIFT),
            mouse(MouseAction::Drag(MouseButton::Left), true)
        );
        assert_eq!(
            event(MouseEventKind::Up(CtButton::Middle), none),
            mouse(MouseAction::Release(MouseButton::Middle), false)
        );
        assert_eq!(
            event(MouseEventKind::ScrollDown, none),
            mouse(MouseAction::ScrollDown, false)
        );
        assert_eq!(
            event(MouseEventKind::ScrollLeft, none),
            mouse(MouseAction::ScrollLeft, false)
        );
        assert_eq!(event(MouseEventKind::Moved, none), None);
    }

    #[test]
    fn releases_are_ignored() {
        let mut release = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        assert_eq!(decode_event(CtEvent::Key(release)), None);
        assert_eq!(
            decode_event(CtEvent::Resize(80, 24)),
            Some(TerminalEvent::Resize {
                width: 80,
                height: 24
            })
        );
    }
}
