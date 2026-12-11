use std::{
    ffi::{CString, c_char, c_void},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, Context, Div, MouseButton, ObjectFit, RenderImage, Window, WindowBounds,
    WindowOptions, div, img, prelude::*, px, rgb, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

unsafe extern "C" {
    fn web_open(view: *mut c_void, html: *const c_char);
    fn web_ready() -> bool;
    fn web_place(snapshot: bool, x: f64, y: f64, scale: f64, stage: *const c_char);
    fn web_snapshot();
    fn web_pixels(w: *mut u32, h: *mut u32, serial: *mut u32) -> *const u8;
    fn web_drive(action: u32, x: f64, y: f64);
    fn web_proxy(action: u32, x: f64, y: f64);
    fn web_capture(path: *const c_char) -> bool;
    fn web_memory();
}

const WIDTH: f32 = 520.;
const HEIGHT: f32 = 360.;
const BOARD: Rect = Rect(32., 112., 790., 410.);

#[derive(Clone, Copy)]
struct Rect(f32, f32, f32, f32);

impl Rect {
    fn with(self, element: Div) -> Div {
        element
            .absolute()
            .left(px(self.0))
            .top(px(self.1))
            .w(px(self.2))
            .h(px(self.3))
    }
}

#[derive(Clone, Copy)]
struct Pose {
    label: &'static str,
    x: f32,
    y: f32,
    scale: f32,
}

const POSES: [Pose; 4] = [
    Pose {
        label: "100",
        x: 100.,
        y: 155.,
        scale: 1.,
    },
    Pose {
        label: "100-pan",
        x: 15.,
        y: 117.,
        scale: 1.,
    },
    Pose {
        label: "50-pan",
        x: 18.,
        y: 118.,
        scale: 0.5,
    },
    Pose {
        label: "10",
        x: 695.,
        y: 426.,
        scale: 0.1,
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Child,
    Snapshot,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::Child => "child",
            Self::Snapshot => "snapshot",
        }
    }
}

struct Board {
    mode: Mode,
    pose: usize,
    started: Option<Instant>,
    next_action: usize,
    frame_at: Option<Instant>,
    frame_samples: usize,
    scroll_at: Option<Instant>,
    snap_count: usize,
    serial: u32,
    frame: Option<Arc<RenderImage>>,
    output: Option<PathBuf>,
    auto_stage: usize,
    failed_capture: bool,
    boot: Instant,
}

impl Board {
    fn change(&mut self, mode: Mode, pose: usize) {
        self.mode = mode;
        self.pose = pose;
        self.started = None;
        self.frame_at = None;
        self.frame_samples = 0;
        self.scroll_at = None;
        self.next_action = 0;
        self.snap_count = 0;
    }

    fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !unsafe { web_ready() } {
            assert!(
                self.boot.elapsed() < Duration::from_secs(18),
                "timed out waiting for local WK fixture"
            );
            return;
        }
        let pose = POSES[self.pose];
        let label = format!("{}-{}", self.mode.label(), pose.label);
        let snapshot = self.mode == Mode::Snapshot;
        let start = *self.started.get_or_insert_with(|| {
            if let Some(old) = self.frame.take() {
                window
                    .drop_image(old)
                    .expect("evict preceding stage snapshot");
            }
            let stage = CString::new(label.as_str()).unwrap();
            unsafe {
                web_place(
                    snapshot,
                    pose.x.into(),
                    pose.y.into(),
                    pose.scale.into(),
                    stage.as_ptr(),
                );
            }
            Instant::now()
        });
        let elapsed = start.elapsed().as_millis();
        if self.frame_samples < 12 {
            let now = Instant::now();
            if let Some(at) = self.frame_at.replace(now) {
                self.frame_samples += 1;
                eprintln!(
                    "gpui_render_interval_ms stage={label} ms={:.3}",
                    (now - at).as_secs_f64() * 1000.
                );
            }
        }
        if snapshot && self.snap_count < 7 && elapsed >= 250 + 400 * self.snap_count as u128 {
            unsafe {
                web_snapshot();
            }
            self.snap_count += 1;
        }
        if snapshot {
            let (mut w, mut h, mut serial) = (0, 0, 0);
            let bytes = unsafe { web_pixels(&mut w, &mut h, &mut serial) };
            if !bytes.is_null() && serial != self.serial {
                self.serial = serial;
                let data =
                    unsafe { std::slice::from_raw_parts(bytes, w as usize * h as usize * 4) }
                        .to_vec();
                let frame = image::Frame::new(image::RgbaImage::from_raw(w, h, data).unwrap());
                if let Some(old) = self.frame.replace(Arc::new(RenderImage::new([frame]))) {
                    window.drop_image(old).expect("evict preceding snapshot");
                }
                eprintln!("snapshot_scene_build stage={label} serial={serial}");
            }
        }
        let Some(output) = &self.output else {
            return;
        };
        let capture = |name: String| {
            let path = CString::new(output.join(name).as_os_str().as_encoded_bytes()).unwrap();
            unsafe { web_capture(path.as_ptr()) }
        };
        let commands = [
            (0, 95., 54.),
            (1, 220., 52.),
            (0, 95., 54.),
            (0, 95., 54.),
            (0, 95., 54.),
            (0, 95., 54.),
            (2, 104., 121.),
            (3, 104., 121.),
            (4, 155., 230.),
        ];
        if let Some(&(action, x, y)) = commands.get(self.next_action) {
            if elapsed >= 650 + 200 * self.next_action as u128 {
                self.next_action += 1;
                if action == 4 {
                    if self.pose == 0 {
                        self.failed_capture |= !capture(format!("{label}-before-scroll.png"));
                    }
                    self.scroll_at = Some(Instant::now());
                }
                unsafe {
                    web_drive(
                        action,
                        (pose.x + x * pose.scale).into(),
                        (pose.y + y * pose.scale).into(),
                    );
                }
            }
        } else if self
            .scroll_at
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(550))
        {
            self.failed_capture |= !capture(format!("{label}.png"));
            unsafe {
                web_memory();
            }
            self.auto_stage += 1;
            if self.auto_stage == 2 * POSES.len() {
                assert!(
                    !self.failed_capture,
                    "one or more own-window captures failed"
                );
                eprintln!("run_complete stages={}", self.auto_stage);
                cx.quit();
            } else {
                let mode = if self.auto_stage % 2 == 0 {
                    Mode::Child
                } else {
                    Mode::Snapshot
                };
                self.change(mode, self.auto_stage / 2);
            }
        }
    }
}

impl Render for Board {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.advance(window, cx);
        window.request_animation_frame();
        let p = POSES[self.pose];
        let Rect(bx, by, _, _) = BOARD;
        let tile = Rect(p.x - bx, p.y - by, WIDTH * p.scale, HEIGHT * p.scale);
        let blocker = Rect(
            p.x - bx + 200. * p.scale,
            p.y - by + 33. * p.scale,
            (141. * p.scale).max(18.),
            (53. * p.scale).max(12.),
        );
        let mut contents = tile
            .with(div())
            .rounded(px(15. * p.scale))
            .bg(rgb(0x25393e));
        if self.mode == Mode::Snapshot {
            if let Some(frame) = &self.frame {
                contents = contents.child(
                    img(frame.clone())
                        .size_full()
                        .object_fit(ObjectFit::Fill)
                        .rounded(px(15. * p.scale)),
                );
            }
            contents = contents
                .on_mouse_down(MouseButton::Left, move |ev, _, _| unsafe {
                    web_proxy(
                        0,
                        ((f32::from(ev.position.x) - p.x) / p.scale).into(),
                        ((f32::from(ev.position.y) - p.y) / p.scale).into(),
                    );
                })
                .on_scroll(move |ev, _, _| unsafe {
                    let delta = ev.delta.pixel_delta(px(24.));
                    web_proxy(4, (-f32::from(delta.y)).into(), 0.);
                });
        }
        let occluder = blocker
            .with(div())
            .occlude()
            .bg(rgb(0xf04c9c))
            .rounded(px(8.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                eprintln!("gpui_occluder_hit");
                cx.stop_propagation();
            });
        div()
            .size_full()
            .bg(rgb(0x121923))
            .text_color(rgb(0xe9f2f6))
            .child(Rect(32., 14., 900., 28.).with(div()).child(format!(
                "GPUI / {} / {:.0}% / {}",
                self.mode.label(),
                p.scale * 100.,
                p.label
            )))
            .child(
                Rect(32., 53., 900., 34.)
                    .with(div())
                    .flex()
                    .gap_4()
                    .child(control(
                        "child",
                        cx.listener(|this, _, _, cx| {
                            this.change(Mode::Child, this.pose);
                            cx.notify();
                        }),
                    ))
                    .child(control(
                        "snapshot + JS proxy",
                        cx.listener(|this, _, _, cx| {
                            this.change(Mode::Snapshot, this.pose);
                            cx.notify();
                        }),
                    ))
                    .children(POSES.iter().enumerate().map(|(i, pose)| {
                        control(
                            pose.label,
                            cx.listener(move |this, _, _, cx| {
                                this.change(this.mode, i);
                                cx.notify();
                            }),
                        )
                    })),
            )
            .child(
                BOARD
                    .with(div())
                    .id("board")
                    .rounded(px(30.))
                    .overflow_hidden()
                    .bg(rgb(0x263746))
                    .child(contents)
                    .child(occluder),
            )
            .child(
                Rect(32., 525., 850., 24.)
                    .with(div())
                    .child("Pink is the GPUI occluder. The child view draws above it."),
            )
    }
}

fn control(
    label: &'static str,
    listener: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .bg(rgb(0x334452))
        .rounded_md()
        .px_3()
        .py_1()
        .child(label)
        .on_mouse_down(MouseButton::Left, listener)
}

fn main() {
    assert_eq!(
        std::env::var("EASL_GUI_GUEST").as_deref(),
        Ok("agent-gui"),
        "run only in a claimed agent-gui"
    );
    let output = std::env::var_os("EASL_MAC_EVIDENCE").map(PathBuf::from);
    gpui_platform::application().run(move |cx| {
        let bounds = Bounds::centered(None, size(px(900.), px(550.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("easl GPUI mac spike".into()),
                ..Default::default()
            }),
            focus: false,
            ..Default::default()
        };
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        cx.open_window(options, move |window, cx| {
            let RawWindowHandle::AppKit(raw) =
                HasWindowHandle::window_handle(window).unwrap().as_raw()
            else {
                unreachable!()
            };
            let html = CString::new(include_str!("fixture.html")).unwrap();
            unsafe {
                web_open(raw.ns_view.as_ptr(), html.as_ptr());
            }
            cx.new(|_| Board {
                mode: Mode::Child,
                pose: 0,
                started: None,
                next_action: 0,
                frame_at: None,
                frame_samples: 0,
                scroll_at: None,
                snap_count: 0,
                serial: 0,
                frame: None,
                output,
                auto_stage: 0,
                failed_capture: false,
                boot: Instant::now(),
            })
        })
        .expect("open GPUI Metal window");
    });
}
