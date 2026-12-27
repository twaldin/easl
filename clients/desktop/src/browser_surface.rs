use super::live::{RELAY_SUBSCRIBE_TIMEOUT, before_deadline};
#[cfg(unix)]
use super::live::{RPC_TIMEOUT, open_socket};
use super::{Link, READ_LIMIT, Reply, TransportError, WireString, check_line, io_error};
use crate::model::parse_object;
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::RenderImage;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use smol::{
    Timer,
    channel::{Receiver, Send, Sender, TrySendError, bounded},
    future,
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
};
use std::{
    collections::{HashMap, VecDeque},
    future::{Future, pending},
    io,
    pin::{Pin, pin},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[path = "surface_decode.rs"]
mod surface_decode;
use surface_decode::{Decoder, Format};

const CHUNK: usize = 16 * 1024;
const MAX_REFRESH: usize = 576 * 1024;
const MAX_MOTION: usize = 48 * 1024;
const MAX_IMAGE: usize = 16 * 1024 * 1024;
const MAX_PIXELS: u32 = 4_000_000;
const MAX_EDGE: u32 = 16_384;
const MAX_INTEGER: u64 = 1 << 53;
const MAX_INPUT: usize = 128;
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const CALL_TIMEOUT: Duration = Duration::from_secs(8);
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
// Frames and chunks can precede the replies that released them. Bound replies even on a broken host.
const MAX_PENDING: usize = 8;
const MAX_CONTROL_QUEUE: usize = 32;
// Batches of input that may wait for their answers: a slow link holds back the rest, which then goes as one.
const MAX_UNANSWERED: usize = 4;
/// How long a connection waits for its next stream, and how many do at most.
const WAITS: Duration = Duration::from_secs(60);
const WAITING: usize = 6;

type Result<T, E = TransportError> = std::result::Result<T, E>;
type PasteClip = Pin<Box<dyn Future<Output = Option<Clip>> + std::marker::Send>>;

/// The formats of one clipboard item. A page drawn on another machine takes only its plain text.
#[derive(Default)]
pub struct Clip {
    pub text: Option<String>,
    pub html: Option<String>,
    pub png: Option<Vec<u8>>,
}

pub enum Input {
    Event(Value),
    ScrollEnd([Value; 2]),
    Copy(Sender<String>),
    /// Copies what the page has selected and takes it out. Only for a page this app draws.
    Cut,
    Paste(PasteClip),
    /// A middle click in a page drawn here. Do not paste into a document other than the one clicked.
    PastePrimary { document: u64, read: PasteClip },
    Answer(Answer),
    /// Asks what a page that this app draws has at a point of it, or what is selected or focused there, as
    /// `expression` finds it.
    Ask { expression: String, reply: Sender<Value> },
}

pub struct Picture {
    pub image: Arc<RenderImage>,
    pub size: [f64; 2],
    /// Report whether the backend accepted the frame. Failure ends the stream without an ACK.
    pub painted: Sender<bool>,
}

pub enum Output {
    Picture(Picture),
    ScrollGestures(bool),
    ScrollUnhandled(u64),
    Dialog(Dialog),
    DialogClosed(String),
    DialogAnswered { id: String, outcome: AnswerOutcome },
    Notice(SurfaceNotice),
    Page(PageState),
    PastePrimary(u64),
    /// Where the caret is while an input method composes: x, y, width and height.
    Caret([f64; 4]),
    /// What the page has the pointer look like: a CSS `cursor`.
    Cursor(String),
    /// The page has no menu of its own for the user's last right click.
    Menu,
}

/// What a browser's own controls say of the page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageState {
    /// Where it is now. None: the board knows better than the stream.
    pub url: Option<String>,
    pub back: bool,
    pub forward: bool,
    pub loading: bool,
    /// It has shown nothing yet.
    pub blank: bool,
    /// Why the page did not load, which is empty until that is known.
    pub trouble: Option<String>,
}

/// Why a page of a file does not load on a machine that does not have the file.
pub const ELSEWHERE: &str = "the file is on another machine";

/// What a frame says of why its page did not load. Empty: the browser has not said it yet. Any other
/// text may hold a path or a name of the machine that draws the page.
const REASONS: [&str; 9] = [
    "", "connection refused", "connection lost", "timed out", "server not found", "offline", "file not found",
    "secure connection failed", ELSEWHERE,
];

/// A page that did not load, as the frames of its stream tell. The picture may still be the page before.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failed {
    pub url: String,
    pub reason: String,
    /// The whole seconds from then until the machine that draws the page tries again by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<u64>,
}

impl Failed {
    /// A web address without its user, query and fragment, the name of a file, and of any other address
    /// its scheme: a sign-in code stays on the machine that draws the page.
    pub fn new(url: &str, reason: &str) -> Self {
        let bare = url.split(['?', '#']).next().unwrap_or_default();
        let (scheme, rest) = bare.split_once(':').unwrap_or_default();
        let url = match (scheme, rest.strip_prefix("//")) {
            ("http" | "https", Some(rest)) => {
                let (place, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
                format!("{scheme}://{}{path}", place.rsplit('@').next().unwrap_or_default())
            }
            ("file", _) => format!("file:///{}", rest.trim_end_matches('/').rsplit('/').next().unwrap_or_default()),
            // A data: address is all content.
            _ => format!("{scheme}:"),
        };
        let reason = if REASONS.contains(&reason) { reason } else { "did not load" };
        Self { url, reason: reason.into(), retry: None }
    }

    fn trouble(&self, loading: bool) -> String {
        match self.retry {
            _ if loading => "trying again…".into(),
            Some(seconds) => format!("{} · trying again in {seconds} s", self.reason),
            None => self.reason.clone(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Dialog {
    pub id: String,
    pub origin: String,
    pub message: String,
    pub kind: DialogKind,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DialogKind {
    Alert,
    Confirm,
    /// Only the person at the drawing machine can grant a permission.
    Permission,
    Prompt(String),
    Login(String),
    Select(SelectMenu),
    File { multiple: bool, accept: Vec<String>, take: Take },
}

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
pub struct SelectMenu {
    pub choices: Vec<String>,
    pub selected: Option<usize>,
    /// The field's [x, y, width, height] in the page viewport.
    pub anchor: Option<[i32; 4]>,
    /// Start, end (exclusive) and label of each option group.
    #[serde(default)]
    pub groups: Vec<(usize, usize, String)>,
    #[serde(default)]
    pub disabled: Vec<usize>,
}

/// What a page takes of the files that the user picks for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Take {
    /// What is in them: the page is on another machine.
    Contents,
    Paths,
    /// The path of one folder.
    Folder,
}

pub struct Answer {
    pub dialog: String,
    pub value: AnswerValue,
}

impl Answer {
    pub fn accept(&self) -> bool {
        !matches!(self.value, AnswerValue::Cancel)
    }
}

pub enum AnswerValue {
    Cancel,
    Accept,
    Text(String),
    Login { user: String, password: Secret },
    Choice(usize),
    Files(Vec<SurfaceFile>),
    Paths(Vec<std::path::PathBuf>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerOutcome {
    Accepted,
    InvalidParams,
    Failed,
}

#[derive(Serialize)]
pub struct SurfaceFile {
    pub name: String,
    #[serde(rename = "type")]
    pub mime: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified: Option<u64>,
    pub data: String,
}

pub struct Secret(String);

impl Secret {
    pub fn new(text: String) -> Self {
        Self(text)
    }

    pub fn wipe(bytes: &mut [u8]) {
        for byte in bytes {
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn wipe_string(text: &mut String) {
        // Include bytes left past the end by deletions.
        let bytes = unsafe { text.as_mut_vec() };
        bytes.resize(bytes.capacity(), 0);
        Self::wipe(bytes);
        bytes.clear();
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        Self::wipe_string(&mut self.0);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SurfaceNotice {
    pub kind: String,
    pub reason: Option<String>,
    pub name: Option<String>,
    pub state: Option<String>,
    /// Only a local download can open this folder; it is never sent to a viewer.
    pub folder: Option<std::path::PathBuf>,
}

impl SurfaceNotice {
    /// One line of it. `host` draws the page; none is this machine.
    pub fn line(&self, host: Option<&str>) -> String {
        fn clip(text: &str) -> String {
            let end = text.char_indices().nth(180).map_or(text.len(), |(end, _)| end);
            let mut line: String = text[..end].chars()
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .collect();
            if end < text.len() {
                line.push_str("...");
            }
            line
        }

        match self.kind.as_str() {
            "download" => {
                let action = match self.state.as_deref() {
                    Some("finished") => "Saved",
                    Some("failed") => "Download failed",
                    Some("running") => "Downloading",
                    _ => "Download",
                };
                let mut line = host.map_or_else(|| action.to_owned(), |host| format!("{action} on {host}"));
                if let Some(name) = &self.name {
                    line.push_str(": ");
                    line.push_str(&clip(name));
                }
                if let Some(reason) = &self.reason {
                    line.push_str(" (");
                    line.push_str(&clip(reason));
                    line.push(')');
                }
                line
            }
            "refused" => match self.reason.as_deref() {
                Some("menu") => "Host blocked a context menu",
                Some("select") => "Host blocked a select menu",
                Some("native upload") => "The page's file picker could not be relayed.",
                Some("folder upload") => "Folder uploads aren't available on a streamed page.",
                Some("upload in a frame") => "Uploads from a frame aren't available on a streamed page.",
                Some("media") => "Host refused the camera or microphone",
                Some("certificate") => "Host refused a client certificate",
                Some("app link") => "Host refused an app link",
                Some("text input") => "Host refused text input",
                Some(reason) => return format!("Host refused this ({})", clip(reason)),
                None => "Host refused this",
            }.into(),
            kind => format!("Host notice ({})", clip(kind)),
        }
    }
}

/// A page to stream, and the ends of the tile that shows it.
pub struct Request {
    pub board: String,
    pub tile: String,
    pub scale: f64,
    pub input: Receiver<Input>,
    pub sender: Sender<Input>,
    pub output: Sender<Output>,
    /// Dropped once nothing of the stream is left, but for a connection that waits.
    pub finish: Sender<()>,
}

/// The connections whose stream ended and that wait for another of the same board: a new one over SSH takes
/// about ten round trips. Nothing goes over one that waits, and no page is open for it.
#[derive(Clone, Default)]
pub struct Connections(Arc<Mutex<Vec<Waiting>>>);

struct Waiting {
    link: Link,
    /// It is subscribed to this one, and nothing ends a subscription but its connection.
    board: String,
    next: Sender<Request>,
    /// Closed once nothing of the connection is left.
    ended: Receiver<()>,
}

impl Connections {
    /// Run on a background executor. The stream of `request` lasts until its input closes, the host closes
    /// it, or a protocol error ends it. Signal `Picture::painted` after painting.
    pub async fn stream(&self, link: &Link, request: Request) {
        if request.input.is_closed() {
            return;
        }
        let mut next = self.hand(link, request);
        while let Some(request) = next {
            next = self.connect(link, request).await;
        }
    }

    /// Ends those that wait.
    pub async fn end(&self) {
        let waiting = std::mem::take(&mut *self.0.lock().unwrap());
        for Waiting { next, ended, .. } in waiting {
            drop(next);
            let _ = ended.recv().await;
        }
    }

    /// Gives `request` to the connection that waits since the least time, or back.
    fn hand(&self, link: &Link, mut request: Request) -> Option<Request> {
        let mut waiting = self.0.lock().unwrap();
        while let Some(at) = waiting.iter().rposition(|waiting| waiting.link == *link && waiting.board == request.board) {
            match waiting.remove(at).next.try_send(request) {
                Ok(()) => return None,
                Err(error) => request = error.into_inner(),
            }
        }
        Some(request)
    }

    /// Runs the stream of `request` over a new connection, and then those that it is given. Returns one that it
    /// could not open: the connection had ended while it waited, or its host had closed the board.
    async fn connect(&self, link: &Link, request: Request) -> Option<Request> {
        let (_open, ended) = bounded(1);
        let mut held = None;
        let _ = match link {
            #[cfg(unix)]
            Link::Socket(socket) => async {
                let io = open_socket(socket, RPC_TIMEOUT).await?;
                self.serve(io, link, request, &mut held, &ended, RPC_TIMEOUT).await
            }.await,
            Link::Relay(relay) => {
                relay.run(|pipe| self.serve(pipe, link, request, &mut held, &ended, RELAY_SUBSCRIBE_TIMEOUT)).await
            }
        };
        held.filter(|request| !request.output.is_closed())
    }

    /// Leaves in `held` what ended it, whose output is open if it is to have another connection.
    async fn serve(
        &self,
        io: impl AsyncRead + AsyncWrite + Unpin,
        link: &Link,
        first: Request,
        held: &mut Option<Request>,
        ended: &Receiver<()>,
        subscribe_timeout: Duration,
    ) -> Result<()> {
        let mut wire = Wire::new(io);
        let mut waited = false;
        *held = Some(first);
        while let Some(request) = held.as_ref() {
            let mut inputs = Inputs::new(&request.input, &request.sender);
            let opening = wire.open(&request.board, &request.tile, request.scale.min(2.0), subscribe_timeout);
            let opened = inputs.until(opening).await.transpose();
            // Another connection is told the same, but for a board that this one no longer hears of.
            let refused = matches!(&opened, Err(TransportError::Server { code, .. }) if code != "invalid_params");
            if waited && opened.is_err() && !refused {
                return Ok(());
            }
            let served = match opened {
                Ok(Some(opened)) => serve(&mut wire, &request.board, opened, &mut inputs, &request.output).await,
                other => other.map(|_| false),
            };
            request.output.close();
            if !served? {
                return Ok(());
            }
            waited = true;
            if let Some(last) = held.take() {
                *held = self.next(link, &mut wire, last, ended).await;
            }
        }
        Ok(())
    }

    /// What `wire` is given to stream before it has waited too long. The slot of the `last` stream is free once
    /// it can be given something.
    async fn next(
        &self,
        link: &Link,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        last: Request,
        ended: &Receiver<()>,
    ) -> Option<Request> {
        let (next, given) = bounded(1);
        {
            let mut waiting = self.0.lock().unwrap();
            waiting.retain(|waiting| !waiting.next.is_closed());
            if waiting.len() == WAITING {
                waiting.remove(0);
            }
            waiting.push(Waiting { link: link.clone(), board: last.board.clone(), next, ended: ended.clone() });
        }
        drop(last);
        future::or(async { given.recv().await.ok() }, async {
            // What still comes is for a stream that ended.
            future::or(async { while wire.read().await.is_ok() {} }, async { Timer::after(WAITS).await; }).await;
            given.close();
            given.try_recv().ok()
        }).await
    }
}

/// Whether another stream can go over `wire` after it.
async fn serve(
    wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
    board: &str,
    opened: Opened,
    input: &mut Inputs<'_>,
    output: &Sender<Output>,
) -> Result<bool> {
    let mut session = Session { scroll_gestures: opened.scroll_gestures, ..Session::default() };
    let sender = input.sender;
    let result = future::or(
        session.run(wire, board, &opened.stream, opened.early, input, output),
        async {
            future::or(sender.closed(), output.closed()).await;
            Ok(())
        },
    ).await;
    let calls = std::mem::take(&mut session.calls);
    drop(session);
    output.close();
    let stopped = wire.stop(&opened.stream, calls).await;
    result.and(stopped)
}

struct Inputs<'a> {
    queue: &'a Receiver<Input>,
    sender: &'a Sender<Input>,
    batch: Vec<Value>,
    deferred: VecDeque<Input>,
    copy: Option<Sender<String>>,
    paste: Option<PasteClip>,
    /// Whether a message hides the page.
    hidden: bool,
    sent: u64,
}

impl<'a> Inputs<'a> {
    fn new(queue: &'a Receiver<Input>, sender: &'a Sender<Input>) -> Self {
        Self {
            queue,
            sender,
            batch: Vec::new(),
            deferred: VecDeque::new(),
            copy: None,
            paste: None,
            hidden: false,
            sent: 0,
        }
    }

    /// What is typed, pasted or copied and has not left when a message hides the page goes nowhere, and
    /// neither does more of it until the page is back.
    fn hide(&mut self, hidden: bool) {
        if hidden != self.hidden {
            (self.copy, self.paste) = (None, None);
            self.batch.retain(|event| !types(event));
            self.deferred.extend(std::iter::from_fn(|| self.queue.try_recv().ok()));
            self.deferred.retain(|input| !for_the_page(input));
        }
        self.hidden = hidden;
    }

    fn stage(&mut self, event: Input) -> Option<Answer> {
        if self.hidden && for_the_page(&event) {
            return None;
        }
        match event {
            Input::Event(event) => self.batch.push(event),
            Input::ScrollEnd(events) if self.batch.len() == MAX_INPUT - 1 => {
                self.deferred.push_front(Input::ScrollEnd(events));
            }
            Input::ScrollEnd(events) => self.batch.extend(events),
            Input::Copy(reply) => {
                self.copy = Some(reply);
                self.batch.push(json!({"kind":"command", "name":"copy"}));
            }
            Input::Cut | Input::PastePrimary { .. } | Input::Ask { .. } => {}
            Input::Paste(read) => self.paste = Some(read),
            Input::Answer(answer) => return Some(answer),
        }
        None
    }

    /// Whether the batch may go while `unanswered` others wait for their answers. What a hand does all the time
    /// leaves room for a click or a key, which goes at once, with all that came before it.
    fn may_go(&self, unanswered: usize) -> bool {
        self.batch.iter().any(|event| {
            unanswered < match event["kind"].as_str() {
                Some("mouse") if matches!(event["action"].as_str(), Some("move" | "drag")) => 1,
                Some("scroll") => 2,
                _ => MAX_UNANSWERED,
            }
        })
    }

    fn batch_full(&self) -> bool {
        self.batch.len() == MAX_INPUT
            || (self.batch.len() == MAX_INPUT - 1
                && matches!(self.deferred.front(), Some(Input::ScrollEnd(_))))
    }

    async fn fill(&mut self) -> Option<Answer> {
        if self.batch_full() {
            self.sender.closed().await;
            return None;
        }
        // Keep input in order while the local clipboard owner responds, without blocking frames.
        if let Some(read) = &mut self.paste {
            let text = future::or(read.as_mut(), async {
                self.sender.closed().await;
                None
            }).await;
            self.paste = None;
            if let Some(text) = text.and_then(|clip| clip.text)
                && !text.is_empty()
            {
                self.batch.push(json!({"kind":"command", "name":"paste", "text":text}));
            }
            return None;
        }
        let event = match self.deferred.pop_front() {
            Some(event) => event,
            None => self.queue.recv().await.ok()?,
        };
        if let Some(answer) = self.stage(event) {
            return Some(answer);
        }
        while self.paste.is_none() && !self.batch_full() {
            let Some(event) = self.deferred.pop_front().or_else(|| self.queue.try_recv().ok()) else {
                break;
            };
            if let Some(answer) = self.stage(event) {
                return Some(answer);
            }
        }
        None
    }

    async fn modal_answer(&mut self) -> Result<Option<Answer>> {
        if let Some(at) = self.deferred.iter().position(|input| matches!(input, Input::Answer(_)))
            && let Some(Input::Answer(answer)) = self.deferred.remove(at)
        {
            return Ok(Some(answer));
        }
        let Ok(event) = self.queue.recv().await else {
            return Ok(None);
        };
        if let Input::Answer(answer) = event {
            return Ok(Some(answer));
        }
        // An answer must pass queued page input even when its batch or clipboard read is blocked.
        if self.deferred.len() >= self.queue.capacity().unwrap_or(MAX_INPUT) {
            return Err(invalid("too much surface input while a dialog is open"));
        }
        self.deferred.push_back(event);
        Ok(None)
    }

    async fn until<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        let mut work = pin!(work);
        while !self.queue.is_closed() {
            let result = future::or(async { Some(work.as_mut().await) }, async {
                self.fill().await;
                None
            })
            .await;
            if result.is_some() {
                return result;
            }
        }
        None
    }

    fn assign_sequences(&mut self, scroll_gestures: bool, wheel: &mut Option<WheelDelivery>) -> Result<()> {
        if let Some(WheelDelivery::Declined(gesture)) = *wheel {
            // The UI owns these deltas now, including samples already waiting in our batch.
            self.batch.retain(|event| event["kind"] != "scroll" || event["gesture"].as_u64() != Some(gesture));
        }
        for value in &mut self.batch {
            let event = value
                .as_object_mut()
                .ok_or(invalid("surface input is not an object"))?;
            if !scroll_gestures {
                event.remove("gesture");
            } else if event.get("kind").and_then(Value::as_str) == Some("scroll")
                && let Some(gesture) = event.get("gesture").and_then(Value::as_u64)
            {
                *wheel = Some(WheelDelivery::Page(gesture));
            }
            self.sent += 1;
            if self.sent > MAX_INTEGER {
                return Err(invalid("surface input sequence exhausted"));
            }
            event.insert("seq".into(), self.sent.into());
        }
        Ok(())
    }
}

/// Whether `input` types into the page, pastes into it or copies from it.
fn for_the_page(input: &Input) -> bool {
    match input {
        Input::Event(event) => types(event),
        Input::Copy(_) | Input::Paste(_) => true,
        _ => false,
    }
}

/// Whether `event` types, pastes or copies. One that lets go of a key or drops what was composed does not.
fn types(event: &Value) -> bool {
    match event["kind"].as_str() {
        Some("key") => event["action"] != "up",
        Some("compose") => event["text"] != "",
        Some("text" | "unmark") => true,
        Some("command") => event["name"] == "paste" || event["name"] == "copy",
        _ => false,
    }
}

struct Opened {
    stream: String,
    scroll_gestures: bool,
    early: Vec<Vec<u8>>,
}

struct Wire<S> {
    /// The events of its board come.
    subscribed: bool,
    stream: BufReader<S>,
    line: Vec<u8>,
    next_id: u64,
    reads: u8,
    writing: bool,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Wire<S> {
    fn new(stream: S) -> Self {
        Self {
            subscribed: false,
            stream: BufReader::new(stream),
            line: Vec::new(),
            next_id: 0,
            reads: 0,
            writing: false,
        }
    }

    async fn read(&mut self) -> Result<()> {
        if self.reads == 64 {
            self.reads = 0;
            future::yield_now().await;
        }
        // A different ready source can interrupt the read between NDJSON fragments.
        if self.line.ends_with(b"\n") {
            self.line.clear();
        }
        let remaining = READ_LIMIT - self.line.len() as u64;
        (&mut self.stream)
            .take(remaining)
            .read_until(b'\n', &mut self.line)
            .await
            .map_err(io_error("read browser stream"))?;
        if self.line.is_empty() {
            return Err(io_error("read browser stream")(io::ErrorKind::UnexpectedEof.into()));
        }
        self.reads += 1;
        check_line(&self.line)
    }

    async fn write(
        &mut self,
        method: &'static str,
        params: impl Serialize,
        timeout: Duration,
    ) -> Result<Call> {
        self.write_request(method, params, timeout, None).await
    }

    async fn write_request(
        &mut self,
        method: &'static str,
        params: impl Serialize,
        timeout: Duration,
        secret_capacity: Option<usize>,
    ) -> Result<Call> {
        struct Line {
            bytes: Vec<u8>,
            secret: bool,
        }
        impl Drop for Line {
            fn drop(&mut self) {
                if self.secret {
                    Secret::wipe(&mut self.bytes);
                }
            }
        }

        #[derive(Serialize)]
        struct Request<'a, P> {
            id: &'a str,
            method: &'a str,
            params: P,
        }
        self.next_id += 1;
        let id = format!("easl-browser-{}", self.next_id);
        let deadline = Instant::now() + timeout;
        let mut line = Line {
            bytes: Vec::with_capacity(secret_capacity.unwrap_or(128)),
            secret: secret_capacity.is_some(),
        };
        serde_json::to_writer(&mut line.bytes, &Request { id: &id, method, params })
            .map_err(TransportError::Json)?;
        line.bytes.push(b'\n');
        self.writing = true;
        before_deadline(deadline, method, async {
            self.stream.get_mut().write_all(&line.bytes).await.map_err(io_error(method))
        }).await?;
        self.writing = false;
        Ok(Call { id, method, deadline, dialog: None, input: None })
    }

    async fn open(
        &mut self,
        board: &str,
        tile: &str,
        scale: f64,
        subscribe_timeout: Duration,
    ) -> Result<Opened> {
        if !self.subscribed {
            let subscribe = self.write(
                "events.subscribe",
                json!({"board": board, "events": ["surface.frame", "surface.notice", "surface.dialog", "surface.scrollUnhandled"]}),
                subscribe_timeout,
            ).await?;
            self.reply(&subscribe).await?;
            self.subscribed = true;
        }
        let open = self.write(
            "surface.stream",
            json!({"id": tile, "scale": scale, "format": "h264"}),
            OPEN_TIMEOUT,
        ).await?;
        before_deadline(open.deadline, open.method, async {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct StreamReply {
                stream: String,
                #[serde(default)]
                scroll_gestures: bool,
            }
            let mut early = Vec::new();
            let mut early_bytes = 0;
            loop {
                self.read().await?;
                match Message::read(&self.line, board, true)? {
                    Message::Reply(reply) => {
                        let StreamReply { stream, scroll_gestures } = object(reply.rpc_result(&open.id)?)?;
                        if !stream.strip_prefix("str_").is_some_and(|id| {
                            !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())
                        }) {
                            return Err(invalid("invalid browser stream id"));
                        }
                        return Ok(Opened { stream, scroll_gestures, early });
                    }
                    Message::Ignore => {}
                    _ => {
                        early_bytes += self.line.len() as u64;
                        if early.len() == MAX_CONTROL_QUEUE || early_bytes > READ_LIMIT {
                            return Err(invalid("too many events before the browser stream opened"));
                        }
                        early.push(std::mem::take(&mut self.line));
                    }
                }
            }
        }).await
    }

    async fn reply(&mut self, call: &Call) -> Result<()> {
        before_deadline(call.deadline, call.method, async {
            self.read().await?;
            let reply: Reply<'_> = parse_object(&self.line).map_err(TransportError::Json)?;
            reply.rpc_result(&call.id)?;
            Ok(())
        }).await
    }

    /// Whether all of `calls` were answered too, so that no late reply is taken for that of another stream.
    async fn stop(&mut self, stream: &str, mut calls: Vec<Call>) -> Result<bool> {
        // A failed write can leave part of a line on the socket. Disconnect instead of appending
        // a stop request to it; easld stops streams owned by the disconnected receiver.
        if self.writing {
            return Ok(false);
        }
        let stop = self.write("surface.stop", json!({"stream": stream}), STOP_TIMEOUT).await?;
        before_deadline(stop.deadline, stop.method, async {
            loop {
                // The first may have come just as the viewer left.
                if let Ok(reply) = parse_object::<Reply<'_>>(&self.line) {
                    if reply.id.0 == stop.id {
                        return match reply.rpc_result(&stop.id) {
                            Err(TransportError::Server { code, .. }) if code == "not_found" => Ok(calls.is_empty()),
                            result => result.map(|_| calls.is_empty()),
                        };
                    }
                    calls.retain(|call| reply.id.0 != call.id);
                }
                self.read().await?;
            }
        }).await
    }
}

struct Call {
    id: String,
    method: &'static str,
    deadline: Instant,
    dialog: Option<String>,
    /// How many events it brings, and who waits for the text that they copy.
    input: Option<(usize, Option<Sender<String>>)>,
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    id: Option<WireString<'a>>,
    ok: Option<bool>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    #[serde(borrow)]
    error: Option<&'a RawValue>,
    #[serde(borrow)]
    event: Option<WireString<'a>>,
    #[serde(borrow)]
    board: Option<WireString<'a>>,
    #[serde(borrow)]
    data: Option<&'a RawValue>,
}

enum Message<'a> {
    Reply(Reply<'a>),
    Frame(Frame<'a>),
    Notice(Notice<'a>),
    Dialog(WireDialog<'a>),
    ScrollUnhandled(ScrollUnhandled<'a>),
    Ignore,
}

impl<'a> Message<'a> {
    fn read(line: &'a [u8], board: &str, scroll_gestures: bool) -> Result<Self> {
        let envelope: Envelope<'_> = parse_object(line).map_err(TransportError::Json)?;
        let Some(event) = envelope.event else {
            return Ok(Self::Reply(Reply {
                id: envelope.id.ok_or(invalid("surface reply has no id"))?,
                ok: envelope.ok.ok_or(invalid("surface reply has no status"))?,
                result: envelope.result,
                error: envelope.error,
            }));
        };
        if envelope.id.is_some()
            || envelope.ok.is_some()
            || envelope.result.is_some()
            || envelope.error.is_some()
        {
            return Err(invalid("mixed surface event and reply"));
        }
        let event = event.0.as_ref();
        if !matches!(event, "surface.frame" | "surface.notice" | "surface.dialog" | "surface.scrollUnhandled")
            || (!scroll_gestures && event == "surface.scrollUnhandled")
        {
            return Ok(Self::Ignore);
        }
        let event_board = envelope.board.ok_or(invalid("missing surface event board"))?;
        if event_board.0 != board {
            return Ok(Self::Ignore);
        }
        let data = || envelope.data.ok_or(invalid("missing surface event data"));
        match event {
            "surface.frame" => Ok(Self::Frame(object(data()?)?)),
            "surface.notice" => Ok(object(data()?).map_or(Self::Ignore, Self::Notice)),
            "surface.dialog" => Ok(object(data()?).map_or(Self::Ignore, Self::Dialog)),
            "surface.scrollUnhandled" => Ok(object(data()?).map_or(Self::Ignore, Self::ScrollUnhandled)),
            _ => unreachable!(),
        }
    }
}

fn object<'a, T: Deserialize<'a>>(raw: &'a RawValue) -> Result<T> {
    parse_object(raw.get().as_bytes()).map_err(TransportError::Json)
}

fn invalid(reason: &'static str) -> TransportError {
    TransportError::InvalidReply(reason)
}

#[derive(Deserialize)]
struct Notice<'a> {
    #[serde(borrow)]
    stream: WireString<'a>,
    #[serde(borrow)]
    kind: WireString<'a>,
    #[serde(borrow)]
    reason: Option<WireString<'a>>,
    #[serde(borrow)]
    dialog: Option<WireString<'a>>,
    #[serde(borrow)]
    name: Option<WireString<'a>>,
    #[serde(borrow)]
    state: Option<WireString<'a>>,
}

#[derive(Deserialize)]
struct WireDialog<'a> {
    #[serde(borrow)]
    stream: WireString<'a>,
    #[serde(borrow)]
    dialog: WireString<'a>,
    #[serde(borrow)]
    kind: WireString<'a>,
    #[serde(borrow)]
    origin: WireString<'a>,
    #[serde(borrow)]
    message: Option<WireString<'a>>,
    #[serde(borrow)]
    text: Option<WireString<'a>>,
    #[serde(borrow)]
    choices: Option<Vec<WireString<'a>>>,
    selected: Option<i64>,
    anchor: Option<[i32; 4]>,
    #[serde(default)]
    groups: Vec<(usize, usize, String)>,
    #[serde(default)]
    disabled: Vec<usize>,
    multiple: Option<bool>,
    #[serde(borrow)]
    accept: Option<Vec<WireString<'a>>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScrollUnhandled<'a> {
    #[serde(borrow)]
    stream: WireString<'a>,
    gesture: u64,
}

#[derive(Deserialize)]
struct Size<T> { w: T, h: T }

#[derive(Deserialize)]
struct Frame<'a> {
    #[serde(borrow)]
    stream: WireString<'a>,
    #[serde(borrow)]
    data: WireString<'a>,
    seq: u64,
    input: u64,
    size: Size<f64>,
    scale: f64,
    width: u32,
    height: u32,
    format: Format,
    back: bool,
    forward: bool,
    loading: bool,
    #[serde(default)]
    refresh: bool,
    supersedes: Option<u64>,
    canvas: Option<Size<u32>>,
    offset: Option<usize>,
    total: Option<usize>,
    failed: Option<Failed>,
}

#[derive(Clone, Copy, PartialEq)]
struct FrameInfo {
    seq: u64,
    input: u64,
    size: [f64; 2],
    scale: f64,
    raster: [u32; 2],
    format: Format,
    navigation: [bool; 3],
    refresh: bool,
    supersedes: Option<u64>,
    canvas: Option<[u32; 2]>,
}

impl Frame<'_> {
    fn info(&self) -> Result<FrameInfo> {
        fn pixels([w, h]: [u32; 2]) -> bool {
            (1..=MAX_EDGE).contains(&w) && (1..=MAX_EDGE).contains(&h) && w <= MAX_PIXELS / h
        }
        let raster = [self.width, self.height];
        let canvas = self.canvas.as_ref().map(|size| [size.w, size.h]);
        let size = [self.size.w, self.size.h];
        if !(1..=MAX_INTEGER).contains(&self.seq)
            || self.input > MAX_INTEGER
            || !size.into_iter().all(|side| side.is_finite() && side > 0.0)
            || !(self.scale > 0.0 && self.scale <= 2.0)
            || !pixels(raster)
            || canvas.is_some_and(|size| !pixels(size))
            || self.supersedes.is_some_and(|seq| !(1..self.seq).contains(&seq))
        {
            return Err(invalid("invalid surface frame metadata"));
        }
        if self.refresh
            && raster != canvas.unwrap_or(raster).map(|side| side.next_multiple_of(2).max(16))
        {
            return Err(invalid("surface refresh raster does not match its canvas"));
        }
        Ok(FrameInfo {
            seq: self.seq,
            input: self.input,
            size,
            scale: self.scale,
            raster,
            format: self.format,
            navigation: [self.back, self.forward, self.loading],
            refresh: self.refresh,
            supersedes: self.supersedes,
            canvas,
        })
    }
}

struct Assembly {
    info: FrameInfo,
    total: usize,
    bytes: Vec<u8>,
}

impl Assembly {
    fn append(&mut self, frame: &Frame<'_>, info: FrameInfo, offset: usize, total: usize) -> Result<bool> {
        if self.info != info || self.total != total || self.bytes.len() != offset {
            return Err(invalid("surface refresh chunks are inconsistent or out of order"));
        }
        let length = CHUNK.min(total - offset);
        check_base64(&frame.data.0, length)?;
        STANDARD.decode_vec(frame.data.0.as_bytes(), &mut self.bytes)
            .map_err(|_| invalid("invalid surface frame base64"))?;
        if self.bytes.len() != offset + length {
            return Err(invalid("incorrect surface refresh chunk size"));
        }
        Ok(self.bytes.len() == total)
    }
}

fn check_base64(encoded: &str, max_bytes: usize) -> Result<()> {
    if encoded.is_empty() || encoded.len() > max_bytes.div_ceil(3) * 4 {
        return Err(invalid("surface frame payload exceeds its byte limit or is empty"));
    }
    Ok(())
}

#[derive(Default)]
enum Credit<'a> {
    #[default]
    Granted,
    Refresh(Assembly),
    Presenting {
        info: FrameInfo,
        delivery: Option<Pin<Box<Send<'a, Output>>>>,
        painted: Receiver<bool>,
    },
    Abandoned(u64),
}

impl<'a> Credit<'a> {
    fn current(&self) -> Option<(u64, bool)> {
        match self {
            Self::Granted => None,
            Self::Refresh(assembly) => Some((assembly.info.seq, true)),
            Self::Presenting { info, .. } => Some((info.seq, info.refresh)),
            Self::Abandoned(seq) => Some((*seq, true)),
        }
    }

    fn present(info: FrameInfo, image: Arc<RenderImage>, output: &'a Sender<Output>) -> Self {
        let (receipt, painted) = bounded(1);
        let picture = Output::Picture(Picture { image, size: info.size, painted: receipt });
        let delivery = match output.try_send(picture) {
            Ok(()) | Err(TrySendError::Closed(_)) => None,
            Err(TrySendError::Full(picture)) => Some(Box::pin(output.send(picture))),
        };
        Self::Presenting { info, delivery, painted }
    }

    async fn paint_receipt(&mut self) -> Option<FrameInfo> {
        let Self::Presenting { info, delivery, painted } = self else {
            return pending().await;
        };
        if let Some(send) = delivery {
            if send.await.is_err() {
                return None;
            }
            *delivery = None;
        }
        painted.recv().await.ok().filter(|&ok| ok).map(|_| *info)
    }
}

#[derive(Default)]
struct Controls<'a> {
    sending: Option<Pin<Box<Send<'a, Output>>>>,
    queued: VecDeque<Output>,
}

impl<'a> Controls<'a> {
    fn push(&mut self, output: &'a Sender<Output>, event: Output) -> Result<()> {
        if self.sending.is_none() {
            self.send(output, event);
        } else if self.queued.len() < MAX_CONTROL_QUEUE {
            self.queued.push_back(event);
        } else {
            return Err(invalid("too many undelivered surface events"));
        }
        Ok(())
    }

    fn send(&mut self, output: &'a Sender<Output>, event: Output) {
        if let Err(TrySendError::Full(event)) = output.try_send(event) {
            self.sending = Some(Box::pin(output.send(event)));
        }
    }

    async fn flush(&mut self, output: &'a Sender<Output>) {
        let Some(send) = &mut self.sending else {
            return pending().await;
        };
        let _ = send.await;
        self.sending = None;
        while self.sending.is_none() {
            let Some(event) = self.queued.pop_front() else {
                break;
            };
            self.send(output, event);
        }
    }
}

enum WheelDelivery {
    Page(u64),
    Declined(u64),
}

#[derive(Default)]
struct Session<'a> {
    decoder: Decoder,
    credit: Credit<'a>,
    /// A frame that came while the one before is shown.
    next: Option<(FrameInfo, Arc<RenderImage>, Option<Failed>)>,
    acknowledged: u64,
    // An ACK sent just after input may be stale. Only a refresh can be superseded in that race.
    may_supersede_from: u64,
    calls: Vec<Call>,
    scroll_gestures: bool,
    wheel: Option<WheelDelivery>,
    controls: Controls<'a>,
    dialogs: HashMap<String, bool>,
    navigation: [bool; 3],
    failed: Option<Failed>,
}

enum Wake {
    Wire,
    Input(Option<Answer>),
    Delivered,
    Painted(Option<FrameInfo>),
}

impl<'a> Session<'a> {
    async fn run(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        board: &str,
        stream: &str,
        early: Vec<Vec<u8>>,
        input: &mut Inputs<'_>,
        output: &'a Sender<Output>,
    ) -> Result<()> {
        if input.queue.is_closed() {
            return Ok(());
        }
        self.controls.push(output, Output::ScrollGestures(self.scroll_gestures))?;
        self.may_supersede_from = 1;
        self.ack(wire, stream, 0).await?;
        // For two frames at once: an older host takes no notice of it.
        self.ack(wire, stream, 0).await?;
        for line in early {
            self.message(Message::read(&line, board, self.scroll_gestures)?, wire, stream, output).await?;
        }
        loop {
            if input.queue.is_closed() || output.is_closed() {
                return Ok(());
            }
            let unanswered = self.unanswered_input();
            // From when it is known, and until the picture of the page that loaded shows.
            input.hide(self.failed.is_some() || self.next.as_ref().is_some_and(|(.., failed)| failed.is_some()));
            let read_or_paint = future::or(
                async { wire.read().await.map(|()| Wake::Wire) },
                async { Ok(Wake::Painted(self.credit.paint_receipt().await)) },
            );
            let modal = !self.dialogs.is_empty();
            let wake = future::or(
                read_or_paint,
                future::or(
                    async {
                        let answer = if modal {
                            input.modal_answer().await?
                        } else if input.may_go(unanswered) {
                            None
                        } else {
                            input.fill().await
                        };
                        Ok(Wake::Input(answer))
                    },
                    async {
                        self.controls.flush(output).await;
                        Ok(Wake::Delivered)
                    },
                ),
            );
            let deadline = self.calls.iter()
                .filter(|call| !modal || call.method != "surface.input")
                .min_by_key(|call| call.deadline);
            let event = if let Some(call) = deadline {
                before_deadline(call.deadline, call.method, wake).await
            } else {
                wake.await
            };
            if input.queue.is_closed() {
                return Ok(());
            }
            match event? {
                Wake::Wire => {
                    // Parsing borrows the read buffer; reuse it after handling the message.
                    let line = std::mem::take(&mut wire.line);
                    let result = self
                        .message(Message::read(&line, board, self.scroll_gestures)?, wire, stream, output)
                        .await;
                    wire.line = line;
                    result?;
                }
                Wake::Input(Some(answer)) => {
                    match self.dialogs.get(&answer.dialog) {
                        Some(true) if !self.calls.iter().any(|call| call.dialog.as_deref() == Some(&answer.dialog)) => {
                            self.answer(wire, stream, answer, true).await?;
                        }
                        Some(false) => {
                            self.retire_dialog(&answer.dialog);
                            self.answer(wire, stream, answer, false).await?;
                        }
                        _ => {}
                    }
                }
                Wake::Input(None) if !modal && input.may_go(unanswered) => {
                    self.send_input(wire, stream, input).await?;
                }
                Wake::Input(None) | Wake::Delivered => {}
                Wake::Painted(None) => return Ok(()),
                Wake::Painted(Some(frame)) => {
                    self.ack(wire, stream, frame.seq).await?;
                    self.credit = Credit::Granted;
                    if let Some((info, image, failed)) = self.next.take() {
                        self.show(info, image, failed, output)?;
                    }
                    self.acknowledged = frame.seq;
                    self.may_supersede_from = if frame.refresh {
                        frame.supersedes.unwrap_or(frame.seq)
                    } else {
                        frame.seq + 1
                    };
                }
            }
        }
    }

    fn unanswered_input(&self) -> usize {
        self.calls.iter().filter(|call| call.input.is_some()).count()
    }

    async fn request(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        method: &'static str,
        params: impl Serialize,
    ) -> Result<()> {
        if self.calls.iter().filter(|call| call.method != "surface.answer" && call.input.is_none()).count() == MAX_PENDING {
            return Err(invalid("too many unanswered surface requests"));
        }
        self.calls.push(wire.write(method, params, CALL_TIMEOUT).await?);
        Ok(())
    }

    async fn ack(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        stream: &str,
        frame: u64,
    ) -> Result<()> {
        self.request(wire, "surface.ack", json!({"stream": stream, "frame": frame})).await
    }

    async fn answer(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        stream: &str,
        answer: Answer,
        report_outcome: bool,
    ) -> Result<()> {
        #[derive(Default, Serialize)]
        struct Params<'a> {
            stream: &'a str,
            dialog: &'a str,
            accept: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            text: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            user: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            password: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            choice: Option<usize>,
            #[serde(skip_serializing_if = "Option::is_none")]
            files: Option<&'a [SurfaceFile]>,
        }
        if self.calls.iter().filter(|call| call.method == "surface.answer").count() == MAX_PENDING {
            return Err(invalid("too many unanswered surface requests"));
        }
        let mut params = Params { stream, dialog: &answer.dialog, accept: answer.accept(), ..Params::default() };
        match &answer.value {
            AnswerValue::Text(text) => params.text = Some(text),
            AnswerValue::Login { user, password } => {
                params.user = Some(user);
                params.password = Some(&password.0);
            }
            AnswerValue::Choice(choice) => params.choice = Some(*choice),
            AnswerValue::Files(files) => params.files = Some(files),
            AnswerValue::Accept | AnswerValue::Cancel | AnswerValue::Paths(_) => {}
        }
        // Reserve worst-case JSON escaping so a credential-bearing allocation never grows.
        let secret_capacity = params.password.map(|password| {
            256 + 6 * (stream.len() + answer.dialog.len() + params.user.unwrap_or_default().len() + password.len())
        });
        let mut call = wire.write_request("surface.answer", params, CALL_TIMEOUT, secret_capacity).await?;
        call.dialog = report_outcome.then_some(answer.dialog);
        self.calls.push(call);
        Ok(())
    }

    fn retire_dialog(&mut self, id: &str) {
        if self.dialogs.remove(id).is_none() {
            return;
        }
        // The page can hold an input reply while waiting for its dialog to be answered.
        if self.dialogs.is_empty() {
            for call in self.calls.iter_mut().filter(|call| call.input.is_some()) {
                call.deadline = Instant::now() + CALL_TIMEOUT;
            }
        }
    }

    fn answer_result(
        &mut self,
        id: Option<String>,
        result: Result<&RawValue>,
        output: &'a Sender<Output>,
    ) -> Result<()> {
        let Some(id) = id.filter(|id| self.dialogs.contains_key(id)) else { return Ok(()) };
        let outcome = match result {
            Ok(_) => AnswerOutcome::Accepted,
            Err(TransportError::Server { code, .. }) if code == "invalid_params" => AnswerOutcome::InvalidParams,
            Err(_) => AnswerOutcome::Failed,
        };
        if outcome != AnswerOutcome::InvalidParams {
            self.retire_dialog(&id);
        }
        self.controls.push(output, Output::DialogAnswered { id, outcome })
    }

    async fn send_input(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        stream: &str,
        input: &mut Inputs<'_>,
    ) -> Result<()> {
        #[derive(Serialize)]
        struct Batch<'a> { stream: &'a str, events: &'a [Value] }
        input.assign_sequences(self.scroll_gestures, &mut self.wheel)?;
        if input.queue.is_closed() || input.batch.is_empty() {
            return Ok(());
        }
        // The host cancels an outstanding refresh on fresh input. Ignore its late paint receipt
        // and any residual chunks; the replacement must declare the canceled sequence range.
        if let Some((seq, true)) = self.credit.current() {
            self.credit = Credit::Abandoned(seq);
        }
        let mut call = wire.write("surface.input", Batch { stream, events: &input.batch }, CALL_TIMEOUT).await?;
        call.input = Some((input.batch.len(), input.copy.take()));
        self.calls.push(call);
        input.batch.clear();
        Ok(())
    }

    async fn message(
        &mut self,
        message: Message<'_>,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        stream: &str,
        output: &'a Sender<Output>,
    ) -> Result<()> {
        match message {
            Message::Reply(reply) => {
                let index = self.calls.iter().position(|call| reply.id.0 == call.id)
                    .ok_or(invalid("unexpected surface reply id"))?;
                let call = self.calls.remove(index);
                let result = reply.rpc_result(&call.id);
                if call.method == "surface.answer" {
                    return self.answer_result(call.dialog, result, output);
                }
                let result = result?;
                if let Some((sent, copied)) = call.input {
                    #[derive(Deserialize)]
                    struct Accepted { accepted: usize, text: Option<String> }
                    let Accepted { accepted, text } = object(result)?;
                    if sent != accepted {
                        return Err(invalid("surface input batch was not accepted"));
                    }
                    if let (Some(reply), Some(text)) = (copied, text) {
                        let _ = reply.try_send(text);
                    }
                }
                Ok(())
            }
            Message::Notice(notice) if notice.stream.0 == stream => {
                if notice.kind.0 == "closed" {
                    return Err(TransportError::Server {
                        code: "unavailable".into(),
                        message: notice.reason.map_or_else(|| "browser stream closed".into(), |reason| reason.0.into_owned()),
                    });
                }
                if notice.kind.0 == "dialogClosed" {
                    if let Some(id) = notice.dialog.filter(|id| !id.0.is_empty()) {
                        self.retire_dialog(&id.0);
                        self.controls.push(output, Output::DialogClosed(id.0.into_owned()))?;
                    }
                } else {
                    self.controls.push(output, Output::Notice(SurfaceNotice {
                        kind: notice.kind.0.into_owned(),
                        reason: notice.reason.map(|reason| reason.0.into_owned()),
                        name: notice.name.map(|name| name.0.into_owned()),
                        state: notice.state.map(|state| state.0.into_owned()),
                        folder: None,
                    }))?;
                }
                Ok(())
            }
            Message::Dialog(dialog) if dialog.stream.0 == stream && !dialog.dialog.0.is_empty() => {
                let id = dialog.dialog.0.into_owned();
                if self.dialogs.contains_key(&id) {
                    return Ok(());
                }
                let string = |text: Option<WireString<'_>>| text.map_or_else(String::new, |text| text.0.into_owned());
                let strings = |items: Option<Vec<WireString<'_>>>| {
                    items.into_iter().flatten().map(|item| item.0.into_owned()).collect()
                };
                let kind = match dialog.kind.0.as_ref() {
                    "alert" => DialogKind::Alert,
                    "confirm" => DialogKind::Confirm,
                    "prompt" => DialogKind::Prompt(string(dialog.text)),
                    "login" => DialogKind::Login(string(dialog.text)),
                    "select" => DialogKind::Select(SelectMenu {
                        choices: strings(dialog.choices),
                        selected: dialog.selected.and_then(|index| usize::try_from(index).ok()),
                        anchor: dialog.anchor,
                        groups: dialog.groups,
                        disabled: dialog.disabled,
                    }),
                    "file" => DialogKind::File {
                        multiple: dialog.multiple.unwrap_or_default(), accept: strings(dialog.accept), take: Take::Contents,
                    },
                    _ => return self.answer(wire, stream, Answer { dialog: id, value: AnswerValue::Cancel }, false).await,
                };
                if self.dialogs.len() == MAX_CONTROL_QUEUE {
                    return Err(invalid("too many open surface dialogs"));
                }
                self.dialogs.insert(id.clone(), matches!(kind, DialogKind::Login(_) | DialogKind::Select(_) | DialogKind::File { .. }));
                self.controls.push(output, Output::Dialog(Dialog {
                    id,
                    origin: dialog.origin.0.into_owned(),
                    message: string(dialog.message),
                    kind,
                }))?;
                Ok(())
            }
            Message::ScrollUnhandled(event)
                if event.stream.0 == stream
                    && (1..=MAX_INTEGER).contains(&event.gesture)
                    && matches!(self.wheel, Some(WheelDelivery::Page(gesture)) if gesture == event.gesture) =>
            {
                self.wheel = Some(WheelDelivery::Declined(event.gesture));
                self.controls.push(output, Output::ScrollUnhandled(event.gesture))
            }
            Message::Frame(frame) if frame.stream.0 == stream => self.frame(frame, wire, stream, output).await,
            _ => Ok(()),
        }
    }

    async fn frame(
        &mut self,
        frame: Frame<'_>,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        stream: &str,
        output: &'a Sender<Output>,
    ) -> Result<()> {
        let info = frame.info()?;
        let current = self.credit.current();
        if matches!(self.credit, Credit::Abandoned(seq) if seq == info.seq) && info.refresh {
            return Ok(());
        }
        let continuing = matches!(&self.credit, Credit::Refresh(assembly) if assembly.info.seq == info.seq);
        let follows = current == Some((info.seq - 1, false)) && !info.refresh && info.supersedes.is_none();
        if !continuing && !follows {
            let next = self.acknowledged + 1;
            if info.seq < next
                || info.supersedes.is_some_and(|first| first < self.may_supersede_from || first > next)
                || (info.seq > next && info.supersedes.is_none())
                || current.is_some_and(|(seq, refresh)| !refresh || seq >= info.seq || info.supersedes.is_none())
            {
                return Err(invalid("surface frame exceeds credit or has an undeclared sequence gap"));
            }
            self.credit = Credit::Granted;
        }
        let bytes = match (info.refresh, frame.offset, frame.total) {
            (true, Some(offset), Some(total)) if info.format == Format::H264
                && total <= MAX_REFRESH && offset < total && offset.is_multiple_of(CHUNK) =>
            {
                if !continuing {
                    if offset != 0 {
                        return Err(invalid("surface refresh did not start at offset zero"));
                    }
                    self.credit = Credit::Refresh(Assembly {
                        info,
                        total,
                        bytes: Vec::with_capacity(total + 2),
                    });
                }
                let Credit::Refresh(assembly) = &mut self.credit else { unreachable!() };
                let complete = assembly.append(&frame, info, offset, total)?;
                self.request(wire, "surface.progress", json!({"stream": stream, "frame": info.seq, "offset": offset})).await?;
                if !complete {
                    return Ok(());
                }
                let Credit::Refresh(assembly) = std::mem::take(&mut self.credit) else { unreachable!() };
                assembly.bytes
            }
            (false, None, None) if !continuing => {
                let limit = if info.format == Format::H264 { MAX_MOTION } else { MAX_IMAGE };
                check_base64(&frame.data.0, limit)?;
                let bytes = STANDARD.decode(frame.data.0.as_bytes())
                    .map_err(|_| invalid("invalid surface frame base64"))?;
                if bytes.is_empty() || bytes.len() > limit {
                    return Err(invalid("surface frame payload exceeds its byte limit or is empty"));
                }
                bytes
            }
            _ => return Err(invalid("invalid surface refresh transport")),
        };
        let image = self.decoder.decode(info.format, &bytes, info.raster, info.canvas, info.supersedes.is_some())?;
        if follows {
            self.next = Some((info, image, frame.failed));
            return Ok(());
        }
        self.show(info, image, frame.failed, output)
    }

    /// Hands over a picture with what its frame says of the page: neither is news before the other.
    fn show(
        &mut self, info: FrameInfo, image: Arc<RenderImage>, failed: Option<Failed>, output: &'a Sender<Output>,
    ) -> Result<()> {
        self.credit = Credit::present(info, image, output);
        if self.navigation != info.navigation || self.failed != failed {
            (self.navigation, self.failed) = (info.navigation, failed);
            let [back, forward, loading] = info.navigation;
            let (url, trouble) = self.failed.as_ref().map(|failed| (failed.url.clone(), failed.trouble(loading))).unzip();
            self.controls.push(output, Output::Page(PageState { url, back, forward, loading, trouble, ..Default::default() }))?;
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
#[path = "browser_surface_tests.rs"]
mod tests;
