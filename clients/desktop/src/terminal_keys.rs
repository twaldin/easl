//! A key as the bytes a program in a terminal gets, as Ghostty encodes it but for Ctrl with `i`, `m`
//! and `[`. Ghostty sends those as a chord of their own to every program, and a shell types it out.
//!
//! What the program asked for decides: the kitty keyboard protocol, then xterm's modifyOtherKeys,
//! and with neither the legacy bytes, where a chord that has none is sent as `CSI 27 ; m ; c ~` or
//! `CSI c ; m u`, so that Shift+Enter is not Enter.

use gpui::Keystroke;

/// What the program asked of its keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeyModes {
    /// DECCKM: arrows, Home and End start with `ESC O`.
    pub(crate) cursor: bool,
    /// xterm's modifyOtherKeys at level 2.
    pub(crate) modify_other: bool,
    /// The kitty keyboard protocol's flags, or 0.
    pub(crate) kitty: u8,
}

/// The kitty flags that change what a key sends. The first, 1, is there whenever any is.
const EVENTS: u8 = 2;
const ALTERNATES: u8 = 4;
const ALL: u8 = 8;
const TEXT: u8 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Press {
    Down,
    Repeat,
    Up,
}

const SHIFT: u8 = 1;
const ALT: u8 = 2;
const CONTROL: u8 = 4;
const SUPER: u8 = 8;

/// The bytes that `key` sends, if any. `shift` says that Shift is down, which GPUI leaves out of a
/// symbol's modifiers.
pub(crate) fn encode(key: &Keystroke, shift: bool, press: Press, modes: KeyModes) -> Option<Vec<u8>> {
    let m = key.modifiers;
    let mods = [(shift || m.shift, SHIFT), (m.alt, ALT), (m.control, CONTROL), (m.platform, SUPER)]
        .into_iter().filter(|(held, _)| *held).fold(0, |mods, (_, bit)| mods | bit);
    if modes.kitty != 0 {
        return kitty(key, mods, press, modes.kitty);
    }
    if press == Press::Up || m.platform {
        return None;
    }
    legacy(key, mods, modes)
}

fn legacy(key: &Keystroke, mods: u8, modes: KeyModes) -> Option<Vec<u8>> {
    let name = key.key.as_str();
    if let Some((number, last)) = function(name) {
        // Kitty gave F3 a number of its own, as its letter is a cursor report's.
        return Some(match (mods, last, name) {
            (0, _, "f3") => b"\x1bOR".to_vec(),
            (0, b'~', _) => format!("\x1b[{number}~").into_bytes(),
            (0, b'P'..=b'S', _) => vec![0x1b, b'O', last],
            (0, ..) => vec![0x1b, if modes.cursor { b'O' } else { b'[' }, last],
            _ => format!("\x1b[{number};{}{}", mods + 1, last as char).into_bytes(),
        });
    }
    if let Some(code) = control_key(name) {
        return Some(match (code, mods) {
            (127, CONTROL) => vec![8],
            (_, 0) => vec![code],
            _ if modes.modify_other => other(mods, code.into()),
            (127, _) => {
                let byte = if mods & CONTROL == 0 { 127 } else { 8 };
                if mods & ALT == 0 { vec![byte] } else { vec![0x1b, byte] }
            }
            (b'\t', SHIFT) => b"\x1b[Z".to_vec(),
            (_, ALT) => vec![0x1b, code],
            _ => other(mods, code.into()),
        });
    }
    let text = text(key, mods)?;
    let mut chars = text.chars();
    let single = chars.next().filter(|_| chars.next().is_none());
    if let Some(ch) = single
        && modes.modify_other
        && mods != 0
        && (('@'..='\x7f').contains(&ch) || ch == ' ' || mods != SHIFT)
    {
        return Some(other(mods, ch.into()));
    }
    if mods & CONTROL != 0
        && let Some(ch) = single
    {
        return Some(match control(ch, mods) {
            Some(byte) if mods & ALT == 0 => vec![byte],
            Some(byte) => vec![0x1b, byte],
            None => {
                let base = ch.to_ascii_lowercase();
                // Shift that made the character is in it. A letter is sent small, with its Shift.
                let mods = if unshifted(ch, mods & SHIFT != 0) == base { mods } else { mods & !SHIFT };
                format!("\x1b[{};{}u", u32::from(base), mods + 1).into_bytes()
            }
        });
    }
    let mut bytes = Vec::with_capacity(text.len() + 1);
    if mods & ALT != 0 {
        bytes.push(0x1b);
    }
    bytes.extend(text.as_bytes());
    Some(bytes)
}

fn kitty(key: &Keystroke, mods: u8, press: Press, flags: u8) -> Option<Vec<u8>> {
    let name = key.key.as_str();
    let control = control_key(name);
    let text = text(key, mods);
    if press == Press::Up && (flags & EVENTS == 0 || flags & ALL == 0 && matches!(control, Some(9 | 13 | 127))) {
        return None;
    }
    if flags & ALL == 0 && press != Press::Up {
        // These run a shell's commands even after a program that left its flags on.
        if let Some(code @ (9 | 13 | 127)) = control && mods == 0 {
            return Some(vec![code]);
        }
        if let Some(text) = &text && mods & !SHIFT == 0 {
            return Some(text.clone().into_bytes());
        }
    }
    let (number, last) = if let Some(function) = function_kitty(name) {
        function
    } else if let Some(code) = control {
        (code.into(), b'u')
    } else if let Some(ch) = base(key, mods) {
        (ch.into(), b'u')
    } else {
        // A composed character has no key of its own.
        return text.filter(|_| press != Press::Up).map(String::into_bytes);
    };

    let mut out = format!("\x1b[{number}");
    if flags & ALTERNATES != 0 && last == b'u' && control.is_none() {
        let typed = text.as_ref().and_then(|text| text.chars().next()).map(u32::from);
        let shifted = typed.filter(|&ch| mods & SHIFT != 0 && ch != number);
        // GPUI names a letter of a layout without Latin letters by the key's US letter.
        let us = single(name).map(|ch| u32::from(unshifted(ch, mods & SHIFT != 0)))
            .filter(|&ch| ch != number && number > 127);
        match (shifted, us) {
            (Some(shifted), Some(us)) => out += &format!(":{shifted}:{us}"),
            (Some(shifted), None) => out += &format!(":{shifted}"),
            (None, Some(us)) => out += &format!("::{us}"),
            (None, None) => {}
        }
    }
    let event = match press {
        Press::Down => 1,
        Press::Repeat if flags & EVENTS != 0 => 2,
        Press::Repeat => 1,
        Press::Up => 3,
    };
    let typed: Option<Vec<String>> = text
        .filter(|_| flags & TEXT != 0 && press != Press::Up && mods & !SHIFT == 0)
        .map(|text| text.chars().map(|ch| u32::from(ch).to_string()).collect());
    if event != 1 {
        out += &format!(";{}:{event}", mods + 1);
    } else if mods != 0 {
        out += &format!(";{}", mods + 1);
    } else if typed.is_some() {
        out.push(';');
    } else if number == 1 {
        out.truncate(2);
    }
    if let Some(typed) = typed {
        out.push(';');
        out += &typed.join(":");
    }
    out.push(last.into());
    Some(out.into_bytes())
}

fn other(mods: u8, code: u32) -> Vec<u8> {
    format!("\x1b[27;{};{code}~", mods + 1).into_bytes()
}

/// The C0 byte that Ctrl makes of `ch`, by kitty's table. Ctrl+I, Ctrl+M and Ctrl+[ are Tab, Enter
/// and Escape, unless the program asked for a protocol that tells them apart.
fn control(ch: char, mods: u8) -> Option<u8> {
    // With Shift a letter is a chord of its own, and any other character has its Shift in it.
    if mods & SHIFT != 0 && (ch.is_ascii_uppercase() || ch == '@') {
        return None;
    }
    Some(match ch.to_ascii_lowercase() {
        ' ' | '2' | '@' => 0,
        '3' | '[' => 27,
        '4' | '\\' => 28,
        '5' | ']' => 29,
        '6' | '^' | '~' => 30,
        '7' | '/' | '_' => 31,
        '8' | '?' => 127,
        digit @ ('0' | '1' | '9') => digit as u8,
        letter @ 'a'..='z' => letter as u8 & 0x1f,
        _ => return None,
    })
}

/// Escape, Enter, Tab and Backspace, by the character each stands for.
fn control_key(name: &str) -> Option<u8> {
    Some(match name {
        "escape" => 27,
        "enter" => 13,
        "tab" => 9,
        "backspace" => 127,
        _ => return None,
    })
}

/// A function key's number and last byte in xterm's encoding.
fn function(name: &str) -> Option<(u32, u8)> {
    Some(match name {
        "up" => (1, b'A'),
        "down" => (1, b'B'),
        "right" => (1, b'C'),
        "left" => (1, b'D'),
        "begin" => (1, b'E'),
        "end" => (1, b'F'),
        "home" => (1, b'H'),
        "insert" => (2, b'~'),
        "delete" => (3, b'~'),
        "pageup" => (5, b'~'),
        "pagedown" => (6, b'~'),
        "f1" => (1, b'P'),
        "f2" => (1, b'Q'),
        "f3" => (13, b'~'),
        "f4" => (1, b'S'),
        "help" => (28, b'~'),
        "menu" => (29, b'~'),
        _ => {
            const CODES: [u8; 20] = [15, 17, 18, 19, 20, 21, 23, 24, 25, 26, 28, 29, 31, 32, 33, 34, 42, 43, 44, 45];
            let n: usize = name.strip_prefix('f')?.parse().ok()?;
            (u32::from(*CODES.get(n.checked_sub(5)?)?), b'~')
        }
    })
}

/// The same in kitty's, which has its own numbers for the keys that a PC keyboard lacks.
fn function_kitty(name: &str) -> Option<(u32, u8)> {
    if name == "menu" {
        return Some((57363, b'u'));
    }
    if let Some(n @ 13..=35) = name.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        return Some((57363 + n, b'u'));
    }
    function(name).filter(|_| name != "help")
}

fn single(name: &str) -> Option<char> {
    let mut chars = name.chars();
    chars.next().filter(|_| chars.next().is_none())
}

/// What `key` types. GPUI gives no text to a chord with Ctrl, whose key names it then.
fn text(key: &Keystroke, mods: u8) -> Option<String> {
    let from_name = || {
        let ch = if key.key == "space" { ' ' } else { single(&key.key)? };
        Some(if mods & SHIFT != 0 && ch.is_lowercase() {
            ch.to_uppercase().collect()
        } else {
            ch.to_string()
        })
    };
    // Option composes on macOS, where the program wants the letter that Alt is held with.
    if cfg!(target_os = "macos") && mods & ALT != 0 && mods & CONTROL == 0 {
        return from_name();
    }
    match key.key_char.as_deref().filter(|text| !text.is_empty() && !text.chars().any(char::is_control)) {
        Some(text) => Some(text.to_owned()),
        None => from_name(),
    }
}

/// The character that the key of `key` types alone, by which kitty names it.
fn base(key: &Keystroke, mods: u8) -> Option<char> {
    if key.key == "space" {
        return Some(' ');
    }
    let named = single(&key.key)?;
    let typed = key.key_char.as_deref().and_then(single).filter(|ch| !ch.is_ascii() && ch.is_alphabetic());
    Some(match typed {
        Some(ch) if named.is_ascii_alphabetic() => ch.to_lowercase().next().unwrap_or(ch),
        _ => unshifted(named, mods & SHIFT != 0),
    })
}

/// `ch` without its Shift. GPUI names a symbol's key by the symbol, and not by where it sits, so
/// this takes the US layout, as the legacy encodings do.
pub(crate) fn unshifted(ch: char, shift: bool) -> char {
    const SHIFTED: &str = "~!@#$%^&*()_+{}|:\"<>?";
    const PLAIN: &[u8] = b"`1234567890-=[]\\;',./";
    if ch.is_uppercase() {
        return ch.to_lowercase().next().unwrap_or(ch);
    }
    match SHIFTED.find(ch) {
        Some(at) if shift => PLAIN[at].into(),
        _ => ch,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY: KeyModes = KeyModes { cursor: false, modify_other: false, kitty: 0 };

    /// `chord` as GPUI reports it on Linux: a symbol without its Shift, and text without Ctrl.
    fn press(chord: &'static str, press: Press, modes: KeyModes) -> String {
        let mut key = Keystroke::parse(chord).unwrap();
        let shift = key.modifiers.shift;
        if let Some(ch) = single(&key.key) {
            key.modifiers.shift &= ch.is_alphabetic();
            if !key.modifiers.control {
                key.key_char = Some(if shift { ch.to_uppercase().collect() } else { ch.to_string() });
            }
        }
        let bytes = encode(&key, shift, press, modes).unwrap_or_default();
        String::from_utf8(bytes).unwrap().replace('\x1b', "^")
    }

    fn check(modes: KeyModes, cases: &[(&'static str, &str)]) {
        for (chord, expected) in cases {
            assert_eq!(press(chord, Press::Down, modes), *expected, "{chord} with {modes:?}");
        }
    }

    #[test]
    fn a_program_that_asks_for_nothing_gets_the_legacy_bytes() {
        check(LEGACY, &[
            ("enter", "\r"), ("shift-enter", "^[27;2;13~"), ("ctrl-enter", "^[27;5;13~"),
            ("alt-enter", "^\r"), ("ctrl-shift-enter", "^[27;6;13~"),
            ("tab", "\t"), ("shift-tab", "^[Z"), ("alt-tab", "^\t"), ("ctrl-tab", "^[27;5;9~"),
            ("backspace", "\x7f"), ("shift-backspace", "\x7f"), ("ctrl-backspace", "\x08"),
            ("alt-backspace", "^\x7f"), ("ctrl-alt-backspace", "^\x08"),
            ("escape", "^"), ("alt-escape", "^^"), ("shift-escape", "^[27;2;27~"),
            ("a", "a"), ("shift-a", "A"), ("alt-b", "^b"), ("alt-shift-b", "^B"), ("@", "@"),
            ("ctrl-a", "\x01"), ("ctrl-c", "\x03"), ("ctrl-z", "\x1a"), ("ctrl-alt-c", "^\x03"),
            ("ctrl-space", "\0"), ("ctrl-2", "\0"), ("ctrl-\\", "\x1c"), ("ctrl-]", "\x1d"),
            ("ctrl-6", "\x1e"), ("ctrl-/", "\x1f"), ("ctrl-shift-_", "\x1f"), ("ctrl-8", "\x7f"),
            // A shell knows no other form of these.
            ("ctrl-i", "\t"), ("ctrl-m", "\r"), ("ctrl-[", "^"), ("ctrl-alt-i", "^\t"),
            ("ctrl-shift-a", "^[97;6u"), ("ctrl-;", "^[59;5u"), ("ctrl-shift-+", "^[43;5u"),
        ]);
    }

    #[test]
    fn function_keys_carry_their_modifiers_and_the_cursor_mode() {
        check(LEGACY, &[
            ("up", "^[A"), ("shift-up", "^[1;2A"), ("alt-left", "^[1;3D"), ("ctrl-left", "^[1;5D"),
            ("end", "^[F"), ("ctrl-home", "^[1;5H"), ("delete", "^[3~"), ("ctrl-delete", "^[3;5~"),
            ("pageup", "^[5~"), ("shift-pagedown", "^[6;2~"), ("insert", "^[2~"),
            ("f1", "^OP"), ("shift-f1", "^[1;2P"), ("f3", "^OR"), ("ctrl-f3", "^[13;5~"),
            ("f5", "^[15~"), ("shift-f12", "^[24;2~"), ("f13", "^[25~"),
        ]);
        check(KeyModes { cursor: true, ..LEGACY }, &[("up", "^OA"), ("home", "^OH"), ("ctrl-up", "^[1;5A"), ("delete", "^[3~")]);
    }

    #[test]
    fn modify_other_keys_sends_each_chord_as_itself() {
        check(KeyModes { modify_other: true, ..LEGACY }, &[
            ("enter", "\r"), ("shift-enter", "^[27;2;13~"), ("alt-enter", "^[27;3;13~"),
            ("shift-tab", "^[27;2;9~"), ("alt-backspace", "^[27;3;127~"), ("ctrl-backspace", "\x08"),
            ("a", "a"), ("shift-a", "^[27;2;65~"), ("ctrl-a", "^[27;5;97~"), ("alt-1", "^[27;3;49~"),
            ("ctrl-shift-a", "^[27;6;65~"), ("!", "!"), ("ctrl-left", "^[1;5D"), ("ctrl-i", "^[27;5;105~"),
        ]);
    }

    #[test]
    fn kitty_names_a_chord_and_leaves_text_alone() {
        check(KeyModes { kitty: 1, ..LEGACY }, &[
            ("a", "a"), ("shift-a", "A"), ("enter", "\r"), ("tab", "\t"), ("backspace", "\x7f"),
            ("shift-enter", "^[13;2u"), ("ctrl-enter", "^[13;5u"), ("alt-enter", "^[13;3u"),
            ("shift-tab", "^[9;2u"), ("escape", "^[27u"), ("ctrl-i", "^[105;5u"), ("ctrl-c", "^[99;5u"),
            ("alt-b", "^[98;3u"), ("ctrl-shift-a", "^[97;6u"), ("ctrl-shift-+", "^[61;6u"),
            ("up", "^[A"), ("ctrl-up", "^[1;5A"), ("delete", "^[3~"), ("f1", "^[P"), ("f3", "^[13~"),
            ("f13", "^[57376u"), ("cmd-k", "^[107;9u"),
        ]);
        assert_eq!(press("a", Press::Up, KeyModes { kitty: 1, ..LEGACY }), "");
    }

    #[test]
    fn kitty_reports_repeats_releases_alternates_and_text_only_when_asked() {
        let with = |kitty| KeyModes { kitty, ..LEGACY };
        assert_eq!(press("a", Press::Repeat, with(3)), "a");
        assert_eq!(press("a", Press::Up, with(3)), "^[97;1:3u");
        assert_eq!(press("up", Press::Repeat, with(3)), "^[1;1:2A");
        assert_eq!(press("enter", Press::Up, with(3)), "");
        assert_eq!(press("enter", Press::Up, with(11)), "^[13;1:3u");
        check(with(5), &[("ctrl-shift-a", "^[97:65;6u"), ("ctrl-shift-+", "^[61:43;6u"), ("ctrl-a", "^[97;5u")]);
        check(with(8), &[("a", "^[97u"), ("enter", "^[13u"), ("shift-a", "^[97;2u")]);
        check(with(24), &[("a", "^[97;;97u"), ("shift-a", "^[97;2;65u"), ("ctrl-a", "^[97;5u"), ("enter", "^[13u")]);
    }

    #[test]
    fn a_key_of_another_layout_and_a_composed_character_are_sent_as_typed() {
        let key = |key: &str, text: &str| Keystroke { key: key.into(), key_char: Some(text.into()), ..Default::default() };
        for modes in [LEGACY, KeyModes { kitty: 7, ..LEGACY }] {
            assert_eq!(encode(&key("c", "с"), false, Press::Down, modes).unwrap(), "с".as_bytes());
            assert_eq!(encode(&key("eacute", "é"), false, Press::Down, modes).unwrap(), "é".as_bytes());
            // Dictation and text expanders send words at once.
            for words in ["Hi, Zoë", "Enter"] {
                assert_eq!(encode(&key("text", words), false, Press::Down, modes).unwrap(), words.as_bytes());
            }
        }
        let release = encode(&key("c", "с"), false, Press::Up, KeyModes { kitty: 7, ..LEGACY });
        assert_eq!(release.unwrap(), b"\x1b[1089::99;1:3u");
    }
}
