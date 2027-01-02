use crate::model::{BoardObject, BoardSnapshot, DrawingColor, DrawingStyle, Fill, Frame, Scene, parse_object};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::{Map, Value, value::RawValue};
use smol::channel::{Receiver, Sender};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
    error::Error,
    fmt, fs,
    io::{self, BufRead, BufReader},
    num::NonZeroU64,
    ops::RangeInclusive,
    path::Path,
    process::ExitStatus,
    sync::Arc,
};

const REQUEST_ID: &str = "easl-viewer-board";
const ANSWER_ID: &str = "easl-viewer-answer";
const EDIT_ID: &str = "easl-viewer-edit";
const NOTE_ID: &str = "easl-viewer-note";
const SEEN_ID: &str = "easl-viewer-seen";
const MAX_REPLY_BYTES: usize = 32 * 1024 * 1024;
const READ_LIMIT: u64 = MAX_REPLY_BYTES as u64 + 1;

#[path = "live.rs"]
mod live;
#[cfg(feature = "viewer")]
#[path = "browser_surface.rs"]
pub mod browser_surface;
#[cfg(feature = "viewer")]
#[path = "preview.rs"]
mod preview;
#[cfg(feature = "viewer")]
pub use preview::{
    CODE_WINDOW, ChangesRequest, CodePreview, CodeRequest, DiffNavigation, ImagePreview, Media, PreviewError,
    board_scene, changes_preview, code_preview, expand_tabs, is_tile_preview, image_original, FileLines, NoteExcerpt, note_excerpts, image_preview, media, media_file, note_preview, tile_render_preview,
    api_call, copy_host_file, MAX_IMAGE_BYTES, MAX_NOTE_IMAGE_BYTES, note_bitmap, note_bitmap_size,
    FollowPlace, follow_history, reaim_follow_file,
};
#[path = "relay.rs"]
mod relay;
#[cfg(feature = "viewer")]
#[path = "client_link.rs"]
pub mod client_link;
#[cfg(feature = "viewer")]
#[path = "host_ports.rs"]
pub mod host_ports;
#[cfg(feature = "viewer")]
#[path = "language_server.rs"]
mod language_server;
#[cfg(feature = "viewer")]
#[path = "work_feed.rs"]
mod work_feed;
#[cfg(feature = "viewer")]
pub use work_feed::{WorkAct, WorkAction, WorkFeed, WorkItem, WorkProgress, WorkSection, WorkState, WorkUpdate, follow_work, run_host_command};
#[cfg(feature = "viewer")]
pub use language_server::{
    file_url, Answer as CodeAnswer, Callable, Calls, CodeHost, Declared, LanguageServer, NamedSymbol, Place, Position, Question, ServerConfig, Symbol, Trouble,
};
#[cfg(all(test, feature = "viewer"))]
pub(crate) use language_server::answer as code_answer;
#[cfg(unix)]
pub use live::{authenticate_peer, open_socket as open_local_socket, probe_local_socket};
pub use live::{CodeLocation, Follower, Host, PromptLink, SeenReport, follow_board, spawn_prompt, write_edits};
#[cfg(feature = "viewer")]
pub use live::{AttentionLifecycle, follow_board_attention};
#[cfg(feature = "viewer")]
pub use live::{BrowserCommand, PageLook, browser_call, browser_look};
pub use relay::Relay;
#[cfg(feature = "viewer")]
pub use relay::HostFile;
#[cfg(all(target_os = "linux", feature = "viewer"))]
pub use relay::{LinuxProcessGroup, RunningRelay as LinuxSshProbe, spawn_group_leader};
#[cfg(all(windows, feature = "viewer"))]
pub use relay::JobProcess;

/// How the viewer reaches the host's API.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Link {
    /// The host's own private socket.
    #[cfg(unix)]
    Socket(std::path::PathBuf),
    /// A process whose stdin and stdout are the host's socket, such as
    /// `ssh <host> nc -U [-N] <socket>`.
    Relay(Relay),
}

impl Link {
    /// Whether the host runs on this machine, so that its boards' files are here. Windows reaches
    /// its own host through a relay.
    #[cfg(feature = "viewer")]
    pub fn on_this_machine(&self) -> bool {
        match self {
            #[cfg(unix)]
            Self::Socket(_) => true,
            #[cfg(windows)]
            Self::Relay(relay) => relay.local_socket().is_some(),
            #[cfg(not(windows))]
            Self::Relay(_) => false,
        }
    }
}

/// Which board a [`Follower`] link follows as it starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardTarget {
    /// The first board the host lists as open.
    Discover,
    /// Connected to the host, with no board selected.
    HostOnly,
    /// A board the user named (`--board`). It shows closed, and takes answers from a host that
    /// does not name its openings, as a link that follows one board always has.
    Explicit(String),
    /// A board the host listed as open.
    Listed(OpenBoard),
}

/// A board open on the host, as `board.list` names it: neither archived nor another host's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenBoard {
    pub id: String,
    /// The host's title for it, else the last part of its root, else its ID.
    pub title: String,
    /// The folder on the host, when supplied by the host.
    pub root: Option<String>,
    /// How many objects it holds, if the host says.
    pub objects: Option<u64>,
}

/// A board the host has saved and not opened, as `board.list` names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedBoard {
    pub id: String,
    pub title: String,
    /// The host's own spelling of the board's folder: what `board.open` takes to open it.
    pub root: String,
    pub objects: Option<u64>,
}

/// What `board.list` has for the board switcher.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HostBoards {
    /// In the host's order.
    pub open: Vec<OpenBoard>,
    /// Most recently saved first.
    pub closed: Vec<ClosedBoard>,
}

/// A board that a folder opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    pub board: OpenBoard,
    /// The worktree that the folder is in, if that is not the repository's main checkout, where its
    /// board is.
    pub worktree: Option<Worktree>,
    /// The group that the board has for that worktree's branch.
    pub region: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Worktree {
    pub path: String,
    /// None on a detached HEAD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

impl Worktree {
    /// Its folder's name, which stays when its branch does not.
    pub fn name(&self) -> &str {
        self.path.trim_end_matches('/').rsplit('/').next().unwrap_or(&self.path)
    }
}

/// A note whole, as `object.get` reads it: `board.get` lists only the start of a long note.
#[derive(Debug, PartialEq, Eq)]
pub struct NoteText {
    pub id: String,
    pub rev: u64,
    /// Empty without a title.
    pub title: String,
    pub markdown: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ClipboardObject {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub rev: u64,
    pub frame: Frame,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub props: Map<String, Value>,
    #[serde(skip)]
    pub wire_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PasteObject {
    #[serde(skip)]
    pub source: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub frame: Frame,
    pub props: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(skip)]
    pub selected: bool,
}

/// A canvas edit or replay, composed in the opening named by [`Scene::epoch`].
#[derive(Debug)]
pub struct Edit {
    pub epoch: u64,
    pub viewer: String,
    pub step: u64,
    pub action: EditAction,
}

/// The revision of a done terminal or the exact attention raise the user saw, or both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    /// Local attempt identity, never sent on the wire.
    pub attempt: u64,
    pub id: String,
    pub rev: Option<u64>,
    /// The marker's exact `raisedAt` stamp, if the user saw a raise.
    pub marker: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeRef {
    pub name: String,
    pub sha: Option<String>,
}

/// An app attached to a board that draws browser tiles, also for the others.
#[cfg(feature = "viewer")]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Drawer {
    /// What a tile's `drawingMachine` names.
    pub identity: String,
    /// The app's connection, which is another one once it was away.
    pub client: String,
    /// Its machine's name.
    pub host: String,
}

/// What a user sets of a changes tile, of a call graph, or of a browser tile.
#[derive(Clone, Debug, PartialEq)]
pub enum ReviewChange {
    /// The files marked as viewed, each with what its diff was then.
    Viewed(BTreeMap<String, String>),
    /// The commit, branch or tag to compare with.
    Base(String),
    /// The nodes of a call graph that show one level more than the others.
    Expanded(Vec<String>),
    /// Whose cookies and logins a page has: a name, or the ones that all tiles without one share.
    Profile(Option<String>),
    /// Whether a page is loaded again when the files behind it change.
    Reload(bool),
    /// The `drawingMachine` that draws a page from now on, and where the page goes on there.
    Draws { machine: serde_json::Value, url: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum EditAction {
    Frame {
        id: String,
        /// The one that the object has to have still, if it matters.
        rev: Option<u64>,
        frame: Frame,
        /// Where it was. Only what differs from that is written: someone else can have changed the rest meanwhile.
        from: Frame,
    },
    CreateTerminal {
        frame: Frame,
        /// Absent, the host picks the directory.
        cwd: Option<String>,
    },
    /// A terminal whose login shell runs `command`, an argument list, before it prompts.
    RunTerminal {
        frame: Frame,
        title: String,
        command: Vec<String>,
        /// Absent, the host picks the directory.
        cwd: Option<String>,
    },
    CreateBrowser {
        frame: Frame,
        url: String,
        /// The `drawingMachine` that runs its page. Absent, the host picks one.
        drawer: Option<serde_json::Value>,
    },
    CreateChanges {
        frame: Frame,
        base: String,
        /// The checkout that it reviews, if not the board's own.
        root: Option<String>,
    },
    CreateCode {
        frame: Frame,
        path: String,
        range: Option<RangeInclusive<usize>>,
        reference: Option<CodeRef>,
        require_location: bool,
    },
    /// A new note at `frame`, without a title if `title` is empty.
    CreateNote {
        frame: Frame,
        title: String,
        markdown: String,
    },
    CreateDrawing {
        frame: Frame,
        drawing: Drawing,
        style: DrawingStyle,
    },
    /// A note's title and text, each only if it changed: an empty title removes it.
    Note {
        id: String,
        rev: u64,
        title: Option<String>,
        markdown: Option<String>,
    },
    /// A group's title, a shape's text or an arrow's label, as `prop` names it, `title`, `text` or
    /// `label`: an empty one removes it. A text's own box follows it to `frame`.
    Label {
        id: String,
        rev: u64,
        frame: Option<Frame>,
        prop: &'static str,
        text: String,
    },
    /// The binding of an arrow's `end`, `from` or `to`.
    Aim {
        id: String,
        rev: u64,
        end: &'static str,
        to: ArrowEndpoint,
    },
    FollowFiles {
        id: String,
        rev: u64,
        enabled: bool,
    },
    Review {
        id: String,
        rev: u64,
        change: ReviewChange,
    },
    Delete {
        id: String,
    },
    Batch {
        rev: u64,
        edit: BatchEdit,
    },
    /// Each tuple is an object ID, the revision it was seen at, and its new z.
    Restack(Vec<(String, u64, i64)>),
    Undo,
    Redo,
    /// The board's latest change, whoever made it, on a host that keeps them ([`Scene::shared_undo`]).
    Latest(LatestChange),
}

/// Which change of the board to take back, or with `redo` to make again.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct LatestChange {
    #[serde(skip)]
    pub redo: bool,
    /// One made after this board revision.
    pub after: u64,
    /// One made by this board revision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    /// The terminals that may end with it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ends: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Drawing {
    Rect,
    Ellipse,
    Text(String),
    Stroke(Arc<[[f64; 2]]>),
    Arrow {
        from: ArrowEndpoint,
        to: ArrowEndpoint,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ArrowEndpoint {
    Object { object: String },
    Point { point: [f64; 2] },
}

/// A gesture at one board revision, including any group members the host moves or refits.
#[derive(Clone, Debug, PartialEq)]
pub enum BatchEdit {
    Move { ids: Vec<String>, dx: f64, dy: f64 },
    Arrange { moves: Vec<(String, [f64; 2])> },
    Delete { ids: Vec<String> },
    Group { members: Vec<String> },
    Paste { objects: Vec<PasteObject>, notice: String, group: Option<String> },
    Restyle { changes: Vec<(String, u64, DrawingChange)> },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DrawingChange {
    Color(DrawingColor),
    Fill(Fill),
    /// A tile's content zoom, in thousandths.
    Zoom(u32),
    /// A text shape's size, in thousandths, and its frame, which grows with it.
    TextSize(u32, Frame),
}

#[derive(Debug, PartialEq)]
pub enum EditOutcome {
    Updated,
    /// The ID of the object the host created.
    Created(String),
    /// `first` is the frame nearest the top left corner of `bounds`, which has all of them.
    Pasted { ids: Vec<String>, bounds: Frame, first: Frame },
    Deleted,
    Restacked { disconnected: bool },
    Replayed {
        step: Option<u64>,
        pushed: bool,
        retired: bool,
        kept: bool,
    },
    /// What [`EditAction::Latest`] did, or None without such a change.
    Latest(Option<LatestReplay>),
}

#[derive(Debug, PartialEq)]
pub struct LatestReplay {
    /// The board's revision when the change was made.
    pub at: u64,
    /// What the change did, `moved 3 notes`, and who made it, if not this window.
    pub did: String,
    pub by: Option<String>,
    /// How many of its objects stay as they are.
    pub kept: usize,
    /// The terminals that it would end, which nobody agreed to: nothing was replayed.
    pub ends: Vec<String>,
}

#[derive(Debug)]
pub enum BoardUpdate {
    /// A saved board the host could not restore, reported before discovery's selection.
    RestoreRefused {
        root: String,
        message: String,
    },
    /// The board the link follows from now on, before anything of it: the one discovery picked,
    /// or one [`Host::switch`] asked for. None: the host has no open board.
    Selected(Option<OpenBoard>),
    /// The host refused to list its boards as the link started: it follows none, but stays up
    /// for [`Host::list`] and [`Host::switch`].
    DiscoveryFailed(TransportError),
    Sample(Scene),
    /// A background subscription consumes the listing without building a drawable scene.
    #[cfg(feature = "viewer")]
    AttentionSample(BoardSnapshot),
    Revalidated,
    Closed,
    Unavailable(TransportError),
    #[cfg(feature = "viewer")]
    BrowserDrawers {
        board: String,
        drawers: Vec<Drawer>,
    },
    /// A code location verdict, after the board sample from any requested refresh.
    CodeLocation {
        epoch: u64,
        request: u64,
        result: Result<CodeLocation, TransportError>,
    },
    /// An edit's verdict, after any authoritative board update needed to use it.
    Edited {
        epoch: u64,
        result: Result<EditOutcome, TransportError>,
    },
    /// The host has not answered the link for a while, or now has.
    Late(bool),
    /// The link failed. A [`Follower`] link's last update.
    Ended(TransportError),
    /// IDs-only composer outcomes for this viewer. Applied even while the board is closed.
    ComposerReceipts(Vec<ComposerReceipt>),
}

/// An IDs-only `composer.submitted` or `composer.returned` outcome.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ComposerReceipt {
    #[serde(default)]
    pub event: String,
    pub viewer: String,
    pub terminal: String,
    pub ids: Vec<String>,
}

#[derive(Debug)]
pub enum TransportError {
    Io {
        action: &'static str,
        source: io::Error,
    },
    Json(serde_json::Error),
    InvalidSocket,
    InvalidBoard,
    InvalidReply(&'static str),
    ReplyTooLarge,
    WrongId(String),
    WrongBoard {
        expected: String,
        received: String,
    },
    Server {
        code: String,
        message: String,
    },
    /// A request that never reached the wire.
    Unsent,
    /// The link failed after a write went to the wire but before confirmation:
    /// the host may or may not have applied it.
    Unconfirmed,
    /// The host confirmed at least one write in the stacking step before it stopped.
    PartialRestack {
        source: Box<TransportError>,
        disconnected: bool,
    },
    /// An answer names neither an option nor a note.
    EmptyAnswer,
    /// The host does not name the opening needed to scope this answer or edit.
    Unscoped,
    /// The host reads by ID alone and could not prove this note's board was the only one open.
    AmbiguousNote,
    /// The link failed while a relay process carried it.
    RelayEnded {
        source: Box<TransportError>,
        /// The relay's failing exit status, if it exited by itself.
        exit: Option<ExitStatus>,
        /// The last line the relay wrote to stderr.
        said: Option<String>,
    },
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { action, source }
                if matches!(
                    source.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                write!(f, "{action}: timed out")
            }
            Self::Io { action, source } => write!(f, "{action}: {source}"),
            Self::Json(source) => write!(f, "invalid board.get JSON: {source}"),
            Self::InvalidSocket => {
                f.write_str("live board requires an absolute, private Unix socket owned and served by the current user")
            }
            Self::InvalidBoard => f.write_str("live board id cannot be empty"),
            Self::InvalidReply(reason) => write!(f, "invalid board.get reply: {reason}"),
            Self::ReplyTooLarge => write!(f, "board.get reply exceeds {MAX_REPLY_BYTES} bytes"),
            Self::WrongId(received) => write!(
                f,
                "expected board.get reply id {REQUEST_ID:?}, got {received:?}"
            ),
            Self::WrongBoard { expected, received } => {
                write!(f, "requested board {expected:?}, got {received:?}")
            }
            Self::Server { code, message } => {
                write!(f, "host rejected request ({code}): {message}")
            }
            Self::Unsent => f.write_str("not connected to the host: the answer was not sent"),
            Self::Unscoped => f.write_str(
                "this host cannot keep an answer to the board it was composed on: it was not sent",
            ),
            Self::Unconfirmed => f.write_str(
                "the link ended before the host confirmed the answer, which it may have applied",
            ),
            Self::PartialRestack { source, .. } => match source.as_ref() {
                Self::Unconfirmed => f.write_str(
                    "Connection lost during stacking. Some objects moved; the last write is unconfirmed.",
                ),
                Self::Unsent => f.write_str("Stacking stopped after moving some objects."),
                error => write!(f, "Stacking stopped after moving some objects: {error}"),
            },
            Self::EmptyAnswer => f.write_str("an answer needs an option or a note"),
            Self::AmbiguousNote => f.write_str(
                "this host can safely read the whole note only while its board is the only one open",
            ),
            Self::RelayEnded { source, exit, said } => {
                write!(f, "{source}")?;
                if let Some(exit) = exit {
                    write!(f, "; relay {exit}")?;
                }
                if let Some(said) = said {
                    write!(f, "; relay said: {said}")?;
                }
                Ok(())
            }
        }
    }
}

impl Error for TransportError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Json(source) => Some(source),
            Self::RelayEnded { source, .. } | Self::PartialRestack { source, .. } => {
                Some(source.as_ref())
            }
            _ => None,
        }
    }
}

fn io_error(action: &'static str) -> impl FnOnce(io::Error) -> TransportError {
    move |source| TransportError::Io { action, source }
}

#[derive(Deserialize)]
struct Reply<'a> {
    #[serde(borrow)]
    id: WireString<'a>,
    ok: bool,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    #[serde(borrow)]
    error: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct WireString<'a>(#[serde(borrow)] Cow<'a, str>);

#[derive(Deserialize)]
struct ServerError {
    code: String,
    message: String,
}

fn check_line(line: &[u8]) -> Result<(), TransportError> {
    if line.len() > MAX_REPLY_BYTES {
        return Err(TransportError::ReplyTooLarge);
    }
    if !line.ends_with(b"\n") {
        return Err(TransportError::InvalidReply(if line.is_empty() {
            "no reply received"
        } else {
            "unterminated NDJSON line"
        }));
    }
    Ok(())
}

impl<'a> Reply<'a> {
    fn rpc_result(self, expected_id: &str) -> Result<&'a RawValue, TransportError> {
        if self.id.0 != expected_id {
            if expected_id == REQUEST_ID {
                return Err(TransportError::WrongId(self.id.0.into_owned()));
            }
            return Err(TransportError::InvalidReply("unexpected reply id"));
        }
        match (self.ok, self.result, self.error) {
            (true, Some(result), None) => Ok(result),
            (false, None, Some(error)) => {
                let ServerError { code, message } =
                    parse_object(error.get().as_bytes()).map_err(TransportError::Json)?;
                Err(TransportError::Server { code, message })
            }
            _ => Err(TransportError::InvalidReply(
                "expected either a result or a server error",
            )),
        }
    }
}

/// The objects a link holds of its board, as the host's last reply to a cursor read left them: what
/// the next one's changes apply to.
struct Listing {
    cursor: String,
    objects: Vec<BoardObject>,
}

/// `decode_snapshot` of a reply to a cursor read. A reply that names what was `removed` lists only
/// what changed since `listing`, which makes it whole; `listing` is then what this one leaves.
fn decode_changes(
    reply: Reply<'_>,
    board: &str,
    listing: &mut Option<Listing>,
) -> Result<BoardSnapshot, TransportError> {
    #[derive(Deserialize)]
    struct Changes {
        cursor: Option<String>,
        removed: Option<Vec<String>>,
        /// The lines of the `avoid` arrows among `objects`, by their ids.
        #[serde(default)]
        routes: HashMap<String, Box<[[f64; 2]]>>,
    }

    let Changes { cursor, removed, mut routes } = match reply.result {
        Some(result) => parse_object(result.get().as_bytes()).map_err(TransportError::Json)?,
        None => Changes { cursor: None, removed: None, routes: HashMap::new() },
    };
    let mut snapshot = decode_snapshot(reply, board)?;
    if !routes.is_empty() {
        for object in &mut snapshot.objects {
            if let Some(path) = routes.remove(&object.id) {
                object.set_route(path);
            }
        }
    }
    if let Some(removed) = removed {
        let mut objects = listing
            .take()
            .ok_or(TransportError::InvalidReply("changes to a board never listed"))?
            .objects;
        let stale: HashSet<&str> = removed
            .iter()
            .map(String::as_str)
            .chain(snapshot.objects.iter().map(|object| object.id.as_str()))
            .collect();
        objects.retain(|object| !stale.contains(object.id.as_str()));
        objects.append(&mut snapshot.objects);
        // As the host orders the whole board.
        objects.sort_by(|a, b| a.z.total_cmp(&b.z).then_with(|| a.id.cmp(&b.id)));
        snapshot.objects = objects;
    }
    // The scene takes the snapshot's objects apart, and routes its arrows.
    *listing = cursor.map(|cursor| Listing { cursor, objects: snapshot.objects.clone() });
    Ok(snapshot)
}

fn decode_snapshot(reply: Reply<'_>, board: &str) -> Result<BoardSnapshot, TransportError> {
    let snapshot: BoardSnapshot = parse_object(reply.rpc_result(REQUEST_ID)?.get().as_bytes())
        .map_err(TransportError::Json)?;
    if snapshot.board != board {
        return Err(TransportError::WrongBoard {
            expected: board.to_owned(),
            received: snapshot.board,
        });
    }
    if !snapshot.has_distinct_ids() {
        return Err(TransportError::InvalidReply(
            "empty board or object id, or duplicate object id",
        ));
    }
    Ok(snapshot)
}

/// A user's answer to an open ask: what API v2 writes with `object.update` on the question,
/// `{"id", "rev", "props": {"status": "answered", "answer": {"option"?, "note"?}}}`, and, to a host
/// that names its openings of the board (easld), `board` and `opening` too, so that it applies only
/// to that board, and only while it is in the opening that the snapshot came from. The host stamps
/// `answer.at` and `answer.by`, which is the user when no `caller` is sent, as it is here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    /// The question's object ID.
    pub ask: String,
    /// The question's revision in the snapshot that showed it. If the question changed since, the
    /// host refuses with `conflict` rather than record an answer to something else.
    pub rev: u64,
    /// The picked option's ID.
    pub option: Option<String>,
    /// Free text, kept as given: the caller trims it and leaves out one that is empty.
    pub note: Option<String>,
    /// How sure the user is, in percent, for a question that asks.
    pub confidence: Option<u8>,
    /// The [`Scene::epoch`] of the snapshot that showed the question: the opening of the board that
    /// the answer was composed in. The link writes nothing once the board has closed since, even
    /// if it has reopened with a question of the same ID and revision, nor once it has switched to
    /// another board.
    pub epoch: u64,
}

/// An answer the host recorded.
#[derive(Debug, PartialEq, Eq)]
pub struct Answered {
    pub ask: String,
    /// The question's revision once answered.
    pub rev: u64,
}

/// What the user does with a question other than answer it: `object.update` with
/// `{"status": "cancelled"}` for an open one, or with `{"archived": true}` for a closed one, held
/// to the question's revision and its opening of the board as an [`Answer`] is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Closing {
    /// The question's object ID.
    pub ask: String,
    pub rev: u64,
    pub epoch: u64,
    /// Hides a closed question, rather than take back an open one.
    pub archive: bool,
}

/// The step of a viewer's own history that a write to a question is, so that the viewer can undo it:
/// the question is open again, and its asker does not get the answer that it has not read yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionStep {
    pub viewer: String,
    pub step: u64,
}

struct Submission {
    write: QuestionWrite,
    step: QuestionStep,
    reply: WriteReply<Answered>,
}

enum QuestionWrite {
    Answer(Answer),
    Close(Closing),
}

impl QuestionWrite {
    fn ask(&self) -> &str {
        match self {
            Self::Answer(answer) => &answer.ask,
            Self::Close(closing) => &closing.ask,
        }
    }

    fn epoch(&self) -> u64 {
        match self {
            Self::Answer(answer) => answer.epoch,
            Self::Close(closing) => closing.epoch,
        }
    }
}

/// A queued write resolves even if the worker is dropped before its verdict.
struct WriteReply<T> {
    reply: Option<Sender<Result<T, TransportError>>>,
    written: bool,
}

impl<T> WriteReply<T> {
    fn channel() -> (Self, Receiver<Result<T, TransportError>>) {
        let (reply, outcome) = smol::channel::bounded(1);
        (
            Self {
                reply: Some(reply),
                written: false,
            },
            outcome,
        )
    }

    fn resolve(&mut self, outcome: Result<T, TransportError>) {
        if let Some(reply) = self.reply.take() {
            // The reply holds one outcome, and this is its only one, so it is never full.
            let _ = reply.try_send(outcome);
        }
    }
}

impl<T> Drop for WriteReply<T> {
    fn drop(&mut self) {
        self.resolve(Err(if self.written {
            TransportError::Unconfirmed
        } else {
            TransportError::Unsent
        }));
    }
}

/// Sends answers over the link whose worker holds the matching [`AnswerRequests`]: through the
/// same connection that follows the board, so over a relay no second process starts.
#[derive(Clone, Debug)]
pub struct Answers(Sender<Submission>);

/// The worker's end of [`Answers`]. [`follow_board`] answers from it in order, between the host's
/// messages.
pub struct AnswerRequests(Receiver<Submission>);

impl Drop for AnswerRequests {
    /// The link is done: the answers still queued for it were never written, and say so now,
    /// rather than wait in a queue that a surviving [`Answers`] keeps open.
    fn drop(&mut self) {
        self.0.close();
        while self.0.try_recv().is_ok() {}
    }
}

/// A pair for one link. Dropping every [`Answers`] only stops new answers. Every answer submitted
/// is queued at once, with none left waiting for room, so that each one queued when its opening
/// of the board ends resolves as unsent at once. The viewer has at most one answer on its way per
/// open ask.
pub fn answer_channel() -> (Answers, AnswerRequests) {
    let (send, receive) = smol::channel::unbounded();
    (Answers(send), AnswerRequests(receive))
}

impl Answers {
    /// Answers an ask, resolving once the host replies. A host refusal is a
    /// [`TransportError::Server`]: `invalid_params` for a question that is no longer open (its
    /// message names whether it is answered, cancelled, or expired), `conflict` for one edited
    /// since `answer.rev`, `not_found` for one deleted, `too_large` for one the host could not
    /// send back. [`TransportError::Unsent`] means nothing reached the board: the link was down,
    /// ended before the answer's turn, failed before any of the request went out, or found that
    /// the board had closed since the answer's [`Answer::epoch`], or that the link had switched
    /// boards, before the answer went or before the host's refusal of it came.
    /// [`TransportError::Unscoped`] means nothing went either. [`TransportError::Unconfirmed`]
    /// means the link failed once some of the request was written. The future does no blocking
    /// work, so a caller may await it on its UI thread.
    pub async fn submit(&self, answer: Answer, step: QuestionStep) -> Result<Answered, TransportError> {
        if answer.option.is_none() && answer.note.is_none() {
            return Err(TransportError::EmptyAnswer);
        }
        self.write(QuestionWrite::Answer(answer), step).await
    }

    /// Dismisses or archives a question, with the outcomes that [`Self::submit`] has.
    pub async fn close(&self, closing: Closing, step: QuestionStep) -> Result<Answered, TransportError> {
        self.write(QuestionWrite::Close(closing), step).await
    }

    async fn write(&self, write: QuestionWrite, step: QuestionStep) -> Result<Answered, TransportError> {
        let (reply, outcome) = WriteReply::channel();
        let submission = Submission { write, step, reply };
        // Queued at once. A refused submission is dropped, and so resolves as unsent.
        let _ = self.0.send(submission).await;
        outcome.recv().await.unwrap_or(Err(TransportError::Unsent))
    }
}

/// The `object.update` line for `write`; to the board and its opening `scope` and as the viewer's
/// `step`, if the host named the opening.
fn answer_request(
    write: &QuestionWrite, step: &QuestionStep, scope: Option<(&str, &str)>,
) -> Result<Vec<u8>, TransportError> {
    #[derive(Serialize)]
    struct Request<'a> {
        id: &'a str,
        method: &'a str,
        params: Params<'a>,
    }

    #[derive(Serialize)]
    struct Params<'a> {
        id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        board: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        opening: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        viewer: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        step: Option<u64>,
        rev: u64,
        props: Props<'a>,
    }

    #[derive(Serialize)]
    struct Props<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        answer: Option<Body<'a>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        archived: Option<bool>,
    }

    #[derive(Serialize)]
    struct Body<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        option: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    }

    let (rev, props) = match write {
        QuestionWrite::Answer(answer) => (answer.rev, Props {
            status: Some("answered"),
            answer: Some(Body {
                option: answer.option.as_deref(),
                note: answer.note.as_deref(),
                confidence: answer.confidence.map(|sure| f64::from(sure) / 100.),
            }),
            archived: None,
        }),
        QuestionWrite::Close(closing) => (closing.rev, Props {
            status: (!closing.archive).then_some("cancelled"),
            answer: None,
            archived: closing.archive.then_some(true),
        }),
    };

    let mut line = serde_json::to_vec(&Request {
        id: ANSWER_ID,
        method: "object.update",
        params: Params {
            id: write.ask(),
            board: scope.map(|(board, _)| board),
            opening: scope.map(|(_, opening)| opening),
            viewer: scope.map(|_| step.viewer.as_str()),
            step: scope.map(|_| step.step),
            rev,
            props,
        },
    })
    .map_err(TransportError::Json)?;
    line.push(b'\n');
    Ok(line)
}

fn seen_request(seen: &Seen, scope: Option<(&str, &str)>) -> Result<Vec<u8>, TransportError> {
    #[derive(Serialize)]
    struct Params<'a> {
        id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        board: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        opening: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        rev: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        marker: Option<MarkerGuard<'a>>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct MarkerGuard<'a> {
        id: &'a str,
        raised_at: &'a str,
    }
    encode_rpc(
        SEEN_ID,
        "view.seen",
        &Params {
            id: &seen.id,
            board: scope.map(|(board, _)| board),
            opening: scope.map(|(_, opening)| opening),
            rev: seen.rev,
            marker: seen.marker.as_deref().map(|raised_at| MarkerGuard {
                id: &seen.id,
                raised_at,
            }),
        },
    )
}

fn decode_answered(reply: Reply<'_>, write: &QuestionWrite) -> Result<Answered, TransportError> {
    #[derive(Deserialize)]
    struct Updated {
        object: Object,
    }

    #[derive(Deserialize)]
    struct Object {
        id: String,
        rev: u64,
        props: Props,
    }

    #[derive(Deserialize)]
    struct Props {
        status: Option<String>,
        archived: Option<bool>,
    }

    let Updated { object } = parse_object(reply.rpc_result(ANSWER_ID)?.get().as_bytes())
        .map_err(TransportError::Json)?;
    if object.id != write.ask() {
        return Err(TransportError::InvalidReply(
            "object.update answered another object",
        ));
    }
    let status = object.props.status.as_deref();
    match write {
        QuestionWrite::Answer(_) if status != Some("answered") => {
            return Err(TransportError::InvalidReply("object.update left the question unanswered"));
        }
        QuestionWrite::Close(closing) if !closing.archive && status != Some("cancelled") => {
            return Err(TransportError::InvalidReply("object.update left the question open"));
        }
        QuestionWrite::Close(closing) if closing.archive && object.props.archived != Some(true) => {
            return Err(TransportError::InvalidReply("object.update left the question shown"));
        }
        _ => {}
    }
    Ok(Answered {
        ask: object.id,
        rev: object.rev,
    })
}

/// The `object.get` line, request `rpc`, that reads object `id` whole: of `board` alone, if given.
fn note_request(rpc: &str, id: &str, board: Option<&str>) -> Result<Vec<u8>, TransportError> {
    #[derive(Serialize)]
    struct Request<'a> {
        id: &'a str,
        method: &'static str,
        params: Params<'a>,
    }

    #[derive(Serialize)]
    struct Params<'a> {
        id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        board: Option<&'a str>,
    }

    let mut line = serde_json::to_vec(&Request {
        id: rpc,
        method: "object.get",
        params: Params { id, board },
    })
    .map_err(TransportError::Json)?;
    line.push(b'\n');
    Ok(line)
}

/// One NDJSON request line: `id`, `method`, and `params`, as easld reads them.
pub fn encode_rpc(
    id: &str,
    method: &str,
    params: &impl Serialize,
) -> Result<Vec<u8>, TransportError> {
    #[derive(Serialize)]
    struct Request<'a, T> {
        id: &'a str,
        method: &'a str,
        params: &'a T,
    }

    let mut line = serde_json::to_vec(&Request { id, method, params }).map_err(TransportError::Json)?;
    line.push(b'\n');
    Ok(line)
}

/// Note `id` whole from the reply to `object.get` request `rpc`. The host's refusal, or an object
/// that is not that note, is the read's own failure, inside, and the link goes on; a reply it
/// cannot read ends it.
fn decode_note(
    reply: Reply<'_>,
    rpc: &str,
    id: &str,
) -> Result<Result<NoteText, TransportError>, TransportError> {
    #[derive(Deserialize)]
    struct Read<'a> {
        #[serde(borrow)]
        object: Object<'a>,
    }

    #[derive(Deserialize)]
    struct Object<'a> {
        #[serde(borrow)]
        id: WireString<'a>,
        #[serde(rename = "type", borrow)]
        kind: WireString<'a>,
        rev: u64,
        #[serde(default, borrow)]
        props: Props<'a>,
    }

    #[derive(Default, Deserialize)]
    struct Props<'a> {
        #[serde(borrow)]
        title: Option<&'a RawValue>,
        #[serde(borrow)]
        markdown: Option<&'a RawValue>,
    }

    let result = match reply.rpc_result(rpc) {
        Ok(result) => result,
        Err(refused @ TransportError::Server { .. }) => return Ok(Err(refused)),
        Err(error) => return Err(error),
    };
    let Read { object } = parse_object(result.get().as_bytes()).map_err(TransportError::Json)?;
    if object.id.0 != id || object.kind.0 != "note" {
        return Ok(Err(TransportError::InvalidReply(
            "object.get read another object than the note",
        )));
    }
    // As in a snapshot, a prop that is not text is no text.
    let text = |value: Option<&RawValue>| {
        value
            .and_then(|value| serde_json::from_str::<String>(value.get()).ok())
            .unwrap_or_default()
    };
    Ok(Ok(NoteText {
        id: object.id.0.into_owned(),
        rev: object.rev,
        title: text(object.props.title),
        markdown: text(object.props.markdown),
    }))
}

fn decode_clipboard_object(
    reply: Reply<'_>,
    id: &str,
    rev: u64,
) -> Result<Result<ClipboardObject, TransportError>, TransportError> {
    #[derive(Deserialize)]
    struct Read<'a> {
        #[serde(borrow)]
        object: &'a RawValue,
    }

    let result = match reply.rpc_result(NOTE_ID) {
        Ok(result) => result,
        Err(refused @ TransportError::Server { .. }) => return Ok(Err(refused)),
        Err(error) => return Err(error),
    };
    let Read { object } = parse_object(result.get().as_bytes()).map_err(TransportError::Json)?;
    let mut object: ClipboardObject = parse_object(object.get().as_bytes()).map_err(TransportError::Json)?;
    object.wire_bytes = result.get().len();
    if object.id != id {
        return Ok(Err(TransportError::InvalidReply("object.get read the wrong object")));
    }
    if object.rev != rev {
        return Ok(Err(TransportError::Server {
            code: "conflict".into(),
            message: "An object changed while it was being copied. Copy again.".into(),
        }));
    }
    Ok(Ok(object))
}

fn edit_request(
    edit: &Edit,
    board: &str,
    opening: &str,
) -> Result<(&'static str, Vec<u8>), TransportError> {
    #[derive(Serialize)]
    struct Request<P> {
        id: &'static str,
        method: &'static str,
        params: P,
    }

    #[derive(Serialize)]
    struct Replay<'a> {
        board: &'a str,
        viewer: &'a str,
        step: u64,
    }

    #[derive(Serialize)]
    struct Latest<'a> {
        board: &'a str,
        viewer: &'a str,
        #[serde(flatten)]
        change: &'a LatestChange,
    }

    #[derive(Serialize)]
    struct Move<'a> {
        #[serde(flatten)]
        replay: Replay<'a>,
        id: &'a str,
        opening: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        rev: Option<u64>,
        frame: Place,
        overlap: &'static str,
    }

    #[derive(Serialize)]
    struct Place {
        #[serde(skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        w: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        h: Option<f64>,
    }

    #[derive(Serialize)]
    struct Create<'a, P> {
        #[serde(flatten)]
        replay: Replay<'a>,
        opening: &'a str,
        #[serde(rename = "type")]
        kind: &'static str,
        props: P,
        frame: &'a Frame,
        #[serde(rename = "requireLocation", skip_serializing_if = "Option::is_none")]
        require_location: Option<bool>,
    }

    #[derive(Serialize)]
    #[serde(untagged)]
    enum DrawingProps<'a> {
        Filled {
            kind: &'static str,
            #[serde(skip_serializing_if = "Option::is_none")]
            fill: Option<Fill>,
        },
        Text {
            kind: &'static str,
            text: &'a str,
        },
        Stroke {
            kind: &'static str,
            points: &'a [[f64; 2]],
        },
        Arrow {
            from: &'a ArrowEndpoint,
            to: &'a ArrowEndpoint,
            route: &'static str,
        },
    }

    #[derive(Serialize)]
    struct StyledDrawing<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        color: Option<Cow<'a, str>>,
        #[serde(flatten)]
        drawing: DrawingProps<'a>,
    }

    #[derive(Serialize)]
    struct Write<'a, P> {
        #[serde(flatten)]
        replay: Replay<'a>,
        id: &'a str,
        opening: &'a str,
        rev: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        frame: Option<Frame>,
        props: P,
    }

    /// A note's props: a title of None is null, which removes it.
    #[derive(Serialize)]
    struct Text<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<Option<&'a str>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        markdown: Option<&'a str>,
    }

    #[derive(Serialize)]
    struct Delete<'a> {
        #[serde(flatten)]
        replay: Replay<'a>,
        id: &'a str,
        opening: &'a str,
    }

    #[derive(Serialize)]
    struct Batch<'a> {
        #[serde(flatten)]
        replay: Replay<'a>,
        opening: &'a str,
        rev: u64,
        ops: &'a [BatchOp<'a>],
    }

    #[derive(Serialize)]
    struct RestyleBatch<'a> {
        board: &'a str,
        ops: &'a [BatchOp<'a>],
    }

    #[derive(Serialize)]
    #[serde(untagged)]
    enum StyleProp<'a> {
        Color { color: Option<Cow<'a, str>> },
        Fill { fill: Option<Fill> },
        Zoom { zoom: Option<f64> },
        TextSize {
            #[serde(rename = "textSize")]
            text_size: Option<f64>,
        },
    }

    #[derive(Serialize)]
    #[serde(tag = "method", content = "params")]
    enum BatchOp<'a> {
        #[serde(rename = "layout.translate")]
        Move { ids: &'a [String], dx: f64, dy: f64 },
        #[serde(rename = "object.delete")]
        Delete { id: &'a str },
        #[serde(rename = "object.create")]
        Group {
            #[serde(rename = "type")]
            kind: &'static str,
            props: GroupProps<'a>,
        },
        #[serde(rename = "object.create")]
        Paste(&'a PasteObject),
        #[serde(rename = "object.update")]
        Restyle {
            id: &'a str,
            opening: &'a str,
            rev: u64,
            props: StyleProp<'a>,
            #[serde(skip_serializing_if = "Option::is_none")]
            frame: Option<&'a Frame>,
        },
    }

    #[derive(Serialize)]
    struct GroupProps<'a> {
        title: &'static str,
        members: &'a [String],
    }
    fn encode<P: Serialize>(method: &'static str, params: P) -> serde_json::Result<Vec<u8>> {
        serde_json::to_vec(&Request {
            id: EDIT_ID,
            method,
            params,
        })
    }

    fn color_value(color: DrawingColor) -> Option<Cow<'static, str>> {
        match color {
            DrawingColor::Hex(rgb) => Some(Cow::Owned(format!("#{:06x}", rgb & 0xffffff))),
            _ => color.name().map(Cow::Borrowed),
        }
    }

    fn titled(title: &str) -> Option<&str> {
        (!title.is_empty()).then_some(title)
    }

    let params = Replay {
        board,
        viewer: &edit.viewer,
        step: edit.step,
    };
    let method = match edit.action {
        EditAction::Frame { .. } | EditAction::Note { .. } | EditAction::Label { .. }
        | EditAction::Aim { .. } | EditAction::FollowFiles { .. } | EditAction::Review { .. } => "object.update",
        EditAction::CreateNote { .. }
        | EditAction::CreateDrawing { .. }
        | EditAction::CreateBrowser { .. }
        | EditAction::CreateChanges { .. }
        | EditAction::CreateCode { .. }
        | EditAction::RunTerminal { .. }
        | EditAction::CreateTerminal { .. } => "object.create",
        EditAction::Delete { .. } => "object.delete",
        EditAction::Batch { .. } => "object.batch",
        EditAction::Restack(_) => unreachable!("restacking writes each layer separately"),
        EditAction::Undo | EditAction::Latest(LatestChange { redo: false, .. }) => "board.undo",
        EditAction::Redo | EditAction::Latest(LatestChange { redo: true, .. }) => "board.redo",
    };
    let mut line = match &edit.action {
        EditAction::Frame { id, rev, frame, from } => encode(
            method,
            Move {
                replay: params,
                id,
                opening,
                rev: *rev,
                frame: Place {
                    x: (frame.x != from.x).then_some(frame.x),
                    y: (frame.y != from.y).then_some(frame.y),
                    w: (frame.w != from.w).then_some(frame.w),
                    h: (frame.h != from.h).then_some(frame.h),
                },
                overlap: "allow",
            },
        ),
        EditAction::CreateTerminal { frame, cwd } => encode(
            method,
            Create {
                replay: params,
                opening,
                kind: "terminal",
                props: BTreeMap::from_iter(cwd.as_ref().map(|cwd| ("cwd", cwd))),
                frame,
                require_location: None,
            },
        ),
        EditAction::RunTerminal { frame, title, command, cwd } => {
            let mut props = serde_json::json!({"title": title, "command": command});
            if let Some(cwd) = cwd {
                props["cwd"] = cwd.as_str().into();
            }
            encode(method, Create { replay: params, opening, kind: "terminal", props, frame, require_location: None })
        }
        EditAction::CreateBrowser { frame, url, drawer } => {
            let mut props = serde_json::json!({"url": url});
            if let Some(drawer) = drawer {
                props["drawingMachine"] = drawer.clone();
            }
            encode(method, Create { replay: params, opening, kind: "browser", props, frame, require_location: None })
        }
        EditAction::CreateChanges { frame, base, root } => {
            let mut props = serde_json::json!({
                "base": base,
                "title": if base == "HEAD" { "Changes" } else { "Branch Changes" },
            });
            if let Some(root) = root {
                props["root"] = root.as_str().into();
            }
            encode(method, Create { replay: params, opening, kind: "changes", props, frame, require_location: None })
        }
        EditAction::CreateCode {
            frame,
            path,
            range,
            reference,
            require_location,
        } => {
            let mut props = serde_json::json!({"path": path});
            if let Some(range) = range {
                props["range"] = serde_json::json!({"start": range.start(), "end": range.end()});
            }
            if let Some(reference) = reference {
                props["ref"] = serde_json::json!(reference.name);
                if let Some(sha) = &reference.sha {
                    props["refSha"] = serde_json::json!(sha);
                }
            }
            encode(
                method,
                Create {
                    replay: params,
                    opening,
                    kind: "code",
                    props,
                    frame,
                    require_location: require_location.then_some(true),
                },
            )
        }
        EditAction::CreateNote {
            frame,
            title,
            markdown,
        } => encode(
            method,
            Create {
                replay: params,
                opening,
                kind: "note",
                props: Text {
                    title: titled(title).map(Some),
                    markdown: Some(markdown),
                },
                frame,
                require_location: None,
            },
        ),
        EditAction::CreateDrawing { frame, drawing, style } => {
            let (kind, props) = match drawing {
                Drawing::Rect | Drawing::Ellipse => (
                    "shape",
                    DrawingProps::Filled {
                        kind: if matches!(drawing, Drawing::Rect) { "rect" } else { "ellipse" },
                        fill: (style.fill != Fill::None).then_some(style.fill),
                    },
                ),
                Drawing::Text(text) => (
                    "shape",
                    DrawingProps::Text {
                        kind: "text",
                        text,
                    },
                ),
                Drawing::Stroke(points) => (
                    "shape",
                    DrawingProps::Stroke {
                        kind: "ink",
                        points,
                    },
                ),
                Drawing::Arrow { from, to } => (
                    "arrow",
                    DrawingProps::Arrow {
                        from,
                        to,
                        route: "straight",
                    },
                ),
            };
            encode(
                method,
                Create {
                    replay: params,
                    opening,
                    kind,
                    props: StyledDrawing {
                        color: color_value(style.color),
                        drawing: props,
                    },
                    frame,
                    require_location: None,
                },
            )
        }
        EditAction::Note {
            id,
            rev,
            title,
            markdown,
        } => encode(
            method,
            Write {
                replay: params,
                id,
                opening,
                rev: *rev,
                frame: None,
                props: Text {
                    title: title.as_deref().map(titled),
                    markdown: markdown.as_deref(),
                },
            },
        ),
        EditAction::Label {
            id,
            rev,
            frame,
            prop,
            text,
        } => encode(
            method,
            Write {
                replay: params,
                id,
                opening,
                rev: *rev,
                frame: *frame,
                // Without a label, an arrow shows its relation: an empty one shows nothing.
                props: HashMap::from([(*prop, if *prop == "label" { Some(&**text) } else { titled(text) })]),
            },
        ),
        EditAction::Aim { id, rev, end, to } => encode(
            method,
            Write {
                replay: params,
                id,
                opening,
                rev: *rev,
                frame: None,
                props: HashMap::from([(*end, to)]),
            },
        ),
        EditAction::FollowFiles { id, rev, enabled } => encode(
            method,
            Write {
                replay: params,
                id,
                opening,
                rev: *rev,
                frame: None,
                props: serde_json::json!({"follow": enabled}),
            },
        ),
        EditAction::Review { id, rev, change } => encode(
            method,
            Write {
                replay: params,
                id,
                opening,
                rev: *rev,
                frame: None,
                props: match change {
                    // Null takes the prop away.
                    ReviewChange::Viewed(viewed) => serde_json::json!({"viewed": (!viewed.is_empty()).then_some(viewed)}),
                    ReviewChange::Base(base) => serde_json::json!({"base": base}),
                    ReviewChange::Expanded(nodes) => serde_json::json!({"expanded": nodes}),
                    ReviewChange::Profile(name) => serde_json::json!({"profile": name}),
                    ReviewChange::Reload(on) => serde_json::json!({"reloadOnChange": on.then_some(true)}),
                    ReviewChange::Draws { machine, url } => serde_json::json!({"drawingMachine": machine, "url": url}),
                },
            },
        ),
        EditAction::Delete { id } => encode(
            method,
            Delete {
                replay: params,
                id,
                opening,
            },
        ),
        EditAction::Batch { rev, edit } => {
            let send = |ops: &[BatchOp<'_>]| {
                encode(
                    method,
                    Batch {
                        replay: params,
                        opening,
                        rev: *rev,
                        ops,
                    },
                )
            };
            match edit {
                BatchEdit::Move { ids, dx, dy } => send(&[BatchOp::Move {
                    ids,
                    dx: *dx,
                    dy: *dy,
                }]),
                BatchEdit::Arrange { moves } => {
                    let ops: Vec<_> = moves.iter().map(|(id, [dx, dy])| BatchOp::Move {
                        ids: std::slice::from_ref(id),
                        dx: *dx,
                        dy: *dy,
                    }).collect();
                    send(&ops)
                }
                BatchEdit::Delete { ids } => {
                    let ops: Vec<_> = ids.iter().map(|id| BatchOp::Delete { id }).collect();
                    send(&ops)
                }
                BatchEdit::Group { members } => send(&[BatchOp::Group {
                    kind: "group",
                    props: GroupProps {
                        title: "Group",
                        members,
                    },
                }]),
                BatchEdit::Paste { objects, .. } => {
                    // Old hosts infer object-reference mode and reject the explicit option.
                    let ops: Vec<_> = objects.iter().map(BatchOp::Paste).collect();
                    send(&ops)
                }
                BatchEdit::Restyle { changes } => {
                    // 100% is the host's default, which it keeps by leaving the prop out.
                    let level = |thousandths: u32| (thousandths != 1000).then(|| f64::from(thousandths) / 1000.);
                    // The host's viewer-scoped batch accepts no object.update ops.
                    let ops: Vec<_> = changes.iter().map(|(id, rev, change)| {
                        BatchOp::Restyle {
                            id,
                            opening,
                            rev: *rev,
                            props: match *change {
                                DrawingChange::Color(color) => StyleProp::Color { color: color_value(color) },
                                DrawingChange::Fill(fill) => StyleProp::Fill {
                                    fill: (fill != Fill::None).then_some(fill),
                                },
                                DrawingChange::Zoom(zoom) => StyleProp::Zoom { zoom: level(zoom) },
                                DrawingChange::TextSize(size, _) => StyleProp::TextSize { text_size: level(size) },
                            },
                            frame: match change {
                                DrawingChange::TextSize(_, frame) => Some(frame),
                                _ => None,
                            },
                        }
                    }).collect();
                    encode(method, RestyleBatch { board, ops: &ops })
                }
            }
        }
        EditAction::Restack(_) => unreachable!("restacking writes each layer separately"),
        EditAction::Undo | EditAction::Redo => encode(method, params),
        EditAction::Latest(change) => encode(method, Latest { board, viewer: &edit.viewer, change }),
    }
    .map_err(TransportError::Json)?;
    if line.len() >= MAX_REPLY_BYTES && matches!(&edit.action, EditAction::Batch { edit: BatchEdit::Paste { .. }, .. }) {
        return Err(TransportError::Server {
            code: "too_large".into(),
            message: "The objects are too large to create together.".into(),
        });
    }
    line.push(b'\n');
    Ok((method, line))
}

fn stack_request(
    edit: &Edit,
    board: &str,
    opening: &str,
    (id, rev, z): &(String, u64, i64),
) -> Result<Vec<u8>, TransportError> {
    #[derive(Serialize)]
    struct Stack<'a> {
        board: &'a str,
        opening: &'a str,
        viewer: &'a str,
        step: u64,
        id: &'a str,
        rev: u64,
        z: i64,
    }
    encode_rpc(EDIT_ID, "object.update", &Stack {
        board,
        opening,
        viewer: &edit.viewer,
        step: edit.step,
        id,
        rev: *rev,
        z: *z,
    })
}

fn decode_stack(reply: Reply<'_>, (id, rev, z): &(String, u64, i64)) -> Result<(), TransportError> {
    #[derive(Deserialize)]
    struct Stacked<'a> {
        #[serde(borrow)]
        object: Layer<'a>,
    }
    #[derive(Deserialize)]
    struct Layer<'a> {
        #[serde(borrow)]
        id: WireString<'a>,
        rev: u64,
        z: f64,
    }
    let Stacked { object } = parse_object(reply.rpc_result(EDIT_ID)?.get().as_bytes())
        .map_err(TransportError::Json)?;
    if object.id.0 != id.as_str() || object.rev <= *rev || object.z != *z as f64 {
        return Err(TransportError::InvalidReply("object.update did not acknowledge the new layer"));
    }
    Ok(())
}

// These objects only acknowledge a write; they are never installed in the scene.
#[derive(Deserialize)]
struct EditObject<'a> {
    #[serde(borrow)]
    id: WireString<'a>,
    rev: NonZeroU64,
    frame: Frame,
}

fn paste_error(error: TransportError, edit: &Edit) -> TransportError {
    let EditAction::Batch { edit: BatchEdit::Paste { objects, .. }, .. } = &edit.action else {
        return error;
    };
    let TransportError::Server { code, mut message } = error else { return error };
    let labelled = message.strip_prefix("op ").and_then(|text| text.split_once(" (object.create): "));
    let reason = labelled.map_or(message.as_str(), |(_, reason)| reason);
    if code == "invalid_params" && matches!(reason, "a scoped batch can only create groups"
        | "object.batch on the Mac host does not accept opening, viewer, step, or rev")
    {
        message = "Canvas paste and duplicate need a newer board host.".into();
    } else if let Some((slot, reason)) = labelled
        && let Ok(slot) = slot.parse::<usize>()
        && let Some(object) = objects.get(slot)
    {
        let short = |text: &str| text.lines().next().unwrap_or("").chars()
            .filter(|ch| !ch.is_control()).take(72).collect::<String>();
        let title = object.props.get("title").and_then(Value::as_str).map(short).filter(|title| !title.is_empty());
        let label = title.map_or_else(|| format!("{} {}", object.kind, short(&object.source)),
            |title| format!("{} \"{title}\"", object.kind));
        message = format!("Could not create {label}: {reason}");
    }
    TransportError::Server { code, message }
}

fn decode_edit(reply: Reply<'_>, edit: &Edit) -> Result<EditOutcome, TransportError> {
    fn written(result: &[u8]) -> Result<EditObject<'_>, TransportError> {
        #[derive(Deserialize)]
        struct Written<'a> {
            #[serde(borrow)]
            object: &'a RawValue,
        }

        let reply: Written<'_> = parse_object(result).map_err(TransportError::Json)?;
        parse_object(reply.object.get().as_bytes()).map_err(TransportError::Json)
    }

    let result = reply.rpc_result(EDIT_ID).map_err(|error| paste_error(error, edit))?.get().as_bytes();
    match &edit.action {
        EditAction::Frame { id, .. }
        | EditAction::Note { id, .. }
        | EditAction::Label { id, .. }
        | EditAction::Aim { id, .. }
        | EditAction::FollowFiles { id, .. }
        | EditAction::Review { id, .. } => {
            let rev = match &edit.action {
                EditAction::Frame { rev, .. } => rev.unwrap_or_default(),
                EditAction::Note { rev, .. } | EditAction::Label { rev, .. } | EditAction::Aim { rev, .. }
                | EditAction::FollowFiles { rev, .. } | EditAction::Review { rev, .. } => *rev,
                _ => unreachable!("matched above"),
            };
            let object = written(result)?;
            if object.id.0 != id.as_str() || object.rev.get() < rev {
                return Err(TransportError::InvalidReply(
                    "object.update acknowledged the wrong object or revision",
                ));
            }
            return Ok(EditOutcome::Updated);
        }
        EditAction::CreateNote { .. }
        | EditAction::CreateDrawing { .. }
        | EditAction::CreateBrowser { .. }
        | EditAction::CreateChanges { .. }
        | EditAction::CreateCode { .. }
        | EditAction::RunTerminal { .. }
        | EditAction::CreateTerminal { .. } => {
            let object = written(result)?;
            if object.id.0.is_empty() {
                return Err(TransportError::InvalidReply(
                    "object.create acknowledged an object without an id",
                ));
            }
            return Ok(EditOutcome::Created(object.id.0.into_owned()));
        }
        EditAction::Delete { .. } => {
            parse_object::<IgnoredAny>(result).map_err(TransportError::Json)?;
            return Ok(EditOutcome::Deleted);
        }
        EditAction::Batch { rev, edit } => {
            #[derive(Deserialize)]
            struct Applied<'a> {
                revision: u64,
                #[serde(borrow)]
                results: Vec<&'a RawValue>,
            }
            #[derive(Deserialize)]
            struct Translated {
                frames: HashMap<String, Frame>,
            }
            let applied: Applied<'_> = parse_object(result).map_err(TransportError::Json)?;
            let expected = match edit {
                BatchEdit::Delete { ids } => ids.len(),
                BatchEdit::Arrange { moves } => moves.len(),
                BatchEdit::Paste { objects, .. } => objects.len(),
                BatchEdit::Restyle { changes } => changes.len(),
                _ => 1,
            };
            if applied.revision < *rev || applied.results.len() != expected {
                return Err(TransportError::InvalidReply("inconsistent viewer batch"));
            }
            return match edit {
                BatchEdit::Move { ids, .. } => {
                    let translated: Translated = parse_object(applied.results[0].get().as_bytes())
                        .map_err(TransportError::Json)?;
                    if translated.frames.len() != ids.len()
                        || !ids.iter().all(|id| translated.frames.contains_key(id))
                    {
                        return Err(TransportError::InvalidReply(
                            "layout.translate acknowledged the wrong objects",
                        ));
                    }
                    Ok(EditOutcome::Updated)
                }
                BatchEdit::Arrange { moves } => {
                    for ((id, _), result) in moves.iter().zip(applied.results) {
                        let translated: Translated = parse_object(result.get().as_bytes())
                            .map_err(TransportError::Json)?;
                        if translated.frames.len() != 1 || !translated.frames.contains_key(id) {
                            return Err(TransportError::InvalidReply(
                                "layout.translate acknowledged the wrong objects",
                            ));
                        }
                    }
                    Ok(EditOutcome::Updated)
                }
                BatchEdit::Restyle { changes } => {
                    for ((id, rev, _), result) in changes.iter().zip(applied.results) {
                        let object = written(result.get().as_bytes())?;
                        if object.id.0 != id.as_str() || object.rev.get() < *rev {
                            return Err(TransportError::InvalidReply(
                                "object.update acknowledged the wrong object or revision",
                            ));
                        }
                    }
                    Ok(EditOutcome::Updated)
                }
                BatchEdit::Delete { .. } => {
                    for result in applied.results {
                        parse_object::<IgnoredAny>(result.get().as_bytes())
                            .map_err(TransportError::Json)?;
                    }
                    Ok(EditOutcome::Deleted)
                }
                BatchEdit::Group { .. } => {
                    let object = written(applied.results[0].get().as_bytes())?;
                    if object.id.0.is_empty() {
                        return Err(TransportError::InvalidReply(
                            "object.batch acknowledged a group without an id",
                        ));
                    }
                    Ok(EditOutcome::Created(object.id.0.into_owned()))
                }
                BatchEdit::Paste { objects, .. } => {
                    let mut all = HashSet::with_capacity(objects.len());
                    let mut ids = Vec::new();
                    let mut bounds: Option<Frame> = None;
                    let mut first: Option<Frame> = None;
                    for (entry, raw) in objects.iter().zip(applied.results) {
                        let object = written(raw.get().as_bytes())?;
                        if object.id.0.is_empty() || !all.insert(object.id.0.clone()) {
                            return Err(TransportError::InvalidReply("object.batch returned invalid pasted IDs"));
                        }
                        let frame = object.frame;
                        bounds = Some(bounds.map_or(frame, |a| {
                            let (x, y) = (a.x.min(frame.x), a.y.min(frame.y));
                            Frame { x, y, w: (a.x + a.w).max(frame.x + frame.w) - x,
                                h: (a.y + a.h).max(frame.y + frame.h) - y }
                        }));
                        // A group's own corner may be as empty as the corner of them all.
                        if entry.kind != "group" && first.is_none_or(|first| frame.x + frame.y < first.x + first.y) {
                            first = Some(frame);
                        }
                        if entry.selected {
                            ids.push(object.id.0.into_owned());
                        }
                    }
                    let Some(bounds) = bounds else {
                        return Err(TransportError::InvalidReply("object.batch returned no pasted objects"));
                    };
                    Ok(EditOutcome::Pasted { ids, bounds, first: first.unwrap_or(bounds) })
                }
            };
        }
        EditAction::Restack(_) => unreachable!("restacking checks each layer separately"),
        EditAction::Latest(change) => {
            #[derive(Deserialize)]
            struct Replayed<'a> {
                at: Option<NonZeroU64>,
                #[serde(default)]
                did: String,
                by: Option<String>,
                #[serde(borrow)]
                kept: Vec<WireString<'a>>,
                #[serde(borrow, default)]
                ends: Vec<WireString<'a>>,
            }
            let Replayed { at, did, by, kept, ends } = parse_object(result).map_err(TransportError::Json)?;
            let within = |at: &NonZeroU64| at.get() > change.after && change.until.is_none_or(|until| at.get() <= until);
            if at.as_ref().is_some_and(|at| !within(at)) {
                return Err(TransportError::InvalidReply("the host replayed another change than was asked for"));
            }
            return Ok(EditOutcome::Latest(at.map(|at| LatestReplay {
                at: at.get(), did, by, kept: kept.len(), ends: ends.into_iter().map(|id| id.0.into_owned()).collect(),
            })));
        }
        EditAction::Undo | EditAction::Redo => {}
    }

    fn replay_step<'de, D: serde::Deserializer<'de>>(
        de: D,
    ) -> Result<Option<NonZeroU64>, D::Error> {
        NonZeroU64::deserialize(de).map(Some)
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Replayed<'a> {
        #[serde(default, deserialize_with = "replay_step")]
        step: Option<NonZeroU64>,
        pushed: bool,
        #[serde(default)]
        retired: bool,
        #[serde(borrow)]
        changed: Vec<&'a RawValue>,
        #[serde(borrow)]
        deleted: Vec<WireString<'a>>,
        #[serde(borrow)]
        kept: Vec<WireString<'a>>,
    }

    let replay: Replayed<'_> = parse_object(result).map_err(TransportError::Json)?;
    let step = replay.step.map(NonZeroU64::get);
    let kept = !replay.kept.is_empty();
    let inactive = replay.retired || step.is_none();
    if step.is_some_and(|step| {
        step > edit.step
            || ((matches!(edit.action, EditAction::Redo) || replay.retired) && step != edit.step)
    }) || (replay.retired && step.is_none())
        || (inactive
            && (replay.pushed || kept || !replay.changed.is_empty() || !replay.deleted.is_empty()))
        || replay
            .deleted
            .iter()
            .chain(&replay.kept)
            .any(|id| id.0.is_empty())
    {
        return Err(TransportError::InvalidReply("inconsistent viewer replay"));
    }
    for object in replay.changed {
        let object: EditObject<'_> =
            parse_object(object.get().as_bytes()).map_err(TransportError::Json)?;
        if object.id.0.is_empty() {
            return Err(TransportError::InvalidReply(
                "viewer replay has an empty object id",
            ));
        }
    }
    Ok(EditOutcome::Replayed {
        step,
        pushed: replay.pushed,
        retired: replay.retired,
        kept,
    })
}

pub fn decode_reply(reader: impl BufRead, board: &str) -> Result<BoardSnapshot, TransportError> {
    let mut line = Vec::new();
    reader
        .take(READ_LIMIT)
        .read_until(b'\n', &mut line)
        .map_err(io_error("read board.get reply"))?;
    check_line(&line)?;
    let reply = parse_object(&line).map_err(TransportError::Json)?;
    decode_snapshot(reply, board)
}

pub fn read_reply(path: &Path, board: &str) -> Result<BoardSnapshot, TransportError> {
    let open_error = io_error("open captured board.get reply");
    if !fs::metadata(path).map_err(open_error)?.is_file() {
        return Err(TransportError::InvalidReply(
            "capture is not a regular file",
        ));
    }
    let file = fs::File::open(path).map_err(io_error("open captured board.get reply"))?;
    let mut reader = BufReader::new(file);
    let snapshot = decode_reply(&mut reader, board)?;
    if !reader
        .fill_buf()
        .map_err(io_error("read captured board.get reply"))?
        .is_empty()
    {
        return Err(TransportError::InvalidReply(
            "extra data after the reply line",
        ));
    }
    Ok(snapshot)
}

#[cfg(test)]
mod paste_tests {
    use super::*;
    use serde_json::json;

    fn paste() -> Edit {
        let frame = Frame { x: 0., y: 0., w: 70., h: 50. };
        Edit {
            epoch: 2,
            viewer: "v_paste".into(),
            step: 3,
            action: EditAction::Batch {
                rev: 4,
                edit: BatchEdit::Paste {
                    objects: vec![
                        PasteObject { source: "obj_note".into(), kind: "note".into(), frame,
                            props: json!({"markdown": "$0", "title": "Project notes"}).as_object().unwrap().clone(),
                            parent: None, group: None, selected: false },
                        PasteObject { source: "obj_group".into(), kind: "group".into(), frame,
                            props: json!({"members": ["$0"]}).as_object().unwrap().clone(),
                            parent: None, group: None, selected: true },
                    ],
                    notice: "Pasted objects.".into(),
                    group: None,
                },
            },
        }
    }

    #[test]
    fn canvas_paste_sends_one_older_host_compatible_scoped_batch() {
        let (method, line) = edit_request(&paste(), "brd_target", "open_current").unwrap();
        assert_eq!(method, "object.batch");
        let request: Value = serde_json::from_slice(&line).unwrap();
        let params = &request["params"];
        assert_eq!(params["board"], "brd_target");
        assert_eq!(params["opening"], "open_current");
        assert_eq!(params["viewer"], "v_paste");
        assert_eq!(params["step"], 3);
        assert_eq!(params["rev"], 4);
        assert!(params.get("objectRefs").is_none());
        let [note, group] = params["ops"].as_array().unwrap().as_slice() else { panic!("{params}") };
        assert_eq!(note["method"], "object.create");
        assert_eq!(note["params"]["props"]["markdown"], "$0");
        assert_eq!(group["method"], "object.create");
        assert_eq!(group["params"]["props"]["members"], json!(["$0"]));
        assert!(note["params"].get("source").is_none());
    }

    #[test]
    fn canvas_paste_refusal_names_the_source_object_or_explains_an_old_host() {
        for (message, expected) in [
            ("op 0 (object.create): invalid note", "Project notes"),
            ("op 1 (object.create): invalid group", "obj_group"),
            ("op 0 (object.create): a scoped batch can only create groups", "newer board host"),
        ] {
            let raw = json!({"id": EDIT_ID, "ok": false, "error": {"code": "invalid_params", "message": message}}).to_string();
            let Err(TransportError::Server { message, .. }) = decode_edit(parse_object(raw.as_bytes()).unwrap(), &paste())
                else { panic!("expected a server refusal") };
            assert!(message.contains(expected) && !message.starts_with("op "), "{message}");
        }
    }

    #[test]
    fn canvas_paste_acknowledges_the_root_selection_and_the_hosts_actual_bounds() {
        let raw = json!({"id": EDIT_ID, "ok": true, "result": {"revision": 5, "results": [
            {"object": {"id": "obj_note_new", "rev": 1, "frame": {"x": 10, "y": 30, "w": 60, "h": 50}}},
            {"object": {"id": "obj_group_new", "rev": 1, "frame": {"x": 4, "y": 8, "w": 95, "h": 80}}},
        ]}}).to_string();
        assert_eq!(
            decode_edit(parse_object(raw.as_bytes()).unwrap(), &paste()).unwrap(),
            EditOutcome::Pasted { ids: vec!["obj_group_new".into()], bounds: Frame { x: 4., y: 8., w: 95., h: 80. },
                first: Frame { x: 10., y: 30., w: 60., h: 50. } },
        );
    }

    #[test]
    fn a_paste_names_a_tile_near_the_corner_that_its_bounds_leave_empty() {
        let raw = json!({"id": EDIT_ID, "ok": true, "result": {"revision": 5, "results": [
            {"object": {"id": "obj_low", "rev": 1, "frame": {"x": 0, "y": 10_000, "w": 100, "h": 100}}},
            {"object": {"id": "obj_right", "rev": 1, "frame": {"x": 9_000, "y": 0, "w": 100, "h": 100}}},
        ]}}).to_string();
        let mut edit = paste();
        let EditAction::Batch { edit: BatchEdit::Paste { objects, .. }, .. } = &mut edit.action else { unreachable!() };
        objects[1].kind = "note".into();
        let Ok(EditOutcome::Pasted { bounds, first, .. }) = decode_edit(parse_object(raw.as_bytes()).unwrap(), &edit) else {
            panic!("the paste failed");
        };
        assert_eq!((bounds.x, bounds.y), (0., 0.));
        assert_eq!(first, Frame { x: 9_000., y: 0., w: 100., h: 100. });
    }
}

#[cfg(test)]
mod drawing_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_latest_change_of_the_board_is_asked_for_within_revisions_and_named_by_its_maker() {
        let ask = |change| {
            let edit = Edit { epoch: 2, viewer: "vw_window".into(), step: 3, action: EditAction::Latest(change) };
            let (method, line) = edit_request(&edit, "brd_one", "open_current").unwrap();
            let request: Value = serde_json::from_slice(&line).unwrap();
            assert_eq!(request["method"], method);
            (edit, method, request["params"].clone())
        };
        let (undo, method, params) = ask(LatestChange { redo: false, after: 4, until: None, ends: vec!["obj_term".into()] });
        assert_eq!((method, params), ("board.undo", json!({"board": "brd_one", "viewer": "vw_window", "after": 4, "ends": ["obj_term"]})));
        let (redo, method, params) = ask(LatestChange { redo: true, after: 0, until: Some(9), ends: Vec::new() });
        assert_eq!((method, params), ("board.redo", json!({"board": "brd_one", "viewer": "vw_window", "after": 0, "until": 9})));

        let decode = |edit: &Edit, result: Value| {
            let raw = json!({"id": EDIT_ID, "ok": true, "result": result}).to_string();
            decode_edit(parse_object(raw.as_bytes()).unwrap(), edit)
        };
        let reply = |more: Value| {
            let mut reply = json!({"changed": [], "deleted": [], "kept": ["obj_a"], "pushed": true});
            reply.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            reply
        };
        assert_eq!(decode(&undo, reply(json!({"at": 6, "did": "moved 3 notes", "by": "api"}))).unwrap(),
            EditOutcome::Latest(Some(LatestReplay { at: 6, did: "moved 3 notes".into(), by: Some("api".into()), kept: 1, ends: Vec::new() })));
        assert_eq!(decode(&redo, reply(json!({}))).unwrap(), EditOutcome::Latest(None));
        for (edit, at) in [(&undo, 4), (&redo, 10)] {
            assert!(decode(edit, reply(json!({"at": at, "did": "moved a note"}))).is_err(), "revision {at} was not asked for");
        }
    }

    #[test]
    fn restyle_batches_guard_every_object_and_only_patch_the_edited_prop() {
        let edit = Edit {
            epoch: 2,
            viewer: "v_drawing".into(),
            step: 3,
            action: EditAction::Batch {
                rev: 20,
                edit: BatchEdit::Restyle {
                    changes: vec![
                        ("obj_a".into(), 4, DrawingChange::Color(DrawingColor::Hex(0x00feaa))),
                        ("obj_b".into(), 5, DrawingChange::Color(DrawingColor::Default)),
                        ("obj_c".into(), 6, DrawingChange::Fill(Fill::Solid)),
                        ("obj_d".into(), 7, DrawingChange::Fill(Fill::None)),
                    ],
                },
            },
        };
        let (_, line) = edit_request(&edit, "brd_drawing", "open_current").unwrap();
        let request: Value = serde_json::from_slice(&line).unwrap();
        let op = |id, rev, props| json!({
            "method": "object.update",
            "params": {"id": id, "rev": rev, "opening": "open_current", "props": props}
        });
        assert_eq!(request, json!({
            "id": EDIT_ID, "method": "object.batch", "params": {
                "board": "brd_drawing",
                "ops": [
                    op("obj_a", 4, json!({"color": "#00feaa"})),
                    op("obj_b", 5, json!({"color": null})),
                    op("obj_c", 6, json!({"fill": "solid"})),
                    op("obj_d", 7, json!({"fill": null})),
                ]
            }
        }));
        let written = |id, rev| json!({
            "object": {"id": id, "rev": rev, "frame": {"x": 0, "y": 0, "w": 20, "h": 20}}
        });
        let mut reply = json!({"id": EDIT_ID, "ok": true, "result": {"revision": 21, "results": [
            written("obj_a", 5), written("obj_b", 6), written("obj_c", 7), written("obj_d", 8),
        ]}});
        let decode = |value: &Value| {
            decode_edit(parse_object(value.to_string().as_bytes()).unwrap(), &edit)
        };
        assert_eq!(decode(&reply).unwrap(), EditOutcome::Updated);
        reply["result"]["results"][2]["object"]["id"] = json!("obj_other");
        assert!(matches!(decode(&reply), Err(TransportError::InvalidReply(_))));
    }
}
