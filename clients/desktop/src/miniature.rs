//! Pictures of tiles, for a board zoomed out below [`super::BODY_ZOOM`]. Each is drawn off the main
//! thread, when what its tile shows has changed and when the board comes to rest at another zoom, with
//! the glyphs and on the pixels that the tile itself would have there. Every frame after that only
//! paints it, scaled while the zoom moves.

use super::{TILE_HEADER, Viewer, device_pixel, icons::{self, Icon}, image_tiles::rendered, terminal_view::Screen, zoom_text::step};
use super::tile_frame::{CONTROL, GAP, INSET, LEFT, SAYS, TITLE, end as words_end};
use crate::{palette::{self, HAIRLINE, HEADER, MUTED, OUTLINE, TILE, resolve}, settings};
use easl_desktop::{BoardObject, Frame, Kind};
use gpui::{
    Context, FontId, FontRun, FontStyle, FontWeight, GlyphId, LineLayout, PlatformTextSystem, RenderGlyphParams, RenderImage,
    SharedString, SvgRenderer, Task, TextRun, TruncateFrom, WindowTextSystem, font, get_gamma_correction_ratios, point, px,
};
use image::{Frame as Still, ImageBuffer, Rgba, RgbaImage, imageops};
use std::{collections::HashMap, sync::{Arc, OnceLock}, time::{Duration, Instant}};

/// The most that the pictures of a board take before they are only as sharp as it shows them.
const CACHE_BYTES: usize = 96 * 1024 * 1024;
/// How many sizes there are of a picture, each half of the one before.
const LEVELS: u8 = 4;
/// The least number of pixels to a length of 1 at 100% that text is drawn at. A picture that shows less is
/// drawn larger and halved, so that small text keeps even lines.
const LEAST: f32 = 0.2;
/// The longest side of a picture, in pixels.
const LONGEST: f32 = 4096.;
/// How long the zoom of the board stays the same before the pictures are drawn for it.
const REST: Duration = Duration::from_millis(120);
/// How many tiles a frame shows as themselves while their pictures are drawn.
const THEMSELVES: usize = 48;
/// The glyphs that are kept from one picture to the next.
const GLYPHS: usize = 8192;
/// GPUI draws a glyph at one of so many places in a pixel.
const PLACES: f32 = 4.;

static FONTS: OnceLock<Arc<dyn PlatformTextSystem>> = OnceLock::new();

/// Takes the text system that the app's windows draw with, which GPUI does not lend.
pub(crate) fn set_fonts(fonts: Arc<dyn PlatformTextSystem>) {
    let _ = FONTS.set(fonts);
}

/// A stretch of text: its length, its font and its color.
pub(super) type Run = (usize, FontId, u32);

/// Text from the left top of its first line on, in the lengths of a tile at 100%.
struct Words {
    text: SharedString,
    runs: Vec<Run>,
    size: f32,
    /// How large its letters are drawn for that size.
    part: f32,
    line: f32,
    at: [f32; 2],
    /// How wide its lines are. What is longer is cut, or goes on in the next of `lines`.
    room: f32,
    lines: usize,
    /// How much of the space beside a line is before it.
    lead: f32,
}

enum Mark {
    Fill(Frame, u32),
    /// A color over what is there, so strong.
    Shade(Frame, u32, u8),
    /// A box with rounded corners and maybe an edge, one point wide at every zoom.
    Box(Frame, f32, u32, Option<u32>),
    /// What follows up to `Out` is in a box that starts here, which GPUI puts on a whole pixel.
    In([f32; 2]),
    Out,
    Triangle([[f32; 2]; 3], u32),
    Icon(Icon, Frame, u32),
    Bar(TitleBar),
    Words(Words),
    /// A picture in the middle of a box, whose pixels are at most so many points wide, or one of a page that
    /// is so many times as large as the box.
    Image(Arc<RenderImage>, Frame, f32, f32),
    Screen(Screen),
    Line(Vec<[f32; 2]>, f32, u32),
}

/// A title bar as `tile_frame` lays it out, in the lengths of a tile at 100%.
pub(super) struct TitleBar {
    pub(super) mark: (Icon, u32),
    pub(super) title: (SharedString, Type),
    /// The zoom of the tile's contents, after its title.
    pub(super) level: Option<(SharedString, Type)>,
    /// The sizes of the title and the words at 100%, below which they do not shrink with the tile.
    pub(super) natural: [f64; 2],
    /// At its right, and how wide they are if that is not as wide as they need.
    pub(super) words: Vec<(SharedString, Type, Option<f64>)>,
    pub(super) cross: bool,
}

/// What a picture is made of, in the lengths of its tile at 100%, from the tile's left top.
pub(super) struct Sketch {
    size: [f64; 2],
    marks: Vec<Mark>,
}

/// The size and the height of a line of text, and its color.
#[derive(Clone, Copy)]
pub(super) struct Type {
    pub(super) font: FontId,
    pub(super) size: f64,
    pub(super) line: f64,
    pub(super) color: u32,
}

/// Whether a tile's contents are in its [`Sketch`].
pub(super) enum Small<R> {
    Drawn,
    /// It still waits for them, and for what has to be asked for.
    Waits(Option<R>),
}

/// The frame of a tile at 100%, from its own left top.
pub(super) fn whole(object: &BoardObject) -> Frame {
    Frame { x: 0., y: 0., ..object.frame }
}

/// Collects a tile's [`Sketch`].
pub(super) struct Pen<'a> {
    text: &'a WindowTextSystem,
    zoom: f64,
    density: f32,
    marks: Vec<Mark>,
    size: [f64; 2],
}

impl<'a> Pen<'a> {
    /// For the tile of `object` at `zoom`, on a display of `density` pixels to a point.
    pub(super) fn new(object: &BoardObject, zoom: f64, density: f32, text: &'a WindowTextSystem) -> Self {
        let mut pen = Self { text, zoom, density, marks: Vec::new(), size: [object.frame.w, object.frame.h] };
        pen.fill(whole(object), TILE);
        if super::titled(object.frame, 1.) {
            pen.fill(Frame { h: 1. + TILE_HEADER, ..whole(object) }, HEADER);
        }
        pen
    }

    pub(super) fn done(self) -> Sketch {
        Sketch { size: self.size, marks: self.marks }
    }

    /// The length at 100% of what is one point long at every zoom.
    pub(super) fn point(&self) -> f64 {
        1. / self.zoom
    }

    /// `length` as GPUI lays it out: in whole pixels.
    pub(super) fn whole(&self, length: f64) -> f64 {
        f64::from(device_pixel((length * self.zoom) as f32, self.density) / self.density) / self.zoom
    }

    /// Where the right edge of the tile starts.
    pub(super) fn right(&self) -> f64 {
        1. + self.whole(self.size[0]) - 2. * self.point()
    }

    /// Draws what is in a box of its own whose left top is at `at`.
    pub(super) fn within<R>(&mut self, at: [f64; 2], draw: impl FnOnce(&mut Self) -> R) -> R {
        self.marks.push(Mark::In(at.map(|at| at as f32)));
        let drawn = draw(self);
        self.marks.push(Mark::Out);
        drawn
    }

    pub(super) fn triangle(&mut self, points: [[f64; 2]; 3], color: u32) {
        self.marks.push(Mark::Triangle(points.map(|at| at.map(|at| at as f32)), resolve(color)));
    }

    pub(super) fn font(&self, mono: bool, weight: FontWeight, italic: bool) -> FontId {
        let mut font = font(if mono { settings::mono() } else { settings::ui_font() });
        font.weight = weight;
        if italic {
            font.style = FontStyle::Italic;
        }
        self.text.resolve_font(&font)
    }

    /// The look of text in `family`, which is not a font of the settings.
    pub(super) fn serif(&self, family: &'static str, italic: bool, [size, line]: [f64; 2], color: u32) -> Type {
        let mut font = font(family);
        if italic {
            font.style = FontStyle::Italic;
        }
        Type { font: self.text.resolve_font(&font), size, line, color }
    }

    pub(super) fn fill(&mut self, frame: Frame, color: u32) {
        self.marks.push(Mark::Fill(frame, resolve(color)));
    }

    pub(super) fn shade(&mut self, frame: Frame, color: u32, alpha: u8) {
        self.marks.push(Mark::Shade(frame, resolve(color), alpha));
    }

    pub(super) fn rounded(&mut self, frame: Frame, radius: f64, color: u32, edge: Option<u32>) {
        self.marks.push(Mark::Box(frame, radius as f32, resolve(color), edge.map(resolve)));
    }

    pub(super) fn bar(&mut self, bar: TitleBar) {
        self.marks.push(Mark::Bar(bar));
    }

    /// The thumb of a scrollbar at the right of the tile.
    pub(super) fn thumb(&mut self, y: f64, height: f64) {
        self.rounded(Frame { x: self.right() - self.whole(3.) - self.whole(2.), y, w: 2., h: height }, 1., OUTLINE, None);
    }

    /// Draws `text` at `*x` in the middle of a row `height` high from `y` on, and moves `x` past it.
    pub(super) fn say(&mut self, x: &mut f64, [y, height]: [f64; 2], text: impl Into<SharedString>, style: Type) {
        let text = text.into();
        let width = self.width(&text, style);
        self.words(text, style, [*x, y + (self.whole(height) - self.whole(style.line)) / 2.], width + 1., 1);
        *x += self.whole(width + 0.499 * self.point() / f64::from(self.density));
    }

    /// Draws `icon` there, `side` wide.
    pub(super) fn icon(&mut self, x: &mut f64, [y, height]: [f64; 2], icon: Icon, side: f64, color: u32) {
        let side = self.whole(side);
        self.marks.push(Mark::Icon(icon, Frame { x: *x, y: y + (self.whole(height) - side) / 2., w: side, h: side }, color));
        *x += side;
    }

    /// How wide `text` is on one line.
    pub(super) fn width(&self, text: &SharedString, style: Type) -> f64 {
        let font = self.text.get_font_for_id(style.font).unwrap_or_default();
        let run = TextRun { len: text.len(), font, ..TextRun::default() };
        f32::from(self.text.layout_line(text.clone(), px(style.size as f32), &[run], None).width).into()
    }

    /// The type of text in the font of the interface, or in that of code.
    pub(super) fn style(&self, mono: bool, weight: FontWeight, [size, line]: [f64; 2], color: u32) -> Type {
        Type { font: self.font(mono, weight, false), size, line, color }
    }

    /// How many lines `text` takes that are `room` wide.
    pub(super) fn lines(&self, text: &str, style: Type, room: f64) -> usize {
        let font = self.text.get_font_for_id(style.font).unwrap_or_default();
        let run = TextRun { len: text.len(), font, ..TextRun::default() };
        self.text.shape_text(text.to_owned().into(), px(style.size as f32), &[run], Some(px(room as f32)), None)
            .map_or(1, |lines| lines.iter().map(|line| line.wrap_boundaries().len() + 1).sum())
    }

    /// `text` in as many lines as it needs, `room` wide. Returns how high they are.
    pub(super) fn paragraph(&mut self, text: &str, style: Type, at: [f64; 2], room: f64) -> f64 {
        let lines = self.lines(text, style, room);
        self.words(text.to_owned(), style, at, room, lines);
        lines as f64 * style.line
    }

    /// `text` in at most `lines` lines that are `room` wide. One line that is longer ends in an ellipsis.
    pub(super) fn words(&mut self, text: impl Into<SharedString>, style: Type, at: [f64; 2], room: f64, lines: usize) {
        let mut text = text.into();
        if lines == 1 {
            let mut wrapper = self.text.line_wrapper(self.text.get_font_for_id(style.font).unwrap_or_default(), px(style.size as f32));
            text = wrapper.truncate_line(text, px(room as f32), "…", &[], TruncateFrom::End).0;
        }
        let runs = vec![(text.len(), style.font, style.color)];
        self.runs(text, runs, style, at, room, lines, 0.);
    }

    #[expect(clippy::too_many_arguments)]
    pub(super) fn runs(
        &mut self, text: SharedString, runs: Vec<Run>, style: Type, at: [f64; 2], room: f64, lines: usize, lead: f32,
    ) {
        if text.is_empty() || room <= 0. || lines == 0 {
            return;
        }
        let runs = runs.into_iter().map(|(len, font, color)| (len, font, resolve(color))).collect();
        self.marks.push(Mark::Words(Words {
            text, runs, size: style.size as f32, part: 1., line: style.line as f32, at: at.map(|at| at as f32), room: room as f32,
            lines, lead,
        }));
    }

    /// `image` in the middle of `frame`, no larger than its own size times `span`.
    pub(super) fn image(&mut self, image: Arc<RenderImage>, frame: Frame, span: f32) {
        self.marks.push(Mark::Image(image, frame, span, 1.));
    }

    /// The picture of a page in `frame`, `stretch` times as large as that from its left top.
    pub(super) fn page(&mut self, image: Arc<RenderImage>, frame: Frame, stretch: f32) {
        self.marks.push(Mark::Image(image, frame, f32::INFINITY, stretch));
    }

    pub(super) fn screen(&mut self, screen: Screen) {
        self.marks.push(Mark::Screen(screen));
    }

    pub(super) fn line(&mut self, points: Vec<[f32; 2]>, width: f64, color: u32) {
        self.marks.push(Mark::Line(points, width as f32, resolve(color)));
    }
}

#[derive(PartialEq, Eq, Hash)]
struct GlyphKey {
    font: FontId,
    glyph: GlyphId,
    size: u32,
    place: u8,
}

struct Mask {
    left: i32,
    top: i32,
    width: usize,
    data: Vec<u8>,
}

/// Draws pictures on one thread at a time.
#[derive(Default)]
struct Painter {
    glyphs: HashMap<GlyphKey, Option<Mask>>,
    icons: Option<SvgRenderer>,
}

/// How a tile is drawn on the display, so that its picture has every line and every letter on the pixels
/// that the tile itself would have there. A tile starts on a whole pixel, wherever it is.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Spot {
    zoom: f32,
    density: f32,
    /// The size of the tile in pixels.
    size: [usize; 2],
}

impl Spot {
    /// Of the tile of `object` at `zoom`, on a display of `density` pixels to a point.
    pub(super) fn new(object: &BoardObject, zoom: f64, density: f32) -> Self {
        let side = |length: f64| device_pixel((length * zoom) as f32, density).max(1.) as usize;
        Self { zoom: zoom as f32, density, size: [side(object.frame.w), side(object.frame.h)] }
    }

    /// How many times its picture is halved to show at its size, and how many times that size it is
    /// drawn at.
    fn over(self) -> (u8, f32) {
        let halved = (LEAST / (self.zoom * self.density)).log2().ceil().clamp(0., f32::from(LEVELS - 1));
        let longest = self.size[0].max(self.size[1]) as f32;
        (halved as u8, halved.exp2().min(LONGEST / longest))
    }

    /// The sharpest that its picture is, in pixels to a length of 1 at 100%.
    fn scale(self) -> f32 {
        self.zoom * self.density * self.over().1
    }
}

/// A picture as it is drawn: opaque pixels, blue first.
pub(super) struct Paper<'a> {
    glyphs: &'a mut HashMap<GlyphKey, Option<Mask>>,
    fonts: &'a dyn PlatformTextSystem,
    pixels: Vec<u8>,
    width: usize,
    height: usize,
    /// Its size at 100%.
    tile: [f32; 2],
    zoom: f32,
    /// Pixels to a point.
    unit: f32,
    /// The boxes that what is drawn is in: where each starts, in lengths of 100% and in pixels.
    boxes: Vec<[[f32; 2]; 2]>,
}

fn channels(color: u32) -> [u8; 3] {
    let [_, r, g, b] = color.to_be_bytes();
    [b, g, r]
}

fn blend(pixel: &mut [u8], color: [u8; 3], alpha: u32) {
    for (under, over) in pixel.iter_mut().zip(color) {
        let (a, b) = (u32::from(over), u32::from(*under));
        *under = ((a * alpha + b * (255 - alpha) + 127) / 255) as u8;
    }
}

/// How strongly GPUI's shaders draw a glyph's edge in `color`, by what it covers of a pixel.
pub(super) fn strengths(color: u32) -> [u8; 256] {
    let [b, g, r] = channels(color).map(|part| f32::from(part) / 255.);
    let bright = 0.30 * r + 0.59 * g + 0.11 * b;
    let contrast = (4. * (0.75 - bright)).clamp(0., 1.);
    let gamma = get_gamma_correction_ratios(1.8);
    std::array::from_fn(|covered| {
        let a = covered as f32 / 255.;
        let a = a * (contrast + 1.) / (a * contrast + 1.);
        let correction = (gamma[0] * bright + gamma[1]) * a + (gamma[2] * bright + gamma[3]);
        ((a + a * (1. - a) * correction).clamp(0., 1.) * 255.).round() as u8
    })
}

impl Paper<'_> {
    /// The pixel of `at` along `axis`, in lengths of 100% from the tile's left top. A tile's edge is one
    /// point wide at every zoom, and what it holds starts inside of that.
    fn pixel(&self, axis: usize, at: f32) -> f32 {
        // Half a pixel goes to the pixel before, as in GPUI, also where it is a hair more from the sums here.
        const HAIR: f32 = 1. / 4096.;
        let end = self.tile[axis];
        let from_end = end - at;
        if from_end <= 1. {
            return device_pixel(end * self.scale(), 1.) - from_end * self.unit;
        }
        let pixel = match self.boxes.last() {
            Some([from, start]) => start[axis] + (at - from[axis]) * self.scale(),
            None => (at.min(1.) + (at - 1.).max(0.) * self.zoom) * self.unit,
        };
        pixel - HAIR
    }

    /// `length`, of 100%, as GPUI lays it out: in whole pixels.
    fn length(&self, length: f32) -> f32 {
        device_pixel(length * self.scale(), 1.)
    }

    fn corners(&self, frame: Frame) -> [f32; 4] {
        let [x, y, w, h] = [frame.x, frame.y, frame.w, frame.h].map(|side| side as f32);
        [self.pixel(0, x), self.pixel(1, y), self.pixel(0, x + w), self.pixel(1, y + h)]
    }

    /// Fills `left, top, right, bottom`, in lengths of 100%, on whole pixels, and at least one.
    pub(super) fn fill(&mut self, [left, top, right, bottom]: [f32; 4], color: u32, alpha: u8) {
        self.fill_pixels([self.pixel(0, left), self.pixel(1, top), self.pixel(0, right), self.pixel(1, bottom)], color, alpha);
    }

    /// How many pixels a length of 1 at 100% is.
    pub(super) fn scale(&self) -> f32 {
        self.zoom * self.unit
    }

    /// How many pixels wide an edge is, which is one point at every zoom.
    pub(super) fn edge(&self) -> f32 {
        device_pixel(self.unit, 1.).max(1.)
    }

    pub(super) fn height(&self) -> f32 {
        self.height as f32
    }

    /// The whole pixel at `at`, in lengths of 100% from the tile's left top.
    pub(super) fn start(&self, at: [f32; 2]) -> [f32; 2] {
        [self.pixel(0, at[0]).round(), self.pixel(1, at[1]).round()]
    }

    /// Draws the edge of a box on whole pixels.
    pub(super) fn outline(&mut self, [left, top, right, bottom]: [f32; 4], color: u32) {
        let edge = self.edge();
        for side in [
            [left, top, right, top + edge], [left, bottom - edge, right, bottom],
            [left, top + edge, left + edge, bottom - edge], [right - edge, top + edge, right, bottom - edge],
        ] {
            self.fill_pixels(side, color, 255);
        }
    }

    pub(super) fn fill_pixels(&mut self, [left, top, right, bottom]: [f32; 4], color: u32, alpha: u8) {
        let side = |from: f32, to: f32, most: usize| {
            let start = device_pixel(from, 1.).max(0.) as usize;
            let end = (device_pixel(to, 1.) as usize).max(start + usize::from(to > from));
            start.min(most)..end.min(most)
        };
        let (columns, rows) = (side(left, right, self.width), side(top, bottom, self.height));
        let color = channels(color);
        for row in rows {
            let line = &mut self.pixels[(row * self.width + columns.start) * 4..(row * self.width + columns.end) * 4];
            for pixel in line.as_chunks_mut::<4>().0 {
                if alpha == 255 { pixel[..3].copy_from_slice(&color) } else { blend(pixel, color, alpha.into()) }
            }
        }
    }

    /// A box on whole pixels whose corners, `radius` pixels round, are drawn smooth.
    fn rounded(&mut self, sides: [f32; 4], radius: f32, color: u32) {
        let [left, top, right, bottom] = sides.map(|side| device_pixel(side, 1.));
        let radius = radius.min((right - left).min(bottom - top) / 2.);
        if radius < 0.5 {
            return self.fill_pixels(sides, color, 255);
        }
        let arc = radius.ceil();
        self.fill_pixels([left, top + arc, right, bottom - arc], color, 255);
        for row in 0..arc as i32 {
            for column in left as i32..right as i32 {
                let x = column as f32 + 0.5;
                let across = (left + radius - x).max(x - (right - radius)).max(0.);
                let down = (radius - (row as f32 + 0.5)).max(0.);
                let covered = (radius + 0.5 - across.hypot(down)).clamp(0., 1.);
                for y in [top as i32 + row, bottom as i32 - 1 - row] {
                    self.blend_at(column, y, channels(color), (covered * 255.) as u32);
                }
            }
        }
    }

    fn blend_at(&mut self, x: i32, y: i32, color: [u8; 3], alpha: u32) {
        if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
            let at = (y as usize * self.width + x as usize) * 4;
            blend(&mut self.pixels[at..at + 4], color, alpha);
        }
    }

    fn icon(&mut self, icon: Icon, [left, top]: [f32; 2], side: f32, color: u32, svg: &SvgRenderer) {
        // Drawn at twice its size, as GPUI does.
        let Ok(drawn) = svg.render_single_frame(icon.svg().as_bytes(), side / 16.) else { return };
        let pixels = drawn.size(0);
        let Some(source) = drawn.as_bytes(0).and_then(|bytes| {
            ImageBuffer::<Rgba<u8>, &[u8]>::from_raw(pixels.width.0 as u32, pixels.height.0 as u32, bytes)
        }) else { return };
        let color = channels(resolve(color));
        for (x, y, pixel) in imageops::thumbnail(&source, side as u32, side as u32).enumerate_pixels() {
            self.blend_at(left as i32 + x as i32, top as i32 + y as i32, color, pixel.0[3].into());
        }
    }

    /// Lays the title bar out in whole pixels, as GPUI does.
    fn bar(&mut self, bar: &TitleBar, svg: &SvgRenderer) {
        let (edge, scale) = (self.edge(), self.scale());
        let (height, end) = (self.length(TILE_HEADER as f32), self.width as f32 - edge);
        self.fill_pixels([edge, edge + height - edge, end, edge + height], resolve(HAIRLINE), 255);
        // Each line of text is as high as the bar above its rule.
        let part = |style: &Type, natural: f64| {
            (natural / style.size) as f32 * step((style.size / natural) as f32 * self.zoom) / step(self.zoom)
        };
        let parts = [part(&bar.title.1, bar.natural[0]), bar.words.first().map_or(1., |words| part(&words.1, bar.natural[1]))];
        let line = |style: &Type, part: f32| Words {
            text: SharedString::default(), runs: vec![(0, style.font, resolve(style.color))], size: style.size as f32, part,
            line: (TILE_HEADER as f32 * scale - edge) / scale, at: [0.; 2], room: 0., lines: 1, lead: 0.,
        };
        let middle = |side: f32| device_pixel(edge + (height - edge - side) / 2., 1.);
        let right = end - self.length(words_end(bar.cross));
        if bar.cross {
            let side = self.length(CONTROL * 0.7);
            self.icon(icons::CLOSE, [end - self.length(INSET + CONTROL * 0.85), middle(side)], side, MUTED, svg);
        }
        let (side, left) = (self.length(bar.title.1.size as f32 * (14. / 13.)), edge + self.length(LEFT));
        self.icon(bar.mark.0, [left, middle(side)], side, bar.mark.1, svg);
        let start = left + side + self.length(GAP);
        let wide = |paper: &Self, text: &str, style: &Type| (paper.wide(text, style.font, style.size as f32) * scale).ceil();
        let title = wide(self, &bar.title.0, &bar.title.1);
        let words: Vec<f32> = bar.words.iter().map(|(text, style, width)| {
            width.map_or_else(|| wide(self, text, style), |width| self.length(width as f32))
        }).collect();
        let gap = self.length(GAP);
        let (room, need) = (right - start, words.iter().sum::<f32>());
        // As `tile_frame::bar` has it: where the words have no room beside a short title, they are not there.
        let says = need.min(room * SAYS);
        let mut at = right;
        if need > 0. && self.length(TITLE) + gap + says <= room {
            for ((text, style, _), width) in bar.words.iter().zip(words).rev() {
                let width = if says < need { width * says / need } else { width };
                at -= width;
                let mut words = line(style, parts[1]);
                self.cut(&mut words, text, width / scale);
                self.words_at(&words, [at, edge]);
            }
            at -= gap;
        }
        let level = bar.level.as_ref().map(|(text, style)| {
            let mut words = line(style, parts[1]);
            self.cut(&mut words, text, f32::INFINITY);
            words
        });
        let taken = level.as_ref().map_or(0., |words| gap + (words.room * scale).ceil());
        let mut words = line(&bar.title.1, parts[0]);
        self.cut(&mut words, &bar.title.0, title.min(at - start - taken).max(0.) / scale);
        let after = start + (words.room * scale).ceil() + gap;
        self.words_at(&words, [start, edge]);
        if let Some(level) = level {
            self.words_at(&level, [after, edge]);
        }
    }

    /// How wide `text` is on one line, in lengths of 100%.
    fn wide(&self, text: &str, font_id: FontId, size: f32) -> f32 {
        self.fonts.layout_line(text, px(size), &[FontRun { len: text.len(), font_id }]).width.into()
    }

    /// Makes `words` say `text`, with an ellipsis at its end if that is wider than `most`.
    fn cut(&self, words: &mut Words, text: &SharedString, most: f32) {
        let font = words.runs[0].1;
        words.room = self.wide(text, font, words.size);
        words.text = text.clone();
        if words.room > most + 0.01 {
            let layout = self.fonts.layout_line(text, px(words.size), &[FontRun { len: text.len(), font_id: font }]);
            let end = layout.index_for_x(px((most - self.wide("…", font, words.size)).max(0.))).unwrap_or(0);
            words.text = format!("{}…", &text[..end]).into();
            words.room = most;
        }
        words.runs[0].0 = words.text.len();
    }

    /// Draws a glyph whose origin is at the pixel `x` and `y`, at the nearest of the places that GPUI has for it.
    pub(super) fn glyph(&mut self, (font, glyph): (FontId, GlyphId), size: f32, [x, y]: [f32; 2], strengths: &[u8; 256], ink: u32, emoji: bool) {
        let (x, y) = (device_pixel(x * PLACES, 1.) / PLACES, device_pixel(y, 1.) as i32);
        let size = size * step(self.zoom);
        let (fonts, unit) = (self.fonts, self.unit);
        let place = ((x - x.floor()) * PLACES) as u8;
        let key = GlyphKey { font, glyph, size: (size * unit).to_bits(), place };
        let mask = self.glyphs.entry(key).or_insert_with(|| {
            let params = RenderGlyphParams {
                font_id: font, glyph_id: glyph, font_size: px(size), subpixel_variant: point(place, 0), scale_factor: unit,
                is_emoji: emoji, subpixel_rendering: false, dilation: 0,
            };
            let bounds = fonts.glyph_raster_bounds(&params).ok().filter(|bounds| !bounds.is_empty())?;
            let (size, data) = fonts.rasterize_glyph(&params, bounds).ok()?;
            Some(Mask { left: bounds.origin.x.0, top: bounds.origin.y.0, width: size.width.0 as usize, data })
        });
        let Some(mask) = mask else { return };
        let bytes = if emoji { 4 } else { 1 };
        let color = channels(ink);
        for (row, line) in mask.data.chunks_exact(mask.width * bytes).enumerate() {
            let y = y + mask.top + row as i32;
            if y < 0 || y as usize >= self.height {
                continue;
            }
            for (column, covered) in line.chunks_exact(bytes).enumerate() {
                let x = x.floor() as i32 + mask.left + column as i32;
                let alpha = covered[bytes - 1];
                if alpha == 0 || x < 0 || x as usize >= self.width {
                    continue;
                }
                let at = (y as usize * self.width + x as usize) * 4;
                let pixel = &mut self.pixels[at..at + 4];
                if emoji {
                    blend(pixel, [covered[0], covered[1], covered[2]], alpha.into());
                } else {
                    blend(pixel, color, strengths[usize::from(alpha)].into());
                }
            }
        }
    }

    fn words(&mut self, words: &Words) {
        self.words_at(words, [self.pixel(0, words.at[0]), self.pixel(1, words.at[1])]);
    }

    /// Draws `words` with the left top of their first line at the pixels `at`.
    fn words_at(&mut self, words: &Words, [x, y]: [f32; 2]) {
        // No letter is so narrow that more of the text shows.
        let most = (words.room / words.size * 5.) as usize * words.lines + 8;
        let end = words.text.char_indices().nth(most).map_or(words.text.len(), |(at, _)| at);
        let text = words.text[..end].replace(char::is_control, " ");
        let mut fonts: Vec<FontRun> = Vec::with_capacity(words.runs.len());
        let mut left = end;
        for &(len, font_id, _) in &words.runs {
            let len = len.min(left);
            left -= len;
            match fonts.last_mut() {
                Some(last) if last.font_id == font_id => last.len += len,
                _ => fonts.push(FontRun { len, font_id }),
            }
        }
        // A control character of more than one byte is rare, and leaves the text as one run.
        if text.len() != end {
            fonts = vec![FontRun { len: text.len(), font_id: fonts[0].font_id }];
        }
        let layout = self.fonts.layout_line(&text, px(words.size), &fonts);
        let (ascent, descent) = (f32::from(layout.ascent), f32::from(layout.descent));
        let scale = self.scale();
        let baseline = device_pixel(y, 1.) + ((words.line - ascent - descent) / 2. + ascent) * scale;
        let ends: Vec<_> = words.runs.iter().scan(0, |end, run| { *end += run.0; Some(*end) }).collect();
        let mut inks: HashMap<u32, [u8; 256]> = HashMap::new();
        for (row, [from, to]) in rows(&layout, &text, words).into_iter().enumerate() {
            let start = f32::from(layout.x_for_index(from));
            let width = f32::from(layout.x_for_index(to)) - start;
            // A side that text is flush with is on a whole pixel.
            let near = device_pixel(x, 1.);
            let space = if words.lead == 0. { 0. } else { device_pixel(x + words.room * scale, 1.) - near - width * scale };
            let left = near + space * words.lead - start * scale;
            let baseline = baseline + row as f32 * words.line * scale;
            for shaped in &layout.runs {
                for glyph in shaped.glyphs.iter().filter(|glyph| (from..to).contains(&glyph.index)) {
                    let x = f32::from(glyph.position.x);
                    if x - start >= words.room {
                        continue;
                    }
                    let ink = words.runs[ends.partition_point(|end| *end <= glyph.index).min(ends.len() - 1)].2;
                    let strengths = inks.entry(ink).or_insert_with(|| strengths(ink));
                    let at = [left + x * scale, baseline + f32::from(glyph.position.y) * scale];
                    self.glyph((shaped.font_id, glyph.id), words.size * words.part, at, strengths, ink, glyph.is_emoji);
                }
            }
        }
    }

    fn image(&mut self, image: &RenderImage, frame: Frame, span: f32, stretch: f32) {
        let pixels = image.size(0);
        let (w, h) = (pixels.width.0 as u32, pixels.height.0 as u32);
        let Some(source) = image.as_bytes(0).and_then(|bytes| ImageBuffer::<Rgba<u8>, &[u8]>::from_raw(w, h, bytes)) else { return };
        let [left, top] = [(0, frame.x), (1, frame.y)].map(|(axis, at)| device_pixel(self.pixel(axis, at as f32), 1.));
        let room = [frame.w, frame.h].map(|side| self.length(side as f32));
        let ends = [left + room[0], top + room[1]].map(|end| end as i32);
        let [across, down] = room.map(|side| side * stretch);
        let fit = (across / w as f32).min(down / h as f32).min(span * self.scale());
        let (width, height) = (w as f32 * fit, h as f32 * fit);
        let [x, y] = [left + (across - width) / 2., top + (down - height) / 2.];
        let [left, top, right, bottom] = [x, y, x + width, y + height].map(|at| device_pixel(at, 1.));
        // As `image_tiles` has it, an image with just as many pixels as it shows is not scaled.
        let (width, height) = if (width - w as f32).abs() < 1.5 && (height - h as f32).abs() < 1.5 {
            (w, h)
        } else {
            ((right - left).max(1.) as u32, (bottom - top).max(1.) as u32)
        };
        let (left, top) = (left as i32, top as i32);
        let small = if width < w && height < h {
            imageops::thumbnail(&source, width, height)
        } else {
            imageops::resize(&source, width, height, imageops::FilterType::Triangle)
        };
        for (column, row, pixel) in small.enumerate_pixels() {
            let [b, g, r, a] = pixel.0;
            let at = [left + column as i32, top + row as i32];
            if at[0] < ends[0] && at[1] < ends[1] {
                self.blend_at(at[0], at[1], [b, g, r], a.into());
            }
        }
    }

    fn triangle(&mut self, points: [[f32; 2]; 3], color: u32) {
        let points = points.map(|[x, y]| [self.pixel(0, x), self.pixel(1, y)]);
        let side = |axis: usize, end: fn(f32, f32) -> f32| points.iter().map(|at| at[axis]).reduce(end).unwrap_or(0.);
        let turn = |[a, b]: [f32; 2], [c, d]: [f32; 2], [x, y]: [f32; 2]| (c - a) * (y - b) - (d - b) * (x - a);
        let inside = |at| {
            let turns = [0, 1, 2].map(|n| turn(points[n], points[(n + 1) % 3], at));
            turns.iter().all(|turn| *turn >= 0.) || turns.iter().all(|turn| *turn <= 0.)
        };
        for y in side(1, f32::min).floor() as i32..side(1, f32::max).ceil() as i32 {
            for x in side(0, f32::min).floor() as i32..side(0, f32::max).ceil() as i32 {
                let part = |n: i32| (n as f32 + 0.5) / 4.;
                let covered = (0..16).filter(|n| inside([x as f32 + part(n % 4), y as f32 + part(n / 4)])).count();
                self.blend_at(x, y, channels(color), covered as u32 * 255 / 16);
            }
        }
    }

    fn line(&mut self, points: &[[f32; 2]], width: f32, color: u32) {
        let half = width * self.scale() / 2.;
        let color = channels(color);
        for ends in points.windows(2) {
            let [a, b] = [ends[0], ends[1]].map(|[x, y]| [self.pixel(0, x), self.pixel(1, y)]);
            let steps = (b[0] - a[0]).abs().max((b[1] - a[1]).abs()).ceil().max(1.);
            let steep = (b[1] - a[1]).abs() > (b[0] - a[0]).abs();
            for n in 0..=steps as usize {
                let [x, y] = [0, 1].map(|axis| a[axis] + (b[axis] - a[axis]) * n as f32 / steps);
                let (along, across) = if steep { (y, x) } else { (x, y) };
                let (from, to) = (across - half, across + half);
                for side in from.floor() as i32..to.ceil() as i32 {
                    let covered = (to.min(side as f32 + 1.) - from.max(side as f32)).clamp(0., 1.);
                    let (x, y) = if steep { (side, along as i32) } else { (along as i32, side) };
                    self.blend_at(x, y, color, (covered * 255.) as u32);
                }
            }
        }
    }
}

/// The bytes of each line of `words`: up to a space, or into a word that is longer than a line.
fn rows(layout: &LineLayout, text: &str, words: &Words) -> Vec<[usize; 2]> {
    let mut rows = Vec::new();
    let (mut start, mut left) = (0, 0.);
    if words.lines > 1 && f32::from(layout.width) > words.room {
        let mut space = None;
        let mut glyphs = layout.runs.iter().flat_map(|run| &run.glyphs).peekable();
        while let Some(glyph) = glyphs.next() {
            if text.as_bytes()[glyph.index] == b' ' {
                space = Some(glyph.index + 1);
                continue;
            }
            let right = f32::from(glyphs.peek().map_or(layout.width, |next| next.position.x));
            if right - left > words.room && glyph.index > start {
                let next = space.take().filter(|space| *space > start).unwrap_or(glyph.index);
                rows.push([start, next]);
                (start, left) = (next, f32::from(layout.x_for_index(next)));
                if rows.len() == words.lines {
                    return rows;
                }
            }
        }
    }
    rows.push([start, text.len()]);
    rows
}

impl Painter {
    /// The picture of `sketch` for `place`, halved over and over, from the level `top` on.
    fn draw(&mut self, sketch: &Sketch, place: Spot, top: u8, fonts: &dyn PlatformTextSystem) -> RenderImage {
        if self.glyphs.len() > GLYPHS {
            self.glyphs.clear();
        }
        let over = place.over().1;
        let [width, height] = place.size.map(|side| ((side as f32 * over).round() as usize).max(1));
        let mut paper = Paper {
            glyphs: &mut self.glyphs, fonts, pixels: vec![255; width * height * 4], width, height,
            tile: sketch.size.map(|side| side as f32), zoom: place.zoom, unit: place.density * over, boxes: Vec::new(),
        };
        for mark in &sketch.marks {
            match mark {
                Mark::In(at) => {
                    let start = [0, 1].map(|axis| device_pixel(paper.pixel(axis, at[axis]), 1.));
                    paper.boxes.push([*at, start]);
                }
                Mark::Out => {
                    paper.boxes.pop();
                }
                Mark::Triangle(points, color) => paper.triangle(*points, *color),
                Mark::Icon(icon, frame, color) => {
                    let svg = self.icons.get_or_insert_with(|| SvgRenderer::new(Arc::new(())));
                    let at = [paper.pixel(0, frame.x as f32), paper.pixel(1, frame.y as f32)].map(|at| device_pixel(at, 1.));
                    paper.icon(*icon, at, paper.length(frame.w as f32).max(1.), *color, svg);
                }
                Mark::Fill(frame, color) => {
                    let sides = paper.corners(*frame);
                    paper.fill_pixels(sides, *color, 255);
                }
                Mark::Shade(frame, color, alpha) => {
                    let sides = paper.corners(*frame);
                    paper.fill_pixels(sides, *color, *alpha);
                }
                Mark::Box(frame, radius, color, edge) => {
                    let sides = paper.corners(*frame);
                    let radius = radius * paper.scale();
                    let edge = edge.map_or(0., |edge| {
                        paper.rounded(sides, radius, edge);
                        paper.edge()
                    });
                    let [left, top, right, bottom] = sides.map(|side| device_pixel(side, 1.));
                    if edge == 0. || right - left > 2. * edge && bottom - top > 2. * edge {
                        paper.rounded([left + edge, top + edge, right - edge, bottom - edge], (radius - edge).max(0.), *color);
                    }
                }
                Mark::Bar(bar) => {
                    let svg = self.icons.get_or_insert_with(|| SvgRenderer::new(Arc::new(())));
                    paper.bar(bar, svg);
                }
                Mark::Words(words) => paper.words(words),
                Mark::Image(image, frame, span, stretch) => paper.image(image, *frame, *span, *stretch),
                Mark::Screen(screen) => screen.draw(&mut paper),
                Mark::Line(points, width, color) => paper.line(points, *width, *color),
            }
        }
        let mut level = (paper.pixels, width, height);
        let mut levels = Vec::new();
        for n in 0..LEVELS {
            let next = (n + 1 < LEVELS).then(|| halved(&level.0, level.1, level.2));
            if n >= top {
                let (pixels, width, height) = level;
                let pixels = RgbaImage::from_raw(width as u32, height as u32, pixels).expect("a picture has its pixels");
                levels.push(Still::new(pixels));
            }
            let Some(next) = next else { break };
            level = next;
        }
        RenderImage::new(levels)
    }
}

/// `pixels` at half the size.
fn halved(pixels: &[u8], width: usize, height: usize) -> (Vec<u8>, usize, usize) {
    let (w, h) = (width.div_ceil(2), height.div_ceil(2));
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let rows = [2 * y, (2 * y + 1).min(height - 1)];
        for x in 0..w {
            let columns = [2 * x, (2 * x + 1).min(width - 1)];
            for channel in 0..4 {
                let sum: u32 = rows.into_iter()
                    .flat_map(|row| columns.map(|column| u32::from(pixels[(row * width + column) * 4 + channel])))
                    .sum();
                out.push(((sum + 2) / 4) as u8);
            }
        }
    }
    (out, w, h)
}

/// What a picture was drawn from, besides what its tile shows.
#[derive(Clone, Copy, PartialEq)]
struct Key {
    rev: u64,
    size: [f64; 2],
    look: u64,
    /// Of its title bar.
    bar: u64,
}

struct Made {
    image: Arc<RenderImage>,
    key: Key,
    place: Spot,
    /// Which of the tile's own versions it shows.
    version: u64,
    /// How often the first of the image's levels has been halved.
    top: u8,
    bytes: usize,
    at: Instant,
    /// The levels that the GPU has.
    loaded: u8,
}

#[derive(Default)]
struct Entry {
    made: Option<Made>,
    /// The tile has shown itself since, so its scroll can be another.
    old: bool,
    /// The tile shows itself until its picture is what it shows.
    itself: bool,
    drawing: bool,
    /// The tile's contents were not there yet.
    waits: bool,
    seen: u64,
    page: Option<Visit>,
}

/// A page that is open for the picture of its tile.
#[derive(Clone, Copy)]
struct Visit {
    rev: u64,
    since: Instant,
    /// It has shown something since then.
    shows: bool,
}

/// How long a page has for its picture: to draw on, once it has loaded, and to load.
const PAGE: Duration = Duration::from_secs(4);
const START: Duration = Duration::from_secs(60);
/// How often a picture is drawn again whose tile keeps changing.
const AGAIN: Duration = Duration::from_millis(400);

/// A picture to draw.
pub(super) struct Order {
    id: String,
    key: Key,
    place: Spot,
    version: u64,
    top: u8,
    sketch: Sketch,
}

pub(super) struct Done {
    painter: Painter,
    pictures: Vec<(Order, RenderImage)>,
}

/// A picture, and which of its sizes to draw.
#[derive(Clone)]
pub(super) struct Shot {
    pub(super) image: Arc<RenderImage>,
    pub(super) level: usize,
}

/// What a tile shows from far away.
pub(super) struct Shown {
    pub(super) picture: Option<Shot>,
    /// It shows itself in place of a picture.
    pub(super) itself: bool,
    /// It has no picture of what it shows now, as sharp as it can be.
    pub(super) stale: bool,
}

#[derive(Default)]
pub(super) struct Miniatures {
    entries: HashMap<String, Entry>,
    scope: Option<(u64, u64)>,
    frame: u64,
    bytes: usize,
    /// None while it draws.
    painter: Option<Painter>,
    started: bool,
    orders: Vec<Order>,
    /// How many tiles wait in this frame: those with pages, which take long, and others.
    waiting: [usize; 2],
    /// How many more tiles may show themselves in this frame.
    themselves: usize,
    /// How long this frame has read tiles for their pictures.
    pub(super) sketching: Duration,
    /// The zoom of the board, and since when.
    zoom: f64,
    since: Option<Instant>,
    /// What a frame may still hand to the GPU.
    upload: usize,
    /// The next frame has more to hand over.
    pub(super) unloaded: bool,
    /// When there is something to do that nothing else asks a frame for.
    wake: Option<Instant>,
    timer: Option<(Instant, Task<()>)>,
}

/// How many pictures are drawn before the window shows them.
const BATCH: usize = 16;
/// How long a frame reads tiles for their pictures.
const SKETCHES: Duration = Duration::from_micros(1500);
/// How many tiles ask for their contents at a time.
const WAITING: usize = 16;
/// What a frame hands to the GPU, but for one picture that is larger.
const UPLOAD: usize = 6 * 1024 * 1024;

impl Miniatures {
    /// Forgets the pictures of another board and of tiles that are gone. `keep` is whether the board
    /// has a tile.
    pub(super) fn begin(
        &mut self, scope: (u64, u64), zoom: f64, keep: impl Fn(&str) -> bool, mut gone: impl FnMut(Arc<RenderImage>),
    ) {
        if self.scope != Some(scope) {
            self.scope = Some(scope);
            self.orders.clear();
            for made in self.entries.drain().filter_map(|(_, entry)| entry.made) {
                gone(made.image);
            }
            self.bytes = 0;
        } else if self.entries.len() > 64 && self.frame.is_multiple_of(256) {
            let bytes = &mut self.bytes;
            self.entries.retain(|id, entry| {
                let kept = keep(id);
                if !kept && let Some(made) = entry.made.take() {
                    *bytes -= made.bytes;
                    gone(made.image);
                }
                kept
            });
        }
        self.frame += 1;
        self.upload = UPLOAD;
        self.unloaded = false;
        self.wake = None;
        self.waiting = [0; 2];
        self.themselves = THEMSELVES;
        self.sketching = Duration::ZERO;
        if self.zoom != zoom {
            // The zoom that the board opens at is one that it rests at.
            self.since = (self.zoom != 0.).then(Instant::now);
            self.zoom = zoom;
        }
    }

    fn wake_at(&mut self, at: Instant) {
        self.wake = Some(self.wake.map_or(at, |earliest| earliest.min(at)));
    }

    /// Asks for the frame that something waits for.
    pub(super) fn sleep(&mut self, cx: &Context<Viewer>) {
        if self.wake == self.timer.as_ref().map(|(at, _)| *at) {
            return;
        }
        self.timer = self.wake.map(|at| {
            let timer = cx.background_executor().timer(at.saturating_duration_since(Instant::now()));
            (at, cx.spawn(async move |viewer, cx| {
                timer.await;
                let _ = viewer.update(cx, |viewer, cx| {
                    viewer.miniatures.timer = None;
                    viewer.redraw(cx);
                });
            }))
        });
    }

    /// Whether the page of the browser tile `object` has to stay open for its picture. `shows` is
    /// whether it has loaded and has one.
    pub(super) fn visits(&mut self, object: &BoardObject, shows: bool) -> bool {
        let now = Instant::now();
        let entry = self.entries.entry(object.id.clone()).or_default();
        let visit = entry.page.filter(|visit| visit.rev == object.rev && (visit.shows || !shows))
            .unwrap_or(Visit { rev: object.rev, since: now, shows });
        entry.page = Some(visit);
        let end = visit.since + if visit.shows { PAGE } else { START };
        if now < end {
            self.wake_at(end);
        }
        now < end
    }

    fn key(object: &BoardObject, bar: u64) -> Key {
        Key { rev: object.rev, size: [object.frame.w, object.frame.h], look: palette::look(), bar }
    }

    /// The tile of `object` shows itself in this frame, whatever its picture has. Whether it has none.
    pub(super) fn shows_itself(&mut self, object: &BoardObject) -> bool {
        match self.entries.get_mut(&object.id) {
            Some(entry) => {
                (entry.old, entry.itself) = (true, true);
                entry.seen = self.frame;
                entry.page = None;
                entry.made.is_none() && !entry.drawing
            }
            None => true,
        }
    }

    /// What there is of the tile of `object` at `place`. `version` is that of what the tile shows now, if
    /// that changes without the tile, and `bar` that of its title bar.
    pub(super) fn show(&mut self, object: &BoardObject, place: Spot, version: Option<u64>, bar: u64) -> Shown {
        let rested = self.since.is_none_or(|since| {
            let rest = since + REST;
            Instant::now() >= rest || { self.wake_at(rest); false }
        });
        let entry = self.entries.entry(object.id.clone()).or_default();
        entry.seen = self.frame;
        let current = entry.made.as_ref().is_some_and(|made| {
            made.key == Self::key(object, bar) && version.map_or(!entry.old, |version| version == made.version)
        });
        let itself = !current && (entry.itself || entry.made.is_none()) && self.themselves > 0;
        self.themselves -= usize::from(itself);
        let (drawing, old) = (entry.drawing, entry.old);
        let Some(made) = &mut entry.made else {
            return Shown { picture: None, itself, stale: !drawing };
        };
        let exact = made.place.zoom == place.zoom && made.place.density == place.density;
        let halved = if exact { made.place.over().0 } else {
            let more = made.place.scale() / (place.zoom * place.density);
            more.log2().floor().clamp(0., f32::from(LEVELS - 1)) as u8
        };
        let level = halved.max(made.top);
        let index = level - made.top;
        let cost = |level: u8| made.image.as_bytes(usize::from(level)).map_or(0, <[u8]>::len);
        let shown = if made.loaded & 1 << index != 0 {
            Some(index)
        } else if self.upload == UPLOAD || cost(index) <= self.upload {
            self.upload = self.upload.saturating_sub(cost(index));
            made.loaded |= 1 << index;
            Some(index)
        } else {
            self.unloaded = true;
            (0..LEVELS).find(|level| made.loaded & 1 << level != 0)
        };
        let picture = shown.map(|shown| Shot { image: made.image.clone(), level: shown.into() });
        let mut stale = !exact && rested || made.key != Self::key(object, bar) || old && version.is_none();
        if !stale && version.is_some_and(|version| version != made.version) {
            let again = made.at + AGAIN;
            stale = Instant::now() >= again;
            if !stale {
                self.wake_at(again);
            }
        }
        Shown { picture, itself, stale: stale && !drawing }
    }

    /// Whether the tile of `object` has no picture of what it is now.
    pub(super) fn lacks(&self, object: &BoardObject) -> bool {
        self.entries.get(&object.id).is_none_or(|entry| {
            !entry.drawing && entry.made.as_ref().is_none_or(|made| made.key != Self::key(object, made.key.bar))
        })
    }

    /// What there is of the tile as it is now, but for what it holds, which can have changed.
    pub(super) fn stand_in(&mut self, object: &BoardObject) -> Option<Shot> {
        let made = self.entries.get_mut(&object.id)?.made.as_mut().filter(|made| made.key.rev == object.rev)?;
        if object.kind == Kind::Browser && made.version == 0 {
            // Its page had not come yet.
            return None;
        }
        made.loaded |= 1;
        Some(Shot { image: made.image.clone(), level: 0 })
    }

    /// Whether the picture of `object` can be asked for in this frame. One that waits for its
    /// contents asks again in each, or they are given up.
    pub(super) fn turn(&self, object: &BoardObject) -> bool {
        FONTS.get().is_some() && self.sketching < SKETCHES && self.waiting[usize::from(rendered(&object.kind))] < WAITING
            && (self.entries.get(&object.id).is_some_and(|entry| entry.waits) || self.room())
    }

    fn room(&self) -> bool {
        (self.painter.is_some() || !self.started) && self.orders.len() < BATCH
    }

    /// The tile of `object` has yet to get its contents.
    pub(super) fn wait(&mut self, object: &BoardObject) {
        self.waiting[usize::from(rendered(&object.kind))] += 1;
        self.entries.entry(object.id.clone()).or_default().waits = true;
    }

    /// Asks for the picture of `object` at `place` as `sketch` has it.
    pub(super) fn order(&mut self, object: &BoardObject, place: Spot, version: u64, bar: u64, sketch: Sketch) {
        if !self.room() {
            return;
        }
        let entry = self.entries.entry(object.id.clone()).or_default();
        (entry.old, entry.drawing, entry.waits) = (false, true, false);
        let (halved, over) = place.over();
        let bytes = place.size.iter().map(|side| *side as f32 * over).product::<f32>() * 5.4;
        let top = if self.bytes + bytes as usize <= CACHE_BYTES { 0 } else { halved };
        self.orders.push(Order { id: object.id.clone(), key: Self::key(object, bar), place, version, top, sketch });
    }

    /// The work for a background thread, if there is any and none runs.
    pub(super) fn work(&mut self) -> Option<impl FnOnce() -> Done + Send + use<>> {
        if self.orders.is_empty() {
            return None;
        }
        let fonts = Arc::clone(FONTS.get()?);
        let mut painter = if self.started { self.painter.take()? } else { Painter::default() };
        self.started = true;
        let orders = std::mem::take(&mut self.orders);
        Some(move || {
            let pictures = orders.into_iter().map(|order| {
                let picture = painter.draw(&order.sketch, order.place, order.top, &*fonts);
                (order, picture)
            }).collect();
            Done { painter, pictures }
        })
    }

    pub(super) fn finish(&mut self, done: Done, mut gone: impl FnMut(Arc<RenderImage>)) {
        self.painter = Some(done.painter);
        let now = Instant::now();
        for (Order { id, key, place, version, top, .. }, image) in done.pictures {
            // Of a board that was left, or a tile that is gone.
            let Some(entry) = self.entries.get_mut(&id).filter(|entry| entry.drawing) else { continue };
            (entry.drawing, entry.itself) = (false, false);
            let bytes = (0..image.frame_count()).filter_map(|level| image.as_bytes(level)).map(<[u8]>::len).sum();
            self.bytes += bytes;
            let made = Made { image: Arc::new(image), key, place, version, top, bytes, at: now, loaded: 0 };
            if let Some(old) = entry.made.replace(made) {
                self.bytes -= old.bytes;
                gone(old.image);
            }
        }
        while self.bytes > CACHE_BYTES {
            let oldest = self.entries.iter()
                .filter(|(_, entry)| entry.made.is_some() && entry.seen < self.frame)
                .min_by_key(|(_, entry)| entry.seen)
                .map(|(id, _)| id.clone());
            let Some(made) = oldest.and_then(|id| self.entries.remove(&id)?.made) else { break };
            self.bytes -= made.bytes;
            gone(made.image);
        }
    }

    /// Whether every picture that was asked for is there.
    pub(super) fn idle(&self) -> bool {
        self.orders.is_empty() && (self.painter.is_some() || !self.started)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tile(rev: u64) -> BoardObject {
        serde_json::from_str(&json!({
            "id": "obj_note", "type": "note", "rev": rev, "z": 0,
            "frame": {"x": 0, "y": 0, "w": 400, "h": 300}, "props": {"markdown": "One"}
        }).to_string()).unwrap()
    }

    /// Whether the next frame has a picture of `tile`, and whether it needs another.
    fn see(pictures: &mut Miniatures, tile: &BoardObject) -> [bool; 2] {
        pictures.begin((1, 1), 0.25, |_| true, |_| {});
        let shown = pictures.show(tile, Spot::new(tile, 0.25, 1.), None, 0);
        [shown.picture.is_some(), shown.stale]
    }

    #[test]
    fn a_tile_keeps_its_picture_until_there_is_a_newer_one_and_each_is_drawn_once() {
        let mut pictures = Miniatures::default();
        let (first, second) = (tile(1), tile(2));
        assert_eq!(see(&mut pictures, &first), [false, true]);
        for tile in [first, second] {
            pictures.order(&tile, Spot::new(&tile, 0.25, 1.), 0, 0, Sketch { size: [400., 300.], marks: Vec::new() });
            let had = tile.rev == 2;
            assert_eq!(see(&mut pictures, &tile), [had, false], "what is on its way is not asked for again");
            let made = pictures.orders.drain(..).map(|order| {
                (order, RenderImage::new([Still::new(RgbaImage::new(8, 8))]))
            }).collect();
            let mut gone = 0;
            pictures.finish(Done { painter: Painter::default(), pictures: made }, |_| gone += 1);
            assert_eq!((see(&mut pictures, &tile), gone), ([true, false], usize::from(had)));
        }
        // A tile that showed itself may have scrolled since.
        assert!(!pictures.shows_itself(&tile(2)));
        assert_eq!(see(&mut pictures, &tile(2)), [true, true]);
    }
}
