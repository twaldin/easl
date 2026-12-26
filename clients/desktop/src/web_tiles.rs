//! The HTML and video tiles that this viewer runs itself: a still of each, and the one page or
//! video that the user is in, or is about to be in.

use super::board_picture::Lent;
use super::browser_tiles::{Browsers, Opening};
use super::file_open::CODE;
use super::web_engine::{DRAWN, Engine, Fault, SUPPORTED};
use super::web_message::Target;
use super::web_page::{self, Act, Control, Drawn, Left, Memory, Scroller, Source, Start, Wires};
use super::{
    Availability, BODY_ZOOM, CanvasHit, Handle, TILE_HEADER, Tool, Viewer, bodied, graph_body, image_tiles::{Art, rendered}, tile_notice::{INSTALL, NEEDS_BROWSER, Notice}, xy,
};
use easl_desktop::browser_surface::Picture;
use easl_desktop::{BatchEdit, BoardObject, EditAction, Frame, Kind, Link, PasteObject, Scene};
use crate::palette::{look, rgb};
use gpui::{Context, Div, MouseButton, MouseDownEvent, Pixels, RenderImage, ScrollEvent, SharedString, Task, Window, div, prelude::*, px};
use serde_json::{Map, Value, json};
use smol::channel::{self, Receiver, Sender};
use smol::future;
use std::{collections::HashMap, future::Future, sync::Arc, time::{Duration, Instant}};

/// The most that all stills take together, those of the boards that the user left included.
const CACHE_BYTES: usize = 64 * 1024 * 1024;
const SIDE: f64 = 2048.;
/// The tallest tile that a page's size asks for: Swift's `ObjectMeasure.maxHtmlFitHeight`.
const MAX_FIT: f64 = 4000.;
/// How long the pointer is on a page before it runs, so that it is there by the click.
const HOVER: Duration = Duration::from_millis(150);
/// How long a page goes on once the user is out of it: one that they only looked at, and one that they
/// used, whose state goes with it.
const LOOKED: Duration = Duration::from_secs(5);
const USED: Duration = Duration::from_secs(120);
/// How long a page that the user is in takes before the tile says that it loads.
const PATIENCE: Duration = Duration::from_millis(700);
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
    /// Pixels to a point that would be sharp where it shows now.
    scale: f64,
    key: Option<u64>,
    still: Option<Still>,
    label: Option<SharedString>,
    /// `label` is why it could not be drawn.
    failed: bool,
    memory: Memory,
    /// What a wheel can scroll in the page as `still` shows it.
    scrollers: Vec<Scroller>,
    seen: u64,
    /// The user left the board since `still` was drawn: it shows until it has been drawn again, as a
    /// page can show more than its tile holds.
    again: bool,
}

type Entries = HashMap<String, Entry>;

struct Job {
    id: String,
    /// What its picture may take beyond the one it replaces.
    bytes: usize,
    /// Videos are drawn one at a time: one from an SSH host is copied here first.
    video: bool,
    /// The tile's revision when the job last had to look whether it still shows that page.
    rev: u64,
    look: Sender<()>,
    /// Dropped to stop it.
    cancel: Option<Sender<()>>,
    done: Receiver<()>,
}

/// The opening of a board on a host that a page or a picture is of.
#[derive(Clone, PartialEq)]
struct Place {
    link: Link,
    board: String,
    opening: Option<String>,
    epoch: u64,
    /// The colors and fonts that the pages are drawn in.
    look: u64,
    /// Which one of the user's visits it is: an epoch counts on one connection only.
    visit: u64,
}

impl Place {
    fn is(&self, link: &Link, scene: &Scene) -> bool {
        self.epoch == scene.epoch && self.board == scene.board && self.opening == scene.opening && self.link == *link
            && self.look == look()
    }

    /// Whether the board has not been opened again since `before`, so that its revisions still count.
    fn continues(&self, before: &Place) -> bool {
        self == before
            || self.opening.is_some() && self.opening == before.opening && self.board == before.board && self.link == before.link
    }
}

struct Live {
    id: String,
    ticket: u64,
    place: Place,
    rev: u64,
    size: [f64; 2],
    zoom: f64,
    control: Sender<Control>,
    label: Option<SharedString>,
    video: bool,
    /// It is not there yet, so that it cannot take a key.
    loading: bool,
    /// Has it start, once the page before it is gone.
    start: Option<Sender<Start>>,
    /// Whether the user has clicked or typed in it, and when they were last in it or over it.
    used: bool,
    last: Instant,
    /// Looks again when it has rested long enough.
    rest: Option<Task<()>>,
}

#[derive(Clone, Debug, PartialEq)]
struct Wanted {
    id: String,
    size: [f64; 2],
    scale: f64,
    /// Its still is right as it is, but for its scale.
    sharper: bool,
}

#[derive(Default)]
pub(super) struct WebTiles {
    pub(super) link: Option<Link>,
    engine: Engine,
    /// What `entries` are of.
    place: Option<Place>,
    entries: Entries,
    /// The boards that the user left, the last one last.
    left: Vec<(Place, Entries)>,
    visits: u64,
    frame: u64,
    wanted: Vec<Wanted>,
    jobs: Vec<Job>,
    live: Option<Live>,
    /// Those before it that have not gone yet.
    ending: Vec<Live>,
    /// The page that the pointer is over, which runs if it stays there.
    hover: Option<(String, Task<()>)>,
    /// Why no page can run here.
    absent: Option<SharedString>,
    /// Pages and videos that this viewer does not draw itself.
    pub(super) pictured: HashMap<String, Lent>,
}

/// The size of a tile's body at 100%.
pub(super) fn body_size(object: &BoardObject) -> [f64; 2] {
    let body = graph_body(object.frame, 1.);
    [body.w.max(1.), body.h.max(1.)]
}

/// The most that a still of a page takes. Its sides are rounded in the page's own pixels.
fn cost([w, h]: [f64; 2], scale: f64) -> usize {
    ((w * scale + 24.) * (h * scale + 24.) * 4.) as usize
}

/// The scale to draw a page at so that it is sharp where it shows `wanted` pixels to a point,
/// without a side past [`SIDE`].
fn tier([w, h]: [f64; 2], wanted: f64) -> f64 {
    let tier = [0.25, 0.5, 1., 2.].into_iter().find(|tier| *tier >= wanted - 0.01).unwrap_or(2.);
    tier.min(SIDE / w.max(h))
}

pub(super) fn trouble(fault: &Fault) -> SharedString {
    match fault {
        Fault::NoBrowser => NEEDS_BROWSER.into(),
        Fault::Unsupported => "Snapshot unavailable".into(),
        Fault::Gone => "Page stopped".into(),
        Fault::Slow => "Page not responding".into(),
        Fault::Refused(reason) => reason.clone().into(),
    }
}

impl WebTiles {
    /// Keeps only what belongs to the board and its tiles. `live` is whether the host still answers.
    /// `open` is whether a board has a tab still.
    fn sync(&mut self, scene: Option<&Scene>, live: bool, open: impl Fn(&Place) -> bool, mut gone: impl FnMut(Arc<RenderImage>)) {
        let now = self.link.as_ref().zip(scene);
        let same = now.zip(self.place.as_ref()).is_some_and(|((link, scene), place)| place.is(link, scene));
        if !same {
            self.visits += 1;
            self.travel(now.map(|(link, scene)| Place {
                link: link.clone(), board: scene.board.clone(), opening: scene.opening.clone(), epoch: scene.epoch,
                look: look(), visit: self.visits,
            }));
        }
        self.left.retain_mut(|(place, entries)| {
            let kept = open(place);
            if !kept {
                entries.drain().filter_map(|(_, entry)| entry.still).for_each(|still| gone(still.image));
            }
            kept
        });
        if !same || !live {
            self.cancel();
        }
    }

    /// Keeps the stills of the board that the user leaves, and shows again those of the one they come to.
    fn travel(&mut self, to: Option<Place>) {
        let entries = std::mem::take(&mut self.entries);
        if let Some(from) = std::mem::replace(&mut self.place, to)
            && !entries.is_empty()
        {
            self.left.push((from, entries));
        }
        let Some(place) = &self.place else { return };
        let Some(at) = self.left.iter().position(|(left, _)| left.link == place.link && left.board == place.board) else { return };
        let (left, entries) = self.left.remove(at);
        self.entries = entries;
        let reopened = !place.continues(&left);
        for entry in self.entries.values_mut() {
            if reopened {
                // Its revisions count anew, and a tile may have another video.
                (entry.rev, entry.memory) = (0, Memory::default());
            }
            (entry.key, entry.label, entry.again) = (None, None, true);
        }
    }

    fn cancel(&mut self) {
        for job in &mut self.jobs {
            job.cancel = None;
        }
    }

    pub(super) fn begin(&mut self) {
        self.frame += 1;
        self.wanted.clear();
    }

    /// Whether this viewer draws pages and videos itself, sharp at every zoom. It asks a Mac app
    /// for snapshots only once it knows that there is no browser here.
    pub(super) fn draws(&self) -> bool {
        SUPPORTED && self.absent.is_none()
    }

    /// What this viewer shows of the tile, or None for the Mac app's snapshot. `scale` is how many
    /// pixels a point of the page covers now, and `undrawn` whether no Mac app draws it.
    pub(super) fn observe(&mut self, object: &BoardObject, scale: f64, undrawn: bool) -> Option<Art> {
        if let Some((image, label)) = self.pictured.get(&object.id) {
            return Some(Art::Local(image.clone(), label.clone()));
        }
        if !SUPPORTED || object.problem().is_some() {
            return None;
        }
        if let Some(live) = self.live.iter().chain(&self.ending).find(|live| live.id == object.id) {
            let label = live.label.clone();
            let entry = self.entries.get_mut(&object.id);
            let still = entry.and_then(|entry| {
                entry.seen = self.frame;
                entry.still.as_ref()
            });
            return Some(Art::Local(still.map(|still| still.image.clone()), label));
        }
        if !undrawn && self.entries.get(&object.id).is_none_or(|entry| entry.rev < object.rev) {
            return None;
        }
        let entry = self.entries.entry(object.id.clone()).or_default();
        let size = body_size(object);
        let scale = tier(size, scale);
        (entry.seen, entry.scale) = (self.frame, scale);
        let changed = entry.rev < object.rev || entry.size != size || entry.again;
        let stale = changed
            || entry.still.as_ref().is_some_and(|still| still.scale.is_some_and(|drawn| drawn < scale - 0.01));
        if undrawn && stale && self.absent.is_none() {
            self.wanted.push(Wanted { id: object.id.clone(), size, scale, sharper: !changed });
        }
        // Without a browser, one from before the user left the board could stay for good.
        let old = entry.again && self.absent.is_some();
        let image = entry.still.as_ref().filter(|_| !old).map(|still| still.image.clone());
        let label = if image.is_none() {
            self.absent.clone().or_else(|| entry.label.clone()).or_else(|| stale.then(|| "Loading…".into()))
        } else {
            entry.label.clone()
        };
        Some(Art::Local(image, label))
    }

    /// How many times the size of `object`'s tile its still shows.
    pub(super) fn stretch(&self, object: &BoardObject) -> f32 {
        let Some(entry) = self.entries.get(&object.id) else { return 1. };
        let Some(still) = &entry.still else { return 1. };
        super::image_tiles::stretch(still.size, entry.size.map(|side| side / object.content_zoom))
    }

    /// Whether the tile still has to be drawn as it is now.
    pub(super) fn waits(&self, id: &str) -> bool {
        self.wanted.iter().any(|wanted| wanted.id == id) || self.jobs.iter().any(|job| job.id == id)
    }

    pub(super) fn still(&self, id: &str) -> Option<&Arc<RenderImage>> {
        self.entries.get(id)?.still.as_ref().map(|still| &still.image)
    }

    /// What the still of `id` may take: all but what the others in view have.
    fn room(&self, id: &str) -> usize {
        let others = self.entries.iter().filter(|(other, entry)| *other != id && entry.seen == self.frame)
            .filter_map(|(_, entry)| entry.still.as_ref()).map(Still::bytes).sum();
        CACHE_BYTES.saturating_sub(others)
    }

    /// The next tile to draw: the topmost without a picture, else the topmost, as sharp as there is
    /// room for. If one that needs a picture has no room, it is the one in view whose still takes the
    /// most for nothing. `busy` is whether a tile has to wait.
    fn choose(&mut self, busy: impl Fn(&str) -> bool) -> Option<Wanted> {
        let drawing: usize = self.jobs.iter().map(|job| job.bytes).sum();
        let fitting = |wanted: &Wanted| {
            let room = self.room(&wanted.id).saturating_sub(drawing);
            let scale = [1., 0.5, 0.25].map(|part| wanted.scale * part).into_iter()
                .find(|scale| cost(wanted.size, *scale) <= room)?;
            let drawn = self.entries.get(&wanted.id)?.still.as_ref().and_then(|still| still.scale);
            if wanted.sharper && drawn.is_some_and(|drawn| drawn >= scale - 0.01) {
                return None;
            }
            Some(Wanted { scale, ..wanted.clone() })
        };
        let blank = |wanted: &&Wanted| self.entries.get(&wanted.id).is_none_or(|entry| entry.still.is_none());
        let topmost = self.wanted.iter().rev().filter(|wanted| !busy(&wanted.id));
        let next = topmost.clone().filter(blank).chain(topmost.filter(|wanted| !blank(wanted))).find_map(fitting);
        if next.is_some() || !self.jobs.is_empty() || self.wanted.iter().all(|wanted| wanted.sharper) {
            return next;
        }
        let (id, entry) = self.entries.iter_mut()
            .filter(|(_, entry)| entry.seen == self.frame)
            .filter(|(_, entry)| entry.still.as_ref().is_some_and(|still| still.bytes() > 2 * cost(entry.size, entry.scale)))
            .max_by_key(|(_, entry)| entry.still.as_ref().map(Still::bytes))?;
        entry.key = None;
        Some(Wanted { id: id.clone(), size: entry.size, scale: entry.scale, sharper: false })
    }

    /// How large an HTML tile `width` wide is with all of its page in view: `object.measure`, as
    /// this app draws the page.
    pub(super) fn measure(
        &self, link: Link, board: &str, props: Value, width: f64,
    ) -> impl Future<Output = Result<[f64; 2], Fault>> + Send + use<> {
        let engine = self.engine.clone();
        let source = Source {
            link, board: board.to_owned(), opening: None, root: props["root"].as_str().unwrap_or_default().to_owned(),
            id: "obj_measured".into(), size: [width - 2., 1.],
        };
        async move {
            let [_, height] = web_page::extent(&engine, source, &props).await?;
            Ok([width, (height.ceil() + TILE_HEADER + 2.).min(MAX_FIT)])
        }
    }

    pub(super) fn engine(&self) -> Engine {
        self.engine.clone()
    }

    /// Where the user last left the pages of `board`.
    pub(super) fn left(&self, link: &Link, board: &str) -> HashMap<String, Memory> {
        let entries = self.left.iter().map(|(place, entries)| (place, entries)).chain(self.place.iter().map(|place| (place, &self.entries)));
        entries.filter(|(place, _)| place.link == *link && place.board == board)
            .flat_map(|(_, entries)| entries.iter().map(|(id, entry)| (id.clone(), entry.memory)))
            .collect()
    }

    /// Draws the tiles that need it, a few at a time.
    pub(super) fn draw(&mut self, scene: &Scene, window: &mut Window, cx: &mut Context<Viewer>) {
        for job in &mut self.jobs {
            if self.entries.get(&job.id).is_none_or(|entry| entry.seen != self.frame) {
                job.cancel = None;
            }
            if let Some(object) = scene.object(&job.id).filter(|object| object.rev != job.rev) {
                job.rev = object.rev;
                let _ = job.look.try_send(());
            }
        }
        while self.jobs.len() < DRAWN && self.start(scene, window, cx) {}
    }

    /// Starts to draw one more tile, if one needs it.
    fn start(&mut self, scene: &Scene, window: &mut Window, cx: &mut Context<Viewer>) -> bool {
        let Some((link, place)) = self.link.clone().zip(self.place.clone()) else { return false };
        let is_video = |id: &str| scene.object(id).is_some_and(|object| object.kind == Kind::Video);
        let drawing: Vec<_> = self.jobs.iter().map(|job| job.id.clone()).collect();
        let video = self.jobs.iter().any(|job| job.video);
        let next = self.choose(|id| drawing.iter().any(|drawing| drawing == id) || video && is_video(id));
        let Some(Wanted { id, size, scale, .. }) = next else { return false };
        let Some(rev) = scene.object(&id).map(|object| object.rev) else { return false };
        let entry = &self.entries[&id];
        let bytes = cost(size, scale).saturating_sub(entry.still.as_ref().map_or(0, Still::bytes));
        let known = entry.key.filter(|_| {
            entry.still.as_ref().is_some_and(|still| still.scale.is_none_or(|drawn| drawn >= scale - 0.01))
        });
        let memory = entry.memory;
        let source = source(scene, &id, link, size);
        let display = window.scale_factor();
        let engine = self.engine.clone();
        let (cancel, canceled) = channel::bounded::<()>(1);
        let (finish, done) = channel::bounded::<()>(1);
        let (look, looks) = channel::bounded(1);
        let (say, said) = channel::unbounded::<SharedString>();
        self.jobs.push(Job { id: id.clone(), bytes, video: is_video(&id), rev, look, cancel: Some(cancel), done });
        let work = cx.background_executor().spawn(async move {
            let _finish = finish;
            future::or(
                async {
                    let label = |label| drop(say.try_send(label));
                    web_page::still(&engine, source, (scale, display), memory, known, looks, label).await.transpose()
                },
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
                viewer.web.jobs.retain(|job| job.id != id);
                // Another host may have a tile of that name by now.
                match drawn.filter(|_| viewer.web.place == Some(place)) {
                    Some(Ok(drawn)) => viewer.web.keep(&id, size, Some(scale), drawn, |image| drop(window.drop_image(image))),
                    Some(Err(fault)) => viewer.web.fail(&id, rev, size, &fault, |image| drop(window.drop_image(image))),
                    // Its entry may still say how far it got.
                    None => if let Some(entry) = viewer.web.entries.get_mut(&id) {
                        entry.label = None;
                    },
                }
                cx.notify();
            });
        })
        .detach();
        true
    }

    /// Keeps what was drawn, and gives up what is out of view for it. Where even that is not room
    /// enough the tile keeps what it had, and is drawn again as small as it has to be.
    fn keep(&mut self, id: &str, size: [f64; 2], scale: Option<f64>, drawn: Drawn, mut gone: impl FnMut(Arc<RenderImage>)) {
        let room = self.room(id);
        let Some(entry) = self.entries.get_mut(id) else { return };
        (entry.size, entry.memory, entry.label, entry.again) = (size, drawn.memory, drawn.label, false);
        entry.failed = false;
        (entry.rev, entry.key) = (drawn.rev, Some(drawn.key));
        let Some(image) = drawn.image else { return };
        entry.scrollers = drawn.scrollers;
        let still = Still { image, scale, size: drawn.size };
        if still.bytes() > room {
            (entry.rev, entry.key) = (0, None);
            return;
        }
        entry.seen = self.frame;
        if let Some(old) = entry.still.replace(still) {
            gone(old.image);
        }
        self.trim(gone);
    }

    /// Keeps a page as the user left it, also if they left its board with it. `scale` is that of its
    /// picture if the page opens again just like that.
    fn rest(&mut self, live: &Live, scale: Option<f64>, drawn: Drawn, mut gone: impl FnMut(Arc<RenderImage>)) {
        if self.place.as_ref().is_some_and(|place| place.continues(&live.place)) {
            self.entries.entry(live.id.clone()).or_default().seen = self.frame;
            self.keep(&live.id, live.size, scale, drawn, gone);
            if self.place.as_ref() != Some(&live.place)
                && let Some(entry) = self.entries.get_mut(&live.id)
            {
                // They left the board since, and are back already.
                (entry.key, entry.again) = (None, true);
            }
            return;
        }
        let Some((_, entries)) = self.left.iter_mut().find(|(left, _)| left.continues(&live.place)) else { return };
        let Some((entry, image)) = entries.get_mut(&live.id).zip(drawn.image) else { return };
        (entry.size, entry.memory, entry.label) = (live.size, drawn.memory, drawn.label);
        (entry.rev, entry.key, entry.scrollers) = (drawn.rev, Some(drawn.key), drawn.scrollers);
        if let Some(old) = entry.still.replace(Still { image, scale: None, size: drawn.size }) {
            gone(old.image);
        }
        self.trim(gone);
    }

    /// Frees what is over the limit: the boards that the user left first, then what is out of view.
    fn trim(&mut self, mut gone: impl FnMut(Arc<RenderImage>)) {
        let bytes = |entries: &Entries| -> usize { entries.values().filter_map(|entry| entry.still.as_ref()).map(Still::bytes).sum() };
        let mut left: usize = self.left.iter().map(|(_, entries)| bytes(entries)).sum();
        let mut bytes = bytes(&self.entries);
        for (_, entries) in &mut self.left {
            if bytes + left <= CACHE_BYTES {
                break;
            }
            for still in entries.values_mut().filter_map(|entry| entry.still.take()) {
                left -= still.bytes();
                gone(still.image);
            }
        }
        while bytes > CACHE_BYTES {
            let oldest = self.entries.values_mut()
                .filter(|entry| entry.seen != self.frame && entry.still.is_some())
                .min_by_key(|entry| entry.seen);
            let Some(entry) = oldest else { break };
            let still = entry.still.take().expect("only entries with one");
            (entry.rev, entry.key) = (0, None);
            bytes -= still.bytes();
            gone(still.image);
        }
    }

    /// Keeps the tile as it is, with what went wrong, until it changes or the user retries. A still
    /// from before the user left the board goes, as the tile may not show that any more.
    fn fail(&mut self, id: &str, rev: u64, size: [f64; 2], fault: &Fault, gone: impl FnOnce(Arc<RenderImage>)) {
        if let Some(still) = self.entries.get_mut(id).filter(|entry| entry.again).and_then(|entry| entry.still.take()) {
            gone(still.image);
        }
        if *fault == Fault::NoBrowser {
            self.absent = Some(trouble(fault));
        } else if let Some(entry) = self.entries.get_mut(id) {
            (entry.rev, entry.size, entry.key, entry.again) = (rev, size, None, false);
            (entry.label, entry.failed) = (Some(trouble(fault)), true);
        }
    }

    /// Why the tile of `object` does not show its page or its video, or still shows what that was.
    pub(super) fn notice(&self, object: &BoardObject) -> Option<Notice> {
        if self.pictured.contains_key(&object.id) || self.live.iter().chain(&self.ending).any(|live| live.id == object.id) {
            return None;
        }
        let entry = self.entries.get(&object.id)?;
        let shown = entry.still.is_some();
        let says = match &self.absent {
            Some(absent) if !shown => absent,
            _ => entry.label.as_ref().filter(|_| entry.failed && entry.rev == object.rev)?,
        };
        let about = if says == NEEDS_BROWSER { Some(INSTALL.into()) } else { object.media_path.clone().filter(|_| object.kind == Kind::Video) };
        Some(Notice::broken(says.clone()).about(about).retry().over(shown))
    }

    /// How far the page or the video of `object` got, which is on its way.
    pub(super) fn progress(&self, object: &BoardObject) -> Option<SharedString> {
        let live = self.live.iter().chain(&self.ending).find(|live| live.id == object.id);
        match live {
            Some(live) => live.label.clone(),
            None => self.entries.get(&object.id).and_then(|entry| entry.label.clone()),
        }
    }

    /// Whether the page of `ticket` is not there yet, so that it cannot take a key.
    pub(super) fn loading(&self, ticket: u64) -> bool {
        self.live.as_ref().is_some_and(|live| live.ticket == ticket && live.loading)
    }

    /// Takes the page of `ticket`, which has gone.
    fn ended(&mut self, ticket: u64) -> Option<Live> {
        if let Some(live) = self.live.take_if(|live| live.ticket == ticket) {
            return Some(live);
        }
        let at = self.ending.iter().position(|live| live.ticket == ticket)?;
        Some(self.ending.swap_remove(at))
    }

    /// Whether a turn of the wheel by `delta`, as the content moves, scrolls something at `point` of the
    /// page, in its own pixels.
    fn scrolls(&self, id: &str, point: [f64; 2], delta: [f64; 2]) -> bool {
        self.entries.get(id).is_some_and(|entry| entry.scrollers.iter().any(|scroller| scroller.takes(point, delta)))
    }

    /// Tries again what did not work.
    pub(super) fn retry(&mut self) -> bool {
        let mut retry = self.absent.take().is_some();
        for entry in self.entries.values_mut().filter(|entry| entry.label.is_some()) {
            (entry.rev, entry.label, entry.failed) = (0, None, false);
            retry = true;
        }
        retry
    }

    /// The same for one tile, and for all of them where no page can run here.
    pub(super) fn retry_tile(&mut self, id: &str) {
        if self.absent.is_some() {
            self.retry();
        } else if let Some(entry) = self.entries.get_mut(id) {
            (entry.rev, entry.label, entry.failed) = (0, None, false);
        }
    }

    /// Ends every page and the browser. Resolves once no process or file of theirs is left.
    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        self.link = None;
        self.cancel();
        let jobs: Vec<_> = self.jobs.iter().map(|job| job.done.clone()).collect();
        let engine = self.engine.stop();
        async move {
            engine.await;
            for job in jobs {
                let _ = job.recv().await;
            }
        }
    }
}

/// The color beside a page whose tile, zoomed, has not quite its shape: the page's own at its corner.
pub(super) fn beside(kind: &Kind, image: &RenderImage) -> u32 {
    let color = image.as_bytes(0).and_then(|bytes| bytes.first_chunk::<4>()).filter(|_| *kind == Kind::Html);
    color.map_or(0, |&[b, g, r, _]| u32::from_be_bytes([0, r, g, b]))
}

pub(super) fn backdrop(kind: &Kind, image: &RenderImage, body: Frame, corner: Pixels) -> Div {
    let color = beside(kind, image);
    div().absolute().left(px(body.x as f32)).top(px(body.y as f32)).w(px(body.w as f32)).h(px(body.h as f32))
        .rounded_b(corner).bg(rgb(color))
}

pub(super) fn source(scene: &Scene, id: &str, link: Link, size: [f64; 2]) -> Source {
    Source { link, board: scene.board.clone(), opening: scene.opening.clone(), root: scene.root.clone(), id: id.to_owned(), size }
}

/// A picture of nothing with the shape of a tile's body, to click on until its page draws.
fn blank([w, h]: [f64; 2]) -> Arc<RenderImage> {
    let color = crate::palette::resolve(crate::palette::TILE);
    let [r, g, b] = [16, 8, 0].map(|shift| (color >> shift) as u8);
    let side = |length: f64| ((length / 8.).round() as u32).clamp(1, 512);
    let pixels = image::RgbaImage::from_pixel(side(w), side(h), image::Rgba([b, g, r, 255]));
    Arc::new(RenderImage::new([image::Frame::new(pixels)]))
}

impl Viewer {
    pub(super) fn sync_web(&mut self, window: &mut Window) {
        let live = matches!(self.availability, Availability::Live) && self.scene.as_ref().is_some_and(|scene| !scene.closed);
        let tabs = &self.board_tabs;
        self.web.sync(self.scene.as_ref(), live, |place| tabs.holds(&place.link, &place.board), |image| drop(window.drop_image(image)));
    }

    /// Where the page of the HTML or video tile `object` shows, if there is room for it.
    fn page_body(&self, object: &BoardObject) -> Option<Frame> {
        let frame = object.drawable_frame()?;
        let frame = self.edits.preview().map_or(frame, |moved| moved.shown(object, frame));
        let frame = self.camera.screen_frame(frame);
        let zoom = self.camera.zoom();
        (rendered(&object.kind) && object.problem().is_none() && zoom >= BODY_ZOOM && bodied(frame, zoom))
            .then(|| graph_body(frame, zoom))
    }

    /// Whether the page that runs is still there for the user.
    fn runs(&self) -> bool {
        self.web.live.as_ref().is_some_and(|live| self.browsers.uses_local(live.ticket))
    }

    /// The HTML or video tile whose page is at `at`.
    fn page_at(&self, at: [f64; 2]) -> Option<&BoardObject> {
        let scene = self.scene.as_ref()?;
        let object = Self::object_at(
            scene, self.camera, CanvasHit::Select { shapes: false }, self.edits.preview(), at,
            self.active_group(scene).map(BoardObject::members),
        )?;
        self.page_body(object)?.contains(at).then_some(object)
    }

    /// Keeps the page running while the user is in it or over it, and for a while after that if its tile
    /// stays in view. Tells it of the tile's changes, and has the next one start once the last is gone.
    pub(super) fn follow_page(&mut self, viewport: Frame, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = &self.web.live else { return };
        let shown = self.scene.as_ref().and_then(|scene| scene.object(&live.id))
            .and_then(|object| Some((object, self.page_body(object)?)))
            .filter(|(_, body)| body.intersects(viewport))
            .map(|(object, body)| (object.rev, body_size(object), object.content_zoom, body.contains(xy(window.mouse_position()))));
        let selected = self.selection.single() == Some(live.id.as_str());
        let holds = self.browsers.holds_keys(live.ticket);
        let rest = live.last + if live.used { USED } else { LOOKED };
        let Some((rev, size, zoom, over)) = shown.filter(|(.., over)| {
            if live.video { selected } else { selected && holds || *over || Instant::now() < rest }
        }) else {
            return self.end_page();
        };
        if holds && !selected {
            self.browsers.blur();
        }
        let Some(live) = &mut self.web.live else { return };
        if rev != live.rev {
            live.rev = rev;
            let _ = live.control.try_send(Control::Changed);
        }
        if (size, zoom) != (live.size, live.zoom) {
            (live.size, live.zoom) = (size, zoom);
            let _ = live.control.try_send(Control::Size(size, zoom));
        }
        if selected && holds || over {
            live.last = Instant::now();
            live.rest = None;
        } else if !live.video && live.rest.is_none() {
            let rest = rest.saturating_duration_since(Instant::now());
            live.rest = Some(cx.spawn(async move |viewer, cx| {
                cx.background_executor().timer(rest).await;
                let _ = viewer.update(cx, |viewer, cx| {
                    if let Some(live) = &mut viewer.web.live {
                        live.rest = None;
                    }
                    cx.notify();
                });
            }));
        }
        self.start_page();
    }

    /// Ends the page that runs, if any does.
    fn end_page(&mut self) {
        self.browsers.end_local();
        self.web.ending.extend(self.web.live.take());
    }

    /// The user goes from the page to something else. A video stops, and so does what never came.
    pub(super) fn leave_page(&mut self) {
        if self.web.live.as_ref().is_some_and(|live| live.video || live.loading) {
            self.end_page();
        }
    }

    /// A press inside an HTML tile goes into its page, and selects the tile. So does one in a selected
    /// video. Whether it opened one now.
    pub(super) fn web_press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !SUPPORTED || event.button != MouseButton::Left || event.modifiers.shift || self.space_down || self.drawer
            || self.tool != Tool::Select
        {
            return false;
        }
        let at = xy(event.position);
        let Some(object) = self.page_at(at) else { return false };
        let selected = self.selection.single() == Some(object.id.as_str());
        if !selected && object.kind == Kind::Video
            || selected && self.edit_scene().is_some() && Handle::at(self.camera.screen_frame(object.frame), at).is_some()
        {
            return false;
        }
        let id = object.id.clone();
        if self.runs() && let Some(live) = self.web.live.as_mut().filter(|live| live.id == id) {
            live.used = true;
            return false;
        }
        self.enter_page(&id, window, cx)
    }

    /// Enter in the selected page or video tile.
    pub(super) fn web_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let viewport = self.viewport(window);
        let Some(object) = self.scene.as_ref().zip(self.selection.single()).and_then(|(scene, id)| scene.object(id)) else { return false };
        if !SUPPORTED || !self.page_body(object).is_some_and(|body| body.intersects(viewport)) {
            return false;
        }
        let id = object.id.clone();
        if self.runs() && let Some(live) = self.web.live.as_mut().filter(|live| live.id == id) {
            live.used = true;
            self.browsers.type_in(live.ticket);
            return true;
        }
        self.enter_page(&id, window, cx)
    }

    /// Runs the page of the tile `id` for the user to use, selects the tile and gives it the keyboard.
    fn enter_page(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.open_page(id, window, cx) {
            return false;
        }
        self.selection.select(id);
        let live = self.web.live.as_mut().expect("it was opened");
        live.used = true;
        let ticket = live.ticket;
        self.browsers.type_in(ticket);
        cx.spawn(async move |viewer, cx| {
            cx.background_executor().timer(PATIENCE).await;
            let _ = viewer.update(cx, |viewer, cx| {
                if let Some(live) = viewer.web.live.as_mut().filter(|live| live.ticket == ticket && live.loading && live.label.is_none()) {
                    live.label = Some("Loading…".into());
                    cx.notify();
                }
            });
        }).detach();
        true
    }

    /// Has the page at `at` run once the pointer has been over it for a moment, if `free` to. One that the
    /// user used and left keeps what it shows until they click there.
    pub(super) fn web_hover(&mut self, at: [f64; 2], free: bool, window: &mut Window, cx: &mut Context<Self>) {
        let page = if SUPPORTED && free && self.camera.zoom() <= 1. { self.page_at(at) } else { None };
        let Some(object) = page.filter(|object| object.kind == Kind::Html) else {
            self.web.hover = None;
            return;
        };
        if self.web.hover.as_ref().is_some_and(|(id, _)| *id == object.id) {
            return;
        }
        let id = object.id.clone();
        let hover = cx.spawn_in(window, {
            let id = id.clone();
            async move |viewer, cx| {
                cx.background_executor().timer(HOVER).await;
                let _ = viewer.update_in(cx, |viewer, window, cx| {
                    let as_it_opens = viewer.web.entries.get(&id)
                        .is_some_and(|entry| !entry.again && entry.still.as_ref().is_some_and(|still| still.scale.is_some()));
                    let idle = viewer.web.live.as_ref().is_none_or(|live| live.id != id && !live.used && !live.video);
                    let stays = viewer.page_at(xy(window.mouse_position())).is_some_and(|object| object.id == id);
                    if as_it_opens && idle && stays {
                        viewer.open_page(&id, window, cx);
                    }
                });
            }
        });
        self.web.hover = Some((id, hover));
    }

    /// Has a page run that a turn of the wheel scrolls, for the turn to go to it.
    pub(super) fn web_wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !SUPPORTED || self.tool == Tool::Move || self.space_down || !self.terminals.chooses_scroll(event) {
            return;
        }
        let at = xy(event.position);
        let delta = Browsers::pan_delta(event.delta, event.modifiers.shift);
        let Some(object) = self.page_at(at).filter(|object| object.kind == Kind::Html) else { return };
        let Some(body) = self.page_body(object) else { return };
        let scale = self.camera.zoom() * object.content_zoom;
        let id = object.id.clone();
        if self.web.live.as_ref().is_some_and(|live| live.id == id)
            || !self.web.scrolls(&id, [(at[0] - body.x) / scale, (at[1] - body.y) / scale], delta)
        {
            return;
        }
        // The user did not leave the page that they type in, and may type on.
        if self.web.live.as_ref().is_some_and(|live| self.browsers.holds_keys(live.ticket)) {
            self.browsers.suspend();
        }
        self.open_page(&id, window, cx);
    }

    /// Has the page of the tile `id` run in place of the one that does. Its still shows until it is there,
    /// and what the user does until then waits for it.
    fn open_page(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.availability, Availability::Live) {
            return false;
        }
        let Some((scene, link)) = self.scene.as_ref().filter(|scene| !scene.closed).zip(self.web.link.clone()) else { return false };
        let Some(object) = scene.object(id) else { return false };
        let Some(place) = self.web.place.clone().filter(|place| place.is(&link, scene)) else { return false };
        let Some(slot) = self.browsers.local_slot() else { return false };
        let (id, rev, size, zoom) = (object.id.clone(), object.rev, body_size(object), object.content_zoom);
        self.browsers.end_local();
        self.web.ending.extend(self.web.live.take());
        let entry = self.web.entries.entry(id.clone()).or_default();
        let (image, laid) = match (self.browsers.retire(&id), &entry.still) {
            (Some(last), _) => (last.image, last.size),
            (None, Some(still)) => (still.image.clone(), still.size),
            (None, None) => (self.images.snapshot(&id).cloned().unwrap_or_else(|| blank(size)), size.map(|side| side / zoom)),
        };
        let bare = entry.still.is_none();
        let source = source(scene, &id, link, size);
        let Opening { ticket, input, sender, output, shown, finish } = self.browsers.occupy(slot, object);
        self.browsers.show_early(slot, Picture { image, size: laid, painted: channel::bounded(1).0 });
        let (control, controls) = channel::bounded(16);
        let (acts, asked) = channel::unbounded();
        let (start, starts) = channel::bounded(1);
        self.web.absent = None;
        self.web.live = Some(Live {
            id: id.clone(), ticket, place, rev, size, zoom, control, label: bare.then(|| "Loading…".into()),
            video: object.kind == Kind::Video, loading: true, start: Some(start), used: false, last: Instant::now(), rest: None,
        });
        let (engine, display) = (self.web.engine.clone(), window.scale_factor());
        let (leave, left) = channel::bounded(1);
        cx.background_executor().spawn(async move {
            // The viewer reads what became of the page once `output` closes.
            let wires = Wires { input, sender, output: output.clone(), acts, control: controls };
            let _ = leave.try_send(web_page::live(&engine, source, display, starts, wires).await);
            drop(output);
            drop(finish);
        }).detach();
        self.browsers.watch(slot, shown, move |viewer, window| {
            let Some(live) = viewer.web.ended(ticket) else { return };
            let here = viewer.web.place.as_ref() == Some(&live.place);
            match left.try_recv() {
                Ok(Ok(Left::Page { drawn, as_new })) => {
                    let scale = as_new.then_some(f64::from(display));
                    viewer.web.rest(&live, scale, drawn, |image| drop(window.drop_image(image)));
                }
                _ if !here => {}
                Ok(Ok(Left::Changed(memory))) => {
                    let entry = viewer.web.entries.entry(id.clone()).or_default();
                    (entry.seen, entry.memory) = (viewer.web.frame, memory);
                    viewer.edits.notice = Some("Page changed.".into());
                }
                Ok(Err(fault)) => viewer.web.fail(&id, live.rev, live.size, &fault, |image| drop(window.drop_image(image))),
                Ok(Ok(Left::Unseen)) | Err(_) => {}
            }
        }, window, cx);
        cx.spawn_in(window, async move |viewer, cx| {
            while let Ok(act) = asked.recv().await {
                if viewer.update_in(cx, |viewer, window, cx| viewer.web_act(ticket, act, window, cx)).is_err() {
                    return;
                }
            }
        }).detach();
        // The pointer may be on it already, and a page hears of that only when it moves.
        self.browser_point(ticket, window);
        self.start_page();
        cx.notify();
        true
    }

    /// Has the page start, once those before it are gone: there is one at a time.
    fn start_page(&mut self) {
        let Some(live) = self.web.live.as_mut().filter(|live| self.browsers.local_alone(live.ticket)) else { return };
        let Some(start) = live.start.take() else { return };
        let entry = self.web.entries.entry(live.id.clone()).or_default();
        let still = entry.still.as_ref();
        let _ = start.try_send(Start {
            memory: entry.memory,
            // A page that was used is not what opens again.
            known: entry.key.filter(|_| still.is_some_and(|still| still.scale.is_some())),
            shown: still.map(|still| still.image.clone()),
        });
    }

    fn web_act(&mut self, ticket: u64, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        // What the page asked for before the user left it is dropped, and answered as cancelled.
        let here = |live: &&mut Live| {
            live.ticket == ticket && self.browsers.uses_local(ticket)
                && (matches!(act, Act::Label(_)) || self.selection.single() == Some(&live.id))
                && self.web.link.as_ref().zip(self.scene.as_ref()).is_some_and(|(link, scene)| live.place.is(link, scene))
        };
        let Some(live) = self.web.live.as_mut().filter(here) else { return };
        match act {
            Act::Leave => {
                if self.browsers.typing_ticket(self.selection.single()) == Some(ticket) {
                    self.browsers.blur();
                    self.leave_page();
                    cx.notify();
                }
            }
            Act::Label(label) => {
                live.loading = label.is_some();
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
                            let frame = self.new_tile_frame(CODE, window);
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
        let frame = self.new_tile_frame([640., 506.], window);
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

    fn drawn(side: u32, key: u64) -> Drawn {
        let image = Arc::new(RenderImage::new([image::Frame::new(image::RgbaImage::new(side, side))]));
        Drawn { rev: 1, key, image: Some(image), size: [1., 1.], label: None, memory: Memory::default(), scrollers: Vec::new() }
    }

    fn live(ticket: u64, place: Place, size: [f64; 2]) -> Live {
        Live {
            id: "obj_page".into(), ticket, place, rev: 1, size, zoom: 1., control: channel::bounded(1).0, label: Some("Loading…".into()),
            video: false, loading: true, start: None, used: true, last: Instant::now(), rest: None,
        }
    }

    fn held_in(entries: &Entries) -> usize {
        entries.values().filter_map(|entry| entry.still.as_ref()).map(Still::bytes).sum()
    }

    fn held(tiles: &WebTiles) -> usize {
        held_in(&tiles.entries)
    }

    /// Five large pages, each entered and left, whose last pictures take 16 MB each.
    #[test]
    fn pictures_of_pages_that_were_left_stay_within_the_cache() {
        let (mut tiles, mut gone) = (WebTiles::default(), 0);
        for (at, id) in ["a", "b", "c", "d", "e", "f"].into_iter().enumerate() {
            tiles.begin();
            tiles.entries.entry(id.into()).or_default().seen = tiles.frame;
            tiles.keep(id, [2048.; 2], None, drawn(2048, at as u64), |_| gone += 1);
            assert!(held(&tiles) <= CACHE_BYTES);
        }
        assert_eq!(gone, 2);
        assert!(tiles.entries["a"].still.is_none() && tiles.entries["f"].still.is_some(), "not the oldest went");
        assert_eq!((tiles.entries["a"].rev, tiles.entries["a"].key), (0, None), "it would never be drawn again");
        // One picture in place of another is not counted twice.
        tiles.keep("f", [2048.; 2], None, drawn(2048, 9), |_| gone += 1);
        assert_eq!((gone, held(&tiles)), (3, CACHE_BYTES));
    }

    #[cfg(unix)]
    fn link() -> Link {
        Link::Relay(easl_desktop::Relay::command("ssh host").unwrap())
    }

    /// Goes to `board` in `opening`, and whether its page shows a picture there, and is still to be
    /// drawn. Where [`SUPPORTED`] is not set, no page ever is.
    #[cfg(unix)]
    fn visit(tiles: &mut WebTiles, board: &str, opening: &str) -> (bool, bool) {
        let scene = json!({"board": board, "root": "/", "revision": 1, "opening": opening, "objects": [{"id": "obj_page",
            "type": "html", "z": 1, "rev": 1, "frame": {"x": 0, "y": 0, "w": 400, "h": 300}, "props": {"html": "<p>Hi"}}]});
        let scene = Scene::from_snapshot(serde_json::from_str(&scene.to_string()).unwrap());
        tiles.link = Some(link());
        tiles.sync(Some(&scene), true, |_| true, |_| panic!("a picture went"));
        tiles.begin();
        let art = tiles.observe(scene.object("obj_page").unwrap(), 1., true);
        (matches!(art, Some(Art::Local(Some(_), _))), !tiles.wanted.is_empty())
    }

    #[cfg(unix)]
    #[test]
    fn a_board_that_the_user_comes_back_to_shows_its_pages_until_they_are_drawn_again() {
        let body = graph_body(Frame { x: 0., y: 0., w: 400., h: 300. }, 1.);
        let size = [body.w, body.h];
        let mut tiles = WebTiles::default();
        let draw = |tiles: &mut WebTiles, scale| tiles.keep("obj_page", size, scale, drawn(64, 1), |_| ());
        assert_eq!(visit(&mut tiles, "a", "one"), (false, true));
        draw(&mut tiles, Some(1.));
        assert_eq!(visit(&mut tiles, "a", "one"), (true, false));

        assert_eq!(visit(&mut tiles, "b", "two"), (false, true), "the page of another board");
        assert_eq!(visit(&mut tiles, "a", "one"), (true, true));
        draw(&mut tiles, Some(1.));
        assert_eq!(visit(&mut tiles, "a", "one"), (true, false), "it is drawn over and over");
        tiles.entries.get_mut("obj_page").unwrap().memory.time = Some((1, 90.));
        assert_eq!(visit(&mut tiles, "a", "three"), (true, true), "the board was opened again");
        assert_eq!(tiles.entries["obj_page"].memory, Memory::default(), "another video starts where the last one was");

        // So does one that the user was in, as they left it, and then where they were in it. If they left
        // the board from it, its last picture can come before they are back or after.
        draw(&mut tiles, None);
        assert_eq!(visit(&mut tiles, "a", "three"), (true, false));
        visit(&mut tiles, "b", "two");
        assert_eq!(visit(&mut tiles, "a", "three"), (true, true));
        let enter = |tiles: &mut WebTiles| tiles.live = Some(live(1, tiles.place.clone().unwrap(), size));
        let rest = |tiles: &mut WebTiles, time| {
            let live = tiles.live.take().unwrap();
            tiles.rest(&live, None, Drawn { memory: Memory { scroll: 0., time: Some((1, time)) }, ..drawn(64, 1) }, |_| ());
        };
        enter(&mut tiles);
        visit(&mut tiles, "b", "two");
        rest(&mut tiles, 1.);
        assert_eq!(visit(&mut tiles, "a", "three"), (true, true));
        assert_eq!(tiles.entries["obj_page"].memory.time, Some((1, 1.)));
        enter(&mut tiles);
        visit(&mut tiles, "b", "two");
        assert_eq!(visit(&mut tiles, "a", "three"), (true, false), "it is drawn while its last picture is still to come");
        rest(&mut tiles, 2.);
        assert_eq!(visit(&mut tiles, "a", "three"), (true, true));
        assert_eq!(tiles.entries["obj_page"].memory.time, Some((1, 2.)));

        // If it cannot be drawn again, what it was does not stay. A still of this visit does.
        let mut gone = 0;
        let mut fail = |tiles: &mut WebTiles| tiles.fail("obj_page", 1, size, &Fault::Refused("Video not found".into()), |_| gone += 1);
        fail(&mut tiles);
        assert_eq!(visit(&mut tiles, "a", "three"), (false, false));
        draw(&mut tiles, Some(1.));
        fail(&mut tiles);
        assert_eq!((visit(&mut tiles, "a", "three"), gone), ((true, false), 1));

        // Nor does any without a browser to draw it again.
        visit(&mut tiles, "b", "two");
        tiles.absent = Some("Needs Chrome".into());
        assert_eq!(visit(&mut tiles, "a", "three"), (false, false));
        assert!(tiles.retry());
        assert_eq!(visit(&mut tiles, "a", "three"), (true, true));

        // Without its tab a board's pictures go.
        visit(&mut tiles, "b", "two");
        let mut gone = 0;
        tiles.sync(None, true, |place| place.board != "a", |_| gone += 1);
        assert_eq!((gone, tiles.left.len()), (1, 1));
    }

    #[cfg(unix)]
    #[test]
    fn pictures_of_boards_that_were_left_make_room_first() {
        let (mut tiles, mut gone) = (WebTiles::default(), 0);
        for board in ["a", "b", "c", "d", "e", "f"] {
            visit(&mut tiles, board, "one");
            let memory = Memory { scroll: 7., time: None };
            tiles.keep("obj_page", [2048.; 2], Some(1.), Drawn { memory, ..drawn(2048, 1) }, |_| gone += 1);
        }
        assert_eq!(gone, 2);
        let left = |tiles: &WebTiles| -> Vec<String> {
            tiles.left.iter().filter(|(_, entries)| held_in(entries) > 0).map(|(place, _)| place.board.clone()).collect()
        };
        assert_eq!(left(&tiles), ["c", "d", "e"]);

        // The last picture of a page that the user left with its board counts too.
        let size = [2048.; 2];
        let live = live(1, tiles.left[4].0.clone(), size);
        tiles.rest(&live, None, drawn(2100, 2), |_| gone += 1);
        assert_eq!((gone, left(&tiles)), (4, vec!["d".into(), "e".into()]));
        // Where the user was in a page takes no room.
        assert_eq!((visit(&mut tiles, "a", "one"), tiles.entries["obj_page"].memory.scroll), ((false, true), 7.));
    }

    #[test]
    fn a_tile_without_room_is_drawn_smaller_and_makes_what_is_too_sharp_smaller() {
        let mut tiles = WebTiles::default();
        tiles.begin();
        let entry = |scale: f64| Entry { size: [1024.; 2], scale, seen: 1, ..Entry::default() };
        for id in ["a", "b", "c"] {
            tiles.entries.insert(id.into(), entry(2.));
            tiles.keep(id, [1024.; 2], Some(2.), drawn(2048, 1), |_| panic!("a picture in view went"));
        }
        let blank = Wanted { id: "new".into(), size: [1024.; 2], scale: 2., sharper: false };
        tiles.entries.insert("new".into(), entry(2.));
        tiles.wanted.push(blank.clone());
        let next = tiles.choose(|_| false).unwrap();
        assert_eq!((&*next.id, next.scale), ("new", 1.));
        tiles.keep("new", next.size, Some(next.scale), drawn(1024, 1), |_| panic!("a picture in view went"));
        // It stays wanted at its full scale, for which there is still no room.
        tiles.wanted = vec![Wanted { sharper: true, ..blank.clone() }];
        assert_eq!(tiles.choose(|_| false), None, "it is drawn over and over");

        // The user zooms out: four pictures are sharper than they show, and there is no room for a fifth.
        tiles.keep("new", [1024.; 2], None, drawn(2300, 2), |_| ());
        assert!(tiles.entries["new"].still.as_ref().unwrap().scale == Some(1.) && tiles.entries["new"].rev == 0, "an image that does not fit");
        for id in ["a", "b", "c"] {
            tiles.entries.get_mut(id).unwrap().still.as_mut().unwrap().image = drawn(2300, 1).image.unwrap();
        }
        for entry in tiles.entries.values_mut() {
            entry.scale = 0.25;
        }
        tiles.entries.insert("last".into(), entry(2.));
        tiles.wanted = vec![Wanted { id: "last".into(), ..blank }];
        let next = tiles.choose(|_| false).unwrap();
        assert!(next.id != "new" && next.id != "last" && next.scale == 0.25, "{next:?}");
        assert_eq!(tiles.entries[&next.id].key, None, "it would be kept as it is");
    }

    #[test]
    fn pages_drawn_at_once_share_the_room_and_wait_for_one_that_is_drawn() {
        let mut tiles = WebTiles::default();
        tiles.begin();
        for id in ["a", "b", "c"] {
            tiles.entries.insert(id.into(), Entry { size: [2048.; 2], scale: 1., seen: 1, ..Entry::default() });
            tiles.wanted.push(Wanted { id: id.into(), size: [2048.; 2], scale: 1., sharper: false });
        }
        let job = |id: &str, bytes| Job {
            id: id.into(), bytes, video: false, rev: 1, look: channel::bounded(1).0, cancel: None, done: channel::bounded(1).1,
        };
        assert_eq!(tiles.choose(|_| false).unwrap().id, "c");
        tiles.jobs.push(job("c", 40 << 20));
        let next = tiles.choose(|id| id == "c").unwrap();
        assert_eq!((&*next.id, next.scale), ("b", 1.));
        tiles.jobs.push(job("b", 17 << 20));
        let next = tiles.choose(|id| id != "a").unwrap();
        assert_eq!((&*next.id, next.scale), ("a", 0.5), "all three at full size do not fit");
        assert_eq!(tiles.choose(|_| true), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_still_looks_at_its_tile_again_once_for_each_change() {
        use super::super::browser_tiles::tests::with_page;
        with_page(|cx, handle, _events| {
            handle.update(cx, |viewer, window, cx| {
                let ((cancel, _canceled), (_finish, done), (look, looks)) = (channel::bounded(1), channel::bounded(1), channel::bounded(1));
                viewer.web.begin();
                viewer.web.entries.insert("obj_page".into(), Entry { seen: viewer.web.frame, ..Entry::default() });
                viewer.web.jobs = vec![Job { id: "obj_page".into(), bytes: 0, video: false, rev: 1, look, cancel: Some(cancel), done }];
                let scene = viewer.scene.as_mut().unwrap();
                for (rev, asks) in [(1, false), (2, true), (2, false), (3, true)] {
                    scene.objects.iter_mut().find(|object| object.id == "obj_page").unwrap().rev = rev;
                    viewer.web.draw(scene, window, cx);
                    assert_eq!(looks.try_recv().is_ok(), asks, "at revision {rev}");
                }
                assert!(viewer.web.jobs[0].cancel.is_some(), "a tile that only moved is never drawn");
            }).unwrap();
        });
    }

    /// What a page asked for reaches the viewer only while its user is still in it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_page_acts_only_on_the_opening_of_the_board_that_it_is_in() {
        use super::super::browser_tiles::{LOCAL, tests::with_page};
        with_page(|cx, handle, _events| {
            handle.update(cx, |viewer, window, cx| {
                let link = Link::Socket("/nonexistent/easl.sock".into());
                viewer.web.link = Some(link.clone());
                let enter = |viewer: &mut Viewer, window: &mut Window| {
                    viewer.browsers.end_local();
                    viewer.scene.as_mut().unwrap().opening = Some("o1".into());
                    viewer.selection.select("obj_page");
                    viewer.sync_web(window);
                    let opening = viewer.browsers.occupy(LOCAL, viewer.scene.as_ref().unwrap().object("obj_page").unwrap());
                    viewer.web.live = Some(live(opening.ticket, viewer.web.place.clone().unwrap(), [1.; 2]));
                    opening
                };
                type Change = (&'static str, fn(&mut Viewer));
                let changes: [Change; 5] = [
                    ("nothing", |_| {}),
                    ("the user left it", |viewer| viewer.browsers.end_local()),
                    ("another tile is selected", |viewer| viewer.selection.clear()),
                    ("the board was opened again", |viewer| viewer.scene.as_mut().unwrap().opening = Some("o2".into())),
                    ("another host has a board like it", |viewer| viewer.web.link = Some(Link::Socket("/other.sock".into()))),
                ];
                for (change, apply) in changes {
                    let opening = enter(viewer, window);
                    apply(viewer);
                    let (reply, answer) = channel::bounded(1);
                    viewer.web_act(opening.ticket, Act::GoTo(Target::Id("obj_none".into()), reply), window, cx);
                    assert_eq!(answer.try_recv().is_ok(), change == "nothing", "{change}");
                    // A page that runs before the user is in it still tells that it is there.
                    viewer.web_act(opening.ticket, Act::Label(None), window, cx);
                    assert_eq!(!viewer.web.live.as_ref().unwrap().loading, ["nothing", "another tile is selected"].contains(&change), "{change}");
                    viewer.web.link = Some(link.clone());
                }
            }).unwrap();
        });
    }
}
