//! Whose size a terminal's screen has.
//!
//! zmx gives a session the size of the viewer that typed last, and every other viewer the same bytes,
//! which are laid out for that size. So the guard script tells the session's size between the bytes
//! of its attach client, and the emulator takes that size.

use std::time::{Duration, Instant};

use super::KeyModes;
use portable_pty::PtySize;

/// Before the rows and the columns, as `stty size` prints them, and `BEL`.
const MARK: &[u8] = b"\x1b]7717;easl ";
/// The longest that comes after it: two numbers of five digits.
const NUMBERS: usize = 11;
/// No terminal is larger, and a screen of this size is still cheap to keep.
const LARGEST: u16 = 1000;
/// What stands there for a size: no screen has no rows.
const TAKES: &[u8] = b"0 1";
const TAKEN: &[u8] = b"0 2";
/// How long the session can take to get this viewer's size: what is told until then may be older.
const CLAIM: Duration = Duration::from_secs(1);
/// How long after a key what the program says can be its answer.
const ANSWER: Duration = Duration::from_secs(2);

pub(super) enum Piece<'a> {
    Output(&'a [u8]),
    Size((u16, u16)),
    /// The script can have zmx take this viewer for the one that typed last.
    Takes,
    /// zmx does now, and has yet to see a key.
    Taken,
}

enum Found {
    /// A mark this long, and what it says if that is anything.
    Mark(usize, Option<Piece<'static>>),
    /// What may become one with the next bytes.
    Begun,
    Nothing,
}

/// Takes the marks out of the attach client's bytes. One can be anywhere there, also inside an escape
/// sequence, as the client writes as much at a time as its terminal takes.
#[derive(Default)]
pub(super) struct Marks {
    begun: Vec<u8>,
}

impl Marks {
    pub(super) fn split(&mut self, read: &[u8], mut each: impl FnMut(Piece<'_>)) {
        let mut joined = std::mem::take(&mut self.begun);
        let mut bytes = if joined.is_empty() {
            read
        } else {
            joined.extend(read);
            &joined
        };
        let (mut from, mut at) = (0, 0);
        while let Some(next) = bytes[at..].iter().position(|&byte| byte == 0x1b) {
            at += next;
            match find(&bytes[at..]) {
                Found::Mark(length, says) => {
                    if from < at {
                        each(Piece::Output(&bytes[from..at]));
                    }
                    at += length;
                    from = at;
                    if let Some(says) = says {
                        each(says);
                    }
                }
                Found::Begun => {
                    self.begun.extend(&bytes[at..]);
                    bytes = &bytes[..at];
                    break;
                }
                Found::Nothing => at += 1,
            }
        }
        if from < bytes.len() {
            each(Piece::Output(&bytes[from..]));
        }
    }
}

/// What `bytes`, which start with `ESC`, start with.
fn find(bytes: &[u8]) -> Found {
    let Some(rest) = bytes.strip_prefix(MARK) else {
        return if MARK.starts_with(bytes) { Found::Begun } else { Found::Nothing };
    };
    let end = rest.iter().position(|byte| !matches!(byte, b'0'..=b'9' | b' ')).unwrap_or(rest.len());
    if end > NUMBERS {
        return Found::Nothing;
    }
    match rest.get(end) {
        None => Found::Begun,
        Some(7) => Found::Mark(MARK.len() + end + 1, match &rest[..end] {
            TAKES => Some(Piece::Takes),
            TAKEN => Some(Piece::Taken),
            numbers => size(numbers).map(Piece::Size),
        }),
        Some(_) => Found::Nothing,
    }
}

fn size(numbers: &[u8]) -> Option<(u16, u16)> {
    let (rows, cols) = std::str::from_utf8(numbers).ok()?.split_once(' ')?;
    let side = |digits: &str| digits.parse().ok().filter(|side| (1..=LARGEST).contains(side));
    Some((side(rows)?, side(cols)?))
}

/// Whether zmx takes `input` for typing, after which the session has the size of the viewer that sent
/// it. zmx 0.8.1 does not for Escape, Ctrl+C, a plain arrow or a letter outside ASCII.
pub(super) fn types(mut input: &[u8]) -> bool {
    while let Some((&byte, rest)) = input.split_first() {
        input = rest;
        match (byte, rest.first()) {
            (0x08 | b'\t' | b'\n' | b'\r' | b' '..=0x7f, _) => return true,
            (0x1b, Some(b'[')) => {
                let Some(end) = rest[1..].iter().position(|byte| (b'@'..=b'~').contains(byte)) else { return false };
                let (body, last) = (&rest[1..][..end], rest[1 + end]);
                let release = || body.split(|&byte| byte == b';').nth(1).is_some_and(|mods| mods.ends_with(b":3"));
                match last {
                    b'~' => return true,
                    b'u' if !release() => return true,
                    b'A'..=b'D' if body.contains(&b';') => return true,
                    // The mouse, whose place can follow as letters, and the focus.
                    b'M' | b'I' | b'O' => return false,
                    _ => input = &rest[end + 2..],
                }
            }
            (0x1b, Some(b' '..=b'~')) => input = &rest[1..],
            _ => {}
        }
    }
    false
}

/// Has zmx take `input`, a key or text of the user's, from a viewer that another one may have typed
/// after: zmx drops what is no typing from such a viewer. Puts a key in a form that is typing, or
/// says what to type before it. `pastes` says that the program knows pastes from typing.
pub(super) fn claim(input: &mut Vec<u8>, keys: KeyModes, pastes: bool) -> &'static [u8] {
    let asks = keys.kitty != 0 || keys.modify_other;
    match input[..] {
        // zmx sets the size of a session along with the first key from another viewer, and `less`
        // forgets a key that it reads just then.
        _ if types(input) && (asks || pastes || !keys.cursor) => {}
        // The long form that these protocols have for each key.
        [0x1b, b'[', arrow @ b'A'..=b'D'] if asks => *input = vec![0x1b, b'[', b'1', b';', b'1', arrow],
        [0x1b] if keys.modify_other => *input = b"\x1b[27;1;27~".to_vec(),
        // Where the guard script cannot do it: a character that few programs know as a command, and that
        // is taken back at once. An empty paste would be typing too, but has agents paste the clipboard
        // of their host.
        _ => return b"\"\x7f",
    }
    b""
}

/// The size that the session has, as far as this viewer can tell.
pub(super) struct Size {
    /// The one of the tile, and of the attach client's terminal.
    own: (u16, u16),
    /// The one that another viewer gave the session, if that is not the tile's too.
    other: Option<(u16, u16)>,
    /// When this viewer last did what can give the session its own size.
    claimed: Option<Instant>,
    /// When the user last typed here, if no other viewer has typed since.
    leads: Option<Instant>,
    /// Whether the guard script can have zmx take this viewer for the one that typed last, and how often it
    /// was asked to.
    pub(super) takes: bool,
    pub(super) asked: u16,
}

impl Size {
    pub(super) fn new(own: (u16, u16)) -> Self {
        Self { own, other: None, claimed: None, leads: None, takes: false, asked: 0 }
    }

    /// `size` for the attach client's terminal. The guard script sees there that it is asked: the width in
    /// pixels is all that can change of a terminal without another look for its program.
    pub(super) fn asks(&self, size: PtySize) -> PtySize {
        PtySize { pixel_width: size.pixel_width & !3 | self.asked & 3, ..size }
    }

    pub(super) fn now(&self) -> (u16, u16) {
        self.other.unwrap_or(self.own)
    }

    /// Whether the session has another viewer's size.
    pub(super) fn is_other(&self) -> bool {
        self.other.is_some()
    }

    pub(super) fn resize(&mut self, own: (u16, u16), now: Instant) {
        self.own = own;
        self.other = self.other.filter(|other| *other != own);
        self.claimed = Some(now);
    }

    pub(super) fn typed(&mut self, now: Instant) {
        self.other = None;
        self.claimed = Some(now);
        self.leads = Some(now);
    }

    /// The program said something. That can be how it answers what was typed into another viewer.
    pub(super) fn heard(&mut self, now: Instant) {
        self.leads = self.leads.filter(|typed| now <= *typed + ANSWER);
    }

    /// Whether zmx surely takes all input from this viewer.
    pub(super) fn leads(&self) -> bool {
        self.leads.is_some()
    }

    pub(super) fn told(&mut self, size: (u16, u16), now: Instant) {
        if self.claimed.is_none_or(|claimed| now >= claimed + CLAIM) {
            self.other = (size != self.own).then_some(size);
            self.leads = self.leads.filter(|_| self.other.is_none());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sizes, with how many of the other bytes came before each.
    type Sizes = Vec<(usize, (u16, u16))>;

    /// What comes out of `reads`: the bytes without the marks, and what those say.
    fn split(reads: &[&[u8]]) -> (Vec<u8>, Sizes) {
        let (mut marks, mut out, mut sizes) = (Marks::default(), Vec::new(), Vec::new());
        for read in reads {
            marks.split(read, |piece| match piece {
                Piece::Output(bytes) => out.extend(bytes),
                Piece::Size(size) => sizes.push((out.len(), size)),
                Piece::Takes | Piece::Taken => {}
            });
        }
        (out, sizes)
    }

    #[test]
    fn a_mark_anywhere_in_the_stream_leaves_what_is_around_it_whole_in_whatever_reads_it_comes() {
        let mark = b"\x1b]7717;easl 64 128\x07";
        let stream = "é\x1b[1;31mred\x1b]0;title\x1b\\\x1b[64;1Hstatus\x1b\x1b[m".as_bytes();
        for place in 0..=stream.len() {
            let whole = [&stream[..place], mark, &stream[place..]].concat();
            for cut in 0..=whole.len() {
                let (first, second) = whole.split_at(cut);
                assert_eq!(split(&[first, second]), (stream.to_vec(), vec![(place, (64, 128))]), "{place} {cut}");
            }
            let bytes: Vec<_> = whole.chunks(1).collect();
            assert_eq!(split(&bytes), (stream.to_vec(), vec![(place, (64, 128))]), "{place}");
        }
        let twice = [mark.as_slice(), b"a", mark, mark, b"b"].concat();
        assert_eq!(split(&[&twice]), (b"ab".to_vec(), [0, 1, 1].map(|at| (at, (64, 128))).to_vec()));
    }

    /// zmx writes with a terminal that does not block, and so in parts wherever the terminal is full.
    /// Linux keeps each write whole. macOS may split one where the terminal is full.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_mark_is_never_torn_by_what_the_attach_client_writes_at_the_same_time() {
        use std::{fs::OpenOptions, io::{ErrorKind, Read, Write}, os::{fd::AsRawFd, unix::fs::OpenOptionsExt}, thread};

        const MARKS: u16 = 400;
        let pty = portable_pty::native_pty_system().openpty(portable_pty::PtySize::default()).unwrap();
        let name = pty.master.tty_name().unwrap();
        let open = |flags| OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY | flags).open(&name).unwrap();
        let (mut client, mut script) = (open(libc::O_NONBLOCK), open(0));
        // SAFETY: `modes` is a termios that the first call fills.
        unsafe {
            let mut modes = std::mem::zeroed();
            assert_eq!(libc::tcgetattr(client.as_raw_fd(), &mut modes), 0);
            libc::cfmakeraw(&mut modes);
            assert_eq!(libc::tcsetattr(client.as_raw_fd(), libc::TCSANOW, &modes), 0);
        }
        let text: Vec<u8> = (0..100_000).flat_map(|n| format!("\x1b[{};1Hline {n}\x1b[K", n % 70).into_bytes()).collect();
        let mut reader = pty.master.try_clone_reader().unwrap();
        let (mut out, mut sizes) = (Vec::<u8>::with_capacity(text.len()), Vec::new());
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut left = text.as_slice();
                while !left.is_empty() {
                    match client.write(&left[..left.len().min(16384)]) {
                        Ok(n) => left = &left[n..],
                        Err(err) if err.kind() == ErrorKind::WouldBlock => thread::yield_now(),
                        Err(err) => panic!("{err}"),
                    }
                }
            });
            scope.spawn(|| for n in 1..=MARKS {
                let mark = format!("\x1b]7717;easl {n} {n}\x07");
                assert_eq!(script.write(mark.as_bytes()).unwrap(), mark.len());
            });
            let (mut marks, mut read) = (Marks::default(), [0; 777]);
            while out.len() < text.len() || sizes.len() < usize::from(MARKS) {
                let n = reader.read(&mut read).unwrap();
                marks.split(&read[..n], |piece| match piece {
                    Piece::Output(bytes) => out.extend(bytes),
                    Piece::Size(size) => sizes.push(size),
                    Piece::Takes | Piece::Taken => {}
                });
                assert!(out.len() <= text.len(), "a mark was torn");
            }
        });
        assert!(out == text);
        assert_eq!(sizes, (1..=MARKS).map(|n| (n, n)).collect::<Vec<_>>());
    }

    #[test]
    fn only_a_whole_mark_is_taken_and_only_a_real_size_told() {
        for other in ["\x1b]7717;easl 64 128\x1b\\", "\x1b]7717;other\x07", "\x1b]7717;easl 123456 123456\x07", "\x1b]77\x07"] {
            assert_eq!(split(&[other.as_bytes()]), (other.into(), vec![]));
        }
        for none in ["0 0", "24", "", "24 0", "99999 80"] {
            assert_eq!(split(&[format!("a\x1b]7717;easl {none}\x07b").as_bytes()]), (b"ab".to_vec(), vec![]), "{none}");
        }
    }

    /// As zmx 0.8.1 did with each of these from a viewer that was not the last to type.
    #[test]
    fn what_zmx_takes_for_typing_gives_the_session_this_viewers_size() {
        for typed in [
            "a", " ", "\x7f", "\x08", "\t", "\r", "\n", "\x1bOA", "\x1bOP", "\x1b[1;5C", "\x1b[1;2A", "\x1b[3~", "\x1b\r",
            "\x1b[97;5u", "\x1b[27u", "\x1b[200~x\x1b[201~", "\x1b[<0;4;2mx", "\x1b[97;1:3ux", "éa",
        ] {
            assert!(types(typed.as_bytes()), "{typed:?}");
        }
        for silent in [
            "", "\x03", "\x1b", "\x1bb", "\x1b[A", "\x1b[Z", "\x1b[1;5H", "é", "\x1b[I", "\x1b[O", "\x1b[<64;4;2M",
            "\x1b[<0;4;2m", "\x1b[M@ab", "\x1b[97;1:3u",
        ] {
            assert!(!types(silent.as_bytes()), "{silent:?}");
        }
    }

    #[test]
    fn the_size_is_the_tiles_own_from_a_key_on_until_another_viewer_types() {
        let start = Instant::now();
        let after = |millis| start + Duration::from_millis(millis);
        let (own, other) = ((71, 142), (64, 128));
        let mut size = Size::new(own);
        size.told(other, start);
        assert_eq!((size.now(), size.is_other()), (other, true));
        size.resize((40, 90), after(100));
        assert_eq!(size.now(), other);
        size.resize(own, after(200));

        size.typed(after(5000));
        assert_eq!((size.now(), size.is_other()), (own, false));
        // Told before the session heard of the key.
        size.told(other, after(5040));
        assert_eq!(size.now(), own);
        size.resize((40, 90), after(5100));
        assert_eq!(size.now(), (40, 90));
        size.told(other, after(8000));
        assert_eq!(size.now(), other);
        // The tile happens to get the session's size.
        size.resize(other, after(9000));
        assert_eq!((size.now(), size.is_other()), (other, false));
        size.resize(own, after(9100));
        assert_eq!(size.now(), own);
    }

    #[test]
    fn a_key_that_zmx_drops_goes_in_a_form_that_it_takes_or_after_a_key_that_is_taken_back() {
        let (plain, kitty, other) = (
            KeyModes::default(), KeyModes { kitty: 1, ..KeyModes::default() }, KeyModes { modify_other: true, ..KeyModes::default() },
        );
        for (key, keys, before, sent) in [
            ("\x1b", plain, "\"\x7f", "\x1b"),
            ("\x03", plain, "\"\x7f", "\x03"),
            ("\x1b[A", plain, "\"\x7f", "\x1b[A"),
            ("é", plain, "\"\x7f", "é"),
            ("\x1bb", plain, "\"\x7f", "\x1bb"),
            ("a", plain, "", "a"),
            ("\x1b[15~", plain, "", "\x1b[15~"),
            ("\x1bOA", plain, "", "\x1bOA"),
            ("\x1b[27u", kitty, "", "\x1b[27u"),
            ("\x1b[A", kitty, "", "\x1b[1;1A"),
            ("\x1b[H", kitty, "\"\x7f", "\x1b[H"),
            ("é", kitty, "\"\x7f", "é"),
            ("\x1b", other, "", "\x1b[27;1;27~"),
            ("\x1b[D", other, "", "\x1b[1;1D"),
            ("\x1bOA", KeyModes { cursor: true, ..plain }, "\"\x7f", "\x1bOA"),
            ("\x1bOA", KeyModes { cursor: true, ..other }, "", "\x1bOA"),
        ] {
            let mut input = key.as_bytes().to_vec();
            assert_eq!(claim(&mut input, keys, false), before.as_bytes(), "{key:?}");
            assert_eq!(input, sent.as_bytes(), "{key:?}");
            assert!(types(if before.is_empty() { &input } else { &before.as_bytes()[..1] }), "{key:?}");
        }
        assert_eq!(claim(&mut b"\x1bOA".to_vec(), KeyModes { cursor: true, ..plain }, true), b"", "a shell");
    }

    #[test]
    fn this_viewer_leads_until_the_program_answers_what_was_not_typed_here() {
        let start = Instant::now();
        let after = |millis| start + Duration::from_millis(millis);
        let (own, other) = ((71, 142), (64, 128));
        let mut size = Size::new(own);
        assert!(!size.leads());
        size.typed(start);
        size.heard(after(300));
        size.told(own, after(3000));
        assert!(size.leads());
        // Hours of silence: nobody typed.
        size.typed(after(9_000_000));
        size.heard(after(9_001_900));
        assert!(size.leads());
        size.heard(after(9_002_100));
        assert!(!size.leads());

        size.typed(after(9_010_000));
        size.told(other, after(9_013_000));
        assert!(!size.leads());
    }
}
