#[cfg(feature = "cef-osr")]
mod osr;

use gpui::{
    App, Bounds, Context, Div, MouseButton, Window, WindowBounds, WindowOptions, div, prelude::*,
    px, rgb, size,
};
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, WindowHandle};
use std::{cell::Cell, rc::Rc, time::Instant};
use windows_sys::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, RGN_AND, SetWindowRgn,
};
use wry::{Rect, WebView, WebViewBuilder, WebViewExtWindows, dpi::*};

const LEFT: f32 = 28.;
const TOP: f32 = 82.;
const RIGHT: f32 = 600.;
const BOTTOM: f32 = 414.;

struct ParentWindow(RawWindowHandle);

impl HasWindowHandle for ParentWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        Ok(unsafe { WindowHandle::borrow_raw(self.0) })
    }
}

#[derive(Clone, Copy)]
struct Camera {
    zoom: u32,
    pan: bool,
}

impl Camera {
    fn tile(self) -> (f32, f32, f32) {
        if self.pan {
            (-10., 154., self.zoom as f32 / 100.)
        } else {
            (54., 112., self.zoom as f32 / 100.)
        }
    }
}

struct Scene {
    camera: Camera,
    browser: Option<WebView>,
    canvas: bool,
    #[cfg(feature = "cef-osr")]
    osr: OsrTile,
}

#[cfg(feature = "cef-osr")]
struct OsrTile {
    focus: gpui::FocusHandle,
    frame: Option<std::sync::Arc<gpui::RenderImage>>,
    host: Option<cef::BrowserHost>,
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Div {
    div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))
}

impl Scene {
    fn apply_browser(&self, dpi: f32) -> wry::Result<()> {
        let Some(web) = &self.browser else {
            return Ok(());
        };
        let (x, y, s) = self.camera.tile();
        web.set_bounds(Rect {
            position: LogicalPosition::new(x, y).into(),
            size: LogicalSize::new(400. * s, 266. * s).into(),
        })?;
        let controller = web.controller();
        let mut hwnd = Default::default();
        unsafe { controller.ParentWindow(&mut hwnd)? };
        let screen = |n: f32| (n * dpi).round() as i32;
        let zoom = web.zoom(s as f64);
        println!("WEBVIEW2_ZOOM_REQUEST factor={s} result={zoom:?}");
        let diameter = screen(24. * s).max(1);
        unsafe {
            let round =
                CreateRoundRectRgn(0, 0, screen(400. * s), screen(266. * s), diameter, diameter);
            let clip = CreateRectRgn(
                screen(LEFT - x),
                screen(TOP - y),
                screen(RIGHT - x),
                screen(BOTTOM - y),
            );
            let clipped =
                !round.is_null() && !clip.is_null() && CombineRgn(round, round, clip, RGN_AND) != 0;
            DeleteObject(clip);
            if !clipped || SetWindowRgn(hwnd.0, round, 1) == 0 {
                DeleteObject(round);
                eprintln!("ERROR HWND clip: {}", std::io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

impl Render for Scene {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let start = Instant::now();
        let camera = self.camera;
        let (x, y, s) = camera.tile();
        let mut root = div()
            .size_full()
            .bg(rgb(0x182239))
            .text_color(rgb(0xffffff));
        root = root.child(rect(4., 68., 16., 16.).bg(rgb(0xffce35)));
        for (i, text, zoom) in [
            (0, "100%", Some(100)),
            (1, "50%", Some(50)),
            (2, "10%", Some(10)),
            (3, "Pan", None),
        ] {
            root = root.child(
                rect(28. + 90. * i as f32, 19., 76., 32.)
                    .id(i)
                    .rounded_md()
                    .bg(rgb(0x39465f))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(text)
                    .on_mouse_down(
                        MouseButton::Left,
                        _cx.listener(move |this, _, win, cx| {
                            let input = Instant::now();
                            if let Some(zoom) = zoom {
                                this.camera = Camera { zoom, pan: false };
                            } else {
                                this.camera.pan = !this.camera.pan;
                            }
                            if let Err(error) = this.apply_browser(win.scale_factor()) {
                                eprintln!("ERROR HWND layout: {error:#}");
                            }
                            println!("CAMERA zoom={} pan={}", this.camera.zoom, this.camera.pan);
                            if let Some(web) = &this.browser {
                                let controller = web.controller();
                                let zoom = this.camera.zoom;
                                cx.spawn(async move |_, cx| {
                                    cx.background_executor()
                                        .timer(std::time::Duration::from_millis(300))
                                        .await;
                                    let mut factor = 0.;
                                    match unsafe { controller.ZoomFactor(&mut factor) } {
                                        Ok(()) => println!(
                                            "WEBVIEW2_SETTLED_ZOOM requested={zoom} factor={factor}"
                                        ),
                                        Err(error) => {
                                            eprintln!("ERROR WebView2 ZoomFactor: {error:#}")
                                        }
                                    }
                                })
                                .detach();
                            }
                            win.on_next_frame(move |_, _| {
                                println!(
                                    "NATIVE_INPUT_TO_NEXT_FRAME_CALLBACK_US {}",
                                    input.elapsed().as_micros()
                                )
                            });
                            cx.notify();
                        }),
                    ),
            );
        }
        let mut viewport = rect(LEFT, TOP, RIGHT - LEFT, BOTTOM - TOP)
            .overflow_hidden()
            .bg(rgb(0x253550));
        let mut count = 0;
        if self.canvas {
            for i in 0..240 {
                let left = (i % 16) as f32 * 115. * s + x - LEFT;
                let top = (i / 16) as f32 * 77. * s + y - TOP;
                if left + 108. * s <= 0.
                    || top + 70. * s <= 0.
                    || left >= RIGHT - LEFT
                    || top >= BOTTOM - TOP
                {
                    continue;
                }
                let mut card = rect(left, top, 108. * s, 70. * s)
                    .rounded(px(5. * s))
                    .bg(rgb(0x326a8e));
                if camera.zoom >= 50 {
                    card = card.child(format!("Tile {i:03}"));
                }
                viewport = viewport.child(card);
                count += 1;
            }
        } else {
            let tile = rect(x - LEFT, y - TOP, 400. * s, 266. * s)
                .rounded(px(12. * s))
                .bg(rgb(0x1c766a));
            #[cfg(feature = "cef-osr")]
            let tile = match &self.osr.host {
                Some(host) => osr::tile(
                    tile,
                    self.osr.frame.clone(),
                    host.clone(),
                    &self.osr.focus,
                    x,
                    y,
                    s,
                )
                .into_any_element(),
                None => tile.into_any_element(),
            };
            viewport = viewport.child(tile).child(
                rect(x - LEFT + 225. * s, y - TOP + 92. * s, 114. * s, 90. * s)
                    .id("cover")
                    .occlude()
                    .rounded(px(12. * s))
                    .bg(rgb(0xd93e57))
                    .text_size(px(16. * s))
                    .child("Native card")
                    .on_mouse_down(MouseButton::Left, |_, _, _| println!("NATIVE_CARD_CLICK")),
            );
        }
        root = root.child(viewport);
        if self.canvas {
            println!(
                "CANVAS tiles=240 visible={count} zoom={} pan={}",
                camera.zoom, camera.pan
            );
        }
        println!("GPUI_BUILD_ELEMENT_TREE_US {}", start.elapsed().as_micros());
        window.on_next_frame(move |_, _| {
            println!(
                "GPUI_RENDER_TO_NEXT_FRAME_CALLBACK_US {}",
                start.elapsed().as_micros()
            )
        });
        root
    }
}

pub fn run() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "native".into());
    let cef_mode = cfg!(feature = "cef-osr") && mode == "cef";
    #[cfg(feature = "cef-osr")]
    let osr = Rc::new(std::cell::RefCell::new(osr::Osr::default()));
    #[cfg(feature = "cef-osr")]
    if cef_mode || std::env::args().any(|arg| arg.starts_with("--type=")) {
        osr.borrow().initialize();
    }
    assert!(cef_mode || matches!(mode.as_str(), "native" | "hwnd" | "canvas"));
    if mode == "hwnd" {
        println!("WEBVIEW2_RUNTIME {:?}", wry::webview_version());
    }
    env_logger::init();
    #[cfg(feature = "cef-osr")]
    let osr_for_window = osr.clone();
    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(640.), px(440.)), cx);
        let win = cx
            .open_window(
                WindowOptions {
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("Easl Windows spike".into()),
                        ..Default::default()
                    }),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|_cx| Scene {
                        camera: Camera {
                            zoom: 100,
                            pan: false,
                        },
                        browser: None,
                        canvas: mode == "canvas",
                        #[cfg(feature = "cef-osr")]
                        osr: OsrTile {
                            focus: _cx.focus_handle(),
                            frame: None,
                            host: None,
                        },
                    })
                },
            )
            .expect("GPUI open_window");
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        cx.activate(true);
        let parent = win
            .update(cx, |_, window, _| {
                println!(
                    "GPUI_WINDOW mode={mode} scale={} gpu={:?}",
                    window.scale_factor(),
                    window.gpu_specs()
                );
                if mode == "hwnd" {
                    Some(ParentWindow(
                        window.window_handle().expect("Win32 handle").as_raw(),
                    ))
                } else {
                    None
                }
            })
            .expect("update GPUI window");
        if let Some(parent) = parent {
            cx.spawn(async move |cx| {
                let input_at = Cell::new(None::<Instant>);
                // Wry pumps Win32 messages during creation, so no GPUI App borrow can span it.
                let web = WebViewBuilder::new()
                    .with_incognito(true)
                    .with_focused(false)
                    .with_bounds(Rect {
                        position: LogicalPosition::new(54., 112.).into(),
                        size: LogicalSize::new(400., 266.).into(),
                    })
                    .with_html(include_str!("../page.html"))
                    .with_ipc_handler(move |request| {
                        let message = request.body();
                        if message == "wheel" {
                            input_at.set(Some(Instant::now()));
                        } else if message == "scrolled"
                            && let Some(at) = input_at.take()
                        {
                            println!(
                                "WEB_WHEEL_IPC_TO_SCROLL_IPC_US {}",
                                at.elapsed().as_micros()
                            );
                        }
                        println!("WEB {message}");
                    })
                    .build_as_child(&parent);
                match web {
                    Ok(web) => {
                        win.update(cx, |scene, window, _| {
                            scene.browser = Some(web);
                            if let Err(error) = scene.apply_browser(window.scale_factor()) {
                                eprintln!("ERROR initial HWND layout: {error:#}");
                            }
                            println!("WEBVIEW2_WINDOWED_CONTROLLER");
                        })
                        .expect("attach child to GPUI window");
                    }
                    Err(error) => eprintln!("ERROR WebView2 controller: {error:#}"),
                }
            })
            .detach();
        }
        #[cfg(feature = "cef-osr")]
        if cef_mode {
            let osr = osr_for_window;
            cx.spawn(async move |cx| {
                loop {
                    let mut session = osr.borrow_mut();
                    let frame = session.pump();
                    let host = session.host.clone();
                    drop(session);
                    if let Some(frame) = frame {
                        if win
                            .update(cx, |view, window, cx| {
                                view.osr.host = host;
                                if let Some(old) = view.osr.frame.replace(frame) {
                                    window.drop_image(old).expect("evict previous CEF frame");
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(12))
                        .await;
                }
            })
            .detach();
        }
    });
    #[cfg(feature = "cef-osr")]
    if cef_mode {
        osr.borrow_mut().shutdown();
    }
}
