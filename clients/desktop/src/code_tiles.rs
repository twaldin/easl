#[path = "code_interaction.rs"]
mod interaction;
pub(super) use interaction::CodeInput;
#[path = "follow_files.rs"]
mod follow_files;
pub(super) use follow_files::follow_deletion;

use super::{TILE_HEADER, Viewer, ZoomText, holds, pixels, titled, whole_rows};
use super::code_syntax::{self, Language};
use super::miniature::{Pen, Small, whole};
use super::terminal_view::NOTCH_LINES;
use follow_files::Reading;
use crate::settings;
use crate::palette::{HAIRLINE, HIGHLIGHT, INK, MUTED, OUTLINE, rgb};
use easl_desktop::{
    BoardObject, CODE_WINDOW, CodePreview, CodeRequest, Frame, Link, PreviewError, Scene,
    TransportError, code_preview,
};
use gpui::{Context, Div, FontWeight, SharedString, Window, div, prelude::*, px};
use smol::channel::{self, Receiver, Sender};
use std::{
    collections::HashMap,
    future::Future,
    marker::PhantomData,
    time::{Duration, Instant},
};

pub(super) const ROW: f64 = 16.;
const FONT: f32 = 11.;
/// As many rows as leave a window room to scroll in.
const MAX_ROWS: usize = 120;
const PREFETCH: f64 = 24.;
const PARALLEL: usize = 2;
const RETRY_INITIAL: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(4);
// Two windows per entry, each with at most 200 × 512 Unicode scalars (or 4 spaces per tab).
// Including text and row storage, 19 entries fit in 16 MiB. Wire buffers are worker-local.
const CACHE_ENTRIES: usize = 19;

#[derive(Clone, Copy)]
pub(super) struct Layout {
    pub(super) rows: Frame,
    pub(super) header: bool,
    pub(super) count: usize,
    /// The zoom that the tile is drawn at.
    pub(super) zoom: f64,
    /// How large its text is: that, times its content zoom.
    pub(super) scale: f64,
    /// Where its text begins, from the tile's top.
    pub(super) top: f64,
}

impl Layout {
    pub(super) fn row(&self) -> f64 {
        ROW * self.scale
    }

    /// The box of its text, with the line over the rows.
    pub(super) fn text(&self, object: &BoardObject) -> Div {
        let text = div().absolute().left(px(1.)).right(px(1.)).top(pixels(self.top))
            .font_family(settings::mono())
            .text_size(px(FONT * self.scale as f32))
            .line_height(pixels(self.row()));
        text.when(self.header, |text| {
            text.child(div().h(pixels(self.row())).px(pixels(8. * self.zoom)).truncate().text_color(rgb(MUTED))
                .child(ZoomText::new(object.body().unwrap().lines.join("  ·  "), self.scale as f32)))
        })
    }

    /// The part of [`Self::text`] where the rows show.
    pub(super) fn window(&self) -> Div {
        div().absolute().left_0().w_full().top(pixels(if self.header { self.row() } else { 0. }))
            .h(pixels(self.rows.h)).overflow_hidden()
    }

    /// The place there of the row `n` rows below the one that `offset` rows of scroll begin in: each
    /// from the top, as rows that follow each other would add up what their pixels round off.
    pub(super) fn place(&self, n: usize, offset: f64) -> Div {
        div().absolute().left_0().w_full().top(pixels((n as f64 - offset.fract()) * self.row())).h(pixels(self.row()))
    }

    pub(super) fn new(object: &BoardObject, frame: Frame, zoom: f64) -> Option<Self> {
        if !titled(frame, zoom) || !holds(frame, zoom, 88., 0.) {
            return None;
        }
        let header = object.body().is_some_and(|body| !body.lines.is_empty());
        let content = object.content_zoom;
        let (scale, row) = (zoom * content, ROW * zoom * content);
        let strip = if object.follow_history_present() { follow_files::STRIP } else { 0. };
        let top = (TILE_HEADER + 4. + strip) * zoom;
        let first = top + if header { row } else { 0. };
        let count = whole_rows(frame.h - 2. - first, row).min(MAX_ROWS);
        (count > 0).then_some(Self {
            rows: Frame {
                x: frame.x + 1.,
                y: frame.y + 1. + first,
                w: frame.w - 2.,
                h: count as f64 * row,
            },
            header,
            count,
            zoom,
            scale,
            top: 1. + top,
        })
    }
}

pub(super) type ResultCode = Result<CodePreview, PreviewError>;

/// What a windowed preview tile reads and paints: a code tile's source or a changes tile's diff.
pub(super) trait Source: Sized + 'static {
    const METHOD: &'static str;
    /// Server error codes that no later read of the same revision can fix.
    const PERMANENT: &'static [&'static str];
    fn notice(_: &PreviewError) -> Option<&str> {
        None
    }
    /// What else than its revision a cached window depends on; none for objects without one.
    fn key(object: &BoardObject) -> Option<u64>;
    fn tiles(viewer: &mut Viewer) -> &mut PreviewTiles<Self>;
    fn read(
        link: Link,
        read: Read,
        cancel: Sender<()>,
    ) -> impl Future<Output = ResultCode> + Send + 'static;
}

pub(super) struct Read {
    pub(super) board: String,
    pub(super) opening: String,
    pub(super) id: String,
    pub(super) rev: u64,
    pub(super) start: Option<usize>,
}

pub(super) struct CodeSource;

pub(super) type CodeTiles = PreviewTiles<CodeSource>;

impl Source for CodeSource {
    const METHOD: &'static str = "code.preview";
    const PERMANENT: &'static [&'static str] = &["not_found", "refused"];

    fn key(object: &BoardObject) -> Option<u64> {
        object.code_source
    }

    fn tiles(viewer: &mut Viewer) -> &mut PreviewTiles<Self> {
        &mut viewer.code
    }

    async fn read(link: Link, read: Read, cancel: Sender<()>) -> ResultCode {
        let request = CodeRequest {
            board: &read.board,
            opening: &read.opening,
            id: &read.id,
            rev: read.rev,
            start: read.start,
        };
        code_preview(&link, request, cancel.closed()).await
    }
}

struct Job {
    cancel: Option<Receiver<()>>,
    outcome: Receiver<ResultCode>,
}

#[derive(Clone, Copy)]
enum Retry {
    Ready(Duration),
    Backoff { until: Instant, delay: Duration },
    Blocked,
}

impl Retry {
    fn due(self, now: impl FnOnce() -> Instant) -> bool {
        matches!(self, Self::Backoff { until, .. } if now() >= until)
    }
}

struct Entry {
    version: (u64, u64),
    sample: u64,
    seen: u64,
    slot: Option<usize>,
    retry: Retry,
    // Keep the window being painted even while the target is out of reach.
    windows: [Option<CodePreview>; 2],
    target: Option<f64>,
    shown: f64,
    revealed: Option<usize>,
    direction: f64,
    notice: Option<gpui::SharedString>,
    /// Which of the tiles' reads its newest window came from.
    edition: u64,
    /// The windows show what was there before; the next read replaces them.
    reload: bool,
    follow: Option<Box<Reading>>,
}

impl Entry {
    fn new(version: (u64, u64), sample: u64, seen: u64) -> Self {
        Self {
            version,
            sample,
            seen,
            slot: None,
            retry: Retry::Ready(RETRY_INITIAL),
            windows: [None, None],
            target: None,
            shown: 0.,
            revealed: None,
            direction: 1.,
            notice: None,
            edition: 0,
            reload: false,
            follow: None,
        }
    }

    fn max_start(&self, rows: usize) -> f64 {
        self.windows[0]
            .as_ref()
            .map_or(0., |window| preview_rows(window).saturating_sub(rows) as f64)
    }

    fn next_offset(&self, delta: f64, rows: usize) -> Option<f64> {
        let max = self.max_start(rows);
        let current = self.target?.clamp(0., max);
        let next = (current + delta).clamp(0., max);
        (next != current).then_some(next)
    }

    fn scroll(&mut self, delta: f64, rows: usize) -> bool {
        let Some(next) = self.next_offset(delta, rows) else {
            return false;
        };
        self.target = Some(next);
        self.direction = delta.signum();
        true
    }

    fn position(&self, rows: usize) -> Option<(usize, f64, f64)> {
        let latest = self.windows[0].as_ref()?;
        if latest.total == 0 {
            return Some((0, 0., 0.));
        }
        let max_start = self.max_start(rows);
        let target = self
            .target
            .unwrap_or_else(|| {
                latest.highlight.map_or(latest.start - 1, |(first, last)| {
                    let context = rows.saturating_sub(last.saturating_sub(first) + 1).min(3);
                    first.saturating_sub(1 + context)
                }) as f64
            })
            .clamp(0., max_start);
        let mut closest = (0, f64::INFINITY, 0.);
        for (i, window) in self
            .windows
            .iter()
            .enumerate()
            .filter_map(|(i, w)| Some((i, w.as_ref()?)))
        {
            let [lo, hi] = limits(window, rows);
            let offset = target.clamp(lo, hi);
            let distance = (offset - target).abs();
            if distance < closest.1 {
                closest = (i, distance, offset);
            }
        }
        Some((closest.0, closest.2, target))
    }

    fn can_request(&mut self, retry_at: Option<Instant>) -> bool {
        if let Retry::Backoff { until, delay } = self.retry
            && retry_at.is_some_and(|now| now >= until)
        {
            self.retry = Retry::Ready(delay);
        }
        self.slot.is_none() && matches!(self.retry, Retry::Ready(_))
    }

    fn display(&mut self, rows: usize, retry_at: Option<Instant>) -> Option<(usize, Option<usize>)> {
        let (shown, offset, target) = self.position(rows)?;
        self.shown = offset;
        self.target = Some(target);
        if !self.can_request(retry_at) {
            return Some((shown, None));
        }
        if self.reload {
            return Some((shown, Some((target - PREFETCH).max(0.).floor() as usize + 1)));
        }
        let max_start = self.max_start(rows);
        let probe = (target + self.direction * PREFETCH).clamp(0., max_start);
        let covers = |row| {
            self.windows.iter().flatten().any(|window| {
                let [lo, hi] = limits(window, rows);
                lo <= row && row <= hi
            })
        };
        let wanted = if !covers(target) { target } else { probe };
        let request = (!covers(wanted)).then(|| {
            let bias = if self.direction > 0. {
                PREFETCH
            } else {
                CODE_WINDOW as f64 - rows as f64 - PREFETCH
            };
            (wanted - bias).max(0.).floor() as usize + 1
        });
        Some((shown, request))
    }

    fn receive(&mut self, result: ResultCode, now: Instant, permanent: &[&str]) {
        match result {
            Ok(window) => {
                self.retry = Retry::Ready(RETRY_INITIAL);
                if self.windows[0].as_ref().is_some_and(|prior| {
                    prior.total == window.total
                        && prior.highlight == window.highlight
                        && prior.truncated == window.truncated
                        && prior.binary == window.binary
                }) {
                    // Of the other windows, retain the one covering the current painted position.
                    let contains = |old: &CodePreview| {
                        old.start - 1 <= self.shown.floor() as usize
                            && self.shown < (old.start - 1 + old.lines.len()) as f64
                    };
                    if self.windows[0].as_ref().is_some_and(contains) {
                        self.windows[1] = self.windows[0].take();
                    }
                } else {
                    self.windows[1] = None;
                }
                self.windows[0] = Some(window);
                if let Some(reading) = &mut self.follow
                    && reading.flash.is_none()
                {
                    reading.flash = Some(now + follow_files::FLASH);
                }
            }
            Err(PreviewError::Transport(TransportError::Server { code, .. }))
                if permanent.contains(&code.as_str()) =>
            {
                self.retry = Retry::Blocked;
            }
            Err(_) => {
                let Retry::Ready(delay) = self.retry else {
                    unreachable!("only ready requests can run");
                };
                self.retry = Retry::Backoff {
                    until: now + delay,
                    delay: (delay * 2).min(RETRY_MAX),
                };
            }
        }
    }
}

pub(super) fn preview_rows(window: &CodePreview) -> usize {
    window.total + usize::from(window.truncated && !window.binary)
}

fn limits(window: &CodePreview, rows: usize) -> [f64; 2] {
    let lo = window.start - 1;
    let end = lo + window.lines.len();
    let end = if end == window.total { preview_rows(window) } else { end };
    [lo as f64, lo.max(end.saturating_sub(rows)) as f64]
}

pub(super) struct PreviewTiles<K> {
    pub(super) link: Option<Link>,
    scope: Option<(u64, u64, String)>,
    sample: u64,
    frame: u64,
    completion_frame: u64,
    waiting_for_slot: bool,
    unsupported: bool,
    editions: u64,
    entries: HashMap<String, Entry>,
    jobs: [Option<Job>; PARALLEL],
    pending_jump: Option<(String, usize)>,
    source: PhantomData<K>,
}

impl<K> Default for PreviewTiles<K> {
    fn default() -> Self {
        Self {
            link: None,
            scope: None,
            sample: 0,
            frame: 0,
            completion_frame: 0,
            waiting_for_slot: false,
            unsupported: false,
            editions: 0,
            entries: HashMap::new(),
            jobs: [None, None],
            pending_jump: None,
            source: PhantomData,
        }
    }
}

impl<K: Source> PreviewTiles<K> {
    pub(super) fn idle(&self) -> bool {
        self.jobs.iter().all(Option::is_none)
    }

    /// Gives the tiles that only have a new revision, each with the old and the new one.
    pub(super) fn sync(&mut self, scope: Option<(u64, u64)>, sample: u64, scene: Option<&Scene>) -> Vec<(String, u64, u64)> {
        let mut revised = Vec::new();
        let scope = scope.zip(scene.and_then(|scene| scene.opening.as_deref()));
        if self
            .scope
            .as_ref()
            .map(|(link, epoch, opening)| ((*link, *epoch), opening.as_str()))
            != scope
        {
            self.scope = scope.map(|((link, epoch), opening)| (link, epoch, opening.to_owned()));
            self.unsupported = false;
            self.entries.clear();
            self.pending_jump = None;
            for job in self.jobs.iter_mut().flatten() {
                job.cancel = None;
            }
        } else if self.sample != sample && !self.entries.is_empty() {
            if let Some(scene) = scene {
                for object in scene.on_board() {
                    let Some(entry) = self.entries.get_mut(&object.id) else { continue };
                    let Some(key) = K::key(object) else { continue };
                    let followed = object.followed_terminal().is_some();
                    if (object.rev, key) == entry.version || followed && entry.held() {
                        entry.sample = sample;
                    } else if key == entry.version.1 && !followed {
                        // Of the same source, such as after a move or a zoom: it stays where it was scrolled to.
                        entry.sample = sample;
                        revised.push((object.id.clone(), std::mem::replace(&mut entry.version.0, object.rev), object.rev));
                    }
                }
                for (id, ..) in &revised {
                    self.reload(id);
                }
            }
            self.entries.retain(|_, entry| {
                if entry.sample == sample {
                    return true;
                }
                if let Some(slot) = entry.slot {
                    self.jobs[slot].as_mut().unwrap().cancel = None;
                }
                false
            });
        }
        self.sample = sample;
        revised
    }

    pub(super) fn begin(&mut self) {
        self.frame += 1;
        self.waiting_for_slot = false;
    }

    pub(super) fn cancel_hidden(&mut self) {
        for entry in self.entries.values_mut() {
            if entry.seen != self.frame
                && let Some(slot) = entry.slot.take()
            {
                self.jobs[slot].as_mut().unwrap().cancel = None;
            }
        }
    }

    pub(super) fn pause(&mut self) {
        for entry in self.entries.values_mut() {
            if let Some(slot) = entry.slot.take() {
                self.jobs[slot].as_mut().unwrap().cancel = None;
            }
        }
    }

    pub(super) fn observe_with(
        &mut self, object: &BoardObject, layout: Layout, paint: impl FnOnce(&CodePreview, f64) -> Div,
    ) -> (Option<Div>, Option<Request>) {
        let (shown, request) = self.visible_window(object, layout);
        let body = shown.map(|(entry, window)| paint(window, entry.shown));
        let body = body.or_else(|| {
            let notice = self.entries.get(&object.id)?.notice.clone()?;
            let px = |length: f32| px(length * layout.zoom as f32);
            Some(div().px(px(8.)).pt(px(4.)).text_size(px(12.)).text_color(rgb(MUTED)).truncate()
                .child(ZoomText::new(notice, layout.zoom as f32)))
        });
        (body, request)
    }

    fn visible_window(&mut self, object: &BoardObject, layout: Layout) -> (Option<(&Entry, &CodePreview)>, Option<Request>) {
        if self.scope.is_none() || self.unsupported || K::key(object).is_none() {
            return (None, None);
        }
        let jump = self.pending_jump.as_ref()
            .filter(|(id, _)| id == &object.id).map(|(_, line)| *line);
        let near = |line: usize| line.saturating_sub(layout.count - 1).max(1);
        let Some(entry) = self.entries.get_mut(&object.id) else {
            return (None, Some(Request(jump.map(near))));
        };
        if let Some(line) = jump {
            entry.reveal(line);
            self.pending_jump = None;
        }
        entry.seen = self.frame;
        // A completion can drain queued work, but cannot kick off another retry.
        let retry_at = (self.frame != self.completion_frame).then(Instant::now);
        let Some((index, start)) = entry.display(layout.count, retry_at) else {
            return (None, entry.can_request(retry_at).then(|| Request(entry.revealed.map(near))));
        };
        let window = entry.windows[index].as_ref().unwrap();
        (Some((entry, window)), start.map(|start| Request(Some(start))))
    }

    pub(super) fn start(
        &mut self,
        scene: &Scene,
        object: &BoardObject,
        request: Request,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) -> bool {
        let Some(slot) = self.jobs.iter().position(Option::is_none) else {
            self.waiting_for_slot = true;
            return false;
        };
        if !self.entries.contains_key(&object.id) && self.entries.len() == CACHE_ENTRIES {
            let Some(oldest) = self
                .entries
                .values()
                .filter(|entry| entry.seen != self.frame && entry.slot.is_none())
                .map(|entry| entry.seen)
                .min()
            else {
                return true;
            };
            self.entries
                .extract_if(|_, entry| entry.seen == oldest && entry.slot.is_none())
                .next()
                .unwrap();
        }
        let rev = object.rev;
        let id = object.id.clone();
        let entry = self.entries.entry(id.clone()).or_insert_with(|| {
            Entry::new((rev, K::key(object).unwrap()), self.sample, self.frame)
        });
        if object.followed_terminal().is_some() && entry.follow.is_none() {
            entry.follow = Some(Box::new(Reading::new(object, &scene.board)));
        }
        let link = self.link.as_ref().unwrap().clone();
        let read = Read {
            board: scene.board.clone(),
            opening: scene.opening.clone().unwrap(),
            id: id.clone(),
            rev,
            start: request.0,
        };
        let (canceled, cancel) = channel::bounded::<()>(1);
        let (send, outcome) = channel::bounded(1);
        entry.slot = Some(slot);
        self.jobs[slot] = Some(Job {
            cancel: Some(cancel),
            outcome: outcome.clone(),
        });
        cx.background_executor()
            .spawn(async move {
                let result = K::read(link, read, canceled).await;
                let _ = send.try_send(result);
            })
            .detach();
        cx.spawn_in(window, async move |this, cx| {
            let result = outcome.recv().await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.sync_previews(window);
                if K::tiles(viewer).complete(slot, &id, result, Instant::now()) {
                    cx.notify();
                }
            });
        })
        .detach();
        true
    }

    /// Takes a worker's outcome; true when the tiles need another frame.
    pub(super) fn complete(
        &mut self,
        slot: usize,
        id: &str,
        result: Result<ResultCode, channel::RecvError>,
        now: Instant,
    ) -> bool {
        let mut repaint = self.waiting_for_slot;
        if self.jobs[slot].take().unwrap().cancel.is_some() {
            let result = result.unwrap_or(Err(PreviewError::Invalid("preview worker closed")));
            if matches!(&result, Err(PreviewError::Transport(TransportError::Server { code, message }))
                if matches!(code.as_str(), "unknown_method" | "unsupported")
                    || (code == "invalid_params"
                        && message.strip_prefix("unknown method ") == Some(K::METHOD)))
            {
                // An older host: static previews until the board opens again, with no retries.
                self.unsupported = true;
                repaint = true;
                self.entries.clear();
                for job in self.jobs.iter_mut().flatten() {
                    job.cancel = None;
                }
            } else {
                let entry = self.entries.get_mut(id).unwrap();
                entry.slot = None;
                let notice = result.as_ref().err().and_then(K::notice);
                repaint |= notice.is_some() && entry.windows[0].is_none();
                entry.notice = notice.map(|notice| super::short_line(notice).into());
                repaint |= result.is_ok();
                if result.is_ok() {
                    self.editions += 1;
                    entry.edition = self.editions;
                    if std::mem::take(&mut entry.reload) {
                        entry.windows = [None, None];
                    }
                }
                entry.receive(result, now, K::PERMANENT);
            }
        }
        if repaint && self.scope.is_some() {
            // A completion can drain queued work, but cannot kick off another retry.
            self.completion_frame = self.frame + 1;
            return true;
        }
        false
    }

    pub(super) fn can_scroll(&self, id: &str, rev: u64, delta: f64, layout: Layout) -> bool {
        let delta = delta / layout.scale;
        self.entries.get(id).is_some_and(|entry| {
            entry.version.0 == rev
                && (entry.next_offset(delta, layout.count).is_some()
                    || (delta > 0.
                        && entry.target.is_some()
                        && entry.windows[0]
                            .as_ref()
                            .is_some_and(|window| preview_rows(window) > window.total)))
        })
    }

    pub(super) fn retry_due(&self, id: &str, rev: u64) -> bool {
        self.entries
            .get(id)
            .is_some_and(|entry| entry.version.0 == rev && entry.retry.due(Instant::now))
    }

    pub(super) fn scroll(&mut self, id: &str, rev: u64, delta: f64, layout: Layout) -> bool {
        self.entries
            .get_mut(id)
            .is_some_and(|entry| entry.version.0 == rev && entry.scroll(delta / layout.scale, layout.count))
    }

    pub(super) fn anchor(
        &self,
        id: &str,
        line: f64,
        layout: impl FnOnce() -> Option<Layout>,
    ) -> Option<f64> {
        let entry = self.entries.get(id)?;
        let layout = layout()?;
        let (_, offset, _) = entry.position(layout.count)?;
        (entry.windows[0].as_ref()?.total > 0)
            .then(|| layout.rows.y + ((line - 1. - offset + 0.5) * layout.row()).clamp(0., layout.rows.h))
    }

    /// How far `delta` moves what a tile shows on a board at `zoom`, in rows of [`ROW`] pixels on
    /// screen. The content follows a finger, and a notch of a wheel is three rows of text at any zoom.
    pub(super) fn scroll_delta(delta: gpui::ScrollDelta, zoom: f64) -> f64 {
        -match delta {
            gpui::ScrollDelta::Lines(delta) => f64::from(delta.y * NOTCH_LINES) * zoom,
            gpui::ScrollDelta::Pixels(delta) => f64::from(delta.y) / ROW,
        }
    }

    /// Its rows get another size, and the one at `y` in the window stays there.
    pub(super) fn rescale(&mut self, id: &str, (from, to): (Layout, Layout), y: f64) {
        let Some(entry) = self.entries.get_mut(id) else { return };
        let Some((_, offset, _)) = entry.position(from.count) else { return };
        let row = |layout: Layout| ((y - layout.rows.y) / layout.row()).clamp(0., layout.count as f64);
        entry.target = Some((offset + row(from) - row(to)).max(0.));
    }

    /// Reads the tile again, and shows what it has in the same place until then.
    pub(super) fn reload(&mut self, id: &str) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.reload = true;
            entry.retry = Retry::Ready(RETRY_INITIAL);
            if let Some(slot) = entry.slot.take() {
                self.jobs[slot].as_mut().unwrap().cancel = None;
            }
        }
    }

    pub(super) fn reloading(&self, id: &str) -> bool {
        self.entries.get(id).is_some_and(|entry| entry.reload)
    }

    /// What the tile holds of its preview, and which read last changed that.
    pub(super) fn held_windows(&self, id: &str) -> Option<(u64, impl Iterator<Item = &CodePreview>)> {
        let entry = self.entries.get(id)?;
        entry.windows[0].as_ref()?;
        Some((entry.edition, entry.windows.iter().flatten()))
    }

    /// The first row that shows.
    pub(super) fn offset(&self, id: &str) -> Option<f64> {
        self.entries.get(id)?.target
    }

    /// Scrolls just enough to show `rows`, or as many as fit from the first.
    pub(super) fn show_rows(&mut self, id: &str, rows: std::ops::Range<usize>, count: usize) {
        if let Some(entry) = self.entries.get_mut(id)
            && let Some(at) = entry.target
        {
            let (top, bottom) = (rows.start as f64, rows.end as f64 - count as f64);
            let to = if top < at || bottom > top { top } else { at.max(bottom) };
            entry.direction = if to < at { -1. } else { 1. };
            entry.target = Some(to);
        }
    }

    pub(super) fn refresh(&mut self, id: &str) {
        if let Some(slot) = self.entries.remove(id).and_then(|entry| entry.slot) {
            self.jobs[slot].as_mut().unwrap().cancel = None;
        }
    }

    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<K> {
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

impl CodeTiles {
    pub(super) fn refresh_at(&mut self, id: &str, line: usize) {
        self.refresh(id);
        self.jump(id, line);
    }

    pub(super) fn jump(&mut self, id: &str, line: usize) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.reveal(line);
        } else {
            self.pending_jump = Some((id.to_owned(), line));
        }
    }

    pub(super) fn observe_code(
        &mut self, object: &BoardObject, layout: Layout, input: &CodeInput, cx: Option<&Context<Viewer>>,
    ) -> (Option<Div>, Option<Request>) {
        let held = cx.is_some_and(|cx| self.prepare_follow(object, cx));
        let (shown, request) = self.visible_window(object, layout);
        let show_strip = cx.filter(|_| object.follow_history_present());
        let body = shown.map(|(entry, window)| {
            paint(object, layout, window, entry.shown, Some(entry), Some(input))
        });
        let body = if let Some(cx) = show_strip {
            let range = shown.and_then(|(_, window)| window.highlight.map(|(a, b)| [a, b]));
            let reading = self.entries.get(&object.id).and_then(|entry| entry.follow.as_ref());
            let places = reading.map_or(&[][..], |reading| reading.history.as_slice());
            let title = reading.map_or_else(|| object.title(), |reading| reading.title.as_str());
            let strip = follow_files::strip(object, places, held, (title, range), layout.zoom as f32, cx);
            Some(div().absolute().top_0().left_0().size_full().child(strip).children(body))
        } else {
            body
        };
        (body, if held { None } else { request })
    }
}

impl CodeTiles {
    /// Draws the code in the picture of its tile.
    pub(super) fn draw_code(&mut self, object: &BoardObject, pen: &mut Pen<'_>) -> Small<Request> {
        self.draw_small(object, pen, |window, offset, layout, pen| draw_small(object, window, offset, layout, pen))
    }
}

impl<K: Source> PreviewTiles<K> {
    /// Draws what `draw` makes of the rows that the tile shows in its picture.
    pub(super) fn draw_small(
        &mut self, object: &BoardObject, pen: &mut Pen<'_>, draw: impl FnOnce(&CodePreview, f64, Layout, &mut Pen<'_>),
    ) -> Small<Request> {
        let Some(layout) = Layout::new(object, whole(object), 1.) else { return Small::Drawn };
        let (shown, request) = self.visible_window(object, layout);
        if let Some((entry, window)) = shown {
            draw(window, entry.shown, layout, pen);
            return Small::Drawn;
        }
        let entry = self.entries.get(&object.id);
        let blocked = entry.is_some_and(|entry| !matches!(entry.retry, Retry::Ready(_)));
        if blocked || self.scope.is_none() || self.unsupported || K::key(object).is_none() {
            let style = pen.style(false, FontWeight::NORMAL, [12., ROW], MUTED);
            let lines = object.body().map_or(&[][..], |body| &body.lines);
            let notice = entry.and_then(|entry| entry.notice.as_deref());
            for (n, line) in notice.into_iter().chain(lines.iter().map(|line| &**line)).enumerate() {
                pen.words(line.to_owned(), style, [9., layout.top + n as f64 * ROW], layout.rows.w - 16., 1);
            }
            return Small::Drawn;
        }
        Small::Waits(request)
    }
}

fn draw_small(object: &BoardObject, window: &CodePreview, offset: f64, layout: Layout, pen: &mut Pen<'_>) {
    let (scale, row) = (layout.scale, layout.row());
    let style = pen.style(true, FontWeight::NORMAL, [f64::from(FONT) * scale, row], MUTED);
    let room = layout.rows.w - 16.;
    if layout.header {
        pen.words(object.body().unwrap().lines.join("  ·  "), style, [9., layout.top], room, 1);
    }
    if window.total == 0 {
        return pen.words(if window.binary { "Binary file" } else { "Empty file" }, style, [9., layout.rows.y], room, 1);
    }
    let first = offset.floor() as usize + 1;
    let language = Language::of(object.title());
    let gutter = f64::from(gutter(window.total)) * scale;
    pen.fill(Frame { x: gutter, w: 1., h: layout.rows.h, ..layout.rows }, HAIRLINE);
    for line in first..first + layout.count {
        let Some(text) = line.checked_sub(window.start).and_then(|index| window.lines.get(index)) else { break };
        let y = layout.rows.y + (line - first) as f64 * row;
        if window.highlight.is_some_and(|(from, to)| (from..=to).contains(&line)) {
            pen.fill(Frame { y, h: row, ..layout.rows }, HIGHLIGHT);
            pen.fill(Frame { y, w: 2., h: row, ..layout.rows }, OUTLINE);
        }
        let number = SharedString::from(line.to_string());
        let run = (number.len(), style.font, MUTED);
        pen.runs(number, vec![run], style, [1., y], gutter - 8., 1, 1.);
        let runs = code_syntax::runs(text, language, style.font);
        pen.runs(text.clone(), runs, style, [1. + gutter + 8., y], layout.rows.w - gutter - 16., 1, 0.);
    }
}

impl Entry {
    fn reveal(&mut self, line: usize) {
        self.revealed = Some(line);
        let target = line.saturating_sub(1) as f64;
        self.target = Some(target);
        self.direction = if target > self.shown { 1. } else { -1. };
    }
}

pub(super) struct Request(Option<usize>);

#[cfg(test)]
impl<K: Source> PreviewTiles<K> {
    /// Admits `object` with a worker in a free slot, as `start` does, without spawning it.
    pub(super) fn pending(&mut self, object: &BoardObject) -> usize {
        let slot = self.jobs.iter().position(Option::is_none).unwrap();
        let (sample, frame) = (self.sample, self.frame);
        let entry = self.entries.entry(object.id.clone()).or_insert_with(|| {
            Entry::new((object.rev, K::key(object).unwrap()), sample, frame)
        });
        entry.slot = Some(slot);
        let (_, cancel) = channel::bounded(1);
        let (_, outcome) = channel::bounded(1);
        self.jobs[slot] = Some(Job { cancel: Some(cancel), outcome });
        slot
    }
}

fn gutter(total: usize) -> f32 {
    12. + f32::from(total.ilog10().max(3) as u8 + 1) * 7.
}

fn paint(
    object: &BoardObject, layout: Layout, window: &CodePreview, offset: f64,
    entry: Option<&Entry>, input: Option<&CodeInput>,
) -> Div {
    let scale = layout.scale as f32;
    let side = pixels(8. * layout.zoom);
    let mut code = layout.text(object);
    if window.total == 0 {
        return code.child(div().px(side).text_color(rgb(MUTED)).child(ZoomText::new(if window.binary {
            "Binary file"
        } else {
            "Empty file"
        }, scale)));
    }
    let first = offset.floor() as usize + 1;
    let gutter = gutter(window.total) * scale;
    let rev = entry.map_or(object.rev, |entry| entry.version.0);
    let title = entry.and_then(|entry| entry.follow.as_ref())
        .map_or_else(|| object.title(), |reading| reading.title.as_str());
    let language = Language::of(title);
    let revealed = entry.and_then(|entry| entry.revealed).map(|line| line.min(window.total));
    let edits = object.follow_edits().filter(|_| rev == object.rev
        && entry.and_then(|entry| entry.follow.as_ref()?.flash).is_some_and(|until| until > Instant::now()));
    code = code.child(
        layout.window().children(
            (first..first + layout.count + usize::from(offset.fract() > 0.)).filter_map(|line| {
                let place = || layout.place(line - first, offset);
                if line == window.total + 1 && line <= preview_rows(window) {
                    return Some(
                        place()
                            .px(side)
                            .truncate()
                            .text_color(rgb(MUTED))
                            .child(ZoomText::new("Source cut at preview limit", scale)),
                    );
                }
                let text = window.lines.get(line - window.start)?;
                let marked = revealed == Some(line) || window
                    .highlight
                    .is_some_and(|(a, b)| (a..=b).contains(&line));
                let edited = edits.is_some_and(|edits| if edits.is_empty() {
                    window.highlight.is_none_or(|(a, b)| (a..=b).contains(&line))
                } else {
                    let at = edits.partition_point(|&[start, _]| start <= line);
                    at > 0 && line <= edits[at - 1][1]
                });
                let (selected, found) = input.map_or((None, None), |input| {
                    input.style(&object.id, rev, line, text)
                });
                let row = place().flex().when(marked || edited, |row| {
                    row.bg(rgb(HIGHLIGHT)).child(
                        div()
                            .absolute()
                            .left_0()
                            .w(pixels(if edited { 3. } else { 2. } * layout.zoom))
                            .h_full()
                            .bg(rgb(if edited { MUTED } else { OUTLINE })),
                    )
                });
                Some(
                    row.child(
                        div()
                            .w(px(gutter))
                            .flex_none()
                            .pr(side)
                            .text_right()
                            .border_r_1()
                            .border_color(rgb(HAIRLINE))
                            .text_color(rgb(MUTED))
                            .child(ZoomText::new(line.to_string(), scale)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(side)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(rgb(INK))
                            .child(code_syntax::styled(text.clone(), language, selected, found, scale)),
                    ),
                )
            }),
        ),
    );
    code.children(input.and_then(|input| input.bar(&object.id, rev, layout)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(start: usize) -> CodePreview {
        CodePreview {
            start,
            total: 800,
            lines: vec!["source".into(); CODE_WINDOW],
            highlight: Some((153, 154)),
            binary: false,
            truncated: false,
            changes: None,
        }
    }

    fn rows(count: usize) -> Layout {
        let rows = Frame { x: 0., y: 0., w: 200., h: ROW * count as f64 };
        Layout { rows, header: false, count, zoom: 1., scale: 1., top: 0. }
    }

    #[test]
    fn a_point_of_the_board_is_on_the_same_line_of_code_at_every_zoom() {
        let object: BoardObject = serde_json::from_str(&serde_json::json!({
            "id": "obj_code", "type": "code", "rev": 1, "z": 0,
            "frame": {"x": 30, "y": 50, "w": 300, "h": 200},
            "props": {"path": "source.rs", "contentZoom": 1.25},
        }).to_string()).unwrap();
        let at = |zoom| {
            let frame = Frame { x: 30. * zoom, y: 50. * zoom, w: 300. * zoom, h: 200. * zoom };
            Layout::new(&object, frame, zoom).unwrap()
        };
        let natural = at(1.);
        let mut entry = Entry::new((1, 1), 1, 1);
        entry.receive(Ok(window(1)), Instant::now(), CodeSource::PERMANENT);
        entry.target = Some(40.5);
        entry.display(natural.count, None);
        let mut code = CodeTiles::default();
        code.entries.insert("obj_code".into(), entry);
        for zoom in [0.35, 0.5, 0.75, 1., 2.] {
            let layout = at(zoom);
            assert_eq!(layout.count, natural.count, "{zoom}");
            for n in 1..natural.count {
                // The middle of the row painted `n` rows below the one that is half scrolled away.
                let point = [natural.rows.x + 40., natural.rows.y + n as f64 * natural.row()].map(|side| side * zoom);
                assert_eq!(code.row_at("obj_code", layout, point).map(|(line, _)| line), Some(41 + n), "{zoom}");
            }
        }
    }

    #[test]
    fn pending_adjacent_window_keeps_rows_at_the_boundary_and_then_catches_up() {
        let mut tile = Entry::new((1, 1), 1, 1);
        let now = Instant::now();
        tile.receive(Ok(window(150)), now, CodeSource::PERMANENT);
        assert_eq!(tile.display(12, None), Some((0, None)));
        assert_eq!(tile.shown, 149.);
        tile.scroll(181.25, 12);
        let requested = tile.display(12, None).unwrap().1.unwrap();
        tile.slot = Some(0);
        tile.scroll(20.25, 12);
        assert_eq!(tile.display(12, None), Some((0, None)));
        assert_eq!(tile.shown, 337.);
        tile.slot = None;
        tile.receive(Ok(window(requested)), now, CodeSource::PERMANENT);
        assert_eq!(tile.display(12, None), Some((0, None)));
        assert_eq!(tile.shown, 350.5);
        tile.scroll(-100., 12);
        assert_eq!(tile.display(12, None).unwrap().0, 1);
        assert_eq!(tile.shown, 250.5);
    }

    #[test]
    fn code_stays_where_it_was_scrolled_to_as_its_tile_zooms_or_moves() {
        let board = |rev: u64, props: serde_json::Value| Scene::from_snapshot(serde_json::from_str(&serde_json::json!({
            "board": "brd_code", "root": "/r", "revision": rev, "opening": "one", "objects": [{
                "id": "obj_code", "type": "code", "rev": rev, "z": 0,
                "frame": {"x": 0, "y": 0, "w": 300, "h": 400}, "props": props,
            }],
        }).to_string()).unwrap());
        let [small, large] = [1., 1.5].map(|zoom| {
            let board = board(1, serde_json::json!({"path": "source.rs", "zoom": zoom}));
            Layout::new(&board.objects[0], board.objects[0].frame, 1.).unwrap()
        });
        let first = board(1, serde_json::json!({"path": "source.rs"}));
        let mut code = CodeTiles::default();
        code.sync(Some((1, 1)), 1, Some(&first));
        let slot = code.pending(&first.objects[0]);
        code.complete(slot, "obj_code", Ok(Ok(window(1))), Instant::now());
        code.visible_window(&first.objects[0], small);
        assert!(code.scroll("obj_code", 1, 4.5, small));
        let before = code.offset("obj_code").unwrap();

        // The row under the pointer stays there, and then the board has the zoom.
        let y = small.rows.y + 100.;
        code.rescale("obj_code", (small, large), y);
        let after = code.offset("obj_code").unwrap();
        let under = |offset: f64, layout: Layout| offset + (y - layout.rows.y) / layout.row();
        assert!((under(before, small) - under(after, large)).abs() < 1e-9);
        let zoomed = board(2, serde_json::json!({"path": "source.rs", "zoom": 1.5}));
        assert_eq!(code.sync(Some((1, 1)), 2, Some(&zoomed)), [("obj_code".to_owned(), 1, 2)]);
        let (shown, request) = code.visible_window(&zoomed.objects[0], large);
        assert!(shown.is_some_and(|(entry, _)| entry.shown == after) && request.is_some());

        let other = board(3, serde_json::json!({"path": "other.rs", "zoom": 1.5}));
        assert!(code.sync(Some((1, 1)), 3, Some(&other)).is_empty());
        assert_eq!(code.offset("obj_code"), None);
    }

    #[test]
    fn fresh_scroll_at_an_edge_can_hand_back_to_canvas() {
        let mut tile = Entry::new((1, 1), 1, 1);
        let now = Instant::now();
        tile.receive(Ok(window(1)), now, CodeSource::PERMANENT);
        tile.target = Some(0.);
        assert_eq!(tile.next_offset(-4., 12), None);
        assert_eq!(tile.next_offset(4., 12), Some(4.));
        tile.receive(
            Ok(CodePreview {
                start: 1,
                total: 3,
                lines: vec!["source".into(); 3],
                highlight: None,
                binary: false,
                truncated: false,
                changes: None,
            }),
            now,
            CodeSource::PERMANENT,
        );
        tile.display(12, None);
        assert_eq!(tile.next_offset(4., 12), None);
    }

    fn server_failure(code: &str) -> ResultCode {
        Err(TransportError::Server {
            code: code.into(),
            message: String::new(),
        }
        .into())
    }

    fn check_fresh_location(stale: ResultCode) {
        let object = |id| serde_json::from_str::<BoardObject>(&serde_json::json!({
            "id": id, "type": "code", "rev": 1, "z": 0,
            "frame": {"x": 0, "y": 0, "w": 300, "h": 200},
            "props": {"path": "source.rs"},
        }).to_string()).unwrap();
        let tile = object("obj_source");
        let other = object("obj_other");
        let layout = rows(2);
        let input = CodeInput::default();
        let now = Instant::now();
        let preview = |start, total, lines| CodePreview {
            start, total, lines, highlight: None, binary: false, truncated: false, changes: None,
        };

        let mut code = CodeTiles { scope: Some((1, 1, "opening".into())), ..Default::default() };
        let slot = code.pending(&other);
        code.complete(slot, &other.id, Ok(Ok(preview(1, 1, vec!["other".into()]))), now);
        let slot = code.pending(&tile);
        code.complete(slot, &tile.id, Ok(stale), now);
        assert!(code.observe_code(&tile, layout, &input, None).1.is_none());
        let late = code.pending(&tile);

        code.refresh_at(&tile.id, 3);
        let (shown, request) = code.observe_code(&tile, layout, &input, None);
        assert!(shown.is_none());
        let start = request.unwrap().0.unwrap();
        assert_eq!(start, 2);
        assert!(code.observe_code(&other, layout, &input, None).0.is_some());
        let slot = code.pending(&tile);
        code.complete(late, &tile.id, Ok(server_failure("not_found")), now);
        code.complete(slot, &tile.id, Ok(Ok(preview(start, 3, vec!["second".into(), "now readable".into()]))), now);
        assert!(code.observe_code(&tile, layout, &input, None).0.is_some());
        let (entry, window) = code.visible_window(&tile, layout).0.unwrap();
        assert_eq!(entry.revealed, Some(3));
        assert_eq!(entry.shown, 1.);
        assert_eq!(window.lines[3 - window.start], "now readable");
    }

    #[test]
    fn validated_reuse_reads_past_cached_eof_without_a_revision_change() {
        check_fresh_location(Ok(CodePreview {
            start: 1, total: 1, lines: vec!["original".into()],
            highlight: None, binary: false, truncated: false, changes: None,
        }));
    }

    #[test]
    fn validated_reuse_reopens_a_cached_missing_source_without_a_revision_change() {
        check_fresh_location(server_failure("not_found"));
    }

    #[test]
    fn missing_and_refused_previews_do_not_retry() {
        let now = Instant::now();
        for code in ["not_found", "refused"] {
            let mut tile = Entry::new((1, 1), 1, 1);
            tile.receive(server_failure(code), now, CodeSource::PERMANENT);
            assert_eq!(tile.display(12, Some(now + RETRY_MAX)), None);
            assert!(!tile.can_request(Some(now + RETRY_MAX)));
        }
    }

    #[test]
    fn transient_failures_keep_displayed_rows_and_retry_only_on_observation() {
        let now = Instant::now();
        let mut tile = Entry::new((1, 1), 1, 1);
        tile.receive(Ok(window(1)), now, CodeSource::PERMANENT);
        tile.display(12, None);
        tile.receive(Ok(window(150)), now, CodeSource::PERMANENT);
        tile.display(12, None);
        assert!(tile.scroll(260., 12));
        let requested = tile.display(12, None).unwrap().1.unwrap();
        let mut failed = now;
        for (result, delay) in [
            (server_failure("timeout"), RETRY_INITIAL),
            (server_failure("unreadable"), 2 * RETRY_INITIAL),
            (
                Err(TransportError::Io {
                    action: "read preview",
                    source: std::io::ErrorKind::ConnectionReset.into(),
                }
                .into()),
                4 * RETRY_INITIAL,
            ),
            (server_failure("canceled"), 8 * RETRY_INITIAL),
            (Err(PreviewError::Invalid("invalid preview")), RETRY_MAX),
            (server_failure("internal"), RETRY_MAX),
        ] {
            tile.receive(result, failed, CodeSource::PERMANENT);
            let due = failed + delay;
            assert_eq!(tile.display(12, None), Some((0, None)));
            assert_eq!(
                tile.display(12, Some(due - Duration::from_millis(1))),
                Some((0, None))
            );
            assert_eq!(tile.shown, 337.);
            assert_eq!(tile.display(12, Some(due)), Some((0, Some(requested))));
            failed = due;
        }
        tile.receive(Ok(window(requested)), failed, CodeSource::PERMANENT);
        assert_eq!(tile.display(12, None), Some((0, None)));
        assert_eq!(tile.shown, 409.);
    }

    #[test]
    fn fresh_code_scroll_requires_current_revision_and_stops_at_truncation() {
        let mut code = CodeTiles::default();
        let layout = rows(1);
        let mut tile = Entry::new((2, 1), 1, 1);
        tile.receive(Ok(CodePreview {
            start: 1,
            total: 1,
            lines: vec!["source".into()],
            highlight: None,
            binary: false,
            truncated: true,
            changes: None,
        }), Instant::now(), CodeSource::PERMANENT);
        tile.display(layout.count, None);
        code.entries.insert("tile".into(), tile);

        for zoom in [0.35, 1., 2.] {
            let notch = CodeTiles::scroll_delta(gpui::ScrollDelta::Lines(gpui::point(0., -3. / NOTCH_LINES)), zoom);
            assert!((notch / zoom - 3.).abs() < 1e-9, "a notch of a wheel moves other than three rows at {zoom}");
        }
        assert!(!code.can_scroll("tile", 3, 1., layout));
        assert!(!code.scroll("tile", 3, 1., layout));
        assert!(code.can_scroll("tile", 2, 1., layout));
        assert!(code.scroll("tile", 2, 1., layout));
        let tile = code.entries.get_mut("tile").unwrap();
        assert_eq!(tile.display(layout.count, None), Some((0, None)));
        assert_eq!(tile.shown, 1.);
        assert!(code.can_scroll("tile", 2, 1., layout));
        assert!(!code.scroll("tile", 2, 1., layout));
        assert!(code.scroll("tile", 2, -1., layout));
    }
}
