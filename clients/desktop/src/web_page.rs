//! One page in this viewer's own browser for an HTML or a video tile: what it is served, what it
//! may ask for, and how its pictures and the user's input travel.

use super::composer::{rfc3339, submission_id};
use super::web_engine::{
    Answer, Budget, Engine, Event, Fault, Lease, ORIGIN, Page, REDRAWN, RENDERED, RESIZED, Share, TALLEST, View, bordered, input,
    picture, within,
};
use super::web_files::{File, Missing, PLAY_BYTES, STILL_BYTES, board_file, on_a_drive, video_file};
use super::web_message::{
    EXCERPT_BYTES, Gesture, Message, PAYLOAD_BYTES, Permit, Place, Reply, Target, allowed_host, excerpt, refused,
    set_state, submit,
};
use crate::settings::FONTS;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use easl_desktop::browser_surface::{Input, Output, Picture};
use easl_desktop::{CodeRef, Link, TransportError, api_call, media_file};
use gpui::{RenderImage, SharedString};
use image::ImageFormat;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use smol::{
    Executor, Timer,
    channel::{self, Receiver, Sender},
    future,
    io::AsyncReadExt,
    lock::Semaphore,
};
use std::{
    borrow::Cow,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

/// How far around a click a page has to look as its still did for the click to be on what the user saw.
const AROUND: [f64; 2] = [16., 8.];
/// How much of a file one answer carries; the page asks for the rest of a video as it plays.
const CHUNK: u64 = 1024 * 1024;
/// The same of a file from an SSH host, which every answer copies whole again. Larger, and two of the
/// largest would not fit in [`IN_FLIGHT`].
const COPIED_CHUNK: u64 = 8 * CHUNK;
/// The largest file a page loads whole, and the largest that it loads from an SSH host at all.
const WHOLE: u64 = 32 * 1024 * 1024;
/// How long a page gets to say that it has drawn, before it is shown as it is.
const SETTLE: Duration = Duration::from_secs(10);
const LIVE_SETTLE: Duration = Duration::from_secs(3);
/// The same while its tile shows what it looked like before, which is better than half a page, and for a
/// video, which is black without its frame.
const PATIENT_SETTLE: Duration = Duration::from_secs(30);
const NO_VIDEO: &str = "Can't play video";
/// How long a page that the user left may take over its last picture.
const LEAVE: Duration = Duration::from_secs(3);
/// How long a page whose window comes back from hidden may take to draw at its own size again.
const RETURNS: Duration = Duration::from_millis(300);
/// Messages that a page has waiting at once, and the work for it that runs: Swift's `HtmlWorkQueue`.
const WAITING: usize = 68;
const RUNNING: usize = 4;
/// Files that a page has asked for at once, and the bytes on their way to it. More are refused.
const REQUESTS: usize = 512;
const IN_FLIGHT: usize = 64 * 1024 * 1024;
/// Input that waits for a page to load.
const EARLY: usize = 256;
/// How long a page waits for each next picture while the user is not at it.
const PACE: Duration = Duration::from_millis(500);
/// A page that has this many pictures after each other wait never rests: until the user is at it, it
/// shows only now and then whether it does by now.
const RESTLESS: u32 = 6;
const RELOOK: Duration = Duration::from_secs(10);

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

/// A page may do what any page may but open windows, which it hears at once, as in Swift's web view. The
/// viewer would have to close them, and until then the browser stops the page and dims it.
const POLICY: &str = "sandbox allow-downloads allow-forms allow-modals allow-orientation-lock allow-pointer-lock \
    allow-presentation allow-same-origin allow-scripts allow-storage-access-by-user-activation";

/// This browser's scroll bars take room and are light on some systems. A page's own rules win.
const SCROLLBARS: &str = "<style>:where(html) { scrollbar-color: #8888 transparent } :where(*) { scrollbar-width: thin }</style>\n";

/// The app's own fonts, which the browser finds nowhere else.
static FACES: LazyLock<String> = LazyLock::new(|| {
    FONTS.iter().map(|(file, family, weight, style, _)| format!(
        "@font-face{{font-family:\"{family}\";font-weight:{weight};font-style:{style};font-display:swap;src:url(/kit/fonts/{file})}}"
    )).collect()
});

/// What a page has whose script goes on after it is there, or that loads anew.
const SCRIPTS: [&str; 8] =
    ["setInterval", "setTimeout", "requestAnimationFrame", "fetch(", "XMLHttpRequest", "EventSource", "WebSocket", "http-equiv"];

/// What a user can act on in a page, in small letters.
const USES: [&str; 20] = [
    "<script", "<button", "href=", "<input", "<select", "<textarea", "<summary", "<label", "<canvas-", "<video", "<audio", "<iframe",
    "contenteditable", "tabindex", "onclick", "onmouse", "onpointer", "onkey", ":hover", "hover:",
];

/// Swift's `HtmlKit.document`, in the app's own colors and fonts where a page has none.
fn document(html: &str) -> String {
    let faces = &*FACES;
    let theme = crate::palette::kit(&crate::settings::ui_font(), &crate::settings::mono());
    format!(
        "<!doctype html>\n<meta charset=\"utf-8\">\n\n\
         <meta name=\"viewport\" content=\"width=device-width\">\n\
         <meta name=\"color-scheme\" content=\"light dark\">\n\
         <link rel=\"stylesheet\" href=\"/kit/canvas-kit.css\">\n\
         <script src=\"/kit/canvas-kit.js\"></script>\n\
         <script src=\"/kit/vendor/tailwindcss-browser.js\"></script>\n<style>{faces}</style><style id=\"easl-theme\">{theme}</style>\n{SCROLLBARS}{html}"
    )
}

const PLAYER: &str = r#"<!doctype html>
<meta charset="utf-8">
<style>
html, body { margin: 0; height: 100%; background: #000; overflow: hidden; }
video { display: block; width: 100%; height: 100%; outline: none; }
video::-webkit-media-controls-fullscreen-button { display: none; }
#frame { position: fixed; inset: 0; width: 100%; height: 100%; }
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
// What the video shows before anyone plays it.
const poster = tile.poster && Object.assign(new Image(), { src: '/poster' }).decode().catch(() => {});
// A screenshot can miss the layer that a video is in, and be black. A still paints the frame itself.
const paint = () => {
  if (tile.live || tile.poster && !(tile.at > 0) || !video.videoWidth) return;
  const [w, h] = [innerWidth, innerHeight].map((side) => Math.round(side * devicePixelRatio));
  const fit = Math.min(w / video.videoWidth, h / video.videoHeight);
  const [width, height] = [video.videoWidth * fit, video.videoHeight * fit];
  const frame = Object.assign(document.createElement('canvas'), { id: 'frame', width: w, height: h });
  const context = frame.getContext('2d');
  context.imageSmoothingQuality = 'high';
  context.drawImage(video, (w - width) / 2, (h - height) / 2, width, height);
  play.before(frame);
};
let said = false;
const ready = async (failed) => {
  if (said) return;
  said = true;
  if (!tile.live) await poster;
  if (!failed) paint();
  badge(!tile.live && !failed);
  requestAnimationFrame(() => requestAnimationFrame(() => {
    webkit.messageHandlers.canvas.postMessage({ type: 'video.ready', failed });
  }));
};
// The frame of before a seek can come after it.
const presented = () => video.requestVideoFrameCallback(() => video.seeking ? presented() : ready(false));
// A file without a picture has no frame to wait for.
const late = () => setTimeout(() => ready(false), 500);
video.loop = tile.loop;
video.muted = tile.muted;
video.controls = tile.live;
if (tile.poster) video.poster = '/poster';
video.addEventListener('error', () => ready(true));
video.addEventListener('loadeddata', () => {
  const at = Math.min(tile.at, Math.max(0, (video.duration || 0) - 1 / 600));
  if (!(at > 0)) return tile.live || tile.poster ? ready(false) : late();
  presented();
  video.addEventListener('seeked', late, { once: true });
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
if (!(tile.at > 0)) presented();
video.src = '/media';
</script>
"#;

/// The kit's file at a request path. The page's origin is not the Mac app's scheme.
fn kit(path: &str) -> Option<Cow<'static, [u8]>> {
    let name = path.strip_prefix("/kit/")?;
    if let Some(font) = name.strip_prefix("fonts/") {
        return FONTS.iter().find(|(file, ..)| *file == font).map(|(.., bytes)| Cow::Borrowed(*bytes));
    }
    let (_, bytes) = KIT.iter().find(|(kit, _)| *kit == name)?;
    Some(if name == "canvas-kit.js" {
        String::from_utf8_lossy(bytes).replace("'canvas-kit:'", "location.protocol").into_bytes().into()
    } else {
        Cow::Borrowed(bytes)
    })
}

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
        Object::parse(reply, &self.root, !self.link.on_this_machine())
    }
}

/// Where the user left a page, for the next time it opens.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Memory {
    pub(super) scroll: f64,
    /// Which video, and seconds into it.
    pub(super) time: Option<(u64, f64)>,
}

impl Memory {
    /// Where to start `video`. The tile may have shown another one.
    fn at(&self, video: &Video) -> f64 {
        self.time.filter(|(of, _)| *of == video.id()).map_or(video.start, |(_, at)| at)
    }
}

/// What a page tells the host of its board.
enum Write {
    /// Merges this into the tile's state.
    State(Value),
    /// The same for a Submit, of which the agent that made the page hears.
    Submit(Value),
    /// A message for that agent, and whether the user's own click or key sent it.
    Send(Value, bool),
}

/// What a page needs of the viewer.
pub(super) enum Act {
    /// The page left Esc to the board.
    Leave,
    /// Whether an input or modal inside the page takes keyboard typing now.
    Typing(bool),
    /// A web page, in the user's own browser if it is to open `elsewhere`, or an object of this board.
    Link { url: String, elsewhere: bool },
    GoTo(Target, Sender<Reply>),
    /// A file under `root`, at a line, or as it was at `reference`.
    Open { path: String, root: String, line: usize, reference: Option<CodeRef>, reply: Sender<Reply> },
    Label(Option<SharedString>),
    /// The first live frame, and whether the page goes on by itself after it.
    Drawn { runs: bool },
}

pub(super) enum Control {
    /// The board has the tile at another revision.
    Changed,
    /// The app's theme or fonts changed.
    Look,
    /// Whether the tile is in view.
    Shown(bool),
    /// How large the tile's body is at 100%, what it holds, and how many pixels a point of it covers.
    Size([f64; 2], f64, f64),
}

/// A part of a page that a wheel scrolls: its place in what shows, in the page's own pixels, and
/// whether it has more above, below, to the left and to the right.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(super) struct Scroller([f64; 4], [bool; 4]);

impl Scroller {
    /// Whether a turn by `delta`, as the content moves, scrolls it at `point`.
    pub(super) fn takes(&self, [x, y]: [f64; 2], [dx, dy]: [f64; 2]) -> bool {
        let Self([left, top, w, h], [up, down, before, after]) = *self;
        (left..left + w).contains(&x) && (top..top + h).contains(&y)
            && if dy.abs() >= dx.abs() { dy > 0. && up || dy < 0. && down } else { dx > 0. && before || dx < 0. && after }
    }
}

/// How a page is scrolled: how far down it is, whether that is all of it, and what a wheel can scroll now.
#[derive(Default, Deserialize)]
struct Scrolled {
    y: f64,
    only: bool,
    parts: Vec<Scroller>,
}

impl Scrolled {
    const READ: &str = r#"(() => {
  const root = document.scrollingElement, parts = [];
  let only = !(root?.scrollLeft > 0);
  for (const el of document.querySelectorAll('*')) {
    const tall = el.scrollHeight - el.clientHeight, wide = el.scrollWidth - el.clientWidth;
    if (!(tall > 1 || wide > 1) || el === document.body && root !== el) continue;
    const style = getComputedStyle(el), main = el === root;
    const goes = (overflow) => main ? overflow !== 'hidden' && overflow !== 'clip' : overflow === 'auto' || overflow === 'scroll';
    const [y, x] = [goes(style.overflowY), goes(style.overflowX)];
    if (!main && (el.scrollTop > 0 || el.scrollLeft !== 0)) only = false;
    const more = [y && el.scrollTop > 0, y && el.scrollTop < tall - 1, x && el.scrollLeft > 0, x && el.scrollLeft < wide - 1];
    if (!more.includes(true) || parts.length === 64) continue;
    const box = main ? { x: 0, y: 0, width: innerWidth, height: innerHeight } : el.getBoundingClientRect();
    parts.push([[box.x, box.y, box.width, box.height], more]);
  }
  return { y: Math.max(0, Math.round(root?.scrollTop ?? 0)), only, parts };
})()"#;

    /// Of a page that does not say, nothing scrolls.
    async fn read(page: &Page) -> Result<Self, Fault> {
        Ok(serde_json::from_value(page.evaluate(Self::READ).await?).unwrap_or_default())
    }
}

/// A tile's page, drawn.
pub(super) struct Drawn {
    pub(super) rev: u64,
    /// What it was drawn from: a tile at another revision with the same `key` looks the same.
    pub(super) key: u64,
    pub(super) image: Option<Arc<RenderImage>>,
    /// Whether the picture has all of the page.
    pub(super) whole: bool,
    /// What the page is laid out at, in its own pixels.
    pub(super) size: [f64; 2],
    pub(super) label: Option<SharedString>,
    pub(super) memory: Memory,
    pub(super) scrollers: Vec<Scroller>,
    /// Whether the page can look otherwise later though its tile stays as it is.
    pub(super) moves: bool,
    /// Whether there is nothing in it to act on.
    pub(super) plain: bool,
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

impl Video {
    fn id(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.path.hash(&mut hasher);
        hasher.finish()
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Body {
    Html(Html),
    Video(Video),
}

impl Body {
    /// Whether both are one page. A branch that moved does not make it another, as in Swift.
    fn same(&self, other: &Self) -> bool {
        fn page(html: &Html) -> (&str, &[String], &str, Option<&str>) {
            (&html.html, &html.allow, &html.root, html.reference.as_ref().map(|reference| &*reference.name))
        }
        match (self, other) {
            (Self::Html(one), Self::Html(other)) => page(one) == page(other),
            _ => self == other,
        }
    }
}

/// A tile as the host has it now.
#[derive(Clone, Debug)]
struct Object {
    rev: u64,
    zoom: f64,
    body: Body,
    state: Map<String, Value>,
    /// The page still shows the commit it opened at, and the tile's branch has moved.
    behind: bool,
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
            zoom: props["zoom"].as_f64().filter(|zoom| *zoom > 0. && object["type"] == "html").map_or(1., |zoom| zoom.clamp(0.25, 8.)),
            body,
            state: props["state"].as_object().cloned().unwrap_or_default(),
            behind: false,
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
        View::new(size.map(|side| side / self.zoom), scale.map(|scale| scale * self.zoom))
    }

    /// Whether something in the page can change it later: a script that goes on, or a file that it reads.
    fn moves(&self) -> bool {
        self.has(&SCRIPTS) || self.has(&["canvasKit.excerpt", "src=", "<link"])
    }

    /// Whether the page goes on by itself once it is there: a script does, or an animation of its styles, the kit's
    /// or an SVG without end.
    fn runs(&self) -> bool {
        self.has(&SCRIPTS) || self.has(&["infinite", "indefinite", "animate-"])
    }

    /// Whether there is nothing in the page to act on.
    fn plain(&self) -> bool {
        let Body::Html(page) = &self.body else { return false };
        let html = page.html.to_ascii_lowercase();
        !USES.iter().any(|one| html.contains(one))
    }

    fn has(&self, any: &[&str]) -> bool {
        matches!(&self.body, Body::Html(page) if any.iter().any(|one| page.html.contains(one)))
    }

    fn allow(&self) -> &[String] {
        match &self.body {
            Body::Html(html) => &html.allow,
            Body::Video(_) => &[],
        }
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

/// The bytes that a `Range` header asks for of `size`, at most `most` of them: where they start,
/// and how many. None without a range that this can serve.
fn range(header: Option<&str>, size: u64, most: u64) -> Option<(u64, u64)> {
    let (start, end) = header?.strip_prefix("bytes=")?.split_once('-')?;
    let start: u64 = start.parse().ok()?;
    let end = if end.is_empty() { size.checked_sub(1)? } else { end.parse::<u64>().ok()?.min(size.checked_sub(1)?) };
    (start <= end).then(|| (start, (end - start + 1).min(most)))
}

/// The file `path` of `root` as it was at `commit`, up to [`EXCERPT_BYTES`].
async fn blob(root: &str, commit: &str, path: &str) -> Result<Vec<u8>, Missing> {
    use smol::process::{Command, Stdio};
    let mut git = Command::new("git");
    git.args(["-C", root, "cat-file", "blob", &format!("{commit}:./{path}")])
        .envs([("GIT_OPTIONAL_LOCKS", "0"), ("GIT_NO_LAZY_FETCH", "1"), ("GIT_ALLOW_PROTOCOL", "none")])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    smol::process::windows::CommandExt::creation_flags(&mut git, windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    let read = async {
        let mut git = git.spawn().ok()?;
        let mut bytes = Vec::new();
        git.stdout.take()?.take(EXCERPT_BYTES + 1).read_to_end(&mut bytes).await.ok()?;
        if bytes.len() as u64 > EXCERPT_BYTES {
            let _ = git.kill();
            let _ = git.status().await;
            return Some(Err(Missing::TooLarge));
        }
        git.status().await.ok()?.success().then_some(Ok(bytes))
    };
    within(Duration::from_secs(5), read).await.flatten().unwrap_or(Err(Missing::NotFound))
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

/// What a page that someone uses may do for them, until they leave it.
struct Acts {
    acts: Sender<Act>,
    input: Sender<Input>,
}

/// A page with its tile, while it loads, draws or is used.
struct Session {
    page: Page,
    source: Source,
    /// The size of the tile's body now, at 100%.
    size: Mutex<[f64; 2]>,
    /// How many pixels a point of the tile covers: more than the display has where the board is zoomed in.
    density: Mutex<f64>,
    object: Mutex<Object>,
    video: Option<File>,
    /// None for a page that is only drawn, which may read but never act for the user.
    acts: Option<Acts>,
    permit: Mutex<Permit>,
    memory: Mutex<Memory>,
    /// The script world of the page's main frame, which alone may call.
    world: Mutex<Option<u64>>,
    at_page: AtomicBool,
    /// Whether the user sees this page. Until then their input is for what they do see.
    seen: AtomicBool,
    /// Whether the user clicked or typed in it, so that it may not be what opens again.
    touched: AtomicBool,
    /// The user was in the page, if only with the pointer.
    visited: AtomicBool,
    /// Whether the browser sends the page's pictures.
    casting: AtomicBool,
    /// The app's theme/font revision last applied to this page.
    theme_look: AtomicU64,
    /// How near the user is, and what tells that they came to the page.
    near: Mutex<Near>,
    came: (Sender<()>, Receiver<()>),
    /// Told once the page has been laid out.
    laid_out: (Sender<()>, Receiver<()>),
    /// The browser's window that the page is in, and whether that shows.
    window: Mutex<(Option<i64>, bool)>,
    /// Its window is returning from minimized and has not redrawn at its emulated size yet.
    returning: Mutex<Option<Receiver<Answer>>>,
    /// How many pixels of the page's window one of the page is. More than one draws text that a zoom
    /// enlarges as sharp as the display is.
    fine: Mutex<f64>,
    /// When the page's window got another size, and how large it is.
    laid: Mutex<(Option<Instant>, [f64; 2])>,
    messages: Budget,
    requests: Budget,
    bytes: Budget,
    running: Semaphore,
    /// What the page tells the host, in the order it did, and how much of it the host has not answered.
    writes: Sender<(Write, Sender<Reply>)>,
    writing: AtomicUsize,
    /// Asks for another look at the tile on the host.
    look: Sender<()>,
    /// Closed once the tile shows another page than this one.
    changed: (Sender<()>, Receiver<()>),
}

/// How near the user is to a page that runs.
#[derive(Clone, Copy, Default)]
struct Near {
    /// Its tile is in view.
    shown: bool,
    /// The pointer is on it.
    pointer: bool,
    /// It has the keyboard.
    keys: bool,
}

impl Near {
    fn at(self) -> bool {
        self.shown && (self.pointer || self.keys)
    }

    fn follow(&mut self, input: &Value) {
        match input["kind"].as_str() {
            Some("focus") => self.keys = input["on"] == true,
            // The pointer leaves a page by a move to nowhere.
            Some("mouse") => self.pointer = input["x"].as_f64().is_some_and(|x| x >= 0.),
            Some("scroll") => self.pointer = true,
            _ => {}
        }
    }
}

/// What a session's own tasks read.
struct Queues {
    writes: Receiver<(Write, Sender<Reply>)>,
    looks: Receiver<()>,
}

impl Session {
    fn new(
        page: Page, source: Source, object: Object, video: Option<File>, memory: Memory, acts: Option<Acts>,
    ) -> (Arc<Self>, Queues) {
        let (send, writes) = channel::unbounded();
        let (look, looks) = channel::bounded(1);
        let window = object.view(source.size, None).sides();
        let session = Self {
            density: Mutex::new(page.display()),
            page,
            size: Mutex::new(source.size),
            source,
            object: Mutex::new(object),
            video,
            acts,
            permit: Mutex::default(),
            memory: Mutex::new(memory),
            world: Mutex::new(None),
            at_page: AtomicBool::new(false),
            seen: AtomicBool::new(false),
            touched: AtomicBool::new(false),
            visited: AtomicBool::new(false),
            casting: AtomicBool::new(false),
            theme_look: AtomicU64::new(crate::palette::look()),
            near: Mutex::new(Near { shown: true, ..Near::default() }),
            came: channel::bounded(1),
            laid_out: channel::bounded(1),
            window: Mutex::new((None, true)),
            returning: Mutex::new(None),
            fine: Mutex::new(1.),
            laid: Mutex::new((None, window)),
            messages: Budget::new(WAITING),
            requests: Budget::new(REQUESTS),
            bytes: Budget::new(IN_FLIGHT),
            running: Semaphore::new(RUNNING),
            writes: send,
            writing: AtomicUsize::new(0),
            look,
            changed: channel::bounded(1),
        };
        (Arc::new(session), Queues { writes, looks })
    }

    fn is_live(&self) -> bool {
        self.acts.is_some()
    }

    /// Has the page draw as much as the user is near.
    fn approach(self: &Arc<Self>, change: impl FnOnce(&mut Near)) {
        let (before, now) = {
            let mut near = self.near.lock().unwrap();
            let before = *near;
            change(&mut near);
            (before, *near)
        };
        if now.at() && !before.at() {
            let _ = self.came.0.try_send(());
        }
        if now.at() && !before.at() || now.shown != before.shown {
            self.set_shown(now.shown);
        }
    }

    /// Whether it is a page in view that the user is not at.
    fn is_alone(&self) -> bool {
        let near = *self.near.lock().unwrap();
        self.video.is_none() && near.shown && !near.at()
    }

    /// Waits as long as the page is alone, but no longer than `limit`.
    async fn alone(&self, limit: Duration) {
        within(limit, async {
            while self.is_alone() {
                let _ = self.came.1.recv().await;
            }
        }).await;
    }

    /// Shows the page to its browser, which draws nothing of one that is hidden.
    fn show(&self, shown: bool) -> Option<Receiver<Answer>> {
        let mut window = self.window.lock().unwrap();
        if std::mem::replace(&mut window.1, shown) != shown
            && let Some(id) = window.0
        {
            return Some(self.page.show(id, shown));
        }
        None
    }

    /// Shows or hides the page's window. When returning from hidden, waits for Chrome to finish
    /// restoring the window before re-applying the emulated viewport size and restarting frames.
    /// On macOS, un-minimizing resets the headless window to its own bounds (e.g. 800x600) until
    /// told its size anew.
    fn set_shown(self: &Arc<Self>, shown: bool) {
        let Some(turns) = self.show(shown) else {
            return;
        };
        if !shown {
            *self.returning.lock().unwrap() = None;
            return;
        }
        *self.returning.lock().unwrap() = Some(turns.clone());
        smol::spawn(self.clone().returned(turns)).detach();
    }

    async fn returned(self: Arc<Self>, turns: Receiver<Answer>) {
        let _ = within(RETURNS, turns.recv()).await;
        let view = {
            if !self.returning.lock().unwrap().as_ref().is_some_and(|last| last.same_channel(&turns)) {
                return;
            }
            let object = self.object.lock().unwrap();
            self.magnify_layout(&object, true)
        };
        let [w, h] = view.sides();
        let dpr = view.effective_density(self.page.display());
        let _ = within(RETURNS, self.page.call("Runtime.evaluate", json!({
            "expression": drawn_at(w, h, dpr), "awaitPromise": true, "silent": true,
        }))).await;
        let mut returning = self.returning.lock().unwrap();
        if !returning.as_ref().is_some_and(|last| last.same_channel(&turns)) {
            return;
        }
        *returning = None;
        drop(returning);
        if self.casting.load(Ordering::SeqCst) {
            let view = self.object.lock().unwrap().view(*self.size.lock().unwrap(), Some(*self.density.lock().unwrap()));
            self.start_screencast(view);
        }
    }

    /// Finds the window that [`Self::show`] is about.
    async fn find_window(self: Arc<Self>) {
        let Ok(id) = self.page.window().await else { return };
        let mut window = self.window.lock().unwrap();
        window.0 = Some(id);
        if !window.1 {
            drop(self.page.show(id, false));
        }
    }

    /// Nothing once the user has left.
    fn act(&self, act: Act) {
        if let Some(Acts { acts, .. }) = self.acts.as_ref().filter(|acts| !acts.input.is_closed()) {
            let _ = acts.try_send(act);
        }
    }

    fn path(&self) -> String {
        format!("/{}", self.source.id)
    }

    fn document(&self) -> String {
        self.theme_look.store(crate::palette::look(), Ordering::SeqCst);
        match &self.object.lock().unwrap().body {
            Body::Html(html) => document(&html.html),
            Body::Video(video) => {
                let at = self.memory.lock().unwrap().at(video);
                let tile = json!({
                    "live": self.is_live(), "loop": video.looped, "muted": video.muted, "at": at,
                    "poster": video.poster.is_some(),
                });
                PLAYER.replace("/*tile*/", &tile.to_string())
            }
        }
    }

    /// Answers one request of the page: with its document, the kit, or a file, or not at all.
    /// `_slot` is its place among those that wait, until the browser has the answer.
    async fn answer(self: Arc<Self>, paused: Paused, _slot: Share) {
        let Paused { id, request, frame, resource } = paused;
        let path = request.url.strip_prefix(ORIGIN).filter(|path| path.starts_with('/'))
            .and_then(|path| decoded(path.split(['?', '#']).next().unwrap_or_default()));
        let main = resource == "Document" && frame == self.page.frame;
        let Some(path) = path.filter(|path| !main || *path == self.path()) else { return self.refuse(&id) };
        if !matches!(request.method.as_str(), "GET" | "HEAD") {
            return self.fulfill(&id, 405, "text/plain", b"", &[]).await;
        }
        let _turn = self.running.acquire().await;
        let mut held = self.bytes.share();
        let own = if path == self.path() {
            // A click in the page before this one is not one in it.
            self.permit.lock().unwrap().reset();
            Some(("text/html", self.document().into_bytes().into()))
        } else {
            kit(&path).map(|bytes| (mime(&path), bytes))
        };
        if let Some((kind, body)) = own {
            if !held.grow(body.len()) {
                return self.refuse(&id);
            }
            return self.fulfill(&id, 200, kind, body, &[]).await;
        }
        let body = self.object.lock().unwrap().body.clone();
        let file = match body {
            Body::Video(video) => match path.as_str() {
                "/media" => self.video.clone().ok_or(Missing::NotFound),
                "/poster" => match video.poster.as_deref().and_then(media_file) {
                    Some(poster) => self.read(&self.source.root, &poster, WHOLE, &mut held).await,
                    None => Err(Missing::NotFound),
                },
                _ => Err(Missing::NotFound),
            },
            Body::Html(html) => self.read(&html.root, &path, WHOLE, &mut held).await,
        };
        let Ok(file) = file else {
            return self.fulfill(&id, 404, "text/plain", b"not found", &[]).await;
        };
        let size = file.size();
        let header = request.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("range")).and_then(|(_, value)| value.as_str());
        let part = range(header, size, if matches!(file, File::Memory(_)) { COPIED_CHUNK } else { CHUNK });
        if header.is_some() && part.is_none() {
            return self.fulfill(&id, 416, "text/plain", b"", &[("Content-Range", format!("bytes */{size}"))]).await;
        }
        let (start, length) = part.unwrap_or((0, size));
        if length > WHOLE || !held.grow(length as usize) {
            return self.refuse(&id);
        }
        let Ok(bytes) = smol::unblock(move || file.read(start, length)).await else {
            return self.refuse(&id);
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

    /// The file `path` under `root`. One of another host is read whole, and counts as `held`.
    async fn read(&self, root: &str, path: &str, limit: u64, held: &mut Share) -> Result<File, Missing> {
        board_file(&self.source.link, &self.source.root, root, path, limit, |size| held.grow(size as usize)).await
    }

    /// Aborted, a request to leave the page leaves it as it is; blocked, it would show an error.
    fn refuse(&self, id: &str) {
        self.page.post("Fetch.failRequest", json!({"requestId": id, "errorReason": "Aborted"}));
    }

    async fn fulfill(
        &self, id: &str, status: u16, kind: &str, body: impl AsRef<[u8]> + Send + 'static, headers: &[(&str, String)],
    ) {
        let own = [("Content-Type", kind), ("Cache-Control", "no-store"), ("Content-Security-Policy", POLICY)];
        let list: Vec<_> = own.into_iter().chain(headers.iter().map(|(name, value)| (*name, &**value)))
            .map(|(name, value)| json!({"name": name, "value": value})).collect();
        let body = smol::unblock(move || STANDARD.encode(body)).await;
        // Waiting for each answer keeps a page's files from piling up on the pipe.
        let _ = self.page.call("Fetch.fulfillRequest", json!({
            "requestId": id, "responseCode": status, "responseHeaders": list, "body": body,
        })).await;
    }

    /// Opens the link that the user just activated where the notes' links open: a web page, or an
    /// object of this board.
    fn follow(&self, url: &str, elsewhere: bool) {
        let web = ["http://", "https://"].iter().any(|scheme| url.starts_with(scheme)) && !url.starts_with(ORIGIN);
        if (web || url.starts_with("easl:")) && self.permitted(true) {
            self.act(Act::Link { url: url.to_owned(), elsewhere });
        }
    }

    /// Runs one message of the page and settles its promise there.
    async fn message(self: Arc<Self>, world: u64, payload: String, _slot: Share) {
        let Ok((id, message)) = serde_json::from_str::<(u64, Value)>(&payload) else { return };
        let reply = match Message::parse(&message) {
            Ok(message) => self.handle(message).await,
            Err(error) => Err(error),
        };
        self.settle(world, id, reply);
    }

    fn settle(&self, world: u64, id: u64, reply: Reply) {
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
        if !self.is_live() && matches!(message, Message::Open(_) | Message::Set(..) | Message::Submit(_) | Message::Send(_) | Message::GoTo(_)) {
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
                    self.write(Write::State(json!({key: value})))
                };
                written.recv().await.unwrap_or_else(|_| Err("cancelled".into())).map(|_| json!({}))
            }
            Message::Submit(keys) => {
                if !self.permitted(false) {
                    return Err("Submit requires a fresh native click or key".into());
                }
                let id = submission_id();
                let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |now| now.as_secs());
                let written = {
                    let object = self.object.lock().unwrap();
                    self.write(Write::Submit(submit(&object.state, &keys, &id, &rfc3339(now as i64))?))
                };
                let written = written.recv().await.unwrap_or_else(|_| Err("cancelled".into()))?;
                let told = ["terminal", "message", "reason"].into_iter()
                    .filter_map(|field| Some((field.to_owned(), written.get(field)?.clone())));
                Ok(std::iter::once(("id".to_owned(), id.into())).chain(told).collect::<Map<_, _>>().into())
            }
            Message::Send(payload) => {
                let written = self.write(Write::Send(payload, self.permitted(false)));
                written.recv().await.unwrap_or_else(|_| Err("cancelled".into()))
            }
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
        let mut held = self.bytes.share();
        let (file, at) = if let Some(reference) = &html.reference {
            let commit = reference.sha.as_ref().unwrap_or(&reference.name);
            let at = format!(" at {}", commit.chars().take(7).collect::<String>());
            (self.committed(&html.root, commit, &path).await.map(|bytes| File::Memory(Arc::new(bytes))), at)
        } else {
            (self.read(&html.root, &path, EXCERPT_BYTES, &mut held).await, String::new())
        };
        let file = match file {
            Ok(file) if file.size() <= EXCERPT_BYTES => Ok(file),
            Ok(_) | Err(Missing::TooLarge) => Err(format!("{path} is larger than 4 MB")),
            Err(Missing::Refused) => return Err(format!("{path} is outside the board root")),
            Err(_) => Err(format!("{path} not found{at}")),
        };
        let place = place.clone();
        Ok(smol::unblock(move || {
            let file = file.and_then(|file| file.read(0, file.size()).map_err(|_| format!("{path} is unreadable")));
            let shown = excerpt(&place, &path, file);
            (path, shown)
        }).await)
    }

    /// `path` as it was at `commit`, on a board whose files are on this machine.
    async fn committed(&self, root: &str, commit: &str, path: &str) -> Result<Vec<u8>, Missing> {
        // `git` opens the root, which the tile names.
        if !self.source.link.on_this_machine() || !on_a_drive(std::path::Path::new(root)) || commit.starts_with('-') {
            return Err(Missing::NotFound);
        }
        blob(root, commit, path).await
    }

    /// Queues something for the host.
    fn write(&self, write: Write) -> Receiver<Reply> {
        let (reply, written) = channel::bounded(1);
        self.writing.fetch_add(1, Ordering::SeqCst);
        let _ = self.writes.try_send((write, reply));
        written
    }

    async fn write_all(self: Arc<Self>, writes: Receiver<(Write, Sender<Reply>)>) {
        while let Ok((write, reply)) = writes.recv().await {
            let written = self.tell(write).await;
            self.writing.fetch_sub(1, Ordering::SeqCst);
            match written.as_ref().ok().and_then(|answer| self.source.read(answer)) {
                Some(next) => self.adopt(next),
                // The page may show what the host does not have, or the reverse.
                None => drop(self.look.try_send(())),
            }
            let _ = reply.try_send(written.map_err(|error| match error {
                TransportError::Server { message, .. } => message,
                error => error.to_string(),
            }));
        }
    }

    /// A host from before `page.send` records a submission, but wakes nobody.
    async fn tell(&self, write: Write) -> Result<Value, TransportError> {
        let call = |method, mut params: Value| {
            params["board"] = self.source.board.as_str().into();
            params["id"] = self.source.id.as_str().into();
            if let Some(opening) = &self.source.opening {
                params["opening"] = opening.as_str().into();
            }
            api_call(&self.source.link, method, params)
        };
        let older = |error: &TransportError| matches!(error,
            TransportError::Server { message, .. } if message == "unknown method page.send");
        let state = match write {
            Write::State(state) => state,
            Write::Submit(state) => {
                let submit = json!({"id": state["submitted"]["id"], "fields": state["submitted"]["fields"]});
                match call("page.send", json!({"submit": submit, "gesture": true})).await {
                    Err(error) if older(&error) => state,
                    sent => return sent,
                }
            }
            Write::Send(payload, gesture) => {
                return call("page.send", json!({"payload": payload, "gesture": gesture})).await.map_err(|error| match error {
                    TransportError::Server { code, .. } if older(&error) => TransportError::Server {
                        code, message: "canvasKit.send is unsupported on this host: use canvasKit.submit".into(),
                    },
                    error => error,
                });
            }
        };
        call("object.update", json!({"props": {"state": state}})).await
    }

    /// Follows the tile on the host, one look at a time. A tile that it cannot see may be another
    /// page by now, or allow less.
    async fn follow_tile(self: Arc<Self>, looks: Receiver<()>) {
        while looks.recv().await.is_ok() {
            match Object::load(&self.source).await {
                Ok(next) => self.adopt(next),
                Err(_) => drop(self.changed.0.close()),
            }
        }
    }

    /// Tells the page what is new of its tile, or ends it if the tile shows another page now.
    fn adopt(&self, mut next: Object) {
        let mut object = self.object.lock().unwrap();
        if next.rev < object.rev {
            return;
        }
        if !next.body.same(&object.body) {
            self.changed.0.close();
            return;
        }
        // A still is drawn as it began, and then again. What a page wrote since is newer.
        if !self.is_live() || self.writing.load(Ordering::SeqCst) > 0 {
            return;
        }
        next.behind = object.behind || next.body != object.body;
        next.body = object.body.clone();
        // The viewer tells that, which may be ahead of the host.
        next.zoom = object.zoom;
        if next.state != object.state {
            let state = Value::Object(next.state.clone());
            self.page.post("Runtime.evaluate", json!({"expression": format!("window.canvasKit?.receiveState({state})")}));
        }
        *object = next;
    }

    /// Applies the app's current colors and fonts to a live HTML page without losing its state.
    fn apply_look(&self) {
        self.theme_look.store(crate::palette::look(), Ordering::SeqCst);
        self.page.paint_look();
        if self.video.is_some() {
            return;
        }
        let theme = serde_json::to_string(&crate::palette::kit(&crate::settings::ui_font(), &crate::settings::mono()))
            .unwrap_or_default();
        let expression = format!(
            "(() => {{ \
                let el = document.getElementById('easl-theme'); \
                if (!el && document.head) {{ el = document.createElement('style'); el.id = 'easl-theme'; document.head.appendChild(el); }} \
                if (el) el.textContent = {theme}; \
                document.documentElement?.getBoundingClientRect(); \
            }})()"
        );
        self.page.post("Runtime.evaluate", json!({"expression": expression, "silent": true}));
        if self.casting.load(Ordering::SeqCst) {
            self.reshape(&self.object.lock().unwrap());
        }
        let _ = self.came.0.try_send(());
    }

    /// Lays the page out for its tile's size and zoom, and has its pictures follow.
    fn reshape(&self, object: &Object) {
        let view = self.magnify_layout(object, false);
        if self.casting.load(Ordering::SeqCst) {
            self.start_screencast(view);
        }
    }

    fn magnify_layout(&self, object: &Object, force: bool) -> View {
        let view = object.view(*self.size.lock().unwrap(), Some(*self.density.lock().unwrap()));
        let fine = self.page.magnify(view);
        *self.fine.lock().unwrap() = fine;
        let window = view.sides().map(|side| (side * fine).round());
        let mut laid = self.laid.lock().unwrap();
        if force || laid.0.is_none() || laid.1 != window {
            *laid = (Some(Instant::now()), window);
        }
        view
    }

    fn start_screencast(&self, view: View) {
        // A film's frames are cheaper as JPEG; text keeps its edges only as PNG.
        let format = if self.video.is_some() { json!({"format": "jpeg", "quality": 90}) } else { json!({"format": "png"}) };
        self.page.screencast(view, format);
    }

    /// Tells once the page has been laid out with its fonts. What it draws after that may still change it.
    async fn laid_out(&self) {
        const LAID: &str = "(async () => { \
            const frame = () => new Promise(requestAnimationFrame), wait = new Promise((done) => setTimeout(done, 500)); \
            await Promise.race([document.fonts.ready, wait]); \
            await Promise.race([frame().then(frame), wait]); })()";
        if self.is_live() && self.page.call("Runtime.evaluate", json!({"expression": LAID, "awaitPromise": true})).await.is_ok() {
            let _ = self.laid_out.0.try_send(());
        }
    }

    /// Goes on answering the page until it is gone.
    async fn serve<T>(self: &Arc<Self>, tasks: &Executor<'static>) -> Result<T, Fault> {
        while let Some(event) = self.page.event().await {
            self.event(event, tasks);
        }
        Err(Fault::Gone)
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
                let paused: Paused = event.params()?;
                match self.requests.take(1) {
                    Some(slot) => tasks.spawn(self.clone().answer(paused, slot)).detach(),
                    None => self.refuse(&paused.id),
                }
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
                    let (kind, value): (String, Value) = serde_json::from_str(&payload).ok()?;
                    let used = value == true;
                    match kind.as_str() {
                        "wheel" => return Some(Told::Wheel { used }),
                        "escape" => return Some(Told::Escape { used }),
                        "typing" => return Some(Told::Typing(used)),
                        kind => self.follow(value.as_str()?, kind == "elsewhere"),
                    }
                    return None;
                }
                if *self.world.lock().unwrap() != Some(world) {
                    return None;
                }
                // Only the player's page, which is this viewer's own, says this.
                if self.video.is_some() {
                    let (_, message) = serde_json::from_str::<(u64, Value)>(&payload).ok()?;
                    return (message["type"] == "video.ready").then(|| Told::Ready { failed: message["failed"] == true });
                }
                let slot = if payload.len() > PAYLOAD_BYTES {
                    Err(refused(payload.len()))
                } else {
                    self.messages.take(1).ok_or_else(|| "too many outstanding requests".into())
                };
                match slot {
                    Ok(slot) => {
                        let ready = payload.contains("\"view.rendered\"");
                        tasks.spawn(self.clone().message(world, payload, slot)).detach();
                        return ready.then_some(Told::Ready { failed: false });
                    }
                    Err(error) => {
                        let id = payload.strip_prefix('[')?.split_once(',')?.0.parse().ok()?;
                        self.settle(world, id, Err(error));
                    }
                }
            }
            "Page.javascriptDialogOpening" => {
                // As in Swift's web view, a page's alerts do nothing and its questions say no.
                let params: Value = event.params()?;
                self.page.post("Page.handleJavaScriptDialog", json!({"accept": params["type"] == "beforeunload"}));
            }
            "Page.frameNavigated" => {
                let params: Value = event.params()?;
                let frame = &params["frame"];
                if frame["id"] == self.page.frame.as_str() {
                    let path = frame["url"].as_str().and_then(|url| url.strip_prefix(ORIGIN)).and_then(|path| path.strip_prefix('/'));
                    self.at_page.store(path == Some(self.source.id.as_str()), Ordering::SeqCst);
                }
            }
            "Page.loadEventFired" if self.at_page.load(Ordering::SeqCst) => {
                if self.is_live() && self.theme_look.load(Ordering::SeqCst) != crate::palette::look() {
                    self.apply_look();
                }
                let laid = self.clone();
                tasks.spawn(async move { laid.laid_out().await }).detach();
                let scroll = self.memory.lock().unwrap().scroll;
                if scroll > 0. && self.video.is_none() {
                    self.page.post("Runtime.evaluate", json!({"expression": format!("window.canvasKit?.restoreScroll({scroll})")}));
                }
                return Some(Told::Loaded);
            }
            "Inspector.targetCrashed" => return Some(Told::Crashed),
            "Page.screencastFrame" => return Some(Told::Frame(event)),
            _ => {}
        }
        None
    }
}

enum Told {
    Loaded,
    Ready { failed: bool },
    /// Whether the page used the last wheel event, or the Esc, itself.
    Wheel { used: bool },
    Escape { used: bool },
    /// Whether an editable field or modal dialog in the page took or left keyboard focus.
    Typing(bool),
    Frame(Event),
    Crashed,
}

struct Opened {
    session: Arc<Session>,
    queues: Queues,
    label: Option<SharedString>,
}

/// Has a page draw all that it has, if told to wait for that, and says what that is: its fonts, its images
/// and how it starts to move are there only some time after it says that it has drawn.
const DRAWN_ALL: &str = r#"(async (wait) => {
  const page = document.documentElement;
  const soon = (work, ms) => Promise.race([Promise.allSettled(work), new Promise((done) => setTimeout(done, ms))]);
  if (wait) {
    page.getBoundingClientRect();
    await soon([document.fonts.ready], 20000);
    await soon([...document.images].filter((image) => image.complete || image.loading !== 'lazy').map((image) => image.decode()), 5000);
    await soon(document.getAnimations().filter((one) => Number.isFinite(one.effect?.getComputedTiming().endTime)).map((one) => one.finished), 2000);
    await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
  }
  page.getBoundingClientRect();
  const images = [...document.images].filter((image) => image.complete).length;
  return [document.fonts.status, images, page.innerHTML.length, page.scrollHeight].join();
})"#;

/// Whether a picture has one color all over.
pub(super) fn empty(image: &RenderImage) -> bool {
    image.as_bytes(0).is_none_or(|bytes| {
        let pixels = bytes.as_chunks::<4>().0;
        pixels.iter().all(|pixel| *pixel == pixels[0])
    })
}

/// Opens the tile's page and starts loading it.
async fn open(
    lease: Lease, source: Source, object: Object, view: View, memory: Memory, acts: Option<Acts>,
    label: impl Fn(SharedString),
) -> Result<Opened, Fault> {
    let (mut video, mut problem) = (None, None);
    if let Body::Video(tile) = &object.body {
        let limit = if acts.is_some() { PLAY_BYTES } else { STILL_BYTES };
        let board = (&*source.board, source.opening.as_deref());
        match video_file(&source.link, board, &source.root, &tile.path, &lease, limit, label).await {
            Ok(file) => video = Some(file),
            Err(reason) if tile.poster.is_some() && acts.is_none() => {
                video = Some(File::Memory(Arc::default()));
                problem = Some(reason);
            }
            Err(reason) => return Err(Fault::Refused(reason.to_string())),
        }
    }
    let page = Page::open(lease, view, object.allow().to_vec(), acts.is_some()).await?;
    let (session, queues) = Session::new(page, source, object, video, memory, acts);
    session.page.load(&session.path());
    Ok(Opened { session, queues, label: problem })
}

/// Draws the tile's page once, without anyone using it: at `scale` pixels to a point, for a display
/// that has the second. With `known`, the key of what the viewer has already, it draws nothing if the
/// page still looks like that. `shown` is whether the tile shows a picture meanwhile. `looks` asks whether
/// the tile shows that page still: None if not.
pub(super) async fn still(
    engine: &Engine, source: Source, (scale, display): (f64, f32), memory: Memory, (known, shown): (Option<u64>, bool),
    looks: Receiver<()>, label: impl Fn(SharedString),
) -> Result<Option<Drawn>, Fault> {
    let object = Object::load(&source).await?;
    let (rev, key, moves, plain) = (object.rev, object.key(source.size), object.moves(), object.plain());
    let view = object.view(source.size, Some(scale));
    let size = view.size;
    if known == Some(key) {
        return Ok(Some(Drawn { rev, key, image: None, whole: true, size, label: None, memory, scrollers: Vec::new(), moves, plain }));
    }
    let html = matches!(object.body, Body::Html(_));
    let opened = open(engine.lease(display).await?, source, object, view, memory, None, label).await?;
    let Opened { session, label, .. } = opened;
    let take = async |page: &Page| {
        if !html {
            return Ok((page.capture().await?, Vec::new(), true));
        }
        let mut turn = 0;
        loop {
            turn += 1;
            let before = page.evaluate(&format!("{DRAWN_ALL}(true)")).await?;
            let image = page.capture().await?;
            let after = page.evaluate(&format!("{DRAWN_ALL}(false)")).await?;
            // One that changed under the camera is taken again. A page that never rests is as it is.
            if before == after || turn == 3 {
                let whole = after.as_str().is_none_or(|all| all.starts_with("loaded"));
                return Ok((image, Scrolled::read(page).await?.parts, whole));
            }
        }
    };
    let settle = if shown || !html { PATIENT_SETTLE } else { SETTLE };
    let Some(((image, scrollers, all), ready)) = shot(&session, (settle, html && !moves), looks, take).await? else { return Ok(None) };
    if ready.is_some_and(|ready| ready.failed) {
        return Err(Fault::Refused(NO_VIDEO.into()));
    }
    if !html && ready.is_none() {
        // There is no more than its black ground.
        return Err(Fault::Slow);
    }
    let whole = all && ready.is_some() && label.is_none();
    if html && !whole && empty(&image) {
        return Err(Fault::Slow);
    }
    Ok(Some(Drawn { rev, key, image: Some(image), whole, size, label, memory, scrollers, moves, plain }))
}

/// A tile's page, for a picture of its board.
pub(super) struct Rendered {
    pub(super) image: Arc<RenderImage>,
    /// How much of the board all of its content covers at 100%.
    pub(super) content: [f64; 2],
    /// It is not all there yet.
    pub(super) unsettled: bool,
    /// Why there is less than the tile has.
    pub(super) problem: Option<SharedString>,
}

/// Draws the tile's page once, as [`still`] does, but as large as all of its content if `full`, and
/// waits for it only `until` then.
pub(super) async fn render(
    lease: Lease, source: Source, scale: f64, full: bool, memory: Memory, until: Instant,
) -> Result<Rendered, Fault> {
    // The kit lays out again, and pictures further down that load as they come in view, do.
    const GROWN: &str = "(async () => { \
        const wait = (ms) => new Promise((done) => setTimeout(done, ms)); \
        const frame = () => Promise.race([new Promise(requestAnimationFrame), wait(100)]); \
        await frame(); \
        const images = [...document.images].map((image) => image.decode().catch(() => {})); \
        await Promise.race([Promise.all([wait(250), ...images]), wait(2000)]); \
        await frame(); })()";
    let object = Object::load(&source).await?;
    let (zoom, html) = (object.zoom, matches!(object.body, Body::Html(_)));
    let view = View { pixels: RENDERED, ..object.view(source.size, Some(scale)) };
    let Opened { session, label, .. } = open(lease, source, object, view, memory, None, |_| {}).await?;
    let take = async move |page: &Page| {
        let mut view = view;
        let mut content = if html { extent_of(page).await? } else { view.size };
        // A scroll bar takes some of the width, which is no less content for it.
        content[0] = content[0].max(view.size[0]);
        if full && content[1] > view.size[1] {
            view.size[1] = content[1].min(TALLEST);
            page.resize(view);
            page.evaluate(GROWN).await?;
        }
        Ok((page.capture_large().await?, content))
    };
    // It is drawn as it is now, whatever becomes of its tile meanwhile.
    let (_look, looks) = channel::bounded(1);
    let settle = until.saturating_duration_since(Instant::now());
    let Some(((image, content), ready)) = shot(&session, (settle, false), looks, take).await? else { return Err(Fault::Gone) };
    Ok(Rendered {
        image,
        content: content.map(|side| side * zoom),
        unsettled: ready.is_none(),
        problem: label.or(ready.is_some_and(|ready| ready.failed).then(|| NO_VIDEO.into())),
    })
}

/// Whether there is nothing in the page of `source` to act on, by its text alone.
pub(super) async fn plain(source: &Source) -> bool {
    Object::load(source).await.is_ok_and(|object| object.plain())
}

/// How large all of the page is, in its own pixels.
async fn extent_of(page: &Page) -> Result<[f64; 2], Fault> {
    const EXTENT: &str = "(() => { const root = document.documentElement, body = document.body; \
        return [Math.max(root.scrollWidth, body ? body.scrollWidth : 0), Math.max(root.scrollHeight, body ? body.scrollHeight : 0)]; })()";
    let size = page.evaluate(EXTENT).await?;
    let side = |index: usize| size[index].as_f64().ok_or(Fault::Gone);
    Ok([side(0)?, side(1)?])
}

/// How large the page that `props` make for an HTML tile is with everything on it in view, on the
/// board at 100%: laid out as wide as the body in `source`, wider only if it does not fit in that.
pub(super) async fn extent(engine: &Engine, source: Source, props: &Value) -> Result<[f64; 2], Fault> {
    let object = source.read(&json!({"object": {"type": "html", "rev": 0, "props": props}}))
        .ok_or_else(|| Fault::Refused("The page has no html".into()))?;
    let zoom = object.zoom;
    let view = object.view(source.size, Some(1.));
    let opened = open(engine.lease(1.).await?, source, object, view, Memory::default(), None, |_| {}).await?;
    // Nothing changes a page that is on no board.
    let (_look, looks) = channel::bounded(1);
    let Some((size, _)) = shot(&opened.session, (SETTLE, false), looks, extent_of).await? else { return Err(Fault::Gone) };
    Ok(size.map(|side| side * zoom))
}

/// What a page says once it has drawn.
#[derive(Clone, Copy)]
struct Ready {
    /// It could not.
    failed: bool,
}

/// What `take` reads off the page once it has drawn, and what it said then, or nothing if it did not
/// within `limit`. A static still waits for fonts and images in `take` instead of waiting twice.
async fn shot<T>(
    session: &Arc<Session>, (limit, on_load): (Duration, bool), looks: Receiver<()>, take: impl AsyncFnOnce(&Page) -> Result<T, Fault>,
) -> Result<Option<(T, Option<Ready>)>, Fault> {
    let tasks = Executor::new();
    tasks.spawn(session.clone().follow_tile(looks)).detach();
    let changed = async {
        let _ = session.changed.1.recv().await;
        Ok(None)
    };
    let drawn = async {
        let settled = within(limit, async {
            loop {
                match session.page.event().await {
                    None => return Err(Fault::Gone),
                    Some(event) => match session.event(event, &tasks) {
                        Some(Told::Ready { failed }) => return Ok(Ready { failed }),
                        Some(Told::Loaded) if on_load => return Ok(Ready { failed: false }),
                        Some(Told::Crashed) => return Err(Fault::Gone),
                        _ => {}
                    },
                }
            }
        }).await;
        let ready = settled.transpose()?;
        // The page's requests are answered while it draws, so that a picture is never waited for.
        let taken = future::or(take(&session.page), session.serve(&tasks)).await?;
        Ok(Some((taken, ready)))
    };
    tasks.run(future::or(changed, drawn)).await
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

/// What a page that someone uses starts from.
pub(super) struct Start {
    pub(super) memory: Memory,
    /// The key of the still that the user sees, if the page opens like that.
    pub(super) known: Option<u64>,
    /// What shows in its place.
    pub(super) shown: Option<Arc<RenderImage>>,
}

/// What became of a page that someone used.
pub(super) enum Left {
    /// They left it like this. `as_new` is whether it opens again just like that.
    Page { drawn: Drawn, as_new: bool },
    /// Its tile shows another page now, which starts from there.
    Changed(Memory),
    /// They left before it had drawn.
    Unseen,
}

/// Why a page that someone uses ends.
enum End {
    Left,
    Unseen,
    Changed,
}

/// What the user does to a page that is not there yet, in order.
#[derive(Default)]
struct Early {
    inputs: Vec<Input>,
}

impl Early {
    /// Whether the user waits for what they did in the page, which scrolls to where it was `left` twice:
    /// a turn of the wheel in between would be lost.
    fn waits(&self, left: f64) -> bool {
        let scrolls = |input: &Input| matches!(input, Input::ScrollEnd(_)) || matches!(input, Input::Event(event) if event["kind"] == "scroll");
        let idle = |input: &Input| matches!(input, Input::Event(event)
            if event["kind"] == "focus" || event["kind"] == "mouse" && event["action"] == "move");
        self.inputs.iter().any(|input| !idle(input)) && (left <= 0. || !self.inputs.iter().any(scrolls))
    }

    fn hold(&mut self, input: Input) {
        let moves = |input: &Input| matches!(input, Input::Event(event)
            if event["kind"] == "mouse" && matches!(event["action"].as_str(), Some("move" | "drag")));
        // Of a long way of the pointer, where it is now is enough.
        if self.inputs.len() >= EARLY && moves(&input) && self.inputs.last().is_some_and(moves) {
            self.inputs.pop();
        }
        self.inputs.push(input);
    }

    /// Holds all of `inputs` until the user leaves.
    async fn gather(&mut self, inputs: &Receiver<Input>) {
        while let Ok(input) = inputs.recv().await {
            self.hold(input);
        }
    }

    /// Where the user pressed first.
    fn press(&self) -> Option<[f64; 2]> {
        self.inputs.iter().find_map(|input| match input {
            Input::Event(event) if event["kind"] == "mouse" && event["action"] == "down" => {
                Some([event["x"].as_f64()?, event["y"].as_f64()?])
            }
            _ => None,
        })
    }
}

/// Whether two pictures of a page, `size` large, look the same around `at`.
fn alike(one: &RenderImage, other: &RenderImage, size: [f64; 2], at: [f64; 2]) -> bool {
    let sides = one.size(0);
    let [w, h] = [sides.width.0, sides.height.0].map(|side| side.max(0) as usize);
    let (Some(a), Some(b)) = (one.as_bytes(0), other.as_bytes(0)) else { return false };
    if sides != other.size(0) || w == 0 || h == 0 {
        return false;
    }
    let part = |at: f64, reach: f64, size: f64, side: usize| {
        let pixel = |at: f64| ((at / size * side as f64) as usize).min(side - 1);
        pixel((at - reach).max(0.))..=pixel(at + reach)
    };
    let columns = part(at[0], AROUND[0], size[0], w);
    part(at[1], AROUND[1], size[1], h).all(|row| {
        let bytes = (row * w + columns.start()) * 4..(row * w + columns.end() + 1) * 4;
        a[bytes.clone()].iter().zip(&b[bytes]).all(|(a, b)| a.abs_diff(*b) <= 16)
    })
}

/// Runs the tile's page, once it may start, until the viewer closes `input`, and then draws it as the
/// user left it, or until the tile shows another page.
pub(super) async fn live(
    engine: &Engine, source: Source, display: f32, starts: Receiver<Start>, wires: Wires,
) -> Result<Left, Fault> {
    let Wires { input: inputs, sender, output, acts, control } = wires;
    let label = {
        let acts = acts.clone();
        move |label| drop(acts.try_send(Act::Label(Some(label))))
    };
    let opening = async {
        let Ok(Start { memory, known, shown }) = starts.recv().await else { return Ok(None) };
        let object = Object::load(&source).await?;
        let seen = known == Some(object.key(source.size));
        let video = match &object.body {
            Body::Video(video) => Some(video.autoplay),
            Body::Html(_) => None,
        };
        let may = Acts { acts: acts.clone(), input: sender.clone() };
        let view = object.view(source.size, None);
        let opened = open(engine.lease(display).await?, source, object, view, memory, Some(may), label).await?;
        opened.session.seen.store(seen, Ordering::SeqCst);
        Ok(Some((opened, video, shown)))
    };
    let mut early = Early::default();
    let left = async {
        early.gather(&inputs).await;
        Ok(None)
    };
    let Some((Opened { session, queues, .. }, video, shown)) = future::or(opening, left).await? else { return Ok(Left::Unseen) };
    used(session, queues, (inputs, early), output, control, (video, shown)).await
}

/// Has the user use the page until it ends, and says what became of it. `early` is what they did before it
/// was there, and `shown` what they did that to.
async fn used(
    session: Arc<Session>, queues: Queues, (inputs, early): (Receiver<Input>, Early), output: Sender<Output>,
    control: Receiver<Control>, (video, before): (Option<bool>, Option<Arc<RenderImage>>),
) -> Result<Left, Fault> {
    let tasks: Executor<'static> = Executor::new();
    let writer = tasks.spawn(session.clone().write_all(queues.writes));
    if session.video.is_none() {
        tasks.spawn(session.clone().find_window()).detach();
    }
    tasks.spawn(session.clone().follow_tile(queues.looks)).detach();
    let (frames, shown) = channel::unbounded();
    let run = run(&session, &tasks, (inputs, early), output.clone(), control, frames, (video, before));
    let shown = async { Err(present(&session, shown, output).await) };
    let changed = async {
        let _ = session.changed.1.recv().await;
        Ok(End::Changed)
    };
    let left = match tasks.run(future::or(changed, future::or(run, shown))).await {
        Ok(End::Left) => tasks.run(future::or(async {
            within(LEAVE, leave(&session)).await.unwrap_or(Err(Fault::Slow))
        }, session.serve(&tasks))).await.map(|(drawn, as_new)| Left::Page { drawn, as_new }),
        Ok(End::Unseen) => Ok(Left::Unseen),
        // Where a video was says nothing about another one.
        Ok(End::Changed) => Ok(Left::Changed(Memory { time: None, ..*session.memory.lock().unwrap() })),
        Err(fault) => Err(fault),
    };
    session.page.close();
    // What the page saved still reaches the host.
    session.writes.close();
    tasks.run(within(LEAVE, writer)).await;
    left
}

/// The page as the user left it, with a video paused where it was, and whether it opens like that again.
async fn leave(session: &Session) -> Result<(Drawn, bool), Fault> {
    // The browser draws no picture of a hidden page.
    *session.returning.lock().unwrap() = None;
    if let Some(turns) = session.show(true) {
        let _ = within(RETURNS, turns.recv()).await;
    }
    session.page.post("Page.stopScreencast", json!({}));
    let mut scrolled = Scrolled::default();
    if session.video.is_none() {
        scrolled = Scrolled::read(&session.page).await?;
        session.memory.lock().unwrap().scroll = scrolled.y;
    } else {
        let time = session.page.evaluate("leave()").await?.as_f64();
        let video = match &session.object.lock().unwrap().body {
            Body::Video(video) => Some(video.id()),
            Body::Html(_) => None,
        };
        session.memory.lock().unwrap().time = video.zip(time);
    }
    // A capture has the page's own density, whatever its window is.
    let view = session.object.lock().unwrap().view(*session.size.lock().unwrap(), Some(session.page.display()));
    session.page.resize(view);
    let [w, h] = view.sides();
    let dpr = view.effective_density(session.page.display());
    let _ = within(RETURNS, session.page.call("Runtime.evaluate", json!({
        "expression": drawn_at(w, h, dpr), "awaitPromise": true, "silent": true,
    }))).await;
    let image = session.page.capture().await?;
    let object = session.object.lock().unwrap();
    let memory = *session.memory.lock().unwrap();
    let size = *session.size.lock().unwrap();
    let drawn = Drawn {
        rev: if object.behind { 0 } else { object.rev },
        key: object.key(size),
        image: Some(image),
        whole: true,
        size: object.view(size, None).size,
        label: None,
        memory,
        scrollers: scrolled.parts,
        moves: object.moves(),
        plain: object.plain(),
    };
    Ok((drawn, scrolled.only && !session.touched.load(Ordering::SeqCst)))
}

/// Whether the page has at `at` what `before` shows there, though it may not be the same elsewhere. A
/// click that was meant for that is meant for this.
async fn still_there(session: &Session, before: &RenderImage, at: [f64; 2]) -> bool {
    let size = *session.size.lock().unwrap();
    let view = session.object.lock().unwrap().view(size, Some(f64::from(before.size(0).width.0) / size[0]));
    session.page.resize(view);
    session.page.capture().await.is_ok_and(|now| alike(before, &now, view.size, at))
}

/// Serves the page until the user leaves it.
async fn run(
    session: &Arc<Session>, tasks: &Executor<'static>, (inputs, mut early): (Receiver<Input>, Early), output: Sender<Output>,
    control: Receiver<Control>, frames: Sender<Event>, (video, before): (Option<bool>, Option<Arc<RenderImage>>),
) -> Result<End, Fault> {
    enum Step {
        Input(Option<Input>),
        Control(Option<Control>),
        Event(Option<Event>),
        Laid,
        Settled,
    }
    let page = &session.page;
    // Until the page has drawn, the tile's still stays up and the user's input waits.
    let (mut ready, mut laid) = (false, false);
    let left = session.memory.lock().unwrap().scroll;
    let (moves, runs) = {
        let object = session.object.lock().unwrap();
        (object.moves(), object.runs())
    };
    let static_layout = video.is_none() && !moves && left == 0.;
    let mut wheel = Wheels::default();
    let settle = Instant::now() + LIVE_SETTLE;
    loop {
        let step = future::or(
            future::or(async { Step::Input(inputs.recv().await.ok()) }, async { Step::Control(control.recv().await.ok()) }),
            future::or(async { Step::Event(page.event().await) }, async {
                if ready {
                    future::pending::<()>().await;
                }
                if !laid {
                    let laid = async { let _ = session.laid_out.1.recv().await; Step::Laid };
                    return future::or(laid, async { Timer::at(settle).await; Step::Settled }).await;
                }
                Timer::at(settle).await;
                Step::Settled
            }),
        ).await;
        laid |= matches!(step, Step::Laid);
        let told = match step {
            // One that nobody was in and that does not go on by itself still looks as the picture of its tile does.
            Step::Input(None) | Step::Control(None) => {
                let new = before.is_none() || video.is_some() || runs || session.visited.load(Ordering::SeqCst);
                return Ok(if ready && new { End::Left } else { End::Unseen });
            }
            Step::Input(Some(input)) if !ready => {
                early.hold(input);
                None
            }
            Step::Input(Some(input)) => {
                send(session, input, &mut wheel).await;
                None
            }
            Step::Control(Some(Control::Size(size, zoom, density))) => {
                *session.size.lock().unwrap() = size;
                *session.density.lock().unwrap() = density;
                let mut object = session.object.lock().unwrap();
                object.zoom = zoom;
                session.reshape(&object);
                None
            }
            Step::Control(Some(Control::Shown(shown))) => {
                session.approach(|near| near.shown = shown);
                None
            }
            Step::Control(Some(Control::Changed)) => {
                let _ = session.look.try_send(());
                None
            }
            Step::Control(Some(Control::Look)) => {
                session.apply_look();
                None
            }
            Step::Event(None) => return Err(Fault::Gone),
            Step::Event(Some(event)) => session.event(event, tasks),
            Step::Laid => None,
            Step::Settled => Some(Told::Ready { failed: false }),
        };
        // A static page can show its first layout without waiting for the kit's settling timer.
        let waits = static_layout || before.is_none() && left <= 0. || early.waits(left);
        let told = told.or_else(|| (!ready && laid && video.is_none() && waits).then_some(Told::Ready { failed: false }));
        match told {
            Some(Told::Ready { failed: true }) => return Err(Fault::Refused(NO_VIDEO.into())),
            Some(Told::Ready { .. }) if !ready => {
                ready = true;
                session.act(Act::Label(None));
                if video.is_none() && !session.seen.load(Ordering::SeqCst)
                    && let Some((before, at)) = before.as_ref().zip(early.press())
                {
                    let there = future::or(still_there(session, before, at), async {
                        let _ = session.serve::<()>(tasks).await;
                        false
                    }).await;
                    session.seen.store(there, Ordering::SeqCst);
                }
                session.casting.store(true, Ordering::SeqCst);
                session.reshape(&session.object.lock().unwrap());
                page.prepare();
                if let Some(autoplay) = video {
                    // The click that opened a video plays it, and is not one on its controls.
                    let mouse = |input: &Input| matches!(input, Input::Event(event) if event["kind"] == "mouse");
                    if autoplay || early.inputs.iter().any(mouse) {
                        page.post("Runtime.evaluate", json!({"expression": "video.play()", "userGesture": true}));
                    }
                    early.inputs.retain(|input| !mouse(input));
                }
                for input in early.inputs.drain(..) {
                    send(session, input, &mut wheel).await;
                }
            }
            Some(Told::Wheel { used }) => {
                if let Some(gesture) = wheel.told(used) {
                    let _ = output.send(Output::ScrollUnhandled(gesture)).await;
                }
            }
            Some(Told::Escape { used: false }) => session.act(Act::Leave),
            Some(Told::Typing(on)) if session.video.is_none() => session.act(Act::Typing(on)),
            Some(Told::Frame(frame)) => {
                let _ = frames.try_send(frame);
            }
            Some(Told::Crashed) => return Err(Fault::Gone),
            _ => {}
        }
    }
}

/// Which wheel gesture still waits for the page to say whether it scrolls: only its first event
/// decides who owns it.
#[derive(Default)]
pub(super) struct Wheels {
    asked: Option<u64>,
    last: u64,
}

impl Wheels {
    pub(super) fn sent(&mut self, event: &Value) {
        if let Some(gesture) = event["gesture"].as_u64()
            && gesture != self.last
        {
            self.last = gesture;
            self.asked = Some(gesture);
        }
    }

    /// The gesture that the board takes over, once the page has `used` its first event or not.
    pub(super) fn told(&mut self, used: bool) -> Option<u64> {
        self.asked.take().filter(|_| !used)
    }
}

async fn send(session: &Arc<Session>, event: Input, wheel: &mut Wheels) {
    session.visited.store(true, Ordering::SeqCst);
    if let Input::Event(event) = &event {
        session.approach(|near| near.follow(event));
    }
    // To scroll what is not quite what they saw does no harm.
    let harmless = matches!(&event, Input::Event(event) if event["kind"] == "focus" || event["kind"] == "scroll")
        || matches!(event, Input::ScrollEnd(_));
    // A page that its tile shows no more gets nothing either.
    if session.changed.0.is_closed() || !harmless && !session.seen.load(Ordering::SeqCst) {
        return;
    }
    let page = &session.page;
    let fine = *session.fine.lock().unwrap();
    let mut post = |event: &Value| {
        let Some((method, mut params)) = input(event) else { return };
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
        if gesture.is_some() || matches!(event["kind"].as_str(), Some("text" | "compose")) {
            session.touched.store(true, Ordering::SeqCst);
        }
        if event["kind"] == "scroll" {
            wheel.sent(event);
        }
        if session.video.is_none() && matches!(gesture, Some(Gesture::Click)) {
            page.post("Emulation.setFocusEmulationEnabled", json!({"enabled": true}));
        }
        for key in ["x", "y", "deltaX", "deltaY"] {
            if let Some(at) = params[key].as_f64() {
                params[key] = (at * fine).into();
            }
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
            if let Some(text) = within(Duration::from_secs(2), read).await.flatten().and_then(|clip| clip.text)
                && !text.is_empty() && !session.changed.0.is_closed()
            {
                session.touched.store(true, Ordering::SeqCst);
                page.post("Input.insertText", json!({"text": text}));
            }
        }
        Input::Ask { expression, reply } => {
            if let Some(Ok(said)) = within(Duration::from_secs(1), page.ask(&expression)).await {
                let _ = reply.try_send(said);
            }
        }
        Input::Answer(_) | Input::Cut | Input::PastePrimary { .. } => {}
    }
}

/// Shows the page's frames. Each is acknowledged once the viewer has painted it, so a page that
/// nobody sees draws nothing more, and one that is at rest sends nothing. One that the user is not at
/// goes slowly, and stops if it never rests. Ends only with the page, or if one of its pictures is not
/// one that can be shown: neither would the next ones be.
/// A script that ends once the page has painted at its restored CSS viewport and density.
fn drawn_at(w: f64, h: f64, dpr: f64) -> String {
    format!(
        "new Promise((done) => {{\n\
  let left = 2;\n\
  const look = () => Math.abs(innerWidth - {w}) <= 1 && Math.abs(innerHeight - {h}) <= 1 \
&& Math.abs(devicePixelRatio - {dpr}) < 0.01 && !left-- ? done() : requestAnimationFrame(look);\n\
  look();\n\
}})"
    )
}

async fn present(session: &Arc<Session>, frames: Receiver<Event>, output: Sender<Output>) -> Fault {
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
    let (mut next, mut hurried, mut drawn) = (None, 0, false);
    while let Some(mut frame) = match next.take() {
        Some(frame) => Some(frame),
        None => frames.recv().await.ok(),
    } {
        while let Ok(newer) = frames.try_recv() {
            if let Some(Sent { id, .. }) = frame.params() {
                acknowledge(id);
            }
            frame = newer;
        }
        let Some(Sent { id, metadata }) = frame.params() else { break };
        if session.returning.lock().unwrap().is_some() {
            acknowledge(id);
            continue;
        }
        let Some(image) = smol::unblock(move || picture(frame.json(), format)).await else { break };
        let (laid, window) = *session.laid.lock().unwrap();
        // Until the page is as large as its tile, that stretches what it has.
        let old = (metadata.width - window[0]).abs() > 1. || (metadata.height - window[1]).abs() > 1.;
        if laid.is_some_and(|laid| laid.elapsed() < RESIZED) && (old || bordered(&image))
            && let Some(Ok(newer)) = within(REDRAWN, frames.recv()).await
        {
            acknowledge(id);
            next = Some(newer);
            continue;
        }
        let (painted, done) = channel::bounded(1);
        let fine = *session.fine.lock().unwrap();
        let picture = Picture { image, size: [metadata.width, metadata.height].map(|side| side / fine), painted };
        if output.send(Output::Picture(picture)).await.is_err() {
            break;
        }
        if !std::mem::replace(&mut drawn, true) {
            let runs = session.object.lock().unwrap().runs();
            session.act(Act::Drawn { runs });
        }
        if done.recv().await == Ok(true) {
            session.seen.store(true, Ordering::SeqCst);
        }
        session.alone(PACE).await;
        acknowledge(id);
        if !session.is_alone() {
            hurried = 0;
            continue;
        }
        next = within(PACE / 4, frames.recv()).await.and_then(Result::ok);
        hurried = if next.is_some() { hurried + 1 } else { 0 };
        if hurried == RESTLESS {
            session.set_shown(false);
            session.alone(RELOOK).await;
            let shown = session.near.lock().unwrap().shown;
            session.set_shown(shown);
            hurried -= 2;
        }
    }
    Fault::Gone
}

/// Pages of a browser that is not there.
#[cfg(test)]
mod session_tests {
    use super::super::web_engine::{Queued, sent};
    use super::*;
    use std::fs;

    /// A page that someone uses, of a browser that is not there.
    struct Rig {
        session: Arc<Session>,
        queues: Queues,
        /// What the browser is sent.
        calls: Receiver<Queued>,
        acts: Receiver<Act>,
        input: Sender<Input>,
        inputs: Receiver<Input>,
    }

    fn html(rev: u64, props: Value) -> Object {
        let mut object = json!({"object": {"type": "html", "rev": rev, "props": {"html": "<p>"}}});
        object["object"]["props"].as_object_mut().unwrap().extend(props.as_object().unwrap().clone());
        Object::parse(&object, "/r", false).unwrap()
    }

    fn rig(link: Link) -> Rig {
        let (page, calls) = Page::fake();
        let source = Source {
            link, board: "brd".into(), opening: Some("o1".into()), root: "/r".into(), id: "obj".into(), size: [100., 50.],
        };
        let ((acts, asked), (input, inputs)) = (channel::unbounded(), channel::bounded(8));
        let may = Acts { acts, input: input.clone() };
        let (session, queues) = Session::new(page, source, html(5, json!({})), None, Memory::default(), Some(may));
        Rig { session, queues, calls, acts: asked, input, inputs }
    }

    #[cfg(unix)]
    fn local() -> Link {
        Link::Socket("/nonexistent/easl.sock".into())
    }

    #[cfg(windows)]
    fn local() -> Link {
        let absent = |name| std::path::Path::new(r"C:\nonexistent").join(name);
        Link::Relay(easl_desktop::Relay::local(&absent("easld.exe"), &absent("easl.sock")).unwrap())
    }

    impl Rig {
        fn click(&self) {
            self.session.permit.lock().unwrap().arm(Instant::now(), Gesture::Click);
        }

        /// Handles what the page has told, and runs what that starts for as long as it can go on.
        fn turn(&self, tasks: &Executor<'static>) {
            smol::block_on(async {
                while let Some(event) = future::poll_once(self.session.page.event()).await.flatten() {
                    self.session.event(event, tasks);
                }
            });
            while tasks.try_tick() {}
        }

        fn called(&self, method: &str) -> Vec<Value> {
            std::iter::from_fn(|| self.calls.try_recv().ok()).map(|call| sent(&call))
                .filter(|call| call["method"] == method).map(|call| call["params"].clone()).collect()
        }
    }

    fn asks(id: usize, url: &str, resource: &str) -> Value {
        json!({"requestId": id.to_string(), "frameId": "T", "resourceType": resource,
            "request": {"url": url, "method": "GET", "headers": {}}})
    }

    #[test]
    fn a_link_opens_once_and_only_for_the_users_own_click_on_it() {
        let link = |url: &str| json!({"name": "easlWatch", "executionContextId": 2, "payload": json!(["link", url]).to_string()});
        let remote = Link::Relay(easl_desktop::Relay::ssh("ssh", "host", None).unwrap());
        for (host, clicked, url, opens) in [
            (local(), true, "https://example.com/a", true),
            (local(), false, "https://example.com/a", false),
            (local(), true, "file:///etc/passwd", false),
            (local(), true, "https://canvas-kit.easl.invalid/other", false),
            (local(), true, "easl:key/team%2Fplan", true),
            (local(), false, "easl:key/team%2Fplan", false),
            (remote.clone(), true, "https://example.com/a", true),
            (remote.clone(), false, "https://example.com/a", false),
            (remote, true, "file:///etc/passwd", false),
        ] {
            let (rig, tasks) = (rig(host), Executor::new());
            if clicked {
                rig.click();
            }
            rig.session.page.feed("Runtime.bindingCalled", link(url));
            rig.session.page.feed("Runtime.bindingCalled", link(url));
            rig.turn(&tasks);
            let opened: Vec<_> = std::iter::from_fn(|| rig.acts.try_recv().ok())
                .map(|act| if let Act::Link { url, elsewhere: false } = act { url } else { panic!("another act") }).collect();
            assert_eq!(opened, if opens { vec![url] } else { vec![] }, "{url}, clicked: {clicked}");
        }
        // Wherever a script sends the page or its windows right after a click, nothing opens.
        let (rig, tasks) = (rig(local()), Executor::new());
        rig.click();
        rig.session.page.feed("Fetch.requestPaused", asks(1, "https://example.com/a", "Document"));
        rig.session.page.feed("Page.windowOpen", json!({"url": "https://example.com/a", "userGesture": true}));
        rig.turn(&tasks);
        assert!(rig.acts.is_empty());
        assert_eq!(rig.called("Fetch.failRequest")[0]["errorReason"], "Aborted");
    }

    #[test]
    fn a_page_does_nothing_for_a_user_who_left_it() {
        let rig = rig(local());
        rig.input.close();
        rig.click();
        rig.session.follow("https://example.com/a", false);
        rig.session.act(Act::Leave);
        assert!(rig.acts.is_empty());
    }

    #[test]
    fn easl_watch_typing_binding_parses_to_told_typing() {
        let (rig, tasks) = (rig(local()), Executor::new());
        for on in [true, false] {
            rig.session.page.feed(
                "Runtime.bindingCalled",
                json!({"name": "easlWatch", "executionContextId": 2, "payload": json!(["typing", on]).to_string()}),
            );
            let event = smol::block_on(rig.session.page.event()).unwrap();
            let told = rig.session.event(event, &tasks);
            assert!(matches!(told, Some(Told::Typing(flag)) if flag == on), "expected Told::Typing({on})");
        }
    }

    #[test]
    fn returning_a_hidden_html_page_restores_its_size_before_restarting_frames() {
        let rig = rig(local());
        *rig.session.size.lock().unwrap() = [618., 1082.];
        *rig.session.density.lock().unwrap() = 2.;
        rig.session.window.lock().unwrap().0 = Some(7);
        rig.session.casting.store(true, Ordering::SeqCst);

        // Hiding minimizes the window.
        rig.session.approach(|near| near.shown = false);
        let hide = sent(&rig.calls.try_recv().unwrap());
        assert_eq!(hide["method"], "Browser.setWindowBounds");
        assert_eq!(hide["params"]["bounds"]["windowState"], "minimized");
        assert!(rig.session.returning.lock().unwrap().is_none());

        // Returning into view sets `returning`, waits for setWindowBounds, re-applies setVisibleSize +
        // setDeviceMetricsOverride, waits for drawn_at, clears `returning`, and restarts screencast.
        rig.session.approach(|near| near.shown = true);
        assert!(rig.session.returning.lock().unwrap().is_some());

        smol::block_on(async {
            let show = sent(&rig.calls.recv().await.unwrap());
            assert_eq!(show["method"], "Browser.setWindowBounds");
            assert_eq!(show["params"]["bounds"]["windowState"], "normal");
            rig.session.page.reply(&show, json!({}));

            let mut saw_visible = false;
            let mut saw_metrics = false;
            let eval = loop {
                let call = sent(&rig.calls.recv().await.unwrap());
                match call["method"].as_str().unwrap() {
                    "Emulation.setVisibleSize" => {
                        assert_eq!(call["params"], json!({"width": 618., "height": 1082.}));
                        saw_visible = true;
                    }
                    "Emulation.setDeviceMetricsOverride" => {
                        assert_eq!(call["params"]["width"], 618);
                        assert_eq!(call["params"]["height"], 1082);
                        saw_metrics = true;
                    }
                    "Runtime.evaluate" => break call,
                    _ => {}
                }
            };
            assert!(saw_visible && saw_metrics, "must restore visible size and metrics before evaluating");
            assert!(rig.session.returning.lock().unwrap().is_some(), "returning stays armed until drawn_at resolves");
            rig.session.page.reply(&eval, json!({"result": {"type": "undefined"}}));

            let mut restarted = false;
            for _ in 0..4 {
                let call = sent(&rig.calls.recv().await.unwrap());
                if call["method"] == "Page.startScreencast" {
                    restarted = true;
                    break;
                }
            }
            assert!(restarted, "screencast must restart after returning page draws at its emulated size");
            assert!(rig.session.returning.lock().unwrap().is_none());
        });
    }

    #[test]
    fn a_page_with_something_to_act_on_is_not_plain() {
        for (text, plain) in [
            ("<h1>Build</h1><p>passed</p>", true), ("<a\n  href='/log'>Log</a>", false), ("<BUTTON>Retry</BUTTON>", false),
            ("<details><summary>More</summary></details>", false), ("<canvas-decisions></canvas-decisions>", false),
        ] {
            assert_eq!(html(1, json!({"html": text})).plain(), plain, "{text}");
        }
    }

    /// Its last picture keeps the browser busy, which the page that the user goes to waits for.
    #[test]
    fn a_page_that_nobody_was_in_ends_without_another_picture() {
        let picture = || Arc::new(RenderImage::new([image::Frame::new(image::RgbaImage::new(1, 1))]));
        for (html_of, had_picture, visited, takes) in [
            ("<p>", true, false, false), ("<img src=a.png>", true, false, false), ("<p>", true, true, true), ("<p>", false, false, true),
            // It may look otherwise by now.
            ("<script>setInterval(tick, 1000)</script>", true, false, true),
        ] {
            let Rig { session, queues: _queues, calls: _calls, acts, input, inputs } = rig(local());
            *session.object.lock().unwrap() = html(5, json!({"html": html_of}));
            *session.world.lock().unwrap() = Some(2);
            session.page.feed("Runtime.bindingCalled", json!({
                "name": "easlPost", "executionContextId": 2, "payload": r#"[1, {"type": "view.rendered"}]"#,
            }));
            let ((output, _shown), (_control, controls), (frames, _frames)) = (channel::unbounded(), channel::unbounded(), channel::unbounded());
            let tasks = Executor::new();
            let end = smol::block_on(async {
                let mut page = std::pin::pin!(run(
                    &session, &tasks, (inputs, Early::default()), output, controls, frames, (None, had_picture.then(picture)),
                ));
                assert!(future::poll_once(&mut page).await.is_none());
                assert!(matches!(acts.try_recv(), Ok(Act::Label(None))), "it is not there yet");
                if visited {
                    input.try_send(Input::Event(json!({"kind": "mouse", "action": "move", "x": 1, "y": 1}))).unwrap();
                    assert!(future::poll_once(&mut page).await.is_none());
                }
                input.close();
                page.await
            });
            assert_eq!(matches!(end, Ok(End::Left)), takes, "{html_of}, with a picture: {had_picture}, visited: {visited}");
        }
    }

    #[test]
    fn only_another_page_ends_the_one_that_is_used() {
        let props = json!({"html": "<p>", "ref": "main", "refSha": "a", "allowNetwork": ["x.com", "y.com"]});
        let with = |key: &str, value: Value| {
            let mut props = props.clone();
            props[key] = value;
            html(6, props)
        };
        for (key, value, ends) in [
            ("state", json!({"a": 1}), false), ("zoom", json!(2), false), ("title", json!("T"), false), ("refSha", json!("b"), false),
            ("html", json!("<b>"), true), ("allowNetwork", json!(["x.com"]), true),
            ("allowNetwork", json!(["x.com", "y.com", "z.com"]), true), ("ref", json!("other"), true),
        ] {
            let rig = rig(local());
            *rig.session.object.lock().unwrap() = html(5, props.clone());
            // What the page still has to save hides nothing of that.
            rig.session.writing.store(usize::from(ends), Ordering::SeqCst);
            rig.session.adopt(with(key, value.clone()));
            assert_eq!(rig.session.changed.0.is_closed(), ends, "{key}: {value}");
        }
        let rig = rig(local());
        *rig.session.object.lock().unwrap() = html(5, props.clone());
        rig.session.adopt(with("refSha", json!("b")));
        let object = rig.session.object.lock().unwrap();
        assert!(object.behind && object.body == html(5, props).body, "the page says it shows a commit that it does not");
    }

    /// The host's answers, one after the other, of which one with an `error` refuses. Tells what it was asked.
    #[cfg(unix)]
    fn host(path: &std::path::Path, answers: Vec<Value>) -> Receiver<Value> {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::fs::PermissionsExt;
        let host = std::os::unix::net::UnixListener::bind(path).unwrap();
        // The viewer refuses a socket that others may use.
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        let (tell, asked) = channel::unbounded();
        std::thread::spawn(move || for answer in answers {
            let (mut stream, _) = host.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let mut request: Value = serde_json::from_str(&line).unwrap();
            let id = request["id"].take();
            tell.try_send(request).unwrap();
            let reply = match answer.get("error") {
                Some(error) => json!({"id": id, "ok": false, "error": error}),
                None => json!({"id": id, "ok": true, "result": answer}),
            };
            stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
        });
        asked
    }

    #[test]
    fn a_static_still_waits_for_its_own_document_to_load() {
        let Rig { session, .. } = rig(local());
        session.page.feed("Page.frameNavigated", json!({"frame": {"id": "T", "url": "about:blank"}}));
        session.page.feed("Page.loadEventFired", json!({}));
        session.page.feed("Page.frameNavigated", json!({"frame": {"id": "T", "url": format!("{ORIGIN}{}", session.path())}}));
        session.page.feed("Page.loadEventFired", json!({}));
        let (_look, looks) = channel::bounded(1);
        let result = smol::block_on(shot(&session, (SETTLE, true), looks, async |_: &Page| {
            assert!(session.at_page.load(Ordering::SeqCst), "captured the browser's initial blank frame");
            Ok(())
        })).unwrap();
        assert!(matches!(result, Some(((), Some(Ready { failed: false })))));
    }

    #[cfg(unix)]
    #[test]
    fn a_still_of_a_page_that_its_tile_shows_no_more_ends_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        let answer = |rev: u64, props: Value| json!({"object": {"type": "html", "rev": rev, "props": props}});
        let asked = host(&socket, vec![
            answer(6, json!({"html": "<p>", "zoom": 2, "state": {"a": 1}})),
            answer(7, json!({"html": "<p>", "allowNetwork": ["x.com"]})),
        ]);
        let Rig { session, calls, .. } = rig(Link::Socket(socket));
        let session = Arc::new(Session { acts: None, ..Arc::into_inner(session).unwrap() });
        let (look, looks) = channel::bounded(1);
        smol::block_on(async {
            let page = session.clone();
            let mut still = smol::spawn(async move { shot(&page, (SETTLE, false), looks, Page::capture).await.map(|shot| shot.is_some()) });
            look.send(()).await.unwrap();
            look.send(()).await.unwrap();
            let ended = within(Duration::from_secs(5), &mut still).await.expect("it goes on until it has settled");
            assert_eq!(ended, Ok(false));
        });
        assert_eq!(asked.len(), 2, "the first look, which found the same page, ended it");
        assert!(calls.is_empty(), "a page that is only drawn was told of its tile");
        assert_eq!(session.object.lock().unwrap().rev, 5);
    }

    /// The replacement of a page comes while the user types into it.
    #[test]
    fn typing_never_goes_on_in_a_page_that_replaced_the_one_the_user_saw() {
        let Rig { session, queues, calls, input, inputs, .. } = rig(local());
        let key = |plain: &str| {
            let key = json!({"kind": "key", "action": "down", "code": 0, "plain": plain, "chars": plain, "repeat": false, "mods": 0});
            input.try_send(Input::Event(key)).is_ok()
        };
        let (output, shown) = channel::bounded(4);
        let (_control, controls) = channel::bounded(1);
        let page = session.clone();
        smol::block_on(async {
            let call = async |method: &str| loop {
                let call = sent(&within(Duration::from_secs(5), calls.recv()).await.expect("no such call").unwrap());
                if call["method"] == method {
                    return call["params"].clone();
                }
                assert_ne!(call["method"], "Input.dispatchKeyEvent", "{call}");
            };
            let used = smol::spawn(used(session, queues, (inputs, Early::default()), output, controls, (None, None)));
            page.page.feed("Runtime.executionContextCreated", json!({"context": {"id": 1, "auxData": {"isDefault": true, "frameId": "T"}}}));
            // Nobody has seen this page: the still may be of an older one.
            assert!(key("a"));
            let ready = json!([1, {"type": "view.rendered"}]).to_string();
            page.page.feed("Runtime.bindingCalled", json!({"name": "easlPost", "executionContextId": 1, "payload": ready}));
            call("Page.startScreencast").await;
            assert!(key("b"));
            let mut png = Vec::new();
            image::RgbaImage::new(4, 2).write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png).unwrap();
            page.page.feed("Page.screencastFrame", json!({
                "sessionId": 1, "data": STANDARD.encode(png), "metadata": {"deviceWidth": 100., "deviceHeight": 50.},
            }));
            let Ok(Output::Picture(picture)) = shown.recv().await else { panic!("no picture") };
            picture.painted.send(true).await.unwrap();
            call("Page.screencastFrameAck").await;
            assert!(key("c"));
            assert_eq!(call("Input.dispatchKeyEvent").await["text"], "c");
            // A paste that is still being read when the page goes.
            let (text, read) = channel::bounded::<String>(1);
            input.try_send(Input::Paste(Box::pin(async move {
                Some(easl_desktop::browser_surface::Clip { text: read.recv().await.ok(), ..Default::default() })
            }))).unwrap();
            while !input.is_empty() {
                Timer::after(Duration::from_millis(1)).await;
            }
            page.adopt(html(6, json!({"html": "<input autofocus>"})));
            let _ = text.try_send("secret".into());
            // The page may have ended by now, and takes no more input then.
            key("d");
            assert!(matches!(used.await, Ok(Left::Changed(_))));
            let rest: Vec<Value> = std::iter::from_fn(|| calls.try_recv().ok()).map(|call| sent(&call)["method"].clone()).collect();
            assert_eq!(rest, ["Target.disposeBrowserContext"], "the page went on");
            assert!(input.is_closed(), "the viewer still believes that the page takes keys");
        });
    }

    /// What the page hears of each of its messages, with a click before those that have one, and what the host
    /// was asked, which answers with `answers`.
    #[cfg(unix)]
    fn talk(messages: Vec<(bool, Value)>, answers: Vec<Value>) -> (Vec<Reply>, Vec<Value>) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        let asked = host(&socket, answers);
        let rig = rig(Link::Socket(socket));
        *rig.session.object.lock().unwrap() = html(5, json!({"state": {"pick": "b"}}));
        smol::block_on(async {
            let writer = smol::spawn(rig.session.clone().write_all(rig.queues.writes.clone()));
            let mut heard = vec![];
            for (clicked, message) in messages {
                if clicked {
                    rig.click();
                }
                heard.push(rig.session.handle(Message::parse(&message).unwrap()).await);
            }
            rig.session.writes.close();
            writer.await;
            (heard, std::iter::from_fn(|| asked.try_recv().ok()).collect())
        })
    }

    #[cfg(unix)]
    #[test]
    fn a_page_reaches_its_agent_and_each_click_wakes_it_once() {
        let (submit, send) = (json!({"type": "state.submit", "keys": ["pick", "note"]}), json!({"type": "send", "payload": {"a": 1}}));
        let queued = json!({"terminal": "obj_t", "message": "msg_1"});
        let taken = json!({"terminal": "obj_t", "message": "msg_2",
            "object": {"type": "html", "rev": 6, "props": {"html": "<p>", "state": {"submitted": {"id": "sub_x"}}}}});
        let (heard, asked) = talk(
            vec![(true, submit.clone()), (false, submit.clone()), (true, send.clone()), (false, send), (true, submit)],
            vec![taken, queued.clone(), queued.clone(), json!({"error": {"code": "unavailable", "message": "the agent exited"}})],
        );
        let id = heard[0].as_ref().unwrap()["id"].clone();
        assert!(id.as_str().unwrap().starts_with("sub_"));
        assert_eq!(heard[0], Ok(json!({"id": id, "terminal": "obj_t", "message": "msg_2"})));
        assert_eq!(heard[1], Err("Submit requires a fresh native click or key".into()));
        assert_eq!(heard[2..4], [Ok(queued.clone()), Ok(queued)]);
        assert_eq!(heard[4], Err("the agent exited".into()));
        let call = |rest: Value| {
            let mut params = json!({"board": "brd", "opening": "o1", "id": "obj"});
            params.as_object_mut().unwrap().extend(rest.as_object().unwrap().clone());
            json!({"id": null, "method": "page.send", "params": params})
        };
        assert_eq!(asked[..3], [
            call(json!({"submit": {"id": id, "fields": {"pick": "b", "note": null}}, "gesture": true})),
            call(json!({"payload": {"a": 1}, "gesture": true})),
            call(json!({"payload": {"a": 1}, "gesture": false})),
        ]);
        // The host has the answer to the first: its draft is gone.
        assert_eq!(asked[3]["params"]["submit"]["fields"], json!({"pick": null, "note": null}));
        assert_eq!(asked.len(), 4, "a page without a click asked the host");
    }

    #[cfg(unix)]
    #[test]
    fn an_older_host_records_a_submission_and_takes_no_message() {
        let unknown = json!({"error": {"code": "invalid_params", "message": "unknown method page.send"}});
        let (heard, asked) = talk(
            vec![(true, json!({"type": "state.submit", "keys": ["pick"]})), (true, json!({"type": "send", "payload": 1}))],
            vec![unknown.clone(), json!({}), unknown],
        );
        let id = heard[0].as_ref().unwrap()["id"].clone();
        assert_eq!(heard, [Ok(json!({"id": id})), Err("canvasKit.send is unsupported on this host: use canvasKit.submit".into())]);
        assert_eq!(asked[1]["method"], "object.update");
        let state = &asked[1]["params"]["props"]["state"];
        assert_eq!((&state["pick"], &state["submitted"]["id"], &state["submitted"]["fields"]), (&Value::Null, &id, &json!({"pick": "b"})));
    }

    #[test]
    fn a_page_that_asks_for_too_much_at_once_is_refused_the_rest() {
        let (rig, tasks) = (rig(local()), Executor::new());
        rig.session.page.feed("Runtime.executionContextCreated", json!({"context": {"id": 1, "auxData": {"isDefault": true, "frameId": "T"}}}));
        // The browser accepts none of the answers yet.
        for id in 0..REQUESTS + 3 {
            rig.session.page.feed("Fetch.requestPaused", asks(id, &format!("{ORIGIN}/kit/vendor/mermaid.min.js"), "Script"));
        }
        rig.turn(&tasks);
        let refused = rig.called("Fetch.failRequest");
        assert_eq!(refused.len(), 3);
        assert_eq!(refused[0]["requestId"], REQUESTS.to_string());

        let post = |id: usize, message: Value| rig.session.page.feed("Runtime.bindingCalled", json!({
            "name": "easlPost", "executionContextId": 1, "payload": json!([id, message]).to_string(),
        }));
        post(1, json!({"type": "state.get", "key": "x".repeat(PAYLOAD_BYTES)}));
        rig.turn(&tasks);
        assert!(rig.called("Runtime.evaluate")[0]["expression"].as_str().unwrap().starts_with("__easlReply(1,null,\"message too large"));
        for id in 0..=WAITING {
            post(id, json!({"type": "state.set", "key": "a", "value": 1}));
        }
        rig.turn(&tasks);
        let answers = rig.called("Runtime.evaluate");
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert_eq!(answers[0]["expression"], format!("__easlReply({WAITING},null,\"too many outstanding requests\")"));
    }

    #[test]
    fn an_answer_that_does_not_fit_with_those_on_their_way_is_refused() {
        let (rig, tasks) = (rig(local()), Executor::new());
        let held = rig.session.bytes.take(IN_FLIGHT - 100).unwrap();
        rig.session.page.feed("Fetch.requestPaused", asks(1, &format!("{ORIGIN}/kit/canvas-kit.js"), "Script"));
        rig.turn(&tasks);
        assert_eq!(rig.called("Fetch.failRequest").len(), 1);
        drop(held);
        rig.session.page.feed("Fetch.requestPaused", asks(2, &format!("{ORIGIN}/kit/canvas-kit.js"), "Script"));
        rig.turn(&tasks);
        smol::block_on(tasks.run(async {
            let answer = sent(&within(Duration::from_secs(5), rig.calls.recv()).await.unwrap().unwrap());
            assert_eq!(answer["method"], "Fetch.fulfillRequest");
            assert!(rig.session.bytes.take(IN_FLIGHT).is_none(), "an answer on its way takes no room");
            rig.session.page.reply(&answer, json!({}));
            within(Duration::from_secs(5), async {
                while rig.session.bytes.take(IN_FLIGHT).is_none() {
                    future::yield_now().await;
                }
            }).await.expect("a delivered answer still takes room");
        }));
    }

    #[test]
    fn a_file_in_git_is_read_only_as_far_as_an_excerpt_goes() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let ran = std::process::Command::new("git").current_dir(dir.path()).args(args)
                .envs([("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_CONFIG_NOSYSTEM", "1")])
                .envs(["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"].map(|name| (name, "t")))
                .output().unwrap();
            assert!(ran.status.success(), "{args:?}: {}", String::from_utf8_lossy(&ran.stderr));
        };
        git(&["init", "-q"]);
        for (name, size) in [("fits", EXCERPT_BYTES), ("over", EXCERPT_BYTES + 1), ("far", 3 * EXCERPT_BYTES)] {
            fs::write(dir.path().join(name), vec![b'x'; size as usize]).unwrap();
        }
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "x"]);
        let read = |name: &str| smol::block_on(blob(dir.path().to_str().unwrap(), "HEAD", name)).map(|bytes| bytes.len() as u64);
        assert_eq!(read("fits"), Ok(EXCERPT_BYTES));
        assert_eq!((read("over"), read("far")), (Err(Missing::TooLarge), Err(Missing::TooLarge)));
        assert_eq!(read("none"), Err(Missing::NotFound));
    }

    #[test]
    fn a_live_theme_change_updates_media_backdrop_and_theme_style() {
        let rig = rig(local());
        assert!(rig.session.document().contains("<style id=\"easl-theme\">"));
        rig.session.apply_look();
        let mut methods = Vec::new();
        let mut eval_expr = None;
        while let Ok(queued) = rig.calls.try_recv() {
            let msg = sent(&queued);
            let method = msg["method"].as_str().unwrap_or_default().to_owned();
            if method == "Runtime.evaluate" {
                eval_expr = msg["params"]["expression"].as_str().map(str::to_owned);
            }
            methods.push(method);
        }
        assert!(methods.iter().any(|m| m == "Emulation.setEmulatedMedia"), "missing setEmulatedMedia: {methods:?}");
        assert!(methods.iter().any(|m| m == "Emulation.setDefaultBackgroundColorOverride"), "missing backdrop override: {methods:?}");
        let expr = eval_expr.expect("missing Runtime.evaluate to update #easl-theme");
        assert!(expr.contains("easl-theme") && expr.contains("--canvas-background:"), "unexpected expr: {expr}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::Path};

    #[test]
    fn ranges_stay_inside_the_file_and_one_answer() {
        assert_eq!(range(Some("bytes=0-"), 10, CHUNK), Some((0, 10)));
        assert_eq!(range(Some("bytes=4-6"), 10, CHUNK), Some((4, 3)));
        assert_eq!(range(Some("bytes=4-600"), 10, CHUNK), Some((4, 6)));
        assert_eq!(range(Some("bytes=5-"), 3 * CHUNK, CHUNK), Some((5, CHUNK)));
        for header in ["bytes=10-", "bytes=6-4", "bytes=-5", "bytes=a-b", "items=0-1"] {
            assert_eq!(range(Some(header), 10, CHUNK), None, "{header}");
        }
        assert_eq!(range(Some("bytes=0-"), 0, CHUNK), None);
    }

    #[test]
    fn what_the_user_does_before_the_page_is_there_waits_with_only_the_last_of_a_long_way() {
        let mouse = |action: &str, x: usize| Input::Event(json!({"kind": "mouse", "action": action, "x": x, "y": 7}));
        let mut early = Early::default();
        early.hold(mouse("move", 0));
        early.hold(mouse("down", 3));
        for x in 0..2 * EARLY {
            early.hold(mouse("drag", x));
        }
        early.hold(mouse("up", 9));
        early.hold(mouse("down", 5));
        let last: Vec<_> = early.inputs[EARLY - 1..].iter().map(|input| {
            let Input::Event(event) = input else { panic!("not an event") };
            (event["action"].as_str().unwrap().to_owned(), event["x"].as_u64().unwrap())
        }).collect();
        assert_eq!(last, [("drag".into(), 2 * EARLY as u64 - 1), ("up".into(), 9), ("down".into(), 5)]);
        assert_eq!(early.press(), Some([3., 7.]));
    }

    #[test]
    fn a_click_is_for_a_page_that_looks_the_same_where_it_was() {
        // A page of 100 by 50 pixels, two to a point, with another word at its end.
        let page = |word: u8| RenderImage::new([image::Frame::new(image::RgbaImage::from_fn(200, 100, |x, _| {
            image::Rgba([if x >= 160 { word } else { 40 }; 4])
        }))]);
        let (one, other) = (page(200), page(90));
        let size = [100., 50.];
        assert!(alike(&one, &other, size, [20., 25.]) && alike(&one, &other, size, [0., 0.]));
        assert!(!alike(&one, &other, size, [70., 25.]) && !alike(&one, &other, size, [99., 49.]));
        assert!(alike(&one, &page(202), size, [99., 49.]));
        let small = RenderImage::new([image::Frame::new(image::RgbaImage::new(100, 50))]);
        assert!(!alike(&one, &small, size, [20., 25.]));
    }

    #[test]
    fn a_wheel_wakes_only_a_page_that_has_more_that_way() {
        let page: Scrolled = serde_json::from_value(json!({
            "y": 40, "only": true, "parts": [[[0, 0, 300, 200], [false, true, false, false]], [[20, 20, 100, 50], [false, false, false, true]]],
        })).unwrap();
        let takes = |at, delta| page.parts.iter().any(|part| part.takes(at, delta));
        assert!(takes([200., 100.], [0., -48.]) && !takes([200., 100.], [0., 48.]));
        assert!(!takes([200., 100.], [-48., 0.]) && takes([50., 40.], [-48., 0.]) && !takes([50., 40.], [48., 0.]));
        assert!(!takes([300., 100.], [0., -48.]));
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
    fn a_video_starts_where_the_user_left_it_and_another_one_at_its_start() {
        let video = |path: &str| Video {
            path: path.into(), poster: None, looped: false, muted: false, autoplay: false, start: 5.,
        };
        let memory = Memory { scroll: 0., time: Some((video("a.mp4").id(), 90.)) };
        assert_eq!((memory.at(&video("a.mp4")), memory.at(&video("b.mp4"))), (90., 5.));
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
