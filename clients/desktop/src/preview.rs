use super::live::{RELAY_SUBSCRIBE_TIMEOUT, before_deadline, preview_note};
#[cfg(unix)]
use super::live::{RPC_TIMEOUT, open_socket};
use super::{Link, NoteText, Reply, TransportError, WireString, check_line, io_error};
use crate::model::parse_object;
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::RenderImage;
use image::{DynamicImage, ImageDecoder, Limits, codecs::png::PngDecoder};
use serde::Deserialize;
use smol::{
    future,
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
};
use std::{
    fmt,
    future::Future,
    io::{self, Cursor},
    sync::Arc,
    time::{Duration, Instant},
};

const IMAGE_ID: &str = "easl-viewer-image";
const CODE_ID: &str = "easl-viewer-code";
const CHANGES_ID: &str = "easl-viewer-changes";
pub const CODE_WINDOW: usize = 200;
const CODE_COLUMNS: usize = 512;
// JSON may escape each source character as six bytes.
const MAX_CODE_REPLY: usize = CODE_WINDOW * CODE_COLUMNS * 6 + 16 * 1024;
// The daemon scans at most 1 MiB of diff output, one byte per empty line at least.
const MAX_DIFF_LINES: usize = 1024 * 1024;
// The daemon only sends a PNG smaller than its 4 MiB source limit.
const MAX_PNG: usize = 4 * 1024 * 1024;
const MAX_BASE64: usize = MAX_PNG.div_ceil(3) * 4;
// swiftjson escapes each base64 slash as `\/`; reserve the worst case plus the envelope.
const MAX_WIRE_LINE: usize = 2 * MAX_BASE64 + 16 * 1024;
const MAX_SIDE: u32 = 2048;

#[derive(Debug)]
pub enum PreviewError {
    Transport(TransportError),
    Invalid(&'static str),
    /// The board may have changed since the snapshot. Retry only on a later observation.
    RevisionChanged { expected: u64, received: u64 },
}

impl From<TransportError> for PreviewError {
    fn from(error: TransportError) -> Self {
        Self::Transport(error)
    }
}

impl fmt::Display for PreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => error.fmt(f),
            Self::Invalid(reason) => f.write_str(reason),
            Self::RevisionChanged { expected, received } => {
                write!(f, "expected note revision {expected}, got {received}")
            }
        }
    }
}

impl std::error::Error for PreviewError {}

/// Run on a background executor. A separate connection keeps preview reads and large replies
/// out of the board and terminal links. Cancellation lets the relay reap normally.
pub async fn image_preview(
    link: &Link,
    board: &str,
    opening: &str,
    id: &str,
    rev: u64,
    max_pixels: u32,
    cancel: impl Future<Output = ()> + Send,
) -> Result<Option<Arc<RenderImage>>, PreviewError> {
    let line = fetch(
        link,
        "image.preview",
        MAX_WIRE_LINE,
        serde_json::json!({
            "id": IMAGE_ID, "method": "image.preview", "params": {
                "id": id, "board": board, "opening": opening, "rev": rev, "maxPixels": max_pixels,
            }
        }),
        cancel,
    )
    .await?;
    let reply: Reply<'_> = parse_object(&line).map_err(TransportError::Json)?;
    let result = reply.rpc_result(IMAGE_ID)?;
    let preview = parse_object(result.get().as_bytes()).map_err(TransportError::Json)?;
    decode(preview, opening, max_pixels)
}

/// Reads the full text of the given note revision on a separate preview connection.
pub async fn note_preview(
    link: &Link,
    board: &str,
    id: &str,
    rev: u64,
    cancel: impl Future<Output = ()> + Send,
) -> Result<NoteText, PreviewError> {
    if board.is_empty() {
        return Err(TransportError::InvalidBoard.into());
    }
    let cancelled = || io_error("read note preview")(io::ErrorKind::Interrupted.into());
    let note = match link {
        #[cfg(unix)]
        Link::Socket(socket) => {
            future::or(
                async {
                    cancel.await;
                    Err(cancelled())
                },
                async {
                    let stream = open_socket(socket, RPC_TIMEOUT).await?;
                    preview_note(stream, board, id, RPC_TIMEOUT).await
                },
            )
            .await?
        }
        Link::Relay(relay) => {
            let mut result = Err(cancelled());
            let result_slot = &mut result;
            relay
                .run(|stream| {
                    future::or(
                        async {
                            cancel.await;
                            Ok(())
                        },
                        async move {
                            match preview_note(stream, board, id, RELAY_SUBSCRIBE_TIMEOUT).await {
                                // A failed stream can use the relay's diagnostics. A rejected
                                // read leaves it healthy and keeps its error for the caller.
                                Err(error @ TransportError::Io { .. }) => Err(error),
                                reply => {
                                    *result_slot = reply;
                                    Ok(())
                                }
                            }
                        },
                    )
                })
                .await?;
            result?
        }
    };
    if note.rev != rev {
        return Err(PreviewError::RevisionChanged {
            expected: rev,
            received: note.rev,
        });
    }
    Ok(note)
}

pub struct CodeRequest<'a> {
    pub board: &'a str,
    pub opening: &'a str,
    pub id: &'a str,
    pub rev: u64,
    pub start: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodeReply {
    opening: String,
    rev: u64,
    total_lines: usize,
    start_line: usize,
    lines: Vec<String>,
    highlight_start: Option<usize>,
    highlight_end: Option<usize>,
    binary: bool,
    truncated: bool,
}

pub struct CodePreview {
    pub total: usize,
    pub start: usize,
    pub lines: Vec<gpui::SharedString>,
    pub highlight: Option<(usize, usize)>,
    pub binary: bool,
    pub truncated: bool,
}

pub async fn code_preview(
    link: &Link,
    request: CodeRequest<'_>,
    cancel: impl Future<Output = ()> + Send,
) -> Result<CodePreview, PreviewError> {
    let CodeRequest {
        board,
        opening,
        id,
        rev,
        start,
    } = request;
    let mut params = serde_json::json!({
        "board": board, "opening": opening, "id": id, "rev": rev, "maxLines": CODE_WINDOW
    });
    if let Some(start) = start {
        params["startLine"] = start.into();
    }
    let line = fetch(
        link,
        "code.preview",
        MAX_CODE_REPLY,
        serde_json::json!({
            "id": CODE_ID, "method": "code.preview", "params": params
        }),
        cancel,
    )
    .await?;
    let reply: Reply<'_> = parse_object(&line).map_err(TransportError::Json)?;
    let result = reply.rpc_result(CODE_ID)?;
    let code: CodeReply = parse_object(result.get().as_bytes()).map_err(TransportError::Json)?;
    code.prepare(opening, rev, start)
}

impl CodeReply {
    fn prepare(
        self,
        opening: &str,
        rev: u64,
        start: Option<usize>,
    ) -> Result<CodePreview, PreviewError> {
        // The total is bounded by the daemon's source byte cap (one byte per empty line).
        if self.opening != opening
            || self.rev != rev
            || self.total_lines > 4 * 1024 * 1024
            || !(1..=self.total_lines.max(1)).contains(&self.start_line)
            || start.is_some_and(|n| n.min(self.total_lines.max(1)) != self.start_line)
            || self.lines.len()
                != CODE_WINDOW.min(self.total_lines.saturating_sub(self.start_line - 1))
            || (self.binary && self.total_lines != 0)
        {
            return Err(PreviewError::Invalid("invalid code preview window"));
        }
        let highlight = match (self.highlight_start, self.highlight_end) {
            (None, None) => None,
            (Some(a), Some(b)) if a > 0 && a <= b && b <= self.total_lines => Some((a, b)),
            _ => return Err(PreviewError::Invalid("invalid code preview highlight")),
        };
        let mut lines = Vec::with_capacity(self.lines.len());
        for line in self.lines {
            if line.chars().count() > CODE_COLUMNS || line.contains(['\0', '\n']) {
                return Err(PreviewError::Invalid("invalid code preview row"));
            }
            lines.push(expand_tabs(line).into());
        }
        Ok(CodePreview {
            total: self.total_lines,
            start: self.start_line,
            lines,
            highlight,
            binary: self.binary,
            truncated: self.truncated,
        })
    }
}

pub struct ChangesRequest<'a> {
    pub board: &'a str,
    pub opening: &'a str,
    pub id: &'a str,
    pub rev: u64,
    /// 1-based first diff line wanted, as code windows count them.
    pub start: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangesReply {
    id: String,
    opening: String,
    rev: u64,
    total_lines: usize,
    offset: usize,
    lines: Vec<String>,
    truncated: bool,
}

/// A window of a changes tile's unified diff, read on a separate preview connection. It comes
/// back as a code window (no highlight, never binary) so both tiles share their windowing.
pub async fn changes_preview(
    link: &Link,
    request: ChangesRequest<'_>,
    cancel: impl Future<Output = ()> + Send,
) -> Result<CodePreview, PreviewError> {
    let ChangesRequest {
        board,
        opening,
        id,
        rev,
        start,
    } = request;
    let offset = start.map_or(0, |start| start.saturating_sub(1));
    let line = fetch(
        link,
        "changes.preview",
        MAX_CODE_REPLY,
        serde_json::json!({
            "id": CHANGES_ID, "method": "changes.preview", "params": {
                "board": board, "opening": opening, "id": id, "rev": rev,
                "offset": offset, "limit": CODE_WINDOW,
            }
        }),
        cancel,
    )
    .await?;
    let reply: Reply<'_> = parse_object(&line).map_err(TransportError::Json)?;
    let result = reply.rpc_result(CHANGES_ID)?;
    let changes: ChangesReply =
        parse_object(result.get().as_bytes()).map_err(TransportError::Json)?;
    changes.prepare(id, opening, rev, offset)
}

impl ChangesReply {
    fn prepare(
        self,
        id: &str,
        opening: &str,
        rev: u64,
        offset: usize,
    ) -> Result<CodePreview, PreviewError> {
        if self.id != id || self.opening != opening || self.rev != rev {
            return Err(PreviewError::Invalid("changes preview belongs to another tile"));
        }
        if self.total_lines > MAX_DIFF_LINES
            || self.offset != offset.min(self.total_lines.saturating_sub(1))
            || self.lines.len() != CODE_WINDOW.min(self.total_lines - self.offset.min(self.total_lines))
        {
            return Err(PreviewError::Invalid("invalid changes preview window"));
        }
        let mut lines = Vec::with_capacity(self.lines.len());
        for line in self.lines {
            if line.chars().count() > CODE_COLUMNS || line.contains(['\0', '\n']) {
                return Err(PreviewError::Invalid("invalid changes preview row"));
            }
            // Tab stops count from the text, after a diff row's one-column marker.
            lines.push(match line.chars().next() {
                Some(marker @ (' ' | '+' | '-')) => {
                    let mut row = String::with_capacity(line.len());
                    row.push(marker);
                    row.push_str(&expand_tabs(line[1..].to_owned()));
                    row.into()
                }
                _ => expand_tabs(line).into(),
            });
        }
        Ok(CodePreview {
            total: self.total_lines,
            start: self.offset + 1,
            lines,
            highlight: None,
            binary: false,
            truncated: self.truncated,
        })
    }
}

fn expand_tabs(line: String) -> String {
    if !line.contains(['\t', '\r', '\u{2028}', '\u{2029}']) {
        return line;
    }
    let mut expanded = String::with_capacity(line.len());
    let mut column = 0;
    for c in line.chars() {
        if c == '\t' {
            let spaces = 4 - column % 4;
            expanded.push_str(&"    "[..spaces]);
            column += spaces;
        } else {
            expanded.push(match c {
                '\r' => '␍',
                '\u{2028}' | '\u{2029}' => '�',
                _ => c,
            });
            column += 1;
        }
    }
    expanded
}

async fn fetch(
    link: &Link,
    method: &'static str,
    limit: usize,
    request: serde_json::Value,
    cancel: impl Future<Output = ()> + Send,
) -> Result<Vec<u8>, TransportError> {
    let mut request = serde_json::to_vec(&request).map_err(TransportError::Json)?;
    request.push(b'\n');
    let mut line = Vec::new();
    let stop = async {
        cancel.await;
        Ok(())
    };
    match link {
        #[cfg(unix)]
        Link::Socket(socket) => {
            future::or(stop, async {
                let stream = open_socket(socket, RPC_TIMEOUT).await?;
                exchange(stream, method, &request, &mut line, limit, RPC_TIMEOUT).await
            })
            .await?
        }
        Link::Relay(relay) => {
            relay
                .run(|stream| {
                    future::or(
                        stop,
                        exchange(
                            stream,
                            method,
                            &request,
                            &mut line,
                            limit,
                            RELAY_SUBSCRIBE_TIMEOUT,
                        ),
                    )
                })
                .await?
        }
    }
    if line.len() > limit {
        return Err(TransportError::ReplyTooLarge);
    }
    check_line(&line)?;
    Ok(line)
}

async fn exchange(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    method: &'static str,
    request: &[u8],
    line: &mut Vec<u8>,
    limit: usize,
    timeout: Duration,
) -> Result<(), TransportError> {
    before_deadline(Instant::now() + timeout, method, async {
        stream
            .write_all(request)
            .await
            .map_err(io_error("request preview"))?;
        BufReader::new(stream)
            .take(limit as u64 + 1)
            .read_until(b'\n', line)
            .await
            .map_err(io_error("read preview"))?;
        Ok(())
    })
    .await
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Preview<'a> {
    Original,
    Preview {
        #[serde(borrow)]
        opening: WireString<'a>,
        width: u32,
        height: u32,
        #[serde(borrow)]
        data: WireString<'a>,
    },
}

fn decode(
    preview: Preview<'_>,
    expected_opening: &str,
    tier: u32,
) -> Result<Option<Arc<RenderImage>>, PreviewError> {
    let Preview::Preview {
        opening,
        width,
        height,
        data,
    } = preview
    else {
        return Ok(None);
    };
    if opening.0 != expected_opening {
        return Err(PreviewError::Invalid(
            "preview belongs to another board opening",
        ));
    }
    let side = tier.min(MAX_SIDE);
    if width == 0 || height == 0 || width.max(height) > side {
        return Err(PreviewError::Invalid("invalid preview dimensions"));
    }
    if data.0.len() > MAX_BASE64 {
        return Err(PreviewError::Invalid("encoded preview is too large"));
    }
    let png = STANDARD
        .decode(data.0.as_bytes())
        .map_err(|_| PreviewError::Invalid("invalid preview base64"))?;
    if png.len() > MAX_PNG {
        return Err(PreviewError::Invalid("decoded PNG is too large"));
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(side);
    limits.max_image_height = Some(side);
    limits.max_alloc = Some(24 * 1024 * 1024);
    let malformed = |_| PreviewError::Invalid("invalid preview PNG");
    let decoder = PngDecoder::with_limits(Cursor::new(png), limits).map_err(malformed)?;
    let rgba_bytes = u64::from(width) * u64::from(height) * 4;
    if decoder.dimensions() != (width, height) || decoder.total_bytes() > rgba_bytes {
        return Err(PreviewError::Invalid(
            "PNG does not fit its preview dimensions",
        ));
    }
    let mut pixels = DynamicImage::from_decoder(decoder)
        .map_err(malformed)?
        .into_rgba8();
    if pixels.len() as u64 != rgba_bytes {
        return Err(PreviewError::Invalid("invalid preview pixel length"));
    }
    // GPUI's polychrome atlas takes straight-alpha BGRA, despite the buffer type's name.
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Ok(Some(Arc::new(RenderImage::new([image::Frame::new(
        pixels,
    )]))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    #[test]
    fn code_rows_require_matching_opening_revision_and_window() {
        let wire = br#"{"opening":"test","rev":2,"totalLines":3,"startLine":2,
            "lines":["\u00e9\tv","\tcompleted"],"highlightStart":2,"highlightEnd":3,
            "binary":false,"truncated":false}"#;
        let reply = || parse_object::<CodeReply>(wire).unwrap();
        assert!(reply().prepare("old", 2, Some(2)).is_err());
        assert!(reply().prepare("test", 1, Some(2)).is_err());
        assert!(reply().prepare("test", 2, Some(1)).is_err());
        let preview = reply().prepare("test", 2, Some(2)).unwrap();
        assert_eq!(&*preview.lines[0], "é   v");
        assert_eq!(&*preview.lines[1], "    completed");
        assert_eq!(preview.highlight, Some((2, 3)));
    }

    #[test]
    fn changes_rows_require_matching_tile_opening_revision_and_window() {
        let wire = br#"{"id":"obj_c","opening":"test","rev":2,"totalLines":3,"offset":1,
            "lines":["+\tadded","@@ -1 +1 @@\tctx"],"truncated":true}"#;
        let reply = || parse_object::<ChangesReply>(wire).unwrap();
        assert!(reply().prepare("obj_other", "test", 2, 1).is_err());
        assert!(reply().prepare("obj_c", "old", 2, 1).is_err());
        assert!(reply().prepare("obj_c", "test", 3, 1).is_err());
        assert!(reply().prepare("obj_c", "test", 2, 0).is_err());
        let preview = reply().prepare("obj_c", "test", 2, 1).unwrap();
        assert_eq!((preview.start, preview.total, preview.truncated), (2, 3, true));
        assert_eq!(&*preview.lines[0], "+    added");
        assert_eq!(&*preview.lines[1], "@@ -1 +1 @@ ctx");
        assert!(preview.highlight.is_none() && !preview.binary);

        // A start past the diff clamps to its last line; an empty diff has no rows.
        let clamped = br#"{"id":"obj_c","opening":"test","rev":2,"totalLines":3,"offset":2,
            "lines":[" context"],"truncated":false}"#;
        let clamped = parse_object::<ChangesReply>(clamped).unwrap();
        assert_eq!(clamped.prepare("obj_c", "test", 2, 900).unwrap().start, 3);
        let empty = br#"{"id":"obj_c","opening":"test","rev":2,"totalLines":0,"offset":0,
            "lines":[],"truncated":false}"#;
        let empty = parse_object::<ChangesReply>(empty).unwrap();
        assert_eq!(empty.prepare("obj_c", "test", 2, 0).unwrap().total, 0);
        let short = br#"{"id":"obj_c","opening":"test","rev":2,"totalLines":3,"offset":0,
            "lines":[" a"],"truncated":false}"#;
        let short = parse_object::<ChangesReply>(short).unwrap();
        assert!(short.prepare("obj_c", "test", 2, 0).is_err());
        let nul = br#"{"id":"obj_c","opening":"test","rev":2,"totalLines":1,"offset":0,
            "lines":["+\u0000"],"truncated":false}"#;
        let nul = parse_object::<ChangesReply>(nul).unwrap();
        assert!(nul.prepare("obj_c", "test", 2, 0).is_err());
    }

    fn encoded(width: u32, data: &[u8]) -> Vec<u8> {
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(data, width, 1, ExtendedColorType::Rgba8)
            .unwrap();
        png
    }

    fn result(width: u32, data: &str) -> Preview<'_> {
        Preview::Preview {
            opening: WireString("test".into()),
            width,
            height: 1,
            data: WireString(data.into()),
        }
    }

    #[test]
    fn straight_alpha_bgra_and_opening_guard() {
        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 127, 13, 17, 19, 0,
        ];
        let source = STANDARD.encode(encoded(4, &rgba));
        let image = decode(result(4, &source), "test", 64).unwrap().unwrap();
        assert_eq!(
            image.as_bytes(0).unwrap(),
            [
                0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 127, 19, 17, 13, 0
            ]
        );
        assert!(decode(result(4, &source), "other", 64).is_err());
    }

    #[test]
    fn rejects_noncanonical_base64_and_malformed_png() {
        for bad in ["Zh==", "Zg", "Zg==\n", "Zg--", "Zg==="] {
            assert!(
                matches!(
                    decode(result(1, bad), "test", 64),
                    Err(PreviewError::Invalid("invalid preview base64"))
                ),
                "{bad:?}"
            );
        }
        let source = encoded(1, &[0, 0, 0, 255]);
        assert!(decode(result(1, &STANDARD.encode(&source[..30])), "test", 64).is_err());
        assert!(decode(result(2, &STANDARD.encode(&source)), "test", 64).is_err());
    }

    #[test]
    fn caps_pixel_sizes() {
        let large = encoded(MAX_SIDE + 1, &vec![0; (MAX_SIDE + 1) as usize * 4]);
        let source = STANDARD.encode(large);
        assert!(decode(result(1, &source), "test", MAX_SIDE).is_err());
        assert!(matches!(
            decode(result(MAX_SIDE + 1, &source), "test", MAX_SIDE + 1),
            Err(PreviewError::Invalid("invalid preview dimensions"))
        ));
        let narrow = STANDARD.encode(encoded(65, &[0; 65 * 4]));
        assert!(decode(result(65, &narrow), "test", 64).is_err());
    }
}
