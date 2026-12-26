use super::board_picture::State;
use super::{Viewer, tile_notice::Notice};
use easl_desktop::{
    BoardObject, Frame, Kind, Link, ImagePreview, PreviewError, Scene, TransportError,
    image_original, image_preview, tile_render_preview,
};
use gpui::{
    Bounds, Canvas, Context, Corners, Pixels, RenderImage, Window, canvas, point, prelude::*, px, size,
};
use smol::{
    Timer,
    channel::{self, Receiver},
    future,
};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

/// The most that all images take together, those of the boards that the user left included.
const CACHE_BYTES: usize = 64 * 1024 * 1024;
const CACHE_ENTRIES: usize = 256;
const PARALLEL: usize = 2;
const RENDER_SLOT: usize = PARALLEL;
const SNAPSHOT_SIDE: u32 = 512;
const REFRESH: Duration = Duration::from_millis(500);

pub(super) fn tier(body: Frame, scale: f32) -> u32 {
    let extent = body.w.max(body.h) * f64::from(scale);
    [128, 256, 512, 1024, 2048]
        .into_iter()
        .find(|&side| f64::from(side) >= extent)
        .unwrap_or(2048)
}

pub(super) fn snapshot_tier(body: Frame, scale: f32) -> u32 {
    tier(body, scale).min(SNAPSHOT_SIDE)
}

pub(super) fn rendered(kind: &Kind) -> bool {
    matches!(kind, Kind::Html | Kind::Video)
}

#[derive(Default)]
pub(super) enum Art {
    #[default]
    Static,
    /// The preview, and how many points each of its pixels spans at most, at 100%.
    Preview(Arc<RenderImage>, f32),
    /// The image cannot show, and its tile says why.
    Failed,
    /// What the viewer drew of a page or a video itself, and what to say of it.
    Local(Option<Arc<RenderImage>>, Option<gpui::SharedString>),
}

const UNAVAILABLE: &str = "Image preview unavailable";
const MISSING: &str = "Image file not found";
const NO_PREVIEW: &str = "No image preview";

/// What an image tile says of a failed preview: the host's reason where it names one of the file.
fn failure(error: &PreviewError) -> &'static str {
    match error {
        PreviewError::Transport(TransportError::Server { code, .. }) => match code.as_str() {
            "unreadable" => "Image file unreadable",
            "too_large" => "Image file too large",
            "refused" => "Not a file in the board's folder",
            _ => UNAVAILABLE,
        },
        _ => UNAVAILABLE,
    }
}

pub(super) fn paint(image: Arc<RenderImage>, body: Frame, corner: Pixels, span: f32) -> Canvas<()> {
    paint_presented(image, body, 0., corner, (span, 1.), |_| {})
}

/// A page's picture that is still at another zoom: `stretch` times the size of its tile's `body`, from
/// its left top, until the page draws again. It is under a strip as high as `strip`.
pub(super) fn paint_stretched(image: Arc<RenderImage>, body: Frame, strip: f64, corner: Pixels, stretch: f32) -> Canvas<()> {
    paint_presented(image, body, strip, corner, (f32::INFINITY, stretch), |_| {})
}

/// How many times the size of its tile a page's picture shows, that has `drawn` in the page's own pixels where
/// the page has `now`. One of another shape is not just at another zoom, and shows whole.
pub(super) fn stretch(drawn: [f64; 2], now: [f64; 2]) -> f32 {
    let [across, down] = [drawn[0] / now[0], drawn[1] / now[1]];
    if (across - 1.).abs() < 0.01 || (across / down - 1.).abs() > 0.02 { 1. } else { across as f32 }
}

/// `image` in `body`, which begins `strip` further down and is cut off at its end for that.
pub(super) fn paint_presented(
    image: Arc<RenderImage>,
    body: Frame,
    strip: f64,
    corner: Pixels,
    (span, stretch): (f32, f32),
    presented: impl FnOnce(bool) + 'static,
) -> Canvas<()> {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let pixels = image.size(0);
            let (w, h) = (pixels.width.0 as f32, pixels.height.0 as f32);
            let room = size(bounds.size.width, bounds.size.height + px(strip as f32)).map(|side| side * stretch);
            let scale = (f32::from(room.width) / w).min(f32::from(room.height) / h).min(span);
            let image_size = size(px(w * scale), px(h * scale));
            let fit = Bounds::new(
                point(
                    bounds.origin.x + (room.width - image_size.width) / 2.,
                    bounds.origin.y + (room.height - image_size.height) / 2.,
                ),
                image_size,
            );
            let fit = crisp(fit, (w, h), window.scale_factor());
            // An image that reaches the tile's rounded corners follows them, and less so the further it
            // is from them.
            let gap = (fit.left() - bounds.left()).max(bounds.bottom() - fit.bottom());
            let corner = (corner - gap).max(px(0.));
            let corners = Corners { bottom_left: corner, bottom_right: corner, ..Corners::default() };
            presented(window.paint_image(bounds, fit, corners, image, 0, false).is_ok());
        },
    )
    .absolute()
    .left(px(body.x as f32))
    .top(px((body.y + strip) as f32))
    .w(px(body.w as f32))
    .h(px((body.h - strip).max(0.) as f32))
}

/// `fit`, on whole pixels of the display if the image has about as many as it covers there, so
/// that text in it stays sharp.
fn crisp(fit: Bounds<gpui::Pixels>, (w, h): (f32, f32), scale: f32) -> Bounds<gpui::Pixels> {
    let covers = |length: gpui::Pixels, pixels: f32| (f32::from(length) * scale - pixels).abs() < 1.5;
    if !covers(fit.size.width, w) || !covers(fit.size.height, h) {
        return fit;
    }
    let whole = |at: gpui::Pixels| px((f32::from(at) * scale).round() / scale);
    Bounds::new(point(whole(fit.origin.x), whole(fit.origin.y)), size(px(w / scale), px(h / scale)))
}

struct Snapshot {
    frame: Frame,
    requested: Instant,
}

struct Entry {
    path: Option<String>,
    rev: u64,
    snapshot: Option<Snapshot>,
    sample: u64,
    seen: u64,
    pending: Option<usize>,
    image: Option<(u32, Arc<RenderImage>)>,
    span: f32,
    /// The user left the board since `image` was read: it shows until it has been read again, as its
    /// file can have changed.
    again: bool,
    missing: bool,
    // The tier sizes are powers of two, so each size is also its own flag.
    original_tiers: u32,
    unavailable_tiers: u32,
    /// What the last failed tier says.
    failure: &'static str,
}

impl Entry {
    fn wants(&self, tier: u32) -> bool {
        self.pending.is_none()
            && !self.missing
            && ((self.original_tiers | self.unavailable_tiers) & tier) == 0
            && (self.again || self.image.as_ref().is_none_or(|(cached, _)| *cached < tier))
    }

    /// What is wrong with its file, or with all that there is of it here.
    fn trouble(&self) -> Option<&'static str> {
        match self.failure {
            _ if self.missing => Some(MISSING),
            // A smaller one that shows is good.
            UNAVAILABLE if self.image.is_some() => None,
            failure if self.unavailable_tiers != 0 => Some(failure),
            _ => (self.original_tiers != 0 && self.image.is_none()).then_some(NO_PREVIEW),
        }
    }

    fn matches(&self, object: &BoardObject) -> bool {
        self.rev == object.rev
            && self.path == object.media_path
            && match &self.snapshot {
                Some(snapshot) => rendered(&object.kind) && snapshot.frame == object.frame,
                None => object.kind == Kind::Image,
            }
    }
}

#[derive(Default)]
struct Cache {
    /// How many more bytes than a window's its images may take.
    extra: usize,
    scope: Option<(u64, u64)>,
    sample: u64,
    frame: u64,
    /// What the images of `entries` and of `left` take.
    bytes: usize,
    entries: HashMap<String, Entry>,
    /// The board that `entries` are of.
    place: Option<Place>,
    /// The images of the boards that the user left, the last one last.
    left: Vec<(Place, HashMap<String, Entry>)>,
}

type Place = (Link, String);

fn release(
    image: Option<(u32, Arc<RenderImage>)>,
    bytes: &mut usize,
    drop_image: impl FnOnce(Arc<RenderImage>),
) {
    if let Some((_, image)) = image {
        *bytes -= image.as_bytes(0).unwrap().len();
        drop_image(image);
    }
}

impl Cache {
    fn sync(
        &mut self,
        scope: Option<(u64, u64)>,
        sample: u64,
        scene: Option<&Scene>,
        mut discard: impl FnMut(Option<usize>, Option<(u32, Arc<RenderImage>)>, &mut usize),
    ) {
        if scope != self.scope {
            self.scope = scope;
            for (_, entry) in self.entries.drain() {
                discard(entry.pending, entry.image, &mut self.bytes);
            }
        } else if self.sample != sample && !self.entries.is_empty() {
            if let Some(scene) = scene {
                for object in scene.on_board() {
                    if let Some(entry) = self.entries.get_mut(&object.id)
                        && entry.matches(object)
                    {
                        entry.sample = sample;
                    }
                }
            }
            self.entries.retain(|_, entry| {
                if entry.sample == sample {
                    return true;
                }
                discard(entry.pending, entry.image.take(), &mut self.bytes);
                false
            });
        }
        self.sample = sample;
    }

    /// Keeps the images of the board that the user leaves.
    fn leave(&mut self) {
        let Some(place) = self.place.take() else { return };
        let images: HashMap<_, _> =
            self.entries.extract_if(|_, entry| entry.image.is_some() && entry.snapshot.is_none()).collect();
        if !images.is_empty() {
            self.left.push((place, images));
        }
    }

    /// Shows the images again that the user left at `place`, which `scene` is now.
    fn arrive(&mut self, place: Place, scene: &Scene, drop_image: &mut impl FnMut(Arc<RenderImage>)) {
        if let Some(at) = self.left.iter().position(|(left, _)| *left == place) {
            let (_, mut images) = self.left.remove(at);
            for object in scene.on_board() {
                if images.get(&object.id).is_some_and(|entry| entry.matches(object)) {
                    let (id, entry) = images.remove_entry(&object.id).unwrap();
                    let entry = Entry {
                        sample: self.sample, again: true, missing: false, original_tiers: 0, unavailable_tiers: 0, ..entry
                    };
                    self.entries.insert(id, entry);
                }
            }
            for entry in images.into_values() {
                release(entry.image, &mut self.bytes, &mut *drop_image);
            }
        }
        self.place = Some(place);
    }

    /// Frees the images of boards that were left and that `open` no longer names.
    fn forget(&mut self, open: impl Fn(&Link, &str) -> bool, drop_image: &mut impl FnMut(Arc<RenderImage>)) {
        for (_, images) in self.left.extract_if(.., |((link, board), _)| !open(link, board)) {
            for entry in images.into_values() {
                release(entry.image, &mut self.bytes, &mut *drop_image);
            }
        }
    }

    fn observe(&mut self, object: &BoardObject, tier: u32) -> (Art, bool) {
        let Some(entry) = self.entries.get_mut(&object.id) else {
            return (Art::Static, object.media_path.is_some() || rendered(&object.kind));
        };
        entry.seen = self.frame;
        let art = match &entry.image {
            Some((_, image)) => Art::Preview(Arc::clone(image), entry.span),
            None if rendered(&object.kind) => Art::Static,
            None if entry.missing || (entry.unavailable_tiers & tier) != 0 || entry.original_tiers != 0 => Art::Failed,
            None => Art::Static,
        };
        (art, entry.wants(tier))
    }

    fn admit(
        &mut self,
        object: &BoardObject,
        slot: usize,
        reserved: usize,
        mut drop_image: impl FnMut(Arc<RenderImage>),
    ) -> bool {
        let new_entry = if let Some(entry) = self.entries.get_mut(&object.id) {
            entry.seen = self.frame;
            false
        } else {
            true
        };
        let room = CACHE_BYTES + self.extra;
        while self.bytes + reserved > room && !self.left.is_empty() {
            for entry in self.left.remove(0).1.into_values() {
                release(entry.image, &mut self.bytes, &mut drop_image);
            }
        }
        let fits = |cache: &Self| {
            cache.bytes + reserved <= room
                && (!new_entry || cache.entries.len() < CACHE_ENTRIES)
        };
        if !fits(self) {
            // Onscreen entries are pinned, so crossing the cap never makes two visible tiles
            // evict and refetch one another. Requests without room wait for a camera change.
            let evictable = |entry: &Entry| entry.seen != self.frame && entry.pending.is_none();
            let mut needed = (self.bytes + reserved).saturating_sub(room);
            let can_evict_enough = self
                .entries
                .values()
                .filter(|entry| evictable(entry))
                .any(|entry| {
                    if let Some((_, image)) = &entry.image {
                        needed = needed.saturating_sub(image.as_bytes(0).unwrap().len());
                    }
                    needed == 0
                });
            if !can_evict_enough {
                return false;
            }
            while !fits(self) {
                let oldest = self
                    .entries
                    .values()
                    .filter(|entry| evictable(entry))
                    .map(|entry| entry.seen)
                    .min()
                    .unwrap();
                let (_, entry) = self
                    .entries
                    .extract_if(|_, entry| evictable(entry) && entry.seen == oldest)
                    .next()
                    .unwrap();
                release(entry.image, &mut self.bytes, &mut drop_image);
            }
        }
        if new_entry {
            self.entries.insert(
                object.id.clone(),
                Entry {
                    path: object.media_path.clone(),
                    rev: object.rev,
                    snapshot: rendered(&object.kind).then(|| Snapshot {
                        frame: object.frame,
                        requested: Instant::now(),
                    }),
                    sample: self.sample,
                    seen: self.frame,
                    pending: Some(slot),
                    image: None,
                    span: f32::INFINITY,
                    again: false,
                    missing: false,
                    original_tiers: 0,
                    unavailable_tiers: 0,
                    failure: UNAVAILABLE,
                },
            );
        } else {
            let entry = self.entries.get_mut(&object.id).unwrap();
            entry.pending = Some(slot);
            if let Some(snapshot) = &mut entry.snapshot {
                snapshot.requested = Instant::now();
            }
        }
        true
    }

    fn finish(
        &mut self,
        id: &str,
        tier: u32,
        result: Result<Option<Arc<RenderImage>>, PreviewError>,
        drop_image: impl FnOnce(Arc<RenderImage>),
    ) -> bool {
        let entry = self.entries.get_mut(id).unwrap();
        entry.pending = None;
        // One to be read again goes even if it cannot be.
        let gone = std::mem::take(&mut entry.again) || matches!(result, Ok(Some(_)));
        release(entry.image.take_if(|_| gone), &mut self.bytes, drop_image);
        match result {
            Ok(Some(image)) => {
                self.bytes += image.as_bytes(0).unwrap().len();
                entry.image = Some((tier, image));
                return true;
            }
            Err(PreviewError::RenderGeometry) => entry.unavailable_tiers |= tier,
            _ if entry.snapshot.is_some() => {}
            Ok(None) => entry.original_tiers |= tier,
            Err(PreviewError::Transport(TransportError::Server { code, .. }))
                if code == "not_found" =>
            {
                entry.missing = true;
            }
            Err(error) => {
                entry.unavailable_tiers |= tier;
                entry.failure = failure(&error);
            }
        }
        entry.snapshot.is_none()
    }
}

type ResultImage = Result<Option<ImagePreview>, PreviewError>;

struct RenderJob {
    id: String,
    tier: u32,
    abort: Receiver<()>,
}

struct Job {
    cancel: Option<Receiver<()>>,
    outcome: Receiver<ResultImage>,
    reserved: usize,
    render: Option<RenderJob>,
}

#[derive(Default)]
pub(super) struct Images {
    pub(super) link: Option<Link>,
    cache: Cache,
    jobs: [Option<Job>; PARALLEL + 1],
    render_ready: Option<Instant>,
    /// Whether the last answer was that no app draws tiles, which holds until another one.
    no_renderer: bool,
    /// The apps on the board changed since then, so that one may.
    ask_again: bool,
}

impl Images {
    pub(super) fn sync(
        &mut self,
        scope: Option<(u64, u64)>,
        sample: u64,
        scene: Option<&Scene>,
        open: impl Fn(&Link, &str) -> bool,
        mut drop_image: impl FnMut(Arc<RenderImage>),
    ) {
        let moved = scope != self.cache.scope;
        if moved {
            (self.no_renderer, self.ask_again) = (false, false);
            self.pause();
            self.cache.leave();
        }
        self.cache
            .sync(scope, sample, scene, |pending, image, bytes| {
                if let Some(slot) = pending {
                    self.jobs[slot].as_mut().unwrap().cancel = None;
                }
                release(image, bytes, &mut drop_image);
            });
        if moved && let Some((link, scene)) = self.link.as_ref().zip(scene) {
            self.cache.arrive((link.clone(), scene.board.clone()), scene, &mut drop_image);
        }
        self.cache.forget(open, &mut drop_image);
    }

    pub(super) fn pause(&mut self) {
        if !self.jobs.iter().flatten().any(|job| job.cancel.is_some()) {
            return;
        }
        for entry in self.cache.entries.values_mut() {
            if let Some(slot) = entry.pending.take() {
                self.jobs[slot].as_mut().unwrap().cancel = None;
            }
        }
    }

    pub(super) fn idle(&self) -> bool {
        self.jobs[..PARALLEL].iter().all(Option::is_none)
    }

    pub(super) fn hold_more(&mut self, bytes: usize) {
        self.cache.extra = bytes;
    }

    /// Where the picture of the image tile `id` is in its `body` on screen, at `zoom`, and which pixel of its file
    /// is at `at`. A drawing has none.
    pub(super) fn pixel_at(&self, id: &str, body: Frame, zoom: f64, at: [f64; 2]) -> Option<(Frame, [u32; 2])> {
        let entry = self.cache.entries.get(id)?;
        let size = entry.image.as_ref()?.1.size(0);
        let span = f64::from(entry.span);
        let (w, h) = (f64::from(size.width.0), f64::from(size.height.0));
        let scale = (body.w / w).min(body.h / h).min(span * zoom);
        let (width, height) = (w * scale, h * scale);
        let frame = Frame { x: body.x + (body.w - width) / 2., y: body.y + (body.h - height) / 2., w: width, h: height };
        let pixel = |from: f64, side: f64| (from / scale * span).clamp(0., (side * span).round() - 1.) as u32;
        (span.is_finite() && frame.contains(at)).then(|| (frame, [pixel(at[0] - frame.x, w), pixel(at[1] - frame.y, h)]))
    }

    /// What a picture shows of the image tile `id`.
    pub(super) fn pictured(&self, id: &str) -> State {
        match self.cache.entries.get(id) {
            Some(entry) if entry.image.is_some() => State::Rendered,
            Some(entry) if entry.missing => State::Failed(MISSING.into()),
            Some(entry) if entry.unavailable_tiers != 0 => State::Failed(entry.failure.into()),
            Some(entry) if entry.original_tiers != 0 => State::Failed(NO_PREVIEW.into()),
            _ => State::LATE,
        }
    }

    /// Reads the file again for `id`, which keeps its picture until then. False while a read is on
    /// its way, which may have met the file as it was.
    pub(super) fn reread(&mut self, id: &str) -> bool {
        let Some(entry) = self.cache.entries.get_mut(id) else { return true };
        if entry.pending.is_some() {
            return false;
        }
        (entry.missing, entry.original_tiers, entry.unavailable_tiers) = (false, 0, 0);
        if let Some((tier, _)) = &mut entry.image {
            *tier = 0;
        }
        true
    }

    /// Why the tile of `object` does not show its image, or still shows what that was.
    pub(super) fn notice(&self, object: &BoardObject) -> Option<Notice> {
        let entry = self.cache.entries.get(&object.id).filter(|entry| entry.pending.is_none() && entry.matches(object))?;
        let says = entry.trouble()?;
        let notice = if says == NO_PREVIEW { Notice::empty(says) } else { Notice::broken(says) };
        Some(notice.about(object.media_path.clone()).retry().over(entry.image.is_some()))
    }

    pub(super) fn begin(&mut self) -> bool {
        self.cache.frame += 1;
        self.cache.scope.is_some() && self.jobs[..PARALLEL].iter().any(Option::is_none)
    }

    pub(super) fn observe(&mut self, object: &BoardObject, tier: u32) -> (Art, bool) {
        self.cache.observe(object, tier)
    }

    /// Whether no Mac app draws this page or video.
    pub(super) fn undrawn(&self, id: &str) -> bool {
        self.no_renderer || self.cache.entries.get(id)
            .is_some_and(|entry| entry.image.is_none() && entry.unavailable_tiers != 0)
    }

    /// The picture that an HTML or a video tile has now.
    pub(super) fn snapshot(&self, id: &str) -> Option<&Arc<RenderImage>> {
        self.cache.entries.get(id)?.image.as_ref().map(|(_, image)| image)
    }

    /// Whether the tile's image is on its way.
    pub(super) fn waits(&self, id: &str) -> bool {
        self.cache.entries.get(id).is_some_and(|entry| entry.pending.is_some())
    }

    /// Whether an app is being asked to draw a page or a video.
    pub(super) fn asking(&self) -> bool {
        self.jobs[RENDER_SLOT].is_some()
    }

    pub(super) fn renderer_changed(&mut self) {
        self.ask_again = true;
        self.cancel_hidden_render(|_, _| false);
    }

    fn cancel_hidden_render(&mut self, visible: impl FnOnce(&str, u32) -> bool) {
        if let Some(job) = &mut self.jobs[RENDER_SLOT]
            && let Some(render) = &job.render
            && job.cancel.is_some()
            && !visible(&render.id, render.tier)
        {
            job.cancel = None;
            self.cache.entries.get_mut(&render.id).unwrap().pending = None;
        }
    }

    fn next_snapshot<'a>(
        &self,
        visible: impl Iterator<Item = (&'a BoardObject, u32)>,
    ) -> Option<(&'a BoardObject, u32)> {
        if self.cache.scope.is_none() || (self.no_renderer && !self.ask_again) || self.jobs[RENDER_SLOT].is_some() {
            return None;
        }
        visible
            .filter(|(object, tier)| {
                // A tile without what its kind renders, such as an HTML tile without its page, has
                // nothing for the app to draw.
                object.problem().is_none()
                    && self.cache.entries.get(&object.id)
                        .is_none_or(|entry| entry.unavailable_tiers & tier == 0)
            })
            .min_by_key(|(object, _)| {
                self.cache.entries.get(&object.id)
                    .and_then(|entry| entry.snapshot.as_ref())
                    .map(|snapshot| snapshot.requested)
            })
    }

    pub(super) fn refresh(
        &mut self,
        scene: &Scene,
        tier_for: impl Fn(&BoardObject) -> Option<u32>,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) {
        if self.link.is_none() {
            return;
        }
        self.cancel_hidden_render(|id, tier| {
            scene.object(id).and_then(&tier_for) == Some(tier)
        });
        let visible = scene.objects.iter().rev().filter_map(|object| Some((object, tier_for(object)?)));
        if let Some((object, tier)) = self.next_snapshot(visible) {
            self.start_at(RENDER_SLOT, scene, object, tier, window, cx);
        }
    }

    pub(super) fn start(
        &mut self,
        scene: &Scene,
        object: &BoardObject,
        tier: u32,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) -> bool {
        if self.link.is_none() {
            return false;
        }
        let Some(slot) = self.jobs[..PARALLEL].iter().position(Option::is_none) else {
            return false;
        };
        self.start_at(slot, scene, object, tier, window, cx);
        true
    }

    /// Makes room for a job of `slot`: how much, and the picture that a tile drawn by an app has now.
    /// None if there is none.
    fn reserve(
        &mut self, slot: usize, object: &BoardObject, tier: u32, drop_image: impl FnMut(Arc<RenderImage>),
    ) -> Option<(usize, Option<Arc<RenderImage>>)> {
        let render = slot == RENDER_SLOT;
        let previous = render
            .then(|| {
                let (_, image) = self.cache.entries.get(&object.id)?.image.as_ref()?;
                Some(Arc::clone(image))
            })
            .flatten();
        // The worker can still hold the prior image after its cache entry is invalidated.
        let reserved = (tier * tier * 4) as usize
            + previous.as_ref().map_or(0, |image| image.as_bytes(0).unwrap().len());
        let total_reserved = reserved
            + self
                .jobs
                .iter()
                .flatten()
                .map(|job| job.reserved)
                .sum::<usize>();
        if !self.cache.admit(object, slot, total_reserved, drop_image) {
            return None;
        }
        // Only now an app is asked.
        self.ask_again &= !render;
        Some((reserved, previous))
    }

    fn start_at(
        &mut self,
        slot: usize,
        scene: &Scene,
        object: &BoardObject,
        tier: u32,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) {
        let render = slot == RENDER_SLOT;
        let room = self.reserve(slot, object, tier, |image| {
            let _ = window.drop_image(image);
        });
        let Some((reserved, previous)) = room else { return };
        let link = self.link.as_ref().unwrap().clone();
        let root = scene.root.clone();
        let path = object.media_path.clone();
        let svg = cx.svg_renderer();
        let board = scene.board.clone();
        let opening = scene.opening.clone();
        let frame = object.frame;
        let id = object.id.clone();
        let rev = object.rev;
        let (canceled, cancel) = channel::bounded::<()>(1);
        let (send, outcome) = channel::bounded(1);
        let (abort, render_job) = if render {
            let (sender, abort) = channel::bounded(1);
            (Some(sender), Some(RenderJob { id: id.clone(), tier, abort }))
        } else {
            (None, None)
        };
        let ready = self.render_ready;
        self.jobs[slot] = Some(Job {
            cancel: Some(cancel),
            outcome: outcome.clone(),
            reserved,
            render: render_job,
        });
        cx.background_executor()
            .spawn({
                let id = id.clone();
                async move {
                    let result = if let Some(abort) = abort {
                        if let Some(ready) = ready {
                            future::or(canceled.closed(), async {
                                Timer::at(ready).await;
                            })
                            .await;
                        }
                        let result = tile_render_preview(
                            &link, &board, &id, frame, tier, &canceled, abort.closed(),
                        ).await;
                        result.map(|frame| frame.filter(|frame| {
                            previous.as_ref().is_none_or(|last| {
                                last.size(0) != frame.size(0) || last.as_bytes(0) != frame.as_bytes(0)
                            })
                        }).map(|image| ImagePreview { image, span: f32::INFINITY, whole: false }))
                    } else {
                        match image_preview(
                            &link, &board, opening.as_deref().unwrap(), &id, rev, tier, canceled.closed(),
                        ).await {
                            Ok(None) => image_original(
                                &link, &root, path.as_deref().unwrap_or_default(), tier, &svg, canceled.closed(),
                            ).await,
                            preview => preview,
                        }
                    };
                    let _ = send.try_send(result);
                }
            })
            .detach();
        cx.spawn_in(window, async move |this, cx| {
            let result = outcome.recv().await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.sync_previews(window);
                if render {
                    viewer.refresh_snapshots(window, cx);
                }
                let images = &mut viewer.images;
                let changed = images.complete(slot, &id, tier, result, |image| {
                    let _ = window.drop_image(image);
                });
                if changed && images.cache.scope.is_some() {
                    cx.notify();
                } else if render {
                    viewer.refresh_snapshots(window, cx);
                }
            });
        })
        .detach();
    }

    fn complete(
        &mut self,
        slot: usize,
        id: &str,
        tier: u32,
        result: Result<ResultImage, channel::RecvError>,
        drop_image: impl FnOnce(Arc<RenderImage>),
    ) -> bool {
        let job = self.jobs[slot].take().unwrap();
        if slot == RENDER_SLOT {
            self.render_ready = Some(Instant::now() + REFRESH);
        }
        // A finished worker drops its sender too; only the viewer can invalidate its job.
        if job.cancel.is_none() {
            return false;
        }
        let result = result.unwrap_or(Err(PreviewError::Invalid("image preview worker closed")));
        // The viewer draws pages and videos itself from the next frame on.
        let refused = slot == RENDER_SLOT && matches!(result, Err(PreviewError::NoRenderer));
        if refused || slot == RENDER_SLOT && result.is_ok() {
            self.no_renderer = refused;
        }
        let mut tier = tier;
        if let Ok(Some(preview)) = &result {
            self.cache.entries.get_mut(id).unwrap().span = preview.span;
            if preview.whole {
                tier = u32::MAX;
            }
        }
        self.cache.finish(id, tier, result.map(|preview| preview.map(|preview| preview.image)), drop_image) || refused
    }

    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        self.link = None;
        self.pause();
        let outcomes = self.jobs.each_mut().map(|job| {
            job.as_mut().map(|job| {
                if let Some(render) = &job.render {
                    render.abort.close();
                }
                job.outcome.clone()
            })
        });
        async move {
            for outcome in outcomes.into_iter().flatten() {
                let _ = outcome.recv().await;
            }
        }
    }
}

#[cfg(test)]
#[path = "image_tiles_tests.rs"]
mod tests;
