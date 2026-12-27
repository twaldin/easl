//! Serves the browser pages that this app draws to other viewers of their board (`surface.*`,
//! docs/contracts.md): the page's own frames as JPEG, and input for it. A viewer acknowledges each
//! frame before it gets another one, so a slow connection makes a page slower and never late.

use super::{
    browser_host::{Asked, Drawn, Fits, Given, Held, Live, Shared, Tab, Actor, acts, lock, outlives},
    browser_verbs::address,
    web_engine::within,
    web_page::Wheels,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use easl_desktop::browser_surface::{AnswerValue, Dialog, DialogKind, Failed, PageState, Secret, SurfaceNotice};
use easl_desktop::client_link::{Call, Failure, Pusher, Reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use smol::{
    Timer,
    channel::{self, Receiver, Sender},
    future,
};
use std::{
    collections::{HashMap, VecDeque},
    hash::{BuildHasher, RandomState},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

/// The most events that one call brings, and the most calls that wait for the page.
const BATCH: usize = 128;
const QUEUE: usize = 32;
/// What a stream may have to say before its viewer is there to hear it. One with more to say ends.
const EARLY: usize = 32;
const EARLY_BYTES: usize = 256 * 1024;
/// How long the page has to take a batch, and to say what is selected in it.
const DELIVERY: Duration = Duration::from_secs(2);
/// How long the browser has to say what a page looks like now.
const FRESH: Duration = Duration::from_millis(32);
const FILES: usize = 32;
const FILE_BYTES: usize = 8 * 1024 * 1024;

fn invalid(message: impl Into<String>) -> Failure {
    Failure::new("invalid_params", message)
}

/// Every open stream, by its id.
#[derive(Default)]
pub(super) struct Streams(Mutex<HashMap<String, Arc<Stream>>>);

/// One viewer's stream of a page. It belongs to the connection that opened it.
pub(super) struct Stream {
    pub(super) id: String,
    link: Pusher,
    hears: Vec<String>,
    /// Pixels to a CSS pixel, as the viewer asked for them.
    pub(super) scale: f64,
    pub(super) png: bool,
    shared: Weak<Shared>,
    tab: Weak<Tab>,
    flow: Mutex<Flow>,
    /// Has something for `deliver` once a batch waits, and is closed once no more may come.
    woken: Sender<()>,
}

#[derive(Default)]
struct Flow {
    /// The viewer has the stream's id: before that it could not tell whose the events are.
    started: bool,
    closed: bool,
    early: Vec<(&'static str, Value)>,
    early_bytes: usize,
    /// The last frame that went out, and the last that the viewer has shown.
    sent: u64,
    shown: u64,
    /// The viewer takes a second frame while it shows one. One goes out when the user did something that the
    /// page has, if it was drawn after this one of the page's.
    pair: bool,
    spare: Option<u64>,
    /// The page's own number of it, and what the page's controls said then.
    drawn: u64,
    page: Option<PageState>,
    /// The input that waits for the page.
    queue: VecDeque<Batch>,
    failed: Option<Failed>,
    /// The last input event that was taken, and that the page has.
    accepted: u64,
    delivered: u64,
    acted: Option<Instant>,
    wheel: Wheels,
}

impl Flow {
    /// The viewer has shown a frame, or, with 0, is ready for the first, and with 0 again for two at once.
    /// True: it is there now.
    fn shown(&mut self, frame: u64) -> Result<bool, Failure> {
        if frame > self.sent {
            return Err(invalid(format!("frame {frame} wasn't sent")));
        }
        self.shown = self.shown.max(frame);
        self.pair |= self.started && frame == 0;
        Ok(!std::mem::replace(&mut self.started, true))
    }

    /// Those of `events` that were not taken before, in a call that was sent again.
    fn fresh(&self, mut events: Vec<Value>) -> Vec<Value> {
        events.retain(|event| seq(event) > self.accepted);
        events
    }
}

struct Batch {
    events: Vec<Value>,
    last: u64,
    /// The page that its viewer saw and the document in it, if there was one.
    seen: Option<(Weak<Live>, u64)>,
    /// Waits for what the page has selected.
    copy: Option<Reply>,
}

/// Whether an event is only where the pointer passes, which comes faster than a page draws.
fn passes(event: &Value) -> bool {
    event["kind"] == "mouse" && !acts(event)
}

impl Batch {
    /// Whether `events` can go along with those that wait here, as they go the same way to the page. A
    /// page that is behind then has no more to wait for than its last batch.
    fn joins(&self, events: &[Value], seen: Option<&(Weak<Live>, u64)>) -> bool {
        let all = |events: &[Value], of: fn(&Value) -> bool| events.iter().all(of);
        self.events.len() + events.len() <= BATCH
            && (all(&self.events, passes) && all(events, |event| event["kind"] == "mouse")
                || all(&self.events, |event| event["kind"] == "scroll") && all(events, |event| event["kind"] == "scroll"))
            && match (&self.seen, seen) {
                (Some((page, document)), Some((live, now))) => Weak::ptr_eq(page, live) && document == now,
                (page, live) => page.is_none() && live.is_none(),
            }
    }

    fn join(&mut self, events: Vec<Value>, last: u64) {
        // Where the pointer was says nothing once it is elsewhere, unless it draws with its button down.
        while events[0]["action"] == "move" && self.events.pop_if(|event| event["action"] == "move").is_some() {}
        self.events.extend(events);
        self.last = last;
    }

    /// Whether the user presses or lets go of a button in it, and does nothing but with the mouse.
    fn presses(&self) -> bool {
        self.events.iter().all(|event| event["kind"] == "mouse") && self.events.iter().any(acts)
    }

    /// Those of its events that are for the document in `live`, as it is when each one's turn comes.
    fn meant<'a>(&'a self, live: &'a Arc<Live>) -> impl Iterator<Item = &'a Value> {
        let (page, document) = self.seen.as_ref().map_or_else(|| (true, live.document()), |(page, document)| {
            (std::ptr::eq(page.as_ptr(), Arc::as_ptr(live)), *document)
        });
        self.events.iter().filter(move |event| page && (live.document() == document || outlives(event)))
    }
}

#[derive(Serialize)]
struct FrameLine<'a> {
    stream: &'a str,
    seq: u64,
    input: u64,
    size: Size,
    scale: f64,
    format: &'static str,
    data: &'a str,
    width: u32,
    height: u32,
    back: bool,
    forward: bool,
    loading: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    failed: Option<&'a Failed>,
}

#[derive(Serialize)]
struct Size {
    w: f64,
    h: f64,
}

impl Streams {
    pub(super) const SERVES: [&'static str; 6] =
        ["surface.stream", "surface.ack", "surface.progress", "surface.input", "surface.answer", "surface.stop"];

    /// Runs on the connection's worker, so that input and acknowledgements keep their order.
    pub(super) fn call(&self, shared: &Arc<Shared>, call: Call, reply: Reply) {
        if call.method == "surface.stream" {
            let shared = shared.clone();
            smol::spawn(async move { reply.finish(shared.streams.open(&shared, &call).await) }).detach();
            return;
        }
        let stream = match self.owned(&call) {
            Ok(stream) => stream,
            Err(failure) => return reply.finish(Err::<Value, _>(failure)),
        };
        match &*call.method {
            "surface.ack" => reply.finish(stream.ack(&call).map(|()| json!({}))),
            // Only a frame in parts has any, and this app sends none.
            "surface.progress" => reply.finish(Err::<Value, _>(invalid("refresh frame wasn't sent"))),
            "surface.input" => stream.input(&call, reply),
            "surface.answer" => smol::spawn(async move { reply.finish(stream.answer(&call).await.map(|()| json!({}))) }).detach(),
            "surface.stop" => {
                stream.end(None);
                reply.ok(json!({"stopped": true}));
            }
            method => reply.error("unsupported", format!("{method} is not served here")),
        }
    }

    fn owned(&self, call: &Call) -> Result<Arc<Stream>, Failure> {
        #[derive(Deserialize)]
        struct Named {
            stream: String,
        }
        let Named { stream: id } = call.parse()?;
        lock(&self.0).get(&id).filter(|stream| stream.link.board() == call.board()).cloned()
            .ok_or_else(|| Failure::new("not_found", format!("stream {id} is not open on this connection")))
    }

    async fn open(&self, shared: &Arc<Shared>, call: &Call) -> Result<Value, Failure> {
        #[derive(Deserialize)]
        struct Wanted {
            id: String,
            scale: Option<f64>,
            format: Option<String>,
        }
        let wanted: Wanted = call.parse()?;
        let scale = wanted.scale.unwrap_or(1.);
        if !(scale > 0. && scale <= 2.) {
            return Err(invalid("scale must be above 0 and at most 2"));
        }
        let png = match wanted.format.as_deref().unwrap_or("jpeg") {
            "png" => true,
            // A viewer that takes the video format takes its JPEG frames as well.
            "jpeg" | "h264" => false,
            _ => return Err(invalid("format must be jpeg, png or h264")),
        };
        if !call.surface_events.iter().any(|event| event == "surface.frame") {
            return Err(invalid(format!(
                "subscribe this connection to surface.frame on board {} (events.subscribe) before surface.stream", call.board(),
            )));
        }
        let tab = shared.asked(&call.link, &wanted.id).await?;
        tab.driven().await?;
        let (woken, wakes) = channel::bounded(1);
        let stream = Arc::new(Stream {
            id: stream_id(),
            link: call.link.clone(),
            hears: call.surface_events.clone(),
            scale,
            png,
            shared: Arc::downgrade(shared),
            tab: Arc::downgrade(&tab),
            flow: Mutex::default(),
            woken,
        });
        lock(&self.0).insert(stream.id.clone(), stream.clone());
        let live = tab.live().filter(|_| tab.attach(stream.clone()));
        let Some(live) = live else {
            stream.end(None);
            return Err(Failure::unavailable(format!("browser tile {} closed while its stream opened", wanted.id)));
        };
        smol::spawn(stream.clone().deliver(wakes)).detach();
        let ([w, h], density) = live.size();
        Ok(json!({
            "stream": stream.id, "size": {"w": w, "h": h}, "scale": density,
            "scrollGestures": stream.hears("surface.scrollUnhandled"),
        }))
    }
}

/// Nobody can guess the next one from this one.
fn stream_id() -> String {
    let part = || RandomState::new().hash_one(Instant::now());
    format!("str_{:016x}{:016x}", part(), part())
}

impl Stream {
    pub(super) fn hears(&self, event: &str) -> bool {
        self.hears.iter().any(|heard| heard == event)
    }

    /// When its viewer last did something in the page.
    pub(super) fn acted(&self) -> Option<Instant> {
        lock(&self.flow).acted
    }

    /// Tells the viewer something, once it knows of the stream.
    fn tell(&self, event: &'static str, mut data: Value) {
        if !self.hears(event) {
            return;
        }
        data["stream"] = self.id.clone().into();
        let mut flow = lock(&self.flow);
        if flow.started {
            drop(flow);
            self.link.event(event, self.link.board(), data);
            return;
        }
        if self.woken.is_closed() {
            return;
        }
        flow.early_bytes += data.to_string().len();
        if flow.early.len() < EARLY && flow.early_bytes <= EARLY_BYTES {
            flow.early.push((event, data));
            return;
        }
        // The page would wait for good for the answer to a dialog that its viewer never saw. Its
        // tile may be locked here, so `deliver` ends the stream.
        let closed = json!({"stream": self.id, "kind": "closed", "reason": "the page said too much at once"});
        flow.early = vec![("surface.notice", closed)];
        self.woken.close();
    }

    pub(super) fn dialog(&self, dialog: &Dialog) {
        let mut data = json!({"dialog": dialog.id, "origin": dialog.origin});
        if !dialog.message.is_empty() {
            data["message"] = dialog.message.clone().into();
        }
        data["kind"] = match &dialog.kind {
            DialogKind::Alert => "alert",
            DialogKind::Confirm => "confirm",
            DialogKind::Permission => return,
            DialogKind::Prompt(text) => {
                data["text"] = text.clone().into();
                "prompt"
            }
            DialogKind::Login(user) => {
                if !user.is_empty() {
                    data["text"] = user.clone().into();
                }
                "login"
            }
            DialogKind::Select(menu) => {
                data["choices"] = json!(menu.choices);
                if let Some(selected) = menu.selected {
                    data["selected"] = selected.into();
                }
                if let Some(anchor) = menu.anchor {
                    data["anchor"] = json!(anchor);
                }
                if !menu.groups.is_empty() {
                    data["groups"] = json!(menu.groups);
                }
                if !menu.disabled.is_empty() {
                    data["disabled"] = json!(menu.disabled);
                }
                "select"
            }
            DialogKind::File { multiple, accept, .. } => {
                data["multiple"] = (*multiple).into();
                data["accept"] = accept.clone().into();
                "file"
            }
        }.into();
        self.tell("surface.dialog", data);
    }

    pub(super) fn dialog_closed(&self, id: &str) {
        self.tell("surface.notice", json!({"kind": "dialogClosed", "dialog": id}));
    }

    pub(super) fn notice(&self, notice: &SurfaceNotice) {
        let mut data = json!({"kind": notice.kind});
        for (key, value) in [("reason", &notice.reason), ("name", &notice.name), ("state", &notice.state)] {
            if let Some(value) = value {
                data[key] = value.clone().into();
            }
        }
        self.tell("surface.notice", data);
    }

    /// The page has used the wheel, or has left it to the viewer's canvas.
    pub(super) fn wheeled(&self, used: bool) {
        let left = lock(&self.flow).wheel.told(used);
        if let Some(gesture) = left {
            self.tell("surface.scrollUnhandled", json!({"gesture": gesture}));
        }
    }

    /// Sends the page's newest frame if the viewer has shown the one before, and the page has drawn
    /// since or its controls changed.
    pub(super) fn offer(self: &Arc<Self>, live: &Arc<Live>) {
        let (page, failed) = (live.state(), live.failed());
        let mut flow = lock(&self.flow);
        if !flow.started || flow.closed {
            return;
        }
        let changed = flow.failed != failed || flow.page.as_ref().is_none_or(|told| {
            (told.back, told.forward, told.loading) != (page.back, page.forward, page.loading)
        });
        let seen = match (flow.sent - flow.shown, flow.spare) {
            (0, _) if changed => 0,
            (0, _) => flow.drawn,
            // What the user did would show a round trip later, once a frame from before it is acknowledged.
            (1, Some(before)) => before.max(flow.drawn),
            _ => return,
        };
        if live.goes_on() {
            // What it drew before it stopped is as old as the viewer's round trip.
            let (stream, live) = (self.clone(), live.clone());
            smol::spawn(async move {
                Timer::after(FRESH).await;
                stream.offer(&live);
            }).detach();
            return;
        }
        let Some(frame) = live.frame(seen) else { return };
        let Some(data) = frame.data() else { return };
        if flow.sent > flow.shown {
            flow.spare = None;
        }
        flow.sent += 1;
        flow.drawn = frame.number;
        let [w, h] = frame.size;
        let [width, height] = frame.raster(data);
        let line = FrameLine {
            stream: &self.id,
            seq: flow.sent,
            input: flow.delivered,
            size: Size { w, h },
            scale: frame.density,
            format: if Drawn::is_png(data) { "png" } else { "jpeg" },
            data,
            width,
            height,
            back: page.back,
            forward: page.forward,
            loading: page.loading,
            failed: failed.as_ref(),
        };
        (flow.page, flow.failed) = (Some(page), failed.clone());
        // While this holds the flow, as another thread may offer the next one already.
        self.link.event("surface.frame", self.link.board(), line);
    }

    fn ack(self: &Arc<Self>, call: &Call) -> Result<(), Failure> {
        #[derive(Deserialize)]
        struct Shown {
            frame: u64,
        }
        let Shown { frame } = call.parse()?;
        let early = {
            let mut flow = lock(&self.flow);
            if flow.shown(frame)? { std::mem::take(&mut flow.early) } else { Vec::new() }
        };
        for (event, data) in early {
            self.link.event(event, self.link.board(), data);
        }
        if let Some(live) = self.tab.upgrade().and_then(|tab| tab.live()) {
            self.offer(&live);
        }
        Ok(())
    }

    fn input(&self, call: &Call, reply: Reply) {
        #[derive(Deserialize)]
        struct Sent {
            events: Vec<Value>,
        }
        let sent = call.parse::<Sent>().and_then(|sent| {
            checked(&sent.events)?;
            Ok(sent.events)
        });
        let events = match sent {
            Ok(events) => events,
            Err(failure) => return reply.finish(Err::<Value, _>(failure)),
        };
        let mut flow = lock(&self.flow);
        // It may have ended since the call found it.
        if flow.closed || self.woken.is_closed() {
            drop(flow);
            return reply.error("not_found", format!("stream {} has ended; nothing in this batch was accepted", self.id));
        }
        let events = flow.fresh(events);
        let Some(last) = events.last().map(seq) else {
            drop(flow);
            return reply.ok(json!({"accepted": 0}));
        };
        let seen = self.tab.upgrade().and_then(|tab| tab.live()).map(|live| (Arc::downgrade(&live), live.document()));
        let joins = flow.queue.back().is_some_and(|waiting| waiting.joins(&events, seen.as_ref()));
        if !joins && flow.queue.len() == QUEUE {
            drop(flow);
            return reply.error("unavailable", format!(
                "the page hasn't taken the stream's last {QUEUE} batches yet; nothing in this batch was accepted",
            ));
        }
        flow.accepted = last;
        if events.iter().any(acts) {
            flow.acted = Some(Instant::now());
        }
        let accepted = events.len();
        let copies = events.iter().any(|event| event["kind"] == "command" && event["name"] == "copy");
        let (copy, reply) = if copies { (Some(reply), None) } else { (None, Some(reply)) };
        match flow.queue.back_mut() {
            Some(waiting) if joins => waiting.join(events, last),
            _ => flow.queue.push_back(Batch { events, last, seen, copy }),
        }
        drop(flow);
        // It has been woken already if this is full.
        let _ = self.woken.try_send(());
        if let Some(reply) = reply {
            reply.ok(json!({"accepted": accepted}));
        }
    }

    /// Hands the page the viewer's input in its order, until the stream or its connection ends.
    async fn deliver(self: Arc<Self>, wakes: Receiver<()>) {
        let mut held = Held::default();
        loop {
            let next = future::or(self.next(&wakes), async {
                self.link.closed().await;
                None
            }).await;
            let Some(batch) = next else { break };
            let live = self.tab.upgrade().and_then(|tab| Some((tab.live()?, tab)));
            let mut selected = None;
            let mut overtaken = false;
            if let Some((live, tab)) = &live {
                let mut taken = None;
                for event in batch.meant(live) {
                    if acts(event) {
                        tab.act_as(Actor::User);
                    }
                    if event["kind"] == "scroll" {
                        lock(&self.flow).wheel.sent(event);
                    }
                    held.note(event);
                    if event["name"] == "copy" {
                        selected = within(DELIVERY, live.selected()).await.flatten();
                    } else {
                        taken = live.act(event).or(taken);
                    }
                }
                if let Some(taken) = taken {
                    let passed = batch.events.iter().all(passes);
                    overtaken = within(DELIVERY, future::or(async {
                        let _ = taken.recv().await;
                        false
                    }, async {
                        // The browser itself keeps the order of what a mouse does, so a click needn't wait for
                        // the page to draw what the pointer passed on its way.
                        while !passed || !lock(&self.flow).queue.front().is_some_and(Batch::presses) {
                            if wakes.recv().await.is_err() {
                                future::pending::<()>().await;
                            }
                        }
                        true
                    })).await == Some(true);
                }
            }
            if !overtaken {
                let mut flow = lock(&self.flow);
                flow.delivered = batch.last;
                if flow.pair && batch.events.iter().any(acts) && let Some((live, _)) = &live {
                    live.goes_on();
                    flow.spare = Some(live.drawn());
                }
            }
            if let Some(reply) = batch.copy {
                match selected {
                    Some(text) => reply.ok(json!({"accepted": batch.events.len(), "text": text})),
                    None => reply.error("unavailable", "the page's selection couldn't be read; the batch's input was accepted"),
                }
            }
        }
        if let Some(live) = self.tab.upgrade().and_then(|tab| tab.live()) {
            for event in held.release() {
                live.act(&event);
            }
        }
        self.end(None);
    }

    /// The next input, or none once the stream has ended and the page has what came before that.
    async fn next(&self, wakes: &Receiver<()>) -> Option<Batch> {
        loop {
            let over = wakes.is_closed();
            if let Some(batch) = lock(&self.flow).queue.pop_front() {
                return Some(batch);
            }
            if over {
                return None;
            }
            let _ = wakes.recv().await;
        }
    }

    async fn answer(&self, call: &Call) -> Result<(), Failure> {
        let said: Said = call.parse()?;
        let dialog = said.dialog.clone();
        let asked = Asked::Stream(self.id.clone());
        let live = self.tab.upgrade().and_then(|tab| Some((tab.live()?, tab)));
        let open = live.and_then(|(live, tab)| Some((live.fits(&asked, &dialog)?, live, tab)));
        let Some((fits, live, tab)) = open else {
            return Err(Failure::new("not_found", format!("dialog {dialog} is not open on stream {}", self.id)));
        };
        let given = given(said, fits)?;
        tab.act_as(Actor::User);
        live.answer(&asked, &dialog, given).await
    }

    /// Ends the stream; `reason` tells a viewer that is still there why.
    pub(super) fn end(&self, reason: Option<&str>) {
        if std::mem::replace(&mut lock(&self.flow).closed, true) {
            return;
        }
        if let Some(reason) = reason {
            self.tell("surface.notice", json!({"kind": "closed", "reason": reason}));
        }
        self.woken.close();
        if let Some(shared) = self.shared.upgrade() {
            lock(&shared.streams.0).remove(&self.id);
        }
        if let Some(tab) = self.tab.upgrade() {
            tab.detach(&self.id);
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Said {
    dialog: String,
    accept: bool,
    text: Option<String>,
    user: Option<String>,
    password: Option<String>,
    choice: Option<usize>,
    files: Option<Vec<Value>>,
}

/// The answer that `said` is to a dialog, if the dialog can take it.
fn given(said: Said, fits: Fits) -> Result<Given, Failure> {
    // Whatever becomes of the answer, the password does not stay in memory.
    let password = said.password.map(Secret::new);
    if said.text.is_some() && fits != Fits::Text {
        return Err(invalid("text answers a prompt only"));
    }
    if (said.user.is_some() || password.is_some()) && fits != Fits::Login {
        return Err(invalid("user and password answer a login only"));
    }
    if said.choice.is_some() && !matches!(fits, Fits::Choice(_)) {
        return Err(invalid("choice answers a select only"));
    }
    if said.files.is_some() && !matches!(fits, Fits::Files { .. }) {
        return Err(invalid("files answer a file picker only"));
    }
    Ok(match fits {
        Fits::Files { .. } if !said.accept && said.files.is_some() => return Err(invalid("a cancelled file picker takes no files")),
        _ if !said.accept => Given::Answer(AnswerValue::Cancel),
        Fits::Yes => Given::Answer(AnswerValue::Accept),
        Fits::Text => Given::Answer(said.text.map_or(AnswerValue::Accept, AnswerValue::Text)),
        Fits::Login => Given::Answer(AnswerValue::Login {
            user: said.user.unwrap_or_default(),
            password: password.unwrap_or_else(|| Secret::new(String::new())),
        }),
        Fits::Choice(count) => Given::Answer(AnswerValue::Choice(
            said.choice.filter(|&choice| choice < count)
                .ok_or_else(|| invalid(format!("accepting this select takes a choice below {count}")))?,
        )),
        Fits::Files { multiple } => {
            let files = said.files.unwrap_or_default();
            if files.is_empty() || files.len() > if multiple { FILES } else { 1 } {
                let takes = if multiple { "1 to 32 files" } else { "one file" };
                return Err(invalid(format!("accepting this file picker takes {takes}")));
            }
            let mut bytes = 0;
            for file in &files {
                let named = file["name"].as_str().is_some_and(|name| !name.is_empty() && !name.contains(['/', '\0'])) && file["type"].is_string();
                let data = file["data"].as_str().and_then(|data| STANDARD.decode(data).ok());
                let Some(data) = data.filter(|_| named) else { return Err(invalid("a file has a name, a type and base64 data")) };
                bytes += data.len();
            }
            if bytes > FILE_BYTES {
                return Err(invalid("the files are over 8 MiB"));
            }
            Given::Files(files.into())
        }
    })
}

fn seq(event: &Value) -> u64 {
    event["seq"].as_u64().unwrap_or(0)
}

/// Whether the page can take all of a batch: nothing of it is done otherwise.
fn checked(events: &[Value]) -> Result<(), Failure> {
    if !(1..=BATCH).contains(&events.len()) {
        return Err(invalid(format!("events must hold 1 to {BATCH} events")));
    }
    let mut last = 0;
    for (index, event) in events.iter().enumerate() {
        let wrong = |what: &str| invalid(format!("events[{index}].{what}"));
        let now = seq(event);
        if now == 0 {
            return Err(wrong("seq must be a whole number above 0"));
        }
        if now <= last {
            return Err(wrong(&format!("seq {now} must be above the previous event's {last}")));
        }
        last = now;
        let action = event["action"].as_str().unwrap_or_default();
        let numbers: &[&str] = match event["kind"].as_str().unwrap_or_default() {
            "mouse" if !["down", "up", "drag", "move"].contains(&action) => {
                return Err(wrong("action must be down, up, drag or move"));
            }
            "mouse" if event.get("button").is_some_and(|button| button != "left") => return Err(wrong("button must be left")),
            "mouse" => &["x", "y"],
            "scroll" => &["x", "y", "dx", "dy"],
            "key" if !["down", "up"].contains(&action) => return Err(wrong("action must be down or up")),
            "key" if !event["chars"].is_string() || !event["plain"].is_string() => return Err(wrong("chars and plain must be strings")),
            "key" => &["code"],
            "text" if !event["text"].is_string() => return Err(wrong("text must be a string")),
            "compose" if !event["text"].is_string() => return Err(wrong("text must be a string")),
            "compose" => &["start", "length"],
            "focus" if !event["on"].is_boolean() => return Err(wrong("on must be true or false")),
            "text" | "unmark" | "focus" => &[],
            "command" => match event["name"].as_str().unwrap_or_default() {
                "paste" if !event["text"].is_string() => return Err(wrong("paste needs its text")),
                "copy" | "selectAll" | "back" | "forward" | "reload" | "stop" | "paste" => &[],
                name => return Err(wrong(&format!("name: unknown command {name}"))),
            },
            "navigate" => {
                let url = event["url"].as_str().unwrap_or_default();
                if address(url).is_none() {
                    return Err(wrong(&format!("url {url} is not an address")));
                }
                &[]
            }
            kind => return Err(wrong(&format!("kind: unknown kind {kind}"))),
        };
        if let Some(missing) = numbers.iter().find(|key| !event[**key].is_number()) {
            return Err(wrong(&format!("{missing} must be a number")));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "surface_host_tests.rs"]
mod tests;
