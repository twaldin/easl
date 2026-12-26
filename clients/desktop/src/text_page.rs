//! The text of a note or a drawing laid out where it is typed: where each character is, what shows of
//! it, and how it is drawn. Its lengths are those of 100%, so that no zoom breaks a line elsewhere, and
//! only the lines that show are laid out, however long the text is.

use super::note_markdown::{self, BOLD, CODE, ITALIC, LINK, MARK, STRIKE};
use super::note_text::{Kind, Part, marks};
use super::{note_style::{self, Style}, zoom_text};
use crate::palette::{ACCENT, INK, MUTED, OUTLINE, SELECTED_TEXT, rgb};
use crate::settings;
use crate::text_input::{CARET, whole_char};
use easl_desktop::NoteKind;
use gpui::{
    App, Bounds, ContentMask, DecorationRun, FontStyle, FontWeight, Pixels, Point, SharedString, StrikethroughStyle, TextAlign, TextRun,
    UnderlineStyle, Window, WrappedLine, fill, font, point, px, size,
};
use std::{cell::Cell, ops::Range};

/// How a text is written.
#[derive(Clone, Copy)]
pub(super) struct Look {
    pub(super) size: f32,
    /// How high a row is.
    pub(super) row: f32,
    pub(super) weight: FontWeight,
    pub(super) color: u32,
    /// Its marks are quiet, its headings larger, and its code in letters of one width.
    pub(super) markdown: bool,
    pub(super) wraps: bool,
    /// In the middle of its box, as the label of a shape is.
    pub(super) middle: bool,
}

/// A text, its lines, and what the keys act on in it.
pub(super) struct Shown<'a> {
    pub(super) text: &'a str,
    pub(super) parts: &'a [Part],
    pub(super) caret: usize,
    pub(super) selection: Range<usize>,
    /// What an input method composes.
    pub(super) composed: Range<usize>,
}

/// Where a text is scrolled to: the first of its lines that shows, and how much of it is above the
/// top. A change further down so moves nothing.
#[derive(Default)]
pub(super) struct Scroll {
    first: usize,
    above: f32,
    /// How far a text of one row is moved left.
    left: f32,
    /// What the wheel has yet to move.
    pub(super) by: f32,
    pub(super) want: Want,
}

/// What the next layout does for the caret.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Want {
    #[default]
    Nothing,
    /// It shows.
    Caret,
    /// Its row is as far below the top as this.
    CaretAt(f32),
}

/// A key that moves by what shows, not by the text alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Go {
    Up(usize),
    Down(usize),
    RowStart,
    RowEnd,
}

/// What shows of a text, as it was last drawn.
pub(super) struct Page {
    look: Look,
    zoom: f32,
    size: [f32; 2],
    left: f32,
    lines: Vec<Line>,
    caret: Option<[f32; 3]>,
    lit: Vec<[f32; 4]>,
    composed: Vec<[f32; 4]>,
    /// Whether there is more above, and below.
    pub(super) more: [bool; 2],
    /// Where the thumb of its scroll bar starts, and how long that is, in parts of its height.
    thumb: Option<[f32; 2]>,
    origin: Cell<Point<Pixels>>,
}

struct Line {
    at: Range<usize>,
    /// Where its first row is.
    y: f32,
    /// The space above it, and how high each of its rows is.
    lead: f32,
    row: f32,
    text: WrappedLine,
    marks: Vec<DecorationRun>,
    /// The byte that each of its rows starts with, and where that is in the line laid out as one.
    rows: Vec<(usize, f32)>,
}

impl Line {
    fn row_of(&self, at: usize) -> usize {
        self.rows.partition_point(|&(from, _)| from <= at).max(1) - 1
    }

    fn x(&self, at: usize) -> f32 {
        f32::from(self.text.unwrapped_layout.x_for_index(at)) - self.rows[self.row_of(at)].1
    }

    fn width(&self, row: usize) -> f32 {
        self.rows.get(row + 1).map_or(f32::from(self.text.unwrapped_layout.width), |next| next.1) - self.rows[row].1
    }

    /// The last place for the caret in `row`: before what a wrapped row ends with, as after it is
    /// the start of the next.
    fn row_end(&self, row: usize) -> usize {
        self.rows.get(row + 1).map_or(self.at.len(), |&(next, _)| whole_char(&self.text.text, next.saturating_sub(1), true))
    }

    /// The place for the caret in `row` that is nearest to `x`.
    fn nearest(&self, row: usize, x: f32) -> usize {
        let ((from, left), end) = (self.rows[row], self.row_end(row));
        let layout = &self.text.unwrapped_layout;
        let places = layout.runs.iter().flat_map(|run| &run.glyphs).map(|glyph| (glyph.index, f32::from(glyph.position.x)))
            .filter(|(at, _)| (from..end).contains(at));
        let last = (end, f32::from(layout.x_for_index(end)));
        let (at, _) = places.chain([last]).min_by(|a, b| (a.1 - left - x).abs().total_cmp(&(b.1 - left - x).abs())).unwrap();
        whole_char(&self.text.text, at.min(self.at.len()), true)
    }

    /// The boxes around `range`, from this line's start, one for each of its rows that has some of it.
    /// `on` says that it goes on after the line.
    fn boxes<'a>(&'a self, range: Range<usize>, on: bool) -> impl Iterator<Item = [f32; 4]> + 'a {
        let row = self.row;
        (0..self.rows.len()).filter_map(move |index| {
            let from = self.rows[index].0;
            let end = self.rows.get(index + 1).map_or(self.at.len(), |next| next.0);
            let last = index + 1 == self.rows.len();
            if range.start > end || range.start == end && !(last && on) || range.end < from || range.end == from && !(from == end && on) {
                return None;
            }
            let start = if range.start <= from { 0. } else { self.x(range.start) };
            let mut finish = if range.end >= end { self.width(index) } else { self.x(range.end) };
            if last && on {
                finish += row / 4.;
            }
            Some([start, self.y + index as f32 * row, finish - start, row])
        })
    }
}

/// How high a row of a table is where it is typed: with the space that is below it where it is read.
const TABLE_ROW: f32 = 19.;

fn set(kind: Kind) -> Style {
    Style::of(match kind {
        Kind::Heading(level) => NoteKind::Heading(level),
        Kind::Code | Kind::Fence | Kind::Table => NoteKind::Code,
        Kind::Rule => NoteKind::Rule,
        Kind::Prose => NoteKind::Prose,
    })
}

/// Lays out one line at a time.
struct Setting<'a> {
    text: &'a str,
    parts: &'a [Part],
    look: Look,
    width: f32,
    window: &'a Window,
}

impl Setting<'_> {
    fn line(&self, index: usize) -> Line {
        let Part { at, kind } = &self.parts[index];
        let text = SharedString::from(self.text[at.clone()].to_owned());
        let [lead, row] = self.rows(index);
        let (size, weight) = match kind {
            _ if !self.look.markdown || matches!(kind, Kind::Prose | Kind::Rule) => (self.look.size, self.look.weight),
            kind => (set(*kind).size, set(*kind).weight),
        };
        let mono = matches!(kind, Kind::Code | Kind::Fence | Kind::Table);
        let run = |len: usize, style: u8| {
            let mut font = font(if mono || style & CODE != 0 { settings::mono() } else { settings::ui_font() });
            font.weight = if style & BOLD != 0 { FontWeight::SEMIBOLD } else { weight };
            font.style = if style & ITALIC != 0 { FontStyle::Italic } else { FontStyle::Normal };
            let color = rgb(if style & MARK != 0 { MUTED } else if style & LINK != 0 { ACCENT } else { self.look.color }).into();
            TextRun {
                len, font, color,
                background_color: None,
                underline: None,
                strikethrough: (style & STRIKE != 0).then(|| StrikethroughStyle { thickness: px(1.), color: Some(color) }),
            }
        };
        let runs: Vec<TextRun> = match kind {
            _ if !self.look.markdown || *kind == Kind::Code => vec![run(text.len(), 0)],
            Kind::Fence | Kind::Rule => vec![run(text.len(), MARK)],
            _ => {
                let start = if let Kind::Heading(level) = kind {
                    text.find('#').map_or(0, |at| at + usize::from(*level))
                } else {
                    marks(&text)
                };
                let written = note_markdown::written(&text[start..], *kind == Kind::Table);
                std::iter::once(run(start, MARK)).chain(written.into_iter().map(|(at, style)| run(at.len(), style)))
                    .filter(|run| run.len > 0).collect()
            }
        };
        let marks = runs.iter().map(|run| DecorationRun {
            len: run.len as u32, color: run.color, background_color: None, underline: run.underline, strikethrough: run.strikethrough,
        }).collect();
        let wrap = self.look.wraps.then(|| px(self.width));
        let shaped = self.window.text_system().shape_text(text, px(size), &runs, wrap, None).unwrap_or_default().into_iter().next()
            .unwrap_or_default();
        let rows = zoom_text::rows(&shaped).map(|(from, _)| {
            let glyph = shaped.unwrapped_layout.runs.get(from.run_ix).map(|run| &run.glyphs[from.glyph_ix]);
            match glyph {
                Some(glyph) if from.run_ix + from.glyph_ix > 0 => (glyph.index, f32::from(glyph.position.x)),
                _ => (0, 0.),
            }
        }).collect();
        Line { at: at.clone(), y: 0., lead, row, text: shaped, marks, rows }
    }

    /// The space above the line `index`, and how high its rows are: as where the note is read, so that its
    /// text stays where it is as it is typed in.
    fn rows(&self, index: usize) -> [f32; 2] {
        if !self.look.markdown {
            return [0., self.look.row];
        }
        let blank = |part: &Part| part.kind == Kind::Prose && self.text[part.at.clone()].trim().is_empty();
        let part = &self.parts[index];
        let row = if part.kind == Kind::Table { TABLE_ROW } else { f32::from(set(part.kind).line) };
        let Some(above) = index.checked_sub(1).map(|index| &self.parts[index]) else { return [0., row] };
        if blank(part) {
            // The first one is the space after what is above it. Where the note is read, more of them add nothing.
            return [0., match above {
                _ if index + 1 == self.parts.len() => row,
                above if blank(above) => note_style::BLANK,
                above => set(above.kind).after.into(),
            }];
        }
        let lead = if blank(above) {
            set(part.kind).before
        } else {
            let item = || marks(&self.text[part.at.clone()]) > 0;
            match (above.kind, part.kind) {
                (Kind::Prose, Kind::Prose) if !item() => 0,
                (Kind::Code | Kind::Fence, Kind::Code | Kind::Fence) | (Kind::Table, Kind::Table) => 0,
                (above, below) => set(above).after + set(below).before,
            }
        };
        [f32::from(lead), row]
    }

    fn height(&self, index: usize) -> f32 {
        let line = self.line(index);
        line.lead + line.rows.len() as f32 * line.row
    }

    /// The line that `at` is in.
    fn part_of(&self, at: usize) -> usize {
        self.parts.partition_point(|part| part.at.start <= at).max(1) - 1
    }
}

impl Scroll {
    fn back(&mut self, setting: &Setting, mut by: f32) {
        while self.above < by {
            by -= self.above;
            self.above = 0.;
            if self.first == 0 {
                return;
            }
            self.first -= 1;
            self.above = setting.height(self.first);
        }
        self.above -= by;
    }

    fn on(&mut self, setting: &Setting, by: f32) {
        self.above += by;
        while self.first + 1 < setting.parts.len() {
            let height = setting.height(self.first);
            if self.above < height {
                return;
            }
            self.above -= height;
            self.first += 1;
        }
    }

    fn follow(&mut self, setting: &Setting, caret: usize, height: f32) {
        let part = setting.part_of(caret);
        let line = setting.line(part);
        let row = line.row;
        let at = line.row_of(caret - line.at.start);
        let top = line.lead + at as f32 * row;
        // With the space above its first row.
        let show = if at == 0 { 0. } else { top };
        if let Want::CaretAt(y) = self.want {
            (self.first, self.above) = (part, top);
            self.back(setting, y.clamp(0., (height - row).max(0.)));
        } else if part < self.first || part == self.first && top < self.above {
            (self.first, self.above) = (part, show);
        } else {
            let mut y = -self.above;
            for index in self.first..part {
                y += setting.height(index);
                if y > height {
                    break;
                }
            }
            if y + top + row > height {
                (self.first, self.above) = (part, top + row);
                self.back(setting, height.max(row));
            }
        }
    }
}

impl Page {
    /// Lays out what shows of the text in a box of `size`, at 100%, on a board and in a tile that are
    /// `zoom` times as large.
    pub(super) fn new(shown: &Shown, look: Look, scroll: &mut Scroll, size: [f32; 2], zoom: f32, window: &Window) -> Self {
        let [width, height] = size;
        let setting = Setting { text: shown.text, parts: shown.parts, look, width, window };
        scroll.first = scroll.first.min(shown.parts.len() - 1);
        if scroll.want != Want::Nothing {
            scroll.follow(&setting, shown.caret, height);
            scroll.want = Want::Nothing;
        }
        match std::mem::take(&mut scroll.by) {
            by if by < 0. => scroll.back(&setting, -by),
            by => scroll.on(&setting, by),
        }
        let (mut lines, mut end);
        loop {
            lines = Vec::new();
            end = -scroll.above;
            for index in scroll.first..shown.parts.len() {
                if end >= height {
                    break;
                }
                let mut line = setting.line(index);
                line.y = end + line.lead;
                end = line.y + line.rows.len() as f32 * line.row;
                lines.push(line);
            }
            // Not past its end, unless it is all there.
            if end >= height - 0.01 || scroll.first == 0 && scroll.above <= 0. {
                break;
            }
            scroll.back(&setting, height - end);
        }
        let below = end > height + 0.5 || scroll.first + lines.len() < shown.parts.len();
        let above = scroll.first > 0 || scroll.above > 0.5;
        if look.middle && !above && !below {
            lines.iter_mut().for_each(|line| line.y += (height - end) / 2.);
        }
        if !look.wraps && let Some(line) = lines.first() {
            let x = line.x(shown.caret.min(line.at.len()));
            let room = width - CARET / zoom;
            scroll.left = scroll.left.clamp((x - room).max(0.), x.max(0.)).min((line.width(0) - room).max(0.));
        }
        let mut page = Self {
            look, zoom, size,
            left: scroll.left,
            lines,
            caret: None,
            lit: Vec::new(),
            composed: Vec::new(),
            more: [above, below],
            thumb: None,
            origin: Cell::default(),
        };
        page.caret = page.place(shown.caret);
        page.lit = page.boxes(&shown.selection, shown.text);
        page.composed = page.boxes(&shown.composed, shown.text);
        if (above || below) && height > 4. * look.row {
            let total = shown.text.len().max(1) as f32;
            let first = shown.parts[scroll.first].at.start as f32;
            let last = page.lines.last().map_or(0., |line| line.at.end as f32);
            let long = ((last - first) / total).clamp(0.08, 1.);
            let at = if !below { 1. } else if !above { 0. } else { first / (total - (last - first)).max(1.) };
            page.thumb = Some([at.min(1.) * (1. - long), long]);
        }
        page
    }

    /// Where its scroll bar starts and how long that is, in parts of its height.
    pub(super) fn thumb(&self) -> Option<[f32; 2]> {
        self.thumb
    }

    fn lead(&self, line: &Line, row: usize) -> f32 {
        if self.look.middle { (self.size[0] - line.width(row)) / 2. } else { -self.left }
    }

    /// The left top of the character at `at`, and how high its row is, if its line shows.
    fn place(&self, at: usize) -> Option<[f32; 3]> {
        let line = self.lines.iter().rev().find(|line| line.at.start <= at && at <= line.at.end)?;
        let row = line.row_of(at - line.at.start);
        let y = line.y + row as f32 * line.row;
        (y > -line.row && y < self.size[1]).then(|| [self.lead(line, row) + line.x(at - line.at.start), y, line.row])
    }

    fn boxes(&self, range: &Range<usize>, text: &str) -> Vec<[f32; 4]> {
        if range.is_empty() {
            return Vec::new();
        }
        self.lines.iter().filter(|line| line.at.start <= range.end && range.start <= line.at.end).flat_map(|line| {
            let within = range.start.max(line.at.start) - line.at.start..range.end.min(line.at.end) - line.at.start;
            let on = range.end > line.at.end && text[line.at.end..].starts_with(['\r', '\n']);
            line.boxes(within, on).map(|[x, y, w, h]| {
                let row = ((y - line.y) / line.row).round() as usize;
                [x + self.lead(line, row), y, w, h]
            })
        }).collect()
    }

    fn page_point(&self, at: Point<Pixels>) -> [f32; 2] {
        let at = at - self.origin.get();
        [f32::from(at.x) / self.zoom, f32::from(at.y) / self.zoom]
    }

    /// The place in the text nearest to `at` on screen.
    pub(super) fn index(&self, at: Point<Pixels>) -> usize {
        let [x, y] = self.page_point(at);
        let after = self.lines.partition_point(|line| line.y - line.lead <= y);
        let Some(line) = self.lines.get(after.max(1) - 1) else { return 0 };
        let row = (((y - line.y) / line.row).max(0.) as usize).min(line.rows.len() - 1);
        line.at.start + line.nearest(row, x - self.lead(line, row))
    }

    pub(super) fn zoom(&self) -> f32 {
        self.zoom
    }

    /// How many rows it has room for.
    pub(super) fn rows(&self) -> usize {
        (self.size[1] / self.look.row) as usize
    }

    /// Where what shows of the text ends.
    pub(super) fn tall(&self) -> f32 {
        self.lines.last().map_or(0., |line| line.y + line.rows.len() as f32 * line.row)
    }

    /// How wide its first row is.
    pub(super) fn wide(&self) -> f32 {
        self.lines.first().map_or(0., |line| line.width(0))
    }

    /// Makes its box no higher than its text.
    pub(super) fn trim(&mut self) {
        self.size[1] = self.size[1].min(self.tall());
    }

    /// Its left top on screen, until it is drawn.
    pub(super) fn put(&self, origin: Point<Pixels>) {
        self.origin.set(origin);
    }

    /// The first byte of the text that shows.
    pub(super) fn top(&self) -> usize {
        self.lines.first().map_or(0, |line| {
            let above = (-line.y / line.row).round().max(0.) as usize;
            line.at.start + line.rows[above.min(line.rows.len() - 1)].0
        })
    }

    pub(super) fn contains(&self, at: Point<Pixels>) -> bool {
        let [x, y] = self.page_point(at);
        x >= -8. && x <= self.size[0] + 8. && y >= 0. && y <= self.size[1]
    }

    /// How far `at` on screen is past its top, less than zero, or its bottom.
    pub(super) fn past(&self, at: Point<Pixels>) -> f32 {
        let [_, y] = self.page_point(at);
        y.min(0.) + (y - self.size[1]).max(0.)
    }

    /// Where the caret at `at` is on screen.
    pub(super) fn bounds(&self, at: usize) -> Option<Bounds<Pixels>> {
        let [x, y, row] = self.place(at)?;
        Some(self.on_screen([x, y, 0., row], self.origin.get()))
    }

    fn on_screen(&self, [x, y, w, h]: [f32; 4], origin: Point<Pixels>) -> Bounds<Pixels> {
        let zoom = |length: f32| px(length * self.zoom);
        Bounds::new(origin + point(zoom(x), zoom(y)), size(zoom(w), zoom(h)))
    }

    pub(super) fn paint(&self, bounds: Bounds<Pixels>, typing: bool, window: &mut Window, cx: &mut App) {
        self.origin.set(bounds.origin);
        let on_screen = |area| self.on_screen(area, bounds.origin);
        // The caret at the start of a line is half beside it.
        let mask = Bounds::new(bounds.origin - point(px(CARET), px(0.)), bounds.size + size(px(2. * CARET), px(0.)));
        window.with_content_mask(Some(ContentMask { bounds: mask }), |window| {
            for &area in self.lit.iter().filter(|_| typing) {
                window.paint_quad(fill(on_screen(area), rgb(SELECTED_TEXT)));
            }
            window.paint_layer(|window| {
                for line in &self.lines {
                    for (row, (from, to)) in zoom_text::rows(&line.text).enumerate() {
                        let y = line.y + row as f32 * line.row;
                        if y <= -line.row || y >= self.size[1] {
                            continue;
                        }
                        let glyphs = zoom_text::part(&line.text.unwrapped_layout, from, to, self.zoom);
                        let origin = on_screen([self.lead(line, row), y, 0., 0.]).origin;
                        let _ = glyphs.paint(origin, px(line.row * self.zoom), TextAlign::Left, None, &line.marks, window, cx);
                    }
                }
            });
            for &[x, y, w, h] in &self.composed {
                let line = on_screen([x, y + h, w, 0.]);
                let style = UnderlineStyle { thickness: px(1.), color: Some(rgb(INK).into()), wavy: false };
                window.paint_underline(line.origin - point(px(0.), px(2.)), line.size.width, &style);
            }
            if let Some([x, y, row]) = self.caret.filter(|_| typing) {
                // As high as text also on a blank line, which is lower.
                let high = row.max(self.look.row.min(self.size[1]));
                let at = on_screen([x, y - (high - row) / 2., 0., 0.]).origin - point(px(CARET / 2.), px(0.));
                window.paint_quad(fill(Bounds::new(at, size(px(CARET), px(high * self.zoom))), rgb(INK)));
            }
        });
        if let Some([at, long]) = self.thumb {
            let height = bounds.size.height;
            let thumb = Bounds::new(
                point(bounds.right() + px(3. * self.zoom), bounds.top() + height * at),
                size(px((2. * self.zoom).max(1.)), height * long),
            );
            window.paint_quad(fill(thumb, rgb(OUTLINE)).corner_radii(px(self.zoom)));
        }
    }
}

/// Where `go` takes the caret of a text laid out `width` wide. `goal` is how far from the left it stays
/// as it goes up and down across shorter rows.
pub(super) fn go(shown: &Shown, look: Look, width: f32, go: Go, goal: &mut Option<f32>, window: &Window) -> usize {
    let setting = Setting { text: shown.text, parts: shown.parts, look, width, window };
    let mut part = setting.part_of(shown.caret);
    let mut line = setting.line(part);
    let mut row = line.row_of(shown.caret - line.at.start);
    let (down, rows) = match go {
        Go::RowStart => return line.at.start + line.rows[row].0,
        Go::RowEnd => return line.at.start + line.row_end(row),
        Go::Up(rows) => (false, rows),
        Go::Down(rows) => (true, rows),
    };
    let x = *goal.get_or_insert_with(|| line.x(shown.caret - line.at.start));
    for _ in 0..rows {
        if down && row + 1 < line.rows.len() {
            row += 1;
        } else if down && part + 1 < setting.parts.len() {
            part += 1;
            (line, row) = (setting.line(part), 0);
        } else if down {
            return shown.text.len();
        } else if row > 0 {
            row -= 1;
        } else if part > 0 {
            part -= 1;
            line = setting.line(part);
            row = line.rows.len() - 1;
        } else {
            return 0;
        }
    }
    line.at.start + line.nearest(row, x)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use super::super::note_text::parts;
    use gpui::{Empty, WindowOptions, prelude::*};

    const LOOK: Look = Look {
        size: 13., row: 17., weight: FontWeight::NORMAL, color: INK, markdown: true, wraps: true, middle: false,
    };

    fn with_window(test: impl FnOnce(&Window) + 'static) {
        gpui_platform::headless().run(|cx| {
            settings::add_fonts(cx);
            let window = cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| Empty)).unwrap();
            window.update(cx, |_, window, _| test(window)).unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[test]
    fn every_character_of_a_line_has_one_style_whatever_its_marks_are() {
        for line in [
            "", "plain", "**bold** and `code`", "*a* **b *c* d** ~~e~~", "an **open one", "`open", "[name](https://a.b/c) after",
            "[a](b)[c](d)", "[x]", "](", "[[a](b)](c)", "$x_1$ costs $5", "**$a$ [b](c)**", "|a|**b**|`c|d`|", "| --- | :-: |",
            "\\*not\\*", "é **日本** 🙂`x`", "***", "[a **b](c) d**",
        ] {
            for table in [false, true] {
                let mut end = 0;
                for (at, _) in note_markdown::written(line, table) {
                    assert_eq!(at.start, end, "{line}");
                    assert!(line.is_char_boundary(at.end), "{line}");
                    end = at.end;
                }
                assert_eq!(end, line.len(), "{line}");
            }
        }
    }

    struct Typed {
        text: String,
        caret: usize,
        scroll: Scroll,
    }

    impl Typed {
        fn page(&mut self, size: [f32; 2], window: &Window) -> Page {
            let parts = parts(&self.text, true);
            let shown = Shown { text: &self.text, parts: &parts, caret: self.caret, selection: 0..0, composed: 0..0 };
            Page::new(&shown, LOOK, &mut self.scroll, size, 1., window)
        }

        fn go(&mut self, to: Go, goal: &mut Option<f32>, window: &Window) -> usize {
            let parts = parts(&self.text, true);
            let shown = Shown { text: &self.text, parts: &parts, caret: self.caret, selection: 0..0, composed: 0..0 };
            self.caret = go(&shown, LOOK, 200., to, goal, window);
            self.caret
        }
    }

    #[test]
    fn a_click_puts_the_caret_where_it_is_drawn_in_wrapped_rows_too() {
        with_window(|window| {
            let text = "# Title\n\nA paragraph that is long enough to take a few rows in a box this wide.\n- [ ] é 中 👩‍👩‍👧 x";
            let mut typed = Typed { text: text.into(), caret: 0, scroll: Scroll::default() };
            let page = typed.page([200., 400.], window);
            assert!(page.lines[2].rows.len() > 1);
            let mut cursor = unicode_segmentation::GraphemeCursor::new(0, text.len(), true);
            loop {
                let at = cursor.cur_cursor();
                let bounds = page.bounds(at).unwrap();
                assert_eq!(page.index(bounds.center()), at, "{:?}", &text[..at]);
                if cursor.next_boundary(text, 0).unwrap().is_none() {
                    break;
                }
            }
            // Beside the end of a row the caret stays in that row.
            let end = page.lines[2].at.start + page.lines[2].row_end(0);
            assert_eq!(page.index(page.bounds(end).unwrap().origin + point(px(500.), px(2.))), end);
        });
    }

    #[test]
    fn a_note_is_as_high_where_it_is_typed_as_where_it_is_read() {
        with_window(|window| {
            for text in [
                "One.\n\nTwo, which is long enough to go on in a second row of a box that is as narrow as this.\n\nThree.\nFour.",
                "# Top\n\nText.\n\n## Next\nText.\n\n### Last\n\n#### Least\nText.",
                "Text.\n\n- one\n- two\n\nText.\n1. one\n2. two\n\n> quote",
                "Text.\n\n---\n\nText.",
            ] {
                let mut typed = Typed { text: text.into(), caret: 0, scroll: Scroll::default() };
                let page = typed.page([200., 4000.], window);
                let last = page.lines.last().unwrap();
                let read = note_markdown::height(&note_markdown::Document::new(text).wrap(200));
                assert_eq!(last.y + last.rows.len() as f32 * last.row, read as f32, "{text}");
            }
        });
    }

    #[test]
    fn the_caret_shows_wherever_it_goes_in_a_long_note() {
        with_window(|window| {
            let text = (0..5000).map(|line| format!("line {line} of a long note, some of which wraps\n")).collect::<String>();
            let len = text.len();
            let mut typed = Typed { text, caret: 0, scroll: Scroll::default() };
            for caret in [len, len / 2, len / 2 + 300, len / 2 - 900, 0] {
                typed.caret = whole_char(&typed.text, caret, true);
                typed.scroll.want = Want::Caret;
                let page = typed.page([200., 100.], window);
                let [_, y, _] = page.caret.unwrap_or_else(|| panic!("no caret at {caret}"));
                assert!((0. ..=83.).contains(&y), "{caret}: {y}");
                assert!(page.lines.len() < 12);
                assert_eq!(page.more, [caret > 0, caret < len]);
            }
            // The wheel stops at both ends.
            for (by, more) in [(1e6, [true, false]), (-1e6, [false, true])] {
                typed.scroll.by = by;
                assert_eq!(typed.page([200., 100.], window).more, more);
            }
        });
    }

    #[test]
    fn up_and_down_go_by_rows_and_keep_their_place_across_short_ones() {
        with_window(|window| {
            let text = "A paragraph that is long enough to take rows\nx\nA paragraph that is long enough to take rows";
            let mut typed = Typed { text: text.into(), caret: 0, scroll: Scroll::default() };
            let mut goal = None;
            let end = typed.go(Go::RowEnd, &mut None, window);
            assert!(end < text.find('\n').unwrap() && text[end..].starts_with(' '));
            let downs: Vec<usize> = (0..3).map(|_| typed.go(Go::Down(1), &mut goal, window)).collect();
            assert!(downs[0] > end && downs[0] <= text.find('\n').unwrap());
            assert_eq!(downs[1], text.find("x").unwrap() + 1);
            assert!(text[downs[2]..].len() > 10 && downs[2] > downs[1] + 10, "it is as far right as it was");
            typed.go(Go::Up(3), &mut goal, window);
            assert_eq!(typed.caret, end);
            assert_eq!(typed.go(Go::Up(9), &mut goal, window), 0);
            assert_eq!(typed.go(Go::Down(99), &mut goal, window), text.len());
        });
    }
}
