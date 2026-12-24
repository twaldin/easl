//! The HTML and video tiles that this viewer runs itself: a still of each that no Mac app draws,
//! and the one page or video that the user is in.

use super::browser_tiles::{LOCAL, Opening};
use super::file_open::{clear_spot, taken};
use super::web_engine::{Engine, Fault, SUPPORTED};
use super::web_message::Target;
use super::web_page::{self, Act, Control, Drawn, Memory, Source, Wires};
use super::{
    Availability, CanvasHit, Handle, PREVIEW_HEIGHT, Tool, Viewer, center, graph_body, image_tiles::{Art, rendered}, titled, xy,
};
use easl_desktop::browser_surface::Picture;
use easl_desktop::{BatchEdit, BoardObject, EditAction, Frame, Kind, Link, PasteObject, Scene};
use gpui::{Context, Div, MouseButton, MouseDownEvent, RenderImage, SharedString, Window, div, prelude::*, px, rgb};
use serde_json::{Map, json};
use smol::channel::{self, Receiver, Sender};
use smol::future;
use std::{collections::HashMap, sync::Arc};

const CACHE_BYTES: usize = 64 * 1024 * 1024;
const SIDE: f64 = 2048.;
/// The heading of Swift's `HtmlKit.emptyTemplate`.
const EMPTY: &str = "<h1 class=\"text-xl font-semibold\">Untitled</h1>";

struct Still {
    image: Arc<RenderImage>,
    /// Pixels to a point at 100%. None: the page was left like this, so it is not drawn again
    /// just to be sharper.
    scale: Option<f64>,
    /// What the page was laid out at.
    size: [f64; 2],
}

impl Still {
    fn bytes(&self) -> usize {
        self.image.as_bytes(0).map_or(0, <[u8]>::len)
    }
}

#[derive(Default)]
struct Entry {
    /// The revision that `still` and `label` are of. 0: none yet.
    rev: u64,
    size: [f64; 2],
    key: Option<u64>,
    still: Option<Still>,
    label: Option<SharedString>,
    memory: Memory,
    seen: u64,
}

struct Job {
    id: String,
    /// Dropped to stop it.
    cancel: Option<Sender<()>>,
    done: Receiver<()>,
}

struct Live {
    id: String,
    ticket: u64,
    rev: u64,
    size: [f64; 2],
    control: Sender<Control>,
    label: Option<SharedString>,
}

struct Wanted {
    id: String,
    scale: f64,
}

#[derive(Default)]
pub(super) struct WebTiles {
    pub(super) link: Option<Link>,
    engine: Engine,
    /// The board and the opening that `entries` are of.
    scope: Option<(String, u64)>,
    entries: HashMap<String, Entry>,
    bytes: usize,
    frame: u64,
    wanted: Vec<Wanted>,
    job: Option<Job>,
    live: Option<Live>,
    /// Clicked while the page before it was still closing.
    next: Option<String>,
    /// Why no page can run here.
    absent: Option<SharedString>,
}

/// The size of a tile's body at 100%.
fn body_size(object: &BoardObject) -> [f64; 2] {
    let body = graph_body(object.frame);
    [body.w.max(1.), body.h.max(1.)]
}

/// The scale to draw a page at so that it is sharp where it shows `wanted` pixels to a point,
/// without a side past [`SIDE`].
fn tier([w, h]: [f64; 2], wanted: f64) -> f64 {
    let tier = [0.25, 0.5, 1., 2.].into_iter().find(|tier| *tier >= wanted - 0.01).unwrap_or(2.);
    tier.min(SIDE / w.max(h))
}

fn trouble(fault: &Fault) -> SharedString {
    match fault {
        Fault::NoBrowser => "Needs Chrome".into(),
        Fault::Unsupported => "Snapshot unavailable".into(),
        Fault::Gone => "Page stopped".into(),
        Fault::Slow => "Page not responding".into(),
        Fault::Refused(reason) => reason.clone().into(),
    }
}

impl WebTiles {
    /// Keeps only what belongs to the board and its tiles. `live` is whether the host still answers.
    fn sync(&mut self, scene: Option<&Scene>, live: bool, window: &mut Window) {
        let same = scene.zip(self.scope.as_ref()).is_some_and(|(scene, (board, epoch))| scene.board == *board && scene.epoch == *epoch);
        if !same {
            self.scope = scene.map(|scene| (scene.board.clone(), scene.epoch));
            for (_, entry) in self.entries.drain() {
                if let Some(still) = entry.still {
                    let _ = window.drop_image(still.image);
                }
            }
            self.bytes = 0;
            self.next = None;
        }
        if !same || !live {
            self.cancel();
        }
    }

    fn cancel(&mut self) {
        if let Some(job) = &mut self.job {
            job.cancel = None;
        }
    }

    pub(super) fn begin(&mut self) {
        self.frame += 1;
        self.wanted.clear();
    }

    /// What this viewer shows of the tile, or None for the Mac app's snapshot. `scale` is how many
    /// pixels a point of the page covers now, and `undrawn` whether no Mac app draws it.
    pub(super) fn observe(&mut self, object: &BoardObject, scale: f64, undrawn: bool) -> Option<Art> {
        if !SUPPORTED || object.problem().is_some() {
            return None;
        }
        if let Some(live) = self.live.as_ref().filter(|live| live.id == object.id) {
            let label = live.label.clone();
            let still = self.entries.get(&object.id).and_then(|entry| entry.still.as_ref());
            return Some(Art::Local(still.map(|still| still.image.clone()), label));
        }
        if !undrawn && self.entries.get(&object.id).is_none_or(|entry| entry.rev < object.rev) {
            return None;
        }
        let entry = self.entries.entry(object.id.clone()).or_default();
        entry.seen = self.frame;
        let scale = tier(body_size(object), scale);
        let stale = entry.rev < object.rev || entry.size != body_size(object)
            || entry.still.as_ref().is_some_and(|still| still.scale.is_some_and(|drawn| drawn < scale - 0.01));
        if undrawn && stale && self.absent.is_none() {
            self.wanted.push(Wanted { id: object.id.clone(), scale });
        }
        let image = entry.still.as_ref().map(|still| still.image.clone());
        let label = if image.is_none() {
            self.absent.clone().or_else(|| entry.label.clone()).or_else(|| stale.then(|| "Loading…".into()))
        } else {
            entry.label.clone()
        };
        Some(Art::Local(image, label))
    }

    /// Makes room for `bytes` more, but never by dropping what is in view.
    fn room(&mut self, bytes: usize, window: &mut Window) -> bool {
        while self.bytes + bytes > CACHE_BYTES {
            let oldest = self.entries.values_mut()
                .filter(|entry| entry.seen != self.frame && entry.still.is_some())
                .min_by_key(|entry| entry.seen);
            let Some(entry) = oldest else { return false };
            let still = entry.still.take().unwrap();
            (entry.rev, entry.key) = (0, None);
            self.bytes -= still.bytes();
            let _ = window.drop_image(still.image);
        }
        true
    }

    /// Draws one of the tiles that need it: the topmost without a picture, else the topmost.
    pub(super) fn draw(&mut self, scene: &Scene, window: &mut Window, cx: &mut Context<Viewer>) {
        if let Some(job) = &mut self.job {
            if self.entries.get(&job.id).is_none_or(|entry| entry.seen != self.frame) {
                job.cancel = None;
            }
            return;
        }
        let Some(link) = self.link.clone() else { return };
        let blank = |wanted: &Wanted| self.entries.get(&wanted.id).is_none_or(|entry| entry.still.is_none());
        let Some(at) = self.wanted.iter().rposition(blank).or(self.wanted.len().checked_sub(1)) else { return };
        let Wanted { id, scale } = self.wanted.swap_remove(at);
        let Some(object) = scene.object(&id) else { return };
        let (size, rev) = (body_size(object), object.rev);
        if !self.room((size[0] * size[1] * scale * scale * 4.) as usize, window) {
            return;
        }
        let entry = &self.entries[&id];
        let known = entry.key.filter(|_| {
            entry.still.as_ref().is_some_and(|still| still.scale.is_none_or(|drawn| drawn >= scale - 0.01))
        });
        let memory = entry.memory;
        let source = source(scene, &id, link, size);
        let display = window.scale_factor();
        let engine = self.engine.clone();
        let (cancel, canceled) = channel::bounded::<()>(1);
        let (finish, done) = channel::bounded::<()>(1);
        let (say, said) = channel::unbounded::<SharedString>();
        self.job = Some(Job { id: id.clone(), cancel: Some(cancel), done });
        let work = cx.background_executor().spawn(async move {
            let _finish = finish;
            future::or(
                async { Some(web_page::still(&engine, source, scale, display, memory, known, |label| drop(say.try_send(label))).await) },
                async {
                    let _ = canceled.recv().await;
                    None
                },
            ).await
        });
        cx.spawn_in(window, async move |viewer, cx| {
            while let Ok(label) = said.recv().await {
                let _ = viewer.update(cx, |viewer, cx| {
                    if let Some(entry) = viewer.web.entries.get_mut(&id) {
                        entry.label = Some(label);
                        cx.notify();
                    }
                });
            }
            let drawn = work.await;
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                viewer.web.job = None;
                match drawn {
                    Some(Ok(drawn)) => viewer.web.keep(&id, size, Some(scale), drawn, window),
                    Some(Err(fault)) => viewer.web.fail(&id, rev, size, &fault),
                    // Its entry may still say how far it got.
                    None => if let Some(entry) = viewer.web.entries.get_mut(&id) {
                        entry.label = None;
                    },
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn keep(&mut self, id: &str, size: [f64; 2], scale: Option<f64>, drawn: Drawn, window: &mut Window) {
        let Some(entry) = self.entries.get_mut(id) else { return };
        (entry.rev, entry.size, entry.key, entry.memory) = (drawn.rev, size, Some(drawn.key), drawn.memory);
        entry.label = drawn.label;
        if let Some(image) = drawn.image {
            let still = Still { image, scale, size: drawn.size };
            self.bytes += still.bytes();
            if let Some(old) = entry.still.replace(still) {
                self.bytes -= old.bytes();
                let _ = window.drop_image(old.image);
            }
        }
    }

    /// Keeps the tile as it is, with what went wrong, until it changes or the user retries.
    fn fail(&mut self, id: &str, rev: u64, size: [f64; 2], fault: &Fault) {
        if *fault == Fault::NoBrowser {
            self.absent = Some(trouble(fault));
        } else if let Some(entry) = self.entries.get_mut(id) {
            (entry.rev, entry.size, entry.key) = (rev, size, None);
            entry.label = Some(trouble(fault));
        }
    }

    /// Whether the page of `ticket` is not there yet, so that it cannot take a key.
    pub(super) fn loading(&self, ticket: u64) -> bool {
        self.live.as_ref().is_some_and(|live| live.ticket == ticket && live.label.is_some())
    }

    /// Tries again what did not work.
    pub(super) fn retry(&mut self) -> bool {
        let mut retry = self.absent.take().is_some();
        for entry in self.entries.values_mut().filter(|entry| entry.label.is_some()) {
            (entry.rev, entry.label) = (0, None);
            retry = true;
        }
        retry
    }

    /// Ends every page and the browser. Resolves once no process or file of theirs is left.
    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        self.link = None;
        self.cancel();
        let job = self.job.as_ref().map(|job| job.done.clone());
        let engine = self.engine.stop();
        async move {
            engine.await;
            if let Some(job) = job {
                let _ = job.recv().await;
            }
        }
    }
}

/// The color beside a page whose tile, zoomed, has not quite its shape: the page's own at its corner.
pub(super) fn backdrop(kind: &Kind, image: &RenderImage, body: Frame) -> Div {
    let corner = image.as_bytes(0).and_then(|bytes| bytes.first_chunk::<4>()).filter(|_| *kind == Kind::Html);
    let color = corner.map_or(0, |&[b, g, r, _]| u32::from_be_bytes([0, r, g, b]));
    div().absolute().left(px(body.x as f32)).top(px(body.y as f32)).w(px(body.w as f32)).h(px(body.h as f32))
        .rounded_b(px(7.)).bg(rgb(color))
}

fn source(scene: &Scene, id: &str, link: Link, size: [f64; 2]) -> Source {
    Source { link, board: scene.board.clone(), opening: scene.opening.clone(), root: scene.root.clone(), id: id.to_owned(), size }
}

/// A picture of nothing with the shape of a tile's body, to click on until its page draws.
fn blank([w, h]: [f64; 2]) -> Arc<RenderImage> {
    let color = crate::palette::TILE;
    let [r, g, b] = [16, 8, 0].map(|shift| (color >> shift) as u8);
    let side = |length: f64| ((length / 8.).round() as u32).clamp(1, 512);
    let pixels = image::RgbaImage::from_pixel(side(w), side(h), image::Rgba([b, g, r, 255]));
    Arc::new(RenderImage::new([image::Frame::new(pixels)]))
}

impl Viewer {
    pub(super) fn sync_web(&mut self, window: &mut Window) {
        let live = matches!(self.availability, Availability::Live) && self.scene.as_ref().is_some_and(|scene| !scene.closed);
        self.web.sync(self.scene.as_ref(), live, window);
    }

    /// Where the page of the HTML or video tile `object` shows, if there is room for it.
    fn page_body(&self, object: &BoardObject) -> Option<Frame> {
        let frame = object.drawable_frame()?;
        let frame = self.edits.preview().map_or(frame, |moved| moved.shown(object, frame));
        let frame = self.camera.screen_frame(frame);
        (rendered(&object.kind) && object.problem().is_none() && titled(frame, self.camera.zoom()) && frame.h >= PREVIEW_HEIGHT)
            .then(|| graph_body(frame))
    }

    /// The selected tile, if it is a page or a video that shows in `viewport`.
    fn selected_page(&self, viewport: Frame) -> Option<&BoardObject> {
        let object = self.scene.as_ref()?.object(self.selection.single()?)?;
        self.page_body(object)?.intersects(viewport).then_some(object)
    }

    /// Ends the page the user is in once its tile is no longer the one selected or out of view,
    /// and tells it of the tile's changes.
    pub(super) fn follow_page(&mut self, viewport: Frame, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.selected_page(viewport).map(|object| (object.id.clone(), object.rev, body_size(object)));
        if let Some(live) = &mut self.web.live {
            match shown {
                Some((id, rev, size)) if id == live.id => {
                    if rev != live.rev {
                        live.rev = rev;
                        let _ = live.control.try_send(Control::Changed);
                    }
                    if size != live.size {
                        live.size = size;
                        let _ = live.control.try_send(Control::Size(size));
                    }
                }
                _ => self.browsers.end_local(),
            }
        } else if self.browsers.local_free()
            && let Some(id) = self.web.next.take()
            && shown.is_some_and(|(shown, ..)| shown == id)
        {
            self.open_page(window, cx);
        }
    }

    /// A press inside the selected page or video tile goes into it. Whether it opened one now.
    pub(super) fn web_press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !SUPPORTED || event.button != MouseButton::Left || event.modifiers.shift || self.space_down || self.drawer
            || self.tool != Tool::Select || self.web.live.is_some()
        {
            return false;
        }
        let at = xy(event.position);
        let viewport = self.viewport(window);
        let Some((scene, object)) = self.scene.as_ref().zip(self.selected_page(viewport)) else { return false };
        let hit = Self::object_at(
            scene, self.camera, CanvasHit::Select { shapes: false }, self.edits.preview(), at,
            self.active_group(scene).map(BoardObject::members),
        );
        let frame = self.camera.screen_frame(object.frame);
        if hit.is_none_or(|hit| hit.id != object.id)
            || !self.page_body(object).is_some_and(|body| body.contains(at))
            || (self.edit_scene().is_some() && Handle::at(frame, at).is_some())
        {
            return false;
        }
        self.open_page(window, cx)
    }

    /// Enter in the selected page or video tile.
    pub(super) fn web_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !SUPPORTED || self.selected_page(self.viewport(window)).is_none() {
            return false;
        }
        if let Some(live) = &self.web.live {
            self.browsers.type_in(live.ticket);
            return true;
        }
        self.open_page(window, cx)
    }

    /// Opens the selected tile's page for the user to use, and gives it the keyboard.
    fn open_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.availability, Availability::Live) {
            return false;
        }
        let Some((scene, link)) = self.scene.as_ref().filter(|scene| !scene.closed).zip(self.web.link.clone()) else { return false };
        let Some(object) = self.selection.single().and_then(|id| scene.object(id)) else { return false };
        if !self.browsers.local_free() {
            self.web.next = Some(object.id.clone());
            return true;
        }
        let (id, rev, size) = (object.id.clone(), object.rev, body_size(object));
        let entry = self.web.entries.entry(id.clone()).or_default();
        let memory = entry.memory;
        let (image, laid) = match &entry.still {
            Some(still) => (still.image.clone(), still.size),
            None => (self.images.snapshot(&id).cloned().unwrap_or_else(|| blank(size)), size),
        };
        let source = source(scene, &id, link, size);
        let Opening { ticket, input, sender, output, shown, finish } = self.browsers.occupy(LOCAL, object);
        self.browsers.show_local(Picture { image, size: laid, painted: channel::bounded(1).0 });
        let (control, controls) = channel::bounded(16);
        let (acts, asked) = channel::unbounded();
        self.web.absent = None;
        self.web.live = Some(Live { id: id.clone(), ticket, rev, size, control, label: Some("Loading…".into()) });
        let (engine, display) = (self.web.engine.clone(), window.scale_factor());
        let (leave, left) = channel::bounded(1);
        cx.background_executor().spawn(async move {
            // The viewer reads what became of the page once `output` closes.
            let wires = Wires { input, sender, output: output.clone(), acts, control: controls };
            let _ = leave.try_send(web_page::live(&engine, source, display, memory, wires).await);
            drop(output);
            drop(finish);
        }).detach();
        let scope = self.web.scope.clone();
        self.browsers.watch(LOCAL, shown, move |viewer, window| {
            let Some(live) = viewer.web.live.take().filter(|_| viewer.web.scope == scope) else { return };
            let entry = viewer.web.entries.entry(id.clone()).or_default();
            entry.seen = viewer.web.frame;
            match left.try_recv() {
                Ok(Ok(Some(drawn))) => viewer.web.keep(&id, live.size, None, drawn, window),
                Ok(Err(fault)) => viewer.web.fail(&id, live.rev, live.size, &fault),
                Ok(Ok(None)) | Err(_) => {}
            }
        }, window, cx);
        cx.spawn_in(window, async move |viewer, cx| {
            while let Ok(act) = asked.recv().await {
                if viewer.update_in(cx, |viewer, window, cx| viewer.web_act(ticket, act, window, cx)).is_err() {
                    return;
                }
            }
        }).detach();
        self.browsers.type_in(ticket);
        cx.notify();
        true
    }

    fn web_act(&mut self, ticket: u64, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.web.live.as_mut().filter(|live| live.ticket == ticket) else { return };
        match act {
            Act::Leave => {
                if self.browsers.typing_ticket(self.selection.single()) == Some(ticket) {
                    self.browsers.blur();
                    self.browsers.end_local();
                    cx.notify();
                }
            }
            Act::Label(label) => {
                live.label = label;
                cx.notify();
            }
            Act::Link(url) => cx.open_url(&url),
            Act::GoTo(target, reply) => {
                let _ = reply.try_send(match self.page_target(&target) {
                    Ok((id, frame)) => {
                        self.release_composer();
                        self.show_link_target(&id, frame, window);
                        self.acknowledge_selection(false, cx);
                        cx.notify();
                        Ok(json!({"id": id}))
                    }
                    Err(refusal) => Err(refusal.into()),
                });
            }
            Act::Open { path, root, line, reference, reply } => {
                let _ = reply.try_send(match self.edit_scene() {
                    Some(_) if self.edits.busy() => Err("another edit is still saving".into()),
                    Some(scene) => {
                        let epoch = scene.epoch;
                        if reference.is_some() {
                            let [x, y] = self.camera.world(center(self.viewport(window)));
                            let frame = clear_spot(Frame { x: x - 300., y: y - 190., w: 600., h: 380. }, &taken(scene));
                            let edit = self.edits.author(epoch, EditAction::CreateCode {
                                frame, path, range: Some(line..=line), reference, require_location: false,
                            });
                            self.send_edit(edit);
                        } else {
                            self.open_code_at(&path, line, Some(&root), window, cx);
                        }
                        Ok(json!({}))
                    }
                    None => Err("this board cannot be edited".into()),
                });
            }
        }
    }

    fn page_target(&self, target: &Target) -> Result<(String, Frame), &'static str> {
        let scene = self.scene.as_ref().filter(|scene| !scene.closed).ok_or("host closed this board")?;
        let object = match target {
            Target::Id(id) => scene.object(id),
            Target::Key(key) => scene.objects.iter().find(|object| object.key.as_ref() == Some(key)),
        }.ok_or("target object on this board not found")?;
        let frame = object.drawable_frame().filter(|_| !object.archived()).ok_or("target object is hidden")?;
        Ok((object.id.clone(), frame))
    }

    /// Swift's New HTML Tile: an empty page in view, selected.
    pub(super) fn new_html_tile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.edit_scene().filter(|scene| !scene.closed) else { return };
        if self.edits.busy() {
            self.edits.notice = Some("Another edit is still saving.".into());
            return cx.notify();
        }
        let [x, y] = self.camera.world(center(self.navigation_viewport(window)));
        let frame = clear_spot(Frame { x: x - 320., y: y - 253., w: 640., h: 506. }, &taken(scene));
        let (epoch, rev) = (scene.epoch, scene.revision);
        let group = self.entered_group.clone();
        let tile = PasteObject {
            source: String::new(),
            kind: "html".into(),
            frame,
            props: Map::from_iter([("html".to_owned(), EMPTY.into()), ("title".to_owned(), "HTML".into())]),
            parent: None,
            group: group.clone(),
            selected: true,
        };
        self.leave_tile(window, cx);
        let edit = BatchEdit::Paste { objects: vec![tile], notice: "Added HTML tile.".into(), group };
        let edit = self.edits.author(epoch, EditAction::Batch { rev, edit });
        self.send_edit(edit);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_still_is_drawn_sharp_but_never_too_large() {
        assert_eq!(tier([640., 480.], 0.3), 0.5);
        assert_eq!(tier([640., 480.], 1.), 1.);
        assert_eq!(tier([640., 480.], 5.), 2.);
        assert_eq!(tier([4096., 480.], 1.), 0.5);
    }
}
