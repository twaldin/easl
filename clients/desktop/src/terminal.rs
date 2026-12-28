use crate::terminal_pty::{
    ATTACH_TIMEOUT, ATTACHED, Attach, AttachFailure, OWNED, REFUSAL_EXIT, diagnostic, guard_frames,
    refusal_reason,
};
#[cfg(target_os = "linux")]
use easl_desktop::LinuxProcessGroup;
use gpui::{Keystroke, Modifiers, MouseButton};
use portable_pty::{
    Child, CommandBuilder, MasterPty, PtyPair, PtySize, SlavePty, native_pty_system,
};
use smol::{
    Timer,
    channel::{self, Receiver, Sender},
    future,
};
use std::time::{Duration, Instant};
use std::{
    collections::VecDeque,
    io::{Read, Write},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
};
use vt100::{MouseProtocolEncoding, MouseProtocolMode, Parser, Screen};

#[path = "terminal_screen.rs"]
mod screen;
pub(crate) use screen::{CellPoint, TextRange, Unit, VisibleScreen};
#[path = "terminal_commands.rs"]
mod commands;
pub(crate) use commands::{Block, Command, NoBlock, REMEMBERED};
#[path = "terminal_tail.rs"]
mod tail;
pub(crate) use tail::Tail;
#[path = "terminal_keys.rs"]
mod keys;
#[path = "terminal_size.rs"]
mod size;
#[path = "terminal_vt.rs"]
mod vt;
pub(crate) use keys::{KeyModes, Press, encode as key, unshifted};
pub(crate) use vt::{Copied, Line, Signal, url_path};
use vt::{DA1_REPLY, Emulator, Signals};

const DEFAULT_SCROLLBACK: usize = 10_000;
const MAX_SCROLLBACK: usize = 100_000;
const MAX_ROWS: u16 = 160;
const MAX_COLS: u16 = 256;
const FRAME: Duration = Duration::from_millis(16);
/// How soon the answer to a key shows. A terminal hands over 4 KB at a time, so more than `ECHO` is a
/// screen that comes in parts, which gets a whole frame to come.
const GATHER: Duration = Duration::from_millis(2);
const ECHO: usize = 4000;
/// A screen is whole once nothing more of it has come for this long, or after the longer time if its
/// program never rests.
const PAUSE: Duration = Duration::from_millis(100);
const WHOLE: Duration = Duration::from_secs(1);
/// How long the host can take to send any of it.
const SILENT: Duration = Duration::from_secs(5);
const MAX_QUEUED_REPLIES: usize = 64;
// The attach PTY has no forwarding acknowledgement. This is a best-effort
// window for zmx (and SSH) to read and forward bytes, not a delivery guarantee.
const PASTE_FORWARDING_GRACE: Duration = Duration::from_secs(2);
const INPUT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const PASTE_FINISH_GRACE: Duration = Duration::from_secs(2);
/// How long a prompt waits between its text and Enter, as in the Mac app: a program takes an Enter
/// that follows the text within a few milliseconds as part of the paste, and never sends it.
const SUBMIT_DELAY: Duration = Duration::from_millis(80);
/// How long after each key that is typed only so that zmx takes the next one: some programs know a
/// key only if they read it alone.
const CLAIM_DELAY: Duration = Duration::from_millis(40);
/// How long the guard script gets to have zmx take the next key without that.
#[cfg(any(unix, test))]
const TAKE: Duration = Duration::from_secs(1);
#[cfg(any(windows, test))]
const CONPTY_WRITE_CHUNK: usize = 4096;
const INPUT_TIMED_OUT: &str = "Terminal input timed out";
pub(crate) const MENTION_PASTE_TIMED_OUT: &str = "Terminal paste timed out. Mentions were kept.";
pub(crate) const MENTION_PASTE_NOT_READY: &str = "Terminal is not ready. Mentions were kept.";
pub(crate) const MENTION_PASTE_MODE_OFF: &str = "Terminal does not have bracketed paste enabled. Mentions were kept.";
pub(crate) const MENTION_PASTE_UNCONFIRMED: &str = "Couldn't confirm the terminal paste. Mentions were kept.";
static BLANK: LazyLock<Arc<VisibleScreen>> =
    LazyLock::new(|| Arc::new(VisibleScreen::blank(1, 1)));

fn scrollback_rows() -> usize {
    scrollback_limit(std::env::var("EASL_TERMINAL_SCROLLBACK").ok().as_deref())
}

fn scrollback_limit(value: Option<&str>) -> usize {
    value
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(DEFAULT_SCROLLBACK)
        .min(MAX_SCROLLBACK)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Connecting,
    Ready,
    Unavailable(AttachFailure),
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub(crate) status: Status,
    pub(crate) screen: Arc<VisibleScreen>,
    pub(crate) cwd: Option<Arc<str>>,
    /// What the program calls the terminal.
    pub(crate) title: Option<Arc<str>>,
    /// When the program last rang the bell.
    pub(crate) bell: Option<Instant>,
    pub(crate) scrollback: usize,
    max_scrollback: usize,
    /// It has the size of another viewer's terminal, and not its tile's own.
    pub(crate) guest: bool,
}

impl Snapshot {
    /// The first row that shows, from the first that the terminal keeps.
    pub(crate) fn top(&self) -> usize {
        self.max_scrollback - self.scrollback.min(self.max_scrollback)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrollMode {
    History,
    Mouse,
    /// The wheel moves the cursor of a program that has the whole screen.
    Arrows,
    Shell,
}

impl Snapshot {
    fn new(status: Status, screen: Arc<VisibleScreen>) -> Self {
        Self { status, screen, cwd: None, title: None, bell: None, scrollback: 0, max_scrollback: 0, guest: false }
    }

    #[cfg(test)]
    pub(crate) fn of(screen: Arc<VisibleScreen>, guest: bool) -> Self {
        Self { guest, ..Self::new(Status::Ready, screen) }
    }

    fn mouse_wheel(&self, typing: bool, modifiers: Modifiers) -> bool {
        typing && !modifiers.shift && self.scrollback == 0
            && self.screen.mouse_mode != MouseProtocolMode::None
    }

    fn program_scroll(&self, typing: bool, modifiers: Modifiers) -> Option<ScrollMode> {
        if self.mouse_wheel(typing, modifiers) {
            Some(ScrollMode::Mouse)
        } else if typing && self.screen.modes.wheel_arrows {
            Some(ScrollMode::Arrows)
        } else {
            (typing && self.max_scrollback == 0).then_some(ScrollMode::Shell)
        }
    }
}

#[cfg(test)]
mod scroll_tests {
    use super::*;

    #[test]
    fn short_shell_keeps_the_wheel_only_with_typing_focus() {
        let screen = Arc::clone(&BLANK);
        let frame = Snapshot::new(Status::Ready, screen);
        assert_eq!(frame.program_scroll(false, Modifiers::default()), None);
        assert_eq!(frame.program_scroll(true, Modifiers::default()), Some(ScrollMode::Shell));
        let frame = Snapshot { max_scrollback: 1, ..frame };
        assert_eq!(frame.program_scroll(true, Modifiers::default()), None);
    }

    #[test]
    fn mouse_reporting_requires_typing_at_admission_and_throughout_the_burst() {
        let mut parser = Parser::new(2, 12, 5);
        parser.process(b"\x1b[?1000h\x1b[?1006h");
        let (input, reports) = input_channel();
        let (stop, _stopped) = channel::bounded(1);
        let dummy = channel::bounded(1).0;
        let session = TerminalSession {
            shared: Arc::new(Shared {
                shown: Mutex::new(Snapshot::new(Status::Ready, Arc::new(VisibleScreen::new(parser.screen())))),
                pending: Mutex::new(Pending::default()),
                controls: dummy.clone(),
                dirty: dummy.clone(),
                unseen: AtomicUsize::new(0),
                wake: dummy,
                finished: AtomicBool::new(false),
                preview: AtomicBool::new(true),
                misdrawn: AtomicBool::new(false),
                paste_activity: Mutex::new(PasteActivity::default()),
                copied: Mutex::new(Copied::default()),
                signals: Mutex::new(Signals::default()),
            }),
            input,
            stop,
            worker: None,
            serial: next_serial(),
        };
        let modifiers = Modifiers::default();
        assert_eq!(session.scroll(1, [2, 3], modifiers, false, None), None);
        assert!(reports.try_recv().is_none());
        let owner = session.scroll(1, [2, 3], modifiers, true, None);
        assert_eq!(owner, Some(ScrollMode::Mouse));
        assert_eq!(reports.try_recv().unwrap(), b"\x1b[<64;4;2M");
        assert_eq!(session.scroll(1, [2, 3], modifiers, false, owner), owner);
        assert!(reports.try_recv().is_none());
    }
}

struct State {
    ready: bool,
    parser: Emulator,
    size: size::Size,
    /// The screen that comes is to take the place of another one.
    arrives: Option<Arrival>,
}

struct Arrival {
    first: Option<Instant>,
    /// When the last of it came, or the attachment.
    last: Instant,
}

impl Arrival {
    fn heard(&mut self, attached: bool) {
        self.last = Instant::now();
        if !attached {
            self.first.get_or_insert(self.last);
        }
    }

    /// When it is whole, if nothing more comes.
    fn whole(&self) -> Instant {
        self.first.map_or(self.last + SILENT, |first| (self.last + PAUSE).min(first + WHOLE))
    }
}

impl State {
    /// Gives the emulator the size that the session has now, and says whether that is another one.
    fn follow_size(&mut self) -> bool {
        let (rows, cols) = self.size.now();
        self.parser.guest = self.size.is_other();
        let changes = self.parser.screen().size() != (rows, cols);
        self.parser.resize(rows, cols);
        changes
    }
}

#[derive(Default)]
struct Pending {
    size: Option<PtySize>,
    /// The guard script is to have zmx take this viewer for the one that typed last.
    take: bool,
    to_live: bool,
    scroll: i32,
    tails: Vec<tail::TailRequest>,
    screens: Vec<Sender<Snapshot>>,
    blocks: Vec<commands::BlockRequest>,
    rows: Vec<(Option<u16>, Sender<Option<Block>>)>,
}

struct Shared {
    shown: Mutex<Snapshot>,
    pending: Mutex<Pending>,
    controls: Sender<()>,
    dirty: Sender<()>,
    /// How many bytes have come since the last frame.
    unseen: AtomicUsize,
    wake: Sender<()>,
    finished: AtomicBool,
    preview: AtomicBool,
    /// Some of the screen was drawn for another size than the emulator had, or lines are missing.
    misdrawn: AtomicBool,
    paste_activity: Mutex<PasteActivity>,
    /// What the program put on the clipboard, for the UI thread to take.
    copied: Mutex<Copied>,
    signals: Mutex<Signals>,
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
    /// The guard script did what [`Pending::take`] asked for.
    taken: (Sender<()>, Receiver<()>),
    write_timeout: Duration,
}

impl Worker<'_> {

    fn output(&self, bytes: &[u8], became_ready: bool) {
        let mut state = self.state.lock().unwrap();
        state.ready |= became_ready;
        let mut copied = Copied::default();
        let mut signals = Signals::default();
        if !bytes.is_empty() {
            state.parser.process(bytes);
            state.size.heard(Instant::now());
            if state.parser.lacks_lines() {
                self.shared.misdrawn.store(true, Ordering::Relaxed);
            }
            copied = state.parser.take_copied();
            signals = state.parser.take_signals();
        }
        if let Some(arrival) = &mut state.arrives {
            arrival.heard(bytes.is_empty());
        }
        drop(state);
        if !copied.is_empty() {
            self.shared.copied.lock().unwrap().merge(copied);
            self.shared.wake();
        }
        if !signals.is_empty() {
            self.shared.signals.lock().unwrap().merge(signals);
            self.shared.wake();
        }
        if became_ready || self.shared.preview.load(Ordering::Relaxed) {
            self.shared.unseen.fetch_add(bytes.len(), Ordering::Relaxed);
            let _ = self.shared.dirty.try_send(());
        }
    }

    /// The guard script says that the session has this size.
    fn told_size(&self, size: (u16, u16)) {
        let mut state = self.state.lock().unwrap();
        state.size.told(size, Instant::now());
        if state.follow_size() && state.ready {
            drop(state);
            self.shared.misdrawn.store(true, Ordering::Relaxed);
            let _ = self.shared.dirty.try_send(());
        }
    }

    /// Whether the session is to get `input`, and in which form. What the user types gives it this
    /// viewer's size.
    fn sends(&self, input: &mut QueuedInput) -> bool {
        let mut state = self.state.lock().unwrap();
        match input.source {
            // The viewer that typed last answers what the program asks. zmx would take the answer
            // to a question about the kitty keyboard for typing.
            Source::Reply => return !state.size.is_other(),
            Source::User if !state.size.leads() => {
                let pastes = state.parser.screen().bracketed_paste();
                input.claim = size::claim(&mut input.bytes, state.parser.keys(), pastes);
            }
            Source::User | Source::Report => {}
        }
        if input.source == Source::User || size::types(&input.bytes) {
            state.size.typed(Instant::now());
            if state.follow_size() {
                drop(state);
                let _ = self.shared.dirty.try_send(());
            }
        }
        true
    }

    /// Has the session take the next key from this viewer, of which its program sees no more than a size.
    /// Whether it does.
    #[cfg(any(unix, test))]
    async fn takes<T: Future>(&self, at: impl Fn(Instant) -> T) -> bool {
        if !self.state.lock().unwrap().size.takes {
            return false;
        }
        let _ = self.taken.1.try_recv();
        self.shared.control(|pending| pending.take = true);
        let taken = future::or(async { self.taken.1.recv().await.is_ok() }, async {
            at(Instant::now() + TAKE).await;
            false
        }).await;
        // The next key would wait as long.
        self.state.lock().unwrap().size.takes = taken;
        taken
    }

    fn apply_controls(&self, master: &dyn MasterPty) -> Result<(), String> {
        let Pending { size, take, to_live, scroll, tails, screens, blocks, rows } =
            std::mem::take(&mut *self.shared.pending.lock().unwrap());
        let mut state = self.state.lock().unwrap();
        if size.is_some() || take {
            state.size.asked += u16::from(take);
            size.map_or_else(|| master.get_size(), Ok)
                .and_then(|size| master.resize(state.size.asks(size)))
                .map_err(|err| format!("Resize terminal PTY: {err}"))?;
        }
        let mut changed = false;
        if let Some(size) = size {
            state.size.resize((size.rows, size.cols), Instant::now());
            changed = state.follow_size();
        }
        let screen = state.parser.screen_mut();
        if to_live || scroll != 0 {
            let before = screen.scrollback();
            let base = if to_live { 0 } else { before };
            screen.set_scrollback(base.saturating_add_signed(scroll as isize));
            changed |= before != screen.scrollback();
        }
        for (lines, reply) in tails {
            let _ = reply.try_send(Arc::new(Tail::read(screen, lines, scrollback_rows())));
        }
        for reply in screens {
            // In the middle of an update, the screen before it, unless that is shown already.
            let screen = state.parser.whole(Instant::now()).unwrap_or_else(|| self.shared.shown.lock().unwrap().clone());
            let _ = reply.try_send(screen);
        }
        for (back, reply) in blocks {
            let _ = reply.try_send(state.parser.block(back));
        }
        for (row, reply) in rows {
            let _ = reply.try_send(state.parser.block_at(row));
        }
        drop(state);
        if changed {
            let _ = self.shared.dirty.try_send(());
        }
        Ok(())
    }
    async fn publish(&self, dirty: Receiver<()>) -> Result<(), AttachFailure> {
        // When a synchronized update has held the screen back for too long.
        let mut overdue = None;
        let mut last = Instant::now();
        while future::or(async { dirty.recv().await.is_ok() }, async {
            match overdue {
                Some(at) => Timer::at(at).await,
                None => future::pending().await,
            };
            true
        }).await {
            let heard = Instant::now();
            Timer::at((heard + GATHER).max(last + FRAME)).await;
            if self.shared.unseen.load(Ordering::Relaxed) > ECHO {
                Timer::at(heard + FRAME).await;
            }
            let _ = dirty.try_recv();
            self.shared.unseen.store(0, Ordering::Relaxed);
            let snapshot = {
                let mut state = self.state.lock().unwrap();
                if !state.ready {
                    continue;
                }
                if let Some(arrival) = &state.arrives {
                    let whole = arrival.whole();
                    if Instant::now() < whole {
                        overdue = Some(whole);
                        continue;
                    }
                    state.arrives = None;
                }
                if !self.shared.preview.load(Ordering::Relaxed) {
                    let mut shown = self.shared.shown.lock().unwrap();
                    if shown.status == Status::Connecting {
                        shown.status = Status::Ready;
                        self.shared.wake();
                    }
                    continue;
                }
                let now = Instant::now();
                let frame = state.parser.frame(now);
                overdue = state.parser.overdue().filter(|at| now < *at);
                let Some(frame) = frame else { continue };
                frame
            };
            // Never clone or free a screen while the UI is trying to fetch the latest frame.
            let previous = std::mem::replace(&mut *self.shared.shown.lock().unwrap(), snapshot);
            drop(previous);
            last = Instant::now();
            self.shared.wake();
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Motion {
    Hover(MouseReport),
    Drag(MouseReport),
}

pub(crate) struct BracketedPaste(Vec<u8>);

impl BracketedPaste {
    pub(crate) fn new(text: &str) -> Self {
        Self(paste(text, true))
    }
}

#[derive(Clone)]
pub(crate) struct PastePermit {
    written: Sender<Result<(), &'static str>>,
    begun: Arc<AtomicBool>,
}

impl PastePermit {
    pub(crate) fn new() -> (Self, PasteReceipt) {
        let (written, receipt) = channel::bounded(1);
        (Self { written, begun: Arc::default() }, PasteReceipt(receipt))
    }

    /// Some of it may be in the terminal, whatever its receipt says.
    pub(crate) fn begun(&self) -> bool {
        self.begun.load(Ordering::Acquire)
    }

    pub(crate) fn refuse(&self, reason: &'static str) {
        self.finish(Err(reason));
    }

    fn finish(&self, result: Result<(), &'static str>) {
        let _ = self.written.try_send(result);
        self.written.close();
    }

    fn is_closed(&self) -> bool {
        self.written.is_closed()
    }
}

pub(crate) struct PasteReceipt(Receiver<Result<(), &'static str>>);

impl PasteReceipt {
    pub(crate) async fn received(self) -> Result<(), &'static str> {
        self.0.recv().await.unwrap_or(Err(MENTION_PASTE_UNCONFIRMED))
    }
}

#[derive(Default)]
struct PasteActivity {
    queued: usize,
    keep_until: Option<Instant>,
}

pub(crate) enum PasteHold {
    None,
    Writing,
    SettlingUntil(Instant),
}

struct PasteWrite {
    permit: PastePermit,
    deadline: Instant,
    stop: Option<Sender<()>>,
    activity: Option<Arc<Shared>>,
}

impl Drop for PasteWrite {
    fn drop(&mut self) {
        self.permit.refuse(MENTION_PASTE_UNCONFIRMED);
        if let Some(shared) = &self.activity {
            let mut activity = shared.paste_activity.lock().unwrap();
            activity.queued -= 1;
            if activity.queued == 0 {
                drop(activity);
                shared.wake();
            }
        }
    }
}

pub(crate) struct PendingPaste {
    bytes: BracketedPaste,
    prompt: Option<Prompt>,
    write: PasteWrite,
}

/// A paste that Enter follows, once it has landed.
struct Prompt {
    /// The text as keys, for a program that takes no paste: only one line of printable text, as a
    /// line break would run what came before it, and a control character is a key.
    typed: Option<Vec<u8>>,
    /// It goes as those keys.
    plain: bool,
}

impl PendingPaste {
    pub(crate) fn new(bytes: BracketedPaste, deadline: Instant, permit: PastePermit) -> Self {
        Self { bytes, prompt: None, write: PasteWrite { permit, deadline, stop: None, activity: None } }
    }

    /// Pastes `text` and presses Enter. The receipt comes once both are written.
    pub(crate) fn prompt(text: &str, deadline: Instant, permit: PastePermit) -> Self {
        let typed = (!text.is_empty() && !text.contains(char::is_control)).then(|| text.as_bytes().to_vec());
        Self { prompt: Some(Prompt { typed, plain: false }), ..Self::new(BracketedPaste::new(text), deadline, permit) }
    }

    pub(crate) fn refuse(self, reason: &'static str) {
        self.write.permit.refuse(reason);
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.write.permit.is_closed()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    /// Keys, text and pastes.
    User,
    /// The mouse, the focus, and keys that come up.
    Report,
    /// The terminal's answer to what the program asked.
    Reply,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Claim,
    Bytes,
    Enter,
}

struct QueuedInput {
    bytes: Vec<u8>,
    source: Source,
    /// Keys to type before the bytes, each on its own.
    claim: &'static [u8],
    paste: Option<PasteWrite>,
    prompt: Option<Prompt>,
}

impl QueuedInput {
    /// Types a prompt that the program would not take as a paste.
    fn settle(&mut self, worker: &Worker<'_>) {
        if let Some(prompt) = &mut self.prompt
            && !worker.state.lock().unwrap().parser.screen().bracketed_paste()
            && let Some(typed) = prompt.typed.take()
        {
            self.bytes = typed;
            prompt.plain = true;
        }
    }

    /// What to write, one after another. Enter follows the bytes once they have landed.
    fn parts(&self) -> impl Iterator<Item = (Part, &[u8])> {
        let enter: &[u8] = if self.prompt.is_some() { b"\r" } else { b"" };
        self.claim.chunks(1).map(|key| (Part::Claim, key)).chain([(Part::Bytes, self.bytes.as_slice()), (Part::Enter, enter)])
    }

    fn may_start(&self, worker: &Worker<'_>) -> bool {
        let Some(paste) = &self.paste else { return true };
        if paste.permit.is_closed() {
            return false;
        }
        let refusal = {
            let state = worker.state.lock().unwrap();
            if Instant::now() >= paste.deadline {
                Some(MENTION_PASTE_TIMED_OUT)
            } else if !state.ready || paste.stop.as_ref().is_some_and(Sender::is_closed) {
                Some(MENTION_PASTE_NOT_READY)
            } else if !state.parser.screen().bracketed_paste()
                && !self.prompt.as_ref().is_some_and(|prompt| prompt.plain)
            {
                Some(MENTION_PASTE_MODE_OFF)
            } else {
                None
            }
        };
        if let Some(reason) = refusal {
            paste.permit.refuse(reason);
            false
        } else {
            let starts = !paste.permit.is_closed();
            paste.permit.begun.store(starts, Ordering::Release);
            starts
        }
    }

    fn confirm(self, finished: Instant) {
        if let Some(paste) = self.paste {
            if let Some(shared) = &paste.activity {
                shared.paste_activity.lock().unwrap().keep_until = Some(finished + PASTE_FORWARDING_GRACE);
            }
            let result = if finished < paste.deadline { Ok(()) } else { Err(MENTION_PASTE_TIMED_OUT) };
            paste.permit.finish(result);
        }
    }
}

struct InputQueue {
    fifo: VecDeque<QueuedInput>,
    queued_replies: usize,
    motion: Option<Motion>,
    last_motion: Option<Motion>,
}

#[derive(Clone)]
struct InputSender {
    queue: Arc<Mutex<InputQueue>>,
    ready: Sender<()>,
}

pub(crate) struct InputReceiver {
    queue: Arc<Mutex<InputQueue>>,
    ready: Receiver<()>,
}

fn input_channel() -> (InputSender, InputReceiver) {
    let queue = Arc::new(Mutex::new(InputQueue {
        fifo: VecDeque::new(),
        queued_replies: 0,
        motion: None,
        last_motion: None,
    }));
    let (wake, ready) = channel::bounded(1);
    (InputSender { queue: Arc::clone(&queue), ready: wake }, InputReceiver { queue, ready })
}

impl InputSender {
    fn send(&self, source: Source, bytes: Vec<u8>) -> bool {
        self.enqueue(source, None, None, || bytes)
    }

    fn reply(&self, bytes: impl FnOnce() -> Vec<u8>) {
        self.enqueue(Source::Reply, None, None, bytes);
    }

    fn enqueue(
        &self, source: Source, paste: Option<PasteWrite>, prompt: Option<Prompt>, bytes: impl FnOnce() -> Vec<u8>,
    ) -> bool {
        let mut queue = self.queue.lock().unwrap();
        if self.ready.is_closed() {
            return false;
        }
        if source == Source::Reply && queue.queued_replies == MAX_QUEUED_REPLIES {
            return false;
        }
        // Preserve the last move of a drag before input that ends its coalescing run.
        if let Some(Motion::Drag(report)) = queue.motion.take() {
            queue.fifo.push_back(QueuedInput { bytes: report.into_bytes(), source: Source::Report, claim: b"", paste: None, prompt: None });
        }
        queue.last_motion = None;
        queue.fifo.push_back(QueuedInput { bytes: bytes(), source, claim: b"", paste, prompt });
        queue.queued_replies += usize::from(source == Source::Reply);
        drop(queue);
        let _ = self.ready.try_send(());
        true
    }

    fn motion(&self, report: Motion) -> bool {
        let mut queue = self.queue.lock().unwrap();
        if self.ready.is_closed() {
            return false;
        }
        if queue.last_motion == Some(report) {
            return true;
        }
        queue.last_motion = Some(report);
        let wake = queue.motion.replace(report).is_none();
        drop(queue);
        if wake {
            let _ = self.ready.try_send(());
        }
        true
    }
}

impl InputReceiver {
    #[cfg(test)]
    pub(crate) fn try_recv(&self) -> Option<Vec<u8>> {
        self.next().map(|item| item.bytes)
    }

    /// Whether the next input is a paste, and one whose sender still waits for it.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn paste_wanted(&self) -> Option<bool> {
        Some(!self.queue.lock().unwrap().fifo.front()?.paste.as_ref()?.permit.is_closed())
    }

    fn next(&self) -> Option<QueuedInput> {
        let mut queue = self.queue.lock().unwrap();
        if let Some(item) = queue.fifo.pop_front() {
            queue.queued_replies -= usize::from(item.source == Source::Reply);
            return Some(item);
        }
        let motion = queue.motion.take();
        drop(queue);
        motion.map(|motion| QueuedInput {
            bytes: match motion {
                Motion::Hover(report) | Motion::Drag(report) => report.into_bytes(),
            },
            source: Source::Report,
            claim: b"",
            paste: None,
            prompt: None,
        })
    }

    async fn recv(&self) -> Option<QueuedInput> {
        loop {
            if let Some(item) = self.next() {
                return Some(item);
            }
            if self.ready.recv().await.is_err() {
                return self.next();
            }
        }
    }

    #[cfg(any(windows, test))]
    fn close(&self) {
        let mut queue = self.queue.lock().unwrap();
        self.ready.close();
        queue.motion = None;
    }
}

impl Drop for InputReceiver {
    fn drop(&mut self) {
        let mut queue = self.queue.lock().unwrap();
        self.ready.close();
        queue.fifo.clear();
    }
}

enum WriteState {
    Idle,
    Active { stall_at: Instant, paste: Option<PasteLimit> },
    Stopped,
}

struct PasteLimit {
    finish_by: Instant,
    permit: PastePermit,
}

struct WriteWatch<'a> {
    writes: &'a InputReceiver,
    state: Mutex<WriteState>,
    changed: (Sender<()>, Receiver<()>),
    timeout: Duration,
}

impl<'a> WriteWatch<'a> {
    fn new(writes: &'a InputReceiver, timeout: Duration) -> Self {
        Self { writes, state: Mutex::new(WriteState::Idle), changed: channel::bounded(1), timeout }
    }

    fn begin(&self, item: &QueuedInput) -> bool {
        let mut state = self.state.lock().unwrap();
        if matches!(*state, WriteState::Stopped) {
            return false;
        }
        // A partial paste can finish after its receipt deadline, but only within the grace.
        *state = WriteState::Active {
            stall_at: Instant::now() + self.timeout,
            paste: item.paste.as_ref().map(|paste| PasteLimit {
                finish_by: paste.deadline + PASTE_FINISH_GRACE,
                permit: paste.permit.clone(),
            }),
        };
        let _ = self.changed.0.try_send(());
        true
    }

    fn progress(&self) {
        if let WriteState::Active { stall_at, .. } = &mut *self.state.lock().unwrap() {
            // The existing timer will wake no later than the new deadline.
            *stall_at = Instant::now() + self.timeout;
        }
    }

    fn finish(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if matches!(*state, WriteState::Stopped) {
            return false;
        }
        *state = WriteState::Idle;
        let _ = self.changed.0.try_send(());
        true
    }

    #[cfg(any(windows, test))]
    fn is_stopped(&self) -> bool {
        matches!(*self.state.lock().unwrap(), WriteState::Stopped)
    }

    async fn expired<T>(&self) -> Result<T, AttachFailure> {
        loop {
            let until = {
                let mut state = self.state.lock().unwrap();
                if let WriteState::Active { stall_at, paste } = &*state {
                    let until = paste.as_ref().map_or(*stall_at, |paste| (*stall_at).min(paste.finish_by));
                    if Instant::now() >= until {
                        if let Some(paste) = paste {
                            paste.permit.refuse(MENTION_PASTE_TIMED_OUT);
                        }
                        for item in &self.writes.queue.lock().unwrap().fifo {
                            if let Some(paste) = &item.paste {
                                paste.permit.refuse(MENTION_PASTE_TIMED_OUT);
                            }
                        }
                        *state = WriteState::Stopped;
                        return Err(INPUT_TIMED_OUT.into());
                    }
                    Some(until)
                } else {
                    None
                }
            };
            future::or(async { let _ = self.changed.1.recv().await; }, async {
                if let Some(until) = until {
                    Timer::at(until).await;
                } else {
                    future::pending().await
                }
            }).await;
        }
    }
}

/// What an attachment is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Shown,
    /// To read and to paste, with no tile that draws it.
    Hidden,
    /// To take the place of one that is shown.
    Next,
}

fn next_serial() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(crate) struct TerminalSession {
    shared: Arc<Shared>,
    input: InputSender,
    stop: Sender<()>,
    worker: Option<JoinHandle<()>>,
    serial: usize,
}

impl TerminalSession {
    pub(crate) fn start(attach: Attach, size: PtySize, wake: Sender<()>) -> Result<Self, String> {
        Self::start_as(attach, size, wake, Role::Shown)
    }

    pub(crate) fn start_for_paste(attach: Attach, size: PtySize, wake: Sender<()>) -> Result<Self, String> {
        Self::start_as(attach, size, wake, Role::Hidden)
    }

    /// One that takes the place of another of the same terminal, so it is ready once its screen is whole.
    pub(crate) fn start_anew(attach: Attach, size: PtySize, wake: Sender<()>) -> Result<Self, String> {
        Self::start_as(attach, size, wake, Role::Next)
    }

    fn start_as(attach: Attach, size: PtySize, wake: Sender<()>, role: Role) -> Result<Self, String> {
        Self::start_with_command(size, wake, role, INPUT_WRITE_TIMEOUT, move |stop| smol::block_on(attach.command(stop)))
    }

    fn start_with_command(
        size: PtySize, wake: Sender<()>, role: Role, write_timeout: Duration,
        command: impl FnOnce(&Receiver<()>) -> Result<CommandBuilder, AttachFailure> + Send + 'static,
    ) -> Result<Self, String> {
        let size = bounded_size(size);
        let (input, writes) = input_channel();
        let (controls, control_events) = channel::bounded(1);
        let (dirty, frames) = channel::bounded(1);
        let (stop, stopped) = channel::bounded(1);
        let shared = Arc::new(Shared {
            shown: Mutex::new(Snapshot::new(Status::Connecting, Arc::clone(&BLANK))),
            pending: Mutex::new(Pending::default()),
            controls,
            dirty,
            unseen: AtomicUsize::new(0),
            wake,
            finished: AtomicBool::new(false),
            preview: AtomicBool::new(role != Role::Hidden),
            misdrawn: AtomicBool::new(false),
            paste_activity: Mutex::new(PasteActivity::default()),
            copied: Mutex::new(Copied::default()),
            signals: Mutex::new(Signals::default()),
        });
        let worker_state = shared.clone();
        let replies = input.clone();
        let worker = thread::Builder::new().name("easl-terminal".into()).spawn(move || {
            let result = run(command, (size, role, write_timeout), &worker_state, writes, (control_events, frames), replies, &stopped);
            if !stopped.is_closed() {
                let failure = result.err().unwrap_or_else(|| "Terminal session disconnected".into());
                worker_state.shown.lock().unwrap().status = Status::Unavailable(failure);
            }
            worker_state.finished.store(true, Ordering::Release);
            worker_state.wake();
        }).map_err(|err| format!("Start terminal worker: {err}"))?;
        Ok(Self { shared, input, stop, worker: Some(worker), serial: next_serial() })
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        self.shared.shown.lock().unwrap().clone()
    }

    pub(crate) fn resize(&self, size: PtySize) {
        self.shared.control(|pending| pending.size = Some(bounded_size(size)));
    }

    /// Whether some of its screen was drawn for another size than the session had. A new attachment
    /// gets a clean one.
    pub(crate) fn misdrawn(&self) -> bool {
        self.shared.misdrawn.load(Ordering::Relaxed)
    }

    /// Shows as much of the history as `frame` does, or all there is, and says whether it does already.
    pub(crate) fn scrolled_as(&self, frame: &Snapshot) -> bool {
        let shown = self.shared.shown.lock().unwrap();
        let scrollback = frame.scrollback.min(shown.max_scrollback);
        let already = shown.scrollback == scrollback;
        drop(shown);
        if !already {
            self.shared.control(|pending| (pending.to_live, pending.scroll) = (true, scrollback as i32));
        }
        already
    }

    pub(crate) fn preview(&self) -> bool {
        self.shared.preview.load(Ordering::Relaxed)
    }

    pub(crate) fn set_preview(&self, preview: bool) {
        if self.preview() != preview {
            self.shared.preview.store(preview, Ordering::Relaxed);
            if preview {
                let _ = self.shared.dirty.try_send(());
            }
        }
    }

    pub(crate) fn paste_hold(&self, now: Instant) -> PasteHold {
        let activity = self.shared.paste_activity.lock().unwrap();
        if activity.queued != 0 {
            PasteHold::Writing
        } else if let Some(until) = activity.keep_until.filter(|until| now < *until) {
            PasteHold::SettlingUntil(until)
        } else {
            PasteHold::None
        }
    }

    pub(crate) fn write(&self, bytes: Vec<u8>) {
        if self.stop.is_closed() || bytes.is_empty() {
            return;
        }
        if self.shared.shown.lock().unwrap().status == Status::Ready && self.input.send(Source::User, bytes) {
            self.shared.control(|pending| {
                pending.to_live = true;
                pending.scroll = 0;
            });
        }
    }

    #[cfg(test)]
    fn paste_confirmed(&self, paste: BracketedPaste, deadline: Instant) -> Result<PasteReceipt, &'static str> {
        let (permit, receipt) = PastePermit::new();
        self.queue_paste(PendingPaste::new(paste, deadline, permit))?;
        Ok(receipt)
    }

    pub(crate) fn queue_paste(&self, mut paste: PendingPaste) -> Result<(), &'static str> {
        if !self.ready() {
            paste.refuse(MENTION_PASTE_NOT_READY);
            return Err(MENTION_PASTE_NOT_READY);
        }
        paste.write.stop = Some(self.stop.clone());
        self.shared.paste_activity.lock().unwrap().queued += 1;
        paste.write.activity = Some(Arc::clone(&self.shared));
        if !self.input.enqueue(Source::User, Some(paste.write), paste.prompt, || paste.bytes.0) {
            return Err(MENTION_PASTE_NOT_READY);
        }
        if self.preview() {
            self.shared.control(|pending| {
                pending.to_live = true;
                pending.scroll = 0;
            });
        }
        Ok(())
    }

    pub(crate) fn ready(&self) -> bool {
        !self.stop.is_closed() && self.shared.shown.lock().unwrap().status == Status::Ready
    }

    /// Which attachment this is, among those of this run.
    pub(crate) fn serial(&self) -> usize {
        self.serial
    }

    /// Tells the program what it asked to hear of, which is no typing: the view stays where it is.
    pub(crate) fn report(&self, bytes: &[u8]) {
        if self.ready() {
            self.input.send(Source::Report, bytes.to_vec());
        }
    }

    /// What the program put on the clipboard since the last call.
    pub(crate) fn take_copied(&self) -> Option<Copied> {
        let copied = std::mem::take(&mut *self.shared.copied.lock().unwrap());
        (!copied.is_empty()).then_some(copied)
    }

    pub(crate) fn take_signals(&self) -> impl Iterator<Item = (Instant, Signal)> + use<> {
        std::mem::take(&mut *self.shared.signals.lock().unwrap()).into_events()
    }

    /// The end of its text, at most `lines` of it. Nothing comes if it ends first.
    pub(crate) fn tail(&self, lines: usize) -> Receiver<Arc<Tail>> {
        let (reply, tail) = channel::bounded(1);
        self.shared.control(|pending| pending.tails.push((lines, reply)));
        tail
    }

    /// The command that its shell finished `back` before the last one, and its output. Nothing comes
    /// if it ends first.
    pub(crate) fn block(&self, back: usize) -> Receiver<Result<(Command, Vec<String>), NoBlock>> {
        let (reply, block) = channel::bounded(1);
        self.shared.control(|pending| pending.blocks.push((back, reply)));
        block
    }

    /// The finished command that the row `row` of what shows is of, if it is of one, or without a row the
    /// last, if none runs. Nothing comes if it ends first.
    pub(crate) fn block_at(&self, row: Option<u16>) -> Receiver<Option<Block>> {
        let (reply, block) = channel::bounded(1);
        self.shared.control(|pending| pending.rows.push((row, reply)));
        block
    }

    /// What it shows now, also while no tile draws it. Nothing comes if it ends first.
    pub(crate) fn screen(&self) -> Receiver<Snapshot> {
        let (reply, screen) = channel::bounded(1);
        self.shared.control(|pending| pending.screens.push(reply));
        screen
    }

    /// Where a reader waits for the text of a terminal that has no worker to give it.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn asked_tail(&self) -> Option<Sender<Arc<Tail>>> {
        self.shared.pending.lock().unwrap().tails.pop().map(|(_, reply)| reply)
    }

    pub(crate) fn mouse(&self, action: MouseAction, at: CellPoint, modifiers: Modifiers) -> bool {
        let report = {
            let frame = self.shared.shown.lock().unwrap();
            if self.stop.is_closed() || frame.status != Status::Ready
                || (matches!(action, MouseAction::Press(_) | MouseAction::Hover) && frame.scrollback != 0)
            {
                return false;
            }
            mouse_report(action, at, modifiers, &frame.screen)
        };
        report.is_some_and(|report| match action {
            MouseAction::Hover => self.input.motion(Motion::Hover(report)),
            MouseAction::Drag(_) => self.input.motion(Motion::Drag(report)),
            MouseAction::Press(_) | MouseAction::Release(_) => self.input.send(Source::Report, report.into_bytes()),
        })
    }

    pub(crate) fn scroll(
        &self,
        lines: i32,
        [row, col]: [u16; 2],
        modifiers: Modifiers,
        typing: bool,
        owner: Option<ScrollMode>,
    ) -> Option<ScrollMode> {
        let frame = self.snapshot();
        if lines == 0 || frame.status != Status::Ready || self.stop.is_closed() {
            return None;
        }
        match owner.or_else(|| frame.program_scroll(typing, modifiers)) {
            Some(ScrollMode::Mouse) => {
                if frame.mouse_wheel(typing, modifiers) {
                    let bytes = wheel(lines, row, col, modifiers, &frame.screen);
                    if !bytes.is_empty() {
                        let _ = self.input.send(Source::Report, bytes);
                    }
                }
                Some(ScrollMode::Mouse)
            }
            Some(ScrollMode::Arrows) => {
                if typing && frame.screen.modes.wheel_arrows {
                    let arrow = [0x1b, if frame.screen.modes.keys.cursor { b'O' } else { b'[' }, if lines > 0 { b'A' } else { b'B' }];
                    let _ = self.input.send(Source::Report, arrow.repeat(lines.unsigned_abs().min(64) as usize));
                }
                Some(ScrollMode::Arrows)
            }
            Some(ScrollMode::Shell) => Some(ScrollMode::Shell),
            _ => {
                let mut pending = self.shared.pending.lock().unwrap();
                if owner.is_none() {
                    let base = if pending.to_live { 0 } else { frame.scrollback };
                    let before = base.saturating_add_signed(pending.scroll as isize).min(frame.max_scrollback);
                    let after = before.saturating_add_signed(lines as isize).min(frame.max_scrollback);
                    if before == after {
                        return None;
                    }
                }
                // The worker clamps against the actual screen, which may be ahead of this frame.
                pending.scroll = pending.scroll.saturating_add(lines);
                drop(pending);
                let _ = self.shared.controls.try_send(());
                Some(ScrollMode::History)
            }
        }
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
    // ConPTY can otherwise wrap the guard markers in the middle.
    size.cols = size.cols.clamp(if cfg!(windows) { 12 } else { 1 }, MAX_COLS);
    size
}

fn run(
    command: impl FnOnce(&Receiver<()>) -> Result<CommandBuilder, AttachFailure>,
    (size, role, write_timeout): (PtySize, Role, Duration),
    shared: &Shared,
    writes: InputReceiver,
    (controls, frames): (Receiver<()>, Receiver<()>),
    replies: InputSender,
    stop: &Receiver<()>,
) -> Result<(), AttachFailure> {
    if stop.is_closed() {
        return Ok(());
    }
    let mut command = command(stop)?;
    if stop.is_closed() {
        return Ok(());
    }
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    let cells = size::Size::new((size.rows, size.cols));
    let pair = native_pty_system().openpty(cells.asks(size)).map_err(|err| format!("Open terminal PTY: {err}"))?;
    let worker = Worker {
        shared,
        write_timeout,
        taken: channel::bounded(1),
        state: Mutex::new(State {
            ready: false,
            parser: Emulator::new(size.rows, size.cols, scrollback_rows(), replies),
            size: cells,
            arrives: (role == Role::Next).then(|| Arrival { first: None, last: Instant::now() }),
        }),
    };
    run_pty(pair, command, &worker, writes, controls, frames, stop)
}

struct ReapChild {
    child: Box<dyn Child + Send + Sync>,
    #[cfg(target_os = "linux")]
    group: LinuxProcessGroup,
    waited: bool,
}

impl ReapChild {
    #[cfg(unix)]
    async fn refusal_status(&mut self) -> Option<u32> {
        #[cfg(target_os = "linux")]
        {
            self.group.wait_for_exit().await.ok()?;
            let _ = self.group.kill();
        }
        loop {
            if let Some(status) = self.child.try_wait().ok()? {
                self.waited = true;
                return Some(status.exit_code());
            }
            // PTY EOF can arrive before waitpid can report the exit.
            Timer::after(Duration::from_millis(10)).await;
        }
    }

    #[cfg(windows)]
    fn wait(mut self) -> std::io::Result<portable_pty::ExitStatus> {
        let status = self.child.wait();
        self.waited = status.is_ok();
        status
    }
}

impl Drop for ReapChild {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            if !self.waited && self.group.kill().is_err() {
                let _ = self.child.kill();
            }
            if self.waited || self.child.wait().is_ok() {
                let _ = smol::block_on(self.group.drain());
            }
        }
        #[cfg(not(target_os = "linux"))]
        if !self.waited {
            #[cfg(unix)]
            if let Some(pid) = self.child.process_id() {
                // portable-pty gives the client its own session. Kill the group before wait.
                unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL); }
            }
            #[cfg(windows)]
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn spawn_attach(slave: Box<dyn SlavePty + Send>, command: CommandBuilder) -> Result<ReapChild, String> {
    #[cfg(target_os = "linux")]
    let result = LinuxProcessGroup::spawn_pty(&*slave, command)
        .map(|(child, group)| ReapChild { child, group, waited: false });
    #[cfg(not(target_os = "linux"))]
    let result = slave.spawn_command(command).map(|child| ReapChild { child, waited: false });
    result.map_err(|err| format!("Start terminal attach: {err}"))
}

#[derive(PartialEq, Eq)]
enum OutputPhase {
    AwaitOwner,
    AwaitAttach,
    Attached,
}

#[derive(PartialEq, Eq)]
enum GuardFrame {
    Owned,
    Refused(&'static str),
}

impl GuardFrame {
    fn parse(line: &[u8]) -> Option<Self> {
        if line == OWNED {
            Some(Self::Owned)
        } else {
            refusal_reason(line).map(Self::Refused)
        }
    }
}

const CONPTY_CLEAR: [&[u8]; 2] = [b"\x1b[2J", b"\x1b[H\x1b[J"];

struct ConptyFrames {
    parser: Parser,
    erase_prefix: u8,
    repaint: Option<&'static str>,
}

impl ConptyFrames {
    fn new((rows, cols): (u16, u16)) -> Self {
        Self {
            parser: Parser::new(rows, cols, 0),
            erase_prefix: 0,
            repaint: None,
        }
    }

    fn process(&mut self, bytes: &[u8], size: (u16, u16)) -> Option<(usize, GuardFrame)> {
        if self.parser.screen().size() != size {
            self.parser.screen_mut().set_size(size.0, size.1);
        }
        for (index, &byte) in bytes.iter().enumerate() {
            let screen = self.parser.screen();
            let (row, _) = screen.cursor_position();
            // LF can scroll, so check the line before it disappears.
            if byte == b'\n'
                && let Some(frame) = Self::row_frame(screen, row)
            {
                return Some((index, frame));
            }
            // An attach clear can consume the ownership row without moving the cursor.
            if matches!((self.erase_prefix, byte), (2 | 4, b'J'))
                && Self::row_frame(screen, row) == Some(GuardFrame::Owned)
            {
                return Some((index, GuardFrame::Owned));
            }
            self.parser.process(&[byte]);
            let screen = self.parser.screen();
            if screen.cursor_position().0 != row
                && let Some(frame) = Self::row_frame(screen, row)
            {
                return Some((index, frame));
            }
            // ConPTY can finish a repaint by erasing from the cursor to end of line.
            if matches!((self.erase_prefix, byte), (2 | 3, b'K')) {
                self.repaint = match Self::row_frame(screen, row) {
                    Some(GuardFrame::Refused(reason)) => Some(reason),
                    _ => None,
                };
            }
            self.erase_prefix = match (self.erase_prefix, byte) {
                (_, 0x1b) => 1,
                (1, b'[') => 2,
                (2, b'0') => 3,
                (2, b'2') => 4,
                _ => 0,
            };
        }
        None
    }

    fn row_frame(screen: &Screen, row: u16) -> Option<GuardFrame> {
        if screen.cell(row, 0)?.contents() != "E"
            || screen.row_wrapped(row)
            || row > 0 && screen.row_wrapped(row - 1)
        {
            return None;
        }
        let line = screen.rows(0, screen.size().1).nth(usize::from(row))?;
        GuardFrame::parse(line.trim_end_matches(' ').as_bytes())
    }

    fn finished_repaint(&self) -> Option<&'static str> {
        let reason = self.repaint?;
        let screen = self.parser.screen();
        // Scrolling may move the completed repaint to another visible row.
        (0..screen.size().0)
            .any(|row| Self::row_frame(screen, row) == Some(GuardFrame::Refused(reason)))
            .then_some(reason)
    }
}

struct Output<'a> {
    worker: &'a Worker<'a>,
    ready: Sender<()>,
    marks: size::Marks,
    prelude: Vec<u8>,
    refusal: Option<&'static str>,
    conpty_frames: Option<ConptyFrames>,
    phase: OutputPhase,
    conpty: bool,
}

impl<'a> Output<'a> {
    fn new(worker: &'a Worker<'a>, ready: Sender<()>, conpty: bool) -> Self {
        Self {
            worker,
            ready,
            marks: size::Marks::default(),
            prelude: Vec::new(),
            refusal: None,
            conpty_frames: None,
            phase: OutputPhase::AwaitOwner,
            conpty,
        }
    }

    fn process(&mut self, bytes: &[u8]) {
        let mut marks = std::mem::take(&mut self.marks);
        marks.split(bytes, |piece| match piece {
            size::Piece::Output(bytes) => self.take(bytes),
            // ConPTY draws the screen for its own size, whatever the session's is.
            _ if self.conpty => {}
            size::Piece::Size(size) => self.worker.told_size(size),
            size::Piece::Takes => self.worker.state.lock().unwrap().size.takes = true,
            size::Piece::Taken => {
                // Also where it took too long for the key that asked.
                self.worker.state.lock().unwrap().size.takes = true;
                let _ = self.worker.taken.0.try_send(());
            }
        });
        self.marks = marks;
    }

    fn take(&mut self, bytes: &[u8]) {
        if self.phase == OutputPhase::Attached {
            self.worker.output(bytes, false);
            return;
        }
        let previous_len = self.prelude.len();
        self.prelude.extend(bytes);
        let mut owned_end = 0;
        if self.phase == OutputPhase::AwaitOwner && self.refusal.is_none() {
            let frame = if self.conpty {
                let size = self.worker.state.lock().unwrap().parser.screen().size();
                self.conpty_frames
                    .get_or_insert_with(|| ConptyFrames::new(size))
                    .process(bytes, size)
                    .map(|(index, frame)| {
                        let end = previous_len + index + 1;
                        // The cursor move or erase that completes the owner row can also
                        // begin (or finish) the attach marker.
                        let boundary = [b"\x1b[H".as_slice(), CONPTY_CLEAR[0], CONPTY_CLEAR[1]]
                            .into_iter()
                            .find(|code| self.prelude[..end].ends_with(code));
                        (end - boundary.map_or(0, <[u8]>::len), frame)
                    })
            } else if bytes.contains(&b'\n') {
                guard_frames(&self.prelude)
                    .find_map(|(end, line)| GuardFrame::parse(line).map(|frame| (end, frame)))
            } else {
                None
            };
            match frame {
                Some((end, GuardFrame::Owned)) => {
                    self.phase = OutputPhase::AwaitAttach;
                    self.conpty_frames = None;
                    owned_end = end;
                }
                Some((_, GuardFrame::Refused(reason))) => self.refusal = Some(reason),
                None => {}
            }
        }
        let attached_end = if self.phase == OutputPhase::AwaitAttach {
            [ATTACHED]
                .into_iter()
                .chain(
                    // ConPTY translates the client's output into its own VT screen updates.
                    self.conpty.then_some(CONPTY_CLEAR).into_iter().flatten(),
                )
                .find_map(|code| {
                    find(&self.prelude[owned_end..], code).map(|i| owned_end + i + code.len())
                })
        } else {
            None
        };
        if self.conpty {
            // Reply to ConPTY without rendering the SSH prelude. Revisit only the
            // three bytes that could start a query completed by this read.
            let start = previous_len.saturating_sub(3);
            let end = attached_end.unwrap_or(self.prelude.len());
            let pending = &self.prelude[start..end];
            for (offset, _) in pending.iter().enumerate().filter(|&(_, byte)| *byte == 0x1b) {
                let suffix = &pending[offset..];
                let (len, reply) = if suffix.starts_with(b"\x1b[6n") {
                    (4, b"\x1b[1;1R".as_slice())
                } else if suffix.starts_with(b"\x1b[c") {
                    (3, DA1_REPLY)
                } else if suffix.starts_with(b"\x1b[0c") {
                    (4, DA1_REPLY)
                } else {
                    continue;
                };
                if start + offset + len > previous_len {
                    let state = self.worker.state.lock().unwrap();
                    state.parser.callbacks().reply(|| reply.to_vec());
                }
            }
        }
        if let Some(end) = attached_end {
            self.phase = OutputPhase::Attached;
            self.worker.output(&self.prelude[end..], true);
            let _ = self.ready.try_send(());
            self.prelude = Vec::new();
        } else {
            let discard = owned_end.max(self.prelude.len().saturating_sub(4096));
            self.prelude.drain(..discard);
        }
    }

    fn ended(&mut self) -> OutputEnd {
        OutputEnd {
            reason: (self.phase != OutputPhase::Attached).then(|| {
                // ConPTY can put cursor escapes on the same line as OpenSSH's error.
                // Report a fixed message rather than rendering the raw control sequence.
                if self.phase == OutputPhase::AwaitOwner
                    && find(&self.prelude, b"PTY allocation request failed").is_some()
                {
                    return "SSH denied terminal allocation. Check PTY permissions for this key and host.".into();
                }
                diagnostic(&self.prelude).unwrap_or_else(|| "Terminal session is unavailable".into())
            }),
            refusal: if self.phase == OutputPhase::AwaitOwner {
                self.refusal
                    .take()
                    .or_else(|| self.conpty_frames.as_ref()?.finished_repaint())
                    .map(str::to_owned)
            } else {
                None
            },
        }
    }
}

struct OutputEnd {
    reason: Option<String>,
    refusal: Option<String>,
}

impl OutputEnd {
    fn classify(self, exit: Option<u32>) -> Result<(), AttachFailure> {
        if exit == Some(REFUSAL_EXIT) && let Some(reason) = self.refusal {
            return Err(AttachFailure::Permanent(reason));
        }
        self.reason.map_or(Ok(()), |reason| Err(AttachFailure::Transient(reason)))
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

async fn deadline(ready: Receiver<()>) -> Result<(), AttachFailure> {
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

async fn stopped(stop: &Receiver<()>) -> Result<(), AttachFailure> {
    let _ = stop.recv().await;
    Ok(())
}

async fn controls(worker: &Worker<'_>, master: &dyn MasterPty, events: Receiver<()>) -> Result<(), AttachFailure> {
    while events.recv().await.is_ok() {
        worker.apply_controls(master)?;
        future::yield_now().await;
    }
    Ok(())
}

#[cfg(unix)]
fn run_pty(
    PtyPair { master, slave }: PtyPair,
    command: CommandBuilder,
    worker: &Worker<'_>,
    writes: InputReceiver,
    events: Receiver<()>,
    frames: Receiver<()>,
    stop: &Receiver<()>,
) -> Result<(), AttachFailure> {
    use std::{fs::File, os::fd::BorrowedFd, io::ErrorKind};
    let mut child = spawn_attach(slave, command)?;
    let fd = master.as_raw_fd().ok_or("Terminal PTY has no file descriptor")?;
    // SAFETY: master keeps this descriptor alive, and the reactor owns a duplicate.
    let fd = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned().map_err(|err| format!("Clone terminal PTY: {err}"))?;
    let io = smol::Async::new(File::from(fd)).map_err(|err| format!("Watch terminal PTY: {err}"))?;
    let (ready, connected) = channel::bounded(1);
    let reader = async {
        let mut output = Output::new(worker, ready, false);
        let mut buf = [0; 8192];
        loop {
            match io.read_with(|mut file| file.read(&mut buf)).await {
                Ok(0) => break,
                Ok(n) => output.process(&buf[..n]),
                Err(err) if err.raw_os_error() == Some(libc::EIO) => break,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(format!("Read terminal PTY: {err}").into()),
            }
            future::yield_now().await;
        }
        let end = output.ended();
        let exit = if end.refusal.is_some() { child.refusal_status().await } else { None };
        end.classify(exit)
    };
    let watch = WriteWatch::new(&writes, worker.write_timeout);
    let writer = write_nonblocking_pty(worker, &watch, async |item, remaining| {
        io.write_with(|mut file| {
            if remaining.len() == item.bytes.len() && !item.may_start(worker) {
                return Ok(None);
            }
            file.write(remaining).map(Some)
        }).await
    }, Timer::at);
    smol::block_on(future::or(stopped(stop), future::or(
        future::or(deadline(connected), worker.publish(frames)),
        future::or(watch.expired(), future::or(reader, future::or(controls(worker, &*master, events), writer))),
    )))
}

#[cfg(any(unix, test))]
async fn write_nonblocking_pty<T: Future>(
    worker: &Worker<'_>,
    watch: &WriteWatch<'_>,
    write: impl AsyncFn(&QueuedInput, &[u8]) -> std::io::Result<Option<usize>>,
    at: impl Fn(Instant) -> T,
) -> Result<(), AttachFailure> {
    'input: while let Some(mut item) = watch.writes.recv().await {
        item.settle(worker);
        if !item.may_start(worker) || !worker.sends(&mut item) {
            continue;
        }
        if (item.paste.is_none() || !item.claim.is_empty()) && !watch.begin(&item) {
            break;
        }
        if !item.claim.is_empty() && worker.takes(&at).await {
            item.claim = b"";
            at(Instant::now() + CLAIM_DELAY).await;
            watch.progress();
        }
        for (part, mut remaining) in item.parts() {
            if part == Part::Enter && !remaining.is_empty() {
                at(Instant::now() + SUBMIT_DELAY).await;
                if !watch.begin(&item) {
                    break 'input;
                }
            }
            while !remaining.is_empty() {
                let first_paste = item.paste.as_ref().filter(|_| part == Part::Bytes && remaining.len() == item.bytes.len());
                let result = if let Some(paste) = first_paste {
                    // Waiting for the first nonblocking write is safe to cancel without closing the PTY.
                    future::or(async {
                        at(paste.deadline + PASTE_FINISH_GRACE).await;
                        paste.permit.refuse(MENTION_PASTE_TIMED_OUT);
                        Ok(None)
                    }, write(&item, remaining)).await
                } else {
                    write(&item, remaining).await
                };
                match result {
                    Ok(None) => continue 'input,
                    Ok(Some(0)) => return Err("Terminal PTY stopped taking input".into()),
                    Ok(Some(n)) => remaining = &remaining[n..],
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(format!("Write terminal PTY: {err}").into()),
                }
                if !remaining.is_empty() {
                    if first_paste.is_some() {
                        if !watch.begin(&item) {
                            break 'input;
                        }
                    } else {
                        watch.progress();
                    }
                    future::yield_now().await;
                }
            }
            if part == Part::Claim {
                at(Instant::now() + CLAIM_DELAY).await;
                watch.progress();
            }
        }
        let finished = Instant::now();
        if watch.finish() {
            item.confirm(finished);
        }
        future::yield_now().await;
    }
    Ok(())
}

#[cfg(windows)]
fn run_pty(
    PtyPair { master, slave }: PtyPair,
    command: CommandBuilder,
    worker: &Worker<'_>,
    writes: InputReceiver,
    events: Receiver<()>,
    frames: Receiver<()>,
    stop: &Receiver<()>,
) -> Result<(), AttachFailure> {
    let reader = master.try_clone_reader().map_err(|err| format!("Read terminal PTY: {err}"))?;
    let writer = master.take_writer().map_err(|err| format!("Open terminal PTY input: {err}"))?;
    with_conpty_io(reader, writer, worker, writes, move |connected, end, watch, cancel_writer| {
        if stop.is_closed() {
            return Ok(());
        }
        let child = spawn_attach(slave, command)?;
        let mut killer = child.child.clone_killer();
        let (exited, exit) = channel::bounded(1);
        thread::scope(|scope| {
            scope.spawn(move || {
                let _ = exited.try_send(child.wait());
            });
            let mut drained = None;
            let result = smol::block_on(future::or(
                async {
                    future::or(stopped(stop), future::or(deadline(connected), worker.publish(frames))).await.map(|()| None)
                },
                future::or(
                    future::or(watch.expired(), async { controls(worker, &*master, events).await.map(|()| None) }),
                    future::or(async {
                        exit.recv().await.map_err(|err| format!("Wait for terminal child: {err}"))?
                            .map(|status| Some(status.exit_code()))
                            .map_err(|err| format!("Wait for terminal child: {err}").into())
                    }, async {
                        drained = Some(end.recv().await.map_err(|_| "Read terminal output ended without a result")??);
                        future::pending().await
                    }),
                ),
            ));
            if !matches!(result, Ok(Some(_))) {
                let _ = killer.kill();
            }
            if worker.state.lock().unwrap().ready || watch.is_stopped() {
                cancel_writer();
            }
            // Keep draining output, and keep startup cursor replies live unless input stalled.
            drop(master);
            match result? {
                Some(code) => match drained {
                    Some(output) => output,
                    None => end.recv_blocking().map_err(|_| "Read terminal output ended without a result")??,
                }.classify(Some(code)),
                None => Ok(()),
            }
        })
    })
}

#[cfg(any(windows, test))]
fn with_conpty_io(
    mut reader: impl Read + Send,
    mut writer: impl Write + Send,
    worker: &Worker<'_>,
    writes: InputReceiver,
    run: impl FnOnce(Receiver<()>, Receiver<Result<OutputEnd, AttachFailure>>, &WriteWatch<'_>, &dyn Fn()) -> Result<(), AttachFailure>,
) -> Result<(), AttachFailure> {
    let (ready, connected) = channel::bounded(1);
    let (ended, end) = channel::bounded(1);
    let watch = WriteWatch::new(&writes, worker.write_timeout);
    #[cfg(windows)]
    let (write_handle, handle) = channel::bounded(1);
    thread::scope(|scope| {
        let reader_end = ended.clone();
        let writes = &writes;
        scope.spawn(move || {
            let mut output = Output::new(worker, ready, true);
            let mut buf = [0; 8192];
            let result = loop {
                match reader.read(&mut buf) {
                    Ok(0) => break output.ended(),
                    Ok(n) => output.process(&buf[..n]),
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break output.ended(),
                }
            };
            // Keep accepting terminal replies until ConPTY closes the output pipe.
            writes.close();
            let _ = reader_end.try_send(Ok(result));
        });
        let watch = &watch;
        let writer = scope.spawn(move || {
            #[cfg(windows)]
            {
                use std::os::windows::io::BorrowedHandle;
                use windows_sys::Win32::System::Threading::GetCurrentThread;
                // SAFETY: The pseudo-handle refers to this thread. The clone is a real handle.
                let result = unsafe { BorrowedHandle::borrow_raw(GetCurrentThread()) }.try_clone_to_owned();
                let available = result.is_ok();
                let _ = write_handle.try_send(result);
                if !available {
                    return;
                }
            }
            smol::block_on(async {
                while let Some(mut item) = writes.recv().await {
                    item.settle(worker);
                    if !item.may_start(worker) || !worker.sends(&mut item) {
                        continue;
                    }
                    if !watch.begin(&item) {
                        break;
                    }
                    let result = (|| {
                        for (part, mut remaining) in item.parts() {
                            if part == Part::Enter && !remaining.is_empty() {
                                thread::sleep(SUBMIT_DELAY);
                                watch.progress();
                            }
                            while !remaining.is_empty() && !watch.is_stopped() {
                                if part == Part::Bytes && remaining.len() == item.bytes.len()
                                    && item.paste.as_ref().is_some_and(|paste| paste.permit.is_closed())
                                {
                                    break;
                                }
                                // Synchronous pipe writes may wait for the entire requested chunk.
                                match writer.write(&remaining[..remaining.len().min(CONPTY_WRITE_CHUNK)]) {
                                    Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
                                    Ok(n) => {
                                        remaining = &remaining[n..];
                                        if !remaining.is_empty() {
                                            watch.progress();
                                        }
                                    }
                                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                                    Err(err) => return Err(err),
                                }
                            }
                            if !remaining.is_empty() {
                                return Ok(false);
                            }
                            if part == Part::Claim {
                                thread::sleep(CLAIM_DELAY);
                                watch.progress();
                            }
                        }
                        Ok(true)
                    })();
                    let finished = Instant::now();
                    if !watch.finish() {
                        break;
                    }
                    match result {
                        Ok(true) => item.confirm(finished),
                        Ok(false) => {}
                        Err(err) => {
                            let _ = ended.try_send(Err(format!("Write terminal PTY: {err}").into()));
                            break;
                        }
                    }
                }
            });
        });
        #[cfg(windows)]
        let handle = handle.recv_blocking().expect("ConPTY writer reports its handle")
            .map_err(|err| format!("Open terminal writer thread: {err}"))?;
        #[cfg(windows)]
        let cancel_writer = || {
            *watch.state.lock().unwrap() = WriteState::Stopped;
            writes.close();
            cancel_conpty_writer(&handle, || writer.is_finished());
        };
        #[cfg(not(windows))]
        let cancel_writer = || {};
        let result = run(connected, end, watch, &cancel_writer);
        writer.join().expect("ConPTY writer panicked");
        result
    })
}

#[cfg(windows)]
fn cancel_conpty_writer(handle: &std::os::windows::io::OwnedHandle, finished: impl Fn() -> bool) {
    use std::os::windows::io::AsRawHandle;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CancelSynchronousIo(thread: std::os::windows::io::RawHandle) -> i32;
    }

    // Cover a writer that was between the cancellation check and WriteFile.
    while !finished() {
        // SAFETY: The owned handle refers to the dedicated ConPTY writer thread.
        unsafe { CancelSynchronousIo(handle.as_raw_handle()); }
        thread::sleep(Duration::from_millis(1));
    }
}

pub(crate) fn release_focus(key: &Keystroke) -> bool {
    let m = key.modifiers;
    key.key == "escape" && m.shift && !m.alt && !m.function
        && (m.control && !m.platform || cfg!(target_os = "macos") && m.platform && !m.control)
}

pub(crate) fn paste(text: &str, bracketed: bool) -> Vec<u8> {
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

#[derive(Clone, Copy)]
pub(crate) enum MouseAction {
    Press(MouseButton),
    Drag(MouseButton),
    Release(MouseButton),
    Hover,
}

fn mouse_report(
    action: MouseAction,
    at: CellPoint,
    modifiers: Modifiers,
    screen: &VisibleScreen,
) -> Option<MouseReport> {
    use MouseAction::*;
    use MouseProtocolMode as Mode;
    let (button, motion) = match (screen.mouse_mode, action) {
        (Mode::None, _)
        | (Mode::Press, Drag(_) | Release(_))
        | (Mode::PressRelease, Drag(_)) => return None,
        (_, Press(button) | Release(button)) => (button, 0),
        (_, Drag(button)) => (button, 32),
        (Mode::AnyMotion, Hover) => return MouseReport::new(35, at, modifiers, false, screen),
        (_, Hover) => return None,
    };
    let button = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::Navigate(_) => return None,
    };
    let release = matches!(action, Release(_));
    let code = if release && screen.mouse_encoding != MouseProtocolEncoding::Sgr { 3 } else { button + motion };
    let modifiers = if screen.mouse_mode == Mode::Press { Modifiers::default() } else { modifiers };
    MouseReport::new(code, at, modifiers, release, screen)
}

#[derive(Clone, Copy, PartialEq)]
struct MouseReport {
    code: u8,
    cell: CellPoint,
    encoding: MouseProtocolEncoding,
    release: bool,
}

impl MouseReport {
    fn new(
        code: u8,
        (row, col): CellPoint,
        m: Modifiers,
        release: bool,
        screen: &VisibleScreen,
    ) -> Option<Self> {
        const LEGACY_MAX: u16 = 223;
        let (rows, cols) = screen.size();
        let x = col.min(cols - 1) + 1;
        let y = row.min(rows - 1) + 1;
        let encoding = screen.mouse_encoding;
        let cell = if encoding == MouseProtocolEncoding::Default {
            if !release && (x > LEGACY_MAX || y > LEGACY_MAX) {
                return None;
            }
            (y.min(LEGACY_MAX), x.min(LEGACY_MAX))
        } else {
            (y, x)
        };
        let code = code + 4 * u8::from(m.shift) + 8 * u8::from(m.alt) + 16 * u8::from(m.control);
        Some(Self { code, cell, encoding, release })
    }

    fn into_bytes(self) -> Vec<u8> {
        let Self { code, cell: (y, x), encoding, release } = self;
        match encoding {
            MouseProtocolEncoding::Sgr => {
                let suffix = if release { 'm' } else { 'M' };
                format!("\x1b[<{code};{x};{y}{suffix}").into_bytes()
            }
            MouseProtocolEncoding::Default => vec![0x1b, b'[', b'M', code + 32, x as u8 + 32, y as u8 + 32],
            MouseProtocolEncoding::Utf8 => format!("\x1b[M{}{}{}", (code + 32) as char,
                char::from_u32(u32::from(x) + 32).unwrap(), char::from_u32(u32::from(y) + 32).unwrap()).into_bytes(),
        }
    }
}

fn wheel(lines: i32, row: u16, col: u16, m: Modifiers, screen: &VisibleScreen) -> Vec<u8> {
    let code = if lines > 0 { 64 } else { 65 };
    MouseReport::new(code, (row, col), m, false, screen)
        .map_or_else(Vec::new, |report| {
            let event = report.into_bytes();
            let count = lines.unsigned_abs().min(64) as usize;
            if count == 1 { event } else { event.repeat(count) }
        })
}

#[cfg(test)]
pub(crate) use tests::{misdraw, record_input, screen_after};

#[cfg(test)]
mod tests {
    use super::*;
    use vt100::Color;

    fn output_fixture() -> (Shared, InputSender, InputReceiver) {
        let (input, writes) = input_channel();
        let shared = Shared {
            shown: Mutex::new(Snapshot::new(Status::Connecting, Arc::clone(&BLANK))),
            pending: Mutex::new(Pending::default()),
            controls: channel::bounded(1).0,
            dirty: channel::bounded(1).0,
            unseen: AtomicUsize::new(0),
            wake: channel::bounded(1).0,
            finished: AtomicBool::new(false),
            preview: AtomicBool::new(true),
            misdrawn: AtomicBool::new(false),
            paste_activity: Mutex::new(PasteActivity::default()),
            copied: Mutex::new(Copied::default()),
            signals: Mutex::new(Signals::default()),
        };
        (shared, input, writes)
    }

    /// The screen that `bytes` leave on a new terminal.
    pub(crate) fn screen_after(rows: u16, cols: u16, bytes: &str) -> Arc<VisibleScreen> {
        let (input, _) = input_channel();
        let mut terminal = Emulator::new(rows, cols, 0, input);
        terminal.process(bytes.as_bytes());
        terminal.frame(Instant::now()).unwrap().screen
    }

    pub(crate) fn record_input(screen: Arc<VisibleScreen>) -> (TerminalSession, InputReceiver, Receiver<()>) {
        let (mut shared, input, writes) = output_fixture();
        let snapshot = shared.shown.get_mut().unwrap();
        snapshot.status = Status::Ready;
        snapshot.screen = screen;
        let (stop, stopped) = channel::bounded(1);
        (TerminalSession { shared: Arc::new(shared), input, stop, worker: None, serial: next_serial() }, writes, stopped)
    }

    fn output_worker(shared: &Shared, input: InputSender) -> Worker<'_> {
        Worker {
            shared,
            write_timeout: INPUT_WRITE_TIMEOUT,
            taken: channel::bounded(1),
            state: Mutex::new(State {
                ready: false,
                parser: Emulator::new(3, 24, DEFAULT_SCROLLBACK, input),
                size: size::Size::new((3, 24)),
                arrives: None,
            }),
        }
    }

    /// Has `session` say that some of its screen is wrong.
    pub(crate) fn misdraw(session: &TerminalSession) {
        session.shared.misdrawn.store(true, Ordering::Relaxed);
    }

    #[test]
    fn the_screen_has_the_size_that_the_session_has_and_the_tiles_own_once_the_user_types() {
        let input = |bytes: &[u8], source| QueuedInput { bytes: bytes.to_vec(), source, claim: b"", paste: None, prompt: None };
        for conpty in [false, true] {
            let (shared, sender, _writes) = output_fixture();
            let worker = output_worker(&shared, sender);
            let (ready, _connected) = channel::bounded(1);
            let mut output = Output::new(&worker, ready, conpty);
            let size = || {
                let mut state = worker.state.lock().unwrap();
                (state.parser.screen().size(), state.parser.whole(Instant::now()).unwrap().guest)
            };
            // The last row of a session that is larger than the tile.
            output.process(b"\r\nEASL-OWNED\r\n\x1b]7717;easl 5 40\x07\x1b[2J\x1b[H\x1b[5;30Hstatus");
            if conpty {
                assert_eq!(size(), ((3, 24), false));
                continue;
            }
            assert_eq!(size(), ((5, 40), true));
            let shown = worker.state.lock().unwrap().parser.screen().contents();
            assert_eq!(shown.lines().nth(4).unwrap().trim(), "status");
            assert!(!shared.misdrawn.load(Ordering::Relaxed));

            // Whoever gave the session that size answers its program, and zmx drops what no one typed.
            assert!(!worker.sends(&mut input(b"\x1b[?1u", Source::Reply)));
            assert!(worker.sends(&mut input(b"\x1b[I", Source::Report)));
            assert_eq!(size(), ((5, 40), true));
            assert!(worker.sends(&mut input(b"\x03", Source::User)));
            assert_eq!(size(), ((3, 24), false));
            assert!(worker.sends(&mut input(b"\x1b[?1u", Source::Reply)));
            // From before the session heard of that key.
            output.process(b"\x1b]7717;easl 5 40\x07");
            assert_eq!(size(), ((3, 24), false));
            assert!(!shared.misdrawn.load(Ordering::Relaxed));

            // Another viewer types later, and the program draws for its size before the script says so.
            worker.state.lock().unwrap().size = size::Size::new((3, 24));
            output.process(b"\x1b[5;30Hstatus\x1b]7717;easl 5 40\x07");
            assert_eq!(size(), ((5, 40), true));
            assert!(shared.misdrawn.load(Ordering::Relaxed));
        }
    }

    #[test]
    fn a_short_answer_shows_before_a_frame_is_over_and_a_screen_in_parts_after_it() {
        let shows = |bytes: &[u8]| {
            let (shared, input, _writes) = output_fixture();
            let (dirty, frames) = channel::bounded(1);
            let (wake, woken) = channel::bounded(1);
            let shared = Shared { dirty, wake, ..shared };
            let worker = output_worker(&shared, input);
            smol::block_on(future::or(async { worker.publish(frames).await.unwrap(); unreachable!() }, async {
                worker.output(b"ready", true);
                woken.recv().await.unwrap();
                Timer::after(FRAME).await;
                let started = Instant::now();
                worker.output(bytes, false);
                woken.recv().await.unwrap();
                started.elapsed()
            }))
        };
        // A busy machine can hold back any one of them.
        assert!((0..50).map(|_| shows(b"k")).min().unwrap() < FRAME);
        assert!((0..5).map(|_| shows(&[b'k'; ECHO + 1])).min().unwrap() >= FRAME);
    }

    /// Keeps each write apart.
    struct Writes<'a>(&'a mut Vec<Vec<u8>>);

    impl Write for Writes<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.push(bytes.to_vec());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn only_the_first_key_that_zmx_may_drop_goes_after_others_and_no_report_does() {
        let (session, writes, _stopped) = record_input(Arc::clone(&BLANK));
        let worker = output_worker(&session.shared, session.input.clone());
        worker.output(b"", true);
        session.report(b"\x1b[I");
        session.input.reply(|| b"\x1b[?62;22c".to_vec());
        session.write(b"\x03".to_vec());
        session.write(b"\x1b".to_vec());
        let mut written = Vec::new();
        with_conpty_io(&b"^C"[..], Writes(&mut written), &worker, writes, |_, _, _, _| Ok(())).unwrap();
        assert_eq!(written, [b"\x1b[I".as_slice(), b"\x1b[?62;22c", b"\"", b"\x7f", b"\x03", b"\x1b"]);
    }

    #[test]
    fn confirmed_paste_uses_live_mode_at_the_writer_not_the_published_frame() {
        for live in [false, true] {
            let mut frame = Parser::new(3, 24, 0);
            if !live {
                frame.process(b"\x1b[?2004h");
            }
            let (session, writes, _stopped) = record_input(Arc::new(VisibleScreen::new(frame.screen())));
            let worker = output_worker(&session.shared, session.input.clone());
            worker.output(b"\x1b[?2004h", true);
            let receipt = session.paste_confirmed(BracketedPaste::new("safe\ntext"), Instant::now() + Duration::from_secs(30)).unwrap();
            if !live {
                worker.output(b"\x1b[?2004l", false);
            }
            session.write(b"next key".to_vec());
            let mut bytes = Vec::new();
            with_conpty_io(&b""[..], &mut bytes, &worker, writes, |_, _, _, _| Ok(())).unwrap();
            if live {
                assert_eq!(smol::block_on(receipt.received()), Ok(()));
                assert_eq!(bytes, b"\x1b[200~safe\rtext\x1b[201~next key");
            } else {
                assert_eq!(smol::block_on(receipt.received()), Err(MENTION_PASTE_MODE_OFF));
                assert_eq!(bytes, b"next key");
            }
        }
    }

    #[test]
    fn a_prompt_lands_whole_and_then_enter_runs_it_once() {
        for (paste, text, expected) in [
            (true, "first\nsecond", Ok(&b"\x1b[200~first\rsecond\x1b[201~\rnext key"[..])),
            (false, "one line", Ok(b"one line\rnext key")),
            // Its first line would run on its own.
            (false, "first\nsecond", Err(MENTION_PASTE_MODE_OFF)),
        ] {
            let (session, writes, _stopped) = record_input(Arc::clone(&BLANK));
            let worker = output_worker(&session.shared, session.input.clone());
            worker.output(if paste { b"\x1b[?2004h" } else { b"\x1b[?2004l" }, true);
            let (permit, receipt) = PastePermit::new();
            session.queue_paste(PendingPaste::prompt(text, Instant::now() + Duration::from_secs(30), permit)).unwrap();
            session.write(b"next key".to_vec());
            let mut bytes = Vec::new();
            with_conpty_io(&b""[..], &mut bytes, &worker, writes, |_, _, _, _| Ok(())).unwrap();
            assert_eq!(smol::block_on(receipt.received()), expected.map(drop));
            assert_eq!(bytes, expected.unwrap_or(b"next key"));
        }
    }

    #[test]
    fn a_paste_started_before_its_deadline_keeps_the_attach_after_a_late_write() {
        let parser = Parser::new(3, 24, 0);
        let (session, writes, _stopped) = record_input(Arc::new(VisibleScreen::new(parser.screen())));
        let worker = output_worker(&session.shared, session.input.clone());
        worker.output(b"\x1b[?2004h", true);
        let deadline = Instant::now() + Duration::from_secs(30);
        let receipt = session.paste_confirmed(BracketedPaste::new("late"), deadline).unwrap();
        let item = writes.next().unwrap();
        assert!(item.may_start(&worker));
        let finished = deadline + Duration::from_secs(1);
        assert!(matches!(session.paste_hold(finished), PasteHold::Writing));
        item.confirm(finished);

        assert_eq!(smol::block_on(receipt.received()), Err(MENTION_PASTE_TIMED_OUT));
        let PasteHold::SettlingUntil(until) = session.paste_hold(finished) else {
            panic!("a late PTY write must not immediately retire the attach");
        };
        assert_eq!(until, finished + Duration::from_secs(2));
        assert!(matches!(session.paste_hold(until), PasteHold::None));
    }

    #[test]
    fn a_successful_paste_releases_its_hold_two_seconds_after_the_write() {
        let (session, writes, _stopped) = record_input(Arc::clone(&BLANK));
        let worker = output_worker(&session.shared, session.input.clone());
        worker.output(b"\x1b[?2004h", true);
        session.set_preview(false);
        let before = Instant::now();
        let deadline = before + Duration::from_secs(30);
        let receipt = session.paste_confirmed(BracketedPaste::new("prompt"), deadline).unwrap();
        let mut bytes = Vec::new();
        with_conpty_io(&b""[..], &mut bytes, &worker, writes, |_, _, _, _| Ok(())).unwrap();
        let after = Instant::now();

        assert_eq!(bytes, b"\x1b[200~prompt\x1b[201~");
        assert_eq!(smol::block_on(receipt.received()), Ok(()));
        let PasteHold::SettlingUntil(until) = session.paste_hold(before) else {
            panic!("the attach did not wait for forwarding");
        };
        let grace = Duration::from_secs(2);
        assert!((before + grace..=after + grace).contains(&until));
        assert!(matches!(session.paste_hold(until), PasteHold::None));
    }

    #[cfg(unix)]
    fn wait_for_pty_to_be_ready(session: &TerminalSession, events: &Receiver<()>, bracketed_paste: bool) {
        smol::block_on(future::or(async {
            loop {
                let snapshot = session.snapshot();
                // The owner marker and the escape sequence enabling paste can arrive in separate reads.
                if snapshot.status == Status::Ready && (!bracketed_paste || snapshot.screen.bracketed_paste) {
                    break;
                }
                assert!(!session.is_finished(), "attach did not become ready: {:?}", snapshot.status);
                events.recv().await.unwrap();
            }
        }, async {
            Timer::after(Duration::from_secs(20)).await;
            panic!("attach did not reach ready state with bracketed paste required={bracketed_paste}");
        }));
    }

    #[cfg(unix)]
    fn slow_pty_reader_receives_input(framed: bool) {
        let temp = tempfile::tempdir().unwrap();
        let capture = temp.path().join("capture");
        let mut command = CommandBuilder::new("/bin/sh");
        command.env("CAPTURE", &capture);
        command.args(["-c", r#"
            stty raw -echo || exit 1
            printf '\r\nEASL-OWNED\r\n\033[2J\033[H\033[?2004h'
            i=0
            while [ "$i" -lt 48 ]; do
                # Do not read ahead on the PTY between paced blocks.
                dd bs=16384 count=1 iflag=fullblock status=none || exit 1
                i=$((i + 1))
                sleep 0.05
            done > "$CAPTURE.partial"
            mv "$CAPTURE.partial" "$CAPTURE" || exit 1
            exec sleep 30
        "#]);
        let (wake, events) = channel::bounded(1);
        let session = TerminalSession::start_with_command(
            PtySize::default(), wake, Role::Shown, Duration::from_secs(1), |_| Ok(command),
        ).unwrap();
        wait_for_pty_to_be_ready(&session, &events, framed);
        let text = "a".repeat(48 * 16384 - if framed { 12 } else { 0 });
        let receipt = if framed {
            Some(session.paste_confirmed(BracketedPaste::new(&text), Instant::now() + Duration::from_secs(30)).unwrap())
        } else {
            session.write(text.as_bytes().to_vec());
            None
        };
        smol::block_on(future::or(async {
            if let Some(receipt) = receipt {
                assert_eq!(receipt.received().await, Ok(()));
            }
            while !capture.is_file() {
                assert!(!session.is_finished(), "attach ended while input was flowing: {:?}", session.snapshot().status);
                Timer::after(Duration::from_millis(25)).await;
            }
        }, async {
            // Only a hang ends here: a busy Mac takes several seconds to start dd and sleep 48 times.
            Timer::after(Duration::from_secs(30)).await;
            panic!("reader did not receive the input");
        }));
        let bytes = std::fs::read(capture).unwrap();
        if framed {
            assert_eq!(bytes.strip_prefix(b"\x1b[200~").and_then(|bytes| bytes.strip_suffix(b"\x1b[201~")), Some(text.as_bytes()));
        } else {
            assert_eq!(bytes, text.as_bytes());
        }
        assert!(session.ready());
        session.stop();
        session.join();
    }

    #[cfg(unix)]
    #[test]
    fn slow_pty_reader_receives_plain_input() {
        slow_pty_reader_receives_input(false);
    }

    #[cfg(unix)]
    #[test]
    fn slow_pty_reader_receives_the_complete_paste_frame() {
        slow_pty_reader_receives_input(true);
    }

    #[test]
    fn slow_conpty_pastes_respect_the_receipt_deadline_and_finish_cap() {
        for (chunks, completes) in [(48, true), (96, false)] {
            let (mut peer, pipe) = std::io::pipe().unwrap();
            let (session, writes, _stopped) = record_input(Arc::clone(&BLANK));
            let mut worker = output_worker(&session.shared, session.input.clone());
            worker.write_timeout = Duration::from_secs(1);
            worker.output(b"\x1b[?2004h", true);
            let size = chunks * 16384;
            let text = "a".repeat(size - 12);
            let start = Instant::now();
            let deadline = start + Duration::from_millis(1500);
            let receipt = session.paste_confirmed(BracketedPaste::new(&text), deadline).unwrap();
            let (drained, done) = channel::bounded::<()>(1);
            let reader = thread::spawn(move || {
                let mut bytes = Vec::with_capacity(size);
                for chunk in 0..chunks {
                    // Keep scheduler delays from accumulating across chunks.
                    let read_at = start + Duration::from_millis(50 * chunk as u64);
                    thread::sleep(read_at.saturating_duration_since(Instant::now()));
                    if (&mut peer).take(16384).read_to_end(&mut bytes).unwrap() < 16384 {
                        break;
                    }
                }
                drained.close();
                bytes
            });
            let result = with_conpty_io(&b""[..], pipe, &worker, writes, |_, _, watch, cancel| {
                let result = smol::block_on(future::or(watch.expired(), future::or(async {
                    let _ = done.recv().await;
                    Ok(())
                }, async {
                    Timer::after(Duration::from_secs(7)).await;
                    Err("Paced ConPTY write did not end".into())
                })));
                if result.is_err() {
                    cancel();
                }
                result
            });
            let bytes = reader.join().unwrap();
            assert_eq!(smol::block_on(receipt.received()), Err(MENTION_PASTE_TIMED_OUT));
            if completes {
                assert_eq!(result, Ok(()));
                assert_eq!(bytes.strip_prefix(b"\x1b[200~").and_then(|bytes| bytes.strip_suffix(b"\x1b[201~")), Some(text.as_bytes()));
            } else {
                assert_eq!(result, Err(INPUT_TIMED_OUT.into()));
                assert!(bytes.len() >= 40 * 16384, "the write timed out before the finish grace");
                assert!(bytes.len() < size && bytes.starts_with(b"\x1b[200~"));
                assert!(matches!(session.paste_hold(Instant::now()), PasteHold::None));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn stalled_paste_times_out_and_reaps_the_attach_before_releasing_its_slot() {
        let temp = tempfile::tempdir().unwrap();
        let pid_file = temp.path().join("attach.pid");
        let mut command = CommandBuilder::new("/bin/sh");
        command.env("PID_FILE", &pid_file);
        command.args(["-c", r#"
            stty raw -echo || exit 1
            printf '%s\n' "$$" > "$PID_FILE"
            printf '\r\nEASL-OWNED\r\n\033[2J\033[H\033[?2004h'
            exec sleep 30
        "#]);
        let (wake, events) = channel::bounded(1);
        let session = TerminalSession::start_with_command(
            PtySize::default(), wake, Role::Hidden, Duration::from_millis(100), |_| Ok(command),
        ).unwrap();
        wait_for_pty_to_be_ready(&session, &events, false);
        let pid: libc::pid_t = std::fs::read_to_string(pid_file).unwrap().trim().parse().unwrap();
        let receipt = session.paste_confirmed(
            BracketedPaste::new(&"a".repeat(1024 * 1024)), Instant::now() + Duration::from_secs(5),
        ).unwrap();
        smol::block_on(future::or(async {
            assert_eq!(receipt.received().await, Err(MENTION_PASTE_TIMED_OUT));
            while !session.is_finished() {
                events.recv().await.unwrap();
            }
        }, async {
            Timer::after(Duration::from_secs(3)).await;
            panic!("stalled attach was not reaped");
        }));
        assert!(matches!(session.paste_hold(Instant::now()), PasteHold::None));
        assert_eq!(session.snapshot().status, Status::Unavailable(INPUT_TIMED_OUT.into()));
        // SAFETY: Signal 0 checks process existence without sending a signal.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        session.join();
    }

    #[cfg(windows)]
    #[test]
    fn stalled_conpty_pipe_write_is_cancelled_before_join() {
        let (peer, pipe) = std::io::pipe().unwrap();
        let (session, writes, _stopped) = record_input(Arc::clone(&BLANK));
        let mut worker = output_worker(&session.shared, session.input.clone());
        worker.write_timeout = Duration::from_millis(100);
        worker.output(b"\x1b[?2004h", true);
        let receipt = session.paste_confirmed(
            BracketedPaste::new(&"a".repeat(1024 * 1024)), Instant::now() + Duration::from_secs(5),
        ).unwrap();
        let (joined, done) = channel::bounded::<()>(1);
        let peer_guard = thread::spawn(move || {
            let cancelled = smol::block_on(future::or(async {
                let _ = done.recv().await;
                true
            }, async {
                Timer::after(Duration::from_secs(3)).await;
                false
            }));
            drop(peer);
            cancelled
        });
        let result = with_conpty_io(&b""[..], pipe, &worker, writes, |_, _, watch, cancel| {
            let result = smol::block_on(future::or(watch.expired(), async {
                Timer::after(Duration::from_secs(3)).await;
                Err("Input watchdog did not fire".into())
            }));
            cancel();
            result
        });
        joined.close();
        assert!(peer_guard.join().unwrap(), "closing the pipe was needed to unblock the write");
        assert_eq!(result, Err(INPUT_TIMED_OUT.into()));
        assert_eq!(smol::block_on(receipt.received()), Err(MENTION_PASTE_TIMED_OUT));
        assert!(matches!(session.paste_hold(Instant::now()), PasteHold::None));
    }

    #[test]
    fn expired_or_abandoned_queued_pastes_never_write_bytes() {
        let frame = Parser::new(3, 24, 0);
        let (session, writes, _stopped) = record_input(Arc::new(VisibleScreen::new(frame.screen())));
        let worker = output_worker(&session.shared, session.input.clone());
        worker.output(b"\x1b[?2004h", true);
        session.write(b"earlier key".to_vec());
        let expired = session.paste_confirmed(BracketedPaste::new("expired"), Instant::now()).unwrap();
        let abandoned = session.paste_confirmed(BracketedPaste::new("abandoned"), Instant::now() + Duration::from_secs(30)).unwrap();
        drop(abandoned);
        let (permit, refused) = PastePermit::new();
        session.queue_paste(PendingPaste::new(BracketedPaste::new("revoked"), Instant::now() + Duration::from_secs(30), permit.clone())).unwrap();
        permit.refuse(MENTION_PASTE_NOT_READY);
        session.write(b"later key".to_vec());

        let mut bytes = Vec::new();
        with_conpty_io(&b""[..], &mut bytes, &worker, writes, |_, _, _, _| Ok(())).unwrap();
        assert_eq!(smol::block_on(expired.received()), Err(MENTION_PASTE_TIMED_OUT));
        assert_eq!(smol::block_on(refused.received()), Err(MENTION_PASTE_NOT_READY));
        assert_eq!(bytes, b"earlier keylater key");
    }

    #[test]
    fn abandoned_paste_waiting_for_its_first_byte_releases_the_attach_at_the_finish_cap() {
        let (session, writes, _stopped) = record_input(Arc::clone(&BLANK));
        let worker = output_worker(&session.shared, session.input.clone());
        worker.output(b"\x1b[?2004h", true);
        let deadline = Instant::now() + Duration::from_secs(30);
        let receipt = session.paste_confirmed(BracketedPaste::new("abandoned"), deadline).unwrap();
        let watch = WriteWatch::new(&writes, Duration::ZERO);
        let (advance, cap) = channel::bounded::<()>(1);
        let (wrote, written) = channel::bounded(1);
        let mut writer = std::pin::pin!(write_nonblocking_pty(&worker, &watch, async |item, bytes| {
            if item.paste.is_some() {
                future::pending().await
            } else {
                wrote.try_send(bytes.to_vec()).unwrap();
                Ok(Some(bytes.len()))
            }
        }, |at| {
            assert_eq!(at, deadline + Duration::from_secs(2));
            async { cap.recv().await.unwrap() }
        }));
        assert!(smol::block_on(future::poll_once(writer.as_mut())).is_none());
        assert!(smol::block_on(future::poll_once(watch.expired::<()>())).is_none());
        drop(receipt);
        session.write(b"next key".to_vec());
        assert!(matches!(session.paste_hold(deadline), PasteHold::Writing));
        assert!(written.try_recv().is_err());

        advance.try_send(()).unwrap();
        assert!(smol::block_on(future::poll_once(writer.as_mut())).is_none());
        assert_eq!(written.try_recv().unwrap(), b"next key");
        assert!(matches!(session.paste_hold(deadline + Duration::from_secs(2)), PasteHold::None));
        assert!(session.ready());
    }

    #[test]
    fn the_first_key_in_a_session_of_another_size_goes_alone_once_the_guard_script_took_it() {
        for (offers, takes, typed) in [(true, true, &b"\x1b"[..]), (true, false, b"\"\x7f\x1b"), (false, false, b"\"\x7f\x1b")] {
            let (session, writes, _stopped) = record_input(Arc::clone(&BLANK));
            let worker = output_worker(&session.shared, session.input.clone());
            worker.state.lock().unwrap().size.takes = offers;
            worker.told_size((40, 90));
            session.write(b"\x1b".to_vec());
            let watch = WriteWatch::new(&writes, INPUT_WRITE_TIMEOUT);
            let written = std::cell::RefCell::new(Vec::new());
            let mut writer = std::pin::pin!(write_nonblocking_pty(&worker, &watch, async |_, bytes| {
                written.borrow_mut().extend_from_slice(bytes);
                Ok(Some(bytes.len()))
            }, |_| async {
                if std::mem::take(&mut worker.shared.pending.lock().unwrap().take) && takes {
                    worker.taken.0.try_send(()).unwrap();
                    future::pending().await
                }
            }));
            for _ in 0..4 {
                assert!(smol::block_on(future::poll_once(writer.as_mut())).is_none());
            }
            assert_eq!(written.borrow().as_slice(), typed, "{offers} {takes}");
        }
    }

    #[test]
    fn invalidating_a_started_paste_keeps_the_pty_frame_but_refuses_its_receipt() {
        let (session, writes, _stopped) = record_input(Arc::clone(&BLANK));
        let worker = output_worker(&session.shared, session.input.clone());
        worker.output(b"\x1b[?2004h", true);
        let deadline = Instant::now() + Duration::from_secs(30);
        let (permit, receipt) = PastePermit::new();
        session.queue_paste(PendingPaste::new(BracketedPaste::new("context"), deadline, permit.clone())).unwrap();
        let watch = WriteWatch::new(&writes, INPUT_WRITE_TIMEOUT);
        let (advance, proceed) = channel::bounded(1);
        let written = std::cell::RefCell::new(Vec::new());
        let mut writer = std::pin::pin!(write_nonblocking_pty(&worker, &watch, async |item, bytes| {
            if item.paste.is_some() && bytes.len() == item.bytes.len() {
                written.borrow_mut().extend_from_slice(&bytes[..6]);
                return Ok(Some(6));
            }
            proceed.recv().await.unwrap();
            written.borrow_mut().extend_from_slice(bytes);
            Ok(Some(bytes.len()))
        }, |_| future::pending::<()>()));

        assert!(smol::block_on(future::poll_once(writer.as_mut())).is_none());
        assert_eq!(written.borrow().as_slice(), b"\x1b[200~");
        permit.refuse(MENTION_PASTE_NOT_READY);
        advance.try_send(()).unwrap();
        assert!(smol::block_on(future::poll_once(writer.as_mut())).is_none());
        assert_eq!(written.borrow().as_slice(), b"\x1b[200~context\x1b[201~");
        assert_eq!(smol::block_on(receipt.received()), Err(MENTION_PASTE_NOT_READY));
        assert!(session.ready());
    }

    #[test]
    fn stopped_attachment_cannot_begin_a_queued_paste() {
        let frame = Parser::new(3, 24, 0);
        let (session, writes, _stopped) = record_input(Arc::new(VisibleScreen::new(frame.screen())));
        let worker = output_worker(&session.shared, session.input.clone());
        worker.output(b"\x1b[?2004h", true);
        let receipt = session.paste_confirmed(
            BracketedPaste::new("do not write"), Instant::now() + Duration::from_secs(30),
        ).unwrap();
        session.stop();

        let mut bytes = Vec::new();
        with_conpty_io(&b""[..], &mut bytes, &worker, writes, |_, _, _, _| Ok(())).unwrap();
        assert!(bytes.is_empty());
        assert_eq!(smol::block_on(receipt.received()), Err(MENTION_PASTE_NOT_READY));
    }

    #[test]
    fn conpty_answers_split_cursor_and_da1_queries_without_rendering_the_prelude() {
        let parts = [
            b"SSH banner\x1b[2J\x1b[H\x1b[31m\x1b[5n\x1b[6n\x1b[c".as_slice(),
            b"\r\nEASL-OWNED\r\n\x1b[?2004h\x1b[?6n\x1b[0c\x1b[6n",
            b"\x1b[2J\x1b[Hshell\x1b[6n\x1b[c",
        ];
        for split in 0..=parts.iter().map(|part| part.len()).max().unwrap() {
            let (shared, input, writes) = output_fixture();
            let worker = output_worker(&shared, input);
            let (ready, connected) = channel::bounded(1);
            let mut output = Output::new(&worker, ready, true);
            for (part, expected) in [
                (parts[0], [b"\x1b[1;1R".as_slice(), b"\x1b[?62;22c".as_slice()]),
                (parts[1], [b"\x1b[?62;22c".as_slice(), b"\x1b[1;1R".as_slice()]),
            ] {
                let (first, second) = part.split_at(split.min(part.len()));
                output.process(first);
                output.process(second);
                assert!(connected.try_recv().is_err());
                for reply in expected {
                    assert_eq!(writes.try_recv().unwrap(), reply);
                }
                assert!(writes.try_recv().is_none());
                assert_eq!(worker.state.lock().unwrap().parser.screen().contents(), "");
            }
            let (first, second) = parts[2].split_at(split.min(parts[2].len()));
            output.process(first);
            output.process(second);
            assert_eq!(connected.try_recv(), Ok(()));
            assert_eq!(writes.try_recv().unwrap(), b"\x1b[1;6R");
            assert_eq!(writes.try_recv().unwrap(), b"\x1b[?62;22;52c");
            assert!(writes.try_recv().is_none());
            let state = worker.state.lock().unwrap();
            let screen = state.parser.screen();
            assert!(state.ready);
            assert_eq!(screen.contents(), "shell");
            assert_eq!(screen.cell(0, 0).unwrap().fgcolor(), Color::Default);
            assert!(!screen.bracketed_paste());
        }
    }

    #[test]
    fn cursor_and_both_markers_can_share_one_read() {
        for conpty in [false, true] {
            let (shared, input, writes) = output_fixture();
            let worker = output_worker(&shared, input);
            let (ready, connected) = channel::bounded(1);
            let mut output = Output::new(&worker, ready, conpty);
            output.process(b"banner\x1b[6n\r\nEASL-OWNED\r\n\x1b[6n\x1b[2J\x1b[HX\x1b[6n");
            assert_eq!(connected.try_recv(), Ok(()));
            if conpty {
                assert_eq!(writes.try_recv().unwrap(), b"\x1b[1;1R");
                assert_eq!(writes.try_recv().unwrap(), b"\x1b[1;1R");
            }
            assert_eq!(writes.try_recv().unwrap(), b"\x1b[1;2R");
            assert!(writes.try_recv().is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn conpty_keeps_servicing_the_pipes_during_cancel() {
        use std::os::unix::net::UnixStream;

        let (output, mut console_output) = UnixStream::pair().unwrap();
        let (input, mut console_input) = UnixStream::pair().unwrap();
        console_input.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        console_output.set_write_timeout(Some(Duration::from_secs(2))).unwrap();

        let (shared, send_input, writes) = output_fixture();
        let worker = output_worker(&shared, send_input);
        let (stop, stopped_rx) = channel::bounded(1);
        let result = with_conpty_io(output, input, &worker, writes, move |connected, _, _, _| {
            stop.close();
            smol::block_on(stopped(&stopped_rx))?;
            console_output.write_all(b"SSH banner\x1b[6n\x1b[c").map_err(|err| err.to_string())?;
            let mut reply = [0; 15];
            console_input.read_exact(&mut reply).map_err(|err| err.to_string())?;
            assert_eq!(&reply, b"\x1b[1;1R\x1b[?62;22c");
            assert!(connected.try_recv().is_err());
            console_output.write_all(&[b'x'; 8192]).map_err(|err| err.to_string())?;
            Ok(())
        });
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn conpty_drains_startup_replies_at_eof_and_preserves_the_attach_error() {
        for (query, expected) in [
            (b"".as_slice(), b"".as_slice()),
            (b"\x1b[0c\x1b[6n".as_slice(), b"\x1b[?62;22c\x1b[1;1R".as_slice()),
        ] {
            let (shared, input, writes) = output_fixture();
            let worker = output_worker(&shared, input);
            let diagnostic = b"\x1b[?9001h\r\nTerminal session is unavailable\r\n";
            let mut replies = Vec::new();
            let result = with_conpty_io(
                diagnostic.as_slice().chain(query),
                &mut replies,
                &worker,
                writes,
                |_, end, _, _| end.recv_blocking().unwrap()?.classify(None),
            );
            assert_eq!(result, Err("Terminal session is unavailable".into()));
            assert_eq!(replies, expected);
        }
    }

    #[test]
    fn conpty_reports_ssh_pty_denial_even_on_a_repainted_line() {
        let (shared, input, _) = output_fixture();
        let worker = output_worker(&shared, input);
        let (ready, _) = channel::bounded(1);
        let mut output = Output::new(&worker, ready, true);
        output.process(b"\x1b[1;1HPTY allocation request ");
        output.process(b"failed on channel 0\x1b[K\r\nConnection closed.\r\n");
        let Err(AttachFailure::Transient(reason)) = output.ended().classify(Some(255)) else {
            panic!("a failed SSH PTY request should be retryable");
        };
        assert!(reason.contains("PTY permissions"));
        assert!(!reason.contains('\x1b'));
    }

    #[test]
    fn ownership_marker_inside_ssh_diagnostic_does_not_hide_refusal() {
        let text = b"Warning: Identity file EASL-OWNED.key not accessible\r\n\r\nEASL!OWNER\r\n";
        for conpty in [false, true] {
            for split in 0..=text.len() {
                let (shared, input, _) = output_fixture();
                let worker = output_worker(&shared, input);
                let (ready, connected) = channel::bounded(1);
                let mut output = Output::new(&worker, ready, conpty);
                output.process(&text[..split]);
                output.process(&text[split..]);
                assert!(connected.try_recv().is_err());
                assert_eq!(
                    output.ended().classify(Some(REFUSAL_EXIT)),
                    Err(AttachFailure::Permanent(
                        "Terminal session belongs to another Easl board, instance, or tile".into()
                    ))
                );
            }
        }
    }

    #[test]
    fn conpty_owner_repaint_can_end_at_the_attach_clear() {
        for text in [
            b"\x1b[2;1HEASL-OWNED\x1b[2J\x1b[Hshell".as_slice(),
            b"\x1b[2;1HEASL-OWNED\x1b[H\x1b[Jshell",
            b"EASL-OWNED\x1b[H\x1b[Jshell",
        ] {
            for split in 0..=text.len() {
                let (shared, input, _) = output_fixture();
                let worker = output_worker(&shared, input);
                let (ready, connected) = channel::bounded(1);
                let mut output = Output::new(&worker, ready, true);
                output.process(&text[..split]);
                output.process(&text[split..]);
                assert_eq!(connected.try_recv(), Ok(()), "{text:?} at {split}");
                assert_eq!(
                    worker.state.lock().unwrap().parser.screen().contents(),
                    "shell"
                );
            }
        }
    }

    #[test]
    fn guard_refusal_requires_a_complete_frame_and_reserved_status() {
        let frame = b"\r\nEASL!OWNER\r\n";
        let repaint = b"SSH banner!!\x1b[2;1HEASL!OWNER\x1b[K";
        for (text, exit, permanent, cols) in [
            (frame.as_slice(), Some(REFUSAL_EXIT), true, 12),
            (frame.as_slice(), Some(255), false, 12),
            (frame.as_slice(), Some(0), false, 12),
            (repaint.as_slice(), Some(REFUSAL_EXIT), true, 12),
            (repaint.as_slice(), Some(255), false, 12),
            (
                b"SSH banner!!\x1b[3;1HEASL!OWNER\x1b[K\x1b[1S",
                Some(REFUSAL_EXIT),
                true,
                12,
            ),
            (
                b"SSH banner!!\x1b[2;1HEASL!OWNER\x1b[3;1H",
                Some(REFUSAL_EXIT),
                true,
                12,
            ),
            (
                b"\x1b[2;1Hssh: \x1b[2;6HEASL!OWNER\x1b[K",
                Some(REFUSAL_EXIT),
                false,
                24,
            ),
            (
                b"\x1b[2;1Hssh: \x1b[2;1H\x1b[2KEASL!OWNER\x1b[0K",
                Some(REFUSAL_EXIT),
                true,
                12,
            ),
            (
                b"\x1b[2;1HEASL!OWNER\x1b[K\x1b[2;1Hssh:",
                Some(REFUSAL_EXIT),
                false,
                12,
            ),
            (
                b"\x1b[2;1HEASL!OWNER\x1b[2;1H",
                Some(REFUSAL_EXIT),
                false,
                12,
            ),
            (b"\x1b[2;1HEASL!OWNER\x1b[3;", Some(REFUSAL_EXIT), false, 12),
            (b"\r\nssh: EASL!OWNER\r\n", Some(REFUSAL_EXIT), false, 12),
            (
                b"\r\nssh: banner EASL!OWNER\r\n",
                Some(REFUSAL_EXIT),
                false,
                12,
            ),
            (b"\r\nEASL!OWNER", Some(REFUSAL_EXIT), false, 12),
        ] {
            let (shared, input, _) = output_fixture();
            let worker = output_worker(&shared, input);
            worker
                .state
                .lock()
                .unwrap()
                .parser
                .screen_mut()
                .set_size(3, cols);
            let (ready, _) = channel::bounded(1);
            let mut output = Output::new(&worker, ready, true);
            for chunk in text.chunks(5) {
                output.process(chunk);
            }
            let failure = output.ended().classify(exit).unwrap_err();
            if permanent {
                assert_eq!(
                    failure,
                    AttachFailure::Permanent(
                        "Terminal session belongs to another Easl board, instance, or tile".into()
                    )
                );
            } else {
                assert!(matches!(failure, AttachFailure::Transient(_)), "{failure:?}");
            }
        }
    }

    #[test]
    fn the_chord_that_leaves_a_terminal_never_reaches_its_program() {
        assert!(release_focus(&Keystroke::parse("ctrl-shift-escape").unwrap()));
        assert!(!release_focus(&Keystroke::parse("shift-escape").unwrap()));
        if cfg!(target_os = "macos") {
            assert!(release_focus(&Keystroke::parse("cmd-shift-escape").unwrap()));
        }
    }

    #[test]
    fn paste_and_wheel_follow_the_screens_input_modes() {
        let mut parser = Parser::new(2, 12, 5);
        assert_eq!(paste("a\r\nb", parser.screen().bracketed_paste()), b"a\rb");
        parser.process(b"\x1b[?2004h\x1b[?1000h\x1b[?1006h");
        let screen = parser.screen();
        assert_eq!(paste("a\n\x1b[201~b", screen.bracketed_paste()), b"\x1b[200~a\r[201~b\x1b[201~");
        assert_eq!(wheel(2, 1, 3, Modifiers::default(), &VisibleScreen::new(screen)), b"\x1b[<64;4;2M\x1b[<64;4;2M");
    }

    #[test]
    fn the_wheel_moves_the_cursor_of_a_program_that_has_the_whole_screen_and_no_mouse() {
        let scroll = |modes: &str, lines, typing| {
            let (session, writes, _stopped) = record_input(screen_after(4, 20, modes));
            let mode = session.scroll(lines, [0, 0], Modifiers::default(), typing, None);
            (mode == Some(ScrollMode::Arrows), writes.try_recv())
        };
        assert_eq!(scroll("\x1b[?1049h", 2, true), (true, Some(b"\x1b[A\x1b[A".to_vec())));
        assert_eq!(scroll("\x1b[?1049h\x1b[?1h", -1, true), (true, Some(b"\x1bOB".to_vec())));
        assert_eq!(scroll("\x1b[?1049h", 1, false).1, None, "it does not have the keys");
        for other in ["", "\x1b[?1049h\x1b[?1007l"] {
            assert_eq!(scroll(other, 1, true), (false, None), "{other:?}");
        }
    }

    #[test]
    fn sgr_drag_reports_cells_and_legacy_release_uses_button_three() {
        use MouseAction::*;
        let mut parser = Parser::new(4, 256, 0);
        parser.process(b"\x1b[?1002h\x1b[?1006h");
        let screen = VisibleScreen::new(parser.screen());
        let alt = Modifiers { alt: true, ..Modifiers::default() };
        let right = MouseButton::Right;
        let report = |action, at| mouse_report(action, at, alt, &screen).unwrap().into_bytes();
        assert_eq!(report(Press(right), (0, 240)), b"\x1b[<10;241;1M");
        assert_eq!(report(Drag(right), (2, 242)), b"\x1b[<42;243;3M");
        assert_eq!(report(Release(right), (2, 242)), b"\x1b[<10;243;3m");
        parser.process(b"\x1b[?1002l\x1b[?1006l\x1b[?1000h");
        let screen = VisibleScreen::new(parser.screen());
        let left = MouseButton::Left;
        let report = |action, at| mouse_report(action, at, Modifiers::default(), &screen).map(MouseReport::into_bytes);
        assert_eq!(report(Release(left), (1, 1)).as_deref(), Some(b"\x1b[M#\"\"".as_slice()));
        assert!(report(Drag(left), (1, 1)).is_none());
    }

    #[test]
    fn legacy_mouse_can_release_after_moving_past_column_223() {
        let mut parser = Parser::new(4, 240, 0);
        parser.process(b"\x1b[?1000h");
        let screen = VisibleScreen::new(parser.screen());
        let left = MouseButton::Left;
        let report = |action, col| mouse_report(action, (1, col), Modifiers::default(), &screen).map(MouseReport::into_bytes);
        assert_eq!(report(MouseAction::Press(left), 222).unwrap(), b"\x1b[M \xff\"");
        for col in 223..240 {
            assert!(report(MouseAction::Press(left), col).is_none());
            assert_eq!(report(MouseAction::Release(left), col).unwrap(), b"\x1b[M#\xff\"");
        }
    }

    #[test]
    fn stalled_terminal_input_keeps_latest_motion_and_delivers_key_and_release() {
        let mut parser = Parser::new(4, 128, 0);
        parser.process(b"\x1b[?1003h\x1b[?1006h");
        let (session, writes, _stopped) = record_input(Arc::new(VisibleScreen::new(parser.screen())));
        let modifiers = Modifiers::default();
        let burst = |action, row| {
            let count = if matches!(action, MouseAction::Hover) { 4096 } else { 128 };
            for step in 0..count {
                assert!(session.mouse(action, (row, step % 128), modifiers));
            }
        };
        let next = || smol::block_on(future::poll_once(writes.recv())).flatten().map(|input| input.bytes);

        session.write(b"earlier".to_vec());
        burst(MouseAction::Hover, 0);
        assert_eq!(next().unwrap(), b"earlier");
        assert_eq!(next().unwrap(), b"\x1b[<35;128;1M");
        assert!(next().is_none());

        let left = MouseButton::Left;
        burst(MouseAction::Hover, 1);
        assert!(session.mouse(MouseAction::Press(left), (1, 1), modifiers));
        assert_eq!(next().unwrap(), b"\x1b[<0;2;2M");
        assert!(next().is_none());

        let drag = MouseAction::Drag(left);
        burst(drag, 1);
        let (resume, paused) = channel::bounded(1);
        let mut writer = std::pin::pin!(async {
            assert_eq!(writes.recv().await.unwrap().bytes, b"\x1b[<32;128;2M");
            paused.recv().await.unwrap();
            assert_eq!(writes.recv().await.unwrap().bytes, b"\x1b[<32;128;3M");
            assert_eq!(writes.recv().await.unwrap().bytes, b"k");
            assert_eq!(writes.recv().await.unwrap().bytes, b"\x1b[<32;128;4M");
            assert_eq!(writes.recv().await.unwrap().bytes, b"\x1b[<0;128;4m");
        });
        assert_eq!(smol::block_on(future::poll_once(writer.as_mut())), None);

        burst(drag, 2);
        session.write(b"k".to_vec());
        burst(drag, 3);
        assert!(session.mouse(MouseAction::Release(left), (3, 127), modifiers));
        resume.try_send(()).unwrap();
        assert_eq!(smol::block_on(future::poll_once(writer)), Some(()));
        assert!(next().is_none());
    }

    #[test]
    fn a_stalled_writer_caps_query_replies_without_dropping_user_input() {
        let mut screen = Parser::new(4, 12, 0);
        screen.process(b"\x1b[?1002h\x1b[?1006h");
        let (session, writes, _stopped) = record_input(Arc::new(VisibleScreen::new(screen.screen())));
        let mut parser = Emulator::new(4, 12, 0, session.input.clone());
        let (resume, paused) = channel::bounded(1);
        let keys = 33..=126;
        let mut writer = std::pin::pin!(async {
            assert_eq!(writes.recv().await.unwrap().bytes, b"\x1b[?62;22;52c");
            paused.recv().await.unwrap();
            for _ in 0..64 {
                assert_eq!(writes.recv().await.unwrap().bytes, b"\x1b[0n");
            }
            assert_eq!(writes.recv().await.unwrap().bytes, b"\x1b[<0;2;2M");
            assert_eq!(writes.recv().await.unwrap().bytes, b"\x1b[<32;4;2M");
            for byte in keys.clone() {
                assert_eq!(writes.recv().await.unwrap().bytes, [byte]);
            }
            assert_eq!(writes.recv().await.unwrap().bytes, b"\x1b[<0;4;2m");
        });

        parser.process(b"\x1b[c");
        assert_eq!(smol::block_on(future::poll_once(writer.as_mut())), None);
        for _ in 0..600 {
            parser.process(b"\x1b[5n");
        }
        let left = MouseButton::Left;
        let modifiers = Modifiers::default();
        assert!(session.mouse(MouseAction::Press(left), (1, 1), modifiers));
        assert!(session.mouse(MouseAction::Drag(left), (1, 2), modifiers));
        parser.process(b"\x1b[c");
        assert!(session.mouse(MouseAction::Drag(left), (1, 3), modifiers));
        for byte in keys.clone() {
            session.write(vec![byte]);
        }
        assert!(session.mouse(MouseAction::Release(left), (1, 3), modifiers));
        resume.try_send(()).unwrap();
        assert_eq!(smol::block_on(future::poll_once(writer)), Some(()));
        assert!(writes.try_recv().is_none());
        parser.process(b"\x1b[c");
        assert_eq!(writes.try_recv().unwrap(), b"\x1b[?62;22;52c");
    }

    #[test]
    fn scrollback_takes_a_row_count_or_the_default() {
        for (value, expected) in [(None, 10_000), (Some("7"), 7), (Some("0"), 0), (Some("-1"), 10_000)] {
            assert_eq!(scrollback_limit(value), expected);
        }
    }

    #[test]
    fn the_last_valid_reported_directory_resolves_percent_encoded_paths() {
        let (input, _) = input_channel();
        let mut parser = Emulator::new(2, 12, 0, input);
        parser.process(b"\x1b]7;file://host/worktree/a%20b/%E7%95%8C\x07");
        assert_eq!(parser.callbacks().cwd.as_deref(), Some("/worktree/a b/界"));
        parser.process(b"\x1b]7;file://host/forged%00tail\x07\x1b]7;https://host/not-a-directory\x07");
        assert_eq!(parser.callbacks().cwd.as_deref(), Some("/worktree/a b/界"));
        parser.process(b"\x1b]7;file:///other\x1b\\");
        assert_eq!(parser.callbacks().cwd.as_deref(), Some("/other"));
    }
}
