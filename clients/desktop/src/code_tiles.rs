#[path = "code_interaction.rs"]
mod interaction;
#[path = "code_find.rs"]
mod find;
pub(super) use interaction::CodeInput;
#[path = "follow_files.rs"]
mod follow_files;
pub(super) use follow_files::{STRIP as FOLLOW_STRIP, follow_deletion};

use super::board_picture::State;
use super::{TILE_HEADER, Viewer, ZoomText, holds, pixels, titled, whole_rows};
use super::changes_actions::wrap;
use super::code_syntax::{self, Language};
use super::miniature::{Pen, Small, whole};
use super::terminal_view::NOTCH_LINES;
use super::tile_notice::Notice;
use follow_files::Reading;
use crate::settings;
use crate::palette::{HAIRLINE, HIGHLIGHT, INK, MUTED, OUTLINE, rgb, tint};
use easl_desktop::{
    BoardObject, CODE_WINDOW, CodePreview, CodeRequest, Frame, Link, PreviewError, Scene,
    TransportError, code_preview,
};
use gpui::{Context, Div, FontWeight, SharedString, Window, WindowTextSystem, div, prelude::*, px};
use smol::channel::{self, Receiver, Sender};
use std::{
    collections::HashMap,
    future::Future,
    marker::PhantomData,
    ops::Range,
    time::{Duration, Instant},
};

pub(super) const ROW: f64 = 16.;
pub(super) const FONT: f32 = 12.;
/// As many rows as leave a window room to scroll in.
const MAX_ROWS: usize = 120;
const PREFETCH: f64 = 24.;
const LEAST_COLUMNS: f64 = 8.;
const PARALLEL: usize = 2;
const RETRY_INITIAL: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(4);
/// The wait after a read that failed from which on the tile says so.
const SILENT: Duration = Duration::from_secs(1);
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

    /// How many characters `advance` wide at 100% fit beside the numbers of `total` lines: as many at
    /// every zoom of the board.
    fn columns(&self, advance: f64, total: usize) -> usize {
        let content = self.scale / self.zoom;
        let room = (self.rows.w + 2.) / self.zoom - 18. - f64::from(gutter(total)) * content;
        (room / (advance * content) + 1e-6).max(LEAST_COLUMNS) as usize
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

/// What a windowed preview tile reads and paints.
pub(super) trait Source: Sized + 'static {
    const METHOD: &'static str;
    /// Server error codes that no later read of the same revision can fix.
    const PERMANENT: &'static [&'static str];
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
    /// Why its last read gave nothing.
    trouble: Option<&'static str>,
    // Keep the window being painted even while the target is out of reach.
    windows: [Option<CodePreview>; 2],
    target: Option<f64>,
    shown: f64,
    revealed: Option<usize>,
    direction: f64,
    /// The windows show what was there before; the next read replaces them.
    reload: bool,
    follow: Option<Box<Reading>>,
    /// How many characters fit in a row.
    columns: usize,
    /// Each line of the windows that is longer, counted from 0: where its other rows begin, and how many
    /// columns those are set in.
    wraps: HashMap<usize, (Vec<usize>, usize)>,
}

/// One row of the text: a line, counted from 1, or a part of one that has several.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Row {
    line: usize,
    bytes: Range<usize>,
    /// How many columns it is set in.
    pub(super) indent: usize,
}

impl Row {
    /// What it shows of `text`, which is its line.
    pub(super) fn text(&self, text: &SharedString) -> SharedString {
        if self.bytes == (0..text.len()) {
            text.clone()
        } else {
            format!("{:1$}{2}", "", self.indent, &text[self.bytes.clone()]).into()
        }
    }

    /// The byte of its line at `at` in what it shows.
    fn byte(&self, at: usize) -> usize {
        self.bytes.start + at.saturating_sub(self.indent)
    }

    /// Where `range` of its line is in what it shows, or an empty one.
    pub(super) fn clip(&self, range: &Range<usize>) -> Range<usize> {
        let [start, end] = [range.start, range.end]
            .map(|at| at.clamp(self.bytes.start, self.bytes.end) - self.bytes.start + self.indent);
        start..end
    }
}

impl Entry {
    fn new(version: (u64, u64), sample: u64, seen: u64) -> Self {
        Self {
            version,
            sample,
            seen,
            slot: None,
            retry: Retry::Ready(RETRY_INITIAL),
            trouble: None,
            windows: [None, None],
            target: None,
            shown: 0.,
            revealed: None,
            direction: 1.,
            reload: false,
            follow: None,
            columns: usize::MAX,
            wraps: HashMap::new(),
        }
    }

    /// Breaks its lines for a tile laid out as `layout`, in characters `advance` wide. 0: they do not break.
    fn fit(&mut self, layout: Layout, advance: f64) {
        let columns = match &self.windows[0] {
            Some(window) if advance > 0. && window.total > 0 => layout.columns(advance, window.total),
            _ => usize::MAX,
        };
        if columns != self.columns {
            self.wrap(columns);
        }
    }

    fn wrap(&mut self, columns: usize) {
        self.columns = columns;
        self.wraps.clear();
        for window in self.windows.iter().flatten() {
            for (line, text) in window.lines.iter().enumerate().filter(|(_, text)| text.len() > columns) {
                let (starts, indent) = wrap(text, columns);
                if !starts.is_empty() {
                    self.wraps.insert(window.start - 1 + line, (starts, indent));
                }
            }
        }
    }

    /// How many rows the line at `line`, counted from 0, has. One that is not here counts as one.
    fn rows_of(&self, line: usize) -> f64 {
        self.wraps.get(&line).map_or(1., |(starts, _)| (starts.len() + 1) as f64)
    }

    /// How many rows of its line are over `at`. A place in the text is a line, counted from 0, and as its
    /// fraction the part of that line's rows that is over it.
    fn above(&self, at: f64) -> f64 {
        // What a third of a line comes to, in rows, must not be just under one.
        (at.fract() * self.rows_of(at as usize) * 4096.).round() / 4096.
    }

    /// The place `rows` rows below `at`.
    fn moved(&self, at: f64, rows: f64) -> f64 {
        if self.wraps.is_empty() {
            return at + rows;
        }
        let mut line = at as usize;
        let mut row = self.above(at) + rows;
        while row < 0. && line > 0 {
            line -= 1;
            row += self.rows_of(line);
        }
        while row >= self.rows_of(line) {
            row -= self.rows_of(line);
            line += 1;
        }
        line as f64 + row / self.rows_of(line)
    }

    /// How many rows `to` is below `from`.
    fn between(&self, from: f64, to: f64) -> f64 {
        if self.wraps.is_empty() {
            return to - from;
        }
        if to < from {
            return -self.between(to, from);
        }
        let lines = from as usize..to as usize;
        let more: usize = self.wraps.iter().filter(|(line, _)| lines.contains(line)).map(|(_, (starts, _))| starts.len()).sum();
        (lines.len() + more) as f64 + self.above(to) - self.above(from)
    }

    /// The rows of `window` from the one that `offset` begins in.
    fn rows_from(&self, window: &CodePreview, offset: f64) -> impl Iterator<Item = Row> {
        let first = offset as usize;
        window.lines.iter().enumerate().skip((first + 1).saturating_sub(window.start)).flat_map(move |(at, text)| {
            let line = window.start + at;
            let (starts, indent) = self.wraps.get(&(line - 1)).map_or((&[][..], 0), |(starts, indent)| (&starts[..], *indent));
            (0..=starts.len()).map(move |row| Row {
                line,
                bytes: row.checked_sub(1).map_or(0, |row| starts[row])..starts.get(row).map_or(text.len(), |end| *end),
                indent: if row == 0 { 0 } else { indent },
            })
        }).skip(self.above(offset) as usize)
    }

    fn max_start(&self, rows: usize) -> f64 {
        self.windows[0]
            .as_ref()
            .map_or(0., |window| self.moved(preview_rows(window) as f64, -(rows as f64)).max(0.))
    }

    fn next_offset(&self, delta: f64, rows: usize) -> Option<f64> {
        let max = self.max_start(rows);
        let current = self.target?.clamp(0., max);
        let next = self.moved(current, delta).clamp(0., max);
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
                latest.highlight.map_or((latest.start - 1) as f64, |(first, last)| {
                    let taken: f64 = (first..=last).take(rows).map(|line| self.rows_of(line - 1)).sum();
                    self.moved((first - 1) as f64, -(rows as f64 - taken).clamp(0., 3.)).max(0.)
                })
            })
            .clamp(0., max_start);
        let mut closest = (0, f64::INFINITY, 0.);
        for (i, window) in self
            .windows
            .iter()
            .enumerate()
            .filter_map(|(i, w)| Some((i, w.as_ref()?)))
        {
            let [lo, hi] = self.limits(window, rows);
            let offset = target.clamp(lo, hi);
            let distance = (offset - target).abs();
            if distance < closest.1 {
                closest = (i, distance, offset);
            }
        }
        Some((closest.0, closest.2, target))
    }

    /// The first and the last place from which `rows` rows are all in `window`.
    fn limits(&self, window: &CodePreview, rows: usize) -> [f64; 2] {
        let lo = window.start - 1;
        let end = lo + window.lines.len();
        let end = if end == window.total { preview_rows(window) } else { end };
        [lo as f64, self.moved(end as f64, -(rows as f64)).max(lo as f64)]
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
                let [lo, hi] = self.limits(window, rows);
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
                (self.retry, self.trouble) = (Retry::Ready(RETRY_INITIAL), None);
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
                self.wrap(self.columns);
                if let Some(reading) = &mut self.follow
                    && reading.flash.is_none()
                {
                    reading.flash = Some(now + follow_files::FLASH);
                }
            }
            Err(PreviewError::Transport(TransportError::Server { code, .. }))
                if permanent.contains(&code.as_str()) =>
            {
                (self.retry, self.trouble) = (Retry::Blocked, refusal(&code));
            }
            Err(error) => {
                let Retry::Ready(delay) = self.retry else {
                    unreachable!("only ready requests can run");
                };
                self.trouble = match error {
                    PreviewError::Transport(TransportError::Server { code, .. }) => refusal(&code),
                    _ => None,
                }.or((delay >= SILENT).then_some("No answer from the host"));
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

pub(super) struct PreviewTiles<K> {
    pub(super) link: Option<Link>,
    /// How many more tiles than a window it may hold at once.
    pub(super) extra: usize,
    scope: Option<(u64, u64, String)>,
    sample: u64,
    frame: u64,
    completion_frame: u64,
    waiting_for_slot: bool,
    unsupported: bool,
    entries: HashMap<String, Entry>,
    jobs: [Option<Job>; PARALLEL],
    pending_jump: Option<(String, usize)>,
    /// How wide a character of the text is at 100%. Lines longer than their tile go on in the next row,
    /// but for 0.
    advance: f64,
    source: PhantomData<K>,
}

impl<K> Default for PreviewTiles<K> {
    fn default() -> Self {
        Self {
            link: None,
            extra: 0,
            scope: None,
            sample: 0,
            frame: 0,
            completion_frame: 0,
            waiting_for_slot: false,
            unsupported: false,
            entries: HashMap::new(),
            jobs: [None, None],
            pending_jump: None,
            advance: 0.,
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

    /// The tile `id` is in view, though this frame does not draw it.
    pub(super) fn keep(&mut self, id: &str) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.seen = self.frame;
        }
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
        entry.fit(layout, self.advance);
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
        if !self.entries.contains_key(&object.id) && self.entries.len() == CACHE_ENTRIES + self.extra {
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
                repaint |= result.is_ok();
                if result.is_ok() && std::mem::take(&mut entry.reload) {
                    entry.windows = [None, None];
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
            .then(|| layout.rows.y + ((entry.between(offset, (line - 1.).max(0.)) + 0.5) * layout.row()).clamp(0., layout.rows.h))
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
        let under = entry.moved(offset, row(from));
        entry.fit(to, self.advance);
        entry.target = Some(entry.moved(under, -row(to)).max(0.));
    }

    /// Reads the tile again, and shows what it has in the same place until then.
    /// Reads the file of `id` again, whose lines stay until then. False while a read is on its way, which
    /// may have met the file as it was.
    pub(super) fn reread(&mut self, id: &str) -> bool {
        if self.entries.get(id).is_some_and(|entry| entry.slot.is_some()) {
            return false;
        }
        self.reload(id);
        true
    }

    pub(super) fn reload(&mut self, id: &str) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.reload = true;
            entry.retry = Retry::Ready(RETRY_INITIAL);
            if let Some(slot) = entry.slot.take() {
                self.jobs[slot].as_mut().unwrap().cancel = None;
            }
        }
    }

    /// The first row that shows.
    pub(super) fn offset(&self, id: &str) -> Option<f64> {
        self.entries.get(id)?.target
    }

    /// Shows the rows from `row` on, or where the tile starts by itself.
    pub(super) fn scroll_to(&mut self, id: &str, row: Option<f64>) {
        if let Some(entry) = self.entries.get_mut(id) {
            (entry.target, entry.direction) = (row, 1.);
        }
    }

    /// What a picture shows of the tile `object`, all of its rows, and how wide the longest of those
    /// at hand is, in columns.
    pub(super) fn pictured(&self, object: &BoardObject) -> (State, usize, usize) {
        if self.unsupported || K::key(object).is_none() {
            return (State::Failed("the host reads no file for it".into()), 0, 0);
        }
        let Some(entry) = self.entries.get(&object.id) else { return (State::LATE, 0, 0) };
        let state = match entry.retry {
            _ if entry.windows[0].is_some() => State::Rendered,
            Retry::Blocked => State::Failed("the file could not be read".into()),
            Retry::Backoff { .. } => State::Failed("the host did not answer".into()),
            Retry::Ready(_) => State::LATE,
        };
        let rows = entry.windows[0].as_ref().map_or(0, preview_rows);
        let columns = entry.windows.iter().flatten().flat_map(|window| &window.lines).map(|line| line.chars().count()).max();
        (state, rows, columns.unwrap_or(0))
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

/// The host's word for why it gives no text of a file, in ours.
fn refusal(code: &str) -> Option<&'static str> {
    Some(match code {
        "not_found" => "File not found",
        "refused" => "Not a file in the board's folder",
        "unreadable" => "File cannot be read",
        _ => return None,
    })
}

impl CodeTiles {
    /// Why the tile of `object` does not show its file, or still shows what that was.
    pub(super) fn notice(&self, object: &BoardObject) -> Option<Notice> {
        if self.unsupported || self.scope.is_none() {
            return None;
        }
        let entry = self.entries.get(&object.id).filter(|entry| entry.version.0 == object.rev || entry.follow.is_some())?;
        if let Some(trouble) = entry.trouble {
            let title = entry.follow.as_ref().map_or_else(|| object.title(), |reading| reading.title.as_str());
            return Some(Notice::broken(trouble).about(Some(title.to_owned())).retry().over(entry.windows[0].is_some()));
        }
        let window = entry.windows[0].as_ref().filter(|window| window.total == 0)?;
        Some(Notice::empty(if window.binary { "Binary file" } else { "Empty file" }))
    }

    /// Whether the text of `object` is on its way.
    pub(super) fn waits(&self, object: &BoardObject) -> bool {
        !self.unsupported && self.scope.is_some() && CodeSource::key(object).is_some()
    }

    /// Takes how wide a character is now, as the user can choose another font.
    pub(super) fn measure(&mut self, text: &WindowTextSystem) {
        let font = text.resolve_font(&gpui::font(settings::mono()));
        self.advance = text.advance(font, px(FONT), 'M').map_or(0., |size| f64::from(size.width));
    }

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
            let find = cx.zip(input.find_in(&object.id, entry.version.0));
            paint(object, layout, window, entry, input).children(find.map(|(cx, find)| find.bar(layout, cx)))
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
        let Some(layout) = Layout::new(object, whole(object), 1.) else { return Small::Drawn };
        let (shown, request) = self.visible_window(object, layout);
        if let Some((entry, window)) = shown {
            draw_small(object, window, entry, layout, pen);
            return Small::Drawn;
        }
        let entry = self.entries.get(&object.id);
        let blocked = entry.is_some_and(|entry| !matches!(entry.retry, Retry::Ready(_)));
        if blocked || self.scope.is_none() || self.unsupported || CodeSource::key(object).is_none() {
            let style = pen.style(false, FontWeight::NORMAL, [12., ROW], MUTED);
            let lines = object.body().map_or(&[][..], |body| &body.lines);
            for (n, line) in lines.iter().enumerate() {
                pen.words(line.to_string(), style, [9., layout.top + n as f64 * ROW], layout.rows.w - 16., 1);
            }
            return Small::Drawn;
        }
        Small::Waits(request)
    }
}

fn draw_small(object: &BoardObject, window: &CodePreview, entry: &Entry, layout: Layout, pen: &mut Pen<'_>) {
    let (scale, row) = (layout.scale, layout.row());
    let style = pen.style(true, FontWeight::NORMAL, [f64::from(FONT) * scale, row], MUTED);
    // As `paint` nests them.
    pen.within([1., layout.top], |pen| {
        let (side, wide) = (8. * scale, layout.rows.w);
        if layout.header {
            pen.words(object.body().unwrap().lines.join("  ·  "), style, [9., layout.top], wide - 16., 1);
        }
        if window.total == 0 {
            return;
        }
        let language = Language::of(object.title());
        let gutter = f64::from(gutter(window.total)) * scale;
        pen.within([1., layout.rows.y], |pen| for (n, shown) in entry.rows_from(window, entry.shown.floor()).take(layout.count).enumerate() {
            let (line, text) = (shown.line, &window.lines[shown.line - window.start]);
            let y = layout.rows.y + n as f64 * row;
            pen.within([1., y], |pen| {
                if window.highlight.is_some_and(|(from, to)| (from..=to).contains(&line)) {
                    pen.fill(Frame { y, h: row, ..layout.rows }, HIGHLIGHT);
                    pen.fill(Frame { y, w: 2., h: row, ..layout.rows }, OUTLINE);
                }
                pen.within([1. + gutter, y], |pen| {
                    let edge = pen.point();
                    if shown.bytes.start == 0 {
                        let number = SharedString::from(line.to_string());
                        let run = (number.len(), style.font, MUTED);
                        pen.runs(number, vec![run], style, [1., y], gutter - side - edge, 1, 1.);
                    }
                    pen.fill(Frame { x: 1. + gutter - edge, y, w: edge, h: row }, HAIRLINE);
                    let runs = code_syntax::runs(text, &shown, language, style.font);
                    pen.runs(shown.text(text), runs, style, [1. + gutter + side, y], wide - gutter - 2. * side, 1, 0.);
                });
            });
        });
    });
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

/// How wide all of a file is at 100% with `total` lines, the longest of `columns`.
pub(super) fn width(total: usize, columns: usize, window: &Window) -> f64 {
    let font = window.text_system().resolve_font(&gpui::font(settings::mono()));
    let column = window.text_system().advance(font, px(FONT), '0').map_or(0., |size| f32::from(size.width));
    f64::from(gutter(total.max(1)) + 16. + column * columns as f32)
}

fn gutter(total: usize) -> f32 {
    12. + f32::from(total.ilog10().max(3) as u8 + 1) * 7.2
}

fn paint(object: &BoardObject, layout: Layout, window: &CodePreview, entry: &Entry, input: &CodeInput) -> Div {
    let scale = layout.scale as f32;
    let side = pixels(8. * layout.zoom);
    let code = layout.text(object);
    if window.total == 0 {
        return code;
    }
    let gutter = gutter(window.total) * scale;
    let rev = entry.version.0;
    let title = entry.follow.as_ref().map_or_else(|| object.title(), |reading| reading.title.as_str());
    let language = Language::of(title);
    let revealed = entry.revealed.map(|line| line.min(window.total));
    let edits = object.follow_edits().filter(|_| rev == object.rev
        && entry.follow.as_ref().and_then(|reading| reading.flash).is_some_and(|until| until > Instant::now()));
    // How many rows of its first line are over the tile's.
    let above = entry.above(entry.shown);
    let count = layout.count + usize::from(above.fract() > 0.);
    let row = |(n, shown): (usize, Row)| {
        let (line, text) = (shown.line, &window.lines[shown.line - window.start]);
        let marked = revealed == Some(line) || window.highlight.is_some_and(|(a, b)| (a..=b).contains(&line));
        let edited = edits.is_some_and(|edits| if edits.is_empty() {
            window.highlight.is_none_or(|(a, b)| (a..=b).contains(&line))
        } else {
            let at = edits.partition_point(|&[start, _]| start <= line);
            at > 0 && line <= edits[at - 1][1]
        });
        let marks = input.marks(&object.id, rev, line, text);
        let (number, color): (SharedString, _) = if shown.bytes.start == 0 {
            (line.to_string().into(), rgb(MUTED))
        } else {
            ("↪".into(), tint(MUTED, 0x80))
        };
        layout.place(n, above).flex()
            .when(marked || edited, |row| {
                row.bg(rgb(HIGHLIGHT)).child(
                    div().absolute().left_0().w(pixels(if edited { 3. } else { 2. } * layout.zoom)).h_full()
                        .bg(rgb(if edited { MUTED } else { OUTLINE })),
                )
            })
            .child(
                div().w(px(gutter)).flex_none().pr(side).text_right().border_r_1().border_color(rgb(HAIRLINE)).text_color(color)
                    .child(ZoomText::new(number, scale)),
            )
            .child(
                div().flex_1().min_w_0().px(side).overflow_hidden().whitespace_nowrap().text_color(rgb(INK))
                    .child(code_syntax::styled(text, &shown, language, &marks, scale)),
            )
    };
    let mut rows: Vec<Div> = entry.rows_from(window, entry.shown).take(count).enumerate().map(row).collect();
    if rows.len() < count && window.start - 1 + window.lines.len() == window.total && preview_rows(window) > window.total {
        rows.push(layout.place(rows.len(), above).px(side).truncate().text_color(rgb(MUTED))
            .child(ZoomText::new("Source cut at preview limit", scale)));
    }
    code.child(layout.window().children(rows))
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

    fn rows_of(count: usize) -> Layout {
        let rows = Frame { x: 0., y: 0., w: 200., h: ROW * count as f64 };
        Layout { rows, header: false, count, zoom: 1., scale: 1., top: 0. }
    }

    /// Three lines over and over, the second of which takes five rows of 10 characters.
    fn wrapped() -> (Entry, Vec<Row>) {
        let lines: Vec<SharedString> = ["let a", "    abcdefghijklmnopqrstuv", "tail"].map(SharedString::from).into_iter().cycle().take(30).collect();
        let mut tile = Entry::new((1, 1), 1, 1);
        tile.wrap(10);
        tile.receive(Ok(CodePreview { total: 30, lines, highlight: Some((2, 2)), ..window(1) }), Instant::now(), CodeSource::PERMANENT);
        let rows = tile.rows_from(tile.windows[0].as_ref().unwrap(), 0.).collect();
        (tile, rows)
    }

    #[test]
    fn a_line_longer_than_its_tile_goes_on_in_rows_that_are_set_in() {
        let (tile, rows) = wrapped();
        assert_eq!(rows.len(), 70);
        let text = |row: &Row| row.text(&tile.windows[0].as_ref().unwrap().lines[row.line - 1]);
        let shown: Vec<_> = rows[..8].iter().map(|row| (row.line, text(row))).collect();
        assert_eq!(shown, [
            (1, "let a".into()), (2, "    abcdef".into()), (2, "     ghijk".into()), (2, "     lmnop".into()), (2, "     qrstu".into()),
            (2, "     v".into()), (3, "tail".into()), (4, "let a".into()),
        ]);
        // What is marked from "ef" to "lm" is so in each of its rows, and never in what they are set in by.
        let marked: Vec<_> = rows[..5].iter().filter(|row| row.line == 2).map(|row| text(row)[row.clip(&(8..17))].to_owned()).collect();
        assert_eq!(marked, ["ef", "ghijk", "lm", ""]);
        assert_eq!([0, 5, 7].map(|at| rows[2].byte(at)), [10, 10, 12]);
    }

    #[test]
    fn scrolling_goes_by_the_rows_that_show() {
        let (mut tile, rows) = wrapped();
        for (n, row) in rows.iter().enumerate() {
            let place = tile.moved(0., n as f64);
            assert_eq!(tile.rows_from(tile.windows[0].as_ref().unwrap(), place).next().as_ref(), Some(row), "{n}");
            assert!((tile.between(0., place) - n as f64).abs() < 1e-3 && tile.moved(place, -(n as f64)).abs() < 1e-3, "{n}");
        }
        // The tile opens with its range in view, and a wheel goes to the last row and no further.
        tile.display(12, None);
        assert_eq!(tile.shown, 0.);
        assert!(tile.scroll(3., 12));
        tile.display(12, None);
        assert_eq!(tile.rows_from(tile.windows[0].as_ref().unwrap(), tile.shown).next(), Some(rows[3].clone()));
        assert!(tile.scroll(500., 12));
        tile.display(12, None);
        assert_eq!(tile.rows_from(tile.windows[0].as_ref().unwrap(), tile.shown).collect::<Vec<_>>(), rows[58..]);
        assert!(!tile.scroll(3., 12));

        // A click is on the row that is painted there, and so are an arrow's end and a mark.
        tile.target = Some(tile.moved(0., 2.5));
        tile.display(12, None);
        let mut code = CodeTiles::default();
        code.entries.insert("obj_code".into(), tile);
        let layout = rows_of(12);
        for n in 1..12 {
            let line = code.row_at("obj_code", layout, [40., n as f64 * ROW]).map(|(line, _)| line);
            assert_eq!(line, Some(rows[2 + n].line), "{n}");
        }
        let anchor = code.anchor("obj_code", 4., || Some(layout)).unwrap();
        assert!((anchor - 5. * ROW).abs() < 0.01, "{anchor}");
    }

    #[test]
    fn a_tile_breaks_its_lines_at_the_same_places_at_every_zoom() {
        let object: BoardObject = serde_json::from_str(&serde_json::json!({
            "id": "obj_code", "type": "code", "rev": 1, "z": 0,
            "frame": {"x": 0, "y": 0, "w": 420, "h": 300}, "props": {"path": "source.rs", "zoom": 1.25},
        }).to_string()).unwrap();
        let at = |zoom: f64| Layout::new(&object, Frame { w: 420. * zoom, h: 300. * zoom, ..object.frame }, zoom).unwrap();
        let columns = at(1.).columns(6.6, 800);
        // 402 px of text, but for the numbers, in characters of 8.25 px.
        assert_eq!(columns, 42);
        for zoom in [0.35, 0.4123, 0.5, 0.79, 2.] {
            assert_eq!(at(zoom).columns(6.6, 800), columns, "{zoom}");
        }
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
        let before = code.entries.get("obj_code").and_then(|entry| entry.target).unwrap();

        // The row under the pointer stays there, and then the board has the zoom.
        let y = small.rows.y + 100.;
        code.rescale("obj_code", (small, large), y);
        let after = code.entries.get("obj_code").and_then(|entry| entry.target).unwrap();
        let under = |offset: f64, layout: Layout| offset + (y - layout.rows.y) / layout.row();
        assert!((under(before, small) - under(after, large)).abs() < 1e-9);
        let zoomed = board(2, serde_json::json!({"path": "source.rs", "zoom": 1.5}));
        assert_eq!(code.sync(Some((1, 1)), 2, Some(&zoomed)), [("obj_code".to_owned(), 1, 2)]);
        let (shown, request) = code.visible_window(&zoomed.objects[0], large);
        assert!(shown.is_some_and(|(entry, _)| entry.shown == after) && request.is_some());

        let other = board(3, serde_json::json!({"path": "other.rs", "zoom": 1.5}));
        assert!(code.sync(Some((1, 1)), 3, Some(&other)).is_empty());
        assert_eq!(code.entries.get("obj_code").and_then(|entry| entry.target), None);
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
        let layout = rows_of(2);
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
        let layout = rows_of(1);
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
