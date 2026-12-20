use super::{Viewer, canvas_edit::Selection};
use crate::{clipboard, text_input::clipboard_request_id};
use easl_desktop::{BatchEdit, Camera, ClipboardObject, EditAction, Frame, Host, Kind, PasteObject, Scene, TransportError};
use gpui::{Context, SharedString, Window};
use serde::Deserialize;
use serde_json::{Value, json};
use smol::channel::{self, Receiver, Sender};
use std::{
    cell::OnceCell,
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}},
};

const FORMAT: &str = "easl-canvas:1\n";
const OFFSET: f64 = 28.;
const UNAVAILABLE: &str = "Board editing is unavailable.";
const NOT_OBJECTS: &str = "The clipboard does not contain easl objects.";
const TOO_LARGE: &str = "These objects are too large to copy together.";
static LATEST_COPY: AtomicU64 = AtomicU64::new(0);
static COPY_RECEIPT: Mutex<Option<CopyReceipt>> = Mutex::new(None);

#[derive(Clone)]
struct CopyReceipt {
    sequence: u64,
    opens: Receiver<()>,
    written: Arc<AtomicBool>,
}

struct CopyRequest {
    sequence: u64,
    _open: Sender<()>,
    written: Arc<AtomicBool>,
}

impl CopyRequest {
    fn new() -> Self {
        let sequence = LATEST_COPY.fetch_add(1, Ordering::Relaxed) + 1;
        let (open, opens) = channel::bounded(1);
        let written = Arc::new(AtomicBool::new(false));
        *COPY_RECEIPT.lock().unwrap() = Some(CopyReceipt { sequence, opens, written: written.clone() });
        Self { sequence, _open: open, written }
    }

    fn current(&self) -> bool {
        LATEST_COPY.load(Ordering::Relaxed) == self.sequence
    }
}

#[derive(Default, Deserialize)]
struct Skipped {
    #[serde(default)]
    terminals: usize,
    #[serde(default)]
    questions: usize,
    #[serde(skip)]
    unsupported: usize,
}

impl Skipped {
    fn tile(&mut self, kind: &str) -> bool {
        let count = match kind {
            "terminal" => &mut self.terminals,
            "question" => &mut self.questions,
            _ => return false,
        };
        *count = count.saturating_add(1);
        true
    }

    fn notice(&self, message: &str) -> String {
        let mut parts = [(self.terminals, "terminal"), (self.questions, "question"), (self.unsupported, "unsupported object")]
            .into_iter().filter(|(n, _)| *n != 0).peekable();
        let mut text = message.to_owned();
        if parts.peek().is_some() {
            text.push_str(" Skipped ");
            while let Some((n, kind)) = parts.next() {
                use std::fmt::Write as _;
                let _ = write!(text, "{n} {kind}{}", if n == 1 { "" } else { "s" });
                if parts.peek().is_some() {
                    text.push_str(if parts.clone().count() == 1 { " and " } else { ", " });
                }
            }
            text.push('.');
        }
        text
    }
}

#[derive(Deserialize)]
struct CanvasClipboard {
    objects: Vec<ClipboardObject>,
    #[serde(rename = "sourceBoard")]
    source_board: Option<String>,
    #[serde(flatten)]
    skipped: Skipped,
}

struct ClipboardLine(Vec<u8>);

impl ClipboardLine {
    fn new() -> Self {
        Self([FORMAT.as_bytes(), b"{\"objects\":["].concat())
    }

    fn push(&mut self, object: &ClipboardObject) -> Result<(), String> {
        if self.0.last() == Some(&b'}') {
            self.write_all(b",").map_err(|_| TOO_LARGE.to_owned())?;
        }
        serde_json::to_writer(self, object).map_err(|_| TOO_LARGE.to_owned())
    }

    fn finish(mut self, board: &str, skipped: Skipped) -> Result<String, String> {
        write!(self, "],\"terminals\":{},\"questions\":{},\"sourceBoard\":", skipped.terminals, skipped.questions)
            .map_err(|_| TOO_LARGE.to_owned())?;
        serde_json::to_writer(&mut self, board).map_err(|_| TOO_LARGE.to_owned())?;
        self.write_all(b"}").map_err(|_| TOO_LARGE.to_owned())?;
        Ok(String::from_utf8(self.0).expect("JSON is UTF-8"))
    }
}

impl Write for ClipboardLine {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > clipboard::CANVAS_BYTES - self.0.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct SourceObject {
    id: String,
    rev: u64,
    z: f64,
    endpoints: Option<[[f64; 2]; 2]>,
}

fn sources(scene: &Scene, selection: &Selection) -> (Vec<SourceObject>, Skipped) {
    let mut objects: Vec<_> = scene.on_board().filter(|object| selection.contains(&object.id)).collect();
    let mut skipped = Skipped::default();
    if objects.iter().any(|object| !object.members().is_empty()) {
        let index: HashMap<_, _> = scene.on_board().map(|object| (object.id.as_str(), object)).collect();
        let mut seen: HashSet<_> = objects.iter().map(|object| object.id.as_str()).collect();
        let mut i = 0;
        while i < objects.len() {
            for member in objects[i].members() {
                if seen.insert(member.as_str()) && let Some(&object) = index.get(member.as_str()) {
                    objects.push(object);
                }
            }
            i += 1;
        }
    }
    objects.retain(|object| {
        !skipped.tile(object.kind.as_str()) && !object.archived() && !matches!(object.kind, Kind::Unknown(_))
    });
    if objects.iter().all(|object| object.kind == Kind::Group) {
        return (Vec::new(), skipped);
    }
    let objects = objects.into_iter().map(|object| SourceObject {
        id: object.id.clone(),
        rev: object.rev,
        z: object.z,
        endpoints: object.arrow().map(|arrow| {
            let path = arrow.path();
            let frame = object.frame;
            [
                path.first().copied().unwrap_or([frame.x, frame.y]),
                path.last().copied().unwrap_or([frame.x + frame.w, frame.y + frame.h]),
            ]
        }),
    }).collect();
    (objects, skipped)
}

struct LiveObjects {
    objects: Vec<ClipboardObject>,
    ends: HashMap<String, [[f64; 2]; 2]>,
}

fn source_error(id: &str, error: TransportError, duplicate: bool) -> String {
    if duplicate && matches!(&error, TransportError::Server { code, .. } if code == "conflict") {
        return "An object changed. Duplicate again.".into();
    }
    format!("{id}: {error}")
}

async fn read_sources(
    host: Host, epoch: u64, mut sources: Vec<SourceObject>, duplicate: bool, current: impl Fn() -> bool,
) -> Result<LiveObjects, String> {
    sources.sort_unstable_by(|a, b| a.z.total_cmp(&b.z).then_with(|| a.id.cmp(&b.id)));
    let mut objects = Vec::with_capacity(sources.len());
    let mut ends = HashMap::new();
    let mut bytes = 0;
    for source in sources {
        if !current() {
            return Err(String::new());
        }
        let object = host.clipboard_object(epoch, source.id.clone(), source.rev).await
            .map_err(|error| source_error(&source.id, error, duplicate))?;
        bytes += object.wire_bytes;
        if bytes > clipboard::CANVAS_BYTES {
            return Err(TOO_LARGE.to_owned());
        }
        if let Some(points) = source.endpoints {
            ends.insert(source.id, points);
        }
        objects.push(object);
    }
    Ok(LiveObjects { objects, ends })
}

fn frame_ends(frame: Frame) -> [[f64; 2]; 2] {
    [[frame.x, frame.y], [frame.x + frame.w, frame.y + frame.h]]
}

impl LiveObjects {
    fn clipboard(mut self, board: &str, skipped: Skipped) -> Result<String, String> {
        let order = group_order(&self.objects).map_err(str::to_owned)?;
        let mut kept = vec![false; self.objects.len()];
        for i in order {
            kept[i] = true;
        }
        let copied: HashSet<_> = if self.ends.is_empty() { HashSet::new() } else {
            self.objects.iter().zip(&kept).filter(|(_, keep)| **keep)
                .map(|(object, _)| object.id.clone()).collect()
        };
        let mut line = ClipboardLine::new();
        for (mut object, keep) in self.objects.into_iter().zip(kept) {
            if !keep {
                continue;
            }
            if let Some(points) = self.ends.remove(&object.id) {
                for (key, point) in ["from", "to"].into_iter().zip(points) {
                    if let Some(binding) = object.props.get_mut(key)
                        && let Some(id) = binding.get("object").and_then(Value::as_str)
                        && !copied.contains(id)
                    {
                        *binding = json!({ "point": point });
                    }
                }
            }
            line.push(&object)?;
        }
        line.finish(board, skipped)
    }
}

fn members(object: &ClipboardObject) -> impl Iterator<Item = &str> {
    (object.kind == "group").then(|| object.props.get("members")).flatten()
        .and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)
}

fn group_order(objects: &[ClipboardObject]) -> Result<Vec<usize>, &'static str> {
    let by_id: HashMap<_, _> = objects.iter().enumerate().map(|(i, object)| (object.id.as_str(), i)).collect();
    if by_id.len() != objects.len() || by_id.contains_key("") {
        return Err(NOT_OBJECTS);
    }
    let mut parents = vec![Vec::new(); objects.len()];
    for (i, object) in objects.iter().enumerate() {
        for member in members(object).filter_map(|id| by_id.get(id).copied()) {
            parents[member].push(i);
        }
    }
    let mut kept: Vec<_> = objects.iter().map(|object| object.kind != "group").collect();
    let mut nonempty: Vec<_> = (0..objects.len()).filter(|&i| kept[i]).collect();
    let mut cursor = 0;
    while cursor < nonempty.len() {
        for &group in &parents[nonempty[cursor]] {
            if !std::mem::replace(&mut kept[group], true) {
                nonempty.push(group);
            }
        }
        cursor += 1;
    }
    let mut children = vec![0; objects.len()];
    for &member in &nonempty {
        for &group in &parents[member] {
            children[group] += 1;
        }
    }
    // A group fits its existing members on creation. Other object references can point forward.
    let mut ready: BinaryHeap<_> = nonempty.iter().filter(|&&i| children[i] == 0)
        .map(|&i| Reverse(i)).collect();
    let mut order = Vec::with_capacity(nonempty.len());
    while let Some(Reverse(i)) = ready.pop() {
        order.push(i);
        for &group in &parents[i] {
            children[group] -= 1;
            if children[group] == 0 {
                ready.push(Reverse(group));
            }
        }
    }
    if order.len() == nonempty.len() { Ok(order) } else { Err("The objects contain a group cycle.") }
}

fn relative_path(path: &str) -> bool {
    !path.is_empty() && path.trim() == path && !path.starts_with(['/', '~'])
        && !path.contains(['\\', ':']) && !path.contains(char::is_control)
        && path.split('/').all(|part| part == "." || !part.ends_with(['.', ' ']))
}

fn path_value(value: &Value) -> bool {
    value.as_str().is_some_and(relative_path)
}

struct ClipboardRoot<'a> {
    path: &'a Path,
    local: bool,
    canonical: OnceCell<Option<PathBuf>>,
}

impl<'a> ClipboardRoot<'a> {
    fn new(root: &'a str, local: bool) -> Self {
        Self { path: Path::new(root), local, canonical: OnceCell::new() }
    }

    fn allows(&self, value: &Value) -> bool {
        let Some(raw) = value.as_str() else { return false };
        if relative_path(raw) {
            return true;
        }
        let path = Path::new(raw);
        if !raw.starts_with('/') || !self.path.has_root() || raw.trim() != raw || raw.contains('\\')
            || path.components().any(|part| part == Component::ParentDir)
        {
            return false;
        }
        let Ok(suffix) = path.strip_prefix(self.path) else { return false };
        if suffix.as_os_str().is_empty() || !suffix.components().all(|part| {
            matches!(part, Component::Normal(name) if name.to_str().is_some_and(relative_path))
        }) {
            return false;
        }
        // A remote absolute path must be equivalent to a relative path already allowed on that host.
        if !self.local {
            return true;
        }
        let Some(root) = self.canonical.get_or_init(|| self.path.canonicalize().ok()) else { return false };
        let mut existing = path;
        loop {
            match existing.canonicalize() {
                Ok(resolved) => return resolved.starts_with(root) && (existing != path || resolved != *root),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    // A missing leaf is OK; a dangling link is not a missing leaf.
                    if !existing.symlink_metadata().is_err_and(|err| err.kind() == io::ErrorKind::NotFound) {
                        return false;
                    }
                    let Some(parent) = existing.parent() else { return false };
                    existing = parent;
                }
                Err(_) => return false,
            }
        }
    }
}

fn public_url(value: &Value) -> bool {
    value.as_str().is_some_and(|url| {
        (url == "about:blank" || url.split_once("://").is_some_and(|(scheme, tail)| {
            (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
                && !tail.is_empty() && !tail.starts_with(['/', '?', '#'])
        })) && !url.contains('\\') && !url.contains(|c: char| c.is_whitespace() || c.is_control())
    })
}

fn sanitize(object: &mut ClipboardObject, root: &ClipboardRoot<'_>) -> bool {
    let props = &mut object.props;
    // Clipboard text can come from any app. Keep only fields meant to travel to another board.
    let allowed = match object.kind.as_str() {
        "note" => &["markdown", "title", "root", "zoom"][..],
        "html" => &["html", "title", "root", "state", "zoom"],
        "browser" => &["url", "title", "pageTitle", "reloadOnChange", "zoom"],
        "code" => &["path", "range", "anchor", "symbol", "caption", "diffBase", "pinnedCommit", "zoom"],
        "changes" => &["root", "base", "head", "paths", "title", "reviewed", "viewed", "zoom"],
        "image" => &["path", "caption", "title"],
        "video" => &["path", "poster", "loop", "muted", "autoplay", "startTime", "title"],
        "diagram" => &["kind", "path", "symbol", "line", "direction", "depth", "expanded", "title", "knowledge", "zoom"],
        "shape" => &["kind", "text", "points", "color", "fill", "textSize"],
        "arrow" => &["from", "to", "relation", "label", "color", "route"],
        "group" => &["members", "title", "color", "padding", "flow"],
        _ => return false,
    };
    props.retain(|field, _| allowed.contains(&field.as_str()));
    let strip_unsafe = |props: &mut serde_json::Map<String, Value>, field| {
        if props.get(field).is_some_and(|value| !path_value(value)) {
            props.remove(field);
        }
    };
    match object.kind.as_str() {
        "note" | "html" => {
            if props.get("root").is_some_and(|value| !root.allows(value)) {
                props.remove("root");
            }
        }
        "code" | "image" | "video" => {
            if !props.get("path").is_some_and(|value| root.allows(value)) {
                return false;
            }
            for field in ["poster", "diffBase", "pinnedCommit"] {
                strip_unsafe(props, field);
            }
        }
        "changes" => {
            if props.get("root").is_some_and(|root| root.as_str() != Some("") && !path_value(root)) {
                return false;
            }
            if let Some(paths) = props.get_mut("paths") {
                let Some(paths) = paths.as_array_mut() else { return false };
                if !paths.is_empty() {
                    paths.retain(path_value);
                    if paths.is_empty() {
                        return false;
                    }
                }
            }
            for field in ["base", "head"] {
                strip_unsafe(props, field);
            }
            if let Some(viewed) = props.get_mut("viewed").and_then(Value::as_object_mut) {
                viewed.retain(|path, _| relative_path(path));
            }
            if let Some(reviewed) = props.get_mut("reviewed").and_then(Value::as_array_mut) {
                reviewed.retain(|entry| entry.get("path").is_none_or(path_value));
            }
        }
        "diagram" => {
            if props.get("path").is_some_and(|path| !root.allows(path)) {
                if props.get("kind").and_then(Value::as_str) != Some("graph")
                    && props.get("symbol").and_then(Value::as_str).is_none_or(str::is_empty)
                {
                    return false;
                }
                props.remove("path");
            }
        }
        "browser" if props.get("url").is_some_and(|url| !public_url(url)) => return false,
        _ => {}
    }
    true
}

struct PastePlan {
    objects: Vec<PasteObject>,
    skipped: Skipped,
    bounds: Option<Frame>,
}

impl PastePlan {
    fn from_clipboard(
        mut clipboard: CanvasClipboard, group: Option<&str>, root: &ClipboardRoot<'_>,
    ) -> Result<Self, &'static str> {
        clipboard.objects.retain_mut(|object| {
            if clipboard.skipped.tile(&object.kind) {
                return false;
            }
            let supported = sanitize(object, root);
            clipboard.skipped.unsupported += usize::from(!supported);
            supported
        });
        Self::prepare(clipboard.objects, clipboard.skipped, group, &HashMap::new())
    }

    fn duplicate(mut live: LiveObjects, skipped: Skipped, group: Option<&str>) -> Result<Self, &'static str> {
        for object in &mut live.objects {
            object.props.retain(|key, _| !matches!(key.as_str(),
                "key" | "followOf" | "lastAction" | "lastChanges" | "history" | "drawingMachine"));
        }
        Self::prepare(live.objects, skipped, group, &live.ends)
    }

    fn prepare(
        mut objects: Vec<ClipboardObject>, skipped: Skipped, group: Option<&str>,
        ends: &HashMap<String, [[f64; 2]; 2]>,
    ) -> Result<Self, &'static str> {
        let order = group_order(&objects)?;
        let remapped: HashMap<_, _> = order.iter().enumerate()
            .map(|(n, &i)| (objects[i].id.clone(), n)).collect();
        let reference = |id: &str| remapped.get(id).map(|n| format!("${n}"));
        let mut member = vec![false; order.len()];
        for &i in &order {
            for id in members(&objects[i]).filter_map(|id| remapped.get(id)) {
                member[*id] = true;
            }
        }
        let mut bounds = None;
        let mut ops = Vec::with_capacity(order.len());
        for (n, i) in order.into_iter().enumerate() {
            let object = &mut objects[i];
            let kind = std::mem::take(&mut object.kind);
            let frame = object.frame;
            if !valid_frame(frame) {
                return Err("The objects contain an invalid frame.");
            }
            let mut props = std::mem::take(&mut object.props);
            match kind.as_str() {
                "group" => {
                    let members = props.get("members").and_then(Value::as_array).into_iter().flatten()
                        .filter_map(|id| reference(id.as_str()?)).map(Value::String).collect();
                    props.insert("members".into(), Value::Array(members));
                }
                "arrow" => {
                    let points = ends.get(&object.id).copied().unwrap_or_else(|| frame_ends(frame));
                    for (key, fallback) in ["from", "to"].into_iter().zip(points) {
                        let binding = props.get_mut(key).ok_or(NOT_OBJECTS)?;
                        if let Some(id) = binding.get("object").and_then(Value::as_str) {
                            if let Some(id) = reference(id) {
                                binding["object"] = Value::String(id);
                            } else {
                                *binding = json!({"point": fallback});
                            }
                        } else {
                            *binding = json!({"point": point(binding).ok_or(NOT_OBJECTS)?});
                        }
                    }
                }
                _ => {}
            }
            if kind != "group" {
                bounds = Some(bounds.map_or(frame, |previous| union(previous, frame)));
            }
            let selected = !member[n];
            ops.push(PasteObject {
                source: std::mem::take(&mut object.id),
                kind, frame, props,
                parent: object.parent.as_deref().and_then(reference),
                group: group.filter(|_| selected).map(str::to_owned),
                selected,
            });
        }
        Ok(Self { objects: ops, skipped, bounds })
    }

    fn translate(&mut self, delta: [f64; 2]) -> Result<(), &'static str> {
        for object in &mut self.objects {
            object.frame = translated(object.frame, delta);
            if !valid_frame(object.frame) {
                return Err("There is no room to paste the objects here.");
            }
            if object.kind == "arrow" {
                for key in ["from", "to"] {
                    let binding = object.props.get_mut(key).unwrap();
                    if binding.get("object").is_none() {
                        let [x, y] = point(binding).ok_or(NOT_OBJECTS)?;
                        let moved = [x + delta[0], y + delta[1]];
                        if !moved.into_iter().all(|value| (value as f32).is_finite()) {
                            return Err("There is no room to paste the objects here.");
                        }
                        binding["point"] = json!(moved);
                    }
                }
            }
        }
        Ok(())
    }
}

fn point(binding: &Value) -> Option<[f64; 2]> {
    let [x, y] = binding.get("point")?.as_array()?.as_slice() else { return None };
    let [x, y] = [x.as_f64()?, y.as_f64()?];
    ((x as f32).is_finite() && (y as f32).is_finite()).then_some([x, y])
}

fn valid_frame(frame: Frame) -> bool {
    frame.w >= 0. && frame.h >= 0.
        && [frame.x, frame.y, frame.x + frame.w, frame.y + frame.h]
            .into_iter().all(|value| (value as f32).is_finite())
}

fn union(a: Frame, b: Frame) -> Frame {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Frame { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
}

fn translated(frame: Frame, [dx, dy]: [f64; 2]) -> Frame {
    Frame { x: frame.x + dx, y: frame.y + dy, ..frame }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fingerprint(u64, usize);

fn decode(text: &str) -> Result<(CanvasClipboard, Fingerprint), &'static str> {
    let text = text.strip_prefix(FORMAT).or_else(|| text.strip_prefix("easl-canvas:1\r\n")).ok_or(NOT_OBJECTS)?;
    let clipboard = serde_json::from_str(text).map_err(|_| NOT_OBJECTS)?;
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    Ok((clipboard, Fingerprint(hasher.finish(), text.len())))
}

#[derive(Clone, Copy)]
struct Cascade {
    scope: (u64, u64),
    fingerprint: Fingerprint,
    delta: [f64; 2],
}

#[derive(Default)]
pub(super) struct CanvasPaste {
    request: u64,
    last: Option<Cascade>,
}

struct PasteContext {
    request: u64,
    scope: (u64, u64),
    board: String,
    group: Option<String>,
    camera: Camera,
    viewport: Frame,
    last: Option<Cascade>,
}

impl PasteContext {
    fn placement(&self, plan: &PastePlan, external: Option<(Fingerprint, Option<&str>)>) -> ([f64; 2], Option<Cascade>) {
        let Some(bounds) = plan.bounds else { return ([0.; 2], None) };
        let same_board = external.is_none_or(|(_, board)| board.is_none_or(|board| board == self.board));
        let visible = |delta| plan.objects.iter().any(|object| {
            object.kind != "group"
                && self.camera.screen_frame(translated(object.frame, delta)).intersects(self.viewport)
        });
        let prior = external.and_then(|(fingerprint, _)| self.last.filter(|last| {
            last.scope == self.scope && last.fingerprint == fingerprint
        }));
        let delta = if let Some(prior) = prior.filter(|prior| visible(prior.delta)) {
            prior.delta.map(|d| d + OFFSET)
        } else if prior.is_none() && same_board && visible([0.; 2]) {
            [OFFSET; 2]
        } else {
            let center = self.camera.world([
                self.viewport.x + self.viewport.w / 2., self.viewport.y + self.viewport.h / 2.,
            ]);
            [center[0] - (bounds.x + bounds.w / 2.), center[1] - (bounds.y + bounds.h / 2.)]
        };
        (delta, external.map(|(fingerprint, _)| Cascade { scope: self.scope, fingerprint, delta }))
    }
}

impl Viewer {
    pub(super) fn copy_object_ids(&mut self, cx: &mut Context<Self>) {
        let mut ids: Vec<_> = self.selection.ids().collect();
        if ids.is_empty() {
            return;
        }
        ids.sort_unstable();
        let notice = if ids.len() == 1 { "Copied object ID.".into() } else {
            format!("Copied {} object IDs.", ids.len()).into()
        };
        let text = ids.join("\n");
        Self::publish_copy(CopyRequest::new(), text, notice, cx);
    }

    pub(super) fn copy_note_markdown(&mut self, cx: &mut Context<Self>) {
        let Some(scene) = self.scene.as_ref() else { return };
        let Some(note) = self.selection.single().and_then(|id| scene.object(id))
            .filter(|note| note.kind == Kind::Note) else { return };
        let Some(host) = self.host.as_ref() else {
            self.copy_host_unavailable(cx);
            return;
        };
        let (link, epoch) = (self.link, scene.epoch);
        let (host, id) = (host.clone(), note.id.clone());
        let request = CopyRequest::new();
        cx.spawn(async move |this, cx| {
            let read = host.note(epoch, id).await.map(|note| note.markdown).map_err(|err| err.to_string());
            let _ = this.update(cx, |viewer, cx| {
                viewer.copied_from_host(link, epoch, request, read, "Copied note as Markdown.".into(), cx);
            });
        }).detach();
    }

    pub(super) fn copy_canvas_objects(&mut self, cx: &mut Context<Self>) {
        let Some(scene) = self.scene.as_ref() else { return };
        if self.selection.len() == 0 {
            return;
        }
        let (sources, skipped) = sources(scene, &self.selection);
        if sources.is_empty() {
            self.edits.notice = Some(skipped.notice("No objects to copy.").into());
            cx.notify();
            return;
        }
        let Some(host) = self.host.as_ref() else {
            self.copy_host_unavailable(cx);
            return;
        };
        let (link, epoch) = (self.link, scene.epoch);
        let board = scene.board.clone();
        let host = host.clone();
        let request = CopyRequest::new();
        let sequence = request.sequence;
        let notice = skipped.notice("Copied objects.").into();
        let read = cx.background_executor().spawn(async move {
            read_sources(host, epoch, sources, false, || LATEST_COPY.load(Ordering::Relaxed) == sequence).await?
                .clipboard(&board, skipped)
        });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.copied_from_host(link, epoch, request, read, notice, cx);
            });
        }).detach();
    }

    fn copy_host_unavailable(&mut self, cx: &mut Context<Self>) {
        self.edits.notice = Some("Copy needs the board's host.".into());
        cx.notify();
    }

    fn copied_from_host(
        &mut self, link: u64, epoch: u64, request: CopyRequest, read: Result<String, String>,
        notice: SharedString, cx: &mut Context<Self>,
    ) {
        if self.link != link || self.scene.as_ref().is_none_or(|scene| scene.epoch != epoch)
            || !request.current()
        {
            return;
        }
        match read {
            Ok(text) => Self::publish_copy(request, text, notice, cx),
            Err(problem) => {
                self.edits.notice = Some(format!("Copy failed: {problem}").into());
                cx.notify();
            }
        }
    }

    fn publish_copy(request: CopyRequest, text: String, notice: SharedString, cx: &mut Context<Self>) {
        let written = clipboard::write(cx, text);
        cx.spawn(async move |this, cx| {
            let written = written.await;
            request.written.store(written, Ordering::Release);
            let _ = this.update(cx, |viewer, cx| {
                if request.current() {
                    viewer.edits.notice = Some(if written { notice } else { "Could not write to the clipboard.".into() });
                    cx.notify();
                }
            });
        }).detach();
    }

    fn canvas_paste_context(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<PasteContext> {
        if self.edits.busy() {
            return None;
        }
        let Some(scene) = self.edit_scene() else {
            self.edits.notice = Some(UNAVAILABLE.into());
            cx.notify();
            return None;
        };
        let (epoch, board) = (scene.epoch, scene.board.clone());
        self.canvas_paste.request += 1;
        Some(PasteContext {
            request: self.canvas_paste.request,
            scope: (self.link, epoch),
            board,
            group: self.entered_group.clone(),
            camera: self.camera,
            viewport: self.navigation_viewport(window),
            last: self.canvas_paste.last,
        })
    }

    fn canvas_paste_current(&self, context: &PasteContext) -> bool {
        self.canvas_paste.request == context.request && self.link == context.scope.0
            && self.entered_group == context.group && !self.edits.busy()
            && self.edit_scene().is_some_and(|scene| scene.epoch == context.scope.1 && scene.board == context.board)
    }

    pub(super) fn paste_canvas_objects(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(context) = self.canvas_paste_context(window, cx) else { return };
        let root = self.scene.as_ref().unwrap().root.clone();
        let local = self.connection.local();
        // A canvas copy reads from the host first. Don't paste the old clipboard while it waits.
        let copy = COPY_RECEIPT.lock().unwrap().as_ref().filter(|receipt| !receipt.opens.is_closed()).cloned();
        let request = clipboard_request_id();
        let initial = copy.is_none().then(|| clipboard::canvas_text(cx, request));
        let background = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let clipboard = if let Some(copy) = copy {
                let _ = copy.opens.recv().await;
                if !copy.written.load(Ordering::Acquire) || LATEST_COPY.load(Ordering::Relaxed) != copy.sequence {
                    return;
                }
                this.update(cx, |viewer, cx| {
                    viewer.canvas_paste_current(&context).then(|| clipboard::canvas_text(cx, request))
                }).ok().flatten()
            } else {
                initial
            };
            let Some(clipboard) = clipboard else { return };
            let (context, prepared, root) = background.spawn(async move {
                let prepared = async {
                    let text = clipboard.await.ok_or("Could not read the clipboard.")?.into_text();
                    let (mut clipboard, fingerprint) = decode(&text)?;
                    let source_board = clipboard.source_board.take();
                    drop(text);
                    let mut plan = PastePlan::from_clipboard(clipboard, context.group.as_deref(), &ClipboardRoot::new(&root, local))?;
                    let (delta, cascade) = context.placement(&plan, Some((fingerprint, source_board.as_deref())));
                    plan.translate(delta)?;
                    Ok((plan, cascade))
                }.await.map_err(str::to_owned);
                (context, prepared, root)
            }).await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.scene.as_ref().is_none_or(|scene| scene.root != root) {
                    return;
                }
                viewer.submit_canvas_paste(context, prepared, false, cx);
            });
        }).detach();
    }

    pub(super) fn duplicate_canvas_objects(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.selection.len() == 0 {
            return;
        }
        let Some(context) = self.canvas_paste_context(window, cx) else { return };
        let (sources, skipped) = sources(self.scene.as_ref().unwrap(), &self.selection);
        if sources.is_empty() {
            self.edits.notice = Some(skipped.notice("No objects to duplicate.").into());
            cx.notify();
            return;
        }
        let Some(host) = self.host.clone() else {
            self.edits.notice = Some(UNAVAILABLE.into());
            cx.notify();
            return;
        };
        let work = cx.background_executor().spawn(async move {
            let prepared = async {
                let live = read_sources(host, context.scope.1, sources, true, || true).await?;
                let mut plan = PastePlan::duplicate(live, skipped, context.group.as_deref())
                    .map_err(str::to_owned)?;
                let (delta, _) = context.placement(&plan, None);
                plan.translate(delta).map_err(str::to_owned)?;
                Ok((plan, None))
            }.await;
            (context, prepared)
        });
        cx.spawn(async move |this, cx| {
            let (context, prepared) = work.await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.submit_canvas_paste(context, prepared, true, cx);
            });
        }).detach();
    }

    fn submit_canvas_paste(
        &mut self, context: PasteContext, prepared: Result<(PastePlan, Option<Cascade>), String>,
        duplicate: bool, cx: &mut Context<Self>,
    ) {
        if !self.canvas_paste_current(&context) {
            return;
        }
        match prepared {
            Ok((plan, cascade)) if !plan.objects.is_empty() => {
                if !duplicate {
                    self.canvas_paste.last = cascade;
                }
                let action = EditAction::Batch {
                    rev: self.scene.as_ref().unwrap().revision,
                    edit: BatchEdit::Paste {
                        objects: plan.objects,
                        notice: plan.skipped.notice(if duplicate { "Duplicated objects." } else { "Pasted objects." }),
                        group: context.group,
                    },
                };
                let edit = self.edits.author(context.scope.1, action);
                self.send_edit(edit);
            }
            Ok((plan, _)) => {
                if !duplicate {
                    self.canvas_paste.last = None;
                }
                let message = if duplicate { "No objects to duplicate." } else { "No objects to paste." };
                self.edits.notice = Some(plan.skipped.notice(message).into());
            }
            Err(problem) => {
                if duplicate {
                    self.edits.notice = Some(format!("Duplicate failed: {problem}").into());
                } else {
                    self.canvas_paste.last = None;
                    self.edits.notice = Some(problem.into());
                }
            }
        }
        cx.notify();
    }

    pub(super) fn reveal_canvas_paste(&mut self, finished: &super::canvas_edit::Finished, window: &Window) {
        if let super::canvas_edit::Finished::Pasted { group, bounds, .. } = finished
            && self.entered_group == *group
        {
            self.camera = super::nav_history::reveal(self.camera, *bounds, self.navigation_viewport(window));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(id: &str, kind: &str, props: Value) -> Value {
        json!({"id": id, "type": kind, "rev": 1, "z": 0, "frame": {"x": 12, "y": 14, "w": 80, "h": 50}, "props": props})
    }

    fn external(raw: &str, group: Option<&str>) -> PastePlan {
        let (clipboard, _) = decode(raw).unwrap();
        PastePlan::from_clipboard(clipboard, group, &ClipboardRoot::new("", false)).unwrap()
    }

    #[test]
    fn paste_preserves_drawable_props_and_remaps_group_and_arrow_references() {
        let raw = format!("{FORMAT}{}", json!({
            "terminals": 1,
            "objects": [
                {"id": "obj_outer", "type": "group", "rev": 1, "frame": {"x": 0, "y": 0, "w": 100, "h": 100}, "props": {"title": "Outer", "members": ["obj_inner", "obj_arrow", "obj_term"]}},
                {"id": "obj_inner", "type": "group", "rev": 1, "frame": {"x": 0, "y": 0, "w": 100, "h": 100}, "props": {"members": ["obj_note"]}},
                {"id": "obj_note", "type": "note", "rev": 2, "frame": {"x": 12, "y": 14, "w": 80, "h": 50}, "parent": "obj_outer", "props": {"markdown": "$0", "key": "original-key"}},
                {"id": "obj_arrow", "type": "arrow", "rev": 3, "frame": {"x": 12, "y": 14, "w": 80, "h": 50}, "props": {"from": {"object": "obj_outer"}, "to": {"point": [40, 20]}, "label": "points back"}},
                {"id": "obj_term", "type": "terminal", "rev": 1, "frame": {"x": 1, "y": 2, "w": 12, "h": 20}, "props": {"cwd": "/tmp"}}
            ]
        }));
        let mut plan = external(&raw, Some("obj_destination"));
        plan.translate([28., 28.]).unwrap();
        assert_eq!(plan.skipped.terminals, 2);
        let [note, inner, arrow, outer] = plan.objects.as_slice() else { panic!("unexpected objects: {:?}", plan.objects) };
        assert_eq!((note.frame.x, note.frame.y, note.frame.w, note.frame.h), (40., 42., 80., 50.));
        assert_eq!(note.props, json!({"markdown": "$0"}).as_object().unwrap().clone());
        assert_eq!(note.parent.as_deref(), Some("$3"));
        assert_eq!(inner.props["members"], json!(["$0"]));
        assert_eq!(arrow.props["from"], json!({"object": "$3"}));
        assert_eq!(arrow.props["to"], json!({"point": [68.0, 48.0]}));
        assert_eq!(outer.props["members"], json!(["$1", "$2"]));
        assert_eq!(outer.group.as_deref(), Some("obj_destination"));
        assert!(outer.selected);
        for child in [note, inner, arrow] {
            assert!(!child.selected);
            assert!(child.group.is_none());
        }
    }

    #[test]
    fn both_questions_and_terminals_are_skipped_and_empty_group_chains_disappear() {
        let raw = format!("easl-canvas:1\r\n{}", json!({"objects": [
            object("obj_outer", "group", json!({"members": ["obj_inner"]})),
            object("obj_inner", "group", json!({"members": ["obj_closed", "obj_open", "obj_term"]})),
            object("obj_closed", "question", json!({"status": "answered"})),
            object("obj_open", "question", json!({"status": "open"})),
            object("obj_term", "terminal", json!({})),
            object("obj_note", "note", json!({"markdown": "Keep this"})),
        ]}));
        let plan = external(&raw, None);
        let [note] = plan.objects.as_slice() else { panic!("unexpected objects: {:?}", plan.objects) };
        assert_eq!(note.props["markdown"], "Keep this");
        let notice = plan.skipped.notice("Pasted objects.");
        assert!(notice.contains("1 terminal") && notice.contains("2 questions"));
    }

    #[test]
    fn live_sources_expand_groups_once_and_leave_transient_tiles_out() {
        let snapshot = json!({
            "board": "brd_source", "root": "/r", "revision": 1,
            "objects": [
                object("obj_group", "group", json!({"members": ["obj_nested", "obj_question"]})),
                object("obj_nested", "group", json!({"members": ["obj_term", "obj_note", "obj_question"]})),
                object("obj_question", "question", json!({"status": "answered"})),
                object("obj_term", "terminal", json!({})),
                object("obj_note", "note", json!({"markdown": "full note"})),
            ],
        });
        let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let mut selection = Selection::default();
        selection.replace(["obj_group", "obj_note"].into_iter());
        let (objects, skipped) = sources(&scene, &selection);
        let ids: HashSet<_> = objects.iter().map(|source| source.id.as_str()).collect();
        assert_eq!(ids, HashSet::from(["obj_group", "obj_nested", "obj_note"]));
        assert_eq!(objects.iter().filter(|source| source.id == "obj_note").count(), 1);
        assert_eq!((skipped.terminals, skipped.questions), (1, 1));

        selection.replace(["obj_term", "obj_question"].into_iter());
        let (objects, skipped) = sources(&scene, &selection);
        assert!(objects.is_empty());
        assert_eq!((skipped.terminals, skipped.questions), (1, 1));
    }

    #[test]
    fn duplicate_keeps_host_props_except_identity_and_detaches_external_arrow_at_drawn_end() {
        let html = json!({"allowNetwork": true, "html": "<p>Test</p>", "root": "/fixtures/html"});
        let code = json!({"path": "/fixtures/test.rs", "ref": "feature", "refSha": "abc"});
        let browser = json!({"url": "about:blank", "profile": "work"});
        let objects = serde_json::from_value(json!([
            object("obj_arrow", "arrow", json!({"from": {"object": "obj_not_selected"}, "to": {"point": [80, 40]}})),
            object("obj_html", "html", json!({"allowNetwork": true, "html": "<p>Test</p>", "root": "/fixtures/html",
                "key": "host", "followOf": "obj_old", "lastAction": {}, "lastChanges": [], "history": [], "drawingMachine": "old"})),
            object("obj_code", "code", code.clone()),
            object("obj_browser", "browser", browser.clone()),
        ])).unwrap();
        let ends = HashMap::from([("obj_arrow".into(), [[55., 30.], [80., 40.]])]);
        let mut plan = PastePlan::duplicate(LiveObjects { objects, ends }, Skipped::default(), None).unwrap();
        plan.translate([28., 28.]).unwrap();
        let [arrow, html_copy, code_copy, browser_copy] = plan.objects.as_slice() else { panic!("expected four duplicates") };
        assert_eq!(arrow.props["from"], json!({"point": [83.0, 58.0]}));
        assert_eq!(arrow.props["to"], json!({"point": [108.0, 68.0]}));
        for (copy, props) in [(html_copy, html), (code_copy, code), (browser_copy, browser)] {
            assert_eq!(&copy.props, props.as_object().unwrap());
        }
    }

    #[test]
    fn duplicate_read_conflict_uses_duplicate_wording() {
        let conflict = TransportError::Server {
            code: "conflict".into(), message: "An object changed while it was being copied. Copy again.".into(),
        };
        let problem = source_error("obj_note", conflict, true);
        assert_eq!(format!("Duplicate failed: {problem}"), "Duplicate failed: An object changed. Duplicate again.");
    }

    #[test]
    fn clipboard_keeps_absolute_paths_strictly_below_destination_root() {
        let raw = format!("{FORMAT}{}", json!({"sourceBoard": "untrusted", "objects": [
            object("obj_inside", "code", json!({"path": "/root/src/./main.rs"})),
            object("obj_outside", "code", json!({"path": "/etc/passwd"})),
            object("obj_sibling", "image", json!({"path": "/root-evil/image.png"})),
            object("obj_escape", "video", json!({"path": "/root/src/../../etc/clip.mp4"})),
            object("obj_return", "video", json!({"path": "/root/../root/clip.mp4"})),
            object("obj_note", "note", json!({"root": "/root/sub"})),
            object("obj_html", "html", json!({"root": "/root", "allowNetwork": true})),
        ]}));
        let (clipboard, _) = decode(&raw).unwrap();
        let plan = PastePlan::from_clipboard(clipboard, None, &ClipboardRoot::new("/root", false)).unwrap();
        let [code, note, html] = plan.objects.as_slice() else { panic!("expected code, note, and HTML") };
        assert_eq!(code.props["path"], "/root/src/./main.rs");
        assert_eq!(note.props["root"], "/root/sub");
        assert!(html.props.is_empty());
        assert_eq!(plan.skipped.notice("Pasted objects."), "Pasted objects. Skipped 4 unsupported objects.");
    }

    #[cfg(unix)]
    #[test]
    fn local_clipboard_checks_existing_ancestors_of_missing_paths_and_refuses_symlink_escapes() {
        use std::{fs, os::unix::fs::symlink};
        let dir = std::env::temp_dir().join(format!("easl-clipboard-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let root = dir.join("root");
        fs::create_dir(&root).unwrap();
        symlink(&dir, root.join("outside")).unwrap();
        symlink(dir.join("missing"), root.join("dangling")).unwrap();
        symlink(&root, root.join("same")).unwrap();
        let policy = ClipboardRoot::new(root.to_str().unwrap(), true);
        let allowed = |leaf| policy.allows(&json!(root.join(leaf)));
        let result = [allowed("missing/deeper/file"), allowed("outside/file"), allowed("dangling/file"), allowed("same")];
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(result, [true, false, false, false]);
    }

    #[test]
    fn placement_cascades_and_resets_for_fresh_clipboard_text_and_board_openings() {
        let raw = format!("{FORMAT}{}", json!({"objects": [object("obj_note", "note", json!({"markdown": "Example"}))]}));
        let (_, fingerprint) = decode(&raw).unwrap();
        let payload = Some((fingerprint, Some("brd_same")));
        let plan = external(&raw, None);
        let viewport = Frame { x: 4., y: 18., w: 500., h: 250. };
        let mut context = PasteContext {
            request: 1, scope: (1, 1), board: "brd_same".into(), group: None,
            camera: Camera::default(), viewport, last: None,
        };
        let (first, last) = context.placement(&plan, payload);
        assert_eq!(first, [28., 28.]);
        context.last = last;
        assert_eq!(context.placement(&plan, payload).0, [56., 56.]);
        assert_eq!(context.placement(&plan, None).0, [28., 28.]);

        let changed = raw.replace("Example", "Another");
        let (_, fresh) = decode(&changed).unwrap();
        assert_eq!(context.placement(&external(&changed, None), Some((fresh, Some("brd_same")))).0, first);
        context.scope = (1, 2);
        assert_eq!(context.placement(&plan, payload).0, first);

        context.board = "brd_other".into();
        let (cross_board, last) = context.placement(&plan, payload);
        assert_eq!(cross_board, [202., 104.]);
        context.last = last;
        assert_eq!(context.placement(&plan, payload).0, [230., 132.]);

        context.board = "brd_same".into();
        context.last = None;
        context.camera.pan([-850., -400.]);
        let (offscreen, _) = context.placement(&plan, payload);
        assert_eq!(offscreen, [1052., 504.]);
    }

    #[test]
    fn clipboard_drops_unsafe_paths_and_capabilities_without_discarding_safe_props() {
        let raw = format!("{FORMAT}{}", json!({"objects": [
            object("obj_path", "code", json!({"path": "/r/main.rs"})),
            object("obj_image", "image", json!({"path": "../test.png"})),
            object("obj_windows", "video", json!({"path": "C:\\Test\\clip.mp4"})),
            object("obj_file_url", "browser", json!({"url": "file:///r/page.html"})),
            object("obj_html", "html", json!({"html": "<p>Test</p>", "state": {"draft": "$0"}, "root": "/r", "allowNetwork": ["example.test"]})),
            object("obj_browser", "browser", json!({"url": "about:blank", "title": "Tab", "profile": "work", "drawingMachine": {"id": "mch_old"}})),
            object("obj_code", "code", json!({"path": "src/main.rs", "range": {"start": 2, "end": 3}, "ref": "other-checkout"})),
            object("obj_video", "video", json!({"path": "assets/clip.mp4", "poster": "assets/../../test.png", "muted": true})),
            object("obj_changes", "changes", json!({"root": "src", "paths": ["/r/main.rs", "lib.rs"], "viewed": {"../test.rs": true, "lib.rs": true}})),
            object("obj_diagram", "diagram", json!({"path": "../../side.rs", "line": 3})),
        ]}));
        let plan = external(&raw, None);
        assert_eq!(plan.skipped.unsupported, 5);
        let [html, browser, code, video, changes] = plan.objects.as_slice() else { panic!("unexpected objects: {:?}", plan.objects) };
        assert_eq!(Value::Object(html.props.clone()), json!({"html": "<p>Test</p>", "state": {"draft": "$0"}}));
        assert_eq!(Value::Object(browser.props.clone()), json!({"url": "about:blank", "title": "Tab"}));
        assert_eq!(Value::Object(code.props.clone()), json!({"path": "src/main.rs", "range": {"start": 2, "end": 3}}));
        assert_eq!(Value::Object(video.props.clone()), json!({"path": "assets/clip.mp4", "muted": true}));
        assert_eq!(Value::Object(changes.props.clone()), json!({"root": "src", "paths": ["lib.rs"], "viewed": {"lib.rs": true}}));
    }

    #[test]
    fn large_html_and_state_survive_canvas_clipboard_round_trip() {
        let html = "a".repeat(crate::answering::NOTE_BYTES + 1);
        let object = serde_json::from_value(json!({
            "id": "obj_html", "type": "html", "rev": 1,
            "frame": {"x": 0, "y": 0, "w": 200, "h": 200},
            "props": {"html": html, "state": {"draft": "$0"}}
        })).unwrap();
        let mut line = ClipboardLine::new();
        line.push(&object).unwrap();
        let text = crate::answering::Pasted::for_canvas(line.finish("brd_source", Skipped::default()).unwrap()).into_text();
        let plan = external(&text, None);
        assert_eq!(plan.objects[0].props["html"], html);
        assert_eq!(plan.objects[0].props["state"], json!({"draft": "$0"}));
        assert_eq!(decode(&text).unwrap().0.source_board.as_deref(), Some("brd_source"));
    }
}
