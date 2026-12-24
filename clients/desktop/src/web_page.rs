//! One page in this viewer's own browser for an HTML or a video tile: what it is served, what it
//! may ask for, and how its pictures and the user's input travel.

use super::composer::{rfc3339, submission_id};
use super::file_open;
use super::web_engine::{Copied, Engine, Event, Fault, Lease, ORIGIN, Page, View, input, picture, within};
use super::web_message::{
    EXCERPT_BYTES, Gesture, Message, Permit, Place, Reply, Target, allowed_host, excerpt, set_state, submit,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use easl_desktop::browser_surface::{Input, Output, Picture};
use easl_desktop::{CodeRef, Link, TransportError, api_call, copy_host_file, media_file};
use gpui::{RenderImage, SharedString};
use image::ImageFormat;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use smol::{
    Executor, Timer,
    channel::{self, Receiver, Sender},
    future,
    lock::Semaphore,
};
use std::{
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

/// How much of a file one answer carries; the page asks for the rest of a video as it plays.
const CHUNK: u64 = 1024 * 1024;
/// The largest file a page loads whole, and the largest that it loads from an SSH host at all.
const WHOLE: u64 = 32 * 1024 * 1024;
/// The largest video copied from an SSH host: to play it, and only to show its first picture.
const PLAY_BYTES: u64 = 512 * 1024 * 1024;
const STILL_BYTES: u64 = 32 * 1024 * 1024;
/// How long a page gets to say that it has drawn, before it is shown as it is.
const SETTLE: Duration = Duration::from_secs(10);
const LIVE_SETTLE: Duration = Duration::from_secs(3);
/// How long a page that the user left may take over its last picture.
const LEAVE: Duration = Duration::from_secs(3);
/// Requests that a page has waiting at once, and those that run: Swift's `HtmlWorkQueue`.
const WAITING: usize = 68;
const RUNNING: usize = 4;
/// Input that waits for a page to load.
const EARLY: usize = 256;

macro_rules! kit {
    ($($path:literal)+) => {
        &[$(($path, include_bytes!(concat!("../../../resources/kit/", $path)) as &[u8])),+]
    };
}

/// The HTML kit, as the Mac app ships it.
const KIT: &[(&str, &[u8])] = kit! {
    "canvas-kit.css" "canvas-kit.js" "vendor/mermaid.min.js" "vendor/tailwindcss-browser.js"
    "vendor/katex/katex.min.css" "vendor/katex/katex.min.js"
    "vendor/katex/fonts/KaTeX_AMS-Regular.woff2" "vendor/katex/fonts/KaTeX_Caligraphic-Bold.woff2"
    "vendor/katex/fonts/KaTeX_Caligraphic-Regular.woff2" "vendor/katex/fonts/KaTeX_Fraktur-Bold.woff2"
    "vendor/katex/fonts/KaTeX_Fraktur-Regular.woff2" "vendor/katex/fonts/KaTeX_Main-Bold.woff2"
    "vendor/katex/fonts/KaTeX_Main-BoldItalic.woff2" "vendor/katex/fonts/KaTeX_Main-Italic.woff2"
    "vendor/katex/fonts/KaTeX_Main-Regular.woff2" "vendor/katex/fonts/KaTeX_Math-BoldItalic.woff2"
    "vendor/katex/fonts/KaTeX_Math-Italic.woff2" "vendor/katex/fonts/KaTeX_SansSerif-Bold.woff2"
    "vendor/katex/fonts/KaTeX_SansSerif-Italic.woff2" "vendor/katex/fonts/KaTeX_SansSerif-Regular.woff2"
    "vendor/katex/fonts/KaTeX_Script-Regular.woff2" "vendor/katex/fonts/KaTeX_Size1-Regular.woff2"
    "vendor/katex/fonts/KaTeX_Size2-Regular.woff2" "vendor/katex/fonts/KaTeX_Size3-Regular.woff2"
    "vendor/katex/fonts/KaTeX_Size4-Regular.woff2" "vendor/katex/fonts/KaTeX_Typewriter-Regular.woff2"
};

/// This browser's scroll bars take room and are light on some systems. A page's own rules win.
const SCROLLBARS: &str = "<style>:where(html) { scrollbar-color: #8888 transparent } :where(*) { scrollbar-width: thin }</style>\n";

/// Swift's `HtmlKit.document`.
fn document(html: &str) -> String {
    format!(
        "<!doctype html>\n<meta charset=\"utf-8\">\n\n\
         <meta name=\"viewport\" content=\"width=device-width\">\n\
         <meta name=\"color-scheme\" content=\"light dark\">\n\
         <link rel=\"stylesheet\" href=\"/kit/canvas-kit.css\">\n\
         <script src=\"/kit/canvas-kit.js\"></script>\n\
         <script src=\"/kit/vendor/tailwindcss-browser.js\"></script>\n{SCROLLBARS}{html}"
    )
}

const PLAYER: &str = r#"<!doctype html>
<meta charset="utf-8">
<style>
html, body { margin: 0; height: 100%; background: #000; overflow: hidden; }
video { display: block; width: 100%; height: 100%; outline: none; }
video::-webkit-media-controls-fullscreen-button { display: none; }
#play { position: fixed; inset: 0; margin: auto; width: 56px; height: 56px; border-radius: 50%;
  background: rgba(16, 16, 16, 0.72); }
#play path { fill: #ededed; }
</style>
<video id="video" playsinline preload="auto" disablepictureinpicture
  controlslist="nodownload nofullscreen noremoteplayback"></video>
<svg id="play" viewBox="0 0 56 56" style="display: none"><path d="M22 17v22l18-11z"/></svg>
<script>
const tile = /*tile*/;
const video = document.getElementById('video');
const play = document.getElementById('play');
const badge = (on) => { play.style.display = on ? 'block' : 'none'; };
let said = false;
const ready = (failed) => {
  if (said) return;
  said = true;
  badge(!tile.live && !failed);
  requestAnimationFrame(() => requestAnimationFrame(() => {
    webkit.messageHandlers.canvas.postMessage({ type: 'video.ready', failed });
  }));
};
video.loop = tile.loop;
video.muted = tile.muted;
video.controls = tile.live;
if (tile.poster) video.poster = '/poster';
video.addEventListener('error', () => ready(true));
video.addEventListener('loadeddata', () => {
  const at = Math.min(tile.at, Math.max(0, (video.duration || 0) - 1 / 600));
  if (!(at > 0)) return ready(false);
  video.requestVideoFrameCallback(() => ready(false));
  video.addEventListener('seeked', () => setTimeout(() => ready(false), 500), { once: true });
  video.currentTime = at;
}, { once: true });
addEventListener('dblclick', (event) => event.preventDefault(), true);
addEventListener('keydown', (event) => {
  if (event.ctrlKey || event.metaKey || event.altKey) return;
  const seek = (at) => { video.currentTime = Math.min(Math.max(0, at), video.duration || 0); };
  switch (event.key) {
    case ' ': if (!event.repeat) video.paused ? video.play() : video.pause(); break;
    case 'ArrowLeft': seek(video.currentTime - 5); break;
    case 'ArrowRight': seek(video.currentTime + 5); break;
    case 'Home': seek(0); break;
    case 'End': seek(video.duration); break;
    case 'm': video.muted = !video.muted; break;
    default: return;
  }
  event.preventDefault();
  event.stopPropagation();
}, true);
const leave = () => {
  video.pause();
  video.controls = false;
  badge(true);
  return new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(video.currentTime))));
};
video.src = '/media';
</script>
"#;

/// The user's selection in the page, but never a password.
const SELECTED: &str = "(() => { const field = document.activeElement; \
    if (field && typeof field.selectionStart === 'number' && field.type !== 'password') \
        return field.value.slice(field.selectionStart, field.selectionEnd); \
    return String(getSelection()); })()";

/// The tile a page is for, on one opening of its board.
#[derive(Clone)]
pub(super) struct Source {
    pub(super) link: Link,
    pub(super) board: String,
    pub(super) opening: Option<String>,
    pub(super) root: String,
    pub(super) id: String,
    /// The size of the tile's body at 100%.
    pub(super) size: [f64; 2],
}

impl Source {
    fn read(&self, reply: &Value) -> Option<Object> {
        Object::parse(reply, &self.root, matches!(self.link, Link::Relay(_)))
    }
}

/// Where the user left a page, for the next time it opens.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Memory {
    pub(super) scroll: f64,
    /// Seconds into a video.
    pub(super) time: Option<f64>,
}

/// What a page needs of the viewer.
pub(super) enum Act {
    /// The page left Esc to the board.
    Leave,
    Link(String),
    GoTo(Target, Sender<Reply>),
    /// A file under `root`, at a line, or as it was at `reference`.
    Open { path: String, root: String, line: usize, reference: Option<CodeRef>, reply: Sender<Reply> },
    Label(Option<SharedString>),
}

pub(super) enum Control {
    /// The board has the tile at another revision.
    Changed,
    Size([f64; 2]),
}

/// A tile's page, drawn.
pub(super) struct Drawn {
    pub(super) rev: u64,
    /// What it was drawn from: a tile at another revision with the same `key` looks the same.
    pub(super) key: u64,
    pub(super) image: Option<Arc<RenderImage>>,
    /// What the page is laid out at, in its own pixels.
    pub(super) size: [f64; 2],
    pub(super) label: Option<SharedString>,
    pub(super) memory: Memory,
}

#[derive(Clone, Debug, PartialEq)]
struct Html {
    html: String,
    allow: Vec<String>,
    /// The directory that the page's paths start from.
    root: String,
    /// What its excerpts are read at, instead of the files in `root`.
    reference: Option<CodeRef>,
}

#[derive(Clone, Debug, PartialEq)]
struct Video {
    path: String,
    poster: Option<String>,
    looped: bool,
    muted: bool,
    autoplay: bool,
    start: f64,
}

#[derive(Clone, Debug, PartialEq)]
enum Body {
    Html(Html),
    Video(Video),
}

/// A tile as the host has it now.
#[derive(Clone, Debug)]
struct Object {
    rev: u64,
    zoom: f64,
    body: Body,
    state: Map<String, Value>,
}

impl Object {
    fn parse(reply: &Value, root: &str, remote: bool) -> Option<Self> {
        let object = &reply["object"];
        let props = &object["props"];
        let text = |key: &str| props[key].as_str().filter(|text| !text.is_empty()).map(str::to_owned);
        let on = |key: &str| props[key] == true;
        let body = match object["type"].as_str()? {
            "html" => Body::Html(Html {
                html: text("html")?,
                // The page runs here, so a host that it names would be this machine's, not the board's.
                allow: if remote { Vec::new() } else {
                    props["allowNetwork"].as_array().into_iter().flatten().filter_map(Value::as_str)
                        .filter_map(allowed_host).collect()
                },
                root: match (text("ref"), text("root")) {
                    (None, Some(path)) => super::content_links::resolved(&path, root).into_owned(),
                    _ => root.to_owned(),
                },
                reference: text("ref").map(|name| CodeRef { name, sha: text("refSha") }),
            }),
            "video" => Body::Video(Video {
                path: text("path")?,
                poster: text("poster"),
                looped: on("loop"),
                muted: on("muted"),
                autoplay: on("autoplay"),
                start: props["startTime"].as_f64().filter(|start| *start >= 0.).unwrap_or(0.),
            }),
            _ => return None,
        };
        Some(Self {
            rev: object["rev"].as_u64()?,
            zoom: props["zoom"].as_f64().filter(|zoom| (0.1..=10.).contains(zoom)).unwrap_or(1.),
            body,
            state: props["state"].as_object().cloned().unwrap_or_default(),
        })
    }

    async fn load(source: &Source) -> Result<Self, Fault> {
        let reply = api_call(&source.link, "object.get", json!({"board": source.board, "id": source.id})).await
            .map_err(|_| Fault::Refused("Can't read tile".into()))?;
        source.read(&reply).ok_or_else(|| Fault::Refused("Can't read tile".into()))
    }

    fn key(&self, size: [f64; 2]) -> u64 {
        let mut hasher = DefaultHasher::new();
        format!("{:?}", self.body).hash(&mut hasher);
        Value::Object(self.state.clone()).to_string().hash(&mut hasher);
        [size[0], size[1], self.zoom].map(f64::to_bits).hash(&mut hasher);
        hasher.finish()
    }

    fn view(&self, size: [f64; 2], scale: Option<f64>) -> View {
        View { size: size.map(|side| side / self.zoom), scale: scale.map(|scale| scale * self.zoom) }
    }

    fn allow(&self) -> &[String] {
        match &self.body {
            Body::Html(html) => &html.allow,
            Body::Video(_) => &[],
        }
    }
}

/// A file's bytes, wherever they are read from.
#[derive(Clone)]
enum File {
    Disk(Arc<fs::File>, u64),
    Memory(Arc<Vec<u8>>),
}

impl File {
    fn size(&self) -> u64 {
        match self {
            Self::Disk(_, size) => *size,
            Self::Memory(bytes) => bytes.len() as u64,
        }
    }

    fn read(&self, at: u64, length: u64) -> io::Result<Vec<u8>> {
        match self {
            Self::Disk(file, _) => {
                let mut bytes = vec![0; length as usize];
                let mut done = 0;
                while done < bytes.len() {
                    match read_at(file, &mut bytes[done..], at + done as u64) {
                        Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                        Ok(count) => done += count,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(error) => return Err(error),
                    }
                }
                Ok(bytes)
            }
            Self::Memory(all) => Ok(all[at as usize..(at + length) as usize].to_vec()),
        }
    }
}

#[cfg(unix)]
fn read_at(file: &fs::File, buffer: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buffer, at)
}

#[cfg(windows)]
fn read_at(file: &fs::File, buffer: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buffer, at)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Missing {
    /// Outside the root it must be in.
    Refused,
    NotFound,
    TooLarge,
}

/// The regular file `path`, resolved against `root` and really inside it, or inside one of `others`.
fn confined(root: &Path, path: &Path, others: &[&Path]) -> Result<File, Missing> {
    let not_found = |_| Missing::NotFound;
    let root = fs::canonicalize(root).map_err(not_found)?;
    let file = fs::canonicalize(root.join(path)).map_err(not_found)?;
    let allowed = file.starts_with(&root)
        || others.iter().any(|dir| fs::canonicalize(dir).is_ok_and(|dir| file.starts_with(dir)));
    if !allowed {
        return Err(Missing::Refused);
    }
    let file = fs::File::open(file).map_err(not_found)?;
    let meta = file.metadata().map_err(not_found)?;
    if !meta.is_file() {
        return Err(Missing::NotFound);
    }
    Ok(File::Disk(Arc::new(file), meta.len()))
}

/// The file that a page's request path names: one under its root, else, as Swift allows for a
/// chart an agent just drew, an image at that absolute path in a temporary directory.
fn page_file(root: &str, path: &str) -> Result<File, Missing> {
    let relative = path.trim_start_matches('/');
    if relative.is_empty() || path.contains('\0') || relative.starts_with('~') {
        return Err(Missing::Refused);
    }
    let found = confined(Path::new(root), Path::new(relative), &[]);
    if !matches!(found, Err(Missing::NotFound | Missing::Refused)) {
        return found;
    }
    let absolute = Path::new(path);
    if file_open::media(path) != Some(file_open::Media::Image) {
        return confined(Path::new(root), absolute, &[]).or(found);
    }
    let temporary = env::temp_dir();
    confined(Path::new(root), absolute, &[&temporary, Path::new("/tmp"), Path::new("/var/tmp")]).or(found)
}

fn missing(error: easl_desktop::PreviewError) -> Missing {
    match error {
        easl_desktop::PreviewError::Transport(TransportError::Server { code, .. }) => match code.as_str() {
            "refused" => Missing::Refused,
            "too_large" => Missing::TooLarge,
            _ => Missing::NotFound,
        },
        _ => Missing::NotFound,
    }
}

/// The file `path` under `root` on the board's host, up to [`WHOLE`] from an SSH one.
async fn host_file(link: &Link, root: &str, path: &str) -> Result<File, Missing> {
    if matches!(link, Link::Relay(_)) {
        let mut bytes = Vec::new();
        let path = path.trim_start_matches('/');
        return match copy_host_file(link, root, path, WHOLE, &mut bytes, |_, _| {}).await {
            Ok(Some(_)) => Ok(File::Memory(Arc::new(bytes))),
            Ok(None) => Err(Missing::NotFound),
            Err(error) => Err(missing(error)),
        };
    }
    let (root, path) = (root.to_owned(), path.to_owned());
    smol::unblock(move || page_file(&root, &path)).await
}

fn copying(done: u64, total: u64) -> SharedString {
    format!("Copying {}%", (done * 100).checked_div(total).unwrap_or(100)).into()
}

fn megabytes(bytes: u64) -> SharedString {
    format!("{} MB", bytes.div_ceil(1024 * 1024)).into()
}

/// The video tile's file. From an SSH host it is copied first, which `label` follows.
async fn video_file(
    source: &Source, path: &str, lease: &Lease, limit: u64, label: impl Fn(SharedString),
) -> Result<File, SharedString> {
    let say = |error| match error {
        Missing::Refused => "Video path refused",
        Missing::NotFound => "Video not found",
        Missing::TooLarge => "Video too large",
    };
    if !matches!(source.link, Link::Relay(_)) {
        let path = media_file(path).ok_or("Video path refused")?.into_owned();
        let root = source.root.clone();
        return smol::unblock(move || confined(Path::new(&root), Path::new(&path), &[])).await
            .map_err(|error| say(error).into());
    }
    let from = (source.board.clone(), path.to_owned());
    if let Some(copied) = &*lease.copied().lock().unwrap()
        && copied.from == from
    {
        return Ok(File::Disk(copied.file.clone(), copied.size));
    }
    let name = lease.dir().join("video");
    let opened = smol::unblock(move || {
        let _ = fs::remove_file(&name);
        let file = fs::OpenOptions::new().read(true).write(true).create_new(true).open(&name)?;
        fs::remove_file(&name)?;
        Ok::<_, io::Error>((file.try_clone()?, file))
    }).await;
    let (file, to) = opened.map_err(|_| "No room for video")?;
    let mut to = smol::Unblock::new(to);
    let (mut shown, mut size) = (None, 0);
    let copied = copy_host_file(&source.link, &source.root, path, limit, &mut to, |done, total| {
        size = total;
        let percent = (done * 100).checked_div(total);
        if total <= limit && percent != shown {
            shown = percent;
            label(copying(done, total));
        }
    }).await;
    match copied {
        Ok(Some(size)) => {
            let file = Arc::new(file);
            *lease.copied().lock().unwrap() = Some(Copied { from, file: file.clone(), size });
            Ok(File::Disk(file, size))
        }
        Ok(None) => Err("Video needs --ssh".into()),
        Err(error) => Err(match missing(error) {
            Missing::TooLarge if limit < PLAY_BYTES && size <= PLAY_BYTES => megabytes(size),
            error => say(error).into(),
        }),
    }
}

fn mime(path: &str) -> &'static str {
    let extension = path.rsplit('/').next().and_then(|name| name.rsplit_once('.')).map(|(_, extension)| extension.to_ascii_lowercase());
    match extension.as_deref().unwrap_or_default() {
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "csv" => "text/csv",
        "txt" => "text/plain",
        "mp4" | "m4v" | "mov" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "tif" | "tiff" => "image/tiff",
        "bmp" => "image/bmp",
        "pdf" => "application/pdf",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => "application/octet-stream",
    }
}

/// The bytes that a `Range` header asks for of `size`, at most [`CHUNK`] of them: where they
/// start, and how many. None without a range that this can serve.
fn range(header: Option<&str>, size: u64) -> Option<(u64, u64)> {
    let (start, end) = header?.strip_prefix("bytes=")?.split_once('-')?;
    let start: u64 = start.parse().ok()?;
    let end = if end.is_empty() { size.checked_sub(1)? } else { end.parse::<u64>().ok()?.min(size.checked_sub(1)?) };
    (start <= end).then(|| (start, (end - start + 1).min(CHUNK)))
}

/// `%`-escapes in a request path, decoded.
fn decoded(path: &str) -> Option<String> {
    media_file(&format!("file://{path}")).map(|path| path.into_owned())
}

#[derive(Deserialize)]
struct Paused {
    #[serde(rename = "requestId")]
    id: String,
    request: Request,
    #[serde(rename = "frameId")]
    frame: String,
    #[serde(rename = "resourceType")]
    resource: String,
}

#[derive(Deserialize)]
struct Request {
    url: String,
    method: String,
    headers: Map<String, Value>,
}

/// A page with its tile, while it loads, draws or is used.
struct Session {
    page: Page,
    source: Source,
    /// The size of the tile's body now, at 100%.
    size: Mutex<[f64; 2]>,
    object: Mutex<Object>,
    video: Option<File>,
    /// Told what the page needs of the viewer. None for a page that is only drawn, which may
    /// read but never act for the user.
    acts: Option<Sender<Act>>,
    permit: Mutex<Permit>,
    memory: Mutex<Memory>,
    /// The script world of the page's main frame, which alone may call.
    world: Mutex<Option<u64>>,
    waiting: Mutex<usize>,
    running: Semaphore,
    /// State writes, in the order the page made them, and how many the host has not answered.
    writes: Sender<(Value, Sender<Reply>)>,
    writing: AtomicUsize,
}

impl Session {
    fn is_live(&self) -> bool {
        self.acts.is_some()
    }

    fn act(&self, act: Act) {
        if let Some(acts) = &self.acts {
            let _ = acts.try_send(act);
        }
    }

    fn path(&self) -> String {
        format!("/{}", self.source.id)
    }

    fn player(&self, video: &Video) -> String {
        let at = self.memory.lock().unwrap().time.unwrap_or(video.start);
        let tile = json!({
            "live": self.is_live(), "loop": video.looped, "muted": video.muted, "at": at, "poster": video.poster.is_some(),
        });
        PLAYER.replace("/*tile*/", &tile.to_string())
    }

    /// Answers one request of the page: with its document, the kit, or a file, or not at all.
    async fn answer(self: Arc<Self>, paused: Paused) {
        let Paused { id, request, frame, resource } = paused;
        let fail = |id: &str| self.page.post("Fetch.failRequest", json!({"requestId": id, "errorReason": "BlockedByClient"}));
        let path = request.url.strip_prefix(ORIGIN).filter(|path| path.starts_with('/'))
            .and_then(|path| decoded(path.split(['?', '#']).next().unwrap_or_default()));
        let main = resource == "Document" && frame == self.page.frame;
        let Some(path) = path.filter(|path| !main || *path == self.path()) else {
            if main {
                self.follow(&request.url);
            }
            return fail(&id);
        };
        if !matches!(request.method.as_str(), "GET" | "HEAD") {
            return self.fulfill(&id, 405, "text/plain", Vec::new(), &[]).await;
        }
        if path == self.path() {
            let body = self.object.lock().unwrap().body.clone();
            let page = match &body {
                Body::Html(html) => document(&html.html),
                Body::Video(video) => self.player(video),
            };
            return self.fulfill(&id, 200, "text/html", page.into_bytes(), &[]).await;
        }
        if let Some((_, bytes)) = path.strip_prefix("/kit/").and_then(|name| KIT.iter().find(|(kit, _)| *kit == name)) {
            let bytes = if path == "/kit/canvas-kit.js" {
                // The page's origin is not the Mac app's scheme.
                String::from_utf8_lossy(bytes).replace("'canvas-kit:'", "location.protocol").into_bytes()
            } else {
                bytes.to_vec()
            };
            return self.fulfill(&id, 200, mime(&path), bytes, &[]).await;
        }
        let _turn = self.running.acquire().await;
        let body = self.object.lock().unwrap().body.clone();
        let file = match body {
            Body::Video(video) => match path.as_str() {
                "/media" => self.video.clone().ok_or(Missing::NotFound),
                "/poster" => match video.poster.as_deref().and_then(media_file) {
                    Some(poster) => self.read(&self.source.root, &poster).await,
                    None => Err(Missing::NotFound),
                },
                _ => Err(Missing::NotFound),
            },
            Body::Html(html) => self.read(&html.root, &path).await,
        };
        let Ok(file) = file else {
            return self.fulfill(&id, 404, "text/plain", b"not found".to_vec(), &[]).await;
        };
        let size = file.size();
        let header = request.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("range")).and_then(|(_, value)| value.as_str());
        let part = range(header, size);
        if header.is_some() && part.is_none() {
            return self.fulfill(&id, 416, "text/plain", Vec::new(), &[("Content-Range", format!("bytes */{size}"))]).await;
        }
        let (start, length) = part.unwrap_or((0, size));
        if length > WHOLE {
            return fail(&id);
        }
        let Ok(bytes) = smol::unblock(move || file.read(start, length)).await else {
            return fail(&id);
        };
        let kind = if path == "/media" { "video/mp4" } else { mime(&path) };
        let ranges = ("Accept-Ranges", "bytes".to_owned());
        if part.is_some() {
            let content = ("Content-Range", format!("bytes {start}-{}/{size}", start + length - 1));
            self.fulfill(&id, 206, kind, bytes, &[ranges, content]).await;
        } else {
            self.fulfill(&id, 200, kind, bytes, &[ranges]).await;
        }
    }

    async fn read(&self, root: &str, path: &str) -> Result<File, Missing> {
        host_file(&self.source.link, root, path).await
    }

    async fn fulfill(&self, id: &str, status: u16, kind: &str, body: Vec<u8>, headers: &[(&str, String)]) {
        let mut list = vec![json!({"name": "Content-Type", "value": kind}), json!({"name": "Cache-Control", "value": "no-store"})];
        list.extend(headers.iter().map(|(name, value)| json!({"name": name, "value": value})));
        let body = smol::unblock(move || STANDARD.encode(body)).await;
        // Waiting for each answer keeps a page's files from piling up on the pipe.
        let _ = self.page.call("Fetch.fulfillRequest", json!({
            "requestId": id, "responseCode": status, "responseHeaders": list, "body": body,
        })).await;
    }

    /// A web link that the user just clicked opens where the notes' links do.
    fn follow(&self, url: &str) {
        let web = ["http://", "https://"].iter().any(|scheme| url.starts_with(scheme)) && !url.starts_with(ORIGIN);
        if web && self.permit.lock().unwrap().clicked(Instant::now()) {
            self.act(Act::Link(url.to_owned()));
        }
    }

    /// Runs one message of the page and settles its promise there.
    async fn message(self: Arc<Self>, world: u64, payload: String) {
        let Ok((id, message)) = serde_json::from_str::<(u64, Value)>(&payload) else { return };
        let admitted = {
            let mut waiting = self.waiting.lock().unwrap();
            let room = *waiting < WAITING;
            *waiting += usize::from(room);
            room
        };
        let reply = if admitted {
            let reply = match Message::parse(&message) {
                Ok(message) => self.handle(message).await,
                Err(error) => Err(error),
            };
            *self.waiting.lock().unwrap() -= 1;
            reply
        } else {
            Err("too many outstanding requests".into())
        };
        let (value, error) = match reply {
            Ok(value) => (value, Value::Null),
            Err(error) => (Value::Null, error.into()),
        };
        self.page.post("Runtime.evaluate", json!({"expression": format!("__easlReply({id},{value},{error})"), "contextId": world}));
    }

    /// Spends the user's last click or key on what the page asks for now.
    fn permitted(&self, navigation: bool) -> bool {
        self.permit.lock().unwrap().spend(Instant::now(), navigation)
    }

    async fn handle(&self, message: Message) -> Reply {
        if !self.is_live() && matches!(message, Message::Open(_) | Message::Set(..) | Message::Submit(_) | Message::Send | Message::GoTo(_)) {
            return Err("malformed message: not available while the page renders offscreen".into());
        }
        match message {
            Message::Rendered(scroll) => {
                if let Some(scroll) = scroll {
                    self.memory.lock().unwrap().scroll = scroll;
                }
                Ok(json!({}))
            }
            Message::State(key) => {
                let object = self.object.lock().unwrap();
                Ok(json!({"value": match key {
                    Some(key) => object.state.get(&key).cloned().unwrap_or(Value::Null),
                    None => Value::Object(object.state.clone()),
                }}))
            }
            Message::Set(key, value) => {
                let written = {
                    let mut object = self.object.lock().unwrap();
                    object.state = set_state(&object.state, &key, &value)?;
                    self.write(json!({key: value}))
                };
                written.recv().await.unwrap_or_else(|_| Err("cancelled".into())).map(|_| json!({}))
            }
            Message::Submit(keys) => {
                if !self.permitted(false) {
                    return Err("Submit requires a fresh native click or key".into());
                }
                let id = submission_id();
                let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |now| now.as_secs());
                let (before, written) = {
                    let mut object = self.object.lock().unwrap();
                    let (next, patch) = submit(&object.state, &keys, &id, &rfc3339(now as i64))?;
                    (std::mem::replace(&mut object.state, next), self.write(patch))
                };
                let written = written.recv().await.unwrap_or_else(|_| Err("cancelled".into()));
                if let Err(error) = written {
                    self.object.lock().unwrap().state = before;
                    return Err(error);
                }
                Ok(json!({"id": id}))
            }
            // The board's API has no call for a page's message: `agent.prompt` would send it as
            // the user's own words.
            Message::Send => Err("canvasKit.send is unsupported on this host: use canvasKit.submit".into()),
            Message::GoTo(target) => {
                if !self.permitted(true) {
                    return Err("object.goTo requires a fresh native click or Enter".into());
                }
                let (reply, answer) = channel::bounded(1);
                self.act(Act::GoTo(target, reply));
                answer.recv().await.unwrap_or_else(|_| Err("navigation is unavailable".into()))
            }
            Message::Excerpt(place) => Ok(self.excerpt(&place).await?.1),
            Message::Open(place) => {
                let (path, found) = self.excerpt(&place).await?;
                if found["lines"].as_array().is_none_or(Vec::is_empty) {
                    return Err(found["reason"].as_str().map_or_else(|| format!("{path} not found"), str::to_owned));
                }
                let line = match (place.lines, &place.symbol) {
                    (Some((start, _)), _) => start,
                    _ => found["start"].as_u64().map_or(1, |line| line as usize),
                };
                let Body::Html(html) = self.object.lock().unwrap().body.clone() else { return Err("not allowed".into()) };
                let (reply, answer) = channel::bounded(1);
                self.act(Act::Open { path, root: html.root, line, reference: html.reference, reply });
                answer.recv().await.unwrap_or_else(|_| Err("cancelled".into()))
            }
        }
    }

    async fn excerpt(&self, place: &Place) -> Reply<(String, Value)> {
        let path = place.relative()?;
        let Body::Html(html) = self.object.lock().unwrap().body.clone() else { return Err("not allowed".into()) };
        let _turn = self.running.acquire().await;
        let file = if let Some(reference) = &html.reference {
            let commit = reference.sha.as_ref().unwrap_or(&reference.name);
            self.committed(&html.root, commit, &path).await.ok_or_else(|| format!("{path} not found at {}", commit.chars().take(7).collect::<String>()))
        } else {
            match self.read(&html.root, &path).await {
                Ok(file) if file.size() > EXCERPT_BYTES => Err(format!("{path} is larger than 4 MB")),
                Ok(file) => smol::unblock(move || file.read(0, file.size())).await.map_err(|_| format!("{path} is unreadable")),
                Err(Missing::Refused) => return Err(format!("{path} is outside the board root")),
                Err(_) => Err(format!("{path} not found")),
            }
        };
        let place = place.clone();
        Ok(smol::unblock(move || {
            let shown = excerpt(&place, &path, file);
            (path, shown)
        }).await)
    }

    /// `path` as it was at `commit`, on a board whose files are on this machine.
    async fn committed(&self, root: &str, commit: &str, path: &str) -> Option<Vec<u8>> {
        if matches!(self.source.link, Link::Relay(_)) || commit.starts_with('-') {
            return None;
        }
        let mut git = smol::process::Command::new("git");
        git.args(["-C", root, "cat-file", "blob", &format!("{commit}:./{path}")])
            .env("GIT_OPTIONAL_LOCKS", "0").stdin(smol::process::Stdio::null()).stderr(smol::process::Stdio::null())
            .kill_on_drop(true);
        let output = within(Duration::from_secs(5), git.output()).await?.ok()?;
        (output.status.success() && output.stdout.len() as u64 <= EXCERPT_BYTES).then_some(output.stdout)
    }

    /// Queues a merge into the tile's state on the host.
    fn write(&self, state: Value) -> Receiver<Reply> {
        let (reply, written) = channel::bounded(1);
        self.writing.fetch_add(1, Ordering::SeqCst);
        let _ = self.writes.try_send((state, reply));
        written
    }

    async fn write_all(self: Arc<Self>, writes: Receiver<(Value, Sender<Reply>)>) {
        while let Ok((state, reply)) = writes.recv().await {
            let mut params = json!({"board": self.source.board, "id": self.source.id, "props": {"state": state}});
            if let Some(opening) = &self.source.opening {
                params["opening"] = opening.as_str().into();
            }
            let written = api_call(&self.source.link, "object.update", params).await;
            let last = self.writing.fetch_sub(1, Ordering::SeqCst) == 1;
            let _ = reply.try_send(match written {
                Ok(answer) => {
                    if last && let Some(next) = self.source.read(&answer) {
                        self.adopt(next);
                    }
                    Ok(answer)
                }
                Err(TransportError::Server { message, .. }) => Err(message),
                Err(error) => Err(error.to_string()),
            });
        }
    }

    async fn refresh(&self) {
        if let Ok(next) = Object::load(&self.source).await
            && self.writing.load(Ordering::SeqCst) == 0
        {
            self.adopt(next);
        }
    }

    /// Follows the tile to a newer revision: a new page loads, and new state is told to the old one.
    fn adopt(&self, next: Object) {
        let (reload, state) = {
            let mut object = self.object.lock().unwrap();
            if next.rev <= object.rev {
                return;
            }
            let reload = next.body != object.body;
            if next.zoom != object.zoom {
                self.page.resize(next.view(*self.size.lock().unwrap(), None));
            }
            let state = (next.state != object.state).then(|| Value::Object(next.state.clone()));
            *object = next;
            (reload, state)
        };
        if reload {
            self.permit.lock().unwrap().reset();
            self.page.load(&self.path());
        } else if let Some(state) = state {
            self.page.post("Runtime.evaluate", json!({"expression": format!("window.canvasKit?.receiveState({state})")}));
        }
    }

    /// What every page does, drawn or live, with its events. The rest go back to the caller.
    fn event(self: &Arc<Self>, event: Event, tasks: &Executor<'static>) -> Option<Told> {
        #[derive(Deserialize)]
        struct Called {
            name: String,
            payload: String,
            #[serde(rename = "executionContextId")]
            world: u64,
        }
        match event.method.as_str() {
            "Fetch.requestPaused" => {
                tasks.spawn(self.clone().answer(event.params()?)).detach();
            }
            "Runtime.executionContextCreated" => {
                let params: Value = event.params()?;
                let context = &params["context"];
                if context["auxData"]["isDefault"] == true && context["auxData"]["frameId"] == self.page.frame.as_str() {
                    *self.world.lock().unwrap() = context["id"].as_u64();
                }
            }
            "Runtime.bindingCalled" => {
                let Called { name, payload, world } = event.params()?;
                if name == "easlWatch" {
                    let (kind, used): (String, bool) = serde_json::from_str(&payload).ok()?;
                    return Some(if kind == "wheel" { Told::Wheel { used } } else { Told::Escape { used } });
                }
                if *self.world.lock().unwrap() != Some(world) {
                    return None;
                }
                // Only the player's page, which is this viewer's own, says this.
                if self.video.is_some() {
                    let (_, message) = serde_json::from_str::<(u64, Value)>(&payload).ok()?;
                    return (message["type"] == "video.ready").then(|| Told::Ready { failed: message["failed"] == true });
                }
                let ready = payload.contains("\"view.rendered\"");
                tasks.spawn(self.clone().message(world, payload)).detach();
                return ready.then_some(Told::Ready { failed: false });
            }
            "Page.windowOpen" => {
                let params: Value = event.params()?;
                self.follow(params["url"].as_str()?);
            }
            "Page.javascriptDialogOpening" => {
                // As in Swift's web view, a page's alerts do nothing and its questions say no.
                let params: Value = event.params()?;
                self.page.post("Page.handleJavaScriptDialog", json!({"accept": params["type"] == "beforeunload"}));
            }
            "Page.loadEventFired" => {
                let scroll = self.memory.lock().unwrap().scroll;
                if scroll > 0. && self.video.is_none() {
                    self.page.post("Runtime.evaluate", json!({"expression": format!("window.canvasKit?.restoreScroll({scroll})")}));
                }
            }
            "Inspector.targetCrashed" => return Some(Told::Crashed),
            "Page.screencastFrame" => return Some(Told::Frame(event)),
            _ => {}
        }
        None
    }
}

enum Told {
    Ready { failed: bool },
    /// Whether the page used the last wheel event, or the Esc, itself.
    Wheel { used: bool },
    Escape { used: bool },
    Frame(Event),
    Crashed,
}

struct Opened {
    session: Arc<Session>,
    label: Option<SharedString>,
    writes: Receiver<(Value, Sender<Reply>)>,
}

/// Opens the tile's page and starts loading it.
async fn open(
    lease: Lease, source: Source, object: Object, scale: Option<f64>, memory: Memory, acts: Option<Sender<Act>>,
    label: impl Fn(SharedString),
) -> Result<Opened, Fault> {
    let (mut video, mut problem) = (None, None);
    if let Body::Video(tile) = &object.body {
        let limit = if acts.is_some() { PLAY_BYTES } else { STILL_BYTES };
        match video_file(&source, &tile.path, &lease, limit, label).await {
            Ok(file) => video = Some(file),
            Err(reason) if tile.poster.is_some() && acts.is_none() => {
                video = Some(File::Memory(Arc::default()));
                problem = Some(reason);
            }
            Err(reason) => return Err(Fault::Refused(reason.to_string())),
        }
    }
    let page = Page::open(lease, object.view(source.size, scale), object.allow()).await?;
    let (send, writes) = channel::unbounded();
    let session = Arc::new(Session {
        page,
        size: Mutex::new(source.size),
        source,
        object: Mutex::new(object),
        video,
        acts,
        permit: Mutex::default(),
        memory: Mutex::new(memory),
        world: Mutex::new(None),
        waiting: Mutex::new(0),
        running: Semaphore::new(RUNNING),
        writes: send,
        writing: AtomicUsize::new(0),
    });
    session.page.load(&session.path());
    Ok(Opened { session, label: problem, writes })
}

/// Draws the tile's page once, without anyone using it. With `known`, the key of what the viewer
/// has already, it draws nothing if the page still looks like that.
pub(super) async fn still(
    engine: &Engine, source: Source, scale: f64, display: f32, memory: Memory, known: Option<u64>,
    label: impl Fn(SharedString),
) -> Result<Drawn, Fault> {
    let object = Object::load(&source).await?;
    let (rev, key) = (object.rev, object.key(source.size));
    let size = object.view(source.size, None).size;
    if known == Some(key) {
        return Ok(Drawn { rev, key, image: None, size, label: None, memory });
    }
    let opened = open(engine.lease(display).await?, source, object, Some(scale), memory, None, label).await?;
    let Opened { session, label, writes: _writes } = opened;
    let tasks = Executor::new();
    let drawn = tasks.run(async {
        let settled = within(SETTLE, async {
            loop {
                match session.page.event().await {
                    None => return Err(Fault::Gone),
                    Some(event) => match session.event(event, &tasks) {
                        Some(Told::Ready { failed }) => return Ok(failed),
                        Some(Told::Crashed) => return Err(Fault::Gone),
                        _ => {}
                    },
                }
            }
        }).await;
        let failed = settled.transpose()?.unwrap_or(false);
        // The page's requests are answered while it draws, so that a picture is never waited for.
        let image = future::or(async { Some(session.page.capture().await) }, async {
            while let Some(event) = session.page.event().await {
                session.event(event, &tasks);
            }
            None
        }).await.ok_or(Fault::Gone)??;
        Ok((image, failed))
    }).await;
    drop(tasks);
    let (image, failed) = drawn?;
    let label = label.or(failed.then(|| "Can't play video".into()));
    Ok(Drawn { rev, key, image: Some(image), size, label, memory })
}

/// The viewer's side of a page that someone uses.
pub(super) struct Wires {
    pub(super) input: Receiver<Input>,
    /// The other end of `input`, which tells when the user left.
    pub(super) sender: Sender<Input>,
    pub(super) output: Sender<Output>,
    pub(super) acts: Sender<Act>,
    pub(super) control: Receiver<Control>,
}

/// Runs the tile's page until the viewer closes `input`, and then draws it as the user left it.
/// None if it had not drawn yet.
pub(super) async fn live(
    engine: &Engine, source: Source, display: f32, memory: Memory, wires: Wires,
) -> Result<Option<Drawn>, Fault> {
    let Wires { input: inputs, sender, output, acts, control } = wires;
    let label = {
        let acts = acts.clone();
        move |label| drop(acts.try_send(Act::Label(Some(label))))
    };
    let opening = async {
        let object = Object::load(&source).await?;
        let video = match &object.body {
            Body::Video(video) => Some(video.autoplay),
            Body::Html(_) => None,
        };
        let opened = open(engine.lease(display).await?, source, object, None, memory, Some(acts.clone()), label).await?;
        Ok(Some((opened, video)))
    };
    let left = async {
        sender.closed().await;
        Ok(None)
    };
    let Some((Opened { session, writes, .. }, video)) = future::or(opening, left).await? else { return Ok(None) };
    let _ = acts.try_send(Act::Label(None));
    let tasks: Executor<'static> = Executor::new();
    tasks.spawn(session.clone().write_all(writes)).detach();
    let (frames, shown) = channel::unbounded();
    tasks.spawn(present(session.clone(), shown, output.clone())).detach();
    let ended = tasks.run(run(&session, &tasks, inputs, output, control, frames, video)).await;
    let drawn = match ended {
        Ok(true) => tasks.run(future::or(async {
            within(LEAVE, leave(&session, video.is_some())).await.unwrap_or(Err(Fault::Slow))
        }, async {
            while let Some(event) = session.page.event().await {
                session.event(event, &tasks);
            }
            Err(Fault::Gone)
        })).await.map(Some),
        ended => ended.map(|_| None),
    };
    drop(tasks);
    drawn
}

/// The page as the user left it, with a video paused where it was.
async fn leave(session: &Session, video: bool) -> Result<Drawn, Fault> {
    session.page.post("Page.stopScreencast", json!({}));
    if video {
        let time = session.page.evaluate("leave()").await?.as_f64();
        session.memory.lock().unwrap().time = time;
    }
    let image = session.page.capture().await?;
    let object = session.object.lock().unwrap();
    let memory = *session.memory.lock().unwrap();
    let size = *session.size.lock().unwrap();
    Ok(Drawn {
        rev: object.rev,
        key: object.key(size),
        image: Some(image),
        size: object.view(size, None).size,
        label: None,
        memory,
    })
}

/// Serves the page until the user leaves it: then whether it had drawn.
async fn run(
    session: &Arc<Session>, tasks: &Executor<'static>, inputs: Receiver<Input>, output: Sender<Output>,
    control: Receiver<Control>, frames: Sender<Event>, video: Option<bool>,
) -> Result<bool, Fault> {
    enum Step {
        Input(Option<Input>),
        Control(Option<Control>),
        Event(Option<Event>),
        Settled,
    }
    let page = &session.page;
    // Until the page has drawn, the tile's still stays up and the user's input waits.
    let (mut ready, mut early) = (false, Vec::new());
    let mut wheel = Wheels::default();
    let mut crashes = 0;
    let settle = Instant::now() + LIVE_SETTLE;
    loop {
        let step = future::or(
            future::or(async { Step::Input(inputs.recv().await.ok()) }, async { Step::Control(control.recv().await.ok()) }),
            future::or(async { Step::Event(page.event().await) }, async {
                if ready {
                    future::pending::<()>().await;
                }
                Timer::at(settle).await;
                Step::Settled
            }),
        ).await;
        let told = match step {
            Step::Input(None) => return Ok(ready),
            Step::Input(Some(input)) if !ready => {
                if early.len() < EARLY {
                    early.push(input);
                }
                None
            }
            Step::Input(Some(input)) => {
                send(session, input, &mut wheel).await;
                None
            }
            Step::Control(Some(Control::Size(size))) => {
                *session.size.lock().unwrap() = size;
                let view = session.object.lock().unwrap().view(size, None);
                page.resize(view);
                None
            }
            Step::Control(_) => {
                let session = session.clone();
                tasks.spawn(async move { session.refresh().await }).detach();
                None
            }
            Step::Event(None) => return Err(Fault::Gone),
            Step::Event(Some(event)) => session.event(event, tasks),
            Step::Settled => Some(Told::Ready { failed: false }),
        };
        match told {
            Some(Told::Ready { failed: true }) => return Err(Fault::Refused("Can't play video".into())),
            Some(Told::Ready { .. }) if !ready => {
                ready = true;
                // A film's frames are cheaper as JPEG; text keeps its edges only as PNG.
                let format = if video.is_some() { json!({"format": "jpeg", "quality": 90}) } else { json!({"format": "png"}) };
                page.post("Page.startScreencast", format);
                if let Some(autoplay) = video {
                    // The click that opened a video plays it, and is not one on its controls.
                    let mouse = |input: &Input| matches!(input, Input::Event(event) if event["kind"] == "mouse");
                    if autoplay || early.iter().any(mouse) {
                        page.post("Runtime.evaluate", json!({"expression": "video.play()", "userGesture": true}));
                    }
                    early.retain(|input| !mouse(input));
                }
                for input in early.drain(..) {
                    send(session, input, &mut wheel).await;
                }
            }
            Some(Told::Wheel { used }) => {
                if let Some(gesture) = wheel.told(used) {
                    let _ = output.send(Output::ScrollUnhandled(gesture)).await;
                }
            }
            Some(Told::Escape { used: false }) => session.act(Act::Leave),
            Some(Told::Frame(frame)) => {
                let _ = frames.try_send(frame);
            }
            Some(Told::Crashed) => {
                crashes += 1;
                if crashes > 2 {
                    return Err(Fault::Gone);
                }
                session.permit.lock().unwrap().reset();
                page.load(&session.path());
            }
            _ => {}
        }
    }
}

/// Which wheel gesture still waits for the page to say whether it scrolls: only its first event
/// decides who owns it.
#[derive(Default)]
struct Wheels {
    asked: Option<u64>,
    last: u64,
}

impl Wheels {
    fn sent(&mut self, event: &Value) {
        if let Some(gesture) = event["gesture"].as_u64()
            && gesture != self.last
        {
            self.last = gesture;
            self.asked = Some(gesture);
        }
    }

    /// The gesture that the board takes over, once the page has `used` its first event or not.
    fn told(&mut self, used: bool) -> Option<u64> {
        self.asked.take().filter(|_| !used)
    }
}

async fn send(session: &Session, event: Input, wheel: &mut Wheels) {
    let page = &session.page;
    let mut post = |event: &Value| {
        let Some((method, params)) = input(event) else { return };
        let gesture = match (event["kind"].as_str(), event["action"].as_str()) {
            (Some("mouse"), Some("down")) => Some(Gesture::Click),
            (Some("key"), Some("down")) if event["repeat"] != true => {
                Some(if event["plain"] == "\r" { Gesture::Enter } else { Gesture::Key })
            }
            _ => None,
        };
        if let Some(gesture) = gesture {
            session.permit.lock().unwrap().arm(Instant::now(), gesture);
        }
        if event["kind"] == "scroll" {
            wheel.sent(event);
        }
        page.post(method, params);
    };
    match event {
        Input::Event(event) => post(&event),
        Input::ScrollEnd(events) => events.iter().for_each(post),
        Input::Copy(reply) => {
            if let Ok(Value::String(text)) = page.evaluate(SELECTED).await
                && !text.is_empty()
            {
                let _ = reply.try_send(text);
            }
        }
        // Keys after a paste wait for it.
        Input::Paste(read) => {
            if let Some(text) = within(Duration::from_secs(2), read).await.flatten().filter(|text| !text.is_empty()) {
                page.post("Input.insertText", json!({"text": text}));
            }
        }
        Input::Answer(_) => {}
    }
}

/// Shows the page's frames. Each is acknowledged once the viewer has painted it, so a page that
/// nobody sees draws nothing more, and one that is at rest sends nothing.
async fn present(session: Arc<Session>, frames: Receiver<Event>, output: Sender<Output>) {
    #[derive(Deserialize)]
    struct Sent {
        #[serde(rename = "sessionId")]
        id: u64,
        metadata: Metadata,
    }
    #[derive(Deserialize)]
    struct Metadata {
        #[serde(rename = "deviceWidth")]
        width: f64,
        #[serde(rename = "deviceHeight")]
        height: f64,
    }
    let format = if session.video.is_some() { ImageFormat::Jpeg } else { ImageFormat::Png };
    let acknowledge = |id: u64| session.page.post("Page.screencastFrameAck", json!({"sessionId": id}));
    while let Ok(mut frame) = frames.recv().await {
        while let Ok(newer) = frames.try_recv() {
            if let Some(Sent { id, .. }) = frame.params() {
                acknowledge(id);
            }
            frame = newer;
        }
        let Some(Sent { id, metadata }) = frame.params() else { continue };
        let image = smol::unblock(move || picture(frame.json(), format)).await;
        if let Some(image) = image {
            let (painted, done) = channel::bounded(1);
            let picture = Picture { image, size: [metadata.width, metadata.height], painted };
            if output.send(Output::Picture(picture)).await.is_err() {
                return;
            }
            let _ = done.recv().await;
        }
        acknowledge(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_outside_the_root_are_refused_however_they_are_reached() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("board");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/clip.mp4"), "inside").unwrap();
        fs::write(dir.path().join("secret.mp4"), "outside").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("secret.mp4"), root.join("link.mp4")).unwrap();
        let open = |path: &str| confined(&root, Path::new(path), &[]);
        let file = open("sub/../sub/clip.mp4").unwrap_or_else(|_| panic!("a file inside the root"));
        assert_eq!((file.size(), file.read(2, 3).unwrap()), (6, b"sid".to_vec()));
        assert!(open(root.join("sub/clip.mp4").to_str().unwrap()).is_ok());
        for path in ["../secret.mp4", dir.path().join("secret.mp4").to_str().unwrap(), "link.mp4"] {
            assert!(matches!(open(path), Err(Missing::Refused)), "{path}");
        }
        assert!(matches!(open("sub"), Err(Missing::NotFound)), "a directory");
        // A page may also show an image that an agent drew in a temporary directory, but no other file there.
        fs::write(dir.path().join("chart.png"), "chart").unwrap();
        let root = root.to_str().unwrap();
        assert!(page_file(root, dir.path().join("chart.png").to_str().unwrap()).is_ok());
        assert!(page_file(root, dir.path().join("secret.mp4").to_str().unwrap()).is_err());
        assert!(page_file(root, "/etc/passwd").is_err());
        assert!(page_file(root, "/../secret.mp4").is_err());
    }

    #[test]
    fn ranges_stay_inside_the_file_and_one_answer() {
        assert_eq!(range(Some("bytes=0-"), 10), Some((0, 10)));
        assert_eq!(range(Some("bytes=4-6"), 10), Some((4, 3)));
        assert_eq!(range(Some("bytes=4-600"), 10), Some((4, 6)));
        assert_eq!(range(Some("bytes=5-"), 3 * CHUNK), Some((5, CHUNK)));
        for header in ["bytes=10-", "bytes=6-4", "bytes=-5", "bytes=a-b", "items=0-1"] {
            assert_eq!(range(Some(header), 10), None, "{header}");
        }
        assert_eq!(range(Some("bytes=0-"), 0), None);
    }

    #[test]
    fn a_wheel_gesture_is_the_boards_only_if_the_page_leaves_its_first_event() {
        let mut wheels = Wheels::default();
        let event = |gesture: u64| json!({"kind": "scroll", "gesture": gesture});
        wheels.sent(&event(1));
        assert_eq!(wheels.told(false), Some(1));
        assert_eq!(wheels.told(false), None, "one gesture was handed over twice");
        wheels.sent(&event(2));
        assert_eq!(wheels.told(true), None);
        wheels.sent(&event(2));
        assert_eq!(wheels.told(false), None, "a page that reached its end lost the gesture it had");
    }

    #[test]
    fn a_page_on_another_host_gets_no_network_and_its_key_follows_what_it_shows() {
        let reply = |rev: u64, state: Value| json!({"object": {"type": "html", "rev": rev, "props": {
            "html": "<p>", "allowNetwork": ["localhost:3000", "http://no"], "root": "sub", "state": state}}});
        let here = Object::parse(&reply(1, json!({})), "/r", false).unwrap();
        assert_eq!(here.allow(), ["localhost:3000"]);
        assert!(matches!(&here.body, Body::Html(html) if html.root == "/r/sub"));
        assert!(Object::parse(&reply(1, json!({})), "/r", true).unwrap().allow().is_empty());
        let size = [100., 50.];
        let moved = Object::parse(&reply(2, json!({})), "/r", false).unwrap();
        assert_eq!(here.key(size), moved.key(size), "a moved tile is drawn again");
        let changed = Object::parse(&reply(2, json!({"a": 1})), "/r", false).unwrap();
        assert_ne!(here.key(size), changed.key(size));
    }

    #[test]
    fn the_kit_has_every_file_of_the_mac_app() {
        fn walk(dir: &Path, root: &Path, found: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, root, found);
                } else if path.extension().is_some_and(|extension| extension != "txt") {
                    found.push(path.strip_prefix(root).unwrap().to_str().unwrap().replace('\\', "/"));
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources/kit");
        let mut found = Vec::new();
        walk(&root, &root, &mut found);
        found.retain(|file| !KIT.iter().any(|(kit, _)| kit == file));
        assert!(found.is_empty(), "pages cannot load {found:?}");
        let script = KIT.iter().find(|(name, _)| *name == "canvas-kit.js").unwrap().1;
        assert!(String::from_utf8_lossy(script).contains("url.protocol !== 'canvas-kit:'"));
    }
}
