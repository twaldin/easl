use super::{
    CanvasHit, PREVIEW_LINE, Tool, Viewer, ZoomText, focus,
    miniature::Pen,
    note_markdown::{self, Document, Row},
    pixels, whole_rows, xy,
};
use crate::palette::{ACCENT, ERROR, HAIRLINE, HIGHLIGHT, INK, MUTED, OUTLINE, PANEL, RAISED, STALE, TILE, rgb};
use easl_desktop::{BoardObject, Frame, GraphEdge, GraphNode, GraphSource, GraphStatus, KnowledgeGraph, Scene};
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

#[derive(Default)]
pub(super) struct GraphTiles {
    scope: Option<(u64, u64, String)>,
    tiles: HashMap<String, TileState>,
    laying_out: bool,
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
        let count = note_markdown::row_count(&rows);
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
        self.offset = (self.offset + delta).clamp(0., max);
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
        &mut self, object: &BoardObject, frame: Frame, zoom: f64, _board: &Scene, cx: &mut Context<Viewer>,
    ) -> Option<Div> {
        let body = div().relative().w(pixels(frame.w)).h(pixels(frame.h)).overflow_hidden();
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
        let placement = Placement::new(layout.graph, zoom, graph.size).map(|placement| placement.fitted(object.content_zoom));
        let panel = layout.detail.zip(detail);
        let mut prepare = None;
        let drawer = panel.map(|(panel, detail)| {
            // The edges of the tile and of the panel are 1 px at every zoom.
            let width = ((panel.w + 4.) / zoom - 22. + 1e-6).clamp(1., f64::from(u16::MAX)) as u16;
            let visible = whole_rows(panel.h - 1. - DETAIL_HEADER * zoom, PREVIEW_LINE * zoom);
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
                    let height = detail.visible as f64 * PREVIEW_LINE * zoom;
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
        let graph = match object.knowledge() {
            Some(Ok(graph)) => graph,
            Some(Err(error)) => {
                let style = pen.style(false, FontWeight::NORMAL, [11., NOTICE_HEIGHT], STALE);
                return pen.words(error.to_owned(), style, [body.x + 8., body.y], body.w - 16., 1);
            }
            None => return,
        };
        let Some(placement) = Placement::new(body, 1., graph.size) else { return };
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
                pen.line(points.collect(), size(1.4, 0.75), OUTLINE);
                let back = end[0] - 8. * (end[0] - b[0]).signum();
                pen.triangle([end, [back, end[1] - 3.], [back, end[1] + 3.]].map(place), OUTLINE);
            }
            for node in &graph.nodes {
                let frame = placement.frame(node.frame);
                let frame = Frame { w: pen.whole(frame.w), h: pen.whole(frame.h), ..frame };
                pen.rounded(frame, 6. * scale, RAISED, placement.legible().then_some(HAIRLINE));
                if !placement.legible() {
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
    fn new(room: Frame, zoom: f64, [width, height]: [f64; 2]) -> Option<Self> {
        let scale = (room.w / width).min(room.h / height).min(zoom);
        (scale > 0.).then_some(Self { scale, zoom, bounds: Frame {
            x: room.x + (room.w - width * scale) / 2.,
            y: room.y + (room.h - height * scale) / 2.,
            w: width * scale,
            h: height * scale,
        } })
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
        let badges = Badges::new(node);
        Some((index, if badges.source.is_some_and(|rect| rect.contains(p)) { Part::Source }
            else if badges.status.is_some_and(|rect| rect.contains(p)) { Part::Status }
            else { Part::Body }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part { Body, Source, Status }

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
            // Multiple edges can share a tip; an even-odd fill would erase their arrowheads.
            let mut heads = PathBuilder::fill()
                .with_style(PathStyle::Fill(FillOptions { fill_rule: FillRule::NonZero }));
            for edge in curves.edges.iter() {
                let [tail, a, b, tip] = edge.curve;
                lines.move_to(point_at(tail));
                lines.cubic_bezier_to(point_at(tip), point_at(a), point_at(b));
                let back = tip[0] - 8. * (tip[0] - b[0]).signum();
                heads.move_to(point_at(tip));
                heads.line_to(point_at([back, tip[1] - 3.]));
                heads.line_to(point_at([back, tip[1] + 3.]));
                heads.close();
            }
            if let Ok(path) = lines.build() {
                window.paint_path(path, rgb(OUTLINE));
            }
            if let Ok(path) = heads.build() {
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
    let surface = placed(frame, placement.bounds).rounded(pixels(6. * scale)).bg(rgb(RAISED))
        .border_color(rgb(if expanded { ACCENT } else { HAIRLINE }))
        .when(expanded || placement.legible(), |node| node.border_1())
        .when(node.detail.is_some(), |node| node.cursor_pointer())
        .overflow_hidden();
    if !placement.legible() {
        return surface;
    }
    let text = |text: &str| ZoomText::new(text.to_owned(), placement.zoom as f32);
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
            Part::Status => {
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
        assert_eq!(wrapped.count, long.lines().count());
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
        let placement = Placement::new(object.frame, 1., graph.size).unwrap();
        let node = placement.frame(graph.nodes[0].frame);
        let y = node.y + 16.;
        assert_eq!(placement.hit(graph, [node.x + 12., y]), Some((0, Part::Body)));
        assert_eq!(placement.hit(graph, [node.x + node.w - 100., y]), Some((0, Part::Status)));
        assert_eq!(placement.hit(graph, [node.x + node.w - 20., y]), Some((0, Part::Source)));
    }
}
