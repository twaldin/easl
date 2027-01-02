use super::{
    AnswerRequests, Answers, BoardTarget, BoardUpdate, ClipboardObject, Edit, EditAction, EditOutcome, Link, Listing,
    NOTE_ID, NoteText, ClosedBoard, HostBoards, OpenBoard, Opened, READ_LIMIT, REQUEST_ID, Reply, SEEN_ID, Seen, Submission, TransportError, WireString,
    Worktree, WriteReply, answer_channel, answer_request, check_line, decode_answered, decode_changes, decode_edit,
    decode_clipboard_object, decode_note, decode_stack, edit_request, io_error,
    note_request, seen_request, stack_request,
};
use crate::model::{BoardSnapshot, Scene, parse_object};
#[cfg(feature = "viewer")]
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use smol::{
    Timer,
    channel::{Receiver, Sender},
    future,
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    io,
    ops::RangeInclusive,
    pin::pin,
    time::{Duration, Instant},
};

const SUBSCRIBE_ID: &str = "easl-viewer-events";
const LIST_ID: &str = "easl-viewer-boards";
const OPEN_ID: &str = "easl-viewer-open-board";
const CLOSE_ID: &str = "easl-viewer-close-board";
const CODE_LOCATION_ID: &str = "easl-viewer-code-location";
const MENTIONS_ID: &str = "easl-viewer-mentions";
pub(super) const RPC_TIMEOUT: Duration = Duration::from_secs(5);
// ssh gives up on an unreachable host after 10 s; the rest is for its login and the host's first
// reply.
pub(super) const RELAY_SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(20);
// How long a link that stands waits for an answer. A host with too much to do can stand still for
// seconds, and a new link would only stand in the same line, and start every terminal again. A host
// that is gone ends its link itself: the socket closes, or ssh gives up after 30 s.
pub(super) const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
/// How long an answer can take before the viewer says that it waits for one.
const LATE: Duration = Duration::from_secs(3);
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
    "attention.changed",
    "board.closed",
    "board.opened",
    #[cfg(feature = "viewer")]
    "client.changed",
    "composer.returned",
    "composer.submitted",
];

/// Follows `board` on the host `link` reaches, sending each change to `updates` until the link
/// fails or `updates` closes. The link subscribes to `board`'s events alone, and writes nothing
/// but `events.subscribe` and `board.get`, and the answers that come in on `requests`, each an
/// `object.update`. A relay process lives only as long as this future: it is ended and reaped
/// before this returns, and killed if the future is dropped first.
pub async fn follow_board(
    link: &Link,
    board: &str,
    updates: Sender<BoardUpdate>,
    requests: AnswerRequests,
) -> Result<(), TransportError> {
    let follows = Follows::Board {
        board,
        #[cfg(feature = "viewer")]
        observe_opening: None,
    };
    follow_link(link, follows, updates, requests, "").await
}

/// Lifecycle facts observed by an attention follower, before it queues any resulting update.
#[cfg(feature = "viewer")]
pub enum AttentionLifecycle<'a> {
    Closed,
    /// A `board.opened` event does not carry an opening token.
    Opened,
    SnapshotOpening(Option<&'a str>),
}

#[cfg(feature = "viewer")]
type AttentionObserver<'a> = &'a (dyn Fn(AttentionLifecycle<'_>) + Sync);

#[cfg(feature = "viewer")]
pub async fn follow_board_attention(
    link: &Link,
    board: &str,
    updates: Sender<BoardUpdate>,
    observe_opening: &(dyn Fn(AttentionLifecycle<'_>) + Sync),
) -> Result<(), TransportError> {
    let (_answers, requests) = answer_channel();
    let follows = Follows::Board { board, observe_opening: Some(observe_opening) };
    follow_link(link, follows, updates, requests, "").await
}

/// What a link follows.
enum Follows<'a> {
    /// One board, whose events alone it subscribes to.
    Board {
        board: &'a str,
        #[cfg(feature = "viewer")]
        observe_opening: Option<AttentionObserver<'a>>,
    },
    /// The boards a [`Host`] picks, from `target` on, subscribing to every board's events once.
    Host(BoardTarget, Commands, &'a Receiver<Edit>),
}

/// Connects to a private socket whose other end is this user's, within `timeout`.
#[cfg(unix)]
pub async fn open_socket(
    socket: &std::path::Path,
    timeout: Duration,
) -> Result<smol::net::unix::UnixStream, TransportError> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    // SAFETY: geteuid has no memory preconditions.
    let uid = unsafe { libc::geteuid() };
    if !socket.is_absolute() {
        return Err(TransportError::InvalidSocket);
    }
    before_deadline(Instant::now() + timeout, "open board socket", async {
        let metadata = smol::fs::symlink_metadata(socket)
            .await
            .map_err(io_error("inspect board socket"))?;
        if !metadata.file_type().is_socket()
            || metadata.uid() != uid
            || metadata.mode() & 0o077 != 0
        {
            return Err(TransportError::InvalidSocket);
        }
        let stream = smol::net::unix::UnixStream::connect(socket)
            .await
            .map_err(io_error("connect to board socket"))?;
        authenticate_peer(&stream, uid)?;
        Ok(stream)
    })
    .await
}

/// Refuses a socket whose other end is not `uid`'s.
#[cfg(unix)]
pub fn authenticate_peer(socket: &impl std::os::fd::AsRawFd, uid: u32) -> Result<(), TransportError> {
    let fd = socket.as_raw_fd();
    #[cfg(target_os = "linux")]
    let (status, peer_uid) = {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
        // SAFETY: cred and len are writable storage of the sizes SO_PEERCRED needs.
        let status = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        (status, cred.uid)
    };
    #[cfg(not(target_os = "linux"))]
    let (status, peer_uid) = {
        let (mut peer_uid, mut gid) = (0, 0);
        // SAFETY: both outputs point to writable IDs and fd is borrowed from the socket.
        let status = unsafe { libc::getpeereid(fd, &mut peer_uid, &mut gid) };
        (status, peer_uid)
    };
    if status != 0 {
        return Err(io_error("authenticate board socket peer")(
            io::Error::last_os_error(),
        ));
    }
    if peer_uid != uid {
        return Err(TransportError::InvalidSocket);
    }
    Ok(())
}

#[cfg(all(unix, test))]
mod socket_tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn authenticates_the_connected_unix_socket_peer() {
        let (client, _server) = UnixStream::pair().unwrap();
        // SAFETY: geteuid has no memory preconditions.
        let uid = unsafe { libc::geteuid() };
        assert!(authenticate_peer(&client, uid).is_ok());
        assert!(matches!(
            authenticate_peer(&client, uid ^ 1),
            Err(TransportError::InvalidSocket)
        ));
    }
}

/// Checks and briefly connects to a private socket, without sending any API requests.
#[cfg(unix)]
pub async fn probe_local_socket(socket: &std::path::Path, timeout: Duration) -> bool {
    open_socket(socket, timeout).await.is_ok()
}

async fn follow_link(
    link: &Link,
    follows: Follows<'_>,
    updates: Sender<BoardUpdate>,
    requests: AnswerRequests,
    viewer: &str,
) -> Result<(), TransportError> {
    let known = match &follows {
        Follows::Board { board, .. } => Some(*board),
        Follows::Host(BoardTarget::Explicit(board), ..) => Some(board.as_str()),
        Follows::Host(BoardTarget::Listed(board), ..) => Some(board.id.as_str()),
        Follows::Host(BoardTarget::Discover | BoardTarget::HostOnly, ..) => None,
    };
    if known == Some("") {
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
            future::or(cancel, async {
                let stream = open_socket(socket, RPC_TIMEOUT).await?;
                follow_stream(stream, follows, &updates, requests, RPC_TIMEOUT, viewer).await
            })
            .await
        }
        Link::Relay(relay) => {
            relay
                .run(|pipe| {
                    future::or(
                        cancel,
                        follow_stream(
                            pipe,
                            follows,
                            &updates,
                            requests,
                            RELAY_SUBSCRIBE_TIMEOUT,
                            viewer,
                        ),
                    )
                })
                .await
        }
    }
}

/// Follows a host's boards, a link at a time: each link starts only once the last one's worker
/// has ended, after killing and reaping any relay process it ran.
pub struct Follower {
    link: Link,
    /// Closes when the last link's worker ends.
    last: Option<Receiver<()>>,
    /// Window identity for `board.get {viewer}`. Empty omits the field.
    viewer: String,
}

impl Follower {
    pub fn new(link: Link) -> Self {
        Self {
            link,
            last: None,
            viewer: String::new(),
        }
    }

    pub fn link(&self) -> &Link {
        &self.link
    }

    /// `board.get` for later connections includes `viewer`, so the host returns this window's
    /// composer receipts. An empty id leaves the request unchanged.
    pub fn set_viewer(&mut self, viewer: &str) {
        self.viewer = viewer.to_owned();
    }

    /// The next connection uses this host, but still waits for the old worker to be reaped.
    pub fn set_link(&mut self, link: Link) {
        self.link = link;
    }

    /// A new link, which follows `target` first: its updates, which end with
    /// [`BoardUpdate::Ended`] if the link fails, the [`Host`] that lists the host's boards and
    /// switches the link between them, the answers that go over it to the board it follows first,
    /// and the worker that carries it. The link subscribes once to every board's events, and
    /// passes on only those of the board it follows. Run the worker to its end, since dropping it
    /// cannot wait for its relay to be reaped. Dropping the updates ends the worker. A link whose
    /// updates are dropped before the last link's worker ends never starts, and an answer
    /// submitted to it is never sent.
    pub fn connect(
        &mut self,
        target: BoardTarget,
    ) -> (
        Receiver<BoardUpdate>,
        Host,
        Answers,
        impl Future<Output = ()> + Send + use<>,
    ) {
        let (send, updates) = smol::channel::bounded(1);
        let (answers, requests) = answer_channel();
        let (host, commands) = smol::channel::unbounded();
        let commands = Commands(commands);
        let (send_edits, edits) = smol::channel::unbounded();
        let (alive, ended) = smol::channel::bounded::<()>(1);
        let last = self.last.replace(ended);
        let link = self.link.clone();
        let viewer = self.viewer.clone();
        let worker = async move {
            let _alive = alive;
            if let Some(last) = last {
                let _ = last.recv().await;
            }
            let follows = Follows::Host(target, commands, &edits);
            let result = follow_link(&link, follows, send.clone(), requests, &viewer).await;
            edits.close();
            reject_edits(&send, &edits).await;
            if let Err(error) = result {
                let _ = send.send(BoardUpdate::Ended(error)).await;
            }
        };
        (
            updates,
            Host {
                commands: host,
                edits: send_edits,
            },
            answers,
            worker,
        )
    }

    /// Reap the outgoing connection too, when a prepared connection takes over from it.
    #[cfg(feature = "viewer")]
    pub fn retire(&mut self, old: &Self) {
        let finished = self.stopped();
        let retired = old.stopped();
        let (alive, ended) = smol::channel::bounded::<()>(1);
        self.last = Some(ended);
        smol::spawn(async move {
            let _alive = alive;
            future::zip(finished, retired).await;
        }).detach();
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

/// The host a [`Follower`] link reaches. Board lifecycle requests and switches take turns with
/// the other requests on its one connection.
#[derive(Clone, Debug)]
pub struct Host {
    commands: Sender<Command>,
    edits: Sender<Edit>,
}

#[derive(Debug)]
pub struct CodeLocation {
    pub path: String,
    /// `None` means the host validated the path but cannot authorize tile reuse.
    pub matches: Option<HashMap<String, u64>>,
}

struct Commands(Receiver<Command>);

impl Drop for Commands {
    fn drop(&mut self) {
        self.0.close();
        while self.0.try_recv().is_ok() {}
    }
}

#[derive(Default)]
pub struct SeenReport {
    pub refused: Vec<Seen>,
    pub unsupported: bool,
}

enum SeenReply {
    Confirmed,
    Refused,
    Unsupported,
}

enum Command {
    List(Sender<Result<HostBoards, TransportError>>),
    Open(String, WriteReply<Opened>),
    Close(u64, String, WriteReply<()>),
    Switch(OpenBoard, AnswerRequests),
    Note(u64, String, Sender<Result<NoteText, TransportError>>),
    Mentions { epoch: u64, staged: serde_json::Value, caller: String, reply: Sender<Result<String, TransportError>> },
    ClipboardObject(u64, String, u64, Sender<Result<ClipboardObject, TransportError>>),
    CodeLocation { epoch: u64, request: u64, path: String, range: Option<RangeInclusive<usize>>, refresh: bool },
    Seen(u64, Seen, WriteReply<SeenReply>),
    TerminalSignals(u64, serde_json::Value, Sender<bool>),
}

impl Host {
    /// Reports attention on this connection. `false` means that the link has ended or is too old.
    pub async fn terminal_signals(&self, epoch: u64, params: serde_json::Value) -> bool {
        let (reply, received) = smol::channel::bounded(1);
        self.commands.try_send(Command::TerminalSignals(epoch, params, reply)).is_ok()
            && received.recv().await.unwrap_or(false)
    }

    /// The boards open on the host, in its order. A refusal is a [`TransportError::Server`], and
    /// leaves the link as it was.
    pub async fn list(&self) -> Result<Vec<OpenBoard>, TransportError> {
        self.boards().await.map(|boards| boards.open)
    }

    /// The host's boards, open and closed. It fails as [`Self::list`] does.
    pub async fn boards(&self) -> Result<HostBoards, TransportError> {
        let (reply, listed) = smol::channel::bounded(1);
        let _ = self.commands.send(Command::List(reply)).await;
        listed
            .recv()
            .await
            .unwrap_or_else(|_| Err(not_connected("list boards")))
    }

    /// Opens a board at `root` on the host, creating one there if none is saved. The link's
    /// selection is unchanged. A host refusal, including recovery information, is returned as is.
    pub async fn open_board(&self, root: String) -> Result<Opened, TransportError> {
        let (reply, opened) = WriteReply::channel();
        let _ = self.commands.send(Command::Open(root, reply)).await;
        opened.recv().await.unwrap_or(Err(TransportError::Unsent))
    }

    /// Closes the followed board without ending its terminal sessions or selecting another
    /// board. If `epoch` and `board` no longer describe the followed opening, nothing is sent.
    pub async fn close_board(&self, epoch: u64, board: String) -> Result<(), TransportError> {
        let (reply, closed) = WriteReply::channel();
        let _ = self.commands.send(Command::Close(epoch, board, reply)).await;
        closed.recv().await.unwrap_or(Err(TransportError::Unsent))
    }

    /// Reports the original entries whose requested guards were not all confirmed in `epoch`.
    /// This includes partial acknowledgments and entries not sent. Only snapshots change the scene.
    pub async fn seen(&self, epoch: u64, entries: Vec<Seen>) -> SeenReport {
        let mut report = SeenReport::default();
        let mut entries = entries
            .into_iter()
            .filter(|entry| entry.rev.is_some() || entry.marker.is_some());
        for entry in entries.by_ref() {
            let (reply, seen) = WriteReply::channel();
            let _ = self
                .commands
                .send(Command::Seen(epoch, entry.clone(), reply))
                .await;
            match seen.recv().await {
                Ok(Ok(SeenReply::Confirmed)) => {}
                Ok(Ok(SeenReply::Refused) | Err(TransportError::Server { .. })) => report.refused.push(entry),
                result => {
                    report.unsupported = matches!(result, Ok(Ok(SeenReply::Unsupported)));
                    report.refused.push(entry);
                    break;
                }
            }
        }
        report.refused.extend(entries);
        report
    }

    /// Note `id` whole, as `object.get` reads it from the board the link follows, in the opening
    /// `epoch` counts ([`Scene::epoch`]), in its turn between the link's other requests:
    /// `board.get` lists only the start of a long note. A read for another opening than the link
    /// follows, or one that ends before the host replies, is [`TransportError::Unsent`]. A host that
    /// takes no board with `object.get` is asked by ID alone only while it lists that board as the
    /// one open, before and after the read, and hears of no other opening meanwhile: else
    /// [`TransportError::AmbiguousNote`]. A refusal is a [`TransportError::Server`], and, like an
    /// object that is not that note, leaves the link as it was.
    pub async fn note(&self, epoch: u64, id: String) -> Result<NoteText, TransportError> {
        let (reply, read) = smol::channel::bounded(1);
        let _ = self.commands.send(Command::Note(epoch, id, reply)).await;
        read.recv()
            .await
            .unwrap_or_else(|_| Err(not_connected("read note")))
    }

    /// What the agent in terminal `caller` reads of the mentions `staged`, a list of them as
    /// `agent.prompt` takes it, in the opening `epoch`. A request that nobody waits for any more
    /// when its turn comes is not sent.
    pub async fn mentions(&self, epoch: u64, staged: serde_json::Value, caller: String) -> Result<String, TransportError> {
        let (reply, read) = smol::channel::bounded(1);
        let _ = self.commands.send(Command::Mentions { epoch, staged, caller, reply }).await;
        read.recv().await.unwrap_or(Err(TransportError::Unsent))
    }

    pub async fn clipboard_object(&self, epoch: u64, id: String, rev: u64) -> Result<ClipboardObject, TransportError> {
        let (reply, read) = smol::channel::bounded(1);
        let _ = self.commands.send(Command::ClipboardObject(epoch, id, rev, reply)).await;
        read.recv().await.unwrap_or(Err(TransportError::Unsent))
    }

    /// Queues validation of a whole file or inclusive line range in this opening.
    /// A retry refreshes the scene first; the verdict follows that sample.
    pub fn validate_code_location(
        &self,
        epoch: u64,
        request: u64,
        path: String,
        range: Option<RangeInclusive<usize>>,
        refresh: bool,
    ) -> Result<(), TransportError> {
        self.commands
            .try_send(Command::CodeLocation { epoch, request, path, range, refresh })
            .map_err(|_| TransportError::Unsent)
    }

    /// Has the link follow `board` from its next turn, which [`BoardUpdate::Selected`] announces,
    /// and returns the answers that go to it. Those of the board followed so far that have yet to
    /// go never do, and resolve as unsent; one already on the wire still goes to that board.
    pub fn switch(&self, board: OpenBoard) -> Result<Answers, TransportError> {
        if board.id.is_empty() {
            return Err(TransportError::InvalidBoard);
        }
        let (answers, requests) = answer_channel();
        self.commands
            .try_send(Command::Switch(board, requests))
            .map_err(|_| not_connected("switch board"))?;
        Ok(answers)
    }

    /// Queues `edit` without waiting or doing I/O. The link reports its verdict on the
    /// [`BoardUpdate::Edited`] stream; a closed queue returns [`TransportError::Unsent`].
    pub fn edit(&self, edit: Edit) -> Result<(), TransportError> {
        self.edits
            .try_send(edit)
            .map_err(|_| TransportError::Unsent)
    }
}

/// A connection used only for prompt RPCs. It is not the board worker, so a slow
/// `agent.prompt` cannot hold ask answers, board switches, or snapshot reads.
pub struct PromptLink {
    commands: Sender<PromptCommand>,
}

struct PromptCommand {
    id: String,
    method: String,
    params: serde_json::Value,
    timeout: Duration,
    reply: Sender<Result<serde_json::Value, TransportError>>,
}

impl PromptLink {
    pub async fn call(
        &self,
        id: String,
        method: String,
        params: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, TransportError> {
        let (reply, outcome) = smol::channel::bounded(1);
        if self
            .commands
            .send(PromptCommand {
                id,
                method,
                params,
                timeout,
                reply,
            })
            .await
            .is_err()
        {
            return Err(TransportError::Unsent);
        }
        outcome.recv().await.unwrap_or(Err(TransportError::Unsent))
    }
}

/// Opens `link` when the first call arrives and keeps that stream for later calls on this
/// handle. The future ends when the stream dies or the handle is dropped. It does not retry.
pub fn spawn_prompt(link: Link) -> (PromptLink, impl Future<Output = ()> + Send) {
    let (send, commands) = smol::channel::unbounded();
    let worker = async move {
        let _ = prompt_session(&link, commands).await;
    };
    (PromptLink { commands: send }, worker)
}

/// Writes `edits` to `board` on a link of their own, for a window that is gone, one after another.
pub async fn write_edits(link: Link, board: String, opening: String, edits: Vec<Edit>) {
    let (prompt, worker) = spawn_prompt(link);
    let writes = async {
        for edit in edits {
            let Ok((method, line)) = super::edit_request(&edit, &board, &opening) else { continue };
            if let Ok(mut request) = serde_json::from_slice::<serde_json::Value>(&line) {
                let params = request["params"].take();
                let _ = prompt.call("last-edit".into(), method.into(), params, Duration::from_secs(3)).await;
            }
        }
    };
    smol::future::or(writes, worker).await;
}

async fn prompt_session(
    link: &Link,
    commands: Receiver<PromptCommand>,
) -> Result<(), TransportError> {
    match link {
        #[cfg(unix)]
        Link::Socket(socket) => prompt_socket(socket, &commands).await,
        Link::Relay(relay) => relay.run(|pipe| prompt_loop_from(pipe, &commands)).await,
    }
}

#[cfg(unix)]
async fn prompt_socket(
    socket: &std::path::Path,
    commands: &Receiver<PromptCommand>,
) -> Result<(), TransportError> {
    let Some(first) = commands.recv().await.ok() else {
        return Ok(());
    };
    let stream = match open_socket(socket, RPC_TIMEOUT).await {
        Ok(stream) => stream,
        Err(error) => {
            let _ = first.reply.send(Err(TransportError::Unsent)).await;
            fail_pending(commands).await;
            return Err(error);
        }
    };
    prompt_loop(stream, Some(first), commands).await
}

async fn prompt_loop_from(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    commands: &Receiver<PromptCommand>,
) -> Result<(), TransportError> {
    let Some(first) = commands.recv().await.ok() else {
        return Ok(());
    };
    prompt_loop(stream, Some(first), commands).await
}

async fn fail_pending(commands: &Receiver<PromptCommand>) {
    while let Ok(command) = commands.try_recv() {
        let _ = command.reply.send(Err(TransportError::Unsent)).await;
    }
}

async fn prompt_loop<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    first: Option<PromptCommand>,
    commands: &Receiver<PromptCommand>,
) -> Result<(), TransportError> {
    let mut wire = Wire {
        stream: BufReader::new(stream),
        line: Vec::new(),
        batch: 0,
    };
    let mut queued = first;
    loop {
        let command = match queued.take() {
            Some(command) => command,
            None => match commands.recv().await {
                Ok(command) => command,
                Err(_) => return Ok(()),
            },
        };
        match prompt_once(&mut wire, &command).await {
            Ok(result) => {
                let _ = command.reply.send(result).await;
            }
            Err((written, error)) => {
                let fault = if written {
                    TransportError::Unconfirmed
                } else {
                    TransportError::Unsent
                };
                let _ = command.reply.send(Err(fault)).await;
                fail_pending(commands).await;
                return Err(error);
            }
        }
    }
}

/// `Ok` keeps the stream. `Err((written, error))` ends it: `written` is whether any byte of this
/// call reached the host.
async fn prompt_once<S: AsyncRead + AsyncWrite + Unpin>(
    wire: &mut Wire<S>,
    command: &PromptCommand,
) -> Result<Result<serde_json::Value, TransportError>, (bool, TransportError)> {
    let request = match super::encode_rpc(&command.id, &command.method, &command.params) {
        Ok(request) => request,
        Err(error) => return Ok(Err(error)),
    };
    let mut wrote = false;
    let action = "agent.prompt";
    let deadline = Instant::now() + command.timeout;
    let id = command.id.as_str();
    let outcome = before_deadline(deadline, action, async {
        let mut rest = request.as_slice();
        while !rest.is_empty() {
            let sent = wire
                .stream
                .get_mut()
                .write(rest)
                .await
                .map_err(io_error(action))?;
            if sent == 0 {
                return Err(io_error(action)(io::ErrorKind::WriteZero.into()));
            }
            wrote = true;
            rest = &rest[sent..];
        }
        loop {
            if Instant::now() >= deadline {
                return Err(timed_out(action));
            }
            match wire.message(None).await? {
                Message::Reply(reply) => {
                    let raw = reply.rpc_result(id)?;
                    return serde_json::from_str(raw.get()).map_err(TransportError::Json);
                }
                Message::Event(_) => {}
            }
        }
    })
    .await;
    match outcome {
        Ok(value) => Ok(Ok(value)),
        Err(error @ TransportError::Server { .. }) => Ok(Err(error)),
        Err(error) => Err((wrote, error)),
    }
}

fn not_connected(action: &'static str) -> TransportError {
    io_error(action)(io::ErrorKind::NotConnected.into())
}

async fn report_edit(
    updates: &Sender<BoardUpdate>,
    epoch: u64,
    result: Result<EditOutcome, TransportError>,
) {
    let _ = updates.send(BoardUpdate::Edited { epoch, result }).await;
}

async fn reject_edits(updates: &Sender<BoardUpdate>, edits: &Receiver<Edit>) {
    while let Ok(edit) = edits.try_recv() {
        report_edit(updates, edit.epoch, Err(TransportError::Unsent)).await;
    }
}

async fn follow_stream(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    follows: Follows<'_>,
    updates: &Sender<BoardUpdate>,
    requests: AnswerRequests,
    subscribe_timeout: Duration,
    viewer: &str,
) -> Result<(), TransportError> {
    let mut wire = Wire {
        stream: BufReader::new(stream),
        line: Vec::new(),
        batch: 0,
    };
    #[cfg(feature = "viewer")]
    let observe_opening = match &follows {
        Follows::Board { observe_opening, .. } => *observe_opening,
        Follows::Host(..) => None,
    };
    let (scope, target, commands, edits) = match follows {
        Follows::Board { board, .. } => (
            Some(board),
            BoardTarget::Explicit(board.to_owned()),
            None,
            None,
        ),
        Follows::Host(target, commands, edits) => (None, target, Some(commands), Some(edits)),
    };
    let mut follow = Follow {
        board: None,
        named: false,
        cursors: false,
        routes: false,
        shared_undo: false,
        listing: None,
        updates,
        requests,
        edits,
        kept: VecDeque::new(),
        status: Status::WaitingForOpen,
        epoch: 0,
        attention_dirty: false,
        scoped_seen_unsupported: false,
        #[cfg(feature = "viewer")]
        observe_opening,
        opening: None,
        others_opened: 0,
        viewer: viewer.to_owned(),
    };
    // A board known from the start hears of its events from the first.
    let host_only = matches!(target, BoardTarget::HostOnly);
    let discover = match target {
        BoardTarget::Discover => true,
        BoardTarget::HostOnly => false,
        BoardTarget::Explicit(board) => {
            follow.named = true;
            follow.select(board);
            false
        }
        BoardTarget::Listed(board) => {
            follow.select(board.id);
            false
        }
    };
    let subscribe = request(SUBSCRIBE_ID, "events.subscribe", scope, Some(EVENTS))?;
    let subscribed = follow
        .rpc(
            &mut wire,
            &subscribe,
            "events.subscribe",
            subscribe_timeout,
            |reply, _| {
                parse_object::<Subscribed>(reply.rpc_result(SUBSCRIBE_ID)?.get().as_bytes())
                    .map_err(TransportError::Json)
            },
        )
        .await?;
    (follow.cursors, follow.routes, follow.shared_undo) =
        (subscribed.board_cursor, subscribed.board_routes, subscribed.board_undo);
    // Subscribed first, so that no event of the board it picks goes unheard.
    if discover {
        follow.discover(&mut wire).await?;
    } else if host_only {
        let _ = updates.send(BoardUpdate::Selected(None)).await;
    }

    let mut next_read = Instant::now();
    loop {
        let due = match follow.status {
            Status::Tracking {
                refresh: Refresh::Needed(at),
                ..
            } => Some(at.max(next_read)),
            // The user waits on this read: it does not rest.
            Status::Tracking {
                refresh: Refresh::Now,
                ..
            } => Some(Instant::now()),
            _ => None,
        };
        if due.is_some_and(|at| at <= Instant::now()) {
            follow.read(&mut wire, &mut next_read).await?;
            continue;
        }
        // A cooperative yield in message() must not give edits priority over buffered events.
        if wire.batch == 64 {
            wire.batch = 0;
            future::yield_now().await;
        }
        // Switches precede edits even if queued later; readable lifecycle events and EOF
        // precede writes. Keep the list and answer ordering otherwise unchanged.
        let board = follow.board.as_deref();
        let kept = &mut follow.kept;
        let requests = &follow.requests.0;
        let next = future::or(
            async { Next::Message(wire.message(board).await) },
            future::or(
                async {
                    let Some(commands) = &commands else {
                        return future::pending().await;
                    };
                    match commands.0.recv().await {
                        Ok(command) => Next::Command(command),
                        // Nobody can send more host commands; the board is still followed.
                        Err(_) => future::pending().await,
                    }
                },
                future::or(
                    async {
                        match due {
                            Some(at) => drop(Timer::at(at).await),
                            None => future::pending().await,
                        }
                        Next::Due
                    },
                    future::or(
                        async {
                            // Kept answers were queued before anything still queued.
                            if let Some(submission) = kept.pop_front() {
                                return Next::Answer(submission);
                            }
                            match requests.recv().await {
                                Ok(submission) => Next::Answer(submission),
                                // Nobody can answer any more; the board is still followed.
                                Err(_) => future::pending().await,
                            }
                        },
                        async {
                            if let Some(edits) = edits
                                && let Ok(edit) = edits.recv().await
                            {
                                return Next::Edit(edit);
                            }
                            future::pending().await
                        },
                    ),
                ),
            ),
        )
        .await;
        match next {
            Next::Message(Ok(Message::Event(event))) => follow.event(event).await,
            Next::Message(Ok(Message::Reply(_))) => {
                return Err(TransportError::InvalidReply("unsolicited reply"));
            }
            Next::Message(Err(error)) => return Err(error),
            Next::Due => {}
            Next::Answer(submission) => follow.answer(&mut wire, submission).await?,
            Next::Edit(edit) => follow.edit(&mut wire, edit, &mut next_read).await?,
            Next::Command(Command::List(reply)) => match follow.list(&mut wire, false).await {
                // A refusal goes to whoever asked, and the link goes on.
                Ok(listing) => {
                    let _ = reply.try_send(Ok(listing.boards));
                }
                Err(refused @ TransportError::Server { .. }) => {
                    let _ = reply.try_send(Err(refused));
                }
                Err(error) => return Err(error),
            },
            Next::Command(Command::Open(root, reply)) => {
                #[derive(Serialize)]
                struct Params<'a> {
                    root: &'a str,
                }
                let request = rpc_request(OPEN_ID, "board.open", Params { root: &root })?;
                follow
                    .board_write(&mut wire, &request, "board.open", reply, decode_opened)
                    .await?;
            }
            Next::Command(Command::Close(epoch, board, reply)) => {
                if epoch != follow.epoch
                    || follow.board.as_deref() != Some(board.as_str())
                    || !matches!(follow.status, Status::Tracking { .. })
                {
                    continue;
                }
                #[derive(Serialize)]
                #[serde(rename_all = "camelCase")]
                struct Params<'a> {
                    board: &'a str,
                    end_sessions: bool,
                }
                let request = rpc_request(
                    CLOSE_ID,
                    "board.close",
                    Params {
                        board: &board,
                        end_sessions: false,
                    },
                )?;
                follow
                    .board_write(&mut wire, &request, "board.close", reply, |reply, _| {
                        decode_closed(reply, &board)
                    })
                    .await?;
            }
            Next::Command(Command::Switch(board, requests)) => {
                follow.switch(board, requests).await?;
            }
            Next::Command(Command::Note(epoch, id, reply)) => {
                let read = follow.note(&mut wire, epoch, &id).await?;
                let _ = reply.try_send(read);
            }
            Next::Command(Command::Mentions { epoch, staged, caller, reply }) => {
                if !reply.is_closed() {
                    let read = follow.mentions(&mut wire, epoch, &staged, &caller).await?;
                    let _ = reply.try_send(read);
                }
            }
            Next::Command(Command::ClipboardObject(epoch, id, rev, reply)) => {
                let read = follow.clipboard_object(&mut wire, epoch, &id, rev).await?;
                let _ = reply.try_send(read);
            }
            Next::Command(Command::CodeLocation { epoch, request, path, range, refresh }) => {
                if refresh && epoch == follow.epoch {
                    follow.refresh_now();
                    if matches!(follow.status, Status::Tracking { refresh: Refresh::Now, .. }) {
                        follow.read(&mut wire, &mut next_read).await?;
                    }
                }
                let result = follow.validate_code_location(&mut wire, epoch, path, range).await?;
                let _ = updates.send(BoardUpdate::CodeLocation { epoch, request, result }).await;
            }
            Next::Command(Command::Seen(epoch, seen, reply)) => {
                follow.seen(&mut wire, epoch, seen, reply).await?;
            }
            Next::Command(Command::TerminalSignals(epoch, params, reply)) => {
                let mut supported = true;
                // A report from a board the window has left must not reach the new one.
                // A clear still releases the preceding watch after a switch.
                if epoch == follow.epoch || params.get("watch").is_some_and(serde_json::Value::is_null) {
                    const ID: &str = "easl-viewer-terminal-signals";
                    let request = rpc_request(ID, "terminal.signals", params)?;
                    match follow.rpc(&mut wire, &request, "terminal.signals", ANSWER_TIMEOUT, |got, _| got.rpc_result(ID).map(drop)).await {
                        Ok(()) => {}
                        Err(TransportError::Server { message, .. }) => supported = !message.starts_with("unknown method "),
                        Err(error) => return Err(error),
                    }
                }
                let _ = reply.try_send(supported);
            }
        }
    }
}

#[cfg(feature = "viewer")]
pub enum BrowserCommand {
    Navigate(String),
    Back,
    Forward,
    Reload,
}

#[cfg(feature = "viewer")]
const BROWSER_ID: &str = "easl-viewer-browser";
/// How long a page's scripts have to answer once the app that draws it has said where the page is.
#[cfg(feature = "viewer")]
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(2);

/// A page command can wait for its drawing Mac, so it must not stop the board follower
/// from reading lifecycle events. Dropping the cancel sender closes this request's link.
/// A command that already reached the host may still act; it is never retried.
#[cfg(feature = "viewer")]
pub async fn browser_call(
    link: &Link,
    tile: &str,
    command: BrowserCommand,
    cancel: Receiver<()>,
) -> Result<(), TransportError> {
    if cancel.is_closed() {
        return Err(TransportError::Unsent);
    }
    let line = browser_request(tile, command)?;
    match link {
        #[cfg(unix)]
        Link::Socket(socket) => future::or(
            async {
                let _ = cancel.recv().await;
                Err(TransportError::Unconfirmed)
            },
            async {
                let stream = open_socket(socket, RPC_TIMEOUT).await?;
                browser_rpc(&mut Wire::new(stream), &line).await?.and_then(located).map(drop)
            },
        ).await,
        Link::Relay(relay) => {
            let mut result = Err(TransportError::Unconfirmed);
            relay.run(|pipe| future::or(
                async {
                    let _ = cancel.recv().await;
                    Ok(())
                },
                async {
                    result = browser_rpc(&mut Wire::new(pipe), &line).await?.and_then(located).map(drop);
                    Ok(())
                },
            )).await?;
            result
        }
    }
}

/// What the app that draws a page says of it. None: it does not say.
#[cfg(feature = "viewer")]
#[derive(Debug, Default)]
pub struct PageLook {
    /// Its address, if that is known to have loaded: any other may hold a sign-in code that nobody took.
    pub url: Option<String>,
    /// What the script that was asked for found, if the page's scripts answer.
    pub left: Option<String>,
    /// Whether a window that it opened is still there.
    pub opened: Option<bool>,
}

/// Asks the app that draws the page of `tile` about it, and runs `script` in it. Over a connection of its own, which
/// closes when this is dropped: an app that does not answer would hold back every other request.
#[cfg(feature = "viewer")]
pub async fn browser_look(
    link: &Link, board: &str, opening: Option<&str>, tile: &str, script: &str,
) -> Result<PageLook, TransportError> {
    use serde_json::json;
    async fn look(
        stream: impl AsyncRead + AsyncWrite + Unpin, tile: &str, scope: &[(&str, &str)], script: &str,
    ) -> Result<PageLook, TransportError> {
        let mut wire = Wire::new(stream);
        let ask = |method, params| page_request(tile, scope, method, params);
        let page = match browser_rpc(&mut wire, &ask("browser.url.get", json!({}))?).await? {
            // An older host takes no board, and would ask the page of the first tile of that id on any.
            Err(TransportError::Server { code, .. }) if code == "invalid_params" => return Ok(PageLook::default()),
            page => page?,
        };
        let find = ask("browser.eval", json!({"script": script}))?;
        let found = future::or(
            async { browser_rpc(&mut wire, &find).await.ok()?.ok() },
            async {
                Timer::after(SCRIPT_TIMEOUT).await;
                None
            },
        ).await;
        Ok(PageLook {
            url: page["url"].as_str().filter(|_| page["loaded"] == true).map(str::to_owned),
            left: found.and_then(|found| found["value"].as_str().map(str::to_owned)),
            opened: page["popups"].as_bool(),
        })
    }
    let mut scope = vec![("board", board)];
    scope.extend(opening.map(|opening| ("opening", opening)));
    match link {
        #[cfg(unix)]
        Link::Socket(socket) => look(open_socket(socket, RPC_TIMEOUT).await?, tile, &scope, script).await,
        Link::Relay(relay) => {
            let mut seen = Err(TransportError::Unconfirmed);
            relay.run(async |pipe| {
                seen = look(pipe, tile, &scope, script).await;
                Ok(())
            }).await?;
            seen
        }
    }
}

/// The address in the answer to a page command.
#[cfg(feature = "viewer")]
fn located(mut result: serde_json::Value) -> Result<String, TransportError> {
    match result["url"].take() {
        serde_json::Value::String(url) => Ok(url),
        _ => Err(TransportError::InvalidReply("the page has no address")),
    }
}

#[cfg(feature = "viewer")]
fn browser_request(tile: &str, command: BrowserCommand) -> Result<Vec<u8>, TransportError> {
    use serde_json::json;
    let (method, params) = match command {
        BrowserCommand::Navigate(url) => ("browser.navigate", json!({"url": url})),
        BrowserCommand::Back => ("browser.back", json!({})),
        BrowserCommand::Forward => ("browser.forward", json!({})),
        BrowserCommand::Reload => ("browser.reload", json!({})),
    };
    page_request(tile, &[], method, params)
}

#[cfg(feature = "viewer")]
fn page_request(
    tile: &str, scope: &[(&str, &str)], method: &str, params: serde_json::Value,
) -> Result<Vec<u8>, TransportError> {
    let mut call = serde_json::json!({"id": tile, "method": method, "params": params});
    for &(key, value) in scope {
        call[key] = value.into();
    }
    rpc_request(BROWSER_ID, "browser.call", call)
}

#[cfg(feature = "viewer")]
async fn browser_rpc(
    wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
    request: &[u8],
) -> Result<Result<serde_json::Value, TransportError>, TransportError> {
    // easld allows 30 seconds for delegation, plus its grace period.
    wire.preview_rpc("", request, "browser.call", Duration::from_secs(40), |reply| {
        let result = match reply.rpc_result(BROWSER_ID) {
            Ok(result) => result,
            Err(refusal @ TransportError::Server { .. }) => return Ok(Err(refusal)),
            Err(error) => return Err(error),
        };
        serde_json::from_str(result.get()).map(Ok).map_err(TransportError::Json)
    }).await
}

/// Reads a note on a separate preview connection. Older hosts may read by ID alone, so their
/// fallback subscribes to lifecycle events for every board before checking that this board is alone.
#[cfg(feature = "viewer")]
pub(super) async fn preview_note(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    board: &str,
    id: &str,
    timeout: Duration,
) -> Result<NoteText, TransportError> {
    let mut wire = Wire {
        stream: BufReader::new(stream),
        line: Vec::new(),
        batch: 0,
    };
    let scoped = note_request(NOTE_ID, id, Some(board))?;
    match wire
        .preview_rpc(board, &scoped, "object.get", timeout, |reply| {
            decode_note(reply, NOTE_ID, id)?
        })
        .await
    {
        Err(TransportError::Server { code, .. }) if code == "invalid_params" => {}
        result => return result,
    }

    let events = ["board.closed", "board.opened"];
    let subscribe = request(SUBSCRIBE_ID, "events.subscribe", None, Some(&events))?;
    wire.preview_rpc(board, &subscribe, "events.subscribe", RPC_TIMEOUT, |reply| {
        parse_object::<IgnoredAny>(reply.rpc_result(SUBSCRIBE_ID)?.get().as_bytes())
            .map_err(TransportError::Json)
    })
    .await?;
    let list = request(LIST_ID, "board.list", None, None)?;
    let alone = |reply: Reply<'_>| {
        if decode_alone(reply, board)? {
            Ok(())
        } else {
            Err(TransportError::AmbiguousNote)
        }
    };
    wire.preview_rpc(board, &list, "board.list", RPC_TIMEOUT, alone)
        .await?;
    let unscoped = note_request(NOTE_ID, id, None)?;
    let note = wire
        .preview_rpc(board, &unscoped, "object.get", RPC_TIMEOUT, |reply| {
            decode_note(reply, NOTE_ID, id)?
        })
        .await?;
    wire.preview_rpc(board, &list, "board.list", RPC_TIMEOUT, alone)
        .await?;
    Ok(note)
}

fn request(
    id: &str,
    method: &str,
    board: Option<&str>,
    events: Option<&[&str]>,
) -> Result<Vec<u8>, TransportError> {
    #[derive(Serialize)]
    struct Params<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        board: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        events: Option<&'a [&'a str]>,
    }

    rpc_request(id, method, Params { board, events })
}

fn rpc_request(id: &str, method: &str, params: impl Serialize) -> Result<Vec<u8>, TransportError> {
    #[derive(Serialize)]
    struct Request<'a, T> {
        id: &'a str,
        method: &'a str,
        params: T,
    }

    let mut line = serde_json::to_vec(&Request { id, method, params })
        .map_err(TransportError::Json)?;
    line.push(b'\n');
    Ok(line)
}

/// What the host's reply to `events.subscribe` says of the protocol it speaks.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Subscribed {
    /// `board.get` takes a cursor, and lists only what changed since.
    #[serde(default)]
    board_cursor: bool,
    /// `board.get` answers with the lines of `avoid` arrows where asked to.
    #[serde(default)]
    board_routes: bool,
    /// `board.undo` takes back anyone's latest change.
    #[serde(default)]
    board_undo: bool,
}

/// `cursor` is None for a host that always lists the whole board, and `routes` false for one that
/// draws no lines: they refuse the fields.
fn board_get(board: &str, viewer: &str, cursor: Option<&str>, routes: bool) -> Result<Vec<u8>, TransportError> {
    #[derive(Serialize)]
    struct Request<'a> {
        id: &'static str,
        method: &'static str,
        params: Params<'a>,
    }

    #[derive(Serialize)]
    struct Params<'a> {
        board: &'a str,
        #[serde(skip_serializing_if = "str::is_empty")]
        viewer: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        cursor: Option<&'a str>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        routes: bool,
    }

    let mut line = serde_json::to_vec(&Request {
        id: REQUEST_ID,
        method: "board.get",
        params: Params { board, viewer, cursor, routes },
    })
    .map_err(TransportError::Json)?;
    line.push(b'\n');
    Ok(line)
}

fn timed_out(action: &'static str) -> TransportError {
    io_error(action)(io::ErrorKind::TimedOut.into())
}

pub(super) async fn before_deadline<T>(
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
    #[cfg(feature = "viewer")]
    fn new(stream: S) -> Self {
        Self { stream: BufReader::new(stream), line: Vec::new(), batch: 0 }
    }

    /// The next message; an event of a board other than `board` as [`Event::Ignore`], but for its
    /// opening, [`Event::OpenedElsewhere`].
    async fn message(&mut self, board: Option<&str>) -> Result<Message<'_>, TransportError> {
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
        #[cfg(feature = "viewer")]
        if event.0 == "client.changed" {
            return Ok(Message::Event(if let Some(event_board) = envelope.board.filter(|b| Some(&*b.0) == board) {
                Event::BrowserDrawers(event_board.0.into_owned(), browser_drawers(envelope.data))
            } else {
                Event::Ignore
            }));
        }
        #[cfg(feature = "viewer")]
        if matches!(event.0.as_ref(), "composer.returned" | "composer.submitted") {
            let receipt = envelope.data.and_then(|raw| {
                let mut receipt =
                    parse_object::<super::ComposerReceipt>(raw.get().as_bytes()).ok()?;
                receipt.event = event.0.into_owned();
                Some(receipt)
            });
            return Ok(Message::Event(
                receipt.map(Event::Composer).unwrap_or(Event::Ignore),
            ));
        }
        let event = match event.0.as_ref() {
            "object.created" | "object.updated" | "object.deleted" => Event::Changed,
            "attention.changed" => Event::AttentionChanged,
            "board.closed" => Event::Closed,
            "board.opened" => Event::Opened,
            _ => return Ok(Message::Event(Event::Ignore)),
        };
        let event_board = envelope
            .board
            .ok_or(TransportError::InvalidReply("missing event board"))?;
        Ok(Message::Event(if Some(&*event_board.0) == board {
            event
        } else if matches!(event, Event::Opened) {
            Event::OpenedElsewhere
        } else {
            Event::Ignore
        }))
    }
}

#[cfg(feature = "viewer")]
impl<S: AsyncRead + AsyncWrite + Unpin> Wire<S> {
    async fn preview_rpc<T>(
        &mut self,
        board: &str,
        request: &[u8],
        action: &'static str,
        timeout: Duration,
        decode: impl FnOnce(Reply<'_>) -> Result<T, TransportError>,
    ) -> Result<T, TransportError> {
        let deadline = Instant::now() + timeout;
        before_deadline(deadline, action, async {
            self.stream
                .get_mut()
                .write_all(request)
                .await
                .map_err(io_error(action))?;
            loop {
                if Instant::now() >= deadline {
                    return Err(timed_out(action));
                }
                match self.message(Some(board)).await? {
                    Message::Reply(reply) => return decode(reply),
                    Message::Event(Event::OpenedElsewhere) => {
                        return Err(TransportError::AmbiguousNote);
                    }
                    Message::Event(Event::Closed | Event::Opened) => {
                        return Err(TransportError::Unsent);
                    }
                    #[cfg(feature = "viewer")]
                    Message::Event(Event::BrowserDrawers(..)) => {}
                    #[cfg(feature = "viewer")]
                    Message::Event(Event::Composer(_)) => {}
                    Message::Event(Event::Changed | Event::AttentionChanged | Event::Ignore) => {}
                }
            }
        })
        .await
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
    #[cfg(feature = "viewer")]
    #[serde(borrow)]
    data: Option<&'a RawValue>,
}

enum Message<'a> {
    Reply(Reply<'a>),
    Event(Event),
}

enum Next<'a> {
    Message(Result<Message<'a>, TransportError>),
    Due,
    Answer(Submission),
    Edit(Edit),
    Command(Command),
}

enum Event {
    Changed,
    AttentionChanged,
    Closed,
    Opened,
    OpenedElsewhere,
    #[cfg(feature = "viewer")]
    BrowserDrawers(String, Vec<super::Drawer>),
    #[cfg(feature = "viewer")]
    Composer(super::ComposerReceipt),
    Ignore,
}

#[cfg(feature = "viewer")]
fn browser_drawers(data: Option<&RawValue>) -> Vec<super::Drawer> {
    #[derive(Deserialize)]
    struct Clients {
        clients: Vec<Client>,
    }
    #[derive(Deserialize)]
    struct Client {
        id: String,
        identity: Option<String>,
        #[serde(default)]
        host: String,
        serves: Vec<String>,
    }
    let Some(clients) = data.and_then(|raw| parse_object::<Clients>(raw.get().as_bytes()).ok()) else {
        return Vec::new();
    };
    let mut drawers: Vec<_> = clients.clients.into_iter().filter_map(|client| {
        let identity = client.identity?;
        client.serves.iter().any(|method| method == "surface.stream")
            .then_some(super::Drawer { identity, client: client.id, host: client.host })
    }).collect();
    drawers.sort_unstable();
    drawers
}

struct Follow<'a> {
    /// The board the link follows, if any: none until discovery picks one, nor once it has found
    /// none.
    board: Option<String>,
    /// `board` is one the user named, not one picked from the host's listing. A snapshot of it
    /// shows closed, and an answer goes to it even from a host that does not name its openings.
    named: bool,
    /// The host lists what changed since a cursor.
    cursors: bool,
    /// The host lists the lines of `avoid` arrows.
    routes: bool,
    /// The host takes back anyone's latest change ([`Scene::shared_undo`]).
    shared_undo: bool,
    /// `board` as the last cursor read left it: none until the first, nor of another board.
    listing: Option<Listing>,
    updates: &'a Sender<BoardUpdate>,
    /// The answers to `board` that wait their turn.
    requests: AnswerRequests,
    edits: Option<&'a Receiver<Edit>>,
    /// Answers taken from `requests` as an opening ended, composed in the opening the link follows
    /// since: their turn comes before any still in `requests`.
    kept: VecDeque<Submission>,
    status: Status,
    attention_dirty: bool,
    scoped_seen_unsupported: bool,
    #[cfg(feature = "viewer")]
    observe_opening: Option<AttentionObserver<'a>>,
    /// The opening of the board that the link follows: each time the host closes or opens the
    /// board starts another, as does a snapshot that names another than the last, even before the
    /// host's lifecycle events reach the link, and a switch to another board. Each snapshot
    /// carries it to the viewer, and an answer composed in an earlier one is never written.
    epoch: u64,
    /// The host's name for the opening of the board that `epoch` counts, from its snapshots, if it
    /// names them. An answer names it, so that the host itself refuses an answer that reaches it
    /// once the board has closed, before the link hears so.
    opening: Option<String>,
    /// How many times the link has heard of another board opening than the one it follows.
    others_opened: u64,
    viewer: String,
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
    /// Due at once, without the rest that follows the last read.
    Now,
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
        decode: impl FnOnce(Reply<'_>, &str) -> Result<T, TransportError>,
    ) -> Result<T, TransportError> {
        self.exchange(wire, request, action, timeout, &mut false, decode)
            .await
    }

    /// Writes `request` and reads the host's messages up to its reply, which `decode` takes with the
    /// board the link follows, empty if none. `written` turns true once any of the request has gone
    /// to the wire, and not before.
    async fn exchange<T>(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        request: &[u8],
        action: &'static str,
        timeout: Duration,
        written: &mut bool,
        decode: impl FnOnce(Reply<'_>, &str) -> Result<T, TransportError>,
    ) -> Result<T, TransportError> {
        let deadline = Instant::now() + timeout;
        let updates = self.updates;
        let mut answer = pin!(before_deadline(deadline, action, async {
            let mut rest = request;
            while !rest.is_empty() {
                let sent = wire
                    .stream
                    .get_mut()
                    .write(rest)
                    .await
                    .map_err(io_error(action))?;
                if sent == 0 {
                    return Err(io_error(action)(io::ErrorKind::WriteZero.into()));
                }
                *written = true;
                rest = &rest[sent..];
            }
            loop {
                if Instant::now() >= deadline {
                    return Err(timed_out(action));
                }
                match wire.message(self.board.as_deref()).await? {
                    Message::Reply(reply) => {
                        return decode(reply, self.board.as_deref().unwrap_or_default());
                    }
                    Message::Event(event) => self.event(event).await,
                }
            }
        }));
        let in_time = future::or(async { Some(answer.as_mut().await) }, async {
            Timer::after(LATE).await;
            None
        });
        if let Some(answer) = in_time.await {
            return answer;
        }
        let _ = updates.send(BoardUpdate::Late(true)).await;
        let answer = answer.await;
        let _ = updates.send(BoardUpdate::Late(false)).await;
        answer
    }

    async fn board_write<T>(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        request: &[u8],
        action: &'static str,
        mut pending: WriteReply<T>,
        decode: impl FnOnce(Reply<'_>, &str) -> Result<T, TransportError>,
    ) -> Result<(), TransportError> {
        match self
            .exchange(
                wire,
                request,
                action,
                ANSWER_TIMEOUT,
                &mut pending.written,
                decode,
            )
            .await
        {
            outcome @ (Ok(_) | Err(TransportError::Server { .. })) => {
                pending.resolve(outcome);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Writes an answer and waits for the host's verdict, which goes to whoever submitted it. A
    /// refusal leaves the link as it was; a link that fails ends it, as for any other request.
    async fn answer(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        mut submission: Submission,
    ) -> Result<(), TransportError> {
        // The host can close the board while an answer waits its turn, and open it again with
        // another question of the same ID and revision. What the host last said counts, not what
        // the board was when the user sent it: nothing goes to a board that is closed, or that has
        // closed since the answer was composed.
        if !matches!(self.status, Status::Tracking { .. }) || submission.write.epoch() != self.epoch
        {
            submission.reply.resolve(Err(TransportError::Unsent));
            return Ok(());
        }
        let scope = self.board.as_deref().zip(self.opening.as_deref());
        // A host that does not name its openings of the board takes no board with an answer
        // either, so nothing keeps it to the board it was composed on, once the link has switched.
        // Only the board the user named takes such an answer.
        if scope.is_none() && !self.named {
            submission.reply.resolve(Err(TransportError::Unscoped));
            return Ok(());
        }
        let request = match answer_request(&submission.write, &submission.step, scope) {
            Ok(request) => request,
            Err(error) => {
                submission.reply.resolve(Err(error));
                return Ok(());
            }
        };
        let outcome = self
            .exchange(
                wire,
                &request,
                "object.update",
                ANSWER_TIMEOUT,
                &mut submission.reply.written,
                |reply, _| decode_answered(reply, &submission.write),
            )
            .await;
        match outcome {
            Ok(answered) => {
                // The host announces what it changed, but the board must show an answer even if
                // this connection's events do not carry the write that it made.
                self.refresh_soon();
                submission.reply.resolve(Ok(answered));
                Ok(())
            }
            // The host closed the board, and maybe opened it again, before the answer reached it,
            // and refused it for the opening that it was composed in: nothing was written.
            Err(TransportError::Server { .. }) if submission.write.epoch() != self.epoch => {
                submission.reply.resolve(Err(TransportError::Unsent));
                Ok(())
            }
            Err(TransportError::Server { code, message }) => {
                // The ask changed, closed or left since the snapshot it was answered from: show
                // the host's board now, rather than when some other edit happens to announce it,
                // or once the last read's rest is over.
                if matches!(code.as_str(), "conflict" | "invalid_params" | "not_found") {
                    self.refresh_now();
                }
                submission
                    .reply
                    .resolve(Err(TransportError::Server { code, message }));
                Ok(())
            }
            Err(failed) => Err(failed),
        }
    }

    async fn seen(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        epoch: u64,
        seen: Seen,
        mut pending: WriteReply<SeenReply>,
    ) -> Result<(), TransportError> {
        if epoch != self.epoch
            || !matches!(
                self.status,
                Status::Tracking {
                    revision: Some(_),
                    conflicted: false,
                    ..
                }
            )
        {
            return Ok(());
        }
        if self.scoped_seen_unsupported {
            pending.resolve(Ok(SeenReply::Unsupported));
            return Ok(());
        }
        let Some(board) = self.board.as_deref() else { return Ok(()) };
        // The Mac host has no opening. Once a host names one, a bare write could reach a
        // different opening or restored copy, even if it refuses the scoped parameters.
        let scope = self.opening.as_deref().map(|opening| (board, opening));
        let request = seen_request(&seen, scope)?;
        let scoped = scope.is_some();
        let outcome = self
            .exchange(wire, &request, "view.seen", ANSWER_TIMEOUT, &mut pending.written, |reply, _| {
                #[derive(Deserialize)]
                struct Acknowledged {
                    cleared: bool,
                    seen: bool,
                }
                let outcome: Acknowledged =
                    parse_object(reply.rpc_result(SEEN_ID)?.get().as_bytes())
                        .map_err(TransportError::Json)?;
                Ok(if (seen.marker.is_none() || outcome.cleared)
                    && (seen.rev.is_none() || outcome.seen) {
                    SeenReply::Confirmed
                } else {
                    SeenReply::Refused
                })
            })
            .await;
        match outcome {
            Err(TransportError::Server { code, message })
                if scoped && code == "invalid_params"
                    && message.starts_with("unknown params board, opening; view.seen takes ") =>
            {
                self.scoped_seen_unsupported = true;
                pending.resolve(Ok(SeenReply::Unsupported));
                Ok(())
            }
            outcome @ (Ok(_) | Err(TransportError::Server { .. })) => {
                if epoch == self.epoch {
                    self.attention_dirty |= seen.marker.is_some();
                    self.refresh_soon();
                    pending.resolve(outcome);
                } else {
                    pending.resolve(Err(TransportError::Unsent));
                }
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    async fn edit(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        edit: Edit,
        next_read: &mut Instant,
    ) -> Result<(), TransportError> {
        let epoch = edit.epoch;
        if epoch != self.epoch
            || !matches!(
                self.status,
                Status::Tracking {
                    revision: Some(_),
                    conflicted: false,
                    ..
                }
            )
        {
            report_edit(self.updates, epoch, Err(TransportError::Unsent)).await;
            return Ok(());
        }
        let Some((board, opening)) = self.board.as_deref().zip(self.opening.as_deref()) else {
            report_edit(self.updates, epoch, Err(TransportError::Unscoped)).await;
            return Ok(());
        };
        if let EditAction::Restack(layers) = &edit.action {
            return self.restack(wire, &edit, layers, next_read).await;
        }
        let (method, request) = match edit_request(&edit, board, opening) {
            Ok(request) => request,
            Err(error) => {
                report_edit(self.updates, epoch, Err(error)).await;
                return Ok(());
            }
        };
        let mut written = false;
        let outcome = self
            .exchange(
                wire,
                &request,
                method,
                ANSWER_TIMEOUT,
                &mut written,
                |reply, _| decode_edit(reply, &edit),
            )
            .await;
        let refresh = match &outcome {
            Ok(
                EditOutcome::Updated
                | EditOutcome::Created(_)
                | EditOutcome::Pasted { .. }
                | EditOutcome::Deleted
                | EditOutcome::Replayed {
                    step: Some(_),
                    retired: false,
                    ..
                },
            ) => true,
            Ok(EditOutcome::Latest(replay)) => replay.as_ref().is_some_and(|replay| replay.ends.is_empty()),
            Ok(EditOutcome::Replayed { .. }) => false,
            Ok(EditOutcome::Restacked { .. }) => unreachable!("restacking has its own exchange"),
            Err(TransportError::Server { code, .. }) => {
                matches!(code.as_str(), "conflict" | "not_found")
            }
            Err(_) => {
                let error = if written {
                    TransportError::Unconfirmed
                } else {
                    TransportError::Unsent
                };
                report_edit(self.updates, epoch, Err(error)).await;
                return outcome.map(|_| ());
            }
        };
        let read = self.refresh_edit(wire, epoch, refresh, next_read).await;
        // Without the newer board, the refusal of an older one says nothing: the link is gone with it.
        let stale = read.is_err() && matches!(&outcome, Err(TransportError::Server { code, .. }) if code == "conflict");
        report_edit(self.updates, epoch, if stale { Err(TransportError::Unsent) } else { outcome }).await;
        read
    }

    async fn restack(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        edit: &Edit,
        layers: &[(String, u64, i64)],
        next_read: &mut Instant,
    ) -> Result<(), TransportError> {
        let epoch = edit.epoch;
        let mut applied = false;
        let mut written = false;
        let writes = async {
            if layers.is_empty() {
                return Err(TransportError::Unsent);
            }
            for layer in layers {
                let Some((board, opening)) = self.board.as_deref().zip(self.opening.as_deref())
                    .filter(|_| epoch == self.epoch)
                else {
                    return Err(TransportError::Unsent);
                };
                written = false;
                let request = stack_request(edit, board, opening, layer)?;
                self.exchange(
                    wire, &request, "object.update", ANSWER_TIMEOUT, &mut written,
                    |reply, _| decode_stack(reply, layer),
                ).await?;
                applied = true;
            }
            Ok(())
        }.await;
        let (writes, read) = match writes {
            Err(error) if !matches!(&error, TransportError::Server { .. } | TransportError::Unsent) => (
                Err(if written { TransportError::Unconfirmed } else { TransportError::Unsent }),
                Err(error),
            ),
            writes => {
                let refresh = applied || matches!(&writes, Err(TransportError::Server { code, .. })
                    if matches!(code.as_str(), "conflict" | "not_found"));
                (writes, self.refresh_edit(wire, epoch, refresh, next_read).await)
            }
        };
        let disconnected = read.is_err();
        let outcome = match writes {
            Ok(()) => Ok(EditOutcome::Restacked { disconnected }),
            Err(source) if applied => Err(TransportError::PartialRestack {
                source: Box::new(source),
                disconnected,
            }),
            Err(source) => Err(source),
        };
        report_edit(self.updates, epoch, outcome).await;
        read
    }

    async fn refresh_edit(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        epoch: u64,
        refresh: bool,
        next_read: &mut Instant,
    ) -> Result<(), TransportError> {
        if refresh && epoch == self.epoch {
            self.refresh_now();
        }
        loop {
            // If lifecycle events interrupted the edit or its refresh, publish the new opening
            // before handing back a verdict for the old one.
            if epoch != self.epoch
                && matches!(
                    self.status,
                    Status::Tracking {
                        revision: None,
                        conflicted: false,
                        ..
                    }
                )
            {
                self.refresh_now();
            }
            if !matches!(
                self.status,
                Status::Tracking {
                    refresh: Refresh::Now,
                    ..
                }
            ) {
                return Ok(());
            }
            self.read(wire, next_read).await?;
        }
    }

    async fn read(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        next_read: &mut Instant,
    ) -> Result<(), TransportError> {
        let Status::Tracking { refresh, .. } = &mut self.status else {
            unreachable!("board.get only runs while tracking");
        };
        *refresh = Refresh::InFlight;
        let attention_dirty = std::mem::take(&mut self.attention_dirty);
        let started = Instant::now();
        let cursor = self
            .cursors
            .then(|| self.listing.as_ref().map_or("", |listing| listing.cursor.as_str()));
        let get = board_get(self.board.as_deref().unwrap_or_default(), &self.viewer, cursor, self.routes)?;
        // A switch waits its turn, so the listing can be lent out to the exchange.
        let mut listing = self.listing.take();
        let mut snapshot = self
            .rpc(wire, &get, "board.get", ANSWER_TIMEOUT, |reply, board| {
                decode_changes(reply, board, &mut listing)
            })
            .await;
        self.listing = listing;
        let mut receipts = snapshot
            .as_mut()
            .ok()
            .map(|snapshot| std::mem::take(&mut snapshot.composer_receipts))
            .unwrap_or_default();
        receipts.retain(|receipt| !self.viewer.is_empty() && receipt.viewer == self.viewer);
        let rest = started.elapsed() * REST_PER_READ;
        *next_read = Instant::now()
            + if rest <= COALESCE {
                Duration::ZERO
            } else {
                rest.min(MAX_REST)
            };
        self.complete(snapshot, started, attention_dirty).await?;
        if !receipts.is_empty() {
            let _ = self
                .updates
                .send(BoardUpdate::ComposerReceipts(receipts))
                .await;
        }
        Ok(())
    }

    /// Reads the board once the coalescing window passes, unless a read is already due.
    fn refresh_soon(&mut self) {
        if let Status::Tracking { refresh, .. } = &mut self.status
            && matches!(refresh, Refresh::Clean)
        {
            *refresh = Refresh::Needed(Instant::now() + COALESCE);
        }
    }

    /// Reads the board at once, unless a read is already in flight.
    fn refresh_now(&mut self) {
        if let Status::Tracking { refresh, .. } = &mut self.status
            && matches!(refresh, Refresh::Clean | Refresh::Needed(_))
        {
            *refresh = Refresh::Now;
        }
    }

    /// The host closed the board, or has none: its opening ends.
    fn end_opening(&mut self) {
        #[cfg(feature = "viewer")]
        if let Some(observe) = self.observe_opening {
            observe(AttentionLifecycle::Closed);
        }
        self.status = Status::WaitingForOpen;
        self.attention_dirty = false;
        self.epoch += 1;
        self.opening = None;
    }

    /// An opening of the board has ended: the answers that wait their turn composed in another
    /// opening than the one the link follows now go to no board, not even if it reopens. Each,
    /// dropped, resolves as unsent at once, however long a read in flight takes. Once the update
    /// that ends the opening is on its way, so that the viewer can say why; and an answer composed
    /// in the snapshot it carries, which the viewer can send before this runs, keeps its turn.
    fn unsend_queued(&mut self) {
        let epoch = self.epoch;
        self.kept
            .retain(|submission| submission.write.epoch() == epoch);
        while let Ok(submission) = self.requests.0.try_recv() {
            if submission.write.epoch() == epoch {
                self.kept.push_back(submission);
            }
        }
    }

    /// Follows `board` from a read that is due at once: the user waits on it.
    fn select(&mut self, board: String) {
        self.listing = None;
        self.board = Some(board);
        self.opening = None;
        self.attention_dirty = false;
        self.status = Status::Tracking {
            revision: None,
            refresh: Refresh::Now,
            conflicted: false,
        };
    }

    /// Follows `board` instead, as [`Host::switch`] asked, with the answers that go to it. Those
    /// to the board followed so far that wait their turn go to no board, and resolve as unsent.
    async fn switch(
        &mut self,
        board: OpenBoard,
        requests: AnswerRequests,
    ) -> Result<(), TransportError> {
        self.requests = requests;
        self.kept.clear();
        self.named = false;
        // An answer composed on the board left goes nowhere, even with the new answers.
        self.epoch += 1;
        self.select(board.id.clone());
        let _ = self.updates.send(BoardUpdate::Selected(Some(board))).await;
        Ok(())
    }

    /// Follows the first board the host lists as open, if any, and says which. A refusal leaves
    /// the link up, following no board, for the board switcher or a retry to recover.
    async fn discover(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
    ) -> Result<(), TransportError> {
        let update = match self.list(wire, true).await {
            Ok(listing) => {
                for RestoreRefusal { root, message } in listing.refused {
                    let _ = self
                        .updates
                        .send(BoardUpdate::RestoreRefused { root, message })
                        .await;
                }
                let first = listing.boards.open.into_iter().next();
                if let Some(board) = &first {
                    self.select(board.id.clone());
                }
                BoardUpdate::Selected(first)
            }
            Err(error @ TransportError::Server { .. }) => BoardUpdate::DiscoveryFailed(error),
            Err(error) => return Err(error),
        };
        let _ = self.updates.send(update).await;
        Ok(())
    }

    async fn list(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        discover: bool,
    ) -> Result<BoardListing, TransportError> {
        let list = request(LIST_ID, "board.list", None, None)?;
        self.rpc(wire, &list, "board.list", ANSWER_TIMEOUT, |reply, _| {
            decode_boards(reply, discover)
        })
        .await
    }

    async fn validate_code_location(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        epoch: u64,
        path: String,
        range: Option<RangeInclusive<usize>>,
    ) -> Result<Result<CodeLocation, TransportError>, TransportError> {
        if epoch != self.epoch
            || !matches!(
                self.status,
                Status::Tracking { revision: Some(_), conflicted: false, .. }
            )
        {
            return Ok(Err(TransportError::Unsent));
        }
        let Some((board, opening)) = self.board.as_deref().zip(self.opening.as_deref()) else {
            return Ok(Err(TransportError::Unscoped));
        };
        #[derive(Serialize)]
        struct Params<'a> {
            board: &'a str,
            opening: &'a str,
            path: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            line: Option<usize>,
            #[serde(rename = "endLine", skip_serializing_if = "Option::is_none")]
            end_line: Option<usize>,
        }
        let method = "code.validate_location";
        let line = range.as_ref().map(|range| *range.start());
        let end_line = range.filter(|range| range.start() != range.end()).map(|range| *range.end());
        let request = rpc_request(CODE_LOCATION_ID, method, Params { board, opening, path: &path, line, end_line })?;
        match self
            .rpc(wire, &request, method, ANSWER_TIMEOUT, |reply, _| {
                #[derive(Deserialize)]
                struct Location {
                    path: Option<String>,
                    matches: Option<HashMap<String, u64>>,
                }
                let location = parse_object::<Location>(reply.rpc_result(CODE_LOCATION_ID)?.get().as_bytes())
                    .map_err(TransportError::Json)?;
                if location.path.as_deref() == Some("") {
                    return Err(TransportError::InvalidReply("empty validated code path"));
                }
                // Earlier v2 hosts validate the requested path but do not return its normalized spelling.
                Ok(CodeLocation { path: location.path.unwrap_or(path), matches: location.matches })
            })
            .await
        {
            outcome @ (Ok(_) | Err(TransportError::Server { .. })) => {
                if epoch == self.epoch {
                    Ok(outcome)
                } else {
                    Ok(Err(TransportError::Unsent))
                }
            }
            Err(error) => Err(error),
        }
    }

    async fn clipboard_object(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        epoch: u64,
        id: &str,
        rev: u64,
    ) -> Result<Result<ClipboardObject, TransportError>, TransportError> {
        let (Some(board), Status::Tracking { .. }) = (&self.board, &self.status) else {
            return Ok(Err(TransportError::Unsent));
        };
        if epoch != self.epoch {
            return Ok(Err(TransportError::Unsent));
        }
        let request = note_request(NOTE_ID, id, Some(board))?;
        let read = self.rpc(wire, &request, "object.get", ANSWER_TIMEOUT, |got, _| {
            decode_clipboard_object(got, id, rev)
        }).await?;
        Ok(if epoch == self.epoch { read } else { Err(TransportError::Unsent) })
    }

    /// Note `id` of the board the link follows, read in the opening `epoch` counts: the read's
    /// own failure inside, the link's outside.
    async fn note(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        epoch: u64,
        id: &str,
    ) -> Result<Result<NoteText, TransportError>, TransportError> {
        let (Some(board), Status::Tracking { .. }) = (&self.board, &self.status) else {
            return Ok(Err(TransportError::Unsent));
        };
        if epoch != self.epoch {
            return Ok(Err(TransportError::Unsent));
        }
        let request = note_request(NOTE_ID, id, Some(board))?;
        let read = match self
            .rpc(wire, &request, "object.get", ANSWER_TIMEOUT, |got, _| {
                decode_note(got, NOTE_ID, id)
            })
            .await?
        {
            // A host that takes no board with `object.get` refuses one.
            Err(TransportError::Server { code, .. })
                if code == "invalid_params" && self.epoch == epoch =>
            {
                self.unscoped_note(wire, epoch, id).await?
            }
            read => read,
        };
        // What the host read then may not be the note of the opening the user sees now.
        if epoch != self.epoch {
            return Ok(Err(TransportError::Unsent));
        }
        Ok(read)
    }

    /// The mentions `staged` as text for `caller`, read in the opening `epoch` counts: the host's
    /// refusal inside, the link's failure outside.
    async fn mentions(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        epoch: u64,
        staged: &serde_json::Value,
        caller: &str,
    ) -> Result<Result<String, TransportError>, TransportError> {
        let (Some(board), Status::Tracking { .. }) = (self.board.as_deref(), &self.status) else {
            return Ok(Err(TransportError::Unsent));
        };
        if epoch != self.epoch {
            return Ok(Err(TransportError::Unsent));
        }
        #[derive(Serialize)]
        struct Params<'a> {
            board: &'a str,
            staged: &'a serde_json::Value,
            caller: &'a str,
        }
        let method = "tray.render";
        let request = rpc_request(MENTIONS_ID, method, Params { board, staged, caller })?;
        let read = match self
            .rpc(wire, &request, method, ANSWER_TIMEOUT, |reply, _| {
                #[derive(Deserialize)]
                struct Rendered {
                    context: String,
                }
                Ok(parse_object::<Rendered>(reply.rpc_result(MENTIONS_ID)?.get().as_bytes())
                    .map_err(TransportError::Json)?.context)
            })
            .await
        {
            read @ (Ok(_) | Err(TransportError::Server { .. })) => read,
            Err(error) => return Err(error),
        };
        // What the host read then may not be the board that the user sees now.
        Ok(if epoch == self.epoch { read } else { Err(TransportError::Unsent) })
    }

    /// Note `id` read by ID alone, from whichever open board holds one: only while the host lists
    /// the board the link follows as its one open board, before the read and after it, and the
    /// link hears of no other board opening meanwhile, which the host would announce before its
    /// reply to the second listing.
    async fn unscoped_note(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
        epoch: u64,
        id: &str,
    ) -> Result<Result<NoteText, TransportError>, TransportError> {
        let opened = self.others_opened;
        if let Err(refused) = self.alone(wire).await? {
            return Ok(Err(refused));
        }
        if self.epoch != epoch {
            return Ok(Err(TransportError::Unsent));
        }
        if self.others_opened != opened {
            return Ok(Err(TransportError::AmbiguousNote));
        }
        let request = note_request(NOTE_ID, id, None)?;
        let note = match self
            .rpc(wire, &request, "object.get", ANSWER_TIMEOUT, |got, _| {
                decode_note(got, NOTE_ID, id)
            })
            .await?
        {
            Ok(note) => note,
            failed => return Ok(failed),
        };
        if let Err(refused) = self.alone(wire).await? {
            return Ok(Err(refused));
        }
        if self.others_opened != opened {
            return Ok(Err(TransportError::AmbiguousNote));
        }
        Ok(Ok(note))
    }

    /// Whether the host lists the board the link follows as its one open board; a refusal, inside.
    async fn alone(
        &mut self,
        wire: &mut Wire<impl AsyncRead + AsyncWrite + Unpin>,
    ) -> Result<Result<(), TransportError>, TransportError> {
        let list = request(LIST_ID, "board.list", None, None)?;
        match self
            .rpc(wire, &list, "board.list", ANSWER_TIMEOUT, decode_alone)
            .await
        {
            Ok(true) => Ok(Ok(())),
            Ok(false) => Ok(Err(TransportError::AmbiguousNote)),
            Err(refused @ TransportError::Server { .. }) => Ok(Err(refused)),
            Err(error) => Err(error),
        }
    }

    async fn event(&mut self, event: Event) {
        match event {
            Event::Changed | Event::AttentionChanged => {
                if let Status::Tracking { refresh, .. } = &mut self.status {
                    self.attention_dirty |= matches!(event, Event::AttentionChanged);
                    // An event can precede the reply even if it postdates the snapshot.
                    *refresh = match *refresh {
                        Refresh::Clean => Refresh::Needed(Instant::now() + COALESCE),
                        Refresh::InFlight => Refresh::Trailing(Instant::now() + COALESCE),
                        Refresh::Needed(_) | Refresh::Now | Refresh::Trailing(_) => return,
                    };
                }
            }
            Event::Closed => {
                self.end_opening();
                let _ = self.updates.send(BoardUpdate::Closed).await;
                self.unsend_queued();
            }
            Event::Opened => {
                #[cfg(feature = "viewer")]
                if let Some(observe) = self.observe_opening {
                    observe(AttentionLifecycle::Opened);
                }
                self.epoch += 1;
                self.opening = None;
                self.attention_dirty = false;
                self.status = Status::opened();
                self.unsend_queued();
            }
            Event::OpenedElsewhere => self.others_opened += 1,
            #[cfg(feature = "viewer")]
            Event::BrowserDrawers(board, drawers) => {
                let _ = self.updates.send(BoardUpdate::BrowserDrawers { board, drawers }).await;
            }
            #[cfg(feature = "viewer")]
            Event::Composer(receipt)
                if !self.viewer.is_empty() && receipt.viewer == self.viewer =>
            {
                let _ = self
                    .updates
                    .send(BoardUpdate::ComposerReceipts(vec![receipt]))
                    .await;
            }
            #[cfg(feature = "viewer")]
            Event::Composer(_) => {}
            Event::Ignore => {}
        }
    }

    async fn complete(
        &mut self,
        result: Result<BoardSnapshot, TransportError>,
        started: Instant,
        attention_dirty: bool,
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
            Refresh::Needed(_) | Refresh::Now | Refresh::Clean => return Ok(()),
        };
        let recovering = *conflicted;
        #[cfg(feature = "viewer")]
        let watching = self.observe_opening.is_some();
        #[cfg(not(feature = "viewer"))]
        let watching = false;
        // A snapshot of another opening of the board than the last is a new opening, though the
        // events that say so have yet to come: its revisions count anew, and what was composed in
        // the last goes nowhere, not even naming this one.
        let reopened = matches!(&result, Ok(snapshot) if !snapshot.closed
            && (self.opening.is_some() || (watching && revision.is_some()))
            && snapshot.opening != self.opening);
        if reopened {
            self.epoch += 1;
            *revision = None;
        }
        // A watcher's closed snapshot ends the opening even if its last live revision was higher.
        let update = match result {
            Ok(snapshot)
                if !(watching && snapshot.closed)
                    && revision.is_some_and(|last| snapshot.revision < last) =>
            {
                self.attention_dirty |= attention_dirty;
                return Ok(());
            }
            // Attention writes do not necessarily advance the board revision.
            Ok(snapshot)
                if !snapshot.closed && *revision == Some(snapshot.revision) && !attention_dirty =>
            {
                if !std::mem::take(conflicted) {
                    return Ok(());
                }
                BoardUpdate::Revalidated
            }
            // A board picked from the host's listing can have closed since: what it held then is
            // nothing the user asked to see, as it is of a board they named.
            Ok(snapshot) if snapshot.closed && !self.named => {
                self.end_opening();
                BoardUpdate::Closed
            }
            Ok(snapshot) => {
                if snapshot.closed {
                    self.end_opening();
                } else {
                    #[cfg(feature = "viewer")]
                    if let Some(observe) = self.observe_opening {
                        observe(AttentionLifecycle::SnapshotOpening(snapshot.opening.as_deref()));
                    }
                    *conflicted = false;
                    *revision = Some(snapshot.revision);
                    self.opening = snapshot.opening.clone();
                }
                eprintln!(
                    "board.get loaded board={} revision={} objects={} elapsed_ms={:.3}",
                    snapshot.board,
                    snapshot.revision,
                    snapshot.objects.len(),
                    started.elapsed().as_secs_f64() * 1000.,
                );
                match watching {
                    #[cfg(feature = "viewer")]
                    true => BoardUpdate::AttentionSample(snapshot),
                    _ => {
                        let mut scene = Scene::from_snapshot(snapshot);
                        (scene.epoch, scene.shared_undo) = (self.epoch, self.shared_undo);
                        BoardUpdate::Sample(scene)
                    }
                }
            }
            Err((code, message)) => {
                if code == "not_found" {
                    self.end_opening();
                } else {
                    self.attention_dirty |= attention_dirty;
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
        // Edits queued during unavailability must not slip through the same epoch once it
        // revalidates. Discard them before the viewer can compose on the recovered board.
        if recovering
            && matches!(
                self.status,
                Status::Tracking {
                    conflicted: false,
                    ..
                }
            )
            && let Some(edits) = self.edits
        {
            reject_edits(self.updates, edits).await;
        }
        let _ = self.updates.send(update).await;
        if reopened || matches!(self.status, Status::WaitingForOpen) {
            self.unsend_queued();
        }
        Ok(())
    }
}

struct BoardListing {
    boards: HostBoards,
    refused: Vec<RestoreRefusal>,
}

#[derive(Deserialize)]
struct RestoreRefusal {
    root: String,
    message: String,
}

#[derive(Deserialize)]
struct BoardInfo {
    board: String,
    title: Option<String>,
    root: Option<String>,
    objects: Option<u64>,
    /// Only a listing says it. A board is closed only if the host says it is not open.
    open: Option<bool>,
    /// When the board was last saved. Only orders the closed boards, so any type passes.
    #[serde(rename = "updatedAt")]
    updated: Option<serde_json::Value>,
    #[serde(default)]
    closed: bool,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    remote: bool,
}

impl BoardInfo {
    fn into_open_board(self) -> OpenBoard {
        let base = self
            .root
            .as_deref()
            .and_then(|root| root.trim_end_matches('/').rsplit('/').next());
        let title = match (self.title, base) {
            (Some(title), _) if !title.is_empty() => title,
            (_, Some(base)) if !base.is_empty() => base.to_owned(),
            _ => self.board.clone(),
        };
        OpenBoard {
            id: self.board,
            title,
            root: self.root,
            objects: self.objects,
        }
    }
}

/// The host's boards that this client can show, and any restore refusals needed for discovery.
fn decode_boards(reply: Reply<'_>, discover: bool) -> Result<BoardListing, TransportError> {
    #[derive(Deserialize)]
    struct Listing<'a> {
        boards: Vec<BoardInfo>,
        #[serde(borrow)]
        refused: Option<&'a RawValue>,
    }

    let Listing { boards, refused } =
        parse_object(reply.rpc_result(LIST_ID)?.get().as_bytes()).map_err(TransportError::Json)?;
    let refused = match refused {
        Some(refused) if discover => {
            serde_json::from_str(refused.get()).map_err(TransportError::Json)?
        }
        _ => Vec::new(),
    };
    let (mut open, mut closed) = (Vec::new(), Vec::new());
    for listed in boards {
        if listed.closed || listed.archived || listed.remote || listed.board.is_empty() {
            continue;
        }
        match listed.open {
            Some(true) => open.push(listed.into_open_board()),
            Some(false) => closed.push(listed),
            None => {}
        }
    }
    closed.sort_by(|a, b| saved(b).cmp(&saved(a)));
    let closed = closed.into_iter().filter_map(|listed| {
        let OpenBoard { id, title, root, objects } = listed.into_open_board();
        let root = root.filter(|root| !root.is_empty())?;
        Some(ClosedBoard { id, title, root, objects })
    }).collect();
    Ok(BoardListing { boards: HostBoards { open, closed }, refused })
}

/// ISO 8601 times of one host, which sort as text.
fn saved(board: &BoardInfo) -> Option<&str> {
    board.updated.as_ref()?.as_str()
}

fn decode_opened(reply: Reply<'_>, _: &str) -> Result<Opened, TransportError> {
    #[derive(Deserialize)]
    struct Visit {
        worktree: Option<Checkout>,
    }
    #[derive(Deserialize)]
    struct Checkout {
        main: bool,
        region: Option<String>,
        #[serde(flatten)]
        worktree: Worktree,
    }

    let result = reply.rpc_result(OPEN_ID)?.get().as_bytes();
    let opened: BoardInfo = parse_object(result).map_err(TransportError::Json)?;
    if opened.board.is_empty() {
        return Err(TransportError::InvalidReply("missing opened board id"));
    }
    let Visit { worktree } = parse_object(result).map_err(TransportError::Json)?;
    let (worktree, region) = worktree.filter(|checkout| !checkout.main)
        .map(|checkout| (checkout.worktree, checkout.region)).unzip();
    Ok(Opened { board: opened.into_open_board(), worktree, region: region.flatten() })
}

fn decode_closed(reply: Reply<'_>, expected: &str) -> Result<(), TransportError> {
    #[derive(Deserialize)]
    struct Closed<'a> {
        #[serde(borrow)]
        board: WireString<'a>,
    }

    let Closed { board } =
        parse_object(reply.rpc_result(CLOSE_ID)?.get().as_bytes()).map_err(TransportError::Json)?;
    if board.0 != expected {
        return Err(TransportError::WrongBoard {
            expected: expected.to_owned(),
            received: board.0.into_owned(),
        });
    }
    Ok(())
}

/// Whether `board.list` lists `board` as the one board open on the host. Any open board counts,
/// archived or another host's, as `object.get` by ID alone may read from it.
fn decode_alone(reply: Reply<'_>, board: &str) -> Result<bool, TransportError> {
    #[derive(Deserialize)]
    struct Listing<'a> {
        #[serde(borrow)]
        boards: Vec<Listed<'a>>,
    }

    #[derive(Deserialize)]
    struct Listed<'a> {
        #[serde(borrow)]
        board: WireString<'a>,
        #[serde(default)]
        open: bool,
    }

    let Listing { boards } =
        parse_object(reply.rpc_result(LIST_ID)?.get().as_bytes()).map_err(TransportError::Json)?;
    let mut open = boards.into_iter().filter(|listed| listed.open);
    Ok(open.next().is_some_and(|listed| listed.board.0 == board) && open.next().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Answer;
    use serde_json::{Value, json};
    use smol::Async;
    use std::net::{Shutdown, TcpListener, TcpStream};

    #[test]
    fn browser_create_names_the_viewer_step_and_board_opening() {
        let edit = Edit {
            epoch: 91,
            viewer: "vw_desktop".into(),
            step: 6,
            action: crate::EditAction::CreateBrowser {
                frame: crate::Frame { x: -36., y: 24., w: 720., h: 460. },
                url: "https://example.com/a#section".into(),
                drawer: Some(json!({"id": "mch_here", "host": "desk"})),
            },
        };
        let (_, line) = edit_request(&edit, "brd_example", "opening123").unwrap();
        let request: Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(request["method"], "object.create");
        assert_eq!(request["params"], json!({
            "board":"brd_example", "opening":"opening123", "viewer":"vw_desktop", "step":6,
            "type":"browser", "frame":{"x":-36., "y":24., "w":720., "h":460.},
            "props":{"url":"https://example.com/a#section", "drawingMachine":{"id":"mch_here", "host":"desk"}}
        }));
    }

    #[cfg(all(feature = "viewer", unix))]
    #[test]
    fn browser_commands_use_the_api_v2_page_call_and_keep_the_hosts_refusal() {
        use std::os::unix::net::UnixStream;
        let url = "https://example.com/a?b=%22#ç";
        for (command, method, params) in [
            (BrowserCommand::Navigate(url.into()), "browser.navigate", json!({"url":url})),
            (BrowserCommand::Back, "browser.back", json!({})),
            (BrowserCommand::Forward, "browser.forward", json!({})),
            (BrowserCommand::Reload, "browser.reload", json!({})),
        ] {
            let (client, peer) = UnixStream::pair().unwrap();
            let mut peer = BufReader::new(Async::new(peer).unwrap());
            let bytes = browser_request("obj_page", command).unwrap();
            smol::block_on(future::or(async move {
                let call = smol::spawn(async move { browser_rpc(&mut Wire::new(Async::new(client).unwrap()), &bytes).await });
                let mut line = String::new();
                peer.read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request, json!({"id":BROWSER_ID,"method":"browser.call",
                    "params":{"id":"obj_page","method":method,"params":params}}));
                let refusing = method == "browser.navigate";
                let message = if refusing {
                    json!({"id":BROWSER_ID,"ok":false,"error":{"code":"unavailable","message":"The drawing Mac is offline"}})
                } else {
                    json!({"id":BROWSER_ID,"ok":true,"result":{"url":url}})
                };
                peer.get_mut().write_all(format!("{message}\n").as_bytes()).await.unwrap();
                let result = call.await.unwrap();
                if refusing {
                    assert!(matches!(result, Err(TransportError::Server { code, message }) if code == "unavailable" && message == "The drawing Mac is offline"));
                } else {
                    assert_eq!(located(result.unwrap()).unwrap(), url);
                }
            }, async {
                Timer::after(Duration::from_secs(1)).await;
                panic!("browser.call stalled");
            }));
        }
    }

    #[cfg(all(feature = "viewer", unix))]
    #[test]
    fn a_look_at_a_page_names_its_board_and_tells_only_an_address_that_loaded() {
        use std::{io::{BufRead as _, Write as _}, os::unix::{fs::PermissionsExt as _, net::UnixListener}};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("easl.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
        let refusal = |code: &str| json!({"ok":false,"error":{"code":code,"message":"no"}});
        let found = json!({"ok":true,"result":{"value":"changed"}});
        const URL: &str = "https://example.com/now?code=1";
        let at = |loaded: bool| json!({"ok":true,"result":{"url":URL,"loaded":loaded,"popups":loaded}});
        // What the host answers, and what is made of it.
        for (answers, want) in [
            (vec![at(true), found.clone()], Ok((Some(URL), Some("changed"), Some(true)))),
            (vec![at(false), found.clone()], Ok((None, Some("changed"), Some(false)))),
            // An app from before this one says neither.
            (vec![json!({"ok":true,"result":{"url":URL}}), found], Ok((None, Some("changed"), None))),
            (vec![at(true), Value::Null], Ok((Some(URL), None, Some(true)))),
            // A host from before this one knows no boards here, and is asked nothing that another's tile could answer.
            (vec![refusal("invalid_params")], Ok((None, None, None))),
            (vec![refusal("unavailable")], Err("unavailable")),
            (vec![refusal("conflict")], Err("conflict")),
        ] {
            let listener = listener.try_clone().unwrap();
            let host = std::thread::spawn(move || {
                let mut peer = std::io::BufReader::new(listener.accept().unwrap().0);
                peer.get_ref().set_read_timeout(Some(Duration::from_secs(20))).unwrap();
                for mut answer in answers {
                    let mut line = String::new();
                    peer.read_line(&mut line).unwrap();
                    let request: Value = serde_json::from_str(&line).unwrap();
                    assert_eq!((&request["params"]["board"], &request["params"]["opening"]), (&json!("brd_live"), &json!("opn_1")));
                    if !answer.is_null() {
                        answer["id"] = request["id"].clone();
                        peer.get_mut().write_all(format!("{answer}\n").as_bytes()).unwrap();
                    }
                }
                assert_eq!(peer.read_line(&mut String::new()).unwrap(), 0, "the connection outlives the look");
            });
            let link = Link::Socket(socket.clone());
            match (smol::block_on(browser_look(&link, "brd_live", Some("opn_1"), "obj_page", "left()")), want) {
                (Ok(seen), Ok(want)) => assert_eq!((seen.url.as_deref(), seen.left.as_deref(), seen.opened), want),
                (Err(TransportError::Server { code, .. }), Err(want)) => assert_eq!(code, want),
                (got, _) => panic!("{got:?}"),
            }
            host.join().unwrap();
        }
    }

    #[test]
    fn an_answer_that_none_of_reaches_the_wire_is_unsent_not_unconfirmed() {
        const BOARD: &str = "brd_live";
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let shutdown = client.try_clone().unwrap();
        let mut peer = BufReader::new(Async::new(listener.accept().unwrap().0).unwrap());
        let client = Async::new(client).unwrap();
        let (updates, scenes) = smol::channel::bounded(4);
        let (answers, requests) = answer_channel();
        smol::block_on(future::or(
            async {
                let worker = smol::spawn(async move {
                    follow_stream(
                        client,
                        Follows::Board {
                            board: BOARD,
                            #[cfg(feature = "viewer")]
                            observe_opening: None,
                        },
                        &updates,
                        requests,
                        RPC_TIMEOUT,
                        "",
                    )
                    .await
                });
                let snapshot = json!({
                    "board": BOARD, "root": "/fixture", "revision": 5, "objects": [{
                        "id": "obj_a", "type": "question", "rev": 3, "z": 1,
                        "frame": {"x": 0, "y": 0, "w": 460, "h": 244},
                        "props": {"question": "Ship it?", "status": "open",
                                  "options": [{"id": "now", "label": "Ship now"}]}
                    }]
                });
                let mut line = String::new();
                for (id, result) in [(SUBSCRIBE_ID, json!({})), (REQUEST_ID, snapshot)] {
                    line.clear();
                    peer.read_line(&mut line).await.unwrap();
                    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["id"], id);
                    let reply = json!({"id": id, "ok": true, "result": result});
                    peer.get_mut()
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .unwrap();
                }
                let BoardUpdate::Sample(scene) = scenes.recv().await.unwrap() else {
                    panic!("expected a board snapshot");
                };
                assert_eq!(scene.asks[0].id, "obj_a");

                // Shut down the sender, not the peer's read side: the first write must fail
                // while the link can still read. No EOF can win the race with submission.
                shutdown.shutdown(Shutdown::Write).unwrap();
                let attempt = answers
                    .submit(Answer {
                        ask: "obj_a".into(),
                        rev: 3,
                        option: Some("now".into()),
                        note: None,
                        confidence: None,
                        epoch: scene.epoch,
                    }, crate::QuestionStep { viewer: "vw_a".into(), step: 1 })
                    .await;
                assert!(
                    matches!(attempt, Err(TransportError::Unsent)),
                    "{attempt:?}"
                );
                assert!(matches!(
                    worker.await,
                    Err(TransportError::Io {
                        action: "object.update",
                        ..
                    })
                ));
                assert_eq!(peer.read(&mut [0]).await.unwrap(), 0);
            },
            async {
                Timer::after(Duration::from_secs(3)).await;
                panic!("live transport did not complete the scripted exchange");
            },
        ));
    }
}
