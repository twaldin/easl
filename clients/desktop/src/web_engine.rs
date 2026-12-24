//! The user's own Chrome, Chromium or Edge, run headless with a private profile for the pages and
//! videos this viewer shows itself. It speaks the DevTools protocol over a pipe, so it opens no
//! port, and it starts only when a tile needs it.

// Windows cannot start one yet: only `Client::launch` is missing there.
#![cfg_attr(not(unix), allow(dead_code))]

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::RenderImage;
use image::ImageFormat;
use serde::Deserialize;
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
/// Whether this platform can run the browser.
pub(super) const SUPPORTED: bool = cfg!(unix);
/// Names the program to run instead of looking for an installed one.
const BROWSER: &str = "EASL_BROWSER";
/// How long the browser stays after its last page.
const IDLE: Duration = if cfg!(test) { Duration::from_millis(50) } else { Duration::from_secs(60) };
const LAUNCH: Duration = Duration::from_secs(20);
const CALL: Duration = Duration::from_secs(10);
#[cfg(unix)]
const CLOSE: Duration = Duration::from_secs(2);
const MAX_MESSAGE: usize = 64 * 1024 * 1024;
const MAX_PIXELS: u64 = 24_000_000;
/// The most a page's events can wait here. A page that floods them is stopped.
const EVENTS: usize = 4096;
const OUTGOING: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Fault {
    /// No browser that can run pages is installed.
    NoBrowser,
    /// This platform cannot run one yet.
    #[cfg_attr(unix, allow(dead_code))]
    Unsupported,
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

/// Starts the browser for the first page that needs it and ends it a while after the last.
#[derive(Clone, Default)]
pub(super) struct Engine(Arc<Shared>);

#[derive(Default)]
struct Shared {
    client: AsyncMutex<Option<Arc<Client>>>,
    uses: AtomicUsize,
    /// Counts the leases taken, so that an idle timer can tell that one came and went.
    taken: AtomicU64,
    stopped: AtomicUsize,
}

/// A video copied here from another host. Its file has no name any more, so it is gone once the
/// browser ends and nothing plays it, even after a crash.
pub(super) struct Copied {
    /// The board and the path it came from.
    pub(super) from: (String, String),
    pub(super) file: Arc<std::fs::File>,
    pub(super) size: u64,
}

/// Keeps the browser running.
pub(super) struct Lease {
    shared: Weak<Shared>,
    client: Arc<Client>,
}

impl Engine {
    pub(super) async fn lease(&self, scale: f32) -> Result<Lease> {
        let shared = &self.0;
        let mut slot = shared.client.lock().await;
        if shared.stopped.load(Ordering::SeqCst) != 0 {
            return Err(Fault::Gone);
        }
        let client = match &*slot {
            Some(client) if !client.dead() => client.clone(),
            _ => {
                *slot = None;
                let client = Client::launch(&find_browser()?, scale).await?;
                slot.insert(client).clone()
            }
        };
        shared.uses.fetch_add(1, Ordering::SeqCst);
        shared.taken.fetch_add(1, Ordering::SeqCst);
        Ok(Lease { shared: Arc::downgrade(shared), client })
    }

    /// Ends the browser for good, and resolves once its processes and files are gone.
    pub(super) fn stop(&self) -> impl Future<Output = ()> + use<> {
        let shared = self.0.clone();
        shared.stopped.store(1, Ordering::SeqCst);
        async move {
            // A launch in progress finishes first, so that what it started ends too.
            let client = shared.client.lock().await.take();
            if let Some(client) = client {
                client.close().await;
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

fn find_browser() -> Result<PathBuf> {
    if cfg!(not(unix)) {
        return Err(Fault::Unsupported);
    }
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
}

impl Event {
    pub(super) fn params<'a, T: Deserialize<'a>>(&'a self) -> Option<T> {
        serde_json::from_str(self.params.get()).ok()
    }

    pub(super) fn json(&self) -> &str {
        self.params.get()
    }
}

type Answer = Result<Box<RawValue>>;

/// Splits what the browser writes into its messages, each of which ends with a NUL.
#[derive(Default)]
struct Framing(Vec<u8>);

impl Framing {
    fn feed(&mut self, mut bytes: &[u8], mut each: impl FnMut(&[u8])) -> io::Result<()> {
        while let Some(end) = bytes.iter().position(|&byte| byte == 0) {
            if self.0.is_empty() {
                each(&bytes[..end]);
            } else {
                self.0.extend_from_slice(&bytes[..end]);
                each(&self.0);
                self.0.clear();
            }
            bytes = &bytes[end + 1..];
        }
        if self.0.len() + bytes.len() > MAX_MESSAGE {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(())
    }
}

/// One running browser.
struct Client {
    dir: PathBuf,
    copied: Mutex<Option<Copied>>,
    outgoing: Sender<Vec<u8>>,
    next: AtomicU64,
    calls: Mutex<HashMap<u64, Sender<Answer>>>,
    pages: Mutex<HashMap<String, Sender<Event>>>,
    /// Browser contexts whose page has not attached yet.
    opening: Mutex<HashMap<String, Sender<Attached>>>,
    /// Closed to end the browser.
    end: Sender<()>,
    /// Closes when its processes and files are gone.
    gone: Receiver<()>,
}

#[derive(Deserialize)]
struct Attached {
    #[serde(rename = "sessionId")]
    session: String,
    #[serde(rename = "targetInfo")]
    target: TargetInfo,
}

#[derive(Deserialize)]
struct TargetInfo {
    #[serde(rename = "targetId")]
    id: String,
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

fn request(id: u64, session: Option<&str>, method: &str, params: Value) -> Vec<u8> {
    let mut message = json!({"id": id, "method": method, "params": params});
    if let Some(session) = session {
        message["sessionId"] = session.into();
    }
    let mut bytes = message.to_string().into_bytes();
    bytes.push(0);
    bytes
}

impl Client {
    fn new(dir: PathBuf, outgoing: Sender<Vec<u8>>, end: Sender<()>, gone: Receiver<()>) -> Arc<Self> {
        Arc::new(Self {
            dir,
            copied: Mutex::default(),
            outgoing,
            next: AtomicU64::new(1),
            calls: Mutex::default(),
            pages: Mutex::default(),
            opening: Mutex::default(),
            end,
            gone,
        })
    }

    #[cfg(not(unix))]
    async fn launch(_: &Path, _: f32) -> Result<Arc<Self>> {
        Err(Fault::Unsupported)
    }

    #[cfg(unix)]
    async fn launch(browser: &Path, scale: f32) -> Result<Arc<Self>> {
        let browser = browser.to_owned();
        let (mut process, dir) = smol::unblock(move || process::spawn(&browser, scale)).await.map_err(|error| {
            eprintln!("start browser: {error}");
            Fault::Gone
        })?;
        let (stdin, stdout) = (process.stdin(), process.stdout());
        let (send, outgoing) = channel::bounded(OUTGOING);
        let (end, ending) = channel::bounded(1);
        let (alive, gone) = channel::bounded::<()>(1);
        let client = Self::new(dir.clone(), send, end, gone);
        smol::spawn({
            let client = client.clone();
            async move {
                if let (Ok(mut stdin), Ok(stdout)) = (stdin, stdout) {
                    client.serve(&mut stdin, stdout, outgoing, ending).await;
                    let close = request(0, None, "Browser.close", json!({}));
                    let _ = within(Duration::from_millis(200), stdin.write_all(&close)).await;
                }
                client.fail();
                process.finish().await;
                let _ = smol::unblock(move || std::fs::remove_dir_all(dir)).await;
                drop(alive);
            }
        })
        .detach();
        // Only pages, each held until it is set up: nothing a page opens runs unseen.
        let attach = json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true, "filter": [{"type": "page"}]});
        let ready = within(LAUNCH, client.send(None, "Target.setAutoAttach", attach).recv()).await;
        match ready {
            Some(Ok(Ok(_))) => Ok(client),
            Some(_) => Err(Fault::Gone),
            None => {
                client.end.close();
                Err(Fault::Slow)
            }
        }
    }

    /// Carries messages both ways until either side ends.
    async fn serve(
        &self,
        stdin: &mut (impl AsyncWrite + Unpin),
        mut stdout: impl AsyncRead + Unpin,
        outgoing: Receiver<Vec<u8>>,
        ending: Receiver<()>,
    ) {
        let read = async {
            let (mut framing, mut buffer) = (Framing::default(), vec![0; 256 * 1024]);
            while let Ok(count @ 1..) = stdout.read(&mut buffer).await {
                if framing.feed(&buffer[..count], |message| self.receive(message)).is_err() {
                    break;
                }
            }
        };
        let write = async {
            while let Ok(bytes) = outgoing.recv().await {
                if stdin.write_all(&bytes).await.is_err() {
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
            let mut pages = self.pages.lock().unwrap();
            if let Some(page) = pages.get(&session)
                && page.try_send(Event { method, params: params.to_owned() }).is_err()
            {
                pages.remove(&session);
            }
        } else if method == "Target.attachedToTarget" {
            let Ok(attached) = serde_json::from_str::<Attached>(params.get()) else { return };
            let context = attached.target.context.as_deref().filter(|_| attached.target.opener.is_none());
            match context.and_then(|context| self.opening.lock().unwrap().remove(context)) {
                Some(opening) => {
                    let _ = opening.try_send(attached);
                }
                // A window that a page opened never runs.
                None => self.post(None, "Target.closeTarget", json!({"targetId": attached.target.id})),
            }
        } else if method == "Target.detachedFromTarget"
            && let Ok(detached) = serde_json::from_str::<Detached>(params.get())
        {
            self.pages.lock().unwrap().remove(&detached.session);
        }
    }

    fn fail(&self) {
        self.end.close();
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

    /// Queues a call. The reply never comes, with an error, if the browser ends.
    fn send(&self, session: Option<&str>, method: &str, params: Value) -> Receiver<Answer> {
        let (reply, answer) = channel::bounded(1);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.calls.lock().unwrap().insert(id, reply);
        // A browser that stopped reading ends, rather than letting requests pile up here.
        if self.outgoing.try_send(request(id, session, method, params)).is_err() {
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

async fn settle(answer: Receiver<Answer>) -> Answer {
    within(CALL, answer.recv()).await.ok_or(Fault::Slow)?.map_err(|_| Fault::Gone)?
}

/// The size a page lays out at, in CSS pixels, and how many pixels each of those has. None: as
/// many as the display the browser started for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct View {
    pub(super) size: [f64; 2],
    pub(super) scale: Option<f64>,
}

impl View {
    fn metrics(self) -> Value {
        let [w, h] = self.size.map(|side| side.round().clamp(1., 8192.) as u32);
        json!({"width": w, "height": h, "deviceScaleFactor": self.scale.unwrap_or(0.), "mobile": false})
    }
}

/// One page, in a browser context of its own that nothing outlives: its cookies and storage go
/// with it, and it reaches no host but those it was opened with.
pub(super) struct Page {
    lease: Lease,
    session: String,
    context: String,
    /// The page's main frame.
    pub(super) frame: String,
    events: Receiver<Event>,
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
    waiting.set(id, [resolve, reject]);
    post(JSON.stringify([id, message]));
  });
  Object.defineProperty(globalThis, 'webkit', { value: { messageHandlers: { canvas: { postMessage } } } });
  Object.defineProperty(globalThis, '__easlReply', { value: (id, value, error) => {
    const call = waiting.get(id);
    waiting.delete(id);
    if (call) error === null ? call[0](value) : call[1](new Error(error));
  } });
})()"#;

/// Runs in a world the page cannot reach: whether the page itself used a wheel or an Esc.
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
  addEventListener('keydown', (event) => {
    if (event.key !== 'Escape' || !event.isTrusted) return;
    const open = document.querySelector('dialog:modal, :popover-open') !== null;
    setTimeout(() => say('escape', open || event.defaultPrevented));
  }, true);
})()"#;

impl Page {
    /// Opens a blank page, set up and ready for [`Page::load`]. It may reach the hosts in `allow`.
    pub(super) async fn open(lease: Lease, view: View, allow: &[String]) -> Result<Self> {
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
        })).await?;
        let Context { id: context } = serde_json::from_str(context.get()).map_err(|_| Fault::Gone)?;
        let (attach, attached) = channel::bounded(1);
        client.opening.lock().unwrap().insert(context.clone(), attach);
        let mut target = view.metrics();
        target["url"] = "about:blank".into();
        target["browserContextId"] = context.clone().into();
        target["newWindow"] = true.into();
        for key in ["deviceScaleFactor", "mobile"] {
            target.as_object_mut().unwrap().remove(key);
        }
        client.post(None, "Target.createTarget", target);
        let attached = within(CALL, attached.recv()).await;
        client.opening.lock().unwrap().remove(&context);
        let (send, events) = channel::bounded(EVENTS);
        let page = Self { session: String::new(), frame: String::new(), context, events, lease };
        let Attached { session, target } = attached.ok_or(Fault::Slow)?.map_err(|_| Fault::Gone)?;
        let page = Self::attach(page, session, target.id, send);
        page.set_up(view).await?;
        Ok(page)
    }

    fn attach(mut page: Self, session: String, frame: String, events: Sender<Event>) -> Self {
        page.lease.client.pages.lock().unwrap().insert(session.clone(), events);
        page.session = session;
        page.frame = frame;
        page
    }

    async fn set_up(&self, view: View) -> Result<()> {
        let color = crate::palette::TILE;
        let [r, g, b] = [16, 8, 0].map(|shift| (color >> shift) & 0xff);
        let calls = [
            ("Page.enable", json!({})),
            ("Runtime.enable", json!({})),
            ("Inspector.enable", json!({})),
            // The viewer answers for the page's own origin, and any document it could go to.
            ("Fetch.enable", json!({"patterns": [
                {"urlPattern": format!("{ORIGIN}/*")}, {"urlPattern": "*", "resourceType": "Document"},
            ]})),
            ("Emulation.setDeviceMetricsOverride", view.metrics()),
            ("Emulation.setEmulatedMedia", json!({"features": [{"name": "prefers-color-scheme", "value": "dark"}]})),
            ("Emulation.setDefaultBackgroundColorOverride", json!({"color": {"r": r, "g": g, "b": b, "a": 1}})),
            ("Page.setInterceptFileChooserDialog", json!({"enabled": true})),
            ("Runtime.addBinding", json!({"name": "easlPost"})),
            ("Runtime.addBinding", json!({"name": "easlWatch", "executionContextName": "easl"})),
            ("Page.addScriptToEvaluateOnNewDocument", json!({"source": CHANNEL})),
            ("Page.addScriptToEvaluateOnNewDocument", json!({"source": WATCH, "worldName": "easl"})),
            ("Runtime.runIfWaitingForDebugger", json!({})),
        ];
        let answers = calls.map(|(method, params)| self.lease.client.send(Some(&self.session), method, params));
        for answer in answers {
            settle(answer).await?;
        }
        Ok(())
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
        self.lease.client.call(Some(&self.session), method, params).await
    }

    pub(super) fn post(&self, method: &str, params: Value) {
        self.lease.client.post(Some(&self.session), method, params);
    }

    pub(super) fn resize(&self, view: View) {
        self.post("Emulation.setDeviceMetricsOverride", view.metrics());
    }

    /// The value of `expression`, as if the user had just clicked.
    pub(super) async fn evaluate(&self, expression: &str) -> Result<Value> {
        #[derive(Deserialize)]
        struct Evaluated {
            result: Remote,
        }
        #[derive(Deserialize)]
        struct Remote {
            #[serde(default)]
            value: Value,
        }
        let answer = self.call("Runtime.evaluate", json!({
            "expression": expression, "awaitPromise": true, "returnByValue": true, "userGesture": true,
        })).await?;
        serde_json::from_str::<Evaluated>(answer.get()).map(|answer| answer.result.value).map_err(|_| Fault::Gone)
    }

    /// What the page shows now, exactly.
    pub(super) async fn capture(&self) -> Result<Arc<RenderImage>> {
        let answer = self.call("Page.captureScreenshot", json!({"format": "png"})).await?;
        smol::unblock(move || picture(answer.get(), ImageFormat::Png)).await.ok_or(Fault::Gone)
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let client = &self.lease.client;
        client.pages.lock().unwrap().remove(&self.session);
        client.post(None, "Target.disposeBrowserContext", json!({"browserContextId": self.context}));
    }
}

/// The image in the `data` of a frame or a capture.
pub(super) fn picture(json: &str, format: ImageFormat) -> Option<Arc<RenderImage>> {
    #[derive(Deserialize)]
    struct Shot<'a> {
        data: &'a str,
    }
    let shot: Shot<'_> = serde_json::from_str(json).ok()?;
    let bytes = STANDARD.decode(shot.data).ok()?;
    let (w, h) = image::ImageReader::with_format(Cursor::new(&bytes), format).into_dimensions().ok()?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return None;
    }
    let mut pixels = image::load_from_memory_with_format(&bytes, format).ok()?.into_rgba8();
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
            let (kind, button, held) = match event["action"].as_str()? {
                "down" => ("mousePressed", "left", 1),
                "up" => ("mouseReleased", "left", 0),
                "drag" => ("mouseMoved", "left", 1),
                _ => ("mouseMoved", "none", 0),
            };
            Some(("Input.dispatchMouseEvent", json!({
                "type": kind, "x": number("x"), "y": number("y"), "button": button, "buttons": held,
                "clickCount": if kind == "mouseMoved" { 0 } else { event["clicks"].as_u64().unwrap_or(1) },
                "modifiers": modifiers(event),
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
            ("z", false) => Some("undo"),
            ("z", true) => Some("redo"),
            _ => None,
        };
        call["commands"] = command.into_iter().collect::<Vec<_>>().into();
    }
    Some(call)
}

#[cfg(unix)]
mod process {
    use super::CLOSE;
    use smol::Async;
    use std::{
        env, fs, io,
        os::unix::fs::DirBuilderExt,
        path::{Path, PathBuf},
        process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    };

    /// Runs the browser with the pipe on its descriptors 3 and 4, and outlives it to remove its
    /// directory. The browser ends when the pipe closes, so both go even if the viewer crashes.
    const GUARD: &str = r#"exec 3<&0 4>&1 </dev/null >/dev/null 2>&1
dir=$1; shift
trap '' HUP INT TERM
"$@" & browser=$!
exec 3<&- 4>&-
wait "$browser"
for try in 1 2 3 4 5; do
  rm -rf -- "$dir"
  [ -e "$dir" ] || break
  sleep 0.1
done"#;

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
        // Pages reach `http:` and local hosts only where the tile allows them, which the proxy
        // decides; the browser's own rules would refuse the ones that it does.
        "--allow-running-insecure-content",
        "--disable-features=AutoupgradeMixedContent,LocalNetworkAccessChecks,MediaRouter,OptimizationHints,Translate",
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
    ];

    pub(super) struct Process {
        child: Child,
        #[cfg(target_os = "linux")]
        group: easl_desktop::LinuxProcessGroup,
    }

    pub(super) fn spawn(browser: &Path, scale: f32) -> io::Result<(Process, PathBuf)> {
        let dir = env::temp_dir().join(crate::viewer::composer::submission_id().replace("sub_", "easl-web-"));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let mut command = Command::new("/bin/sh");
        command.args(["-c", GUARD, "easl-web"]).arg(&dir).arg(browser).args(FLAGS)
            .arg(format!("--force-device-scale-factor={scale}"))
            .arg({
                let mut profile = std::ffi::OsString::from("--user-data-dir=");
                profile.push(dir.join("profile"));
                profile
            })
            // Its crash reports would go beside the user's own profile.
            .env("BREAKPAD_DUMP_LOCATION", dir.join("crashes"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        match Process::start(&mut command) {
            Ok(process) => Ok((process, dir)),
            Err(error) => {
                let _ = fs::remove_dir(&dir);
                Err(error)
            }
        }
    }

    impl Process {
        #[cfg(target_os = "linux")]
        fn start(command: &mut Command) -> io::Result<Self> {
            let (child, group) = easl_desktop::spawn_group_leader(command)?;
            Ok(Self { child, group })
        }

        #[cfg(not(target_os = "linux"))]
        fn start(command: &mut Command) -> io::Result<Self> {
            use std::os::unix::process::CommandExt;
            Ok(Self { child: command.process_group(0).spawn()? })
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
            if super::within(CLOSE, self.exited()).await.is_none() {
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
mod tests {
    use super::*;

    #[test]
    fn messages_split_on_nul_however_the_pipe_cuts_them() {
        let wire = b"{\"id\":1}\0{}\0\0{\"id\":2}\0{\"id\"";
        for size in 1..=wire.len() {
            let (mut framing, mut seen) = (Framing::default(), Vec::new());
            for chunk in wire.chunks(size) {
                framing.feed(chunk, |message| seen.push(message.to_owned())).unwrap();
            }
            assert_eq!(seen, [&b"{\"id\":1}"[..], b"{}", b"", b"{\"id\":2}"], "chunks of {size}");
            assert_eq!(framing.0, b"{\"id\"", "an unfinished message was taken as whole");
        }
        let mut framing = Framing::default();
        assert!(framing.feed(&vec![b'x'; MAX_MESSAGE + 1], |_| panic!("no message ended")).is_err());
    }

    fn client() -> (Arc<Client>, Receiver<Vec<u8>>) {
        let (send, outgoing) = channel::bounded(8);
        let (end, _) = channel::bounded(1);
        let (_, gone) = channel::bounded(1);
        (Client::new(PathBuf::new(), send, end, gone), outgoing)
    }

    #[test]
    fn replies_reach_their_call_and_a_window_that_a_page_opens_is_closed_unrun() {
        let (client, outgoing) = client();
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
        let closed: Value = serde_json::from_slice(outgoing.try_recv().unwrap().strip_suffix(b"\0").unwrap()).unwrap();
        assert_eq!((&closed["method"], &closed["params"]["targetId"]), (&json!("Target.closeTarget"), &json!("T2")));
    }

    #[test]
    fn a_page_that_floods_its_events_is_dropped() {
        let (client, _outgoing) = client();
        let (page, events) = channel::bounded(2);
        client.pages.lock().unwrap().insert("S".into(), page);
        for _ in 0..3 {
            client.receive(br#"{"method":"Runtime.bindingCalled","params":{},"sessionId":"S"}"#);
        }
        assert!(client.pages.lock().unwrap().is_empty());
        assert!(events.recv_blocking().is_ok() && events.recv_blocking().is_ok() && events.recv_blocking().is_err());
    }

    /// A fake browser that answers the first call and then runs `then`.
    #[cfg(unix)]
    fn fake_browser(dir: &Path, then: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let browser = dir.join("browser");
        std::fs::write(&browser, format!("#!/bin/sh\nprintf '{{\"id\":1,\"result\":{{}}}}\\0' >&4\n{then}\n")).unwrap();
        std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o700)).unwrap();
        browser
    }

    #[cfg(unix)]
    #[test]
    fn the_browser_ends_a_while_after_its_last_page_but_not_under_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let browser = fake_browser(dir.path(), "cat <&3 >/dev/null");
        smol::block_on(async {
            let engine = Engine::default();
            let client = Client::launch(&browser, 1.).await.unwrap();
            *engine.0.client.lock().await = Some(client.clone());
            let first = engine.lease(1.).await.unwrap();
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

    /// A browser that answers the first call and then dies fails what waits on it at once, and
    /// leaves neither a process nor its directory.
    #[cfg(unix)]
    #[test]
    fn a_browser_that_dies_mid_session_fails_its_calls_and_leaves_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let browser = fake_browser(dir.path(), "head -c 1 <&3 >/dev/null\nsleep 0.2\nexit 1");
        smol::block_on(async {
            let client = Client::launch(&browser, 1.).await.unwrap();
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
    #[cfg(unix)]
    #[test]
    #[ignore = "needs Chrome"]
    fn a_page_reaches_only_the_hosts_it_may() {
        use std::{io::{Read, Write}, net::TcpListener};
        let serve = |answer: String| {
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
        let (secret, secret_heard) = serve(ok.clone());
        let (open, open_heard) = serve(ok);
        let (hop, _) = serve(format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{secret}/\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ));
        let engine = Engine::default();
        smol::block_on(async {
            let view = View { size: [200., 100.], scale: Some(1.) };
            let allow = [format!("127.0.0.1:{open}"), format!("127.0.0.1:{hop}")];
            let page = Page::open(engine.lease(1.).await.unwrap(), view, &allow).await.unwrap();
            page.load("/tile");
            loop {
                let event = within(CALL, page.event()).await.unwrap().unwrap();
                if event.method == "Fetch.requestPaused" {
                    let id = event.params::<Value>().unwrap()["requestId"].clone();
                    page.call("Fetch.fulfillRequest", json!({
                        "requestId": id, "responseCode": 200, "body": STANDARD.encode("<p>page"),
                        "responseHeaders": [{"name": "Content-Type", "value": "text/html"}],
                    })).await.unwrap();
                } else if event.method == "Page.loadEventFired" {
                    break;
                }
            }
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
}
