use crate::osr::{Engine, HEIGHT, WIDTH};
use cef::{BrowserHost, ImplBrowserHost, MouseButtonType, MouseEvent};
use gpui::{
    App, Bounds, Context, Corners, Div, ElementInputHandler, Entity, FocusHandle, MouseButton,
    Pixels, Point, RenderImage, Window, WindowBounds, WindowOptions, canvas, div, prelude::*, px,
    rgb, size,
};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

const BOARD: Region = Region {
    x: 28.,
    y: 82.,
    w: 572.,
    h: 332.,
};
const PAGE: Region = Region {
    x: 0.,
    y: 0.,
    w: WIDTH as f32,
    h: HEIGHT as f32,
};
const COVER: Region = Region {
    x: 225.,
    y: 92.,
    w: 114.,
    h: 90.,
};
const RADIUS: f32 = 12.;

#[derive(Clone, Copy)]
struct Region {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Region {
    fn has(self, x: f32, y: f32, r: f32) -> bool {
        let (x, y) = (x - self.x, y - self.y);
        if !(0. ..self.w).contains(&x) || !(0. ..self.h).contains(&y) {
            return false;
        }
        let dx = x - x.clamp(r, self.w - r);
        let dy = y - y.clamp(r, self.h - r);
        dx * dx + dy * dy <= r * r
    }

    fn div(self) -> Div {
        div()
            .absolute()
            .left(px(self.x))
            .top(px(self.y))
            .w(px(self.w))
            .h(px(self.h))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Pose {
    Full,
    Panned,
    Live10,
    Card10,
    Detached,
}

impl Pose {
    fn transform(self) -> TileTransform {
        let (x, y, scale) = match self {
            Self::Full | Self::Detached => (54., 112., 1.),
            Self::Panned => (-10., 154., 0.5),
            Self::Live10 | Self::Card10 => (54., 112., 0.1),
        };
        TileTransform { x, y, scale }
    }

    fn live(self) -> bool {
        matches!(self, Self::Full | Self::Panned | Self::Live10)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Panned => "panned",
            Self::Live10 => "live10",
            Self::Card10 => "card10",
            Self::Detached => "detached",
        }
    }
}

#[derive(Clone, Copy)]
struct TileTransform {
    x: f32,
    y: f32,
    scale: f32,
}

impl TileTransform {
    fn within_board(self, region: Region) -> Region {
        Region {
            x: self.x - BOARD.x + self.scale * region.x,
            y: self.y - BOARD.y + self.scale * region.y,
            w: self.scale * region.w,
            h: self.scale * region.h,
        }
    }

    fn local(self, point: Point<Pixels>) -> (f32, f32) {
        (
            (point.x.as_f32() - self.x) / self.scale,
            (point.y.as_f32() - self.y) / self.scale,
        )
    }

    fn mouse(self, point: Point<Pixels>) -> MouseEvent {
        let (x, y) = self.local(point);
        MouseEvent {
            x: x.floor() as i32,
            y: y.floor() as i32,
            modifiers: 0,
        }
    }
}

enum Hit {
    Browser,
    Cover,
    NativeTile,
    Board,
}

pub(super) struct Scene {
    pose: Pose,
    focus: FocusHandle,
    browser_pressed: Option<TileTransform>,
    frames: [Option<Arc<RenderImage>>; 2],
    // CEF pumps Win32 input. Event handlers must not borrow the engine.
    browser: Option<BrowserHost>,
}

impl Scene {
    pub(super) fn focused_browser(&self, window: &Window) -> Option<(&BrowserHost, &'static str)> {
        if self.pose.live() && self.focus.is_focused(window) {
            return self.browser.as_ref().map(|host| (host, self.pose.name()));
        }
        None
    }

    fn hit(&self, point: Point<Pixels>) -> Hit {
        let (x, y) = self.pose.transform().local(point);
        if !BOARD.has(point.x.as_f32(), point.y.as_f32(), 0.) || !PAGE.has(x, y, RADIUS) {
            Hit::Board
        } else if !self.pose.live() {
            Hit::NativeTile
        } else if COVER.has(x, y, RADIUS) {
            Hit::Cover
        } else {
            Hit::Browser
        }
    }

    fn set_pose(&mut self, next: Pose, window: &mut Window, cx: &mut Context<Self>) {
        if self.pose == Pose::Detached {
            return;
        }
        window.blur(cx);
        if let Some(host) = &self.browser {
            if self.browser_pressed.take().is_some() {
                host.send_capture_lost_event();
            }
            host.set_focus(0);
            if self.pose.live() != next.live() {
                host.was_hidden(i32::from(!next.live()));
            }
        }
        self.pose = next;
        println!("POSE {}", next.name());
        if next == Pose::Detached {
            self.browser = None;
            for frame in &mut self.frames {
                if let Some(frame) = frame.take() {
                    window.drop_image(frame).expect("evict CEF image");
                }
            }
            println!("TRANSPORT_DETACHED");
        }
        cx.notify();
    }

    fn release(&mut self, point: Point<Pixels>) {
        if let Some(transform) = self.browser_pressed.take()
            && let Some(host) = &self.browser
        {
            host.send_mouse_click_event(Some(&transform.mouse(point)), MouseButtonType::LEFT, 1, 1);
        }
    }
}

fn with_frame(
    base: Div,
    radius: f32,
    image: Option<Arc<RenderImage>>,
    label: &'static str,
    input: Option<(FocusHandle, Entity<Scene>)>,
) -> Div {
    let Some(image) = image else { return base };
    base.child(
        canvas(
            |_, _, _| {},
            move |bounds, (), window, cx| {
                if let Some((focus, view)) = input {
                    window.handle_input(&focus, ElementInputHandler::new(bounds, view), cx);
                }
                let start = Instant::now();
                window
                    .paint_image(bounds, bounds, Corners::all(px(radius)), image, 0, false)
                    .expect("GPUI CEF image paint");
                println!(
                    "GPUI_PAINT_IMAGE_US tile={label} us={}",
                    start.elapsed().as_micros()
                );
            },
        )
        .size_full(),
    )
}

impl Render for Scene {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div()
            .size_full()
            .bg(rgb(0x182239))
            .text_color(rgb(0xffffff))
            .child(
                Region {
                    x: 4.,
                    y: 68.,
                    w: 16.,
                    h: 16.,
                }
                .div()
                .bg(rgb(0xffce35)),
            );
        for (i, (text, pose)) in [
            ("100%", Pose::Full),
            ("50% pan", Pose::Panned),
            ("10% live", Pose::Live10),
            ("10% card", Pose::Card10),
            ("Detach", Pose::Detached),
        ]
        .into_iter()
        .enumerate()
        {
            root = root.child(
                Region {
                    x: 28. + 90. * i as f32,
                    y: 19.,
                    w: 76.,
                    h: 32.,
                }
                .div()
                .id(i)
                .rounded_md()
                .bg(rgb(0x39465f))
                .flex()
                .items_center()
                .justify_center()
                .child(text)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| this.set_pose(pose, window, cx)),
                ),
            );
        }

        let tx = self.pose.transform();
        let radius = RADIUS * tx.scale;
        let mut tile = tx.within_board(PAGE).div().rounded(px(radius));
        let mut viewport = BOARD
            .div()
            .id("board")
            .bg(rgb(0x253550))
            .overflow_hidden()
            .track_focus(&self.focus);
        if self.pose.live() {
            // Both Win32 pumps dispatch WM_CHAR; only GPUI's pump handles its key-down hook.
            let input = self
                .focused_browser(window)
                .map(|_| (self.focus.clone(), cx.entity()));
            tile = with_frame(tile, radius, self.frames[0].clone(), "browser", input);
            viewport = viewport.child(tile).child(
                tx.within_board(COVER)
                    .div()
                    .rounded(px(radius))
                    .bg(rgb(0xd93e57))
                    .text_size(px(16. * tx.scale))
                    .child("Native card"),
            );
        } else {
            viewport = viewport.child(tile.bg(rgb(if self.pose == Pose::Detached {
                0x724459
            } else {
                0x326a8e
            })));
        }
        if self.pose != Pose::Detached {
            let fixture = TileTransform {
                x: 472.,
                y: 143.,
                scale: 0.30,
            };
            viewport = viewport.child(with_frame(
                fixture.within_board(PAGE).div(),
                RADIUS * fixture.scale,
                self.frames[1].clone(),
                "fixture",
                None,
            ));
        }

        root.child(
            viewport
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                        window.prevent_default();
                        let was_focused = this.focus.is_focused(window);
                        let host = this.browser.as_ref();
                        match this.hit(event.position) {
                            Hit::Browser => {
                                if let Some(host) = host {
                                    let transform = this.pose.transform();
                                    this.focus.focus(window, cx);
                                    host.set_focus(1);
                                    host.send_mouse_click_event(
                                        Some(&transform.mouse(event.position)),
                                        MouseButtonType::LEFT,
                                        0,
                                        1,
                                    );
                                    this.browser_pressed = Some(transform);
                                }
                            }
                            hit => {
                                window.blur(cx);
                                if let Some(host) = host {
                                    host.set_focus(0);
                                }
                                match hit {
                                    Hit::Cover => println!("NATIVE_CARD_CLICK"),
                                    Hit::NativeTile => println!("NATIVE_TILE_CLICK"),
                                    _ => {}
                                }
                            }
                        }
                        if was_focused != this.focus.is_focused(window) {
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, event: &gpui::MouseUpEvent, _, _| {
                        this.release(event.position)
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, event: &gpui::MouseUpEvent, _, _| {
                        this.release(event.position)
                    }),
                )
                .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _, _| {
                    if matches!(this.hit(event.position), Hit::Browser)
                        && let Some(host) = &this.browser
                    {
                        let delta = event.delta.pixel_delta(px(36.));
                        host.send_mouse_wheel_event(
                            Some(&this.pose.transform().mouse(event.position)),
                            delta.x.as_f32() as i32,
                            delta.y.as_f32() as i32,
                        );
                    }
                })),
        )
    }
}

pub(super) fn run(engine: Engine) -> i32 {
    env_logger::init();
    let engine = Rc::new(RefCell::new(engine));
    let for_window = engine.clone();
    gpui_platform::application().run(move |cx: &mut App| {
        let win = cx
            .open_window(
                WindowOptions {
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("Easl sandboxed Windows scene".into()),
                        ..Default::default()
                    }),
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(640.), px(440.)),
                        cx,
                    ))),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|cx| Scene {
                        pose: Pose::Full,
                        focus: cx.focus_handle(),
                        browser_pressed: None,
                        frames: [None, None],
                        browser: None,
                    })
                },
            )
            .expect("open GPUI window");
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        cx.activate(true);
        win.update(cx, |_, window, _| {
            println!(
                "GPUI_WINDOW scale={} gpu={:?}",
                window.scale_factor(),
                window.gpu_specs()
            );
            println!("POSE full");
        })
        .expect("record GPUI window");
        cx.spawn(async move |cx| {
            loop {
                match win.update(cx, |view, _, _| view.pose == Pose::Detached) {
                    Ok(true) => {
                        for_window.borrow_mut().stop();
                        break;
                    }
                    Err(_) => break,
                    Ok(false) => {}
                }
                let frames = for_window.borrow_mut().pump();
                if frames.iter().any(Option::is_some)
                    && win
                        .update(cx, |view, window, cx| {
                            if view.pose == Pose::Detached {
                                return;
                            }
                            if view.browser.is_none() && frames[0].is_some() {
                                view.browser = for_window.borrow().browser().cloned();
                            }
                            for (i, frame) in frames.into_iter().enumerate() {
                                if let Some(frame) = frame {
                                    if let Some(old) = view.frames[i].replace(frame.image) {
                                        window.drop_image(old).expect("evict previous CEF frame");
                                    }
                                    println!(
                                        "CEF_PAINT_TO_GPUI_INSTALL_US tile={} us={}",
                                        if i == 0 { "browser" } else { "fixture" },
                                        frame.arrived.elapsed().as_micros()
                                    );
                                }
                            }
                            cx.notify();
                        })
                        .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(12))
                    .await;
            }
        })
        .detach();
    });
    engine.borrow_mut().stop();
    0
}
