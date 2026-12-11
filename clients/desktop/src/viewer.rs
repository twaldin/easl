use crate::palette::{
    ACCENT, BOARD, ERROR, ERROR_SURFACE, FOCUS_RING, HAIRLINE, HIGHLIGHT, INK, MUTED, OUTLINE,
    PANEL, RAISED, STALE, TILE,
};
use crate::{Launch, Source};
use easl_desktop::{
    Ask, AskContext, BoardObject, BoardUpdate, Camera, Follower, Frame, Kind, Scene,
    TransportError, read_reply,
};
use gpui::{
    App, Bounds, Canvas, Context, Corners, Div, Edges, Entity, FocusHandle, MouseButton, Pixels,
    Point, Render, ScrollHandle, Subscription, Task, Window, div, prelude::*, px, rgb,
};
use std::path::{Path, PathBuf};

const FOOTER: f64 = 44.;
const DRAWER_WIDTH: f64 = 300.;
/// A tile header's height in screen pixels: the height of a tile's title bar on macOS.
const TILE_HEADER: f64 = 26.;
/// The space above a tile's preview, and the height of its one line, in screen pixels.
const PREVIEW_GAP: f64 = 6.;
const PREVIEW_LINE: f64 = 16.;
/// The least height that holds a tile's header and its whole preview line inside its 1 px edge.
/// A shorter tile leaves the preview out rather than show part of it.
const PREVIEW_HEIGHT: f64 = 1. + TILE_HEADER + PREVIEW_GAP + PREVIEW_LINE + 1.;
const ZOOM_SCROLL_STEP: f64 = 48.;

pub(crate) struct Viewer {
    scene: Option<Scene>,
    availability: Availability,
    live: Option<Follower>,
    updates: Option<Task<()>>,
    camera: Camera,
    selection: Option<String>,
    drawer: bool,
    drawer_cursor: Option<String>,
    drawer_scroll: ScrollHandle,
    keyboard: FocusHandle,
    space_down: bool,
    drag: Option<[f64; 2]>,
    zoom_scroll: f64,
    _activation: Subscription,
}

enum Availability {
    Connecting,
    Captured,
    Live,
    Closed,
    Unavailable(String),
    Disconnected(String),
    Failed(String),
}

impl Availability {
    fn badge(&self, scene: Option<&Scene>) -> (&'static str, u32) {
        match self {
            Self::Connecting if scene.is_some() => ("Stale: reconnecting…", STALE),
            Self::Connecting => ("Opening…", INK),
            Self::Captured if scene.is_some_and(|scene| scene.closed) => {
                ("Captured snapshot (host closed board)", INK)
            }
            Self::Captured => ("Captured snapshot", INK),
            Self::Live => ("Live", INK),
            Self::Closed if scene.is_none() => ("Board closed", STALE),
            Self::Closed => ("Stale: board closed", STALE),
            Self::Unavailable(_) if scene.is_some() => {
                ("Stale: board unavailable · R: Retry", STALE)
            }
            Self::Unavailable(_) => ("Board unavailable · R: Retry", STALE),
            Self::Disconnected(_) if scene.is_none() => ("Disconnected · R: Retry", STALE),
            Self::Disconnected(_) => ("Stale: disconnected · R: Retry", STALE),
            Self::Failed(_) => ("No board loaded", ERROR),
        }
    }
}

pub(crate) fn open(launch: Launch, window: &mut Window, cx: &mut App) -> Entity<Viewer> {
    cx.new(|cx: &mut Context<Viewer>| {
        let keyboard = cx.focus_handle();
        keyboard.focus(window, cx);
        let activation = cx.observe_window_activation(window, |viewer, window, _| {
            if !window.is_window_active() {
                viewer.space_down = false;
                viewer.drag = None;
                viewer.zoom_scroll = 0.;
            }
        });
        let mut viewer = Viewer {
            scene: None,
            availability: Availability::Connecting,
            live: None,
            updates: None,
            camera: Camera::default(),
            selection: None,
            drawer: false,
            drawer_cursor: None,
            drawer_scroll: ScrollHandle::new(),
            keyboard,
            space_down: false,
            drag: None,
            zoom_scroll: 0.,
            _activation: activation,
        };
        match launch.source {
            Source::Live(link) => {
                viewer.live = Some(Follower::new(link, launch.board));
                viewer.connect(window, cx);
            }
            Source::Reply(path) => {
                viewer.updates = Some(Viewer::load_capture(path, launch.board, window, cx));
            }
        }
        viewer
    })
}

fn xy(point: Point<Pixels>) -> [f64; 2] {
    [point.x.into(), point.y.into()]
}

fn drawer_width(window_w: f64) -> f64 {
    DRAWER_WIDTH.min(window_w)
}

/// The board's part of the window: above the footer and left of an open drawer.
fn canvas(width: f64, height: f64, drawer: bool) -> Frame {
    Frame {
        x: 0.,
        y: 0.,
        w: width - if drawer { drawer_width(width) } else { 0. },
        h: (height - FOOTER).max(0.),
    }
}

fn paints_in(camera: Camera, viewport: Frame) -> impl Fn(Frame) -> bool {
    // Pad in screen pixels before inverting the camera, so the margin does not shrink with zoom.
    let pad = 8.;
    let [left, top] = camera
        .world([viewport.x - pad, viewport.y - pad])
        .map(f64::next_down);
    let [right, bottom] = camera
        .world([viewport.x + viewport.w + pad, viewport.y + viewport.h + pad])
        .map(f64::next_up);
    let nonempty = viewport.w > 0. && viewport.h > 0.;
    move |frame| {
        nonempty
            && frame.x <= right
            && frame.x + frame.w >= left
            && frame.y <= bottom
            && frame.y + frame.h >= top
    }
}

fn center(frame: Frame) -> [f64; 2] {
    [frame.x + frame.w / 2., frame.y + frame.h / 2.]
}

fn drawer_hint(drawer: bool, has_asks: bool) -> Option<&'static str> {
    drawer.then_some(if has_asks {
        "Esc: Close drawer   ·   ↑/↓: Move   ·   Enter: Select"
    } else {
        "Esc: Close drawer"
    })
}

fn ask_index(asks: &[Ask], id: Option<&str>) -> Option<usize> {
    let id = id?;
    asks.iter().position(|ask| ask.id == id)
}

/// The drawer row to highlight: the cursor's ask, else `row` clamped to the list.
fn drawer_index(asks: &[Ask], cursor: Option<&str>, row: usize) -> Option<usize> {
    ask_index(asks, cursor).or_else(|| Some(row.min(asks.len().checked_sub(1)?)))
}

fn step_ask(asks: &[Ask], from: Option<&str>, previous: bool) -> Option<usize> {
    let count = asks.len();
    if count == 0 {
        return None;
    }
    Some(match (ask_index(asks, from), previous) {
        (None | Some(0), true) => count - 1,
        (Some(index), true) => index - 1,
        (None, false) => 0,
        (Some(index), false) => (index + 1) % count,
    })
}

fn select_ask(ask: &Ask, selection: &mut Option<String>, camera: &mut Camera, viewport: Frame) {
    if selection.as_ref() != Some(&ask.id) {
        *selection = Some(ask.id.clone());
    }
    if let Some(frame) = ask.frame {
        camera.center_on(frame, viewport);
    }
}

/// The viewer's shortcuts are bare keys, and Shift only reverses `n`: a chord such as Ctrl+N,
/// Alt+R, Cmd+Q or Shift+Q is not one of them.
fn shortcut(keystroke: &gpui::Keystroke) -> Option<&str> {
    let gpui::Modifiers {
        control,
        alt,
        shift,
        platform,
        ..
    } = keystroke.modifiers;
    let key = keystroke.key.as_str();
    (!control && !alt && !platform && (!shift || key == "n")).then_some(key)
}

fn pixels(value: f64) -> Pixels {
    px(value as f32)
}

/// Whether a card is large enough on screen to show its title: from 50%, at least 64 × 20 px.
fn titled(frame: Frame, zoom: f64) -> bool {
    zoom >= 0.5 && frame.w >= 64. && frame.h >= 20.
}

/// A card's corner radius on screen. A tile without its title is square: macOS scales a tile's
/// 8 pt corner with the board, to 2 px at 25%.
fn radius(frame: Frame, group: bool, zoom: f64) -> f64 {
    let corner: f64 = if group {
        10.
    } else if titled(frame, zoom) {
        8.
    } else {
        0.
    };
    corner.min(frame.w.min(frame.h) / 2.)
}

fn in_card(frame: Frame, group: bool, zoom: f64, [x, y]: [f64; 2]) -> bool {
    if !frame.contains([x, y]) {
        return false;
    }
    let r = radius(frame, group, zoom);
    let dx = r - (x - frame.x).min(frame.x + frame.w - x).min(r);
    let dy = r - (y - frame.y).min(frame.y + frame.h - y).min(r);
    dx * dx + dy * dy <= r * r
}

/// The color of a group's or tile's 1 px edge.
///
/// A group always shows its frame, as on macOS. A titled tile has a separator as quiet as the
/// macOS one, since its title already marks it. A tile without its title has only its edge to
/// show that it is there to select, so that edge clears 3:1 against all it can sit on: the board,
/// a group, or a tile it overlaps, which shares its gray.
fn edge(group: bool, titled: bool) -> u32 {
    if group || !titled { OUTLINE } else { HAIRLINE }
}

/// The device pixel boundary that GPUI rounds a logical coordinate to at `scale`: the nearest,
/// with halves toward zero.
fn device_pixel(logical: f32, scale: f32) -> f32 {
    let device = logical * scale;
    (device.abs() - 0.5).ceil().copysign(device)
}

/// What an opaque rectangle of a titled tile's surface shows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Surface {
    Header,
    Body,
    Edge,
}

/// Where a titled tile's surface lies at display `scale`, for the tile's logical `[left, top,
/// right, bottom]` and corner `radius`, all as device pixel `[left, top, right, bottom]`: a quad
/// for each corner, top left, top right, bottom left, then bottom right, and the opaque
/// rectangles painted over them. Without its edge, as under a selected tile's ring, the header
/// band and the body reach the tile's sides, and each edge is empty.
///
/// GPUI rounds each side of a rectangle to the nearest device pixel, so at a fractional scale a
/// 1 px strip can cover one device pixel or two. GPUI's own 1 px border is the same whole number
/// of device pixels on every side of a quad, and so is each edge here.
fn surface(
    [left, top, right, bottom]: [f32; 4],
    radius: f32,
    scale: f32,
    edged: bool,
) -> ([[f32; 4]; 4], [([f32; 4], Surface); 8]) {
    use Surface::*;
    let snap = |logical| device_pixel(logical, scale);
    let line = if edged { snap(1.).max(1.) } else { 0. };
    let (l, t, r, b) = (snap(left), snap(top), snap(right), snap(bottom));
    // Where each corner's arc meets a straight side, and where the header band meets the body.
    let (arc_l, arc_t) = (snap(left + radius), snap(top + radius));
    let (arc_r, arc_b) = (snap(right - radius), snap(bottom - radius));
    let band = snap(top + (1. + TILE_HEADER) as f32);
    let (near_x, near_y) = (snap(left + radius * 2.), snap(top + radius * 2.));
    let (far_x, far_y) = (snap(right - radius * 2.), snap(bottom - radius * 2.));
    let corners = [
        [l, t, near_x, near_y],
        [far_x, t, r, near_y],
        [l, far_y, near_x, b],
        [far_x, far_y, r, b],
    ];
    let rects = [
        // The header band and the body, inside the edge if any and clear of the corners' arcs.
        ([arc_l, t + line, arc_r, band], Header),
        ([l + line, arc_t, r - line, band], Header),
        ([l + line, band, r - line, arc_b], Body),
        ([arc_l, arc_b, arc_r, b - line], Body),
        // The straight edges.
        ([arc_l, t, arc_r, t + line], Edge),
        ([arc_l, b - line, arc_r, b], Edge),
        ([l, arc_t, l + line, arc_b], Edge),
        ([r - line, arc_t, r, arc_b], Edge),
    ];
    (corners, rects)
}

/// A titled tile's surface: its edge, if any, header band, and body, as GPUI would paint the tile
/// rounded and bordered under a rounded header, with far fewer pixels for a software renderer to
/// shade. GPUI shades a rounded quad in strips as wide as a corner down each whole side, and a
/// border widens them. Here a quad shades each corner, and opaque rectangles, painted after, fill
/// the rest and hide all of each corner quad but its arc. The tile must reach a whole corner below
/// its header band, so that each lower corner is all body. See `surface`.
fn tile_surface(radius: f64, edge: Option<u32>) -> Canvas<()> {
    gpui::canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let scale = window.scale_factor();
            let (corners, rects) = surface(
                [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()].map(f32::from),
                radius as f32,
                scale,
                edge.is_some(),
            );
            // Logical bounds that GPUI rounds back to just these device pixels.
            let at = |[left, top, right, bottom]: [f32; 4]| {
                Bounds::from_corners(
                    gpui::point(px(left / scale), px(top / scale)),
                    gpui::point(px(right / scale), px(bottom / scale)),
                )
            };
            let (zero, one, r) = (px(0.), px(1.), pixels(radius));
            let (edge, header, body) = (edge.map(rgb), rgb(RAISED), rgb(TILE));
            // Each corner shades its arc, and the edge along it if any, over the color inside.
            let sides = [(true, true), (true, false), (false, true), (false, false)];
            for (corner, (top, left)) in corners.into_iter().zip(sides) {
                let radii = Corners {
                    top_left: if top && left { r } else { zero },
                    top_right: if top && !left { r } else { zero },
                    bottom_left: if !top && left { r } else { zero },
                    bottom_right: if !top && !left { r } else { zero },
                };
                let quad =
                    gpui::fill(at(corner), if top { header } else { body }).corner_radii(radii);
                window.paint_quad(match edge {
                    Some(edge) => quad.border_color(edge).border_widths(Edges {
                        top: if top { one } else { zero },
                        bottom: if top { zero } else { one },
                        left: if left { one } else { zero },
                        right: if left { zero } else { one },
                    }),
                    None => quad,
                });
            }
            for (rect, part) in rects {
                let color = match (part, edge) {
                    (Surface::Header, _) => header,
                    (Surface::Body, _) => body,
                    (Surface::Edge, Some(edge)) => edge,
                    (Surface::Edge, None) => continue,
                };
                window.paint_quad(gpui::fill(at(rect), color));
            }
        },
    )
}

fn drawing(kind: &Kind) -> bool {
    matches!(kind, Kind::Shape | Kind::Arrow)
}

fn card(object: &BoardObject, frame: Frame, zoom: f64, selected: bool) -> Div {
    let group = object.kind == Kind::Group;
    let positioned = div().absolute().left(pixels(frame.x)).top(pixels(frame.y));
    if drawing(&object.kind) {
        let bounds = positioned
            .w(pixels(frame.w.max(1.)))
            .h(pixels(frame.h.max(1.)));
        // Selected, its bounds take the 2 px accent ring of a selected tile.
        return if selected {
            bounds.border_2().border_color(rgb(ACCENT))
        } else {
            bounds.border_1().border_color(rgb(OUTLINE))
        };
    }
    let titled = titled(frame, zoom);
    let corners = radius(frame, group, zoom);
    let edge = edge(group, titled);
    let mut card = positioned
        .w(pixels(frame.w))
        .h(pixels(frame.h))
        .overflow_hidden();
    // A titled tile with a whole corner below its header paints its own surface; see
    // `tile_surface`.
    let painted = titled && !group && frame.h >= 1. + TILE_HEADER + corners;
    card = if painted {
        // Padding takes the place of the edge, so the header and preview sit inside it. Selected,
        // the tile paints no edge under the ring, which would show through at its rounded corners.
        card.p(px(1.)).child(
            tile_surface(corners, (!selected).then_some(edge))
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
        )
    } else {
        // A titled tile too short for a whole corner below its header is all header, as a header
        // band's square lower corners would show past the rounded ones that a click selects.
        let card = card.rounded(pixels(corners)).bg(rgb(if group {
            PANEL
        } else if titled {
            RAISED
        } else {
            TILE
        }));
        if selected {
            // Padding takes the place of the edge, which the ring covers.
            card.p(px(1.))
        } else {
            // GPUI draws a square card with a solid edge as five opaque rectangles, its inside
            // and four strips, which a software renderer fills without blending or shading, far
            // faster than a rounded card. Zoomed out, where hundreds of tiles show, every tile is
            // square.
            card.border_1().border_color(rgb(edge))
        }
    };
    if titled {
        let title = div().truncate().child(short_line(object.title()));
        card = card.child(if group {
            // As on macOS, the title band scales with the board. Its text scales too, but never
            // below a tile title's size.
            div()
                .h(pixels(32. * zoom))
                .px(pixels(14. * zoom))
                .flex()
                .items_center()
                .child(
                    title
                        .text_size(pixels((15. * zoom).clamp(13., 15.)))
                        .line_height(gpui::relative(1.2))
                        .font_weight(gpui::FontWeight::SEMIBOLD),
                )
        } else {
            div()
                .h(pixels(TILE_HEADER))
                .px_2()
                .flex()
                .items_center()
                .child(
                    title
                        .text_size(px(13.))
                        .font_weight(gpui::FontWeight::MEDIUM),
                )
        });
        if !group && frame.h >= PREVIEW_HEIGHT {
            let label = object.preview().unwrap_or_else(|| object.kind.as_str());
            card = card.child(
                div()
                    .px_2()
                    .pt(pixels(PREVIEW_GAP))
                    .truncate()
                    .text_size(px(12.))
                    .line_height(pixels(PREVIEW_LINE))
                    .text_color(rgb(MUTED))
                    .child(short_line(label)),
            );
        }
    }
    if selected {
        // One 2 px ring in place of the card's edge, as on a selected shape or arrow. It takes no
        // room, so that selecting a card moves nothing inside it.
        card = card.child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .rounded(pixels(corners))
                .border_2()
                .border_color(rgb(ACCENT)),
        );
    }
    card
}

fn short_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect()
}

fn context_chip(scene: &Scene, item: &AskContext) -> (String, Option<String>) {
    match item {
        AskContext::Object(id) => match scene.ask_context_target(id) {
            Some((title, frame)) => (short_line(title), frame.map(|_| id.clone())),
            None => (format!("{} (gone)", short_line(id)), None),
        },
        AskContext::Text(text) => (short_line(text), None),
    }
}

impl Viewer {
    /// The highlighted ask's options, expiry, and context references.
    fn ask_detail(&self, ask: &Ask, cx: &mut Context<Self>) -> Option<Div> {
        if ask.options.is_empty() && ask.expires_at.is_none() && ask.context.is_empty() {
            return None;
        }
        let scene = self.scene.as_ref()?;
        let note = |text: String| {
            div()
                .truncate()
                .text_size(px(11.))
                .text_color(rgb(MUTED))
                .child(text)
        };
        let options = ask.options.iter().map(|option| {
            div()
                .px_2()
                .py_1()
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(if option.recommended { ACCENT } else { HAIRLINE }))
                .bg(rgb(PANEL))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().truncate().child(short_line(&option.label)))
                        .when(option.recommended, |line| {
                            line.child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(rgb(ACCENT))
                                    .child("Recommended"),
                            )
                        }),
                )
                .children(option.why.as_deref().map(|why| note(short_line(why))))
        });
        let context = ask.context.iter().map(|item| {
            let (label, target) = context_chip(scene, item);
            div()
                .rounded(px(4.))
                .px_2()
                .bg(rgb(RAISED))
                .text_size(px(11.))
                .text_color(rgb(if target.is_some() { ACCENT } else { MUTED }))
                .when(target.is_some(), |chip| chip.cursor_pointer())
                .when(target.is_none(), |chip| {
                    chip.cursor(gpui::CursorStyle::Arrow)
                })
                .child(div().truncate().child(label))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |viewer, _, window, cx| {
                        // A chip press must not activate the surrounding ask row.
                        cx.stop_propagation();
                        if let Some((id, frame)) = target
                            .as_ref()
                            .and_then(|id| Some((id, viewer.context_frame(id)?)))
                        {
                            if viewer.selection.as_ref() != Some(id) {
                                viewer.selection = Some(id.clone());
                            }
                            viewer.camera.center_on(frame, viewer.viewport(window));
                            cx.notify();
                        }
                    }),
                )
        });
        Some(
            div()
                .pt_2()
                .flex()
                .flex_col()
                .gap_1()
                .text_size(px(12.))
                .children(options)
                .children(
                    ask.expires_at
                        .as_deref()
                        .map(|at| note(format!("Expires {}", short_line(at)))),
                )
                .children(context),
        )
    }

    fn read_error(err: TransportError) -> String {
        eprintln!("board.get failed: {err}");
        err.to_string()
    }

    fn load_capture(
        path: PathBuf,
        board: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let load = cx.background_executor().spawn(async move {
            read_reply(&path, &board)
                .map(Scene::from_snapshot)
                .map_err(Self::read_error)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = load.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.availability = match result {
                    Ok(scene) => {
                        viewer.install(scene, viewer.viewport(window));
                        Availability::Captured
                    }
                    Err(error) => Availability::Failed(error),
                };
                cx.notify();
            });
        })
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = &mut self.live else {
            return;
        };
        self.availability = Availability::Connecting;
        // Closes the last link's updates, which ends its worker; the next link waits for that.
        self.updates = None;
        let (receive, worker) = live.connect();
        // Detached, so that each worker reaches its end, where it reaps any relay it ran.
        cx.background_executor().spawn(worker).detach();
        self.updates = Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok(update) = receive.recv().await {
                if this
                    .update_in(cx, |viewer, window, cx| {
                        viewer.availability = match update {
                            BoardUpdate::Sample(scene) => {
                                let closed = scene.closed;
                                viewer.install(scene, viewer.viewport(window));
                                if closed {
                                    Availability::Closed
                                } else {
                                    Availability::Live
                                }
                            }
                            BoardUpdate::Revalidated => Availability::Live,
                            BoardUpdate::Closed => Availability::Closed,
                            BoardUpdate::Unavailable(err) => {
                                Availability::Unavailable(err.to_string())
                            }
                            BoardUpdate::Ended(err) => {
                                eprintln!("board stream failed: {err}");
                                Availability::Disconnected(err.to_string())
                            }
                        };
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        }));
    }

    /// Ends the live link, if any: resolves once its worker has killed and reaped any relay it ran.
    pub(crate) fn stop(&mut self, _: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        self.updates = None;
        let stopped = self.live.take().map(|live| live.stopped());
        async move {
            if let Some(stopped) = stopped {
                stopped.await;
            }
        }
    }

    fn viewport(&self, window: &Window) -> Frame {
        let size = window.viewport_size();
        canvas(size.width.into(), size.height.into(), self.drawer)
    }

    fn install(&mut self, scene: Scene, viewport: Frame) {
        if self.selection.as_ref().is_some_and(|selected| {
            !scene.objects.iter().any(|object| &object.id == selected)
                && !scene.asks.iter().any(|ask| &ask.id == selected)
        }) {
            self.selection = None;
        }
        let old_focus = ask_index(self.open_asks(), self.drawer_cursor.as_deref());
        let first_load = self.scene.replace(scene).is_none();
        if self.drawer {
            let asks = self.open_asks();
            // An ask that leaves hands its row to the one that takes its place.
            let focus = drawer_index(asks, self.drawer_cursor.as_deref(), old_focus.unwrap_or(0));
            if old_focus != focus
                || self.drawer_cursor.as_ref() != focus.map(|index| &asks[index].id)
            {
                self.focus_drawer(focus);
            }
        }
        if first_load {
            self.fit_board(viewport);
        }
    }

    fn open_asks(&self) -> &[Ask] {
        self.scene.as_ref().map_or(&[], |scene| &scene.asks)
    }

    fn set_drawer(&mut self, open: bool) {
        self.drawer = open;
        let focus = if open {
            drawer_index(self.open_asks(), self.selection.as_deref(), 0)
        } else {
            None
        };
        self.focus_drawer(focus);
    }

    fn focus_drawer(&mut self, index: Option<usize>) {
        let id = index.map(|index| &self.open_asks()[index].id);
        if self.drawer_cursor.as_ref() != id {
            self.drawer_cursor = id.cloned();
        }
        if let Some(index) = index {
            self.drawer_scroll.scroll_to_item(index);
        }
    }

    fn activate_ask(&mut self, index: usize, viewport: Frame) {
        let ask = &self.scene.as_ref().unwrap().asks[index];
        select_ask(ask, &mut self.selection, &mut self.camera, viewport);
        if self.drawer {
            self.focus_drawer(Some(index));
        }
    }

    fn context_frame(&self, id: &str) -> Option<Frame> {
        self.scene.as_ref()?.ask_context_target(id)?.1
    }

    fn key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = shortcut(&event.keystroke) else {
            return;
        };
        if key == "space" {
            // Pressing Space only changes how the next drag behaves.
            self.space_down = true;
            return;
        }
        let viewport = self.viewport(window);
        match key {
            key @ ("1" | "2" | "3" | "4") => {
                self.camera.zoom_to(
                    Camera::ZOOM_PRESETS[usize::from(key.as_bytes()[0] - b'1')],
                    center(viewport),
                );
            }
            "home" => self.fit_board(viewport),
            "left" => self.camera.pan([64., 0.]),
            "right" => self.camera.pan([-64., 0.]),
            key @ ("up" | "down" | "k" | "j") if self.drawer && !self.open_asks().is_empty() => {
                let previous = matches!(key, "up" | "k");
                let index = step_ask(self.open_asks(), self.drawer_cursor.as_deref(), previous);
                self.focus_drawer(index);
            }
            "up" => self.camera.pan([0., 64.]),
            "down" => self.camera.pan([0., -64.]),
            "enter" if self.drawer => {
                let Some(index) = ask_index(self.open_asks(), self.drawer_cursor.as_deref()) else {
                    return;
                };
                self.activate_ask(index, viewport);
            }
            "n" => {
                let previous = event.keystroke.modifiers.shift;
                let Some(index) = step_ask(self.open_asks(), self.selection.as_deref(), previous)
                else {
                    return;
                };
                self.activate_ask(index, viewport);
            }
            "escape" if self.drawer => self.set_drawer(false),
            "escape" => self.selection = None,
            "h" if !event.is_held => self.set_drawer(!self.drawer),
            "r" if !event.is_held
                && matches!(
                    self.availability,
                    Availability::Disconnected(_) | Availability::Unavailable(_)
                ) =>
            {
                self.connect(window, cx);
            }
            "q" => window.remove_window(),
            _ => return,
        }
        cx.notify();
    }

    fn object_at(&self, point: [f64; 2]) -> Option<&BoardObject> {
        let scene = self.scene.as_ref()?;
        scene.objects.iter().rev().find(|object| {
            if drawing(&object.kind) {
                return false;
            }
            let Some(frame) = object.drawable_frame() else {
                return false;
            };
            let frame = self.camera.screen_frame(frame);
            let group = object.kind == Kind::Group;
            let zoom = self.camera.zoom();
            in_card(frame, group, zoom, point) && (!group || point[1] < frame.y + 32. * zoom)
        })
    }

    fn fit_board(&mut self, viewport: Frame) {
        let Some(scene) = &self.scene else {
            return;
        };
        let mut frames = scene.objects.iter().filter_map(BoardObject::drawable_frame);
        let Some(first) = frames.next() else {
            return;
        };
        let [left, top, right, bottom] = frames.fold(
            [first.x, first.y, first.x + first.w, first.y + first.h],
            |[left, top, right, bottom], frame| {
                [
                    left.min(frame.x),
                    top.min(frame.y),
                    right.max(frame.x + frame.w),
                    bottom.max(frame.y + frame.h),
                ]
            },
        );
        self.camera.fit(
            Frame {
                x: left,
                y: top,
                w: right - left,
                h: bottom - top,
            },
            viewport,
        );
    }

    fn draw_board(&self, viewport: Frame, label: &str) -> (Div, String) {
        let scene = div().relative().flex_1().overflow_hidden().bg(rgb(BOARD));
        let Some(board) = &self.scene else {
            let notice = match &self.availability {
                Availability::Unavailable(err)
                | Availability::Disconnected(err)
                | Availability::Failed(err) => message("Could not read board", err, true),
                Availability::Closed => {
                    message("Host closed board", "Waiting for it to reopen", false)
                }
                _ => message("Opening board…", "Reading its snapshot", false),
            };
            return (scene.child(notice), format!("Read only   ·   {label}"));
        };
        let zoom = self.camera.zoom();
        let paints = paints_in(self.camera, viewport);
        let mut in_view = 0;
        let mut selected = None;
        let mut scene = scene.children(board.objects.iter().filter_map(|object| {
            let is_selected = self.selection.as_deref() == Some(object.id.as_str());
            if is_selected {
                selected = Some(object);
            }
            let frame = object.drawable_frame()?;
            if !paints(frame) {
                return None;
            }
            let frame = self.camera.screen_frame(frame);
            in_view += usize::from(viewport.intersects(frame));
            Some(card(object, frame, zoom, is_selected))
        }));
        if board.objects.is_empty() {
            scene = scene.child(message("Board is empty", "No objects to preview", false));
        }
        let title = Path::new(&board.root)
            .file_name()
            .and_then(|part| part.to_str())
            .unwrap_or(&board.board);
        let percent = zoom * 100.;
        let (limit, decimals) = if percent < 0.1 {
            ("<", 1)
        } else if zoom < Camera::ZOOM_PRESETS[0] {
            ("", 2)
        } else {
            ("", 0)
        };
        let percent = percent.max(0.1);
        let mut status = format!(
            "Read only   ·   {}   ·   {}   ·   Rev {}   ·   {limit}{percent:.decimals$}%   ·   {} of {} in view",
            label,
            short_line(title),
            board.revision,
            in_view,
            board.objects.len()
        );
        if let Some(object) = selected {
            use std::fmt::Write;
            let _ = write!(
                status,
                "   ·   Selected: {} ({})",
                short_line(object.title()),
                object.id
            );
        }
        (scene, status)
    }

    fn needs_you(&self, width: f64, cx: &mut Context<Self>) -> impl IntoElement {
        let asks = self.open_asks();
        let rows = asks.iter().map(|ask| {
            let id = ask.id.clone();
            let focused = self.drawer_cursor.as_ref() == Some(&ask.id);
            let selected = self.selection.as_ref() == Some(&ask.id);
            div()
                .p_2()
                .rounded(px(8.))
                .border_1()
                .border_color(rgb(if selected {
                    ACCENT
                } else if focused {
                    FOCUS_RING
                } else {
                    HAIRLINE
                }))
                .bg(rgb(if focused { HIGHLIGHT } else { TILE }))
                .cursor_pointer()
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.))
                        .child(short_line(&ask.question)),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .children(
                            ask.asker
                                .as_deref()
                                .map(|asker| div().truncate().child(short_line(asker))),
                        )
                        .children(ask.model.as_deref().map(|model| {
                            div()
                                .flex_none()
                                .px_1()
                                .rounded(px(4.))
                                .bg(rgb(RAISED))
                                .child(short_line(model))
                        }))
                        .when(ask.frame.is_none(), |line| {
                            line.child(div().flex_none().child("off-canvas"))
                        }),
                )
                .when(focused, |row| row.children(self.ask_detail(ask, cx)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |viewer, _, window, cx| {
                        if let Some(index) = ask_index(viewer.open_asks(), Some(&id)) {
                            viewer.activate_ask(index, viewer.viewport(window));
                            cx.notify();
                        }
                    }),
                )
        });
        // The left hairline takes a pixel of the padding, so rows keep their place.
        div()
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .w(pixels(width))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .pl(px(11.))
            .border_l_1()
            .border_color(rgb(HAIRLINE))
            .bg(rgb(PANEL))
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(format!("Needs you ({})", asks.len())),
            )
            .when(asks.is_empty(), |panel| {
                panel.child(
                    div()
                        .text_size(px(13.))
                        .text_color(rgb(MUTED))
                        .child("Nothing needs you"),
                )
            })
            .child(
                div()
                    .id("needs-you")
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .overflow_y_scroll()
                    .track_scroll(&self.drawer_scroll)
                    .children(rows),
            )
    }
}

/// A notice on the empty canvas: neutral, or red for a board that could not be read.
fn message(title: &'static str, detail: &str, failed: bool) -> Div {
    let (surface, edge, heading) = if failed {
        (ERROR_SURFACE, ERROR, ERROR)
    } else {
        (TILE, HAIRLINE, INK)
    };
    div()
        .absolute()
        .top(px(24.))
        .left(px(24.))
        .max_w(px(560.))
        .bg(rgb(surface))
        .border_1()
        .border_color(rgb(edge))
        .rounded(px(10.))
        .p_4()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(heading))
                .child(title),
        )
        .child(
            div()
                .text_size(px(13.))
                .text_color(rgb(MUTED))
                .child(detail.to_owned()),
        )
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (label, status_color) = self.availability.badge(self.scene.as_ref());
        let (mut board, status) = self.draw_board(self.viewport(window), label);
        let mut status = div()
            .truncate()
            .text_size(px(13.))
            .text_color(rgb(status_color))
            .child(status);
        let asks = self.open_asks().len();
        if self.drawer {
            let width = drawer_width(window.viewport_size().width.into());
            board = board.child(self.needs_you(width, cx));
        }
        // With no open asks and the drawer closed, the footer stays as it was.
        if asks > 0 || self.drawer {
            status = div().flex().gap_3().child(status.flex_1()).child(
                div()
                    .flex_none()
                    .text_size(px(13.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(ACCENT))
                    .cursor_pointer()
                    .child(format!("Needs you ({asks})   ·   H"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|viewer, _, _, cx| {
                            viewer.set_drawer(!viewer.drawer);
                            cx.notify();
                        }),
                    ),
            );
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family(".SystemUIFont")
            .text_color(rgb(INK))
            .track_focus(&self.keyboard)
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(|viewer, event: &gpui::KeyUpEvent, _, _| {
                if event.keystroke.key == "space" {
                    viewer.space_down = false;
                }
            }))
            .on_modifiers_changed(cx.listener(|viewer, event: &gpui::ModifiersChangedEvent, _, cx| {
                if !event.modifiers.secondary(cx) {
                    viewer.zoom_scroll = 0.;
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|viewer, event: &gpui::MouseDownEvent, window, cx| {
                viewer.keyboard.focus(window, cx);
                let position = xy(event.position);
                if !viewer.viewport(window).contains(position) {
                    return;
                }
                if viewer.space_down {
                    viewer.drag = Some(position);
                } else {
                    viewer.selection = viewer.object_at(position).map(|object| object.id.clone());
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|viewer, _, _, _| viewer.drag = None))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|viewer, _, _, _| viewer.drag = None))
            .on_mouse_move(cx.listener(|viewer, event: &gpui::MouseMoveEvent, _, cx| {
                if !event.dragging() {
                    viewer.drag = None;
                } else if let Some(start) = viewer.drag {
                    let end = xy(event.position);
                    viewer.camera.pan([end[0] - start[0], end[1] - start[1]]);
                    viewer.drag = Some(end);
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(|viewer, event: &gpui::ScrollEvent, window, cx| {
                let anchor = xy(event.position);
                if !viewer.viewport(window).contains(anchor) {
                    return;
                }
                let delta = xy(event.delta.pixel_delta(px(16.)));
                if !event.modifiers.secondary(cx) {
                    viewer.zoom_scroll = 0.;
                    if delta != [0., 0.] {
                        viewer.camera.pan(delta);
                        cx.notify();
                    }
                    return;
                }
                use gpui::TouchPhase::*;
                match event.touch_phase {
                    Started => viewer.zoom_scroll = 0.,
                    Cancelled | Ended => {
                        viewer.zoom_scroll = 0.;
                        return;
                    }
                    Moved => {}
                }
                viewer.zoom_scroll += delta[1];
                if viewer.zoom_scroll.abs() < ZOOM_SCROLL_STEP {
                    return;
                }
                let current = viewer.camera.zoom();
                let presets = Camera::ZOOM_PRESETS;
                let next = if viewer.zoom_scroll > 0. {
                    if current < presets[0] {
                        Some((current * 2.).min(presets[0]))
                    } else {
                        presets.into_iter().find(|zoom| *zoom > current)
                    }
                } else {
                    presets.into_iter().rev().find(|zoom| *zoom < current)
                };
                viewer.zoom_scroll %= ZOOM_SCROLL_STEP;
                if let Some(next) = next {
                    viewer.camera.zoom_to(next, anchor);
                    cx.notify();
                }
            }))
            .child(board)
            .child(
                div()
                    .flex_none()
                    .h(pixels(FOOTER))
                    .bg(rgb(PANEL))
                    .border_t_1()
                    .border_color(rgb(HAIRLINE))
                    .px_3()
                    .pt_1()
                    .child(status)
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(if let Some(hint) = drawer_hint(self.drawer, asks > 0) {
                                hint
                            } else if cfg!(target_os = "macos") {
                                "1–4 or ⌘ + scroll: Zoom   ·   Scroll or Space + drag: Pan   ·   Home: Fit   ·   Esc: Clear selection"
                            } else {
                                "1–4 or Ctrl + scroll: Zoom   ·   Scroll or Space + drag: Pan   ·   Home: Fit   ·   Esc: Clear selection"
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use easl_desktop::BoardSnapshot;
    use serde_json::json;

    #[test]
    fn a_tile_without_its_title_shows_an_edge_at_3_to_1_on_any_ground() {
        use crate::palette::contrast;
        // Screen frames: a fitted overview, the 25% preset, just under 50%, and a tile too small
        // for its title at 100%.
        let tile = |w, h| Frame { x: 0., y: 0., w, h };
        for (zoom, frame) in [
            (0.08, tile(24., 16.)),
            (0.1, tile(36., 24.)),
            (0.25, tile(90., 60.)),
            (0.49, tile(176., 118.)),
            (1., tile(60., 120.)),
            (1., tile(200., 18.)),
        ] {
            assert!(!titled(frame, zoom), "{zoom} {frame:?}");
            let line = edge(false, titled(frame, zoom));
            // What a tile can sit on: the board, a group, or a tile it overlaps.
            for ground in [BOARD, PANEL, TILE] {
                let ratio = contrast(line, ground);
                assert!(
                    ratio >= 3.,
                    "#{line:06x} edge at {zoom} on #{ground:06x} is {ratio:.2}:1, under 3:1"
                );
            }
        }
        // A titled tile keeps the quiet separator: its title already marks it.
        let titled_tile = tile(200., 120.);
        for zoom in [0.5, 1.] {
            assert!(titled(titled_tile, zoom));
            assert_eq!(edge(false, titled(titled_tile, zoom)), HAIRLINE);
        }
    }

    #[test]
    fn a_click_hits_the_corners_a_card_draws() {
        let frame = Frame {
            x: 0.,
            y: 0.,
            w: 90.,
            h: 60.,
        };
        let corner = [0.5, 0.5];
        // Without its title, at 25%, a tile is square; with it, at 100%, its corner is rounded off.
        assert!(in_card(frame, false, 0.25, corner));
        assert!(!in_card(frame, false, 1., corner));
        // A group keeps its rounded corners.
        assert!(!in_card(frame, true, 0.25, corner));
    }

    #[test]
    fn a_painted_tile_has_an_edge_as_wide_as_gpuis_border_on_every_side_or_none() {
        use Surface::*;
        // At whole and fractional display scales, for tiles whose sides fall on each phase of the
        // device pixel grid that GPUI lays them out on, with an edge and, as under a selected
        // tile's ring, without one.
        let cases = [1_f32, 1.25, 1.5, 2.].map(|scale| [(scale, true), (scale, false)]);
        for (scale, edged) in cases.into_iter().flatten() {
            // How many device pixels wide GPUI draws a 1 px border. Without an edge, the header band
            // and the body reach the tile's sides.
            let line = if edged {
                device_pixel(1., scale).max(1.) as i32
            } else {
                0
            };
            for n in 0..4 {
                let (l, t) = (40 + n, 30 + n);
                let (r, b) = (l + 300 + n, t + 150 + n);
                let bounds = [l, t, r, b].map(|device| device as f32 / scale);
                let (corners, rects) = surface(bounds, 8., scale, edged);
                let snap = |logical| device_pixel(logical, scale) as i32;
                let (arc_l, arc_t) = (snap(bounds[0] + 8.), snap(bounds[1] + 8.));
                let (arc_r, arc_b) = (snap(bounds[2] - 8.), snap(bounds[3] - 8.));
                let band = snap(bounds[1] + 27.);
                let mut painted = vec![vec![None; (r - l) as usize]; (b - t) as usize];
                for (rect, part) in rects {
                    let [x0, y0, x1, y1] = rect.map(|device| device as i32);
                    for row in &mut painted[(y0 - t) as usize..(y1 - t) as usize] {
                        row[(x0 - l) as usize..(x1 - l) as usize].fill(Some(part));
                    }
                }
                for y in t..b {
                    for x in l..r {
                        let pixel = painted[(y - t) as usize][(x - l) as usize];
                        // Only a corner's quad paints its arc.
                        if (x < arc_l || x >= arc_r) && (y < arc_t || y >= arc_b) {
                            assert_eq!(pixel, None, "{scale}x {edged}: ({x}, {y}) over an arc");
                            continue;
                        }
                        let edge = x < l + line || x >= r - line || y < t + line || y >= b - line;
                        let expected = if edge {
                            Edge
                        } else if y < band {
                            Header
                        } else {
                            Body
                        };
                        assert_eq!(
                            pixel,
                            Some(expected),
                            "{scale}x {edged}: ({x}, {y}) in {bounds:?}"
                        );
                    }
                }
                let arcs = [
                    [l, t, arc_l, arc_t],
                    [arc_r, t, r, arc_t],
                    [l, arc_b, arc_l, b],
                    [arc_r, arc_b, r, b],
                ];
                for (quad, [x0, y0, x1, y1]) in corners.into_iter().zip(arcs) {
                    let [left, top, right, bottom] = quad.map(|device| device as i32);
                    assert!(
                        left <= x0 && top <= y0 && right >= x1 && bottom >= y1,
                        "{scale}x {edged}: corner {quad:?} misses its arc"
                    );
                }
            }
        }
    }

    #[test]
    fn paint_viewport_keeps_edge_paint_when_zoomed_and_panned() {
        let mut camera = Camera::default();
        camera.zoom_to(0.25, [0., 0.]);
        camera.pan([-40., 30.]);
        let paints = paints_in(camera, canvas(960., 660., true));
        for (x, y, paints_tile) in [
            (160., -120., true),
            (144., 0., true),
            (110., 0., false),
            (2816., 0., true),
            (2864., 0., false),
            (200., -136., true),
            (200., -170., false),
            (200., 2360., true),
            (200., 2400., false),
        ] {
            let frame = Frame { x, y, w: 8., h: 8. };
            assert_eq!(paints(frame), paints_tile, "{frame:?}");
        }
        let no_canvas = paints_in(camera, canvas(220., 660., true));
        let frame = Frame {
            x: 160.,
            y: 0.,
            w: 8.,
            h: 8.,
        };
        assert!(!no_canvas(frame));
    }

    #[test]
    fn context_chips_distinguish_titles_untitled_tiles_and_gone_tiles() {
        let note = |id, width, title| {
            json!({
                "id": id, "type": "note", "z": 1, "rev": 1,
                "frame": {"x": 0, "y": 0, "w": width, "h": 100},
                "props": {"title": title},
            })
        };
        let snapshot = json!({
            "board": "brd_fixture", "root": "/fixture", "revision": 1,
            "objects": [
                note("obj_titled", 100, "Release notes"),
                note("obj_empty", 100, ""),
                note("obj_hidden", 0, "Hidden notes"),
                {
                    "id": "obj_ask", "type": "question", "z": 2, "rev": 1,
                    "frame": {"x": 0, "y": 200, "w": 100, "h": 100},
                    "props": {"context": [
                        {"object": "obj_titled"}, {"object": "obj_empty"},
                        {"object": "obj_hidden"}, {"object": "obj_missing"},
                        {"path": "README.md"},
                    ]},
                },
            ],
        });
        let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let chips = scene.asks[0]
            .context
            .iter()
            .map(|item| context_chip(&scene, item))
            .collect::<Vec<_>>();
        assert_eq!(
            chips,
            [
                ("Release notes".into(), Some("obj_titled".into())),
                ("obj_empty".into(), Some("obj_empty".into())),
                ("Hidden notes".into(), None),
                ("obj_missing (gone)".into(), None),
                ("README.md".into(), None),
            ]
        );
    }

    fn ask(id: &str, frame: Option<Frame>) -> Ask {
        Ask {
            board: "brd_fixture".into(),
            id: id.into(),
            question: "Ready?".into(),
            asker: None,
            model: None,
            frame,
            options: vec![],
            context: vec![],
            expires_at: None,
        }
    }

    #[test]
    fn footer_describes_escape_and_only_offers_drawer_navigation_with_rows() {
        assert_eq!(drawer_hint(false, false), None);
        assert_eq!(drawer_hint(false, true), None);
        assert_eq!(drawer_hint(true, false), Some("Esc: Close drawer"));
        let open = drawer_hint(true, true).unwrap();
        assert!(open.starts_with("Esc: Close drawer"));
        assert!(open.contains("↑/↓") && open.contains("Enter"));
        assert!(!open.contains("Clear selection"));
    }

    #[test]
    fn drawer_focus_wraps_and_follows_ids_as_open_asks_change() {
        let mut asks = vec![ask("a", None), ask("b", None), ask("c", None)];
        assert_eq!(drawer_index(&asks, None, 0), Some(0));
        let next = step_ask(&asks, Some("a"), false).unwrap();
        let cursor = asks[next].id.clone();
        assert_eq!(cursor, "b");
        assert_eq!(step_ask(&asks, Some("a"), true), Some(2));
        assert_eq!(step_ask(&asks, Some("c"), false), Some(0));

        asks.remove(0);
        asks.insert(1, ask("d", None));
        assert_eq!(drawer_index(&asks, Some(&cursor), 1), Some(0));
        assert_eq!(step_ask(&asks, Some(&cursor), false), Some(1));

        asks.remove(0);
        let fallback = drawer_index(&asks, Some(&cursor), 0).unwrap();
        assert_eq!(asks[fallback].id, "d");
        assert_eq!(drawer_index(&[], Some(&cursor), 0), None);
    }

    #[test]
    fn a_resolved_highlight_leaves_its_row_highlighted_clamped_to_the_list() {
        let mut asks = vec![
            ask("a", None),
            ask("b", None),
            ask("c", None),
            ask("d", None),
        ];
        // As in `install`: the row the cursor held in the list being replaced.
        let mut cursor = asks[2].id.clone();
        let mut row = ask_index(&asks, Some(&cursor)).unwrap();
        for (resolved, expected) in [("a", "c"), ("c", "d"), ("d", "b"), ("b", "")] {
            asks.retain(|ask| ask.id != resolved);
            let focus = drawer_index(&asks, Some(&cursor), row);
            assert_eq!(focus.map_or("", |index| asks[index].id.as_str()), expected);
            if let Some(index) = focus {
                (cursor, row) = (asks[index].id.clone(), index);
            }
        }
        // Rows that arrive after the list emptied start at the top.
        assert_eq!(drawer_index(&[ask("e", None)], Some(&cursor), 0), Some(0));
    }

    #[test]
    fn shortcuts_ignore_modifier_chords_but_keep_shift_n() {
        use gpui::Keystroke;
        for chord in [
            "ctrl-n",
            "ctrl-shift-n",
            "alt-shift-n",
            "cmd-shift-n",
            "alt-h",
            "cmd-q",
            "super-r",
            "ctrl-j",
            "alt-k",
            "cmd-1",
            "ctrl-home",
            "alt-enter",
            "cmd-up",
            "ctrl-down",
            "alt-escape",
            "shift-q",
            "shift-h",
            "shift-r",
            "shift-j",
            "shift-k",
            "shift-1",
            "shift-home",
            "shift-enter",
            "shift-up",
            "shift-down",
            "shift-left",
            "shift-escape",
            "shift-space",
            "Q",
        ] {
            assert_eq!(shortcut(&Keystroke::parse(chord).unwrap()), None, "{chord}");
        }
        for key in [
            "h", "n", "r", "j", "k", "1", "4", "q", "home", "enter", "up", "down", "escape",
        ] {
            assert_eq!(shortcut(&Keystroke::parse(key).unwrap()), Some(key));
        }
        for previous in ["shift-n", "N"] {
            let previous = Keystroke::parse(previous).unwrap();
            assert_eq!(shortcut(&previous), Some("n"));
            assert!(previous.modifiers.shift);
        }
        // macOS reports arrow keys with Fn held.
        assert_eq!(
            shortcut(&Keystroke::parse("fn-down").unwrap()),
            Some("down")
        );
    }

    #[test]
    fn cycling_asks_wraps_and_only_moves_the_camera_for_drawable_asks() {
        let frame = Frame {
            x: 800.,
            y: -500.,
            w: 460.,
            h: 300.,
        };
        let asks = [ask("drawable", Some(frame)), ask("off-canvas", None)];
        let mut selection = Some("not-an-ask".to_owned());
        let mut camera = Camera::default();
        assert_eq!(step_ask(&[], selection.as_deref(), false), None);
        assert_eq!(step_ask(&[], selection.as_deref(), true), None);
        assert_eq!(step_ask(&asks, selection.as_deref(), true), Some(1));

        // Next selects the first ask, then the off-canvas one; previous jumps back.
        for drawer in [false, true] {
            selection = None;
            let viewport = canvas(960., 660., drawer);
            for (previous, expected) in [
                (false, "drawable"),
                (false, "off-canvas"),
                (true, "drawable"),
            ] {
                let index = step_ask(&asks, selection.as_deref(), previous).unwrap();
                let offset = camera.offset;
                select_ask(&asks[index], &mut selection, &mut camera, viewport);
                assert_eq!(selection.as_deref(), Some(expected));
                if expected == "drawable" {
                    assert_eq!(center(camera.screen_frame(frame)), center(viewport));
                } else {
                    assert_eq!(camera.offset, offset);
                }
            }
        }
    }

    #[test]
    fn stale_scene_badges_distinguish_close_conflict_and_disconnect() {
        let scene = Scene::from_snapshot(BoardSnapshot {
            board: "brd_fixture".into(),
            root: "/fixture".into(),
            revision: 12,
            closed: false,
            objects: vec![],
        });
        for (state, text) in [
            (Availability::Closed, "Stale: board closed"),
            (
                Availability::Unavailable("board is closing".into()),
                "Stale: board unavailable · R: Retry",
            ),
            (
                Availability::Disconnected("socket closed".into()),
                "Stale: disconnected · R: Retry",
            ),
        ] {
            assert_eq!(state.badge(Some(&scene)), (text, STALE));
        }
    }

    #[test]
    fn jumping_to_an_ask_centers_it_left_of_the_open_drawer() {
        let ask = Frame {
            x: 2000.,
            y: -500.,
            w: 460.,
            h: 300.,
        };
        assert_eq!(canvas(960., 660., false).w, 960.);
        let visible = canvas(960., 660., true);
        assert_eq!(
            visible,
            Frame {
                x: 0.,
                y: 0.,
                w: 660.,
                h: 616.
            }
        );
        let mut camera = Camera::default();
        camera.zoom_to(0.25, [100., 100.]);
        camera.center_on(ask, visible);
        assert_eq!(camera.zoom(), 0.25);
        assert_eq!(center(camera.screen_frame(ask)), [330., 308.]);
    }

    #[test]
    fn narrow_drawer_uses_only_the_window_width_and_keeps_camera_finite() {
        let width = 240.;
        assert_eq!(drawer_width(width), width);
        let visible = canvas(width, 660., true);
        assert_eq!(visible.w, 0.);
        assert_eq!(canvas(width, 660., false).w, width);
        let frame = Frame {
            x: -800.,
            y: 500.,
            w: 120.,
            h: 90.,
        };
        let mut camera = Camera::default();
        camera.fit(frame, visible);
        select_ask(&ask("narrow", Some(frame)), &mut None, &mut camera, visible);
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(center(camera.screen_frame(frame)), [0., 308.]);
    }
}
