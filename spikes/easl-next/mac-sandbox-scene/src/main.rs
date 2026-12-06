mod broker;
mod capture;

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    ffi::c_void,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, ensure};
use broker::{Broker, Feed, Frame, HEIGHT, Input, Stamp, WIDTH};
use capture::Capture;
use gpui::{
    App, AsyncApp, Bounds, Context, Corners, CursorHideMode, Div, FocusHandle, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, Point, RenderImage, ScrollEvent, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowOptions, WindowingRequest, canvas, div, prelude::*, px, rgb, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

unsafe extern "C" {
    fn scene_watch();
    fn scene_guard() -> bool;
    fn scene_unwatch() -> bool;
    fn scene_attach(view: *mut c_void, header: Rect, board: Rect, footer: Rect, radius: f32) -> u32;
    fn scene_owner(window: u32) -> bool;
    fn scene_redraw();
    fn scene_drive(kind: u32, x: f64, y: f64, value: i32, keycode: u16);
    fn scene_stop();
}

const VIEW_W: f32 = 640.;
const VIEW_H: f32 = 468.;
const HEADER: Rect = Rect::new(28., 20., 572., 48.);
const BOARD: Rect = Rect::new(28., 82., 572., 332.);
const FOOTER: Rect = Rect::new(28., 428., 572., 28.);
const PAGE: Rect = Rect::new(0., 0., WIDTH as f32, HEIGHT as f32);
const COVER: Rect = Rect::new(218., 78., 114., 76.);
const BOARD_R: f32 = 26.;
const TILE_R: f32 = 12.;
const COVER_R: f32 = 8.;
const TICK: Duration = Duration::from_millis(22);

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect { x: f32, y: f32, w: f32, h: f32 }

impl Rect {
    const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    fn contains(self, (x, y): (f32, f32), radius: f32) -> bool {
        let (x, y) = (x - self.x, y - self.y);
        if !(0. ..self.w).contains(&x) || !(0. ..self.h).contains(&y) {
            return false;
        }
        let dx = x - x.clamp(radius, self.w - radius);
        let dy = y - y.clamp(radius, self.h - radius);
        dx * dx + dy * dy <= radius * radius
    }

    fn div(self) -> Div {
        div().absolute().left(px(self.x)).top(px(self.y)).w(px(self.w)).h(px(self.h))
    }
}

#[derive(Clone, Copy)]
struct Pose { name: &'static str, x: f32, y: f32, scale: f32, live: bool }

const FULL: Pose = Pose { name: "full", x: 54., y: 112., scale: 1., live: true };
const PAN100: Pose = Pose { name: "pan100", x: 10., y: 70., scale: 1., live: true };
const PAN50: Pose = Pose { name: "pan50", x: 5., y: 70., scale: 0.5, live: true };
const CARD10: Pose = Pose { name: "card10", x: 54., y: 112., scale: 0.1, live: false };

impl Pose {
    fn world(self, x: f32, y: f32) -> (f32, f32) {
        (self.x + x * self.scale, self.y + y * self.scale)
    }

    fn local(self, (x, y): (f32, f32)) -> (f32, f32) {
        ((x - self.x) / self.scale, (y - self.y) / self.scale)
    }

    fn within_board(self, rect: Rect) -> Div {
        let (x, y) = self.world(rect.x, rect.y);
        Rect::new(x - BOARD.x, y - BOARD.y, rect.w * self.scale, rect.h * self.scale).div()
    }

    fn hit(self, at: (f32, f32)) -> Hit {
        let local = self.local(at);
        if !BOARD.contains(at, BOARD_R) {
            Hit::BoardClip
        } else if !PAGE.contains(local, TILE_R) {
            Hit::Board
        } else if !self.live {
            Hit::Card
        } else if COVER.contains(local, COVER_R) {
            Hit::Cover
        } else {
            Hit::Browser
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit { Browser, Cover, BoardClip, Board, Card }

#[derive(Clone, Copy, Debug)]
enum Probe {
    Click((f32, f32), Hit),
    Key(u8, u16),
    Wheel((f32, f32), i32),
}

impl Probe {
    fn dispatch(self) {
        let (kind, (x, y), value, keycode) = match self {
            Self::Click(at, _) => (0, at, 0, 0),
            Self::Key(letter, code) => (1, (0., 0.), letter.into(), code),
            Self::Wheel(at, delta) => (2, at, delta, 0),
        };
        unsafe { scene_drive(kind, x.into(), y.into(), value, keycode) };
    }
}

const TYPE_SPIKE: [Probe; 5] = [
    Probe::Key(b's', 1), Probe::Key(b'p', 35), Probe::Key(b'i', 34),
    Probe::Key(b'k', 40), Probe::Key(b'e', 14),
];

struct Scene {
    pose: Pose,
    focus: FocusHandle,
    image: Option<(u64, Arc<RenderImage>)>,
    painted_serial: Rc<Cell<u64>>,
    input: mpsc::Sender<Input>,
    probe: Option<Probe>,
    receipt: Option<Result<()>>,
    browser_focus: bool,
}

fn xy(point: Point<Pixels>) -> (f32, f32) {
    (point.x.as_f32(), point.y.as_f32())
}

fn same_point(a: (f32, f32), b: (f32, f32)) -> bool {
    (a.0 - b.0).abs() < 0.25 && (a.1 - b.1).abs() < 0.25
}

impl Scene {
    fn forward(&self, input: Input) -> Result<()> {
        self.input.send(input).context("CEF broker command pipe closed")
    }

    fn click(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(Probe::Click(expected_at, expected_hit)) = self.probe else { return };
        let at = xy(event.position);
        let hit = self.pose.hit(at);
        let (x, y) = self.local_int(at);
        let matches = same_point(at, expected_at) && hit == expected_hit;
        self.browser_focus = matches && hit == Hit::Browser;
        let result = if !matches {
            Err(anyhow::anyhow!("click mismatch: at={at:?} hit={hit:?}"))
        } else if self.browser_focus {
            self.forward(Input::Click(x, y))
        } else {
            Ok(())
        };
        eprintln!("GPUI_CLICK stage={} owner={hit:?} world={at:?} cef=({x},{y}) forwarded={} route=appkit_own_view",
            self.pose.name, self.browser_focus && result.is_ok());
        self.receipt = Some(result);
        self.probe = None;
        cx.stop_propagation();
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(Probe::Key(expected, _)) = self.probe else { return };
        let actual = event.keystroke.key_char.as_deref();
        let result = if !self.browser_focus || !self.pose.live {
            Err(anyhow::anyhow!("key has no browser input owner"))
        } else if actual.map(str::as_bytes) != Some(&[expected]) {
            Err(anyhow::anyhow!("AppKit keyboard layout produced {actual:?} instead of {}", char::from(expected)))
        } else {
            self.forward(Input::Key(expected))
        };
        eprintln!("GPUI_KEY stage={} actual={actual:?} forwarded={} route=appkit_own_view", self.pose.name, result.is_ok());
        self.receipt = Some(result);
        self.probe = None;
        cx.stop_propagation();
    }

    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(Probe::Wheel(expected_at, expected_delta)) = self.probe else { return };
        let at = xy(event.position);
        let hit = self.pose.hit(at);
        let (x, y) = self.local_int(at);
        let dy = event.delta.pixel_delta(px(24.)).y.as_f32().round() as i32;
        let result = if same_point(at, expected_at) && hit == Hit::Browser && dy.signum() == expected_delta.signum() {
            self.forward(Input::Wheel(x, y, dy))
        } else {
            Err(anyhow::anyhow!("wheel mismatch: at={at:?} hit={hit:?} dy={dy}"))
        };
        eprintln!("GPUI_WHEEL stage={} owner={hit:?} world={at:?} cef=({x},{y}) dy={dy} forwarded={} route=appkit_own_view",
            self.pose.name, result.is_ok());
        self.receipt = Some(result);
        self.probe = None;
        cx.stop_propagation();
    }

    fn local_int(&self, at: (f32, f32)) -> (i32, i32) {
        let (x, y) = self.pose.local(at);
        (x.floor() as i32, y.floor() as i32)
    }
}

impl Render for Scene {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.request_animation_frame();
        let p = self.pose;
        let mut tile = p.within_board(PAGE).rounded(px(TILE_R * p.scale));
        let mut board = BOARD.div().bg(rgb(0x253550)).overflow_hidden();
        if p.live {
            tile = tile.bg(rgb(0x243a41));
            if let Some((serial, frame)) = self.image.clone() {
                let painted_serial = self.painted_serial.clone();
                tile = tile.child(canvas(|_, _, _| {}, move |bounds, (), window, _| {
                    window.paint_image(bounds, bounds, Corners::all(px(TILE_R * p.scale)), frame, 0, false)
                        .expect("paint CEF BGRA frame in GPUI");
                    painted_serial.set(serial);
                }).size_full());
            }
            board = board.child(tile).child(p.within_board(COVER)
                .rounded(px(COVER_R * p.scale)).bg(rgb(0xed4a96)).p(px(6. * p.scale))
                .text_size(px(14. * p.scale)).child("GPUI cover"));
        } else {
            board = board.child(tile.bg(rgb(0x326a8e)).flex().items_center().justify_center()
                .text_size(px(9.)).child("CARD"))
                .child(Rect::new(82., 31., 400., 24.).div().child("Native card. Browser input off."));
        }
        div().size_full().relative().text_color(rgb(0xebf3ff))
            .track_focus(&self.focus)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::click))
            .on_key_down(cx.listener(Self::key))
            .on_scroll(cx.listener(Self::scroll))
            .child(HEADER.div().bg(rgb(0x19243b)).flex().items_center().px_4().child(format!(
                "Easl / GPUI + Metal   |   {}   |   {:.0}% {}", p.name, p.scale * 100.,
                if p.live { "CEF tile" } else { "native card" },
            )))
            .child(board)
            .child(FOOTER.div().bg(rgb(0x19243b)).flex().items_center().px_4().text_size(px(13.))
                .child("CEF source: 480 × 280 BGRA pixels. Pink owns input. Rounded board clips content."))
    }
}

struct Journey {
    win: WindowHandle<Scene>,
    window_id: u32,
    painted_serial: Rc<Cell<u64>>,
    feed: Arc<Mutex<Feed>>,
    capture: Capture,
    stamp: Option<Stamp>,
    capture_ids: HashSet<String>,
    snapshot_ids: HashSet<String>,
    blocked: u32,
}

impl Journey {
    fn update_frame(&mut self, cx: &mut AsyncApp) -> Result<()> {
        ensure!(unsafe { scene_guard() }, "non-key, inactive app invariant failed");
        let frame = {
            let mut feed = self.feed.lock().unwrap();
            ensure!(!feed.ended, "CEF frame pipe closed before scene completed");
            feed.latest.take()
        };
        if let Some(Frame(stamp, bytes)) = frame {
            self.win.update(cx, |scene, window, cx| -> Result<()> {
                if scene.pose.live {
                    // RenderImage uses BGRA byte order, even though image::Frame calls its buffer RgbaImage.
                    let image = image::RgbaImage::from_raw(WIDTH, HEIGHT, bytes).expect("fixed frame size");
                    let frame = Arc::new(RenderImage::new([image::Frame::new(image)]));
                    if let Some((_, old)) = scene.image.replace((stamp.serial, frame)) {
                        window.drop_image(old)?;
                    }
                    if self.stamp.is_none() {
                        eprintln!("GPUI_FRAME_IMPORT width={WIDTH} height={HEIGHT} format=BGRA serial={} renderer_tag={:#08x}", stamp.serial, stamp.tag);
                    }
                    self.stamp = Some(stamp);
                    cx.notify();
                    unsafe { scene_redraw() };
                }
                Ok(())
            })??;
        }
        Ok(())
    }

    async fn settle(&mut self, cx: &mut AsyncApp, ms: u64) -> Result<()> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            self.update_frame(cx)?;
            cx.background_executor().timer(TICK).await;
        }
        Ok(())
    }

    async fn idle_frame(&mut self, cx: &mut AsyncApp, other_dot: Option<u32>) -> Result<u32> {
        let deadline = Instant::now() + Duration::from_secs(18);
        loop {
            self.update_frame(cx)?;
            if let Some(x) = self.stamp.and_then(|s| s.dot_x)
                && other_dot.is_none_or(|other| x.abs_diff(other) > 25)
            {
                return Ok(x);
            }
            ensure!(Instant::now() < deadline, "no distinct CEF animation frame arrived");
            cx.background_executor().timer(TICK).await;
        }
    }

    async fn pose(&mut self, cx: &mut AsyncApp, pose: Pose) -> Result<()> {
        self.win.update(cx, |scene, window, cx| -> Result<()> {
            scene.pose = pose;
            scene.browser_focus = false;
            if !pose.live && let Some((_, image)) = scene.image.take() {
                window.drop_image(image)?;
            }
            cx.notify();
            Ok(())
        })??;
        unsafe { scene_redraw() };
        eprintln!("GPUI_POSE stage={} x={} y={} scale={} live={}", pose.name, pose.x, pose.y, pose.scale, pose.live);
        self.settle(cx, 200).await
    }

    async fn probe(&mut self, cx: &mut AsyncApp, pose: Pose, probe: Probe) -> Result<()> {
        if let Probe::Click(at, hit) = probe {
            ensure!(pose.hit(at) == hit, "script click {at:?} no longer targets {hit:?}");
            if hit == Hit::BoardClip {
                ensure!(PAGE.contains(pose.local(at), TILE_R), "clipped probe must overlap the unmasked tile");
            }
        }
        self.win.update(cx, |scene, _, _| {
            scene.probe = Some(probe);
            scene.receipt = None;
        })?;
        probe.dispatch();
        let deadline = Instant::now() + Duration::from_millis(480);
        let receipt = loop {
            self.update_frame(cx)?;
            if let Some(receipt) = self.win.update(cx, |scene, _, _| scene.receipt.take())? {
                break receipt;
            }
            if Instant::now() >= deadline {
                self.win.update(cx, |scene, _, _| scene.probe = None)?;
                break Err(anyhow::anyhow!("no GPUI callback from AppKit"));
            }
            cx.background_executor().timer(TICK).await;
        };
        if let Err(error) = receipt {
            self.blocked += 1;
            eprintln!("GPUI_INPUT_BLOCKED stage={} probe={probe:?} reason={error:#}", pose.name);
        }
        self.settle(cx, 90).await
    }

    async fn shot(&mut self, cx: &AsyncApp, stage: &'static str, live: bool) -> Result<()> {
        // Pin the imported frame until the capture returns, so the pictured dot matches the receipt.
        if live {
            let Stamp { serial, tag, dot_x } = self.stamp.context("no imported CEF frame")?;
            let deadline = Instant::now() + Duration::from_secs(3);
            while self.painted_serial.get() != serial {
                ensure!(Instant::now() < deadline, "GPUI did not paint pinned CEF frame {serial}");
                ensure!(unsafe { scene_guard() }, "app became active or key before capture {stage}");
                cx.background_executor().timer(TICK).await;
            }
            eprintln!("GPUI_CAPTURE_FRAME stage={stage} serial={serial} renderer_tag={tag:#08x} dot_x={dot_x:?}");
        }
        cx.background_executor().timer(Duration::from_millis(120)).await;
        let window = self.window_id;
        ensure!(unsafe { scene_owner(window) }, "cannot verify exact own-window capture target {window}");
        let capture = self.capture.clone();
        if let Some((id, snapshot)) = cx.background_executor().spawn(async move {
            capture.capture(stage, window)
        }).await? {
            ensure!(self.capture_ids.insert(id) && self.snapshot_ids.insert(snapshot), "duplicate CuaDriver capture receipt");
        }
        ensure!(unsafe { scene_guard() }, "app became active or key during capture {stage}");
        Ok(())
    }

    async fn run(&mut self, cx: &mut AsyncApp) -> Result<()> {
        eprintln!("GPUI_INPUT_METHOD route=appkit_own_view physical_hid=false ime=false");
        self.pose(cx, FULL).await?;
        let dot = self.idle_frame(cx, None).await?;
        self.shot(cx, "full-idle-a", true).await?;
        self.idle_frame(cx, Some(dot)).await?;
        self.shot(cx, "full-idle-b", true).await?;

        self.probe(cx, FULL, Probe::Click(FULL.world(270., 116.), Hit::Cover)).await?;
        self.probe(cx, FULL, Probe::Click(FULL.world(106., 54.), Hit::Browser)).await?;
        for key in TYPE_SPIKE { self.probe(cx, FULL, key).await?; }
        self.probe(cx, FULL, Probe::Wheel(FULL.world(360., 190.), -132)).await?;
        self.settle(cx, 350).await?;
        self.shot(cx, FULL.name, true).await?;

        self.pose(cx, PAN100).await?;
        self.probe(cx, PAN100, Probe::Click((30., 84.), Hit::BoardClip)).await?;
        self.probe(cx, PAN100, Probe::Click(PAN100.world(270., 116.), Hit::Cover)).await?;
        self.probe(cx, PAN100, Probe::Click(PAN100.world(346., 54.), Hit::Browser)).await?;
        for key in TYPE_SPIKE { self.probe(cx, PAN100, key).await?; }
        self.probe(cx, PAN100, Probe::Wheel(PAN100.world(360., 190.), -132)).await?;
        self.settle(cx, 350).await?;
        self.shot(cx, PAN100.name, true).await?;

        self.pose(cx, PAN50).await?;
        self.probe(cx, PAN50, Probe::Click((30., 84.), Hit::BoardClip)).await?;
        self.probe(cx, PAN50, Probe::Click(PAN50.world(270., 116.), Hit::Cover)).await?;
        self.probe(cx, PAN50, Probe::Click(PAN50.world(240., 54.), Hit::Browser)).await?;
        for key in TYPE_SPIKE { self.probe(cx, PAN50, key).await?; }
        self.probe(cx, PAN50, Probe::Wheel(PAN50.world(360., 190.), -132)).await?;
        self.settle(cx, 350).await?;
        self.shot(cx, PAN50.name, true).await?;

        self.pose(cx, CARD10).await?;
        self.probe(cx, CARD10, Probe::Click(CARD10.world(240., 140.), Hit::Card)).await?;
        self.shot(cx, CARD10.name, false).await?;
        eprintln!("GPUI_JOURNEY_COMPLETE captures=6 input_blocked={} route=appkit_own_view", self.blocked);
        Ok(())
    }
}

fn absolute_env(name: &str) -> Result<PathBuf> {
    let path = PathBuf::from(std::env::var_os(name).with_context(|| format!("missing {name}"))?);
    ensure!(path.is_absolute(), "{name} must be an absolute path");
    Ok(path)
}

fn main() -> Result<()> {
    ensure!(std::env::var("EASL_GUI_GUEST").as_deref() == Ok("agent-gui"), "run only in claimed agent-gui");
    let output = absolute_env("EASL_SCENE_OUTPUT")?;
    ensure!(output.is_dir(), "EASL_SCENE_OUTPUT must be an existing evidence directory");
    absolute_env("EASL_CEF_SENTINEL")?;
    let path = absolute_env("EASL_CEF_BROKER")?;
    let capture = Capture::new(output);
    let broker = Broker::start(&path)?;
    let (feed, input, for_scene) = (broker.feed.clone(), broker.input.clone(), capture.clone());
    let outcome = Rc::new(RefCell::new(None));
    let for_app = outcome.clone();
    unsafe { scene_watch() };
    gpui_platform::application().with_windowing(WindowingRequest::Headless).run(move |cx: &mut App| {
        cx.set_cursor_hide_mode(CursorHideMode::Never);
        let painted_serial = Rc::new(Cell::new(0));
        let opened = (|| -> Result<_> {
            let bounds = Bounds::centered(None, size(px(VIEW_W), px(VIEW_H)), cx);
            let win = cx.open_window(WindowOptions {
                focus: false,
                titlebar: None,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            }, |_, cx| cx.new(|cx| Scene {
                pose: FULL, focus: cx.focus_handle(), image: None, input,
                painted_serial: painted_serial.clone(),
                probe: None, receipt: None, browser_focus: false,
            }))?;
            let window_id = win.update(cx, |scene, window, cx| -> Result<u32> {
                let handle = HasWindowHandle::window_handle(window)
                    .map_err(|error| anyhow::anyhow!("own window handle: {error}"))?;
                let RawWindowHandle::AppKit(raw) = handle.as_raw() else {
                    anyhow::bail!("GPUI did not create an AppKit view");
                };
                let id = unsafe {
                    scene_attach(raw.ns_view.as_ptr(), HEADER, BOARD, FOOTER, BOARD_R)
                };
                ensure!(id != 0, "non-key GPUI CAMetalLayer attachment failed");
                for_scene.identify(id, window.scale_factor())?;
                // GPUI's internal key dispatch target. This does not make the NSWindow key.
                scene.focus.focus(window, cx);
                Ok(id)
            })??;
            Ok((win, window_id))
        })();
        match opened {
            Ok((win, window_id)) => {
                let mut journey = Journey {
                    win, window_id, painted_serial, feed, capture: for_scene, stamp: None,
                    capture_ids: HashSet::new(), snapshot_ids: HashSet::new(), blocked: 0,
                };
                cx.spawn(async move |cx| {
                    *for_app.borrow_mut() = Some(journey.run(cx).await);
                    unsafe { scene_stop() };
                }).detach();
            }
            Err(error) => {
                *for_app.borrow_mut() = Some(Err(error));
                unsafe { scene_stop() };
            }
        }
    });
    let focus_ok = unsafe { scene_unwatch() };
    let broker_exit = broker.finish();
    let cua_exit = capture.end_session();
    outcome.borrow_mut().take().context("AppKit stopped before GPUI journey completed")??;
    ensure!(focus_ok, "the GPUI app became active or key");
    broker_exit?;
    cua_exit?;
    eprintln!("GPUI_EXIT status=clean");
    Ok(())
}
