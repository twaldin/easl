use super::{Viewer, board_tabs::BoardKey, canvas_edit::Selection};
use crate::{clipboard, text_input::clipboard_request_id};
use easl_desktop::{BatchEdit, Camera, ClipboardObject, EditAction, Frame, Host, Kind, PasteObject, Scene, TransportError};
use gpui::{Context, SharedString, Window};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use smol::channel::{self, Receiver, Sender};
use std::{
    cell::OnceCell,
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}},
    time::Duration,
};

const FORMAT: &str = "easl-canvas:1\n";
const NATIVE_FORMAT: &str = if cfg!(windows) { "easl-canvas:1\r\n" } else { FORMAT };
const OFFSET: f64 = 28.;
const UNAVAILABLE: &str = "Board editing is unavailable.";
const NOT_OBJECTS: &str = "The clipboard does not contain easl objects.";
const PASTE_SUPERSEDED: &str = "Paste cancelled by a newer copy. Paste again.";
const PASTE_NOTICE_TIME: Duration = Duration::from_secs(3);
const TOO_LARGE: &str = "These objects are too large to copy together.";
static LATEST_COPY: AtomicU64 = AtomicU64::new(0);
static COPY_RECEIPT: Mutex<Option<CopyReceipt>> = Mutex::new(None);

#[derive(Clone)]
struct CopyReceipt {
    sequence: u64,
    opens: Receiver<()>,
    written: Arc<AtomicBool>,
}

impl CopyReceipt {
    fn paste_status(&self, latest: &AtomicU64) -> Result<bool, u64> {
        if let Some(current) = superseding_copy(self.sequence, latest) {
            return Err(current);
        }
        Ok(self.written.load(Ordering::Acquire))
    }
}

fn superseding_copy(sequence: u64, latest: &AtomicU64) -> Option<u64> {
    let current = latest.load(Ordering::Relaxed);
    (current != sequence).then_some(current)
}

struct CopyRequest {
    sequence: u64,
    paste_request: u64,
    _open: Sender<()>,
    written: Arc<AtomicBool>,
}

impl CopyRequest {
    fn new(paste_request: u64) -> Self {
        let sequence = LATEST_COPY.fetch_add(1, Ordering::Relaxed) + 1;
        let (open, opens) = channel::bounded(1);
        let written = Arc::new(AtomicBool::new(false));
        *COPY_RECEIPT.lock().unwrap() = Some(CopyReceipt { sequence, opens, written: written.clone() });
        Self { sequence, paste_request, _open: open, written }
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
    #[serde(skip)]
    unsafe_paths: usize,
    #[serde(skip)]
    unsupported_urls: usize,
    #[serde(skip)]
    omitted: Losses,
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
        use std::fmt::Write as _;

        let counts = [
            (self.terminals, "terminal", "terminals"),
            (self.questions, "question", "questions"),
            (self.unsupported, "unsupported object", "unsupported objects"),
            (self.unsafe_paths, "object with an unsafe path", "objects with unsafe paths"),
            (self.unsupported_urls, "browser with an unsupported URL", "browsers with unsupported URLs"),
        ];
        let mut parts = counts.into_iter().filter(|(n, _, _)| *n != 0).peekable();
        let mut text = message.to_owned();
        let mut omitted = self.omitted.labels().peekable();
        if omitted.peek().is_some() {
            text.push_str(" Omitted ");
            while let Some(label) = omitted.next() {
                text.push_str(label);
                if omitted.peek().is_some() {
                    text.push_str(if omitted.clone().count() == 1 { " and " } else { ", " });
                }
            }
            text.push('.');
        }
        if parts.peek().is_some() {
            text.push_str(" Skipped ");
            while let Some((n, singular, plural)) = parts.next() {
                let _ = write!(text, "{n} {}", if n == 1 { singular } else { plural });
                if parts.peek().is_some() {
                    text.push_str(if parts.clone().count() == 1 { " and " } else { ", " });
                }
            }
            text.push('.');
        }
        // Leave room for the menu strip and tool hint at the default 960 px width.
        if text.len() > 96 {
            text.truncate(message.len());
            match self.omitted.labels().count() {
                0 => {}
                1 => text.push_str(" Omitted 1 kind of setting."),
                n => { let _ = write!(text, " Omitted {n} kinds of settings."); }
            }
            let total = counts.into_iter().fold(0usize, |sum, (n, _, _)| sum.saturating_add(n));
            match total {
                0 => {}
                1 => text.push_str(" Skipped 1 object."),
                2..=9999 => { let _ = write!(text, " Skipped {total} objects."); }
                _ => text.push_str(" Skipped over 9999 objects."),
            }
        }
        text
    }
}

#[derive(Default)]
struct Losses(u8);

impl Losses {
    const PATHS: u8 = 1 << 0;
    const NETWORK: u8 = 1 << 1;
    const PROFILES: u8 = 1 << 2;
    const REFS: u8 = 1 << 3;
    const OTHER: u8 = 1 << 4;

    fn labels(&self) -> impl Iterator<Item = &'static str> + Clone {
        [
            (Self::PATHS, "paths"), (Self::NETWORK, "network access"),
            (Self::PROFILES, "profiles"), (Self::REFS, "Git refs"),
            (Self::OTHER, "other settings"),
        ].into_iter().filter_map(|(flag, label)| (self.0 & flag != 0).then_some(label))
    }
}

enum ForeignSkip {
    Unsupported,
    Path,
    Url,
}

#[derive(Deserialize)]
struct CanvasClipboard {
    objects: Vec<ClipboardObject>,
    #[serde(flatten)]
    skipped: Skipped,
}

struct ClipboardLine(Vec<u8>);

impl ClipboardLine {
    fn new() -> Self {
        Self([NATIVE_FORMAT.as_bytes(), b"{\"objects\":["].concat())
    }

    fn push(&mut self, object: &ClipboardObject) -> Result<(), String> {
        if self.0.last() == Some(&b'}') {
            self.write_all(b",").map_err(|_| TOO_LARGE.to_owned())?;
        }
        serde_json::to_writer(self, object).map_err(|_| TOO_LARGE.to_owned())
    }

    fn finish(mut self, skipped: Skipped) -> Result<String, String> {
        write!(self, "],\"terminals\":{},\"questions\":{}}}", skipped.terminals, skipped.questions)
            .map_err(|_| TOO_LARGE.to_owned())?;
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

/// Whether Copy would take anything of `selection`.
pub(super) fn copies(scene: &Scene, selection: &Selection) -> bool {
    !sources(scene, selection).0.is_empty()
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
    fn clipboard(mut self, skipped: Skipped) -> Result<String, String> {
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
        line.finish(skipped)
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

fn path_parts(path: &str) -> bool {
    !path.contains(['\\', ':']) && !path.contains(char::is_control)
        && path.split('/').all(|part| part == "." || !part.ends_with(['.', ' ']))
}

fn relative_path(path: &str) -> bool {
    !path.is_empty() && path.trim() == path && !path.starts_with(['/', '~']) && path_parts(path)
}

fn relative_value(value: &Value) -> bool {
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
        if !raw.starts_with('/') {
            return self.allows_relative(self.path, raw);
        }
        let path = Path::new(raw);
        if !self.path.has_root() || raw.trim() != raw || raw.contains('\\')
            || path.components().any(|part| part == Component::ParentDir)
        {
            return false;
        }
        let Ok(suffix) = path.strip_prefix(self.path) else { return false };
        if !suffix.to_str().is_some_and(|suffix| !suffix.is_empty() && path_parts(suffix)) {
            return false;
        }
        !self.local || self.resolves_within(path)
    }

    fn allows_relative(&self, base: &Path, raw: &str) -> bool {
        relative_path(raw) && (!self.local || self.resolves_within(&base.join(raw)))
    }

    fn resolves_within(&self, path: &Path) -> bool {
        let Some(root) = self.canonical.get_or_init(|| self.path.canonicalize().ok()) else { return false };
        let mut existing = path;
        loop {
            match existing.canonicalize() {
                Ok(resolved) => {
                    // Relative "." can name the root directly; a symlink to it cannot.
                    return resolved.starts_with(root) && (existing != path || resolved != *root || path == self.path);
                }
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

fn sanitize(object: &mut ClipboardObject, root: &ClipboardRoot<'_>) -> Result<Losses, ForeignSkip> {
    let mut omitted = Losses::default();
    let props = &mut object.props;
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
        _ => return Err(ForeignSkip::Unsupported),
    };
    props.retain(|field, _| {
        let field = field.as_str();
        if identity_field(field) {
            return false;
        }
        if allowed.contains(&field) {
            return true;
        }
        omitted.0 |= match field {
            "root" => Losses::PATHS,
            "allowNetwork" => Losses::NETWORK,
            "profile" => Losses::PROFILES,
            "ref" | "refSha" => Losses::REFS,
            _ => Losses::OTHER,
        };
        false
    });
    let mut drop_invalid = |props: &mut serde_json::Map<String, Value>, field, allowed: &dyn Fn(&Value) -> bool, loss| {
        if props.get(field).is_some_and(|value| !allowed(value)) {
            props.remove(field);
            omitted.0 |= loss;
        }
    };
    match object.kind.as_str() {
        "note" | "html" => {
            drop_invalid(props, "root", &|value| root.allows(value), Losses::PATHS);
        }
        "code" | "image" | "video" => {
            if !props.get("path").is_some_and(|value| root.allows(value)) {
                return Err(ForeignSkip::Path);
            }
            drop_invalid(props, "poster", &|value| {
                value.as_str().is_some_and(|raw| root.allows_relative(root.path, raw))
            }, Losses::PATHS);
            for field in ["diffBase", "pinnedCommit"] {
                drop_invalid(props, field, &relative_value, Losses::REFS);
            }
        }
        "changes" => {
            let base = match props.get("root") {
                None => "",
                Some(value) => value.as_str().ok_or(ForeignSkip::Path)?,
            };
            if !base.is_empty() && !root.allows_relative(root.path, base) {
                return Err(ForeignSkip::Path);
            }
            let base = (root.local && !base.is_empty()).then(|| root.path.join(base));
            let base = base.as_deref().unwrap_or(root.path);
            for field in ["base", "head"] {
                drop_invalid(props, field, &relative_value, Losses::REFS);
            }
            if let Some(paths) = props.get_mut("paths") {
                let Some(paths) = paths.as_array_mut() else { return Err(ForeignSkip::Path) };
                let count = paths.len();
                paths.retain(|path| path.as_str().is_some_and(|raw| root.allows_relative(base, raw)));
                if paths.len() != count {
                    if paths.is_empty() {
                        return Err(ForeignSkip::Path);
                    }
                    omitted.0 |= Losses::PATHS;
                }
            }
            if let Some(viewed) = props.get_mut("viewed").and_then(Value::as_object_mut) {
                let count = viewed.len();
                viewed.retain(|path, _| relative_path(path));
                if viewed.len() != count {
                    omitted.0 |= Losses::PATHS;
                }
            }
            if let Some(reviewed) = props.get_mut("reviewed").and_then(Value::as_array_mut) {
                let count = reviewed.len();
                reviewed.retain(|entry| entry.get("path").is_none_or(relative_value));
                if reviewed.len() != count {
                    omitted.0 |= Losses::PATHS;
                }
            }
        }
        "diagram" => {
            if props.get("path").is_some_and(|path| !root.allows(path)) {
                if props.get("kind").and_then(Value::as_str) != Some("graph")
                    && props.get("symbol").and_then(Value::as_str).is_none_or(str::is_empty)
                {
                    return Err(ForeignSkip::Path);
                }
                props.remove("path");
                omitted.0 |= Losses::PATHS;
            }
        }
        "browser" if props.get("url").is_some_and(|url| !public_url(url)) => return Err(ForeignSkip::Url),
        _ => {}
    }
    Ok(omitted)
}

struct PastePlan {
    objects: Vec<PasteObject>,
    skipped: Skipped,
    bounds: Option<Frame>,
}

impl PastePlan {
    fn from_clipboard(
        mut clipboard: CanvasClipboard, group: Option<&str>, root: &ClipboardRoot<'_>, trusted: bool,
    ) -> Result<Self, &'static str> {
        clipboard.objects.retain_mut(|object| {
            if clipboard.skipped.tile(&object.kind) {
                return false;
            }
            if trusted {
                drop_identity(object);
                return true;
            }
            match sanitize(object, root) {
                Ok(omitted) => {
                    clipboard.skipped.omitted.0 |= omitted.0;
                    true
                }
                Err(reason) => {
                    match reason {
                        ForeignSkip::Unsupported => clipboard.skipped.unsupported += 1,
                        ForeignSkip::Path => clipboard.skipped.unsafe_paths += 1,
                        ForeignSkip::Url => clipboard.skipped.unsupported_urls += 1,
                    }
                    false
                }
            }
        });
        Self::prepare(clipboard.objects, clipboard.skipped, group, &HashMap::new())
    }

    fn duplicate(mut live: LiveObjects, skipped: Skipped, group: Option<&str>) -> Result<Self, &'static str> {
        for object in &mut live.objects {
            drop_identity(object);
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

fn identity_field(field: &str) -> bool {
    matches!(field, "key" | "followOf" | "lastAction" | "lastChanges" | "history" | "drawingMachine")
}

fn drop_identity(object: &mut ClipboardObject) {
    object.props.retain(|field, _| !identity_field(field));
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

fn decode(text: &str) -> Result<CanvasClipboard, &'static str> {
    let text = text.strip_prefix(FORMAT).or_else(|| text.strip_prefix("easl-canvas:1\r\n")).ok_or(NOT_OBJECTS)?;
    serde_json::from_str(text).map_err(|_| NOT_OBJECTS)
}

type ClipboardDigest = [u8; 32];

fn clipboard_digest(text: &str) -> ClipboardDigest {
    Sha256::digest(text.as_bytes()).into()
}

#[derive(Clone)]
struct CanvasCopy {
    sequence: u64,
    board: BoardKey,
    digest: ClipboardDigest,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PastePayload {
    digest: ClipboardDigest,
    source: Option<u64>,
}

#[derive(Clone, Copy)]
struct Cascade {
    scope: (u64, u64),
    payload: PastePayload,
    delta: [f64; 2],
}

#[derive(Default)]
pub(super) struct CanvasPaste {
    request: u64,
    last: Option<Cascade>,
    copy: Option<CanvasCopy>,
    copy_notice: Option<(u64, SharedString)>,
    cancelled: Option<PasteCancellation>,
}

#[derive(Clone, PartialEq)]
struct PasteCancellation {
    request: u64,
    shown: SharedString,
    copy_notice: Option<(u64, SharedString)>,
}

#[derive(Debug)]
enum PasteProblem {
    Failed(String),
    Superseded(u64),
}

type PreparedPaste = Result<(PastePlan, Option<Cascade>), PasteProblem>;

enum PasteCompletion {
    Edit(EditAction),
    Notice(SharedString),
    Superseded(u64),
}

impl CanvasPaste {
    fn complete(
        &mut self, context: PasteContext, prepared: PreparedPaste, revision: u64, latest: &AtomicU64,
    ) -> Option<PasteCompletion> {
        if self.request != context.request {
            return None;
        }
        let duplicate = context.copy_sequence.is_none();
        Some(match context.check_copy(latest).and(prepared) {
            Ok((plan, cascade)) if !plan.objects.is_empty() => {
                if !duplicate {
                    self.last = cascade;
                }
                PasteCompletion::Edit(EditAction::Batch {
                    rev: revision,
                    edit: BatchEdit::Paste {
                        objects: plan.objects,
                        notice: plan.skipped.notice(if duplicate { "Duplicated objects." } else { "Pasted objects." }),
                        group: context.group,
                    },
                })
            }
            Ok((plan, _)) => {
                if !duplicate {
                    self.last = None;
                }
                let message = if duplicate { "No objects to duplicate." } else { "No objects to paste." };
                PasteCompletion::Notice(plan.skipped.notice(message).into())
            }
            Err(PasteProblem::Failed(problem)) if duplicate => {
                PasteCompletion::Notice(format!("Duplicate failed: {problem}").into())
            }
            Err(PasteProblem::Failed(problem)) => {
                self.last = None;
                PasteCompletion::Notice(problem.into())
            }
            Err(PasteProblem::Superseded(sequence)) => PasteCompletion::Superseded(sequence),
        })
    }

    fn cancel(&mut self, sequence: u64, footer: &mut Option<SharedString>) -> PasteCancellation {
        let copy_notice = self.copy_notice.as_ref()
            .filter(|(copy, notice)| *copy == sequence && footer.as_ref() == Some(notice))
            .cloned();
        let shown = match &copy_notice {
            Some((_, notice)) => format!("Paste cancelled by newer copy. {notice}").into(),
            None => PASTE_SUPERSEDED.into(),
        };
        let cancellation = PasteCancellation { request: self.request, shown, copy_notice };
        *footer = Some(cancellation.shown.clone());
        self.cancelled = Some(cancellation.clone());
        cancellation
    }

    fn copy_finished(
        &mut self, sequence: u64, paste_request: u64, notice: SharedString, written: bool,
        footer: &mut Option<SharedString>,
    ) -> Option<PasteCancellation> {
        if written && self.request != paste_request {
            return None;
        }
        let cancelled = self.cancelled.as_ref().is_some_and(|cancelled| {
            cancelled.request == self.request && footer.as_ref() == Some(&cancelled.shown)
        });
        self.copy_notice = Some((sequence, notice.clone()));
        *footer = Some(notice);
        cancelled.then(|| self.cancel(sequence, footer))
    }

    fn expire_cancellation(
        &mut self, cancellation: PasteCancellation, footer: &mut Option<SharedString>,
    ) -> bool {
        if self.cancelled.as_ref() != Some(&cancellation) {
            return false;
        }
        self.cancelled = None;
        if footer.as_ref() != Some(&cancellation.shown) {
            return false;
        }
        *footer = cancellation.copy_notice.map(|(_, notice)| notice);
        true
    }
}

struct PasteContext {
    request: u64,
    scope: (u64, u64),
    board: String,
    board_key: Option<BoardKey>,
    group: Option<String>,
    camera: Camera,
    viewport: Frame,
    /// Where a context menu asked for the paste.
    here: Option<[f64; 2]>,
    last: Option<Cascade>,
    copy: Option<CanvasCopy>,
    copy_sequence: Option<u64>,
}

impl PasteContext {
    fn check_copy(&self, latest: &AtomicU64) -> Result<(), PasteProblem> {
        match self.copy_sequence.and_then(|sequence| superseding_copy(sequence, latest)) {
            Some(current) => Err(PasteProblem::Superseded(current)),
            None => Ok(()),
        }
    }

    fn prepare_read(
        &self, read: Option<crate::answering::Pasted>, root: &str, local: bool, latest: &AtomicU64,
    ) -> PreparedPaste {
        self.check_copy(latest)?;
        let text = read.ok_or_else(|| PasteProblem::Failed("Could not read the clipboard.".into()))?.into_text();
        self.prepare_clipboard(&text, &ClipboardRoot::new(root, local), self.copy_sequence.unwrap())
            .map_err(|problem| PasteProblem::Failed(problem.into()))
    }

    fn prepare_clipboard(
        &self, text: &str, root: &ClipboardRoot<'_>, current_copy: u64,
    ) -> Result<(PastePlan, Option<Cascade>), &'static str> {
        let clipboard = decode(text)?;
        let digest = clipboard_digest(text);
        let source = self.copy.as_ref().filter(|copy| {
            Some(&copy.board) == self.board_key.as_ref() && copy.sequence == current_copy && copy.digest == digest
        }).map(|copy| copy.sequence);
        let mut plan = PastePlan::from_clipboard(clipboard, self.group.as_deref(), root, source.is_some())?;
        let payload = PastePayload { digest, source };
        let (delta, cascade) = self.placement(&plan, Some(payload));
        plan.translate(delta)?;
        Ok((plan, cascade))
    }

    fn placement(&self, plan: &PastePlan, payload: Option<PastePayload>) -> ([f64; 2], Option<Cascade>) {
        let Some(bounds) = plan.bounds else { return ([0.; 2], None) };
        let same_board = payload.as_ref().is_none_or(|payload| payload.source.is_some());
        let visible = |delta| plan.objects.iter().any(|object| {
            object.kind != "group"
                && self.camera.screen_frame(translated(object.frame, delta)).intersects(self.viewport)
        });
        let prior = payload.and_then(|payload| {
            self.last.as_ref().filter(|last| last.scope == self.scope && last.payload == payload)
        });
        let delta = if let Some([x, y]) = self.here {
            [x - bounds.x, y - bounds.y]
        } else if let Some(prior) = prior.filter(|prior| visible(prior.delta)) {
            prior.delta.map(|d| d + OFFSET)
        } else if prior.is_none() && same_board && visible([0.; 2]) {
            [OFFSET; 2]
        } else {
            let center = self.camera.world([
                self.viewport.x + self.viewport.w / 2., self.viewport.y + self.viewport.h / 2.,
            ]);
            [center[0] - (bounds.x + bounds.w / 2.), center[1] - (bounds.y + bounds.h / 2.)]
        };
        (delta, payload.map(|payload| Cascade { scope: self.scope, payload, delta }))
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
        Self::publish_copy(CopyRequest::new(self.canvas_paste.request), text, None, notice, cx);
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
        let request = CopyRequest::new(self.canvas_paste.request);
        cx.spawn(async move |this, cx| {
            let read = host.note(epoch, id).await.map(|note| (note.markdown, None)).map_err(|err| err.to_string());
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
        let board_key = self.board_tabs.active_key().cloned();
        let host = host.clone();
        let request = CopyRequest::new(self.canvas_paste.request);
        let sequence = request.sequence;
        let notice = skipped.notice("Copied objects.").into();
        let read = cx.background_executor().spawn(async move {
            let text = read_sources(host, epoch, sources, false, || LATEST_COPY.load(Ordering::Relaxed) == sequence).await?
                .clipboard(skipped)?;
            let canvas = board_key.map(|board| CanvasCopy { sequence, board, digest: clipboard_digest(&text) });
            Ok((text, canvas))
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
        &mut self, link: u64, epoch: u64, request: CopyRequest, read: Result<(String, Option<CanvasCopy>), String>,
        notice: SharedString, cx: &mut Context<Self>,
    ) {
        if self.link != link || self.scene.as_ref().is_none_or(|scene| scene.epoch != epoch)
            || !request.current()
        {
            return;
        }
        match read {
            Ok((text, canvas)) => Self::publish_copy(request, text, canvas, notice, cx),
            Err(problem) => self.report_copy(&request, format!("Copy failed: {problem}").into(), false, cx),
        }
    }

    fn publish_copy(
        request: CopyRequest, text: String, canvas: Option<CanvasCopy>, notice: SharedString, cx: &mut Context<Self>,
    ) {
        let written = clipboard::write(cx, text);
        cx.spawn(async move |this, cx| {
            let written = written.await;
            request.written.store(written, Ordering::Release);
            let _ = this.update(cx, |viewer, cx| {
                if request.current() {
                    viewer.canvas_paste.copy = canvas.filter(|_| written);
                    let notice = if written { notice } else { "Could not write to the clipboard.".into() };
                    viewer.report_copy(&request, notice, written, cx);
                }
            });
        }).detach();
    }

    fn report_copy(&mut self, request: &CopyRequest, notice: SharedString, written: bool, cx: &mut Context<Self>) {
        if let Some(cancellation) = self.canvas_paste.copy_finished(
            request.sequence, request.paste_request, notice, written, &mut self.edits.notice,
        ) {
            Self::expire_superseded_paste(cancellation, cx);
        }
        cx.notify();
    }

    fn canvas_paste_context(
        &mut self, copy_sequence: Option<u64>, window: &Window, cx: &mut Context<Self>,
    ) -> Option<PasteContext> {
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
            board_key: self.board_tabs.active_key().cloned(),
            group: self.entered_group.clone(),
            camera: self.camera,
            viewport: self.navigation_viewport(window),
            here: self.here.take(),
            last: self.canvas_paste.last,
            copy: self.canvas_paste.copy.clone(),
            copy_sequence,
        })
    }

    fn canvas_paste_scope_current(&self, context: &PasteContext) -> bool {
        self.link == context.scope.0
            && self.board_tabs.active_key() == context.board_key.as_ref()
            && self.entered_group == context.group && !self.edits.busy()
            && self.edit_scene().is_some_and(|scene| scene.epoch == context.scope.1 && scene.board == context.board)
    }

    pub(super) fn paste_canvas_objects(&mut self, window: &Window, cx: &mut Context<Self>) {
        let latest_copy = LATEST_COPY.load(Ordering::Relaxed);
        let Some(mut context) = self.canvas_paste_context(Some(latest_copy), window, cx) else { return };
        let root = self.scene.as_ref().unwrap().root.clone();
        let local = self.connection.local();
        // A canvas copy reads from the host first. Don't paste the old clipboard while it waits.
        let copy = COPY_RECEIPT.lock().unwrap().as_ref()
            .filter(|receipt| receipt.sequence == latest_copy && !receipt.opens.is_closed())
            .cloned();
        let request = clipboard_request_id();
        let initial = copy.is_none().then(|| clipboard::canvas_text(cx, request));
        let background = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let clipboard = if let Some(copy) = copy {
                let _ = copy.opens.recv().await;
                this.update(cx, |viewer, cx| {
                    if viewer.canvas_paste.request != context.request || !viewer.canvas_paste_scope_current(&context) {
                        return None;
                    }
                    match copy.paste_status(&LATEST_COPY) {
                        Ok(true) => {}
                        Ok(false) => return None,
                        Err(sequence) => {
                            viewer.report_superseded_paste(sequence, cx);
                            return None;
                        }
                    }
                    context.copy.clone_from(&viewer.canvas_paste.copy);
                    Some(clipboard::canvas_text(cx, request))
                }).ok().flatten()
            } else {
                initial
            };
            let Some(clipboard) = clipboard else { return };
            let (context, prepared, root) = background.spawn(async move {
                let prepared = context.prepare_read(clipboard.await, &root, local, &LATEST_COPY);
                (context, prepared, root)
            }).await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.scene.as_ref().is_none_or(|scene| scene.root != root) {
                    return;
                }
                viewer.submit_canvas_paste(context, prepared, &LATEST_COPY, cx);
            });
        }).detach();
    }

    fn report_superseded_paste(&mut self, sequence: u64, cx: &mut Context<Self>) {
        let cancellation = self.canvas_paste.cancel(sequence, &mut self.edits.notice);
        Self::expire_superseded_paste(cancellation, cx);
        cx.notify();
    }

    fn expire_superseded_paste(cancellation: PasteCancellation, cx: &mut Context<Self>) {
        let timer = cx.background_executor().timer(PASTE_NOTICE_TIME);
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.canvas_paste.expire_cancellation(cancellation, &mut viewer.edits.notice) {
                    cx.notify();
                }
            });
        }).detach();
    }

    pub(super) fn duplicate_canvas_objects(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.selection.len() == 0 {
            return;
        }
        let Some(context) = self.canvas_paste_context(None, window, cx) else { return };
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
            (context, prepared.map_err(PasteProblem::Failed))
        });
        cx.spawn(async move |this, cx| {
            let (context, prepared) = work.await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.submit_canvas_paste(context, prepared, &LATEST_COPY, cx);
            });
        }).detach();
    }

    fn submit_canvas_paste(
        &mut self, context: PasteContext, prepared: PreparedPaste, latest: &AtomicU64, cx: &mut Context<Self>,
    ) {
        if !self.canvas_paste_scope_current(&context) {
            return;
        }
        let epoch = context.scope.1;
        let revision = self.scene.as_ref().unwrap().revision;
        match self.canvas_paste.complete(context, prepared, revision, latest) {
            Some(PasteCompletion::Edit(action)) => {
                let edit = self.edits.author(epoch, action);
                self.send_edit(edit);
            }
            Some(PasteCompletion::Notice(notice)) => self.edits.notice = Some(notice),
            Some(PasteCompletion::Superseded(sequence)) => {
                self.report_superseded_paste(sequence, cx);
                return;
            }
            None => return,
        }
        cx.notify();
    }

    pub(super) fn reveal_canvas_paste(&mut self, finished: &super::canvas_edit::Finished, window: &Window) {
        if let super::canvas_edit::Finished::Pasted { group, bounds, first, ids } = finished
            && self.entered_group == *group
        {
            let viewport = self.navigation_viewport(window);
            let mut after = super::nav_history::reveal(self.camera, *bounds, viewport);
            let zoom = self.camera.zoom();
            if after.zoom() < super::BODY_ZOOM && zoom >= super::BODY_ZOOM {
                // All of them would be bare outlines: show the first ones at the user's zoom, from
                // one of them, as the corner of their bounds may be empty.
                let first = Frame {
                    w: (bounds.x + bounds.w - first.x).min(viewport.w * 0.75 / zoom),
                    h: (bounds.y + bounds.h - first.y).min(viewport.h * 0.75 / zoom),
                    ..*first
                };
                after = super::nav_history::reveal(self.camera, first, viewport);
            }
            if self.availability.records_navigation() {
                self.navigation.paste_reveal(self.camera, &self.selection, after, ids);
            }
            self.camera = after;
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
        PastePlan::from_clipboard(decode(raw).unwrap(), group, &ClipboardRoot::new("", false), false).unwrap()
    }

    fn paste_context(request: u64, sequence: u64) -> PasteContext {
        PasteContext {
            request, scope: (1, 1), board: "brd_same".into(), board_key: None,
            group: None, camera: Camera::default(), viewport: Frame { x: 0., y: 0., w: 500., h: 250. },
            here: None, last: None, copy: None, copy_sequence: Some(sequence),
        }
    }

    fn note_clipboard() -> crate::answering::Pasted {
        let text = format!("{FORMAT}{}", json!({"objects": [
            object("obj_note", "note", json!({"markdown": "clipboard text"})),
        ]}));
        crate::answering::Pasted::for_canvas(text)
    }

    #[test]
    fn newer_copy_after_copy_wait_cancels_even_when_the_waited_copy_wrote() {
        let latest = AtomicU64::new(7);
        let (open, opens) = channel::bounded(1);
        let receipt = CopyReceipt { sequence: 7, opens, written: Arc::new(AtomicBool::new(true)) };
        drop(open);
        assert_eq!(receipt.paste_status(&latest), Ok(true));
        latest.store(8, Ordering::Relaxed);
        assert_eq!(receipt.paste_status(&latest), Err(8));
    }

    #[test]
    fn newer_copy_after_clipboard_read_cancels_before_preparing_foreign_objects() {
        let latest = AtomicU64::new(7);
        let context = paste_context(1, 7);
        let clipboard = note_clipboard();
        latest.store(8, Ordering::Relaxed);
        assert!(matches!(
            context.prepare_read(Some(clipboard), "", false, &latest),
            Err(PasteProblem::Superseded(8)),
        ));
    }

    #[test]
    fn newer_copy_at_submission_cancels_a_prepared_paste_without_overwriting_a_newer_paste() {
        let latest = AtomicU64::new(7);
        let context = paste_context(1, 7);
        let prepared = context.prepare_read(Some(note_clipboard()), "", false, &latest);
        assert!(prepared.is_ok());
        let mut paste = CanvasPaste { request: 1, ..Default::default() };
        latest.store(8, Ordering::Relaxed);
        assert!(matches!(paste.complete(context, prepared, 1, &latest), Some(PasteCompletion::Superseded(8))));

        let context = paste_context(1, 7);
        let stale = context.prepare_read(Some(note_clipboard()), "", false, &latest);
        paste.request = 2;
        assert!(paste.complete(context, stale, 1, &latest).is_none());

        let context = paste_context(2, 8);
        let prepared = context.prepare_read(Some(note_clipboard()), "", false, &latest);
        let Some(PasteCompletion::Edit(EditAction::Batch { edit: BatchEdit::Paste { objects, .. }, .. })) =
            paste.complete(context, prepared, 1, &latest)
        else { panic!("the newer paste should submit its board edit") };
        assert_eq!(objects[0].props["markdown"], "clipboard text");
    }

    #[test]
    fn finishing_copy_keeps_cancellation_visible_then_leaves_the_copy_result() {
        for (written, status) in [(true, "Copied objects."), (false, "Copy failed: host disconnected.")] {
            let mut paste = CanvasPaste { request: 1, ..Default::default() };
            let mut footer = None;
            let cancellation = paste.cancel(8, &mut footer);
            assert_eq!(footer.as_deref(), Some(PASTE_SUPERSEDED));

            let with_copy = paste.copy_finished(8, 1, status.into(), written, &mut footer).unwrap();
            assert!(!paste.expire_cancellation(cancellation, &mut footer));
            assert_eq!(footer.as_deref(), Some(format!("Paste cancelled by newer copy. {status}").as_str()));

            assert!(paste.expire_cancellation(with_copy, &mut footer));
            assert_eq!(footer.as_deref(), Some(status));
        }

        let mut paste = CanvasPaste { request: 1, ..Default::default() };
        let mut footer = None;
        paste.copy_finished(8, 1, "Could not write to the clipboard.".into(), false, &mut footer);
        let cancellation = paste.cancel(8, &mut footer);
        assert_eq!(footer.as_deref(), Some("Paste cancelled by newer copy. Could not write to the clipboard."));
        assert!(paste.expire_cancellation(cancellation, &mut footer));
        assert_eq!(footer.as_deref(), Some("Could not write to the clipboard."));
    }

    #[test]
    fn cancellation_expiry_and_successful_copy_do_not_replace_a_newer_paste_notice() {
        let mut paste = CanvasPaste { request: 1, ..Default::default() };
        let mut footer = None;
        let cancellation = paste.cancel(8, &mut footer);
        paste.request = 2;
        footer = Some("Pasted objects.".into());

        assert!(paste.copy_finished(8, 1, "Copied objects.".into(), true, &mut footer).is_none());
        assert!(!paste.expire_cancellation(cancellation, &mut footer));
        assert_eq!(footer.as_deref(), Some("Pasted objects."));
    }

    #[test]
    fn only_the_same_windows_latest_exact_copy_on_its_source_board_has_duplicate_fidelity() {
        use easl_desktop::{Link, Relay};

        let board_key = |host, name: &str| {
            BoardKey::new(Link::Relay(Relay::command(host).unwrap()), name.into())
        };
        let board = board_key("host-a", "brd_same");
        let html = json!({"html": "<p>Draft</p>", "root": "../private", "allowNetwork": true,
            "key": "original", "followOf": "obj_old", "history": [], "drawingMachine": "old"});
        let browser = json!({"url": "about:blank", "profile": "work"});
        let code = json!({"path": "src/main.rs", "ref": "feature", "refSha": "abc"});
        let image = json!({"path": "/private/outside.png"});
        let objects = serde_json::from_value(json!([
            object("obj_html", "html", html),
            object("obj_browser", "browser", browser.clone()),
            object("obj_code", "code", code.clone()),
            object("obj_image", "image", image.clone()),
        ])).unwrap();
        let text = LiveObjects { objects, ends: HashMap::new() }.clipboard(Skipped::default()).unwrap();
        let payload: Value = serde_json::from_str(text.split_once('\n').unwrap().1).unwrap();
        assert!(payload.get("sourceBoard").is_none());
        let root = ClipboardRoot::new("/board", false);
        let mut context = PasteContext {
            request: 1, scope: (1, 1), board: "brd_same".into(), board_key: Some(board.clone()),
            group: None, camera: Camera::default(), viewport: Frame { x: 0., y: 0., w: 500., h: 250. },
            here: None, last: None, copy: None, copy_sequence: Some(7),
        };
        let assert_foreign = |plan: PastePlan, header| {
            let [html, browser, code] = plan.objects.as_slice() else { panic!("expected three foreign tiles") };
            assert_eq!(Value::Object(html.props.clone()), json!({"html": header}));
            assert_eq!(Value::Object(browser.props.clone()), json!({"url": "about:blank"}));
            assert_eq!(Value::Object(code.props.clone()), json!({"path": "src/main.rs"}));
            assert_eq!(plan.skipped.notice("Pasted objects."),
                "Pasted objects. Omitted 4 kinds of settings. Skipped 1 object.");
            assert_eq!(html.frame.x, 210.);
        };

        assert_foreign(context.prepare_clipboard(&text, &root, 7).unwrap().0, "<p>Draft</p>");
        context.copy = Some(CanvasCopy { sequence: 7, board, digest: clipboard_digest(&text) });
        let (plan, _) = context.prepare_clipboard(&text, &root, 7).unwrap();
        let [html, pasted_browser, pasted_code, pasted_image] = plan.objects.as_slice() else {
            panic!("expected four same-board tiles");
        };
        assert_eq!(Value::Object(html.props.clone()),
            json!({"html": "<p>Draft</p>", "root": "../private", "allowNetwork": true}));
        assert_eq!(Value::Object(pasted_browser.props.clone()), browser);
        assert_eq!(Value::Object(pasted_code.props.clone()), code);
        assert_eq!(Value::Object(pasted_image.props.clone()), image);
        assert_eq!(html.frame.x, 40.);
        assert_eq!(plan.skipped.notice("Pasted objects."), "Pasted objects.");

        assert_foreign(context.prepare_clipboard(&text.replace("Draft", "Changed"), &root, 7).unwrap().0, "<p>Changed</p>");
        assert_foreign(context.prepare_clipboard(&text, &root, 8).unwrap().0, "<p>Draft</p>");
        context.board_key = Some(board_key("host-a", "brd_other"));
        assert_foreign(context.prepare_clipboard(&text, &root, 7).unwrap().0, "<p>Draft</p>");
        context.board_key = Some(board_key("host-b", "brd_same"));
        assert_foreign(context.prepare_clipboard(&text, &root, 7).unwrap().0, "<p>Draft</p>");
    }

    #[test]
    fn paste_preserves_drawable_props_and_remaps_group_and_arrow_references() {
        let raw = format!("{FORMAT}{}", json!({
            "terminals": 1,
            "objects": [
                {"id": "obj_outer", "type": "group", "rev": 1, "frame": {"x": 0, "y": 0, "w": 100, "h": 100}, "props": {"title": "Outer", "members": ["obj_inner", "obj_arrow", "obj_term"]}},
                {"id": "obj_inner", "type": "group", "rev": 1, "frame": {"x": 0, "y": 0, "w": 100, "h": 100}, "props": {"members": ["obj_note"]}},
                {"id": "obj_note", "type": "note", "rev": 2, "frame": {"x": 12, "y": 14, "w": 80, "h": 50}, "parent": "obj_outer",
                 "props": {"markdown": "$0", "key": "original-key", "followOf": "obj_old", "lastAction": {},
                           "lastChanges": [], "history": [], "drawingMachine": "old"}},
                {"id": "obj_arrow", "type": "arrow", "rev": 3, "frame": {"x": 12, "y": 14, "w": 80, "h": 50}, "props": {"from": {"object": "obj_outer"}, "to": {"point": [40, 20]}, "label": "points back"}},
                {"id": "obj_term", "type": "terminal", "rev": 1, "frame": {"x": 1, "y": 2, "w": 12, "h": 20}, "props": {"cwd": "/tmp"}}
            ]
        }));
        let mut plan = external(&raw, Some("obj_destination"));
        plan.translate([28., 28.]).unwrap();
        assert_eq!(plan.skipped.notice("Pasted objects."), "Pasted objects. Skipped 2 terminals.");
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
            object("obj_inside", "code", json!({"path": "/root/src/./~old/main.rs"})),
            object("obj_outside", "code", json!({"path": "/etc/passwd"})),
            object("obj_sibling", "image", json!({"path": "/root-evil/image.png"})),
            object("obj_escape", "video", json!({"path": "/root/src/../../etc/clip.mp4"})),
            object("obj_return", "video", json!({"path": "/root/../root/clip.mp4"})),
            object("obj_note", "note", json!({"root": "/root/sub"})),
            object("obj_html", "html", json!({"root": "/root", "allowNetwork": true})),
        ]}));
        let plan = PastePlan::from_clipboard(decode(&raw).unwrap(), None, &ClipboardRoot::new("/root", false), false).unwrap();
        let [code, note, html] = plan.objects.as_slice() else { panic!("expected code, note, and HTML") };
        assert_eq!(code.props["path"], "/root/src/./~old/main.rs");
        assert_eq!(note.props["root"], "/root/sub");
        assert!(html.props.is_empty());
        assert_eq!(plan.skipped.notice("Pasted objects."),
            "Pasted objects. Omitted paths and network access. Skipped 4 objects with unsafe paths.");
    }

    #[cfg(unix)]
    #[test]
    fn local_clipboard_checks_existing_ancestors_of_missing_paths_and_refuses_symlink_escapes() {
        use std::{fs, os::unix::fs::symlink};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let sub = root.join("sub");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&sub).unwrap();
        symlink(dir.path(), root.join("outside")).unwrap();
        symlink(dir.path().join("missing"), root.join("dangling")).unwrap();
        symlink(&root, root.join("same")).unwrap();
        symlink(&sub, root.join("inside")).unwrap();
        symlink(dir.path(), sub.join("outside")).unwrap();
        let policy = ClipboardRoot::new(root.to_str().unwrap(), true);
        let remote = ClipboardRoot::new(root.to_str().unwrap(), false);
        for root_policy in [&policy, &remote] {
            for path in [".", "./."] {
                assert!(root_policy.allows(&json!(path)), "relative root {path}");
                assert!(!root_policy.allows(&json!(root.join(path))), "absolute root {path}");
            }
        }
        for (path, allowed) in [
            ("missing/deeper/file", true), ("inside/~old/file", true), ("outside/file", false),
            ("dangling/file", false), ("same", false),
        ] {
            assert_eq!(policy.allows(&json!(path)), allowed, "relative {path}");
            assert_eq!(policy.allows(&json!(root.join(path))), allowed, "absolute {path}");
            assert!(remote.allows(&json!(path)), "remote relative {path}");
            assert!(remote.allows(&json!(root.join(path))), "remote absolute {path}");
        }
        let raw = format!("{FORMAT}{}", json!({"objects": [
            object("obj_html", "html", json!({"root": "outside", "html": "<p>Keep me</p>"})),
            object("obj_note", "note", json!({"root": "."})),
            object("obj_root_changes", "changes", json!({"root": ".", "paths": ["sub/missing/file"]})),
            object("obj_video", "video", json!({"path": "inside/clip.mp4", "poster": "outside/poster.png"})),
            object("obj_changes", "changes", json!({"root": "sub", "paths": ["outside/file", "missing/file"]})),
            object("obj_bad_changes", "changes", json!({"root": "outside"})),
        ]}));
        let plan = PastePlan::from_clipboard(decode(&raw).unwrap(), None, &policy, false).unwrap();
        let [html, note, root_changes, video, changes] = plan.objects.as_slice() else { panic!("expected five local tiles") };
        assert_eq!(Value::Object(html.props.clone()), json!({"html": "<p>Keep me</p>"}));
        assert_eq!(note.props["root"], ".");
        assert_eq!(Value::Object(root_changes.props.clone()), json!({"root": ".", "paths": ["sub/missing/file"]}));
        assert_eq!(Value::Object(video.props.clone()), json!({"path": "inside/clip.mp4"}));
        assert_eq!(Value::Object(changes.props.clone()), json!({"root": "sub", "paths": ["missing/file"]}));
        assert_eq!(plan.skipped.notice("Pasted objects."),
            "Pasted objects. Omitted paths. Skipped 1 object with an unsafe path.");
    }

    #[test]
    fn placement_cascades_and_resets_for_fresh_clipboard_text_and_board_openings() {
        let raw = format!("{FORMAT}{}", json!({"objects": [object("obj_note", "note", json!({"markdown": "Example"}))]}));
        let payload = |text: &str, source| Some(PastePayload { digest: clipboard_digest(text), source });
        let plan = external(&raw, None);
        let viewport = Frame { x: 4., y: 18., w: 500., h: 250. };
        let mut context = PasteContext {
            request: 1, scope: (1, 1), board: "brd_same".into(), board_key: None, group: None,
            camera: Camera::default(), viewport, here: None, last: None, copy: None, copy_sequence: Some(1),
        };
        let (first, last) = context.placement(&plan, payload(&raw, Some(1)));
        assert_eq!(first, [28., 28.]);
        context.last = last;
        assert_eq!(context.placement(&plan, payload(&raw, Some(1))).0, [56., 56.]);
        assert_eq!(context.placement(&plan, None).0, [28., 28.]);

        let changed = raw.replace("Example", "Another");
        assert_eq!(context.placement(&external(&changed, None), payload(&changed, Some(1))).0, first);
        context.scope = (1, 2);
        assert_eq!(context.placement(&plan, payload(&raw, Some(1))).0, first);

        let (cross_board, last) = context.placement(&plan, payload(&raw, None));
        assert_eq!(cross_board, [202., 104.]);
        context.last = last;
        assert_eq!(context.placement(&plan, payload(&raw, None)).0, [230., 132.]);

        context.last = None;
        context.camera.pan([-850., -400.]);
        let (offscreen, _) = context.placement(&plan, payload(&raw, Some(1)));
        assert_eq!(offscreen, [1052., 504.]);
    }

    #[test]
    fn clipboard_drops_unsafe_paths_and_capabilities_without_discarding_safe_props() {
        let raw = format!("{FORMAT}{}", json!({"terminals": 2, "questions": 3, "objects": [
            object("obj_unknown", "future-type", json!({})),
            object("obj_path", "code", json!({"path": "/r/main.rs"})),
            object("obj_image", "image", json!({"path": "../test.png"})),
            object("obj_windows", "video", json!({"path": "C:\\Test\\clip.mp4"})),
            object("obj_file_url", "browser", json!({"url": "file:///r/page.html"})),
            object("obj_html", "html", json!({"html": "<p>Test</p>", "state": {"draft": "$0"}, "root": "/r", "allowNetwork": ["example.test"]})),
            object("obj_browser", "browser", json!({"url": "about:blank", "title": "Tab", "profile": "work",
                "drawingMachine": {"id": "mch_old"}, "futureSetting": true})),
            object("obj_code", "code", json!({"path": "src/main.rs", "range": {"start": 2, "end": 3}, "ref": "other-checkout"})),
            object("obj_video", "video", json!({"path": "assets/clip.mp4", "poster": "assets/../../test.png", "muted": true})),
            object("obj_changes", "changes", json!({"root": "src", "paths": ["/r/main.rs", "lib.rs"], "viewed": {"../test.rs": true, "lib.rs": true}})),
            object("obj_diagram", "diagram", json!({"path": "../../side.rs", "line": 3})),
        ]}));
        let plan = external(&raw, None);
        assert_eq!(plan.skipped.notice("Pasted objects."),
            "Pasted objects. Omitted 5 kinds of settings. Skipped 11 objects.");
        let [html, browser, code, video, changes] = plan.objects.as_slice() else { panic!("unexpected objects: {:?}", plan.objects) };
        assert_eq!(Value::Object(html.props.clone()), json!({"html": "<p>Test</p>", "state": {"draft": "$0"}}));
        assert_eq!(Value::Object(browser.props.clone()), json!({"url": "about:blank", "title": "Tab"}));
        assert_eq!(Value::Object(code.props.clone()), json!({"path": "src/main.rs", "range": {"start": 2, "end": 3}}));
        assert_eq!(Value::Object(video.props.clone()), json!({"path": "assets/clip.mp4", "muted": true}));
        assert_eq!(Value::Object(changes.props.clone()), json!({"root": "src", "paths": ["lib.rs"], "viewed": {"lib.rs": true}}));
    }

    #[test]
    fn clipboard_notice_bounds_untrusted_skip_counts() {
        let raw = format!("{FORMAT}{}", json!({"terminals": usize::MAX, "questions": usize::MAX, "objects": [
            object("obj_term", "terminal", json!({})),
            object("obj_file_url", "browser", json!({"url": "file:///notes.html"})),
            object("obj_note", "note", json!({"futureSetting": true})),
        ]}));
        let plan = external(&raw, None);
        assert_eq!(plan.skipped.notice("Pasted objects."),
            "Pasted objects. Omitted 1 kind of setting. Skipped over 9999 objects.");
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
        let text = crate::answering::Pasted::for_canvas(line.finish(Skipped::default()).unwrap()).into_text();
        let plan = external(&text, None);
        assert_eq!(plan.objects[0].props["html"], html);
        assert_eq!(plan.objects[0].props["state"], json!({"draft": "$0"}));
    }
}
