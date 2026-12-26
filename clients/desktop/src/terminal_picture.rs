//! A terminal's screen as its tile shows it. Text is shaped once for each row that is new, at the size
//! that it has at 100%, and every frame after that only paints, at the zoom of the board. All of it
//! sits on whole device pixels, so that cells meet.

use crate::{
    palette::{self, rgb, tint},
    settings::{self, Cursor, Settings, TerminalColors},
    terminal::{CellPoint, Line, TextRange, VisibleScreen},
    viewer::{miniature::{Paper, strengths}, zoom_text::{scaled, step}},
};
use gpui::{
    App, Bounds, DecorationRun, Font, FontFallbacks, FontId, GlyphId, Hsla, LineLayout, Pixels, Point, Rgba, SharedString,
    TextRun, UnderlineStyle, Window, WindowTextSystem, fill, point, px, size,
};
use std::{cell::RefCell, collections::HashMap, sync::Arc};
use vt100::Color;

#[path = "terminal_glyphs.rs"]
mod glyphs;

/// A row is this much taller than its text, unless the font asks for more.
const LEADING: f32 = 17. / 13.;

/// Text of single cells, as it was shaped.
type Shaped = HashMap<Box<str>, Arc<LineLayout>>;

/// The font of the terminals, and its measures for each pixel of its size.
pub(super) struct Face {
    /// Regular, bold, italic, and bold italic.
    fonts: [Font; 4],
    ids: [FontId; 4],
    /// An installed font whose icons are one cell wide, for an icon with text right after it.
    icons: Option<Font>,
    /// Whether any installed font may have an icon that the terminal's own lacks.
    iconic: bool,
    /// By size and font. A character that no usual font has costs a look into every installed one,
    /// which a row that keeps changing must not pay each time.
    foreign: RefCell<HashMap<(u32, FontId), Shaped>>,
    advance: f32,
    ascent: f32,
    descent: f32,
}

impl Face {
    pub(super) fn new(text: &WindowTextSystem, settings: &Settings) -> Self {
        let names = text.all_font_names();
        // Elsewhere the names may not be those that a font is asked for by.
        let installed = |family: &&SharedString| {
            !cfg!(target_os = "linux") || names.iter().any(|name| name.eq_ignore_ascii_case(family))
        };
        let terminal = &settings.terminal;
        let mut families = terminal.font.iter().chain(&terminal.fallbacks).filter(installed).cloned()
            .chain([settings::mono()]);
        let mut regular = gpui::font(families.next().unwrap());
        let fallbacks: Vec<_> = families.map(String::from).chain(nerd(&names, false)).collect();
        regular.fallbacks = Some(FontFallbacks::from_fonts(fallbacks));
        let bold = regular.clone().bold();
        let fonts = [regular.clone(), bold.clone(), regular.italic(), bold.italic()];
        let ids = [0, 1, 2, 3].map(|n| text.resolve_font(&fonts[n]));
        // Large, as some systems round what they measure to the size asked for.
        const SIZE: f32 = 1000.;
        let measure = |pixels: Pixels| f32::from(pixels).abs() / SIZE;
        Self {
            advance: text.advance(ids[0], px(SIZE), 'M').map_or(0.6, |size| measure(size.width)),
            ascent: measure(text.ascent(ids[0], px(SIZE))),
            descent: measure(text.descent(ids[0], px(SIZE))),
            fonts,
            ids,
            icons: nerd(&names, true).map(gpui::font),
            iconic: names.iter().any(|name| {
                let name = name.to_ascii_lowercase();
                ["nerd", "awesome", "powerline", "icons"].iter().any(|kind| name.contains(kind)) || name.contains(" nf")
            }),
            foreign: RefCell::default(),
        }
    }

    /// The cells of text of `size` on a display of `scale`.
    pub(super) fn cells(&self, size: f32, display: f32) -> Cells {
        // As on a display of twice the pixels, where the display has fewer: a terminal is so as many cells
        // wide on every display, and as wide as text of its size is. Whole pixels would be up to a tenth off.
        let scale = display.max(2.);
        let pixels = size * scale;
        let text = (self.ascent + self.descent) * pixels;
        let h = (pixels * LEADING).max(text).round().max(1.);
        Cells {
            size,
            display,
            scale,
            drawn: 1.,
            w: (self.advance * pixels).round().max(1.),
            h,
            baseline: ((h - text) / 2. + self.ascent * pixels).round(),
            line: (pixels / 13.).round().max(1.),
        }
    }
}

/// An installed font with the icons of prompts, status lines and file lists: one that is `narrow`
/// fits them in a cell, and another draws them over nearly two.
fn nerd(names: &[String], narrow: bool) -> Option<String> {
    names.iter().filter(|name| {
        let mono = name.contains("Nerd Font Mono") || name.ends_with(" NFM");
        // The one that has only symbols has no letter to measure, and cannot be asked for by name.
        // The text system finds it itself.
        (name.contains("Nerd Font") || name.ends_with(" NF") || mono) && mono == narrow
            && !name.contains("Propo") && !name.starts_with("Symbols")
    }).min().cloned()
}

/// The size of a terminal's cells at 100%: `size` in pixels of the window, and the rest in those of a
/// display of `scale`, which is finer than the `display` that shows it if that has few pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Cells {
    size: f32,
    display: f32,
    scale: f32,
    /// How many times larger they are drawn: a terminal with the grid of another viewer fills its tile.
    drawn: f32,
    w: f32,
    h: f32,
    baseline: f32,
    /// The width of a light line.
    line: f32,
}

impl Cells {
    /// Before a window has measured its font.
    pub(super) const GUESS: Self = Self { size: 14., display: 1., scale: 2., drawn: 1., w: 17., h: 37., baseline: 29., line: 2. };

    #[cfg(test)]
    pub(super) fn of(w: f32, h: f32) -> Self {
        Self { w, h, scale: 1., ..Self::GUESS }
    }

    pub(super) fn width(&self) -> f32 {
        self.w / self.scale
    }

    /// The same cells, for a picture with `scale` pixels to a point.
    pub(super) fn at(self, scale: f32) -> Self {
        Self { display: scale, ..self }
    }

    pub(super) fn height(&self) -> f32 {
        self.h / self.scale
    }

    /// The whole pixel of the display nearest to `at`, where GPUI puts what is there.
    pub(super) fn whole(&self, at: f32) -> f32 {
        crate::viewer::device_pixel(at, self.display) / self.display
    }

    /// The same cells at the size at which `rows` and `cols` of them fill `width` and `height` as far
    /// as they can.
    pub(super) fn filling(self, [width, height]: [f64; 2], (rows, cols): CellPoint) -> Self {
        let fit = |room: f64, side: f32, count: u16| room as f32 / (side * f32::from(count));
        Self { drawn: fit(width, self.width(), cols).min(fit(height, self.height(), rows)), ..self }
    }

    /// Whether text is shaped the same for both.
    fn alike(self, other: Self) -> bool {
        self == Self { drawn: self.drawn, ..other }
    }
}

/// Where the cells of a terminal are in the window, on a tile that is drawn at `zoom`. Each edge of
/// a cell is on the pixel of the display nearest to it, so that cells meet at every zoom.
#[derive(Clone, Copy, Debug)]
pub(super) struct Grid {
    pub(super) cells: Cells,
    /// The pixels of the display to one of the cells' own.
    zoom: f32,
    /// Its left top, in pixels of the display.
    origin: Point<f32>,
}

impl Grid {
    /// The grid that begins at `at`.
    pub(super) fn new(at: Point<Pixels>, cells: Cells, zoom: f32) -> Self {
        Self { cells, zoom: zoom * cells.drawn * cells.display / cells.scale, origin: at.map(|at| (f32::from(at) * cells.display).round()) }
    }

    /// How large text of the cells is drawn, to its size at 100%.
    fn scale(&self) -> f32 {
        self.zoom * self.cells.scale / self.cells.display
    }

    /// `length` pixels of the display, in the window's.
    fn px(&self, length: f32) -> Pixels {
        px(length / self.cells.display)
    }

    /// The place that is `x` and `y` from the grid's left top at 100%, in pixels of the display.
    fn place(&self, x: f32, y: f32) -> Point<Pixels> {
        let at = |origin: f32, length: f32| self.px(origin + (length * self.zoom).round());
        point(at(self.origin.x, x), at(self.origin.y, y))
    }

    /// The height of a row in the window.
    pub(super) fn row_height(&self) -> f32 {
        self.cells.height() * self.scale()
    }

    /// How wide a line is that is `width` at 100%.
    fn line(&self, width: f32) -> Pixels {
        self.px((width * self.zoom).round().max(1.))
    }

    /// The bounds of `cols` cells from `(row, col)`.
    pub(super) fn bounds(&self, (row, col): CellPoint, cols: u16) -> Bounds<Pixels> {
        let at = |row: u16, col: u16| self.place(f32::from(col) * self.cells.w, f32::from(row) * self.cells.h);
        Bounds::from_corners(at(row, col), at(row + 1, col + cols))
    }

    /// `rect`, which is `top` below the grid's top at 100%.
    fn rect(&self, [left, up, right, down]: glyphs::Rect, top: f32) -> Bounds<Pixels> {
        let from = self.place(left as f32, top + up as f32);
        let to = self.place(right as f32, top + down as f32);
        // A line has one width wherever it is, and no zoom hides it.
        let side = |length: i32, from: Pixels, to: Pixels| {
            if length as f32 <= 2. * self.cells.line { self.line(length as f32) } else { to - from }
        };
        Bounds::new(from, size(side(right - left, from.x, to.x), side(down - up, from.y, to.y)))
    }

    /// The row and the column at `at`, which can be outside the terminal.
    pub(super) fn cell(&self, at: Point<Pixels>) -> (f32, f32) {
        let cell = |at: Pixels, origin: f32, side: f32| {
            // That of the middle of the pixel under it, which is the one before where two meet there:
            // `place` rounds up.
            (((f32::from(at) * self.cells.display).floor() + 0.5 - origin) / (side * self.zoom)).ceil() - 1.
        };
        (cell(at.y, self.origin.y, self.cells.h), cell(at.x, self.origin.x, self.cells.w))
    }
}

/// The style of a cell, with its colors as they are drawn.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Style {
    fg: u32,
    /// None for the tile's own.
    bg: Option<u32>,
    bold: bool,
    italic: bool,
    hidden: bool,
    strike: bool,
    line: Line,
    line_color: u32,
}

impl Style {
    fn of(screen: &VisibleScreen, cell: &vt100::Cell, colors: &TerminalColors) -> Self {
        let look = screen.look(cell);
        let color = |color, default| palette::resolve(colors.color(color, default));
        let paper = palette::resolve(colors.paper);
        let mut fg = color(look.map_or(cell.fgcolor(), |look| look.fg), colors.ink);
        let mut bg = (cell.bgcolor() != Color::Default).then(|| color(cell.bgcolor(), paper));
        if cell.inverse() {
            let under = bg.unwrap_or(paper);
            bg = Some(fg);
            fg = under;
        }
        if cell.dim() || look.is_some_and(|look| look.dim) {
            fg = mix(fg, bg.unwrap_or(paper), 2);
        }
        let line = match look {
            Some(look) => look.line,
            None if cell.underline() => Line::Single,
            None => Line::None,
        };
        Self {
            fg,
            bg,
            bold: cell.bold(),
            italic: cell.italic(),
            hidden: look.is_some_and(|look| look.hidden),
            strike: look.is_some_and(|look| look.strike),
            line,
            line_color: look.map_or(fg, |look| color(look.line_color, fg)),
        }
    }

    fn font(&self) -> usize {
        usize::from(self.bold) + 2 * usize::from(self.italic)
    }
}

/// `quarters` of `a` over `b`.
fn mix(a: u32, b: u32, quarters: u32) -> u32 {
    let [_, r, g, b] = std::array::from_fn(|n| {
        let part = |color: u32| u32::from(color.to_be_bytes()[n]);
        ((part(a) * quarters + part(b) * (4 - quarters) + 2) / 4) as u8
    });
    u32::from_be_bytes([0, r, g, b])
}

/// A stretch of cells with one background, or one curly underline.
struct Band {
    col: u16,
    cols: u16,
    color: u32,
}

/// Glyphs of one color and font.
struct Span {
    color: Hsla,
    font: FontId,
    size: Pixels,
    emoji: bool,
    /// Where they end in the row's glyphs.
    end: usize,
}

struct Glyph {
    id: GlyphId,
    /// The cell that it is of.
    col: u16,
    /// From the row's left end, and from its baseline.
    at: Point<Pixels>,
}

/// What a row paints, from the row's own left top.
#[derive(Default)]
struct Row {
    backgrounds: Vec<Band>,
    /// Lines, boxes and blocks.
    rects: Vec<(glyphs::Rect, u32)>,
    curved: Vec<(u16, char, u32)>,
    curly: Vec<Band>,
    spans: Vec<Span>,
    glyphs: Vec<Glyph>,
}

impl Row {
    fn is_blank(&self) -> bool {
        self.backgrounds.is_empty() && self.rects.is_empty() && self.curved.is_empty() && self.curly.is_empty() && self.glyphs.is_empty()
    }

    fn rect(&mut self, [left, top, right, bottom]: glyphs::Rect, color: u32) {
        // A line of box characters is one rectangle, or two for a double one.
        let recent = self.rects.len().saturating_sub(3);
        for (rect, other) in self.rects[recent..].iter_mut().rev() {
            if *other == color && rect[2] == left && rect[1] == top && rect[3] == bottom {
                rect[2] = right;
                return;
            }
        }
        self.rects.push(([left, top, right, bottom], color));
    }

    fn band(bands: &mut Vec<Band>, col: u16, cols: u16, color: u32) {
        match bands.last_mut() {
            Some(band) if band.color == color && band.col + band.cols == col => band.cols += cols,
            _ => bands.push(Band { col, cols, color }),
        }
    }
}

/// The cursor that shows on the live screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Caret {
    at: CellPoint,
    cols: u16,
    shape: Cursor,
    /// The background of its cell, in which a block shows the cell's text.
    under: u32,
}

#[cfg(test)]
thread_local! {
    pub(super) static SHAPE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) struct Picture {
    pub(super) cells: Cells,
    pub(super) scrollback: usize,
    cols: u16,
    rows: Vec<Arc<Row>>,
    caret: Option<Caret>,
    place: Option<CellPoint>,
    colors: Arc<TerminalColors>,
}

impl Picture {
    /// Draws `screen`. Rows that `before` shows too, the last picture of the same terminal in the
    /// same colors and font, come from it, also from another place if the text has scrolled.
    pub(super) fn new(
        screen: &VisibleScreen,
        scrollback: usize,
        face: &Face,
        cells: Cells,
        before: Option<(&VisibleScreen, &Self)>,
        text: &WindowTextSystem,
    ) -> Self {
        let blank = Self::blank(screen, scrollback, cells);
        let colors = &blank.colors;
        let (rows, cols) = screen.size();
        let before = before.filter(|(old, picture)| {
            old.size() == (rows, cols) && picture.cells.alike(cells) && picture.rows.len() == usize::from(rows)
        });
        let mut shaper = Shaper { text, face, cells, colors, run: Run::default() };
        let mut moved = 0;
        let drawn = (0..rows).map(|row| {
            if let Some((old, picture)) = before {
                let same = |then: u16| {
                    screen.same_row(row, old, then).then(|| Arc::clone(&picture.rows[usize::from(then)]))
                };
                // Where the row above came from, then in place, then anywhere below.
                let found = Some(row + moved).filter(|then| *then < rows).and_then(same).or_else(|| {
                    let then = (row..rows).find(|&then| screen.same_row(row, old, then))?;
                    moved = then - row;
                    same(then)
                });
                if let Some(row) = found {
                    return row;
                }
            }
            Arc::new(shaper.row(screen, row))
        }).collect();
        Self { rows: drawn, ..blank }
    }

    /// `screen` without its text, as in a test with no window.
    pub(super) fn blank(screen: &VisibleScreen, scrollback: usize, cells: Cells) -> Self {
        let settings = settings::get();
        let colors = &settings.terminal_colors;
        let caret = screen.cursor.map(|at| {
            let cell = screen.cell(at.0, at.1);
            Caret {
                at,
                cols: 1 + u16::from(cell.is_some_and(vt100::Cell::is_wide)),
                shape: screen.modes.cursor.unwrap_or(settings.terminal.cursor),
                under: cell.and_then(|cell| Style::of(screen, cell, colors).bg).unwrap_or(colors.paper),
            }
        });
        Self { cells, scrollback, cols: screen.size().1, rows: Vec::new(), caret, place: screen.place, colors: colors.clone() }
    }

    /// How high the rows are below the last one that has something on it, at 100%.
    pub(super) fn free(&self) -> f32 {
        let used = self.rows.iter().rposition(|row| !row.is_blank()).map_or(0, |last| last + 1);
        (self.rows.len() - used) as f32 * self.cells.height() * self.cells.drawn
    }

    /// Draws the screen in the picture of its tile, over `body` and with the grid's left top at
    /// `left` and `top`.
    pub(super) fn draw_small(&self, paper: &mut Paper<'_>, body: [f32; 4], start: [f32; 2]) {
        let cells = self.cells;
        // Where `paint` has it. The cells are in pixels of the display.
        let text = paper.scale() * cells.drawn;
        let (origin, scale) = (paper.start(start), text / cells.scale);
        let place = |x: f32, y: f32| [origin[0] + (x * scale).round(), origin[1] + (y * scale).round()];
        let edge = paper.edge();
        let line = |width: f32| (width * scale).round().max(edge);
        let sides = |[left, top, right, bottom]: [f32; 4]| {
            let ([left, top], [right, bottom]) = (place(left, top), place(right, bottom));
            [left, top, right, bottom]
        };
        let cell = |row: usize, col: u16, cols: u16| {
            let (x, y) = (f32::from(col) * cells.w, row as f32 * cells.h);
            [x, y, x + f32::from(cols) * cells.w, y + cells.h]
        };
        paper.fill(body, palette::resolve(self.colors.paper), 255);
        let height = paper.height();
        let rows = || self.rows.iter().enumerate().take_while(|(n, _)| place(0., *n as f32 * cells.h)[1] < height);
        for (n, row) in rows() {
            for band in &row.backgrounds {
                paper.fill_pixels(sides(cell(n, band.col, band.cols)), palette::resolve(band.color), 255);
            }
        }
        for (n, row) in rows() {
            let y = n as f32 * cells.h;
            for &(rect, color) in &row.rects {
                let [x0, y0, x1, y1] = rect.map(|at| at as f32);
                let [left, top, right, bottom] = sides([x0, y + y0, x1, y + y1]);
                let side = |length: f32, from: f32, to: f32| if length <= 2. * cells.line { from + line(length) } else { to };
                paper.fill_pixels([left, top, side(x1 - x0, left, right), side(y1 - y0, top, bottom)], palette::resolve(color), 255);
            }
            for &(col, ch, color) in &row.curved {
                let x = f32::from(col) * cells.w;
                for [x0, y0, x1, y1] in glyphs::corner(ch, cells.w, cells.h, cells.line) {
                    paper.fill_pixels(sides([x + x0, y + y0, x + x1, y + y1]), palette::resolve(color), 255);
                }
            }
            let [left, baseline] = place(0., y + cells.baseline);
            let mut start = 0;
            for span in &row.spans {
                let ink = Rgba::from(span.color);
                let ink = u32::from(ink) >> 8;
                let strengths = strengths(ink);
                for glyph in &row.glyphs[start..span.end] {
                    let at = [left + f32::from(glyph.at.x) * text, baseline + f32::from(glyph.at.y) * text];
                    paper.glyph((span.font, glyph.id), f32::from(span.size) * cells.drawn, at, &strengths, ink, span.emoji);
                }
                start = span.end;
            }
        }
        // As it is while the keys go elsewhere.
        if let Some(caret) = self.caret {
            paper.outline(sides(cell(caret.at.0.into(), caret.at.1, caret.cols)), palette::resolve(self.colors.cursor));
        }
    }

    /// The color behind it.
    pub(super) fn paper(&self) -> u32 {
        self.colors.paper
    }

    /// The cell where text goes, with the grid's left top at `at` on a tile drawn at `zoom`.
    pub(super) fn place(&self, at: Point<Pixels>, zoom: f32) -> Option<Bounds<Pixels>> {
        Some(Grid::new(at, self.cells, zoom).bounds(self.place?, 1))
    }

    /// Paints with the grid's left top at `at`, on a tile drawn at `zoom`. `keys` says that typing
    /// goes to it, and `preedit` is what an input method composes there.
    pub(super) fn paint(
        &self,
        (at, zoom): (Point<Pixels>, f32),
        keys: bool,
        selection: Option<&TextRange>,
        preedit: Option<&str>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let cells = self.cells;
        let grid = Grid::new(at, cells, zoom);
        let zoom = grid.scale();
        let shown = window.content_mask().bounds;
        let row = |y: Pixels| (grid.cell(point(px(0.), y)).0.max(0.) as usize).min(self.rows.len());
        let rows = row(shown.top())..(row(shown.bottom()) + 1).min(self.rows.len());
        let caret = self.caret.filter(|_| preedit.is_none());
        let block = caret.filter(|caret| keys && caret.shape == Cursor::Block);
        let glyph_zoom = step(zoom);

        let each = |from: usize| self.rows[rows.clone()].iter().enumerate().map(move |(n, row)| (from + n, row));
        // Each of the two in one layer, as GPUI else looks for each mark and glyph whether one before it
        // is under it.
        window.paint_layer(|window| {
            for (n, row) in each(rows.start) {
                for band in &row.backgrounds {
                    window.paint_quad(fill(grid.bounds((n as u16, band.col), band.cols), rgb(band.color)));
                }
            }
            for (n, columns) in selection.into_iter().flat_map(|selection| selection.rows(self.cols)) {
                let mark = |columns: std::ops::Range<u16>| grid.bounds((n, columns.start), columns.end - columns.start);
                window.paint_quad(fill(mark(columns.clone()), rgb(self.colors.selection)));
                if self.colors.selected.is_some() {
                    continue;
                }
                // Text on a background of its own keeps half of it, as it need not show on the selection's.
                for band in self.rows.get(usize::from(n)).into_iter().flat_map(|row| &row.backgrounds) {
                    let (start, end) = (band.col.max(columns.start), (band.col + band.cols).min(columns.end));
                    if start < end {
                        window.paint_quad(fill(mark(start..end), tint(band.color, 0x80)));
                    }
                }
            }
            for (n, row) in each(rows.start) {
                let top = n as f32 * cells.h;
                for &(rect, color) in &row.rects {
                    window.paint_quad(fill(grid.rect(rect, top), rgb(color)));
                }
                for &(col, ch, color) in &row.curved {
                    let left = f32::from(col) * cells.w;
                    let middle = |side: f32| ((side - cells.line) / 2.).floor();
                    let lines = grid.place(left + middle(cells.w), top + middle(cells.h));
                    glyphs::paint(ch, grid.bounds((n as u16, col), 1), lines, grid.line(cells.line), color, window);
                }
                for band in &row.curly {
                    let from = grid.place(f32::from(band.col) * cells.w, top + cells.baseline + cells.line);
                    window.paint_underline(from, grid.bounds((n as u16, band.col), band.cols).size.width, &UnderlineStyle {
                        color: Some(rgb(band.color).into()),
                        thickness: grid.line(cells.line),
                        wavy: true,
                    });
                }
            }
        });
        if let Some(caret) = block {
            window.paint_quad(fill(grid.bounds(caret.at, caret.cols), rgb(self.colors.cursor)));
        }
        window.paint_layer(|window| {
            for (n, row) in each(rows.start) {
                let baseline = grid.place(0., n as f32 * cells.h + cells.baseline);
                let covered = block.filter(|caret| usize::from(caret.at.0) == n);
                let selected = self.colors.selected.zip(selection.and_then(|selection| {
                    selection.rows(self.cols).find(|(row, _)| usize::from(*row) == n)
                }));
                let mut start = 0;
                for span in &row.spans {
                    let size = span.size * glyph_zoom;
                    for glyph in &row.glyphs[start..span.end] {
                        let at = baseline + glyph.at.map(|at| at * zoom);
                        let _ = if span.emoji {
                            window.paint_emoji(at, span.font, glyph.id, size)
                        } else {
                            let color = match (covered, &selected) {
                                (Some(caret), _) if caret.at.1 == glyph.col => rgb(caret.under).into(),
                                (_, Some((color, (_, columns)))) if columns.contains(&glyph.col) => rgb(*color).into(),
                                _ => span.color,
                            };
                            window.paint_glyph(at, span.font, glyph.id, size, color)
                        };
                    }
                    start = span.end;
                }
            }
        });
        if let Some(caret) = caret.filter(|_| block.is_none()) {
            let bounds = grid.bounds(caret.at, caret.cols);
            let color = rgb(self.colors.cursor);
            let thick = grid.line((cells.w / 6.).round().max(1.));
            window.paint_quad(match caret.shape {
                _ if !keys => gpui::outline(bounds, color, gpui::BorderStyle::Solid),
                Cursor::Block => fill(bounds, color),
                Cursor::Bar => fill(Bounds::new(bounds.origin, size(thick, bounds.size.height)), color),
                Cursor::Underline => {
                    let top = point(px(0.), bounds.size.height - thick);
                    fill(Bounds::new(bounds.origin + top, size(bounds.size.width, thick)), color)
                }
            });
        }
        if let Some((preedit, place)) = preedit.zip(self.place) {
            self.compose(preedit, place, grid, window, cx);
        }
    }

    /// Paints what an input method composes over the cells from the cursor on.
    fn compose(&self, preedit: &str, (row, col): CellPoint, grid: Grid, window: &mut Window, cx: &mut App) {
        let cells = self.cells;
        let line = grid.line(cells.line);
        let run = TextRun {
            len: preedit.len(),
            font: gpui::font(settings::get().terminal.font.clone().unwrap_or_else(settings::mono)),
            ..TextRun::default()
        };
        let text = window.text_system().layout_line(preedit, px(cells.size), &[run], None);
        let width = (f32::from(text.width) / cells.width()).ceil().max(1.) as u16;
        let text = scaled(&text, grid.scale());
        let mark = DecorationRun {
            len: preedit.len() as u32,
            color: rgb(self.colors.ink).into(),
            background_color: None,
            underline: Some(UnderlineStyle { color: None, thickness: line, wavy: false }),
            strikethrough: None,
        };
        // It stays on the row, as far as it fits there.
        let col = col.min(self.cols.saturating_sub(width));
        let bounds = grid.bounds((row, col), width);
        window.paint_quad(fill(bounds, rgb(self.colors.paper)));
        let _ = text.paint(bounds.origin, bounds.size.height, gpui::TextAlign::Left, None, &[mark], window, cx);
        let end = bounds.origin + point(text.width, px(0.));
        window.paint_quad(fill(Bounds::new(end, size(line, bounds.size.height)), rgb(self.colors.cursor)));
    }
}

impl From<Cells> for glyphs::Cell {
    fn from(cells: Cells) -> Self {
        Self { w: cells.w as i32, h: cells.h as i32, line: cells.line as i32 }
    }
}

/// Neighbouring cells of text that are shaped together.
#[derive(Default)]
struct Run {
    text: String,
    /// Where each cell's text begins.
    cells: Vec<usize>,
    col: u16,
    fg: u32,
    font: usize,
}

struct Shaper<'a> {
    text: &'a WindowTextSystem,
    face: &'a Face,
    cells: Cells,
    colors: &'a TerminalColors,
    run: Run,
}

impl Shaper<'_> {
    fn row(&mut self, screen: &VisibleScreen, row: u16) -> Row {
        let mut out = Row::default();
        let mut drawn = Vec::new();
        let (_, cols) = screen.size();
        for col in 0..cols {
            let Some(cell) = screen.cell(row, col) else { break };
            if cell.is_wide_continuation() {
                continue;
            }
            let span = 1 + u16::from(cell.is_wide());
            let style = Style::of(screen, cell, self.colors);
            if let Some(bg) = style.bg {
                Row::band(&mut out.backgrounds, col, span, bg);
            }
            let contents = cell.contents();
            if contents.is_empty() || style.hidden {
                continue;
            }
            self.decorate(&mut out, col, span, &style);
            let mut chars = contents.chars();
            let first = chars.next().unwrap_or(' ');
            let alone = chars.next().is_none();
            if alone && first == ' ' {
                // A space between two words of a run keeps it one, whatever its own colors.
                if self.run.adjoins(col) {
                    self.run.push(contents);
                }
                continue;
            }
            if alone && !first.is_ascii() {
                if glyphs::curved(first) {
                    out.curved.push((col, first, style.fg));
                    continue;
                }
                drawn.clear();
                if glyphs::rects(first, self.cells.into(), &mut drawn) {
                    let left = i32::from(col) * self.cells.w as i32;
                    let under = style.bg.unwrap_or_else(|| palette::resolve(self.colors.paper));
                    for &([x0, y0, x1, y1], quarters) in &drawn {
                        let color = if quarters == 4 { style.fg } else { mix(style.fg, under, quarters.into()) };
                        out.rect([left + x0, y0, left + x1, y1], color);
                    }
                    continue;
                }
            }
            // An icon takes two cells if the one after it is free, and else has to fit in its own.
            let icon = alone && private(first);
            let free = icon && screen.cell(row, col + 1).is_none_or(|next| {
                !next.is_wide_continuation() && next.contents().trim().is_empty()
            });
            let own = self.face.ids[style.font()];
            if span == 1 && (!icon || free) && (contents.is_ascii()
                || contents.chars().all(|ch| self.text.advance(own, px(1.), ch).is_ok()))
            {
                if !self.run.follows(col, &style) {
                    self.finish(&mut out);
                    self.run.begin(col, &style);
                }
                self.run.push(contents);
            } else if icon && !self.face.iconic {
                // No font has it, and none is asked.
                let Cells { w, h, line, .. } = self.cells;
                let (left, line) = ((f32::from(col) * w) as i32 + 1, line as i32);
                let [right, top, bottom] = [left + w as i32 - 2, h as i32 / 4, h as i32 * 3 / 4];
                for side in [
                    [left, top, right, top + line], [left, bottom - line, right, bottom],
                    [left, top, left + line, bottom], [right - line, top, right, bottom],
                ] {
                    out.rect(side, style.fg);
                }
            } else {
                let narrow = icon && !free;
                self.foreign(&mut out, contents, col, if free { 2 } else { span }, narrow, &style);
            }
        }
        self.finish(&mut out);
        out
    }

    /// Adds the lines under and through a cell of text.
    fn decorate(&self, out: &mut Row, col: u16, span: u16, style: &Style) {
        let Cells { w, h, baseline, line, .. } = self.cells;
        let (left, right) = (i32::from(col) * w as i32, i32::from(col + span) * w as i32);
        let line = line as i32;
        let below = (baseline as i32 + line).min(h as i32 - line);
        let color = style.line_color;
        match style.line {
            Line::None => {}
            Line::Single => out.rect([left, below, right, below + line], color),
            Line::Double => {
                let second = (below + 2 * line).min(h as i32 - line);
                out.rect([left, second - 2 * line, right, second - line], color);
                out.rect([left, second, right, second + line], color);
            }
            Line::Curly => Row::band(&mut out.curly, col, span, color),
            Line::Dotted => for x in (left..right).filter(|x| (x / line) % 2 == 0).step_by(line as usize) {
                out.rect([x, below, x + line, below + line], color);
            },
            Line::Dashed => out.rect([left, below, left + (right - left) * 5 / 8, below + line], color),
        }
        if style.strike {
            let middle = baseline as i32 - (self.face.ascent * self.cells.size * self.cells.scale * 0.32) as i32;
            out.rect([left, middle, right, middle + line], style.fg);
        }
    }

    /// Shapes the text of one cell, or finds it as it was shaped before.
    fn cell(&self, text: &str, size: f32, font: &Font) -> Arc<LineLayout> {
        const KEPT: usize = 4096;
        let key = (size.to_bits(), self.text.resolve_font(font));
        if let Some(layout) = self.face.foreign.borrow().get(&key).and_then(|cells| cells.get(text)) {
            return layout.clone();
        }
        let layout = self.shape(text, size, font);
        let mut kept = self.face.foreign.borrow_mut();
        if kept.values().map(HashMap::len).sum::<usize>() >= KEPT {
            kept.clear();
        }
        kept.entry(key).or_default().insert(text.into(), layout.clone());
        layout
    }

    fn shape(&self, text: &str, size: f32, font: &Font) -> Arc<LineLayout> {
        #[cfg(test)]
        SHAPE_CALLS.set(SHAPE_CALLS.get() + 1);
        let run = TextRun { len: text.len(), font: font.clone(), ..TextRun::default() };
        self.text.layout_line(text, px(size), &[run], None)
    }

    /// Shapes the run at hand, with each glyph on the cell of its character.
    fn finish(&mut self, out: &mut Row) {
        // A run ends with its last word.
        let words = self.run.text.trim_end_matches(' ').len();
        if words != 0 {
            let run = &self.run;
            let layout = self.shape(&run.text[..words], self.cells.size, &self.face.fonts[run.font]);
            let (step, natural) = (self.cells.width(), self.face.advance * self.cells.size);
            out.glyphs.reserve(run.cells.len());
            for shaped in &layout.runs {
                for glyph in &shaped.glyphs {
                    if run.text.as_bytes().get(glyph.index) == Some(&b' ') {
                        continue;
                    }
                    let cell = run.cells.partition_point(|&start| start <= glyph.index).saturating_sub(1);
                    // A mark or a ligature sits beside its character's place by what the font says.
                    let beside = f32::from(glyph.position.x) - cell as f32 * natural;
                    let beside = if beside.abs() < step { beside } else { 0. };
                    let col = run.col + cell as u16;
                    out.glyphs.push(Glyph {
                        id: glyph.id,
                        col,
                        at: point(px(f32::from(col) * step + beside), glyph.position.y),
                    });
                }
                out.span(run.fg, shaped.font_id, px(self.cells.size), false);
            }
        }
        self.run.clear();
    }

    /// Shapes text that the terminal's font lacks, or that is wide, to fit its cells. A `narrow`
    /// icon has one, however wide its font draws it.
    fn foreign(&mut self, out: &mut Row, contents: &str, col: u16, span: u16, narrow: bool, style: &Style) {
        self.finish(out);
        let step = self.cells.width();
        let own = &self.face.fonts[style.font()];
        let (font, scale) = match &self.face.icons {
            Some(icons) if narrow => (icons, 1.),
            // Fonts say that their icons are as wide as a letter, and draw most of them wider.
            _ if narrow => (own, 0.65),
            _ => (own, 1.),
        };
        let mut size = self.cells.size * scale;
        let mut layout = self.cell(contents, size, font);
        let mut room = f32::from(span) * step;
        if f32::from(layout.width) > room * 1.05 {
            size *= room / f32::from(layout.width);
            layout = self.cell(contents, size, font);
        }
        if span == 2 && f32::from(layout.width) <= step {
            // Two cells were there for it, and it says that it needs one.
            room = step;
        }
        let left = f32::from(col) * step + ((room - f32::from(layout.width)) / 2.).max(0.);
        for shaped in &layout.runs {
            for glyph in &shaped.glyphs {
                out.glyphs.push(Glyph { id: glyph.id, col, at: glyph.position + point(px(left), px(0.)) });
                out.span(style.fg, shaped.font_id, px(size), glyph.is_emoji);
            }
        }
    }
}

impl Row {
    /// Gives the glyphs since the last span their color and font.
    fn span(&mut self, color: u32, font: FontId, size: Pixels, emoji: bool) {
        let (color, end) = (rgb(color).into(), self.glyphs.len());
        match self.spans.last_mut() {
            Some(last) if last.end == end => {}
            Some(last) if last.color == color && last.font == font && last.size == size && last.emoji == emoji => last.end = end,
            _ => self.spans.push(Span { color, font, size, emoji, end }),
        }
    }
}

impl Run {
    fn adjoins(&self, col: u16) -> bool {
        !self.cells.is_empty() && usize::from(col - self.col) == self.cells.len()
    }

    fn follows(&self, col: u16, style: &Style) -> bool {
        self.adjoins(col) && self.fg == style.fg && self.font == style.font()
    }

    fn begin(&mut self, col: u16, style: &Style) {
        (self.col, self.fg, self.font) = (col, style.fg, style.font());
    }

    fn push(&mut self, contents: &str) {
        self.cells.push(self.text.len());
        self.text.push_str(contents);
    }

    fn clear(&mut self) {
        self.text.clear();
        self.cells.clear();
    }
}

/// A character of private use, which fonts for terminals have icons at.
fn private(ch: char) -> bool {
    matches!(ch, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{10FFFD}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(rows: u16, cols: u16, bytes: &str) -> Arc<VisibleScreen> {
        crate::terminal::screen_after(rows, cols, bytes)
    }

    #[test]
    fn cells_take_their_colors_from_the_theme_and_the_program() {
        let style = |bytes: &str| {
            let screen = screen(1, 4, bytes);
            Style::of(&screen, screen.cell(0, 0).unwrap(), &settings::get().terminal_colors)
        };
        let (ink, tile) = (palette::resolve(palette::INK), palette::resolve(palette::TILE));
        let red = palette::resolve(palette::ANSI[1]);
        let colors = |bytes: &str| (style(bytes).fg, style(bytes).bg);
        assert_eq!(colors("x"), (ink, None));
        assert_eq!(colors("\x1b[31;48;5;236mx"), (red, Some(0x303030)));
        assert_eq!(colors("\x1b[7mx"), (tile, Some(ink)), "reverse video needs no color of its own");
        assert_eq!(colors("\x1b[7;38;2;1;2;3mx"), (tile, Some(0x010203)));
        assert_eq!(colors("\x1b[7;9;31mx"), (tile, Some(red)), "as with a style that has a number");
        assert_eq!(colors("\x1b[2;38;2;200;100;0;48;2;0;0;100mx"), (0x643232, Some(0x000064)));
        assert_eq!(colors("\x1b[1;2;38;2;200;100;0;48;2;0;0;100mx"), (0x643232, Some(0x000064)));
        assert!(style("\x1b[8mx").hidden && style("\x1b[9mx").strike);
        assert_eq!(style("\x1b[4;31mx").line_color, red);
        assert_eq!(style("\x1b[4:3;31;58;5;4mx").line_color, palette::resolve(palette::ANSI[4]));
    }

    #[test]
    fn the_cursor_has_the_shape_that_the_program_or_the_user_sets_and_covers_a_wide_character() {
        let caret = |bytes: &str| Picture::blank(&screen(2, 8, bytes), 0, Cells::GUESS).caret;
        let shape = |bytes: &str| caret(bytes).unwrap().shape;
        assert_eq!(shape("$ "), settings::get().terminal.cursor);
        assert_eq!((shape("\x1b[6 q"), shape("\x1b[4 q")), (Cursor::Bar, Cursor::Underline));
        let wide = caret("a界\x1b[1;2H").unwrap();
        assert_eq!((wide.at, wide.cols), ((0, 1), 2));
        assert_eq!(caret("\x1b[?25l"), None);
    }

    #[test]
    fn cells_are_whole_pixels_of_the_display_at_every_size_and_scale() {
        let face = Face {
            fonts: std::array::from_fn(|_| gpui::font("mono")), ids: [FontId(0); 4], icons: None,
            iconic: false, foreign: RefCell::default(),
            advance: 0.602, ascent: 0.93, descent: 0.24,
        };
        assert_eq!((face.cells(14., 1.).width(), face.cells(14., 1.).height()), (8.5, 18.5));
        for scale in [1., 1.25, 1.5, 2.] {
            for size in [6., 11.5, 13., 14., 48.] {
                let cells = face.cells(size, scale);
                for zoom in [0.35, 0.5, 0.613, 1., 2.] {
                    let grid = Grid::new(point(px(10.3), px(20.7)), cells, zoom);
                    for (row, col) in [(0, 0), (3, 7), (99, 239)] {
                        let bounds = grid.bounds((row, col), 1);
                        let next = grid.bounds((row, col + 1), 1);
                        for edge in [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()] {
                            let edge = f32::from(edge) * scale;
                            assert!((edge - edge.round()).abs() < 0.01, "{size} at {scale} and {zoom}: {edge}");
                        }
                        assert!((bounds.right() - next.left()).abs() < px(0.001));
                        // Every pixel that shows a cell is that cell's.
                        let pixel = px(0.5 / scale);
                        for at in [
                            bounds.origin + point(pixel, pixel),
                            point(bounds.right() - pixel, bounds.bottom() - pixel),
                        ] {
                            assert_eq!(grid.cell(at), (f32::from(row), f32::from(col)), "{size} at {scale} and {zoom}");
                        }
                    }
                }
                assert!(cells.h + 0.5 >= (face.ascent + face.descent) * size * scale, "text fits its row");
            }
        }
    }

    #[cfg(target_os = "linux")]
    mod drawn {
        use super::*;
        use gpui::prelude::*;
        use std::{cell::Cell, rc::Rc, time::{Duration, Instant}};

        const ROWS: u16 = 40;
        const COLS: u16 = 120;

        fn dense(from: usize) -> String {
            let row = concat!(
                "\x1b[0mplain\x1b[1;4;48;5;236mbold \x1b[0;3;38;5;109mital",
                "\x1b[0;1;3;7;38;2;1;2;3m界X\x1b[0;48;2;13;17;23m  \x1b[0;4m \x1b[0m",
            ).repeat(6);
            (from..from + usize::from(ROWS)).map(|line| {
                let start = (line - from) + 1;
                format!("\x1b[{start};1H{row}\x1b[{start};1H{line:03}")
            }).collect()
        }

        fn calls<T>(draw: impl FnOnce() -> T) -> (T, usize) {
            let before = SHAPE_CALLS.get();
            let drawn = draw();
            (drawn, SHAPE_CALLS.get() - before)
        }

        struct Proof {
            pictures: Rc<[Picture]>,
            keys: bool,
            spent: Rc<Cell<(Duration, usize)>>,
        }

        impl gpui::Render for Proof {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                let (pictures, spent, keys) = (Rc::clone(&self.pictures), Rc::clone(&self.spent), self.keys);
                gpui::canvas(|_, _, _| (), move |bounds, (), window, cx| {
                    let began = Instant::now();
                    let ((), shaped) = calls(|| for (i, picture) in pictures.iter().enumerate() {
                        let at = bounds.origin + point(px((i % 4) as f32 * 960.), px((i / 4) as f32 * 680.));
                        picture.paint((at, 1.), keys, None, None, window, cx);
                    });
                    let (elapsed, before) = spent.get();
                    spent.set((elapsed + began.elapsed(), before + shaped));
                }).size_full()
            }
        }

        #[test]
        fn text_is_shaped_once_for_each_row_that_is_new() {
            gpui_platform::headless().run(|cx| {
                let spent = Rc::new(Cell::new((Duration::ZERO, 0)));
                let options = gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)), size(px(3842.), px(1362.)),
                    ))),
                    ..Default::default()
                };
                let proof = Proof { pictures: Rc::new([]), keys: false, spent: Rc::clone(&spent) };
                let handle = cx.open_window(options, |_, cx| cx.new(|_| proof)).unwrap();
                handle.update(cx, |proof, window, _| {
                    let settings = Settings::default();
                    let text = window.text_system();
                    let face = Face::new(text, &settings);
                    let cells = face.cells(13., 1.);
                    let draw = |screen: &VisibleScreen, before: Option<(&VisibleScreen, &Picture)>| {
                        calls(|| Picture::new(screen, 0, &face, cells, before, text))
                    };
                    let first = screen(ROWS, COLS, &dense(0));
                    let (picture, setup) = draw(&first, None);
                    assert!(setup > usize::from(ROWS));
                    let row = setup / usize::from(ROWS);

                    let typed = screen(ROWS, COLS, &format!("{}\x1b[20;1Htyped", dense(0)));
                    let (after, shaped) = draw(&typed, Some((&first, &picture)));
                    assert!((1..=row + 1).contains(&shaped), "a typed letter shaped {shaped} of {setup}");
                    assert!(Arc::ptr_eq(&after.rows[0], &picture.rows[0]) && !Arc::ptr_eq(&after.rows[19], &picture.rows[19]));

                    let (scrolled, shaped) = draw(&screen(ROWS, COLS, &dense(3)), Some((&first, &picture)));
                    assert!(shaped <= 3 * (row + 1), "three new lines shaped {shaped} of {setup}");
                    assert!(Arc::ptr_eq(&scrolled.rows[0], &picture.rows[3]));

                    let larger = face.cells(14., 1.);
                    let (_, shaped) = calls(|| Picture::new(&first, 0, &face, larger, Some((&first, &picture)), text));
                    assert_eq!(shaped, setup, "another size draws every row again");
                    proof.pictures = (0..8).map(|_| draw(&first, None).0).collect();
                    eprintln!("VERIFY: setup of a dense {ROWS}×{COLS} terminal: {setup} shape calls, {row} for a typed row");
                }).unwrap();
                let window: gpui::AnyWindowHandle = handle.into();
                let frames = if cfg!(debug_assertions) { 4 } else { 40 };
                for frame in 0..=frames {
                    handle.update(cx, |proof, _, _| proof.keys = frame % 2 == 0).unwrap();
                    window.update(cx, |_, window, cx| {
                        window.refresh();
                        window.draw(cx).clear(cx);
                    }).unwrap();
                    if frame == 0 {
                        spent.set((Duration::ZERO, 0));
                    }
                }
                let (elapsed, shaped) = spent.get();
                assert_eq!(shaped, 0, "a repaint shapes nothing");
                eprintln!("VERIFY: {frames} repaints × 8 dense terminals: {:.3} ms paint", elapsed.as_secs_f64() * 1000.);
                cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
            });
        }

        #[test]
        fn characters_sit_on_their_cells_whatever_font_has_them() {
            gpui_platform::headless().run(|cx| {
                let handle = cx.open_window(gpui::WindowOptions::default(), |_, cx| cx.new(|_| gpui::EmptyView)).unwrap();
                handle.update(cx, |_, window, _| {
                    let text = window.text_system();
                    let face = Face::new(text, &Settings::default());
                    let cells = face.cells(13., 1.);
                    let row = |bytes: &str| {
                        let screen = screen(1, 24, bytes);
                        Arc::clone(&Picture::new(&screen, 0, &face, cells, None, text).rows[0])
                    };
                    let cols = |row: &Row| row.glyphs.iter().map(|glyph| glyph.col).collect::<Vec<_>>();
                    let mixed = row("ab界c 😀d");
                    assert_eq!(cols(&mixed), [0, 1, 2, 4, 6, 8]);
                    for glyph in &mixed.glyphs {
                        let left = f32::from(glyph.at.x) / cells.width() - f32::from(glyph.col);
                        assert!((-0.5..1.).contains(&left), "column {} drawn {left} cells off", glyph.col);
                    }
                    let boxes = row("┌─┐█▄");
                    assert!(boxes.glyphs.is_empty() && !boxes.rects.is_empty(), "boxes and blocks need no font");
                    let (first, last) = (boxes.rects.first().unwrap().0, boxes.rects.last().unwrap().0);
                    assert!(first[0] < cells.w as i32 && last[2] == 5 * cells.w as i32);
                    assert!(row("\x1b[8msecret").glyphs.is_empty());
                    let struck = row("\x1b[4:2;9mab");
                    assert_eq!(struck.rects.iter().map(|(rect, _)| rect[2] - rect[0]).collect::<Vec<_>>(), [2 * cells.w as i32; 3]);
                }).unwrap();
                cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
            });
        }
    }
}
