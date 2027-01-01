//! Terminal screen emulator and VT state restoration built on `vt100`.
//!
//! Tracks scrollback, primary & alternate screens, cursor position/visibility/style, input modes
//! (application keypad/cursor, bracketed paste, mouse modes, focus events, Kitty keyboard stack,
//! modifyOtherKeys), window title/icon name, OSC 7 CWD, and headless ConPTY query replies.

use std::fmt::Write as _;
use vt100::{Callbacks, Color, Parser, Screen};

pub const SCROLLBACK_LINES: usize = 5000;
const MAX_TITLE_BYTES: usize = 1024;
const MAX_KITTY_STACK: usize = 16;

/// Matches `clients/desktop/src/terminal_vt.rs::DA1_REPLY` and `DA2_REPLY`.
const DA1_REPLY: &[u8] = b"\x1b[?62;22c";
const DA2_REPLY: &[u8] = b"\x1b[>1;2500;0c";

/// Attach clear marker expected by `clients/desktop/src/terminal.rs::ATTACHED`.
pub const ATTACH_CLEAR: &[u8] = b"\x1b[2J\x1b[H";

#[derive(Default)]
struct StateCallbacks {
    window_title: Option<Vec<u8>>,
    icon_name: Option<Vec<u8>>,
    focus_events: bool,
    kitty_stack: Vec<u16>,
    modify_other_keys: Option<u16>,
    cursor_style: Option<u16>,
    osc_cwd: Option<String>,
    pending_replies: Vec<Vec<u8>>,
}

impl StateCallbacks {
    fn clean_title(bytes: &[u8]) -> Vec<u8> {
        bytes
            .iter()
            .copied()
            .filter(|&b| b >= 0x20 && b != 0x7f)
            .take(MAX_TITLE_BYTES)
            .collect()
    }
}

impl Callbacks for StateCallbacks {
    fn set_window_icon_name(&mut self, _: &mut Screen, icon_name: &[u8]) {
        let cleaned = Self::clean_title(icon_name);
        self.icon_name = (!cleaned.is_empty()).then_some(cleaned);
    }

    fn set_window_title(&mut self, _: &mut Screen, title: &[u8]) {
        let cleaned = Self::clean_title(title);
        self.window_title = (!cleaned.is_empty()).then_some(cleaned);
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        let first = params
            .first()
            .and_then(|sub| sub.first().copied())
            .unwrap_or(0);
        let second = params
            .get(1)
            .and_then(|sub| sub.first().copied())
            .unwrap_or(0);

        match (i1, i2, c) {
            // DSR: cursor position query (`ESC [ 6 n`) and status query (`ESC [ 5 n`).
            // Essential so ConPTY never stalls headless waiting for a cursor position report.
            (None, None, 'n') => match first {
                6 => {
                    let (row, col) = screen.cursor_position();
                    let reply = format!("\x1b[{};{}R", row.saturating_add(1), col.saturating_add(1));
                    self.pending_replies.push(reply.into_bytes());
                }
                5 => {
                    self.pending_replies.push(b"\x1b[0n".to_vec());
                }
                _ => {}
            },
            // DA1 (`ESC [ c` / `ESC [ 0 c`)
            (None, None, 'c') if first == 0 => {
                self.pending_replies.push(DA1_REPLY.to_vec());
            }
            // DA2 (`ESC [ > c` / `ESC [ > 0 c`)
            (Some(b'>'), None, 'c') if first == 0 => {
                self.pending_replies.push(DA2_REPLY.to_vec());
            }
            // Focus reporting (`ESC [ ? 1004 h` / `l`)
            (Some(b'?'), None, 'h') => {
                for sub in params {
                    if sub.first().copied() == Some(1004) {
                        self.focus_events = true;
                    }
                }
            }
            (Some(b'?'), None, 'l') => {
                for sub in params {
                    if sub.first().copied() == Some(1004) {
                        self.focus_events = false;
                    }
                }
            }
            // Kitty keyboard protocol push (`ESC [ > flags u`), pop (`ESC [ < n u`), set (`ESC [ = flags ; mode u`)
            (Some(b'>'), None, 'u') => {
                if self.kitty_stack.len() >= MAX_KITTY_STACK {
                    self.kitty_stack.remove(0);
                }
                self.kitty_stack.push(first);
            }
            (Some(b'<'), None, 'u') => {
                let count = usize::from(first.max(1));
                let keep = self.kitty_stack.len().saturating_sub(count);
                self.kitty_stack.truncate(keep);
            }
            (Some(b'='), None, 'u') => {
                let mode = params
                    .get(1)
                    .and_then(|sub| sub.first().copied())
                    .unwrap_or(1);
                let top = self.kitty_stack.last_mut();
                match (top, mode) {
                    (Some(cur), 1) => *cur = first,
                    (Some(cur), 2) => *cur |= first,
                    (Some(cur), 3) => *cur &= !first,
                    (None, 1 | 2) => self.kitty_stack.push(first),
                    _ => {}
                }
            }
            // modifyOtherKeys (`ESC [ > 4 ; n m`)
            (Some(b'>'), None, 'm') if first == 4 => {
                self.modify_other_keys = (second > 0).then_some(second);
            }
            // DECSCUSR cursor shape (`ESC [ n SP q`)
            (Some(b' '), None, 'q') if first <= 6 => {
                self.cursor_style = Some(first);
            }
            _ => {}
        }
    }

    fn unhandled_osc(&mut self, _: &mut Screen, params: &[&[u8]]) {
        if let [b"7", uri] = params
            && let Ok(text) = std::str::from_utf8(uri)
            && !text.is_empty()
            && text.len() <= 2048
        {
            self.osc_cwd = Some(text.to_owned());
        }
    }
}

pub struct TerminalState {
    parser: Parser<StateCallbacks>,
    /// Snapshot of the normal screen captured right before entering alternate screen so an
    /// attaching viewer that later exits a full-screen program still sees the normal screen.
    saved_normal: Option<Vec<u8>>,
}

impl TerminalState {
    pub fn new(rows: u16, cols: u16) -> Self {
        let rows = rows.max(1);
        let cols = cols.max(1);
        Self {
            parser: Parser::new_with_callbacks(rows, cols, SCROLLBACK_LINES, StateCallbacks::default()),
            saved_normal: None,
        }
    }

    pub fn set_size(&mut self, rows: u16, cols: u16) {
        let rows = rows.max(1);
        let cols = cols.max(1);
        self.parser.screen_mut().set_size(rows, cols);
    }

    pub fn osc_cwd(&self) -> Option<&str> {
        self.parser.callbacks().osc_cwd.as_deref()
    }

    /// Feeds PTY output bytes into the VT emulator and returns any terminal query replies
    /// (e.g. DSR `\x1b[r;cR`, DA1, DA2) that should be answered back to ConPTY.
    pub fn process(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let was_alt = self.parser.screen().alternate_screen();
        if !was_alt && contains_alt_enter(bytes) {
            // Capture the primary screen before switching into alternate screen.
            self.saved_normal = Some(self.build_primary_body());
        }
        self.parser.process(bytes);
        let is_alt = self.parser.screen().alternate_screen();
        if !is_alt {
            self.saved_normal = None;
        }
        std::mem::take(&mut self.parser.callbacks_mut().pending_replies)
    }

    /// Produces a VT byte sequence starting with `ATTACH_CLEAR` (`\x1b[2J\x1b[H`) that restores
    /// scrollback, visible cells, alternate screen, cursor, input modes, and title on attach.
    pub fn restore_sequence(&mut self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4096);
        out.extend_from_slice(ATTACH_CLEAR);

        let is_alt = self.parser.screen().alternate_screen();
        if is_alt {
            if let Some(normal) = &self.saved_normal {
                out.extend_from_slice(normal);
            }
            out.extend_from_slice(b"\x1b[?1049h");
            out.extend_from_slice(&self.parser.screen().state_formatted());
        } else {
            out.extend_from_slice(&self.build_primary_body());
            out.extend_from_slice(&self.parser.screen().input_mode_formatted());
        }

        // Restore extra modes not emitted by vt100::Screen::state_formatted().
        let cb = self.parser.callbacks();
        if cb.focus_events {
            out.extend_from_slice(b"\x1b[?1004h");
        }
        if let Some(&flags) = cb.kitty_stack.last()
            && flags > 0
        {
            let _ = write!(&mut StringAdapter(&mut out), "\x1b[={flags};1u");
        }
        if let Some(level) = cb.modify_other_keys {
            let _ = write!(&mut StringAdapter(&mut out), "\x1b[>4;{level}m");
        }
        if let Some(style) = cb.cursor_style {
            let _ = write!(&mut StringAdapter(&mut out), "\x1b[{style} q");
        }
        if let Some(title) = &cb.window_title {
            out.extend_from_slice(b"\x1b]2;");
            out.extend_from_slice(title);
            out.push(0x07);
        }
        if let Some(icon) = &cb.icon_name
            && cb.window_title.as_deref() != Some(icon.as_slice())
        {
            out.extend_from_slice(b"\x1b]1;");
            out.extend_from_slice(icon);
            out.push(0x07);
        }
        out
    }

    fn build_primary_body(&mut self) -> Vec<u8> {
        let screen = self.parser.screen_mut();
        screen.set_scrollback(usize::MAX);
        let sb_len = screen.scrollback();
        if sb_len == 0 {
            return screen.contents_formatted();
        }

        let (rows, cols) = screen.size();
        let mut out = Vec::with_capacity((sb_len + usize::from(rows)) * 64);
        let mut cur_style = CellStyle::default();

        // Hide cursor while replaying history to avoid cursor flicker.
        out.extend_from_slice(b"\x1b[?25l\x1b[m\x1b[H");

        // Emit the `sb_len` scrollback rows (oldest first) followed by the `rows` visible rows.
        // Because the cursor starts at (0,0), writing `sb_len + rows` rows with newlines between
        // non-wrapped rows pushes exactly the `sb_len` history rows into the viewer's scrollback
        // buffer with zero blank lines, leaving the `rows` visible rows in the viewport.
        let total = sb_len + usize::from(rows);
        let mut remaining_offset = sb_len;
        let mut emitted = 0usize;

        while remaining_offset > 0 {
            screen.set_scrollback(remaining_offset);
            let chunk = remaining_offset.min(usize::from(rows));
            for r in 0..chunk {
                let row_idx = r as u16;
                let wrapped = screen.row_wrapped(row_idx);
                emit_row(screen, row_idx, cols, wrapped, &mut cur_style, &mut out);
                emitted += 1;
                if !wrapped && emitted < total {
                    reset_style_if_needed(&mut cur_style, &mut out);
                    out.extend_from_slice(b"\r\n");
                }
            }
            remaining_offset -= chunk;
        }

        // Now emit visible rows (offset 0).
        screen.set_scrollback(0);
        for row_idx in 0..rows {
            let wrapped = screen.row_wrapped(row_idx);
            emit_row(screen, row_idx, cols, wrapped, &mut cur_style, &mut out);
            emitted += 1;
            if !wrapped && emitted < total {
                reset_style_if_needed(&mut cur_style, &mut out);
                out.extend_from_slice(b"\r\n");
            }
        }

        // Restore active attributes, cursor position, and cursor visibility.
        out.extend_from_slice(&screen.attributes_formatted());
        let (crow, ccol) = screen.cursor_position();
        let _ = write!(
            &mut StringAdapter(&mut out),
            "\x1b[{};{}H",
            crow.saturating_add(1),
            ccol.saturating_add(1)
        );
        if screen.hide_cursor() {
            out.extend_from_slice(b"\x1b[?25l");
        } else {
            out.extend_from_slice(b"\x1b[?25h");
        }
        out
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CellStyle {
    fg: Color,
    bg: Color,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
}

impl CellStyle {
    fn from_cell(cell: &vt100::Cell) -> Self {
        Self {
            fg: cell.fgcolor(),
            bg: cell.bgcolor(),
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
        }
    }

    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn emit_row(
    screen: &Screen,
    row: u16,
    cols: u16,
    wrapped: bool,
    cur_style: &mut CellStyle,
    out: &mut Vec<u8>,
) {
    // Find last non-default cell unless the row is soft-wrapped (wrapped rows must fill all cols).
    let limit = if wrapped {
        cols
    } else {
        let mut last = 0u16;
        for c in 0..cols {
            if let Some(cell) = screen.cell(row, c)
                && (cell.has_contents() || !CellStyle::from_cell(cell).is_default())
            {
                last = c + 1;
            }
        }
        last
    };

    let mut col = 0u16;
    while col < limit {
        let Some(cell) = screen.cell(row, col) else {
            break;
        };
        if cell.is_wide_continuation() {
            col += 1;
            continue;
        }
        let style = CellStyle::from_cell(cell);
        if style != *cur_style {
            write_sgr(style, out);
            *cur_style = style;
        }
        if cell.has_contents() {
            out.extend_from_slice(cell.contents().as_bytes());
        } else {
            out.push(b' ');
        }
        col += if cell.is_wide() { 2 } else { 1 };
    }
}

fn reset_style_if_needed(cur_style: &mut CellStyle, out: &mut Vec<u8>) {
    if !cur_style.is_default() {
        out.extend_from_slice(b"\x1b[m");
        *cur_style = CellStyle::default();
    }
}

fn write_sgr(style: CellStyle, out: &mut Vec<u8>) {
    out.extend_from_slice(b"\x1b[0");
    if style.bold {
        out.extend_from_slice(b";1");
    }
    if style.dim {
        out.extend_from_slice(b";2");
    }
    if style.italic {
        out.extend_from_slice(b";3");
    }
    if style.underline {
        out.extend_from_slice(b";4");
    }
    if style.inverse {
        out.extend_from_slice(b";7");
    }
    write_color(true, style.fg, out);
    write_color(false, style.bg, out);
    out.push(b'm');
}

fn write_color(fg: bool, color: Color, out: &mut Vec<u8>) {
    let mut w = StringAdapter(out);
    match color {
        Color::Default => {}
        Color::Idx(idx) if idx < 8 => {
            let base = if fg { 30 } else { 40 };
            let _ = write!(w, ";{}", base + idx);
        }
        Color::Idx(idx) if idx < 16 => {
            let base = if fg { 90 } else { 100 };
            let _ = write!(w, ";{}", base + (idx - 8));
        }
        Color::Idx(idx) => {
            let code = if fg { 38 } else { 48 };
            let _ = write!(w, ";{code};5;{idx}");
        }
        Color::Rgb(r, g, b) => {
            let code = if fg { 38 } else { 48 };
            let _ = write!(w, ";{code};2;{r};{g};{b}");
        }
    }
}

fn contains_alt_enter(bytes: &[u8]) -> bool {
    const PATTERNS: &[&[u8]] = &[b"\x1b[?1049h", b"\x1b[?1047h", b"\x1b[?47h"];
    PATTERNS
        .iter()
        .any(|pat| bytes.windows(pat.len()).any(|w| w == *pat))
}

struct StringAdapter<'a>(&'a mut Vec<u8>);

impl std::fmt::Write for StringAdapter<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}
