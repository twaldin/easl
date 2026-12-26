#![windows_subsystem = "windows"]

use std::{
    env,
    ffi::c_void,
    io,
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, ExitCode},
    thread,
    time::Duration,
};

// The launcher needs only what finishes an update.
#[allow(dead_code)]
#[path = "../src/replace.rs"]
mod replace;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MB_ICONERROR: u32 = 0x10;

#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBoxW(window: *mut c_void, text: *const u16, caption: *const u16, flags: u32) -> i32;
}

fn start(launcher: &Path) -> io::Result<()> {
    let dir = launcher.parent().ok_or(io::ErrorKind::NotFound)?;
    let ready = dir.join(replace::WORK).join(replace::READY);
    // An update that a crash or a power cut stopped, or that an app is just moving into place.
    for _ in 0..50 {
        if !ready.exists() {
            break;
        }
        if let Ok(Some(_lock)) = replace::lock(dir) {
            let _ = replace::finish(dir);
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    Command::new(dir.join("easl-desktop.exe"))
        .args(env::args_os().skip(1))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(drop)
}

fn main() -> ExitCode {
    if let Err(error) = env::current_exe().and_then(|launcher| start(&launcher)) {
        let caption: Vec<_> = "Easl Desktop\0".encode_utf16().collect();
        let text: Vec<_> = format!(
            "Could not start easl-desktop.exe: {error}\n\nKeep both executables in the same folder.\0"
        )
        .encode_utf16()
        .collect();
        // SAFETY: the two NUL-terminated strings live through the call; no owner window is needed.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                caption.as_ptr(),
                MB_ICONERROR,
            )
        };
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
