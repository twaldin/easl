#![cfg(windows)]

use cef::{rc::Rc as CefRc, *};
use std::{
    cell::Cell,
    ffi::c_void,
    fs::OpenOptions,
    io,
    mem::size_of_val,
    os::windows::io::{FromRawHandle, OwnedHandle},
    path::PathBuf,
    ptr::{null, null_mut},
    rc::Rc,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::ERROR_ACCESS_DENIED,
    Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, IsTokenRestricted,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel,
    },
    System::{
        LibraryLoader::GetModuleHandleW,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

const POLICY: &str = "win32-renderer-policy";
const URL: &str = "data:text/html,%3Cbody%20style%3D%22background%3A%23172345%22%3E%3Cscript%3Edocument.title%3D'bootstrap-probe'%3C/script%3E";
const SIZE: i32 = 96;
const LOW_INTEGRITY: i32 = 0x1000;

fn beside_bootstrap(name: &str) -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(name))
}

fn token_policy() -> io::Result<(i32, i32)> {
    let mut token = null_mut();
    // The integrity SID is returned inside the caller's aligned buffer.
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

#[derive(Default)]
struct Probe {
    ready: Cell<bool>,
    closed: Cell<bool>,
    painted: Cell<bool>,
    renderer_policy: Cell<Option<[i32; 4]>>,
}

wrap_app! {
    struct BrowserApp { probe: Rc<Probe> }
    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(Ready::new(self.probe.clone()))
        }
        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(Renderer::new())
        }
    }
}

wrap_browser_process_handler! {
    struct Ready { probe: Rc<Probe> }
    impl BrowserProcessHandler {
        fn on_context_initialized(&self) { self.probe.ready.set(true); }
    }
}

wrap_render_process_handler! {
    struct Renderer;
    impl RenderProcessHandler {
        fn on_context_created(
            &self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>,
            _context: Option<&mut V8Context>,
        ) {
            let Some(frame) = frame.filter(|frame| frame.is_main() != 0) else { return };
            let (restricted, integrity) = token_policy().unwrap_or((-1, -1));
            let write_error = beside_bootstrap("broker-sentinel.txt").map_or(-1, |path| {
                OpenOptions::new().write(true).open(path)
                    .err().map_or(0, |error| error.raw_os_error().unwrap_or(-1))
            });
            if let Some(mut message) = process_message_create(Some(&POLICY.into()))
                && let Some(args) = message.argument_list()
                && args.set_size(4) != 0
            {
                for (i, value) in [std::process::id() as i32, restricted, integrity, write_error].into_iter().enumerate() {
                    args.set_int(i, value);
                }
                frame.send_process_message(ProcessId::BROWSER, Some(&mut message));
            }
        }
    }
}

wrap_client! {
    struct ClientImpl { probe: Rc<Probe> }
    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> { Some(Paint::new(self.probe.clone())) }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> { Some(Close::new(self.probe.clone())) }
        fn on_process_message_received(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            source: ProcessId, message: Option<&mut ProcessMessage>,
        ) -> i32 {
            if source == ProcessId::RENDERER
                && let Some(message) = message
                && CefString::from(&message.name()).to_string() == POLICY
                && let Some(args) = message.argument_list()
                && args.size() == 4
            {
                self.probe.renderer_policy.set(Some(std::array::from_fn(|i| args.int(i))));
                return 1;
            }
            0
        }
    }
}

wrap_render_handler! {
    struct Paint { probe: Rc<Probe> }
    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect { *rect = Rect { x: 0, y: 0, width: SIZE, height: SIZE }; }
        }
        fn on_paint(&self, _browser: Option<&mut Browser>, kind: PaintElementType,
                    _dirty: Option<&[Rect]>, buffer: *const u8, width: i32, height: i32) {
            if kind == PaintElementType::VIEW && (width, height) == (SIZE, SIZE) && !buffer.is_null() {
                let offset = (4 * ((height / 2) * width + width / 2)) as usize;
                let pixel = unsafe { std::slice::from_raw_parts(buffer.add(offset), 4) };
                if pixel == [0x45, 0x23, 0x17, 0xff] { self.probe.painted.set(true); }
            }
        }
    }
}

wrap_life_span_handler! {
    struct Close { probe: Rc<Probe> }
    impl LifeSpanHandler {
        fn on_before_close(&self, _browser: Option<&mut Browser>) { self.probe.closed.set(true); }
    }
}

fn pump_until(seconds: u64, predicate: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while !predicate() && Instant::now() < deadline {
        do_message_loop_work();
        thread::sleep(Duration::from_millis(10));
    }
    predicate()
}

fn prove(probe: Rc<Probe>) -> i32 {
    if !pump_until(10, || probe.ready.get()) {
        eprintln!("FAIL broker OnContextInitialized timed out");
        return 1;
    }
    let mut client = ClientImpl::new(probe.clone());
    let Some(host) = browser_host_create_browser_sync(
        Some(&WindowInfo { windowless_rendering_enabled: 1, ..Default::default() }),
        Some(&mut client),
        Some(&URL.into()),
        Some(&BrowserSettings::default()),
        None,
        None,
    ).and_then(|browser| browser.host()) else {
        eprintln!("FAIL windowless browser creation");
        return 1;
    };
    pump_until(20, || probe.painted.get() && probe.renderer_policy.get().is_some());
    let painted = probe.painted.get();
    println!("CPU_PAINT size={SIZE}x{SIZE} local_fixture_pixel={painted}");
    let policy = if let Some([pid, restricted, integrity, write_error]) = probe.renderer_policy.get() {
        println!("RENDERER_POLICY pid={pid} restricted={restricted} integrity=0x{integrity:x} write_open_win32={write_error}");
        pid > 0 && pid as u32 != std::process::id() && restricted == 1
            && (0..=LOW_INTEGRITY).contains(&integrity)
            && write_error == ERROR_ACCESS_DENIED as i32
    } else {
        eprintln!("FAIL renderer policy receipt missing");
        false
    };
    host.close_browser(1);
    drop(host);
    if !pump_until(5, || probe.closed.get()) {
        eprintln!("FAIL browser OnBeforeClose timed out");
        std::process::exit(1);
    }
    if painted && policy {
        println!("PASS sandboxed CEF bootstrap, renderer token, file access denial and CPU OSR");
        0
    } else {
        1
    }
}

// The CEF console bootstrap exports the process entry ABI via cef_sandbox_win.h.
#[unsafe(no_mangle)]
unsafe extern "C" fn RunConsoleMain(
    _argc: i32, _argv: *mut *mut i8, sandbox_info: *mut u8, version_info: *mut c_void,
) -> i32 {
    if sandbox_info.is_null() || version_info.is_null()
        || std::env::args_os().any(|arg| arg == "--no-sandbox")
    {
        eprintln!("FAIL required sandbox bootstrap inputs");
        return 1;
    }
    api_hash(sys::CEF_API_VERSION_LAST, 0);
    let args = MainArgs { instance: sys::HINSTANCE(unsafe { GetModuleHandleW(null()) }.cast()) };
    let probe = Rc::new(Probe::default());
    let mut app = BrowserApp::new(probe.clone());
    let code = execute_process(Some(&args), Some(&mut app), sandbox_info);
    if code >= 0 { return code; }

    let Ok(profile) = beside_bootstrap("probe-profile") else { return 1 };
    let Ok(log) = beside_bootstrap("cef-debug.log") else { return 1 };
    if let Err(error) = beside_bootstrap("broker-sentinel.txt")
        .and_then(|path| OpenOptions::new().write(true).open(path))
    {
        eprintln!("FAIL broker baseline file access: {error}");
        return 1;
    }
    let settings = Settings {
        no_sandbox: 0,
        windowless_rendering_enabled: 1,
        command_line_args_disabled: 1,
        root_cache_path: profile.to_string_lossy().as_ref().into(),
        log_file: log.to_string_lossy().as_ref().into(),
        ..Default::default()
    };
    if initialize(Some(&args), Some(&settings), Some(&mut app), sandbox_info) != 1 {
        eprintln!("FAIL CefInitialize exit_code={}", get_exit_code());
        return 1;
    }
    println!("BROKER_INITIALIZED pid={} sandbox_enabled=true sentinel_write_open=true", std::process::id());
    let result = prove(probe);
    shutdown();
    result
}
