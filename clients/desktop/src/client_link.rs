//! The app as a client of `easld` (`client.attach`): a connection of its own to a board's host, on
//! which the host asks for what only an app that shows the board can answer. A [`Service`] answers;
//! a [`ClientLink`] attaches, passes each call to the service that takes it, and attaches again
//! when the services, the focus or the connection change.
//!
//! A connection serves one board. `easld` types no prompt through one that shows several, as a
//! terminal's id alone does not say which of them it was meant for.
//!
//! Nothing here runs while the host is quiet: the worker waits for a line, for something to send,
//! or for a change of its board, and for a timer only until a request is answered or a host that
//! is away is tried again.

use super::{Link, READ_LIMIT, Reply as HostReply, TransportError, WireString, check_line, encode_rpc, io_error};
#[cfg(unix)]
use super::live::{RPC_TIMEOUT, open_socket};
use super::live::{ANSWER_TIMEOUT, RELAY_SUBSCRIBE_TIMEOUT, before_deadline};
use crate::model::parse_object;
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use smol::{
    Timer,
    channel::{Receiver, Sender},
    future,
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
};
use std::{
    collections::HashMap,
    fs,
    future::Future,
    hash::{BuildHasher, RandomState},
    io::{self, Read, Seek, Write},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// The `version` of `schema/easl-api.json` that this was written against, which `easld` compares
/// with its own.
const SCHEMA_VERSION: u64 = 2;
/// The longest line `easld` reads. It closes a connection that sends a longer one, which would fail
/// every other call on it.
const MAX_LINE: usize = 64 << 20;
const MAX_RETRY: Duration = Duration::from_secs(60);
/// A connection that lasted this long was a good one: the next failure starts the delays over.
const SETTLED: Duration = Duration::from_secs(30);
/// How long after the host heard where the user is it hears that they still are.
const AGAIN: Duration = Duration::from_secs(60);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Answers some of the host's calls. One service may serve every board's link.
pub trait Service: Send + Sync + 'static {
    /// The methods it can answer now, by their names in `client.attach` `serves`. After a change,
    /// [`ClientLink::refresh`] tells the host.
    fn serves(&self) -> Vec<&'static str>;

    /// Whether it answers `call`. The first service that does gets it: one method can be two
    /// services', as `object.reload` is of a page and of a diagram.
    fn takes(&self, call: &Call) -> bool {
        self.serves().contains(&call.method.as_str())
    }

    /// Takes a call of one of those methods. It runs on the connection's own worker, which reads
    /// nothing meanwhile, so it hands anything slow to another thread, `reply` with it.
    fn call(&self, call: Call, reply: Reply);

    /// `link` is attached: a new connection, whose earlier one, if any, is gone with its calls
    /// and streams.
    fn attached(&self, _link: &Pusher) {}
}

/// A call from the host.
#[derive(Debug)]
pub struct Call {
    pub method: String,
    pub params: Box<RawValue>,
    /// `surface.stream`: which of the stream's events its viewer hears.
    pub surface_events: Vec<String>,
    /// The connection it came on, and the board that connection serves. What it starts, such as a
    /// stream, belongs to that connection and ends with it.
    pub link: Pusher,
}

impl Call {
    pub fn board(&self) -> &str {
        self.link.board()
    }

    /// Its params as `T`, or the refusal to answer with.
    pub fn parse<'a, T: Deserialize<'a>>(&'a self) -> Result<T, Failure> {
        serde_json::from_str(self.params.get())
            .map_err(|error| Failure::new("invalid_params", format!("{}: {error}", self.method)))
    }
}

/// Why a call failed, as the host passes it on: a code of the API, and one line for its caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: &'static str,
    pub message: String,
}

impl Failure {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new("unavailable", message)
    }
}

/// The one answer to a [`Call`], from any thread. Dropped, it answers `unavailable`. It goes out on
/// the connection the call came on, or, once that is gone, nowhere.
#[derive(Debug)]
pub struct Reply {
    id: Option<String>,
    method: String,
    out: Sender<Vec<u8>>,
}

impl Reply {
    pub fn ok(mut self, result: impl Serialize) {
        #[derive(Serialize)]
        struct Line<'a, T> {
            id: &'a str,
            ok: bool,
            result: T,
        }

        let Some(id) = self.id.take() else { return };
        match line(&Line { id: &id, ok: true, result }) {
            Ok(line) => self.send(line),
            Err(failure) => self.fail(&id, failure.code, &failure.message),
        }
    }

    pub fn error(mut self, code: &str, message: impl AsRef<str>) {
        if let Some(id) = self.id.take() {
            self.fail(&id, code, message.as_ref());
        }
    }

    pub fn finish(self, result: Result<impl Serialize, Failure>) {
        match result {
            Ok(result) => self.ok(result),
            Err(failure) => self.error(failure.code, failure.message),
        }
    }

    /// Nobody waits for it any more: its connection is gone.
    pub fn is_closed(&self) -> bool {
        self.out.is_closed()
    }

    /// Resolves once nobody waits for it any more.
    pub async fn closed(&self) {
        self.out.closed().await;
    }

    fn fail(&self, id: &str, code: &str, message: &str) {
        #[derive(Serialize)]
        struct Line<'a> {
            id: &'a str,
            ok: bool,
            error: Body<'a>,
        }

        #[derive(Serialize)]
        struct Body<'a> {
            code: &'a str,
            message: &'a str,
        }

        if let Ok(line) = line(&Line { id, ok: false, error: Body { code, message } }) {
            self.send(line);
        }
    }

    fn send(&self, line: Vec<u8>) {
        let _ = self.out.try_send(line);
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.fail(&id, "unavailable", &format!("the app gave up on {} before it answered", self.method));
        }
    }
}

fn line(value: &impl Serialize) -> Result<Vec<u8>, Failure> {
    let mut line = serde_json::to_vec(value).map_err(|error| Failure::new("internal", error.to_string()))?;
    line.push(b'\n');
    if line.len() > MAX_LINE {
        return Err(Failure::new(
            "too_large",
            format!("the answer takes {} MiB, over the {} MiB the host reads", line.len() >> 20, MAX_LINE >> 20),
        ));
    }
    Ok(line)
}

/// Sends to the host over one attached connection, from any thread. It ends with the connection:
/// a [`Service`] gets the next one's in [`Service::attached`].
#[derive(Clone, Debug)]
pub struct Pusher(Arc<Connection>);

#[derive(Debug)]
struct Connection {
    host: Arc<Link>,
    board: Arc<str>,
    out: Sender<Vec<u8>>,
    waiting: Mutex<Waiting>,
}

#[derive(Debug, Default)]
struct Waiting {
    last: u64,
    requests: HashMap<String, Sender<Result<Value, TransportError>>>,
}

impl Pusher {
    /// How the connection reaches the host. Boards of two hosts can have one ID: it comes from the
    /// path of their folder.
    pub fn host(&self) -> &Link {
        &self.0.host
    }

    /// The board the connection serves.
    pub fn board(&self) -> &str {
        &self.0.board
    }

    /// One that is open for as long as what it sends is kept.
    #[cfg(test)]
    pub(super) fn fake(host: Link, board: &str) -> (Self, Receiver<Vec<u8>>) {
        let (out, lines) = smol::channel::unbounded();
        (Self(Arc::new(Connection { host: Arc::new(host), board: board.into(), out, waiting: Mutex::default() })), lines)
    }

    /// Pushes an event line, such as a stream's `surface.frame`. False once the connection is gone,
    /// or if the event is longer than a line may be.
    pub fn event(&self, name: &str, board: &str, data: impl Serialize) -> bool {
        // The host knows a pushed event by the first bytes of its line, so `event` comes first.
        #[derive(Serialize)]
        struct Line<'a, T> {
            event: &'a str,
            board: &'a str,
            data: T,
        }

        line(&Line { event: name, board, data }).is_ok_and(|line| self.0.out.try_send(line).is_ok())
    }

    /// Asks the host. [`TransportError::Unsent`] means nothing went out, and
    /// [`TransportError::Unconfirmed`] that the connection ended first. It waits as long as the
    /// connection lasts: a caller with a deadline races it.
    pub fn request(
        &self,
        method: &str,
        params: impl Serialize,
    ) -> future::Boxed<Result<Value, TransportError>> {
        let (reply, answer) = smol::channel::bounded(1);
        let id = {
            let mut waiting = lock(&self.0.waiting);
            waiting.last += 1;
            let id = format!("easl-client-{}", waiting.last);
            waiting.requests.insert(id.clone(), reply);
            id
        };
        let sent = encode_rpc(&id, method, &params)
            .and_then(|line| self.0.out.try_send(line).map_err(|_| TransportError::Unsent));
        let forget = Forget(self.0.clone(), id);
        Box::pin(async move {
            let _forget = forget;
            sent?;
            answer.recv().await.unwrap_or(Err(TransportError::Unconfirmed))
        })
    }

    pub fn is_closed(&self) -> bool {
        self.0.out.is_closed()
    }

    /// Resolves once the connection is gone.
    pub async fn closed(&self) {
        self.0.out.closed().await;
    }
}

/// Takes a request nobody waits for any more off the list, so its late answer is dropped.
struct Forget(Arc<Connection>, String);

impl Drop for Forget {
    fn drop(&mut self) {
        lock(&self.0.waiting).requests.remove(&self.1);
    }
}

/// Which app this is to the hosts it attaches to: `client.attach`'s `identity`, which a browser
/// tile's `drawingMachine` names. It lasts from one run to the next, so one process holds it at a
/// time.
#[derive(Debug)]
pub struct Identity {
    id: String,
    /// The locked file that keeps it. None: the id is this run's alone.
    held: Option<fs::File>,
}

impl Identity {
    const FILE: &str = "client-id";

    /// The identity kept in `dir`, made the first time. Without a directory, or while another
    /// process has it, one for this run. Reads and writes files, so not for the UI thread.
    pub fn claim(dir: Option<&Path>) -> Self {
        let kept = dir.and_then(|dir| match Self::kept(dir) {
            Ok(kept) => kept,
            Err(error) => {
                eprintln!("easl: no lasting identity in {}: {error}", dir.join(Self::FILE).display());
                None
            }
        });
        kept.unwrap_or_else(|| Self { id: Self::make(), held: None })
    }

    /// None while another process holds it.
    fn kept(dir: &Path) -> io::Result<Option<Self>> {
        fs::create_dir_all(dir)?;
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(dir.join(Self::FILE))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if file.metadata()?.permissions().mode() & 0o077 != 0 {
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
        }
        let mut text = String::new();
        (&mut file).take(256).read_to_string(&mut text)?;
        let id = match text.trim() {
            // New, or a first write that never finished.
            "" => {
                let id = Self::make();
                file.set_len(0)?;
                file.rewind()?;
                file.write_all(format!("{id}\n").as_bytes())?;
                file.sync_all()?;
                id
            }
            id if Self::valid(id) => id.to_owned(),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "the file holds no id")),
        };
        Ok(Some(Self { id, held: Some(file) }))
    }

    fn make() -> String {
        // The standard library seeds each hasher from the system's randomness.
        let random = || RandomState::new().hash_one(Instant::now());
        format!("mch_{:016x}{:016x}", random(), random())
    }

    /// As the host has an id: `^[a-z]+_[0-9A-Za-z]+$`.
    fn valid(id: &str) -> bool {
        id.split_once('_').is_some_and(|(kind, tail)| {
            !kind.is_empty()
                && kind.bytes().all(|b| b.is_ascii_lowercase())
                && !tail.is_empty()
                && tail.bytes().all(|b| b.is_ascii_alphanumeric())
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// The next run has it too. A tile made to draw on one that does not last is left without its
    /// machine when this process ends.
    pub fn lasting(&self) -> bool {
        self.held.is_some()
    }
}

/// The host's name, as `client.attach` gives it to people.
pub fn machine_name() -> String {
    #[cfg(unix)]
    let name = {
        let mut name = [0_u8; 256];
        // SAFETY: the buffer is writable for the length given.
        let status = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) };
        let end = name.iter().position(|&byte| byte == 0).unwrap_or(name.len());
        (status == 0).then(|| String::from_utf8_lossy(&name[..end]).into_owned())
    };
    #[cfg(not(unix))]
    let name = std::env::var("COMPUTERNAME").ok();
    let name = name.unwrap_or_default();
    match name.split('.').next() {
        Some(short) if !short.is_empty() => short.to_owned(),
        _ => "this machine".to_owned(),
    }
}

#[derive(Default)]
struct State {
    /// The user looks at the board now.
    focused: bool,
    /// How often the user has come to the board, or still did something there after a while.
    came: u64,
    /// `came` as the host last heard of it.
    heard: u64,
    /// When the user last came. None: the host may have forgotten that they did.
    told: Option<Instant>,
    /// The host has the board open again since the last attach.
    reopened: bool,
}

/// One board's place on its host. Dropping it detaches.
pub struct ClientLink {
    state: Arc<Mutex<State>>,
    changed: Sender<()>,
}

impl ClientLink {
    /// `board` on the host `link` reaches, and the worker that keeps it attached. The worker runs
    /// until the `ClientLink` drops; run it to that end, where it reaps its relay.
    pub fn new(
        link: Link,
        board: &str,
        identity: Arc<Identity>,
        services: Vec<Arc<dyn Service>>,
    ) -> (Self, impl Future<Output = ()> + Send + use<>) {
        let (changed, changes) = smol::channel::bounded(1);
        let state = Arc::new(Mutex::new(State::default()));
        let worker =
            Worker { host: link.into(), board: board.into(), identity, services, state: state.clone(), changes };
        (Self { state, changed }, worker.run())
    }

    /// Whether the user looks at the board now. The host sends a call that several apps could
    /// answer to the one whose user came to the board last.
    pub fn set_focused(&self, focused: bool) {
        let mut state = lock(&self.state);
        if state.focused != focused {
            state.focused = focused;
            if focused {
                self.came(&mut state);
            }
        }
    }

    /// The user did something in the window. They may come back to it from another machine without its
    /// focus changing, so the host hears of them again, at most once in [`AGAIN`].
    pub fn acted(&self) {
        let mut state = lock(&self.state);
        if state.focused && state.told.is_none_or(|told| told.elapsed() >= AGAIN) {
            self.came(&mut state);
        }
    }

    fn came(&self, state: &mut State) {
        state.came += 1;
        state.told = Some(Instant::now());
        self.wake();
    }

    /// Attaches again if the services' methods changed.
    pub fn refresh(&self) {
        self.wake();
    }

    /// The host has the board open again. A host that closed it forgot this app showed it, so this
    /// attaches again, at once even if the worker waits to try a host that was away.
    pub fn reopened(&self) {
        lock(&self.state).reopened = true;
        self.wake();
    }

    fn wake(&self) {
        // Full: the worker has yet to look, and will see this too.
        let _ = self.changed.try_send(());
    }
}

struct Worker {
    host: Arc<Link>,
    board: Arc<str>,
    identity: Arc<Identity>,
    services: Vec<Arc<dyn Service>>,
    state: Arc<Mutex<State>>,
    changes: Receiver<()>,
}

fn retry_delay(failures: u32) -> Duration {
    Duration::from_secs(1 << failures.min(6)).min(MAX_RETRY)
}

impl Worker {
    async fn run(self) {
        let mut failures = 0;
        let mut said = None;
        while !self.changes.is_closed() {
            let started = Instant::now();
            lock(&self.state).reopened = false;
            let result = match &*self.host {
                #[cfg(unix)]
                Link::Socket(socket) => match open_socket(socket, RPC_TIMEOUT).await {
                    Ok(stream) => self.serve(stream, RPC_TIMEOUT).await,
                    Err(error) => Err(error),
                },
                Link::Relay(relay) => relay.run(|pipe| self.serve(pipe, RELAY_SUBSCRIBE_TIMEOUT)).await,
            };
            let Err(error) = result else { return };
            if started.elapsed() >= SETTLED {
                failures = 0;
            }
            // Once for each reason: a host that is away stays away for a while.
            let error = error.to_string();
            if said.as_ref() != Some(&error) {
                eprintln!("easl: not attached to board {}: {error}", self.board);
                said = Some(error);
            }
            let retry = Timer::after(retry_delay(failures));
            failures += 1;
            future::or(async { let _ = retry.await; }, async {
                while !lock(&self.state).reopened && self.changes.recv().await.is_ok() {}
            })
            .await;
        }
    }

    /// One connection. `Ok` once the [`ClientLink`] is dropped.
    async fn serve(
        &self,
        stream: impl AsyncRead + AsyncWrite + Unpin,
        timeout: Duration,
    ) -> Result<(), TransportError> {
        let (read, write) = smol::io::split(stream);
        let (out, lines) = smol::channel::unbounded();
        let link = Pusher(Arc::new(Connection {
            host: self.host.clone(),
            board: self.board.clone(),
            out,
            waiting: Mutex::default(),
        }));
        let _hangup = Hangup(&link);
        future::or(
            self.attach(&link, timeout),
            future::or(send_lines(write, &lines), self.read(read, &link)),
        )
        .await
    }

    /// Attaches, and again whenever what it says to the host changed.
    async fn attach(&self, link: &Pusher, timeout: Duration) -> Result<(), TransportError> {
        #[derive(Serialize)]
        struct Attach<'a> {
            version: u64,
            schema: &'a str,
            app: &'a str,
            host: &'a str,
            identity: &'a str,
            serves: &'a [&'static str],
            boards: [&'a str; 1],
            #[serde(skip_serializing_if = "Option::is_none")]
            focused: Option<&'a str>,
        }

        let host = machine_name();
        let mut told: Option<Vec<&'static str>> = None;
        loop {
            let mut serves: Vec<_> = self.services.iter().flat_map(|service| service.serves()).collect();
            serves.sort_unstable();
            serves.dedup();
            let first = told.is_none();
            let (came, reopened) = {
                let mut state = lock(&self.state);
                (Some(state.came).filter(|came| *came != state.heard), std::mem::take(&mut state.reopened))
            };
            if came.is_some() || reopened || told.as_ref() != Some(&serves) {
                let attached = link.request(
                    "client.attach",
                    Attach {
                        version: SCHEMA_VERSION,
                        // By this name `easld` knows that calls are taken up in the order they come.
                        schema: concat!("easl-desktop ", env!("CARGO_PKG_VERSION")),
                        app: env!("CARGO_PKG_VERSION"),
                        host: &host,
                        identity: self.identity.id(),
                        serves: &serves,
                        boards: [&*self.board],
                        focused: came.map(|_| &*self.board),
                    },
                );
                let limit = if first { timeout } else { ANSWER_TIMEOUT };
                before_deadline(Instant::now() + limit, "client.attach", attached).await?;
                // Not before: the user's coming would go with a connection that ends.
                let mut state = lock(&self.state);
                if let Some(came) = came {
                    state.heard = came;
                } else if first || reopened {
                    // They may be elsewhere by now, so the host hears of them with the next thing they do.
                    state.told = None;
                }
                drop(state);
                told = Some(serves);
                if first {
                    for service in &self.services {
                        service.attached(link);
                    }
                }
            }
            if self.changes.recv().await.is_err() {
                return Ok(());
            }
        }
    }

    async fn read(&self, stream: impl AsyncRead + Unpin, link: &Pusher) -> Result<(), TransportError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Line<'a> {
            #[serde(borrow)]
            id: Option<WireString<'a>>,
            #[serde(borrow)]
            method: Option<WireString<'a>>,
            #[serde(borrow)]
            params: Option<&'a RawValue>,
            #[serde(default)]
            surface_events: Vec<String>,
            ok: Option<bool>,
            #[serde(borrow)]
            result: Option<&'a RawValue>,
            #[serde(borrow)]
            error: Option<&'a RawValue>,
        }

        let mut stream = BufReader::new(stream);
        let mut bytes = Vec::new();
        loop {
            // One long line is not to hold its memory while the host is quiet.
            if bytes.capacity() > 1 << 20 {
                bytes = Vec::new();
            }
            bytes.clear();
            (&mut stream)
                .take(READ_LIMIT)
                .read_until(b'\n', &mut bytes)
                .await
                .map_err(io_error("read client link"))?;
            if bytes.is_empty() {
                return Err(io_error("read client link")(io::ErrorKind::UnexpectedEof.into()));
            }
            check_line(&bytes)?;
            let line: Line<'_> = parse_object(&bytes).map_err(TransportError::Json)?;
            let Some(id) = line.id else { continue };
            if let Some(method) = line.method {
                self.call(
                    link,
                    id.0.into_owned(),
                    method.0.into_owned(),
                    line.params.map_or_else(|| RawValue::from_string("{}".into()).unwrap(), ToOwned::to_owned),
                    line.surface_events,
                );
            } else if let Some(ok) = line.ok {
                let waiting = lock(&link.0.waiting).requests.remove(&*id.0);
                if let Some(waiting) = waiting {
                    let expected = id.0.clone();
                    let answer = HostReply { id, ok, result: line.result, error: line.error }
                        .rpc_result(&expected)
                        .and_then(|raw| serde_json::from_str(raw.get()).map_err(TransportError::Json));
                    let _ = waiting.try_send(answer);
                }
            }
            // Lines that are always ready must still let the answers out.
            future::yield_now().await;
        }
    }

    fn call(&self, link: &Pusher, id: String, method: String, params: Box<RawValue>, surface_events: Vec<String>) {
        let reply = Reply { id: Some(id), method: method.clone(), out: link.0.out.clone() };
        let call = Call { method, params, surface_events, link: link.clone() };
        match self.services.iter().find(|service| service.takes(&call)) {
            Some(service) => service.call(call, reply),
            None => reply.error("unsupported", format!("this app does not serve {}", call.method)),
        }
    }
}

/// Ends what waits on a connection when its worker leaves it.
struct Hangup<'a>(&'a Pusher);

impl Drop for Hangup<'_> {
    fn drop(&mut self) {
        // Closed first, so that a request made from here on finds it so.
        self.0.0.out.close();
        lock(&self.0.0.waiting).requests.clear();
    }
}

async fn send_lines(mut stream: impl AsyncWrite + Unpin, lines: &Receiver<Vec<u8>>) -> Result<(), TransportError> {
    while let Ok(line) = lines.recv().await {
        stream.write_all(&line).await.map_err(io_error("write client link"))?;
        if lines.is_empty() {
            stream.flush().await.map_err(io_error("write client link"))?;
        }
    }
    future::pending().await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        io::BufRead,
        os::unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
        path::PathBuf,
        sync::atomic::{AtomicBool, Ordering},
    };

    /// A host's socket. Its reads end after a while, so that a client that says nothing fails.
    struct Host {
        dir: tempfile::TempDir,
        listener: UnixListener,
    }

    struct Wire(std::io::BufReader<UnixStream>);

    impl Host {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let socket = Self::socket(&dir);
            let listener = UnixListener::bind(&socket).unwrap();
            fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
            Self { dir, listener }
        }

        fn socket(dir: &tempfile::TempDir) -> PathBuf {
            dir.path().join("easl.sock")
        }

        fn link(&self, service: Arc<dyn Service>, focused: bool) -> (ClientLink, smol::Task<()>) {
            let identity = Arc::new(Identity::claim(Some(self.dir.path())));
            let (link, worker) =
                ClientLink::new(Link::Socket(Self::socket(&self.dir)), "brd_one", identity, vec![service]);
            link.set_focused(focused);
            (link, smol::spawn(worker))
        }

        fn accept(&self) -> Wire {
            let (stream, _) = self.listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            Wire(std::io::BufReader::new(stream))
        }
    }

    impl Wire {
        fn read(&mut self) -> Value {
            let mut line = String::new();
            self.0.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        }

        fn write(&mut self, line: &Value) {
            self.0.get_mut().write_all(format!("{line}\n").as_bytes()).unwrap();
        }

        /// The next `client.attach`, accepted.
        fn attach(&mut self) -> Value {
            let mut request = self.read();
            assert_eq!(request["method"], "client.attach");
            self.write(&json!({"id": request["id"], "ok": true, "result": {"client": "cli_1", "version": 2, "schema": "x"}}));
            request["params"].take()
        }

        fn call(&mut self, id: &str, method: &str, params: Value) -> Value {
            self.write(&json!({"id": id, "method": method, "params": params}));
            self.read()
        }
    }

    #[derive(Default)]
    struct Echo {
        reads: AtomicBool,
        attached: Mutex<Vec<Pusher>>,
    }

    impl Service for Echo {
        fn serves(&self) -> Vec<&'static str> {
            let mut serves = vec!["view.get", "agent.prompt"];
            serves.extend(self.reads.load(Ordering::Relaxed).then_some("agent.read"));
            serves
        }

        fn call(&self, call: Call, reply: Reply) {
            match call.method.as_str() {
                "view.get" => {
                    std::thread::spawn(move || {
                        call.link.event("surface.frame", call.board(), json!({"stream": "srf_1"}));
                        reply.ok(json!({"board": call.board(), "asked": call.params}));
                    });
                }
                "agent.read" => reply.error("conflict", "busy"),
                // Nobody answers.
                _ => drop(reply),
            }
        }

        fn attached(&self, link: &Pusher) {
            lock(&self.attached).push(link.clone());
        }
    }

    #[test]
    fn attaches_answers_calls_and_attaches_again_when_something_changed() {
        let host = Host::new();
        let echo = Arc::new(Echo::default());
        let (link, worker) = host.link(echo.clone(), true);
        let mut wire = host.accept();
        let first = wire.attach();
        assert_eq!(first["version"], SCHEMA_VERSION);
        assert_eq!(first["serves"], json!(["agent.prompt", "view.get"]));
        assert_eq!(first["boards"], json!(["brd_one"]));
        assert_eq!(first["focused"], "brd_one");
        assert!(Identity::valid(first["identity"].as_str().unwrap()));

        // The host knows a pushed event by the first bytes of its line.
        wire.write(&json!({"id": "easld-1", "method": "view.get", "params": {"board": "brd_one"}}));
        let mut event = String::new();
        wire.0.read_line(&mut event).unwrap();
        assert_eq!(event, "{\"event\":\"surface.frame\",\"board\":\"brd_one\",\"data\":{\"stream\":\"srf_1\"}}\n");
        let answer = json!({"board": "brd_one", "asked": {"board": "brd_one"}});
        assert_eq!(wire.read(), json!({"id": "easld-1", "ok": true, "result": answer}));
        let dropped = wire.call("easld-2", "agent.prompt", json!({}));
        assert_eq!((&dropped["id"], &dropped["error"]["code"]), (&json!("easld-2"), &json!("unavailable")));
        assert_eq!(wire.call("easld-3", "view.render", json!({}))["error"]["code"], "unsupported");

        echo.reads.store(true, Ordering::Relaxed);
        link.refresh();
        let again = wire.attach();
        assert_eq!(again["serves"], json!(["agent.prompt", "agent.read", "view.get"]));
        assert!(again.get("focused").is_none(), "an attach that is not the user's coming back keeps the host's order");
        link.set_focused(false);
        link.set_focused(true);
        assert_eq!(wire.attach()["focused"], "brd_one");
        // The host closed the board and opened it again: it no longer knows who showed it.
        link.reopened();
        wire.attach();

        drop(link);
        smol::block_on(worker);
        assert_eq!(wire.0.read(&mut [0]).unwrap(), 0, "dropping the link detaches");
    }

    #[test]
    fn the_host_hears_once_of_each_time_that_the_user_comes_back() {
        let host = Host::new();
        let echo = Arc::new(Echo::default());
        let (link, worker) = host.link(echo.clone(), true);
        let mut wire = host.accept();
        assert_eq!(wire.attach()["focused"], "brd_one");
        // Its answer shows that the attach has been heard.
        wire.call("easld-1", "agent.prompt", json!({}));

        // Keys and clicks one after the other are one coming.
        link.acted();
        assert_eq!(lock(&link.state).came, 1);
        // Back at a window that kept the focus all along.
        lock(&link.state).told = Instant::now().checked_sub(AGAIN);
        link.acted();
        assert_eq!(wire.read()["params"]["focused"], "brd_one");
        // The connection ends before the host has heard it, and the user goes elsewhere.
        link.set_focused(false);
        drop(wire);
        link.reopened();
        let mut wire = host.accept();
        let request = wire.read();
        assert_eq!(request["params"]["focused"], "brd_one");
        // They are back before the host has answered that.
        link.set_focused(true);
        wire.write(&json!({"id": request["id"], "ok": true, "result": {}}));
        assert_eq!(wire.attach()["focused"], "brd_one", "the later coming went with the answer to the earlier one");
        wire.call("easld-1", "agent.prompt", json!({}));

        // The next connection is not the user, who may be elsewhere by now.
        drop(wire);
        link.reopened();
        let mut wire = host.accept();
        assert!(wire.attach().get("focused").is_none(), "a window that nobody is at claimed the user");
        wire.call("easld-1", "agent.prompt", json!({}));
        // A host that started again has forgotten them, and hears of the first thing that they do.
        link.acted();
        assert_eq!(wire.attach()["focused"], "brd_one");
        wire.call("easld-1", "agent.prompt", json!({}));

        link.set_focused(false);
        lock(&link.state).told = None;
        link.acted();
        echo.reads.store(true, Ordering::Relaxed);
        link.refresh();
        assert!(wire.attach().get("focused").is_none(), "a window that the user is not in reported them");
        drop(link);
        smol::block_on(worker);
    }

    #[test]
    fn connects_again_as_the_same_app_and_fails_what_the_lost_connection_owed() {
        let host = Host::new();
        let echo = Arc::new(Echo::default());
        let (link, worker) = host.link(echo.clone(), false);
        let mut wire = host.accept();
        let first = wire.attach();
        // Its answer shows that the attach has been heard.
        wire.call("easld-1", "agent.prompt", json!({}));
        let lost = lock(&echo.attached)[0].clone();
        let asked = lost.request("agent.list", json!({}));
        assert_eq!(wire.read()["method"], "agent.list");
        drop(wire);
        assert!(matches!(smol::block_on(asked), Err(TransportError::Unconfirmed)));
        smol::block_on(lost.closed());
        assert!(!lost.event("surface.frame", "brd_one", json!({})));

        // It would try again by itself; the host's return does not wait for that.
        link.reopened();
        let mut wire = host.accept();
        assert_eq!(wire.attach()["identity"], first["identity"]);
        wire.call("easld-1", "agent.prompt", json!({}));
        let request = lock(&echo.attached)[1].request("agent.list", json!({}));
        let id = wire.read()["id"].clone();
        wire.write(&json!({"id": id, "ok": true, "result": {"agents": []}}));
        assert_eq!(smol::block_on(request).unwrap(), json!({"agents": []}));
        drop(link);
        smol::block_on(worker);
    }

    #[test]
    fn one_process_holds_the_lasting_identity() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("easl-desktop");
        let first = Identity::claim(Some(&config));
        assert!(first.lasting());
        let mode = fs::metadata(config.join(Identity::FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let second = Identity::claim(Some(&config));
        assert!(!second.lasting() && second.id() != first.id());
        let id = first.id().to_owned();
        drop((first, second));
        // A process that another test starts holds the lock too until it runs its program.
        let deadline = Instant::now() + Duration::from_secs(10);
        while Identity::claim(Some(&config)).id() != id {
            assert!(Instant::now() < deadline, "the lasting identity is lost");
            std::thread::sleep(Duration::from_millis(10));
        }

        // A file that someone else wrote is not theirs to lose, nor an id.
        fs::write(config.join(Identity::FILE), "not an id\n").unwrap();
        assert!(!Identity::claim(Some(&config)).lasting());
        assert_eq!(fs::read_to_string(config.join(Identity::FILE)).unwrap(), "not an id\n");
    }

    #[test]
    fn names_the_schema_it_was_written_against() {
        let schema = include_bytes!("../../../schema/easl-api.json");
        let version = serde_json::from_slice::<Value>(schema).unwrap()["version"].as_u64();
        assert_eq!(version, Some(SCHEMA_VERSION));
    }
}
