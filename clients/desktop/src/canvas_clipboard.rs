use super::{Viewer, canvas_edit::Selection};
use crate::{clipboard, text_input::clipboard_request_id};
use easl_desktop::{BatchEdit, ClipboardObject, EditAction, Kind, PasteObject, Scene};
use gpui::{Context, SharedString};
use serde::Deserialize;
use serde_json::{Value, json};
use smol::channel::{self, Receiver, Sender};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
    io::{self, Write},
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

#[derive(Deserialize)]
struct CanvasClipboard {
    objects: Vec<ClipboardObject>,
    terminals: usize,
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

    fn finish(mut self, terminals: usize) -> Result<String, String> {
        write!(self, "],\"terminals\":{terminals}}}").map_err(|_| TOO_LARGE.to_owned())?;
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
    endpoints: Option<[[f64; 2]; 2]>,
}

fn sources(scene: &Scene, selection: &Selection) -> (Vec<SourceObject>, usize) {
    let mut objects: Vec<_> = scene.on_board().filter(|object| selection.contains(&object.id)).collect();
    let mut terminals = 0;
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
        terminals += usize::from(object.kind == Kind::Terminal);
        !object.archived() && !matches!(object.kind, Kind::Terminal | Kind::Unknown(_))
    });
    if objects.iter().all(|object| object.kind == Kind::Group) {
        return (Vec::new(), terminals);
    }
    objects.sort_unstable_by(|a, b| a.z.total_cmp(&b.z).then_with(|| a.id.cmp(&b.id)));
    let objects = objects.into_iter().map(|object| SourceObject {
        id: object.id.clone(),
        rev: object.rev,
        endpoints: object.arrow().map(|arrow| {
            let path = arrow.path();
            let frame = object.frame;
            [
                path.first().copied().unwrap_or([frame.x, frame.y]),
                path.last().copied().unwrap_or([frame.x + frame.w, frame.y + frame.h]),
            ]
        }),
    }).collect();
    (objects, terminals)
}

fn detach_external_ends(object: &mut ClipboardObject, ends: [[f64; 2]; 2], copied: &HashSet<&str>) {
    for (key, point) in ["from", "to"].into_iter().zip(ends) {
        if let Some(binding) = object.props.get_mut(key)
            && let Some(id) = binding.get("object").and_then(Value::as_str)
            && !copied.contains(id)
        {
            *binding = json!({ "point": point });
        }
    }
}

fn members(object: &ClipboardObject) -> impl Iterator<Item = &str> {
    (object.kind == "group").then(|| object.props.get("members")).flatten()
        .and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)
}

fn paste_ops(text: &str, group: Option<&str>) -> Result<(Vec<PasteObject>, usize), &'static str> {
    let text = text.strip_prefix(FORMAT).or_else(|| text.strip_prefix("easl-canvas:1\r\n")).ok_or(NOT_OBJECTS)?;
    let CanvasClipboard { mut objects, mut terminals } = serde_json::from_str(text).map_err(|_| NOT_OBJECTS)?;
    objects.retain(|object| {
        let terminal = object.kind == "terminal";
        terminals = terminals.saturating_add(usize::from(terminal));
        !terminal
    });
    if objects.iter().all(|object| object.kind == "group") {
        return Ok((Vec::new(), terminals));
    }

    let by_id: HashMap<_, _> = objects.iter().enumerate().map(|(i, object)| (object.id.as_str(), i)).collect();
    if by_id.len() != objects.len() || by_id.contains_key("") {
        return Err(NOT_OBJECTS);
    }
    let mut pending = vec![0; objects.len()];
    let mut parents = vec![Vec::new(); objects.len()];
    for (i, object) in objects.iter().enumerate() {
        for member in members(object).filter_map(|id| by_id.get(id).copied()) {
            parents[member].push(i);
            pending[i] += 1;
        }
    }
    // A group's frame derives from its members when it is created. Other references can go forward.
    let mut ready: BinaryHeap<_> = pending.iter().enumerate()
        .filter_map(|(i, &count)| (count == 0).then_some(Reverse(i))).collect();
    let mut order = Vec::with_capacity(objects.len());
    while let Some(Reverse(i)) = ready.pop() {
        order.push(i);
        for &group in &parents[i] {
            pending[group] -= 1;
            if pending[group] == 0 {
                ready.push(Reverse(group));
            }
        }
    }
    if order.len() != objects.len() {
        return Err("The clipboard contains groups that contain each other.");
    }
    drop(by_id);

    let mut remapped = HashMap::with_capacity(objects.len());
    for (n, &i) in order.iter().enumerate() {
        remapped.insert(std::mem::take(&mut objects[i].id), n);
    }
    let reference = |id: &str| remapped.get(id).map(|n| format!("${n}"));
    let mut ops = Vec::with_capacity(objects.len());
    for i in order {
        let object = &mut objects[i];
        let kind = std::mem::take(&mut object.kind);
        let mut frame = object.frame;
        frame.x += OFFSET;
        frame.y += OFFSET;
        let mut props = std::mem::take(&mut object.props);
        props.remove("key");
        match kind.as_str() {
            "group" => {
                let members = props.get("members").and_then(Value::as_array).into_iter().flatten()
                    .filter_map(|member| reference(member.as_str()?)).map(Value::String).collect();
                props.insert("members".to_owned(), Value::Array(members));
            }
            "arrow" => {
                for key in ["from", "to"] {
                    let binding = props.get_mut(key).and_then(Value::as_object_mut).ok_or(NOT_OBJECTS)?;
                    if let Some(id) = binding.get("object").and_then(Value::as_str) {
                        let id = reference(id).ok_or(NOT_OBJECTS)?;
                        binding.insert("object".to_owned(), Value::String(id));
                    } else {
                        let [x, y] = binding.get_mut("point").and_then(Value::as_array_mut)
                            .map(Vec::as_mut_slice).ok_or(NOT_OBJECTS)? else { return Err(NOT_OBJECTS) };
                        *x = json!(x.as_f64().ok_or(NOT_OBJECTS)? + OFFSET);
                        *y = json!(y.as_f64().ok_or(NOT_OBJECTS)? + OFFSET);
                    }
                }
            }
            "code" => {
                for field in ["followOf", "lastAction", "lastChanges", "history"] {
                    props.remove(field);
                }
            }
            "browser" => {
                props.remove("drawingMachine");
            }
            "question" => {
                if let Some(asker) = props.get_mut("asker").and_then(Value::as_object_mut)
                    && asker.remove("tile").is_some() && !asker.contains_key("name")
                {
                    asker.insert("name".to_owned(), json!("User"));
                }
                if let Some(links) = props.get_mut("context").and_then(Value::as_array_mut) {
                    links.retain_mut(|link| {
                        let Some(fields) = link.as_object_mut() else { return false };
                        let Some(id) = fields.get("object").and_then(Value::as_str) else { return true };
                        let Some(id) = reference(id) else { return false };
                        fields.insert("object".to_owned(), Value::String(id));
                        true
                    });
                }
            }
            _ => {}
        }
        let selected = parents[i].is_empty();
        ops.push(PasteObject {
            kind, frame, props,
            parent: object.parent.as_deref().and_then(reference),
            group: group.filter(|_| selected).map(str::to_owned),
            selected,
        });
    }
    Ok((ops, terminals))
}

pub(super) fn clipboard_notice(message: &str, terminals: usize) -> SharedString {
    match terminals {
        0 => message.to_owned().into(),
        1 => format!("{message} Skipped 1 terminal.").into(),
        n => format!("{message} Skipped {n} terminals.").into(),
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
        let (sources, terminals) = sources(scene, &self.selection);
        if sources.is_empty() {
            if terminals != 0 {
                let text = ClipboardLine::new().finish(terminals).expect("a skip count fits the clipboard");
                Self::publish_copy(CopyRequest::new(), text, clipboard_notice("No drawable objects copied.", terminals), cx);
            }
            return;
        }
        let Some(host) = self.host.as_ref() else {
            self.copy_host_unavailable(cx);
            return;
        };
        let (link, epoch) = (self.link, scene.epoch);
        let host = host.clone();
        let request = CopyRequest::new();
        let sequence = request.sequence;
        let notice = clipboard_notice("Copied objects.", terminals);
        let read = cx.background_executor().spawn(async move {
            let ids: HashSet<_> = sources.iter().map(|source| source.id.as_str()).collect();
            let mut line = ClipboardLine::new();
            for source in &sources {
                if LATEST_COPY.load(Ordering::Relaxed) != sequence {
                    return Err(String::new());
                }
                let mut object = host.clipboard_object(epoch, source.id.clone(), source.rev)
                    .await.map_err(|err| err.to_string())?;
                if let Some(points) = source.endpoints {
                    detach_external_ends(&mut object, points, &ids);
                }
                line.push(&object)?;
            }
            line.finish(terminals)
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

    pub(super) fn paste_canvas_objects(&mut self, cx: &mut Context<Self>) {
        if self.edits.busy() {
            return;
        }
        let Some(scene) = self.edit_scene() else {
            self.edits.notice = Some(UNAVAILABLE.into());
            cx.notify();
            return;
        };
        let (link, epoch) = (self.link, scene.epoch);
        let group = self.entered_group.clone();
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
                    (viewer.link == link && viewer.entered_group == group
                        && viewer.edit_scene().is_some_and(|scene| scene.epoch == epoch))
                        .then(|| clipboard::canvas_text(cx, request))
                }).ok().flatten()
            } else {
                initial
            };
            let Some(clipboard) = clipboard else { return };
            let parsed = background.spawn(async move {
                let text = clipboard.await.ok_or("Could not read the clipboard.")?.into_text();
                paste_ops(&text, group.as_deref()).map(|ops| (ops, group))
            }).await;
            let _ = this.update(cx, |viewer, cx| {
                let Some(scene) = viewer.edit_scene() else { return };
                if viewer.link != link || scene.epoch != epoch || viewer.edits.busy() {
                    return;
                }
                match parsed {
                    Ok(((objects, skipped), group)) => {
                        if viewer.entered_group != group {
                            return;
                        }
                        if objects.is_empty() {
                            viewer.edits.notice = Some(clipboard_notice("No drawable objects to paste.", skipped));
                        } else {
                            let action = EditAction::Batch {
                                rev: scene.revision,
                                edit: BatchEdit::Paste { objects, skipped, group },
                            };
                            let edit = viewer.edits.author(epoch, action);
                            viewer.send_edit(edit);
                        }
                    }
                    Err(problem) => viewer.edits.notice = Some(problem.into()),
                }
                cx.notify();
            });
        }).detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let (ops, terminals) = paste_ops(&raw, Some("obj_destination")).unwrap();
        assert_eq!(terminals, 2);
        let [note, inner, arrow, outer] = ops.as_slice() else { panic!("unexpected objects: {ops:?}") };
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
    fn terminal_only_group_does_not_create_an_empty_group() {
        let raw = format!("{FORMAT}{}", json!({
            "terminals": 1,
            "objects": [
                {"id": "obj_group", "type": "group", "rev": 1, "frame": {"x": 0, "y": 0, "w": 200, "h": 200},
                 "props": {"members": ["obj_terminal"]}}
            ]
        }));
        let (objects, terminals) = paste_ops(&raw, Some("obj_destination")).unwrap();
        assert!(objects.is_empty());
        assert_eq!(terminals, 1);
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
        let text = crate::answering::Pasted::for_canvas(line.finish(0).unwrap()).into_text();
        let (ops, _) = paste_ops(&text, None).unwrap();
        assert_eq!(ops[0].props["html"], html);
        assert_eq!(ops[0].props["state"], json!({"draft": "$0"}));
    }
}
