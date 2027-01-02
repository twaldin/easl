use super::live::{RELAY_SUBSCRIBE_TIMEOUT, before_deadline, preview_note};
#[cfg(unix)]
use super::live::{RPC_TIMEOUT, open_socket};
use super::{
    HostFile, Link, MAX_REPLY_BYTES, NoteText, Reply, TransportError, WireString, check_line, io_error,
};
use crate::model::{Frame, Scene, parse_object};
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::{DevicePixels, RenderImage, SvgRenderer, SvgSize, size};
use image::{
    DynamicImage, ImageDecoder, ImageReader, Limits, RgbaImage, codecs::png::PngDecoder,
    imageops::FilterType,
};
use serde::Deserialize;
use smol::{
    channel::Sender,
    future,
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
};
use std::{
    borrow::Cow,
    fmt,
    future::Future,
    io::{self, Cursor},
    sync::Arc,
    time::{Duration, Instant},
};

const IMAGE_ID: &str = "easl-viewer-image";
const CODE_ID: &str = "easl-viewer-code";
const CHANGES_ID: &str = "easl-viewer-changes";
const RENDER_ID: &str = "easl-viewer-tile-render";
const CALL_ID: &str = "easl-viewer-call";
// Swift's RenderMath.tileTitleHeight, in canvas points regardless of the content zoom.
const HOST_TITLE_HEIGHT: f64 = 26.;
pub const CODE_WINDOW: usize = 200;
const CODE_COLUMNS: usize = 512;
// JSON may escape each source character as six bytes.
const MAX_CODE_REPLY: usize = CODE_WINDOW * CODE_COLUMNS * 6 + 16 * 1024;
// The daemon scans at most 1 MiB of diff output, one byte per empty line at least.
const MAX_DIFF_LINES: usize = 1024 * 1024;
// The targets carry unshortened paths, from headers within the same 1 MiB scan.
const MAX_CHANGES_REPLY: usize = MAX_CODE_REPLY + 6 * MAX_DIFF_LINES;
// The daemon only sends a PNG smaller than its 4 MiB source limit.
pub const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_NOTE_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PNG: usize = MAX_IMAGE_BYTES;
const MAX_BASE64: usize = MAX_PNG.div_ceil(3) * 4;
// swiftjson escapes each base64 slash as `\/`; reserve the worst case plus the envelope.
const MAX_WIRE_LINE: usize = 2 * MAX_BASE64 + 16 * 1024;
const MAX_SIDE: u32 = 2048;
const RENDER_MAX_SIDE: u32 = 512;
const RENDER_TIMEOUT_MS: u64 = 3000;
// easld keeps an already delegated view.render alive for its timeout plus 30 s.
const RENDER_DEADLINE: Duration = Duration::from_millis(RENDER_TIMEOUT_MS + 31_000);

#[derive(Debug)]
pub enum PreviewError {
    Transport(TransportError),
    Invalid(&'static str),
    NoRenderer,
    RenderGeometry,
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
            Self::NoRenderer => f.write_str("no attached app can render snapshots"),
            Self::RenderGeometry => f.write_str("tile cannot be rendered at the requested size"),
            Self::RevisionChanged { expected, received } => {
                write!(f, "expected note revision {expected}, got {received}")
            }
        }
    }
}

impl std::error::Error for PreviewError {}

/// An image ready to paint, at most as large as the preview asked for.
pub struct ImagePreview {
    pub image: Arc<RenderImage>,
    /// The image's own width over this one's: the points each pixel spans at 100%, which a tile
    /// never exceeds.
    pub span: f32,
    /// Whether a larger preview would show nothing more.
    pub whole: bool,
}

/// Run on a background executor. A separate connection keeps preview reads and large replies
/// out of the board and terminal links. Cancellation lets the relay reap normally. None if the
/// host has no preview of its own to send and leaves the file to [`image_original`].
pub async fn image_preview(
    link: &Link,
    board: &str,
    opening: &str,
    id: &str,
    rev: u64,
    max_pixels: u32,
    cancel: impl Future<Output = ()> + Send,
) -> Result<Option<ImagePreview>, PreviewError> {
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
    let preview: Preview<'_> = parse_object(result.get().as_bytes()).map_err(TransportError::Json)?;
    let span = match preview {
        Preview::Preview { natural_width, width, .. } if natural_width > 0 => {
            natural_width as f32 / width.max(1) as f32
        }
        _ => f32::INFINITY,
    };
    Ok(decode(preview, opening, max_pixels)?.map(|image| ImagePreview { image, span, whole: false }))
}

fn file_error(code: &'static str) -> PreviewError {
    PreviewError::Transport(TransportError::Server { code: code.into(), message: code.into() })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Media {
    Image,
    Video,
}

/// What the file `path` names shows as, by its extension. None for text, a page or a PDF.
pub fn media(path: &str) -> Option<Media> {
    let (stem, extension) = path.rsplit_once('.')?;
    let is = |kinds: &[&str]| kinds.iter().any(|kind| extension.eq_ignore_ascii_case(kind));
    if stem.is_empty() || stem.ends_with('/') {
        None
    } else if is(&["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "tif", "tiff", "heic", "heif"]) {
        Some(Media::Image)
    } else if is(&["mp4", "m4v", "mov"]) {
        Some(Media::Video)
    } else {
        None
    }
}

/// The path an image or video tile's `path` names on its host. A `file://` URL is percent-encoded.
pub fn media_file(path: &str) -> Option<Cow<'_, str>> {
    let Some(rest) = path.strip_prefix("file://") else {
        return Some(path.into());
    };
    let rest = rest.strip_prefix("localhost").unwrap_or(rest).as_bytes();
    let mut out = Vec::with_capacity(rest.len());
    let mut at = 0;
    while let Some(&byte) = rest.get(at) {
        if byte == b'%' {
            let hex = std::str::from_utf8(rest.get(at + 1..at + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            out.push(byte);
            at += 1;
        }
    }
    String::from_utf8(out).ok().map(Cow::Owned)
}

/// Reads the image file itself, once the host has authorized it with [`image_preview`]: from this
/// machine, or over the board's SSH link. Both check again that it is inside the board's root.
/// None if neither can reach it, as over a custom relay.
pub async fn image_original(
    link: &Link,
    root: &str,
    path: &str,
    max_pixels: u32,
    svg: &SvgRenderer,
    cancel: impl Future<Output = ()> + Send,
) -> Result<Option<ImagePreview>, PreviewError> {
    let path = media_file(path).ok_or_else(|| file_error("refused"))?;
    let bytes = match link {
        #[cfg(unix)]
        Link::Socket(_) => read_image(root, &path)?,
        Link::Relay(relay) => {
            let Some(relay) = relay.image_file(root, &path) else {
                return Ok(None);
            };
            let mut bytes = Vec::new();
            relay
                .run(|stream| {
                    future::or(
                        async {
                            cancel.await;
                            Err(TransportError::Unsent)
                        },
                        before_deadline(
                            Instant::now() + RELAY_SUBSCRIBE_TIMEOUT,
                            "read image",
                            async {
                                stream
                                    .take(MAX_PNG as u64 + 1)
                                    .read_to_end(&mut bytes)
                                    .await
                                    .map(|_| ())
                                    .map_err(io_error("read image"))
                            },
                        ),
                    )
                })
                .await?;
            bytes
        }
    };
    if bytes.is_empty() {
        return Err(file_error("unreadable"));
    }
    if bytes.len() > MAX_PNG {
        return Err(file_error("too_large"));
    }
    decode_original(bytes, max_pixels, svg).map(Some)
}

/// Copies `file` from the board's SSH host into `to`, up to `limit` bytes, once `accept` has agreed
/// to its size and its stamp, which another version of it does not have. Returns those, or None if
/// `accept` declined. `progress` is told how many bytes of how many are there.
pub async fn copy_host_file(
    link: &Link,
    file: HostFile<'_>,
    limit: u64,
    to: &mut (impl AsyncWrite + Unpin),
    mut accept: impl FnMut(u64, &str) -> bool,
    mut progress: impl FnMut(u64, u64),
) -> Result<Option<(u64, String)>, PreviewError> {
    let path = media_file(file.path).ok_or_else(|| file_error("refused"))?;
    let command = HostFile { path: &path, ..file }.command(limit);
    let relay = match link {
        Link::Relay(relay) => relay.running(command),
        #[cfg(unix)]
        Link::Socket(_) => None,
    };
    let relay = relay.ok_or_else(|| file_error("no_host"))?;
    let (mut copied, mut found, mut declined) = (0, None, false);
    const NO_HEADER: TransportError = TransportError::InvalidReply("no host file header");
    let result = relay.run(|stream| async {
        let deadline = || Instant::now() + RELAY_SUBSCRIBE_TIMEOUT;
        let mut stream = BufReader::new(stream);
        let mut line = Vec::new();
        before_deadline(deadline(), "read host file", async {
            (&mut stream).take(256).read_until(b'\n', &mut line).await.map_err(io_error("read host file"))
        }).await?;
        let header = std::str::from_utf8(&line).ok().and_then(|line| line.strip_suffix('\n')?.split_once(' '));
        let Some((size, stamp)) = header.and_then(|(size, stamp)| Some((size.parse::<u64>().ok()?, stamp))) else {
            return Err(NO_HEADER);
        };
        found = Some((size, stamp.to_owned()));
        if size <= limit && !accept(size, stamp) {
            declined = true;
            return Ok(());
        }
        progress(0, size);
        if size > limit {
            return Ok(());
        }
        // Not `fill_buf`: it asks twice, and a pipe of Windows that has ended is not ready the second time.
        let mut chunk = vec![0; 256 * 1024];
        loop {
            let read = before_deadline(deadline(), "read host file", async {
                let read = stream.read(&mut chunk).await.map_err(io_error("read host file"))?;
                to.write_all(&chunk[..read]).await.map_err(io_error("write host file"))?;
                Ok(read)
            }).await?;
            if read == 0 {
                return to.flush().await.map_err(io_error("write host file"));
            }
            copied += read as u64;
            progress(copied, size);
        }
    }).await;
    if let Err(TransportError::RelayEnded { source, exit: Some(exit), .. }) = &result
        && matches!(source.as_ref(), TransportError::InvalidReply("no host file header")) && exit.code() == Some(3)
    {
        return Err(file_error("not_found"));
    }
    result?;
    match found {
        None => unreachable!("a successful file read has a header"),
        Some((size, _)) if size > limit => Err(file_error("too_large")),
        Some(_) if declined => Ok(None),
        Some((size, _)) if size != copied => Err(file_error("unreadable")),
        Some(found) => Ok(Some(found)),
    }
}

/// One call to the board's API on a connection of its own: the reply's result as it is.
pub async fn api_call(link: &Link, method: &'static str, params: serde_json::Value) -> Result<serde_json::Value, TransportError> {
    let request = serde_json::json!({"id": CALL_ID, "method": method, "params": params});
    let line = fetch(link, method, MAX_REPLY_BYTES, request, future::pending()).await?;
    let reply: Reply<'_> = parse_object(&line).map_err(TransportError::Json)?;
    serde_json::from_str(reply.rpc_result(CALL_ID)?.get()).map_err(TransportError::Json)
}

/// The board as its host has it now, on a connection of its own.
pub async fn board_scene(link: &Link, board: &str) -> Result<Scene, TransportError> {
    let request = serde_json::json!({"id": CALL_ID, "method": "board.get", "params": {"board": board}});
    let line = fetch(link, "board.get", MAX_REPLY_BYTES, request, future::pending()).await?;
    let reply: Reply<'_> = parse_object(&line).map_err(TransportError::Json)?;
    let snapshot = serde_json::from_str(reply.rpc_result(CALL_ID)?.get()).map_err(TransportError::Json)?;
    Ok(Scene::from_snapshot(snapshot))
}

#[cfg(unix)]
fn read_image(root: &str, path: &str) -> Result<Vec<u8>, PreviewError> {
    use std::io::Read as _;
    let error = |err: io::Error| {
        file_error(if err.kind() == io::ErrorKind::NotFound { "not_found" } else { "unreadable" })
    };
    let root = std::fs::canonicalize(root).map_err(error)?;
    let file = std::fs::canonicalize(root.join(path)).map_err(error)?;
    if !file.starts_with(&root) {
        return Err(file_error("refused"));
    }
    let meta = std::fs::metadata(&file).map_err(error)?;
    if !meta.is_file() {
        return Err(file_error("unreadable"));
    }
    if meta.len() > MAX_PNG as u64 {
        return Err(file_error("too_large"));
    }
    // It may have grown since: one byte past the limit tells that it is too large.
    let mut bytes = Vec::with_capacity(meta.len() as usize + 1);
    std::fs::File::open(file).map_err(error)?.take(MAX_PNG as u64 + 1).read_to_end(&mut bytes).map_err(error)?;
    Ok(bytes)
}

/// Whether a drawing has an image that the renderer would read from a path of the drawing's own
/// choosing, wherever that is and however long it takes. A compressed drawing is not read to tell.
fn svg_reads_files(svg: &[u8]) -> bool {
    let Ok(svg) = std::str::from_utf8(svg) else { return true };
    svg.split('<').skip(1).any(|tag| {
        // An entity can spell out a whole tag or a path.
        if tag.starts_with("!ENTITY") {
            return tag.contains('&');
        }
        let name = tag.split(|c: char| c.is_whitespace() || matches!(c, '/' | '>')).next().unwrap_or("");
        matches!(name.rsplit(':').next(), Some("image" | "feImage"))
            && tag.split("href").skip(1).any(|rest| {
                let value = rest.trim_start().strip_prefix('=').map(|rest| rest.trim_start().trim_start_matches(['"', '\'']));
                value.is_some_and(|value| !value.trim_start().starts_with(['#']) && !value.trim_start().starts_with("data:"))
            })
    })
}

fn decode_original(
    bytes: Vec<u8>,
    tier: u32,
    svg: &SvgRenderer,
) -> Result<ImagePreview, PreviewError> {
    let unreadable = || file_error("unreadable");
    let tier = tier.min(MAX_SIDE);
    let reader = ImageReader::new(Cursor::new(bytes.as_slice())).with_guessed_format().map_err(|_| unreadable())?;
    if reader.format().is_none() {
        let start = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
        if !start.contains("<svg") || svg_reads_files(&bytes) {
            return Err(unreadable());
        }
        let parsed = svg.parse_svg(&bytes).map_err(|_| unreadable())?;
        let draw = |width: u32| {
            let width = size(DevicePixels(width.max(1) as i32), DevicePixels(0));
            svg.render_parsed(&parsed, SvgSize::Size(width)).map_err(|_| unreadable())
        };
        let mut image = draw(tier)?;
        let [width, height] = [image.size(0).width.0, image.size(0).height.0].map(|side| side as u32);
        if height > tier {
            image = draw(width * tier / height)?;
        }
        // A drawing has no pixels of its own to stop at.
        return Ok(ImagePreview { image, span: f32::INFINITY, whole: false });
    }
    decode_bitmap(reader, tier).map(|(image, _)| image)
}

pub fn note_bitmap_size(natural: [u32; 2], room: u16, scale: f32, pixels: u32) -> [u32; 2] {
    let [w, h] = natural;
    let fit = f32::from(room.max(1)).min(w as f32) / w as f32;
    let long = w.max(h);
    let wanted = ((long as f32 * fit * scale).ceil() as u32).div_ceil(128).saturating_mul(128);
    let quota = (f64::from(pixels) * f64::from(long) / f64::from(w.min(h))).sqrt() as u32;
    let tier = wanted.min(MAX_SIDE).min(long).min(quota).max(1);
    natural.map(|side| (side * tier / long).max(1))
}

pub fn note_bitmap(bytes: &[u8], room: u16, scale: f32, pixels: u32) -> Result<(Arc<RenderImage>, [u32; 2]), PreviewError> {
    if bytes.len() as u64 > MAX_NOTE_IMAGE_BYTES {
        return Err(file_error("too_large"));
    }
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|_| file_error("unreadable"))?;
    let mut image = decode_source(reader)?;
    let natural = [image.width(), image.height()];
    let [w, h] = note_bitmap_size(natural, room, scale, pixels);
    if [w, h] != natural {
        image = image.resize_exact(w, h, FilterType::CatmullRom);
    }
    Ok((render_image(image.into_rgba8()), natural))
}

fn decode_source(mut reader: ImageReader<Cursor<&[u8]>>) -> Result<DynamicImage, PreviewError> {
    let unreadable = || file_error("unreadable");
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| unreadable())?;
    if decoder.total_bytes() > 256 * 1024 * 1024 {
        return Err(file_error("too_large"));
    }
    let orientation = decoder.orientation().map_err(|_| unreadable())?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| unreadable())?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn decode_bitmap(reader: ImageReader<Cursor<&[u8]>>, tier: u32) -> Result<(ImagePreview, [f32; 2]), PreviewError> {
    let mut image = decode_source(reader)?;
    let natural = [image.width() as f32, image.height() as f32];
    let whole = natural[0].max(natural[1]) <= tier as f32;
    if !whole {
        image = image.resize(tier, tier, FilterType::CatmullRom);
    }
    let span = natural[0] / image.width().max(1) as f32;
    Ok((ImagePreview { image: render_image(image.into_rgba8()), span, whole }, natural))
}

/// Reads one bounded HTML or video snapshot. A stale request skips decode, but keeps its
/// connection until the delegated call settles: closing it would not cancel work at the host.
pub async fn tile_render_preview(
    link: &Link,
    board: &str,
    id: &str,
    frame: Frame,
    max_pixels: u32,
    canceled: &Sender<()>,
    abort: impl Future<Output = ()> + Send,
) -> Result<Option<Arc<RenderImage>>, PreviewError> {
    let Some((canvas, scale)) = tile_render_geometry(frame, max_pixels) else {
        return Err(PreviewError::RenderGeometry);
    };
    let [width, height] = render_pixel_size(canvas, scale);
    // Allow an incompressible RGBA raster plus PNG overhead, but never exceed the RPC line cap.
    let png_limit = (width * height * 4) as usize + 64 * 1024;
    let wire_limit = (2 * png_limit.div_ceil(3) * 4 + 16 * 1024).min(MAX_REPLY_BYTES);
    let line = fetch_inner(
        link,
        "view.render",
        wire_limit,
        tile_render_request(board, id, scale),
        abort,
        Some(canceled),
    )
    .await?;
    if canceled.is_closed() {
        return Ok(None);
    }
    decode_tile_render(&line, id, frame, canvas, scale, png_limit)
}

const TYPES: [&str; 13] = [
    "terminal", "browser", "code", "note", "html", "changes", "image", "video", "diagram", "question", "shape",
    "arrow", "group",
];

/// Whether the `view.render` that leaves out `exclude` is [`tile_render_preview`]'s: a viewer that
/// asks for the page as an app on a Mac has it, and else draws it itself.
pub fn is_tile_preview(exclude: &[String]) -> bool {
    TYPES.iter().all(|kind| exclude.iter().any(|excluded| excluded == kind))
}

fn tile_render_request(board: &str, id: &str, scale: f64) -> serde_json::Value {
    serde_json::json!({
        "id": RENDER_ID, "method": "view.render", "params": {
            "board": board, "target": id, "inline": true, "format": "png", "scale": scale,
            "full": false, "padding": 0, "timeoutMs": RENDER_TIMEOUT_MS,
            // The host draws the named target even if its type is excluded.
            "exclude": TYPES,
        }
    })
}

fn tile_render_geometry(frame: Frame, max_pixels: u32) -> Option<(Frame, f64)> {
    if frame.w <= 0.
        || frame.h <= HOST_TITLE_HEIGHT
        || ![frame.x, frame.y, frame.x + frame.w, frame.y + frame.h]
            .into_iter()
            .all(f64::is_finite)
    {
        return None;
    }
    // The host snaps a single target's outline out to whole points.
    let x = frame.x.floor();
    let y = frame.y.floor();
    let canvas = Frame {
        x,
        y,
        w: ((frame.x + frame.w).ceil() - x).max(1.),
        h: ((frame.y + frame.h).ceil() - y).max(1.),
    };
    let side = max_pixels.min(RENDER_MAX_SIDE);
    let scale = (f64::from(side) / canvas.w.max(canvas.h)).clamp(0.1, 1.);
    let [width, height] = render_pixel_size(canvas, scale);
    (width.max(height) <= side).then_some((canvas, scale))
}

fn render_pixel_size(canvas: Frame, scale: f64) -> [u32; 2] {
    [canvas.w, canvas.h].map(|extent| (extent * scale).round().max(1.) as u32)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TileRenderReply<'a> {
    #[serde(borrow)]
    format: WireString<'a>,
    width: u32,
    height: u32,
    canvas_rect: Frame,
    #[serde(borrow)]
    scale: &'a serde_json::value::RawValue,
    #[serde(borrow)]
    objects: [RenderedTile<'a>; 1],
    #[serde(borrow)]
    data: &'a serde_json::value::RawValue,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenderedTile<'a> {
    #[serde(borrow)]
    id: WireString<'a>,
    #[serde(borrow, rename = "type")]
    kind: WireString<'a>,
    state: TileRenderState,
    pixel_rect: Frame,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum TileRenderState {
    Rendered,
    Placeholder,
    Failed,
}

fn decode_tile_render(
    line: &[u8],
    id: &str,
    frame: Frame,
    canvas: Frame,
    requested_scale: f64,
    png_limit: usize,
) -> Result<Option<Arc<RenderImage>>, PreviewError> {
    let reply: Reply<'_> = parse_object(line).map_err(TransportError::Json)?;
    let result = match reply.rpc_result(RENDER_ID) {
        Ok(result) => result,
        Err(TransportError::Server { code, message })
            if code == "unsupported"
                || (code == "unavailable" && message.starts_with("no app shows board ")) =>
        {
            return Err(PreviewError::NoRenderer);
        }
        Err(error) => return Err(error.into()),
    };
    let reply: TileRenderReply<'_> =
        parse_object(result.get().as_bytes()).map_err(TransportError::Json)?;
    let [object] = reply.objects;
    if object.id.0 != id || !matches!(object.kind.0.as_ref(), "html" | "video") {
        return Err(PreviewError::Invalid("render belongs to another tile"));
    }
    // The exact floating-point scale matters when a pixel edge lands on an integer.
    let scale = reply
        .scale
        .get()
        .parse::<f64>()
        .map_err(|_| PreviewError::Invalid("invalid tile render geometry or format"))?;
    if reply.format.0 != "png"
        || reply.canvas_rect != canvas
        || !(scale > 0. && scale <= requested_scale)
        || [reply.width, reply.height] != render_pixel_size(canvas, scale)
    {
        return Err(PreviewError::Invalid(
            "invalid tile render geometry or format",
        ));
    }
    let x = ((frame.x - canvas.x) * scale).floor().max(0.);
    let top = ((frame.y - canvas.y) * scale).floor().max(0.);
    let right = ((frame.x + frame.w - canvas.x) * scale)
        .ceil()
        .min(f64::from(reply.width));
    let bottom = ((frame.y + frame.h - canvas.y) * scale)
        .ceil()
        .min(f64::from(reply.height));
    if object.pixel_rect
        != (Frame {
            x,
            y: top,
            w: (right - x).max(0.),
            h: (bottom - top).max(0.),
        })
    {
        return Err(PreviewError::Invalid(
            "rendered tile bounds do not match the tile frame",
        ));
    }
    // Skip any pixel row that still contains part of the title bar.
    let y = ((frame.y - canvas.y + HOST_TITLE_HEIGHT) * scale).ceil();
    if !matches!(object.state, TileRenderState::Rendered) || x >= right || y >= bottom {
        return Ok(None);
    }
    let data: WireString<'_> = serde_json::from_str(reply.data.get()).map_err(TransportError::Json)?;
    let pixels = decode_png(data.0.as_ref(), [reply.width, reply.height], png_limit)?;
    let [x, y, right, bottom] = [x, y, right, bottom].map(|edge| edge as u32);
    let stride = reply.width as usize * 4;
    let row_bytes = (right - x) as usize * 4;
    let mut bytes = pixels.into_raw();
    for (out, row) in (y..bottom).enumerate() {
        let start = row as usize * stride + x as usize * 4;
        bytes.copy_within(start..start + row_bytes, out * row_bytes);
    }
    bytes.truncate(row_bytes * (bottom - y) as usize);
    bytes.shrink_to_fit();
    let body = RgbaImage::from_raw(right - x, bottom - y, bytes).unwrap();
    Ok(Some(render_image(body)))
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

/// The first and the last of some lines of a file, counted from 1.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash)]
pub struct FileLines {
    pub start: usize,
    pub end: usize,
}

/// What a fence of a note shows of the file that it quotes.
#[derive(Debug, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub struct NoteExcerpt {
    /// The info string of the fence, as the note has it.
    pub info: String,
    /// It proposes its own text in place of these lines.
    pub propose: bool,
    /// As the note names it, or as the symbol was found in it. None if it was not.
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub commit: Option<String>,
    state: String,
    /// Where the lines are now. None if they are not found any more.
    #[serde(default)]
    pub range: Option<FileLines>,
    /// Where the note has them, if they moved.
    #[serde(default)]
    pub written: Option<FileLines>,
    /// Why they are not found.
    #[serde(default)]
    pub reason: Option<String>,
    /// The file on the host that shows here, if it can change.
    #[serde(default)]
    pub file: Option<String>,
    /// The lines, or those that it had when it last was found.
    #[serde(default)]
    pub lines: Vec<String>,
    /// The proposal against the file: each line after a `+`, a `-` or a space.
    #[serde(default)]
    pub diff: Option<Vec<String>>,
    /// How many lines there are after these.
    #[serde(default)]
    pub more: usize,
}

impl NoteExcerpt {
    /// Whether the file has what the fence proposes.
    pub fn applied(&self) -> bool {
        self.state == "applied"
    }
}

/// What the fences of a note that quote files show now, in the order of the note.
pub async fn note_excerpts(link: &Link, board: &str, opening: Option<&str>, id: &str) -> Result<Vec<Arc<NoteExcerpt>>, TransportError> {
    #[derive(Deserialize)]
    struct Fences {
        fences: Vec<NoteExcerpt>,
    }
    let mut params = serde_json::json!({"board": board, "id": id});
    if let Some(opening) = opening {
        params["opening"] = opening.into();
    }
    let reply = api_call(link, "note.excerpts", params).await?;
    let Fences { fences } = serde_json::from_value(reply).map_err(TransportError::Json)?;
    Ok(fences.into_iter().map(|mut fence| {
        for line in &mut fence.lines {
            *line = expand_tabs(std::mem::take(line));
        }
        for line in fence.diff.iter_mut().flatten().filter(|line| line.is_char_boundary(1)) {
            let text = expand_tabs(line.split_off(1));
            line.push_str(&text);
        }
        Arc::new(fence)
    }).collect())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowPlace {
    pub path: gpui::SharedString,
    pub range: Option<[usize; 2]>,
    pub edited: bool,
}

fn decode_follow_history(raw: &serde_json::value::RawValue) -> Vec<FollowPlace> {
    use serde_json::value::RawValue;
    #[derive(Deserialize)]
    struct Place<'a> {
        path: String,
        #[serde(borrow)]
        range: Option<&'a RawValue>,
        #[serde(borrow)]
        action: Option<&'a RawValue>,
    }
    serde_json::from_str::<Vec<&RawValue>>(raw.get()).unwrap_or_default().into_iter()
        .filter_map(|entry| {
            let Place { path, range, action } = parse_object(entry.get().as_bytes()).ok()?;
            if path.trim().is_empty() || path.len() > 4096 { return None; }
            let edited = matches!(action.and_then(|a| serde_json::from_str::<Cow<'_, str>>(a.get()).ok()).as_deref(),
                Some("edit" | "write"));
            Some(FollowPlace { path: path.into(), range: crate::model::follow_span(range), edited })
        }).take(8).collect()
}

pub async fn follow_history(
    link: &Link, board: &str, id: &str, rev: u64, cancel: impl Future<Output = ()> + Send,
) -> Result<Vec<FollowPlace>, TransportError> {
    use serde_json::value::RawValue;
    #[derive(Deserialize)]
    struct Fetched<'a> {
        #[serde(borrow)]
        object: FollowObject<'a>,
    }
    #[derive(Deserialize)]
    struct FollowObject<'a> {
        #[serde(borrow)]
        id: WireString<'a>,
        rev: u64,
        #[serde(borrow)]
        props: FollowProps<'a>,
    }
    #[derive(Deserialize)]
    struct FollowProps<'a> {
        #[serde(borrow)]
        history: Option<&'a RawValue>,
    }
    let line = fetch(link, "object.get", MAX_CODE_REPLY, serde_json::json!({
        "id": CODE_ID, "method": "object.get", "params": { "board": board, "id": id }
    }), cancel).await?;
    let reply: Reply<'_> = parse_object(&line).map_err(TransportError::Json)?;
    let result = reply.rpc_result(CODE_ID)?;
    let Fetched { object } = parse_object(result.get().as_bytes()).map_err(TransportError::Json)?;
    if object.id.0 != id || object.rev != rev {
        return Err(TransportError::InvalidReply("follow history revision changed"));
    }
    Ok(object.props.history.map_or_else(Vec::new, decode_follow_history))
}

pub async fn reaim_follow_file(
    link: &Link, board: &str, opening: &str, id: &str, rev: u64, place: &FollowPlace,
) -> Result<(), TransportError> {
    let range = place.range.map(|[start, end]| serde_json::json!({"start": start, "end": end}));
    let line = fetch(link, "object.update", MAX_CODE_REPLY, serde_json::json!({
        "id": CODE_ID, "method": "object.update", "params": {
            "board": board, "opening": opening, "id": id, "rev": rev,
            "props": { "path": &*place.path, "range": range, "lastAction": null, "lastChanges": null }
        }
    }), std::future::pending()).await?;
    let reply: Reply<'_> = parse_object(&line).map_err(TransportError::Json)?;
    reply.rpc_result(CODE_ID).map(|_| ())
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
    #[serde(default)]
    truncated_line: bool,
}

pub struct CodePreview {
    pub total: usize,
    pub start: usize,
    pub lines: Vec<gpui::SharedString>,
    pub highlight: Option<(usize, usize)>,
    pub binary: bool,
    pub truncated: bool,
    pub changes: Option<Arc<DiffNavigation>>,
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
            let columns = line.chars().count();
            if columns > CODE_COLUMNS || line.contains(['\0', '\n']) {
                return Err(PreviewError::Invalid("invalid code preview row"));
            }
            let mut line = expand_tabs(line);
            // The host sends only the start of a longer line, so say that it goes on.
            if self.truncated_line && columns == CODE_COLUMNS {
                line.push('…');
            }
            lines.push(line.into());
        }
        Ok(CodePreview {
            total: self.total_lines,
            start: self.start_line,
            lines,
            highlight,
            binary: self.binary,
            truncated: self.truncated,
            changes: None,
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
    worktree: Option<String>,
    #[serde(default)]
    targets: Vec<DiffFileTargets>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiffFileTargets {
    path: String,
    first_row: usize,
    line_numbers: Vec<usize>,
    missing: bool,
}

pub struct DiffNavigation {
    worktree: String,
    targets: Vec<DiffFileTargets>,
}

impl DiffNavigation {
    pub fn worktree(&self) -> &str {
        &self.worktree
    }

    /// Row relative to this preview, not the whole diff. A missing file has no line to open.
    pub fn target(&self, row: usize) -> Option<(&str, Option<usize>)> {
        let index = self.targets.partition_point(|file| file.first_row <= row).checked_sub(1)?;
        let file = &self.targets[index];
        let line = *file.line_numbers.get(row - file.first_row)?;
        (line != 0).then_some((file.path.as_str(), (!file.missing).then_some(line)))
    }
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
        MAX_CHANGES_REPLY,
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
        let changes = match (self.worktree, self.targets.is_empty()) {
            (None, true) => None,
            (Some(worktree), false) if !worktree.is_empty() && !worktree.contains('\0') => {
                let mut end = 0;
                for file in &self.targets {
                    if file.first_row < end
                        || file.path.is_empty()
                        || file.path.starts_with('/')
                        || file.path.contains(['\0', '\n', '\r'])
                        || file.path.split('/').any(|part| part == "..")
                        || file.line_numbers.is_empty()
                        || file.line_numbers.len() > self.lines.len().saturating_sub(file.first_row)
                    {
                        return Err(PreviewError::Invalid("invalid changes preview file span"));
                    }
                    end = file.first_row + file.line_numbers.len();
                    for (line, text) in file.line_numbers.iter().zip(&self.lines[file.first_row..end]) {
                        if *line > 0 && !text.starts_with([' ', '+', '-']) {
                            return Err(PreviewError::Invalid("invalid changes preview target"));
                        }
                    }
                }
                Some(Arc::new(DiffNavigation { worktree, targets: self.targets }))
            }
            _ => return Err(PreviewError::Invalid("invalid changes preview worktree")),
        };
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
            changes,
        })
    }
}

/// `line` as a tile shows it.
pub fn expand_tabs(line: String) -> String {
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
    fetch_inner(link, method, limit, request, cancel, None).await
}

async fn fetch_inner(
    link: &Link,
    method: &'static str,
    limit: usize,
    request: serde_json::Value,
    cancel: impl Future<Output = ()> + Send,
    render_cancel: Option<&Sender<()>>,
) -> Result<Vec<u8>, TransportError> {
    if render_cancel.is_some_and(Sender::is_closed) {
        return Err(TransportError::Unsent);
    }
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
                exchange(stream, method, &request, &mut line, limit, RPC_TIMEOUT, render_cancel)
                    .await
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
                            render_cancel,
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
    render_cancel: Option<&Sender<()>>,
) -> Result<(), TransportError> {
    let deadline = Instant::now() + render_cancel.map_or(timeout, |_| RENDER_DEADLINE);
    before_deadline(deadline, method, async {
        if render_cancel.is_some_and(Sender::is_closed) {
            return Err(TransportError::Unsent);
        }
        stream
            .write_all(request)
            .await
            .map_err(io_error("request preview"))?;
        let read = BufReader::new(stream)
            .take(limit as u64 + 1)
            .read_until(b'\n', line)
            .await
            .map_err(io_error("read preview"));
        // If the transport lost an already-sent request, keep its slot for the host deadline.
        if render_cancel.is_some() && line.is_empty() {
            future::pending::<()>().await;
        }
        read.map(|_| ())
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
        #[serde(default, rename = "naturalWidth")]
        natural_width: u32,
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
        ..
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
    Ok(Some(render_image(decode_png(
        data.0.as_ref(),
        [width, height],
        MAX_PNG,
    )?)))
}

fn decode_png(
    data: &str,
    [width, height]: [u32; 2],
    max_png: usize,
) -> Result<RgbaImage, PreviewError> {
    if data.len() > max_png.div_ceil(3) * 4 {
        return Err(PreviewError::Invalid("encoded preview is too large"));
    }
    let png = STANDARD
        .decode(data.as_bytes())
        .map_err(|_| PreviewError::Invalid("invalid preview base64"))?;
    if png.len() > max_png {
        return Err(PreviewError::Invalid("decoded PNG is too large"));
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(24 * 1024 * 1024);
    let malformed = |_| PreviewError::Invalid("invalid preview PNG");
    let decoder = PngDecoder::with_limits(Cursor::new(png), limits).map_err(malformed)?;
    let rgba_bytes = u64::from(width) * u64::from(height) * 4;
    if decoder.dimensions() != (width, height) || decoder.total_bytes() > rgba_bytes {
        return Err(PreviewError::Invalid(
            "PNG does not fit its preview dimensions",
        ));
    }
    let pixels = DynamicImage::from_decoder(decoder)
        .map_err(malformed)?
        .into_rgba8();
    if pixels.len() as u64 != rgba_bytes {
        return Err(PreviewError::Invalid("invalid preview pixel length"));
    }
    Ok(pixels)
}

fn render_image(mut pixels: RgbaImage) -> Arc<RenderImage> {
    // GPUI's polychrome atlas takes straight-alpha BGRA, despite the buffer type's name.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new([image::Frame::new(pixels)]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    #[test]
    fn follow_files_history_preserves_usable_places_in_order() {
        let raw = serde_json::value::RawValue::from_string(r#"[
            null, {"range":{"start":5}}, {"path":"  "},
            {"path":"src/b.rs","range":{"start":9,"end":7},"action":"write"},
            {"path":"src/a.rs","range":{"start":2.5,"end":3},"action":"read"},
            {"path":"src/a.rs","range":{"start":2.0,"end":5},"action":"edit"},
            {"path":"/other/src/lib.rs"}
        ]"#.into()).unwrap();
        let places = decode_follow_history(&raw);
        assert_eq!(places, [
            FollowPlace { path: "src/b.rs".into(), range: Some([9, 9]), edited: true },
            FollowPlace { path: "src/a.rs".into(), range: None, edited: false },
            FollowPlace { path: "src/a.rs".into(), range: Some([2, 5]), edited: true },
            FollowPlace { path: "/other/src/lib.rs".into(), range: None, edited: false },
        ]);
    }

    fn svg() -> SvgRenderer {
        SvgRenderer::new(Arc::new(()))
    }

    fn file(image: DynamicImage, format: image::ImageFormat) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, format).unwrap();
        bytes.into_inner()
    }

    #[test]
    fn originals_decode_in_every_format_and_stop_at_the_tier() {
        use image::ImageFormat::{Bmp, Gif, Jpeg, Png, Tiff, WebP};
        for format in [Bmp, Gif, Jpeg, Png, Tiff, WebP] {
            let image = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(300, 100, image::Rgb([255, 0, 0])));
            let bytes = file(image, format);
            let whole = decode_original(bytes.clone(), 512, &svg()).unwrap();
            assert_eq!((whole.image.size(0).width.0, whole.span, whole.whole), (300, 1., true), "{format:?}");
            let [b, g, r, a] = whole.image.as_bytes(0).unwrap()[..4] else { unreachable!() };
            assert!(r > 250 && g < 5 && b < 5 && a == 255, "{format:?}: {:?}", [r, g, b, a]);
            let small = decode_original(bytes, 150, &svg()).unwrap();
            let size = small.image.size(0);
            assert_eq!((size.width.0, size.height.0, small.span, small.whole), (150, 50, 2., false), "{format:?}");
        }
    }

    #[test]
    fn a_drawing_fills_the_tier_on_its_longer_side() {
        let tall = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="40"><rect width="10" height="40" fill="blue"/></svg>"#;
        let preview = decode_original(tall.to_vec(), 200, &svg()).unwrap();
        let size = preview.image.size(0);
        assert_eq!((size.width.0, size.height.0), (50, 200));
        assert_eq!(preview.image.as_bytes(0).unwrap()[..4], [255, 0, 0, 255]);
    }

    #[test]
    fn a_file_that_is_no_image_is_unreadable() {
        for bytes in [&b"%PDF-1.7"[..], b"\x89PNG\r\n\x1a\n", b"<svg", b"fn main() {}"] {
            let error = decode_original(bytes.to_vec(), 128, &svg()).err().unwrap();
            assert!(matches!(error, PreviewError::Transport(TransportError::Server { code, .. }) if code == "unreadable"));
        }
    }

    #[test]
    fn a_drawing_reads_no_file_but_its_own() {
        let drawing = |inner: &str| format!(r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="http://www.w3.org/1999/xlink" width="4" height="4">{inner}</svg>"#);
        for inner in [r#"<image href="/dev/zero"/>"#, r#"<image width="4" x:href = '../a.png'/>"#, r#"<image href="&#47;dev/zero"/>"#,
            r#"<filter id="f"><feImage href="/dev/zero"/></filter>"#] {
            assert!(svg_reads_files(drawing(inner).as_bytes()), "{inner}");
            assert!(decode_original(drawing(inner).into_bytes(), 128, &svg()).is_err(), "{inner}");
        }
        let entity = format!(r#"<!DOCTYPE svg [<!ENTITY p "&#60;image href='/dev/zero'/>">]>{}"#, drawing("&p;"));
        assert!(svg_reads_files(entity.as_bytes()));
        for inner in [r##"<image href="data:image/png;base64,AA=="/><use href="#a"/>"##, r#"<a href="https://e.test/image"><text>image href</text></a>"#] {
            assert!(!svg_reads_files(drawing(inner).as_bytes()), "{inner}");
        }
    }

    #[test]
    fn media_paths_decode_only_file_urls() {
        assert_eq!(media_file("a%20b.png").as_deref(), Some("a%20b.png"));
        assert_eq!(media_file("file:///r/a%20b.png").as_deref(), Some("/r/a b.png"));
        assert_eq!(media_file("file://localhost/r/a.png").as_deref(), Some("/r/a.png"));
        assert_eq!(media_file("file:///r/%zz.png"), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_viewer_and_the_ssh_script_read_the_same_files_inside_the_root_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("it's a board");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a b.png"), b"inside").unwrap();
        std::fs::write(dir.path().join("out.png"), b"outside").unwrap();
        std::fs::write(root.join("big.png"), vec![1; MAX_PNG + 9]).unwrap();
        std::os::unix::fs::symlink(root.join("sub/a b.png"), root.join("in-link.png")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("out.png"), root.join("out-link.png")).unwrap();
        std::os::unix::fs::symlink(dir.path(), root.join("out-folder")).unwrap();
        let root = root.to_str().unwrap();
        let absolute = format!("{root}/sub/a b.png");
        let script = |path: &str| {
            let args = super::super::relay::read_image_command(root, path);
            let output = std::process::Command::new("/bin/sh").args(["-c", &args]).output().unwrap();
            output.status.success().then_some(output.stdout)
        };
        for path in ["sub/a b.png", "in-link.png", &absolute] {
            assert_eq!(read_image(root, path).ok().as_deref(), Some(&b"inside"[..]), "{path}");
            assert_eq!(script(path).as_deref(), Some(&b"inside"[..]), "{path}");
        }
        let outside = dir.path().join("out.png");
        for path in ["../out.png", "out-link.png", "out-folder/out.png", "sub", "gone.png", outside.to_str().unwrap()] {
            assert!(read_image(root, path).is_err(), "{path}");
            assert_eq!(script(path), None, "{path}");
        }
        assert!(read_image(root, "big.png").is_err());
        assert_eq!(script("big.png").unwrap().len(), MAX_PNG + 1);
    }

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
    fn a_code_line_that_the_host_shortened_says_that_it_goes_on() {
        let long = "x".repeat(CODE_COLUMNS);
        let wire = format!(r#"{{"opening":"test","rev":2,"totalLines":2,"startLine":1,"lines":["short","{long}"],
            "binary":false,"truncated":false,"truncatedLine":true}}"#);
        let preview = parse_object::<CodeReply>(wire.as_bytes()).unwrap().prepare("test", 2, None).unwrap();
        assert_eq!(preview.lines, ["short".to_owned(), format!("{long}…")]);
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

    #[test]
    fn a_mid_hunk_window_keeps_targets_separate_from_headers_and_missing_files() {
        let wire = br#"{"id":"obj_c","opening":"test","rev":2,"totalLines":306,"offset":300,
            "lines":["--- a/source","+++ /dev/null"," context","@@ -30 +30 @@","+next","-deleted"],
            "truncated":false,"worktree":"/linked worktree","targets":[
              {"path":"sub/name.txt","firstRow":0,"lineNumbers":[22,22,23,0,30],"missing":false},
              {"path":"deleted.txt","firstRow":5,"lineNumbers":[1],"missing":true}]}"#;
        let reply = || parse_object::<ChangesReply>(wire).unwrap();
        let preview = reply().prepare("obj_c", "test", 2, 300).unwrap();
        let nav = preview.changes.unwrap();
        assert_eq!(nav.worktree(), "/linked worktree");
        assert_eq!(nav.target(0), Some(("sub/name.txt", Some(22))));
        assert_eq!(nav.target(2), Some(("sub/name.txt", Some(23))));
        assert_eq!(nav.target(3), None);
        assert_eq!(nav.target(4), Some(("sub/name.txt", Some(30))));
        assert_eq!(nav.target(5), Some(("deleted.txt", None)));

        let mut overlap = reply();
        overlap.targets[1].first_row = 4;
        assert!(overlap.prepare("obj_c", "test", 2, 300).is_err());
        let mut header_target = reply();
        header_target.targets[0].line_numbers[3] = 24;
        assert!(header_target.prepare("obj_c", "test", 2, 300).is_err());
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
            natural_width: width,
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

    const TILE_FRAME: Frame = Frame {
        x: 10.25,
        y: -10.75,
        w: 5.5,
        h: 33.5,
    };

    fn tile_result() -> serde_json::Value {
        let mut rgba = [255, 0, 0, 255].repeat(3 * 14);
        rgba.extend([0, 0, 255, 255].repeat(3 * 3));
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&rgba, 3, 17, ExtendedColorType::Rgba8)
            .unwrap();
        serde_json::json!({
            "format": "png", "data": STANDARD.encode(png), "width": 3, "height": 17, "scale": 0.5,
            "canvasRect": {"x": 10, "y": -11, "w": 6, "h": 34},
            "objects": [{
                "id": "obj_tile", "type": "video", "state": "rendered",
                "pixelRect": {"x": 0, "y": 0, "w": 3, "h": 17}
            }]
        })
    }

    fn decode_tile(result: serde_json::Value) -> Result<Option<Arc<RenderImage>>, PreviewError> {
        let (canvas, scale) = tile_render_geometry(TILE_FRAME, 17).unwrap();
        let line = serde_json::json!({"id": RENDER_ID, "ok": true, "result": result});
        decode_tile_render(
            line.to_string().as_bytes(),
            "obj_tile",
            TILE_FRAME,
            canvas,
            scale,
            MAX_PNG,
        )
    }

    #[test]
    fn tile_render_requests_only_the_target_inline_and_fits_the_tier() {
        let (canvas, scale) = tile_render_geometry(TILE_FRAME, 17).unwrap();
        assert_eq!(render_pixel_size(canvas, scale), [3, 17]);
        let call = tile_render_request("brd_test", "obj_tile", scale);
        let params = &call["params"];
        assert_eq!(call["method"], "view.render");
        assert_eq!(params["board"], "brd_test");
        assert_eq!(params["target"], "obj_tile");
        assert_eq!(params["inline"], true);
        assert!(params.get("out").is_none());
        for kind in ["html", "video", "terminal", "shape", "arrow", "group"] {
            assert!(
                params["exclude"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|value| value == kind)
            );
        }
        let oversized = Frame {
            w: 30_000.,
            ..TILE_FRAME
        };
        assert!(tile_render_geometry(oversized, MAX_SIDE).is_none());
        let bounded = Frame { w: 1600., h: 800., ..TILE_FRAME };
        let (canvas, scale) = tile_render_geometry(bounded, MAX_SIDE).unwrap();
        assert_eq!(render_pixel_size(canvas, scale), [512, 256]);
    }

    #[test]
    fn tile_render_crops_host_title_at_fractional_offset_and_scale() {
        let image = decode_tile(tile_result()).unwrap().unwrap();
        assert_eq!(
            image.as_bytes(0).unwrap(),
            [255, 0, 0, 255].repeat(3 * 3).as_slice()
        );
    }

    #[test]
    fn tile_render_never_uses_placeholders_or_cross_tile_pixels() {
        let mut result = tile_result();
        result["data"] = "not a PNG".into();
        for state in ["placeholder", "failed"] {
            result["objects"][0]["state"] = state.into();
            assert!(decode_tile(result.clone()).unwrap().is_none());
        }
        let mut result = tile_result();
        result["objects"][0]["id"] = "obj_other".into();
        assert!(decode_tile(result).is_err());

        let mut result = tile_result();
        let mut other = result["objects"][0].clone();
        other["id"] = "obj_other".into();
        result["objects"].as_array_mut().unwrap().push(other);
        assert!(decode_tile(result).is_err());

        let (canvas, scale) = tile_render_geometry(TILE_FRAME, 17).unwrap();
        let unavailable = serde_json::json!({
            "id": RENDER_ID, "ok": false, "error": {"code": "unavailable", "message": "no app shows board brd_test: view.render requires a renderer"}
        });
        assert!(matches!(
            decode_tile_render(
                unavailable.to_string().as_bytes(),
                "obj_tile",
                TILE_FRAME,
                canvas,
                scale,
                MAX_PNG,
            ),
            Err(PreviewError::NoRenderer)
        ));
    }

    /// An app that took it for an agent's would answer its own window's request with a small picture.
    #[test]
    fn a_viewers_request_for_a_tiles_page_is_told_from_an_agents() {
        let request = tile_render_request("brd_test", "obj_tile", 0.5);
        let mut exclude: Vec<String> = serde_json::from_value(request["params"]["exclude"].clone()).unwrap();
        assert!(is_tile_preview(&exclude));
        exclude.pop();
        assert!(!is_tile_preview(&exclude) && !is_tile_preview(&[]));
    }

    #[test]
    fn tile_render_rejects_bad_geometry_before_decoding() {
        let mut result = tile_result();
        result["width"] = 129.into();
        assert!(matches!(
            decode_tile(result),
            Err(PreviewError::Invalid("invalid tile render geometry or format"))
        ));
        let mut result = tile_result();
        result["objects"][0]["pixelRect"]["y"] = 1.into();
        assert!(matches!(
            decode_tile(result),
            Err(PreviewError::Invalid("rendered tile bounds do not match the tile frame"))
        ));
    }
}
