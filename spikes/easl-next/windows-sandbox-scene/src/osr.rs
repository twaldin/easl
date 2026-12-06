use base64::Engine as _;
use cef::{rc::Rc as CefRc, *};
use gpui::RenderImage;
use std::{
    cell::{Cell, RefCell},
    fs::OpenOptions,
    io,
    mem::size_of_val,
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr::null_mut,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::ERROR_ACCESS_DENIED,
    Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, IsTokenRestricted,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

pub(super) const WIDTH: i32 = 400;
pub(super) const HEIGHT: i32 = 266;
const POLICY: &str = "win32-renderer-policy";

fn token_policy() -> io::Result<(i32, i32)> {
    let mut token = null_mut();
    // The returned integrity SID points into this aligned buffer.
    let mut buffer = [0usize; 16];
    let mut length = 0;
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let _owner = OwnedHandle::from_raw_handle(token);
        if GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut length,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let sid = (*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        let rid = *GetSidSubAuthority(sid, u32::from(*GetSidSubAuthorityCount(sid) - 1));
        Ok((i32::from(IsTokenRestricted(token) != 0), rid as i32))
    }
}

fn sentinel_open(write: bool) -> i32 {
    super::beside_bootstrap("broker-sentinel.txt")
        .and_then(|path| OpenOptions::new().read(!write).write(write).open(path))
        .err()
        .map_or(0, |error| error.raw_os_error().unwrap_or(-1))
}

pub(super) fn app(ready: Rc<Cell<bool>>) -> App {
    BrowserApp::new(ready)
}

wrap_app! {
    struct BrowserApp { ready: Rc<Cell<bool>> }
    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(Ready::new(self.ready.clone()))
        }
        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(Renderer::new())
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

wrap_render_process_handler! {
    struct Renderer;
    impl RenderProcessHandler {
        fn on_context_created(
            &self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>,
            context: Option<&mut V8Context>,
        ) {
            let Some(frame) = frame.filter(|frame| frame.is_main() != 0) else { return };
            let pid = std::process::id();
            if let Some(global) = context.and_then(|cx| cx.global())
                && let Some(mut value) = v8_value_create_uint(pid)
            {
                global.set_value_bykey(Some(&"proofRendererPid".into()), Some(&mut value), V8Propertyattribute::default());
            }
            let (restricted, integrity) = token_policy().unwrap_or((-1, -1));
            if let Some(mut message) = process_message_create(Some(&POLICY.into()))
                && let Some(args) = message.argument_list()
                && args.set_size(5) != 0
            {
                for (i, value) in [pid as i32, restricted, integrity, sentinel_open(false), sentinel_open(true)].into_iter().enumerate() {
                    args.set_int(i, value);
                }
                frame.send_process_message(ProcessId::BROWSER, Some(&mut message));
            }
        }
    }
}

pub(super) struct CpuFrame {
    pub image: Arc<RenderImage>,
    pub arrived: Instant,
}

#[derive(Default)]
struct Callbacks {
    frame: RefCell<Option<CpuFrame>>,
    closed: Cell<bool>,
    admitted: Cell<bool>,
    wheel: Cell<Option<Instant>>,
}

wrap_render_handler! {
    struct Paint { callbacks: Rc<Callbacks>, label: &'static str }
    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect { *rect = Rect { x: 0, y: 0, width: WIDTH, height: HEIGHT }; }
        }
        fn on_paint(&self, _browser: Option<&mut Browser>, kind: PaintElementType, _dirty: Option<&[Rect]>, buffer: *const u8, width: i32, height: i32) {
            if kind != PaintElementType::VIEW || buffer.is_null() || (width, height) != (WIDTH, HEIGHT) { return; }
            let arrived = Instant::now();
            let bytes = unsafe { std::slice::from_raw_parts(buffer, (width * height * 4) as usize) };
            let bgra = image::RgbaImage::from_raw(width as u32, height as u32, bytes.to_vec()).unwrap();
            let image = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(bgra)]));
            self.callbacks.frame.replace(Some(CpuFrame { image, arrived }));
            println!("CEF_BGRA_COPY_US tile={} us={}", self.label, arrived.elapsed().as_micros());
        }
    }
}

wrap_display_handler! {
    struct Signals { callbacks: Rc<Callbacks> }
    impl DisplayHandler {
        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let Some(title) = title.map(ToString::to_string) else { return };
            if let Some(event) = title.strip_prefix("Easl signal ") {
                if event.starts_with("wheel ") { self.callbacks.wheel.set(Some(Instant::now())); }
                if event.starts_with("scroll ") && let Some(wheel) = self.callbacks.wheel.take() {
                    println!("CEF_WHEEL_SIGNAL_TO_SCROLL_SIGNAL_US {}", wheel.elapsed().as_micros());
                }
                println!("WEB {event}");
            }
        }
    }
}

wrap_life_span_handler! {
    struct Close { callbacks: Rc<Callbacks>, label: &'static str }
    impl LifeSpanHandler {
        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            self.callbacks.closed.set(true);
            println!("CEF_BROWSER_CLOSED tile={}", self.label);
        }
    }
}

wrap_client! {
    struct ClientImpl { callbacks: Rc<Callbacks>, label: &'static str }
    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> { Some(Paint::new(self.callbacks.clone(), self.label)) }
        fn display_handler(&self) -> Option<DisplayHandler> { Some(Signals::new(self.callbacks.clone())) }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> { Some(Close::new(self.callbacks.clone(), self.label)) }
        fn on_process_message_received(
            &self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>,
            source: ProcessId, message: Option<&mut ProcessMessage>,
        ) -> i32 {
            if source == ProcessId::RENDERER
                && frame.is_some_and(|frame| frame.is_main() != 0)
                && let Some(message) = message
                && CefString::from(&message.name()).to_string() == POLICY
                && let Some(args) = message.argument_list()
                && args.size() == 5
            {
                let [pid, restricted, integrity, read, write] = std::array::from_fn(|i| args.int(i));
                let prefix = if self.label == "browser" { "RENDERER_POLICY" } else { "FIXTURE_RENDERER_POLICY" };
                println!("{prefix} pid={pid} restricted={restricted} integrity=0x{integrity:x} read_open_win32={read} write_open_win32={write}");
                self.callbacks.admitted.set(pid > 0 && pid as u32 != std::process::id()
                    && restricted == 1 && (0..=0x1000).contains(&integrity)
                    && (read == 0 || read == ERROR_ACCESS_DENIED as i32) && write == ERROR_ACCESS_DENIED as i32);
                return 1;
            }
            0
        }
    }
}

struct Surface {
    host: Option<BrowserHost>,
    callbacks: Rc<Callbacks>,
}

impl Surface {
    fn open(html: &str, label: &'static str, context: Option<&mut RequestContext>) -> Self {
        let callbacks = Rc::new(Callbacks::default());
        let mut client = ClientImpl::new(callbacks.clone(), label);
        let html = base64::engine::general_purpose::STANDARD.encode(html);
        let url = CefString::from(format!("data:text/html;base64,{html}").as_str());
        let host = browser_host_create_browser_sync(
            Some(&WindowInfo {
                windowless_rendering_enabled: 1,
                ..Default::default()
            }),
            Some(&mut client),
            Some(&url),
            Some(&BrowserSettings {
                windowless_frame_rate: 30,
                ..Default::default()
            }),
            None,
            context,
        )
        .and_then(|browser| browser.host())
        .expect("create CEF windowless browser");
        Self {
            host: Some(host),
            callbacks,
        }
    }

    fn take_frame(&self) -> Option<CpuFrame> {
        self.callbacks
            .admitted
            .get()
            .then(|| self.callbacks.frame.borrow_mut().take())
            .flatten()
    }
}

pub(super) struct Engine {
    ready: Rc<Cell<bool>>,
    surfaces: Option<[Surface; 2]>,
    stopped: bool,
}

impl Engine {
    pub(super) fn new(ready: Rc<Cell<bool>>) -> Self {
        Self {
            ready,
            surfaces: None,
            stopped: false,
        }
    }

    pub(super) fn browser(&self) -> Option<&BrowserHost> {
        self.surfaces.as_ref()?[0].host.as_ref()
    }

    pub(super) fn pump(&mut self) -> [Option<CpuFrame>; 2] {
        do_message_loop_work();
        if self.ready.get() && self.surfaces.is_none() {
            let mut global = request_context_get_global_context().expect("global CEF context");
            let mut fixture =
                request_context_create_context(Some(&RequestContextSettings::default()), None)
                    .expect("independent fixture context");
            assert_eq!(fixture.is_sharing_with(Some(&mut global)), 0);
            println!("FIXTURE_CONTEXT independent=true");
            self.surfaces = Some([
                Surface::open(include_str!("../page.html"), "browser", None),
                Surface::open(
                    include_str!("../authored.html"),
                    "fixture",
                    Some(&mut fixture),
                ),
            ]);
            println!(
                "CEF_WINDOWLESS_CONTROLLER shared_texture=false viewport={WIDTH}x{HEIGHT} frame_cap=30 pump_ms=12"
            );
        }
        self.surfaces.as_ref().map_or([None, None], |surfaces| {
            [surfaces[0].take_frame(), surfaces[1].take_frame()]
        })
    }

    pub(super) fn stop(&mut self) {
        if self.stopped {
            return;
        }
        if let Some(mut surfaces) = self.surfaces.take() {
            for surface in &mut surfaces {
                if let Some(host) = surface.host.take() {
                    host.close_browser(1);
                }
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while !surfaces
                .iter()
                .all(|surface| surface.callbacks.closed.get())
            {
                if Instant::now() >= deadline {
                    eprintln!("FAIL CEF OnBeforeClose timed out");
                    std::process::exit(1);
                }
                do_message_loop_work();
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        cef::shutdown();
        self.stopped = true;
        println!("CEF_SHUTDOWN");
    }
}
