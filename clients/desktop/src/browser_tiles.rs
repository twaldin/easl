use super::board_picture::Lent;
use super::board_tabs::BoardKey;
use super::browser_dialog::PageDialog;
use super::browser_host::{Ask, BrowserHost, FileDrag, Go, INSTALLED, Live, Shape, Tile, server_of};
use super::browser_verbs::is_served_here;
use super::canvas_edit::{ContentZoom, Replay};
use super::draws_on::{self, Own};
use super::tile_notice::{DRAW_HERE, INSTALL, NEEDS_BROWSER, Notice, sentence};
use super::web_engine::{LIVE, within};
use super::web_pictures::{Kept, Store, Taken};
use super::{
    BODY_ZOOM, CanvasHit, HIGHLIGHT, MUTED, PANEL, Tool, Viewer, ZoomText, bodied, graph_body, image_body, image_tiles, xy,
};
use crate::answering::typed_key;
use easl_desktop::browser_surface::{Answer, AnswerValue, Clip, Connections, DialogKind, ELSEWHERE, Input, Output, PageState, Picture, Request};
use easl_desktop::{BoardObject, Camera, Drawer, Frame, Kind, Link, Scene, PageLook, browser_look};
use crate::palette::rgb;
use gpui::{
    Canvas, Context, CursorStyle, KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderImage, ScrollDelta, ScrollEvent, SharedString, Task, TouchPhase, Window, div,
    prelude::*, px, };
use serde_json::{Value, json};
use smol::channel::{self, Receiver, Sender, TrySendError};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

#[path = "browser_find.rs"]
mod browser_find;

/// The most pages of other machines that are open at once.
const OPEN: usize = 6;
/// As many, and those before them that are still ending.
const STREAMS: usize = OPEN + 2;
/// The slots after the host's streams are for the HTML tiles and the video that run, and for those before
/// them that are still ending.
pub(super) const LOCAL: usize = STREAMS;
/// The rest is for the web pages that this app draws itself.
const OWN: usize = LOCAL + LIVE;
const SLOTS: usize = OWN + 12;
/// How long a tile keeps its size before its page is laid out for it: not at each step of a zoom.
const RESHAPE: Duration = Duration::from_millis(150);
const INPUTS: usize = 256;
const DISPLAY_EDGE: f64 = 1280.;
const DIALOGS: usize = 16;
/// The most that the last pictures of pages take that show none now.
const LAST_BYTES: usize = 96 * 1024 * 1024;
/// How long the last picture of a page stays over one that has something to show but still loads.
const LATE: Duration = Duration::from_secs(3);
/// How long after the user's first press in the last picture of a page it can still get what they did there.
const HOLD: Duration = Duration::from_secs(8);
const POPUP_WINDOW: Duration = Duration::from_secs(3);
/// How long the machine that draws a page has to open it here before its tile says that it does not answer.
const SILENT: Duration = Duration::from_secs(5);
pub(super) const PROMPT_BYTES: usize = 16 * 1024;

#[derive(Default)]
pub(super) struct Browsers {
    pub(super) link: Option<Link>,
    scope: Option<(u64, u64)>,
    next: u64,
    next_gesture: u64,
    jobs: [Option<Job>; SLOTS],
    /// Those to the machines that draw pages, and to those that lead there.
    connections: Connections,
    /// Draws the pages of the tiles that name this app.
    host: Option<BrowserHost>,
    /// The board that the app shows, and what its pictures are kept under.
    place: Option<BoardKey>,
    board: u64,
    /// Has the pictures of the last time that the app ran.
    pub(super) store: Store,
    /// The last picture of each page that shows none now, by its board and tile, the latest last.
    last: Vec<(u64, String, Picture)>,
    /// Why a page that this app draws is not there, by its tile.
    troubles: HashMap<String, SharedString>,
    /// Pages that this viewer only shows a picture of.
    pictured: HashMap<String, Arc<RenderImage>>,
    reshaping: Option<Task<()>>,
    /// What an input method composes in the page that the user types into: how long it is.
    composing: usize,
    /// The tile to go to once the board has it.
    revealing: Option<Revealing>,
    popup_press: Option<PopupPress>,
    popup_openers: HashMap<String, String>,
    /// The right press that the page has not said yet that it leaves to the tile's menu.
    pressed: Option<MouseDownEvent>,
    /// The tiles whose page ended by itself, with the machine that drew each and whether it never opened it.
    failed: HashMap<String, (Option<String>, bool)>,
    /// Pages that had not loaded when others got their turn, by tile, with the machine that draws each. They wait like
    /// those that have a last picture.
    unloaded: HashMap<String, (Option<String>, PageState)>,
    /// The tiles that are to load again if their page, once open, still has not loaded.
    reload: HashSet<String>,
    drawers: Vec<Drawer>,
    /// Which machines draw is known since the board opened.
    drawers_known: bool,
    /// The tiles whose page the user typed into since it loaded.
    written: RefCell<HashSet<String>>,
    typing: Option<u64>,
    find: Option<browser_find::Find>,
    /// The page that the pointer is over.
    over: Option<u64>,
    /// The viewer's own page ended under the user's typing, and they have not clicked or pressed Esc since.
    stray: bool,
    drag: Option<Drag>,
    file_drag: Option<(u64, FileDrag)>,
    #[cfg(target_os = "linux")]
    releases: HashMap<u8, (u64, Value)>,
    fallback_releases: HashMap<String, (u64, Value)>,
    dialogs: VecDeque<PageDialog>,
}

#[derive(Clone, Copy)]
struct PopupPress {
    ticket: u64,
    camera: Camera,
    at: Instant,
}

fn popup_distance(popup: Frame, opener: Frame) -> f64 {
    // Desktop places a popup just to the right. WebKit can use another side when there isn't room.
    if (popup.x - opener.right() - super::placement::GAP).abs() < 1. && (popup.y - opener.y).abs() < 1. {
        return -1.;
    }
    let x = (popup.x - opener.right()).max(opener.x - popup.right()).max(0.);
    let y = (popup.y - opener.bottom()).max(opener.y - popup.bottom()).max(0.);
    x.hypot(y)
}

struct Revealing {
    board: BoardKey,
    tile: String,
    /// An agent had it opened, from this tile if there is one: the user goes on with what they do.
    agent: Option<Option<String>>,
}

/// A slot's ends for the worker that fills it.
pub(super) struct Opening {
    pub(super) ticket: u64,
    pub(super) input: Receiver<Input>,
    pub(super) sender: Sender<Input>,
    pub(super) output: Sender<Output>,
    pub(super) shown: Receiver<Output>,
    /// Dropped once nothing of the worker is left.
    pub(super) finish: Sender<()>,
}

#[derive(PartialEq, Eq)]
struct TileNotice {
    line: SharedString,
    folder: Option<PathBuf>,
}

struct Job {
    ticket: u64,
    board: u64,
    id: String,
    drawer: Option<String>,
    /// Since when another machine is to open it, until it has.
    opening: Option<Instant>,
    input: Option<Sender<Input>>,
    picture: Option<Picture>,
    /// What the page shows while it loads, if its last picture is there to stay until it is done, and
    /// since when there is something in it.
    early: Option<(Picture, Option<Instant>)>,
    notice: Option<TileNotice>,
    page: PageState,
    scroll_gestures: bool,
    /// How large its tile shows a page that this app draws, and what the page was told.
    shape: Option<Shape>,
    told: Option<Shape>,
    caret: Option<[f64; 4]>,
    /// What the page has the pointer look like.
    cursor: CursorStyle,
    held: Option<Held>,
    done: Receiver<()>,
}

/// What the user does in the last picture of a page that is still to come, from their first press there.
struct Held {
    since: Instant,
    /// None once it was more than a page can take at once: the page gets none of it.
    inputs: RefCell<Option<Vec<Input>>>,
}

impl Held {
    /// What the page is to get now that it shows `new` in place of `old`: nothing if a press was on something
    /// that looks different now, or was too long ago.
    fn release(self, old: &Picture, new: &Picture) -> Option<Vec<Input>> {
        let inputs = self.inputs.into_inner()?;
        let fits = |input: &Input| match input {
            Input::Event(event) if event["kind"] == "mouse" && event["action"] == "down" => {
                event["x"].as_f64().zip(event["y"].as_f64()).is_some_and(|(x, y)| alike(old, new, [x, y]))
            }
            _ => true,
        };
        (self.since.elapsed() < HOLD && inputs.iter().all(fits)).then_some(inputs)
    }
}

impl Job {
    fn active(&self) -> bool {
        self.input.as_ref().is_some_and(|input| !input.is_closed())
    }

    /// Another machine has had some time to open it.
    fn is_silent(&self) -> bool {
        self.opening.is_some_and(|since| since.elapsed() >= SILENT)
    }

    fn shows(&self, object: &BoardObject) -> bool {
        self.input.is_some() && self.id == object.id && self.drawer == object.drawing_machine
    }

    fn clear_picture(&mut self, window: &mut Window) -> bool {
        self.picture.take().is_some_and(|picture| {
            let _ = window.drop_image(picture.image);
            true
        })
    }

    /// Takes the picture for the tile to show until there is another.
    fn set_aside(&mut self, last: &mut Vec<(u64, String, Picture)>, window: &mut Window) -> bool {
        self.early = None;
        // One that did not load may look like the page before it.
        if self.page.trouble.is_some() {
            return self.clear_picture(window);
        }
        self.picture.take().is_some_and(|picture| {
            last.push((self.board, self.id.clone(), picture));
            let bytes = |picture: &Picture| picture.image.as_bytes(0).map_or(0, <[u8]>::len);
            let mut held: usize = last.iter().map(|(.., picture)| bytes(picture)).sum();
            while held > LAST_BYTES && last.len() > 1 {
                let (.., oldest) = last.remove(0);
                held -= bytes(&oldest);
                drop(window.drop_image(oldest.image));
            }
            true
        })
    }

    fn cancel(&mut self) {
        self.notice = None;
        if let Some(input) = self.input.take() {
            input.close();
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[derive(Clone, Copy)]
pub(super) struct Target {
    ticket: u64,
    fit: Frame,
    size: [f64; 2],
}

pub(super) struct Wheel {
    ticket: u64,
    point: [f64; 2],
    /// How many of the page's pixels one on screen is.
    scale: [f64; 2],
    phase: Option<WheelPhase>,
    gesture: Option<u64>,
    pending_pan: [f64; 2],
    shift: bool,
}

enum WheelPhase {
    Starting,
    Touch,
    Released,
    Momentum,
    Finished,
}

struct Drag {
    target: Target,
    button: MouseButton,
    last: [f64; 2],
    clicks: usize,
}

/// How a tile shows its page now.
#[derive(Clone, Copy)]
pub(super) struct Look {
    /// What a stream of it is to be scaled by.
    scale: f64,
    shape: Shape,
}

impl Look {
    /// Of `object`, whose `frame` on screen is at `zoom`, and its page's `body` there.
    pub(super) fn of(object: &BoardObject, [frame, body]: [Frame; 2], zoom: f64, density: f32) -> Self {
        // Its page has the same size at every zoom.
        let size = page_size(Frame { w: frame.w / zoom, h: frame.h / zoom, ..frame }, object.content_zoom);
        let density_now = zoom * object.content_zoom * f64::from(density);
        Self { scale: scale(object, body, density), shape: Shape { size, density: density_now, light: crate::palette::light() } }
    }
}

fn fit(body: Frame, [w, h]: [f64; 2]) -> Frame {
    let scale = (body.w / w).min(body.h / h);
    let (w, h) = (w * scale, h * scale);
    Frame {
        x: body.x + (body.w - w) / 2.,
        y: body.y + (body.h - h) / 2.,
        w,
        h,
    }
}

impl Target {
    fn point(self, [x, y]: [f64; 2]) -> [f64; 2] {
        [
            ((x - self.fit.x) / self.fit.w).clamp(0., 1.) * self.size[0],
            ((y - self.fit.y) / self.fit.h).clamp(0., 1.) * self.size[1],
        ]
    }

    /// Where on screen `area` of the page is, as far as the page shows.
    fn shown(self, area: Frame) -> Option<Frame> {
        let scale = [self.fit.w / self.size[0], self.fit.h / self.size[1]];
        let [x, y] = [self.fit.x + area.x * scale[0], self.fit.y + area.y * scale[1]];
        let (left, top) = (x.max(self.fit.x), y.max(self.fit.y));
        let right = (x + area.w * scale[0]).min(self.fit.x + self.fit.w);
        let bottom = (y + area.h * scale[1]).min(self.fit.y + self.fit.h);
        (right > left && bottom > top).then_some(Frame { x: left, y: top, w: right - left, h: bottom - top })
    }

    fn mouse(self, action: &str, at: [f64; 2], clicks: usize, modifiers: Modifiers) -> Value {
        let [x, y] = self.point(at);
        json!({"kind":"mouse", "action":action, "x":x, "y":y, "clicks":clicks.max(1), "mods":mods(modifiers)})
    }

    fn button(self, button: MouseButton, action: &str, at: [f64; 2], clicks: usize, modifiers: Modifiers) -> Value {
        let mut event = self.mouse(action, at, clicks, modifiers);
        match button {
            MouseButton::Right => event["button"] = "right".into(),
            MouseButton::Middle => event["button"] = "middle".into(),
            // Other viewers' hosts know this one alone, and need not be told.
            _ => {}
        }
        event
    }
}

impl Wheel {
    pub(super) fn new(ticket: u64, point: [f64; 2], gesture: Option<u64>, shift: bool, precise: bool, started: bool) -> Self {
        Self {
            ticket,
            point,
            scale: [1.; 2],
            phase: precise.then_some(if started { WheelPhase::Starting } else { WheelPhase::Touch }),
            gesture,
            pending_pan: [0.; 2],
            shift,
        }
    }

    pub(super) fn handoff(&self, ticket: u64, gesture: u64) -> Option<([f64; 2], bool)> {
        (self.ticket == ticket && self.gesture == Some(gesture)).then_some((self.pending_pan, self.shift))
    }
}

pub(super) fn body(frame: Frame, zoom: f64) -> Option<Frame> {
    if !bodied(frame, zoom) {
        return None;
    }
    let mut body = local_body(frame, zoom);
    body.x += frame.x;
    body.y += frame.y;
    Some(body)
}

pub(super) fn local_body(frame: Frame, zoom: f64) -> Frame {
    let mut body = image_body(frame, zoom);
    // The visual bounds are local to the card; body() applies the canvas offset for input.
    if super::browser_chrome::fits(frame, zoom) {
        let bar = super::browser_chrome::HEIGHT * zoom;
        body.y += bar;
        body.h -= bar;
    }
    body
}

/// What a page lays out at, in CSS pixels, in a tile that has `frame` on its board and shows its
/// content `content` times as large.
pub(super) fn page_size(frame: Frame, content: f64) -> [f64; 2] {
    let body = local_body(frame, 1.);
    [body.w, body.h].map(|side| (side / content).round().max(1.))
}

/// Chrome can pad a uniform blank frame with transparent pixels while sizing the page.
fn undrawn(image: &RenderImage) -> bool {
    let Some(bytes) = image.as_bytes(0) else { return true };
    let pixels = bytes.as_chunks::<4>().0;
    let (Some(blank), Some(beside)) = (pixels.first(), pixels.last()) else { return true };
    if beside != &[0; 4] || blank == beside {
        return pixels.iter().all(|pixel| pixel == blank);
    }
    let width = image.size(0).width.0 as usize;
    let rows = pixels.chunks_exact(width);
    let across = pixels.iter().take(width).take_while(|pixel| *pixel == blank).count();
    let down = rows.clone().take_while(|row| row[0] == *blank).count();
    rows.enumerate().all(|(y, row)| {
        let (page, rest) = row.split_at(if y < down { across } else { 0 });
        page.iter().all(|pixel| pixel == blank) && rest.iter().all(|pixel| pixel == beside)
    })
}

/// Whether two pictures of a page look the same around `at`, in its own pixels. They can differ in scale and
/// compression, and by a caret.
fn alike(old: &Picture, new: &Picture, at: [f64; 2]) -> bool {
    const CELL: f64 = 6.;
    const CELLS: i32 = 8;
    let cell = |picture: &Picture, column: i32, row: i32| {
        let size = picture.image.size(0);
        let (width, height) = (size.width.0 as usize, size.height.0 as usize);
        let bytes = picture.image.as_bytes(0)?;
        let span = |at: f64, index: i32, page: f64, pixels: usize| {
            let scale = pixels as f64 / page;
            let start = (at + f64::from(index - CELLS / 2) * CELL) * scale;
            let from = start.round().clamp(0., pixels as f64) as usize;
            // A page of no size has no cells: its range must not run backwards.
            from..((start + CELL * scale).round().clamp(0., pixels as f64) as usize).max(from)
        };
        let (across, down) = (span(at[0], column, picture.size[0], width), span(at[1], row, picture.size[1], height));
        let count = (across.len() * down.len()) as u32;
        let mut sum = [0_u32; 3];
        for y in down {
            for pixel in bytes[(y * width + across.start) * 4..(y * width + across.end) * 4].as_chunks::<4>().0 {
                for (sum, channel) in sum.iter_mut().zip(pixel) {
                    *sum += u32::from(*channel);
                }
            }
        }
        (count > 0).then(|| sum.map(|sum| sum / count))
    };
    // Whether each cell that either picture has differs. Those past the page's edges are in neither.
    let cells = (0..CELLS).flat_map(|row| (0..CELLS).map(move |column| (column, row)))
        .filter_map(|(column, row)| match (cell(old, column, row), cell(new, column, row)) {
            (Some(old), Some(new)) => Some(old.iter().zip(new).any(|(old, new)| old.abs_diff(new) > 24)),
            (None, None) => None,
            _ => Some(true),
        });
    let (compared, differ) = cells.fold((0, 0), |(compared, differ), differs| (compared + 1, differ + u32::from(differs)));
    compared > 0 && differ <= 4
}

fn stretch(object: &BoardObject, picture: &Picture) -> f32 {
    let now = if object.kind == Kind::Browser {
        page_size(object.frame, object.content_zoom)
    } else {
        super::web_tiles::body_size(object).map(|side| side / object.content_zoom)
    };
    image_tiles::stretch(picture.size, now)
}

pub(super) fn scale(object: &BoardObject, body: Frame, density: f32) -> f64 {
    ((body.w.max(body.h) * f64::from(density)).min(DISPLAY_EDGE)
        / object.frame.w.max(object.frame.h).max(1.))
    .min(2.)
}

/// Draws the tile `id` again if its page still is not open once that has taken too long.
fn expect(id: String, cx: &mut Context<Viewer>) {
    cx.spawn(async move |viewer, cx| {
        cx.background_executor().timer(SILENT).await;
        let _ = viewer.update(cx, |viewer, cx| {
            if viewer.browsers.jobs[..STREAMS].iter().flatten().any(|job| job.id == id && job.is_silent()) {
                viewer.kept.redraw_tile(&id, cx);
            }
        });
    }).detach();
}

impl Browsers {
    pub(super) fn sync(&mut self, scope: Option<(u64, u64)>, window: &mut Window) -> bool {
        if self.scope != scope {
            self.scope = scope;
            self.popup_press = None;
            self.popup_openers.clear();
            self.failed.clear();
            self.unloaded.clear();
            self.reload.clear();
            self.troubles.clear();
            self.drawers.clear();
            self.drawers_known = false;
            let dialog = !self.dialogs.is_empty();
            self.dialogs.clear();
            for (slot, job) in self.jobs.iter_mut().enumerate() {
                let Some(job) = job else { continue };
                job.cancel();
                if (LOCAL..OWN).contains(&slot) { job.clear_picture(window) } else { job.set_aside(&mut self.last, window) };
            }
            self.let_go();
            return dialog;
        }
        false
    }

    /// Keeps what the page of `slot` looks like for the next time that its board opens.
    fn keep(&self, slot: usize) {
        if let Some(job) = self.jobs[slot].as_ref().filter(|job| !job.page.loading && !(LOCAL..OWN).contains(&slot))
            && let Some(Picture { image, size, .. }) = &job.picture
            && job.page.trouble.is_none()
            && !self.host.as_ref().zip(self.place.as_ref()).is_some_and(|(host, place)| host.failed(place, &job.id))
        {
            let taken = Taken { browser: true, size: *size, body: *size, scale: None };
            self.store.put(job.board, &job.id, Kept { image: image.clone(), taken });
        }
    }

    pub(super) fn host(&self) -> Option<&BrowserHost> {
        self.host.as_ref()
    }

    pub(super) fn prune(&mut self, scene: &Scene) {
        if self.place.as_ref().is_none_or(|place| place.board() != scene.board || Some(place.link()) != self.link.as_ref()) {
            self.place = self.link.clone().map(|link| BoardKey::new(link, scene.board.clone()));
            self.board = self.place.as_ref().map_or(0, BoardKey::viewport_id);
        }
        if let (Some(host), Some(place)) = (&self.host, &self.place) {
            host.sync(place, &scene.objects, true);
        }
        let browser = |id: &str| scene.object(id).is_some_and(|object| object.kind == Kind::Browser);
        self.failed.retain(|id, _| browser(id));
        self.unloaded.retain(|id, _| browser(id));
        self.written.get_mut().retain(|id| browser(id));
    }

    pub(super) fn drawers(&mut self, next: Vec<Drawer>, window: &mut Window) -> (bool, bool) {
        let changed = |drawer: &Option<String>| {
            drawer.as_ref().is_some_and(|drawer| {
                let for_drawer = |row: &&Drawer| row.identity == *drawer;
                next.iter().any(|row| for_drawer(&row))
                    && !next
                        .iter()
                        .filter(for_drawer)
                        .eq(self.drawers.iter().filter(for_drawer))
            })
        };
        let count = self.failed.len();
        self.failed.retain(|_, (drawer, _)| !changed(drawer));
        self.unloaded.retain(|_, (drawer, _)| !changed(drawer));
        let mut redraw = self.failed.len() != count;
        // The first list is no news to a page that streams already.
        let known = self.drawers_known;
        for job in self.jobs.iter_mut().flatten().filter(|_| known) {
            if changed(&job.drawer) && job.input.is_some() {
                job.cancel();
                job.set_aside(&mut self.last, window);
                redraw = true;
            }
        }
        self.drawers = next;
        redraw |= !std::mem::replace(&mut self.drawers_known, true);
        let dialog = self.prune_dialogs();
        self.let_go();
        (redraw, dialog)
    }

    /// Has the tile `id` try again.
    pub(super) fn retry_tile(&mut self, object: &BoardObject) {
        if self.silent(object)
            && let Some(job) = self.jobs.iter_mut().flatten().find(|job| job.shows(object))
        {
            job.cancel();
        }
        self.failed.remove(&object.id);
        self.troubles.remove(&object.id);
        if self.page(object).is_some_and(|page| page.trouble.is_some()) && !self.go(object, Go::Reload) {
            if self.unloaded.remove(&object.id).is_some() {
                self.reload.insert(object.id.clone());
            } else {
                self.command(object, "reload");
            }
        }
    }

    /// Whether the page of `object` ended by itself, and is not started again. What it did while another
    /// machine drew it says nothing of it now: a tile that said so would have its page start over and over.
    fn gave_up(&self, object: &BoardObject) -> bool {
        self.failed.get(&object.id).is_some_and(|(drawer, _)| *drawer == object.drawing_machine)
    }

    /// Whether an overview visit has opened a page but its live picture hasn't arrived yet.
    pub(super) fn visiting(&self, object: &BoardObject) -> bool {
        self.jobs.iter().flatten().any(|job| job.shows(object) && job.active() && job.picture.is_none())
    }

    /// Whether the page of `object` is on its way and has shown nothing before.
    pub(super) fn comes(&self, object: &BoardObject) -> bool {
        self.page(object).is_some_and(|page| page.blank && page.loading)
    }

    pub(super) fn retry(&mut self) -> bool {
        let retry = !self.failed.is_empty();
        self.failed.clear();
        self.troubles.clear();
        retry
    }

    /// `selected` is the one tile that the user has selected: its page is open, whatever else is in view.
    pub(super) fn visible(
        &mut self,
        board: &str,
        visible: &[(&BoardObject, Look)],
        selected: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) -> bool {
        if self.scope.is_none() {
            return false;
        }
        let mut reshaped = false;
        for (slot, job) in self.jobs.iter_mut().enumerate() {
            let Some(job) = job.as_mut().filter(|job| !(LOCAL..OWN).contains(&slot) && job.input.is_some()) else { continue };
            if let Some((_, look)) = visible.iter().find(|(object, _)| job.shows(object)) {
                if slot >= OWN && job.shape != Some(look.shape) {
                    job.shape = Some(look.shape);
                    reshaped = true;
                }
            } else {
                job.cancel();
                job.set_aside(&mut self.last, window);
            }
        }
        let dialog = self.prune_dialogs();
        self.let_go();
        for &(object, look) in visible.iter().rev() {
            let own = self.draws(object);
            let slots = if own { OWN..SLOTS } else { 0..STREAMS };
            let start = slots.start;
            let Some(slot) = self.jobs[slots].iter().position(Option::is_none).map(|slot| slot + start) else {
                continue;
            };
            if self.gave_up(object)
                || self.jobs.iter().flatten().any(|job| job.id == object.id)
            {
                continue;
            }
            if own {
                self.draw(slot, object, look.shape, window, cx);
                reshaped |= self.jobs[slot].as_ref().is_some_and(|job| job.told != job.shape);
            } else if self.make_room(object, selected, window) {
                self.start(slot, board, object, look.scale, window, cx);
            }
        }
        if reshaped {
            self.reshape(cx);
        }
        for (object, _) in visible.iter().filter(|(object, _)| self.still(object).is_none() && self.last(object).is_none()) {
            let Some(reading) = self.store.recall(self.board, &object.id) else { continue };
            let (board, id) = (self.board, object.id.clone());
            cx.spawn_in(window, async move |viewer, cx| {
                let Some(kept) = reading.await else { return };
                let _ = viewer.update_in(cx, |viewer, _, cx| {
                    viewer.browsers.restore(board, vec![(id, kept)]);
                    cx.notify();
                });
            }).detach();
        }
        dialog
    }

    /// Whether the page of `object` may open now. One in view ends only for the tile that the user `selected`,
    /// or for one that shows nothing yet, and goes on with its picture.
    fn make_room(&mut self, object: &BoardObject, selected: Option<&str>, window: &mut Window) -> bool {
        let open = self.jobs[..STREAMS].iter().flatten().filter(|job| job.input.is_some());
        if open.count() < OPEN {
            return true;
        }
        let wanted = selected == Some(&*object.id) || self.reload.contains(&object.id);
        if !wanted && (self.last(object).is_some() || self.unloaded(object).is_some()) {
            return false;
        }
        let used = |job: &Job| self.typing == Some(job.ticket) || selected == Some(&*job.id)
            || self.dialogs.iter().any(|dialog| dialog.ticket == job.ticket);
        let oldest = self.jobs[..STREAMS].iter().enumerate()
            .filter_map(|(slot, job)| Some((slot, job.as_ref()?)))
            .filter(|(_, job)| job.active() && !used(job) && (wanted || job.picture.is_some() && !job.page.loading))
            .min_by_key(|(_, job)| job.ticket)
            .map(|(slot, _)| slot);
        let Some(job) = oldest.and_then(|slot| self.jobs[slot].as_mut()) else { return false };
        if job.page.trouble.is_some() {
            // Not why: nobody hears here of the next try.
            let page = PageState { url: job.page.url.take(), trouble: Some(String::new()), ..Default::default() };
            self.unloaded.insert(job.id.clone(), (job.drawer.clone(), page));
        }
        job.cancel();
        job.set_aside(&mut self.last, window);
        true
    }

    /// The last picture of the page of `object`, while there is none of now.
    pub(super) fn last(&self, object: &BoardObject) -> Option<&Picture> {
        self.last.iter().rfind(|(board, id, _)| object.kind == Kind::Browser && *board == self.board && *id == object.id)
            .map(|(.., picture)| picture)
    }

    /// The tiles of `board` whose last picture is here.
    pub(super) fn pictures_of(&self, board: u64) -> impl Iterator<Item = &str> {
        self.last.iter().filter(move |(of, ..)| *of == board).map(|(_, id, _)| id.as_str())
    }

    /// Shows the `pictures` that were kept of `board`, the newest first, in the tiles that have none.
    pub(super) fn restore(&mut self, board: u64, pictures: Vec<(String, Kept)>) {
        for (id, Kept { image, taken }) in pictures {
            if !self.last.iter().any(|(of, tile, _)| *of == board && *tile == id)
                && !self.jobs.iter().flatten().any(|job| job.board == board && job.id == id && job.picture.is_some())
            {
                self.last.insert(0, (board, id, Picture { image, size: taken.size, painted: channel::bounded(1).0 }));
            }
        }
    }

    /// Forgets the pictures of tiles that the board has no more.
    pub(super) fn forget(&mut self, scene: &Scene, window: &mut Window) {
        self.last.retain(|(board, id, picture)| {
            let kept = *board != self.board || scene.object(id).is_some();
            if !kept {
                drop(window.drop_image(picture.image.clone()));
            }
            kept
        });
    }

    /// Tells the pages how large their tiles are, once those stay as they are.
    fn reshape(&mut self, cx: &mut Context<Viewer>) {
        self.reshaping = Some(cx.spawn(async move |viewer, cx| {
            cx.background_executor().timer(RESHAPE).await;
            let _ = viewer.update(cx, |viewer, _| {
                let browsers = &mut viewer.browsers;
                let (Some(host), Some(board)) = (&browsers.host, &browsers.place) else { return };
                for job in browsers.jobs[OWN..].iter_mut().flatten().filter(|job| job.told != job.shape) {
                    job.told = job.shape;
                    if let Some(shape) = job.shape {
                        host.reshape(board, &job.id, shape);
                    }
                }
            });
        }));
    }

    /// Shows a page that this app draws.
    fn draw(
        &mut self, slot: usize, object: &BoardObject, shape: Shape, window: &mut Window, cx: &mut Context<Viewer>,
    ) {
        let (Some(host), Some(board), Some(tile)) = (self.host.clone(), self.place.clone(), Tile::of(object)) else { return };
        let id = object.id.clone();
        let Opening { input, sender, output, shown, finish, .. } = self.occupy(slot, object);
        // In the midst of a zoom in it is sharp for where that ends, and for where it is once the zoom rests.
        let first = Shape { density: shape.density.max(object.content_zoom * f64::from(window.scale_factor())), ..shape };
        let job = self.jobs[slot].as_mut().unwrap();
        (job.shape, job.told) = (Some(shape), Some(first));
        job.page.url = Some(tile.url.clone()).filter(|url| !url.is_empty());
        let (trouble, troubles) = channel::bounded(1);
        cx.background_executor().spawn({
            let id = id.clone();
            async move {
                if let Err(failure) = host.show((board, id), tile, first, input, sender, output.clone()).await {
                    let _ = trouble.try_send(failure.message);
                }
                output.close();
                drop(finish);
            }
        }).detach();
        self.watch(slot, shown, move |viewer, _| {
            if let Ok(message) = troubles.try_recv() {
                viewer.browsers.troubles.insert(id, message.into());
            }
        }, window, cx);
    }

    fn start(
        &mut self,
        slot: usize,
        board: &str,
        object: &BoardObject,
        scale: f64,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) {
        let Some(link) = self.link.clone() else {
            return;
        };
        let board = board.to_owned();
        let id = object.id.clone();
        let Opening { input, sender, output, shown, finish, .. } = self.occupy(slot, object);
        let connections = self.connections.clone();
        cx.background_executor()
            .spawn(async move {
                connections.stream(&link, Request { board, tile: id, scale, input, sender, output, finish }).await;
            })
            .detach();
        self.watch(slot, shown, |_, _| {}, window, cx);
        self.unloaded.remove(&object.id);
        expect(object.id.clone(), cx);
    }

    pub(super) fn occupy(&mut self, slot: usize, object: &BoardObject) -> Opening {
        let (sender, input) = channel::bounded(INPUTS);
        let (output, shown) = channel::bounded(DIALOGS);
        let (finish, done) = channel::bounded::<()>(1);
        self.next += 1;
        self.jobs[slot] = Some(Job {
            ticket: self.next,
            board: self.board,
            id: object.id.clone(),
            drawer: object.drawing_machine.clone(),
            opening: (slot < STREAMS).then(Instant::now),
            input: Some(sender.clone()),
            picture: None,
            early: None,
            notice: None,
            page: PageState::default(),
            scroll_gestures: (LOCAL..OWN).contains(&slot),
            shape: None,
            told: None,
            caret: None,
            cursor: CursorStyle::Arrow,
            held: None,
            done,
        });
        Opening { ticket: self.next, input, sender, output, shown, finish }
    }

    /// Shows what the worker of `slot` sends until it ends. `ended` runs before its last picture goes.
    pub(super) fn watch(
        &self,
        slot: usize,
        outputs: Receiver<Output>,
        ended: impl FnOnce(&mut Viewer, &mut Window) + 'static,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) {
        let done = self.jobs[slot].as_ref().unwrap().done.clone();
        cx.spawn_in(window, async move |viewer, cx| {
            while let Ok(output) = outputs.recv().await {
                if viewer
                    .update_in(cx, |viewer, window, cx| {
                        viewer.browser_output(slot, output, window, cx);
                    })
                    .is_err()
                {
                    return;
                }
            }
            let Ok(id) = viewer.update_in(cx, |viewer, window, cx| {
                ended(viewer, window);
                let browsers = &mut viewer.browsers;
                let job = browsers.jobs[slot].as_mut().unwrap();
                let id = job.id.clone();
                let own = (LOCAL..OWN).contains(&slot);
                let shown = if own { job.clear_picture(window) } else { job.set_aside(&mut browsers.last, window) };
                if !own && job.input.is_some() {
                    let silent = job.is_silent() && !viewer.late;
                    browsers.failed.insert(std::mem::take(&mut job.id), (job.drawer.take(), silent));
                }
                let ticket = job.ticket;
                let notice = job.notice.is_some();
                job.cancel();
                browsers.let_go();
                let dialog = browsers.close_dialogs(ticket, None);
                if dialog {
                    viewer.sync_browser_dialog(window, cx);
                }
                if shown || dialog || notice {
                    viewer.kept.redraw_tile(&id, cx);
                }
                id
            }) else {
                return;
            };
            let _ = done.recv().await;
            let _ = viewer.update_in(cx, |viewer, _, cx| {
                viewer.browsers.jobs[slot] = None;
                if viewer.browsers.scope.is_some() {
                    viewer.kept.redraw_tile(&id, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        self.file_drag = None;
        let jobs = self.jobs.each_mut().map(|job| {
            job.as_mut().map(|job| {
                job.cancel();
                job.done.clone()
            })
        });
        self.dialogs.clear();
        let host = self.host.as_ref().map(BrowserHost::stop);
        let connections = self.connections.clone();
        async move {
            for done in jobs.into_iter().flatten() {
                let _ = done.recv().await;
            }
            connections.end().await;
            if let Some(host) = host {
                host.await;
            }
        }
    }

    /// A slot for the viewer's own page.
    pub(super) fn local_slot(&self) -> Option<usize> {
        (LOCAL..OWN).find(|slot| self.jobs[*slot].is_none())
    }

    /// Shows `picture` where the page of `slot` will be, so that a click there is already the page's.
    pub(super) fn show_early(&mut self, slot: usize, picture: Picture) {
        if let Some(job) = &mut self.jobs[slot] {
            job.picture = Some(picture);
        }
    }

    /// What the page of the tile `id` last showed, if it is still ending. The slot then no longer
    /// stands for the tile, whose page opens again.
    pub(super) fn retire(&mut self, id: &str) -> Option<Picture> {
        let job = self.jobs[LOCAL..OWN].iter_mut().flatten().find(|job| job.id == id)?;
        job.id.clear();
        job.picture.take()
    }

    /// Ends the viewer's own page of `ticket`. Its last picture stays until its still is there.
    pub(super) fn end_local(&mut self, ticket: u64) {
        // It may have ended by itself, and only be told of here.
        self.let_go();
        if self.typing == Some(ticket) {
            self.blur();
        }
        if let Some(input) = self.active(ticket).and_then(|job| job.input.as_ref()) {
            input.close();
        }
    }

    /// Whether the user can still use the viewer's own page of `ticket`.
    pub(super) fn uses_local(&self, ticket: u64) -> bool {
        self.is_local(ticket) && self.active(ticket).is_some()
    }

    /// Takes the page from the user without their doing. They may not have seen it, so the keys that
    /// they type for the viewer's own are nobody's until they click or press Esc.
    pub(super) fn suspend(&mut self) {
        let stray = self.stray || self.typing.is_some_and(|ticket| self.is_local(ticket));
        self.blur();
        self.stray = stray;
    }

    /// Lets go of the page that the user types into, if it has ended.
    fn let_go(&mut self) {
        if self.typing.is_some_and(|ticket| self.active(ticket).is_none()) {
            self.suspend();
        }
    }

    /// Whether a key was for the viewer's own page, which ended under the user's typing.
    fn stray(&mut self, key: &str) -> bool {
        self.let_go();
        let stray = self.stray;
        self.stray = stray && key != "escape";
        stray
    }

    pub(super) fn is_local(&self, ticket: u64) -> bool {
        self.jobs[LOCAL..OWN].iter().flatten().any(|job| job.ticket == ticket)
    }

    /// Whether the keys go to the page of `ticket`, or did until the user selected something else.
    pub(super) fn holds_keys(&self, ticket: u64) -> bool {
        self.typing == Some(ticket)
    }

    /// Whether this app draws the page of `ticket`.
    fn is_own(&self, ticket: u64) -> bool {
        self.jobs[OWN..].iter().flatten().any(|job| job.ticket == ticket)
    }

    /// What the page's own controls say of the page that `object` shows.
    pub(super) fn page(&self, object: &BoardObject) -> Option<&PageState> {
        let Some(job) = self.jobs.iter().flatten().find(|job| job.shows(object) && job.active()) else {
            return self.unloaded(object);
        };
        (job.shape.is_some() || job.picture.is_some()).then_some(&job.page)
    }

    fn unloaded(&self, object: &BoardObject) -> Option<&PageState> {
        self.unloaded.get(&object.id).filter(|(drawer, _)| *drawer == object.drawing_machine).map(|(_, page)| page)
    }

    /// Whether this app draws the page of the tile `object`.
    pub(super) fn draws(&self, object: &BoardObject) -> bool {
        self.host.as_ref().is_some_and(|host| host.draws(object.drawing_machine.as_deref()))
    }

    /// Has the page of a tile that this app draws go somewhere. False if another one draws it.
    pub(super) fn go(&mut self, object: &BoardObject, go: Go) -> bool {
        let (Some(host), Some(place)) = (&self.host, &self.place) else { return false };
        if !host.draws(object.drawing_machine.as_deref()) {
            return false;
        }
        host.go(place, &object.id, go);
        // One that did not load is loaded again.
        self.failed.remove(&object.id);
        self.troubles.remove(&object.id);
        true
    }

    /// Loads the page of `object` again if this app draws it. False while it still loads, as it may have read some of its
    /// files before they changed.
    pub(super) fn load_again(&mut self, object: &BoardObject) -> bool {
        if self.page(object).is_some_and(|page| page.loading) {
            return false;
        }
        self.go(object, Go::Reload);
        true
    }

    /// Whether the page of a tile that this app draws has been there since before `saved`.
    pub(super) fn loaded_before(&self, object: &BoardObject, saved: SystemTime) -> bool {
        self.host.as_ref().zip(self.place.as_ref()).is_some_and(|(host, place)| host.loaded_before(place, &object.id, saved))
    }

    /// Stops the page that `object` shows from loading, wherever it runs.
    pub(super) fn halt(&self, object: &BoardObject) {
        self.command(object, "stop");
    }

    fn command(&self, object: &BoardObject, name: &str) {
        if let Some(job) = self.jobs.iter().flatten().find(|job| job.shows(object)) {
            self.send(job.ticket, json!({"kind":"command", "name":name}));
        }
    }

    /// The machine that draws the tile `object` is not there: its name, or none if there is no such
    /// machine.
    fn away<'a>(&self, object: &'a BoardObject) -> Option<Option<&'a str>> {
        let machine = object.drawing_machine.as_deref();
        let there = machine.is_some_and(|machine| self.drawers.iter().any(|drawer| drawer.identity == machine));
        let own = self.host.as_ref().is_some_and(|host| host.draws(machine));
        (self.drawers_known && !there && !own).then(|| object.page.as_ref()?.drawer.as_deref().filter(|_| machine.is_some()))
    }

    /// Whether the machine that draws the page of `object` is attached, and has not opened it for a while.
    fn silent(&self, object: &BoardObject) -> bool {
        self.jobs[..STREAMS].iter().flatten()
            .any(|job| job.shows(object) && job.is_silent())
            || self.gave_up(object) && self.failed[&object.id].1
    }

    /// The name of the machine that draws the page of `object`, if that is another one.
    pub(super) fn elsewhere<'a>(&self, object: &'a BoardObject) -> Option<&'a str> {
        let machine = object.drawing_machine.as_deref().filter(|machine| self.host.as_ref().is_some_and(|host| host.leaves(machine)))?;
        let host = object.page.as_ref()?.drawer.as_deref().filter(|host| !host.is_empty()).unwrap_or(machine);
        host.split('.').next()
    }

    pub(super) fn own(&self) -> Option<Own> {
        let own = self.host.as_ref()?.own()?;
        // Without `serveAgents`, nobody else would see the page or drive it.
        Some(Own { draws: own.draws && self.reaches(&own.machine.id), ..own })
    }

    /// The apps attached to the board that draw pages, if its host tells.
    pub(super) fn attached(&self) -> Option<&[Drawer]> {
        self.drawers_known.then_some(&self.drawers)
    }

    /// Whether `machine` can take over a page now.
    pub(super) fn reaches(&self, machine: &str) -> bool {
        self.drawers.iter().any(|drawer| drawer.identity == machine)
    }

    pub(super) fn typed_into(&self, id: &str) -> bool {
        self.written.borrow().contains(id)
    }

    pub(super) fn forget_trouble(&mut self, id: &str) {
        self.troubles.remove(id);
    }

    /// Asks the machine that draws the page of `object`, on the board in its `opening`, where the page is and what is
    /// in it. None: it is away, or does not answer.
    pub(super) fn look(
        &self, object: &BoardObject, opening: Option<&str>,
    ) -> impl Future<Output = Result<Option<PageLook>, SharedString>> + Send + use<> {
        let (id, opening) = (object.id.clone(), opening.map(str::to_owned));
        let place = self.place.clone().filter(|_| object.drawing_machine.is_some() && self.away(object).is_none());
        let own = self.host.clone().filter(|_| self.draws(object));
        // An app from before this one does not tell of its windows.
        let opened = self.popup_openers.values().any(|opener| *opener == id);
        async move {
            let Some(place) = place else { return Ok(None) };
            if let Some(host) = own {
                return Ok(host.look(&place, &id, draws_on::LEFT).await);
            }
            let look = browser_look(place.link(), place.board(), opening.as_deref(), &id, draws_on::LEFT);
            let seen = draws_on::heard(within(draws_on::ANSWERS, look).await)?;
            Ok(seen.map(|seen| PageLook { opened: seen.opened.or(opened.then_some(true)), ..seen }))
        }
    }

    /// The `drawingMachine` of a tile that is made here, if its page can run here.
    pub(super) fn machine(&self) -> Option<Value> {
        self.host.as_ref()?.machine()
    }

    pub(super) fn type_in(&mut self, ticket: u64) {
        self.typing = Some(ticket);
        self.send(ticket, json!({"kind":"focus", "on":true}));
    }

    fn active(&self, ticket: u64) -> Option<&Job> {
        self.jobs
            .iter()
            .flatten()
            .find(|job| job.ticket == ticket && job.active())
    }

    fn prune_dialogs(&mut self) -> bool {
        let changed = self.dialogs.front().is_some_and(|dialog| self.active(dialog.ticket).is_none());
        self.dialogs.retain(|dialog| self.jobs.iter().flatten().any(|job| {
            job.ticket == dialog.ticket && job.active()
        }));
        changed
    }

    fn close_dialogs(&mut self, ticket: u64, id: Option<&str>) -> bool {
        let showing = self.dialogs.front().is_some_and(|dialog| {
            dialog.ticket == ticket && id.is_none_or(|id| dialog.id == id)
        });
        self.dialogs.retain(|dialog| dialog.ticket != ticket || id.is_some_and(|id| dialog.id != id));
        showing
    }

    pub(super) fn dialog(&self) -> Option<&PageDialog> {
        self.dialogs.front().filter(|dialog| self.active(dialog.ticket).is_some())
    }

    pub(super) fn dialog_mut(&mut self) -> Option<&mut PageDialog> {
        self.dialog()?;
        self.dialogs.front_mut()
    }

    pub(super) fn pop_dialog(&mut self) -> Option<PageDialog> {
        self.dialog()?;
        self.dialogs.pop_front()
    }

    pub(super) fn set_notice(&mut self, ticket: u64, line: String) -> bool {
        self.set_tile_notice(ticket, TileNotice { line: line.into(), folder: None })
    }

    fn set_tile_notice(&mut self, ticket: u64, notice: TileNotice) -> bool {
        let Some(job) = self.jobs.iter_mut().flatten().find(|job| job.ticket == ticket && job.active()) else {
            return false;
        };
        if job.notice.as_ref() == Some(&notice) {
            return false;
        }
        job.notice = Some(notice);
        true
    }

    fn clear_notice(&mut self, ticket: u64) -> bool {
        self.jobs.iter_mut().flatten().find(|job| job.ticket == ticket)
            .is_some_and(|job| job.notice.take().is_some())
    }

    fn notice(&self, object: &BoardObject) -> Option<(u64, &TileNotice)> {
        let job = self.jobs.iter().flatten().find(|job| job.shows(object) && job.active())?;
        Some((job.ticket, job.notice.as_ref()?))
    }

    fn host_label(&self) -> &str {
        if let Some(Link::Relay(relay)) = &self.link
            && let Some((target, _)) = relay.ssh_endpoint()
        {
            return target.rsplit_once('@').map_or(target, |(_, host)| host);
        }
        "the host"
    }

    fn picture(&self, object: &BoardObject) -> Option<(&Job, &Picture)> {
        let job = self.jobs.iter().flatten().find(|job| job.shows(object))?;
        Some((job, job.picture.as_ref()?))
    }

    /// The page of `object` that is still to come, and the last picture, which its tile shows until then.
    fn awaited(&self, object: &BoardObject) -> Option<(&Job, &Picture)> {
        let job = self.jobs.iter().flatten().find(|job| job.shows(object))?;
        (job.active() && job.picture.is_none() && !job.is_silent()).then_some(())?;
        Some((job, self.last(object)?))
    }

    /// Keeps what the user does in the page of `ticket` from now on until it shows.
    fn hold(&mut self, ticket: u64) {
        let typing = self.typing == Some(ticket);
        if let Some(job) = self.jobs.iter_mut().flatten().find(|job| job.ticket == ticket && job.picture.is_none()) {
            job.held.take_if(|held| held.since.elapsed() >= HOLD || held.inputs.get_mut().is_none());
            job.held.get_or_insert_with(|| {
                // A click in a page that has the keys does not give them to it again, so this does.
                let focus = typing.then(|| Input::Event(json!({"kind":"focus", "on":true})));
                Held { since: Instant::now(), inputs: RefCell::new(Some(focus.into_iter().collect())) }
            });
        }
    }

    /// Gives the page of `ticket` what was held for it. None: that is not for this page, nor are the keys that
    /// the user still types.
    fn release_held(&mut self, ticket: u64, inputs: Option<Vec<Input>>) {
        // A full queue closes the stream. What does not fit behind what already waits there is dropped, all of it.
        let room = |inputs: &Vec<Input>| self.active(ticket).and_then(|job| job.input.as_ref())
            .is_some_and(|input| input.capacity().is_none_or(|most| input.len() + inputs.len() <= most));
        if let Some(inputs) = inputs.filter(room) {
            for input in inputs {
                self.enqueue(ticket, input);
            }
            return;
        }
        self.drag.take_if(|drag| drag.target.ticket == ticket);
        if self.typing == Some(ticket) {
            self.blur();
            self.stray = true;
        }
    }

    /// What the page of `object` last looked like, if it shows here.
    pub(super) fn still(&self, object: &BoardObject) -> Option<&std::sync::Arc<gpui::RenderImage>> {
        Some(&self.picture(object)?.1.image)
    }

    /// Has the page of `object` go on past what it last looked like, which its tile does not paint.
    pub(super) fn draw_on(&self, object: &BoardObject) {
        if let Some((_, picture)) = self.picture(object) {
            let _ = picture.painted.try_send(true);
        }
    }

    /// How many times the size of its tile what the page of `object` last looked like shows.
    pub(super) fn stretch(&self, object: &BoardObject) -> f32 {
        self.picture(object).map(|(_, picture)| picture).or_else(|| self.last(object)).map_or(1., |picture| stretch(object, picture))
    }

    pub(super) fn show_pictures(&mut self, pictures: HashMap<String, Lent>) {
        (self.pictured, self.troubles) = Default::default();
        for (id, (image, trouble)) in pictures {
            self.troubles.extend(trouble.map(|trouble| (id.clone(), trouble)));
            self.pictured.extend(image.map(|image| (id, image)));
        }
    }

    /// The page of `object` in `body`, under a strip as high as `strip`.
    pub(super) fn paint(&self, object: &BoardObject, body: Frame, strip: f64, corner: Pixels) -> Option<Canvas<()>> {
        if let Some(image) = self.pictured.get(&object.id) {
            return Some(image_tiles::paint(image.clone(), body, corner, f32::INFINITY));
        }
        let Some((_, picture)) = self.picture(object) else {
            let picture = self.last(object)?;
            return Some(image_tiles::paint_stretched(picture.image.clone(), body, strip, corner, stretch(object, picture)));
        };
        let painted = picture.painted.clone();
        Some(image_tiles::paint_presented(
            picture.image.clone(),
            body,
            strip,
            corner,
            (f32::INFINITY, stretch(object, picture)),
            move |ok| {
                let _ = painted.try_send(ok);
                painted.close();
            },
        ))
    }

    /// What the pointer looks like over the page of `object`.
    pub(super) fn cursor(&self, object: &BoardObject) -> CursorStyle {
        self.jobs[OWN..].iter().flatten().find(|job| job.shows(object)).map_or(CursorStyle::Arrow, |job| job.cursor)
    }

    fn send(&self, ticket: u64, event: Value) -> bool {
        self.enqueue(ticket, Input::Event(event))
    }

    pub(super) fn enqueue(&self, ticket: u64, event: Input) -> bool {
        let Some(job) = self.active(ticket).filter(|job| job.page.trouble.is_none() || !typed(&event)) else {
            return false;
        };
        let Some(input) = &job.input else { return false };
        let writes = typed(&event);
        if let Some(held) = &job.held
            && (writes || matches!(&event, Input::Event(event) if event["kind"] == "mouse" || event["kind"] == "focus"))
        {
            let mut held = held.inputs.borrow_mut();
            let Some(inputs) = held.as_mut() else { return false };
            // Of a drag, the page gets only where it went last.
            let dragged = inputs.last_mut().filter(|last| matches!((&**last, &event), (Input::Event(last), Input::Event(event))
                if event["action"] == "drag" && last["action"] == "drag" && last["button"] == event["button"]));
            if let Some(last) = dragged {
                *last = event;
            } else if inputs.len() < INPUTS {
                inputs.push(event);
            } else {
                // A press without its release would stay down in the page, so it gets none of this.
                *held = None;
                return false;
            }
            return true;
        }
        match input.try_send(event) {
            Ok(()) => {
                if writes && !self.written.borrow().contains(&job.id) {
                    self.written.borrow_mut().insert(job.id.clone());
                }
                true
            }
            Err(TrySendError::Full(Input::Event(event)))
                if (event["kind"] == "scroll"
                    && event["phase"] != 8 && event["momentum"] != 8
                    && event["phase"] != 16 && event["momentum"] != 16)
                    || (event["kind"] == "mouse" && matches!(event["action"].as_str(), Some("move" | "drag"))) =>
            {
                false
            }
            Err(TrySendError::Full(_)) => {
                // Stopping the stream releases any input the host still holds.
                input.close();
                false
            }
            Err(TrySendError::Closed(_)) => false,
        }
    }

    fn fallback_down(&mut self, ticket: u64, stroke: &Keystroke, event: Value) -> bool {
        let up = page_key_up(stroke, cfg!(target_os = "macos"));
        let sent = self.send(ticket, event);
        if sent && let Some(up) = up {
            self.fallback_releases.insert(stroke.key.clone(), (ticket, up));
        }
        sent
    }

    fn fallback_release(&mut self, typing: Option<u64>, key: &str) {
        if let Some((owner, event)) = self.fallback_releases.remove(key)
            && typing == Some(owner)
        {
            self.send(owner, event);
        }
    }

    fn release_page_keys(&mut self) {
        let mut fallback = std::mem::take(&mut self.fallback_releases);
        for (_, (ticket, up)) in fallback.drain() {
            self.send(ticket, up);
        }
        self.fallback_releases = fallback;

        #[cfg(target_os = "linux")]
        {
            let mut releases = std::mem::take(&mut self.releases);
            for (_, (ticket, up)) in releases.drain() {
                self.send(ticket, up);
            }
            self.releases = releases;
        }
    }

    /// Lets go of what is held in the page of `ticket`, which a message is about to hide.
    fn release_page(&mut self, ticket: u64) {
        if self.typing == Some(ticket) {
            self.compose("", 0, 0);
            self.release_page_keys();
        }
        if self.drag.as_ref().is_some_and(|drag| drag.target.ticket == ticket) {
            self.release_page_drag();
        }
    }

    /// The page of `slot` is as `page` says now.
    fn page_changed(&mut self, slot: usize, page: PageState) {
        let Some(job) = &self.jobs[slot] else { return };
        let ticket = job.ticket;
        if page.loading && !job.page.loading {
            self.written.get_mut().remove(&job.id);
        }
        let again = self.reload.remove(&job.id);
        if page.trouble.is_some() && job.page.trouble.is_none() {
            self.release_page(ticket);
            if again {
                self.send(ticket, json!({"kind":"command", "name":"reload"}));
            }
        }
        let Some(job) = &mut self.jobs[slot] else { return };
        // What was kept was for the page as it looked, not for one that says it is in trouble, and neither is
        // what has just let go of it.
        let held = job.held.take_if(|_| page.trouble.is_some());
        job.page = page;
        if held.is_some() {
            self.release_held(ticket, None);
        }
    }

    fn own_page(&self, ticket: u64) -> Option<Arc<super::browser_host::Live>> {
        if !self.is_own(ticket) { return None; }
        self.host.as_ref()?.live_page(self.place.as_ref()?, &self.active(ticket)?.id)
    }

    pub(super) fn typing_ticket(&self, single: Option<&str>) -> Option<u64> {
        let ticket = self.typing?;
        (self.active(ticket).map(|job| job.id.as_str()) == single && single.is_some())
            .then_some(ticket)
    }

    pub(super) fn typing(&self, single: Option<&str>) -> bool {
        self.typing_ticket(single).is_some()
    }

    pub(super) fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(super) fn focus_ready(&mut self, object: &BoardObject, frame: Frame, zoom: f64) {
        if zoom >= BODY_ZOOM && body(frame, zoom).is_some()
            && let Some((job, _)) = self.picture(object)
            && self.send(job.ticket, json!({"kind":"focus", "on":true}))
        {
            self.typing = Some(job.ticket);
        }
    }

    pub(super) fn resume_typing(&mut self, ticket: u64, single: Option<&str>) {
        if single.is_some() && self.active(ticket).map(|job| job.id.as_str()) == single {
            self.type_in(ticket);
        }
    }

    fn release_page_drag(&mut self) {
        if let Some(Drag { target, button, last, clicks }) = self.drag.take() {
            self.send(target.ticket, target.button(button, "up", last, clicks, Modifiers::default()));
        }
    }

    pub(super) fn blur(&mut self) -> bool {
        self.popup_press = None;
        self.find = None;
        self.stray = false;
        self.fallback_releases.clear();
        #[cfg(target_os = "linux")]
        self.releases.clear();
        self.release_page_drag();
        self.compose("", 0, 0);
        if let Some(ticket) = self.typing.take() {
            // What is kept for a page is not for it any more once the user has left it.
            if let Some(job) = self.jobs.iter_mut().flatten().find(|job| job.ticket == ticket) {
                job.held = None;
            }
            self.send(ticket, json!({"kind":"focus", "on":false}));
            true
        } else {
            false
        }
    }

    /// How long what an input method composes in the page is, in UTF-16.
    pub(super) fn composing(&self) -> usize {
        self.composing
    }

    pub(super) fn composed(&mut self, units: usize, event: Value) {
        let sent = self.typing.is_some_and(|ticket| self.send(ticket, event));
        self.composing = if sent { units } else { 0 };
    }

    /// The pointer is over the page of `over` now. Whether another one heard that it left.
    fn point(&mut self, over: Option<u64>) -> bool {
        let left = std::mem::replace(&mut self.over, over).filter(|left| over != Some(*left));
        // What the pointer was on in the page is not under it any more.
        left.is_some_and(|left| (self.is_local(left) || self.is_own(left))
            && self.send(left, json!({"kind":"mouse", "action":"move", "x":-1, "y":-1, "clicks":1, "mods":0})))
    }

    /// Whether the pointer is over the page of `ticket`.
    pub(super) fn is_over(&self, ticket: u64) -> bool {
        self.over == Some(ticket)
    }

    pub(super) fn begin_wheel(&mut self, target: Target, event: &ScrollEvent, origin: Option<Point<Pixels>>) -> Wheel {
        self.point(Some(target.ticket));
        let gesture = if self.active(target.ticket).is_some_and(|job| job.scroll_gestures) {
            self.next_gesture += 1;
            Some(self.next_gesture)
        } else {
            None
        };
        let precise = matches!(event.delta, ScrollDelta::Pixels(_));
        let position = target.point(xy(origin.unwrap_or(event.position)));
        let mut wheel = Wheel::new(target.ticket, position, gesture, event.modifiers.shift, precise, origin.is_some());
        if precise {
            wheel.scale = [target.size[0] / target.fit.w, target.size[1] / target.fit.h];
        }
        wheel
    }

    pub(super) fn pan_delta(delta: ScrollDelta, shift: bool) -> [f64; 2] {
        let [x, y] = xy(delta.pixel_delta(px(16.)));
        if shift && x == 0. && matches!(delta, ScrollDelta::Lines(_)) { [y, 0.] } else { [x, y] }
    }

    pub(super) fn cancel_wheel(&self, mut wheel: Wheel) {
        if matches!(wheel.phase, Some(WheelPhase::Touch | WheelPhase::Momentum)) {
            self.wheel(&mut wheel, &ScrollEvent {
                delta: ScrollDelta::Pixels(gpui::point(px(0.), px(0.))),
                touch_phase: TouchPhase::Cancelled,
                ..Default::default()
            });
        }
    }

    pub(super) fn scroll(&mut self, wheel: &mut Wheel, event: &ScrollEvent, cx: &mut Context<Viewer>) {
        if self.wheel(wheel, event) && self.clear_notice(wheel.ticket) {
            cx.notify();
        }
    }

    fn wheel(&self, wheel: &mut Wheel, event: &ScrollEvent) -> bool {
        let delta = xy(event.delta.pixel_delta(px(1.)));
        let moving = delta != [0.; 2];
        let mut ending = None;
        let precise = wheel.phase.is_some();
        let (phase, momentum) = if let Some(phase) = &mut wheel.phase {
            use WheelPhase::*;
            match (event.touch_phase, &*phase) {
                (_, Finished) => return false,
                (_, Starting) if !moving => return false,
                (TouchPhase::Started | TouchPhase::Moved, Starting) => {
                    *phase = Touch;
                    (1, 0)
                }
                (TouchPhase::Moved, Released) => {
                    *phase = Momentum;
                    (0, 1)
                }
                (TouchPhase::Moved, Momentum) => (0, 4),
                (TouchPhase::Moved, Touch) => (4, 0),
                (TouchPhase::Ended, previous) => {
                    let (motion, end, next) = match previous {
                        Momentum => ((0, 4), (0, 8), Finished),
                        Starting => ((1, 0), (8, 0), Released),
                        Touch | Released => ((4, 0), (8, 0), Released),
                        Finished => unreachable!(),
                    };
                    ending = Some((motion, next));
                    end
                }
                (TouchPhase::Cancelled, Momentum) => (0, 16),
                (TouchPhase::Cancelled, _) => (16, 0),
                (TouchPhase::Started, _) => (1, 0),
            }
        } else if moving {
            (0, 0)
        } else {
            return false;
        };
        if wheel.gesture.is_some() && moving && event.touch_phase != TouchPhase::Cancelled {
            let [x, y] = Self::pan_delta(event.delta, wheel.shift);
            wheel.pending_pan[0] += x;
            wheel.pending_pan[1] += y;
        }
        let [x, y] = wheel.point;
        let mods = mods(event.modifiers);
        let sample = |[dx, dy]: [f64; 2], (phase, momentum)| {
            let (dx, dy) = (dx * wheel.scale[0], dy * wheel.scale[1]);
            // Horizontal input is wheel motion, never a Back/Forward command.
            let mut input = json!({"kind":"scroll", "x":x, "y":y, "dx":dx, "dy":dy,
                "precise":precise, "phase":phase, "momentum":momentum, "mods":mods});
            if let Some(gesture) = wheel.gesture {
                input["gesture"] = gesture.into();
            }
            input
        };
        let input = match &ending {
            Some((motion, _)) if moving => Input::ScrollEnd([
                sample(delta, *motion),
                sample([0.; 2], (phase, momentum)),
            ]),
            _ => Input::Event(sample(delta, (phase, momentum))),
        };
        let sent = self.enqueue(wheel.ticket, input);
        if sent && let Some((_, next)) = ending {
            wheel.phase = Some(next);
        }
        sent && moving
    }
}

impl Viewer {
    pub(super) fn browser_output(&mut self, slot: usize, output: Output, window: &mut Window, cx: &mut Context<Self>) {
        let job = self.browsers.jobs[slot].as_mut().unwrap();
        if !job.active() {
            return;
        }
        let ticket = job.ticket;
        match output {
            Output::Picture(picture) if !picture.painted.is_closed() => {
                if (LOCAL..OWN).contains(&slot) {
                    job.clear_picture(window);
                    job.picture = Some(picture);
                    return self.redraw(cx);
                }
                if job.picture.is_some() {
                    // The stream said right after the picture before this one if its page had not loaded.
                    self.browsers.reload.remove(&job.id);
                }
                let since = job.early.take().and_then(|(_, since)| since);
                job.early = Some((picture, since));
                self.browser_arrives(slot, window, cx);
            }
            Output::Picture(_) => {}
            Output::ScrollGestures(supported) => {
                job.scroll_gestures = supported;
                // The first that comes of a page that the other machine has opened.
                if job.opening.take().is_some_and(|since| since.elapsed() >= SILENT) {
                    self.redraw(cx);
                }
            }
            Output::ScrollUnhandled(gesture) if job.scroll_gestures => {
                if self.scene.as_ref().and_then(|scene| scene.object(&job.id)).is_some_and(|object| job.shows(object))
                    && matches!(self.availability, super::Availability::Live)
                {
                    self.browser_scroll_unhandled(ticket, gesture, cx);
                }
            }
            Output::ScrollUnhandled(_) => {}
            Output::Notice(notice) => {
                let own = self.browsers.is_own(ticket);
                let line = notice.line((!own).then(|| self.browsers.host_label())).into();
                let folder = notice.folder.filter(|_| own);
                if self.browsers.set_tile_notice(ticket, TileNotice { line, folder }) {
                    cx.notify();
                }
            }
            Output::Dialog(dialog) => {
                if self.browsers.prune_dialogs() {
                    self.sync_browser_dialog(window, cx);
                    cx.notify();
                }
                let dialogs = &mut self.browsers.dialogs;
                if dialogs.iter().any(|d| d.ticket == ticket && d.id == dialog.id) {
                    return;
                }
                if dialogs.len() == DIALOGS || matches!(&dialog.kind, DialogKind::Prompt(text) if text.len() > PROMPT_BYTES) {
                    self.browsers.enqueue(ticket, Input::Answer(Answer { dialog: dialog.id, value: AnswerValue::Cancel }));
                    return;
                }
                let showing = dialogs.is_empty();
                dialogs.push_back(PageDialog::new(ticket, dialog, self.answering.stretch()));
                if showing {
                    self.drag = None;
                    self.space_down = false;
                    self.browsers.release_page_drag();
                    self.browsers.release_page_keys();
                    self.latch_key();
                    self.keyboard.focus(window, cx);
                    cx.notify();
                }
                self.sync_browser_dialog(window, cx);
            }
            Output::DialogClosed(id) => {
                if self.browsers.close_dialogs(ticket, Some(&id)) {
                    self.sync_browser_dialog(window, cx);
                    cx.notify();
                }
            }
            Output::DialogAnswered { id, outcome } => {
                self.browser_dialog_answered(ticket, &id, outcome, window, cx);
            }
            Output::Page(page) => {
                if job.page != page {
                    self.browsers.page_changed(slot, page);
                    self.browser_arrives(slot, window, cx);
                    self.browsers.keep(slot);
                    cx.notify();
                }
            }
            Output::PastePrimary(document) => {
                if self.browser_typing(window) == Some(ticket) {
                    let text = crate::clipboard::primary(cx);
                    let formats = crate::clipboard::page_formats(cx, true);
                    self.browsers.enqueue(ticket, Input::PastePrimary {
                        document,
                        read: Box::pin(async move {
                            let mut clip = formats.await;
                            clip.text = text.await;
                            Some(clip)
                        }),
                    });
                }
            }
            Output::Caret(caret) => {
                job.caret = Some(caret);
                window.invalidate_character_coordinates();
            }
            Output::Cursor(cursor) => {
                let cursor = pointer(&cursor);
                if job.cursor != cursor {
                    job.cursor = cursor;
                    cx.notify();
                }
            }
            Output::Menu => {
                if let Some(event) = self.browsers.pressed.take()
                    && self.browsers.typing == Some(ticket)
                {
                    self.browsers.release_page_drag();
                    self.context_press(&event, window, cx);
                }
            }
        }
    }

    /// Shows what the page of `slot` looks like now, but its last picture until it has more to show
    /// than that: an empty page while it loads would be a flash.
    fn browser_arrives(&mut self, slot: usize, window: &mut Window, cx: &mut Context<Self>) {
        let browsers = &mut self.browsers;
        let Some(job) = &mut browsers.jobs[slot] else { return };
        let Some((picture, since)) = &mut job.early else { return };
        let last = browsers.last.iter().position(|(board, id, _)| job.picture.is_none() && *board == job.board && *id == job.id);
        if last.is_none() && job.picture.is_none() && job.page.blank && job.page.loading {
            // Let capture continue, but never promote a frame we hid before the document committed.
            let _ = picture.painted.try_send(true);
            job.early = None;
            return;
        }
        if last.is_some() {
            let empty = undrawn(&picture.image);
            // The page draws on meanwhile.
            let _ = picture.painted.try_send(true);
            // Nothing more comes of one that did not load.
            let comes = job.page.trouble.is_none();
            if comes && empty && job.page.loading {
                return;
            }
            let ticket = job.ticket;
            let new = since.is_none();
            if comes && (empty || job.page.loading) && since.get_or_insert_with(Instant::now).elapsed() < LATE {
                if new {
                    cx.spawn_in(window, async move |viewer, cx| {
                        cx.background_executor().timer(LATE).await;
                        let _ = viewer.update_in(cx, |viewer, window, cx| {
                            if viewer.browsers.jobs[slot].as_ref().is_some_and(|job| job.ticket == ticket) {
                                viewer.browser_arrives(slot, window, cx);
                            }
                        });
                    }).detach();
                }
                return;
            }
        }
        let picture = job.early.take().map(|(picture, _)| picture);
        let ticket = job.ticket;
        let held = job.held.take().map(|held| {
            let (old, new) = (&browsers.last.get(last?)?.2, picture.as_ref()?);
            held.release(old, new).filter(|_| job.page.trouble.is_none())
        });
        job.clear_picture(window);
        job.picture = picture;
        if let Some(at) = last {
            drop(window.drop_image(browsers.last.remove(at).2.image));
        }
        browsers.keep(slot);
        if let Some(inputs) = held {
            browsers.release_held(ticket, inputs);
        }
        self.redraw(cx);
    }

    /// Starts to draw the pages of the tiles that name this app, and does what they ask of it.
    pub(super) fn start_browser_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (host, asks) = BrowserHost::new(self.agent_calls.identity(), super::browser_host::data_dir());
        self.agent_calls.add(std::sync::Arc::new(host.clone()));
        self.browsers.host = Some(host);
        cx.spawn_in(window, async move |viewer, cx| {
            while let Ok(ask) = asks.recv().await {
                if viewer.update_in(cx, |viewer, window, cx| viewer.browser_ask(ask, window, cx)).is_err() {
                    return;
                }
            }
        }).detach();
    }

    fn browser_ask(&mut self, ask: Ask, window: &mut Window, cx: &mut Context<Self>) {
        match ask {
            Ask::Clip(clip) => crate::clipboard::write_page(cx, clip).detach(),
            Ask::Primary(text) => crate::clipboard::write_primary(cx, text),
            Ask::Open(url) => cx.open_url(&url),
            // The board tells of the tile in its own time.
            Ask::Reveal { board, tile } => self.browsers.revealing = Some(Revealing { board, tile, agent: None }),
            Ask::Return { board, closed, opener } => {
                if self.browsers.place.as_ref() == Some(&board) && self.selection.single() == Some(&closed) {
                    self.browsers.revealing = Some(Revealing { board, tile: opener, agent: None });
                }
            }
        }
        self.reveal_browser(window, cx);
    }

    /// Brings `tile`, which an agent opened from `source`, into view.
    pub(super) fn reveal_opened(
        &mut self, board: BoardKey, tile: String, source: Option<String>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        self.browsers.revealing = Some(Revealing { board, tile, agent: Some(source) });
        self.reveal_browser(window, cx);
    }

    fn remember_popup_press(&mut self, ticket: u64, modifiers: Modifiers) {
        // The drawer can interpret Ctrl or Command as open aside, which must not change focus.
        self.browsers.popup_press = (!modifiers.control && !modifiers.platform
            && self.browsers.jobs[..LOCAL].iter().flatten().any(|job| job.ticket == ticket))
            .then(|| PopupPress { ticket, camera: self.camera, at: Instant::now() });
    }

    fn forget_stale_popup_press(&mut self) {
        self.browsers.popup_press.take_if(|press| press.at.elapsed() >= POPUP_WINDOW
            || self.camera.offset != press.camera.offset || self.camera.zoom() != press.camera.zoom());
    }

    /// Before selection is pruned, see whether a streamed popup opened or closed.
    pub(super) fn follow_streamed_popup(&mut self, scene: &Scene, viewport: Frame) {
        self.forget_stale_popup_press();
        if self.browsers.popup_press.is_none() && self.browsers.popup_openers.is_empty() {
            return;
        }
        let Some(old) = self.scene.as_ref().filter(|old| !scene.closed && old.board == scene.board && old.epoch == scene.epoch) else {
            self.browsers.popup_press = None;
            self.browsers.popup_openers.clear();
            return;
        };
        let openers = &mut self.browsers.popup_openers;
        let returning = self.selection.single().filter(|id| scene.object(id).is_none())
            .and_then(|id| openers.remove(id));
        openers.retain(|popup, opener| scene.object(popup).is_some() && scene.object(opener).is_some());
        if let Some(opener) = returning && let Some(object) = scene.object(&opener) {
            self.focus_browser(opener, object.frame, viewport);
            return;
        }

        let Some(press) = self.browsers.popup_press else { return };
        let Some(id) = self.browsers.active(press.ticket).map(|job| job.id.as_str())
            .filter(|id| self.selection.single() == Some(*id)) else { return };
        let Some(opener) = scene.object(id) else { return };
        let (Some(drawer), Some(page)) = (&opener.drawing_machine, &opener.page) else { return };
        let same_profile = |object: &BoardObject| {
            object.drawing_machine.as_ref() == Some(drawer)
                && object.page.as_ref().is_some_and(|other| other.profile == page.profile)
        };
        // A guess: old drawers put a popup beside its opener but don't put that relationship on the board.
        // Match a new user tile to the last streamed press, not to a bystander's existing picture.
        let mut arrivals = scene.objects.iter().filter(|tile| {
            tile.page.as_ref().is_some_and(|page| page.user_created)
                && same_profile(tile) && old.object(&tile.id).is_none()
        });
        let Some(tile) = arrivals.next() else { return };
        if arrivals.next().is_some() {
            return;
        }
        let distance = popup_distance(tile.frame, opener.frame);
        // Leave room for a diagonal placement, but don't follow a new tile across the board.
        if distance > 2. * super::placement::GAP
            || old.objects.iter().filter(|other| other.id != opener.id && same_profile(other))
                .any(|other| popup_distance(tile.frame, other.frame) <= distance)
        {
            return;
        }
        self.browsers.popup_openers.insert(tile.id.clone(), opener.id.clone());
        self.focus_browser(tile.id.clone(), tile.frame, viewport);
    }

    /// Goes to the tile that a page of the user's opened, or shows the one that an agent did, once the board has it.
    pub(super) fn reveal_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.forget_stale_popup_press();
        let Some(Revealing { board, tile, agent }) = &self.browsers.revealing else { return };
        let Some(scene) = self.scene.as_ref().filter(|_| self.browsers.place.as_ref() == Some(board)) else {
            self.browsers.revealing = None;
            return;
        };
        let Some(object) = scene.object(tile) else { return };
        let frame = object.frame;
        if let Some(source) = agent {
            let source = source.as_ref().and_then(|id| Some(scene.object(id)?.frame));
            self.browsers.revealing = None;
            let view = self.clear_of_chrome(self.viewport(window));
            if let Some(camera) = super::nav_history::glimpse(self.camera, frame, source, view) {
                self.camera = camera;
                cx.notify();
            }
            return;
        }
        let Revealing { tile, .. } = self.browsers.revealing.take().unwrap();
        self.focus_browser(tile, frame, self.viewport(window));
        cx.notify();
    }

    fn focus_browser(&mut self, tile: String, frame: Frame, viewport: Frame) {
        self.browsers.release_page_keys();
        self.browsers.blur();
        self.selection.select(&tile);
        self.reconcile_group_selection();
        let shown = self.camera.screen_frame(frame);
        // No further than it must, so that the user sees where the page came from.
        let nearer = |at: f64, side: f64, start: f64, room: f64| {
            const EDGE: f64 = 24.;
            let (least, most) = (start + EDGE - at, start + room - EDGE - at - side);
            if least > most { least } else { 0_f64.clamp(least, most) }
        };
        self.camera.pan([nearer(shown.x, shown.w, viewport.x, viewport.w), nearer(shown.y, shown.h, viewport.y, viewport.h)]);
        self.attention.focus_tile = Some(tile);
    }

    /// The board's host stands still, or goes on. What it was late with says nothing of the machines behind it:
    /// each has its time to open a page from here on.
    pub(super) fn host_is_late(&mut self, late: bool, cx: &mut Context<Self>) {
        self.late = late;
        for job in self.browsers.jobs[..STREAMS].iter_mut().flatten().filter(|job| job.opening.is_some()) {
            job.opening = Some(Instant::now());
            self.kept.redraw_tile(&job.id, cx);
            expect(job.id.clone(), cx);
        }
        cx.notify();
    }

    /// Why a browser tile shows no page, and what the user can do about it.
    pub(super) fn browser_trouble(&self, object: &BoardObject) -> Option<Notice> {
        if let Some((page, reason)) = self.browsers.page(object).and_then(|page| Some((page, page.trouble.as_ref()?))) {
            let url = page.url.as_deref().unwrap_or_default();
            let file = url.strip_prefix("file:");
            let mut says = match file {
                Some(path) => format!("Can't open {}", path.rsplit('/').next().unwrap_or_default()),
                None => format!("Can't reach {}", server_of(url)),
            };
            // The user may well have a server at the same address here.
            if (file.is_some() || is_served_here(url)) && !self.browsers.draws(object)
                && let Some(drawer) = object.page.as_ref().and_then(|page| page.drawer.as_deref())
            {
                says += &format!(" on {drawer}");
            }
            let notice = Notice::broken(says).about((!reason.is_empty()).then(|| sentence(reason)));
            return Some(if reason == ELSEWHERE { notice } else { notice.retry() });
        }
        if self.browsers.pictured.contains_key(&object.id) || self.browsers.picture(object).is_some()
            || !matches!(self.availability, super::Availability::Live)
        {
            return None;
        }
        let away = self.browsers.away(object);
        let trouble = self.browsers.troubles.get(&object.id).cloned();
        let notice = match (trouble, away) {
            (Some(_), _) | (None, Some(None)) if !*INSTALLED => Notice::broken(NEEDS_BROWSER).about(Some(INSTALL)),
            (Some(trouble), _) => Notice::broken(sentence(&trouble)).retry(),
            (None, Some(name)) => {
                let theirs = !self.connection.local() && object.page.as_deref().is_some_and(|page| page.url.starts_with("file:"));
                let about = if theirs { Some(sentence(ELSEWHERE)) } else { (!*INSTALLED).then(|| INSTALL.into()) };
                match name {
                    Some(name) => Notice::empty(format!("{name} offline")).about(about).retry(),
                    None => Notice::empty("No machine draws this").about(about),
                }
            }
            (None, None) if self.browsers.silent(object) && !self.late => {
                Notice::broken(format!("{} does not answer", self.browsers.elsewhere(object).unwrap_or("The other machine"))).retry()
            }
            (None, None) if self.browsers.gave_up(object) => Notice::broken("Page unavailable").retry(),
            (None, None) => return None,
        };
        let here = self.can_draw_here(object).then_some(DRAW_HERE);
        Some(notice.also(here).over(self.browsers.last(object).is_some()))
    }

    /// Where the caret of the page that the user types into is, or else the page.
    pub(super) fn browser_caret(&self, ticket: u64) -> Option<gpui::Bounds<gpui::Pixels>> {
        let target = self.current_target(ticket)?;
        let caret = self.browsers.active(ticket)?.caret;
        let scale = target.fit.w / target.size[0];
        let [x, y, w, h] = caret.map_or([0., 0., 0., 0.], |caret| caret.map(|side| side * scale));
        Some(gpui::Bounds {
            origin: gpui::point(super::pixels(target.fit.x + x), super::pixels(target.fit.y + y)),
            size: gpui::size(super::pixels(w), super::pixels(h)),
        })
    }

    pub(super) fn browser_prompt(&self, object: &BoardObject, zoom: f64, cx: &Context<Self>) -> Option<gpui::Div> {
        let dialog = self.browsers.dialog().filter(|dialog| dialog.in_tile())?;
        self.browsers.active(dialog.ticket).filter(|job| job.shows(object))?;
        dialog.tile_prompt(zoom, cx)
    }

    pub(super) fn browser_select(&self, window: &Window, cx: &Context<Self>) -> Option<gpui::Div> {
        let dialog = self.browsers.dialog()?;
        let anchor = dialog.select_anchor()?;
        let target = self.current_target(dialog.ticket)?;
        let anchor = anchor.and_then(|sides| {
            let [x, y, w, h] = sides.map(f64::from);
            target.shown(Frame { x, y, w, h })
        }).unwrap_or_else(|| {
            let point = xy(window.mouse_position());
            let [x, y] = if target.fit.contains(point) { point } else { [target.fit.x, target.fit.y] };
            Frame { x, y, w: 0., h: 0. }
        });
        dialog.select_layer(anchor, self.camera.zoom(), self.chrome_text(), window, cx)
    }

    pub(super) fn browser_notice(&self, object: &BoardObject, zoom: f64, cx: &Context<Self>) -> Option<gpui::Div> {
        let (ticket, notice) = self.browsers.notice(object)?;
        let zoom = zoom as f32;
        let px = |length: f32| px(length * zoom);
        Some(
            div().absolute().left(px(4.)).right(px(4.)).bottom(px(3.)).h(px(18.))
                .flex().items_center().px(px(4.)).gap(px(4.)).rounded(px(3.)).bg(rgb(PANEL))
                .text_size(px(11.)).line_height(px(16.))
                .child(div().flex_1().min_w_0().truncate().child(ZoomText::new(notice.line.clone(), zoom)))
                .children(notice.folder.as_ref().map(|_| {
                    div().id(("open-download-folder", ticket)).flex_none().px(px(3.)).rounded(px(3.))
                        .cursor_pointer().hover(|button| button.bg(rgb(HIGHLIGHT))).active(|button| button.bg(rgb(HIGHLIGHT)))
                        .child(ZoomText::new("Open Folder", zoom))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            viewer.open_download_folder(ticket, cx);
                        }))
                }))
                .child(
                    div().w(px(16.)).flex_none().text_center().text_color(rgb(MUTED))
                        .cursor_pointer().hover(|button| button.bg(rgb(HIGHLIGHT))).child(ZoomText::new("×", zoom))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            viewer.clear_browser_notice(ticket, cx);
                        })),
                ),
        )
    }

    fn open_download_folder(&mut self, ticket: u64, cx: &mut Context<Self>) {
        if let Some(folder) = self.browsers.active(ticket).and_then(|job| job.notice.as_ref()?.folder.as_ref()) {
            cx.open_with_system(folder);
            self.clear_browser_notice(ticket, cx);
        }
    }

    fn clear_browser_notice(&mut self, ticket: u64, cx: &mut Context<Self>) {
        if self.browsers.clear_notice(ticket) {
            cx.notify();
        }
    }

    pub(super) fn browser_at(&self, position: [f64; 2], in_image: bool) -> Option<Target> {
        self.browser_or_awaited_at(position, in_image, false)
    }

    /// As `browser_at`, and if `awaited` also a page that is still to come, where its last picture shows.
    fn browser_or_awaited_at(&self, position: [f64; 2], in_image: bool, awaited: bool) -> Option<Target> {
        if !matches!(self.availability, super::Availability::Live)
            || !awaited && !self
                .browsers
                .jobs
                .iter()
                .flatten()
                .any(|job| job.picture.is_some())
        {
            return None;
        }
        let scene = self.scene.as_ref()?;
        let moved = self.edits.preview();
        let object = Self::object_at(
            scene,
            self.camera,
            CanvasHit::Select { shapes: false },
            moved,
            position,
            if in_image { self.active_group(scene).map(BoardObject::members) } else { None },
        )?;
        // Its tile does not show the picture of one that did not load.
        let (job, picture) = self.browsers.picture(object)
            .or_else(|| self.browsers.awaited(object).filter(|_| awaited))
            .filter(|(job, _)| job.page.trouble.is_none())?;
        let frame = moved.map_or(object.frame, |moved| moved.shown(object, object.frame));
        let frame = self.camera.screen_frame(frame);
        if in_image
            && self.selection.single() == Some(&object.id)
            && !self.browsers.typing(Some(&object.id))
            && self.edit_scene().is_some()
            && super::Handle::at(frame, position).is_some()
        {
            return None;
        }
        let (body, target) = self.browser_target(job, picture, object, frame)?;
        (if in_image { target.fit } else { body }).contains(position).then_some(target)
    }

    // A desktop drag cannot start Chrome, or send local paths to another drawing machine.
    fn file_drag_target(&self, position: [f64; 2], window: &Window) -> Option<Target> {
        if self.drag.is_some() || self.dialogs().into_iter().any(|open| open)
            || !self.viewport(window).contains(position) || self.over_panel(position, window)
        {
            return None;
        }
        self.browser_at(position, true).filter(|target| self.browsers.is_own(target.ticket))
    }

    fn file_drag_page(&self, ticket: u64) -> Option<Arc<Live>> {
        let job = self.browsers.active(ticket)?;
        self.browsers.host.as_ref()?.live_page(self.browsers.place.as_ref()?, &job.id)
    }

    pub(super) fn browser_file_motion(
        &mut self, motion: &gpui::DragMoveEvent<gpui::ExternalPaths>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        let position = xy(motion.event.position);
        let Some(target) = self.file_drag_target(position, window) else {
            self.browsers.file_drag = None;
            return;
        };
        if !self.browsers.file_drag.as_ref().is_some_and(|(ticket, _)| *ticket == target.ticket) {
            self.browsers.file_drag = self.file_drag_page(target.ticket).map(|live| {
                (target.ticket, FileDrag::new(live, motion.drag(cx).paths()))
            });
        }
        if let Some((_, drag)) = &self.browsers.file_drag {
            drag.over(target.point(position));
        }
    }

    pub(super) fn end_browser_file_drag(&mut self) {
        self.browsers.file_drag = None;
    }

    pub(super) fn browser_file_drop(
        &mut self, position: [f64; 2], paths: &[PathBuf], window: &Window,
    ) -> Option<Receiver<bool>> {
        let drag = self.browsers.file_drag.take();
        let target = self.file_drag_target(position, window)?;
        let drag = if let Some((ticket, drag)) = drag && ticket == target.ticket {
            drag
        } else {
            FileDrag::new(self.file_drag_page(target.ticket)?, paths)
        };
        Some(drag.drop_at(target.point(position)))
    }

    fn browser_frame(&self, object: &BoardObject) -> Frame {
        let frame = self.edits.preview().map_or(object.frame, |moved| moved.shown(object, object.frame));
        self.camera.screen_frame(frame)
    }

    fn browser_target(&self, job: &Job, picture: &Picture, object: &BoardObject, frame: Frame) -> Option<(Frame, Target)> {
        let zoom = self.camera.zoom();
        let body = if zoom < BODY_ZOOM {
            None
        } else if self.browsers.is_local(job.ticket) {
            bodied(frame, zoom).then(|| graph_body(frame, zoom))
        } else {
            body(frame, zoom)
        }?;
        let raster = picture.image.size(0);
        let stretch = f64::from(stretch(object, picture));
        let room = Frame { w: body.w * stretch, h: body.h * stretch, ..body };
        let fit = fit(room, [f64::from(raster.width.0), f64::from(raster.height.0)]);
        Some((body, Target { ticket: job.ticket, fit, size: picture.size }))
    }

    fn captured_target(&self, previous: Target) -> Target {
        self.current_target(previous.ticket).unwrap_or(previous)
    }

    fn current_target(&self, ticket: u64) -> Option<Target> {
        let job = self.browsers.active(ticket)?;
        let object = self.scene.as_ref()?.object(&job.id)?;
        let (_, target) = self.browser_target(job, job.picture.as_ref()?, object, self.browser_frame(object))?;
        Some(target)
    }

    pub(super) fn browser_press(&mut self, event: &MouseDownEvent) -> bool {
        let left = event.button == MouseButton::Left;
        // GPUI can report native swipes as Navigate buttons. Never turn them into page clicks.
        if !left && !matches!(event.button, MouseButton::Right | MouseButton::Middle)
            || self.space_down || self.tool == Tool::Move
        {
            return false;
        }
        let at = xy(event.position);
        let target = (self.tool == Tool::Select && !self.drawer)
            .then(|| self.browser_or_awaited_at(at, true, left && !event.modifiers.shift))
            .flatten();
        if let Some(target) = target {
            self.browsers.hold(target.ticket);
        }
        if let Some(target) = target
            // Shift belongs to the board, but for a click in the page that has the keys. Another
            // machine's page takes the left button alone.
            && if left {
                !event.modifiers.shift || self.browsers.is_own(target.ticket) && self.browsers.typing == Some(target.ticket)
            } else {
                !event.modifiers.shift && self.browsers.is_own(target.ticket)
            }
            && self.browsers.send(
                target.ticket,
                target.button(event.button, "down", at, event.click_count, event.modifiers),
            )
        {
            self.browsers.pressed = (event.button == MouseButton::Right).then(|| event.clone());
            let captured = self.capture_browser_press(target, event.button, at, event.click_count);
            if left {
                self.remember_popup_press(target.ticket, event.modifiers);
            }
            captured
        } else {
            if left {
                self.browsers.blur();
            }
            false
        }
    }

    fn capture_browser_press(&mut self, target: Target, button: MouseButton, at: [f64; 2], clicks: usize) -> bool {
        let Some(job) = self.browsers.active(target.ticket) else {
            return true;
        };
        let html = self.browsers.is_local(target.ticket)
            && self.scene.as_ref().and_then(|scene| scene.object(&job.id)).is_some_and(|object| object.kind == Kind::Html);
        if self.browsers.typing != Some(target.ticket) {
            self.selection.select(&job.id);
            self.browsers.blur();
            if !html {
                self.browsers.type_in(target.ticket);
            }
        } else if html && !self.web.input_focused(target.ticket) {
            self.browsers.blur();
        }
        self.browsers.clear_notice(target.ticket);
        self.drag = None;
        self.browsers.drag = Some(Drag { target, button, last: at, clicks });
        true
    }

    pub(super) fn browser_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.dialogs().into_iter().any(|open| open) {
            return false;
        }
        let at = xy(event.position);
        if let Some(mut drag) = self.browsers.drag.take() {
            let target = self.captured_target(drag.target);
            let (clicks, button) = (drag.clicks, drag.button);
            let action = if event.pressed_button == Some(button) {
                drag.target = target;
                drag.last = at;
                self.browsers.drag = Some(drag);
                "drag"
            } else {
                "up"
            };
            if self.browsers.send(target.ticket, target.button(button, action, at, clicks, event.modifiers))
                && action == "drag"
            {
                self.clear_browser_notice(target.ticket, cx);
            }
            return true;
        }
        let free = self.tool == Tool::Select
            && !event.dragging()
            && self.drag.is_none()
            && !self.space_down
            && !self.drawer
            && self.viewport(window).contains(at);
        let target = if free { self.browser_at(at, true) } else { None };
        if self.browsers.point(target.map(|target| target.ticket)) {
            cx.notify();
        }
        if let Some(target) = target {
            self.browsers
                .send(target.ticket, target.mouse("move", at, 1, event.modifiers));
        }
        self.web_hover(at, free && target.is_none(), window, cx);
        false
    }

    /// The page of `tile`, if it runs, and what is at `at` on screen in its own pixels.
    fn page_of(&self, tile: &BoardObject) -> Option<Target> {
        let (job, picture) = self.browsers.picture(tile).filter(|(job, _)| job.active())?;
        Some(self.browser_target(job, picture, tile, self.browser_frame(tile))?.1)
    }

    /// Where in the page of `tile` the point `at` on screen is, if the page runs and shows there.
    pub(super) fn page_point(&self, tile: &BoardObject, at: [f64; 2]) -> Option<[f64; 2]> {
        self.page_of(tile).filter(|target| target.fit.contains(at)).map(|target| target.point(at))
    }

    /// Where on screen `area` of the page of `tile` is.
    pub(super) fn page_area(&self, tile: &BoardObject, area: Frame) -> Option<Frame> {
        self.page_of(tile)?.shown(area)
    }

    /// Asks the page of `tile` what `expression` gives there. Nothing comes if it does not answer.
    pub(super) fn ask_page(&self, tile: &BoardObject, expression: String) -> Option<channel::Receiver<Value>> {
        let (reply, said) = channel::bounded(1);
        self.browsers.enqueue(self.page_of(tile)?.ticket, Input::Ask { expression, reply }).then_some(said)
    }

    /// Tells the page of `ticket` where the pointer is, if that is on it.
    pub(super) fn browser_point(&mut self, ticket: u64, window: &Window) {
        let at = xy(window.mouse_position());
        if let Some(target) = self.browser_at(at, true).filter(|target| target.ticket == ticket) {
            self.browsers.point(Some(ticket));
            self.browsers.send(ticket, target.mouse("move", at, 1, window.modifiers()));
        }
    }

    pub(super) fn browser_release(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) -> bool {
        if let Some(Drag { target, button, clicks, .. }) = self.browsers.drag.take_if(|drag| drag.button == event.button) {
            let target = self.captured_target(target);
            if self.browsers.send(
                target.ticket,
                target.button(button, "up", xy(event.position), clicks, event.modifiers),
            ) {
                self.clear_browser_notice(target.ticket, cx);
            }
            true
        } else {
            false
        }
    }

    pub(super) fn browser_key(
        &mut self,
        event: &KeyDownEvent,
        held: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(ticket) = self.browser_typing(window) else {
            let stray = self.keyboard.is_focused(window) && self.browsers.stray(&event.keystroke.key);
            if stray {
                cx.stop_propagation();
            }
            return stray;
        };
        cx.stop_propagation();
        self.browser_page_key(ticket, event, held, cx);
        self.acknowledge_selection(false, cx);
        true
    }

    fn page_holds_space(&self, ticket: u64) -> bool {
        #[cfg(target_os = "linux")]
        if let Some(code) = self.space_key
            && let Some((owner, _)) = self.browsers.releases.get(&code)
        {
            return *owner == ticket;
        }
        self.browsers.fallback_releases.get("space").is_some_and(|(owner, _)| *owner == ticket)
    }

    fn browser_page_key(
        &mut self,
        ticket: u64,
        event: &KeyDownEvent,
        held: bool,
        cx: &mut Context<Self>,
    ) {
        let stroke = typed_key(event);
        if crate::terminal::release_focus(&stroke) || stroke.key == "escape" && self.web.loading(ticket) {
            self.browsers.blur();
            self.leave_page();
            self.latch_key();
            cx.notify();
        } else if stroke.key == "enter" && stroke.modifiers == (Modifiers { alt: true, ..Modifiers::default() })
            && self.browsers.active(ticket).is_some_and(|job| job.notice.as_ref().is_some_and(|notice| notice.folder.is_some()))
        {
            if !held {
                self.open_download_folder(ticket, cx);
            }
        } else if let Some(zoom) = page_zoom(&stroke).filter(|_| self.browsers.is_own(ticket)) {
            if !held {
                self.zoom_content(zoom);
                cx.notify();
            }
        } else if stroke.key != "space"
            || (!self.space_down && (!held || self.page_holds_space(ticket)))
        {
            match page_key_down(&stroke, held, cfg!(target_os = "macos")) {
                Err(ClipboardChord::Paste) if !held => {
                    let read = crate::clipboard::text(cx, 0, crate::text_input::clipboard_request_id());
                    let formats = self.browsers.is_own(ticket).then(|| crate::clipboard::page_formats(cx, false));
                    if self.browsers.enqueue(ticket, Input::Paste(Box::pin(async move {
                        let mut clip = if let Some(formats) = formats { formats.await } else { Clip::default() };
                        clip.text = read.await.and_then(|pasted| {
                            let len = pasted.len();
                            let text = pasted.into_text();
                            (text.len() == len && len != 0).then_some(text)
                        });
                        Some(clip)
                    }))) {
                        self.clear_browser_notice(ticket, cx);
                    }
                }
                Err(ClipboardChord::Copy) if !held => {
                    let (reply, text) = channel::bounded(1);
                    if self.browsers.enqueue(ticket, Input::Copy(reply)) {
                        self.clear_browser_notice(ticket, cx);
                        cx.spawn(async move |_, cx| {
                            if let Ok(text) = text.recv().await {
                                cx.update(|cx| crate::clipboard::write(cx, text).detach());
                            }
                        }).detach();
                    }
                }
                Err(ClipboardChord::Cut) if !held => {
                    // Another machine's page takes nothing out by a chord that it cannot copy with.
                    if self.browsers.is_own(ticket) && self.browsers.enqueue(ticket, Input::Cut) {
                        self.clear_browser_notice(ticket, cx);
                    }
                }
                Ok(Some(event)) => {
                    #[cfg(target_os = "linux")]
                    if let Some(keys) = &mut self.keys {
                        let raw = event["kind"] == "key";
                        if self.browsers.send(ticket, event) {
                            if raw
                                && let Some(code) = keys.watch_last_release()
                                && let Some(up) = page_key_up(&stroke, cfg!(target_os = "macos"))
                            {
                                self.browsers.releases.insert(code, (ticket, up));
                            }
                            if !held { self.remember_popup_press(ticket, stroke.modifiers); }
                            self.clear_browser_notice(ticket, cx);
                        }
                        return;
                    }
                    if self.browsers.fallback_down(ticket, &stroke, event) {
                        if !held { self.remember_popup_press(ticket, stroke.modifiers); }
                        self.clear_browser_notice(ticket, cx);
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn browser_replay(
        &mut self,
        replay: Replay,
        held: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(ticket) = self.browser_typing(window) else { return false };
        self.browsers.popup_press = None;
        for down in [true, false] {
            self.browsers.send(ticket, replay_key(replay, down, held && down));
        }
        self.clear_browser_notice(ticket, cx);
        true
    }

    pub(super) fn browser_key_up(&mut self, stroke: &Keystroke, window: &Window, cx: &mut Context<Self>) {
        if stroke.key == "space" {
            self.browser_space_up(cx);
            return;
        }
        #[cfg(target_os = "linux")]
        if self.keys.is_some() {
            return;
        }
        self.browsers.fallback_release(self.browser_typing(window), &stroke.key);
    }

    #[cfg(target_os = "linux")]
    pub(super) fn browser_releases(&mut self) {
        let typing = self.browsers.typing_ticket(self.selection.single());
        while let Some(code) = self
            .keys
            .as_mut()
            .and_then(crate::keyboard::X11Keys::pop_release)
        {
            if let Some((ticket, up)) = self.browsers.releases.remove(&code)
                && typing == Some(ticket)
            {
                self.browsers.send(ticket, up);
            }
        }
    }

    pub(super) fn browser_space_up(&mut self, _: &mut Context<Self>) {
        let typing = self.browsers.typing_ticket(self.selection.single());
        self.browsers.fallback_release(typing, "space");
    }

    pub(super) fn selected_browser(&self) -> Option<&BoardObject> {
        self.scene.as_ref()?.object(self.selection.single()?).filter(|object| object.kind == Kind::Browser)
    }

    pub(super) fn selected_browser_url(&self) -> Option<&str> {
        self.selected_browser()?.full_text().filter(|url| super::context_menu::web(url))
    }

    pub(super) fn selected_browser_host(&self) -> Option<&BrowserHost> {
        let tile = self.selected_browser()?;
        self.browsers.host.as_ref().filter(|host| host.draws(tile.drawing_machine.as_deref()))
    }

    pub(super) fn selected_browser_page(&self) -> Option<std::sync::Arc<super::browser_host::Live>> {
        let host = self.selected_browser_host()?;
        host.live_page(self.browsers.place.as_ref()?, self.selection.single()?).filter(|live| !live.is_over() && !live.url().is_empty())
    }

    pub(super) fn clear_browser_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.selected_browser_host().cloned() else { return };
        let name = self.selected_browser().and_then(|object| object.page.as_deref()?.profile.clone());
        let label = name.as_deref().map(str::trim).filter(|name| !name.is_empty()).unwrap_or("Default");
        let answer = self.ask_first("Clear browsing data?",
            format!("This signs you out and clears site data and permissions in the “{label}” profile."),
            "Clear", window, cx);
        cx.spawn(async move |viewer, cx| {
            if answer.recv().await.is_ok() {
                let result = host.clear_data(name.as_deref()).await;
                let _ = viewer.update(cx, |viewer, cx| {
                    viewer.edits.notice = Some(match result {
                        Ok(()) => "Browsing data cleared.".into(),
                        Err(error) => format!("Could not clear browsing data: {}", error.message).into(),
                    });
                    cx.notify();
                });
            }
        }).detach();
    }

    pub(super) fn browser_typing(&self, window: &Window) -> Option<u64> {
        if self.drawer
            || !window.is_window_active()
            || !self.keyboard.is_focused(window)
            || self.dialogs().into_iter().any(|open| open)
        {
            return None;
        }
        self.browsers.typing_ticket(self.selection.single())
    }
}

/// A CSS `cursor` as this platform has it. The ones that it lacks are the arrow.
fn pointer(css: &str) -> CursorStyle {
    match css {
        "pointer" => CursorStyle::PointingHand,
        "text" => CursorStyle::IBeam,
        "vertical-text" => CursorStyle::IBeamCursorForVerticalLayout,
        "crosshair" | "cell" => CursorStyle::Crosshair,
        "grab" | "move" | "all-scroll" => CursorStyle::OpenHand,
        "grabbing" => CursorStyle::ClosedHand,
        "ew-resize" => CursorStyle::ResizeLeftRight,
        "ns-resize" => CursorStyle::ResizeUpDown,
        "e-resize" => CursorStyle::ResizeRight,
        "w-resize" => CursorStyle::ResizeLeft,
        "n-resize" => CursorStyle::ResizeUp,
        "s-resize" => CursorStyle::ResizeDown,
        "nwse-resize" | "nw-resize" | "se-resize" => CursorStyle::ResizeUpLeftDownRight,
        "nesw-resize" | "ne-resize" | "sw-resize" => CursorStyle::ResizeUpRightDownLeft,
        "col-resize" => CursorStyle::ResizeColumn,
        "row-resize" => CursorStyle::ResizeRow,
        "not-allowed" | "no-drop" => CursorStyle::OperationNotAllowed,
        "copy" => CursorStyle::DragCopy,
        "alias" => CursorStyle::DragLink,
        "context-menu" => CursorStyle::ContextualMenu,
        _ => CursorStyle::Arrow,
    }
}

/// A browser's own keys for a larger or smaller page. The board keeps how large it is.
fn page_zoom(stroke: &Keystroke) -> Option<ContentZoom> {
    let m = stroke.modifiers;
    if !(if cfg!(target_os = "macos") { m.platform && !m.control } else { m.control && !m.platform }) || m.alt {
        return None;
    }
    match stroke.key.as_str() {
        "=" | "+" => Some(ContentZoom::In),
        "-" => Some(ContentZoom::Out),
        "0" => Some(ContentZoom::To(1000)),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ClipboardChord {
    Copy,
    Cut,
    Paste,
    Suppress,
}

fn clipboard_chord(stroke: &Keystroke, macos: bool) -> Option<ClipboardChord> {
    let m = stroke.modifiers;
    let shortcut = if macos { m.platform } else { m.control };
    // Super also maps to Command on the host; never forward its clipboard chords as keys.
    if !shortcut && !m.platform {
        return None;
    }
    match stroke.key.as_bytes() {
        [b'c' | b'C'] => Some(if shortcut { ClipboardChord::Copy } else { ClipboardChord::Suppress }),
        [b'v' | b'V'] => Some(if shortcut { ClipboardChord::Paste } else { ClipboardChord::Suppress }),
        [b'x' | b'X'] => Some(if shortcut { ClipboardChord::Cut } else { ClipboardChord::Suppress }),
        _ => None,
    }
}

pub(super) fn editing_shortcut(stroke: &Keystroke) -> bool {
    let macos = cfg!(target_os = "macos");
    let m = stroke.modifiers;
    crate::terminal::release_focus(stroke)
        || clipboard_chord(stroke, macos).is_some()
        || page_replay(stroke, macos).is_some()
        || stroke.key == "a" && m.platform != m.control && !m.alt && !m.shift && !m.function
}

/// Whether the user typed or pasted `input`, or takes it out of the page. Nothing of that is for a page
/// that a message hides.
fn typed(input: &Input) -> bool {
    match input {
        Input::Event(event) => matches!(event["kind"].as_str(), Some("key" | "text" | "compose" | "unmark")),
        Input::Copy(_) | Input::Cut | Input::Paste(_) | Input::PastePrimary { .. } => true,
        Input::ScrollEnd(_) | Input::Answer(_) | Input::Ask { .. } => false,
    }
}

fn page_key_down(stroke: &Keystroke, held: bool, macos: bool) -> Result<Option<Value>, ClipboardChord> {
    match clipboard_chord(stroke, macos) {
        Some(chord) => Err(chord),
        None => Ok(if let Some(replay) = page_replay(stroke, macos) {
            Some(replay_key(replay, true, held))
        } else {
            key(stroke, true, held)
        }),
    }
}

fn page_key_up(stroke: &Keystroke, macos: bool) -> Option<Value> {
    if clipboard_chord(stroke, macos).is_some() {
        return None;
    }
    page_replay(stroke, macos).map_or_else(|| key(stroke, false, false), |replay| {
        Some(replay_key(replay, false, false))
    })
}

fn page_replay(stroke: &Keystroke, macos: bool) -> Option<Replay> {
    // Match the default physical chord before canvas handling. On Linux control is Command for
    // page undo/redo only; other Ctrl chords keep their original NSEvent modifiers.
    if if macos { stroke.modifiers.platform } else { stroke.modifiers.control } {
        Replay::shortcut(stroke)
    } else {
        None
    }
}

fn replay_key(replay: Replay, down: bool, repeat: bool) -> Value {
    let shift = replay == Replay::Redo;
    json!({"kind":"key", "action":if down {"down"} else {"up"}, "code":6,
        "chars":if shift {"Z"} else {"z"}, "plain":"z", "repeat":repeat,
        "mods":mods(Modifiers { platform: true, shift, ..Modifiers::default() })})
}

fn mods(m: Modifiers) -> u32 {
    u32::from(m.shift) << 17
        | u32::from(m.control) << 18
        | u32::from(m.alt) << 19
        | u32::from(m.platform) << 20
        | u32::from(m.function) << 23
}

fn key(stroke: &Keystroke, down: bool, repeat: bool) -> Option<Value> {
    // The drawer synthesizes NSEvents, so codes are macOS virtual key codes on every viewer OS.
    let name = stroke.key.as_str();
    let (code, plain) = match name {
        "space" => (49, " "),
        "enter" => (36, "\r"),
        "tab" => (48, "\t"),
        "escape" => (53, "\u{1b}"),
        "backspace" => (51, "\u{7f}"),
        "delete" => (117, "\u{f728}"),
        "left" => (123, "\u{f702}"),
        "right" => (124, "\u{f703}"),
        "down" => (125, "\u{f701}"),
        "up" => (126, "\u{f700}"),
        "home" => (115, "\u{f729}"),
        "end" => (119, "\u{f72b}"),
        "pageup" => (116, "\u{f72c}"),
        "pagedown" => (121, "\u{f72d}"),
        "insert" => (114, "\u{f746}"),
        "menu" => (110, "\u{f735}"),
        "f1" => (122, "\u{f704}"),
        "f2" => (120, "\u{f705}"),
        "f3" => (99, "\u{f706}"),
        "f4" => (118, "\u{f707}"),
        "f5" => (96, "\u{f708}"),
        "f6" => (97, "\u{f709}"),
        "f7" => (98, "\u{f70a}"),
        "f8" => (100, "\u{f70b}"),
        "f9" => (101, "\u{f70c}"),
        "f10" => (109, "\u{f70d}"),
        "f11" => (103, "\u{f70e}"),
        "f12" => (111, "\u{f70f}"),
        _ => {
            const KEYS: &[u8] = b"asdfhgzxcv\0bqwerty123465=97-80]ou[ip\0lj'k;\\,/nm.";
            if let Some(code) = name
                .as_bytes()
                .first()
                .filter(|_| name.len() == 1)
                .and_then(|byte| {
                    KEYS.iter()
                        .position(|key| *key == byte.to_ascii_lowercase())
                })
            {
                (code, name)
            } else {
                let text = stroke.key_char.as_deref().filter(|text| !text.is_empty())?;
                return (down && !stroke.modifiers.control && !stroke.modifiers.platform)
                    .then(|| json!({"kind":"text", "text":text}));
            }
        }
    };
    Some(
        json!({"kind":"key", "action":if down {"down"} else {"up"}, "code":code,
        "chars":stroke.key_char.as_deref().unwrap_or(plain), "plain":plain, "repeat":repeat, "mods":mods(stroke.modifiers)}),
    )
}

#[cfg(all(test, target_os = "linux"))]
#[path = "browser_tiles_tests.rs"]
mod gesture_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(super) fn job(ticket: u64, id: &str, capacity: usize) -> (Job, Receiver<Input>) {
        let (input, events) = channel::bounded(capacity);
        let (_, done) = channel::bounded(1);
        let page = PageState::default();
        (Job {
            ticket, board: 0, id: id.into(), drawer: None, opening: None, input: Some(input), picture: None, early: None, notice: None, page, scroll_gestures: false,
            shape: None, told: None, caret: None, cursor: CursorStyle::Arrow, held: None, done,
        }, events)
    }

    pub(crate) fn next_event(events: &Receiver<Input>) -> Value {
        match events.try_recv().unwrap() {
            Input::Event(event) => event,
            _ => panic!("expected a raw event"),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn visibility_and_board_scope_stop_only_the_streams_that_left() {
        gpui_platform::headless().run(|cx| {
            let window = cx
                .open_window(gpui::WindowOptions::default(), |window, cx| {
                    super::super::open(
                        crate::Launch {
                            source: crate::Source::Reply(Default::default()),
                            board: Some("brd_preview".into()),
                            no_recent: true,
                        },
                        window,
                        cx,
                    )
                })
                .unwrap();
            window
                .update(cx, |_, window, cx| {
                    let mut browsers = Browsers::default();
                    browsers.sync(Some((1, 1)), window);
                    let [(visible, _visible_done), (hidden, _hidden_done)] =
                        ["obj_visible", "obj_hidden"].map(|id| {
                            let (input, events) = channel::bounded(1);
                            let (finish, done) = channel::bounded(1);
                            let slot = browsers.jobs.iter_mut().find(|job| job.is_none()).unwrap();
                            browsers.next += 1;
                            *slot = Some(Job {
                                ticket: browsers.next,
                                board: 0,
                                id: id.into(),
                                drawer: None,
                                opening: None,
                                input: Some(input),
                                picture: None,
                                early: None,
                                notice: None,
                                page: PageState::default(),
                                scroll_gestures: false,
                                shape: None,
                                told: None,
                                caret: None,
                                cursor: CursorStyle::Arrow,
                                held: None,
                                done,
                            });
                            (events, finish)
                        });
                    let tile: BoardObject = serde_json::from_str(
                        r#"{
                        "id": "obj_visible", "type": "browser", "rev": 1, "z": 0,
                        "frame": {"x": 0, "y": 0, "w": 250, "h": 100}, "props": {}
                    }"#,
                    )
                    .unwrap();

                    for (ticket, id) in [(2, "dlg_hidden"), (1, "dlg_visible")] {
                        browsers.dialogs.push_back(PageDialog::new(ticket, easl_desktop::browser_surface::Dialog {
                            id: id.into(), origin: String::new(), message: String::new(), kind: DialogKind::Confirm,
                        }, ticket));
                    }
                    browsers.visible("brd_preview", &[(&tile, Look::of(&tile, [tile.frame; 2], 1., 1.))], None, window, cx);
                    assert!(
                        hidden.is_closed(),
                        "an offscreen stream still accepts input"
                    );
                    assert!(!visible.is_closed(), "panning stopped a visible stream");
                    assert_eq!(browsers.dialog().unwrap().id, "dlg_visible");

                    browsers.sync(Some((1, 2)), window);
                    assert!(
                        visible.is_closed(),
                        "the previous board still accepts input"
                    );
                    assert!(browsers.dialog().is_none());

                    browsers.drawers_known = true;
                    browsers.failed.insert(tile.id, (Some("mch_drawer".into()), false));
                    let attached = |identity: &str| vec![Drawer { identity: identity.into(), client: "cli_new".into(), host: String::new() }];
                    assert!(!browsers.drawers(attached("mch_unrelated"), window).0);
                    assert!(browsers.drawers(attached("mch_drawer"), window).0);
                    assert!(
                        !browsers.retry(),
                        "a recovered drawer is still marked unavailable"
                    );
                })
                .unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[test]
    fn browser_scroll_sends_cocoa_phases_and_keeps_pending_pan_for_supported_hosts_only() {
        let mut browsers = Browsers::default();
        let (job, events) = job(1, "obj_page", 8);
        browsers.jobs[0] = Some(job);
        let target = Target { ticket: 1, fit: Frame { x: 0., y: 0., w: 10., h: 10. }, size: [10.; 2] };
        let mut scroll = ScrollEvent { position: gpui::point(px(1.), px(2.)), ..Default::default() };
        scroll.delta = ScrollDelta::Pixels(gpui::point(px(0.), px(5.)));
        let mut legacy = browsers.begin_wheel(target, &scroll, Some(scroll.position));
        scroll.touch_phase = TouchPhase::Moved;
        browsers.wheel(&mut legacy, &scroll);
        assert_eq!(next_event(&events), json!({"kind":"scroll", "x":1., "y":2., "dx":0., "dy":5.,
            "precise":true, "phase":1, "momentum":0, "mods":0}));
        assert!(legacy.handoff(1, 1).is_none());

        // On a board at 50% the page keeps up with the finger, and a notch of a wheel stays a notch.
        let half = Target { fit: Frame { x: 0., y: 0., w: 5., h: 5. }, ..target };
        for (delta, dy) in [(ScrollDelta::Pixels(gpui::point(px(0.), px(5.))), 10.), (ScrollDelta::Lines(gpui::point(0., 1.)), 1.)] {
            let scroll = ScrollEvent { delta, ..scroll.clone() };
            let mut wheel = browsers.begin_wheel(half, &scroll, None);
            browsers.wheel(&mut wheel, &scroll);
            assert_eq!(next_event(&events)["dy"], dy);
        }

        browsers.jobs[0].as_mut().unwrap().scroll_gestures = true;
        let mut wheel = browsers.begin_wheel(target, &scroll, Some(scroll.position));
        for (phase, dy, expected_phase, expected_momentum) in [
            (TouchPhase::Moved, 5., 1, 0),
            (TouchPhase::Ended, 0., 8, 0),
            (TouchPhase::Moved, 4., 0, 1),
            (TouchPhase::Moved, 3., 0, 4),
        ] {
            scroll.touch_phase = phase;
            scroll.delta = ScrollDelta::Pixels(gpui::point(px(0.), px(dy)));
            browsers.wheel(&mut wheel, &scroll);
            let sent = next_event(&events);
            assert_eq!(sent["gesture"], 1);
            assert_eq!(sent["kind"], "scroll");
            assert_eq!(sent["phase"], expected_phase);
            assert_eq!(sent["momentum"], expected_momentum);
        }
        assert_eq!(wheel.handoff(1, 1), Some(([0., 12.], false)));
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn with_page(
        test: impl FnOnce(&mut gpui::App, gpui::WindowHandle<Viewer>, Receiver<Input>) + 'static,
    ) {
        gpui_platform::headless().run(move |cx| {
            let window = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                super::super::open(
                    crate::Launch { source: crate::Source::Reply(Default::default()), board: Some("brd_page".into()), no_recent: true },
                    window, cx,
                )
            }).unwrap();
            let (mut job, events) = job(1, "obj_page", 8);
            job.scroll_gestures = true;
            job.page = PageState { back: true, forward: true, ..Default::default() };
            let (painted, _) = channel::bounded(1);
            let page = body(Frame { x: 0., y: 0., w: 300., h: 200. }, 1.).unwrap();
            let pixels = image::RgbaImage::new(page.w as u32, page.h as u32);
            let image = std::sync::Arc::new(gpui::RenderImage::new([image::Frame::new(pixels)]));
            job.picture = Some(Picture { image, size: [page.w, page.h], painted });
            window.update(cx, |viewer, window, cx| {
                viewer.updates = None;
                viewer.scene = Some(Scene::from_snapshot(serde_json::from_str(&json!({
                    "board":"brd_page", "root":"/board", "revision":1,
                    "objects":[{"id":"obj_page", "type":"browser", "rev":1, "z":0,
                        "frame":{"x":0, "y":0, "w":300, "h":200}, "props":{}}]
                }).to_string()).unwrap()));
                viewer.availability = super::super::Availability::Live;
                viewer.camera = Default::default();
                viewer.sync_browser_streams(window, cx);
                viewer.selection.select("obj_page");
                viewer.tool = Tool::Select;
                viewer.browsers.typing = Some(1);
                viewer.browsers.jobs[0] = Some(job);
            }).unwrap();
            test(cx, window, events);
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_loading_browser_draws_past_its_hidden_first_frame() {
        with_page(|cx, handle, _| {
            handle.update(cx, |viewer, window, cx| {
                let mut job = viewer.browsers.jobs[0].take().unwrap();
                let mut picture = job.picture.take().unwrap();
                let (painted, done) = channel::bounded(1);
                let hidden = Picture { image: picture.image.clone(), size: picture.size, painted };
                viewer.browsers.jobs[OWN] = Some(job);

                viewer.browser_output(OWN, Output::Page(PageState { blank: true, loading: true, ..Default::default() }), window, cx);
                viewer.browser_output(OWN, Output::Picture(hidden), window, cx);
                assert_eq!(done.try_recv(), Ok(true), "capture would stop at the invisible frame");
                assert!(viewer.browser_at([100., 100.], true).is_none(), "the invisible frame can receive input");

                viewer.browser_output(OWN, Output::Page(PageState { loading: true, ..Default::default() }), window, cx);
                assert!(viewer.browser_at([100., 100.], true).is_none(), "the commit made an invisible frame clickable");
                let (painted, _seen) = channel::bounded(1);
                picture.painted = painted;
                viewer.browser_output(OWN, Output::Picture(picture), window, cx);
                assert!(viewer.browser_at([100., 100.], true).is_some(), "the visible page cannot receive input");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_last_picture_of_a_page_stays_until_it_has_loaded_something_to_see() {
        with_page(|cx, handle, _events| {
            handle.update(cx, |viewer, window, cx| {
                let object = viewer.scene.as_ref().unwrap().object("obj_page").unwrap().clone();
                let shown = |viewer: &Viewer| {
                    viewer.browsers.still(&object).or_else(|| Some(&viewer.browsers.last(&object)?.image)).expect("the tile is empty").clone()
                };
                let drawn = |dark: fn(u32, u32) -> bool, color: [u8; 4]| {
                    let pixels = image::RgbaImage::from_fn(8, 8, |x, y| image::Rgba(if dark(x, y) { color } else { [255; 4] }));
                    let image = Arc::new(gpui::RenderImage::new([image::Frame::new(pixels)]));
                    let (painted, seen) = channel::bounded(1);
                    (image.clone(), Output::Picture(Picture { image, size: [8.; 2], painted }), seen)
                };
                let last = shown(viewer);
                // The tile was out of view.
                let Browsers { jobs, last: aside, .. } = &mut viewer.browsers;
                let job = jobs[0].as_mut().unwrap();
                aside.push((job.board, job.id.clone(), job.picture.take().unwrap()));
                job.page.loading = true;
                let (_, picture, seen) = drawn(|_, _| false, [0; 4]);
                viewer.browser_output(0, picture, window, cx);
                assert!(Arc::ptr_eq(&shown(viewer), &last), "an empty page is a flash");
                assert_eq!(seen.try_recv(), Ok(true), "the page would draw no more");
                // Chrome can draw the blank page of a smaller window after the page has loaded.
                viewer.browser_output(0, Output::Page(PageState::default()), window, cx);
                let smaller: [fn(u32, u32) -> bool; 2] = [|_, y| y > 5, |x, y| x > 3 || y > 5];
                for beside in smaller {
                    let (_, picture, seen) = drawn(beside, [0; 4]);
                    viewer.browser_output(0, picture, window, cx);
                    assert!(Arc::ptr_eq(&shown(viewer), &last), "a loaded page that has drawn nothing is a flash");
                    assert_eq!(seen.try_recv(), Ok(true), "the page would draw no more");
                }
                viewer.browser_output(0, Output::Page(PageState { loading: true, ..Default::default() }), window, cx);
                let (page, picture, _seen) = drawn(|_, y| y > 5, [0, 0, 0, 255]);
                viewer.browser_output(0, picture, window, cx);
                assert!(Arc::ptr_eq(&shown(viewer), &last));
                viewer.browser_output(0, Output::Page(PageState::default()), window, cx);
                assert!(Arc::ptr_eq(&shown(viewer), &page) && viewer.browsers.last.is_empty());
            }).unwrap();
        });
    }

    /// Presses at the middle of a page whose last picture shows, types there, and has the page arrive with a
    /// button that `moved` or not. Says what the page got before and after that.
    #[cfg(target_os = "linux")]
    fn press_before_the_page(
        late: Duration, moved: bool, test: impl FnOnce(&mut Viewer, Vec<Value>, Vec<Value>) + 'static,
    ) {
        with_page(move |cx, handle, events| {
            handle.update(cx, |viewer, window, cx| {
                let picture = |left: u32, scale: u32| {
                    let pixels = image::RgbaImage::from_fn(298 * scale, 170 * scale, |x, y| {
                        let button = (left..left + 30).contains(&(x / scale)) && (75..95).contains(&(y / scale));
                        image::Rgba(if button { [0, 0, 0, 255] } else { [255; 4] })
                    });
                    let image = Arc::new(gpui::RenderImage::new([image::Frame::new(pixels)]));
                    Picture { image, size: [298., 170.], painted: channel::bounded(1).0 }
                };
                let Browsers { jobs, last, typing, .. } = &mut viewer.browsers;
                let job = jobs[0].as_mut().unwrap();
                job.picture = None;
                *typing = None;
                last.push((job.board, job.id.clone(), picture(135, 1)));
                let drain = || std::iter::from_fn(|| match events.try_recv() {
                    Ok(Input::Event(event)) => Some(event),
                    _ => None,
                }).collect::<Vec<_>>();
                let position = gpui::point(px(150.), px(115.));
                let down = MouseDownEvent { position, click_count: 1, ..Default::default() };
                assert!(viewer.browser_press(&down), "the press went to the board");
                let up = MouseUpEvent { position, click_count: 1, ..Default::default() };
                assert!(viewer.browser_release(&up, cx));
                assert_eq!(viewer.browsers.typing_ticket(viewer.selection.single()), Some(1), "keys go to the board");
                viewer.browsers.send(1, json!({"kind":"text", "text":"a"}));
                let before = drain();
                viewer.browsers.jobs[0].as_mut().unwrap().held.as_mut().unwrap().since -= late;
                let (painted, _seen) = channel::bounded(1);
                let arrives = Picture { painted, ..picture(if moved { 60 } else { 135 }, 2) };
                viewer.browser_output(0, Output::Picture(arrives), window, cx);
                assert!(viewer.browsers.last.is_empty(), "the page does not show");
                test(viewer, before, drain());
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_press_in_the_last_picture_of_a_page_waits_for_the_page() {
        press_before_the_page(Duration::ZERO, false, |viewer, before, after| {
            assert!(before.is_empty(), "the page got {before:?} before it showed");
            let told: Vec<_> = after.iter().map(|event| event["action"].as_str().or(event["kind"].as_str()).unwrap()).collect();
            assert_eq!(told, ["down", "focus", "up", "text"]);
            assert!(viewer.browsers.typing(Some("obj_page")));
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_press_in_the_last_picture_is_not_for_a_page_that_looks_different_there() {
        press_before_the_page(Duration::ZERO, true, |viewer, _, after| {
            assert!(!after.iter().any(|event| event["action"] == "down" || event["kind"] == "text"), "{after:?}");
            assert!(!viewer.browsers.typing(Some("obj_page")));
            assert!(viewer.browsers.stray("a"), "the rest of what the user types goes to the board");
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_press_in_the_last_picture_is_not_for_a_page_that_takes_too_long() {
        press_before_the_page(HOLD, false, |_, _, after| {
            assert!(!after.iter().any(|event| event["action"] == "down" || event["kind"] == "text"), "{after:?}");
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_tile_whose_page_ended_out_of_need_does_not_ask_for_it_again() {
        with_page(|cx, handle, _events| {
            handle.update(cx, |viewer, window, cx| {
                let object = viewer.scene.as_ref().unwrap().object("obj_page").unwrap().clone();
                let frame = viewer.camera.screen_frame(object.frame);
                let look = Look::of(&object, [frame, frame], 0.25, 1.);
                let starts = |viewer: &Viewer| viewer.browsers.next;
                // It had failed on another machine, before it was given to the one that draws it.
                viewer.browsers.failed.insert(object.id.clone(), (Some("mch_other".into()), false));
                viewer.browsers.visible("brd_page", &[], None, window, cx);
                assert!(viewer.browsers.jobs[0].as_ref().unwrap().input.is_none(), "zoomed out, its picture is enough");
                viewer.browsers.jobs[0] = None;
                assert!(viewer.browser_trouble(&object).is_none(), "it says that it failed, and opens its page to show what is new");

                // One that did fail says so, and stays as it is however often the board is drawn.
                viewer.browsers.failed.insert(object.id.clone(), (object.drawing_machine.clone(), false));
                assert!(viewer.browser_trouble(&object).is_some());
                let before = starts(viewer);
                for _ in 0..3 {
                    viewer.browsers.visible("brd_page", &[(&object, look)], None, window, cx);
                }
                assert_eq!(starts(viewer), before);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    fn tour_selected_page(viewer: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>) {
        viewer.scene = Some(Scene::from_snapshot(serde_json::from_str(&json!({
            "board": "brd_page", "root": "/board", "revision": 1,
            "objects": [
                {"id":"obj_page", "type":"browser", "rev":1, "z":0,
                    "frame":{"x":80, "y":80, "w":300, "h":200}, "props":{}},
                {"id":"obj_ask", "type":"question", "rev":1, "z":1,
                    "frame":{"x":400, "y":80, "w":180, "h":100}, "props":{"question":"What next?"}}
            ],
            "attention": [{"id":"obj_page", "raisedAt":"first"}]
        }).to_string()).unwrap()));
        viewer.browsers.typing = None;
        let scene = viewer.scene.as_ref().unwrap();
        let (item, camera) = viewer.attention_destination(scene, "obj_page", viewer.camera, window).unwrap();
        viewer.camera = camera;
        viewer.visit_needs_you(item, camera, viewer.attention_origin(), None, window, cx);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn back_restores_non_typing_after_a_focus_only_browser_tour() {
        use super::super::tests::press_viewer_key;
        with_page(|cx, handle, events| {
            handle.update(cx, |viewer, window, cx| {
                tour_selected_page(viewer, window, cx);
                // Headless windows are inactive. Deliver the ready picture's focus to the page
                // before exercising Back, which must restore canvas ownership.
                let page = viewer.scene.as_ref().unwrap().object("obj_page").unwrap();
                viewer.browsers.focus_ready(page, viewer.camera.screen_frame(page.frame), viewer.camera.zoom());
                assert_eq!(next_event(&events), json!({"kind":"focus", "on":true}));
                let camera = viewer.camera;
                press_viewer_key(viewer, window, cx, "ctrl-[");
                assert_eq!(next_event(&events), json!({"kind":"focus", "on":false}));
                assert_eq!(viewer.selection.single(), Some("obj_page"));
                assert!(!viewer.browsers.typing(Some("obj_page")));
                assert_eq!(viewer.camera.offset, camera.offset);
                assert_eq!(viewer.camera.zoom(), camera.zoom());
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn clicking_needs_you_cancels_browser_focus_before_the_first_picture() {
        use super::super::{pixels, tests::viewer_pointer};
        use gpui::{PlatformInput, point};
        with_page(|cx, handle, events| {
            let window_handle: gpui::AnyWindowHandle = handle.into();
            let mut picture = handle.update(cx, |viewer, window, cx| {
                let picture = viewer.browsers.jobs[0].as_mut().unwrap().picture.take().unwrap();
                tour_selected_page(viewer, window, cx);
                picture
            }).unwrap();
            window_handle.update(cx, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
            handle.update(cx, |viewer, _, _| {
                // Model a pending focus in an active window, after the headless render.
                viewer.attention.focus_tile = Some("obj_page".into());
                assert!(events.is_empty());
            }).unwrap();
            let footer = window_handle.update(cx, |_, window, cx| {
                let size = window.viewport_size();
                let footer = [f64::from(size.width) - 40., f64::from(size.height) - 16.];
                window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left, position: point(pixels(footer[0]), pixels(footer[1])),
                    click_count: 1, modifiers: Modifiers::default(), first_mouse: false,
                }), cx);
                footer
            }).unwrap();
            let (painted, _receipt) = channel::bounded(1);
            picture.painted = painted;
            handle.update(cx, |viewer, window, cx| {
                assert!(viewer.drawer, "the footer click must open the drawer");
                assert!(viewer.attention.focus_tile.is_none());
                viewer.browser_output(0, Output::Picture(picture), window, cx);
                viewer.finish_attention_focus(window);
                assert!(events.is_empty(), "the first picture sent focus behind the drawer");
            }).unwrap();
            viewer_pointer(handle, cx, footer, true);
            handle.update(cx, |viewer, _, _| {
                assert!(!viewer.drawer);
                assert!(!viewer.browsers.typing(Some("obj_page")));
                assert!(events.is_empty(), "closing the drawer revived browser focus");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn step_cancels_an_unanswered_browser_scroll_before_landing() {
        use super::super::tests::press_viewer_key;
        use gpui::point;

        with_page(|cx, handle, events| {
            handle.update(cx, |viewer, window, cx| {
                let tile = |id, kind, x| json!({
                    "id": id, "type": kind, "rev": 1, "z": 0,
                    "frame": {"x": x, "y": 0, "w": 300, "h": 200}, "props": {}
                });
                viewer.scene = Some(Scene::from_snapshot(serde_json::from_str(&json!({
                    "board": "brd_page", "root": "/board", "revision": 1,
                    "objects": [tile("obj_page", "browser", 0), tile("obj_after", "note", 600)]
                }).to_string()).unwrap()));
                let position = point(px(100.), px(100.));
                let scroll = ScrollEvent { position, touch_phase: TouchPhase::Started,
                    delta: ScrollDelta::Pixels(point(px(0.), px(12.))), ..Default::default() };
                assert!(viewer.content_scroll(&scroll, false, viewer.viewport(window), cx));
                let gesture = next_event(&events)["gesture"].as_u64().unwrap();
                press_viewer_key(viewer, window, cx, "ctrl-alt-right");
                assert_eq!(viewer.selection.single(), Some("obj_after"));
                assert_eq!(next_event(&events)["phase"], 16);
                assert_eq!(next_event(&events), json!({"kind": "focus", "on": false}));
                let landing = viewer.camera.offset;
                viewer.browser_output(0, Output::ScrollUnhandled(gesture), window, cx);
                assert_eq!(viewer.camera.offset, landing);
                assert!(events.is_empty());
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn opening_find_blurs_the_page_before_selecting_a_result() {
        use super::super::{app_menu::Invoke, shortcuts_config::Action};

        with_page(|cx, handle, events| {
            handle.update(cx, |viewer, window, cx| {
                viewer.scene = Some(Scene::from_snapshot(serde_json::from_str(&json!({
                    "board":"brd_page", "root":"/board", "revision":1,
                    "objects":[{"id":"obj_page", "type":"browser", "rev":1, "z":0,
                        "frame":{"x":0, "y":0, "w":300, "h":200}, "props":{}},
                        {"id":"obj_note", "type":"note", "rev":1, "z":1,
                        "frame":{"x":400, "y":0, "w":300, "h":200}, "props":{"title":"Needle"}}]
                }).to_string()).unwrap()));
                for action in [Action::Find, Action::GoTo] {
                    viewer.selection.select("obj_page");
                    viewer.browsers.typing = Some(1);
                    viewer.menu_invoke(&Invoke(action), window, cx);
                    assert_eq!(next_event(&events), json!({"kind":"focus", "on":false}));
                    assert_eq!(viewer.selection.single(), Some("obj_page"));
                    assert!(viewer.find_text(None, "Needle"));
                    viewer.find_key(&Keystroke::parse("enter").unwrap(), false, window, cx);
                    assert!(viewer.find.is_none());
                    assert_eq!(viewer.selection.single(), Some("obj_note"));
                    assert!(events.is_empty());
                }
                viewer.selection.select("obj_page");
                viewer.browsers.typing = Some(1);
                viewer.menu_invoke(&Invoke(Action::GoTo), window, cx);
                assert_eq!(next_event(&events), json!({"kind":"focus", "on":false}));
                assert!(viewer.find_text(None, "Needle"));
                viewer.find_key(&Keystroke::parse("escape").unwrap(), false, window, cx);
                assert_eq!(next_event(&events), json!({"kind":"focus", "on":true}));
                assert_eq!(viewer.selection.single(), Some("obj_page"));
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn alert() -> Output {
        Output::Dialog(easl_desktop::browser_surface::Dialog {
            id: "dlg_alert".into(), origin: "https://example.com".into(),
            message: "Pressed a page key".into(), kind: DialogKind::Alert,
        })
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_modal_releases_the_held_page_button_even_on_another_stream() {
        use gpui::point;
        with_page(|cx, handle, events| {
            handle.update(cx, |viewer, window, cx| {
                let modifiers = Modifiers::default();
                let press = MouseDownEvent {
                    button: MouseButton::Left, position: point(px(140.), px(100.)),
                    modifiers, click_count: 1, first_mouse: false,
                };
                let motion = MouseMoveEvent {
                    position: point(px(160.), px(105.)), pressed_button: Some(MouseButton::Left), modifiers,
                };
                let release = MouseUpEvent {
                    button: MouseButton::Left, position: motion.position, modifiers, click_count: 1,
                };
                let (other, other_events) = job(2, "obj_other", 8);
                viewer.browsers.jobs[1] = Some(other);

                for slot in [0, 1] {
                    assert!(viewer.browser_press(&press));
                    assert_eq!(next_event(&events)["action"], "down");
                    assert!(viewer.browser_move(&motion, window, cx));
                    let drag = next_event(&events);
                    assert_eq!(drag["action"], "drag");
                    viewer.browsers.set_notice(1, "Host refused the camera or microphone".into());

                    viewer.browser_output(slot, alert(), window, cx);
                    let up = next_event(&events);
                    assert_eq!(up["action"], "up");
                    assert_eq!(up["x"], drag["x"]);
                    assert_eq!(up["y"], drag["y"]);
                    let page = viewer.scene.as_ref().unwrap().object("obj_page").unwrap();
                    assert!(viewer.browsers.notice(page).is_some(), "a synthetic release cleared the notice");
                    viewer.browser_move(&motion, window, cx);
                    assert!(events.is_empty(), "the held button sent another move behind the modal");

                    viewer.browser_output(slot, Output::DialogClosed("dlg_alert".into()), window, cx);
                    viewer.browser_move(&motion, window, cx);
                    assert!(!viewer.browser_release(&release, cx));
                    assert!(events.is_empty(), "dismissal let the old page drag resume");
                    assert!(other_events.is_empty(), "the release went to the modal's stream instead of the drag owner");
                }
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn browser_notices_survive_hover_and_scroll_setup_but_not_page_input_or_stream_reset() {
        use gpui::point;
        with_page(|cx, handle, events| {
            handle.update(cx, |viewer, window, cx| {
                let notice = |viewer: &Viewer| {
                    let tile = viewer.scene.as_ref().unwrap().object("obj_page").unwrap();
                    viewer.browsers.notice(tile).map(|(_, notice)| notice.line.clone())
                };
                let line = "Saved on drawing.test: report.pdf";
                let position = point(px(150.), px(100.));
                let modifiers = Modifiers::default();
                assert!(viewer.browsers.set_notice(1, line.into()));
                assert_eq!(notice(viewer).as_deref(), Some(line));
                viewer.browser_move(&MouseMoveEvent { position, modifiers, pressed_button: None }, window, cx);
                assert_eq!(next_event(&events)["action"], "move");

                let viewport = viewer.viewport(window);
                let mut scroll = ScrollEvent { position, touch_phase: TouchPhase::Started,
                    delta: ScrollDelta::Pixels(point(px(0.), px(0.))), source: gpui::ScrollSource::Touch, ..Default::default() };
                assert!(viewer.content_scroll(&scroll, false, viewport, cx));
                assert_eq!(notice(viewer).as_deref(), Some(line));
                assert!(events.is_empty());
                scroll.position = point(px(350.), px(100.));
                scroll.touch_phase = TouchPhase::Moved;
                scroll.delta = ScrollDelta::Pixels(point(px(0.), px(12.)));
                assert!(viewer.content_scroll(&scroll, false, viewport, cx));
                assert_eq!(next_event(&events)["dy"], 12.);
                assert!(notice(viewer).is_none(), "motion in the page-owned gesture did not clear its notice");

                viewer.browsers.set_notice(1, line.into());
                assert!(viewer.browser_press(&MouseDownEvent {
                    button: MouseButton::Left, position, modifiers, click_count: 1, first_mouse: false,
                }));
                assert_eq!(next_event(&events)["action"], "down");
                assert!(notice(viewer).is_none(), "a page press did not clear its notice");

                viewer.browsers.set_notice(1, line.into());
                viewer.availability = super::super::Availability::Switching;
                viewer.sync_browser_streams(window, cx);
                assert!(notice(viewer).is_none());
                assert!(!viewer.browsers.set_notice(1, line.into()), "a stopped stream can set a notice");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_notice_dismiss_button_does_not_click_the_page() {
        use gpui::{PlatformInput, point};
        with_page(|cx, handle, events| {
            let position = point(px(283.), px(188.));
            handle.update(cx, |viewer, _, _| {
                viewer.browsers.typing = None;
                viewer.browsers.jobs[0].as_mut().unwrap().picture.as_mut().unwrap().image =
                    std::sync::Arc::new(gpui::RenderImage::new([image::Frame::new(image::RgbaImage::new(2, 1))]));
                viewer.browser_at(xy(position), true).expect("the dismiss button must cover the page");
                viewer.browsers.set_notice(1, "Host refused the camera or microphone".into());
            }).unwrap();
            let window: gpui::AnyWindowHandle = handle.into();
            window.update(cx, |_, window, cx| {
                window.draw(cx).clear(cx);
                window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left, position,
                    modifiers: Modifiers::default(), click_count: 1, first_mouse: false,
                }), cx);
            }).unwrap();
            handle.update(cx, |viewer, _, _| {
                let page = viewer.scene.as_ref().unwrap().object("obj_page").unwrap();
                assert!(viewer.browsers.notice(page).is_none());
                assert!(events.is_empty(), "dismissing the notice interacted with the page");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn keys_for_the_viewers_own_page_that_ended_never_reach_the_board() {
        with_page(|cx, handle, _events| {
            handle.update(cx, |viewer, window, cx| {
                type Page<'a> = Context<'a, Viewer>;
                let key = |viewer: &mut Viewer, key: &'static str, window: &mut Window, cx: &mut Page| {
                    let keystroke = Keystroke::parse(key).unwrap();
                    let event = KeyDownEvent { native_key_code: None, keystroke, is_held: false, prefer_character_input: false };
                    viewer.browser_key(&event, false, window, cx)
                };
                let enter = |viewer: &mut Viewer| {
                    let (job, events) = job(7, "obj_page", 8);
                    viewer.browsers.jobs[LOCAL] = Some(job);
                    viewer.browsers.type_in(7);
                    events
                };
                viewer.browsers.jobs[0] = None;
                viewer.browsers.sync(Some((1, 1)), window);
                // The page ends by itself while the user types.
                drop(enter(viewer));
                assert!(key(viewer, "q", window, cx) && key(viewer, "backspace", window, cx), "a key for the page is the board's");
                assert!(key(viewer, "escape", window, cx));
                assert!(!key(viewer, "q", window, cx), "Esc did not leave");
                // A frame is drawn before the viewer has heard of the end.
                drop(enter(viewer));
                viewer.browsers.visible("brd", &[], None, window, cx);
                viewer.browsers.jobs[LOCAL] = None;
                assert!(key(viewer, "q", window, cx), "a frame gave the board the page's keys");
                viewer.browsers.blur();
                assert!(!key(viewer, "q", window, cx), "a click did not leave");
                // The board is opened again under the page.
                let _events = enter(viewer);
                viewer.browsers.sync(Some((1, 2)), window);
                assert!(key(viewer, "q", window, cx), "a reconnect gave the board the page's keys");
                viewer.browsers.blur();
                // The connection drops, which the viewer hears of before the page has ended.
                let _events = enter(viewer);
                viewer.reset_input("Disconnected", true);
                assert!(key(viewer, "q", window, cx), "a lost connection gave the board the page's keys");
                viewer.browsers.blur();
                // The user ends it, and goes on with the board.
                let _events = enter(viewer);
                viewer.browsers.end_local(7);
                assert!(!key(viewer, "q", window, cx));
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn closing_a_stream_after_mouse_down_does_not_capture_the_pointer() {
        use gpui::{MouseButton, point};
        with_page(|cx, handle, events| {
            handle.update(cx, |viewer, _, cx| {
                let at = [150., 100.];
                let target = viewer.browser_at(at, true).unwrap();
                let modifiers = Modifiers::default();
                viewer.browsers.typing = None;
                viewer.selection.clear();
                assert!(viewer.browsers.send(target.ticket, target.mouse("down", at, 1, modifiers)));
                assert_eq!(next_event(&events)["action"], "down");
                drop(events);

                assert!(viewer.capture_browser_press(target, MouseButton::Left, at, 1));
                assert_eq!(viewer.selection.single(), None);
                assert!(viewer.browsers.typing.is_none());
                assert!(!viewer.browser_release(&MouseUpEvent {
                    button: MouseButton::Left, position: point(px(150.), px(100.)),
                    modifiers, click_count: 1,
                }, cx));
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn late_file_picker_and_read_completions_cannot_answer_a_closed_or_restarted_dialog() {
        use easl_desktop::browser_surface::{AnswerOutcome, Dialog, SurfaceFile};
        with_page(|cx, handle, events| {
            handle.update(cx, |viewer, window, cx| {
                let stage = |viewer: &mut Viewer, ticket| {
                    let mut dialog = PageDialog::new(ticket, Dialog {
                        id: "dlg_file".into(), origin: "example.test".into(), message: String::new(),
                        kind: DialogKind::File { multiple: false, accept: vec![], take: easl_desktop::browser_surface::Take::Contents },
                    }, 1);
                    assert!(dialog.begin_file().is_some());
                    viewer.browsers.dialogs.push_back(dialog);
                };
                let files = || Ok(Some(AnswerValue::Files(vec![SurfaceFile {
                    name: "local.txt".into(), mime: "text/plain", modified: None, data: "YQ==".into(),
                }])));
                stage(viewer, 1);
                assert!(viewer.browser_file_active(1, "dlg_file"));
                viewer.browser_output(0, Output::DialogClosed("dlg_file".into()), window, cx);
                assert!(!viewer.browser_file_active(1, "dlg_file"));
                viewer.browser_files_chosen(1, "dlg_file", files(), window, cx);
                assert!(events.is_empty());

                let (new_job, new_events) = job(2, "obj_page", 8);
                viewer.browsers.jobs[0] = Some(new_job);
                stage(viewer, 2);
                assert!(!viewer.browser_file_active(1, "dlg_file"));
                viewer.browser_files_chosen(1, "dlg_file", files(), window, cx);
                assert!(new_events.is_empty(), "stale file bytes reached the restarted stream");

                viewer.browser_files_chosen(2, "dlg_file", Err("Choose one file."), window, cx);
                assert!(matches!(new_events.try_recv(), Ok(Input::Answer(Answer { value: AnswerValue::Cancel, .. }))));
                let page = viewer.scene.as_ref().unwrap().object("obj_page").unwrap();
                assert_eq!(viewer.browsers.notice(page).unwrap().1.line.as_ref(), "Upload cancelled. Choose one file.");
                viewer.browser_dialog_answered(2, "dlg_file", AnswerOutcome::Failed, window, cx);
                let page = viewer.scene.as_ref().unwrap().object("obj_page").unwrap();
                assert_eq!(viewer.browsers.notice(page).unwrap().1.line.as_ref(), "Upload was not completed. Check the page before trying again.");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn oversized_platform_ime_commit_or_unmark_keeps_the_prompt_open() {
        use gpui::{EntityInputHandler, MouseButton, PlatformInput, point};
        with_page(|cx, handle, events| {
            let any: gpui::AnyWindowHandle = handle.into();
            let default = "a".repeat(PROMPT_BYTES - 2);
            let click = |window: &mut Window, cx: &mut gpui::App, ok, y| {
                window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(window.viewport_size().width / 2. + px(if ok { 195. } else { 140. }), px(y)),
                    modifiers: Modifiers::default(), click_count: 1, first_mouse: false,
                }), cx);
            };
            for unmark in [false, true] {
                for accept in [true, false] {
                    handle.update(cx, |viewer, window, cx| {
                        viewer.browser_output(0, Output::Dialog(easl_desktop::browser_surface::Dialog {
                            id: "dlg_prompt".into(), origin: String::new(), message: "Name?".into(),
                            kind: DialogKind::Prompt(default.clone()),
                        }), window, cx);
                        viewer.replace_and_mark_text_in_range(None, "界", None, window, cx);
                    }).unwrap();
                    any.update(cx, |_, window, cx| window.draw(cx).clear(cx)).unwrap();

                    handle.update(cx, |viewer, window, cx| {
                        if unmark {
                            viewer.unmark_text(window, cx);
                        } else {
                            viewer.replace_text_in_range(None, "界", window, cx);
                        }
                        let prompt = viewer.browsers.dialog().unwrap().prompt().unwrap();
                        assert!(prompt.limit_hit(), "platform IME refusal did not show the limit");
                        assert_eq!(prompt.composition.text(), "界");
                        assert_eq!(prompt.input.text(), default);
                    }).unwrap();
                    any.update(cx, |_, window, cx| {
                        if unmark {
                            // X11 unmarks before the mouse-down against the original layout.
                            click(window, cx, true, 177.);
                        } else {
                            assert!(window.dispatch_keystroke(Keystroke::parse("enter").unwrap(), cx));
                        }
                        assert!(events.is_empty(), "the page received an answer without the composed text");
                    }).unwrap();
                    handle.update(cx, |viewer, window, cx| {
                        let prompt = viewer.browsers.dialog().unwrap().prompt().unwrap();
                        assert!(prompt.limit_hit());
                        assert_eq!(prompt.composition.text(), "界");
                        if accept {
                            viewer.replace_and_mark_text_in_range(None, "é", None, window, cx);
                        }
                    }).unwrap();
                    any.update(cx, |_, window, cx| {
                        window.draw(cx).clear(cx);
                        click(window, cx, accept, 201.);
                    }).unwrap();
                    let Input::Answer(answer) = events.try_recv().unwrap() else { panic!("expected the prompt answer") };
                    assert_eq!(answer.accept(), accept);
                    if accept {
                        assert!(matches!(answer.value, AnswerValue::Text(text) if text == format!("{default}é")));
                    } else {
                        assert!(matches!(answer.value, AnswerValue::Cancel));
                    }
                    handle.update(cx, |viewer, _, _| {
                        assert!(viewer.browsers.dialog().is_none());
                    }).unwrap();
                }
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn page_dialog_releases_held_keys_before_mouse_or_keyboard_answer() {
        use gpui::{KeyUpEvent, MouseButton, PlatformInput, point};
        with_page(|cx, handle, events| {
            for click in [true, false] {
                let enter = Keystroke::parse("enter").unwrap();
                let tab = Keystroke::parse("shift-tab").unwrap();
                handle.update(cx, |viewer, window, cx| {
                    let browsers = &mut viewer.browsers;
                    browsers.fallback_down(1, &enter, key(&enter, true, false).unwrap());
                    assert!(browsers.send(1, key(&tab, true, false).unwrap()));
                    browsers.releases.insert(23, (1, key(&tab, false, false).unwrap()));
                    for code in [36, 48] {
                        let down = next_event(&events);
                        assert_eq!(down["action"], "down");
                        assert_eq!(down["code"], code);
                    }

                    viewer.browser_output(0, alert(), window, cx);
                    let mut released = [next_event(&events), next_event(&events)].map(|up| {
                        assert_eq!(up["action"], "up");
                        up["code"].as_u64().unwrap()
                    });
                    released.sort_unstable();
                    assert_eq!(released, [36, 48]);
                }).unwrap();

                let handle: gpui::AnyWindowHandle = handle.into();
                handle.update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    assert!(window.dispatch_keystroke(Keystroke::parse("x").unwrap(), cx));
                    assert!(events.is_empty(), "dialog typing reached the page");
                    if click {
                        window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                            button: MouseButton::Left,
                            position: point(window.viewport_size().width / 2. + px(195.), px(137.)),
                            modifiers: Modifiers::default(), click_count: 1, first_mouse: false,
                        }), cx);
                    } else {
                        assert!(window.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx));
                    }
                    let Input::Answer(answer) = events.try_recv().unwrap() else { panic!("expected the dialog answer") };
                    assert_eq!(answer.dialog, "dlg_alert");
                    assert!(answer.accept());
                    for keystroke in [enter, tab, Keystroke::parse("escape").unwrap()] {
                        window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { native_key_code: None, keystroke }), cx);
                    }
                    assert!(events.is_empty(), "a physical release sent a second key-up");
                }).unwrap();
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn scroll_handoff_survives_a_dialog_but_a_cancelled_gesture_cannot_pan() {
        with_page(|cx, window, events| {
            window.update(cx, |viewer, window, cx| {
                let mut scroll = ScrollEvent {
                    position: gpui::point(px(100.), px(100.)),
                    delta: ScrollDelta::Pixels(gpui::point(px(0.), px(12.))),
                    touch_phase: TouchPhase::Started,
                    source: gpui::ScrollSource::Touch,
                    ..Default::default()
                };
                let viewport = viewer.viewport(window);
                let offset = viewer.camera.offset;
                assert!(viewer.content_scroll(&scroll, false, viewport, cx));
                let id = next_event(&events)["gesture"].as_u64().unwrap();
                viewer.browser_output(0, alert(), window, cx);
                assert!(events.is_empty());
                viewer.browser_output(0, Output::ScrollUnhandled(id), window, cx);
                assert_eq!(viewer.camera.offset, [offset[0], offset[1] + 12.]);

                viewer.browser_output(0, Output::DialogClosed("dlg_alert".into()), window, cx);
                let offset = viewer.camera.offset;
                assert!(viewer.content_scroll(&scroll, false, viewport, cx));
                let id = next_event(&events)["gesture"].as_u64().unwrap();
                scroll.touch_phase = TouchPhase::Cancelled;
                assert!(viewer.content_scroll(&scroll, false, viewport, cx));
                let cancelled = next_event(&events);
                assert_eq!(cancelled["gesture"], id);
                assert_eq!(cancelled["phase"], 16);
                assert_eq!(cancelled["dx"], 0.);
                assert_eq!(cancelled["dy"], 0.);
                viewer.browser_output(0, Output::ScrollUnhandled(id), window, cx);
                assert_eq!(viewer.camera.offset, offset);

                scroll.touch_phase = TouchPhase::Started;
                assert!(viewer.content_scroll(&scroll, false, viewport, cx));
                let id = next_event(&events)["gesture"].as_u64().unwrap();
                scroll.delta = ScrollDelta::Pixels(gpui::point(px(0.), px(0.)));
                scroll.touch_phase = TouchPhase::Ended;
                assert!(viewer.content_scroll(&scroll, false, viewport, cx));
                assert_eq!(next_event(&events)["phase"], 8);
                scroll.touch_phase = TouchPhase::Moved;
                scroll.delta = ScrollDelta::Pixels(gpui::point(px(0.), px(12.)));
                assert!(viewer.content_scroll(&scroll, false, viewport, cx));
                assert_eq!(next_event(&events)["momentum"], 1);

                scroll.touch_phase = TouchPhase::Started;
                assert!(viewer.content_scroll(&scroll, false, viewport, cx));
                let cancelled = next_event(&events);
                assert_eq!(cancelled["gesture"], id);
                assert_eq!(cancelled["momentum"], 16);
                let restarted = next_event(&events);
                assert_ne!(restarted["gesture"], id);
                assert_eq!(restarted["phase"], 1);
                viewer.browser_output(0, Output::ScrollUnhandled(id), window, cx);
                assert_eq!(viewer.camera.offset, offset);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_zero_delta_browser_start_routes_motion_even_after_the_pointer_leaves() {
        with_page(|cx, handle, events| {
            handle.update(cx, |viewer, window, cx| {
                let viewport = viewer.viewport(window);
                let offset = viewer.camera.offset;
                let over_page = gpui::point(px(100.), px(100.));
                let over_canvas = gpui::point(px(350.), px(100.));
                let zero = ScrollDelta::Pixels(gpui::point(px(0.), px(0.)));
                let mut scroll = ScrollEvent { position: over_page, delta: zero,
                    touch_phase: TouchPhase::Started, source: gpui::ScrollSource::Touch, ..Default::default() };
                for phase in [TouchPhase::Started, TouchPhase::Moved, TouchPhase::Ended, TouchPhase::Started] {
                    scroll.touch_phase = phase;
                    assert!(viewer.content_scroll(&scroll, false, viewport, cx));
                    assert!(events.is_empty(), "a gesture without motion sent a browser event");
                    assert_eq!(viewer.camera.offset, offset);
                }
                scroll.position = over_canvas;
                scroll.touch_phase = TouchPhase::Moved;
                scroll.delta = ScrollDelta::Pixels(gpui::point(px(0.), px(12.)));
                assert!(viewer.content_scroll(&scroll, false, viewport, cx));
                let event = next_event(&events);
                assert_eq!(event["phase"], 1);
                assert_eq!(event["dy"], 12.);
                assert_eq!(viewer.camera.offset, offset);
                viewer.browser_output(0, Output::ScrollUnhandled(event["gesture"].as_u64().unwrap()), window, cx);
                assert_eq!(viewer.camera.offset, [offset[0], offset[1] + 12.]);

                scroll.position = over_canvas;
                scroll.touch_phase = TouchPhase::Started;
                scroll.delta = zero;
                assert!(!viewer.content_scroll(&scroll, false, viewport, cx));
                assert!(events.is_empty(), "a zero-delta canvas start reached the browser");
                scroll.position = over_page;
                scroll.touch_phase = TouchPhase::Moved;
                scroll.delta = ScrollDelta::Pixels(gpui::point(px(0.), px(5.)));
                assert!(!viewer.content_scroll(&scroll, false, viewport, cx));
                assert!(events.is_empty(), "crossing onto the browser changed the canvas gesture's owner");
                scroll.touch_phase = TouchPhase::Started;
                assert!(viewer.content_scroll(&scroll, false, viewport, cx));
                assert_eq!(next_event(&events)["dy"], 5.);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_canvas_edit_drag_invalidates_an_outstanding_browser_handoff() {
        use gpui::{MouseButton, PlatformInput, point};
        with_page(|cx, handle, events| {
            let position = point(px(100.), px(100.));
            let (gesture, offset) = handle.update(cx, |viewer, window, cx| {
                let scroll = ScrollEvent { position, touch_phase: TouchPhase::Started,
                    delta: ScrollDelta::Pixels(point(px(0.), px(12.))), ..Default::default() };
                assert!(viewer.content_scroll(&scroll, false, viewer.viewport(window), cx));
                viewer.browsers.typing = None;
                viewer.scene.as_mut().unwrap().opening = Some("o1".into());
                viewer.tool = Tool::Move;
                (next_event(&events)["gesture"].as_u64().unwrap(), viewer.camera.offset)
            }).unwrap();
            let window: gpui::AnyWindowHandle = handle.into();
            window.update(cx, |_, window, cx| {
                window.draw(cx).clear(cx);
                window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left, position, modifiers: Modifiers::default(),
                    click_count: 1, first_mouse: false,
                }), cx);
            }).unwrap();

            handle.update(cx, |viewer, window, cx| {
                assert!(matches!(viewer.drag, Some(super::super::Drag::Object(_))));
                let cancel = next_event(&events);
                assert_eq!(cancel["gesture"], gesture);
                assert_eq!(cancel["phase"], 16);
                viewer.browser_output(0, Output::ScrollUnhandled(gesture), window, cx);
                assert_eq!(viewer.camera.offset, offset);
            }).unwrap();
            window.update(cx, |_, window, cx| {
                window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left, position, modifiers: Modifiers::default(), click_count: 1,
                }), cx);
            }).unwrap();
            handle.update(cx, |viewer, window, cx| {
                assert!(viewer.drag.is_none());
                viewer.browser_output(0, Output::ScrollUnhandled(gesture), window, cx);
                assert_eq!(viewer.camera.offset, offset);
            }).unwrap();
        });
    }

    #[test]
    fn key_events_require_the_single_selected_typing_stream() {
        let mut tiles = Browsers::default();
        let (job, events) = job(1, "obj_page", 2);
        tiles.jobs[0] = Some(job);
        assert_eq!(tiles.typing_ticket(Some("obj_page")), None);
        tiles.typing = Some(1);
        assert_eq!(tiles.typing_ticket(None), None);
        assert_eq!(tiles.typing_ticket(Some("obj_other")), None);
        let ticket = tiles.typing_ticket(Some("obj_page")).unwrap();
        let keystroke = Keystroke {
            key: "a".into(),
            modifiers: Modifiers::default(),
            key_char: Some("A".into()),
        };
        assert!(tiles.send(ticket, key(&keystroke, true, false).unwrap()));
        assert_eq!(
            next_event(&events),
            json!({"kind":"key", "action":"down", "code":0, "plain":"a", "chars":"A", "mods":0, "repeat":false})
        );
        tiles.jobs[0].as_mut().unwrap().cancel();
        assert_eq!(tiles.typing_ticket(Some("obj_page")), None);
    }

    #[test]
    fn keys_for_a_page_that_ended_by_itself_never_reach_the_board() {
        for by_itself in [true, false] {
            let mut tiles = Browsers::default();
            let (job, events) = job(1, "obj_page", 2);
            tiles.jobs[LOCAL] = Some(job);
            tiles.typing = Some(1);
            // The page takes no more before the viewer hears that it ended, and a frame comes in between.
            let _events = (!by_itself).then_some(events);
            tiles.end_local(1);
            assert_eq!(tiles.stray("a"), by_itself);
        }
    }

    #[test]
    fn pointer_uses_page_coordinates_inside_the_letterbox() {
        let fit = fit(
            Frame {
                x: 20.,
                y: 40.,
                w: 600.,
                h: 400.,
            },
            [300., 100.],
        );
        let target = Target {
            ticket: 1,
            fit,
            size: [900., 300.],
        };
        assert_eq!(target.point([320., 240.]), [450., 150.]);
        assert_eq!(target.point([0., 600.]), [0., 300.]);
    }

    #[test]
    fn clipboard_chords_never_enter_the_raw_key_path() {
        for macos in [true, false] {
            for shift in [false, true] {
                let modifiers = Modifiers {
                    platform: macos,
                    control: !macos,
                    shift,
                    ..Default::default()
                };
                for (name, expected) in [
                    ("v", ClipboardChord::Paste),
                    ("c", ClipboardChord::Copy),
                    ("x", ClipboardChord::Cut),
                ] {
                    let stroke = Keystroke { key: name.into(), key_char: None, modifiers };
                    assert_eq!(page_key_down(&stroke, false, macos), Err(expected));
                }
            }
        }
        let super_v = Keystroke {
            key: "v".into(),
            key_char: None,
            modifiers: Modifiers { platform: true, ..Default::default() },
        };
        assert_eq!(page_key_down(&super_v, false, false), Err(ClipboardChord::Suppress));
    }

    #[test]
    fn full_input_queue_drops_motion_and_scroll_but_not_a_button_release() {
        let mut tiles = Browsers::default();
        let (job, events) = job(1, "obj_page", INPUTS);
        tiles.jobs[0] = Some(job);
        for _ in 0..INPUTS {
            assert!(tiles.send(1, json!({"kind":"mouse", "action":"move"})));
        }
        for _ in 0..INPUTS {
            for event in [
                json!({"kind":"mouse", "action":"move"}),
                json!({"kind":"mouse", "action":"drag"}),
                json!({"kind":"scroll"}),
            ] {
                assert!(!tiles.send(1, event));
            }
        }
        assert!(!events.is_closed());
        assert_eq!(next_event(&events)["action"], "move");
        assert!(tiles.send(1, json!({"kind":"mouse", "action":"down"})));
        assert!(!tiles.send(1, json!({"kind":"mouse", "action":"up"})));
        assert!(events.is_closed());
    }

    /// What the page got since the last look: the action of a mouse event, else the kind of the event.
    fn got(events: &Receiver<Input>) -> Vec<String> {
        std::iter::from_fn(|| events.try_recv().ok()).map(|input| match input {
            Input::Event(event) => event["action"].as_str().or(event["kind"].as_str()).unwrap().to_owned(),
            _ => panic!("not an event"),
        }).collect()
    }

    /// Gives the page of `slot` what was kept for it, as when it shows.
    fn give(tiles: &mut Browsers, slot: usize) {
        let job = tiles.jobs[slot].as_mut().unwrap();
        let ticket = job.ticket;
        if let Some(held) = job.held.take() {
            tiles.release_held(ticket, held.inputs.into_inner());
        }
    }

    fn mouse(action: &str) -> Value {
        json!({"kind":"mouse", "action":action})
    }

    /// Browsers with one page that is still to come, and what it gets.
    fn awaiting() -> (Browsers, Receiver<Input>) {
        let mut tiles = Browsers::default();
        let (job, events) = job(1, "obj_page", INPUTS);
        tiles.jobs[0] = Some(job);
        (tiles, events)
    }

    #[test]
    fn a_long_drag_in_an_awaited_page_keeps_its_end_and_its_release() {
        let (mut tiles, events) = awaiting();
        tiles.hold(1);
        assert!(tiles.send(1, mouse("down")));
        for x in 0..2 * INPUTS {
            assert!(tiles.send(1, json!({"kind":"mouse", "action":"drag", "x":x})));
        }
        assert!(tiles.send(1, mouse("up")));
        give(&mut tiles, 0);
        assert_eq!(next_event(&events)["action"], "down");
        assert_eq!(next_event(&events)["x"], 2 * INPUTS - 1);
        assert_eq!(got(&events), ["up"]);
    }

    #[test]
    fn an_awaited_page_gets_no_press_without_its_release() {
        let (mut tiles, events) = awaiting();
        tiles.hold(1);
        assert!(tiles.send(1, mouse("down")));
        for _ in 0..INPUTS {
            tiles.send(1, json!({"kind":"key"}));
        }
        assert!(!tiles.send(1, mouse("up")));
        give(&mut tiles, 0);
        assert_eq!(got(&events), [""; 0]);
        // The next click starts over.
        tiles.hold(1);
        assert!(tiles.send(1, mouse("down")));
        tiles.hold(1);
        assert!(tiles.send(1, mouse("up")));
        for _ in 0..INPUTS {
            tiles.send(1, json!({"kind":"key"}));
        }
        tiles.hold(1);
        assert!(tiles.send(1, mouse("down")), "what was too much keeps the next click out");
        give(&mut tiles, 0);
        assert_eq!(got(&events), ["down"]);
    }

    #[test]
    fn what_was_kept_does_not_close_a_stream_that_has_events_waiting() {
        let (mut tiles, events) = awaiting();
        assert!(tiles.send(1, json!({"kind":"scroll"})));
        assert!(tiles.send(1, json!({"kind":"scroll"})));
        tiles.hold(1);
        tiles.type_in(1);
        for _ in 0..INPUTS - 2 {
            assert!(tiles.send(1, json!({"kind":"key"})));
        }
        give(&mut tiles, 0);
        assert!(!events.is_closed());
        assert_eq!(got(&events), ["scroll", "scroll", "focus"]);
        assert!(tiles.stray("a"));
    }

    #[test]
    fn a_page_that_the_user_left_does_not_get_what_was_kept_for_it() {
        let (mut tiles, first) = awaiting();
        let (other, second) = job(2, "obj_other", INPUTS);
        tiles.jobs[1] = Some(other);
        tiles.hold(1);
        assert!(tiles.send(1, mouse("down")));
        tiles.type_in(1);
        assert!(tiles.send(1, mouse("up")));
        // A press keeps the click for its page before the other one loses the keys.
        tiles.hold(2);
        assert!(tiles.send(2, mouse("down")));
        tiles.blur();
        tiles.type_in(2);
        give(&mut tiles, 0);
        give(&mut tiles, 1);
        assert_eq!(next_event(&first)["on"], false);
        assert_eq!(got(&first), [""; 0]);
        assert_eq!(got(&second), ["down", "focus"]);
    }

    #[test]
    fn a_click_long_after_the_first_gives_an_awaited_page_the_keys_again() {
        let (mut tiles, events) = awaiting();
        tiles.hold(1);
        assert!(tiles.send(1, mouse("down")));
        tiles.type_in(1);
        tiles.jobs[0].as_mut().unwrap().held.as_mut().unwrap().since -= HOLD;
        tiles.hold(1);
        assert!(tiles.send(1, mouse("down")));
        give(&mut tiles, 0);
        assert_eq!(next_event(&events)["on"], true);
        assert_eq!(got(&events), ["down"]);
    }

    #[test]
    fn a_page_in_trouble_does_not_get_what_was_kept_for_it_when_it_loads_again() {
        let (mut tiles, events) = awaiting();
        tiles.hold(1);
        assert!(tiles.send(1, mouse("down")));
        tiles.type_in(1);
        let a = Keystroke::parse("a").unwrap();
        assert!(tiles.fallback_down(1, &a, json!({"kind":"key"})));
        tiles.page_changed(0, PageState { trouble: Some("gone".into()), ..Default::default() });
        tiles.page_changed(0, PageState::default());
        give(&mut tiles, 0);
        assert_eq!(next_event(&events)["on"], false);
        assert_eq!(got(&events), [""; 0]);
        assert!(tiles.stray("b"));
    }

    #[test]
    fn pictures_that_show_nothing_to_compare_do_not_look_alike() {
        let picture = |size: [f64; 2]| {
            let pixels = image::RgbaImage::from_pixel(298, 170, image::Rgba([255; 4]));
            let image = Arc::new(gpui::RenderImage::new([image::Frame::new(pixels)]));
            Picture { image, size, painted: channel::bounded(1).0 }
        };
        let whole = picture([298., 170.]);
        assert!(alike(&whole, &whole, [1., 1.]), "a click near the edge of the page");
        for size in [[-298., 170.], [298., -170.], [-298., -170.], [0., 0.], [1e9, 1e9]] {
            let none = picture(size);
            // Near a corner, where a negative size would turn a range around.
            assert!(!alike(&whole, &none, [10., 10.]), "{size:?}");
            assert!(!alike(&none, &none, [10., 10.]), "{size:?}");
        }
    }

    #[test]
    fn fallback_key_up_goes_only_to_its_key_down_owner() {
        let mut tiles = Browsers::default();
        let (first, first_events) = job(1, "obj_first", 2);
        let (second, second_events) = job(2, "obj_second", 2);
        tiles.jobs[0] = Some(first);
        tiles.jobs[1] = Some(second);
        let stroke = Keystroke { key: "a".into(), key_char: None, modifiers: Modifiers::default() };

        tiles.fallback_down(1, &stroke, key(&stroke, true, false).unwrap());
        assert_eq!(next_event(&first_events)["action"], "down");
        tiles.fallback_release(Some(2), &stroke.key);
        tiles.fallback_release(Some(1), &stroke.key);
        assert!(first_events.is_empty() && second_events.is_empty());

        tiles.fallback_down(2, &stroke, key(&stroke, true, false).unwrap());
        assert_eq!(next_event(&second_events)["action"], "down");
        tiles.fallback_release(Some(2), &stroke.key);
        let up = next_event(&second_events);
        assert_eq!(up["action"], "up");
        assert_eq!(up["plain"], "a");
    }

    #[test]
    fn browser_undo_and_redo_use_the_drawers_command_z_keys() {
        for (name, shift, replay) in [("z", false, Replay::Undo), ("z", true, Replay::Redo), ("y", false, Replay::Redo)] {
            let stroke = Keystroke {
                key: name.into(),
                key_char: Some("\u{1a}".into()),
                modifiers: Modifiers { control: true, shift, ..Modifiers::default() },
            };
            let (down, up) = (page_key_down(&stroke, true, false).unwrap().unwrap(), page_key_up(&stroke, false).unwrap());
            let redo = replay == Replay::Redo;
            for (event, action, repeating) in [(down, "down", true), (up, "up", false)] {
                assert_eq!(event, json!({"kind":"key","code":6,"plain":"z",
                    "chars":if redo {"Z"} else {"z"}, "mods":(1 << 20) | (u32::from(redo) << 17),
                    "action":action,"repeat":repeating}));
            }
        }
        let unrelated = Keystroke { key: "b".into(), key_char: None, modifiers: Modifiers { control: true, ..Modifiers::default() } };
        assert_eq!(page_key_down(&unrelated, false, false).unwrap().unwrap()["mods"], 1 << 18);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn redo_release_uses_the_key_down_chord() {
        let mut tiles = Browsers::default();
        let (job, events) = job(1, "obj_page", 2);
        tiles.jobs[0] = Some(job);
        let stroke = Keystroke {
            key: "y".into(),
            key_char: None,
            modifiers: Modifiers { control: true, ..Modifiers::default() },
        };
        assert!(tiles.fallback_down(1, &stroke, page_key_down(&stroke, false, false).unwrap().unwrap()));
        tiles.fallback_release(Some(1), &stroke.key);
        let down = next_event(&events);
        let up = next_event(&events);
        assert_eq!((down["action"].as_str(), up["action"].as_str()), (Some("down"), Some("up")));
        assert_eq!(down["code"], 6);
        assert_eq!(down["code"], up["code"]);
        assert_eq!(down["mods"], up["mods"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn captured_drag_uses_current_bounds_even_over_another_tile() {
        use gpui::{MouseButton, point};
        use std::sync::Arc;
        gpui_platform::headless().run(|cx| {
            let window = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                super::super::open(
                    crate::Launch { source: crate::Source::Reply(Default::default()), board: Some("brd_preview".into()), no_recent: true },
                    window, cx,
                )
            }).unwrap();
            window.update(cx, |viewer, window, cx| {
                let object = |id, x, z| json!({
                    "id":id, "type":"browser", "rev":1, "z":z,
                    "frame":{"x":x, "y":0, "w":300, "h":200}, "props":{}
                });
                let snapshot = json!({
                    "board":"brd_preview", "root":"/board", "revision":1,
                    "objects":[object("obj_page", 0, 0), object("obj_other", 750, 1)]
                });
                viewer.scene = Some(Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap()));
                viewer.availability = super::super::Availability::Live;
                viewer.tool = Tool::Select;
                viewer.camera = Default::default();
                let image = Arc::new(gpui::RenderImage::new([image::Frame::new(image::RgbaImage::new(3, 1))]));
                let [events, other] = [(0, "obj_page"), (1, "obj_other")].map(|(slot, id)| {
                    let (mut job, events) = job(slot as u64 + 1, id, 4);
                    let (painted, _) = channel::bounded(1);
                    job.picture = Some(Picture { image: image.clone(), size: [298., 100.], painted });
                    viewer.browsers.jobs[slot] = Some(job);
                    events
                });
                let position = point(px(150.), px(110.));
                let modifiers = Modifiers::default();
                assert!(viewer.browser_press(&MouseDownEvent {
                    button: MouseButton::Left, position, modifiers, click_count: 1, first_mouse: false,
                }));
                assert_eq!(next_event(&events)["action"], "down");
                assert_eq!(next_event(&events)["kind"], "focus");

                let scene = viewer.scene.as_mut().unwrap();
                scene.objects[0].frame.x = 400.;
                scene.objects[1].frame.x = 0.;
                assert!(viewer.browser_move(&MouseMoveEvent {
                    position, pressed_button: Some(MouseButton::Left), modifiers,
                }, window, cx));
                let event = next_event(&events);
                assert_eq!(event["action"], "drag");
                assert_eq!(event["x"], 0.);

                viewer.scene.as_mut().unwrap().objects[0].frame.x = 75.;
                assert!(viewer.browser_release(&MouseUpEvent {
                    button: MouseButton::Left, position, modifiers, click_count: 1,
                }, cx));
                let event = next_event(&events);
                assert_eq!(event["action"], "up");
                assert!((event["x"].as_f64().unwrap() - 74.).abs() < 1e-9);
                assert!(other.is_empty());
            }).unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }
}
