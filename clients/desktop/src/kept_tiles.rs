//! What was last painted of each tile that can be read. A frame draws only the tiles that may have changed
//! and those that are used, and paints the others as they were: in place while the board moves, scaled
//! while it zooms, and drawn at the new zoom, a few in each frame, once that rests.

use super::board_view::{BoardView, Bounds as PaintBounds};
use super::image_tiles::Art;
use super::{Availability, CanvasHit, Viewer, overview, terminal_view, xy};
use crate::palette;
use easl_desktop::{BoardObject, Frame, Kind, Scene};
use gpui::{
    AnyElement, App, AppContext, Bounds, Context, Element, ElementId, Entity, GlobalElementId, InspectorElementId, IntoElement, LayoutId,
    MouseDownEvent, Painting, Pixels, PlatformInput, Task, Window,
};
use std::{
    cell::{Cell, RefCell}, collections::HashMap, hash::{DefaultHasher, Hash, Hasher}, rc::Rc, time::{Duration, Instant},
};

/// How many bytes the tiles that are out of view may still have.
const CACHE_BYTES: usize = 16 * 1024 * 1024;
/// How long the board stays where it is before it rests, and before it is not in use any more, when whatever
/// changes in it is drawn at once.
const REST: Duration = Duration::from_millis(30);
const SETTLES: Duration = Duration::from_millis(300);
/// How long a frame draws tiles that can wait, at rest and while the board moves. At a zoom that is new, a
/// tile's glyphs take most of its time.
const DRAWS: Duration = Duration::from_micros(2500);
const DRAWS_MOVING: Duration = Duration::from_micros(1000);
/// How many of them that is at most, and how many are drawn again while the board moves.
const EACH: usize = 24;
const EACH_MOVING: usize = 3;
/// How many tiles around the view a frame draws ahead.
const AHEAD: usize = 3;
/// How far a tile is stretched or shrunk before it is drawn again while the zoom moves.
const STRETCH: f64 = 1.5;

/// What was painted of a tile, by the frame that last drew it.
#[derive(Clone, Default)]
pub(super) struct Kept(Rc<RefCell<Option<Painting>>>);

impl Kept {
    fn there(&self, window: &Window) -> bool {
        self.0.borrow().as_ref().is_some_and(|painting| window.can_paint_again(painting))
    }

    fn bytes(&self) -> usize {
        self.0.borrow().as_ref().map_or(0, Painting::bytes)
    }

    pub(super) fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window) {
        if let Some(painting) = &*self.0.borrow() {
            window.paint_again(painting, bounds);
        }
    }
}

/// What the tiles of a frame took to draw.
#[derive(Default)]
struct Meter {
    /// Until the tiles that something can stand in for are left to the next frame.
    most: Duration,
    spent: Cell<Duration>,
    /// Whether one of them is drawn in any case, as the frame before drew none.
    first: Cell<bool>,
    drew: Cell<bool>,
    /// The tiles that were left.
    late: RefCell<Vec<String>>,
}

impl Meter {
    fn time<R>(&self, draw: impl FnOnce() -> R) -> R {
        let start = Instant::now();
        let result = draw();
        self.spent.set(self.spent.get() + start.elapsed());
        result
    }
}

/// How a tile is drawn, so that there is something of it to paint again.
pub(super) struct Drawing {
    kept: Kept,
    meter: Rc<Meter>,
    /// The tile that can wait, and what the frame shows of it if it has to.
    instead: Option<(String, overview::Tile)>,
}

impl Drawing {
    pub(super) fn record(self, tile: AnyElement) -> AnyElement {
        Recorded { tile, drawing: self }.into_any_element()
    }
}

struct Recorded {
    tile: AnyElement,
    drawing: Drawing,
}

impl Element for Recorded {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.drawing.meter.time(|| self.tile.request_layout(window, cx)), ())
    }

    fn prepaint(
        &mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), window: &mut Window,
        cx: &mut App,
    ) {
        self.drawing.meter.time(|| self.tile.prepaint(window, cx));
    }

    fn paint(
        &mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), _: &mut (),
        window: &mut Window, cx: &mut App,
    ) {
        let Drawing { kept, meter, instead } = &mut self.drawing;
        if let Some((id, instead)) = instead.take() {
            if meter.spent.get() >= meter.most && !meter.first.take() {
                meter.late.borrow_mut().push(id);
                return instead.paint_at(bounds, window);
            }
            meter.drew.set(true);
        }
        let painting = meter.time(|| window.record(bounds, |window| self.tile.paint(window, cx)));
        kept.0.replace(Some(painting));
    }
}

#[derive(Default)]
struct Entry {
    kept: Kept,
    /// What the tile showed, as far as that is known without building it.
    key: u64,
    /// Whether that is all it showed.
    whole: bool,
    /// The zoom that it was drawn at, and in which frame, and in which one before that.
    zoom: f64,
    drawn: u64,
    before: u64,
    /// Something may have changed in it since.
    old: bool,
    seen: u64,
}

impl Entry {
    /// Whether it has to be drawn again for the board at `zoom`, which rests or not.
    fn waits(&self, zoom: f64, rests: bool, window: &Window) -> bool {
        let stretch = zoom / self.zoom;
        self.old || !self.kept.there(window) || if rests { stretch != 1. } else { !(1. / STRETCH..=STRETCH).contains(&stretch) }
    }
}

/// What a frame does with a tile.
pub(super) struct Plan {
    /// What there is of it.
    pub(super) kept: Option<Kept>,
    pub(super) draws: Draws,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Draws {
    Not,
    /// If there is the time for it.
    MayWait,
    Now,
}

#[derive(Default)]
pub(super) struct KeptTiles {
    entries: HashMap<String, Entry>,
    scope: Option<(u64, u64)>,
    /// What every tile is drawn with.
    look: u64,
    camera: [f64; 3],
    moved: Option<Instant>,
    began: Option<Instant>,
    zoomed: Option<Instant>,
    frame: u64,
    /// The tile under the pointer, and that of the frame before, which may still show it.
    under: [Option<String>; 2],
    /// What asks for a frame in which no tile changed but the one under the pointer and those that `key`
    /// tells, so that it can be told from what may have changed anything.
    pulse: Option<Entity<()>>,
    told: bool,
    pub(super) asked: bool,
    /// Tiles are to be drawn by the frames to come.
    behind: bool,
    /// The tiles around the view are there as well, as far as they fit.
    ahead: bool,
    looks: bool,
    away: usize,
    /// A press waits for its tile.
    pressed: bool,
    meter: Rc<Meter>,
    /// How many tiles that can wait the last frames had the time for.
    pace: usize,
    /// How many of them this frame draws, and may draw. Of those that were drawn before, it may draw the ones that
    /// were before the frame `turn`, and `ties` of those that were in it.
    draws: usize,
    each: usize,
    turn: u64,
    ties: usize,
    timer: Option<Task<()>>,
}

impl KeptTiles {
    /// Starts a frame of the board `scope` at `camera`, its offset and its zoom.
    pub(super) fn begin(&mut self, scope: (u64, u64), look: u64, camera: [f64; 3], under: Option<String>, window: &Window) {
        if self.scope != Some(scope) {
            *self = Self { scope: Some(scope), camera, pulse: self.pulse.take(), frame: self.frame, pace: EACH / 2, ..Self::default() };
        }
        self.frame += 1;
        self.under.swap(0, 1);
        self.under[0] = under;
        let was = std::mem::replace(&mut self.camera, camera);
        if was != camera {
            self.moved = Some(Instant::now());
            self.ahead = false;
        }
        if was[2] != camera[2] {
            self.zoomed = self.moved;
        }
        let rests = self.still_for(REST);
        let known = std::mem::take(&mut self.told) & !std::mem::take(&mut self.asked);
        let looks = std::mem::replace(&mut self.look, look) != look;
        if looks || !known {
            self.entries.values_mut().filter(|entry| looks || !entry.whole).for_each(|entry| entry.old = true);
        }
        let late = self.meter.late.take();
        if self.draws > 0 && self.meter.spent.get() >= self.meter.most {
            self.pace = (self.draws - late.len()).max(1);
        } else if self.draws >= self.pace {
            self.pace = (self.pace * 2).clamp(1, EACH);
        }
        for id in late {
            if let Some(entry) = self.entries.get_mut(&id) {
                // It keeps its place among those that wait.
                (entry.old, entry.drawn) = (true, entry.before);
            }
        }
        (self.draws, self.looks) = (0, false);
        let last = self.began.replace(Instant::now());
        let mut most = if !rests {
            DRAWS_MOVING
        } else if self.behind && let Some(last) = last {
            // Where frames are slow for other reasons, there are to be fewer of them.
            DRAWS.max(last.elapsed() / 8)
        } else {
            DRAWS
        };
        if self.still_for(SETTLES) && !std::mem::take(&mut self.behind) {
            (self.each, self.turn, self.ties) = (usize::MAX, u64::MAX, 0);
            most = Duration::MAX;
        } else {
            self.behind = false;
            self.each = if rests { self.pace.max(4) } else { self.pace };
            let again = if rests { self.each } else { self.each.min(EACH_MOVING) };
            let mut waiting: Vec<u64> = self.entries.values()
                .filter(|entry| entry.seen + 1 >= self.frame && entry.waits(camera[2], rests, window)).map(|entry| entry.drawn).collect();
            (self.turn, self.ties) = if waiting.len() <= again {
                (u64::MAX, 0)
            } else {
                let turn = *waiting.select_nth_unstable(again - 1).1;
                (turn, again - waiting.iter().filter(|&&drawn| drawn < turn).count())
            };
        }
        self.meter = Rc::new(Meter { most, first: Cell::new(!self.meter.drew.get()), ..Meter::default() });
        self.bound();
    }

    fn still_for(&self, time: Duration) -> bool {
        self.moved.is_none_or(|moved| moved.elapsed() >= time)
    }

    /// Forgets the tiles that were longest out of view until those have no more than they may.
    fn bound(&mut self) {
        let away = |entry: &Entry| entry.seen + 1 < self.frame;
        let mut bytes: usize = self.entries.values().filter(|entry| away(entry)).map(|entry| entry.kept.bytes()).sum();
        self.away = bytes;
        while bytes > CACHE_BYTES {
            let oldest = self.entries.iter().filter(|(_, entry)| away(entry)).min_by_key(|(_, entry)| entry.seen);
            let Some(id) = oldest.map(|(id, _)| id.clone()) else { break };
            bytes -= self.entries.remove(&id).map_or(0, |entry| entry.kept.bytes());
        }
    }

    /// Whether the board zooms, and so all that it shows is about to be drawn again.
    pub(super) fn zooms(&self) -> bool {
        self.zoomed.is_some_and(|zoomed| zoomed.elapsed() < REST)
    }

    /// Whether this frame has the time for tiles that are out of view.
    pub(super) fn looks_ahead(&mut self) -> bool {
        self.ahead |= self.away > CACHE_BYTES / 2;
        self.looks = !self.ahead;
        !self.ahead && self.each == usize::MAX
    }

    /// Which of the tiles `around` the view this frame draws, so that they are there when the board moves.
    pub(super) fn ahead(&mut self, mut around: Vec<usize>, objects: &[BoardObject], window: &Window) -> Vec<usize> {
        around.retain(|&at| !self.entries.get(&objects[at].id).is_some_and(|entry| entry.kept.there(window)));
        around.truncate(AHEAD);
        self.ahead = around.is_empty();
        self.looks = !self.ahead;
        around
    }

    /// Whether the tile `id` was used by the frame before or is by this one.
    pub(super) fn pointed(&self, id: &str) -> bool {
        self.under.iter().any(|under| under.as_deref() == Some(id))
    }

    /// The tile as it was, for a frame that has nothing newer of it.
    pub(super) fn stand_in(&mut self, id: &str, window: &Window) -> Option<Kept> {
        let entry = self.entries.get_mut(id).filter(|entry| entry.kept.there(window))?;
        entry.seen = self.frame;
        Some(entry.kept.clone())
    }

    /// What this frame does with the tile `id`. `key` is what it shows as far as that is known, `whole` whether that is
    /// all of it, `used` whether it has to be there itself, and `can_wait` whether what there was of it does for a few
    /// frames.
    pub(super) fn plan(&mut self, id: &str, key: u64, whole: bool, used: bool, can_wait: bool, window: &Window) -> Plan {
        let (zoom, rests) = (self.camera[2], self.still_for(REST));
        if !self.entries.contains_key(id) {
            self.entries.insert(id.to_owned(), Entry::default());
        }
        let entry = self.entries.get_mut(id).unwrap();
        // What changed out of view can wait like the rest, and so can what the zoom has yet to draw.
        let changes = entry.key != key && entry.seen + 1 == self.frame && entry.zoom == zoom;
        entry.old |= entry.key != key;
        entry.whole = whole;
        entry.seen = self.frame;
        let there = entry.kept.there(window);
        let tied = there && entry.drawn == self.turn;
        let turn = if tied { self.ties > 0 } else if there { entry.drawn < self.turn } else { self.draws < self.each };
        let waits = entry.waits(zoom, rests, window);
        let draws = if used || changes && there || waits && !can_wait { Draws::Now } else if turn && waits { Draws::MayWait } else { Draws::Not };
        let kept = there.then(|| entry.kept.clone());
        self.behind |= draws == Draws::Not && entry.waits(zoom, true, window);
        if draws == Draws::MayWait {
            self.draws += 1;
            self.ties -= usize::from(tied);
            // The time may not do for it.
            self.behind |= self.each != usize::MAX;
        }
        if draws != Draws::Not {
            (entry.before, entry.drawn) = (entry.drawn, self.frame);
            (entry.key, entry.zoom, entry.old) = (key, zoom, false);
        }
        Plan { kept, draws }
    }

    /// Draws the tile `id`, or shows `instead` if that is there and the time does not do for it.
    pub(super) fn drawing(&self, id: &str, instead: Option<overview::Tile>) -> Option<Drawing> {
        let kept = self.entries.get(id)?.kept.clone();
        Some(Drawing { kept, meter: self.meter.clone(), instead: instead.map(|tile| (id.to_owned(), tile)) })
    }

    /// Has the window draw again when `redraw` asks for it.
    pub(super) fn listen(&mut self, cx: &mut Context<Viewer>) {
        self.pulse.get_or_insert_with(|| cx.new(|_| ())).read(cx);
    }

    pub(super) fn redraw(&mut self, cx: &mut Context<Viewer>) {
        self.told = true;
        match &self.pulse {
            Some(pulse) => pulse.update(cx, |_, cx| cx.notify()),
            None => cx.notify(),
        }
    }

    /// Asks for a frame in which the tile `id` changed as well.
    pub(super) fn redraw_tile(&mut self, id: &str, cx: &mut Context<Viewer>) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.key = !entry.key;
        }
        self.redraw(cx);
    }

    /// Has the frames to come draw what this one left.
    pub(super) fn catch_up(&mut self, window: &mut Window, cx: &Context<Viewer>) {
        self.timer = None;
        let after = match self {
            Self { behind: true, .. } => REST,
            Self { looks: true, .. } => SETTLES,
            _ => return,
        };
        let since = self.moved.map_or(after, |moved| moved.elapsed());
        if since >= after {
            return cx.on_next_frame(window, |viewer, _, cx| viewer.redraw(cx));
        }
        let timer = cx.background_executor().timer(after - since);
        self.timer = Some(cx.spawn(async move |viewer, cx| {
            timer.await;
            let _ = viewer.update(cx, |viewer, cx| viewer.redraw(cx));
        }));
    }
}

impl Viewer {
    /// Asks for a frame in which no tile changed but the one under the pointer, and those that show it in
    /// their `tile_key`.
    pub(super) fn redraw(&mut self, cx: &mut Context<Self>) {
        self.kept.redraw(cx);
    }

    /// The tile that a press or the pointer meets at `at`.
    pub(super) fn tile_under(&self, at: [f64; 2], window: &Window) -> Option<&str> {
        if !self.viewport(window).contains(at) || self.over_panel(at, window) {
            return None;
        }
        Self::object_at(self.scene.as_ref()?, self.camera, CanvasHit::Select { shapes: false }, self.edits.preview(), at, None)
            .map(|object| object.id.as_str())
    }

    /// The tiles that are out of view, the nearest first, but for those that show pages and pictures.
    pub(super) fn tiles_around(&self, board: &Scene, index: &BoardView, viewport: Frame) -> Vec<usize> {
        let Frame { x, y, w, h } = viewport;
        let view = PaintBounds::viewport(self.camera, Frame { x: x - w, y: y - h, w: 3. * w, h: 3. * h });
        let mut around: Vec<_> = view.map_or_else(Vec::new, |view| index.candidates(&board.objects, view, None, None)).into_iter().filter_map(|at| {
            let object = &board.objects[at];
            if !matches!(object.kind, Kind::Note | Kind::Code | Kind::Changes | Kind::Terminal | Kind::Diagram) {
                return None;
            }
            let frame = self.camera.screen_frame(object.drawable_frame()?);
            let away = (frame.x - x - w).max(x - frame.x - frame.w).max(frame.y - y - h).max(y - frame.y - frame.h);
            (away >= 0.).then_some((away, at))
        }).collect();
        around.sort_unstable_by(|(a, _), (b, _)| a.total_cmp(b));
        around.into_iter().map(|(_, at)| at).collect()
    }

    /// What every tile is drawn with, and which another look, or another state of the board, changes.
    pub(super) fn tiles_look(&self, board: &Scene, scale: f32) -> u64 {
        let mut hasher = DefaultHasher::new();
        (palette::look(), scale.to_bits(), f32::from(self.chrome_text().px(16.)).to_bits(), self.hide_board_chrome).hash(&mut hasher);
        (matches!(self.availability, Availability::Live), board.closed).hash(&mut hasher);
        hasher.finish()
    }

    /// Another for each thing that a tile shows which can change in a frame that `redraw` asked for.
    pub(super) fn tile_key(
        &self, object: &BoardObject, terminal: Option<&terminal_view::Card<'_>>, art: &Art, selected: bool, closed: Option<u64>,
    ) -> u64 {
        let mut hasher = DefaultHasher::new();
        (object.rev, object.frame.w.to_bits(), object.frame.h.to_bits(), object.content_zoom.to_bits(), selected, closed).hash(&mut hasher);
        if let Some(card) = terminal {
            card.key(&mut hasher);
        }
        object.calls().map(|calls| self.graphs.calls.version(&object.id, calls)).hash(&mut hasher);
        match art {
            Art::Static => {}
            Art::Failed => 1.hash(&mut hasher),
            Art::Preview(image, _) => image.id.0.hash(&mut hasher),
            Art::Local(image, label) => (image.as_ref().map(|image| image.id.0), label).hash(&mut hasher),
        }
        (self.browsers.still(object).map(|image| image.id.0), self.browsers.comes(object), self.browsers.elsewhere(object)).hash(&mut hasher);
        hasher.finish()
    }

    /// Whether the press meets a tile that this frame only shows, as the pointer went there since. Then the
    /// tile is drawn first, and pressed after that.
    pub(super) fn press_again(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let there = self.tile_under(xy(event.position), window);
        let shown = there.and_then(|id| Some((id, self.kept.entries.get(id)?)))
            .is_some_and(|(id, entry)| entry.drawn != self.kept.frame || self.kept.meter.late.borrow().iter().any(|late| late == id));
        if std::mem::replace(&mut self.kept.pressed, shown) || !shown {
            self.kept.pressed = false;
            return false;
        }
        let event = event.clone();
        self.redraw(cx);
        window.defer(cx, move |window, cx| {
            window.draw(cx).clear(cx);
            window.dispatch_event(PlatformInput::MouseDown(event), cx);
        });
        true
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::tests::{keyboard_scene, with_keyboard_board};
    use super::*;
    use serde_json::json;

    /// The tiles that the next frame draws, after `change` and as `all` may have changed or not.
    fn draws(cx: &mut App, handle: gpui::WindowHandle<Viewer>, all: bool, change: impl FnOnce(&mut Viewer)) -> Vec<String> {
        let before = handle.update(cx, |viewer, _, cx| {
            change(viewer);
            if all { cx.notify() } else { viewer.redraw(cx) }
            viewer.kept.frame
        }).unwrap();
        let window: gpui::AnyWindowHandle = handle.into();
        window.update(cx, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
        handle.update(cx, |viewer, _, _| {
            viewer.kept.entries.iter().filter(|(_, entry)| entry.drawn > before).map(|(id, _)| id.clone()).collect()
        }).unwrap()
    }

    fn object<'a>(viewer: &'a mut Viewer, id: &str) -> &'a mut BoardObject {
        viewer.scene.as_mut().unwrap().objects.iter_mut().find(|object| object.id == id).unwrap()
    }

    #[test]
    fn a_pan_draws_only_what_changed_and_every_tile_has_its_turn_if_all_did() {
        let notes: Vec<_> = (0..20).map(|n| json!({
            "id": format!("obj_{n}"), "type": "note", "rev": 1, "z": n, "props": {"markdown": "Some text"},
            "frame": {"x": 100 + n % 5 * 140, "y": 100 + n / 5 * 110, "w": 120, "h": 90},
        })).collect();
        with_keyboard_board(json!(notes), |cx, handle| {
            let pan = |viewer: &mut Viewer| viewer.camera.offset[0] += 1.;
            assert_eq!(draws(cx, handle, false, pan).len(), 20);
            assert_eq!(draws(cx, handle, false, pan), [""; 0]);
            assert_eq!(draws(cx, handle, false, |viewer| {
                pan(viewer);
                object(viewer, "obj_7").rev += 1;
            }), ["obj_7"]);
            // How many a frame draws is up to the time that they take.
            let mut turns = std::collections::HashSet::new();
            for n in 0..200 {
                let drawn = draws(cx, handle, true, |viewer| viewer.camera.offset[0] += [1., -1.][n % 2]);
                let late = handle.update(cx, |viewer, _, _| viewer.kept.meter.late.borrow().clone()).unwrap();
                turns.extend(drawn.into_iter().filter(|id| !late.contains(id)));
                if turns.len() == 20 { break }
            }
            assert_eq!(turns.len(), 20);
        });
    }

    #[test]
    fn a_closed_question_is_drawn_again_only_for_what_it_shows() {
        let question = |id: &str, x: u32, status: &str| json!({
            "id": id, "type": "question", "rev": 1, "z": 1, "frame": {"x": x, "y": 100, "w": 300, "h": 200},
            "props": {"question": "Ship it?", "status": status, "asker": {"tile": "obj_term"}},
        });
        let terminal = |title: &str| json!({
            "id": "obj_term", "type": "terminal", "rev": 1, "z": 0, "frame": {"x": 90000, "y": 0, "w": 350, "h": 250}, "props": {"title": title},
        });
        with_keyboard_board(json!([
            terminal("Ada"), question("obj_open", 100, "open"), question("obj_shut", 420, "cancelled"),
        ]), move |cx, handle| {
            assert_eq!(draws(cx, handle, true, |_| {}).len(), 2);
            assert_eq!(draws(cx, handle, true, |_| {}), ["obj_open"]);
            assert_eq!(draws(cx, handle, false, |viewer| {
                *object(viewer, "obj_term") = keyboard_scene("brd_keyboard", None, json!([terminal("Grace")])).objects.remove(0);
            }).len(), 2);
            assert_eq!(draws(cx, handle, true, |viewer| viewer.link_notice = Some(("obj_shut".into(), "No such tile"))).len(), 2);
            assert_eq!(draws(cx, handle, true, |viewer| viewer.selection.select("obj_shut")).len(), 2);
        });
    }
}
