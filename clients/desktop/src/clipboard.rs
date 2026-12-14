//! The text that a paste reads from the clipboard. Another program owns the clipboard and hands
//! its text over itself, which may take seconds, or never happen: GPUI's own read would wait for
//! it on the UI thread, with every key and frame behind it. So the viewer reads the clipboard on a
//! thread of its own: on X11 over a connection of its own, on Wayland and macOS through the
//! system's helper (`wl-paste`, `pbpaste`), and on Windows with the system's own calls. Either way
//! the text is made ready to paste ([`Pasted::new`]) off the UI thread.

use crate::answering::Pasted;
use gpui::{App, Task};
use smol::channel::{Receiver, Sender};
use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

/// How long the clipboard's owner has to hand over its text: as long as GPUI's own X11 read
/// waits for it.
const WAIT: Duration = Duration::from_secs(4);

/// The reader of every paste's text.
static READER: Reader = Reader::new(WAIT);

/// The clipboard's text, if it has any, for a paste in the stretch of typing `session`.
pub(crate) fn text(cx: &App, session: u64) -> Task<Option<Pasted>> {
    #[cfg(target_os = "linux")]
    let source = match cx.compositor_name() {
        "X11" => Source::X11,
        "Wayland" => Source::Helper(&["wl-paste", "--no-newline", "--type", "text"]),
        // Without a display there is no clipboard.
        _ => return Task::ready(None),
    };
    #[cfg(target_os = "macos")]
    let source = Source::Helper(&["/usr/bin/pbpaste", "-Prefer", "txt"]);
    #[cfg(windows)]
    let source = Source::Windows;
    let text = READER.read(session, source);
    let executor = cx.background_executor();
    // Nothing ends Windows' own wait on the clipboard's owner: a paste waits for it no longer than
    // for X11's.
    #[cfg(windows)]
    let late = executor.timer(READER.wait);
    executor.spawn(async move {
        let pasted = async { text.recv().await.ok().flatten() };
        #[cfg(windows)]
        let pasted = smol::future::or(pasted, async {
            late.await;
            None
        });
        let pasted = pasted.await?;
        // A paste has a copy of its own only when another shares its read.
        Some(Arc::try_unwrap(pasted).unwrap_or_else(|shared| (*shared).clone()))
    })
}

/// The stretch of typing `session` has ended, and its pastes with it: a read that waits for the
/// clipboard for them stops.
pub(crate) fn abandon(session: u64) {
    READER.abandon(session);
}

/// Where a read finds the clipboard's text.
#[derive(Clone, Copy)]
enum Source {
    #[cfg(target_os = "linux")]
    X11,
    /// A program, and its arguments, that writes the clipboard's text out and ends.
    #[cfg(unix)]
    Helper(&'static [&'static str]),
    #[cfg(windows)]
    Windows,
}

impl Source {
    /// The clipboard's text, made ready to paste. None if it has none, or the read stops or runs
    /// out of time first.
    fn text(self, reader: &Reader) -> Option<Pasted> {
        match self {
            #[cfg(target_os = "linux")]
            Self::X11 => x11::text(reader),
            #[cfg(unix)]
            Self::Helper(command) => helper::text(reader, command).map(Pasted::new),
            #[cfg(windows)]
            Self::Windows => win32::text(reader).map(Pasted::new),
        }
    }
}

/// How [`Read::stop`] ends a read's wait on the clipboard's owner at once.
#[derive(Clone, Copy)]
enum Stop {
    /// Its X11 connection fails.
    #[cfg(target_os = "linux")]
    Socket(std::os::fd::RawFd),
    /// Its helper's process group, which holds what the helper started too, ends.
    #[cfg(unix)]
    Group(i32),
}

/// Reads the clipboard for pastes, one read at a time.
struct Reader {
    /// The read in flight, while there is one. There is never more than one, on one thread and
    /// one connection or helper, so that pastes against an owner that has stopped hold one of each,
    /// not one each: a paste asked for meanwhile in the same stretch of typing takes the text that
    /// the read brings. A paste from a later stretch, which begins only once the read's own has
    /// ended, takes the read over and starts it again: what the owner hands over for a read asked
    /// before it never reaches it.
    read: Mutex<Option<Read>>,
    /// How long a read waits for the clipboard's owner.
    wait: Duration,
}

struct Read {
    /// The stretch of typing that its pastes come from.
    session: u64,
    /// The pastes that wait for it: none, once their stretch of typing has ended.
    waiting: Vec<Sender<Option<Arc<Pasted>>>>,
    /// It must start again, for a paste asked for since it began.
    again: bool,
    /// How to stop it, while it waits on the clipboard's owner.
    stop: Option<Stop>,
}

impl Read {
    /// Ends the read's wait on the clipboard's owner at once.
    fn stop(&self) {
        let Some(stop) = self.stop else {
            return;
        };
        match stop {
            #[cfg(target_os = "linux")]
            Stop::Socket(socket) => x11::stop(socket),
            #[cfg(unix)]
            Stop::Group(group) => helper::end(group),
        }
    }
}

impl Reader {
    const fn new(wait: Duration) -> Self {
        Self {
            read: Mutex::new(None),
            wait,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Read>> {
        self.read.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The clipboard's text for a paste in the stretch of typing `session`, from the read in
    /// flight or a new one from `source`.
    fn read(&'static self, session: u64, source: Source) -> Receiver<Option<Arc<Pasted>>> {
        let (paste, text) = smol::channel::bounded(1);
        let mut read = self.lock();
        if let Some(read) = &mut *read {
            // A paste that gave up waiting shares nothing more: one asked for since then waits on
            // no read that it outlasted, but on a new one.
            read.waiting.retain(|paste| !paste.is_closed());
        }
        match &mut *read {
            Some(read) if read.session == session && !read.waiting.is_empty() => {
                read.waiting.push(paste);
            }
            Some(read) => {
                // The pastes it reads for, if any, never land: their stretch of typing has ended,
                // or they gave up waiting.
                read.session = session;
                read.waiting = vec![paste];
                read.again = true;
                read.stop();
            }
            None => {
                // Without a thread, there is no read: the paste brings nothing.
                if thread::Builder::new()
                    .name("easl-paste".into())
                    .spawn(move || self.serve(source))
                    .is_ok()
                {
                    *read = Some(Read {
                        session,
                        waiting: vec![paste],
                        again: false,
                        stop: None,
                    });
                }
            }
        }
        text
    }

    /// The stretch of typing `session` has ended: the read for its pastes, if one is in flight,
    /// stops, and its thread ends.
    fn abandon(&self, session: u64) {
        if let Some(read) = &mut *self.lock()
            && read.session == session
        {
            read.waiting.clear();
            read.stop();
        }
    }

    /// The reader's thread: reads the clipboard, again while pastes from a later stretch of typing
    /// ask for it, then hands the text to the pastes that wait for it.
    fn serve(&self, source: Source) {
        loop {
            let pasted = source.text(self).map(Arc::new);
            let mut read = self.lock();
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

    /// The read's wait on the clipboard's owner, open to [`Read::stop`] through `stop` until it is
    /// dropped, before what `stop` ends is let go. None if the read is no longer wanted as it
    /// stands: its pastes went, or a later stretch of typing asked for it again.
    fn open(&self, stop: Option<Stop>) -> Option<Open<'_>> {
        let mut read = self.lock();
        let read = read.as_mut()?;
        // A paste that gave up waiting wants nothing more.
        read.waiting.retain(|paste| !paste.is_closed());
        if read.again || read.waiting.is_empty() {
            return None;
        }
        read.stop = stop;
        Some(Open(self))
    }
}

/// A read's wait on the clipboard's owner: see [`Reader::open`].
struct Open<'a>(&'a Reader);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        if let Some(read) = &mut *self.0.lock() {
            read.stop = None;
        }
    }
}

#[cfg(target_os = "linux")]
mod x11 {
    use super::{Pasted, Reader, Stop};
    use crate::answering::NOTE_BYTES;
    use rustix::{
        event::{PollFd, PollFlags, Timespec, poll},
        io::Errno,
        net::{Shutdown, shutdown},
    };
    use std::{
        os::fd::{AsRawFd, BorrowedFd, RawFd},
        time::Instant,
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

    /// Ends the wait of the read whose X11 connection is `socket` at once: the connection fails.
    pub(super) fn stop(socket: RawFd) {
        // SAFETY: the reader closes the connection only once it has taken `socket` back, under the
        // lock that the caller holds.
        let _ = shutdown(unsafe { BorrowedFd::borrow_raw(socket) }, Shutdown::Both);
    }

    /// The clipboard's UTF-8 text. None if it is empty, its owner refuses text, the owner does
    /// not hand it all over in time, or the read stops.
    pub(super) fn text(reader: &Reader) -> Option<Pasted> {
        let deadline = Instant::now() + reader.wait;
        let (conn, screen) = x11rb::connect(None).ok()?;
        // Dropped before the connection is.
        let _open = reader.open(Some(Stop::Socket(conn.stream().as_raw_fd())))?;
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
        // GetProperty deletes only when it reaches the end of the property.
        const PAGE_WORDS: u32 = 64 << 10;
        let get = |offset, words| {
            deadline.checked_duration_since(Instant::now())?;
            conn.get_property(true, window, property, AtomEnum::ANY, offset, words)
                .ok()?
                .reply()
                .ok()
        };
        let next_part = || {
            loop {
                if let Event::PropertyNotify(event) = next(&conn, deadline)?
                    && event.atom == property
                    && event.state == Property::NEW_VALUE
                {
                    return Some(());
                }
            }
        };
        let mut page = get(0, PAGE_WORDS)?;
        let incremental = page.type_ == incr;
        if incremental {
            next_part()?;
            page = get(0, PAGE_WORDS)?;
        } else if page.bytes_after == 0 {
            return String::from_utf8(page.value).ok().map(Pasted::new);
        }
        let mut bytes = Vec::new();
        let mut offset = 0;
        loop {
            let more = page.bytes_after != 0;
            let read = page.value.len();
            if let Err(len) = keep(&mut bytes, page.value) {
                drop(bytes);
                if incremental {
                    // Keep acknowledging INCR properties until the empty terminator, or the
                    // owner may never serve another paste. No more payload is needed.
                    let drain = || {
                        let delete = || {
                            conn.delete_property(window, property).ok()?;
                            conn.flush().ok()
                        };
                        if more {
                            delete()?;
                        }
                        loop {
                            next_part()?;
                            if get(0, 0)?.bytes_after == 0 {
                                return Some(());
                            }
                            delete()?;
                        }
                    };
                    let _ = drain();
                }
                return Some(Pasted::cut(len));
            }
            if more {
                offset += (read / 4) as u32;
            } else if incremental && read != 0 {
                next_part()?;
                offset = 0;
            } else {
                return String::from_utf8(bytes).ok().map(Pasted::new);
            }
            page = get(offset, PAGE_WORDS)?;
        }
    }

    pub(super) fn keep(bytes: &mut Vec<u8>, mut page: Vec<u8>) -> Result<(), usize> {
        if page.contains(&b'\r') {
            page.retain(|&byte| byte != b'\r');
        }
        let len = bytes.len() + page.len();
        if len > NOTE_BYTES {
            return Err(len);
        }
        if len > bytes.capacity() {
            bytes.reserve_exact(len.next_power_of_two() - bytes.len());
        }
        bytes.extend(page);
        Ok(())
    }

    /// The connection's next event, waiting for it until `deadline` at most.
    fn next(conn: &RustConnection, deadline: Instant) -> Option<Event> {
        loop {
            let left = Timespec::try_from(deadline.checked_duration_since(Instant::now())?).ok()?;
            if let Some(event) = conn.poll_for_event().ok()? {
                return Some(event);
            }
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

/// A read through the system's helper, a program that writes the clipboard's text out and ends.
/// The helper leads a process group of its own, which holds whatever it starts too (`wl-paste`
/// copies through `cat`): the read ends the group when its paste no longer wants it or its time
/// runs out, though it never wrote a byte, and reaps the helper before the read ends.
#[cfg(unix)]
mod helper {
    use super::{Reader, Stop};
    use std::{
        ffi::{c_int, c_short},
        io::{self, Read as _},
        os::{fd::AsRawFd, unix::process::CommandExt as _},
        process::{ChildStdout, Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    // The C library's own, which std links: rustix, which the X11 read polls with, is the
    // viewer's on Linux only.
    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }
    #[cfg(target_os = "linux")]
    type Nfds = std::ffi::c_ulong;
    #[cfg(not(target_os = "linux"))]
    type Nfds = std::ffi::c_uint;
    const POLLIN: c_short = 1;
    const SIGKILL: c_int = 9;
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: Nfds, timeout: c_int) -> c_int;
        pub(super) fn kill(pid: c_int, signal: c_int) -> c_int;
    }

    /// The text that `command` writes out, if it ends well. None if it cannot start, fails, or
    /// has not finished when the reader's wait runs out or the read stops.
    pub(super) fn text(reader: &Reader, command: &[&str]) -> Option<String> {
        let deadline = Instant::now() + reader.wait;
        let (program, args) = command.split_first()?;
        let mut helper = Command::new(program);
        helper
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0);
        // `pbpaste` writes in the locale's encoding, which an app opened from the Finder lacks.
        #[cfg(target_os = "macos")]
        helper.env("LC_ALL", "en_US.UTF-8");
        let mut child = helper.spawn().ok()?;
        // It leads its group, whose number is its own.
        let group = child.id() as i32;
        let open = reader.open(Some(Stop::Group(group)));
        let bytes = open
            .as_ref()
            .and_then(|_| drain(child.stdout.take()?, deadline));
        // From here only this thread ends the group, and only before it reaps the helper, so that
        // the group's number is still its own.
        drop(open);
        let ended = loop {
            match child.try_wait() {
                Ok(Some(ended)) => break ended,
                // A helper that has closed its output is about to end on its own.
                Ok(None) if bytes.is_some() && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(1));
                }
                _ => {
                    end(group);
                    break child.wait().ok()?;
                }
            }
        };
        String::from_utf8(bytes.filter(|_| ended.success())?).ok()
    }

    /// Ends the process group `group`, and all in it.
    pub(super) fn end(group: i32) {
        // SAFETY: a plain call. `group` is a helper's, which leads it and is not reaped while
        // anything may call this.
        unsafe { kill(-group, SIGKILL) };
    }

    /// All that `stdout` holds once every writer has closed it, read as it comes so that a full
    /// pipe never holds the helper up. None if a read fails or `deadline` passes first.
    fn drain(mut stdout: ChildStdout, deadline: Instant) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut part = [0; 64 << 10];
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            // Rounded up, so that it does not wake before the deadline with nothing to read.
            let left = c_int::try_from(left.as_micros().div_ceil(1000)).unwrap_or(c_int::MAX);
            let mut ready = PollFd {
                fd: stdout.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            };
            // SAFETY: `ready` is one pollfd, alive for the call.
            if unsafe { poll(&mut ready, 1, left) } < 0
                && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
            {
                return None;
            }
            if ready.revents == 0 {
                continue;
            }
            match stdout.read(&mut part) {
                Ok(0) => return Some(bytes),
                Ok(read) => bytes.extend_from_slice(&part[..read]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }
}

/// A read with Windows' own calls. Nothing ends Windows' wait on an owner that renders its text
/// only when asked for it: the read ends when that wait does, and its pastes stop waiting for it
/// sooner (see [`text`]).
#[cfg(windows)]
mod win32 {
    use super::Reader;
    use std::{ffi::c_void, ptr, slice};

    const CF_UNICODETEXT: u32 = 13;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(owner: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardData(format: u32) -> *mut c_void;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalLock(memory: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(memory: *mut c_void) -> i32;
        fn GlobalSize(memory: *mut c_void) -> usize;
    }

    /// The clipboard's text. None if it has none, another program has it open, or no paste wants
    /// it any more.
    pub(super) fn text(reader: &Reader) -> Option<String> {
        // There is nothing to stop, but no reason to wait if the pastes have gone.
        reader.open(None)?;
        // SAFETY: plain calls. The clipboard is open on this thread until `_close` is dropped, and
        // its text stays where `GlobalLock` puts it, `GlobalSize` bytes long, until it is unlocked.
        unsafe {
            if OpenClipboard(ptr::null_mut()) == 0 {
                return None;
            }
            let _close = Close;
            // Its owner may render it only now, while this waits.
            let data = GetClipboardData(CF_UNICODETEXT);
            if data.is_null() {
                return None;
            }
            let words = GlobalLock(data).cast::<u16>();
            if words.is_null() {
                return None;
            }
            let words = slice::from_raw_parts(words, GlobalSize(data) / 2);
            // It ends at its first NUL, or with its memory.
            let end = words
                .iter()
                .position(|&word| word == 0)
                .unwrap_or(words.len());
            let text = String::from_utf16_lossy(&words[..end]);
            GlobalUnlock(data);
            Some(text)
        }
    }

    /// Closes the clipboard that this thread opened.
    struct Close;

    impl Drop for Close {
        fn drop(&mut self) {
            // SAFETY: a plain call, on the thread that opened the clipboard.
            unsafe { CloseClipboard() };
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        fs,
        path::{Path, PathBuf},
        time::Instant,
    };

    /// Where the helpers below, which the test process starts, leave `name`: nothing there yet.
    fn scratch(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("easl-paste-{}-{name}", std::process::id()));
        let _ = fs::remove_file(&path);
        path
    }

    /// The number that a helper writes to `path` once it has started.
    fn started(path: &Path) -> i32 {
        let asked = Instant::now();
        loop {
            if let Some(pid) = fs::read_to_string(path)
                .ok()
                .and_then(|pid| pid.trim().parse().ok())
            {
                return pid;
            }
            assert!(
                asked.elapsed() < Duration::from_secs(20),
                "the helper never started"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Whether the process `pid` is there, if only to be reaped.
    fn exists(pid: i32) -> bool {
        // SAFETY: a plain call: signal 0 only asks whether the process is there.
        unsafe { helper::kill(pid, 0) == 0 }
    }

    /// The text that a paste hears from its read, waiting no longer than a broken read would take.
    fn answer(text: Receiver<Option<Arc<Pasted>>>) -> Option<String> {
        smol::block_on(smol::future::or(
            async { Some(text.recv().await.ok().flatten()) },
            async {
                smol::Timer::after(Duration::from_secs(20)).await;
                None
            },
        ))
        .expect("the paste heard nothing")
        .map(|pasted| (*pasted).clone().into_text())
    }

    // Each test has a reader of its own, so that tests at once do not take over each other's reads.

    /// A paste asks and goes on at once while the helper waits on the clipboard's owner; a paste
    /// asked for meanwhile takes the same text from the same helper, made ready as a note takes it.
    #[test]
    fn pastes_wait_for_their_helper_off_the_thread_that_asks() {
        static OWN: Reader = Reader::new(Duration::from_secs(20));
        let (go, runs) = (scratch("go"), scratch("runs"));
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"dir="${TMPDIR:-/tmp}/easl-paste-$PPID"; echo run >> "$dir-runs"; i=0
            while [ ! -e "$dir-go" ] && [ $i -lt 2000 ]; do sleep 0.01; i=$((i + 1)); done
            printf 'one\r\ntwo'"#,
        ]);
        let first = OWN.read(1, source);
        let second = OWN.read(1, source);
        assert!(
            first.is_empty() && second.is_empty(),
            "a paste waited for the helper"
        );
        fs::write(&go, "").unwrap();
        assert_eq!(answer(first).as_deref(), Some("one\ntwo"));
        assert_eq!(answer(second).as_deref(), Some("one\ntwo"));
        assert_eq!(fs::read_to_string(&runs).unwrap(), "run\n");
        let _ = (fs::remove_file(go), fs::remove_file(runs));
    }

    /// A helper that never finishes, though it filled its pipe first, ends when the read's time
    /// runs out, and is reaped before its paste hears that there is nothing.
    #[test]
    fn a_helper_that_never_finishes_ends_when_its_time_runs_out() {
        static OWN: Reader = Reader::new(Duration::from_secs(1));
        let pid = scratch("stalled");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"echo $$ > "${TMPDIR:-/tmp}/easl-paste-$PPID-stalled"
            head -c 1000000 /dev/zero; exec sleep 60"#,
        ]);
        let asked = Instant::now();
        assert_eq!(answer(OWN.read(2, source)), None);
        let waited = asked.elapsed();
        assert!(
            (Duration::from_secs(1)..Duration::from_secs(10)).contains(&waited),
            "{waited:?}"
        );
        assert!(!exists(started(&pid)), "the helper outlived its read");
        assert!(OWN.lock().is_none());
        let _ = fs::remove_file(pid);
    }

    /// A paste whose stretch of typing ends stops its helper at once, long before the read's time
    /// would run out.
    #[test]
    fn abandoning_a_paste_ends_its_helper_at_once() {
        static OWN: Reader = Reader::new(Duration::from_secs(60));
        let pid = scratch("abandoned");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"echo $$ > "${TMPDIR:-/tmp}/easl-paste-$PPID-abandoned"; exec sleep 60"#,
        ]);
        let text = OWN.read(3, source);
        let stalled = started(&pid);
        let asked = Instant::now();
        OWN.abandon(3);
        assert_eq!(answer(text), None);
        while OWN.lock().is_some() {
            assert!(
                asked.elapsed() < Duration::from_secs(10),
                "the read outlived its paste"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!exists(stalled), "the helper outlived its paste");
        let _ = fs::remove_file(pid);
    }

    /// A paste from a later stretch of typing ends the helper that an earlier one waits on, and
    /// reads again for itself.
    #[test]
    fn a_later_stretch_of_typing_ends_the_helper_and_reads_again() {
        static OWN: Reader = Reader::new(Duration::from_secs(60));
        let pid = scratch("taken-over");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"pid="${TMPDIR:-/tmp}/easl-paste-$PPID-taken-over"
            if [ -e "$pid" ]; then printf later; exit; fi; echo $$ > "$pid"; exec sleep 60"#,
        ]);
        let early = OWN.read(4, source);
        let stalled = started(&pid);
        let later = OWN.read(5, source);
        assert_eq!(answer(early), None);
        assert_eq!(answer(later).as_deref(), Some("later"));
        assert!(!exists(stalled), "the earlier helper outlived its read");
        let _ = fs::remove_file(pid);
    }

    /// A paste that gave up waiting, as one on Windows does when its time runs out, leaves its
    /// read to no one: a paste asked for after it in the same stretch of typing reads again, not
    /// the text that the read it outlasted would bring.
    #[test]
    fn a_paste_after_one_that_gave_up_reads_again() {
        static OWN: Reader = Reader::new(Duration::from_secs(60));
        let pid = scratch("given-up");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"pid="${TMPDIR:-/tmp}/easl-paste-$PPID-given-up"
            if [ -e "$pid" ]; then printf fresh; exit; fi; echo $$ > "$pid"; exec sleep 60"#,
        ]);
        let given_up = OWN.read(9, source);
        let stalled = started(&pid);
        drop(given_up);
        assert_eq!(answer(OWN.read(9, source)).as_deref(), Some("fresh"));
        assert!(!exists(stalled), "the read that no one waited for went on");
        let _ = fs::remove_file(pid);
    }

    /// A helper that cannot start, or fails, brings nothing; a text longer than a pipe holds
    /// arrives whole.
    #[test]
    fn a_missing_or_failing_helper_brings_nothing_and_a_long_text_arrives_whole() {
        static OWN: Reader = Reader::new(Duration::from_secs(20));
        let missing = Source::Helper(&["/nonexistent/easl-paste-helper"]);
        assert_eq!(answer(OWN.read(6, missing)), None);
        let failing = Source::Helper(&["sh", "-c", "printf partial; exit 1"]);
        assert_eq!(answer(OWN.read(7, failing)), None);
        let long = Source::Helper(&["sh", "-c", r"head -c 1000000 /dev/zero | tr '\0' a"]);
        let long = answer(OWN.read(8, long)).expect("the long text arrived");
        assert!(long.len() == 1_000_000 && long.bytes().all(|byte| byte == b'a'));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn x11_counts_paged_text_after_stripping_carriage_returns() {
        use crate::answering::NOTE_BYTES;

        let raw = "é\r\n".repeat(NOTE_BYTES / 3).into_bytes();
        let mut bytes = Vec::new();
        for page in raw.chunks((1 << 16) - 1) {
            x11::keep(&mut bytes, page.to_vec()).unwrap();
        }
        x11::keep(&mut bytes, b"\r!".to_vec()).unwrap();
        assert_eq!(x11::keep(&mut bytes, b"\r?".to_vec()), Err(NOTE_BYTES + 1));
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "é\n".repeat(NOTE_BYTES / 3) + "!"
        );
    }
}
