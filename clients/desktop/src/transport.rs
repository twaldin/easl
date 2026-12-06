use crate::model::{BoardSnapshot, parse_object};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{
    error::Error,
    fmt, fs,
    io::{self, BufRead, BufReader},
    path::Path,
};

const REQUEST_ID: &str = "easl-viewer-board";
const MAX_REPLY_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug)]
pub enum TransportError {
    Io {
        action: &'static str,
        source: io::Error,
    },
    Json(serde_json::Error),
    InvalidSocket,
    UnsupportedSocket,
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
                f.write_str("board.get requires an absolute, private Unix socket path")
            }
            Self::UnsupportedSocket => f.write_str(
                "local Unix sockets are unsupported on this platform; use a captured reply",
            ),
            Self::InvalidReply(reason) => write!(f, "invalid board.get reply: {reason}"),
            Self::ReplyTooLarge => write!(f, "board.get reply exceeds {MAX_REPLY_BYTES} bytes"),
            Self::WrongId(received) => write!(
                f,
                "expected board.get reply id {REQUEST_ID:?}, got {received:?}"
            ),
            Self::WrongBoard { expected, received } => {
                write!(f, "requested board {expected:?}, got {received:?}")
            }
            Self::Server { code, message } => write!(f, "board.get failed ({code}): {message}"),
        }
    }
}

impl Error for TransportError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Json(source) => Some(source),
            _ => None,
        }
    }
}

fn io_error(action: &'static str) -> impl FnOnce(io::Error) -> TransportError {
    move |source| TransportError::Io { action, source }
}

#[derive(Deserialize)]
struct Reply<'a> {
    id: String,
    ok: bool,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    #[serde(borrow)]
    error: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct ServerError {
    code: String,
    message: String,
}

pub fn decode_reply(reader: impl BufRead, board: &str) -> Result<BoardSnapshot, TransportError> {
    let mut line = Vec::new();
    reader
        .take(MAX_REPLY_BYTES as u64 + 1)
        .read_until(b'\n', &mut line)
        .map_err(io_error("read board.get reply"))?;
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
    let Reply {
        id,
        ok,
        result,
        error,
    } = parse_object(&line).map_err(TransportError::Json)?;
    if id != REQUEST_ID {
        return Err(TransportError::WrongId(id));
    }
    match (ok, result, error) {
        (true, Some(result), None) => {
            let snapshot: BoardSnapshot =
                parse_object(result.get().as_bytes()).map_err(TransportError::Json)?;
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

#[cfg(unix)]
pub fn read_board(socket: &Path, board: &str) -> Result<BoardSnapshot, TransportError> {
    use serde::Serialize;
    use std::{
        io::Write,
        os::unix::{
            fs::{FileTypeExt, PermissionsExt},
            net::UnixStream,
        },
        time::Duration,
    };

    #[derive(Serialize)]
    struct Request<'a> {
        id: &'static str,
        method: &'static str,
        params: Params<'a>,
    }

    #[derive(Serialize)]
    struct Params<'a> {
        board: &'a str,
    }

    if !socket.is_absolute() {
        return Err(TransportError::InvalidSocket);
    }
    let metadata = fs::symlink_metadata(socket).map_err(io_error("inspect board.get socket"))?;
    if !metadata.file_type().is_socket() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(TransportError::InvalidSocket);
    }

    let mut stream =
        UnixStream::connect(socket).map_err(io_error("connect to board.get socket"))?;
    let timeout = Some(Duration::from_secs(5));
    stream
        .set_read_timeout(timeout)
        .map_err(io_error("set board.get read timeout"))?;
    stream
        .set_write_timeout(timeout)
        .map_err(io_error("set board.get write timeout"))?;
    let request = Request {
        id: REQUEST_ID,
        method: "board.get",
        params: Params { board },
    };
    let mut line = serde_json::to_vec(&request).map_err(TransportError::Json)?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .map_err(io_error("send board.get request"))?;
    decode_reply(BufReader::new(stream), board)
}

#[cfg(not(unix))]
pub fn read_board(_socket: &Path, _board: &str) -> Result<BoardSnapshot, TransportError> {
    Err(TransportError::UnsupportedSocket)
}
