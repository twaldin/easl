use crate::model::{BoardSnapshot, Scene, parse_object};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{
    borrow::Cow,
    error::Error,
    fmt, fs,
    io::{self, BufRead, BufReader},
    path::Path,
    process::ExitStatus,
};

const REQUEST_ID: &str = "easl-viewer-board";
const MAX_REPLY_BYTES: usize = 32 * 1024 * 1024;
const READ_LIMIT: u64 = MAX_REPLY_BYTES as u64 + 1;

#[path = "live.rs"]
mod live;
#[path = "relay.rs"]
mod relay;
pub use live::{Follower, follow_board};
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

#[derive(Debug)]
pub enum BoardUpdate {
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
            return Err(TransportError::InvalidReply(
                "unexpected events.subscribe reply id",
            ));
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
