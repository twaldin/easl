//! Pictures of tiles, for a board zoomed out too far to read them. Each is drawn once, off the main
//! thread, when what its tile shows has changed, with the glyphs and at the places that the tile has
//! at [`BODY_ZOOM`]. Every frame after that only paints it, scaled.

use super::{BODY_ZOOM, TILE_HEADER, Viewer, image_tiles::rendered, terminal_view::Screen, zoom_text::step};
use crate::{palette::{self, RAISED, TILE, resolve}, settings};
use easl_desktop::{BoardObject, Frame};
use gpui::{
    Context, FontId, FontRun, FontStyle, FontWeight, GlyphId, LineLayout, PlatformTextSystem, RenderGlyphParams, RenderImage,
    SharedString, Task, TextRun, WindowTextSystem, font, get_gamma_correction_ratios, point, px,
};
use image::{Frame as Still, ImageBuffer, Rgba, RgbaImage, imageops};
use std::{collections::HashMap, sync::{Arc, OnceLock}, time::{Duration, Instant}};

/// The most that the pictures of a board take before they are only as sharp as it shows them.
const CACHE_BYTES: usize = 96 * 1024 * 1024;
/// How many times a picture is halved: enough for a board at 5%.
const LEVELS: u8 = 4;
/// The longest side of a picture, in pixels.
const LONGEST: f32 = 2048.;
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
    /// A box with an edge of one pixel.
    Box(Frame, u32, u32),
    Words(Words),
    /// A picture in the middle of a box, whose pixels are at most so many points wide.
    Image(Arc<RenderImage>, Frame, f32),
    Screen(Screen),
    Line(Vec<[f32; 2]>, f32, u32),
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
    marks: Vec<Mark>,
    size: [f64; 2],
}

impl<'a> Pen<'a> {
    pub(super) fn new(object: &BoardObject, text: &'a WindowTextSystem) -> Self {
        let mut pen = Self { text, marks: Vec::new(), size: [object.frame.w, object.frame.h] };
        pen.fill(Frame { x: 0., y: 0., ..object.frame }, TILE);
        pen.fill(Frame { x: 0., y: 0., w: object.frame.w, h: 1. + TILE_HEADER }, RAISED);
        pen
    }

    pub(super) fn done(self) -> Sketch {
        Sketch { size: self.size, marks: self.marks }
    }

    pub(super) fn font(&self, mono: bool, weight: FontWeight, italic: bool) -> FontId {
        let mut font = font(if mono { settings::mono() } else { settings::ui_font() });
        font.weight = weight;
        if italic {
            font.style = FontStyle::Italic;
        }
        self.text.resolve_font(&font)
    }

    pub(super) fn fill(&mut self, frame: Frame, color: u32) {
        self.marks.push(Mark::Fill(frame, resolve(color)));
    }

    pub(super) fn boxed(&mut self, frame: Frame, color: u32, edge: u32) {
        self.marks.push(Mark::Box(frame, resolve(color), resolve(edge)));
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

    /// `text` in at most `lines` lines that are `room` wide.
    pub(super) fn words(&mut self, text: impl Into<SharedString>, style: Type, at: [f64; 2], room: f64, lines: usize) {
        let text = text.into();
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
            text, runs, size: style.size as f32, line: style.line as f32, at: at.map(|at| at as f32), room: room as f32,
            lines, lead,
        }));
    }

    pub(super) fn image(&mut self, image: Arc<RenderImage>, frame: Frame, span: f32) {
        self.marks.push(Mark::Image(image, frame, span));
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
}

/// A picture as it is drawn: opaque pixels, blue first.
pub(super) struct Paper<'a> {
    glyphs: &'a mut HashMap<GlyphKey, Option<Mask>>,
    fonts: &'a dyn PlatformTextSystem,
    pixels: Vec<u8>,
    width: usize,
    height: usize,
    /// Pixels to a length of 1 at 100%, and to one of the window.
    scale: f32,
    density: f32,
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
    /// Fills `left, top, right, bottom`, in lengths of 100%, on whole pixels, and at least one.
    pub(super) fn fill(&mut self, [left, top, right, bottom]: [f32; 4], color: u32, alpha: u8) {
        let side = |from: f32, to: f32, most: usize| {
            let start = (from * self.scale).round().max(0.) as usize;
            let end = ((to * self.scale).round() as usize).max(start + usize::from(to > from));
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

    /// Draws a glyph whose origin is at `at`, in lengths of 100%, and which is `size` there.
    pub(super) fn glyph(&mut self, (font, glyph): (FontId, GlyphId), size: f32, at: [f32; 2], strengths: &[u8; 256], ink: u32, emoji: bool) {
        let x = at[0] * self.scale;
        let y = (at[1] * self.scale).round() as i32;
        if x < -64. || x >= self.width as f32 || y < 0 {
            return;
        }
        let place = ((x - x.floor()) * PLACES) as u8;
        let size = size * step(self.scale / self.density);
        let key = GlyphKey { font, glyph, size: size.to_bits(), place };
        let (fonts, density) = (self.fonts, self.density);
        let mask = self.glyphs.entry(key).or_insert_with(|| {
            let params = RenderGlyphParams {
                font_id: font, glyph_id: glyph, font_size: px(size), subpixel_variant: point(place, 0), scale_factor: density,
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
        let baseline = words.at[1] + (words.line - ascent - descent) / 2. + ascent;
        let ends: Vec<_> = words.runs.iter().scan(0, |end, run| { *end += run.0; Some(*end) }).collect();
        let mut inks: HashMap<u32, [u8; 256]> = HashMap::new();
        for (row, [from, to]) in rows(&layout, &text, words).into_iter().enumerate() {
            let start = f32::from(layout.x_for_index(from));
            let width = f32::from(layout.x_for_index(to)) - start;
            let left = words.at[0] + (words.room - width).max(0.) * words.lead - start;
            let baseline = baseline + row as f32 * words.line;
            for shaped in &layout.runs {
                for glyph in shaped.glyphs.iter().filter(|glyph| (from..to).contains(&glyph.index)) {
                    let x = f32::from(glyph.position.x);
                    if x - start >= words.room {
                        continue;
                    }
                    let ink = words.runs[ends.partition_point(|end| *end <= glyph.index).min(ends.len() - 1)].2;
                    let strengths = inks.entry(ink).or_insert_with(|| strengths(ink));
                    let at = [left + x, baseline + f32::from(glyph.position.y)];
                    self.glyph((shaped.font_id, glyph.id), words.size, at, strengths, ink, glyph.is_emoji);
                }
            }
        }
    }

    fn image(&mut self, image: &RenderImage, frame: Frame, span: f32) {
        let pixels = image.size(0);
        let (w, h) = (pixels.width.0 as u32, pixels.height.0 as u32);
        let Some(source) = image.as_bytes(0).and_then(|bytes| ImageBuffer::<Rgba<u8>, &[u8]>::from_raw(w, h, bytes)) else { return };
        let [x, y, room_w, room_h] = [frame.x, frame.y, frame.w, frame.h].map(|side| side as f32);
        let fit = (room_w / w as f32).min(room_h / h as f32).min(span);
        let [width, height] = [w as f32 * fit * self.scale, h as f32 * fit * self.scale].map(|side| side.round().max(1.));
        let left = ((x + room_w / 2.) * self.scale - width / 2.).round() as i64;
        let top = ((y + room_h / 2.) * self.scale - height / 2.).round() as i64;
        let (width, height) = (width as u32, height as u32);
        let small = if width < w && height < h {
            imageops::thumbnail(&source, width, height)
        } else {
            imageops::resize(&source, width, height, imageops::FilterType::Triangle)
        };
        for (column, row, pixel) in small.enumerate_pixels() {
            let (x, y) = (left + i64::from(column), top + i64::from(row));
            if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
                let at = (y as usize * self.width + x as usize) * 4;
                let [b, g, r, a] = pixel.0;
                blend(&mut self.pixels[at..at + 4], [b, g, r], a.into());
            }
        }
    }

    fn line(&mut self, points: &[[f32; 2]], width: f32, color: u32) {
        let half = (width * self.scale / 2.).max(0.5);
        let color = channels(color);
        for ends in points.windows(2) {
            let [a, b] = [ends[0], ends[1]].map(|end| end.map(|at| at * self.scale));
            let steps = (b[0] - a[0]).abs().max((b[1] - a[1]).abs()).ceil().max(1.);
            let steep = (b[1] - a[1]).abs() > (b[0] - a[0]).abs();
            for n in 0..=steps as usize {
                let [x, y] = [0, 1].map(|axis| a[axis] + (b[axis] - a[axis]) * n as f32 / steps);
                let (along, across) = if steep { (y, x) } else { (x, y) };
                let (from, to) = (across - half, across + half);
                for side in from.floor() as i32..to.ceil() as i32 {
                    let covered = (to.min(side as f32 + 1.) - from.max(side as f32)).clamp(0., 1.);
                    let (x, y) = if steep { (side, along as i32) } else { (along as i32, side) };
                    if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
                        let at = (y as usize * self.width + x as usize) * 4;
                        blend(&mut self.pixels[at..at + 4], color, (covered * 255.) as u32);
                    }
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
    /// The picture of `sketch`, halved over and over, from the level `top` on.
    fn draw(&mut self, sketch: &Sketch, scale: f32, density: f32, top: u8, fonts: &dyn PlatformTextSystem) -> RenderImage {
        if self.glyphs.len() > GLYPHS {
            self.glyphs.clear();
        }
        let [width, height] = sketch.size.map(|side| (side as f32 * scale).round().max(1.) as usize);
        let mut paper = Paper {
            glyphs: &mut self.glyphs, fonts, pixels: vec![255; width * height * 4], width, height, scale, density,
        };
        for mark in &sketch.marks {
            match mark {
                Mark::Fill(frame, color) => {
                    let [x, y, w, h] = [frame.x, frame.y, frame.w, frame.h].map(|side| side as f32);
                    paper.fill([x, y, x + w, y + h], *color, 255);
                }
                Mark::Box(frame, color, edge) => {
                    let [x, y, w, h] = [frame.x, frame.y, frame.w, frame.h].map(|side| side as f32);
                    let pixel = 1. / scale;
                    paper.fill([x, y, x + w, y + h], *edge, 255);
                    if w > 2. * pixel && h > 2. * pixel {
                        paper.fill([x + pixel, y + pixel, x + w - pixel, y + h - pixel], *color, 255);
                    }
                }
                Mark::Words(words) => paper.words(words),
                Mark::Image(image, frame, span) => paper.image(image, *frame, *span),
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
    density: f32,
}

struct Made {
    image: Arc<RenderImage>,
    key: Key,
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
    /// The tile has shown itself since, so its scroll or its page can be another.
    old: bool,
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

/// How long a page has for its picture: to load on, once it shows something, and to start.
const PAGE: Duration = Duration::from_secs(4);
const START: Duration = Duration::from_secs(60);
/// How often a picture is drawn again whose tile keeps changing.
const AGAIN: Duration = Duration::from_millis(400);

/// A picture to draw.
pub(super) struct Order {
    id: String,
    key: Key,
    version: u64,
    top: u8,
    sketch: Sketch,
}

pub(super) struct Done {
    painter: Painter,
    pictures: Vec<(String, Key, u64, u8, RenderImage)>,
}

/// What a tile shows from far away.
pub(super) struct Shown {
    pub(super) picture: Option<(Arc<RenderImage>, usize)>,
    /// It has no picture of what it shows now.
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
/// How many tiles ask for their contents at a time.
const WAITING: usize = 16;
/// What a frame hands to the GPU, but for one picture that is larger.
const UPLOAD: usize = 6 * 1024 * 1024;

impl Miniatures {
    /// Forgets the pictures of another board and of tiles that are gone. `keep` is whether the board
    /// has a tile.
    pub(super) fn begin(&mut self, scope: (u64, u64), keep: impl Fn(&str) -> bool, mut gone: impl FnMut(Arc<RenderImage>)) {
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
                    cx.notify();
                });
            }))
        });
    }

    /// Whether the page of the browser tile `object` has to stay open for its picture. `shows` is
    /// whether it has one.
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

    fn key(object: &BoardObject, density: f32) -> Key {
        Key { rev: object.rev, size: [object.frame.w, object.frame.h], look: palette::look(), density }
    }

    /// How sharp the largest level of a tile's picture is, in pixels to a length of 1 at 100%.
    fn base(object: &BoardObject, density: f32) -> f32 {
        (BODY_ZOOM as f32 * density).min(LONGEST / object.frame.w.max(object.frame.h) as f32)
    }

    /// The tile of `object` shows itself in this frame, whatever its picture has.
    pub(super) fn shows_itself(&mut self, object: &BoardObject) -> bool {
        match self.entries.get_mut(&object.id) {
            Some(entry) => {
                entry.old = true;
                entry.seen = self.frame;
                entry.page = None;
                entry.made.is_none() && !entry.drawing
            }
            None => true,
        }
    }

    /// What there is of the tile of `object`, to be drawn at `zoom` on a display of `density`.
    /// `version` is that of what the tile shows now, if that changes without the tile.
    pub(super) fn show(&mut self, object: &BoardObject, zoom: f64, density: f32, version: Option<u64>) -> Shown {
        let entry = self.entries.entry(object.id.clone()).or_default();
        entry.seen = self.frame;
        let Some(made) = &mut entry.made else {
            return Shown { picture: None, stale: !entry.drawing };
        };
        let base = Self::base(object, density);
        let level = ((base / (zoom as f32 * density)).log2().floor().clamp(0., f32::from(LEVELS - 1)) as u8).max(made.top);
        let index = level - made.top;
        let cost = |level: u8| made.image.as_bytes(usize::from(level)).map_or(0, <[u8]>::len);
        let index = if made.loaded & 1 << index != 0 {
            Some(index)
        } else if self.upload == UPLOAD || cost(index) <= self.upload {
            self.upload = self.upload.saturating_sub(cost(index));
            made.loaded |= 1 << index;
            Some(index)
        } else {
            self.unloaded = true;
            (0..LEVELS).find(|level| made.loaded & 1 << level != 0)
        };
        let blurred = made.top > 0 && level == made.top && zoom as f32 * density > 1.05 * base / f32::from(1_u16 << made.top);
        let picture = index.map(|index| (made.image.clone(), index.into()));
        let mut stale = entry.old || blurred || made.key != Self::key(object, density);
        if !stale && version.is_some_and(|version| version != made.version) {
            let again = made.at + AGAIN;
            stale = Instant::now() >= again;
            if !stale {
                self.wake_at(again);
            }
        }
        Shown { picture, stale: stale && !self.entries[&object.id].drawing }
    }

    /// Whether the tile of `object` has no picture of what it is now.
    pub(super) fn lacks(&self, object: &BoardObject, density: f32) -> bool {
        self.entries.get(&object.id).is_none_or(|entry| {
            !entry.drawing && entry.made.as_ref().is_none_or(|made| made.key != Self::key(object, density))
        })
    }

    /// What there is of the tile, of whatever it showed last.
    pub(super) fn stand_in(&mut self, id: &str) -> Option<(Arc<RenderImage>, usize)> {
        let made = self.entries.get_mut(id)?.made.as_mut()?;
        made.loaded |= 1;
        Some((made.image.clone(), 0))
    }

    /// Whether the picture of `object` can be asked for in this frame. One that waits for its
    /// contents asks again in each, or they are given up.
    pub(super) fn turn(&self, object: &BoardObject) -> bool {
        FONTS.get().is_some() && self.waiting[usize::from(rendered(&object.kind))] < WAITING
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

    /// Asks for the picture of `object` as `sketch` has it.
    pub(super) fn order(&mut self, object: &BoardObject, zoom: f64, density: f32, version: u64, sketch: Sketch) {
        if !self.room() {
            return;
        }
        let entry = self.entries.entry(object.id.clone()).or_default();
        (entry.old, entry.drawing, entry.waits) = (false, true, false);
        let base = Self::base(object, density);
        let bytes = (sketch.size[0] * sketch.size[1]) as f32 * base * base * 5.4;
        let top = if self.bytes + bytes as usize <= CACHE_BYTES { 0 } else {
            (base / (zoom as f32 * density)).log2().floor().clamp(0., f32::from(LEVELS - 1)) as u8
        };
        self.orders.push(Order { id: object.id.clone(), key: Self::key(object, density), version, top, sketch });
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
            let pictures = orders.into_iter().map(|Order { id, key, version, top, sketch }| {
                let density = key.density;
                let longest = sketch.size[0].max(sketch.size[1]) as f32;
                let scale = (BODY_ZOOM as f32 * density).min(LONGEST / longest);
                let picture = painter.draw(&sketch, scale, density, top, &*fonts);
                (id, key, version, top, picture)
            }).collect();
            Done { painter, pictures }
        })
    }

    pub(super) fn finish(&mut self, done: Done, mut gone: impl FnMut(Arc<RenderImage>)) {
        self.painter = Some(done.painter);
        let now = Instant::now();
        for (id, key, version, top, image) in done.pictures {
            // Of a board that was left, or a tile that is gone.
            let Some(entry) = self.entries.get_mut(&id).filter(|entry| entry.drawing) else { continue };
            entry.drawing = false;
            let bytes = (0..image.frame_count()).filter_map(|level| image.as_bytes(level)).map(<[u8]>::len).sum();
            self.bytes += bytes;
            let made = Made { image: Arc::new(image), key, version, top, bytes, at: now, loaded: 0 };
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
        pictures.begin((1, 1), |_| true, |_| {});
        let shown = pictures.show(tile, 0.25, 1., None);
        [shown.picture.is_some(), shown.stale]
    }

    #[test]
    fn a_tile_keeps_its_picture_until_there_is_a_newer_one_and_each_is_drawn_once() {
        let mut pictures = Miniatures::default();
        let (first, second) = (tile(1), tile(2));
        assert_eq!(see(&mut pictures, &first), [false, true]);
        for tile in [first, second] {
            pictures.order(&tile, 0.25, 1., 0, Sketch { size: [400., 300.], marks: Vec::new() });
            let had = tile.rev == 2;
            assert_eq!(see(&mut pictures, &tile), [had, false], "what is on its way is not asked for again");
            let made = pictures.orders.drain(..).map(|order| {
                (order.id, order.key, order.version, order.top, RenderImage::new([Still::new(RgbaImage::new(8, 8))]))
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
