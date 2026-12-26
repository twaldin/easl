//! What a program writes, as the terminal takes it.
//!
//! `vt100` holds the screen. A cell of it keeps its text, two colors, and bold, dim, italic,
//! underline and inverse, and the rest of what a program asks for is dropped. So the [`Emulator`]
//! reads the stream first. A style that a cell cannot keep, such as strikethrough or a link, gets a
//! number, and `vt100` draws the text with that number as its color: the cell takes it along as it
//! wraps, scrolls and is overwritten. The [`Host`] answers what the program asks the terminal.

use super::{Command, InputSender, NoBlock, Snapshot, Status, Tail, VisibleScreen, commands::{Block, Commands, Lines}, keys::KeyModes};
use crate::{
    palette,
    settings::{self, Cursor},
};
use base64::{Engine as _, alphabet, engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig}};
use std::{
    borrow::Cow,
    collections::HashMap,
    fmt::Write as _,
    hash::{Hash, Hasher},
    sync::Arc,
    time::{Duration, Instant},
};
use vt100::{Color, Parser, Screen};

/// The red of a foreground color whose green and blue are a [`Look`]'s number. A real color with
/// this red is drawn one step off, which nobody can see.
const MARK: u8 = 3;
/// How many looks a terminal numbers. Text past that is drawn without what `vt100` cannot keep.
const LOOKS: usize = 1 << 16;
const LINK_BYTES: usize = 4096;
/// The longest control string, which is text for the clipboard. A longer one is dropped.
const STRING_BYTES: usize = 8 << 20;
const SEQUENCE_BYTES: usize = 1024;
const NOTICE_BYTES: usize = 1024;
/// How long a synchronized update holds the screen back, as in Ghostty, if it does not end.
const UPDATE: Duration = Duration::from_secs(1);

/// A VT220 with color. Clipboard access, 52, is added while a program has it.
pub(super) const DA1_REPLY: &[u8] = b"\x1b[?62;22c";
const DA1_CLIPBOARD: &[u8] = b"\x1b[?62;22;52c";
/// Vim turns on SGR mouse reports from version 277, and colored underlines from 2500.
const DA2_REPLY: &[u8] = b"\x1b[>1;2500;0c";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Line {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

/// What a cell's style is where `vt100` cannot tell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    pub(crate) fg: Color,
    pub(crate) line: Line,
    pub(crate) line_color: Color,
    pub(crate) strike: bool,
    pub(crate) hidden: bool,
    pub(crate) dim: bool,
    pub(crate) link: Option<Arc<str>>,
}

impl Hash for Look {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // `Color` has no hash. Looks that differ only in color are few.
        (self.line, self.strike, self.hidden, self.dim, &self.link).hash(state);
    }
}

/// The number of a cell's look, if it has one.
pub(super) fn mark(cell: &vt100::Cell) -> Option<u16> {
    match cell.fgcolor() {
        Color::Rgb(MARK, high, low) => Some(u16::from_be_bytes([high, low])),
        _ => None,
    }
}

#[derive(Clone, Default)]
struct Style {
    fg: Color,
    bg: Color,
    bold: bool,
    dim: bool,
    italic: bool,
    inverse: bool,
    line: Line,
    line_color: Color,
    strike: bool,
    hidden: bool,
    link: Option<Arc<str>>,
}

impl Style {
    /// Whether a cell cannot keep it.
    fn marked(&self) -> bool {
        !matches!(self.line, Line::None | Line::Single)
            || self.line == Line::Single && self.line_color != Color::Default
            || self.strike
            || self.hidden
            || self.bold && self.dim
            || self.link.is_some()
    }

    /// Takes the parameters of an SGR sequence, and says whether `vt100` reads them the same.
    fn apply(&mut self, body: &[u8]) -> bool {
        let mut plain = true;
        let mut params = body.split(|&byte| byte == b';');
        while let Some(param) = params.next() {
            let mut parts = param.split(|&byte| byte == b':').map(number);
            let code = parts.next().unwrap_or(0);
            let colon = param.contains(&b':');
            plain &= !colon;
            match code {
                0 => *self = Self { link: self.link.take(), ..Self::default() },
                1 => self.bold = true,
                2 => self.dim = true,
                3 => self.italic = true,
                4 => self.line = match parts.next() {
                    Some(0) => Line::None,
                    Some(2) => Line::Double,
                    Some(3) => Line::Curly,
                    Some(4) => Line::Dotted,
                    Some(5) => Line::Dashed,
                    _ => Line::Single,
                },
                7 => self.inverse = true,
                8 => self.hidden = true,
                9 => self.strike = true,
                21 => self.line = Line::Double,
                22 => (self.bold, self.dim) = (false, false),
                23 => self.italic = false,
                24 => self.line = Line::None,
                27 => self.inverse = false,
                28 => self.hidden = false,
                29 => self.strike = false,
                30..=37 => self.fg = Color::Idx(code as u8 - 30),
                39 => self.fg = Color::Default,
                40..=47 => self.bg = Color::Idx(code as u8 - 40),
                49 => self.bg = Color::Default,
                59 => self.line_color = Color::Default,
                90..=97 => self.fg = Color::Idx(code as u8 - 82),
                100..=107 => self.bg = Color::Idx(code as u8 - 92),
                38 | 48 | 58 => {
                    let color = if colon {
                        // `2:r:g:b`, or `2:space:r:g:b`.
                        let skip = usize::from(param.iter().filter(|&&byte| byte == b':').count() > 4);
                        match parts.next() {
                            Some(2) => rgb(parts.skip(skip)),
                            Some(5) => parts.next().and_then(index),
                            _ => None,
                        }
                    } else {
                        match params.next().map(number) {
                            Some(2) => rgb(params.by_ref().map(number)),
                            Some(5) => params.next().map(number).and_then(index),
                            _ => None,
                        }
                    };
                    let Some(color) = color else {
                        plain = false;
                        continue;
                    };
                    match code {
                        38 => {
                            self.fg = match color {
                                Color::Rgb(MARK, g, b) => {
                                    plain = false;
                                    Color::Rgb(MARK - 1, g, b)
                                }
                                color => color,
                            };
                        }
                        48 => self.bg = color,
                        // `vt100` would take the color's parts for styles.
                        _ => {
                            plain = false;
                            self.line_color = color;
                        }
                    }
                }
                _ => {}
            }
        }
        plain
    }

    fn write(&self, fg: Color, out: &mut String) {
        out.push_str("\x1b[0");
        for (on, code) in [
            (self.bold, 1), (self.dim && !self.bold, 2), (self.italic, 3),
            (self.line != Line::None, 4), (self.inverse, 7),
        ] {
            if on {
                let _ = write!(out, ";{code}");
            }
        }
        for (color, code) in [(fg, 38), (self.bg, 48)] {
            let _ = match color {
                Color::Default => Ok(()),
                Color::Idx(n) => write!(out, ";{code};5;{n}"),
                Color::Rgb(r, g, b) => write!(out, ";{code};2;{r};{g};{b}"),
            };
        }
        out.push('m');
    }
}

/// A parameter's value: 0 for an empty one.
fn number(digits: &[u8]) -> u16 {
    digits.iter().filter(|byte| byte.is_ascii_digit())
        .fold(0_u16, |n, byte| n.saturating_mul(10).saturating_add(u16::from(byte - b'0')))
}

fn index(n: u16) -> Option<Color> {
    u8::try_from(n).ok().map(Color::Idx)
}

fn rgb(mut parts: impl Iterator<Item = u16>) -> Option<Color> {
    let mut next = || parts.next().and_then(|n| u8::try_from(n).ok());
    Some(Color::Rgb(next()?, next()?, next()?))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scan {
    Text,
    Escape,
    /// The rest of an escape sequence of no interest.
    Rest,
    /// The character set that G0 or G1 gets.
    Charset(usize),
    Control,
    /// An OSC string.
    Command,
    CommandEnd,
    /// A DCS, SOS, PM or APC string, which no part of this terminal takes.
    Ignored,
}

pub(super) struct Emulator {
    parser: Parser<Host>,
    scrollback: usize,
    scan: Scan,
    /// The control sequence or OSC string that is being read, from its `ESC`.
    sequence: Vec<u8>,
    style: Style,
    saved: Style,
    looks: Vec<Look>,
    numbers: HashMap<Look, u16>,
    /// Which of G0 and G1 draw DEC's lines, and which of them text goes through.
    lines: [bool; 2],
    set: usize,
    /// The last character, which `REP` repeats.
    last: Option<char>,
    region: Option<Vec<u8>>,
    /// The screen as the synchronized update under way found it.
    complete: Option<Snapshot>,
    /// Its size is that of another viewer's terminal.
    pub(super) guest: bool,
    /// Nothing but text has come yet. So zmx begins with the lines above the screen, if there are any.
    history: bool,
    under: Under,
}

/// What this viewer knows of the lines under the screen of a program that has one of its own.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Under {
    /// No text has come yet.
    Blank,
    /// Nothing: the program had it already, and zmx tells only what is in sight.
    Unknown,
    Known,
}

impl Emulator {
    pub(super) fn new(rows: u16, cols: u16, scrollback: usize, input: InputSender) -> Self {
        Self {
            parser: Parser::new_with_callbacks(rows, cols, scrollback, Host::new(input, scrollback)),
            scrollback,
            scan: Scan::Text,
            sequence: Vec::new(),
            style: Style::default(),
            saved: Style::default(),
            looks: Vec::new(),
            numbers: HashMap::new(),
            lines: [false; 2],
            set: 0,
            last: None,
            region: None,
            complete: None,
            guest: false,
            history: true,
            under: Under::Blank,
        }
    }

    /// Whether the program has just left its own screen for lines that this viewer never got.
    pub(super) fn lacks_lines(&mut self) -> bool {
        let lacks = self.under == Under::Unknown && !self.screen().alternate_screen();
        if lacks {
            self.under = Under::Known;
        }
        lacks
    }

    pub(super) fn screen(&self) -> &Screen {
        self.parser.screen()
    }

    pub(super) fn screen_mut(&mut self) -> &mut Screen {
        self.parser.screen_mut()
    }

    pub(super) fn callbacks(&self) -> &Host {
        self.parser.callbacks()
    }

    /// What the program asks of its keys now.
    pub(super) fn keys(&self) -> KeyModes {
        self.callbacks().modes(self.screen()).keys
    }

    /// The text that the program put on the clipboard since the last call.
    pub(super) fn take_copied(&mut self) -> Copied {
        std::mem::take(&mut self.parser.callbacks_mut().copied)
    }

    pub(super) fn take_signals(&mut self) -> Signals {
        std::mem::take(&mut self.parser.callbacks_mut().signals)
    }

    /// The screen to show: during a synchronized update the one before it, once, and then none.
    pub(super) fn frame(&mut self, now: Instant) -> Option<Snapshot> {
        if self.overdue().is_some_and(|until| now < until) {
            return self.complete.take();
        }
        self.complete = None;
        Some(self.snapshot())
    }

    /// The same for someone who looks once, and takes no frame from the tile.
    pub(super) fn whole(&mut self, now: Instant) -> Option<Snapshot> {
        if self.overdue().is_some_and(|until| now < until) {
            return self.complete.clone();
        }
        Some(self.snapshot())
    }

    pub(super) fn block(&mut self, back: usize) -> Result<(Command, Vec<String>), NoBlock> {
        let text = Tail::read(self.parser.screen_mut(), usize::MAX, self.scrollback).lines;
        self.parser.callbacks().commands.block(back, &text)
    }

    /// The finished command that the row `row` of what shows is of, or without a row the last, if none runs.
    pub(super) fn block_at(&mut self, row: Option<u16>) -> Option<Block> {
        let lines = Lines::read(self.parser.screen_mut());
        self.parser.callbacks().commands.block_at(row, &lines)
    }

    /// When the synchronized update under way stops holding the screen back.
    pub(super) fn overdue(&self) -> Option<Instant> {
        self.callbacks().update.map(|since| since + UPDATE)
    }

    fn snapshot(&mut self) -> Snapshot {
        let screen = self.parser.screen_mut();
        let scrollback = screen.scrollback();
        screen.set_scrollback(usize::MAX);
        let max_scrollback = screen.scrollback();
        screen.set_scrollback(scrollback);
        let (screen, host) = (self.parser.screen(), self.parser.callbacks());
        Snapshot {
            status: Status::Ready,
            screen: Arc::new(VisibleScreen::read(screen, host.modes(screen), &self.looks)),
            cwd: host.cwd.clone(),
            title: host.title.clone(),
            bell: host.bell,
            scrollback,
            max_scrollback,
            guest: self.guest,
        }
    }

    pub(super) fn process(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let ends: fn(&u8) -> bool = match self.scan {
                Scan::Text => |byte| matches!(byte, 0x0e | 0x0f | 0x1b),
                Scan::Command => |byte| matches!(byte, 0x07 | 0x18 | 0x1a | 0x1b),
                Scan::Ignored => |byte| matches!(byte, 0x18 | 0x1a | 0x1b),
                _ => |_| true,
            };
            let end = bytes.iter().position(ends);
            let (run, rest) = bytes.split_at(end.unwrap_or(bytes.len()));
            match self.scan {
                Scan::Text => self.text(run),
                Scan::Command => {
                    if self.sequence.len() + run.len() > STRING_BYTES {
                        // Too long for anything real. The rest of it says nothing alone.
                        self.sequence.truncate(2);
                    }
                    self.sequence.extend(run);
                }
                _ => {}
            }
            let Some((&byte, rest)) = rest.split_first() else { return };
            bytes = rest;
            self.byte(byte);
        }
    }

    fn byte(&mut self, byte: u8) {
        match self.scan {
            Scan::Text => match byte {
                0x1b => self.scan = Scan::Escape,
                _ => self.set = usize::from(byte == 0x0e),
            },
            Scan::Command => {
                self.scan = if byte == 0x1b { Scan::CommandEnd } else { Scan::Text };
                if byte == 0x07 { self.command(true); }
            }
            Scan::CommandEnd if byte == b'\\' => {
                self.scan = Scan::Text;
                self.command(false);
            }
            Scan::CommandEnd => self.escape(byte),
            Scan::Ignored => self.scan = if byte == 0x1b { Scan::Escape } else { Scan::Text },
            Scan::Escape => self.escape(byte),
            Scan::Rest => if byte >= 0x30 { self.scan = Scan::Text },
            Scan::Charset(set) => {
                if let Some(lines) = self.lines.get_mut(set) {
                    *lines = byte == b'0';
                }
                self.scan = Scan::Text;
            }
            Scan::Control => match byte {
                0x18 | 0x1a => self.scan = Scan::Text,
                0x1b => self.scan = Scan::Escape,
                0..=0x1f => self.parser.process(&[byte]),
                0x20..=0x3f => if self.sequence.len() < SEQUENCE_BYTES { self.sequence.push(byte) },
                0x40..=0x7e => {
                    self.scan = Scan::Text;
                    let mut sequence = std::mem::take(&mut self.sequence);
                    self.control(&mut sequence, byte);
                    self.sequence = sequence;
                }
                _ => {}
            },
        }
    }

    fn text(&mut self, run: &[u8]) {
        if run.is_empty() {
            return;
        }
        if self.under == Under::Blank {
            self.under = if self.screen().alternate_screen() { Under::Unknown } else { Under::Known };
        }
        let Some(end) = run.iter().rposition(|&byte| byte >= b' ' && byte != 0x7f) else {
            return self.parser.process(run);
        };
        if self.lines[self.set] {
            let drawn: String = String::from_utf8_lossy(run).chars().map(drawn).collect();
            self.last = drawn.chars().rfind(|ch| !ch.is_control());
            return self.parser.process(drawn.as_bytes());
        }
        let start = run[..=end].iter().rposition(|&byte| byte & 0xc0 != 0x80).unwrap_or(end);
        if let Some(ch) = std::str::from_utf8(&run[start..=end]).ok().and_then(|text| text.chars().next()) {
            self.last = Some(ch);
        }
        self.parser.process(run);
    }

    fn escape(&mut self, byte: u8) {
        self.scan = match byte {
            0x1b => Scan::Escape,
            b'[' | b']' => {
                self.sequence.clear();
                self.sequence.extend([0x1b, byte]);
                if byte == b'[' { Scan::Control } else { Scan::Command }
            }
            b'P' | b'X' | b'^' | b'_' => Scan::Ignored,
            b'(' => Scan::Charset(0),
            b')' => Scan::Charset(1),
            b' '..=b'/' => Scan::Rest,
            0..=0x1f => {
                self.parser.process(&[byte]);
                if matches!(byte, 0x18 | 0x1a) { Scan::Text } else { Scan::Escape }
            }
            _ => {
                match byte {
                    b'7' => self.saved = self.style.clone(),
                    b'8' => self.style = self.saved.clone(),
                    b'c' => {
                        (self.style, self.saved) = Default::default();
                        (self.lines, self.set, self.last, self.region) = Default::default();
                        self.parser.callbacks_mut().reset();
                    }
                    _ => {}
                }
                self.parser.process(&[0x1b, byte]);
                Scan::Text
            }
        };
    }

    /// Takes a whole control sequence: `sequence` is all but its last byte.
    fn control(&mut self, sequence: &mut Vec<u8>, mut last: u8) {
        let body = &sequence[2..];
        let private = body.first().is_some_and(|byte| (b'<'..=b'?').contains(byte));
        let mut restore = false;
        if self.history && last != b'm' {
            self.history = false;
            if last == b'J' && body == b"2" {
                // zmx clears the screen after them, for what the screen shows. The last of them are
                // still on it.
                let (row, _) = self.screen().cursor_position();
                self.parser.process(format!("\x1b[{}S", row + 1).as_bytes());
            }
        }
        if private {
            if body[0] == b'?' && matches!(last, b'h' | b'l') {
                for mode in body[1..].split(|&byte| byte == b';').map(number) {
                    match mode {
                        1049 if last == b'h' => self.saved = self.style.clone(),
                        1049 => restore = true,
                        2026 => self.synchronize(last == b'h'),
                        _ => {}
                    }
                }
            }
        } else if body.last().is_none_or(|byte| *byte >= b'0') {
            match last {
                b'm' => {
                    let was = self.style.marked();
                    if !self.style.apply(body) || was || self.style.marked() {
                        return self.restyle();
                    }
                }
                b'b' => {
                    let (rows, cols) = self.screen().size();
                    let count = usize::from(number(body).max(1)).min(usize::from(rows) * usize::from(cols));
                    if let Some(last) = self.last {
                        self.parser.process(last.to_string().repeat(count).as_bytes());
                    }
                    return;
                }
                b'Z' => {
                    let stops = number(body).max(1);
                    let (_, col) = self.screen().cursor_position();
                    let to = (col.div_ceil(8).saturating_sub(stops)) * 8 + 1;
                    return self.parser.process(format!("\x1b[{to}G").as_bytes());
                }
                b'J' if body == b"3" => return self.forget_history(),
                b's' if body.is_empty() => return self.escape(b'7'),
                b'u' if body.is_empty() => return self.escape(b'8'),
                b'r' => self.region = Some(body.to_vec()),
                // The same as sequences that `vt100` knows.
                b'f' => last = b'H',
                b'`' => last = b'G',
                b'a' => last = b'C',
                b'e' => last = b'B',
                _ => {}
            }
        }
        sequence.push(last);
        self.parser.process(sequence);
        if restore {
            self.style = self.saved.clone();
        }
    }

    /// Takes a whole OSC string, which ended with `BEL` or with `ST`.
    fn command(&mut self, bel: bool) {
        if let Some(link) = self.sequence[2..].strip_prefix(b"8;") {
            let uri = link.iter().position(|&byte| byte == b';').map_or(&[][..], |at| &link[at + 1..]);
            let uri = std::str::from_utf8(uri).ok()
                .filter(|uri| !uri.is_empty() && uri.len() <= LINK_BYTES && !uri.contains(char::is_control));
            if self.style.link.as_deref() != uri {
                self.style.link = uri.map(Arc::from);
                self.restyle();
            }
        } else if !self.parser.callbacks_mut().notification(&self.sequence[2..]) {
            self.parser.callbacks_mut().bel = bel;
            self.sequence.push(0x07);
            self.parser.process(&self.sequence);
        }
        self.sequence.clear();
        self.sequence.shrink_to(SEQUENCE_BYTES);
    }

    /// Has `vt100` draw what comes next in the style as it is now.
    fn restyle(&mut self) {
        let fg = if self.style.marked() { self.number() } else { self.style.fg };
        let mut out = String::with_capacity(64);
        self.style.write(fg, &mut out);
        self.parser.process(out.as_bytes());
    }

    fn number(&mut self) -> Color {
        let style = &self.style;
        let look = Look {
            fg: style.fg,
            line: style.line,
            line_color: style.line_color,
            strike: style.strike,
            hidden: style.hidden,
            dim: style.dim,
            link: style.link.clone(),
        };
        let number = if let Some(&number) = self.numbers.get(&look) {
            number
        } else if self.looks.len() < LOOKS {
            let number = self.looks.len() as u16;
            self.looks.push(look.clone());
            self.numbers.insert(look, number);
            number
        } else {
            return style.fg;
        };
        let [high, low] = number.to_be_bytes();
        Color::Rgb(MARK, high, low)
    }

    /// A synchronized update begins or ends. What the screen shows as one begins is whole, and it
    /// is kept for a frame that comes due before the update ends.
    fn synchronize(&mut self, begins: bool) {
        if !begins {
            self.parser.callbacks_mut().update = None;
        } else if self.callbacks().update.is_none() {
            self.complete = Some(self.snapshot());
            self.parser.callbacks_mut().update = Some(Instant::now());
        }
    }

    /// Gives the screen another size. Its lines wrap anew, and the cursor and the part of the
    /// history in view stay at their text. `vt100` would cut off what does not fit, so that text
    /// would be gone once a tile that was zoomed or made smaller is as it was.
    pub(super) fn resize(&mut self, rows: u16, cols: u16) {
        let screen = self.parser.screen();
        let (height, width) = screen.size();
        if (height, width) == (rows, cols) {
            return;
        }
        let mut modes = screen.input_mode_formatted();
        if screen.hide_cursor() {
            modes.extend(b"\x1b[?25l");
        }
        if screen.alternate_screen() {
            // Its program draws it anew, and shows until then what fits. Leaving it shows the
            // lines under it.
            let (row, col) = screen.cursor_position();
            modes.extend(b"\x1b[?1049h");
            for (row, text) in screen.rows_formatted(0, cols).take(rows.into()).enumerate() {
                modes.extend(format!("\x1b[m\x1b[{}H", row + 1).bytes());
                modes.extend(text);
            }
            modes.extend(format!("\x1b[m\x1b[{};{}H", row + 1, col + 1).bytes());
            self.parser.process(b"\x1b[?47l");
        }

        let screen = self.parser.screen_mut();
        let viewed = screen.scrollback();
        let (row, col) = screen.cursor_position();
        screen.set_scrollback(0);
        let used = (row + 1..height).rev().find(|&row| {
            (0..width).any(|col| screen.cell(row, col).is_some_and(|cell| cell.has_contents() || cell.bgcolor() != Color::Default))
        }).unwrap_or(row);
        screen.set_scrollback(usize::MAX);
        let above = screen.scrollback();
        let (cursor, last) = (above + usize::from(row), above + usize::from(used));

        // Where the next character goes, in rows from the first line of all, and where the row at
        // the top of the screen, the one at the top of the view and the cursor went.
        let mut at = (0, 0);
        let (mut top, mut view, mut here) = (0, 0, at);
        let mut next = Parser::new_with_callbacks(rows, cols, self.scrollback, Host::new(self.parser.callbacks().input.clone(), self.scrollback));
        let screen = self.parser.screen_mut();
        let mut text = String::new();
        let mut drawn = (Color::Default, Color::Default, [false; 5]);
        for line in 0..=last {
            let first = (line - line % usize::from(height)).min(above);
            screen.set_scrollback(above - first);
            let row = (line - first) as u16;
            if line == above {
                top = at.0;
            }
            if line == above - viewed {
                view = at.0;
            }
            let cells = |col| screen.cell(row, col);
            let written = (0..width).rev().find(|&col| cells(col).is_some_and(vt100::Cell::has_contents)).map_or(0, |col| col + 1);
            let end = if line == cursor { written.max(col.min(width)) } else { written };
            let mut style = |cell: &vt100::Cell, text: &mut String| {
                let wanted = (cell.fgcolor(), cell.bgcolor(), [cell.bold(), cell.dim(), cell.italic(), cell.underline(), cell.inverse()]);
                if wanted != drawn {
                    drawn = wanted;
                    let (fg, bg, [bold, dim, italic, underline, inverse]) = wanted;
                    let line = if underline { Line::Single } else { Line::None };
                    Style { bg, bold, dim, italic, inverse, line, ..Style::default() }.write(fg, text);
                }
            };
            for (n, cell) in (0..end).filter_map(|n| Some((n, cells(n)?))).filter(|(_, cell)| !cell.is_wide_continuation()) {
                let wide = if cell.is_wide() { 2 } else { 1 };
                if at.1 + wide > cols {
                    at = (at.0 + 1, 0);
                }
                if line == cursor && n <= col {
                    here = at;
                }
                at.1 += wide;
                style(cell, &mut text);
                text.push_str(if cell.has_contents() { cell.contents() } else { " " });
            }
            if line == cursor && col >= end {
                here = at;
            }
            if !screen.row_wrapped(row) {
                // A bar goes on to the end of its row in whatever width.
                if let Some(cell) = cells(width - 1).filter(|cell| written < width && at.1 < cols && cell.bgcolor() != Color::Default) {
                    style(cell, &mut text);
                    text.push_str("\x1b[K");
                }
                if line < last {
                    text.push_str("\r\n");
                    at = (at.0 + 1, 0);
                }
            }
            next.process(text.as_bytes());
            text.clear();
        }

        // Lines under free rows stay under what is above them, and else the last one is in sight.
        let (rows, lines) = (usize::from(rows), at.0 + 1);
        let free = if used + 1 < height { rows.saturating_sub(lines - top) } else { 0 };
        let gone = (lines + free).saturating_sub(rows);
        text.push_str("\x1b[m");
        text.extend(std::iter::repeat_n("\r\n", free));
        let _ = write!(text, "\x1b[{};{}H\x1b7", here.0.saturating_sub(gone) + 1, here.1 + 1);
        next.process(text.as_bytes());
        next.screen_mut().set_scrollback(if viewed == 0 { 0 } else { gone.saturating_sub(view) });
        next.process(&modes);
        std::mem::swap(self.parser.callbacks_mut(), next.callbacks_mut());
        self.parser = next;
        self.region = None;
        self.restyle();
    }

    /// Drops the lines above the screen. `vt100` cannot, so a new one takes the screen over.
    fn forget_history(&mut self) {
        if self.screen().alternate_screen() {
            return;
        }
        let (rows, cols) = self.screen().size();
        self.screen_mut().set_scrollback(0);
        let screen = self.screen().state_formatted();
        let (row, col) = self.screen().cursor_position();
        let host = Host::new(self.callbacks().input.clone(), self.scrollback);
        let host = std::mem::replace(self.parser.callbacks_mut(), host);
        self.parser = Parser::new_with_callbacks(rows, cols, self.scrollback, host);
        self.parser.process(&screen);
        if let Some(region) = &self.region {
            let region = [b"\x1b[", region.as_slice(), b"r"].concat();
            self.parser.process(&region);
            self.parser.process(format!("\x1b[{};{}H", row + 1, col + 1).as_bytes());
        }
        self.saved = Style::default();
        self.restyle();
    }
}

/// A character of DEC's line drawing set, which `tmux` and `ncurses` draw boxes with.
fn drawn(ch: char) -> char {
    const SET: &str = "◆▒␉␌␍␊°±␤␋┘┐┌└┼⎺⎻─⎼⎽├┤┴┬│≤≥π≠£·";
    match ch {
        '`'..='~' => SET.chars().nth(ch as usize - '`' as usize).unwrap_or(ch),
        ch => ch,
    }
}

/// What a program put on the clipboard, and on the selection that a middle click pastes.
#[derive(Default)]
pub(crate) struct Copied {
    pub(crate) clipboard: Option<String>,
    pub(crate) primary: Option<String>,
}

impl Copied {
    pub(super) fn is_empty(&self) -> bool {
        self.clipboard.is_none() && self.primary.is_none()
    }

    pub(super) fn merge(&mut self, later: Self) {
        self.clipboard = later.clipboard.or(self.clipboard.take());
        self.primary = later.primary.or(self.primary.take());
    }
}

/// What a program has set that its tile follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Modes {
    pub(crate) keys: KeyModes,
    /// It wants to know when its tile gets and loses the keys.
    pub(crate) focus: bool,
    /// Its cursor, if it is not the user's own.
    pub(crate) cursor: Option<Cursor>,
    /// The wheel moves its cursor, as it has the whole screen and no mouse.
    pub(crate) wheel_arrows: bool,
    /// It has the whole screen, which shows what was there before once it ends.
    pub(crate) alternate: bool,
}

/// The kitty keyboard flags that a program pushed, last first out. Each screen has its own.
#[derive(Default)]
struct Flags(Vec<u8>);

impl Flags {
    const DEPTH: usize = 16;

    fn now(&self) -> u8 {
        self.0.last().copied().unwrap_or(0)
    }

    fn push(&mut self, flags: u8) {
        if self.0.len() == Self::DEPTH {
            self.0.remove(0);
        }
        self.0.push(flags);
    }

    fn set(&mut self, flags: u8) {
        self.0.pop();
        self.0.push(flags);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Signal {
    Bell(Option<String>),
    Notice(String),
    Prompt,
    Command(String),
}

#[derive(Default)]
pub(super) struct Signals(std::collections::VecDeque<(Instant, Signal)>);

impl Signals {
    const MAX: usize = 16;

    fn push(&mut self, at: Instant, signal: Signal) {
        if self.0.back().is_some_and(|(_, last)| *last == signal) {
            return;
        }
        if self.0.len() == Self::MAX { self.0.pop_front(); }
        self.0.push_back((at, signal));
    }

    pub(super) fn merge(&mut self, other: Self) {
        for (at, signal) in other.0 { self.push(at, signal); }
    }

    pub(super) fn is_empty(&self) -> bool { self.0.is_empty() }

    pub(super) fn into_events(self) -> impl Iterator<Item = (Instant, Signal)> { self.0.into_iter() }
}

pub(super) struct Host {
    input: InputSender,
    pub(super) cwd: Option<Arc<str>>,
    title: Option<Arc<str>>,
    bell: Option<Instant>,
    signals: Signals,
    last_command: Option<Instant>,
    copied: Copied,
    kitty: [Flags; 2],
    modify_other: bool,
    focus: bool,
    cursor: Option<Cursor>,
    wheel_arrows: bool,
    /// When the synchronized update under way began.
    update: Option<Instant>,
    /// The OSC string at hand ended with `BEL`, and so does its answer.
    bel: bool,
    commands: Commands,
    /// How many rows the terminal keeps above its screen.
    history: usize,
}

impl Host {
    fn new(input: InputSender, history: usize) -> Self {
        Self {
            input,
            commands: Commands::default(),
            history,
            cwd: None,
            title: None,
            bell: None,
            signals: Signals::default(),
            last_command: None,
            copied: Copied::default(),
            kitty: Default::default(),
            modify_other: false,
            focus: false,
            cursor: None,
            wheel_arrows: true,
            update: None,
            bel: false,
        }
    }

    pub(super) fn reply(&self, bytes: impl FnOnce() -> Vec<u8>) {
        self.input.reply(bytes);
    }

    /// Back to how a program finds a terminal, with what the terminal knows of it.
    fn reset(&mut self) {
        let fresh = Self::new(self.input.clone(), self.history);
        *self = Self {
            cwd: self.cwd.take(),
            title: self.title.take(),
            bell: self.bell,
            signals: std::mem::take(&mut self.signals),
            last_command: self.last_command,
            copied: std::mem::take(&mut self.copied),
            commands: std::mem::take(&mut self.commands),
            ..fresh
        };
    }

    fn notification(&mut self, bytes: &[u8]) -> bool {
        let (title, body) = if let Some(body) = bytes.strip_prefix(b"9;") {
            // OSC 9;4 and the other ConEmu operations are not notifications.
            if let Some(op) = body.iter().position(|&byte| byte == b';').map(|at| &body[..at])
                && matches!(op, b"1" | b"2" | b"3" | b"4" | b"5" | b"6" | b"7" | b"8" | b"9" | b"10" | b"11")
            {
                return true;
            }
            (&[][..], body)
        } else if let Some(parts) = bytes.strip_prefix(b"777;notify;") {
            let Some(at) = parts.iter().position(|&byte| byte == b';') else { return true };
            (&parts[..at], &parts[at + 1..])
        } else {
            return false;
        };
        if title.len() + body.len() <= NOTICE_BYTES
            && let (Ok(title), Ok(body)) = (std::str::from_utf8(title), std::str::from_utf8(body))
        {
            let message = match (title.trim(), body.trim()) {
                ("", "") => "Notification".to_owned(),
                ("", text) | (text, "") => text.to_owned(),
                (title, body) => format!("{title}: {body}"),
            };
            self.signals.push(Instant::now(), Signal::Notice(message));
        }
        true
    }

    fn modes(&self, screen: &Screen) -> Modes {
        let alternate = screen.alternate_screen();
        Modes {
            keys: KeyModes {
                cursor: screen.application_cursor(),
                modify_other: self.modify_other,
                kitty: self.kitty[usize::from(alternate)].now(),
            },
            focus: self.focus,
            cursor: self.cursor,
            wheel_arrows: self.wheel_arrows && alternate
                && screen.mouse_protocol_mode() == vt100::MouseProtocolMode::None,
            alternate,
        }
    }

    /// DECRQM's answer for a private mode: 1 set, 2 reset, 0 not known.
    fn mode(&self, screen: &Screen, mode: u16) -> u8 {
        use vt100::{MouseProtocolEncoding as Encoding, MouseProtocolMode as Mouse};
        let mouse = screen.mouse_protocol_mode();
        let on = match mode {
            1 => screen.application_cursor(),
            9 => mouse == Mouse::Press,
            25 => !screen.hide_cursor(),
            47 | 1049 => screen.alternate_screen(),
            1000 => mouse == Mouse::PressRelease,
            1002 => mouse == Mouse::ButtonMotion,
            1003 => mouse == Mouse::AnyMotion,
            1004 => self.focus,
            1005 => screen.mouse_protocol_encoding() == Encoding::Utf8,
            1006 => screen.mouse_protocol_encoding() == Encoding::Sgr,
            1007 => self.wheel_arrows,
            2004 => screen.bracketed_paste(),
            2026 => self.update.is_some(),
            _ => return 0,
        };
        if on { 1 } else { 2 }
    }

    /// Answers each of an OSC string's color queries, in one reply.
    fn colors(&self, queries: impl Iterator<Item = (String, u32)>) {
        let end = if self.bel { "\x07" } else { "\x1b\\" };
        let mut answer = String::new();
        for (name, color) in queries {
            let [_, r, g, b] = palette::resolve(color).to_be_bytes();
            let _ = write!(answer, "\x1b]{name};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{end}");
        }
        if !answer.is_empty() {
            self.reply(|| answer.into_bytes());
        }
    }
}

/// What a program's `title` says. A shell's, which says where it is, is the name of the folder.
fn title_of(title: &str) -> Option<&str> {
    let title = title.trim();
    let place = title.split_once(':').filter(|(who, _)| who.contains('@') && !who.contains(char::is_whitespace));
    let path = place.map_or(title, |(_, path)| path.trim_start());
    let title = if path.starts_with(['/', '~']) { path.trim_end_matches('/').rsplit('/').next()? } else { title };
    (!title.is_empty()).then_some(title)
}

impl vt100::Callbacks for Host {
    fn audible_bell(&mut self, _: &mut Screen) {
        let at = Instant::now();
        self.bell = Some(at);
        let recent = self.last_command.filter(|finished| at.duration_since(*finished) <= Duration::from_secs(5))
            .and_then(|_| self.commands.last()?.short_name());
        self.signals.push(at, Signal::Bell(recent));
    }

    fn set_window_title(&mut self, _: &mut Screen, title: &[u8]) {
        let title = String::from_utf8_lossy(title);
        let title = title_of(&title);
        if self.title.as_deref() != title {
            self.title = title.map(Arc::from);
        }
    }

    /// OSC 52. A program may only write: what the clipboard holds is not its own.
    fn copy_to_clipboard(&mut self, _: &mut Screen, selections: &[u8], data: &[u8]) {
        const BASE64: GeneralPurpose = GeneralPurpose::new(
            &alphabet::STANDARD,
            GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
        );
        if !settings::get().terminal.clipboard_write {
            return;
        }
        let Some(text) = BASE64.decode(data).ok().and_then(|bytes| String::from_utf8(bytes).ok())
            .filter(|text| !text.is_empty()) else { return };
        let primary = |selection: &u8| matches!(selection, b'p' | b's' | b'q');
        if selections.iter().any(primary) {
            self.copied.primary = Some(text.clone());
        }
        if selections.is_empty() || !selections.iter().all(primary) {
            self.copied.clipboard = Some(text);
        }
    }

    fn unhandled_osc(&mut self, screen: &mut Screen, params: &[&[u8]]) {
        match params {
            [b"133", mark, params @ ..] => {
                let finished = self.commands.mark(screen, mark, params, self.history);
                if finished {
                    let at = Instant::now();
                    self.last_command = Some(at);
                    if self.commands.at_prompt()
                        && let Some(command) = self.commands.last().filter(|command| command.took >= Duration::from_secs(30))
                    {
                        self.signals.push(at, Signal::Command(command.notice()));
                    }
                }
                if *mark == b"A" && self.commands.at_prompt() {
                    self.signals.push(Instant::now(), Signal::Prompt);
                }
            }
            [b"7", url] => {
                if let Some(path) = url_path(url)
                    && self.cwd.as_deref() != Some(path.as_ref())
                {
                    self.cwd = Some(Arc::from(path.as_ref()));
                }
            }
            [b"4", pairs @ ..] => {
                let colors = settings::get().terminal_colors.clone();
                self.colors(pairs.as_chunks().0.iter().filter(|[_, query]| *query == b"?").filter_map(|[n, _]| {
                    let n = u8::try_from(number(n)).ok()?;
                    Some((format!("4;{n}"), colors.color(Color::Idx(n), 0)))
                }));
            }
            // Further queries in the string are for the colors after it.
            [first @ (b"10" | b"11" | b"12"), queries @ ..] => {
                let colors = settings::get().terminal_colors.clone();
                let colors = [colors.ink, colors.paper, colors.cursor].into_iter().zip(10..)
                    .skip(usize::from(number(first) - 10));
                self.colors(queries.iter().zip(colors).filter(|(query, _)| **query == b"?")
                    .map(|(_, (color, n))| (n.to_string(), color)));
            }
            _ => {}
        }
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut Screen,
        first: Option<u8>,
        second: Option<u8>,
        params: &[&[u16]],
        command: char,
    ) {
        let param = |at: usize| params.get(at).and_then(|param| param.first()).copied().unwrap_or(0);
        match (first, second, command) {
            (None, None, 'c') if param(0) == 0 => self.reply(|| {
                if settings::get().terminal.clipboard_write { DA1_CLIPBOARD } else { DA1_REPLY }.to_vec()
            }),
            (Some(b'>'), None, 'c') if param(0) == 0 => self.reply(|| DA2_REPLY.to_vec()),
            (Some(b'='), None, 'c') if param(0) == 0 => self.reply(|| b"\x1bP!|00000000\x1b\\".to_vec()),
            (Some(b'>'), None, 'q') if param(0) == 0 => {
                self.reply(|| concat!("\x1bP>|easl-desktop ", env!("CARGO_PKG_VERSION"), "\x1b\\").into());
            }
            (None, None, 'n') if param(0) == 5 => self.reply(|| b"\x1b[0n".to_vec()),
            (None, None, 'n') if param(0) == 6 => self.reply(|| {
                let (row, col) = screen.cursor_position();
                let (_, cols) = screen.size();
                format!("\x1b[{};{}R", row + 1, col.min(cols - 1) + 1).into_bytes()
            }),
            (None, None, 't') if param(0) == 18 => self.reply(|| {
                let (rows, cols) = screen.size();
                format!("\x1b[8;{rows};{cols}t").into_bytes()
            }),
            // Whether the colors are dark, 1, or light, 2.
            (Some(b'?'), None, 'n') if param(0) == 996 => self.reply(|| {
                let paper = palette::resolve(settings::get().terminal_colors.paper);
                let [_, r, g, b] = paper.to_be_bytes().map(u32::from);
                let light = r + g + b > 3 * 0x80;
                format!("\x1b[?997;{}n", 1 + u8::from(light)).into_bytes()
            }),
            (Some(b'?'), Some(b'$'), 'p') => self.reply(|| {
                let mode = param(0);
                format!("\x1b[?{mode};{}$y", self.mode(screen, mode)).into_bytes()
            }),
            (Some(b'?'), None, 'h' | 'l') => {
                let on = command == 'h';
                for mode in params.iter().filter_map(|param| param.first()) {
                    match mode {
                        1004 => self.focus = on,
                        1007 => self.wheel_arrows = on,
                        _ => {}
                    }
                }
            }
            (Some(b' '), None, 'q') => self.cursor = match param(0) {
                1 | 2 => Some(Cursor::Block),
                3 | 4 => Some(Cursor::Underline),
                5 | 6 => Some(Cursor::Bar),
                _ => None,
            },
            (Some(b'>'), None, 'm') if matches!(param(0), 0 | 4) => self.modify_other = param(1) == 2,
            (Some(b'>'), None, 'n') if param(0) == 4 => self.modify_other = false,
            (Some(kind @ (b'?' | b'>' | b'<' | b'=')), None, 'u') => {
                let stack = &mut self.kitty[usize::from(screen.alternate_screen())];
                let flags = (param(0) & 0x1f) as u8;
                match kind {
                    b'?' => {
                        let flags = stack.now();
                        self.reply(|| format!("\x1b[?{flags}u").into_bytes());
                    }
                    b'>' => stack.push(flags),
                    b'<' => {
                        let left = stack.0.len().saturating_sub(param(0).max(1).into());
                        stack.0.truncate(left);
                    }
                    _ => stack.set(match param(1) {
                        2 => stack.now() | flags,
                        3 => stack.now() & !flags,
                        _ => flags,
                    }),
                }
            }
            _ => {}
        }
    }
}

/// The path that a `file://` address names.
pub(crate) fn url_path(url: &[u8]) -> Option<Cow<'_, str>> {
    let rest = url.strip_prefix(b"file://")?;
    let path = &rest[rest.iter().position(|&byte| byte == b'/')?..];
    let path: Cow<'_, str> = if path.contains(&b'%') {
        let mut decoded = Vec::with_capacity(path.len());
        let mut chars = path.iter().copied();
        while let Some(byte) = chars.next() {
            decoded.push(if byte == b'%' {
                let hi = (chars.next()? as char).to_digit(16)?;
                let lo = (chars.next()? as char).to_digit(16)?;
                (hi * 16 + lo) as u8
            } else {
                byte
            });
        }
        String::from_utf8(decoded).ok()?.into()
    } else {
        std::str::from_utf8(path).ok()?.into()
    };
    (!path.chars().any(char::is_control)).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::{super::{InputReceiver, input_channel}, *};

    fn terminal() -> (Emulator, InputReceiver) {
        let (input, sent) = input_channel();
        (Emulator::new(4, 20, 50, input), sent)
    }

    fn sent(sent: &InputReceiver) -> String {
        String::from_utf8(std::iter::from_fn(|| sent.try_recv()).flatten().collect()).unwrap()
    }

    #[test]
    fn a_fragmented_osc_keeps_its_message_and_its_terminator_is_not_a_bell() {
        let mut term = after("\x1b]9;Ready; details\x07\x1b]9;4;1;50\x07\x1b]777;notify;aider;waiting; retry\x1b");
        assert_eq!(term.take_signals().into_events().map(|(_, signal)| signal).collect::<Vec<_>>(),
            [Signal::Notice("Ready; details".into())]);
        term.process(b"\\\x1b]9;cancelled\x18\x07");
        assert_eq!(term.take_signals().into_events().map(|(_, signal)| signal).collect::<Vec<_>>(),
            [Signal::Notice("aider: waiting; retry".into()), Signal::Bell(None)]);
    }

    #[test]
    fn a_viewer_that_came_while_a_program_had_its_own_screen_lacks_the_lines_under_it() {
        for (attached, lacks) in [("\x1b[?1h\x1b[?1049h\x1b[?2004hother\x1b[1;6H", true), ("hi\x1b[2;1H\x1b[0m\x1b[?1049hother", false)] {
            let (mut terminal, _) = terminal();
            terminal.process(attached.as_bytes());
            assert!(!terminal.lacks_lines());
            terminal.process(b"\x1b[?1049lback");
            assert_eq!([(); 2].map(|()| terminal.lacks_lines()), [lacks, false], "{attached:?}");
        }
    }

    /// What a terminal answers to `bytes`, which may come in one read or in many.
    fn answers(bytes: &str) -> String {
        let (mut whole, answered) = terminal();
        whole.process(bytes.as_bytes());
        let answer = sent(&answered);
        let (mut cut, answered) = terminal();
        for byte in bytes.bytes() {
            cut.process(&[byte]);
        }
        assert_eq!(sent(&answered), answer, "{bytes:?} in single bytes");
        answer
    }

    fn after(bytes: &str) -> Emulator {
        let (mut terminal, _) = terminal();
        terminal.process(bytes.as_bytes());
        terminal
    }

    fn shown(terminal: &mut Emulator) -> Arc<VisibleScreen> {
        terminal.snapshot().screen
    }

    #[test]
    fn an_attachment_has_all_lines_of_the_session_once() {
        // As zmx 0.8.1 sends them: those above the screen, a clear, the screen and the modes.
        let lines = |from: usize, to: usize| (from..to).map(|n| format!("\x1b[32mline {n}\x1b[0m")).collect::<Vec<_>>().join("\r\n");
        for above in [1, 3, 4, 5, 30] {
            let dump = format!("{}\x1b[2J\x1b[H\x1b[0m{}\x1b[?2004h\x1b[4;8H", lines(0, above), lines(above, above + 4));
            for size in [1, 7, dump.len()] {
                let mut terminal = terminal().0;
                for read in dump.as_bytes().chunks(size) {
                    terminal.process(read);
                }
                // What a program clears later is gone.
                terminal.process(b"\r\nnext\x1b[H\x1b[2Jlast");
                let all = Tail::read(terminal.screen_mut(), usize::MAX, 50).lines;
                let expected: Vec<_> = (0..=above).map(|n| format!("line {n}")).chain(["last".into()]).collect();
                assert_eq!(all, expected, "{above} lines in reads of {size}");
            }
        }
    }

    #[test]
    fn a_program_hears_what_the_terminal_is() {
        for (query, answer) in [
            ("\x1b[c", "\x1b[?62;22;52c"),
            ("\x1b[0c", "\x1b[?62;22;52c"),
            ("\x1b[>c", "\x1b[>1;2500;0c"),
            ("\x1b[=c", "\x1bP!|00000000\x1b\\"),
            ("\x1b[>q", concat!("\x1bP>|easl-desktop ", env!("CARGO_PKG_VERSION"), "\x1b\\")),
            ("\x1b[5n", "\x1b[0n"),
            ("ab\r\nc\x1b[6n", "\x1b[2;2R"),
            ("\x1b[18t", "\x1b[8;4;20t"),
            ("\x1b[?2004h\x1b[?2004$p", "\x1b[?2004;1$y"),
            ("\x1b[?2026$p\x1b[?2026h\x1b[?2026$p", "\x1b[?2026;2$y\x1b[?2026;1$y"),
            ("\x1b[?1004h\x1b[?1004$p\x1b[?1003$p", "\x1b[?1004;1$y\x1b[?1003;2$y"),
            ("\x1b[?7777$p", "\x1b[?7777;0$y"),
            // Its own answers, sent back to it, are no questions.
            ("\x1b[?62;22;52c\x1b[2;2R\x1b[0n", ""),
        ] {
            assert_eq!(answers(query), answer, "{query:?}");
        }
    }

    #[test]
    fn color_queries_are_answered_and_end_as_they_did() {
        let color = |color: u32| {
            let [_, r, g, b] = palette::resolve(color).to_be_bytes();
            format!("rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}")
        };
        let (ink, tile) = (color(palette::INK), color(palette::TILE));
        assert_eq!(answers("\x1b]10;?\x1b\\"), format!("\x1b]10;{ink}\x1b\\"));
        assert_eq!(answers("\x1b]11;?\x07"), format!("\x1b]11;{tile}\x07"));
        assert_eq!(answers("\x1b]10;?;?\x07"), format!("\x1b]10;{ink}\x07\x1b]11;{tile}\x07"));
        let (red, cube) = (color(palette::ANSI[1]), color(0x0000ff));
        assert_eq!(answers("\x1b]4;1;?;21;?\x07"), format!("\x1b]4;1;{red}\x07\x1b]4;21;{cube}\x07"));
        assert_eq!(answers("\x1b]11;#ffffff\x07\x1b]4;1;#ffffff\x07\x1b]4;300;?\x07"), "");
    }

    #[test]
    fn a_program_may_write_the_clipboard_and_never_read_it() {
        for (command, clipboard, primary) in [
            ("\x1b]52;c;aMOpDQo=\x07", Some("hé\r\n"), None),
            ("\x1b]52;;aGk\x1b\\", Some("hi"), None),
            ("\x1b]52;p;aGk=\x07", None, Some("hi")),
            ("\x1b]52;pc;aGk=\x07", Some("hi"), Some("hi")),
            ("\x1b]52;c;?\x07", None, None),
            ("\x1b]52;c;not base64\x07", None, None),
            ("\x1b]52;c;aGk=\x07\x1b]52;c;eW8=\x07", Some("yo"), None),
        ] {
            let copied = after(command).take_copied();
            assert_eq!((copied.clipboard.as_deref(), copied.primary.as_deref()), (clipboard, primary), "{command:?}");
            assert_eq!(answers(command), "", "{command:?}");
        }
        let long = "a".repeat(300_000);
        let encoded = GeneralPurpose::new(&alphabet::STANDARD, GeneralPurposeConfig::new()).encode(&long);
        assert_eq!(after(&format!("\x1b]52;c;{encoded}\x07")).take_copied().clipboard, Some(long));
    }

    #[test]
    fn the_kitty_keyboard_flags_stack_up_on_each_screen_of_its_own() {
        let mut said = String::new();
        for (step, flags) in [
            ("", 0),
            ("\x1b[>1u", 1),
            ("\x1b[>5u", 5),
            ("\x1b[=8;2u", 13),
            ("\x1b[=1;3u", 12),
            ("\x1b[=2u", 2),
            ("\x1b[?1049h", 0),
            ("\x1b[>31u", 31),
            ("\x1b[?1049l", 2),
            ("\x1b[<u", 1),
            ("\x1b[<9u", 0),
            ("\x1b[>1u\x1bc", 0),
        ] {
            said += step;
            assert_eq!(answers(&format!("{said}\x1b[?u")), format!("\x1b[?{flags}u"), "after {step:?}");
        }
    }

    #[test]
    fn modes_of_the_keys_the_cursor_and_the_wheel_follow_the_program() {
        let modes = |bytes: &str| shown(&mut after(bytes)).modes;
        assert!(modes("\x1b[>4;2m").keys.modify_other);
        for off in ["\x1b[>4;1m", "\x1b[>4;2m\x1b[>4m", "\x1b[>4;2m\x1b[>4;0m", "\x1b[>4;2m\x1b[>4n", "\x1b[>4;2m\x1bc"] {
            assert!(!modes(off).keys.modify_other, "{off:?}");
        }
        for (style, cursor) in [
            ("\x1b[1 q", Some(Cursor::Block)), ("\x1b[2 q", Some(Cursor::Block)),
            ("\x1b[3 q", Some(Cursor::Underline)), ("\x1b[4 q", Some(Cursor::Underline)),
            ("\x1b[5 q", Some(Cursor::Bar)), ("\x1b[6 q", Some(Cursor::Bar)),
            ("\x1b[6 q\x1b[0 q", None), ("\x1b[6 q\x1b[ q", None), ("\x1b[6 q\x1bc", None),
        ] {
            assert_eq!(modes(style).cursor, cursor, "{style:?}");
        }
        assert!(modes("\x1b[?1;1004h").keys.cursor && modes("\x1b[?1;1004h").focus);
        assert!(!modes("\x1b[?1004h\x1b[?1004l").focus);
        assert!(!modes("").wheel_arrows, "the wheel scrolls the history of a shell");
        assert!(modes("\x1b[?1049h").wheel_arrows);
        assert!(!modes("\x1b[?1049h\x1b[?1000h").wheel_arrows && !modes("\x1b[?1049h\x1b[?1007l").wheel_arrows);
    }

    #[test]
    fn styles_that_a_cell_cannot_keep_stay_with_their_text() {
        let cell = |bytes: &str| {
            let screen = shown(&mut after(bytes));
            let cell = screen.cell(0, 0).unwrap().clone();
            let look = screen.look(&cell).cloned();
            (cell, look)
        };
        let look = |bytes: &str| cell(bytes).1.unwrap_or_else(|| panic!("{bytes:?} has no look"));

        for (style, line) in [
            ("4:2", Line::Double), ("21", Line::Double), ("4:3", Line::Curly), ("4:4", Line::Dotted), ("4:5", Line::Dashed),
        ] {
            assert_eq!(look(&format!("\x1b[{style}mx")).line, line, "{style}");
        }
        for color in ["58:2::1:2:9", "58:2:1:2:9", "58;2;1;2;9"] {
            let look = look(&format!("\x1b[4;{color}mx"));
            assert_eq!((look.line, look.line_color), (Line::Single, Color::Rgb(1, 2, 9)), "{color}");
        }
        let struck = look("\x1b[1;2;9;31;44mx");
        assert_eq!((struck.strike, struck.dim, struck.fg), (true, true, Color::Idx(1)));
        assert_eq!(cell("\x1b[1;2;9;31;44mx").0.bgcolor(), Color::Idx(4));
        assert!(look("\x1b[8mx").hidden);

        for plain in ["x", "\x1b[9;4:3;8m\x1b[0mx", "\x1b[9;4:3m\x1b[24;29mx", "\x1b[9mx\x1b[1K\x1b[0m\x1b[Hy"] {
            assert_eq!(cell(plain).1, None, "{plain:?}");
        }
        // The red of a real color is not taken for a number.
        assert_eq!(cell("\x1b[38;2;3;0;0;9mx\x1b[38;2;3;0;0;29m\x1b[Hx").1, None);
        assert!(cell("\x1b[2;4;7mx").1.is_none(), "a cell keeps these itself");
    }

    #[test]
    fn a_link_covers_its_text_through_wraps_scrolls_and_colors_until_it_closes() {
        let mut terminal = after("\x1b]8;id=a;https://e.com/a;b\x1b\\0123456789\x1b[31m0123456789ab\x1b[0mc\x1b]8;;\x07d");
        let screen = shown(&mut terminal);
        for at in [(0, 0), (0, 19), (1, 2)] {
            assert_eq!(screen.link(at).map(|link| &**link), Some("https://e.com/a;b"), "{at:?}");
        }
        assert_eq!((screen.link((1, 3)), screen.link((1, 9))), (None, None));
        terminal.process(b"\r\n\r\n\r\n");
        assert_eq!(shown(&mut terminal).link((0, 2)).map(|link| &**link), Some("https://e.com/a;b"));
    }

    #[test]
    fn a_synchronized_update_shows_once_it_is_whole_or_late() {
        let text = |snapshot: Option<Snapshot>| snapshot.map(|snapshot| {
            (0..3).filter_map(|col| Some(snapshot.screen.cell(0, col)?.contents().to_owned())).collect::<String>()
        });
        let now = Instant::now();
        let mut terminal = after("old\x1b[?2026h\x1b[H");
        terminal.process(b"n");
        assert_eq!(text(terminal.frame(now)).as_deref(), Some("old"));
        assert_eq!(text(terminal.frame(now)), None, "it was shown already");
        terminal.process(b"ew\x1b[?2026l");
        assert_eq!(text(terminal.frame(now)).as_deref(), Some("new"));
        terminal.process(b"\x1b[?2026h\x1b[Hbad");
        let late = terminal.overdue().unwrap();
        assert_eq!(text(terminal.frame(late)).as_deref(), Some("bad"));
    }

    #[test]
    fn repeats_line_drawing_and_moves_land_where_programs_expect() {
        for (bytes, expected) in [
            ("ab\x1b[3bc", "abbbbc"),
            ("é\x1b[2b", "ééé"),
            ("\x1b(0lqk\x1b(B lq", "┌─┐ lq"),
            ("\x1b)0\x0ex\x0fx", "│x"),
            ("a\tb\x1b[Zc", "a       c"),
            ("abc\x1b[2`X", "aXc"),
            ("\x1b[2;3fX\x1b[Ha", "a\n  X"),
            ("ab\x1b[scd\x1b[uX", "abXd"),
            ("a\x1bPq junk\x1b\\b\x1b_Gjunk\x1b\\c", "abc"),
        ] {
            assert_eq!(after(bytes).screen().contents(), expected, "{bytes:?}");
        }
    }

    #[test]
    fn clearing_the_history_keeps_the_screen_the_cursor_and_the_style() {
        let mut terminal = after("1\r\n2\r\n3\r\n4\r\n5\r\n\x1b[9m6\x1b[2;4r\x1b[4;2H");
        assert_eq!(terminal.snapshot().max_scrollback, 2);
        terminal.process(b"\x1b[3Jx");
        let snapshot = terminal.snapshot();
        assert_eq!((snapshot.max_scrollback, terminal.screen().contents().as_str()), (0, "3\n4\n5\n6x"));
        for col in 0..2 {
            assert!(snapshot.screen.look(snapshot.screen.cell(3, col).unwrap()).is_some_and(|look| look.strike));
        }
        terminal.process(b"\r\n7");
        assert_eq!(terminal.screen().contents(), "3\n5\n6x\n7", "only its region scrolls");
    }

    #[test]
    fn lines_wrap_anew_and_come_back_as_a_terminal_changes_its_size() {
        let mut terminal = after("one\r\n\x1b[9mthe longer line\x1b[m two\r\n\r\nthree\r\n$ ls");
        let text = |terminal: &Emulator| terminal.screen().contents();
        let before = (text(&terminal), terminal.screen().cursor_position());
        for (rows, cols, shown, cursor) in [
            (4, 8, "two\n\nthree\n$ ls", (3, 4)),
            (2, 20, "three\n$ ls", (1, 4)),
            (3, 3, "ee\n$ ls", (2, 1)),
            (4, 20, before.0.as_str(), before.1),
        ] {
            terminal.resize(rows, cols);
            assert_eq!((text(&terminal).as_str(), terminal.screen().cursor_position()), (shown, cursor), "{rows}x{cols}");
        }
        let screen = terminal.snapshot().screen;
        let struck = |row, col| screen.look(screen.cell(row, col).unwrap()).is_some_and(|look| look.strike);
        assert!(struck(0, 14) && !struck(0, 16));

        // Under a cleared screen's text there are free rows, not the lines from before.
        terminal.process(b"\x1b[2J\x1b[Hnew\r\n$ ");
        terminal.resize(8, 30);
        assert_eq!((text(&terminal).as_str(), terminal.screen().cursor_position()), ("new\n$ ", (1, 2)));
    }

    #[test]
    fn another_size_keeps_the_part_in_view_and_what_a_full_screen_program_covers() {
        let mut terminal = after("1\r\n2 is a long line\r\n3\r\n4\r\n5\r\n6\r\n7");
        terminal.screen_mut().set_scrollback(2);
        assert_eq!(terminal.screen().contents(), "2 is a long line\n3\n4\n5");
        terminal.resize(4, 10);
        assert_eq!(terminal.screen().contents(), "2 is a long line\n3\n4");
        terminal.resize(3, 20);
        assert_eq!(terminal.screen().contents(), "2 is a long line\n3\n4");

        terminal.process(b"\x1b[?1049h\x1b[2;3Hmenu\x1b[?1000h\x1b[?25l");
        terminal.resize(4, 5);
        let screen = terminal.screen();
        assert_eq!((screen.contents().as_str(), screen.cursor_position()), ("\n  men", (1, 4)));
        assert!(screen.alternate_screen() && screen.hide_cursor());
        assert_eq!(screen.mouse_protocol_mode(), vt100::MouseProtocolMode::PressRelease);
        terminal.resize(3, 20);
        terminal.process(b"\x1b[?1049l");
        assert_eq!(terminal.screen().contents(), "5\n6\n7");
    }

    #[test]
    fn the_bell_rings_and_a_title_that_ends_with_it_does_not() {
        assert!(after("\x1b]0;title\x07\x1b]2;other\x1b\\").snapshot().bell.is_none());
        assert!(after("\x07").snapshot().bell.is_some());
        for (said, title) in [
            ("easl: tests", Some("easl: tests")), ("ann@pc: ~/src/shop", Some("shop")), ("ann@pc:/srv/www/", Some("www")),
            ("~/src/shop", Some("shop")), ("ann@pc: ~", Some("~")), ("vim notes.md", Some("vim notes.md")), (" ", None),
        ] {
            assert_eq!(after(&format!("\x1b]2;{said}\x07")).snapshot().title.as_deref(), title, "{said}");
        }
    }
}
