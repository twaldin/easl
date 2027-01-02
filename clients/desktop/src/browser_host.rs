//! The web pages that this app draws: one page of the user's own Chrome, in a lasting profile, for
//! each browser tile that names this app as its `drawingMachine`. The same page is what the tile
//! shows, what an agent drives (`browser.call`), and what other viewers see (`surface_host`).
//!
//! A page is loaded when something first needs it. It is hidden from the browser, which then stops
//! its timers and its painting, while no tile, viewer or agent uses it, and gone a while later.
//! Nothing here runs then, but for the one timer that says when.

use super::{
    board_tabs::BoardKey,
    browser_verbs::{self as verbs, Command, Until, is_served_here},
    draws_on::{Machine, Own},
    surface_host::{Stream, Streams},
    web_engine::{self, Answer, Engine, Event, Fault, Lease, Page, Popup, REDRAWN, RESIZED, Told, within},
    web_page::Wheels,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use easl_desktop::browser_surface::{
    Answer as Answered, AnswerOutcome, AnswerValue, Clip, Dialog, DialogKind, ELSEWHERE, Failed, Input, Output, PageState, Picture, SelectMenu,
    SurfaceNotice, Take,
};
use easl_desktop::{
    BoardObject, CodeHost, Frame, Kind, PageLook, TransportError, client_link::{Call, Failure, Identity, Pusher, Reply, Service, machine_name},
    host_ports::{Hold, HostPorts, local_port},
};
use image::ImageFormat;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use smol::{
    Timer,
    channel::{self, Receiver, Sender, TrySendError},
    future,
    io::AsyncReadExt,
    lock::Mutex as AsyncMutex,
    net::TcpStream,
};
use std::{
    collections::HashMap,
    env, fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, Weak,
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

/// How long a page stays visible to its scripts after an agent's last command (docs/contracts.md).
const DRIVEN: Duration = Duration::from_secs(60);
/// How long a page that nobody uses is kept.
const RELEASE: Duration = Duration::from_secs(120);
/// The same for one that would lose what the user did in it, and the most pages that this is for: those
/// that they put something into last, and the two of a sign-in among them.
const UNDONE: Duration = Duration::from_secs(30 * 60);
const UNDONE_PAGES: usize = 8;
/// How long whoever acted last is who a page's next address is credited to.
const CREDIT: Duration = Duration::from_secs(10);
/// How long after the user acts in a page what it copies is meant for their clipboard, and a link
/// to another app is one that they followed.
const ACTED: Duration = Duration::from_secs(5);
/// How long a page that was hidden has to show itself before a command runs in it.
const FIRST_FRAME: Duration = Duration::from_millis(500);
/// How long a window that a page opened has to say where it goes before it becomes a tile.
const POPUP: Duration = Duration::from_millis(500);
const HOST: Duration = Duration::from_secs(15);
/// The least time between two titles of a page.
const TITLES: Duration = Duration::from_secs(1);
/// A page that ends this often within a while is not loaded again.
const CRASHES: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_secs(60);
/// When a local address that did not answer is asked again; from the last on, for as long as its
/// tile is shown.
const RETRIES: [u64; 6] = [1, 2, 4, 8, 15, 5];
/// A page is drawn losslessly unless it moves with frames larger than this, in base64.
const LARGE: usize = 900 * 1024;
const MOVING: Duration = Duration::from_millis(250);
const SETTLED: Duration = Duration::from_millis(400);
/// `SETTLED` for a page that goes over a connection, whose frames are cheap.
const STILL: Duration = Duration::from_millis(120);
/// How long after its user did something or it loaded a page is drawn once more each time it comes to rest,
/// and also while it draws nothing. How much time is between two such times then, and later: a caret blinks
/// for hours.
const USED: Duration = Duration::from_secs(10);
const CALM: Duration = Duration::from_secs(2);
/// How long a page whose window comes back may take to draw at its own size again.
const RETURNS: Duration = Duration::from_millis(300);
/// How many frames that nobody took the browser draws past. It says nothing of the page at one more.
const AHEAD: usize = 2;
/// How much of an image in base64 says its size, with room for a color profile.
const HEAD: usize = 8 * 1024;
/// The most pixels of a page that this machine shows, and of one that goes over a connection.
const PIXELS: f64 = 3840. * 2160.;
const STREAMED_PIXELS: f64 = 3_900_000.;
/// What a page gets no access to by default, as `navigator.permissions` names it.
const DENIED: [&str; 15] = [
    "geolocation", "notifications", "camera", "microphone", "midi", "clipboard-read", "idle-detection", "local-fonts",
    "window-management", "display-capture", "persistent-storage", "background-sync",
    "local-network-access", "local-network", "loopback-network",
];
/// The hosts that every machine has for itself.
const LOCAL: [&str; 5] = ["localhost", "*.localhost", "127.0.0.1", "[::1]", "0.0.0.0"];
const WORLD: &str = "easl";
const SCRIPT: &str = include_str!("browser_page.js");
const CLIPBOARD_FALLBACK: &str = include_str!("browser_clipboard_fallback.js");
const PERMISSIONS: &str = include_str!("browser_permissions.js");

#[path = "browser_permissions.rs"]
mod browser_permissions;
use browser_permissions::{Permission as BrowserPermission, Permits};
const CLIPBOARD: &str = "https://clipboard.easl.invalid";

/// Whether there is a browser to draw the pages of browser tiles with. Windows runs one for HTML
/// and video tiles alone: its browser tiles need profiles that keep sign-ins, which it has not yet.
pub(super) fn installed() -> bool {
    cfg!(unix) && web_engine::find_browser().is_ok()
}

/// [`installed`], looked up once.
pub(super) static INSTALLED: LazyLock<bool> = LazyLock::new(installed);

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Tells everyone who listens that something changed.
pub(super) struct Signal(Mutex<(Sender<()>, Receiver<()>)>);

impl Default for Signal {
    fn default() -> Self {
        Self(Mutex::new(channel::bounded(1)))
    }
}

impl Signal {
    /// Closes with the next [`Signal::wake`].
    pub(super) fn listen(&self) -> Receiver<()> {
        lock(&self.0).1.clone()
    }

    pub(super) fn wake(&self) {
        let mut ends = lock(&self.0);
        if ends.0.receiver_count() > 1 {
            ends.0.close();
            *ends = channel::bounded(1);
        }
    }
}

/// Sends what must not be lost to a reader that may lag behind.
fn push(output: &Sender<Output>, item: Output) {
    if let Err(TrySendError::Full(item)) = output.try_send(item) {
        let output = output.clone();
        smol::spawn(async move { drop(output.send(item).await) }).detach();
    }
}

/// Who made a page go where it went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Actor {
    User,
    System,
    /// The terminal of an agent.
    Agent(String),
}

/// What the host needs of a browser tile.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Tile {
    pub(super) url: String,
    /// The board's word on where the page is to go, which counts up. The page's own reports leave
    /// it as it is.
    pub(super) intent: Option<(u64, String, Actor)>,
    pub(super) profile: Option<String>,
    pub(super) frame: Frame,
    /// What the page lays out at, in CSS pixels.
    pub(super) size: [f64; 2],
}

impl Tile {
    pub(super) fn of(object: &BoardObject) -> Option<Self> {
        let page = object.page.as_deref()?;
        Some(Self {
            url: page.url.clone(),
            intent: page.intent.as_ref().map(|intent| {
                let actor = intent.tile.clone().map_or(Actor::User, Actor::Agent);
                (intent.rev, intent.url.clone(), actor)
            }),
            profile: page.profile.clone(),
            frame: object.frame,
            size: super::browser_tiles::page_size(object.frame, object.content_zoom),
        })
    }

    fn read(object: &Value) -> Option<Self> {
        let object: BoardObject = serde_json::from_str(&object.to_string()).ok()?;
        (object.kind == Kind::Browser).then(|| Self::of(&object)).flatten()
    }
}

/// What the app does for a page.
pub(super) enum Ask {
    /// Shows a tile that the user had a page open.
    Reveal { board: BoardKey, tile: String },
    /// A page closed the tile that it was in: back to the one that opened it.
    Return { board: BoardKey, closed: String, opener: String },
    /// Puts this on the system's clipboard.
    Clip(Clip),
    Primary(String),
    /// Opens a link that is another app's, or that the user wants in their own browser.
    Open(String),
}

pub(super) enum Go {
    Back,
    Forward,
    Reload,
    Stop,
    To(String),
}

/// How large a tile shows its page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shape {
    pub(super) size: [f64; 2],
    /// Device pixels to a CSS pixel.
    pub(super) density: f64,
    /// Whether the app's theme is a light one, which a page may follow.
    pub(super) light: bool,
}

/// A tile, by its board.
pub(super) type Key = (BoardKey, String);

#[derive(Clone)]
pub(super) struct BrowserHost(pub(super) Arc<Shared>);

pub(super) struct Shared {
    identity: Arc<OnceLock<Arc<Identity>>>,
    /// Where the profiles are.
    data: Option<PathBuf>,
    ask: Sender<Ask>,
    links: Mutex<HashMap<BoardKey, Pusher>>,
    /// The board whose tiles [`BrowserHost::sync`] keeps up to date.
    shown: Mutex<Option<BoardKey>>,
    profiles: Mutex<HashMap<String, Arc<Profile>>>,
    tabs: Mutex<HashMap<Key, Arc<Tab>>>,
    /// The open pages, by what the browser calls them.
    pages: Mutex<HashMap<String, Weak<Live>>>,
    /// Held while a window that a page opened becomes a tile, so that nobody else loads a page for
    /// the new tile.
    adopting: AsyncMutex<()>,
    pub(super) streams: Streams,
    ports: HostPorts,
}

impl BrowserHost {
    /// The host, and what it asks of the app.
    pub(super) fn new(identity: Arc<OnceLock<Arc<Identity>>>, data: Option<PathBuf>) -> (Self, Receiver<Ask>) {
        let (ask, asks) = channel::unbounded();
        let shared = Shared {
            identity,
            data,
            ask,
            links: Mutex::default(),
            shown: Mutex::default(),
            profiles: Mutex::default(),
            tabs: Mutex::default(),
            pages: Mutex::default(),
            adopting: AsyncMutex::default(),
            streams: Streams::default(),
            ports: HostPorts::default(),
        };
        (Self(Arc::new(shared)), asks)
    }

    /// What `board` holds now, which the app shows or has in a tab behind. A tile that is gone from
    /// it, or that another app draws now, takes its page along, and what an agent waits for in it.
    pub(super) fn sync(&self, board: &BoardKey, objects: &[BoardObject], shows: bool) {
        // Held to the end: a tab behind may have come to the front since its board was read.
        let mut shown = lock(&self.0.shown);
        if shows && shown.as_ref() != Some(board) {
            *shown = Some(board.clone());
        } else if !shows && shown.as_ref() == Some(board) {
            return;
        }
        let mut kept = Vec::new();
        for object in objects {
            if object.kind == Kind::Browser && self.draws(object.drawing_machine.as_deref()) && let Some(tile) = Tile::of(object) {
                let tab = self.0.put(board, &object.id, tile);
                tab.synced.store(true, Ordering::Relaxed);
                kept.push(tab);
            }
        }
        let mut gone = Vec::new();
        lock(&self.0.tabs).retain(|key, tab| {
            if key.0 != *board || kept.iter().any(|kept| Arc::ptr_eq(kept, tab)) {
                return true;
            }
            let synced = tab.synced.load(Ordering::Relaxed);
            gone.push((synced, tab.clone()));
            !synced
        });
        drop(shown);
        for (synced, tab) in gone {
            if synced {
                tab.close();
            } else {
                // An agent or a page made it, or an agent used it, since the board was read last.
                smol::spawn(self.0.clone().confirm(tab)).detach();
            }
        }
    }

    /// The app shows `board` no more: what it hears of it in a tab behind counts from now on.
    pub(super) fn leave(&self, board: &BoardKey) {
        lock(&self.0.shown).take_if(|shown| shown == board);
    }

    /// Whether this app draws the pages of the tiles that name `machine`.
    pub(super) fn draws(&self, machine: Option<&str>) -> bool {
        machine.is_some() && self.0.identity.get().map(|identity| identity.id()) == machine
    }

    /// Whether another app draws the pages of the tiles that name `machine`, once this one knows its own name.
    pub(super) fn leaves(&self, machine: &str) -> bool {
        self.0.identity.get().is_some_and(|identity| identity.id() != machine)
    }

    /// This app as the tiles name it, once that is known.
    pub(super) fn own(&self) -> Option<Own> {
        let identity = self.0.identity.get()?;
        let machine = Machine { id: identity.id().to_owned(), host: machine_name() };
        Some(Own { machine, draws: *INSTALLED && identity.lasting() })
    }

    /// What names this app on a tile that it is to draw, if it can.
    pub(super) fn machine(&self) -> Option<Value> {
        let Own { machine, .. } = self.own().filter(|own| own.draws)?;
        Some(json!({"id": machine.id, "host": machine.host}))
    }

    /// Where the page of `tile` is, and what `script` finds in it. Nothing of one that is not open.
    pub(super) async fn look(&self, board: &BoardKey, tile: &str, script: &str) -> Option<PageLook> {
        let live = self.live_page(board, tile)?;
        let soon = Instant::now() + Duration::from_secs(1);
        let left = live.eval(World::Ours, None, script, Run::Copy { awaits: false }, soon).await.ok();
        Some(PageLook {
            url: live.loaded_url(),
            left: left.and_then(|left| left.as_str().map(str::to_owned)),
            opened: Some(!live.opened().is_empty()),
        })
    }

    /// Shows the page of a tile until `input` closes.
    pub(super) async fn show(
        self, (board, id): Key, tile: Tile, shape: Shape, input: Receiver<Input>, sender: Sender<Input>, output: Sender<Output>,
    ) -> Result<(), Failure> {
        self.0.put(&board, &id, tile).show(shape, input, sender, output).await
    }

    /// Whether the browser shows its own page about an address that did not load.
    pub(super) fn failed(&self, board: &BoardKey, tile: &str) -> bool {
        self.tab(board, tile).and_then(|tab| tab.live()).is_some_and(|live| lock(&live.state).failed.is_some())
    }

    /// Whether the page of `tile` has been there since before `saved`.
    pub(super) fn loaded_before(&self, board: &BoardKey, tile: &str, saved: SystemTime) -> bool {
        self.tab(board, tile).and_then(|tab| tab.live()).is_some_and(|live| lock(&live.state).came.is_some_and(|came| came < saved))
    }

    /// The tile is shown at another size.
    pub(super) fn reshape(&self, board: &BoardKey, tile: &str, shape: Shape) {
        let Some(tab) = self.tab(board, tile) else { return };
        if let Some(local) = &mut lock(&tab.show).local {
            local.shape = shape;
        }
        if let Some(live) = tab.live() {
            tab.lay(&live);
        }
    }

    /// What the user has the page's own controls do.
    pub(super) fn go(&self, board: &BoardKey, tile: &str, go: Go) {
        let Some(tab) = self.tab(board, tile) else { return };
        tab.act_as(Actor::User);
        let mut bound = lock(&tab.bound);
        if let Some(live) = tab.live() {
            live.go(go);
        } else if let Go::To(url) = go {
            *bound = Some((url, Actor::User));
        }
    }

    fn tab(&self, board: &BoardKey, tile: &str) -> Option<Arc<Tab>> {
        lock(&self.0.tabs).get(&(board.clone(), tile.to_owned())).cloned()
    }

    pub(super) fn live_page(&self, board: &BoardKey, tile: &str) -> Option<Arc<Live>> {
        self.tab(board, tile)?.live()
    }

    pub(super) async fn clear_data(&self, name: Option<&str>) -> Result<(), Failure> {
        let profile = self.0.profile(name)?;
        let mut engine = profile.engine.lock().await;
        let pages: Vec<_> = lock(&self.0.pages).values().filter_map(Weak::upgrade)
            .filter(|live| Arc::ptr_eq(&live.profile, &profile)).collect();
        for live in pages {
            live.leave();
        }
        engine.stop().await;
        let result = engine.clear_profile().await.map_err(refusal);
        *engine = Engine::profile(profile.dir.clone());
        result
    }

    /// Ends every browser, and resolves once they have written their profiles.
    pub(super) fn stop(&self) -> impl Future<Output = ()> + use<> {
        let profiles: Vec<_> = lock(&self.0.profiles).values().cloned().collect();
        let ports = self.0.ports.stop();
        async move {
            for profile in profiles {
                profile.engine.lock().await.stop().await;
            }
            ports.await;
        }
    }
}

impl Service for BrowserHost {
    fn serves(&self) -> Vec<&'static str> {
        // A tile names its drawer for good, so an identity that ends with this process draws none.
        if !*INSTALLED || !self.0.identity.get().is_some_and(|identity| identity.lasting()) {
            return Vec::new();
        }
        let mut serves = vec!["browser.call", "object.reload"];
        serves.extend(Streams::SERVES);
        serves
    }

    fn call(&self, call: Call, reply: Reply) {
        let shared = self.0.clone();
        match &*call.method {
            "browser.call" => smol::spawn(async move { reply.finish(shared.browse(&call).await) }).detach(),
            "object.reload" => smol::spawn(async move { reply.finish(shared.reload(&call).await) }).detach(),
            _ => shared.streams.call(&self.0, call, reply),
        }
    }

    fn attached(&self, link: &Pusher) {
        self.0.ports.attached(link);
        let board = board_of(link);
        let tabs: Vec<_> = lock(&self.0.tabs).iter().filter(|(key, _)| key.0 == board).map(|(_, tab)| tab.clone()).collect();
        lock(&self.0.links).insert(board, link.clone());
        for tab in tabs {
            tab.report();
        }
    }
}

fn board_of(link: &Pusher) -> BoardKey {
    BoardKey::new(link.host().clone(), link.board().to_owned())
}

impl Shared {
    fn link(&self, board: &BoardKey) -> Option<Pusher> {
        lock(&self.links).get(board).filter(|link| !link.is_closed()).cloned()
    }

    async fn request(&self, board: &BoardKey, method: &str, params: Value) -> Result<Value, Failure> {
        let link = self.link(board).ok_or_else(|| Failure::unavailable("the board's host is away"))?;
        within(HOST, link.request(method, params)).await
            .ok_or_else(|| Failure::unavailable(format!("{method}: the host did not answer")))?
            .map_err(|error| Failure::unavailable(format!("{method}: {error}")))
    }

    fn put(self: &Arc<Self>, board: &BoardKey, id: &str, tile: Tile) -> Arc<Tab> {
        let key = (board.clone(), id.to_owned());
        let known = lock(&self.tabs).get(&key).cloned();
        if let Some(tab) = known {
            tab.update(tile);
            return tab;
        }
        let tab = Tab::new(self, key.clone(), tile);
        lock(&self.tabs).entry(key).or_insert(tab).clone()
    }

    /// The tile `id` of the board that asks for it.
    pub(super) async fn asked(self: &Arc<Self>, link: &Pusher, id: &str) -> Result<Arc<Tab>, Failure> {
        let key = (board_of(link), id.to_owned());
        // A tile that was made a moment ago may not have reached the app's own board yet.
        if lock(&self.shown).as_ref() == Some(&key.0)
            && let Some(tab) = lock(&self.tabs).get(&key)
        {
            return Ok(tab.clone());
        }
        let (got, its) = Self::read(link, id).await
            .and_then(Result::ok)
            .ok_or_else(|| Failure::unavailable(format!("browser tile {id} could not be read from its board")))?;
        // Another board's tile may name another profile, which would close the page of this one.
        if !its && let Some(tab) = lock(&self.tabs).get(&key) {
            return Ok(tab.clone());
        }
        let tile = Tile::read(got.get("object").unwrap_or(&got))
            .ok_or_else(|| Failure::new("not_found", format!("{id} is not a browser tile")))?;
        Ok(self.put(&key.0, id, tile))
    }

    /// The tile `id` as its host has it, and whether it is surely the one on the board of `link`: a host from before
    /// `object.get` took a board reads the first of that id on any.
    async fn read(link: &Pusher, id: &str) -> Option<Result<(Value, bool), TransportError>> {
        within(HOST, async {
            match link.request("object.get", json!({"id": id, "board": link.board()})).await {
                Err(TransportError::Server { code, .. }) if code == "invalid_params" => {
                    Ok((link.request("object.get", json!({"id": id})).await?, false))
                }
                got => Ok((got?, true)),
            }
        }).await
    }

    /// Closes a tile that no board of the app has had, unless its host still has it for this app.
    async fn confirm(self: Arc<Self>, tab: Arc<Tab>) {
        let Some(link) = self.link(&tab.key.0) else { return };
        let object = match Self::read(&link, &tab.key.1).await {
            Some(Ok((got, _))) => got,
            Some(Err(TransportError::Server { code, .. })) if code == "not_found" => Value::Null,
            _ => return,
        };
        let drawer = object.get("object").unwrap_or(&object)["props"]["drawingMachine"]["id"].as_str();
        if BrowserHost(self.clone()).draws(drawer) || tab.synced.load(Ordering::Relaxed) {
            return;
        }
        lock(&self.tabs).retain(|_, known| !Arc::ptr_eq(known, &tab));
        tab.close();
    }

    async fn browse(self: &Arc<Self>, call: &Call) -> Result<Value, Failure> {
        #[derive(Deserialize)]
        struct Asked {
            id: String,
            method: String,
            #[serde(default)]
            params: Value,
            caller: Option<String>,
        }
        let asked: Asked = call.parse()?;
        let command = Command::parse(&asked.method, &asked.params)?;
        self.asked(&call.link, &asked.id).await?.run(command, asked.caller).await
    }

    async fn reload(self: &Arc<Self>, call: &Call) -> Result<Value, Failure> {
        #[derive(Deserialize)]
        struct Asked {
            id: String,
            #[serde(rename = "timeoutMs")]
            timeout: Option<u64>,
            caller: Option<String>,
        }
        let asked: Asked = call.parse()?;
        let limit = Duration::from_millis(asked.timeout.unwrap_or(15_000).min(600_000));
        let tab = self.asked(&call.link, &asked.id).await?;
        let actor = asked.caller.map_or(Actor::System, Actor::Agent);
        let _running = tab.running();
        tab.act_as(actor.clone());
        // A page that was not loaded is loaded now, which is all that there is to do.
        let cold = tab.live().is_none();
        let live = tab.driven().await?;
        if !cold {
            live.go(Go::Reload);
        }
        let mut loaded = !limit.is_zero() && tab.until(&Until::Complete, Instant::now() + limit).await.is_ok();
        if tab.is_closed() {
            return Err(tab.gone());
        }
        tab.act_as(actor);
        let live = tab.live().unwrap_or(live);
        let mut result = json!({"id": asked.id, "url": live.url()});
        if let Some(reason) = live.failure().await {
            loaded = false;
            result["failed"] = reason.into();
        }
        result["loaded"] = loaded.into();
        Ok(result)
    }

    fn profile(&self, name: Option<&str>) -> Result<Arc<Profile>, Failure> {
        let data = self.data.as_ref().ok_or_else(|| Failure::unavailable("there is no place for a browser profile"))?;
        let dir = profile_dir(name);
        Ok(lock(&self.profiles).entry(dir).or_insert_with_key(|dir| Arc::new(Profile::new(data.join(dir)))).clone())
    }

    /// Whether `tile` has the sign-ins of `profile`.
    fn signs_in(&self, tile: &Tile, profile: &Arc<Profile>) -> bool {
        self.profile(tile.profile.as_deref()).is_ok_and(|named| Arc::ptr_eq(&named, profile))
    }

    fn page(&self, target: &str) -> Option<Arc<Live>> {
        lock(&self.pages).get(target).and_then(Weak::upgrade)
    }

    /// Makes the browser show or hide the pages that share `window`. Two in one window are tabs of
    /// it, and only the last is in front: the others think that they are hidden, and stop, unless
    /// they are told that they have the focus.
    fn dress(&self, window: i64) {
        let open = lock(&self.pages);
        let pages: Vec<_> = open.values().filter_map(Weak::upgrade)
            .filter(|live| lock(&live.state).window == Some(window) && !live.is_over())
            .collect();
        let shared = pages.len() > 1;
        let shown = shared || pages.iter().any(|live| lock(&live.state).visible);
        let mut turned = false;
        for live in &pages {
            let mut state = lock(&live.state);
            let focused = state.focused || shared && state.visible;
            if focused != state.told_focused {
                state.told_focused = focused;
                live.page.post("Emulation.setFocusEmulationEnabled", json!({"enabled": focused}));
            }
            turned |= std::mem::replace(&mut state.told_shown, shown) != shown;
        }
        if turned && let Some(live) = pages.first() {
            let turns = live.page.browser().send("Browser.setWindowBounds", json!({
                "windowId": window, "bounds": {"windowState": if shown { "normal" } else { "minimized" }},
            }));
            for live in &pages {
                lock(&live.state).returning = shown.then(|| turns.clone());
                if shown {
                    smol::spawn(live.clone().returned(turns.clone())).detach();
                }
            }
        }
        drop(open);
    }

    /// Makes a tile of the page that another one opened, beside that one's own. The page in it stays
    /// the one that was opened, which knows its opener: a sign-in window reports back to it.
    async fn adopt(self: Arc<Self>, profile: Arc<Profile>, popup: Popup) {
        let known = popup.opener.is_some();
        let (opener, aside) = match &popup.opener {
            Some(opener) => (self.page(opener), None),
            None => profile.aside().await.map_or((None, None), |(from, opens)| (from.upgrade(), Some(opens))),
        };
        // However soon the window closes again, it may have told the page something by then.
        if known && let Some(opener) = &opener {
            opener.mark();
        }
        // Any page of the profile has its browser.
        let any = opener.clone().or_else(|| {
            lock(&self.pages).values().filter_map(Weak::upgrade).find(|live| Arc::ptr_eq(&live.profile, &profile) && !live.is_over())
        });
        let Some(lease) = any.and_then(|live| live.page.browser().again()) else { return };
        // The new tab of a browser shortcut is nobody's.
        let Some(opener) = opener else { return Page::adopt(lease, popup, Vec::new()).close() };
        let page = Page::adopt(lease, popup, setup());
        let live = Live::start(&self, &profile, page, known.then(|| opener.page.frame.clone()), true);
        // The link that downloads a file opens a window too, which the browser closes again.
        let until = Instant::now() + POPUP;
        loop {
            let heard = live.changed.listen();
            if live.is_over() {
                return;
            }
            let there = { let state = lock(&live.state); state.commits > 0 && state.url != "about:blank" };
            if there || !before(until, heard.recv()).await {
                break;
            }
        }
        let opens = aside.or_else(|| lock(&opener.state).opens.take());
        // A link of another app leaves its window empty.
        let app = opens.as_ref().is_some_and(|opens| is_apps(&opens.url));
        let Some(from) = opener.tab().filter(|_| !app) else { return live.page.close() };
        let user = from.actor() == Actor::User;
        let _adopting = self.adopting.lock().await;
        let url = Some(live.url()).filter(|url| !matches!(&**url, "" | "about:blank"))
            .or_else(|| opens.as_ref().map(|opens| opens.url.clone()).filter(|url| !url.is_empty()))
            .unwrap_or_else(|| "about:blank".into());
        let made = self.create(&from, url, opens.and_then(|opens| opens.size)).await;
        let Ok((id, tile)) = made else {
            if let Err(failure) = made {
                from.notice(&SurfaceNotice { kind: "refused".into(), reason: Some(failure.message), ..Default::default() });
            }
            return live.page.close();
        };
        let board = from.key.0.clone();
        let tab = self.put(&board, &id, tile);
        tab.act_as(from.actor());
        if !tab.hold(&live, false) {
            return live.leave();
        }
        // What it said of itself before it had a tile.
        lock(&tab.report).title = lock(&live.state).title.clone().map(Some);
        if known {
            live.mark();
            opener.mark();
        }
        if live.is_over() {
            tab.ended(&live);
        } else {
            tab.settle();
            live.moved();
        }
        // Whoever opens a link aside stays where they are.
        if user && known {
            let _ = self.ask.try_send(Ask::Reveal { board, tile: id });
        }
    }

    /// A tile for `url` beside the one of `from`, of a page that asked to be so large.
    async fn create(&self, from: &Tab, url: String, asked: Option<[f64; 2]>) -> Result<(String, Tile), Failure> {
        let at = lock(&from.tile).clone();
        let (mut w, mut h) = (at.frame.w, at.frame.h);
        if let Some([width, height]) = asked {
            let [fw, fh] = at.size;
            // As much more than the page as the opener's tile is.
            (w, h) = (width.clamp(320., 1600.) + at.frame.w - fw, height.clamp(240., 1200.) + (at.frame.h - fh).max(0.));
        }
        let mut props = json!({"url": url});
        if let Some(profile) = &at.profile {
            props["profile"] = profile.clone().into();
        }
        if let Some(identity) = self.identity.get() {
            props["drawingMachine"] = json!({"id": identity.id(), "host": machine_name()});
        }
        let mut params = json!({
            "board": from.key.0.board(), "type": "browser", "props": props,
            "frame": {"x": at.frame.x + at.frame.w + 24., "y": at.frame.y, "w": w.round(), "h": h.round()},
        });
        if let Actor::Agent(terminal) = from.actor() {
            params["caller"] = terminal.into();
        }
        let made = self.request(&from.key.0, "object.create", params).await?;
        let object = made.get("object").unwrap_or(&made);
        let id = object["id"].as_str().ok_or_else(|| Failure::unavailable("the host made no tile"))?.to_owned();
        let tile = Tile::read(object).ok_or_else(|| Failure::unavailable("the host made no browser tile"))?;
        Ok((id, tile))
    }
}

/// `work`, unless `deadline` comes first.
async fn before<T>(deadline: Instant, work: impl Future<Output = T>) -> bool {
    future::or(async { work.await; true }, async {
        Timer::at(deadline).await;
        false
    }).await
}

/// Where the profiles of this user are: beside no browser's own.
pub(super) fn data_dir() -> Option<PathBuf> {
    let data = env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|dir| dir.is_absolute())
        .or_else(|| Some(env::home_dir()?.join(".local/share")))?;
    Some(data.join("easl-desktop/browser"))
}

/// The directory of a named profile. Agents name them, so a name that is no plain file name, or
/// that a file system could take for another one's, is not used as one.
fn profile_dir(name: Option<&str>) -> String {
    let name = name.map(str::trim).filter(|name| !name.is_empty()).unwrap_or("default");
    let plain = name.len() <= 64 && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_'));
    if plain {
        return name.to_owned();
    }
    let word: String = name.chars().filter(char::is_ascii_alphanumeric).take(24).collect();
    let digest = Sha256::digest(name.as_bytes());
    let hash: String = digest[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{word}~{hash}")
}

/// One lasting profile and its browser, which every tile that names it shares.
struct Profile {
    dir: PathBuf,
    engine: AsyncMutex<Engine>,
    permissions: Permits,
    clipboard: AsyncMutex<Weak<Clipboard>>,
    /// When the user last acted in one of its pages, and in which.
    acted: Mutex<Option<(Instant, Weak<Tab>)>>,
    /// The links that were opened aside, with the middle button or with Ctrl, and the page of each.
    /// The browser hands over the page behind one without a word of where it comes from.
    asides: (Sender<Aside>, Receiver<Aside>),
    downloads: Mutex<HashMap<String, Download>>,
}

struct Aside {
    at: Instant,
    from: Weak<Live>,
    opens: Opens,
}

/// What a page opens in a window of its own.
struct Opens {
    url: String,
    /// The size that it asks for.
    size: Option<[f64; 2]>,
}

struct Download {
    tab: Weak<Tab>,
    name: String,
}

impl Profile {
    fn new(dir: PathBuf) -> Self {
        Self {
            engine: AsyncMutex::new(Engine::profile(dir.clone())),
            dir,
            permissions: Permits::default(),
            clipboard: AsyncMutex::default(),
            acted: Mutex::default(),
            asides: channel::unbounded(),
            downloads: Mutex::default(),
        }
    }

    /// The page of the link that was opened aside just now.
    async fn aside(&self) -> Option<(Weak<Live>, Opens)> {
        within(POPUP, async {
            loop {
                let Aside { at, from, opens } = self.asides.1.recv().await.ok()?;
                // One whose page never came is not the next one's.
                if at.elapsed() < 2 * POPUP {
                    return Some((from, opens));
                }
            }
        }).await.flatten()
    }

    fn staging(&self) -> PathBuf {
        self.dir.join("easl-downloads")
    }

    async fn lease(self: &Arc<Self>, shared: &Arc<Shared>) -> Result<Lease, Fault> {
        let engine = self.engine.lock().await;
        let lease = engine.lease(1.).await?;
        // Its first page sets the browser up before other pages use it.
        if let Some(told) = lease.told() {
            for name in DENIED {
                lease.post("Browser.setPermission", json!({"permission": {"name": name}, "setting": "denied"}));
            }
            self.permissions.load(&self.dir, &lease).await;
            smol::spawn(self.clone().listen(shared.clone(), told)).detach();
            // What the last one left half done.
            let staging = self.staging();
            let staging = smol::unblock(move || { let _ = fs::remove_dir_all(&staging); staging }).await;
            lease.post("Browser.setDownloadBehavior", json!({"behavior": "allowAndName", "downloadPath": staging, "eventsEnabled": true}));
        }
        Ok(lease)
    }

    async fn listen(self: Arc<Self>, shared: Arc<Shared>, told: Receiver<Told>) {
        while let Ok(told) = told.recv().await {
            match told {
                Told::Popup(popup) => smol::spawn(shared.clone().adopt(self.clone(), popup)).detach(),
                Told::Event(event) => self.download(&shared, &event),
            }
        }
    }

    fn acted_in(&self) -> Option<Arc<Tab>> {
        let acted = lock(&self.acted);
        let (at, tab) = acted.as_ref()?;
        (at.elapsed() < ACTED).then(|| tab.upgrade()).flatten()
    }

    fn download(self: &Arc<Self>, shared: &Shared, event: &Event) {
        #[derive(Deserialize)]
        struct Said {
            guid: String,
            #[serde(rename = "frameId")]
            frame: Option<String>,
            #[serde(rename = "suggestedFilename")]
            name: Option<String>,
            state: Option<String>,
        }
        let Some(said) = event.params::<Said>() else { return };
        let notice = |name: String, state: &str, reason: Option<String>, folder: Option<PathBuf>| SurfaceNotice {
            kind: "download".into(), reason, name: Some(name), state: Some(state.into()), folder,
        };
        if event.method == "Browser.downloadWillBegin" {
            // A window that a page opened for the download has no tile, but what opened it does.
            let page = said.frame.and_then(|frame| shared.page(&frame));
            let tab = page.and_then(|live| live.tab().or_else(|| shared.page(live.opener.as_deref()?)?.tab()))
                .or_else(|| self.acted_in());
            let name = file_name(said.name.as_deref().unwrap_or_default());
            if let Some(tab) = &tab {
                // Its page stays where it was.
                if let Some(live) = tab.live() {
                    lock(&live.state).navigating = 0;
                    live.tell();
                }
                tab.notice(&notice(name.clone(), "running", None, None));
            }
            let tab = tab.as_ref().map(Arc::downgrade).unwrap_or_default();
            lock(&self.downloads).insert(said.guid, Download { tab, name });
            return;
        }
        let state = said.state.as_deref().unwrap_or_default();
        if state != "completed" && state != "canceled" {
            return;
        }
        let Some(Download { tab, name }) = lock(&self.downloads).remove(&said.guid) else { return };
        let staged = self.staging().join(&said.guid);
        let finished = state == "completed";
        smol::spawn(async move {
            let saved = if finished {
                let wanted = name.clone();
                smol::unblock(move || {
                    let dir = downloads_dir();
                    save(&staged, &dir, &wanted).map(|name| (name, dir))
                }).await.map_err(|error| Some(error.to_string()))
            } else {
                Err(None)
            };
            if let Some(tab) = tab.upgrade() {
                tab.notice(&match saved {
                    Ok((name, dir)) => notice(name, "finished", None, Some(dir)),
                    Err(reason) => notice(name, "failed", reason, None),
                });
            }
        }).detach();
    }

    /// The clipboard of this browser, which is not the system's. While somebody holds it, what the
    /// user copies in a page goes to theirs.
    async fn clipboard(self: &Arc<Self>, shared: &Arc<Shared>) -> Result<Arc<Clipboard>, Fault> {
        let mut slot = self.clipboard.lock().await;
        if let Some(clipboard) = slot.upgrade().filter(|clipboard| !clipboard.page.browser().is_over()) {
            return Ok(clipboard);
        }
        let clipboard = Clipboard::open(self, shared).await?;
        *slot = Arc::downgrade(&clipboard);
        Ok(clipboard)
    }
}

/// `suggested` as the name of one visible file.
fn file_name(suggested: &str) -> String {
    let name: String = suggested.chars()
        .map(|part| match part {
            '/' | ':' | '\\' => '-',
            part if part.is_control() => ' ',
            part => part,
        })
        .collect();
    let name = name.trim().trim_start_matches(['.', ' ']);
    if name.is_empty() { "download".into() } else { numbered(name, 1) }
}

/// `name`, or its `number`th one, "stem 2.ext", within the 255 bytes that a file name has.
fn numbered(name: &str, number: usize) -> String {
    let whole = name.to_ascii_lowercase();
    let dot = [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst"].iter().find(|ends| whole.ends_with(**ends))
        .map(|ends| name.len() - ends.len())
        .or_else(|| name.rfind('.'))
        .filter(|&at| at > 0 && name.len() - at < 32)
        .unwrap_or(name.len());
    let (stem, ends) = name.split_at(dot);
    let number = if number > 1 { format!(" {number}") } else { String::new() };
    let room = 255 - ends.len() - number.len();
    format!("{}{number}{ends}", &stem[..stem.floor_char_boundary(room)])
}

/// Moves a finished download to `dir`, under the first name that is free, which it returns.
fn save(staged: &Path, dir: &Path, name: &str) -> io::Result<String> {
    fs::create_dir_all(dir)?;
    let mut number = 1;
    loop {
        let name = numbered(name, number);
        let path = dir.join(&name);
        match fs::hard_link(staged, &path) {
            Ok(()) => {
                let _ = fs::remove_file(staged);
                return Ok(name);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                number += 1;
                continue;
            }
            Err(_) => {}
        }
        // A different filesystem, or one without hard links.
        match fs::File::create_new(&path) {
            Ok(mut file) => {
                let result = fs::File::open(staged).and_then(|mut staged| io::copy(&mut staged, &mut file));
                if let Err(error) = result {
                    let _ = fs::remove_file(&path);
                    return Err(error);
                }
                let _ = fs::remove_file(staged);
                return Ok(name);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => number += 1,
            Err(error) => return Err(error),
        }
    }
}

/// The user's downloads folder, as their desktop names it.
fn downloads_dir() -> PathBuf {
    let home = env::home_dir().unwrap_or_default();
    let config = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|dir| dir.is_absolute()).unwrap_or_else(|| home.join(".config"));
    fs::read_to_string(config.join("user-dirs.dirs")).ok()
        .and_then(|dirs| user_dir(&dirs, &home))
        .unwrap_or_else(|| home.join("Downloads"))
}

fn user_dir(dirs: &str, home: &Path) -> Option<PathBuf> {
    let value = dirs.lines().find_map(|line| line.trim().strip_prefix("XDG_DOWNLOAD_DIR="))?;
    let value = value.trim().trim_matches('"');
    let path = value.strip_prefix("$HOME").map_or_else(|| PathBuf::from(value), |rest| home.join(rest.trim_start_matches('/')));
    path.is_absolute().then_some(path)
}

/// A blank page that may read and write the clipboard of its browser, as no web page may unasked.
struct Clipboard {
    page: Page,
    /// A paste fills Chrome's private clipboard; that's not a new copy to the desktop.
    imported: AsyncMutex<Option<Instant>>,
}

impl Clipboard {
    const READ: &str = r#"(async () => {
      const [item] = await navigator.clipboard.read();
      const get = async (type) => {
        const blob = item?.types.includes(type) ? await item.getType(type) : null;
        return blob?.size <= 16 * 1024 * 1024 ? blob : null;
      };
      const text = await get('text/plain');
      const html = await get('text/html');
      const png = await get('image/png');
      let bytes = '';
      if (png) {
        const all = new Uint8Array(await png.arrayBuffer());
        for (let at = 0; at < all.length; at += 32768) bytes += String.fromCharCode(...all.subarray(at, at + 32768));
      }
      return { text: await text?.text(), html: await html?.text(), png: bytes ? btoa(bytes) : null };
    })()"#;

    async fn open(profile: &Arc<Profile>, shared: &Arc<Shared>) -> Result<Arc<Self>, Fault> {
        let lease = profile.lease(shared).await?;
        lease.post("Browser.grantPermissions", json!({"origin": CLIPBOARD, "permissions": ["clipboardReadWrite", "clipboardSanitizedWrite"]}));
        let page = Page::browse(lease, [640., 480.], vec![
            ("Page.enable", json!({})),
            ("Runtime.enable", json!({})),
            ("Fetch.enable", json!({"patterns": [{"urlPattern": format!("{CLIPBOARD}/*")}]})),
            ("Emulation.setFocusEmulationEnabled", json!({"enabled": true})),
        ]).await?;
        let url = format!("{CLIPBOARD}/");
        page.post("Page.navigate", json!({"url": url}));
        let loaded = async {
            let mut committed = false;
            while let Some(event) = page.event().await {
                if event.method == "Fetch.requestPaused"
                    && let Some(Value::String(id)) = event.params::<Value>().map(|mut said| said["requestId"].take())
                {
                    let body = STANDARD.encode("<!doctype html><title>easl</title>");
                    page.post("Fetch.fulfillRequest", json!({"requestId": id, "responseCode": 200, "body": body}));
                }
                if event.method == "Page.frameNavigated" {
                    committed = event.params::<Value>().is_some_and(|said| said["frame"]["url"] == url);
                }
                if committed && event.method == "Page.loadEventFired" {
                    return true;
                }
            }
            false
        };
        if within(Duration::from_secs(5), loaded).await != Some(true) {
            return Err(Fault::Gone);
        }
        page.post("Fetch.disable", json!({}));
        Ok(Arc::new(Self { page, imported: AsyncMutex::default() }))
    }

    /// Puts what a page wrote on the system's clipboard, never mirroring a paste back to it.
    async fn publish(&self, ask: &Sender<Ask>, acted: Instant) {
        let imported = self.imported.lock().await;
        if acted.elapsed() >= ACTED || imported.is_some_and(|at| at >= acted) {
            return;
        }
        let Ok(mut read) = self.page.evaluate(Self::READ).await else { return };
        let string = |item: Value| if let Value::String(text) = item { Some(text) } else { None };
        let clip = Clip {
            text: string(read["text"].take()),
            html: string(read["html"].take()),
            png: read["png"].as_str().and_then(|png| STANDARD.decode(png).ok()),
        };
        if clip.text.is_some() || clip.html.is_some() || clip.png.is_some() {
            let _ = ask.try_send(Ask::Clip(clip));
        }
    }

    async fn put(&self, clip: &Clip) -> bool {
        let script = if clip.png.is_some() || clip.html.is_some() {
            let data = clip.png.as_ref().map(|png| {
                let png_type = png.starts_with(b"\x89PNG\r\n\x1a\n");
                let mime = if png_type { "image/png" } else { "application/octet-stream" };
                format!("data:{mime};base64,{}", STANDARD.encode(png))
            });
            let values = serde_json::to_string(&(&clip.text, &clip.html, data)).unwrap();
            format!(r#"(async ([text, html, image]) => {{
                const item = {{}};
                if (text !== null) item['text/plain'] = new Blob([text], {{type:'text/plain'}});
                if (html !== null) item['text/html'] = new Blob([html], {{type:'text/html'}});
                if (image !== null) {{
                  let blob = await (await fetch(image)).blob();
                  if (blob.type !== 'image/png') {{
                    const bitmap = await createImageBitmap(blob);
                    if (bitmap.width * bitmap.height > 8_294_400) return false;
                    const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
                    canvas.getContext('2d').drawImage(bitmap, 0, 0);
                    blob = await canvas.convertToBlob();
                  }}
                  item['image/png'] = blob;
                }}
                await navigator.clipboard.write([new ClipboardItem(item)]);
                return true;
            }})({values})"#)
        } else if let Some(text) = &clip.text {
            format!("navigator.clipboard.writeText({}).then(() => true)", json!(text))
        } else {
            return false;
        };
        let mut imported = self.imported.lock().await;
        *imported = Some(Instant::now());
        self.page.evaluate(&script).await.is_ok_and(|done| done == true)
    }
}

/// One browser tile that this app draws, and its page while it has one.
pub(super) struct Tab {
    shared: Weak<Shared>,
    pub(super) key: Key,
    tile: Mutex<Tile>,
    /// The app's own board has had it.
    synced: AtomicBool,
    /// Held while a page is made for it.
    opening: AsyncMutex<()>,
    live: Mutex<Option<Arc<Live>>>,
    /// Where the page is to go once there is one, whatever the tile says of where it was. Held while
    /// that is decided, and while a page comes or goes for it.
    bound: Mutex<Option<(String, Actor)>>,
    show: Mutex<Show>,
    credit: Mutex<Option<(Actor, Instant)>>,
    report: Mutex<Report>,
}

/// Who uses the page.
#[derive(Default)]
struct Show {
    local: Option<Local>,
    streams: Vec<Arc<Stream>>,
    /// The agents' calls that run on it now.
    calls: usize,
    /// An agent uses it until then.
    driven: Option<Instant>,
    /// Since when nobody does.
    left: Option<Instant>,
    /// The same, but later if the page was busy when its time was up.
    idle: Option<Instant>,
    /// Whether something waits for the next of those times.
    kept: bool,
    /// The tile is gone.
    closed: bool,
}

/// The tile on this machine's own screen.
struct Local {
    ticket: u64,
    output: Sender<Output>,
    shape: Shape,
    page: Option<PageState>,
    wheel: Wheels,
    acted: Option<Instant>,
    /// Holds the browser's clipboard to the system's.
    clipboard: Option<Arc<Clipboard>>,
    /// Only this viewer's middle click can let the page paste its desktop selection.
    primary_paste: Option<u64>,
}

#[derive(Default)]
struct Report {
    url: Option<(String, Actor)>,
    title: Option<Option<String>>,
    told_title: Option<String>,
    busy: bool,
}

/// Where a dialog of the page goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Asked {
    Local(u64),
    Stream(String),
}

enum Asker {
    Local(u64, Sender<Output>),
    Stream(Arc<Stream>),
}

/// A call that runs on a page, which stays for as long.
struct Running(Arc<Tab>);

impl Drop for Running {
    fn drop(&mut self) {
        {
            let mut show = lock(&self.0.show);
            show.calls -= 1;
            show.driven = Some(Instant::now() + DRIVEN);
        }
        self.0.settle();
    }
}

impl Tab {
    fn new(shared: &Arc<Shared>, key: Key, tile: Tile) -> Arc<Self> {
        Arc::new(Self {
            shared: Arc::downgrade(shared),
            key,
            tile: Mutex::new(tile),
            synced: AtomicBool::new(false),
            opening: AsyncMutex::default(),
            live: Mutex::default(),
            bound: Mutex::default(),
            show: Mutex::default(),
            credit: Mutex::default(),
            report: Mutex::default(),
        })
    }

    pub(super) fn live(&self) -> Option<Arc<Live>> {
        lock(&self.live).as_ref().filter(|live| !live.is_over()).cloned()
    }

    /// The tile has changed on its board.
    fn update(self: &Arc<Self>, tile: Tile) {
        let mut bound = lock(&self.bound);
        let mut known = lock(&self.tile);
        if *known == tile {
            return;
        }
        let intent = tile.intent.clone().filter(|intent| known.intent.as_ref().is_none_or(|old| old.0 < intent.0));
        let resized = known.size != tile.size;
        *known = tile;
        drop(known);
        if let Some((_, url, actor)) = intent {
            *bound = Some((url, actor));
        }
        let Some(live) = self.live() else { return };
        if !self.fits(&live) {
            // Nothing that is done from now on may be done with the old sign-ins.
            *lock(&self.live) = None;
            live.leave();
            self.cut();
            return;
        }
        if let Some((url, actor)) = bound.take()
            && url != live.url()
        {
            self.act_as(actor);
            live.go(Go::To(url));
        }
        if resized {
            self.lay(&live);
        }
    }

    /// Whether its board is on this machine.
    fn here(&self) -> bool {
        CodeHost::of(self.key.0.link()).is_some_and(|host| host.here())
    }

    /// Whether `live` is in the profile that the tile names.
    fn fits(&self, live: &Live) -> bool {
        self.shared.upgrade().is_some_and(|shared| shared.signs_in(&lock(&self.tile), &live.profile))
    }

    /// Makes `live` the tile's page and sends it where it is to go: one that comes `empty` else goes
    /// to where the tile was. False if the tile is gone by now or names another profile.
    fn hold(self: &Arc<Self>, live: &Arc<Live>, empty: bool) -> bool {
        let mut bound = lock(&self.bound);
        if !self.fits(live) {
            return false;
        }
        *lock(&live.tab) = Arc::downgrade(self);
        if lock(&self.live).replace(live.clone()).is_some() {
            self.cut();
        }
        if self.is_closed() {
            *lock(&self.live) = None;
            return false;
        }
        self.lay(live);
        if HostPorts::follows(self.key.0.link()) {
            live.page.post("Fetch.enable", asks(&LOCAL));
            live.page.post("Log.enable", json!({}));
        }
        if let Some((url, actor)) = bound.take() {
            self.act_as(actor);
            live.go(Go::To(url));
        } else if empty {
            let url = lock(&self.tile).url.clone();
            live.go(Go::To(if url.is_empty() { "about:blank".into() } else { url }));
        }
        true
    }

    /// Ends what other viewers see: that is the page which went, not the tile.
    fn cut(&self) {
        let streams = std::mem::take(&mut lock(&self.show).streams);
        for stream in streams {
            stream.end(Some("the page ended"));
        }
    }

    fn running(self: &Arc<Self>) -> Running {
        let mut show = lock(&self.show);
        show.calls += 1;
        show.idle = None;
        Running(self.clone())
    }

    fn close(&self) {
        let (local, streams) = {
            let mut show = lock(&self.show);
            show.closed = true;
            (show.local.take(), std::mem::take(&mut show.streams))
        };
        if let Some(local) = local {
            local.output.close();
        }
        for stream in streams {
            stream.end(Some("tile closed"));
        }
        if let Some(live) = lock(&self.live).take() {
            live.leave();
        }
    }

    pub(super) fn is_closed(&self) -> bool {
        lock(&self.show).closed
    }

    /// What the page does next is this one's doing.
    pub(super) fn act_as(&self, actor: Actor) {
        *lock(&self.credit) = Some((actor, Instant::now()));
    }

    fn actor(&self) -> Actor {
        lock(&self.credit).as_ref().filter(|(_, at)| at.elapsed() < CREDIT).map_or(Actor::System, |(actor, _)| actor.clone())
    }

    fn gone(&self) -> Failure {
        Failure::new("not_found", format!("surface {} was closed", self.key.1))
    }

    /// The tile's page, loaded now if it is not.
    async fn ensure(self: &Arc<Self>) -> Result<Arc<Live>, Failure> {
        let shared = self.shared.upgrade().ok_or_else(|| self.gone())?;
        drop(shared.adopting.lock().await);
        let _opening = self.opening.lock().await;
        if self.is_closed() {
            return Err(self.gone());
        }
        if let Some(live) = self.live() {
            return Ok(live);
        }
        loop {
            let (name, size) = { let tile = lock(&self.tile); (tile.profile.clone(), tile.size) };
            let profile = shared.profile(name.as_deref())?;
            let page = async { Page::browse(profile.lease(&shared).await?, size, setup()).await }.await.map_err(refusal)?;
            let live = Live::start(&shared, &profile, page, None, false);
            if self.hold(&live, true) {
                return Ok(live);
            }
            live.leave();
            if self.is_closed() {
                return Err(self.gone());
            }
        }
    }

    /// The page for an agent or another viewer: visible to its scripts for a while from now on.
    pub(super) async fn driven(self: &Arc<Self>) -> Result<Arc<Live>, Failure> {
        let mark = || {
            let mut show = lock(&self.show);
            (show.driven, show.idle) = (Some(Instant::now() + DRIVEN), None);
        };
        mark();
        let live = self.ensure().await?;
        // It may have taken a while to start the browser.
        mark();
        self.settle();
        Ok(live)
    }

    /// Runs an agent's command.
    async fn run(self: &Arc<Self>, command: Command, caller: Option<String>) -> Result<Value, Failure> {
        let deadline = Instant::now() + command.limit();
        let _running = self.running();
        let profile = lock(&self.tile).profile.clone();
        // What an agent does is for the document that is there now, unless one is on its way.
        let (hidden, seen) = self.live().map_or((false, None), |live| {
            let state = lock(&live.state);
            (!state.visible, state.is(&Until::Interactive).then_some(state.document))
        });
        let actor = caller.map_or(Actor::System, Actor::Agent);
        if command.acts() {
            self.act_as(actor.clone());
        }
        let mut live = self.driven().await?;
        let mut document = None;
        if command.reads() {
            // A page that is not loaded yet has nothing to act on.
            self.until(&Until::Interactive, deadline).await?;
            live = self.live().unwrap_or(live);
            document = Some(live.document());
            if command.acts() && seen.is_some() && seen != document {
                return Err(Trouble::Changed.into());
            }
            if hidden {
                const FRAME: &str = "new Promise((done) => requestAnimationFrame(() => done(1)))";
                within(FIRST_FRAME, live.eval(World::Ours, None, FRAME, Run::Copy { awaits: true }, deadline)).await;
            }
        }
        // Only a wait goes on in the page of another profile.
        if !matches!(command, Command::Wait(..)) && lock(&self.tile).profile != profile {
            return Err(Trouble::Changed.into());
        }
        let acts = command.acts();
        let done = self.carry_out(command, &live, document.filter(|_| acts), deadline).await;
        if acts {
            self.act_as(actor);
        }
        if self.is_closed() { done.map_err(|_| self.gone()) } else { done }
    }

    /// `document` is the one that a command acts in.
    async fn carry_out(
        self: &Arc<Self>, command: Command, live: &Arc<Live>, document: Option<u64>, deadline: Instant,
    ) -> Result<Value, Failure> {
        let at = |live: &Live| json!({"url": live.url()});
        Ok(match command {
            Command::Navigate(url) => {
                live.go(Go::To(url.clone()));
                json!({"url": url})
            }
            Command::Back | Command::Forward => {
                let by = if matches!(command, Command::Back) { -1 } else { 1 };
                match live.step(by).await {
                    Some(url) => json!({"url": url}),
                    None => at(live),
                }
            }
            Command::Reload => {
                live.go(Go::Reload);
                at(live)
            }
            Command::Url => {
                let soon = Instant::now() + Duration::from_secs(1);
                let title = live.eval(World::Ours, None, "document.title", Run::Copy { awaits: false }, soon).await.ok()
                    .and_then(|title| title.as_str().map(str::to_owned))
                    .or_else(|| lock(&live.state).title.clone());
                // Who asks may write it to the board, as the Mac app does.
                let there = live.loaded_url();
                let loaded = there.is_some();
                let url = there.unwrap_or_else(|| lock(&self.tile).url.clone());
                json!({"url": url, "title": title.unwrap_or_default(), "loaded": loaded, "popups": !live.opened().is_empty()})
            }
            Command::Eval(script) => json!({"value": live.script(&script, document, deadline).await?}),
            Command::Act(call) | Command::Look(call) => live.agent(&call, document, deadline).await?,
            Command::Screenshot => live.screenshot(deadline).await?,
            Command::Wait(until, _) => {
                self.until(&until, deadline).await?;
                at(&self.live().unwrap_or_else(|| live.clone()))
            }
        })
    }

    /// Waits for `until`, through whatever documents and pages the tile has meanwhile.
    pub(super) async fn until(self: &Arc<Self>, until: &Until, deadline: Instant) -> Result<(), Failure> {
        loop {
            let live = self.ensure().await?;
            let heard = live.changed.listen();
            let there = match until {
                Until::Url(part) => live.url().contains(part.as_str()),
                Until::Interactive | Until::Complete => lock(&live.state).is(until),
                Until::Selector(selector) => {
                    let left = deadline.saturating_duration_since(Instant::now()).as_millis();
                    match live.agent(&format!("waitFor({}, {left})", json!(selector)), None, deadline).await {
                        Ok(found) => found == true,
                        Err(failure) if failure.code == "invalid_params" => return Err(failure),
                        Err(_) => false,
                    }
                }
            };
            if there {
                return Ok(());
            }
            if Instant::now() >= deadline || !before(deadline, heard.recv()).await {
                return Err(until.missed());
            }
        }
    }

    /// Shows the page on this machine's screen until `input` closes.
    async fn show(
        self: &Arc<Self>, shape: Shape, input: Receiver<Input>, sender: Sender<Input>, output: Sender<Output>,
    ) -> Result<(), Failure> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let ticket = NEXT.fetch_add(1, Ordering::Relaxed);
        lock(&self.show).local = Some(Local {
            ticket,
            output: output.clone(),
            shape,
            page: None,
            wheel: Wheels::default(),
            acted: None,
            clipboard: None,
            primary_paste: None,
        });
        let mut ends: Vec<Instant> = Vec::new();
        let mut again = false;
        let result = loop {
            let live = match future::or(async { Some(self.ensure().await) }, async { sender.closed().await; None }).await {
                None => break Ok(()),
                Some(Err(failure)) => break Err(failure),
                Some(Ok(live)) => live,
            };
            self.settle();
            let mut held = Held::default();
            if std::mem::replace(&mut again, true) {
                self.skip(&live, &input, &output, &mut held);
            }
            push(&output, Output::ScrollGestures(true));
            if let Some(local) = &mut lock(&self.show).local {
                local.page = None;
            }
            live.tell();
            if lock(&live.state).failed.is_some() {
                self.retry(&live);
            }
            let left = future::or(
                future::or(async { self.drive(&live, &input, &output, &mut held).await; true }, async { live.paint(&output).await; true }),
                async { live.over().await; false },
            ).await;
            for event in held.release() {
                live.act(&event);
            }
            if left {
                break Ok(());
            }
            // Its process or its browser ended, unless its profile did. It loads again, but one that
            // ends each time does not.
            if live.left.get().is_none() {
                let now = Instant::now();
                ends.retain(|at| now - *at < CRASH_WINDOW);
                ends.push(now);
                if ends.len() >= CRASHES {
                    break Err(Failure::unavailable("The page crashed"));
                }
            }
            if self.is_closed() {
                break Ok(());
            }
        };
        let mut show = lock(&self.show);
        let mine = show.local.as_ref().is_some_and(|local| local.ticket == ticket);
        if mine {
            show.local = None;
        }
        drop(show);
        if mine && let Some(live) = self.live() {
            live.dismiss(&Asked::Local(ticket));
            live.act(&json!({"kind": "focus", "on": false}));
        }
        self.settle();
        result
    }

    /// Hands the page what the user does.
    async fn drive(self: &Arc<Self>, live: &Arc<Live>, input: &Receiver<Input>, output: &Sender<Output>, held: &mut Held) {
        let clipboard = {
            let (tab, live) = (self.clone(), live.clone());
            smol::spawn(async move {
                let shared = tab.shared.upgrade()?;
                let clipboard = live.profile.clipboard(&shared).await.ok()?;
                if let Some(local) = &mut lock(&tab.show).local {
                    local.clipboard = Some(clipboard.clone());
                }
                Some(clipboard)
            })
        };
        let mut clipboard = Some(clipboard);
        let mut ready: Option<Arc<Clipboard>> = None;
        while let Ok(next) = input.recv().await {
            match next {
                Input::Event(event) => self.user(live, &event, held),
                Input::ScrollEnd(events) => events.iter().for_each(|event| self.user(live, event, held)),
                Input::Copy(_) => {
                    self.acted();
                    self.chord(live, "c", held);
                }
                Input::Cut => {
                    self.acted();
                    self.chord(live, "x", held);
                }
                Input::Paste(_) | Input::PastePrimary { .. } => {
                    let (document, read) = match next {
                        Input::Paste(read) => (live.document(), read),
                        Input::PastePrimary { document, read } if live.document() == document => (document, read),
                        _ => continue,
                    };
                    self.acted();
                    let clip = within(Duration::from_secs(5), read).await.flatten();
                    if let Some(opening) = clipboard.take() {
                        ready = within(Duration::from_secs(5), opening).await.flatten();
                    }
                    let put = if let (Some(clip), Some(clipboard)) = (&clip, &ready) { clipboard.put(clip).await } else { false };
                    if live.document() != document {
                        self.skip(live, input, output, held);
                    } else if put {
                        self.chord(live, "v", held);
                    } else if let Some(text) = clip.and_then(|clip| clip.text) {
                        live.act(&json!({"kind": "text", "text": text}));
                    }
                }
                Input::Answer(answer) => self.answer(live, answer, output),
                Input::Ask { expression, reply } => {
                    let live = live.clone();
                    smol::spawn(async move {
                        if let Some(said) = live.glance(&expression).await {
                            let _ = reply.try_send(said);
                        }
                    }).detach();
                }
            }
        }
    }

    /// Drops what the user did for the page that they saw, which `live` or its document replaced.
    fn skip(self: &Arc<Self>, live: &Arc<Live>, input: &Receiver<Input>, output: &Sender<Output>, held: &mut Held) {
        while let Ok(late) = input.try_recv() {
            match late {
                Input::Event(event) if outlives(&event) => self.user(live, &event, held),
                Input::Answer(answer) => self.answer(live, answer, output),
                _ => {}
            }
        }
    }

    fn answer(self: &Arc<Self>, live: &Arc<Live>, answer: Answered, output: &Sender<Output>) {
        self.acted();
        let Answered { dialog, value } = answer;
        let asked = lock(&self.show).local.as_ref().map(|local| Asked::Local(local.ticket));
        let Some(asked) = asked else { return };
        let (live, output) = (live.clone(), output.clone());
        // A dialog can be the answer to another, and the page may wait on either.
        smol::spawn(async move {
            let outcome = match live.answer(&asked, &dialog, Given::Answer(value)).await {
                Ok(()) => AnswerOutcome::Accepted,
                Err(failure) if failure.code == "invalid_params" => AnswerOutcome::InvalidParams,
                Err(_) => AnswerOutcome::Failed,
            };
            push(&output, Output::DialogAnswered { id: dialog, outcome });
        }).detach();
    }

    fn chord(self: &Arc<Self>, live: &Arc<Live>, letter: &str, held: &mut Held) {
        let mods: u64 = if cfg!(target_os = "macos") { 1 << 20 } else { 1 << 18 };
        for action in ["down", "up"] {
            let event = json!({"kind": "key", "action": action, "code": 0, "chars": letter, "plain": letter, "mods": mods});
            held.note(&event);
            live.act(&event);
        }
    }

    fn user(self: &Arc<Self>, live: &Arc<Live>, event: &Value, held: &mut Held) {
        if acts(event) {
            self.acted();
        }
        if event["kind"] == "scroll" && let Some(local) = &mut lock(&self.show).local {
            local.wheel.sent(event);
        }
        if event["kind"] == "mouse" && event["action"] == "up" && event["button"] == "middle" {
            let document = live.document();
            if let Some(local) = &mut lock(&self.show).local {
                local.primary_paste = Some(document);
            }
        }
        held.note(event);
        live.act(event);
    }

    fn acted(self: &Arc<Self>) {
        self.act_as(Actor::User);
        let now = Instant::now();
        if let Some(local) = &mut lock(&self.show).local {
            local.acted = Some(now);
        }
        if let Some(live) = self.live() {
            *lock(&live.profile.acted) = Some((now, Arc::downgrade(self)));
        }
    }

    pub(super) fn attach(self: &Arc<Self>, stream: Arc<Stream>) -> bool {
        let mut show = lock(&self.show);
        if show.closed {
            return false;
        }
        show.streams.push(stream);
        drop(show);
        self.settle();
        true
    }

    pub(super) fn detach(self: &Arc<Self>, id: &str) {
        lock(&self.show).streams.retain(|stream| stream.id != id);
        if let Some(live) = self.live() {
            live.dismiss(&Asked::Stream(id.to_owned()));
        }
        self.settle();
    }

    /// Has the browser show, hide, draw or end the page, as whoever uses it needs.
    pub(super) fn settle(self: &Arc<Self>) {
        let now = Instant::now();
        let (visible, keep) = {
            let mut show = lock(&self.show);
            let visible = show.seen() || show.calls > 0 || show.driven.is_some_and(|until| until > now);
            if visible {
                show.idle = None;
            } else if show.idle.is_none() {
                (show.left, show.idle) = (Some(now), Some(now));
            }
            let keep = !show.kept && show.due().is_some();
            show.kept |= keep;
            (visible, keep)
        };
        if let Some(live) = self.live() {
            live.see(visible);
            self.lay(&live);
        }
        if keep {
            smol::spawn(self.clone().keep()).detach();
        }
    }

    /// Hides the page once its agent is done with it, and lets go of it once nobody came back.
    async fn keep(self: Arc<Self>) {
        loop {
            let due = {
                let mut show = lock(&self.show);
                let due = show.due().filter(|_| self.live().is_some());
                show.kept = due.is_some();
                due
            };
            let Some(due) = due else { return };
            if Instant::now() < due {
                Timer::at(due).await;
                continue;
            }
            let idle = lock(&self.show).idle.filter(|since| since.elapsed() >= RELEASE);
            if idle.is_none() {
                self.settle();
                continue;
            }
            let Some(live) = self.live() else { continue };
            // Sound goes on without its tile while its board is open, and a window that this page
            // opened may still report back to it.
            let open = self.shared.upgrade().is_some_and(|shared| {
                shared.link(&self.key.0).is_some() || lock(&shared.shown).as_ref() == Some(&self.key.0)
            });
            let left = lock(&self.show).left;
            let undone = open && left.is_some_and(|left| left.elapsed() < UNDONE) && live.is_undone();
            let used = if undone || open && live.plays().await {
                Some(Instant::now())
            } else {
                live.others_used().await.filter(|at| at.elapsed() < RELEASE)
            };
            let mut show = lock(&self.show);
            if show.idle != idle {
                // Someone came by while the pages answered.
            } else if used.is_some() {
                show.idle = used;
            } else {
                drop(show);
                live.leave();
                self.ended(&live);
            }
        }
    }

    /// Sizes the page for whoever sees it, and has it draw for them.
    fn lay(self: &Arc<Self>, live: &Arc<Live>) {
        let size = lock(&self.tile).size;
        let show = lock(&self.show);
        let pixels = size[0] * size[1];
        // Out of view it stays as sharp as it was, and need not be made anew for the next look at it.
        let last = Some(live.size().1).filter(|density| *density > 0.).unwrap_or(1.);
        let (mut size, mut density, light) = (size, last.min((PIXELS / pixels).sqrt()), crate::palette::light());
        if let Some(local) = &show.local {
            size = local.shape.size;
            density = local.shape.density.min((PIXELS / pixels).sqrt());
        }
        let mut format = show.local.as_ref().map(|_| Format::Still);
        if !show.streams.is_empty() {
            let wanted = show.streams.iter().map(|stream| stream.scale).fold(0., f64::max);
            density = if show.local.is_some() { density.min(2.) } else { wanted }.min((STREAMED_PIXELS / pixels).sqrt());
            format = Some(if show.streams.iter().any(|stream| stream.png) { Format::Still } else { Format::Streamed });
        }
        drop(show);
        live.light(light);
        // Chrome refuses a scale of more than 10.
        live.lay(size, density.clamp(0.1, 10.));
        live.cast(format);
    }

    /// Who hears of the page's dialogs: whoever used it last.
    fn asker(&self) -> Option<Asker> {
        let show = lock(&self.show);
        let stream = show.streams.iter().max_by_key(|stream| stream.acted());
        match (&show.local, stream) {
            (Some(local), stream) if stream.is_none_or(|stream| stream.acted() <= local.acted) => {
                Some(Asker::Local(local.ticket, local.output.clone()))
            }
            (_, Some(stream)) => Some(Asker::Stream(stream.clone())),
            _ => None,
        }
    }

    fn notice(&self, notice: &SurfaceNotice) {
        let show = lock(&self.show);
        if let Some(local) = &show.local {
            push(&local.output, Output::Notice(notice.clone()));
        }
        for stream in &show.streams {
            stream.notice(notice);
        }
    }

    /// Loads a local address again once its server answers.
    fn retry(self: &Arc<Self>, live: &Arc<Live>) {
        let (url, commits) = { let state = lock(&live.state); (state.url.clone(), state.commits) };
        if !is_served_here(&url) || std::mem::replace(&mut lock(&live.state).retrying, true) {
            return;
        }
        let (tab, live) = (self.clone(), live.clone());
        smol::spawn(async move {
            for delay in RETRIES.iter().chain(std::iter::repeat(&RETRIES[RETRIES.len() - 1])) {
                Timer::after(Duration::from_secs(*delay)).await;
                let same = !live.is_over() && lock(&live.state).commits == commits;
                if !same || !lock(&tab.show).seen() {
                    break;
                }
                let place = server_of(&url);
                let port = if url.starts_with("https:") { 443 } else { 80 };
                let place = if place.ends_with(']') || !place.contains(':') { format!("{place}:{port}") } else { place.to_owned() };
                let answers = async {
                    let led = match local_port(&url) {
                        Some(port) => live.need(port).await.ok()?,
                        None => false,
                    };
                    let mut open = within(Duration::from_secs(2), TcpStream::connect(&place)).await?.ok()?;
                    // The way to a board's host takes every connection, and ends one that its server does not take.
                    let ended = led && matches!(within(Duration::from_millis(500), open.read(&mut [0])).await, Some(Ok(0) | Err(_)));
                    (!ended).then_some(())
                };
                if answers.await.is_some() {
                    lock(&live.state).retrying = false;
                    live.go(Go::Reload);
                    return;
                }
            }
            lock(&live.state).retrying = false;
        }).detach();
    }

    /// Its page went.
    fn ended(self: &Arc<Self>, live: &Arc<Live>) {
        {
            let mut held = lock(&self.live);
            if !held.as_ref().is_some_and(|held| Arc::ptr_eq(held, live)) {
                return;
            }
            *held = None;
        }
        self.cut();
        let (url, commits) = { let state = lock(&live.state); (state.url.clone(), state.commits) };
        if commits > 0 {
            lock(&self.tile).url = url;
        }
        if live.closed_itself() && let (Some(opener), Some(shared)) = (live.opener.clone(), self.shared.upgrade()) {
            let opener = shared.page(&opener).and_then(|live| live.tab()).map(|tab| tab.key.1.clone());
            let (board, tile) = self.key.clone();
            if let Some(opener) = opener {
                let _ = shared.ask.try_send(Ask::Return { board: board.clone(), closed: tile.clone(), opener });
            }
            smol::spawn(async move { shared.request(&board, "object.delete", json!({"id": tile})).await.ok() }).detach();
        }
    }

    /// Tells the board where the page is now and what it is called, if it does not know.
    fn report(self: &Arc<Self>) {
        let mut report = lock(&self.report);
        if report.busy || report.url.is_none() && report.title.is_none() {
            return;
        }
        let Some(link) = self.shared.upgrade().and_then(|shared| shared.link(&self.key.0)) else { return };
        report.busy = true;
        drop(report);
        let tab = self.clone();
        smol::spawn(async move {
            loop {
                let (url, title) = {
                    let mut report = lock(&tab.report);
                    let now = (report.url.take(), report.title.take());
                    if now.0.is_none() && now.1.is_none() {
                        report.busy = false;
                        return;
                    }
                    now
                };
                let mut params = json!({"id": tab.key.1});
                if let Some((url, actor)) = &url {
                    params["url"] = url.clone().into();
                    match actor {
                        Actor::User => params["actor"] = "user".into(),
                        Actor::System => params["actor"] = "system".into(),
                        Actor::Agent(terminal) => params["caller"] = terminal.clone().into(),
                    }
                }
                if let Some(title) = &title {
                    params["pageTitle"] = title.clone().into();
                }
                let sent = within(HOST, link.request("browser.report", params)).await;
                if matches!(sent, Some(Ok(_))) {
                    if let Some((url, _)) = url {
                        lock(&tab.tile).url = url;
                    }
                    if let Some(title) = title {
                        lock(&tab.report).told_title = title;
                        // Some pages count in theirs, and each report is the whole board's to hear.
                        Timer::after(TITLES).await;
                    }
                } else if link.is_closed() {
                    let mut report = lock(&tab.report);
                    // The next connection takes them, unless they are old by then.
                    report.url = report.url.take().or(url);
                    report.title = report.title.take().or(title);
                    report.busy = false;
                    return;
                }
            }
        }).detach();
    }
}

impl Show {
    fn seen(&self) -> bool {
        self.local.is_some() || !self.streams.is_empty()
    }

    /// When what the page needs changes by itself.
    fn due(&self) -> Option<Instant> {
        if self.seen() || self.calls > 0 || self.closed {
            return None;
        }
        self.idle.map(|since| since + RELEASE).or(self.driven)
    }
}

/// Whether the user means something with it, rather than the pointer passing by.
pub(super) fn acts(event: &Value) -> bool {
    match event["kind"].as_str() {
        Some("mouse") => event["action"] == "down" || event["action"] == "up",
        Some("key") => event["action"] == "down",
        Some("text" | "compose" | "unmark" | "command" | "navigate") => true,
        _ => false,
    }
}

/// Whether an event is still for the page once another one took the place of the page that whoever
/// sent it saw. What is not, such as a password, must not reach it.
pub(super) fn outlives(event: &Value) -> bool {
    event["action"] == "up" || event["kind"] == "focus" || event["kind"] == "navigate"
}

/// Whether a chord is one that a browser keeps to itself, even from the page: for a new tab or window,
/// another one, or none. There is no window here to do that to.
fn closes(event: &Value) -> bool {
    let mods = event["mods"].as_u64().unwrap_or(0);
    let on = |bit: u32| mods >> bit & 1 == 1;
    let (control, alt) = (on(18), on(19));
    // As `browser_tiles` names them: F4, Tab, Page Up and Page Down.
    match event["plain"].as_str().unwrap_or_default() {
        "\u{f707}" => control || alt,
        "\t" | "\u{f72c}" | "\u{f72d}" => control && !alt,
        "t" | "n" | "w" => control && !alt,
        _ => false,
    }
}

/// The keys and the button that are down in the page, which must not stay so when whoever pressed
/// them leaves.
#[derive(Default)]
pub(super) struct Held {
    mouse: Option<Value>,
    keys: HashMap<u64, Value>,
}

impl Held {
    pub(super) fn note(&mut self, event: &Value) {
        match (event["kind"].as_str(), event["action"].as_str()) {
            (Some("mouse"), Some("down" | "drag")) => self.mouse = Some(event.clone()),
            (Some("mouse"), Some("up")) => self.mouse = None,
            (Some("key"), Some("down")) => {
                self.keys.insert(event["code"].as_u64().unwrap_or(0), event.clone());
            }
            (Some("key"), Some("up")) => {
                self.keys.remove(&event["code"].as_u64().unwrap_or(0));
            }
            _ => {}
        }
    }

    pub(super) fn release(&mut self) -> impl Iterator<Item = Value> + use<> {
        self.mouse.take().into_iter().chain(std::mem::take(&mut self.keys).into_values()).map(|mut event| {
            event["action"] = "up".into();
            event
        })
    }
}

fn refusal(fault: Fault) -> Failure {
    match fault {
        Fault::NoBrowser => Failure::unavailable("Chrome or Chromium is not installed on this machine"),
        Fault::Gone => Failure::unavailable("the browser ended"),
        Fault::Slow => Failure::unavailable("the browser does not answer"),
        Fault::Refused(reason) => Failure::unavailable(reason),
    }
}

fn scheme_of(url: &str) -> String {
    url.split(':').next().unwrap_or_default().to_ascii_lowercase()
}

/// A number that no other document of any page has.
fn next_document() -> u64 {
    static DOCUMENTS: AtomicU64 = AtomicU64::new(1);
    DOCUMENTS.fetch_add(1, Ordering::Relaxed)
}

/// Whether `url` is for another app, rather than a page of the browser's.
fn is_apps(url: &str) -> bool {
    const PAGES: [&str; 13] = [
        "", "http", "https", "about", "data", "blob", "file", "javascript", "ftp", "ws", "wss", "filesystem", "view-source",
    ];
    // Elsewhere than on Linux the browser hands these over itself, without a question.
    const HANDED: [&str; 3] = ["mailto", "news", "snews"];
    let scheme = scheme_of(url);
    !PAGES.contains(&&*scheme) && !scheme.starts_with("chrome") && (cfg!(target_os = "linux") || !HANDED.contains(&&*scheme))
}

/// Has the browser ask before it loads a document, or anything from `servers`. It then also asks for the name
/// and the password that a site wants.
fn asks(servers: &[&str]) -> Value {
    let documents = json!({"urlPattern": "*", "resourceType": "Document"});
    let servers = servers.iter().map(|server| json!({"urlPattern": format!("*://{server}:*")}));
    json!({"patterns": std::iter::once(documents).chain(servers).collect::<Vec<_>>(), "handleAuthRequests": true})
}

/// What each page is told before it runs.
fn setup() -> Vec<(&'static str, Value)> {
    vec![
        ("Page.enable", json!({})),
        ("Runtime.enable", json!({})),
        ("Inspector.enable", json!({})),
        ("Fetch.enable", asks(&[])),
        ("Page.setInterceptFileChooserDialog", json!({"enabled": true})),
        ("Runtime.addBinding", json!({"name": "easlPage", "executionContextName": WORLD})),
        ("Page.addScriptToEvaluateOnNewDocument", json!({"source": SCRIPT, "worldName": WORLD})),
        ("Runtime.addBinding", json!({"name": "easlClipboardChanged"})),
        ("Page.addScriptToEvaluateOnNewDocument", json!({"source": CLIPBOARD_FALLBACK})),
        ("Runtime.addBinding", json!({"name": "easlPermission"})),
        ("Page.addScriptToEvaluateOnNewDocument", json!({"source": PERMISSIONS})),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    /// Every pixel as it is.
    Still,
    /// Fast, for a large page that moves.
    Moving,
    /// For other viewers.
    Streamed,
}

/// A frame of the page.
pub(super) struct Drawn {
    event: Event,
    pub(super) number: u64,
    /// The page's size in CSS pixels, and how many pixels each has.
    pub(super) size: [f64; 2],
    pub(super) density: f64,
    pub(super) pixels: [u32; 2],
}

impl Drawn {
    /// The image in base64.
    pub(super) fn data(&self) -> Option<&str> {
        #[derive(Deserialize)]
        struct Said<'a> {
            data: &'a str,
        }
        self.event.params::<Said>().map(|said| said.data)
    }

    fn looks_like(&self, other: &Self) -> bool {
        (self.size, self.density, self.pixels) == (other.size, other.density, other.pixels) && self.data() == other.data()
    }

    fn format(data: &str) -> ImageFormat {
        if data.starts_with("iVBOR") { ImageFormat::Png } else { ImageFormat::Jpeg }
    }

    pub(super) fn is_png(data: &str) -> bool {
        Self::format(data) == ImageFormat::Png
    }

    /// How many pixels the image in `data` has. The browser sends some frames of the size that a page had
    /// before, scaled to fit the size that they say.
    pub(super) fn raster(&self, data: &str) -> [u32; 2] {
        let size = || {
            let head = STANDARD.decode(data.get(..HEAD.min(data.len()))?).ok()?;
            let (width, height) = image::ImageReader::with_format(io::Cursor::new(head), Self::format(data)).into_dimensions().ok()?;
            Some([width, height])
        };
        size().unwrap_or(self.pixels)
    }
}

#[derive(Default)]
struct Cast {
    want: Option<Format>,
    now: Option<Format>,
    latest: Option<Arc<Drawn>>,
    /// The frames that the browser has not heard are taken. It draws `AHEAD` at most, so a page draws no
    /// faster than somebody takes its frames.
    owed: Vec<i64>,
    number: u64,
    last: Option<Instant>,
    /// `settled` waits for the page to come to rest.
    settling: bool,
    /// The next frame is of the page at rest.
    rests: bool,
    /// When the page was last drawn for that, and when its user last did something in it or it loaded.
    rested: Option<Instant>,
    acted: Option<Instant>,
    /// How many large frames came one after the other.
    fast: usize,
}

#[derive(Default)]
struct State {
    url: String,
    title: Option<String>,
    /// Frames of it still load.
    loading: bool,
    /// It goes somewhere, and is not there yet: which time that is.
    navigating: u64,
    /// It was told to from here, rather than by a link or a script of its own.
    sent: bool,
    next: u64,
    ready: Ready,
    commits: u64,
    /// When it came to its last document.
    came: Option<SystemTime>,
    document: u64,
    /// The browser shows its own page about an address that did not load; and why, once it is known.
    failed: Option<Option<String>>,
    /// Why the last address that it was sent to does not load, until the browser shows its page about that.
    refused: Option<String>,
    /// Why the board's host was not asked for the last address that it was sent to.
    barred: Option<String>,
    /// The ports of the board's host that it uses.
    ports: HashMap<u16, Hold>,
    retrying: bool,
    back: bool,
    forward: bool,
    ours: Option<String>,
    theirs: Option<String>,
    /// Chromium's context ID and security origin for the top document's own scripts.
    permission_context: Option<(i64, String)>,
    window: Option<i64>,
    visible: bool,
    focused: bool,
    told_focused: bool,
    told_shown: bool,
    told_light: Option<bool>,
    size: [f64; 2],
    density: f64,
    pixels: [u32; 2],
    laid: Option<Instant>,
    /// Its window comes back, and it is not drawn as it is yet: the browser's answer to that.
    returning: Option<Receiver<Answer>>,
    /// What the window that it opens next is for.
    opens: Option<Opens>,
    /// The text that an input method composes.
    composing: String,
    /// When the user last put something into it, or it opened a window or was opened as one, as for a sign-in.
    /// Loaded again, it would have lost what they typed, or the page at the other end.
    undone: Option<Instant>,
    crashed: bool,
    /// The browser has it no more.
    destroyed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Ready {
    #[default]
    Loading,
    Interactive,
    Complete,
}

impl State {
    /// Somebody sends the page elsewhere, or has it load again.
    fn goes(&mut self) -> u64 {
        self.next += 1;
        (self.navigating, self.sent) = (self.next, true);
        self.next
    }

    /// The page itself goes elsewhere.
    fn leaves(&mut self) {
        if self.navigating == 0 {
            self.next += 1;
            (self.navigating, self.sent) = (self.next, false);
        }
    }

    fn is(&self, until: &Until) -> bool {
        let there = self.commits > 0 && self.navigating == 0;
        match until {
            Until::Interactive => there && self.ready >= Ready::Interactive,
            _ => there && self.ready == Ready::Complete && !self.loading,
        }
    }
}

#[derive(Clone, Copy)]
enum World {
    /// `browser_page.js`'s.
    Ours,
    /// The page's own.
    Theirs,
}

/// How a script runs, and whether a promise of its is waited for.
#[derive(Clone, Copy)]
enum Run {
    /// One of the app's own, whose result is known to be plain data.
    Copy { awaits: bool },
    /// Anyone's: what is no data is refused.
    Judge { awaits: bool },
}

/// Why a script gave nothing.
enum Trouble {
    /// Its document went.
    Changed,
    Late,
    Failed(Failure),
}

impl From<Trouble> for Failure {
    fn from(trouble: Trouble) -> Self {
        match trouble {
            Trouble::Changed => Self::new("js_error", "the page became unavailable before JavaScript returned"),
            Trouble::Late => Self::new("timeout", "timed out waiting for page JavaScript"),
            Trouble::Failed(failure) => failure,
        }
    }
}

/// What answers a dialog.
pub(super) enum Given {
    Answer(AnswerValue),
    /// The files that another machine's viewer sent, each with its name, type and content.
    Files(Value),
}

/// What a page asked and nobody answered yet.
enum Pending {
    Script { leaving: bool },
    Login(String),
    Select { context: i64, token: u64 },
    File { node: i64 },
    App(String),
    Permission(PermissionRequest),
}

struct PermissionRequest {
    world: String,
    origin: String,
    kinds: Vec<BrowserPermission>,
    ids: Vec<u64>,
}

/// A dialog as whoever answers it must fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fits {
    Yes,
    Text,
    Login,
    Choice(usize),
    Files { multiple: bool },
}

struct Question {
    asked: Asked,
    pending: Pending,
    fits: Fits,
}

#[path = "browser_find_host.rs"]
mod browser_find_host;
pub(super) use browser_find_host::Found;

/// One open page.
pub(super) struct Live {
    pub(super) page: Page,
    shared: Weak<Shared>,
    profile: Arc<Profile>,
    tab: Mutex<Weak<Tab>>,
    /// The page that opened it, as the browser calls it.
    opener: Option<String>,
    state: Mutex<State>,
    pub(super) changed: Signal,
    cast: Mutex<Cast>,
    fresh: Signal,
    questions: Mutex<HashMap<String, Question>>,
    search: AsyncMutex<browser_find_host::Search>,
    file_drag: AsyncMutex<()>,
    file_over: AtomicI64,
    /// Whether this app let go of it.
    left: OnceLock<()>,
    over: (Sender<()>, Receiver<()>),
}

/// One desktop file drag over a page. Only the latest motion matters while Chrome is painting.
pub(super) struct FileDrag(Sender<FileDragEvent>);

enum FileDragEvent {
    Over([f64; 2]),
    Drop([f64; 2], Sender<bool>),
}

impl FileDrag {
    pub(super) fn new(live: Arc<Live>, files: &[PathBuf]) -> Self {
        let (events, receive) = channel::bounded(1);
        let files = files.to_vec();
        let document = live.document();
        smol::spawn(async move {
            let _one_at_a_time = live.file_drag.lock().await;
            live.drive_file_drag(document, files, receive).await;
        }).detach();
        Self(events)
    }

    pub(super) fn over(&self, at: [f64; 2]) {
        let _ = self.0.force_send(FileDragEvent::Over(at));
    }

    pub(super) fn drop_at(self, at: [f64; 2]) -> Receiver<bool> {
        let (done, result) = channel::bounded(1);
        let _ = self.0.force_send(FileDragEvent::Drop(at, done));
        result
    }
}

impl Live {
    async fn drive_file_drag(&self, document: u64, files: Vec<PathBuf>, messages: Receiver<FileDragEvent>) {
        if !files.iter().all(|file| file.is_absolute()) {
            return;
        }
        let count = files.len();
        let Ok(files) = serde_json::to_value(files) else { return };
        let motion = |kind, [x, y]: [f64; 2]| json!({
            "type": kind, "x": x, "y": y, "data": {"items": [], "dragOperationsMask": 1},
        });
        let payload = |kind, at, files| {
            let mut event = motion(kind, at);
            event["data"]["files"] = files;
            event
        };
        let drag = |params| async {
            within(Duration::from_millis(350), self.page.call("Input.dispatchDragEvent", params))
                .await.is_some_and(|answer| answer.is_ok())
        };

        let mut entered = false;
        while let Ok(event) = messages.recv().await {
            if self.document() != document || self.is_over() {
                break;
            }
            let (at, dropped) = match event {
                FileDragEvent::Over(at) => (at, None),
                FileDragEvent::Drop(at, answer) => (at, Some(answer)),
            };
            if !entered {
                entered = drag(payload("dragEnter", at, files.clone())).await;
                if !entered {
                    break;
                }
            }
            // Chrome doesn't return the operation from dispatchDragEvent. Read the completed
            // event in the isolated world that received it, not in the site's script world.
            self.file_over.store(0, Ordering::Relaxed);
            let over = drag(motion("dragOver", at)).await;
            if let Some(answer) = dropped {
                if over && self.allow_file_drop(count).await && self.document() == document {
                    if let Some(tab) = self.tab() {
                        tab.acted();
                    }
                    self.mark();
                    // Once we dispatch the drop, don't also make tiles if Chrome goes away.
                    drag(payload("drop", at, files)).await;
                    let _ = answer.try_send(true);
                    return;
                }
                let _ = answer.try_send(false);
                break;
            }
        }
        if entered && self.document() == document {
            // dragCancel alone doesn't send dragleave to the last target.
            drag(motion("dragOver", [-1., -1.])).await;
            self.page.post("Input.dispatchDragEvent", motion("dragCancel", [-1., -1.]));
        }
    }

    async fn allow_file_drop(&self, count: usize) -> bool {
        let context = within(Duration::from_millis(100), async {
            loop {
                let heard = self.changed.listen();
                let context = self.file_over.load(Ordering::Relaxed);
                if context > 0 {
                    return Some(context);
                }
                heard.recv().await.ok()?;
            }
        }).await.flatten();
        let Some(context) = context else { return false };
        let answer = self.page.call("Runtime.evaluate", json!({
            "contextId": context, "expression": format!("easlHost.allowFileDrop({count})"),
            "returnByValue": true, "silent": true,
        }));
        within(Duration::from_millis(250), answer).await
            .and_then(Result::ok).and_then(|value| serde_json::from_str::<Value>(value.get()).ok())
            .is_some_and(|result| result["result"]["value"] == true)
    }
}

impl Live {
    /// `adopted` is of a page that the browser opened, which may have a document already.
    fn start(shared: &Arc<Shared>, profile: &Arc<Profile>, page: Page, opener: Option<String>, adopted: bool) -> Arc<Self> {
        let live = Arc::new(Self {
            page,
            shared: Arc::downgrade(shared),
            profile: profile.clone(),
            tab: Mutex::default(),
            opener,
            state: Mutex::new(State { visible: true, told_shown: true, ..State::default() }),
            changed: Signal::default(),
            cast: Mutex::default(),
            fresh: Signal::default(),
            questions: Mutex::default(),
            search: AsyncMutex::default(),
            file_drag: AsyncMutex::default(),
            file_over: AtomicI64::new(0),
            left: OnceLock::new(),
            over: channel::bounded(1),
        });
        lock(&shared.pages).insert(live.page.frame.clone(), Arc::downgrade(&live));
        let document = adopted.then(|| live.page.send("Page.getFrameTree", json!({})));
        smol::spawn(live.clone().run(document)).detach();
        smol::spawn({
            let live = live.clone();
            async move {
                #[derive(Deserialize)]
                struct Window {
                    #[serde(rename = "windowId")]
                    id: i64,
                }
                let answer = live.page.browser().call("Browser.getWindowForTarget", json!({"targetId": live.page.frame})).await.ok()?;
                let window: Window = serde_json::from_str(answer.get()).ok()?;
                lock(&live.state).window = Some(window.id);
                live.shared.upgrade()?.dress(window.id);
                Some(())
            }
        }).detach();
        live
    }

    async fn run(self: Arc<Self>, mut document: Option<Receiver<Answer>>) {
        loop {
            // What the browser told before it answered is taken first.
            let event = future::or(async { Ok(self.page.event().await) }, async {
                match &document {
                    Some(answer) => Err(answer.recv().await),
                    None => future::pending().await,
                }
            }).await;
            match event {
                Ok(Some(event)) => self.hear(event),
                Ok(None) => break,
                Err(answer) => {
                    document = None;
                    if let Ok(Ok(answer)) = answer {
                        self.catch_up(&serde_json::from_str(answer.get()).unwrap_or_default());
                    }
                }
            }
        }
        self.over.0.close();
        self.changed.wake();
        self.fresh.wake();
        lock(&self.cast).latest = None;
        lock(&self.state).ports.clear();
        self.forget(|_| true);
        if let Some(shared) = self.shared.upgrade() {
            lock(&shared.pages).remove(&self.page.frame);
            let window = lock(&self.state).window;
            if let Some(window) = window {
                shared.dress(window);
            }
        }
        if let Some(tab) = self.tab() {
            tab.ended(&self);
        }
    }

    fn tab(&self) -> Option<Arc<Tab>> {
        lock(&self.tab).upgrade()
    }

    /// Has `port` lead to the board's host for as long as this document is there. False where there is no need
    /// to: on a board of this machine.
    async fn need(&self, port: u16) -> Result<bool, String> {
        let Some(shared) = self.shared.upgrade() else { return Ok(false) };
        // A window that a page opened has no tile yet.
        let Some(tab) = self.tab().or_else(|| shared.page(self.opener.as_deref()?)?.tab()) else { return Ok(false) };
        let board = &tab.key.0;
        // A host can ask for the page of a tile that nobody sees, which is to get no port of this machine.
        let shown = async {
            while !tab.synced.load(Ordering::Relaxed) {
                Timer::after(Duration::from_millis(50)).await;
            }
        };
        if HostPorts::follows(board.link()) && within(HOST, shown).await.is_none() {
            return Err("no board here has this tile".into());
        }
        let Some(hold) = shared.ports.open(board.link(), board.board(), port).await? else { return Ok(false) };
        let mut state = lock(&self.state);
        if !self.is_over() {
            state.ports.insert(port, hold);
        }
        Ok(true)
    }

    /// Lets a request go out, once its port leads to the server that the board's agents mean by it.
    fn pass(self: &Arc<Self>, said: &Value) {
        let request = &said["request"];
        let id = said["requestId"].clone();
        // A board names the files of its own machine, and the browser has those of this one.
        if request["url"].as_str().is_some_and(|url| url.starts_with("file:")) && self.tab().is_some_and(|tab| !tab.here()) {
            return self.page.post("Fetch.failRequest", json!({"requestId": id, "errorReason": "BlockedByClient"}));
        }
        let port_of = |url: &Value| url.as_str().and_then(local_port);
        let main = said["resourceType"] == "Document" && said["frameId"].as_str() == Some(&*self.page.frame);
        let port = port_of(&request["url"]).filter(|port| {
            // A page of the web gets no way to the servers of the host.
            main || ["Referer", "Origin"].iter().any(|from| port_of(&request["headers"][from]).is_some())
                && !lock(&self.state).ports.contains_key(port)
        }).filter(|port| {
            self.tab().zip(self.shared.upgrade()).is_none_or(|(tab, shared)| shared.ports.concerns(tab.key.0.link(), *port))
        });
        let Some(port) = port else { return self.page.post("Fetch.continueRequest", json!({"requestId": id})) };
        let live = self.clone();
        smol::spawn(async move {
            let led = live.need(port).await;
            if main {
                lock(&live.state).barred = led.as_ref().err().cloned();
            }
            match led {
                Ok(_) => live.page.post("Fetch.continueRequest", json!({"requestId": id})),
                Err(_) => live.page.post("Fetch.failRequest", json!({"requestId": id, "errorReason": "ConnectionRefused"})),
            }
        }).detach();
    }

    /// Why `url` did not load: the browser's `code` for it, unless that is of the way to the board's host.
    fn why(&self, url: &str, code: &str) -> String {
        let led = local_port(url).and_then(|port| {
            let state = lock(&self.state);
            state.barred.clone().or_else(|| self.shared.upgrade()?.ports.refusal(port).filter(|_| state.ports.contains_key(&port)))
        });
        led.unwrap_or_else(|| failure_words(code))
    }

    pub(super) fn is_over(&self) -> bool {
        self.over.1.is_closed()
    }

    async fn over(&self) {
        let _ = self.over.1.recv().await;
    }

    fn leave(&self) {
        let _ = self.left.set(());
        self.over.0.close();
        self.page.close();
        self.changed.wake();
        self.fresh.wake();
    }

    /// Whether its own script closed its window, rather than anything ending it.
    fn closed_itself(&self) -> bool {
        let state = lock(&self.state);
        state.destroyed && !state.crashed && self.left.get().is_none() && !self.page.browser().is_over()
    }

    async fn plays(&self) -> bool {
        self.host("playing()").await.is_some_and(|playing| playing == true)
    }

    /// When a window that it opened, or one of theirs, was last in use: it may still report back to this page.
    /// One that is only there for what the user left in it was not since: both count among the [`UNDONE_PAGES`].
    async fn others_used(&self) -> Option<Instant> {
        for live in self.opened() {
            if live.plays().await {
                return Some(Instant::now());
            }
        }
        // Only now, as one may have come into view while they answered.
        let left = |live: Arc<Self>| live.tab().and_then(|tab| {
            let show = lock(&tab.show);
            show.idle.and(show.left)
        });
        self.opened().into_iter().map(|live| left(live).unwrap_or_else(Instant::now)).max()
    }

    /// The windows that it opened, and those that they did.
    fn opened(&self) -> Vec<Arc<Self>> {
        let Some(shared) = self.shared.upgrade() else { return Vec::new() };
        let mut pages: Vec<_> = lock(&shared.pages).values().filter_map(Weak::upgrade).filter(|live| !live.is_over()).collect();
        let (mut opened, mut openers) = (Vec::new(), vec![self.page.frame.clone()]);
        while let Some(opener) = openers.pop() {
            for live in pages.extract_if(.., |live| live.opener.as_ref() == Some(&opener)) {
                openers.push(live.page.frame.clone());
                opened.push(live);
            }
        }
        opened
    }

    /// The user gave it something, or it is part of a sign-in.
    fn mark(&self) {
        lock(&self.state).undone = Some(Instant::now());
    }

    /// Whether it is one of the last pages in which the user left something that loading it again loses.
    fn is_undone(&self) -> bool {
        let (Some(at), Some(shared)) = (lock(&self.state).undone, self.shared.upgrade()) else { return false };
        let pages: Vec<_> = lock(&shared.pages).values().filter_map(Weak::upgrade).collect();
        pages.iter().filter(|live| !live.is_over() && lock(&live.state).undone.is_some_and(|other| other > at)).count() < UNDONE_PAGES
    }

    pub(super) fn url(&self) -> String {
        let state = lock(&self.state);
        if state.commits == 0 && let Some(tab) = self.tab() {
            return lock(&tab.tile).url.clone();
        }
        state.url.clone()
    }

    /// Its address, if there is a page at it: the board keeps no other either ([`Self::moved`]).
    fn loaded_url(&self) -> Option<String> {
        let state = lock(&self.state);
        (state.commits > 0 && state.failed.is_none()).then(|| state.url.clone())
    }

    pub(super) fn size(&self) -> ([f64; 2], f64) {
        let state = lock(&self.state);
        (state.size, state.density)
    }

    pub(super) fn state(&self) -> PageState {
        let state = lock(&self.state);
        PageState {
            url: (state.commits > 0).then(|| state.url.clone()),
            back: state.back,
            forward: state.forward,
            loading: state.loading || state.navigating != 0,
            blank: state.commits == 0,
            trouble: state.failed.as_ref().map(|reason| match reason {
                _ if state.navigating != 0 => "trying again…".into(),
                reason => reason.clone().unwrap_or_default(),
            }),
        }
    }

    /// The page that did not load, as other viewers are told of it.
    pub(super) fn failed(&self) -> Option<Failed> {
        let state = lock(&self.state);
        Some(Failed::new(&state.url, state.failed.as_ref()?.as_deref().unwrap_or_default()))
    }

    /// Why the page did not load.
    async fn failure(&self) -> Option<String> {
        if let Some(reason) = lock(&self.state).failed.clone()? {
            return Some(reason);
        }
        let said = self.host("failure()").await;
        Some(self.why(&self.url(), said.as_ref().and_then(Value::as_str).unwrap_or_default()))
    }

    /// Asks `browser_page.js` for something, which it has at once.
    async fn host(&self, call: &str) -> Option<Value> {
        self.glance(&format!("easlHost.{call}")).await
    }

    /// What `expression` gives at once in this app's own world of the page.
    async fn glance(&self, expression: &str) -> Option<Value> {
        let soon = Instant::now() + Duration::from_secs(1);
        self.eval(World::Ours, None, expression, Run::Copy { awaits: false }, soon).await.ok()
    }

    /// Takes up a document that came before this app could listen: the browser loads a link that the
    /// user opens aside at once, whatever waits.
    fn catch_up(self: &Arc<Self>, tree: &Value) {
        let frame = &tree["frameTree"]["frame"];
        if matches!(frame["url"].as_str(), None | Some("" | "about:blank")) || lock(&self.state).commits > 0 {
            return;
        }
        self.navigated(frame, Ready::Loading);
        let (live, document) = (self.clone(), self.document());
        smol::spawn(async move {
            live.page.call("Page.createIsolatedWorld", json!({"frameId": live.page.frame, "worldName": WORLD})).await.ok()?;
            // Every later document gets the script from the browser.
            let run = format!("if (!globalThis.easlHost) {{ {SCRIPT} }}\ndocument.readyState");
            let soon = Instant::now() + Duration::from_secs(5);
            let ready = live.eval(World::Ours, None, &run, Run::Copy { awaits: false }, soon).await.ok()?;
            {
                let mut state = lock(&live.state);
                if state.document == document {
                    state.ready = state.ready.max(match ready.as_str() {
                        Some("complete") => Ready::Complete,
                        Some("interactive") => Ready::Interactive,
                        _ => Ready::Loading,
                    });
                }
            }
            live.tell();
            Some(())
        }).detach();
    }

    /// Which document is there.
    pub(super) fn document(&self) -> u64 {
        lock(&self.state).document
    }

    /// It has another document.
    fn navigated(self: &Arc<Self>, frame: &Value, ready: Ready) {
        let text = |key: &str| frame[key].as_str().unwrap_or_default();
        let failed = frame["unreachableUrl"].as_str();
        let unled = {
            let mut state = lock(&self.state);
            let refused = state.refused.take();
            // One that is tried again keeps its reason until it has another.
            let before = state.failed.take().flatten().filter(|_| failed == Some(&state.url));
            state.url = failed.map_or_else(|| format!("{}{}", text("url"), text("urlFragment")), str::to_owned);
            state.commits += 1;
            state.came = Some(SystemTime::now());
            state.document = next_document();
            if state.commits == 1 && self.opener.is_none() {
                // The blank page that it was made with is nowhere to go back to.
                self.page.post("Page.resetNavigationHistory", json!({}));
            }
            state.navigating = 0;
            state.ready = ready;
            state.failed = failed.map(|_| refused.or(before));
            let port = local_port(&state.url);
            state.ports.retain(|held, _| Some(*held) == port);
            state.title = None;
            state.composing.clear();
            port.filter(|port| failed.is_none() && !state.ports.contains_key(port))
        };
        // One that was kept for Back asked for nothing.
        if let Some(port) = unled {
            let live = self.clone();
            smol::spawn(async move { live.need(port).await.ok() }).detach();
        }
        self.forget(|pending| matches!(pending, Pending::Select { .. } | Pending::File { .. } | Pending::Permission(_)));
        self.moved();
        if failed.is_some() && let Some(tab) = self.tab() && lock(&tab.show).seen() {
            tab.retry(self);
        }
    }

    fn hear(self: &Arc<Self>, event: Event) {
        if event.method == "Page.screencastFrame" {
            return self.drew(event);
        }
        let Some(said) = event.params::<Value>() else { return };
        let main = |frame: &Value| frame.as_str() == Some(&*self.page.frame);
        match &*event.method {
            "Page.frameNavigated" => {
                let frame = &said["frame"];
                if !frame["parentId"].is_null() {
                    return;
                }
                // The first document of a pop-up takes over the window of the blank one that it
                // opened with, but none of its listeners.
                self.run_script(&lock(&self.state));
                // One that was kept whole for Back comes as it was left, and tells nothing more.
                self.navigated(frame, if said["type"] == "BackForwardCacheRestore" { Ready::Complete } else { Ready::Loading });
            }
            // A document that is written anew keeps its window as well, and drops the listeners.
            "Page.documentOpened" if main(&said["frame"]["id"]) => self.run_script(&lock(&self.state)),
            "Page.navigatedWithinDocument" if main(&said["frameId"]) => {
                {
                    let mut state = lock(&self.state);
                    state.url = said["url"].as_str().unwrap_or_default().to_owned();
                    state.navigating = 0;
                }
                self.moved();
            }
            "Page.frameStartedNavigating" if main(&said["frameId"]) => {
                if said["navigationType"].as_str().is_some_and(|kind| !kind.contains("ameDocument")) {
                    lock(&self.state).leaves();
                }
                self.tell();
            }
            "Page.frameStartedLoading" | "Page.frameStoppedLoading" if main(&said["frameId"]) => {
                {
                    let mut state = lock(&self.state);
                    state.loading = event.method == "Page.frameStartedLoading";
                    if !state.loading && !state.sent {
                        // What went elsewhere, such as a download, never arrives here. This may be the end of
                        // the page that is left, though, which says nothing of where it was sent.
                        state.navigating = 0;
                    }
                }
                if event.method == "Page.frameStoppedLoading" {
                    self.stirs();
                }
                self.tell();
            }
            "Page.domContentEventFired" | "Page.loadEventFired" => {
                let ready = if event.method == "Page.loadEventFired" { Ready::Complete } else { Ready::Interactive };
                let mut state = lock(&self.state);
                state.ready = state.ready.max(ready);
                let failed = (ready == Ready::Complete && state.failed.is_some()).then_some(state.document);
                drop(state);
                self.changed.wake();
                if let Some(document) = failed {
                    let live = self.clone();
                    smol::spawn(async move {
                        let said = live.host("failure()").await;
                        let code = said.as_ref().and_then(Value::as_str).unwrap_or_default();
                        let why = live.why(&live.url(), code);
                        let mut state = lock(&live.state);
                        if state.document == document && (!code.is_empty() || state.failed == Some(None)) {
                            state.failed = Some(Some(why));
                            drop(state);
                            live.tell();
                        }
                    }).detach();
                }
            }
            "Runtime.executionContextCreated" => {
                let context = &said["context"];
                let id = context["uniqueId"].as_str().map(str::to_owned);
                if !main(&context["auxData"]["frameId"]) {
                    return;
                }
                let mut state = lock(&self.state);
                if context["name"] == WORLD {
                    state.ours = id;
                } else if context["auxData"]["isDefault"] == true {
                    state.theirs = id;
                    state.permission_context = context["id"].as_i64().zip(context["origin"].as_str().map(str::to_owned));
                }
                drop(state);
                self.changed.wake();
            }
            "Runtime.executionContextDestroyed" => {
                let gone = said["executionContextUniqueId"].as_str();
                let mut state = lock(&self.state);
                if state.theirs.as_deref() == gone {
                    state.permission_context = None;
                }
                let State { ours, theirs, .. } = &mut *state;
                for world in [ours, theirs] {
                    if world.as_deref() == gone {
                        *world = None;
                    }
                }
            }
            "Runtime.executionContextsCleared" => {
                let mut state = lock(&self.state);
                (state.ours, state.theirs, state.permission_context) = (None, None, None);
                // One that was kept for Back has its worlds before it is told of.
                state.document = next_document();
            }
            "Runtime.bindingCalled" if said["name"] == "easlPermission" => self.permission(said),
            "Runtime.bindingCalled" if said["name"] == "easlClipboardChanged" => {
                self.told("clipboard", Value::Null, 0);
            }
            "Runtime.bindingCalled" if said["name"] == "easlPage" => {
                let told = said["payload"].as_str().and_then(|payload| serde_json::from_str::<(String, Value)>(payload).ok());
                if let Some((kind, value)) = told {
                    self.told(&kind, value, said["executionContextId"].as_i64().unwrap_or(0));
                }
            }
            "Page.windowOpen" => {
                let side = |name: &str| {
                    said["windowFeatures"].as_array()?.iter().filter_map(Value::as_str)
                        .find_map(|feature| feature.split_once('=').filter(|(key, _)| *key == name)?.1.parse::<f64>().ok())
                };
                let size = side("width").zip(side("height")).filter(|(w, h)| *w > 0. && *h > 0.).map(|(w, h)| [w, h]);
                let url = said["url"].as_str().unwrap_or_default().to_owned();
                self.offer(&url);
                lock(&self.state).opens = Some(Opens { url, size });
            }
            "Page.javascriptDialogOpening" => {
                let text = |key: &str| said[key].as_str().unwrap_or_default().to_owned();
                let leaving = said["type"] == "beforeunload";
                let kind = match &*text("type") {
                    "alert" => DialogKind::Alert,
                    "prompt" => DialogKind::Prompt(text("defaultPrompt")),
                    _ => DialogKind::Confirm,
                };
                let message = if leaving { "Leave this page? Changes may be lost.".into() } else { text("message") };
                self.ask(Pending::Script { leaving }, kind, &text("url"), message);
            }
            "Page.javascriptDialogClosed" => self.forget(|pending| matches!(pending, Pending::Script { .. })),
            "Page.fileChooserOpened" => {
                let node = said["backendNodeId"].as_i64().unwrap_or(0);
                let multiple = said["mode"] == "selectMultiple";
                let live = self.clone();
                smol::spawn(async move { live.choose_files(node, multiple).await }).detach();
            }
            "Fetch.requestPaused" => self.pass(&said),
            // A socket goes out unasked. The ones that fail are mostly tried again.
            "Log.entryAdded" => {
                let entry = &said["entry"];
                let socket = entry["text"].as_str().and_then(|text| text.strip_prefix("WebSocket connection to '")?.split('\'').next());
                if entry["url"].as_str().and_then(local_port).is_some() && let Some(port) = socket.and_then(local_port) {
                    let live = self.clone();
                    smol::spawn(async move { live.need(port).await.ok() }).detach();
                }
            }
            "Fetch.authRequired" => {
                let id = said["requestId"].as_str().unwrap_or_default().to_owned();
                let place = said["authChallenge"]["origin"].as_str().unwrap_or_default().to_owned();
                let realm = said["authChallenge"]["realm"].as_str().unwrap_or_default();
                self.ask(Pending::Login(id), DialogKind::Login(String::new()), &place, realm.to_owned());
            }
            "Page.frameRequestedNavigation" => {
                let url = said["url"].as_str().unwrap_or_default();
                let disposition = said["disposition"].as_str();
                // The page says so before the click that did it is over, and a wait may follow at once.
                if main(&said["frameId"]) && disposition == Some("currentTab") && matches!(&*scheme_of(url), "http" | "https" | "file") {
                    let mut state = lock(&self.state);
                    if url.split('#').next() != state.url.split('#').next() || !url.contains('#') {
                        state.leaves();
                    }
                }
                if matches!(disposition, Some("newTab" | "newWindow")) {
                    let opens = Opens { url: url.to_owned(), size: None };
                    let _ = self.profile.asides.0.try_send(Aside { at: Instant::now(), from: Arc::downgrade(self), opens });
                }
                self.offer(url);
            }
            "Target.detachedFromTarget" => lock(&self.state).destroyed = true,
            "Inspector.targetCrashed" => {
                lock(&self.state).crashed = true;
                self.over.0.close();
                self.page.close();
            }
            _ => {}
        }
    }

    /// Asks the user before a link of theirs goes to another app. Nothing else opens one.
    fn offer(self: &Arc<Self>, url: &str) {
        let user = || self.tab().is_some_and(|tab| {
            lock(&tab.show).local.as_ref().and_then(|local| local.acted).is_some_and(|at| at.elapsed() < ACTED)
        });
        if is_apps(url) && url.len() <= 8192 && user() {
            lock(&self.state).navigating = 0;
            self.ask(Pending::App(url.to_owned()), DialogKind::Confirm, &self.url(), format!("Open {url} in its app?"));
        }
    }

    /// Runs `browser_page.js` again in the document that is there.
    fn run_script(&self, state: &State) {
        if let Some(world) = &state.ours {
            self.page.post("Runtime.evaluate", json!({"expression": SCRIPT, "uniqueContextId": world}));
        }
    }

    /// The page is at another address, or a part of its document is.
    fn moved(self: &Arc<Self>) {
        self.changed.wake();
        if let Some(tab) = self.tab() {
            // The board keeps the last page that there was: the address of one that did not load may hold a sign-in
            // code that nobody took.
            let url = { let state = lock(&self.state); if state.failed.is_none() { state.url.clone() } else { String::new() } };
            let known = lock(&tab.tile).url == url;
            let mut report = lock(&tab.report);
            if !url.is_empty() && !(known && report.url.is_none()) {
                report.url = Some((url, tab.actor()));
            }
            drop(report);
            tab.report();
        }
        self.tell();
        let live = self.clone();
        smol::spawn(async move {
            #[derive(Deserialize)]
            struct History {
                #[serde(rename = "currentIndex")]
                at: usize,
                entries: Vec<serde::de::IgnoredAny>,
            }
            let answer = live.page.call("Page.getNavigationHistory", json!({})).await.ok()?;
            let history: History = serde_json::from_str(answer.get()).ok()?;
            {
                let mut state = lock(&live.state);
                (state.back, state.forward) = (history.at > 0, history.at + 1 < history.entries.len());
            }
            live.tell();
            Some(())
        }).detach();
    }

    /// Tells everyone who shows the page what its controls say.
    fn tell(self: &Arc<Self>) {
        self.changed.wake();
        let Some(tab) = self.tab() else { return };
        let page = self.state();
        let mut show = lock(&tab.show);
        if let Some(local) = &mut show.local
            && local.page.as_ref() != Some(&page)
        {
            push(&local.output, Output::Page(page.clone()));
            local.page = Some(page);
        }
        let streams = show.streams.clone();
        drop(show);
        for stream in streams {
            stream.offer(self);
        }
    }

    /// `browser_page.js` has something to say.
    fn told(self: &Arc<Self>, kind: &str, value: Value, context: i64) {
        if kind == "title" {
            // A pop-up has one before it has a tile.
            lock(&self.state).title = value.as_str().map(str::trim).filter(|title| !title.is_empty()).map(str::to_owned);
        }
        let Some(tab) = self.tab() else { return };
        match kind {
            "clipboard" if tab.actor() == Actor::User => {
                let Some(shared) = self.shared.upgrade() else { return };
                let show = lock(&tab.show);
                if let Some(local) = &show.local
                    && let Some(acted) = local.acted.filter(|at| at.elapsed() < ACTED)
                {
                    let clipboard = local.clipboard.clone();
                    let profile = self.profile.clone();
                    smol::spawn(async move {
                        let clipboard = match clipboard {
                            Some(clipboard) => clipboard,
                            None => match profile.clipboard(&shared).await {
                                Ok(clipboard) => clipboard,
                                Err(_) => return,
                            },
                        };
                        clipboard.publish(&shared.ask, acted).await;
                    }).detach();
                }
            }
            "primary-copy" => {
                if let Some(shared) = self.shared.upgrade()
                    && let Value::String(text) = value
                    && text.len() <= crate::answering::NOTE_BYTES
                    && lock(&tab.show).local.as_ref().and_then(|local| local.acted).is_some_and(|at| at.elapsed() < ACTED)
                {
                    let _ = shared.ask.try_send(Ask::Primary(text));
                }
            }
            "primary-paste" => {
                let document = self.document();
                if let Some(local) = &mut lock(&tab.show).local
                    && local.primary_paste.take() == Some(document)
                    && local.acted.is_some_and(|at| at.elapsed() < ACTED)
                {
                    push(&local.output, Output::PastePrimary(document));
                }
            }
            "wheel" => {
                let used = value == true;
                let mut show = lock(&tab.show);
                if let Some(local) = &mut show.local
                    && let Some(gesture) = local.wheel.told(used)
                {
                    push(&local.output, Output::ScrollUnhandled(gesture));
                }
                for stream in &show.streams {
                    stream.wheeled(used);
                }
            }
            "menu" | "cursor" => {
                let Some(output) = lock(&tab.show).local.as_ref().map(|local| local.output.clone()) else { return };
                push(&output, if kind == "menu" { Output::Menu } else { Output::Cursor(value.as_str().unwrap_or_default().to_owned()) });
            }
            "elsewhere" => {
                let url = value.as_str().unwrap_or_default();
                if !matches!(&*scheme_of(url), "http" | "https") {
                    return;
                }
                // Another machine's viewer opens no browser here.
                match tab.asker() {
                    Some(Asker::Local(..)) => if let Some(shared) = self.shared.upgrade() {
                        let _ = shared.ask.try_send(Ask::Open(url.to_owned()));
                    },
                    Some(Asker::Stream(stream)) => {
                        stream.notice(&SurfaceNotice { kind: "refused".into(), reason: Some("external link".into()), ..Default::default() });
                    }
                    None => {}
                }
            }
            "title" => {
                let title = {
                    let state = lock(&self.state);
                    // The browser's own page about an address has that address for a title.
                    if state.failed.is_some() {
                        return;
                    }
                    state.title.clone()
                };
                let mut report = lock(&tab.report);
                report.title = (report.told_title != title).then_some(title);
                drop(report);
                tab.report();
            }
            "file-over" => {
                self.file_over.store(context, Ordering::Relaxed);
                self.changed.wake();
            }
            "select" => {
                #[derive(Deserialize)]
                struct Menu {
                    token: u64,
                    #[serde(flatten)]
                    select: SelectMenu,
                }
                let Ok(menu) = serde_json::from_value::<Menu>(value) else { return };
                self.forget(|pending| matches!(pending, Pending::Select { .. }));
                self.ask(Pending::Select { context, token: menu.token }, DialogKind::Select(menu.select), &self.url(), String::new());
            }
            _ => {}
        }
    }

    async fn choose_files(self: &Arc<Self>, node: i64, multiple: bool) {
        let wants = self.on_node(node, "function () { return [this.accept || '', !!this.webkitdirectory]; }", Vec::new()).await;
        let (accept, folder) = wants.and_then(|wants| serde_json::from_value::<(String, bool)>(wants).ok()).unwrap_or_default();
        let accept: Vec<String> = accept.split(',').map(|kind| kind.trim().to_owned()).filter(|kind| !kind.is_empty()).collect();
        let kind = |take| DialogKind::File { multiple: multiple || folder, accept, take };
        match self.tab().and_then(|tab| tab.asker()) {
            Some(Asker::Stream(stream)) if folder => {
                stream.notice(&SurfaceNotice { kind: "refused".into(), reason: Some("folder upload".into()), ..Default::default() });
                self.dismissed(Pending::File { node });
            }
            Some(Asker::Stream(_)) => self.ask(Pending::File { node }, kind(Take::Contents), &self.url(), String::new()),
            _ => {
                let take = if folder { Take::Folder } else { Take::Paths };
                self.ask(Pending::File { node }, kind(take), &self.url(), String::new());
            }
        }
    }

    /// Calls `function` with an element as `this`.
    async fn on_node(&self, node: i64, function: &str, arguments: Vec<Value>) -> Option<Value> {
        let answer = self.page.call("DOM.resolveNode", json!({"backendNodeId": node, "objectGroup": "easl-files"})).await.ok()?;
        let resolved: Value = serde_json::from_str(answer.get()).ok()?;
        let answer = self.page.call("Runtime.callFunctionOn", json!({
            "objectId": resolved["object"]["objectId"], "functionDeclaration": function, "returnByValue": true, "userGesture": true,
            "arguments": arguments.into_iter().map(|value| json!({"value": value})).collect::<Vec<_>>(),
        })).await.ok();
        self.page.post("Runtime.releaseObjectGroup", json!({"objectGroup": "easl-files"}));
        let answer: Value = serde_json::from_str(answer?.get()).ok()?;
        answer["exceptionDetails"].is_null().then(|| answer["result"]["value"].clone())
    }

    fn permission(self: &Arc<Self>, said: Value) {
        #[derive(Deserialize)]
        struct Request {
            id: u64,
            kinds: Vec<BrowserPermission>,
        }
        let Some(context) = said["executionContextId"].as_i64() else { return };
        let Some(Request { id, kinds }) = said["payload"].as_str().filter(|payload| payload.len() < 256)
            .and_then(|payload| serde_json::from_str(payload).ok()) else { return };
        let (world, origin, focused) = {
            let state = lock(&self.state);
            let Some(((at, origin), world)) = state.permission_context.as_ref().zip(state.theirs.as_ref()) else { return };
            if *at != context {
                return;
            }
            (world.clone(), origin.clone(), state.focused)
        };
        let kinds = self.profile.permissions.undecided(&origin, kinds);
        let label = BrowserPermission::label(&kinds);
        // Unfocused tiles and agent calls must not hang on a prompt that nobody is using.
        if label.is_none() || !focused || !matches!(scheme_of(&origin).as_str(), "http" | "https")
            || self.tab().is_none_or(|tab| tab.actor() != Actor::User)
        {
            self.permitted(&world, &[id]);
            return;
        }
        let mut questions = lock(&self.questions);
        if let Some(request) = questions.values_mut().find_map(|question| match &mut question.pending {
            Pending::Permission(request) if request.world == world && request.kinds == kinds => Some(request),
            _ => None,
        }) {
            if request.ids.len() < 32 {
                request.ids.push(id);
            } else {
                self.permitted(&world, &[id]);
            }
            return;
        }
        drop(questions);
        self.ask(Pending::Permission(PermissionRequest { world, origin: origin.clone(), kinds, ids: vec![id] }),
            DialogKind::Permission, &origin, label.unwrap().to_owned());
    }

    fn permitted(&self, world: &str, ids: &[u64]) {
        self.page.post("Runtime.evaluate", json!({
            "expression": format!("{}.forEach(id => easlPermissionAnswered(id))", json!(ids)),
            "uniqueContextId": world,
        }));
    }

    /// Asks whoever used the page last. With nobody there, the page has its answer at once.
    fn ask(self: &Arc<Self>, pending: Pending, kind: DialogKind, url: &str, message: String) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = format!("dlg_{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let origin = origin(url);
        let fits = match &kind {
            DialogKind::Alert | DialogKind::Confirm | DialogKind::Permission => Fits::Yes,
            DialogKind::Prompt(_) => Fits::Text,
            DialogKind::Login(_) => Fits::Login,
            DialogKind::Select(menu) => Fits::Choice(menu.choices.len()),
            DialogKind::File { multiple, .. } => Fits::Files { multiple: *multiple },
        };
        let dialog = Dialog { id: id.clone(), origin, message, kind };
        match self.tab().and_then(|tab| tab.asker()) {
            Some(Asker::Local(ticket, output)) => {
                lock(&self.questions).insert(id, Question { asked: Asked::Local(ticket), pending, fits });
                push(&output, Output::Dialog(dialog));
            }
            // Another machine's viewer opens no app here.
            Some(Asker::Stream(stream)) if stream.hears("surface.dialog") && !matches!(pending, Pending::App(_) | Pending::Permission(_)) => {
                lock(&self.questions).insert(id, Question { asked: Asked::Stream(stream.id.clone()), pending, fits });
                stream.dialog(&dialog);
            }
            _ => self.dismissed(pending),
        }
    }

    /// Ends the questions that `gone` names, and tells who was asked.
    fn forget(self: &Arc<Self>, gone: impl Fn(&Pending) -> bool) {
        let gone: Vec<_> = lock(&self.questions).extract_if(|_, question| gone(&question.pending)).collect();
        let Some(tab) = self.tab().filter(|_| !gone.is_empty()) else { return };
        let show = lock(&tab.show);
        for (id, question) in gone {
            match question.asked {
                Asked::Local(ticket) => {
                    if let Some(local) = show.local.as_ref().filter(|local| local.ticket == ticket) {
                        push(&local.output, Output::DialogClosed(id));
                    }
                }
                Asked::Stream(stream) => {
                    if let Some(stream) = show.streams.iter().find(|open| open.id == stream) {
                        stream.dialog_closed(&id);
                    }
                }
            }
        }
    }

    /// Answers what `asked` was asked, once it is gone.
    fn dismiss(&self, asked: &Asked) {
        let gone: Vec<_> = lock(&self.questions).extract_if(|_, question| question.asked == *asked).collect();
        for (_, question) in gone {
            self.dismissed(question.pending);
        }
    }

    fn dismissed(&self, pending: Pending) {
        match pending {
            // A page that asks nobody whether it may be left is left.
            Pending::Script { leaving } => self.page.post("Page.handleJavaScriptDialog", json!({"accept": leaving})),
            Pending::Login(id) => self.page.post("Fetch.continueWithAuth", json!({
                "requestId": id, "authChallengeResponse": {"response": "CancelAuth"},
            })),
            Pending::Permission(request) => self.permitted(&request.world, &request.ids),
            Pending::File { .. } | Pending::Select { .. } | Pending::App(_) => {}
        }
    }

    /// What answers the dialog `id` that `asked` was asked.
    pub(super) fn fits(&self, asked: &Asked, id: &str) -> Option<Fits> {
        lock(&self.questions).get(id).filter(|question| question.asked == *asked).map(|question| question.fits)
    }

    pub(super) async fn answer(self: &Arc<Self>, asked: &Asked, id: &str, given: Given) -> Result<(), Failure> {
        let question = {
            let mut questions = lock(&self.questions);
            if questions.get(id).is_some_and(|question| question.asked == *asked) { questions.remove(id) } else { None }
        };
        let Some(Question { pending, .. }) = question else {
            return Err(Failure::new("not_found", format!("dialog {id} is not open")));
        };
        let (value, files) = match given {
            Given::Answer(value) => (value, None),
            Given::Files(files) => (AnswerValue::Accept, Some(files)),
        };
        let yes = !matches!(value, AnswerValue::Cancel);
        let upload = || Failure::unavailable("the page's file input changed or went away; nothing was uploaded");
        match pending {
            Pending::Script { .. } => {
                let mut params = json!({"accept": yes});
                if let AnswerValue::Text(text) = value {
                    params["promptText"] = text.into();
                }
                self.page.post("Page.handleJavaScriptDialog", params);
            }
            Pending::Login(request) => {
                let response = if let AnswerValue::Login { user, password } = &value {
                    json!({"response": "ProvideCredentials", "username": user, "password": password.as_str()})
                } else {
                    json!({"response": "CancelAuth"})
                };
                self.page.post("Fetch.continueWithAuth", json!({"requestId": request, "authChallengeResponse": response}));
            }
            Pending::Select { context, token } => {
                let AnswerValue::Choice(choice) = value else { return Ok(()) };
                let answer = self.page.call("Runtime.evaluate", json!({
                    "expression": format!("easlHost.choose({token}, {choice})"), "contextId": context, "returnByValue": true, "userGesture": true,
                })).await.ok();
                let chosen = answer.and_then(|answer| serde_json::from_str::<Value>(answer.get()).ok());
                if chosen.is_none_or(|chosen| chosen["result"]["value"] != true) {
                    return Err(Failure::new("invalid_params", format!(
                        "choice {choice} can't be chosen: it is disabled, or the select changed or went away",
                    )));
                }
            }
            Pending::File { node } => match (value, files) {
                (AnswerValue::Paths(paths), _) => {
                    self.page.call("DOM.setFileInputFiles", json!({"files": paths, "backendNodeId": node})).await.map_err(|_| upload())?;
                    self.mark();
                }
                (_, Some(files)) => {
                    let put = self.on_node(node, r#"function (files) {
                      const transfer = new DataTransfer();
                      for (const file of files) {
                        const bytes = Uint8Array.from(atob(file.data), (part) => part.charCodeAt(0));
                        const options = { type: file.type };
                        if (file.modified !== undefined) options.lastModified = file.modified;
                        transfer.items.add(new File([bytes], file.name, options));
                      }
                      this.files = transfer.files;
                      this.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
                      this.dispatchEvent(new Event('change', { bubbles: true }));
                      return true;
                    }"#, vec![files]).await;
                    if put != Some(Value::Bool(true)) {
                        return Err(upload());
                    }
                    self.mark();
                }
                _ => {
                    self.on_node(node, "function () { this.dispatchEvent(new Event('cancel', { bubbles: true })); }", Vec::new()).await;
                }
            },
            Pending::App(url) => {
                if yes && let Some(shared) = self.shared.upgrade() {
                    let _ = shared.ask.try_send(Ask::Open(url));
                }
            }
            Pending::Permission(request) => {
                let _engine = self.profile.engine.lock().await;
                let current = lock(&self.state).theirs.as_deref() == Some(request.world.as_str());
                if current && !self.page.browser().is_over()
                    && let Err(fault) = self.profile.permissions.remember(
                        &self.profile.dir, self.page.browser(), &request.origin, request.kinds, yes,
                    ).await
                    && let Some(tab) = self.tab()
                {
                    tab.notice(&SurfaceNotice { kind: "refused".into(), reason: Some(refusal(fault).message), ..Default::default() });
                }
                self.permitted(&request.world, &request.ids);
            }
        }
        Ok(())
    }

    pub(super) fn go(self: &Arc<Self>, go: Go) {
        match go {
            Go::Stop => {
                self.page.post("Page.stopLoading", json!({}));
                lock(&self.state).navigating = 0;
                self.tell();
            }
            Go::Reload => {
                let went = {
                    let mut state = lock(&self.state);
                    // Someone's Retry is on its way already, and a sign-in code works once.
                    if state.failed.is_some() && state.navigating != 0 {
                        return;
                    }
                    state.goes()
                };
                self.tell();
                self.arrive(went, self.page.send("Page.reload", json!({})), None);
            }
            Go::To(url) => {
                let went = self.going();
                let answer = self.page.send("Page.navigate", json!({"url": url}));
                self.arrive(went, answer, Some(url));
            }
            Go::Back | Go::Forward => {
                let by = if matches!(go, Go::Back) { -1 } else { 1 };
                let live = self.clone();
                smol::spawn(async move { live.step(by).await }).detach();
            }
        }
    }

    /// Goes one step in the page's history, and says to which address.
    async fn step(self: &Arc<Self>, by: isize) -> Option<String> {
        #[derive(Deserialize)]
        struct History {
            #[serde(rename = "currentIndex")]
            at: isize,
            entries: Vec<Entry>,
        }
        #[derive(Deserialize)]
        struct Entry {
            id: i64,
            url: String,
        }
        let went = self.going();
        let answer = self.page.call("Page.getNavigationHistory", json!({})).await.ok();
        let history: Option<History> = answer.and_then(|answer| serde_json::from_str(answer.get()).ok());
        let Some(entry) = history.and_then(|history| history.entries.into_iter().nth(usize::try_from(history.at + by).ok()?)) else {
            self.arrived(went);
            return None;
        };
        self.arrive(went, self.page.send("Page.navigateToHistoryEntry", json!({"entryId": entry.id})), None);
        Some(entry.url)
    }

    fn going(self: &Arc<Self>) -> u64 {
        let went = lock(&self.state).goes();
        self.tell();
        went
    }

    fn arrived(self: &Arc<Self>, went: u64) {
        let mut state = lock(&self.state);
        if state.navigating == went {
            state.navigating = 0;
            drop(state);
            self.tell();
        }
    }

    /// Hears how a navigation went that says so in its reply: only one to an address does. A reload
    /// and a step in the history have an event each.
    fn arrive(self: &Arc<Self>, went: u64, answer: Receiver<Answer>, url: Option<String>) {
        let live = self.clone();
        smol::spawn(async move {
            let answer = answer.recv().await;
            let said = match &answer {
                Ok(Ok(answer)) => serde_json::from_str::<Value>(answer.get()).unwrap_or_default(),
                _ => return live.arrived(went),
            };
            let Some(url) = url else { return };
            if let Some(error) = said["errorText"].as_str().filter(|error| *error != "net::ERR_ABORTED") {
                let why = live.why(&url, error);
                let mut state = lock(&live.state);
                match &mut state.failed {
                    Some(failed) => *failed = Some(why),
                    None => state.refused = Some(why),
                }
                drop(state);
                live.tell();
            }
            live.arrived(went);
        }).detach();
    }

    fn see(self: &Arc<Self>, visible: bool) {
        let window = {
            let mut state = lock(&self.state);
            if state.visible == visible {
                return;
            }
            state.visible = visible;
            state.window
        };
        if let (Some(window), Some(shared)) = (window, self.shared.upgrade()) {
            shared.dress(window);
        }
    }

    fn light(&self, light: bool) {
        if lock(&self.state).told_light.replace(light) != Some(light) {
            let scheme = if light { "light" } else { "dark" };
            self.page.post("Emulation.setEmulatedMedia", json!({"features": [{"name": "prefers-color-scheme", "value": scheme}]}));
        }
    }

    fn lay(&self, size: [f64; 2], density: f64) {
        let size = size.map(|side| side.round().clamp(1., 8192.));
        let pixels = size.map(|side| (side * density).round().max(1.));
        {
            let mut state = lock(&self.state);
            if state.size == size && state.density == density {
                return;
            }
            (state.size, state.density, state.laid) = (size, density, Some(Instant::now()));
            state.pixels = pixels.map(|side| side as u32);
        }
        self.measure();
        let mut cast = lock(&self.cast);
        if cast.now.is_some() {
            self.start_cast(&mut cast);
        }
    }

    /// Tells the browser how large the page is.
    fn measure(&self) {
        let (size, density, pixels) = { let state = lock(&self.state); (state.size, state.density, state.pixels) };
        // The frames of a live page are as large as its view, whatever density it is told.
        self.page.post("Emulation.setVisibleSize", json!({"width": pixels[0], "height": pixels[1]}));
        self.page.post("Emulation.setDeviceMetricsOverride", json!({
            "width": size[0], "height": size[1], "deviceScaleFactor": density, "scale": density, "mobile": false,
            "dontSetVisibleSize": true,
        }));
    }

    /// Shows the page again once its window is back. On a Mac the page has the size of that window at first, and
    /// Chrome draws it at a wrong scale, up to twice as large, until it was told its own size anew.
    async fn returned(self: Arc<Self>, turns: Receiver<Answer>) {
        let soon = Instant::now() + RETURNS;
        let _ = within(RETURNS, turns.recv()).await;
        let density = lock(&self.state).density;
        if density > 0. {
            self.measure();
            let _ = self.eval(World::Ours, None, &drawn_at(density), Run::Copy { awaits: true }, soon).await;
        }
        {
            let mut state = lock(&self.state);
            if !state.returning.as_ref().is_some_and(|last| last.same_channel(&turns)) {
                return;
            }
            state.returning = None;
        }
        let mut cast = lock(&self.cast);
        if cast.now.is_some() {
            self.start_cast(&mut cast);
        }
    }

    fn cast(&self, want: Option<Format>) {
        let mut cast = lock(&self.cast);
        if cast.want == want {
            return;
        }
        cast.want = want;
        cast.now = want;
        self.start_cast(&mut cast);
        if want.is_none() {
            cast.latest = None;
        }
    }

    fn start_cast(&self, cast: &mut Cast) {
        cast.owed.clear();
        cast.fast = 0;
        cast.last = None;
        cast.rests = false;
        self.fresh.wake();
        self.page.post("Page.stopScreencast", json!({}));
        // Without `sendLastFrame`, Chrome drops what it draws while three frames wait to be painted, and the
        // tile stays at the one before if that was the last.
        self.page.post("Page.startScreencast", match cast.now {
            None => return,
            Some(Format::Still) => json!({"format": "png", "sendLastFrame": true}),
            Some(Format::Moving) => json!({"format": "jpeg", "quality": 90, "sendLastFrame": true}),
            Some(Format::Streamed) => json!({"format": "jpeg", "quality": 80, "sendLastFrame": true}),
        });
    }

    fn drew(self: &Arc<Self>, event: Event) {
        #[derive(Deserialize)]
        struct Said {
            #[serde(rename = "sessionId")]
            id: i64,
            metadata: Metadata,
        }
        #[derive(Deserialize)]
        struct Metadata {
            #[serde(rename = "deviceWidth")]
            width: f64,
            #[serde(rename = "deviceHeight")]
            height: f64,
        }
        let Some(Said { id, metadata }) = event.params::<Said>() else { return };
        let (size, density, pixels, returning) = {
            let state = lock(&self.state);
            (state.size, state.density, state.pixels, state.returning.is_some())
        };
        let mut cast = lock(&self.cast);
        // One from before the page was sized anew.
        let old = returning || (metadata.width - f64::from(pixels[0])).abs() > 1. || (metadata.height - f64::from(pixels[1])).abs() > 1.;
        if cast.now.is_none() || old {
            self.page.post("Page.screencastFrameAck", json!({"sessionId": id}));
            return;
        }
        let now = Instant::now();
        let drawn = Drawn { event, number: cast.number + 1, size, density, pixels };
        let rests = std::mem::take(&mut cast.rests);
        if rests && cast.latest.as_ref().is_some_and(|latest| latest.looks_like(&drawn)) {
            self.page.post("Page.screencastFrameAck", json!({"sessionId": id}));
            return;
        }
        let soon = cast.last.is_some_and(|last| now - last < MOVING);
        cast.last = (!rests).then_some(now);
        cast.owed.push(id);
        cast.number += 1;
        if cast.now == Some(Format::Still) && cast.want == Some(Format::Still) {
            cast.fast = if soon && drawn.event.json().len() > LARGE { cast.fast + 1 } else { 0 };
            if cast.fast >= 2 {
                cast.now = Some(Format::Moving);
                self.start_cast(&mut cast);
                cast.last = Some(now);
            }
        }
        cast.latest = Some(Arc::new(drawn));
        self.settle(&mut cast);
        drop(cast);
        self.fresh.wake();
        if let Some(tab) = self.tab() {
            let streams = lock(&tab.show).streams.clone();
            for stream in streams {
                stream.offer(self);
            }
        }
    }

    /// The page may look otherwise from now on, and the browser drop the frame that shows it.
    fn stirs(self: &Arc<Self>) {
        let mut cast = lock(&self.cast);
        cast.acted = Some(Instant::now());
        self.settle(&mut cast);
    }

    fn settle(self: &Arc<Self>, cast: &mut Cast) {
        if !std::mem::replace(&mut cast.settling, true) {
            smol::spawn(self.clone().settled()).detach();
        }
    }

    /// Draws a page once more when it comes to rest: exactly, if it moved, and because Chrome drops the last
    /// frame of some that do, which would show what was before a click for as long as nothing else changes.
    async fn settled(self: Arc<Self>) {
        loop {
            let fresh = self.fresh.listen();
            let due = {
                let mut cast = lock(&self.cast);
                let moved = cast.now != cast.want;
                let used = cast.acted.is_some_and(|acted| acted.elapsed() < USED);
                let quiet = cast.last.map(|last| last + if cast.now == Some(Format::Streamed) { STILL } else { SETTLED });
                let since = cast.rested.max(cast.acted);
                // With no frame since, the page may still be at it.
                let due = if moved || used && cast.last > since { quiet } else { quiet.max(since.map(|since| since + CALM)) };
                let news = moved || used || cast.last > cast.rested;
                let Some(due) = due.filter(|_| news && cast.now.is_some() && !self.is_over()) else {
                    cast.settling = false;
                    return;
                };
                if cast.owed.len() > AHEAD {
                    None
                } else if Instant::now() < due {
                    Some(due)
                } else {
                    cast.now = cast.want;
                    self.start_cast(&mut cast);
                    (cast.rests, cast.rested) = (true, Some(Instant::now()));
                    continue;
                }
            };
            future::or(async { let _ = fresh.recv().await; }, async {
                match due {
                    Some(due) => { Timer::at(due).await; }
                    None => future::pending().await,
                }
            }).await;
        }
    }

    /// The newest frame after number `seen`, which the page may then draw past.
    pub(super) fn frame(&self, seen: u64) -> Option<Arc<Drawn>> {
        let mut cast = lock(&self.cast);
        let frame = cast.latest.clone().filter(|frame| frame.number > seen)?;
        self.take(&mut cast);
        Some(frame)
    }

    /// Has the browser draw on if it stopped because nobody took the page's frames. True: it did, and says
    /// what the page looks like now.
    pub(super) fn goes_on(&self) -> bool {
        let mut cast = lock(&self.cast);
        let stopped = cast.owed.len() > AHEAD;
        if stopped {
            self.take(&mut cast);
        }
        stopped
    }

    fn take(&self, cast: &mut Cast) {
        if cast.owed.len() > AHEAD {
            // It is at rest from now on at the earliest.
            cast.last = Some(Instant::now());
            self.fresh.wake();
        }
        for id in cast.owed.drain(..) {
            self.page.post("Page.screencastFrameAck", json!({"sessionId": id}));
        }
    }

    /// The number of the newest frame.
    pub(super) fn drawn(&self) -> u64 {
        lock(&self.cast).number
    }

    /// Hands the tile the page's frames, each once it has painted the one before.
    async fn paint(&self, output: &Sender<Output>) {
        let mut seen = 0;
        loop {
            let fresh = self.fresh.listen();
            let Some(frame) = self.frame(seen) else {
                if self.is_over() {
                    return future::pending().await;
                }
                let _ = fresh.recv().await;
                continue;
            };
            seen = frame.number;
            let size = frame.size;
            let image = smol::unblock(move || {
                let format = Drawn::format(frame.data()?);
                web_engine::picture(frame.event.json(), format)
            }).await;
            let Some(image) = image else { continue };
            // The tile stretches what it has until the page is as large as its window.
            if lock(&self.state).laid.is_some_and(|laid| laid.elapsed() < RESIZED) && web_engine::bordered(&image)
                && within(REDRAWN, self.newer(seen)).await.is_some()
            {
                continue;
            }
            let (painted, done) = channel::bounded(1);
            if output.send(Output::Picture(Picture { image, size, painted })).await.is_err() {
                return;
            }
            let _ = done.recv().await;
        }
    }

    /// Resolves once there is a frame after number `seen`.
    async fn newer(&self, seen: u64) {
        loop {
            let fresh = self.fresh.listen();
            if lock(&self.cast).latest.as_ref().is_some_and(|frame| frame.number > seen) {
                return;
            }
            let _ = fresh.recv().await;
        }
    }

    /// Hands the page an input event, and returns what tells that it has it.
    pub(super) fn act(self: &Arc<Self>, event: &Value) -> Option<Receiver<Answer>> {
        if acts(event) {
            self.stirs();
        }
        match event["kind"].as_str()? {
            "command" => {
                match event["name"].as_str()? {
                    "back" => self.go(Go::Back),
                    "forward" => self.go(Go::Forward),
                    "reload" => self.go(Go::Reload),
                    "stop" => self.go(Go::Stop),
                    "selectAll" => return Some(self.page.send("Input.dispatchKeyEvent", json!({
                        "type": "rawKeyDown", "code": "KeyA", "key": "a", "windowsVirtualKeyCode": 65, "commands": ["selectAll"],
                        "modifiers": if cfg!(target_os = "macos") { 4 } else { 2 },
                    }))),
                    "paste" => {
                        self.mark();
                        return Some(self.page.send("Input.insertText", json!({"text": event["text"]})));
                    }
                    _ => {}
                }
                None
            }
            "navigate" => {
                self.go(Go::To(verbs::address(event["url"].as_str()?)?));
                None
            }
            "focus" => {
                let window = {
                    let mut state = lock(&self.state);
                    state.focused = event["on"] == true;
                    state.window
                };
                if let (Some(window), Some(shared)) = (window, self.shared.upgrade()) {
                    shared.dress(window);
                }
                None
            }
            // What was composed stays, as on a Mac. Nothing is left of it if it was cancelled.
            "unmark" => {
                let text = std::mem::take(&mut lock(&self.state).composing);
                (!text.is_empty()).then(|| {
                    self.mark();
                    self.page.send("Input.insertText", json!({"text": text}))
                })
            }
            kind => {
                let density = {
                    let mut state = lock(&self.state);
                    if kind == "compose" {
                        state.composing = event["text"].as_str().unwrap_or_default().to_owned();
                    } else if kind == "text" {
                        state.composing.clear();
                    }
                    state.density
                };
                if kind == "key" && closes(event) {
                    return None;
                }
                let (method, mut params) = web_engine::input(event)?;
                for key in ["x", "y", "deltaX", "deltaY"] {
                    if let Some(at) = params[key].as_f64() {
                        params[key] = (at * density).into();
                    }
                }
                // Whichever frame has the focus, and whether or not a field took it.
                if kind == "text" || kind == "key" && event["action"] == "down" {
                    self.mark();
                }
                let answer = self.page.send(method, params);
                if kind == "compose" {
                    let live = self.clone();
                    smol::spawn(async move { live.show_caret().await }).detach();
                }
                Some(answer)
            }
        }
    }

    /// Tells the tile where the caret is, for the window of an input method.
    async fn show_caret(&self) {
        let caret = self.host("caret()").await.and_then(|caret| serde_json::from_value::<[f64; 4]>(caret).ok());
        if let (Some(caret), Some(tab)) = (caret, self.tab())
            && let Some(local) = &lock(&tab.show).local
        {
            push(&local.output, Output::Caret(caret));
        }
    }

    pub(super) async fn selected(&self) -> Option<String> {
        self.host("selected()").await?.as_str().map(str::to_owned)
    }

    /// What runs scripts in `document`, or in whichever one is there.
    async fn world(&self, world: World, document: Option<u64>, deadline: Instant) -> Result<String, Trouble> {
        loop {
            let heard = self.changed.listen();
            {
                let state = lock(&self.state);
                if document.is_some_and(|document| document != state.document) {
                    return Err(Trouble::Changed);
                }
                if let Some(context) = match world { World::Ours => &state.ours, World::Theirs => &state.theirs } {
                    return Ok(context.clone());
                }
            }
            if self.is_over() {
                return Err(Trouble::Changed);
            }
            if !before(deadline, heard.recv()).await {
                return Err(Trouble::Late);
            }
        }
    }

    /// The value of `expression` in the page, as JSON has it. What acts for someone names the
    /// `document` that it acts in: it runs in no other one, and alone counts as the user's own act,
    /// with which a page may open windows.
    async fn eval(&self, world: World, document: Option<u64>, expression: &str, run: Run, deadline: Instant) -> Result<Value, Trouble> {
        #[derive(Deserialize)]
        struct Evaluated {
            result: Remote,
            #[serde(rename = "exceptionDetails")]
            threw: Option<Threw>,
        }
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Remote {
            #[serde(rename = "type")]
            kind: String,
            subtype: Option<String>,
            value: Value,
            #[serde(rename = "objectId")]
            object: Option<String>,
            description: Option<String>,
        }
        #[derive(Deserialize)]
        struct Threw {
            text: String,
            #[serde(rename = "lineNumber")]
            line: i64,
            exception: Option<Remote>,
        }
        let context = self.world(world, document, deadline).await?;
        let (Run::Copy { awaits } | Run::Judge { awaits }) = run;
        let copies = matches!(run, Run::Copy { .. });
        // Even with no time left, the page has one round trip.
        let limit = deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(100);
        let call = async |method: &str, params: Value| -> Result<Evaluated, Trouble> {
            // A page that is closed answers no more.
            let answer = future::or(async { Ok(self.page.send(method, params).recv().await) }, async {
                self.over().await;
                Err(Trouble::Changed)
            });
            let answer = within(limit, answer).await.ok_or(Trouble::Late)??;
            let answer = match answer {
                Ok(Ok(answer)) => answer,
                Ok(Err(Fault::Refused(reason))) if reason.contains("chain is too long") => {
                    return Err(Trouble::Failed(Failure::new("js_error", UNSERIALIZABLE)));
                }
                _ => return Err(Trouble::Changed),
            };
            let done: Evaluated = serde_json::from_str(answer.get()).map_err(|_| Trouble::Changed)?;
            let Some(threw) = done.threw else { return Ok(done) };
            let said = threw.exception.unwrap_or_default();
            if method == "Runtime.callFunctionOn" {
                // It holds itself, and has no end.
                return Err(Trouble::Failed(Failure::new("js_error", UNSERIALIZABLE)));
            }
            // The stack says nothing that a caller could use.
            let message = match (said.description, said.value) {
                (Some(description), _) => description.split("\n    at ").next().unwrap_or_default().to_owned(),
                (None, Value::String(text)) => text,
                (None, Value::Null) => threw.text,
                (None, value) => value.to_string(),
            };
            let line = if awaits || threw.line <= 0 { String::new() } else { format!(" (line {})", threw.line + 1) };
            Err(Trouble::Failed(Failure::new("js_error", message + &line)))
        };
        let done = call("Runtime.evaluate", json!({
            "expression": expression, "uniqueContextId": context, "awaitPromise": awaits, "userGesture": document.is_some(), "objectGroup": "easl",
            "returnByValue": copies,
        })).await?.result;
        if copies {
            return Ok(done.value);
        }
        let value = match (&*done.kind, done.subtype.as_deref(), done.object) {
            ("undefined", ..) | ("object", Some("null"), _) => Value::Null,
            ("function" | "symbol", ..) | ("object", Some("node" | "promise" | "window" | "proxy"), _) => {
                return Err(Trouble::Failed(Failure::new("js_error", UNSERIALIZABLE)));
            }
            ("bigint", ..) => done.description.map_or(Value::Null, |digits| digits.trim_end_matches('n').into()),
            ("object", _, Some(object)) => call("Runtime.callFunctionOn", json!({
                "objectId": object, "functionDeclaration": PLAIN,
                "returnByValue": true,
            })).await?.result.value,
            _ => done.value,
        };
        if done.kind == "object" {
            self.page.post("Runtime.releaseObjectGroup", json!({"objectGroup": "easl"}));
        }
        Ok(value)
    }

    /// `browser.eval`: an expression is awaited; statements run as a program, whose last value it is.
    async fn script(&self, script: &str, document: Option<u64>, deadline: Instant) -> Result<Value, Failure> {
        // Its own lines keep a comment at its end from taking the rest along.
        let body = format!("(async function () {{ return (\n{script}\n); }})");
        self.world(World::Theirs, document, deadline).await?;
        let checked = self.page.call("Runtime.compileScript", json!({"expression": body, "sourceURL": "", "persistScript": false})).await
            .map_err(refusal)?;
        let checked: Value = serde_json::from_str(checked.get()).unwrap_or_default();
        Ok(if checked["exceptionDetails"].is_null() {
            self.eval(World::Theirs, document, &format!("{body}()"), Run::Judge { awaits: true }, deadline).await?
        } else {
            self.eval(World::Theirs, document, script, Run::Judge { awaits: false }, deadline).await?
        })
    }

    /// Calls the helper that agents have in a page.
    async fn agent(&self, call: &str, document: Option<u64>, deadline: Instant) -> Result<Value, Failure> {
        // Only a wait takes its time. The rest is done when the script is, before a page that it had go
        // elsewhere can take the answer along.
        let awaits = call.starts_with("waitFor");
        let asked = verbs::asked(call, awaits);
        for _ in 0..3 {
            let mut done = self.eval(World::Ours, document, &asked, Run::Copy { awaits }, deadline).await?;
            if done["missing"] == true {
                self.eval(World::Ours, document, verbs::AGENT, Run::Copy { awaits: false }, deadline).await?;
                continue;
            }
            let Some(code) = done["code"].as_str() else { return Ok(done["value"].take()) };
            let message = done["message"].as_str().unwrap_or_default();
            return Err(match code {
                "not_found" => Failure::new("not_found", message),
                "invalid_params" => Failure::new("invalid_params", message),
                code => Failure::new("js_error", format!("{code}: {message}")),
            });
        }
        Err(Trouble::Changed.into())
    }

    pub(super) async fn pdf(&self) -> Result<Vec<u8>, Failure> {
        #[derive(Deserialize)]
        struct Printed<'a> {
            #[serde(borrow)]
            data: &'a str,
        }
        let printed = self.page.call("Page.printToPDF", json!({"printBackground": true, "preferCSSPageSize": true}))
            .await.map_err(refusal)?;
        smol::unblock(move || {
            let print: Printed<'_> = serde_json::from_str(printed.get()).ok()?;
            STANDARD.decode(print.data).ok().filter(|bytes| bytes.starts_with(b"%PDF-"))
        }).await.ok_or_else(|| Failure::unavailable("The browser did not give a PDF."))
    }

    /// The page as it shows now, one pixel to a CSS pixel.
    async fn screenshot(&self, deadline: Instant) -> Result<Value, Failure> {
        #[derive(Deserialize)]
        struct Shot {
            data: String,
        }
        // The part of the document that shows: without a clip the browser sizes the page anew for the
        // picture, and waits for a frame of that size which a page that is cast never draws.
        let ([w, h], density) = self.size();
        let limit = deadline.saturating_duration_since(Instant::now());
        let at = self.page.call("Page.getLayoutMetrics", json!({})).await.map_err(refusal)?;
        let at: Value = serde_json::from_str(at.get()).unwrap_or_default();
        let at = |axis: &str| at["cssVisualViewport"][axis].as_f64().unwrap_or(0.);
        let clip = json!({"x": at("pageX"), "y": at("pageY"), "width": w, "height": h, "scale": 1. / density});
        let shot = self.page.send("Page.captureScreenshot", json!({"format": "png", "clip": clip}));
        let answer = within(limit, shot.recv()).await
            .ok_or_else(|| Failure::new("timeout", "timed out waiting for the screenshot"))?
            .map_err(|_| Failure::unavailable("the page ended"))?
            .map_err(refusal)?;
        let Shot { data } = serde_json::from_str(answer.get()).map_err(|_| Failure::unavailable("the browser gave no screenshot"))?;
        // Its size is in the first bytes of the file: the browser may round it otherwise than here.
        let head = STANDARD.decode(data.get(..32).unwrap_or_default()).unwrap_or_default();
        let side = |at: usize| head.get(at..at + 4).map(|bytes| u32::from_be_bytes(bytes.try_into().unwrap()));
        let (Some(width), Some(height)) = (side(16), side(20)) else {
            return Err(Failure::unavailable("the browser gave no screenshot"));
        };
        Ok(json!({"png_base64": data, "width": width, "height": height}))
    }
}

/// A script that ends once the page has drawn at `density`.
fn drawn_at(density: f64) -> String {
    format!("new Promise((done) => {{
  let left = 2;
  const look = () => Math.abs(devicePixelRatio - {density}) < 0.001 && !left-- ? done() : requestAnimationFrame(look);
  look();
}})")
}

/// A copy of a script's result that keeps its dates, as milliseconds.
const PLAIN: &str = "function () {
  const plain = (value) => value instanceof Date ? value.getTime() : Array.isArray(value) ? value.map(plain)
    : value !== null && typeof value === 'object' && Object.getPrototypeOf(value) === Object.prototype
      ? Object.fromEntries(Object.entries(value).map(([key, value]) => [key, plain(value)])) : value;
  return plain(this);
}";
const UNSERIALIZABLE: &str = "the script's result can't be serialized: return JSON-like values, not DOM nodes or functions (a promise is \
     awaited only when the script is one expression)";

/// The site of `url`, as a dialog names it.
fn origin(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.split(':').next().unwrap_or_default().to_owned() };
    let place = rest.split(['/', '?', '#']).next().unwrap_or_default();
    format!("{scheme}://{}", place.rsplit('@').next().unwrap_or_default())
}

/// The host and the port that `url` names.
pub(super) fn server_of(url: &str) -> &str {
    let place = url.split("//").nth(1).and_then(|rest| rest.split(['/', '?', '#']).next()).unwrap_or_default();
    place.rsplit('@').next().unwrap_or_default()
}

/// The browser's name for why a page did not load, in a few words.
fn failure_words(code: &str) -> String {
    let code = code.trim().trim_start_matches("net::").trim_start_matches("ERR_");
    match code {
        "" => "failed to load".into(),
        "CONNECTION_REFUSED" | "ADDRESS_UNREACHABLE" => "connection refused".into(),
        "CONNECTION_RESET" | "CONNECTION_CLOSED" | "EMPTY_RESPONSE" => "connection lost".into(),
        "CONNECTION_TIMED_OUT" | "TIMED_OUT" => "timed out".into(),
        "NAME_NOT_RESOLVED" | "DNS_PROBE_FINISHED_NXDOMAIN" => "server not found".into(),
        "INTERNET_DISCONNECTED" => "offline".into(),
        "FILE_NOT_FOUND" => "file not found".into(),
        // Only this app blocks a page, and only for this.
        "BLOCKED_BY_CLIENT" => ELSEWHERE.into(),
        _ if code.starts_with("CERT_") || code.starts_with("SSL_") => "secure connection failed".into(),
        _ => code.replace('_', " ").to_lowercase(),
    }
}

#[cfg(test)]
#[path = "browser_host_tests.rs"]
pub(super) mod tests;
