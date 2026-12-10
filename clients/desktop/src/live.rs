use super::{
    BoardUpdate, Link, READ_LIMIT, REQUEST_ID, Reply, TransportError, WireString, check_line,
    decode_snapshot, io_error,
};
use crate::model::{BoardSnapshot, Scene, parse_object};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::value::RawValue;
use smol::{
    Timer,
    channel::{Receiver, Sender},
    future,
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
};
use std::{
    future::Future,
    io,
    time::{Duration, Instant},
};

const SUBSCRIBE_ID: &str = "easl-viewer-events";
const RPC_TIMEOUT: Duration = Duration::from_secs(5);
// ssh gives up on an unreachable host after 10 s; the rest is for its login and the host's first
// reply.
const RELAY_SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(20);
const COALESCE: Duration = Duration::from_millis(40);
// easld answers every request under one lock, and a large board with arrows can take tens of
// milliseconds to read. Resting three times as long as the last read, up to a second, keeps the
// viewer to about a quarter of a busy host while edits stream in. A read short enough to rest
// within the coalescing window does not rest, so a fast board keeps its timing.
const REST_PER_READ: u32 = 3;
const MAX_REST: Duration = Duration::from_secs(1);
const CONFLICT_RECHECK: Duration = Duration::from_millis(200);
const EVENTS: &[&str] = &[
    "object.created",
    "object.updated",
    "object.deleted",
    "board.closed",
    "board.opened",
];

/// Follows `board` on the host `link` reaches, sending each change to `updates` until the link
/// fails or `updates` closes. A relay process lives only as long as this future: it is ended and
/// reaped before this returns, and killed if the future is dropped first.
pub async fn follow_board(
    link: &Link,
    board: &str,
    updates: Sender<BoardUpdate>,
) -> Result<(), TransportError> {
    if board.is_empty() {
        return Err(TransportError::InvalidBoard);
    }
    // Nobody is left to show the board, so there is nothing to connect for.
    if updates.is_closed() {
        return Ok(());
    }
    let cancel = async {
        updates.closed().await;
        Ok(())
    };
    match link {
        #[cfg(unix)]
        Link::Socket(socket) => {
            use smol::net::unix::UnixStream;
            use std::os::unix::fs::{FileTypeExt, PermissionsExt};

            if !socket.is_absolute() {
                return Err(TransportError::InvalidSocket);
            }
            future::or(cancel, async {
                let stream =
                    before_deadline(Instant::now() + RPC_TIMEOUT, "open board socket", async {
                        let metadata = smol::fs::symlink_metadata(socket)
                            .await
                            .map_err(io_error("inspect board socket"))?;
                        if !metadata.file_type().is_socket()
                            || metadata.permissions().mode() & 0o077 != 0
                        {
                            return Err(TransportError::InvalidSocket);
                        }
                        UnixStream::connect(socket)
                            .await
                            .map_err(io_error("connect to board socket"))
                    })
                    .await?;
                follow_stream(stream, board, &updates, RPC_TIMEOUT).await
            })
            .await
        }
        Link::Relay(relay) => {
            relay
                .run(|pipe| {
                    future::or(
                        cancel,
                        follow_stream(pipe, board, &updates, RELAY_SUBSCRIBE_TIMEOUT),
                    )
                })
                .await
        }
    }
}

/// Follows one board on one host, a link at a time: each link starts only once the last one's
/// worker has ended, after killing and reaping any relay process it ran.
pub struct Follower {
    link: Link,
    board: String,
    /// Closes when the last link's worker ends.
    last: Option<Receiver<()>>,
}

impl Follower {
    pub fn new(link: Link, board: String) -> Self {
        Self {
            link,
            board,
            last: None,
        }
    }

    /// A new link: its updates, which end with [`BoardUpdate::Ended`] if the link fails, and the
    /// worker that carries it. Run the worker to its end, since dropping it cannot wait for its
    /// relay to be reaped. Dropping the updates ends the worker. A link whose updates are dropped
    /// before the last link's worker ends never starts.
    pub fn connect(
        &mut self,
    ) -> (
        Receiver<BoardUpdate>,
        impl Future<Output = ()> + Send + use<>,
    ) {
        let (send, updates) = smol::channel::bounded(1);
        let (alive, ended) = smol::channel::bounded::<()>(1);
        let last = self.last.replace(ended);
        let (link, board) = (self.link.clone(), self.board.clone());
        let worker = async move {
            let _alive = alive;
            if let Some(last) = last {
                let _ = last.recv().await;
            }
            if let Err(error) = follow_board(&link, &board, send.clone()).await {
                let _ = send.send(BoardUpdate::Ended(error)).await;
            }
        };
        (updates, worker)
    }

    /// Resolves once the last link's worker has ended, after killing and reaping any relay it ran.
    /// Drop that link's updates first, or this waits for the link to fail.
    pub fn stopped(&self) -> impl Future<Output = ()> + Send + use<> {
        let last = self.last.clone();
        async move {
            if let Some(last) = last {
                let _ = last.recv().await;
            }
        }
    }
}

async fn follow_stream(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    board: &str,
    updates: &Sender<BoardUpdate>,
    subscribe_timeout: Duration,
) -> Result<(), TransportError> {
    let mut wire = Wire {
        stream: BufReader::new(stream),
        line: Vec::new(),
        batch: 0,
    };
    let mut follow = Follow {
        board,
        updates,
        status: Status::opened(),
    };
    let subscribe = request(SUBSCRIBE_ID, "events.subscribe", board, Some(EVENTS))?;
    follow
        .rpc(
            &mut wire,
            &subscribe,
            "events.subscribe",
            subscribe_timeout,
            |reply| {
                parse_object::<IgnoredAny>(reply.rpc_result(SUBSCRIBE_ID)?.get().as_bytes())
                    .map_err(TransportError::Json)
            },
        )
        .await?;

    let get = request(REQUEST_ID, "board.get", board, None)?;
    let mut next_read = Instant::now();
    loop {
        let due = match follow.status {
            Status::Tracking {
                refresh: Refresh::Needed(at),
                ..
            } => Some(at.max(next_read)),
            _ => None,
        };
        if let Status::Tracking { refresh, .. } = &mut follow.status
            && due.is_some_and(|at| at <= Instant::now())
        {
            *refresh = Refresh::InFlight;
            let started = Instant::now();
            let snapshot = follow
                .rpc(&mut wire, &get, "board.get", RPC_TIMEOUT, |reply| {
                    decode_snapshot(reply, board)
                })
                .await;
            let rest = started.elapsed() * REST_PER_READ;
            next_read = Instant::now()
                + if rest <= COALESCE {
                    Duration::ZERO
                } else {
                    rest.min(MAX_REST)
                };
            follow.complete(snapshot, started).await?;
            continue;
        }
        let message = match due {
            Some(at) => {
                future::or(async { wire.message(board).await.map(Some) }, async {
                    Timer::at(at).await;
                    Ok(None)
                })
                .await?
            }
            None => Some(wire.message(board).await?),
        };
        match message {
            Some(Message::Event(event)) => follow.event(event).await,
            Some(Message::Reply(_)) => {
                return Err(TransportError::InvalidReply("unsolicited reply"));
            }
            None => {}
        }
    }
}

fn request(
    id: &str,
    method: &str,
    board: &str,
    events: Option<&[&str]>,
) -> Result<Vec<u8>, TransportError> {
    #[derive(Serialize)]
    struct Request<'a> {
        id: &'a str,
        method: &'a str,
        params: Params<'a>,
    }

    #[derive(Serialize)]
    struct Params<'a> {
        board: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        events: Option<&'a [&'a str]>,
    }

    let mut line = serde_json::to_vec(&Request {
        id,
        method,
        params: Params { board, events },
    })
    .map_err(TransportError::Json)?;
    line.push(b'\n');
    Ok(line)
}

fn timed_out(action: &'static str) -> TransportError {
    io_error(action)(io::ErrorKind::TimedOut.into())
}

async fn before_deadline<T>(
    deadline: Instant,
    action: &'static str,
    work: impl Future<Output = Result<T, TransportError>>,
) -> Result<T, TransportError> {
    let timeout = async {
        Timer::at(deadline).await;
        Err(timed_out(action))
    };
    future::or(timeout, work).await
}

struct Wire<S> {
    stream: BufReader<S>,
    line: Vec<u8>,
    batch: u8,
}

impl<S: AsyncRead + Unpin> Wire<S> {
    async fn message(&mut self, board: &str) -> Result<Message<'_>, TransportError> {
        // A stream of ready reads must still give the deadline and cancellation a poll.
        if self.batch == 64 {
            self.batch = 0;
            future::yield_now().await;
        }
        self.batch += 1;
        // A coalescing deadline can interrupt a read between NDJSON fragments.
        if self.line.ends_with(b"\n") {
            self.line.clear();
        }
        let remaining = READ_LIMIT - self.line.len() as u64;
        (&mut self.stream)
            .take(remaining)
            .read_until(b'\n', &mut self.line)
            .await
            .map_err(io_error("read board stream"))?;
        if self.line.is_empty() {
            return Err(io_error("read board stream")(
                io::ErrorKind::UnexpectedEof.into(),
            ));
        }
        check_line(&self.line)?;
        let envelope: Envelope<'_> = parse_object(&self.line).map_err(TransportError::Json)?;
        let Some(event) = envelope.event else {
            return Ok(Message::Reply(Reply {
                id: envelope
                    .id
                    .ok_or(TransportError::InvalidReply("missing reply id"))?,
                ok: envelope
                    .ok
                    .ok_or(TransportError::InvalidReply("missing reply status"))?,
                result: envelope.result,
                error: envelope.error,
            }));
        };
        if envelope.id.is_some()
            || envelope.ok.is_some()
            || envelope.result.is_some()
            || envelope.error.is_some()
        {
            return Err(TransportError::InvalidReply("mixed event and reply"));
        }
        let event = match event.0.as_ref() {
            "object.created" | "object.updated" | "object.deleted" => Event::Changed,
            "board.closed" => Event::Closed,
            "board.opened" => Event::Opened,
            _ => return Ok(Message::Event(Event::Ignore)),
        };
        let event_board = envelope
            .board
            .ok_or(TransportError::InvalidReply("missing event board"))?;
        Ok(Message::Event(if event_board.0 == board {
            event
        } else {
            Event::Ignore
        }))
    }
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
}

enum Message<'a> {
    Reply(Reply<'a>),
    Event(Event),
}

enum Event {
    Changed,
    Closed,
    Opened,
    Ignore,
}

struct Follow<'a> {
    board: &'a str,
    updates: &'a Sender<BoardUpdate>,
    status: Status,
}

enum Status {
    WaitingForOpen,
    Tracking {
        revision: Option<u64>,
        refresh: Refresh,
        conflicted: bool,
    },
}

impl Status {
    fn opened() -> Self {
        Self::Tracking {
            revision: None,
            refresh: Refresh::Needed(Instant::now()),
            conflicted: false,
        }
    }
}

enum Refresh {
    Clean,
    Needed(Instant),
    InFlight,
    Trailing(Instant),
}

impl Follow<'_> {
    async fn rpc<T>(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        request: &[u8],
        action: &'static str,
        timeout: Duration,
        decode: impl FnOnce(Reply<'_>) -> Result<T, TransportError>,
    ) -> Result<T, TransportError> {
        let deadline = Instant::now() + timeout;
        before_deadline(deadline, action, async {
            wire.stream
                .get_mut()
                .write_all(request)
                .await
                .map_err(io_error(action))?;
            loop {
                if Instant::now() >= deadline {
                    return Err(timed_out(action));
                }
                match wire.message(self.board).await? {
                    Message::Reply(reply) => return decode(reply),
                    Message::Event(event) => self.event(event).await,
                }
            }
        })
        .await
    }

    async fn event(&mut self, event: Event) {
        match event {
            Event::Changed => {
                if let Status::Tracking { refresh, .. } = &mut self.status {
                    // An event can precede the reply even if it postdates the snapshot.
                    *refresh = match *refresh {
                        Refresh::Clean => Refresh::Needed(Instant::now() + COALESCE),
                        Refresh::InFlight => Refresh::Trailing(Instant::now() + COALESCE),
                        Refresh::Needed(_) | Refresh::Trailing(_) => return,
                    };
                }
            }
            Event::Closed => {
                self.status = Status::WaitingForOpen;
                let _ = self.updates.send(BoardUpdate::Closed).await;
            }
            Event::Opened => self.status = Status::opened(),
            Event::Ignore => {}
        }
    }

    async fn complete(
        &mut self,
        result: Result<BoardSnapshot, TransportError>,
        started: Instant,
    ) -> Result<(), TransportError> {
        let result = match result {
            Ok(snapshot) => Ok(snapshot),
            Err(TransportError::Server { code, message })
                if matches!(code.as_str(), "not_found" | "conflict") =>
            {
                Err((code, message))
            }
            Err(error) => return Err(error),
        };
        let Status::Tracking {
            revision,
            refresh,
            conflicted,
        } = &mut self.status
        else {
            return Ok(());
        };
        *refresh = match *refresh {
            Refresh::InFlight => Refresh::Clean,
            Refresh::Trailing(at) => Refresh::Needed(at),
            Refresh::Needed(_) | Refresh::Clean => return Ok(()),
        };
        let update = match result {
            Ok(snapshot) if revision.is_some_and(|last| snapshot.revision < last) => return Ok(()),
            Ok(snapshot) if !snapshot.closed && *revision == Some(snapshot.revision) => {
                if !std::mem::take(conflicted) {
                    return Ok(());
                }
                BoardUpdate::Revalidated
            }
            Ok(snapshot) => {
                if snapshot.closed {
                    self.status = Status::WaitingForOpen;
                } else {
                    *conflicted = false;
                    *revision = Some(snapshot.revision);
                }
                eprintln!(
                    "board.get loaded board={} revision={} objects={} elapsed_ms={:.3}",
                    snapshot.board,
                    snapshot.revision,
                    snapshot.objects.len(),
                    started.elapsed().as_secs_f64() * 1000.,
                );
                BoardUpdate::Sample(Scene::from_snapshot(snapshot))
            }
            Err((code, message)) => {
                if code == "not_found" {
                    self.status = Status::WaitingForOpen;
                } else {
                    if std::mem::replace(conflicted, true) {
                        return Ok(());
                    }
                    // A failed close emits no lifecycle event. Recheck once, then wait for an edit.
                    if matches!(*refresh, Refresh::Clean) {
                        *refresh = Refresh::Needed(Instant::now() + CONFLICT_RECHECK);
                    }
                }
                eprintln!("board.get failed: board unavailable ({code})");
                BoardUpdate::Unavailable(TransportError::Server { code, message })
            }
        };
        let _ = self.updates.send(update).await;
        Ok(())
    }
}
