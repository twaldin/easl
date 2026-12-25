//! Whether a line that the user wrote in a terminal still stands there unsent. A prompt from an
//! agent ends with Enter, which would send that line too, so none is typed while one stands.
//!
//! The screen does not tell: a password is not shown, and each program draws its line in its own
//! way. So this follows the user's keys. Where they leave it open, the line stands: an agent whose
//! prompt is refused hears why, but nothing takes back a line that was sent by mistake.

use crate::terminal::{Tail, VisibleScreen};
use gpui::Keystroke;
use std::borrow::Cow;

const SEND: char = '\r';
const BREAK: char = '\n';
const COMPLETE: char = '\t';
const CANCEL: char = '\x03';
const KILL: char = '\x15';
const ERASE: char = '\x7f';
/// It can only move the cursor.
const MOVE: char = '\x1b';
/// It moves the cursor or brings text back, such as Up.
const OTHER: char = '\0';

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Line {
    /// At most how many characters stand in it.
    count: usize,
    /// It has several lines, or its cursor may have left the end: Backspace and Ctrl+U may leave
    /// some of it.
    moved: bool,
    /// The first character of its last word, and its last one, if they are known.
    word: Option<char>,
    last: Option<char>,
    /// It was begun while the agent waited for an answer, which can be a single key.
    answers: bool,
    /// It was begun on the alternate screen, and is gone with it.
    alternate: bool,
    /// The cursor's row from before a key that may have brought text into the empty line.
    before: Option<String>,
}

/// What a key means for the line, as what a plain terminal would send for it, however the program
/// asked to be told of it. Empty for one that never changes a line.
pub(super) fn meaning(key: &Keystroke, shift: bool) -> &str {
    let m = key.modifiers;
    let chord = m.control || m.alt || m.platform;
    if let Some(text) = key.key_char.as_deref()
        && !chord && !text.is_empty() && !text.contains(char::is_control)
    {
        return text;
    }
    // A program that tells Ctrl+Shift+M from Enter does not take it for one.
    let control = m.control && !m.alt && !m.platform && !m.shift && !shift;
    match &*key.key {
        "enter" if chord || shift || m.shift => "\n",
        "enter" => "\r",
        "backspace" => "\x7f",
        "tab" if !chord => if shift || m.shift { "" } else { "\t" },
        "c" if control => "\x03",
        "h" | "w" if control => "\x7f",
        "i" if control => "\t",
        "j" if control => "\n",
        "m" if control => "\r",
        "u" if control => "\x15",
        // Ctrl+D deletes what is after the cursor. A shell ends only on an empty line.
        "d" | "l" if control => "",
        "delete" | "pageup" | "pagedown" => "",
        "escape" | "left" | "home" => "\x1b",
        "a" | "b" if control => "\x1b",
        _ => "\0",
    }
}

/// What `bytes`, which the user's settings bind to a key, mean.
pub(super) fn bound(bytes: &[u8]) -> Cow<'_, str> {
    match bytes {
        [0x1b, .., b'\r'] => "\n".into(),
        [0x1b, _, ..] => "\0".into(),
        text => String::from_utf8_lossy(text),
    }
}

/// What pasting `text` means. Without brackets around it, each line break in it is an Enter.
pub(super) fn pasted(text: &str, bracketed: bool) -> String {
    text.chars().map(|ch| match ch {
        '\r' | '\n' => if bracketed { '\n' } else { '\r' },
        ch if ch.is_control() => ' ',
        ch => ch,
    }).collect()
}

impl Line {
    /// The user typed what `keys` mean. `screen` is what they saw, and `waits` that the terminal's
    /// agent waits for an answer.
    pub(super) fn typed(&mut self, keys: &str, screen: &VisibleScreen, waits: bool) {
        if self.alternate && !screen.modes.alternate {
            *self = Self::default();
        }
        for key in keys.chars() {
            let empty = self.count == 0;
            match key {
                // Enter goes on after a backslash, and picks from the files that `@` lists.
                SEND if !self.moved && (self.last == Some('\\') || self.word == Some('@')) => {
                    self.moved = self.last == Some('\\');
                    self.count = usize::MAX;
                    (self.word, self.last) = (None, None);
                }
                SEND | CANCEL => *self = Self::default(),
                KILL if !self.moved => *self = Self::default(),
                ERASE if !self.moved => {
                    if self.count != usize::MAX {
                        self.count = self.count.saturating_sub(1);
                    }
                    self.last = None;
                    if self.count == 0 {
                        self.word = None;
                    }
                }
                KILL | ERASE => {}
                MOVE => self.moved |= !empty || self.before.is_some(),
                COMPLETE if !empty => {
                    self.count = usize::MAX;
                    (self.word, self.last) = (None, None);
                }
                // These keys answer a dialog.
                COMPLETE | OTHER if empty && waits => {}
                COMPLETE | OTHER if empty => {
                    if self.before.is_none() {
                        self.alternate = screen.modes.alternate;
                        match screen.typing_row() {
                            Some(row) => self.before = Some(row),
                            None => *self = Self::filled(),
                        }
                    }
                }
                BREAK => {
                    self.begin(screen, false);
                    self.moved = true;
                }
                key if key.is_control() => self.moved = true,
                key => {
                    self.begin(screen, waits);
                    self.word = match (key.is_whitespace(), self.word) {
                        (true, _) => None,
                        (false, None) if empty || self.last.is_some_and(char::is_whitespace) => Some(key),
                        (false, word) => word,
                    };
                    self.last = Some(key);
                }
            }
        }
    }

    fn begin(&mut self, screen: &VisibleScreen, waits: bool) {
        if self.count == 0 {
            self.answers = waits;
            self.alternate = screen.modes.alternate;
        }
        self.count = self.count.saturating_add(1);
    }

    /// One that the app itself put text into.
    pub(super) fn filled() -> Self {
        Self { count: usize::MAX, moved: true, ..Self::default() }
    }

    /// Whether it still stands, with the terminal as `now` reads.
    pub(super) fn stands(&self, now: &Tail) -> bool {
        if self.alternate && !now.alternate {
            return false;
        }
        match self.count {
            0 => self.before.as_ref().is_some_and(|before| *before != now.row),
            1 => !self.answers,
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::screen_after;

    /// The keys, by GPUI's names, as a user types them on `screen`.
    fn line(screen: &str, waits: bool, keys: &[&'static str]) -> Line {
        let screen = screen_after(4, 40, screen);
        let mut line = Line::default();
        for name in keys {
            let mut key = Keystroke::parse(name).unwrap();
            if name.chars().count() == 1 {
                key.key_char = Some((*name).into());
            }
            line.typed(meaning(&key, false), &screen, waits);
        }
        line
    }

    fn at(row: &str) -> Tail {
        let mut tail = Tail::default();
        tail.row = row.into();
        tail
    }

    #[test]
    fn a_line_stands_until_a_key_surely_empties_it() {
        let stands = |keys: &[&'static str]| line("$ ", false, keys).stands(&at("$"));
        for empties in [&["a", "enter"][..], &["a", "ctrl-c"], &["a", "ctrl-u"], &["a", "b", "ctrl-h", "backspace"],
            &["a", "tab", "ctrl-u"], &["a", "left", "ctrl-c"], &["\\", "a", "enter"], &["escape"], &["ctrl-d"]]
        {
            assert!(!stands(empties), "{empties:?}");
        }
        // bash, zsh and agents keep the line, or the part after the cursor.
        for keeps in [&["a", "ctrl-d"][..], &["a", "delete"], &["a", "left", "ctrl-u"], &["a", "left", "backspace"],
            &["a", "tab", "backspace"], &["a", "shift-enter", "ctrl-u"], &["a", "alt-enter"], &["a", "escape"],
            &["a", "\\", "enter"], &["a", " ", "@", "b", "enter"], &["a", "b", "backspace"], &["a", "ctrl-shift-m"]]
        {
            assert!(stands(keeps), "{keeps:?}");
        }
    }

    #[test]
    fn a_line_brought_back_stands_while_the_screen_shows_it() {
        for keys in [&["up"][..], &["up", "a", "backspace"], &["ctrl-r"], &["up", "left", "ctrl-u"]] {
            let line = line("$ ", false, keys);
            assert!(line.stands(&at("$ git push --force")), "{keys:?}");
            assert!(!line.stands(&at("$")), "{keys:?} then Down");
        }
        assert!(!line("$ ", false, &["up", "ctrl-u"]).stands(&at("$ x")));
    }

    #[test]
    fn a_key_for_a_dialog_or_a_pager_is_no_line() {
        assert!(!line("", true, &["down", "1"]).stands(&at("> ")));
        assert!(line("", true, &["1", "a"]).stands(&at("> 1a")), "the dialog is gone, and a line begun");
        let pager = line("\x1b[?1049h:", false, &["q"]);
        assert!(!pager.stands(&at("$")));
        let mut paging = at(":");
        paging.alternate = true;
        assert!(pager.stands(&paging));
        let mut next = pager;
        next.typed("ls", &screen_after(4, 40, "$ "), false);
        assert!(next.stands(&at("$ ls")), "a line begun after the pager is another one");
    }
}
