use super::{Availability, ChromeTextSize, Viewer, center, connect::{self, HostKey}, note_editor::Texts, short_line};
use super::attention::{self, Item, Landing};
use super::canvas_edit::Edits;
use super::agent_calls::Places;
use super::browser_host::BrowserHost;
use super::fit::Shows;
use super::app_menu::Asked;
use super::icons;
use super::menu::{Anchor, Menu, Rows};
use super::shortcuts_config::Action;
use super::style::{control, icon_button};
use super::notifications;
use super::terminal_view::Screens;
use crate::answering::{Answering, Draft, PasteTarget, Pasted};
use crate::clipboard;
use crate::palette::{HIGHLIGHT, INK, MUTED, RAISED, rgb};
use easl_desktop::{Answers, AttentionLifecycle, BoardTarget, BoardUpdate, Camera, Edit, Follower, Frame, Host, Link, OpenBoard, Opened, Scene, TransportError, WorkItem, Worktree, follow_board_attention};
use gpui::{
    Bounds, Context, Div, Keystroke, MouseButton, MouseDownEvent, Pixels, ScrollHandle, Size, Task, Window, div,
    prelude::*, px,
};
use serde::{Deserialize, Serialize};
use std::{cell::Cell, collections::HashMap, fs, io::Read, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::Duration};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct BoardKey {
    link: Link,
    board: String,
}

impl BoardKey {
    pub(super) fn new(link: Link, board: String) -> Self {
        Self { link, board }
    }

    pub(super) fn link(&self) -> &Link {
        &self.link
    }

    pub(super) fn board(&self) -> &str {
        &self.board
    }

    // A stable filename, not Rust's version-dependent Hash. Never serialize relay arguments:
    // a custom relay can carry credentials in its command line.
    pub(super) fn viewport_id(&self) -> u64 {
        let mut hash = 0xcbf29ce484222325_u64;
        let mut add = |bytes: &[u8]| {
            for byte in (bytes.len() as u64).to_le_bytes().into_iter().chain(bytes.iter().copied()) {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
            }
        };
        match &self.link {
            #[cfg(unix)]
            Link::Socket(socket) => {
                add(b"socket");
                add(socket.as_os_str().as_encoded_bytes());
            }
            Link::Relay(relay) => {
                if let Some((target, socket)) = relay.ssh_endpoint() {
                    add(b"ssh");
                    add(target.as_bytes());
                    add(socket.as_bytes());
                } else {
                    add(b"relay");
                    add(relay.program().as_bytes());
                    for arg in relay.args() {
                        add(arg.as_bytes());
                    }
                }
            }
        }
        add(self.board.as_bytes());
        hash
    }
}

struct Tab {
    key: BoardKey,
    host: Option<HostKey>,
    title: String,
    /// The worktree of its repository that the user opened the board from.
    worktree: Option<Worktree>,
    explicit: bool,
    attention: TabAttention,
    scope: Arc<Mutex<TabScope>>,
    watch: Option<Task<()>>,
    last: Option<Item>,
}

impl Tab {
    fn new(key: BoardKey, host: Option<HostKey>, title: String, explicit: bool) -> Self {
        Self { key, host, title, worktree: None, explicit, attention: TabAttention::default(), scope: Arc::default(), watch: None, last: None }
    }

    fn listed(&self) -> BoardTarget {
        BoardTarget::Listed(OpenBoard { id: self.key.board.clone(), title: self.title.clone(), root: None, objects: None })
    }

    fn unavailable(&mut self, closed: bool) {
        if closed {
            self.scope.lock().unwrap().close();
        }
        self.attention.unavailable(closed);
    }
}

#[derive(Default)]
struct TabScope {
    generation: u64,
    opening: Opening,
}

#[derive(Default, PartialEq, Eq)]
enum Opening {
    #[default]
    Unknown,
    Live(Option<String>),
    Closed,
}

impl TabScope {
    fn open(&mut self, token: Option<&str>) {
        if !matches!(&self.opening, Opening::Live(known) if known.as_deref() == token) {
            self.generation += 1;
            self.opening = Opening::Live(token.map(str::to_owned));
        }
    }

    fn close(&mut self) {
        if self.opening != Opening::Closed {
            self.generation += 1;
            self.opening = Opening::Closed;
        }
    }

    fn observe(&mut self, lifecycle: AttentionLifecycle<'_>) {
        match lifecycle {
            AttentionLifecycle::Closed => self.close(),
            AttentionLifecycle::Opened => {
                self.generation += 1;
                self.opening = Opening::Live(None);
            }
            AttentionLifecycle::SnapshotOpening(token) => self.open(token),
        }
    }

    fn accepts(&self, generation: u64, opening: Option<&str>) -> bool {
        // After a lifecycle change, only a host token can identify a candidate's opening.
        self.opening != Opening::Closed
            && (self.generation == generation
                || matches!(&self.opening, Opening::Live(Some(known)) if Some(known.as_str()) == opening))
    }
}

struct PendingLanding {
    from: BoardKey,
    key: BoardKey,
    generation: u64,
    intent: Landing,
    target: BoardTarget,
    live: Follower,
    receive: smol::channel::Receiver<BoardUpdate>,
    host: Host,
    answers: Answers,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum AttentionStatus {
    #[default]
    Unavailable,
    Live,
    Closed,
}

#[derive(Clone, Default, PartialEq)]
struct TabAttention {
    items: Arc<[Item]>,
    /// The board's terminals, also while it is in the background and the viewer has no scene of it.
    places: Arc<Places>,
    /// The agents in its terminals.
    agents: Arc<[Arc<WorkItem>]>,
    status: AttentionStatus,
}

/// A tab's board, as the host's calls see it.
pub(super) struct OpenTab<'a> {
    pub(super) key: &'a BoardKey,
    pub(super) shown: bool,
    /// The host has it open and the link to it is up.
    pub(super) live: bool,
    pub(super) places: &'a Places,
}

pub(super) struct TabWork<'a> {
    pub(super) key: &'a BoardKey,
    pub(super) title: &'a str,
    pub(super) shown: bool,
    pub(super) items: &'a Arc<[Item]>,
    pub(super) agents: &'a Arc<[Arc<WorkItem>]>,
}

impl TabAttention {
    fn live(scene: &Scene, old: &Self) -> Self {
        Self {
            items: attention::items(scene).into(),
            places: Places::of(&old.places, &scene.merged, scene.terminal_home.as_deref(), || scene.on_board()),
            agents: attention::agents(scene.on_board(), &old.agents),
            status: AttentionStatus::Live,
        }
    }

    fn needs(&self) -> Option<&[Item]> {
        (self.status == AttentionStatus::Live).then_some(&self.items)
    }

    fn unavailable(&mut self, closed: bool) {
        if closed {
            self.status = AttentionStatus::Closed;
            self.items = Arc::default();
            self.agents = Arc::default();
        } else if self.status != AttentionStatus::Closed {
            self.status = AttentionStatus::Unavailable;
        }
    }

    fn update(&mut self, update: BoardUpdate) -> bool {
        match update {
            BoardUpdate::AttentionSample(snapshot) if !snapshot.closed => {
                self.places = Places::of(
                    &self.places, &snapshot.merged, snapshot.terminal_home.as_deref(), || snapshot.objects.iter(),
                );
                let agents = attention::agents(&snapshot.objects, &self.agents);
                if agents != self.agents {
                    self.agents = agents;
                }
                let items = attention::snapshot_items(snapshot);
                if &*self.items != items.as_slice() {
                    self.items = items.into();
                }
                self.status = AttentionStatus::Live;
            }
            BoardUpdate::Revalidated => self.status = AttentionStatus::Live,
            BoardUpdate::AttentionSample(_) | BoardUpdate::Closed => self.unavailable(true),
            BoardUpdate::Unavailable(err) => self.unavailable(board_missing(&err)),
            _ => return false,
        }
        true
    }
}

fn board_missing(error: &TransportError) -> bool {
    matches!(error, TransportError::Server { code, .. } if code == "not_found")
}

enum NotificationUpdate {
    Sample(notifications::Sample, bool),
    Forget,
}

async fn watch_board_attention(
    key: &BoardKey, scope: &Mutex<TabScope>, notify: bool, pages: Option<BrowserHost>,
    send: smol::channel::Sender<(TabAttention, Option<NotificationUpdate>)>,
) {
    let (snapshot, updates) = smol::channel::bounded(1);
    let publish = async {
        let mut summary = TabAttention::default();
        let mut published = None;
        let mut continued = false;
        while let Ok(update) = updates.recv().await {
            if let (Some(pages), BoardUpdate::AttentionSample(sample)) = (&pages, &update) && !sample.closed {
                pages.sync(key, &sample.objects, false);
            }
            let notice = if notify {
                match &update {
                    BoardUpdate::AttentionSample(sample) if !sample.closed => Some(NotificationUpdate::Sample(
                        notifications::Sample::new(&sample.root, sample.opening.as_deref(), &sample.objects),
                        std::mem::replace(&mut continued, true),
                    )),
                    BoardUpdate::AttentionSample(_) | BoardUpdate::Closed | BoardUpdate::Unavailable(_) => {
                        continued = false;
                        Some(NotificationUpdate::Forget)
                    }
                    _ => None,
                }
            } else {
                None
            };
            if summary.update(update) && (notice.is_some() || published.as_ref() != Some(&summary)) {
                if send.send((summary.clone(), notice)).await.is_err() { break }
                published = Some(summary.clone());
            }
        }
    };
    let observe = |lifecycle: AttentionLifecycle<'_>| scope.lock().unwrap().observe(lifecycle);
    smol::future::or(send.closed(), async {
        let _ = smol::future::zip(
            follow_board_attention(&key.link, &key.board, snapshot, &observe), publish,
        ).await;
    }).await;
}

/// A view that the viewer chose, and nobody has moved since.
#[derive(Clone, Copy)]
struct Fitted {
    shows: Shows,
    view: SavedViewport,
    /// Size reported at the last paint, with the parts reserved by mods.
    rendered: Option<FitRoom>,
    /// The viewport used before the first paint.
    chosen: Frame,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct FitRoom {
    pub window: gpui::Size<gpui::Pixels>,
    pub mod_docks: [bool; 5],
}

struct Parked {
    camera: Option<Camera>,
    fitted: Option<Fitted>,
    drafts: HashMap<String, Draft>,
    texts: Texts,
    screens: Screens,
}

struct DrainingBoard {
    key: BoardKey,
    scene: Scene,
    edits: Edits,
    host: Host,
    follower: Follower,
    updates: Task<()>,
}

impl DrainingBoard {
    fn update(&mut self, update: BoardUpdate) -> bool {
        let reason = match update {
            BoardUpdate::Sample(scene) if !scene.closed && scene.epoch == self.scene.epoch => {
                self.edits.install(&scene);
                self.scene = scene;
                // What was typed in a new note waits for its revision.
                return self.edits.busy() || self.send_next() || self.edits.texts.saving();
            }
            BoardUpdate::Sample(_) | BoardUpdate::Closed => "Board closed or reopened",
            BoardUpdate::Unavailable(_) => "Board unavailable",
            BoardUpdate::Ended(_) => "Disconnected",
            BoardUpdate::Edited { epoch, result } if epoch == self.scene.epoch => {
                if let Some(edit) = self.edits.goes_on(&result, &self.scene) {
                    return self.send(edit);
                }
                let disconnected = matches!(result, Err(TransportError::Unconfirmed | TransportError::Unsent));
                self.edits.finish(result);
                if !disconnected {
                    return self.send_next() || self.edits.texts.saving();
                }
                "Disconnected"
            }
            _ => return true,
        };
        self.edits.reset(reason);
        false
    }

    /// Sends the next edit that waits. Returns whether there was one.
    fn send_next(&mut self) -> bool {
        self.edits.next_queued_edit(&self.scene).is_some_and(|edit| self.send(edit))
    }

    fn send(&mut self, edit: Edit) -> bool {
        if let Err(error) = self.host.edit(edit) {
            self.edits.finish(Err(error));
            self.edits.reset("Disconnected");
            return false;
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct SavedViewport {
    zoom: f64,
    offset: [f64; 2],
}

impl SavedViewport {
    fn of(camera: Camera) -> Self {
        Self { zoom: camera.zoom(), offset: camera.offset }
    }

    fn valid(self) -> bool {
        self.zoom.is_finite() && self.zoom > 0. && self.zoom <= 4.
            && self.offset.into_iter().all(f64::is_finite)
    }

    fn restore(self, camera: &mut Camera, [x, y]: [f64; 2]) {
        camera.zoom_to(self.zoom, [0., 0.]);
        let ratio = camera.zoom() / self.zoom;
        camera.offset = if ratio == 1. {
            self.offset
        } else {
            [x + (self.offset[0] - x) * ratio, y + (self.offset[1] - y) * ratio]
        };
    }
}

struct Viewport {
    id: u64,
    last: SavedViewport,
}

const SESSION: &str = "session.json";
const SESSION_BYTES: u64 = 256 * 1024;

/// What is open, for the next bare launch. A custom relay keeps only that it was one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Session {
    host: HostKey,
    tabs: Vec<SavedTab>,
    active: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SavedTab {
    host: HostKey,
    board: String,
    title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree: Option<Worktree>,
}

/// The host and the tabs of the last session, and where its board was.
pub(super) struct Last {
    host: HostKey,
    tabs: Vec<(BoardKey, SavedTab)>,
    active: Option<usize>,
    view: Option<(u64, SavedViewport)>,
}

impl Last {
    /// Reads what the last session left in `dir`, blocking.
    pub(super) fn read(dir: &Path) -> Option<Self> {
        let mut bytes = Vec::new();
        fs::File::open(dir.join(SESSION)).ok()?.take(SESSION_BYTES).read_to_end(&mut bytes).ok()?;
        let Session { host, tabs: saved, active: last } = serde_json::from_slice(&bytes).ok()?;
        let (mut tabs, mut active) = (Vec::with_capacity(saved.len()), None);
        for (index, tab) in saved.into_iter().enumerate() {
            let Ok(link) = tab.host.build("") else { continue };
            if last == Some(index) {
                active = Some(tabs.len());
            }
            tabs.push((BoardKey::new(link, tab.board.clone()), tab));
        }
        let view = active.and_then(|index| {
            let id = tabs[index].0.viewport_id();
            Some((id, read_viewport(&viewport_path(&dir.join(VIEWPORTS), id))?))
        });
        Some(Self { host, tabs, active, view })
    }

    pub(super) fn host(&self) -> &HostKey {
        &self.host
    }
}

const VIEWPORTS: &str = "viewports";

enum Write {
    Viewport(u64, SavedViewport),
    Session(Session),
}

struct ViewportStore {
    dir: PathBuf,
    send: smol::channel::Sender<Write>,
    worker: smol::Task<()>,
}

fn viewport_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id:016x}.json"))
}

fn read_viewport(path: &Path) -> Option<SavedViewport> {
    let mut bytes = Vec::new();
    fs::File::open(path).ok()?.take(4096).read_to_end(&mut bytes).ok()?;
    let saved: SavedViewport = serde_json::from_slice(&bytes).ok()?;
    saved.valid().then_some(saved)
}

#[derive(Default)]
struct Pending {
    viewports: HashMap<u64, SavedViewport>,
    session: Option<Session>,
}

impl Pending {
    fn add(&mut self, write: Write) {
        match write {
            Write::Viewport(id, camera) => drop(self.viewports.insert(id, camera)),
            Write::Session(session) => self.session = Some(session),
        }
    }

    fn write(self, dir: &Path) -> std::io::Result<()> {
        if !self.viewports.is_empty() {
            write_viewports(&dir.join(VIEWPORTS), self.viewports)?;
        }
        if let Some(session) = self.session {
            fs::create_dir_all(dir)?;
            connect::atomic_private_write(&dir.join(SESSION), dir, &serde_json::to_vec(&session)?)?;
        }
        Ok(())
    }
}

fn write_viewports(dir: &Path, pending: HashMap<u64, SavedViewport>) -> std::io::Result<()> {
    let mut directories = fs::DirBuilder::new();
    directories.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directories.mode(0o700);
    }
    directories.create(dir)?;
    for (id, saved) in pending {
        let bytes = serde_json::to_vec(&saved)?;
        connect::atomic_private_write(&viewport_path(dir, id), dir, &bytes)?;
    }
    Ok(())
}

impl ViewportStore {
    fn new(dir: PathBuf) -> Self {
        let (send, receive) = smol::channel::unbounded();
        let mut path = dir.clone();
        let worker = smol::spawn(async move {
            while let Ok(first) = receive.recv().await {
                // No timer when nobody is moving; at most one write per board in a burst.
                smol::Timer::after(Duration::from_millis(300)).await;
                let mut pending = Pending::default();
                pending.add(first);
                while let Ok(write) = receive.try_recv() {
                    pending.add(write);
                }
                path = smol::unblock(move || {
                    if let Err(error) = pending.write(&path) {
                        eprintln!("Couldn't save board view: {error}");
                    }
                    path
                }).await;
            }
        });
        Self { dir, send, worker }
    }

    async fn stop(self) {
        drop(self.send);
        self.worker.await;
    }
}

pub(super) struct BoardTabs {
    tabs: Vec<Tab>,
    active: Option<usize>,
    /// The tab that was asked for last while the view was on its way to another.
    asked: Option<BoardKey>,
    scroll: ScrollHandle,
    compact_layout: Cell<Option<(Pixels, ChromeTextSize)>>,
    parked: HashMap<BoardKey, Parked>,
    draining: HashMap<u64, DrainingBoard>,
    pub(super) connect_switch: bool,
    fitted: Option<Fitted>,
    viewport: Option<Viewport>,
    store: Option<ViewportStore>,
    /// The session as last sent to `store`.
    saved: Option<Session>,
    /// The host of the last session has not answered yet, or has closed the boards tried so far.
    pub(super) reopening: bool,
    /// Every board that the host has open gets a tab, once one shows.
    pub(super) opens_all: bool,
    /// Where the board that opens next was.
    first_view: Option<(u64, SavedViewport)>,
    failures: u32,
    retry: Option<Task<()>>,
    pub(super) landing: Option<Task<()>>,
    /// What the folder that the user opened is of the board that comes up next.
    pub(super) visit: Option<Opened>,
}

impl BoardTabs {
    pub(super) fn new(dir: Option<&Path>) -> Self {
        Self {
            tabs: Vec::new(),
            active: None,
            asked: None,
            scroll: ScrollHandle::new(),
            compact_layout: Cell::default(),
            parked: HashMap::new(),
            draining: HashMap::new(),
            connect_switch: false,
            fitted: None,
            viewport: None,
            store: dir.map(|dir| ViewportStore::new(dir.to_owned())),
            saved: None,
            reopening: false,
            opens_all: false,
            first_view: None,
            failures: 0,
            retry: None,
            landing: None,
            visit: None,
        }
    }

    /// The worktree that the user opened the board from, where its new terminals start and what a
    /// review shows, unless it is gone: a branch that is merged leaves its board behind.
    pub(super) fn worktree(&mut self) -> Option<&Worktree> {
        let tab = &mut self.tabs[self.active?];
        if !matches!(tab.key.link, Link::Relay(_)) {
            tab.worktree.take_if(|worktree| !Path::new(&worktree.path).is_dir());
        }
        tab.worktree.as_ref()
    }

    fn activate(&mut self, key: BoardKey, host: Option<HostKey>, title: String, explicit: bool) -> Option<Parked> {
        let parked = self.parked.remove(&key);
        let index = if let Some(index) = self.tabs.iter().position(|tab| tab.key == key) {
            let tab = &mut self.tabs[index];
            // A background task may still have a sample in flight from before activation.
            if tab.watch.take().is_some() {
                tab.scope = Arc::default();
            }
            tab.host = host;
            tab.title = title;
            tab.explicit = explicit;
            index
        } else {
            self.tabs.push(Tab::new(key, host, title, explicit));
            self.tabs.len() - 1
        };
        self.active = Some(index);
        self.scroll.scroll_to_item(index);
        parked
    }

    /// Puts back the tabs of the `last` session, and returns the board to open.
    pub(super) fn reopen(&mut self, last: Last) -> BoardTarget {
        self.tabs = last.tabs.into_iter().map(|(key, SavedTab { host, title, worktree, .. })| Tab {
            worktree, ..Tab::new(key, Some(host), title, false)
        }).collect();
        self.active = last.active;
        self.first_view = last.view;
        self.reopening = true;
        self.active.map_or(BoardTarget::Discover, |index| self.tabs[index].listed())
    }

    /// The board to open on the last session's host, once `link` reaches it after all.
    pub(super) fn reopened_on(&self, link: &Link) -> Option<BoardTarget> {
        let tab = self.tabs.get(self.active?).filter(|tab| self.reopening && &tab.key.link == link)?;
        Some(tab.listed())
    }

    /// Whether the host of the last session just failed its first link.
    pub(super) fn reopening_failed(&self) -> bool {
        self.reopening && self.failures == 0
    }

    /// Saves the open tabs, with the one at `shown` to come back to.
    fn save_session(&mut self, host: Option<&HostKey>, shown: Option<usize>) {
        let (Some(store), Some(host)) = (&self.store, host) else { return };
        let (mut tabs, mut active) = (Vec::with_capacity(self.tabs.len()), None);
        for (index, tab) in self.tabs.iter().enumerate() {
            // Neither a relay given on the command line nor one entered can be run again.
            let Some(host) = tab.host.as_ref().filter(|host| **host != HostKey::Relay) else { continue };
            if shown == Some(index) {
                active = Some(tabs.len());
            }
            tabs.push(SavedTab {
                host: host.clone(), board: tab.key.board.clone(), title: tab.title.clone(), worktree: tab.worktree.clone(),
            });
        }
        let session = Session { host: host.clone(), tabs, active };
        if self.saved.as_ref() != Some(&session) {
            let _ = store.send.try_send(Write::Session(session.clone()));
            self.saved = Some(session);
        }
    }

    // Adjacent tabs take over if the active one closes. Removing a background tab never changes
    // the current board, even when its position in the strip shifts.
    fn remove(&mut self, index: usize) -> Option<usize> {
        self.tabs.remove(index);
        match self.active {
            Some(active) if active == index => {
                self.active = None;
                (!self.tabs.is_empty()).then(|| index.min(self.tabs.len() - 1))
            }
            Some(active) if active > index => {
                self.active = Some(active - 1);
                None
            }
            _ => None,
        }
    }

    pub(super) fn active_key(&self) -> Option<&BoardKey> {
        self.active.map(|index| &self.tabs[index].key)
    }

    pub(super) fn open_tabs(&self) -> impl Iterator<Item = OpenTab<'_>> {
        self.tabs.iter().enumerate().map(|(index, tab)| OpenTab {
            key: &tab.key,
            shown: self.active == Some(index),
            live: tab.attention.status == AttentionStatus::Live,
            places: &tab.attention.places,
        })
    }

    /// Reads where the board `key`, which opens next, was the last time that the app ran, unless that is known.
    fn read_view(&self, key: &BoardKey) -> Option<impl Future<Output = Option<(u64, SavedViewport)>> + use<>> {
        let store = self.store.as_ref().filter(|_| self.parked_camera(key).is_none())?;
        let id = key.viewport_id();
        let path = viewport_path(&store.dir.join(VIEWPORTS), id);
        self.first_view.is_none_or(|(known, _)| known != id)
            .then(|| smol::unblock(move || Some((id, read_viewport(&path)?))))
    }

    /// Where the user left a board that is in the background.
    pub(super) fn parked_camera(&self, key: &BoardKey) -> Option<Camera> {
        self.parked.get(key)?.camera
    }

    /// What the work panel shows of each open tab: whether it is the one shown, what needs the user
    /// there, and its agents.
    pub(super) fn work(&self) -> impl Iterator<Item = TabWork<'_>> {
        self.tabs.iter().enumerate().map(|(index, tab)| TabWork {
            key: &tab.key,
            title: &tab.title,
            shown: self.active == Some(index),
            items: &tab.attention.items,
            agents: &tab.attention.agents,
        })
    }

    pub(super) fn active_attention(&self) -> &[Item] {
        self.active.and_then(|index| self.tabs[index].attention.needs()).unwrap_or_default()
    }

    pub(super) fn install_attention(&mut self, scene: &Scene) {
        if let Some(index) = self.active {
            let tab = &mut self.tabs[index];
            if scene.closed {
                tab.unavailable(true);
            } else {
                tab.scope.lock().unwrap().open(scene.opening.as_deref());
                tab.attention = TabAttention::live(scene, &tab.attention);
            }
        }
    }

    pub(super) fn lose_attention(&mut self, closed: bool) {
        if let Some(index) = self.active {
            self.tabs[index].unavailable(closed);
        }
    }

    pub(super) fn revalidate_attention(&mut self) {
        if let Some(index) = self.active {
            self.tabs[index].attention.status = AttentionStatus::Live;
        }
    }

    /// Whether the board has a tab, and the host did not close it.
    pub(super) fn holds(&self, link: &Link, board: &str) -> bool {
        self.tabs.iter().any(|tab| {
            tab.key.link == *link && tab.key.board == board && tab.scope.lock().unwrap().opening != Opening::Closed
        })
    }

    pub(super) fn has_history_board(&self, key: &BoardKey) -> bool {
        self.holds(&key.link, &key.board)
    }

    pub(super) fn visited(&mut self, item: Item) {
        if let Some(index) = self.active {
            self.tabs[index].last = Some(item);
        }
    }

    pub(super) fn next_attention(&self, selected: Option<&str>) -> Option<(BoardKey, Item)> {
        let first = |tab: &Tab| Some((tab.key.clone(), tab.attention.needs()?.first()?.clone()));
        let Some(index) = self.active else { return self.tabs.iter().find_map(first) };
        let here = &self.tabs[index];
        let last = here.last.as_ref().filter(|item| Some(item.id()) == selected);
        let next = self.active_attention().iter().find(|item| last.is_none_or(|last| item.follows(last)));
        next.map(|item| (here.key.clone(), item.clone()))
            .or_else(|| self.tabs[index + 1..].iter().chain(&self.tabs[..index]).find_map(first))
            .or_else(|| first(here))
    }

    pub(super) fn settle_cut(
        &mut self,
        answering: &mut Answering,
        key: Option<&BoardKey>,
        target: PasteTarget,
        refused: Option<Pasted>,
    ) -> bool {
        if let Some(key) = key {
            if let Some(entry) = self.parked.get_mut(key) {
                Answering::settle_parked_cut(&mut entry.drafts, target, refused);
                return false;
            }
            if self.active_key() != Some(key) {
                return false;
            }
        }
        answering.paste(target, refused)
    }

    pub(super) fn clamp_cameras(&mut self, anchor: [f64; 2]) {
        for entry in self.parked.values_mut() {
            if let Some(camera) = &mut entry.camera {
                camera.set_expanded_zoom(false, anchor);
            }
        }
    }

    pub(super) fn reconnecting(&self) -> bool {
        self.failures != 0
    }

    pub(super) fn cancel_retry(&mut self) {
        self.retry = None;
    }

    pub(super) fn retry_succeeded(&mut self) {
        self.cancel_retry();
        self.failures = 0;
    }

    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        self.cancel_retry();
        self.landing = None;
        for tab in &mut self.tabs {
            tab.watch = None;
        }
        let draining = std::mem::take(&mut self.draining);
        let stopped: Vec<_> = draining.into_values().map(|mut board| {
            let texts = board.edits.write_last(board.follower.link().clone(), &board.scene);
            board.edits.reset("Window closed");
            if let Some(notice) = board.edits.footer_notice() {
                eprintln!("{notice}");
            }
            drop(board.updates);
            (texts, board.follower.stopped())
        }).collect();
        let store = self.store.take();
        async move {
            for (texts, link) in stopped {
                if let Some(texts) = texts {
                    texts.await;
                }
                link.await;
            }
            if let Some(store) = store {
                store.stop().await;
            }
        }
    }
}

fn retry_delay(failures: u32) -> Duration {
    Duration::from_secs((1_u64 << failures.min(5)).min(30))
}

fn tab_shortcut(key: &Keystroke) -> Option<usize> {
    let m = key.modifiers;
    if m.control == m.platform || m.shift || m.alt || m.function {
        return None;
    }
    match key.key.as_bytes() {
        [digit @ b'1'..=b'9'] => Some(usize::from(*digit - b'1')),
        _ => None,
    }
}

impl Viewer {
    pub(super) fn tab_strip(&self, compact: bool, width: Pixels, cx: &Context<Self>) -> Div {
        let chrome = self.chrome_text();
        let layout = compact.then_some((width, chrome));
        if self.board_tabs.compact_layout.replace(layout) != layout
            && compact
            && let Some(index) = self.board_tabs.active
        {
            self.board_tabs.scroll.scroll_to_item(index);
        }
        div().flex().min_w_0().max_w(gpui::relative(0.64)).items_center().gap(px(2.))
            .when(compact, |strip| strip.flex_1().max_w_full())
            .child(div().id("board-tabs").flex().min_w_0().items_center().gap(px(2.)).overflow_x_scroll()
                .when(compact && !self.board_tabs.tabs.is_empty(), |strip| strip.flex_1())
                .track_scroll(&self.board_tabs.scroll)
                .children(self.board_tabs.tabs.iter().enumerate().map(|(index, tab)| {
                    let active = self.board_tabs.active == Some(index);
                    let needs = tab.attention.needs().filter(|items| !items.is_empty());
                    let key = (index < 9).then(|| if cfg!(target_os = "macos") { format!("⌘{}", index + 1) } else { format!("Ctrl+{}", index + 1) }.into());
                    let worktree = tab.worktree.as_ref();
                    let tip = worktree.map_or_else(|| tab.title.clone(), |worktree| {
                        format!("{} · {}", worktree.path, worktree.branch.as_deref().unwrap_or("detached HEAD"))
                    });
                    self.bar_tip(div().id(("board-tab", index)), tip, key).group("board-tab").relative()
                        .flex_none().max_w(chrome.px(if worktree.is_some() { 260. } else { 180. })).h(chrome.px(24.)).px_2().gap(px(6.)).rounded(control())
                        .when(compact, |tab| tab.flex_1().min_w(chrome.px(54.)))
                        .flex().items_center().cursor_pointer().text_size(chrome.px(13.))
                        .text_color(rgb(if active { INK } else { MUTED }))
                        .when(active, |tab| tab.bg(rgb(RAISED)).font_weight(gpui::FontWeight::MEDIUM))
                        .hover(|tab| tab.bg(rgb(HIGHLIGHT)).text_color(rgb(INK)))
                        .child(div().min_w_0().truncate().when(compact && worktree.is_none(), |title| title.flex_1()).child(short_line(&tab.title)))
                        .children(worktree.map(|worktree| {
                            div().min_w_0().truncate().when(compact, |name| name.flex_1())
                                .text_color(rgb(MUTED)).font_weight(gpui::FontWeight::NORMAL).child(short_line(worktree.name()))
                        }))
                        .children(needs.map(|items| {
                            div().flex_none().flex().items_center().gap_1().text_size(chrome.px(11.)).font_weight(gpui::FontWeight::NORMAL)
                                .child(attention::dot(items[0].reason))
                                .when(items.len() > 1, |mark| mark.child(items.len().to_string()))
                        }))
                        // Over the end of the title, so that no tab changes its width under the pointer.
                        .child(div().absolute().right_0().h_full().w(chrome.px(24.)).flex().items_center().justify_center()
                            .rounded(control()).bg(rgb(HIGHLIGHT))
                            // A quick click can come before the frame that shows it. On another tab that one is to switch.
                            .map(|close| if active {
                                close.opacity(0.).group_hover("board-tab", |close| close.opacity(1.))
                            } else {
                                close.invisible().group_hover("board-tab", |close| close.visible())
                            })
                            .child(icons::CLOSE.draw(chrome.px(14.), INK))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                if event.click_count == 1 && !viewer.dialogs().into_iter().any(|open| open) {
                                    viewer.close_tab(index, window, cx);
                                }
                            })))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if event.click_count == 1 && !viewer.dialogs().into_iter().any(|open| open) {
                                viewer.activate_tab(index, window, cx);
                            }
                        }))
                        .on_mouse_down(MouseButton::Middle, cx.listener(move |viewer, _: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if !viewer.dialogs().into_iter().any(|open| open) {
                                viewer.close_tab(index, window, cx);
                            }
                        }))
                        .on_mouse_down(MouseButton::Right, cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if !viewer.dialogs().into_iter().any(|open| open) && let Some(rows) = viewer.tab_rows(index) {
                                let at = viewer.over_bar(Bounds::new(event.position, Size::default()), window);
                                viewer.show_menu(Menu::new(rows, Anchor::Above(at, false), Asked::Menu), window, cx);
                            }
                        }))
                })))
            .child(self.bar_tip(icon_button("open-board", icons::PLUS, false, 24., chrome), "Open Board", self.shortcuts.display(Action::OpenBoard).map(Into::into))
                .on_mouse_down(MouseButton::Left, cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count == 1 && !viewer.dialogs().into_iter().any(|open| open) {
                        viewer.open_switcher(window, cx);
                    }
                })))
    }

    /// What the right button offers on tab `index`.
    fn tab_rows(&self, index: usize) -> Option<Rows> {
        let tab = self.board_tabs.tabs.get(index)?;
        let on = self.board_tabs.active == Some(index);
        let mut rows = Rows::default();
        let key = tab.key.clone();
        rows.call("Close Tab", move |viewer, window, cx| {
            if let Some(index) = viewer.board_tabs.tabs.iter().position(|tab| tab.key == key) {
                viewer.close_tab(index, window, cx);
            }
        }).only(self.can_change_tab());
        let key = tab.key.clone();
        rows.call("Close Other Tabs", move |viewer, window, cx| {
            // The shown one last, as its neighbor then shows.
            let shown = viewer.board_tabs.active_key().cloned();
            let mut others: Vec<_> = viewer.board_tabs.tabs.iter().map(|tab| tab.key.clone()).filter(|other| *other != key).collect();
            others.sort_by_key(|other| Some(other) == shown.as_ref());
            for other in others {
                if let Some(index) = viewer.board_tabs.tabs.iter().position(|tab| tab.key == other) {
                    viewer.close_tab(index, window, cx);
                }
            }
        }).only(self.can_change_tab() && self.board_tabs.tabs.len() > 1);
        rows.rule();
        if let Some(scene) = self.scene.as_ref().filter(|_| on) {
            let root = scene.root.clone();
            rows.call("Copy Folder Path", move |_, _, cx| clipboard::write(cx, root.clone()).detach());
        }
        rows.run(Action::OpenBoard);
        if on && self.connection.local() {
            rows.rule();
            rows.run(Action::CloseBoard).only(self.can_close()).ends = true;
        }
        Some(rows)
    }

    pub(super) fn board_tab_key(&mut self, key: &Keystroke, held: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(index) = tab_shortcut(key).filter(|&index| index < self.board_tabs.tabs.len()) else {
            return false;
        };
        cx.stop_propagation();
        if !held {
            self.activate_tab(index, window, cx);
            self.latch_key();
        }
        true
    }

    fn can_change_tab(&self) -> bool {
        !matches!(self.availability, Availability::Switching)
            && (!matches!(self.availability, Availability::Connecting) || self.board_tabs.reconnecting())
    }

    /// Whether a tab of `link`'s can show now. A board on its way holds back the tabs of its own host
    /// alone, which can take a minute to answer, unless edits of the board that shows still wait.
    fn can_go_to(&self, link: &Link) -> bool {
        self.can_change_tab()
            || !self.edits.waiting() && self.live.as_ref().is_some_and(|live| live.link() != link)
    }

    pub(super) fn land_on_tab(&mut self, key: BoardKey, landing: Landing, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(landing, Landing::Notification(_)) {
            self.board_tabs.landing = None;
        }
        if self.board_tabs.landing.is_some() || !self.can_land_on_tab(&landing) {
            return;
        }
        let Some(tab) = self.board_tabs.tabs.iter().find(|tab| tab.key == key) else { return };
        let Some(from) = self.board_tabs.active_key().cloned() else { return };
        let generation = tab.scope.lock().unwrap().generation;
        let target = if tab.explicit { BoardTarget::Explicit(key.board.clone()) } else { tab.listed() };
        // Keep the origin live while the candidate's first authoritative scene arrives. Adopt
        // that connection, not a second read that could invalidate the decision after we leave.
        let mut live = Follower::new(key.link.clone());
        live.set_viewer(self.composer.viewer());
        let (receive, host, answers, worker) = live.connect(target.clone());
        let pending = PendingLanding { from, key, generation, intent: landing, target, live, receive, host, answers };
        cx.background_executor().spawn(worker).detach();
        let view = self.board_tabs.read_view(&pending.key);
        self.board_tabs.landing = Some(cx.spawn_in(window, async move |this, cx| {
            let sample = loop {
                match pending.receive.recv().await {
                    Ok(BoardUpdate::Sample(scene)) if !scene.closed => break Ok(scene),
                    Ok(BoardUpdate::Closed | BoardUpdate::Sample(_)) => break Err(true),
                    Ok(BoardUpdate::Unavailable(err)) => break Err(board_missing(&err)),
                    Ok(BoardUpdate::Ended(_)) | Err(_) => break Err(false),
                    _ => {}
                }
            };
            let view = match view {
                Some(view) => Some(view.await),
                None => None,
            };
            let _ = this.update_in(cx, |viewer, window, cx| {
                if let Some(view) = view {
                    viewer.board_tabs.first_view = view;
                }
                viewer.finish_tab_landing(pending, sample, window, cx);
            });
        }));
    }

    fn can_land_on_tab(&self, landing: &Landing) -> bool {
        if matches!(landing, Landing::Notification(_)) {
            self.can_change_tab()
        } else {
            self.can_land_attention()
        }
    }

    fn finish_tab_landing(
        &mut self, pending: PendingLanding, sample: Result<Scene, bool>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        let PendingLanding { from, key, generation, intent, target, mut live, receive, host, answers } = pending;
        self.board_tabs.landing = None;
        if self.board_tabs.active_key() != Some(&from) || !self.can_land_on_tab(&intent) {
            return;
        }
        let history = if let Landing::History(step) = intent {
            let Some(dest) = self.history_destination(step) else { return };
            if self.navigation.destination_board(dest) != Some(&key) {
                self.navigate(step, window, cx);
                return;
            }
            Some(dest)
        } else {
            None
        };
        let Some(index) = self.board_tabs.tabs.iter().position(|tab| tab.key == key) else { return };
        let scene = match sample {
            Ok(scene) => scene,
            Err(closed) => {
                let tab = &mut self.board_tabs.tabs[index];
                let mut scope = tab.scope.lock().unwrap();
                let changed = scope.generation != generation;
                if !changed {
                    if closed {
                        scope.close();
                    }
                    tab.attention.unavailable(closed);
                }
                drop(scope);
                self.decline_tab_landing(intent, changed || closed, window, cx);
                return;
            }
        };
        let visit = if let Landing::Visit(id) | Landing::Notification(id) | Landing::Tile(id) = &intent {
            let mut camera = self.board_tabs.parked.get(&key).and_then(|p| p.camera)
                .unwrap_or_else(|| {
                    let mut camera = Camera::default();
                    Shows::Work.aim(&mut camera, &scene, self.clear_of_chrome_on(Some(&scene), self.viewport(window)));
                    camera
                });
            camera.set_expanded_zoom(self.camera.expanded_zoom(), center(self.viewport(window)));
            match self.attention_destination(&scene, id, camera, window) {
                Some((item, camera)) => Some((id.clone(), Some(item), camera)),
                None if matches!(intent, Landing::Tile(_)) => {
                    self.tile_destination(&scene, id, camera, window).map(|camera| (id.clone(), None, camera))
                }
                None => None,
            }
        } else {
            None
        };
        let scope = self.board_tabs.tabs[index].scope.clone();
        let scope = scope.lock().unwrap();
        if !scope.accepts(generation, scene.opening.as_deref()) {
            drop(scope);
            self.decline_tab_landing(intent, true, window, cx);
            return;
        }
        if matches!(intent, Landing::Visit(_) | Landing::Notification(_) | Landing::Tile(_)) && visit.is_none() {
            drop(scope);
            let tab = &mut self.board_tabs.tabs[index];
            tab.attention = TabAttention::live(&scene, &tab.attention);
            self.edits.notice = Some(match intent {
                Landing::Tile(_) => "That tile is gone",
                _ => "That tile no longer needs you",
            }.into());
            cx.notify();
            return;
        }
        let visit = visit.map(|(id, item, camera)| (id, item, camera, self.attention_origin()));
        let navigation = std::mem::take(&mut self.navigation);
        self.leave_tile(window, cx);
        if !self.park_stroke_queue() {
            self.park_board();
        }
        self.clear_active_tab();
        drop(scope);
        self.navigation = navigation;
        self.connection.host = self.board_tabs.tabs[index].host.clone();
        self.target = target;
        self.set_surface_link(&key.link, cx);
        if let Some(old) = &self.live {
            live.retire(old);
        }
        self.live = Some(live);
        self.late = false;
        self.link += 1;
        self.host = Some(host);
        self.answers = Some(answers);
        self.receive_board_updates(receive, window, cx);
        self.availability = self.install_board_sample(scene, window, cx);
        self.sync_attention_tabs(window, cx);
        self.sync_previews(window);
        self.sync_browser_streams(window, cx);
        self.resume_prompts(cx);
        if let Some((id, item, camera, origin)) = visit {
            self.visit_tile(&id, camera, origin, Some((from, key)), window, cx);
            if let Some(item) = item {
                self.board_tabs.visited(item);
            }
        } else if let Some(dest) = history {
            self.finish_navigation(dest, window, cx);
        }
        cx.notify();
    }

    fn decline_tab_landing(
        &mut self, intent: Landing, retry_history: bool, window: &mut Window, cx: &mut Context<Self>,
    ) {
        if retry_history && let Landing::History(step) = intent {
            self.navigate(step, window, cx);
        } else {
            self.edits.notice = Some("Board unavailable".into());
        }
        cx.notify();
    }

    pub(super) fn sync_attention_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The board that the user waits for comes first, and shows that its host answers.
        if self.board_tabs.reopening {
            return;
        }
        for (index, tab) in self.board_tabs.tabs.iter_mut().enumerate() {
            if self.board_tabs.active == Some(index) {
                tab.watch = None;
                if !matches!(self.availability, Availability::Live) {
                    tab.unavailable(matches!(self.availability, Availability::Closed));
                }
            } else if tab.watch.is_none() {
                let key = tab.key.clone();
                let scope = tab.scope.clone();
                let notify = self.notifications.enabled();
                let pages = self.browsers.host().cloned();
                if let Some(pages) = &pages {
                    pages.leave(&key);
                }
                tab.watch = Some(cx.spawn_in(window, async move |this, cx| {
                    let mut failures = 0;
                    loop {
                        let (send, receive) = smol::channel::bounded(1);
                        let endpoint = key.clone();
                        let scope = scope.clone();
                        let pages = pages.clone();
                        cx.background_executor().spawn(async move {
                            watch_board_attention(&endpoint, &scope, notify, pages, send).await;
                        }).detach();
                        while let Ok((needs, notice)) = receive.recv().await {
                            failures = 0;
                            if this.update_in(cx, |viewer, window, cx| {
                                match notice {
                                    Some(NotificationUpdate::Sample(sample, continued)) =>
                                        viewer.notifications.observe(&key, sample, continued, window, cx),
                                    Some(NotificationUpdate::Forget) => viewer.notifications.forget(&key),
                                    None => {}
                                }
                                if let Some(tab) = viewer.board_tabs.tabs.iter_mut().find(|tab| tab.key == key)
                                    && tab.attention != needs
                                {
                                    tab.attention = needs;
                                    cx.notify();
                                }
                            }).is_err() { return }
                        }
                        if this.update_in(cx, |viewer, _, cx| {
                            viewer.notifications.forget(&key);
                            if let Some(tab) = viewer.board_tabs.tabs.iter_mut().find(|tab| tab.key == key)
                                && tab.attention.needs().is_some()
                            {
                                tab.attention.unavailable(false);
                                cx.notify();
                            }
                        }).is_err() { return }
                        cx.background_executor().timer(retry_delay(failures)).await;
                        failures = (failures + 1).min(6);
                    }
                }));
            }
        }
    }

    /// Shows a tab of `link`'s: `board`'s, or without one the current or first of them. Returns
    /// whether there is one to show.
    pub(super) fn activate_board(
        &mut self, link: &Link, board: Option<&str>, window: &mut Window, cx: &mut Context<Self>,
    ) -> bool {
        let tabs = &self.board_tabs;
        let wanted = |tab: &Tab| &tab.key.link == link && board.is_none_or(|board| tab.key.board == board);
        let Some(index) = tabs.active.filter(|&index| wanted(&tabs.tabs[index]))
            .or_else(|| tabs.tabs.iter().position(wanted)) else { return false };
        if tabs.active == Some(index) {
            return true;
        }
        self.connection.sheet = None;
        let ready = self.can_go_to(link);
        self.activate_tab(index, window, cx);
        ready
    }

    /// Leaves a board of the last session that its host has since closed, for its neighbor.
    pub(super) fn skip_closed_board(
        &mut self, update: &BoardUpdate, window: &mut Window, cx: &mut Context<Self>,
    ) -> bool {
        let closed = match update {
            BoardUpdate::Closed => true,
            BoardUpdate::Unavailable(error) => board_missing(error),
            _ => false,
        };
        let Some(index) = self.board_tabs.active.filter(|_| closed && self.board_tabs.reopening) else { return false };
        self.board_was_closed(window, cx);
        // The neighbor's tab, which its board has yet to make current, is the next to go if that
        // is closed too.
        self.board_tabs.active = self.board_tabs.tabs.len().checked_sub(1).map(|last| index.min(last));
        true
    }

    /// Goes to the tab that was asked for on the way to the one that is there now.
    pub(super) fn follow_asked_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_change_tab() {
            return;
        }
        let Some(asked) = self.board_tabs.asked.take() else { return };
        if let Some(index) = self.board_tabs.tabs.iter().position(|tab| tab.key == asked) {
            self.activate_tab(index, window, cx);
        }
    }

    fn activate_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.board_tabs.tabs.get(index) else { return };
        if !self.can_go_to(&tab.key.link) {
            self.board_tabs.asked = Some(tab.key.clone());
            return;
        }
        if self.board_tabs.active == Some(index) {
            return;
        }
        let link = tab.key.link.clone();
        let host = tab.host.clone();
        let board = OpenBoard { id: tab.key.board.clone(), title: tab.title.clone(), root: None, objects: None };
        let explicit = tab.explicit;
        self.leave_tile(window, cx);
        let draining = self.park_stroke_queue();
        if !draining && !explicit && !matches!(self.availability, Availability::Connecting)
            && self.live.as_ref().is_some_and(|live| live.link() == &link)
            && let Some(answers) = self.host.as_ref().and_then(|host| host.switch(board.clone()).ok())
        {
            self.switch_board(board, answers);
        } else {
            if !draining {
                self.park_board();
            }
            self.clear_active_tab();
            self.board_tabs.retry_succeeded();
            self.connection.host = host;
            self.wake_host(cx).detach();
            self.target = if explicit { BoardTarget::Explicit(board.id) } else { BoardTarget::Listed(board) };
            self.connect_link(link, window, cx);
        }
        cx.notify();
    }

    /// Closes the shown board's tab in this window alone.
    pub(super) fn close_shown_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.board_tabs.active {
            self.close_tab(index, window, cx);
        }
    }

    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_change_tab() || index >= self.board_tabs.tabs.len() {
            return;
        }
        let current = self.board_tabs.active == Some(index);
        if current {
            self.leave_tile(window, cx);
            if let Some(texts) = self.write_last_texts() {
                cx.background_executor().spawn(texts).detach();
            }
            self.park_board();
        }
        let closing = &self.board_tabs.tabs[index].key;
        self.notifications.forget(closing);
        if let Some((&link, board)) = self.board_tabs.draining.iter_mut().find(|(_, board)| &board.key == closing) {
            board.edits.reset("Tab closed");
            self.finish_draining_board(link);
        }
        let next = self.board_tabs.remove(index);
        if let Some(next) = next {
            self.availability = Availability::EmptyHost;
            self.activate_tab(next, window, cx);
        } else if current {
            self.board_tabs.retry_succeeded();
            self.target = BoardTarget::HostOnly;
            self.connect(window, cx);
        }
        self.board_tabs.save_session(self.connection.host.as_ref(), self.board_tabs.active.or(next));
        cx.notify();
    }

    pub(super) fn board_was_closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.board_tabs.active;
        self.forget_active_notifications();
        self.park_board();
        let next = active.and_then(|index| self.board_tabs.remove(index));
        if let Some(next) = next {
            self.availability = Availability::EmptyHost;
            self.activate_tab(next, window, cx);
        } else {
            self.target = BoardTarget::Discover;
            self.connect(window, cx);
        }
        self.board_tabs.save_session(self.connection.host.as_ref(), next);
    }

    // Leave the old connection and its in-flight verdict with the queue, not with the new tab.
    pub(super) fn park_stroke_queue(&mut self) -> bool {
        self.leave_text();
        self.edits.texts.park();
        if self.edits.ink_previews().next().is_none() && !self.edits.waiting() && !self.edits.texts.saving()
            || super::editable(&self.availability, &self.scene).is_none()
        {
            return false;
        }
        let (Some(key), Some(follower), Some(_), Some(_)) = (
            self.board_tabs.active_key().cloned(), &self.live, &self.host, &self.updates,
        ) else { return false };
        let follower = self.live.replace(Follower::new(follower.link().clone())).unwrap();
        let host = self.host.take().unwrap();
        let updates = self.updates.take().unwrap();
        let mut edits = std::mem::take(&mut self.edits);
        self.edits.keep_reviews(&mut edits);
        let scene = self.park_board_state().unwrap();
        let mut board = DrainingBoard { key, scene, edits, host, follower, updates };
        if !board.edits.busy() {
            board.send_next();
        }
        self.board_tabs.draining.insert(self.link, board);
        true
    }

    pub(super) fn draining_current_board(&self) -> bool {
        !self.board_tabs.draining.is_empty() && self.board_tabs.active_key().is_some_and(|key| {
            self.board_tabs.draining.values().any(|board| &board.key == key)
        })
    }

    pub(super) fn draining_link(&self, link: u64) -> bool {
        self.board_tabs.draining.contains_key(&link)
    }

    pub(super) fn update_draining_board(&mut self, link: u64, update: BoardUpdate) -> bool {
        if self.board_tabs.draining.get_mut(&link).is_some_and(|board| !board.update(update)) {
            self.finish_draining_board(link);
            return true;
        }
        false
    }

    fn finish_draining_board(&mut self, link: u64) {
        let mut board = self.board_tabs.draining.remove(&link).unwrap();
        // Both counted this window's steps, and no step may be another's.
        self.edits.count_from(&board.edits);
        // What the host did not take is still there when its board is.
        board.edits.texts.lost();
        let left = std::mem::take(&mut board.edits.texts.left);
        if self.board_tabs.active_key() == Some(&board.key) && self.scene.is_some() {
            self.edits.texts.left.extend(left);
        } else if let Some(parked) = self.board_tabs.parked.get_mut(&board.key) {
            parked.texts.left.extend(left);
        }
        if let Some(notice) = board.edits.lost_work() {
            self.edits.notice = Some(notice.clone());
        }
        if let Some(notice) = board.edits.stroke_notice {
            let origin = self.board_tabs.tabs.iter().find(|tab| tab.key == board.key);
            let notice = if let Some(origin) = origin
                && self.board_tabs.active_key() != Some(&board.key)
            {
                let message = notice.trim_end_matches('.');
                format!("{message} on {}.", short_line(&origin.title)).into()
            } else {
                notice
            };
            self.edits.warn_stroke(notice);
        }
        drop(board.updates);
        if let Some(live) = &mut self.live {
            live.retire(&board.follower);
        }
    }

    pub(super) fn park_board(&mut self) {
        drop(self.park_board_state());
    }

    fn park_board_state(&mut self) -> Option<Scene> {
        self.finish_glide();
        self.save_board_viewport();
        self.leave_text();
        let mut texts = std::mem::take(&mut self.edits.texts);
        texts.park();
        texts.lost();
        // Parking again during the same switch must keep the first reset's drop warning.
        if self.scene.is_some() {
            self.edits.stroke_notice = None;
        }
        let screens = self.terminals.park(&self.browsers);
        self.reset_edits("Board switched");
        self.board_tabs.landing = None;
        self.attention.reset();
        self.navigation = super::nav_history::History::default();
        if self.edits.lost_work().is_none() {
            self.edits.notice = None;
        }
        let scene = self.scene.take();
        if let Some(key) = self.board_tabs.active_key().cloned() {
            self.board_tabs.parked.insert(key, Parked {
                camera: scene.is_some().then_some(self.camera),
                fitted: self.board_tabs.fitted.filter(|_| scene.is_some()),
                drafts: self.answering.take_drafts(),
                texts,
                screens,
            });
        } else {
            for session in self.answering.leave_board() {
                clipboard::abandon(session);
            }
        }
        // Removal of a visual tab uses the original index before clearing it.
        self.board_tabs.viewport = None;
        self.selection.clear();
        self.find = None;
        self.inspector = None;
        self.set_drawer(false);
        self.space_down = false;
        self.switcher = None;
        for session in self.answering.abandoned() {
            clipboard::abandon(session);
        }
        scene
    }

    pub(super) fn arrive_board(&mut self, scene: &Scene, viewport: Frame) {
        let enabled = self.camera.expanded_zoom();
        let mut cached = None;
        let mut fitted = None;
        let mut viewport_id = None;
        let visit = self.board_tabs.visit.take().filter(|visit| visit.board.id == scene.board);
        if let Some(live) = &self.live {
            let key = BoardKey::new(live.link().clone(), scene.board.clone());
            let title = if let BoardTarget::Listed(board) = &self.target {
                board.title.clone()
            } else {
                Path::new(&scene.root).file_name().and_then(|name| name.to_str()).unwrap_or(&scene.board).to_owned()
            };
            self.navigation.board = Some(key.clone());
            viewport_id = self.board_tabs.store.as_ref().map(|_| key.viewport_id());
            if let Some(parked) = self.board_tabs.activate(
                key, self.connection.host.clone(), title, matches!(self.target, BoardTarget::Explicit(_)),
            ) {
                (cached, fitted) = (parked.camera, parked.fitted);
                self.answering.restore_drafts(parked.drafts);
                self.edits.texts = parked.texts;
                self.terminals.arrive(parked.screens);
            }
            if let (Some(visit), Some(index)) = (&visit, self.board_tabs.active) {
                self.board_tabs.tabs[index].worktree = visit.worktree.clone();
            }
            self.board_tabs.reopening = false;
            self.board_tabs.save_session(self.connection.host.as_ref(), self.board_tabs.active);
        }
        let last = self.board_tabs.first_view.take().filter(|(id, _)| Some(*id) == viewport_id);
        self.camera = cached.unwrap_or_else(|| {
            let mut camera = Camera::default();
            if let Some((_, view)) = last {
                camera.set_expanded_zoom(enabled, center(viewport));
                view.restore(&mut camera, center(viewport));
            } else {
                let clear = self.clear_of_chrome_on(Some(scene), viewport);
                Shows::Work.aim(&mut camera, scene, clear);
                fitted = Some(Fitted { shows: Shows::Work, view: SavedViewport::of(camera), rendered: None, chosen: viewport });
            }
            camera
        });
        self.camera.set_expanded_zoom(enabled, center(viewport));
        if cached.is_none() && let Some(fitted) = &mut fitted {
            fitted.view = SavedViewport::of(self.camera);
        }
        self.board_tabs.fitted = fitted;
        if let Some(region) = visit.and_then(|visit| scene.object(&visit.region?)?.drawable_frame()) {
            self.camera = super::nav_history::reveal(self.camera, region, self.clear_of_chrome_on(Some(scene), viewport));
        }
        self.board_tabs.viewport = viewport_id.map(|id| Viewport { id, last: SavedViewport::of(self.camera) });
    }

    /// Gives the other boards of the host their tabs, if it is time for that.
    pub(super) fn open_all(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.board_tabs.opens_all) {
            return;
        }
        let (Some(host), Some(shown)) = (self.host.clone(), self.board_tabs.active_key()) else { return };
        let (link, machine) = (shown.link.clone(), self.connection.host.clone());
        cx.spawn(async move |this, cx| {
            let Ok(boards) = host.list().await else { return };
            let _ = this.update(cx, |viewer, cx| {
                let tabs = &mut viewer.board_tabs;
                for OpenBoard { id, title, .. } in boards {
                    let key = BoardKey::new(link.clone(), id);
                    if tabs.tabs.iter().all(|tab| tab.key != key) {
                        tabs.tabs.push(Tab::new(key, machine.clone(), title, false));
                    }
                }
                tabs.save_session(viewer.connection.host.as_ref(), tabs.active);
                cx.notify();
            });
        })
        .detach();
    }

    /// Zoom to Fit: the main cluster of work, and all of the board from there.
    pub(super) fn fit_board(&mut self, viewport: Frame) {
        let before = SavedViewport::of(self.camera);
        self.show_board(Shows::Main, viewport, None);
        if SavedViewport::of(self.camera) == before {
            self.show_board(Shows::All, viewport, None);
        }
    }

    fn show_board(&mut self, shows: Shows, viewport: Frame, rendered: Option<FitRoom>) {
        let clear = self.clear_of_chrome(viewport);
        if let Some(scene) = &self.scene
            && shows.aim(&mut self.camera, scene, clear)
        {
            self.board_tabs.fitted = Some(Fitted { shows, view: SavedViewport::of(self.camera), rendered, chosen: viewport });
        }
    }

    /// A fitted view follows a resize or a mod's layout, not each ordinary change to the chrome.
    pub(super) fn keep_board_fitted(&mut self, viewport: Frame, room: FitRoom) {
        let Some(fitted) = self.board_tabs.fitted else { return };
        if fitted.view != SavedViewport::of(self.camera) {
            self.board_tabs.fitted = None;
            return;
        }
        self.board_tabs.fitted = Some(Fitted { rendered: Some(room), ..fitted });
        if fitted.rendered.map_or(fitted.chosen == viewport && !room.mod_docks[4], |old| old == room) {
            return;
        }
        self.show_board(fitted.shows, viewport, Some(room));
        // The user did not choose this view, so there is nothing to come back to.
        if let Some(viewport) = &mut self.board_tabs.viewport {
            viewport.last = SavedViewport::of(self.camera);
        }
    }

    pub(super) fn clear_active_tab(&mut self) {
        (self.board_tabs.active, self.board_tabs.asked) = (None, None);
    }

    pub(super) fn settle_board_answer(&mut self, key: Option<&BoardKey>, id: &str, outcome: Result<(), String>) -> bool {
        match key {
            None => self.answering.settle(id, outcome),
            Some(key) if self.scene.is_some() && self.board_tabs.active_key() == Some(key) => self.answering.settle(id, outcome),
            Some(key) => {
                if let Some(entry) = self.board_tabs.parked.get_mut(key) {
                    Answering::settle_draft(&mut entry.drafts, id, outcome);
                }
                false
            }
        }
    }

    /// Has the board of `update` open where the user left it, which is read before anything of it shows: a
    /// window that got another size after that kept the view that was there first.
    pub(super) fn view_first(&self, update: &BoardUpdate, cx: &Context<Self>) -> Option<Task<()>> {
        let BoardUpdate::Sample(scene) = update else { return None };
        let live = self.live.as_ref().filter(|_| self.scene.is_none())?;
        let reading = self.board_tabs.read_view(&BoardKey::new(live.link().clone(), scene.board.clone()))?;
        Some(cx.spawn(async move |viewer, cx| {
            let view = reading.await;
            let _ = viewer.update(cx, |viewer, _| viewer.board_tabs.first_view = view);
        }))
    }

    pub(super) fn save_board_viewport(&mut self) {
        let (Some(store), Some(viewport)) = (&self.board_tabs.store, &mut self.board_tabs.viewport) else { return };
        let saved = SavedViewport::of(self.glide.map_or(self.camera, |glide| glide.to));
        if saved != viewport.last && saved.valid() {
            viewport.last = saved;
            let _ = store.send.try_send(Write::Viewport(viewport.id, saved));
        }
    }

    pub(super) fn schedule_board_retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let delay = retry_delay(self.board_tabs.failures);
        // The Mac app had the boards of this computer, and quit. It is back by now if it only restarts.
        let gone = cfg!(target_os = "macos") && self.board_tabs.failures == 2;
        self.board_tabs.failures = (self.board_tabs.failures + 1).min(6);
        let timer = cx.background_executor().timer(delay);
        self.board_tabs.retry = Some(cx.spawn_in(window, async move |this, cx| {
            timer.await;
            if gone && let Ok(woken) = this.update(cx, |viewer, cx| viewer.wake_host(cx)) {
                woken.await;
            }
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.connect(window, cx);
                cx.notify();
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::answering::Act;
    use easl_desktop::{Ask, Relay};

    fn key(command: &str, board: &str) -> BoardKey {
        BoardKey { link: Link::Relay(Relay::command(command).unwrap()), board: board.into() }
    }

    #[test]
    fn disk_views_survive_reopening_and_do_not_cross_boards_or_transports() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("easl-desktop-viewport-{}-{stamp}", std::process::id()));
        let a = key("relay a", "brd_same").viewport_id();
        let b = key("relay b", "brd_same").viewport_id();
        let c = key("relay a", "brd_other").viewport_id();
        let first = SavedViewport { zoom: 0.5, offset: [-20., 30.] };
        let second = SavedViewport { zoom: 0.25, offset: [200., 70.] };
        let store = ViewportStore::new(dir.clone());
        store.send.try_send(Write::Viewport(a, second)).unwrap();
        store.send.try_send(Write::Viewport(a, first)).unwrap();
        store.send.try_send(Write::Viewport(b, second)).unwrap();
        smol::block_on(store.stop());
        let dir = dir.join(VIEWPORTS);
        assert_eq!(read_viewport(&viewport_path(&dir, a)), Some(first));
        assert_eq!(read_viewport(&viewport_path(&dir, b)), Some(second));
        assert_eq!(read_viewport(&viewport_path(&dir, c)), None);
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    /// A host on a socket that has every board but the `closed` ones, until the test ends.
    #[cfg(target_os = "linux")]
    fn serve_boards(socket: &Path, closed: &'static [&'static str]) {
        serve_boards_that_answer(socket, closed, |_, _| true);
    }

    /// The same, but silent on each request whose method and board `answers` refuses.
    #[cfg(target_os = "linux")]
    fn serve_boards_that_answer(socket: &Path, closed: &'static [&'static str], answers: fn(&str, &str) -> bool) {
        use serde_json::json;
        use std::{io::{BufRead, BufReader, Write as _}, os::unix::{fs::PermissionsExt, net::UnixListener}, thread};

        // Ready, private included, before the viewer can find it.
        let bound = socket.with_extension("bound");
        let listener = UnixListener::bind(&bound).unwrap();
        fs::set_permissions(&bound, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(bound, socket).unwrap();
        thread::spawn(move || for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            thread::spawn(move || for line in BufReader::new(&stream).lines() {
                let Ok(line) = line else { return };
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                let board = request["params"]["board"].as_str().unwrap_or_default();
                let method = request["method"].as_str().unwrap();
                if !answers(method, board) { continue }
                let mut reply = match method {
                    "events.subscribe" => json!({"ok": true, "result": {}}),
                    "board.get" if !closed.contains(&board) => {
                        let key = BoardKey { link: Link::Socket(PathBuf::new()), board: board.into() };
                        json!({"ok": true, "result": landing_listing(&key, Some("open"), &["obj"])})
                    }
                    "board.list" => {
                        let boards = ["a", "b", "c"].map(|name| json!({"board": format!("brd_{name}"), "title": name, "open": true}));
                        json!({"ok": true, "result": {"boards": boards}})
                    }
                    "board.open" => json!({"ok": true, "result": {"board": "brd_c", "root": "/shop", "worktree": {
                        "path": request["params"]["root"], "main": false, "branch": "feature/fees", "region": "obj",
                    }}}),
                    _ => json!({"ok": false, "error": {"code": "not_found", "message": "Closed"}}),
                };
                reply["id"] = request["id"].clone();
                if writeln!(&stream, "{reply}").is_err() { return }
            });
        });
    }

    /// Reopens tabs A to D of the host at `socket`, on B, and returns once `done`.
    #[cfg(target_os = "linux")]
    fn with_reopened(
        dir: &Path, socket: &Path,
        mut done: impl FnMut(&mut Viewer) -> bool + 'static, check: impl FnOnce(&mut Viewer) + 'static,
    ) {
        with_reopened_in(dir, socket, move |viewer, _, _| done(viewer), check);
    }

    #[cfg(target_os = "linux")]
    fn with_reopened_in(
        dir: &Path, socket: &Path,
        done: impl FnMut(&mut Viewer, &mut Window, &mut Context<Viewer>) -> bool + 'static,
        check: impl FnOnce(&mut Viewer) + 'static,
    ) {
        let host = HostKey::Local { socket: socket.to_owned() };
        let store = ViewportStore::new(dir.to_owned());
        let tabs = ["brd_a", "brd_b", "brd_c", "brd_d"].map(|board| SavedTab {
            host: host.clone(), board: board.into(), title: board.to_uppercase(), worktree: None,
        });
        store.send.try_send(Write::Session(Session { host, tabs: tabs.into(), active: Some(1) })).unwrap();
        smol::block_on(store.stop());
        let last = dir.to_owned();
        with_tabs_of(dir, move |viewer, window, cx| viewer.reopen(Last::read(&last).unwrap(), Ok(()), window, cx), done, check);
    }

    /// Has a viewer that keeps its tabs in `dir` begin with `start`, and returns once `done`.
    #[cfg(target_os = "linux")]
    fn with_tabs_of(
        dir: &Path, start: impl FnOnce(&mut Viewer, &mut Window, &mut Context<Viewer>) + 'static,
        mut done: impl FnMut(&mut Viewer, &mut Window, &mut Context<Viewer>) -> bool + 'static,
        check: impl FnOnce(&mut Viewer) + 'static,
    ) {
        use super::super::{Launch, Source, open};

        let dir = dir.to_owned();
        gpui_platform::headless().run(move |cx| {
            let window = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                open(
                    Launch { source: Source::Reply(Default::default()), board: Some("brd_a".into()), no_recent: true },
                    window, cx,
                )
            }).unwrap();
            let (finished, wait) = smol::channel::bounded(1);
            window.update(cx, |viewer, window, cx| {
                viewer.updates = None;
                viewer.board_tabs = BoardTabs::new(Some(&dir));
                let this = cx.entity();
                cx.observe_in(&this, window, move |viewer, _, window, cx| if done(viewer, window, cx) {
                    let _ = finished.try_send(());
                }).detach();
                start(viewer, window, cx);
            }).unwrap();
            cx.spawn(async move |cx| {
                let late = async { smol::Timer::after(Duration::from_secs(20)).await; false };
                let came = smol::future::or(async { wait.recv().await.is_ok() }, late).await;
                window.update(cx, |viewer, _, _| {
                    assert!(came, "the board never came back");
                    check(viewer);
                }).unwrap();
                let stopped = window.update(cx, |viewer, _, cx| viewer.stop(cx)).unwrap();
                stopped.await;
                cx.update(|cx| cx.quit());
            }).detach();
        });
    }

    #[cfg(target_os = "linux")]
    fn strip(viewer: &Viewer) -> (Vec<&str>, Option<&str>) {
        let tabs = &viewer.board_tabs;
        (tabs.tabs.iter().map(|tab| &*tab.title).collect(), tabs.active_key().map(|key| &*key.board))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_launch_brings_back_the_tabs_in_order_with_the_board_where_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        serve_boards(&socket, &[]);
        let key = BoardKey { link: Link::Socket(socket.clone()), board: "brd_b".into() };
        let view = SavedViewport { zoom: 0.5, offset: [-320., 45.] };
        write_viewports(&dir.path().join(VIEWPORTS), HashMap::from([(key.viewport_id(), view)])).unwrap();
        with_reopened(dir.path(), &socket, move |viewer| {
            let Some(scene) = &viewer.scene else { return false };
            assert_eq!(scene.board, "brd_b", "another board showed first");
            // From its first frame on, not after a jump.
            assert_eq!(SavedViewport::of(viewer.camera), view);
            true
        }, |viewer| {
            assert_eq!(strip(viewer), (vec!["BRD_A", "BRD_B", "BRD_C", "BRD_D"], Some("brd_b")));
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_first_start_can_open_a_tab_for_each_board_of_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        serve_boards(&socket, &[]);
        with_tabs_of(dir.path(), move |viewer, window, cx| {
            viewer.board_tabs.opens_all = true;
            viewer.target = BoardTarget::Discover;
            viewer.connect_link(Link::Socket(socket), window, cx);
        }, |viewer, _, _| viewer.board_tabs.tabs.len() > 1, |viewer| {
            assert_eq!(strip(viewer), (vec!["a", "b", "c"], Some("brd_a")));
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_of_a_worktree_opens_its_repositorys_board_at_its_region_and_names_it_while_it_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let (socket, folder) = (dir.path().join("s"), dir.path().join("fees"));
        fs::create_dir(&folder).unwrap();
        serve_boards(&socket, &[]);
        let key = BoardKey { link: Link::Socket(socket.clone()), board: "brd_c".into() };
        // The user left the board far from the region.
        let view = SavedViewport { zoom: 0.5, offset: [-9000., 9000.] };
        write_viewports(&dir.path().join(VIEWPORTS), HashMap::from([(key.viewport_id(), view)])).unwrap();
        let worktree = Worktree { path: folder.to_str().unwrap().to_owned(), branch: Some("feature/fees".into()) };
        let (mut asked, opened) = (false, worktree.clone());
        with_reopened_in(dir.path(), &socket, move |viewer, window, cx| {
            if viewer.scene.is_some() && !std::mem::replace(&mut asked, true) {
                viewer.open_root(opened.path.clone(), false, cx);
            }
            viewer.scene.as_ref().is_some_and(|scene| scene.board == "brd_c") && {
                let scene = viewer.scene.as_ref().unwrap();
                let region = viewer.camera.screen_frame(scene.object("obj").unwrap().frame);
                let view = viewer.viewport(window);
                assert!(region.x >= view.x && region.x + region.w <= view.x + view.w, "{region:?} in {view:?}");
                true
            }
        }, {
            let worktree = worktree.clone();
            move |viewer| {
                assert_eq!(strip(viewer).0.len(), 4, "the board has one tab");
                assert_eq!(viewer.board_tabs.worktree(), Some(&worktree));
                viewer.board_tabs.active = Some(1);
                assert_eq!(viewer.board_tabs.worktree(), None);
                viewer.board_tabs.active = Some(2);
                fs::remove_dir(&folder).unwrap();
                assert_eq!(viewer.board_tabs.worktree(), None, "terminals can't start there any more");
            }
        });
        let saved = Last::read(dir.path()).unwrap().tabs;
        assert_eq!(saved.iter().map(|(_, tab)| tab.worktree.as_ref()).collect::<Vec<_>>(), [None, None, Some(&worktree), None]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_board_that_the_launch_names_shows_where_it_was_from_its_first_frame_on() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        serve_boards(&socket, &[]);
        let key = BoardKey { link: Link::Socket(socket), board: "brd_b".into() };
        let view = SavedViewport { zoom: 0.5, offset: [-320., 45.] };
        write_viewports(&dir.path().join(VIEWPORTS), HashMap::from([(key.viewport_id(), view)])).unwrap();
        with_tabs_of(dir.path(), move |viewer, window, cx| {
            viewer.target = BoardTarget::Explicit(key.board);
            viewer.connect_link(key.link, window, cx);
        }, move |viewer, _, _| {
            // A view that came later was lost if the window got its size in between.
            viewer.scene.is_some() && { assert_eq!(SavedViewport::of(viewer.camera), view); true }
        }, |_| {});
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn of_the_tabs_asked_for_during_a_switch_the_last_one_opens() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        serve_boards(&socket, &[]);
        let mut asked = false;
        with_reopened_in(dir.path(), &socket, move |viewer, window, cx| {
            let Some(board) = viewer.scene.as_ref().map(|scene| scene.board.clone()) else { return false };
            if !asked {
                asked = true;
                for index in [0, 2, 3] {
                    viewer.activate_tab(index, window, cx);
                }
            }
            board == "brd_d" && viewer.can_change_tab()
        }, |viewer| assert_eq!(strip(viewer).1, Some("brd_d")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_tab_of_another_host_opens_while_a_switch_waits_for_a_host_that_stands_still() {
        for queued in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (still, well) = (dir.path().join("still"), dir.path().join("well"));
            serve_boards_that_answer(&still, &[], |method, board| method == "events.subscribe" || (method, board) == ("board.get", "brd_a"));
            serve_boards(&well, &[]);
            let keys = [(&still, "brd_a"), (&still, "brd_b"), (&well, "brd_c")]
                .map(|(socket, board)| BoardKey { link: Link::Socket(socket.clone()), board: board.into() });
            let mut left = false;
            with_tabs_of(dir.path(), move |viewer, window, cx| {
                viewer.target = BoardTarget::Listed(OpenBoard { id: "brd_a".into(), title: "A".into(), root: None, objects: None });
                let link = keys[0].link.clone();
                viewer.board_tabs.tabs = keys.map(|key| Tab::new(key, None, String::new(), false)).into();
                viewer.connect_link(link, window, cx);
            }, move |viewer, window, cx| {
                if viewer.scene.is_some() && !left {
                    left = true;
                    // The link waits for this answer, and what comes after waits for the link.
                    let host = viewer.host.clone().unwrap();
                    assert!(smol::block_on(smol::future::poll_once(host.list())).is_none());
                    if queued {
                        let frame = Frame { x: 0., y: 0., w: 640., h: 400. };
                        viewer.edits.queue_author(easl_desktop::EditAction::CreateTerminal { frame, cwd: None });
                    }
                    viewer.activate_tab(1, window, cx);
                    assert!(viewer.scene.is_none() && !viewer.can_change_tab());
                    viewer.activate_tab(2, window, cx);
                }
                viewer.scene.as_ref().is_some_and(|scene| scene.board == "brd_c")
            }, move |viewer| {
                assert_eq!(viewer.board_tabs.active, Some(2));
                let sending: Vec<_> = viewer.board_tabs.draining.values().map(|board| (&*board.key.board, board.edits.busy())).collect();
                assert_eq!(sending, if queued { vec![("brd_a", true)] } else { vec![] }, "the edit still waits for its host");
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_launch_leaves_out_the_boards_that_were_closed_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        serve_boards(&socket, &["brd_b", "brd_c"]);
        with_reopened(dir.path(), &socket, |viewer| viewer.scene.is_some(), |viewer| {
            assert_eq!(strip(viewer), (vec!["BRD_A", "BRD_D"], Some("brd_d")));
        });
        let last = Last::read(dir.path()).unwrap();
        let boards: Vec<_> = last.tabs.iter().map(|(key, ..)| &*key.board).collect();
        assert_eq!((boards, last.active), (vec!["brd_a", "brd_d"], Some(1)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unreachable_host_offers_the_launcher_and_keeps_the_tabs_until_it_answers() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        let mut offered = false;
        let host = socket.clone();
        with_reopened(dir.path(), &socket, move |viewer| {
            if viewer.connection.sheet.is_some() && !offered {
                offered = true;
                assert_eq!(strip(viewer).0.len(), 4);
                serve_boards(&host, &[]);
            }
            offered && viewer.scene.is_some()
        }, |viewer| {
            assert!(viewer.connection.sheet.is_none(), "nobody touched the launcher");
            assert_eq!(strip(viewer), (vec!["BRD_A", "BRD_B", "BRD_C", "BRD_D"], Some("brd_b")));
        });
    }

    #[test]
    fn zoom_preference_defaults_off_and_restores_the_chosen_limit() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let preference = super::super::ZOOM_PREFERENCE;
        let read_camera = || {
            let mut camera = Camera::default();
            camera.set_expanded_zoom(connect::read_preference(dir, preference) == Some(1), [0., 0.]);
            camera.zoom_to(2., [0., 0.]);
            camera
        };
        assert_eq!(read_camera().zoom(), 1.);
        connect::write_preference(dir, preference, 1).unwrap();
        let mut camera = read_camera();
        assert_eq!(camera.zoom(), 2.);
        connect::write_preference(dir, preference, 0).unwrap();
        camera.set_expanded_zoom(connect::read_preference(dir, preference) == Some(1), [0., 0.]);
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(read_camera().zoom(), 1.);
    }

    #[test]
    fn closing_background_tabs_does_not_switch_boards_and_closing_active_picks_neighbor() {
        let mut tabs = BoardTabs::new(None);
        let a = key("relay a", "brd_same");
        let b = key("relay b", "brd_same");
        let c = key("relay b", "brd_other");
        for board in [&a, &b, &c, &b] {
            assert!(tabs.activate(board.clone(), None, board.board.clone(), false).is_none());
        }
        let mut saved = Camera::default();
        saved.pan([120., 140.]);
        tabs.parked.insert(a.clone(), Parked { camera: Some(saved), fitted: None, drafts: HashMap::new(), texts: Texts::default(), screens: Screens::default() });
        assert_eq!(tabs.remove(0), None);
        assert_eq!(tabs.active_key(), Some(&b));
        assert_eq!(tabs.remove(0), Some(0));
        assert_eq!(tabs.tabs[0].key, c);
        let reopened = tabs.activate(a, None, "Reopened".into(), false).unwrap();
        assert_eq!(reopened.camera.unwrap().offset, saved.offset);
    }

    #[test]
    fn attention_tours_in_reading_and_tab_order_after_a_marker_disappears() {
        use serde_json::json;
        let fixture = |board: &BoardKey, marked: bool| {
            let tile = |id, kind, x, y, props| {
                json!({"id": id, "type": kind, "z": 0, "rev": 1,
                    "frame": {"x": x, "y": y, "w": 100, "h": 60}, "props": props})
            };
            let snapshot = json!({
                "board": board.board, "root": "/board", "revision": 1,
                "objects": [
                    tile("obj_done", "terminal", 20, 10, json!({"lifecycle":{"state":"done"}})),
                    tile("obj_seen", "terminal", 10, 10, json!({"lifecycle":{"state":"done","seen":true}})),
                    tile("obj_blocked_r", "terminal", 400, 250, json!({"lifecycle":{"state":"blocked"}})),
                    tile("obj_blocked_l", "terminal", 200, 250, json!({"lifecycle":{"state":"blocked"}})),
                    tile("obj_ask", "question", 50, 100, json!({"question":"Which?"})),
                    tile("obj_note", "note", 20, 20, json!({})),
                ],
                "attention": if marked { json!([{"id":"obj_note","raisedAt":"2026-12-20T00:00:00Z"}]) } else { json!([]) },
            });
            Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
        };
        let mut tabs = BoardTabs::new(None);
        let a = key("relay a", "brd_same");
        let b = key("relay b", "brd_same");
        for board in [&b, &a] {
            tabs.activate(board.clone(), None, board.board.clone(), false);
            tabs.install_attention(&fixture(board, true));
        }
        for (selected, next) in [
            (None, "obj_blocked_l"),
            (Some("obj_blocked_l"), "obj_blocked_r"),
            (Some("obj_blocked_r"), "obj_ask"),
            (Some("obj_ask"), "obj_note"),
        ] {
            let (board, item) = tabs.next_attention(selected).unwrap();
            assert_eq!(board, a);
            assert_eq!(item.id(), next);
            tabs.visited(item);
        }
        tabs.install_attention(&fixture(&a, false));
        let (board, item) = tabs.next_attention(Some("obj_note")).unwrap();
        assert_eq!((board, item.id()), (a.clone(), "obj_done"));
        tabs.visited(item);
        let (board, item) = tabs.next_attention(Some("obj_done")).unwrap();
        assert_eq!((board, item.id()), (b, "obj_blocked_l"));
        tabs.tabs[0].attention.unavailable(false);
        let (board, item) = tabs.next_attention(Some("obj_done")).unwrap();
        assert_eq!((board, item.id()), (a, "obj_blocked_l"));
    }

    #[test]
    fn background_revalidation_restores_the_tour_stop_and_projection_matches_the_scene() {
        let mut tabs = BoardTabs::new(None);
        let a = key("relay a", "brd_a");
        let b = key("relay a", "brd_b");
        for board in [&b, &a] {
            tabs.activate(board.clone(), None, board.board.clone(), false);
        }
        let listing = serde_json::json!({
            "board": "brd_b", "root": "/board", "revision": 1,
            "objects": [
                {"id":"obj_ask","type":"question","rev":1,"z":0,
                 "frame":{"x":0,"y":0,"w":0,"h":0},"props":{"question":"Which?"}},
                {"id":"obj_unrelated","type":"note","rev":1,"z":0,
                 "frame":{"x":0,"y":0,"w":100,"h":100},"props":{"markdown":"An ordinary edit"}}
            ]
        }).to_string();
        let scene = Scene::from_snapshot(serde_json::from_str(&listing).unwrap());
        let update = |tabs: &mut BoardTabs, update| assert!(tabs.tabs[0].attention.update(update));
        update(&mut tabs, BoardUpdate::AttentionSample(serde_json::from_str(&listing).unwrap()));
        assert_eq!(tabs.tabs[0].attention.needs().unwrap(), attention::items(&scene));
        assert_eq!(tabs.next_attention(None).unwrap().1.id(), "obj_ask");
        update(&mut tabs, BoardUpdate::Unavailable(TransportError::Server {
            code: "conflict".into(), message: "Saving".into(),
        }));
        assert!(tabs.next_attention(None).is_none());
        update(&mut tabs, BoardUpdate::Revalidated);
        let (board, item) = tabs.next_attention(None).unwrap();
        assert_eq!(board, b);
        assert_eq!(item.id(), "obj_ask");
    }

    #[test]
    fn history_skips_closed_tabs_in_both_directions_including_local_jumps() {
        use super::super::nav_history::{Focus, History, Origin, Step};
        use super::super::Selection;

        let [a, b, c] = ["brd_a", "brd_b", "brd_c"].map(|board| key("relay", board));
        let mut tabs = BoardTabs::new(None);
        for board in [&a, &b, &c] {
            tabs.activate(board.clone(), None, board.board.clone(), false);
        }
        let mut history = History::default();
        let mut camera = Camera::default();
        let mut selection = Selection::default();
        selection.select("obj_a");
        let origin = |selection: &Selection| Origin { camera: Camera::default(), selection: selection.clone(), focus: Focus::Canvas };
        history.attention(origin(&selection), Some((a.clone(), b.clone())), camera, "obj_b", Focus::Canvas);
        history.board = Some(b.clone());
        selection.select("obj_b");
        let dest = camera;
        history.jump(&mut camera, &mut selection, dest, "obj_b2", true);
        history.attention(origin(&selection), Some((b.clone(), c.clone())), camera, "obj_c", Focus::Canvas);
        let scene = |board: &BoardKey, id| Scene::from_snapshot(serde_json::from_str(&serde_json::json!({
            "board": board.board, "root": "/board", "revision": 1,
            "objects":[{"id":id,"type":"note","rev":1,"z":0,"frame":{"x":0,"y":0,"w":100,"h":100},"props":{}}]
        }).to_string()).unwrap());
        for closed_on_host in [true, false] {
            if closed_on_host {
                tabs.tabs[1].unavailable(true);
            } else {
                tabs.remove(1);
            }
            let back = history.destination(Step::Back, |key| tabs.has_history_board(key)).unwrap();
            assert_eq!(history.destination_board(back), Some(&a));
            history.apply(back, &mut camera, &mut selection, &scene(&a, "obj_a"), [0.; 2]);
            assert_eq!(selection.single(), Some("obj_a"));
            let forward = history.destination(Step::Forward, |key| tabs.has_history_board(key)).unwrap();
            assert_eq!(history.destination_board(forward), Some(&c));
            history.apply(forward, &mut camera, &mut selection, &scene(&c, "obj_c"), [0.; 2]);
            assert_eq!(selection.single(), Some("obj_c"));
        }
    }

    #[cfg(target_os = "linux")]
    fn with_landing_viewer(test: impl FnOnce(&mut Viewer, &mut Window, &mut Context<Viewer>) + 'static) {
        use super::super::{Launch, Source, open};

        gpui_platform::headless().run(move |cx| {
            let window = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                open(
                    Launch { source: Source::Reply(Default::default()), board: Some("brd_a".into()), no_recent: true },
                    window, cx,
                )
            }).unwrap();
            window.update(cx, move |viewer, window, cx| {
                viewer.updates = None;
                viewer.availability = Availability::Live;
                test(viewer, window, cx);
            }).unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[cfg(target_os = "linux")]
    fn landing_listing(board: &BoardKey, opening: Option<&str>, ids: &[&str]) -> serde_json::Value {
        use serde_json::json;

        json!({
            "board": board.board, "opening": opening, "root": "/board", "revision": 1,
            "objects": ids.iter().map(|id| json!({
                "id": id, "type": "note", "rev": 1, "z": 0,
                "frame": {"x": 0, "y": 0, "w": 160, "h": 100}, "props": {}
            })).collect::<Vec<_>>(),
            "attention": ids.iter().map(|id| json!({"id": id, "raisedAt": "2026-12-20T00:00:00Z"})).collect::<Vec<_>>(),
        })
    }

    #[cfg(target_os = "linux")]
    fn landing_snapshot(board: &BoardKey, opening: Option<&str>, ids: &[&str]) -> easl_desktop::BoardSnapshot {
        serde_json::from_str(&landing_listing(board, opening, ids).to_string()).unwrap()
    }

    #[cfg(target_os = "linux")]
    fn landing_fixture(viewer: &mut Viewer, window: &Window, a: &BoardKey, b: &BoardKey, opening: Option<&str>) {
        viewer.scene = None;
        viewer.navigation = Default::default();
        viewer.board_tabs = BoardTabs::new(None);
        viewer.live = Some(Follower::new(a.link.clone()));
        viewer.board_tabs.activate(b.clone(), None, "B".into(), true);
        viewer.board_tabs.install_attention(&Scene::from_snapshot(landing_snapshot(b, opening, &["obj_b"])));
        let scene = Scene::from_snapshot(landing_snapshot(a, opening, &["obj_start", "obj_end"]));
        viewer.install(scene, viewer.viewport(window));
        viewer.selection.select("obj_start");
    }

    #[cfg(target_os = "linux")]
    fn pending_landing(viewer: &Viewer, key: &BoardKey, intent: Landing) -> PendingLanding {
        let from = viewer.board_tabs.active_key().unwrap().clone();
        let tab = viewer.board_tabs.tabs.iter().find(|tab| tab.key == *key).unwrap();
        let generation = tab.scope.lock().unwrap().generation;
        let target = BoardTarget::Explicit(key.board.clone());
        let mut live = Follower::new(key.link.clone());
        let (receive, host, answers, _) = live.connect(target.clone());
        PendingLanding { from, key: key.clone(), generation, intent, target, live, receive, host, answers }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn tour_keeps_origin_when_watcher_observes_lifecycle_before_summaries_drain() {
        use super::super::nav_history::Step;
        use serde_json::{Value, json};
        use smol::{
            Timer, future,
            io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
            net::unix::{UnixListener, UnixStream},
        };
        use std::os::unix::fs::PermissionsExt;

        struct Socket(PathBuf);
        impl Drop for Socket {
            fn drop(&mut self) { let _ = fs::remove_file(&self.0); }
        }

        async fn request(peer: &mut BufReader<UnixStream>, method: &str) -> Value {
            let mut line = String::new();
            assert_ne!(peer.read_line(&mut line).await.unwrap(), 0, "expected {method}");
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], method);
            request["id"].clone()
        }

        async fn send(peer: &mut BufReader<UnixStream>, message: Value) {
            let mut line = serde_json::to_vec(&message).unwrap();
            line.push(b'\n');
            peer.get_mut().write_all(&line).await.unwrap();
        }

        with_landing_viewer(|viewer, window, cx| {
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let socket = Socket(std::env::temp_dir().join(format!("easl-watch-{}-{stamp}.sock", std::process::id())));
            let listener = UnixListener::bind(&socket.0).unwrap();
            fs::set_permissions(&socket.0, fs::Permissions::from_mode(0o600)).unwrap();
            let a = key("/fixture/no-relay", "brd_a");
            let b = BoardKey { link: Link::Socket(socket.0.clone()), board: "brd_b".into() };
            let event = |name| json!({"event":name,"board":b.board,"data":{}});
            let listing = |opening, tile, revision, closed| {
                let mut sample = landing_listing(&b, opening, &[tile]);
                sample["revision"] = json!(revision);
                sample["closed"] = json!(closed);
                sample
            };
            for (opening, lifecycle, closed) in [
                (Some("old"), "board.closed", true),
                (None, "board.opened", false),
                (Some("old"), "board.opened", false),
                (Some("old"), "new opening snapshot", false),
                (None, "new opening snapshot", false),
                (None, "closed snapshot", true),
                (Some("old"), "not_found", true),
            ] {
                landing_fixture(viewer, window, &a, &b, opening);
                let mut camera = viewer.camera;
                camera.pan([300., 30.]);
                viewer.navigation.jump(&mut viewer.camera, &mut viewer.selection, camera, "obj_end", true);

                let pending = pending_landing(viewer, &b, Landing::Visit("obj_b".into()));
                let generation = pending.generation;
                let candidate = Scene::from_snapshot(landing_snapshot(&b, opening, &["obj_b"]));
                assert!(viewer.attention_destination(&candidate, "obj_b", camera, window).is_some());

                let scope = viewer.board_tabs.tabs[0].scope.clone();
                let (summaries, receive) = smol::channel::bounded(1);
                let watch_key = b.clone();
                let watch_scope = scope.clone();
                let _watcher = smol::spawn(async move {
                    watch_board_attention(&watch_key, &watch_scope, false, None, summaries).await;
                });
                smol::block_on(future::or(async {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut peer = BufReader::new(stream);
                    let id = request(&mut peer, "events.subscribe").await;
                    send(&mut peer, json!({"id":id,"ok":true,"result":{}})).await;
                    for (tile, revision) in [("obj_first", 1), ("obj_second", 2)] {
                        let id = request(&mut peer, "board.get").await;
                        send(&mut peer, json!({"id":id,"ok":true,"result":listing(opening, tile, revision, false)})).await;
                        send(&mut peer, event("object.updated")).await;
                    }
                    let id = request(&mut peer, "board.get").await;
                    assert!(scope.lock().unwrap().accepts(generation, opening), "same opening at a new revision");
                    match lifecycle {
                        "board.closed" | "board.opened" => {
                            send(&mut peer, event(lifecycle)).await;
                            send(&mut peer, json!({"id":id,"ok":true,"result":listing(opening, "obj_stale", 3, false)})).await;
                            if !closed {
                                request(&mut peer, "board.get").await;
                            }
                        }
                        "new opening snapshot" => {
                            send(&mut peer, json!({"id":id,"ok":true,"result":listing(Some("new"), "obj_new", 1, false)})).await;
                        }
                        "closed snapshot" => {
                            send(&mut peer, json!({"id":id,"ok":true,"result":listing(opening, "obj_second", 1, true)})).await;
                        }
                        "not_found" => {
                            send(&mut peer, json!({"id":id,"ok":false,"error":{"code":"not_found","message":"Closed"}})).await;
                        }
                        _ => unreachable!(),
                    }
                    // EOF proves the follower read past the lifecycle change without draining summaries.
                    peer.get_mut().write_all(b"{}\n").await.unwrap();
                    assert_eq!(peer.read_line(&mut String::new()).await.unwrap(), 0);
                }, async {
                    Timer::after(Duration::from_secs(5)).await;
                    panic!("watcher stopped reading before observing {lifecycle}");
                }));
                assert!(receive.is_full());
                viewer.finish_tab_landing(pending, Ok(candidate), window, cx);

                assert_eq!(viewer.board_tabs.active_key(), Some(&a), "{lifecycle}");
                assert_eq!(viewer.scene.as_ref().unwrap().board, a.board);
                assert!(!viewer.board_tabs.parked.contains_key(&a));
                assert_eq!(viewer.selection.single(), Some("obj_end"));
                assert_eq!(viewer.camera.offset, camera.offset);
                viewer.navigate(Step::Back, window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_start"));
                viewer.navigate(Step::Forward, window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_end"));

                smol::block_on(future::or(async {
                    for tile in ["obj_first", "obj_second"] {
                        let (summary, _) = receive.recv().await.unwrap();
                        assert_eq!(summary.needs().unwrap()[0].id(), tile);
                    }
                    if lifecycle == "new opening snapshot" {
                        let (summary, _) = receive.recv().await.unwrap();
                        assert_eq!(summary.needs().unwrap()[0].id(), "obj_new");
                    } else if closed {
                        let (summary, _) = receive.recv().await.unwrap();
                        assert!(summary.needs().is_none());
                    }
                    assert!(receive.recv().await.is_err());
                }, async {
                    Timer::after(Duration::from_secs(5)).await;
                    panic!("watcher did not deliver queued summaries after {lifecycle}");
                }));
                assert!(!scope.lock().unwrap().accepts(generation, opening), "{lifecycle}");
                assert_eq!(viewer.board_tabs.has_history_board(&b), !closed, "{lifecycle}");
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pending_history_step_skips_a_tab_closed_after_its_snapshot() {
        use super::super::{Selection, nav_history::{Focus, Origin, Step}};

        with_landing_viewer(|viewer, window, cx| {
            let [a, b] = ["brd_a", "brd_b"].map(|board| key("relay", board));
            for (step, reverse, expected, original) in [
                (Step::Back, Step::Forward, "obj_start", "obj_end"),
                (Step::Forward, Step::Back, "obj_end", "obj_start"),
            ] {
                landing_fixture(viewer, window, &a, &b, Some("open"));
                let origin = viewer.attention_origin();
                let start = origin.camera;
                let mut end = start;
                end.pan([300., 30.]);
                viewer.navigation.attention(origin, Some((a.clone(), b.clone())), start, "obj_b", Focus::Canvas);
                let mut selection = Selection::default();
                selection.select("obj_b");
                let origin = Origin { camera: start, selection, focus: Focus::Canvas };
                viewer.navigation.attention(origin, Some((b.clone(), a.clone())), end, "obj_end", Focus::Canvas);
                viewer.selection.select("obj_end");
                viewer.camera = end;
                if step == Step::Forward {
                    let first = viewer.navigation.destination(Step::Back, |key| key == &a).unwrap();
                    viewer.finish_navigation(first, window, cx);
                }

                let dest = viewer.history_destination(step).unwrap();
                assert_eq!(viewer.navigation.destination_board(dest), Some(&b));
                let pending = pending_landing(viewer, &b, Landing::History(step));
                let candidate = Scene::from_snapshot(landing_snapshot(&b, Some("open"), &["obj_b"]));
                viewer.board_tabs.tabs[0].scope.lock().unwrap().close();
                viewer.finish_tab_landing(pending, Ok(candidate), window, cx);

                assert_eq!(viewer.scene.as_ref().unwrap().board, a.board);
                assert_eq!(viewer.selection.single(), Some(expected));
                assert_eq!(viewer.camera.offset, if step == Step::Back { start.offset } else { end.offset });
                viewer.navigate(reverse, window, cx);
                assert_eq!(viewer.selection.single(), Some(original));
            }
        });
    }

    #[test]
    fn same_board_id_on_another_transport_does_not_inherit_the_parked_camera() {
        let mut tabs = BoardTabs::new(None);
        let a = key("relay a", "brd_same");
        let b = key("relay b", "brd_same");
        let mut camera = Camera::default();
        camera.pan([-521., 12.]);
        camera.zoom_to(0.25, [40., 50.]);
        tabs.parked.insert(a.clone(), Parked { camera: Some(camera), fitted: None, drafts: HashMap::new(), texts: Texts::default(), screens: Screens::default() });
        assert!(tabs.activate(b, None, "Different host".into(), false).is_none());
        let restored = tabs.activate(a, None, "Same host".into(), false).unwrap().camera.unwrap();
        assert_eq!(SavedViewport::of(restored), SavedViewport::of(camera));
    }

    #[test]
    fn a_cut_completed_on_another_tab_leaves_the_originating_answer_sendable() {
        let a = key("relay a", "brd_a");
        let b = key("relay a", "brd_b");
        let ask = Ask {
            board: a.board.clone(),
            id: "obj_ask".into(),
            rev: 1,
            question: "What happened?".into(),
            asker: None,
            model: None,
            frame: None,
            options: vec![],
            context: vec![],
            ask_confidence: false,
            expires_at: None,
        };
        let other = Ask { board: b.board.clone(), ..ask.clone() };
        let asks = std::slice::from_ref(&ask);

        for (refused, expected) in [(false, "AB!"), (true, "AXB!")] {
            let mut tabs = BoardTabs::new(None);
            let mut answering = Answering::default();
            tabs.activate(a.clone(), None, "A".into(), false);
            answering.install(asks, (1, 0));
            answering.begin(&ask);
            assert!(answering.commit_text(None, "AXB"));
            for key in ["left", "shift-left"] {
                let stroke = Keystroke::parse(key).unwrap();
                answering.key(asks, &stroke, false);
                answering.key_up(&stroke);
            }
            let Act::Cut(text, target) =
                answering.key(asks, &Keystroke::parse("ctrl-x").unwrap(), false)
            else {
                panic!("Ctrl+X should cut the selected text");
            };
            answering.key(asks, &Keystroke::parse("end").unwrap(), false);
            assert!(answering.commit_text(None, "!"));
            assert_eq!(answering.confirm(&ask), Act::Kept);

            tabs.parked.insert(a.clone(), Parked {
                camera: None,
                fitted: None,
                drafts: answering.take_drafts(),
                texts: Texts::default(),
                screens: Screens::default(),
            });
            tabs.activate(b.clone(), None, "B".into(), false);
            answering.install(std::slice::from_ref(&other), (2, 0));
            answering.begin(&other);
            assert!(answering.commit_text(None, "B's answer"));
            let lost = refused.then(|| Pasted::exact(text));
            tabs.settle_cut(&mut answering, Some(&a), target, lost);
            assert_eq!(answering.answer(&other).unwrap().note.as_deref(), Some("B's answer"));

            drop(answering.take_drafts());
            let parked = tabs.activate(a.clone(), None, "A".into(), false).unwrap();
            answering.restore_drafts(parked.drafts);
            answering.install(asks, (3, 0));
            assert_eq!(answering.confirm(&ask), Act::Changed);
            assert!(answering.can_send(&ask));
            assert_eq!(answering.confirm(&ask), Act::Send(ask.id.clone()));
            assert_eq!(answering.answer(&ask).unwrap().note.as_deref(), Some(expected));
        }
    }

    #[test]
    fn saved_view_restores_zoom_and_pan_without_opt_in_to_expanded_zoom() {
        let saved = SavedViewport { zoom: 0.25, offset: [109., -501.] };
        let mut camera = Camera::default();
        saved.restore(&mut camera, [400., 225.]);
        assert_eq!(SavedViewport::of(camera), saved);
        let zoomed = SavedViewport { zoom: 2., offset: [200., 125.] };
        zoomed.restore(&mut camera, [400., 225.]);
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(camera.world([400., 225.]), [100., 50.]);
    }

    #[test]
    fn tab_chords_do_not_take_digits_from_text_or_alternate_bindings() {
        let mut command = Keystroke::parse("9").unwrap();
        command.modifiers.platform = true;
        assert_eq!(tab_shortcut(&command), Some(8));
        assert_eq!(tab_shortcut(&Keystroke::parse("ctrl-1").unwrap()), Some(0));
        for chord in ["1", "ctrl-0", "ctrl-shift-2", "ctrl-alt-3"] {
            assert_eq!(tab_shortcut(&Keystroke::parse(chord).unwrap()), None);
        }
    }

    #[test]
    fn backoff_starts_short_and_caps() {
        assert_eq!((0..8).map(|i| retry_delay(i).as_secs()).collect::<Vec<_>>(), [1, 2, 4, 8, 16, 30, 30, 30]);
    }
}
