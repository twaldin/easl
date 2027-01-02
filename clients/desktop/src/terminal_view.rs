use super::board_tabs::BoardKey;
use super::{Availability, BODY_ZOOM, Browsers, CanvasHit, CardText, TILE_HEADER, Viewer, bodied, graph_body, in_card, pixels, titled, xy};
use super::changes_tiles::Layout as ChangesLayout;
use super::code_tiles::{CodeTiles, Layout as CodeLayout};
use super::icons;
use super::miniature::Paper;
use super::note_tiles::{Layout as NoteLayout, Scroll as NoteScroll};
use crate::answering::{NOTE_BYTES, typed_key};
use crate::clipboard;
use crate::settings::{self, Settings};
use crate::palette::{FOCUS_RING, DONE, ACCENT, ERROR, INK, MUTED, STALE, TILE, resolve, rgb};
use crate::terminal::{self, Block, CellPoint, MENTION_PASTE_NOT_READY, MENTION_PASTE_TIMED_OUT, MouseAction, PasteHold, Press, Status, Tail, TerminalSession, TextRange, Unit, VisibleScreen};
use crate::terminal_pty::{Attach, AttachFailure, TerminalHost};
use easl_desktop::{BoardObject, EditAction, Frame, Kind, Link, Scene};
use gpui::prelude::*;
use gpui::{Stateful, 
    AnyElement, Canvas, Context, Div, KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PathBuilder, Pixels, Point, ScrollDelta, ScrollEvent, ScrollSource, SharedString, Task, TouchPhase,
    Window, div, point, px,
};
use portable_pty::PtySize;
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    ops::Range,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use vt100::MouseProtocolMode;

#[path = "terminal_input.rs"]
mod input;
#[path = "terminal_line.rs"]
mod line;
#[path = "terminal_picture.rs"]
mod picture;
#[path = "terminal_signals.rs"]
mod signals;
use line::Line;
use picture::{Cells, Face, Grid, Picture};

const MAX_ATTACHED: usize = 12;
/// The space beside and above a terminal's text, at 100%.
const SIDE: f64 = 8.;
const TOP: f64 = 5.;
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// How often a terminal's picture is drawn while the board is too small to read it.
const FAR_INTERVAL: Duration = Duration::from_millis(400);
/// How long a terminal keeps its attachment on such a board before one that waits gets it: its
/// program may draw its screen anew once it hears of the attachment.
const SETTLE: Duration = Duration::from_millis(800);
const SCROLL_GAP: Duration = Duration::from_millis(250);
const RETRY_DELAY: Duration = Duration::from_secs(2);
/// How long a terminal out of view keeps its attachment. Another takes a login on its host, and all of
/// its history, which is seconds where the host has too much to do.
const LINGER: Duration = Duration::from_secs(300);
/// The rank of one of those, after all that show.
const OUT_OF_VIEW: u8 = 7;
/// How long a key can take to its program.
const LANDS: Duration = Duration::from_secs(1);
/// A new terminal's size, as Swift has it.
const NEW_TERMINAL: [f64; 2] = [1000., 620.];
/// How long a tile's title shows that its program rang the bell.
const BELL: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Terminals {
    link: Option<LiveLink>,
    attached: HashMap<String, Attached>,
    failed: HashMap<String, Failure>,
    attach_wake: Option<(Instant, Task<()>)>,
    retiring: Vec<(String, TerminalSession)>,
    renewals: Renewals,
    mention_paste: Option<MentionPaste>,
    typing: Option<(String, u64)>,
    // The high bit keeps terminal clipboard reads apart from the existing field sessions.
    serial: u64,
    /// The terminal that has the keys and is still attached, or made until the host says which, and
    /// what the user typed for it.
    early: Option<(Option<String>, Vec<Early>)>,
    scroll: Option<ScrollGesture>,
    discarded_scroll: Option<ScrollDevice>,
    pointer: Option<TerminalPointer>,
    restarting: HashMap<String, u64>,
    viewport: Option<Frame>,
    suspended: HashMap<String, Arc<Picture>>,
    /// The revision at which each terminal was last seen long enough for a picture of it.
    caught: HashMap<String, u64>,
    /// What their programs call them, or else the folders they are in.
    names: HashMap<String, Arc<str>>,
    /// How many pictures there have been of their screens.
    screens: u64,
    look: Option<Rc<Look>>,
    /// What the user typed into the terminals of each board. It outlasts the board's tab and the
    /// tile's attachment: the line stands on.
    typed: HashMap<BoardKey, HashMap<String, Typed>>,
    /// What an input method or a dead key composes in the terminal that has the keys.
    preedit: Option<String>,
    /// The terminal that had the keys as the window lost them, and its stretch of typing.
    away: Option<(String, u64)>,
    /// What this viewer shows of terminals that it does not attach to, or why it shows nothing.
    pictured: HashMap<String, Result<Arc<Picture>, String>>,
}

/// The last screens of a board's terminals, for when its tab shows again.
#[derive(Default)]
pub(super) struct Screens(HashMap<String, Arc<Picture>>);

/// What a terminal shows, for a picture of its board, and the cells that it has on its tile.
#[derive(Clone)]
pub(super) struct LentScreen {
    screen: Arc<VisibleScreen>,
    scrollback: usize,
    cells: Cells,
}

/// What the user typed into a terminal before its program could take it.
enum Early {
    Key { key: gpui::Keystroke, shift: bool, press: Press },
    Paste(String),
}

/// What a key sends to a program that asked for `modes`, and what that is for its line
/// ([`line::meaning`]).
fn sends(key: &gpui::Keystroke, shift: bool, press: Press, modes: terminal::KeyModes) -> Option<(Vec<u8>, String)> {
    if let Some(bytes) = settings::get().typed(key, shift) {
        return Some((bytes.to_vec(), line::bound(bytes).into_owned()));
    }
    Some((terminal::key(key, shift, press, modes)?, line::meaning(key, shift).to_owned()))
}

/// How terminals are drawn: by these settings, on a display of this scale.
struct Look {
    settings: Arc<Settings>,
    scale: f32,
    face: Face,
}

impl Look {
    /// The cells at 100% of a terminal whose content zoom is `content`.
    fn cells(look: &Option<Rc<Self>>, content: f64) -> Cells {
        look.as_ref().map_or(Cells::GUESS, |look| {
            look.face.cells(look.settings.terminal.font_size * content as f32, look.scale)
        })
    }
}

/// `cells` as the tile with `frame` draws those of `snapshot`: it is filled by the grid of another viewer.
fn fitted(cells: Cells, snapshot: &terminal::Snapshot, frame: Frame) -> Cells {
    if snapshot.guest { cells.filling(room(frame), snapshot.screen.size()) } else { cells }
}

/// What the user has typed into a terminal: a prompt from an agent must not land in the middle of it.
struct Typed {
    at: Instant,
    line: Line,
}

/// How long after a key the user still counts as typing.
const PAUSE: Duration = Duration::from_secs(2);

struct LiveLink {
    host: Option<TerminalHost>,
    wake: smol::channel::Sender<()>,
    _updates: Task<()>,
    signals: Option<signals::Signals>,
}

struct Attached {
    session: TerminalSession,
    size: PtySize,
    picture: Option<(Arc<VisibleScreen>, Arc<Picture>)>,
    /// When the first and the last of its pictures were made, and how many there were.
    drawn: Option<(Instant, Instant, u64)>,
    selection: Option<TextRange>,
    /// The copy of an image on its way here, and what the user typed after it.
    held: Option<(u64, Vec<u8>)>,
    /// Its picture is in the colors and the font of now.
    fresh: bool,
    /// Whether its program thinks that it has the keys, if it asked to hear of that.
    told: Option<bool>,
    ready: bool,
    /// Until when its title shows the bell.
    bell: Option<Instant>,
    /// When the user last typed into it.
    typed: Option<Instant>,
    /// When it went out of view.
    left: Option<Instant>,
}

impl Attached {
    fn new(session: TerminalSession, size: PtySize) -> Self {
        Self { session, size, picture: None, drawn: None, selection: None, held: None, fresh: false, told: None, ready: false, bell: None, typed: None, left: None }
    }
    fn write(&mut self, bytes: Vec<u8>) {
        self.typed = Some(Instant::now());
        match &mut self.held {
            Some((_, held)) => held.extend(bytes),
            None => self.session.write(bytes),
        }
    }
}

/// An image a terminal takes, off the clipboard or as a dropped file.
pub(super) enum ImageInput {
    Bytes(Vec<u8>),
    File(PathBuf),
}

impl ImageInput {
    /// Its name on the terminal's host, and its bytes in an encoding that agents read.
    fn encoded(self, ticket: u64, n: usize) -> Result<(String, Vec<u8>), String> {
        use image::ImageFormat::{Gif, Jpeg, Png, WebP};
        use std::io::Read as _;
        const UNREADABLE: &str = "The image couldn't be read.";
        let bytes = match self {
            Self::Bytes(bytes) => bytes,
            Self::File(path) => {
                if !std::fs::metadata(&path).is_ok_and(|meta| meta.is_file()) {
                    return Err(UNREADABLE.into());
                }
                let mut bytes = Vec::new();
                std::fs::File::open(path)
                    .and_then(|file| file.take(clipboard::IMAGE_BYTES as u64 + 1).read_to_end(&mut bytes))
                    .map_err(|_| UNREADABLE)?;
                if bytes.len() > clipboard::IMAGE_BYTES {
                    return Err("The image is too large.".into());
                }
                bytes
            }
        };
        let (extension, bytes) = match image::guess_format(&bytes) {
            Ok(Png) => ("png", bytes),
            Ok(Jpeg) => ("jpg", bytes),
            Ok(Gif) => ("gif", bytes),
            Ok(WebP) => ("webp", bytes),
            _ => {
                let image = image::load_from_memory(&bytes).map_err(|_| UNREADABLE)?;
                let mut png = Vec::new();
                image.write_to(&mut std::io::Cursor::new(&mut png), Png).map_err(|_| UNREADABLE)?;
                ("png", png)
            }
        };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |now| now.as_nanos());
        Ok((format!("{now:x}-{:x}-{n}.{extension}", ticket & 0xffff_ffff), bytes))
    }
}

struct MentionPaste {
    id: String,
    board: String,
    epoch: u64,
    link: u64,
    deadline: Instant,
    pending: terminal::PendingPaste,
}

fn owned_attach(host: &TerminalHost, board: &Scene, object: &BoardObject) -> Result<Attach, AttachFailure> {
    host.attach(
        &board.board,
        &object.id,
        object.terminal_host.as_deref(),
        &board.merged,
        board.terminal_home.as_deref(),
    ).map_err(AttachFailure::Permanent)
}

/// Where a terminal's cells begin in the tile whose `frame` on screen is at `zoom`. The tile starts on a
/// whole pixel, and its text stays in its place there as the board moves.
fn grid_start(frame: Frame, zoom: f64, cells: Cells) -> Point<Pixels> {
    let whole = |at: f64| f64::from(cells.whole(at as f32));
    point(pixels(whole(frame.x) + 1. + SIDE * zoom), pixels(whole(frame.y) + 1. + (TILE_HEADER + TOP) * zoom))
}

#[derive(Clone, Copy)]
struct TerminalGrid {
    grid: Grid,
    dims: CellPoint,
}

impl TerminalGrid {
    fn new(frame: Frame, zoom: f64, cells: Cells, dims: CellPoint) -> Self {
        Self { grid: Grid::new(grid_start(frame, zoom, cells), cells, zoom as f32), dims }
    }

    /// The row and the column at `position`, which can be outside the terminal.
    fn cell(self, [x, y]: [f64; 2]) -> (f32, f32) {
        self.grid.cell(point(pixels(x), pixels(y)))
    }

    fn clamp(self, position: [f64; 2]) -> CellPoint {
        let (row, col) = self.cell(position);
        ((row as u16).min(self.dims.0 - 1), (col as u16).min(self.dims.1 - 1))
    }

    fn hit(self, position: [f64; 2]) -> Option<CellPoint> {
        let (row, col) = self.cell(position);
        (row >= 0. && col >= 0. && row < f32::from(self.dims.0) && col < f32::from(self.dims.1))
            .then_some((row as u16, col as u16))
    }
}

struct TerminalPointer {
    id: String,
    button: MouseButton,
    grid: TerminalGrid,
    action: PointerAction,
}

enum PointerAction {
    Select { anchor: CellPoint, unit: Unit },
    Report { last: CellPoint, modifiers: Modifiers },
    Link { target: String, anchor: CellPoint },
}

impl TerminalPointer {
    fn select(&self, entry: &mut Attached, position: [f64; 2]) -> bool {
        let PointerAction::Select { anchor, unit } = self.action else { return false };
        let Some((screen, _)) = &entry.picture else { return false };
        if screen.size() != self.grid.dims { return false; }
        let next = unit.select(screen, anchor, self.grid.clamp(position));
        if entry.selection == next { return false; }
        entry.selection = next;
        true
    }
}

/// New attachments for terminals that were drawn for another size than their sessions had. The old one
/// is shown, and takes the keys, until the new one has the whole screen.
#[derive(Default)]
struct Renewals(HashMap<String, Renewal>);

struct Renewal {
    /// None once it has ended, or has a screen that is as wrong.
    session: Option<TerminalSession>,
    size: PtySize,
    since: Instant,
    /// It was told how much of the history to show.
    scrolled: bool,
}

impl Renewals {
    /// How many run at once, beside the attachments that the tiles have.
    const MOST: usize = 2;

    fn retire(&mut self, retiring: &mut Vec<(String, TerminalSession)>, gone: impl Fn(&str) -> bool) {
        for (id, renewal) in self.0.extract_if(|id, _| gone(id)) {
            if let Some(session) = renewal.session {
                session.stop();
                retiring.push((id, session));
            }
        }
    }

    /// Brings the renewal of `entry` on, if it needs one, and says when to look again.
    fn drive(
        &mut self, id: &str, entry: &mut Attached, retiring: &mut Vec<(String, TerminalSession)>, now: Instant,
        start: impl FnOnce(PtySize) -> Option<TerminalSession>,
    ) -> Option<Instant> {
        if !entry.session.misdrawn() {
            return None;
        }
        let Some(renewal) = self.0.get_mut(id) else {
            if self.0.values().filter(|renewal| renewal.session.is_some()).count() < Self::MOST {
                self.0.insert(id.to_owned(), Renewal { session: start(entry.size), size: entry.size, since: now, scrolled: false });
            }
            return Some(now + RETRY_DELAY);
        };
        if renewal.session.as_ref().is_some_and(|session| session.misdrawn() || session.is_finished()) {
            let session = renewal.session.take().unwrap();
            session.stop();
            retiring.push((id.to_owned(), session));
        }
        let Some(session) = &renewal.session else {
            let again = renewal.since + RETRY_DELAY;
            if now >= again {
                self.0.remove(id);
            }
            return Some(again.max(now));
        };
        if renewal.size != entry.size {
            renewal.size = entry.size;
            session.resize(entry.size);
        }
        if !session.ready() {
            return None;
        }
        // What was just typed may still be on its way through the old one.
        let landed = entry.typed.map(|typed| typed + LANDS).filter(|landed| now < *landed);
        let landed = match entry.session.paste_hold(now) {
            PasteHold::None => landed,
            PasteHold::Writing => return None,
            PasteHold::SettlingUntil(until) => landed.max(Some(until)),
        };
        if landed.is_some() {
            return landed;
        }
        if !std::mem::replace(&mut renewal.scrolled, true) && !session.scrolled_as(&entry.session.snapshot()) {
            return None;
        }
        let old = std::mem::replace(&mut entry.session, self.0.remove(id).unwrap().session.unwrap());
        old.stop();
        retiring.push((id.to_owned(), old));
        None
    }
}

struct Failure {
    reason: String,
    retry: Retry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Retry {
    Backoff(Instant),
    Hidden,
    Due,
    Spent,
    Requested,
    Manual,
}

impl Retry {
    fn observe(&mut self, visible: bool) {
        if !visible && !matches!(*self, Self::Manual | Self::Requested) {
            *self = Self::Hidden;
        } else if *self == Self::Hidden {
            *self = Self::Due;
        }
    }

    fn ready(self, now: Instant) -> bool {
        matches!(self, Self::Due | Self::Requested) || matches!(self, Self::Backoff(at) if now >= at)
    }
}

type ScrollDevice = (ScrollSource, bool);

// None means the device did not report a gesture phase.
pub(super) fn scroll_phase(event: &ScrollEvent) -> Option<TouchPhase> {
    if event.source == ScrollSource::Touch || event.touch_phase != TouchPhase::Moved {
        return Some(event.touch_phase);
    }
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSApplication, NSEventType};

        // GPUI dispatches scrollWheel synchronously but maps both momentum and
        // phase-less mouse input to Moved. AppKit still has the two native phases.
        let native = NSApplication::sharedApplication(MainThreadMarker::new()?).currentEvent()?;
        if native.r#type() == NSEventType::ScrollWheel
            && !(native.phase().is_empty() && native.momentumPhase().is_empty())
        {
            return Some(TouchPhase::Moved);
        }
    }
    // The pinned Windows adapter uses pixels only for phased Direct Manipulation
    // (including inertia). X11 wheels and Wayland pointer axes are unphased.
    (cfg!(target_os = "windows") && matches!(event.delta, ScrollDelta::Pixels(_))).then_some(TouchPhase::Moved)
}

/// How many rows a line of the wheel is, so that a notch is three: AppKit has one line a notch, the others three.
pub(super) const NOTCH_LINES: f32 = if cfg!(target_os = "macos") { 3. } else { 1. };

struct ScrollGesture {
    device: ScrollDevice,
    wheel_tick: Option<Instant>,
    /// Where a phased gesture started, even if its first delta had no direction yet.
    origin: Option<Point<Pixels>>,
    route: Option<ScrollRoute>,
    board_axis: Option<BoardAxis>,
}

impl ScrollGesture {
    /// Whether an event of `device` begins a gesture, and does not go on with the `active` one.
    fn fresh(active: Option<&Self>, device: ScrollDevice, phase: Option<TouchPhase>, now: Instant) -> bool {
        phase == Some(TouchPhase::Started)
            || active.is_none_or(|gesture| {
                device != gesture.device
                    || gesture.wheel_tick.is_some() != phase.is_none()
                    || gesture.wheel_tick.is_some_and(|last| now.duration_since(last) >= SCROLL_GAP)
            })
    }

    fn observe(
        active: &mut Option<Self>,
        device: ScrollDevice,
        phase: Option<TouchPhase>,
        position: Point<Pixels>,
        now: Instant,
        browsers: &Browsers,
    ) -> bool {
        let fresh = Self::fresh(active.as_ref(), device, phase, now);
        if fresh {
            Self::cancel(active, browsers);
            *active = Some(Self {
                device,
                wheel_tick: phase.is_none().then_some(now),
                origin: (phase == Some(TouchPhase::Started)).then_some(position),
                route: None,
                board_axis: None,
            });
        } else if phase.is_none() && let Some(gesture) = active {
            gesture.wheel_tick = Some(now);
        }
        fresh
    }

    fn cancel(active: &mut Option<Self>, browsers: &Browsers) -> bool {
        match active.take().and_then(|gesture| gesture.route) {
            Some(ScrollRoute::Browser(wheel)) => {
                browsers.cancel_wheel(wheel);
                true
            }
            None | Some(ScrollRoute::Canvas) => false,
            Some(_) => true,
        }
    }

    fn handoff(&mut self, ticket: u64, gesture: u64) -> Option<[f64; 2]> {
        let Some(ScrollRoute::Browser(wheel)) = &self.route else {
            return None;
        };
        let (pan, shift) = wheel.handoff(ticket, gesture)?;
        self.route = Some(ScrollRoute::BrowserHandoff { shift });
        Some(pan)
    }
}

#[derive(Clone, Copy)]
enum BoardAxis {
    Horizontal,
    Vertical,
}

impl BoardAxis {
    fn constrain(axis: &mut Option<Self>, delta: [f64; 2]) -> [f64; 2] {
        if delta == [0., 0.] {
            return delta;
        }
        match axis.get_or_insert_with(|| {
            if delta[0].abs() > delta[1].abs() { Self::Horizontal } else { Self::Vertical }
        }) {
            Self::Horizontal => [delta[0], 0.],
            Self::Vertical => [0., delta[1]],
        }
    }
}

#[cfg(test)]
#[test]
fn board_axis_uses_first_direction_through_momentum() {
    let mut axis = None;
    assert_eq!(BoardAxis::constrain(&mut axis, [0., 0.]), [0., 0.]);
    assert_eq!(BoardAxis::constrain(&mut axis, [-13., 9.]), [-13., 0.]);
    assert_eq!(BoardAxis::constrain(&mut axis, [-2., 5.]), [-2., 0.]);
    assert_eq!(BoardAxis::constrain(&mut None, [1., -6.]), [0., -6.]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ScrollChrome {
    TileBar,
    WorkPanel,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ChromeScroll {
    Owned(ScrollChrome),
    Swallow,
    Pass,
}

enum ScrollRoute {
    Canvas,
    Chrome(ScrollChrome),
    Browser(super::browser_tiles::Wheel),
    BrowserHandoff { shift: bool },
    Code { id: String, rev: u64, layout: CodeLayout },
    Changes { id: String },
    Note { id: String, rev: u64 },
    Question { id: String },
    Graph { id: String, rev: u64, zoom: f64 },
    Terminal {
        id: String,
        row: u16,
        col: u16,
        mode: terminal::ScrollMode,
        modifiers: Modifiers,
        remainder: f32,
        /// The height of its rows.
        height: f32,
    },
}

impl Terminals {
    pub(super) fn set_link(&mut self, link: &Link, cx: &Context<Viewer>) {
        let host = TerminalHost::from_link(link);
        if let Some(current) = &mut self.link {
            current.host = host;
            current.signals = None;
            return;
        }
        let Some(host) = host else { return };
        let (wake, receive) = smol::channel::bounded(1);
        let executor = cx.background_executor().clone();
        let updates = cx.spawn(async move |viewer, cx| {
            let mut next = Instant::now();
            while receive.recv().await.is_ok() {
                let wait = next.saturating_duration_since(Instant::now());
                if !wait.is_zero() {
                    executor.timer(wait).await;
                }
                let _ = receive.try_recv();
                let seen = viewer.update(cx, |viewer, cx| {
                    viewer.terminals.take_copied(cx);
                    viewer.redraw(cx);
                    if viewer.camera.zoom() < BODY_ZOOM { FAR_INTERVAL } else { FRAME_INTERVAL }
                });
                let Ok(interval) = seen else { break };
                next = Instant::now() + interval;
            }
        });
        self.link = Some(LiveLink {
            host: Some(host),
            wake,
            _updates: updates,
            signals: None,
        });
    }

    pub(super) fn set_signals_host(&mut self, host: easl_desktop::Host, cx: &Context<Viewer>) {
        if let Some(link) = &mut self.link {
            link.signals = Some(signals::Signals::new(host, cx));
        }
    }

    fn stamp(&mut self) -> u64 {
        self.serial += 1;
        (1 << 63) | self.serial
    }

    /// Puts on the clipboard what programs asked to.
    fn take_copied(&self, cx: &Context<Viewer>) {
        for entry in self.attached.values() {
            let Some(copied) = entry.session.take_copied() else { continue };
            if let Some(text) = copied.clipboard {
                clipboard::write(cx, text).detach();
            }
            if let Some(text) = copied.primary {
                clipboard::write_primary(cx, text);
            }
        }
    }

    /// The window has lost the keys, and its terminal with it. What is selected there stays, and a
    /// paste still comes: `wl-paste` itself takes the keys for a moment to read the clipboard, where
    /// the compositor does not offer it to programs without them.
    pub(super) fn leave_window(&mut self) -> bool {
        self.cancel_pointer();
        self.preedit = None;
        let typing = self.typing.take();
        let left = typing.is_some();
        self.away = typing.or(self.away.take());
        left
    }

    /// The window has the keys again, and so has the terminal that had them, if it is still selected.
    pub(super) fn return_to_window(&mut self, selected: Option<&str>) -> bool {
        let ready = self.typing.is_none() && self.away.as_ref().is_some_and(|(id, _)| {
            selected == Some(id.as_str()) && self.attached.get(id).is_some_and(|entry| entry.picture.is_some())
        });
        if ready {
            self.typing = self.away.take();
        } else {
            self.end_typing(false);
        }
        ready
    }

    /// Ends the stretch of typing that waits for the window, and the one of the terminal with the keys if `here`.
    fn end_typing(&mut self, here: bool) {
        let typing = if here { self.typing.take() } else { None };
        for (id, stamp) in typing.into_iter().chain(self.away.take()) {
            if let Some(entry) = self.attached.get_mut(&id) {
                entry.selection = None;
            }
            clipboard::abandon(stamp);
        }
    }

    /// Takes the font and the colors that are set now. What was drawn in others is drawn again.
    fn follow_look(&mut self, window: &Window) {
        let (settings, scale) = (settings::get(), window.scale_factor());
        if self.look.as_ref().is_some_and(|look| Arc::ptr_eq(&look.settings, &settings) && look.scale == scale) {
            return;
        }
        let face = Face::new(window.text_system(), &settings);
        self.look = Some(Rc::new(Look { settings, scale, face }));
        for entry in self.attached.values_mut() {
            entry.fresh = false;
        }
    }

    /// Tells the programs that asked for it whether they have the keys.
    fn tell_focus(&mut self, active: bool) {
        for (id, entry) in &mut self.attached {
            let Some((screen, _)) = &entry.picture else { continue };
            if !screen.modes.focus {
                entry.told = None;
                continue;
            }
            let has = active && self.typing.as_ref().is_some_and(|(typing, _)| typing == id);
            // A program that has heard nothing takes itself to have them.
            if entry.told.replace(has).unwrap_or(true) != has {
                entry.session.report(if has { b"\x1b[I" } else { b"\x1b[O" });
            }
        }
    }

    pub(super) fn blur(&mut self) -> bool {
        self.cancel_pointer();
        self.preedit = None;
        let left = self.typing.is_some();
        self.end_typing(true);
        left
    }

    pub(super) fn cancel_pointer(&mut self) {
        if let Some(TerminalPointer {
            id, button, action: PointerAction::Report { last, modifiers }, ..
        }) = self.pointer.take()
            && let Some(entry) = self.attached.get(&id)
        {
            entry.session.mouse(MouseAction::Release(button), last, modifiers);
        }
    }

    /// The attached session of a terminal of the shown board.
    pub(super) fn session(&self, id: &str) -> Option<&TerminalSession> {
        self.attached.get(id).map(|entry| &entry.session)
    }

    pub(super) fn is_restarting(&self, id: &str) -> bool {
        self.restarting.contains_key(id)
    }

    /// Whether what an agent sends to terminal `id` would land in what the user writes there, or be
    /// sent with it. `tail` is the terminal as it reads `now`.
    pub(super) fn is_written_in(&self, board: &BoardKey, id: &str, tail: &Tail, now: Instant) -> bool {
        self.typed.get(board).and_then(|typed| typed.get(id))
            .is_some_and(|typed| now.saturating_duration_since(typed.at) < PAUSE || typed.line.stands(tail))
    }

    /// Whether an image is on its way to a terminal of the shown board, which goes before anything else.
    pub(super) fn waits_for_image(&self, id: &str) -> bool {
        self.attached.get(id).is_some_and(|entry| entry.held.is_some())
    }

    fn line(&mut self, board: &BoardKey, id: &str) -> &mut Line {
        if !self.typed.contains_key(board) {
            self.typed.insert(board.clone(), HashMap::new());
        }
        let typed = self.typed.get_mut(board).unwrap();
        if !typed.contains_key(id) {
            typed.insert(id.to_owned(), Typed { at: Instant::now(), line: Line::default() });
        }
        let typed = typed.get_mut(id).unwrap();
        typed.at = Instant::now();
        &mut typed.line
    }

    /// The app put text into the terminal's line and did not send it.
    pub(super) fn line_filled(&mut self, board: &BoardKey, id: &str) {
        *self.line(board, id) = Line::filled();
    }

    /// The terminal's line is gone: sent by a prompt, or with its session.
    pub(super) fn line_ended(&mut self, board: &BoardKey, id: &str) {
        if let Some(typed) = self.typed.get_mut(board) {
            typed.remove(id);
        }
    }

    /// The size of a terminal attached out of sight: the one it has when it is shown.
    pub(super) fn hidden_size(&self, frame: Frame, zoom: f64) -> PtySize {
        let cells = Look::cells(&self.look, zoom);
        pty_size(frame, cells).unwrap_or_else(|| grid_size(24, 80, cells))
    }

    /// What a session shows of a terminal whose content zoom is `zoom`, on a tile with `frame`.
    pub(super) fn lend(&self, snapshot: terminal::Snapshot, frame: Frame, zoom: f64) -> LentScreen {
        let cells = fitted(Look::cells(&self.look, zoom), &snapshot, frame);
        LentScreen { screen: snapshot.screen, scrollback: snapshot.scrollback, cells }
    }

    pub(super) fn show_screens(&mut self, screens: HashMap<String, Result<LentScreen, String>>, window: &Window) {
        self.follow_look(window);
        let look = self.look.clone().unwrap();
        self.pictured = screens.into_iter().map(|(id, screen)| {
            let picture = screen.map(|LentScreen { screen, scrollback, cells }| {
                Arc::new(Picture::new(&screen, scrollback, &look.face, cells.at(look.scale), None, window.text_system()))
            });
            (id, picture)
        }).collect();
    }

    pub(super) fn typing(&self) -> Option<&str> {
        self.typing.as_ref().map(|(id, _)| id.as_str())
    }

    fn refuse_mention_paste(&mut self, reason: &'static str) {
        if let Some(paste) = self.mention_paste.take() {
            paste.pending.refuse(reason);
        }
    }

    fn validate_mention_paste(&mut self, board: &Scene, link: u64, now: Instant) {
        if let Some(paste) = &self.mention_paste {
            if paste.pending.is_closed() {
                self.mention_paste = None;
            } else if board.closed || board.board != paste.board || board.epoch != paste.epoch || link != paste.link
                || board.terminal(&paste.id).is_none() || self.restarting.contains_key(&paste.id)
            {
                self.refuse_mention_paste(MENTION_PASTE_NOT_READY);
            } else if now >= paste.deadline {
                self.refuse_mention_paste(MENTION_PASTE_TIMED_OUT);
            }
        }
    }

    fn refuse_blocked_mention_retry(&mut self, now: Instant) {
        if let Some(paste) = &self.mention_paste
            && !self.attached.contains_key(&paste.id)
            && self.failed.get(&paste.id).is_some_and(|failure| {
                failure.retry != Retry::Hidden && !failure.retry.ready(now)
            })
        {
            self.refuse_mention_paste(MENTION_PASTE_NOT_READY);
        }
    }

    fn drive_mention_paste(&mut self, board: &Scene, size: Option<PtySize>) {
        let Some(paste) = &self.mention_paste else { return };
        if let Some(entry) = self.attached.get(&paste.id) {
            if entry.session.ready() {
                let paste = self.mention_paste.take().unwrap();
                self.failed.remove(&paste.id);
                let _ = entry.session.queue_paste(paste.pending);
            }
            return;
        }
        if self.attached.len() + self.retiring.len() >= MAX_ATTACHED
            || self.retiring.iter().any(|(id, _)| *id == paste.id)
        {
            return;
        }
        let Some(object) = board.terminal(&paste.id) else { return };
        let Some(link) = &self.link else { return };
        let Some(host) = &link.host else { return };
        if let Some(failure) = self.failed.get_mut(&paste.id) {
            failure.retry = Retry::Spent;
        }
        let size = size.unwrap_or_else(|| self.hidden_size(object.frame, object.content_zoom));
        let session = owned_attach(host, board, object).and_then(|owned| {
            TerminalSession::start_for_paste(owned, size, link.wake.clone()).map_err(Into::into)
        });
        match session {
            Ok(session) => {
                self.attached.insert(paste.id.clone(), Attached::new(session, size));
            }
            Err(reason) => {
                Self::fail(&mut self.failed, paste.id.clone(), reason, Instant::now());
                self.refuse_mention_paste(MENTION_PASTE_NOT_READY);
            }
        }
    }

    pub(super) fn pointer_active(&self) -> bool {
        self.pointer.is_some()
    }

    fn keep_early(&mut self, event: &KeyDownEvent, held: bool, window: &Window) {
        let Some((_, typed)) = &mut self.early else { return };
        let mut key = typed_key(event);
        if let std::borrow::Cow::Owned(key) = &mut key {
            key.modifiers.alt = false;
        }
        let press = if held { Press::Repeat } else { Press::Down };
        typed.push(Early::Key { key: key.into_owned(), shift: window.modifiers().shift, press });
    }

    /// Whether `id` has the keys and is still attached.
    fn is_early(&self, id: &str) -> bool {
        matches!(&self.early, Some((Some(early), _)) if early == id)
    }

    /// Whether `id` can have the keys, now or once it is attached, which nothing hinders.
    pub(super) fn takes_keys(&self, id: &str) -> bool {
        !self.restarting.contains_key(id) && match self.attached.get(id) {
            Some(entry) => !matches!(entry.session.snapshot().status, Status::Unavailable(_)),
            None => !self.failed.contains_key(id) && self.link.as_ref().is_some_and(|link| link.host.is_some()),
        }
    }

    /// Whether `id` has the keys and its program hears of the mouse.
    pub(super) fn reports_mouse(&self, id: &str) -> bool {
        self.typing() == Some(id)
            && self.attached.get(id).and_then(|entry| entry.picture.as_ref())
                .is_some_and(|(screen, _)| screen.mouse_mode != MouseProtocolMode::None)
    }

    pub(super) fn focus_ready(&mut self, id: &str, zoom: f64) {
        if zoom >= BODY_ZOOM && self.takes_keys(id) {
            self.focus(id.to_owned());
        }
    }

    /// Gives terminal `id` the keys. What is typed before it is attached waits for that.
    pub(super) fn focus(&mut self, id: String) {
        if self.typing() != Some(&id) {
            self.blur();
            if self.attached.get(&id).is_some_and(|entry| entry.session.ready()) {
                // What is typed now is for this one, not for one that the host still makes.
                self.early.take_if(|(early, _)| early.is_none());
            } else if !self.is_early(&id) {
                self.early = Some((Some(id.clone()), Vec::new()));
            }
            self.typing = Some((id, self.stamp()));
        }
    }

    pub(super) fn cancel_scroll(&mut self, browsers: &Browsers) -> bool {
        self.discarded_scroll = None;
        ScrollGesture::cancel(&mut self.scroll, browsers)
    }

    /// Where `event` should look for a scroll target, if it still needs to choose one.
    pub(super) fn scroll_target(&self, event: &ScrollEvent) -> Option<Point<Pixels>> {
        let device = (event.source, matches!(event.delta, ScrollDelta::Pixels(_)));
        let phase = scroll_phase(event);
        if self.discarded_scroll == Some(device) && phase.is_some() {
            return None;
        }
        if ScrollGesture::fresh(self.scroll.as_ref(), device, phase, Instant::now()) {
            return Some(event.position);
        }
        let gesture = self.scroll.as_ref()?;
        gesture.route.is_none().then_some(gesture.origin.unwrap_or(event.position))
    }

    /// Pins a scroll over the tile bar or Work panel before the underlying controls see it.
    pub(super) fn scroll_chrome(
        &mut self, event: &ScrollEvent, phase: Option<TouchPhase>, over: Option<ScrollChrome>, browsers: &Browsers,
    ) -> ChromeScroll {
        let held = self.scroll.as_ref().and_then(|gesture| match gesture.route {
            Some(ScrollRoute::Chrome(owner)) => Some(owner),
            _ => None,
        });
        if phase == Some(TouchPhase::Cancelled) || (held.is_none() && over.is_none()) {
            return ChromeScroll::Pass;
        }
        let (device, now) = ((event.source, matches!(event.delta, ScrollDelta::Pixels(_))), Instant::now());
        let owner = if ScrollGesture::fresh(self.scroll.as_ref(), device, phase, now) {
            if over == Some(ScrollChrome::TileBar) && phase.is_some_and(|phase| phase != TouchPhase::Started) {
                self.discard_scroll(event, browsers);
                return ChromeScroll::Swallow;
            }
            over.filter(|&owner| {
                phase.is_none_or(|phase| phase == TouchPhase::Started)
                    // Native list scrolling does not require the adapter to have sent a start.
                    || (owner == ScrollChrome::WorkPanel && self.discarded_scroll != Some(device))
            })
        } else {
            held
        };
        let Some(owner) = owner else { return ChromeScroll::Pass };
        if phase.is_some() {
            self.discarded_scroll.take_if(|discarded| *discarded == device);
        }
        ScrollGesture::observe(&mut self.scroll, device, phase, event.position, now, browsers);
        self.scroll.as_mut().unwrap().route = Some(ScrollRoute::Chrome(owner));
        ChromeScroll::Owned(owner)
    }

    pub(super) fn cancel_scroll_for_go_to(&mut self, browsers: &Browsers) {
        if let Some(gesture) = &self.scroll && gesture.wheel_tick.is_none() {
            self.discarded_scroll = Some(gesture.device);
        }
        ScrollGesture::cancel(&mut self.scroll, browsers);
    }

    /// Ends the gesture that `event` goes on with, whose momentum then scrolls nothing.
    pub(super) fn discard_scroll(&mut self, event: &ScrollEvent, browsers: &Browsers) {
        ScrollGesture::cancel(&mut self.scroll, browsers);
        self.discarded_scroll = scroll_phase(event).map(|_| (event.source, matches!(event.delta, ScrollDelta::Pixels(_))));
    }

    pub(super) fn reset(&mut self, browsers: &Browsers) {
        self.detach(browsers, false);
        self.suspended.clear();
    }

    /// Detaches the terminals of a board that the window leaves.
    pub(super) fn park(&mut self, browsers: &Browsers) -> Screens {
        self.detach(browsers, true);
        Screens(std::mem::take(&mut self.suspended))
    }

    pub(super) fn arrive(&mut self, screens: Screens) {
        self.suspended = screens.0;
    }

    pub(super) fn suspend(&mut self, browsers: &Browsers) {
        self.detach(browsers, true);
    }

    fn detach(&mut self, browsers: &Browsers, remember: bool) {
        if let Some(signals) = self.link.as_mut().and_then(|link| link.signals.as_mut()) { signals.clear(); }
        self.blur();
        self.refuse_mention_paste(MENTION_PASTE_NOT_READY);
        self.failed.clear();
        self.attach_wake = None;
        self.early = None;
        self.restarting.clear();
        self.cancel_scroll(browsers);
        for (id, attached) in self.attached.drain() {
            if remember && let Some((_, picture)) = attached.picture {
                self.suspended.insert(id.clone(), picture);
            }
            attached.session.stop();
            self.retiring.push((id, attached.session));
        }
        self.renewals.retire(&mut self.retiring, |_| true);
    }

    pub(super) fn stop(&mut self, browsers: &Browsers) -> impl Future<Output = ()> + use<> {
        self.reset(browsers);
        self.link = None;
        let sessions = std::mem::take(&mut self.retiring);
        async move {
            if !sessions.is_empty() {
                smol::unblock(move || {
                    for (_, session) in sessions {
                        session.join();
                    }
                })
                .await;
            }
        }
    }

    pub(super) fn install(&mut self, board: &easl_desktop::Scene) {
        self.failed.retain(|id, _| board.terminal(id).is_some());
        self.suspended.retain(|id, _| board.terminal(id).is_some());
        self.caught.retain(|id, _| board.terminal(id).is_some());
        self.names.retain(|id, _| board.terminal(id).is_some());
        if self.mention_paste.as_ref().is_some_and(|paste| {
            board.closed || board.epoch != paste.epoch || board.board != paste.board || board.terminal(&paste.id).is_none()
        }) {
            self.refuse_mention_paste(MENTION_PASTE_NOT_READY);
        }
        for (id, entry) in &self.attached {
            if board.terminal(id).is_none() {
                entry.session.stop();
            }
        }
    }

    pub(super) fn retry(&mut self, id: &str) -> bool {
        if !self.attached.contains_key(id)
            && let Some(failure) = self.failed.get_mut(id)
        {
            failure.retry = Retry::Requested;
            return true;
        }
        false
    }

    fn fail(failed: &mut HashMap<String, Failure>, id: String, failure: AttachFailure, now: Instant) {
        use std::collections::hash_map::Entry;
        let reason = match failure {
            AttachFailure::Permanent(reason) => {
                failed.insert(id, Failure { reason, retry: Retry::Manual });
                return;
            }
            AttachFailure::Transient(reason) => reason,
        };
        match failed.entry(id) {
            Entry::Occupied(mut entry) => entry.get_mut().reason = reason,
            Entry::Vacant(entry) => {
                entry.insert(Failure { reason, retry: Retry::Backoff(now + RETRY_DELAY) });
            }
        }
    }

    fn record_exit(failed: &mut HashMap<String, Failure>, id: String, session: &TerminalSession, now: Instant) {
        if let Status::Unavailable(failure) = session.snapshot().status {
            Self::fail(failed, id, failure, now);
        }
    }

    pub(super) fn card(&self, id: &str) -> Option<Card<'_>> {
        if let Some(pictured) = self.pictured.get(id) {
            let phase = match pictured {
                Ok(picture) => CardPhase::Live { picture, typing: false, selection: None, preedit: None },
                Err(reason) => CardPhase::Unavailable(reason, None),
            };
            return Some(Card { phase, restarting: false, bell: false });
        }
        let restarting = self.restarting.contains_key(id);
        let bell = self.attached.get(id).is_some_and(|entry| entry.bell.is_some());
        let cached = || self.suspended.get(id).map_or(CardPhase::Connecting, CardPhase::Cached);
        let phase = if let Some(attached) = self.attached.get(id).filter(|entry| entry.session.preview()) {
            match attached.picture.as_ref() {
                Some((_, picture)) => {
                    let typing = self.typing() == Some(id);
                    CardPhase::Live {
                        picture, typing, selection: attached.selection.as_ref(),
                        preedit: self.preedit.as_deref().filter(|_| typing),
                    }
                }
                None => cached(),
            }
        } else if let Some(failure) = self.failed.get(id) {
            CardPhase::Unavailable(&failure.reason, self.suspended.get(id))
        } else if restarting || self.suspended.contains_key(id) {
            cached()
        } else {
            return None;
        };
        Some(Card { phase, restarting, bell })
    }
}

impl Card<'_> {
    /// Another for each thing that a terminal shows which is not typed in and has nothing selected.
    pub(super) fn key(&self, hasher: &mut impl Hasher) {
        (self.restarting, self.bell).hash(hasher);
        match &self.phase {
            CardPhase::Cached(picture) => (0, Arc::as_ptr(picture)).hash(hasher),
            CardPhase::Connecting => 1.hash(hasher),
            CardPhase::Live { picture, .. } => (2, Arc::as_ptr(picture)).hash(hasher),
            CardPhase::Unavailable(reason, last) => (3, reason, last.map(Arc::as_ptr)).hash(hasher),
        }
    }
}

impl Terminals {
    /// What a terminal is called that the user gave no title: its agent, its program's title, or its folder.
    pub(super) fn name<'a>(&'a self, object: &'a BoardObject) -> Option<&'a str> {
        if object.own_title().is_some() {
            return None;
        }
        object.agent_report.as_ref().map(|agent| &*agent.kind).or_else(|| self.names.get(&object.id).map(|name| &**name))
    }

    /// Which of the terminal's screens there is a picture of.
    pub(super) fn screen_version(&self, id: &str) -> Option<u64> {
        match self.attached.get(id).and_then(|entry| entry.drawn) {
            Some((_, _, count)) => Some(count),
            None => self.suspended.contains_key(id).then_some(0),
        }
    }

    pub(super) fn screen(&self, object: &BoardObject) -> Option<Screen> {
        let picture = self.attached.get(&object.id).and_then(|entry| Some(&entry.picture.as_ref()?.1))
            .or_else(|| self.suspended.get(&object.id))?;
        Some(Screen { picture: Arc::clone(picture), size: [object.frame.w, object.frame.h].map(|side| side as f32) })
    }
}

impl Viewer {
    pub(super) fn deliver_paste_mentions(
        &mut self, id: String, pending: terminal::PendingPaste, deadline: Instant, cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let terms = &mut self.terminals;
        let board = self.scene.as_ref().ok_or(MENTION_PASTE_NOT_READY)?;
        terms.validate_mention_paste(board, self.link, Instant::now());
        if board.closed || board.terminal(&id).is_none() || terms.restarting.contains_key(&id)
            || terms.mention_paste.is_some() || pending.is_closed()
        {
            return Err(MENTION_PASTE_NOT_READY);
        }
        if let Some(entry) = terms.attached.get(&id).filter(|entry| entry.session.ready()) {
            return entry.session.queue_paste(pending);
        }
        if terms.link.as_ref().and_then(|link| link.host.as_ref()).is_none() {
            return Err(MENTION_PASTE_NOT_READY);
        }
        terms.mention_paste = Some(MentionPaste {
            id, board: board.board.clone(), epoch: board.epoch, link: self.link, deadline, pending,
        });
        cx.notify();
        Ok(())
    }

    pub(super) fn sync_terminals(&mut self, viewport: Frame, window: &Window, cx: &Context<Self>) {
        let terms = &mut self.terminals;
        terms.viewport = Some(viewport);
        terms.retiring.retain(|(_, session)| !session.is_finished());
        let Some(board) = self
            .scene
            .as_ref()
            .filter(|_| matches!(self.availability, Availability::Live))
        else {
            return;
        };
        if terms.link.as_ref().and_then(|link| link.host.as_ref()).is_none() { return; }
        let preview = self.edits.preview_with(self.drag.as_ref());
        let previewed = self.composer.previewed();
        let now = Instant::now();
        terms.validate_mention_paste(board, self.link, now);
        for (id, entry) in terms.attached.extract_if(|_, entry| entry.session.is_finished()) {
            if terms.mention_paste.as_ref().is_some_and(|paste| paste.id == id) {
                terms.mention_paste.take().unwrap().pending.refuse(MENTION_PASTE_NOT_READY);
            }
            if terms.pointer.as_ref().is_some_and(|pointer| pointer.id == id) {
                terms.pointer = None;
            }
            if terms.typing.as_ref().is_some_and(|(active, _)| *active == id)
                && let Some((_, stamp)) = terms.typing.take()
            {
                clipboard::abandon(stamp);
            }
            if board.terminal(&id).is_some() {
                if let Some((_, picture)) = entry.picture {
                    terms.suspended.insert(id.clone(), picture);
                }
                Terminals::record_exit(&mut terms.failed, id, &entry.session, now);
            }
        }
        // Keep the typing tile and the selection ahead of other visible attaches.
        let mut candidates = [None; MAX_ATTACHED];
        let mut count = 0;
        let far = self.camera.zoom() < BODY_ZOOM;
        if far && terms.typing.is_some() {
            // Nobody types into what they cannot read.
            terms.blur();
        }
        let mut in_view = 0;
        terms.follow_look(window);
        let look = terms.look.clone();
        let drawn = |object: &easl_desktop::BoardObject| {
            let frame = object.drawable_frame()?;
            Some(preview.map_or(frame, |gesture| gesture.shown(object, frame)))
        };
        let visible = |object: &easl_desktop::BoardObject| {
            let frame = drawn(object)?;
            viewport.intersects(self.camera.screen_frame(frame))
                .then(|| pty_size(frame, Look::cells(&look, object.content_zoom))).flatten()
        };
        let mut retry_at = None;
        for (id, failure) in &mut terms.failed {
            let visible = board.terminal(id).and_then(&visible).is_some();
            failure.retry.observe(visible);
            if visible && let Retry::Backoff(at) = failure.retry && now < at {
                retry_at = Some(retry_at.map_or(at, |earliest: Instant| earliest.min(at)));
            }
        }
        terms.refuse_blocked_mention_retry(now);
        for object in board.drawn_terminals().rev() {
            if terms.failed.get(&object.id).is_some_and(|f| !f.retry.ready(now))
                && !terms.attached.contains_key(&object.id)
            {
                continue;
            }
            // The prompt bar shows the screen of one that may be out of view.
            let previewed = previewed == Some(object.id.as_str());
            let size = visible(object).or_else(|| {
                drawn(object).filter(|_| previewed).and_then(|frame| pty_size(frame, Look::cells(&look, object.content_zoom)))
            });
            let lingers = || {
                let entry = terms.attached.get(&object.id).filter(|entry| entry.ready)?;
                let until = entry.left.unwrap_or(now) + LINGER;
                (now < until).then_some((entry.size, until))
            };
            let Some((size, until)) = size.map(|size| (size, None)).or_else(|| lingers().map(|(size, until)| (size, Some(until)))) else {
                continue;
            };
            in_view += usize::from(until.is_none());
            let attached = terms.attached.contains_key(&object.id);
            let rank = if let Some(until) = until {
                retry_at = Some(retry_at.map_or(until, |earliest: Instant| earliest.min(until)));
                OUT_OF_VIEW
            } else if terms.typing() == Some(&object.id) {
                0
            } else if self.selection.contains(&object.id) {
                1
            } else if previewed || terms.mention_paste.as_ref().is_some_and(|paste| paste.id == object.id) {
                2
            } else if far && terms.caught.get(&object.id) != Some(&object.rev) {
                // From afar more of them are in view than can be attached, and each has its turn.
                if attached { 3 } else { 4 }
            } else if attached {
                5
            } else {
                6
            };
            let pos = candidates[..count].partition_point(
                |item: &Option<(&easl_desktop::BoardObject, PtySize, u8)>| {
                    item.is_some_and(|(_, _, other)| other <= rank)
                },
            );
            if pos < candidates.len() {
                count = (count + 1).min(candidates.len());
                candidates.copy_within(pos..count - 1, pos + 1);
                candidates[pos] = Some((object, size, rank));
            }
        }
        let paste_id = terms.mention_paste.as_ref().map(|paste| paste.id.as_str());
        let paste_size = paste_id.and_then(|id| candidates[..count].iter().flatten()
            .find_map(|(object, size, _)| (object.id == id).then_some(*size)));
        // An offscreen request uses a slot, not an extra worker outside the budget.
        if count == MAX_ATTACHED && paste_size.is_none()
            && paste_id.is_some_and(|id| !terms.attached.contains_key(id))
            && candidates.iter().flatten().all(|(object, _, _)| terms.attached.contains_key(&object.id))
        {
            count -= 1;
        }
        let (pointer, typing) = (&mut terms.pointer, &mut terms.typing);
        for (id, entry) in terms.attached.extract_if(|id, entry| {
            let rank = candidates[..count].iter().flatten().find_map(|(object, _, rank)| (object.id == *id).then_some(*rank));
            if rank.is_some_and(|rank| rank != OUT_OF_VIEW) {
                entry.left = None;
                return false;
            }
            if pointer.as_ref().is_some_and(|active| active.id == *id) {
                *pointer = None;
            }
            if typing.as_ref().is_some_and(|(active, _)| *active == *id)
                && let Some((_, stamp)) = typing.take()
            {
                clipboard::abandon(stamp);
            }
            if rank.is_some() {
                entry.left.get_or_insert(now);
                entry.session.set_preview(false);
                entry.selection = None;
                return false;
            }
            if board.terminal(id).is_some() {
                // Until its image's copy ends, a terminal holds what the user typed since.
                let keep = if paste_id == Some(id.as_str()) || entry.held.is_some() {
                    true
                } else {
                    match entry.session.paste_hold(now) {
                        PasteHold::None => false,
                        PasteHold::Writing => true,
                        PasteHold::SettlingUntil(until) => {
                            retry_at = Some(retry_at.map_or(until, |earliest| earliest.min(until)));
                            true
                        }
                    }
                };
                if keep {
                    entry.session.set_preview(false);
                    entry.picture = None;
                    entry.selection = None;
                    return false;
                }
            }
            true
        }) {
            entry.session.stop();
            if let Some((_, picture)) = entry.picture {
                terms.suspended.insert(id.clone(), picture);
            }
            terms.retiring.push((id, entry.session));
        }
        terms.renewals.retire(&mut terms.retiring, |id| terms.attached.get(id).is_none_or(|entry| entry.left.is_some()));
        terms.drive_mention_paste(board, paste_size);
        if let Some(paste) = &terms.mention_paste {
            retry_at = Some(retry_at.map_or(paste.deadline, |earliest: Instant| earliest.min(paste.deadline)));
        }
        let Some(link) = &terms.link else { return };
        let Some(host) = &link.host else { return };
        // A stopping worker still counts against the limit until it has reaped its child.
        for (object, size, rank) in candidates[..count].iter().flatten().copied() {
            if rank == OUT_OF_VIEW {
                continue;
            }
            if let Some(entry) = terms.attached.get_mut(&object.id) {
                if entry.size != size {
                    entry.session.resize(size);
                    entry.size = size;
                }
                entry.session.set_preview(true);
                let again = terms.renewals.drive(&object.id, entry, &mut terms.retiring, now, |size| {
                    TerminalSession::start_anew(owned_attach(host, board, object).ok()?, size, link.wake.clone()).ok()
                });
                if let Some(again) = again {
                    retry_at = Some(retry_at.map_or(again, |earliest| earliest.min(again)));
                }
                let snapshot = entry.session.snapshot();
                entry.ready = snapshot.status == Status::Ready;
                if entry.ready {
                    terms.failed.remove(&object.id);
                    terms.suspended.remove(&object.id);
                    let rang = snapshot.bell.map(|rang| rang + BELL).filter(|until| *until > now);
                    if let Some(until) = rang {
                        retry_at = Some(retry_at.map_or(until, |earliest| earliest.min(until)));
                    }
                    entry.bell = rang;
                    if let Some(name) = snapshot.title.as_deref().or_else(|| easl_desktop::folder_name(snapshot.cwd.as_deref()?))
                        && terms.names.get(&object.id).map(|name| &**name) != Some(name)
                    {
                        terms.names.insert(object.id.clone(), name.into());
                    }
                    let cells = fitted(Look::cells(&look, object.content_zoom), &snapshot, drawn(object).unwrap_or(object.frame));
                    let mut shown = entry.picture.as_ref().is_some_and(|(screen, picture)| {
                        entry.fresh && picture.cells == cells && Arc::ptr_eq(screen, &snapshot.screen)
                    });
                    if let Some((first, last, _)) = entry.drawn {
                        let mut wake = |at: Instant| retry_at = Some(retry_at.map_or(at, |earliest| earliest.min(at)));
                        if far && !shown && now < last + FAR_INTERVAL {
                            shown = true;
                            wake(last + FAR_INTERVAL);
                        }
                        if now < first + SETTLE {
                            if far && in_view > MAX_ATTACHED {
                                wake(first + SETTLE);
                            }
                        } else if terms.caught.get(&object.id) != Some(&object.rev) {
                            terms.caught.insert(object.id.clone(), object.rev);
                            if far && in_view > MAX_ATTACHED {
                                wake(now);
                            }
                        }
                    }
                    if !shown && let Some(look) = &look {
                        if let Some((before, previous)) = &entry.picture
                            && (previous.scrollback != snapshot.scrollback
                                || before.size() != snapshot.screen.size()
                                || entry.selection.as_ref().is_some_and(|range| !range.remains(before, &snapshot.screen)))
                        {
                            entry.selection = None;
                            if terms.pointer.as_ref().is_some_and(|pointer| {
                                pointer.id == object.id && !matches!(pointer.action, PointerAction::Report { .. })
                            }) {
                                terms.pointer = None;
                            }
                        }
                        let before = entry.picture.as_ref().filter(|_| entry.fresh)
                            .map(|(screen, picture)| (&**screen, &**picture));
                        let picture = Picture::new(
                            &snapshot.screen, snapshot.scrollback, &look.face, cells, before, window.text_system(),
                        );
                        entry.picture = Some((snapshot.screen, Arc::new(picture)));
                        terms.screens += 1;
                        entry.drawn = Some((entry.drawn.map_or(now, |(first, ..)| first), now, terms.screens));
                        entry.fresh = true;
                    }
                }
            } else if terms.attached.len() + terms.retiring.len() < MAX_ATTACHED
                && !terms.retiring.iter().any(|(id, _)| *id == object.id)
                && !terms.restarting.contains_key(&object.id)
            {
                if let Some(failure) = terms.failed.get_mut(&object.id) {
                    failure.retry = Retry::Spent;
                }
                let attach = owned_attach(host, board, object);
                let attach = match attach {
                    Ok(attach) => attach,
                    Err(reason) => {
                        Terminals::fail(&mut terms.failed, object.id.clone(), reason, now);
                        continue;
                    }
                };
                let session = TerminalSession::start(attach, size, link.wake.clone());
                match session {
                    Ok(session) => {
                        terms.attached.insert(object.id.clone(), Attached::new(session, size));
                    }
                    Err(reason) => {
                        Terminals::fail(&mut terms.failed, object.id.clone(), reason.into(), now);
                        if let Retry::Backoff(at) = terms.failed[&object.id].retry {
                            retry_at = Some(retry_at.map_or(at, |earliest| earliest.min(at)));
                        }
                    }
                }
            }
        }
        let active = window.is_window_active();
        terms.tell_focus(active);
        let watched = terms.typing.as_ref().filter(|_| active).map(|(id, _)| id.as_str());
        if let Some(signals) = terms.link.as_mut().and_then(|link| link.signals.as_mut()) {
            signals.sync(board, &terms.attached, watched);
        }
        if retry_at != terms.attach_wake.as_ref().map(|(at, _)| *at) {
            terms.attach_wake = retry_at.map(|at| {
                let timer = cx.background_executor().timer(at.saturating_duration_since(now));
                let task = cx.spawn(async move |viewer, cx| {
                    timer.await;
                    let _ = viewer.update(cx, |viewer, cx| viewer.redraw(cx));
                });
                (at, task)
            });
        }
    }

    /// Makes a terminal, which has the keys from here on.
    pub(super) fn create_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edits.making_terminal() || self.edit_scene().is_none() {
            return;
        }
        let frame = self.new_tile_frame(NEW_TERMINAL, window);
        self.tool = super::Tool::Select;
        self.leave_tile(window, cx);
        self.terminals.early = Some((None, Vec::new()));
        let cwd = self.board_tabs.worktree().map(|worktree| worktree.path.clone());
        self.author(EditAction::CreateTerminal { frame, cwd });
    }

    /// The host made the terminal: it shows, with the keys unless the user went on to something
    /// else that takes them.
    pub(super) fn terminal_opened(&mut self, id: &str, window: &Window) {
        // The user went on to another terminal.
        if !matches!(self.terminals.early, Some((None, _))) {
            return;
        }
        self.show_new(id, window);
        if self.navigation_takes_text() || self.browser_typing(window).is_some() {
            self.terminals.early = None;
            return;
        }
        self.terminals.early.as_mut().unwrap().0 = Some(id.to_owned());
        self.terminals.focus(id.to_owned());
    }

    /// Keeps a key for the terminal that the host still makes.
    pub(super) fn keep_early_key(&mut self, event: &KeyDownEvent, held: bool, window: &Window) -> bool {
        let waits = self.edits.making_terminal() && matches!(self.terminals.early, Some((None, _)));
        if waits {
            self.terminals.keep_early(event, held, window);
        }
        waits
    }

    /// Types what the user typed before the terminal's program could take it.
    pub(super) fn type_early(&mut self, cx: &mut Context<Self>) {
        let Some((Some(id), _)) = &self.terminals.early else { return };
        if self.terminals.typing() != Some(id) {
            self.terminals.early = None;
        } else if self.terminals.failed.get(id).is_some_and(|failure| failure.retry == Retry::Manual) {
            self.terminals.blur();
        } else if self.terminals.attached.get(id).is_some_and(|entry| entry.session.ready())
            && let Some((Some(id), typed)) = self.terminals.early.take()
        {
            for typed in typed {
                match typed {
                    Early::Key { key, shift, press } => {
                        let modes = self.terminals.attached[&id].session.snapshot().screen.modes.keys;
                        if let Some((bytes, means)) = sends(&key, shift, press, modes) {
                            self.type_into_terminal(bytes, &means, cx);
                        }
                    }
                    Early::Paste(text) => self.paste_into_terminal(&id, &text, cx),
                }
            }
        }
    }

    fn terminal_object_at(&self, position: [f64; 2], scoped: bool) -> Option<(&BoardObject, Frame)> {
        let preview = self.edits.preview();
        let scene = self.scene.as_ref()?;
        let object = Self::object_at(
            scene,
            self.camera,
            CanvasHit::Select { shapes: false },
            preview,
            position,
            if scoped { self.active_group(scene).map(BoardObject::members) } else { None },
        )?;
        let shown = preview.map_or(object.frame, |moved| moved.shown(object, object.frame));
        (object.kind == Kind::Terminal).then(|| (object, self.camera.screen_frame(shown)))
    }

    /// The terminal whose screen has its place at `position`.
    fn terminal_body_at(&self, position: [f64; 2], scoped: bool) -> Option<(&str, Frame)> {
        let (object, frame) = self.terminal_object_at(position, scoped).filter(|_| self.camera.zoom() >= BODY_ZOOM)?;
        (position[1] >= frame.y + 1. + TILE_HEADER * self.camera.zoom()
            && in_card(frame, false, self.camera.zoom(), position))
        .then_some((&object.id, frame))
    }

    fn terminal_at(&self, position: [f64; 2], scoped: bool) -> Option<(&str, Frame)> {
        self.terminal_body_at(position, scoped)
            .filter(|(id, _)| self.terminals.attached.get(*id).is_some_and(|entry| entry.picture.is_some()))
    }

    /// Whether a press at `position` resizes the selected terminal `id`, which is at `frame` on screen.
    fn resizes_terminal(&self, id: &str, frame: Frame, position: [f64; 2]) -> bool {
        self.selection.single() == Some(id) && self.terminals.typing().is_none() && self.edit_scene().is_some()
            && super::Handle::at(frame, position).is_some()
    }

    pub(super) fn terminal_press(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) -> bool {
        let left = event.button == MouseButton::Left;
        let position = xy(event.position);
        let zoom = self.camera.zoom();
        let selectable = self.tool == super::Tool::Select && !self.space_down && !self.drawer;
        let target = selectable.then(|| self.terminal_at(position, true)).flatten()
            .and_then(|(id, frame)| {
                if self.terminals.restarting.contains_key(id) { return None; }
                let (screen, picture) = self.terminals.attached[id].picture.as_ref()?;
                let mouse_mode = screen.mouse_mode != MouseProtocolMode::None;
                let resizing = left && !event.modifiers.shift && self.resizes_terminal(id, frame, position);
                let pastes = cfg!(target_os = "linux") && event.button == MouseButton::Middle;
                if resizing { return None; }
                let grid = TerminalGrid::new(frame, zoom, picture.cells, screen.size());
                let hit = grid.hit(position);
                let reporting = mouse_mode && picture.scrollback == 0 && !event.modifiers.shift && hit.is_some()
                    && !matches!(event.button, MouseButton::Navigate(_));
                let modifiers = event.modifiers;
                // Shift as well, or Option on macOS, opens it elsewhere.
                let link = (left && (modifiers.control || modifiers.platform)
                    && modifiers.number_of_modifiers() == 1 + u8::from(modifiers.alt || modifiers.shift))
                    .then(|| {
                        let anchor = hit?;
                        Some(PointerAction::Link { target: terminal_link(screen, anchor)?, anchor })
                    }).flatten();
                if modifiers.shift && !mouse_mode && !pastes && link.is_none() { return None; }
                (left || reporting || pastes).then(|| (id.to_owned(), grid, hit, reporting, link))
            });
        let Some((id, grid, hit, reporting, link)) = target else {
            let waits = (selectable && left && !event.modifiers.modified()).then(|| self.terminal_body_at(position, true)).flatten()
                .filter(|&(id, frame)| self.terminals.takes_keys(id) && !self.resizes_terminal(id, frame, position))
                .map(|(id, _)| id.to_owned());
            let Some(id) = waits else {
                if left { self.terminals.blur(); }
                return false;
            };
            self.selection.select(&id);
            self.type_in_terminal(id);
            self.drag = None;
            self.acknowledge_selection(true, cx);
            cx.notify();
            return true;
        };

        self.terminals.cancel_pointer();
        self.selection.select(&id);
        self.type_in_terminal(id.clone());
        if reporting {
            // The program may put the line's cursor there.
            self.note_line(&id, "\x1b");
        }
        self.drag = None;
        let entry = self.terminals.attached.get_mut(&id).unwrap();
        let (screen, _) = entry.picture.as_ref().unwrap();
        entry.selection = None;
        let action = if link.is_some() {
            link
        } else if reporting {
            let last = hit.unwrap();
            let modifiers = event.modifiers;
            entry.session.mouse(MouseAction::Press(event.button), last, modifiers)
                .then_some(PointerAction::Report { last, modifiers })
        } else if !left {
            self.paste_primary(cx);
            None
        } else {
            hit.map(|anchor| {
                let unit = Unit::from_clicks(event.click_count);
                entry.selection = unit.select(screen, anchor, anchor);
                PointerAction::Select { anchor, unit }
            })
        };
        self.terminals.pointer = action.map(|action| TerminalPointer { id, button: event.button, grid, action });
        self.acknowledge_selection(true, cx);
        cx.notify();
        true
    }

    /// The board can move and zoom under a button that is held on a terminal.
    fn follow_held_terminal(&mut self) {
        if let Some(pointer) = &mut self.terminals.pointer
            && let Some(object) = self.scene.as_ref().and_then(|scene| scene.object(&pointer.id))
        {
            let shown = self.edits.preview().map_or(object.frame, |moved| moved.shown(object, object.frame));
            let TerminalGrid { grid, dims } = pointer.grid;
            pointer.grid = TerminalGrid::new(self.camera.screen_frame(shown), self.camera.zoom(), grid.cells, dims);
        }
    }

    pub(super) fn terminal_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        self.follow_held_terminal();
        let terms = &mut self.terminals;
        let Some(pointer) = terms.pointer.as_mut() else {
            self.terminal_hover(event);
            return false;
        };
        if event.pressed_button != Some(pointer.button) {
            terms.cancel_pointer();
            return false;
        }
        let Some(entry) = terms.attached.get_mut(&pointer.id) else { return true };
        let position = xy(event.position);
        match &mut pointer.action {
            PointerAction::Report { last, modifiers } => {
                let at = pointer.grid.clamp(position);
                if at != *last {
                    entry.session.mouse(MouseAction::Drag(pointer.button), at, event.modifiers);
                    *last = at;
                    *modifiers = event.modifiers;
                }
            }
            PointerAction::Select { .. } => {
                if pointer.select(entry, position) { cx.notify(); }
            }
            PointerAction::Link { .. } => (),
        }
        true
    }

    fn terminal_hover(&self, event: &MouseMoveEvent) {
        let Some(typing) = self.terminals.typing() else { return };
        if self.selection.single() != Some(typing) || self.tool != super::Tool::Select
            || event.dragging() || event.modifiers.shift || self.space_down || self.drawer || self.drag.is_some()
            || self.dialogs().into_iter().any(|open| open) || self.terminals.restarting.contains_key(typing)
        {
            return;
        }
        let Some(entry) = self.terminals.attached.get(typing) else { return };
        let Some((screen, picture)) = &entry.picture else { return };
        if screen.mouse_mode != MouseProtocolMode::AnyMotion || picture.scrollback != 0 {
            return;
        }
        let position = xy(event.position);
        if self.terminals.viewport.is_some_and(|viewport| viewport.contains(position))
            && let Some((object, frame)) = self.terminal_object_at(position, true)
            && object.id == typing
            && let Some(at) = TerminalGrid::new(frame, self.camera.zoom(), picture.cells, screen.size()).hit(position)
        {
            entry.session.mouse(MouseAction::Hover, at, event.modifiers);
        }
    }

    pub(super) fn terminal_release(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.terminals.pointer.as_ref().is_some_and(|pointer| pointer.button == event.button) {
            return false;
        }
        self.follow_held_terminal();
        let pointer = self.terminals.pointer.take().unwrap();
        let position = xy(event.position);
        let link_hit = matches!(pointer.action, PointerAction::Link { .. })
            && self.content_hit(&pointer.id, event.position, window);
        if let Some(entry) = self.terminals.attached.get_mut(&pointer.id) {
            match &pointer.action {
                PointerAction::Report { .. } => {
                    entry.session.mouse(MouseAction::Release(pointer.button), pointer.grid.clamp(position), event.modifiers);
                }
                PointerAction::Select { .. } => {
                    if pointer.select(entry, position) { cx.notify(); }
                    if let Some(text) = self.terminal_selected_text(&pointer.id) {
                        if settings::get().terminal.copy_on_select {
                            clipboard::write(cx, text.clone()).detach();
                        }
                        clipboard::write_primary(cx, text);
                    }
                }
                PointerAction::Link { target, anchor } => {
                    if link_hit && pointer.grid.hit(position) == Some(*anchor)
                        && entry.picture.as_ref().and_then(|(screen, _)| terminal_link(screen, *anchor)).as_ref() == Some(target)
                    {
                        let root = entry.session.snapshot().cwd.or_else(|| self.scene.as_ref()
                            .and_then(|scene| scene.object(&pointer.id)).and_then(BoardObject::terminal_cwd)
                            .map(Arc::from));
                        self.open_terminal_link(target, root.as_deref(), event.modifiers.alt || event.modifiers.shift, window, cx);
                    }
                }
            }
        }
        true
    }

    fn open_terminal_link(&mut self, target: &str, root: Option<&str>, elsewhere: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (file, line) = target.rsplit_once("#L").and_then(|(file, line)| Some((file, line.parse().ok()?)))
            .unwrap_or((target, 1));
        match terminal::url_path(file.as_bytes()) {
            Some(path) if super::file_open::media_link(&path) || super::content_links::file_line(&path).is_some() => {
                self.open_content_link(&path, root, elsewhere, window, cx);
            }
            Some(path) if !path.ends_with('/') => self.open_code_at(&path, line, root, window, cx),
            Some(_) => {}
            None => self.open_content_link(target, root, elsewhere, window, cx),
        }
    }

    /// The control in a terminal's title bar that starts it afresh.
    pub(super) fn restart(&self, id: &str, scale: f32, cx: &Context<Self>) -> Stateful<Div> {
        super::tile_frame::control(format!("restart:{id}").into(), icons::RESTART, "Restart".into(), scale, self.chrome_text().px(11.))
            .on_mouse_down(MouseButton::Left, self.title_press(id, super::canvas_edit::TitleControl::Restart, cx))
    }

    pub(super) fn restart_terminal(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminals.restarting.contains_key(&id) || self.confirmation.is_some() {
            return;
        }
        let Some(epoch) = self.edit_scene().map(|scene| scene.epoch) else { return };
        let Some(link) = self.live.as_ref().map(|live| live.link().clone()) else { return };
        let link_id = self.link;
        self.composer.refuse_mention_paste_to(&id);
        let answer = self.ask_first(
            "Restart terminal?", "Stops the current session and starts a fresh one.", "Restart", window, cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.recv().await.is_ok() {
                let _ = this.update(cx, |viewer, cx| {
                    if viewer.link == link_id && viewer.edit_scene().is_some_and(|scene| scene.epoch == epoch) {
                        viewer.start_terminal_again(id, link, cx);
                    }
                });
            }
        }).detach();
    }

    /// Starts the terminal `id` afresh, whose program has ended, so that nothing is lost.
    pub(super) fn revive_terminal(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(link) = self.live.as_ref().map(|live| live.link().clone()) {
            self.start_terminal_again(id.to_owned(), link, cx);
        }
    }

    fn start_terminal_again(&mut self, id: String, link: Link, cx: &mut Context<Self>) {
        if self.terminals.restarting.contains_key(&id) || self.edit_scene().is_none_or(|scene| scene.terminal(&id).is_none()) {
            return;
        }
        let ticket = self.terminals.stamp();
        self.terminals.restarting.insert(id.clone(), ticket);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (prompt, worker) = easl_desktop::spawn_prompt(link);
            cx.background_executor().spawn(worker).detach();
            let result = prompt.call(
                "terminal-restart".into(), "agent.restart".into(),
                serde_json::json!({ "target": &id, "mode": "fresh", "force": true }),
                Duration::from_secs(30),
            ).await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.finish_terminal_restart(id, ticket, result, cx);
            });
        }).detach();
    }

    fn finish_terminal_restart(
        &mut self,
        id: String,
        ticket: u64,
        result: Result<serde_json::Value, easl_desktop::TransportError>,
        cx: &mut Context<Self>,
    ) {
        let terms = &mut self.terminals;
        if terms.restarting.get(&id) != Some(&ticket) { return; }
        terms.restarting.remove(&id);
        match result {
            Ok(_) => {
                if let Some(board) = self.board_tabs.active_key() {
                    terms.line_ended(board, &id);
                }
                terms.failed.remove(&id);
                if let Some(entry) = terms.attached.remove(&id) {
                    if terms.typing() == Some(id.as_str())
                        && let Some((_, stamp)) = terms.typing.take()
                    {
                        clipboard::abandon(stamp);
                    }
                    entry.session.stop();
                    terms.retiring.push((id, entry.session));
                }
            }
            Err(error) => self.edits.notice = Some(format!("Couldn't restart terminal: {error}").into()),
        }
        cx.notify();
    }

    pub(super) fn terminal_key(
        &mut self,
        event: &KeyDownEvent,
        held: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((id, _)) = self.terminals.typing.as_ref() else {
            return false;
        };
        if self.selection.single() != Some(id.as_str()) {
            return false;
        }
        cx.stop_propagation();
        if terminal::release_focus(&event.keystroke) {
            self.terminals.blur();
            self.latch_key();
            cx.notify();
        } else if terminal_clipboard_key(&event.keystroke, "c") {
            if !held && let Some(text) = self.terminal_selected_text(id) {
                clipboard::write(cx, text).detach();
            }
        } else if terminal_clipboard_key(&event.keystroke, "v") {
            if !held {
                self.paste_terminal_clipboard(cx);
            }
        } else if self.terminals.is_early(id) {
            self.terminals.keep_early(event, held, window);
        } else if let Some(entry) = self.terminals.attached.get(id) {
            let snapshot = entry.session.snapshot();
            let mut key = typed_key(event);
            if let std::borrow::Cow::Owned(key) = &mut key {
                key.modifiers.alt = false;
            }
            let modifiers = key.modifiers;
            let chord = modifiers.control || modifiers.alt || modifiers.platform;
            // A key that the Compose key or a dead key has taken.
            let composes = self.terminals.preedit.is_some() && !chord && key.key_char.is_none()
                && key.key.chars().nth(1).is_none();
            let press = if held { Press::Repeat } else { Press::Down };
            let shift = window.modifiers().shift;
            if matches!(snapshot.status, Status::Ready) && !composes
                && let Some((bytes, means)) = sends(&key, shift, press, snapshot.screen.modes.keys)
            {
                if self.terminals.preedit.take().is_some() {
                    cx.notify();
                }
                self.type_into_terminal(bytes, &means, cx);
            }
        }
        true
    }

    /// Tells a program that asked for it that a key has come up.
    pub(super) fn terminal_key_up(&mut self, key: &gpui::Keystroke, window: &Window) {
        if let Some((id, _)) = &self.terminals.typing
            && self.selection.single() == Some(id)
            && let Some(entry) = self.terminals.attached.get_mut(id)
            && let Some((screen, _)) = &entry.picture
            && let Some(bytes) = terminal::key(key, window.modifiers().shift, Press::Up, screen.modes.keys)
        {
            match &mut entry.held {
                Some((_, held)) => held.extend(bytes),
                None => entry.session.report(&bytes),
            }
        }
    }

    /// Writes what the user typed to the terminal that has the keys. `means` is what that is for
    /// the line there ([`line::meaning`]).
    fn type_into_terminal(&mut self, bytes: Vec<u8>, means: &str, cx: &mut Context<Self>) {
        let Some(id) = self.terminals.typing().map(str::to_owned) else { return };
        self.note_line(&id, means);
        let Some(entry) = self.terminals.attached.get_mut(&id) else { return };
        if means == "\r" && let Some(signals) = self.terminals.link.as_ref().and_then(|link| link.signals.as_ref())
            && self.scene.as_ref().and_then(|board| board.terminal(&id))
                .is_some_and(|terminal| terminal.runs_agent() && !terminal.takes_mentions())
        {
            signals.submit(&id);
        }
        entry.write(bytes);
        if entry.selection.take().is_some() { cx.notify(); }
        self.acknowledge_selection(true, cx);
    }

    fn note_line(&mut self, id: &str, means: &str) {
        let Some(board) = self.board_tabs.active_key() else { return };
        let Some(entry) = self.terminals.attached.get(id) else { return };
        let screen = entry.session.snapshot().screen;
        let waits = self.scene.as_ref().and_then(|scene| scene.terminal(id)?.terminal_lifecycle()) == Some("blocked");
        self.terminals.line(board, id).typed(means, &screen, waits);
    }

    /// What the terminal of `tile` shows, and where its cells are on screen.
    fn terminal_cells(&self, tile: &BoardObject) -> Option<(&Attached, &VisibleScreen, TerminalGrid)> {
        let entry = self.terminals.attached.get(&tile.id)?;
        let (screen, picture) = entry.picture.as_ref()?;
        let grid = TerminalGrid::new(self.camera.screen_frame(tile.frame), self.camera.zoom(), picture.cells, screen.size());
        Some((entry, screen, grid))
    }

    /// The row of the terminal of `tile` that is at `at` on screen, and the first that shows, from the first
    /// that the terminal keeps.
    pub(super) fn terminal_row(&self, tile: &BoardObject, at: [f64; 2]) -> Option<(u16, usize)> {
        let (entry, _, grid) = self.terminal_cells(tile)?;
        Some((grid.hit(at)?.0, entry.session.snapshot().top()))
    }

    /// Where `rows` of the terminal of `tile` are on screen.
    pub(super) fn terminal_area(&self, tile: &BoardObject, rows: &Range<u16>) -> Option<Frame> {
        let (_, _, TerminalGrid { grid, dims }) = self.terminal_cells(tile)?;
        let [top, bottom] = [rows.start, rows.end.checked_sub(1)?].map(|row| grid.bounds((row, 0), dims.1));
        let ([x, y], [right, end]) = (xy(top.origin), xy(bottom.bottom_right()));
        Some(Frame { x, y, w: right - x, h: end - y })
    }

    /// The rows of the terminal of `tile` that have selected text.
    pub(super) fn terminal_selected_rows(&self, tile: &BoardObject) -> Option<Range<u16>> {
        let (entry, screen, _) = self.terminal_cells(tile)?;
        let mut rows = entry.selection.as_ref()?.rows(screen.size().1).map(|(row, _)| row);
        let first = rows.next()?;
        Some(first..rows.last().unwrap_or(first) + 1)
    }

    /// The text of the rows that the terminal of `tile` shows.
    pub(super) fn terminal_rows(&self, tile: &BoardObject) -> Option<Vec<String>> {
        let (_, screen, _) = self.terminal_cells(tile)?;
        Some((0..screen.size().0).map(|row| screen.text(row)).collect())
    }

    /// Asks the terminal `id` which finished command the row `row` of what it shows is of, or, without a
    /// row, which was the last, if none runs now.
    pub(super) fn ask_terminal(&self, id: &str, row: Option<u16>) -> Option<smol::channel::Receiver<Option<Block>>> {
        Some(self.terminals.attached.get(id)?.session.block_at(row))
    }

    pub(super) fn terminal_selected_text(&self, id: &str) -> Option<String> {
        let entry = self.terminals.attached.get(id)?;
        let text = entry.selection.as_ref()?.copy(&entry.picture.as_ref()?.0);
        (!text.is_empty()).then_some(text)
    }

    /// Pastes the clipboard's text, or its image, into the terminal that has the keys.
    pub(super) fn paste_terminal_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some((_, session)) = self.terminals.typing else { return };
        let read = clipboard::text(cx, session, self.terminals.stamp());
        cx.spawn(async move |this, cx| {
            let read = read.await;
            if read.as_ref().is_none_or(|text| text.len() == 0) {
                let image = this.update(cx, |viewer, cx| {
                    viewer.paste_target(session).map(|_| clipboard::image(cx))
                });
                if let Ok(Some(image)) = image && let Some(image) = image.await {
                    let _ = this.update(cx, |viewer, cx| {
                        if let Some(id) = viewer.paste_target(session) {
                            viewer.paste_images(id, vec![ImageInput::Bytes(image)], cx);
                        }
                    });
                }
                return;
            }
            if let Some(paste) = read.filter(|paste| paste.len() <= NOTE_BYTES) {
                let _ = this.update(cx, |viewer, cx| viewer.paste_terminal_text(session, &paste.into_text(), cx));
            }
        })
        .detach();
    }

    /// Pastes the last selected text, as a middle click does on Linux.
    fn paste_primary(&mut self, cx: &mut Context<Self>) {
        let Some((_, session)) = self.terminals.typing else { return };
        let read = clipboard::primary(cx);
        cx.spawn(async move |this, cx| {
            if let Some(text) = read.await.filter(|text| !text.is_empty()) {
                let _ = this.update(cx, |viewer, cx| viewer.paste_terminal_text(session, &text, cx));
            }
        }).detach();
    }

    /// Pastes `text` if the stretch of typing `session` goes on.
    fn paste_terminal_text(&mut self, session: u64, text: &str, cx: &mut Context<Self>) {
        let Some(id) = self.paste_target(session) else { return };
        if self.terminals.is_early(&id) {
            self.terminals.early.as_mut().unwrap().1.push(Early::Paste(text.to_owned()));
        } else {
            self.paste_into_terminal(&id, text, cx);
        }
    }

    fn paste_into_terminal(&mut self, id: &str, text: &str, cx: &mut Context<Self>) {
        let Some(snapshot) = self.terminals.session(id).map(TerminalSession::snapshot) else { return };
        if matches!(snapshot.status, Status::Ready) {
            let bracketed = snapshot.screen.bracketed_paste;
            self.note_line(id, &line::pasted(text, bracketed));
            let entry = self.terminals.attached.get_mut(id).unwrap();
            entry.write(terminal::paste(text, bracketed));
            if entry.selection.take().is_some() { cx.notify(); }
        }
    }

    /// The terminal in which the stretch of typing `session` goes on, also while the window is without the keys.
    fn paste_target(&self, session: u64) -> Option<String> {
        let terms = &self.terminals;
        let (id, _) = terms.typing.iter().chain(&terms.away).find(|(_, stamp)| *stamp == session)?;
        (self.selection.single() == Some(id.as_str())).then(|| id.clone())
    }

    /// Copies images to the terminal's host and pastes their paths, before anything typed after.
    pub(super) fn paste_images(&mut self, id: String, images: Vec<ImageInput>, cx: &mut Context<Self>) {
        let stage = {
            let Some(board) = self.scene.as_ref().filter(|board| !board.closed) else { return };
            let Some(host) = self.terminals.link.as_ref().and_then(|link| link.host.as_ref()) else { return };
            let Some(object) = board.terminal(&id) else { return };
            host.image_stage(&board.board, &id, object.terminal_host.as_deref(), board.terminal_home.as_deref())
        };
        let ticket = self.terminals.stamp();
        let Some(entry) = self.terminals.attached.get_mut(&id) else { return };
        if entry.held.is_some() || !matches!(entry.session.snapshot().status, Status::Ready) {
            self.edits.notice = Some("The terminal isn't ready.".into());
            cx.notify();
            return;
        }
        entry.held = Some((ticket, Vec::new()));
        // The paths stand in the line before what the user types from now on.
        let line = self.board_tabs.active_key().cloned().map(|key| {
            let before = std::mem::replace(self.terminals.line(&key, &id), Line::filled());
            (key, before)
        });
        self.edits.notice = Some(if images.len() == 1 { "Copying image…" } else { "Copying images…" }.into());
        cx.notify();
        let copy = cx.background_executor().spawn(async move {
            let images = smol::unblock(move || {
                images.into_iter().enumerate().map(|(n, image)| image.encoded(ticket, n)).collect::<Result<Vec<_>, _>>()
            }).await?;
            stage?.copy(&images).await
        });
        cx.spawn(async move |this, cx| {
            let copied = copy.await;
            let _ = this.update(cx, |viewer, cx| {
                let entry = viewer.terminals.attached.get_mut(&id)
                    .filter(|entry| entry.held.as_ref().is_some_and(|(held, _)| *held == ticket));
                if let Some((key, before)) = line
                    && (entry.is_none() || copied.is_err())
                    && let Some(typed) = viewer.terminals.typed.get_mut(&key).and_then(|typed| typed.get_mut(&id))
                    && typed.line == Line::filled()
                {
                    // Nothing came, and nothing was typed after it.
                    typed.line = before;
                }
                viewer.edits.notice = match (entry, copied) {
                    (Some(entry), copied) => {
                        let (_, held) = entry.held.take().unwrap();
                        let notice = match copied {
                            Ok(paths) => {
                                let bracketed = entry.session.snapshot().screen.bracketed_paste;
                                entry.session.write(terminal::paste(&paths, bracketed));
                                entry.selection = None;
                                None
                            }
                            Err(reason) => Some(super::short_line(&reason).into()),
                        };
                        if !held.is_empty() {
                            entry.session.write(held);
                        }
                        notice
                    }
                    (None, _) => Some("The terminal closed.".into()),
                };
                cx.notify();
            });
        }).detach();
    }

    /// Images dropped at `position`, if a live terminal is there: whether one is.
    pub(super) fn drop_on_terminal(
        &mut self, position: [f64; 2], paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>,
    ) -> bool {
        let Some(id) = self.terminal_at(position, true).map(|(id, _)| id.to_owned()) else { return false };
        if self.terminals.restarting.contains_key(&id) {
            return true;
        }
        if paths.iter().any(|path| super::file_open::media(&path.to_string_lossy()) != Some(super::file_open::Media::Image)) {
            self.edits.notice = Some("Images only.".into());
            cx.notify();
            return true;
        }
        self.release_composer();
        self.selection.select(&id);
        self.type_in_terminal(id.clone());
        self.keyboard.focus(window, cx);
        self.paste_images(id, paths.iter().cloned().map(ImageInput::File).collect(), cx);
        true
    }

    pub(super) fn browser_scroll_unhandled(&mut self, ticket: u64, gesture: u64, cx: &mut Context<Self>) {
        if let Some(pan) = self.terminals.scroll.as_mut().and_then(|g| g.handoff(ticket, gesture)) {
            self.pan_board_scroll(pan, cx);
        }
    }

    pub(super) fn pan_board_scroll(&mut self, delta: [f64; 2], cx: &mut Context<Self>) {
        let delta = if self.diagonal_scrolling() {
            delta
        } else {
            let mut axis = None;
            let axis = self.terminals.scroll.as_mut()
                .map_or(&mut axis, |gesture| &mut gesture.board_axis);
            BoardAxis::constrain(axis, delta)
        };
        if delta != [0., 0.] {
            self.camera.pan(delta);
            self.redraw(cx);
        }
    }

    pub(super) fn content_scroll(
        &mut self,
        event: &ScrollEvent,
        zooming: bool,
        viewport: Frame,
        cx: &mut Context<Self>,
    ) -> bool {
        self.route_scroll(event, scroll_phase(event), zooming, viewport, cx)
    }

    fn route_scroll(
        &mut self,
        event: &ScrollEvent,
        phase: Option<TouchPhase>,
        zooming: bool,
        viewport: Frame,
        cx: &mut Context<Self>,
    ) -> bool {
        use TouchPhase::*;
        let terms = &mut self.terminals;
        if phase == Some(Cancelled) {
            return terms.cancel_scroll(&self.browsers);
        }
        let device = (event.source, matches!(event.delta, ScrollDelta::Pixels(_)));
        if terms.discarded_scroll == Some(device) && phase.is_some() {
            if phase != Some(Started) {
                return true;
            }
            terms.discarded_scroll = None;
        }
        let delta = event.delta.pixel_delta(px(1.));
        let zoom = self.camera.zoom();
        ScrollGesture::observe(&mut terms.scroll, device, phase, event.position, Instant::now(), &self.browsers);
        let rows = |height: f32| match event.delta {
            ScrollDelta::Lines(delta) => delta.y * NOTCH_LINES,
            ScrollDelta::Pixels(delta) => f32::from(delta.y) / height,
        };
        if let Some(route) = terms.scroll.as_mut().and_then(|g| g.route.as_mut()) {
            let (id, row, col, mode, modifiers, remainder, height) = match route {
                ScrollRoute::Canvas => return false,
                ScrollRoute::Chrome(_) => return true,
                ScrollRoute::Browser(wheel) => {
                    self.browsers.scroll(wheel, event, cx);
                    return true;
                }
                ScrollRoute::BrowserHandoff { shift } => {
                    let pan = super::Browsers::pan_delta(event.delta, *shift);
                    self.pan_board_scroll(pan, cx);
                    return true;
                }
                ScrollRoute::Code { id, rev, layout } => {
                    self.code.follow_interaction(id, *rev);
                    if self.code.scroll(id, *rev, CodeTiles::scroll_delta(event.delta, zoom), *layout)
                        || self.code.retry_due(id, *rev)
                    {
                        self.kept.redraw_tile(id, cx);
                    }
                    return true;
                }
                ScrollRoute::Changes { id } => {
                    if self.changes.scroll(id, CodeTiles::scroll_delta(event.delta, zoom)) {
                        self.kept.redraw_tile(id, cx);
                    }
                    return true;
                }
                ScrollRoute::Question { id } => {
                    if self.questions.scroll(id, CodeTiles::scroll_delta(event.delta, zoom)) {
                        self.kept.redraw_tile(id, cx);
                    }
                    return true;
                }
                ScrollRoute::Note { id, rev } => {
                    if matches!(
                        super::note_editor::scroll(
                            &mut self.edits.texts, &mut self.notes, id, *rev, CodeTiles::scroll_delta(event.delta, zoom),
                        ),
                        NoteScroll::Moved { repaint: true }
                    ) || self.notes.retry_due(id, *rev)
                    {
                        self.kept.redraw_tile(id, cx);
                    }
                    return true;
                }
                ScrollRoute::Graph { id, rev, zoom: content } => {
                    if self.graphs.scroll(id, *rev, CodeTiles::scroll_delta(event.delta, zoom), zoom * *content) == Some(true) {
                        self.kept.redraw_tile(id, cx);
                    }
                    return true;
                }
                ScrollRoute::Terminal { id, row, col, mode, modifiers, remainder, height } =>
                    (id, row, col, mode, modifiers, remainder, *height),
            };
            *remainder += rows(height);
            let lines = *remainder as i32;
            *remainder -= lines as f32;
            if lines != 0 && let Some(entry) = terms.attached.get(id) {
                let typing = terms.typing.as_ref().is_some_and(|(active, _)| active == id);
                entry.session.scroll(lines, [*row, *col], *modifiers, typing, Some(*mode));
            }
            return true;
        }
        let origin = self.terminals.scroll.as_ref().unwrap().origin;
        let position = xy(origin.unwrap_or(event.position));
        if !viewport.contains(position) {
            return true;
        }
        let [dx, vertical] = xy(delta);
        let moving = dx != 0. || vertical != 0.;
        if (moving || event.touch_phase == Started)
            && !zooming && self.tool != super::Tool::Move && !self.space_down
            && let Some(target) = self.browser_at(position, false)
        {
            let mut wheel = self.browsers.begin_wheel(target, event, origin);
            self.browsers.scroll(&mut wheel, event, cx);
            self.terminals.scroll.as_mut().unwrap().route = Some(ScrollRoute::Browser(wheel));
            return true;
        }
        if !moving {
            return false;
        }
        let mut route = ScrollRoute::Canvas;
        let content_first = !zooming && self.tool != super::Tool::Move
            && !self.space_down && vertical.abs() > dx.abs();
        if content_first && let Some((id, frame)) = self.terminal_at(position, false)
        {
            let terms = &self.terminals;
            let entry = &terms.attached[id];
            let cells = entry.picture.as_ref().map_or(Cells::GUESS, |(_, picture)| picture.cells);
            let grid = TerminalGrid::new(frame, zoom, cells, (0, 0));
            let (row, col) = grid.cell(position);
            let (row, col) = (row as u16, col as u16);
            let height = grid.grid.row_height();
            let dy = rows(height);
            let lines = if dy.abs() < 1. { dy.signum() as i32 } else { dy as i32 };
            if let Some(mode) = entry.session.scroll(
                lines, [row, col], event.modifiers, terms.typing() == Some(id), None,
            ) {
                route = ScrollRoute::Terminal {
                    id: id.to_owned(),
                    row,
                    col,
                    mode,
                    modifiers: event.modifiers,
                    remainder: dy - lines as f32,
                    height,
                };
            }
        } else if content_first && zoom >= BODY_ZOOM
            && let Some(object) = self.scene.as_ref().and_then(|board| {
                let hit = CanvasHit::Select { shapes: false };
                Self::object_at(board, self.camera, hit, self.edits.preview(), position, None)
            })
        {
            // Where the viewer draws it, which a pending move commit has moved.
            let frame = self.edits.preview().map_or(object.frame, |moved| moved.shown(object, object.frame));
            let frame = self.camera.screen_frame(frame);
            let delta = CodeTiles::scroll_delta(event.delta, zoom);
            let (id, rev) = (&object.id, object.rev);
            match object.kind {
                Kind::Code
                    if let Some(layout) = CodeLayout::new(object, frame, zoom)
                        && layout.rows.contains(position) =>
                {
                    let rev = self.code.follow_interaction(id, rev);
                    if !self.code.can_scroll(id, rev, delta, layout) {
                        if object.followed_terminal().is_some() {
                            return true;
                        }
                        self.terminals.scroll.as_mut().unwrap().route = Some(ScrollRoute::Canvas);
                        return false;
                    }
                    let moved = self.code.scroll(id, rev, delta, layout);
                    if moved || self.code.retry_due(id, rev) {
                        self.kept.redraw_tile(id, cx);
                    }
                    if moved {
                        route = ScrollRoute::Code { id: id.clone(), rev, layout };
                    } else {
                        // A truncation footer consumes this tick without starting a gesture.
                        return true;
                    }
                }
                Kind::Changes
                    if ChangesLayout::new(object, frame, zoom).is_some_and(|layout| layout.body.contains(position))
                        && self.changes.can_scroll(id, delta) =>
                {
                    self.changes.scroll(id, delta);
                    self.kept.redraw_tile(id, cx);
                    route = ScrollRoute::Changes { id: id.clone() };
                }
                Kind::Note
                    if let Some(layout) = NoteLayout::new(frame, zoom, object.content_zoom)
                        && layout.rows.contains(position) =>
                {
                    match super::note_editor::scroll(&mut self.edits.texts, &mut self.notes, id, rev, delta) {
                        NoteScroll::Moved { repaint } => {
                            if repaint || self.notes.retry_due(id, rev) {
                                self.kept.redraw_tile(id, cx);
                            }
                            route = ScrollRoute::Note { id: id.clone(), rev };
                        }
                        NoteScroll::Cap => return true,
                        NoteScroll::Edge => {}
                    }
                }
                Kind::Question if titled(frame, zoom) && self.questions.scroll(id, delta) => {
                    self.kept.redraw_tile(id, cx);
                    route = ScrollRoute::Question { id: id.clone() };
                }
                Kind::Diagram if bodied(frame, zoom) => {
                    let content = object.content_zoom;
                    if let Some(repaint) = self.graphs.scroll_at(id, rev, delta, graph_body(frame, zoom), zoom * content, position) {
                        if repaint {
                            self.kept.redraw_tile(id, cx);
                        }
                        route = ScrollRoute::Graph { id: id.clone(), rev, zoom: content };
                    }
                }
                _ => {}
            }
        }
        let consumed = !matches!(route, ScrollRoute::Canvas);
        self.terminals.scroll.as_mut().unwrap().route = Some(route);
        consumed
    }
}

/// The link at `hit`: the one that the program gave the text, or one that the text itself is.
fn terminal_link(screen: &VisibleScreen, hit: CellPoint) -> Option<String> {
    if let Some(link) = screen.link(hit) {
        return Some(link.to_string());
    }
    let (line, byte) = screen.line_at(hit)?;
    super::content_links::link_at(&line, byte).map(str::to_owned)
}

pub(super) fn terminal_clipboard_key(key: &gpui::Keystroke, name: &str) -> bool {
    let Modifiers {
        control,
        platform,
        shift,
        alt,
        ..
    } = key.modifiers;
    key.key.eq_ignore_ascii_case(name)
        && !alt && !key.modifiers.function
        && ((control && shift && !platform)
            || (cfg!(target_os = "macos") && platform && !control && !shift))
}

/// The width and the height that a terminal's cells have on a tile with `frame`, at 100%.
fn room(frame: Frame) -> [f64; 2] {
    [frame.w - 2. - 2. * SIDE, frame.h - TILE_HEADER - 2. - 2. * TOP].map(|side| side.max(0.))
}

/// The size of the terminal on a tile that has `frame` on its board: the same at every zoom of the
/// board, so that no program draws itself anew for one.
fn pty_size(frame: Frame, cells: Cells) -> Option<PtySize> {
    let [width, height] = room(frame);
    let cols = ((width / f64::from(cells.width())) as u16).min(240);
    let rows = ((height / f64::from(cells.height())) as u16).min(100);
    // Text of 800% leaves a tile of the usual size about ten columns.
    (cols >= 4 && rows >= 1).then(|| grid_size(rows, cols, cells))
}

fn grid_size(rows: u16, cols: u16, cells: Cells) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: (f32::from(cols) * cells.width()) as u16,
        pixel_height: (f32::from(rows) * cells.height()) as u16,
    }
}

/// A terminal's screen, for the picture of its tile.
pub(super) struct Screen {
    picture: Arc<Picture>,
    size: [f32; 2],
}

impl Screen {
    pub(super) fn draw(&self, paper: &mut Paper<'_>) {
        let ([w, h], top) = (self.size, 1. + TILE_HEADER as f32);
        self.picture.draw_small(paper, [0., top, w, h], [1. + SIDE as f32, top + TOP as f32]);
    }

    /// The screen as large as its box has room for, from the left top.
    pub(super) fn fitted(self) -> Canvas<()> {
        gpui::canvas(|_, _, _| (), move |bounds, (), window, cx| {
            let [w, h] = [self.size[0], self.size[1] - TILE_HEADER as f32];
            let zoom = (f32::from(bounds.size.width) / w).min(f32::from(bounds.size.height) / h);
            window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                window.paint_quad(gpui::fill(bounds, rgb(self.picture.paper())).corner_radii(px(6.)));
                let at = bounds.origin + point(px(SIDE as f32 * zoom), px(TOP as f32 * zoom));
                self.picture.paint((at, zoom), false, None, None, window, cx);
            });
        })
    }
}

pub(super) struct Card<'a> {
    phase: CardPhase<'a>,
    pub(super) restarting: bool,
    /// Its program has just rung the bell.
    bell: bool,
}

enum CardPhase<'a> {
    Cached(&'a Arc<Picture>),
    Connecting,
    Live { picture: &'a Arc<Picture>, typing: bool, selection: Option<&'a TextRange>, preedit: Option<&'a str> },
    /// Why it has no program, and what that showed last.
    Unavailable(&'a str, Option<&'a Arc<Picture>>),
}

/// How the program of a terminal does, in the marks and colors of the work panel.
pub(super) fn mark(object: &BoardObject, terminal: Option<&Card<'_>>) -> (icons::Icon, u32) {
    match object.terminal_lifecycle() {
        Some("working") => (icons::WORKING, ACCENT),
        Some("blocked") => (icons::NEEDS_YOU, STALE),
        Some("done") if object.terminal_needs_seen() => (icons::CHECK, DONE),
        None if terminal.is_some_and(|card| card.reason().is_some() && !card.ended()) => (icons::TERMINAL, ERROR),
        _ => (icons::TERMINAL, MUTED),
    }
}

/// The same in words, at the right of its title, and their color. `label` is what its card says of it.
pub(super) fn says(object: &BoardObject, terminal: Option<&Card<'_>>, label: Option<SharedString>) -> (SharedString, u32) {
    let status = object.terminal_lifecycle();
    let agent = status.map(|status| match status {
        "working" => "Working",
        "blocked" => "Needs you",
        "done" if object.terminal_needs_seen() => "Done",
        "done" | "idle" => "Idle",
        _ => "Unknown",
    });
    if terminal.is_some_and(|card| card.restarting) {
        ("Restarting".into(), MUTED)
    } else if let Some(label) = label {
        (label, if terminal.is_some_and(Card::typing) { FOCUS_RING } else { MUTED })
    } else {
        let says = match (agent, object.model()) {
            (Some(agent), Some(model)) => format!("{agent} · {model}").into(),
            (agent, _) => SharedString::new_static(agent.unwrap_or_default()),
        };
        (says, if status == Some("blocked") { STALE } else { MUTED })
    }
}

pub(super) fn words(object: &BoardObject, terminal: Option<&Card<'_>>, text: &CardText) -> Option<AnyElement> {
    let (says, color) = says(object, terminal, terminal.and_then(Card::label));
    let bell = terminal.is_some_and(|card| card.bell).then(|| bell(text.detail.0));
    (bell.is_some() || !says.is_empty()).then(|| {
        div().flex().items_center().gap(px(super::tile_frame::GAP * text.zoom)).children(bell)
            .child(text.words(says).text_color(rgb(color))).into_any_element()
    })
}

fn bell(diameter: Pixels) -> Canvas<()> {
    gpui::canvas(|_, _, _| (), move |bounds, (), window, _| {
        let half = diameter / 2.;
        let at = |x: f32, y: f32| bounds.origin + point(half * x, half * y);
        let mut path = PathBuilder::fill();
        path.move_to(at(0.24, 1.5));
        path.line_to(at(0.5, 1.14));
        path.line_to(at(0.5, 0.82));
        path.cubic_bezier_to(at(1.5, 0.82), at(0.5, 0.08), at(1.5, 0.08));
        path.line_to(at(1.5, 1.14));
        path.line_to(at(1.76, 1.5));
        path.close();
        path.move_to(at(0.74, 1.66));
        path.curve_to(at(1.26, 1.66), at(1., 2.2));
        path.close();
        super::paint(window, path.build(), INK);
    }).size(diameter).flex_none()
}

impl Card<'_> {
    pub(super) fn typing(&self) -> bool {
        matches!(self.phase, CardPhase::Live { typing: true, .. })
    }

    pub(super) fn label(&self) -> Option<SharedString> {
        match &self.phase {
            CardPhase::Connecting => None,
            CardPhase::Cached(_) => Some("Reconnecting…".into()),
            CardPhase::Live { picture, typing, .. } if picture.scrollback != 0 => Some(
                format!("↑ {}{}", picture.scrollback, if *typing { " · Typing" } else { "" }).into(),
            ),
            CardPhase::Live { typing: true, .. } => Some("Typing".into()),
            CardPhase::Live { .. } | CardPhase::Unavailable(..) => None,
        }
    }

    /// What its title bar says from afar, where terminals take turns to be attached.
    pub(super) fn standing(&self) -> Option<SharedString> {
        self.label().filter(|_| !matches!(self.phase, CardPhase::Cached(_)))
    }

    /// Whether it has nothing to show yet.
    pub(super) fn connecting(&self) -> bool {
        matches!(self.phase, CardPhase::Connecting)
    }

    pub(super) fn reason(&self) -> Option<&str> {
        match self.phase {
            CardPhase::Unavailable(reason, _) => Some(reason),
            _ => None,
        }
    }

    /// Whether its program has ended: the host has no session of it.
    pub(super) fn ended(&self) -> bool {
        self.reason().is_some_and(|reason| reason.ends_with("not found or unresponsive"))
    }

    /// Whether it still shows what was on its screen before.
    pub(super) fn stale(&self) -> bool {
        matches!(self.phase, CardPhase::Unavailable(_, Some(_)))
    }

    /// The body of the tile whose `frame` on screen is at `zoom`, and whose lower corners are rounded
    /// by `corner`. A notice as high as `strip` is over its top: its rows go down as far as there is room.
    pub(super) fn content(&self, corner: Pixels, frame: Frame, zoom: f64, strip: f64) -> Option<Canvas<()>> {
        let (picture, typing, selection, preedit) = match &self.phase {
            CardPhase::Live { picture, typing, selection, preedit } => {
                (Arc::clone(picture), *typing, selection.cloned(), preedit.map(str::to_owned))
            }
            CardPhase::Cached(picture) | CardPhase::Unavailable(_, Some(picture)) => (Arc::clone(picture), false, None, None),
            _ => return None,
        };
        let frame = Frame { y: frame.y + strip.min(f64::from(picture.free()) * zoom), ..frame };
        Some(
            gpui::canvas(
                |_, _, _| (),
                move |bounds, (), window, cx| {
                    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                        let paper = picture.paper();
                        if resolve(paper) != resolve(TILE) {
                            let corners = gpui::Corners { bottom_left: corner, bottom_right: corner, ..Default::default() };
                            window.paint_quad(gpui::fill(bounds, rgb(paper)).corner_radii(corners));
                        }
                        picture.paint(
                            (grid_start(frame, zoom, picture.cells), zoom as f32),
                            typing && window.is_window_active(),
                            selection.as_ref(),
                            preedit.as_deref(),
                            window,
                            cx,
                        );
                    });
                },
            )
            .absolute()
            .top(pixels(1. + TILE_HEADER * zoom))
            .left(px(1.))
            .right(px(1.))
            .bottom(px(1.)),
        )
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn detached_mention_paste_only_queues_for_its_live_scope_and_does_not_take_typing_focus() {
        let board = Scene::from_snapshot(serde_json::from_str(&serde_json::json!({
            "board": "brd_fixture", "root": "/repo", "revision": 1, "opening": "o1",
            "objects": [{
                "id": "obj_target", "type": "terminal", "rev": 1, "z": 0,
                "frame": {"x": 0, "y": 0, "w": 320, "h": 180}, "props": {}
            }]
        }).to_string()).unwrap());
        let now = Instant::now();
        let valid_until = now + Duration::from_secs(10);
        let cases = [
            (board.board.as_str(), board.epoch, 1, valid_until, None),
            ("brd_other", board.epoch, 1, valid_until, Some(MENTION_PASTE_NOT_READY)),
            (board.board.as_str(), board.epoch, 2, valid_until, Some(MENTION_PASTE_NOT_READY)),
            (board.board.as_str(), board.epoch + 1, 1, valid_until, Some(MENTION_PASTE_NOT_READY)),
            (board.board.as_str(), board.epoch, 1, now, Some(MENTION_PASTE_TIMED_OUT)),
        ];

        for (board_id, epoch, link, deadline, refused) in cases {
            let mut terms = Terminals::default();
            terms.focus("obj_other".into());
            let mut parser = vt100::Parser::new(3, 24, 0);
            parser.process(b"\x1b[?2004h");
            let (session, input, stopped) = terminal::record_input(Arc::new(VisibleScreen::new(parser.screen())));
            session.set_preview(false);
            let (permit, receipt) = terminal::PastePermit::new();
            let pending = terminal::PendingPaste::new(terminal::BracketedPaste::new("context"), deadline, permit);
            let size = pty_size(board.terminal("obj_target").unwrap().frame, Cells::GUESS).unwrap();
            terms.attached.insert("obj_target".into(), Attached::new(session, size));
            terms.mention_paste = Some(MentionPaste {
                id: "obj_target".into(), board: board_id.into(), epoch, link, deadline, pending,
            });
            terms.validate_mention_paste(&board, 1, now);
            terms.drive_mention_paste(&board, None);
            assert_eq!(terms.typing(), Some("obj_other"));
            if let Some(reason) = refused {
                assert!(input.try_recv().is_none());
                assert_eq!(smol::block_on(receipt.received()), Err(reason));
            } else {
                assert_eq!(input.try_recv().unwrap(), b"\x1b[200~context\x1b[201~");
                assert!(!stopped.is_closed());
            }
        }
    }

    #[test]
    fn a_terminal_has_the_same_cells_at_the_same_places_of_its_tile_at_every_zoom() {
        let frame = Frame { x: 100., y: 60., w: 640., h: 400. };
        let size = pty_size(frame, Cells::GUESS).unwrap();
        assert_eq!((size.rows, size.cols), (19, 73));
        for zoom in [0.35, 0.5, 0.75, 1., 2.] {
            let shown = Frame { x: frame.x * zoom, y: frame.y * zoom, w: frame.w * zoom, h: frame.h * zoom };
            let grid = TerminalGrid::new(shown, zoom, Cells::GUESS, (size.rows, size.cols));
            for (row, col) in [(0, 0), (10, 40), (size.rows - 1, size.cols - 1)] {
                let middle = [
                    shown.x + 1. + (SIDE + (f64::from(col) + 0.5) * 8.5) * zoom,
                    shown.y + 1. + (TILE_HEADER + TOP + (f64::from(row) + 0.5) * 18.5) * zoom,
                ];
                assert_eq!(grid.hit(middle), Some((row, col)), "{zoom}");
            }
            assert_eq!(grid.hit([shown.x + shown.w - 1., shown.y + shown.h - 1.]), None, "{zoom}");
        }
    }

    #[test]
    fn the_grid_of_another_viewer_fills_the_tile_and_is_hit_where_it_is_drawn() {
        let frame = Frame { x: 100., y: 60., w: 1000., h: 620. };
        let [width, height] = room(frame);
        for dims in [(64, 128), (20, 60), (24, 200), (90, 100)] {
            let screen = terminal::screen_after(dims.0, dims.1, "");
            let theirs = terminal::Snapshot::of(screen, true);
            let cells = fitted(Cells::GUESS, &theirs, frame);
            for zoom in [0.35, 0.5, 1., 1.3, 2.] {
                let shown = Frame { x: frame.x * zoom, y: frame.y * zoom, w: frame.w * zoom, h: frame.h * zoom };
                let grid = TerminalGrid::new(shown, zoom, cells, dims);
                let start = [shown.x + 1. + SIDE * zoom, shown.y + 1. + (TILE_HEADER + TOP) * zoom];
                let at = |right: f64, down: f64| grid.hit([start[0] + right, start[1] + down]);
                assert_eq!(at(0.5, 0.5), Some((0, 0)), "{dims:?} at {zoom}");
                // One of the two sides has no room left, and neither has too little.
                let (right, down) = (width * zoom, height * zoom);
                assert_eq!(at(right + 1.5, 1.), None, "{dims:?} at {zoom}");
                assert_eq!(at(1., down + 1.5), None, "{dims:?} at {zoom}");
                assert!(
                    at(right - 1.5, 0.5) == Some((0, dims.1 - 1)) || at(0.5, down - 1.5) == Some((dims.0 - 1, 0)),
                    "{dims:?} at {zoom}"
                );
            }
        }
        let own = terminal::Snapshot::of(terminal::screen_after(20, 60, ""), false);
        assert_eq!(fitted(Cells::GUESS, &own, frame), Cells::GUESS);
    }

    #[test]
    fn a_new_attachment_takes_the_place_of_a_misdrawn_one_only_once_nothing_typed_is_on_its_way() {
        let session = || terminal::record_input(terminal::screen_after(3, 24, ""));
        let now = Instant::now();
        let ((old, input, old_stopped), (new, _writes, _stopped)) = (session(), session());
        let new_serial = new.serial();
        let mut entry = Attached::new(old, PtySize::default());
        let (mut renewals, mut retiring, mut new) = (Renewals::default(), Vec::new(), Some(new));
        let mut drive = |entry: &mut Attached, now| renewals.drive("obj_a", entry, &mut retiring, now, |_| new.take());
        assert_eq!(drive(&mut entry, now), None);
        terminal::misdraw(&entry.session);
        drive(&mut entry, now);

        entry.write(b"a".to_vec());
        let typed = entry.typed.unwrap();
        assert_eq!(drive(&mut entry, typed), Some(typed + LANDS));
        assert_eq!(input.try_recv().unwrap(), b"a");
        assert!(!old_stopped.is_closed());
        assert_eq!(drive(&mut entry, typed + LANDS), None);
        assert_eq!(entry.session.serial(), new_serial);
        assert!(old_stopped.is_closed());
        assert_eq!(retiring.len(), 1);
        assert!(new.is_none());
    }

    #[test]
    fn a_terminal_gets_the_columns_and_rows_that_its_zoom_leaves_room_for() {
        let frame = Frame { x: 0., y: 0., w: 640., h: 400. };
        let grid = |w, h, content: f32| {
            let size = pty_size(frame, Cells::of(w * content, h * content)).unwrap();
            (size.cols, size.rows)
        };
        assert_eq!([1., 0.5, 2., 8.].map(|content| grid(8., 17., content)), [(77, 21), (155, 42), (38, 10), (9, 2)]);
        // The program hears of as many pixels as its cells have.
        let size = pty_size(frame, Cells::of(16., 34.)).unwrap();
        assert_eq!((size.pixel_width, size.pixel_height), (38 * 16, 10 * 34));
    }

    #[cfg(target_os = "linux")]
    pub(in crate::viewer) fn record_terminal(viewer: &mut Viewer, id: &str) -> (terminal::InputReceiver, smol::channel::Receiver<()>) {
        record_terminal_with_modes(viewer, id, b"")
    }

    #[cfg(target_os = "linux")]
    pub(in crate::viewer) fn record_terminal_with_modes(
        viewer: &mut Viewer, id: &str, modes: &[u8],
    ) -> (terminal::InputReceiver, smol::channel::Receiver<()>) {
        let frame = viewer.scene.as_ref().unwrap().object(id).unwrap().frame;
        let size = pty_size(frame, Cells::GUESS).unwrap();
        let screen = terminal::screen_after(size.rows, size.cols, std::str::from_utf8(modes).unwrap());
        let picture = Arc::new(Picture::blank(&screen, 0, Cells::GUESS));
        let (session, writes, stopped) = terminal::record_input(Arc::clone(&screen));
        viewer.terminals.attached.insert(id.into(), Attached {
            picture: Some((screen, picture)), fresh: true, ..Attached::new(session, size)
        });
        (writes, stopped)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn opening_restart_blocks_attention_without_restarting_the_terminal() {
        use super::super::tests::with_keyboard_board;
        use easl_desktop::Follower;
        use serde_json::json;

        with_keyboard_board(json!([
            {"id": "obj_term", "type": "terminal", "rev": 1, "z": 0,
             "frame": {"x": 0, "y": 0, "w": 320, "h": 180}, "props": {}},
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.live = Some(Follower::new(Link::Socket("/fixture/restart.sock".into())));
                let (_input, stopped) = record_terminal_with_modes(viewer, "obj_term", b"\x1b[?2004h");
                let (permit, receipt) = viewer.composer.track_mention_paste("obj_term");
                let deadline = Instant::now() + Duration::from_secs(30);
                let pending = terminal::PendingPaste::new(terminal::BracketedPaste::new("context"), deadline, permit);
                viewer.deliver_paste_mentions("obj_term".into(), pending, deadline, cx).unwrap();
                assert!(viewer.can_land_attention());

                viewer.restart_terminal("obj_term".into(), window, cx);
                assert!(viewer.confirmation.is_some());
                assert!(!viewer.can_land_attention());
                assert!(!viewer.terminals.card("obj_term").unwrap().restarting);
                assert_eq!(smol::block_on(smol::future::poll_once(receipt.received())), Some(Err(MENTION_PASTE_NOT_READY)));

                viewer.answer_confirmation(false);
                assert!(viewer.can_land_attention());
                assert!(!stopped.is_closed());
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn walkthrough_selects_a_restarting_terminal_and_rebound_steps_cross_its_replacement() {
        use super::super::{shortcuts_config::Action, tests::{press_viewer_key, with_keyboard_board}};
        use gpui::Keystroke;
        use serde_json::{Value, json};

        with_keyboard_board(json!([
            {"id": "obj_note", "type": "note", "rev": 1, "z": 0,
             "frame": {"x": 0, "y": 0, "w": 160, "h": 120}, "props": {}},
            {"id": "obj_term", "type": "terminal", "rev": 1, "z": 1,
             "frame": {"x": 240, "y": 0, "w": 160, "h": 120}, "props": {}},
            {"id": "obj_other", "type": "terminal", "rev": 1, "z": 2,
             "frame": {"x": 480, "y": 0, "w": 160, "h": 120}, "props": {}}
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let (old_input, old_stopped) = record_terminal(viewer, "obj_term");
                let ticket = viewer.terminals.stamp();
                viewer.terminals.restarting.insert("obj_term".into(), ticket);
                viewer.selection.select("obj_note");
                press_viewer_key(viewer, window, cx, "ctrl-alt-right");
                assert_eq!(viewer.selection.single(), Some("obj_term"));
                assert_eq!(viewer.terminals.typing(), None);
                press_viewer_key(viewer, window, cx, "x");
                assert!(old_input.try_recv().is_none());

                // Inject a stale owner to test retirement independently of the focus guard.
                viewer.terminals.focus("obj_term".into());
                viewer.finish_terminal_restart("obj_term".into(), ticket, Ok(Value::Null), cx);
                assert!(old_stopped.is_closed());
                assert_eq!(viewer.terminals.typing(), None);
                viewer.terminals.retiring.clear();
                let (replacement_input, _replacement_stopped) = record_terminal(viewer, "obj_term");
                assert_eq!(viewer.selection.single(), Some("obj_term"));
                assert_eq!(viewer.terminals.typing(), None);
                press_viewer_key(viewer, window, cx, "x");
                assert!(replacement_input.try_recv().is_none());

                viewer.selection.select("obj_note");
                let step = Keystroke::parse("ctrl-alt-j").unwrap();
                viewer.shortcuts.rebind_for_test(Action::StepRight, &step);
                viewer.key_down(&KeyDownEvent {
                    native_key_code: None,
                    keystroke: step.clone(), is_held: false, prefer_character_input: false,
                }, window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_term"));
                assert_eq!(viewer.terminals.typing(), Some("obj_term"));
                let bare = Keystroke::parse("j").unwrap();
                viewer.key_down(&KeyDownEvent {
                    native_key_code: None,
                    keystroke: bare.clone(), is_held: true, prefer_character_input: false,
                }, window, cx);
                viewer.key_up(&gpui::KeyUpEvent { keystroke: bare, native_key_code: None }, window, cx);
                assert!(replacement_input.try_recv().is_none());

                let (_, other_stopped) = record_terminal(viewer, "obj_other");
                let other_ticket = viewer.terminals.stamp();
                viewer.terminals.restarting.insert("obj_other".into(), other_ticket);
                viewer.finish_terminal_restart("obj_other".into(), other_ticket, Ok(Value::Null), cx);
                assert!(other_stopped.is_closed());
                assert_eq!(viewer.terminals.typing(), Some("obj_term"));
                press_viewer_key(viewer, window, cx, "x");
                assert_eq!(replacement_input.try_recv().unwrap(), b"x");
                viewer.shortcuts.rebind_for_test(Action::StepLeft, &Keystroke::parse("ctrl-c").unwrap());
                press_viewer_key(viewer, window, cx, "ctrl-c");
                assert_eq!(viewer.selection.single(), Some("obj_term"));
                assert_eq!(replacement_input.try_recv().unwrap(), b"\x03");

                press_viewer_key(viewer, window, cx, "ctrl-alt-j");
                assert_eq!(viewer.selection.single(), Some("obj_other"));
                assert_eq!(viewer.terminals.typing(), None);
                assert!(replacement_input.try_recv().is_none());
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ready_terminal_step_capture_follows_only_the_press_that_stepped() {
        use super::super::{shortcuts_config::Action, tests::with_keyboard_board};
        use gpui::{AnyWindowHandle, KeyUpEvent, Keystroke, Modifiers, ModifiersChangedEvent, PlatformInput};
        use serde_json::json;

        with_keyboard_board(json!([
            {"id": "obj_start", "type": "note", "rev": 1, "z": 0,
             "frame": {"x": 0, "y": 0, "w": 160, "h": 120}, "props": {}},
            {"id": "obj_term", "type": "terminal", "rev": 1, "z": 1,
             "frame": {"x": 240, "y": 0, "w": 160, "h": 120}, "props": {}},
            {"id": "obj_end", "type": "note", "rev": 1, "z": 2,
             "frame": {"x": 480, "y": 0, "w": 160, "h": 120}, "props": {}}
        ]), |cx, handle| {
            let right = Keystroke::parse("ctrl-alt-right").unwrap();
            let other = Keystroke::parse("x").unwrap();
            let (right_code, other_code, hyphen_code) = (Some(106), Some(45), Some(12));
            // GPUI folds Shift into the symbol, so Ctrl+Shift+hyphen is reported as Ctrl+_.
            let step = Keystroke::parse("ctrl-_").unwrap();
            let hyphen = Keystroke { key: "-".into(), key_char: Some("-".into()), ..Default::default() };
            let (input, _stopped) = handle.update(cx, |viewer, _, _| {
                assert!(viewer.keys.is_none());
                record_terminal(viewer, "obj_term")
            }).unwrap();
            let window: AnyWindowHandle = handle.into();
            let send = |cx: &mut gpui::App, event| {
                window.update(cx, |_, window, cx| window.dispatch_event(event, cx)).unwrap()
            };
            let modifiers = |cx: &mut gpui::App, shift, control| {
                send(cx, PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers: Modifiers { shift, control, ..Default::default() },
                    ..Default::default()
                }));
            };
            let down = |cx: &mut gpui::App, keystroke: &Keystroke, native_key_code, is_held| {
                send(cx, PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: keystroke.clone(), native_key_code, is_held, prefer_character_input: false,
                }));
            };
            let up = |cx: &mut gpui::App, keystroke: &Keystroke, native_key_code| {
                send(cx, PlatformInput::KeyUp(KeyUpEvent {
                    keystroke: keystroke.clone(), native_key_code,
                })).propagate
            };

            let enter_terminal = |cx: &mut gpui::App, key: &Keystroke, code| {
                handle.update(cx, |viewer, _, _| viewer.selection.select("obj_start")).unwrap();
                down(cx, key, code, false);
                handle.update(cx, |viewer, _, _| {
                    assert_eq!(viewer.selection.single(), Some("obj_term"));
                    assert_eq!(viewer.terminals.typing(), Some("obj_term"));
                }).unwrap();
            };

            // Wayland does not dispatch the press of a key already down when focus entered.
            for (right_code, other_code) in [(right_code, other_code), (None, None)] {
                enter_terminal(cx, &right, right_code);
                assert!(up(cx, &other, other_code));
                down(cx, &right, right_code, true);
                assert!(input.try_recv().is_none());
                assert!(!up(cx, &right, right_code));
            }

            handle.update(cx, |viewer, _, _| {
                viewer.shortcuts.rebind_for_test(Action::StepRight, &step);
            }).unwrap();
            let enter_with_shift = |cx: &mut gpui::App| {
                modifiers(cx, true, true);
                enter_terminal(cx, &step, hyphen_code);
                modifiers(cx, false, true);
                modifiers(cx, false, false);
                down(cx, &hyphen, hyphen_code, true);
                assert!(input.try_recv().is_none());
            };
            let step_out = |cx: &mut gpui::App| {
                down(cx, &step, hyphen_code, false);
                assert!(!up(cx, &step, hyphen_code));
                handle.update(cx, |viewer, _, _| {
                    assert_eq!(viewer.selection.single(), Some("obj_end"));
                    assert_eq!(viewer.terminals.typing(), None);
                }).unwrap();
                assert!(input.try_recv().is_none());
            };
            let type_x = |cx: &mut gpui::App| {
                down(cx, &other, other_code, false);
                down(cx, &other, other_code, true);
                assert_eq!(input.try_recv().unwrap(), b"x");
                assert_eq!(input.try_recv().unwrap(), b"x");
            };

            for step_up_first in [false, true] {
                enter_with_shift(cx);
                type_x(cx);
                if step_up_first {
                    assert!(!up(cx, &hyphen, hyphen_code));
                    down(cx, &other, other_code, true);
                    assert_eq!(input.try_recv().unwrap(), b"x");
                    assert!(up(cx, &other, other_code));
                } else {
                    assert!(up(cx, &other, other_code));
                    down(cx, &hyphen, hyphen_code, true);
                    assert!(input.try_recv().is_none());
                    assert!(!up(cx, &hyphen, hyphen_code));
                }
                down(cx, &hyphen, hyphen_code, false);
                down(cx, &hyphen, hyphen_code, true);
                assert!(up(cx, &hyphen, hyphen_code));
                assert_eq!(input.try_recv().unwrap(), b"-");
                assert_eq!(input.try_recv().unwrap(), b"-");
                step_out(cx);
            }

            enter_with_shift(cx);
            type_x(cx);
            assert!(up(cx, &other, other_code));
            down(cx, &hyphen, hyphen_code, false);
            down(cx, &hyphen, hyphen_code, true);
            assert!(up(cx, &hyphen, hyphen_code));
            assert_eq!(input.try_recv().unwrap(), b"-");
            assert_eq!(input.try_recv().unwrap(), b"-");
            step_out(cx);

            // A fresh Step reuses its own code even when the last Step release went missing.
            enter_with_shift(cx);
            step_out(cx);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminal_gets_keys_but_explicit_edit_menu_replays_the_board() {
        use super::super::{app_menu::Invoke, browser_tiles::tests::with_page, shortcuts_config::Action};
        use gpui::Keystroke;

        with_page(|cx, handle, _| {
            handle.update(cx, |viewer, window, cx| {
                viewer.browsers.blur();
                viewer.scene.as_mut().unwrap().opening = Some("opening".into());
                viewer.selection.select("obj_term");
                viewer.terminals.focus("obj_term".into());
                for chord in ["ctrl-t", "ctrl-w", "ctrl-n", "ctrl-z", "ctrl-shift-z"] {
                    let event = KeyDownEvent {
                        native_key_code: None,
                        keystroke: Keystroke::parse(chord).unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    };
                    viewer.key_down(&event, window, cx);
                    assert!(viewer.edits.notice.is_none(), "{chord}");
                    assert!(viewer.edits.texts.open.is_none() && viewer.find.is_none(), "{chord}");
                    assert_eq!(viewer.terminals.typing(), Some("obj_term"), "{chord}");
                }
                for (action, notice) in [
                    (Action::Undo, "Nothing to undo."),
                    (Action::Redo, "Nothing to redo."),
                ] {
                    viewer.menu_invoke(&Invoke(action), window, cx);
                    assert_eq!(viewer.edits.notice.as_deref(), Some(notice));
                    assert_eq!(viewer.terminals.typing(), Some("obj_term"));
                }
                viewer.menu_invoke(&Invoke(Action::Find), window, cx);
                assert!(viewer.find.is_some());
                assert!(viewer.terminals.typing().is_none());
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    fn two_terminals() -> serde_json::Value {
        serde_json::json!([
            {"id": "obj_term", "type": "terminal", "rev": 1, "z": 0,
                "frame": {"x": 0, "y": 0, "w": 320, "h": 180}, "props": {}},
            {"id": "obj_quiet", "type": "terminal", "rev": 1, "z": 1,
                "frame": {"x": 400, "y": 0, "w": 320, "h": 180}, "props": {}},
        ])
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_selection_goes_on_at_the_same_cells_when_the_board_zooms_under_it() {
        use super::super::tests::with_keyboard_board;

        with_keyboard_board(two_terminals(), |cx, handle| {
            handle.update(cx, |viewer, _, cx| {
                let _host = record_terminal_with_modes(viewer, "obj_term", b"alpha beta gamma");
                let cell = |viewer: &Viewer, col: f64| {
                    let (shown, zoom) = (viewer.camera.screen_frame(Frame { x: 0., y: 0., w: 320., h: 180. }), viewer.camera.zoom());
                    point(
                        pixels(shown.x + 1. + (SIDE + (col + 0.5) * 8.5) * zoom),
                        pixels(shown.y + 1. + (TILE_HEADER + TOP + 0.5 * 18.5) * zoom),
                    )
                };
                let press = MouseDownEvent {
                    button: MouseButton::Left, position: cell(viewer, 0.), modifiers: Modifiers::default(),
                    click_count: 1, first_mouse: false,
                };
                assert!(viewer.terminal_press(&press, cx));
                viewer.camera.zoom_to(0.5, [200., 90.]);
                viewer.terminal_move(&MouseMoveEvent {
                    position: cell(viewer, 9.), modifiers: Modifiers::default(), pressed_button: Some(MouseButton::Left),
                }, cx);
                assert_eq!(viewer.terminal_selected_text("obj_term").as_deref(), Some("alpha beta"));
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_terminal_out_of_view_keeps_its_attachment_for_a_while_and_then_its_last_screen() {
        use super::super::tests::with_keyboard_board;

        with_keyboard_board(two_terminals(), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.terminals.set_link(&Link::Socket("/fixture/host.sock".into()), cx);
                let (_keys, stopped) = record_terminal_with_modes(viewer, "obj_term", b"alpha");
                let view = viewer.viewport(window);
                viewer.sync_terminals(view, window, cx);
                viewer.terminals.focus("obj_term".into());
                let shown = |viewer: &Viewer| match viewer.terminals.card("obj_term").unwrap().phase {
                    CardPhase::Live { picture, .. } | CardPhase::Cached(picture) => Arc::clone(picture),
                    _ => panic!("nothing to show"),
                };
                let picture = shown(viewer);

                viewer.camera.pan([9000., 0.]);
                viewer.sync_terminals(view, window, cx);
                assert_eq!(viewer.terminals.typing(), None);
                assert!(!stopped.is_closed() && !viewer.terminals.attached["obj_term"].session.preview());
                viewer.camera.pan([-9000., 0.]);
                viewer.sync_terminals(view, window, cx);
                assert!(viewer.terminals.attached["obj_term"].session.preview());
                assert!(Arc::ptr_eq(&shown(viewer), &picture));

                viewer.camera.pan([9000., 0.]);
                viewer.sync_terminals(view, window, cx);
                viewer.terminals.attached.get_mut("obj_term").unwrap().left = Instant::now().checked_sub(LINGER);
                viewer.sync_terminals(view, window, cx);
                assert!(stopped.is_closed() && viewer.terminals.attached.is_empty());
                assert!(Arc::ptr_eq(&shown(viewer), &picture));

                // Also after a visit to another board.
                let screens = viewer.terminals.park(&viewer.browsers);
                assert!(viewer.terminals.card("obj_term").is_none());
                viewer.terminals.arrive(screens);
                assert!(Arc::ptr_eq(&shown(viewer), &picture));
            }).unwrap();
        });
    }

    /// The shell's history, vim and agents use these, also when a tile waits for the user.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_typing_terminal_gets_every_ctrl_letter_and_shift_reaches_the_app() {
        use super::super::tests::{press_viewer_key, with_keyboard_board};
        use gpui::EntityInputHandler as _;

        let mut objects = two_terminals();
        objects[1]["props"] = serde_json::json!({"lifecycle": {"state": "blocked"}});
        with_keyboard_board(objects, |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let scene = viewer.scene.take().unwrap();
                viewer.live = Some(easl_desktop::Follower::new(Link::Socket("/fixture/keys.sock".into())));
                viewer.availability = viewer.install_board_sample(scene, window, cx);
                viewer.sync_attention_tabs(window, cx);
                let (writes, _stop) = record_terminal(viewer, "obj_term");
                let (quiet, _quiet_stop) = record_terminal(viewer, "obj_quiet");
                viewer.selection.select("obj_term");
                viewer.terminals.focus("obj_term".into());

                const CHORDS: [&str; 34] = [
                    "ctrl-a", "ctrl-b", "ctrl-c", "ctrl-d", "ctrl-e", "ctrl-f", "ctrl-g", "ctrl-h", "ctrl-i",
                    "ctrl-j", "ctrl-k", "ctrl-l", "ctrl-m", "ctrl-n", "ctrl-o", "ctrl-p", "ctrl-q", "ctrl-r",
                    "ctrl-s", "ctrl-t", "ctrl-u", "ctrl-v", "ctrl-w", "ctrl-x", "ctrl-y", "ctrl-z",
                    "ctrl-space", "ctrl-[", "ctrl-\\", "ctrl-]", "ctrl-^", "ctrl-_", "ctrl-/", "ctrl-,",
                ];
                for chord in CHORDS {
                    press_viewer_key(viewer, window, cx, chord);
                    assert!(writes.try_recv().is_some(), "{chord} did not reach the program");
                    assert_eq!(viewer.terminals.typing(), Some("obj_term"), "{chord}");
                }

                press_viewer_key(viewer, window, cx, "ctrl-shift-j");
                assert_eq!(viewer.selection.single(), Some("obj_quiet"));
                // A window with the keyboard does this by itself.
                viewer.terminals.focus("obj_quiet".into());
                press_viewer_key(viewer, window, cx, "ctrl-[");
                assert!(quiet.try_recv().is_some(), "Back took Escape from the program");
                assert_eq!(viewer.selection.single(), Some("obj_quiet"));
                press_viewer_key(viewer, window, cx, "ctrl-{");
                assert_eq!(viewer.selection.single(), Some("obj_term"));

                viewer.terminals.focus("obj_term".into());
                press_viewer_key(viewer, window, cx, "ctrl-shift-i");
                assert!(viewer.composer.focused());
                press_viewer_key(viewer, window, cx, "escape");
                assert_eq!(viewer.terminals.typing(), Some("obj_term"));

                press_viewer_key(viewer, window, cx, "ctrl-shift-p");
                for _ in 0..2 {
                    viewer.replace_text_in_range(None, "quiet", window, cx);
                    let find = viewer.find.as_ref().expect("Go to is open");
                    assert!(find.is_go_to());
                    let caret = viewer.selected_text_range(false, window, cx).unwrap().range;
                    assert_eq!(caret, 5..5, "the chord again selects the query");
                    press_viewer_key(viewer, window, cx, "ctrl-shift-p");
                }
                assert!(writes.try_recv().is_none(), "the app's chords also typed");

                press_viewer_key(viewer, window, cx, "escape");
                viewer.leave_tile(window, cx);
                viewer.selection.clear();
                assert_eq!(viewer.terminals.typing(), None);
                press_viewer_key(viewer, window, cx, "ctrl-shift-i");
                assert!(viewer.composer.focused(), "the same chord does nothing on the board");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_dead_key_types_only_what_it_composes() {
        use super::super::tests::with_keyboard_board;

        with_keyboard_board(two_terminals(), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.selection.select("obj_term");
                let (writes, _stop) = record_terminal(viewer, "obj_term");
                viewer.terminals.focus("obj_term".into());
                let mut press = |viewer: &mut Viewer, key: &str, text: Option<&str>| {
                    viewer.key_down(&KeyDownEvent {
                        native_key_code: None,
                        keystroke: gpui::Keystroke {
                            key: key.into(), key_char: text.map(str::to_owned), modifiers: Modifiers::default(),
                        },
                        is_held: false,
                        prefer_character_input: false,
                    }, window, cx);
                    writes.try_recv()
                };
                viewer.terminals.preedit = Some("´".into());
                assert_eq!(press(viewer, "'", None), None, "a key that composes types nothing yet");
                assert_eq!(press(viewer, "eacute", Some("é")).as_deref(), Some("é".as_bytes()));
                assert_eq!(viewer.terminals.preedit, None);
                viewer.terminals.preedit = Some("ni".into());
                viewer.terminal_composed("", cx);
                assert!(viewer.terminals.preedit.is_none() && writes.try_recv().is_none(), "nothing was chosen");
                viewer.terminal_composed("你好", cx);
                assert_eq!(writes.try_recv().unwrap(), "你好".as_bytes());
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_hears_when_its_tile_gets_and_loses_the_keys_with_the_window() {
        use super::super::tests::with_keyboard_board;

        with_keyboard_board(two_terminals(), |cx, handle| {
            handle.update(cx, |viewer, _, _| {
                let (writes, _stop) = record_terminal_with_modes(viewer, "obj_term", b"\x1b[?1004h");
                let (quiet, _quiet_stop) = record_terminal(viewer, "obj_quiet");
                let terms = &mut viewer.terminals;
                let told = |terms: &mut Terminals, active| {
                    terms.tell_focus(active);
                    writes.try_recv()
                };
                assert_eq!(told(terms, true).as_deref(), Some(&b"\x1b[O"[..]));
                assert_eq!(told(terms, true), None);
                terms.focus("obj_term".into());
                assert_eq!(told(terms, true).as_deref(), Some(&b"\x1b[I"[..]));
                assert!(terms.leave_window());
                assert_eq!(told(terms, false).as_deref(), Some(&b"\x1b[O"[..]));
                assert!(terms.return_to_window(Some("obj_term")));
                assert_eq!(told(terms, true).as_deref(), Some(&b"\x1b[I"[..]));
                terms.leave_window();
                terms.leave_window();
                assert!(!terms.return_to_window(None), "it is no longer selected");
                assert!(!terms.return_to_window(Some("obj_term")), "and does not come back later");
                assert!(quiet.try_recv().is_none(), "it did not ask");
            }).unwrap();
        });
    }

    /// `wl-paste` takes the keyboard to read the clipboard where nothing else lets it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_paste_lands_though_the_window_lost_the_keys_while_it_was_read() {
        use super::super::tests::with_keyboard_board;

        with_keyboard_board(two_terminals(), |cx, handle| {
            handle.update(cx, |viewer, _, cx| {
                viewer.selection.select("obj_term");
                let (writes, _stop) = record_terminal(viewer, "obj_term");
                viewer.terminals.focus("obj_term".into());
                let (_, session) = viewer.terminals.typing.clone().unwrap();
                let mut paste = |viewer: &mut Viewer, text| {
                    viewer.paste_terminal_text(session, text, cx);
                    writes.try_recv()
                };
                viewer.terminals.leave_window();
                assert_eq!(paste(viewer, "away").as_deref(), Some(&b"away"[..]));
                assert!(viewer.terminals.return_to_window(Some("obj_term")));
                assert_eq!(paste(viewer, "back").as_deref(), Some(&b"back"[..]));
                viewer.terminals.leave_window();
                viewer.terminals.blur();
                assert_eq!(paste(viewer, "left"), None);
            }).unwrap();
        });
    }

    #[test]
    fn a_link_that_a_program_gives_goes_before_one_in_the_text() {
        let screen = terminal::screen_after(
            2, 60, "\x1b]8;;https://e.com/real\x07https://e.com/shown\x1b]8;;\x07 https://e.com/plain here",
        );
        assert_eq!(terminal_link(&screen, (0, 3)).as_deref(), Some("https://e.com/real"));
        assert_eq!(terminal_link(&screen, (0, 25)).as_deref(), Some("https://e.com/plain"));
        assert_eq!(terminal_link(&screen, (0, 43)), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_shell_gets_the_keys_of_tiles_and_the_board_the_same_with_shift() {
        use super::super::tests::{press_viewer_key, with_keyboard_board};
        use serde_json::json;

        with_keyboard_board(json!([
            {"id": "obj_term", "type": "terminal", "rev": 1, "z": 0,
             "frame": {"x": 0, "y": 0, "w": 320, "h": 180}, "props": {}},
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let (writes, _stop) = record_terminal(viewer, "obj_term");
                viewer.selection.select("obj_term");
                viewer.terminals.focus("obj_term".into());
                for (key, code) in [("ctrl-w", 0x17), ("ctrl-t", 0x14), ("ctrl-n", 0x0e), ("ctrl-o", 0x0f)] {
                    press_viewer_key(viewer, window, cx, key);
                    assert_eq!(writes.try_recv().as_deref(), Some(&[code][..]), "{key}");
                }
                assert!(viewer.confirmation.is_none() && viewer.edits.texts.open.is_none() && !viewer.edits.busy());

                press_viewer_key(viewer, window, cx, "ctrl-shift-w");
                assert!(viewer.confirmation.is_some());
                press_viewer_key(viewer, window, cx, "escape");
                assert_eq!(viewer.terminals.typing(), Some("obj_term"));
                press_viewer_key(viewer, window, cx, "ctrl-shift-n");
                assert!(viewer.edits.texts.open.is_some());
                assert_eq!(writes.try_recv(), None);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn what_is_typed_before_a_new_terminal_is_up_reaches_it() {
        use super::super::tests::{keyboard_scene, press_viewer_key, with_keyboard_board};
        use easl_desktop::{EditOutcome, Follower, Link};
        use serde_json::json;

        with_keyboard_board(json!([]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let mut follower = Follower::new(Link::Socket("/fixture/host.sock".into()));
                let (_updates, host, _answers, _worker) = follower.connect(viewer.target.clone());
                viewer.host = Some(host);
                press_viewer_key(viewer, window, cx, "ctrl-t");
                for key in ["l", "s", "enter"] {
                    press_viewer_key(viewer, window, cx, key);
                }
                viewer.edits.finish(Ok(EditOutcome::Created("obj_new".into())));
                let scene = keyboard_scene("brd_keyboard", Some("open_keyboard"), json!([
                    {"id": "obj_new", "type": "terminal", "rev": 1, "z": 0,
                     "frame": {"x": 0, "y": 0, "w": 320, "h": 180}, "props": {}},
                ]));
                viewer.install(scene, viewer.viewport(window));
                viewer.terminal_opened("obj_new", window);
                assert_eq!(viewer.terminals.typing(), Some("obj_new"));
                press_viewer_key(viewer, window, cx, "x");
                let (writes, _stop) = record_terminal(viewer, "obj_new");
                viewer.type_early(cx);
                press_viewer_key(viewer, window, cx, "y");
                let typed: Vec<u8> = std::iter::from_fn(|| writes.try_recv()).flatten().collect();
                assert_eq!(typed, b"ls\rxy");
            }).unwrap();
        });
    }

    /// As after a switch to its board's tab, until the terminal is attached again.
    #[cfg(target_os = "linux")]
    #[test]
    fn what_is_typed_after_a_click_on_a_terminal_that_is_still_attached_reaches_it() {
        use super::super::tests::{press_viewer_key, with_keyboard_board};
        use serde_json::json;

        with_keyboard_board(json!([
            {"id": "obj_term", "type": "terminal", "rev": 1, "z": 0,
             "frame": {"x": 0, "y": 0, "w": 320, "h": 180}, "props": {}},
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.terminals.set_link(&Link::Socket("/fixture/host.sock".into()), cx);
                let body = viewer.camera.screen_frame(Frame { x: 100., y: 100., w: 0., h: 0. });
                let press = MouseDownEvent {
                    button: MouseButton::Left, position: gpui::point(pixels(body.x), pixels(body.y)),
                    modifiers: Modifiers::default(), click_count: 1, first_mouse: false,
                };
                assert!(viewer.terminal_press(&press, cx));
                assert_eq!(viewer.selection.single(), Some("obj_term"));
                press_viewer_key(viewer, window, cx, "l");
                press_viewer_key(viewer, window, cx, "up");
                let session = viewer.terminals.typing.as_ref().unwrap().1;
                viewer.paste_terminal_text(session, "pasted", cx);
                // The program asked for its own arrow keys before it was left.
                let (writes, _stop) = record_terminal_with_modes(viewer, "obj_term", b"\x1b[?1h");
                viewer.type_early(cx);
                press_viewer_key(viewer, window, cx, "s");
                let typed: Vec<u8> = std::iter::from_fn(|| writes.try_recv()).flatten().collect();
                assert_eq!(typed, b"l\x1bOApasteds");

                // One that cannot be attached takes no keys, and hands back those it had.
                viewer.terminals.blur();
                viewer.terminals.attached.clear();
                assert!(viewer.terminal_press(&press, cx));
                viewer.terminals.failed.insert("obj_term".into(), Failure { reason: "gone".into(), retry: Retry::Manual });
                viewer.type_early(cx);
                assert_eq!(viewer.terminals.typing(), None);
                assert!(!viewer.terminal_press(&press, cx));
                assert_eq!(viewer.terminals.typing(), None);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn new_note_from_the_file_menu_releases_a_typing_terminal() {
        use super::super::{app_menu::Invoke, browser_tiles::tests::with_page, shortcuts_config::Action};
        use easl_desktop::Scene;
        use serde_json::json;

        with_page(|cx, handle, _| {
            handle.update(cx, |viewer, window, cx| {
                viewer.browsers.blur();
                viewer.scene = Some(Scene::from_snapshot(serde_json::from_str(&json!({
                    "board": "brd_page", "root": "/board", "revision": 1, "opening": "o1",
                    "objects": [{"id": "obj_term", "type": "terminal", "rev": 1, "z": 0,
                        "frame": {"x": 0, "y": 0, "w": 300, "h": 200}, "props": {}}]
                }).to_string()).unwrap()));
                viewer.selection.select("obj_term");
                viewer.terminals.focus("obj_term".into());
                assert_eq!(viewer.terminals.typing(), Some("obj_term"));

                viewer.menu_invoke(&Invoke(Action::NewNote), window, cx);
                assert!(viewer.edits.texts.open.is_some());
                assert_eq!(viewer.terminals.typing(), None);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn all_motion_hover_reports_only_inside_the_selected_typing_terminal() {
        use super::super::browser_tiles::tests::with_page;
        use easl_desktop::Scene;
        use serde_json::json;

        with_page(|cx, handle, _| {
            handle.update(cx, |viewer, window, cx| {
                viewer.browsers.blur();
                viewer.sync_terminals(viewer.viewport(window), window, cx);
                viewer.scene = Some(Scene::from_snapshot(serde_json::from_str(&json!({
                    "board": "brd_page", "root": "/board", "revision": 1, "opening": "o1",
                    "objects": [
                        {"id": "obj_term", "type": "terminal", "rev": 1, "z": 0,
                            "frame": {"x": 0, "y": 0, "w": 160, "h": 120}, "props": {}},
                        {"id": "obj_other", "type": "terminal", "rev": 1, "z": 1,
                            "frame": {"x": 180, "y": 0, "w": 160, "h": 120}, "props": {}}
                    ]
                }).to_string()).unwrap()));
                let (active, _active_stop) = record_terminal_with_modes(viewer, "obj_term", b"\x1b[?1003h\x1b[?1006h");
                let (other, _other_stop) = record_terminal_with_modes(viewer, "obj_other", b"\x1b[?1003h\x1b[?1006h");
                let motion = |x, y| MouseMoveEvent {
                    position: point(px(x), px(y)),
                    modifiers: Modifiers::default(),
                    pressed_button: None,
                };
                let inside = motion(18., TILE_HEADER as f32 + 10.);

                viewer.selection.select("obj_term");
                viewer.move_drag(&inside, window, cx);
                assert!(active.try_recv().is_none());

                viewer.terminals.focus("obj_term".into());
                viewer.move_drag(&inside, window, cx);
                assert_eq!(active.try_recv().unwrap(), b"\x1b[<35;2;1M");
                viewer.move_drag(&motion(19., TILE_HEADER as f32 + 11.), window, cx);
                assert!(active.try_recv().is_none());
                viewer.move_drag(&motion(26., TILE_HEADER as f32 + 10.), window, cx);
                assert_eq!(active.try_recv().unwrap(), b"\x1b[<35;3;1M");
                viewer.move_drag(&motion(198., TILE_HEADER as f32 + 10.), window, cx);
                viewer.move_drag(&motion(18., 8.), window, cx);
                assert!(other.try_recv().is_none());
                assert!(active.try_recv().is_none());

                viewer.space_down = true;
                viewer.move_drag(&inside, window, cx);
                assert!(active.try_recv().is_none());
                viewer.space_down = false;

                let (button_motion, _stop) = record_terminal_with_modes(viewer, "obj_term", b"\x1b[?1002h\x1b[?1006h");
                viewer.move_drag(&inside, window, cx);
                assert!(button_motion.try_recv().is_none());
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn go_to_discards_scroll_momentum_without_blocking_new_scroll() {
        use super::super::tests::{press_viewer_key, with_keyboard_board};
        use gpui::{AnyWindowHandle, PlatformInput};
        use serde_json::json;
        use TouchPhase::*;

        with_keyboard_board(json!([
            {"id": "obj_origin", "type": "terminal", "rev": 1, "z": 0,
             "frame": {"x": 0, "y": 0, "w": 320, "h": 180}, "props": {"title": "Origin"}},
            {"id": "obj_destination", "type": "terminal", "rev": 1, "z": 1,
             "frame": {"x": 4000, "y": 0, "w": 320, "h": 180}, "props": {"title": "Destination"}},
        ]), |cx, handle| {
            let (at, (origin, _origin_stop), (destination, _destination_stop)) = handle.update(cx, |viewer, window, _| {
                let modes = b"\x1b[?1000h\x1b[?1006h";
                let origin = record_terminal_with_modes(viewer, "obj_origin", modes);
                let destination = record_terminal_with_modes(viewer, "obj_destination", modes);
                let frame = viewer.scene.as_ref().unwrap().object("obj_origin").unwrap().frame;
                let viewport = viewer.viewport(window);
                viewer.camera.center_on(frame, viewport);
                viewer.selection.select("obj_origin");
                viewer.terminals.focus("obj_origin".into());
                let at = super::super::center(viewport);
                assert_eq!(viewer.terminal_at(at, false).map(|(id, _)| id), Some("obj_origin"));
                (at, origin, destination)
            }).unwrap();
            let window: AnyWindowHandle = handle.into();
            let scroll = |cx: &mut gpui::App, touch_phase, delta| {
                window.update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    window.dispatch_event(PlatformInput::Scroll(ScrollEvent {
                        position: point(pixels(at[0]), pixels(at[1])),
                        source: ScrollSource::Pointer, touch_phase, delta, ..Default::default()
                    }), cx);
                }).unwrap();
            };
            let momentum = |cx: &mut gpui::App, delta| {
                handle.update(cx, |viewer, window, cx| {
                    let event = ScrollEvent {
                        position: point(pixels(at[0]), pixels(at[1])),
                        source: ScrollSource::Pointer, touch_phase: Moved, delta, ..Default::default()
                    };
                    assert!(viewer.route_scroll(&event, Some(Moved), false, viewer.viewport(window), cx),
                        "old momentum was allowed to pan the canvas");
                }).unwrap();
            };
            let vertical = ScrollDelta::Pixels(point(px(0.), px(Cells::GUESS.height())));
            scroll(cx, Started, vertical);
            scroll(cx, Ended, ScrollDelta::Pixels(point(px(0.), px(0.))));
            assert!(origin.try_recv().unwrap().starts_with(b"\x1b[<64;"));
            let landing = handle.update(cx, |viewer, window, cx| {
                assert!(viewer.open_go_to(window, cx));
                assert!(viewer.find_text(None, "Destination"));
                press_viewer_key(viewer, window, cx, "enter");
                assert_eq!(viewer.selection.single(), Some("obj_destination"));
                assert_eq!(viewer.terminal_at(at, false).map(|(id, _)| id), Some("obj_destination"));
                viewer.camera.offset
            }).unwrap();

            momentum(cx, vertical);
            assert!(destination.try_recv().is_none(), "old momentum scrolled the destination");
            scroll(cx, Moved, ScrollDelta::Lines(point(0., 3. / NOTCH_LINES)));
            let wheel = destination.try_recv().expect("the mouse wheel did not scroll the destination");
            scroll(cx, Moved, vertical);
            let pixel = destination.try_recv().expect("unphased pixel input did not scroll the destination");
            momentum(cx, vertical);
            momentum(cx, ScrollDelta::Pixels(point(px(Cells::GUESS.height()), px(0.))));
            assert!(destination.try_recv().is_none(), "old momentum survived fresh unphased input");
            assert!(origin.try_recv().is_none(), "old momentum reached the origin");
            handle.update(cx, |viewer, _, _| assert_eq!(viewer.camera.offset, landing)).unwrap();

            scroll(cx, Started, vertical);
            let fresh = destination.try_recv().expect("the new gesture did not scroll the destination");
            assert!(fresh.starts_with(b"\x1b[<64;"));
            assert_eq!(pixel, fresh);
            assert_eq!(wheel, fresh.repeat(3));
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_terminal_keeps_its_scroll_over_the_tile_bar() {
        use super::super::tests::{dispatch, draw, tile_bar_middle, with_keyboard_board, with_tile_bar};
        use gpui::PlatformInput;
        use serde_json::json;
        use TouchPhase::*;

        if !with_tile_bar("viewer::terminal_view::tests::a_terminal_keeps_its_scroll_over_the_tile_bar") { return }
        with_keyboard_board(json!([
            {"id": "obj_near", "type": "terminal", "rev": 1, "z": 0,
             "frame": {"x": 0, "y": 0, "w": 320, "h": 180}, "props": {}},
            {"id": "obj_far", "type": "note", "rev": 1, "z": 1,
             "frame": {"x": 4000, "y": 0, "w": 320, "h": 180}, "props": {}},
        ]), |cx, handle| {
            let (tile, bar, (typed, _stop)) = handle.update(cx, |viewer, window, _| {
                let typed = record_terminal_with_modes(viewer, "obj_near", b"\x1b[?1000h\x1b[?1006h");
                let viewport = viewer.viewport(window);
                viewer.camera.center_on(Frame { x: 0., y: 0., w: 320., h: 180. }, viewport);
                viewer.selection.select("obj_near");
                viewer.terminals.focus("obj_near".into());
                let [x, y] = super::super::center(viewport);
                (point(pixels(x), pixels(y)), tile_bar_middle(viewer, window), typed)
            }).unwrap();
            let scroll = |cx: &mut gpui::App, position, source, touch_phase, delta| {
                dispatch(cx, handle, PlatformInput::Scroll(ScrollEvent { position, source, touch_phase, delta, ..Default::default() }));
                let report = typed.try_recv().unwrap_or_else(|| panic!("no mouse report at {position:?} {touch_phase:?}"));
                assert!(report.starts_with(b"\x1b[<65;"));
                handle.update(cx, |viewer, _, _| assert_eq!(viewer.selection.single(), Some("obj_near"))).unwrap();
                report
            };
            draw(cx, handle);
            let line = ScrollDelta::Pixels(point(px(0.), px(-2. * Cells::GUESS.height())));
            let at_origin = scroll(cx, tile, ScrollSource::Touch, Started, line);
            for phase in [Moved, Ended] {
                scroll(cx, bar, ScrollSource::Touch, phase, line);
            }
            let notch = ScrollDelta::Lines(point(0., -3. / NOTCH_LINES));
            for at in [tile, bar] {
                scroll(cx, at, ScrollSource::Pointer, Moved, notch);
            }

            dispatch(cx, handle, PlatformInput::Scroll(ScrollEvent {
                position: tile, source: ScrollSource::Touch, touch_phase: Started,
                delta: ScrollDelta::Pixels(point(px(0.), px(0.))), ..Default::default()
            }));
            assert!(typed.try_recv().is_none(), "a zero-delta start sent a mouse report");
            assert_eq!(scroll(cx, bar, ScrollSource::Touch, Moved, line), at_origin);
        });
    }

    #[test]
    fn phaseless_scroll_ends_at_a_250ms_gap_not_at_a_tile_boundary() {
        let browsers = Browsers::default();
        let device = (ScrollSource::Pointer, false);
        let start = Instant::now();
        let mut gesture = None;
        assert!(ScrollGesture::observe(&mut gesture, device, None, Point::default(), start, &browsers));
        gesture.as_mut().unwrap().route = Some(ScrollRoute::Terminal {
            id: "obj_original".into(), row: 2, col: 3, mode: terminal::ScrollMode::History,
            modifiers: Modifiers::default(), remainder: 0., height: 17.,
        });
        let outside = start + Duration::from_millis(249);
        assert!(!ScrollGesture::observe(&mut gesture, device, None, Point::default(), outside, &browsers));
        assert!(matches!(gesture.as_ref().unwrap().route, Some(ScrollRoute::Terminal { ref id, .. }) if id == "obj_original"));
        assert!(ScrollGesture::observe(&mut gesture, device, None, Point::default(), outside + SCROLL_GAP, &browsers));
        assert!(gesture.unwrap().route.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn phaseless_board_scroll_keeps_the_first_axis_until_the_250ms_gap() {
        use super::super::tests::with_keyboard_board;

        with_keyboard_board(serde_json::json!([]), |cx, handle| {
            handle.update(cx, |viewer, _, cx| {
                viewer.diagonal_scroll = Some(false);
                for pixels in [false, true] {
                    viewer.terminals.scroll = None;
                    viewer.camera.offset = [0., 0.];
                    let device = (ScrollSource::Pointer, pixels);
                    let start = Instant::now();
                    for (ms, delta, offset) in [
                        (0, [20., 7.], [20., 0.]),
                        (249, [7., 20.], [27., 0.]),
                        (499, [7., 20.], [27., 20.]),
                    ] {
                        ScrollGesture::observe(&mut viewer.terminals.scroll, device, None, Point::default(),
                            start + Duration::from_millis(ms), &viewer.browsers);
                        viewer.pan_board_scroll(delta, cx);
                        assert_eq!(viewer.camera.offset, offset);
                    }
                }
            }).unwrap();
        });
    }

    #[test]
    fn phased_scroll_keeps_its_owner_after_lift_and_through_momentum() {
        let browsers = Browsers::default();
        let device = (ScrollSource::Pointer, true);
        let start = Instant::now();
        let mut gesture = None;
        assert!(ScrollGesture::observe(&mut gesture, device, Some(TouchPhase::Started), Point::default(), start, &browsers));
        assert!(gesture.as_ref().unwrap().route.is_none());
        let input = start + SCROLL_GAP * 2;
        assert!(!ScrollGesture::observe(&mut gesture, device, Some(TouchPhase::Moved), Point::default(), input, &browsers));
        gesture.as_mut().unwrap().route = Some(ScrollRoute::Note { id: "obj_note".into(), rev: 1 });
        for (i, phase) in [TouchPhase::Moved, TouchPhase::Ended, TouchPhase::Moved, TouchPhase::Moved]
            .into_iter().enumerate()
        {
            assert!(!ScrollGesture::observe(
                &mut gesture, device, Some(phase), Point::default(), input + SCROLL_GAP * (i as u32 + 2), &browsers,
            ));
            assert!(matches!(gesture.as_ref().unwrap().route,
                Some(ScrollRoute::Note { ref id, .. }) if id == "obj_note"));
        }
        let restart = input + SCROLL_GAP * 8;
        assert!(ScrollGesture::observe(&mut gesture, device, Some(TouchPhase::Started), Point::default(), restart, &browsers));
        assert!(gesture.as_ref().unwrap().route.is_none());
    }

    #[test]
    fn browser_handoff_matches_the_active_stream_and_gesture_and_keeps_momentum() {
        use super::super::browser_tiles::Wheel;

        let browsers = Browsers::default();
        let device = (ScrollSource::Pointer, true);
        let now = Instant::now();
        let mut active = None;
        ScrollGesture::observe(&mut active, device, Some(TouchPhase::Started), Point::default(), now, &browsers);
        let original = active.as_mut().unwrap();
        original.route = Some(ScrollRoute::Browser(Wheel::new(5, [0.; 2], Some(13), false, true, true)));
        assert!(original.handoff(4, 13).is_none());
        assert!(original.handoff(5, 12).is_none());
        assert!(original.handoff(5, 13).is_some());
        for (i, phase) in [TouchPhase::Ended, TouchPhase::Moved, TouchPhase::Moved].into_iter().enumerate() {
            let now = now + SCROLL_GAP * (i as u32 + 1);
            assert!(!ScrollGesture::observe(&mut active, device, Some(phase), Point::default(), now, &browsers));
            let original = active.as_mut().unwrap();
            assert!(matches!(original.route, Some(ScrollRoute::BrowserHandoff { .. })));
            assert!(original.handoff(5, 13).is_none(), "duplicate reply reapplies the pan");
        }
        ScrollGesture::observe(
            &mut active, device, Some(TouchPhase::Started), Point::default(), now + SCROLL_GAP * 4, &browsers,
        );
        let next = active.as_mut().unwrap();
        next.route = Some(ScrollRoute::Browser(Wheel::new(5, [0.; 2], Some(14), false, true, true)));
        assert!(next.handoff(5, 13).is_none());
        assert!(next.handoff(5, 14).is_some());
    }

    #[test]
    fn terminal_failure_keeps_the_latest_reason_and_rearms_only_on_return_or_request() {
        let mut terms = Terminals::default();
        let id = "obj_failed";
        let other = "obj_other";
        let now = Instant::now();
        Terminals::fail(&mut terms.failed, id.into(), "SSH connection refused".into(), now);
        Terminals::fail(&mut terms.failed, other.into(), "zmx timed out".into(), now);
        assert_eq!(terms.card(id).unwrap().reason(), Some("SSH connection refused"));
        assert!(!terms.failed[id].retry.ready(now + RETRY_DELAY - Duration::from_millis(1)));
        assert!(terms.failed[id].retry.ready(now + RETRY_DELAY));
        terms.failed.get_mut(id).unwrap().retry = Retry::Spent;
        Terminals::fail(&mut terms.failed, id.into(), "SSH host key changed".into(), now + RETRY_DELAY);
        assert_eq!(terms.card(id).unwrap().reason(), Some("SSH host key changed"));
        let retry = &mut terms.failed.get_mut(id).unwrap().retry;
        retry.observe(true);
        assert!(!retry.ready(now + RETRY_DELAY * 20));
        retry.observe(false);
        assert!(!retry.ready(now + RETRY_DELAY * 20));
        retry.observe(true);
        assert!(retry.ready(now));
        *retry = Retry::Spent;
        assert!(terms.retry(id));
        assert!(terms.failed[id].retry.ready(now));
        assert!(!terms.failed[other].retry.ready(now));
        terms.reset(&Browsers::default());
        assert!(!terms.retry(id));
        assert!(terms.card(id).is_none());
    }

    #[test]
    fn a_new_mention_paste_can_retry_a_hidden_terminal_after_timeout() {
        let mut terms = Terminals::default();
        let id = "obj_hidden";
        let now = Instant::now();
        let deadline = now + Duration::from_secs(10);
        Terminals::fail(&mut terms.failed, id.into(), "Terminal input timed out".into(), now);
        terms.failed.get_mut(id).unwrap().retry.observe(false);
        let (permit, _receipt) = terminal::PastePermit::new();
        let pending = terminal::PendingPaste::new(terminal::BracketedPaste::new("retry"), deadline, permit);
        terms.mention_paste = Some(MentionPaste {
            id: id.into(), board: "brd_test".into(), epoch: 1, link: 1, deadline, pending,
        });

        terms.refuse_blocked_mention_retry(now);
        let board = Scene::from_snapshot(serde_json::from_str(&serde_json::json!({
            "board": "brd_test", "root": "/repo", "revision": 1,
            "objects": [{
                "id": id, "type": "terminal", "rev": 1, "z": 0,
                "frame": {"x": 10000, "y": 10000, "w": 320, "h": 180}, "props": {},
            }],
        }).to_string()).unwrap());
        let mut parser = vt100::Parser::new(3, 24, 0);
        parser.process(b"\x1b[?2004h");
        let (session, writes, _stopped) = terminal::record_input(Arc::new(VisibleScreen::new(parser.screen())));
        terms.attached.insert(id.into(), Attached::new(session, PtySize::default()));
        terms.drive_mention_paste(&board, None);
        assert_eq!(writes.try_recv().unwrap(), b"\x1b[200~retry\x1b[201~");
        assert!(!terms.failed.contains_key(id));
    }

    #[test]
    fn detached_mention_paste_cannot_bypass_manual_retry() {
        let mut terms = Terminals::default();
        let id = "obj_terminal";

        let now = Instant::now();
        let deadline = now + Duration::from_secs(10);
        Terminals::fail(&mut terms.failed, id.into(), AttachFailure::Permanent("Refused".into()), now);
        let request = || {
            let (permit, receipt) = terminal::PastePermit::new();
            let pending = terminal::PendingPaste::new(terminal::BracketedPaste::new("prompt"), deadline, permit);
            (MentionPaste { id: id.into(), board: "brd_test".into(), epoch: 1, link: 1, deadline, pending }, receipt)
        };

        let (paste, receipt) = request();
        terms.mention_paste = Some(paste);
        terms.failed.get_mut(id).unwrap().retry.observe(false);
        terms.refuse_blocked_mention_retry(now);
        assert!(terms.mention_paste.is_none());
        assert_eq!(smol::block_on(receipt.received()), Err(MENTION_PASTE_NOT_READY));

        assert!(terms.retry(id));
        terms.failed.get_mut(id).unwrap().retry.observe(false);
        let (paste, _receipt) = request();
        terms.mention_paste = Some(paste);
        terms.refuse_blocked_mention_retry(now);
        assert!(terms.mention_paste.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn worker_ownership_refusal_stays_manual_even_after_reentry() {
        let mut terms = Terminals::default();
        let id = "obj_terminal";
        let now = Instant::now();
        let session = crate::terminal_pty::tests::wrong_owner_session();
        Terminals::record_exit(&mut terms.failed, id.into(), &session, now);
        session.join();
        assert_eq!(terms.card(id).unwrap().reason(), Some("Terminal session belongs to another Easl board, instance, or tile"));
        assert!(terms.card(id).unwrap().reason().is_some());
        assert_eq!(terms.failed[id].retry, Retry::Manual);
        for visible in [true, false, true] {
            let retry = &mut terms.failed.get_mut(id).unwrap().retry;
            retry.observe(visible);
            assert!(!retry.ready(Instant::now() + RETRY_DELAY * 20));
        }
        assert!(terms.retry(id));
        assert!(terms.failed[id].retry.ready(Instant::now()));
    }

    #[cfg(unix)]
    #[test]
    fn ssh_exit_255_with_refusal_text_arms_timed_backoff() {
        let mut terms = Terminals::default();
        let id = "obj_terminal";
        let now = Instant::now();
        let session = crate::terminal_pty::tests::transport_failure_session();
        Terminals::record_exit(&mut terms.failed, id.into(), &session, now);
        session.join();
        assert_eq!(
            terms.card(id).unwrap().reason(),
            Some("nc: /tmp/EASL!OWNER.sock: No such file or directory")
        );
        assert_eq!(terms.failed[id].retry, Retry::Backoff(now + RETRY_DELAY));
        assert!(!terms.failed[id].retry.ready(now));
        assert!(terms.failed[id].retry.ready(now + RETRY_DELAY));
    }
}
