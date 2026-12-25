//! What an agent on a board asks of the app that shows it: to type a prompt into a terminal, to
//! read a terminal's screen, what the user sees, and how large something is as this app draws it.
//! The host passes the calls on over a [`ClientLink`], one for each tab, also for the tabs in the
//! background, whose agents work on.

use super::text_measure::TextMeasure;
use super::web_engine::{Fault, find_browser, within};
use super::web_tiles::trouble;
use super::{Availability, Viewer, board_tabs::BoardKey, composer::rfc3339};
use crate::palette::Theme;
use crate::settings;
use crate::terminal::{
    MENTION_PASTE_MODE_OFF, MENTION_PASTE_NOT_READY, PasteHold, PastePermit, PasteReceipt, PendingPaste, Status, Tail,
    TerminalSession,
};
use crate::terminal_pty::{AttachFailure, TerminalHost};
use easl_desktop::{
    BoardObject, BoardSnapshot, Frame, Kind, Scene,
    client_link::{Call, ClientLink, Failure, Identity, Pusher, Reply, Service},
};
use gpui::{AsyncApp, Context, Task, WeakEntity, Window};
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
/// How often a call looks again at a terminal that is attaching, or that the user types in.
const LOOK_AGAIN: Duration = Duration::from_millis(40);
/// How long a terminal attached for a call stays so for the next one: an agent that prompts
/// another then reads its answer.
const KEEP_HIDDEN: Duration = Duration::from_secs(45);
const MAX_HIDDEN: usize = 8;
/// A terminal's lines remembered from before a prompt, for `agent.read` `since: "prompt"`.
const MARK_LINES: usize = 400;
const READ_LINES: usize = 100;
const MAX_READ_LINES: usize = 2000;

/// How long a page gets to be laid out: under the 25 s in which the host gives up.
const PAGE_TIMEOUT: Duration = Duration::from_secs(23);
/// Pages laid out at once.
const PAGES: usize = 2;
/// A new HTML tile's width.
const PAGE_WIDTH: f64 = 640.;

/// The calls the window answers. Not `view.render` or `view.snapshot`: on Linux, GPUI draws a scene
/// only into its own window.
const SERVED: &[&str] = &["agent.prompt", "agent.read", "view.get"];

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
    pub(super) fn of(board: &BoardSnapshot) -> Self {
        Self {
            merged: board.merged.clone(),
            home: board.terminal_home.clone(),
            terminals: terminals(board).map(|object| (object.id.clone(), Place::of(object))).collect(),
        }
    }

    /// Whether this is still what `board` says, without building another one to compare.
    pub(super) fn current(&self, board: &BoardSnapshot) -> bool {
        self.merged == board.merged
            && self.home == board.terminal_home
            && self.terminals.len() == terminals(board).count()
            && terminals(board).all(|object| self.terminals.get(&object.id).is_some_and(|place| place.holds(object)))
    }
}

fn terminals(board: &BoardSnapshot) -> impl Iterator<Item = &BoardObject> {
    board.objects.iter().filter(|object| object.kind == Kind::Terminal)
}

struct Attached {
    link: ClientLink,
    live: bool,
}

/// A terminal attached out of sight for a call.
struct Hidden {
    session: TerminalSession,
    used: Instant,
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
    measuring: Option<Arc<Semaphore>>,
}

/// Hands the calls that need the window to the UI thread.
struct AppService {
    calls: Sender<(Call, Reply)>,
    /// There is a browser to lay out pages.
    pages: Arc<OnceLock<bool>>,
}

impl Service for AppService {
    fn serves(&self) -> Vec<&'static str> {
        let mut serves = SERVED.to_vec();
        serves.extend(self.pages.get().is_some_and(|pages| *pages).then_some("object.measure"));
        serves
    }

    /// Also the reload of a diagram, which it only refuses: a service that reloads pages lists
    /// `object.reload`, and the host then asks this app for its call graphs too.
    fn takes(&self, call: &Call) -> bool {
        self.serves().contains(&call.method.as_str()) || is_diagram(call)
    }

    fn call(&self, call: Call, reply: Reply) {
        if is_diagram(&call) {
            return reply.error("unavailable", "this app computes no call graphs: only easl on a Mac does");
        }
        // A window that is gone drops the reply, which says so.
        let _ = self.calls.try_send((call, reply));
    }
}

fn is_diagram(call: &Call) -> bool {
    #[derive(Deserialize)]
    struct Reload {
        #[serde(rename = "_diagram")]
        diagram: Option<IgnoredAny>,
    }

    call.method == "object.reload" && call.parse::<Reload>().is_ok_and(|reload| reload.diagram.is_some())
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

    pub(super) fn window_active(&mut self, active: bool) {
        self.window_active = active;
    }

    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        self.calls = None;
        self.sweep = None;
        self.boards.clear();
        let sessions: Vec<_> = self.hidden.drain().map(|(_, hidden)| hidden.session).collect();
        let workers = std::mem::take(&mut self.workers);
        async move {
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

/// A session's answer with its lines, once it comes, and which session it is.
type Asked = (Receiver<Arc<Tail>>, usize);

/// What became of one look at a terminal.
enum Look<T> {
    Done(T),
    /// It is attaching. True: only for this call.
    Attaching(bool),
    Typing,
}

impl Viewer {
    /// Starts to serve the boards' hosts, each as soon as its tab is live.
    pub(super) fn start_agent_calls(&mut self, dir: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let (send, calls) = smol::channel::unbounded();
        let pages = Arc::<OnceLock<bool>>::default();
        // First, so that it sees every reload.
        self.agent_calls.services.insert(0, Arc::new(AppService { calls: send, pages: pages.clone() }));
        self.agent_calls.services.push(Arc::new(TextMeasure::new(cx.text_system().clone())));
        self.agent_calls.window_active = window.is_window_active();
        self.agent_calls.calls = Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok((call, reply)) = calls.recv().await {
                if this.update_in(cx, |viewer, window, cx| viewer.answer_call(call, reply, window, cx)).is_err() {
                    break;
                }
            }
        }));
        cx.observe_self(Self::sync_agent_calls).detach();
        let slot = self.agent_calls.identity.clone();
        cx.spawn(async move |this, cx| {
            let (identity, browser) = smol::unblock(move || (Identity::claim(dir.as_deref()), find_browser().is_ok())).await;
            let _ = pages.set(browser);
            let _ = slot.set(Arc::new(identity));
            let _ = this.update(cx, Self::sync_agent_calls);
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
                calls.boards.insert(tab.key.clone(), Attached { link, live });
            }
            kept += 1;
            let board = calls.boards.get_mut(tab.key).unwrap();
            if live && !board.live {
                board.link.reopened();
            }
            board.live = live;
            board.link.set_focused(calls.window_active && tab.shown && live);
        }
        if kept != calls.boards.len() {
            let open: Vec<_> = self.board_tabs.open_tabs().map(|tab| tab.key).collect();
            calls.boards.retain(|key, _| open.contains(&key));
            calls.hidden.retain(|(key, _), _| open.contains(&key));
            calls.marks.retain(|(key, _), _| open.contains(&key));
        }
    }

    fn answer_call(&mut self, call: Call, reply: Reply, window: &mut Window, cx: &mut Context<Self>) {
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
            "agent.prompt" => match call.parse::<PromptParams>() {
                Ok(params) => self.serve(reply, cx, async move |this, cx| type_prompt(this, cx, key, params).await),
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
            method => reply.error("unsupported", format!("this app does not serve {method}")),
        }
    }

    fn serve(
        &self, reply: Reply, cx: &Context<Self>,
        work: impl AsyncFnOnce(&WeakEntity<Self>, &mut AsyncApp) -> Result<Value, Failure> + 'static,
    ) {
        cx.spawn(async move |this, cx| reply.finish(work(&this, cx).await)).detach();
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
        let turns = self.agent_calls.measuring.get_or_insert_with(|| Arc::new(Semaphore::new(PAGES))).clone();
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
            "appearance": if settings::get().theme == Theme::Paper { "light" } else { "dark" },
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
        if !self.agent_calls.hidden.contains_key(&slot) {
            let unavailable = |why: String| Failure::unavailable(format!("terminal {id}: {why}"));
            self.agent_calls.retire_hidden(now);
            if self.agent_calls.hidden.len() >= MAX_HIDDEN {
                let idle = self.agent_calls.hidden.iter()
                    .filter(|(_, hidden)| hidden.used + TERMINAL_TIMEOUT < now)
                    .min_by_key(|(_, hidden)| hidden.used)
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
            self.agent_calls.hidden.insert(slot, Hidden { session, used: now });
            return Ok(Err(true));
        }
        let hidden = self.agent_calls.hidden.get_mut(&slot).unwrap();
        hidden.used = now;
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

    fn queue_prompt(
        &mut self, key: &BoardKey, prompt: &PromptParams, deadline: Instant,
    ) -> Result<Look<PasteReceipt>, Failure> {
        let id = &prompt.target;
        // The composer's prompt is the user's own, sent at that moment.
        if !prompt.composer && self.shown_scene(key).is_some()
            && self.terminals.typed_until(id).is_some_and(|until| Instant::now() < until)
        {
            return Ok(Look::Typing);
        }
        let session = match self.terminal_for_call(key, id)? {
            Ok(session) => session,
            Err(fresh) => return Ok(Look::Attaching(fresh)),
        };
        let (permit, receipt) = PastePermit::new();
        session.queue_paste(PendingPaste::prompt(&prompt.text, deadline, permit))
            .map_err(|_| Failure::unavailable(format!("terminal {id} is not attached")))?;
        Ok(Look::Done(receipt))
    }

    fn terminal_focused(&self, key: &BoardKey, id: &str) -> bool {
        self.agent_calls.window_active && self.shown_scene(key).is_some() && self.terminals.typing() == Some(id)
    }

    fn terminal_reports(&self, key: &BoardKey, id: &str) -> bool {
        match self.shown_scene(key) {
            Some(scene) => scene.terminal(id).is_some_and(|object| Place::of(object).reports),
            None => self.board_tabs.open_tabs().find(|tab| tab.key == key)
                .and_then(|tab| tab.places.terminals.get(id)).is_some_and(|place| place.reports),
        }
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
    let mut fresh = false;
    // What it last said, and when it first said something.
    let mut last: Option<(Arc<Tail>, Instant)> = None;
    loop {
        let look = this.update(cx, |viewer, cx| viewer.look_at_terminal(key, id, lines, cx)).map_err(|_| window_closed())??;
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
            Look::Typing => {}
        }
        if Instant::now() >= deadline {
            return Err(Failure::unavailable(format!("terminal {id} did not attach in time")));
        }
    }
}

async fn type_prompt(
    this: &WeakEntity<Viewer>, cx: &mut AsyncApp, key: BoardKey, prompt: PromptParams,
) -> Result<Value, Failure> {
    let deadline = Instant::now() + TERMINAL_TIMEOUT;
    let id = prompt.target.as_str();
    if prompt.text.is_empty() {
        return Err(Failure::new("invalid_params", "the prompt has no text"));
    }
    let (tail, session) = terminal_text(this, cx, &key, id, MARK_LINES, deadline).await?;
    let receipt = loop {
        match this.update(cx, |viewer, _| viewer.queue_prompt(&key, &prompt, deadline)).map_err(|_| window_closed())?? {
            Look::Done(receipt) => break receipt,
            Look::Typing if Instant::now() + LOOK_AGAIN >= deadline => {
                return Err(Failure::new(
                    "conflict",
                    format!("the user is typing in terminal {id}, so nothing was typed: send the prompt again in a minute"),
                ));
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
        let (focused, waitable) = (viewer.terminal_focused(&key, id), viewer.terminal_reports(&key, id));
        viewer.agent_calls.marks.insert((key.clone(), id.to_owned()), Mark { tail, session });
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
    if params.block.is_some_and(|block| !block.is_null()) {
        return Err(Failure::new("unsupported", "this app does not tell one command's output from another's: read with lines"));
    }
    let since = params.since.is_some();
    let lines = params.lines.unwrap_or(if since { MAX_READ_LINES } else { READ_LINES }).min(MAX_READ_LINES);
    if lines == 0 {
        return Err(Failure::new("invalid_params", "lines must be at least 1"));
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
