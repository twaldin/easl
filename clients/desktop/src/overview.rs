//! The tiles of a board that is zoomed out below [`BODY_ZOOM`]: each one's picture, which looks like the
//! tile itself, only smaller.

use super::browser_tiles::{self, Browsers};
use super::changes_tiles::ChangesTiles;
use super::code_tiles::{CodeTiles, Request};
use super::graph_tiles::GraphTiles;
use super::icons::{self, Icon};
use super::image_tiles::{self, Art, Images};
use super::miniature::{Control, Pen, Shot, Sketch, Small, TitleBar, Type, whole};
use super::note_tiles::NoteTiles;
use super::terminal_view::Terminals;
use super::tile_frame::{CONTROL, GAP, LEFT, RIGHT};
use super::web_tiles::{self, WebTiles};
use super::{
    BODY_ZOOM, CardText, ChromeTextSize, DETAIL, IMAGE_CAPTION, Notice, PREVIEW_GAP, PREVIEW_LINE, TILE_HEADER, TILE_TITLE,
    author_width, browser_chrome, device_pixel, graph_body, pixels, short_line, tile_zoom, titled,
};
use crate::palette::{ERROR, INK, MUTED, TILE, rgb};
use easl_desktop::{BoardObject, BodyFont, Frame, Kind};
use gpui::{
    AnyElement, Bounds, Corners, FontWeight, IntoElement, Pixels, SharedString, Styled, Window, canvas, fill, point, px,
    size,
};
use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};

/// One tile of a board that is zoomed out.
pub(super) struct Tile {
    pub(super) frame: Frame,
    pub(super) picture: Option<Shot>,
    /// How round its corners are.
    pub(super) corner: f64,
    pub(super) edge: u32,
}

/// The tiles between two other things on the board, which share a canvas.
#[derive(Default)]
pub(super) struct Overview {
    tiles: Vec<Tile>,
}

impl Overview {
    pub(super) fn push(&mut self, tile: Tile) {
        self.tiles.push(tile);
    }

    pub(super) fn flush(&mut self, children: &mut Vec<AnyElement>) {
        if self.tiles.is_empty() {
            return;
        }
        let tiles = std::mem::take(&mut self.tiles);
        children.push(canvas(|_, _, _| {}, move |area, (), window, _| {
            for tile in tiles {
                tile.paint(area.origin, window);
            }
        }).absolute().inset_0().into_any_element());
    }
}

impl Tile {
    fn paint(self, origin: gpui::Point<Pixels>, window: &mut Window) {
        let Self { frame, picture, corner, edge } = self;
        let scale = window.scale_factor();
        // On whole pixels of the display, as the tile itself.
        let whole = |length: Pixels| px(device_pixel(length.into(), scale) / scale);
        let bounds = Bounds::new(
            point(whole(origin.x + pixels(frame.x)), whole(origin.y + pixels(frame.y))),
            size(whole(pixels(frame.w)), whole(pixels(frame.h))),
        );
        let corners = Corners::all(pixels(corner));
        match picture {
            Some(Shot { image, level }) => {
                let _ = window.paint_image(bounds, bounds, corners, image, level, false);
            }
            None => window.paint_quad(fill(bounds, rgb(TILE)).corner_radii(corners)),
        }
        window.paint_quad(gpui::outline(bounds, rgb(edge), gpui::BorderStyle::Solid).corner_radii(corners));
    }
}

/// What the title bar of a tile says while the pointer is elsewhere.
#[derive(Hash)]
pub(super) struct Bar<'a> {
    pub(super) title: Cow<'a, str>,
    pub(super) mark: (Icon, u32),
    /// How a terminal's program does.
    pub(super) says: Option<(SharedString, u32)>,
    /// Whether that has ended, and so Restart stays.
    pub(super) ended: bool,
    pub(super) author: Option<&'a str>,
    /// The content zoom, unless that is 100%.
    pub(super) percent: Option<u32>,
}

impl Bar<'_> {
    /// Another for each thing that it can say.
    pub(super) fn version(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.hash(&mut hasher);
        hasher.finish()
    }

    /// Draws it where the tile at `zoom` has it. `snapshot` is what it says of the image that the tile holds.
    fn draw(&self, object: &BoardObject, snapshot: Option<SharedString>, chrome: ChromeTextSize, zoom: f64, pen: &mut Pen<'_>) {
        let text = CardText::new(chrome, zoom);
        let style = |pen: &Pen<'_>, weight, size: Pixels, color| pen.style(false, weight, [f64::from(f32::from(size)) / zoom, TILE_HEADER], color);
        let title = (SharedString::from(short_line(&self.title)), style(pen, FontWeight::MEDIUM, text.title.0, INK));
        let detail = style(pen, FontWeight::NORMAL, text.detail.0, MUTED);
        let mut controls = Vec::new();
        let mut kept = 0.;
        if self.ended || self.percent.is_some() {
            let side = f64::from(CONTROL);
            controls.push(Control::Space(side));
            if object.kind == Kind::Terminal {
                controls.push(if self.ended { Control::Icon(icons::RESTART, side) } else { Control::Space(side) });
            }
            kept = side * controls.len() as f64;
            if let Some(percent) = self.percent {
                let [value, step] = [tile_zoom::VALUE, tile_zoom::STEP].map(|width| f64::from(f32::from(chrome.px(width))));
                let small = pen.style(false, FontWeight::NORMAL, [f64::from(f32::from(chrome.px(11.))), TILE_HEADER], MUTED);
                controls.extend([Control::Space(step), Control::Text(format!("{percent}%").into(), small, value)]);
                kept += value + step;
            }
        }
        let mut words = Vec::new();
        if let Some((says, color)) = self.says.clone().filter(|(says, _)| !says.is_empty()) {
            words.push((says, Type { color, ..detail }, None));
        } else {
            let sides = f64::from(LEFT + RIGHT + 14. + GAP) + 2. + kept + snapshot.as_ref().map_or(0., |label| 8. + pen.width(label, detail));
            let space = object.frame.w - sides;
            words.extend(snapshot.map(|label| (label, detail, None)));
            if let Some(author) = self.author.filter(|_| space >= 160.) {
                let label = SharedString::from(format!("by {}", short_line(author)));
                let width = author_width(pixels(pen.width(&label, detail)), pixels(pen.width(&title.0, title.1)), pixels(space));
                words.push((label, detail, Some(f32::from(width).into())));
            }
        }
        let natural = [TILE_TITLE, DETAIL].map(|size| f64::from(f32::from(chrome.px(size))));
        pen.bar(TitleBar { mark: self.mark, title, natural, words, controls });
    }
}

/// The body of a tile that can be read, from the picture of it: `picture` is of the whole tile, on
/// `frame` at `zoom`.
pub(super) fn stand_in(Shot { image, level }: Shot, frame: Frame, zoom: f64) -> impl IntoElement {
    let body = super::image_body(frame, zoom);
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        let origin = bounds.origin - point(pixels(body.x), pixels(body.y));
        let whole = Bounds::new(origin, size(pixels(frame.w), pixels(frame.h)));
        let _ = window.paint_image(bounds, whole, Corners::default(), image, level, false);
    }).absolute().left(pixels(body.x)).top(pixels(body.y)).w(pixels(body.w)).h(pixels(body.h))
}

/// What has the contents of the tiles.
pub(super) struct Contents<'a> {
    pub(super) notes: &'a mut NoteTiles,
    pub(super) code: &'a mut CodeTiles,
    pub(super) changes: &'a mut ChangesTiles,
    pub(super) images: &'a mut Images,
    pub(super) web: &'a mut WebTiles,
    pub(super) browsers: &'a Browsers,
    pub(super) graphs: &'a GraphTiles,
    pub(super) terminals: &'a Terminals,
    pub(super) chrome: ChromeTextSize,
    /// The zoom of the board, and the pixels of the display to one of the window.
    pub(super) zoom: f64,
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
    pub(super) fn sketch(&mut self, object: &BoardObject, bar: &Bar<'_>, window: &Window) -> Result<Sketch, Option<Needs>> {
        let mut snapshot = None;
        let mut pen = Pen::new(object, self.zoom, self.density, window.text_system());
        let waits = |small: Small<Request>, needs: fn(Request) -> Needs| match small {
            Small::Drawn => None,
            Small::Waits(request) => Some(request.map(needs)),
        };
        // An edge is one pixel at every zoom.
        let edges = 2. * pen.point() - 2.;
        let body = graph_body(whole(object), 1.);
        let body = Frame { w: body.w - edges, h: body.h - edges, ..body };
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
            Kind::Diagram => {
                self.graphs.draw_small(object, body, &mut pen);
                None
            }
            Kind::Image | Kind::Html | Kind::Video => self.picture(object, body, &mut snapshot, &mut pen),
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
            _ => {
                if titled(object.frame, 1.) {
                    bar.draw(object, snapshot, self.chrome, self.zoom, &mut pen);
                }
                Ok(pen.done())
            }
        }
    }

    fn picture(
        &mut self, object: &BoardObject, body: Frame, snapshot: &mut Option<SharedString>, pen: &mut Pen<'_>,
    ) -> Option<Option<Needs>> {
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
        *snapshot = match &art {
            Art::Local(_, label) => label.clone(),
            _ if !rendered => None,
            Art::Preview(..) => Some("Snapshot".into()),
            _ => Some("Snapshot unavailable".into()),
        };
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
                pen.fill(body, web_tiles::beside(&object.kind, &image));
                pen.page(image, body, self.web.stretch(object));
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
        let edges = 2. * pen.point() - 2.;
        let body = browser_tiles::local_body(whole(object), 1.);
        let body = Frame { w: body.w - edges, h: body.h - edges, ..body };
        if browser_chrome::fits(whole(object), 1.) {
            browser_chrome::draw_small(object, self.browsers.page(object), self.live, self.chrome, pen);
        }
        if let Some(image) = self.browsers.still(object) {
            pen.page(image.clone(), body, self.browsers.stretch(object));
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
