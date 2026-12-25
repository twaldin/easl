//! Bringing the open window forward for a launch in another process.
//!
//! GPUI asks with what its own window last heard from the user, which a desktop that prevents
//! focus stealing refuses. The launch itself is the user's act.

use gpui::Window;
use raw_window_handle::{HasDisplayHandle as _, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry, wl_surface::WlSurface},
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use x11rb::{
    connection::Connection as _,
    protocol::xproto::{ClientMessageEvent, ConnectionExt as _, EventMask},
    xcb_ffi::XCBConnection,
};

/// Brings `window` forward, with the Wayland `token` that the launch was given. Returns whether
/// it could ask.
pub(crate) fn raise(window: &Window, token: Option<String>) -> bool {
    let (Ok(display), Ok(handle)) = (window.display_handle(), HasWindowHandle::window_handle(window)) else {
        return false;
    };
    match (display.as_raw(), handle.as_raw(), token) {
        (RawDisplayHandle::Xcb(_), RawWindowHandle::Xcb(handle), _) => x11(handle.window.get()).is_some(),
        (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle), Some(token)) => {
            // SAFETY: GPUI's display and surface, which outlive the borrowed handles.
            unsafe { wayland(display.display.as_ptr(), handle.surface.as_ptr(), token) }.is_some()
        }
        _ => false,
    }
}

/// Asks as a taskbar does (source 2), on a connection of its own as [`crate::keyboard`]'s.
fn x11(window: u32) -> Option<()> {
    let (connection, screen) = XCBConnection::connect(None).ok()?;
    let atom = connection.intern_atom(false, b"_NET_ACTIVE_WINDOW").ok()?.reply().ok()?.atom;
    let message = ClientMessageEvent::new(32, window, atom, [2, 0, 0, 0, 0]);
    let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
    let root = connection.setup().roots.get(screen)?.root;
    connection.send_event(false, root, mask, message).ok()?.check().ok()
}

struct Globals;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Globals {
    fn event(
        _: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents,
        _: &Connection, _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(Globals: ignore XdgActivationV1);

/// # Safety
/// `display` is an open `wl_display`, and `surface` a live `wl_surface` on it.
unsafe fn wayland(display: *mut std::ffi::c_void, surface: *mut std::ffi::c_void, token: String) -> Option<()> {
    // SAFETY: the display is open, and a foreign backend leaves it so.
    let connection = Connection::from_backend(unsafe { Backend::from_foreign_display(display.cast()) });
    let (globals, queue) = registry_queue_init::<Globals>(&connection).ok()?;
    let activation: XdgActivationV1 = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
    // SAFETY: the surface is live.
    let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast()) }.ok()?;
    activation.activate(token, &WlSurface::from_id(&connection, id).ok()?);
    activation.destroy();
    connection.flush().ok()
}
