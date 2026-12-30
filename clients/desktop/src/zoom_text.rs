//! Text of a tile at the zoom that the tile is drawn at. It is shaped at the size that it has at
//! 100%, so it breaks at the same places at every zoom, and a zoom gesture shapes nothing anew.

use crate::palette::{REVEAL, SELECTED_TEXT, rgb, tint};
use gpui::{
    App, Bounds, CursorStyle, DecorationRun, Element, ElementId, GlobalElementId, HighlightStyle, Hitbox,
    HitboxBehavior, InspectorElementId, LayoutId, LineLayout, Pixels, Point, ShapedGlyph, ShapedRun,
    SharedString, Size, Style, TextAlign, TextOverflow, TextRun, TruncateFrom, WhiteSpace, Window, WrapBoundary,
    WrappedLine, WrappedLineLayout, fill, point, px, size,
};
use std::{cell::RefCell, iter, ops::Range, rc::Rc};

/// The zoom whose glyphs stand for those of `zoom`: the nearest of twelve to each doubling. Each
/// size of a glyph is drawn once and kept, so a gesture must not go through a new one every frame.
pub(crate) fn step(zoom: f32) -> f32 {
    ((zoom.log2() * 12.).round() / 12.).exp2()
}

/// `line`, shaped at 100%, as it is at `zoom`: its glyphs where they belong, in the size of a [`step`].
pub(crate) fn scaled(line: &LineLayout, zoom: f32) -> LineLayout {
    part(line, START, end(line), zoom)
}

const START: WrapBoundary = WrapBoundary { run_ix: 0, glyph_ix: 0 };

fn end(line: &LineLayout) -> WrapBoundary {
    WrapBoundary { run_ix: line.runs.len(), glyph_ix: 0 }
}

/// Where the rows of `line` begin and end. Glyphs are in the order that they are drawn in, which
/// in Hebrew and Arabic is not that of their bytes.
pub(crate) fn rows(line: &WrappedLineLayout) -> impl Iterator<Item = (WrapBoundary, WrapBoundary)> {
    let wraps = || line.wrap_boundaries.iter().copied();
    iter::once(START).chain(wraps()).zip(wraps().chain([end(&line.unwrapped_layout)]))
}

/// The glyphs of `line` from `from` up to `to`, [`scaled`]. They keep their bytes in `line`, whose
/// marks are theirs too.
pub(crate) fn part(line: &LineLayout, from: WrapBoundary, to: WrapBoundary, zoom: f32) -> LineLayout {
    let x = |at: WrapBoundary| match line.runs.get(at.run_ix) {
        _ if at == START => px(0.),
        Some(run) => run.glyphs[at.glyph_ix].position.x,
        None => line.width,
    };
    let left = point(x(from), px(0.));
    LineLayout {
        font_size: line.font_size * step(zoom),
        width: (x(to) - left.x) * zoom,
        ascent: line.ascent * zoom,
        descent: line.descent * zoom,
        runs: line.runs.iter().enumerate().take(to.run_ix + 1).skip(from.run_ix).filter_map(|(ix, run)| {
            let first = if ix == from.run_ix { from.glyph_ix } else { 0 };
            let last = if ix == to.run_ix { to.glyph_ix } else { run.glyphs.len() };
            (first < last).then(|| ShapedRun {
                font_id: run.font_id,
                glyphs: run.glyphs[first..last].iter()
                    .map(|glyph| ShapedGlyph { position: (glyph.position - left).map(|at| at * zoom), ..glyph.clone() })
                    .collect(),
            })
        }).collect(),
        len: line.len,
    }
}

/// How wide a box is at 100%, without what floating point takes off a width that text just fits.
fn at_100(width: Pixels, zoom: f32) -> Pixels {
    width / zoom + px(0.01)
}

/// Text in the style around it, whose sizes are those on screen at `zoom`.
pub(crate) struct ZoomText {
    text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    zoom: f32,
    room: Option<Pixels>,
    most: usize,
    links: Vec<Range<usize>>,
    chips: Vec<Range<usize>>,
    selected: Option<Range<usize>>,
    shown: Shown,
}

impl ZoomText {
    pub(crate) fn new(text: impl Into<SharedString>, zoom: f32) -> Self {
        Self {
            text: text.into(), highlights: Vec::new(), zoom, room: None, most: usize::MAX, links: Vec::new(), chips: Vec::new(),
            selected: None, shown: Shown::default(),
        }
    }

    pub(crate) fn highlights(mut self, highlights: Vec<(Range<usize>, HighlightStyle)>) -> Self {
        self.highlights = highlights;
        self
    }

    /// Its lines are at most `room` wide at 100%. Without it they are as wide as its box, whose
    /// sides are on whole pixels of the screen, and so can break elsewhere at another zoom.
    pub(crate) fn room(mut self, room: f32) -> Self {
        self.room = Some(px(room));
        self
    }

    /// It has at most `most` rows, the last of which ends in an ellipsis if there is more.
    pub(crate) fn rows(mut self, most: usize) -> Self {
        self.most = most;
        self
    }

    /// The pointer shows that `links` can be clicked.
    pub(crate) fn links(mut self, links: Vec<Range<usize>>) -> Self {
        self.links = links;
        self
    }

    /// Each of `chips` is drawn as a mention of something.
    pub(crate) fn chips(mut self, chips: Vec<Range<usize>>) -> Self {
        self.chips = chips;
        self
    }

    /// The user selected `selected` of it.
    pub(crate) fn selected(mut self, selected: Option<Range<usize>>) -> Self {
        self.selected = selected;
        self
    }

    /// Where its text is, once it has been drawn.
    pub(crate) fn shown(&self) -> Shown {
        self.shown.clone()
    }
}

/// What lays text out, in its sizes at 100%.
#[derive(PartialEq)]
pub(crate) struct Spec {
    text: SharedString,
    runs: Vec<TextRun>,
    size: Pixels,
    line: Pixels,
    zoom: f32,
    wraps: bool,
    /// What stands for the part of a line that has no room in its box, and where.
    cut: Option<(SharedString, TruncateFrom)>,
    most: usize,
    align: TextAlign,
    room: Option<Pixels>,
}

struct Lines {
    lines: Vec<WrappedLine>,
    runs: Vec<TextRun>,
    cut: bool,
}

impl Spec {
    /// Its lines in a box `width` wide at 100%.
    fn lines(&self, width: Option<Pixels>, window: &Window, cx: &App) -> Lines {
        let shape = |text: &SharedString, runs: &[TextRun], wrap| -> Vec<WrappedLine> {
            window.text_system().shape_text(text.clone(), self.size, runs, wrap, None).unwrap_or_default().into_vec()
        };
        let lines = shape(&self.text, &self.runs, if self.wraps { self.room.or(width) } else { None });
        if self.wraps && lines.iter().map(|line| line.wrap_boundaries().len() + 1).sum::<usize>() > self.most
            && let Some((run, width)) = self.runs.first().zip(self.room.or(width))
        {
            let mut wrapper = cx.text_system().line_wrapper(run.font.clone(), self.size);
            let (text, runs) = wrapper.truncate_wrapped_line(self.text.clone(), width, self.most, "…", &self.runs, TruncateFrom::End);
            return Lines { lines: shape(&text, &runs, Some(width)), runs: runs.into_owned(), cut: false };
        }
        if let Some(((end, from), width)) = self.cut.as_ref().zip(width)
            && let Some(run) = self.runs.first()
            && lines.iter().any(|line| line.width() > width)
        {
            let mut wrapper = cx.text_system().line_wrapper(run.font.clone(), self.size);
            let (text, runs) = wrapper.truncate_line(self.text.clone(), width, end, &self.runs, *from);
            return Lines { lines: shape(&text, &runs, None), runs: runs.into_owned(), cut: true };
        }
        Lines { lines, runs: self.runs.clone(), cut: false }
    }

    /// Its size on screen. What is cut takes all of its room, and so is cut at the same place when
    /// it is drawn there.
    fn measure(&self, width: Option<Pixels>, window: &Window, cx: &App) -> Size<Pixels> {
        let Lines { lines, cut, .. } = self.lines(width, window, cx);
        let rows: usize = lines.iter().map(|line| line.wrap_boundaries().len() + 1).sum();
        let natural = lines.iter().map(|line| line.width()).fold(px(0.), Pixels::max);
        size(
            width.filter(|_| cut).unwrap_or(natural) * self.zoom,
            window.pixel_snap(self.line * rows as f32 * self.zoom),
        )
    }
}

/// The styles of `runs`, taken in the lengths that lines have.
struct Marks<'a> {
    runs: &'a [TextRun],
    used: usize,
}

impl Marks<'_> {
    fn take(&mut self, mut len: usize) -> Vec<DecorationRun> {
        let mut marks = Vec::new();
        while len > 0 && let Some((run, rest)) = self.runs.split_first() {
            let part = len.min(run.len - self.used);
            marks.push(DecorationRun {
                len: part as u32,
                color: run.color,
                background_color: run.background_color,
                underline: run.underline,
                strikethrough: run.strikethrough,
            });
            len -= part;
            self.used += part;
            if self.used == run.len {
                (self.runs, self.used) = (rest, 0);
            }
        }
        marks
    }
}

fn paint(lines: &[WrappedLine], runs: &[TextRun], spec: &Spec, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let height = spec.line * spec.zoom;
    let mut origin = bounds.origin;
    if spec.zoom == 1. {
        for line in lines {
            let _ = line.paint_background(origin, height, spec.align, Some(bounds), window, cx);
            let _ = line.paint(origin, height, spec.align, Some(bounds), window, cx);
            origin.y += line.size(height).height;
        }
        return;
    }
    let mut marks = Marks { runs, used: 0 };
    let shown = window.content_mask().bounds;
    let width = Some(bounds.size.width);
    for line in lines {
        let marked = marks.take(line.len());
        // The line's end.
        marks.take(1);
        for (from, to) in rows(line) {
            if origin.y < shown.bottom() && origin.y + height > shown.top() {
                let row = part(&line.unwrapped_layout, from, to, spec.zoom);
                let _ = row.paint_background(origin, height, spec.align, width, &marked, window, cx);
                let _ = row.paint(origin, height, spec.align, width, &marked, window, cx);
            }
            origin.y += height;
        }
    }
}

/// Where the text of a [`ZoomText`] is on screen.
#[derive(Clone, Default)]
pub(crate) struct Shown(Rc<RefCell<Option<Laid>>>);

struct Laid {
    lines: Vec<WrappedLine>,
    origin: Point<Pixels>,
    line: Pixels,
    zoom: f32,
}

impl Shown {
    /// How high a line is.
    pub(crate) fn line_height(&self) -> Pixels {
        self.0.borrow().as_ref().map_or(px(0.), |laid| laid.line * laid.zoom)
    }

    /// The left top of the character at byte `at`.
    pub(crate) fn position(&self, mut at: usize) -> Option<Point<Pixels>> {
        let laid = self.0.borrow();
        let laid = laid.as_ref()?;
        let mut top = px(0.);
        for line in &laid.lines {
            if at <= line.len() {
                let place = line.position_for_index(at, laid.line)? + point(px(0.), top);
                return Some(laid.origin + place.map(|side| side * laid.zoom));
            }
            at -= line.len() + 1;
            top += line.size(laid.line).height;
        }
        None
    }

    /// The byte of the character under `at`.
    pub(crate) fn index(&self, at: Point<Pixels>) -> Option<usize> {
        let laid = self.0.borrow();
        let laid = laid.as_ref()?;
        let mut at = (at - laid.origin).map(|side| side / laid.zoom);
        let mut from = 0;
        if at.x < px(0.) || at.y < px(0.) {
            return None;
        }
        for line in &laid.lines {
            let height = line.size(laid.line).height;
            if at.y < height {
                return line.index_for_position(at, laid.line).ok().map(|index| from + index);
            }
            at.y -= height;
            from += line.len() + 1;
        }
        None
    }

    /// Where all of it is.
    pub(crate) fn bounds(&self) -> Option<Bounds<Pixels>> {
        let laid = self.0.borrow();
        let laid = laid.as_ref()?;
        let sides = laid.lines.iter().map(|line| line.size(laid.line))
            .fold(Size::default(), |all: Size<Pixels>, line| size(all.width.max(line.width), all.height + line.height));
        Some(Bounds::new(laid.origin, sides.map(|side| side * laid.zoom)))
    }

    /// The byte of the character nearest to `at`, of a text of `len` bytes: the end of one that shows only in
    /// part is at the end of that.
    pub(crate) fn nearest(&self, at: Point<Pixels>, len: usize) -> Option<usize> {
        let laid = self.0.borrow();
        let laid = laid.as_ref()?;
        let shown = laid.lines.iter().map(|line| line.len() + 1).sum::<usize>().saturating_sub(1);
        let mut at = (at - laid.origin).map(|side| side / laid.zoom);
        if at.y < px(0.) {
            return Some(0);
        }
        let mut from = 0;
        for line in &laid.lines {
            let height = line.size(laid.line).height;
            if at.y < height {
                let (Ok(index) | Err(index)) = line.closest_index_for_position(at, laid.line);
                return Some(if from + index == shown { len } else { from + index });
            }
            at.y -= height;
            from += line.len() + 1;
        }
        Some(len)
    }

}

impl Laid {
    /// The boxes around the characters of `range`, one for each row that has some.
    fn boxes(&self, range: &Range<usize>) -> Vec<Bounds<Pixels>> {
        let on_screen = |side: Pixels| side * self.zoom;
        let (mut boxes, mut from, mut top) = (Vec::new(), 0, px(0.));
        for line in &self.lines {
            let layout = &line.unwrapped_layout;
            let breaks = line.wrap_boundaries().iter().map(|at| layout.runs[at.run_ix].glyphs[at.glyph_ix].index);
            let mut start = 0;
            for end in breaks.chain([line.len()]) {
                let part = range.start.max(from + start)..range.end.min(from + end);
                if part.start < part.end {
                    let [left, right] = [part.start, part.end].map(|at| layout.x_for_index(at - from) - layout.x_for_index(start));
                    boxes.push(Bounds::new(
                        self.origin + point(left, top).map(on_screen), size(right - left, self.line).map(on_screen),
                    ));
                }
                (start, top) = (end, top + self.line);
            }
            from += line.len() + 1;
        }
        boxes
    }
}

impl Element for ZoomText {
    type RequestLayoutState = Rc<Spec>;
    type PrepaintState = Vec<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, _: &mut App,
    ) -> (LayoutId, Rc<Spec>) {
        let style = window.text_style();
        let (rem, zoom) = (window.rem_size(), self.zoom);
        let size = style.font_size.to_pixels(rem);
        let line = style.line_height.to_pixels(size.into(), rem);
        // The size at 100% as it was written, without what the zoom rounded off.
        let whole = |side: Pixels| px((f32::from(side) / zoom * 64.).round() / 64.);
        let mut runs = Vec::with_capacity(2 * self.highlights.len() + 1);
        let mut end = 0;
        for (range, highlight) in self.highlights.drain(..) {
            runs.push(style.to_run(range.start - end));
            runs.push(style.clone().highlight(highlight).to_run(range.len()));
            end = range.end;
        }
        runs.push(style.to_run(self.text.len() - end));
        runs.retain(|run| run.len > 0);
        let spec = Rc::new(Spec {
            text: self.text.clone(),
            runs,
            size: whole(size),
            line: whole(line),
            zoom,
            wraps: style.white_space == WhiteSpace::Normal,
            cut: style.text_overflow.map(|end| match end {
                TextOverflow::Truncate(end) => (end, TruncateFrom::End),
                TextOverflow::TruncateStart(end) => (end, TruncateFrom::Start),
                TextOverflow::TruncateMiddle(end) => (end, TruncateFrom::Middle),
            }),
            most: self.most,
            align: style.text_align,
            room: self.room,
        });
        let measured = spec.clone();
        let layout = window.request_keyed_measured_layout(Style::default(), spec.clone(), move |known, available, window, cx| {
            let width = known.width.or(match available.width {
                gpui::AvailableSpace::Definite(width) => Some(width),
                _ => None,
            });
            measured.measure(width.map(|width| at_100(width, zoom)), window, cx)
        });
        (layout, spec)
    }

    fn prepaint(
        &mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>,
        spec: &mut Rc<Spec>, window: &mut Window, cx: &mut App,
    ) -> Vec<Hitbox> {
        if self.links.is_empty() {
            return Vec::new();
        }
        let Lines { lines, .. } = spec.lines(Some(at_100(bounds.size.width, spec.zoom)), window, cx);
        let laid = Laid { lines, origin: bounds.origin, line: spec.line, zoom: spec.zoom };
        self.links.iter().flat_map(|link| laid.boxes(link))
            .map(|link| window.insert_hitbox(link, HitboxBehavior::Normal)).collect()
    }

    fn paint(
        &mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>,
        spec: &mut Rc<Spec>, links: &mut Vec<Hitbox>, window: &mut Window, cx: &mut App,
    ) {
        for link in links {
            window.set_cursor_style(CursorStyle::PointingHand, &*link);
        }
        let Lines { lines, runs, .. } = spec.lines(Some(at_100(bounds.size.width, spec.zoom)), window, cx);
        let laid = Laid { lines, origin: bounds.origin, line: spec.line, zoom: spec.zoom };
        for row in self.chips.iter().flat_map(|chip| laid.boxes(chip)) {
            let edge = px(1.);
            let row = Bounds::new(row.origin + point(edge, edge), size(row.size.width - edge * 2., row.size.height - edge * 2.));
            window.paint_quad(fill(row, tint(REVEAL, 0x38)).corner_radii(px(6.)));
        }
        for row in self.selected.iter().flat_map(|selected| laid.boxes(selected)) {
            window.paint_quad(fill(row, rgb(SELECTED_TEXT)));
        }
        // In one layer, as GPUI else looks for each glyph whether one before it is under it.
        window.paint_layer(|window| paint(&laid.lines, &runs, spec, bounds, window, cx));
        // Something else asks where the text is.
        if Rc::strong_count(&self.shown.0) > 1 {
            self.shown.0.replace(Some(laid));
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_wrapped_line_of_hebrew_has_the_same_rows_at_every_zoom() {
        gpui_platform::headless().run(|cx| {
            let system = gpui::WindowTextSystem::new(cx.text_system().clone());
            let text = SharedString::from("The שלום עולם זה משפט ארוך words");
            let run = TextRun { len: text.len(), font: gpui::font(crate::settings::ui_font()), ..TextRun::default() };
            let line = system.shape_text(text, px(12.), &[run], Some(px(80.)), None).unwrap().remove(0);
            let drawn = |layout: &LineLayout| -> Vec<_> {
                layout.runs.iter().flat_map(|run| &run.glyphs).map(|glyph| (glyph.id, glyph.index)).collect()
            };
            let whole = drawn(&line.unwrapped_layout);
            assert!(!whole.is_sorted_by_key(|(_, byte)| *byte), "the Hebrew is drawn from its last byte to its first");
            for zoom in [0.35, 0.5, 2.] {
                let rows: Vec<_> = rows(&line).map(|(from, to)| part(&line.unwrapped_layout, from, to, zoom)).collect();
                assert!(rows.len() >= 3);
                assert_eq!(rows.iter().flat_map(drawn).collect::<Vec<_>>(), whole);
                for glyphs in rows.iter().map(|row| row.runs.iter().flat_map(|run| &run.glyphs)) {
                    let places: Vec<_> = glyphs.map(|glyph| f32::from(glyph.position.x)).collect();
                    assert_eq!(places[0], 0.);
                    assert!(places.is_sorted() && places.last().unwrap() <= &(80. * zoom + 0.01), "{zoom}: {places:?}");
                }
            }
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }
}
