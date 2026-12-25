//! What the tiles of a board look like while it is too small to read them: each one's picture with
//! its name over it, and the color of what its agent does.

use super::attention::Reason;
use super::browser_tiles::{self, Browsers};
use super::changes_tiles::ChangesTiles;
use super::code_tiles::{CodeTiles, Request};
use super::graph_tiles::GraphTiles;
use super::image_tiles::{self, Art, Images};
use super::miniature::{Pen, Sketch, Small, whole};
use super::note_tiles::NoteTiles;
use super::terminal_view::Terminals;
use super::web_tiles::WebTiles;
use super::{
    BODY_ZOOM, ChromeTextSize, IMAGE_CAPTION, Notice, PREVIEW_GAP, PREVIEW_LINE, TILE_HEADER, browser_chrome, device_pixel,
    graph_body, pixels, question, short_line,
};
use crate::palette::{ACCENT, BOARD, ERROR, HAIRLINE, INK, MUTED, OUTLINE, RAISED, TILE, rgb, tint};
use easl_desktop::{BoardObject, BodyFont, Frame, Kind, Scene};
use gpui::{
    AnyElement, App, Bounds, Corners, FontWeight, IntoElement, Pixels, RenderImage, ShapedLine, SharedString, Styled, TextAlign, TextRun,
    Window, canvas, fill, point, px, size,
};
use std::sync::Arc;

/// The least size of a tile on screen that has its name on it, and the height of the bar it is in.
const NAMED: [f64; 2] = [44., 27.];
pub(super) const BAR: f64 = 15.;
/// The size of a name.
const NAME: f32 = 10.5;
/// The zoom from which on names are as they are to be read: up to [`BODY_ZOOM`] they turn into the
/// tile's own title.
const NAMES: f64 = 0.28;

/// One tile of a board that is too small to read.
pub(super) struct Tile {
    pub(super) frame: Frame,
    pub(super) picture: Option<(Arc<RenderImage>, usize)>,
    pub(super) name: Option<SharedString>,
    /// What it wants of the user, or that its agent works.
    pub(super) state: Option<State>,
    /// The ring round a selected tile.
    pub(super) ring: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Working,
    Wants(Reason),
}

impl State {
    pub(super) fn of(object: &BoardObject, reason: Option<Reason>) -> Option<Self> {
        reason.map(Self::Wants).or_else(|| (object.terminal_lifecycle() == Some("working")).then_some(Self::Working))
    }

    fn color(self) -> u32 {
        match self {
            Self::Working => ACCENT,
            Self::Wants(reason) => reason.color(),
        }
    }
}

/// The tiles between two other things on the board, which share a canvas.
pub(super) struct Overview {
    tiles: Vec<Tile>,
    chrome: ChromeTextSize,
    zoom: f64,
}

impl Overview {
    pub(super) fn new(chrome: ChromeTextSize, zoom: f64) -> Self {
        Self { tiles: Vec::new(), chrome, zoom }
    }

    /// Whether a tile on `frame` has room for its name.
    pub(super) fn names(&self, frame: Frame) -> bool {
        let scale = f64::from(f32::from(self.chrome.px(1.)));
        frame.w >= NAMED[0] && frame.h >= NAMED[1] * scale
    }

    pub(super) fn push(&mut self, tile: Tile) {
        self.tiles.push(tile);
    }

    pub(super) fn flush(&mut self, children: &mut Vec<AnyElement>) {
        if self.tiles.is_empty() {
            return;
        }
        let (tiles, chrome, zoom) = (std::mem::take(&mut self.tiles), self.chrome, self.zoom);
        children.push(canvas(|_, _, _| {}, move |area, (), window, cx| {
            for tile in tiles {
                tile.paint(area.origin, chrome, zoom, window, cx);
            }
        }).absolute().inset_0().into_any_element());
    }
}

/// `bounds` on whole pixels of the display.
fn snapped(bounds: Bounds<Pixels>, scale: f32) -> [f32; 4] {
    [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()].map(|value| device_pixel(value.into(), scale))
}

impl Tile {
    fn paint(self, origin: gpui::Point<Pixels>, chrome: ChromeTextSize, zoom: f64, window: &mut Window, cx: &mut App) {
        let Self { frame, picture, name, state, ring } = self;
        let scale = window.scale_factor();
        let bounds = Bounds::new(origin + point(pixels(frame.x), pixels(frame.y)), size(pixels(frame.w), pixels(frame.h)));
        let [left, top, right, bottom] = snapped(bounds, scale);
        let at = |[left, top, right, bottom]: [f32; 4]| {
            Bounds::from_corners(point(px(left / scale), px(top / scale)), point(px(right / scale), px(bottom / scale)))
        };
        let line = device_pixel(1., scale).max(1.);
        let inner = [left + line, top + line, right - line, bottom - line];
        let (width, height) = (inner[2] - inner[0], inner[3] - inner[1]);
        // A picture and a name say where the tile is; without them its edge has to.
        window.paint_quad(fill(at([left, top, right, bottom]), rgb(if picture.is_some() { HAIRLINE } else { OUTLINE })));
        if width <= 0. || height <= 0. {
            return;
        }
        match picture {
            Some((image, level)) => {
                let _ = window.paint_image(at(inner), at([left, top, right, bottom]), Corners::default(), image, level, false);
            }
            None => window.paint_quad(fill(at(inner), rgb(TILE))),
        }
        let marked = state.filter(|state| *state != State::Working).map(State::color);
        if let Some(color) = marked {
            // The smaller the tile, the more of it has the color.
            let strength = (46. - f64::from(height / scale) * 0.3).clamp(18., 46.) as u8;
            window.paint_quad(fill(at(inner), tint(color, strength)));
        }
        // Out to where the board can be read, the bar is the tile's own header, as large as that.
        let far = ((BODY_ZOOM - zoom) / (BODY_ZOOM - NAMES)).clamp(0., 1.);
        let own = 1. + TILE_HEADER * zoom;
        let bar = own + (f64::from(f32::from(chrome.px(BAR as f32))) - own).max(0.) * far;
        let bar = [inner[0], inner[1], inner[2], device_pixel(bounds.top().into(), scale) + (bar as f32 * scale).round()];
        let least = f32::from(super::title_size(chrome.px(super::TILE_TITLE), zoom as f32));
        // In few steps, as each size of a letter is drawn once and kept.
        let size = ((least + (f32::from(chrome.px(NAME)) - least) * far as f32) * 2.).round() / 2.;
        let pad = 4. * scale;
        // What wants something of the user has a ring round all of it.
        let working = state == Some(State::Working);
        let dot = if working { 6. * scale + pad } else { 0. };
        let room = px((bar[2] - bar[0] - 2. * pad - dot) / scale);
        if let Some(name) = name.and_then(|name| shaped(name, px(size), room, window)) {
            window.paint_quad(fill(at(bar), rgb(RAISED)));
            let line = at([bar[0] + pad, bar[1], bar[2], bar[3]]);
            let _ = name.paint(line.origin, line.size.height, TextAlign::Left, None, window, cx);
            if working {
                let (x, y, r) = (bar[2] - pad - 3. * scale, (bar[1] + bar[3]) / 2., 3. * scale);
                window.paint_quad(fill(at([x - r, y - r, x + r, y + r]), rgb(ACCENT)).corner_radii(px(r / scale)));
            }
        } else if working {
            let r = (height.min(width) / 5.).clamp(2. * scale, 3.5 * scale);
            let (x, y) = (inner[2] - r - 2. * scale, inner[1] + r + 2. * scale);
            let ring = r + scale;
            window.paint_quad(fill(at([x - ring, y - ring, x + ring, y + ring]), rgb(BOARD)).corner_radii(px(ring / scale)));
            window.paint_quad(fill(at([x - r, y - r, x + r, y + r]), rgb(ACCENT)).corner_radii(px(r / scale)));
        }
        if let Some(color) = ring.or(marked) {
            let thick = (2. * scale).round();
            window.paint_quad(gpui::outline(at([left, top, right, bottom]), rgb(color), gpui::BorderStyle::Solid)
                .border_widths(px(thick / scale)));
        }
    }
}

/// `name` on one line, cut with an ellipsis where it is longer than `room`, unless that leaves so few
/// of its letters that they say nothing.
fn shaped(name: SharedString, size: Pixels, room: Pixels, window: &Window) -> Option<ShapedLine> {
    let mut font = window.text_style().font();
    font.weight = FontWeight::MEDIUM;
    let run = |text: &SharedString| [TextRun { len: text.len(), font: font.clone(), color: rgb(INK).into(), ..TextRun::default() }];
    let mut line = window.text_system().shape_line(name.clone(), size, &run(&name), None);
    if line.width > room {
        if room < size * 4.5 {
            return None;
        }
        let end = line.index_for_x(room - size * 0.8).unwrap_or(0);
        let cut = SharedString::from(format!("{}…", name[..end].trim_end()));
        line = window.text_system().shape_line(cut.clone(), size, &run(&cut), None);
    }
    Some(line)
}

/// The body of a tile that can be read, from the picture of it: `picture` is of the whole tile, on
/// `frame` at `zoom`.
pub(super) fn stand_in(picture: Arc<RenderImage>, level: usize, frame: Frame, zoom: f64) -> impl IntoElement {
    let body = super::image_body(frame, zoom);
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        let origin = bounds.origin - point(pixels(body.x), pixels(body.y));
        let whole = Bounds::new(origin, size(pixels(frame.w), pixels(frame.h)));
        let _ = window.paint_image(bounds, whole, Corners::default(), picture, level, false);
    }).absolute().left(pixels(body.x)).top(pixels(body.y)).w(pixels(body.w)).h(pixels(body.h))
}

/// What has the contents of the tiles.
pub(super) struct Contents<'a> {
    pub(super) board: &'a Scene,
    pub(super) notes: &'a mut NoteTiles,
    pub(super) code: &'a mut CodeTiles,
    pub(super) changes: &'a mut ChangesTiles,
    pub(super) images: &'a mut Images,
    pub(super) web: &'a mut WebTiles,
    pub(super) browsers: &'a Browsers,
    pub(super) graphs: &'a GraphTiles,
    pub(super) terminals: &'a Terminals,
    pub(super) chrome: ChromeTextSize,
    /// The pixels of the display to one of the window.
    pub(super) density: f32,
    /// The host answers, so what a tile waits for will come.
    pub(super) live: bool,
}

/// What a tile still needs for its picture.
pub(super) enum Needs {
    Code(Request),
    Changes,
    Note,
    Image(u32),
}

impl Contents<'_> {
    /// The version of what the tile of `object` shows, if it can change without the tile.
    pub(super) fn version(&self, object: &BoardObject) -> Option<u64> {
        match object.kind {
            Kind::Terminal => self.terminals.screen_version(&object.id),
            Kind::Browser => self.browsers.still(object).map(|image| image.id.0 as u64),
            Kind::Changes => self.changes.version(&object.id),
            Kind::Image => self.images.snapshot(&object.id).map(|image| image.id.0 as u64),
            Kind::Html | Kind::Video => self.web.still(&object.id).or_else(|| self.images.snapshot(&object.id))
                .map(|image| image.id.0 as u64),
            _ => None,
        }
    }

    /// What the picture of the tile is made of, once the tile has its contents, or what it needs for that.
    pub(super) fn sketch(&mut self, object: &BoardObject, window: &Window) -> Result<Sketch, Option<Needs>> {
        let mut pen = Pen::new(object, window.text_system());
        let waits = |small: Small<Request>, needs: fn(Request) -> Needs| match small {
            Small::Drawn => None,
            Small::Waits(request) => Some(request.map(needs)),
        };
        let body = graph_body(whole(object), 1.);
        let left = match object.kind {
            _ if object.problem().is_some() => {
                plain(object, None, &mut pen);
                None
            }
            Kind::Terminal => match self.terminals.screen(object) {
                Some(screen) => {
                    pen.screen(screen);
                    None
                }
                None => match self.terminals.trouble(&object.id) {
                    Some(reason) => {
                        let style = pen.style(false, FontWeight::NORMAL, [12., PREVIEW_LINE], MUTED);
                        pen.paragraph(reason, style, [9., 1. + TILE_HEADER + 8.], object.frame.w - 18.);
                        None
                    }
                    None => Some(None),
                },
            },
            Kind::Note => match self.notes.draw_small(object, &mut pen) {
                Small::Drawn => None,
                Small::Waits(read) => Some(read.map(|()| Needs::Note)),
            },
            Kind::Code => waits(self.code.draw_code(object, &mut pen), Needs::Code),
            Kind::Changes => match self.changes.draw_small(object, &mut pen, window) {
                Small::Drawn => None,
                Small::Waits(read) => Some(read.map(|()| Needs::Changes)),
            },
            Kind::Question => {
                question::draw_small(self.board, object, self.chrome, &mut pen);
                None
            }
            Kind::Diagram => {
                self.graphs.draw_small(object, body, &mut pen);
                None
            }
            Kind::Image | Kind::Html | Kind::Video => self.picture(object, body, &mut pen),
            Kind::Browser => {
                self.page(object, &mut pen);
                None
            }
            _ => {
                plain(object, None, &mut pen);
                None
            }
        };
        match left {
            Some(needs) if self.live => Err(needs),
            _ => Ok(pen.done()),
        }
    }

    fn picture(&mut self, object: &BoardObject, body: Frame, pen: &mut Pen<'_>) -> Option<Option<Needs>> {
        let rendered = image_tiles::rendered(&object.kind);
        let far = Frame { w: body.w * BODY_ZOOM, h: body.h * BODY_ZOOM, ..body };
        let tier = image_tiles::tier(far, self.density);
        let (mut art, wanted) = self.images.observe(object, tier);
        if rendered {
            let undrawn = self.web.draws() || self.images.undrawn(&object.id);
            if let Some(local) = self.web.observe(object, BODY_ZOOM * f64::from(self.density), undrawn) {
                art = local;
            } else if matches!(art, Art::Static) {
                return Some(None);
            }
        }
        match art {
            Art::Preview(image, span) => {
                let caption = object.image_caption.as_deref().filter(|_| body.h >= 2. * IMAGE_CAPTION);
                let room = caption.map_or(0., |_| IMAGE_CAPTION);
                pen.image(image, Frame { h: body.h - room, ..body }, span);
                if let Some(caption) = caption {
                    let style = pen.style(false, FontWeight::NORMAL, [12., room], MUTED);
                    pen.words(short_line(caption), style, [body.x + 10., body.y + body.h - room], body.w - 20., 1);
                }
                None
            }
            Art::Local(Some(image), _) => {
                pen.image(image, body, f32::INFINITY);
                None
            }
            Art::Local(None, _) if self.web.waits(&object.id) => Some(None),
            Art::Local(None, label) => {
                let style = pen.style(false, FontWeight::NORMAL, [12., PREVIEW_LINE], MUTED);
                pen.words(label.unwrap_or_default(), style, [9., 1. + TILE_HEADER + PREVIEW_GAP], body.w - 16., 1);
                None
            }
            Art::Static if wanted || self.images.waits(&object.id) => Some(wanted.then_some(Needs::Image(tier))),
            art => {
                plain(object, super::notice(object, &art), pen);
                None
            }
        }
    }

    fn page(&self, object: &BoardObject, pen: &mut Pen<'_>) {
        let body = browser_tiles::local_body(whole(object), 1.);
        let bar = Frame { y: 1. + TILE_HEADER, h: browser_chrome::HEIGHT, ..body };
        pen.fill(bar, RAISED);
        pen.fill(Frame { y: bar.y + bar.h - 1., h: 1., ..bar }, HAIRLINE);
        if let Some(page) = &object.page {
            let style = pen.style(false, FontWeight::NORMAL, [12., bar.h], MUTED);
            pen.words(short_line(&page.url), style, [bar.x + 92., bar.y], bar.w - 100., 1);
        }
        if let Some(image) = self.browsers.still(object) {
            pen.image(image.clone(), body, f32::INFINITY);
        }
    }
}

/// Draws what the tile's own properties say of it.
fn plain(object: &BoardObject, notice: Option<Notice>, pen: &mut Pen<'_>) {
    let room = object.frame.w - 18.;
    let line = |n: usize| 1. + TILE_HEADER + PREVIEW_GAP + n as f64 * PREVIEW_LINE;
    let mut rows = 0;
    let notice = notice.or_else(|| object.problem().map(|problem| Notice::Broken(problem.label())));
    if let Some(notice) = notice {
        let (label, color) = match notice {
            Notice::Hint(label) => (label, INK),
            Notice::Broken(label) => (label, ERROR),
        };
        let style = pen.style(false, FontWeight::MEDIUM, [12., PREVIEW_LINE], color);
        pen.words(label, style, [9., line(0)], room, 1);
        rows = 1;
    }
    let Some(body) = object.body() else { return };
    let mono = body.font == BodyFont::Mono;
    let style = pen.style(mono, FontWeight::NORMAL, [if mono { 11. } else { 12. }, PREVIEW_LINE], MUTED);
    for text in &body.lines {
        if line(rows + 1) > object.frame.h {
            break;
        }
        rows += if mono {
            pen.words(text.to_string(), style, [9., line(rows)], room, 1);
            1
        } else {
            (pen.paragraph(text, style, [9., line(rows)], room) / PREVIEW_LINE) as usize
        }.max(1);
    }
}
