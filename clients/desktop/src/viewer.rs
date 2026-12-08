use crate::{Launch, Source};
use easl_desktop::{
    BoardObject, BoardUpdate, Camera, Frame, Kind, Scene, TransportError, follow_board, read_reply,
};
use gpui::{
    App, Context, Div, Entity, FocusHandle, MouseButton, Pixels, Point, Render, Subscription, Task,
    Window, div, prelude::*, px, rgb,
};
use std::path::{Path, PathBuf};

const FOOTER: f64 = 44.;
const DRAWER: f64 = 300.;
const BOARD: u32 = 0x15181e;
const GROUP: u32 = 0x1e2229;
const TILE: u32 = 0x303641;
const HEADER: u32 = 0x3d4553;
const INK: u32 = 0xf0f2f6;
const MUTED: u32 = 0xc0c7d3;
const ACCENT: u32 = 0xa4c9ff;
const DRAWING: u32 = 0x6b7380;
const STALE: u32 = 0xffc68b;
const ZOOM_SCROLL_STEP: f64 = 48.;

pub(crate) struct Viewer {
    scene: Option<Scene>,
    availability: Availability,
    live_source: Option<(PathBuf, String)>,
    updates: Option<Task<()>>,
    camera: Camera,
    selection: Option<String>,
    drawer: bool,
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
            Self::Failed(_) => ("No board loaded", STALE),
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
            live_source: None,
            updates: None,
            camera: Camera::default(),
            selection: None,
            drawer: false,
            keyboard,
            space_down: false,
            drag: None,
            zoom_scroll: 0.,
            _activation: activation,
        };
        match launch.source {
            Source::Socket(socket) => {
                viewer.live_source = Some((socket, launch.board));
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

/// The board's part of the window: above the footer and left of an open drawer.
fn canvas(width: f64, height: f64, drawer: bool) -> Frame {
    Frame {
        x: 0.,
        y: 0.,
        w: if drawer {
            (width - DRAWER).max(0.)
        } else {
            width
        },
        h: (height - FOOTER).max(0.),
    }
}

fn center(frame: Frame) -> [f64; 2] {
    [frame.x + frame.w / 2., frame.y + frame.h / 2.]
}

fn pixels(value: f64) -> Pixels {
    px(value as f32)
}

fn radius(frame: Frame, group: bool) -> f64 {
    (if group { 10.0_f64 } else { 8.0_f64 }).min(frame.w.min(frame.h) / 2.)
}

fn in_card(frame: Frame, group: bool, [x, y]: [f64; 2]) -> bool {
    if !frame.contains([x, y]) {
        return false;
    }
    let r = radius(frame, group);
    let dx = r - (x - frame.x).min(frame.x + frame.w - x).min(r);
    let dy = r - (y - frame.y).min(frame.y + frame.h - y).min(r);
    dx * dx + dy * dy <= r * r
}

fn drawing(kind: &Kind) -> bool {
    matches!(kind, Kind::Shape | Kind::Arrow)
}

fn card(object: &BoardObject, frame: Frame, zoom: f64, selected: bool) -> Div {
    let group = object.kind == Kind::Group;
    let corners = radius(frame, group);
    let positioned = div().absolute().left(pixels(frame.x)).top(pixels(frame.y));
    if drawing(&object.kind) {
        return positioned
            .w(pixels(frame.w.max(1.)))
            .h(pixels(frame.h.max(1.)))
            .border_1()
            .border_color(rgb(DRAWING));
    }
    let mut card = positioned
        .w(pixels(frame.w))
        .h(pixels(frame.h))
        .rounded(pixels(corners))
        .overflow_hidden()
        .bg(rgb(if group { GROUP } else { TILE }));
    if zoom >= 0.5 && frame.w >= 64. && frame.h >= 20. {
        let header_height = if group { 32. * zoom } else { 24. };
        card = card.child(
            div()
                .h(pixels(header_height))
                .px_2()
                .flex()
                .items_center()
                .bg(rgb(if group { GROUP } else { HEADER }))
                .rounded_t(pixels(corners))
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(short_line(object.title())),
                ),
        );
        if !group && frame.h >= 44. {
            let label = object.preview().unwrap_or_else(|| object.kind.as_str());
            card = card.child(
                div()
                    .px_2()
                    .pt_1()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .child(short_line(label)),
            );
        }
    }
    if selected {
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

impl Viewer {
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
        let Some((socket, board)) = self.live_source.clone() else {
            return;
        };
        self.availability = Availability::Connecting;
        let (send, receive) = smol::channel::bounded(1);
        let worker = cx.background_executor().spawn(async move {
            follow_board(&socket, &board, send).await.map_err(|err| {
                eprintln!("board stream failed: {err}");
                if matches!(err, TransportError::UnsupportedSocket) {
                    Availability::Failed(err.to_string())
                } else {
                    Availability::Disconnected(err.to_string())
                }
            })
        });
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
                        };
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            if let Err(availability) = worker.await {
                let _ = this.update_in(cx, |viewer, _, cx| {
                    viewer.availability = availability;
                    cx.notify();
                });
            }
        }));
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
        if self.scene.replace(scene).is_none() {
            self.fit_board(viewport);
        }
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
            in_card(frame, group, point)
                && (!group || point[1] < frame.y + 32. * self.camera.zoom())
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
                | Availability::Failed(err) => message("Could not read board", err, 0x36262c),
                Availability::Closed => {
                    message("Host closed board", "Waiting for it to reopen", 0x212631)
                }
                _ => message("Opening board…", "Reading its snapshot", 0x212631),
            };
            return (scene.child(notice), format!("Read only   ·   {label}"));
        };
        let zoom = self.camera.zoom();
        let mut in_view = 0;
        let mut selected = None;
        let mut scene = scene.children(board.objects.iter().filter_map(|object| {
            let is_selected = self.selection.as_deref() == Some(object.id.as_str());
            if is_selected {
                selected = Some(object);
            }
            let frame = self.camera.screen_frame(object.drawable_frame()?);
            if !viewport.intersects(frame) {
                return None;
            }
            in_view += 1;
            Some(card(object, frame, zoom, is_selected))
        }));
        if board.objects.is_empty() {
            scene = scene.child(message("Board is empty", "No objects to preview", 0x212631));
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

    fn needs_you(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let asks = self.scene.as_ref().map_or(&[][..], |scene| &scene.asks);
        let rows = asks.iter().map(|ask| {
            let (id, frame) = (ask.id.clone(), ask.frame);
            let selected = self.selection.as_ref() == Some(&ask.id);
            div()
                .p_2()
                .rounded(px(8.))
                .border_1()
                .border_color(rgb(if selected { ACCENT } else { TILE }))
                .bg(rgb(TILE))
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
                                .bg(rgb(HEADER))
                                .child(short_line(model))
                        }))
                        .when(frame.is_none(), |line| {
                            line.child(div().flex_none().child("off-canvas"))
                        }),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |viewer, _, window, cx| {
                        viewer.selection = Some(id.clone());
                        if let Some(frame) = frame {
                            let viewport = viewer.viewport(window);
                            viewer.camera.center_on(frame, viewport);
                        }
                        cx.notify();
                    }),
                )
        });
        div()
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .w(pixels(DRAWER))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(0x212631))
            .child(
                div()
                    .font_weight(gpui::FontWeight::MEDIUM)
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
                    .children(rows),
            )
    }
}

fn message(title: &'static str, detail: &str, background: u32) -> Div {
    div()
        .absolute()
        .top(px(24.))
        .left(px(24.))
        .max_w(px(560.))
        .bg(rgb(background))
        .rounded(px(10.))
        .p_4()
        .child(div().font_weight(gpui::FontWeight::MEDIUM).child(title))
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
        let asks = self.scene.as_ref().map_or(0, |scene| scene.asks.len());
        if self.drawer {
            board = board.child(self.needs_you(cx));
        }
        // With no open asks and the drawer closed, the footer stays as it was.
        if asks > 0 || self.drawer {
            status = div().flex().gap_3().child(status.flex_1()).child(
                div()
                    .flex_none()
                    .text_size(px(13.))
                    .text_color(rgb(ACCENT))
                    .cursor_pointer()
                    .child(format!("Needs you ({asks})   ·   H"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|viewer, _, _, cx| {
                            viewer.drawer = !viewer.drawer;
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
            .on_key_down(cx.listener(|viewer, event: &gpui::KeyDownEvent, window, cx| {
                let viewport = viewer.viewport(window);
                match event.keystroke.key.as_str() {
                    "space" => viewer.space_down = true,
                    key @ ("1" | "2" | "3" | "4") => {
                        viewer.camera.zoom_to(Camera::ZOOM_PRESETS[usize::from(key.as_bytes()[0] - b'1')], center(viewport));
                    }
                    "home" => viewer.fit_board(viewport),
                    "left" => viewer.camera.pan([64., 0.]),
                    "right" => viewer.camera.pan([-64., 0.]),
                    "up" => viewer.camera.pan([0., 64.]),
                    "down" => viewer.camera.pan([0., -64.]),
                    "escape" if viewer.drawer => viewer.drawer = false,
                    "escape" => viewer.selection = None,
                    "h" if !event.is_held => viewer.drawer = !viewer.drawer,
                    "r" if !event.is_held && matches!(viewer.availability, Availability::Disconnected(_) | Availability::Unavailable(_)) => {
                        viewer.connect(window, cx);
                    }
                    "q" => window.remove_window(),
                    _ => return,
                }
                cx.notify();
            }))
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
                    .bg(rgb(0x212631))
                    .px_3()
                    .pt_1()
                    .child(status)
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(if cfg!(target_os = "macos") {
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

    #[test]
    fn stale_scene_badges_distinguish_close_conflict_and_disconnect() {
        let scene = Scene {
            board: "brd_fixture".into(),
            root: "/fixture".into(),
            revision: 12,
            closed: false,
            objects: vec![],
            asks: vec![],
        };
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
}
