//! Translates a key press into the bytes a terminal application expects on its stdin.
//! Pure on purpose: it knows nothing about GPUI, so it is covered by plain unit tests.

pub struct Key<'a> {
    /// Layout-independent key name as GPUI reports it: `"a"`, `"enter"`, `"pageup"`, `"f5"`.
    pub name: &'a str,
    /// The text the key produces with the current layout and modifiers, if any.
    pub text: Option<&'a str>,
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
}

/// Returns the bytes to send to the shell, or `None` for keys that produce nothing.
/// `app_cursor` is the terminal's "application cursor keys" mode (DECCKM).
/// `kitty_keyboard` is true when the running application enabled the Kitty keyboard protocol.
pub fn key_bytes(key: &Key<'_>, app_cursor: bool, kitty_keyboard: bool) -> Option<Vec<u8>> {
    if let Some(sequence) = named_key(key, app_cursor, kitty_keyboard) {
        return Some(sequence);
    }
    if key.control {
        return control_byte(key.name).map(|byte| alt_prefixed(key.alt, vec![byte]));
    }
    let text = key.text.filter(|text| !text.is_empty())?;
    Some(alt_prefixed(key.alt, text.as_bytes().to_vec()))
}

fn alt_prefixed(alt: bool, mut bytes: Vec<u8>) -> Vec<u8> {
    if alt {
        bytes.insert(0, 0x1b);
    }
    bytes
}

/// xterm modifier parameter: 1 + shift + 2*alt + 4*control. `None` when no modifier is held.
fn modifier_param(key: &Key<'_>) -> Option<u8> {
    let value = 1 + u8::from(key.shift) + 2 * u8::from(key.alt) + 4 * u8::from(key.control);
    (value > 1).then_some(value)
}

fn named_key(key: &Key<'_>, app_cursor: bool, kitty_keyboard: bool) -> Option<Vec<u8>> {
    let modifiers = modifier_param(key);
    let text = match key.name {
        "enter" => match modifiers {
            Some(m) if kitty_keyboard => format!("\x1b[13;{m}u").into_bytes(),
            _ => alt_prefixed(key.alt, b"\r".to_vec()),
        },
        "escape" => alt_prefixed(key.alt, b"\x1b".to_vec()),
        "backspace" => alt_prefixed(key.alt, b"\x7f".to_vec()),
        "tab" if key.shift => b"\x1b[Z".to_vec(),
        "tab" => alt_prefixed(key.alt, b"\t".to_vec()),
        "up" => cursor_key('A', modifiers, app_cursor),
        "down" => cursor_key('B', modifiers, app_cursor),
        "right" => cursor_key('C', modifiers, app_cursor),
        "left" => cursor_key('D', modifiers, app_cursor),
        "home" => cursor_key('H', modifiers, app_cursor),
        "end" => cursor_key('F', modifiers, app_cursor),
        "insert" => tilde_key(2, modifiers),
        "delete" => tilde_key(3, modifiers),
        "pageup" => tilde_key(5, modifiers),
        "pagedown" => tilde_key(6, modifiers),
        "f1" => function_key('P', modifiers),
        "f2" => function_key('Q', modifiers),
        "f3" => function_key('R', modifiers),
        "f4" => function_key('S', modifiers),
        "f5" => tilde_key(15, modifiers),
        "f6" => tilde_key(17, modifiers),
        "f7" => tilde_key(18, modifiers),
        "f8" => tilde_key(19, modifiers),
        "f9" => tilde_key(20, modifiers),
        "f10" => tilde_key(21, modifiers),
        "f11" => tilde_key(23, modifiers),
        "f12" => tilde_key(24, modifiers),
        _ => return None,
    };
    Some(text)
}

fn cursor_key(letter: char, modifiers: Option<u8>, app_cursor: bool) -> Vec<u8> {
    match modifiers {
        Some(m) => format!("\x1b[1;{m}{letter}"),
        None if app_cursor => format!("\x1bO{letter}"),
        None => format!("\x1b[{letter}"),
    }
    .into_bytes()
}

fn tilde_key(number: u8, modifiers: Option<u8>) -> Vec<u8> {
    match modifiers {
        Some(m) => format!("\x1b[{number};{m}~"),
        None => format!("\x1b[{number}~"),
    }
    .into_bytes()
}

fn function_key(letter: char, modifiers: Option<u8>) -> Vec<u8> {
    match modifiers {
        Some(m) => format!("\x1b[1;{m}{letter}"),
        None => format!("\x1bO{letter}"),
    }
    .into_bytes()
}

fn control_byte(name: &str) -> Option<u8> {
    let mut chars = name.chars();
    let first = chars.next()?;
    if chars.next().is_none() && first.is_ascii_alphabetic() {
        return Some(first.to_ascii_lowercase() as u8 - b'a' + 1);
    }
    match name {
        "space" | "@" => Some(0x00),
        "[" => Some(0x1b),
        "\\" => Some(0x1c),
        "]" => Some(0x1d),
        "^" => Some(0x1e),
        "_" | "/" => Some(0x1f),
        _ => None,
    }
}

/// Whether this key press is a paste shortcut: Ctrl+V, Ctrl+Shift+V or Shift+Insert.
pub fn is_paste(key: &Key<'_>) -> bool {
    !key.alt && ((key.control && key.name == "v") || (key.shift && key.name == "insert"))
}

const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

/// The bytes to send for pasted `text`. Line breaks become CR, which is what Enter sends.
/// With bracketed paste on, the text is wrapped so the shell can tell it from typing; any
/// bracket marker inside it is dropped, or pasted text could end the paste early and run
/// the rest as commands.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let mut text = text.replace("\r\n", "\r").replace('\n', "\r");
    if !bracketed {
        return text.into_bytes();
    }
    while text.contains(PASTE_END) || text.contains(PASTE_START) {
        text = text.replace(PASTE_END, "").replace(PASTE_START, "");
    }
    format!("{PASTE_START}{text}{PASTE_END}").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_normalizes_line_breaks() {
        assert_eq!(paste_bytes("a\r\nb\nc\rd", false), b"a\rb\rc\rd");
    }

    #[test]
    fn bracketed_paste_is_wrapped_and_cannot_end_early() {
        assert_eq!(paste_bytes("ls\n", true), b"\x1b[200~ls\r\x1b[201~");
        assert_eq!(
            paste_bytes("x\x1b[201~rm -rf ~", true),
            b"\x1b[200~xrm -rf ~\x1b[201~"
        );
        // Removing a marker must not assemble a new one from the pieces around it.
        assert_eq!(
            paste_bytes("a\x1b[2\x1b[201~01~b", true),
            b"\x1b[200~ab\x1b[201~"
        );
    }

    #[test]
    fn paste_shortcuts_are_recognized() {
        let key = |name, control, shift, alt| Key {
            name,
            text: None,
            control,
            alt,
            shift,
        };
        assert!(is_paste(&key("v", true, false, false)));
        assert!(is_paste(&key("v", true, true, false)));
        assert!(is_paste(&key("insert", false, true, false)));
        assert!(!is_paste(&key("v", false, false, false)));
        assert!(!is_paste(&key("v", true, false, true)));
    }

    fn press<'a>(name: &'a str, text: Option<&'a str>) -> Key<'a> {
        Key {
            name,
            text,
            control: false,
            alt: false,
            shift: false,
        }
    }

    fn bytes(key: &Key<'_>) -> Option<Vec<u8>> {
        key_bytes(key, false, false)
    }

    #[test]
    fn printable_text_is_sent_as_utf8() {
        assert_eq!(bytes(&press("a", Some("a"))), Some(b"a".to_vec()));
        assert_eq!(bytes(&press("a", Some("A"))), Some(b"A".to_vec()));
        assert_eq!(bytes(&press("e", Some("é"))), Some("é".as_bytes().to_vec()));
        assert_eq!(bytes(&press("space", Some(" "))), Some(b" ".to_vec()));
    }

    #[test]
    fn control_letters_become_c0_bytes() {
        let ctrl = |name| Key {
            control: true,
            ..press(name, None)
        };
        assert_eq!(bytes(&ctrl("c")), Some(vec![3]));
        assert_eq!(bytes(&ctrl("d")), Some(vec![4]));
        assert_eq!(bytes(&ctrl("z")), Some(vec![26]));
        assert_eq!(bytes(&ctrl("space")), Some(vec![0]));
        assert_eq!(bytes(&ctrl("[")), Some(vec![0x1b]));
        assert_eq!(bytes(&ctrl("1")), None, "no standard byte for ctrl+1");
    }

    #[test]
    fn alt_prefixes_escape() {
        let alt = |name, text| Key {
            alt: true,
            ..press(name, text)
        };
        assert_eq!(bytes(&alt("x", Some("x"))), Some(b"\x1bx".to_vec()));
        assert_eq!(bytes(&alt("enter", None)), Some(b"\x1b\r".to_vec()));
        let ctrl_alt = Key {
            control: true,
            alt: true,
            ..press("b", None)
        };
        assert_eq!(bytes(&ctrl_alt), Some(vec![0x1b, 2]));
    }

    #[test]
    fn editing_keys() {
        assert_eq!(bytes(&press("enter", Some("\n"))), Some(b"\r".to_vec()));
        assert_eq!(bytes(&press("backspace", None)), Some(vec![0x7f]));
        assert_eq!(bytes(&press("tab", None)), Some(b"\t".to_vec()));
        let shift_tab = Key {
            shift: true,
            ..press("tab", None)
        };
        assert_eq!(bytes(&shift_tab), Some(b"\x1b[Z".to_vec()));
        assert_eq!(bytes(&press("escape", None)), Some(vec![0x1b]));
        assert_eq!(bytes(&press("delete", None)), Some(b"\x1b[3~".to_vec()));
    }

    #[test]
    fn modified_enter_uses_kitty_csi_u_when_enabled() {
        let shift_enter = Key {
            shift: true,
            ..press("enter", Some("\r"))
        };
        assert_eq!(key_bytes(&shift_enter, false, false), Some(b"\r".to_vec()));
        assert_eq!(
            key_bytes(&shift_enter, false, true),
            Some(b"\x1b[13;2u".to_vec())
        );

        let alt_enter = Key {
            alt: true,
            ..press("enter", None)
        };
        assert_eq!(key_bytes(&alt_enter, false, false), Some(b"\x1b\r".to_vec()));
        assert_eq!(
            key_bytes(&alt_enter, false, true),
            Some(b"\x1b[13;3u".to_vec())
        );

        let ctrl_enter = Key {
            control: true,
            ..press("enter", None)
        };
        assert_eq!(
            key_bytes(&ctrl_enter, false, true),
            Some(b"\x1b[13;5u".to_vec())
        );

        let ctrl_shift_enter = Key {
            control: true,
            shift: true,
            ..press("enter", None)
        };
        assert_eq!(
            key_bytes(&ctrl_shift_enter, false, true),
            Some(b"\x1b[13;6u".to_vec())
        );

        let plain_enter = press("enter", Some("\r"));
        assert_eq!(key_bytes(&plain_enter, false, true), Some(b"\r".to_vec()));
    }

    #[test]
    fn arrows_follow_application_cursor_mode() {
        let up = press("up", None);
        assert_eq!(key_bytes(&up, false, false), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_bytes(&up, true, false), Some(b"\x1bOA".to_vec()));
        let home = press("home", None);
        assert_eq!(key_bytes(&home, false, false), Some(b"\x1b[H".to_vec()));
        assert_eq!(key_bytes(&home, true, false), Some(b"\x1bOH".to_vec()));
    }

    #[test]
    fn modified_navigation_keys_use_the_xterm_parameter() {
        let ctrl_right = Key {
            control: true,
            ..press("right", None)
        };
        assert_eq!(
            key_bytes(&ctrl_right, true, false),
            Some(b"\x1b[1;5C".to_vec())
        );
        let shift_up = Key {
            shift: true,
            ..press("up", None)
        };
        assert_eq!(bytes(&shift_up), Some(b"\x1b[1;2A".to_vec()));
        let alt_pgup = Key {
            alt: true,
            ..press("pageup", None)
        };
        assert_eq!(bytes(&alt_pgup), Some(b"\x1b[5;3~".to_vec()));
    }

    #[test]
    fn function_keys() {
        assert_eq!(bytes(&press("f1", None)), Some(b"\x1bOP".to_vec()));
        assert_eq!(bytes(&press("f5", None)), Some(b"\x1b[15~".to_vec()));
        assert_eq!(bytes(&press("f12", None)), Some(b"\x1b[24~".to_vec()));
        let ctrl_f1 = Key {
            control: true,
            ..press("f1", None)
        };
        assert_eq!(bytes(&ctrl_f1), Some(b"\x1b[1;5P".to_vec()));
    }

    #[test]
    fn keys_without_output_are_ignored() {
        assert_eq!(bytes(&press("shift", None)), None);
        assert_eq!(bytes(&press("capslock", None)), None);
        assert_eq!(bytes(&press("a", Some(""))), None);
    }
}
