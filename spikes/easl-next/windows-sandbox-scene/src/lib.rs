#![cfg(windows)]

mod osr;
mod scene;
mod text_input;

use cef::*;
use std::{ffi::c_void, fs, io, path::PathBuf, ptr::null, rc::Rc};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

fn beside_bootstrap(name: &str) -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(name))
}

// CEF's official console bootstrap calls this export with its broker/target sandbox data.
#[unsafe(no_mangle)]
unsafe extern "C" fn RunConsoleMain(
    _argc: i32,
    _argv: *mut *mut i8,
    sandbox_info: *mut u8,
    version_info: *mut c_void,
) -> i32 {
    if sandbox_info.is_null()
        || version_info.is_null()
        || std::env::args_os().any(|arg| arg == "--no-sandbox")
    {
        eprintln!("FAIL required sandbox bootstrap inputs");
        return 1;
    }
    api_hash(sys::CEF_API_VERSION_LAST, 0);
    let args = MainArgs {
        instance: sys::HINSTANCE(unsafe { GetModuleHandleW(null()) }.cast()),
    };
    let ready = Rc::default();
    let mut app = osr::app(Rc::clone(&ready));
    let code = execute_process(Some(&args), Some(&mut app), sandbox_info);
    if code >= 0 {
        return code;
    }

    let (Ok(profile), Ok(log), Ok(sentinel)) = (
        beside_bootstrap("scene-profile"),
        beside_bootstrap("cef-debug.log"),
        beside_bootstrap("broker-sentinel.txt"),
    ) else {
        return 1;
    };
    if let Err(error) =
        fs::read(&sentinel).and_then(|_| fs::OpenOptions::new().write(true).open(&sentinel))
    {
        eprintln!("FAIL broker baseline file access: {error}");
        return 1;
    }
    let settings = Settings {
        no_sandbox: 0,
        windowless_rendering_enabled: 1,
        command_line_args_disabled: 1,
        root_cache_path: profile.to_string_lossy().as_ref().into(),
        cache_path: profile.join("browser").to_string_lossy().as_ref().into(),
        log_file: log.to_string_lossy().as_ref().into(),
        ..Default::default()
    };
    if initialize(Some(&args), Some(&settings), Some(&mut app), sandbox_info) != 1 {
        eprintln!("FAIL CefInitialize exit_code={}", get_exit_code());
        return 1;
    }
    println!(
        "BROKER_INITIALIZED pid={} sentinel_read_open=true sentinel_write_open=true",
        std::process::id()
    );
    scene::run(osr::Engine::new(ready))
}
