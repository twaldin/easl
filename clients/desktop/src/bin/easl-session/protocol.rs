//! Wire protocol framing, session metadata, ownership verification, and multi-viewer size tracking.

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    io,
};

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;
pub const MAX_TERMINAL_DIM: u16 = 1000;

// Client -> Server frame tags
pub const TAG_STATUS_REQ: u8 = 0x01;
pub const TAG_GET_LABELS_REQ: u8 = 0x02;
pub const TAG_KILL_REQ: u8 = 0x03;
pub const TAG_ATTACH_REQ: u8 = 0x04;
pub const TAG_INPUT: u8 = 0x05;
pub const TAG_RESIZE: u8 = 0x06;
pub const TAG_DETACH: u8 = 0x07;
pub const TAG_CLAIM_SIZE: u8 = 0x08;

// Server -> Client frame tags
pub const TAG_ERROR: u8 = 0x80;
pub const TAG_STATUS_RESP: u8 = 0x81;
pub const TAG_LABELS_RESP: u8 = 0x82;
pub const TAG_KILLED_RESP: u8 = 0x83;
pub const TAG_ATTACH_READY: u8 = 0x84;
pub const TAG_OUTPUT: u8 = 0x85;
pub const TAG_SESSION_SIZE: u8 = 0x86;
pub const TAG_EXITED: u8 = 0x87;

/// Metadata written to `<ZMX_DIR>/<NAME>` while the daemon holds an exclusive byte-range lock
/// past the end of the file (`LOCK_OFFSET`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    #[serde(default = "default_protocol_version")]
    pub version: u16,
    pub name: String,
    pub pipe_name: String,
    pub daemon_pid: u32,
    /// Windows `FILETIME` process creation timestamp (100ns intervals since 1601) to defeat PID reuse.
    #[serde(default)]
    pub daemon_creation_time: u64,
    #[serde(default)]
    pub shell_pid: u32,
    #[serde(default)]
    pub created: u64,
}

/// Startup readiness report sent by `__daemon` back to `create`/`attach` over the ready pipe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyReport {
    pub ok: bool,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub error: Option<String>,
}

/// Owner expectations enforced by guarded `attach`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedOwner {
    pub home: String,
    pub tile: String,
    pub boards: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStatus {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u16,
    pub name: String,
    pub pid: u32,
    #[serde(default)]
    pub daemon_pid: u32,
    pub clients: u32,
    pub created: u64,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub cmd: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub rows: u16,
    #[serde(default)]
    pub cols: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelsReply {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u16,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KillRequest {
    #[serde(default)]
    pub force: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KilledReply {
    pub ok: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u16,
    #[serde(default)]
    pub rows: u16,
    #[serde(default)]
    pub cols: u16,
    #[serde(default)]
    pub pixel_width: u16,
    #[serde(default)]
    pub pixel_height: u16,
    #[serde(default)]
    pub expect: Option<ExpectedOwner>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachReady {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u16,
    pub rows: u16,
    pub cols: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorReply {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitedNotice {
    #[serde(default)]
    pub exit_code: Option<u32>,
}

fn default_protocol_version() -> u16 {
    PROTOCOL_VERSION
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub tag: u8,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn empty(tag: u8) -> Self {
        Self {
            tag,
            payload: Vec::new(),
        }
    }

    pub fn raw(tag: u8, payload: Vec<u8>) -> Self {
        Self { tag, payload }
    }

    pub fn json<T: Serialize>(tag: u8, value: &T) -> io::Result<Self> {
        let payload = serde_json::to_vec(value)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        Ok(Self { tag, payload })
    }

    pub fn decode_json<T: for<'de> Deserialize<'de>>(&self) -> io::Result<T> {
        serde_json::from_slice(&self.payload)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    pub fn encode_bytes(&self) -> io::Result<Vec<u8>> {
        if self.payload.len() > MAX_FRAME_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("frame payload too large: {} bytes", self.payload.len()),
            ));
        }
        let mut out = Vec::with_capacity(5 + self.payload.len());
        out.push(self.tag);
        out.extend_from_slice(&(self.payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    pub fn parse_header(header: [u8; 5]) -> io::Result<(u8, usize)> {
        let tag = header[0];
        let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
        if len > MAX_FRAME_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("frame payload exceeds limit ({len} > {MAX_FRAME_LEN})"),
            ));
        }
        Ok((tag, len))
    }
}

pub fn encode_size_payload(rows: u16, cols: u16) -> Vec<u8> {
    let mut buf = Vec::with_capacity(4);
    buf.extend_from_slice(&rows.to_le_bytes());
    buf.extend_from_slice(&cols.to_le_bytes());
    buf
}

pub fn decode_size_payload(payload: &[u8]) -> Option<(u16, u16)> {
    if payload.len() < 4 {
        return None;
    }
    let rows = u16::from_le_bytes([payload[0], payload[1]]);
    let cols = u16::from_le_bytes([payload[2], payload[3]]);
    clamp_size(rows, cols)
}

pub fn clamp_size(rows: u16, cols: u16) -> Option<(u16, u16)> {
    if rows == 0 || cols == 0 {
        return None;
    }
    Some((rows.min(MAX_TERMINAL_DIM), cols.min(MAX_TERMINAL_DIM)))
}

/// Checks whether a session's labels match the guarded attach expectations:
/// `canvas.home`, `canvas.tile`, and `canvas.board` (any of the allowed merged board IDs).
pub fn verify_owner(labels: &BTreeMap<String, String>, expect: &ExpectedOwner) -> bool {
    labels.get("canvas.home").map(String::as_str) == Some(expect.home.as_str())
        && labels.get("canvas.tile").map(String::as_str) == Some(expect.tile.as_str())
        && labels
            .get("canvas.board")
            .is_some_and(|board| expect.boards.iter().any(|allowed| allowed == board))
}

/// Checks whether requested owner labels conflict with an already-running session's labels.
pub fn owner_labels_conflict(
    existing: &BTreeMap<String, String>,
    requested: &BTreeMap<String, String>,
) -> Option<String> {
    for key in ["canvas.home", "canvas.board", "canvas.tile"] {
        let Some(want) = requested.get(key) else {
            continue;
        };
        let have = existing.get(key).map(String::as_str).unwrap_or("none");
        if have != want {
            return Some(format!(
                "session belongs to another owner (its {key} is {have}, not {want})"
            ));
        }
    }
    None
}

/// Returns true only for automated terminal focus or query-reply sequences that should NOT
/// steal active-viewer size ownership from another viewer that typed last.
/// Real user keys (ASCII, UTF-8, Ctrl+C, Escape, arrows, function keys, Kitty keys) return false.
pub fn is_non_typing_control(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    let mut rest = bytes;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix(b"\x1b[I") {
            rest = after;
            continue;
        }
        if let Some(after) = rest.strip_prefix(b"\x1b[O") {
            rest = after;
            continue;
        }
        if let Some(after) = rest.strip_prefix(b"\x1b[")
            && let Some(end) = after.iter().position(|&b| (0x40..=0x7e).contains(&b))
        {
            let body = &after[..end];
            let final_byte = after[end];
            let is_cpr = final_byte == b'R'
                && !body.is_empty()
                && body.iter().all(|b| b.is_ascii_digit() || *b == b';');
            let is_da = final_byte == b'c'
                && (body.starts_with(b"?") || body.starts_with(b">"))
                && body[1..].iter().all(|b| b.is_ascii_digit() || *b == b';');
            if is_cpr || is_da {
                rest = &after[end + 1..];
                continue;
            }
        }
        return false;
    }
    true
}

/// Tracks attached viewers and determines the active PTY size ("follows the viewer that typed last").
#[derive(Debug)]
pub struct ViewerTracker {
    current_size: (u16, u16),
    owner: Option<u64>,
    viewers: HashMap<u64, Option<(u16, u16)>>,
}

impl ViewerTracker {
    pub fn new(initial_size: (u16, u16)) -> Self {
        Self {
            current_size: clamp_size(initial_size.0, initial_size.1).unwrap_or((24, 80)),
            owner: None,
            viewers: HashMap::new(),
        }
    }

    pub fn current_size(&self) -> (u16, u16) {
        self.current_size
    }

    pub fn client_count(&self) -> u32 {
        self.viewers.len() as u32
    }

    /// Registers a viewer. If it is the first viewer and supplies a valid size, adopts its size.
    /// Returns `Some(new_size)` if the PTY should be resized.
    pub fn attach(&mut self, id: u64, size: Option<(u16, u16)>) -> Option<(u16, u16)> {
        let clamped = size.and_then(|(r, c)| clamp_size(r, c));
        let was_empty = self.viewers.is_empty();
        self.viewers.insert(id, clamped);
        if (was_empty || self.owner.is_none())
            && let Some(target) = clamped
        {
            self.owner = Some(id);
            return self.apply_size(target);
        }
        None
    }

    /// Handles input from viewer `id`. Non-focus/non-reply input makes `id` the active size owner
    /// and resizes the PTY to `id`'s last reported size if different.
    pub fn input(&mut self, id: u64, bytes: &[u8]) -> Option<(u16, u16)> {
        if is_non_typing_control(bytes) || !self.viewers.contains_key(&id) {
            return None;
        }
        self.owner = Some(id);
        let target = self.viewers.get(&id).copied().flatten()?;
        self.apply_size(target)
    }

    /// Handles a resize event from viewer `id`. Applies immediately when `id` is the active owner
    /// or the sole viewer (or no owner is set yet).
    pub fn resize(&mut self, id: u64, size: (u16, u16)) -> Option<(u16, u16)> {
        let target = clamp_size(size.0, size.1)?;
        if !self.viewers.contains_key(&id) {
            return None;
        }
        self.viewers.insert(id, Some(target));
        if self.owner == Some(id) || self.owner.is_none() || self.viewers.len() == 1 {
            self.owner = Some(id);
            return self.apply_size(target);
        }
        None
    }

    /// Explicitly makes `id` the active size owner.
    pub fn claim(&mut self, id: u64, size: Option<(u16, u16)>) -> Option<(u16, u16)> {
        if !self.viewers.contains_key(&id) {
            return None;
        }
        if let Some(target) = size.and_then(|(r, c)| clamp_size(r, c)) {
            self.viewers.insert(id, Some(target));
        }
        self.owner = Some(id);
        let target = self.viewers.get(&id).copied().flatten()?;
        self.apply_size(target)
    }

    /// Removes viewer `id`. If it owned the size and exactly one viewer remains with a known size,
    /// hands size ownership to that remaining viewer.
    pub fn detach(&mut self, id: u64) -> Option<(u16, u16)> {
        self.viewers.remove(&id);
        if self.owner == Some(id) {
            self.owner = None;
            if self.viewers.len() == 1
                && let Some((&other_id, &Some(other_size))) = self.viewers.iter().next()
            {
                self.owner = Some(other_id);
                return self.apply_size(other_size);
            }
        }
        None
    }

    fn apply_size(&mut self, target: (u16, u16)) -> Option<(u16, u16)> {
        if target != self.current_size {
            self.current_size = target;
            Some(target)
        } else {
            None
        }
    }
}
