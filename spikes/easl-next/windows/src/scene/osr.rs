use cef::{rc::Rc as CefRc, *};
use gpui::{
    Corners, Div, FocusHandle, MouseButton, Pixels, Point, RenderImage, canvas, prelude::*, px,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Osr {
    ready: Rc<Cell<bool>>,
    closed: Rc<Cell<bool>>,
    frames: Rc<RefCell<Option<Arc<RenderImage>>>>,
    pub(super) host: Option<BrowserHost>,
}

wrap_app! {
    struct HeadlessApp { ready: Rc<Cell<bool>> }
    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(Ready::new(self.ready.clone()))
        }
        fn on_before_command_line_processing(&self, _process_type: Option<&CefString>, line: Option<&mut CommandLine>) {
            if let Some(line) = line {
                for switch in ["disable-gpu", "disable-background-networking", "disable-component-update", "no-first-run", "noerrdialogs"] {
                    line.append_switch(Some(&switch.into()));
                }
            }
        }
    }
}

wrap_browser_process_handler! {
    struct Ready { ready: Rc<Cell<bool>> }
    impl BrowserProcessHandler {
        fn on_context_initialized(&self) { self.ready.set(true); }
    }
}

wrap_render_handler! {
    struct Paint { frames: Rc<RefCell<Option<Arc<RenderImage>>>> }
    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect { *rect = Rect { x: 0, y: 0, width: 400, height: 266 }; }
        }
        fn on_paint(&self, _browser: Option<&mut Browser>, kind: PaintElementType, _dirty: Option<&[Rect]>, buffer: *const u8, width: i32, height: i32) {
            if kind != PaintElementType::VIEW || buffer.is_null() || (width, height) != (400, 266) { return; }
            let start = Instant::now();
            let bytes = unsafe { std::slice::from_raw_parts(buffer, (width * height * 4) as usize) };
            let bgra = image::RgbaImage::from_raw(width as u32, height as u32, bytes.to_vec()).unwrap();
            let frame = image::Frame::new(bgra);
            self.frames.replace(Some(Arc::new(RenderImage::new(smallvec::smallvec![frame]))));
            println!("CEF_ON_PAINT_BGRA_COPY_US {}", start.elapsed().as_micros());
        }
    }
}

wrap_display_handler! {
    struct Signals { wheel: Rc<Cell<Option<Instant>>> }
    impl DisplayHandler {
        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let title = title.map(ToString::to_string).unwrap_or_default();
            if let Some(event) = title.strip_prefix("Easl signal ") {
                if event == "wheel" { self.wheel.set(Some(Instant::now())); }
                if event == "scrolled" && let Some(wheel) = self.wheel.take() {
                    println!("CEF_WHEEL_TITLE_TO_SCROLL_TITLE_US {}", wheel.elapsed().as_micros());
                }
                println!("WEB {event}");
            }
        }
    }
}

wrap_life_span_handler! {
    struct CloseReceipt { closed: Rc<Cell<bool>> }
    impl LifeSpanHandler {
        fn on_before_close(&self, _browser: Option<&mut Browser>) { self.closed.set(true); }
    }
}

wrap_client! {
    struct ClientImpl { paint: RenderHandler, signals: DisplayHandler, close: LifeSpanHandler }
    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> { Some(self.paint.clone()) }
        fn display_handler(&self) -> Option<DisplayHandler> { Some(self.signals.clone()) }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> { Some(self.close.clone()) }
    }
}

impl Osr {
    pub(super) fn initialize(&self) {
        let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
        let args = args::Args::new();
        let mut app = HeadlessApp::new(self.ready.clone());
        let code = execute_process(
            Some(args.as_main_args()),
            Some(&mut app),
            std::ptr::null_mut(),
        );
        if code >= 0 {
            std::process::exit(code);
        }
        let profile = std::env::var("CEF_SPIKE_PROFILE").expect("absolute CEF_SPIKE_PROFILE");
        let settings = Settings {
            no_sandbox: 1,
            windowless_rendering_enabled: 1,
            root_cache_path: profile.as_str().into(),
            ..Default::default()
        };
        assert_eq!(
            initialize(
                Some(args.as_main_args()),
                Some(&settings),
                Some(&mut app),
                std::ptr::null_mut()
            ),
            1,
            "CEF initialize"
        );
    }

    pub(super) fn pump(&mut self) -> Option<Arc<RenderImage>> {
        do_message_loop_work();
        if self.ready.get() && self.host.is_none() {
            use base64::Engine as _;
            let html =
                base64::engine::general_purpose::STANDARD.encode(include_str!("../../page.html"));
            let url = CefString::from(format!("data:text/html;base64,{html}").as_str());
            let window = WindowInfo {
                windowless_rendering_enabled: 1,
                ..Default::default()
            };
            let settings = BrowserSettings {
                windowless_frame_rate: 30,
                ..Default::default()
            };
            let mut client = ClientImpl::new(
                Paint::new(self.frames.clone()),
                Signals::new(Rc::default()),
                CloseReceipt::new(self.closed.clone()),
            );
            self.host = browser_host_create_browser_sync(
                Some(&window),
                Some(&mut client),
                Some(&url),
                Some(&settings),
                None,
                None,
            )
            .expect("CEF create windowless browser")
            .host();
            assert!(self.host.is_some(), "CEF browser host");
            println!("CEF_WINDOWLESS_CONTROLLER shared_texture=false viewport=400x266");
        }
        self.frames.borrow_mut().take()
    }

    pub(super) fn shutdown(&mut self) {
        if let Some(host) = self.host.take() {
            host.close_browser(1);
            drop(host);
            let end = Instant::now() + Duration::from_secs(3);
            while !self.closed.get() && Instant::now() < end {
                do_message_loop_work();
                std::thread::sleep(Duration::from_millis(10));
            }
            if !self.closed.get() {
                eprintln!("ERROR CEF close callback timed out");
                return;
            }
        }
        cef::shutdown();
    }
}

pub(super) fn tile(
    base: Div,
    frame: Option<Arc<RenderImage>>,
    host: BrowserHost,
    focus: &FocusHandle,
    x: f32,
    y: f32,
    s: f32,
) -> impl IntoElement {
    let mouse = move |p: Point<Pixels>| MouseEvent {
        x: ((p.x.as_f32() - x) / s) as i32,
        y: ((p.y.as_f32() - y) / s) as i32,
        modifiers: 0,
    };
    let (down, up, wheel) = (host.clone(), host.clone(), host.clone());
    let point_focus = focus.clone();
    base.id("offscreen")
        .track_focus(focus)
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, (), window, _| {
                    if let Some(frame) = frame {
                        if let Err(error) = window.paint_image(
                            bounds,
                            bounds,
                            Corners::all(px(12. * s)),
                            frame,
                            0,
                            false,
                        ) {
                            eprintln!("ERROR CEF image paint: {error:#}");
                        }
                    }
                },
            )
            .size_full(),
        )
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            point_focus.focus(window, cx);
            down.set_focus(1);
            down.send_mouse_click_event(Some(&mouse(event.position)), MouseButtonType::LEFT, 0, 1);
        })
        .on_mouse_up(MouseButton::Left, move |event, _, _| {
            up.send_mouse_click_event(Some(&mouse(event.position)), MouseButtonType::LEFT, 1, 1);
        })
        .on_scroll_wheel(move |event, _, _| {
            let delta = event.delta.pixel_delta(px(36.));
            wheel.send_mouse_wheel_event(
                Some(&mouse(event.position)),
                delta.x.as_f32() as i32,
                delta.y.as_f32() as i32,
            );
        })
        .on_key_down(move |event, _, _| {
            if let Some(text) = &event.keystroke.key_char {
                for character in text.encode_utf16() {
                    host.send_key_event(Some(&KeyEvent {
                        type_: KeyEventType::CHAR,
                        windows_key_code: i32::from(character),
                        character,
                        unmodified_character: character,
                        ..Default::default()
                    }));
                }
            }
        })
}
