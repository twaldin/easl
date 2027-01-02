//! The HTML and video tiles that this viewer runs itself: a still of each, the pages that the user is
//! in or can go to next, and the one video that plays.

use super::board_picture::Lent;
use super::board_tabs::BoardKey;
use super::browser_tiles::{Browsers, Opening};
use super::file_open::CODE;
use super::web_engine::{DRAWN, Engine, Fault};
use super::web_message::Target;
use super::web_page::{self, Act, Control, Drawn, Left, Memory, Scroller, Source, Start, Wires};
use super::web_pictures::{Kept, Store, Taken};
use super::{
    Availability, BODY_ZOOM, CanvasHit, Handle, TILE_HEADER, Tool, Viewer, bodied, center, graph_body, image_tiles::{Art, rendered}, nav_history,
    tile_notice::{INSTALL, NEEDS_BROWSER, Notice}, xy,
};
use easl_desktop::browser_surface::Picture;
use easl_desktop::{BatchEdit, BoardObject, Camera, EditAction, Frame, Kind, Link, PasteObject, Scene};
use crate::palette::{look, rgb};
use gpui::{Context, Div, MouseButton, MouseDownEvent, Pixels, RenderImage, ScrollEvent, SharedString, Task, Window, div, prelude::*, px};
use serde_json::{Map, Value, json};
use smol::channel::{self, Receiver, Sender};
use smol::future;
use std::{collections::HashMap, future::Future, sync::Arc, time::{Duration, Instant}};

/// The most that all stills take together, those of the boards that the user left included.
const CACHE_BYTES: usize = if cfg!(test) { 64 * 1024 * 1024 } else { 128 * 1024 * 1024 };
const SIDE: f64 = 2048.;
/// The tallest tile that a page's size asks for: Swift's `ObjectMeasure.maxHtmlFitHeight`.
const MAX_FIT: f64 = 4000.;
/// How long the pointer is on a page before it runs, so that it is there by the click.
const HOVER: Duration = Duration::from_millis(60);
/// Pages that run at once, so that the user can scroll and click there with no wait. Each is a process
/// of the browser, of some 25 MB.
const PAGES: usize = 8;
/// Of those, how many are on their way at once in an overview, once the likeliest one is there.
const COMING: usize = 4;
/// How many are read at once, to know which of them have something to act on.
const READ: usize = 8;
/// How long the view rests before the pages in it run.
const REST: Duration = Duration::from_millis(70);
/// How long it rests before what can wait starts, so that the first click after a zoom has the machine to itself.
const CALM: Duration = Duration::from_secs(1);
/// How long a page goes on out of view: one that the user only looked at, as in the Mac app, and one
/// that they used, whose state goes with it.
const LOOKED: Duration = Duration::from_secs(30);
const USED: Duration = Duration::from_secs(120);
/// How long a page that the user is in takes before the tile says that it loads, and how long a board
/// is open before the tiles say so that show what they looked like before.
const PATIENCE: Duration = Duration::from_millis(700);
const QUIET: Duration = Duration::from_secs(3);
/// How often a page is drawn anew that was not done in time, and how long after the first time. Each
/// further time comes after twice as long. One that has something to show gets less.
const TRIES: u32 = 5;
const TRIES_SHOWN: u32 = 1;
const PAUSE: Duration = Duration::from_secs(2);
/// How long after a page was drawn it is drawn again if it can change by itself. Each further time comes after
/// twice as long until it looks otherwise, up to `RENEW_LEAST`, and all of them take one part in `RENEW_SHARE`
/// of the time at most.
const RENEW: Duration = Duration::from_secs(60);
const RENEW_LEAST: Duration = Duration::from_secs(16 * 60);
const RENEW_SHARE: u32 = 20;
/// How long the board rests before that.
const RENEW_REST: Duration = Duration::from_secs(5);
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
    /// `still` is of a page that was not done in time. It does not run until someone uses it: one that waits
    /// for ever keeps the browser busy for as long as it is there.
    half: bool,
    /// How often it was not done in time, and when it is drawn again.
    tries: u32,
    rests: Option<Instant>,
    memory: Memory,
    /// What a wheel can scroll in the page as `still` shows it. None: nobody asked the page.
    scrollers: Option<Vec<Scroller>>,
    /// Whether there is nothing in the page to act on, so that `still` does for it until someone clicks or scrolls
    /// there. None: nobody read it.
    plain: Option<bool>,
    seen: u64,
    /// The user left the board since `still` was drawn: it shows until it has been drawn again, as a
    /// page can show more than its tile holds.
    again: bool,
    /// When a page that can change by itself is drawn again, and how long that is after the last time.
    renews: Option<(Instant, Duration)>,
    /// The last frame with its tile in view, also one that shows only a small picture of it.
    passed: u64,
}

impl Entry {
    /// Whether `still` is as sharp as it can be seen, though the page may look otherwise by now.
    fn does(&self) -> bool {
        self.still.as_ref().is_some_and(|still| still.scale.is_none_or(|scale| scale >= self.scale - 0.01))
    }

    /// Has it wait for its next try, unless it had them all.
    fn rests(&mut self, most: u32) -> bool {
        let again = self.tries < most;
        (self.tries, self.rests) = if again { (self.tries + 1, Some(Instant::now() + PAUSE * (1 << self.tries))) } else { (0, None) };
        again
    }
}

type Entries = HashMap<String, Entry>;

struct Job {
    id: String,
    /// What its picture may take beyond the one it replaces.
    bytes: usize,
    /// Videos are drawn one at a time: one from an SSH host is copied here first.
    video: bool,
    /// Its tile was out of view as it began.
    ahead: bool,
    /// The still that it renews, which is right for all that is known.
    renews: Option<Arc<RenderImage>>,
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
    /// What the pictures of the board are kept under.
    kept: u64,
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
            || self.board == before.board && self.link == before.link
                && (self.epoch == before.epoch && self.opening == before.opening
                    || self.opening.is_some() && self.opening == before.opening)
    }
}

struct Live {
    id: String,
    ticket: u64,
    place: Place,
    rev: u64,
    size: [f64; 2],
    zoom: f64,
    density: f64,
    control: Sender<Control>,
    label: Option<SharedString>,
    video: bool,
    /// It is not there yet, so that it cannot take a key.
    loading: bool,
    /// Whether the page goes on by itself. None until its first live frame.
    runs: Option<bool>,
    /// Has it start, once the last page of its tile is gone.
    start: Option<Sender<Start>>,
    /// Whether the user has clicked or typed in it.
    used: bool,
    /// Whether an editable field or modal dialog in the page holds keyboard focus.
    input_focused: bool,
    /// Whether the pointer rested on it since the view last moved. Another one ends for it then.
    pointed: bool,
    /// Whether it is in view, when it was last, and what looks again when it has been away for too long.
    shown: bool,
    last: Instant,
    rest: Option<Task<()>>,
}

impl Live {
    /// Whether the browser still has work to do before the tile shows it.
    fn comes(&self) -> bool {
        self.shown && self.runs.is_none()
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Wanted {
    id: String,
    size: [f64; 2],
    scale: f64,
    /// Its still is right as it is, but for its scale.
    sharper: bool,
    /// How far it is from the middle of the view.
    away: f64,
}

#[derive(Default)]
pub(super) struct WebTiles {
    pub(super) link: Option<Link>,
    engine: Engine,
    /// What `entries` are of, and since when.
    place: Option<Place>,
    since: Option<Instant>,
    /// When a tile that rests is drawn again, and what waits for it.
    wakes: Option<(Instant, Task<()>)>,
    entries: Entries,
    /// The boards that the user left, the last one last.
    left: Vec<(Place, Entries)>,
    /// Has the stills of the last time that the app ran, and those of the board that is about to open.
    pub(super) store: Store,
    early: Option<(u64, Vec<(String, Kept)>)>,
    visits: u64,
    frame: u64,
    /// The middle of the view, on the board, and how many pixels a point of it covers.
    middle: [f64; 2],
    sharp: f64,
    wanted: Vec<Wanted>,
    /// The revision of the board at which every tile out of view had a picture too.
    drawn_ahead: Option<u64>,
    jobs: Vec<Job>,
    /// The pages that run, and the video that plays.
    live: Vec<Live>,
    /// Those before them that have not gone yet.
    ending: Vec<Live>,
    /// Where the view is, and what waits for it to rest there. None: it does. And when it last moved.
    view: ([f64; 2], f64),
    /// The pages that run in the overview, the likeliest first.
    next: Vec<String>,
    /// The board, viewport, and selection that they are for, once they all run, and what looks again once the
    /// pointer rests.
    overview: Option<(u64, Frame, Option<Frame>)>,
    nearing: Option<Task<()>>,
    /// Something waits for the view to be `calm`.
    put_off: bool,
    /// Reads which of the pages in the overview have something to act on.
    reading: Option<Task<()>>,
    resting: Option<Task<()>>,
    moved: Option<Instant>,
    /// The page whose tile the pointer is over, and what waits for it to rest there. None: it does, so that the
    /// page runs as soon as it can.
    hover: Option<(String, Option<Task<()>>)>,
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

fn still_scale(object: &BoardObject, size: [f64; 2], scale: f64, display: f32) -> f64 {
    // Keep HTML readable at the next zoom without running all of its pages.
    tier(size, if object.kind == Kind::Html { scale.max(f64::from(display)) } else { scale })
}

pub(super) fn trouble(fault: &Fault) -> SharedString {
    match fault {
        Fault::NoBrowser => NEEDS_BROWSER.into(),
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
                link: link.clone(), board: scene.board.clone(), kept: BoardKey::new(link.clone(), scene.board.clone()).viewport_id(),
                opening: scene.opening.clone(), epoch: scene.epoch, look: look(), visit: self.visits,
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
        let same_board = self.place.as_ref().zip(to.as_ref()).is_some_and(|(from, to)| {
            from.epoch == to.epoch && from.board == to.board && from.opening == to.opening && from.link == to.link
        });
        let entries = std::mem::take(&mut self.entries);
        if let Some(from) = std::mem::replace(&mut self.place, to)
            && !entries.is_empty()
        {
            self.left.push((from, entries));
        }
        (self.drawn_ahead, self.since) = (None, Some(Instant::now()));
        if same_board {
            (self.overview, self.resting, self.reading) = (None, None, None);
        } else {
            (self.view, self.overview, self.resting, self.reading) = (Default::default(), None, None, None);
        }
        let Some(place) = &self.place else { return };
        if let Some(at) = self.left.iter().position(|(left, _)| left.link == place.link && left.board == place.board) {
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
        if let Some((board, pictures)) = self.early.take() && board == place.kept {
            self.show_again(pictures);
        }
    }

    /// What the pictures of the board are kept under.
    pub(super) fn board(&self) -> Option<u64> {
        self.place.as_ref().map(|place| place.kept)
    }

    /// The tiles of `board` that have a still, if the user left it.
    pub(super) fn pictures_of(&self, board: u64) -> impl Iterator<Item = &str> {
        self.left.iter().filter(move |(place, _)| place.kept == board)
            .flat_map(|(_, entries)| entries.iter().filter(|(_, entry)| entry.still.is_some()).map(|(id, _)| id.as_str()))
    }

    /// Shows the `pictures` that were kept of `board`, or has them ready for when it opens.
    pub(super) fn restore(&mut self, board: u64, pictures: Vec<(String, Kept)>, window: &mut Window) {
        if self.board() == Some(board) {
            self.show_again(pictures);
            self.trim(|image| drop(window.drop_image(image)));
        } else {
            self.early = Some((board, pictures));
        }
    }

    /// Shows `pictures` in the tiles that have none, until their pages draw.
    fn show_again(&mut self, pictures: Vec<(String, Kept)>) {
        for (id, Kept { image, taken }) in pictures {
            let entry = self.entries.entry(id).or_default();
            if entry.still.is_none() {
                entry.still = Some(Still { image, scale: taken.scale, size: taken.size });
                (entry.rev, entry.key, entry.size, entry.again) = (0, None, taken.body, true);
            }
        }
    }

    /// Keeps the still of `id` for the next time that the board `kept` opens.
    fn put(&self, kept: u64, id: &str, entry: &Entry) {
        if let Some(Still { image, scale, size }) = &entry.still {
            let taken = Taken { browser: false, size: *size, body: entry.size, scale: *scale };
            self.store.put(kept, id, Kept { image: image.clone(), taken });
        }
    }

    fn cancel(&mut self) {
        for job in &mut self.jobs {
            job.cancel = None;
        }
    }

    /// Begins a frame, which has `middle` of the board in its middle.
    pub(super) fn begin(&mut self, middle: [f64; 2]) {
        self.frame += 1;
        self.middle = middle;
        self.wanted.clear();
    }

    fn away(&self, frame: Frame) -> f64 {
        (frame.x + frame.w / 2. - self.middle[0]).hypot(frame.y + frame.h / 2. - self.middle[1])
    }

    /// Whether this viewer draws pages and videos itself, sharp at every zoom. It asks a Mac app
    /// for snapshots only once it knows that there is no browser here.
    pub(super) fn draws(&self) -> bool {
        self.absent.is_none()
    }

    /// What this viewer shows of the tile, or None for the Mac app's snapshot. `scale` is the density
    /// it shows at, `display` the density at 100%, and `undrawn` whether no Mac app draws it.
    pub(super) fn observe(&mut self, object: &BoardObject, scale: f64, display: f32, undrawn: bool) -> Option<Art> {
        if let Some((image, label)) = self.pictured.get(&object.id) {
            return Some(Art::Local(image.clone(), label.clone()));
        }
        if object.problem().is_some() {
            return None;
        }
        if let Some(live) = self.live.iter().chain(&self.ending).find(|live| live.id == object.id) {
            let label = live.label.clone();
            let entry = self.entries.get_mut(&object.id);
            let still = entry.and_then(|entry| {
                entry.seen = self.frame;
                entry.still.as_ref()
            });
            let image = still.map(|still| still.image.clone());
            // One that ran before its tile had a picture still needs one for when it does not run, after the others.
            if undrawn && image.is_none() && live.runs.is_some() && self.can_prepare(object) {
                let (size, away) = (body_size(object), self.away(object.frame));
                self.wanted.push(Wanted { id: object.id.clone(), size, scale: still_scale(object, size, scale, display), sharper: true, away });
            }
            return Some(Art::Local(image, label));
        }
        if !undrawn && self.entries.get(&object.id).is_none_or(|entry| entry.rev < object.rev) {
            return None;
        }
        self.sharp = scale;
        let away = self.away(object.frame);
        let entry = self.entries.entry(object.id.clone()).or_default();
        let size = body_size(object);
        let scale = still_scale(object, size, scale, display);
        (entry.seen, entry.scale) = (self.frame, scale);
        let changed = entry.rev < object.rev || entry.size != size || entry.again;
        let stale = changed
            || entry.still.as_ref().is_some_and(|still| still.scale.is_some_and(|drawn| drawn < scale - 0.01));
        let rests = entry.rests.is_some_and(|until| Instant::now() < until);
        if undrawn && stale && (!entry.failed || changed) && !rests && self.absent.is_none() {
            self.wanted.push(Wanted { id: object.id.clone(), size, scale, sharper: !changed, away });
        }
        let image = entry.still.as_ref().map(|still| still.image.clone());
        // An old picture stays until there is another, and the tile says why there is none.
        let label = self.absent.clone().filter(|_| image.is_none() || entry.again)
            .or_else(|| entry.label.clone())
            .or_else(|| {
                let old = (entry.rev == 0 || entry.tries > 0) && self.since.is_some_and(|since| since.elapsed() > QUIET);
                (stale && (image.is_none() || old)).then(|| "Loading…".into())
            });
        Some(Art::Local(image, label))
    }

    /// Keep visible overview previews in the cache at the density the canvas needs.
    pub(super) fn passes(&mut self, object: &BoardObject, overview: Option<f64>) {
        if let Some(density) = overview
            && self.draws()
        {
            match object.kind {
                Kind::Html => {
                    let size = body_size(object);
                    let scale = tier(size, density);
                    match self.entries.get_mut(&object.id) {
                        Some(entry) if entry.seen == self.frame => {}
                        Some(entry) if entry.rev >= object.rev && entry.size == size && !entry.again
                            && entry.still.as_ref().is_some_and(|still| still.scale.is_none_or(|drawn| drawn >= scale - 0.01)) =>
                        {
                            (entry.seen, entry.scale) = (self.frame, scale);
                        }
                        _ => {
                            // The overview's picture only needs to be sharp at its own zoom, not at 100%.
                            self.observe(object, density, 0., true);
                        }
                    }
                }
                Kind::Video => {
                    if let Some(entry) = self.entries.get_mut(&object.id)
                        && entry.seen != self.frame
                    {
                        if entry.still.is_some() {
                            (entry.seen, entry.scale) = (self.frame, tier(entry.size, density));
                        } else if self.jobs.iter().any(|job| job.id == object.id && job.renews.is_none()) {
                            entry.seen = self.frame;
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(entry) = self.entries.get_mut(&object.id) {
            entry.passed = self.frame;
        }
    }

    /// How many times the size of `object`'s tile its still shows.
    pub(super) fn stretch(&self, object: &BoardObject) -> f32 {
        let Some(entry) = self.entries.get(&object.id) else { return 1. };
        let Some(still) = &entry.still else { return 1. };
        super::image_tiles::stretch(still.size, entry.size.map(|side| side / object.content_zoom))
    }

    /// Whether the tile still has to be drawn as it is now.
    pub(super) fn waits(&self, id: &str) -> bool {
        self.wanted.iter().any(|wanted| wanted.id == id) || self.draws_now(id)
    }

    /// Whether the tile's picture is on its way that it needs.
    fn draws_now(&self, id: &str) -> bool {
        self.jobs.iter().any(|job| job.id == id && job.renews.is_none())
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

    /// The next tile to draw: the first of `wanted` without a picture, else the first, as sharp as there is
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
        // The tile of a page that runs shows that.
        let blank = |wanted: &&Wanted| !wanted.sharper && self.entries.get(&wanted.id).is_none_or(|entry| entry.still.is_none());
        // A page that runs is sharp by itself, and what is on its way comes sooner without other work.
        let wait = self.resting.is_some() || self.live.iter().any(Live::comes);
        let calm = self.calm();
        // One that is about to run in the overview shows itself.
        let overview = self.view.1 < BODY_ZOOM;
        let reads = overview && (self.reading.is_some() || self.resting.is_some());
        let runs = |id: &String| overview && self.next.contains(id) || reads && self.plain(id).is_none();
        let does = |wanted: &Wanted| !calm && self.entries.get(&wanted.id).is_some_and(Entry::does);
        let later = |wanted: &Wanted| !wanted.sharper && (does(wanted) || runs(&wanted.id));
        let mut free = self.wanted.iter().filter(|wanted| !busy(&wanted.id) && !(wanted.sharper && wait) && !later(wanted));
        let next = free.clone().filter(blank).chain(free.clone().filter(|wanted| !blank(wanted))).find_map(fitting);
        let put_off = self.wanted.iter().any(|wanted| !wanted.sharper && does(wanted));
        let none = self.wanted.iter().all(|wanted| wanted.sharper || later(wanted));
        if next.is_some() || !self.jobs.is_empty() || none {
            self.put_off |= put_off;
            return next;
        }
        let visible = || self.entries.iter()
            .filter(|(_, entry)| entry.seen == self.frame && !entry.failed && entry.rests.is_none());
        let oversized = visible()
            .filter_map(|(id, entry)| {
                let bytes = entry.still.as_ref()?.bytes();
                (bytes > 2 * cost(entry.size, entry.scale)).then_some((id, bytes, entry.scale))
            })
            .max_by_key(|&(_, bytes, _)| bytes);
        let demote = oversized.or_else(|| {
            if !free.any(|wanted| blank(&wanted)) {
                return None;
            }
            let active = |id: &str| self.hovers(id) || self.live.iter().any(|live| live.id == id);
            visible().filter_map(|(id, entry)| {
                    let still = entry.still.as_ref()?;
                    let scale = [0.5, 0.25].map(|part| entry.scale * part).into_iter().find(|&scale| {
                        still.scale.is_none_or(|drawn| scale < drawn * 0.99) && still.bytes() > 2 * cost(entry.size, scale)
                    })?;
                    Some((id, still.bytes(), scale))
                })
                .max_by_key(|&(id, bytes, _)| (!active(id), bytes))
        });
        let demote = demote.map(|(id, _, scale)| (id.clone(), scale));
        self.put_off |= put_off;
        let (id, scale) = demote?;
        let entry = self.entries.get_mut(&id)?;
        entry.key = None;
        Some(Wanted { id, size: entry.size, scale, sharper: false, away: 0. })
    }

    /// The nearest tile out of view that has no picture, once those in view need none, if there is room for it.
    fn ahead(&mut self, scene: &Scene, display: f32) -> Option<Wanted> {
        let place = self.place.as_ref()?;
        if !self.wanted.is_empty() || !self.jobs.is_empty() || !self.draws() || self.sharp == 0.
            || self.drawn_ahead == Some(scene.revision)
        {
            return None;
        }
        let held: usize = self.entries.values().filter_map(|entry| entry.still.as_ref()).map(Still::bytes).sum();
        let bare = |object: &&BoardObject| {
            super::image_tiles::rendered(&object.kind) && object.problem().is_none()
                && self.entries.get(&object.id).is_none_or(|entry| entry.still.is_none() && entry.rev < object.rev && entry.rests.is_none())
                && !self.pictured.contains_key(&object.id) && !self.store.has(place.kept, &object.id)
        };
        let next = scene.on_board().filter(|object| object.drawable_frame().is_some()).filter(bare)
            .map(|object| {
                let size = body_size(object);
                Wanted { id: object.id.clone(), size, scale: still_scale(object, size, self.sharp, display), sharper: false, away: self.away(object.frame) }
            })
            .filter(|wanted| held + cost(wanted.size, wanted.scale) <= CACHE_BYTES)
            .min_by(|one, other| one.away.total_cmp(&other.away));
        match &next {
            Some(_) if !self.calm() => {
                self.put_off = true;
                return None;
            }
            Some(wanted) => drop(self.entries.entry(wanted.id.clone()).or_default()),
            None => self.drawn_ahead = Some(scene.revision),
        }
        next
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
        let busy = self.busy(window.is_visible());
        let preparing = self.live.iter().filter(|live| live.comes());
        let priority = preparing.clone().any(|live| live.used || live.pointed || self.hovers(&live.id) || self.next.first() == Some(&live.id));
        let (room, calm) = (DRAWN.saturating_sub(preparing.count()), self.calm());
        for job in &mut self.jobs {
            let entry = self.entries.get(&job.id);
            let ends = match job.renews {
                Some(_) => busy,
                None => (!job.ahead && entry.is_none_or(|entry| entry.seen != self.frame))
                    || (priority || !calm) && (job.ahead || entry.is_some_and(Entry::does)),
            };
            if ends {
                job.cancel = None;
            }
            if let Some(object) = scene.object(&job.id).filter(|object| object.rev != job.rev) {
                job.rev = object.rev;
                let _ = job.look.try_send(());
            }
        }
        self.recall(window, cx);
        if !priority {
            // A tile's picture from afar can want it at another scale than the tile itself.
            let Self { wanted, hover, .. } = self;
            let elsewhere = |wanted: &Wanted| hover.as_ref().is_none_or(|(over, _)| *over != wanted.id);
            wanted.sort_unstable_by(|one, other| {
                elsewhere(one).cmp(&elsewhere(other)).then(one.away.total_cmp(&other.away)).then(other.scale.total_cmp(&one.scale))
            });
            while self.jobs.len() < room && self.start(scene, window, cx) {}
        }
        self.wake(busy, cx);
    }

    /// Has the pictures read that were kept of the tiles in view that show none.
    fn recall(&self, window: &mut Window, cx: &mut Context<Viewer>) {
        let Some(board) = self.board() else { return };
        for Wanted { id, .. } in self.wanted.iter().filter(|wanted| self.entries.get(&wanted.id).is_none_or(|entry| entry.still.is_none())) {
            let Some(reading) = self.store.recall(board, id) else { continue };
            let id = id.clone();
            cx.spawn_in(window, async move |viewer, cx| {
                let Some(kept) = reading.await else { return };
                let _ = viewer.update_in(cx, |viewer, window, cx| {
                    viewer.web.restore(board, vec![(id, kept)], window);
                    cx.notify();
                });
            }).detach();
        }
    }

    /// Starts to draw one more tile, if one needs it.
    fn start(&mut self, scene: &Scene, window: &mut Window, cx: &mut Context<Viewer>) -> bool {
        let Some((link, place)) = self.link.clone().zip(self.place.clone()) else { return false };
        let is_video = |id: &str| scene.object(id).is_some_and(|object| object.kind == Kind::Video);
        let drawing: Vec<_> = self.jobs.iter().map(|job| job.id.clone()).collect();
        let video = self.jobs.iter().any(|job| job.video);
        let next = self.choose(|id| drawing.iter().any(|drawing| drawing == id) || video && is_video(id));
        let ahead = next.is_none();
        let display = window.scale_factor();
        let next = next.or_else(|| self.ahead(scene, display));
        let (ahead, renews) = (ahead && next.is_some(), next.is_none());
        let next = next.or_else(|| (self.jobs.is_empty() && !self.busy(window.is_visible())).then(|| self.renewal()).flatten());
        let Some(Wanted { id, size, scale, .. }) = next else { return false };
        let Some(rev) = scene.object(&id).map(|object| object.rev) else { return false };
        let entry = &self.entries[&id];
        let bytes = cost(size, scale).saturating_sub(entry.still.as_ref().map_or(0, Still::bytes));
        let old = entry.still.as_ref().filter(|_| renews).map(|still| still.image.clone());
        let known = entry.key.filter(|_| !renews).filter(|_| {
            entry.still.as_ref().is_some_and(|still| still.scale.is_none_or(|drawn| drawn >= scale - 0.01))
        });
        let (memory, shown) = (entry.memory, entry.still.is_some());
        let source = source(scene, &id, link, size);
        let engine = self.engine.clone();
        let (cancel, canceled) = channel::bounded::<()>(1);
        let (finish, done) = channel::bounded::<()>(1);
        let (look, looks) = channel::bounded(1);
        let (say, said) = channel::unbounded::<SharedString>();
        let began = Instant::now();
        self.jobs.push(Job { id: id.clone(), bytes, video: is_video(&id), ahead, renews: old.clone(), rev, look, cancel: Some(cancel), done });
        let work = cx.background_executor().spawn(async move {
            let _finish = finish;
            future::or(
                async {
                    let label = |label| drop(say.try_send(label));
                    let mut drawn = web_page::still(&engine, source, (scale, display), memory, (known, shown), looks, label).await;
                    if let (Some(old), Ok(Some(drawn))) = (old, &mut drawn) {
                        drawn.image = drawn.image.take().filter(|new| drawn.whole && !same(&old, new));
                    }
                    drawn.transpose()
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
                    Some(drawn) if renews => {
                        let new = drawn.ok().filter(|drawn| drawn.image.is_some());
                        let changed = new.is_some();
                        if let Some(drawn) = new {
                            viewer.web.keep(&id, size, Some(scale), drawn, |image| drop(window.drop_image(image)));
                        }
                        viewer.web.renewed(&id, changed, began.elapsed());
                    }
                    Some(Ok(drawn)) => viewer.web.keep(&id, size, Some(scale), drawn, |image| drop(window.drop_image(image))),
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
        true
    }

    /// Has the next tile that rests drawn again when it has rested, and unless the viewer is `busy` the next that
    /// is renewed.
    fn wake(&mut self, busy: bool, cx: &mut Context<Viewer>) {
        let now = Instant::now();
        let put_off = std::mem::take(&mut self.put_off);
        let calm = self.moved.map(|moved| moved + CALM).filter(|_| put_off);
        let renewals = self.renewals().map(|(at, _)| at).filter(|_| !busy);
        let next = self.entries.values().filter_map(|entry| entry.rests).chain(renewals).chain(calm).filter(|until| *until > now).min();
        if next == self.wakes.as_ref().map(|(at, _)| *at) {
            return;
        }
        self.wakes = next.map(|at| {
            let timer = cx.background_executor().timer(at - now);
            (at, cx.spawn(async move |viewer, cx| {
                timer.await;
                let _ = viewer.update(cx, |_, cx| cx.notify());
            }))
        });
    }

    /// Whether something else than to renew a still is to do, or nobody sees it.
    fn busy(&self, visible: bool) -> bool {
        self.resting.is_some() || !visible || self.live.iter().any(Live::comes)
            || self.wanted.iter().any(|wanted| !wanted.sharper)
    }

    /// The tiles in view whose page can change by itself and does not run, and when each is drawn again.
    fn renewals(&self) -> impl Iterator<Item = (Instant, &String)> {
        let rested = self.moved.map(|moved| moved + RENEW_REST);
        self.entries.iter()
            .filter(|(id, entry)| {
                // One that was left as it is stays so.
                entry.passed == self.frame && !entry.half && !entry.again && entry.still.as_ref().is_some_and(|still| still.scale.is_some())
                    && !self.live.iter().chain(&self.ending).any(|live| live.id == **id)
            })
            .filter_map(move |(id, entry)| entry.renews.map(|(at, _)| (at.max(rested.unwrap_or(at)), id)))
    }

    /// The tile that is to be renewed first, if it is time to.
    fn renewal(&self) -> Option<Wanted> {
        let (_, id) = self.renewals().filter(|(at, _)| *at <= Instant::now()).min()?;
        let entry = &self.entries[id];
        Some(Wanted { id: id.clone(), size: entry.size, scale: entry.still.as_ref()?.scale?, sharper: false, away: 0. })
    }

    /// The still of `id` was drawn again, which took `took`, and it `changed` or not.
    fn renewed(&mut self, id: &str, changed: bool, took: Duration) {
        let all = self.renewals().count();
        let Some(entry) = self.entries.get_mut(id) else { return };
        let Some((_, last)) = entry.renews else { return };
        let next = if changed { RENEW } else { (last * 2).min(RENEW_LEAST) }.max(took * RENEW_SHARE * all as u32);
        entry.renews = Some((Instant::now() + next, next));
    }

    /// Keeps what was drawn, and gives up what is out of view for it. Where even that is not room
    /// enough the tile keeps what it had, and is drawn again as small as it has to be.
    fn keep(&mut self, id: &str, size: [f64; 2], scale: Option<f64>, drawn: Drawn, mut gone: impl FnMut(Arc<RenderImage>)) {
        let room = self.room(id);
        let Some(entry) = self.entries.get_mut(id) else { return };
        if drawn.whole && (entry.rev != drawn.rev || entry.size != size || entry.still.is_none() || entry.again
            || entry.half || entry.failed || entry.tries > 0 || entry.label.is_some() && drawn.label.is_none())
        {
            self.overview = None;
        }
        (entry.size, entry.memory, entry.label, entry.again) = (size, drawn.memory, drawn.label, false);
        entry.failed = false;
        if drawn.whole {
            (entry.tries, entry.rests) = (0, None);
        }
        (entry.rev, entry.key) = (drawn.rev, Some(drawn.key));
        let Some(image) = drawn.image else { return };
        entry.renews = drawn.moves.then(|| (Instant::now() + RENEW, RENEW));
        let whole = drawn.whole;
        // One that was not done in time is drawn again, and shows as it is where there is nothing better.
        let half = !whole && entry.label.is_none();
        if half && entry.rests(TRIES_SHOWN) {
            (entry.key, entry.again) = (None, true);
            if entry.still.is_some() {
                return;
            }
        }
        entry.half = half;
        entry.plain = Some(drawn.plain);
        entry.scrollers = Some(drawn.scrollers);
        let still = Still { image, scale, size: drawn.size };
        if still.bytes() > room {
            (entry.rev, entry.key) = (0, None);
            return;
        }
        entry.seen = self.frame;
        if let Some(old) = entry.still.replace(still) {
            gone(old.image);
        }
        if let Some((place, entry)) = self.place.as_ref().zip(self.entries.get(id)).filter(|_| whole) {
            self.put(place.kept, id, entry);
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
        let Some((place, entries)) = self.left.iter_mut().find(|(left, _)| left.continues(&live.place)) else { return };
        let kept = place.kept;
        let Some((entry, image)) = entries.get_mut(&live.id).zip(drawn.image) else { return };
        (entry.size, entry.memory, entry.label) = (live.size, drawn.memory, drawn.label);
        (entry.rev, entry.key, entry.scrollers) = (drawn.rev, Some(drawn.key), Some(drawn.scrollers));
        if let Some(old) = entry.still.replace(Still { image, scale: None, size: drawn.size }) {
            gone(old.image);
        }
        if let Some(entry) = self.left.iter().find(|(left, _)| left.kept == kept).and_then(|(_, entries)| entries.get(&live.id)) {
            self.put(kept, &live.id, entry);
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

    /// Keeps the tile as it is, with what went wrong, until it changes or the user retries.
    fn fail(&mut self, id: &str, rev: u64, size: [f64; 2], fault: &Fault) {
        if *fault == Fault::NoBrowser {
            self.absent = Some(trouble(fault));
        } else if let Some(entry) = self.entries.get_mut(id) {
            if *fault == Fault::Slow && entry.rests(TRIES) {
                (entry.key, entry.label, entry.again) = (None, None, true);
                return;
            }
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

    fn hovers(&self, id: &str) -> bool {
        self.hover.as_ref().is_some_and(|(over, _)| over == id)
    }

    /// Whether the page of `ticket` is not there yet, so that it cannot take a key.
    pub(super) fn loading(&self, ticket: u64) -> bool {
        self.live.iter().any(|live| live.ticket == ticket && live.loading)
    }

    pub(super) fn input_focused(&self, ticket: u64) -> bool {
        self.live.iter().any(|live| live.ticket == ticket && live.input_focused)
    }

    /// Takes the page of `ticket`, which has gone.
    fn ended(&mut self, ticket: u64) -> Option<Live> {
        [&mut self.live, &mut self.ending].into_iter().find_map(|pages| {
            let at = pages.iter().position(|live| live.ticket == ticket)?;
            Some(pages.swap_remove(at))
        })
    }

    /// Whether a turn of the wheel by `delta`, as the content moves, may scroll something at `point` of
    /// the page, in its own pixels.
    fn scrolls(&self, id: &str, point: [f64; 2], delta: [f64; 2]) -> bool {
        self.entries.get(id).filter(|entry| entry.still.is_some()).is_some_and(|entry| {
            entry.scrollers.as_ref().is_none_or(|scrollers| scrollers.iter().any(|scroller| scroller.takes(point, delta)))
        })
    }

    fn can_prepare(&self, object: &BoardObject) -> bool {
        object.kind == Kind::Html && object.problem().is_none()
            && self.entries.get(&object.id).is_none_or(|entry| !entry.failed && !entry.half && entry.tries == 0)
    }

    fn plain(&self, id: &str) -> Option<bool> {
        self.entries.get(id)?.plain
    }

    /// Whether the page of `object` can run before the user is at it.
    fn runs_ahead(&self, object: &BoardObject) -> bool {
        self.can_prepare(object) && self.plain(&object.id) == Some(false)
    }

    fn calm(&self) -> bool {
        self.moved.is_none_or(|moved| moved.elapsed() >= CALM)
    }

    /// Whether the page of `object` can run in place of its still, which is as the tile is now.
    fn ready(&self, object: &BoardObject) -> bool {
        self.entries.get(&object.id).is_some_and(|entry| {
            entry.still.is_some() && entry.label.is_none() && !entry.half && !entry.again && entry.rev >= object.rev
        }) && !self.draws_now(&object.id)
    }

    /// Tries again what did not work.
    pub(super) fn retry(&mut self) -> bool {
        let mut retry = self.absent.take().is_some();
        for entry in self.entries.values_mut().filter(|entry| entry.label.is_some()) {
            (entry.rev, entry.label, entry.failed, entry.rests) = (0, None, false, None);
            retry = true;
        }
        retry
    }

    /// The same for one tile, and for all of them where no page can run here.
    pub(super) fn retry_tile(&mut self, id: &str) {
        if self.absent.is_some() {
            self.retry();
        } else if let Some(entry) = self.entries.get_mut(id) {
            (entry.rev, entry.label, entry.failed, entry.rests) = (0, None, false, None);
        }
    }

    /// Ends every page and the browser. Resolves once no process or file of theirs is left.
    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        self.link = None;
        self.cancel();
        let jobs: Vec<_> = self.jobs.iter().map(|job| job.done.clone()).collect();
        let (engine, store) = (self.engine.stop(), self.store.stop());
        async move {
            store.await;
            engine.await;
            for job in jobs {
                let _ = job.recv().await;
            }
        }
    }
}

/// Whether two pictures show the same.
fn same(one: &RenderImage, other: &RenderImage) -> bool {
    one.size(0) == other.size(0) && one.as_bytes(0) == other.as_bytes(0)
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

/// How far `body` is from the middle of the view, and the middle of it as well if they are the same.
fn away(body: Frame, view: Frame) -> f64 {
    let [x, y] = [view.x + view.w / 2., view.y + view.h / 2.];
    let past = |at: f64, start: f64, side: f64| (start - at).max(at - start - side).max(0.);
    let edge = past(x, body.x, body.w).hypot(past(y, body.y, body.h));
    edge + (body.x + body.w / 2. - x).hypot(body.y + body.h / 2. - y) / 1000.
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
        if live {
            self.follow_pictures();
        }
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

    /// The page of the tile `id` that runs and is there for the user.
    fn running(&mut self, id: &str) -> Option<&mut Live> {
        self.web.live.iter_mut().find(|live| live.id == id && self.browsers.uses_local(live.ticket))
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

    /// Tells the pages that run what is new of their tiles, ends those that the user has left for long
    /// enough, and has those run that they can go to next.
    pub(super) fn follow_pages(&mut self, viewport: Frame, window: &mut Window, cx: &mut Context<Self>) {
        for ticket in self.web.live.iter().map(|live| live.ticket).collect::<Vec<_>>() {
            if !self.follow_page(ticket, viewport, window.scale_factor().into(), cx) {
                self.end_page(ticket);
            }
        }
        self.start_pages();
        if self.camera.zoom() >= BODY_ZOOM
            && let Some((id, _)) = &self.web.hover
            && let Some(live) = self.web.live.iter().find(|live| live.id == *id)
            && !self.browsers.is_over(live.ticket)
        {
            // The camera can move under a stationary pointer. Wake the page before the first click.
            self.browser_point(live.ticket, window);
        }
        if self.web.place.is_none() {
            return;
        }
        let camera = self.glide.map_or(self.camera, |glide| glide.to);
        let view = (camera.world([0.; 2]), camera.zoom());
        if self.web.view != view {
            let first_overview = self.web.view.1 == 0. && camera.zoom() < BODY_ZOOM;
            (self.web.view, self.web.overview, self.web.moved) = (view, None, Some(Instant::now()));
            self.web.live.iter_mut().for_each(|live| live.pointed = false);
            if first_overview {
                self.web.resting = None;
                self.warm_pages(viewport, window, cx);
                return;
            }
            self.web.resting = Some(cx.spawn_in(window, async move |viewer, cx| {
                cx.background_executor().timer(REST).await;
                let _ = viewer.update_in(cx, |viewer, window, cx| {
                    viewer.web.resting = None;
                    viewer.warm_pages(viewer.viewport(window), window, cx);
                    viewer.redraw(cx);
                });
            }));
        } else if self.web.resting.is_none() {
            self.warm_pages(viewport, window, cx);
        }
    }

    /// Whether the page of `ticket` goes on, on a display with `display` pixels to a point.
    fn follow_page(&mut self, ticket: u64, viewport: Frame, display: f64, cx: &mut Context<Self>) -> bool {
        let Some(at) = self.web.live.iter().position(|live| live.ticket == ticket) else { return false };
        let live = &self.web.live[at];
        let here = self.web.place.as_ref().is_some_and(|place| place.continues(&live.place));
        let object = self.scene.as_ref().filter(|_| here).and_then(|scene| scene.object(&live.id));
        let Some(object) = object.filter(|object| object.problem().is_none() && self.browsers.uses_local(ticket)) else { return false };
        let overview = self.camera.zoom() < BODY_ZOOM && !live.video
            && object.drawable_frame().is_some_and(|frame| self.camera.screen_frame(frame).intersects(viewport));
        let reading = self.page_body(object).is_some_and(|body| body.intersects(viewport));
        // One that rests costs nothing while it shows, and one that was hidden takes a while to draw again.
        let shown = reading || overview && live.runs != Some(true);
        // Only a finished page that rests stays in the overview. Other pages expire as usual.
        let stays = reading || overview && live.runs == Some(false);
        let (rev, size, zoom) = (object.rev, body_size(object), object.content_zoom);
        // A film's frames would take too long.
        let density = if live.video { display } else { tier(size, self.web.view.1 * display).max(display) };
        let selected = self.selection.single() == Some(live.id.as_str());
        let holds = self.browsers.holds_keys(ticket);
        let left = (live.last + if live.used { USED } else { LOOKED }).saturating_duration_since(Instant::now());
        if if live.video { !(selected && shown) } else { !stays && left.is_zero() } {
            return false;
        }
        if holds && !selected {
            self.browsers.blur();
        }
        let WebTiles { live, place, .. } = &mut self.web;
        let live = &mut live[at];
        if let Some(place) = place.as_ref().filter(|place| **place != live.place) {
            let look_changed = place.look != live.place.look;
            live.place = place.clone();
            if look_changed && !live.video {
                let _ = live.control.try_send(Control::Look);
            }
        }
        if rev != live.rev {
            live.rev = rev;
            let _ = live.control.try_send(Control::Changed);
        }
        if (size, zoom, density) != (live.size, live.zoom, live.density) {
            (live.size, live.zoom, live.density) = (size, zoom, density);
            let _ = live.control.try_send(Control::Size(size, zoom, density));
        }
        if shown != live.shown {
            live.shown = shown;
            let _ = live.control.try_send(Control::Shown(shown));
        }
        if stays {
            (live.last, live.rest) = (Instant::now(), None);
        } else if live.rest.is_none() {
            live.rest = Some(cx.spawn(async move |viewer, cx| {
                cx.background_executor().timer(left).await;
                let _ = viewer.update(cx, |viewer, cx| {
                    if let Some(live) = viewer.web.live.iter_mut().find(|live| live.ticket == ticket) {
                        live.rest = None;
                    }
                    cx.notify();
                });
            }));
        }
        true
    }

    /// Has the pages run that the user can go to next: those in view, nearest to its middle first, or from an
    /// overview those that a zoom in can end at.
    fn warm_pages(&mut self, viewport: Frame, window: &mut Window, cx: &mut Context<Self>) {
        if self.web.absent.is_some() || !matches!(self.availability, Availability::Live) {
            return;
        }
        match &self.web.hover {
            // It is the first to run if the pointer rests there.
            Some((_, Some(_))) => return,
            Some((_, None)) => self.run_hovered(viewport, window, cx),
            None => {}
        }
        let camera = self.glide.map_or(self.camera, |glide| glide.to);
        if camera.zoom() < BODY_ZOOM {
            self.warm_next(camera, viewport, window, cx);
            return;
        }
        let wanted = |live: &Live| self.web.hovers(&live.id) || self.browsers.is_over(live.ticket) || self.browsers.holds_keys(live.ticket);
        if self.web.live.iter().any(|live| live.comes() || wanted(live)) || self.web.jobs.len() >= DRAWN {
            return;
        }
        let Some(scene) = self.scene.as_ref().filter(|scene| !scene.closed) else { return };
        let old = std::mem::replace(&mut self.camera, camera);
        let nearest = scene.on_board()
            .filter(|object| self.web.runs_ahead(object) && self.web.ready(object) && !self.web.live.iter().any(|live| live.id == object.id))
            .filter_map(|object| {
                let body = self.page_body(object)?;
                body.intersects(viewport).then(|| (away(body, viewport), object.id.clone()))
            })
            .min_by(|one, other| one.0.total_cmp(&other.0));
        self.camera = old;
        if let Some((away, id)) = nearest && self.room_for(Some(away), viewport) {
            self.open_page(&id, window, cx);
        }
    }

    /// Has the pages run that the user can go to from the overview at `camera`.
    fn warm_next(&mut self, camera: Camera, viewport: Frame, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.scene.as_ref().filter(|scene| !scene.closed) else { return };
        let overview = (scene.revision, viewport, self.selected_frame());
        if self.web.overview == Some(overview) {
            return;
        }
        if self.web.reading.is_none() {
            self.web.reading = self.read_pages(scene, camera, viewport, cx);
        }
        let pointer = Some(xy(window.mouse_position())).filter(|at| viewport.contains(*at));
        self.web.next = self.next_pages(scene, camera, viewport, pointer);
        // Those from where the pointer was before do not hold up the others.
        let coming: Vec<_> = self.web.live.iter().filter(|live| live.comes() && self.web.next.contains(&live.id)).collect();
        // The likeliest one is there soonest if nothing else starts with it.
        let alone = coming.iter().any(|live| self.web.next.first() == Some(&live.id) && live.last.elapsed() < PATIENCE);
        let mut room = if alone { 0 } else { COMING.saturating_sub(coming.len()) };
        let mut all = true;
        for (turn, id) in self.web.next.clone().into_iter().enumerate() {
            if self.running(&id).is_some() {
                continue;
            }
            all = turn == 0 || room > 0;
            if !all {
                break;
            }
            if !self.room_for(Some(f64::INFINITY), viewport) || !self.open_page(&id, window, cx) {
                // Their tiles need a picture then.
                self.web.next.truncate(turn);
                all = false;
                break;
            }
            room = if turn == 0 { 0 } else { room - 1 };
        }
        self.web.overview = all.then_some(overview);
    }

    /// Finds which of the pages in view from `camera` have something to act on: only those run in an overview.
    fn read_pages(&self, scene: &Scene, camera: Camera, viewport: Frame, cx: &Context<Self>) -> Option<Task<()>> {
        let link = self.web.link.as_ref()?;
        let unread: Vec<_> = scene.on_board()
            .filter(|object| self.web.can_prepare(object) && self.web.plain(&object.id).is_none())
            .filter(|object| object.drawable_frame().is_some_and(|frame| camera.screen_frame(frame).intersects(viewport)))
            .map(|object| source(scene, &object.id, link.clone(), body_size(object)))
            .collect();
        (!unread.is_empty()).then(|| cx.spawn(async move |viewer, cx| {
            for some in unread.chunks(READ) {
                let read: Vec<_> = some.iter().cloned()
                    .map(|source| cx.background_executor().spawn(async move { (web_page::plain(&source).await, source.id) }))
                    .collect();
                for page in read {
                    let (plain, id) = page.await;
                    let _ = viewer.update(cx, |viewer, _| viewer.web.entries.entry(id).or_default().plain = Some(plain));
                }
                let _ = viewer.update(cx, |viewer, cx| {
                    viewer.web.overview = None;
                    cx.notify();
                });
            }
            let _ = viewer.update(cx, |viewer, _| viewer.web.reading = None);
        }))
    }

    /// The pages in view after a zoom in from `camera`: about the pointer, on the tile under it, on the selection,
    /// or about the middle. Those nearest to where each of them ends take turns. Then others in view, up to `PAGES`.
    fn next_pages(&self, scene: &Scene, camera: Camera, viewport: Frame, pointer: Option<[f64; 2]>) -> Vec<String> {
        let about = |at: [f64; 2]| {
            let mut to = camera;
            to.zoom_to(1., at);
            (to, at)
        };
        let (middle, clear) = (center(viewport), self.clear_of_chrome(viewport));
        let under = pointer.and_then(|at| {
            let members = self.active_group(scene).map(BoardObject::members);
            Self::object_at(scene, camera, CanvasHit::Select { shapes: false }, self.edits.preview(), at, members)
        });
        let ends = [
            pointer.map(about),
            under.map(|tile| (nav_history::close_up(camera, tile.frame, clear, 1.), middle)),
            self.selected_frame().map(|frame| (nav_history::show_at(camera, frame, clear, 1.), middle)),
            Some(about(middle)),
        ];
        let near: Vec<Vec<_>> = ends.into_iter().flatten().map(|(to, [x, y])| {
            let mut near: Vec<_> = scene.on_board().filter(|object| self.web.runs_ahead(object))
                .filter_map(|object| {
                    let shown = to.screen_frame(object.drawable_frame()?);
                    shown.intersects(viewport).then(|| (away(shown, Frame { x, y, w: 0., h: 0. }), &object.id))
                })
                .collect();
            near.sort_unstable_by(|one, other| one.0.total_cmp(&other.0));
            near
        }).collect();
        let mut next: Vec<String> = Vec::new();
        for (_, id) in (0..PAGES).flat_map(|turn| near.iter().filter_map(move |near| near.get(turn))) {
            if next.len() < PAGES && !next.contains(id) {
                next.push((*id).clone());
            }
        }
        // The pointer may go to any other before the next zoom. The largest take the longest to start.
        let mut others: Vec<_> = scene.on_board().filter(|object| self.web.runs_ahead(object) && !next.contains(&object.id))
            .filter(|object| object.drawable_frame().is_some_and(|frame| camera.screen_frame(frame).intersects(viewport)))
            .collect();
        others.sort_by(|one, other| (other.frame.w * other.frame.h).total_cmp(&(one.frame.w * one.frame.h)));
        next.extend(others.into_iter().take(PAGES - next.len()).map(|object| object.id.clone()));
        next
    }

    /// Prepares the pages around the pointer once it rests over an overview.
    fn near_pointer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.web.nearing = Some(cx.spawn_in(window, async move |viewer, cx| {
            cx.background_executor().timer(HOVER).await;
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                (viewer.web.nearing, viewer.web.overview) = (None, None);
                if viewer.web.resting.is_none() && viewer.camera.zoom() < BODY_ZOOM {
                    viewer.warm_pages(viewer.viewport(window), window, cx);
                }
            });
        }));
    }

    /// Ends a page if as many run as may, for one that is `away` from the middle of the view, or for one
    /// that the user is at. Whether there is room then.
    fn room_for(&mut self, away: Option<f64>, viewport: Frame) -> bool {
        let pages = self.web.live.iter().filter(|live| !live.video);
        if pages.clone().count() < PAGES {
            return true;
        }
        let camera = self.glide.map_or(self.camera, |glide| glide.to);
        let far = camera.zoom() < BODY_ZOOM;
        let from_middle = |live: &Live| {
            self.scene.as_ref().and_then(|scene| {
                let object = scene.object(&live.id)?;
                if far { Some(camera.screen_frame(object.drawable_frame()?)) } else { self.page_body(object) }
            }).filter(|body| !far || body.intersects(viewport)).map_or(f64::INFINITY, |body| self::away(body, viewport))
        };
        // First those that are out of view, and those that the user did something in last.
        let there = |live: &Live| {
            self.browsers.holds_keys(live.ticket) || self.browsers.is_over(live.ticket) || self.web.hovers(&live.id)
        };
        let least = pages.filter(|live| !there(live))
            .map(|live| {
                let away = from_middle(live);
                // From afar it counts where a zoom in can end, not what is in view.
                let (shown, pointed) = if far { (self.web.next.contains(&live.id), false) } else { (live.shown, live.pointed) };
                ((live.used, shown, pointed), away, live)
            })
            .min_by(|one, other| one.0.cmp(&other.0).then(other.1.total_cmp(&one.1)).then(one.2.last.cmp(&other.2.last)));
        let Some((kept, from_middle, live)) = least else { return false };
        let (used, shown, pointed) = kept;
        if away.is_some_and(|away| used || pointed || shown && from_middle <= away) {
            return false;
        }
        self.end_page(live.ticket);
        true
    }

    fn end_page(&mut self, ticket: u64) {
        self.browsers.end_local(ticket);
        if let Some(at) = self.web.live.iter().position(|live| live.ticket == ticket) {
            let page = self.web.live.swap_remove(at);
            if self.camera.zoom() < BODY_ZOOM && self.web.hovers(&page.id) {
                self.web.hover = None;
            }
            self.web.ending.push(page);
        }
    }

    /// The user goes from the page to something else. A video stops, and so does what they went to and
    /// never came, unless they may dismiss what they went to and type on.
    pub(super) fn leave_page(&mut self) {
        let behind = self.find.as_ref().and_then(super::Find::page_behind);
        let left = |live: &&Live| live.video || live.used && live.loading && behind != Some(live.ticket);
        for ticket in self.web.live.iter().filter(left).map(|live| live.ticket).collect::<Vec<_>>() {
            self.end_page(ticket);
        }
    }

    /// A press inside an HTML tile goes into its page, and selects the tile. So does one in a selected
    /// video. Whether it opened one now.
    pub(super) fn web_press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if event.button != MouseButton::Left || event.modifiers.shift || self.space_down || self.drawer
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
        let video = object.kind == Kind::Video;
        if let Some(live) = self.running(&id) {
            live.used = true;
            return false;
        }
        self.enter_page(&id, video, window, cx)
    }

    /// Enter in the selected page or video tile.
    pub(super) fn web_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let viewport = self.viewport(window);
        let Some(object) = self.scene.as_ref().zip(self.selection.single()).and_then(|(scene, id)| scene.object(id)) else { return false };
        if !self.page_body(object).is_some_and(|body| body.intersects(viewport)) {
            return false;
        }
        let id = object.id.clone();
        if let Some(live) = self.running(&id) {
            live.used = true;
            live.input_focused = false;
            let ticket = live.ticket;
            self.browsers.type_in(ticket);
            return true;
        }
        self.enter_page(&id, true, window, cx)
    }

    /// Runs the page of the tile `id` for the user to use, selects the tile and gives it the keyboard if `focus`.
    fn enter_page(&mut self, id: &str, focus: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.room_for(None, self.viewport(window)) || !self.open_page(id, window, cx) {
            return false;
        }
        self.selection.select(id);
        let live = self.web.live.last_mut().expect("it was opened");
        live.used = true;
        live.input_focused = false;
        let ticket = live.ticket;
        if focus {
            self.browsers.type_in(ticket);
        }
        cx.spawn(async move |viewer, cx| {
            cx.background_executor().timer(PATIENCE).await;
            let _ = viewer.update(cx, |viewer, cx| {
                if let Some(live) = viewer.web.live.iter_mut().find(|live| live.ticket == ticket && live.loading && live.label.is_none()) {
                    live.label = Some("Loading…".into());
                    cx.notify();
                }
            });
        }).detach();
        true
    }

    /// The page of the tile at `at`, also if that is its title: a double-click there zooms to it.
    fn page_under(&self, at: [f64; 2]) -> Option<&BoardObject> {
        let scene = self.scene.as_ref()?;
        let members = self.active_group(scene).map(BoardObject::members);
        Self::object_at(scene, self.camera, CanvasHit::Select { shapes: false }, self.edits.preview(), at, members)
            .filter(|object| object.kind == Kind::Html && object.problem().is_none()
                && (self.camera.zoom() < BODY_ZOOM || self.page_body(object).is_some()))
    }

    pub(super) fn prepare_web_at(&mut self, at: [f64; 2], window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.page_under(at).map(|object| object.id.clone()) {
            self.prepare_web(&id, self.viewport(window), window, cx);
        }
    }

    pub(super) fn prepare_web(&mut self, id: &str, viewport: Frame, window: &mut Window, cx: &mut Context<Self>) {
        if self.web.absent.is_some() {
            return;
        }
        if self.running(id).is_none() {
            if self.web.plain(id) == Some(true) && (self.camera.zoom() < BODY_ZOOM || !self.web.calm()) {
                self.web.put_off |= self.camera.zoom() >= BODY_ZOOM;
                return;
            }
            let ready = self.scene.as_ref().and_then(|scene| scene.object(id)).is_some_and(|object| self.web.can_prepare(object));
            if !ready || !self.room_for(None, viewport) || !self.open_page(id, window, cx) {
                return;
            }
        }
        if let Some(live) = self.web.live.iter_mut().find(|live| live.id == id) {
            live.pointed = true;
        }
    }

    /// Has the page at `at` run once the pointer has been over its tile for a moment, if `free` to.
    pub(super) fn web_hover(&mut self, at: [f64; 2], free: bool, window: &mut Window, cx: &mut Context<Self>) {
        if free && self.camera.zoom() < BODY_ZOOM {
            self.near_pointer(window, cx);
        }
        let Some(object) = (if free { self.page_under(at) } else { None }) else {
            if self.web.hover.take().is_some_and(|(_, waits)| waits.is_some()) {
                // The others waited for it.
                cx.notify();
            }
            return;
        };
        if self.web.hovers(&object.id) {
            return;
        }
        let id = object.id.clone();
        let hover = cx.spawn_in(window, {
            let id = id.clone();
            async move |viewer, cx| {
                cx.background_executor().timer(HOVER).await;
                let _ = viewer.update_in(cx, |viewer, window, cx| {
                    let there = viewer.page_under(xy(window.mouse_position())).is_some_and(|object| object.id == id);
                    viewer.web.hover = there.then_some((id, None));
                    let viewport = viewer.viewport(window);
                    if viewer.web.resting.is_none() {
                        viewer.warm_pages(viewport, window, cx);
                    } else {
                        viewer.run_hovered(viewport, window, cx);
                    }
                });
            }
        });
        self.web.hover = Some((id, Some(hover)));
    }

    /// Has the page run that the pointer rests on, if it can by now.
    fn run_hovered(&mut self, viewport: Frame, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, None)) = &self.web.hover else { return };
        let id = id.clone();
        self.prepare_web(&id, viewport, window, cx);
    }

    /// Has a page run that a turn of the wheel may scroll, for the turn to go to it.
    pub(super) fn web_wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.tool == Tool::Move || self.space_down {
            return;
        }
        let Some(position) = self.terminals.scroll_target(event) else { return };
        let at = xy(position);
        let delta = Browsers::pan_delta(event.delta, event.modifiers.shift);
        let Some(object) = self.page_at(at).filter(|object| object.kind == Kind::Html) else { return };
        let Some(body) = self.page_body(object) else { return };
        let scale = self.camera.zoom() * object.content_zoom;
        let id = object.id.clone();
        if self.web.scrolls(&id, [(at[0] - body.x) / scale, (at[1] - body.y) / scale], delta)
            && self.running(&id).is_none() && self.room_for(None, self.viewport(window))
        {
            self.open_page(&id, window, cx);
        }
    }

    /// Has the page of the tile `id` run. Its still shows until it is there, and what the user does until
    /// then waits for it.
    fn open_page(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.availability, Availability::Live) {
            return false;
        }
        let video = self.scene.as_ref().and_then(|scene| scene.object(id)).is_some_and(|object| object.kind == Kind::Video);
        for ticket in self.web.live.iter().filter(|live| live.id == id || video && live.video).map(|live| live.ticket).collect::<Vec<_>>() {
            self.end_page(ticket);
        }
        let Some((scene, link)) = self.scene.as_ref().filter(|scene| !scene.closed).zip(self.web.link.clone()) else { return false };
        let Some(object) = scene.object(id) else { return false };
        let Some(place) = self.web.place.clone().filter(|place| place.is(&link, scene)) else { return false };
        let Some(slot) = self.browsers.local_slot() else { return false };
        let (id, rev, size, zoom) = (object.id.clone(), object.rev, body_size(object), object.content_zoom);
        for job in self.web.jobs.iter_mut().filter(|job| job.id == id) {
            job.cancel = None;
        }
        let entry = self.web.entries.entry(id.clone()).or_default();
        let bare = entry.still.is_none();
        let prior = self.browsers.retire(&id).map(|last| (last.image, last.size))
            .or_else(|| entry.still.as_ref().map(|still| (still.image.clone(), still.size)))
            .or_else(|| self.images.snapshot(&id).cloned().map(|image| (image, size.map(|side| side / zoom))));
        let source = source(scene, &id, link, size);
        let Opening { ticket, input, sender, output, shown, finish } = self.browsers.occupy(slot, object);
        // An overview wants a picture of the page, not of the loading placeholder.
        if let Some((image, laid)) = prior.or_else(|| (self.camera.zoom() >= BODY_ZOOM).then(|| (blank(size), size.map(|side| side / zoom)))) {
            self.browsers.show_early(slot, Picture { image, size: laid, painted: channel::bounded(1).0 });
        }
        let (control, controls) = channel::unbounded();
        let (acts, asked) = channel::unbounded();
        let (start, starts) = channel::bounded(1);
        self.web.absent = None;
        self.web.live.push(Live {
            id: id.clone(), ticket, place, rev, size, zoom, density: window.scale_factor().into(), control, label: bare.then(|| "Loading…".into()),
            video, loading: true, runs: None, start: Some(start), used: false, input_focused: false, pointed: false, shown: true, last: Instant::now(), rest: None,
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
                    viewer.web.overview = None;
                    viewer.edits.notice = Some("Page changed.".into());
                }
                Ok(Err(fault)) => viewer.web.fail(&id, live.rev, live.size, &fault),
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
        self.start_pages();
        cx.notify();
        true
    }

    /// Has the pages start that do not wait for the last one of their tile to be gone.
    fn start_pages(&mut self) {
        let WebTiles { live, ending, entries, .. } = &mut self.web;
        for live in live.iter_mut().filter(|live| !ending.iter().any(|last| last.id == live.id)) {
            let Some(start) = live.start.take() else { continue };
            let entry = entries.entry(live.id.clone()).or_default();
            let still = entry.still.as_ref();
            let _ = start.try_send(Start {
                memory: entry.memory,
                // A page that was used is not what opens again.
                known: entry.key.filter(|_| still.is_some_and(|still| still.scale.is_some())),
                shown: still.map(|still| still.image.clone()),
            });
        }
    }

    fn web_act(&mut self, ticket: u64, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        // What the page asked for before the user left it is dropped, and answered as cancelled.
        let here = |live: &&mut Live| {
            live.ticket == ticket && self.browsers.uses_local(ticket)
                && (matches!(act, Act::Label(_) | Act::Drawn { .. }) || self.selection.single() == Some(&live.id))
                && self.web.link.as_ref().zip(self.scene.as_ref()).is_some_and(|(link, scene)| live.place.is(link, scene))
        };
        let blocked = self.drawer || self.composer.focused() || self.dialogs().into_iter().any(|open| open);
        let Some(live) = self.web.live.iter_mut().find(here) else { return };
        match act {
            Act::Leave => {
                live.input_focused = false;
                if self.browsers.typing_ticket(self.selection.single()) == Some(ticket) {
                    self.browsers.blur();
                    self.leave_page();
                    cx.notify();
                }
            }
            Act::Typing(true) => {
                if !blocked {
                    live.input_focused = true;
                    if self.browsers.typing_ticket(self.selection.single()) != Some(ticket) {
                        self.browsers.type_in(ticket);
                        cx.notify();
                    }
                }
            }
            Act::Typing(false) => {
                live.input_focused = false;
                if self.browsers.typing_ticket(self.selection.single()) == Some(ticket) {
                    self.browsers.blur();
                    cx.notify();
                }
            }
            Act::Label(label) => {
                live.loading = label.is_some();
                live.label = label;
                cx.notify();
            }
            Act::Drawn { runs } => {
                live.runs = Some(runs);
                cx.notify();
            }
            Act::Link { url, elsewhere } => {
                let tile = live.id.clone();
                if url.starts_with("easl:") {
                    self.open_note_link(&tile, &url, window, cx);
                } else {
                    self.open_link(&url, &tile, elsewhere, window, cx);
                }
            }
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
                    Some(_) => {
                        if reference.is_some() {
                            let frame = self.new_tile_frame(CODE, window);
                            self.author(EditAction::CreateCode {
                                frame, path, range: Some(line..=line), reference, require_location: false,
                            });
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
        let rev = scene.revision;
        let frame = self.new_tile_frame([640., 506.], window);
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
        self.author(EditAction::Batch { rev, edit });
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
        Drawn { rev: 1, key, image: Some(image), whole: true, size: [1., 1.], label: None, memory: Memory::default(), scrollers: Vec::new(), moves: false, plain: false }
    }

    fn live(ticket: u64, place: Place, size: [f64; 2]) -> Live {
        Live {
            id: "obj_page".into(), ticket, place, rev: 1, size, zoom: 1., density: 1., control: channel::bounded(1).0, label: Some("Loading…".into()),
            video: false, loading: true, runs: None, start: None, used: true, input_focused: false, pointed: false, shown: true, last: Instant::now(), rest: None,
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
            tiles.begin([0.; 2]);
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

    fn link() -> Link {
        Link::Relay(easl_desktop::Relay::command("ssh host").unwrap())
    }

    /// Goes to `board` in `opening`, and whether its page shows a picture there, and is still to be
    /// drawn.
    fn visit(tiles: &mut WebTiles, board: &str, opening: &str) -> (bool, bool) {
        let scene = json!({"board": board, "root": "/", "revision": 1, "opening": opening, "objects": [{"id": "obj_page",
            "type": "html", "z": 1, "rev": 1, "frame": {"x": 0, "y": 0, "w": 400, "h": 300}, "props": {"html": "<p>Hi"}}]});
        let scene = Scene::from_snapshot(serde_json::from_str(&scene.to_string()).unwrap());
        tiles.link = Some(link());
        tiles.sync(Some(&scene), true, |_| true, |_| panic!("a picture went"));
        tiles.begin([0.; 2]);
        let art = tiles.observe(scene.object("obj_page").unwrap(), 1., 1., true);
        (matches!(art, Some(Art::Local(Some(_), _))), !tiles.wanted.is_empty())
    }

    #[test]
    fn an_overview_keeps_its_html_previews_and_sharpens_them_on_zoom() {
        let mut tiles = WebTiles::default();
        let uncached_video: BoardObject = serde_json::from_str(&json!({
            "id": "obj_video_new", "type": "video", "rev": 1, "z": 5,
            "frame": {"x": 5250, "y": 0, "w": 1050, "h": 1050}, "props": {"path": "clip.mp4"}
        }).to_string()).unwrap();
        let objects: Vec<BoardObject> = (0..5).map(|at| serde_json::from_str(&json!({
            "id": format!("obj_page{at}"),
            "type": if at == 0 { "video" } else { "html" },
            "rev": 1, "z": at,
            "frame": {"x": at * 1050, "y": 0, "w": 1050, "h": 1050},
            "props": if at == 0 { json!({"path": "clip.mp4"}) } else { json!({"html": "Hi"}) }
        }).to_string()).unwrap()).collect();

        // An uncached visible video does not queue new work from passes().
        tiles.begin([0.; 2]);
        tiles.passes(&uncached_video, Some(0.2));
        assert!(tiles.wanted.is_empty());

        let large = drawn(2048, 1).image.unwrap();
        tiles.begin([0.; 2]);
        for object in &objects[..4] {
            let size = body_size(object);
            tiles.entries.entry(object.id.clone()).or_default().seen = tiles.frame;
            tiles.keep(&object.id, size, Some(tier(size, 2.)), Drawn { image: Some(large.clone()), ..drawn(1, 1) }, |_| ());
        }

        tiles.begin([0.; 2]);
        tiles.passes(&uncached_video, Some(0.2));
        for object in &objects {
            tiles.passes(object, Some(0.2));
        }
        assert_eq!((tiles.entries[&objects[0].id].seen, tiles.entries[&objects[0].id].scale), (tiles.frame, 0.25));
        assert!(tiles.wanted.iter().all(|wanted| wanted.id != objects[0].id && wanted.id != uncached_video.id));
        let smaller = tiles.choose(|_| false).unwrap();
        assert_ne!(smaller.id, objects[4].id, "make room rather than evict a visible page");
        assert_eq!(smaller.scale, 0.25);
        tiles.keep(&smaller.id, smaller.size, Some(smaller.scale), drawn(263, 2), |_| ());

        for _ in 0..2 {
            tiles.begin([0.; 2]);
            tiles.passes(&uncached_video, Some(0.2));
            for object in &objects {
                tiles.passes(object, Some(0.2));
            }
            if let Some(next) = tiles.choose(|_| false) {
                assert_eq!((&next.id, next.scale), (&objects[4].id, 0.25));
                tiles.keep(&next.id, next.size, Some(next.scale), drawn(263, 3), |_| panic!("evicted a visible preview"));
            }
        }
        assert!(objects.iter().all(|object| tiles.still(&object.id).is_some()));
        assert!(tiles.still(&uncached_video.id).is_none());
        assert!(tiles.choose(|_| false).is_none(), "a still board kept scheduling captures");

        let object = &objects[4];
        tiles.begin([0.; 2]);
        assert!(matches!(tiles.observe(object, 2., 2., true), Some(Art::Local(Some(_), None))));
        assert_eq!(tiles.choose(|_| false).unwrap().scale, tier(body_size(object), 2.));
    }

    #[cfg(unix)]
    #[test]
    fn saturated_target_scale_cache_yields_for_missing_visible_tiles_without_oscillating() {
        let mut tiles = WebTiles::default();
        let tile = |at: usize, kind: &str| -> BoardObject {
            serde_json::from_str(&json!({
                "id": format!("obj_sat{at}"), "type": kind, "rev": 1, "z": at,
                "frame": {"x": at * 4200, "y": 0, "w": 4098, "h": 4125},
                "props": if kind == "video" { json!({"path": "clip.mp4"}) } else { json!({"html": "Hi"}) }
            }).to_string()).unwrap()
        };
        let cached: Vec<_> = (0..16).map(|at| tile(at, if at < 8 { "video" } else { "html" })).collect();
        let missing_video = tile(16, "video");
        let missing_html = tile(17, "html");
        let full = drawn(1024, 1).image.unwrap();
        let half = drawn(512, 2).image.unwrap();

        tiles.begin([0.; 2]);
        for object in &cached {
            let size = body_size(object);
            tiles.entries.entry(object.id.clone()).or_default().seen = tiles.frame;
            tiles.keep(&object.id, size, Some(0.25), Drawn { image: Some(full.clone()), ..drawn(1, 1) }, |_| ());
        }
        assert_eq!(held(&tiles), CACHE_BYTES);

        // Cache is saturated at target scale (0.25); shrink one existing still to 0.125 so missing tiles fit.
        tiles.begin([0.; 2]);
        for object in &cached {
            tiles.passes(object, Some(0.2));
        }
        let _ = tiles.observe(&missing_video, 0.2, 0., true);
        tiles.passes(&missing_html, Some(0.2));
        let gone = tiles.choose(|_| false).expect("saturated cache stalled missing visible tile");
        // Its old image still shows when the source is removed; make room with a different one.
        tiles.fail(&gone.id, 1, gone.size, &Fault::Refused("Source gone".into()));
        let demoted = tiles.choose(|_| false).expect("one missing source stopped all previews");
        assert_ne!(demoted.id, gone.id);
        assert!(cached.iter().any(|object| object.id == demoted.id));
        assert_eq!(demoted.scale, 0.125);
        let mut replaced = 0;
        tiles.keep(&demoted.id, demoted.size, Some(demoted.scale), Drawn { image: Some(half.clone()), ..drawn(1, 2) }, |old| {
            assert!(Arc::ptr_eq(&old, &full));
            replaced += 1;
        });
        assert_eq!(replaced, 1);

        // Admit both the missing video and missing html at 0.125 with zero evictions.
        for _ in 0..2 {
            tiles.begin([0.; 2]);
            for object in &cached {
                tiles.passes(object, Some(0.2));
            }
            if tiles.still(&missing_video.id).is_none() {
                let _ = tiles.observe(&missing_video, 0.2, 0., true);
            } else {
                tiles.passes(&missing_video, Some(0.2));
            }
            tiles.passes(&missing_html, Some(0.2));
            let next = tiles.choose(|_| false).expect("freed room should admit missing tile");
            assert!(next.id == missing_video.id || next.id == missing_html.id);
            assert_eq!(next.scale, 0.125);
            tiles.keep(&next.id, next.size, Some(next.scale), Drawn { image: Some(half.clone()), ..drawn(1, 3) }, |_| panic!("evicted a visible preview"));
        }

        // Once all visible tiles have stills, passes() + choose() stay still (no upgrade/shrink carousel).
        tiles.begin([0.; 2]);
        for object in cached.iter().chain([&missing_video, &missing_html]) {
            tiles.passes(object, Some(0.2));
        }
        assert!(cached.iter().chain([&missing_video, &missing_html]).all(|object| tiles.still(&object.id).is_some()));
        let missing_source = cached.iter().find(|object| object.id == gone.id).unwrap();
        tiles.observe(missing_source, 1., 2., true);
        assert!(!tiles.waits(&gone.id), "a known failed source was scheduled again without a change");
        assert!(tiles.choose(|_| false).is_none(), "settled saturated cache kept scheduling captures");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fitted_overview_sketch_and_direct_render_keep_screen_density_and_sharpen_on_zoom() {
        use super::super::overview::{Bar, Contents};
        use super::super::tests::with_keyboard_board;
        use super::super::tile_frame;
        use std::borrow::Cow;

        fn sketch(viewer: &mut Viewer, zoom: f64, density: f32, object: &BoardObject, window: &Window) -> bool {
            let chrome = viewer.chrome_text();
            let bar = Bar {
                title: Cow::Borrowed(object.title()), mark: tile_frame::mark(object, None),
                says: None, author: None, place: None, percent: None, cross: false,
            };
            Contents {
                notes: &mut viewer.notes, code: &mut viewer.code, changes: &mut viewer.changes,
                images: &mut viewer.images, web: &mut viewer.web, browsers: &viewer.browsers,
                graphs: &mut viewer.graphs, terminals: &viewer.terminals, chrome, zoom, density, live: true,
            }.sketch(object, &bar, window).is_ok()
        }

        let objects = json!([
            {"id": "obj_html", "type": "html", "rev": 1, "z": 0, "frame": {"x": 0, "y": 0, "w": 640, "h": 506}, "props": {"html": "Hi"}},
            {"id": "obj_video", "type": "video", "rev": 1, "z": 1, "frame": {"x": 700, "y": 0, "w": 640, "h": 506}, "props": {"path": "clip.mp4"}}
        ]);
        with_keyboard_board(objects, |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let html = viewer.scene.as_ref().unwrap().object("obj_html").unwrap().clone();
                let video = viewer.scene.as_ref().unwrap().object("obj_video").unwrap().clone();
                let html_small = drawn(160, 1).image.unwrap();
                let video_small = drawn(160, 2).image.unwrap();

                // Retina overview sketch + passes stays at 0.25x and does not re-queue after 0.25x stills land.
                viewer.web.begin([0.; 2]);
                let _ = sketch(viewer, 0.1, 2., &html, window);
                let _ = sketch(viewer, 0.1, 2., &video, window);
                viewer.web.passes(&html, Some(0.2));
                viewer.web.passes(&video, Some(0.2));
                assert!(viewer.web.wanted.iter().all(|wanted| wanted.scale == 0.25));

                viewer.web.keep(&html.id, body_size(&html), Some(0.25), Drawn { image: Some(html_small.clone()), ..drawn(1, 1) }, |_| ());
                viewer.web.keep(&video.id, body_size(&video), Some(0.25), Drawn { image: Some(video_small.clone()), ..drawn(1, 2) }, |_| ());
                viewer.web.begin([0.; 2]);
                assert!(sketch(viewer, 0.1, 2., &html, window) && sketch(viewer, 0.1, 2., &video, window));
                viewer.web.passes(&html, Some(0.2));
                viewer.web.passes(&video, Some(0.2));
                assert!(viewer.web.wanted.is_empty());

                // Reading-zoom miniature sketch keeps HTML at display density and video at BODY_ZOOM * display.
                viewer.web.begin([0.; 2]);
                assert!(sketch(viewer, 1., 2., &html, window) && sketch(viewer, 1., 2., &video, window));
                let html_read = viewer.web.wanted.iter().find(|wanted| wanted.id == html.id).unwrap();
                let video_read = viewer.web.wanted.iter().find(|wanted| wanted.id == video.id).unwrap();
                assert_eq!((html_read.scale, html_read.sharper), (tier(body_size(&html), 2.), true));
                assert_eq!((video_read.scale, video_read.sharper), (tier(body_size(&video), BODY_ZOOM * 2.), true));

                // Full draw_board at fit zoom (far && itself) stays at 0.25x and sharpens cleanly on zoom-in.
                viewer.camera = Default::default();
                viewer.camera.zoom_to(0.1, [0.; 2]);
                viewer.web.entries.clear();
                let viewport = viewer.viewport(window);
                let _ = viewer.draw_board(viewport, Default::default(), window, cx);
                assert!(viewer.web.wanted.iter().any(|wanted| wanted.id == html.id));
                assert!(viewer.web.wanted.iter().all(|wanted| wanted.scale == 0.25));

                viewer.web.keep(&html.id, body_size(&html), Some(0.25), Drawn { image: Some(html_small.clone()), ..drawn(1, 3) }, |_| ());
                viewer.web.keep(&video.id, body_size(&video), Some(0.25), Drawn { image: Some(video_small.clone()), ..drawn(1, 4) }, |_| ());
                let _ = viewer.draw_board(viewport, Default::default(), window, cx);
                assert!(viewer.web.wanted.is_empty());
                assert_eq!((viewer.web.entries[&html.id].seen, viewer.web.entries[&video.id].seen), (viewer.web.frame, viewer.web.frame));

                viewer.camera.zoom_to(1., [0.; 2]);
                let _ = viewer.draw_board(viewport, Default::default(), window, cx);
                assert!(Arc::ptr_eq(viewer.web.still(&html.id).unwrap(), &html_small));
                assert!(viewer.web.entries[&html.id].label.is_none());
                let zoom_in = viewer.web.wanted.iter().find(|wanted| wanted.id == html.id).unwrap();
                assert_eq!((zoom_in.scale, zoom_in.sharper), (tier(body_size(&html), f64::from(window.scale_factor())), true));
            }).unwrap();
        });
    }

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
        let enter = |tiles: &mut WebTiles| tiles.live = vec![live(1, tiles.place.clone().unwrap(), size)];
        let rest = |tiles: &mut WebTiles, time| {
            let live = tiles.live.pop().unwrap();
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

        // If it cannot be drawn again, what it was stays, and the tile says why.
        let says = |tiles: &mut WebTiles| {
            let scene = tiles.place.clone().map(|place| (place.board, place.opening.unwrap())).unwrap();
            let shown = visit(tiles, &scene.0, &scene.1);
            let entry = &tiles.entries["obj_page"];
            (shown.0, tiles.absent.clone().or_else(|| entry.label.clone()))
        };
        tiles.fail("obj_page", 1, size, &Fault::Refused("Video not found".into()));
        assert_eq!(says(&mut tiles), (true, Some("Video not found".into())));
        visit(&mut tiles, "b", "two");
        tiles.absent = Some("Needs Chrome".into());
        assert_eq!(visit(&mut tiles, "a", "three"), (true, false));
        assert_eq!(says(&mut tiles), (true, Some("Needs Chrome".into())));
        assert!(tiles.retry());
        assert_eq!(visit(&mut tiles, "a", "three"), (true, true));

        // Without its tab a board's pictures go.
        visit(&mut tiles, "b", "two");
        let mut gone = 0;
        tiles.sync(None, true, |place| place.board != "a", |_| gone += 1);
        assert_eq!((gone, tiles.left.len()), (1, 1));
    }

    #[test]
    fn a_board_opens_with_the_pictures_of_the_last_time_until_its_pages_draw() {
        let [here, there] = ["a", "b"].map(|board| BoardKey::new(link(), board.into()).viewport_id());
        let kept = || {
            let taken = Taken { browser: false, size: [398., 270.], body: [398., 270.], scale: Some(1.) };
            vec![("obj_page".to_owned(), Kept { image: drawn(64, 1).image.unwrap(), taken })]
        };
        let mut tiles = WebTiles { early: Some((here, kept())), ..WebTiles::default() };
        assert_eq!(visit(&mut tiles, "a", "one"), (true, true));
        let object = r#"{"id": "obj_page", "type": "html", "z": 1, "rev": 1, "frame": {"x": 0, "y": 0, "w": 400, "h": 300}, "props": {"html": "Hi"}}"#;
        let object: BoardObject = serde_json::from_str(object).unwrap();
        let label = |tiles: &mut WebTiles| {
            let Some(Art::Local(image, label)) = tiles.observe(&object, 1., 1., true) else { panic!("it is left to a Mac") };
            (image, label)
        };
        let (old, says) = label(&mut tiles);
        assert_eq!(says, None, "every tile of the board says for a moment that it loads");
        tiles.moved = Some(Instant::now());
        assert_eq!(tiles.choose(|_| false), None, "it is drawn again while the user zooms in and clicks");
        tiles.moved = None;
        assert_eq!(tiles.choose(|_| false).unwrap().id, "obj_page");
        tiles.since = Instant::now().checked_sub(QUIET * 2);
        assert_eq!(label(&mut tiles).1, Some("Loading…".into()));
        // A picture that is read late is not in the way of what the page looks like now.
        tiles.keep("obj_page", body_size(&object), Some(1.), drawn(64, 1), |_| ());
        tiles.show_again(kept());
        let (new, says) = label(&mut tiles);
        assert!(!Arc::ptr_eq(&old.unwrap(), &new.unwrap()) && says.is_none());

        let mut tiles = WebTiles { early: Some((there, kept())), ..WebTiles::default() };
        assert_eq!(visit(&mut tiles, "a", "one"), (false, true), "the page of another board");
    }

    #[test]
    fn a_page_that_is_not_done_in_time_is_drawn_again_some_times_before_it_says_so() {
        let body = graph_body(Frame { x: 0., y: 0., w: 400., h: 300. }, 1.);
        let size = [body.w, body.h];
        let mut tiles = WebTiles::default();
        visit(&mut tiles, "a", "one");
        tiles.keep("obj_page", size, Some(1.), drawn(64, 1), |_| ());
        assert_eq!(visit(&mut tiles, "a", "two"), (true, true), "the board was opened again");
        tiles.keep("obj_page", size, Some(1.), Drawn { whole: false, ..drawn(64, 2) }, |_| panic!("half a page is in the place of a whole one"));
        let half = |tiles: &mut WebTiles| tiles.keep("obj_page", size, Some(1.), Drawn { whole: false, ..drawn(64, 1) }, |_| ());
        let slow = |tiles: &mut WebTiles| tiles.fail("obj_page", 1, size, &Fault::Slow);
        for (late, shows, tries) in [(&half as &dyn Fn(&mut WebTiles), true, TRIES_SHOWN), (&slow, false, TRIES)] {
            let mut tiles = WebTiles::default();
            assert_eq!(visit(&mut tiles, "a", "one"), (false, true));
            for _ in 0..tries {
                late(&mut tiles);
                assert_eq!(visit(&mut tiles, "a", "one"), (shows, false), "a busy machine gets no rest");
                assert!(!tiles.entries["obj_page"].failed, "it gives up too soon");
                tiles.entries.get_mut("obj_page").unwrap().rests = None;
                assert_eq!(visit(&mut tiles, "a", "one"), (shows, true));
            }
            late(&mut tiles);
            assert_eq!(visit(&mut tiles, "a", "one"), (shows, false), "it is drawn over and over");
            assert_eq!(tiles.entries["obj_page"].failed, !shows);
            let object = r#"{"id": "obj_page", "type": "html", "z": 1, "rev": 1, "frame": {"x": 0, "y": 0, "w": 400, "h": 300}, "props": {"html": "Hi"}}"#;
            let object: BoardObject = serde_json::from_str(object).unwrap();
            assert!(!tiles.ready(&object), "a page that waits for ever runs for as long as it is in view");
            tiles.keep("obj_page", size, Some(1.), drawn(64, 3), |_| ());
            assert!(tiles.ready(&object));
        }
    }

    #[test]
    fn a_page_that_can_change_by_itself_is_drawn_again_less_and_less_often_until_it_did() {
        let size = [398., 272.];
        let mut tiles = WebTiles::default();
        for id in ["obj_still", "obj_moves", "obj_left"] {
            tiles.entries.entry(id.into()).or_default().passed = tiles.frame;
            let scale = (id != "obj_left").then_some(1.);
            tiles.keep(id, size, scale, Drawn { moves: id != "obj_still", ..drawn(64, 1) }, |_| ());
        }
        let every = |tiles: &WebTiles| {
            let [(at, id)] = tiles.renewals().collect::<Vec<_>>()[..] else { panic!("not the one page that moves") };
            assert_eq!(id, "obj_moves");
            assert!(tiles.renewal().is_none(), "it was drawn just now");
            (at - Instant::now()).as_secs_f64().round() as u64
        };
        assert_eq!(every(&tiles), 60);
        let quick = Duration::from_millis(100);
        let mut renew = |changed, took| { tiles.renewed("obj_moves", changed, took); every(&tiles) };
        assert_eq!([(); 6].map(|()| renew(false, quick)), [120, 240, 480, 960, 960, 960]);
        assert_eq!(renew(true, quick), 60);
        assert_eq!(renew(true, Duration::from_secs(10)), 200, "it takes too much of the time");

        tiles.entries.get_mut("obj_moves").unwrap().renews = Some((Instant::now(), RENEW));
        assert_eq!(tiles.renewal().unwrap().id, "obj_moves");
        tiles.moved = Some(Instant::now());
        assert!(tiles.renewal().is_none(), "the board only just came to rest");
        tiles.moved = None;
        tiles.begin([0.; 2]);
        assert!(tiles.renewal().is_none(), "it is out of view");
    }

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
        tiles.begin([0.; 2]);
        let entry = |scale: f64| Entry { size: [1024.; 2], scale, seen: 1, ..Entry::default() };
        for id in ["a", "b", "c"] {
            tiles.entries.insert(id.into(), entry(2.));
            tiles.keep(id, [1024.; 2], Some(2.), drawn(2048, 1), |_| panic!("a picture in view went"));
        }
        let blank = Wanted { id: "new".into(), size: [1024.; 2], scale: 2., sharper: false, away: 0. };
        tiles.entries.insert("new".into(), entry(2.));
        tiles.wanted.push(blank.clone());
        let next = tiles.choose(|_| false).unwrap();
        assert_eq!((&*next.id, next.scale), ("new", 1.));
        tiles.keep("new", next.size, Some(next.scale), drawn(1024, 1), |_| panic!("a picture in view went"));
        // It stays wanted at its full scale, for which there is still no room.
        tiles.wanted = vec![Wanted { sharper: true, ..blank.clone() }];
        assert_eq!(tiles.choose(|_| false), None, "it is drawn over and over");
        assert!(!tiles.busy(true), "the low-resolution preview stopped other previews from updating");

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
        tiles.begin([0.; 2]);
        for id in ["c", "b", "a"] {
            tiles.entries.insert(id.into(), Entry { size: [2048.; 2], scale: 1., seen: 1, ..Entry::default() });
            tiles.wanted.push(Wanted { id: id.into(), size: [2048.; 2], scale: 1., sharper: false, away: 0. });
        }
        let job = |id: &str, bytes| Job {
            id: id.into(), bytes, video: false, ahead: false, renews: None, rev: 1, look: channel::bounded(1).0, cancel: None, done: channel::bounded(1).1,
        };
        // The page of that one runs, and its tile shows it.
        tiles.entries.insert("runs".into(), Entry { size: [2048.; 2], scale: 1., seen: 1, ..Entry::default() });
        tiles.wanted.insert(0, Wanted { id: "runs".into(), sharper: true, ..tiles.wanted[0].clone() });
        assert_eq!(tiles.choose(|_| false).unwrap().id, "c", "it goes before a tile that shows nothing");
        assert_eq!(tiles.choose(|id| id != "runs").unwrap().id, "runs");
        tiles.wanted.remove(0);
        (tiles.view.1, tiles.next) = (0.2, vec!["c".into()]);
        assert_eq!(tiles.choose(|_| false).unwrap().id, "b", "the page of the other is about to run in the overview");
        (tiles.view.1, tiles.next) = (1., Vec::new());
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
                viewer.web.begin([0.; 2]);
                viewer.web.entries.insert("obj_page".into(), Entry { seen: viewer.web.frame, ..Entry::default() });
                viewer.web.jobs = vec![Job { id: "obj_page".into(), bytes: 0, video: false, ahead: false, renews: None, rev: 1, look, cancel: Some(cancel), done }];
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

    /// A page that is still starting has the keys again when Go to over it is dismissed, and ends when the user
    /// goes elsewhere.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_page_that_is_starting_waits_behind_go_to() {
        use super::super::browser_tiles::{LOCAL, tests::with_page};
        with_page(|cx, handle, _events| {
            handle.update(cx, |viewer, window, cx| {
                viewer.web.link = Some(Link::Socket("/nonexistent/easl.sock".into()));
                viewer.selection.select("obj_page");
                viewer.sync_web(window);
                let opening = viewer.browsers.occupy(LOCAL, viewer.scene.as_ref().unwrap().object("obj_page").unwrap());
                viewer.web.live = vec![live(opening.ticket, viewer.web.place.clone().unwrap(), [1.; 2])];
                viewer.browsers.type_in(opening.ticket);
                assert!(viewer.open_go_to(window, cx));
                assert!(!viewer.browsers.typing(Some("obj_page")), "the page types beside Go to");
                assert!(viewer.find_key(&gpui::Keystroke::parse("escape").unwrap(), false, window, cx));
                assert!(viewer.browsers.typing(Some("obj_page")), "the next key goes to the board");
                assert!(viewer.open_go_to(window, cx));
                viewer.find = None;
                viewer.leave_tile(window, cx);
                assert!(viewer.web.live.is_empty(), "a page that never came goes on without its user");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_overview_prepares_the_nearest_html_with_a_still() {
        use super::super::tests::with_keyboard_board;
        let tiles: Vec<_> = [("first", -200), ("second", 300), ("third", 900), ("target", 1700), ("old_a", -4000), ("old_b", 4000)]
            .into_iter().map(|(name, x)| json!({
                "id": format!("obj_{name}"), "type": "html", "rev": 1, "z": 0, "props": {"html": "Hi"},
                "frame": {"x": x, "y": -150, "w": 400, "h": 300},
            })).collect();
        with_keyboard_board(json!(tiles), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.web.link = Some(Link::Socket("/nonexistent/easl.sock".into()));
                viewer.sync_web(window);
                viewer.camera = Default::default();
                viewer.camera.zoom_to(0.25, [0.; 2]);
                let viewport = Frame { x: -400., y: -300., w: 800., h: 600. };
                let place = viewer.web.place.clone().unwrap();
                for slot in 0..PAGES {
                    let id = match slot {
                        0 => "obj_old_a".into(),
                        1 => "obj_old_b".into(),
                        _ => format!("obj_old_{slot}"),
                    };
                    viewer.web.live.push(Live {
                        id, used: true, shown: false, ..live(100 + slot as u64, place.clone(), [400., 300.])
                    });
                }

                for id in ["obj_first", "obj_second"] {
                    let size = body_size(viewer.scene.as_ref().unwrap().object(id).unwrap());
                    viewer.web.entries.entry(id.into()).or_default();
                    viewer.web.keep(id, size, Some(1.), drawn(8, 1), |_| ());
                }
                assert!(viewer.web.entries["obj_first"].still.is_some());
                viewer.web.entries.entry("obj_third".into()).or_default().plain = Some(false);
                viewer.warm_pages(viewport, window, cx);
                assert!(!viewer.web.live.iter().any(|page| page.id == "obj_first"), "warming evicted a page the user is using");
                viewer.web.live.truncate(2);
                viewer.warm_pages(viewport, window, cx);
                assert!(!viewer.web.live.iter().any(|page| page.id == "obj_second"), "the likeliest page did not start alone");
                viewer.web.live.iter_mut().find(|page| page.id == "obj_first").expect("retained pages took the overview's slots").runs = Some(false);
                viewer.warm_pages(viewport, window, cx);
                assert!(viewer.web.live.iter().any(|page| page.id == "obj_second"), "the next one waited although the first was there");
                let coming: Vec<_> = viewer.web.live.iter().filter(|page| page.comes()).map(|page| page.id.as_str()).collect();
                assert_eq!(coming, ["obj_second", "obj_third"], "the overview started other pages than those in view");
                let corner = viewer.scene.as_ref().unwrap().object("obj_target").unwrap().frame;
                let pointer = viewer.camera.screen_frame(corner);
                viewer.prepare_web_at([pointer.x + pointer.w / 2., pointer.y + pointer.h / 2.], window, cx);
                assert!(viewer.web.live.iter().any(|page| page.id == "obj_target"), "the zoom target waited behind pages in the middle");
                assert!(viewer.selection.single().is_none(), "warming a zoom target selected it");
                let page = viewer.web.live.iter_mut().find(|page| page.id == "obj_first")
                    .expect("a still kept the nearest page from starting");

                // Keep the page attached for these assertions even if the background browser exits.
                let object = viewer.scene.as_ref().unwrap().object("obj_first").unwrap();
                let slot = viewer.browsers.local_slot().unwrap();
                let opening = viewer.browsers.occupy(slot, object);
                let ticket = opening.ticket;
                (page.ticket, page.runs) = (ticket, None);

                let display = window.scale_factor().into();
                assert!(viewer.follow_page(ticket, viewport, display, cx));
                assert!(viewer.running("obj_first").unwrap().shown, "the saved still hid the live page before it could paint");
                viewer.running("obj_first").unwrap().last = Instant::now() - LOOKED - Duration::from_secs(1);
                assert!(!viewer.follow_page(ticket, viewport, display, cx), "a stalled page never freed its preparation slot");
                viewer.web_act(ticket, Act::Drawn { runs: false }, window, cx);
                viewer.running("obj_first").unwrap().last = Instant::now() - LOOKED - Duration::from_secs(1);
                assert!(viewer.follow_page(ticket, viewport, display, cx), "a visible static page expired in the overview");
                assert!(viewer.running("obj_first").unwrap().shown, "a page that rests was hidden, and would come late to the first click");
                viewer.web_act(ticket, Act::Drawn { runs: true }, window, cx);
                assert!(viewer.follow_page(ticket, viewport, display, cx));
                assert!(!viewer.running("obj_first").unwrap().shown, "the overview kept a page going that never rests");

                viewer.running("obj_first").unwrap().last = Instant::now() - LOOKED - Duration::from_secs(1);
                assert!(!viewer.follow_page(ticket, viewport, display, cx), "a changing page never gets a new overview picture");
                viewer.end_page(ticket);
                viewer.warm_pages(viewport, window, cx);
                assert!(!viewer.web.live.iter().any(|page| page.id == "obj_first"), "an idle pointer reopened the page");
            }).unwrap();
        });
    }

    /// A zoom in goes to where the pointer is, to the selection or to the middle, and the user clicks on any of
    /// the pages that are in view there.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_overview_prepares_every_page_that_a_zoom_can_end_at() {
        use super::super::tests::with_keyboard_board;
        let tile = |id: &str, kind: &str, x: i32, y: i32| json!({
            "id": format!("obj_{id}"), "type": kind, "rev": 1, "z": 0, "props": {"html": "Hi", "markdown": "Hi"},
            "frame": {"x": x, "y": y, "w": 300, "h": 200},
        });
        let mut tiles = vec![
            tile("middle", "html", -150, -100),
            // The corner that the pointer is in, on the note.
            tile("note", "note", 2000, 1000), tile("beside", "html", 2320, 1000), tile("below", "html", 2000, 1220),
            tile("selected", "html", -2400, 1000), tile("elsewhere", "html", -2400, -1200),
        ];
        tiles.push(json!({
            "id": "obj_large", "type": "html", "rev": 1, "z": 0, "props": {"html": "Hi"}, "frame": {"x": 1500, "y": -1500, "w": 600, "h": 400},
        }));
        // More pages about the middle than may run.
        tiles.extend((0..8).map(|n| tile(&format!("row_{n}"), "html", -400 + 100 * n, 120)));
        with_keyboard_board(json!(tiles), |cx, handle| {
            handle.update(cx, |viewer, window, _| {
                viewer.web.link = Some(Link::Socket("/nonexistent/easl.sock".into()));
                viewer.sync_web(window);
                viewer.camera = Default::default();
                viewer.camera.zoom_to(0.2, [0.; 2]);
                let viewport = Frame { x: -500., y: -400., w: 1000., h: 800. };
                let ids: Vec<_> = viewer.scene.as_ref().unwrap().on_board().map(|object| object.id.clone()).collect();
                for id in ids {
                    viewer.web.entries.entry(id).or_default().plain = Some(false);
                }
                let next = |viewer: &Viewer, on: &str| {
                    let scene = viewer.scene.as_ref().unwrap();
                    let pointer = scene.object(on).map(|tile| center(viewer.camera.screen_frame(tile.frame)));
                    viewer.next_pages(scene, viewer.camera, viewport, pointer)
                };
                let has = |pages: &[String], id: &str| pages.iter().any(|page| page == id);

                viewer.selection.select("obj_selected");
                let pages = next(viewer, "obj_note");
                assert_eq!(pages.len(), PAGES);
                for id in ["obj_beside", "obj_below", "obj_selected", "obj_middle"] {
                    assert!(has(&pages, id), "{id} would start only at the first click: {pages:?}");
                }
                assert!(!has(&pages, "obj_elsewhere"));
                let pages = next(viewer, "obj_none");
                assert!(!has(&pages, "obj_beside") && has(&pages, "obj_middle"), "{pages:?}");

                // The picture of a page with nothing to act on does.
                viewer.web.entries.get_mut("obj_beside").unwrap().plain = Some(true);
                let pages = next(viewer, "obj_note");
                assert!(!has(&pages, "obj_beside") && has(&pages, "obj_below"), "{pages:?}");
                // As many run as may: one from where the pointer was before, and all but one of those.
                let place = viewer.web.place.clone().unwrap();
                viewer.web.next = next(viewer, "obj_note");
                let page = |ticket: usize, id: &str| Live {
                    id: id.into(), used: false, pointed: true, ..live(ticket as u64, place.clone(), [300., 200.])
                };
                let last = viewer.web.next[PAGES - 1].clone();
                viewer.web.live = viewer.web.next[..PAGES - 1].iter().enumerate().map(|(at, id)| page(100 + at, id)).collect();
                viewer.web.live.push(page(200, "obj_elsewhere"));
                assert!(viewer.room_for(Some(f64::INFINITY), viewport));
                assert!(!viewer.web.live.iter().any(|page| page.id == "obj_elsewhere"), "a page that a zoom can end at went first");
                viewer.web.live.push(page(201, &last));
                assert!(!viewer.room_for(Some(f64::INFINITY), viewport), "one that a zoom can end at made room for another");

                // Then those that the pointer can go to, the largest first.
                for n in 0..8 {
                    viewer.web.entries.get_mut(&format!("obj_row_{n}")).unwrap().plain = Some(true);
                }
                let pages = next(viewer, "obj_note");
                assert_eq!(pages[pages.len() - 2..], ["obj_large", "obj_elsewhere"], "{pages:?}");
            }).unwrap();
        });
    }

    /// The page that the pointer just left would else end for one a little nearer to the middle, which then ends
    /// for the next one that the pointer goes to.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_page_that_the_pointer_was_on_does_not_end_for_one_nearer_to_the_middle() {
        use super::super::tests::with_keyboard_board;
        let tiles: Vec<_> = (0..10).map(|n| json!({
            "id": format!("obj_{n}"), "type": "html", "rev": 1, "z": n, "props": {"html": "Hi"},
            "frame": {"x": 100 * n, "y": 100, "w": 90, "h": 90},
        })).collect();
        with_keyboard_board(json!(tiles), |cx, handle| {
            handle.update(cx, |viewer, window, _| {
                viewer.web.link = Some(Link::Socket("/nonexistent/easl.sock".into()));
                viewer.sync_web(window);
                let place = viewer.web.place.clone().unwrap();
                // The middle is that of the first tile, so that each next one is further away.
                let viewport = Frame { x: -855., y: -355., w: 1800., h: 1000. };
                let runs = |viewer: &Viewer| {
                    let mut ids: Vec<_> = viewer.web.live.iter().map(|live| live.id.as_bytes()[4] - b'0').collect();
                    ids.sort_unstable();
                    ids
                };
                for n in [0, 1, 2, 3, 4, 5, 6, 9_u64] {
                    let page = Live { id: format!("obj_{n}"), used: false, ..live(100 + n, place.clone(), [1.; 2]) };
                    viewer.web.live.push(Live { pointed: n == 9, ..page });
                }
                let away = viewer.scene.as_ref().and_then(|scene| viewer.page_body(scene.object("obj_7")?)).map(|body| away(body, viewport));
                assert!(away.is_some() && !viewer.room_for(away, viewport));
                assert_eq!(runs(viewer), [0, 1, 2, 3, 4, 5, 6, 9]);
                // The pointer comes to another one.
                assert!(viewer.room_for(None, viewport));
                assert_eq!(runs(viewer), [0, 1, 2, 3, 4, 5, 9]);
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
                    for live in viewer.web.live.drain(..) {
                        viewer.browsers.end_local(live.ticket);
                    }
                    viewer.scene.as_mut().unwrap().opening = Some("o1".into());
                    viewer.selection.select("obj_page");
                    viewer.sync_web(window);
                    let opening = viewer.browsers.occupy(LOCAL, viewer.scene.as_ref().unwrap().object("obj_page").unwrap());
                    viewer.web.live = vec![live(opening.ticket, viewer.web.place.clone().unwrap(), [1.; 2])];
                    opening
                };
                type Change = (&'static str, fn(&mut Viewer));
                let changes: [Change; 5] = [
                    ("nothing", |_| {}),
                    ("the user left it", |viewer| viewer.browsers.end_local(viewer.web.live[0].ticket)),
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
                    assert_eq!(!viewer.web.live[0].loading, ["nothing", "another tile is selected"].contains(&change), "{change}");
                    viewer.web.link = Some(link.clone());
                }
            }).unwrap();
        });
    }

    /// A page's link to an object goes where a note's does.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_link_in_a_page_goes_to_an_object_or_says_why_not() {
        use super::super::browser_tiles::LOCAL;
        use super::super::tests::with_keyboard_board;
        let tiles = json!([
            {"id": "obj_page", "type": "html", "rev": 1, "z": 0, "props": {"html": "Hi"}, "frame": {"x": 0, "y": 0, "w": 300, "h": 200}},
            {"id": "obj_plan", "type": "note", "rev": 1, "z": 1, "props": {"key": "team/plan"}, "frame": {"x": 400, "y": 0, "w": 300, "h": 200}},
        ]);
        with_keyboard_board(tiles, |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.web.link = Some(Link::Socket("/nonexistent/easl.sock".into()));
                viewer.sync_web(window);
                let opening = viewer.browsers.occupy(LOCAL, viewer.scene.as_ref().unwrap().object("obj_page").unwrap());
                viewer.web.live = vec![live(opening.ticket, viewer.web.place.clone().unwrap(), [1.; 2])];
                for (url, selected, says) in [
                    ("easl:key/gone", "obj_page", Some("Object not found on this board.")),
                    ("easl:settings", "obj_page", Some("Invalid object link.")),
                    ("easl:key/team%2Fplan", "obj_plan", None),
                ] {
                    viewer.selection.select("obj_page");
                    viewer.web_act(opening.ticket, Act::Link { url: url.into(), elsewhere: false }, window, cx);
                    assert_eq!(viewer.selection.single(), Some(selected), "{url}");
                    assert_eq!(viewer.link_notice.as_ref().map(|(_, message)| *message), says, "{url}");
                }
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_live_theme_change_reaches_open_html_tiles_without_dropping_them() {
        use super::super::browser_tiles::LOCAL;
        use super::super::tests::with_keyboard_board;
        let tiles = json!([
            {"id": "obj_used", "type": "html", "rev": 1, "z": 0, "props": {"html": "<p>Used</p>"},
             "frame": {"x": 0, "y": 0, "w": 380, "h": 220}},
            {"id": "obj_warm", "type": "html", "rev": 1, "z": 1, "props": {"html": "<p>Warm</p>"},
             "frame": {"x": 400, "y": 0, "w": 380, "h": 220}},
            {"id": "obj_still", "type": "html", "rev": 1, "z": 2, "props": {"html": "<p>Still</p>"},
             "frame": {"x": 800, "y": 0, "w": 380, "h": 220}},
        ]);
        with_keyboard_board(tiles, |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.web.link = Some(Link::Socket("/nonexistent/easl.sock".into()));
                viewer.camera = Default::default();
                viewer.sync_web(window);
                let viewport = Frame { x: -100., y: -100., w: 1400., h: 900. };
                let camera_view = (viewer.camera.world([0.; 2]), viewer.camera.zoom());
                viewer.web.view = camera_view;
                viewer.web.entries.insert("obj_still".into(), Entry { rev: 1, key: Some(42), ..Entry::default() });

                let place = viewer.web.place.clone().unwrap();
                let mut receivers = Vec::new();
                let mut _openings = Vec::new();
                for (slot_offset, (id, used)) in [("obj_used", true), ("obj_warm", false)].into_iter().enumerate() {
                    let object = viewer.scene.as_ref().unwrap().object(id).unwrap();
                    let opening = viewer.browsers.occupy(LOCAL + slot_offset, object);
                    let ticket = opening.ticket;
                    let (control, controls) = channel::unbounded();
                    viewer.web.live.push(Live {
                        id: id.into(), control, used, ..live(ticket, place.clone(), body_size(object))
                    });
                    receivers.push((id, ticket, controls));
                    _openings.push(opening);
                }

                crate::palette::new_look();
                viewer.sync_web(window);
                assert_eq!(viewer.web.view, camera_view, "theme change should not look like a camera move");
                assert!(viewer.web.entries["obj_still"].again, "untouched still must redraw for the new theme");
                assert_eq!(viewer.web.entries["obj_still"].key, None);

                let display = window.scale_factor().into();
                for (id, ticket, controls) in receivers {
                    assert!(viewer.follow_page(ticket, viewport, display, cx), "{id} should stay open");
                    let mut saw_look = false;
                    while let Ok(msg) = controls.try_recv() {
                        if matches!(msg, Control::Look) {
                            saw_look = true;
                        }
                    }
                    assert!(saw_look, "{id} did not receive Control::Look on theme change");
                    let page = viewer.web.live.iter().find(|live| live.ticket == ticket).unwrap();
                    assert_eq!(page.place.look, crate::palette::look());
                }
            }).unwrap();
        });
    }

    /// Clicking plain non-input content inside an HTML tile selects the tile and delivers the click
    /// without trapping board shortcuts; only an input/modal focus signal takes keyboard typing.
    #[cfg(target_os = "linux")]
    #[test]
    fn clicking_html_tile_keeps_board_shortcuts_until_input_focuses() {
        use super::super::browser_tiles::LOCAL;
        use super::super::tests::with_keyboard_board;
        let tiles = json!([
            {"id": "obj_html", "type": "html", "rev": 1, "z": 0, "props": {"title": "Home", "html": "<p>Work by outcome</p>"},
             "frame": {"x": 40, "y": 40, "w": 420, "h": 300}},
            {"id": "obj_other", "type": "note", "rev": 1, "z": 1, "props": {"title": "Other", "markdown": "Hi"},
             "frame": {"x": 480, "y": 40, "w": 1600, "h": 1200}},
        ]);
        with_keyboard_board(tiles, |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.web.link = Some(Link::Socket("/nonexistent/easl.sock".into()));
                viewer.camera = Default::default();
                viewer.sync_web(window);
                let object = viewer.scene.as_ref().unwrap().object("obj_html").unwrap();
                let opening = viewer.browsers.occupy(LOCAL, object);
                let ticket = opening.ticket;
                let picture = Picture {
                    image: Arc::new(RenderImage::new([image::Frame::new(image::RgbaImage::new(420, 260))])),
                    size: [420., 260.],
                    painted: channel::bounded(1).0,
                };
                viewer.browsers.show_early(LOCAL, picture);
                viewer.web.live.push(Live {
                    id: "obj_html".into(),
                    loading: false,
                    ..live(ticket, viewer.web.place.clone().unwrap(), body_size(object))
                });

                let click = MouseDownEvent {
                    button: MouseButton::Left,
                    position: gpui::point(px(160.), px(160.)),
                    modifiers: gpui::Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                };
                assert!(viewer.browser_press(&click));
                assert_eq!(viewer.selection.single(), Some("obj_html"));
                assert!(!viewer.browsers.typing(Some("obj_html")), "non-input HTML click must not enter typing mode");

                // / opens Find immediately without Escape.
                fn press_key(viewer: &mut Viewer, stroke: &'static str, window: &mut Window, cx: &mut Context<Viewer>) {
                    let keystroke = gpui::Keystroke::parse(stroke).unwrap();
                    let event = gpui::KeyDownEvent {
                        native_key_code: None,
                        keystroke: keystroke.clone(),
                        is_held: false,
                        prefer_character_input: false,
                    };
                    viewer.key_down(&event, window, cx);
                    viewer.key_up(&gpui::KeyUpEvent { keystroke, native_key_code: None }, window, cx);
                }
                press_key(viewer, "/", window, cx);
                assert!(viewer.find.is_some(), "/ must open Find after clicking non-input HTML");
                press_key(viewer, "escape", window, cx);
                assert!(viewer.find.is_none());

                // Ctrl+F opens Find Tiles immediately without Escape.
                press_key(viewer, "ctrl-f", window, cx);
                assert!(viewer.find.is_some(), "Ctrl+F must open Find after clicking non-input HTML");
                press_key(viewer, "escape", window, cx);
                assert!(viewer.find.is_none());

                // Ctrl+9 zooms to fit immediately without Escape.
                let zoom_before = viewer.camera.zoom();
                press_key(viewer, "ctrl-9", window, cx);
                assert!(viewer.camera.zoom() < zoom_before, "Ctrl+9 must zoom out to Overview after clicking non-input HTML");

                // When an input inside the HTML tile focuses, typing mode engages.
                viewer.web_act(ticket, Act::Typing(true), window, cx);
                assert!(viewer.browsers.typing(Some("obj_html")));
                assert!(viewer.web.input_focused(ticket));
                // Clicking again while input_focused stays in typing mode until the page blurs.
                viewer.camera = Default::default();
                assert!(viewer.browser_press(&click));
                assert!(viewer.browsers.typing(Some("obj_html")));
                // When the page reports focus left editable controls, typing mode clears.
                viewer.web_act(ticket, Act::Typing(false), window, cx);
                assert!(!viewer.browsers.typing(Some("obj_html")));
                assert!(!viewer.web.input_focused(ticket));

                // Late Typing(true) while Find is open must not steal focus.
                viewer.open_find(window, cx);
                viewer.web_act(ticket, Act::Typing(true), window, cx);
                assert!(!viewer.browsers.typing(Some("obj_html")));
                assert!(!viewer.web.input_focused(ticket));
                viewer.find = None;

                // Explicit Enter enters typing mode; a subsequent plain click drops it cleanly.
                assert!(viewer.web_enter(window, cx));
                assert!(viewer.browsers.typing(Some("obj_html")));
                assert!(!viewer.web.input_focused(ticket));
                assert!(viewer.browser_press(&click));
                assert!(!viewer.browsers.typing(Some("obj_html")));
            }).unwrap();
        });
    }
}
