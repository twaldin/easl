use crate::terminal_pty::{ATTACH_TIMEOUT, ATTACHED, Attach, OWNED, diagnostic};
use gpui::{Keystroke, Modifiers};
use portable_pty::{Child, MasterPty, PtySize, native_pty_system};
use smol::{Timer, channel::{self, Receiver, Sender}, future};
use std::{
    io::{Read, Write},
    sync::{Arc, LazyLock, Mutex, atomic::{AtomicBool, Ordering}},
    thread::{self, JoinHandle},
};
use std::time::Duration;
use vt100::{MouseProtocolEncoding, MouseProtocolMode, Parser, Screen};

const SCROLLBACK: usize = 500;
const MAX_ROWS: u16 = 160;
const MAX_COLS: u16 = 256;
const FRAME: Duration = Duration::from_millis(16);
static BLANK: LazyLock<Arc<Screen>> = LazyLock::new(|| Arc::new(Parser::new(1, 1, 0).screen().clone()));

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Connecting,
    Ready,
    Unavailable(String),
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub(crate) status: Status,
    pub(crate) screen: Arc<Screen>,
    pub(crate) scrollback: usize,
    max_scrollback: usize,
}

struct State {
    ready: bool,
    parser: Parser<Replies>,
}

#[derive(Default)]
struct Pending {
    size: Option<PtySize>,
    to_live: bool,
    scroll: i32,
}

struct Replies(Sender<Vec<u8>>);

impl vt100::Callbacks for Replies {
    fn unhandled_csi(
        &mut self,
        screen: &mut Screen,
        first: Option<u8>,
        second: Option<u8>,
        params: &[&[u16]],
        command: char,
    ) {
        if first.is_some() || second.is_some() || params.len() > 1 {
            return;
        }
        let param = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        let reply = match (param, command) {
            (0, 'c') => b"\x1b[?1;2c".to_vec(),
            (5, 'n') => b"\x1b[0n".to_vec(),
            (6, 'n') => {
                let (row, col) = screen.cursor_position();
                let (_, cols) = screen.size();
                format!("\x1b[{};{}R", row + 1, col.min(cols - 1) + 1).into_bytes()
            }
            _ => return,
        };
        let _ = self.0.try_send(reply);
    }
}

struct Shared {
    shown: Mutex<Snapshot>,
    pending: Mutex<Pending>,
    controls: Sender<()>,
    dirty: Sender<()>,
    wake: Sender<()>,
    finished: AtomicBool,
}

impl Shared {
    fn wake(&self) {
        let _ = self.wake.try_send(());
    }

    fn control(&self, update: impl FnOnce(&mut Pending)) {
        update(&mut self.pending.lock().unwrap());
        let _ = self.controls.try_send(());
    }
}

struct Worker<'a> {
    shared: &'a Shared,
    state: Mutex<State>,
}

impl Worker<'_> {

    fn output(&self, bytes: &[u8], became_ready: bool) {
        let mut state = self.state.lock().unwrap();
        state.ready |= became_ready;
        if !bytes.is_empty() {
            state.parser.process(bytes);
        }
        drop(state);
        let _ = self.shared.dirty.try_send(());
    }

    fn apply_controls(&self, master: &dyn MasterPty) -> Result<(), String> {
        let Pending { size, to_live, scroll } =
            std::mem::take(&mut *self.shared.pending.lock().unwrap());
        if let Some(size) = size {
            master.resize(size).map_err(|err| format!("Resize terminal PTY: {err}"))?;
        }
        let mut state = self.state.lock().unwrap();
        let screen = state.parser.screen_mut();
        let mut changed = false;
        if let Some(size) = size
            && screen.size() != (size.rows, size.cols)
        {
            screen.set_size(size.rows, size.cols);
            changed = true;
        }
        if to_live || scroll != 0 {
            let before = screen.scrollback();
            let base = if to_live { 0 } else { before };
            screen.set_scrollback(base.saturating_add_signed(scroll as isize));
            changed |= before != screen.scrollback();
        }
        drop(state);
        if changed {
            let _ = self.shared.dirty.try_send(());
        }
        Ok(())
    }
    async fn publish(&self, dirty: Receiver<()>) -> Result<(), String> {
        while dirty.recv().await.is_ok() {
            Timer::after(FRAME).await;
            let _ = dirty.try_recv();
            let mut screen = {
                let state = self.state.lock().unwrap();
                if !state.ready {
                    continue;
                }
                state.parser.screen().clone()
            };
            let scrollback = screen.scrollback();
            screen.set_scrollback(usize::MAX);
            let max_scrollback = screen.scrollback();
            screen.set_scrollback(scrollback);
            let snapshot = Snapshot {
                status: Status::Ready,
                screen: Arc::new(screen),
                scrollback,
                max_scrollback,
            };
            // Never clone or free a screen while the UI is trying to fetch the latest frame.
            let previous = std::mem::replace(&mut *self.shared.shown.lock().unwrap(), snapshot);
            drop(previous);
            self.shared.wake();
        }
        Ok(())
    }
}

pub(crate) struct TerminalSession {
    shared: Arc<Shared>,
    input: Sender<Vec<u8>>,
    stop: Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl TerminalSession {
    pub(crate) fn start(attach: Attach, size: PtySize, wake: Sender<()>) -> Result<Self, String> {
        let size = bounded_size(size);
        let (input, writes) = channel::bounded(64);
        let (controls, control_events) = channel::bounded(1);
        let (dirty, frames) = channel::bounded(1);
        let (stop, stopped) = channel::bounded(1);
        let shared = Arc::new(Shared {
            shown: Mutex::new(Snapshot {
                status: Status::Connecting,
                screen: Arc::clone(&BLANK),
                scrollback: 0,
                max_scrollback: 0,
            }),
            pending: Mutex::new(Pending::default()),
            controls,
            dirty,
            wake,
            finished: AtomicBool::new(false),
        });
        let worker_state = shared.clone();
        let replies = Replies(input.clone());
        let worker = thread::Builder::new().name("easl-terminal".into()).spawn(move || {
            let result = run(attach, size, &worker_state, writes, control_events, frames, replies, &stopped);
            if !stopped.is_closed() {
                let message = result.err().unwrap_or_else(|| "Terminal session disconnected".into());
                worker_state.shown.lock().unwrap().status = Status::Unavailable(message);
            }
            worker_state.finished.store(true, Ordering::Release);
            worker_state.wake();
        }).map_err(|err| format!("Start terminal worker: {err}"))?;
        Ok(Self { shared, input, stop, worker: Some(worker) })
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        self.shared.shown.lock().unwrap().clone()
    }

    pub(crate) fn resize(&self, size: PtySize) {
        self.shared.control(|pending| pending.size = Some(bounded_size(size)));
    }

    pub(crate) fn write(&self, bytes: Vec<u8>) {
        if self.stop.is_closed() || bytes.is_empty() {
            return;
        }
        if self.shared.shown.lock().unwrap().status == Status::Ready && self.input.try_send(bytes).is_ok() {
            self.shared.control(|pending| {
                pending.to_live = true;
                pending.scroll = 0;
            });
        }
    }

    pub(crate) fn scroll(&self, lines: i32, row: u16, col: u16, modifiers: Modifiers) -> bool {
        let frame = self.snapshot();
        if lines == 0 || frame.status != Status::Ready || self.stop.is_closed() {
            return false;
        }
        if !modifiers.shift && frame.scrollback == 0
            && frame.screen.mouse_protocol_mode() != MouseProtocolMode::None
        {
            let bytes = wheel(lines, row, col, modifiers, &frame.screen);
            if !bytes.is_empty() {
                let _ = self.input.try_send(bytes);
            }
        } else {
            let mut pending = self.shared.pending.lock().unwrap();
            let base = if pending.to_live { 0 } else { frame.scrollback };
            let before = base.saturating_add_signed(pending.scroll as isize).min(frame.max_scrollback);
            let after = before.saturating_add_signed(lines as isize).min(frame.max_scrollback);
            if before == after {
                return false;
            }
            pending.scroll = after as i32 - base as i32;
            drop(pending);
            let _ = self.shared.controls.try_send(());
        }
        true
    }

    pub(crate) fn stop(&self) {
        self.stop.close();
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.shared.finished.load(Ordering::Acquire)
    }

    /// Waits for the attach client and the PTY to close. Only call off the UI thread.
    pub(crate) fn join(mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.stop();
    }
}

fn bounded_size(mut size: PtySize) -> PtySize {
    size.rows = size.rows.clamp(1, MAX_ROWS);
    // ConPTY can otherwise wrap the ownership marker in the middle.
    size.cols = size.cols.clamp(if cfg!(windows) { 12 } else { 1 }, MAX_COLS);
    size
}

fn run(
    attach: Attach,
    size: PtySize,
    shared: &Shared,
    writes: Receiver<Vec<u8>>,
    controls: Receiver<()>,
    frames: Receiver<()>,
    replies: Replies,
    stop: &Receiver<()>,
) -> Result<(), String> {
    if stop.is_closed() {
        return Ok(());
    }
    let mut command = smol::block_on(attach.command(stop))?;
    if stop.is_closed() {
        return Ok(());
    }
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    let pair = native_pty_system().openpty(size).map_err(|err| format!("Open terminal PTY: {err}"))?;
    let child = pair.slave.spawn_command(command).map_err(|err| format!("Start terminal attach: {err}"))?;
    let child = ReapChild(child);
    drop(pair.slave);
    let worker = Worker {
        shared,
        state: Mutex::new(State {
            ready: false,
            parser: Parser::new_with_callbacks(size.rows, size.cols, SCROLLBACK, replies),
        }),
    };
    run_pty(pair.master, child, &worker, writes, controls, frames, stop)
}

struct ReapChild(Box<dyn Child + Send + Sync>);

impl Drop for ReapChild {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0.process_id() {
            // portable-pty gives our client a new POSIX session. End any guard or SSH proxy
            // still in its group, before wait can release its pid for reuse.
            unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL); }
        }
        #[cfg(windows)]
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Output<'a> {
    worker: &'a Worker<'a>,
    ready: Sender<()>,
    prelude: Vec<u8>,
    owned: bool,
    attached: bool,
}

impl Output<'_> {
    fn process(&mut self, bytes: &[u8]) {
        if self.attached {
            self.worker.output(bytes, false);
            return;
        }
        self.prelude.extend(bytes);
        if !self.owned && let Some(i) = find(&self.prelude, OWNED) {
            self.owned = true;
            self.prelude.drain(..i + OWNED.len());
        }
        if self.owned {
            let handshake = [ATTACHED].into_iter().chain(
                // ConPTY translates the client's output into its own VT screen updates.
                cfg!(windows).then_some([b"\x1b[2J".as_slice(), b"\x1b[H\x1b[J".as_slice()]).into_iter().flatten()
            ).find_map(|code| find(&self.prelude, code).map(|i| i + code.len()));
            if let Some(end) = handshake {
                self.attached = true;
                self.worker.output(&self.prelude[end..], true);
                let _ = self.ready.try_send(());
                self.prelude = Vec::new();
                return;
            }
        }
        if self.prelude.len() > 4096 {
            self.prelude.drain(..self.prelude.len() - 4096);
        }
    }

    fn ended(&self) -> Result<(), String> {
        if self.attached {
            Ok(())
        } else {
            Err(diagnostic(&self.prelude).unwrap_or_else(|| "Terminal session is unavailable".into()))
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

async fn deadline(ready: Receiver<()>) -> Result<(), String> {
    // Drop the timer once either the handshake arrives or the reader closes. The latter
    // reports its own diagnostic, rather than getting misreported as a timeout.
    let expired = future::or(async {
        let _ = ready.recv().await;
        false
    }, async {
        Timer::after(ATTACH_TIMEOUT).await;
        true
    }).await;
    if expired {
        return Err("Terminal attach timed out".into());
    }
    future::pending().await
}

async fn stopped(stop: &Receiver<()>) -> Result<(), String> {
    let _ = stop.recv().await;
    Ok(())
}

async fn controls(worker: &Worker<'_>, master: &dyn MasterPty, events: Receiver<()>) -> Result<(), String> {
    while events.recv().await.is_ok() {
        worker.apply_controls(master)?;
        future::yield_now().await;
    }
    Ok(())
}

#[cfg(unix)]
fn run_pty(
    master: Box<dyn MasterPty + Send>,
    _child: ReapChild,
    worker: &Worker<'_>,
    writes: Receiver<Vec<u8>>,
    events: Receiver<()>,
    frames: Receiver<()>,
    stop: &Receiver<()>,
) -> Result<(), String> {
    use std::{fs::File, os::fd::BorrowedFd, io::ErrorKind};
    let fd = master.as_raw_fd().ok_or("Terminal PTY has no file descriptor")?;
    // SAFETY: master keeps this descriptor alive, and the reactor owns a duplicate.
    let fd = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned().map_err(|err| format!("Clone terminal PTY: {err}"))?;
    let io = smol::Async::new(File::from(fd)).map_err(|err| format!("Watch terminal PTY: {err}"))?;
    let (ready, connected) = channel::bounded(1);
    let reader = async {
        let mut output = Output { worker, ready, prelude: Vec::new(), owned: false, attached: false };
        let mut buf = [0; 8192];
        loop {
            match io.read_with(|mut file| file.read(&mut buf)).await {
                Ok(0) => return output.ended(),
                Ok(n) => output.process(&buf[..n]),
                Err(err) if err.raw_os_error() == Some(libc::EIO) => return output.ended(),
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(format!("Read terminal PTY: {err}")),
            }
            future::yield_now().await;
        }
    };
    let writer = async {
        while let Ok(bytes) = writes.recv().await {
            let mut remaining = bytes.as_slice();
            while !remaining.is_empty() {
                match io.write_with(|mut file| file.write(remaining)).await {
                    Ok(0) => return Err("Terminal PTY stopped taking input".into()),
                    Ok(n) => remaining = &remaining[n..],
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(err) => return Err(format!("Write terminal PTY: {err}")),
                }
                future::yield_now().await;
            }
        }
        Ok(())
    };
    smol::block_on(future::or(stopped(stop), future::or(
        future::or(deadline(connected), worker.publish(frames)),
        future::or(reader, future::or(controls(worker, &*master, events), writer)),
    )))
}

#[cfg(windows)]
fn run_pty(
    master: Box<dyn MasterPty + Send>,
    child: ReapChild,
    worker: &Worker<'_>,
    writes: Receiver<Vec<u8>>,
    events: Receiver<()>,
    frames: Receiver<()>,
    stop: &Receiver<()>,
) -> Result<(), String> {
    let mut reader = master.try_clone_reader().map_err(|err| format!("Read terminal PTY: {err}"))?;
    let mut writer = master.take_writer().map_err(|err| format!("Open terminal PTY input: {err}"))?;
    let (ready, connected) = channel::bounded(1);
    let (ended, end) = channel::bounded(1);
    thread::scope(|scope| {
        let reader_end = ended.clone();
        scope.spawn(move || {
            let mut output = Output { worker, ready, prelude: Vec::new(), owned: false, attached: false };
            let mut buf = [0; 8192];
            let result = loop {
                match reader.read(&mut buf) {
                    Ok(0) => break output.ended(),
                    Ok(n) => output.process(&buf[..n]),
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break output.ended(),
                }
            };
            let _ = reader_end.try_send(result);
        });
        let writer_input = writes.clone();
        scope.spawn(move || {
            while let Ok(bytes) = writer_input.recv_blocking() {
                if writer_input.is_closed() {
                    break;
                }
                if let Err(err) = writer.write_all(&bytes) {
                    let _ = ended.try_send(Err(format!("Write terminal PTY: {err}")));
                    break;
                }
            }
        });
        let result = smol::block_on(future::or(stopped(stop), future::or(
            future::or(deadline(connected), worker.publish(frames)),
            future::or(controls(worker, &*master, events), async {
                end.recv().await.unwrap_or(Ok(()))
            }),
        )));
        writes.close();
        // Close ConPTY while the output pipe is still being drained. Its closure releases any
        // synchronous pipe write before the scope joins the I/O threads.
        drop(child);
        drop(master);
        result
    })
}

pub(crate) fn release_focus(key: &Keystroke) -> bool {
    let m = key.modifiers;
    key.key == "escape" && m.shift && !m.alt && !m.function
        && (m.control && !m.platform || cfg!(target_os = "macos") && m.platform && !m.control)
}

pub(crate) fn key(key: &Keystroke, screen: &Screen) -> Option<Vec<u8>> {
    let m = key.modifiers;
    if m.platform || release_focus(key) {
        return None;
    }
    let name = key.key.as_str();
    let modifier = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.control);
    if let Some(suffix) = match name {
        "up" => Some('A'), "down" => Some('B'), "right" => Some('C'), "left" => Some('D'),
        "home" => Some('H'), "end" => Some('F'), _ => None,
    } {
        return Some(if modifier != 1 {
            format!("\x1b[1;{modifier}{suffix}").into_bytes()
        } else {
            vec![0x1b, if screen.application_cursor() { b'O' } else { b'[' }, suffix as u8]
        });
    }
    if let Some(suffix) = match name {
        "f1" => Some(b'P'), "f2" => Some(b'Q'), "f3" => Some(b'R'), "f4" => Some(b'S'), _ => None,
    } {
        return Some(if modifier == 1 { vec![0x1b, b'O', suffix] }
            else { format!("\x1b[1;{modifier}{}", suffix as char).into_bytes() });
    }
    if let Some(code) = match name {
        "insert" => Some(2), "delete" => Some(3), "pageup" => Some(5), "pagedown" => Some(6),
        "f5" => Some(15), "f6" => Some(17), "f7" => Some(18), "f8" => Some(19),
        "f9" => Some(20), "f10" => Some(21), "f11" => Some(23), "f12" => Some(24), _ => None,
    } {
        return Some(if modifier == 1 { format!("\x1b[{code}~").into_bytes() }
            else { format!("\x1b[{code};{modifier}~").into_bytes() });
    }
    let mut bytes = Vec::with_capacity(8);
    if m.alt { bytes.push(0x1b); }
    match name {
        "escape" => bytes.push(0x1b),
        "enter" => bytes.push(b'\r'),
        "tab" if m.shift => bytes.extend(b"\x1b[Z"),
        "tab" => bytes.push(b'\t'),
        "backspace" => bytes.push(if m.control { 0x08 } else { 0x7f }),
        _ if m.control => bytes.push(match name.as_bytes() {
            [c @ (b'a'..=b'z' | b'A'..=b'Z')] => c & 0x1f,
            b"space" | b" " | b"@" | b"2" => 0,
            b"[" | b"3" => 0x1b,
            b"\\" | b"4" => 0x1c,
            b"]" | b"5" => 0x1d,
            b"^" | b"6" => 0x1e,
            b"_" | b"/" | b"7" | b"-" => 0x1f,
            b"?" | b"8" => 0x7f,
            _ => return None,
        }),
        _ => {
            let text = key.key_char.as_deref().or_else(|| match name {
                "space" => Some(" "),
                name if name.chars().count() == 1 => Some(name),
                _ => None,
            })?;
            if text.is_empty() || text.chars().any(char::is_control) {
                return None;
            }
            bytes.extend(text.as_bytes());
        }
    }
    Some(bytes)
}

pub(crate) fn paste(text: &str, screen: &Screen) -> Vec<u8> {
    let bracketed = screen.bracketed_paste();
    let mut bytes = Vec::with_capacity(text.len() + if bracketed { 12 } else { 0 });
    if bracketed { bytes.extend(b"\x1b[200~"); }
    let mut text = text.as_bytes().iter().copied().peekable();
    while let Some(byte) = text.next() {
        match byte {
            b'\r' if text.peek() == Some(&b'\n') => (),
            b'\n' => bytes.push(b'\r'),
            0x1b if bracketed => (),
            byte => bytes.push(byte),
        }
    }
    if bracketed { bytes.extend(b"\x1b[201~"); }
    bytes
}

fn wheel(lines: i32, row: u16, col: u16, m: Modifiers, screen: &Screen) -> Vec<u8> {
    let (rows, cols) = screen.size();
    let x = col.min(cols - 1) + 1;
    let y = row.min(rows - 1) + 1;
    let code = (if lines > 0 { 64u8 } else { 65 }) + 8 * u8::from(m.alt) + 16 * u8::from(m.control);
    let event = match screen.mouse_protocol_encoding() {
        MouseProtocolEncoding::Sgr => format!("\x1b[<{code};{x};{y}M").into_bytes(),
        MouseProtocolEncoding::Default if x <= 223 && y <= 223 => {
            vec![0x1b, b'[', b'M', code + 32, x as u8 + 32, y as u8 + 32]
        }
        MouseProtocolEncoding::Default => return Vec::new(),
        MouseProtocolEncoding::Utf8 => format!("\x1b[M{}{}{}", (code + 32) as char,
            char::from_u32(u32::from(x) + 32).unwrap(), char::from_u32(u32::from(y) + 32).unwrap()).into_bytes(),
    };
    event.repeat(lines.unsigned_abs().min(64) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vt100::Color;

    #[test]
    fn control_and_navigation_send_terminal_bytes() {
        let mut parser = Parser::new(3, 12, 0);
        let cases: &[(&str, &[u8])] = &[
            ("ctrl-space", b"\x00"), ("ctrl-[", b"\x1b"), ("ctrl-\\", b"\x1c"),
            ("ctrl-]", b"\x1d"), ("ctrl-6", b"\x1e"), ("ctrl-/", b"\x1f"),
            ("ctrl-8", b"\x7f"), ("ctrl-v", b"\x16"), ("escape", b"\x1b"),
            ("alt-b", b"\x1bb"), ("enter", b"\r"), ("backspace", b"\x7f"),
            ("up", b"\x1b[A"), ("end", b"\x1b[F"), ("ctrl-left", b"\x1b[1;5D"),
            ("shift-tab", b"\x1b[Z"), ("delete", b"\x1b[3~"),
            ("pageup", b"\x1b[5~"), ("pagedown", b"\x1b[6~"),
            ("f1", b"\x1bOP"), ("shift-f12", b"\x1b[24;2~"),
        ];
        for (stroke, expected) in cases {
            let stroke = Keystroke::parse(stroke).unwrap();
            assert_eq!(key(&stroke, parser.screen()).as_deref(), Some(*expected), "{stroke:?}");
        }
        let mut stroke = Keystroke::parse("ctrl-a").unwrap();
        for (index, letter) in ('a'..='z').enumerate() {
            stroke.key = letter.to_string();
            assert_eq!(key(&stroke, parser.screen()), Some(vec![index as u8 + 1]));
        }
        parser.process(b"\x1b[?1h");
        let up = Keystroke::parse("up").unwrap();
        assert_eq!(key(&up, parser.screen()).as_deref(), Some(b"\x1bOA".as_slice()));
        let release = Keystroke::parse("ctrl-shift-escape").unwrap();
        assert!(release_focus(&release));
        assert_eq!(key(&release, parser.screen()), None);
        if cfg!(target_os = "macos") {
            assert!(release_focus(&Keystroke::parse("cmd-shift-escape").unwrap()));
        }
    }

    #[test]
    fn ansi_screen_preserves_cells_cursor_history_and_input_modes() {
        let mut parser = Parser::new(2, 12, 5);
        parser.process(b"old\r\n\x1b[31mred\x1b[0m\r\n\x1b[38;2;1;2;3mX");
        assert_eq!(parser.screen().cursor_position(), (1, 1));
        assert_eq!(parser.screen().cell(0, 0).unwrap().fgcolor(), Color::Idx(1));
        assert_eq!(parser.screen().cell(1, 0).unwrap().fgcolor(), Color::Rgb(1, 2, 3));
        parser.screen_mut().set_scrollback(1);
        assert_eq!(parser.screen().contents(), "old\nred");
        parser.screen_mut().set_scrollback(0);
        assert_eq!(parser.screen().contents(), "red\nX");
        assert_eq!(paste("a\r\nb", parser.screen()), b"a\rb");
        parser.process(b"\x1b[?25l\x1b[?2004h\x1b[?1000h\x1b[?1006h");
        let screen = parser.screen();
        assert!(screen.hide_cursor());
        assert_eq!(paste("a\n\x1b[201~b", screen), b"\x1b[200~a\r[201~b\x1b[201~");
        assert_eq!(wheel(2, 1, 3, Modifiers::default(), screen), b"\x1b[<64;4;2M\x1b[<64;4;2M");
    }
}
