//! What points at the tiles that need their person: a ring and a bubble around one in view, and a pill at
//! the edge of the board on the way to one that is not. All of them keep their size at every zoom.

use super::attention::{Item, Reason};
use super::board_view::{BoardView, Bounds as Area};
use super::canvas_edit::Gesture;
use super::drawing_toolbar::Tip;
use super::{
    GROUP_HEADER, Overview, TILE_HEADER, Viewer, browser_chrome, drawing, overview, pixels, radius, short_line, titled,
};
use crate::palette::{BOARD, DONE, FLOATING, HAIRLINE, INK, MUTED, rgb, tint};
use crate::settings;
use easl_desktop::{BoardObject, Frame, Kind, Scene};
use gpui::{
    AnyElement, Canvas, Context, Div, FontWeight, MouseButton, MouseDownEvent, PathBuilder, Pixels, SharedString, Stateful, Window,
    canvas, div, point, prelude::*, px,
};

/// The space between two callouts, and between a bubble and the ring of its tile.
const GAP: f64 = 4.;
/// How far a callout stays from the sides of the board.
const MARGIN: f64 = 12.;
/// How far from its ring a bubble goes for a place that hides nothing, and how short it gets for one.
const STRAY: f64 = 160.;
const SHORTEST: f64 = 120.;
/// How wide a bubble is that has to hide something.
const COVER: f64 = 200.;
/// A tile is in view once this much of it is.
const PEEK: f64 = 24.;
/// The most pills at one edge. The others are a number.
const PILLS: usize = 3;
/// What it costs to hide a tile that the user has to read: more than any way to go or tile to hide.
const READ: f64 = 1e5;
/// How many times as much it costs to hide a tile's title as what the tile holds.
const TITLE: f64 = 4.;

const HEIGHT: f32 = 26.;
const TEXT: f32 = 12.;
const PAD: f32 = 11.;
const ICON: f32 = 14.;
const SPACE: f32 = 6.;

/// A tile on screen, by its place among the board's objects. `header` is the height of its title and controls.
#[derive(Clone, Copy)]
struct Tile {
    at: usize,
    frame: Frame,
    header: f64,
}

impl Tile {
    fn title(self) -> Frame {
        Frame { h: self.header, ..self.frame }
    }
}

/// Where callouts go.
struct Room {
    /// The board, clear of the toolbar and the prompt bar.
    clear: Frame,
    tiles: Vec<Tile>,
    /// The callouts that have their place.
    placed: Vec<Frame>,
    /// Tiles that the user has to read: the ones that ask, by their place, and the one that has the keys.
    read: Vec<(Option<usize>, Frame)>,
}

fn grown(frame: Frame, [x, y]: [f64; 2]) -> Frame {
    Frame { x: frame.x - x, y: frame.y - y, w: frame.w + 2. * x, h: frame.h + 2. * y }
}

/// The area that two frames share.
fn shared(a: Frame, b: Frame) -> f64 {
    let side = |a: f64, w: f64, b: f64, v: f64| ((a + w).min(b + v) - a.max(b)).max(0.);
    side(a.x, a.w, b.x, b.w) * side(a.y, a.h, b.y, b.h)
}

fn distance(a: Frame, b: Frame) -> f64 {
    let side = |a: f64, w: f64, b: f64, v: f64| (b - a - w).max(a - b - v).max(0.);
    side(a.x, a.w, b.x, b.w).hypot(side(a.y, a.h, b.y, b.h))
}

/// `at` in `from..=to`, or `from` where there is no such place.
fn between(at: f64, from: f64, to: f64) -> f64 {
    at.min(to).max(from)
}

impl Room {
    fn within(&self, frame: Frame) -> Frame {
        let clear = self.clear;
        Frame {
            x: between(frame.x, clear.x + MARGIN, clear.x + clear.w - MARGIN - frame.w),
            y: between(frame.y, clear.y + GAP, clear.y + clear.h - GAP - frame.h),
            ..frame
        }
    }

    /// How much a callout on `frame` hides. Another callout is the last thing to hide, after a tile to read.
    fn hides(&self, frame: Frame, own: Option<usize>) -> f64 {
        let hidden: f64 = self.tiles.iter().filter(|tile| Some(tile.at) != own)
            .map(|tile| shared(tile.frame, frame) + (TITLE - 1.) * shared(tile.title(), frame)).sum();
        let on = |taken: Frame| grown(taken, [GAP - 0.5; 2]).intersects(frame);
        let read = self.read(own).filter(|&tile| on(tile)).count() as f64;
        let placed = self.placed.iter().filter(|&&callout| on(callout)).count() as f64;
        hidden / frame.h + read * READ + placed * 100. * READ
    }

    fn read(&self, own: Option<usize>) -> impl Iterator<Item = Frame> {
        self.read.iter().filter(move |(at, _)| own.is_none() || *at != own).map(|(_, frame)| *frame)
    }

    /// What a callout goes beside: the others, and the tiles to read.
    fn taken(&self, own: Option<usize>) -> impl Iterator<Item = Frame> {
        self.placed.iter().copied().chain(self.read(own))
    }

    /// The place of a bubble, at most `w` wide, for `tile` in its `ring`: in the free space nearest to the ring,
    /// cut short for that if need be, and else where it hides the least. It stays off the tile's own
    /// title, and off what the tile holds where that is `readable`.
    fn bubble(&self, tile: Tile, ring: Frame, [w, h]: [f64; 2], readable: bool) -> Frame {
        let (clear, own) = (self.clear, Some(tile.at));
        let left = clear.x + MARGIN;
        let end = clear.x + clear.w - MARGIN;
        let near = grown(ring, [STRAY + w, STRAY + h]);
        let mut solid: Vec<_> = self.tiles.iter().filter(|other| Some(other.at) != own).map(|other| other.frame)
            .chain(self.taken(own).map(|taken| grown(taken, [GAP - 0.5; 2])))
            .filter(|frame| frame.intersects(near))
            .chain([tile.title()])
            .collect();
        solid.sort_by(|a, b| a.x.total_cmp(&b.x));
        let row = |y: f64| between(y, clear.y + GAP, clear.y + clear.h - GAP - h);
        let inside = row(tile.frame.y + tile.header + GAP);
        // What an agent asks is at the end of what its terminal shows.
        let weight = |y: f64| if !readable { 0.25 } else if y > inside { 2. } else { 1. };
        let body = |at: Frame| shared(tile.frame, at) / h * weight(at.y);
        let sides = [ring.y - GAP - h, inside, ring.y, ring.y + ring.h + GAP];
        let mut best: Option<(f64, Frame)> = None;
        for y in sides.into_iter().chain(solid.iter().flat_map(|one| [one.y + one.h + GAP, one.y - GAP - h])) {
            let y = row(y);
            let band = Frame { x: clear.x, y, w: clear.w, h };
            // What a tile holds starts at its left, so its right end is where the least is hidden.
            let lined = |w: f64| if y == inside { [ring.x + ring.w - 2. * GAP - w, ring.x] } else { [ring.x, ring.x + ring.w - w] };
            let mut start = left;
            for (until, next) in solid.iter().filter(|one| one.intersects(band)).map(|one| (one.x, one.x + one.w)).chain([(end, end)]) {
                let until = until.min(end);
                if until - start >= SHORTEST.min(w) {
                    let width = w.min(until - start);
                    let beside = [ring.x + ring.w + GAP, ring.x - GAP - width].into_iter().filter(|x| (start..=until - width).contains(x));
                    for x in lined(width).into_iter().map(|x| between(x, start, until - width)).chain(beside) {
                        let at = Frame { x, y, w: width, h };
                        let away = distance(at, ring);
                        let cost = body(at) + 2. * away + (w - width) / 2.;
                        // The places come in the order in which they are liked; a later one has to be worth it.
                        if away <= STRAY && best.is_none_or(|(least, _)| cost < least - 2. * GAP) {
                            best = Some((cost, at));
                        }
                    }
                }
                start = start.max(next);
            }
        }
        if let Some((_, at)) = best {
            return at;
        }
        let w = w.min(COVER);
        let mut best = (f64::INFINITY, Frame { x: ring.x, y: inside, w, h });
        for (x, y) in [
            (ring.x, sides[0]), (ring.x + ring.w - 2. * GAP - w, inside), (ring.x, inside), (ring.x + ring.w + GAP, ring.y),
            (ring.x - GAP - w, ring.y), (ring.x, sides[3]),
        ] {
            let base = self.within(Frame { x, y, w, h });
            let beside = self.taken(own).flat_map(|taken| {
                [(taken.x + taken.w + GAP, y), (taken.x - GAP - w, y), (x, taken.y + taken.h + GAP), (x, taken.y - GAP - h)]
            });
            for (x, y) in [(x, y)].into_iter().chain(beside) {
                let at = self.within(Frame { x, y, w, h });
                let title = if at.intersects(tile.title()) { 1e4 } else { 0. };
                let cost = self.hides(at, own) + body(at) + title + distance(at, ring) + (at.x - base.x).hypot(at.y - base.y);
                if cost < best.0 {
                    best = (cost, at);
                }
            }
        }
        best.1
    }

    /// The edge that the way from the middle of the board to `to` leaves it by, and where on it.
    fn edge(&self, to: [f64; 2]) -> (Edge, [f64; 2]) {
        let clear = self.clear;
        let middle = [clear.x + clear.w / 2., clear.y + clear.h / 2.];
        let way = [to[0] - middle[0], to[1] - middle[1]];
        let share = |half: f64, way: f64| if way == 0. { f64::INFINITY } else { half / way.abs() };
        let [across, down] = [share(clear.w / 2., way[0]), share(clear.h / 2., way[1])];
        let edge = match (across < down, way[0] < 0., way[1] < 0.) {
            (true, true, _) => Edge::Left,
            (true, false, _) => Edge::Right,
            (false, _, true) => Edge::Top,
            (false, _, false) => Edge::Bottom,
        };
        let part = across.min(down).min(1.);
        (edge, [middle[0] + way[0] * part, middle[1] + way[1] * part])
    }

    /// The place of a pill at `edge`, as near to `at` as the others there let it be, and moved along the
    /// edge where that hides less. Where the edge has no free place, the pill is in the next row.
    fn pill(&self, edge: Edge, [x, y]: [f64; 2], [w, h]: [f64; 2]) -> Frame {
        let ideal = self.within(Frame { x: x - w / 2., y: y - h / 2., w, h });
        let ideal = match edge {
            Edge::Top => Frame { y: self.clear.y + MARGIN, ..ideal },
            Edge::Bottom => Frame { y: self.clear.y + self.clear.h - MARGIN - h, ..ideal },
            Edge::Left | Edge::Right => ideal,
        };
        let (sideways, inward) = match edge {
            Edge::Top => (true, h + GAP),
            Edge::Bottom => (true, -h - GAP),
            // A column of pills is low enough to find room in.
            Edge::Left | Edge::Right => (false, 0.),
        };
        let mut best = (f64::INFINITY, ideal);
        for row in 0..if sideways { PILLS } else { 1 } {
            let line = Frame { y: ideal.y + inward * row as f64, ..ideal };
            let crosses = |one: &Frame| if sideways {
                one.y < line.y + h && line.y < one.y + one.h
            } else {
                one.x < line.x + w && line.x < one.x + one.w
            };
            let beside = self.tiles.iter().map(|tile| tile.frame).chain(self.taken(None)).filter(crosses).flat_map(|one| {
                if sideways {
                    [Frame { x: one.x + one.w + GAP, ..line }, Frame { x: one.x - GAP - w, ..line }]
                } else {
                    [Frame { y: one.y + one.h + GAP, ..line }, Frame { y: one.y - GAP - h, ..line }]
                }
            });
            for at in [line].into_iter().chain(beside) {
                let at = self.within(at);
                let cost = self.hides(at, None) + (at.x - ideal.x).hypot(at.y - ideal.y) / 2.;
                if cost < best.0 {
                    best = (cost, at);
                }
            }
            if best.0 < READ {
                break;
            }
        }
        best.1
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    Top,
    Right,
    Bottom,
    Left,
}

/// A tile that needs the user and is out of view.
struct Away<'a> {
    item: &'a Item,
    object: &'a BoardObject,
    edge: Edge,
    /// Where the way to it crosses the edge, and its middle.
    at: [f64; 2],
    to: [f64; 2],
}

/// What a callout says: who, and what about.
fn words(item: &Item) -> (SharedString, SharedString) {
    let (title, detail) = (&item.row.title, &item.row.detail);
    let detail = |none: &'static str| detail.clone().filter(|text| !text.is_empty()).unwrap_or(none.into());
    match item.reason {
        Reason::Blocked => (title.clone(), detail("Needs you")),
        Reason::Ask => (detail("Question"), title.clone()),
        Reason::Marked => (title.clone(), detail("Look here")),
        Reason::Done => (title.clone(), "Done".into()),
    }
}

/// All that the agent said of it, of which a callout has the start.
fn whole(board: &Scene, item: &Item, object: &BoardObject) -> Option<SharedString> {
    let text = match item.reason {
        Reason::Blocked => object.terminal_lifecycle_message(),
        Reason::Ask => object.preview(),
        Reason::Marked => board.marker(&object.id)?.message.as_deref(),
        Reason::Done => None,
    };
    text.map(|text| text.trim().to_owned().into())
}

fn arrow(side: Pixels, [x, y]: [f64; 2], color: u32) -> Canvas<()> {
    let length = x.hypot(y).max(1.);
    let [cos, sin] = [x / length, y / length].map(|part| part as f32);
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        let at = |x: f32, y: f32| bounds.center() + point(side * (x * cos - y * sin), side * (x * sin + y * cos));
        let mut path = PathBuilder::stroke(side * 0.13);
        path.move_to(at(0.02, -0.3));
        path.line_to(at(0.32, 0.));
        path.line_to(at(0.02, 0.3));
        path.move_to(at(-0.32, 0.));
        path.line_to(at(0.3, 0.));
        super::paint(window, path.build(), color);
    }).flex_none().size(side)
}

/// A line from a bubble that had to go elsewhere to its tile's ring.
fn tether(bubble: Frame, ring: Frame, color: u32) -> Canvas<()> {
    let ends = |a: f64, w: f64, b: f64, v: f64| {
        let (from, to) = (a.max(b), (a + w).min(b + v));
        // Side by side, the line is straight between them; else it joins their nearest corners.
        if from <= to { [(from + to) / 2.; 2] } else if a < b { [a + w, b] } else { [a, b + v] }
    };
    let (x, y) = (ends(bubble.x, bubble.w, ring.x, ring.w), ends(bubble.y, bubble.h, ring.y, ring.h));
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        let at = |end: usize| bounds.origin + point(pixels(x[end]), pixels(y[end]));
        let mut path = PathBuilder::stroke(px(2.));
        path.move_to(at(0));
        path.line_to(at(1));
        super::paint(window, path.build(), color);
    }).absolute().inset_0()
}

/// What a callout with `text` cut short says whole, under the pointer.
fn told(callout: Stateful<Div>, text: Option<SharedString>, size: Pixels) -> Stateful<Div> {
    callout.when_some(text, |callout, text| callout.tooltip(move |_, cx| cx.new(|_| Tip(text.clone(), size)).into()))
}

impl Viewer {
    /// The callouts of `board`, whose tiles `preview` has moved as they show.
    pub(super) fn callouts(
        &self, board: &Scene, index: &BoardView, preview: Option<&Gesture>, viewport: Frame, window: &Window, cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let items = self.board_tabs.active_attention();
        if items.is_empty() || self.picture.is_some() {
            return Vec::new();
        }
        let zoom = self.camera.zoom();
        let chrome = self.chrome_text();
        let on_screen = |object: &BoardObject| {
            let frame = object.drawable_frame()?;
            Some(self.camera.screen_frame(preview.map_or(frame, |gesture| gesture.shown(object, frame))))
        };
        let names = Overview::new(chrome, zoom);
        let header = |object: &BoardObject, frame: Frame| {
            if titled(frame, zoom) {
                let bar = object.kind == Kind::Browser && browser_chrome::fits(frame, zoom);
                1. + (TILE_HEADER + if bar { browser_chrome::HEIGHT } else { 0. }) * zoom
            } else if names.names(frame) {
                f64::from(f32::from(chrome.px(overview::BAR as f32)))
            } else {
                0.
            }
        };
        let mut room = Room { clear: self.clear_of_chrome(viewport), tiles: Vec::new(), placed: Vec::new(), read: Vec::new() };
        if room.clear.w < SHORTEST + 2. * MARGIN || room.clear.h < 3. * f64::from(HEIGHT) {
            return Vec::new();
        }
        if let Some(view) = Area::viewport(self.camera, viewport) {
            room.tiles.extend(index.candidates(&board.objects, view, preview).into_iter().filter_map(|at| {
                let object = &board.objects[at];
                let frame = on_screen(object).filter(|_| !drawing(&object.kind))?;
                if object.kind == Kind::Group {
                    // Its title alone: its tiles say for themselves what they need.
                    let title = short_line(object.title()).chars().count() as f64;
                    let (h, letter) = if titled(frame, zoom) { (GROUP_HEADER * zoom, 9. * zoom) } else { (16., 7.) };
                    let y = if titled(frame, zoom) { frame.y } else { frame.y - h };
                    return Some(Tile { at, frame: Frame { y, w: (title * letter + 14. * zoom).min(frame.w), h, ..frame }, header: h });
                }
                Some(Tile { at, frame, header: header(object, frame) })
            }));
        }
        let nothing_near = room.tiles.is_empty();
        let typing = self.terminals.typing();
        let mut marks = Vec::new();
        let mut bubbles = Vec::new();
        let mut away = Vec::new();
        for item in items {
            // What only wants a look stays out of a talk.
            if self.hide_board_chrome && matches!(item.reason, Reason::Marked | Reason::Done) {
                continue;
            }
            let Some(object) = index.object(&board.objects, item.id()) else { continue };
            let Some(frame) = on_screen(object) else { continue };
            let readable = titled(frame, zoom) || object.kind == Kind::Group || drawing(&object.kind);
            let blocked = item.reason == Reason::Blocked;
            let (stroke, inset): (f64, f64) = match item.reason {
                Reason::Blocked => if readable { (3., 3.) } else { (2., 0.) },
                Reason::Ask | Reason::Marked => (2., 2.),
                Reason::Done => (2., 0.),
            };
            let ring = grown(frame, [stroke + inset; 2]);
            // Too small to read, a tile has its color all over, and a line of it round its edge.
            if ring.intersects(viewport) && (readable || blocked) {
                let color = if item.reason == Reason::Done { tint(DONE, 0xa8) } else { rgb(item.reason.color()) };
                let corner = radius(frame, object.kind == Kind::Group, zoom) + stroke + inset;
                marks.push(div().absolute().left(pixels(ring.x)).top(pixels(ring.y)).w(pixels(ring.w)).h(pixels(ring.h))
                    .rounded(pixels(corner)).border(pixels(stroke)).border_color(color).into_any_element());
            }
            let shown = [(frame.x, frame.w, room.clear.x, room.clear.w), (frame.y, frame.h, room.clear.y, room.clear.h)]
                .into_iter().all(|(at, side, from, space)| (at + side).min(from + space) - at.max(from) >= PEEK.min(side));
            if !shown {
                let to = [frame.x + frame.w / 2., frame.y + frame.h / 2.];
                let (edge, at) = room.edge(to);
                away.push(Away { item, object, edge, at, to });
            } else if typing == Some(object.id.as_str()) {
                // The user is there, and reads the question itself.
            } else if blocked || item.reason == Reason::Marked && readable {
                let tile = room.tiles.iter().find(|tile| std::ptr::eq(&board.objects[tile.at], object));
                let tile = tile.map_or(Tile { at: usize::MAX, frame, header: 0. }, |tile| Tile { frame, ..*tile });
                if blocked && readable {
                    room.read.push((Some(tile.at), ring));
                }
                bubbles.push((item, object, tile, ring, readable));
            }
        }
        if let Some(frame) = typing.and_then(|id| index.object(&board.objects, id)).and_then(on_screen) {
            room.read.push((None, frame));
        }
        let mut style = window.text_style();
        style.font_family = settings::ui_font();
        let size = chrome.px(TEXT);
        let mut width = |text: &SharedString, weight| {
            style.font_weight = weight;
            f64::from(f32::from(window.text_system().layout_line(text.clone(), size, &[style.to_run(text.len())], None).width.ceil()))
        };
        let [height, pad, icon, space] = [HEIGHT, PAD, ICON, SPACE].map(|length| f64::from(f32::from(chrome.px(length))));

        for (item, object, tile, ring, readable) in bubbles {
            let (name, says) = words(item);
            // A tile that is too small to read has no name next to the question.
            let name = (!readable).then_some(name);
            let named = name.as_ref().map_or(0., |name| width(name, FontWeight::BOLD).min(COVER / 2.) + space);
            let natural = 2. * pad + named + width(&says, FontWeight::MEDIUM) + 1.;
            let most = if readable { ring.w.clamp(240., 480.) } else { 280. };
            let at = room.bubble(tile, ring, [natural.min(most), height], readable);
            room.placed.push(at);
            let gap = distance(at, ring);
            if gap > GAP + 1. {
                marks.push(tether(at, ring, item.reason.color()).into_any_element());
            }
            let cut = (at.w < natural).then(|| whole(board, item, object)).flatten();
            marks.push(told(self.callout("bubble", item, at, cx), cut, size)
                .children(name.map(|name| div().flex_none().max_w(pixels(COVER / 2.)).truncate().font_weight(FontWeight::BOLD).child(name)))
                .child(div().min_w_0().truncate().child(says))
                .into_any_element());
        }

        if nothing_near {
            // The way back to the board's tiles is at the middle of the lower edge.
            let clear = room.clear;
            room.placed.push(Frame { x: clear.x + clear.w / 2. - 120., y: clear.y + clear.h - 46., w: 240., h: 46. });
        }
        for edge in [Edge::Top, Edge::Right, Edge::Bottom, Edge::Left] {
            // What the work panel says beside the board needs no pill.
            let mut waiting = away.iter().filter(|one| one.edge == edge && !self.work.shows(one.item.id()));
            let count = waiting.clone().count();
            let shown = if count > PILLS + 1 { PILLS } else { count };
            for one in waiting.by_ref().take(shown) {
                let (name, says) = words(one.item);
                let named = width(&name, FontWeight::BOLD).min(COVER / 2.);
                let natural = 2. * pad + icon + 2. * space + named + width(&says, FontWeight::MEDIUM) + 1.;
                let at = room.pill(edge, one.at, [natural.min(300.), height]);
                room.placed.push(at);
                let quiet = one.item.reason == Reason::Done;
                let cut = (at.w < natural).then(|| whole(board, one.item, one.object)).flatten();
                marks.push(told(self.callout("pill", one.item, at, cx), cut, size)
                    .child(arrow(chrome.px(ICON), [one.to[0] - at.x, one.to[1] - at.y], if quiet { DONE } else { BOARD }))
                    .child(div().flex_none().max_w(pixels(COVER / 2.)).truncate().font_weight(FontWeight::BOLD).child(name))
                    .child(div().min_w_0().truncate().when(quiet, |says| says.text_color(rgb(MUTED))).child(says))
                    .into_any_element());
            }
            if let Some(first) = waiting.next() {
                let more = SharedString::from(format!("+{}", count - shown));
                let at = room.pill(edge, first.at, [2. * pad + icon + space + width(&more, FontWeight::BOLD) + 1., height]);
                room.placed.push(at);
                let color = if first.item.reason == Reason::Done { DONE } else { BOARD };
                marks.push(self.callout("more", first.item, at, cx)
                    .child(arrow(chrome.px(ICON), [first.to[0] - at.x, first.to[1] - at.y], color))
                    .child(div().font_weight(FontWeight::BOLD).child(more))
                    .into_any_element());
            }
        }
        marks
    }

    /// The surface of a callout on `at`, which takes the user to what it is about.
    fn callout(&self, kind: &'static str, item: &Item, at: Frame, cx: &Context<Self>) -> Stateful<Div> {
        let chrome = self.chrome_text();
        let (ground, edge, ink) = match item.reason {
            Reason::Done => (FLOATING, HAIRLINE, INK),
            reason => (reason.color(), reason.color(), BOARD),
        };
        let id = item.id().to_owned();
        div().id(SharedString::from(format!("{kind}:{id}")))
            .absolute().left(pixels(at.x.round())).top(pixels(at.y.round())).w(pixels(at.w)).h(pixels(at.h))
            .px(chrome.px(PAD) - px(1.)).flex().items_center().gap(chrome.px(SPACE)).rounded_full()
            .bg(rgb(ground)).border_1().border_color(rgb(edge)).text_color(rgb(ink))
            .text_size(chrome.px(TEXT)).line_height(gpui::relative(1.3)).font_weight(FontWeight::MEDIUM)
            .cursor_pointer().block_mouse_except_scroll()
            .hover(|callout| callout.border_color(rgb(INK)))
            .active(|callout| callout.opacity(0.8))
            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                if viewer.press_panel(event, window, cx) {
                    viewer.answering.release();
                    viewer.go_to_tile(None, &id, window, cx);
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLEAR: Frame = Frame { x: 0., y: 50., w: 1000., h: 700. };
    const SIZE: [f64; 2] = [230., 26.];

    fn tile(at: usize, x: f64, y: f64, w: f64, h: f64, header: f64) -> Tile {
        Tile { at, frame: Frame { x, y, w, h }, header }
    }

    fn room(tiles: &[Tile]) -> Room {
        Room { clear: CLEAR, tiles: tiles.to_vec(), placed: Vec::new(), read: Vec::new() }
    }

    fn bubble(room: &Room, tile: Tile, readable: bool) -> Frame {
        room.bubble(tile, grown(tile.frame, [6.; 2]), SIZE, readable)
    }

    fn inside(at: Frame) -> bool {
        at.x >= CLEAR.x && at.y >= CLEAR.y && at.x + at.w <= CLEAR.x + CLEAR.w && at.y + at.h <= CLEAR.y + CLEAR.h
    }

    #[test]
    fn a_bubble_sits_on_top_of_its_tile_and_goes_elsewhere_rather_than_hide_another() {
        let own = tile(0, 300., 300., 400., 200., 27.);
        let at = bubble(&room(&[own]), own, true);
        assert_eq!((at.x, at.y + at.h), (294., 290.));

        // A tile close above leaves no room there. The question is not to be read off another tile's text.
        let above = tile(1, 300., 100., 400., 180., 27.);
        let tiles = [own, above];
        let at = bubble(&room(&tiles), own, true);
        assert!(inside(at) && shared(at, above.frame) == 0. && shared(at, own.title()) == 0., "{at:?}");
        assert!(distance(at, own.frame) < STRAY);
    }

    #[test]
    fn a_bubble_on_its_own_tile_leaves_the_title_and_the_start_of_the_lines() {
        let own = tile(0, 20., 60., 960., 680., 27.);
        let at = bubble(&room(&[own]), own, true);
        assert!(inside(at) && shared(at, own.title()) == 0., "{at:?}");
        assert!(at.x > 500., "{at:?}");
    }

    #[test]
    fn on_a_board_packed_with_small_tiles_a_bubble_stays_near_and_off_every_title() {
        let tiles: Vec<_> = (0..240).map(|at| tile(at, (at % 12) as f64 * 84., 50. + (at / 12) as f64 * 46., 80., 42., 15.)).collect();
        let own = tiles[101];
        let at = room(&tiles).bubble(own, own.frame, SIZE, false);
        assert!(inside(at) && distance(at, own.frame) <= STRAY, "{at:?}");
        assert_eq!(tiles.iter().map(|tile| shared(tile.title(), at)).sum::<f64>(), 0., "{at:?}");
    }

    #[test]
    fn bubbles_keep_off_each_other_and_off_what_the_user_reads() {
        let tiles = [tile(0, 300., 300., 200., 100., 14.), tile(1, 520., 300., 200., 100., 14.)];
        let mut room = room(&tiles);
        let reading = Frame { x: 294., y: 200., w: 440., h: 94. };
        room.read.push((None, reading));
        for own in tiles {
            let at = bubble(&room, own, true);
            assert!(inside(at) && !at.intersects(reading), "{at:?}");
            assert!(room.placed.iter().all(|other| !other.intersects(at)), "{at:?} {:?}", room.placed);
            room.placed.push(at);
        }
    }

    #[test]
    fn a_pill_is_at_the_edge_that_the_way_to_its_tile_crosses() {
        let room = room(&[]);
        for (to, edge) in [
            ([500., -900.], Edge::Top), ([5000., 420.], Edge::Right), ([480., 3000.], Edge::Bottom), ([-300., 380.], Edge::Left),
            ([-4000., 9000.], Edge::Bottom),
        ] {
            let (found, on) = room.edge(to);
            assert_eq!(found, edge);
            let at = room.pill(found, on, SIZE);
            assert!(inside(at), "{at:?}");
            let gap = match edge {
                Edge::Top => at.y - CLEAR.y,
                Edge::Right => CLEAR.x + CLEAR.w - at.x - at.w,
                Edge::Bottom => CLEAR.y + CLEAR.h - at.y - at.h,
                Edge::Left => at.x - CLEAR.x,
            };
            assert_eq!(gap, MARGIN, "{edge:?}");
        }
    }

    #[test]
    fn pills_for_one_direction_stack_and_keep_off_titles() {
        let shown = tile(0, 700., 380., 400., 300., 27.);
        let mut room = room(&[shown]);
        for _ in 0..4 {
            let (edge, on) = room.edge([3000., 400.]);
            let at = room.pill(edge, on, SIZE);
            assert!(inside(at) && shared(at, shown.title()) == 0., "{at:?}");
            assert!(room.placed.iter().all(|other| !other.intersects(at)), "{at:?} {:?}", room.placed);
            room.placed.push(at);
        }
    }

    #[test]
    fn where_the_edge_is_full_a_pill_is_in_the_next_row() {
        let asks = Frame { x: 300., y: 100., w: 400., h: 650. };
        let mut room = room(&[]);
        room.read.push((Some(0), asks));
        for x in [100., 500., 900., 510.] {
            let at = room.pill(Edge::Bottom, [x, 750.], SIZE);
            assert!(inside(at) && !at.intersects(asks), "{at:?}");
            assert!(room.placed.iter().all(|other| !other.intersects(at)), "{at:?} {:?}", room.placed);
            room.placed.push(at);
        }
    }
}
