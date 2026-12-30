//! What an agent on a board asks of the app that shows it: to type a prompt into a terminal, to
//! read a terminal's screen, what the user sees, a picture of the board or of the window, and how
//! large something is as this app draws it.
//! The host passes the calls on over a [`ClientLink`], one for each tab, also for the tabs in the
//! background, whose agents work on.

use super::text_measure::TextMeasure;
use super::board_picture::Painter;
use super::terminal_view::LentScreen;
use super::view_render::{Ask, Studio, Watched, encoded};
use super::web_engine::{ASKED, Fault, find_browser, within};
use super::web_tiles::trouble;
use super::{Availability, Viewer, board_tabs::BoardKey, composer::rfc3339};
use crate::offscreen;
use crate::palette;
use crate::settings;
use crate::terminal::{
    MENTION_PASTE_MODE_OFF, MENTION_PASTE_NOT_READY, NoBlock, PasteHold, PastePermit, PasteReceipt, PendingPaste, REMEMBERED, Snapshot, Status,
    Tail, TerminalSession,
};
use crate::terminal_pty::{AttachFailure, TerminalHost};
use easl_desktop::{
    BoardObject, Frame, Kind, Scene, TransportError,
    client_link::{Call, ClientLink, Failure, Identity, Pusher, Reply, Service},
};
use gpui::{AsyncApp, Context, FrameReader, Task, WeakEntity, Window};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Value, json};
use smol::{
    channel::{Receiver, Sender},
    lock::Semaphore,
};
use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Under the 10 s in which the host gives up on a call to a terminal, so that the caller hears why.
const TERMINAL_TIMEOUT: Duration = Duration::from_millis(8500);
/// How often a call looks again at a terminal that is attaching, and at one that the user writes in.
const LOOK_AGAIN: Duration = Duration::from_millis(40);
const UNSENT_AGAIN: Duration = Duration::from_millis(150);
/// How long the host counts as there after it was last heard.
const HEARD: Duration = Duration::from_secs(1);
/// How long a terminal attached for a call stays so for the next one: an agent that prompts
/// another then reads its answer.
const KEEP_HIDDEN: Duration = Duration::from_secs(45);
const MAX_HIDDEN: usize = 12;
/// How many terminals the pictures of boards read at once, of those.
const PICTURED: usize = 8;
/// A terminal's lines remembered from before a prompt, for `agent.read` `since: "prompt"`.
const MARK_LINES: usize = 400;
const READ_LINES: usize = 100;
const MAX_READ_LINES: usize = 2000;

/// How long a page gets to be laid out: under the 25 s in which the host gives up.
const PAGE_TIMEOUT: Duration = Duration::from_secs(23);
/// A new HTML tile's width.
const PAGE_WIDTH: f64 = 640.;

/// The calls the window answers, of `object.reload` a diagram's, and the two that take a renderer which can draw
/// without a window.
const SERVED: &[&str] = &["agent.prompt", "agent.read", "view.get", "view.show", "object.reload"];
const WITH_PICTURES: &[&str] = &["view.render", "view.snapshot"];
/// The call that it answers with a browser.
const WITH_PAGES: &[&str] = &["object.measure"];

/// Where a board's terminals run, and how large they are.
#[derive(Clone, Default, PartialEq)]
pub(super) struct Places {
    merged: Vec<String>,
    home: Option<String>,
    terminals: HashMap<String, Place>,
}

#[derive(Clone, PartialEq)]
struct Place {
    host: Option<String>,
    frame: Frame,
    content_zoom: f64,
    /// Its agent reports its turns, so `agent.wait` can tell when a prompt is done.
    reports: bool,
}

impl Place {
    fn of(object: &BoardObject) -> Self {
        Self {
            host: object.terminal_host.clone(),
            frame: object.frame,
            content_zoom: object.content_zoom,
            reports: object.terminal_lifecycle().is_some_and(|state| state != "unknown"),
        }
    }

    fn holds(&self, object: &BoardObject) -> bool {
        self.host == object.terminal_host && self.frame == object.frame && self.content_zoom == object.content_zoom
            && self.reports == object.terminal_lifecycle().is_some_and(|state| state != "unknown")
    }
}

impl Places {
    /// Those of the board with these `objects`: `old` while it still says the same, so that nothing
    /// is built to compare.
    pub(super) fn of<'a, I: Iterator<Item = &'a BoardObject>>(
        old: &Arc<Self>, merged: &[String], home: Option<&str>, objects: impl Fn() -> I,
    ) -> Arc<Self> {
        let terminals = || objects().filter(|object| object.kind == Kind::Terminal);
        if old.merged == merged && old.home.as_deref() == home && old.terminals.len() == terminals().count()
            && terminals().all(|object| old.terminals.get(&object.id).is_some_and(|place| place.holds(object)))
        {
            return old.clone();
        }
        Arc::new(Self {
            merged: merged.to_vec(),
            home: home.map(str::to_owned),
            terminals: terminals().map(|object| (object.id.clone(), Place::of(object))).collect(),
        })
    }
}

struct Attached {
    link: ClientLink,
    live: bool,
    /// The connection to the host, once it knows this app.
    host: Option<Pusher>,
}

/// A terminal attached out of sight for a call.
struct Hidden {
    session: TerminalSession,
    used: Instant,
    /// The picture that it was attached for has it, so it can go before any other.
    spare: bool,
}

/// A terminal's text from just before the last prompt this app typed into it.
struct Mark {
    tail: Arc<Tail>,
    /// Which attachment read it: another one's lines may stand elsewhere.
    session: usize,
}

#[derive(Default)]
pub(super) struct AgentCalls {
    identity: Arc<OnceLock<Arc<Identity>>>,
    services: Vec<Arc<dyn Service>>,
    boards: HashMap<BoardKey, Attached>,
    /// Links whose worker may still run.
    workers: Vec<Receiver<()>>,
    hidden: HashMap<(BoardKey, String), Hidden>,
    marks: HashMap<(BoardKey, String), Mark>,
    sweep: Option<Task<()>>,
    calls: Option<Task<()>>,
    window_active: bool,
    /// The turns of the pages that the calls have laid out or drawn.
    pages: Option<Arc<Semaphore>>,
    /// The viewer that draws the boards' pictures.
    painter: Painter,
}

/// Hands the calls that need the window to the UI thread, with when they came.
struct AppService {
    calls: Sender<(Call, Reply, Instant)>,
    links: Sender<Pusher>,
    /// There is a browser to lay out pages.
    pages: Arc<OnceLock<bool>>,
}

impl Service for AppService {
    fn serves(&self) -> Vec<&'static str> {
        let mut serves = SERVED.to_vec();
        if offscreen::DRAWS {
            serves.extend(WITH_PICTURES);
        }
        if self.pages.get() == Some(&true) {
            serves.extend(WITH_PAGES);
        }
        serves
    }

    /// The reload of a page is for a browser.
    fn takes(&self, call: &Call) -> bool {
        if call.method == "object.reload" { is_diagram(call) } else { self.serves().contains(&call.method.as_str()) }
    }

    fn attached(&self, link: &Pusher) {
        let _ = self.links.try_send(link.clone());
    }

    fn call(&self, call: Call, reply: Reply) {
        // A window that is gone drops the reply, which says so.
        let _ = self.calls.try_send((call, reply, Instant::now()));
    }
}

fn is_diagram(call: &Call) -> bool {
    #[derive(Deserialize)]
    struct Reload {
        #[serde(rename = "_diagram")]
        diagram: Option<IgnoredAny>,
    }

    call.parse::<Reload>().is_ok_and(|reload| reload.diagram.is_some())
}

impl AgentCalls {
    /// Adds what else answers the hosts' calls. Only before [`Viewer::start_agent_calls`] returns to
    /// the event loop: a link takes the services there are as it starts.
    pub(super) fn add(&mut self, service: Arc<dyn Service>) {
        self.services.push(service);
    }

    /// Who this app is to the hosts, once it is read.
    pub(super) fn identity(&self) -> Arc<OnceLock<Arc<Identity>>> {
        self.identity.clone()
    }

    /// The connection to the host of an open board.
    pub(super) fn link(&self, key: &BoardKey) -> Option<Pusher> {
        self.boards.get(key)?.host.clone().filter(|link| !link.is_closed())
    }

    fn page_turns(&mut self) -> Arc<Semaphore> {
        self.pages.get_or_insert_with(|| Arc::new(Semaphore::new(ASKED))).clone()
    }

    pub(super) fn window_active(&mut self, active: bool) {
        self.window_active = active;
    }

    /// The user did something in the window.
    pub(super) fn acted(&self) {
        self.boards.values().for_each(|board| board.link.acted());
    }

    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        self.calls = None;
        self.sweep = None;
        self.boards.clear();
        let sessions: Vec<_> = self.hidden.drain().map(|(_, hidden)| hidden.session).collect();
        let workers = std::mem::take(&mut self.workers);
        let painter = self.painter.stop();
        async move {
            painter.await;
            for worker in workers {
                let _ = worker.recv().await;
            }
            if !sessions.is_empty() {
                smol::unblock(move || {
                    for session in &sessions {
                        session.stop();
                    }
                    sessions.into_iter().for_each(TerminalSession::join);
                })
                .await;
            }
        }
    }

    fn retire_hidden(&mut self, now: Instant) -> Option<Instant> {
        self.hidden.retain(|_, hidden| {
            now < hidden.used + KEEP_HIDDEN && !hidden.session.is_finished()
                || !matches!(hidden.session.paste_hold(now), PasteHold::None)
        });
        self.hidden.values().map(|hidden| (hidden.used + KEEP_HIDDEN).max(now + Duration::from_secs(1))).min()
    }
}

#[derive(Deserialize)]
struct PromptParams {
    target: String,
    text: String,
    /// The user's own prompt, from a composer.
    #[serde(default)]
    composer: bool,
}

#[derive(Deserialize)]
struct ReadParams {
    target: String,
    lines: Option<usize>,
    since: Option<String>,
    block: Option<Value>,
}

#[derive(Deserialize)]
struct MeasureParams {
    #[serde(rename = "type")]
    kind: String,
    props: Value,
    width: Option<f64>,
}

#[derive(Deserialize)]
struct ShowParams {
    id: String,
    /// The tile that it was opened from.
    source: Option<String>,
}

#[derive(Deserialize)]
struct SnapshotParams {
    /// The picture goes into the reply, and the host writes the file.
    #[serde(default)]
    inline: bool,
    format: Option<String>,
}

/// A session's answer with its lines, once it comes, and which session it is.
type Asked = (Receiver<Arc<Tail>>, usize);

/// What became of one look at a terminal.
enum Look<T> {
    Done(T),
    /// It is attaching. True: only for this call.
    Attaching(bool),
}

/// What became of a prompt.
enum Queued {
    Writes(PasteReceipt),
    /// The user writes there.
    Written,
    /// The host has not been heard for a while.
    Unheard,
    Attaching,
}

impl Viewer {
    /// Starts to serve the boards' hosts, each as soon as its tab is live.
    pub(super) fn start_agent_calls(&mut self, dir: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let (send, calls) = smol::channel::unbounded();
        let (links, attached) = smol::channel::unbounded();
        let pages = Arc::<OnceLock<bool>>::default();
        // First, so that it sees every reload.
        self.agent_calls.services.insert(0, Arc::new(AppService { calls: send, links, pages: pages.clone() }));
        self.agent_calls.services.push(Arc::new(TextMeasure::new(cx.text_system().clone())));
        self.agent_calls.window_active = window.is_window_active();
        self.agent_calls.calls = Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok((call, reply, came)) = calls.recv().await {
                if this.update_in(cx, |viewer, window, cx| viewer.answer_call(call, reply, came, window, cx)).is_err() {
                    break;
                }
            }
        }));
        cx.spawn(async move |this, cx| {
            while let Ok(link) = attached.recv().await {
                if this.update(cx, |viewer, cx| viewer.host_attached(link, cx)).is_err() {
                    break;
                }
            }
        }).detach();
        cx.observe_self(|viewer, cx| {
            viewer.kept.asked = true;
            viewer.sync_agent_calls(cx);
        }).detach();
        let slot = self.agent_calls.identity.clone();
        cx.spawn(async move |this, cx| {
            let (identity, browser) = smol::unblock(move || (Identity::claim(dir.as_deref()), find_browser().is_ok())).await;
            let _ = pages.set(browser);
            let _ = slot.set(Arc::new(identity));
            // The tiles say who draws them, and the links start.
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Keeps one link for each tab. It runs after every change of the viewer, so it only compares
    /// while nothing changed.
    pub(super) fn sync_agent_calls(&mut self, cx: &mut Context<Self>) {
        let calls = &mut self.agent_calls;
        let Some(identity) = calls.identity.get() else { return };
        if settings::get().serve_agents == Some(false) {
            calls.boards.clear();
            calls.hidden.clear();
            calls.marks.clear();
            return;
        }
        let shown_live = matches!(self.availability, Availability::Live);
        let mut kept = 0;
        for tab in self.board_tabs.open_tabs() {
            let live = if tab.shown { shown_live } else { tab.live };
            if !calls.boards.contains_key(tab.key) {
                if !live {
                    continue;
                }
                let (link, worker) = ClientLink::new(
                    tab.key.link().clone(), tab.key.board(), identity.clone(), calls.services.clone(),
                );
                let (alive, ended) = smol::channel::bounded(1);
                cx.background_executor().spawn(async move {
                    let _alive: Sender<()> = alive;
                    worker.await;
                }).detach();
                calls.workers.retain(|worker| !worker.is_closed());
                calls.workers.push(ended);
                calls.boards.insert(tab.key.clone(), Attached { link, live, host: None });
            }
            kept += 1;
            let board = calls.boards.get_mut(tab.key).unwrap();
            if live && !board.live {
                board.link.reopened();
            }
            board.live = live;
            // A link that comes back is not the user who comes back.
            let there = calls.window_active && tab.shown;
            if live || !there {
                board.link.set_focused(there);
            }
        }
        if kept != calls.boards.len() {
            let open: Vec<_> = self.board_tabs.open_tabs().map(|tab| tab.key).collect();
            calls.boards.retain(|key, _| open.contains(&key));
            calls.marks.retain(|(key, _), _| open.contains(&key));
        }
        // What is still to be typed into a terminal goes with its tile.
        calls.hidden.retain(|(key, id), _| {
            self.board_tabs.open_tabs().any(|tab| tab.key == key && tab.places.terminals.contains_key(id))
        });
    }

    fn host_attached(&mut self, link: Pusher, cx: &mut Context<Self>) {
        let ours = |(key, _): &(&BoardKey, &mut Attached)| key.board() == link.board() && key.link() == link.host();
        if let Some((_, board)) = self.agent_calls.boards.iter_mut().find(ours) {
            board.host = Some(link.clone());
            self.graphs_attached(&link, cx);
        }
    }

    fn answer_call(&mut self, call: Call, reply: Reply, came: Instant, window: &mut Window, cx: &mut Context<Self>) {
        // Several calls may have waited for this turn, and their connection may be gone.
        if reply.is_closed() {
            return;
        }
        let tab = |key: &&BoardKey| key.board() == call.board() && key.link() == call.link.host();
        let Some(key) = self.agent_calls.boards.keys().find(tab).cloned() else {
            return reply.error("unavailable", format!("board {} is not open in this app", call.board()));
        };
        match call.method.as_str() {
            "view.get" => reply.finish(self.view_state(&key, window)),
            "view.show" => match call.parse::<ShowParams>() {
                Ok(ShowParams { id, source }) => {
                    self.reveal_opened(key, id, source, window, cx);
                    reply.finish(Ok(json!({})));
                }
                Err(failure) => reply.error(failure.code, failure.message),
            },
            "agent.prompt" => match call.parse::<PromptParams>() {
                Ok(params) => {
                    let link = call.link.clone();
                    self.serve(reply, cx, async move |this, cx| type_prompt(this, cx, key, params, link, came).await);
                }
                Err(failure) => reply.error(failure.code, failure.message),
            },
            "agent.read" => match call.parse::<ReadParams>() {
                Ok(params) => {
                    let link = call.link.clone();
                    self.serve(reply, cx, async move |this, cx| read_terminal(this, cx, key, params, link).await);
                }
                Err(failure) => reply.error(failure.code, failure.message),
            },
            "object.measure" => match call.parse::<MeasureParams>() {
                Ok(params) => self.measure_page(&key, params, reply, cx),
                Err(failure) => reply.error(failure.code, failure.message),
            },
            "view.render" => match call.parse::<Ask>() {
                Ok(ask) => self.render_board(&key, ask, reply, window, cx),
                Err(failure) => reply.error(failure.code, failure.message),
            },
            "view.snapshot" => match call.parse::<SnapshotParams>() {
                Ok(params) => self.snapshot(key, params, reply, window, cx),
                Err(failure) => reply.error(failure.code, failure.message),
            },
            "object.reload" => self.build_graph(&key, &call, reply, cx),
            method => reply.error("unsupported", format!("this app does not serve {method}")),
        }
    }

    fn serve(
        &self, reply: Reply, cx: &Context<Self>,
        work: impl AsyncFnOnce(&WeakEntity<Self>, &mut AsyncApp) -> Result<Value, Failure> + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            // The caller of a call whose connection is gone hears that it failed, and may send it again.
            // So the work ends there, which takes back a prompt whose first byte is not written yet.
            let gone = async {
                reply.closed().await;
                None
            };
            let done = smol::future::or(gone, async { Some(work(&this, cx).await) }).await;
            if let Some(result) = done {
                reply.finish(result);
            }
        })
        .detach();
    }

    /// `object.measure` of a page, as this app draws it. The host measures everything else itself.
    fn measure_page(&mut self, key: &BoardKey, params: MeasureParams, reply: Reply, cx: &Context<Self>) {
        if params.kind != "html" {
            return reply.error("unsupported", format!("this app measures html objects only, not {}", params.kind));
        }
        let width = params.width.unwrap_or(PAGE_WIDTH);
        if !(width.is_finite() && width > 0.) {
            return reply.error("invalid_params", "width must be a positive number");
        }
        let turns = self.agent_calls.page_turns();
        let measure = self.web.measure(key.link().clone(), key.board(), params.props, width);
        cx.background_executor().spawn(async move {
            let measured = within(PAGE_TIMEOUT, async {
                let _turn = turns.acquire().await;
                measure.await
            })
            .await
            .unwrap_or(Err(Fault::Slow));
            reply.finish(measured.map(|[w, h]| json!({"w": w, "h": h}))
                .map_err(|fault| Failure::unavailable(format!("cannot measure the page: {}", trouble(&fault)))));
        })
        .detach();
    }

    /// `view.render`. The board comes from its host, as its tab may be in the background.
    fn render_board(&mut self, key: &BoardKey, ask: Ask, reply: Reply, window: &Window, cx: &Context<Self>) {
        let studio = self.studio(key, window.scale_factor(), cx);
        let board = key.board().to_owned();
        cx.background_executor().spawn(async move {
            let gone = async {
                reply.closed().await;
                None
            };
            let done = smol::future::or(gone, async { Some(within(ask.limit(), studio.render(&board, &ask)).await) }).await;
            if let Some(drawn) = done {
                reply.finish(drawn.unwrap_or_else(|| Err(Failure::unavailable("the board was not drawn in time"))));
            }
        })
        .detach();
    }

    /// What a picture of the board takes from this window, whose display has `scale`.
    pub(super) fn studio(&mut self, key: &BoardKey, scale: f32, cx: &Context<Self>) -> Studio {
        let (terminals, watched) = smol::channel::unbounded::<Watched>();
        let turns = Arc::new(Semaphore::new(PICTURED));
        let board = key.clone();
        cx.spawn(async move |this, cx| {
            while let Ok(Watched { id, until, reply }) = watched.recv().await {
                let (turns, key) = (turns.clone(), board.clone());
                let _ = this.update(cx, |_, cx| cx.spawn(async move |this, cx| {
                    let _turn = turns.acquire().await;
                    let screen = terminal_screen(&this, cx, &key, &id, until).await;
                    let _ = reply.try_send(screen.map_err(|failure| failure.message));
                }).detach());
            }
        })
        .detach();
        Studio {
            engine: self.web.engine(),
            painter: self.agent_calls.painter.clone(),
            turns: self.agent_calls.page_turns(),
            display: scale,
            link: key.link().clone(),
            left: self.web.left(key.link(), key.board()),
            scrolled: if self.shown_scene(key).is_some() { self.scrolled() } else { HashMap::new() },
            terminals,
        }
    }

    /// `view.snapshot`: this window as the user sees it.
    fn snapshot(&self, key: BoardKey, params: SnapshotParams, reply: Reply, window: &Window, cx: &Context<Self>) {
        // An agent looks at what it has just written, which has to come and to be drawn first.
        const DRAWN: Duration = Duration::from_millis(50);
        if !params.inline {
            return reply.error("unsupported", "this easld wants a file on the app's own machine: update easld");
        }
        let window = window.window_handle();
        self.serve(reply, cx, async move |this, cx| {
            cx.background_executor().timer(DRAWN).await;
            let taken = window.update(cx, |_, window, cx| this.read_with(cx, |viewer, _| viewer.window_picture(&key, window)));
            let (mut said, read) = taken.flatten().map_err(|_| window_closed())??;
            let format = params.format.unwrap_or_else(|| "png".into());
            cx.background_executor().spawn(async move {
                let picture = smol::unblock(read).await
                    .map_err(|err| Failure::unavailable(format!("the window's picture cannot be read: {err:#}")))?;
                let (width, height) = picture.dimensions();
                (said["width"], said["height"]) = (width.into(), height.into());
                said["data"] = encoded(picture, &format)?.into();
                said["format"] = format.into();
                Ok(said)
            }).await
        });
    }

    /// The frame that the window shows, and what is where on it. Nothing is drawn for it.
    fn window_picture(&self, key: &BoardKey, window: &Window) -> Result<(Value, FrameReader), Failure> {
        let scene = self.shown_scene(key).ok_or_else(|| Failure::unavailable(format!(
            "board {} is in a tab that is not shown now, so the window has no picture of it: view.render draws it", key.board(),
        )))?;
        let read = window.capture()
            .map_err(|err| Failure::unavailable(format!("the window's picture cannot be read: {err:#}")))?;
        let (zoom, pixels) = (self.camera.zoom(), f64::from(window.scale_factor()));
        let ([x, y], size) = (self.camera.world([0., 0.]), window.viewport_size());
        let board = self.viewport(window);
        let objects: Vec<_> = scene.on_board().filter_map(|object| {
            let frame = self.camera.screen_frame(object.drawable_frame()?);
            let [left, top] = [frame.x.max(board.x), frame.y.max(board.y)];
            let [right, bottom] = [(frame.x + frame.w).min(board.x + board.w), (frame.y + frame.h).min(board.y + board.h)];
            (left < right && top < bottom).then(|| {
                let [x, y] = [left, top].map(|at| (at * pixels).floor());
                let [w, h] = [(right * pixels).ceil() - x, (bottom * pixels).ceil() - y];
                json!({"id": object.id, "type": object.kind.as_str(), "state": "rendered", "pixelRect": {"x": x, "y": y, "w": w, "h": h}})
            })
        }).collect();
        Ok((json!({
            "viewport": {
                "rect": {"x": x, "y": y, "w": f64::from(size.width) / zoom, "h": f64::from(size.height) / zoom}, "zoom": zoom,
            },
            "scale": pixels * zoom, "objects": objects,
        }), read))
    }

    /// `view.get`: what the user sees of the board.
    fn view_state(&self, key: &BoardKey, window: &Window) -> Result<Value, Failure> {
        let viewport = self.viewport(window);
        let shown = self.shown_scene(key);
        let camera = match shown {
            Some(_) => self.camera,
            None => self.board_tabs.parked_camera(key).ok_or_else(|| {
                Failure::unavailable(format!("board {} is in a tab that has not been shown yet", key.board()))
            })?,
        };
        let [x, y] = camera.world([viewport.x, viewport.y]);
        let zoom = camera.zoom();
        let mut state = json!({
            "board": key.board(),
            "viewport": {"rect": {"x": x, "y": y, "w": viewport.w / zoom, "h": viewport.h / zoom}, "zoom": zoom},
            "selection": [],
            "visible": shown.is_some(),
            "appearance": if palette::light() { "light" } else { "dark" },
        });
        if let Some(scene) = shown {
            let single = self.selection.single();
            state["selection"] = scene.on_board().map(|object| object.id.as_str())
                .filter(|id| self.selection.contains(id)).collect();
            if let Some(target) = self.composer.mention_target(scene, self.terminals.typing(), single) {
                state["promptTarget"] = target.into();
            }
            let focused = self.terminals.typing().or_else(|| single.filter(|_| self.browsers.typing(single)));
            if let Some(tile) = focused.filter(|_| self.agent_calls.window_active) {
                state["focused"] = tile.into();
            }
            if let Some(group) = &self.entered_group {
                state["enteredGroup"] = group.as_str().into();
            }
        }
        Ok(state)
    }

    fn shown_scene(&self, key: &BoardKey) -> Option<&Scene> {
        self.scene.as_ref().filter(|scene| scene.board == key.board() && self.board_tabs.active_key() == Some(key))
    }

    /// The session of terminal `id`: its tile's, else one attached out of sight, started here if
    /// there is none. `Err(true)` is one just started for this call.
    fn terminal_for_call(&mut self, key: &BoardKey, id: &str) -> Result<Result<&TerminalSession, bool>, Failure> {
        let not_found = || Failure::new("not_found", format!("terminal {id} is not on this app's board {}", key.board()));
        let (place, merged, home) = match self.shown_scene(key) {
            Some(scene) => {
                let object = scene.terminal(id).ok_or_else(not_found)?;
                (Place::of(object), scene.merged.clone(), scene.terminal_home.clone())
            }
            None => {
                let tab = self.board_tabs.open_tabs().find(|tab| tab.key == key).ok_or_else(not_found)?;
                let place = tab.places.terminals.get(id).ok_or_else(not_found)?;
                (place.clone(), tab.places.merged.clone(), tab.places.home.clone())
            }
        };
        let shown = self.shown_scene(key).is_some();
        if shown && self.terminals.is_restarting(id) {
            return Err(Failure::new("conflict", format!("terminal {id} is restarting")));
        }
        // The tile's own session: one attached for a call beside it would only repeat its work.
        if shown && self.terminals.session(id).is_some_and(|session| !session.is_finished()) {
            let session = self.terminals.session(id).unwrap();
            return Ok(if session.ready() { Ok(session) } else { Err(false) });
        }
        let slot = (key.clone(), id.to_owned());
        let now = Instant::now();
        if let Some(hidden) = self.agent_calls.hidden.get(&slot)
            && let Status::Unavailable(AttachFailure::Permanent(why) | AttachFailure::Transient(why)) = hidden.session.snapshot().status
        {
            self.agent_calls.hidden.remove(&slot);
            return Err(Failure::unavailable(format!("terminal {id}: {why}")));
        }
        if self.agent_calls.hidden.get(&slot).is_some_and(|hidden| {
            hidden.session.misdrawn() && matches!(hidden.session.paste_hold(now), PasteHold::None)
        }) {
            self.agent_calls.hidden.remove(&slot);
        }
        if !self.agent_calls.hidden.contains_key(&slot) {
            let unavailable = |why: String| Failure::unavailable(format!("terminal {id}: {why}"));
            self.agent_calls.retire_hidden(now);
            if self.agent_calls.hidden.len() >= MAX_HIDDEN {
                let idle = self.agent_calls.hidden.iter()
                    .filter(|(_, hidden)| hidden.spare || hidden.used + TERMINAL_TIMEOUT < now)
                    .min_by_key(|(_, hidden)| (!hidden.spare, hidden.used))
                    .map(|(slot, _)| slot.clone())
                    .ok_or_else(|| unavailable("too many terminals are being read at once".into()))?;
                self.agent_calls.hidden.remove(&idle);
            }
            let attach = TerminalHost::from_link(key.link())
                .ok_or_else(|| unavailable("a custom relay reaches no terminal".into()))?
                .attach(key.board(), id, place.host.as_deref(), &merged, home.as_deref())
                .map_err(unavailable)?;
            // Nothing draws it, so nothing needs to hear of its output.
            let (wake, _) = smol::channel::bounded(1);
            let session = TerminalSession::start_for_paste(attach, self.terminals.hidden_size(place.frame, place.content_zoom), wake)
                .map_err(unavailable)?;
            self.agent_calls.hidden.insert(slot, Hidden { session, used: now, spare: false });
            return Ok(Err(true));
        }
        let hidden = self.agent_calls.hidden.get_mut(&slot).unwrap();
        (hidden.used, hidden.spare) = (now, false);
        Ok(if hidden.session.ready() { Ok(&hidden.session) } else { Err(false) })
    }

    /// Lets the terminals attached for calls go once nobody has used them for a while.
    fn sweep_hidden(&mut self, cx: &Context<Self>) {
        if self.agent_calls.sweep.is_some() {
            return;
        }
        self.agent_calls.sweep = Some(cx.spawn(async move |this, cx| {
            while let Ok(Some(next)) = this.update(cx, |viewer, _| {
                let next = viewer.agent_calls.retire_hidden(Instant::now());
                if next.is_none() {
                    viewer.agent_calls.sweep = None;
                }
                next
            }) {
                smol::Timer::at(next).await;
            }
        }));
    }

    /// The last `lines` lines of a terminal, asked of its session.
    fn look_at_terminal(
        &mut self, key: &BoardKey, id: &str, lines: usize, cx: &Context<Self>,
    ) -> Result<Look<Asked>, Failure> {
        let look = match self.terminal_for_call(key, id)? {
            Ok(session) => Look::Done((session.tail(lines), session.serial())),
            Err(fresh) => Look::Attaching(fresh),
        };
        self.sweep_hidden(cx);
        Ok(look)
    }

    /// `tail` is the terminal as it reads `now`, and `heard` when the host was last there.
    fn queue_prompt(
        &mut self, key: &BoardKey, prompt: &PromptParams, tail: &Tail, now: Instant, heard: Instant, deadline: Instant,
    ) -> Result<Queued, Failure> {
        let id = &prompt.target;
        let waits = self.composer.pastes_mentions_into(id)
            || self.shown_scene(key).is_some() && self.terminals.waits_for_image(id);
        // The composer's prompt is the user's own, sent at that moment: it goes in whatever stands
        // there, as the Mac app's does.
        if !prompt.composer && (waits || self.terminals.is_written_in(key, id, tail, now)) {
            return Ok(Queued::Written);
        }
        if now.saturating_duration_since(heard) >= HEARD {
            return Ok(Queued::Unheard);
        }
        let Ok(session) = self.terminal_for_call(key, id)? else { return Ok(Queued::Attaching) };
        let (permit, receipt) = PastePermit::new();
        session.queue_paste(PendingPaste::prompt(&prompt.text, deadline, permit))
            .map_err(|_| Failure::unavailable(format!("terminal {id} is not attached")))?;
        Ok(Queued::Writes(receipt))
    }

    fn terminal_focused(&self, key: &BoardKey, id: &str) -> bool {
        self.agent_calls.window_active && self.shown_scene(key).is_some() && self.terminals.typing() == Some(id)
    }

    fn terminal_place(&self, key: &BoardKey, id: &str) -> Option<Place> {
        match self.shown_scene(key) {
            Some(scene) => scene.terminal(id).map(Place::of),
            None => self.board_tabs.open_tabs().find(|tab| tab.key == key)?.places.terminals.get(id).cloned(),
        }
    }

    /// Asks the session of terminal `id` what that shows.
    fn look_at_screen(&mut self, key: &BoardKey, id: &str) -> Result<Look<(Receiver<Snapshot>, Place)>, Failure> {
        let place = self.terminal_place(key, id)
            .ok_or_else(|| Failure::new("not_found", format!("terminal {id} is not on this app's board {}", key.board())))?;
        Ok(match self.terminal_for_call(key, id)? {
            Ok(session) => Look::Done((session.screen(), place)),
            Err(fresh) => Look::Attaching(fresh),
        })
    }
}

fn window_closed() -> Failure {
    Failure::unavailable("the app's window closed")
}

/// A terminal's text once it is attached and, if it was attached just now, once its screen is
/// there: the host replays the session's screen and modes right after the attachment is ready.
async fn terminal_text(
    this: &WeakEntity<Viewer>, cx: &mut AsyncApp, key: &BoardKey, id: &str, lines: usize, deadline: Instant,
) -> Result<(Arc<Tail>, usize), Failure> {
    const SETTLE: Duration = Duration::from_millis(150);
    const SETTLED: Duration = Duration::from_millis(1500);
    // The host has it, or it would not have asked: one just made may not be on the board here yet.
    let arrives = Instant::now() + Duration::from_secs(2);
    let mut fresh = false;
    // What it last said, and when it first said something.
    let mut last: Option<(Arc<Tail>, Instant)> = None;
    loop {
        let look = this.update(cx, |viewer, cx| viewer.look_at_terminal(key, id, lines, cx)).map_err(|_| window_closed())?;
        let look = match look {
            Err(failure) if failure.code == "not_found" && Instant::now() < arrives => Look::Attaching(false),
            look => look?,
        };
        match look {
            Look::Done((tail, session)) => {
                // Its session may end between the question and the answer: the next look says why.
                if let Ok(tail) = tail.recv().await {
                    let now = Instant::now();
                    let first = last.as_ref().map_or(now, |(_, first)| *first);
                    // An agent at work redraws its screen all the time, so it is not waited for to stop.
                    let settled = !tail.lines.is_empty() && last.as_ref().is_some_and(|(before, _)| *before == tail);
                    if !fresh || settled || now >= first + SETTLED {
                        return Ok((tail, session));
                    }
                    last = Some((tail, first));
                }
                smol::Timer::after(SETTLE).await;
            }
            Look::Attaching(new) => {
                fresh |= new;
                smol::Timer::after(LOOK_AGAIN).await;
            }
        }
        if Instant::now() >= deadline {
            return Err(Failure::unavailable(format!("terminal {id} did not attach in time")));
        }
    }
}

/// What a terminal shows, for a picture of its board.
async fn terminal_screen(
    this: &WeakEntity<Viewer>, cx: &mut AsyncApp, key: &BoardKey, id: &str, deadline: Instant,
) -> Result<LentScreen, Failure> {
    loop {
        terminal_text(this, cx, key, id, READ_LINES, deadline).await?;
        let look = this.update(cx, |viewer, _| viewer.look_at_screen(key, id)).map_err(|_| window_closed())??;
        // Its session may end between the two: the next look says why.
        if let Look::Done((screen, place)) = look && let Ok(snapshot) = screen.recv().await {
            return this.update(cx, |viewer, _| {
                if let Some(hidden) = viewer.agent_calls.hidden.get_mut(&(key.clone(), id.to_owned())) {
                    hidden.spare = matches!(hidden.session.paste_hold(Instant::now()), PasteHold::None);
                }
                viewer.terminals.lend(snapshot, place.frame, place.content_zoom)
            }).map_err(|_| window_closed());
        }
    }
}

async fn type_prompt(
    this: &WeakEntity<Viewer>, cx: &mut AsyncApp, key: BoardKey, prompt: PromptParams, link: Pusher, came: Instant,
) -> Result<Value, Failure> {
    let deadline = came + TERMINAL_TIMEOUT;
    let mut heard = came;
    let id = prompt.target.as_str();
    if prompt.text.is_empty() {
        return Err(Failure::new("invalid_params", "the prompt has no text"));
    }
    let (receipt, tail, session) = loop {
        let (tail, session) = terminal_text(this, cx, &key, id, MARK_LINES, deadline).await?;
        let now = Instant::now();
        let queued = this.update(cx, |viewer, _| viewer.queue_prompt(&key, &prompt, &tail, now, heard, deadline))
            .map_err(|_| window_closed())??;
        match queued {
            Queued::Writes(receipt) => break (receipt, tail, session),
            Queued::Written if Instant::now() + UNSENT_AGAIN >= deadline => {
                return Err(Failure::new(
                    "conflict",
                    format!(
                        "the user is typing in terminal {id}, or left a line there that is not sent, so nothing was \
                         typed: the terminal takes prompts again once they send or clear it"
                    ),
                ));
            }
            Queued::Written => { smol::Timer::after(UNSENT_AGAIN).await; }
            // A link can be gone without a word, and the host then tells the caller that the prompt failed.
            Queued::Unheard => {
                smol::future::or(link.request("system.ping", json!({})), async {
                    smol::Timer::at(deadline).await;
                    Err(TransportError::Unconfirmed)
                })
                .await
                .map_err(|_| Failure::unavailable("the host is gone, so nothing was typed"))?;
                heard = Instant::now();
            }
            _ if Instant::now() >= deadline => {
                return Err(Failure::unavailable(format!("terminal {id} did not attach in time")));
            }
            _ => { smol::Timer::after(LOOK_AGAIN).await; }
        }
    };
    receipt.received().await.map_err(|why| {
        Failure::unavailable(match why {
            MENTION_PASTE_MODE_OFF => format!(
                "the program in terminal {id} takes no pasted text, and typed line breaks would run each line: send one line"
            ),
            MENTION_PASTE_NOT_READY => format!("terminal {id} is not attached"),
            _ => format!(
                "terminal {id} did not take the whole prompt. Some text may already be there: read the terminal before sending again"
            ),
        })
    })?;
    let submitted = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_secs() as i64);
    this.update(cx, |viewer, _| {
        let (focused, waitable) = (viewer.terminal_focused(&key, id), viewer.terminal_place(&key, id).is_some_and(|place| place.reports));
        viewer.agent_calls.marks.insert((key.clone(), id.to_owned()), Mark { tail, session });
        // Enter sent what stood there too.
        viewer.terminals.line_ended(&key, id);
        json!({
            "agent": {"focused": focused},
            "submittedAt": rfc3339(submitted),
            "waitable": waitable,
            "delivery": "typed",
        })
    })
    .map_err(|_| window_closed())
}

async fn read_terminal(
    this: &WeakEntity<Viewer>, cx: &mut AsyncApp, key: BoardKey, params: ReadParams, link: Pusher,
) -> Result<Value, Failure> {
    let deadline = Instant::now() + TERMINAL_TIMEOUT;
    let id = params.target.as_str();
    let block = params.block.filter(|block| !block.is_null());
    let since = params.since.is_some();
    let lines = params.lines.unwrap_or(if since || block.is_some() { MAX_READ_LINES } else { READ_LINES }).min(MAX_READ_LINES);
    if lines == 0 {
        return Err(Failure::new("invalid_params", "lines must be at least 1"));
    }
    if let Some(block) = block {
        let mut result = read_block(this, cx, &key, id, &block, lines, deadline).await?;
        result["agent"] = agent_entry(&link, id, deadline).await;
        result["agent"]["focused"] = this.read_with(cx, |viewer, _| viewer.terminal_focused(&key, id)).unwrap_or(false).into();
        return Ok(result);
    }
    let slot = (key.clone(), id.to_owned());
    let mark = |viewer: &Viewer| viewer.agent_calls.marks.get(&slot).map(|mark| (mark.tail.clone(), mark.session));
    if since && this.read_with(cx, |viewer, _| mark(viewer).is_none()).unwrap_or(true) {
        return Err(Failure::new(
            "not_found",
            format!("no agent.prompt has reached terminal {id} through this app since it started: read with lines instead"),
        ));
    }
    let reading = if since { MAX_READ_LINES } else { lines };
    let (tail, session) = terminal_text(this, cx, &key, id, reading, deadline).await?;
    let (focused, before) = this
        .read_with(cx, |viewer, _| (viewer.terminal_focused(&key, id), mark(viewer).filter(|_| since)))
        .map_err(|_| window_closed())?;
    let start = before.map(|(before, by)| tail.since(&before, by == session));
    // Without the place where the prompt went in, what there is, marked as part of the answer.
    let reply = &tail.lines[start.flatten().unwrap_or(0)..];
    let text = &reply[reply.len().saturating_sub(lines)..];
    let mut result = json!({"text": text.join("\n"), "lines": text.len()});
    if let Some(start) = start {
        result["truncated"] = (start.is_none() || text.len() < reply.len()).into();
    }
    result["agent"] = agent_entry(&link, id, deadline).await;
    result["agent"]["focused"] = focused.into();
    Ok(result)
}

/// `agent.read` with `block`: what a command printed that the terminal's shell has finished.
async fn read_block(
    this: &WeakEntity<Viewer>, cx: &mut AsyncApp, key: &BoardKey, id: &str, block: &Value, lines: usize, deadline: Instant,
) -> Result<Value, Failure> {
    let back = if block == "last" { Some(1) } else { block.as_i64().and_then(|n| usize::try_from(-n).ok()) };
    let back = back.filter(|back| (1..=REMEMBERED).contains(back)).ok_or_else(|| Failure::new("invalid_params", format!(
        "block must be \"last\" or a whole number from -1 (the last command) to -{REMEMBERED}: -2 is the one before the last",
    )))?;
    terminal_text(this, cx, key, id, 1, deadline).await?;
    let unattached = || Failure::unavailable(format!("terminal {id} is not attached"));
    let asked = this.update(cx, |viewer, _| {
        viewer.terminal_for_call(key, id).map(|session| session.ok().map(|session| session.block(back - 1)))
    }).map_err(|_| window_closed())??;
    let mut block = asked.ok_or_else(unattached)?.recv().await.map_err(|_| unattached())?;
    if matches!(block, Err(NoBlock::Unknown(_))) {
        // One attached for calls was there before the tile had its own, so it saw more commands end.
        let older = this.update(cx, |viewer, _| {
            let hidden = viewer.agent_calls.hidden.get_mut(&(key.clone(), id.to_owned()))?;
            hidden.used = Instant::now();
            Some(hidden.session.block(back - 1))
        }).map_err(|_| window_closed())?;
        if let Some(older) = older && let Ok(Ok(older)) = older.recv().await {
            block = Ok(older);
        }
    }
    let (command, output) = block.map_err(|why| match why {
        NoBlock::Unknown(0) => Failure::unavailable(format!(
            "no command has finished in terminal {id} since this app attached to it (its shell needs Ghostty's shell \
             integration): read with lines instead"
        )),
        NoBlock::Unknown(count) => Failure::new("not_found", format!(
            "terminal {id} has {count} finished command{} since this app attached to it: block goes back to -{count}",
            if count == 1 { "" } else { "s" },
        )),
        NoBlock::Gone(line) => Failure::unavailable(format!(
            "the output of {} is no longer in terminal {id} (cleared, or gone from its scrollback): read with lines instead",
            line.map_or_else(|| "that command".into(), |line| format!("`{line}`")),
        )),
    })?;
    let shown = &output[output.len().saturating_sub(lines)..];
    let mut ran = json!({"exit": command.exit, "durationMs": command.took.as_millis() as u64});
    if let Some(line) = command.line {
        ran["command"] = line.into();
    }
    let mut result = json!({"text": shown.join("\n"), "lines": shown.len(), "command": ran});
    if shown.len() < output.len() {
        result["truncated"] = true.into();
    }
    Ok(result)
}

/// The terminal as the host lists it. A host that does not say in time leaves what is known here:
/// the text is what the caller asked for.
async fn agent_entry(link: &Pusher, id: &str, deadline: Instant) -> Value {
    let listed = smol::future::or(async { link.request("agent.list", json!({})).await.ok() }, async {
        smol::Timer::at(deadline).await;
        None
    })
    .await;
    let entry = listed.and_then(|mut listed| {
        let agents = listed.get_mut("agents")?.as_array_mut()?;
        let index = agents.iter().position(|agent| agent["tile"] == id && agent["board"] == link.board())?;
        Some(agents.swap_remove(index))
    });
    entry.unwrap_or_else(|| json!({
        "tile": id, "board": link.board(), "root": "", "address": id, "kind": "unknown",
        "lifecycle": {"state": "unknown"}, "open": true,
    }))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use super::super::{
        Availability, Launch, Source, open, terminal_view::tests::record_terminal,
        tests::{keyboard_scene, press_viewer_key, with_keyboard_board},
    };
    use easl_desktop::{Follower, Link};
    use gpui::{KeyDownEvent, Keystroke, Modifiers, WindowHandle, WindowOptions};
    use smol::{io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader}, net::unix::{UnixListener, UnixStream}, stream::StreamExt as _};
    use std::os::unix::fs::PermissionsExt as _;

    fn terminal() -> Value {
        json!([{"id": "obj_term", "type": "terminal", "rev": 1, "z": 0,
            "frame": {"x": 0, "y": 0, "w": 320, "h": 180}, "props": {}}])
    }

    /// Shows the board as its host would open it, so that it has a tab.
    fn show(viewer: &mut Viewer, link: Link, scene: Scene, window: &mut Window, cx: &mut Context<Viewer>) -> BoardKey {
        viewer.updates = None;
        if viewer.live.replace(Follower::new(link)).is_none() {
            // A board that came without a host has no tab.
            viewer.scene = None;
        }
        viewer.availability = viewer.install_board_sample(scene, window, cx);
        assert!(matches!(viewer.availability, Availability::Live));
        viewer.board_tabs.active_key().unwrap().clone()
    }

    fn write(viewer: &mut Viewer, text: &str, window: &mut Window, cx: &mut Context<Viewer>) {
        for ch in text.chars() {
            let keystroke = Keystroke { key: ch.into(), key_char: Some(ch.into()), modifiers: Modifiers::default() };
            viewer.key_down(&KeyDownEvent {
                native_key_code: None, keystroke, is_held: false, prefer_character_input: false,
            }, window, cx);
        }
    }

    #[test]
    fn a_line_that_the_user_left_unsent_holds_an_agents_prompt_on_any_tab_and_however_old() {
        with_keyboard_board(terminal(), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let host = || Link::Socket("/fixture/lines.sock".into());
                let board = |id: &str| keyboard_scene(id, Some("o1"), terminal());
                let key = show(viewer, host(), board("brd_keyboard"), window, cx);
                let type_in = |viewer: &mut Viewer| {
                    let recorded = record_terminal(viewer, "obj_term");
                    viewer.selection.select("obj_term");
                    viewer.terminals.focus("obj_term".into());
                    recorded
                };
                let _typed = type_in(viewer);
                write(viewer, "git push --force", window, cx);

                let later = Instant::now() + Duration::from_secs(3600);
                let queue = |viewer: &mut Viewer, composer: bool, heard: Instant| {
                    let prompt = PromptParams { target: "obj_term".into(), text: "make".into(), composer };
                    viewer.queue_prompt(&key, &prompt, &Tail::default(), later, heard, later + TERMINAL_TIMEOUT)
                };
                assert!(matches!(queue(viewer, false, later), Ok(Queued::Written)), "typed into the line on its tile");
                show(viewer, host(), board("brd_other"), window, cx);
                assert!(matches!(queue(viewer, false, later), Ok(Queued::Written)), "typed into the line behind a tab");
                let behind = viewer.board_tabs.open_tabs().find(|tab| tab.key == &key).unwrap();
                assert!(behind.places.terminals.contains_key("obj_term"), "an agent hears that the terminal is gone");
                show(viewer, host(), board("brd_keyboard"), window, cx);
                let (writes, _stop) = type_in(viewer);
                assert!(matches!(queue(viewer, false, later), Ok(Queued::Written)), "the way back lost the line");

                press_viewer_key(viewer, window, cx, "ctrl-u");
                assert!(writes.try_recv().is_some());
                let silent = later - HEARD;
                assert!(matches!(queue(viewer, false, silent), Ok(Queued::Unheard)), "the host may be gone");
                assert!(writes.try_recv().is_none());
                assert!(matches!(queue(viewer, false, later), Ok(Queued::Writes(_))), "the line is cleared");
                write(viewer, "x", window, cx);
                assert!(matches!(queue(viewer, true, later), Ok(Queued::Writes(_))), "the user sends this one");
            }).unwrap();
        });
    }

    /// Accepts every attach at `socket`, and passes on the connection.
    fn host(socket: &std::path::Path, cx: &AsyncApp) -> Receiver<UnixStream> {
        let listener = UnixListener::bind(socket).unwrap();
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600)).unwrap();
        let (attached, links) = smol::channel::unbounded();
        cx.background_executor().spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let attached = attached.clone();
                smol::spawn(async move {
                    let mut lines = BufReader::new(stream.clone()).lines();
                    while let Some(Ok(line)) = lines.next().await {
                        let asked: Value = serde_json::from_str(&line).unwrap();
                        let answer = json!({"id": asked["id"], "ok": true, "result": {"client": "cli_1", "version": 2, "schema": "x"}});
                        if stream.clone().write_all(format!("{answer}\n").as_bytes()).await.is_err() {
                            return;
                        }
                        if asked["method"] == "client.attach" {
                            let _ = attached.try_send(stream.clone());
                        }
                    }
                })
                .detach();
            }
        })
        .detach();
        links
    }

    /// Waits until `done` gives something.
    async fn until<T>(
        viewer: WindowHandle<Viewer>, cx: &mut AsyncApp, what: &str, mut done: impl FnMut(&mut Viewer) -> Option<T>,
    ) -> T {
        let late = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(done) = viewer.update(cx, |viewer, _, _| done(viewer)).unwrap() {
                return done;
            }
            assert!(Instant::now() < late, "{what}");
            smol::Timer::after(Duration::from_millis(5)).await;
        }
    }

    /// Runs `test` on a window's own thread, to its end.
    fn run(test: impl AsyncFnOnce(WindowHandle<Viewer>, &mut AsyncApp) + 'static) {
        gpui_platform::headless().run(|cx| {
            let viewer = cx.open_window(WindowOptions::default(), |window, cx| {
                open(Launch { source: Source::Reply(Default::default()), board: Some("brd_a".into()), no_recent: true }, window, cx)
            }).unwrap();
            cx.spawn(async move |cx| {
                test(viewer, cx).await;
                cx.update(|cx| cx.quit());
            }).detach();
        });
    }

    #[test]
    fn a_call_waits_for_a_terminal_that_the_host_has_just_made() {
        run(async |viewer, cx| {
            let board = |objects: Value| keyboard_scene("brd_a", Some("o1"), objects);
            let host = || Link::Socket("/fixture/new.sock".into());
            let (key, this) = viewer.update(cx, |viewer, window, cx| {
                (show(viewer, host(), board(json!([])), window, cx), cx.weak_entity())
            }).unwrap();
            let (mut calls, deadline) = (cx.clone(), Instant::now() + TERMINAL_TIMEOUT);
            let mut read = std::pin::pin!(terminal_text(&this, &mut calls, &key, "obj_term", 10, deadline));
            assert!(smol::future::poll_once(&mut read).await.is_none(), "it gave up on the terminal at once");
            let _recorded = viewer.update(cx, |viewer, window, cx| {
                show(viewer, host(), board(terminal()), window, cx);
                record_terminal(viewer, "obj_term")
            }).unwrap();
            let answer = async {
                let asked = until(viewer, cx, "the terminal was never read", |viewer| {
                    viewer.terminals.session("obj_term")?.asked_tail()
                }).await;
                asked.try_send(Arc::new(Tail::default())).unwrap();
                smol::future::pending().await
            };
            assert!(smol::future::or(read, answer).await.is_ok());
        });
    }

    #[test]
    fn a_prompt_whose_caller_was_told_that_it_failed_is_not_typed_after_all() {
        run(async |viewer, cx| {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("s");
            let links = host(&socket, cx);
            let (key, (writes, _stop)) = viewer.update(cx, |viewer, window, cx| {
                let key = show(viewer, Link::Socket(socket), keyboard_scene("brd_a", Some("o1"), terminal()), window, cx);
                viewer.start_agent_calls(None, window, cx);
                (key, record_terminal(viewer, "obj_term"))
            }).unwrap();
            let call = json!({"id": "easld-1", "method": "agent.prompt", "params": {"target": "obj_term", "text": "make"}});
            let mut tail = None;
            for queued in [false, true] {
                let mut link = until(viewer, cx, "the app did not attach", |_| links.try_recv().ok()).await;
                link.write_all(format!("{call}\n").as_bytes()).await.unwrap();
                let asked = until(viewer, cx, "the prompt never came", |viewer| {
                    viewer.terminals.session("obj_term")?.asked_tail()
                }).await;
                if queued {
                    asked.try_send(Arc::new(Tail::default())).unwrap();
                    until(viewer, cx, "the prompt was not queued", |_| writes.paste_wanted()?.then_some(())).await;
                } else {
                    tail = Some(asked);
                }
                link.shutdown(std::net::Shutdown::Both).unwrap();
                until(viewer, cx, "the prompt is still to be typed", |viewer| {
                    viewer.agent_calls.boards[&key].link.reopened();
                    let dropped = if queued { writes.paste_wanted() == Some(false) } else { tail.as_ref()?.is_closed() };
                    dropped.then_some(())
                }).await;
            }
        });
    }
}
