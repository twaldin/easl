//! The text that a paste reads from the clipboard. On X11 another program owns the clipboard and
//! answers each read itself, and it may take seconds, or never answer: GPUI's own read would wait
//! for it on the UI thread, with every key and frame behind it. So on X11 the viewer reads the
//! clipboard over a connection of its own, on a thread of its own. Elsewhere it is GPUI's read.
//! Either way the text is made ready to paste ([`Pasted::new`]) off the UI thread.

use crate::answering::Pasted;
use gpui::{App, Task};

/// The clipboard's text, if it has any, for a paste in the stretch of typing `session`.
pub(crate) fn text(cx: &App, session: u64) -> Task<Option<Pasted>> {
    #[cfg(target_os = "linux")]
    if cx.compositor_name() == "X11" {
        let text = x11::read(session);
        return cx.background_executor().spawn(async move {
            let pasted = text.recv().await.ok().flatten()?;
            // A paste has a copy of its own only when another shares its read.
            Some(std::sync::Arc::try_unwrap(pasted).unwrap_or_else(|shared| (*shared).clone()))
        });
    }
    let _ = session;
    let read = cx.read_from_clipboard_async();
    cx.background_executor()
        .spawn(async move { read.await.ok().flatten()?.text().map(Pasted::new) })
}

/// The stretch of typing `session` has ended, and its pastes with it: a read that waits for the
/// clipboard for them stops.
pub(crate) fn abandon(session: u64) {
    #[cfg(target_os = "linux")]
    x11::abandon(session);
    #[cfg(not(target_os = "linux"))]
    let _ = session;
}

#[cfg(target_os = "linux")]
mod x11 {
    use super::Pasted;
    use rustix::{
        event::{PollFd, PollFlags, Timespec, poll},
        io::Errno,
        net::{Shutdown, shutdown},
    };
    use smol::channel::{Receiver, Sender};
    use std::{
        os::fd::{AsRawFd, BorrowedFd, RawFd},
        sync::{Arc, Mutex, MutexGuard, PoisonError},
        thread,
        time::{Duration, Instant},
    };
    use x11rb::{
        COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE,
        connection::Connection,
        protocol::{
            Event,
            xproto::{
                AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, Property, WindowClass,
            },
        },
        rust_connection::RustConnection,
    };

    /// How long the clipboard's owner has to hand over its text: as long as GPUI's own X11 read
    /// waits for it.
    const WAIT: Duration = Duration::from_secs(4);

    /// The read in flight, while there is one. There is never more than one, on one thread and
    /// one connection, so that pastes against an owner that has stopped hold one of each, not one
    /// each: a paste asked for meanwhile in the same stretch of typing takes the text that the read
    /// brings. A paste from a later stretch, which begins only once the read's own has ended, takes
    /// the read over and starts it again: what the owner hands over for a read asked before it
    /// never reaches it.
    static READ: Mutex<Option<Read>> = Mutex::new(None);

    struct Read {
        /// The stretch of typing that its pastes come from.
        session: u64,
        /// The pastes that wait for it: none, once their stretch of typing has ended.
        waiting: Vec<Sender<Option<Arc<Pasted>>>>,
        /// It must start again, for a paste asked for since it began.
        again: bool,
        /// Its X11 connection, while it is open.
        socket: Option<RawFd>,
    }

    impl Read {
        /// Ends the read's wait on the clipboard's owner at once: its connection fails.
        fn stop(&self) {
            if let Some(socket) = self.socket {
                // SAFETY: the reader closes the connection only once it has taken `socket` back,
                // under the lock that the caller holds.
                let _ = shutdown(unsafe { BorrowedFd::borrow_raw(socket) }, Shutdown::Both);
            }
        }
    }

    fn lock() -> MutexGuard<'static, Option<Read>> {
        READ.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The clipboard's text for a paste in the stretch of typing `session`, from the read in
    /// flight or a new one.
    pub(super) fn read(session: u64) -> Receiver<Option<Arc<Pasted>>> {
        let (paste, text) = smol::channel::bounded(1);
        let mut read = lock();
        match &mut *read {
            Some(read) if read.session == session && !read.waiting.is_empty() => {
                read.waiting.push(paste);
            }
            Some(read) => {
                // The pastes it reads for, if any, never land: their stretch of typing has ended.
                read.session = session;
                read.waiting = vec![paste];
                read.again = true;
                read.stop();
            }
            None => {
                // Without a thread, there is no read: the paste brings nothing.
                if thread::Builder::new()
                    .name("easl-paste".into())
                    .spawn(serve)
                    .is_ok()
                {
                    *read = Some(Read {
                        session,
                        waiting: vec![paste],
                        again: false,
                        socket: None,
                    });
                }
            }
        }
        text
    }

    /// The stretch of typing `session` has ended: the read for its pastes, if one is in flight,
    /// stops, and its thread ends.
    pub(super) fn abandon(session: u64) {
        if let Some(read) = &mut *lock()
            && read.session == session
        {
            read.waiting.clear();
            read.stop();
        }
    }

    /// The reader's thread: reads the clipboard, again while pastes from a later stretch of typing
    /// ask for it, then hands the text to the pastes that wait for it.
    fn serve() {
        loop {
            let pasted = text().map(|text| Arc::new(Pasted::new(text)));
            let mut read = lock();
            let Some(state) = read.as_mut() else {
                return;
            };
            if std::mem::take(&mut state.again) {
                continue;
            }
            let waiting = std::mem::take(&mut state.waiting);
            *read = None;
            drop(read);
            for paste in waiting {
                // Each holds one text, and this is its only one.
                let _ = paste.try_send(pasted.clone());
            }
            return;
        }
    }

    /// A read's connection, open to [`Read::stop`] until this is dropped, before the connection
    /// is closed.
    struct Open;

    impl Open {
        /// None if the read is no longer wanted as it stands: its pastes went, or a later stretch
        /// of typing asked for it again.
        fn new(conn: &RustConnection) -> Option<Self> {
            let mut read = lock();
            let read = read.as_mut()?;
            if read.again || read.waiting.is_empty() {
                return None;
            }
            read.socket = Some(conn.stream().as_raw_fd());
            Some(Self)
        }
    }

    impl Drop for Open {
        fn drop(&mut self) {
            if let Some(read) = &mut *lock() {
                read.socket = None;
            }
        }
    }

    /// The clipboard's UTF-8 text. None if it is empty, its owner refuses text, the owner does
    /// not hand it all over in time, or the read stops.
    fn text() -> Option<String> {
        let deadline = Instant::now() + WAIT;
        let (conn, screen) = x11rb::connect(None).ok()?;
        // Dropped before the connection is.
        let _open = Open::new(&conn)?;
        let window = conn.generate_id().ok()?;
        conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            conn.setup().roots[screen].root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .ok()?;
        let atom = |name: &[u8]| Some(conn.intern_atom(false, name).ok()?.reply().ok()?.atom);
        let [clipboard, utf8, incr, property] =
            [&b"CLIPBOARD"[..], b"UTF8_STRING", b"INCR", b"EASL_PASTE"].map(atom);
        let (clipboard, utf8, incr, property) = (clipboard?, utf8?, incr?, property?);
        conn.convert_selection(window, clipboard, utf8, property, CURRENT_TIME)
            .ok()?;
        conn.flush().ok()?;
        loop {
            if let Event::SelectionNotify(notify) = next(&conn, deadline)?
                && notify.requestor == window
            {
                if notify.property == NONE {
                    return None;
                }
                break;
            }
        }
        // Each read deletes the property, which asks the owner of a long text for its next part.
        let read = || {
            conn.get_property(true, window, property, AtomEnum::ANY, 0, u32::MAX / 4)
                .ok()?
                .reply()
                .ok()
        };
        let whole = read()?;
        let bytes = if whole.type_ == incr {
            // Too long for one property: it comes in parts, and an empty part ends it.
            let mut bytes = Vec::new();
            loop {
                if let Event::PropertyNotify(event) = next(&conn, deadline)?
                    && event.atom == property
                    && event.state == Property::NEW_VALUE
                {
                    let part = read()?;
                    if part.value.is_empty() {
                        break bytes;
                    }
                    bytes.extend_from_slice(&part.value);
                }
            }
        } else {
            whole.value
        };
        String::from_utf8(bytes).ok()
    }

    /// The connection's next event, waiting for it until `deadline` at most.
    fn next(conn: &RustConnection, deadline: Instant) -> Option<Event> {
        loop {
            if let Some(event) = conn.poll_for_event().ok()? {
                return Some(event);
            }
            let left = Timespec::try_from(deadline.checked_duration_since(Instant::now())?).ok()?;
            match poll(
                &mut [PollFd::new(conn.stream(), PollFlags::IN)],
                Some(&left),
            ) {
                Ok(_) | Err(Errno::INTR) => {}
                Err(_) => return None,
            }
        }
    }
}
