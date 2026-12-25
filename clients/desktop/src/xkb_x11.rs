//! `libxkbcommon-x11`, loaded only to read an X server's keymap.
//!
//! GPUI and [`crate::keyboard`] call these four functions through the `xkbcommon` crate, which
//! links the library. The linker finds them here first and, with rustc's `--as-needed`, leaves
//! the library out of those that the loader must find, so that a system without it, as many
//! Wayland ones are, still starts the app.

use std::{
    ffi::{CStr, c_int, c_void},
    mem, ptr,
    sync::LazyLock,
};

type Setup = unsafe extern "C" fn(
    *mut c_void, u16, u16, c_int, *mut u16, *mut u16, *mut u8, *mut u8,
) -> c_int;
type Device = unsafe extern "C" fn(*mut c_void) -> i32;
type Keymap = unsafe extern "C" fn(*mut c_void, *mut c_void, i32, c_int) -> *mut c_void;
type State = unsafe extern "C" fn(*mut c_void, *mut c_void, i32) -> *mut c_void;

struct Library {
    setup: Setup,
    device: Device,
    keymap: Keymap,
    state: State,
}

static LIBRARY: LazyLock<Option<Library>> = LazyLock::new(|| {
    // SAFETY: a system library whose initializers have no preconditions, never closed.
    let handle = unsafe { libc::dlopen(c"libxkbcommon-x11.so.0".as_ptr(), libc::RTLD_NOW) };
    if handle.is_null() {
        return None;
    }
    let symbol = |name: &CStr| {
        // SAFETY: the handle is open and the name is a C string.
        let symbol = unsafe { libc::dlsym(handle, name.as_ptr()) };
        (!symbol.is_null()).then_some(symbol)
    };
    // SAFETY: each symbol has the signature that xkbcommon-x11.h gives it.
    unsafe {
        Some(Library {
            setup: mem::transmute::<*mut c_void, Setup>(symbol(c"xkb_x11_setup_xkb_extension")?),
            device: mem::transmute::<*mut c_void, Device>(symbol(c"xkb_x11_get_core_keyboard_device_id")?),
            keymap: mem::transmute::<*mut c_void, Keymap>(symbol(c"xkb_x11_keymap_new_from_device")?),
            state: mem::transmute::<*mut c_void, State>(symbol(c"xkb_x11_state_new_from_device")?),
        })
    }
});

/// Whether the app can read an X server's keymap, which it needs to open a window there.
pub(crate) fn available() -> bool {
    LIBRARY.is_some()
}

/// # Safety
/// As in `xkbcommon-x11.h`.
#[unsafe(no_mangle)]
unsafe extern "C" fn xkb_x11_setup_xkb_extension(
    connection: *mut c_void,
    major: u16,
    minor: u16,
    flags: c_int,
    major_out: *mut u16,
    minor_out: *mut u16,
    event_out: *mut u8,
    error_out: *mut u8,
) -> c_int {
    let Some(library) = &*LIBRARY else { return 0 };
    // SAFETY: the caller's.
    unsafe { (library.setup)(connection, major, minor, flags, major_out, minor_out, event_out, error_out) }
}

/// # Safety
/// As in `xkbcommon-x11.h`.
#[unsafe(no_mangle)]
unsafe extern "C" fn xkb_x11_get_core_keyboard_device_id(connection: *mut c_void) -> i32 {
    let Some(library) = &*LIBRARY else { return -1 };
    // SAFETY: the caller's.
    unsafe { (library.device)(connection) }
}

/// # Safety
/// As in `xkbcommon-x11.h`.
#[unsafe(no_mangle)]
unsafe extern "C" fn xkb_x11_keymap_new_from_device(
    context: *mut c_void,
    connection: *mut c_void,
    device: i32,
    flags: c_int,
) -> *mut c_void {
    let Some(library) = &*LIBRARY else { return ptr::null_mut() };
    // SAFETY: the caller's.
    unsafe { (library.keymap)(context, connection, device, flags) }
}

/// # Safety
/// As in `xkbcommon-x11.h`.
#[unsafe(no_mangle)]
unsafe extern "C" fn xkb_x11_state_new_from_device(
    keymap: *mut c_void,
    connection: *mut c_void,
    device: i32,
) -> *mut c_void {
    let Some(library) = &*LIBRARY else { return ptr::null_mut() };
    // SAFETY: the caller's.
    unsafe { (library.state)(keymap, connection, device) }
}
