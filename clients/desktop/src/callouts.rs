//! What points at the tiles that need their person: a ring and a bubble around one in view, and for one that
//! is not a pill beside the toolbar, whose arrow points there. All of them keep their size at every zoom, and
//! none jumps from one place to another as the board moves.

use super::attention::{Item, Reason};
use super::board_view::{BoardView, Bounds as Area};
use super::canvas_edit::Moves;
use super::drawing_toolbar::Tip;
use super::{GROUP_HEADER, TILE_HEADER, Viewer, drawing, pixels, radius, short_line, titled};
use crate::palette::{BOARD, DONE, FLOATING, HAIRLINE, INK, MUTED, rgb, tint};
use crate::settings;
use easl_desktop::{BoardObject, Frame, Kind, Scene};
use gpui::{
    AnyElement, Canvas, Context, Div, FontWeight, MouseButton, MouseDownEvent, PathBuilder, Pixels, SharedString, Stateful, Window,
    canvas, div, point, prelude::*, px,
};

/// From this zoom up the title of a tile can be read.
pub(super) const NAMED: f64 = 0.25;
/// The space between two bubbles, and between a bubble and the ring of its tile.
const GAP: f64 = 4.;
/// The space between two topbar pills at 100% chrome text.
const PILL_GAP: f32 = 8.;
/// How far a callout stays from the sides of the board.
const MARGIN: f64 = 12.;
/// How wide a callout is at least where its words need more than there is, and a bubble and a pill at most.
const SHORTEST: f64 = 120.;
const LONGEST: f64 = 480.;
const PILL: f64 = 260.;
/// The most of a name in a callout.
const NAME: f64 = 100.;
/// What the controls of a title bar take of it at 100%, which show while the pointer is there.
const CONTROLS: f64 = 130.;
/// A tile is in view once this much of it is.
const PEEK: f64 = 24.;

const HEIGHT: f32 = 26.;
const TEXT: f32 = 12.;
const PAD: f32 = 11.;
const ICON: f32 = 14.;
const SPACE: f32 = 6.;

/// A tile on screen, by its place among the board's objects. `title` is the height of its title bar.
#[derive(Clone, Copy)]
struct Tile {
    at: usize,
    frame: Frame,
    title: f64,
}

/// Where bubbles go.
struct Room {
    /// The board, clear of the toolbar and the prompt bar.
    clear: Frame,
    tiles: Vec<Tile>,
    /// The bubbles that have their place.
    placed: Vec<Frame>,
}

fn grown(frame: Frame, by: f64) -> Frame {
    Frame { x: frame.x - by, y: frame.y - by, w: frame.w + 2. * by, h: frame.h + 2. * by }
}

/// `at` in `from..=to`, or `from` where there is no such place.
fn between(at: f64, from: f64, to: f64) -> f64 {
    at.min(to).max(from)
}

impl Room {
    /// The place of a bubble for `tile` in its `ring`: over the top left of that, or over the tile's own title
    /// where another tile or the edge of the view is in the way. None where the title is out of view, as it would
    /// be over what the tile shows.
    fn bubble(&self, tile: Tile, ring: Frame, [w, h]: [f64; 2]) -> Option<Frame> {
        let clear = self.clear;
        let above = ring.y - GAP - h;
        let over = tile.frame.y + if tile.title > h { (tile.title - h) / 2. } else { tile.title - h };
        if over < clear.y {
            return None;
        }
        let w = w.min((clear.w - 2. * MARGIN).max(0.));
        let x = between(ring.x, clear.x + MARGIN, clear.x + clear.w - MARGIN - w);
        let way = Frame { x, y: above, w, h: ring.y - above };
        let blocked = self.tiles.iter()
            .any(|other| other.at != tile.at && other.frame.y < tile.frame.y && other.frame.intersects(way));
        let y = if blocked { over } else { above.max(clear.y + GAP).min(over.max(above)) };
        let mut at = Frame { x, y, w, h };
        // Of two tiles that are close and far away, one bubble is over the other, staying inside `clear`.
        while let Some(taken) = self.placed.iter().find(|taken| taken.intersects(at)) {
            at.y = taken.y - GAP - h;
            if at.y < clear.y {
                return None;
            }
        }
        Some(at)
    }
}

/// How wide a callout's bold name may be inside `inner` text space: all the room left over after `says`,
/// and at least 55% when both compete for space, up to `name_max`.
fn name_cap(inner: f64, says_w: f64, name_max: f64) -> f64 {
    name_max.min((inner - says_w - 1.).max(inner * 0.55)).max(0.)
}

/// Where in the `free` stretches of a row pills go that would be `widths` wide, one after the other: from where on, and
/// how wide. Where they are not all of them, `more` stays free after the last one, from the place that is given too.
fn line_up(free: &[[f64; 2]], widths: &[f64], more: f64, gap: f64, shortest: f64) -> (Vec<[f64; 2]>, Option<f64>) {
    let mut placed = Vec::new();
    let Some(&(mut span)) = free.first() else { return (placed, None) };
    let (more, gap) = (more.ceil(), gap.ceil());
    let solo_min = (more * 1.35).ceil().min(shortest);
    let mut stretch = 0;
    for (n, &raw_width) in widths.iter().enumerate() {
        let width = raw_width.floor();
        let need_more = n + 1 < widths.len();
        let full_min = width.min(shortest).floor();
        let avail = loop {
            let later_holds_more = free[stretch + 1..].iter().any(|[from, to]| to - from >= more);
            let rest = if need_more && !later_holds_more { gap + more } else { 0. };
            let avail = (span[1] - span[0] - rest).floor();
            let last_here = !need_more
                && !free[stretch + 1..].iter().any(|[from, to]| (to - from).floor() >= full_min);
            let min_width = if last_here { width.min(solo_min).floor() } else { full_min };
            if avail >= min_width && avail > 0. {
                break avail;
            }
            stretch += 1;
            if let Some(&next) = free.get(stretch) {
                span = next;
            } else {
                return (placed, (span[0] + more <= span[1]).then_some(span[0]));
            }
        };
        let width = width.min(avail);
        placed.push([span[0], width]);
        span[0] += width + gap;
    }
    (placed, None)
}

/// A tile that needs the user and is out of view, and its middle.
struct Away<'a> {
    item: &'a Item,
    object: &'a BoardObject,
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

/// What a callout with `text` cut short says whole, under the pointer.
fn told(callout: Stateful<Div>, text: Option<SharedString>, size: Pixels) -> Stateful<Div> {
    callout.when_some(text, |callout, text| callout.tooltip(move |_, cx| cx.new(|_| Tip(text.clone(), size)).into()))
}

impl Viewer {
    /// The callouts of `board`, whose tiles `preview` has moved as they show.
    pub(super) fn callouts(
        &self, board: &Scene, index: &BoardView, preview: Option<Moves<'_>>, viewport: Frame, window: &Window, cx: &Context<Self>,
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
        let mut clear = self.clear_of_chrome(viewport);
        let toolbar_bottom = (viewport.y + self.toolbar_with_styles_bottom(viewport)).ceil();
        if toolbar_bottom > clear.y {
            let drop = toolbar_bottom - clear.y;
            clear.y += drop;
            clear.h = (clear.h - drop).max(0.);
        }
        let mut room = Room { clear, tiles: Vec::new(), placed: Vec::new() };
        if room.clear.w < SHORTEST + 2. * MARGIN || room.clear.h < 3. * f64::from(HEIGHT) {
            return Vec::new();
        }
        if let Some(view) = Area::viewport(self.camera, viewport) {
            room.tiles.extend(index.candidates(&board.objects, view, preview, None).into_iter().filter_map(|at| {
                let object = &board.objects[at];
                let frame = on_screen(object).filter(|_| !drawing(&object.kind))?;
                if object.kind == Kind::Group {
                    // Its title alone: its tiles say for themselves what they need.
                    let title = short_line(object.title()).chars().count() as f64;
                    let h = GROUP_HEADER * zoom;
                    return Some(Tile { at, frame: Frame { w: ((title * 9. + 14.) * zoom).min(frame.w), h, ..frame }, title: h });
                }
                Some(Tile { at, frame, title: if titled(frame, zoom) { 1. + TILE_HEADER * zoom } else { 0. } })
            }));
        }
        let [height, pad, icon, space] = [HEIGHT, PAD, ICON, SPACE].map(|length| f64::from(f32::from(chrome.px(length))));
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
            let readable = zoom >= NAMED && titled(frame, zoom) || object.kind == Kind::Group || drawing(&object.kind);
            let blocked = item.reason == Reason::Blocked;
            let (stroke, inset): (f64, f64) = match item.reason {
                Reason::Blocked => (3., 3.),
                Reason::Ask | Reason::Marked => (2., 2.),
                Reason::Done => (2., 0.),
            };
            let ring = grown(frame, stroke + inset);
            // A selected question has the ring of the selection alone.
            let ringed = item.reason != Reason::Ask || !self.selection.contains(&object.id);
            if ringed && ring.intersects(viewport) {
                let color = if item.reason == Reason::Done { tint(DONE, 0xa8) } else { rgb(item.reason.color()) };
                let corner = radius(frame, object.kind == Kind::Group, zoom) + stroke + inset;
                marks.push(div().absolute().left(pixels(ring.x)).top(pixels(ring.y)).w(pixels(ring.w)).h(pixels(ring.h))
                    .rounded(pixels(corner)).border(pixels(stroke)).border_color(color).into_any_element());
            }
            let shown = [(frame.x, frame.w, room.clear.x, room.clear.w), (frame.y, frame.h, room.clear.y, room.clear.h)]
                .into_iter().all(|(at, side, from, space)| (at + side).min(from + space) - at.max(from) >= PEEK.min(side));
            let one = Away { item, object, to: [frame.x + frame.w / 2., frame.y + frame.h / 2.] };
            if !shown {
                away.push(one);
            } else if typing == Some(object.id.as_str()) {
                // The user is there, and reads the question itself.
            } else if blocked || item.reason == Reason::Marked && readable {
                let tile = room.tiles.iter().find(|tile| std::ptr::eq(&board.objects[tile.at], object));
                let tile = tile.map_or(Tile { at: usize::MAX, frame, title: 0. }, |tile| Tile { frame, ..*tile });
                // Where its title is out of view, a pill says it. How wide the bubble gets does not matter for that.
                if room.bubble(tile, ring, [0., height]).is_none() { away.push(one) } else { bubbles.push((one, tile, ring, readable)) }
            }
        }
        let mut style = window.text_style();
        style.font_family = settings::ui_font();
        let size = chrome.px(TEXT);
        let mut width = |text: &SharedString, weight| {
            style.font_weight = weight;
            f64::from(f32::from(window.text_system().layout_line(text.clone(), size, &[style.to_run(text.len())], None).width.ceil()))
        };
        let shortest = f64::from(chrome.px(SHORTEST as f32));
        let pill_max = f64::from(chrome.px(PILL as f32));
        let name_max = f64::from(chrome.px(NAME as f32));
        let pill_gap = f64::from(chrome.px(PILL_GAP)).ceil();

        // What the work panel says beside the board needs no pill.
        away.retain(|one| !self.work.shows(one.item.id()));
        let more = |count: usize| SharedString::from(format!("+{count}"));
        let count_width = |len: usize, measure: &mut dyn FnMut(&SharedString, FontWeight) -> f64| {
            let widest = SharedString::from(format!("+{}", "8".repeat(len.max(1).to_string().len())));
            (2. * pad + icon + space + measure(&widest, FontWeight::BOLD) + 2.).ceil()
        };
        let pill_row = |len: usize, measure: &mut dyn FnMut(&SharedString, FontWeight) -> f64| {
            let count = count_width(len, measure);
            let least = f64::from(chrome.px(super::drawing_toolbar::CALLOUT_SIDE_MIN)).max(shortest + pill_gap + count);
            let (y, free) = self.beside_toolbar(viewport, MARGIN, height, least);
            (count, y, free)
        };
        let (mut count, mut y, mut free) = (0., 0., Vec::new());
        // Place bubbles against `room.clear`; any that would stack above `clear.y` become away pills, and if
        // the pill row drops lower, re-place remaining bubbles below it so none overlaps the pill row.
        let placed_bubbles = loop {
            if !away.is_empty() {
                (count, y, free) = pill_row(away.len(), &mut width);
                let pill_bottom = (y + height + GAP).ceil();
                if pill_bottom > room.clear.y {
                    let drop = pill_bottom - room.clear.y;
                    room.clear.y += drop;
                    room.clear.h = (room.clear.h - drop).max(0.);
                }
            }
            room.placed.clear();
            let mut kept = Vec::with_capacity(bubbles.len());
            let mut placed = Vec::with_capacity(bubbles.len());
            let mut moved = false;
            for (one, tile, ring, readable) in bubbles {
                let (name, says) = words(one.item);
                let says_w = width(&says, FontWeight::MEDIUM);
                let natural = (2. * pad + says_w + 1.).ceil();
                let Some(mut at) = room.bubble(tile, ring, [natural.min(ring.w.clamp(2. * SHORTEST, LONGEST)), height]) else {
                    if !self.work.shows(one.item.id()) {
                        away.push(one);
                        moved = true;
                    }
                    continue;
                };
                // Where the title cannot be read, or is under the bubble, that has the name.
                let named = !readable || at.y + height > tile.frame.y + 2.;
                let natural = if named {
                    (2. * pad + says_w + width(&name, FontWeight::BOLD).min(name_max) + space + 1.).ceil()
                } else {
                    natural
                };
                if named {
                    let most = if readable { tile.frame.w - CONTROLS * zoom } else { ring.w.min(pill_max) };
                    let Some(wider) = room.bubble(tile, ring, [natural.min(most.clamp(shortest, LONGEST)), height]) else {
                        if !self.work.shows(one.item.id()) {
                            away.push(one);
                            moved = true;
                        }
                        continue;
                    };
                    at = wider;
                }
                room.placed.push(at);
                kept.push((one, tile, ring, readable));
                placed.push((at, named, name, says, says_w, natural));
            }
            bubbles = kept;
            if !moved {
                break placed;
            }
        };

        for ((one, ..), (at, named, name, says, says_w, natural)) in bubbles.into_iter().zip(placed_bubbles) {
            let cut = (at.w < natural).then(|| whole(board, one.item, one.object)).flatten();
            let cap = name_cap((at.w.floor() - 2. * pad - space).max(0.), says_w, name_max);
            marks.push(told(self.callout("bubble", one.item, at, cx), cut, size)
                .children(named.then(|| div().flex_none().max_w(pixels(cap)).truncate().font_weight(FontWeight::BOLD).child(name)))
                .child(div().min_w_0().truncate().child(says))
                .into_any_element());
        }

        if away.is_empty() {
            return marks;
        }
        let pills: Vec<_> = away.iter().map(|one| {
            let (name, says) = words(one.item);
            let says_w = width(&says, FontWeight::MEDIUM);
            let natural = (2. * pad + icon + 2. * space + width(&name, FontWeight::BOLD).min(name_max) + says_w + 1.).ceil();
            (name, says, says_w, natural)
        }).collect();
        let widths: Vec<_> = pills.iter().map(|(.., natural)| natural.min(pill_max)).collect();
        let (places, rest) = line_up(&free, &widths, count, pill_gap, shortest);
        let shown = places.len();
        for ((one, (name, says, says_w, natural)), [x, w]) in away.iter().zip(pills).zip(places) {
            let at = Frame { x, y, w, h: height };
            let quiet = one.item.reason == Reason::Done;
            let cut = (w < natural).then(|| whole(board, one.item, one.object)).flatten();
            let cap = name_cap((w.floor() - 2. * pad - icon - 2. * space).max(0.), says_w, name_max);
            marks.push(told(self.callout("pill", one.item, at, cx), cut, size)
                .child(arrow(chrome.px(ICON), [one.to[0] - x, one.to[1] - y], if quiet { DONE } else { BOARD }))
                .child(div().flex_none().max_w(pixels(cap)).truncate().font_weight(FontWeight::BOLD).child(name))
                .child(div().min_w_0().truncate().when(quiet, |says| says.text_color(rgb(MUTED))).child(says))
                .into_any_element());
        }
        if let Some((x, first)) = rest.zip(away.get(shown)) {
            let color = if first.item.reason == Reason::Done { DONE } else { BOARD };
            marks.push(self.callout("more", first.item, Frame { x, y, w: count, h: height }, cx)
                .child(arrow(chrome.px(ICON), [first.to[0] - x, first.to[1] - y], color))
                .child(div().whitespace_nowrap().font_weight(FontWeight::BOLD).child(more(away.len() - shown)))
                .into_any_element());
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
            .absolute().left(pixels(at.x.round())).top(pixels(at.y.round())).w(pixels(at.w.floor())).h(pixels(at.h)).overflow_hidden()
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

    fn tile(at: usize, x: f64, y: f64, w: f64, h: f64) -> Tile {
        Tile { at, frame: Frame { x, y, w, h }, title: 27. }
    }

    fn bubble(tiles: &[Tile], own: Tile) -> Option<Frame> {
        Room { clear: CLEAR, tiles: tiles.to_vec(), placed: Vec::new() }.bubble(own, grown(own.frame, 6.), SIZE)
    }

    #[test]
    fn a_bubble_is_over_its_tile_and_else_over_its_title_but_never_over_another_tile_or_the_text() {
        let own = tile(0, 300., 300., 400., 200.);
        let at = bubble(&[own], own).unwrap();
        assert_eq!((at.x, at.y + at.h), (294., 290.));
        for gap in 0..=40 {
            let above = tile(1, 300., 100., 400., 200. - f64::from(gap));
            let at = bubble(&[own, above], own).unwrap();
            assert!(!at.intersects(above.frame) && at.y + at.h <= own.frame.y + own.title, "{gap}: {at:?}");
        }
        // Of a tile whose title is out of view, only what a bubble would hide is there.
        assert_eq!(bubble(&[own], tile(0, 300., 40., 400., 200.)), None);
    }

    #[test]
    fn a_bubble_moves_with_the_board_and_stays_in_view_without_a_jump() {
        let shown = |x: f64, y: f64| {
            let own = tile(0, x, y, 400., 600.);
            bubble(&[own, tile(1, x, y - 220., 400., 200.), tile(2, x - 420., y, 400., 600.)], own)
        };
        for way in [[1., 0.], [0., 1.], [1., 1.]] {
            let mut last = shown(-390., 51.).unwrap();
            for step in 1..600 {
                let at = shown(-390. + way[0] * f64::from(step), 51. + way[1] * f64::from(step)).unwrap();
                assert!((at.x - last.x).abs() <= 1. && (at.y - last.y).abs() <= 1., "{step}: {last:?} to {at:?}");
                assert!(at.x >= CLEAR.x && at.x + at.w <= CLEAR.x + CLEAR.w && at.y >= CLEAR.y && at.y + at.h <= CLEAR.y + CLEAR.h);
                last = at;
            }
        }
    }

    #[test]
    fn pills_fill_the_row_on_both_sides_of_the_toolbar_and_then_say_how_many_more() {
        let free = [[12., 500.], [900., 1400.]];
        let (all, more) = line_up(&free, &[200.; 4], 50., 8., SHORTEST);
        assert_eq!((all, more), (vec![[12., 200.], [220., 200.], [900., 200.], [1108., 200.]], None));
        let (some, more) = line_up(&free, &[200.; 9], 50., 8., SHORTEST);
        assert_eq!(some.last(), Some(&[1108., 200.]));
        assert_eq!(more, Some(1316.));
        // One that is too long is cut rather than left out.
        assert_eq!(line_up(&[[12., 200.]], &[260.], 50., 8., SHORTEST), (vec![[12., 188.]], None));
        assert_eq!(line_up(&[], &[260.], 50., 8., SHORTEST), (vec![], None));
        // Overflow pill never extends past the end of a stretch.
        assert_eq!(line_up(&[[12., 50.]], &[260.; 2], 60., 8., SHORTEST), (vec![], None));
    }

    #[test]
    fn pills_never_overlap_each_other_or_exceed_free_stretches() {
        struct Case {
            free: &'static [[f64; 2]],
            widths: &'static [f64],
            more: f64,
            gap: f64,
        }
        let cases = [
            // 960px Linux Work closed: two 349px stretches beside toolbar
            Case { free: &[[12., 361.], [599., 948.]], widths: &[260.; 6], more: 60., gap: 8. },
            // 520px macOS Work open (440px): single 496px stretch below toolbar
            Case { free: &[[12., 508.]], widths: &[260.; 6], more: 60., gap: 8. },
            // 720px split-screen Work closed: two 229px stretches beside toolbar
            Case { free: &[[12., 241.], [479., 708.]], widths: &[260.; 6], more: 60., gap: 8. },
            // Narrow split-screen below toolbar
            Case { free: &[[12., 348.]], widths: &[260.; 6], more: 60., gap: 8. },
            Case { free: &[[12., 188.]], widths: &[260.; 6], more: 60., gap: 8. },
        ];
        for Case { free, widths, more, gap } in cases {
            let (placed, rest) = line_up(free, widths, more, gap, SHORTEST);
            let mut boxes: Vec<[f64; 2]> = placed.iter().map(|&[x, w]| [x, x + w]).collect();
            if let Some(mx) = rest {
                boxes.push([mx, mx + more]);
            }
            for &[x0, x1] in &boxes {
                assert!(x1 > x0);
                assert!(
                    free.iter().any(|&[s, e]| x0 >= s && x1 <= e),
                    "pill [{x0}, {x1}] escapes {free:?}",
                );
            }
            for pair in boxes.windows(2) {
                assert!(pair[1][0] >= pair[0][1] + gap, "gap too small: {pair:?}");
            }
        }
    }

    #[test]
    fn stacked_second_bubble_stays_clear_of_below_toolbar_pill_row() {
        let clear = Frame { x: 0., y: 84., w: 520., h: 420. };
        let first = tile(0, 60., 96., 300., 200.);
        let near = tile(1, 90., 100., 300., 200.);
        let mut room = Room { clear, tiles: vec![first, near], placed: Vec::new() };
        let at_first = room.bubble(first, grown(first.frame, 6.), SIZE).unwrap();
        assert!(at_first.y >= clear.y);
        room.placed.push(at_first);
        // Stacking upward from `at_first` would push above `clear.y` into the dropped pill row, so it demotes.
        assert_eq!(room.bubble(near, grown(near.frame, 6.), SIZE), None);

        // Lower on the board, a second crowded bubble still stacks above the first inside `clear`.
        let low_first = tile(0, 60., 220., 300., 200.);
        let low_near = tile(1, 90., 224., 300., 200.);
        let mut low_room = Room { clear, tiles: vec![low_first, low_near], placed: Vec::new() };
        let low_a = low_room.bubble(low_first, grown(low_first.frame, 6.), SIZE).unwrap();
        low_room.placed.push(low_a);
        let low_b = low_room.bubble(low_near, grown(low_near.frame, 6.), SIZE).unwrap();
        assert!(low_b.y >= clear.y);
        assert!(low_b.y + low_b.h + GAP <= low_a.y);

        // Narrow canvas clamps bubble width inside the margins.
        let narrow = Frame { x: 0., y: 84., w: 200., h: 420. };
        let narrow_tile = tile(0, 20., 150., 240., 200.);
        let narrow_room = Room { clear: narrow, tiles: vec![narrow_tile], placed: Vec::new() };
        let clamped = narrow_room.bubble(narrow_tile, grown(narrow_tile.frame, 6.), [260., 26.]).unwrap();
        assert!(clamped.x >= narrow.x + MARGIN && clamped.x + clamped.w <= narrow.x + narrow.w - MARGIN);
    }

    #[test]
    fn name_cap_uses_allocated_width_without_starving_detail() {
        // Unshrunk "Done" pill (name 85px, says 30px, inner 116px): name fits completely instead of 55% (63.8px).
        assert_eq!(name_cap(116., 30., NAME), 85.);
        // Unshrunk long name with short detail uses full `name_max` instead of 55%.
        assert_eq!(name_cap(131., 30., NAME), NAME);
        // Shrunk pill with short detail keeps detail intact and gives remaining space to name.
        assert_eq!(name_cap(92., 30., NAME), 61.);
        // Shrunk pill with long detail keeps balanced 55/45 split so neither starves.
        assert!((name_cap(92., 140., NAME) - 92. * 0.55).abs() < 1e-9);
    }

    #[test]
    fn single_pill_at_narrow_width_and_enlarged_chrome_clips_instead_of_plus_one() {
        // 640px split-screen with 440px Work panel -> 200px canvas -> 176px stretch at 150% chrome (shortest=180, more=87).
        assert_eq!(line_up(&[[12., 188.]], &[260.], 87., 12., 180.), (vec![[12., 176.]], None));
        // Minimum 144px canvas (120px stretch) at 150% chrome still shows a clipped pill instead of +1.
        assert_eq!(line_up(&[[12., 132.]], &[260.], 87., 12., 180.), (vec![[12., 120.]], None));
        // When too tight to show a readable clipped name, fall back to +1 without overflowing.
        assert_eq!(line_up(&[[12., 112.]], &[260.], 87., 12., 180.), (vec![], Some(12.)));
        // Two pills in 176px at 150% chrome cannot fit pill + gap + "+1", so +2 still shows cleanly.
        assert_eq!(line_up(&[[12., 188.]], &[260.; 2], 87., 12., 180.), (vec![], Some(12.)));
        // When a wider later stretch meets full `shortest`, a single pill still chooses the wider stretch.
        assert_eq!(line_up(&[[12., 150.], [300., 500.]], &[260.], 87., 12., 180.), (vec![[300., 200.]], None));
    }
}
