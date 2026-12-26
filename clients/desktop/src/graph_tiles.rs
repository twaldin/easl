use super::{
    CanvasHit, Handle, PREVIEW_LINE, Tool, Viewer, ZoomText, bodied, call_graphs::CallTiles, focus, graph_body, icons,
    miniature::Pen,
    note_markdown::{self, Document, Row},
    pixels, whole_rows, xy,
};
use crate::palette::{ACCENT, ERROR, HAIRLINE, HIGHLIGHT, INK, MUTED, OUTLINE, PANEL, RAISED, STALE, TILE, rgb};
use crate::settings;
use easl_desktop::{
    BoardObject, CODE_LINE, Frame, GraphEdge, GraphNode, GraphSource, GraphStatus, KnowledgeGraph, NAME_HEIGHT, NodeCode, Opens,
    PLACE_HEIGHT, Scene,
};
use gpui::{
    Context, Div, FillOptions, FontWeight, FillRule, MouseButton, MouseDownEvent, PathBuilder, PathStyle, SharedString,
    Window, canvas, div, point, prelude::*, px, };
use std::{collections::HashMap, sync::Arc};

const DETAIL_HEADER: f64 = 24.;
const NOTICE_HEIGHT: f64 = 24.;
const BADGE_TOP: f64 = 8.;
const BADGE_HEIGHT: f64 = 20.;
const STATUS_WIDTH: f64 = 88.;
const SOURCE_WIDTH: f64 = 76.;
const MIN_TEXT_SCALE: f64 = 0.28;
/// The least scale at which a node of a call graph shows its code and not only its name.
const MIN_CODE_SCALE: f64 = 0.55;
const OPENS: f64 = 18.;

#[derive(Default)]
pub(super) struct GraphTiles {
    scope: Option<(u64, u64, String)>,
    tiles: HashMap<String, TileState>,
    laying_out: bool,
    pub(super) calls: CallTiles,
}

struct TileState {
    rev: u64,
    detail: Option<Detail>,
    notice: Option<String>,
}

struct Detail {
    node: usize,
    rows: Option<Wrapped>,
    offset: f64,
    visible: usize,
}

struct Wrapped {
    width: u16,
    rows: Vec<Row>,
    count: usize,
}

impl Wrapped {
    fn new(text: &str, width: u16) -> Self {
        let rows = Document::graph_detail(text).wrap(width);
        let count = note_markdown::height(&rows);
        Self { width, rows, count }
    }
}

impl TileState {
    fn toggle(&mut self, node: usize) {
        self.notice = None;
        self.detail = match self.detail.take() {
            Some(detail) if detail.node == node => None,
            _ => Some(Detail { node, rows: None, offset: 0., visible: 0 }),
        };
    }
}

impl Detail {
    fn max_offset(&self) -> Option<f64> {
        let rows = self.rows.as_ref()?;
        (self.visible > 0 && rows.count > self.visible).then(|| (rows.count - self.visible) as f64)
    }

    fn scroll(&mut self, delta: f64) -> Option<bool> {
        let max = self.max_offset()?;
        let previous = self.offset as usize;
        self.offset = (self.offset + delta * PREVIEW_LINE).clamp(0., max);
        Some(previous != self.offset as usize)
    }
}

impl GraphTiles {
    pub(super) fn sync(&mut self, link: u64, scene: Option<&Scene>) {
        let same = self.scope.as_ref().zip(scene).is_some_and(|((old_link, epoch, board), scene)| {
            *old_link == link && *epoch == scene.epoch && *board == scene.board
        });
        if !same {
            self.tiles.clear();
            self.scope = scene.map(|scene| (link, scene.epoch, scene.board.clone()));
        } else if let Some(scene) = scene {
            self.tiles.retain(|id, state| scene.object(id).is_some_and(|object| object.rev == state.rev));
        }
        if let Some(scene) = scene {
            self.calls.sync(scene);
        }
    }

    fn state(&mut self, id: &str, rev: u64) -> &mut TileState {
        let state = self.tiles.entry(id.to_owned()).or_insert(TileState { rev, detail: None, notice: None });
        if state.rev != rev {
            *state = TileState { rev, detail: None, notice: None };
        }
        state
    }

    /// Scrolls the detail under `position` in the graph whose `body` is drawn at `zoom`.
    pub(super) fn scroll_at(
        &mut self, id: &str, rev: u64, delta: f64, body: Frame, zoom: f64, position: [f64; 2],
    ) -> Option<bool> {
        let tile = self.tiles.get_mut(id).filter(|tile| tile.rev == rev)?;
        let layout = BodyLayout::new(body, zoom, true, tile.notice.is_some());
        if layout.detail?.contains(position) {
            tile.detail.as_mut()?.scroll(delta / zoom)
        } else {
            None
        }
    }

    pub(super) fn scroll(&mut self, id: &str, rev: u64, delta: f64, zoom: f64) -> Option<bool> {
        self.tiles.get_mut(id).filter(|tile| tile.rev == rev)?.detail.as_mut()?.scroll(delta / zoom)
    }

    pub(super) fn paint(
        &mut self, object: &BoardObject, frame: Frame, zoom: f64, selected: bool, cx: &mut Context<Viewer>,
    ) -> Option<Div> {
        let body = div().relative().w(pixels(frame.w)).h(pixels(frame.h)).overflow_hidden();
        if let Some(calls) = object.calls() {
            let graph = calls.graph.as_ref()?;
            let placement = Placement::new(frame, zoom, graph)?.fitted(object.content_zoom);
            let picked = self.calls.node(&object.id).filter(|_| selected);
            let picked = picked.and_then(|id| graph.nodes.iter().position(|node| node.id == *id));
            let (says, color) = self.calls.header(&object.id, calls);
            let header = div().absolute().top_0().left_0().w_full().h(pixels(graph.header * zoom)).px(pixels(12. * zoom)).flex().items_center()
                .text_size(pixels(11. * zoom)).text_color(rgb(color)).child(div().truncate().child(ZoomText::new(says, zoom as f32)));
            return Some(body.child(paint_graph(graph, placement, frame, picked)).child(header));
        }
        let graph = match object.knowledge()? {
            Ok(graph) => graph,
            Err(error) => return Some(body.child(notice(error, zoom))),
        };
        let scale = zoom as f32;
        let px = |length: f32| px(length * scale);
        let text = |text: &str| ZoomText::new(text.to_owned(), scale);
        let (detail, problem) = match self.tiles.get_mut(&object.id).filter(|state| state.rev == object.rev) {
            Some(state) => (state.detail.as_mut(), state.notice.as_deref()),
            None => (None, None),
        };
        let expanded = detail.as_deref().map(|detail| detail.node);
        let layout = BodyLayout::new(frame, zoom, expanded.is_some(), problem.is_some());
        let placement = Placement::new(layout.graph, zoom, graph).map(|placement| placement.fitted(object.content_zoom));
        let panel = layout.detail.zip(detail);
        let mut prepare = None;
        let drawer = panel.map(|(panel, detail)| {
            // The edges of the tile and of the panel are 1 px at every zoom.
            let width = ((panel.w + 4.) / zoom - 22. + 1e-6).clamp(1., f64::from(u16::MAX)) as u16;
            let visible = whole_rows(panel.h - 1. - DETAIL_HEADER * zoom, zoom);
            let node = &graph.nodes[detail.node];
            let current = detail.rows.as_ref().filter(|rows| rows.width == width);
            detail.visible = if current.is_some() { visible } else { 0 };
            if current.is_none() && visible > 0 {
                prepare = node.detail.as_ref().map(|text| (detail.node, width, Arc::clone(text)));
            }
            let content = current.map_or_else(
                || div().px(px(8.)).text_size(px(11.)).text_color(rgb(MUTED)).child(text("Preparing detail…")),
                |wrapped| {
                    detail.offset = detail.offset.min(wrapped.count.saturating_sub(detail.visible) as f64);
                    let height = detail.visible as f64 * zoom;
                    note_markdown::paint(&wrapped.rows, detail.offset as usize, detail.visible, height, [scale; 2], true, None)
                },
            );
            placed(panel, frame)
                .border_1().border_color(rgb(HAIRLINE)).bg(rgb(PANEL)).overflow_hidden()
                .child(div().h(px(DETAIL_HEADER as f32)).flex().items_center().gap(px(8.)).px(px(8.))
                    .text_size(px(11.)).text_color(rgb(INK))
                    .child(div().flex_1().truncate().child(text(&node.name)))
                    .child(div().text_color(rgb(MUTED)).child(text("Close ×"))))
                .child(content)
        });
        let banner = problem.map(|problem| {
            div().absolute().bottom_0().left_0().w_full().child(notice(problem, zoom))
        });
        if let Some((node, width, text)) = prepare {
            self.prepare_detail(object, node, width, text, cx);
        }
        let id = object.id.clone();
        let rev = object.rev;
        Some(body
            .children(placement.map(|placement| paint_graph(graph, placement, frame, expanded)))
            .children(drawer)
            .children(banner)
            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                viewer.graph_press((&id, rev), (layout.detail, placement, zoom), event, window, cx);
            })))
    }

    /// Draws the graph in the picture of its tile.
    pub(super) fn draw_small(&self, object: &BoardObject, body: Frame, pen: &mut Pen<'_>) {
        if let Some(Err(error)) = object.knowledge() {
            let style = pen.style(false, FontWeight::NORMAL, [11., NOTICE_HEIGHT], STALE);
            return pen.words(error.to_owned(), style, [body.x + 8., body.y], body.w - 16., 1);
        }
        let Some(graph) = object.graph() else { return };
        let zoom = object.content_zoom;
        if let Some(calls) = object.calls() {
            let (says, color) = self.calls.header(&object.id, calls);
            let style = pen.style(false, FontWeight::NORMAL, [11. * zoom, graph.header * zoom], color);
            pen.words(says, style, [body.x + 12. * zoom, body.y], body.w - 24. * zoom, 1);
        }
        let Some(placement) = Placement::new(body, zoom, graph) else { return };
        let placement = placement.fitted(object.content_zoom);
        let size = |size: f64, least: f64| f64::from(f32::from(placement.text(size, least)));
        let phi = std::f64::consts::GOLDEN_RATIO;
        let (scale, bounds) = (placement.scale, placement.bounds);
        let place = |[x, y]: [f64; 2]| [bounds.x + x * scale, bounds.y + y * scale];
        pen.within([bounds.x, bounds.y], |pen| {
            for edge in &graph.edges {
                let [start, a, b, end] = edge.curve;
                let points = (0..=16).map(|n| {
                    let t = f64::from(n) / 16.;
                    let u = 1. - t;
                    place([0, 1].map(|d| u * u * u * start[d] + 3. * u * u * t * a[d] + 3. * u * t * t * b[d] + t * t * t * end[d]))
                        .map(|at| at as f32)
                });
                let points: Vec<_> = points.collect();
                if edge.stale {
                    for dash in points.as_chunks::<2>().0 {
                        pen.line(dash.to_vec(), size(1.4, 0.75), OUTLINE);
                    }
                } else {
                    pen.line(points, size(1.4, 0.75), OUTLINE);
                }
                let back = end[0] - 8. * (end[0] - b[0]).signum();
                pen.triangle([end, [back, end[1] - 3.], [back, end[1] + 3.]].map(place), OUTLINE);
            }
            for node in &graph.nodes {
                let frame = placement.frame(node.frame);
                let frame = Frame { w: pen.whole(frame.w), h: pen.whole(frame.h), ..frame };
                let root = node.code.as_ref().is_some_and(|code| code.root);
                pen.rounded(frame, 6. * scale, RAISED, placement.legible().then_some(if root { OUTLINE } else { HAIRLINE }));
                if !placement.legible() {
                    continue;
                }
                if let Some(code) = &node.code {
                    pen.within([frame.x, frame.y], |pen| {
                        for words in words(node, code, placement.shows_code()) {
                            let at = placement.frame(words.at);
                            let weight = if words.name { FontWeight::MEDIUM } else { FontWeight::NORMAL };
                            let style = pen.style(words.mono, weight, [size(words.size, words.least), at.h], words.color);
                            pen.words(words.text.to_owned(), style, [at.x, at.y], at.w, 1);
                        }
                        if let Some((rect, icon)) = opens(node, code, placement.shows_code()) {
                            let rect = placement.frame(rect);
                            pen.icon(&mut { rect.x }, [rect.y, rect.h], icon, rect.w, MUTED);
                        }
                    });
                    continue;
                }
                let badges = Badges::new(node);
                pen.within([frame.x, frame.y], |pen| {
                    let left = node.frame.x + 8.;
                    let right = badges.status.or(badges.source).map_or(node.frame.x + node.frame.w, |first| first.x) - 8.;
                    let y = if node.detail.is_some() { node.frame.y + BADGE_TOP } else { node.frame.y + (node.frame.h - BADGE_HEIGHT) / 2. };
                    let name = placement.frame(Frame { x: left, y, w: right - left, h: BADGE_HEIGHT });
                    let style = pen.style(false, FontWeight::NORMAL, [size(14., 9.), size(14., 9.) * phi], INK);
                    pen.words(node.name.to_string(), style, [name.x, name.y + (name.h - style.line) / 2.], name.w, 1);
                    let style = pen.style(false, FontWeight::NORMAL, [size(11., 8.), size(14., 9.)], MUTED);
                    for (n, text) in node.excerpt.iter().enumerate() {
                        let at = [frame.x + 8. * scale, frame.y + 32. * scale + n as f64 * style.line];
                        pen.words(text.to_string(), style, at, frame.w - 16. * scale, 1);
                    }
                    let sources = node.sources.len();
                    let pills = node.status.zip(badges.status).map(|(status, rect)| (rect, status.label().into(), status_color(status)));
                    let sources = badges.source.map(|rect| {
                        (rect, if sources == 1 { "Source".into() } else { format!("{sources} sources") }, ACCENT)
                    });
                    for (rect, label, color) in pills.into_iter().chain(sources) {
                        let rect = placement.frame(rect);
                        let rect = Frame { w: pen.whole(rect.w), h: pen.whole(rect.h), ..rect };
                        pen.rounded(rect, rect.h / 2., HIGHLIGHT, None);
                        let style = pen.style(false, FontWeight::NORMAL, [size(11., 8.5), rect.h], color);
                        let label = SharedString::from(label);
                        pen.runs(label.clone(), vec![(label.len(), style.font, color)], style, [rect.x, rect.y], rect.w, 1, 0.5);
                    }
                });
            }
            for edge in graph.edges.iter().filter(|_| placement.legible()) {
                let Some(label) = &edge.label else { continue };
                let label = SharedString::from(label.to_string());
                let [start, a, b, end] = edge.curve;
                let half = |d: usize| (start[d] + 3. * (a[d] + b[d]) + end[d]) / 8.;
                let looping = start[0] == end[0] + 1.;
                let most = if looping { 110. * scale } else { ((end[0] - start[0]).abs() * scale).min(150. * placement.zoom) };
                let left = (half(0) * scale - if looping { 12. * scale } else { most / 2. }).max(0.);
                let style = pen.style(false, FontWeight::NORMAL, [size(11., 8.5), size(11., 8.5) * phi], MUTED);
                let width = (pen.width(&label, style) + 8. * placement.zoom).min(most);
                let (x, y) = (bounds.x + left + (most - width) / 2., bounds.y + half(1) * scale - style.line / 2.);
                pen.rounded(Frame { x, y, w: width, h: style.line }, 2. * placement.zoom, TILE, None);
                pen.words(label, style, [x + 4. * placement.zoom, y], width - 8. * placement.zoom + 0.5, 1);
            }
        });
    }

    fn prepare_detail(&mut self, object: &BoardObject, node: usize, width: u16, text: Arc<str>, cx: &mut Context<Viewer>) {
        if self.laying_out {
            return;
        }
        self.laying_out = true;
        let scope = self.scope.clone();
        let id = object.id.clone();
        let rev = object.rev;
        let task = cx.background_executor().spawn(async move { Wrapped::new(&text, width) });
        cx.spawn(async move |viewer, cx| {
            let wrapped = task.await;
            let _ = viewer.update(cx, |viewer, cx| {
                let graphs = &mut viewer.graphs;
                graphs.laying_out = false;
                if graphs.scope == scope
                    && let Some(detail) = graphs.tiles.get_mut(&id)
                        .filter(|state| state.rev == rev)
                        .and_then(|state| state.detail.as_mut())
                        .filter(|detail| detail.node == node)
                {
                    detail.rows = Some(wrapped);
                }
                // A different visible graph may have been waiting for the worker.
                cx.notify();
            });
        }).detach();
    }
}

#[derive(Clone, Copy)]
struct BodyLayout {
    graph: Frame,
    detail: Option<Frame>,
}

impl BodyLayout {
    fn new(frame: Frame, zoom: f64, expanded: bool, notice: bool) -> Self {
        let available = (frame.h - if notice { NOTICE_HEIGHT * zoom } else { 0. }).max(0.);
        let drawer = if expanded { (available * 0.62).max(44. * zoom).min(available) } else { 0. };
        let graph = Frame { h: available - drawer, ..frame };
        let detail = expanded.then_some(Frame {
            x: frame.x + 1., y: frame.y + graph.h, w: frame.w - 2., h: drawer,
        });
        Self { graph, detail }
    }
}

#[derive(Clone, Copy)]
struct Placement {
    /// How large the graph is, on a tile drawn at `zoom`.
    scale: f64,
    zoom: f64,
    bounds: Frame,
}

impl Placement {
    fn new(room: Frame, zoom: f64, graph: &KnowledgeGraph) -> Option<Self> {
        let (scale, bounds) = graph.placed(room, zoom);
        (scale > 0.).then_some(Self { scale, zoom, bounds })
    }

    /// A graph that already fills its tile gets no larger with the tile's content zoom, so its text
    /// must not either.
    fn fitted(mut self, content_zoom: f64) -> Self {
        self.zoom = self.scale.max(self.zoom / content_zoom.max(1.));
        self
    }

    fn frame(self, frame: Frame) -> Frame {
        Frame {
            x: self.bounds.x + frame.x * self.scale,
            y: self.bounds.y + frame.y * self.scale,
            w: frame.w * self.scale,
            h: frame.h * self.scale,
        }
    }

    /// Whether the graph shows text.
    fn legible(self) -> bool {
        self.scale >= MIN_TEXT_SCALE * self.zoom
    }

    fn shows_code(self) -> bool {
        self.scale >= MIN_CODE_SCALE * self.zoom
    }

    /// The size of text that has `size` in the graph and at least `least` at 100%.
    fn text(self, size: f64, least: f64) -> gpui::Pixels {
        pixels((size * self.scale).max(least * self.zoom))
    }

    fn hit(self, graph: &KnowledgeGraph, position: [f64; 2]) -> Option<(usize, Part)> {
        let p = [(position[0] - self.bounds.x) / self.scale, (position[1] - self.bounds.y) / self.scale];
        let (index, node) = graph.nodes.iter().enumerate().find(|(_, node)| node.frame.contains(p))?;
        if !self.legible() {
            return Some((index, Part::Body));
        }
        if let Some(code) = &node.code {
            let opens = opens(node, code, self.shows_code()).is_some_and(|(rect, _)| rect.contains(p));
            return Some((index, if opens { Part::Opens } else { Part::Body }));
        }
        let badges = Badges::new(node);
        Some((index, if badges.source.is_some_and(|rect| rect.contains(p)) { Part::Source }
            else if badges.status.is_some_and(|rect| rect.contains(p)) { Part::Status }
            else { Part::Body }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part { Body, Source, Status, Opens }

struct Badges {
    status: Option<Frame>,
    source: Option<Frame>,
}

impl Badges {
    fn new(node: &GraphNode) -> Self {
        let frame = node.frame;
        let mut right = frame.x + frame.w - 8.;
        let y = if node.detail.is_some() { frame.y + BADGE_TOP } else { frame.y + (frame.h - BADGE_HEIGHT) / 2. };
        let mut badge = |w| {
            let frame = Frame { x: right - w, y, w, h: BADGE_HEIGHT };
            right -= w + 4.;
            frame
        };
        let source = (!node.sources.is_empty()).then(|| badge(SOURCE_WIDTH));
        let status = node.status.map(|_| badge(STATUS_WIDTH));
        Self { status, source }
    }
}

/// A line of what a node of a call graph shows, in the graph's own units.
struct Words<'a> {
    text: &'a str,
    at: Frame,
    size: f64,
    least: f64,
    color: u32,
    mono: bool,
    name: bool,
}

fn words<'a>(node: &'a GraphNode, code: &'a NodeCode, whole: bool) -> impl Iterator<Item = Words<'a>> {
    let Frame { x, y, w, h } = node.frame;
    let (left, room) = (x + 8., w - 16.);
    let line = move |text, x, y, w, h| Words { text, at: Frame { x, y, w, h }, size: 11., least: 8., color: MUTED, mono: false, name: false };
    let badge = opens(node, code, whole).map_or(0., |(sign, _)| sign.w + 4.);
    let stale = if code.stale { 32. } else { 0. };
    let (top, tall) = if whole { (y + 8., NAME_HEIGHT) } else { (y, h) };
    let name = Words {
        size: 13., least: if whole { 9. } else { 11. }, color: if code.stale { MUTED } else { INK }, name: true,
        ..line(node.name.as_str(), left, top, room - badge - stale, tall)
    };
    let stale = code.stale.then(|| Words { color: STALE, ..line("stale", left + room - badge - stale + 2., top, stale - 2., tall) });
    let place = whole.then(|| line(&code.place, left, y + 8. + NAME_HEIGHT, room, PLACE_HEIGHT));
    let top = y + CODE_TOP;
    let lines = code.lines.iter().take(if whole { usize::MAX } else { 0 }).enumerate().flat_map(move |(n, (number, text))| {
        let top = top + n as f64 * CODE_LINE;
        [
            Words { mono: true, ..line(number.as_str(), left, top, 32., CODE_LINE) },
            Words { mono: true, color: INK, ..line(text.as_str(), left + 36., top, room - 36., CODE_LINE) },
        ]
    });
    [Some(name), stale, place].into_iter().flatten().chain(lines)
}

/// How far under the top of a node its first line of code is.
const CODE_TOP: f64 = 8. + NAME_HEIGHT + PLACE_HEIGHT + 4.;

/// The sign that shows or hides what is behind a node of a call graph. Beside a name alone it is larger.
fn opens(node: &GraphNode, code: &NodeCode, whole: bool) -> Option<(Frame, icons::Icon)> {
    let Frame { x, y, w, h } = node.frame;
    let (side, top) = if whole { (OPENS, 8.) } else { (2. * OPENS, (h - 2. * OPENS) / 2.) };
    let rect = Frame { x: x + w - 8. - side, y: y + top, w: side, h: side };
    Some((rect, match code.opens? { Opens::More => icons::PLUS, Opens::Less => icons::MINUS }))
}

fn placed(frame: Frame, parent: Frame) -> Div {
    div().absolute().left(pixels(frame.x - parent.x)).top(pixels(frame.y - parent.y))
        .w(pixels(frame.w)).h(pixels(frame.h))
}

fn notice(message: &str, zoom: f64) -> Div {
    div().h(pixels(NOTICE_HEIGHT * zoom)).px(pixels(8. * zoom)).flex().items_center().bg(rgb(PANEL))
        .text_size(pixels(11. * zoom)).text_color(rgb(STALE))
        .child(div().truncate().child(ZoomText::new(message.to_owned(), zoom as f32)))
}

fn paint_graph(graph: &Arc<KnowledgeGraph>, placement: Placement, body: Frame, expanded: Option<usize>) -> Div {
    let scale = placement.scale;
    let mut surface = placed(placement.bounds, body);
    if !graph.edges.is_empty() {
        let curves = Arc::clone(graph);
        surface = surface.child(canvas(|_, _, _| (), move |bounds, (), window, _| {
            let point_at = |[x, y]: [f64; 2]| point(bounds.origin.x + pixels(x * scale), bounds.origin.y + pixels(y * scale));
            let mut lines = PathBuilder::stroke(placement.text(1.4, 0.75));
            let mut dashes = PathBuilder::stroke(placement.text(1.4, 0.75)).dash_array(&[placement.text(5., 2.), placement.text(4., 2.)]);
            // Multiple edges can share a tip; an even-odd fill would erase their arrowheads.
            let mut heads = PathBuilder::fill()
                .with_style(PathStyle::Fill(FillOptions { fill_rule: FillRule::NonZero }));
            for edge in curves.edges.iter() {
                let [tail, a, b, tip] = edge.curve;
                let lines = if edge.stale { &mut dashes } else { &mut lines };
                lines.move_to(point_at(tail));
                lines.cubic_bezier_to(point_at(tip), point_at(a), point_at(b));
                let back = tip[0] - 8. * (tip[0] - b[0]).signum();
                heads.move_to(point_at(tip));
                heads.line_to(point_at([back, tip[1] - 3.]));
                heads.line_to(point_at([back, tip[1] + 3.]));
                heads.close();
            }
            for path in [lines, dashes, heads].into_iter().filter_map(|path| path.build().ok()) {
                window.paint_path(path, rgb(OUTLINE));
            }
        }).absolute().top_0().left_0().size_full());
    }
    surface = surface.children(graph.nodes.iter().enumerate().map(|(index, node)| {
        paint_node(node, placement, expanded == Some(index))
    }));
    if placement.legible() {
        surface = surface.children(graph.edges.iter().filter_map(|edge| edge_label(edge, placement)));
    }
    surface
}

fn edge_label(edge: &GraphEdge, placement: Placement) -> Option<Div> {
    let label = edge.label.as_deref()?;
    let [start, a, b, end] = edge.curve;
    let half = |d: usize| (start[d] + 3. * (a[d] + b[d]) + end[d]) / 8.;
    let (scale, zoom) = (placement.scale, placement.zoom);
    let looping = start[0] == end[0] + 1.;
    let width = if looping { 110. * scale } else { ((end[0] - start[0]).abs() * scale).min(150. * zoom) };
    let left = half(0) * scale - if looping { 12. * scale } else { width / 2. };
    Some(div().absolute()
        .left(pixels(left.max(0.)))
        .top(pixels(half(1) * scale - 8. * zoom))
        .w(pixels(width))
        .h(pixels(16. * zoom)).flex().justify_center().items_center()
        .text_size(placement.text(11., 8.5))
        .child(div().px(pixels(4. * zoom)).rounded(pixels(2. * zoom)).bg(rgb(TILE)).text_color(rgb(MUTED)).truncate()
            .child(ZoomText::new(label.to_owned(), zoom as f32))))
}

fn status_color(status: GraphStatus) -> u32 {
    match status {
        GraphStatus::Taught | GraphStatus::Practiced | GraphStatus::Ok => ACCENT,
        GraphStatus::Retained => INK,
        GraphStatus::Weak | GraphStatus::Warn => STALE,
        GraphStatus::Error => ERROR,
        GraphStatus::Pending | GraphStatus::Unknown => MUTED,
    }
}

fn paint_node(node: &GraphNode, placement: Placement, expanded: bool) -> Div {
    let scale = placement.scale;
    let frame = placement.frame(node.frame);
    let root = node.code.as_ref().is_some_and(|code| code.root);
    let surface = placed(frame, placement.bounds).rounded(pixels(6. * scale)).bg(rgb(RAISED))
        .border_color(rgb(if expanded { ACCENT } else if root { OUTLINE } else { HAIRLINE }))
        .when(expanded || placement.legible(), |node| node.border_1())
        .when(node.detail.is_some(), |node| node.cursor_pointer())
        .overflow_hidden();
    if !placement.legible() {
        return surface;
    }
    let text = |text: &str| ZoomText::new(text.to_owned(), placement.zoom as f32);
    // The border takes a pixel of the room that its contents have.
    let inside = Frame { x: frame.x + 1., y: frame.y + 1., ..frame };
    if let Some(code) = &node.code {
        let words = words(node, code, placement.shows_code()).map(|words| {
            placed(placement.frame(words.at), inside).flex().items_center().text_color(rgb(words.color))
                .text_size(placement.text(words.size, words.least))
                .when(words.mono, |line| line.font_family(settings::mono()))
                .when(words.name, |line| line.font_weight(FontWeight::MEDIUM))
                .child(div().truncate().child(text(words.text)))
        });
        let opens = opens(node, code, placement.shows_code()).map(|(rect, icon)| {
            placed(placement.frame(rect), inside).cursor_pointer().child(icon.draw(pixels(rect.w * scale), MUTED))
        });
        return surface.children(words).children(opens);
    }
    let badges = Badges::new(node);
    let left = node.frame.x + 8.;
    let right = badges.status.or(badges.source).map_or(node.frame.x + node.frame.w, |first| first.x) - 8.;
    let y = if node.detail.is_some() { node.frame.y + BADGE_TOP } else { node.frame.y + (node.frame.h - BADGE_HEIGHT) / 2. };
    let name = placement.frame(Frame { x: left, y, w: right - left, h: BADGE_HEIGHT });
    let content = placed(name, frame).flex().items_center().text_color(rgb(INK))
        .text_size(placement.text(14., 9.)).child(div().truncate().child(text(&node.name)));
    let excerpt = div().absolute().left(pixels(8. * scale)).right(pixels(8. * scale)).top(pixels(32. * scale))
        .text_size(placement.text(11., 8.)).line_height(placement.text(14., 9.))
        .text_color(rgb(MUTED)).children(node.excerpt.iter().map(|line| div().truncate().child(text(line))));
    let status = node.status.zip(badges.status).map(|(status, rect)| {
        pill(placement.frame(rect), frame, status.label().into(), status_color(status), placement)
    });
    let source = badges.source.map(|rect| {
        let count = node.sources.len();
        let label = if count == 1 { "Source".into() } else { format!("{count} sources") };
        pill(placement.frame(rect), frame, label, ACCENT, placement).cursor_pointer()
    });
    surface.child(content).child(excerpt).children(status).children(source)
}

fn pill(frame: Frame, parent: Frame, label: String, color: u32, placement: Placement) -> Div {
    placed(frame, parent).rounded(pixels(frame.h / 2.)).bg(rgb(HIGHLIGHT))
        .flex().items_center().justify_center().text_size(placement.text(11., 8.5))
        .text_color(rgb(color)).child(div().truncate().child(ZoomText::new(label, placement.zoom as f32)))
}

fn source_problem(source: &GraphSource, scene: &Scene) -> String {
    if let Some(board) = source.board.as_deref().filter(|board| *board != scene.board) {
        format!("Source unavailable: on another board ({board})")
    } else if let Some(tile) = &source.tile {
        format!("Source unavailable: no terminal tile {tile} on this board")
    } else if let Some(session) = &source.session {
        format!("Source unavailable: no terminal for session {session} on this board")
    } else if let Some(message) = &source.message {
        format!("Source unavailable: message {message} doesn't name a terminal")
    } else {
        "Source unavailable on this board".into()
    }
}

impl Viewer {
    /// The node of a call graph at `at`, its tile, and whether its sign is there.
    pub(super) fn node_at(&self, at: gpui::Point<gpui::Pixels>, window: &Window) -> Option<(String, Arc<str>, bool)> {
        let (scene, zoom, position) = (self.scene.as_ref()?, self.camera.zoom(), xy(at));
        let members = self.active_group(scene).map(BoardObject::members);
        let object = Self::object_at(scene, self.camera, CanvasHit::Select { shapes: false }, self.edits.preview(), position, members)?;
        let graph = object.calls()?.graph.as_ref().filter(|_| self.content_hit(&object.id, at, window))?;
        let frame = self.camera.screen_frame(object.frame);
        if !bodied(frame, zoom) || self.selection.single() == Some(&object.id) && self.edit_scene().is_some() && Handle::at(frame, position).is_some() {
            return None;
        }
        let (index, part) = Placement::new(graph_body(frame, zoom), zoom * object.content_zoom, graph)?
            .fitted(object.content_zoom).hit(graph, position)?;
        Some((object.id.clone(), graph.nodes[index].id.clone(), part == Part::Opens))
    }

    /// The function in the call graph `object` at `at` on screen, the line of it there if it is on one, and where
    /// on screen that is.
    pub(super) fn code_node<'a>(&self, object: &'a BoardObject, at: [f64; 2]) -> Option<(&'a NodeCode, Option<usize>, Frame)> {
        let graph = object.calls()?.graph.as_ref()?;
        let (frame, zoom) = (self.camera.screen_frame(object.frame), self.camera.zoom());
        let body = graph_body(frame, zoom);
        if !bodied(frame, zoom) || !body.contains(at) {
            return None;
        }
        let placement = Placement::new(body, zoom * object.content_zoom, graph)?.fitted(object.content_zoom);
        let node = &graph.nodes[placement.hit(graph, at)?.0];
        let code = node.code.as_ref()?;
        let shown = placement.frame(node.frame);
        let tall = CODE_LINE * placement.scale;
        let top = shown.y + CODE_TOP * placement.scale;
        let row = ((at[1] - top) / tall).floor();
        let line = (placement.shows_code() && row >= 0.).then(|| code.lines.get(row as usize)).flatten()
            .and_then(|(number, _)| number.trim().parse().ok());
        Some((code, line, if line.is_some() { Frame { y: top + row * tall, h: tall, ..shown } } else { shown }))
    }

    /// Picks the node of a call graph at `at`, or none if there is none.
    pub(super) fn point_at_node(&mut self, at: gpui::Point<gpui::Pixels>, window: &Window) {
        let node = self.node_at(at, window).map(|(tile, node, _)| (tile, node));
        self.pick_node(node);
    }

    /// A press on a node of a call graph picks it, one on its sign shows or hides what is behind it, and a second
    /// one opens its code. The press that only picks it goes on to the tile, which it may move.
    pub(super) fn node_press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((tile, node, opens)) = self.node_at(event.position, window).filter(|_| !event.modifiers.shift) else {
            self.pick_node(None);
            return false;
        };
        let known = self.selection.single() == Some(&tile);
        if opens {
            self.leave_tile(window, cx);
            self.selection.select(&tile);
            self.pick_node(Some((tile, node)));
            self.turn_node(cx);
            return true;
        }
        self.pick_node(Some((tile, node)));
        known && self.double_clicks(event) && self.open_node(window, cx)
    }

    fn graph_press(
        &mut self,
        (id, rev): (&str, u64),
        (drawer, placement, zoom): (Option<Frame>, Option<Placement>, f64),
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = xy(event.position);
        let viewport = self.viewport(window);
        if self.tool != Tool::Select || self.space_down || self.drag.is_some()
            || event.click_count != 1 || event.modifiers.shift || !viewport.contains(position)
            || self.dialogs().into_iter().any(|open| open)
        {
            return;
        }
        let Some(scene) = self.scene.as_ref() else { return };
        let Some(object) = Self::object_at(scene, self.camera, CanvasHit::Select { shapes: false }, self.edits.preview(), position, self.active_group(scene).map(BoardObject::members))
            .filter(|object| object.id == id && object.rev == rev) else { return };
        let Some(Ok(graph)) = object.knowledge() else { return };
        if let Some(panel) = drawer.filter(|panel| panel.contains(position)) {
            if position[1] < panel.y + DETAIL_HEADER * zoom && position[0] >= panel.x + panel.w - 56. * zoom {
                self.graphs.state(id, rev).detail = None;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        let Some((index, part)) = placement.and_then(|placement| placement.hit(graph, position)) else { return };
        let node = &graph.nodes[index];
        match part {
            Part::Body if node.detail.is_some() => {
                self.terminals.blur();
                self.browsers.blur();
                self.keyboard.focus(window, cx);
                self.graphs.state(id, rev).toggle(index);
            }
            Part::Body => return,
            Part::Status | Part::Opens => {
                cx.stop_propagation();
                return;
            }
            Part::Source => {
                let target = node.sources.iter().find_map(|source| source.target(scene));
                let state = self.graphs.state(id, rev);
                if let Some(target) = target {
                    let frame = self.edits.preview().map_or(target.frame, |moved| moved.shown(target, target.frame));
                    state.notice = None;
                    focus(&mut self.camera, frame, viewport);
                    self.selection.select(&target.id);
                    self.browsers.blur();
                    let id = target.id.clone();
                    self.type_in_terminal(id);
                    self.keyboard.focus(window, cx);
                    self.reconcile_group_selection();
                } else {
                    state.notice = node.sources.first().map(|source| source_problem(source, scene));
                }
            }
        }
        self.release_composer();
        cx.stop_propagation();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_drawer_scrolls_and_a_new_or_reopened_node_starts_at_the_top() {
        let mut tile = TileState { rev: 1, detail: None, notice: None };
        tile.toggle(0);
        let long = format!("{}LAST-LINE-8192", "x\n".repeat((8192 - "LAST-LINE-8192".len()) / 2));
        let wrapped = Wrapped::new(&long, 320);
        assert!(wrapped.rows.last().is_some_and(|row| !row.is_footer()));
        assert_eq!(wrapped.count, long.lines().count() * 17);
        let count = wrapped.count;
        let detail = tile.detail.as_mut().unwrap();
        detail.rows = Some(wrapped);
        detail.visible = 7;
        assert_eq!(detail.scroll(10_000.), Some(true));
        assert_eq!(detail.offset as usize + detail.visible, count);
        assert_eq!(detail.scroll(3.), Some(false));

        tile.toggle(1);
        let detail = tile.detail.as_ref().unwrap();
        assert_eq!((detail.node, detail.offset), (1, 0.));
        tile.toggle(1);
        assert!(tile.detail.is_none());
        tile.toggle(0);
        assert_eq!(tile.detail.as_ref().unwrap().offset, 0.);
    }

    #[test]
    fn the_status_and_source_chips_are_not_body_controls() {
        let object: BoardObject = serde_json::from_str(r#"{
            "id":"graph","type":"diagram","z":0,"rev":1,"frame":{"x":0,"y":0,"w":740,"h":420},
            "props":{"kind":"graph","knowledge":{"nodes":[{
                "id":"a","name":"Premise","detail":"Some detail","status":"taught",
                "sources":[{"tile":"terminal"}]
            }]}}
        }"#).unwrap();
        let graph = object.knowledge().unwrap().unwrap();
        let placement = Placement::new(object.frame, 1., graph).unwrap();
        let node = placement.frame(graph.nodes[0].frame);
        let y = node.y + 16.;
        assert_eq!(placement.hit(graph, [node.x + 12., y]), Some((0, Part::Body)));
        assert_eq!(placement.hit(graph, [node.x + node.w - 100., y]), Some((0, Part::Status)));
        assert_eq!(placement.hit(graph, [node.x + node.w - 20., y]), Some((0, Part::Source)));
    }
}
