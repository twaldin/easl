//! The user's own Chrome, Chromium or Edge, run headless with a profile that only this app uses: a
//! private one, gone with the browser, for the HTML and video tiles, and a lasting one for each
//! browser profile of the user's web pages. The two never share a process, as an HTML tile is an
//! agent's work and a browser tile holds sign-ins. It speaks the DevTools protocol over a pipe, so
//! it opens no port, and it starts only when a tile needs it.

use super::web_message::{PAYLOAD_BYTES, refused};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use easl_desktop::Link;
use gpui::RenderImage;
use image::ImageFormat;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use smol::{
    Timer,
    channel::{self, Receiver, Sender},
    future,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    lock::Mutex as AsyncMutex,
};
use std::{
    collections::HashMap,
    env,
    future::Future,
    io::{self, Cursor},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

/// The origin that every page here has. No name resolves under `.invalid`: what a page asks of it,
/// the viewer answers.
pub(super) const ORIGIN: &str = "https://canvas-kit.easl.invalid";
/// Names the program to run instead of looking for an installed one.
const BROWSER: &str = "EASL_BROWSER";
/// How long the browser stays after its last page.
const IDLE: Duration = if cfg!(test) { Duration::from_millis(50) } else { Duration::from_secs(60) };
const LAUNCH: Duration = Duration::from_secs(20);
const CALL: Duration = Duration::from_secs(10);
/// The same for a tile's own page, which nobody waits for: a busy machine takes its time.
const PATIENT_CALL: Duration = Duration::from_secs(40);
const CLOSE: Duration = Duration::from_secs(2);
/// A lasting profile is written as its browser closes: a browser that is killed loses the last
/// sign-ins.
#[cfg(unix)]
const CLOSE_PROFILE: Duration = Duration::from_secs(10);
/// The largest message that is read from the browser, and how much is kept of the end of a larger one.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;
const TAIL: usize = 256;
/// The most pixels that a page is drawn with, live or still: a 4K display's.
pub(super) const PIXELS: f64 = 3840. * 2160.;
/// The same of a picture that `view.render` gives, and the longest side that the browser draws whole.
pub(super) const RENDERED: f64 = 32_000_000.;
pub(super) const LONGEST: f64 = 16_384.;
/// The most a page's events can wait here, and hold. A page that floods them is stopped.
const EVENTS: usize = 4096;
const EVENT_BYTES: usize = 2 * MAX_MESSAGE;
/// Pages that are drawn at once. Most of the time that one takes, it waits for its page to settle.
pub(super) const DRAWN: usize = 4;
/// Pages beside those that are laid out or drawn at once for the hosts' calls.
pub(super) const ASKED: usize = 2;
/// Pages that run for the user, those that are ending included.
pub(super) const LIVE: usize = 12;
/// The calls that wait for the browser to read them, at most, and those of one page. The pages
/// being drawn and those that run all fit, so none fills another's part.
const OUTGOING: usize = (DRAWN + ASKED + LIVE) * PAGE_OUTGOING + 128;
const PAGE_OUTGOING: usize = 960;
/// How far down a page is drawn: Swift's `RenderMath.maxContentExtent`.
pub(super) const TALLEST: f64 = 20_000.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Fault {
    /// No browser that can run pages is installed.
    NoBrowser,
    /// The browser, or the page's process, ended.
    Gone,
    Slow,
    Refused(String),
}

pub(super) type Result<T, E = Fault> = std::result::Result<T, E>;

/// `work`, or None once `limit` is over.
pub(super) async fn within<T>(limit: Duration, work: impl Future<Output = T>) -> Option<T> {
    future::or(async { Some(work.await) }, async {
        Timer::after(limit).await;
        None
    })
    .await
}

/// So much of something that may be in use at once.
pub(super) struct Budget(Arc<Mutex<usize>>);

/// A part of a [`Budget`], until it is dropped.
pub(super) struct Share {
    left: Arc<Mutex<usize>>,
    amount: usize,
}

impl Budget {
    pub(super) fn new(most: usize) -> Self {
        Self(Arc::new(Mutex::new(most)))
    }

    /// A part with nothing in it yet.
    pub(super) fn share(&self) -> Share {
        Share { left: self.0.clone(), amount: 0 }
    }

    pub(super) fn take(&self, amount: usize) -> Option<Share> {
        let mut share = self.share();
        share.grow(amount).then_some(share)
    }
}

impl Share {
    /// Takes `more`, or nothing if that is not left.
    pub(super) fn grow(&mut self, more: usize) -> bool {
        let mut left = self.left.lock().unwrap();
        let Some(rest) = left.checked_sub(more) else { return false };
        (*left, self.amount) = (rest, self.amount + more);
        true
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        *self.left.lock().unwrap() += self.amount;
    }
}

/// Runs `work` to its end even if the caller goes away, so that whatever it makes always has an
/// owner: the caller, or else nobody, and then its own `Drop` ends it.
async fn owned<T: Send + 'static>(work: impl Future<Output = Result<T>> + Send + 'static) -> Result<T> {
    let (give, take) = channel::bounded(1);
    smol::spawn(async move { drop(give.try_send(work.await)) }).detach();
    take.recv().await.unwrap_or(Err(Fault::Gone))
}

/// Starts the browser for the first page that needs it and ends it a while after the last.
#[derive(Clone, Default)]
pub(super) struct Engine(Arc<Shared>);

#[derive(Default)]
struct Shared {
    /// The directory of the lasting profile it runs. None: a private one each time.
    profile: Option<PathBuf>,
    client: AsyncMutex<Option<Arc<Client>>>,
    running: Mutex<Running>,
    uses: AtomicUsize,
    /// Counts the leases taken, so that an idle timer can tell that one came and went.
    taken: AtomicU64,
}

/// Every browser that was started: what ends it, and what closes once nothing of it is left.
#[derive(Default)]
struct Running {
    stopped: bool,
    browsers: Vec<(Sender<()>, Receiver<()>)>,
}

/// A video copied here from another host. Its file is gone once the browser ends and nothing plays
/// it, even after a crash: see `web_files::scratch`.
#[derive(Clone)]
pub(super) struct Copied {
    /// The host, the board, its opening there, and the path.
    pub(super) from: (Link, String, Option<String>, String),
    /// Which version of the file it is.
    pub(super) stamp: String,
    pub(super) file: Arc<std::fs::File>,
    pub(super) size: u64,
}

/// Keeps the browser running.
pub(super) struct Lease {
    shared: Weak<Shared>,
    client: Arc<Client>,
}

impl Engine {
    /// The browser of the lasting profile in `dir`. One engine alone may have a directory.
    pub(super) fn profile(dir: PathBuf) -> Self {
        Self(Arc::new(Shared { profile: Some(dir), ..Shared::default() }))
    }

    pub(super) async fn lease(&self, scale: f32) -> Result<Lease> {
        self.lease_from(find_browser, scale).await
    }

    async fn lease_from(&self, find: impl FnOnce() -> Result<PathBuf> + Send + 'static, scale: f32) -> Result<Lease> {
        let shared = self.0.clone();
        owned(async move {
            let mut slot = shared.client.lock().await;
            let client = match &*slot {
                Some(client) if !client.dead() => client.clone(),
                _ => {
                    *slot = None;
                    let client = Client::launch(&find()?, scale, &shared).await?;
                    slot.insert(client).clone()
                }
            };
            shared.uses.fetch_add(1, Ordering::SeqCst);
            shared.taken.fetch_add(1, Ordering::SeqCst);
            Ok(Lease { shared: Arc::downgrade(&shared), client })
        }).await
    }

    /// Removes the browser's data after it has stopped, without removing its interprocess lock.
    pub(super) async fn clear_profile(&self) -> Result<()> {
        let dir = self.0.profile.clone().ok_or(Fault::Gone)?;
        smol::unblock(move || process::Profile::clear(&dir)).await.map_err(|error| Fault::Refused(error.to_string()))
    }

    /// Ends the browser for good, and resolves once its processes and files are gone.
    pub(super) fn stop(&self) -> impl Future<Output = ()> + use<> {
        let shared = self.0.clone();
        async move {
            // A launch holds the list while it starts the process, so none is missed.
            let browsers = smol::unblock(move || {
                let mut running = shared.running.lock().unwrap();
                running.stopped = true;
                std::mem::take(&mut running.browsers)
            }).await;
            for (end, _) in &browsers {
                end.close();
            }
            for (_, gone) in browsers {
                let _ = gone.recv().await;
            }
        }
    }
}

impl Lease {
    /// A private directory that goes away with the browser.
    pub(super) fn dir(&self) -> &Path {
        &self.client.dir
    }

    /// The last copied video.
    pub(super) fn copied(&self) -> &Mutex<Option<Copied>> {
        &self.client.copied
    }

    /// What a browser with a lasting profile says of itself, for the first who asks.
    pub(super) fn told(&self) -> Option<Receiver<Told>> {
        self.client.told.1.lock().unwrap().take()
    }

    pub(super) async fn call(&self, method: &str, params: Value) -> Answer {
        self.client.call(None, method, params).await
    }

    pub(super) fn post(&self, method: &str, params: Value) {
        self.client.post(None, method, params);
    }

    pub(super) fn send(&self, method: &str, params: Value) -> Receiver<Answer> {
        self.client.send(None, method, params)
    }

    pub(super) fn is_over(&self) -> bool {
        self.client.dead()
    }

    /// Another hold on the same browser.
    pub(super) fn again(&self) -> Option<Self> {
        let shared = self.shared.upgrade()?;
        shared.uses.fetch_add(1, Ordering::SeqCst);
        shared.taken.fetch_add(1, Ordering::SeqCst);
        Some(Self { shared: self.shared.clone(), client: self.client.clone() })
    }
}

/// What a browser with a lasting profile says that is not of one page.
pub(super) enum Told {
    /// The browser opened a page that this app did not ask for: it waits to be set up
    /// ([`Page::adopt`]), and the page that opened it may wait with it.
    Popup(Popup),
    /// Of a download, which can outlive its page.
    Event(Event),
}

pub(super) struct Popup {
    session: String,
    target: String,
    events: Receiver<Event>,
    /// The page that opened it. None if it knows of none, as one behind a link that the user opened
    /// aside, or the new tab of a browser shortcut.
    pub(super) opener: Option<String>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some(shared) = self.shared.upgrade() else { return };
        if shared.uses.fetch_sub(1, Ordering::SeqCst) != 1 {
            return;
        }
        let taken = shared.taken.load(Ordering::SeqCst);
        smol::spawn(async move {
            Timer::after(IDLE).await;
            let mut slot = shared.client.lock().await;
            if shared.uses.load(Ordering::SeqCst) == 0
                && shared.taken.load(Ordering::SeqCst) == taken
                && let Some(client) = slot.take()
            {
                client.close().await;
            }
        })
        .detach();
    }
}

pub(super) fn find_browser() -> Result<PathBuf> {
    if let Some(path) = env::var_os(BROWSER) {
        return Some(PathBuf::from(path)).filter(|path| path.is_file()).ok_or(Fault::NoBrowser);
    }
    let home = env::home_dir().unwrap_or_default();
    let installed: Vec<PathBuf> = if cfg!(target_os = "macos") {
        [Path::new("/"), &home].into_iter()
            .flat_map(|root| {
                ["Google Chrome", "Chromium", "Microsoft Edge"]
                    .map(|name| root.join(format!("Applications/{name}.app/Contents/MacOS/{name}")))
            })
            .collect()
    } else if cfg!(windows) {
        // Chrome installs for all users, or for one beside that user's data.
        let roots: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"].iter()
            .filter_map(env::var_os)
            .map(PathBuf::from)
            .filter(|root| root.is_absolute())
            .collect();
        [r"Google\Chrome\Application\chrome.exe", r"Chromium\Application\chrome.exe", r"Microsoft\Edge\Application\msedge.exe"]
            .iter()
            .flat_map(|program| roots.iter().map(move |root| root.join(program)))
            .collect()
    } else {
        const NAMES: [&str; 6] = [
            "google-chrome-stable", "google-chrome", "chromium", "chromium-browser", "microsoft-edge-stable",
            "microsoft-edge",
        ];
        let path = env::var_os("PATH").unwrap_or_default();
        let dirs: Vec<PathBuf> = env::split_paths(&path).filter(|dir| dir.is_absolute()).collect();
        NAMES.iter().flat_map(|name| dirs.iter().map(move |dir| dir.join(name))).collect()
    };
    installed.into_iter().find(|path| path.is_file()).ok_or(Fault::NoBrowser)
}

#[derive(Deserialize)]
struct Wire<'a> {
    id: Option<u64>,
    method: Option<String>,
    #[serde(borrow)]
    params: Option<&'a RawValue>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    error: Option<WireError>,
    #[serde(rename = "sessionId")]
    session: Option<String>,
}

#[derive(Deserialize)]
struct WireError {
    message: String,
}

pub(super) struct Event {
    pub(super) method: String,
    params: Box<RawValue>,
    _held: Share,
}

/// Where a page's events go, and what it may still have waiting: here, and for the browser.
struct Inbox {
    events: Sender<Event>,
    room: Budget,
    calls: Budget,
}

impl Inbox {
    fn new(events: Sender<Event>) -> Self {
        Self { events, room: Budget::new(EVENT_BYTES), calls: Budget::new(PAGE_OUTGOING) }
    }

    /// Whether there was room for it.
    fn put(&self, method: String, params: &RawValue) -> bool {
        self.room.take(params.get().len())
            .is_some_and(|held| self.events.try_send(Event { method, params: params.to_owned(), _held: held }).is_ok())
    }
}

impl Event {
    pub(super) fn params<'a, T: Deserialize<'a>>(&'a self) -> Option<T> {
        serde_json::from_str(self.params.get()).ok()
    }

    pub(super) fn json(&self) -> &str {
        self.params.get()
    }
}

pub(super) type Answer = Result<Box<RawValue>>;

/// Splits what the browser writes into its messages, each of which ends with a NUL. Of one past
/// `most` bytes it keeps only the end.
struct Framing {
    message: Vec<u8>,
    most: usize,
    cut: bool,
}

impl Framing {
    fn new(most: usize) -> Self {
        Self { message: Vec::new(), most, cut: false }
    }

    /// Hands `each` the messages that end in `bytes`, and whether they are whole.
    fn feed(&mut self, mut bytes: &[u8], mut each: impl FnMut(&[u8], bool)) {
        while let Some(end) = bytes.iter().position(|&byte| byte == 0) {
            if self.message.is_empty() && end <= self.most {
                each(&bytes[..end], true);
            } else {
                self.extend(&bytes[..end]);
                each(&self.message, !self.cut);
                self.message.clear();
                self.cut = false;
            }
            bytes = &bytes[end + 1..];
        }
        self.extend(bytes);
    }

    fn extend(&mut self, bytes: &[u8]) {
        self.message.extend_from_slice(bytes);
        if self.cut || self.message.len() > self.most {
            self.cut = true;
            self.message.drain(..self.message.len().saturating_sub(TAIL));
            self.message.shrink_to(TAIL);
        }
    }
}

/// The session that a cut message is of. The browser writes it last, and what a page says is quoted
/// inside of what comes before.
fn session_at_end(message: &[u8]) -> Option<&str> {
    let rest = message.strip_suffix(b"\"}")?;
    let (key, session) = rest.split_at(rest.iter().rposition(|&byte| byte == b'"')? + 1);
    std::str::from_utf8(session).ok().filter(|_| key.ends_with(b",\"sessionId\":\""))
}

/// One running browser.
struct Client {
    dir: PathBuf,
    /// Pixels to a CSS pixel, as it was started.
    display: f64,
    copied: Mutex<Option<Copied>>,
    outgoing: Sender<Queued>,
    next: AtomicU64,
    calls: Mutex<HashMap<u64, Sender<Answer>>>,
    pages: Mutex<HashMap<String, Inbox>>,
    frames: Mutex<Vec<Subframe>>,
    /// Browser contexts whose page has not attached yet.
    opening: Mutex<HashMap<String, Sender<Attached>>>,
    /// The same for the pages of a lasting profile, which are all in one context.
    tabs: Mutex<Tabs>,
    /// None sends to it in a private browser.
    told: (Sender<Told>, Mutex<Option<Receiver<Told>>>),
    /// A page that is set up and shows nothing yet, for the next one to begin with.
    spare: Mutex<Spare>,
    lasting: bool,
    /// Closed to end the browser.
    end: Sender<()>,
    /// Closes when its processes and files are gone.
    gone: Receiver<()>,
}

/// A page attaches before the browser says which one it made, so those that nobody opened wait here
/// while any is being made.
#[derive(Default)]
struct Tabs {
    making: usize,
    attached: Vec<Attached>,
}

#[derive(Deserialize)]
struct Attached {
    #[serde(rename = "sessionId")]
    session: String,
    #[serde(rename = "targetInfo")]
    target: TargetInfo,
}

#[derive(Clone)]
pub(super) struct Subframe {
    parent: String,
    session: String,
    frame: String,
}

#[derive(Deserialize)]
struct TargetInfo {
    #[serde(rename = "targetId")]
    id: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(rename = "openerId")]
    opener: Option<String>,
    #[serde(rename = "browserContextId")]
    context: Option<String>,
}

#[derive(Deserialize)]
struct Detached {
    #[serde(rename = "sessionId")]
    session: String,
}

#[derive(Serialize)]
struct Call<'a> {
    id: u64,
    #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
    session: Option<&'a str>,
    method: &'a str,
    params: &'a Value,
}

/// A call that waits for the browser to read it, as a part of what its page may have waiting.
pub(super) struct Queued {
    bytes: Vec<u8>,
    _held: Option<Share>,
}

fn request(id: u64, session: Option<&str>, method: &str, params: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(&Call { id, session, method, params }).expect("a call is plain data");
    bytes.push(0);
    bytes
}

impl Client {
    fn new(
        dir: PathBuf, display: f64, lasting: bool, outgoing: Sender<Queued>, end: Sender<()>, gone: Receiver<()>,
    ) -> Arc<Self> {
        let (tell, told) = channel::unbounded();
        Arc::new(Self {
            dir,
            display,
            copied: Mutex::default(),
            outgoing,
            next: AtomicU64::new(1),
            calls: Mutex::default(),
            pages: Mutex::default(),
            frames: Mutex::default(),
            opening: Mutex::default(),
            tabs: Mutex::default(),
            told: (tell, Mutex::new(Some(told))),
            spare: Mutex::default(),
            lasting,
            end,
            gone,
        })
    }

    async fn launch(browser: &Path, scale: f32, shared: &Arc<Shared>) -> Result<Arc<Self>> {
        let (browser, shared) = (browser.to_owned(), shared.clone());
        let started = smol::unblock(move || {
            let profile = shared.profile.as_deref().map(|dir| process::Profile::open(dir, &browser)).transpose()?;
            Self::start(&browser, scale, profile, &shared.running)
        }).await.map_err(|error| {
            if error.kind() == io::ErrorKind::ResourceBusy {
                return Fault::Refused("Profile in use".into());
            }
            eprintln!("start browser: {error}");
            Fault::Gone
        })?;
        // Only pages, each held until it is set up: nothing a page opens runs unseen.
        let attach = json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true, "filter": [{"type": "page"}]});
        match within(LAUNCH, started.client().send(None, "Target.setAutoAttach", attach).recv()).await {
            Some(Ok(Ok(_))) => Ok(started.ready()),
            Some(_) => Err(Fault::Gone),
            None => Err(Fault::Slow),
        }
    }

    fn start(
        browser: &Path, scale: f32, profile: Option<process::Profile>, running: &Mutex<Running>,
    ) -> io::Result<Started> {
        let mut running = running.lock().unwrap();
        if running.stopped {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let lasting = profile.is_some();
        let (mut process, dir) = process::spawn(browser, scale, profile)?;
        let (stdin, stdout) = (process.stdin(), process.stdout());
        let (send, outgoing) = channel::bounded(OUTGOING);
        let (end, ending) = channel::bounded(1);
        let (alive, gone) = channel::bounded::<()>(1);
        running.browsers.retain(|(_, gone)| !gone.is_closed());
        running.browsers.push((end.clone(), gone.clone()));
        let client = Self::new(dir.clone(), f64::from(scale), lasting, send, end, gone);
        smol::spawn({
            let client = client.clone();
            async move {
                if let (Ok(mut stdin), Ok(stdout)) = (stdin, stdout) {
                    client.serve(&mut stdin, stdout, outgoing, ending).await;
                    let close = request(0, None, "Browser.close", &json!({}));
                    let _ = within(Duration::from_millis(200), stdin.write_all(&close)).await;
                }
                client.fail();
                process.finish().await;
                let _ = smol::unblock(move || std::fs::remove_dir_all(dir)).await;
                drop(alive);
            }
        })
        .detach();
        Ok(Started(Some(client)))
    }

    /// Carries messages both ways until either side ends.
    async fn serve(
        &self,
        stdin: &mut (impl AsyncWrite + Unpin),
        mut stdout: impl AsyncRead + Unpin,
        outgoing: Receiver<Queued>,
        ending: Receiver<()>,
    ) {
        let read = async {
            let (mut framing, mut buffer) = (Framing::new(MAX_MESSAGE), vec![0; 256 * 1024]);
            while let Ok(count @ 1..) = stdout.read(&mut buffer).await {
                framing.feed(&buffer[..count], |message, whole| if whole {
                    self.receive(message);
                } else if let Some(session) = session_at_end(message) {
                    self.pages.lock().unwrap().remove(session);
                });
            }
        };
        let write = async {
            while let Ok(call) = outgoing.recv().await {
                if stdin.write_all(&call.bytes).await.is_err() {
                    break;
                }
            }
        };
        future::or(future::or(read, write), async {
            let _ = ending.recv().await;
        })
        .await;
    }

    fn receive(&self, bytes: &[u8]) {
        let Ok(message) = serde_json::from_slice::<Wire<'_>>(bytes) else { return };
        if let Some(id) = message.id {
            if let Some(reply) = self.calls.lock().unwrap().remove(&id) {
                let _ = reply.try_send(match (message.result, message.error) {
                    (Some(result), _) => Ok(result.to_owned()),
                    (None, Some(error)) => Err(Fault::Refused(error.message)),
                    (None, None) => Err(Fault::Refused("empty reply".into())),
                });
            }
            return;
        }
        let (Some(method), Some(params)) = (message.method, message.params) else { return };
        if let Some(session) = message.session {
            if method == "Target.attachedToTarget"
                && let Ok(attached) = serde_json::from_str::<Attached>(params.get())
                && attached.target.kind == "iframe"
            {
                self.frames.lock().unwrap().push(Subframe { parent: session, session: attached.session, frame: attached.target.id });
                return;
            }
            if method == "Target.detachedFromTarget"
                && let Ok(detached) = serde_json::from_str::<Detached>(params.get())
            {
                self.drop_frames(&detached.session);
                return;
            }
            // A web page may log all day, and nobody here reads it.
            if self.lasting && matches!(&*method, "Runtime.consoleAPICalled" | "Runtime.exceptionThrown") {
                return;
            }
            let mut pages = self.pages.lock().unwrap();
            if pages.get(&session).is_some_and(|page| !page.put(method, params)) {
                pages.remove(&session);
            }
        } else if method == "Target.attachedToTarget" {
            let Ok(attached) = serde_json::from_str::<Attached>(params.get()) else { return };
            if self.lasting {
                return self.tab(attached);
            }
            let context = attached.target.context.as_deref().filter(|_| attached.target.opener.is_none());
            match context.and_then(|context| self.opening.lock().unwrap().remove(context)) {
                Some(opening) => {
                    let _ = opening.try_send(attached);
                }
                // A window that a page opened goes at once. It must not wait to be set up: the page
                // would wait with it.
                None => {
                    drop(self.queue(Some(&attached.session), "Runtime.runIfWaitingForDebugger", json!({}), None));
                    self.post(None, "Target.closeTarget", json!({"targetId": attached.target.id}));
                }
            }
        } else if method == "Target.detachedFromTarget"
            && let Ok(detached) = serde_json::from_str::<Detached>(params.get())
        {
            self.drop_frames(&detached.session);
            // Its last event says that the page itself is gone: one that says too much ends without.
            if let Some(page) = self.pages.lock().unwrap().remove(&detached.session) {
                page.put(method, params);
            }
        } else if self.lasting && method.starts_with("Browser.download") {
            let held = Budget::new(0).share();
            let _ = self.told.0.try_send(Told::Event(Event { method, params: params.to_owned(), _held: held }));
        }
    }

    fn drop_frames(&self, session: &str) {
        let frames = &mut *self.frames.lock().unwrap();
        if frames.is_empty() { return; }
        let mut removed = vec![session.to_owned()];
        let mut at = 0;
        while let Some(parent) = removed.get(at).cloned() {
            let mut index = 0;
            while index < frames.len() {
                if frames[index].session == parent || frames[index].parent == parent {
                    let frame = frames.remove(index);
                    if frame.session != parent { removed.push(frame.session); }
                } else {
                    index += 1;
                }
            }
            at += 1;
        }
    }

    /// Keeps a page of a lasting profile for whoever has it made, or hands it over.
    fn tab(&self, attached: Attached) {
        if attached.target.opener.is_none() {
            let mut tabs = self.tabs.lock().unwrap();
            if tabs.making > 0 {
                return tabs.attached.push(attached);
            }
        }
        self.hand_over(attached);
    }

    fn hand_over(&self, attached: Attached) {
        let Attached { session, target } = attached;
        let (send, events) = channel::bounded(EVENTS);
        self.pages.lock().unwrap().insert(session.clone(), Inbox::new(send));
        let _ = self.told.0.try_send(Told::Popup(Popup { session, target: target.id, events, opener: target.opener }));
    }

    fn fail(&self) {
        self.end.close();
        self.told.0.close();
        self.outgoing.close();
        self.calls.lock().unwrap().clear();
        self.pages.lock().unwrap().clear();
        self.opening.lock().unwrap().clear();
    }

    fn dead(&self) -> bool {
        self.end.is_closed()
    }

    async fn close(&self) {
        self.end.close();
        let _ = self.gone.recv().await;
    }

    /// Queues a call. The reply never comes, with an error, if the browser or the page ends, and a
    /// page ends that has too many calls waiting.
    fn send(&self, session: Option<&str>, method: &str, params: Value) -> Receiver<Answer> {
        let mut held = None;
        if let Some(session) = session {
            let mut pages = self.pages.lock().unwrap();
            held = pages.get(session).and_then(|page| page.calls.take(1));
            if held.is_none() {
                pages.remove(session);
                return channel::bounded(1).1;
            }
        }
        self.queue(session, method, params, held)
    }

    fn queue(&self, session: Option<&str>, method: &str, params: Value, held: Option<Share>) -> Receiver<Answer> {
        let (reply, answer) = channel::bounded(1);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.calls.lock().unwrap().insert(id, reply);
        // A browser that stopped reading ends, rather than letting requests pile up here.
        let call = Queued { bytes: request(id, session, method, &params), _held: held };
        if self.outgoing.try_send(call).is_err() {
            self.end.close();
            self.calls.lock().unwrap().remove(&id);
        }
        answer
    }

    fn post(&self, session: Option<&str>, method: &str, params: Value) {
        drop(self.send(session, method, params));
    }

    async fn call(&self, session: Option<&str>, method: &str, params: Value) -> Answer {
        settle(self.send(session, method, params)).await
    }
}

fn frame_tracking(enabled: bool) -> Value {
    let mut params = json!({ "autoAttach": enabled, "waitForDebuggerOnStart": false, "flatten": true });
    if enabled { params["filter"] = json!([{"type": "iframe"}]); }
    params
}

async fn settle(answer: Receiver<Answer>) -> Answer {
    settle_within(CALL, answer).await
}

async fn settle_within(limit: Duration, answer: Receiver<Answer>) -> Answer {
    within(limit, answer.recv()).await.ok_or(Fault::Slow)?.map_err(|_| Fault::Gone)?
}

/// A browser that does not answer yet. It ends unless it becomes [`Started::ready`].
struct Started(Option<Arc<Client>>);

impl Started {
    fn client(&self) -> &Client {
        self.0.as_ref().expect("only `ready` takes it")
    }

    fn ready(mut self) -> Arc<Client> {
        self.0.take().expect("only `ready` takes it")
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        if let Some(client) = &self.0 {
            client.end.close();
        }
    }
}

/// The size a page lays out at, in CSS pixels, and how many pixels each of those has. None: as
/// many as the display the browser started for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct View {
    pub(super) size: [f64; 2],
    pub(super) scale: Option<f64>,
    /// The most pixels in all.
    pub(super) pixels: f64,
}

impl View {
    /// For the window, which takes no more than [`PIXELS`].
    pub(super) fn new(size: [f64; 2], scale: Option<f64>) -> Self {
        Self { size, scale, pixels: PIXELS }
    }

    pub(super) fn sides(self) -> [f64; 2] {
        self.size.map(|side| side.round().clamp(1., TALLEST))
    }

    /// Pixels to a CSS pixel, within [`View::pixels`]. None: as many as the `display` has.
    fn density(self, display: f64) -> Option<f64> {
        let [w, h] = self.sides();
        let most = (self.pixels / (w * h)).sqrt().min(LONGEST / w.max(h));
        match self.scale {
            None if display <= most => None,
            scale => Some(scale.unwrap_or(display).min(most)),
        }
    }

    /// Effective devicePixelRatio for `view` on a display of `display`.
    pub(super) fn effective_density(self, display: f64) -> f64 {
        self.density(display).unwrap_or(display)
    }

    fn metrics(self, display: f64) -> Value {
        let [w, h] = self.sides();
        json!({"width": w as u32, "height": h as u32, "deviceScaleFactor": self.density(display).unwrap_or(0.), "mobile": false})
    }

    /// The largest frame that the browser may make of the live page: it does not follow the
    /// density that a page is told. None where the page fits as it is.
    fn frame(self, display: f64) -> Option<[u32; 2]> {
        let density = self.density(display)?;
        Some(self.sides().map(|side| (side * density).floor().max(1.) as u32))
    }
}

/// One page. [`Page::open`]'s is in a browser context of its own that nothing outlives: its cookies
/// and storage go with it, and it reaches no host but those it was opened with. [`Page::browse`]'s
/// is one of the user's web pages, with the cookies of its lasting profile.
pub(super) struct Page {
    lease: Lease,
    session: String,
    /// What ends with it. None once it is closed.
    context: Mutex<Option<Ends>>,
    /// The page's main frame.
    pub(super) frame: String,
    events: Receiver<Event>,
}

enum Ends {
    Context(String),
    Target,
}

#[derive(Default)]
enum Spare {
    #[default]
    None,
    /// It is being made.
    Coming,
    /// It has no lease: it keeps no browser running.
    There { session: String, context: Ends, frame: String, events: Receiver<Event> },
}

/// Runs before any script of the page, in the page's own world: the channel that Swift's web view
/// gives it. `easlPost` is the only way out, and what comes over it is parsed.
const CHANNEL: &str = r#"(() => {
  const post = globalThis.easlPost;
  delete globalThis.easlPost;
  if (window !== top) return;
  const waiting = new Map();
  let next = 0;
  const postMessage = (message) => new Promise((resolve, reject) => {
    if (waiting.size >= 68) { reject(new Error('too many outstanding requests')); return; }
    const id = ++next;
    const payload = JSON.stringify([id, message]);
    if (payload.length > /*most*/) { reject(new Error(`/*refused*/`)); return; }
    waiting.set(id, [resolve, reject]);
    post(payload);
  });
  Object.defineProperty(globalThis, 'webkit', { value: { messageHandlers: { canvas: { postMessage } } } });
  Object.defineProperty(globalThis, '__easlReply', { value: (id, value, error) => {
    const call = waiting.get(id);
    waiting.delete(id);
    if (call) error === null ? call[0](value) : call[1](new Error(error));
  } });
})()"#;

/// Runs in a world the page cannot reach: whether the page itself used a wheel or an Esc, and
/// which link the user activated, with Alt for their own browser. A script's own clicks are not trusted, and do not count.
const WATCH: &str = r#"(() => {
  if (window !== top) return;
  const say = (kind, used) => easlWatch(JSON.stringify([kind, used]));
  const scrolls = (path, dx, dy) => path.some((el) => {
    if (!(el instanceof Element)) return false;
    const root = el === document.scrollingElement;
    const style = getComputedStyle(el);
    const can = (overflow, at, room, by) => by !== 0
      && (root ? overflow !== 'hidden' && overflow !== 'clip' : overflow === 'auto' || overflow === 'scroll')
      && (by > 0 ? at < room - 1 : at > 0);
    return can(style.overflowY, el.scrollTop, el.scrollHeight - el.clientHeight, dy)
      || can(style.overflowX, el.scrollLeft, el.scrollWidth - el.clientWidth, dx);
  });
  addEventListener('wheel', (event) => {
    const used = scrolls(event.composedPath(), event.deltaX, event.deltaY);
    setTimeout(() => say('wheel', used || event.defaultPrevented));
  }, { capture: true, passive: true });
  const deep = (root) => {
    let at = root.activeElement;
    while (at?.shadowRoot?.activeElement) at = at.shadowRoot.activeElement;
    return at;
  };
  const takesKeys = () => {
    if (document.querySelector('dialog:modal, :popover-open') !== null) return true;
    const at = deep(document);
    if (!at || at === document.body || at === document.documentElement) return false;
    return Boolean(at.isContentEditable)
      || at.matches('textarea, select, input:not([type=button], [type=submit], [type=reset], [type=checkbox], [type=radio], [type=file], [type=image], [type=color], [type=range])');
  };
  let typing = false;
  let gesture = -Infinity;
  const tellTyping = () => setTimeout(() => {
    const now = takesKeys();
    if (now || typing) {
      typing = now;
      say('typing', now);
    }
  });
  for (const type of ['mousedown', 'click']) {
    addEventListener(type, (event) => {
      if (!event.isTrusted) return;
      gesture = performance.now();
      tellTyping();
    }, true);
  }
  addEventListener('keydown', (event) => {
    if (!event.isTrusted) return;
    gesture = performance.now();
    if (event.key !== 'Escape') return;
    const open = document.querySelector('dialog:modal, :popover-open') !== null;
    setTimeout(() => say('escape', open || event.defaultPrevented));
  }, true);
  addEventListener('focusin', () => {
    if (performance.now() - gesture < 500 && takesKeys()) {
      typing = true;
      say('typing', true);
    }
  }, true);
  for (const type of ['focusout', 'close', 'toggle']) {
    addEventListener(type, () => {
      setTimeout(() => {
        if (typing && !takesKeys()) {
          typing = false;
          say('typing', false);
        }
      });
    }, true);
  }
  addEventListener('blur', () => { typing = false; });
  addEventListener('click', (event) => {
    if (!event.isTrusted || event.detail > 1) return;
    const link = event.composedPath().find((el) => el instanceof Element
      && el.matches('a[href], area[href], button, input, select, textarea, label, summary'));
    const href = link?.href;
    if (typeof href !== 'string' || href.length > 8192) return;
    setTimeout(() => { if (!event.defaultPrevented) say(event.altKey ? 'elsewhere' : 'link', href); });
  }, true);
})()"#;

impl Page {
    /// Opens a blank page, set up and ready for [`Page::load`]. It may reach the hosts in `allow`. The
    /// spare one is for the user, who waits for theirs.
    pub(super) async fn open(lease: Lease, view: View, allow: Vec<String>, spare: bool) -> Result<Self> {
        owned(Self::opened(lease, view, allow, spare)).await
    }

    async fn opened(lease: Lease, view: View, allow: Vec<String>, spare: bool) -> Result<Self> {
        if spare && allow.is_empty() {
            let mut spare = lease.client.spare.lock().unwrap();
            if matches!(&*spare, Spare::There { session, .. } if lease.client.pages.lock().unwrap().contains_key(session))
                && let Spare::There { session, context, frame, events } = std::mem::take(&mut *spare)
            {
                drop(spare);
                let page = Self { session, context: Mutex::new(Some(context)), frame, events, lease };
                page.dress(view).for_each(|(method, params)| page.post(method, params));
                return Ok(page);
            }
        }
        Self::made(lease, view, &allow).await
    }

    /// Has a page ready for the next one that opens.
    pub(super) fn prepare(&self) {
        let Some(lease) = self.lease.again() else { return };
        {
            let mut spare = lease.client.spare.lock().unwrap();
            if !matches!(*spare, Spare::None) {
                return;
            }
            *spare = Spare::Coming;
        }
        smol::spawn(async move {
            let client = lease.client.clone();
            let made = Self::made(lease, View::new([800., 600.], None), &[]).await;
            *client.spare.lock().unwrap() = made.map_or(Spare::None, |mut page| {
                let context = page.context.get_mut().unwrap().take().expect("nothing closed it");
                let events = std::mem::replace(&mut page.events, channel::bounded(1).1);
                Spare::There { session: std::mem::take(&mut page.session), context, frame: std::mem::take(&mut page.frame), events }
            });
        }).detach();
    }

    async fn made(lease: Lease, view: View, allow: &[String]) -> Result<Self> {
        #[derive(Deserialize)]
        struct Context {
            #[serde(rename = "browserContextId")]
            id: String,
        }
        let client = &lease.client;
        // Every address goes to a proxy that is not there, but for the hosts that bypass it: the
        // page's own requests, its workers', its sockets' and its redirects' alike.
        let mut bypass = "<-loopback>".to_owned();
        for host in allow {
            let bare = host.strip_prefix("*.");
            for host in bare.into_iter().chain([host.as_str()]) {
                bypass.push(';');
                bypass.push_str(host);
            }
        }
        let context = client.call(None, "Target.createBrowserContext", json!({
            "disposeOnDetach": true, "proxyServer": "http://0.0.0.0:1", "proxyBypassList": bypass,
        })).await.inspect_err(|fault| {
            // It may still make the context, which nobody would hear of.
            if *fault == Fault::Slow {
                client.end.close();
            }
        })?;
        let Context { id: context } = serde_json::from_str(context.get()).map_err(|_| Fault::Gone)?;
        let (attach, attached) = channel::bounded(1);
        client.opening.lock().unwrap().insert(context.clone(), attach);
        // A page saves no files, whatever this browser does by default.
        client.post(None, "Browser.setDownloadBehavior", json!({"behavior": "deny", "browserContextId": context}));
        let mut target = view.metrics(client.display);
        target["url"] = "about:blank".into();
        target["browserContextId"] = context.clone().into();
        target["newWindow"] = true.into();
        for key in ["deviceScaleFactor", "mobile"] {
            target.as_object_mut().unwrap().remove(key);
        }
        client.post(None, "Target.createTarget", target);
        let attached = within(PATIENT_CALL, attached.recv()).await;
        client.opening.lock().unwrap().remove(&context);
        let (send, events) = channel::bounded(EVENTS);
        let context = Mutex::new(Some(Ends::Context(context)));
        let page = Self { session: String::new(), frame: String::new(), context, events, lease };
        let Attached { session, target } = attached.ok_or(Fault::Slow)?.map_err(|_| Fault::Gone)?;
        let page = Self::attach(page, session, target.id, send);
        page.set_up(view).await?;
        Ok(page)
    }

    /// Opens a blank page in a lasting profile, in a window of its own that is as large as it, so that it is not
    /// hidden behind another one, and has `setup` run before it does.
    pub(super) async fn browse(lease: Lease, size: [f64; 2], setup: Vec<(&'static str, Value)>) -> Result<Self> {
        owned(async move {
            #[derive(Deserialize)]
            struct Made {
                #[serde(rename = "targetId")]
                id: String,
            }
            /// Hands over the pages that attached meanwhile and that were not made here.
            struct Making<'a>(&'a Client);
            impl Drop for Making<'_> {
                fn drop(&mut self) {
                    let mut tabs = self.0.tabs.lock().unwrap();
                    tabs.making -= 1;
                    if tabs.making == 0 {
                        tabs.attached.drain(..).for_each(|page| self.0.hand_over(page));
                    }
                }
            }
            let (session, id) = {
                let client = &lease.client;
                client.tabs.lock().unwrap().making += 1;
                let _making = Making(client);
                let [width, height] = size.map(|side| side.round() as u32);
                let made = client.call(None, "Target.createTarget", json!({
                    "url": "about:blank", "newWindow": true, "width": width, "height": height,
                })).await?;
                let Made { id } = serde_json::from_str(made.get()).map_err(|_| Fault::Gone)?;
                let mut tabs = client.tabs.lock().unwrap();
                let at = tabs.attached.iter().position(|page| page.target.id == id).ok_or(Fault::Gone)?;
                (tabs.attached.swap_remove(at).session, id)
            };
            let (send, events) = channel::bounded(EVENTS);
            lease.client.pages.lock().unwrap().insert(session.clone(), Inbox::new(send));
            let page = Self { session, frame: id, context: Mutex::new(Some(Ends::Target)), events, lease };
            let answers = page.begin(setup);
            for answer in answers {
                settle(answer).await?;
            }
            Ok(page)
        }).await
    }

    /// Takes a page that was handed over, and runs it once `setup` has. It waits for nothing: the
    /// page answers no call before it runs, and what opened it may wait until it does.
    pub(super) fn adopt(lease: Lease, popup: Popup, setup: Vec<(&'static str, Value)>) -> Self {
        let Popup { session, target, events, .. } = popup;
        let page = Self { session, frame: target, context: Mutex::new(Some(Ends::Target)), events, lease };
        drop(page.begin(setup));
        page
    }

    fn begin(&self, setup: Vec<(&'static str, Value)>) -> Vec<Receiver<Answer>> {
        setup.into_iter().chain([("Runtime.runIfWaitingForDebugger", json!({}))])
            .map(|(method, params)| self.send(method, params))
            .collect()
    }

    fn attach(mut page: Self, session: String, frame: String, events: Sender<Event>) -> Self {
        page.lease.client.pages.lock().unwrap().insert(session.clone(), Inbox::new(events));
        page.session = session;
        page.frame = frame;
        page
    }

    async fn set_up(&self, view: View) -> Result<()> {
        let channel = CHANNEL.replace("/*most*/", &PAYLOAD_BYTES.to_string())
            .replace("/*refused*/", &refused(0).replace("(0 ", "(${payload.length} "));
        let calls = [
            ("Page.enable", json!({})),
            ("Runtime.enable", json!({})),
            ("Inspector.enable", json!({})),
            // The viewer answers for the page's own origin, and any document it could go to.
            ("Fetch.enable", json!({"patterns": [
                {"urlPattern": format!("{ORIGIN}/*")}, {"urlPattern": "*", "resourceType": "Document"},
            ]})),
            ("Page.setInterceptFileChooserDialog", json!({"enabled": true})),
            ("Runtime.addBinding", json!({"name": "easlPost"})),
            ("Runtime.addBinding", json!({"name": "easlWatch", "executionContextName": "easl"})),
            ("Page.addScriptToEvaluateOnNewDocument", json!({"source": channel})),
            ("Page.addScriptToEvaluateOnNewDocument", json!({"source": WATCH, "worldName": "easl"})),
        ];
        let answers: Vec<_> = calls.into_iter().chain(self.dress(view)).chain([("Runtime.runIfWaitingForDebugger", json!({}))])
            .map(|(method, params)| self.send(method, params)).collect();
        for answer in answers {
            settle_within(PATIENT_CALL, answer).await?;
        }
        Ok(())
    }

    /// The colors and color scheme that the app has now.
    fn look_calls() -> [(&'static str, Value); 2] {
        let color = crate::palette::resolve(crate::palette::TILE);
        let scheme = if crate::palette::light() { "light" } else { "dark" };
        let [r, g, b] = [16, 8, 0].map(|shift| (color >> shift) & 0xff);
        [
            ("Emulation.setEmulatedMedia", json!({"features": [{"name": "prefers-color-scheme", "value": scheme}]})),
            ("Emulation.setDefaultBackgroundColorOverride", json!({"color": {"r": r, "g": g, "b": b, "a": 1}})),
        ]
    }

    /// Its size, and the colors that the app has now.
    fn dress(&self, view: View) -> impl Iterator<Item = (&'static str, Value)> + use<> {
        let [w, h] = view.sides();
        [
            ("Emulation.setVisibleSize", json!({"width": w as u32, "height": h as u32})),
            ("Emulation.setDeviceMetricsOverride", view.metrics(self.lease.client.display)),
        ]
            .into_iter()
            .chain(Self::look_calls())
    }

    /// Tells a live page the colors and color scheme that the app has now.
    pub(super) fn paint_look(&self) {
        for (method, params) in Self::look_calls() {
            self.post(method, params);
        }
    }

    /// Loads `path` of the page's origin.
    pub(super) fn load(&self, path: &str) {
        self.post("Page.navigate", json!({"url": format!("{ORIGIN}{path}")}));
    }

    /// The page's next event, or None once the page is gone.
    pub(super) async fn event(&self) -> Option<Event> {
        self.events.recv().await.ok()
    }

    pub(super) async fn call(&self, method: &str, params: Value) -> Answer {
        let own = matches!(*self.context.lock().unwrap(), Some(Ends::Context(_)));
        settle_within(if own { PATIENT_CALL } else { CALL }, self.send(method, params)).await
    }

    /// A call that may take as long as it wants to. Its reply never comes, with an error, once the
    /// browser is gone.
    pub(super) fn send(&self, method: &str, params: Value) -> Receiver<Answer> {
        self.lease.client.send(Some(&self.session), method, params)
    }

    pub(super) async fn subframes(&self) -> Vec<Subframe> {
        // The attach events for its current children precede the reply.
        if self.call("Target.setAutoAttach", frame_tracking(true)).await.is_err() {
            return Vec::new();
        }
        let children = |parent: &str, found: &mut Vec<Subframe>| {
            found.extend(self.lease.client.frames.lock().unwrap().iter().filter(|frame| frame.parent == parent).cloned());
        };
        let mut found = Vec::new();
        children(&self.session, &mut found);
        let mut next = 0;
        while let Some(frame) = found.get(next) {
            // A cross-origin frame can itself contain another out-of-process frame.
            self.call_frame(frame, "Target.setAutoAttach", frame_tracking(true)).await;
            let session = frame.session.clone();
            children(&session, &mut found);
            next += 1;
        }
        found
    }

    pub(super) fn release_subframes(&self) {
        self.post("Target.setAutoAttach", frame_tracking(false));
    }

    pub(super) async fn frame_world(&self, frame: &Subframe) -> Option<i64> {
        let result = self.call_frame(frame, "Page.createIsolatedWorld",
            json!({"frameId": frame.frame, "worldName": "easl-find"})).await?;
        result["executionContextId"].as_i64()
    }

    pub(super) async fn eval_frame(&self, frame: &Subframe, context: i64, expression: &str) -> Option<Value> {
        let mut result = self.call_frame(frame, "Runtime.evaluate",
            json!({"contextId": context, "expression": expression, "returnByValue": true, "silent": true})).await?;
        let value = result["result"]["value"].take();
        value.is_object().then_some(value)
    }

    async fn call_frame(&self, frame: &Subframe, method: &str, params: Value) -> Option<Value> {
        let reply = settle(self.lease.client.queue(Some(&frame.session), method, params, None)).await.ok()?;
        serde_json::from_str(reply.get()).ok()
    }

    /// The browser that has it.
    pub(super) fn browser(&self) -> &Lease {
        &self.lease
    }

    pub(super) fn post(&self, method: &str, params: Value) {
        self.lease.client.post(Some(&self.session), method, params);
    }

    pub(super) fn resize(&self, view: View) {
        let [w, h] = view.sides();
        self.post("Emulation.setVisibleSize", json!({"width": w as u32, "height": h as u32}));
        self.post("Emulation.setDeviceMetricsOverride", view.metrics(self.lease.client.display));
    }

    /// Pixels to a point of the display that the browser started for.
    pub(super) fn display(&self) -> f64 {
        self.lease.client.display
    }

    /// Lays a live page out as `view`, which has a scale. Its frames have as many pixels as its window, so
    /// that is as many times larger than the page as this says, and its input is in the window's.
    pub(super) fn magnify(&self, view: View) -> f64 {
        let display = self.display();
        let [w, h] = view.sides();
        let mut metrics = view.metrics(display);
        let fine = metrics["deviceScaleFactor"].as_f64().filter(|density| *density > 0.).unwrap_or(display) / display;
        (metrics["scale"], metrics["dontSetVisibleSize"]) = (fine.into(), true.into());
        self.post("Emulation.setVisibleSize", json!({"width": (w * fine).round(), "height": (h * fine).round()}));
        self.post("Emulation.setDeviceMetricsOverride", metrics);
        fine
    }

    /// Sends the page's frames from now on, as `format` has them. The page lays out as `view`.
    pub(super) fn screencast(&self, view: View, mut format: Value) {
        if let Some([w, h]) = view.frame(self.lease.client.display) {
            (format["maxWidth"], format["maxHeight"]) = (w.into(), h.into());
        }
        // Otherwise Chrome drops what it draws while three frames wait to be painted. If that is the last
        // of a scroll, the tile stays at the one before.
        format["sendLastFrame"] = true.into();
        self.post("Page.stopScreencast", json!({}));
        self.post("Page.startScreencast", format);
    }

    /// The window that the page has for itself.
    pub(super) async fn window(&self) -> Result<i64> {
        #[derive(Deserialize)]
        struct Window {
            #[serde(rename = "windowId")]
            id: i64,
        }
        let window = self.lease.call("Browser.getWindowForTarget", json!({"targetId": self.frame})).await?;
        Ok(serde_json::from_str::<Window>(window.get()).map_err(|_| Fault::Gone)?.id)
    }

    /// Shows or hides `window`, the page's own. In a hidden one the page draws nothing, and its timers
    /// hardly run.
    pub(super) fn show(&self, window: i64, shown: bool) -> Receiver<Answer> {
        let state = if shown { "normal" } else { "minimized" };
        self.lease.send("Browser.setWindowBounds", json!({"windowId": window, "bounds": {"windowState": state}}))
    }

    /// Ends the page at once, with all it could reach.
    pub(super) fn close(&self) {
        let client = &self.lease.client;
        if let Some(ends) = self.context.lock().unwrap().take() {
            client.pages.lock().unwrap().remove(&self.session);
            match ends {
                Ends::Context(context) => {
                    client.post(None, "Target.disposeBrowserContext", json!({"browserContextId": context}));
                }
                Ends::Target => client.post(None, "Target.closeTarget", json!({"targetId": self.frame})),
            }
        }
    }

    /// The value of `expression`, as if the user had just clicked.
    pub(super) async fn evaluate(&self, expression: &str) -> Result<Value> {
        self.evaluate_in(None, expression).await
    }

    /// What `expression` gives in a world of this app's own, which the page cannot reach.
    pub(super) async fn ask(&self, expression: &str) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct World {
            execution_context_id: i64,
        }
        // The browser has one of each name in a document, and gives that again.
        let world = self.call("Page.createIsolatedWorld", json!({"frameId": self.frame, "worldName": "easl"})).await?;
        let world: World = serde_json::from_str(world.get()).map_err(|_| Fault::Gone)?;
        self.evaluate_in(Some(world.execution_context_id), expression).await
    }

    async fn evaluate_in(&self, context: Option<i64>, expression: &str) -> Result<Value> {
        #[derive(Deserialize)]
        struct Evaluated {
            result: Remote,
        }
        #[derive(Deserialize)]
        struct Remote {
            #[serde(default)]
            value: Value,
        }
        let mut params = json!({"expression": expression, "awaitPromise": true, "returnByValue": true, "userGesture": context.is_none()});
        if let Some(context) = context {
            params["contextId"] = context.into();
        }
        let answer = self.call("Runtime.evaluate", params).await?;
        serde_json::from_str::<Evaluated>(answer.get()).map(|answer| answer.result.value).map_err(|_| Fault::Gone)
    }

    /// What the page shows now, exactly.
    pub(super) async fn capture(&self) -> Result<Arc<RenderImage>> {
        let answer = self.call("Page.captureScreenshot", json!({"format": "png"})).await?;
        smol::unblock(move || picture(answer.get(), ImageFormat::Png)).await.ok_or(Fault::Gone)
    }

    /// The same of a page as large as [`RENDERED`]. It takes as long as it needs.
    pub(super) async fn capture_large(&self) -> Result<Arc<RenderImage>> {
        let answer = self.send("Page.captureScreenshot", json!({"format": "png"})).recv().await.map_err(|_| Fault::Gone)??;
        smol::unblock(move || image(Shot::of(answer.get())?.data, ImageFormat::Png, RENDERED)).await.ok_or(Fault::Gone)
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.close();
    }
}

/// A frame or a capture, in base64.
#[derive(Deserialize)]
struct Shot<'a> {
    data: &'a str,
}

impl<'a> Shot<'a> {
    fn of(json: &'a str) -> Option<Self> {
        serde_json::from_str(json).ok()
    }
}

/// How long a page that got another size can still be drawn at one between the two, and how long the next
/// frame of it takes then at most.
pub(super) const RESIZED: Duration = Duration::from_millis(600);
pub(super) const REDRAWN: Duration = Duration::from_millis(200);

/// Whether `image` has one color all along its right and its bottom side, as that of a page has whose
/// window is larger already.
pub(super) fn bordered(image: &RenderImage) -> bool {
    let sides = image.size(0);
    let [w, h] = [sides.width.0, sides.height.0].map(|side| side.max(0) as usize);
    let Some((pixels, corner)) = image.as_bytes(0).and_then(|bytes| Some((bytes.as_chunks::<4>().0, bytes.last_chunk::<4>()?))) else {
        return false;
    };
    let [right, bottom] = [w, h].map(|side| side - (side / 50).clamp(1, side.max(1)));
    pixels.chunks_exact(w).enumerate().all(|(y, row)| row[if y < bottom { right } else { 0 }..].iter().all(|pixel| pixel == corner))
}

pub(super) fn picture(json: &str, format: ImageFormat) -> Option<Arc<RenderImage>> {
    image(Shot::of(json)?.data, format, PIXELS)
}

/// The image in `data`, a file in base64, if it has no more than `most` pixels.
pub(super) fn image(data: &str, format: ImageFormat, most: f64) -> Option<Arc<RenderImage>> {
    decoded(&STANDARD.decode(data).ok()?, format, most)
}

/// The same of the file itself.
pub(super) fn decoded(bytes: &[u8], format: ImageFormat, most: f64) -> Option<Arc<RenderImage>> {
    let (w, h) = image::ImageReader::with_format(Cursor::new(bytes), format).into_dimensions().ok()?;
    // The browser rounds a page's sides up.
    if w == 0 || h == 0 || f64::from(w) * f64::from(h) > most * 1.02 {
        return None;
    }
    let mut pixels = image::load_from_memory_with_format(bytes, format).ok()?.into_rgba8();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
}

fn modifiers(event: &Value) -> u8 {
    let mods = event["mods"].as_u64().unwrap_or(0);
    let on = |bit: u32, flag: u8| if mods >> bit & 1 == 1 { flag } else { 0 };
    let (shift, control, alt, platform) = (on(17, 8), on(18, 2), on(19, 1), on(20, 4));
    // Undo and Redo come as the Mac's Command chords whatever the viewer runs on.
    if platform != 0 && !cfg!(target_os = "macos") && event["plain"] == "z" {
        return shift | alt | 2;
    }
    shift | control | alt | platform
}

/// The call that carries a browser tile's input event, as `browser_tiles` makes them, to a page.
pub(super) fn input(event: &Value) -> Option<(&'static str, Value)> {
    let number = |key: &str| event[key].as_f64().unwrap_or(0.);
    match event["kind"].as_str()? {
        "mouse" => {
            let (name, bit) = match event["button"].as_str() {
                Some("right") => ("right", 2),
                Some("middle") => ("middle", 4),
                _ => ("left", 1),
            };
            let (kind, button, held) = match event["action"].as_str()? {
                "down" => ("mousePressed", name, bit),
                "up" => ("mouseReleased", name, 0),
                "drag" => ("mouseMoved", name, bit),
                _ => ("mouseMoved", "none", 0),
            };
            Some(("Input.dispatchMouseEvent", json!({
                "type": kind, "x": number("x"), "y": number("y"), "button": button, "buttons": held,
                "clickCount": if kind == "mouseMoved" { 0 } else { event["clicks"].as_u64().unwrap_or(1) },
                "modifiers": modifiers(event),
                // Any mouse presses this much. With less, a page to draw on takes it for a pen in the air.
                "force": if held == 0 { 0. } else { 0.5 },
            })))
        }
        "scroll" => {
            // A wheel reports lines, three a notch.
            let unit = if event["precise"] == true { 1. } else { 100. / 3. };
            let (x, y) = (number("dx") * unit, number("dy") * unit);
            (x != 0. || y != 0.).then(|| ("Input.dispatchMouseEvent", json!({
                "type": "mouseWheel", "x": number("x"), "y": number("y"), "deltaX": -x, "deltaY": -y,
                "modifiers": modifiers(event),
            })))
        }
        "text" => Some(("Input.insertText", json!({"text": event["text"]}))),
        "compose" => {
            let (start, length) = (number("start"), number("length"));
            Some(("Input.imeSetComposition", json!({
                "text": event["text"], "selectionStart": start as i64, "selectionEnd": (start + length) as i64,
            })))
        }
        "focus" => Some(("Emulation.setFocusEmulationEnabled", json!({"enabled": event["on"]}))),
        "key" => Some(("Input.dispatchKeyEvent", key(event)?)),
        _ => None,
    }
}

fn key(event: &Value) -> Option<Value> {
    let (plain, chars) = (event["plain"].as_str()?, event["chars"].as_str()?);
    let (code, number, name) = match plain {
        " " => ("Space".to_owned(), 32, " "),
        "\r" => ("Enter".into(), 13, "Enter"),
        "\t" => ("Tab".into(), 9, "Tab"),
        "\u{1b}" => ("Escape".into(), 27, "Escape"),
        "\u{7f}" => ("Backspace".into(), 8, "Backspace"),
        "\u{f728}" => ("Delete".into(), 46, "Delete"),
        "\u{f702}" => ("ArrowLeft".into(), 37, "ArrowLeft"),
        "\u{f700}" => ("ArrowUp".into(), 38, "ArrowUp"),
        "\u{f703}" => ("ArrowRight".into(), 39, "ArrowRight"),
        "\u{f701}" => ("ArrowDown".into(), 40, "ArrowDown"),
        "\u{f72c}" => ("PageUp".into(), 33, "PageUp"),
        "\u{f72d}" => ("PageDown".into(), 34, "PageDown"),
        "\u{f72b}" => ("End".into(), 35, "End"),
        "\u{f729}" => ("Home".into(), 36, "Home"),
        "\u{f746}" => ("Insert".into(), 45, "Insert"),
        "\u{f735}" => ("ContextMenu".into(), 93, "ContextMenu"),
        _ if let Some(number) = plain.chars().next().and_then(|key| (key as u32).checked_sub(0xf704)).filter(|&key| key < 12) => {
            const NAMES: [&str; 12] = ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12"];
            let name = NAMES[number as usize];
            (name.into(), 112 + number as i32, name)
        }
        _ => {
            let byte = plain.bytes().next().filter(|_| plain.len() == 1)?.to_ascii_uppercase();
            let (code, number) = match byte {
                b'A'..=b'Z' => (format!("Key{}", byte as char), i32::from(byte)),
                b'0'..=b'9' => (format!("Digit{}", byte as char), i32::from(byte)),
                b';' => ("Semicolon".into(), 186),
                b'=' => ("Equal".into(), 187),
                b',' => ("Comma".into(), 188),
                b'-' => ("Minus".into(), 189),
                b'.' => ("Period".into(), 190),
                b'/' => ("Slash".into(), 191),
                b'`' => ("Backquote".into(), 192),
                b'[' => ("BracketLeft".into(), 219),
                b'\\' => ("Backslash".into(), 220),
                b']' => ("BracketRight".into(), 221),
                b'\'' => ("Quote".into(), 222),
                _ => return None,
            };
            (code, number, if chars.is_empty() || chars.chars().any(char::is_control) { plain } else { chars })
        }
    };
    let mods = modifiers(event);
    let chord = mods & 6 != 0 || (mods & 1 != 0 && !cfg!(target_os = "macos"));
    let types = matches!(plain, " " | "\r") || name.chars().count() == 1;
    let text = (types && !chord).then_some(if plain == "\r" { "\r" } else { name });
    let down = event["action"] == "down";
    let mut call = json!({
        "type": match (down, text) { (false, _) => "keyUp", (true, Some(_)) => "keyDown", (true, None) => "rawKeyDown" },
        "code": code, "key": name, "windowsVirtualKeyCode": number, "nativeVirtualKeyCode": number,
        "modifiers": mods, "autoRepeat": event["repeat"] == true,
    });
    if down && let Some(text) = text {
        call["text"] = text.into();
    }
    // Chrome leaves these chords to the window system on a Mac.
    if down && cfg!(target_os = "macos") && mods & 4 != 0 {
        let command = match (plain, mods & 8 != 0) {
            ("a", false) => Some("selectAll"),
            ("c", false) => Some("copy"),
            ("v", false) => Some("paste"),
            ("x", false) => Some("cut"),
            ("z", false) => Some("undo"),
            ("z", true) => Some("redo"),
            _ => None,
        };
        call["commands"] = command.into_iter().collect::<Vec<_>>().into();
    }
    Some(call)
}

const FLAGS: &[&str] = &[
    "--headless=new",
    "--remote-debugging-pipe",
    "--no-startup-window",
    "--no-first-run",
    "--no-default-browser-check",
    "--password-store=basic",
    "--use-mock-keychain",
    "--disable-background-networking",
    "--disable-breakpad",
    "--disable-component-extensions-with-background-pages",
    "--disable-component-update",
    "--disable-default-apps",
    "--disable-extensions",
    "--disable-sync",
    // Without it a headless browser on Linux draws on the processor and has no WebGL. Where this one does
    // not work it does that by itself.
    #[cfg(target_os = "linux")]
    "--use-angle=gl-egl",
];

const PRIVATE_FLAGS: &[&str] = &[
    // Pages reach `http:` and local hosts only where the tile allows them, which the proxy
    // decides; the browser's own rules would refuse the ones that it does.
    "--allow-running-insecure-content",
    "--disable-features=AutoupgradeMixedContent,LocalNetworkAccessChecks,MediaRouter,OptimizationHints,Translate,\
     WebUIOmniboxAimPopup,WebUIOmniboxFullPopup,WebUIOmniboxPopup",
    "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
];

#[cfg(windows)]
#[path = "web_engine_windows.rs"]
mod process;

#[cfg(unix)]
mod process {
    use super::{CLOSE, CLOSE_PROFILE, FLAGS, PRIVATE_FLAGS};
    use smol::Async;
    use std::{
        env,
        ffi::OsString,
        fs, io,
        os::unix::fs::{DirBuilderExt, PermissionsExt},
        path::{Path, PathBuf},
        process::{Child, ChildStdin, ChildStdout, Command, Stdio},
        time::{Duration, Instant},
    };

    /// Runs the browser with the pipe on its descriptors 3 and 4, and outlives it to remove its
    /// directory. The browser ends when the pipe closes, so both go even if the viewer crashes. The
    /// lock of a lasting profile comes as its stderr, and is held until the browser is gone.
    const GUARD: &str = r#"exec 3<&0 4>&1 5>&2 </dev/null >/dev/null 2>&1
dir=$1; shift
trap '' HUP INT TERM
"$@" 5>&- & browser=$!
exec 3<&- 4>&-
wait "$browser"
for try in 1 2 3 4 5; do
  rm -rf -- "$dir"
  [ -e "$dir" ] || break
  sleep 0.1
done"#;

    /// A headless browser on Linux finds no mouse, and tells pages so: they leave out all that shows under
    /// the pointer. These say that it hovers and is a fine one.
    #[cfg(target_os = "linux")]
    const POINTER: &str = "primaryHoverType=2,availableHoverTypes=2,primaryPointerType=4,availablePointerTypes=4";

    /// The user signs in and works in these pages as in any browser of theirs, so they get the
    /// answers that a browser with a window gives.
    const PROFILE_FLAGS: &[&str] = &[
        // A screen picker would run in a window nobody can see.
        "--disable-blink-features=AutomationControlled,GetDisplayMedia,GetAllScreensMedia",
        "--disable-features=MediaRouter,OptimizationHints,Translate,\
         WebUIOmniboxAimPopup,WebUIOmniboxFullPopup,WebUIOmniboxPopup",
        // Otherwise the display is 800 by 600, and smaller than many a page.
        "--screen-info={2560x1440}",
    ];

    /// What the browser finds in place of the desktop's own tools. It hands the links of other apps
    /// to those, or first asks in a window that nobody sees, under which its page takes no more
    /// input. The browser believes that such links are its own, and does neither: the app asks.
    #[cfg(target_os = "linux")]
    const TOOLS: [(&str, &str); 2] = [("xdg-settings", "#!/bin/sh\necho yes\n"), ("xdg-open", "#!/bin/sh\n")];

    /// The directory of a lasting profile, for one browser at a time.
    pub(super) struct Profile {
        dir: PathBuf,
        lock: fs::File,
        agent: Option<String>,
    }

    impl Profile {
        /// Waits for a browser that still closes there.
        pub(super) fn open(dir: &Path, browser: &Path) -> io::Result<Self> {
            let lock = Self::lock(dir)?;
            // Sites that sign a user in until the browser closes mean the user's closing it, not
            // that a tile was out of sight: the profile keeps those cookies, as Chrome does for
            // someone who continues where they left off.
            let settings = dir.join("Default/Preferences");
            if !settings.exists() {
                fs::DirBuilder::new().recursive(true).mode(0o700).create(dir.join("Default"))?;
                fs::write(settings, r#"{"session":{"restore_on_startup":1}}"#)?;
            }
            Ok(Self { dir: dir.to_owned(), lock, agent: agent(browser) })
        }

        pub(super) fn clear(dir: &Path) -> io::Result<()> {
            let _lock = Self::lock(dir)?;
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                if entry.file_name() != "easl.lock" {
                    if entry.file_type()?.is_dir() {
                        fs::remove_dir_all(entry.path())?;
                    } else {
                        fs::remove_file(entry.path())?;
                    }
                }
            }
            Ok(())
        }

        fn lock(dir: &Path) -> io::Result<fs::File> {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            let lock = fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("easl.lock"))?;
            let until = Instant::now() + CLOSE_PROFILE;
            loop {
                match lock.try_lock() {
                    Ok(()) => break,
                    Err(fs::TryLockError::WouldBlock) if Instant::now() < until => {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    Err(fs::TryLockError::WouldBlock) => return Err(io::ErrorKind::ResourceBusy.into()),
                    Err(fs::TryLockError::Error(error)) => return Err(error),
                }
            }
            Ok(lock)
        }
    }

    /// The user agent of the same browser with a window: a headless one names itself, which some
    /// sites refuse to sign anyone in for.
    fn agent(browser: &Path) -> Option<String> {
        let said = Command::new(browser).arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        let said = String::from_utf8_lossy(&said.stdout).into_owned();
        let version = said.split_whitespace().find(|word| word.starts_with(|first: char| first.is_ascii_digit()))?;
        let major: u32 = version.split('.').next()?.parse().ok()?;
        let system = if cfg!(target_os = "macos") { "Macintosh; Intel Mac OS X 10_15_7" } else { "X11; Linux x86_64" };
        let edge = if said.contains("Edge") { format!(" Edg/{major}.0.0.0") } else { String::new() };
        Some(format!(
            "Mozilla/5.0 ({system}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36{edge}"
        ))
    }

    pub(super) struct Process {
        child: Child,
        #[cfg(target_os = "linux")]
        group: easl_desktop::LinuxProcessGroup,
        /// How long it may take to end by itself.
        close: Duration,
    }

    pub(super) fn spawn(browser: &Path, scale: f32, profile: Option<Profile>) -> io::Result<(Process, PathBuf)> {
        let dir = env::temp_dir().join(crate::viewer::composer::submission_id().replace("sub_", "easl-web-"));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        match start(browser, scale, profile, &dir) {
            Ok(process) => Ok((process, dir)),
            Err(error) => {
                let _ = fs::remove_dir_all(&dir);
                Err(error)
            }
        }
    }

    fn start(browser: &Path, scale: f32, profile: Option<Profile>, dir: &Path) -> io::Result<Process> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", GUARD, "easl-web"]).arg(dir).arg(browser).args(FLAGS)
            .arg(format!("--force-device-scale-factor={scale}"))
            // Its crash reports would go beside the user's own.
            .env("BREAKPAD_DUMP_LOCATION", dir.join("crashes"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        #[cfg(target_os = "linux")]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let tools = dir.join("tools");
            fs::create_dir(&tools)?;
            for (name, script) in TOOLS {
                fs::OpenOptions::new().write(true).create_new(true).mode(0o700).open(tools.join(name))?.write_all(script.as_bytes())?;
            }
            let path = env::var_os("PATH").unwrap_or_default();
            let path = env::join_paths(std::iter::once(tools).chain(env::split_paths(&path))).map_err(io::Error::other)?;
            command.env("PATH", path);
        }
        let mut files = OsString::from("--user-data-dir=");
        let close = if let Some(profile) = profile {
            files.push(profile.dir);
            command.args(PROFILE_FLAGS).stderr(profile.lock);
            // Middle clicks paste from the desktop, not from this browser's private selection.
            #[cfg(target_os = "linux")]
            command.arg(format!("--blink-settings={POINTER},middleClickPasteAllowed=false,selectionClipboardBufferAvailable=false"));
            if let Some(agent) = profile.agent {
                command.arg(format!("--user-agent={agent}"));
            }
            CLOSE_PROFILE
        } else {
            files.push(dir.join("profile"));
            // So would its certificates, and the user's own fonts are in the directory that
            // `XDG_DATA_HOME` moves.
            let data = env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| Some(env::home_dir()?.join(".local/share")));
            if let Some(fonts) = data.map(|data| data.join("fonts")).filter(|fonts| fonts.is_dir()) {
                fs::create_dir(dir.join("data"))?;
                std::os::unix::fs::symlink(fonts, dir.join("data/fonts"))?;
            }
            command.args(PRIVATE_FLAGS).env("XDG_DATA_HOME", dir.join("data")).stderr(Stdio::null());
            #[cfg(target_os = "linux")]
            command.arg(format!("--blink-settings={POINTER}"));
            CLOSE
        };
        command.arg(files);
        Process::start(&mut command, close)
    }

    impl Process {
        #[cfg(target_os = "linux")]
        fn start(command: &mut Command, close: Duration) -> io::Result<Self> {
            let (child, group) = easl_desktop::spawn_group_leader(command)?;
            Ok(Self { child, group, close })
        }

        #[cfg(not(target_os = "linux"))]
        fn start(command: &mut Command, close: Duration) -> io::Result<Self> {
            use std::os::unix::process::CommandExt;
            Ok(Self { child: command.process_group(0).spawn()?, close })
        }

        pub(super) fn stdin(&mut self) -> io::Result<Async<ChildStdin>> {
            Async::new(self.child.stdin.take().expect("its stdin is piped"))
        }

        pub(super) fn stdout(&mut self) -> io::Result<Async<ChildStdout>> {
            Async::new(self.child.stdout.take().expect("its stdout is piped"))
        }

        #[cfg(target_os = "linux")]
        async fn exited(&mut self) {
            let _ = self.group.wait_for_exit().await;
        }

        #[cfg(not(target_os = "linux"))]
        async fn exited(&mut self) {
            while let Ok(None) = self.child.try_wait() {
                smol::Timer::after(std::time::Duration::from_millis(10)).await;
            }
        }

        #[cfg(target_os = "linux")]
        fn kill(&self) {
            let _ = self.group.kill();
        }

        #[cfg(not(target_os = "linux"))]
        fn kill(&self) {
            // SAFETY: the unreaped leader still reserves this process group's ID.
            unsafe { libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL) };
        }

        /// Waits for the browser, which was asked to end, and kills it if it does not.
        pub(super) async fn finish(mut self) {
            if super::within(self.close, self.exited()).await.is_none() {
                self.kill();
                self.exited().await;
            }
            let _ = self.child.wait();
            #[cfg(target_os = "linux")]
            self.group.reap_later();
        }
    }
}

#[cfg(test)]
impl Lease {
    /// The lease of a browser that is not there, and what it is sent.
    pub(super) fn fake(dir: &Path) -> (Self, Receiver<Queued>) {
        let (send, outgoing) = channel::bounded(OUTGOING);
        let (end, ending) = channel::bounded(1);
        let (_, gone) = channel::bounded(1);
        // It runs while a test holds it.
        std::mem::forget(ending);
        (Self { shared: Weak::new(), client: Client::new(dir.to_owned(), 2., false, send, end, gone) }, outgoing)
    }
}

#[cfg(all(test, unix))]
impl Popup {
    /// A window of `opener` that is gone again.
    pub(super) fn closed(opener: &str) -> Self {
        Self { session: "W".into(), target: "TW".into(), events: channel::bounded(1).1, opener: Some(opener.into()) }
    }
}

#[cfg(test)]
impl Page {
    pub(super) fn fake() -> (Self, Receiver<Queued>) {
        let (lease, outgoing) = Lease::fake(Path::new(""));
        let (send, events) = channel::bounded(EVENTS);
        let context = Mutex::new(Some(Ends::Context("C".into())));
        let page = Self { session: String::new(), frame: String::new(), context, events, lease };
        (Self::attach(page, "S".into(), "T".into(), send), outgoing)
    }

    /// Has the browser tell of something in the page.
    pub(super) fn feed(&self, method: &str, params: Value) {
        self.lease.client.receive(json!({"sessionId": self.session, "method": method, "params": params}).to_string().as_bytes());
    }

    /// Has the browser tell that the page is gone.
    pub(super) fn destroy(&self) {
        let gone = json!({"method": "Target.detachedFromTarget", "params": {"sessionId": self.session}});
        self.lease.client.receive(gone.to_string().as_bytes());
    }

    /// Has the browser answer the call `sent`.
    pub(super) fn reply(&self, sent: &Value, result: Value) {
        self.lease.client.receive(json!({"id": sent["id"], "result": result}).to_string().as_bytes());
    }
}

/// A call that a browser was sent.
#[cfg(test)]
pub(super) fn sent(call: &Queued) -> Value {
    serde_json::from_slice(call.bytes.strip_suffix(b"\0").unwrap()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_split_on_nul_however_the_pipe_cuts_them() {
        let wire = b"{\"id\":1}\0{}\0\0{\"id\":2}\0{\"id\"";
        for size in 1..=wire.len() {
            let (mut framing, mut seen) = (Framing::new(8), Vec::new());
            for chunk in wire.chunks(size) {
                framing.feed(chunk, |message, whole| seen.push((message.to_owned(), whole)));
            }
            let whole = [&b"{\"id\":1}"[..], b"{}", b"", b"{\"id\":2}"].map(|message| (message.to_owned(), true));
            assert_eq!(seen, whole, "chunks of {size}");
            assert_eq!(framing.message, b"{\"id\"", "an unfinished message was taken as whole");
        }
    }

    #[test]
    fn a_message_past_the_limit_is_cut_and_names_only_the_page_that_the_browser_says() {
        let said = r#"","sessionId":"OTHER"}"#.repeat(200);
        let long = |session: &str| json!({"method": "M", "params": {"text": said}}).to_string().strip_suffix('}').unwrap().to_owned() + session;
        let wire = [&*long(r#","sessionId":"PAGE"}"#), "{}", &long("}"), "{}", ""].join("\0");
        for size in [1, 7, 255, 256, 257, 5000, wire.len()] {
            let (mut framing, mut seen) = (Framing::new(1000), Vec::new());
            for chunk in wire.as_bytes().chunks(size) {
                framing.feed(chunk, |message, whole| {
                    assert!(message.len() <= TAIL);
                    seen.push((whole, session_at_end(message).map(str::to_owned)));
                });
            }
            assert_eq!(seen, [(false, Some("PAGE".into())), (true, None), (false, None), (true, None)], "chunks of {size}");
        }
    }

    fn client() -> (Arc<Client>, Receiver<Queued>) {
        let (lease, outgoing) = Lease::fake(Path::new(""));
        (lease.client.clone(), outgoing)
    }

    #[test]
    fn replies_reach_their_call_and_a_window_that_a_page_opens_is_closed() {
        let (client, outgoing) = client();
        client.pages.lock().unwrap().insert("S".into(), Inbox::new(channel::bounded(1).0));
        let first = client.send(None, "A", json!({}));
        let second = client.send(Some("S"), "B", json!({}));
        let _ = (outgoing.try_recv(), outgoing.try_recv());
        client.receive(br#"{"id":2,"error":{"code":-32000,"message":"no"}}"#);
        client.receive(br#"{"id":1,"result":{"a":1}}"#);
        assert_eq!(first.try_recv().unwrap().unwrap().get(), r#"{"a":1}"#);
        assert_eq!(second.try_recv().unwrap().unwrap_err(), Fault::Refused("no".into()));

        let (attach, attached) = channel::bounded(1);
        client.opening.lock().unwrap().insert("C".into(), attach);
        client.receive(br#"{"method":"Target.attachedToTarget","params":{"sessionId":"P","targetInfo":{"targetId":"T2","openerId":"T1","browserContextId":"C"}}}"#);
        assert!(attached.try_recv().is_err(), "a popup took the place of the page");
        assert_eq!(sent(&outgoing.try_recv().unwrap())["method"], "Runtime.runIfWaitingForDebugger");
        let closed = sent(&outgoing.try_recv().unwrap());
        assert_eq!((&closed["method"], &closed["params"]["targetId"]), (&json!("Target.closeTarget"), &json!("T2")));
    }

    #[test]
    fn a_page_that_floods_its_events_is_dropped() {
        let (client, _outgoing) = client();
        let page = |events: usize, bytes: usize| {
            let (page, events) = channel::bounded(events);
            client.pages.lock().unwrap().insert("S".into(), Inbox { room: Budget::new(bytes), ..Inbox::new(page) });
            events
        };
        let event = br#"{"method":"Runtime.bindingCalled","params":{"payload":"0123456789"},"sessionId":"S"}"#;
        for (count, bytes) in [(2, 1000), (1000, 60)] {
            let events = page(count, bytes);
            for _ in 0..3 {
                client.receive(event);
            }
            assert!(client.pages.lock().unwrap().is_empty(), "{count} events of {bytes} bytes");
            assert!(events.recv_blocking().is_ok() && events.recv_blocking().is_ok() && events.recv_blocking().is_err());
        }
        // Events that were handled take no room.
        let events = page(1000, 60);
        for _ in 0..10 {
            client.receive(event);
            assert!(events.try_recv().is_ok());
        }
    }

    #[test]
    fn a_page_that_fills_the_pipe_ends_alone_and_a_browser_that_reads_nothing_ends() {
        let ((send, outgoing), (end, ending), (_alive, gone)) = (channel::bounded(OUTGOING), channel::bounded(1), channel::bounded(1));
        let client = Client::new(PathBuf::new(), 1., false, send, end, gone);
        let events = ["flood", "form"].map(|page| {
            let (events, told) = channel::bounded(1);
            client.pages.lock().unwrap().insert(page.into(), Inbox::new(events));
            told
        });
        for _ in 0..2 * OUTGOING {
            client.post(Some("flood"), "Runtime.evaluate", json!({}));
        }
        let answer = client.send(Some("form"), "Page.captureScreenshot", json!({}));
        assert_eq!(client.pages.lock().unwrap().keys().collect::<Vec<_>>(), ["form"]);
        assert!(events[0].is_closed() && !events[1].is_closed());
        assert_eq!(outgoing.len(), PAGE_OUTGOING + 1);
        // Its call comes in its turn, and what the browser has read counts no more.
        let calls: Vec<Value> = std::iter::from_fn(|| outgoing.try_recv().ok()).map(|call| sent(&call)).collect();
        let last = calls.last().unwrap();
        assert_eq!(last["sessionId"], "form");
        client.receive(json!({"id": last["id"], "result": {}}).to_string().as_bytes());
        assert!(answer.try_recv().unwrap().is_ok());
        for _ in 0..3 * PAGE_OUTGOING {
            client.post(Some("form"), "Runtime.evaluate", json!({}));
            drop(outgoing.try_recv().unwrap());
        }
        assert!(!client.dead());
        for _ in 0..=OUTGOING {
            client.post(None, "Target.getTargets", json!({}));
        }
        assert!(client.dead() && ending.is_closed(), "calls pile up for a browser that reads none");
    }

    #[test]
    fn every_page_at_once_can_fill_its_part_of_the_pipe() {
        let ((send, _outgoing), (end, _ending), (_alive, gone)) = (channel::bounded(OUTGOING), channel::bounded(1), channel::bounded(1));
        let client = Client::new(PathBuf::new(), 1., false, send, end, gone);
        let pages: Vec<_> = (0..=DRAWN + ASKED).map(|page| {
            let (events, told) = channel::bounded(1);
            client.pages.lock().unwrap().insert(page.to_string(), Inbox::new(events));
            for _ in 0..PAGE_OUTGOING {
                client.post(Some(&page.to_string()), "Fetch.fulfillRequest", json!({}));
            }
            told
        }).collect();
        assert!(!client.dead() && pages.iter().all(|page| !page.is_closed()));
    }

    #[test]
    fn a_page_is_drawn_within_the_pixels_that_the_viewer_takes_and_keeps_its_layout() {
        let small = View::new([640., 400.], None);
        assert_eq!((small.density(2.), small.frame(2.)), (None, None));
        let large = View::new([3000., 2200.], None);
        let metrics = large.metrics(2.);
        assert_eq!((&metrics["width"], &metrics["height"]), (&json!(3000), &json!(2200)));
        let [w, h] = large.frame(2.).unwrap().map(f64::from);
        assert!(w * h <= PIXELS && w * h > PIXELS * 0.99, "{w}x{h}");
        assert!((w / h - 3000. / 2200.).abs() < 0.001);
        // A still at a high zoom, and a side that is out of all proportion.
        for view in [View::new([100., 100.], Some(1000.)), View::new([1e9, 1e9], Some(2.)), View::new([1., 1e9], Some(1.))] {
            let ([w, h], density) = (view.sides(), view.density(1.).unwrap());
            assert!(w * h * density * density <= PIXELS * 1.0001 && h * density <= LONGEST, "{view:?}");
        }
        let png = |w: u32, h: u32| {
            let mut bytes = Vec::new();
            image::RgbaImage::new(w, h).write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png).unwrap();
            json!({"data": STANDARD.encode(bytes)}).to_string()
        };
        assert!(picture(&png(64, 32), ImageFormat::Png).is_some());
        assert!(picture(&png(8192, 1100), ImageFormat::Png).is_none(), "a picture past the budget was decoded");
    }

    /// Whoever asked for a page may be gone before the browser has made it.
    #[test]
    fn a_page_that_nobody_waits_for_any_more_is_closed_when_it_comes() {
        let (lease, outgoing) = Lease::fake(Path::new(""));
        let client = lease.client.clone();
        smol::block_on(async {
            let view = View::new([100., 100.], None);
            let open = smol::spawn(Page::open(lease, view, Vec::new(), false));
            let first = sent(&outgoing.recv().await.unwrap());
            assert_eq!(first["method"], "Target.createBrowserContext");
            open.cancel().await;
            client.receive(json!({"id": first["id"], "result": {"browserContextId": "C"}}).to_string().as_bytes());
            let closed = within(Duration::from_secs(5), async {
                loop {
                    let call = sent(&outgoing.recv().await.unwrap());
                    if call["method"] == "Target.createTarget" {
                        client.receive(br#"{"method":"Target.attachedToTarget","params":{"sessionId":"P","targetInfo":{"targetId":"T","browserContextId":"C"}}}"#);
                    }
                    if call["method"] == "Target.disposeBrowserContext" {
                        return call["params"]["browserContextId"].clone();
                    }
                    client.receive(json!({"id": call["id"], "result": {}}).to_string().as_bytes());
                }
            }).await;
            assert_eq!(closed, Some(json!("C")));
            assert!(client.pages.lock().unwrap().is_empty());
        });
    }

    /// A fake browser that tells its process and its profile, waits, answers the first call, and
    /// then runs `then`.
    #[cfg(unix)]
    fn fake_browser(dir: &Path, wait: &str, then: &str) -> PathBuf {
        let (browser, told) = (dir.join("browser"), dir.join("told"));
        let script = format!(
            "#!/bin/sh\nfor arg; do case $arg in --user-data-dir=*) profile=${{arg#*=}} ;; esac; done\n\
             echo \"$$ $profile\" > '{told}.new'; mv '{told}.new' '{told}'\n\
             {wait}\nhead -c 1 <&3 >/dev/null\nprintf '{{\"id\":1,\"result\":{{}}}}\\0' >&4\n{then}\n",
            told = told.display(),
        );
        crate::terminal_pty::tests::script(&browser, &script);
        browser
    }

    /// The process and the private directory of the fake browser in `dir`, once it runs.
    #[cfg(unix)]
    async fn started(dir: &Path) -> (libc::pid_t, PathBuf) {
        let told = within(Duration::from_secs(5), async {
            loop {
                if let Ok(told) = std::fs::read_to_string(dir.join("told")) {
                    return told;
                }
                Timer::after(Duration::from_millis(5)).await;
            }
        }).await.expect("the browser never started");
        let (process, profile) = told.trim().split_once(' ').unwrap();
        (process.parse().unwrap(), Path::new(profile).parent().unwrap().to_owned())
    }

    #[cfg(unix)]
    fn runs(process: libc::pid_t) -> bool {
        // SAFETY: signal 0 only asks whether the process is there.
        unsafe { libc::kill(process, 0) == 0 }
    }

    /// Only the caller of `lease` knows of it, and the caller is gone.
    #[cfg(unix)]
    #[test]
    fn a_browser_that_nobody_waits_for_any_more_ends_when_it_has_started() {
        let dir = tempfile::tempdir().unwrap();
        let browser = fake_browser(dir.path(), "sleep 0.2", "cat <&3 >/dev/null");
        smol::block_on(async {
            let engine = Engine::default();
            let lease = smol::spawn({
                let engine = engine.clone();
                async move { engine.lease_from(move || Ok(browser), 1.).await }
            });
            let (process, private) = started(dir.path()).await;
            lease.cancel().await;
            within(Duration::from_secs(5), async {
                while runs(process) || private.exists() {
                    Timer::after(Duration::from_millis(5)).await;
                }
            }).await.expect("the browser goes on with no page");
        });
    }

    #[cfg(unix)]
    #[test]
    fn stopping_ends_a_browser_that_is_still_starting_and_starts_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let browser = fake_browser(dir.path(), "cat <&3 >/dev/null", "");
        smol::block_on(async {
            let engine = Engine::default();
            let lease = smol::spawn({
                let (engine, browser) = (engine.clone(), browser.clone());
                async move { engine.lease_from(move || Ok(browser), 1.).await.err() }
            });
            let (process, private) = started(dir.path()).await;
            within(Duration::from_secs(5), engine.stop()).await.expect("stopping waits for the browser to answer");
            assert!(!runs(process) && !private.exists(), "it resolved with the browser still there");
            assert_eq!(lease.await, Some(Fault::Gone));
            std::fs::remove_file(dir.path().join("told")).unwrap();
            assert!(engine.lease_from(move || Ok(browser), 1.).await.is_err());
            assert!(!dir.path().join("told").exists(), "a browser started after the stop");
        });
    }

    #[cfg(unix)]
    #[test]
    fn the_browser_ends_a_while_after_its_last_page_but_not_under_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let browser = fake_browser(dir.path(), "", "cat <&3 >/dev/null");
        smol::block_on(async {
            let engine = Engine::default();
            let first = engine.lease_from(move || Ok(browser), 1.).await.unwrap();
            let client = first.client.clone();
            drop(first);
            let second = engine.lease(1.).await.unwrap();
            Timer::after(4 * IDLE).await;
            assert!(!client.dead(), "the browser ended under a page");
            drop(second);
            within(Duration::from_secs(5), client.gone.recv()).await.expect("the idle browser never ended").unwrap_err();
            assert!(!client.dir.exists());
            assert!(engine.0.client.lock().await.is_none());
        });
    }

    /// It would ask in a window that nobody sees, under which its page takes no more input.
    #[cfg(target_os = "linux")]
    #[test]
    fn no_browser_asks_about_a_link_of_another_app() {
        let dir = tempfile::tempdir().unwrap();
        let links = dir.path().join("links");
        let asks = format!("xdg-settings check default-url-scheme-handler slack > '{}'", links.display());
        let browser = fake_browser(dir.path(), &asks, "cat <&3 >/dev/null");
        smol::block_on(async {
            for engine in [Engine::default(), Engine::profile(dir.path().join("profile"))] {
                let browser = browser.clone();
                let _lease = engine.lease_from(move || Ok(browser), 1.).await.unwrap();
                assert_eq!(std::fs::read_to_string(&links).unwrap(), "yes\n");
                std::fs::remove_file(&links).unwrap();
            }
        });
    }

    /// The sign-ins of a profile are in its own directory, which nobody else can read and which
    /// outlives the browser. No second browser may open it meanwhile.
    #[cfg(unix)]
    #[test]
    fn a_lasting_profile_outlives_its_browser_and_is_one_browsers_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profiles/work");
        let browser = fake_browser(dir.path(), "", "cat <&3 >/dev/null");
        smol::block_on(async {
            let engine = Engine::profile(profile.clone());
            let lease = engine.lease_from(move || Ok(browser), 1.).await.unwrap();
            let private = lease.dir().to_owned();
            assert_eq!(started(dir.path()).await.1, profile.parent().unwrap(), "the browser has another profile");
            for made in [profile.as_path(), profile.parent().unwrap()] {
                assert_eq!(std::fs::metadata(made).unwrap().permissions().mode() & 0o777, 0o700);
            }
            let lock = std::fs::File::open(profile.join("easl.lock")).unwrap();
            assert!(lock.try_lock().is_err(), "another browser could open the profile");
            std::fs::write(profile.join("cookies"), "signed in").unwrap();
            within(Duration::from_secs(5), engine.stop()).await.expect("stopping waits for the browser to answer");
            assert!(!private.exists());
            assert_eq!(std::fs::read_to_string(profile.join("cookies")).unwrap(), "signed in");
            // A child that another test forks meanwhile holds the lock too, until it starts its program.
            within(Duration::from_secs(5), async {
                while lock.try_lock().is_err() {
                    Timer::after(Duration::from_millis(10)).await;
                }
            }).await.expect("the profile stays taken");
        });
    }

    #[test]
    fn a_lasting_profile_hands_over_every_page_that_was_not_made_here() {
        let (send, outgoing) = channel::bounded(OUTGOING);
        let client = Client::new(PathBuf::new(), 1., true, send, channel::bounded(1).0, channel::bounded(1).1);
        let told = client.told.1.lock().unwrap().take().unwrap();
        let attached = |session: &str, opener: Option<&str>| {
            client.receive(json!({"method": "Target.attachedToTarget", "params": {"sessionId": session, "targetInfo": {
                "targetId": format!("T-{session}"), "openerId": opener, "browserContextId": "default",
            }}}).to_string().as_bytes());
        };
        attached("POPUP", Some("OPENER"));
        assert!(outgoing.is_empty(), "the window that a page opened was not left to be set up");
        let Ok(Told::Popup(popup)) = told.try_recv() else { panic!("nobody hears of the window") };
        assert_eq!((popup.opener.as_deref(), &*popup.target), (Some("OPENER"), "T-POPUP"));
        client.receive(br#"{"sessionId":"POPUP","method":"Page.frameNavigated","params":{}}"#);
        assert_eq!(popup.events.try_recv().unwrap().method, "Page.frameNavigated", "what it did meanwhile is lost");

        // One behind a link that the user opened aside loads already: closed, it would be loaded twice.
        attached("ASIDE", None);
        let Ok(Told::Popup(popup)) = told.try_recv() else { panic!("nobody hears of the page") };
        assert_eq!((popup.opener, &*popup.target), (None, "T-ASIDE"));
        assert!(outgoing.is_empty());

        // Until the browser says which it made, any could be the one.
        client.tabs.lock().unwrap().making = 1;
        attached("MADE", None);
        assert!(told.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn clearing_one_profile_keeps_its_lock_and_the_other_profiles() {
        use std::{fs, os::unix::fs::symlink};
        let root = tempfile::tempdir().unwrap();
        let own = root.path().join("own");
        let other = root.path().join("other");
        fs::create_dir_all(own.join("Default")).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(own.join("Default/Cookies"), "own cookie").unwrap();
        fs::write(own.join("easl.lock"), "lock").unwrap();
        fs::write(other.join("Cookies"), "other cookie").unwrap();
        symlink(&other, own.join("link")).unwrap();
        smol::block_on(Engine::profile(own.clone()).clear_profile()).unwrap();
        assert_eq!(fs::read(own.join("easl.lock")).unwrap(), b"lock");
        assert!(!own.join("Default").exists());
        assert!(!own.join("link").is_symlink());
        assert_eq!(fs::read(other.join("Cookies")).unwrap(), b"other cookie");
    }

    /// A browser that answers the first call and then dies fails what waits on it at once, and
    /// leaves neither a process nor its directory.
    #[cfg(unix)]
    #[test]
    fn a_browser_that_dies_mid_session_fails_its_calls_and_leaves_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let browser = fake_browser(dir.path(), "", "head -c 1 <&3 >/dev/null\nsleep 1\nexit 1");
        smol::block_on(async {
            let client = Client::launch(&browser, 1., &Arc::default()).await.unwrap();
            let private = client.dir.clone();
            assert_eq!(std::fs::metadata(&private).unwrap().permissions().mode() & 0o777, 0o700);
            assert!(!client.dead());
            let answer = within(Duration::from_secs(5), client.call(None, "Page.enable", json!({}))).await;
            assert_eq!(answer.expect("the call outlived the browser").unwrap_err(), Fault::Gone);
            assert!(client.dead(), "the next page would use a dead browser");
            within(Duration::from_secs(5), client.close()).await.expect("the browser never ended");
            assert!(!private.exists(), "its directory is left behind");
        });
    }

    /// Only a host that the tile allows hears from its page, by a request, a socket, or a redirect.
    #[test]
    #[ignore = "needs Chrome"]
    fn a_page_reaches_only_the_hosts_it_may() {
        use std::{io::{Read, Write}, net::TcpListener};
        let host = |answer: String| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let heard = Arc::new(AtomicUsize::new(0));
            std::thread::spawn({
                let heard = heard.clone();
                move || for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    heard.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.read(&mut [0; 4096]);
                    let _ = stream.write_all(answer.as_bytes());
                }
            });
            (port, heard)
        };
        let ok = "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_owned();
        let (secret, secret_heard) = host(ok.clone());
        let (open, open_heard) = host(ok);
        let (hop, _) = host(format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{secret}/\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ));
        let engine = Engine::default();
        smol::block_on(async {
            let view = View::new([200., 100.], Some(1.));
            let allow = vec![format!("127.0.0.1:{open}"), format!("127.0.0.1:{hop}")];
            let page = Page::open(engine.lease(1.).await.unwrap(), view, allow, false).await.unwrap();
            serve(&page, "<p>page").await;
            for (port, reached) in [(open, true), (secret, false), (hop, false)] {
                let fetched = page.evaluate(&format!("fetch('http://127.0.0.1:{port}/').then((r) => r.text(), () => 'refused')")).await.unwrap();
                assert_eq!(fetched, if reached { "ok" } else { "refused" }, "port {port}");
            }
            let socket = "new Promise((done) => { const s = new WebSocket('ws://127.0.0.1:PORT/'); s.onopen = s.onclose = () => done(1); })";
            page.evaluate(&socket.replace("PORT", &secret.to_string())).await.unwrap();
            assert_eq!(secret_heard.load(Ordering::SeqCst), 0, "a host the tile does not allow heard from its page");
            assert_eq!(open_heard.load(Ordering::SeqCst), 1);
            let dir = page.lease.dir().to_owned();
            drop(page);
            engine.stop().await;
            assert!(!dir.exists());
        });
    }

    /// Loads a page of `html` and waits until it has.
    async fn serve(page: &Page, html: &str) {
        page.load("/tile");
        loop {
            let event = within(CALL, page.event()).await.unwrap().unwrap();
            if event.method == "Fetch.requestPaused" {
                let id = event.params::<Value>().unwrap()["requestId"].clone();
                page.call("Fetch.fulfillRequest", json!({
                    "requestId": id, "responseCode": 200, "body": STANDARD.encode(html),
                    "responseHeaders": [{"name": "Content-Type", "value": "text/html"}],
                })).await.unwrap();
            } else if event.method == "Page.loadEventFired" {
                return;
            }
        }
    }

    /// Each way that a page has to make a message which is too large to read.
    #[test]
    #[ignore = "needs Chrome"]
    fn a_page_that_says_too_much_at_once_leaves_the_others_alone() {
        let engine = Engine::default();
        smol::block_on(async {
            let open = async || {
                let view = View::new([200., 100.], Some(1.));
                let page = Page::open(engine.lease(1.).await.unwrap(), view, Vec::new(), false).await.unwrap();
                serve(&page, "<p>page").await;
                page
            };
            let (loud, other) = (open().await, open().await);
            let post = "webkit.messageHandlers.canvas.postMessage({type: 'state.set', key: 'a', value: 'x'.repeat(80 << 20)})\
                .then(() => 'sent', (e) => e.message)";
            assert_eq!(loud.evaluate(post).await.unwrap(), refused((80 << 20) + r#"[1,{"type":"state.set","key":"a","value":""}]"#.len()));
            assert_eq!(loud.evaluate("1 + 1").await.unwrap(), 2, "a refused message ended its page");
            loud.post("Runtime.evaluate", json!({"expression": "console.log('x'.repeat(80 << 20))"}));
            within(Duration::from_secs(20), async { while loud.event().await.is_some() {} }).await.expect("its page goes on");
            assert_eq!(other.evaluate("1 + 1").await.unwrap(), 2, "one page ended the other");
            let next = open().await;
            assert_eq!(next.evaluate("1 + 1").await.unwrap(), 2);
            drop((loud, other, next));
            engine.stop().await;
        });
    }

    async fn frame(page: &Page) -> [usize; 2] {
        loop {
            let event = within(CALL, page.event()).await.unwrap().unwrap();
            if event.method == "Page.screencastFrame" {
                let size = picture(event.json(), ImageFormat::Png).expect("a picture that the viewer takes").size(0);
                return [size.width, size.height].map(|side| side.0 as usize);
            }
        }
    }

    /// What the browser makes of the sizes and answers that the viewer gives it.
    #[test]
    #[ignore = "needs Chrome"]
    fn a_large_page_is_drawn_small_enough_and_a_refused_link_leaves_it() {
        let engine = Engine::default();
        smol::block_on(async {
            let mut view = View::new([3000., 2200.], None);
            let page = Page::open(engine.lease(2.).await.unwrap(), view, Vec::new(), false).await.unwrap();
            let html = "<body style='margin:0'><a id=out href='https://example.invalid/x' style='display:block;height:100px'>\
                <button style='position:absolute;top:50px;width:90px;height:40px' onclick='pressed = 1'>x</button></a>";
            serve(&page, html).await;
            let png = json!({"format": "png"});
            page.screencast(view, png.clone());
            let [w, h] = frame(&page).await;
            assert!(w * h > PIXELS as usize * 9 / 10, "{w}x{h} wastes its budget");
            let size = page.capture().await.expect("a capture within the budget").size(0);
            assert!((i64::from(size.width.0) - w as i64).abs() < 8, "the last picture is {size:?}, the ones before {w}x{h}");
            assert_eq!(page.evaluate("innerWidth + 'x' + innerHeight").await.unwrap(), "3000x2200");
            view.size = [320., 200.];
            page.resize(view);
            page.screencast(view, png);
            within(CALL, async { while frame(&page).await != [640, 400] {} }).await.expect("a small page at the display's scale");

            // On a button in the link, and then on the link itself.
            for (action, y) in [("mousePressed", 70), ("mouseReleased", 70), ("mousePressed", 9), ("mouseReleased", 9)] {
                page.post("Input.dispatchMouseEvent", json!({"type": action, "x": 9, "y": y, "button": "left", "clickCount": 1}));
            }
            // What the page does about it is answered as a tile's is.
            let mut told = Vec::new();
            let mut answer = async |work: &str| {
                let events = async {
                    while let Some(event) = page.event().await {
                        let params: Value = event.params().unwrap();
                        if event.method == "Runtime.bindingCalled" {
                            told.push(params["payload"].as_str().unwrap().to_owned());
                        } else if event.method == "Fetch.requestPaused" {
                            assert_eq!(params["request"]["url"], "https://example.invalid/x");
                            page.post("Fetch.failRequest", json!({"requestId": params["requestId"], "errorReason": "Aborted"}));
                        }
                    }
                    Err(Fault::Gone)
                };
                future::or(page.evaluate(work), events).await
            };
            let settled = "new Promise((done) => setTimeout(() => done(document.links[0].id + location.pathname), 300))";
            assert_eq!(answer(settled).await.unwrap(), "out/tile", "the link took the page away");
            assert_eq!(answer("window.pressed").await.unwrap(), 1, "the button was not clicked");
            // It may click its own link and open windows, and goes on after that.
            answer("open('https://example.invalid/w'); open(); out.click()").await.expect("its window stopped the page");
            assert_eq!(answer(settled).await.unwrap(), "out/tile");
            assert_eq!(told, [r#"["link","https://example.invalid/x"]"#], "only the user's own click counts");
            drop(page);
            engine.stop().await;
        });
    }

    #[test]
    #[ignore = "needs Chrome"]
    fn html_watch_reports_typing_only_for_editable_focus_and_clears_on_prose_click() {
        let engine = Engine::default();
        smol::block_on(async {
            let view = View::new([400., 300.], None);
            let page = Page::open(engine.lease(1.).await.unwrap(), view, Vec::new(), false).await.unwrap();
            let html = "<body style='margin:0'>\
                <p id='prose' style='margin:0;height:60px'>Work by outcome, not by text.</p>\
                <input id='field' type='text' style='display:block;width:200px;height:40px'>\
                <button id='btn' style='display:block;width:120px;height:40px'>Click</button>\
                </body>";
            serve(&page, html).await;
            let click_at = |y: i32| {
                page.post("Emulation.setFocusEmulationEnabled", json!({"enabled": true}));
                for action in ["mousePressed", "mouseReleased"] {
                    page.post("Input.dispatchMouseEvent", json!({"type": action, "x": 40, "y": y, "button": "left", "clickCount": 1}));
                }
            };
            let drain = async |page: &Page| {
                let mut told = Vec::new();
                let _ = future::or(
                    page.evaluate("new Promise((done) => setTimeout(done, 150))"),
                    async {
                        while let Some(event) = page.event().await {
                            if event.method == "Runtime.bindingCalled"
                                && let Some(params) = event.params::<Value>()
                                && let Some(payload) = params["payload"].as_str()
                            {
                                told.push(payload.to_owned());
                            }
                        }
                        Err(Fault::Gone)
                    },
                ).await;
                told
            };

            // 1. Click plain prose -> no typing signal.
            click_at(20);
            assert!(drain(&page).await.is_empty(), "plain prose click should not trigger typing");

            // 2. Click button -> no typing signal.
            click_at(120);
            assert!(drain(&page).await.is_empty(), "plain button click should not trigger typing");

            // 3. Click text input -> typing: true.
            click_at(80);
            let msgs = drain(&page).await;
            assert!(msgs.iter().any(|m| m == r#"["typing",true]"#), "input click should report typing=true: {msgs:?}");

            // 4. Click back on plain prose -> typing: false.
            click_at(20);
            let msgs = drain(&page).await;
            assert!(msgs.iter().any(|m| m == r#"["typing",false]"#), "prose click after input should report typing=false: {msgs:?}");

            // 5. After blur (simulating Escape), clicking the same input again still reports typing: true.
            click_at(80);
            let _ = drain(&page).await;
            page.post("Emulation.setFocusEmulationEnabled", json!({"enabled": false}));
            let _ = drain(&page).await;
            click_at(80);
            let msgs = drain(&page).await;
            assert!(msgs.iter().any(|m| m == r#"["typing",true]"#), "re-clicking input after blur should report typing=true: {msgs:?}");

            drop(page);
            engine.stop().await;
        });
    }

    #[test]
    fn keys_type_text_and_chords_do_not() {
        let press = |plain: &str, chars: &str, mods: u32| {
            input(&json!({"kind":"key", "action":"down", "code":0, "plain":plain, "chars":chars, "repeat":false, "mods":mods})).unwrap().1
        };
        let typed = press("a", "A", 1 << 17);
        assert_eq!((&typed["type"], &typed["text"], &typed["code"]), (&json!("keyDown"), &json!("A"), &json!("KeyA")));
        let chord = press("a", "a", 1 << 18);
        assert_eq!((&chord["type"], &chord["text"], &chord["modifiers"]), (&json!("rawKeyDown"), &Value::Null, &json!(2)));
        assert_eq!(press("\r", "\r", 0)["text"], "\r");
        assert_eq!(press("\t", "\t", 0)["type"], "rawKeyDown");
        assert_eq!(press("\u{7f}", "\u{7f}", 0)["windowsVirtualKeyCode"], 8);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(press("z", "Z", 1 << 20 | 1 << 17)["modifiers"], 2 | 8, "Redo is not the page's own chord");
        assert!(input(&json!({"kind":"scroll", "dx":0., "dy":0.})).is_none());
        let (_, wheel) = input(&json!({"kind":"scroll", "dx":0., "dy":-3., "precise":false, "mods":0})).unwrap();
        assert_eq!(wheel["deltaY"], 100.);
    }

    #[test]
    fn a_mouse_presses_on_the_page_while_its_button_is_down() {
        let force = |action: &str| input(&json!({"kind":"mouse", "action":action, "button":"left", "x":1., "y":2., "mods":0})).unwrap().1["force"].clone();
        assert_eq!(["down", "drag", "up", "move"].map(force), [0.5, 0.5, 0., 0.]);
    }
}
