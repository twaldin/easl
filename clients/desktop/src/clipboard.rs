//! The text that a paste reads from the clipboard, and the text that Copy and Cut put there.
//! Another program owns the clipboard and hands its text over itself, which may take seconds, or
//! never happen: GPUI's own read would wait for it on the UI thread, with every key and frame
//! behind it. So the viewer reads the clipboard on a thread of its own: on X11 over a connection
//! of its own, on Wayland and macOS through the system's helper (`wl-paste`, `pbpaste`), and on
//! Windows with the system's own calls. Either way the text is made ready to paste
//! ([`Pasted::new`]) off the UI thread. A write takes the clipboard without the UI thread waiting
//! on it either, on a thread of its own, and says whether the clipboard took its text ([`write`]).

use crate::answering::Pasted;
use easl_desktop::browser_surface::Clip;
use gpui::{App, Task};
use smol::channel::{Receiver, Sender};
use std::{
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// How long the clipboard's owner has to hand over its text: as long as GPUI's own X11 read
/// waits for it. A Cut waits as long to hear that the clipboard took its text.
const WAIT: Duration = Duration::from_secs(4);
/// How long a write has to put a Copy's text on the clipboard: for `wl-copy` to take it and end,
/// for macOS's pasteboard to take it, for Windows to open the clipboard that another program
/// holds open, or on X11 for the viewer's hold to take the clipboard, and the clipboard to hand
/// back its text.
/// The hold has as long to hand the text over to each client that asks for it.
const WRITE: Duration = Duration::from_secs(2);
/// How many threads may read the clipboard at once, each read on one of them with a connection or
/// helper of its own: a read that nothing stops, as on an X server that never answers, holds its
/// thread, and the reads after it wait for one of these rather than pile up threads of their own.
const READS: usize = 4;
/// How long the viewer's close waits for the clipboard, at most, from when it begins: for the
/// hold on X11 to hand its text over to the clipboard manager, and for the helpers that the reads
/// and the write started to be reaped, however long a clipboard manager stalls, where GPUI's own
/// hold gives the manager 100 ms. It bounds the clipboard's part of the quit alone: the rest of
/// the quit comes on top of it, and no bound on the whole quit follows from it.
const CLOSE: Duration = Duration::from_millis(20);

pub(crate) const CANVAS_BYTES: usize = 32 * 1024 * 1024;
/// The largest image that a terminal takes, pasted or dropped.
pub(crate) const IMAGE_BYTES: usize = 32 * 1024 * 1024;

/// The writer of every Copy's and Cut's text.
static WRITER: Writer = Writer::new(WRITE);
/// The writer of the text that is selected in a terminal, on Wayland.
#[cfg(target_os = "linux")]
static PRIMARY: Writer = Writer::new(WRITE);
/// The reader of every paste's text.
static READER: Reader = Reader::new(WAIT, &WRITER);

/// The clipboard's text, if it has any, for the paste `paste` in the stretch of typing `session`:
/// the paste's own number, which no other paste has, and by which [`forget`] lets it go. It is
/// what the clipboard held as the paste was asked for, or once the copy on its way then ended;
/// nothing where that cannot be told, as on X11 before the viewer's watch on who owns the
/// clipboard has told anything ([`watch`]).
pub(crate) fn text(cx: &App, session: u64, paste: u64) -> Task<Option<Pasted>> {
    text_for(cx, session, paste, false)
}

pub(crate) fn canvas_text(cx: &App, request: u64) -> Task<Option<Pasted>> {
    text_for(cx, request, request, true)
}

/// The clipboard's image as its owner encodes it, off the UI thread, within [`WAIT`]. Nothing on
/// Windows.
pub(crate) fn image(cx: &App) -> Task<Option<Vec<u8>>> {
    let executor = cx.background_executor();
    #[cfg(target_os = "linux")]
    {
        let x11 = cx.compositor_name() == "X11";
        executor.spawn(async move {
            if x11 {
                return smol::unblock(|| x11::image(Instant::now() + WAIT)).await;
            }
            for kind in ["image/png", "image/jpeg", "image/webp", "image/gif"] {
                let bytes = helper_output(&["wl-paste", "--no-newline", "--type", kind], IMAGE_BYTES).await?;
                if !bytes.is_empty() {
                    return Some(bytes);
                }
            }
            None
        })
    }
    #[cfg(target_os = "macos")]
    return executor.spawn(smol::unblock(pasteboard::image));
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    executor.spawn(async { None })
}

/// The formats beyond plain text that a local browser editor can paste.
pub(crate) fn page_formats(cx: &App, primary: bool) -> Task<Clip> {
    #[cfg(target_os = "linux")]
    {
        let executor = cx.background_executor();
        if cx.compositor_name() == "X11" {
            let owner = if primary { None } else { x11::told() };
            if !primary && owner.is_none() {
                return Task::ready(Clip::default());
            }
            return executor.spawn(smol::unblock(move || x11::page_formats(Instant::now() + WAIT, primary, owner)));
        }
        if cx.compositor_name() == "Wayland" {
            return executor.spawn(async move {
                let paste = |kind| async move {
                    let mut command = vec!["wl-paste", "--no-newline", "--type", kind];
                    if primary {
                        command.push("--primary");
                    }
                    helper_output(&command, IMAGE_BYTES).await.filter(|bytes| !bytes.is_empty())
                };
                let html = if primary { None } else { paste("text/html").await.and_then(|bytes| String::from_utf8(bytes).ok()) };
                let png = paste("image/png").await;
                Clip { text: None, html, png }
            });
        }
    }
    #[cfg(target_os = "macos")]
    if !primary {
        let image = image(cx);
        return cx.background_executor().spawn(async move { Clip { png: image.await, ..Clip::default() } });
    }
    let _ = (cx, primary);
    Task::ready(Clip::default())
}

fn text_for(cx: &App, session: u64, paste: u64, canvas: bool) -> Task<Option<Pasted>> {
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
    let (text, deadline) = READER.read_for(session, paste, source, canvas);
    let executor = cx.background_executor();
    // A paste waits no longer than its read's time, though nothing ends Windows' own wait on the
    // clipboard's owner, and the read may still wait for a thread to serve it.
    let late = executor.timer(deadline.saturating_duration_since(Instant::now()));
    executor.spawn(async move {
        let pasted = smol::future::or(async { text.recv().await.ok().flatten() }, async {
            late.await;
            None
        })
        .await?;
        // A paste has a copy of its own only when another shares its read.
        Some(Arc::try_unwrap(pasted).unwrap_or_else(|shared| (*shared).clone()))
    })
}

/// Sets the viewer's watch on who owns the clipboard going, off the UI thread, so that it has
/// told who owns it by the time a paste is asked for: on X11 alone, where a paste is bound to the
/// owner that the watch last told of as it was asked for, and one asked for before the watch has
/// told anything brings nothing ([`Reads`]). Once it is going, or elsewhere, nothing.
pub(crate) fn watch(cx: &App) {
    #[cfg(target_os = "linux")]
    if cx.compositor_name() == "X11" {
        x11::watch();
    }
    #[cfg(not(target_os = "linux"))]
    let _ = cx;
}

/// The stretch of typing `session` has ended, and its pastes with it: a read that waits for the
/// clipboard for them stops.
pub(crate) fn abandon(session: u64) {
    READER.abandon(session);
}

/// The paste `paste` no longer wants the clipboard's text, as once what it would land in is gone
/// or typed over: it hears nothing, at once, and the read that it waits for stops, unless another
/// paste waits for it too, and no paste after it shares that read. A paste that has heard, or
/// none of that number, is no matter.
pub(crate) fn forget(paste: u64) {
    READER.forget(paste);
}

/// Puts `text` on the clipboard, for Copy or Cut, off the UI thread, and says whether the
/// clipboard took it, within [`WAIT`]. The [`Writer`] puts it there on a thread of its own, in its
/// turn after the copies before it, and only while its time, which runs from now, lasts. On X11
/// the viewer's own hold on the clipboard takes it then, on a connection and a thread of its own,
/// and hands the text over to whoever asks for it, as GPUI's own hold would ([`x11::put`]); and
/// the write took only if the clipboard hands back the same text to another connection of the
/// writer's own. On Wayland GPUI would write the text to each reader from the UI thread, into a
/// pipe that a slow reader can keep full, so `wl-copy` serves it instead (and without `wl-copy`
/// nothing is copied, and a Cut's text comes back). On macOS AppKit's own calls put the text on
/// the pasteboard as plain text alone, whatever it starts with, where `pbcopy` would publish text
/// that starts as RTF or EPS does as that instead. On Windows the system's own calls take the
/// clipboard, which waits for its owner to let it go.
pub(crate) fn write(cx: &App, text: String) -> Task<bool> {
    #[cfg(target_os = "linux")]
    let Some(sink) = sink(cx.compositor_name()) else {
        // Without a display there is no clipboard.
        return Task::ready(false);
    };
    #[cfg(target_os = "macos")]
    let sink = Sink::Pasteboard;
    #[cfg(windows)]
    let sink = Sink::Windows;
    let written = WRITER.write(sink, text);
    let executor = cx.background_executor();
    // Nothing ends Windows' own wait on the clipboard's owner: a Cut hears no later than a paste.
    let late = executor.timer(WAIT);
    executor.spawn(smol::future::or(
        async move { written.recv().await.unwrap_or(false) },
        async move {
            late.await;
            false
        },
    ))
}

/// Makes `text` the primary selection, which a middle click pastes. Only Linux has one.
pub(crate) fn write_primary(cx: &App, text: String) {
    #[cfg(target_os = "linux")]
    match cx.compositor_name() {
        // GPUI serves it from a thread of its own.
        "X11" => cx.write_to_primary(gpui::ClipboardItem::new_string(text)),
        "Wayland" => drop(PRIMARY.write(Sink::Helper(WL_COPY_PRIMARY), text)),
        _ => {}
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (cx, text);
}

/// The primary selection's text, off the UI thread, within [`WAIT`]. None if it is longer than a
/// note holds.
pub(crate) fn primary(cx: &App) -> Task<Option<String>> {
    #[cfg(target_os = "linux")]
    {
        let read = match cx.compositor_name() {
            "X11" => smol::unblock(|| x11::primary(Instant::now() + WAIT)),
            "Wayland" => {
                return cx.background_executor().spawn(async {
                    let command = &["wl-paste", "--primary", "--no-newline", "--type", "text"];
                    String::from_utf8(helper_output(command, crate::answering::NOTE_BYTES).await?).ok()
                });
            }
            _ => return Task::ready(None),
        };
        cx.background_executor().spawn(read)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cx;
        Task::ready(None)
    }
}

/// What `command` prints, within [`WAIT`]: nothing if it fails, and None if it is more than `most`
/// bytes.
#[cfg(target_os = "linux")]
async fn helper_output(command: &[&str], most: usize) -> Option<Vec<u8>> {
    use smol::io::AsyncReadExt as _;
    let mut child = smol::process::Command::new(command[0]);
    child.args(&command[1..])
        .stdin(smol::process::Stdio::null()).stdout(smol::process::Stdio::piped())
        .stderr(smol::process::Stdio::null()).kill_on_drop(true);
    let read = async {
        let mut child = child.spawn().ok()?;
        let mut bytes = Vec::new();
        child.stdout.take()?.take(most as u64 + 1).read_to_end(&mut bytes).await.ok()?;
        // Too much, and ended here rather than waited for.
        if bytes.len() > most {
            return None;
        }
        Some(if child.status().await.ok()?.success() { bytes } else { Vec::new() })
    };
    smol::future::or(read, async {
        smol::Timer::after(WAIT).await;
        None
    }).await
}

/// Puts a picture, encoded as PNG, on the clipboard, off the UI thread, and says whether the
/// clipboard took it, within [`WAIT`]. GPUI's own calls offer text alone on Linux.
pub(crate) fn write_png(cx: &App, png: Vec<u8>) -> Task<bool> {
    #[cfg(target_os = "linux")]
    {
        let deadline = Instant::now() + WAIT;
        let write = match sink(cx.compositor_name()) {
            Some(Sink::X11) => smol::unblock(move || x11::put_clip(&WRITER, Clip { png: Some(png), ..Clip::default() }, deadline)),
            Some(_) => smol::unblock(move || helper::write(&WRITER, WL_COPY_PNG, &png, deadline)),
            None => return Task::ready(false),
        };
        cx.background_executor().spawn(write)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png);
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&image));
        Task::ready(true)
    }
}

/// Puts what a browser page copied on the desktop. X11 can offer several formats at once.
pub(crate) fn write_page(cx: &App, clip: Clip) -> Task<bool> {
    #[cfg(target_os = "linux")]
    if clip.html.is_some() || clip.png.is_some() {
        let deadline = Instant::now() + WRITE;
        let write = match sink(cx.compositor_name()) {
            Some(Sink::X11) => smol::unblock(move || x11::put_clip(&WRITER, clip, deadline)),
            Some(_) => smol::unblock(move || {
                // wl-copy offers one MIME type per selection.
                if let Some(png) = clip.png {
                    helper::write(&WRITER, WL_COPY_PNG, &png, deadline)
                } else if let Some(html) = clip.html {
                    helper::write(&WRITER, &["wl-copy", "--type", "text/html"], html.as_bytes(), deadline)
                } else {
                    false
                }
            }),
            None => return Task::ready(false),
        };
        return cx.background_executor().spawn(write);
    }
    #[cfg(not(target_os = "linux"))]
    if let Some(png) = clip.png {
        return write_png(cx, png);
    }
    clip.text.map_or_else(|| Task::ready(false), |text| write(cx, text))
}

/// The viewer is closing. The reads of the clipboard stop, as no paste can land any more, and no
/// read starts a helper after it. The write on its way ends at once, with all that its helper
/// started, the copy that waits for it hears that the clipboard did not take its text, and no
/// write starts after it. On X11 the viewer's hold on the clipboard hands its text to the
/// clipboard manager, if there is one, which keeps it once the viewer is gone, as GPUI's own hold
/// would, and ends. What this returns is ready once the reads' helpers are reaped, the writer's
/// thread has reaped its helper and ended, and the hold has ended; or once [`CLOSE`] has passed,
/// when the hold's hand-over ends too, however long a clipboard manager stalls, and though
/// nothing ends Windows' own wait on the clipboard's owner. Each helper that a read or the write
/// has started, or is starting, ends at once all the same, though the system holds up the thread
/// that starts it before it can say how to end it ([`helper::Start`]): a close that does not wait
/// for that thread to reap it leaves nothing of it running.
pub(crate) fn stop(cx: &App) -> impl Future<Output = ()> + use<> {
    // One deadline for all of it, which the timer below keeps however the hold fares.
    let deadline = Instant::now() + CLOSE;
    let read = READER.stop();
    let written = WRITER.stop();
    #[cfg(target_os = "linux")]
    let (selected, held) = (PRIMARY.stop(), x11::release(deadline));
    let late = cx
        .background_executor()
        .timer(deadline.saturating_duration_since(Instant::now()));
    smol::future::or(
        async move {
            let _ = read.recv().await;
            let _ = written.recv().await;
            #[cfg(target_os = "linux")]
            let _ = (selected.recv().await, held.recv().await);
        },
        late,
    )
}

/// Puts a Copy's text on the pasteboard, if the viewer started this process to: what the process
/// ends with, which says whether the pasteboard took it. None if it did not: this process is the
/// viewer. See [`pasteboard`].
#[cfg(target_os = "macos")]
pub(crate) fn pasteboard_child() -> Option<std::process::ExitCode> {
    pasteboard::child()
}

/// `wl-copy`, with the arguments that offer what it takes as UTF-8 text.
#[cfg(target_os = "linux")]
const WL_COPY: &[&str] = &["wl-copy", "--type", "text/plain;charset=utf-8"];
#[cfg(target_os = "linux")]
const WL_COPY_PNG: &[&str] = &["wl-copy", "--type", "image/png"];
#[cfg(target_os = "linux")]
const WL_COPY_PRIMARY: &[&str] = &["wl-copy", "--primary", "--type", "text/plain;charset=utf-8"];

/// Where Copy and Cut put their text on Linux under `compositor`: on Wayland, `wl-copy`, which
/// takes the text, and serves it from a process of its own; on X11, the viewer's own hold on the
/// clipboard, which the writer reads back from; without a display, nowhere.
#[cfg(target_os = "linux")]
fn sink(compositor: &str) -> Option<Sink> {
    match compositor {
        "X11" => Some(Sink::X11),
        "Wayland" => Some(Sink::Helper(WL_COPY)),
        _ => None,
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn test_wayland_copy(text: &str) -> bool {
    static WRITER: Writer = Writer::new(Duration::from_secs(5));
    WRITER
        .write(sink("Wayland").unwrap(), text.into())
        .recv_blocking()
        .unwrap()
}

/// Where a write puts its text on the clipboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sink {
    /// The viewer's own hold on the clipboard takes the text: the write reads the clipboard back.
    #[cfg(target_os = "linux")]
    X11,
    /// A program, and its arguments, that takes the text on its input, puts it on the clipboard,
    /// and ends.
    #[cfg(any(target_os = "linux", all(test, unix)))]
    Helper(&'static [&'static str]),
    /// The viewer's own program, started to put the text on the pasteboard with AppKit's own
    /// calls, as plain text alone, in a process of its own ([`pasteboard`]).
    #[cfg(target_os = "macos")]
    Pasteboard,
    #[cfg(windows)]
    Windows,
    /// A stand-in for a write that nothing ends, which puts the text where its test sees it, as a
    /// hold on the clipboard takes it, then holds until its test lets it go, as the read back of a
    /// clipboard whose owner never answers does, and says that the clipboard took the text.
    #[cfg(all(test, unix))]
    Hold(&'static tests::Gate),
}

impl Sink {
    /// Puts `text` on the clipboard for `writer`, by `deadline` as far as the system lets anything
    /// end it: whether it did.
    fn write(self, writer: &Writer, text: &str, deadline: Instant) -> bool {
        match self {
            #[cfg(target_os = "linux")]
            Self::X11 => x11::put(writer, text, deadline),
            #[cfg(any(target_os = "linux", all(test, unix)))]
            Self::Helper(command) => helper::write(writer, command, text, deadline),
            #[cfg(target_os = "macos")]
            Self::Pasteboard => pasteboard::write(writer, text, deadline),
            #[cfg(windows)]
            Self::Windows => {
                // Nothing ends Windows' own wait, so nothing is open to the writer's stop.
                let _ = writer;
                win32::write(text, deadline)
            }
            #[cfg(all(test, unix))]
            Self::Hold(gate) => {
                gate.hold(text);
                true
            }
        }
    }
}

/// Puts the text of Copy and Cut on the clipboard, one write at a time, on one thread at most,
/// which runs only while there is text to write. Text copied while a write is on its way waits in
/// one place, with the one copy that waits to hear of it, which a later copy takes over: however
/// fast the user copies, and however long a write takes, there is one write on its way and one
/// text waiting, and the last copy's text goes last. Each copy hears of its own text alone. Text
/// reaches the clipboard only in its turn, never while the write before it is on its way, and
/// never once its time has run out.
struct Writer {
    writes: Mutex<Writes>,
    /// Told when the write of a copy ends, and when a read that waits for one is no longer
    /// wanted ([`Self::wake`]).
    idle: Condvar,
    /// How long a write has to put its text on the clipboard, from when it was copied, however
    /// long it waits for the write on its way before it.
    wait: Duration,
    /// How many copies have been asked for: a paste asked for after one reads the clipboard anew.
    generation: AtomicU64,
}

struct Writes {
    /// The copy to write next, where, when its time runs out, and who hears whether it reaches
    /// the clipboard. A later copy takes its place, which the clipboard would have taken as soon:
    /// this copy hears at once that its text never reached the clipboard, so that a Cut's text
    /// comes back.
    next: Option<(Sink, Arc<Copied>, Instant, Sender<bool>)>,
    /// The last copy asked for, while its write has yet to end: a paste asked for meanwhile
    /// brings its text, if the clipboard takes it ([`Reader::bring`]).
    last: Option<Arc<Copied>>,
    /// The writer's thread runs.
    busy: bool,
    /// How [`Writer::stop`] ends the write on its way at once, while it waits on its helper or
    /// its connection.
    stop: Option<Stop>,
    /// The viewer is closing: no write starts any more ([`Writer::stop`]).
    stopped: bool,
    /// What hears, as each is dropped, that the writer's thread has ended, once the viewer closes.
    ended: Vec<Sender<()>>,
}

/// A copy's text, and, once its write has ended, whether the clipboard took it. A paste asked for
/// while it was on its way holds it, and brings its text, whatever copies come after it
/// ([`Reader::bring`]).
struct Copied {
    text: String,
    took: OnceLock<bool>,
}

impl Writer {
    const fn new(wait: Duration) -> Self {
        Self {
            writes: Mutex::new(Writes {
                next: None,
                last: None,
                busy: false,
                stop: None,
                stopped: false,
                ended: Vec::new(),
            }),
            idle: Condvar::new(),
            wait,
            generation: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Writes> {
        self.writes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many copies have been asked for.
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Puts `text` on the clipboard through `sink`, after the write on its way, if any, without
    /// waiting for either: what it hears is whether the clipboard took the text. Its time runs
    /// from now. Once the viewer is closing, it hears at once that the clipboard did not take it.
    fn write(&'static self, sink: Sink, text: String) -> Receiver<bool> {
        let (written, heard) = smol::channel::bounded(1);
        let mut writes = self.lock();
        if writes.stopped {
            return heard;
        }
        self.generation.fetch_add(1, Ordering::AcqRel);
        let deadline = Instant::now() + self.wait;
        let copy = Arc::new(Copied {
            text,
            took: OnceLock::new(),
        });
        writes.last = Some(Arc::clone(&copy));
        if let Some((_, taken_over, _, told)) = writes.next.replace((sink, copy, deadline, written))
        {
            self.end(&mut writes, &taken_over, false);
            let _ = told.try_send(false);
        }
        if !writes.busy {
            writes.busy = thread::Builder::new()
                .name("easl-copy".into())
                .spawn(move || self.serve())
                .is_ok();
            if !writes.busy
                && let Some((_, copy, ..)) = writes.next.take()
            {
                // Without a thread, nothing is written: the copy hears so.
                self.end(&mut writes, &copy, false);
            }
        }
        heard
    }

    /// The writer's thread: writes the next text until there is none. One that waited for the
    /// write before it until its own time ran out is not written: its copy hears that the
    /// clipboard did not take it.
    fn serve(&self) {
        loop {
            let mut writes = self.lock();
            let Some((sink, copy, deadline, written)) = writes.next.take() else {
                writes.busy = false;
                writes.ended.clear();
                return;
            };
            drop(writes);
            let took = Instant::now() < deadline && sink.write(self, &copy.text, deadline);
            self.end(&mut self.lock(), &copy, took);
            let _ = written.try_send(took);
        }
    }

    /// The write of `copy` has ended, and the clipboard took its text or not, as the reads that
    /// wait for it hear ([`Self::settle`]).
    fn end(&self, writes: &mut Writes, copy: &Arc<Copied>, took: bool) {
        let _ = copy.took.set(took);
        if writes
            .last
            .as_ref()
            .is_some_and(|last| Arc::ptr_eq(last, copy))
        {
            writes.last = None;
        }
        self.idle.notify_all();
    }

    /// The wait of the write on its way, on its helper or its connection, open to [`Self::stop`]
    /// through `stop` until it is dropped, before what `stop` ends is let go, unless another took
    /// its place meanwhile. None once the viewer is closing: the write ends at once.
    #[cfg(unix)]
    fn open(&self, stop: Stop) -> Option<Writing<'_>> {
        let mut writes = self.lock();
        if writes.stopped {
            return None;
        }
        writes.stop = Some(stop);
        Some(Writing(self, stop))
    }

    /// The viewer is closing: no write starts any more, the copy that waits hears that the
    /// clipboard did not take its text, and the write on its way ends at once. What this returns
    /// hears, as it closes, that the writer's thread has ended, once it has reaped its helper.
    fn stop(&self) -> Receiver<()> {
        let (ended, hears) = smol::channel::bounded(1);
        let mut writes = self.lock();
        writes.stopped = true;
        if let Some((_, copy, ..)) = writes.next.take() {
            self.end(&mut writes, &copy, false);
        }
        if let Some(stop) = writes.stop {
            stop.end();
        }
        if writes.busy {
            writes.ended.push(ended);
        }
        hears
    }

    /// How many copies have been asked for, and the last of them while its write has yet to end.
    fn copies(&self) -> (u64, Option<Arc<Copied>>) {
        let writes = self.lock();
        (self.generation(), writes.last.clone())
    }

    /// Waits until the write of `copy` has ended, `deadline` passes, or the read that waits for it
    /// is no longer `wanted`, which [`Self::wake`] tells, though the copies after it go on:
    /// whether the clipboard took its text by then.
    fn settle(&self, copy: &Copied, deadline: Instant, wanted: impl Fn() -> bool) -> bool {
        let mut writes = self.lock();
        loop {
            if let Some(&took) = copy.took.get() {
                return took;
            }
            let left = deadline.checked_duration_since(Instant::now());
            let Some(left) = left.filter(|_| wanted()) else {
                return false;
            };
            writes = self
                .idle
                .wait_timeout(writes, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// A read that waits for the write on its way may no longer be wanted: it looks again.
    fn wake(&self) {
        drop(self.lock());
        self.idle.notify_all();
    }
}

/// The write on its way's wait, open to [`Writer::stop`] through the stop that it holds: see
/// [`Writer::open`].
#[cfg(unix)]
struct Writing<'a>(&'a Writer, Stop);

#[cfg(unix)]
impl Drop for Writing<'_> {
    fn drop(&mut self) {
        let mut writes = self.0.lock();
        if writes.stop == Some(self.1) {
            writes.stop = None;
        }
    }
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
    /// A stand-in for a read that nothing stops, which holds until its test lets it go, and brings
    /// `stalled`.
    #[cfg(all(test, unix))]
    Stall(&'static tests::Gate),
    /// A stand-in for a read on X11, which takes up who owns the test's clipboard as a paste is
    /// asked for, looks who owns it before any worker serves it, and checks that the owner is
    /// still the one it found before it asks that owner for its text, as one on X11 does.
    #[cfg(all(test, unix))]
    Owned(&'static tests::Clipboard),
}

impl Source {
    /// The clipboard's text for the read `id`, made ready to paste. None if it has none, or the
    /// read stops or `deadline` passes first.
    fn text(self, reader: &Reader, id: u64, deadline: Instant, canvas: bool) -> Option<Pasted> {
        #[cfg(any(unix, windows))]
        let prepare = |text: String| {
            if canvas {
                (text.len() <= CANVAS_BYTES).then(|| Pasted::for_canvas(text))
            } else {
                Some(Pasted::new(text))
            }
        };
        match self {
            #[cfg(target_os = "linux")]
            Self::X11 => x11::text(reader, id, deadline, canvas),
            #[cfg(unix)]
            Self::Helper(command) => helper::text(reader, id, command, deadline, canvas).and_then(prepare),
            #[cfg(windows)]
            Self::Windows => win32::text(reader, id, deadline, canvas).and_then(prepare),
            #[cfg(all(test, unix))]
            Self::Stall(gate) => {
                gate.hold("");
                Some(Pasted::new("stalled".into()))
            }
            #[cfg(all(test, unix))]
            Self::Owned(clipboard) => clipboard.read(reader, id),
        }
    }

    /// Whether its read looks who owns the clipboard before it asks for the text
    /// ([`Reader::looks`]): a helper, or Windows' own calls, ask with no such look, and may have
    /// read the clipboard before any paste asked for once they began.
    fn sees_owner(self) -> bool {
        match self {
            #[cfg(target_os = "linux")]
            Self::X11 => true,
            #[cfg(all(test, unix))]
            Self::Owned(_) => true,
            _ => false,
        }
    }

    /// Who owns the clipboard as the viewer's watch on it last told, at once, without asking the
    /// X server anything, as a paste is asked for: what the read's look must find. Unknown where
    /// the watch has told nothing, as before it is set up, once its connection is lost, or where
    /// the X server has no XFixes, and for a read that does not look who owns the clipboard.
    fn told(self) -> Seen {
        match self {
            #[cfg(target_os = "linux")]
            Self::X11 => x11::told().map_or(Seen::Unknown, Seen::Owner),
            #[cfg(all(test, unix))]
            Self::Owned(clipboard) => clipboard.told().map_or(Seen::Unknown, Seen::Owner),
            _ => Seen::Unknown,
        }
    }

    /// Who owns the clipboard now, as a read that sees its owner looks ([`Self::sees_owner`]), by
    /// `deadline`. None if that cannot be told in time.
    #[cfg(any(target_os = "linux", all(test, unix)))]
    fn look(self, deadline: Instant) -> Option<Owner> {
        match self {
            #[cfg(target_os = "linux")]
            Self::X11 => x11::look(deadline),
            #[cfg(all(test, unix))]
            Self::Owned(clipboard) => {
                let _ = deadline;
                Some(clipboard.look())
            }
            _ => None,
        }
    }
}

/// How [`Read::stop`] and [`Writer::stop`] end a read's or a write's wait at once.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// The descriptor of its bell, which its waits on its X11 connection, and on setting it up,
    /// watch: once rung, every one of them ends, failing ([`x11::stop`]).
    #[cfg(target_os = "linux")]
    Bell(std::os::fd::RawFd),
    /// Its helper's process group, which holds what the helper started too, ends.
    #[cfg(unix)]
    Group(i32),
    /// The viewer's end of the socket on which a helper that is starting tells its number, before
    /// the read or the write knows its group: the helper ends from that number, or never runs its
    /// program ([`helper::Start`]).
    #[cfg(unix)]
    Start(std::os::fd::RawFd),
}

impl Stop {
    /// Ends the wait at once.
    fn end(self) {
        match self {
            #[cfg(target_os = "linux")]
            Self::Bell(bell) => x11::stop(bell),
            #[cfg(unix)]
            Self::Group(group) => helper::end(group),
            #[cfg(unix)]
            Self::Start(socket) => helper::halt(socket),
        }
    }
}

/// Reads the clipboard for pastes, on at most [`READS`] threads of its own, its workers, each read
/// with a connection or helper of its own; and, on X11, looks who owns the clipboard for each
/// paste on one thread more, its watch, which asks no owner for anything ([`Reader::looks`]).
struct Reader {
    reads: Mutex<Reads>,
    /// How long a read waits for the clipboard's owner, and for a worker and a write on its way
    /// before it, from when its first paste was asked for.
    wait: Duration,
    /// The writer whose copy on its way as a paste is asked for the paste brings
    /// ([`Reader::bring`]), and whose count of copies says whether a read may share another.
    writer: &'static Writer,
    /// A test's stand-in for the system holding up a read's thread just before it starts a
    /// helper, and just after ([`Reader::pause`]).
    #[cfg(all(test, unix))]
    pauses: Option<&'static tests::Gate>,
}

/// The reads in flight, oldest first. Pastes asked for in a stretch of typing share a read, so
/// that pastes against an owner that has stopped hold one thread, and one connection or helper,
/// not one each; but only while the read's text is what the clipboard held when the paste was
/// asked for. A paste asked for while a copy is on its way brings that copy's text once its
/// write has ended, if the clipboard took it, and nothing if not, however the copies after it
/// fare: it neither looks who owns the clipboard nor asks it, and the pastes asked for while the
/// same copy is on its way share its read ([`Reader::bring`]). Any other paste on X11 is bound to
/// the owner that the viewer's watch had told of as it was asked for ([`Source::told`]), and
/// brings nothing, at once, where the watch had told nothing, as nothing then ties what the
/// clipboard holds to that moment. Its read looks who owns the clipboard on the watch's thread,
/// not on a worker, however long the reads that the workers serve wait, and brings nothing unless
/// the look finds that same owner, as one that took the clipboard since, or had before the watch
/// told it, does not: a paste whose look finds the owner that a read of its stretch, with no copy
/// since, found shares that read, and its own ends without asking; any other reads anew, so that
/// a paste after another program took the clipboard, or after the same window took it anew, reads
/// what is there now, while the read before it goes on for its own pastes. A paste asked for
/// while a read has yet to look, with the same owner told and no copy between them, shares it as
/// it is. A read that may share another counts among those that serve pastes only once its look
/// has found it may not. And a read asks the owner for the text only while the clipboard has the
/// owner that its look found: one that took the clipboard since hands it nothing
/// ([`Reader::still`]). A read through a helper, or with Windows' own calls, cannot tell who owns
/// the clipboard: a paste asked for once it began reads anew, and it brings nothing if a copy was
/// asked for after its pastes before it had read. A paste from a later stretch, which begins only
/// once the read's own has ended, stops the reads of other stretches: what the owner hands over
/// for them never lands. At most [`READS`] reads serve pastes at once: past that, the oldest
/// gives way, and its pastes bring nothing. A read waits here for a worker, which serves one read
/// after another, oldest first, and ends once none waits; at most [`READS`] workers live, however
/// long the reads they serve take to stop. Once the viewer is closing, no read starts, nor any
/// helper, and the close waits for those that the reads started to be reaped ([`Reads::stop`]).
struct Reads {
    list: Vec<Read>,
    /// The last read's ID.
    last: u64,
    /// How many workers live.
    workers: usize,
    /// The watch's thread runs ([`Reader::looks`]).
    #[cfg(any(target_os = "linux", all(test, unix)))]
    watching: bool,
    /// How many helpers the reads have started, or are about to start, that are yet to be reaped
    /// ([`Reader::admit`]).
    helpers: usize,
    /// The viewer is closing.
    stopped: bool,
    /// What hears, as each is dropped, that the last of the reads' helpers has been reaped, once
    /// the viewer is closing.
    ended: Vec<Sender<()>>,
}

struct Read {
    id: u64,
    /// The stretch of typing that its pastes come from.
    session: u64,
    /// Where it reads the clipboard's text.
    source: Source,
    canvas: bool,
    /// A worker serves it, or the watch looks who owns the clipboard for it, or brings the copy on
    /// its way for it; until then it waits for one.
    taken: bool,
    /// How many copies had been asked for when its first paste was.
    copied: u64,
    /// The copy on its way when its first paste was asked for, whose text it brings, if the
    /// clipboard takes it, without looking who owns the clipboard or asking it
    /// ([`Reader::bring`]).
    copy: Option<Arc<Copied>>,
    /// Who owned the clipboard as the watch had told it when its first paste was asked for, which
    /// its look must find ([`Reader::looked`]); unknown for a read that never looks.
    asked: Seen,
    /// What it found of the clipboard before it asked for its text, which says whether a paste
    /// asked for since may share it.
    seen: Seen,
    /// When its time runs out: [`Reader::wait`] from when its first paste was asked for, however
    /// long it waited for a worker or a write before it.
    deadline: Instant,
    /// The pastes that wait for it, each by its number: none, once their stretch of typing has
    /// ended.
    waiting: Vec<(u64, Sender<Option<Arc<Pasted>>>)>,
    /// How to stop it, while it waits on the clipboard's owner.
    stop: Option<Stop>,
}

impl Read {
    /// Its pastes no longer want it: its wait on the clipboard's owner ends at once.
    fn stop(&mut self) {
        self.waiting.clear();
        if let Some(stop) = self.stop {
            stop.end();
        }
    }

    /// Whether a paste still wants it. A paste that gave up waiting wants nothing more.
    fn wanted(&mut self) -> bool {
        self.waiting.retain(|(_, paste)| !paste.is_closed());
        !self.waiting.is_empty()
    }

    /// Whether it reads the clipboard's text, or will once a worker serves it: one that has yet
    /// to look who owns the clipboard may share another read instead.
    fn serves(&self) -> bool {
        self.seen != Seen::Yet
    }

    /// Whether a paste asked for now, after `copied` copies, the last of them on its way if
    /// `copy`, and once the watch told `asked`, shares it as it is. Both must have the same
    /// clipboard generation in case the pending copy fails.
    fn joins(&self, copied: u64, copy: bool, asked: Seen) -> bool {
        !self.waiting.is_empty()
            && self.copied == copied
            && self.copy.is_some() == copy
            && self.asked == asked
            && (copy || (!self.taken && matches!(self.seen, Seen::Yet | Seen::Unknown)))
    }
}

/// What a read found of the clipboard before it asked for its text, which says whether a paste
/// asked for since may share it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Seen {
    /// Nothing yet: it has yet to look who owns the clipboard, or to bring the copy on its way,
    /// and asks for the text only after that, so that a paste asked for meanwhile, with the same
    /// owner told, shares it as it is. It serves no paste of its own till it has looked, as it
    /// may share another.
    Yet,
    /// Who owned the clipboard as it looked, which it asks for the text only while it still does
    /// ([`Reader::still`]): a paste asked for since shares it only once its own look finds the
    /// same, by the count of the clipboard's changes of owner ([`Owner::Counted`]).
    #[cfg(any(target_os = "linux", all(test, unix)))]
    Owner(Owner),
    /// It cannot tell what it asks for the text from a clipboard that changed since: a read
    /// through a helper or with Windows' own calls, which may have asked before a paste asked for
    /// once it began, or one that looks who owns the clipboard, which has yet to hear; and, as a
    /// paste is asked for, the watch that has told nothing ([`Source::told`]).
    Unknown,
}

/// Who owned the clipboard as the watch told it ([`Source::told`], [`Source::look`]).
#[cfg(any(target_os = "linux", all(test, unix)))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Owner {
    /// How many times the clipboard had changed owners as the watch `watch` saw it, as the X
    /// server tells each time a client takes it, also a window that takes it anew for a text of
    /// its own, or as its owner goes: the same count of the same watch is the same owner, with the
    /// same text, while counts of different watches tell nothing of each other. Where the server
    /// has no XFixes, which alone tells these changes, there is no watch, and no paste on X11
    /// reads: nothing then ties what the clipboard holds to when the paste was asked for.
    Counted { watch: u64, changes: u64 },
}

impl Reads {
    /// Lets go of the reads that wait for a worker but that no paste wants, or whose time ran out:
    /// their pastes, if any, hear nothing.
    fn prune(&mut self) {
        let now = Instant::now();
        self.list
            .retain_mut(|read| read.taken || (read.wanted() && now < read.deadline));
    }

    /// The viewer is closing: every read stops, and none starts after it, nor any helper. What
    /// this returns hears, as it closes, that the helpers that the reads started, also one whose
    /// read has yet to say how to end it, are reaped.
    fn stop(&mut self) -> Receiver<()> {
        let (ended, hears) = smol::channel::bounded(1);
        self.stopped = true;
        for read in &mut self.list {
            read.stop();
        }
        if self.helpers > 0 {
            self.ended.push(ended);
        }
        hears
    }

    /// Past [`READS`] reads that serve pastes, the read `id` aside, the oldest gives way, and its
    /// pastes bring nothing: whether one did. A read that may yet share another serves none of
    /// its own.
    fn give_way(&mut self, id: u64) -> bool {
        let mut serving = self
            .list
            .iter_mut()
            .filter(|read| read.id != id && read.serves() && !read.waiting.is_empty());
        let Some(oldest) = serving.next() else {
            return false;
        };
        if serving.count() + 1 < READS {
            return false;
        }
        oldest.stop();
        true
    }
}

impl Reader {
    const fn new(wait: Duration, writer: &'static Writer) -> Self {
        Self {
            reads: Mutex::new(Reads {
                list: Vec::new(),
                last: 0,
                workers: 0,
                #[cfg(any(target_os = "linux", all(test, unix)))]
                watching: false,
                helpers: 0,
                stopped: false,
                ended: Vec::new(),
            }),
            wait,
            writer,
            #[cfg(all(test, unix))]
            pauses: None,
        }
    }

    /// A reader whose read's thread holds on `gate` just before it starts a helper, and just
    /// after, as the system may hold it up there.
    #[cfg(all(test, unix))]
    const fn paused(wait: Duration, writer: &'static Writer, gate: &'static tests::Gate) -> Self {
        let mut reader = Self::new(wait, writer);
        reader.pauses = Some(gate);
        reader
    }

    fn lock(&self) -> MutexGuard<'_, Reads> {
        self.reads.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The clipboard's text for the paste `paste` in the stretch of typing `session`, from a read
    /// in flight that it may share, or a new one from `source`, and when the read's time runs out,
    /// after which the paste need wait for it no longer. Asked for while a copy is on its way, the
    /// paste brings that copy's text, if the clipboard takes it ([`Self::bring`]); otherwise, from
    /// a source that sees who owns the clipboard, what the owner that the watch tells of now
    /// holds, which its look must find ([`Self::looked`]), and nothing, at once, where the watch
    /// has told nothing ([`Source::told`]). Once the viewer is closing, it hears at once that
    /// there is none.
    #[cfg(all(test, unix))]
    fn read(
        &'static self,
        session: u64,
        paste: u64,
        source: Source,
    ) -> (Receiver<Option<Arc<Pasted>>>, Instant) {
        self.read_for(session, paste, source, false)
    }

    fn read_for(
        &'static self,
        session: u64,
        paste: u64,
        source: Source,
        canvas: bool,
    ) -> (Receiver<Option<Arc<Pasted>>>, Instant) {
        let (waits, text) = smol::channel::bounded(1);
        let (copied, copy) = self.writer.copies();
        let (looks, pending) = (source.sees_owner(), copy.is_some());
        let asked = if looks { source.told() } else { Seen::Unknown };
        let mut reads = self.lock();
        if reads.stopped {
            return (text, Instant::now());
        }
        let mut stopped = false;
        for read in &mut reads.list {
            // One whose pastes gave up waiting, or whose stretch of typing ended, serves no one.
            if !read.wanted() || read.session != session {
                read.stop();
                stopped = true;
            }
        }
        reads.prune();
        let deadline = if looks && !pending && asked == Seen::Unknown {
            // Nothing ties what the clipboard holds to the moment the paste was asked for.
            drop(waits);
            Instant::now()
        } else if let Some(read) = reads
            .list
            .iter_mut()
            .rev()
            .find(|read| read.canvas == canvas && read.joins(copied, pending, asked))
        {
            read.waiting.push((paste, waits));
            read.deadline
        } else {
            reads.last += 1;
            let id = reads.last;
            let deadline = Instant::now() + self.wait;
            reads.list.push(Read {
                id,
                session,
                source,
                taken: false,
                copied,
                canvas,
                copy,
                asked,
                seen: if looks { Seen::Yet } else { Seen::Unknown },
                deadline,
                waiting: vec![(paste, waits)],
                stop: None,
            });
            if looks {
                // It brings the copy on its way, or looks who owns the clipboard, first, on the
                // watch's thread, which waits on no owner; only once it may share no other read
                // does it count among those that serve pastes, and wait for a worker.
                #[cfg(any(target_os = "linux", all(test, unix)))]
                self.watch(&mut reads);
            } else {
                stopped |= reads.give_way(id);
                self.hire(&mut reads);
            }
            deadline
        };
        drop(reads);
        if stopped {
            self.writer.wake();
        }
        (text, deadline)
    }

    /// The stretch of typing `session` has ended: the reads for its pastes stop, even while they
    /// wait for a write, and their workers come free.
    fn abandon(&self, session: u64) {
        for read in &mut self.lock().list {
            if read.session == session {
                read.stop();
            }
        }
        self.writer.wake();
    }

    /// The paste `paste` no longer wants its text: it hears nothing, and the read that it waits
    /// for stops, even while it waits for a write, unless another paste waits for it too.
    fn forget(&self, paste: u64) {
        let mut stopped = false;
        for read in &mut self.lock().list {
            let Some(at) = read.waiting.iter().position(|(id, _)| *id == paste) else {
                continue;
            };
            read.waiting.remove(at);
            if read.waiting.is_empty() {
                read.stop();
                stopped = true;
            }
        }
        if stopped {
            self.writer.wake();
        }
    }

    /// The viewer is closing: every read stops, even while it waits for a write, as no paste can
    /// land any more, and none starts after it, nor any helper. What this returns hears, as it
    /// closes, that the helpers that the reads started are reaped ([`Reads::stop`]).
    fn stop(&self) -> Receiver<()> {
        let ended = self.lock().stop();
        self.writer.wake();
        ended
    }

    /// A worker for a read that waits for one, unless [`READS`] live already: then the read
    /// waits for one to come free; and without a worker at all, its pastes hear nothing by its
    /// time.
    fn hire(&'static self, reads: &mut Reads) {
        if reads.workers < READS
            && thread::Builder::new()
                .name("easl-paste".into())
                .spawn(move || self.work())
                .is_ok()
        {
            reads.workers += 1;
        }
    }

    /// A worker: serves the reads that wait for one, oldest first, one after another, and ends
    /// once none waits. A read that has yet to look who owns the clipboard waits for the watch
    /// instead.
    fn work(&self) {
        loop {
            let mut reads = self.lock();
            reads.prune();
            let Some(read) = reads
                .list
                .iter_mut()
                .find(|read| !read.taken && read.serves())
            else {
                reads.workers -= 1;
                return;
            };
            read.taken = true;
            let (id, source, deadline, copied) = (read.id, read.source, read.deadline, read.copied);
            let (copy, canvas) = (read.copy.clone(), read.canvas);
            drop(reads);
            self.serve(id, source, deadline, copied, copy, canvas);
        }
    }

    /// The read `id`, which a worker took: it brings the copy that was on its way as its first
    /// paste was asked for, if any ([`Self::bring`]); otherwise it reads the clipboard from
    /// `source` by the read's `deadline`, and hands the text to the pastes that wait for it,
    /// unless it came only past the deadline, when they gave up on it, or the read cannot tell
    /// who owns the clipboard, and a copy was asked for after its `copied` meanwhile, whose text
    /// may be what it read.
    fn serve(
        &self,
        id: u64,
        source: Source,
        deadline: Instant,
        copied: u64,
        copy: Option<Arc<Copied>>,
        canvas: bool,
    ) {
        if let Some(copy) = copy
            && self.bring(id, &copy, copied, deadline)
        {
            return;
        }
        let pasted = source
            .text(self, id, deadline, canvas)
            .filter(|_| Instant::now() < deadline)
            .filter(|_| source.sees_owner() || self.writer.generation() == copied)
            .map(Arc::new);
        self.hand(id, pasted);
    }

    /// Resolve the paste from its preceding copy, not any later write. If that copy failed and
    /// nothing superseded it, return false so the paste can still read the owner it captured.
    fn bring(&self, id: u64, copy: &Copied, copied: u64, deadline: Instant) -> bool {
        let wanted = || self.with(id, Read::wanted).unwrap_or(false);
        let took = self.writer.settle(copy, deadline, wanted);
        let live = Instant::now() < deadline && wanted();
        if !took && live && self.writer.generation() == copied {
            return false;
        }
        let pasted = (took && live)
            .then(|| self.with(id, |read| read.canvas))
            .flatten()
            .and_then(|canvas| {
                if canvas {
                    (copy.text.len() <= CANVAS_BYTES).then(|| Arc::new(Pasted::for_canvas(copy.text.clone())))
                } else {
                    Some(Arc::new(Pasted::new(copy.text.clone())))
                }
            });
        self.hand(id, pasted);
        true
    }

    /// Hands `pasted` to the pastes that wait for the read `id`, which ends.
    fn hand(&self, id: u64, pasted: Option<Arc<Pasted>>) {
        let mut reads = self.lock();
        let Some(index) = reads.list.iter().position(|read| read.id == id) else {
            return;
        };
        let read = reads.list.remove(index);
        drop(reads);
        for (_, paste) in read.waiting {
            // Each holds one text, and this is its only one.
            let _ = paste.try_send(pasted.clone());
        }
    }

    /// What `act` makes of the read `id`, if it is in flight.
    fn with<T>(&self, id: u64, act: impl FnOnce(&mut Read) -> T) -> Option<T> {
        self.lock()
            .list
            .iter_mut()
            .find(|read| read.id == id)
            .map(act)
    }

    /// The watch's thread, unless it runs already, which looks who owns the clipboard, or brings
    /// the copy on its way, for each read that has yet to ([`Self::looks`]). Without it, those
    /// reads' pastes hear nothing by their time.
    #[cfg(any(target_os = "linux", all(test, unix)))]
    fn watch(&'static self, reads: &mut Reads) {
        if !reads.watching {
            reads.watching = thread::Builder::new()
                .name("easl-paste-look".into())
                .spawn(move || self.looks())
                .is_ok();
        }
    }

    /// The watch: for each read that has yet to look who owns the clipboard, oldest first, brings
    /// the copy that was on its way as its first paste was asked for, if any ([`Self::bring`]),
    /// or looks, by the read's time, and hands what it found to [`Self::looked`]; and ends once
    /// none has yet to look. It asks no owner for anything, so that reads that wait on owners
    /// that have stopped, which may hold every worker, hold up no look.
    #[cfg(any(target_os = "linux", all(test, unix)))]
    fn looks(&'static self) {
        loop {
            let mut reads = self.lock();
            reads.prune();
            let Some(read) = reads.list.iter().find(|read| read.seen == Seen::Yet) else {
                reads.watching = false;
                return;
            };
            let (id, source, deadline) = (read.id, read.source, read.deadline);
            let copied = read.copied;
            let copy = read.copy.clone();
            drop(reads);
            if let Some(copy) = copy
                && self.bring(id, &copy, copied, deadline)
            {
                continue;
            }
            // A paste asked for from now on may come after the look: it shares this read only
            // once its own look finds the same owner.
            let looking = self.with(id, |read| {
                let wanted = read.wanted();
                if wanted {
                    (read.seen, read.taken) = (Seen::Unknown, true);
                }
                wanted
            });
            if looking == Some(true) {
                let found = source.look(deadline).filter(|_| Instant::now() < deadline);
                self.looked(id, found);
            }
        }
    }

    /// The watch looked who owns the clipboard for the read `id`, and found `found`; none if it
    /// could not tell in time. Unless that is the owner that the watch had told of as the read's
    /// first paste was asked for, its pastes hear nothing: another took the clipboard since, or
    /// had before the watch told of it. If a read of its stretch of typing, with as many copies
    /// before it, found the same owner, by the same watch ([`Owner::Counted`]), and pastes still
    /// wait for it, that read brings what this one would: this one's pastes wait for it instead,
    /// and this one ends without asking. Otherwise it counts among the reads that serve pastes,
    /// past [`READS`] of which the oldest gives way, and waits for a worker, which asks the owner
    /// for the text only while the clipboard still has the owner that it found
    /// ([`Self::still`]); a paste asked for since may share it in turn.
    #[cfg(any(target_os = "linux", all(test, unix)))]
    fn looked(&'static self, id: u64, found: Option<Owner>) {
        let mut reads = self.lock();
        let Some(at) = reads.list.iter().position(|read| read.id == id) else {
            return;
        };
        let (wanted, asked) = (reads.list[at].wanted(), reads.list[at].asked);
        let Some(found) = found.filter(|found| wanted && asked == Seen::Owner(*found)) else {
            // Its pastes, if any, hear nothing.
            reads.list.remove(at);
            return;
        };
        let (session, copied, canvas) = (reads.list[at].session, reads.list[at].copied, reads.list[at].canvas);
        if let Some(shared) = reads.list.iter_mut().rposition(|read| {
            read.id != id
                && read.session == session
                && read.canvas == canvas
                && read.copied == copied
                && read.seen == Seen::Owner(found)
                && read.wanted()
        }) {
            let waiting = std::mem::take(&mut reads.list[at].waiting);
            reads.list[shared].waiting.extend(waiting);
            reads.list.remove(at);
            return;
        }
        let read = &mut reads.list[at];
        (read.seen, read.taken) = (Seen::Owner(found), false);
        let stopped = reads.give_way(id);
        self.hire(&mut reads);
        drop(reads);
        if stopped {
            self.writer.wake();
        }
    }

    /// Whether the clipboard still has the owner that the read `id` found as it looked, now that
    /// the watch finds `now`: only then does the read ask the owner for the text, as a client that
    /// took the clipboard since, after the read's pastes were asked for, holds nothing of theirs.
    #[cfg(any(target_os = "linux", all(test, unix)))]
    fn still(&self, id: u64, now: Owner) -> bool {
        self.with(id, |read| read.seen == Seen::Owner(now))
            .unwrap_or(false)
    }

    /// The wait of the read `id` on the clipboard's owner, open to [`Read::stop`] through `stop`
    /// until it is dropped, before what `stop` ends is let go, unless another took its place
    /// meanwhile. None if no paste wants the read: then nothing is open to a stop.
    fn open(&self, id: u64, stop: Option<Stop>) -> Option<Open<'_>> {
        self.with(id, |read| {
            let wanted = read.wanted();
            read.stop = stop.filter(|_| wanted);
            wanted
        })?
        .then(|| Open(self, id, stop))
    }

    /// Counts the helper that the read `id` is about to start, until what this returns is dropped,
    /// once the helper is reaped: the viewer's close waits for it meanwhile, though the read has
    /// yet to say how to end it ([`Self::open`]). None if no paste wants the read, as once the
    /// viewer is closing: then it starts none.
    #[cfg(unix)]
    fn admit(&self, id: u64) -> Option<Helping<'_>> {
        let mut reads = self.lock();
        let wanted = reads
            .list
            .iter_mut()
            .find(|read| read.id == id)
            .is_some_and(Read::wanted);
        if !wanted {
            return None;
        }
        reads.helpers += 1;
        Some(Helping(self))
    }

    /// Holds the read's thread on the test's gate, if it has one, at `at`, as the system may.
    #[cfg(all(test, unix))]
    fn pause(&self, at: &str) {
        if let Some(gate) = self.pauses {
            gate.hold(at);
        }
    }
}

/// A read's wait on the clipboard's owner, and the stop that it is open to: see [`Reader::open`].
struct Open<'a>(&'a Reader, u64, Option<Stop>);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        let stop = self.2;
        self.0.with(self.1, |read| {
            if read.stop == stop {
                read.stop = None;
            }
        });
    }
}

/// A read's helper, from just before it starts until it is reaped: see [`Reader::admit`].
#[cfg(unix)]
struct Helping<'a>(&'a Reader);

#[cfg(unix)]
impl Drop for Helping<'_> {
    fn drop(&mut self) {
        let mut reads = self.0.lock();
        reads.helpers -= 1;
        if reads.helpers == 0 {
            reads.ended.clear();
        }
    }
}

#[cfg(target_os = "linux")]
mod x11 {
    use super::{CANVAS_BYTES, Clip, Owner, Pasted, READS, Reader, Stop, WAIT, WRITE, Writer, helper::O_NONBLOCK};
    use crate::answering::NOTE_BYTES;
    use crate::text_input::{LINE_BYTES, line_head};
    use rustix::{
        event::{EventfdFlags, PollFd, PollFlags, Timespec, eventfd, poll},
        io::Errno,
        net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType},
    };
    use smol::channel::Receiver;
    use std::{
        cell::Cell,
        collections::VecDeque,
        env,
        fs::OpenOptions,
        io::{self, IoSlice, Read as _},
        net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs as _},
        os::{
            fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd},
            unix::{fs::OpenOptionsExt as _, net::UnixStream},
        },
        path::{Path, PathBuf},
        sync::{
            Arc, Mutex, MutexGuard, OnceLock, PoisonError,
            atomic::{AtomicBool, AtomicU64, Ordering},
            mpsc,
        },
        thread,
        time::{Duration, Instant},
    };
    use x11rb::{
        COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE,
        connection::{Connection, RequestConnection as _},
        cookie::VoidCookie,
        errors::{ConnectionError, ReplyError},
        protocol::{
            Event,
            xfixes::{self, ConnectionExt as _},
            xproto::{
                Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, Property,
                SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent, Timestamp,
                Window, WindowClass,
            },
        },
        reexports::x11rb_protocol::{
            parse_display::{ConnectAddress, ParsedDisplay, parse_display},
            xauth::Family,
        },
        rust_connection::{DefaultStream, PollMode, RustConnection, Stream},
        utils::RawFdContainer,
        wrapper::ConnectionExt as _,
    };

    /// How long a connection waits between asks of an X server whose queue of connections to take
    /// is full: it says nothing once it has room.
    const RETRY: Duration = Duration::from_millis(20);

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What ends the waits of a read or a write at once, each of which watches it: once rung
    /// ([`stop`]), it stays rung. The connection whose waits watch it shares it, so that it is open
    /// while anything may ring it.
    pub(super) type Bell = Arc<OwnedFd>;

    /// A bell that has not rung.
    pub(super) fn bell() -> Option<Bell> {
        let flags = EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK;
        eventfd(0, flags).ok().map(Arc::new)
    }

    /// Rings the bell whose descriptor is `bell`: each wait that watches it ends at once, failing,
    /// and each after it.
    pub(super) fn stop(bell: RawFd) {
        // SAFETY: the bell is open while anything may ring it: the reader and the writer take
        // `bell` back, under the lock that the caller holds, before they let go of it.
        let _ = rustix::io::write(unsafe { BorrowedFd::borrow_raw(bell) }, &1u64.to_ne_bytes());
    }

    /// The clipboard's UTF-8 text for the read `id`, from the owner that the read found as it
    /// looked ([`look`]), which it asks only while that owner still has the clipboard. None if it
    /// is empty, its owner refuses text, another took the clipboard since the read looked, the
    /// owner does not hand it all over by `deadline`, or the read stops. Text longer than a note
    /// holds brings only how long it was, at least, and the start that a field of one line takes
    /// of it.
    pub(super) fn text(reader: &Reader, id: u64, deadline: Instant, canvas: bool) -> Option<Pasted> {
        let bell = bell()?;
        // Open to a stop before anything waits, and dropped before the bell can close.
        let _open = reader.open(id, Some(Stop::Bell(bell.as_raw_fd())))?;
        let (mut bytes, mut breaks, mut cut) = (Vec::new(), 0, None);
        let still = || look(deadline).is_some_and(|now| reader.still(id, now));
        let whole = read(
            b"CLIPBOARD",
            b"UTF8_STRING",
            deadline,
            Arc::clone(&bell),
            Some(&still),
            |page| {
                if canvas {
                    if bytes.len() + page.len() > CANVAS_BYTES {
                        return false;
                    }
                    bytes.extend(page);
                    return true;
                }
                match keep(&mut bytes, &mut breaks, page) {
                    Ok(()) => true,
                    Err(pasted) => {
                        cut = Some(pasted);
                        false
                    }
                }
            },
        );
        if cut.is_some() {
            return cut;
        }
        whole?;
        // Text whole only past the deadline is too late: it is not made ready to paste.
        deadline.checked_duration_since(Instant::now())?;
        let text = String::from_utf8(bytes).ok()?;
        Some(if canvas { Pasted::for_canvas(text) } else { Pasted::new(text) })
    }

    /// Puts `text` on the clipboard for `writer`, by `deadline`. The viewer's own hold on the
    /// clipboard, set up anew if it has none, takes the clipboard for the text on its own thread,
    /// unless the time runs out first, and hands the text over to whoever asks for it; then the
    /// clipboard must hand back the same text to another connection of the writer's own, which a
    /// client that took the clipboard meanwhile does not: whether it did, by `deadline`.
    pub(super) fn put(writer: &Writer, text: &str, deadline: Instant) -> bool {
        hold(writer, deadline).is_some_and(|hold| hold.take(text, deadline))
            && holds(writer, text, deadline)
    }

    /// Has the hold take the clipboard for a browser page or picture by `deadline`.
    pub(super) fn put_clip(writer: &Writer, clip: Clip, deadline: Instant) -> bool {
        hold(writer, deadline).is_some_and(|hold| hold.take_clip(clip, deadline))
    }

    /// Whether the clipboard holds `text`, as its owner hands it back by `deadline` to a
    /// connection of `writer`'s own, whose waits a stop of the writer ends at once.
    fn holds(writer: &Writer, text: &str, deadline: Instant) -> bool {
        let Some(bell) = bell() else {
            return false;
        };
        // Open to a stop before anything waits, and dropped before the bell can close.
        let Some(_writing) = writer.open(Stop::Bell(bell.as_raw_fd())) else {
            return false;
        };
        let mut rest = text.as_bytes();
        let read = read(b"CLIPBOARD", b"UTF8_STRING", deadline, Arc::clone(&bell), None, |page| {
            follows(&mut rest, &page)
        });
        read.is_some() && rest.is_empty()
    }

    /// Whether `page` is what `rest` starts with, which it then starts after.
    pub(super) fn follows(rest: &mut &[u8], page: &[u8]) -> bool {
        let Some(after) = rest.strip_prefix(page) else {
            return false;
        };
        *rest = after;
        true
    }

    /// The primary selection's text.
    pub(super) fn primary(deadline: Instant) -> Option<String> {
        let mut bytes = Vec::new();
        read(b"PRIMARY", b"UTF8_STRING", deadline, bell()?, None, |page| {
            let fits = bytes.len() + page.len() <= NOTE_BYTES;
            if fits {
                bytes.extend(page);
            }
            fits
        })?;
        String::from_utf8(bytes).ok()
    }

    /// The clipboard's image, in the first encoding of these that its owner has.
    pub(super) fn image(deadline: Instant) -> Option<Vec<u8>> {
        image_of(b"CLIPBOARD", deadline, None)
    }

    fn image_of(selection: &[u8], deadline: Instant, still: Option<&dyn Fn() -> bool>) -> Option<Vec<u8>> {
        [&b"image/png"[..], b"image/jpeg", b"image/webp", b"image/gif"].into_iter()
            .find_map(|target| bytes(selection, target, deadline, still))
    }

    fn bytes(selection: &[u8], target: &[u8], deadline: Instant, still: Option<&dyn Fn() -> bool>) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        read(selection, target, deadline, bell()?, still, |page| {
            let fits = bytes.len() + page.len() <= super::IMAGE_BYTES;
            if fits {
                bytes.extend(page);
            }
            fits
        })?;
        (!bytes.is_empty()).then_some(bytes)
    }

    pub(super) fn page_formats(deadline: Instant, primary: bool, owner: Option<Owner>) -> Clip {
        let stable = || look(deadline) == owner;
        let still = owner.as_ref().map(|_| &stable as &dyn Fn() -> bool);
        if primary {
            return Clip { png: image_of(b"PRIMARY", deadline, None), ..Clip::default() };
        }
        let html = bytes(b"CLIPBOARD", b"text/html", deadline, still).and_then(|bytes| String::from_utf8(bytes).ok());
        let png = image_of(b"CLIPBOARD", deadline, still);
        Clip { text: None, html, png }
    }

    /// Reads what `selection` holds as `target`, such as the clipboard its UTF-8 text, over a connection of its own, a page at a time into `take`,
    /// which says whether the read goes on, until its owner has handed all of it over, by
    /// `deadline`, which ends each of the read's waits, from looking up the X server's address on;
    /// as `bell` ends each at once once it rings. A paste's read asks the owner only while `still`
    /// says that the clipboard has the owner that the paste found ([`fetch`]). None if the
    /// clipboard has no text, or another owner, its owner refuses text or does not hand it all
    /// over in time, the read stops, or `take` ends it.
    fn read(
        selection: &[u8],
        target: &[u8],
        deadline: Instant,
        bell: Bell,
        still: Option<&dyn Fn() -> bool>,
        take: impl FnMut(Vec<u8>) -> bool,
    ) -> Option<()> {
        let display = parse_display(None).ok()?;
        let (socket, peer) = connect(display.connect_instruction(), deadline, &bell)?;
        let stream = Timed::new(socket, deadline, bell);
        let conn = setup(stream, &display, &peer, xauthority().as_deref())?;
        fetch(&conn, display.screen.into(), selection, target, still, take)
    }

    /// Why an address took no connection.
    #[derive(Debug)]
    pub(super) enum Missed {
        /// It refused one, or is nowhere: the next may take one.
        Refused,
        /// The time ran out, or the read or the write stopped: no address will take one.
        Over,
    }

    /// The socket of a connection to the X server at the first of `addresses` that takes one, as
    /// x11rb tries them, a Unix socket in the abstract namespace first, and where the server is,
    /// for its cookie. Each wait, to look up a host's name too, ends at `deadline`, and at once
    /// once `bell` rings. None if no address takes one by then.
    pub(super) fn connect<'a>(
        addresses: impl IntoIterator<Item = ConnectAddress<'a>>,
        deadline: Instant,
        bell: &OwnedFd,
    ) -> Option<(DefaultStream, (Family, Vec<u8>))> {
        let connected = any(addresses, |address| match address {
            ConnectAddress::Hostname(host, port) => {
                let attempt = |address| tcp(address, deadline, bell);
                let stream = if let Ok(address) = host.parse::<IpAddr>() {
                    attempt(SocketAddr::new(address, port))?
                } else {
                    let found = RESOLVER.lookup(host, |host| {
                        (host, 0)
                            .to_socket_addrs()
                            .map(Iterator::collect)
                            .unwrap_or_default()
                    })?;
                    any(
                        found
                            .addresses(deadline, bell)?
                            .iter()
                            .copied()
                            .map(|mut address| {
                                address.set_port(port);
                                address
                            }),
                        attempt,
                    )?
                };
                DefaultStream::from_tcp_stream(stream).map_err(|_| Missed::Refused)
            }
            ConnectAddress::Socket(path) => {
                let names = [
                    SocketAddrUnix::new_abstract_name(path.as_bytes()),
                    SocketAddrUnix::new(path.as_str()),
                ];
                let stream = any(names.into_iter().flatten(), |name| {
                    unix(&name, deadline, bell)
                })?;
                DefaultStream::from_unix_stream(stream).map_err(|_| Missed::Refused)
            }
            _ => Err(Missed::Refused),
        });
        connected.ok()
    }

    /// What the first of `each` that `attempt` takes brings, trying the next while one refuses.
    fn any<A, T>(
        each: impl IntoIterator<Item = A>,
        mut attempt: impl FnMut(A) -> Result<T, Missed>,
    ) -> Result<T, Missed> {
        for one in each {
            match attempt(one) {
                Err(Missed::Refused) => {}
                done => return done,
            }
        }
        Err(Missed::Refused)
    }

    static RESOLVER: Resolver = Resolver::new();

    /// The in-flight system lookups, shared by hostname across display ports. A reader can stop
    /// waiting without stopping the lookup or allowing another worker to start for the same host.
    struct Resolver(Mutex<Vec<Arc<Lookup>>>);

    struct Lookup {
        host: String,
        done: UnixStream,
        addresses: OnceLock<Vec<SocketAddr>>,
    }

    impl Resolver {
        const fn new() -> Self {
            Self(Mutex::new(Vec::new()))
        }

        fn lookup(
            &'static self,
            host: &str,
            find: impl FnOnce(&str) -> Vec<SocketAddr> + Send + 'static,
        ) -> Result<Arc<Lookup>, Missed> {
            let mut active = lock(&self.0);
            if let Some(found) = active.iter().find(|lookup| lookup.host == host) {
                return Ok(Arc::clone(found));
            }
            if active.len() == READS {
                return Err(Missed::Refused);
            }
            let (told, done) = UnixStream::pair().map_err(|_| Missed::Refused)?;
            let found = Arc::new(Lookup {
                host: host.to_owned(),
                done,
                addresses: OnceLock::new(),
            });
            let finding = Arc::clone(&found);
            thread::Builder::new()
                .name("easl-x11-host".into())
                .spawn(move || {
                    let _ = finding.addresses.set(find(&finding.host));
                    lock(&self.0).retain(|lookup| !Arc::ptr_eq(lookup, &finding));
                    // EOF wakes every reader of this lookup.
                    drop(told);
                })
                .map_err(|_| Missed::Refused)?;
            active.push(Arc::clone(&found));
            Ok(found)
        }
    }

    impl Lookup {
        fn addresses(&self, deadline: Instant, bell: &OwnedFd) -> Result<&[SocketAddr], Missed> {
            if !wait(Some((self.done.as_fd(), PollFlags::IN)), bell, deadline)? {
                return Err(Missed::Over);
            }
            self.addresses
                .get()
                .map(Vec::as_slice)
                .ok_or(Missed::Refused)
        }
    }

    #[cfg(test)]
    #[test]
    fn x11_cancelled_waiters_share_and_bound_unfinished_host_lookups() {
        static RESOLVER: Resolver = Resolver::new();
        let mut releases = Vec::new();
        for slot in 0..READS {
            let (began, started) = mpsc::channel();
            let (release, released) = mpsc::channel();
            let lookup = RESOLVER
                .lookup(&format!("display-{slot}"), move |_| {
                    began.send(()).unwrap();
                    released.recv().unwrap_or_default()
                })
                .unwrap();
            started.recv_timeout(Duration::from_secs(2)).unwrap();
            let cancel = bell().unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            thread::scope(|scope| {
                let waiting = scope.spawn(|| lookup.addresses(deadline, &cancel));
                stop(cancel.as_raw_fd());
                assert!(matches!(waiting.join().unwrap(), Err(Missed::Over)));
                assert!(Instant::now() < deadline);
            });
            releases.push(release);
        }

        let shared = RESOLVER.lookup("display-0", |_| Vec::new()).unwrap();
        assert!(matches!(
            RESOLVER.lookup("another", |_| Vec::new()),
            Err(Missed::Refused)
        ));
        let address = "127.0.0.1:0".parse().unwrap();
        releases[0].send(vec![address]).unwrap();
        let reading = bell().unwrap();
        assert_eq!(
            shared
                .addresses(Instant::now() + Duration::from_secs(2), &reading)
                .unwrap(),
            &[address]
        );
        let fresh = RESOLVER.lookup("another", move |_| vec![address]).unwrap();
        assert_eq!(
            fresh
                .addresses(Instant::now() + Duration::from_secs(2), &reading)
                .unwrap(),
            &[address]
        );
    }

    /// A TCP socket connected to `address`, by `deadline`.
    fn tcp(address: SocketAddr, deadline: Instant, bell: &OwnedFd) -> Result<TcpStream, Missed> {
        let family = if address.is_ipv4() {
            AddressFamily::INET
        } else {
            AddressFamily::INET6
        };
        let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
        let socket = net::socket_with(family, SocketType::STREAM, flags, None)
            .map_err(|_| Missed::Refused)?;
        match net::connect(&socket, &address) {
            Ok(()) => {}
            Err(Errno::INPROGRESS | Errno::INTR) => {
                if !wait(Some((socket.as_fd(), PollFlags::OUT)), bell, deadline)? {
                    return Err(Missed::Over);
                }
                if !matches!(net::sockopt::socket_error(&socket), Ok(Ok(()))) {
                    return Err(Missed::Refused);
                }
            }
            Err(_) => return Err(Missed::Refused),
        }
        Ok(TcpStream::from(socket))
    }

    /// A Unix socket connected to `address`, by `deadline`. A server whose queue of connections to
    /// take is full is asked again each [`RETRY`] until it has room.
    fn unix(
        address: &SocketAddrUnix,
        deadline: Instant,
        bell: &OwnedFd,
    ) -> Result<UnixStream, Missed> {
        let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
        let socket = net::socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None)
            .map_err(|_| Missed::Refused)?;
        loop {
            match net::connect(&socket, address) {
                Ok(()) => return Ok(UnixStream::from(socket)),
                Err(Errno::INTR) => {}
                Err(Errno::AGAIN) => {
                    wait(None, bell, deadline.min(Instant::now() + RETRY))?;
                    if Instant::now() >= deadline {
                        return Err(Missed::Over);
                    }
                }
                Err(_) => return Err(Missed::Refused),
            }
        }
    }

    /// Waits until `watched`, if any, is ready for its events, or `until` passes: whether it is
    /// ready by then. Over at once once `bell` rings.
    fn wait(
        watched: Option<(BorrowedFd<'_>, PollFlags)>,
        bell: &OwnedFd,
        until: Instant,
    ) -> Result<bool, Missed> {
        let (fd, events) = watched.unwrap_or((bell.as_fd(), PollFlags::empty()));
        loop {
            let Some(left) = until.checked_duration_since(Instant::now()) else {
                return Ok(false);
            };
            let left = Timespec::try_from(left).map_err(|_| Missed::Over)?;
            let mut ready = [
                PollFd::new(bell, PollFlags::IN),
                PollFd::from_borrowed_fd(fd, events),
            ];
            match poll(&mut ready, Some(&left)) {
                Ok(0) | Err(Errno::INTR) => {}
                Ok(_) if !ready[0].revents().is_empty() => return Err(Missed::Over),
                Ok(_) if !ready[1].revents().is_empty() => return Ok(true),
                Ok(_) => {}
                Err(_) => return Err(Missed::Over),
            }
        }
    }

    /// Where the Xauthority file is, as x11rb finds it: at `XAUTHORITY`, else at home.
    fn xauthority() -> Option<PathBuf> {
        env::var_os("XAUTHORITY")
            .map(PathBuf::from)
            .or_else(|| Some(Path::new(&env::var_os("HOME")?).join(".Xauthority")))
    }

    /// The connection over `stream` to the X server of `display`, which is at `peer`, with the
    /// cookie for it from the Xauthority file at `authority` ([`AUTHORITY`]): without one, as with
    /// x11rb, if the file cannot be read or holds none for it. None if the server refuses the
    /// connection, or the read stops or its deadline passes first, the file's search included.
    pub(super) fn setup(
        stream: Timed,
        display: &ParsedDisplay,
        (family, address): &(Family, Vec<u8>),
        authority: Option<&Path>,
    ) -> Option<RustConnection<Timed>> {
        let found = match authority {
            Some(path) => {
                let seek = (path.to_owned(), *family, address.clone(), display.display);
                AUTHORITY.cookie(seek, stream.deadline.get()?, &stream.bell, search)?
            }
            None => None,
        };
        let (name, data) = found.unwrap_or_default();
        RustConnection::connect_to_stream_with_auth_info(stream, display.screen.into(), name, data)
            .ok()
    }

    /// A cookie's name and data.
    type Cookie = (Vec<u8>, Vec<u8>);
    /// An Xauthority file, and the family, address, and display number of the X server whose
    /// cookie is sought in it.
    type Seek = (PathBuf, Family, Vec<u8>, u16);

    /// The search of an Xauthority file under way, one at a time, on a thread of its own: nothing
    /// bounds a regular file's open or read, `O_NONBLOCK` or not, while its file system stalls, as
    /// a network home's may. A connection that seeks the same cookie in the same file shares the
    /// search under way, and one that seeks another waits for it to end first. Each stops waiting
    /// at its deadline, and at once when its read or write stops, and leaves the search to end on
    /// its own: a stalled search holds up no connection past its time, nor the writer's thread.
    /// A search of a file that can wake it, as a FIFO whose writer writes nothing does, ends once
    /// no connection waits for it, whether it waits on the file then or is about to, and no
    /// connection joins it meanwhile: the next opens the file anew, so that a file that took the
    /// FIFO's place meanwhile, as one renamed over it does, is read then. So does one that no
    /// connection waited for at some time before it knew that its file can wake it, though a
    /// connection joined it since: that connection opens the file anew.
    static AUTHORITY: Authority = Authority::new();

    struct Authority(Mutex<Option<UnderWay>>);

    /// The search under way, and who waits for it.
    struct UnderWay {
        search: Arc<Search>,
        /// How many connections wait for its cookie.
        waiting: usize,
        /// It reads a file that can wake it ([`Authority::wait`]).
        wakeable: bool,
        /// No connection waited for it at some time before it knew whether its file can wake it:
        /// it gives up on such a file once it knows.
        left: bool,
    }

    struct Search {
        seek: Seek,
        /// Hangs up once the search has ended.
        done: UnixStream,
        found: OnceLock<Option<Cookie>>,
        /// Rung once no connection waits for the search while it reads a file that can wake it.
        wake: Bell,
        /// It gave up on a file that can wake it: it ends without a cookie, and no connection
        /// joins it. Set under [`Authority`]'s lock, which each read takes first.
        given_up: AtomicBool,
    }

    /// How a search reads a file that can wake it, as a FIFO can ([`Authority::wait`]): told None
    /// once it has opened such a file, and the file once a read of it would wait, when it waits
    /// for the file to have something to read. Whether it goes on with the file: false once it is
    /// to give up on it.
    type Wait<'a> = dyn Fn(Option<BorrowedFd<'_>>) -> bool + 'a;

    impl Authority {
        const fn new() -> Self {
            Self(Mutex::new(None))
        }

        /// The cookie that `find` picks for `seek` on the search's own thread, by `deadline`, or
        /// until `bell` rings: the search under way, if it is for `seek`, else a search of its own
        /// once that one has ended. A search that gives up on a file that can wake it, as one does
        /// that no connection waited for before it knew that it could, ends without a cookie: the
        /// connection that joined it meanwhile searches anew. Some(None) if there is no such
        /// cookie. None if no search for it ends in time, or none can start.
        fn cookie(
            &'static self,
            seek: Seek,
            deadline: Instant,
            bell: &OwnedFd,
            find: impl FnOnce(&Seek, &Wait<'_>) -> Option<Cookie> + Send + 'static,
        ) -> Option<Option<Cookie>> {
            // Only a connection that joined a search, and so has its own `find` still, searches
            // anew: the one that started a search waited for it all along.
            let mut find = Some(find);
            loop {
                let search = loop {
                    let mut under_way = lock(&self.0);
                    match under_way.as_mut() {
                        Some(under) if under.search.seek == seek && !under.search.given_up() => {
                            under.waiting += 1;
                            break Arc::clone(&under.search);
                        }
                        Some(other) => {
                            let other = Arc::clone(&other.search);
                            drop(under_way);
                            other.ended(deadline, bell)?;
                        }
                        None => {
                            let find = find.take()?;
                            let (told, done) = UnixStream::pair().ok()?;
                            let search = Arc::new(Search {
                                seek: seek.clone(),
                                done,
                                found: OnceLock::new(),
                                wake: self::bell()?,
                                given_up: AtomicBool::new(false),
                            });
                            let searching = Arc::clone(&search);
                            thread::Builder::new()
                                .name("easl-x11-auth".into())
                                .spawn(move || {
                                    let wait =
                                        |file: Option<BorrowedFd<'_>>| self.wait(&searching, file);
                                    let _ = searching.found.set(find(&searching.seek, &wait));
                                    lock(&self.0)
                                        .take_if(|under| Arc::ptr_eq(&under.search, &searching));
                                    // EOF wakes each connection that waits for it.
                                    drop(told);
                                })
                                .ok()?;
                            *under_way = Some(UnderWay {
                                search: Arc::clone(&search),
                                waiting: 1,
                                wakeable: false,
                                left: false,
                            });
                            break search;
                        }
                    }
                };
                let ended = search.ended(deadline, bell);
                self.leave(&search);
                ended?;
                if !search.given_up() {
                    return search.found.get().cloned();
                }
            }
        }

        /// A connection no longer waits for `search`: once none does while it reads a file that
        /// can wake it, it wakes, if it waits on the file, and ends; before it knows whether its
        /// file can, it gives up on one that can once it knows.
        fn leave(&self, search: &Arc<Search>) {
            let mut under_way = lock(&self.0);
            let Some(under) = under_way
                .as_mut()
                .filter(|under| Arc::ptr_eq(&under.search, search))
            else {
                return;
            };
            under.waiting -= 1;
            if under.waiting == 0 {
                if under.wakeable {
                    search.give_up();
                    stop(search.wake.as_raw_fd());
                } else {
                    under.left = true;
                }
            }
        }

        /// `search`, on its own thread, reads a file that can wake it, and waits for `file`, if
        /// one, to have something to read: whether it goes on with it. False once no connection
        /// waits for the search, as it opens the file, finds it empty, or waits on it, or none did
        /// at some time before it opened it: the search then ends, and the next search opens the
        /// file anew.
        fn wait(&self, search: &Arc<Search>, file: Option<BorrowedFd<'_>>) -> bool {
            {
                let mut under_way = lock(&self.0);
                let Some(under) = under_way
                    .as_mut()
                    .filter(|under| Arc::ptr_eq(&under.search, search))
                else {
                    return false;
                };
                if under.waiting == 0 || under.left {
                    search.give_up();
                }
                if search.given_up() {
                    return false;
                }
                under.wakeable = true;
            }
            let Some(file) = file else {
                return true;
            };
            let mut ready = [
                PollFd::from_borrowed_fd(file, PollFlags::IN),
                PollFd::new(&*search.wake, PollFlags::IN),
            ];
            let polled = loop {
                match poll(&mut ready, None) {
                    Err(Errno::INTR) => {}
                    polled => break polled.is_ok(),
                }
            };
            // A connection that left gave up on the search under the lock, before it rang.
            let _order = lock(&self.0);
            polled && !search.given_up()
        }
    }

    impl Search {
        fn give_up(&self) {
            self.given_up.store(true, Ordering::Relaxed);
        }

        fn given_up(&self) -> bool {
            self.given_up.load(Ordering::Relaxed)
        }

        /// Waits for the search to end, by `deadline`, or until `bell` rings: None if it has not.
        fn ended(&self, deadline: Instant, bell: &OwnedFd) -> Option<()> {
            wait(Some((self.done.as_fd(), PollFlags::IN)), bell, deadline)
                .ok()?
                .then_some(())
        }
    }

    /// A search of the Xauthority file that stalls, as an open or a read on a network home whose
    /// file system hangs does, which `O_NONBLOCK` does not end, holds up no connection past its
    /// deadline, and a stop ends a connection's wait at once. Meanwhile no connection starts a
    /// search of its own: one that seeks the same cookie shares the search, and one that seeks
    /// another waits for it, each until its own deadline. Once the search ends, a connection that
    /// waits for it gets its cookie, and the next search goes ahead.
    #[cfg(test)]
    #[test]
    fn x11_a_stalled_xauthority_search_holds_up_no_connection_past_its_deadline() {
        static AUTHORITY: Authority = Authority::new();
        type Heard = (Option<Option<Cookie>>, Duration);
        /// What a connection that seeks its cookie in the file `name` hears from `AUTHORITY`,
        /// waiting on a thread of its own for `wait` at most, or until `bell` rings, so that one
        /// that the search holds up fails the test rather than hangs it; and how long it waited.
        fn connect(
            name: &'static str,
            wait: Duration,
            bell: Bell,
            find: impl FnOnce(&Seek, &Wait<'_>) -> Option<Cookie> + Send + 'static,
        ) -> mpsc::Receiver<Heard> {
            let (heard, hears) = mpsc::channel();
            thread::spawn(move || {
                let asked = Instant::now();
                let seek = (PathBuf::from(name), Family::LOCAL, b"easl".to_vec(), 0);
                let cookie = AUTHORITY.cookie(seek, asked + wait, &bell, find);
                let _ = heard.send((cookie, asked.elapsed()));
            });
            hears
        }
        fn hear(hears: mpsc::Receiver<Heard>) -> Heard {
            let heard = hears.recv_timeout(Duration::from_secs(5));
            heard.expect("a connection waited for the search past its deadline")
        }
        /// A connection heard no cookie, `after` it asked, and not a second later.
        fn gave_up(hears: mpsc::Receiver<Heard>, after: Duration) {
            let (cookie, waited) = hear(hears);
            let late = waited.checked_sub(after).filter(|late| late.as_secs() < 1);
            assert!(cookie.is_none() && late.is_some(), "{waited:?}");
        }
        let ms = Duration::from_millis;
        let held = (b"MIT-MAGIC-COOKIE-1".to_vec(), b"held".to_vec());
        let (began, begun) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let first = connect("held", ms(300), bell().unwrap(), move |_, _| {
            began.send(()).unwrap();
            released.recv().unwrap_or(None)
        });
        begun.recv_timeout(Duration::from_secs(2)).unwrap();
        gave_up(first, ms(300));
        // Each search that starts while that one is under way tells.
        let (again, started_again) = mpsc::channel();
        let another = || {
            let again = again.clone();
            move |_: &Seek, _: &Wait<'_>| {
                let _ = again.send(());
                None
            }
        };
        // Side by side: each gives up at its own deadline, the sooner first.
        let same = connect("held", ms(1500), bell().unwrap(), another());
        let other = connect("other", ms(200), bell().unwrap(), another());
        gave_up(other, ms(200));
        gave_up(same, ms(1500));
        let cancel = bell().unwrap();
        let stopped = connect("held", ms(60_000), Arc::clone(&cancel), another());
        thread::sleep(ms(100));
        stop(cancel.as_raw_fd());
        gave_up(stopped, Duration::ZERO);
        let sharing = connect("held", ms(10_000), bell().unwrap(), another());
        // The slot, the search's thread, and the connection that waits for it hold the search.
        let asked = Instant::now();
        while Arc::strong_count(&lock(&AUTHORITY.0).as_ref().unwrap().search) < 3 {
            assert!(asked.elapsed() < ms(2000), "the connection never waited");
            thread::sleep(ms(1));
        }
        release.send(Some(held.clone())).unwrap();
        assert_eq!(hear(sharing).0, Some(Some(held)));
        let found = (b"MIT-MAGIC-COOKIE-1".to_vec(), b"other".to_vec());
        let given = found.clone();
        let next = connect("other", ms(2000), bell().unwrap(), move |_, _| Some(given));
        assert_eq!(hear(next).0, Some(Some(found)));
        assert!(started_again.try_recv().is_err(), "a search started too");
    }

    /// A search of a FIFO whose writer holds it open and writes nothing ends once no connection
    /// waits for it, though the writer stays, whether it waits on the FIFO then or has found it
    /// empty and is about to: the connections after it open the path anew, and find the cookie at
    /// once in the file that has taken the FIFO's place meanwhile. As the review found it (r9
    /// #19): a search that its last connection left as it was about to wait took in the next
    /// connection, which then waited on the FIFO till its own deadline. So it did when its last
    /// connection left it after it opened the FIFO, before it knew that the FIFO can wake it, as
    /// a review of r11 found: the search gives up once it knows, and the connection that joined
    /// it meanwhile opens the path anew.
    #[cfg(test)]
    #[test]
    fn x11_a_search_left_waiting_on_a_fifo_ends_and_the_next_opens_the_file_anew() {
        use std::{fs, io::Write as _, process::Command};
        static AUTHORITY: Authority = Authority::new();
        const MIT: &[u8] = b"MIT-MAGIC-COOKIE-1";
        let ms = Duration::from_millis;
        let at =
            |name: &str| env::temp_dir().join(format!("easl-auth-{}-{name}", std::process::id()));
        let (path, file) = (at("replaced"), at("replacement"));
        let seek: Seek = (path.clone(), Family::LOCAL, b"easl".to_vec(), 0);
        // A local host's entry, for the server's address and display.
        let mut entry = 256u16.to_be_bytes().to_vec();
        for part in [&b"easl"[..], b"0", MIT, b"fresh"] {
            entry.extend_from_slice(&u16::try_from(part.len()).unwrap().to_be_bytes());
            entry.extend_from_slice(part);
        }
        let fresh = Some(Some((MIT.to_vec(), b"fresh".to_vec())));
        // Whether the search is left as it has opened the FIFO, before it knows that the FIFO can
        // wake it, else as it has found it empty, and has yet to wait on it.
        for opened in [false, true] {
            let _ = fs::remove_file(&path);
            assert!(
                Command::new("mkfifo")
                    .arg(&path)
                    .status()
                    .unwrap()
                    .success()
            );
            // Open to read too, so that opening waits for no reader.
            let writer = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            if !opened {
                // Left as it waits on the FIFO.
                let deadline = Instant::now() + ms(200);
                assert_eq!(
                    AUTHORITY.cookie(seek.clone(), deadline, &bell().unwrap(), search),
                    None
                );
            }
            // It goes on only once the next connection has asked.
            let (paused, pauses) = mpsc::channel();
            let (resume, resumed) = mpsc::channel::<()>();
            let pausing = move |seek: &Seek, wait: &Wait<'_>| {
                search(seek, &|file: Option<BorrowedFd<'_>>| {
                    if file.is_none() == opened {
                        let _ = paused.send(());
                        let _ = resumed.recv();
                    }
                    wait(file)
                })
            };
            let deadline = Instant::now() + ms(200);
            assert_eq!(
                AUTHORITY.cookie(seek.clone(), deadline, &bell().unwrap(), pausing),
                None
            );
            pauses
                .recv_timeout(ms(1000))
                .expect("the search never paused");
            // A file renamed over the FIFO, whose writer stays.
            fs::File::create(&file).unwrap().write_all(&entry).unwrap();
            fs::rename(&file, &path).unwrap();
            let next = {
                let seek = seek.clone();
                thread::spawn(move || {
                    let asked = Instant::now();
                    let deadline = asked + Duration::from_secs(5);
                    let cookie = AUTHORITY.cookie(seek, deadline, &bell().unwrap(), search);
                    (cookie, asked.elapsed())
                })
            };
            // The slot, the search's thread, and the next connection hold the search, whether that
            // connection shares it or waits for it to end.
            let asked = Instant::now();
            while Arc::strong_count(&lock(&AUTHORITY.0).as_ref().unwrap().search) < 3 {
                assert!(
                    asked.elapsed() < ms(2000),
                    "the next connection never asked"
                );
                thread::sleep(ms(1));
            }
            drop(resume);
            let (cookie, waited) = next.join().unwrap();
            assert_eq!(cookie, fresh, "opened: {opened}, after {waited:?}");
            assert!(
                waited < Duration::from_secs(1),
                "opened: {opened}, {waited:?}"
            );
            let asked = Instant::now();
            let deadline = asked + Duration::from_secs(5);
            let cookie = AUTHORITY.cookie(seek.clone(), deadline, &bell().unwrap(), search);
            assert_eq!(cookie, fresh);
            assert!(
                asked.elapsed() < Duration::from_secs(1),
                "{:?}",
                asked.elapsed()
            );
            drop(writer);
        }
        let _ = fs::remove_file(path);
    }

    /// The cookie for `seek` from its Xauthority file, read as it comes, as x11rb picks it
    /// ([`cookie`]): the first entry that fits ends the search, which reads no further. A FIFO is
    /// opened without waiting for a writer, and read until its writer writes or closes it, or
    /// `wait`, which it tells that it reads one, and waits on meanwhile, gives up on it. None if
    /// the file cannot be read, or holds no such entry before it ends or a read fails.
    fn search((path, family, address, display): &Seek, wait: &Wait<'_>) -> Option<Cookie> {
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(O_NONBLOCK)
            .open(path)
            .ok()?;
        // Any file but a regular one, as a FIFO, may keep the search waiting for something to read.
        if !file.metadata().ok()?.is_file() && !wait(None) {
            return None;
        }
        // What the reads so far left to parse: the start of an entry that they cut short.
        let mut rest = Vec::new();
        let mut part = [0; 8 << 10];
        loop {
            match file.read(&mut part) {
                Ok(0) => return None,
                Ok(read) => {
                    rest.extend_from_slice(&part[..read]);
                    let mut unparsed = rest.as_slice();
                    let found = cookie(&mut unparsed, *family, address, *display);
                    if found.is_some() {
                        return found;
                    }
                    let parsed = rest.len() - unparsed.len();
                    rest.drain(..parsed);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if !wait(Some(file.as_fd())) {
                        return None;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }

    /// The cookie for the X server at `display`, whose address is `address` in `family`, from the
    /// entries that an Xauthority `file` starts with, as x11rb picks it: the first
    /// `MIT-MAGIC-COOKIE-1` whose family is the wildcard, or whose family and address are the
    /// server's, and whose display number is none, or the server's. None if there is none before
    /// the file ends, or before an entry that it cuts short, which `file` then starts with.
    pub(super) fn cookie(
        file: &mut &[u8],
        family: Family,
        address: &[u8],
        display: u16,
    ) -> Option<Cookie> {
        /// The big-endian number that `file` starts with, which it then starts after.
        fn number(file: &mut &[u8]) -> Option<u16> {
            let whole: &[u8] = file;
            let (number, rest) = whole.split_first_chunk()?;
            *file = rest;
            Some(u16::from_be_bytes(*number))
        }
        /// The bytes, after their length, that `file` starts with, which it then starts after.
        fn string<'a>(file: &mut &'a [u8]) -> Option<&'a [u8]> {
            let length = number(file)?;
            let whole: &'a [u8] = file;
            let (string, rest) = whole.split_at_checked(length.into())?;
            *file = rest;
            Some(string)
        }
        let display = display.to_string();
        // A byte, or none, ends the file.
        while file.len() >= 2 {
            let mut rest = *file;
            let entry = Family::from(number(&mut rest)?);
            let (entry_address, entry_display) = (string(&mut rest)?, string(&mut rest)?);
            let (name, data) = (string(&mut rest)?, string(&mut rest)?);
            *file = rest;
            if (entry == Family::WILD
                || family == Family::WILD
                || (entry == family && entry_address == address))
                && (entry_display.is_empty() || entry_display == display.as_bytes())
                && name == b"MIT-MAGIC-COOKIE-1"
            {
                return Some((name.to_vec(), data.to_vec()));
            }
        }
        None
    }

    /// A connection's socket, on which each wait, for the setup, a reply or an event, or to write,
    /// ends at its deadline, if it has one, and fails; and at once once `bell` rings, when the read
    /// or the write that set it up is stopped. Once it is `patient`, its waits to write wait
    /// without end, whatever its deadline or its bell, as a connection that serves on past a wait
    /// that ran out needs: x11rb counts a request as sent before it waits to write it, and a write
    /// that gave up would leave the X server's count of requests apart from x11rb's, or a request
    /// half written. Its writes wait only while the X server takes nothing from it, as while
    /// another client holds the server.
    pub(super) struct Timed {
        pub(super) socket: DefaultStream,
        deadline: Cell<Option<Instant>>,
        bell: Bell,
        patient: Cell<bool>,
    }

    impl Timed {
        pub(super) fn new(socket: DefaultStream, deadline: Instant, bell: Bell) -> Self {
            Self {
                socket,
                deadline: Cell::new(Some(deadline)),
                bell,
                patient: Cell::new(false),
            }
        }

        /// The time left until the deadline, if there is one: none for waits without end. An
        /// error once the deadline has passed.
        fn left(&self) -> io::Result<Option<Timespec>> {
            let Some(deadline) = self.deadline.get() else {
                return Ok(None);
            };
            let left = deadline
                .checked_duration_since(Instant::now())
                .ok_or(io::ErrorKind::TimedOut)?;
            Ok(Some(
                Timespec::try_from(left).map_err(|_| io::ErrorKind::InvalidInput)?,
            ))
        }
    }

    impl Stream for Timed {
        fn poll(&self, mode: PollMode) -> io::Result<()> {
            let mut events = PollFlags::empty();
            if mode.readable() {
                events |= PollFlags::IN;
            }
            if mode.writable() {
                events |= PollFlags::OUT;
            }
            if self.patient.get() && mode.writable() {
                let mut ready = [PollFd::new(&self.socket, events)];
                loop {
                    match poll(&mut ready, None) {
                        Err(Errno::INTR) => {}
                        Ok(_) => return Ok(()),
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            loop {
                let left = self.left()?;
                let mut ready = [
                    PollFd::new(&self.socket, events),
                    PollFd::new(&*self.bell, PollFlags::IN),
                ];
                match poll(&mut ready, left.as_ref()) {
                    Ok(0) | Err(Errno::INTR) => {}
                    Ok(_) if !ready[1].revents().is_empty() => {
                        return Err(io::ErrorKind::ConnectionAborted.into());
                    }
                    Ok(_) => return Ok(()),
                    Err(error) => return Err(error.into()),
                }
            }
        }

        fn read(&self, buf: &mut [u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
            self.socket.read(buf, fds)
        }

        fn write(&self, buf: &[u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
            self.socket.write(buf, fds)
        }

        fn write_vectored(
            &self,
            bufs: &[IoSlice<'_>],
            fds: &mut Vec<RawFdContainer>,
        ) -> io::Result<usize> {
            self.socket.write_vectored(bufs, fds)
        }
    }

    /// Reads the clipboard's UTF-8 text over `conn`, for a window on its `screen`, a page at a time
    /// into `take`, which says whether the read goes on, until its owner has handed all of it
    /// over, by the deadline of the connection's socket. A paste's read asks the owner only if
    /// `still` says, just before, that the clipboard has the owner that the paste found, and the
    /// answer to the ask counts only if `still` says so again once the X server has taken the ask:
    /// a client that took the clipboard since, after the paste was asked for, holds nothing of
    /// the paste's ([`Reader::still`]). None if the clipboard has no text, or another owner, its
    /// owner refuses text or does not hand it all over in time, the read stops, or `take` ends it.
    pub(super) fn fetch(
        conn: &RustConnection<Timed>,
        screen: usize,
        selection: &[u8],
        target: &[u8],
        still: Option<&dyn Fn() -> bool>,
        mut take: impl FnMut(Vec<u8>) -> bool,
    ) -> Option<()> {
        let deadline = conn.stream().deadline.get()?;
        let window = conn.generate_id().ok()?;
        conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            conn.setup().roots.get(screen)?.root,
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
        let [selection, target, incr, property] = [selection, target, b"INCR", b"EASL_PASTE"].map(atom);
        let (selection, target, incr, property) = (selection?, target?, incr?, property?);
        if still.is_some_and(|still| !still()) {
            return None;
        }
        conn.convert_selection(window, selection, target, property, CURRENT_TIME)
            .ok()?;
        match still {
            // The X server has taken the ask once it answers a request after it: the ask went to
            // the owner that the clipboard had then.
            Some(still) => {
                conn.get_input_focus().ok()?.reply().ok()?;
                if !still() {
                    return None;
                }
            }
            None => conn.flush().ok()?,
        }
        loop {
            if let Event::SelectionNotify(notify) = conn.wait_for_event().ok()?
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
            let page = conn
                .get_property(true, window, property, AtomEnum::ANY, offset, words)
                .ok()?
                .reply()
                .ok()?;
            // A page that comes after the deadline is too late, though it came: a Cut whose text
            // the clipboard hands back only then hears that the clipboard did not take it.
            deadline.checked_duration_since(Instant::now())?;
            Some(page)
        };
        let next_part = || {
            loop {
                if let Event::PropertyNotify(event) = conn.wait_for_event().ok()?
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
        }
        let mut offset = 0;
        loop {
            let more = page.bytes_after != 0;
            let read = page.value.len();
            if !take(page.value) {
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
                return None;
            }
            if more {
                offset += (read / 4) as u32;
            } else if incremental && read != 0 {
                next_part()?;
                offset = 0;
            } else {
                return Some(());
            }
            page = get(offset, PAGE_WORDS)?;
        }
    }

    /// Adds `page` to the text `bytes` read so far, as it comes, unless that takes the text past
    /// what a note holds once each of its line breaks `\r\n` is a `\n` ([`Pasted::new`]), as
    /// `breaks` counts them, also one that a page splits: then the read stops, and brings how long
    /// the text was, at least, and the start of it that a field of one line takes. A `\r` on its
    /// own counts, but not yet one that ends the text read so far, which a `\n` may follow.
    pub(super) fn keep(
        bytes: &mut Vec<u8>,
        breaks: &mut usize,
        page: Vec<u8>,
    ) -> Result<(), Pasted> {
        *breaks += usize::from(bytes.last() == Some(&b'\r') && page.first() == Some(&b'\n'))
            + page.windows(2).filter(|pair| pair == b"\r\n").count();
        let read = bytes.len() + page.len();
        let open = page.last().or(bytes.last()) == Some(&b'\r');
        let len = read - *breaks - usize::from(open);
        if len > NOTE_BYTES {
            const LOOKAHEAD: usize = LINE_BYTES + 1;
            let head = if let Some(head) = bytes.get(..LOOKAHEAD) {
                line_head(head)
            } else if bytes.is_empty() {
                line_head(&page[..LOOKAHEAD])
            } else {
                let mut head = [0; LOOKAHEAD];
                let (prior, next) = head.split_at_mut(bytes.len());
                prior.copy_from_slice(bytes);
                next.copy_from_slice(&page[..next.len()]);
                line_head(&head)
            };
            return Err(Pasted::cut(len, head));
        }
        if read > bytes.capacity() {
            bytes.reserve_exact(read.next_power_of_two() - bytes.len());
        }
        bytes.extend(page);
        Ok(())
    }

    /// The viewer's watch on who owns the clipboard ([`Watch`]), while it lasts: set up once, on a
    /// thread of its own, which takes up each change of owner as the X server tells it, and kept
    /// till its connection is lost ([`watching`]); none before, nor after.
    static WATCH: Mutex<Option<Watch>> = Mutex::new(None);

    /// Who owns the clipboard as the watch last told it, which a paste takes up at once as it is
    /// asked for ([`told`]), none while there is no watch; and whether the watch's thread runs.
    static TOLD: Mutex<(Option<Owner>, bool)> = Mutex::new((None, false));

    /// How many watches the viewer has set up: each one's number, which its counts go by.
    static WATCHES: AtomicU64 = AtomicU64::new(0);

    /// A connection of the viewer's own that the X server tells of each change of the
    /// clipboard's owner, as XFixes has it: each time a client takes it, also a window that takes
    /// it anew for a text of its own, or its owner's window or connection goes. Its thread takes up
    /// what it is told as it comes ([`watching`]), and each look asks the server who owns the
    /// clipboard, and takes up what it was told meanwhile: the server tells of each change before
    /// it answers a request made after it, so the count of changes that a look finds is the
    /// clipboard's count at the look, or later, all in one order for every look. Without XFixes
    /// there is none: nothing then tells a paste who owned the clipboard as it was asked for.
    pub(super) struct Watch {
        conn: RustConnection<Timed>,
        clipboard: Atom,
        /// Its number ([`WATCHES`]).
        number: u64,
        /// How many changes of the clipboard's owner it has been told of.
        changes: u64,
    }

    impl Watch {
        /// The watch over `conn`, which watches the clipboard from the root window of its
        /// `screen`, set up by the deadline of `conn`'s socket. None if it cannot be in time, or
        /// the X server has no XFixes, which alone tells each change of owner.
        pub(super) fn new(conn: RustConnection<Timed>, screen: usize) -> Option<Self> {
            // It serves look after look, past a look whose time ran out.
            conn.stream().patient.set(true);
            let root = conn.setup().roots.get(screen)?.root;
            let clipboard = conn
                .intern_atom(false, b"CLIPBOARD")
                .ok()?
                .reply()
                .ok()?
                .atom;
            conn.xfixes_query_version(5, 0).ok()?.reply().ok()?;
            let mask = xfixes::SelectionEventMask::SET_SELECTION_OWNER
                | xfixes::SelectionEventMask::SELECTION_WINDOW_DESTROY
                | xfixes::SelectionEventMask::SELECTION_CLIENT_CLOSE;
            // Only once the server has taken it is each change told.
            conn.xfixes_select_selection_input(root, clipboard, mask)
                .ok()?
                .check()
                .ok()?;
            Some(Self {
                conn,
                clipboard,
                number: WATCHES.fetch_add(1, Ordering::Relaxed) + 1,
                changes: 0,
            })
        }

        /// Who owns the clipboard, as far as the watch has been told.
        fn owner(&self) -> Owner {
            Owner::Counted {
                watch: self.number,
                changes: self.changes,
            }
        }

        /// Takes up the changes of the clipboard's owner that the X server has told, without
        /// waiting for more. An error if the connection failed.
        fn drain(&mut self) -> Result<(), ConnectionError> {
            while let Some(event) = self.conn.poll_for_event()? {
                if let Event::XfixesSelectionNotify(notify) = event
                    && notify.selection == self.clipboard
                {
                    self.changes += 1;
                }
            }
            Ok(())
        }

        /// Who owns the clipboard now, by `deadline`: how many times it has changed owners since
        /// the watch began, as the X server told it before it answered who owns it. An error if
        /// the server does not answer in time, or the connection failed.
        pub(super) fn look(&mut self, deadline: Instant) -> Result<Owner, ReplyError> {
            self.conn.stream().deadline.set(Some(deadline));
            self.conn.get_selection_owner(self.clipboard)?.reply()?;
            self.drain()?;
            Ok(self.owner())
        }
    }

    /// Sets the viewer's watch on who owns the clipboard going, on a thread of its own, unless
    /// that runs already ([`watching`]).
    pub(super) fn watch() {
        let mut told = lock(&TOLD);
        if !told.1 {
            told.1 = thread::Builder::new()
                .name("easl-paste-watch".into())
                .spawn(watching)
                .is_ok();
        }
    }

    /// Who owns the clipboard as the watch last told it, at once, without asking the X server.
    /// None while the watch has told nothing, as before it is set up, once its connection is
    /// lost, or where the server has no XFixes: then it sets one going, for the pastes after.
    pub(super) fn told() -> Option<Owner> {
        let told = lock(&TOLD).0;
        if told.is_none() {
            watch();
        }
        told
    }

    /// The watch's thread: sets the watch up, then takes up each change of the clipboard's owner
    /// as the X server tells it, so that what a paste takes up as it is asked for is as new as it
    /// can be, until the connection is lost; then there is no watch, and pastes bring nothing till
    /// the next is set up ([`told`]).
    fn watching() {
        if let Some(socket) = set_up() {
            // SAFETY: the socket is open while the watch is, and only this thread lets it go.
            let socket = unsafe { BorrowedFd::borrow_raw(socket) };
            while let Ok(_) | Err(Errno::INTR) =
                poll(&mut [PollFd::new(&socket, PollFlags::IN)], None)
            {
                let mut watch = lock(&WATCH);
                let Some(watching) = watch.as_mut() else {
                    break;
                };
                match watching.drain() {
                    Ok(()) => lock(&TOLD).0 = Some(watching.owner()),
                    Err(error) if lost(&error) => break,
                    // One that x11rb could not make out: the next it may.
                    Err(_) => {}
                }
            }
        }
        let mut watch = lock(&WATCH);
        *watch = None;
        *lock(&TOLD) = (None, false);
    }

    /// Sets the watch up, by [`WAIT`] from now, and tells pastes who owns the clipboard as it
    /// begins: the descriptor of its connection's socket, which its thread watches. None if it
    /// cannot be set up in time, or the X server has no XFixes.
    fn set_up() -> Option<RawFd> {
        let deadline = Instant::now() + WAIT;
        // Nothing rings its bell: only its time ends a wait to set it up, or a look.
        let bell = bell()?;
        let display = parse_display(None).ok()?;
        let (socket, peer) = connect(display.connect_instruction(), deadline, &bell)?;
        let stream = Timed::new(socket, deadline, bell);
        let conn = setup(stream, &display, &peer, xauthority().as_deref())?;
        let mut watch = Watch::new(conn, display.screen.into())?;
        // Changes told as the server took the subscription wait in the connection, not the socket.
        watch.drain().ok()?;
        let socket = watch.conn.stream().socket.as_fd().as_raw_fd();
        let mut slot = lock(&WATCH);
        lock(&TOLD).0 = Some(watch.owner());
        *slot = Some(watch);
        Some(socket)
    }

    /// Who owns the clipboard now, by `deadline`, as the viewer's watch on it finds, which pastes
    /// then take up too ([`told`]). None if there is no watch, or the X server does not tell in
    /// time; once the watch's connection is lost, it tells pastes nothing more, and its thread
    /// lets it go.
    pub(super) fn look(deadline: Instant) -> Option<Owner> {
        let mut watch = lock(&WATCH);
        let found = watch.as_mut()?.look(deadline);
        let mut told = lock(&TOLD);
        match found {
            Ok(owner) => {
                told.0 = Some(owner);
                Some(owner)
            }
            Err(error) => {
                if matches!(&error, ReplyError::ConnectionError(error) if lost(error)) {
                    told.0 = None;
                }
                None
            }
        }
    }

    /// The viewer's own hold on the clipboard, while it has one ([`hold`]), and whether the
    /// viewer is closing, after which no write sets one up.
    static HOLDING: Mutex<Holding> = Mutex::new(Holding {
        hold: None,
        closing: false,
    });

    struct Holding {
        hold: Option<Arc<Hold>>,
        closing: bool,
    }

    /// The viewer's hold on the clipboard, set up for `writer` by `deadline` if it has none, or
    /// the one it had has ended. None if it cannot be set up in time, the write stops, or the
    /// viewer is closing.
    fn hold(writer: &Writer, deadline: Instant) -> Option<Arc<Hold>> {
        {
            let holding = lock(&HOLDING);
            if holding.closing {
                return None;
            }
            if let Some(hold) = holding.hold.as_ref().filter(|hold| !hold.ended.is_closed()) {
                return Some(Arc::clone(hold));
            }
        }
        let bell = bell()?;
        let display = parse_display(None).ok()?;
        let holder = {
            // Open to a stop before anything waits, and dropped before the bell can close, which
            // the hold's connection keeps open as long as it lasts.
            let _writing = writer.open(Stop::Bell(bell.as_raw_fd()))?;
            let (socket, peer) = connect(display.connect_instruction(), deadline, &bell)?;
            let stream = Timed::new(socket, deadline, Arc::clone(&bell));
            let conn = setup(stream, &display, &peer, xauthority().as_deref())?;
            Holder::new(conn, display.screen.into())?
        };
        let hold = Hold::start(holder)?;
        let mut holding = lock(&HOLDING);
        if holding.closing {
            // It has no text yet, so it has nothing to hand over.
            hold.close(Instant::now());
            return None;
        }
        holding.hold = Some(Arc::clone(&hold));
        Some(hold)
    }

    /// The viewer is closing: no write sets up a hold on the clipboard any more, and the one
    /// there is hands its text over to the clipboard manager, if there is one, by `deadline`, and
    /// ends. What this returns closes once the hold's thread has ended.
    pub(super) fn release(deadline: Instant) -> Receiver<()> {
        let mut holding = lock(&HOLDING);
        holding.closing = true;
        match holding.hold.take() {
            Some(hold) => {
                hold.close(deadline);
                hold.ended.clone()
            }
            None => smol::channel::bounded(1).1,
        }
    }

    /// The viewer's own hold on the clipboard on X11, in place of GPUI's, which the UI thread
    /// would have to give each text to. It is a thread of its own, with a connection and a window
    /// of its own, that takes the clipboard for each text that the writer gives it, in its turn,
    /// and hands that text over to whoever asks for it while it has the clipboard; it waits for
    /// either without a turn of its own meanwhile, however long it lasts.
    pub(super) struct Hold {
        /// Rung once [`Self::asked`] holds something for the hold's thread, which then quiets it.
        ring: OwnedFd,
        asked: Mutex<Asked>,
        /// Closes once the hold's thread has ended.
        pub(super) ended: Receiver<()>,
    }

    /// What the hold's thread is asked to do.
    #[derive(Default)]
    struct Asked {
        /// What to take the clipboard for while its time lasts, and who hears whether it did.
        clip: Option<(Clip, Instant, mpsc::SyncSender<bool>)>,
        /// The viewer is closing: the hold hands its text over to the clipboard manager by then,
        /// and ends.
        closing: Option<Instant>,
    }

    impl Hold {
        /// The hold's thread, which serves `holder`.
        pub(super) fn start(holder: Holder) -> Option<Arc<Self>> {
            let flags = EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK;
            let (ends, ended) = smol::channel::bounded(1);
            let hold = Arc::new(Self {
                ring: eventfd(0, flags).ok()?,
                asked: Mutex::default(),
                ended,
            });
            let asking = Arc::clone(&hold);
            thread::Builder::new()
                .name("easl-clipboard".into())
                .spawn(move || {
                    // Dropped once the connection has closed.
                    let _ends = ends;
                    holder.run(&asking);
                })
                .ok()?;
            Some(hold)
        }

        /// Rings the hold's thread: what it is asked to do waits for it.
        fn ring(&self) -> bool {
            rustix::io::write(&self.ring, &1u64.to_ne_bytes()).is_ok()
        }

        /// Has the hold's thread take the clipboard for `text`, unless the time runs out first,
        /// whether it waits for the thread to see to it or not: whether it took it by `deadline`.
        pub(super) fn take(&self, text: &str, deadline: Instant) -> bool {
            self.take_clip(Clip { text: Some(text.to_owned()), ..Clip::default() }, deadline)
        }

        fn take_clip(&self, clip: Clip, deadline: Instant) -> bool {
            let (told, hears) = mpsc::sync_channel(1);
            lock(&self.asked).clip = Some((clip, deadline, told));
            self.ring()
                && deadline
                    .checked_duration_since(Instant::now())
                    .is_some_and(|left| hears.recv_timeout(left).unwrap_or(false))
        }

        /// The viewer is closing: the hold hands its text over to the clipboard manager, if
        /// there is one, by `deadline`, and ends.
        pub(super) fn close(&self, deadline: Instant) {
            lock(&self.asked).closing = Some(deadline);
            self.ring();
        }
    }

    /// The atoms that the hold asks and answers with.
    struct Atoms {
        clipboard: Atom,
        targets: Atom,
        /// ICCCM's way to ask for several targets at once, which clipboard managers take the text
        /// with as the viewer closes.
        multiple: Atom,
        timestamp: Atom,
        /// `UTF8_STRING`, `text/plain;charset=utf-8`, `text/html`, `image/png`.
        formats: [Atom; 4],
        manager: Atom,
        save_targets: Atom,
        null: Atom,
        /// The type of the pairs that a MULTIPLE request names.
        atom_pair: Atom,
    }

    impl Atoms {
        fn offered(&self, clip: &Clip) -> Vec<Atom> {
            let mut offered = vec![self.targets, self.multiple, self.timestamp];
            offered.extend(self.formats.into_iter().filter(|&target| self.bytes(target, clip).is_some()));
            offered.push(self.save_targets);
            offered
        }

        fn bytes<'a>(&self, target: Atom, clip: &'a Clip) -> Option<&'a [u8]> {
            let [utf8, mime, html, png] = self.formats;
            if target == utf8 || target == mime {
                clip.text.as_deref().map(str::as_bytes)
            } else if target == html {
                clip.html.as_deref().map(str::as_bytes)
            } else if target == png {
                clip.png.as_deref()
            } else {
                None
            }
        }
    }

    /// The text and the server time and request sequence used to acquire the clipboard for it,
    /// and when the hold heard that time, by its own clock.
    struct Selection {
        clip: Clip,
        time: Timestamp,
        at: Instant,
        sequence: u64,
        /// The latest time that the X server told the hold, and how long the hold had held the
        /// clipboard then, by its own clock: no client had a later time from the server then.
        told: (Timestamp, Duration),
    }

    /// What the hold's thread keeps while it owns the clipboard.
    pub(super) struct Holder {
        conn: RustConnection<Timed>,
        window: Window,
        atoms: Atoms,
        selection: Option<Selection>,
        /// The events that came while the hold waited for the X server's time ([`Self::now`]),
        /// with the numbers of the requests that they came after, oldest first: each waits for its
        /// turn.
        later: VecDeque<(Event, u64)>,
    }

    impl Holder {
        /// A window of `conn`'s on its `screen` to hold the clipboard with, and the atoms it asks
        /// and answers with, by the deadline of `conn`'s socket.
        pub(super) fn new(conn: RustConnection<Timed>, screen: usize) -> Option<Self> {
            // It serves on past a wait that ran out of time, as while another client holds the X
            // server.
            conn.stream().patient.set(true);
            let window = conn.generate_id().ok()?;
            conn.create_window(
                COPY_DEPTH_FROM_PARENT,
                window,
                conn.setup().roots.get(screen)?.root,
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
            let names = [
                &b"CLIPBOARD"[..],
                b"TARGETS",
                b"MULTIPLE",
                b"TIMESTAMP",
                b"UTF8_STRING",
                b"text/plain;charset=utf-8",
                b"text/html",
                b"image/png",
                b"CLIPBOARD_MANAGER",
                b"SAVE_TARGETS",
                b"NULL",
                b"ATOM_PAIR",
            ];
            let [
                clipboard,
                targets,
                multiple,
                timestamp,
                utf8,
                utf8_mime,
                html,
                png,
                manager,
                save_targets,
                null,
                atom_pair,
            ] = names
                .map(|name| conn.intern_atom(false, name).ok())
                .map(|asked| Some(asked?.reply().ok()?.atom));
            let atoms = Atoms {
                clipboard: clipboard?,
                targets: targets?,
                multiple: multiple?,
                timestamp: timestamp?,
                formats: [utf8?, utf8_mime?, html?, png?],
                manager: manager?,
                save_targets: save_targets?,
                null: null?,
                atom_pair: atom_pair?,
            };
            Some(Self {
                conn,
                window,
                atoms,
                selection: None,
                later: VecDeque::new(),
            })
        }

        /// The hold's thread: takes the clipboard for each text that `hold` asks it to, as its ring
        /// tells, and hands that text over to whoever asks for it while it has the clipboard,
        /// until its connection fails or the viewer closes.
        fn run(mut self, hold: &Hold) {
            let _ = self.serve(hold);
        }

        /// Asks the X server for its time, with a property change on the hold's own window, whose
        /// event carries it ([`Self::told_time`]): the number of the request. None if the
        /// connection failed.
        fn ask_time(&self) -> Option<u64> {
            let clock = self
                .conn
                .change_property8(
                    PropMode::REPLACE,
                    self.window,
                    self.atoms.timestamp,
                    AtomEnum::STRING,
                    &[],
                )
                .ok()?
                .sequence_number();
            self.conn.flush().ok()?;
            Some(clock)
        }

        /// The X server's time, if `event`, which came after the request numbered `sequence`,
        /// answers the ask numbered `clock` ([`Self::ask_time`]).
        fn told_time(&self, event: &Event, sequence: u64, clock: u64) -> Option<Timestamp> {
            match event {
                Event::PropertyNotify(notify)
                    if sequence == clock
                        && notify.window == self.window
                        && notify.atom == self.atoms.timestamp
                        && notify.state == Property::NEW_VALUE =>
                {
                    Some(notify.time)
                }
                _ => None,
            }
        }

        /// The next event, with the number of the request that it came after: first those that
        /// waited for their turn while the hold asked for the X server's time. An error if the
        /// connection failed, or the time of its socket ran out first ([`lost`]).
        fn next(&mut self) -> Result<(Event, u64), ConnectionError> {
            match self.later.pop_front() {
                Some(later) => Ok(later),
                None => self.conn.wait_for_event_with_sequence(),
            }
        }

        /// The X server's time now, as it tells it: the events that come meanwhile wait for their
        /// turn. None within if the time of its socket ran out first, as while another client
        /// holds the X server: the connection serves on, as its writes wait for the server however
        /// long ([`Timed`]), and the event that tells the time, which comes once the server goes
        /// on, is no matter. None if the connection failed.
        fn now(&mut self) -> Option<Option<Timestamp>> {
            let clock = self.ask_time()?;
            loop {
                let (event, sequence) = match self.conn.wait_for_event_with_sequence() {
                    Ok(next) => next,
                    Err(error) if lost(&error) => return None,
                    Err(_) => return Some(None),
                };
                if let Some(time) = self.told_time(&event, sequence, clock) {
                    return Some(Some(time));
                }
                self.later.push_back((event, sequence));
            }
        }

        /// Whether the hold owned the clipboard at `time` ([`owned_at`]): up to the latest time
        /// that the X server told it, by that; past it, by the server's time now, which the hold
        /// asks for, however long its own clock says it has held the clipboard, as the server's
        /// clock may count coarser, lag, or drift behind it. Not while it holds nothing, nor if
        /// the server's time does not come in the time of its socket: the hold keeps the clipboard
        /// and its text all the same. None if the connection failed.
        fn owned(&mut self, time: Timestamp) -> Option<bool> {
            let Some(selected) = &self.selection else {
                return Some(false);
            };
            let (acquired, (told, then)) = (selected.time, selected.told);
            if owned_at(acquired, then, told, time) {
                return Some(true);
            }
            let held = selected.at.elapsed();
            let Some(now) = self.now()? else {
                return Some(false);
            };
            if let Some(selected) = &mut self.selection {
                selected.told = (now, held);
            }
            Some(owned_at(acquired, held, now, time))
        }

        /// Serves `hold` till the viewer closes, or the connection fails: None then. Neither a wait
        /// that runs out of time, as while another client holds the X server, nor a request that
        /// fails, as one whose requestor has gone, ends it, nor loses the clipboard.
        fn serve(&mut self, hold: &Hold) -> Option<()> {
            loop {
                // What the connection has read meanwhile, the wait below would not see, after what
                // waited for its turn while the hold asked for the X server's time.
                loop {
                    let (event, sequence) = match self.later.pop_front() {
                        Some(later) => later,
                        None => match self.conn.poll_for_event_with_sequence() {
                            Ok(Some(next)) => next,
                            Ok(None) => break,
                            Err(error) if lost(&error) => return None,
                            // One that x11rb could not make out: the next it may.
                            Err(_) => continue,
                        },
                    };
                    self.conn
                        .stream()
                        .deadline
                        .set(Some(Instant::now() + WRITE));
                    self.answer(event, sequence)?;
                }
                let mut ready = [
                    PollFd::new(&self.conn.stream().socket, PollFlags::IN),
                    PollFd::new(&hold.ring, PollFlags::IN),
                ];
                match poll(&mut ready, None) {
                    Ok(_) | Err(Errno::INTR) => {}
                    Err(_) => return None,
                }
                if ready[1].revents().is_empty() {
                    continue;
                }
                // Quiets the ring: its count, read, starts again from nothing.
                let _ = rustix::io::read(&hold.ring, &mut [0; 8]);
                let (clip, closing) = {
                    let mut asked = lock(&hold.asked);
                    (asked.clip.take(), asked.closing)
                };
                if let Some((clip, deadline, told)) = clip {
                    let taken = self.take(clip, deadline);
                    let _ = told.try_send(taken == Some(true));
                    taken?;
                }
                if let Some(deadline) = closing {
                    let _ = self.hand_over(deadline);
                    return Some(());
                }
            }
        }

        /// Takes the clipboard for `text`, unless its time ran out while it waited, or the X server
        /// takes no request long enough to hand it over in ([`Self::carries`]), or its time runs
        /// out before the server tells its time, as while another client holds the server: then
        /// whoever owns the clipboard keeps it, the hold too, with its text. Whether it took it:
        /// also once the server, held up again just after it took the request, has yet to say who
        /// owns the clipboard, when the hold keeps the text, as it may own the clipboard once the
        /// server goes on, and the write's read back tells whether it does. None if the connection
        /// failed.
        fn take(&mut self, clip: Clip, deadline: Instant) -> Option<bool> {
            if Instant::now() >= deadline {
                return Some(false);
            }
            self.conn.stream().deadline.set(Some(deadline));
            if [clip.text.as_deref().map(str::as_bytes), clip.html.as_deref().map(str::as_bytes), clip.png.as_deref()]
                .into_iter().flatten().any(|bytes| !self.carries(bytes.len()))
            {
                return Some(false);
            }
            // A property change on our own window gives us the X server's clock.
            let clock = self.ask_time()?;
            let (time, at) = loop {
                if Instant::now() >= deadline {
                    return Some(false);
                }
                // An answer that waited for the server's time may have had more of its own.
                self.conn.stream().deadline.set(Some(deadline));
                let (event, sequence) = match self.next() {
                    Ok(next) => next,
                    Err(error) => return (!lost(&error)).then_some(false),
                };
                if let Some(time) = self.told_time(&event, sequence, clock) {
                    break (time, Instant::now());
                }
                self.answer(event, sequence)?;
            };
            let sequence = self
                .conn
                .set_selection_owner(self.window, self.atoms.clipboard, time)
                .ok()?
                .sequence_number();
            // A newer owner may have taken the selection between the clock request and ours.
            let owner = match self
                .conn
                .get_selection_owner(self.atoms.clipboard)
                .ok()?
                .reply()
            {
                Ok(owner) => Some(owner.owner),
                Err(ReplyError::ConnectionError(error)) if lost(&error) => return None,
                Err(_) => None,
            };
            if owner.is_some_and(|owner| owner != self.window) {
                self.selection = None;
                return Some(false);
            }
            self.selection = Some(Selection {
                clip,
                time,
                at,
                sequence,
                told: (time, Duration::ZERO),
            });
            Some(true)
        }

        /// Whether one request that writes `len` bytes to a requestor's property carries them, as
        /// the hold hands its text over: its header of 6 words and the bytes in whole words, within
        /// the most that the X server takes in a request. Past what its setup allows, only with
        /// BIG-REQUESTS, which x11rb then asks the server for, once, if it has it, and which takes a
        /// word more to say how long the request is.
        fn carries(&self, len: usize) -> bool {
            let words = len.div_ceil(4) + 6;
            words <= usize::from(self.conn.setup().maximum_request_length)
                || words < self.conn.maximum_request_bytes() / 4
        }

        /// Answers `event`, which came after the request numbered `sequence`. None if the
        /// connection failed.
        fn answer(&mut self, event: Event, sequence: u64) -> Option<()> {
            match event {
                Event::SelectionRequest(request) => self.give(request, sequence),
                // Another client took the clipboard since the hold last took it.
                Event::SelectionClear(clear)
                    if clear.selection == self.atoms.clipboard
                        && clear.owner == self.window
                        && self
                            .selection
                            .as_ref()
                            .is_some_and(|selected| sequence >= selected.sequence) =>
                {
                    self.selection = None;
                    Some(())
                }
                _ => Some(()),
            }
        }

        /// Answers `request`, which came after the request numbered `sequence`: hands the text
        /// over to the client that asks for it as one of the targets it offers, which the hold
        /// names when asked for them, or as each of the targets that a MULTIPLE request names, each
        /// with a property of its own, as ICCCM has it; or tells it that the hold has no such text,
        /// as it does a request for a time when the hold did not own the clipboard
        /// ([`Self::owned`]), or when the X server does not tell its time in the hold's time to
        /// answer, and one whose property the X server did not write ([`written`]). A request for
        /// another selection, without a property, or for a target that the hold never offers, it
        /// refuses before it asks the server anything; and one that the server sent before the
        /// hold took the clipboard for the text that it has, which asked for the text before it, as
        /// a paste's that the server took while the hold had a copy before a later one. None if
        /// the connection failed: nothing that a request does, nor the server held up past the
        /// hold's time to answer, ends the hold, nor loses the clipboard.
        fn give(&mut self, request: SelectionRequestEvent, sequence: u64) -> Option<()> {
            let multiple = request.target == self.atoms.multiple;
            // A client of old names no property: the target is the property. MULTIPLE names its
            // pairs in the property, so it needs one.
            let property = if request.property == NONE && !multiple {
                request.target
            } else {
                request.property
            };
            let asked = request.selection == self.atoms.clipboard
                && property != NONE
                && self.selection.as_ref().is_some_and(|selected| {
                    sequence >= selected.sequence
                        && (self.atoms.bytes(request.target, &selected.clip).is_some()
                            || [self.atoms.targets, self.atoms.multiple, self.atoms.timestamp, self.atoms.save_targets].contains(&request.target))
                });
            let given = if asked && self.owned(request.time)? {
                // A SelectionClear that came meanwhile waits for its turn: the hold still has the
                // text.
                match &self.selection {
                    Some(selected) if multiple => {
                        self.convert_each(request.requestor, property, selected)?
                    }
                    Some(selected) => {
                        self.convert(request.requestor, request.target, property, selected)?
                    }
                    None => false,
                }
            } else {
                false
            };
            let told = SelectionNotifyEvent {
                response_type: SELECTION_NOTIFY_EVENT,
                sequence: 0,
                time: request.time,
                requestor: request.requestor,
                selection: request.selection,
                target: request.target,
                property: if given { property } else { NONE },
            };
            self.conn
                .send_event(false, request.requestor, EventMask::NO_EVENT, told)
                .ok()?;
            self.conn.flush().ok()
        }

        /// Puts the selection in `property` of `requestor` as the requested `target`: whether
        /// the hold offers that target and the X server wrote it ([`written`]). None if the
        /// connection failed.
        fn convert(
            &self,
            requestor: Window,
            target: Atom,
            property: Atom,
            selected: &Selection,
        ) -> Option<bool> {
            self.put(requestor, target, property, selected)
                .map_or(Some(false), written)
        }

        /// Writes the selection to `property` of `requestor` as the requested `target`, without
        /// waiting to hear whether the X server wrote it ([`written`]): None if the hold offers no
        /// such target.
        fn put(
            &self,
            requestor: Window,
            target: Atom,
            property: Atom,
            selected: &Selection,
        ) -> Option<Result<VoidCookie<'_, RustConnection<Timed>>, ConnectionError>> {
            let atoms = &self.atoms;
            let replace = PropMode::REPLACE;
            Some(if target == atoms.targets {
                let offered = atoms.offered(&selected.clip);
                self.conn
                    .change_property32(replace, requestor, property, AtomEnum::ATOM, &offered)
            } else if target == atoms.timestamp {
                self.conn.change_property32(
                    replace,
                    requestor,
                    property,
                    AtomEnum::INTEGER,
                    &[selected.time],
                )
            } else if target == atoms.save_targets {
                self.conn
                    .change_property32(replace, requestor, property, atoms.null, &[])
            } else {
                let bytes = atoms.bytes(target, &selected.clip)?;
                self.conn.change_property8(replace, requestor, property, target, bytes)
            })
        }

        /// MULTIPLE: `property` of `requestor` names pairs of a target and a property, each of
        /// which the hold converts in order. Failed targets become None, as ICCCM specifies, and
        /// so does the target of a pair that names `property` itself, which holds the pairs that
        /// its conversion would write over. The hold reads the pairs a page at a time, up to the
        /// most that a client may name at once: a request that names more is refused whole, and
        /// read no further. It writes every pair's property before it hears whether any write
        /// failed, which one round trip then tells of them all: a round trip for each would take 65
        /// pairs past the hold's time to answer them in on a display 40 ms a round trip away.
        /// Returns whether the pairs could be read, as a whole number of pairs of type ATOM_PAIR,
        /// and written back, or None if the connection failed.
        fn convert_each(
            &self,
            requestor: Window,
            property: Atom,
            selected: &Selection,
        ) -> Option<bool> {
            /// How many pairs the hold reads at a time.
            const PAGE: u32 = 64;
            /// The most pairs that a client may name at once: 8 KiB of them.
            const PAIRS: usize = 1024;
            let mut words: Vec<u32> = Vec::new();
            loop {
                let offset = u32::try_from(words.len()).ok()?;
                let asked = self
                    .conn
                    .get_property(false, requestor, property, AtomEnum::ANY, offset, 2 * PAGE)
                    .ok()?;
                let page = match asked.reply() {
                    Ok(page) => page,
                    // The client's window went, or never was, or the pairs grew short meanwhile.
                    Err(ReplyError::X11Error(_)) => return Some(false),
                    Err(ReplyError::ConnectionError(error)) if lost(&error) => return None,
                    // Nor in time, as while another client holds the X server.
                    Err(ReplyError::ConnectionError(_)) => return Some(false),
                };
                // A page that brings nothing ends the pairs, or they are malformed.
                let Some(page_words) = page.value32().filter(|_| {
                    page.type_ == self.atoms.atom_pair
                        && (page.value_len > 0 || page.bytes_after == 0)
                }) else {
                    return Some(false);
                };
                words.extend(page_words);
                let after = usize::try_from(page.bytes_after / 4).unwrap_or(usize::MAX);
                if words.len().saturating_add(after) > 2 * PAIRS {
                    return Some(false);
                }
                if after == 0 {
                    break;
                }
            }
            if !words.len().is_multiple_of(2) {
                return Some(false);
            }
            let writes: Vec<_> = words
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&[target, destination]| {
                    (destination != NONE && destination != property)
                        .then(|| self.put(requestor, target, destination, selected))
                        .flatten()
                })
                .collect();
            let mut refused = false;
            for ([target, _], write) in words.as_chunks_mut::<2>().0.iter_mut().zip(writes) {
                if !write.map_or(Some(false), written)? {
                    *target = NONE;
                    refused = true;
                }
            }
            if !refused {
                return Some(true);
            }
            let replace = PropMode::REPLACE;
            written(self.conn.change_property32(
                replace,
                requestor,
                property,
                self.atoms.atom_pair,
                &words,
            ))
        }

        /// The viewer is closing while the hold has the clipboard: once the hold ends, the
        /// clipboard has no owner, so it asks the clipboard manager, if there is one, to keep its
        /// text, and hands the text over to it as it asks, as GPUI's own hold does, by `deadline`,
        /// which the viewer's close sets. The hold names a property that its window never has, so
        /// that the manager keeps every target that the hold offers, as the freedesktop.org spec
        /// has it, and names that property back once it has them, or None if it keeps nothing.
        /// Its window stays until the manager has both said so and taken the clipboard, in either
        /// order, or the time runs out: a manager may say so before it asks for the text, or after;
        /// and one may say None, yet ask for the text and take the clipboard after, as Plasma's
        /// does as soon as it is asked, so None ends the hand-over no sooner.
        fn hand_over(&mut self, deadline: Instant) -> Option<()> {
            self.selection.as_ref()?;
            self.conn.stream().deadline.set(Some(deadline));
            let Atoms {
                manager,
                save_targets,
                ..
            } = self.atoms;
            let owner = self
                .conn
                .get_selection_owner(manager)
                .ok()?
                .reply()
                .ok()?
                .owner;
            if owner == NONE {
                return None;
            }
            self.conn
                .convert_selection(
                    self.window,
                    manager,
                    save_targets,
                    save_targets,
                    CURRENT_TIME,
                )
                .ok()?;
            self.conn.flush().ok()?;
            // Whether the manager said it is done, kept or not.
            let mut said = false;
            while !(said && self.selection.is_none()) && Instant::now() < deadline {
                let (event, sequence) = self.next().ok()?;
                match event {
                    Event::SelectionNotify(done)
                        if done.requestor == self.window
                            && done.selection == manager
                            && done.target == save_targets
                            && (done.property == save_targets || done.property == NONE) =>
                    {
                        said = true;
                    }
                    event => self.answer(event, sequence)?,
                }
            }
            Some(())
        }
    }

    /// Whether the X server's time `time`, which a request names, falls in the stretch that a
    /// hold has owned the clipboard, as ICCCM §2.2 has it: from `acquired`, when it took it, to
    /// the server's time `now`, both counted, as X counts time, on a circle of 32 bits; or the
    /// time is CurrentTime, which a client names that does not know the time. `now` comes round
    /// the circle as often as `held`, how long the hold had held the clipboard then by its own
    /// clock, says. A time past now is one that no client can have had from the server yet, and
    /// is refused, as one before `acquired` is. Once the hold has held the clipboard all the way
    /// round the circle, it has owned it at every time. Requests made after the hold lost the
    /// clipboard go to the client that took it.
    pub(super) fn owned_at(
        acquired: Timestamp,
        held: Duration,
        now: Timestamp,
        time: Timestamp,
    ) -> bool {
        const ROUND: u64 = 1 << 32;
        let held = u64::try_from(held.as_millis()).unwrap_or(u64::MAX);
        // The stretch that ends at `now`, nearest the one that the hold's own clock counted.
        let ahead = (u64::from(now.wrapping_sub(acquired)) + ROUND - held % ROUND) % ROUND;
        let owned = if ahead < ROUND / 2 {
            held.saturating_add(ahead)
        } else {
            held.saturating_sub(ROUND - ahead)
        };
        time == CURRENT_TIME
            || owned >= ROUND - 1
            || u64::from(time.wrapping_sub(acquired)) <= owned
    }

    /// Whether the X server wrote what `write` asked it to: a write has no reply, so x11rb asks
    /// the server whether it failed, as it does when the requestor's window has gone, or the
    /// property is no atom. One that the server has yet to answer for in the hold's time, as while
    /// another client holds the server, counts as written: the server takes requests in turn, so
    /// it writes the property before it hands over the notice that names it, unless the write
    /// fails, as it does only once the requestor's window has gone, when the notice reaches no one
    /// either. One that the server would not take wrote nothing. None if the connection failed.
    fn written(
        write: Result<VoidCookie<'_, RustConnection<Timed>>, ConnectionError>,
    ) -> Option<bool> {
        let write = match write {
            Ok(write) => write,
            Err(error) => return (!lost(&error)).then_some(false),
        };
        match write.check() {
            Ok(()) => Some(true),
            Err(ReplyError::X11Error(_)) => Some(false),
            Err(ReplyError::ConnectionError(error)) => (!lost(&error)).then_some(true),
        }
    }

    /// Whether `error` lost the connection, which then serves no more. Not when a wait for a reply
    /// or an event ran out of time ([`Timed`]), as while another client holds the X server: then
    /// nothing of the connection was lost, as a connection that serves on past such a wait writes
    /// whole requests however long it waits to ([`Timed`]), and the answer that comes late goes
    /// to no one. Nor when the X server would not take a request, or x11rb could not make out what
    /// the server sent: the next request or event is as good.
    fn lost(error: &ConnectionError) -> bool {
        match error {
            ConnectionError::IoError(error) => !matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ),
            _ => false,
        }
    }
}

/// A read through the system's helper, a program that writes the clipboard's text out and ends,
/// or a write through one that takes the text in, puts it on the clipboard, and ends. The helper
/// leads a process group of its own, which holds whatever it starts too (`wl-paste` copies through
/// `cat`): a read ends the group when its paste no longer wants it, though the helper has closed
/// its output and the read waits only for it to end, when its time runs out, or when the helper
/// fails, though it never wrote a byte, and a write when its time runs out, the helper fails,
/// though it never read one, or the viewer closes, while the group's number is still the helper's
/// own, before the helper is reaped; and each reaps its helper before it ends. Its end, which a
/// thread of its own waits for, wakes the wait for it, which takes no turns meanwhile. As it
/// starts, before it runs its program, the helper tells its number on a socket of its own: a stop
/// that comes while the thread that starts it has yet to say how to end its group ends it from
/// that number, and one that comes before the helper has told it keeps it from running its program
/// at all ([`Start`]), so that its end never waits on that thread, which the system may hold up.
#[cfg(unix)]
mod helper {
    use super::{Reader, Stop, Writer};
    use std::{
        ffi::{OsStr, c_int, c_short, c_void},
        io::{self, Read as _, Write as _},
        os::{
            fd::{AsRawFd, RawFd},
            unix::{net::UnixStream, process::CommandExt as _},
        },
        process::{Child, ChildStdin, ChildStdout, Command, Stdio},
        sync::{Arc, Condvar, Mutex, PoisonError},
        thread,
        time::Instant,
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
    const POLLOUT: c_short = 4;
    const SIGKILL: c_int = 9;
    const F_GETFL: c_int = 3;
    const F_SETFL: c_int = 4;
    // As on x86 and Arm; macOS and the BSDs share theirs. The X11 read opens its Xauthority file
    // with it too.
    #[cfg(target_os = "linux")]
    pub(super) const O_NONBLOCK: c_int = 0o4000;
    #[cfg(not(target_os = "linux"))]
    const O_NONBLOCK: c_int = 4;
    /// `siginfo_t`, as `waitid` fills it in for a child: as long as Linux's, which is longer than
    /// macOS's, and as aligned as either.
    #[repr(C, align(8))]
    struct SigInfo([u8; 128]);
    const P_PID: c_int = 1;
    const WNOHANG: c_int = 1;
    const WEXITED: c_int = 4;
    #[cfg(target_os = "linux")]
    const WNOWAIT: c_int = 0x0100_0000;
    #[cfg(not(target_os = "linux"))]
    const WNOWAIT: c_int = 0x20;
    const CLD_EXITED: c_int = 1;
    /// Where `si_code`, `si_pid` and `si_status` are in it: past three ints on macOS, past an
    /// aligned union on Linux.
    const SI_CODE: usize = 8;
    #[cfg(target_os = "linux")]
    const SI_PID: usize = if cfg!(target_pointer_width = "64") {
        16
    } else {
        12
    };
    #[cfg(not(target_os = "linux"))]
    const SI_PID: usize = 12;
    const SI_STATUS: usize = SI_PID + 8;
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: Nfds, timeout: c_int) -> c_int;
        fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
        fn waitid(idtype: c_int, id: u32, info: *mut SigInfo, options: c_int) -> c_int;
        pub(super) fn kill(pid: c_int, signal: c_int) -> c_int;
        fn getpid() -> c_int;
        #[link_name = "write"]
        fn fd_write(fd: c_int, bytes: *const c_void, count: usize) -> isize;
        #[link_name = "read"]
        fn fd_read(fd: c_int, bytes: *mut c_void, count: usize) -> isize;
        fn _exit(status: c_int) -> !;
    }

    /// `command`, ready to start as a helper, which leads a process group of its own.
    pub(super) fn helper(program: impl AsRef<OsStr>, args: &[&str]) -> Command {
        let mut helper = Command::new(program);
        helper
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        // `pbpaste` takes the locale's encoding, which an app opened from the Finder lacks.
        #[cfg(target_os = "macos")]
        helper.env("LC_ALL", "en_US.UTF-8");
        helper
    }

    /// A helper about to start, which tells its number on a socket of its own as it starts, then
    /// runs its program only if no stop has come: a stop that comes before the thread that starts
    /// it can say how to end its group ends the group all the same, from that number ([`halt`]).
    pub(super) struct Start {
        /// The viewer's end, which the helper's number comes to, and a stop goes from.
        ours: UnixStream,
        /// The helper's end, which it holds only until it runs its program, as it closes on exec.
        theirs: UnixStream,
    }

    impl Start {
        pub(super) fn new() -> Option<Self> {
            let (ours, theirs) = UnixStream::pair().ok()?;
            ours.set_nonblocking(true).ok()?;
            Some(Self { ours, theirs })
        }

        /// How a stop ends the helper as it starts: through the viewer's end of the socket, which
        /// is open as long as this is.
        pub(super) fn stop(&self) -> Stop {
            Stop::Start(self.ours.as_raw_fd())
        }

        /// Starts `command` as the helper, which tells its number, then runs its program unless a
        /// stop came first.
        fn spawn(&self, command: &mut Command) -> io::Result<Started> {
            let theirs = self.theirs.as_raw_fd();
            // SAFETY: `tell` makes only calls that are safe between fork and exec, on a descriptor
            // that the child holds open, as the viewer does until the spawn returns.
            unsafe { command.pre_exec(move || tell(theirs)) };
            #[cfg(target_os = "linux")]
            let (child, scope) = easl_desktop::spawn_group_leader(command)?;
            #[cfg(not(target_os = "linux"))]
            let child = command.spawn()?;
            Ok(Started {
                child,
                #[cfg(target_os = "linux")]
                scope,
            })
        }
    }

    struct Started {
        child: Child,
        #[cfg(target_os = "linux")]
        scope: easl_desktop::LinuxProcessGroup,
    }

    impl Started {
        fn reap(mut self) -> bool {
            let Ok(status) = self.child.wait() else {
                return false;
            };
            #[cfg(target_os = "linux")]
            self.scope.reap_later();
            status.success()
        }
    }

    /// In the helper, before it runs its program: tells its number on `socket`, then goes on only
    /// if no stop has come on it. A stop may have heard the number by then, and may end its group
    /// as soon, so the helper then ends itself, unseen by the spawn, which would reap it at once:
    /// the thread that starts it reaps it, once nothing can end its group any more.
    fn tell(socket: RawFd) -> io::Result<()> {
        // SAFETY: plain calls, on what is alive for each.
        let number = unsafe { getpid() }.to_ne_bytes();
        let told = unsafe { fd_write(socket, number.as_ptr().cast(), number.len()) };
        if usize::try_from(told) != Ok(number.len()) {
            return Err(io::Error::last_os_error());
        }
        let mut stop = PollFd {
            fd: socket,
            events: POLLIN,
            revents: 0,
        };
        // SAFETY: `stop` is one pollfd, alive for the call; `_exit` ends the helper before it runs
        // anything, as it does too where the helper cannot tell whether a stop came.
        while unsafe { poll(&mut stop, 1, 0) } < 0 {
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                unsafe { _exit(1) }
            }
        }
        if stop.revents != 0 {
            unsafe { _exit(1) }
        }
        Ok(())
    }

    /// Ends the helper that is starting on the socket whose viewer's end is `socket` ([`Start`]):
    /// tells it to run nothing, should it not have looked yet, and ends its group if it has told
    /// its number, which is its own while it is the viewer's child, ended or not, yet to be reaped.
    /// One whose program could not run was reaped as its spawn failed: it is not ended, though it
    /// told its number, which the system hands to another only once it has handed out all others.
    pub(super) fn halt(socket: RawFd) {
        let mut number = [0; 4];
        // SAFETY: plain calls on `socket`, which the helper's `Start` holds open while anything may
        // call this: what opened the read or the write to the stop takes it back, under the lock
        // that the caller holds, before the `Start` goes.
        let read = unsafe {
            let _ = fd_write(socket, [1u8].as_ptr().cast(), 1);
            fd_read(socket, number.as_mut_ptr().cast(), number.len())
        };
        if usize::try_from(read) == Ok(number.len()) {
            let pid = c_int::from_ne_bytes(number);
            if unreaped(pid) {
                end(pid);
            }
        }
    }

    /// The text that `command` writes out for the read `id`, if it ends well. None if it cannot
    /// start, fails, or has not finished by `deadline` or when the read stops; or the read had
    /// stopped before it started, as once the viewer is closing.
    pub(super) fn text(
        reader: &Reader,
        id: u64,
        command: &[&str],
        deadline: Instant,
        canvas: bool,
    ) -> Option<String> {
        let (program, args) = command.split_first()?;
        // Counted before it starts, until it is reaped: the viewer's close waits for it.
        let helping = reader.admit(id)?;
        let start = Start::new()?;
        // Open to a stop before it starts, which ends it from the number that it tells, whatever
        // becomes of this thread meanwhile; and dropped, once the stop by its group has taken its
        // place below, before the socket closes.
        let starting = reader.open(id, Some(start.stop()))?;
        #[cfg(test)]
        reader.pause("starting");
        let spawned = start.spawn(
            helper(program, args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped()),
        );
        #[cfg(test)]
        reader.pause("started");
        let mut child = spawned.ok()?;
        // It leads its group, whose number is its own.
        let group = child.child.id() as i32;
        let open = reader.open(id, Some(Stop::Group(group)));
        drop(starting);
        let bytes = open
            .as_ref()
            .and_then(|_| drain(child.child.stdout.take()?, deadline, canvas));
        // A helper that has closed its output is about to end on its own; until it does, the read
        // may still stop, which ends the group.
        let ended = finish(group, bytes.is_some(), deadline);
        // Once this is dropped, the read can no longer end the group, and only then is the helper
        // reaped: while anything may end the group, its number is still the helper's own.
        drop(open);
        child.reap();
        drop(helping);
        // Text whole only past the deadline is too late: it is not made ready to paste.
        let bytes = bytes.filter(|_| ended && Instant::now() < deadline)?;
        String::from_utf8(bytes).ok()
    }

    /// Hands `text` to the helper `command`, which puts it on the clipboard and ends: whether it
    /// did by `deadline` ([`give`]).
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn write(writer: &Writer, command: &[&str], text: impl AsRef<[u8]>, deadline: Instant) -> bool {
        let Some((program, args)) = command.split_first() else {
            return false;
        };
        give(writer, &mut helper(program, args), text, deadline)
    }

    /// Hands `text` to the helper that `command` starts, which takes it on its input and ends:
    /// whether it did by `deadline`. One that does not take all of the text by then, has not
    /// ended, or fails, ends with all that it started, and is reaped, as does one that `writer`
    /// stops, though it is only starting; what one that ended well left behind to serve the
    /// clipboard, as `wl-copy` does, goes on. Once the viewer is closing, none starts.
    pub(super) fn give(
        writer: &Writer,
        command: &mut Command,
        text: impl AsRef<[u8]>,
        deadline: Instant,
    ) -> bool {
        let Some(start) = Start::new() else {
            return false;
        };
        // Open to a stop before it starts, as a read's helper is.
        let Some(starting) = writer.open(start.stop()) else {
            return false;
        };
        let Ok(mut child) = start.spawn(command.stdin(Stdio::piped())) else {
            return false;
        };
        let group = child.child.id() as i32;
        // Until this is dropped, which it is before the helper is reaped, a stop of the writer
        // ends the group; once the viewer is closing, the helper is fed nothing, and ends.
        let writing = writer.open(Stop::Group(group));
        drop(starting);
        let fed = writing.is_some()
            && child
                .child
                .stdin
                .take()
                .is_some_and(|stdin| feed(stdin, text.as_ref(), deadline));
        // A helper that has all of the text is about to end on its own.
        let well = finish(group, fed, deadline);
        drop(writing);
        child.reap() && well
    }

    /// Waits for the helper that leads the process group `group` to end, until `deadline` if it is
    /// `ending` on its own, else not at all: whether it ended well by then. An end that comes only
    /// past the deadline is too late, though it was well. Unless it ended well in time, the group
    /// ends, with all that the helper started. The helper, ended or not, is left to be reaped, so
    /// that the group's number is still its own meanwhile.
    pub(super) fn finish(group: i32, ending: bool, deadline: Instant) -> bool {
        // The helper's number is its group's.
        let well = ending && ended(group, deadline) == Some(true) && Instant::now() < deadline;
        if !well {
            end(group);
        }
        well
    }

    /// Whether the child `pid` ended well, with 0, once it has ended, by `deadline`: None if it
    /// has not by then. Its end wakes the wait, which takes no turns of its own meanwhile: a
    /// thread of its own waits for the child, which, ended or not, is left to be reaped. That
    /// thread ends once the child does, which the caller sees to if it has not by then.
    fn ended(pid: i32, deadline: Instant) -> Option<bool> {
        if let Some(well) = exited(pid, false) {
            return Some(well);
        }
        let end = Arc::new((Mutex::new(None), Condvar::new()));
        let ending = Arc::clone(&end);
        thread::Builder::new()
            .name("easl-helper-end".into())
            .spawn(move || {
                let (state, told) = &*ending;
                let well = exited(pid, true).unwrap_or(false);
                *state.lock().unwrap_or_else(PoisonError::into_inner) = Some(well);
                told.notify_all();
            })
            .ok()?;
        let (state, told) = &*end;
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(well) = *state {
                return Some(well);
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            state = told
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Whether the child `pid` has ended, and if so, whether it ended well, with 0, waiting for it
    /// to end if `wait`: it is left to be reaped. One that cannot be asked after counts as ended,
    /// not well.
    pub(super) fn exited(pid: i32, wait: bool) -> Option<bool> {
        let options = WEXITED | WNOWAIT | if wait { 0 } else { WNOHANG };
        loop {
            let mut info = SigInfo([0; 128]);
            // SAFETY: `info` is as long and as aligned as `siginfo_t` here, alive for the call,
            // and zeroed, so that `si_pid` stays 0 while the child runs.
            if unsafe { waitid(P_PID, pid as u32, &mut info, options) } < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Some(false);
            }
            let int = |at: usize| {
                let mut bytes = [0; 4];
                bytes.copy_from_slice(&info.0[at..at + 4]);
                c_int::from_ne_bytes(bytes)
            };
            return (int(SI_PID) != 0).then(|| int(SI_CODE) == CLD_EXITED && int(SI_STATUS) == 0);
        }
    }

    /// Whether `pid` is a child of the viewer's that is yet to be reaped, ended or not.
    fn unreaped(pid: i32) -> bool {
        loop {
            let mut info = SigInfo([0; 128]);
            let options = WEXITED | WNOHANG | WNOWAIT;
            // SAFETY: as in `exited`.
            if unsafe { waitid(P_PID, pid as u32, &mut info, options) } == 0 {
                return true;
            }
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return false;
            }
        }
    }

    /// Ends the process group `group`, and all in it.
    pub(super) fn end(group: i32) {
        // SAFETY: a plain call. `group` is a helper's, which leads it and is not reaped while
        // anything may call this.
        unsafe { kill(-group, SIGKILL) };
    }

    /// Waits until `fd` is ready for `events`, or has hung up or failed, which the next read or
    /// write tells. None if `deadline` passes first, or the wait fails.
    fn ready(fd: c_int, events: c_short, deadline: Instant) -> Option<()> {
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            // Rounded up, so that it does not wake before the deadline with nothing ready.
            let left = c_int::try_from(left.as_micros().div_ceil(1000)).unwrap_or(c_int::MAX);
            let mut ready = PollFd {
                fd,
                events,
                revents: 0,
            };
            // SAFETY: `ready` is one pollfd, alive for the call.
            if unsafe { poll(&mut ready, 1, left) } < 0
                && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
            {
                return None;
            }
            if ready.revents != 0 {
                return Some(());
            }
        }
    }

    /// All that `stdout` holds once every writer has closed it, read as it comes so that a full
    /// pipe never holds the helper up. None if a read fails or `deadline` passes first.
    fn drain(mut stdout: ChildStdout, deadline: Instant, canvas: bool) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut part = [0; 64 << 10];
        loop {
            ready(stdout.as_raw_fd(), POLLIN, deadline)?;
            match stdout.read(&mut part) {
                Ok(0) => return Some(bytes),
                Ok(read) if canvas && read > super::CANVAS_BYTES - bytes.len() => return None,
                Ok(read) => bytes.extend_from_slice(&part[..read]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }

    /// Writes all of `bytes` to `stdin`, then closes it: whether it could by `deadline`. A helper
    /// that leaves its pipe full holds the write no longer, nor one that stops reading.
    fn feed(mut stdin: ChildStdin, mut bytes: &[u8], deadline: Instant) -> bool {
        let fd = stdin.as_raw_fd();
        // SAFETY: plain calls, on the descriptor that `stdin` holds open.
        let flags = unsafe { fcntl(fd, F_GETFL) };
        if flags < 0 || unsafe { fcntl(fd, F_SETFL, flags | O_NONBLOCK) } < 0 {
            return false;
        }
        while !bytes.is_empty() {
            match stdin.write(bytes) {
                Ok(0) => return false,
                Ok(written) => bytes = &bytes[written..],
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if ready(fd, POLLOUT, deadline).is_none() {
                        return false;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        true
    }
}

/// Makes ready what a change of the clipboard puts there, with `prepare`, and finds where it goes,
/// with `find`, then makes the change, with `change`, only if `now` has not reached `cutoff` by
/// then: whether the change took. Nothing that may take long comes between the look at the time
/// and the change, so that a change begins only in time; once begun, nothing ends it.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn before<T, B>(
    cutoff: u64,
    now: impl FnOnce() -> u64,
    prepare: impl FnOnce() -> T,
    find: impl FnOnce() -> B,
    change: impl FnOnce(&B, &T) -> bool,
) -> bool {
    let (made, place) = (prepare(), find());
    now() < cutoff && change(&place, &made)
}

/// A write with AppKit's own calls, which put the text on the pasteboard as plain text alone,
/// whatever it starts with: `pbcopy` would publish text that starts as RTF or EPS does as that.
/// The calls run in a process of the viewer's own program, which the write starts as it would a
/// helper ([`helper::give`]), with the text on its input: AppKit raises an exception where it
/// cannot reach the pasteboard, which would end the viewer, were the calls its own, and ends only
/// that process, whose write then did not take. The process begins to change the pasteboard only
/// before its cutoff, [`MARGIN`] inside the write's time, by the clock that never stops while the
/// system runs, which the viewer's own time counts by too: past it, the process leaves the
/// pasteboard as it was. A change once begun runs to its end, which takes AppKit a moment; one
/// that has not ended by the write's time ends with the process, which may have emptied the
/// pasteboard by then.
#[cfg(target_os = "macos")]
mod pasteboard {
    use super::{Writer, before, helper};
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF};
    use objc2_foundation::NSString;
    use std::{
        env,
        ffi::c_uint,
        io::{self, Read as _},
        process::ExitCode,
        time::{Duration, Instant},
    };

    /// What the viewer starts its own program with to put a Copy's text on the pasteboard, before
    /// the cutoff, which follows it.
    const CHILD: &str = "--easl-pasteboard-write";
    /// How long before the write's time runs out the process begins no change of the pasteboard.
    const MARGIN: Duration = Duration::from_millis(200);
    /// The clock that never stops while the system runs, which `Instant` reads too.
    const CLOCK_UPTIME_RAW: c_uint = 8;
    unsafe extern "C" {
        fn clock_gettime_nsec_np(clock: c_uint) -> u64;
    }

    /// The system's time now, in nanoseconds since it started.
    fn uptime() -> u64 {
        // SAFETY: a plain call.
        unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }
    }

    /// Puts `text` on the general pasteboard, through a process of the viewer's own program, which
    /// `writer` stops as it would a helper: whether the pasteboard took it by `deadline`.
    pub(super) fn write(writer: &Writer, text: &str, deadline: Instant) -> bool {
        // Both clocks are read before the program is looked up, which takes time of its own that
        // would push the cutoff on the system's clock later by as much; the system's first, so
        // that a pause between the two can only bring the cutoff sooner.
        let up = uptime();
        let now = Instant::now();
        let Some(left) = deadline
            .checked_sub(MARGIN)
            .and_then(|cutoff| cutoff.checked_duration_since(now))
        else {
            return false;
        };
        let cutoff = up.saturating_add(u64::try_from(left.as_nanos()).unwrap_or(u64::MAX));
        let Ok(program) = env::current_exe() else {
            return false;
        };
        let mut command = helper::helper(program, &[CHILD, &cutoff.to_string()]);
        helper::give(writer, &mut command, text, deadline)
    }

    /// Puts the text on this process's input on the general pasteboard, if the viewer started the
    /// process to: whether the pasteboard took it, as the process ends. None if it did not.
    pub(super) fn child() -> Option<ExitCode> {
        let mut args = env::args_os().skip(1);
        if args.next()? != CHILD {
            return None;
        }
        let cutoff = args.next().and_then(|cutoff| cutoff.to_str()?.parse().ok());
        let mut text = String::new();
        let taken = cutoff.is_some_and(|cutoff| {
            io::stdin().read_to_string(&mut text).is_ok()
                // The process has no pool of its own to drain what AppKit autoreleases.
                && autoreleasepool(|_| {
                    before(
                        cutoff,
                        uptime,
                        || NSString::from_str(&text),
                        NSPasteboard::generalPasteboard,
                        |pasteboard, text| put(pasteboard, text),
                    )
                })
        });
        Some(if taken {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }

    /// The pasteboard's image: PNG, or the TIFF that AppKit programs put there.
    pub(super) fn image() -> Option<Vec<u8>> {
        autoreleasepool(|_| {
            let pasteboard = NSPasteboard::generalPasteboard();
            // SAFETY: AppKit's constants, which it never changes.
            let kinds = unsafe { [NSPasteboardTypePNG, NSPasteboardTypeTIFF] };
            kinds.into_iter().find_map(|kind| pasteboard.dataForType(kind))
                .filter(|data| data.length() <= super::IMAGE_BYTES)
                .map(|data| data.to_vec())
        })
    }

    /// Empties `pasteboard`, then puts `text` there as plain text: whether it took it.
    pub(super) fn put(pasteboard: &NSPasteboard, text: &NSString) -> bool {
        pasteboard.clearContents();
        // SAFETY: AppKit's constant, which it never changes.
        let plain = unsafe { NSPasteboardTypeString };
        pasteboard.setString_forType(text, plain)
    }
}

/// A read with Windows' own calls. Nothing ends Windows' wait on an owner that renders its text
/// only when asked for it: the read ends when that wait does, and its pastes stop waiting for it
/// sooner (see [`text`]).
#[cfg(windows)]
mod win32 {
    use super::{Read, Reader};
    use std::{
        ffi::c_void,
        ptr, slice, thread,
        time::{Duration, Instant},
    };

    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 2;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(owner: *mut c_void) -> i32;
        fn CreateWindowExW(
            ex_style: u32,
            class: *const u16,
            name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: *mut c_void,
            menu: *mut c_void,
            instance: *mut c_void,
            param: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(window: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn GetClipboardData(format: u32) -> *mut c_void;
        fn SetClipboardData(format: u32, memory: *mut c_void) -> *mut c_void;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalFree(memory: *mut c_void) -> *mut c_void;
        fn GlobalLock(memory: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(memory: *mut c_void) -> i32;
        fn GlobalSize(memory: *mut c_void) -> usize;
    }

    /// Puts `text` on the clipboard as Windows keeps text there ([`super::unicode_text`]): whether
    /// it did. The text goes into memory of its own first, so that nothing that fails there leaves
    /// the clipboard empty. Taking the clipboard needs a window to own it, one of this thread's own
    /// for the while, which shows nowhere and takes no messages: with none, Windows takes the
    /// clipboard from its owner but refuses the text. Another program may hold the clipboard open
    /// for a moment: the write tries again until `deadline`. It took only once the clipboard
    /// closes again.
    pub(super) fn write(text: &str, deadline: Instant) -> bool {
        let Some(words) = super::unicode_text(text) else {
            return false;
        };
        let class: Vec<u16> = "STATIC".encode_utf16().chain([0]).collect();
        // `HWND_MESSAGE`: a window only for messages.
        let messages = ptr::without_provenance_mut::<c_void>(-3isize as usize);
        // SAFETY: plain calls. The memory is as long as `words`, which fill it while it is locked,
        // and is freed when `memory` is dropped unless the clipboard took it; the window lives, on
        // this thread, until `_destroy` is dropped, and the clipboard is open on it until it closes
        // before that.
        unsafe {
            let memory = Memory(GlobalAlloc(GMEM_MOVEABLE, words.len() * 2));
            if memory.0.is_null() {
                return false;
            }
            let target = GlobalLock(memory.0).cast::<u16>();
            if target.is_null() {
                return false;
            }
            ptr::copy_nonoverlapping(words.as_ptr(), target, words.len());
            GlobalUnlock(memory.0);
            let owner = CreateWindowExW(
                0,
                class.as_ptr(),
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                messages,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            if owner.is_null() {
                return false;
            }
            let _destroy = Destroy(owner);
            while OpenClipboard(owner) == 0 {
                if Instant::now() >= deadline {
                    return false;
                }
                thread::sleep(Duration::from_millis(10));
            }
            // Opened only past the deadline, on a late try: the write is too late, and the
            // clipboard is let go as it was, not emptied.
            if Instant::now() >= deadline {
                CloseClipboard();
                return false;
            }
            // Taking the clipboard tells its owner, and waits for it.
            let taken =
                EmptyClipboard() != 0 && !SetClipboardData(CF_UNICODETEXT, memory.0).is_null();
            if taken {
                // The clipboard owns it now.
                std::mem::forget(memory);
            }
            CloseClipboard() != 0 && taken
        }
    }

    /// The clipboard's text for the read `id`. None if it has none, no paste wants it any more,
    /// or `deadline` passed already, while a write before it was on its way, or passes while
    /// another read, or another program, holds the clipboard open: the read tries again until
    /// then, as the write does, so that a paste asked for while a read before it waits for the
    /// owner to render its text reads once that one is done.
    pub(super) fn text(reader: &Reader, id: u64, deadline: Instant, canvas: bool) -> Option<String> {
        deadline.checked_duration_since(Instant::now())?;
        // There is nothing to stop, but no reason to wait if the pastes have gone.
        reader.open(id, None)?;
        // SAFETY: plain calls. The clipboard is open on this thread until `_close` is dropped, and
        // its text stays where `GlobalLock` puts it, `GlobalSize` bytes long, until it is unlocked.
        unsafe {
            while OpenClipboard(ptr::null_mut()) == 0 {
                if Instant::now() >= deadline || reader.with(id, Read::wanted) != Some(true) {
                    return None;
                }
                thread::sleep(Duration::from_millis(10));
            }
            let _close = Close;
            // Its owner may render it only now, while this waits.
            let data = GetClipboardData(CF_UNICODETEXT);
            // Text that its owner rendered only past the deadline is too late: it is not read.
            if data.is_null() || Instant::now() >= deadline {
                return None;
            }
            let words = GlobalLock(data).cast::<u16>();
            if words.is_null() {
                return None;
            }
            let words = slice::from_raw_parts(words, GlobalSize(data) / 2);
            let words = if canvas { &words[..words.len().min(super::CANVAS_BYTES + 1)] } else { words };
            // It ends at its first NUL, or with its memory.
            let end = words
                .iter()
                .position(|&word| word == 0)
                .unwrap_or(words.len());
            if canvas && end > super::CANVAS_BYTES {
                GlobalUnlock(data);
                return None;
            }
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

    /// Destroys the window that this thread made.
    struct Destroy(*mut c_void);

    impl Drop for Destroy {
        fn drop(&mut self) {
            // SAFETY: a plain call, on the thread that made the window.
            unsafe { DestroyWindow(self.0) };
        }
    }

    /// Memory that holds text for the clipboard, freed when dropped: the clipboard owns it once it
    /// takes it, and then it is not dropped.
    struct Memory(*mut c_void);

    impl Drop for Memory {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: a plain call, on memory that `GlobalAlloc` gave and no one else owns.
                unsafe { GlobalFree(self.0) };
            }
        }
    }
}

/// `text` as Windows keeps text on the clipboard, `CF_UNICODETEXT`: UTF-16, with each line break a
/// `\r\n`, and a NUL after it. None for text that holds a NUL, which would end it early there.
#[cfg(any(windows, test))]
fn unicode_text(text: &str) -> Option<Vec<u16>> {
    if text.contains('\0') {
        return None;
    }
    let mut words = Vec::with_capacity(text.len() + 1);
    let mut after_return = false;
    for c in text.chars() {
        if c == '\n' && !after_return {
            words.push(u16::from(b'\r'));
        }
        words.extend_from_slice(c.encode_utf16(&mut [0; 2]));
        after_return = c == '\r';
    }
    words.push(0);
    Some(words)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        fs,
        path::{Path, PathBuf},
        time::Instant,
    };
    #[cfg(target_os = "linux")]
    use std::{
        io::{Read as _, Write as _},
        os::{fd::AsRawFd, unix::net::UnixStream},
        process::Command,
    };
    #[cfg(target_os = "linux")]
    use x11rb::{
        NONE,
        protocol::xproto::{
            AtomEnum, CONVERT_SELECTION_REQUEST, GET_INPUT_FOCUS_REQUEST, GET_PROPERTY_REQUEST,
            GetInputFocusReply, GetPropertyReply, INTERN_ATOM_REQUEST, InputFocus, InternAtomReply,
            SELECTION_NOTIFY_EVENT, Screen, SelectionNotifyEvent, Setup,
        },
        reexports::x11rb_protocol::{parse_display::ParsedDisplay, xauth::Family},
        rust_connection::DefaultStream,
        x11_utils::Serialize as _,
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

    /// Whether the process `pid` is gone within a few seconds, once whoever reaps it has: what a
    /// helper started is no child of the test process, which leaves the reaping to another.
    fn gone(pid: i32) -> bool {
        let asked = Instant::now();
        while exists(pid) {
            if asked.elapsed() > Duration::from_secs(5) {
                return false;
            }
            thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// The numbers that helpers wrote to `path`, one a line, once there are `count` of them.
    fn numbers(path: &Path, count: usize) -> Vec<i32> {
        let asked = Instant::now();
        loop {
            let numbers: Vec<i32> = fs::read_to_string(path)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| line.trim().parse().ok())
                .collect();
            if numbers.len() >= count {
                return numbers;
            }
            assert!(
                asked.elapsed() < Duration::from_secs(20),
                "the helpers never started"
            );
            thread::sleep(Duration::from_millis(5));
        }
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

    /// A paste's own number, which no other paste of the tests has.
    fn paste() -> u64 {
        static PASTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        PASTES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    /// Whether the process `pid` has ended, if only to be reaped: what a stop's end of a helper
    /// does at once, though the thread that reaps it may come only later.
    #[cfg(target_os = "linux")]
    fn ended(pid: i32) -> bool {
        fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
            stat.rsplit_once(')')
                .is_none_or(|(_, rest)| rest.trim_start().starts_with('Z'))
        })
    }

    /// What a stand-in for a read or a write that nothing stops holds on, as a read holds on an
    /// X server that never answers, or a write on Windows' wait for the clipboard's owner: each
    /// that holds waits until the test lets one go.
    #[derive(Debug)]
    pub(super) struct Gate {
        held: Mutex<Held>,
        changed: Condvar,
    }

    #[derive(Debug)]
    struct Held {
        /// How many hold now.
        now: usize,
        /// How many have held, ever.
        ever: usize,
        /// How many held at once, at most.
        most: usize,
        /// How many the test let go that have yet to go.
        free: usize,
        /// The text that each that held put where the test sees it, in turn.
        texts: Vec<String>,
    }

    // Two stand-ins are the same only when they hold on the same gate.
    impl PartialEq for Gate {
        fn eq(&self, other: &Self) -> bool {
            std::ptr::eq(self, other)
        }
    }

    impl Eq for Gate {}

    impl Gate {
        const fn new() -> Self {
            Self {
                held: Mutex::new(Held {
                    now: 0,
                    ever: 0,
                    most: 0,
                    free: 0,
                    texts: Vec::new(),
                }),
                changed: Condvar::new(),
            }
        }

        fn lock(&self) -> MutexGuard<'_, Held> {
            self.held.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// Puts `text` where the test sees it, then holds until the test lets it go.
        pub(super) fn hold(&self, text: &str) {
            let mut held = self.lock();
            held.now += 1;
            held.ever += 1;
            held.most = held.most.max(held.now);
            held.texts.push(text.to_owned());
            self.changed.notify_all();
            while held.free == 0 {
                held = self
                    .changed
                    .wait(held)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            held.free -= 1;
            held.now -= 1;
        }

        /// Lets `count` of those that hold, or will, go.
        fn release(&self, count: usize) {
            self.lock().free += count;
            self.changed.notify_all();
        }

        /// Once `count` have held on it, ever: how many held on it at once, at most.
        fn held(&self, count: usize) -> usize {
            let asked = Instant::now();
            let mut held = self.lock();
            while held.ever < count {
                assert!(asked.elapsed() < Duration::from_secs(20), "nothing held");
                held = self
                    .changed
                    .wait_timeout(held, Duration::from_millis(10))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            held.most
        }
    }

    /// A stand-in for the clipboard on X11, as a read finds it: the window that owns it, which the
    /// test changes, how many times it changed owners, and that window's text. A paste takes up
    /// the count of changes at once, as the watch told it, unless the watch has told nothing
    /// (`unwatched`). The watch looks who owns it, then holds on `looked` until the test lets it
    /// go, as the system may hold up its thread before it hears; it finds the count of changes,
    /// as XFixes tells them. A read asks the owner for its text only while the clipboard has the
    /// owner that its look found, which holds it on `asked`, as an owner that has stopped does,
    /// till the test lets it go; then it brings what that owner held when it was asked.
    pub(super) struct Clipboard {
        owner: Mutex<(u32, u64, &'static str)>,
        unwatched: bool,
        looked: Gate,
        asked: Gate,
    }

    impl Clipboard {
        const fn new(window: u32, text: &'static str) -> Self {
            Self {
                owner: Mutex::new((window, 0, text)),
                unwatched: false,
                looked: Gate::new(),
                asked: Gate::new(),
            }
        }

        /// The clipboard as it is while the watch has told nothing: before it is set up, once its
        /// connection is lost, or where the X server has no XFixes.
        const fn unwatched(window: u32, text: &'static str) -> Self {
            let mut clipboard = Self::new(window, text);
            clipboard.unwatched = true;
            clipboard
        }

        /// The window `window` takes the clipboard, with `text`: also anew, should it own it.
        fn take(&self, window: u32, text: &'static str) {
            let mut owner = self.owner.lock().unwrap_or_else(PoisonError::into_inner);
            *owner = (window, owner.1 + 1, text);
        }

        /// Who owns the clipboard now, as a look finds it, and the text the owner has.
        fn owner(&self) -> (Owner, &'static str) {
            let (_, changes, text) = *self.owner.lock().unwrap_or_else(PoisonError::into_inner);
            (Owner::Counted { watch: 0, changes }, text)
        }

        /// Who owns the clipboard as the watch told it, as a paste is asked for.
        pub(super) fn told(&self) -> Option<Owner> {
            (!self.unwatched).then(|| self.owner().0)
        }

        /// Who owns the clipboard, as the watch looks.
        pub(super) fn look(&self) -> Owner {
            let (owner, text) = self.owner();
            self.looked.hold(text);
            owner
        }

        /// The read `id` of `reader`, as one on X11 reads.
        pub(super) fn read(&self, reader: &Reader, id: u64) -> Option<Pasted> {
            let (owner, text) = self.owner();
            if !reader.still(id, owner) {
                return None;
            }
            self.asked.hold(text);
            Some(Pasted::new(text.into()))
        }
    }

    // Each test has a reader of its own, so that tests at once do not take over each other's reads.

    /// A paste asks and goes on at once while the helper waits on the clipboard's owner; a paste
    /// asked for once that helper runs, which may have read the clipboard before it, starts a
    /// helper of its own; each brings the text made ready as a note takes it.
    #[test]
    fn pastes_wait_for_their_helper_off_the_thread_that_asks() {
        static OWN: Reader = Reader::new(Duration::from_secs(20), &WRITER);
        let (go, runs) = (scratch("go"), scratch("runs"));
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"dir="${TMPDIR:-/tmp}/easl-paste-$PPID"; echo $$ >> "$dir-runs"; i=0
            while [ ! -e "$dir-go" ] && [ $i -lt 2000 ]; do sleep 0.01; i=$((i + 1)); done
            printf 'one\r\ntwo'"#,
        ]);
        let first = OWN.read(1, paste(), source).0;
        numbers(&runs, 1);
        let second = OWN.read(1, paste(), source).0;
        numbers(&runs, 2);
        assert!(
            first.is_empty() && second.is_empty(),
            "a paste waited for the helper"
        );
        fs::write(&go, "").unwrap();
        assert_eq!(answer(first).as_deref(), Some("one\ntwo"));
        assert_eq!(answer(second).as_deref(), Some("one\ntwo"));
        assert_eq!(numbers(&runs, 2).len(), 2);
        let _ = (fs::remove_file(go), fs::remove_file(runs));
    }

    /// A helper that never finishes, though it filled its pipe first, ends when the read's time
    /// runs out, and is reaped before its paste hears that there is nothing.
    #[test]
    fn a_helper_that_never_finishes_ends_when_its_time_runs_out() {
        static OWN: Reader = Reader::new(Duration::from_secs(1), &WRITER);
        let pid = scratch("stalled");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"echo $$ > "${TMPDIR:-/tmp}/easl-paste-$PPID-stalled"
            head -c 1000000 /dev/zero; exec sleep 60"#,
        ]);
        let asked = Instant::now();
        assert_eq!(answer(OWN.read(2, paste(), source).0), None);
        let waited = asked.elapsed();
        assert!(
            (Duration::from_secs(1)..Duration::from_secs(10)).contains(&waited),
            "{waited:?}"
        );
        assert!(!exists(started(&pid)), "the helper outlived its read");
        assert!(OWN.lock().list.is_empty());
        let _ = fs::remove_file(pid);
    }

    /// A paste whose stretch of typing ends stops its helper at once, long before the read's time
    /// would run out.
    #[test]
    fn abandoning_a_paste_ends_its_helper_at_once() {
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITER);
        let pid = scratch("abandoned");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"echo $$ > "${TMPDIR:-/tmp}/easl-paste-$PPID-abandoned"; exec sleep 60"#,
        ]);
        let text = OWN.read(3, paste(), source).0;
        let stalled = started(&pid);
        let asked = Instant::now();
        OWN.abandon(3);
        assert_eq!(answer(text), None);
        while !OWN.lock().list.is_empty() {
            assert!(
                asked.elapsed() < Duration::from_secs(10),
                "the read outlived its paste"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!exists(stalled), "the helper outlived its paste");
        let _ = fs::remove_file(pid);
    }

    /// A helper that wrote its text and closed its output, but never ends, stops at once when its
    /// paste is abandoned, though its read waits only for it to end, long before the read's time
    /// would run out; its paste hears nothing.
    #[test]
    fn abandoning_a_paste_ends_a_helper_that_closed_its_output_but_never_ends() {
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITER);
        let pid = scratch("closed");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"printf text; exec >&-; echo $$ > "${TMPDIR:-/tmp}/easl-paste-$PPID-closed"
            exec sleep 60"#,
        ]);
        let text = OWN.read(17, paste(), source).0;
        let stalled = started(&pid);
        // Meanwhile the read hears its output end, and waits for the helper to end.
        thread::sleep(Duration::from_millis(200));
        let asked = Instant::now();
        OWN.abandon(17);
        assert_eq!(answer(text), None);
        while !OWN.lock().list.is_empty() {
            assert!(
                asked.elapsed() < Duration::from_secs(2),
                "the read waited on for its helper"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!exists(stalled), "the helper outlived its paste");
        let _ = fs::remove_file(pid);
    }

    /// Whether `ended` hears, as a close's barrier does once the helpers are reaped, within 20 s.
    fn reaped(ended: Receiver<()>) -> bool {
        smol::block_on(smol::future::or(
            async {
                let _ = ended.recv().await;
                true
            },
            async {
                smol::Timer::after(Duration::from_secs(20)).await;
                false
            },
        ))
    }

    /// As the review found it (r9 #17): the system holds up a read's thread just after it started
    /// its helper, before the thread can say how to end the helper's group, and the viewer
    /// closes. The helper ends at once all the same, within a frame, though the thread is still
    /// held up: its end never waits on that thread, which reaps it once it goes on, and only then
    /// does the close hear that the helpers are reaped. A paste after the close starts no helper.
    #[cfg(target_os = "linux")]
    #[test]
    fn closing_ends_a_helper_at_once_though_the_thread_that_started_it_is_held_up() {
        static GATE: Gate = Gate::new();
        static OWN: Reader = Reader::paused(Duration::from_secs(60), &WRITER, &GATE);
        let pid = scratch("closing-read");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"echo $$ > "${TMPDIR:-/tmp}/easl-paste-$PPID-closing-read"; exec sleep 60"#,
        ]);
        let text = OWN.read(40, paste(), source).0;
        GATE.held(1);
        GATE.release(1);
        GATE.held(2);
        assert_eq!(GATE.lock().texts, ["starting", "started"]);
        let helper = started(&pid);
        let closed = Instant::now();
        let barrier = OWN.lock().stop();
        while !ended(helper) {
            let took = closed.elapsed();
            assert!(
                took < Duration::from_millis(50),
                "the helper ran on {took:?} after the close while its thread was held up"
            );
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            barrier.try_recv().is_err(),
            "the close heard that a helper nobody reaped yet was reaped"
        );
        GATE.release(1);
        assert!(
            reaped(barrier),
            "the close never heard that the helper was reaped"
        );
        assert!(!exists(helper), "the helper was not reaped");
        assert_eq!(answer(text), None);
        let after = scratch("closing-read-after");
        let late = Source::Helper(&[
            "sh",
            "-c",
            r#"echo $$ > "${TMPDIR:-/tmp}/easl-paste-$PPID-closing-read-after""#,
        ]);
        assert_eq!(answer(OWN.read(41, paste(), late).0), None);
        thread::sleep(Duration::from_millis(200));
        assert!(!after.exists(), "a paste after the close started a helper");
        let _ = fs::remove_file(pid);
    }

    /// The system holds up a read's thread just before it starts its helper, and the viewer
    /// closes meanwhile: once the thread goes on, the helper starts, sees the stop, and ends
    /// before it runs its program; the thread reaps it, and the close hears so.
    #[test]
    fn a_helper_that_a_close_came_before_never_runs_its_program() {
        static GATE: Gate = Gate::new();
        static OWN: Reader = Reader::paused(Duration::from_secs(60), &WRITER, &GATE);
        let ran = scratch("closed-first");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"echo $$ > "${TMPDIR:-/tmp}/easl-paste-$PPID-closed-first"; exec sleep 60"#,
        ]);
        let text = OWN.read(42, paste(), source).0;
        GATE.held(1);
        let barrier = OWN.lock().stop();
        GATE.release(2);
        assert!(
            reaped(barrier),
            "the close never heard that the helper was reaped"
        );
        assert_eq!(answer(text), None);
        thread::sleep(Duration::from_millis(200));
        assert!(!ran.exists(), "the helper ran its program after the close");
    }

    /// As the review found it (r9 #1): a paste that its field let go, as typing over all of where
    /// it would land does, hears nothing at once. The read that it shared goes on for the paste
    /// that shares it, as the two that are asked for while a copy is on its way share the read
    /// that brings that copy's text; the one that a paste alone waited for stops, and its stalled
    /// helper ends, so that a paste after it, in the same stretch of typing, reads anew: what the
    /// clipboard holds now, never what the stalled owner would bring.
    #[test]
    fn a_paste_let_go_stops_the_read_that_it_alone_waits_for() {
        static WRITES: Writer = Writer::new(Duration::from_secs(60));
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITES);
        static COPY: Gate = Gate::new();
        let pid = scratch("let-go");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"pid="${TMPDIR:-/tmp}/easl-paste-$PPID-let-go"
            if [ -e "$pid" ]; then printf NEW; exit; fi; echo $$ > "$pid"; exec sleep 60"#,
        ]);
        let copied = WRITES.write(Sink::Hold(&COPY), "copied".into());
        COPY.held(1);
        let (old, other) = (paste(), paste());
        let old_text = OWN.read(18, old, source).0;
        let other_text = OWN.read(18, other, source).0;
        assert_eq!(OWN.lock().list.len(), 1, "the pastes did not share a read");
        OWN.forget(old);
        assert_eq!(answer(old_text), None, "a paste let go heard text");
        COPY.release(1);
        assert!(hear(copied));
        assert_eq!(
            answer(other_text).as_deref(),
            Some("copied"),
            "the read stopped though a paste shares it"
        );
        let alone = paste();
        let alone_text = OWN.read(18, alone, source).0;
        let stalled = started(&pid);
        let let_go = Instant::now();
        OWN.forget(alone);
        assert_eq!(answer(alone_text), None);
        assert!(gone(stalled), "the read that no paste wants went on");
        assert!(let_go.elapsed() < Duration::from_secs(2));
        assert_eq!(
            answer(OWN.read(18, paste(), source).0).as_deref(),
            Some("NEW")
        );
        // One let go twice, or that heard already, is no matter.
        OWN.forget(old);
        let _ = fs::remove_file(pid);
    }

    /// As the review found it (r9 #18): a change of the clipboard makes its text ready and finds
    /// the clipboard first, then looks at the time, and begins only before its cutoff; past it,
    /// nothing changes, and the write did not take.
    #[test]
    fn a_clipboard_change_begins_only_before_its_cutoff() {
        let steps = std::cell::RefCell::new(Vec::new());
        let change = |now: u64| {
            steps.borrow_mut().clear();
            let took = before(
                10,
                || {
                    steps.borrow_mut().push("now");
                    now
                },
                || steps.borrow_mut().push("prepare"),
                || steps.borrow_mut().push("find"),
                |_, _| {
                    steps.borrow_mut().push("change");
                    true
                },
            );
            (took, steps.borrow().clone())
        };
        assert_eq!(change(9), (true, vec!["prepare", "find", "now", "change"]));
        assert_eq!(change(10), (false, vec!["prepare", "find", "now"]));
        assert_eq!(change(u64::MAX), (false, vec!["prepare", "find", "now"]));
    }

    /// The process that puts a Copy's text on the pasteboard on macOS, which AppKit's exception
    /// ends where it cannot reach the pasteboard, ends alone: its write did not take, and the
    /// viewer goes on. A stand-in that aborts as an uncaught exception does shows it, after one
    /// that ends well.
    #[test]
    fn a_write_whose_process_aborts_did_not_take() {
        static WRITES: Writer = Writer::new(Duration::from_secs(20));
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut good = helper::helper("sh", &["-c", "cat > /dev/null"]);
        assert!(helper::give(&WRITES, &mut good, "text", deadline));
        let mut aborts = helper::helper("sh", &["-c", "cat > /dev/null; kill -ABRT $$"]);
        assert!(!helper::give(&WRITES, &mut aborts, "text", deadline));
    }

    /// A paste from a later stretch of typing ends the helper that an earlier one waits on, and
    /// reads again for itself.
    #[test]
    fn a_later_stretch_of_typing_ends_the_helper_and_reads_again() {
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITER);
        let pid = scratch("taken-over");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"pid="${TMPDIR:-/tmp}/easl-paste-$PPID-taken-over"
            if [ -e "$pid" ]; then printf later; exit; fi; echo $$ > "$pid"; exec sleep 60"#,
        ]);
        let early = OWN.read(4, paste(), source).0;
        let stalled = started(&pid);
        let later = OWN.read(5, paste(), source).0;
        assert_eq!(answer(early), None);
        assert_eq!(answer(later).as_deref(), Some("later"));
        assert!(gone(stalled), "the earlier helper outlived its read");
        let _ = fs::remove_file(pid);
    }

    /// A paste that gave up waiting, as each does when its read's time runs out, leaves its
    /// read to no one: a paste asked for after it in the same stretch of typing reads again, not
    /// the text that the read it outlasted would bring.
    #[test]
    fn a_paste_after_one_that_gave_up_reads_again() {
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITER);
        let pid = scratch("given-up");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"pid="${TMPDIR:-/tmp}/easl-paste-$PPID-given-up"
            if [ -e "$pid" ]; then printf fresh; exit; fi; echo $$ > "$pid"; exec sleep 60"#,
        ]);
        let given_up = OWN.read(9, paste(), source).0;
        let stalled = started(&pid);
        drop(given_up);
        assert_eq!(
            answer(OWN.read(9, paste(), source).0).as_deref(),
            Some("fresh")
        );
        assert!(gone(stalled), "the read that no one waited for went on");
        let _ = fs::remove_file(pid);
    }

    /// Waits until `reader` has `reads` reads in flight and `workers` workers.
    fn settled(reader: &Reader, reads: usize, workers: usize) {
        let asked = Instant::now();
        loop {
            {
                let now = reader.lock();
                if now.list.len() == reads && now.workers == workers {
                    return;
                }
            }
            assert!(
                asked.elapsed() < Duration::from_secs(20),
                "the reads never settled"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// A paste asked for after a copy reads anew, though the same window owns the clipboard, so
    /// that it reads what was copied, while the read that a paste before the copy waits for goes
    /// on, and brings that paste its own text; a paste asked for after it with no copy between,
    /// once the new read asked that owner, finds the same owner and shares the new read.
    #[test]
    fn a_paste_after_a_copy_reads_anew_and_the_read_before_it_goes_on() {
        static WRITES: Writer = Writer::new(Duration::from_secs(20));
        static CLIPBOARD: Clipboard = Clipboard::new(1, "before");
        static OWN: Reader = Reader::new(Duration::from_secs(20), &WRITES);
        let source = Source::Owned(&CLIPBOARD);
        CLIPBOARD.looked.release(3);
        let before = OWN.read(12, paste(), source).0;
        CLIPBOARD.asked.held(1);
        assert!(hear(WRITES.write(
            Sink::Helper(&["sh", "-c", "cat > /dev/null"]),
            "copied".into()
        )));
        CLIPBOARD.take(1, "copied");
        let after = OWN.read(12, paste(), source).0;
        CLIPBOARD.asked.held(2);
        let shared = OWN.read(12, paste(), source).0;
        CLIPBOARD.looked.held(3);
        settled(&OWN, 2, 2);
        CLIPBOARD.asked.release(2);
        assert_eq!(answer(before).as_deref(), Some("before"));
        assert_eq!(answer(after).as_deref(), Some("copied"));
        assert_eq!(answer(shared).as_deref(), Some("copied"));
        assert_eq!(CLIPBOARD.asked.lock().texts, ["before", "copied"]);
    }

    /// As a review of r11 found it: with nothing copied between them, a paste asked for once
    /// another window took the clipboard from an owner that has stopped, while the read of a paste
    /// before it still waits on that owner, shared that read, and brought the stopped owner's text
    /// twice. It reads anew, and brings the new owner's text, while the first read brings its own
    /// paste the stopped owner's text once that owner goes on: `OLD`, then `NEW`.
    #[test]
    fn a_paste_after_another_owner_took_the_clipboard_reads_anew() {
        static WRITES: Writer = Writer::new(Duration::from_secs(20));
        static CLIPBOARD: Clipboard = Clipboard::new(1, "OLD");
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITES);
        let source = Source::Owned(&CLIPBOARD);
        CLIPBOARD.looked.release(2);
        let old = OWN.read(50, paste(), source).0;
        CLIPBOARD.asked.held(1);
        CLIPBOARD.take(2, "NEW");
        let new = OWN.read(50, paste(), source).0;
        CLIPBOARD.asked.held(2);
        CLIPBOARD.asked.release(2);
        assert_eq!(answer(new).as_deref(), Some("NEW"));
        assert_eq!(answer(old).as_deref(), Some("OLD"));
        assert_eq!(CLIPBOARD.asked.lock().texts, ["OLD", "NEW"]);
    }

    /// As a review of r12 found it: a paste asked for once the window that owned the clipboard
    /// took it anew, for a text of its own, while the read of a paste before it still waited on
    /// that window, shared that read, as the X server still named the same window, and brought
    /// `OLD` twice. The watch counts each time a client takes the clipboard, also a window that
    /// owns it already: the paste reads anew, and brings `NEW`, while the first read brings its
    /// own paste `OLD`; a paste after it, with no change between, shares its read.
    #[test]
    fn a_paste_after_the_same_window_took_the_clipboard_anew_reads_anew() {
        static WRITES: Writer = Writer::new(Duration::from_secs(20));
        static CLIPBOARD: Clipboard = Clipboard::new(1, "OLD");
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITES);
        let source = Source::Owned(&CLIPBOARD);
        CLIPBOARD.looked.release(3);
        let old = OWN.read(54, paste(), source).0;
        CLIPBOARD.asked.held(1);
        CLIPBOARD.take(1, "NEW");
        let new = OWN.read(54, paste(), source).0;
        CLIPBOARD.asked.held(2);
        let again = OWN.read(54, paste(), source).0;
        CLIPBOARD.looked.held(3);
        settled(&OWN, 2, 2);
        CLIPBOARD.asked.release(2);
        assert_eq!(answer(old).as_deref(), Some("OLD"));
        assert_eq!(answer(new).as_deref(), Some("NEW"));
        assert_eq!(answer(again).as_deref(), Some("NEW"));
        assert_eq!(CLIPBOARD.asked.lock().texts, ["OLD", "NEW"]);
        settled(&OWN, 0, 0);
    }

    /// As a review of r13 found it: the watch was set up only after a paste was asked for, while
    /// another program took the clipboard, and the paste's look, which came only then, found the
    /// new owner and brought its text, `AFTER`. A paste is bound to the owner that the watch had
    /// told of as it was asked for: one whose look comes only after another took the clipboard,
    /// as while the watch's thread is held up, brings nothing, and asks no one; one whose look
    /// comes before brings `BEFORE`. Where the watch has told nothing, as before it is set up,
    /// once its connection is lost, or where the X server has no XFixes, a paste brings nothing,
    /// at once, and neither looks nor asks.
    #[test]
    fn a_paste_brings_only_what_the_owner_the_watch_told_of_as_it_was_asked_for_holds() {
        static WRITES: Writer = Writer::new(Duration::from_secs(20));
        static TAKEN: Clipboard = Clipboard::new(1, "BEFORE");
        static KEPT: Clipboard = Clipboard::new(1, "BEFORE");
        static UNWATCHED: Clipboard = Clipboard::unwatched(1, "BEFORE");
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITES);
        for (session, clipboard) in [(58, &TAKEN), (59, &KEPT)] {
            let source = Source::Owned(clipboard);
            let taken = std::ptr::eq(clipboard, &TAKEN);
            clipboard.asked.release(2);
            // The watch's thread is held up looking for an earlier paste's read.
            let earlier = OWN.read(session, paste(), source).0;
            clipboard.looked.held(1);
            let later = OWN.read(session, paste(), source).0;
            if taken {
                clipboard.take(2, "AFTER");
            }
            clipboard.looked.release(2);
            let brought = (!taken).then_some("BEFORE");
            assert_eq!(answer(later).as_deref(), brought, "taken: {taken}");
            assert_eq!(answer(earlier).as_deref(), brought, "taken: {taken}");
            let texts = clipboard.asked.lock().texts.clone();
            assert!(
                texts.iter().all(|text| text == "BEFORE") && texts.is_empty() == taken,
                "taken: {taken}, asked: {texts:?}"
            );
            settled(&OWN, 0, 0);
        }
        let (text, deadline) = OWN.read(60, paste(), Source::Owned(&UNWATCHED));
        assert!(deadline <= Instant::now());
        assert_eq!(answer(text), None);
        assert_eq!(
            UNWATCHED.looked.lock().ever,
            0,
            "a paste with nothing told looked"
        );
        assert_eq!(
            UNWATCHED.asked.lock().ever,
            0,
            "a paste with nothing told asked"
        );
        assert!(OWN.lock().list.is_empty());
    }

    /// As a review of r13 found it: a paste asked for while a Copy of `PAST` was on its way, as
    /// its read back waited, waited for every write, also a Copy of `FUTURE` asked for after the
    /// paste, then looked who owned the clipboard, and brought `FUTURE`. A paste asked for while a
    /// copy is on its way brings that copy's text once the clipboard took it, however the copies
    /// after it fare, and though they end before the paste's read comes to it, as while the
    /// watch's thread is held up; it neither looks who owns the clipboard nor asks it, and the
    /// pastes asked for while the same copy is on its way share its read. Without a copy after
    /// it, the same. A copy on its way that a later copy takes the place of never reaches the
    /// clipboard: a paste asked for while it waited brings nothing, never the later copy's text.
    #[test]
    fn a_paste_after_a_copy_on_its_way_brings_that_copy_whatever_copies_come_after() {
        static WRITES: Writer = Writer::new(Duration::from_secs(20));
        static COPY: Gate = Gate::new();
        static CLIPBOARD: Clipboard = Clipboard::new(1, "BEFORE");
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITES);
        let source = Source::Owned(&CLIPBOARD);
        // The watch's thread is held up, looking for a paste before the copies, till both end.
        let before = OWN.read(60, paste(), source).0;
        CLIPBOARD.looked.held(1);
        let past = WRITES.write(Sink::Hold(&COPY), "PAST".into());
        COPY.held(1);
        // The hold took the clipboard for `PAST`, and waits to read it back.
        CLIPBOARD.take(2, "PAST");
        let pasted = OWN.read(60, paste(), source).0;
        let shared = OWN.read(60, paste(), source).0;
        let future = WRITES.write(Sink::Hold(&COPY), "FUTURE".into());
        COPY.release(1);
        assert!(hear(past));
        COPY.held(2);
        CLIPBOARD.take(2, "FUTURE");
        COPY.release(1);
        assert!(hear(future));
        CLIPBOARD.looked.release(1);
        assert_eq!(answer(pasted).as_deref(), Some("PAST"));
        assert_eq!(answer(shared).as_deref(), Some("PAST"));
        // The paste before the copies found the owner before them, which no longer has it.
        assert_eq!(answer(before), None);
        let alone = WRITES.write(Sink::Hold(&COPY), "ALONE".into());
        COPY.held(3);
        let pasted = OWN.read(60, paste(), source).0;
        COPY.release(1);
        assert!(hear(alone));
        assert_eq!(answer(pasted).as_deref(), Some("ALONE"));
        let first = WRITES.write(Sink::Hold(&COPY), "FIRST".into());
        COPY.held(4);
        let taken_over = WRITES.write(Sink::Hold(&COPY), "QUEUED".into());
        let pasted = OWN.read(60, paste(), source).0;
        let last = WRITES.write(Sink::Hold(&COPY), "LAST".into());
        assert_eq!(answer(pasted), None);
        assert!(!hear(taken_over));
        COPY.release(2);
        assert!(hear(first));
        assert!(hear(last));
        assert_eq!(
            COPY.lock().texts,
            ["PAST", "FUTURE", "ALONE", "FIRST", "LAST"]
        );
        assert_eq!(
            CLIPBOARD.looked.lock().ever,
            1,
            "a paste after a copy looked"
        );
        assert_eq!(CLIPBOARD.asked.lock().ever, 0, "a paste after a copy asked");
        settled(&OWN, 0, 0);
    }

    #[test]
    fn a_paste_after_a_refused_cut_can_read_its_original_external_owner() {
        static WRITES: Writer = Writer::new(Duration::from_secs(20));
        static CLIPBOARD: Clipboard = Clipboard::new(1, "P");
        static OWN: Reader = Reader::new(Duration::from_secs(20), &WRITES);
        let (go, runs) = (scratch("refused-go"), scratch("refused-runs"));
        let sink = Sink::Helper(&[
            "sh",
            "-c",
            r#"dir="${TMPDIR:-/tmp}/easl-paste-$PPID"; echo $$ >> "$dir-refused-runs"; i=0
            while [ ! -e "$dir-refused-go" ] && [ $i -lt 2000 ]; do sleep 0.01; i=$((i + 1)); done
            exit 1"#,
        ]);
        for (run, takeover) in [(1, false), (2, true)] {
            let cut = WRITES.write(sink, "cut".into());
            numbers(&runs, run);
            let pasted = OWN.read(63, paste(), Source::Owned(&CLIPBOARD)).0;
            if takeover {
                CLIPBOARD.take(2, "AFTER");
            }
            CLIPBOARD.looked.release(1);
            CLIPBOARD.asked.release(1);
            fs::write(&go, "").unwrap();
            assert!(!hear(cut));
            assert_eq!(answer(pasted).as_deref(), (!takeover).then_some("P"));
            fs::remove_file(&go).unwrap();
        }
        fs::remove_file(runs).unwrap();
    }

    /// Pastes asked for one after another against an owner that has stopped, with neither a copy
    /// nor another owner between them, share the first one's read, which alone asks that owner:
    /// each later paste's look finds the same owner, hands the paste over and ends, so that one
    /// read and one worker serve them all. Pastes asked for while the watch is held up looking for
    /// another share the read that has yet to look, as it is; a read whose look is held up serves
    /// no paste of its own, nor makes any read give way, meanwhile. A copy that takes the
    /// clipboard before that read looks came after its pastes: they bring nothing, never what was
    /// copied, while a paste after the copy reads anew, and brings it. A paste let go of once it
    /// shares the first read hears nothing, and the rest the text that their read's owner had.
    #[test]
    fn pastes_against_one_stopped_owner_share_one_read_and_one_worker() {
        static WRITES: Writer = Writer::new(Duration::from_secs(20));
        static CLIPBOARD: Clipboard = Clipboard::new(1, "OLD");
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITES);
        let source = Source::Owned(&CLIPBOARD);
        let mut pastes = Vec::new();
        let mut ask = || {
            let id = paste();
            pastes.push((id, OWN.read(52, id, source).0));
        };
        CLIPBOARD.looked.release(1);
        ask();
        CLIPBOARD.asked.held(1);
        ask();
        CLIPBOARD.looked.held(2);
        ask();
        ask();
        assert!(hear(WRITES.write(
            Sink::Helper(&["sh", "-c", "cat > /dev/null"]),
            "copied".into()
        )));
        CLIPBOARD.take(1, "copied");
        ask();
        {
            let reads = OWN.lock();
            assert_eq!(reads.workers, 1);
            let seen: Vec<_> = reads
                .list
                .iter()
                .map(|read| (read.seen, read.taken, read.waiting.len()))
                .collect();
            let first = Seen::Owner(Owner::Counted {
                watch: 0,
                changes: 0,
            });
            assert_eq!(
                seen,
                [
                    (first, true, 1),
                    (Seen::Unknown, true, 1),
                    (Seen::Yet, false, 2),
                    (Seen::Yet, false, 1)
                ]
            );
        }
        CLIPBOARD.looked.release(3);
        settled(&OWN, 2, 2);
        {
            let reads = OWN.lock();
            assert_eq!(reads.list[0].waiting.len(), 2);
            assert_eq!(reads.list[1].waiting.len(), 1);
        }
        let (let_go, forgotten) = pastes.remove(1);
        OWN.forget(let_go);
        assert_eq!(answer(forgotten), None);
        CLIPBOARD.asked.release(2);
        let brought: Vec<_> = pastes.into_iter().map(|(_, text)| answer(text)).collect();
        let owned = |text: &str| Some(text.to_owned());
        assert_eq!(brought, [owned("OLD"), None, None, owned("copied")]);
        assert_eq!(CLIPBOARD.asked.lock().texts, ["OLD", "copied"]);
        settled(&OWN, 0, 0);
    }

    /// Reads that wait on owners that have stopped, each of which took the clipboard from the one
    /// before, hold all [`READS`] workers; a paste after them, with the same owner as the last,
    /// looks at once, on the watch's thread, though no worker comes free, and shares the last
    /// one's read: none gives way, and each brings its pastes its owner's text.
    #[test]
    fn a_paste_past_reads_that_hold_every_worker_looks_at_once_and_shares_the_last() {
        static WRITES: Writer = Writer::new(Duration::from_secs(20));
        static CLIPBOARD: Clipboard = Clipboard::new(0, "");
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITES);
        const TEXTS: [&str; READS] = ["1", "2", "3", "4"];
        let source = Source::Owned(&CLIPBOARD);
        CLIPBOARD.looked.release(READS + 1);
        let mut pastes = Vec::new();
        for (owner, text) in (1..).zip(TEXTS) {
            CLIPBOARD.take(owner, text);
            pastes.push(OWN.read(53, paste(), source).0);
            CLIPBOARD.asked.held(pastes.len());
        }
        let last = OWN.read(53, paste(), source).0;
        CLIPBOARD.looked.held(READS + 1);
        settled(&OWN, READS, READS);
        {
            let reads = OWN.lock();
            assert!(
                reads.list.iter().all(|read| !read.waiting.is_empty()),
                "a read gave way"
            );
            assert_eq!(reads.list[READS - 1].waiting.len(), 2);
        }
        CLIPBOARD.asked.release(READS);
        for (paste, text) in pastes.into_iter().zip(TEXTS) {
            assert_eq!(answer(paste).as_deref(), Some(text));
        }
        assert_eq!(answer(last).as_deref(), Some("4"));
        settled(&OWN, 0, 0);
    }

    /// As a review of r12 found it: with four reads waiting on four owners that had stopped,
    /// which held every worker, a paste after a fifth owner took the clipboard waited for a worker
    /// to look who owned it, which none did till the four answered; by then a sixth owner had
    /// taken the clipboard, and the paste brought its text, which the clipboard took only after
    /// the paste was asked for. The paste looks at once, on the watch's thread, finds the fifth
    /// owner, and as the reads that serve pastes are at their bound, the oldest gives way at once,
    /// its paste bringing nothing. Its read asks only while the clipboard has the owner that it
    /// found: as the sixth took it before a worker came free, it brings nothing, never `SIXTH`;
    /// had a worker come free in time, it would have brought `FIFTH`.
    #[test]
    fn a_paste_past_reads_that_hold_every_worker_never_brings_a_later_owners_text() {
        static WRITES: Writer = Writer::new(Duration::from_secs(20));
        static LATE: Clipboard = Clipboard::new(0, "");
        static IN_TIME: Clipboard = Clipboard::new(0, "");
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITES);
        const TEXTS: [&str; READS] = ["1", "2", "3", "4"];
        for (session, clipboard) in [(56, &LATE), (57, &IN_TIME)] {
            let source = Source::Owned(clipboard);
            clipboard.looked.release(READS + 1);
            let mut pastes = Vec::new();
            for (owner, text) in (1..).zip(TEXTS) {
                clipboard.take(owner, text);
                pastes.push(OWN.read(session, paste(), source).0);
                clipboard.asked.held(pastes.len());
            }
            clipboard.take(5, "FIFTH");
            let fifth = OWN.read(session, paste(), source).0;
            clipboard.looked.held(READS + 1);
            let mut pastes = pastes.into_iter();
            // The oldest gave way at once, though its worker is still held.
            assert_eq!(answer(pastes.next().unwrap()), None);
            {
                let reads = OWN.lock();
                assert_eq!(reads.workers, READS);
                let last = reads.list.last().unwrap();
                assert!(
                    last.serves() && !last.taken,
                    "the fifth read has no worker yet"
                );
            }
            let in_time = std::ptr::eq(clipboard, &IN_TIME);
            if in_time {
                // A worker comes free, and asks the fifth owner, which holds on.
                clipboard.asked.release(1);
                clipboard.asked.held(READS + 1);
            }
            clipboard.take(6, "SIXTH");
            clipboard.asked.release(READS + 1);
            for (paste, text) in pastes.zip(&TEXTS[1..]) {
                assert_eq!(answer(paste).as_deref(), Some(*text));
            }
            let brought = answer(fifth);
            assert_eq!(brought.as_deref(), in_time.then_some("FIFTH"));
            let texts = clipboard.asked.lock().texts.clone();
            assert!(!texts.iter().any(|text| text == "SIXTH"), "{texts:?}");
            settled(&OWN, 0, 0);
        }
    }

    /// Reads that copies split go on side by side, each with a helper of its own, up to
    /// [`READS`]: one more, and the oldest gives way, its paste brings nothing, and its helper
    /// ends, while the rest wait on, and the oldest's worker serves the new read; once their
    /// stretch of typing ends, they all stop, and their workers end.
    #[test]
    fn reads_that_copies_split_go_on_side_by_side_up_to_a_bound() {
        static WRITES: Writer = Writer::new(Duration::from_secs(20));
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITES);
        let runs = scratch("bounded-runs");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"echo $$ >> "${TMPDIR:-/tmp}/easl-paste-$PPID-bounded-runs"; exec sleep 60"#,
        ]);
        let mut pastes = Vec::new();
        for read in 1..=READS + 1 {
            if read > 1 {
                assert!(hear(WRITES.write(
                    Sink::Helper(&["sh", "-c", "cat > /dev/null"]),
                    "copied".into()
                )));
            }
            pastes.push(OWN.read(13, paste(), source).0);
            numbers(&runs, read);
        }
        let helpers = numbers(&runs, READS + 1);
        assert_eq!(OWN.lock().workers, READS);
        let mut pastes = pastes.into_iter();
        assert_eq!(answer(pastes.next().unwrap()), None);
        assert!(gone(helpers[0]), "the oldest read's helper went on");
        let rest: Vec<_> = pastes.collect();
        assert!(rest.iter().all(Receiver::is_empty));
        assert!(helpers[1..].iter().all(|&helper| exists(helper)));
        OWN.abandon(13);
        for paste in rest {
            assert_eq!(answer(paste), None);
        }
        assert!(helpers.iter().all(|&helper| gone(helper)));
        let ended = Instant::now();
        while OWN.lock().workers != 0 {
            assert!(
                ended.elapsed() < Duration::from_secs(10),
                "a worker outlived its reads"
            );
            thread::sleep(Duration::from_millis(5));
        }
        let _ = fs::remove_file(runs);
    }

    /// Reads that nothing stops hold their workers, but no more than [`READS`] workers live,
    /// however many such reads there are: a read past them waits for one to come free, a paste
    /// that joins it keeps its time, and the first worker that comes free serves it; the workers
    /// end with their reads.
    #[test]
    fn reads_that_nothing_stops_hold_no_more_threads_than_the_bound() {
        static OWN: Reader = Reader::new(Duration::from_secs(60), &WRITER);
        static STALL: Gate = Gate::new();
        let source = Source::Stall(&STALL);
        // Each from a later stretch of typing, which stops the read before it, though its worker
        // stays held.
        let mut stopped = Vec::new();
        for read in 1..=READS {
            stopped.push(OWN.read(20 + read as u64, paste(), source).0);
            STALL.held(read);
        }
        let last = 21 + READS as u64;
        let (waiting, deadline) = OWN.read(last, paste(), source);
        let (joined, joined_deadline) = OWN.read(last, paste(), source);
        assert_eq!(joined_deadline, deadline);
        for paste in stopped {
            assert_eq!(answer(paste), None);
        }
        {
            let reads = OWN.lock();
            assert_eq!(reads.workers, READS);
            assert!(
                reads
                    .list
                    .iter()
                    .any(|read| read.session == last && !read.taken),
                "a read past the bound found a worker"
            );
        }
        STALL.release(1);
        assert_eq!(STALL.held(READS + 1), READS);
        assert_eq!(OWN.lock().workers, READS);
        STALL.release(READS);
        assert_eq!(answer(waiting).as_deref(), Some("stalled"));
        assert_eq!(answer(joined).as_deref(), Some("stalled"));
        let asked = Instant::now();
        while OWN.lock().workers != 0 || !OWN.lock().list.is_empty() {
            assert!(
                asked.elapsed() < Duration::from_secs(10),
                "a worker outlived its reads"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// A paste that shares a read waits only as long as the read's time, which runs from when its
    /// first paste was asked for, as one asked for while the read waits for a write that never
    /// ends does; and a read that waits for such a write stops at once when its stretch of typing
    /// ends.
    #[test]
    fn a_read_keeps_the_time_of_its_first_paste_and_stops_at_once_when_abandoned() {
        static WRITES: Writer = Writer::new(Duration::from_secs(60));
        static OWN: Reader = Reader::new(Duration::from_secs(1), &WRITES);
        static LONG: Reader = Reader::new(Duration::from_secs(60), &WRITES);
        let pid = scratch("hung-write");
        let hung = Sink::Helper(&[
            "sh",
            "-c",
            r#"echo $$ > "${TMPDIR:-/tmp}/easl-paste-$PPID-hung-write"; exec sleep 60"#,
        ]);
        let copied = WRITES.write(hung, "x".into());
        let writing = started(&pid);
        let stalled = Source::Helper(&["sh", "-c", "exec sleep 60"]);
        let asked = Instant::now();
        let (first, deadline) = OWN.read(14, paste(), stalled);
        thread::sleep(Duration::from_millis(600));
        let joined = Instant::now();
        let (joining, joined_deadline) = OWN.read(14, paste(), stalled);
        assert_eq!(joined_deadline, deadline);
        assert_eq!(answer(joining), None);
        let waited = joined.elapsed();
        assert!(waited < Duration::from_millis(950), "{waited:?}");
        assert_eq!(answer(first), None);
        assert!(asked.elapsed() >= Duration::from_secs(1));
        let paste = LONG
            .read(15, paste(), Source::Helper(&["sh", "-c", "printf late"]))
            .0;
        thread::sleep(Duration::from_millis(100));
        let abandoned = Instant::now();
        LONG.abandon(15);
        assert_eq!(answer(paste), None);
        while !LONG.lock().list.is_empty() {
            assert!(
                abandoned.elapsed() < Duration::from_secs(2),
                "the read went on waiting for the write"
            );
            thread::sleep(Duration::from_millis(5));
        }
        helper::end(writing);
        assert!(!hear(copied));
        let _ = fs::remove_file(pid);
    }

    /// What a helper started ends with it when its read or write fails, though the helper ended
    /// first and something it started holds its output open, but what a write's helper that ended
    /// well left behind to serve the clipboard goes on.
    #[test]
    fn what_a_failed_helper_started_ends_with_it_but_a_good_write_leaves_its_server() {
        static OWN_READS: Reader = Reader::new(Duration::from_secs(1), &WRITER);
        static OWN: Writer = Writer::new(Duration::from_secs(5));
        let held = scratch("held-open");
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"sleep 60 & echo $! > "${TMPDIR:-/tmp}/easl-paste-$PPID-held-open"; printf partial"#,
        ]);
        assert_eq!(answer(OWN_READS.read(16, paste(), source).0), None);
        assert!(
            gone(started(&held)),
            "what the read's helper started went on"
        );
        let failed = scratch("failed-write");
        let failing = Sink::Helper(&[
            "sh",
            "-c",
            r#"sleep 60 < /dev/null > /dev/null 2>&1 &
            echo $! > "${TMPDIR:-/tmp}/easl-paste-$PPID-failed-write"; cat > /dev/null; exit 1"#,
        ]);
        assert!(!hear(OWN.write(failing, "x".into())));
        assert!(
            gone(started(&failed)),
            "what the failed write started went on"
        );
        let served = scratch("served");
        let serving = Sink::Helper(&[
            "sh",
            "-c",
            r#"sleep 60 < /dev/null > /dev/null 2>&1 &
            echo $! > "${TMPDIR:-/tmp}/easl-paste-$PPID-served"; cat > /dev/null"#,
        ]);
        assert!(hear(OWN.write(serving, "x".into())));
        let server = started(&served);
        thread::sleep(Duration::from_millis(100));
        assert!(exists(server), "the good write's server ended");
        // SAFETY: a plain call, on the server that this test's helper started.
        unsafe { helper::kill(server, 9) };
        let _ = (
            fs::remove_file(held),
            fs::remove_file(failed),
            fs::remove_file(served),
        );
    }

    /// A helper that cannot start, or fails, brings nothing; a text longer than a pipe holds
    /// arrives whole.
    #[test]
    fn a_missing_or_failing_helper_brings_nothing_and_a_long_text_arrives_whole() {
        static OWN: Reader = Reader::new(Duration::from_secs(20), &WRITER);
        let missing = Source::Helper(&["/nonexistent/easl-paste-helper"]);
        assert_eq!(answer(OWN.read(6, paste(), missing).0), None);
        let failing = Source::Helper(&["sh", "-c", "printf partial; exit 1"]);
        assert_eq!(answer(OWN.read(7, paste(), failing).0), None);
        let long = Source::Helper(&["sh", "-c", r"head -c 1000000 /dev/zero | tr '\0' a"]);
        let long = answer(OWN.read(8, paste(), long).0).expect("the long text arrived");
        assert!(long.len() == 1_000_000 && long.bytes().all(|byte| byte == b'a'));
    }

    /// Whether the clipboard took a write's text, as the write hears it, waiting no longer than a
    /// broken write would take.
    fn hear(heard: Receiver<bool>) -> bool {
        smol::block_on(smol::future::or(
            async { Some(heard.recv().await.unwrap_or(false)) },
            async {
                smol::Timer::after(Duration::from_secs(20)).await;
                None
            },
        ))
        .expect("the write heard nothing")
    }

    /// Copies made while a write is on its way wait in one place: the last of them is written
    /// next, once, and each one it takes the place of hears at once that the clipboard never took
    /// its text, so that a Cut's text comes back, not what a later write does. No copy waits for a
    /// helper, and the writer's thread ends with its writes.
    #[test]
    fn copies_made_while_a_write_is_on_its_way_wait_in_one_place_and_the_last_goes_next() {
        static OWN: Writer = Writer::new(Duration::from_secs(20));
        let written = scratch("written");
        let sink = Sink::Helper(&[
            "sh",
            "-c",
            r#"{ cat; echo; } >> "${TMPDIR:-/tmp}/easl-paste-$PPID-written"; sleep 0.3"#,
        ]);
        let asked = Instant::now();
        let first = OWN.write(sink, "one".into());
        assert!(asked.elapsed() < Duration::from_millis(250), "a copy waited");
        // Once the first write's helper has its text, the next copies wait for it to end.
        while fs::read_to_string(&written).unwrap_or_default() != "one\n" {
            assert!(asked.elapsed() < Duration::from_secs(20), "no first write");
            thread::sleep(Duration::from_millis(5));
        }
        // The helper's own start does not count: a copy that waited for its end would take 300 ms.
        let asked = Instant::now();
        let [two, three, four, five] =
            ["two", "three", "four", "five"].map(|text| OWN.write(sink, text.into()));
        assert!(
            asked.elapsed() < Duration::from_millis(250),
            "a copy waited"
        );
        for taken_over in [two, three, four] {
            assert_eq!(taken_over.try_recv(), Ok(false));
        }
        assert!(hear(first));
        assert!(hear(five));
        assert_eq!(fs::read_to_string(&written).unwrap(), "one\nfive\n");
        let heard = Instant::now();
        while OWN.lock().busy {
            assert!(
                heard.elapsed() < Duration::from_secs(10),
                "the writer's thread outlived its writes"
            );
            thread::sleep(Duration::from_millis(5));
        }
        let _ = fs::remove_file(written);
    }

    /// A helper that leaves the text unread, which fills its pipe, or reads it all but never
    /// ends, ends with what it started once the write's time runs out, and is reaped before the
    /// copy hears that the clipboard did not take its text.
    #[test]
    fn a_stalled_helper_ends_when_its_write_runs_out_of_time() {
        static OWN: Writer = Writer::new(Duration::from_secs(1));
        let unread = Sink::Helper(&[
            "sh",
            "-c",
            r#"echo $$ > "${TMPDIR:-/tmp}/easl-paste-$PPID-unread"; exec sleep 60"#,
        ]);
        let unended = Sink::Helper(&[
            "sh",
            "-c",
            r#"echo $$ > "${TMPDIR:-/tmp}/easl-paste-$PPID-unended"
            cat > /dev/null; exec sleep 60"#,
        ]);
        for (name, sink) in [("unread", unread), ("unended", unended)] {
            let pid = scratch(name);
            let asked = Instant::now();
            let heard = OWN.write(sink, "x".repeat(1 << 20));
            // Half the write's time: a copy that waited for the helper would take all of it.
            assert!(
                asked.elapsed() < Duration::from_millis(500),
                "{name}: the copy waited"
            );
            assert!(!hear(heard), "{name}: the clipboard took the text");
            let waited = asked.elapsed();
            assert!(
                (Duration::from_secs(1)..Duration::from_secs(10)).contains(&waited),
                "{name}: {waited:?}"
            );
            assert!(
                !exists(started(&pid)),
                "{name}: the helper outlived its write"
            );
            let _ = fs::remove_file(pid);
        }
    }

    /// A Cut's text reaches the clipboard only in its turn: while the write before it is on its
    /// way, which took the clipboard for its own text but has yet to hear it back, as the read
    /// back of a clipboard whose owner never answers waits, the Cut puts nothing there; and once
    /// its own time has run out while it waited, it never does, and hears that the clipboard did
    /// not take its text. A copy after that, in its time, is written.
    #[test]
    fn a_copy_waits_for_its_turn_and_one_past_its_time_is_never_written() {
        static OWN: Writer = Writer::new(Duration::from_secs(1));
        static HOLD: Gate = Gate::new();
        let held = OWN.write(Sink::Hold(&HOLD), "held".into());
        HOLD.held(1);
        let expired = OWN.write(Sink::Hold(&HOLD), "expired".into());
        thread::sleep(Duration::from_millis(300));
        assert_eq!(
            HOLD.lock().texts,
            ["held"],
            "a cut reached the clipboard before its turn"
        );
        thread::sleep(Duration::from_millis(1000));
        // Enough for both: were the copy past its time written, it would go through at once.
        HOLD.release(2);
        assert!(hear(held));
        assert!(!hear(expired), "the clipboard took a copy past its time");
        assert_eq!(
            HOLD.lock().texts,
            ["held"],
            "a copy past its time reached the clipboard"
        );
        let written = scratch("in-time");
        let sink = Sink::Helper(&[
            "sh",
            "-c",
            r#"cat > "${TMPDIR:-/tmp}/easl-paste-$PPID-in-time""#,
        ]);
        assert!(hear(OWN.write(sink, "in time".into())));
        assert_eq!(fs::read_to_string(&written).unwrap(), "in time");
        let _ = fs::remove_file(written);
    }

    /// A read whose owner hands its text over only once the read's time has run out brings its
    /// pastes nothing, though the text came whole: they gave up on it. The same read in time
    /// brings the text.
    #[test]
    fn a_read_whose_text_comes_only_past_its_time_brings_nothing() {
        static OWN: Reader = Reader::new(Duration::from_millis(300), &WRITER);
        static LATE: Gate = Gate::new();
        let (text, deadline) = OWN.read(30, paste(), Source::Stall(&LATE));
        LATE.held(1);
        thread::sleep(
            deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(100),
        );
        LATE.release(1);
        assert_eq!(answer(text), None, "a read past its time brought its text");
        let (text, _) = OWN.read(31, paste(), Source::Stall(&LATE));
        LATE.held(2);
        LATE.release(1);
        assert_eq!(answer(text).as_deref(), Some("stalled"));
    }

    /// A helper that ended well, but whose end is heard only once its time has run out, did not
    /// end well, as the read or the write that waits for it hears; one heard in time did.
    #[test]
    fn a_helper_that_ended_well_only_past_its_time_did_not_end_well() {
        use std::os::unix::process::CommandExt as _;

        for late in [true, false] {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", "exit 0"]).process_group(0);
            #[cfg(target_os = "linux")]
            let (mut child, _scope) = easl_desktop::spawn_group_leader(&mut command).unwrap();
            #[cfg(not(target_os = "linux"))]
            let mut child = command.spawn().unwrap();
            let pid = child.id() as i32;
            // It has ended, and is yet to be reaped.
            assert_eq!(helper::exited(pid, true), Some(true));
            let deadline = if late {
                Instant::now()
            } else {
                Instant::now() + Duration::from_secs(20)
            };
            assert_eq!(helper::finish(pid, true, deadline), !late, "late: {late}");
            child.wait().unwrap();
        }
    }

    /// As the viewer closes, the write on its way ends at once, though its helper never would,
    /// with all that the helper started, and the helper is reaped before the writer's thread ends,
    /// which the close hears; the copy that waited behind it hears that the clipboard did not
    /// take its text, and no copy after the close starts a helper. What a write that ended well
    /// before the close left behind to serve the clipboard goes on.
    #[test]
    fn closing_ends_and_reaps_the_write_on_its_way_but_keeps_a_good_writes_server() {
        static OWN: Writer = Writer::new(Duration::from_secs(60));
        let served = scratch("closing-served");
        let serving = Sink::Helper(&[
            "sh",
            "-c",
            r#"sleep 60 < /dev/null > /dev/null 2>&1 &
            echo $! > "${TMPDIR:-/tmp}/easl-paste-$PPID-closing-served"; cat > /dev/null"#,
        ]);
        assert!(hear(OWN.write(serving, "x".into())));
        let server = started(&served);
        let hung = scratch("closing-hung");
        let stalled = Sink::Helper(&[
            "sh",
            "-c",
            r#"sleep 60 < /dev/null > /dev/null 2>&1 &
            { echo $$; echo $!; } > "${TMPDIR:-/tmp}/easl-paste-$PPID-closing-hung"
            cat > /dev/null; exec sleep 60"#,
        ]);
        let on_its_way = OWN.write(stalled, "y".into());
        let pids = numbers(&hung, 2);
        let waiting = OWN.write(stalled, "z".into());
        let asked = Instant::now();
        let ended = OWN.stop();
        assert!(
            smol::block_on(smol::future::or(
                async {
                    let _ = ended.recv().await;
                    true
                },
                async {
                    smol::Timer::after(Duration::from_secs(20)).await;
                    false
                },
            )),
            "the writer's thread outlived the close"
        );
        let waited = asked.elapsed();
        assert!(waited < Duration::from_secs(2), "{waited:?}");
        assert!(!OWN.lock().busy);
        assert!(
            !exists(pids[0]),
            "the helper outlived the close, or was not reaped"
        );
        assert!(gone(pids[1]), "what the helper started outlived the close");
        assert!(!hear(on_its_way) && !hear(waiting));
        let after = scratch("closing-after");
        let late = Sink::Helper(&[
            "sh",
            "-c",
            r#"echo $$ > "${TMPDIR:-/tmp}/easl-paste-$PPID-closing-after""#,
        ]);
        assert!(!hear(OWN.write(late, "w".into())));
        thread::sleep(Duration::from_millis(200));
        assert!(!after.exists(), "a copy after the close started a helper");
        assert!(
            exists(server),
            "the good write's server ended with the close"
        );
        // SAFETY: a plain call, on the server that this test's helper started.
        unsafe { helper::kill(server, 9) };
        let _ = (fs::remove_file(served), fs::remove_file(hung));
    }

    /// While a write waits for its helper to end, its thread takes no turns of its own: the
    /// helper's end wakes it, not a clock. A helper that takes its text, then ends 300 ms later,
    /// leaves the waiting thread a handful of switches, where looking each millisecond took
    /// hundreds.
    #[cfg(target_os = "linux")]
    #[test]
    fn waiting_for_a_helper_to_end_takes_no_turns_meanwhile() {
        static OWN: Writer = Writer::new(Duration::from_secs(20));
        let switches = || -> u64 {
            let status = fs::read_to_string("/proc/thread-self/status").unwrap();
            let line = status
                .lines()
                .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"));
            line.unwrap().trim().parse().unwrap()
        };
        let command = &["sh", "-c", "cat > /dev/null; sleep 0.3"];
        let (before, asked) = (switches(), Instant::now());
        assert!(helper::write(
            &OWN,
            command,
            "x",
            asked + Duration::from_secs(20)
        ));
        let (waited, took) = (asked.elapsed(), switches() - before);
        assert!(waited >= Duration::from_millis(300), "{waited:?}");
        assert!(took < 30, "{took} switches while it waited {waited:?}");
    }

    /// A paste asked for while a write is on its way waits for it, and brings what was copied
    /// before it, but no longer than it waits for the clipboard's owner, however long the write
    /// takes; once no write is on its way, it reads at once.
    #[test]
    fn a_paste_waits_for_a_write_on_its_way_no_longer_than_for_the_clipboard() {
        static WRITES: Writer = Writer::new(Duration::from_secs(60));
        static OWN: Reader = Reader::new(Duration::from_secs(1), &WRITES);
        let pid = scratch("hung-copy");
        let hung = Sink::Helper(&[
            "sh",
            "-c",
            r#"echo $$ > "${TMPDIR:-/tmp}/easl-paste-$PPID-hung-copy"; exec sleep 60"#,
        ]);
        let copied = WRITES.write(hung, "x".repeat(1 << 20));
        let stalled = started(&pid);
        let asked = Instant::now();
        let late = Source::Helper(&["sh", "-c", "printf late"]);
        assert_eq!(answer(OWN.read(10, paste(), late).0), None);
        let waited = asked.elapsed();
        assert!(
            (Duration::from_secs(1)..Duration::from_secs(10)).contains(&waited),
            "{waited:?}"
        );
        assert!(exists(stalled), "the write is still on its way");
        helper::end(stalled);
        assert!(!hear(copied));
        assert!(!exists(stalled), "the helper outlived its write");
        let fresh = Source::Helper(&["sh", "-c", "printf fresh"]);
        assert_eq!(
            answer(OWN.read(11, paste(), fresh).0).as_deref(),
            Some("fresh")
        );
        let _ = fs::remove_file(pid);
    }

    /// A read that cannot tell who owns the clipboard, as through a helper, brings nothing if a
    /// copy was asked for after its paste before it had read, as the clipboard may have held that
    /// copy's text by then; with no copy meanwhile, it brings what it read.
    #[test]
    fn a_helper_read_brings_nothing_once_a_copy_after_its_paste_may_have_reached_the_clipboard() {
        static WRITES: Writer = Writer::new(Duration::from_secs(20));
        static OWN: Reader = Reader::new(Duration::from_secs(20), &WRITES);
        let (go, runs) = (scratch("copied-go"), scratch("copied-runs"));
        let source = Source::Helper(&[
            "sh",
            "-c",
            r#"dir="${TMPDIR:-/tmp}/easl-paste-$PPID"; echo $$ >> "$dir-copied-runs"; i=0
            while [ ! -e "$dir-copied-go" ] && [ $i -lt 2000 ]; do sleep 0.01; i=$((i + 1)); done
            printf read"#,
        ]);
        for (run, copied) in [(1, true), (2, false)] {
            let text = OWN.read(62, paste(), source).0;
            numbers(&runs, run);
            if copied {
                let sink = Sink::Helper(&["sh", "-c", "cat > /dev/null"]);
                assert!(hear(WRITES.write(sink, "later".into())));
            }
            fs::write(&go, "").unwrap();
            assert_eq!(answer(text).as_deref(), (!copied).then_some("read"));
            let _ = fs::remove_file(&go);
        }
        let _ = fs::remove_file(runs);
    }

    /// On Wayland Copy and Cut go to `wl-copy`, which serves the clipboard from a process of its
    /// own, never from the window's thread; on X11, to the viewer's own hold on the clipboard,
    /// which the writer reads back from. A stand-in for `wl-copy` takes the text whole, with the
    /// arguments the viewer gives it, while the copy waits for none of it; without `wl-copy`
    /// nothing is copied, at once.
    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_copies_go_to_wl_copy_off_the_ui_thread_and_x11_ones_to_the_viewers_hold() {
        static OWN: Writer = Writer::new(Duration::from_secs(20));
        assert_eq!(sink("X11"), Some(Sink::X11));
        assert_eq!(sink(""), None);
        assert_eq!(sink("Wayland"), Some(Sink::Helper(WL_COPY)));
        // `sh -c` in the place of `wl-copy`, which it names `$0`, with the arguments it takes.
        const STAND_IN: &[&str] = &[
            "sh",
            "-c",
            r#"out="${TMPDIR:-/tmp}/easl-paste-$PPID-$0"
            printf '%s\n' "$@" > "$out.args"; cat > "$out.text""#,
            "wl-copy",
            "--type",
            "text/plain;charset=utf-8",
        ];
        assert_eq!(&STAND_IN[3..], WL_COPY);
        let out = scratch("wl-copy").display().to_string();
        let text = "Wayland ⛄\r\nline two".to_owned();
        let asked = Instant::now();
        let heard = OWN.write(Sink::Helper(STAND_IN), text.clone());
        assert!(
            asked.elapsed() < Duration::from_millis(50),
            "the copy waited"
        );
        assert!(hear(heard));
        let took = |what: &str| fs::read_to_string(format!("{out}.{what}")).unwrap();
        assert_eq!(took("args"), "--type\ntext/plain;charset=utf-8\n");
        assert_eq!(took("text"), text);
        for what in ["args", "text"] {
            let _ = fs::remove_file(format!("{out}.{what}"));
        }
        let missing = Sink::Helper(&["/nonexistent/wl-copy"]);
        let asked = Instant::now();
        assert!(!hear(OWN.write(missing, text)));
        assert!(
            asked.elapsed() < Duration::from_secs(1),
            "a missing wl-copy held the copy"
        );
    }

    /// A paste read a page at a time counts each `\r\n` as the one `\n` it becomes, also one that
    /// two pages split, and a `\r` on its own as itself, which stays; so a text whose line breaks
    /// take it past what a note holds only as `\r\n` still lands, and one past it once they are
    /// `\n` stops the read.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_counts_paged_text_with_each_line_break_as_one_byte_and_keeps_a_lone_return() {
        use crate::answering::NOTE_BYTES;

        let lines = NOTE_BYTES / 3 - 1;
        let raw = "é\r\n".repeat(lines).into_bytes();
        let (mut bytes, mut breaks) = (Vec::new(), 0);
        // Pages of an odd length split characters and line breaks alike.
        for page in raw.chunks((1 << 16) - 1) {
            assert!(x11::keep(&mut bytes, &mut breaks, page.to_vec()).is_ok());
        }
        for page in [&b"\r"[..], b"\nX\r", b"Y"] {
            assert!(x11::keep(&mut bytes, &mut breaks, page.to_vec()).is_ok());
        }
        let whole = "é\n".repeat(lines) + "\nX\rY";
        assert_eq!(whole.len(), NOTE_BYTES, "a note holds it all");
        // The read stops past the limit, and its paste says only how much it read, at least,
        // with the first line, which a field of one line takes.
        let (mut more, mut counted) = (bytes.clone(), breaks);
        let cut = x11::keep(&mut more, &mut counted, b"\r\n".to_vec()).unwrap_err();
        assert_eq!(
            (cut.len(), cut.size().as_str()),
            (NOTE_BYTES + 1, "at least 1.0 MiB")
        );
        assert_eq!(cut.into_text(), "é");
        let pasted = Pasted::new(String::from_utf8(bytes).unwrap());
        assert_eq!(pasted.len(), NOTE_BYTES);
        assert_eq!(pasted.into_text(), whole, "the lone \\r stays");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn x11_oversized_paste_keeps_crlf_lookahead_for_the_first_line() {
        use crate::{answering::NOTE_BYTES, text_input::LINE_BYTES};

        let first = "a".repeat(LINE_BYTES - 1);
        for (prior, next) in [("", "\r\n"), ("\r", "\n"), ("\r\n", "")] {
            let (mut bytes, mut breaks) = (Vec::new(), 0);
            let initial = (first.clone() + prior).into_bytes();
            assert!(x11::keep(&mut bytes, &mut breaks, initial).is_ok());
            let mut page = next.as_bytes().to_vec();
            page.resize(page.len() + NOTE_BYTES + 1, b'b');
            let cut = x11::keep(&mut bytes, &mut breaks, page).unwrap_err();
            assert_eq!(cut.len(), LINE_BYTES + NOTE_BYTES + 1);
            assert_eq!(cut.into_text(), first);
        }
    }

    /// A write on X11 took only if the clipboard hands back its text, page by page, whole.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_hands_back_a_write_only_page_by_page_as_it_was() {
        let mut rest = &b"abcdef"[..];
        assert!(x11::follows(&mut rest, b"abc") && x11::follows(&mut rest, b"def"));
        assert!(rest.is_empty());
        let mut rest = &b"abcdef"[..];
        assert!(!x11::follows(&mut rest, b"abd"));
        let mut rest = &b"abc"[..];
        assert!(!x11::follows(&mut rest, b"abcd"));
    }

    /// A connection's socket, whose waits end at `deadline`, or at once once its bell is rung
    /// ([`x11::stop`]), the X server's end of it, which the test plays, and the bell.
    #[cfg(target_os = "linux")]
    fn x11_socket(deadline: Instant) -> (x11::Timed, UnixStream, x11::Bell) {
        let (ours, server) = UnixStream::pair().unwrap();
        let (socket, _) = DefaultStream::from_unix_stream(ours).unwrap();
        let bell = x11::bell().unwrap();
        (
            x11::Timed::new(socket, deadline, Arc::clone(&bell)),
            server,
            bell,
        )
    }

    /// The display that the test's connections are to, and its server's address.
    #[cfg(target_os = "linux")]
    fn x11_display() -> (ParsedDisplay, (Family, Vec<u8>)) {
        let display = ParsedDisplay {
            host: String::new(),
            protocol: None,
            display: 0,
            screen: 0,
        };
        (display, (Family::LOCAL, b"easl".to_vec()))
    }

    /// Plays the X server on `server`: takes the setup and answers it with a screen, then hands
    /// each request, with its sequence number, to `answer`, and sends what it makes of it, until
    /// the client hangs up. It brings the cookie that the setup came with.
    #[cfg(target_os = "linux")]
    fn x11_server(
        mut server: UnixStream,
        mut answer: impl FnMut(&[u8], u16) -> Vec<u8>,
    ) -> (Vec<u8>, Vec<u8>) {
        // The byte order, the protocol's version, and how long the cookie's name and data are,
        // which follow, each padded to whole words.
        let mut head = [0; 12];
        server.read_exact(&mut head).unwrap();
        let mut cookie =
            [6, 8].map(|at| vec![0; usize::from(u16::from_ne_bytes([head[at], head[at + 1]]))]);
        for part in &mut cookie {
            server.read_exact(part).unwrap();
            let mut pad = [0; 3];
            let pad = &mut pad[..part.len().next_multiple_of(4) - part.len()];
            server.read_exact(pad).unwrap();
        }
        let mut setup = Setup {
            status: 1,
            protocol_major_version: 11,
            resource_id_base: 0x0040_0000,
            resource_id_mask: 0x003f_ffff,
            maximum_request_length: u16::MAX,
            roots: vec![Screen {
                root: 0x100,
                ..Screen::default()
            }],
            ..Setup::default()
        }
        .serialize();
        let length = u16::try_from((setup.len() - 8) / 4).unwrap();
        setup[6..8].copy_from_slice(&length.to_ne_bytes());
        server.write_all(&setup).unwrap();
        let mut sequence = 0;
        loop {
            let mut request = vec![0; 4];
            if server.read_exact(&mut request).is_err() {
                break;
            }
            let mut words = usize::from(u16::from_ne_bytes([request[2], request[3]]));
            // BIG-REQUESTS: a length of none says that the length follows, in a word of its own
            // that it counts, which the request is handed over without.
            if words == 0 {
                let mut length = [0; 4];
                if server.read_exact(&mut length).is_err() {
                    break;
                }
                words = usize::try_from(u32::from_ne_bytes(length)).unwrap() - 1;
            }
            request.resize(words * 4, 0);
            if server.read_exact(&mut request[4..]).is_err() {
                break;
            }
            sequence += 1;
            if server.write_all(&answer(&request, sequence)).is_err() {
                break;
            }
        }
        let [name, data] = cookie;
        (name, data)
    }

    /// What the X server answers `request` with for a clipboard whose owner hands over `text` in
    /// one page, which comes `at` that time: an atom for each name, the selection as asked for,
    /// the page, and the reply that tells x11rb whether a request before it failed; nothing for
    /// the rest.
    #[cfg(target_os = "linux")]
    fn x11_owner(request: &[u8], sequence: u16, text: &[u8], at: Instant) -> Vec<u8> {
        let word = |at: usize| u32::from_ne_bytes(request[at..at + 4].try_into().unwrap());
        let mut answer = match request[0] {
            INTERN_ATOM_REQUEST => InternAtomReply {
                sequence,
                length: 0,
                atom: 0x200 + u32::from(sequence),
            }
            .serialize()
            .to_vec(),
            CONVERT_SELECTION_REQUEST => <[u8; 32]>::from(SelectionNotifyEvent {
                response_type: SELECTION_NOTIFY_EVENT,
                sequence,
                time: 0,
                requestor: word(4),
                selection: word(8),
                target: word(12),
                property: word(16),
            })
            .to_vec(),
            GET_PROPERTY_REQUEST => {
                thread::sleep(at.saturating_duration_since(Instant::now()));
                GetPropertyReply {
                    format: 8,
                    sequence,
                    length: u32::try_from(text.len().div_ceil(4)).unwrap(),
                    type_: AtomEnum::STRING.into(),
                    bytes_after: 0,
                    value_len: u32::try_from(text.len()).unwrap(),
                    value: text.to_vec(),
                }
                .serialize()
            }
            GET_INPUT_FOCUS_REQUEST => return x11_synced(sequence),
            _ => return Vec::new(),
        };
        // A reply is 32 bytes at least, and whole words.
        answer.resize(answer.len().max(32).next_multiple_of(4), 0);
        answer
    }

    /// A page that comes only after the read's time ran out counts for nothing, though it is the
    /// text whole: a Cut whose text the clipboard hands back late hears that the clipboard did not
    /// take it, and the read gives up at its deadline rather than wait for the page. The same page
    /// in time brings the text.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_a_page_that_comes_after_the_deadline_counts_for_nothing() {
        let (display, peer) = x11_display();
        for late in [false, true] {
            let deadline = Instant::now() + Duration::from_millis(500);
            let at = if late {
                deadline + Duration::from_secs(1)
            } else {
                Instant::now()
            };
            let (stream, server, _bell) = x11_socket(deadline);
            let server = thread::spawn(move || {
                x11_server(server, |request, sequence| {
                    x11_owner(request, sequence, b"cut", at)
                })
            });
            let conn = x11::setup(stream, &display, &peer, None).expect("the server refused");
            let mut rest = &b"cut"[..];
            let read = x11::fetch(&conn, 0, b"CLIPBOARD", b"UTF8_STRING", None, |page| x11::follows(&mut rest, &page));
            let ended = Instant::now();
            drop(conn);
            server.join().unwrap();
            if late {
                assert!(read.is_none() && rest == b"cut", "a late page counted");
                assert!(
                    ended >= deadline && ended < at,
                    "{:?} after the deadline",
                    ended.saturating_duration_since(deadline)
                );
            } else {
                assert!(read.is_some() && rest.is_empty(), "a page in time was lost");
            }
        }
    }

    /// The setup of a read's connection gives up at the read's deadline, not before and not much
    /// after, whether its Xauthority file is a FIFO that its writer holds open but never fills, or
    /// the server never answers; and stopping the read ends either wait at once.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_setup_gives_up_at_its_deadline_and_at_once_when_stopped() {
        let (display, peer) = x11_display();
        let fifo = scratch("held-xauthority");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        // Its writer, which never writes: open to read too, so that opening waits for no reader.
        let _writer = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fifo)
            .unwrap();
        for authority in [Some(fifo.as_path()), None] {
            // The server's end stays open, and never says a word.
            let deadline = Instant::now() + Duration::from_millis(500);
            let (stream, _server, _bell) = x11_socket(deadline);
            assert!(x11::setup(stream, &display, &peer, authority).is_none());
            let ended = Instant::now();
            assert!(
                ended >= deadline && ended < deadline + Duration::from_secs(2),
                "{authority:?}: {:?} after the deadline",
                ended.saturating_duration_since(deadline)
            );
            let (stream, _server, bell) = x11_socket(Instant::now() + Duration::from_secs(60));
            let socket = bell.as_raw_fd();
            let asked = Instant::now();
            let stopping = thread::spawn(move || {
                thread::sleep(Duration::from_millis(100));
                x11::stop(socket);
            });
            assert!(x11::setup(stream, &display, &peer, authority).is_none());
            stopping.join().unwrap();
            let waited = asked.elapsed();
            assert!(waited < Duration::from_secs(2), "{authority:?}: {waited:?}");
        }
        let _ = fs::remove_file(fifo);
    }

    /// An X server whose queue of connections to take is full stalls a connect to it: the
    /// connect, which blocks on nothing, gives up at its deadline, not much after, and at once
    /// when the read or the write it is for stops; and goes through once the queue has room. It
    /// tries the abstract namespace first, as x11rb does, where nothing listens, then the path.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_a_connect_that_stalls_gives_up_at_its_deadline_and_at_once_when_stopped() {
        use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
        use x11rb::reexports::x11rb_protocol::parse_display::ConnectAddress;

        let path = scratch("full-x11");
        let listener = net::socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
        let name = SocketAddrUnix::new(path.as_path()).unwrap();
        net::bind(&listener, &name).unwrap();
        net::listen(&listener, 0).unwrap();
        // Connections that it never takes, until its queue is full.
        let mut queued = Vec::new();
        loop {
            let flags = SocketFlags::NONBLOCK;
            let socket =
                net::socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None).unwrap();
            if net::connect(&socket, &name).is_err() {
                break;
            }
            queued.push(socket);
            assert!(queued.len() < 1000, "the queue never filled");
        }
        let address = || ConnectAddress::Socket(path.to_str().unwrap().to_owned());
        let deadline = Instant::now() + Duration::from_millis(500);
        let bell = x11::bell().unwrap();
        assert!(x11::connect([address()], deadline, &bell).is_none());
        let ended = Instant::now();
        assert!(
            ended >= deadline && ended < deadline + Duration::from_secs(1),
            "{:?} after the deadline",
            ended.saturating_duration_since(deadline)
        );
        let bell = x11::bell().unwrap();
        let socket = bell.as_raw_fd();
        let asked = Instant::now();
        let stopping = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            x11::stop(socket);
        });
        assert!(x11::connect([address()], asked + Duration::from_secs(60), &bell).is_none());
        stopping.join().unwrap();
        let waited = asked.elapsed();
        assert!(waited < Duration::from_secs(1), "{waited:?}");
        drop(net::accept(&listener).unwrap());
        let bell = x11::bell().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        assert!(x11::connect([address()], deadline, &bell).is_some());
        drop(queued);
        let _ = fs::remove_file(path);
    }

    #[cfg(target_os = "linux")]
    const X11_TIME: u32 = 0x1234_5678;

    #[cfg(target_os = "linux")]
    fn x11_clock(sequence: u16, window: u32, atom: u32) -> Vec<u8> {
        use x11rb::protocol::xproto::{PROPERTY_NOTIFY_EVENT, Property, PropertyNotifyEvent};

        <[u8; 32]>::from(PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT,
            sequence,
            window,
            atom,
            time: X11_TIME,
            state: Property::NEW_VALUE,
        })
        .to_vec()
    }

    /// The reply to the GetInputFocus numbered `sequence`, which x11rb asks for to hear whether a
    /// request before it, which has no reply of its own, failed.
    #[cfg(target_os = "linux")]
    fn x11_synced(sequence: u16) -> Vec<u8> {
        let mut reply = GetInputFocusReply {
            revert_to: InputFocus::NONE,
            sequence,
            length: 0,
            focus: 0,
        }
        .serialize()
        .to_vec();
        reply.resize(32, 0);
        reply
    }

    /// The X server's error `code` for the request numbered `sequence`, whose opcode is `opcode`.
    #[cfg(target_os = "linux")]
    fn x11_error(code: u8, sequence: u16, opcode: u8) -> Vec<u8> {
        let mut error = vec![0; 32];
        error[1] = code;
        error[2..4].copy_from_slice(&sequence.to_ne_bytes());
        error[10] = opcode;
        error
    }

    /// The SelectionRequest, numbered `sequence`, that the X server sends `owner` as `requestor`
    /// converts `selection` to `target` in `property` at `time`.
    #[cfg(target_os = "linux")]
    fn x11_asks(
        sequence: u16,
        time: u32,
        owner: u32,
        requestor: u32,
        selection: u32,
        target: u32,
        property: u32,
    ) -> [u8; 32] {
        use x11rb::protocol::xproto::{SELECTION_REQUEST_EVENT, SelectionRequestEvent};

        SelectionRequestEvent {
            response_type: SELECTION_REQUEST_EVENT,
            sequence,
            time,
            owner,
            requestor,
            selection,
            target,
            property,
        }
        .into()
    }

    /// A request counts from when the hold took the clipboard to now, both counted (ICCCM §2.2),
    /// as X counts time, round its circle of 32 bits, or at CurrentTime: not before it, and not
    /// past now, as the server tells it, whatever the hold's own clock says. As the review found
    /// it (r9 #20): a request a day in the future is refused; and, as a review of r11 found, one
    /// a millisecond past the server's time, though the hold's own clock says 50 ms have passed.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_a_request_counts_from_when_the_hold_took_the_clipboard_to_now() {
        const DAY: u32 = 86_400_000;
        for (acquired, held, now, time, owned) in [
            (X11_TIME, 0, X11_TIME, X11_TIME, true),
            (X11_TIME, 0, X11_TIME, X11_TIME + 1, false),
            (X11_TIME, 0, X11_TIME + 1, X11_TIME + 1, true),
            (X11_TIME, 0, X11_TIME + 1, X11_TIME + 2, false),
            (X11_TIME, 5, X11_TIME + 5, X11_TIME + 5, true),
            (X11_TIME, 5, X11_TIME + 5, X11_TIME + 6, false),
            (X11_TIME, 50, X11_TIME, X11_TIME + 1, false),
            (X11_TIME, 0, X11_TIME + 1000, X11_TIME - 1, false),
            (X11_TIME, 0, X11_TIME, 0, true),
            (u32::MAX, 0, 1, 1, true),
            (u32::MAX - 1, 0, 2, u32::MAX, true),
            (2, 0, 5, u32::MAX - 1, false),
            (2, 0, 5, 1, false),
            (5, 0, 5 + DAY, 5 + DAY, true),
            (5, 0, 5 + 1000, 5 + DAY, false),
            (5, 1000, 5 + 1000, 5 + DAY, false),
        ] {
            assert_eq!(
                x11::owned_at(acquired, Duration::from_millis(held), now, time),
                owned,
                "a request at {time:#x} of a clipboard taken at {acquired:#x}, {held} ms ago, \
                 with the server at {now:#x}"
            );
        }
    }

    /// A hold that has held the clipboard for more than half of X's circle of time, 2^31 ms and
    /// one, still serves a request made now, whose time comes more than half the circle after
    /// the hold took the clipboard, and one made just before; it still refuses one from just
    /// before it took the clipboard, and one past now. As the review found it (r9 #20): after
    /// 2^32 - 1 ms, now is the instant before the one it took the clipboard at, which counts; once
    /// it has held it all the way round, every time is one that it has held it at.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_a_hold_that_has_held_the_clipboard_for_weeks_serves_requests_made_now() {
        const HALF: u32 = 1 << 31;
        let held = Duration::from_millis(u64::from(HALF) + 1);
        let now = X11_TIME.wrapping_add(HALF + 1);
        for (now, time, owned) in [
            (now, X11_TIME.wrapping_add(HALF + 1), true),
            (now, X11_TIME.wrapping_add(HALF), true),
            (now, X11_TIME.wrapping_add(HALF - 1), true),
            (now, X11_TIME, true),
            (now, X11_TIME - 1, false),
            (now, X11_TIME - 1000, false),
            (now, X11_TIME.wrapping_add(HALF + 2), false),
            (
                X11_TIME.wrapping_add(HALF + 10),
                X11_TIME.wrapping_add(HALF + 2),
                true,
            ),
        ] {
            assert_eq!(
                x11::owned_at(X11_TIME, held, now, time),
                owned,
                "a request at {time:#x} of a clipboard taken at {X11_TIME:#x}, {held:?} ago, \
                 with the server at {now:#x}"
            );
        }
        let ms = Duration::from_millis;
        assert!(x11::owned_at(
            X11_TIME,
            ms((1 << 32) - 1),
            X11_TIME - 1,
            X11_TIME - 1
        ));
        assert!(!x11::owned_at(
            X11_TIME,
            ms((1 << 32) - 2),
            X11_TIME - 2,
            X11_TIME - 1
        ));
        assert!(x11::owned_at(X11_TIME, ms(1 << 32), X11_TIME, X11_TIME - 1));
        assert!(x11::owned_at(
            X11_TIME,
            ms((1 << 32) + 5),
            X11_TIME + 10,
            X11_TIME - 1
        ));
    }

    /// The hold answers clipboard conversions only after taking ownership before its deadline.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_the_hold_takes_the_clipboard_in_time_and_serves_text_and_metadata() {
        use std::{collections::HashMap, sync::mpsc};
        use x11rb::protocol::xproto::{
            CHANGE_PROPERTY_REQUEST, GET_SELECTION_OWNER_REQUEST, GetSelectionOwnerReply,
            SELECTION_REQUEST_EVENT, SEND_EVENT_REQUEST, SET_SELECTION_OWNER_REQUEST,
            SelectionRequestEvent,
        };

        const REQUESTOR: u32 = 0x300;
        let word =
            |request: &[u8], at: usize| u32::from_ne_bytes(request[at..at + 4].try_into().unwrap());
        let (display, peer) = x11_display();
        let (stream, server, _bell) = x11_socket(Instant::now() + Duration::from_secs(20));
        let (heard, hears) = mpsc::channel();
        let server = thread::spawn(move || {
            let mut atoms = HashMap::new();
            let mut owner = 0;
            x11_server(server, move |request, sequence| {
                let _ = heard.send(request.to_vec());
                match request[0] {
                    INTERN_ATOM_REQUEST => {
                        let length = usize::from(u16::from_ne_bytes([request[4], request[5]]));
                        atoms.insert(request[8..8 + length].to_vec(), 0x200 + u32::from(sequence));
                        x11_owner(request, sequence, b"", Instant::now())
                    }
                    CHANGE_PROPERTY_REQUEST if word(request, 8) == atoms[&b"TIMESTAMP"[..]] => {
                        x11_clock(sequence, word(request, 4), word(request, 8))
                    }
                    SET_SELECTION_OWNER_REQUEST => {
                        owner = word(request, 4);
                        assert_eq!(word(request, 12), X11_TIME);
                        [
                            atoms[&b"UTF8_STRING"[..]],
                            atoms[&b"TARGETS"[..]],
                            atoms[&b"TIMESTAMP"[..]],
                            atoms[&b"SAVE_TARGETS"[..]],
                            AtomEnum::STRING.into(),
                        ]
                        .into_iter()
                        .flat_map(|target| {
                            <[u8; 32]>::from(SelectionRequestEvent {
                                response_type: SELECTION_REQUEST_EVENT,
                                sequence,
                                time: X11_TIME,
                                owner,
                                requestor: REQUESTOR,
                                selection: word(request, 8),
                                target,
                                property: 0x400 + target,
                            })
                        })
                        .collect()
                    }
                    GET_SELECTION_OWNER_REQUEST => {
                        let mut reply = GetSelectionOwnerReply {
                            sequence,
                            length: 0,
                            owner: if word(request, 4) == atoms[&b"CLIPBOARD"[..]] {
                                owner
                            } else {
                                assert_eq!(word(request, 4), atoms[&b"CLIPBOARD_MANAGER"[..]]);
                                0
                            },
                        }
                        .serialize()
                        .to_vec();
                        reply.resize(32, 0);
                        reply
                    }
                    GET_INPUT_FOCUS_REQUEST => x11_synced(sequence),
                    _ => Vec::new(),
                }
            })
        });
        let conn = x11::setup(stream, &display, &peer, None).expect("the server refused");
        let holder = x11::Holder::new(conn, 0).expect("the hold had no window");
        let hold = x11::Hold::start(holder).expect("the hold had no thread");
        assert!(
            !hold.take("late", Instant::now()),
            "the hold took the clipboard past its time"
        );
        assert!(hold.take("text", Instant::now() + Duration::from_secs(20)));
        let mut requests = Vec::new();
        while requests
            .iter()
            .filter(|request: &&Vec<u8>| request[0] == SEND_EVENT_REQUEST)
            .count()
            < 5
        {
            requests.push(
                hears
                    .recv_timeout(Duration::from_secs(20))
                    .expect("no answer"),
            );
        }
        let of = |opcode| requests.iter().filter(move |request| request[0] == opcode);
        assert_eq!(of(SET_SELECTION_OWNER_REQUEST).count(), 1);
        let atom = |name: &[u8]| {
            let index = requests
                .iter()
                .position(|request| {
                    request[0] == INTERN_ATOM_REQUEST
                        && request.get(8..8 + name.len()) == Some(name)
                        && usize::from(u16::from_ne_bytes([request[4], request[5]])) == name.len()
                })
                .unwrap();
            0x200 + u32::try_from(index + 1).unwrap()
        };
        let set: Vec<_> = of(CHANGE_PROPERTY_REQUEST)
            .filter(|request| word(request, 4) == REQUESTOR)
            .collect();
        assert_eq!(set.len(), 4);
        assert_eq!(&set[0][24..], b"text");
        assert_eq!(word(set[1], 12), u32::from(AtomEnum::ATOM));
        assert_eq!(set[1][16], 32);
        let offered: Vec<_> = (24..set[1].len())
            .step_by(4)
            .map(|at| word(set[1], at))
            .collect();
        assert!(offered.contains(&atom(b"TIMESTAMP")));
        assert!(offered.contains(&atom(b"SAVE_TARGETS")));
        assert_eq!(word(set[2], 12), u32::from(AtomEnum::INTEGER));
        assert_eq!(set[2][16], 32);
        assert_eq!(word(set[2], 20), 1);
        assert_eq!(word(set[2], 24), X11_TIME);
        assert_eq!(word(set[3], 12), atom(b"NULL"));
        assert_eq!(set[3][16], 32);
        assert_eq!(word(set[3], 20), 0);
        // Each SelectionNotify names the property that holds the text, or none.
        let told: Vec<_> = of(SEND_EVENT_REQUEST)
            .map(|request| word(request, 12 + 20))
            .collect();
        assert_eq!(
            told,
            [
                word(set[0], 8),
                word(set[1], 8),
                word(set[2], 8),
                word(set[3], 8),
                0
            ]
        );
        hold.close(Instant::now() + Duration::from_secs(5));
        assert!(
            smol::block_on(smol::future::or(
                async {
                    let _ = hold.ended.recv().await;
                    true
                },
                async {
                    smol::Timer::after(Duration::from_secs(5)).await;
                    false
                },
            )),
            "the hold outlived the close"
        );
        server.join().unwrap();
        assert!(
            hears
                .try_iter()
                .any(|request| request[0] == GET_SELECTION_OWNER_REQUEST),
            "the hold did not ask after the clipboard manager"
        );
    }

    /// As a review of r13 found it, a later Copy may hand a paste its text: the hold, asked for
    /// its text by a request that the X server sent while the hold had `PAST`, answered only once
    /// it had taken the clipboard for `FUTURE`, with `FUTURE`. A request that the server sent
    /// before the hold took the clipboard for the text that it has, it refuses; one sent after, it
    /// answers with that text.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_the_hold_refuses_a_request_sent_before_it_took_the_clipboard_for_its_text() {
        use std::{collections::HashMap, sync::mpsc};
        use x11rb::protocol::xproto::{
            CHANGE_PROPERTY_REQUEST, GET_SELECTION_OWNER_REQUEST, GetSelectionOwnerReply,
            SEND_EVENT_REQUEST, SET_SELECTION_OWNER_REQUEST,
        };

        const REQUESTOR: u32 = 0x300;
        // The properties that the requests sent before the take and after it name.
        const BEFORE: u32 = 0x401;
        const AFTER: u32 = 0x402;
        let word =
            |request: &[u8], at: usize| u32::from_ne_bytes(request[at..at + 4].try_into().unwrap());
        let (display, peer) = x11_display();
        let (stream, server, _bell) = x11_socket(Instant::now() + Duration::from_secs(20));
        let (heard, hears) = mpsc::channel();
        let server = thread::spawn(move || {
            let mut atoms = HashMap::new();
            let (mut owner, mut takes) = (0, 0);
            x11_server(server, move |request, sequence| {
                let _ = heard.send(request.to_vec());
                match request[0] {
                    INTERN_ATOM_REQUEST => {
                        let length = usize::from(u16::from_ne_bytes([request[4], request[5]]));
                        atoms.insert(request[8..8 + length].to_vec(), 0x200 + u32::from(sequence));
                        x11_owner(request, sequence, b"", Instant::now())
                    }
                    CHANGE_PROPERTY_REQUEST if word(request, 8) == atoms[&b"TIMESTAMP"[..]] => {
                        x11_clock(sequence, word(request, 4), word(request, 8))
                    }
                    SET_SELECTION_OWNER_REQUEST => {
                        owner = word(request, 4);
                        takes += 1;
                        if takes == 1 {
                            return Vec::new();
                        }
                        // A paste's request that the server sent just before it took this one,
                        // and another just after.
                        let (clipboard, utf8) = (word(request, 8), atoms[&b"UTF8_STRING"[..]]);
                        [(sequence - 1, BEFORE), (sequence, AFTER)]
                            .into_iter()
                            .flat_map(|(sent, property)| {
                                x11_asks(sent, 0, owner, REQUESTOR, clipboard, utf8, property)
                            })
                            .collect()
                    }
                    GET_SELECTION_OWNER_REQUEST => {
                        let asked = word(request, 4);
                        let mut reply = GetSelectionOwnerReply {
                            sequence,
                            length: 0,
                            owner: if asked == atoms[&b"CLIPBOARD"[..]] {
                                owner
                            } else {
                                0
                            },
                        }
                        .serialize()
                        .to_vec();
                        reply.resize(32, 0);
                        reply
                    }
                    GET_INPUT_FOCUS_REQUEST => x11_synced(sequence),
                    _ => Vec::new(),
                }
            })
        });
        let conn = x11::setup(stream, &display, &peer, None).expect("the server refused");
        let holder = x11::Holder::new(conn, 0).expect("the hold had no window");
        let hold = x11::Hold::start(holder).expect("the hold had no thread");
        let deadline = Instant::now() + Duration::from_secs(20);
        assert!(hold.take("PAST", deadline));
        assert!(hold.take("FUTURE", deadline));
        let mut requests = Vec::new();
        while requests
            .iter()
            .filter(|request: &&Vec<u8>| request[0] == SEND_EVENT_REQUEST)
            .count()
            < 2
        {
            requests.push(
                hears
                    .recv_timeout(Duration::from_secs(20))
                    .expect("no answer"),
            );
        }
        let of = |opcode| requests.iter().filter(move |request| request[0] == opcode);
        let told: Vec<_> = of(SEND_EVENT_REQUEST)
            .map(|request| word(request, 12 + 20))
            .collect();
        assert_eq!(
            told,
            [NONE, AFTER],
            "the hold gave a text it took after the request"
        );
        let set: Vec<_> = of(CHANGE_PROPERTY_REQUEST)
            .filter(|request| word(request, 4) == REQUESTOR)
            .collect();
        assert_eq!(set.len(), 1);
        assert_eq!(word(set[0], 8), AFTER);
        assert_eq!(&set[0][24..30], b"FUTURE");
        hold.close(Instant::now() + Duration::from_secs(5));
        assert!(
            smol::block_on(smol::future::or(
                async {
                    let _ = hold.ended.recv().await;
                    true
                },
                async {
                    smol::Timer::after(Duration::from_secs(5)).await;
                    false
                },
            )),
            "the hold outlived the close"
        );
        server.join().unwrap();
    }

    /// The hold hands its text over to the clipboard manager, and its window stays until the
    /// manager has both said that it is done and taken the clipboard, in either order: as soon as
    /// it is asked, naming the property that the hold named, before it asks for the text with
    /// MULTIPLE and while another client reads it, or 20 ms after it took the clipboard. As the
    /// review found it (r10): a manager that says None as soon as it is asked, as Plasma's does,
    /// then asks for the text and takes the clipboard, got nothing, as the hold took None for the
    /// end of the hand-over; the hold serves it, and the reader, till it takes the clipboard. One
    /// that says None and asks for nothing, as one that never takes the clipboard, holds it as
    /// long as the hand-over's time; and one that never answers, as one that has stopped, holds
    /// it no longer than the viewer's close waits, well inside what a quit takes.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_handover_waits_for_the_managers_answer_and_its_takeover_in_either_order() {
        use std::{collections::HashMap, sync::mpsc};
        use x11rb::protocol::xproto::{
            CHANGE_PROPERTY_REQUEST, GET_SELECTION_OWNER_REQUEST, GetSelectionOwnerReply,
            SELECTION_CLEAR_EVENT, SEND_EVENT_REQUEST, SET_SELECTION_OWNER_REQUEST,
            SelectionClearEvent,
        };

        /// When the manager says that it is done with SAVE_TARGETS.
        #[derive(Clone, Copy, PartialEq)]
        enum Done {
            /// As soon as it is asked, naming the hold's property, before it asks for the text.
            Early,
            /// As soon as it is asked, with None, and asks for nothing.
            Refused,
            /// As soon as it is asked, with None, as Plasma's does, before it asks for the text.
            Plasma,
            /// 20 ms after it took the clipboard, naming the hold's property.
            Late,
            /// Never: it has stopped.
            Never,
        }

        const MANAGER: u32 = 0x300;
        const READER: u32 = 0x301;
        const READER_TEXT: u32 = 0x400;
        const OFFERED: u32 = 0x401;
        const PAIRS: u32 = 0x402;
        const SAVED: u32 = 0x404;
        const UNSUPPORTED: u32 = 0x405;
        const STRING: u32 = 31;
        type Atoms = HashMap<Vec<u8>, u32>;
        let word =
            |request: &[u8], at: usize| u32::from_ne_bytes(request[at..at + 4].try_into().unwrap());
        let words = |data: &[u8]| -> Vec<u32> {
            data.as_chunks::<4>()
                .0
                .iter()
                .map(|word| u32::from_ne_bytes(*word))
                .collect()
        };
        // The hold's time to hand its text over in, from its close.
        let run = |pairs: fn(&Atoms) -> Vec<u32>, done: Done, takeover: bool, time: Duration| {
            let (display, peer) = x11_display();
            let (stream, server, _bell) = x11_socket(Instant::now() + Duration::from_secs(20));
            // What the manager sends before it says, late, that it is done.
            let mut before = server.try_clone().unwrap();
            let (heard, hears) = mpsc::channel();
            let atoms = Arc::new(Mutex::new(Atoms::new()));
            let named = Arc::clone(&atoms);
            // When the manager said that it is done.
            let said = Arc::new(Mutex::new(None));
            let saying = Arc::clone(&said);
            let server = thread::spawn(move || {
                let mut owner = 0;
                // The hold's SAVE_TARGETS: its window, the selection, the target and property.
                let mut save = [0; 4];
                x11_server(server, move |request, sequence| {
                    let _ = heard.send(request.to_vec());
                    let mut atoms = named.lock().unwrap();
                    let asks = |requestor, selection, target, property| {
                        x11_asks(
                            sequence, X11_TIME, owner, requestor, selection, target, property,
                        )
                    };
                    let says_done = |[requestor, selection, target, expected]: [u32; 4],
                                     property| {
                        if property == expected {
                            *saying.lock().unwrap() = Some(Instant::now());
                        }
                        <[u8; 32]>::from(SelectionNotifyEvent {
                            response_type: SELECTION_NOTIFY_EVENT,
                            sequence,
                            time: 0,
                            requestor,
                            selection,
                            target,
                            property,
                        })
                    };
                    let mut answer = match request[0] {
                        INTERN_ATOM_REQUEST => {
                            let length = usize::from(u16::from_ne_bytes([request[4], request[5]]));
                            let atom = 0x200 + u32::from(sequence);
                            atoms.insert(request[8..8 + length].to_vec(), atom);
                            x11_owner(request, sequence, b"", Instant::now())
                        }
                        CHANGE_PROPERTY_REQUEST if word(request, 8) == atoms[&b"TIMESTAMP"[..]] => {
                            x11_clock(sequence, word(request, 4), word(request, 8))
                        }
                        SET_SELECTION_OWNER_REQUEST => {
                            owner = word(request, 4);
                            return Vec::new();
                        }
                        GET_SELECTION_OWNER_REQUEST => GetSelectionOwnerReply {
                            sequence,
                            length: 0,
                            owner: if word(request, 4) == atoms[&b"CLIPBOARD"[..]] {
                                owner
                            } else {
                                assert_eq!(word(request, 4), atoms[&b"CLIPBOARD_MANAGER"[..]]);
                                MANAGER
                            },
                        }
                        .serialize()
                        .to_vec(),
                        CONVERT_SELECTION_REQUEST => {
                            save = [4, 8, 12, 16].map(|at| word(request, at));
                            assert_eq!(
                                save[3],
                                atoms[&b"SAVE_TARGETS"[..]],
                                "the hold named no property for the manager to name back"
                            );
                            let unrelated = asks(
                                READER,
                                atoms[&b"CLIPBOARD"[..]],
                                atoms[&b"UTF8_STRING"[..]],
                                READER_TEXT,
                            );
                            match done {
                                Done::Early => [says_done(save, save[3]), unrelated].concat(),
                                Done::Refused => says_done(save, NONE).to_vec(),
                                Done::Plasma => [says_done(save, NONE), unrelated].concat(),
                                Done::Late => unrelated.to_vec(),
                                Done::Never => return Vec::new(),
                            }
                        }
                        SEND_EVENT_REQUEST if word(request, 4) == READER => {
                            let clipboard = atoms[&b"CLIPBOARD"[..]];
                            let offered = asks(MANAGER, clipboard, atoms[&b"TARGETS"[..]], OFFERED);
                            let data = asks(MANAGER, clipboard, atoms[&b"MULTIPLE"[..]], PAIRS);
                            [offered, data].concat()
                        }
                        SEND_EVENT_REQUEST
                            if takeover
                                && word(request, 4) == MANAGER
                                && word(request, 12 + 16) == atoms[&b"MULTIPLE"[..]] =>
                        {
                            let taken = <[u8; 32]>::from(SelectionClearEvent {
                                response_type: SELECTION_CLEAR_EVENT,
                                sequence,
                                time: X11_TIME + 2,
                                owner,
                                selection: atoms[&b"CLIPBOARD"[..]],
                            });
                            if done != Done::Late {
                                return taken.to_vec();
                            }
                            before.write_all(&taken).unwrap();
                            before.write_all(&says_done(save, OFFERED)).unwrap();
                            thread::sleep(Duration::from_millis(20));
                            says_done(save, save[3]).to_vec()
                        }
                        GET_PROPERTY_REQUEST if word(request, 8) == PAIRS => {
                            let pairs = pairs(&atoms);
                            let count = u32::try_from(pairs.len()).unwrap();
                            GetPropertyReply {
                                format: 32,
                                sequence,
                                length: count,
                                type_: atoms[&b"ATOM_PAIR"[..]],
                                bytes_after: 0,
                                value_len: count,
                                value: pairs.iter().flat_map(|atom| atom.to_ne_bytes()).collect(),
                            }
                            .serialize()
                        }
                        GET_INPUT_FOCUS_REQUEST => x11_synced(sequence),
                        _ => return Vec::new(),
                    };
                    // A reply is 32 bytes at least.
                    answer.resize(answer.len().max(32), 0);
                    answer
                })
            });
            let conn = x11::setup(stream, &display, &peer, None).expect("the server refused");
            let holder = x11::Holder::new(conn, 0).expect("the hold had no window");
            let hold = x11::Hold::start(holder).expect("the hold had no thread");
            assert!(hold.take("text", Instant::now() + Duration::from_secs(20)));
            let closed = Instant::now();
            hold.close(closed + time);
            assert!(
                smol::block_on(smol::future::or(
                    async {
                        let _ = hold.ended.recv().await;
                        true
                    },
                    async {
                        smol::Timer::after(Duration::from_secs(5)).await;
                        false
                    },
                )),
                "the hold outlived the close"
            );
            let ended = Instant::now();
            server.join().unwrap();
            let atoms = atoms.lock().unwrap().clone();
            let said = said.lock().unwrap().take();
            let requests = hears.try_iter().collect::<Vec<_>>();
            (requests, atoms, ended - closed, ended, said)
        };
        let set = |requests: &[Vec<u8>], property: u32| -> Vec<Vec<u8>> {
            requests
                .iter()
                .filter(|request| request[0] == CHANGE_PROPERTY_REQUEST)
                .filter(|request| word(request, 4) == MANAGER && word(request, 8) == property)
                .map(|request| request[24..].to_vec())
                .collect()
        };
        let told = |requests: &[Vec<u8>], target: u32| -> Vec<u32> {
            requests
                .iter()
                .filter(|request| {
                    request[0] == SEND_EVENT_REQUEST && word(request, 12 + 16) == target
                })
                .map(|request| word(request, 12 + 20))
                .collect()
        };
        let handover = Duration::from_millis(100);
        let quit = Duration::from_millis(50);

        // Done first: the hold serves the reader and the manager until the manager takes the
        // clipboard, then ends at once.
        let mixed = |atoms: &Atoms| vec![atoms[&b"UTF8_STRING"[..]], SAVED, STRING, UNSUPPORTED];
        let (requests, atoms, took, _, _) = run(mixed, Done::Early, true, handover);
        assert!(requests.iter().any(|request| {
            request[0] == CHANGE_PROPERTY_REQUEST
                && word(request, 4) == READER
                && word(request, 8) == READER_TEXT
                && &request[24..] == b"text"
        }));
        let (multiple, utf8) = (atoms[&b"MULTIPLE"[..]], atoms[&b"UTF8_STRING"[..]]);
        let offered = set(&requests, OFFERED);
        assert!(
            offered.len() == 1 && words(&offered[0]).contains(&multiple),
            "the hold did not offer MULTIPLE: {offered:?}"
        );
        let saved = set(&requests, SAVED);
        assert!(
            saved.len() == 1 && saved[0].starts_with(b"text"),
            "the manager did not get the text"
        );
        let answered = set(&requests, PAIRS);
        assert_eq!(answered.len(), 1);
        assert_eq!(
            words(&answered[0]),
            [utf8, SAVED, 0, UNSUPPORTED],
            "STRING is not offered"
        );
        assert_eq!(told(&requests, multiple), [PAIRS]);
        assert!(
            took < handover,
            "done, then taken: the hold ended {took:?} after the close"
        );

        // Taken first, done 20 ms later: the window that the manager names is still there.
        let (requests, _, took, ended, said) = run(mixed, Done::Late, true, handover);
        assert_eq!(set(&requests, SAVED), [b"text".to_vec()]);
        let said = said.expect("the manager never said it was done");
        assert!(
            ended >= said,
            "the hold ended {:?} before the manager said it was done",
            said - ended
        );
        assert!(
            took < handover,
            "taken, then done: the hold ended {took:?} after the close"
        );

        // None first, then the text asked for and the clipboard taken: the hold serves the reader
        // and the manager until the manager takes the clipboard, then ends at once.
        let (requests, _, took, _, _) = run(mixed, Done::Plasma, true, handover);
        assert!(requests.iter().any(|request| {
            request[0] == CHANGE_PROPERTY_REQUEST
                && word(request, 4) == READER
                && word(request, 8) == READER_TEXT
                && &request[24..] == b"text"
        }));
        assert_eq!(
            set(&requests, SAVED),
            [b"text".to_vec()],
            "the manager that said None first did not get the text"
        );
        assert!(
            took < handover,
            "None, then taken: the hold ended {took:?} after the close"
        );

        // None, and nothing asked for: the hold serves until the viewer's close's deadline, as a
        // manager that says None may yet ask, inside the 50 ms that a quit may take.
        let (requests, _, took, _, _) = run(mixed, Done::Refused, true, CLOSE);
        assert!(set(&requests, SAVED).is_empty());
        assert!(
            took >= CLOSE && took < quit,
            "refused: the hold ended {took:?} after the close"
        );

        // Done, but never taken: the hold serves until its time runs out.
        let unoffered = |_: &Atoms| vec![STRING, UNSUPPORTED];
        let (requests, atoms, took, _, _) = run(unoffered, Done::Early, false, handover);
        assert!(set(&requests, SAVED).is_empty() && set(&requests, UNSUPPORTED).is_empty());
        assert_eq!(words(&set(&requests, PAIRS)[0]), [0, UNSUPPORTED]);
        assert_eq!(told(&requests, atoms[&b"MULTIPLE"[..]]), [PAIRS]);
        assert!(took >= handover);

        let (requests, _, took, _, _) = run(mixed, Done::Early, false, handover);
        assert_eq!(set(&requests, SAVED), [b"text".to_vec()]);
        assert!(
            took >= handover,
            "the hold ended after {took:?} without the manager taking ownership"
        );

        // Never answered, by a manager that has stopped: the hold ends at the viewer's close's
        // deadline, inside the 50 ms that a quit may take, with the rest of the quit.
        let (requests, _, took, _, _) = run(mixed, Done::Never, false, CLOSE);
        assert!(set(&requests, SAVED).is_empty());
        assert!(
            took >= CLOSE && took < quit,
            "stalled: the hold ended {took:?} after the close"
        );
    }

    /// The hold refuses a request for a time before it took the clipboard, or past the X server's
    /// time now, as one a day ahead (r9 #20), and serves one at CurrentTime. It refuses a property
    /// that the X server did not write: alone, or as a pair of MULTIPLE, which it writes back with
    /// None for its target, as it does a pair that names the property that holds the pairs, which
    /// its text would write over; and it converts the other pairs. It refuses MULTIPLE whole
    /// unless its pairs are a whole number of pairs of type ATOM_PAIR, and converts each of more
    /// pairs than one read of the property brings (r9 #21), up to the most a client may name. All
    /// on an X server 40 ms a round trip away, as a remote display may be: as the review found it
    /// (r9 #21), the hold heard whether each of 65 pairs was written a round trip at a time, past
    /// its time to answer, and gave up; it hears of them all in one.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_the_hold_refuses_stale_times_unwritten_properties_and_malformed_pairs() {
        use std::{collections::HashMap, sync::mpsc};
        use x11rb::protocol::xproto::{
            CHANGE_PROPERTY_REQUEST, GET_SELECTION_OWNER_REQUEST, GetSelectionOwnerReply,
            SEND_EVENT_REQUEST, SET_SELECTION_OWNER_REQUEST,
        };

        const REQUESTOR: u32 = 0x300;
        // An atom that the X server never made: a write to it fails with BadAtom.
        const BAD: u32 = 0x7fff;
        const BAD_ATOM: u8 = 5;
        // MULTIPLE's pairs: one word, of type ATOM_PAIR; a pair of type ATOM; pairs of type
        // ATOM_PAIR, one of which names BAD; and pairs one of which names the property that holds
        // them, ALIAS.
        const ODD: u32 = 0x401;
        const TYPED: u32 = 0x402;
        const MIXED: u32 = 0x403;
        const GOOD: u32 = 0x404;
        const STALE: u32 = 0x405;
        const NOW: u32 = 0x406;
        const ALIAS: u32 = 0x407;
        const ALIAS_TEXT: u32 = 0x408;
        const FUTURE: u32 = 0x409;
        // 65 pairs, each with a property of its own; and more than a client may name at once.
        const MANY: u32 = 0x40a;
        const TOO_MANY: u32 = 0x40b;
        const MANY_PAIRS: u32 = 65;
        const DAY: u32 = 86_400_000;
        const ROUND_TRIP: Duration = Duration::from_millis(40);
        let word =
            |request: &[u8], at: usize| u32::from_ne_bytes(request[at..at + 4].try_into().unwrap());
        let (display, peer) = x11_display();
        let (stream, server, _bell) = x11_socket(Instant::now() + Duration::from_secs(20));
        // Each answer comes a round trip after its request, though the requests after it come in
        // meanwhile.
        let (answers, due) = mpsc::channel::<(Instant, Vec<u8>)>();
        let mut away = server.try_clone().unwrap();
        let delays = thread::spawn(move || {
            for (at, answer) in due {
                thread::sleep(at.saturating_duration_since(Instant::now()));
                if away.write_all(&answer).is_err() {
                    break;
                }
            }
        });
        let (heard, hears) = mpsc::channel();
        let server = thread::spawn(move || {
            let mut atoms = HashMap::new();
            let mut owner = 0;
            x11_server(server, move |request, sequence| {
                let _ = heard.send(request.to_vec());
                let mut answer = match request[0] {
                    INTERN_ATOM_REQUEST => {
                        let length = usize::from(u16::from_ne_bytes([request[4], request[5]]));
                        atoms.insert(request[8..8 + length].to_vec(), 0x200 + u32::from(sequence));
                        x11_owner(request, sequence, b"", Instant::now())
                    }
                    CHANGE_PROPERTY_REQUEST if word(request, 8) == atoms[&b"TIMESTAMP"[..]] => {
                        x11_clock(sequence, word(request, 4), word(request, 8))
                    }
                    CHANGE_PROPERTY_REQUEST if word(request, 8) == BAD => {
                        x11_error(BAD_ATOM, sequence, CHANGE_PROPERTY_REQUEST)
                    }
                    SET_SELECTION_OWNER_REQUEST => {
                        owner = word(request, 4);
                        let clipboard = word(request, 8);
                        let multiple = atoms[&b"MULTIPLE"[..]];
                        let utf8 = atoms[&b"UTF8_STRING"[..]];
                        [
                            (X11_TIME, multiple, ODD),
                            (X11_TIME, multiple, TYPED),
                            (X11_TIME, multiple, MIXED),
                            (X11_TIME, utf8, BAD),
                            (X11_TIME - 1, utf8, STALE),
                            (0, utf8, NOW),
                            (X11_TIME, multiple, ALIAS),
                            (X11_TIME + DAY, utf8, FUTURE),
                            (X11_TIME, multiple, MANY),
                            (X11_TIME, multiple, TOO_MANY),
                        ]
                        .into_iter()
                        .flat_map(|(time, target, property)| {
                            x11_asks(
                                sequence, time, owner, REQUESTOR, clipboard, target, property,
                            )
                        })
                        .collect()
                    }
                    GET_SELECTION_OWNER_REQUEST => GetSelectionOwnerReply {
                        sequence,
                        length: 0,
                        owner: if word(request, 4) == atoms[&b"CLIPBOARD"[..]] {
                            owner
                        } else {
                            0
                        },
                    }
                    .serialize()
                    .to_vec(),
                    GET_PROPERTY_REQUEST => {
                        let (pair, utf8) = (atoms[&b"ATOM_PAIR"[..]], atoms[&b"UTF8_STRING"[..]]);
                        let (type_, pairs) = match word(request, 8) {
                            ODD => (pair, vec![utf8]),
                            TYPED => (AtomEnum::ATOM.into(), vec![utf8, GOOD]),
                            MIXED => (pair, vec![utf8, BAD, utf8, GOOD]),
                            ALIAS => (pair, vec![utf8, ALIAS, utf8, ALIAS_TEXT]),
                            MANY => (
                                pair,
                                (0..MANY_PAIRS).flat_map(|at| [utf8, 0x1000 + at]).collect(),
                            ),
                            TOO_MANY => {
                                (pair, (0..1025).flat_map(|at| [utf8, 0x2000 + at]).collect())
                            }
                            property => panic!("the hold read {property:#x}"),
                        };
                        // The page that the request asks for, by its offset and length in words.
                        let (offset, length) = (word(request, 16), word(request, 20));
                        let page: Vec<u32> = pairs
                            .iter()
                            .copied()
                            .skip(offset as usize)
                            .take(length as usize)
                            .collect();
                        let count = u32::try_from(page.len()).unwrap();
                        let after = u32::try_from(pairs.len()).unwrap() - offset - count;
                        GetPropertyReply {
                            format: 32,
                            sequence,
                            length: count,
                            type_,
                            bytes_after: 4 * after,
                            value_len: count,
                            value: page.iter().flat_map(|atom| atom.to_ne_bytes()).collect(),
                        }
                        .serialize()
                    }
                    GET_INPUT_FOCUS_REQUEST => x11_synced(sequence),
                    _ => return Vec::new(),
                };
                answer.resize(answer.len().max(32), 0);
                let _ = answers.send((Instant::now() + ROUND_TRIP, answer));
                Vec::new()
            })
        });
        let conn = x11::setup(stream, &display, &peer, None).expect("the server refused");
        let holder = x11::Holder::new(conn, 0).expect("the hold had no window");
        let hold = x11::Hold::start(holder).expect("the hold had no thread");
        assert!(hold.take("text", Instant::now() + Duration::from_secs(20)));
        let mut requests: Vec<Vec<u8>> = Vec::new();
        while requests
            .iter()
            .filter(|request| request[0] == SEND_EVENT_REQUEST)
            .count()
            < 10
        {
            requests.push(
                hears
                    .recv_timeout(Duration::from_secs(20))
                    .expect("no answer"),
            );
        }
        let atom = |name: &[u8]| {
            let index = requests
                .iter()
                .position(|request| {
                    request[0] == INTERN_ATOM_REQUEST
                        && request.get(8..8 + name.len()) == Some(name)
                        && usize::from(u16::from_ne_bytes([request[4], request[5]])) == name.len()
                })
                .unwrap();
            0x200 + u32::try_from(index + 1).unwrap()
        };
        let told: Vec<_> = requests
            .iter()
            .filter(|request| request[0] == SEND_EVENT_REQUEST)
            .map(|request| word(request, 12 + 20))
            .collect();
        assert_eq!(
            told,
            [NONE, NONE, MIXED, NONE, NONE, NOW, ALIAS, NONE, MANY, NONE]
        );
        let written: Vec<_> = requests
            .iter()
            .filter(|request| {
                request[0] == CHANGE_PROPERTY_REQUEST && word(request, 4) == REQUESTOR
            })
            .map(|request| (word(request, 8), word(request, 12), request[24..].to_vec()))
            .collect();
        let utf8 = atom(b"UTF8_STRING");
        let pairs = [NONE, BAD, utf8, GOOD].map(u32::to_ne_bytes).concat();
        let aliased = [NONE, ALIAS, utf8, ALIAS_TEXT]
            .map(u32::to_ne_bytes)
            .concat();
        let mut expected = vec![
            (BAD, utf8, b"text".to_vec()),
            (GOOD, utf8, b"text".to_vec()),
            (MIXED, atom(b"ATOM_PAIR"), pairs),
            (BAD, utf8, b"text".to_vec()),
            (NOW, utf8, b"text".to_vec()),
            (ALIAS_TEXT, utf8, b"text".to_vec()),
            (ALIAS, atom(b"ATOM_PAIR"), aliased),
        ];
        // Each of the many converts, and none failed, so their pairs stay as the client wrote
        // them.
        expected.extend((0..MANY_PAIRS).map(|at| (0x1000 + at, utf8, b"text".to_vec())));
        assert_eq!(written, expected);
        hold.close(Instant::now() + Duration::from_secs(5));
        drop(hold);
        server.join().unwrap();
        delays.join().unwrap();
    }

    /// A request at a time past the last that the X server told the hold is refused unless the
    /// server's time now has reached it, whatever the hold's own clock says, as the server's clock
    /// may count coarser than the hold's, lag, or drift behind it: here it stands still. As the
    /// review found it (r9 #20), the hold took its own clock's word for a time 2 ms short of what
    /// that clock had counted; and, as a review of r11 found, for one a millisecond past the
    /// server's time, inside the room it left for the server's clock to lag. One at the time it
    /// took the clipboard, which the server told it, it serves without asking.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_the_hold_asks_the_server_of_a_time_past_the_last_the_server_told_it() {
        use std::{collections::HashMap, sync::mpsc};
        use x11rb::protocol::xproto::{
            CHANGE_PROPERTY_REQUEST, GET_SELECTION_OWNER_REQUEST, GetSelectionOwnerReply,
            SEND_EVENT_REQUEST, SET_SELECTION_OWNER_REQUEST,
        };

        const REQUESTOR: u32 = 0x300;
        // The properties of a request 2 ms short of what the hold's clock has counted since it
        // took the clipboard, of one a millisecond past the time it took it, and of one at that
        // time.
        const JUST: u32 = 0x401;
        const NEXT: u32 = 0x402;
        const TAKEN: u32 = 0x403;
        let word =
            |request: &[u8], at: usize| u32::from_ne_bytes(request[at..at + 4].try_into().unwrap());
        let (display, peer) = x11_display();
        let (stream, server, _bell) = x11_socket(Instant::now() + Duration::from_secs(20));
        let mut before = server.try_clone().unwrap();
        let (heard, hears) = mpsc::channel();
        let server = thread::spawn(move || {
            let mut atoms = HashMap::new();
            let mut owner = 0;
            // When the server first told its time, which stands still at X11_TIME.
            let mut told = None;
            x11_server(server, move |request, sequence| {
                let _ = heard.send(request.to_vec());
                let mut answer = match request[0] {
                    INTERN_ATOM_REQUEST => {
                        let length = usize::from(u16::from_ne_bytes([request[4], request[5]]));
                        atoms.insert(request[8..8 + length].to_vec(), 0x200 + u32::from(sequence));
                        x11_owner(request, sequence, b"", Instant::now())
                    }
                    CHANGE_PROPERTY_REQUEST if word(request, 8) == atoms[&b"TIMESTAMP"[..]] => {
                        told.get_or_insert_with(Instant::now);
                        x11_clock(sequence, word(request, 4), word(request, 8))
                    }
                    SET_SELECTION_OWNER_REQUEST => {
                        owner = word(request, 4);
                        return Vec::new();
                    }
                    GET_SELECTION_OWNER_REQUEST => {
                        let clipboard = atoms[&b"CLIPBOARD"[..]];
                        let asked = word(request, 4);
                        let mut reply = GetSelectionOwnerReply {
                            sequence,
                            length: 0,
                            owner: if asked == clipboard { owner } else { 0 },
                        }
                        .serialize()
                        .to_vec();
                        reply.resize(32, 0);
                        if asked != clipboard {
                            return reply;
                        }
                        // The hold has the clipboard: 50 ms on, the requests come.
                        before.write_all(&reply).unwrap();
                        thread::sleep(Duration::from_millis(50));
                        let counted = told.map_or(0, |told: Instant| told.elapsed().as_millis());
                        let just = X11_TIME + u32::try_from(counted).unwrap() - 2;
                        let utf8 = atoms[&b"UTF8_STRING"[..]];
                        return [(just, JUST), (X11_TIME + 1, NEXT), (X11_TIME, TAKEN)]
                            .into_iter()
                            .flat_map(|(time, property)| {
                                x11_asks(
                                    sequence, time, owner, REQUESTOR, clipboard, utf8, property,
                                )
                            })
                            .collect();
                    }
                    GET_INPUT_FOCUS_REQUEST => x11_synced(sequence),
                    _ => return Vec::new(),
                };
                answer.resize(answer.len().max(32), 0);
                answer
            })
        });
        let conn = x11::setup(stream, &display, &peer, None).expect("the server refused");
        let holder = x11::Holder::new(conn, 0).expect("the hold had no window");
        let hold = x11::Hold::start(holder).expect("the hold had no thread");
        assert!(hold.take("text", Instant::now() + Duration::from_secs(20)));
        let mut answered = Vec::new();
        while answered.len() < 3 {
            let request = hears
                .recv_timeout(Duration::from_secs(20))
                .expect("no answer");
            if request[0] == SEND_EVENT_REQUEST {
                answered.push(word(&request, 12 + 20));
            }
        }
        assert_eq!(answered, [NONE, NONE, TAKEN]);
        hold.close(Instant::now() + Duration::from_secs(5));
        drop(hold);
        server.join().unwrap();
    }

    /// A paste's read on X11 asks the clipboard's owner for the text only while the watch still
    /// finds the owner that the paste's look found: not at all if another took the clipboard
    /// since, and for nothing if another took it before the X server took the ask, which the read
    /// learns from a round trip after the ask, as the server takes requests in turn. Otherwise it
    /// brings the text.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_a_read_asks_only_while_the_clipboard_has_the_owner_its_paste_found() {
        let (display, peer) = x11_display();
        // Whether the clipboard has the paste's owner just before the ask, and once the server
        // took it.
        for (before, after) in [(false, true), (true, false), (true, true)] {
            let (stream, server, _bell) = x11_socket(Instant::now() + Duration::from_secs(20));
            let server = thread::spawn(move || {
                let mut asked = Vec::new();
                x11_server(server, |request, sequence| {
                    asked.push(request[0]);
                    x11_owner(request, sequence, b"text", Instant::now())
                });
                asked
            });
            let conn = x11::setup(stream, &display, &peer, None).expect("the server refused");
            let looks = std::cell::Cell::new(0);
            let still = || {
                looks.set(looks.get() + 1);
                if looks.get() == 1 { before } else { after }
            };
            let mut text = Vec::new();
            let fetched = x11::fetch(&conn, 0, b"CLIPBOARD", b"UTF8_STRING", Some(&still), |page| {
                text.extend(page);
                true
            });
            drop(conn);
            let asked = server.join().unwrap();
            let at = |opcode| asked.iter().position(|&asked| asked == opcode);
            if !before {
                assert!(
                    fetched.is_none() && at(CONVERT_SELECTION_REQUEST).is_none(),
                    "a read asked an owner that took the clipboard after its paste"
                );
                assert_eq!(looks.get(), 1);
                continue;
            }
            assert!(matches!(
                (at(CONVERT_SELECTION_REQUEST), at(GET_INPUT_FOCUS_REQUEST)),
                (Some(converted), Some(synced)) if converted < synced
            ));
            assert_eq!(looks.get(), 2);
            if after {
                assert!(
                    fetched.is_some() && text == b"text",
                    "the read brought nothing"
                );
            } else {
                assert!(
                    fetched.is_none() && at(GET_PROPERTY_REQUEST).is_none(),
                    "a read took the text of an owner that took the clipboard after its paste"
                );
            }
        }
    }

    /// As a review of r12 found it: the same window took the clipboard anew, for a text of its
    /// own, and a paste shared the read of the text before, as the X server named the same owner.
    /// The watch counts each change of the clipboard's owner that the X server tells, as XFixes
    /// has it, also by a window that owned it already, and a look finds the count as the server
    /// told it before it answered who owns the clipboard: looks with no change between find the
    /// same, and one after a change, by any window, another. Where the server has no XFixes,
    /// there is no watch: nothing then tells a paste who owned the clipboard as it was asked for.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_the_watch_counts_each_change_of_owner_also_by_the_same_window() {
        use x11rb::protocol::{
            xfixes,
            xproto::{
                GET_SELECTION_OWNER_REQUEST, GetSelectionOwnerReply, QUERY_EXTENSION_REQUEST,
                QueryExtensionReply,
            },
        };

        const XFIXES: u8 = 140;
        const FIRST_EVENT: u8 = 90;
        const WINDOW: u32 = 0x600;
        // The windows that take the clipboard before each look: none, the owner anew, none, and
        // another window and the owner again.
        let taken: [&[u32]; 4] = [&[], &[WINDOW], &[], &[0x700, WINDOW]];
        let (display, peer) = x11_display();
        for fixes in [true, false] {
            let (stream, server, _bell) = x11_socket(Instant::now() + Duration::from_secs(20));
            let server = thread::spawn(move || {
                let mut looks = 0;
                let mut selected = false;
                x11_server(server, |request, sequence| {
                    let mut answer = match request[0] {
                        QUERY_EXTENSION_REQUEST => QueryExtensionReply {
                            sequence,
                            length: 0,
                            present: fixes,
                            major_opcode: XFIXES,
                            first_event: FIRST_EVENT,
                            first_error: 150,
                        }
                        .serialize()
                        .to_vec(),
                        XFIXES if request[1] == xfixes::QUERY_VERSION_REQUEST => {
                            xfixes::QueryVersionReply {
                                sequence,
                                length: 0,
                                major_version: 5,
                                minor_version: 0,
                            }
                            .serialize()
                            .to_vec()
                        }
                        XFIXES if request[1] == xfixes::SELECT_SELECTION_INPUT_REQUEST => {
                            selected = true;
                            return Vec::new();
                        }
                        GET_SELECTION_OWNER_REQUEST => {
                            let mut answer = Vec::new();
                            // Without XFixes, the server tells of no change.
                            for &owner in taken[looks].iter().filter(|_| fixes) {
                                assert!(selected, "the watch looked before it selected changes");
                                answer.extend(<[u8; 32]>::from(xfixes::SelectionNotifyEvent {
                                    response_type: FIRST_EVENT + xfixes::SELECTION_NOTIFY_EVENT,
                                    subtype: xfixes::SelectionEvent::SET_SELECTION_OWNER,
                                    sequence,
                                    window: 0x100,
                                    owner,
                                    selection: u32::from_ne_bytes(
                                        request[4..8].try_into().unwrap(),
                                    ),
                                    timestamp: 0,
                                    selection_timestamp: 0,
                                }));
                            }
                            looks += 1;
                            let mut reply = GetSelectionOwnerReply {
                                sequence,
                                length: 0,
                                owner: WINDOW,
                            }
                            .serialize()
                            .to_vec();
                            reply.resize(32, 0);
                            answer.extend(reply);
                            return answer;
                        }
                        _ => return x11_owner(request, sequence, b"", Instant::now()),
                    };
                    answer.resize(answer.len().max(32), 0);
                    answer
                });
            });
            let conn = x11::setup(stream, &display, &peer, None).expect("the server refused");
            let watch = x11::Watch::new(conn, 0);
            if !fixes {
                assert!(watch.is_none(), "a watch was set up without XFixes");
                server.join().unwrap();
                continue;
            }
            let mut watch = watch.expect("the watch was not set up");
            let deadline = Instant::now() + Duration::from_secs(20);
            let found: Vec<_> = (0..taken.len())
                .map(|_| watch.look(deadline).expect("the look failed"))
                .collect();
            drop(watch);
            server.join().unwrap();
            let changes: Vec<_> = found
                .iter()
                .map(|Owner::Counted { changes, .. }| *changes)
                .collect();
            assert_eq!(changes, [0, 1, 1, 3]);
            assert_eq!(found[1], found[2]);
            assert_ne!(found[0], found[1]);
        }
    }

    /// As a review of r11 found it: a hold that had the clipboard, asked for `STRING`, a target
    /// that it never offers, at a time past the last that the X server told it, while another
    /// client held the server, asked the server for its time first, ended once that time did not
    /// come in the 2 s that it has to answer, and the clipboard lost its owner and its text. It
    /// refuses such a request at once, and asks the server nothing. A request for its text at such
    /// a time, while the server tells no time, it refuses once its time to answer runs out, and
    /// keeps the clipboard: the next request for its text it serves, by the time that the server
    /// tells for it, though the time that it asked for before, which would refuse it, comes only
    /// meanwhile.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_the_hold_keeps_the_clipboard_while_the_server_tells_no_time() {
        use std::{collections::HashMap, sync::mpsc};
        use x11rb::protocol::xproto::{
            CHANGE_PROPERTY_REQUEST, GET_SELECTION_OWNER_REQUEST, GetSelectionOwnerReply,
            PROPERTY_NOTIFY_EVENT, Property, PropertyNotifyEvent, SEND_EVENT_REQUEST,
            SET_SELECTION_OWNER_REQUEST,
        };

        const REQUESTOR: u32 = 0x300;
        // The properties of the request for STRING, of the request for the text that waits for
        // the server's time, and of the one after it.
        const UNOFFERED: u32 = 0x401;
        const STALLED: u32 = 0x402;
        const SERVED: u32 = 0x403;
        // A second past the time that the hold took the clipboard at.
        const LATER: u32 = X11_TIME + 1000;
        const TEXT: &str = "Team ⭐";
        let word =
            |request: &[u8], at: usize| u32::from_ne_bytes(request[at..at + 4].try_into().unwrap());
        let (display, peer) = x11_display();
        let (stream, server, _bell) = x11_socket(Instant::now() + Duration::from_secs(20));
        let (heard, hears) = mpsc::channel();
        let server = thread::spawn(move || {
            let mut atoms = HashMap::new();
            let mut owner = 0;
            let mut taken = 0;
            // The numbers of the hold's asks for the server's time.
            let mut clocks = Vec::new();
            let mut told = 0;
            x11_server(server, move |request, sequence| {
                let _ = heard.send((request.to_vec(), Instant::now()));
                let clipboard = atoms.get(&b"CLIPBOARD"[..]).copied().unwrap_or(NONE);
                match request[0] {
                    INTERN_ATOM_REQUEST => {
                        let length = usize::from(u16::from_ne_bytes([request[4], request[5]]));
                        atoms.insert(request[8..8 + length].to_vec(), 0x200 + u32::from(sequence));
                        x11_owner(request, sequence, b"", Instant::now())
                    }
                    CHANGE_PROPERTY_REQUEST if word(request, 8) == atoms[&b"TIMESTAMP"[..]] => {
                        let (window, atom) = (word(request, 4), word(request, 8));
                        clocks.push(sequence);
                        match clocks.len() {
                            // As the hold takes the clipboard, the server tells its time at once.
                            1 => x11_clock(sequence, window, atom),
                            // Another client holds the server: it tells nothing.
                            2 => Vec::new(),
                            // It went on, and told the time that the hold asked for before, as
                            // it went on, before the time now.
                            _ => {
                                let mut told = x11_clock(clocks[1], window, atom);
                                told.extend(<[u8; 32]>::from(PropertyNotifyEvent {
                                    response_type: PROPERTY_NOTIFY_EVENT,
                                    sequence,
                                    window,
                                    atom,
                                    time: LATER + 10,
                                    state: Property::NEW_VALUE,
                                }));
                                told
                            }
                        }
                    }
                    SET_SELECTION_OWNER_REQUEST => {
                        owner = word(request, 4);
                        taken += 1;
                        assert_eq!(taken, 1, "the hold took the clipboard again");
                        Vec::new()
                    }
                    GET_SELECTION_OWNER_REQUEST => {
                        let asked = word(request, 4);
                        let mut reply = GetSelectionOwnerReply {
                            sequence,
                            length: 0,
                            owner: if asked == clipboard { owner } else { NONE },
                        }
                        .serialize()
                        .to_vec();
                        reply.resize(32, 0);
                        if asked == clipboard {
                            // The hold has the clipboard: a client asks it for STRING.
                            let string = AtomEnum::STRING.into();
                            reply.extend(x11_asks(
                                sequence, LATER, owner, REQUESTOR, clipboard, string, UNOFFERED,
                            ));
                        }
                        reply
                    }
                    SEND_EVENT_REQUEST => {
                        told += 1;
                        if told > 1 {
                            return Vec::new();
                        }
                        // Once refused STRING, clients ask for the text, one after another.
                        let utf8 = atoms[&b"UTF8_STRING"[..]];
                        [STALLED, SERVED]
                            .into_iter()
                            .flat_map(|property| {
                                x11_asks(
                                    sequence, LATER, owner, REQUESTOR, clipboard, utf8, property,
                                )
                            })
                            .collect()
                    }
                    GET_INPUT_FOCUS_REQUEST => x11_synced(sequence),
                    _ => Vec::new(),
                }
            })
        });
        let conn = x11::setup(stream, &display, &peer, None).expect("the server refused");
        let holder = x11::Holder::new(conn, 0).expect("the hold had no window");
        let hold = x11::Hold::start(holder).expect("the hold had no thread");
        assert!(hold.take(TEXT, Instant::now() + Duration::from_secs(20)));
        let mut requests: Vec<(Vec<u8>, Instant)> = Vec::new();
        let answers = |requests: &[(Vec<u8>, Instant)]| {
            requests
                .iter()
                .filter(|(request, _)| request[0] == SEND_EVENT_REQUEST)
                .count()
        };
        while answers(&requests) < 3 {
            let request = hears
                .recv_timeout(Duration::from_secs(20))
                .expect("no answer");
            requests.push(request);
        }
        assert!(!hold.ended.is_closed(), "the hold ended");
        let of = |opcode| {
            requests
                .iter()
                .filter(move |(request, _)| request[0] == opcode)
        };
        let told: Vec<_> = of(SEND_EVENT_REQUEST).collect();
        let told_property: Vec<_> = told
            .iter()
            .map(|(request, _)| word(request, 12 + 20))
            .collect();
        assert_eq!(told_property, [NONE, NONE, SERVED]);
        let clocks: Vec<_> = of(CHANGE_PROPERTY_REQUEST)
            .filter(|(request, _)| word(request, 4) != REQUESTOR)
            .collect();
        assert_eq!(clocks.len(), 3);
        // STRING, refused at once, asked the server nothing.
        let (_, asked_string) = of(GET_SELECTION_OWNER_REQUEST).next().unwrap();
        assert!(
            told[0].1 < clocks[1].1,
            "the hold asked the time for STRING"
        );
        let refused = told[0].1.duration_since(*asked_string);
        assert!(refused < Duration::from_secs(1), "{refused:?}");
        // The text, refused once the time to answer it ran out.
        let waited = told[1].1.duration_since(clocks[1].1);
        assert!(
            (WRITE - Duration::from_millis(100)..WRITE + Duration::from_secs(1)).contains(&waited),
            "{waited:?}"
        );
        let given: Vec<_> = of(CHANGE_PROPERTY_REQUEST)
            .filter(|(request, _)| word(request, 4) == REQUESTOR)
            .collect();
        assert_eq!(given.len(), 1);
        assert_eq!(word(&given[0].0, 8), SERVED);
        assert_eq!(&given[0].0[24..24 + TEXT.len()], TEXT.as_bytes());
        hold.close(Instant::now() + Duration::from_secs(5));
        drop(hold);
        server.join().unwrap();
    }

    /// As a review of r12 found it: a hold that had the clipboard handed its text over to a
    /// request at CurrentTime while another client held the X server for 2.15 s, past the 2 s
    /// that the hold has to answer; the server did not say in time whether it had written the
    /// requestor's property, the hold took that for the end of its connection, and ended, and the
    /// clipboard lost its owner and its text. So it did for TARGETS, and at times for the first
    /// of two requests made at once at a time that the server had told. The hold takes a write
    /// that the server does not answer for in time as written, as the server writes it before it
    /// hands over the notice that names it, and serves on: each request, held up or not, hears
    /// that its property holds what it asked for, a request after them is served at once, and
    /// the hold takes the clipboard once only.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_the_hold_serves_on_while_the_server_is_held_past_its_time_to_answer() {
        use std::{collections::HashMap, sync::mpsc};
        use x11rb::protocol::xproto::{
            CHANGE_PROPERTY_REQUEST, GET_SELECTION_OWNER_REQUEST, GetSelectionOwnerReply,
            PROPERTY_NOTIFY_EVENT, Property, PropertyNotifyEvent, SEND_EVENT_REQUEST,
            SET_SELECTION_OWNER_REQUEST,
        };

        const REQUESTOR: u32 = 0x300;
        // The properties of a request for the text and of one for TARGETS, each at CurrentTime,
        // of two for the text made at once at a time past the last that the server told the
        // hold, and of one for the text after them.
        const PROPERTIES: [u32; 5] = [0x401, 0x402, 0x403, 0x404, 0x405];
        // The writes for which the server is held, as another client holds it, before it answers
        // whether it wrote them: past the hold's time to answer.
        const STALLED: [u32; 3] = [0x401, 0x402, 0x403];
        const HELD: Duration = Duration::from_millis(2150);
        const LATER: u32 = X11_TIME + 1000;
        const TEXT: &str = "Team ⭐";
        let word =
            |request: &[u8], at: usize| u32::from_ne_bytes(request[at..at + 4].try_into().unwrap());
        let (display, peer) = x11_display();
        let (stream, server, _bell) = x11_socket(Instant::now() + Duration::from_secs(30));
        let (heard, hears) = mpsc::channel();
        let server = thread::spawn(move || {
            let mut atoms = HashMap::new();
            let mut owner = 0;
            let mut taken = 0;
            let mut looked = 0;
            let mut told = 0;
            let mut stall = false;
            x11_server(server, move |request, sequence| {
                let _ = heard.send((request.to_vec(), Instant::now()));
                let clipboard = atoms.get(&b"CLIPBOARD"[..]).copied().unwrap_or(NONE);
                let asks = |at: &[(u32, &[u8], u32)]| {
                    at.iter()
                        .flat_map(|&(time, target, property)| {
                            x11_asks(
                                sequence,
                                time,
                                owner,
                                REQUESTOR,
                                clipboard,
                                atoms[target],
                                property,
                            )
                        })
                        .collect::<Vec<u8>>()
                };
                match request[0] {
                    INTERN_ATOM_REQUEST => {
                        let length = usize::from(u16::from_ne_bytes([request[4], request[5]]));
                        atoms.insert(request[8..8 + length].to_vec(), 0x200 + u32::from(sequence));
                        x11_owner(request, sequence, b"", Instant::now())
                    }
                    CHANGE_PROPERTY_REQUEST if word(request, 4) == REQUESTOR => {
                        stall = STALLED.contains(&word(request, 8));
                        Vec::new()
                    }
                    CHANGE_PROPERTY_REQUEST => {
                        // The hold asks the time as it takes the clipboard, and once for the
                        // first request at a time past the last that the server told it.
                        let (window, atom) = (word(request, 4), word(request, 8));
                        let mut clock = x11_clock(sequence, window, atom);
                        if owner != 0 {
                            clock = <[u8; 32]>::from(PropertyNotifyEvent {
                                response_type: PROPERTY_NOTIFY_EVENT,
                                sequence,
                                window,
                                atom,
                                time: LATER + 10,
                                state: Property::NEW_VALUE,
                            })
                            .to_vec();
                        }
                        clock
                    }
                    SET_SELECTION_OWNER_REQUEST => {
                        owner = word(request, 4);
                        taken += 1;
                        assert_eq!(taken, 1, "the hold took the clipboard again");
                        Vec::new()
                    }
                    GET_SELECTION_OWNER_REQUEST => {
                        let asked = word(request, 4);
                        let mut reply = GetSelectionOwnerReply {
                            sequence,
                            length: 0,
                            owner: if asked == clipboard { owner } else { NONE },
                        }
                        .serialize()
                        .to_vec();
                        reply.resize(32, 0);
                        if asked == clipboard {
                            looked += 1;
                            if looked == 1 {
                                reply.extend(asks(&[(0, b"UTF8_STRING", PROPERTIES[0])]));
                            }
                        }
                        reply
                    }
                    GET_INPUT_FOCUS_REQUEST => {
                        if std::mem::take(&mut stall) {
                            thread::sleep(HELD);
                        }
                        x11_synced(sequence)
                    }
                    SEND_EVENT_REQUEST => {
                        told += 1;
                        match told {
                            1 => asks(&[(0, b"TARGETS", PROPERTIES[1])]),
                            2 => asks(&[
                                (LATER, b"UTF8_STRING", PROPERTIES[2]),
                                (LATER, b"UTF8_STRING", PROPERTIES[3]),
                            ]),
                            4 => asks(&[(LATER, b"UTF8_STRING", PROPERTIES[4])]),
                            _ => Vec::new(),
                        }
                    }
                    _ => Vec::new(),
                }
            })
        });
        let conn = x11::setup(stream, &display, &peer, None).expect("the server refused");
        let holder = x11::Holder::new(conn, 0).expect("the hold had no window");
        let hold = x11::Hold::start(holder).expect("the hold had no thread");
        assert!(hold.take(TEXT, Instant::now() + Duration::from_secs(20)));
        let mut requests: Vec<(Vec<u8>, Instant)> = Vec::new();
        let answers = |requests: &[(Vec<u8>, Instant)]| {
            requests
                .iter()
                .filter(|(request, _)| request[0] == SEND_EVENT_REQUEST)
                .count()
        };
        while answers(&requests) < PROPERTIES.len() {
            let request = hears
                .recv_timeout(Duration::from_secs(20))
                .expect("no answer");
            requests.push(request);
        }
        assert!(!hold.ended.is_closed(), "the hold ended");
        let of = |opcode| {
            requests
                .iter()
                .filter(move |(request, _)| request[0] == opcode)
        };
        let told: Vec<_> = of(SEND_EVENT_REQUEST)
            .map(|(request, _)| word(request, 12 + 20))
            .collect();
        assert_eq!(told, PROPERTIES);
        let given: Vec<_> = of(CHANGE_PROPERTY_REQUEST)
            .filter(|(request, _)| word(request, 4) == REQUESTOR)
            .collect();
        let written: Vec<_> = given.iter().map(|(request, _)| word(request, 8)).collect();
        assert_eq!(written, PROPERTIES);
        for (request, _) in given
            .iter()
            .filter(|(request, _)| word(request, 8) != PROPERTIES[1])
        {
            assert_eq!(&request[24..24 + TEXT.len()], TEXT.as_bytes());
        }
        // The held requests heard once the hold's time to answer them ran out; the one after them
        // at once.
        let notices: Vec<_> = of(SEND_EVENT_REQUEST).map(|(_, at)| *at).collect();
        let writes: Vec<_> = given.iter().map(|(_, at)| *at).collect();
        for held in 0..STALLED.len() {
            let waited = notices[held].duration_since(writes[held]);
            assert!(waited >= WRITE - Duration::from_millis(100), "{waited:?}");
        }
        let last = notices[4].duration_since(writes[4]);
        assert!(last < Duration::from_secs(1), "{last:?}");
        hold.close(Instant::now() + Duration::from_secs(5));
        drop(hold);
        server.join().unwrap();
    }

    /// A text longer than the X server takes in one request, even with BIG-REQUESTS, as an X
    /// server run with `-maxbigreqsize 1` takes, leaves the clipboard to whoever owns it: the
    /// hold does not take it. One that a request just carries, it takes and hands over whole.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_the_hold_takes_no_text_longer_than_a_request_carries() {
        use std::{collections::HashMap, sync::mpsc};
        use x11rb::protocol::xproto::{
            CHANGE_PROPERTY_REQUEST, GET_SELECTION_OWNER_REQUEST, GetSelectionOwnerReply,
            QUERY_EXTENSION_REQUEST, QueryExtensionReply, SEND_EVENT_REQUEST,
            SET_SELECTION_OWNER_REQUEST,
        };

        // In words, the X server's most with BIG-REQUESTS, 4,194,300 bytes, and that extension's
        // opcode.
        const LIMIT: u32 = (1 << 20) - 1;
        const BIG_REQUESTS: u8 = 133;
        const REQUESTOR: u32 = 0x300;
        const PROPERTY: u32 = 0x400;
        // A ChangeProperty is 6 words, and one more to say its length with BIG-REQUESTS.
        let fits = usize::try_from(LIMIT - 7).unwrap() * 4;
        let word =
            |request: &[u8], at: usize| u32::from_ne_bytes(request[at..at + 4].try_into().unwrap());
        let (display, peer) = x11_display();
        let (stream, server, _bell) = x11_socket(Instant::now() + Duration::from_secs(20));
        let (heard, hears) = mpsc::channel();
        let server = thread::spawn(move || {
            let mut atoms = HashMap::new();
            let mut owner = 0;
            x11_server(server, move |request, sequence| {
                let _ = heard.send(request.to_vec());
                let mut answer = match request[0] {
                    INTERN_ATOM_REQUEST => {
                        let length = usize::from(u16::from_ne_bytes([request[4], request[5]]));
                        atoms.insert(request[8..8 + length].to_vec(), 0x200 + u32::from(sequence));
                        x11_owner(request, sequence, b"", Instant::now())
                    }
                    QUERY_EXTENSION_REQUEST => {
                        assert_eq!(&request[8..20], b"BIG-REQUESTS");
                        QueryExtensionReply {
                            sequence,
                            length: 0,
                            present: true,
                            major_opcode: BIG_REQUESTS,
                            first_event: 0,
                            first_error: 0,
                        }
                        .serialize()
                        .to_vec()
                    }
                    BIG_REQUESTS => {
                        let mut enabled = vec![1, 0];
                        enabled.extend(sequence.to_ne_bytes());
                        enabled.extend(0u32.to_ne_bytes());
                        enabled.extend(LIMIT.to_ne_bytes());
                        enabled
                    }
                    CHANGE_PROPERTY_REQUEST if word(request, 8) == atoms[&b"TIMESTAMP"[..]] => {
                        x11_clock(sequence, word(request, 4), word(request, 8))
                    }
                    SET_SELECTION_OWNER_REQUEST => {
                        owner = word(request, 4);
                        let (clipboard, utf8) = (word(request, 8), atoms[&b"UTF8_STRING"[..]]);
                        x11_asks(
                            sequence, X11_TIME, owner, REQUESTOR, clipboard, utf8, PROPERTY,
                        )
                        .to_vec()
                    }
                    GET_SELECTION_OWNER_REQUEST => GetSelectionOwnerReply {
                        sequence,
                        length: 0,
                        owner: if word(request, 4) == atoms[&b"CLIPBOARD"[..]] {
                            owner
                        } else {
                            0
                        },
                    }
                    .serialize()
                    .to_vec(),
                    GET_INPUT_FOCUS_REQUEST => x11_synced(sequence),
                    _ => return Vec::new(),
                };
                answer.resize(answer.len().max(32), 0);
                answer
            })
        });
        let conn = x11::setup(stream, &display, &peer, None).expect("the server refused");
        let holder = x11::Holder::new(conn, 0).expect("the hold had no window");
        let hold = x11::Hold::start(holder).expect("the hold had no thread");
        let deadline = Instant::now() + Duration::from_secs(20);
        for len in [fits + 1, 4_194_336] {
            assert!(
                !hold.take(&"x".repeat(len), deadline),
                "the hold took {len} bytes, past what a request carries"
            );
        }
        assert!(hold.take(&"y".repeat(fits), deadline));
        let mut requests: Vec<Vec<u8>> = Vec::new();
        while !requests
            .iter()
            .any(|request| request[0] == SEND_EVENT_REQUEST)
        {
            requests.push(
                hears
                    .recv_timeout(Duration::from_secs(20))
                    .expect("no answer"),
            );
        }
        // The clock and the clipboard, each once: for the text that a request carries alone.
        let taken = requests
            .iter()
            .filter(|request| request[0] == SET_SELECTION_OWNER_REQUEST)
            .count();
        let clocks = requests
            .iter()
            .filter(|request| request[0] == CHANGE_PROPERTY_REQUEST && word(request, 20) == 0)
            .count();
        assert_eq!((taken, clocks), (1, 1));
        let given: Vec<_> = requests
            .iter()
            .filter(|request| {
                request[0] == CHANGE_PROPERTY_REQUEST && word(request, 4) == REQUESTOR
            })
            .collect();
        assert!(
            given.len() == 1
                && word(given[0], 8) == PROPERTY
                && given[0][24..].len() == fits
                && given[0][24..].iter().all(|&byte| byte == b'y'),
            "the hold did not hand the text over whole"
        );
        let told = requests.last().unwrap();
        assert_eq!(word(told, 12 + 20), PROPERTY);
        hold.close(Instant::now() + Duration::from_secs(5));
        drop(hold);
        server.join().unwrap();
    }

    /// A read's connection carries the cookie that x11rb would pick from the Xauthority file: the
    /// first `MIT-MAGIC-COOKIE-1` for the server's address, or for any if the entry's family is
    /// the wildcard, and for its display's number, or for any if the entry has none; with no such
    /// entry, or no file to read, it carries none.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_connects_with_the_cookie_that_x11rb_would_pick() {
        const MIT: &[u8] = b"MIT-MAGIC-COOKIE-1";
        let entry = |family: u16, address: &[u8], number: &[u8], name: &[u8], data: &[u8]| {
            let mut entry = family.to_be_bytes().to_vec();
            for part in [address, number, name, data] {
                entry.extend_from_slice(&u16::try_from(part.len()).unwrap().to_be_bytes());
                entry.extend_from_slice(part);
            }
            entry
        };
        // Families as the file has them: an IP address, a local host, and the wildcard.
        let (internet, local, wild) = (0, 256, 65535);
        let file = [
            entry(local, b"other", b"0", MIT, b"other host"),
            entry(internet, b"easl", b"0", MIT, b"other family"),
            entry(local, b"easl", b"1", MIT, b"display 1"),
            entry(local, b"easl", b"0", b"XDM-AUTHORIZATION-1", b"other name"),
            entry(local, b"easl", b"0", MIT, b"display 0"),
            entry(local, b"easl", b"", MIT, b"any display"),
        ]
        .concat();
        let pick = |mut file: &[u8], display| {
            let (name, data) = x11::cookie(&mut file, Family::LOCAL, b"easl", display)?;
            assert_eq!(name, MIT);
            Some(String::from_utf8(data).unwrap())
        };
        assert_eq!(pick(&file, 0).as_deref(), Some("display 0"));
        assert_eq!(pick(&file, 1).as_deref(), Some("display 1"));
        // A display's number is its decimal: 10 is neither 1 nor 0.
        assert_eq!(pick(&file, 10).as_deref(), Some("any display"));
        let wildcard = entry(wild, b"", b"7", MIT, b"wildcard");
        assert_eq!(pick(&wildcard, 7).as_deref(), Some("wildcard"));
        assert_eq!(pick(&wildcard, 8), None);
        // An entry cut short ends the file: one before it still counts, none after it.
        let cut = &file[..file.len() - 1];
        assert_eq!(pick(cut, 0).as_deref(), Some("display 0"));
        assert_eq!(pick(cut, 10), None);
        assert_eq!(pick(&[], 0), None);
        let (display, peer) = x11_display();
        let path = scratch("xauthority");
        fs::write(&path, &file).unwrap();
        let missing = Path::new("/nonexistent/easl-xauthority");
        for (authority, cookie) in [
            (Some(path.as_path()), (MIT.to_vec(), b"display 0".to_vec())),
            (Some(missing), Default::default()),
            (None, Default::default()),
        ] {
            let (stream, server, _bell) = x11_socket(Instant::now() + Duration::from_secs(20));
            let server = thread::spawn(move || x11_server(server, |_, _| Vec::new()));
            let conn = x11::setup(stream, &display, &peer, authority);
            assert!(conn.is_some(), "{authority:?}: the server refused");
            drop(conn);
            assert_eq!(server.join().unwrap(), cookie, "{authority:?}");
        }
        let _ = fs::remove_file(path);
    }

    /// A connection takes the first cookie in the Xauthority file that fits once it has read it,
    /// as x11rb does, without waiting for the rest of the file: here a FIFO whose writer, having
    /// written that entry, holds it open and writes no more.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_takes_the_first_cookie_that_fits_without_waiting_for_the_rest_of_the_file() {
        const MIT: &[u8] = b"MIT-MAGIC-COOKIE-1";
        let (display, peer) = x11_display();
        let fifo = scratch("unended-xauthority");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        // Open to read too, so that opening waits for no reader.
        let mut writer = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fifo)
            .unwrap();
        // A local host's entry, for the server's address and display.
        let mut entry = 256u16.to_be_bytes().to_vec();
        for part in [&b"easl"[..], b"0", MIT, b"first"] {
            entry.extend_from_slice(&u16::try_from(part.len()).unwrap().to_be_bytes());
            entry.extend_from_slice(part);
        }
        writer.write_all(&entry).unwrap();
        let (stream, server, _bell) = x11_socket(Instant::now() + Duration::from_secs(10));
        let server = thread::spawn(move || x11_server(server, |_, _| Vec::new()));
        let conn = x11::setup(stream, &display, &peer, Some(fifo.as_path()));
        assert!(conn.is_some(), "the setup waited for the file to end");
        drop(conn);
        assert_eq!(server.join().unwrap(), (MIT.to_vec(), b"first".to_vec()));
        drop(writer);
        let _ = fs::remove_file(fifo);
    }

    /// Copy's text goes on the pasteboard as plain text, as typed, though it starts as RTF or EPS
    /// does, which `pbcopy` would publish as RTF or EPS: on a pasteboard of the test's own, not
    /// the user's.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_copies_go_on_the_pasteboard_as_plain_text_though_they_start_as_rtf_or_eps() {
        use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
        use objc2_foundation::NSString;
        let own = NSPasteboard::pasteboardWithUniqueName();
        for text in [
            r"{\rtf1\ansi Hello}",
            "%!PS-Adobe-3.0 EPSF-3.0\n",
            "plain ⛄",
        ] {
            assert!(pasteboard::put(&own, &NSString::from_str(text)), "{text:?}");
            // SAFETY: AppKit's constant, which it never changes.
            let plain = own.stringForType(unsafe { NSPasteboardTypeString });
            assert_eq!(plain.map(|plain| plain.to_string()).as_deref(), Some(text));
        }
        // SAFETY: a message that every pasteboard takes, to one that nothing uses after it; it
        // returns nothing, as the test does.
        unsafe { objc2::msg_send![&*own, releaseGlobally] }
    }

    /// Windows keeps each line break as `\r\n`, and text that holds a NUL would end there.
    #[test]
    fn windows_text_breaks_lines_with_carriage_returns_and_refuses_a_nul() {
        let words = |text: &str| String::from_utf16(&unicode_text(text).unwrap()).unwrap();
        assert_eq!(words("a\nb\r\nc ⛄😀\n"), "a\r\nb\r\nc ⛄😀\r\n\0");
        assert_eq!(words(""), "\0");
        assert_eq!(unicode_text("a\0b"), None);
    }
}
