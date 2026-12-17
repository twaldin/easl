use super::Viewer;
use easl_desktop::{BoardObject, Frame, Kind, Link, PreviewError, Scene, TransportError, image_preview, tile_render_preview};
use gpui::{
    Bounds, Canvas, Context, Corners, RenderImage, Window, canvas, point, prelude::*, px, size,
};
use smol::channel::{self, Receiver};
use std::{collections::HashMap, sync::Arc};

const CACHE_BYTES: usize = 64 * 1024 * 1024;
const CACHE_ENTRIES: usize = 256;
const PARALLEL: usize = 2;

pub(super) fn tier(body: Frame, scale: f32) -> u32 {
    let extent = body.w.max(body.h) * f64::from(scale);
    [128, 256, 512, 1024, 2048]
        .into_iter()
        .find(|&side| f64::from(side) >= extent)
        .unwrap_or(2048)
}

pub(super) fn rendered(kind: &Kind) -> bool {
    matches!(kind, Kind::Html | Kind::Video)
}

#[derive(Default)]
pub(super) enum Art {
    #[default]
    Static,
    Preview(Arc<RenderImage>),
    Fallback(&'static str),
}

pub(super) fn paint(image: Arc<RenderImage>, body: Frame) -> Canvas<()> {
    paint_presented(image, body, |_| {})
}

pub(super) fn paint_presented(
    image: Arc<RenderImage>,
    body: Frame,
    presented: impl FnOnce(bool) + 'static,
) -> Canvas<()> {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let pixels = image.size(0);
            let (w, h) = (pixels.width.0 as f32, pixels.height.0 as f32);
            let scale = (f32::from(bounds.size.width) / w).min(f32::from(bounds.size.height) / h);
            let image_size = size(px(w * scale), px(h * scale));
            let fit = Bounds::new(
                point(
                    bounds.origin.x + (bounds.size.width - image_size.width) / 2.,
                    bounds.origin.y + (bounds.size.height - image_size.height) / 2.,
                ),
                image_size,
            );
            let corners = Corners {
                bottom_left: px(7.),
                bottom_right: px(7.),
                ..Corners::default()
            };
            presented(window.paint_image(bounds, fit, corners, image, 0, false).is_ok());
        },
    )
    .absolute()
    .left(px(body.x as f32))
    .top(px(body.y as f32))
    .w(px(body.w as f32))
    .h(px(body.h as f32))
}

struct Entry {
    path: Option<String>,
    rev: u64,
    sample: u64,
    seen: u64,
    pending: Option<usize>,
    image: Option<(u32, Arc<RenderImage>)>,
    missing: bool,
    // The tier sizes are powers of two, so each size is also its own flag.
    original_tiers: u32,
    unavailable_tiers: u32,
}

impl Entry {
    fn wants(&self, tier: u32) -> bool {
        self.pending.is_none()
            && !self.missing
            && ((self.original_tiers | self.unavailable_tiers) & tier) == 0
            && self.image.as_ref().is_none_or(|(cached, _)| *cached < tier)
    }

    fn matches(&self, object: &BoardObject) -> bool {
        self.rev == object.rev && self.path == object.image_path
    }
}

#[derive(Default)]
struct Cache {
    scope: Option<(u64, u64)>,
    sample: u64,
    frame: u64,
    bytes: usize,
    entries: HashMap<String, Entry>,
}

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

    fn observe(&mut self, object: &BoardObject, tier: u32) -> (Art, bool) {
        let Some(entry) = self.entries.get_mut(&object.id) else {
            return (Art::Static, object.image_path.is_some() || rendered(&object.kind));
        };
        entry.seen = self.frame;
        let art = match &entry.image {
            Some((_, image)) => Art::Preview(Arc::clone(image)),
            None if rendered(&object.kind) => Art::Static,
            None if entry.missing => Art::Fallback("Image file not found"),
            None if (entry.unavailable_tiers & tier) != 0 => {
                Art::Fallback("Image preview unavailable")
            }
            None if entry.original_tiers != 0 => Art::Fallback("No image preview"),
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
        let new_entry = !self.entries.contains_key(&object.id);
        let fits = |cache: &Self| {
            cache.bytes + reserved <= CACHE_BYTES
                && (!new_entry || cache.entries.len() < CACHE_ENTRIES)
        };
        if !fits(self) {
            // Onscreen entries are pinned, so crossing the cap never makes two visible tiles
            // evict and refetch one another. Requests without room wait for a camera change.
            let evictable = |entry: &Entry| entry.seen != self.frame && entry.pending.is_none();
            let mut needed = (self.bytes + reserved).saturating_sub(CACHE_BYTES);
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
                    path: object.image_path.clone(),
                    rev: object.rev,
                    sample: self.sample,
                    seen: self.frame,
                    pending: Some(slot),
                    image: None,
                    missing: false,
                    original_tiers: 0,
                    unavailable_tiers: 0,
                },
            );
        } else {
            self.entries.get_mut(&object.id).unwrap().pending = Some(slot);
        }
        true
    }

    fn finish(
        &mut self,
        id: &str,
        tier: u32,
        result: Result<Option<Arc<RenderImage>>, PreviewError>,
        drop_image: impl FnOnce(Arc<RenderImage>),
    ) {
        let entry = self.entries.get_mut(id).unwrap();
        entry.pending = None;
        match result {
            Ok(Some(image)) => {
                release(entry.image.take(), &mut self.bytes, drop_image);
                self.bytes += image.as_bytes(0).unwrap().len();
                entry.image = Some((tier, image));
            }
            Ok(None) => entry.original_tiers |= tier,
            Err(PreviewError::Transport(TransportError::Server { code, .. }))
                if code == "not_found" =>
            {
                entry.missing = true;
            }
            Err(_) => entry.unavailable_tiers |= tier,
        }
    }
}

type ResultImage = Result<Option<Arc<RenderImage>>, PreviewError>;

struct Job {
    cancel: Option<Receiver<()>>,
    outcome: Receiver<ResultImage>,
    reserved: usize,
}

#[derive(Default)]
pub(super) struct Images {
    pub(super) link: Option<Link>,
    cache: Cache,
    jobs: [Option<Job>; PARALLEL],
}

impl Images {
    pub(super) fn sync(
        &mut self,
        scope: Option<(u64, u64)>,
        sample: u64,
        scene: Option<&Scene>,
        mut drop_image: impl FnMut(Arc<RenderImage>),
    ) {
        self.cache
            .sync(scope, sample, scene, |pending, image, bytes| {
                if let Some(slot) = pending {
                    self.jobs[slot].as_mut().unwrap().cancel = None;
                }
                release(image, bytes, &mut drop_image);
            });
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

    pub(super) fn begin(&mut self) -> bool {
        self.cache.frame += 1;
        self.cache.scope.is_some() && self.jobs.iter().any(Option::is_none)
    }

    pub(super) fn observe(&mut self, object: &BoardObject, tier: u32) -> (Art, bool) {
        self.cache.observe(object, tier)
    }

    pub(super) fn start(
        &mut self,
        scene: &Scene,
        object: &BoardObject,
        tier: u32,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) -> bool {
        let Some(slot) = self.jobs.iter().position(Option::is_none) else {
            return false;
        };
        let reserved = (tier * tier * 4) as usize;
        let total_reserved = reserved
            + self
                .jobs
                .iter()
                .flatten()
                .map(|job| job.reserved)
                .sum::<usize>();
        if !self.cache.admit(object, slot, total_reserved, |image| {
            let _ = window.drop_image(image);
        }) {
            return true;
        }
        let link = self.link.as_ref().unwrap().clone();
        let board = scene.board.clone();
        let opening = scene.opening.clone();
        let frame = object.frame;
        let rendered = rendered(&object.kind);
        let id = object.id.clone();
        let rev = object.rev;
        let (canceled, cancel) = channel::bounded::<()>(1);
        let (send, outcome) = channel::bounded(1);
        self.jobs[slot] = Some(Job {
            cancel: Some(cancel),
            outcome: outcome.clone(),
            reserved,
        });
        cx.background_executor()
            .spawn({
                let id = id.clone();
                async move {
                    let result = if rendered {
                        tile_render_preview(&link, &board, &id, frame, tier, canceled.closed()).await
                    } else {
                        image_preview(&link, &board, opening.as_deref().unwrap(), &id, rev, tier, canceled.closed()).await
                    };
                    let _ = send.try_send(result);
                }
            })
            .detach();
        cx.spawn_in(window, async move |this, cx| {
            let result = outcome.recv().await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.sync_previews(window);
                let images = &mut viewer.images;
                images.complete(slot, &id, tier, result, |image| {
                    let _ = window.drop_image(image);
                });
                if images.cache.scope.is_some() {
                    cx.notify();
                }
            });
        })
        .detach();
        true
    }

    fn complete(
        &mut self,
        slot: usize,
        id: &str,
        tier: u32,
        result: Result<ResultImage, channel::RecvError>,
        drop_image: impl FnOnce(Arc<RenderImage>),
    ) {
        // A finished worker drops its sender too; only the viewer can invalidate its job.
        if self.jobs[slot].take().unwrap().cancel.is_some() {
            let result = result.unwrap_or(Err(PreviewError::Invalid("image preview worker closed")));
            self.cache.finish(id, tier, result, drop_image);
        }
    }

    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        let outcomes = self.jobs.each_mut().map(|job| {
            job.as_mut().map(|job| {
                job.cancel = None;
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
