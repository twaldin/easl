//! Pictures of a board for an agent, for the clipboard and for a file. A viewer of its own, in a
//! window that no display shows, draws them with the code that draws the board in the user's window,
//! and reads for itself what the tiles show. That the user's window knows better, such as what a
//! terminal shows, comes with the order.

use super::code_tiles::Layout as CodeLayout;
use super::note_tiles::Layout as NoteLayout;
use super::terminal_view::LentScreen;
use super::{
    Availability, BoardObject, Frame, Kind, Link, Scene, TILE_HEADER, Viewer, whole_rows,
};
use crate::offscreen::Offscreen;
use crate::palette::{INK, rgb};
use crate::settings;
use easl_desktop::CallTile;
use gpui::{Context, Div, RenderImage, SharedString, Window, div, prelude::*};
use image::RgbaImage;
use smol::channel::{self, Receiver, Sender};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

/// How long the viewer stays for the next picture, which then finds the notes and the files read.
const KEPT: Duration = Duration::from_secs(45);
/// How many tiles of a kind a picture reads at once, and the bytes that its images may take.
const TILES: usize = 512;
const IMAGE_BYTES: usize = 512 << 20;

/// What became of what a tile shows.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum State {
    Rendered,
    Placeholder(SharedString),
    Failed(SharedString),
}

impl State {
    pub(super) const LATE: Self = Self::Placeholder(SharedString::new_static(super::view_render::TIMED_OUT));
}

/// What the viewer leaves out of the picture that it draws now.
pub(super) struct Picture {
    pub(super) hidden: HashSet<String>,
    /// Without the dots of the board and the names of the authors.
    pub(super) plain: bool,
    /// Ink that this frame left undrawn.
    waits: bool,
}

impl Picture {
    pub(super) fn hides(&self, id: &str) -> bool {
        self.hidden.contains(id)
    }
}

/// The part of a board that a picture shows.
pub(super) struct View {
    pub(super) region: Frame,
    /// How many pixels a point of the board has.
    pub(super) scale: f64,
    pub(super) hidden: HashSet<String>,
    pub(super) plain: bool,
}

impl View {
    /// The picture's width and height in pixels.
    pub(super) fn pixels(&self) -> [u32; 2] {
        [self.region.w, self.region.h].map(|side| (side * self.scale).round().max(1.) as u32)
    }
}

/// What a tile shows that this viewer does not read for itself: a picture, and what to say of it.
pub(super) type Lent = (Option<Arc<RenderImage>>, Option<SharedString>);

pub(super) struct Order {
    pub(super) link: Link,
    pub(super) scene: Scene,
    pub(super) view: View,
    /// The tiles that show all that they hold, for which their frames have room.
    pub(super) whole: HashSet<String>,
    /// False: only how large what the tiles hold is.
    pub(super) drawn: bool,
    /// Pages and videos, by the tile.
    pub(super) stills: HashMap<String, Lent>,
    pub(super) browsers: HashMap<String, Lent>,
    pub(super) screens: HashMap<String, Result<LentScreen, String>>,
    /// The first row that each tile shows, where the user scrolled it.
    pub(super) scrolled: HashMap<String, f64>,
    pub(super) until: Instant,
}

/// What a tile shows, and how large all of it is at 100%.
pub(super) struct Told {
    pub(super) state: State,
    pub(super) content: Option<[f64; 2]>,
}

pub(super) struct Drawn {
    pub(super) scene: Scene,
    pub(super) picture: Option<RgbaImage>,
    pub(super) tiles: HashMap<String, Told>,
}

type Work = (Order, Sender<Result<Drawn, String>>);

/// The thread that draws, and how to know that it has ended.
struct Desk {
    works: mpsc::Sender<Work>,
    ended: Receiver<()>,
}

/// Takes the orders for pictures. It starts the thread that draws them for the first one, and again
/// once that has gone.
#[derive(Clone, Default)]
pub(super) struct Painter(Arc<Mutex<Option<Desk>>>);

fn lock(desk: &Mutex<Option<Desk>>) -> MutexGuard<'_, Option<Desk>> {
    desk.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Painter {
    pub(super) async fn draw(&self, order: Order) -> Result<Drawn, String> {
        let (reply, drawn) = channel::bounded(1);
        self.send((order, reply))?;
        drawn.recv().await.unwrap_or_else(|_| Err("the picture was not finished".into()))
    }

    fn send(&self, work: Work) -> Result<(), String> {
        let mut desk = lock(&self.0);
        let work = match &*desk {
            Some(desk) => match desk.works.send(work) {
                Ok(()) => return Ok(()),
                Err(mpsc::SendError(work)) => work,
            },
            None => work,
        };
        let (works, orders) = mpsc::channel();
        let _ = works.send(work);
        let (end, ended) = channel::bounded(1);
        let slot = self.0.clone();
        thread::Builder::new().name("pictures".into()).spawn(move || {
            let _end = end;
            serve(&orders, &slot);
        }).map_err(|err| format!("no thread for pictures: {err}"))?;
        *desk = Some(Desk { works, ended });
        Ok(())
    }

    /// Waits for the thread to end, which it does after the picture at hand.
    pub(super) fn stop(&self) -> impl Future<Output = ()> + use<> {
        let ended = lock(&self.0).take().map(|desk| desk.ended);
        async move {
            if let Some(ended) = ended {
                let _ = ended.recv().await;
            }
        }
    }
}

/// Draws one picture after the other, until none is asked for in a while.
fn serve(orders: &mpsc::Receiver<Work>, desk: &Mutex<Option<Desk>>) {
    let stage = Offscreen::new(|window, cx| cx.new(|cx| Viewer::for_pictures(window, cx)))
        .map_err(|err| format!("nothing draws off screen: {err:#}"));
    loop {
        let (order, reply) = match orders.recv_timeout(KEPT) {
            Ok(work) => work,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let mut desk = lock(desk);
                // One can have come while it was locked.
                let Ok(work) = orders.try_recv() else {
                    *desk = None;
                    break;
                };
                work
            }
        };
        if reply.is_closed() {
            continue;
        }
        let drawn = match &stage {
            Ok(stage) => draw(stage, order),
            Err(problem) => Err(problem.clone()),
        };
        let _ = reply.try_send(drawn);
    }
    if let Ok(stage) = stage {
        smol::block_on(stage.update(|viewer, _, _| viewer.stop_reading()));
    }
}

fn draw(stage: &Offscreen<Viewer>, order: Order) -> Result<Drawn, String> {
    let Order { link, scene, view, whole, drawn, stills, browsers, screens, scrolled, until } = order;
    let View { region, scale, .. } = view;
    let [width, height] = view.pixels();
    let show = |[first, last]: [u32; 2]| {
        // The window has as many pixels as the picture, wherever its points end.
        stage.resize([width, last - first].map(|side| f64::from(side) / scale), scale as f32);
        stage.update(|viewer, _, _| viewer.camera.offset = [-region.x, -region.y - f64::from(first) / scale]);
    };
    let lent: Vec<_> = stills.values().chain(browsers.values()).filter_map(|(image, _)| image.clone()).collect();
    show([0, height]);
    stage.update(|viewer, window, cx| {
        viewer.set_scene(link, scene, window);
        viewer.picture = Some(Picture { hidden: view.hidden, plain: view.plain, waits: false });
        viewer.hide_board_chrome = view.plain;
        viewer.notes.whole.clone_from(&whole);
        viewer.web.pictured = stills;
        viewer.browsers.show_pictures(browsers);
        viewer.terminals.show_screens(screens, window);
        cx.notify();
    });
    settle(stage, until);
    if !scrolled.is_empty() {
        stage.update(|viewer, _, _| scrolled.iter().for_each(|(id, row)| viewer.scroll_to(id, Some(*row))));
        settle(stage, until);
    }
    let picture: Result<_, String> = drawn.then(|| {
        let mut picture = stage.frame(Some([width, height])).expect("a frame was asked for")
            .map_err(|err| format!("the picture was not drawn: {err:#}"))?;
        for id in &whole {
            unroll(stage, id, &mut picture, (region, scale), show, until);
        }
        Ok(picture)
    }).transpose();
    stage.update(|viewer, window, _| {
        let tiles = viewer.told(window);
        for image in lent {
            // It only takes the image out of the atlas, and does not fail.
            let _ = window.drop_image(image);
        }
        scrolled.keys().for_each(|id| viewer.scroll_to(id, None));
        let scene = viewer.scene.take().expect("the picture is of a board");
        viewer.board_view.take();
        Ok(Drawn { scene, picture: picture?, tiles })
    })
}

/// Lets the tiles read what they show, until `until`.
fn settle(stage: &Offscreen<Viewer>, until: Instant) {
    loop {
        stage.frame(None);
        let done = stage.update(|viewer, _, _| {
            viewer.previews_idle() && !viewer.notes.draws_diagrams() && viewer.picture.as_ref().is_some_and(|picture| !picture.waits)
        });
        if done || Instant::now() >= until {
            return;
        }
        // Ink draws on without a word.
        let next = Instant::now() + Duration::from_millis(5);
        stage.turn(until.min(next));
    }
}

/// The rows of a note, a file or a diff on its tile: where on the board the first one is, how high
/// each is, and how many show of how many.
struct Rows {
    frame: Frame,
    top: f64,
    row: f64,
    shown: usize,
    all: usize,
}

/// Draws the rows of the tile `id` past those that a tile shows at once, however large it is: with
/// the tile scrolled and moved down by as much, so that each is drawn where it belongs.
fn unroll(
    stage: &Offscreen<Viewer>, id: &str, picture: &mut RgbaImage, (region, scale): (Frame, f64), show: impl Fn([u32; 2]),
    until: Instant,
) {
    let Some(Rows { frame, top, row, shown, all }) = stage.update(|viewer, _, _| viewer.rows(id)) else { return };
    let (width, height) = picture.dimensions();
    let pixel = |at: f64, side: u32| (at * scale - 1e-6).ceil().clamp(0., f64::from(side)) as u32;
    let [left, right] = [frame.x + 1., frame.x + frame.w - 1.].map(|x| pixel(x - region.x, width));
    let mut first = shown;
    while first < all && Instant::now() < until {
        let end = (first + shown).min(all);
        let [from, to] = [first, end].map(|n| pixel(top + n as f64 * row - region.y, height));
        if from < to {
            show([from, to]);
            let down = first as f64 * row;
            stage.update(|viewer, _, _| {
                viewer.reframe(id, Frame { y: frame.y + down, h: frame.h - down, ..frame });
                viewer.scroll_to(id, Some(first as f64));
            });
            settle(stage, until);
            if let Some(Ok(band)) = stage.frame(Some([width, to - from])) {
                let band = image::imageops::crop_imm(&band, left, 0, right - left, to - from).to_image();
                image::imageops::replace(picture, &band, left.into(), from.into());
            }
        }
        first = end;
    }
    show([0, height]);
    stage.update(|viewer, _, _| {
        viewer.reframe(id, frame);
        viewer.scroll_to(id, None);
    });
}

impl Viewer {
    fn for_pictures(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut viewer = Self::blank(false, None, false, window, cx);
        viewer.availability = Availability::Live;
        viewer.picture = Some(Picture { hidden: HashSet::new(), plain: true, waits: false });
        (viewer.notes.extra, viewer.code.extra) = (TILES, TILES);
        viewer.images.hold_more(IMAGE_BYTES);
        viewer
    }

    fn set_scene(&mut self, link: Link, scene: Scene, window: &mut Window) {
        if self.images.link.as_ref() != Some(&link) {
            // What the tiles hold is of a link by its number.
            self.link += 1;
            self.images.link = Some(link.clone());
            self.code.link = Some(link.clone());
            self.changes.link = Some(link.clone());
            self.notes.link = Some(link);
        }
        self.notes.reread_all();
        self.graphs.sync(self.link, Some(&scene));
        self.scene = Some(scene);
        self.board_view.take();
        self.generation += 1;
        self.sync_previews(window);
    }

    fn stop_reading(&mut self) -> impl Future<Output = ()> + use<> {
        let (images, code, changes, notes) = (self.images.stop(), self.code.stop(), self.changes.stop(), self.notes.stop());
        async move {
            images.await;
            code.await;
            changes.await;
            notes.await;
        }
    }

    /// The picture's frame: the board alone, in all of the window.
    pub(super) fn draw_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let size = window.viewport_size();
        let viewport = Frame { x: 0., y: 0., w: size.width.into(), h: size.height.into() };
        self.sync_previews(window);
        let ink = self.show_ink(viewport, window);
        if let Some(picture) = &mut self.picture {
            picture.waits = ink.pending;
        }
        let (board, _) = self.draw_board(viewport, ink.layers, window, cx);
        div().size_full().flex().flex_col().font_family(settings::ui_font()).text_color(rgb(INK)).child(board)
    }

    fn reframe(&mut self, id: &str, frame: Frame) {
        if let Some(object) = self.scene.as_mut().and_then(|scene| scene.objects.iter_mut().find(|object| object.id == id)) {
            object.frame = frame;
        }
        self.board_view.take();
        self.generation += 1;
    }

    /// Shows the rows of a tile from `row` on, or where it starts by itself.
    fn scroll_to(&mut self, id: &str, row: Option<f64>) {
        self.notes.scroll_to(id, row.unwrap_or_default());
        self.code.scroll_to(id, row);
        self.changes.scroll_to(id, row);
    }

    /// Where the user scrolled the tiles of the shown board that they scrolled.
    pub(super) fn scrolled(&self) -> HashMap<String, f64> {
        let objects = self.scene.iter().flat_map(|scene| &scene.objects);
        objects.filter_map(|object| {
            let row = match object.kind {
                Kind::Note => self.notes.offset(&object.id),
                Kind::Code => self.code.offset(&object.id),
                Kind::Changes => self.changes.offset(&object.id),
                _ => None,
            }?;
            (row > 0.).then(|| (object.id.clone(), row))
        }).collect()
    }

    fn rows(&self, id: &str) -> Option<Rows> {
        let object = self.scene.as_ref()?.object(id)?;
        let frame = object.frame;
        let (rows, row, all) = match object.kind {
            Kind::Note => {
                let layout = NoteLayout::new(frame, 1., object.content_zoom)?;
                (layout.rows, object.content_zoom, self.notes.pictured(id).1)
            }
            Kind::Code => {
                let layout = CodeLayout::new(object, frame, 1.)?;
                let (_, all, _) = self.code.pictured(object);
                (layout.rows, layout.row(), all)
            }
            _ => return None,
        };
        Some(Rows { frame, top: rows.y, row, shown: whole_rows(rows.h, row).max(1), all })
    }

    /// What became of the tiles, but for those whose content came with the order.
    fn told(&self, window: &Window) -> HashMap<String, Told> {
        let Some(scene) = &self.scene else { return HashMap::new() };
        let hides = |object: &BoardObject| self.picture.as_ref().is_some_and(|picture| picture.hides(&object.id));
        scene.objects.iter().filter(|object| !hides(object))
            .filter_map(|object| Some((object.id.clone(), self.told_of(object, window)?)))
            .collect()
    }

    fn told_of(&self, object: &BoardObject, window: &Window) -> Option<Told> {
        let body = [object.frame.w - 2., object.frame.h - TILE_HEADER - 2.].map(|side| side.max(0.));
        let of = |state| Told { state, content: Some(body) };
        if let Some(problem) = object.problem() {
            return Some(of(State::Failed(problem.label().into())));
        }
        // All rows, under what is over them on the tile.
        let content = || self.rows(&object.id).map(|rows| rows.top - object.frame.y - 1. - TILE_HEADER + rows.all as f64 * rows.row);
        Some(match &object.kind {
            Kind::Terminal | Kind::Browser | Kind::Html | Kind::Video => return None,
            Kind::Shape | Kind::Arrow | Kind::Group => Told { state: State::Rendered, content: None },
            Kind::Note => {
                let (state, _) = self.notes.pictured(&object.id);
                Told { state, content: content().map(|height| [body[0], height]) }
            }
            Kind::Code => {
                let (state, all, columns) = self.code.pictured(object);
                let width = super::code_tiles::width(all, columns, window) * object.content_zoom;
                Told { state, content: content().map(|height| [body[0].max(width), height]) }
            }
            Kind::Changes => {
                let (state, height) = self.changes.pictured(&object.id);
                Told { state, content: height.map(|height| [body[0], height * object.content_zoom]) }
            }
            Kind::Image => of(self.images.pictured(&object.id)),
            Kind::Question => {
                let more = self.questions.overflow(&object.id);
                Told { state: State::Rendered, content: Some([body[0], body[1] + more]) }
            }
            Kind::Diagram => of(match (object.graph(), object.knowledge(), object.calls()) {
                (Some(_), ..) => State::Rendered,
                (_, Some(Err(problem)), _) => State::Failed(problem.to_owned().into()),
                (.., Some(CallTile { error: Some(problem), .. })) => State::Failed(problem.clone().into()),
                _ => State::Placeholder("the graph is not built yet".into()),
            }),
            Kind::Unknown(kind) => of(State::Placeholder(format!("Easl Desktop draws no {kind} tiles").into())),
        })
    }
}
