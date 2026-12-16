#![windows_subsystem = "windows"]

use std::{
    ffi::c_void,
    os::windows::process::CommandExt,
    process::{Command, ExitCode},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MB_ICONERROR: u32 = 0x10;

#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBoxW(window: *mut c_void, text: *const u16, caption: *const u16, flags: u32) -> i32;
}

fn main() -> ExitCode {
    let result = std::env::current_exe().and_then(|launcher| {
        Command::new(launcher.with_file_name("easl-desktop.exe"))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
    });
    if let Err(error) = result {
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
