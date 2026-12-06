use crate::Launch;
use easl_desktop::{BoardObject, Camera, Frame, Kind, Scene};
use gpui::{
    App, Context, Div, Entity, FocusHandle, MouseButton, Pixels, Point, Render, Subscription,
    Window, div, prelude::*, px, rgb,
};
use std::{path::Path, time::Instant};

const FOOTER: f64 = 44.;
const BOARD: u32 = 0x15181e;
const GROUP: u32 = 0x1e2229;
const TILE: u32 = 0x303641;
const HEADER: u32 = 0x3d4553;
const INK: u32 = 0xf0f2f6;
const MUTED: u32 = 0xc0c7d3;
const ACCENT: u32 = 0xa4c9ff;
const DRAWING: u32 = 0x6b7380;
const ZOOM_SCROLL_STEP: f64 = 48.;

pub(crate) struct Viewer {
    board: BoardState,
    camera: Camera,
    selection: Option<String>,
    keyboard: FocusHandle,
    space_down: bool,
    drag: Option<[f64; 2]>,
    zoom_scroll: f64,
    _activation: Subscription,
}

enum BoardState {
    Loading,
    Ready(Scene),
    Failed(String),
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
        let load = cx.background_executor().spawn(async move {
            let start = Instant::now();
            match launch.read() {
                Ok(snapshot) => {
                    eprintln!(
                        "board.get loaded board={} revision={} objects={} elapsed_ms={:.3}",
                        snapshot.board,
                        snapshot.revision,
                        snapshot.objects.len(),
                        start.elapsed().as_secs_f64() * 1000.,
                    );
                    BoardState::Ready(Scene::from_snapshot(snapshot))
                }
                Err(err) => {
                    eprintln!("board.get failed: {err}");
                    BoardState::Failed(err)
                }
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let board = load.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.board = board;
                viewer.fit_board(viewport(window));
                cx.notify();
            });
        })
        .detach();
        Viewer {
            board: BoardState::Loading,
            camera: Camera::default(),
            selection: None,
            keyboard,
            space_down: false,
            drag: None,
            zoom_scroll: 0.,
            _activation: activation,
        }
    })
}

fn xy(point: Point<Pixels>) -> [f64; 2] {
    [point.x.into(), point.y.into()]
}

fn viewport(window: &Window) -> Frame {
    let size = window.viewport_size();
    Frame {
        x: 0.,
        y: 0.,
        w: size.width.into(),
        h: (f64::from(size.height) - FOOTER).max(0.),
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
    fn object_at(&self, point: [f64; 2]) -> Option<&BoardObject> {
        let BoardState::Ready(scene) = &self.board else {
            return None;
        };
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
        let BoardState::Ready(scene) = &self.board else {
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

    fn draw_board(&self, viewport: Frame) -> (Div, String) {
        let scene = div().relative().flex_1().overflow_hidden().bg(rgb(BOARD));
        let board = match &self.board {
            BoardState::Ready(board) => board,
            BoardState::Loading => {
                return (
                    scene.child(message("Opening board…", "Reading its snapshot", 0x212631)),
                    "Read only".into(),
                );
            }
            BoardState::Failed(err) => {
                return (
                    scene.child(message("Could not read board", err, 0x36262c)),
                    "Read only · No board loaded".into(),
                );
            }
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
        let closed = if board.closed {
            " · Host closed board"
        } else {
            ""
        };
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
            "{}   ·   Read only{}   ·   Rev {}   ·   {limit}{percent:.decimals$}%   ·   {} of {} in view",
            short_line(title),
            closed,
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
        let (board, status) = self.draw_board(viewport(window));
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family(".SystemUIFont")
            .text_color(rgb(INK))
            .track_focus(&self.keyboard)
            .on_key_down(cx.listener(|viewer, event: &gpui::KeyDownEvent, window, cx| {
                let viewport = viewport(window);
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
                    "escape" => viewer.selection = None,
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
                if !viewport(window).contains(position) {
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
                if !viewport(window).contains(anchor) {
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
                    .child(div().truncate().text_size(px(13.)).child(status))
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
