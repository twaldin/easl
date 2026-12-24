use super::{Availability, Browsers, CanvasHit, CardText, MONO, PREVIEW_HEIGHT, RestartButton, RestartConfirmation, TILE_HEADER, Viewer, center, graph_body, in_card, pixels, titled, xy};
use super::code_tiles::{CodeTiles, Layout as CodeLayout};
use super::note_tiles::{Layout as NoteLayout, Scroll as NoteScroll};
use crate::answering::{NOTE_BYTES, typed_key};
use crate::clipboard;
use crate::palette::{ACCENT, ERROR, INK, MUTED, SELECTED_TEXT, STALE, TILE};
use crate::terminal::{self, CellPoint, MENTION_PASTE_NOT_READY, MENTION_PASTE_TIMED_OUT, MouseAction, PasteHold, Status, TerminalSession, TextRange, Unit, VisibleScreen};
use crate::terminal_pty::{Attach, AttachFailure, TerminalHost};
use easl_desktop::{BoardObject, EditAction, Frame, Kind, Link, Scene};
use gpui::prelude::*;
use gpui::{
    Canvas, Context, Div, KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ScrollDelta, ScrollEvent, ScrollSource, ShapedLine, SharedString, Task, TextAlign,
    TextRun, TouchPhase, Window, WindowTextSystem, div, point, px, rgb, size,
};
use portable_pty::PtySize;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use vt100::{Color, MouseProtocolMode};

const MIN_ZOOM: f64 = 0.5;
const MAX_ATTACHED: usize = 12;
const FONT_SIZE: f32 = 13.;
const ROW: f32 = 17.;
const SIDE: f64 = 8.;
const TOP: f64 = 5.;
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const SCROLL_GAP: Duration = Duration::from_millis(250);
const RETRY_DELAY: Duration = Duration::from_secs(2);
pub(super) const RESTART_WIDTH: f32 = 57.;
const HEADER_INSET: f64 = 8.;

#[derive(Default)]
pub(super) struct Terminals {
    link: Option<LiveLink>,
    attached: HashMap<String, Attached>,
    failed: HashMap<String, Failure>,
    attach_wake: Option<(Instant, Task<()>)>,
    retiring: Vec<(String, TerminalSession)>,
    mention_paste: Option<MentionPaste>,
    typing: Option<(String, u64)>,
    // The high bit keeps terminal clipboard reads apart from the existing field sessions.
    serial: u64,
    reveal: Option<String>,
    scroll: Option<ScrollGesture>,
    discarded_scroll: Option<ScrollDevice>,
    pointer: Option<TerminalPointer>,
    restarting: HashMap<String, u64>,
    viewport: Option<Frame>,
    suspended: HashMap<String, Arc<Picture>>,
    cell: f32,
}

struct LiveLink {
    host: Option<TerminalHost>,
    wake: smol::channel::Sender<()>,
    _updates: Task<()>,
}

struct Attached {
    session: TerminalSession,
    size: PtySize,
    picture: Option<(Arc<VisibleScreen>, Arc<Picture>)>,
    selection: Option<TextRange>,
    /// The copy of an image on its way here, and what the user typed after it.
    held: Option<(u64, Vec<u8>)>,
}

impl Attached {
    fn write(&mut self, bytes: Vec<u8>) {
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

#[derive(Clone, Copy)]
struct TerminalGrid {
    origin: [f64; 2],
    cell: f64,
    dims: CellPoint,
}

impl TerminalGrid {
    fn new(frame: Frame, cell: f32, dims: CellPoint) -> Self {
        Self {
            origin: [frame.x + 1. + SIDE, frame.y + 1. + TILE_HEADER + TOP],
            cell: f64::from(cell),
            dims,
        }
    }

    fn coordinates(self, [x, y]: [f64; 2]) -> (f64, f64) {
        ((y - self.origin[1]) / f64::from(ROW), (x - self.origin[0]) / self.cell)
    }

    fn clamp(self, position: [f64; 2]) -> CellPoint {
        let (row, col) = self.coordinates(position);
        ((row as u16).min(self.dims.0 - 1), (col as u16).min(self.dims.1 - 1))
    }

    fn hit(self, position: [f64; 2]) -> Option<CellPoint> {
        let (row, col) = self.coordinates(position);
        (row >= 0. && col >= 0. && row < f64::from(self.dims.0) && col < f64::from(self.dims.1))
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
fn scroll_phase(event: &ScrollEvent) -> Option<TouchPhase> {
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

struct ScrollGesture {
    device: ScrollDevice,
    wheel_tick: Option<Instant>,
    started: bool,
    route: Option<ScrollRoute>,
    board_axis: Option<BoardAxis>,
}

impl ScrollGesture {
    fn observe(
        active: &mut Option<Self>,
        device: ScrollDevice,
        phase: Option<TouchPhase>,
        now: Instant,
        browsers: &Browsers,
    ) -> bool {
        let fresh = phase == Some(TouchPhase::Started)
            || active.as_ref().is_none_or(|gesture| {
                device != gesture.device
                    || gesture.wheel_tick.is_some() != phase.is_none()
                    || gesture.wheel_tick.is_some_and(|last| now.duration_since(last) >= SCROLL_GAP)
            });
        if fresh {
            Self::cancel(active, browsers);
            *active = Some(Self {
                device,
                wheel_tick: phase.is_none().then_some(now),
                started: phase == Some(TouchPhase::Started),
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

enum ScrollRoute {
    Canvas,
    Browser(super::browser_tiles::Wheel),
    BrowserHandoff { shift: bool },
    Code { id: String, rev: u64, layout: CodeLayout },
    Changes { id: String, rev: u64, layout: CodeLayout },
    Note { id: String, rev: u64 },
    Graph { id: String, rev: u64 },
    Terminal {
        id: String,
        row: u16,
        col: u16,
        mode: terminal::ScrollMode,
        modifiers: Modifiers,
        remainder: f32,
    },
}

impl Terminals {
    pub(super) fn set_link(&mut self, link: &Link, cx: &Context<Viewer>) {
        let host = TerminalHost::from_link(link);
        if let Some(link) = &mut self.link {
            link.host = host;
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
                next = Instant::now() + FRAME_INTERVAL;
                if viewer.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        self.link = Some(LiveLink {
            host: Some(host),
            wake,
            _updates: updates,
        });
    }

    fn stamp(&mut self) -> u64 {
        self.serial += 1;
        (1 << 63) | self.serial
    }

    pub(super) fn blur(&mut self) -> bool {
        self.cancel_pointer();
        if let Some((id, stamp)) = self.typing.take() {
            if let Some(entry) = self.attached.get_mut(&id) {
                entry.selection = None;
            }
            clipboard::abandon(stamp);
            true
        } else {
            false
        }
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
        let cell = if self.cell > 0. { self.cell } else { 8. };
        let size = size.or_else(|| pty_size(object.frame, cell)).unwrap_or(PtySize {
            rows: 24, cols: 80, pixel_width: (80. * cell) as u16, pixel_height: (24. * ROW) as u16,
        });
        let session = owned_attach(host, board, object).and_then(|owned| {
            TerminalSession::start_for_paste(owned, size, link.wake.clone()).map_err(Into::into)
        });
        match session {
            Ok(session) => {
                self.attached.insert(paste.id.clone(), Attached { session, size, picture: None, selection: None, held: None });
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

    pub(super) fn focus_ready(&mut self, id: &str, zoom: f64) {
        if zoom >= MIN_ZOOM
            && !self.restarting.contains_key(id)
            && self.attached.get(id).is_some_and(|entry| {
                entry.picture.is_some() && entry.session.snapshot().status == Status::Ready
            })
        {
            self.focus(id.to_owned());
        }
    }

    pub(super) fn focus(&mut self, id: String) {
        if self.typing() != Some(&id) {
            self.blur();
            self.typing = Some((id, self.stamp()));
        }
    }

    pub(super) fn cancel_scroll(&mut self, browsers: &Browsers) -> bool {
        self.discarded_scroll = None;
        ScrollGesture::cancel(&mut self.scroll, browsers)
    }

    pub(super) fn cancel_scroll_for_go_to(&mut self, browsers: &Browsers) {
        if let Some(gesture) = &self.scroll && gesture.wheel_tick.is_none() {
            self.discarded_scroll = Some(gesture.device);
        }
        ScrollGesture::cancel(&mut self.scroll, browsers);
    }

    pub(super) fn reset(&mut self, browsers: &Browsers) {
        self.suspended.clear();
        self.detach(browsers, false);
    }

    pub(super) fn suspend(&mut self, browsers: &Browsers) {
        self.detach(browsers, true);
    }

    fn detach(&mut self, browsers: &Browsers, remember: bool) {
        self.blur();
        self.refuse_mention_paste(MENTION_PASTE_NOT_READY);
        self.failed.clear();
        self.attach_wake = None;
        self.reveal = None;
        self.restarting.clear();
        self.cancel_scroll(browsers);
        for (id, attached) in self.attached.drain() {
            if remember && let Some((_, picture)) = attached.picture {
                self.suspended.insert(id.clone(), picture);
            }
            attached.session.stop();
            self.retiring.push((id, attached.session));
        }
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

    pub(super) fn reveal(&mut self, id: String) {
        self.reveal = Some(id);
    }

    pub(super) fn install(&mut self, board: &easl_desktop::Scene) {
        self.failed.retain(|id, _| board.terminal(id).is_some());
        self.suspended.retain(|id, _| board.terminal(id).is_some());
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
        let restarting = self.restarting.contains_key(id);
        let cached = || self.suspended.get(id).map_or(CardPhase::Connecting, CardPhase::Cached);
        let phase = if let Some(attached) = self.attached.get(id).filter(|entry| entry.session.preview()) {
            match attached.picture.as_ref() {
                Some((_, picture)) => CardPhase::Live {
                    picture, typing: self.typing() == Some(id), selection: attached.selection.as_ref(),
                },
                None => cached(),
            }
        } else if let Some(failure) = self.failed.get(id) {
            CardPhase::Unavailable(&failure.reason)
        } else if restarting || self.suspended.contains_key(id) {
            cached()
        } else {
            return None;
        };
        Some(Card { phase, restarting })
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
        if let Some(object) = terms.reveal.as_deref().and_then(|id| board.terminal(id)) {
            terms.reveal = None;
            let on_screen = self.camera.screen_frame(object.frame);
            if self.camera.zoom() < MIN_ZOOM {
                self.camera.zoom_to(1., center(viewport));
                self.camera.center_on(object.frame, viewport);
            } else if !viewport.contains(center(on_screen)) {
                self.camera.center_on(object.frame, viewport);
            }
        }
        let preview = self
            .drag
            .as_ref()
            .and_then(|drag| match drag {
                super::Drag::Object(gesture) => gesture.preview(),
                _ => None,
            })
            .or_else(|| self.edits.preview());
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
                Terminals::record_exit(&mut terms.failed, id, &entry.session, now);
            }
        }
        // Keep the typing tile and the selection ahead of other visible attaches.
        let mut candidates = [None; MAX_ATTACHED];
        let mut count = 0;
        let zoom = self.camera.zoom();
        if zoom >= MIN_ZOOM && terms.cell == 0. {
            let text = window.text_system();
            let font = text.resolve_font(&gpui::font(MONO));
            terms.cell = text
                .advance(font, px(FONT_SIZE), 'M')
                .map_or(8., |size| f32::from(size.width));
        }
        let cell = terms.cell;
        let visible = |object: &easl_desktop::BoardObject| {
            if zoom < MIN_ZOOM {
                return None;
            }
            let frame = object.drawable_frame()?;
            let frame = self
                .camera
                .screen_frame(preview.map_or(frame, |gesture| gesture.shown(object, frame)));
            viewport.intersects(frame).then_some(frame).and_then(|frame| pty_size(frame, cell))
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
        if zoom >= MIN_ZOOM {
            for object in board.drawn_terminals().rev() {
                if terms.failed.get(&object.id).is_some_and(|f| !f.retry.ready(now))
                    && !terms.attached.contains_key(&object.id)
                {
                    continue;
                }
                let Some(size) = visible(object) else {
                    continue;
                };
                let rank = if terms.typing() == Some(&object.id) {
                    0
                } else if self.selection.contains(&object.id) {
                    1
                } else if terms.mention_paste.as_ref().is_some_and(|paste| paste.id == object.id) {
                    2
                } else if terms.attached.contains_key(&object.id) {
                    3
                } else {
                    4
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
            if candidates[..count].iter().flatten().any(|(object, _, _)| object.id == *id) {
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
            terms.retiring.push((id, entry.session));
        }
        terms.drive_mention_paste(board, paste_size);
        if let Some(paste) = &terms.mention_paste {
            retry_at = Some(retry_at.map_or(paste.deadline, |earliest: Instant| earliest.min(paste.deadline)));
        }
        let Some(link) = &terms.link else { return };
        let Some(host) = &link.host else { return };
        // A stopping worker still counts against the limit until it has reaped its child.
        for (object, size, _) in candidates[..count].iter().flatten().copied() {
            if let Some(entry) = terms.attached.get_mut(&object.id) {
                if entry.size != size {
                    entry.session.resize(size);
                    entry.size = size;
                }
                entry.session.set_preview(true);
                let snapshot = entry.session.snapshot();
                if snapshot.status == Status::Ready {
                    terms.failed.remove(&object.id);
                    terms.suspended.remove(&object.id);
                    if !entry.picture.as_ref().is_some_and(|(screen, _)| Arc::ptr_eq(screen, &snapshot.screen)) {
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
                        let mut picture = Picture::new(&snapshot.screen, cell, snapshot.scrollback);
                        picture.shape(window.text_system());
                        entry.picture = Some((snapshot.screen, Arc::new(picture)));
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
                        terms.attached.insert(
                            object.id.clone(),
                            Attached {
                                session,
                                size,
                                picture: None,
                                selection: None,
                                held: None,
                            },
                        );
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
        if retry_at != terms.attach_wake.as_ref().map(|(at, _)| *at) {
            terms.attach_wake = retry_at.map(|at| {
                let timer = cx.background_executor().timer(at.saturating_duration_since(now));
                let task = cx.spawn(async move |viewer, cx| {
                    timer.await;
                    let _ = viewer.update(cx, |_, cx| cx.notify());
                });
                (at, task)
            });
        }
    }

    pub(super) fn create_terminal(&mut self, viewport: Frame) {
        if self.edits.busy() {
            return;
        }
        let Some(epoch) = self.edit_scene().map(|scene| scene.epoch) else {
            return;
        };
        let [x, y] = self.camera.world(center(viewport));
        let w = 660.;
        let h = 400.;
        let frame = Frame {
            x: x - w / 2.,
            y: y - h / 2.,
            w,
            h,
        };
        self.tool = super::Tool::Select;
        let edit = self
            .edits
            .author(epoch, EditAction::CreateTerminal { frame });
        self.send_edit(edit);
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

    fn terminal_at(&self, position: [f64; 2], scoped: bool) -> Option<(&str, Frame)> {
        let (object, frame) = self.terminal_object_at(position, scoped)?;
        let entry = self.terminals.attached.get(&object.id)?;
        (entry.picture.is_some()
            && position[1] >= frame.y + 1. + TILE_HEADER
            && in_card(frame, false, self.camera.zoom(), position))
        .then_some((&object.id, frame))
    }

    pub(super) fn terminal_press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let left = event.button == MouseButton::Left;
        let position = xy(event.position);
        let selectable = self.tool == super::Tool::Select && !self.space_down && !self.drawer;
        if selectable && left && !event.modifiers.modified()
            && let Some((object, frame)) = self.terminal_object_at(position, true)
            && titled(frame, self.camera.zoom())
            && position[0] >= frame.x + frame.w - 1. - HEADER_INSET
                - f64::from(f32::from(self.chrome_text().px(RESTART_WIDTH)))
            && position[0] <= frame.x + frame.w - 1. - HEADER_INSET
            && position[1] >= frame.y + 1. + 3.
            && position[1] <= frame.y + 1. + TILE_HEADER - 3.
        {
            self.restart_terminal(object.id.clone(), window, cx);
            return true;
        }

        let target = selectable.then(|| self.terminal_at(position, true)).flatten()
            .and_then(|(id, frame)| {
                if self.terminals.restarting.contains_key(id) { return None; }
                let (screen, picture) = self.terminals.attached[id].picture.as_ref()?;
                let mouse_mode = screen.mouse_mode != MouseProtocolMode::None;
                let resizing = left && !event.modifiers.shift && self.selection.single() == Some(id)
                    && self.terminals.typing().is_none() && self.edit_scene().is_some()
                    && !self.edits.busy() && super::Handle::at(frame, position).is_some();
                if resizing || (event.modifiers.shift && !mouse_mode) { return None; }
                let grid = TerminalGrid::new(frame, self.terminals.cell, screen.size());
                let hit = grid.hit(position);
                let reporting = mouse_mode && picture.scrollback == 0 && !event.modifiers.shift && hit.is_some()
                    && !matches!(event.button, MouseButton::Navigate(_));
                let modifiers = event.modifiers;
                let link = (left && (modifiers.control || modifiers.platform) && modifiers.number_of_modifiers() == 1)
                    .then(|| {
                        let anchor = hit?;
                        Some(PointerAction::Link { target: terminal_link(screen, anchor)?, anchor })
                    }).flatten();
                (left || reporting).then(|| (id.to_owned(), grid, hit, reporting, link))
            });
        let Some((id, grid, hit, reporting, link)) = target else {
            if left { self.terminals.blur(); }
            return false;
        };

        self.terminals.cancel_pointer();
        self.selection.select(&id);
        self.terminals.focus(id.clone());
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

    pub(super) fn terminal_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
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
            && let Some(at) = TerminalGrid::new(frame, self.terminals.cell, screen.size()).hit(position)
        {
            entry.session.mouse(MouseAction::Hover, at, event.modifiers);
        }
    }

    pub(super) fn terminal_release(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.terminals.pointer.as_ref().is_some_and(|pointer| pointer.button == event.button) {
            return false;
        }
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
                }
                PointerAction::Link { target, anchor } => {
                    if link_hit && pointer.grid.hit(position) == Some(*anchor)
                        && entry.picture.as_ref().and_then(|(screen, _)| screen.line_at(*anchor))
                            .is_some_and(|(line, byte)| super::content_links::link_at(&line, byte) == Some(target.as_str()))
                    {
                        let root = entry.session.snapshot().cwd.or_else(|| self.scene.as_ref()
                            .and_then(|scene| scene.object(&pointer.id)).and_then(BoardObject::terminal_cwd)
                            .map(Arc::from));
                        self.open_content_link(target, root.as_deref(), window, cx);
                    }
                }
            }
        }
        true
    }

    fn restart_terminal(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminals.restarting.contains_key(&id) || self.restart_confirmation.is_some() {
            return;
        }
        let Some(epoch) = self.edit_scene().map(|scene| scene.epoch) else { return };
        let Some(link) = self.live.as_ref().map(|live| live.link().clone()) else { return };
        let link_id = self.link;
        self.composer.refuse_mention_paste_to(&id);
        self.terminals.blur();
        let (respond, answer) = smol::channel::bounded(1);
        self.restart_confirmation = Some(RestartConfirmation {
            response: respond, focused: RestartButton::Cancel,
        });
        self.keyboard.focus(window, cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            if answer.recv().await.is_err() {
                return;
            }
            let Ok(Some(ticket)) = this.update(cx, |viewer, cx| {
                if viewer.link != link_id || viewer.terminals.restarting.contains_key(&id)
                    || !viewer.edit_scene().is_some_and(|scene| scene.epoch == epoch && scene.terminal(&id).is_some())
                {
                    return None;
                }
                let terms = &mut viewer.terminals;
                let ticket = terms.stamp();
                terms.restarting.insert(id.clone(), ticket);
                cx.notify();
                Some(ticket)
            }) else { return };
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
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((id, session)) = self.terminals.typing.as_ref() else {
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
            if !held && let Some(entry) = self.terminals.attached.get(id)
                && let Some(range) = &entry.selection
                && let Some((screen, _)) = &entry.picture
            {
                let text = range.copy(screen);
                if !text.is_empty() { clipboard::write(cx, text).detach(); }
            }
        } else if terminal_clipboard_key(&event.keystroke, "v") {
            if !held {
                let session = *session;
                let read = clipboard::text(cx, session, self.terminals.stamp());
                cx.spawn(async move |this, cx| {
                    let read = read.await;
                    if read.as_ref().is_none_or(|text| text.len() == 0) {
                        let image = this.update(cx, |viewer, cx| {
                            viewer.terminal_takes_paste(session).then(|| clipboard::image(cx))
                        });
                        if let Ok(Some(image)) = image && let Some(image) = image.await {
                            let _ = this.update(cx, |viewer, cx| {
                                if viewer.terminal_takes_paste(session)
                                    && let Some(id) = viewer.terminals.typing().map(str::to_owned)
                                {
                                    viewer.paste_images(id, vec![ImageInput::Bytes(image)], cx);
                                }
                            });
                        }
                        return;
                    }
                    let paste = read.filter(|paste| paste.len() <= NOTE_BYTES);
                    if let Some(paste) = paste {
                        let _ = this.update(cx, |viewer, cx| {
                            let terms = &mut viewer.terminals;
                            if let Some((id, stamp)) = &terms.typing
                                && *stamp == session
                                && viewer.selection.single() == Some(id.as_str())
                                && let Some(entry) = terms.attached.get_mut(id)
                            {
                                let snapshot = entry.session.snapshot();
                                if matches!(snapshot.status, Status::Ready) {
                                    entry.write(terminal::paste(
                                        &paste.into_text(),
                                        snapshot.screen.bracketed_paste,
                                    ));
                                    if entry.selection.take().is_some() { cx.notify(); }
                                }
                            }
                        });
                    }
                })
                .detach();
            }
        } else if let Some(entry) = self.terminals.attached.get_mut(id) {
            let snapshot = entry.session.snapshot();
            let mut key = typed_key(event);
            if let std::borrow::Cow::Owned(key) = &mut key {
                key.modifiers.alt = false;
            }
            if matches!(snapshot.status, Status::Ready)
                && let Some(bytes) = terminal::key(&key, snapshot.screen.application_cursor)
            {
                entry.write(bytes);
                if entry.selection.take().is_some() { cx.notify(); }
                self.acknowledge_selection(true, cx);
            }
        }
        true
    }

    fn terminal_takes_paste(&self, session: u64) -> bool {
        self.terminals.typing.as_ref().is_some_and(|(id, stamp)| {
            *stamp == session && self.selection.single() == Some(id.as_str())
        })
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
        self.terminals.focus(id.clone());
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
            cx.notify();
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
        let position = xy(event.position);
        let fresh = ScrollGesture::observe(&mut terms.scroll, device, phase, Instant::now(), &self.browsers);
        if fresh {
            self.zoom_scroll = 0.;
        }
        let dy = match event.delta {
            ScrollDelta::Lines(delta) => delta.y * 3.,
            ScrollDelta::Pixels(delta) => f32::from(delta.y) / ROW,
        };
        if let Some(route) = terms.scroll.as_mut().and_then(|g| g.route.as_mut()) {
            let (id, row, col, mode, modifiers, remainder) = match route {
                ScrollRoute::Canvas => return false,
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
                    if self.code.scroll(id, *rev, CodeTiles::scroll_delta(event.delta), *layout)
                        || self.code.retry_due(id, *rev)
                    {
                        cx.notify();
                    }
                    return true;
                }
                ScrollRoute::Changes { id, rev, layout } => {
                    if self.changes.scroll(id, *rev, CodeTiles::scroll_delta(event.delta), *layout)
                        || self.changes.retry_due(id, *rev)
                    {
                        cx.notify();
                    }
                    return true;
                }
                ScrollRoute::Note { id, rev } => {
                    if matches!(
                        self.notes.scroll(id, *rev, CodeTiles::scroll_delta(event.delta)),
                        NoteScroll::Moved { repaint: true }
                    ) || self.notes.retry_due(id, *rev)
                    {
                        cx.notify();
                    }
                    return true;
                }
                ScrollRoute::Graph { id, rev } => {
                    if self.graphs.scroll(id, *rev, CodeTiles::scroll_delta(event.delta)) == Some(true) {
                        cx.notify();
                    }
                    return true;
                }
                ScrollRoute::Terminal { id, row, col, mode, modifiers, remainder } =>
                    (id, row, col, mode, modifiers, remainder),
            };
            *remainder += dy;
            let lines = *remainder as i32;
            *remainder -= lines as f32;
            if lines != 0 && let Some(entry) = terms.attached.get(id) {
                let typing = terms.typing.as_ref().is_some_and(|(active, _)| active == id);
                entry.session.scroll(lines, [*row, *col], *modifiers, typing, Some(*mode));
            }
            return true;
        }
        if !viewport.contains(position) {
            return true;
        }
        let [dx, vertical] = xy(delta);
        let moving = dx != 0. || vertical != 0.;
        if (moving || event.touch_phase == Started)
            && !zooming && self.tool != super::Tool::Move && !self.space_down
            && let Some(target) = self.browser_at(position, false)
        {
            let started = self.terminals.scroll.as_ref().unwrap().started;
            let mut wheel = self.browsers.begin_wheel(target, event, started);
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
            let row = ((position[1] - (frame.y + 1. + TILE_HEADER + TOP)) / f64::from(ROW)) as u16;
            let col = ((position[0] - (frame.x + 1. + SIDE)) / f64::from(terms.cell)) as u16;
            let lines = if dy.abs() < 1. { dy.signum() as i32 } else { dy as i32 };
            if let Some(mode) = terms.attached[id].session.scroll(
                lines, [row, col], event.modifiers, terms.typing() == Some(id), None,
            ) {
                route = ScrollRoute::Terminal {
                    id: id.to_owned(),
                    row,
                    col,
                    mode,
                    modifiers: event.modifiers,
                    remainder: dy - lines as f32,
                };
            }
        } else if content_first
            && let Some(object) = self.scene.as_ref().and_then(|board| {
                let hit = CanvasHit::Select { shapes: false };
                Self::object_at(board, self.camera, hit, self.edits.preview(), position, None)
            })
        {
            // Where the viewer draws it, which a pending move commit has moved.
            let frame = self.edits.preview().map_or(object.frame, |moved| moved.shown(object, object.frame));
            let frame = self.camera.screen_frame(frame);
            let zoom = self.camera.zoom();
            let delta = CodeTiles::scroll_delta(event.delta);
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
                        cx.notify();
                    }
                    if moved {
                        route = ScrollRoute::Code { id: id.clone(), rev, layout };
                    } else {
                        // A truncation footer consumes this tick without starting a gesture.
                        return true;
                    }
                }
                Kind::Changes
                    if let Some(layout) = CodeLayout::new(object, frame, zoom)
                        && layout.rows.contains(position)
                        && self.changes.can_scroll(id, rev, delta, layout) =>
                {
                    let moved = self.changes.scroll(id, rev, delta, layout);
                    if moved || self.changes.retry_due(id, rev) {
                        cx.notify();
                    }
                    if moved {
                        route = ScrollRoute::Changes { id: id.clone(), rev, layout };
                    } else {
                        // The preview limit's footer consumes this tick without starting a gesture.
                        return true;
                    }
                }
                Kind::Note
                    if let Some(layout) = NoteLayout::new(frame, zoom)
                        && layout.rows.contains(position) =>
                {
                    match self.notes.scroll(id, rev, delta) {
                        NoteScroll::Moved { repaint } => {
                            if repaint || self.notes.retry_due(id, rev) {
                                cx.notify();
                            }
                            route = ScrollRoute::Note { id: id.clone(), rev };
                        }
                        NoteScroll::Cap => return true,
                        NoteScroll::Edge => {}
                    }
                }
                Kind::Diagram if titled(frame, zoom) && frame.h >= PREVIEW_HEIGHT => {
                    if let Some(repaint) = self.graphs.scroll_at(id, rev, delta, graph_body(frame), position) {
                        if repaint {
                            cx.notify();
                        }
                        route = ScrollRoute::Graph { id: id.clone(), rev };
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

fn terminal_link(screen: &VisibleScreen, hit: CellPoint) -> Option<String> {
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

fn pty_size(frame: Frame, cell: f32) -> Option<PtySize> {
    let width = (frame.w - 2. - 2. * SIDE).max(0.);
    let height = (frame.h - TILE_HEADER - 2. - 2. * TOP).max(0.);
    let cols = ((width / f64::from(cell)) as u16).min(240);
    let rows = ((height / f64::from(ROW)) as u16).min(100);
    (cols >= 12 && rows >= 3).then_some(PtySize {
        rows,
        cols,
        pixel_width: (f32::from(cols) * cell) as u16,
        pixel_height: (f32::from(rows) * ROW) as u16,
    })
}

pub(super) struct Card<'a> {
    phase: CardPhase<'a>,
    restarting: bool,
}

enum CardPhase<'a> {
    Cached(&'a Arc<Picture>),
    Connecting,
    Live { picture: &'a Arc<Picture>, typing: bool, selection: Option<&'a TextRange> },
    Unavailable(&'a str),
}

pub(super) fn header(object: &BoardObject, terminal: Option<&Card<'_>>, text: &CardText) -> Div {
    let status = object.terminal_lifecycle();
    let dot = match status {
        Some("working") => ACCENT,
        Some("blocked") => STALE,
        Some("done") => 0x62d173,
        Some("idle") => MUTED,
        _ if terminal.is_some_and(|card| card.reason().is_some()) => ERROR,
        _ => 0x666666,
    };
    let agent = match status {
        Some("working") => Some("Working"),
        Some("blocked") => Some("Blocked"),
        Some("done") => Some("Done"),
        Some("idle") => Some("Idle"),
        Some(_) => Some("Unknown"),
        None => None,
    };
    let restarting = terminal.is_some_and(|card| card.restarting);
    let mut restart = div().w(text.restart).h(pixels(TILE_HEADER - 6.)).flex_none()
        .flex().justify_center().items_center().rounded_sm()
        .text_size(text.detail).text_color(rgb(MUTED));
    restart.style().text.line_height = text.compact_line;
    div().flex().items_center().ml_auto().pl_2().gap_2().min_w_0()
        .child(div().size(px(6.)).flex_none().rounded_full().bg(rgb(dot)))
        .children(agent.map(|label| {
            div().truncate().max_w(text.terminal_agent).text_color(rgb(MUTED)).text_size(text.detail)
                .child(object.model().map_or_else(|| label.to_owned(), |model| format!("{label} · {model}")))
        }))
        .child(restart
            .when(!restarting, |button| button.cursor_pointer().hover(|style| style.bg(rgb(crate::palette::HIGHLIGHT))))
            .child(if restarting { "Restarting" } else { "Restart" }))
}

impl Card<'_> {
    pub(super) fn typing(&self) -> bool {
        matches!(self.phase, CardPhase::Live { typing: true, .. })
    }

    pub(super) fn label(&self) -> Option<SharedString> {
        match &self.phase {
            CardPhase::Connecting => (!self.restarting).then(|| "Connecting…".into()),
            CardPhase::Cached(_) => Some("Reconnecting…".into()),
            CardPhase::Unavailable(_) => Some("R: Retry".into()),
            CardPhase::Live { picture, typing, .. } if picture.scrollback != 0 => Some(
                format!("↑ {}{}", picture.scrollback, if *typing { " · Typing" } else { "" }).into(),
            ),
            CardPhase::Live { typing: true, .. } => Some("Typing · ×".into()),
            CardPhase::Live { .. } => None,
        }
    }

    pub(super) fn reason(&self) -> Option<&str> {
        match self.phase {
            CardPhase::Unavailable(reason) => Some(reason),
            _ => None,
        }
    }

    pub(super) fn content(&self) -> Option<Canvas<()>> {
        let (picture, typing, selection) = match &self.phase {
            CardPhase::Live { picture, typing, selection } => (Arc::clone(picture), *typing, selection.cloned()),
            CardPhase::Cached(picture) => (Arc::clone(picture), false, None),
            _ => return None,
        };
        Some(
            gpui::canvas(
                |_, _, _| (),
                move |bounds, (), window, cx| {
                    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                        picture.paint(
                            bounds.origin + point(pixels(SIDE), pixels(TOP)),
                            typing,
                            selection.as_ref(),
                            window,
                            cx,
                        );
                    });
                },
            )
            .absolute()
            .top(pixels(1. + TILE_HEADER))
            .left(px(1.))
            .right(px(1.))
            .bottom(px(1.)),
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Style {
    fg: u32,
    bg: u32,
    bold: bool,
    underline: bool,
    italic: bool,
}

impl Style {
    fn cell(cell: &vt100::Cell) -> Self {
        let fg = ansi(cell.fgcolor(), INK);
        let bg = ansi(cell.bgcolor(), TILE);
        let (fg, bg) = if cell.inverse() { (bg, fg) } else { (fg, bg) };
        Self {
            fg,
            bg,
            bold: cell.bold(),
            underline: cell.underline(),
            italic: cell.italic(),
        }
    }
}

struct Run {
    row: u16,
    col: u16,
    cols: u16,
    style: Style,
    text: SharedString,
}

#[derive(Debug, PartialEq, Eq)]
struct BgRun {
    row: u16,
    col: u16,
    cols: u16,
    bg: u32,
}

impl Run {
    fn background(&self) -> Option<BgRun> {
        (self.style.bg != TILE).then_some(BgRun {
            row: self.row,
            col: self.col,
            cols: self.cols,
            bg: self.style.bg,
        })
    }
}

struct ShapedRun {
    row: u16,
    col: u16,
    line: ShapedLine,
}

#[cfg(test)]
thread_local! {
    static SHAPE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) struct Picture {
    cell: f32,
    cols: u16,
    runs: Vec<Run>,
    backgrounds: Vec<BgRun>,
    shaped: Vec<ShapedRun>,
    cursor: Option<(u16, u16)>,
    scrollback: usize,
}

impl Picture {
    fn new(screen: &VisibleScreen, cell: f32, scrollback: usize) -> Self {
        let mut runs = Vec::new();
        let (rows, cols) = screen.size();
        for row in 0..rows {
            let mut col = 0;
            while col < cols {
                let Some(first) = screen.cell(row, col) else {
                    break;
                };
                let style = Style::cell(first);
                let contents = first.contents();
                let wide = first.is_wide();
                if first.is_wide_continuation()
                    || (contents.is_empty() && style.bg == TILE && !style.underline)
                {
                    col += 1;
                    continue;
                }
                let start = col;
                col += if wide { 2 } else { 1 };
                let mut text = if contents.is_empty() {
                    String::from(" ")
                } else {
                    contents.to_owned()
                };
                if !wide && contents.is_ascii() {
                    while col < cols {
                        let Some(next) = screen.cell(row, col) else {
                            break;
                        };
                        let chars = next.contents();
                        if next.is_wide()
                            || !chars.is_ascii()
                            || Style::cell(next) != style
                            || (chars.is_empty() && style.bg == TILE && !style.underline)
                        {
                            break;
                        }
                        text.push_str(if chars.is_empty() { " " } else { chars });
                        col += 1;
                    }
                }
                runs.push(Run {
                    row,
                    col: start,
                    cols: col - start,
                    style,
                    text: text.into(),
                });
            }
        }
        let cursor = screen.cursor;
        Self {
            cell,
            cols,
            runs,
            backgrounds: Vec::new(),
            shaped: Vec::new(),
            cursor,
            scrollback,
        }
    }

    fn shape(&mut self, text: &WindowTextSystem) {
        self.backgrounds = self.runs.iter().filter_map(Run::background).collect();
        self.shaped = self.shape_runs(text).collect();
        self.runs = Vec::new();
    }

    fn shape_runs<'a>(&'a self, text: &'a WindowTextSystem) -> impl Iterator<Item = ShapedRun> + 'a {
        let regular = gpui::font(MONO);
        let bold = regular.clone().bold();
        let mut styles = [regular.clone(), bold.clone(), regular.italic(), bold.italic()]
            .map(|font| TextRun { font, ..TextRun::default() });
        self.runs.iter().filter_map(move |run| {
            if run.text.trim().is_empty() && !run.style.underline {
                return None;
            }
            let style = &mut styles[usize::from(run.style.bold) + 2 * usize::from(run.style.italic)];
            style.len = run.text.len();
            style.color = rgb(run.style.fg).into();
            style.underline = run.style.underline.then_some(gpui::UnderlineStyle {
                color: None,
                thickness: px(1.),
                wavy: false,
            });
            #[cfg(test)]
            SHAPE_CALLS.set(SHAPE_CALLS.get() + 1);
            let line = text.shape_line(
                run.text.clone(),
                px(FONT_SIZE),
                std::slice::from_ref(style),
                Some(px(self.cell)),
            );
            Some(ShapedRun { row: run.row, col: run.col, line })
        })
    }

    fn paint(
        &self,
        origin: gpui::Point<gpui::Pixels>,
        active: bool,
        selection: Option<&TextRange>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        let at =
            |row, col| origin + point(px(f32::from(col) * self.cell), px(f32::from(row) * ROW));
        let bounds = |row, col, cols| {
            gpui::Bounds::new(at(row, col), size(px(f32::from(cols) * self.cell), px(ROW)))
        };
        let cursor = self.cursor.map(|(row, col)| bounds(row, col, 1));
        let paint_background = |run: &BgRun, window: &mut Window| {
            window.paint_quad(gpui::fill(bounds(run.row, run.col, run.cols), rgb(run.bg)));
        };
        let paint_run = |run: &ShapedRun, window: &mut Window, cx: &mut gpui::App| {
            let _ = run.line.paint(
                at(run.row, run.col),
                px(ROW),
                TextAlign::Left,
                None,
                window,
                cx,
            );
        };
        if self.runs.is_empty() {
            for run in &self.backgrounds {
                paint_background(run, window);
            }
        } else {
            for run in self.runs.iter().filter_map(Run::background) {
                paint_background(&run, window);
            }
        }
        if let Some(selection) = selection {
            for (row, columns) in selection.rows(self.cols) {
                window.paint_quad(gpui::fill(bounds(row, columns.start, columns.end - columns.start), rgb(SELECTED_TEXT)));
            }
        }
        if self.runs.is_empty() {
            for run in &self.shaped {
                paint_run(run, window, cx);
            }
        } else {
            for run in self.shape_runs(&window.text_system().clone()) {
                paint_run(&run, window, cx);
            }
        }
        if let Some(bounds) = cursor {
            let color = if active { rgb(INK) } else { rgb(MUTED) };
            if active {
                window.paint_quad(gpui::fill(bounds, color));
            } else {
                window.paint_quad(gpui::outline(bounds, color, gpui::BorderStyle::Solid));
            }
        }
    }
}

fn ansi(color: Color, default: u32) -> u32 {
    const BASIC: [u32; 16] = [
        0x1b1b1b, 0xcd3131, 0x43b05c, 0xe5c07b, 0x538ae6, 0xb472df, 0x49b7c5, 0xe0e0e0, 0x666666,
        0xf14c4c, 0x62d173, 0xf3df89, 0x79a9ff, 0xd993ff, 0x65ddeb, 0xffffff,
    ];
    let rgb = |r, g, b| (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
    match color {
        Color::Default => default,
        Color::Rgb(r, g, b) => rgb(r, g, b),
        Color::Idx(index @ 0..=15) => BASIC[usize::from(index)],
        Color::Idx(index @ 16..=231) => {
            let index = index - 16;
            let part = |value: u8| if value == 0 { 0 } else { 55 + value * 40 };
            rgb(part(index / 36), part(index / 6 % 6), part(index % 6))
        }
        Color::Idx(index) => {
            let level = 8 + (index - 232) * 10;
            rgb(level, level, level)
        }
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
            terms.attached.insert("obj_target".into(), Attached {
                session, size: pty_size(board.terminal("obj_target").unwrap().frame, 8.).unwrap(),
                picture: None, selection: None, held: None,
            });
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

    #[cfg(target_os = "linux")]
    pub(in crate::viewer) fn record_terminal(viewer: &mut Viewer, id: &str) -> (terminal::InputReceiver, smol::channel::Receiver<()>) {
        record_terminal_with_modes(viewer, id, b"")
    }

    #[cfg(target_os = "linux")]
    fn record_terminal_with_modes(
        viewer: &mut Viewer, id: &str, modes: &[u8],
    ) -> (terminal::InputReceiver, smol::channel::Receiver<()>) {
        viewer.terminals.cell = 8.;
        let frame = viewer.scene.as_ref().unwrap().object(id).unwrap().frame;
        let size = pty_size(frame, viewer.terminals.cell).unwrap();
        let mut parser = vt100::Parser::new(size.rows, size.cols, 0);
        parser.process(modes);
        let screen = Arc::new(VisibleScreen::new(parser.screen()));
        let picture = Arc::new(Picture::new(&screen, viewer.terminals.cell, 0));
        let (session, writes, stopped) = terminal::record_input(Arc::clone(&screen));
        viewer.terminals.attached.insert(id.into(), Attached {
            session, size, picture: Some((screen, picture)), selection: None, held: None,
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
                assert!(viewer.restart_confirmation.is_some());
                assert!(!viewer.can_land_attention());
                assert!(!viewer.terminals.card("obj_term").unwrap().restarting);
                assert_eq!(smol::block_on(smol::future::poll_once(receipt.received())), Some(Err(MENTION_PASTE_NOT_READY)));

                viewer.finish_restart_confirmation(RestartButton::Cancel);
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
                    assert!(viewer.editor.is_none() && viewer.find.is_none(), "{chord}");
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
                assert!(viewer.editor.is_some());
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
                let at = center(viewport);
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
            let vertical = ScrollDelta::Pixels(point(px(0.), px(ROW)));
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
            scroll(cx, Moved, ScrollDelta::Lines(point(0., 1.)));
            let wheel = destination.try_recv().expect("the mouse wheel did not scroll the destination");
            scroll(cx, Moved, vertical);
            let pixel = destination.try_recv().expect("unphased pixel input did not scroll the destination");
            momentum(cx, vertical);
            momentum(cx, ScrollDelta::Pixels(point(px(ROW), px(0.))));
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

    #[test]
    fn phaseless_scroll_ends_at_a_250ms_gap_not_at_a_tile_boundary() {
        let browsers = Browsers::default();
        let device = (ScrollSource::Pointer, false);
        let start = Instant::now();
        let mut gesture = None;
        assert!(ScrollGesture::observe(&mut gesture, device, None, start, &browsers));
        gesture.as_mut().unwrap().route = Some(ScrollRoute::Terminal {
            id: "obj_original".into(), row: 2, col: 3, mode: terminal::ScrollMode::History,
            modifiers: Modifiers::default(), remainder: 0.,
        });
        let outside = start + Duration::from_millis(249);
        assert!(!ScrollGesture::observe(&mut gesture, device, None, outside, &browsers));
        assert!(matches!(gesture.as_ref().unwrap().route, Some(ScrollRoute::Terminal { ref id, .. }) if id == "obj_original"));
        assert!(ScrollGesture::observe(&mut gesture, device, None, outside + SCROLL_GAP, &browsers));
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
                        ScrollGesture::observe(&mut viewer.terminals.scroll, device, None,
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
        assert!(ScrollGesture::observe(&mut gesture, device, Some(TouchPhase::Started), start, &browsers));
        assert!(gesture.as_ref().unwrap().route.is_none());
        let input = start + SCROLL_GAP * 2;
        assert!(!ScrollGesture::observe(&mut gesture, device, Some(TouchPhase::Moved), input, &browsers));
        gesture.as_mut().unwrap().route = Some(ScrollRoute::Note { id: "obj_note".into(), rev: 1 });
        for (i, phase) in [TouchPhase::Moved, TouchPhase::Ended, TouchPhase::Moved, TouchPhase::Moved]
            .into_iter().enumerate()
        {
            assert!(!ScrollGesture::observe(&mut gesture, device, Some(phase), input + SCROLL_GAP * (i as u32 + 2), &browsers));
            assert!(matches!(gesture.as_ref().unwrap().route,
                Some(ScrollRoute::Note { ref id, .. }) if id == "obj_note"));
        }
        let restart = input + SCROLL_GAP * 8;
        assert!(ScrollGesture::observe(&mut gesture, device, Some(TouchPhase::Started), restart, &browsers));
        assert!(gesture.as_ref().unwrap().route.is_none());
    }

    #[test]
    fn browser_handoff_matches_the_active_stream_and_gesture_and_keeps_momentum() {
        use super::super::browser_tiles::Wheel;

        let browsers = Browsers::default();
        let device = (ScrollSource::Pointer, true);
        let now = Instant::now();
        let mut active = None;
        ScrollGesture::observe(&mut active, device, Some(TouchPhase::Started), now, &browsers);
        let original = active.as_mut().unwrap();
        original.route = Some(ScrollRoute::Browser(Wheel::new(5, [0.; 2], Some(13), false, true, true)));
        assert!(original.handoff(4, 13).is_none());
        assert!(original.handoff(5, 12).is_none());
        assert!(original.handoff(5, 13).is_some());
        for (i, phase) in [TouchPhase::Ended, TouchPhase::Moved, TouchPhase::Moved].into_iter().enumerate() {
            let now = now + SCROLL_GAP * (i as u32 + 1);
            assert!(!ScrollGesture::observe(&mut active, device, Some(phase), now, &browsers));
            let original = active.as_mut().unwrap();
            assert!(matches!(original.route, Some(ScrollRoute::BrowserHandoff { .. })));
            assert!(original.handoff(5, 13).is_none(), "duplicate reply reapplies the pan");
        }
        ScrollGesture::observe(&mut active, device, Some(TouchPhase::Started), now + SCROLL_GAP * 4, &browsers);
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
        terms.attached.insert(id.into(), Attached {
            session, size: PtySize::default(), picture: None, selection: None, held: None,
        });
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
        assert_eq!(terms.card(id).unwrap().label().as_deref(), Some("R: Retry"));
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

    #[test]
    fn picture_keeps_vt_cells_in_their_columns_and_maps_sgr_colors() {
        let mut parser = vt100::Parser::new(4, 24, 32);
        parser.process("\x1b[31;48;5;236;1;4mred\x1b[0m界X\x1b[7;38;2;1;2;3mY".as_bytes());
        let picture = Picture::new(&VisibleScreen::new(parser.screen()), 8., 0);
        let runs = &picture.runs;
        assert_eq!(
            runs.iter()
                .map(|run| (run.col, run.cols, run.text.as_ref()))
                .collect::<Vec<_>>(),
            [(0, 3, "red"), (3, 2, "界"), (5, 1, "X"), (6, 1, "Y")]
        );
        assert_eq!((runs[0].style.fg, runs[0].style.bg), (0xcd3131, 0x303030));
        assert!(runs[0].style.bold && runs[0].style.underline);
        assert_eq!((runs[3].style.fg, runs[3].style.bg), (TILE, 0x010203));
        assert_eq!(picture.cursor, Some((0, 7)));
    }

    #[test]
    fn scrolling_hides_the_live_cursor_and_shows_history() {
        let mut parser = vt100::Parser::new(3, 20, 16);
        parser.process(b"old\r\nsecond\r\nthird\r\nprompt");
        assert_eq!(Picture::new(&VisibleScreen::new(parser.screen()), 8., 0).cursor, Some((2, 6)));
        parser.screen_mut().set_scrollback(1);
        let picture = Picture::new(&VisibleScreen::new(parser.screen()), 8., 1);
        assert_eq!(picture.scrollback, 1);
        assert_eq!(picture.runs[0].text.as_ref(), "old");
        assert_eq!(picture.cursor, None);
    }

    #[cfg(target_os = "linux")]
    mod picture_proof {
        use super::*;
        use std::{cell::Cell, rc::Rc};

        fn dense_screen() -> vt100::Parser {
            let mut parser = vt100::Parser::new(40, 120, 0);
            let row = concat!(
                "\x1b[0mplain\x1b[1;4;48;5;236mbold \x1b[0;3;38;5;109mital",
                "\x1b[0;1;3;7;38;2;1;2;3m界X\x1b[0;48;2;13;17;23m  \x1b[0;4m \x1b[0m",
            )
            .repeat(6);
            for i in 0..40 {
                if i != 0 {
                    parser.process(b"\r\n");
                }
                parser.process(row.as_bytes());
            }
            parser.process(b"\x1b[40;1H");
            parser
        }

        fn assert_parity(raw: &Picture, cached: &Picture, text: &WindowTextSystem) {
            let backgrounds: Vec<_> = raw
                .runs
                .iter()
                .filter(|run| run.style.bg != TILE)
                .map(|run| BgRun {
                    row: run.row,
                    col: run.col,
                    cols: run.cols,
                    bg: run.style.bg,
                })
                .collect();
            assert!(!backgrounds.is_empty() && backgrounds.len() < raw.runs.len());
            assert_eq!(cached.backgrounds, backgrounds);
            let regular = gpui::font(MONO);
            let bold = regular.clone().bold();
            let mut cached = cached.shaped.iter();
            for run in raw
                .runs
                .iter()
                .filter(|run| !run.text.trim().is_empty() || run.style.underline)
            {
                let mut font = if run.style.bold {
                    bold.clone()
                } else {
                    regular.clone()
                };
                if run.style.italic {
                    font.style = gpui::FontStyle::Italic;
                }
                let style = TextRun {
                    len: run.text.len(),
                    font,
                    color: rgb(run.style.fg).into(),
                    background_color: None,
                    underline: run.style.underline.then_some(gpui::UnderlineStyle {
                        color: None,
                        thickness: px(1.),
                        wavy: false,
                    }),
                    strikethrough: None,
                };
                let expected = text.shape_line(run.text.clone(), px(FONT_SIZE), &[style], Some(px(raw.cell)));
                let shaped = cached.next().unwrap();
                assert_eq!((shaped.row, shaped.col), (run.row, run.col));
                assert!(!shaped.line.runs.is_empty());
                // ShapedLine exposes its decoration runs only through Debug.
                assert_eq!(format!("{:?}", shaped.line), format!("{expected:?}"));
            }
            assert!(cached.next().is_none());
        }

        #[derive(Default, Clone, Copy)]
        struct PaintSample {
            frames: usize,
            calls: usize,
            elapsed: Duration,
        }

        struct PaintProof {
            pictures: Rc<[Picture]>,
            active: bool,
            sample: Rc<Cell<PaintSample>>,
        }

        impl gpui::Render for PaintProof {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let sample = Rc::clone(&self.sample);
                let pictures = Rc::clone(&self.pictures);
                let active = self.active;
                gpui::canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        let before = SHAPE_CALLS.get();
                        let began = Instant::now();
                        for (i, picture) in pictures.iter().enumerate() {
                            let origin = bounds.origin
                                + point(px((i % 4) as f32 * 960.), px((i / 4) as f32 * 680.));
                            picture.paint(origin, active, None, window, cx);
                        }
                        let mut current = sample.get();
                        current.elapsed += began.elapsed();
                        current.calls += SHAPE_CALLS.get() - before;
                        current.frames += 1;
                        sample.set(current);
                    },
                )
                .size_full()
            }
        }

        #[test]
        fn dense_picture_matches_uncached_shaping_and_repaints_without_shape_calls() {
            gpui_platform::headless().run(|cx| {
                let sample = Rc::new(Cell::new(PaintSample::default()));
                let handle = cx
                    .open_window(
                        gpui::WindowOptions {
                            window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::new(
                                point(px(0.), px(0.)),
                                size(px(3842.), px(1362.)),
                            ))),
                            ..Default::default()
                        },
                        |_, cx| {
                            cx.new(|_| PaintProof {
                                pictures: Rc::from([]),
                                active: false,
                                sample: Rc::clone(&sample),
                            })
                        },
                    )
                    .unwrap();
                let (pictures, setup_calls) = handle
                    .update(cx, |_, window, _| {
                        let screen = VisibleScreen::new(dense_screen().screen());
                        let raw: Rc<[_]> = (0..8).map(|_| Picture::new(&screen, 8., 0)).collect();
                        let before = SHAPE_CALLS.get();
                        let cached: Rc<[_]> = (0..8)
                            .map(|_| {
                                let mut picture = Picture::new(&screen, 8., 0);
                                picture.shape(window.text_system());
                                picture
                            })
                            .collect();
                        let setup_calls = SHAPE_CALLS.get() - before;
                        assert!(setup_calls > 0);
                        assert_parity(&raw[0], &cached[0], window.text_system());
                        ([raw, cached], setup_calls)
                    })
                    .unwrap();
                let window: gpui::AnyWindowHandle = handle.into();
                let (batches, frames) = if cfg!(debug_assertions) { (1, 4) } else { (5, 40) };
                for batch in 0..batches {
                    for (i, pictures) in pictures.iter().enumerate() {
                        for frame in 0..=frames {
                            handle
                                .update(cx, |proof, _, _| {
                                    proof.pictures = Rc::clone(pictures);
                                    proof.active = frame % 2 == 0;
                                })
                                .unwrap();
                            window
                                .update(cx, |_, window, cx| {
                                    window.refresh();
                                    window.draw(cx).clear(cx);
                                })
                                .unwrap();
                            if frame == 0 {
                                sample.set(PaintSample::default());
                            }
                        }
                        let measured = sample.get();
                        assert_eq!(measured.frames, frames);
                        assert_eq!(measured.calls, if i == 0 { frames * setup_calls } else { 0 });
                        eprintln!(
                            "VERIFY: batch {} {}: {frames} repaints × 8 dense 40×120 terminals, {} shape_line calls, {:.3} ms paint; setup {setup_calls} calls",
                            batch + 1,
                            if i == 0 { "on-demand" } else { "pre-shaped" },
                            measured.calls,
                            measured.elapsed.as_secs_f64() * 1_000.,
                        );
                    }
                }
                cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
            });
        }
    }
}
