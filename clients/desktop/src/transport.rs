use crate::model::{BoardSnapshot, Scene, parse_object};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use smol::channel::{Receiver, Sender};
use std::{
    borrow::Cow,
    error::Error,
    fmt, fs,
    io::{self, BufRead, BufReader},
    path::Path,
    process::ExitStatus,
};

const REQUEST_ID: &str = "easl-viewer-board";
const ANSWER_ID: &str = "easl-viewer-answer";
const MAX_REPLY_BYTES: usize = 32 * 1024 * 1024;
const READ_LIMIT: u64 = MAX_REPLY_BYTES as u64 + 1;

#[path = "live.rs"]
mod live;
#[path = "relay.rs"]
mod relay;
pub use live::{Follower, Host, follow_board};
pub use relay::Relay;

/// How the viewer reaches the host's API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// The host's own private socket.
    #[cfg(unix)]
    Socket(std::path::PathBuf),
    /// A process whose stdin and stdout are the host's socket, such as
    /// `ssh <host> nc -U -N <socket>`.
    Relay(Relay),
}

/// Which board a [`Follower`] link follows as it starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardTarget {
    /// The first board the host lists as open.
    Discover,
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
    /// How many objects it holds, if the host says.
    pub objects: Option<u64>,
}

#[derive(Debug)]
pub enum BoardUpdate {
    /// The board the link follows from now on, before anything of it: the one discovery picked,
    /// or one [`Host::switch`] asked for. None: the host has no open board.
    Selected(Option<OpenBoard>),
    /// The host refused to list its boards as the link started: it follows none, but stays up
    /// for [`Host::list`] and [`Host::switch`].
    DiscoveryFailed(TransportError),
    Sample(Scene),
    Revalidated,
    Closed,
    Unavailable(TransportError),
    /// The link failed. A [`Follower`] link's last update.
    Ended(TransportError),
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
    /// An answer that was never sent: the link was not up, or ended before it reached the wire.
    Unsent,
    /// The link failed after an answer was sent, before the host replied: the host may or may not
    /// have applied it.
    Unconfirmed,
    /// An answer names neither an option nor a note.
    EmptyAnswer,
    /// An answer to a board picked from the host's listing, which never went: the host does not
    /// name its openings of the board, so nothing keeps the answer to the board it was composed
    /// on.
    Unscoped,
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
                f.write_str("live board requires an absolute, private Unix socket path")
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
            Self::EmptyAnswer => f.write_str("an answer needs an option or a note"),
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
            Self::RelayEnded { source, .. } => Some(source.as_ref()),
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

/// An answer on its way to the host, and whoever waits for the host's verdict on it. It resolves
/// exactly once: if it is dropped first, as never sent, or, once any of its request has gone to
/// the wire, as unconfirmed.
struct Submission {
    answer: Answer,
    reply: Option<Sender<Result<Answered, TransportError>>>,
    /// Some of its request has gone to the wire.
    written: bool,
}

impl Submission {
    fn resolve(&mut self, outcome: Result<Answered, TransportError>) {
        if let Some(reply) = self.reply.take() {
            // The reply holds one outcome, and this is its only one, so it is never full.
            let _ = reply.try_send(outcome);
        }
    }
}

impl Drop for Submission {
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
    pub async fn submit(&self, answer: Answer) -> Result<Answered, TransportError> {
        if answer.option.is_none() && answer.note.is_none() {
            return Err(TransportError::EmptyAnswer);
        }
        let (reply, outcome) = smol::channel::bounded(1);
        let submission = Submission {
            answer,
            reply: Some(reply),
            written: false,
        };
        // Queued at once. A refused submission is dropped, and so resolves as unsent.
        let _ = self.0.send(submission).await;
        outcome.recv().await.unwrap_or(Err(TransportError::Unsent))
    }
}

/// The `object.update` line that writes `answer`; to the board and its opening `scope`, if the host
/// named the opening.
fn answer_request(answer: &Answer, scope: Option<(&str, &str)>) -> Result<Vec<u8>, TransportError> {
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
        rev: u64,
        props: Props<'a>,
    }

    #[derive(Serialize)]
    struct Props<'a> {
        status: &'a str,
        answer: Body<'a>,
    }

    #[derive(Serialize)]
    struct Body<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        option: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<&'a str>,
    }

    let mut line = serde_json::to_vec(&Request {
        id: ANSWER_ID,
        method: "object.update",
        params: Params {
            id: &answer.ask,
            board: scope.map(|(board, _)| board),
            opening: scope.map(|(_, opening)| opening),
            rev: answer.rev,
            props: Props {
                status: "answered",
                answer: Body {
                    option: answer.option.as_deref(),
                    note: answer.note.as_deref(),
                },
            },
        },
    })
    .map_err(TransportError::Json)?;
    line.push(b'\n');
    Ok(line)
}

fn decode_answered(reply: Reply<'_>, ask: &str) -> Result<Answered, TransportError> {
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
    }

    let Updated { object } = parse_object(reply.rpc_result(ANSWER_ID)?.get().as_bytes())
        .map_err(TransportError::Json)?;
    if object.id != ask {
        return Err(TransportError::InvalidReply(
            "object.update answered another object",
        ));
    }
    if object.props.status.as_deref() != Some("answered") {
        return Err(TransportError::InvalidReply(
            "object.update left the question unanswered",
        ));
    }
    Ok(Answered {
        ask: object.id,
        rev: object.rev,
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
